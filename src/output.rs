//! Salidas: un único FFmpeg codifica (NV12 crudo por stdin + audio por TCP) y entrega MPEG-TS;
//! la grabación es un FFmpeg que solo copia esos paquetes (sin volver a codificar).
//! La emisión a rtmp:// y rtmps:// usa nuestro propio cliente RTMP (rtmp.rs): una conexión por
//! destino con reconexión automática, como OBS. Otros destinos (archivos, srt://…) usan FFmpeg.

use crate::config::{Destination, Encoder, Settings};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

pub type Frame = Arc<Vec<u8>>;

/// ¿Hay emisión / grabación en marcha? (si la app se cae, se reinicia y la retoma)
pub static LIVE_STREAM: AtomicBool = AtomicBool::new(false);
pub static LIVE_RECORD: AtomicBool = AtomicBool::new(false);

fn set_live(kind: Kind, on: bool) {
    match kind {
        Kind::Stream => LIVE_STREAM.store(on, Ordering::Release),
        Kind::Record => LIVE_RECORD.store(on, Ordering::Release),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Stream,
    Record,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Stream => "EMISIÓN",
            Kind::Record => "GRABACIÓN",
        }
    }
}

/// Reparte cada frame del compositor a las salidas activas.
/// Frame con el momento real en que se produjo (para sincronizar vídeo y audio).
type Stamped = (Instant, Frame);

#[derive(Default)]
pub struct OutputHub {
    sinks: Mutex<Vec<(Kind, Sender<Stamped>)>>,
    audio_sinks: Mutex<Vec<(Kind, Sender<Stamped>)>>,
    pub dropped: AtomicU64,
    pub audio_dropped: AtomicU64,
}

impl OutputHub {
    pub fn active(&self) -> bool {
        !self.sinks.lock().is_empty()
    }
    pub fn push(&self, f: Frame) {
        let now = Instant::now();
        for (_, tx) in self.sinks.lock().iter() {
            crate::diag::queue(crate::diag::Stage::HubVideo, tx.len());
            if let Err(TrySendError::Full(_)) = tx.try_send((now, f.clone())) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                crate::diag::event(crate::diag::Stage::HubVideo, 0, 1);
            }
        }
    }
    pub fn audio_active(&self) -> bool {
        !self.audio_sinks.lock().is_empty()
    }
    /// Bloque de audio f32le estéreo 48 kHz del mezclador.
    pub fn push_audio(&self, f: Frame) {
        let now = Instant::now();
        for (_, tx) in self.audio_sinks.lock().iter() {
            crate::diag::queue(crate::diag::Stage::HubAudio, tx.len());
            if let Err(TrySendError::Full(_)) = tx.try_send((now, f.clone())) {
                self.audio_dropped.fetch_add(1, Ordering::Relaxed);
                crate::diag::event(crate::diag::Stage::HubAudio, 0, 1);
            }
        }
    }
    /// Conecta el codificador (vídeo y audio a la vez para que empiecen sincronizados).
    fn set(&self, tx: Sender<Stamped>, atx: Sender<Stamped>) {
        let mut v = self.sinks.lock();
        let mut a = self.audio_sinks.lock();
        *v = vec![(Kind::Stream, tx)];
        *a = vec![(Kind::Stream, atx)];
    }
    fn clear(&self) {
        self.sinks.lock().clear();
        self.audio_sinks.lock().clear();
    }
}

#[derive(Default, Clone)]
pub struct Stats {
    pub frame: u64,
    pub fps: f32,
    pub bitrate: Option<f32>,
    pub speed: String,
    pub drop: u64,
    pub dup: u64,
    pub out_time: String,
}

#[derive(Clone)]
pub struct LogLine {
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

pub struct Session {
    pub kind: Kind,
    pub started: Instant,
    pub stats: Arc<Mutex<Stats>>,
    pub file: Option<PathBuf>,
    pub dest_errors: Arc<Mutex<HashSet<u64>>>,
    pub stopping: bool,
    finished: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    /// FFmpeg de esta salida (grabación, o emisión a destinos que no son RTMP)
    child: Option<Arc<Mutex<Child>>>,
}

/// Cuenta los hilos vivos de una sesión; cuando el último termina, la sesión ha terminado.
struct Alive {
    n: Arc<AtomicUsize>,
    finished: Arc<AtomicBool>,
}

impl Alive {
    fn new(finished: Arc<AtomicBool>) -> Self {
        Self { n: Arc::new(AtomicUsize::new(1)), finished }
    }
    fn another(&self) -> Self {
        self.n.fetch_add(1, Ordering::AcqRel);
        Self { n: self.n.clone(), finished: self.finished.clone() }
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        if self.n.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.finished.store(true, Ordering::Release);
        }
    }
}

pub struct Ended {
    pub kind: Kind,
    pub code: Option<i32>,
    pub expected: bool,
    pub file: Option<PathBuf>,
}

pub struct OutputManager {
    pub hub: Arc<OutputHub>,
    pub sessions: Vec<Session>,
    pub log: Arc<Mutex<VecDeque<LogLine>>>,
    pub last_recording: Option<PathBuf>,
    enc: Option<EncProc>,
}

pub fn ffmpeg_path(custom: &str) -> String {
    if !custom.trim().is_empty() && std::path::Path::new(custom.trim()).exists() {
        return custom.trim().to_string();
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join("ffmpeg.exe");
        if p.exists() {
            return p.to_string_lossy().into_owned();
        }
    }
    "ffmpeg".into()
}

fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
}

