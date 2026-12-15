//! Fuentes: captura de pantalla/ventana (Windows Graphics Capture), imágenes, cámara y vídeo
//! (procesos FFmpeg que entregan RGBA crudo) y texto (rasterizado con ab_glyph).
//! Cada fuente publica su último frame RGBA en un `Feed`; el compositor lo sube a la GPU.

use crate::audio::Mixer;
use crate::config::{SourceKind, TextAlign, TextStyle};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

pub struct FrameData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// 0 = RGBA, 1 = BGRA, 2 = BGRA premultiplicado (se convierte en la GPU).
    pub fmt: u8,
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

struct CaptureHandler {
    feed: Arc<Feed>,
    scratch: Vec<u8>,
}

impl GraphicsCaptureApiHandler for CaptureHandler {
    type Flags = Arc<Feed>;
    type Error = BoxErr;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { feed: ctx.flags, scratch: Vec::new() })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _ctl: InternalCaptureControl) -> Result<(), Self::Error> {
        if !self.feed.wanted() {
            return Ok(()); // no está en pantalla: no copiar a la CPU
        }
        let (w, h) = (frame.width(), frame.height());
        let fb = frame.buffer()?;
        let data = fb.as_nopadding_buffer(&mut self.scratch);
        if data.len() as u64 == w as u64 * h as u64 * 4 {
            self.feed.publish(FrameData { width: w, height: h, rgba: data.to_vec(), fmt: 0 });
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.feed.set_error("La ventana capturada se cerró");
        Ok(())
    }
}

/// Proceso FFmpeg de una fuente (cámara o multimedia).
struct Proc {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    audio_id: Option<u64>,
}

enum Running {
    Capture(CaptureControl<CaptureHandler, BoxErr>),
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
    pub ffmpeg: String,
    mixer: Arc<Mixer>,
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

/// Arranca la captura probando primero los ajustes de Windows 11 (sin borde amarillo y con
/// límite de FPS) y, si el sistema no los admite (Windows 10), los valores por defecto.
fn start_capture<T>(item: T, interval: Duration, feed: Arc<Feed>, what: &str) -> Option<Running>
where
    T: TryInto<windows_capture::settings::GraphicsCaptureItemType> + Send + Clone + 'static,
{
    let attempts = [
        (DrawBorderSettings::WithoutBorder, MinimumUpdateIntervalSettings::Custom(interval)),
        (DrawBorderSettings::Default, MinimumUpdateIntervalSettings::Custom(interval)),
        (DrawBorderSettings::Default, MinimumUpdateIntervalSettings::Default),
    ];
    let mut last = String::new();
    for (border, min_interval) in attempts {
        let settings = Settings::new(
            item.clone(),
            CursorCaptureSettings::WithCursor,
            border,
            SecondaryWindowSettings::Default,
            min_interval,
            DirtyRegionSettings::Default,
            ColorFormat::Rgba8,
            feed.clone(),
        );
        match CaptureHandler::start_free_threaded(settings) {
            Ok(ctl) => return Some(Running::Capture(ctl)),
            Err(e) => last = format!("{e:?}"),
        }
    }
    feed.set_error(format!("No se pudo capturar {what}: {last}"));
    None
}

pub fn list_targets() -> Vec<CaptureTarget> {
    let mut out = Vec::new();
    if let Ok(monitors) = Monitor::enumerate() {
        for (i, m) in monitors.iter().enumerate() {
            let idx = m.index().unwrap_or(i + 1);
            let name = m.name().unwrap_or_else(|_| format!("Pantalla {idx}"));
            let size = format!("{}×{}", m.width().unwrap_or(0), m.height().unwrap_or(0));
            out.push(CaptureTarget {
                label: format!("🖥 Pantalla {idx} — {name} ({size})"),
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
                label: format!("🗔 {title}  [{process}]"),
                kind: SourceKind::Window { title, process },
            });
        }
    }
    out
}

fn find_window(title: &str, process: &str) -> Option<Window> {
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
    pub fn new(fps: u32, ffmpeg: String, mixer: Arc<Mixer>) -> Self {
        Self { entries: HashMap::new(), items: HashMap::new(), fps, ffmpeg, mixer, browser_audio: None }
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
            Some(Running::Capture(ctl)) => {
                // detener en segundo plano: `stop` espera al hilo de captura
                std::thread::spawn(move || {
                    let _ = ctl.stop();
                });
            }
            Some(Running::Dxgi(stop)) => stop.store(true, Ordering::Release),
            Some(Running::Process(p)) => {
                p.stop.store(true, Ordering::Release);
                if let Some(c) = p.child.lock().as_mut() {
                    let _ = c.kill();
                }
                if let Some(id) = p.audio_id {
                    self.mixer.unregister(id);
                }
            }
            _ => {}
        }
    }

