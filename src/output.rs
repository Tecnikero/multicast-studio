//! Salidas: FFmpeg recibe NV12 crudo por stdin, codifica UNA vez y, con el muxer `tee`,
//! envía la misma señal a todos los destinos (si uno falla, los demás siguen).

use crate::config::{Destination, Encoder, Settings};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

pub type Frame = Arc<Vec<u8>>;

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
#[derive(Default)]
pub struct OutputHub {
    sinks: Mutex<Vec<(Kind, Sender<Frame>)>>,
    audio_sinks: Mutex<Vec<(Kind, Sender<Frame>)>>,
    pub dropped: AtomicU64,
    pub audio_dropped: AtomicU64,
}

impl OutputHub {
    pub fn active(&self) -> bool {
        !self.sinks.lock().is_empty()
    }
    pub fn push(&self, f: Frame) {
        for (_, tx) in self.sinks.lock().iter() {
            if let Err(TrySendError::Full(_)) = tx.try_send(f.clone()) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    pub fn audio_active(&self) -> bool {
        !self.audio_sinks.lock().is_empty()
    }
    /// Bloque de audio f32le estéreo 48 kHz del mezclador.
    pub fn push_audio(&self, f: Frame) {
        for (_, tx) in self.audio_sinks.lock().iter() {
            if let Err(TrySendError::Full(_)) = tx.try_send(f.clone()) {
                self.audio_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    /// Añade vídeo y audio a la vez para que empiecen sincronizados.
    fn add(&self, kind: Kind, tx: Sender<Frame>, atx: Sender<Frame>) {
        let mut v = self.sinks.lock();
        let mut a = self.audio_sinks.lock();
        v.push((kind, tx));
        a.push((kind, atx));
    }
    fn remove(&self, kind: Kind) {
        self.sinks.lock().retain(|(k, _)| *k != kind);
        self.audio_sinks.lock().retain(|(k, _)| *k != kind);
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
    child: Arc<Mutex<Child>>,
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

fn video_args(s: &Settings) -> Vec<String> {
    let fps = s.fps.max(1);
    let gop = (fps * s.keyframe_sec.max(1)).to_string();
    let br = format!("{}k", s.video_bitrate.max(300));
    let buf = format!("{}k", s.video_bitrate.max(300) * 2);
    let common = ["-b:v", &br, "-maxrate", &br, "-bufsize", &buf, "-g", &gop, "-keyint_min", &gop];
    let mut a: Vec<String> = match s.encoder {
        Encoder::Nvenc => vec!["-c:v", "h264_nvenc", "-preset", "p4", "-tune", "ll", "-rc", "cbr", "-forced-idr", "1"],
        Encoder::Qsv => {
            let lp = if QSV_LOW_POWER.load(std::sync::atomic::Ordering::Relaxed) { "1" } else { "0" };
            vec!["-c:v", "h264_qsv", "-preset", "veryfast", "-low_power", lp]
        }
        Encoder::Amf => vec!["-c:v", "h264_amf", "-quality", "speed", "-rc", "cbr"],
        Encoder::X264 => vec!["-c:v", "libx264", "-preset", &s.x264_preset, "-tune", "zerolatency", "-sc_threshold", "0"],
    }
    .into_iter()
    .map(String::from)
    .collect();
    a.extend(common.iter().map(|x| x.to_string()));
    a
}

fn input_args(s: &Settings, audio_port: u16) -> Vec<String> {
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
    .collect()
}

fn audio_args(s: &Settings) -> Vec<String> {
    ["-c:a", "aac", "-b:a", &format!("{}k", s.audio_bitrate), "-ar", "48000", "-ac", "2"].iter().map(|x| x.to_string()).collect()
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
        Self { hub, sessions: Vec::new(), log: Arc::new(Mutex::new(VecDeque::new())), last_recording: None }
    }

    pub fn is_active(&self, kind: Kind) -> bool {
        self.sessions.iter().any(|s| s.kind == kind)
    }
    pub fn session(&self, kind: Kind) -> Option<&Session> {
        self.sessions.iter().find(|s| s.kind == kind)
    }

    pub fn push_log(&self, kind: Kind, level: Level, text: impl AsRef<str>) {
        let t = chrono_now();
        let mut log = self.log.lock();
        log.push_back(LogLine { level, text: format!("[{t}] [{}] {}", kind.label(), text.as_ref()) });
        while log.len() > 1000 {
            log.pop_front();
        }
    }

    pub fn start(&mut self, kind: Kind, s: &Settings, dests: &[Destination]) -> anyhow::Result<()> {
        if self.is_active(kind) {
            return Ok(());
        }
        // el audio entra por TCP local: FFmpeg se conecta como cliente a este puerto
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let audio_port = listener.local_addr()?.port();
        let mut args = input_args(s, audio_port);
        args.extend(video_args(s));
        args.extend(audio_args(s));
        let mut secrets = Vec::new();
        let mut file = None;
        let mut slave_map: Vec<(u64, String)> = Vec::new();
        match kind {
            Kind::Stream => {
                let active: Vec<&Destination> = dests.iter().filter(|d| d.enabled).collect();
                anyhow::ensure!(!active.is_empty(), "Activa al menos un destino en \"Destinos\".");
                let missing: Vec<&str> = active.iter().filter(|d| d.server.trim().is_empty() || d.key.trim().is_empty()).map(|d| d.name.as_str()).collect();
                anyhow::ensure!(missing.is_empty(), "Falta servidor o clave en: {}", missing.join(", "));
                let mut slaves = Vec::new();
                for d in active {
                    let url = d.url();
                    anyhow::ensure!(!url.contains(['|', '[', ']']), "La URL de \"{}\" contiene caracteres no válidos (| [ ]).", d.name);
                    secrets.push(d.key.trim().to_string());
                    slave_map.push((d.id, d.server.trim().trim_end_matches('/').to_string()));
                    slaves.push(format!("[f=flv:onfail=ignore:flvflags=no_duration_filesize]{url}"));
                }
                args.extend(["-flags", "+global_header", "-f", "tee"].map(String::from));
                args.push(slaves.join("|"));
            }
            Kind::Record => {
                std::fs::create_dir_all(&s.record_path)?;
                let stamp = timestamp();
                let ext = if s.record_mkv { "mkv" } else { "mp4" };
                let path = s.record_path.join(format!("MultiCast {stamp}.{ext}"));
                if !s.record_mkv {
                    args.extend(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"].map(String::from));
                }
                args.push("-y".into());
                args.push(path.to_string_lossy().into_owned());
                file = Some(path);
            }
        }

        let bin = ffmpeg_path(&s.ffmpeg_path);
        let mut cmd = Command::new(&bin);
        cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        no_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("No se pudo iniciar FFmpeg ({bin}): {e}. Instálalo o indica su ruta en Ajustes."))?;

        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let dest_errors = Arc::new(Mutex::new(HashSet::new()));
        let finished = Arc::new(AtomicBool::new(false));
        let exit_code = Arc::new(Mutex::new(None));
        let child = Arc::new(Mutex::new(child));

        // escritor: frames del compositor -> stdin de FFmpeg
        // ~1 s de margen: absorbe el arranque de los codificadores por hardware (QSV/NVENC)
        let (tx, rx): (Sender<Frame>, Receiver<Frame>) = bounded(s.fps.clamp(8, 60) as usize);
        std::thread::spawn(move || {
            let mut stdin = stdin;
            while let Ok(f) = rx.recv() {
                if stdin.write_all(&f).is_err() {
                    break;
                }
            }
            drop(stdin); // cierra la tubería -> FFmpeg termina limpio
        });

        // escritor de audio: espera la conexión de FFmpeg y le pasa los bloques del mezclador
        let (atx, arx): (Sender<Frame>, Receiver<Frame>) = bounded(100); // 1 s, igual que el vídeo
        {
            let log = self.log.clone();
            std::thread::spawn(move || {
                let _ = listener.set_nonblocking(true);
                let deadline = Instant::now() + std::time::Duration::from_secs(20);
                let sock = loop {
                    match listener.accept() {
                        Ok((sock, _)) => break Some(sock),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(_) => break None,
                    }
                };
                let Some(mut sock) = sock else {
                    log.lock().push_back(LogLine { level: Level::Error, text: format!("[{}] [{}] FFmpeg no abrió la entrada de audio", chrono_now(), kind.label()) });
                    while arx.recv().is_ok() {}
                    return;
                };
                let _ = sock.set_nonblocking(false);
                let _ = sock.set_nodelay(true);
                while let Ok(f) = arx.recv() {
                    if sock.write_all(&f).is_err() {
                        break;
                    }
                }
                let _ = sock.shutdown(std::net::Shutdown::Write);
            });
        }

        // progreso (-progress pipe:1)
        {
            let stats = stats.clone();
            std::thread::spawn(move || {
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
                        "progress" => *stats.lock() = cur.clone(),
                        _ => {}
                    }
                }
            });
        }

        // registro (stderr) con claves ocultas
        {
            let log = self.log.clone();
            let errs = dest_errors.clone();
            let finished = finished.clone();
            let exit_code = exit_code.clone();
            let child = child.clone();
            let secrets = secrets.clone();
            std::thread::spawn(move || {
                for raw in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let line = mask(raw.trim(), &secrets);
                    if line.is_empty() {
                        continue;
                    }
                    let lower = line.to_lowercase();
                    let level = if ["error", "failed", "invalid", "refused", "denied", "not found", "unable"].iter().any(|w| lower.contains(w)) {
                        Level::Error
                    } else if lower.contains("warn") {
                        Level::Warn
                    } else {
                        Level::Info
                    };
                    if level == Level::Error && line.contains("Slave '") {
                        for (id, server) in &slave_map {
                            if line.contains(&mask(server, &secrets)) {
                                errs.lock().insert(*id);
                            }
                        }
                    }
                    let mut l = log.lock();
                    l.push_back(LogLine { level, text: format!("[{}] [{}] {}", chrono_now(), kind.label(), line) });
                    while l.len() > 1000 {
                        l.pop_front();
                    }
                }
                // stderr cerrado => el proceso terminó
                let code = loop {
                    if let Ok(Some(st)) = child.lock().try_wait() {
                        break st.code();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                };
                *exit_code.lock() = code;
                finished.store(true, Ordering::Release);
            });
        }

        self.hub.add(kind, tx, atx);
        self.push_log(kind, Level::Info, format!("Iniciado con {bin} ({}x{} @ {} fps, {})", s.width, s.height, s.fps, s.encoder.label()));
        self.sessions.push(Session { kind, started: Instant::now(), stats, file, dest_errors, stopping: false, finished, exit_code, child });
        Ok(())
    }

    pub fn stop(&mut self, kind: Kind) {
        self.hub.remove(kind); // suelta el Sender -> el escritor cierra stdin
        if let Some(s) = self.sessions.iter_mut().find(|s| s.kind == kind) {
            s.stopping = true;
            let child = s.child.clone();
            let finished = s.finished.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(10));
                if !finished.load(Ordering::Acquire) {
                    let _ = child.lock().kill();
                }
            });
        }
    }

    /// Recoge las sesiones que terminaron (llamar cada frame de la interfaz).
    pub fn poll_ended(&mut self) -> Vec<Ended> {
        let mut ended = Vec::new();
        let mut i = 0;
        while i < self.sessions.len() {
            if self.sessions[i].finished.load(Ordering::Acquire) {
                let s = self.sessions.remove(i);
                self.hub.remove(s.kind);
                let code = *s.exit_code.lock();
                if s.kind == Kind::Record && s.file.is_some() {
                    self.last_recording = s.file.clone();
                }
                self.push_log(s.kind, if s.stopping { Level::Info } else { Level::Error }, format!("FFmpeg terminó (código {code:?})"));
                ended.push(Ended { kind: s.kind, code, expected: s.stopping, file: s.file });
            } else {
                i += 1;
            }
        }
        ended
    }

    pub fn stop_all(&mut self) {
        for k in [Kind::Stream, Kind::Record] {
            self.stop(k);
        }
    }
}

fn timestamp() -> String {
    // AAAA-MM-DD HH-MM-SS en hora local aproximada vía SystemTime (sin dependencias extra)
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil(secs as i64 + local_offset_secs());
    format!("{y:04}-{mo:02}-{d:02} {h:02}-{mi:02}-{s:02}")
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
