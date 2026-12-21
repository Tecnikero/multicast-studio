//! Fuente de navegador: una página web (widgets, alertas, overlays HTML) renderizada fuera de
//! pantalla con WebView2 y fondo transparente.
//!
//! WebView2 se aloja en modo composición: dibuja en un visual de Windows.UI.Composition que no
//! está en ninguna ventana visible. Ese visual se captura con Windows Graphics Capture
//! (`GraphicsCaptureItem::CreateFromVisual`), que entrega texturas BGRA con alfa premultiplicado.
//! Cada fuente tiene su hilo STA con su propio bucle de mensajes (lo exige WebView2).

use crate::sources::{FrameData, Feed};
use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Foundation::TypedEventHandler;
use windows_numerics::Vector2;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::{Compositor, ContainerVisual};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, w};

/// CSS que se aplica por defecto (el mismo que usan los overlays de streaming habituales).
pub const DEFAULT_CSS: &str = "body { background-color: rgba(0, 0, 0, 0); margin: 0px auto; overflow: hidden; }";

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserSpec {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub css: String,
    pub fps: u32,
    pub muted: bool,
}

enum Cmd {
    Reload,
    Quit,
}

/// Fuente de navegador en marcha. Al soltarla se cierra su WebView.
pub struct BrowserSource {
    tx: Sender<Cmd>,
    thread_id: Arc<AtomicU32>,
    /// PID del proceso navegador de WebView2 (para capturar su audio), 0 hasta que arranca.
    pub browser_pid: Arc<AtomicU32>,
}

impl BrowserSource {
    pub fn start(spec: BrowserSpec, feed: Arc<Feed>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let thread_id = Arc::new(AtomicU32::new(0));
        let browser_pid = Arc::new(AtomicU32::new(0));
        let (tid, pid) = (thread_id.clone(), browser_pid.clone());
        std::thread::Builder::new()
            .name("navegador".into())
            .spawn(move || {
                tid.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
                if let Err(e) = run(&spec, &feed, &rx, &pid) {
                    feed.set_error(format!("Navegador: {e}"));
                }
            })
            .expect("hilo de navegador");
        Self { tx, thread_id, browser_pid }
    }

    fn kick(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_APP, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn reload(&self) {
        let _ = self.tx.send(Cmd::Reload);
        self.kick();
    }
}

impl Drop for BrowserSource {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        self.kick();
    }
}

/// Carpeta de datos de WebView2 para las fuentes (cookies, caché). Separada de la de los docks
/// para que el audio de las fuentes salga de su propio árbol de procesos.
fn data_dir() -> PathBuf {
    crate::config::Config::path().parent().map(|p| p.join("webview-fuentes")).unwrap_or_else(|| PathBuf::from("webview-fuentes"))
}

/// Convierte una ruta local o URL en una URL navegable.
pub fn to_url(s: &str) -> String {
    let t = s.trim();
    if t.contains("://") || t.starts_with("about:") || t.starts_with("data:") {
        return t.to_string();
    }
    let p = t.replace('\\', "/");
    let enc: String = p
        .chars()
        .map(|c| match c {
            ' ' => "%20".to_string(),
            '#' => "%23".to_string(),
            '%' => "%25".to_string(),
            _ => c.to_string(),
        })
        .collect();
    if enc.starts_with('/') { format!("file://{enc}") } else { format!("file:///{enc}") }
}

