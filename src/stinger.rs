//! Transición «stinger»: un vídeo (normalmente .webm con transparencia) que tapa el cambio de
//! escena. Se decodifica por adelantado y se queda esperando con el primer frame listo, así
//! la transición empieza en el mismo instante en que se pulsa la escena.

use crate::sources::{Feed, FrameData};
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
    stop: Arc<AtomicBool>,
}

impl Stinger {
    pub fn prepare(spec: StingerSpec) -> Self {
        let feed = Arc::new(Feed::default());
        let finished = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let rd = ready.clone();
        let (tx, rx) = mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let (f, fin, st, sp) = (feed.clone(), finished.clone(), stop.clone(), spec.clone());
        std::thread::Builder::new()
            .name("stinger".into())
            .spawn(move || {
                if let Err(e) = run(&sp, &f, &rd, rx, &st) {
                    f.set_error(e);
                }
                fin.store(true, Ordering::Release);
            })
            .expect("hilo stinger");
        Self { spec, feed, finished, ready, go: Some(tx), stop }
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
        self.stop.store(true, Ordering::Release);
    }
}

fn run(spec: &StingerSpec, feed: &Feed, ready: &AtomicBool, go: mpsc::Receiver<()>, stop: &AtomicBool) -> Result<(), String> {
    // múltiplos de 4 para empaquetar U y V en filas enteras
    let (w, h) = (spec.width & !3, spec.height & !3);
    // el decodificador nativo de FFmpeg ignora el canal alfa de VP8/VP9: usar libvpx
    let lower = spec.path.to_lowercase();
    let decoder = if lower.ends_with(".webm") { Some("libvpx-vp9") } else { None };
    let o = crate::avdec::Opts {
        url: &spec.path,
        format: None,
        input_opts: Vec::new(),
        decoder,
        width: w,
        height: h,
        // YUVA 4:2:0: la conversión a RGB la hace la GPU (2,5 bytes por píxel, sin conversión en la CPU)
        out: crate::avdec::OutFmt::Yuva420p,
        fit: crate::avdec::Fit::Stretch,
        realtime: false,
        looped: false,
        threads: 2,
        want: None,
    };
    let frame = Duration::from_secs_f64(1.0 / spec.fps.max(1) as f64);
    let mut t0 = None::<Instant>;
    let mut n = 0u32;
    let mut on_frame = |buf: Vec<u8>| -> bool {
        match t0 {
            None => {
                // primer fotograma listo: se espera a que empiece la transición
                ready.store(true, Ordering::Release);
                if go.recv().is_err() {
                    return false; // descartado sin usar
                }
                t0 = Some(Instant::now());
            }
            Some(t) => {
                let due = t + frame * n;
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
            }
        }
        feed.publish(FrameData { width: w, height: h, rgba: buf, fmt: 3 });
        n += 1;
        true
    };
    let end = crate::avdec::run(&o, stop, &mut on_frame, None).map_err(|e| format!("No se pudo leer la transición «{}»: {e}", spec.path))?;
    if end.frames == 0 {
        return Err(format!("No se pudo leer la transición «{}»", spec.path));
    }
    // último frame visible un instante y fin (el hilo marca `finished`)
    std::thread::sleep(frame);
    Ok(())
}