/// Codificadores H.264 disponibles en el FFmpeg encontrado.
static QSV_LOW_POWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Codificadores que funcionan de verdad: los de hardware se prueban codificando un frame (un
/// driver antiguo puede tener NVENC en la lista y fallar al abrirlo). Se prueban en paralelo.
pub fn available_encoders(custom: &str) -> (bool, Vec<Encoder>) {
    let ff = ffmpeg_path(custom);
    let mut cmd = Command::new(&ff);
    cmd.args(["-hide_banner", "-encoders"]).stdout(Stdio::piped()).stderr(Stdio::null());
    no_window(&mut cmd);
    let Ok(o) = cmd.output() else { return (false, vec![Encoder::X264]) };
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    let listed: Vec<Encoder> = Encoder::ALL.into_iter().filter(|e| s.contains(&format!(" {} ", e.ffmpeg_name()))).collect();
    let checks: Vec<_> = listed
        .into_iter()
        .map(|e| {
            let ff = ff.clone();
            std::thread::spawn(move || {
                if e == Encoder::X264 {
                    return Some(e);
                }
                let probe = |extra: &[&str]| {
                    let mut c = Command::new(&ff);
                    c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=640x360:r=30", "-frames:v", "3", "-c:v", e.ffmpeg_name()]);
                    c.args(extra).args(["-pix_fmt", "nv12", "-f", "null", "-"]);
                    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                    no_window(&mut c);
                    c.status().map(|st| st.success()).unwrap_or(false)
                };
                // QuickSync en modo de bajo consumo usa el bloque fijo de codificación en vez de los
                // núcleos gráficos (~4 veces menos carga de GPU); las Intel antiguas no lo tienen
                if e == Encoder::Qsv && probe(&["-low_power", "1"]) {
                    QSV_LOW_POWER.store(true, std::sync::atomic::Ordering::Relaxed);
                    return Some(e);
                }
                probe(&[]).then_some(e)
            })
        })
        .collect();
    let list: Vec<Encoder> = checks.into_iter().filter_map(|h| h.join().ok().flatten()).collect();
    (true, if list.is_empty() { vec![Encoder::X264] } else { list })
}

/// Argumentos del codificador indicado por su nombre en FFmpeg (para probarlo con otro que el elegido).
#[cfg_attr(not(feature = "libav"), allow(dead_code))]
pub(crate) fn video_args_for(s: &Settings, ffmpeg_name: &str) -> Vec<String> {
    let mut s = s.clone();
    s.encoder = Encoder::ALL.into_iter().find(|e| e.ffmpeg_name() == ffmpeg_name).unwrap_or(s.encoder);
    video_args(&s)
}

/// Estado del codificador interno (texto para la interfaz).
pub fn libav_status() -> String {
    #[cfg(feature = "libav")]
    return crate::libav::version();
    #[cfg(not(feature = "libav"))]
    "Esta compilación no incluye el codificador interno: se usa ffmpeg.exe".into()
}

/// Codificadores utilizables: con el codificador interno activo cuentan también los que abre él.
pub fn encoders_for(custom: &str, libav: bool) -> (bool, Vec<Encoder>) {
    let (found, mut list) = available_encoders(custom);
    if libav {
        for e in libav_encoders() {
            if !list.contains(&e) {
                list.push(e);
            }
        }
        list.sort_by_key(|e| Encoder::ALL.iter().position(|x| x == e));
    }
    (found, list)
}

/// Codificadores que funcionan con las bibliotecas internas (vacío si no están).
pub fn libav_encoders() -> Vec<Encoder> {
    #[cfg(feature = "libav")]
    return Encoder::ALL.into_iter().filter(|e| crate::libav::probe(e.ffmpeg_name())).collect();
    #[cfg(not(feature = "libav"))]
    Vec::new()
}

fn video_args(s: &Settings) -> Vec<String> {
    let fps = s.fps.max(1);
    let gop = (fps * s.keyframe_sec.max(1)).to_string();
    let br = format!("{}k", s.video_bitrate.max(300));
    // búfer de 1 s (como OBS): con 2 s el codificador podía pasarse más de la tasa en picos
    let buf = format!("{}k", s.video_bitrate.max(300));
    let common = ["-b:v", &br, "-maxrate", &br, "-bufsize", &buf, "-g", &gop, "-keyint_min", &gop];
    let mut a: Vec<String> = match s.encoder {
        // relleno CBR: si un tramo gasta poco (escena quieta, tirón) el codificador no «ahorra»
        // para gastarlo de golpe después; la tasa queda constante como piden las plataformas
        Encoder::Nvenc => vec!["-c:v", "h264_nvenc", "-preset", "p4", "-tune", "ll", "-rc", "cbr", "-cbr_padding", "1", "-forced-idr", "1"],
        Encoder::Qsv => {
            let lp = if QSV_LOW_POWER.load(std::sync::atomic::Ordering::Relaxed) { "1" } else { "0" };
            vec!["-c:v", "h264_qsv", "-preset", "veryfast", "-low_power", lp]
        }
        Encoder::Amf => vec!["-c:v", "h264_amf", "-quality", "speed", "-rc", "cbr", "-filler_data", "1"],
        Encoder::X264 => vec!["-c:v", "libx264", "-preset", &s.x264_preset, "-tune", "zerolatency", "-sc_threshold", "0", "-x264-params", "nal-hrd=cbr:force-cfr=1"],
    }
    .into_iter()
    .map(String::from)
    .collect();
    a.extend(common.iter().map(|x| x.to_string()));
    a
}

/// Versión principal de FFmpeg (None si no se pudo saber). Se recuerda por ruta.
fn ffmpeg_major(bin: &str) -> Option<u32> {
    static CACHE: Mutex<Vec<(String, Option<u32>)>> = Mutex::new(Vec::new());
    if let Some((_, v)) = CACHE.lock().iter().find(|(b, _)| b == bin) {
        return *v;
    }
    let mut cmd = Command::new(bin);
    cmd.arg("-version").stdout(Stdio::piped()).stderr(Stdio::null());
    no_window(&mut cmd);
    let out = cmd.output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let v = parse_ffmpeg_major(&out);
    CACHE.lock().push((bin.to_string(), v));
    v
}

/// «ffmpeg version 9.0.2-full_build…», «ffmpeg version n9.1-54-g…» -> 9. Las de desarrollo («N-12345-g…») dan None.
fn parse_ffmpeg_major(version_out: &str) -> Option<u32> {
    let v = version_out.lines().next()?.strip_prefix("ffmpeg version ")?;
    let v = v.strip_prefix('n').unwrap_or(v);
    v.split(['.', '-']).next()?.parse().ok()
}

fn input_args(s: &Settings, audio_port: u16, ffmpeg_major: Option<u32>) -> Vec<String> {
    let size = format!("{}x{}", s.width & !1, s.height & !1);
    let audio_url = format!("tcp://127.0.0.1:{audio_port}");
    [
        "-hide_banner", "-loglevel", "info", "-nostats", "-progress", "pipe:1",
        // el color se marca en la ENTRADA (el compositor ya entrega BT.709 rango limitado): marcarlo
        // en la salida hacía que FFmpeg convirtiera cada frame por CPU (~9 veces más CPU)
        "-f", "rawvideo", "-pix_fmt", "nv12", "-video_size", &size, "-framerate", &s.fps.to_string(),
        "-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
        "-thread_queue_size", "512", "-i", "pipe:0",
        // audio del mezclador: f32le estéreo 48 kHz por TCP local (stdin ya lo usa el vídeo)
        "-f", "f32le", "-ar", "48000", "-ac", "2", "-thread_queue_size", "1024", "-i", &audio_url,
        "-map", "0:v:0", "-map", "1:a:0",
    ]
    .iter()
    .map(|x| x.to_string())
    .collect::<Vec<_>>()
    .into_iter()
    // FFmpeg 9 solo admite -thread_queue_size en salidas: en una entrada da «Error parsing options
    // for input file pipe:0» (fallo de un tester). Las de desarrollo sin número se tratan como nuevas.
    .fold((Vec::new(), false), |(mut v, skip), a| {
        if skip {
            return (v, false);
        }
        if a == "-thread_queue_size" && ffmpeg_major.is_none_or(|m| m >= 9) {
            return (v, true);
        }
        v.push(a);
        (v, false)
    })
    .0
}

fn audio_args(s: &Settings) -> Vec<String> {
    ["-c:a", "aac", "-b:a", &format!("{}k", s.audio_bitrate), "-ar", "48000", "-ac", "2"].iter().map(|x| x.to_string()).collect()
}

/// Bytes libres para el usuario en la unidad de `dir`.
pub fn free_space(dir: &std::path::Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w: Vec<u16> = dir.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(windows::core::PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Por debajo de esto no se empieza a grabar; durante la grabación se cierra el archivo bien.
pub const MIN_FREE_START: u64 = 1 << 30; // 1 GB
pub const MIN_FREE_RUNNING: u64 = 300 << 20; // 300 MB

/// Comprueba la carpeta de grabaciones (existe o se puede crear, se puede escribir, hay
/// espacio) y devuelve un nombre de archivo que no existe todavía.
pub fn prepare_recording(dir: &std::path::Path, ext: &str) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("No se puede usar la carpeta de grabaciones «{}»: {e}. Elige otra en Ajustes.", dir.display()))?;
    let probe = dir.join(format!(".multicast-prueba-{}.tmp", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .and_then(|mut f| f.write_all(b"ok"))
        .map_err(|e| anyhow::anyhow!("No se puede escribir en la carpeta de grabaciones «{}» ({e}). Elige otra en Ajustes.", dir.display()))?;
    let _ = std::fs::remove_file(&probe);
    if let Some(free) = free_space(dir) {
        anyhow::ensure!(
            free >= MIN_FREE_START,
            "Queda muy poco espacio en el disco de las grabaciones ({} MB libres; hace falta al menos 1 GB). Libera espacio o elige otra carpeta.",
            free >> 20
        );
    }
    let stamp = timestamp();
    let mut path = dir.join(format!("MultiCast {stamp}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("MultiCast {stamp} ({n}).{ext}"));
        n += 1;
    }
    Ok(path)
}

fn mask(line: &str, secrets: &[String]) -> String {
    let mut l = line.to_string();
    for s in secrets {
        if s.len() > 3 {
            l = l.replace(s.as_str(), "••••••");
        }
    }
    l
}

impl OutputManager {
    pub fn new(hub: Arc<OutputHub>) -> Self {
        Self { hub, sessions: Vec::new(), log: Arc::new(Mutex::new(VecDeque::new())), last_recording: None, enc: None }
    }

    pub fn is_active(&self, kind: Kind) -> bool {
        self.sessions.iter().any(|s| s.kind == kind)
    }
    pub fn session(&self, kind: Kind) -> Option<&Session> {
        self.sessions.iter().find(|s| s.kind == kind)
    }

    pub fn push_log(&self, kind: Kind, level: Level, text: impl AsRef<str>) {
        push_line(&self.log, kind.label(), level, text.as_ref());
    }

    /// Arranca (si no está ya) el único codificador: recibe NV12 + audio y entrega H.264/AAC en
    /// MPEG-TS, que se reparte a la emisión y a la grabación sin volver a codificar.
    fn ensure_encoder(&mut self, s: &Settings) -> anyhow::Result<()> {
        if self.enc.as_ref().is_some_and(|e| !e.finished.load(Ordering::Acquire)) {
            return Ok(());
        }
        self.enc = None;
        let finished = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(Stats::default()));
        let subs: Subs = Arc::new(Mutex::new(Vec::new()));
        #[cfg(feature = "libav")]
        if s.libav {
            match self.start_libav(s, &finished, &stats, &subs) {
                Ok(()) => return Ok(()),
                Err(e) => push_line(&self.log, ENC_LABEL, Level::Warn, &format!("Codificador interno no disponible ({e}); se usa ffmpeg.exe")),
            }
        }
        #[cfg(not(feature = "libav"))]
        if s.libav {
            push_line(&self.log, ENC_LABEL, Level::Warn, "Esta compilación no incluye el codificador interno; se usa ffmpeg.exe");
        }
        let audio_l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let ts_l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let bin = ffmpeg_path(&s.ffmpeg_path);
        let mut args = input_args(s, audio_l.local_addr()?.port(), ffmpeg_major(&bin));
        args.extend(video_args(s));
        args.extend(audio_args(s));
        args.extend(["-f".into(), "mpegts".into(), "-mpegts_flags".into(), "+resend_headers".into()]);
        args.push(format!("tcp://127.0.0.1:{}", ts_l.local_addr()?.port()));

        let mut cmd = Command::new(&bin);
        cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        no_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("No se pudo iniciar FFmpeg ({bin}): {e}. Instálalo o indica su ruta en Ajustes."))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let child = Arc::new(Mutex::new(child));

        // Sincronía: el codificador numera los fotogramas y las muestras de audio, así que ambos
        // deben seguir el MISMO reloj real. Cada frame llega con su hora: si el compositor se
        // atrasa (cambio de escena pesado) se repite el último fotograma; si sobran, se omiten.
        // El audio igual: huecos -> silencio, adelantos -> se descarta. Así nunca se desfasan.
        let (tx, atx, t0, sync) = self.spawn_inputs(s, Box::new(stdin), AudioDst::Tcp(audio_l), &finished);
        // salida codificada: se reparte a las salidas activas
        {
            let (subs, log) = (subs.clone(), self.log.clone());
            std::thread::spawn(move || {
                crate::diag::name_thread("ffmpeg-salida-reparto");
                if let Some(sock) = accept_timeout(&ts_l) {
                    distribute(sock, &subs, &log);
                }
                subs.lock().clear(); // fin del codificador: cierra las entradas de las salidas
            });
        }
        let _ = (t0, sync);
        std::thread::spawn({
            let stats = stats.clone();
            move || read_progress(stdout, &stats)
        });
        {
            let (log, finished, child) = (self.log.clone(), finished.clone(), child.clone());
            std::thread::spawn(move || {
                for raw in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let line = raw.trim();
                    if !line.is_empty() {
                        push_line(&log, ENC_LABEL, level_of(line), line);
                    }
                }
                let _ = wait_exit(&child);
                finished.store(true, Ordering::Release);
            });
        }
        self.hub.set(tx, atx);
        push_line(&self.log, ENC_LABEL, Level::Info, &format!("Codificador iniciado con {bin} ({}x{} @ {} fps, {})", s.width, s.height, s.fps, s.encoder.label()));
        self.enc = Some(EncProc { stats, finished, subs, child: Some(child) });
        Ok(())
    }

    /// Codificador interno: mismas entradas (con la misma sincronía) y el mismo MPEG-TS de salida.
    #[cfg(feature = "libav")]
    fn start_libav(&mut self, s: &Settings, finished: &Arc<AtomicBool>, stats: &Arc<Mutex<Stats>>, subs: &Subs) -> anyhow::Result<()> {
        let (reader, writer) = std::io::pipe()?;
        let (enc, warns) = crate::libav::LibEnc::new(s, &video_args(s), Box::new(writer), stats.clone(), finished.clone())?;
        for w in warns {
            push_line(&self.log, ENC_LABEL, Level::Warn, &w);
        }
        {
            let (subs, log) = (subs.clone(), self.log.clone());
            std::thread::spawn(move || {
                crate::diag::name_thread("libav-salida-reparto");
                distribute(reader, &subs, &log);
                subs.lock().clear();
            });
        }
        let (tx, atx, _, _) = self.spawn_inputs(s, Box::new(crate::libav::VideoIn(enc.clone())), AudioDst::Lib(Box::new(crate::libav::AudioIn(enc))), finished);
        self.hub.set(tx, atx);
        push_line(&self.log, ENC_LABEL, Level::Info, &format!("Codificador interno iniciado: {} ({}x{} @ {} fps, {})", crate::libav::version(), s.width, s.height, s.fps, s.encoder.label()));
        self.enc = Some(EncProc { stats: stats.clone(), finished: finished.clone(), subs: subs.clone(), child: None });
        Ok(())
    }

    /// Hilos de entrada (vídeo y audio con la sincronía A/V) hacia el codificador que sea.
    #[allow(clippy::type_complexity)]
    fn spawn_inputs(&self, s: &Settings, video: Box<dyn Write + Send>, audio: AudioDst, finished: &Arc<AtomicBool>) -> (Sender<Stamped>, Sender<Stamped>, Arc<std::sync::OnceLock<Instant>>, Arc<SyncStats>) {
        let stdin = video;
        let t0: Arc<std::sync::OnceLock<Instant>> = Arc::new(std::sync::OnceLock::new());
        let sync = Arc::new(SyncStats::default());
        let (tx, rx): (Sender<Stamped>, Receiver<Stamped>) = bounded(s.fps.clamp(8, 60) as usize);
        {
            let (t0, sync) = (t0.clone(), sync.clone());
            let period = 1.0 / s.fps.max(1) as f64;
            std::thread::spawn(move || {
                crate::diag::name_thread("ffmpeg-entrada-video");
                let mut stdin = stdin;
                let Ok((first_t, first)) = rx.recv() else { return };
                let _ = t0.set(first_t);
                if stdin.write_all(&first).is_err() {
                    return;
                }
                let mut last = first;
                let mut next = 1u64; // índice del próximo fotograma a escribir
                use crate::diag::{self, Stage};
                while let Ok((t, f)) = rx.recv() {
                    let idx = (t.saturating_duration_since(first_t).as_secs_f64() / period).round() as u64;
                    if idx < next {
                        sync.video_skip.fetch_add(1, Ordering::Relaxed);
                        diag::event(Stage::FfVideoOmitidos, 1, 0);
                        continue; // llegó otro para el mismo hueco
                    }
                    // hueco (el compositor se atrasó): repetir el último fotograma
                    let gap = (idx - next).min(600);
                    for _ in 0..gap {
                        let tw = diag::now();
                        if stdin.write_all(&last).is_err() {
                            return;
                        }
                        diag::since_bytes(Stage::FfVideo, tw, last.len());
                    }
                    sync.video_dup.fetch_add(gap, Ordering::Relaxed);
                    diag::event(Stage::FfVideoRepetidos, gap, 0);
                    let tw = diag::now();
                    if stdin.write_all(&f).is_err() {
                        return;
                    }
                    diag::since_bytes(Stage::FfVideo, tw, f.len());
                    last = f;
                    next = idx + 1;
                }
            });
        }
        // audio del mezclador por TCP local
        let (atx, arx): (Sender<Stamped>, Receiver<Stamped>) = bounded(300);
        {
            let log = self.log.clone();
            let (t0, sync) = (t0.clone(), sync.clone());
            std::thread::spawn(move || {
                crate::diag::name_thread("ffmpeg-entrada-audio");
                let mut sock: Box<dyn Write + Send> = match audio {
                    AudioDst::Tcp(audio_l) => {
                        let Some(sock) = accept_timeout(&audio_l) else {
                            push_line(&log, ENC_LABEL, Level::Error, "FFmpeg no abrió la entrada de audio");
                            while arx.recv().is_ok() {}
                            return;
                        };
                        let _ = sock.set_nodelay(true);
                        Box::new(TcpAudio(sock))
                    }
                    AudioDst::Lib(w) => w,
                };
                const RATE: f64 = 48000.0;
                const TOL: i64 = 4800; // 100 ms
                let silence = vec![0u8; 4800 * 8];
                let mut written: i64 = 0; // muestras (por canal) ya enviadas
                while let Ok((t, f)) = arx.recv() {
                    let Some(&start) = t0.get() else { continue }; // antes del primer fotograma
                    let n = (f.len() / 8) as i64;
                    // el bloque termina en `t`: su primera muestra va en esta posición
                    let pos = (t.saturating_duration_since(start).as_secs_f64() * RATE) as i64 - n;
                    if pos + n <= 0 {
                        continue;
                    }
                    if written < pos - TOL {
                        let mut fill = (pos - written).min(48000 * 5);
                        sync.audio_fill.fetch_add(fill as u64, Ordering::Relaxed);
                        written += fill;
                        while fill > 0 {
                            let k = fill.min(4800) as usize;
                            if sock.write_all(&silence[..k * 8]).is_err() {
                                return;
                            }
                            fill -= k as i64;
                        }
                    } else if written > pos + TOL {
                        sync.audio_drop.fetch_add(n as u64, Ordering::Relaxed);
                        continue;
                    }
                    let tw = crate::diag::now();
                    if sock.write_all(&f).is_err() {
                        break;
                    }
                    crate::diag::since_bytes(crate::diag::Stage::FfAudio, tw, f.len());
                    written += n;
                }
                drop(sock); // cierra la entrada de audio
            });
        }
        // informe de correcciones de sincronía (cada minuto, solo si hubo)
        {
            let (log, sync, fps) = (self.log.clone(), sync.clone(), s.fps.max(1));
            let finished = finished.clone();
            std::thread::spawn(move || {
                let mut prev = [0u64; 4];
                while !finished.load(Ordering::Acquire) {
                    for _ in 0..60 {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        if finished.load(Ordering::Acquire) {
                            break;
                        }
                    }
                    let now = sync.snapshot();
                    let d: Vec<u64> = now.iter().zip(prev).map(|(a, b)| a - b).collect();
                    if d.iter().any(|&x| x > 0) {
                        push_line(&log, ENC_LABEL, Level::Info, &format!(
                            "sincronía A/V mantenida: {} fotogramas repetidos y {} omitidos ({} ms); audio +{} ms de silencio, −{} ms descartados",
                            d[0], d[1], (d[0] as i64 - d[1] as i64) * 1000 / fps as i64, d[2] / 48, d[3] / 48
                        ));
                    }
                    prev = now;
                }
            });
        }
        (tx, atx, t0, sync)
    }

    pub fn start(&mut self, kind: Kind, s: &Settings, dests: &[Destination]) -> anyhow::Result<()> {
        if self.is_active(kind) {
            return Ok(());
        }
        // FFmpeg de salida: copia lo ya codificado (casi no gasta CPU)
        let mut args: Vec<String> = ["-hide_banner", "-loglevel", "info", "-nostats", "-progress", "pipe:1", "-f", "mpegts", "-i", "pipe:0", "-map", "0", "-c", "copy"]
            .map(String::from)
            .to_vec();
        let mut secrets = Vec::new();
        let mut file = None;
        let mut slave_map: Vec<(u64, String)> = Vec::new();
        let mut rtmp_dests: Vec<(u64, String, crate::rtmp::Target)> = Vec::new();
        let mut need_ffmpeg = true;
        // las mismas salidas para la copia dentro del proceso: (destino, url, formato, opciones)
        #[allow(clippy::type_complexity)]
        let mut remux_outs: Vec<(Option<u64>, String, &'static str, Vec<(&'static str, &'static str)>)> = Vec::new();
        match kind {
            Kind::Stream => {
                let active: Vec<&Destination> = dests.iter().filter(|d| d.enabled).collect();
                anyhow::ensure!(!active.is_empty(), "Activa al menos un destino en \"Destinos\".");
                let missing: Vec<&str> = active.iter().filter(|d| d.server.trim().is_empty() || d.key.trim().is_empty()).map(|d| d.name.as_str()).collect();
                anyhow::ensure!(missing.is_empty(), "Falta servidor o clave en: {}", missing.join(", "));
                let mut slaves = Vec::new();
                for d in active {
                    secrets.push(d.key.trim().to_string());
                    let server = d.server_url();
                    let lower = server.to_ascii_lowercase();
                    if lower.starts_with("rtmp://") || lower.starts_with("rtmps://") {
                        let t = crate::rtmp::parse_target(&server, &d.key).map_err(|e| anyhow::anyhow!("Destino \"{}\": {e}", d.name))?;
                        rtmp_dests.push((d.id, d.name.clone(), t));
                        continue;
                    }
                    let url = d.url();
                    anyhow::ensure!(!url.contains(['|', '[', ']']), "La URL de \"{}\" contiene caracteres no válidos (| [ ]).", d.name);
                    remux_outs.push((Some(d.id), url.clone(), "flv", vec![("flvflags", "no_duration_filesize")]));
                    slave_map.push((d.id, server));
                    slaves.push(format!("[f=flv:onfail=ignore:flvflags=no_duration_filesize:bsfs/a=aac_adtstoasc]{url}"));
                }
                need_ffmpeg = !slaves.is_empty();
                // dentro de `tee` FFmpeg no traduce el código de códec de MPEG-TS al de FLV: se fija
                // a mano (H.264 = 7, AAC = 10) o FLV rechaza la cabecera
                args.extend(["-tag:v", "7", "-tag:a", "10", "-f", "tee"].map(String::from));
                args.push(slaves.join("|"));
            }
            Kind::Record => {
                let ext = if s.record_mkv { "mkv" } else { "mp4" };
                let path = prepare_recording(&s.record_path, ext)?;
                args.extend(["-bsf:a", "aac_adtstoasc"].map(String::from));
                if !s.record_mkv {
                    args.extend(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"].map(String::from));
                }
                args.push("-n".into()); // nunca sobrescribir un archivo existente
                let opts = if s.record_mkv { vec![] } else { vec![("movflags", "+frag_keyframe+empty_moov+default_base_moof")] };
                remux_outs.push((None, path.to_string_lossy().into_owned(), if s.record_mkv { "matroska" } else { "mp4" }, opts));
                args.push(path.to_string_lossy().into_owned());
                file = Some(path);
            }
        }
        self.ensure_encoder(s)?;

        let stats = Arc::new(Mutex::new(Stats::default()));
        let dest_errors = Arc::new(Mutex::new(HashSet::new()));
        let finished = Arc::new(AtomicBool::new(false));
        let exit_code = Arc::new(Mutex::new(None));
        let alive = Alive::new(finished.clone());
        let enc_stats = self.enc.as_ref().map(|e| e.stats.clone());

        let mut stdin: Option<Box<dyn Write + Send>> = None;
        let mut child_arc = None;
        #[cfg(feature = "libav")]
        let in_process = need_ffmpeg && s.libav && crate::libav::available();
        #[cfg(not(feature = "libav"))]
        let in_process = false;
        #[cfg(not(feature = "libav"))]
        let _ = &remux_outs;
        #[cfg(feature = "libav")]
        if in_process {
            let (reader, writer) = std::io::pipe()?;
            stdin = Some(Box::new(writer));
            let outs = remux_outs.into_iter().map(|(id, url, format, opts)| crate::libav::RemuxOut { id, url, format, opts }).collect();
            let (log, errs, exit_code, secrets, guard) = (self.log.clone(), dest_errors.clone(), exit_code.clone(), secrets.clone(), alive.another());
            let (stats, enc, native) = (stats.clone(), enc_stats.clone(), !rtmp_dests.is_empty());
            std::thread::spawn(move || {
                crate::diag::name_thread("libav-copia");
                let _guard = guard;
                let on_err = |id: Option<u64>, e: String| {
                    if let Some(id) = id {
                        errs.lock().insert(id);
                    }
                    push_line(&log, kind.label(), Level::Error, &mask(&e, &secrets));
                };
                // estadísticas de esta salida (con destinos RTMP propios las lleva la emisión)
                let (t0, mut bytes, mut tick) = (Instant::now(), 0usize, Instant::now());
                let mut on_bytes = |n: usize| {
                    bytes += n;
                    if native || tick.elapsed().as_secs_f32() < 1.0 {
                        return;
                    }
                    tick = Instant::now();
                    let el = t0.elapsed();
                    let t = el.as_secs();
                    let mut st = Stats { bitrate: (el.as_secs_f32() > 2.0).then(|| bytes as f32 * 8.0 / 1000.0 / el.as_secs_f32()), ..Default::default() };
                    st.out_time = format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60);
                    if let Some(e) = &enc {
                        let e = e.lock();
                        (st.frame, st.fps, st.speed, st.drop, st.dup) = (e.frame, e.fps, e.speed.clone(), e.drop, e.dup);
                    }
                    *stats.lock() = st;
                };
                let ok = crate::libav::remux(Box::new(reader), outs, &on_err, &mut on_bytes);
                *exit_code.lock() = Some(if ok { 0 } else { 1 });
            });
        }
        if need_ffmpeg && !in_process {
            let bin = ffmpeg_path(&s.ffmpeg_path);
            let mut cmd = Command::new(&bin);
            cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            no_window(&mut cmd);
            let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("No se pudo iniciar FFmpeg ({bin}): {e}. Instálalo o indica su ruta en Ajustes."))?;
            stdin = child.stdin.take().map(|x| Box::new(x) as Box<dyn Write + Send>);
            let stdout = child.stdout.take().unwrap();
            let stderr = child.stderr.take().unwrap();
            let child = Arc::new(Mutex::new(child));
            child_arc = Some(child.clone());
            {
                // FPS, velocidad y frames perdidos son del codificador; tasa y tiempo, de esta salida
                let stats = stats.clone();
                let enc = enc_stats.clone();
                let native = !rtmp_dests.is_empty();
                std::thread::spawn(move || {
                    let own = Arc::new(Mutex::new(Stats::default()));
                    let own2 = own.clone();
                    let stats2 = stats.clone();
                    let merge = move || {
                        if native {
                            return; // las estadísticas las lleva la emisión propia
                        }
                        let mut st = own2.lock().clone();
                        if let Some(e) = &enc {
                            let e = e.lock();
                            (st.fps, st.speed, st.drop, st.dup) = (e.fps, e.speed.clone(), e.drop, e.dup);
                        }
                        *stats2.lock() = st;
                    };
                    read_progress_then(stdout, &own, merge);
                });
            }
            {
                let log = self.log.clone();
                let errs = dest_errors.clone();
                let exit_code = exit_code.clone();
                let secrets = secrets.clone();
                let guard = alive.another();
                std::thread::spawn(move || {
                    let _guard = guard;
                    for raw in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let line = mask(raw.trim(), &secrets);
                        if line.is_empty() {
                            continue;
                        }
                        let level = level_of(&line);
                        if level == Level::Error && line.contains("Slave '") {
                            for (id, server) in &slave_map {
                                if line.contains(&mask(server, &secrets)) {
                                    errs.lock().insert(*id);
                                }
                            }
                        }
                        push_line(&log, kind.label(), level, &line);
                    }
                    *exit_code.lock() = wait_exit(&child);
                });
            }
        }

        // destinos RTMP propios: un hilo y una cola por destino
        let mut feeds = Vec::new();
        for (id, name, target) in rtmp_dests {
            let (dtx, drx) = bounded::<(Instant, Arc<crate::rtmp::Media>)>(600);
            let online = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            feeds.push(DestFeed { name: name.clone(), tx: dtx, online: online.clone(), done: done.clone(), dropping: false, dropped: 0, last_warn: None });
            let info = StreamInfo { width: s.width & !1, height: s.height & !1, fps: s.fps, vkbps: s.video_bitrate, akbps: s.audio_bitrate };
            let (log, errs, secrets, guard) = (self.log.clone(), dest_errors.clone(), secrets.clone(), alive.another());
            std::thread::Builder::new()
                .name(format!("rtmp {name}"))
                .spawn(move || {
                    let _guard = guard;
                    run_destination(id, &name, &target, &drx, &info, &log, &errs, &secrets, &online);
                    done.store(true, Ordering::Release);
                })
                .expect("hilo rtmp");
        }

        // paquetes del codificador -> FFmpeg de salida y/o destinos propios (~8 s de margen)
        let (tx, rx): (Sender<Frame>, Receiver<Frame>) = bounded(4000);
        {
            let log = self.log.clone();
            let stats = stats.clone();
            let enc = enc_stats.clone();
            let guard = alive;
            let native = !feeds.is_empty();
            let rec_dir = file.as_ref().and_then(|f| f.parent().map(|p| p.to_path_buf()));
            std::thread::spawn(move || {
                crate::diag::name_thread("salida-sesion");
                let mut disk_check = Instant::now();
                let _guard = guard;
                let mut stdin = stdin;
                let mut feeds = feeds;
                let mut demux = crate::rtmp::TsDemux::default();
                let started = Instant::now();
                let mut tick = Instant::now();
                // tasa real: bytes por tiempo DEL VÍDEO (no del reloj: tras un tirón el codificador
                // entrega varios fotogramas de golpe y salían picos falsos), medida de fotograma
                // clave a fotograma clave (el clave pesa mucho: por segundos sueltos la tasa oscila)
                let mut gops: VecDeque<(usize, i64)> = VecDeque::new();
                let (mut gop_bytes, mut gop_start) = (0usize, None::<i64>);
                while let Ok(f) = rx.recv() {
                    crate::diag::queue(crate::diag::Stage::SalidaSesion, rx.len());
                    // disco casi lleno: cerrar el archivo bien (FFmpeg lo finaliza) antes de que falle
                    if let Some(dir) = &rec_dir
                        && stdin.is_some()
                        && disk_check.elapsed().as_secs() >= 5
                    {
                        disk_check = Instant::now();
                        if free_space(dir).is_some_and(|f| f < MIN_FREE_RUNNING) {
                            push_line(&log, "GRABACIÓN", Level::Error, "Disco casi lleno (menos de 300 MB): se detiene la grabación para no perder el archivo");
                            stdin = None;
                            if feeds.is_empty() {
                                break; // grabación: sin nada más que hacer, la sesión termina
                            }
                        }
                    }
                    let tw = crate::diag::now();
                    if let Some(si) = stdin.as_mut()
                        && si.write_all(&f).is_err()
                    {
                        stdin = None;
                    }
                    if stdin.is_some() {
                        crate::diag::since_bytes(crate::diag::Stage::Grabacion, tw, f.len());
                    }
                    if !feeds.is_empty() {
                        demux.push(&f, &mut |m| {
                            if let crate::rtmp::Media::Video { dts, key: true, .. } = &m {
                                if let Some(st) = gop_start
                                    && *dts > st
                                {
                                    gops.push_back((gop_bytes, *dts - st));
                                    if gops.len() > 2 {
                                        gops.pop_front();
                                    }
                                }
                                (gop_bytes, gop_start) = (0, Some(*dts));
                            }
                            gop_bytes += m.len();
                            let m = Arc::new(m);
                            for d in feeds.iter_mut() {
                                d.offer(&m, &log);
                            }
                        });
                        feeds.retain(|d| !d.gone());
                    }
                    if feeds.is_empty() && stdin.is_none() {
                        break; // no queda ningún destino
                    }
                    if native && tick.elapsed().as_secs_f32() >= 1.0 {
                        let (total, span) = gops.iter().fold((0usize, 0i64), |a, g| (a.0 + g.0, a.1 + g.1));
                        let br = (span > 9000).then(|| total as f32 * 8.0 / 1000.0 / (span as f32 / 90000.0));
                        let mut st = Stats { bitrate: br, ..Default::default() };
                        let t = started.elapsed().as_secs();
                        st.out_time = format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60);
                        if let Some(e) = &enc {
                            let e = e.lock();
                            (st.frame, st.fps, st.speed, st.drop, st.dup) = (e.frame, e.fps, e.speed.clone(), e.drop, e.dup);
                        }
                        *stats.lock() = st;
                        tick = Instant::now();
                    }
                }
                drop(stdin); // cierra la tubería -> FFmpeg termina limpio
            });
        }
        if let Some(e) = &self.enc {
            e.subs.lock().push(Sub { kind, tx, started: false });
        }
        self.push_log(kind, Level::Info, format!("Iniciado ({}x{} @ {} fps, {}; codificador compartido)", s.width, s.height, s.fps, s.encoder.label()));
        self.sessions.push(Session { kind, started: Instant::now(), stats, file, dest_errors, stopping: false, finished, exit_code, child: child_arc });
        set_live(kind, true);
        Ok(())
    }

    /// Sin salidas activas, el codificador se para (cierra su entrada y termina limpio).
    fn release_encoder_if_idle(&mut self) {
        if self.sessions.iter().all(|s| s.stopping) {
            self.hub.clear();
            if let Some(e) = self.enc.take() {
                let (Some(child), finished) = (e.child.clone(), e.finished.clone()) else { return };
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    if !finished.load(Ordering::Acquire) {
                        let _ = child.lock().kill();
                    }
                });
            }
        }
    }

    pub fn stop(&mut self, kind: Kind) {
        set_live(kind, false);
        if let Some(e) = &self.enc {
            e.subs.lock().retain(|s| s.kind != kind); // suelta el Sender -> la salida cierra stdin
        }
        if let Some(s) = self.sessions.iter_mut().find(|s| s.kind == kind) {
            s.stopping = true;
            let Some(child) = s.child.clone() else { return self.release_encoder_if_idle() };
            let finished = s.finished.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(10));
                if !finished.load(Ordering::Acquire) {
                    let _ = child.lock().kill();
                }
            });
        }
        self.release_encoder_if_idle();
    }

    /// Recoge las sesiones que terminaron (llamar cada frame de la interfaz).
    pub fn poll_ended(&mut self) -> Vec<Ended> {
        let mut ended = Vec::new();
        let mut i = 0;
        while i < self.sessions.len() {
            if self.sessions[i].finished.load(Ordering::Acquire) {
                let s = self.sessions.remove(i);
                set_live(s.kind, false);
                if let Some(e) = &self.enc {
                    e.subs.lock().retain(|x| x.kind != s.kind);
                }
                let code = *s.exit_code.lock();
                if s.kind == Kind::Record && s.file.is_some() {
                    self.last_recording = s.file.clone();
                }
                let lvl = if s.stopping { Level::Info } else { Level::Error };
                if s.child.is_some() {
                    self.push_log(s.kind, lvl, format!("FFmpeg terminó (código {code:?})"));
                } else {
                    let msg = match (s.kind, s.stopping) {
                        (Kind::Record, true) => "Grabación detenida",
                        (Kind::Record, false) => "La grabación terminó por un error",
                        (_, true) => "Emisión detenida",
                        _ => "La emisión terminó: no queda ningún destino conectado",
                    };
                    self.push_log(s.kind, lvl, msg);
                }
                ended.push(Ended { kind: s.kind, code, expected: s.stopping, file: s.file });
            } else {
                i += 1;
            }
        }
        if !ended.is_empty() {
            self.release_encoder_if_idle();
        }
        ended
    }

    pub fn stop_all(&mut self) {
        for k in [Kind::Stream, Kind::Record] {
            self.stop(k);
        }
    }
}

