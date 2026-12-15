//! Salidas: un único FFmpeg codifica (NV12 crudo por stdin + audio por TCP) y entrega MPEG-TS;
//! la emisión y la grabación son procesos que solo copian esos paquetes (sin volver a codificar).
//! La emisión usa el muxer `tee`: la misma señal a todos los destinos (si uno falla, los demás siguen).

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
    /// Conecta el codificador (vídeo y audio a la vez para que empiecen sincronizados).
    fn set(&self, tx: Sender<Frame>, atx: Sender<Frame>) {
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
        let audio_l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let ts_l = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let mut args = input_args(s, audio_l.local_addr()?.port());
        args.extend(video_args(s));
        args.extend(audio_args(s));
        args.extend(["-f".into(), "mpegts".into(), "-mpegts_flags".into(), "+resend_headers".into()]);
        args.push(format!("tcp://127.0.0.1:{}", ts_l.local_addr()?.port()));

        let bin = ffmpeg_path(&s.ffmpeg_path);
        let mut cmd = Command::new(&bin);
        cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        no_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("No se pudo iniciar FFmpeg ({bin}): {e}. Instálalo o indica su ruta en Ajustes."))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let finished = Arc::new(AtomicBool::new(false));
        let subs: Subs = Arc::new(Mutex::new(Vec::new()));
        let child = Arc::new(Mutex::new(child));

        // vídeo: frames del compositor -> stdin (~1 s de margen para el arranque del codificador)
        let (tx, rx): (Sender<Frame>, Receiver<Frame>) = bounded(s.fps.clamp(8, 60) as usize);
        std::thread::spawn(move || {
            let mut stdin = stdin;
            while let Ok(f) = rx.recv() {
                if stdin.write_all(&f).is_err() {
                    break;
                }
            }
        });
        // audio del mezclador por TCP local
        let (atx, arx): (Sender<Frame>, Receiver<Frame>) = bounded(100);
        {
            let log = self.log.clone();
            std::thread::spawn(move || {
                let Some(mut sock) = accept_timeout(&audio_l) else {
                    push_line(&log, ENC_LABEL, Level::Error, "FFmpeg no abrió la entrada de audio");
                    while arx.recv().is_ok() {}
                    return;
                };
                let _ = sock.set_nodelay(true);
                while let Ok(f) = arx.recv() {
                    if sock.write_all(&f).is_err() {
                        break;
                    }
                }
                let _ = sock.shutdown(std::net::Shutdown::Write);
            });
        }
        // salida codificada: se reparte a las salidas activas
        {
            let (subs, log) = (subs.clone(), self.log.clone());
            std::thread::spawn(move || {
                if let Some(sock) = accept_timeout(&ts_l) {
                    distribute(sock, &subs, &log);
                }
                subs.lock().clear(); // fin del codificador: cierra las entradas de las salidas
            });
        }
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
        self.enc = Some(EncProc { stats, finished, subs, child });
        Ok(())
    }

    pub fn start(&mut self, kind: Kind, s: &Settings, dests: &[Destination]) -> anyhow::Result<()> {
        if self.is_active(kind) {
            return Ok(());
        }
        // la salida copia lo ya codificado: casi no gasta CPU
        let mut args: Vec<String> = ["-hide_banner", "-loglevel", "info", "-nostats", "-progress", "pipe:1", "-f", "mpegts", "-i", "pipe:0", "-map", "0", "-c", "copy"]
            .map(String::from)
            .to_vec();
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
                    slaves.push(format!("[f=flv:onfail=ignore:flvflags=no_duration_filesize:bsfs/a=aac_adtstoasc]{url}"));
                }
                // dentro de `tee` FFmpeg no traduce el código de códec de MPEG-TS al de FLV: se fija
                // a mano (H.264 = 7, AAC = 10) o FLV rechaza la cabecera
                args.extend(["-tag:v", "7", "-tag:a", "10", "-f", "tee"].map(String::from));
                args.push(slaves.join("|"));
            }
            Kind::Record => {
                std::fs::create_dir_all(&s.record_path)?;
                let stamp = timestamp();
                let ext = if s.record_mkv { "mkv" } else { "mp4" };
                let path = s.record_path.join(format!("MultiCast {stamp}.{ext}"));
                args.extend(["-bsf:a", "aac_adtstoasc"].map(String::from));
                if !s.record_mkv {
                    args.extend(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"].map(String::from));
                }
                args.push("-y".into());
                args.push(path.to_string_lossy().into_owned());
                file = Some(path);
            }
        }
        self.ensure_encoder(s)?;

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

        // paquetes del codificador -> stdin de esta salida (~8 s de margen)
        let (tx, rx): (Sender<Frame>, Receiver<Frame>) = bounded(4000);
        std::thread::spawn(move || {
            let mut stdin = stdin;
            while let Ok(f) = rx.recv() {
                if stdin.write_all(&f).is_err() {
                    break;
                }
            }
            drop(stdin); // cierra la tubería -> FFmpeg termina limpio
        });
        {
            // FPS, velocidad y frames perdidos son del codificador; tasa y tiempo, de esta salida
            let stats = stats.clone();
            let enc = self.enc.as_ref().map(|e| e.stats.clone());
            std::thread::spawn(move || {
                let own = Arc::new(Mutex::new(Stats::default()));
                let own2 = own.clone();
                let stats2 = stats.clone();
                let merge = move || {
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
            let finished = finished.clone();
            let exit_code = exit_code.clone();
            let child = child.clone();
            std::thread::spawn(move || {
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
                finished.store(true, Ordering::Release);
            });
        }
        if let Some(e) = &self.enc {
            e.subs.lock().push(Sub { kind, tx, started: false });
        }
        self.push_log(kind, Level::Info, format!("Iniciado ({}x{} @ {} fps, {}; codificador compartido)", s.width, s.height, s.fps, s.encoder.label()));
        self.sessions.push(Session { kind, started: Instant::now(), stats, file, dest_errors, stopping: false, finished, exit_code, child });
        Ok(())
    }

    /// Sin salidas activas, el codificador se para (cierra su entrada y termina limpio).
    fn release_encoder_if_idle(&mut self) {
        if self.sessions.iter().all(|s| s.stopping) {
            self.hub.clear();
            if let Some(e) = self.enc.take() {
                let (child, finished) = (e.child.clone(), e.finished.clone());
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
        if let Some(e) = &self.enc {
            e.subs.lock().retain(|s| s.kind != kind); // suelta el Sender -> la salida cierra stdin
        }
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
        self.release_encoder_if_idle();
    }

    /// Recoge las sesiones que terminaron (llamar cada frame de la interfaz).
    pub fn poll_ended(&mut self) -> Vec<Ended> {
        let mut ended = Vec::new();
        let mut i = 0;
        while i < self.sessions.len() {
            if self.sessions[i].finished.load(Ordering::Acquire) {
                let s = self.sessions.remove(i);
                if let Some(e) = &self.enc {
                    e.subs.lock().retain(|x| x.kind != s.kind);
                }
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

struct EncProc {
    stats: Arc<Mutex<Stats>>,
    finished: Arc<AtomicBool>,
    subs: Subs,
    child: Arc<Mutex<Child>>,
}

/// Salida suscrita al codificador; `started` = ya recibió cabeceras y un fotograma clave.
struct Sub {
    kind: Kind,
    tx: Sender<Frame>,
    started: bool,
}
type Subs = Arc<Mutex<Vec<Sub>>>;

fn push_line(log: &Mutex<VecDeque<LogLine>>, label: &str, level: Level, text: &str) {
    let mut l = log.lock();
    l.push_back(LogLine { level, text: format!("[{}] [{label}] {text}", chrono_now()) });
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
fn distribute(mut sock: std::net::TcpStream, subs: &Subs, log: &Arc<Mutex<VecDeque<LogLine>>>) {
    use std::io::Read;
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
