//! Captura de monitor con DXGI Desktop Duplication (la que usa OBS): sin el borde amarillo de
//! Windows Graphics Capture en Windows 10, y solo entrega frames cuando la pantalla cambia.
//! El cursor no viene en la imagen: se dibuja encima. Las ventanas (juegos) se capturan igual,
//! recortando su área del monitor: sin borde amarillo y con el cursor al día.

use crate::sources::{Feed, FrameData};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_capture::dxgi_duplication_api::{DxgiDuplicationApi, DxgiDuplicationFormat, Error as DupError};
use windows_capture::monitor::Monitor;

/// Imagen de un cursor: BGRA premultiplicado, tamaño y punto activo.
struct CursorImg {
    w: i32,
    h: i32,
    hot: (i32, i32),
    bgra: Vec<u8>,
}

fn render_cursor(hc: HCURSOR) -> Option<CursorImg> {
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(hc.into(), &mut ii).ok()?;
        let mut bm = BITMAP::default();
        let src = if !ii.hbmColor.is_invalid() { ii.hbmColor } else { ii.hbmMask };
        GetObjectW(src.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let w = bm.bmWidth.max(1);
        // sin bitmap de color, la máscara tiene doble altura (AND + XOR)
        let h = if ii.hbmColor.is_invalid() { bm.bmHeight / 2 } else { bm.bmHeight }.max(1);
        let hot = (ii.xHotspot as i32, ii.yHotspot as i32);
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
        // dibujar sobre negro y sobre blanco: alfa = 255 - (blanco - negro)
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut planes: Vec<Vec<u8>> = Vec::new();
        for bg in [0u8, 255u8] {
            let mut bits = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { break };
            let old = SelectObject(dc, dib.into());
            std::ptr::write_bytes(bits as *mut u8, bg, (w * h * 4) as usize);
            let _ = DrawIconEx(dc, 0, 0, hc.into(), w, h, 0, None, DI_NORMAL);
            let _ = GdiFlush();
            planes.push(std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec());
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
        }
        let _ = DeleteDC(dc);
        if planes.len() != 2 {
            return None;
        }
        let (b, wh) = (&planes[0], &planes[1]);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for i in 0..(w * h) as usize {
            let o = i * 4;
            let a = 255 - (wh[o + 1] as i32 - b[o + 1] as i32).clamp(0, 255);
            // sobre negro, el color ya está premultiplicado por el alfa
            bgra[o] = b[o];
            bgra[o + 1] = b[o + 1];
            bgra[o + 2] = b[o + 2];
            bgra[o + 3] = a as u8;
        }
        Some(CursorImg { w, h, hot, bgra })
    }
}

/// Mezcla el cursor (premultiplicado) en un frame BGRA/RGBA sin relleno.
fn blend_cursor(frame: &mut [u8], fw: u32, fh: u32, is_bgra: bool, c: &CursorImg, x0: i32, y0: i32) {
    for cy in 0..c.h {
        let y = y0 + cy;
        if y < 0 || y >= fh as i32 {
            continue;
        }
        for cx in 0..c.w {
            let x = x0 + cx;
            if x < 0 || x >= fw as i32 {
                continue;
            }
            let s = ((cy * c.w + cx) * 4) as usize;
            let a = c.bgra[s + 3] as u32;
            if a == 0 {
                continue;
            }
            let d = ((y as u32 * fw + x as u32) * 4) as usize;
            let (sb, sg, sr) = (c.bgra[s] as u32, c.bgra[s + 1] as u32, c.bgra[s + 2] as u32);
            let (src0, src2) = if is_bgra { (sb, sr) } else { (sr, sb) };
            let inv = 255 - a;
            frame[d] = (src0 + frame[d] as u32 * inv / 255).min(255) as u8;
            frame[d + 1] = (sg + frame[d + 1] as u32 * inv / 255).min(255) as u8;
            frame[d + 2] = (src2 + frame[d + 2] as u32 * inv / 255).min(255) as u8;
        }
    }
}