const ENC_LABEL: &str = "CODIFICADOR";

#[derive(Default)]
struct SyncStats {
    video_dup: AtomicU64,
    video_skip: AtomicU64,
    audio_fill: AtomicU64,
    audio_drop: AtomicU64,
}

impl SyncStats {
    fn snapshot(&self) -> [u64; 4] {
        [self.video_dup.load(Ordering::Relaxed), self.video_skip.load(Ordering::Relaxed), self.audio_fill.load(Ordering::Relaxed), self.audio_drop.load(Ordering::Relaxed)]
    }
}

struct StreamInfo {
    width: u32,
    height: u32,
    fps: u32,
    vkbps: u32,
    akbps: u32,
}

/// Cola hacia un destino RTMP. Si se llena (red lenta) se descarta hasta el próximo fotograma
/// clave, como hace OBS, para que el resto de destinos y la grabación no se vean afectados.
struct DestFeed {
    name: String,
    tx: Sender<(Instant, Arc<crate::rtmp::Media>)>,
    online: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    dropping: bool,
    dropped: u64,
    last_warn: Option<Instant>,
}

impl DestFeed {
    fn gone(&self) -> bool {
        // el hilo del destino terminó (se rindió): nadie recibe ya
        self.done.load(Ordering::Acquire)
    }
    fn offer(&mut self, m: &Arc<crate::rtmp::Media>, log: &Mutex<VecDeque<LogLine>>) {
        if self.dropping && !m.is_key() {
            self.dropped += 1;
            crate::diag::event(crate::diag::Stage::RtmpCola, 0, 1);
            return;
        }
        match self.tx.try_send((Instant::now(), m.clone())) {
            Ok(()) => {
                if self.dropping && self.online.load(Ordering::Relaxed) && self.dropped > 0 {
                    push_line(log, "EMISIÓN", Level::Warn, &format!("{}: la conexión no daba abasto, se descartaron {} paquetes", self.name, self.dropped));
                }
                self.dropping = false;
                self.dropped = 0;
            }
            Err(TrySendError::Full(_)) => {
                if self.online.load(Ordering::Relaxed) && self.last_warn.is_none_or(|t| t.elapsed().as_secs() >= 10) {
                    push_line(log, "EMISIÓN", Level::Warn, &format!("{}: la subida de internet no da abasto; se descartan fotogramas (baja la tasa de bits si pasa a menudo)", self.name));
                    self.last_warn = Some(Instant::now());
                }
                self.dropping = true;
                self.dropped += 1;
                crate::diag::event(crate::diag::Stage::RtmpCola, 0, 1);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// Emite a un destino RTMP y se reconecta sola si se corta (espera 2, 4, 8, 15 s…).
#[allow(clippy::too_many_arguments)]
fn run_destination(
    id: u64,
    name: &str,
    target: &crate::rtmp::Target,
    rx: &Receiver<(Instant, Arc<crate::rtmp::Media>)>,
    info: &StreamInfo,
    log: &Mutex<VecDeque<LogLine>>,
    errs: &Mutex<HashSet<u64>>,
    secrets: &[String],
    online: &AtomicBool,
) {
    use crossbeam_channel::RecvTimeoutError;
    let say = |level: Level, text: String| push_line(log, "EMISIÓN", level, &mask(&format!("{name}: {text}"), secrets));
    // espera vaciando la cola; false = se pidió parar
    let wait = |secs: u64| -> bool {
        let until = Instant::now() + std::time::Duration::from_secs(secs);
        while Instant::now() < until {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Err(RecvTimeoutError::Disconnected) => return false,
                _ => {}
            }
        }
        true
    };
    const MAX_FAILS: u32 = 30;
    let mut fails = 0u32;
    loop {
        let proto = if target.tls { "RTMPS" } else { "RTMP" };
        say(Level::Info, format!("conectando con {} ({proto})…", target.host));
        let mut conn = match crate::rtmp::Conn::publish(target, info.vkbps + info.akbps) {
            Ok(c) => c,
            Err(e) => {
                errs.lock().insert(id);
                fails += 1;
                // clave o permiso rechazados: reintentar 30 veces no lo arregla
                let auth = e.contains("rechazó") || e.contains("clave de transmisión");
                if fails >= MAX_FAILS || (auth && fails >= 3) {
                    let why = if auth { " Revisa la clave de transmisión de este destino." } else { "" };
                    say(Level::Error, format!("{e}. Se deja de reintentar tras {fails} intentos.{why}"));
                    return;
                }
                let secs = [2, 4, 8, 15][(fails as usize - 1).min(3)];
                say(Level::Error, format!("{e}. Reintento en {secs} s (intento {fails})."));
                if !wait(secs) {
                    return;
                }
                continue;
            }
        };
        errs.lock().remove(&id);
        say(Level::Info, "conectado, emitiendo".into());
        while rx.try_recv().is_ok() {} // lo viejo de la cola no sirve
        online.store(true, Ordering::Relaxed);
        let connected = Instant::now();
        let r = stream_to(&mut conn, rx, info, &|t| say(Level::Warn, t));
        online.store(false, Ordering::Relaxed);
        match r {
            Ok(()) => {
                let mb = conn.sent as f32 / 1e6;
                conn.close();
                say(Level::Info, format!("emisión terminada ({mb:.1} MB enviados)"));
                return;
            }
            Err(e) => {
                errs.lock().insert(id);
                if connected.elapsed().as_secs() >= 60 {
                    fails = 0;
                }
                fails += 1;
                let secs = [2, 4, 8, 15][(fails as usize - 1).min(3)];
                say(Level::Error, format!("se cortó la conexión: {e}. Reconectando en {secs} s…"));
                drop(conn);
                if fails >= MAX_FAILS || !wait(secs) {
                    return;
                }
            }
        }
    }
}

/// Si la subida no da abasto, lo pendiente se va acumulando y el directo llega cada vez más
/// tarde. Como OBS: pasado este retraso se descarta hasta el próximo fotograma clave reciente.
const MAX_BACKLOG: f32 = 2.0;

/// Envía la cola a una conexión ya publicada. Ok = se pidió parar; Err = falló la conexión.
fn stream_to(c: &mut crate::rtmp::Conn, rx: &Receiver<(Instant, Arc<crate::rtmp::Media>)>, info: &StreamInfo, warn: &dyn Fn(String)) -> Result<(), String> {
    use crate::rtmp::Media;
    use crossbeam_channel::RecvTimeoutError;
    let mut base: Option<i64> = None;
    let mut sent_cfg: Option<Arc<Vec<u8>>> = None;
    let mut sent_asc: Option<[u8; 2]> = None;
    let mut last_poll = Instant::now();
    let mut catching_up = false;
    let (mut skipped, mut last_warn) = (0u64, None::<Instant>);
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok((at, m)) => {
                let age = at.elapsed().as_secs_f32();
                if !catching_up && age > MAX_BACKLOG {
                    catching_up = true;
                    if last_warn.is_none_or(|t: Instant| t.elapsed().as_secs() >= 30) {
                        warn(format!("la subida va {age:.1} s atrasada: se descartan fotogramas para volver al directo (si pasa a menudo, baja la tasa de bits)"));
                        last_warn = Some(Instant::now());
                    }
                }
                crate::diag::queue(crate::diag::Stage::RtmpCola, rx.len());
                if catching_up {
                    if m.is_key() && age < 0.5 {
                        catching_up = false;
                    } else {
                        skipped += 1;
                        crate::diag::event(crate::diag::Stage::RtmpCola, 0, 1);
                        continue;
                    }
                }
                let t_send = crate::diag::now();
                let _ = skipped;
                match &*m {
                Media::Video { dts, cts, key, data, config } => {
                    if base.is_none() {
                        if !m.is_key() {
                            continue; // se empieza en un fotograma clave
                        }
                        c.metadata(info.width, info.height, info.fps, info.vkbps, info.akbps)?;
                        base = Some(*dts);
                    }
                    if let Some(cfg) = config
                        && sent_cfg.as_ref().is_none_or(|x| !Arc::ptr_eq(x, cfg))
                    {
                        c.video_config(cfg)?;
                        sent_cfg = Some(cfg.clone());
                    }
                    let ts = ((dts - base.unwrap_or(*dts)) / 90).max(0) as u32;
                    c.video(ts, *cts, *key, data)?;
                }
                Media::Audio { dts, data, asc } => {
                    let Some(b) = base else { continue };
                    if *dts < b {
                        continue;
                    }
                    if sent_asc != Some(*asc) {
                        c.audio_config(*asc)?;
                        sent_asc = Some(*asc);
                    }
                    c.audio(((dts - b) / 90) as u32, data)?;
                }
                }
                crate::diag::since_bytes(crate::diag::Stage::Rtmp, t_send, m.len());
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        if last_poll.elapsed().as_millis() >= 250 {
            c.poll()?;
            last_poll = Instant::now();
        }
    }
}

enum AudioDst {
    Tcp(std::net::TcpListener),
    #[cfg_attr(not(feature = "libav"), allow(dead_code))]
    Lib(Box<dyn Write + Send>),
}

/// Audio a FFmpeg por TCP; al soltarlo se cierra el sentido de escritura (FFmpeg ve el fin).
struct TcpAudio(std::net::TcpStream);
impl Write for TcpAudio {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
impl Drop for TcpAudio {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Write);
    }
}

struct EncProc {
    stats: Arc<Mutex<Stats>>,
    finished: Arc<AtomicBool>,
    subs: Subs,
    /// None con el codificador interno
    child: Option<Arc<Mutex<Child>>>,
}

/// Salida suscrita al codificador; `started` = ya recibió cabeceras y un fotograma clave.
struct Sub {
    kind: Kind,
    tx: Sender<Frame>,
    started: bool,
}
type Subs = Arc<Mutex<Vec<Sub>>>;

pub(crate) fn push_line(log: &Mutex<VecDeque<LogLine>>, label: &str, level: Level, text: &str) {
    let line = format!("[{}] [{label}] {text}", chrono_now());
    log_to_file(&line);
    let mut l = log.lock();
    l.push_back(LogLine { level, text: line });
    while l.len() > 1000 {
        l.pop_front();
    }
}

fn level_of(line: &str) -> Level {
    let lower = line.to_lowercase();
    if ["error", "failed", "invalid", "refused", "denied", "not found", "unable"].iter().any(|w| lower.contains(w)) {
        Level::Error
    } else if lower.contains("warn") {
        Level::Warn
    } else {
        Level::Info
    }
}

fn wait_exit(child: &Mutex<Child>) -> Option<i32> {
    loop {
        if let Ok(Some(st)) = child.lock().try_wait() {
            return st.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn accept_timeout(l: &std::net::TcpListener) -> Option<std::net::TcpStream> {
    let _ = l.set_nonblocking(true);
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match l.accept() {
            Ok((sock, _)) => {
                let _ = sock.set_nonblocking(false);
                return Some(sock);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

fn read_progress(stdout: std::process::ChildStdout, stats: &Mutex<Stats>) {
    read_progress_then(stdout, stats, || {});
}

/// Lee `-progress pipe:1`; tras cada bloque completo llama a `done`.
fn read_progress_then(stdout: std::process::ChildStdout, stats: &Mutex<Stats>, done: impl Fn()) {
    let mut cur = Stats::default();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "frame" => cur.frame = v.parse().unwrap_or(0),
            "fps" => cur.fps = v.parse().unwrap_or(0.0),
            "bitrate" => cur.bitrate = v.trim_end_matches("kbits/s").parse().ok(),
            "speed" => cur.speed = v.trim_end_matches('x').to_string(),
            "drop_frames" => cur.drop = v.parse().unwrap_or(0),
            "dup_frames" => cur.dup = v.parse().unwrap_or(0),
            "out_time" => cur.out_time = v.split('.').next().unwrap_or("").to_string(),
            "progress" => {
                *stats.lock() = cur.clone();
                done();
            }
            _ => {}
        }
    }
}

/// Lee el MPEG-TS del codificador y lo reparte. Cada salida nueva empieza con las tablas PAT/PMT
/// y en un fotograma clave de vídeo, así un archivo empezado a mitad de emisión no sale roto.
fn distribute(mut sock: impl std::io::Read, subs: &Subs, log: &Arc<Mutex<VecDeque<LogLine>>>) {
    const P: usize = 188;
    let mut buf = vec![0u8; P * 512];
    let mut have = 0usize;
    let (mut pat, mut pmt): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let (mut pmt_pid, mut video_pid) = (None::<u16>, None::<u16>);
    loop {
        let n = match sock.read(&mut buf[have..]) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        crate::diag::time(crate::diag::Stage::FfLectura, std::time::Duration::ZERO, n);
        have += n;
        let full = have / P * P;
        if full == 0 {
            continue;
        }
        let mut subs_g = subs.lock();
        // por salida: desde qué paquete de este bloque empieza a recibir
        let mut chunks: Vec<Vec<u8>> = subs_g.iter().map(|_| Vec::new()).collect();
        for off in (0..full).step_by(P) {
            let p = &buf[off..off + P];
            if p[0] != 0x47 {
                continue;
            }
            let pid = (((p[1] & 0x1f) as u16) << 8) | p[2] as u16;
            let pusi = p[1] & 0x40 != 0;
            let afc = (p[3] >> 4) & 3;
            let rai = afc & 2 != 0 && p[4] > 0 && p[5] & 0x40 != 0;
            if pid == 0 && pusi {
                pat = Some(p.to_vec());
                pmt_pid = ts_section(p).and_then(parse_pat);
            } else if Some(pid) == pmt_pid && pusi {
                pmt = Some(p.to_vec());
                video_pid = ts_section(p).and_then(parse_pmt_video);
            }
            let key = rai && pusi && Some(pid) == video_pid;
            for (i, s) in subs_g.iter_mut().enumerate() {
                if !s.started && key {
                    if let (Some(a), Some(b)) = (&pat, &pmt) {
                        chunks[i].extend_from_slice(a);
                        chunks[i].extend_from_slice(b);
                        s.started = true;
                    }
                }
                if s.started {
                    chunks[i].extend_from_slice(p);
                }
            }
        }
        let mut i = 0;
        subs_g.retain_mut(|s| {
            let c = std::mem::take(&mut chunks[i]);
            i += 1;
            if c.is_empty() {
                return true;
            }
            match s.tx.try_send(Arc::new(c)) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    // salida atascada (red lenta o disco lleno): retoma en el próximo fotograma clave
                    s.started = false;
                    push_line(log, s.kind.label(), Level::Warn, "salida atascada: se descartan datos hasta el próximo fotograma clave");
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        drop(subs_g);
        buf.copy_within(full..have, 0);
        have -= full;
    }
}

/// Sección PSI que empieza en este paquete (tras el puntero).
fn ts_section(p: &[u8]) -> Option<&[u8]> {
    let afc = (p[3] >> 4) & 3;
    let mut i = 4;
    if afc & 2 != 0 {
        i += 1 + p[4] as usize;
    }
    if afc & 1 == 0 || i >= p.len() {
        return None;
    }
    i += 1 + p[i] as usize;
    p.get(i..)
}

fn parse_pat(s: &[u8]) -> Option<u16> {
    if s.len() < 12 || s[0] != 0 {
        return None;
    }
    let len = (((s[1] & 0x0f) as usize) << 8) | s[2] as usize;
    let end = (3 + len).saturating_sub(4).min(s.len());
    let mut i = 8;
    while i + 4 <= end {
        let prog = ((s[i] as u16) << 8) | s[i + 1] as u16;
        let pid = (((s[i + 2] & 0x1f) as u16) << 8) | s[i + 3] as u16;
        if prog != 0 {
            return Some(pid);
        }
        i += 4;
    }
    None
}

fn parse_pmt_video(s: &[u8]) -> Option<u16> {
    if s.len() < 12 || s[0] != 2 {
        return None;
    }
    let len = (((s[1] & 0x0f) as usize) << 8) | s[2] as usize;
    let end = (3 + len).saturating_sub(4).min(s.len());
    let mut i = 12 + ((((s[10] & 0x0f) as usize) << 8) | s[11] as usize);
    while i + 5 <= end {
        let ty = s[i];
        let pid = (((s[i + 1] & 0x1f) as u16) << 8) | s[i + 2] as u16;
        if matches!(ty, 0x1b | 0x24) {
            return Some(pid);
        }
        i += 5 + ((((s[i + 3] & 0x0f) as usize) << 8) | s[i + 4] as usize);
    }
    None
}

/// Carpeta de registros: junto a la configuración, en `logs\`.
pub fn log_dir() -> PathBuf {
    crate::config::Config::path().parent().map(|p| p.join("logs")).unwrap_or_else(|| PathBuf::from("logs"))
}

/// Añade una línea al registro del día (`logs\MultiCast AAAA-MM-DD.log`); guarda los 10 últimos días.
/// Las claves ya llegan ocultas (••••••) a esta función.
pub fn log_to_file(line: &str) {
    static FILE: Mutex<Option<(String, std::fs::File)>> = Mutex::new(None);
    let day = timestamp()[..10].to_string();
    let mut g = FILE.lock();
    if g.as_ref().is_none_or(|(d, _)| *d != day) {
        let dir = log_dir();
        let _ = std::fs::create_dir_all(&dir);
        // borrar los más viejos
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut logs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
            logs.sort();
            while logs.len() >= 10 {
                let _ = std::fs::remove_file(logs.remove(0));
            }
        }
        *g = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("MultiCast {day}.log"))).ok().map(|f| (day, f));
    }
    if let Some((_, f)) = g.as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

pub(crate) fn timestamp() -> String {
    // AAAA-MM-DD HH-MM-SS en hora local aproximada vía SystemTime (sin dependencias extra)
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil(secs as i64 + local_offset_secs());
    format!("{y:04}-{mo:02}-{d:02} {h:02}-{mi:02}-{s:02}")
}

/// Hora local HH:MM:SS.
pub fn clock_hms() -> String {
    chrono_now()
}

/// Hora local HH:MM.
pub fn clock_hm() -> String {
    chrono_now()[..5].to_string()
}

fn chrono_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (_, _, _, h, mi, s) = civil(secs as i64 + local_offset_secs());
    format!("{h:02}:{mi:02}:{s:02}")
}

fn local_offset_secs() -> i64 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut tz = TIME_ZONE_INFORMATION::default();
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    // bias en minutos: UTC = local + bias
    let bias = tz.Bias + if id == 2 { tz.DaylightBias } else { tz.StandardBias };
    -(bias as i64) * 60
}

/// Convierte segundos Unix a fecha civil (algoritmo de Howard Hinnant).
fn civil(t: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32)
}

#[cfg(test)]
mod tests_support {
    pub use super::tests::{feed, probe};
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Destination, Platform};

    pub fn server(bin: &str, port: u16, out: &std::path::Path) -> Child {
        let mut c = Command::new(bin);
        c.args(["-hide_banner", "-loglevel", "error", "-listen", "1", "-i", &format!("rtmp://127.0.0.1:{port}/live/prueba"), "-c", "copy", "-y"])
            .arg(out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let ch = c.spawn().expect("ffmpeg servidor");
        std::thread::sleep(std::time::Duration::from_millis(800));
        ch
    }

    pub fn feed(hub: &OutputHub, s: &Settings, secs: f32, t0: &mut u64) {
        let (w, h) = (s.width as usize, s.height as usize);
        let frames = (secs * s.fps as f32) as u64;
        let start = Instant::now();
        for i in 0..frames {
            let n = *t0 + i;
            let mut f = vec![128u8; w * h * 3 / 2];
            for y in 0..h {
                for x in 0..w {
                    f[y * w + x] = ((x + y + n as usize * 4) % 220 + 16) as u8;
                }
            }
            hub.push(Arc::new(f));
            // 48 kHz estéreo f32: tono
            let spf = 48000 / s.fps as usize;
            let mut a = Vec::with_capacity(spf * 8);
            for k in 0..spf {
                let v = ((((n as usize * spf + k) as f32) * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 0.2).to_le_bytes();
                a.extend_from_slice(&v);
                a.extend_from_slice(&v);
            }
            hub.push_audio(Arc::new(a));
            let due = start + std::time::Duration::from_secs_f32((i + 1) as f32 / s.fps as f32);
            if let Some(d) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
        }
        *t0 += frames;
    }

    pub fn probe(bin: &str, f: &std::path::Path) -> (String, String) {
        let probe = bin.replace("ffmpeg.exe", "ffprobe.exe").replace("ffmpeg", "ffprobe");
        let o = Command::new(&probe).args(["-v", "error", "-show_entries", "stream=codec_name,width,height:format=duration", "-of", "compact"]).arg(f).output().unwrap();
        let d = Command::new(bin).args(["-v", "error", "-i"]).arg(f).args(["-f", "null", "-"]).output().unwrap();
        (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&d.stderr).into_owned())
    }

    /// Sincronía A/V con el compositor atascándose (como un cambio de escena pesado): cada 2 s un
    /// destello en el vídeo y un pitido a la vez; en el archivo deben coincidir.
    /// `cargo test av_sync -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn av_sync_with_stalls() {
        let dir = std::env::temp_dir().join("mcs_avsync");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = Settings { width: 320, height: 180, fps: 30, video_bitrate: 800, keyframe_sec: 1, x264_preset: "ultrafast".into(), record_path: dir.clone(), record_mkv: true, ..Default::default() };
        let bin = ffmpeg_path("");
        let hub = Arc::new(OutputHub::default());
        let mut om = OutputManager::new(hub.clone());
        om.start(Kind::Record, &s, &[]).expect("start");
        let t0 = Instant::now();
        let secs = 20.0;
        let flash = |t: f64| t % 2.0 < 0.1 && t > 1.0;
        // audio: bloques de 10 ms al reloj real (como el mezclador)
        let ah = hub.clone();
        let audio = std::thread::spawn(move || {
            let mut k = 0u64;
            loop {
                let t = k as f64 * 0.01;
                if t > secs {
                    break;
                }
                let due = t0 + std::time::Duration::from_secs_f64(t + 0.01);
                if let Some(d) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(d);
                }
                let mut a = Vec::with_capacity(480 * 8);
                for i in 0..480 {
                    let ts = t + i as f64 / 48000.0;
                    let v = if flash(ts) { ((ts * 1000.0 * std::f64::consts::TAU).sin() * 0.5) as f32 } else { 0.0 };
                    a.extend_from_slice(&v.to_le_bytes());
                    a.extend_from_slice(&v.to_le_bytes());
                }
                ah.push_audio(Arc::new(a));
                k += 1;
            }
        });
        // vídeo: 30 fps, pero se congela 400 ms en 5 s, 11 s y 15 s (y luego sigue sin recuperar)
        let (w, h) = (s.width as usize, s.height as usize);
        let mut next = t0;
        let period = std::time::Duration::from_secs_f64(1.0 / 30.0);
        while t0.elapsed().as_secs_f64() < secs {
            let t = t0.elapsed().as_secs_f64();
            for st in [5.0, 11.0, 15.0] {
                if t >= st && t < st + 0.034 {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    next = Instant::now(); // el compositor se re-sincroniza (pierde esos fotogramas)
                }
            }
            let t = t0.elapsed().as_secs_f64();
            let y = if flash(t) { 235u8 } else { 16 };
            let mut f = vec![128u8; w * h * 3 / 2];
            f[..w * h].fill(y);
            hub.push(Arc::new(f));
            next += period;
            if let Some(d) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
        }
        audio.join().unwrap();
        om.stop(Kind::Record);
        for _ in 0..100 {
            om.poll_ended();
            if om.sessions.is_empty() && om.enc.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        let file = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "mkv")).expect("grabación");
        // vídeo: brillo medio por fotograma (con su tiempo); audio: mono 8 kHz
        let v = Command::new(&bin).args(["-v", "error", "-i"]).arg(&file).args(["-vf", "scale=8:8,format=gray", "-fps_mode", "passthrough", "-f", "rawvideo", "-"]).output().unwrap().stdout;
        let a = Command::new(&bin).args(["-v", "error", "-i"]).arg(&file).args(["-vn", "-ac", "1", "-ar", "8000", "-f", "f32le", "-"]).output().unwrap().stdout;
        let vf: Vec<f64> = v.chunks(64).map(|c| c.iter().map(|&x| x as f64).sum::<f64>() / 64.0).collect();
        let af: Vec<f32> = a.chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap()).abs()).collect();
        let mut vt = Vec::new();
        for i in 1..vf.len() {
            if vf[i] > 120.0 && vf[i - 1] <= 120.0 {
                vt.push(i as f64 / 30.0);
            }
        }
        let mut at = Vec::new();
        let mut quiet = 0;
        for (i, &x) in af.iter().enumerate() {
            if x > 0.1 {
                if quiet > 800 {
                    at.push(i as f64 / 8000.0);
                }
                quiet = 0;
            } else {
                quiet += 1;
            }
        }
        for l in om.log.lock().iter().filter(|l| l.text.contains("sincron")) {
            println!("{}", l.text);
        }
        println!("destellos {vt:.2?}\npitidos   {at:.2?}");
        assert!(vt.len() >= 8 && vt.len() == at.len(), "marcas: {} vídeo, {} audio", vt.len(), at.len());
        let worst = vt.iter().zip(&at).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
        println!("desfase máximo: {:.0} ms", worst * 1000.0);
        assert!(worst < 0.07, "audio desfasado {:.0} ms", worst * 1000.0);
    }

    /// Emisión con el cliente RTMP propio a un servidor local (FFmpeg -listen), con un corte a
    /// mitad: debe reconectarse sola y seguir. `cargo test rtmp_local -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn rtmp_local_with_reconnect() {
        let dir = std::env::temp_dir().join("mcs_rtmp_test");
        let _ = std::fs::create_dir_all(&dir);
        let (f1, f2) = (dir.join("parte1.flv"), dir.join("parte2.flv"));
        let s = Settings { width: 640, height: 360, fps: 30, video_bitrate: 1500, keyframe_sec: 1, x264_preset: "ultrafast".into(), ..Default::default() };
        let bin = ffmpeg_path("");
        let port = 19350;
        let mut srv = server(&bin, port, &f1);

        let hub = Arc::new(OutputHub::default());
        let mut om = OutputManager::new(hub.clone());
        let mut d = Destination::new(Platform::Custom);
        d.name = "Local".into();
        d.server = format!("rtmp://127.0.0.1:{port}/live");
        d.key = "prueba".into();
        d.enabled = true;
        om.start(Kind::Stream, &s, &[d]).expect("start");
        let mut t = 0;
        feed(&hub, &s, 5.0, &mut t);
        // corte: el servidor se cae; se levanta otro a los 2 s
        let _ = srv.kill();
        let _ = srv.wait();
        feed(&hub, &s, 1.5, &mut t);
        let mut srv2 = server(&bin, port, &f2);
        feed(&hub, &s, 10.0, &mut t);
        om.stop(Kind::Stream);
        for _ in 0..50 {
            om.poll_ended();
            if om.sessions.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = srv2.wait();
        for l in om.log.lock().iter() {
            println!("{}", l.text);
        }
        let (p1, e1) = probe(&bin, &f1);
        let (p2, e2) = probe(&bin, &f2);
        println!("parte1: {p1} errores: {e1}\nparte2: {p2} errores: {e2}");
        assert!(p1.contains("h264") && p1.contains("aac"), "parte 1 sin vídeo/audio");
        assert!(p2.contains("h264") && p2.contains("aac"), "parte 2 sin vídeo/audio (no reconectó)");
        assert!(om.sessions.is_empty(), "la sesión no terminó al parar");
    }
}

