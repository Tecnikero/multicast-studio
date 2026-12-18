//! Respaldo para juegos en pantalla completa exclusiva (DXGI los ve negros): captura de la
//! ventana con Windows Graphics Capture. Puede llevar borde amarillo en Windows 10.

use crate::sources::{Feed, FrameData};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::settings::*;
use windows_capture::window::Window;

struct Cap {
    feed: Arc<Feed>,
    interval: Duration,
    last: Instant,
    scratch: Vec<u8>,
}

impl GraphicsCaptureApiHandler for Cap {
    type Flags = (Arc<Feed>, u32);
    type Error = String;
    fn new(ctx: Context<Self::Flags>) -> Result<Self, String> {
        let (feed, fps) = ctx.flags;
        let interval = Duration::from_micros(1_000_000 / fps.clamp(1, 120) as u64);
        Ok(Self { feed, interval, last: Instant::now() - interval, scratch: Vec::new() })
    }
    fn on_frame_arrived(&mut self, frame: &mut Frame, _c: InternalCaptureControl) -> Result<(), String> {
        if self.last.elapsed() < self.interval || !self.feed.wanted() {
            return Ok(());
        }
        self.last = Instant::now();
        // pantalla completa: sin barra de título; en ventana se quita si se puede
        let titled = frame.buffer_without_title_bar().is_ok();
        let buf = if titled { frame.buffer_without_title_bar() } else { frame.buffer() }.map_err(|e| e.to_string())?;
        let (w, h) = (buf.width(), buf.height());
        let data = buf.as_nopadding_buffer(&mut self.scratch);
        if data.len() == (w * h * 4) as usize {
            self.feed.publish(FrameData { width: w, height: h, rgba: data.to_vec(), fmt: 1 });
        }
        Ok(())
    }
}

/// Captura la ventana hasta que se cierre o se pida parar.
pub fn run_window(hwnd: HWND, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    let item = Window::from_raw_hwnd(hwnd.0);
    let mk = |border| {
        Settings::new(
            item,
            CursorCaptureSettings::WithCursor,
            border,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            (feed.clone(), fps),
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
    while !stop.load(Ordering::Acquire) && unsafe { IsWindow(Some(hwnd)).as_bool() } && !ctl.is_finished() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = ctl.stop();
}