/// Qué se captura: un monitor entero o el área de una ventana (recortada del monitor donde está).
pub enum Target {
    Monitor(usize),
    /// Ventana buscada por título / proceso: si se cierra y se vuelve a abrir (p. ej. el juego
    /// se reinicia) se vuelve a encontrar sola.
    Window { title: String, process: String },
}

/// Arranca la captura. Devuelve la señal de parada.
pub fn start(target: Target, fps: u32, feed: Arc<Feed>) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::Builder::new()
        .name("captura-dxgi".into())
        .spawn(move || run(&target, fps, &feed, &s))
        .expect("hilo de captura");
    stop
}

fn open(mon: Monitor, what: &str) -> Result<(DxgiDuplicationApi, RECT), String> {
    let api = DxgiDuplicationApi::new_options(mon, &[DxgiDuplicationFormat::Bgra8, DxgiDuplicationFormat::Rgba8]).map_err(|e| format!("No se pudo capturar {what}: {e}"))?;
    let desc = unsafe { api.output().GetDesc() }.map_err(|e| e.message())?;
    Ok((api, desc.DesktopCoordinates))
}

/// Área de cliente de la ventana en coordenadas de pantalla (sin barra de título ni bordes).
fn client_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r).ok()?;
        let mut p = windows::Win32::Foundation::POINT { x: 0, y: 0 };
        if !ClientToScreen(hwnd, &mut p).as_bool() {
            return None;
        }
        Some(RECT { left: p.x, top: p.y, right: p.x + r.right, bottom: p.y + r.bottom })
    }
}