#[cfg(test)]
mod backlog_tests {
    use super::tests_support::*;
    use super::*;
    use crate::config::{Destination, Platform};

    /// Subida más lenta que la tasa de bits: el retraso no debe crecer sin límite.
    /// `cargo test slow_upload -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn slow_upload_keeps_latency_bounded() {
        use std::io::Read;
        let dir = std::env::temp_dir().join("mcs_rtmp_test");
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join("lento.flv");
        let bin = ffmpeg_path("");
        let mut srv = super::tests::server(&bin, 19370, &out);
        // proxy que deja pasar ~150 kbit/s hacia el servidor (la emisión usa ~350)
        let l = std::net::TcpListener::bind("127.0.0.1:19371").unwrap();
        // como un enlace real: el lado remoto no acumula megas (antes de aceptar: fija la ventana)
        crate::rtmp::set_sock_buf(&l, 32 * 1024, true);
        std::thread::spawn(move || {
            let (mut a, _) = l.accept().unwrap();
            let up = std::net::TcpStream::connect("127.0.0.1:19370").unwrap();
            let mut up_r = up.try_clone().unwrap();
            let mut a_w = a.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut b = [0u8; 4096];
                while let Ok(n) = up_r.read(&mut b) {
                    if n == 0 || a_w.write_all(&b[..n]).is_err() {
                        break;
                    }
                }
            });
            let mut up = up;
            let mut b = [0u8; 7500];
            loop {
                match a.read(&mut b) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if up.write_all(&b[..n]).is_err() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100 * n as u64 / 1875));
                    }
                }
            }
        });
        let s = Settings { width: 640, height: 360, fps: 30, video_bitrate: 1500, keyframe_sec: 1, x264_preset: "ultrafast".into(), ..Default::default() };
        let hub = Arc::new(OutputHub::default());
        let mut om = OutputManager::new(hub.clone());
        let mut d = Destination::new(Platform::Custom);
        d.name = "Lento".into();
        d.server = "rtmp://127.0.0.1:19371/live".into();
        d.key = "prueba".into();
        d.enabled = true;
        om.start(Kind::Stream, &s, &[d]).expect("start");
        let mut t = 0;
        feed(&hub, &s, 25.0, &mut t);
        om.stop(Kind::Stream);
        for _ in 0..50 {
            om.poll_ended();
            if om.sessions.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = srv.kill();
        let warns: Vec<String> = om.log.lock().iter().filter(|l| l.text.contains("[EMISIÓN]")).map(|l| l.text.clone()).collect();
        for w in &warns {
            println!("{w}");
        }
        assert!(warns.iter().any(|w| w.contains("atrasada")), "no detectó el atraso");
    }
}