/// Script que se inyecta en cada documento: CSS personalizado y la API `window.obsstudio` mínima
/// que muchos widgets esperan encontrar.
fn init_script(spec: &BrowserSpec) -> String {
    let css = serde_json::to_string(&spec.css).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function(){{
  var css = {css};
  function add(){{ if(!css) return; var s=document.createElement('style'); s.setAttribute('data-mcs',''); s.textContent=css; (document.head||document.documentElement).appendChild(s); }}
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', add); else add();
  var noop=function(){{}};
  window.obsstudio = window.obsstudio || {{
    pluginVersion: '2.24.0',
    getControlLevel: function(cb){{ cb(1); }},
    getStatus: function(cb){{ cb({{recording:false, streaming:false, recordingPaused:false, replaybuffer:false, virtualcam:false}}); }},
    getCurrentScene: function(cb){{ cb({{name:'', width:{w}, height:{h}}}); }},
    getScenes: function(cb){{ cb([]); }},
    getCurrentTransition: function(cb){{ cb(''); }},
    getTransitions: function(cb){{ cb([]); }},
    setCurrentScene: noop, setCurrentTransition: noop, startStreaming: noop, stopStreaming: noop,
    startRecording: noop, stopRecording: noop, pauseRecording: noop, unpauseRecording: noop,
    startReplayBuffer: noop, stopReplayBuffer: noop, saveReplayBuffer: noop, startVirtualcam: noop, stopVirtualcam: noop
  }};
  window.addEventListener('load', function(){{ try {{ window.dispatchEvent(new CustomEvent('obsSourceVisibleChanged', {{detail:{{visible:true}}}})); window.dispatchEvent(new CustomEvent('obsSourceActiveChanged', {{detail:{{active:true}}}})); }} catch(e){{}} }});
}})();"#,
        w = spec.width,
        h = spec.height
    )
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn host_window() -> windows::core::Result<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let class = w!("MultiCastBrowserHost");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc); // si ya existe, falla sin consecuencias
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("MultiCast navegador"),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            Some(inst.into()),
            None,
        )
    }
}

/// Un solo dispositivo Direct3D para todas las fuentes web (cada dispositivo cuesta memoria).
struct SharedDevice(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice);
// SAFETY: el dispositivo D3D11 es seguro entre hilos y el contexto inmediato queda protegido
// con ID3D11Multithread::SetMultithreadProtected.
unsafe impl Send for SharedDevice {}
unsafe impl Sync for SharedDevice {}
static DEVICE: parking_lot::Mutex<Option<SharedDevice>> = parking_lot::Mutex::new(None);

fn d3d_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    let mut g = DEVICE.lock();
    if let Some(d) = g.as_ref() {
        return Ok((d.0.clone(), d.1.clone(), d.2.clone()));
    }
    let d = new_d3d_device()?;
    *g = Some(SharedDevice(d.0.clone(), d.1.clone(), d.2.clone()));
    Ok(d)
}

fn new_d3d_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    unsafe {
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let dev: ID3D11Device = dev.ok_or_else(|| windows::core::Error::from(E_POINTER))?;
        let ctx: ID3D11DeviceContext = ctx.ok_or_else(|| windows::core::Error::from(E_POINTER))?;
        if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let dxgi: IDXGIDevice = dev.cast()?;
        let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        Ok((dev, ctx, winrt))
    }
}

/// Guarda el último frame en la GPU y lo lee a RGBA (alfa normal) solo cuando la fuente se
/// está mostrando: las páginas que no están en pantalla no gastan CPU.
struct Reader {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    /// (copia legible por CPU, ancho, alto)
    tex: Option<(ID3D11Texture2D, u32, u32)>,
    feed: Arc<Feed>,
    interval: Duration,
    last: Option<Instant>,
    /// El último fotograma publicado era totalmente transparente.
    empty: bool,
}

impl Reader {
    /// Solo se copia el frame cuando toca publicarlo (según los FPS de la fuente, o 1 por segundo
    /// si no está en pantalla); los demás se sueltan sin tocarlos: la página dibuja a 60 y copiar
    /// cada frame de cada página gastaba CPU y driver para nada.
    fn on_frame(&mut self, pool: &Direct3D11CaptureFramePool) -> windows::core::Result<()> {
        let Ok(frame) = pool.TryGetNextFrame() else { return Ok(()) };
        self.feed.arrived.fetch_add(1, Ordering::Relaxed);
        let interval = if self.feed.wanted() { self.interval.max(crate::sources::capture_interval(60).saturating_sub(Duration::from_millis(2))) } else { Duration::from_secs(1) };
        let now = Instant::now();
        if self.last.map(|t| now - t < interval).unwrap_or(false) {
            return Ok(());
        }
        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let src: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut desc) };
        let (w, h) = (desc.Width, desc.Height);
        if self.tex.as_ref().map(|t| (t.1, t.2) != (w, h)).unwrap_or(true) {
            let d = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st = None;
            unsafe { self.dev.CreateTexture2D(&d, None, Some(&mut st))? };
            self.tex = st.map(|s| (s, w, h));
        }
        let Some((st, _, _)) = &self.tex else { return Ok(()) };
        self.last = Some(now);
        unsafe {
            self.ctx.CopyResource(st, &src);
            drop(frame);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let pitch = map.RowPitch as usize;
            let data = std::slice::from_raw_parts(map.pData as *const u8, pitch * h as usize);
            let row = (w * 4) as usize;
            // las alertas pasan casi todo el tiempo vacías: si ya se publicó un fotograma
            // transparente, otro igual no se copia ni se sube a la GPU
            let empty = data.chunks_exact(pitch).all(|r| is_zero(&r[..row]));
            if empty && self.empty {
                self.ctx.Unmap(st, 0);
                return Ok(());
            }
            self.empty = empty;
            let mut out = crate::sources::take_buf(row * h as usize);
            if pitch == row {
                out.extend_from_slice(data);
            } else {
                for y in 0..h as usize {
                    out.extend_from_slice(&data[y * pitch..y * pitch + row]);
                }
            }
            self.ctx.Unmap(st, 0);
            self.feed.publish(FrameData { width: w, height: h, rgba: out, fmt: 2 });
        }
        Ok(())
    }
}

