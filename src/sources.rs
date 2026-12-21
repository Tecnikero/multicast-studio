//! Fuentes: captura de pantalla/ventana (Windows Graphics Capture), imágenes, cámara y vídeo
//! (procesos FFmpeg que entregan RGBA crudo) y texto (rasterizado con ab_glyph).
//! Cada fuente publica su último frame RGBA en un `Feed`; el compositor lo sube a la GPU.

use crate::audio::Mixer;
use crate::config::{SourceKind, TextAlign, TextStyle};
use std::sync::atomic::AtomicBool;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_capture::monitor::Monitor;
use windows_capture::window::Window;

pub struct FrameData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// 0 = RGBA, 1 = BGRA, 2 = BGRA premultiplicado (se convierte en la GPU).
    pub fmt: u8,
}

/// Búferes de fotograma ya usados, para no pedir a Windows (y poner a cero) 8 MB nuevos por cada
/// fotograma de cada fuente. Acotado: como mucho `POOL_MAX` guardados.
static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
const POOL_MAX: usize = 4;
const POOL_MIN_BYTES: usize = 1 << 20;

impl Drop for FrameData {
    fn drop(&mut self) {
        if self.rgba.capacity() >= POOL_MIN_BYTES {
            let v = std::mem::take(&mut self.rgba);
            let mut p = POOL.lock();
            if p.len() >= POOL_MAX {
                p.remove(0); // el más viejo (quizá de un tamaño que ya no se usa)
            }
            p.push(v);
        }
    }
}

/// Un búfer vacío con sitio para `len` bytes, reutilizado si hay uno parecido.
pub fn take_buf(len: usize) -> Vec<u8> {
    let mut p = POOL.lock();
    if let Some(i) = p.iter().position(|v| v.capacity() >= len && v.capacity() <= len.saturating_mul(2)) {
        let mut v = p.swap_remove(i);
        drop(p);
        v.clear();
        return v;
    }
    drop(p);
    Vec::with_capacity(len)
}

/// FPS a los que se está dibujando el lienzo ahora (los pone el compositor; 0 = aún no se sabe).
/// Sin emitir solo hace falta la vista previa: capturar más rápido que eso es trabajo tirado.
pub static DRAW_FPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Tiempo mínimo entre fotogramas de una captura configurada a `fps`.
pub fn capture_interval(fps: u32) -> std::time::Duration {
    let draw = DRAW_FPS.load(Ordering::Relaxed);
    let f = if draw == 0 { fps } else { fps.min(draw.max(10)) };
    std::time::Duration::from_micros(1_000_000 / f.clamp(1, 120) as u64)
}

#[derive(Default)]
pub struct Feed {
    frame: Mutex<Option<Arc<FrameData>>>,
    seq: AtomicU64,
    pub error: Mutex<Option<String>>,
    size: Mutex<(u32, u32)>,
    /// Frames publicados (diagnóstico).
    pub frames: AtomicU64,
    /// Frames recibidos de la captura (diagnóstico; puede ser mayor que `frames`).
    pub arrived: AtomicU64,
    /// Última vez (ms desde el arranque) que el compositor dibujó esta fuente.
    used_ms: AtomicU64,
}