#[cfg(test)]
mod bitrate_tests {
    use super::*;
    use crate::config::{Destination, Platform};

    /// Tasa mostrada con el vídeo al máximo y tirones de 400 ms: no debe dar picos falsos.
    /// `cargo test bitrate_display -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bitrate_display_no_spikes() {
        let dir = std::env::temp_dir().join("mcs_rtmp_test");
        let _ = std::fs::create_dir_all(&dir);
        let bin = ffmpeg_path("");
        let mut srv = super::tests::server(&bin, 19380, &dir.join("tasa.flv"));
        let s = Settings { width: 1280, height: 720, fps: 30, video_bitrate: 3000, audio_bitrate: 160, keyframe_sec: 2, encoder: crate::config::Encoder::Nvenc, ..Default::default() };
        let hub = Arc::new(OutputHub::default());
        let mut om = OutputManager::new(hub.clone());
        let mut d = Destination::new(Platform::Custom);
        d.name = "Local".into();
        d.server = "rtmp://127.0.0.1:19380/live".into();
        d.key = "prueba".into();
        d.enabled = true;
        om.start(Kind::Stream, &s, &[d]).expect("start");
        let (w, h) = (1280usize, 720usize);
        let t0 = Instant::now();
        let mut next = t0;
        let mut x = 0x9E3779B97F4A7C15u64;
        let mut seen = Vec::new();
        let mut last_sample = Instant::now();
        let mut ak = 0u64;
        while t0.elapsed().as_secs_f32() < 20.0 {
            let t = t0.elapsed().as_secs_f32();
            if (t % 4.0) < 0.034 && t > 3.0 {
                std::thread::sleep(std::time::Duration::from_millis(400));
                next = Instant::now();
            }
            // imagen en movimiento con grano (como un juego): el codificador va al límite
            let mut f = vec![128u8; w * h * 3 / 2];
            let sh = (t * 300.0) as usize;
            for (i, b) in f[..w * h].iter_mut().enumerate() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let (px, py) = (i % w, i / w);
                *b = ((((px + sh) / 16 + py / 16) % 2) as u8 * 120 + 40).wrapping_add((x >> 59) as u8 * 3);
            }
            hub.push(Arc::new(f));
            // audio al reloj real
            while (ak as f32) * 0.01 < t0.elapsed().as_secs_f32() {
                hub.push_audio(Arc::new(vec![0u8; 480 * 8]));
                ak += 1;
            }
            if last_sample.elapsed().as_millis() >= 500 {
                if let Some(b) = om.session(Kind::Stream).and_then(|x| x.stats.lock().bitrate) {
                    seen.push(b);
                }
                last_sample = Instant::now();
            }
            next += std::time::Duration::from_secs_f64(1.0 / 30.0);
            if let Some(d) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
        }
        om.stop(Kind::Stream);
        for _ in 0..50 {
            om.poll_ended();
            if om.sessions.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = srv.kill();
        let max = seen.iter().cloned().fold(0.0, f32::max);
        println!("tasa mostrada (kb/s): {:?}", seen.iter().map(|b| *b as i32).collect::<Vec<_>>());
        println!("máximo {max:.0} (configurado 3000 + 160 de audio)");
        assert!(max < 3160.0 * 1.1, "pico de {max:.0} kb/s");
    }
}