    fn start(&self, id: u64, kind: &SourceKind, feed: Arc<Feed>) -> Option<Running> {
        let interval = Duration::from_micros(1_000_000 / self.fps.max(1) as u64);
        match kind {
            // DXGI Desktop Duplication: sin borde amarillo y solo trabaja cuando la pantalla cambia
            SourceKind::Monitor { index, .. } => Some(Running::Dxgi(crate::dxgicap::start(*index, self.fps, feed))),
            SourceKind::Window { title, process } => match find_window(title, process) {
                Some(win) => start_capture(win, interval, feed, "la ventana"),
                None => {
                    feed.set_error(format!("Ventana \"{title}\" no encontrada"));
                    None
                }
            },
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
                let vf = format!("scale={w}:{h}:force_original_aspect_ratio=decrease,format=rgba,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=0x00000000");
                let input = format!("video={device}");
                let base = |extra: &[&str]| -> Vec<String> {
                    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-f", "dshow", "-rtbufsize", "100M"].map(String::from).to_vec();
                    a.extend(extra.iter().map(|s| s.to_string()));
                    a.extend(["-i", &input, "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"].map(String::from));
                    a
                };
                let size = format!("{w}x{h}");
                // primero con la resolución pedida a la cámara; si no la admite, con la suya
                let variants = vec![base(&["-video_size", &size, "-framerate", "30"]), base(&[])];
                Some(Running::Process(spawn_reader(self.ffmpeg.clone(), variants, w, h, feed, None, "la cámara")))
            }
            SourceKind::Media { path, looped } => {
                let info = match probe(&self.ffmpeg, path) {
                    Ok(i) => i,
                    Err(e) => {
                        feed.set_error(e);
                        return None;
                    }
                };
                let (mut w, mut h) = (info.0 as f32, info.1 as f32);
                let k = (1920.0 / w).min(1080.0 / h).min(1.0);
                w *= k;
                h *= k;
                let (w, h) = ((w as u32).max(2) & !1, (h as u32).max(2) & !1);
                let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-hwaccel", "auto"].map(String::from).to_vec();
                if *looped {
                    args.extend(["-stream_loop", "-1"].map(String::from));
                }
                args.extend(["-re", "-i"].map(String::from));
                args.push(path.to_string_lossy().into_owned());
                args.extend(["-map", "0:v:0", "-vf", &format!("scale={w}:{h},format=rgba"), "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"].map(String::from));
                let mut audio = None;
                if info.2 {
                    match std::net::TcpListener::bind(("127.0.0.1", 0)) {
                        Ok(l) => {
                            let port = l.local_addr().map(|a| a.port()).unwrap_or(0);
                            args.extend(["-map", "0:a:0", "-f", "f32le", "-ar", "48000", "-ac", "2", &format!("tcp://127.0.0.1:{port}")].map(String::from));
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            audio = Some((l, self.mixer.register_external(id, &name)));
                        }
                        Err(e) => feed.set_error(format!("Audio del vídeo no disponible: {e}")),
                    }
                }
                let has_audio = audio.is_some();
                let mut p = spawn_reader(self.ffmpeg.clone(), vec![args], w, h, feed, audio, "el vídeo");
                if has_audio {
                    p.audio_id = Some(id);
                }
                Some(Running::Process(p))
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


// ---------------------------------------------------------------- procesos FFmpeg

fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

/// Lanza FFmpeg (probando cada variante de argumentos hasta que una entregue frames) y publica
/// cada frame RGBA `w`×`h` en el feed. Si hay `audio`, acepta la conexión TCP del audio y lo
/// pasa al mezclador.
fn spawn_reader(
    bin: String,
    variants: Vec<Vec<String>>,
    w: u32,
    h: u32,
    feed: Arc<Feed>,
    audio: Option<(std::net::TcpListener, Arc<crate::audio::Input>)>,
    what: &'static str,
) -> Proc {
    let stop = Arc::new(AtomicBool::new(false));
    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    if let Some((listener, input)) = audio {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            let sock = loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                    Err(_) => return,
                }
            };
            let _ = sock.set_nonblocking(false);
            let mut sock = sock;
            let mut buf = vec![0u8; 3840 * 4];
            let mut pending: Vec<u8> = Vec::new();
            let mut samples: Vec<f32> = Vec::new();
            while let Ok(n) = sock.read(&mut buf) {
                if n == 0 || stop.load(Ordering::Acquire) {
                    break;
                }
                pending.extend_from_slice(&buf[..n]);
                let usable = pending.len() / 8 * 8; // pares de muestras f32 (L,R)
                samples.clear();
                samples.extend(pending[..usable].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                pending.drain(..usable);
                input.push(&samples);
            }
        });
    }
    {
        let stop = stop.clone();
        let child_slot = child_slot.clone();
        std::thread::spawn(move || {
            let frame_len = (w * h * 4) as usize;
            let mut last_err = String::new();
            for args in variants {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let mut cmd = Command::new(&bin);
                cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
                no_window(&mut cmd);
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        feed.set_error(format!("No se pudo iniciar FFmpeg para {what}: {e}"));
                        return;
                    }
                };
                let mut out = child.stdout.take().unwrap();
                let err = child.stderr.take().unwrap();
                *child_slot.lock() = Some(child);
                let errors = Arc::new(Mutex::new(Vec::<String>::new()));
                {
                    let errors = errors.clone();
                    std::thread::spawn(move || {
                        for l in BufReader::new(err).lines().map_while(Result::ok) {
                            let mut e = errors.lock();
                            e.push(l);
                            if e.len() > 20 {
                                e.remove(0);
                            }
                        }
                    });
                }
                let mut frames = 0u64;
                loop {
                    let mut buf = vec![0u8; frame_len];
                    if out.read_exact(&mut buf).is_err() {
                        break;
                    }
                    frames += 1;
                    feed.publish(FrameData { width: w, height: h, rgba: buf, fmt: 0 });
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                }
                if let Some(mut c) = child_slot.lock().take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                if stop.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
                last_err = errors.lock().iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
                if frames > 0 {
                    // funcionó y luego se cortó (cámara desconectada / vídeo terminado)
                    if what == "el vídeo" && last_err.is_empty() {
                        return; // fin del archivo sin bucle: se queda el último frame
                    }
                    feed.set_error(format!("Se interrumpió {what}: {last_err}"));
                    return;
                }
            }
            feed.set_error(format!("No se pudo abrir {what}: {}", if last_err.is_empty() { "sin datos".into() } else { last_err }));
        });
    }
    Proc { stop, child: child_slot, audio_id: None }
}

