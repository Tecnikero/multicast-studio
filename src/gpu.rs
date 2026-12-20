//! Elección del motor gráfico (DirectX 12, Vulkan u OpenGL) con respaldo automático.
//!
//! - El usuario puede fijar uno en Ajustes (archivo `gpu.txt`); por defecto «auto».
//! - Antes de abrir la ventana se deja `gpu-arranque.txt` con el motor que se prueba; cuando la
//!   app lleva unos segundos dibujando se borra y se apunta en `gpu-ok.txt`. Si al arrancar
//!   sigue ahí, el intento anterior se cayó: se prueba el siguiente motor.
//! - Si se pierde la GPU dos veces en 10 min con el mismo motor, la próxima vez se usa otro.

use eframe::wgpu::{Backend, Backends};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ORDER: [Backend; 3] = [Backend::Dx12, Backend::Vulkan, Backend::Gl];

fn dir() -> PathBuf {
    crate::access::data_dir()
}
fn read(name: &str) -> String {
    std::fs::read_to_string(dir().join(name)).unwrap_or_default().trim().to_string()
}
fn write(name: &str, v: &str) {
    let _ = std::fs::create_dir_all(dir());
    let _ = std::fs::write(dir().join(name), v);
}
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn name(b: Backend) -> &'static str {
    match b {
        Backend::Dx12 => "dx12",
        Backend::Vulkan => "vulkan",
        Backend::Gl => "gl",
        _ => "otro",
    }
}
pub fn label(b: Backend) -> &'static str {
    match b {
        Backend::Dx12 => "DirectX 12",
        Backend::Vulkan => "Vulkan",
        Backend::Gl => "OpenGL",
        _ => "otro",
    }
}
fn parse(s: &str) -> Option<Backend> {
    ORDER.into_iter().find(|b| s.eq_ignore_ascii_case(name(*b)))
}
fn next(b: Backend) -> Backend {
    let i = ORDER.iter().position(|x| *x == b).unwrap_or(0);
    ORDER[(i + 1) % ORDER.len()]
}

/// Elección del usuario: None = automático.
pub fn user_choice() -> Option<Backend> {
    std::env::var("MCS_GPU").ok().and_then(|v| parse(&v)).or_else(|| parse(&read("gpu.txt")))
}
/// Motor con el que está dibujando esta sesión.
pub static CURRENT: std::sync::Mutex<Option<Backend>> = std::sync::Mutex::new(None);
/// Elección guardada (caché para la interfaz).
pub static CHOICE: std::sync::Mutex<Option<Option<Backend>>> = std::sync::Mutex::new(None);

pub fn cached_choice() -> Option<Backend> {
    *CHOICE.lock().unwrap().get_or_insert_with(user_choice)
}

pub fn set_user_choice(b: Option<Backend>) {
    *CHOICE.lock().unwrap() = Some(b);
    write("gpu.txt", b.map(name).unwrap_or("auto"));
    // una elección nueva empieza limpia
    let _ = std::fs::remove_file(dir().join("gpu-arranque.txt"));
}

/// Motor que se va a usar ahora (y lo apunta como «arrancando»). Devuelve (preferido, todos los
/// permitidos: el preferido primero, el resto de respaldo si el preferido no tiene adaptador).
pub fn pick() -> (Backend, Backends) {
    let failed = parse(&read("gpu-arranque.txt"));
    let base = user_choice().or_else(|| parse(&read("gpu-ok.txt"))).unwrap_or(Backend::Dx12);
    let chosen = match failed {
        // el arranque anterior se cayó con este motor: probar el siguiente
        Some(f) => {
            let n = next(f);
            crate::output::log_to_file(&format!("[GPU] el arranque anterior falló con {}: pruebo {}", label(f), label(n)));
            n
        }
        None => base,
    };
    write("gpu-arranque.txt", name(chosen));
    (chosen, Backends::DX12 | Backends::VULKAN | Backends::GL)
}

/// La app ya dibuja bien con este motor.
pub fn mark_ok(b: Backend) {
    let _ = std::fs::remove_file(dir().join("gpu-arranque.txt"));
    if user_choice().is_none() {
        write("gpu-ok.txt", name(b));
    }
}

/// Se perdió la GPU con este motor. Si ya pasó hace poco con el mismo, la próxima vez se usa otro.
pub fn on_lost(b: Backend) {
    let prev = read("gpu-perdida.txt");
    let mut it = prev.split_whitespace();
    let again = it.next().and_then(parse) == Some(b) && it.next().and_then(|t| t.parse::<u64>().ok()).is_some_and(|t| now().saturating_sub(t) < 600);
    write("gpu-perdida.txt", &format!("{} {}", name(b), now()));
    let _ = std::fs::remove_file(dir().join("gpu-arranque.txt"));
    if again && user_choice().is_none() {
        let n = next(b);
        crate::output::log_to_file(&format!("[GPU] {} perdió la GPU dos veces seguidas: la próxima vez se usa {}", label(b), label(n)));
        write("gpu-ok.txt", name(n));
    }
}

/// Puntuación de un adaptador: GPU dedicada > integrada; el motor preferido primero.
pub fn score(info: &eframe::wgpu::AdapterInfo, prefer: Backend) -> i32 {
    use eframe::wgpu::DeviceType;
    let gpu = match info.device_type {
        DeviceType::DiscreteGpu => 20,
        DeviceType::IntegratedGpu => 10,
        DeviceType::Cpu => return -1,
        _ => 0,
    };
    let backend = if info.backend == prefer {
        5
    } else {
        // respaldo en el orden de ORDER
        3 - ORDER.iter().position(|x| *x == info.backend).unwrap_or(3) as i32
    };
    // el motor pesa más que el tipo de GPU: si el usuario elige Vulkan, Vulkan
    backend * 100 + gpu
}