#[cfg(test)]
mod tls_tests {
    use super::tests_support::*;
    use super::*;
    use crate::config::{Destination, Platform};

    /// RTMPS: servidor TLS local (certificado de prueba) que reenvía a FFmpeg -listen.
    /// `cargo test rtmps_local -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn rtmps_local() {
        use std::io::Read;
        let dir = std::env::temp_dir().join("mcs_rtmp_test");
        let pfx = std::fs::read(dir.join("local.pfx")).expect("local.pfx");
        let id = native_tls::Identity::from_pkcs12(&pfx, "prueba").unwrap();
        let acc = native_tls::TlsAcceptor::new(id).unwrap();
        let out = dir.join("rtmps.flv");
        let bin = ffmpeg_path("");
        let mut srv = super::tests::server(&bin, 19352, &out);
        let l = std::net::TcpListener::bind("127.0.0.1:19353").unwrap();
        std::thread::spawn(move || {
            let (sock, _) = l.accept().unwrap();
            let mut tls = acc.accept(sock).unwrap();
            let mut up = std::net::TcpStream::connect("127.0.0.1:19352").unwrap();
            let _ = tls.get_ref().set_read_timeout(Some(std::time::Duration::from_millis(5)));
            up.set_nonblocking(true).unwrap();
            let mut b = vec![0u8; 65536];
            loop {
                match tls.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => {
                        up.set_nonblocking(false).unwrap();
                        if up.write_all(&b[..n]).is_err() {
                            break;
                        }
                        up.set_nonblocking(true).unwrap();
                    }
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
                match up.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tls.write_all(&b[..n]).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
        });
        let s = Settings { width: 640, height: 360, fps: 30, video_bitrate: 1500, keyframe_sec: 1, x264_preset: "ultrafast".into(), ..Default::default() };
        let hub = Arc::new(OutputHub::default());
        let mut om = OutputManager::new(hub.clone());
        let mut d = Destination::new(Platform::Custom);
        d.name = "Local TLS".into();
        d.server = "rtmps://localhost:19353/live".into();
        d.key = "prueba".into();
        d.enabled = true;
        om.start(Kind::Stream, &s, &[d]).expect("start");
        let mut t = 0;
        feed(&hub, &s, 6.0, &mut t);
        om.stop(Kind::Stream);
        for _ in 0..50 {
            om.poll_ended();
            if om.sessions.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = srv.wait();
        for l in om.log.lock().iter().filter(|l| l.text.contains("[EMISIÓN]")) {
            println!("{}", l.text);
        }
        let (p, e) = probe(&bin, &out);
        println!("rtmps: {p} errores: {e}");
        assert!(p.contains("h264") && p.contains("aac") && e.trim().is_empty());
    }
}

#[cfg(test)]
mod beta_tests {
    use super::*;

