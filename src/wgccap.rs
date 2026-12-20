//! Respaldo para juegos en pantalla completa exclusiva (DXGI los ve negros): captura de la
//! ventana con Windows Graphics Capture. Puede llevar borde amarillo en Windows 10.
//! El cursor lo dibujamos nosotros (como en DXGI): el de WGC sale aunque el juego lo oculte.

use crate::dxgicap::{CursorImg, blend_cursor, client_rect, is_fullscreen, render_cursor};
use crate::sources::{Feed, FrameData};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::*;
use windows_capture::window::Window;

/// ms desde que arrancó el proceso (para el vigilante).
fn now_ms() -> u64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

struct Cap {
    feed: Arc<Feed>,
    hwnd: isize,
    interval: Duration,
    last: Instant,
    scratch: Vec<u8>,
    cursors: HashMap<isize, Option<CursorImg>>,
    /// Último frame recibido (ms), lo mira el vigilante.
    arrived: Arc<AtomicU64>,
}

impl GraphicsCaptureApiHandler for Cap {
    type Flags = (Arc<Feed>, u32, isize, Arc<AtomicU64>);
    type Error = String;
    fn new(ctx: Context<Self::Flags>) -> Result<Self, String> {
        let (feed, fps, hwnd, arrived) = ctx.flags;
        let interval = Duration::from_micros(1_000_000 / fps.clamp(1, 120) as u64);
        Ok(Self { feed, hwnd, interval, last: Instant::now() - interval, scratch: Vec::new(), cursors: HashMap::new(), arrived })
    }
    fn on_frame_arrived(&mut self, frame: &mut Frame, _c: InternalCaptureControl) -> Result<(), String> {
        self.arrived.store(now_ms(), Ordering::Relaxed);
        if self.last.elapsed() < self.interval || !self.feed.wanted() {
            return Ok(());
        }
        self.last = Instant::now();
        let hwnd = HWND(self.hwnd as *mut _);
        // pantalla completa: sin barra de título; en ventana se quita si se puede
        let titled = frame.buffer_without_title_bar().is_ok();
        let buf = if titled { frame.buffer_without_title_bar() } else { frame.buffer() }.map_err(|e| e.to_string())?;
        let (w, h) = (buf.width(), buf.height());
        let data = buf.as_nopadding_buffer(&mut self.scratch);
        if data.len() != (w * h * 4) as usize {
            return Ok(());
        }
        let mut px = data.to_vec();
        // cursor: solo si Windows lo muestra (los juegos lo ocultan al jugar)
        unsafe {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() {
                let origin = if titled { client_rect(hwnd) } else { None }.or_else(|| {
                    let mut r = RECT::default();
                    GetWindowRect(hwnd, &mut r).ok().map(|_| r)
                });
                if let Some(o) = origin {
                    let img = self.cursors.entry(ci.hCursor.0 as isize).or_insert_with(|| render_cursor(ci.hCursor));
                    if let Some(c) = img {
                        blend_cursor(&mut px, w, h, true, c, ci.ptScreenPos.x - o.left - c.hot.0, ci.ptScreenPos.y - o.top - c.hot.1);
                    }
                }
            }
        }
        self.feed.publish(FrameData { width: w, height: h, rgba: px, fmt: 1 });
        Ok(())
    }
}

/// Captura la ventana con WGC. Vuelve (para que se pruebe otra vez DXGI) si la ventana se
/// cierra, deja de estar a pantalla completa, o si se está mostrando y WGC deja de entregar
/// imagen unos segundos (si no, se quedaría el último frame congelado).
pub fn run_window(hwnd: HWND, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    let item = Window::from_raw_hwnd(hwnd.0);
    let arrived = Arc::new(AtomicU64::new(now_ms()));
    let mk = |border| {
        Settings::new(
            item,
            CursorCaptureSettings::WithoutCursor,
            border,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            (feed.clone(), fps, hwnd.0 as isize, arrived.clone()),
        )
    };
    // Windows 10 antiguo no deja quitar el borde: reintentar con el de serie
    let ctl = match Cap::start_free_threaded(mk(DrawBorderSettings::WithoutBorder)) {
        Ok(c) => c,
        Err(_) => match Cap::start_free_threaded(mk(DrawBorderSettings::Default)) {
            Ok(c) => c,
            Err(e) => {
                crate::output::log_to_file(&format!("[CAPTURA] la captura de Windows falló: {e}"));
                feed.set_error(format!("No se pudo capturar la ventana: {e}"));
                std::thread::sleep(Duration::from_secs(2));
                return;
            }
        },
    };
    crate::output::log_to_file("[CAPTURA] captura de Windows iniciada");
    // tiempo visible y mostrándose sin recibir imagen
    let mut visible_since = Instant::now();
    let mut was_visible = false;
    loop {
        if stop.load(Ordering::Acquire) || ctl.is_finished() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            break;
        }
        let iconic = unsafe { IsIconic(hwnd).as_bool() };
        if !iconic && !is_fullscreen(hwnd) {
            crate::output::log_to_file("[CAPTURA] la ventana ya no está a pantalla completa: vuelvo a la captura normal");
            break;
        }
        let visible = !iconic && feed.wanted();
        if visible && !was_visible {
            visible_since = Instant::now();
        }
        was_visible = visible;
        let silent = now_ms().saturating_sub(arrived.load(Ordering::Relaxed));
        if visible && visible_since.elapsed() > Duration::from_secs(4) && silent > 4000 {
            crate::output::log_to_file(&format!("[CAPTURA] la captura de Windows no entrega imagen desde hace {:.1} s: se reinicia", silent as f64 / 1000.0));
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = ctl.stop();
}
