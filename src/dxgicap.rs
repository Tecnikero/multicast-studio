//! Captura de monitor con DXGI Desktop Duplication (la que usa OBS): sin el borde amarillo de
//! Windows Graphics Capture en Windows 10, y solo entrega frames cuando la pantalla cambia.
//! El cursor no viene en la imagen: se dibuja encima.

use crate::sources::{Feed, FrameData};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;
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

/// Arranca la captura del monitor `index` (1-based). Devuelve la señal de parada.
pub fn start(index: usize, fps: u32, feed: Arc<Feed>) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::Builder::new()
        .name("captura-dxgi".into())
        .spawn(move || run(index, fps, &feed, &s))
        .expect("hilo de captura");
    stop
}

fn open(index: usize) -> Result<(DxgiDuplicationApi, RECT), String> {
    let mon = Monitor::from_index(index).map_err(|e| format!("Pantalla {index} no encontrada: {e}"))?;
    let api = DxgiDuplicationApi::new_options(mon, &[DxgiDuplicationFormat::Bgra8, DxgiDuplicationFormat::Rgba8]).map_err(|e| format!("No se pudo capturar la pantalla {index}: {e}"))?;
    let desc = unsafe { api.output().GetDesc() }.map_err(|e| e.message())?;
    Ok((api, desc.DesktopCoordinates))
}

fn run(index: usize, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    let interval = Duration::from_micros(1_000_000 / fps.clamp(1, 120) as u64);
    let mut cursors: HashMap<isize, Option<CursorImg>> = HashMap::new();
    let mut scratch = Vec::new();
    'reopen: while !stop.load(Ordering::Acquire) {
        let (mut api, origin) = match open(index) {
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
            match api.acquire_next_frame(100) {
                Ok(mut frame) => {
                    if !feed.wanted() {
                        continue;
                    }
                    last = Instant::now();
                    let Ok(buf) = frame.buffer() else { continue };
                    let (w, h) = (buf.width(), buf.height());
                    let data = buf.as_nopadding_buffer(&mut scratch);
                    if data.len() != (w * h * 4) as usize {
                        continue;
                    }
                    let mut px = data.to_vec();
                    unsafe {
                        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
                        if GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() {
                            let img = cursors.entry(ci.hCursor.0 as isize).or_insert_with(|| render_cursor(ci.hCursor));
                            if let Some(c) = img {
                                let x = ci.ptScreenPos.x - origin.left - c.hot.0;
                                let y = ci.ptScreenPos.y - origin.top - c.hot.1;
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