    /// Grabación MP4 y destino que no es RTMP propio (FLV por TCP) con la copia de la ruta elegida
    /// (MCS_LIBAV=1: dentro del proceso). `cargo test copy_outputs -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn copy_outputs_mp4_and_flv() {
        use crate::output::tests_support::{feed, probe};
        let dir = std::env::temp_dir().join("mcs_copy_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = ffmpeg_path("");
        let flv = dir.join("tcp.flv");
        let mut srv = Command::new(&bin)
            .args(["-hide_banner", "-loglevel", "error", "-f", "flv", "-i", "tcp://127.0.0.1:19390?listen=1", "-c", "copy", "-y"])
            .arg(&flv)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(800));
        let s = Settings { width: 640, height: 360, fps: 30, video_bitrate: 1500, keyframe_sec: 1, x264_preset: "ultrafast".into(), record_path: dir.clone(), record_mkv: false, ..Default::default() };
        let hub = Arc::new(OutputHub::default());
        let mut om = OutputManager::new(hub.clone());
        let mut d = Destination::new(crate::config::Platform::Custom);
        d.name = "TCP".into();
        d.server = "tcp://127.0.0.1:19390".into();
        d.key = "x".into();
        d.enabled = true;
        om.start(Kind::Record, &s, &[]).expect("grabación");
        om.start(Kind::Stream, &s, &[d]).expect("emisión");
        let mut t = 0;
        feed(&hub, &s, 6.0, &mut t);
        om.stop_all();
        for _ in 0..100 {
            om.poll_ended();
            if om.sessions.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        for _ in 0..50 {
            if srv.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = srv.kill();
        for l in om.log.lock().iter() {
            println!("{}", l.text);
        }
        let mp4 = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "mp4")).expect("mp4");
        for f in [&mp4, &flv] {
            let (info, errs) = probe(&bin, f);
            println!("{}: {info} | errores: {errs}", f.display());
            assert!(info.contains("h264") && info.contains("aac"), "{info}");
            assert!(errs.trim().is_empty(), "{errs}");
        }
    }