fn now_ms() -> u64 {
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

impl Feed {
    pub fn publish(&self, f: FrameData) {
        // secuencia global: un feed nuevo (fuente reiniciada) nunca repite números del anterior
        static GLOBAL_SEQ: AtomicU64 = AtomicU64::new(1);
        *self.size.lock() = (f.width, f.height);
        {
            let mut fr = self.frame.lock();
            if fr.is_some() {
                // el compositor no llegó a usar el anterior
                crate::diag::event(crate::diag::Stage::CapSobrescritos, 0, 1);
            }
            *fr = Some(Arc::new(f));
            self.seq.store(GLOBAL_SEQ.fetch_add(1, Ordering::Relaxed), Ordering::Release);
        }
        *self.error.lock() = None;
        self.frames.fetch_add(1, Ordering::Relaxed);
    }
    /// Devuelve el frame si es más nuevo que `last_seq`.
    pub fn take_if_newer(&self, last_seq: u64) -> Option<(u64, Arc<FrameData>)> {
        let seq = self.seq.load(Ordering::Acquire);
        if seq == last_seq {
            return None;
        }
        self.frame.lock().as_ref().map(|f| (seq, f.clone()))
    }
    /// El compositor ya subió el frame `seq` a la GPU: soltar la copia en RAM si no llegó otro.
    pub fn release(&self, seq: u64) {
        let mut f = self.frame.lock();
        if self.seq.load(Ordering::Acquire) == seq {
            *f = None;
        }
    }
    pub fn size(&self) -> (u32, u32) {
        *self.size.lock()
    }
    /// El compositor la está mostrando.
    pub fn touch(&self) {
        self.used_ms.store(now_ms(), Ordering::Relaxed);
    }
    /// ¿Se ha mostrado en el último medio segundo? (o nunca ha tenido frame)
    pub fn used_age_ms(&self) -> u64 {
        now_ms().saturating_sub(self.used_ms.load(Ordering::Relaxed))
    }
    pub fn wanted(&self) -> bool {
        let u = self.used_ms.load(Ordering::Relaxed);
        self.seq.load(Ordering::Relaxed) == 0 || now_ms().saturating_sub(u) < 500
    }
    pub fn set_error(&self, e: impl Into<String>) {
        *self.error.lock() = Some(e.into());
    }
}

/// Proceso FFmpeg de una fuente (cámara o multimedia).
struct Proc {
    stop: Arc<AtomicBool>,
    audio_id: Option<u64>,
}

enum Running {
    Process(Proc),
    Browser(crate::browser::BrowserSource),
    /// Captura de pantalla DXGI: la señal de parada.
    Dxgi(Arc<AtomicBool>),
    Static,
}

struct Entry {
    kind: SourceKind,
    feed: Arc<Feed>,
    running: Option<Running>,
}

/// Arranca y para las fuentes. Los elementos con la misma fuente (p. ej. unas alertas puestas en
/// varias escenas) comparten una sola instancia, como en el resto de programas de streaming.
pub struct SourceManager {
    /// Instancias por clave de fuente.
    entries: HashMap<String, Entry>,
    /// Elemento → clave de su instancia.
    items: HashMap<u64, String>,
    pub fps: u32,
    mixer: Arc<Mixer>,
    /// Un vídeo acaba de registrar su audio en el mezclador (hay que reaplicar los faders).
    audio_changed: Arc<AtomicBool>,
    /// Captura del audio del árbol de procesos de WebView2 (pid, captura).
    browser_audio: Option<(u32, crate::procaudio::ProcessCapture)>,
}

/// Clave de instancia: la propia configuración de la fuente. Los vídeos llevan además el id del
/// elemento, porque su audio y su fader van por elemento.
fn share_key(id: u64, kind: &SourceKind) -> String {
    let base = serde_json::to_string(kind).unwrap_or_default();
    match kind {
        SourceKind::Media { .. } => format!("{id}:{base}"),
        _ => base,
    }
}

/// Información para elegir qué capturar.
pub struct CaptureTarget {
    pub kind: SourceKind,
    pub label: String,
}

pub fn list_targets() -> Vec<CaptureTarget> {
    let mut out = Vec::new();
    if let Ok(monitors) = Monitor::enumerate() {
        for (i, m) in monitors.iter().enumerate() {
            let idx = i + 1; // posición (lo que usa Monitor::from_index), no el número de DISPLAY
            let name = m.name().unwrap_or_else(|_| format!("Pantalla {idx}"));
            let size = format!("{}×{}", m.width().unwrap_or(0), m.height().unwrap_or(0));
            out.push(CaptureTarget {
                label: format!("Pantalla {idx} — {name} ({size})"),
                kind: SourceKind::Monitor { index: idx, name },
            });
        }
    }
    if let Ok(windows) = Window::enumerate() {
        for w in windows {
            let title = w.title().unwrap_or_default();
            if title.trim().is_empty() {
                continue;
            }
            let process = w.process_name().unwrap_or_default();
            out.push(CaptureTarget {
                label: format!("{title}  [{process}]"),
                kind: SourceKind::Window { title, process },
            });
        }
    }
    out
}

pub fn find_window(title: &str, process: &str) -> Option<Window> {
    if let Ok(w) = Window::from_name(title) {
        return Some(w);
    }
    let all = Window::enumerate().ok()?;
    all.iter()
        .find(|w| w.title().map(|t| t.contains(title)).unwrap_or(false))
        .or_else(|| all.iter().find(|w| !process.is_empty() && w.process_name().map(|p| p == process).unwrap_or(false)))
        .copied()
}

impl SourceManager {
    pub fn new(fps: u32, mixer: Arc<Mixer>) -> Self {
        Self { entries: HashMap::new(), items: HashMap::new(), fps, mixer, audio_changed: Default::default(), browser_audio: None }
    }

    pub fn feed(&self, id: u64) -> Option<Arc<Feed>> {
        self.items.get(&id).and_then(|k| self.entries.get(k)).map(|e| e.feed.clone())
    }

    /// Arranca/para fuentes para que coincidan con la lista de elementos de todas las escenas.
    pub fn sync(&mut self, items: &[(u64, SourceKind)]) {
        let mut wanted: HashMap<String, (u64, &SourceKind)> = HashMap::new();
        self.items.clear();
        for (id, k) in items.iter().filter(|(_, k)| k.has_feed()) {
            let key = share_key(*id, k);
            wanted.entry(key.clone()).or_insert((*id, k));
            self.items.insert(*id, key);
        }
        let stale: Vec<String> = self.entries.keys().filter(|k| !wanted.contains_key(*k)).cloned().collect();
        for k in stale {
            if let Some(e) = self.entries.remove(&k) {
                self.stop_entry(e);
            }
        }
        for (key, (id, kind)) in wanted {
            if !self.entries.contains_key(&key) {
                let feed = Arc::new(Feed::default());
                let running = self.start(id, kind, feed.clone());
                self.entries.insert(key, Entry { kind: kind.clone(), feed, running });
            }
        }
    }

    /// Reinicia la fuente de un elemento (p. ej. ventana que se cerró y volvió a abrirse).
    pub fn restart(&mut self, id: u64) {
        let Some(key) = self.items.get(&id).cloned() else { return };
        if let Some(e) = self.entries.remove(&key) {
            let kind = e.kind.clone();
            self.stop_entry(e);
            let feed = Arc::new(Feed::default());
            let running = self.start(id, &kind, feed.clone());
            self.entries.insert(key, Entry { kind, feed, running });
        }
    }

    /// Reinicia todas las fuentes (p. ej. al cambiar los FPS del lienzo).
    pub fn restart_all(&mut self) {
        let all: Vec<(String, Entry)> = self.entries.drain().collect();
        for (key, e) in all {
            let id = self.items.iter().find(|(_, k)| **k == key).map(|(id, _)| *id).unwrap_or(0);
            let kind = e.kind.clone();
            self.stop_entry(e);
            let feed = Arc::new(Feed::default());
            let running = self.start(id, &kind, feed.clone());
            self.entries.insert(key, Entry { kind, feed, running });
        }
    }

    /// Recarga la página de una fuente de navegador.
    pub fn reload_browser(&self, id: u64) {
        if let Some(Entry { running: Some(Running::Browser(b)), .. }) = self.items.get(&id).and_then(|k| self.entries.get(k)) {
            b.reload();
        }
    }

    /// Mantiene la captura de audio de los navegadores. Devuelve `true` si la entrada del
    /// mezclador apareció o desapareció (hay que reaplicar los faders).
    pub fn poll(&mut self) -> bool {
        let media = self.audio_changed.swap(false, Ordering::AcqRel);
        self.poll_browser_audio() || media
    }

    fn poll_browser_audio(&mut self) -> bool {
        let pid = self.entries.values().find_map(|e| match &e.running {
            Some(Running::Browser(b)) => Some(b.browser_pid.load(Ordering::Acquire)).filter(|p| *p != 0),
            _ => None,
        });
        let any_browser = self.entries.values().any(|e| matches!(e.running, Some(Running::Browser(_))));
        match (&self.browser_audio, pid) {
            (Some((cur, _)), Some(p)) if *cur == p => false,
            (_, Some(p)) => {
                let input = self.mixer.register_external(crate::config::BROWSER_AUDIO_ID, "Widgets (navegador)");
                self.browser_audio = Some((p, crate::procaudio::ProcessCapture::start(p, input)));
                true
            }
            (Some(_), None) if !any_browser => {
                self.browser_audio = None;
                self.mixer.unregister(crate::config::BROWSER_AUDIO_ID);
                true
            }
            _ => false,
        }
    }

    fn stop_entry(&self, e: Entry) {
        match e.running {
            Some(Running::Dxgi(stop)) => stop.store(true, Ordering::Release),
            Some(Running::Process(p)) => {
                p.stop.store(true, Ordering::Release);
                if let Some(id) = p.audio_id {
                    self.mixer.unregister(id);
                }
            }
            _ => {}
        }
    }

    fn start(&self, id: u64, kind: &SourceKind, feed: Arc<Feed>) -> Option<Running> {
        match kind {
            // DXGI Desktop Duplication: sin borde amarillo y solo trabaja cuando la pantalla cambia
            SourceKind::Monitor { index, .. } => Some(Running::Dxgi(crate::dxgicap::start(crate::dxgicap::Target::Monitor(*index), self.fps, feed))),
            // ventanas y juegos: también DXGI, recortando el área de la ventana (la captura de
            // ventana de Windows pone borde amarillo en Windows 10 y dibuja el cursor con retraso)
            SourceKind::Window { title, process } => {
                Some(Running::Dxgi(crate::dxgicap::start(crate::dxgicap::Target::Window { title: title.clone(), process: process.clone() }, self.fps, feed)))
            }
            SourceKind::Image { path } => {
                let path = path.clone();
                std::thread::spawn(move || match image::open(&path) {
                    Ok(img) => {
                        let rgba = img.to_rgba8();
                        let (w, h) = rgba.dimensions();
                        feed.publish(FrameData { width: w, height: h, rgba: rgba.into_raw(), fmt: 0 });
                    }
                    Err(e) => feed.set_error(format!("No se pudo abrir la imagen: {e}")),
                });
                Some(Running::Static)
            }
            SourceKind::Color { .. } => None,
            SourceKind::Browser { url, width, height, css, fps, muted } => {
                let spec = crate::browser::BrowserSpec {
                    url: url.clone(),
                    width: *width,
                    height: *height,
                    css: css.clone(),
                    fps: (*fps).clamp(1, 60).min(self.fps.max(1)),
                    muted: *muted,
                };
                Some(Running::Browser(crate::browser::BrowserSource::start(spec, feed)))
            }
            SourceKind::Text(style) => {
                let style = style.clone();
                std::thread::spawn(move || match render_text(&style) {
                    Ok(f) => feed.publish(f),
                    Err(e) => feed.set_error(e),
                });
                Some(Running::Static)
            }
            SourceKind::Camera { device, width, height } => {
                let (w, h) = ((*width).clamp(16, 3840) & !1, (*height).clamp(16, 2160) & !1);
                let base = vec![("rtbufsize", "100M".to_string())];
                let mut wanted = base.clone();
                wanted.extend([("video_size", format!("{w}x{h}")), ("framerate", "30".to_string())]);
                // primero con la resolución pedida a la cámara; si no la admite, con la suya
                let job = Job { url: format!("video={device}"), format: Some("dshow"), variants: vec![wanted, base], w, h, fit: crate::avdec::Fit::Pad, realtime: false, looped: false, what: "la cámara" };
                Some(Running::Process(spawn_reader(job, feed, None)))
            }
            SourceKind::Media { path, looped } => {
                // abrir el archivo puede tardar (disco dormido, red): se hace en el hilo de la fuente.
                // Aquí se tiene el cerrojo de las fuentes y el compositor lo necesita en cada
                // fotograma: antes, añadir un vídeo lento paraba la emisión.
                let (path, looped, mixer, changed) = (path.clone(), *looped, self.mixer.clone(), self.audio_changed.clone());
                let stop = Arc::new(AtomicBool::new(false));
                let st = stop.clone();
                std::thread::spawn(move || {
                    crate::diag::name_thread("fuente-video");
                    let url = path.to_string_lossy().into_owned();
                    let info = match crate::avdec::probe(&url) {
                        Ok(i) => i,
                        Err(e) => return feed.set_error(e),
                    };
                    let (mut w, mut h) = (info.0 as f32, info.1 as f32);
                    let k = (1920.0 / w).min(1080.0 / h).min(1.0);
                    w *= k;
                    h *= k;
                    let (w, h) = ((w as u32).max(2) & !1, (h as u32).max(2) & !1);
                    let audio = info.2.then(|| {
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        mixer.register_unless(id, &name, &st)
                    });
                    let audio = match audio {
                        Some(None) => return, // la fuente se quitó mientras se abría
                        Some(Some(a)) => {
                            changed.store(true, Ordering::Release);
                            Some(a)
                        }
                        None => None,
                    };
                    let job = Job { url, format: None, variants: vec![Vec::new()], w, h, fit: crate::avdec::Fit::Stretch, realtime: true, looped, what: "el vídeo" };
                    run_reader(job, &feed, audio, &st);
                });
                Some(Running::Process(Proc { stop, audio_id: Some(id) }))
            }
        }
    }

    pub fn stop_all(&mut self) {
        self.items.clear();
        self.browser_audio = None;
        let all: Vec<Entry> = self.entries.drain().map(|(_, e)| e).collect();
        for e in all {
            self.stop_entry(e);
        }
    }
}


// ---------------------------------------------------------------- vídeo con las bibliotecas de FFmpeg

struct Job {
    url: String,
    format: Option<&'static str>,
    /// opciones de entrada; se prueban en orden hasta que una entregue fotogramas
    variants: Vec<Vec<(&'static str, String)>>,
    w: u32,
    h: u32,
    fit: crate::avdec::Fit,
    realtime: bool,
    looped: bool,
    what: &'static str,
}

/// Decodifica en un hilo y publica cada fotograma RGBA `w`×`h` en el feed; el audio (si hay
/// entrada en el mezclador) va al mezclador.
fn spawn_reader(job: Job, feed: Arc<Feed>, audio: Option<Arc<crate::audio::Input>>) -> Proc {
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    std::thread::spawn(move || {
        crate::diag::name_thread("fuente-video");
        run_reader(job, &feed, audio, &st);
    });
    Proc { stop, audio_id: None }
}

fn run_reader(job: Job, feed: &Feed, audio: Option<Arc<crate::audio::Input>>, stop: &AtomicBool) {
    let mut last_err = String::new();
    for v in &job.variants {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let want = || feed.wanted();
        let o = crate::avdec::Opts {
            url: &job.url,
            format: job.format,
            input_opts: v.iter().map(|(k, v)| (*k, v.clone())).collect(),
            decoder: None,
            width: job.w,
            height: job.h,
            out: crate::avdec::OutFmt::Rgba,
            fit: job.fit,
            realtime: job.realtime,
            looped: job.looped,
            threads: 0,
            want: Some(&want),
        };
        let (w, h) = (job.w, job.h);
        let mut on_frame = |buf: Vec<u8>| {
            feed.publish(FrameData { width: w, height: h, rgba: buf, fmt: 0 });
            true
        };
        let mut push = |s: &[f32]| {
            if let Some(a) = &audio {
                a.push(s);
            }
        };
        let on_audio: Option<&mut dyn FnMut(&[f32])> = if audio.is_some() { Some(&mut push) } else { None };
        match crate::avdec::run(&o, stop, &mut on_frame, on_audio) {
            Ok(end) if end.frames > 0 => {
                if let Some(e) = end.error
                    && !stop.load(Ordering::Acquire)
                {
                    // funcionó y luego se cortó (cámara desconectada)
                    feed.set_error(format!("Se interrumpió {}: {e}", job.what));
                }
                return; // fin del archivo sin bucle: se queda el último fotograma
            }
            Ok(end) => last_err = end.error.unwrap_or_default(),
            Err(e) => last_err = e,
        }
    }
    if !stop.load(Ordering::Acquire) {
        feed.set_error(format!("No se pudo abrir {}: {}", job.what, if last_err.is_empty() { "sin datos".into() } else { last_err }));
    }
}

/// Cámaras DirectShow disponibles (nombres).
pub fn list_cameras() -> Vec<String> {
    crate::avdec::list_dshow_video()
}

// ---------------------------------------------------------------- texto

fn font_path(font: &str) -> std::path::PathBuf {
    if font.contains('\\') || font.contains('/') {
        return font.into();
    }
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::path::Path::new(&windir).join("Fonts").join(font)
}

/// Transformada de distancia euclídea 1D (Felzenszwalb & Huttenlocher) sobre `f` (distancias²).
fn edt_1d(f: &[f32], d: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        loop {
            let p = v[k];
            let s = ((f[q] + (q * q) as f32) - (f[p] + (p * p) as f32)) / (2.0 * q as f32 - 2.0 * p as f32);
            if s <= z[k] && k > 0 {
                k -= 1;
                continue;
            }
            k += 1;
            v[k] = q;
            z[k] = s;
            z[k + 1] = f32::INFINITY;
            break;
        }
    }
    k = 0;
    for q in 0..n {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let p = v[k];
        let dq = q as f32 - p as f32;
        d[q] = dq * dq + f[p];
    }
}

/// Distancia (en píxeles) de cada píxel al trazo más cercano (máscara >= 0.5).
fn distance_field(mask: &[f32], w: usize, h: usize) -> Vec<f32> {
    const INF: f32 = 1e20;
    let mut g: Vec<f32> = mask.iter().map(|&m| if m >= 0.5 { 0.0 } else { INF }).collect();
    let n = w.max(h);
    let (mut f, mut d, mut v, mut z) = (vec![0f32; n], vec![0f32; n], vec![0usize; n], vec![0f32; n + 1]);
    for x in 0..w {
        for y in 0..h {
            f[y] = g[y * w + x];
        }
        edt_1d(&f[..h], &mut d[..h], &mut v[..h], &mut z[..h + 1]);
        for y in 0..h {
            g[y * w + x] = d[y];
        }
    }
    for y in 0..h {
        f[..w].copy_from_slice(&g[y * w..(y + 1) * w]);
        edt_1d(&f[..w], &mut d[..w], &mut v[..w], &mut z[..w + 1]);
        for x in 0..w {
            g[y * w + x] = d[x].sqrt();
        }
    }
    g
}

pub fn render_text(st: &TextStyle) -> Result<FrameData, String> {
    use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
    let path = font_path(&st.font);
    let bytes = std::fs::read(&path).map_err(|e| format!("No se pudo leer la fuente {}: {e}", path.display()))?;
    let font = FontArc::try_from_vec(bytes).map_err(|_| "Fuente no válida".to_string())?;
    let size = st.size.clamp(6.0, 600.0);
    let scale = PxScale::from(size);
    let sf = font.as_scaled(scale);
    let line_h = sf.ascent() - sf.descent() + sf.line_gap();
    let text = if st.text.is_empty() { " " } else { st.text.as_str() };
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let widths: Vec<f32> = lines
        .iter()
        .map(|l| {
            let mut x = 0.0;
            let mut prev = None;
            for c in l.chars() {
                let id = font.glyph_id(c);
                if let Some(p) = prev {
                    x += sf.kern(p, id);
                }
                x += sf.h_advance(id);
                prev = Some(id);
            }
            x
        })
        .collect();
    let outline = st.outline.clamp(0.0, 40.0);
    let margin = st.padding.max(0.0) + outline.ceil();
    let text_w = widths.iter().cloned().fold(0.0, f32::max);
    let w = ((text_w + 2.0 * margin).ceil() as usize).clamp(2, 8192);
    let h = ((line_h * lines.len() as f32 + 2.0 * margin).ceil() as usize).clamp(2, 8192);
    let mut mask = vec![0f32; w * h];
    for (li, line) in lines.iter().enumerate() {
        let off = match st.align {
            TextAlign::Left => 0.0,
            TextAlign::Center => (text_w - widths[li]) / 2.0,
            TextAlign::Right => text_w - widths[li],
        };
        let mut x = margin + off;
        let y = margin + sf.ascent() + line_h * li as f32;
        let mut prev = None;
        for c in line.chars() {
            let id = font.glyph_id(c);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            let glyph = id.with_scale_and_position(scale, point(x, y));
            x += sf.h_advance(id);
            prev = Some(id);
            if let Some(og) = font.outline_glyph(glyph) {
                let b = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let px = b.min.x as i32 + gx as i32;
                    let py = b.min.y as i32 + gy as i32;
                    if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                        let i = py as usize * w + px as usize;
                        mask[i] = mask[i].max(cov.min(1.0));
                    }
                });
            }
        }
    }
    let dist = if outline > 0.0 { Some(distance_field(&mask, w, h)) } else { None };
    let col = |c: [u8; 4]| [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, c[3] as f32 / 255.0];
    let (bg, oc, tc) = (col(st.background), col(st.outline_color), col(st.color));
    let mut rgba = vec![0u8; w * h * 4];
    for i in 0..w * h {
        // "over" en premultiplicado: fondo → contorno → texto
        let mut acc = [bg[0] * bg[3], bg[1] * bg[3], bg[2] * bg[3], bg[3]];
        let mut over = |c: [f32; 4], a: f32| {
            let a = (c[3] * a).clamp(0.0, 1.0);
            for k in 0..3 {
                acc[k] = c[k] * a + acc[k] * (1.0 - a);
            }
            acc[3] = a + acc[3] * (1.0 - a);
        };
        if let Some(d) = &dist {
            let oa = (outline + 0.5 - d[i]).clamp(0.0, 1.0).max(mask[i]);
            over(oc, oa);
        }
        over(tc, mask[i]);
        let a = acc[3];
        let px = &mut rgba[i * 4..i * 4 + 4];
        if a > 0.0 {
            for k in 0..3 {
                px[k] = ((acc[k] / a) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        px[3] = (a * 255.0).round() as u8;
    }
    Ok(FrameData { width: w as u32, height: h as u32, rgba, fmt: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_buffers_are_reused() {
        let n = 3 << 20;
        let mut b = take_buf(n);
        b.resize(n, 7);
        let p = b.as_ptr();
        drop(FrameData { width: 1, height: 1, rgba: b, fmt: 0 });
        let b2 = take_buf(n);
        assert!(b2.is_empty() && b2.capacity() >= n);
        assert_eq!(b2.as_ptr(), p);
    }

    #[test]
    fn distance_field_is_euclidean() {
        let (w, h) = (9, 9);
        let mut m = vec![0f32; w * h];
        m[4 * w + 4] = 1.0;
        let d = distance_field(&m, w, h);
        assert!(d[4 * w + 4].abs() < 1e-4);
        assert!((d[4 * w + 7] - 3.0).abs() < 1e-4);
        assert!((d[7 * w + 8] - 5.0).abs() < 1e-4);
    }

    #[test]
    fn text_renders_with_outline() {
        let st = TextStyle { text: "Hola\nMundo".into(), font: "arial.ttf".into(), ..Default::default() };
        let f = render_text(&st).expect("arial.ttf en Windows");
        assert!(f.width > 100 && f.height > 100);
        let opaque = f.rgba.chunks_exact(4).filter(|p| p[3] == 255).count();
        let white = f.rgba.chunks_exact(4).filter(|p| p[3] == 255 && p[0] > 250).count();
        let black = f.rgba.chunks_exact(4).filter(|p| p[3] == 255 && p[0] < 5).count();
        assert!(opaque > 1000 && white > 300 && black > 300, "{opaque} {white} {black}");
    }
}