fn ffprobe_path(ffmpeg: &str) -> String {
    let p = std::path::Path::new(ffmpeg);
    match p.file_name().and_then(|n| n.to_str()) {
        Some(n) if n.eq_ignore_ascii_case("ffmpeg.exe") => p.with_file_name("ffprobe.exe").to_string_lossy().into_owned(),
        _ => ffmpeg.replace("ffmpeg", "ffprobe"),
    }
}

/// (ancho, alto, tiene_audio) de un archivo multimedia.
fn probe(ffmpeg: &str, path: &std::path::Path) -> Result<(u32, u32, bool), String> {
    let mut cmd = Command::new(ffprobe_path(ffmpeg));
    cmd.args(["-v", "error", "-show_entries", "stream=codec_type,width,height", "-of", "compact=p=0:nk=0"]).arg(path).stdout(Stdio::piped()).stderr(Stdio::piped());
    no_window(&mut cmd);
    let out = cmd.output().map_err(|e| format!("No se encontró ffprobe (viene con FFmpeg): {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut w, mut h, mut audio) = (0, 0, false);
    for line in text.lines() {
        let kv: HashMap<&str, &str> = line.split('|').filter_map(|p| p.split_once('=')).collect();
        match kv.get("codec_type") {
            Some(&"video") if w == 0 => {
                w = kv.get("width").and_then(|v| v.parse().ok()).unwrap_or(0);
                h = kv.get("height").and_then(|v| v.parse().ok()).unwrap_or(0);
            }
            Some(&"audio") => audio = true,
            _ => {}
        }
    }
    if w == 0 || h == 0 {
        let err = String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("").to_string();
        return Err(format!("El archivo no tiene vídeo legible. {err}"));
    }
    Ok((w, h, audio))
}

/// Cámaras DirectShow disponibles (nombres).
pub fn list_cameras(ffmpeg: &str) -> Vec<String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]).stdout(Stdio::null()).stderr(Stdio::piped());
    no_window(&mut cmd);
    let Ok(out) = cmd.output() else { return Vec::new() };
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.trim_end().ends_with("(video)"))
        .filter_map(|l| {
            let a = l.find('"')?;
            let b = l.rfind('"')?;
            (b > a).then(|| l[a + 1..b].to_string())
        })
        .collect()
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