    #[test]
    fn ffmpeg_version_and_thread_queue() {
        assert_eq!(parse_ffmpeg_major("ffmpeg version 9.0.2-full_build-www.gyan.dev Copyright"), Some(9));
        assert_eq!(parse_ffmpeg_major("ffmpeg version n9.1-54-gc04ebf51dc-20261217 Copyright"), Some(9));
        assert_eq!(parse_ffmpeg_major("ffmpeg version 7.1.1-essentials_build"), Some(7));
        assert_eq!(parse_ffmpeg_major("ffmpeg version N-118000-g1234"), None);
        // build master de gyan (el del tester): fecha en vez de número -> se trata como nueva
        assert!(parse_ffmpeg_major("ffmpeg version 2026-12-03-git-979c397ce7-essentials_build-www.gyan.dev").is_none_or(|m| m >= 9));
        let s = Settings::default();
        assert!(input_args(&s, 1, Some(7)).iter().any(|a| a == "-thread_queue_size"));
        for v in [Some(9), None] {
            let a = input_args(&s, 1, v);
            assert!(!a.iter().any(|a| a == "-thread_queue_size" || a == "512" || a == "1024"), "{a:?}");
            assert!(a.iter().any(|a| a == "pipe:0"));
        }
    }

    #[test]
    fn recording_names_never_overwrite_and_bad_folders_fail() {
        let dir = std::env::temp_dir().join(format!("mcs_rec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = prepare_recording(&dir, "mkv").unwrap();
        std::fs::write(&a, b"x").unwrap();
        let b = prepare_recording(&dir, "mkv").unwrap();
        assert_ne!(a, b, "un archivo existente no se reutiliza");
        assert!(!b.exists());
        // ninguna sonda queda en la carpeta
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // ruta no válida (un archivo en lugar de carpeta)
        assert!(prepare_recording(&a, "mkv").is_err());
        // unidad inexistente
        assert!(prepare_recording(std::path::Path::new("Q:\\no\\existe\\mcs"), "mkv").is_err() || std::path::Path::new("Q:\\").exists());
        assert!(free_space(&dir).is_some_and(|f| f > 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