/// ¿Todo a cero? (de 16 en 16 bytes; sale en cuanto encuentra algo)
fn is_zero(b: &[u8]) -> bool {
    let (chunks, rest) = b.as_chunks::<16>();
    chunks.iter().all(|c| u128::from_ne_bytes(*c) == 0) && rest.iter().all(|x| *x == 0)
}

fn run(spec: &BrowserSpec, feed: &Arc<Feed>, rx: &Receiver<Cmd>, pid_out: &AtomicU32) -> std::result::Result<(), String> {
    let e = |what: &str| {
        let what = what.to_string();
        move |err: windows::core::Error| format!("{what}: {}", err.message())
    };
    let ew = |what: &str| {
        let what = what.to_string();
        move |err: webview2_com::Error| format!("{what}: {err:?}")
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let (w, h) = (spec.width.clamp(16, 3840) as i32, spec.height.clamp(16, 2160) as i32);
    let _dq: DispatcherQueueController = unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })
    }
    .map_err(e("DispatcherQueue"))?;
    let compositor = Compositor::new().map_err(e("Compositor"))?;
    let root: ContainerVisual = compositor.CreateContainerVisual().map_err(e("Visual"))?;
    root.SetSize(Vector2 { X: w as f32, Y: h as f32 }).map_err(e("Visual"))?;
    let hwnd = host_window().map_err(e("Ventana"))?;

    // entorno WebView2
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_additional_browser_arguments(
            "--autoplay-policy=no-user-gesture-required --disable-features=CalculateNativeWinOcclusion,msWebOOUI,msPdfOOUI,msSmartScreenProtection \
             --disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows \
             --process-per-site --renderer-process-limit=4 --disable-background-networking --disable-component-update --no-pings --disable-breakpad"
                .to_string(),
        );
    }
    let data = HSTRING::from(data_dir().as_os_str());
    let (tx, erx) = std::sync::mpsc::channel();
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &data,
            &ICoreWebView2EnvironmentOptions::from(options),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, env| {
                let _ = tx.send(code.and_then(|_| env.ok_or_else(|| windows::core::Error::from(E_POINTER))));
                Ok(())
            })),
        )
    }
    .map_err(e("WebView2 no disponible (instala el runtime de Microsoft Edge WebView2)"))?;
    let env = webview2_com::wait_with_pump(erx).map_err(ew("WebView2"))?.map_err(e("WebView2"))?;
    let env3: ICoreWebView2Environment3 = env.cast().map_err(e("WebView2 demasiado antiguo"))?;

    let (tx, crx) = std::sync::mpsc::channel();
    unsafe {
        env3.CreateCoreWebView2CompositionController(
            hwnd,
            &CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(move |code, c| {
                let _ = tx.send(code.and_then(|_| c.ok_or_else(|| windows::core::Error::from(E_POINTER))));
                Ok(())
            })),
        )
    }
    .map_err(e("Controlador"))?;
    let comp = webview2_com::wait_with_pump(crx).map_err(ew("Controlador"))?.map_err(e("Controlador"))?;
    let controller: ICoreWebView2Controller = comp.cast().map_err(e("Controlador"))?;
    let webview = unsafe {
        let root_unk: windows::core::IUnknown = root.cast().map_err(e("Visual"))?;
        comp.SetRootVisualTarget(&root_unk).map_err(e("Visual"))?;
        if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
            let _ = c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { R: 0, G: 0, B: 0, A: 0 });
        }
        controller.SetBounds(RECT { left: 0, top: 0, right: w, bottom: h }).map_err(e("Tamaño"))?;
        controller.SetIsVisible(true).map_err(e("Visibilidad"))?;
        let wv = controller.CoreWebView2().map_err(e("WebView"))?;
        if let Ok(s) = wv.Settings() {
            let _ = s.SetAreDefaultContextMenusEnabled(false);
            let _ = s.SetIsStatusBarEnabled(false);
            let _ = s.SetAreDevToolsEnabled(false);
        }
        if spec.muted {
            if let Ok(w8) = wv.cast::<ICoreWebView2_8>() {
                let _ = w8.SetIsMuted(true);
            }
        }
        let mut pid = 0u32;
        if wv.BrowserProcessId(&mut pid).is_ok() {
            pid_out.store(pid, Ordering::Release);
        }
        let script = HSTRING::from(init_script(spec));
        let _ = wv.AddScriptToExecuteOnDocumentCreated(&script, None);
        wv.Navigate(&HSTRING::from(to_url(&spec.url))).map_err(e("Navegar"))?;
        wv
    };

    // captura del visual
    let item = GraphicsCaptureItem::CreateFromVisual(&root).map_err(e("Captura"))?;
    let (dev, ctx, winrt_dev) = d3d_device().map_err(e("Direct3D"))?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_dev,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        SizeInt32 { Width: w, Height: h },
    )
    .map_err(e("Captura"))?;
    let reader = Arc::new(parking_lot::Mutex::new(Reader {
        dev,
        ctx,
        tex: None,
        feed: feed.clone(),
        interval: Duration::from_micros(1_000_000 / spec.fps.clamp(1, 60) as u64 - 2000),
        last: None,
        empty: false,
    }));
    let r2 = reader.clone();
    pool.FrameArrived(&TypedEventHandler::new(move |p: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
        if let Some(p) = p.as_ref() {
            let _ = r2.lock().on_frame(p);
        }
        Ok(())
    }))
    .map_err(e("Captura"))?;
    let session: GraphicsCaptureSession = pool.CreateCaptureSession(&item).map_err(e("Captura"))?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(false);
    session.StartCapture().map_err(e("Captura"))?;

    // bucle de mensajes; cada 30 ms publica el frame pendiente si la fuente vuelve a mostrarse
    let mut msg = MSG::default();
    let mut visible = true;
    let mut hidden_since: Option<Instant> = None;
    'outer: loop {
        unsafe {
            MsgWaitForMultipleObjects(None, false, 30, QS_ALLINPUT);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // como OBS con «apagar si no se ve»: la página sigue viva (recibe eventos) pero no se
        // dibuja mientras no está en pantalla
        let wanted = feed.wanted();
        if wanted {
            hidden_since = None;
            if !visible {
                unsafe {
                    let _ = controller.SetIsVisible(true);
                }
                visible = true;
            }
        } else if visible && hidden_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(3) {
            unsafe {
                let _ = controller.SetIsVisible(false);
            }
            visible = false;
        }
        while let Ok(c) = rx.try_recv() {
            match c {
                Cmd::Reload => unsafe {
                    let _ = webview.Reload();
                },
                Cmd::Quit => break 'outer,
            }
        }
    }
    let _ = session.Close();
    let _ = pool.Close();
    unsafe {
        let _ = controller.Close();
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_check() {
        let mut v = vec![0u8; 100];
        assert!(is_zero(&v));
        v[99] = 1;
        assert!(!is_zero(&v));
        v[99] = 0;
        v[20] = 1;
        assert!(!is_zero(&v));
    }

    #[test]
    fn file_paths_become_urls() {
        assert_eq!(to_url("Z:/Directo/logo animado.html"), "file:///Z:/Directo/logo%20animado.html");
        assert_eq!(to_url("C:\\a\\b.html"), "file:///C:/a/b.html");
        assert_eq!(to_url("https://x.y/?a=1"), "https://x.y/?a=1");
    }

    /// Una página animada debe seguir entregando frames (al menos 15 por segundo).
    #[test]
    #[ignore]
    fn browser_keeps_flowing() {
        let html = std::env::temp_dir().join("mcs_anim.html");
        std::fs::write(&html, "<html><body><div id=d style='width:50px;height:50px;background:red'></div><script>let i=0;setInterval(()=>{d.style.marginLeft=(i++%100)+'px'},16)</script></body></html>").unwrap();
        let n: usize = std::env::var("MCS_N").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let feeds: Vec<Arc<Feed>> = (0..n).map(|_| Arc::new(Feed::default())).collect();
        let _srcs: Vec<BrowserSource> = feeds
            .iter()
            .map(|f| BrowserSource::start(BrowserSpec { url: html.to_string_lossy().into_owned(), width: 320, height: 200, css: DEFAULT_CSS.into(), fps: 30, muted: true }, f.clone()))
            .collect();
        let feed = feeds[n - 1].clone();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            feeds.iter().for_each(|f| f.touch());
        }
        let a0 = feed.arrived.load(Ordering::Relaxed);
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            feeds.iter().for_each(|f| f.touch());
        }
        println!("por fuente: {:?}", feeds.iter().map(|f| f.arrived.load(Ordering::Relaxed)).collect::<Vec<_>>());
        // fuera de pantalla 5 s (se pausa) y de vuelta: tiene que volver a entregar frames
        std::thread::sleep(Duration::from_secs(5));
        let h0: Vec<u64> = feeds.iter().map(|f| f.arrived.load(Ordering::Relaxed)).collect();
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            feeds.iter().for_each(|f| f.touch());
        }
        let back: Vec<u64> = feeds.iter().zip(&h0).map(|(f, h)| f.arrived.load(Ordering::Relaxed) - h).collect();
        println!("tras volver a mostrarse (3 s): {back:?}");
        assert!(back.iter().all(|b| *b >= 45), "no volvió: {back:?}");
        let a1 = feed.arrived.load(Ordering::Relaxed);
        println!("llegados en 3 s: {}", a1 - a0);
        assert!(a1 - a0 >= 45, "la captura se detuvo: {} frames en 3 s", a1 - a0);
    }

    /// Renderiza una página con fondo transparente y comprueba el alfa capturado.
    #[test]
    #[ignore]
    fn browser_probe() {
        let html = std::env::temp_dir().join("mcs_probe.html");
        std::fs::write(
            &html,
            "<html><body><div style='position:absolute;left:0;top:0;width:100px;height:100px;background:rgba(255,0,0,0.5)'></div>\
             <div style='position:absolute;left:100px;top:0;width:100px;height:100px;background:#00ff00'></div></body></html>",
        )
        .unwrap();
        let feed = Arc::new(Feed::default());
        let spec = BrowserSpec { url: html.to_string_lossy().into_owned(), width: 320, height: 200, css: DEFAULT_CSS.into(), fps: 30, muted: true };
        let src = BrowserSource::start(spec, feed.clone());
        let t0 = Instant::now();
        let mut got = None;
        while t0.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(200));
            feed.touch(); // como si el compositor la mostrara
            if let Some(e) = feed.error.lock().clone() {
                panic!("{e}");
            }
            if let Some((_, f)) = feed.take_if_newer(0) {
                let px = |x: u32, y: u32| {
                    let i = ((y * f.width + x) * 4) as usize;
                    [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2], f.rgba[i + 3]]
                };
                if px(150, 50)[1] > 200 {
                    got = Some((px(50, 50), px(150, 50), px(250, 150), f.width, f.height));
                    break;
                }
            }
        }
        println!("pid {}", src.browser_pid.load(Ordering::Acquire));
        drop(src);
        let (red, green, empty, w, h) = got.expect("sin frames del navegador");
        println!("{w}x{h} rojo50%={red:?} verde={green:?} vacío={empty:?}");
        assert_eq!((w, h), (320, 200));
        // BGRA premultiplicado: rojo al 50 % = (0, 0, 128, 128)
        assert!(red[2] >= 115 && red[0] == 0 && (110..=145).contains(&red[3]), "{red:?}");
        assert_eq!(green, [0, 255, 0, 255]);
        assert_eq!(empty[3], 0);
    }
}