fn run(target: &Target, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    let interval = Duration::from_micros(1_000_000 / fps.clamp(1, 120) as u64);
    let mut cursors: HashMap<isize, Option<CursorImg>> = HashMap::new();
    let mut scratch = Vec::new();
    'reopen: while !stop.load(Ordering::Acquire) {
        // ventana (si toca) y monitor a duplicar
        let (hwnd, hmon) = match target {
            Target::Monitor(_) => (None, None),
            Target::Window { title, process } => match crate::sources::find_window(title, process) {
                Some(w) => {
                    let hwnd = HWND(w.as_raw_hwnd());
                    (Some(hwnd), Some(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }))
                }
                None => {
                    feed.set_error(format!("Ventana \"{title}\" no encontrada (se reintenta sola)"));
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            },
        };
        let opened = match (target, hmon) {
            (Target::Monitor(i), _) => Monitor::from_index(*i).map_err(|e| format!("Pantalla {i} no encontrada: {e}")).and_then(|m| open(m, &format!("la pantalla {i}"))),
            (_, Some(h)) => open(Monitor::from_raw_hmonitor(h.0), "la ventana"),
            _ => Err("sin monitor".into()),
        };
        let (mut api, origin) = match opened {
            Ok(v) => v,
            Err(e) => {
                feed.set_error(e);
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let is_bgra = api.format() == DxgiDuplicationFormat::Bgra8;
        let mut last = Instant::now() - interval;
        while !stop.load(Ordering::Acquire) {
            // limitar a los FPS del lienzo: DXGI acumula los cambios hasta el siguiente frame
            let wait = interval.saturating_sub(last.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            // recorte de la ventana dentro del monitor (None = monitor entero)
            let mut crop = None;
            if let Some(hwnd) = hwnd {
                unsafe {
                    if !IsWindow(Some(hwnd)).as_bool() {
                        continue 'reopen; // se cerró: buscarla otra vez
                    }
                    if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) != hmon.unwrap_or_default() {
                        continue 'reopen; // se movió a otro monitor
                    }
                    if IsIconic(hwnd).as_bool() {
                        // minimizada: se queda el último frame
                        let _ = api.acquire_next_frame(100);
                        continue;
                    }
                }
                let Some(r) = client_rect(hwnd) else { continue };
                let x0 = (r.left.max(origin.left) - origin.left) as u32;
                let y0 = (r.top.max(origin.top) - origin.top) as u32;
                let x1 = (r.right.min(origin.right) - origin.left).max(0) as u32;
                let y1 = (r.bottom.min(origin.bottom) - origin.top).max(0) as u32;
                if x1 <= x0 + 1 || y1 <= y0 + 1 {
                    let _ = api.acquire_next_frame(100);
                    continue; // fuera de la pantalla
                }
                crop = Some((x0, y0, x1, y1));
            }
            match api.acquire_next_frame(100) {
                Ok(mut frame) => {
                    if !feed.wanted() {
                        continue;
                    }
                    last = Instant::now();
                    let buf = match crop {
                        Some((x0, y0, x1, y1)) => frame.buffer_crop(x0, y0, x1, y1),
                        None => frame.buffer(),
                    };
                    let Ok(buf) = buf else { continue };
                    let (w, h) = (buf.width(), buf.height());
                    let data = buf.as_nopadding_buffer(&mut scratch);
                    if data.len() != (w * h * 4) as usize {
                        continue;
                    }
                    let mut px = data.to_vec();
                    let (ox, oy) = crop.map(|c| (c.0 as i32, c.1 as i32)).unwrap_or((0, 0));
                    unsafe {
                        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
                        if GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() {
                            let img = cursors.entry(ci.hCursor.0 as isize).or_insert_with(|| render_cursor(ci.hCursor));
                            if let Some(c) = img {
                                let x = ci.ptScreenPos.x - origin.left - ox - c.hot.0;
                                let y = ci.ptScreenPos.y - origin.top - oy - c.hot.1;
                                blend_cursor(&mut px, w, h, is_bgra, c, x, y);
                            }
                        }
                    }
                    feed.publish(FrameData { width: w, height: h, rgba: px, fmt: if is_bgra { 1 } else { 0 } });
                }
                Err(DupError::Timeout) => {}
                Err(_) => {
                    // cambio de resolución, pantalla de UAC, etc.: volver a abrir
                    std::thread::sleep(Duration::from_millis(200));
                    continue 'reopen;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Abre el Bloc de notas, lo captura como ventana y guarda una imagen. Comprueba que el
    /// tamaño es el del área de cliente de la ventana.
    #[test]
    #[ignore]
    fn window_capture_crops() {
        let mut np = std::process::Command::new("notepad.exe").spawn().expect("notepad");
        std::thread::sleep(Duration::from_millis(1500));
        let feed = Arc::new(Feed::default());
        let stop = start(Target::Window { title: "Bloc de notas".into(), process: "notepad.exe".into() }, 30, feed.clone());
        let mut got = None;
        for _ in 0..40 {
            feed.touch();
            std::thread::sleep(Duration::from_millis(50));
            if let Some((_, f)) = feed.take_if_newer(0) {
                got = Some(f);
            }
        }
        stop.store(true, Ordering::Release);
        let win = crate::sources::find_window("Bloc de notas", "notepad.exe").map(|w| HWND(w.as_raw_hwnd()));
        let r = win.and_then(client_rect);
        let _ = np.kill();
        let f = got.expect("sin frames de la ventana");
        let r = r.expect("ventana");
        println!("frame {}x{} · cliente {}x{} · error {:?}", f.width, f.height, r.right - r.left, r.bottom - r.top, feed.error.lock().clone());
        let mut rgba = f.rgba.clone();
        if f.fmt == 1 {
            rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        }
        if let Ok(dir) = std::env::var("MCS_SHOT") {
            image::RgbaImage::from_raw(f.width, f.height, rgba).unwrap().save(dir).unwrap();
        }
        assert_eq!((f.width as i32, f.height as i32), (r.right - r.left, r.bottom - r.top));
    }
}
