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

/// De dónde sale el origen del frame en la pantalla (para colocar el cursor).
#[derive(Clone, Copy)]
pub enum Origin {
    Window(isize),
    Monitor(RECT),
}

struct Cap {
    feed: Arc<Feed>,
    origin: Origin,
    fps: u32,
    last: Instant,
    scratch: Vec<u8>,
    cursors: HashMap<isize, Option<CursorImg>>,
    /// Último frame recibido (ms), lo mira el vigilante.
    arrived: Arc<AtomicU64>,
}

impl GraphicsCaptureApiHandler for Cap {
    type Flags = (Arc<Feed>, u32, Origin, Arc<AtomicU64>);
    type Error = String;
    fn new(ctx: Context<Self::Flags>) -> Result<Self, String> {
        let (feed, fps, origin, arrived) = ctx.flags;
        Ok(Self { feed, origin, fps, last: Instant::now() - Duration::from_secs(1), scratch: Vec::new(), cursors: HashMap::new(), arrived })
    }
    fn on_frame_arrived(&mut self, frame: &mut Frame, _c: InternalCaptureControl) -> Result<(), String> {
        self.arrived.store(now_ms(), Ordering::Relaxed);
        if self.last.elapsed() < crate::sources::capture_interval(self.fps) || !self.feed.wanted() {
            return Ok(());
        }
        self.last = Instant::now();
        // pantalla completa: sin barra de título; en ventana se quita si se puede
        let titled = matches!(self.origin, Origin::Window(_)) && frame.buffer_without_title_bar().is_ok();
        let buf = if titled { frame.buffer_without_title_bar() } else { frame.buffer() }.map_err(|e| e.to_string())?;
        let (w, h) = (buf.width(), buf.height());
        let data = buf.as_nopadding_buffer(&mut self.scratch);
        if data.len() != (w * h * 4) as usize {
            return Ok(());
        }
        let mut px = crate::sources::take_buf(data.len());
        px.extend_from_slice(data);
        // cursor: solo si Windows lo muestra (los juegos lo ocultan al jugar)
        unsafe {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() {
                let origin = match self.origin {
                    Origin::Monitor(r) => Some(r),
                    Origin::Window(h) => {
                        let hwnd = HWND(h as *mut _);
                        if titled { client_rect(hwnd) } else { None }.or_else(|| {
                            let mut r = RECT::default();
                            GetWindowRect(hwnd, &mut r).ok().map(|_| r)
                        })
                    }
                };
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

/// Arranca WGC sobre un elemento (ventana o monitor). Reintenta con el borde de serie si
/// Windows 10 no deja quitarlo.
fn start<T>(item: T, origin: Origin, fps: u32, feed: &Arc<Feed>, arrived: &Arc<AtomicU64>) -> Option<windows_capture::capture::CaptureControl<Cap, String>>
where
    T: TryInto<GraphicsCaptureItemType> + Copy + Send + 'static,
{
    let mk = |border| {
        Settings::new(
            item,
            CursorCaptureSettings::WithoutCursor,
            border,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            (feed.clone(), fps, origin, arrived.clone()),
        )
    };
    match Cap::start_free_threaded(mk(DrawBorderSettings::WithoutBorder)) {
        Ok(c) => Some(c),
        Err(_) => match Cap::start_free_threaded(mk(DrawBorderSettings::Default)) {
            Ok(c) => Some(c),
            Err(e) => {
                crate::output::log_to_file(&format!("[CAPTURA] la captura de Windows falló: {e}"));
                feed.set_error(format!("No se pudo capturar: {e}"));
                std::thread::sleep(Duration::from_secs(2));
                None
            }
        },
    }
}

/// Monitor con WGC (respaldo cuando DXGI no puede duplicar esa pantalla, p. ej. portátiles con
/// dos GPU). Vuelve si se pide parar o si deja de entregar imagen (para reintentar).
pub fn run_monitor(hmon: isize, rect: RECT, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    let arrived = Arc::new(AtomicU64::new(now_ms()));
    let mon = windows_capture::monitor::Monitor::from_raw_hmonitor(hmon as *mut std::ffi::c_void);
    let Some(ctl) = start(mon, Origin::Monitor(rect), fps, feed, &arrived) else { return };
    crate::output::log_to_file("[CAPTURA] pantalla con la captura de Windows (DXGI no disponible)");
    while !stop.load(Ordering::Acquire) && !ctl.is_finished() {
        // un escritorio quieto no entrega frames: solo se reinicia si lleva mucho sin nada
        if feed.wanted() && now_ms().saturating_sub(arrived.load(Ordering::Relaxed)) > 30_000 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = ctl.stop();
}

/// Captura la ventana con WGC. Vuelve (para que se pruebe otra vez DXGI) si la ventana se
/// cierra, deja de estar a pantalla completa, o si se está mostrando y WGC deja de entregar
/// imagen unos segundos (si no, se quedaría el último frame congelado).
pub fn run_window(hwnd: HWND, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool, need_fullscreen: bool) {
    let item = Window::from_raw_hwnd(hwnd.0);
    let arrived = Arc::new(AtomicU64::new(now_ms()));
    let Some(ctl) = start(item, Origin::Window(hwnd.0 as isize), fps, feed, &arrived) else { return };
    crate::output::log_to_file("[CAPTURA] captura de Windows iniciada");
    // tiempo visible y mostrándose sin recibir imagen
    let mut visible_since = Instant::now();
    let mut was_visible = false;
    loop {
        if stop.load(Ordering::Acquire) || ctl.is_finished() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            break;
        }
        let iconic = unsafe { IsIconic(hwnd).as_bool() };
        if need_fullscreen && !iconic && !is_fullscreen(hwnd) {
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
