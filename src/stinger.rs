//! Transición «stinger»: un vídeo (normalmente .webm con transparencia) que tapa el cambio de
//! escena. FFmpeg se lanza por adelantado y se queda esperando con el primer frame listo, así
//! la transición empieza en el mismo instante en que se pulsa la escena.

use crate::sources::{Feed, FrameData};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Id reservado para la textura del stinger en el compositor.
pub const STINGER_ID: u64 = u64::MAX - 7;

#[derive(Clone, PartialEq, Debug)]
pub struct StingerSpec {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Un stinger preparado (o en reproducción).
pub struct Stinger {
    pub spec: StingerSpec,
    pub feed: Arc<Feed>,
    pub finished: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    go: Option<mpsc::Sender<()>>,
    child: Arc<parking_lot::Mutex<Option<Child>>>,
}

impl Stinger {
    pub fn prepare(ffmpeg: &str, spec: StingerSpec) -> Self {
        let feed = Arc::new(Feed::default());
        let finished = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let rd = ready.clone();
        let (tx, rx) = mpsc::channel::<()>();
        let child_slot = Arc::new(parking_lot::Mutex::new(None));
        let (f, fin, slot, sp, ff) = (feed.clone(), finished.clone(), child_slot.clone(), spec.clone(), ffmpeg.to_string());
        std::thread::Builder::new()
            .name("stinger".into())
            .spawn(move || {
                if let Err(e) = run(&ff, &sp, &f, &rd, rx, &slot) {
                    f.set_error(e);
                }
                fin.store(true, Ordering::Release);
            })
            .expect("hilo stinger");
        Self { spec, feed, finished, ready, go: Some(tx), child: child_slot }
    }

    /// Empieza a reproducir.
    pub fn play(&mut self) {
        if let Some(tx) = self.go.take() {
            let _ = tx.send(());
        }
    }

    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

impl Drop for Stinger {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.lock().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn run(ffmpeg: &str, spec: &StingerSpec, feed: &Feed, ready: &AtomicBool, go: mpsc::Receiver<()>, slot: &parking_lot::Mutex<Option<Child>>) -> Result<(), String> {
    // múltiplos de 4 para empaquetar U y V en filas enteras
    let (w, h) = (spec.width & !3, spec.height & !3);
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    // el decodificador nativo de FFmpeg ignora el canal alfa de VP8/VP9: usar libvpx
    let lower = spec.path.to_lowercase();
    if lower.ends_with(".webm") {
        cmd.args(["-c:v", "libvpx-vp9"]);
    }
    // YUVA 4:2:0 tal cual sale del decodificador: la conversión a RGB la hace la GPU
    // (2,5 bytes por píxel en vez de 4, y sin conversión de color en la CPU)
    cmd.args(["-threads", "2", "-i", &spec.path, "-an", "-vf"]);
    cmd.arg(format!("fps={},scale={w}:{h}:flags=fast_bilinear,format=yuva420p", spec.fps.max(1)));
    cmd.args(["-f", "rawvideo", "-pix_fmt", "yuva420p", "pipe:1"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("No se pudo iniciar FFmpeg para la transición: {e}"))?;
    let mut out = child.stdout.take().ok_or("sin salida")?;
    *slot.lock() = Some(child);
    let size = (w * h * 5 / 2) as usize;
    let mut read = |buf: &mut Vec<u8>| -> bool {
        buf.resize(size, 0);
        out.read_exact(buf).is_ok()
    };
    // primer frame listo; FFmpeg se queda bloqueado en la tubería hasta que leamos más
    let mut first = Vec::new();
    if !read(&mut first) {
        return Err(format!("No se pudo leer la transición «{}»", spec.path));
    }
    ready.store(true, Ordering::Release);
    if go.recv().is_err() {
        return Ok(()); // descartado sin usar
    }
    let frame = Duration::from_secs_f64(1.0 / spec.fps.max(1) as f64);
    let t0 = Instant::now();
    feed.publish(FrameData { width: w, height: h, rgba: first, fmt: 3 });
    let mut n = 1u32;
    loop {
        let mut buf = Vec::new();
        if !read(&mut buf) {
            break;
        }
        let due = t0 + frame * n;
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        feed.publish(FrameData { width: w, height: h, rgba: buf, fmt: 3 });
        n += 1;
    }
    // último frame visible un instante y fin (el hilo marca `finished`)
    std::thread::sleep(frame);
    Ok(())
}
