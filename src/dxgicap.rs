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
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_capture::dxgi_duplication_api::{DxgiDuplicationApi, DxgiDuplicationFormat, Error as DupError};
use windows_capture::monitor::Monitor;

/// Imagen de un cursor: BGRA premultiplicado, tamaño y punto activo.
pub(crate) struct CursorImg {
    w: i32,
    h: i32,
    pub(crate) hot: (i32, i32),
    bgra: Vec<u8>,
}

pub(crate) fn render_cursor(hc: HCURSOR) -> Option<CursorImg> {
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
pub(crate) fn blend_cursor(frame: &mut [u8], fw: u32, fh: u32, is_bgra: bool, c: &CursorImg, x0: i32, y0: i32) {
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

/// Qué parte del monitor quiere una fuente.
#[derive(Clone, Copy)]
enum Crop {
    Full,
    /// Rectángulo en coordenadas de pantalla.
    Rect(RECT),
    /// Nada (ventana minimizada o fuera de la pantalla): se queda el último frame.
    Hidden,
}

/// Una fuente suscrita a la duplicación de un monitor.
struct Sub {
    feed: Arc<Feed>,
    crop: parking_lot::Mutex<Crop>,
    stop: AtomicBool,
    /// Último frame con imagen (no negro). En pantalla completa exclusiva DXGI no entrega
    /// nada o solo negro: si pasa mucho sin imagen se cambia a la captura de Windows.
    good: parking_lot::Mutex<Instant>,
}

/// Windows solo deja duplicar cada monitor UNA vez por programa: todas las fuentes de un
/// monitor (pantalla completa y ventanas/juegos que estén en él) comparten una duplicación.
struct Hub {
    subs: parking_lot::Mutex<Vec<Arc<Sub>>>,
}

/// Veces que una ventana pasó a la captura de Windows (pruebas).
pub(crate) static WGC_FALLBACKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Monitores donde DXGI no funciona en este equipo: se capturan con WGC.
static DXGI_BROKEN: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<isize>>> = std::sync::LazyLock::new(Default::default);

fn dxgi_broken(hmon: HMONITOR) -> bool {
    DXGI_BROKEN.lock().contains(&(hmon.0 as isize))
}

fn monitor_rect(hmon: HMONITOR) -> RECT {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(hmon, &mut mi);
    }
    mi.rcMonitor
}

static HUBS: std::sync::LazyLock<parking_lot::Mutex<HashMap<isize, Arc<Hub>>>> = std::sync::LazyLock::new(Default::default);

fn subscribe(hmon: HMONITOR, sub: Arc<Sub>, fps: u32) {
    let mut hubs = HUBS.lock();
    let key = hmon.0 as isize;
    if let Some(h) = hubs.get(&key) {
        h.subs.lock().push(sub);
        return;
    }
    let hub = Arc::new(Hub { subs: parking_lot::Mutex::new(vec![sub]) });
    hubs.insert(key, hub.clone());
    std::thread::Builder::new()
        .name("captura-dxgi".into())
        .spawn(move || hub_run(key, &hub, fps))
        .expect("hilo de captura");
}

/// Arranca la captura. Devuelve la señal de parada.
pub fn start(target: Target, fps: u32, feed: Arc<Feed>) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::Builder::new()
        .name("captura-dxgi-fuente".into())
        .spawn(move || match target {
            Target::Monitor(i) => track_monitor(i, fps, &feed, &s),
            Target::Window { title, process } => track_window(&title, &process, fps, &feed, &s),
        })
        .expect("hilo de captura");
    stop
}

