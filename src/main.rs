//! MultiCast Studio — estudio de streaming nativo en Rust con multistream y Casterlabs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod browser;
mod chat;
mod compositor;
mod config;
mod diag;
mod docks;
mod dxgicap;
mod emotes;
mod gpu;
mod hangdump;
mod chatauth;
mod tiktok;
mod wgccap;
mod hotkeys;
mod obsimport;
mod avdec;
mod libav;
mod output;
mod procaudio;
mod access;
mod report;
mod rtmp;
mod selftest;
mod sources;
mod state;
mod stinger;
mod update;

use eframe::egui;

/// Icono de la ventana y la barra de tareas (el del .exe va en el recurso, ver build.rs).
fn app_icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/icon.png")).map(|i| i.into_rgba8());
    match img {
        Ok(i) => egui::IconData { width: i.width(), height: i.height(), rgba: i.into_raw() },
        Err(_) => egui::IconData::default(),
    }
}

/// Si la app se cae en pleno directo (p. ej. la GPU se reinicia), se vuelve a abrir sola y
/// retoma la emisión y la grabación: el corte dura unos segundos en vez de terminar el directo.
pub fn restart_if_live() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::AcqRel) {
        return;
    }
    let (s, r) = (output::LIVE_STREAM.load(Ordering::Acquire), output::LIVE_RECORD.load(Ordering::Acquire));
    let n: u32 = std::env::var("MCS_RESTARTS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if !(s || r) {
        return;
    }
    if n >= 5 {
        output::log_to_file("[REINICIO] demasiados fallos seguidos: no se reinicia más");
        return;
    }
    let what = [(s, "stream"), (r, "record")].iter().filter(|x| x.0).map(|x| x.1).collect::<Vec<_>>().join(",");
    output::log_to_file(&format!("[REINICIO] la app se reinicia sola y retoma: {what}"));
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).env("MCS_RESUME", &what).env("MCS_RESTARTS", (n + 1).to_string()).spawn();
    }
    std::process::exit(3);
}

/// Tras perder la GPU, la app se reabre sola (retomando el directo si lo había) en vez de
/// quedarse cerrada.
pub fn relaunch_after_gpu_loss() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::AcqRel) {
        return;
    }
    let n: u32 = std::env::var("MCS_RESTARTS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if n >= 5 {
        output::log_to_file("[REINICIO] demasiados fallos seguidos: no se reinicia más");
        return;
    }
    let (s, r) = (output::LIVE_STREAM.load(Ordering::Acquire), output::LIVE_RECORD.load(Ordering::Acquire));
    let what = [(s, "stream"), (r, "record")].iter().filter(|x| x.0).map(|x| x.1).collect::<Vec<_>>().join(",");
    output::log_to_file(&format!("[REINICIO] la GPU se reinició: la app se vuelve a abrir sola{}", if what.is_empty() { String::new() } else { format!(" y retoma: {what}") }));
    if let Ok(exe) = std::env::current_exe() {
        let mut c = std::process::Command::new(exe);
        c.env("MCS_RESTARTS", (n + 1).to_string()).env("MCS_TRAS_GPU", "1");
        if !what.is_empty() {
            c.env("MCS_RESUME", &what);
        }
        let _ = c.spawn();
    }
    std::process::exit(3);
}

fn main() -> eframe::Result {
    // la prueba automática nunca toca el perfil real: sin MCS_CONFIG_DIR usa uno dentro de su carpeta
    if let Ok(dir) = std::env::var("MCS_SELFTEST_DIR")
        && std::env::var_os("MCS_CONFIG_DIR").is_none()
    {
        // SAFETY: al principio de main, antes de crear ningún hilo
        unsafe { std::env::set_var("MCS_CONFIG_DIR", std::path::Path::new(&dir).join("perfil")) };
    }
    // si la app se cae, el motivo queda en el registro (logs\)
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = std::thread::current().name().unwrap_or("?").to_string();
        output::log_to_file(&format!("[ERROR GRAVE] la app se cerró por un fallo interno (hilo {at}): {info}"));
        default_hook(info);
        restart_if_live();
    }));
    output::log_to_file(&format!("===== MultiCast Studio {} iniciado =====", env!("CARGO_PKG_VERSION")));
    // el instalador espera a que no exista este mutex para no reemplazar el ejecutable en uso
    let _app_mutex = unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!("MultiCastStudioApp")) };
    diag::name_thread("interfaz");
    hangdump::MAIN_TID.store(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() } as isize, std::sync::atomic::Ordering::Relaxed);
    hangdump::start();
    if diag::legacy() {
        output::log_to_file("[DIAGNÓSTICO] MCS_PERF_LEGACY=1: optimizaciones de rendimiento desactivadas (comparación A/B)");
    }
    if std::env::var("MCS_DIAG").is_ok_and(|v| v == "1")
        && let Err(e) = diag::start()
    {
        output::log_to_file(&format!("[DIAGNÓSTICO] {e}"));
    }
    // marcas de tiempo de la GPU (solo para el diagnóstico de rendimiento) si el adaptador las tiene;
    // el resto de la configuración es la de eframe por defecto
    let mut wgpu_options = eframe::NativeOptions::default().wgpu_options;
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(c) = &mut wgpu_options.wgpu_setup {
        // motor gráfico con respaldo automático (ver gpu.rs)
        let (prefer, backends) = gpu::pick();
        c.instance_descriptor.backends = backends;
        c.native_adapter_selector = Some(std::sync::Arc::new(move |adapters, surface| {
            let ok = |a: &&eframe::wgpu::Adapter| surface.is_none_or(|s| a.is_surface_supported(s)) && gpu::score(&a.get_info(), prefer) >= 0;
            adapters.iter().filter(ok).max_by_key(|a| gpu::score(&a.get_info(), prefer)).cloned().ok_or_else(|| "no hay GPU compatible".to_string())
        }));
        let base = c.device_descriptor.clone();
        c.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut d = base(adapter);
            d.required_features |= adapter.features() & eframe::wgpu::Features::TIMESTAMP_QUERY;
            d
        });
    }
    let options = eframe::NativeOptions {
        wgpu_options,
        viewport: egui::ViewportBuilder::default()
            .with_title("MultiCast Studio")
            .with_inner_size([1600.0, 960.0])
            .with_min_inner_size([760.0, 480.0])
            .with_maximized(std::env::var("MCS_SELFTEST_DIR").is_err())
            .with_icon(app_icon()),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native("MultiCast Studio", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