fn track_monitor(index: usize, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    // el monitor puede no estar conectado todavía: reintentar
    let hmon = loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        // compatibilidad: configuraciones viejas guardaban el número de DISPLAY (p. ej. 8)
        let found = Monitor::from_index(index).or_else(|e| Monitor::enumerate().ok().and_then(|all| all.into_iter().find(|m| m.index().ok() == Some(index))).ok_or(e));
        match found {
            Ok(m) => break HMONITOR(m.as_raw_hmonitor()),
            Err(e) => {
                feed.set_error(format!("Pantalla {index} no encontrada: {e}"));
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    };
    while !stop.load(Ordering::Acquire) {
        if dxgi_broken(hmon) {
            crate::wgccap::run_monitor(hmon.0 as isize, monitor_rect(hmon), fps, feed, stop);
            continue;
        }
        let sub = Arc::new(Sub { feed: feed.clone(), crop: parking_lot::Mutex::new(Crop::Full), stop: AtomicBool::new(false), good: parking_lot::Mutex::new(Instant::now()) });
        subscribe(hmon, sub.clone(), fps);
        while !stop.load(Ordering::Acquire) && !dxgi_broken(hmon) {
            std::thread::sleep(Duration::from_millis(100));
        }
        sub.stop.store(true, Ordering::Release);
    }
}

/// Sigue la ventana: su posición (cada ~16 ms), si se minimiza, si cambia de monitor o si se
/// cierra y vuelve a abrirse.
fn track_window(title: &str, process: &str, fps: u32, feed: &Arc<Feed>, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        let Some(w) = crate::sources::find_window(title, process) else {
            feed.set_error(format!("Ventana \"{title}\" no encontrada: ábrela (se reintenta sola)"));
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        let hwnd = HWND(w.as_raw_hwnd());
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if dxgi_broken(hmon) {
            crate::wgccap::run_window(hwnd, fps, feed, stop, false);
            continue;
        }
        let sub = Arc::new(Sub { feed: feed.clone(), crop: parking_lot::Mutex::new(Crop::Hidden), stop: AtomicBool::new(false), good: parking_lot::Mutex::new(Instant::now()) });
        subscribe(hmon, sub.clone(), fps);
        while !stop.load(Ordering::Acquire) {
            unsafe {
                if !IsWindow(Some(hwnd)).as_bool() || MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) != hmon || dxgi_broken(hmon) {
                    break; // se cerró o se movió a otro monitor: volver a empezar
                }
                // ~2,5 s de negro con la ventana visible Y mostrándose en el lienzo: probar la
                // captura de Windows (WGC). Si la fuente no se muestra (otra escena activa) no le
                // llegan frames: eso no es «negro» y no debe cambiar de captura.
                if IsIconic(hwnd).as_bool() || !feed.wanted() {
                    *sub.good.lock() = Instant::now();
                } else if is_fullscreen(hwnd) && sub.good.lock().elapsed() > Duration::from_millis(2500) {
                    WGC_FALLBACKS.fetch_add(1, Ordering::Relaxed);
                    sub.stop.store(true, Ordering::Release);
                    crate::output::log_to_file(&format!("[CAPTURA] \"{title}\" sin imagen con DXGI (¿pantalla completa?): uso la captura de Windows"));
                    crate::wgccap::run_window(hwnd, fps, feed, stop, true);
                    break;
                }
                *sub.crop.lock() = if IsIconic(hwnd).as_bool() { Crop::Hidden } else { client_rect(hwnd).map(Crop::Rect).unwrap_or(Crop::Hidden) };
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        sub.stop.store(true, Ordering::Release);
    }
}

fn open(key: isize) -> Result<(DxgiDuplicationApi, RECT), String> {
    if std::env::var("MCS_SIN_DXGI").is_ok() {
        return Err("DXGI desactivado (MCS_SIN_DXGI)".into());
    }
    let mon = Monitor::from_raw_hmonitor(key as *mut std::ffi::c_void);
    let api = DxgiDuplicationApi::new_options(mon, &[DxgiDuplicationFormat::Bgra8, DxgiDuplicationFormat::Rgba8]).map_err(|e| format!("No se pudo capturar la pantalla: {e}"))?;
    let desc = unsafe { api.output().GetDesc() }.map_err(|e| e.message())?;
    Ok((api, desc.DesktopCoordinates))
}

/// Área de cliente de la ventana en coordenadas de pantalla (sin barra de título ni bordes).
pub(crate) fn client_rect(hwnd: HWND) -> Option<RECT> {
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

/// Quita las fuentes paradas; si no queda ninguna, el hub se cierra (devuelve false).
fn prune(key: isize, hub: &Hub) -> bool {
    let mut hubs = HUBS.lock();
    let mut subs = hub.subs.lock();
    subs.retain(|s| !s.stop.load(Ordering::Acquire));
    if subs.is_empty() {
        hubs.remove(&key);
        return false;
    }
    true
}

fn hub_run(key: isize, hub: &Hub, fps: u32) {
    let mut cursors: HashMap<isize, Option<CursorImg>> = HashMap::new();
    let mut scratch = Vec::new();
    let mut fails = 0;
    'reopen: while prune(key, hub) {
        let (mut api, origin) = match open(key) {
            Ok(v) => {
                fails = 0;
                v
            }
            Err(e) => {
                fails += 1;
                // 3 intentos seguidos: esta pantalla no se puede duplicar en este equipo
                // (portátil con dos GPU, controlador sin soporte, escritorio remoto…): WGC
                if fails == 3 {
                    crate::output::log_to_file(&format!("[CAPTURA] DXGI no funciona en esta pantalla ({e}): uso la captura de Windows"));
                    DXGI_BROKEN.lock().insert(key);
                } else if fails < 3 {
                    for s in hub.subs.lock().iter() {
                        s.feed.set_error(e.clone());
                    }
                }
                std::thread::sleep(Duration::from_millis(if fails >= 3 { 200 } else { 1000 }));
                continue;
            }
        };
        let is_bgra = api.format() == DxgiDuplicationFormat::Bgra8;
        let mut last = Instant::now() - Duration::from_secs(1);
        while prune(key, hub) {
            // limitar a los FPS del lienzo: DXGI acumula los cambios hasta el siguiente frame
            let wait = crate::sources::capture_interval(fps).saturating_sub(last.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            let t_acq = crate::diag::now();
            match api.acquire_next_frame(100) {
                Ok(mut frame) => {
                    crate::diag::since(crate::diag::Stage::CapEspera, t_acq);
                    last = Instant::now();
                    let subs: Vec<Arc<Sub>> = hub.subs.lock().iter().filter(|s| s.feed.wanted()).cloned().collect();
                    if subs.is_empty() {
                        continue;
                    }
                    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
                    let cursor = unsafe { GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() };
                    let (mw, mh) = ((origin.right - origin.left) as u32, (origin.bottom - origin.top) as u32);
                    for sub in subs {
                        // recorte en coordenadas del monitor
                        let (x0, y0, x1, y1) = match *sub.crop.lock() {
                            Crop::Hidden => continue,
                            Crop::Full => (0, 0, mw, mh),
                            Crop::Rect(r) => (
                                (r.left.max(origin.left) - origin.left) as u32,
                                (r.top.max(origin.top) - origin.top) as u32,
                                (r.right.min(origin.right) - origin.left).max(0) as u32,
                                (r.bottom.min(origin.bottom) - origin.top).max(0) as u32,
                            ),
                        };
                        if x1 <= x0 + 1 || y1 <= y0 + 1 {
                            continue; // ventana fuera de la pantalla
                        }
                        let t_copy = crate::diag::now();
                        let full = (x0, y0, x1, y1) == (0, 0, mw, mh);
                        let buf = if full { frame.buffer() } else { frame.buffer_crop(x0, y0, x1, y1) };
                        let Ok(buf) = buf else { continue };
                        let (w, h) = (buf.width(), buf.height());
                        let data = buf.as_nopadding_buffer(&mut scratch);
                        if data.len() != (w * h * 4) as usize {
                            continue;
                        }
                        if !is_black(data) {
                            *sub.good.lock() = Instant::now();
                        }
                        let mut px = crate::sources::take_buf(data.len());
                        px.extend_from_slice(data);
                        crate::diag::since_bytes(crate::diag::Stage::CapCopia, t_copy, px.len());
                        let _cur = crate::diag::scope(crate::diag::Stage::CapCursor);
                        if cursor {
                            let img = cursors.entry(ci.hCursor.0 as isize).or_insert_with(|| render_cursor(ci.hCursor));
                            if let Some(c) = img {
                                let x = ci.ptScreenPos.x - origin.left - x0 as i32 - c.hot.0;
                                let y = ci.ptScreenPos.y - origin.top - y0 as i32 - c.hot.1;
                                blend_cursor(&mut px, w, h, is_bgra, c, x, y);
                            }
                        }
                        drop(_cur);
                        sub.feed.publish(FrameData { width: w, height: h, rgba: px, fmt: if is_bgra { 1 } else { 0 } });
                    }
                }
                Err(DupError::Timeout) => {}
                Err(_) => {
                    // cambio de resolución, pantalla de UAC, etc.: volver a abrir
                    std::thread::sleep(Duration::from_millis(200));
                    continue 'reopen;
                }
            }
        }
        return;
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
        // como en una escena real: la pantalla entera Y la ventana a la vez (mismo monitor)
        let screen = Arc::new(Feed::default());
        let feed = Arc::new(Feed::default());
        let hmon = crate::sources::find_window("Bloc de notas", "notepad.exe").map(|w| unsafe { MonitorFromWindow(HWND(w.as_raw_hwnd()), MONITOR_DEFAULTTONEAREST) }).expect("ventana");
        let idx = Monitor::enumerate().unwrap().iter().position(|m| m.as_raw_hmonitor() == hmon.0).expect("monitor") + 1;
        let stop_s = start(Target::Monitor(idx), 30, screen.clone());
        let stop = start(Target::Window { title: "Bloc de notas".into(), process: "notepad.exe".into() }, 30, feed.clone());
        let (mut got, mut got_s) = (None, None);
        for _ in 0..40 {
            feed.touch();
            screen.touch();
            std::thread::sleep(Duration::from_millis(50));
            if let Some((_, f)) = feed.take_if_newer(0) {
                got = Some(f);
            }
            if let Some((_, f)) = screen.take_if_newer(0) {
                got_s = Some(f);
            }
        }
        stop.store(true, Ordering::Release);
        stop_s.store(true, Ordering::Release);
        let s = got_s.expect("sin frames de la pantalla");
        println!("pantalla {}x{} · error {:?}", s.width, s.height, screen.error.lock().clone());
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

    /// Reproduce el fallo del directo: juego a pantalla completa, se cambia a otra escena (la
    /// fuente deja de mostrarse) y se vuelve. Antes eso pasaba a la captura de Windows y podía
    /// quedarse congelada. Necesita MCS_JUEGO_PS1 (ventana de prueba a pantalla completa).
    #[test]
    #[ignore]
    fn game_scene_switch_keeps_capturing() {
        let ps1 = std::env::var("MCS_JUEGO_PS1").expect("MCS_JUEGO_PS1");
        let mut g = std::process::Command::new("powershell").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &ps1, "-Secs", "40"]).spawn().expect("ventana");
        std::thread::sleep(Duration::from_millis(2500));
        let feed = Arc::new(Feed::default());
        let stop = start(Target::Window { title: "MCS-PRUEBA-JUEGO".into(), process: String::new() }, 30, feed.clone());
        let fb0 = WGC_FALLBACKS.load(Ordering::Relaxed);
        let count = |secs: u64, show: bool| {
            let t = Instant::now();
            let mut last = 0;
            let mut n = 0;
            while t.elapsed() < Duration::from_secs(secs) {
                if show {
                    feed.touch();
                }
                if let Some((s, _)) = feed.take_if_newer(last) {
                    last = s;
                    n += 1;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            n
        };
        let a = count(3, true);
        let b = count(6, false); // otra escena activa: la fuente no se dibuja
        let c = count(3, true);
        let fb = WGC_FALLBACKS.load(Ordering::Relaxed) - fb0;
        println!("frames: juego {a} · otra escena {b} · vuelta {c} · cambios a WGC {fb} · error {:?}", feed.error.lock().clone());
        // captura de Windows directa sobre la misma ventana: minimizar y restaurar
        let hwnd = crate::sources::find_window("MCS-PRUEBA-JUEGO", "").map(|w| HWND(w.as_raw_hwnd())).expect("ventana");
        stop.store(true, Ordering::Release);
        let wfeed = Arc::new(Feed::default());
        let wstop = Arc::new(AtomicBool::new(false));
        let (wf, ws) = (wfeed.clone(), wstop.clone());
        let hraw = hwnd.0 as isize;
        let th = std::thread::spawn(move || crate::wgccap::run_window(HWND(hraw as *mut _), 30, &wf, &ws, true));
        let wcount = |secs: u64| {
            let t = Instant::now();
            let (mut last, mut n) = (0, 0);
            while t.elapsed() < Duration::from_secs(secs) {
                wfeed.touch();
                if let Some((s, _)) = wfeed.take_if_newer(last) {
                    last = s;
                    n += 1;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            n
        };
        let w1 = wcount(3);
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        let w2 = wcount(3);
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        let w3 = wcount(4);
        let alive = !th.is_finished();
        wstop.store(true, Ordering::Release);
        let _ = th.join();
        let _ = g.kill();
        println!("WGC: antes {w1} · minimizada {w2} · restaurada {w3} · sigue activa {alive}");
        assert!(a > 30, "sin imagen del juego");
        assert_eq!(fb, 0, "cambió a la captura de Windows al ocultar la escena");
        assert!(c > 30, "no volvió la imagen al volver a la escena");
        assert!(w1 > 30 && w3 > 30, "la captura de Windows no se recuperó tras minimizar");
    }

    /// Sin DXGI (como en portátiles con dos GPU): la pantalla y una ventana se capturan con WGC.
    #[test]
    #[ignore]
    fn no_dxgi_falls_back_to_wgc() {
        // SAFETY: prueba única, antes de crear hilos de captura
        unsafe { std::env::set_var("MCS_SIN_DXGI", "1") };
        let mut np = std::process::Command::new("notepad.exe").spawn().expect("notepad");
        std::thread::sleep(Duration::from_millis(1500));
        let screen = Arc::new(Feed::default());
        let win = Arc::new(Feed::default());
        let s1 = start(Target::Monitor(1), 30, screen.clone());
        let s2 = start(Target::Window { title: "Bloc de notas".into(), process: "notepad.exe".into() }, 30, win.clone());
        let t = Instant::now();
        let (mut a, mut b, mut la, mut lb) = (0, 0, 0, 0);
        let mut size = (0, 0);
        while t.elapsed() < Duration::from_secs(10) {
            screen.touch();
            win.touch();
            if let Some((s, f)) = screen.take_if_newer(la) {
                la = s;
                a += 1;
                size = (f.width, f.height);
            }
            if let Some((s, _)) = win.take_if_newer(lb) {
                lb = s;
                b += 1;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        s1.store(true, Ordering::Release);
        s2.store(true, Ordering::Release);
        let _ = np.kill();
        println!("sin DXGI: pantalla {a} frames {size:?} · ventana {b} frames · errores {:?} / {:?}", screen.error.lock().clone(), win.error.lock().clone());
        assert!(a > 0, "la pantalla no se capturó sin DXGI");
        assert!(b > 0, "la ventana no se capturó sin DXGI");
    }
}

/// ¿Frame (casi) negro? Muestra ~256 píxeles repartidos.
fn is_black(data: &[u8]) -> bool {
    let n = data.len() / 4;
    if n == 0 {
        return true;
    }
    let step = (n / 256).max(1);
    (0..n).step_by(step).all(|i| {
        let o = i * 4;
        data[o] < 10 && data[o + 1] < 10 && data[o + 2] < 10
    })
}

/// ¿La ventana ocupa su monitor entero? (solo ahí se cambia de captura: una ventana normal
/// quieta tampoco entrega frames nuevos y no debe cambiar)
pub(crate) fn is_fullscreen(hwnd: HWND) -> bool {
    unsafe {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        let mr = mi.rcMonitor;
        r.left <= mr.left && r.top <= mr.top && r.right >= mr.right && r.bottom >= mr.bottom
    }
}
