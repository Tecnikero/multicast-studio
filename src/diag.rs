//! Diagnóstico de rendimiento: opcional y apagado por defecto. Se enciende y se apaga sin
//! reiniciar (ventana «Registro», o `MCS_DIAG=1` al arrancar) y escribe cada segundo un CSV con
//! estadísticas agregadas por etapa: muestras, promedio, percentil 95 y máximo, más bytes,
//! descartes y tamaño máximo de cola. También el uso de CPU de cada hilo de la app, de la app
//! entera y de los FFmpeg hijos.
//!
//! Apagado cuesta una lectura atómica por punto de medida. Encendido, un `Instant::now()` y un
//! mutex sin contención (cada etapa la escribe casi siempre un solo hilo).
//!
//! Tipos de tiempo (columna `tipo`), para no confundirlos:
//! - `cpu`: trabajo del hilo en la CPU (copias, preparación, codificación de comandos).
//! - `gpu`: ejecución real en la GPU, medida con marcas de tiempo de la propia GPU.
//! - `espera`: el hilo bloqueado esperando algo (la GPU, un fotograma nuevo, el reloj).
//! - `io`: escritura a una tubería o un socket (incluye el tiempo bloqueado si el otro lado
//!   no lee a tiempo).
//! - `total`: duración de pared de una vuelta completa (suma de las anteriores).
//! - `contador`: solo cuenta sucesos (en `muestras` y `descartados`).
//!
//! Nunca registra claves, URL de destino ni contenido: solo nombres de etapas y números.

use parking_lot::Mutex;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static ON: AtomicBool = AtomicBool::new(false);

macro_rules! stages {
    ($($v:ident => $name:literal, $kind:literal;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Stage { $($v,)* }
        const META: &[(&str, &str)] = &[$(($name, $kind),)*];
    };
}

stages! {
    CapEspera => "captura.espera_fotograma", "espera";
    CapCopia => "captura.copia_a_ram", "cpu";
    CapCursor => "captura.cursor", "cpu";
    CapSobrescritos => "captura.sin_usar", "contador";
    CompPreparacion => "compositor.preparacion", "cpu";
    CompSubida => "compositor.subida_texturas", "cpu";
    CompEnvio => "compositor.envio_comandos", "cpu";
    CompGpuEscena => "compositor.gpu_escena", "gpu";
    CompGpuNv12 => "compositor.gpu_nv12", "gpu";
    CompEsperaGpu => "compositor.espera_gpu_lectura", "espera";
    CompCopiaNv12 => "compositor.copia_nv12", "cpu";
    CompFotograma => "compositor.fotograma_total", "total";
    CompAtraso => "compositor.atraso_reloj", "contador";
    HubVideo => "salida.cola_video", "contador";
    HubAudio => "salida.cola_audio", "contador";
    FfVideo => "ffmpeg.escritura_video", "io";
    FfVideoRepetidos => "ffmpeg.video_repetidos", "contador";
    FfVideoOmitidos => "ffmpeg.video_omitidos", "contador";
    FfAudio => "ffmpeg.escritura_audio", "io";
    FfLectura => "ffmpeg.lectura_salida", "io";
    SalidaSesion => "salida.cola_sesion", "contador";
    Rtmp => "rtmp.envio", "io";
    RtmpCola => "rtmp.cola", "contador";
    Grabacion => "grabacion.escritura", "io";
    Interfaz => "interfaz.fotograma", "cpu";
    Diagnostico => "diagnostico.escritura", "cpu";
}

const N: usize = META.len();
const MAX_SAMPLES: usize = 20_000; // por etapa y segundo; más allá solo se cuentan

struct Slot {
    samples: Vec<f32>,
    count: u64,
    bytes: u64,
    dropped: u64,
    queue_max: u64,
}

impl Slot {
    const fn new() -> Self {
        Slot { samples: Vec::new(), count: 0, bytes: 0, dropped: 0, queue_max: 0 }
    }
}

static SLOTS: [Mutex<Slot>; N] = [const { Mutex::new(Slot::new()) }; N];

#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Marca de inicio (solo si el diagnóstico está encendido).
#[inline]
pub fn now() -> Option<Instant> {
    on().then(Instant::now)
}

/// Duración desde `t` (de [`now`]).
#[inline]
pub fn since(st: Stage, t: Option<Instant>) {
    if let Some(t) = t {
        time(st, t.elapsed(), 0);
    }
}

/// Duración desde `t` y bytes procesados.
#[inline]
pub fn since_bytes(st: Stage, t: Option<Instant>, bytes: usize) {
    if let Some(t) = t {
        time(st, t.elapsed(), bytes);
    }
}

static CAUSES: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// Motivo de un redibujo de la interfaz (archivo:línea que lo pidió).
pub fn repaint_cause(file: &str, line: u32) {
    if !on() {
        return;
    }
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let key = format!("{name}:{line}");
    let mut c = CAUSES.lock();
    if let Some(x) = c.iter_mut().find(|x| x.0 == key) {
        x.1 += 1;
    } else if c.len() < 64 {
        c.push((key, 1));
    }
}

/// Pone nombre al hilo actual (aparece en las filas `cpu.hilo.*`).
pub fn name_thread(name: &str) {
    let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        let _ = windows::Win32::System::Threading::SetThreadDescription(windows::Win32::System::Threading::GetCurrentThread(), windows::core::PCWSTR(w.as_ptr()));
    }
}

/// `MCS_PERF_LEGACY=1`: desactiva las optimizaciones de la fase 1 (para comparar A/B con el
/// mismo ejecutable; ver docs/performance).
pub fn legacy() -> bool {
    static L: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *L.get_or_init(|| std::env::var("MCS_PERF_LEGACY").is_ok_and(|v| v == "1"))
}

/// Mide hasta el final del ámbito.
pub struct Scope(Stage, Option<Instant>);
impl Drop for Scope {
    fn drop(&mut self) {
        since(self.0, self.1);
    }
}
pub fn scope(st: Stage) -> Scope {
    Scope(st, now())
}

pub fn time(st: Stage, d: Duration, bytes: usize) {
    if !on() {
        return;
    }
    let mut s = SLOTS[st as usize].lock();
    s.count += 1;
    s.bytes += bytes as u64;
    if s.samples.len() < MAX_SAMPLES {
        s.samples.push(d.as_secs_f32() * 1000.0);
    }
}

/// Suceso sin duración (fotograma descartado, repetido…). `dropped` suma a la columna de descartes.
pub fn event(st: Stage, n: u64, dropped: u64) {
    if !on() || (n == 0 && dropped == 0) {
        return;
    }
    let mut s = SLOTS[st as usize].lock();
    s.count += n;
    s.dropped += dropped;
}

/// Tamaño de una cola en este momento (se guarda el máximo del segundo).
pub fn queue(st: Stage, len: usize) {
    if !on() {
        return;
    }
    let mut s = SLOTS[st as usize].lock();
    s.queue_max = s.queue_max.max(len as u64);
}

// ---------------------------------------------------------------- sesión

struct Session {
    file: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Archivo del diagnóstico en curso.
pub fn file() -> Option<PathBuf> {
    SESSION.lock().as_ref().map(|s| s.file.clone())
}

pub fn dir() -> PathBuf {
    crate::output::log_dir().join("diagnostico")
}

/// Empieza a medir. Devuelve el archivo CSV.
pub fn start() -> Result<PathBuf, String> {
    let f = start_in(dir())?;
    crate::output::log_to_file(&format!("[DIAGNÓSTICO] iniciado: {}", f.display()));
    Ok(f)
}

fn start_in(d: PathBuf) -> Result<PathBuf, String> {
    let mut g = SESSION.lock();
    if let Some(s) = g.as_ref() {
        return Ok(s.file.clone());
    }
    std::fs::create_dir_all(&d).map_err(|e| format!("No se pudo crear la carpeta del diagnóstico: {e}"))?;
    // el modo va en el nombre para distinguir las ejecuciones A/B sin abrir el archivo
    let modo = if legacy() { "legacy" } else { "optimizado" };
    let file = d.join(format!("rendimiento {} {modo}.csv", crate::output::timestamp()));
    let mut f = std::io::BufWriter::new(std::fs::File::create(&file).map_err(|e| format!("No se pudo crear {}: {e}", file.display()))?);
    let _ = writeln!(f, "hora,t_s,etapa,tipo,muestras,prom_ms,p95_ms,max_ms,bytes,descartados,cola_max,cpu_pct,ram_mb");
    for s in &SLOTS {
        *s.lock() = Slot::new();
    }
    let stop = Arc::new(AtomicBool::new(false));
    ON.store(true, Ordering::Relaxed);
    let st = stop.clone();
    let thread = std::thread::Builder::new().name("diagnostico".into()).spawn(move || writer(f, st)).map_err(|e| {
        ON.store(false, Ordering::Relaxed);
        e.to_string()
    })?;
    *g = Some(Session { file: file.clone(), stop, thread: Some(thread) });
    Ok(file)
}

/// Deja de medir (escribe el último segundo y cierra el archivo).
pub fn stop() -> Option<PathBuf> {
    let mut s = SESSION.lock().take()?;
    ON.store(false, Ordering::Relaxed);
    s.stop.store(true, Ordering::Release);
    if let Some(t) = s.thread.take() {
        t.thread().unpark();
        let _ = t.join();
    }
    Some(s.file)
}

fn writer(mut f: std::io::BufWriter<std::fs::File>, stop: Arc<AtomicBool>) {
    let t0 = Instant::now();
    let mut cpu = CpuSampler::new();
    let mut next = Instant::now() + Duration::from_secs(1);
    loop {
        let last = stop.load(Ordering::Acquire);
        if !last {
            // una sola espera por segundo; «Detener» la despierta (unpark)
            while let Some(d) = next.checked_duration_since(Instant::now())
                && !stop.load(Ordering::Acquire)
            {
                std::thread::park_timeout(d);
            }
        }
        next += Duration::from_secs(1);
        let t_self = Instant::now();
        let hora = crate::output::clock_hms();
        let t = format!("{:.1}", t0.elapsed().as_secs_f32());
        for (i, slot) in SLOTS.iter().enumerate() {
            let s = std::mem::replace(&mut *slot.lock(), Slot::new());
            if s.count == 0 && s.dropped == 0 && s.queue_max == 0 {
                continue;
            }
            let (name, kind) = META[i];
            let (avg, p95, max) = summarize(s.samples);
            let _ = writeln!(f, "{hora},{t},{name},{kind},{},{avg},{p95},{max},{},{},{},,", s.count, s.bytes, s.dropped, s.queue_max);
        }
        for (k, n) in std::mem::take(&mut *CAUSES.lock()) {
            let _ = writeln!(f, "{hora},{t},interfaz.causa.{},contador,{n},,,,,,,,", k.replace(',', " "));
        }
        for r in cpu.sample() {
            let ram = r.ram_mb.map(|m| format!("{m:.0}")).unwrap_or_default();
            let _ = writeln!(f, "{hora},{t},{},uso,,,,,,,,{:.2},{ram}", r.name, r.pct);
        }
        let _ = f.flush();
        time(Stage::Diagnostico, t_self.elapsed(), 0);
        if last {
            break;
        }
    }
}

/// (promedio, p95, máximo) en ms con 3 decimales; vacío si no hay muestras.
fn summarize(mut v: Vec<f32>) -> (String, String, String) {
    if v.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let avg = v.iter().sum::<f32>() / v.len() as f32;
    let max = v.iter().cloned().fold(0.0, f32::max);
    let k = ((v.len() as f32 * 0.95).ceil() as usize).clamp(1, v.len()) - 1;
    let (_, p95, _) = v.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    (format!("{avg:.3}"), format!("{:.3}", *p95), format!("{max:.3}"))
}

// ---------------------------------------------------------------- CPU por hilo y proceso
//
// Se cuentan CICLOS de CPU (QueryThreadCycleTime), no los tiempos de GetThreadTimes: esos se
// cobran por ticks de 15,6 ms al hilo que esté corriendo en ese instante, y los hilos que
// despierta un temporizador (compositor, mezclador…) salen inflados.

struct CpuRow {
    name: String,
    pct: f32,
    ram_mb: Option<f32>,
}

struct CpuSampler {
    cores: f32,
    hz: f64,
    last: Instant,
    threads: std::collections::HashMap<u32, (windows::Win32::Foundation::HANDLE, String, u64)>,
    procs: std::collections::HashMap<u32, (windows::Win32::Foundation::HANDLE, String, u64)>,
    me: u64,
    ticks: u32,
}

/// Frecuencia de los ciclos que cuenta Windows (la nominal de la CPU: TSC invariable).
fn tsc_hz() -> f64 {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    let mut mhz = 0u32;
    let mut len = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
            windows::core::w!("~MHz"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut mhz as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    if r.is_ok() && mhz > 100 {
        return mhz as f64 * 1e6;
    }
    // sin registro: medir girando 20 ms en este hilo
    let (t, c0) = (Instant::now(), thread_cycles_self());
    while t.elapsed() < Duration::from_millis(20) {}
    (thread_cycles_self().saturating_sub(c0) as f64 / t.elapsed().as_secs_f64()).max(1e9)
}

fn thread_cycles_self() -> u64 {
    let mut c = 0u64;
    let _ = unsafe { windows::Win32::System::WindowsProgramming::QueryThreadCycleTime(windows::Win32::System::Threading::GetCurrentThread(), &mut c) };
    c
}

impl CpuSampler {
    fn new() -> Self {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f32;
        let mut s = CpuSampler { cores, hz: tsc_hz(), last: Instant::now(), threads: Default::default(), procs: Default::default(), me: 0, ticks: 0 };
        s.me = proc_time(unsafe { windows::Win32::System::Threading::GetCurrentProcess() }).unwrap_or(0);
        s.refresh();
        s
    }

    /// Abre los hilos y los procesos hijos nuevos y cierra los que terminaron.
    fn refresh(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::*;
        use windows::Win32::System::Threading::*;
        let pid = unsafe { GetCurrentProcessId() };
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD | TH32CS_SNAPPROCESS, 0) }) else { return };
        let mut seen_t = std::collections::HashSet::new();
        let mut te = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut ok = unsafe { Thread32First(snap, &mut te) }.is_ok();
        while ok {
            if te.th32OwnerProcessID == pid {
                let tid = te.th32ThreadID;
                seen_t.insert(tid);
                if !self.threads.contains_key(&tid)
                    && let Ok(h) = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid) }
                {
                    let name = unsafe { GetThreadDescription(h) }
                        .ok()
                        .map(|p| {
                            let s = unsafe { p.to_string() }.unwrap_or_default();
                            unsafe { windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(p.0 as _))) };
                            s
                        })
                        .filter(|s| !s.is_empty())
                        // los hilos de destino llevan el nombre que puso el usuario: no se copia
                        .map(|s| if s.starts_with("rtmp ") { "rtmp-destino".into() } else { s })
                        .unwrap_or_else(|| "(sin nombre)".into());
                    let t0 = thread_time(h).unwrap_or(0);
                    self.threads.insert(tid, (h, name, t0));
                }
            }
            ok = unsafe { Thread32Next(snap, &mut te) }.is_ok();
        }
        let mut seen_p = std::collections::HashSet::new();
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = unsafe { Process32FirstW(snap, &mut pe) }.is_ok();
        while ok {
            if pe.th32ParentProcessID == pid {
                let cpid = pe.th32ProcessID;
                seen_p.insert(cpid);
                if !self.procs.contains_key(&cpid)
                    && let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, cpid) }
                {
                    let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                    let name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_lowercase();
                    let t0 = proc_time(h).unwrap_or(0);
                    self.procs.insert(cpid, (h, name, t0));
                }
            }
            ok = unsafe { Process32NextW(snap, &mut pe) }.is_ok();
        }
        let _ = unsafe { CloseHandle(snap) };
        self.threads.retain(|id, (h, _, _)| {
            let keep = seen_t.contains(id);
            if !keep {
                let _ = unsafe { CloseHandle(*h) };
            }
            keep
        });
        self.procs.retain(|id, (h, _, _)| {
            let keep = seen_p.contains(id);
            if !keep {
                let _ = unsafe { CloseHandle(*h) };
            }
            keep
        });
    }

    fn sample(&mut self) -> Vec<CpuRow> {
        let wall = self.last.elapsed().as_secs_f64() * self.hz; // en ciclos
        self.last = Instant::now();
        let pct = |d: u64| (d as f64 / wall.max(1.0) / self.cores as f64 * 100.0) as f32;
        let mut rows = Vec::new();
        let me_h = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        if let Some(t) = proc_time(me_h) {
            rows.push(CpuRow { name: "cpu.app_total".into(), pct: pct(t.saturating_sub(self.me)), ram_mb: ram_mb(me_h) });
            self.me = t;
        }
        // hilos agrupados por nombre
        let mut by: std::collections::BTreeMap<String, u64> = Default::default();
        for (h, name, prev) in self.threads.values_mut() {
            if let Some(t) = thread_time(*h) {
                *by.entry(name.clone()).or_default() += t.saturating_sub(*prev);
                *prev = t;
            }
        }
        for (name, d) in by {
            let p = pct(d);
            if p >= 0.05 {
                rows.push(CpuRow { name: format!("cpu.hilo.{}", name.replace(',', " ")), pct: p, ram_mb: None });
            }
        }
        let mut by: std::collections::BTreeMap<String, (u64, f32)> = Default::default();
        for (h, name, prev) in self.procs.values_mut() {
            if let Some(t) = proc_time(*h) {
                let e = by.entry(name.clone()).or_default();
                e.0 += t.saturating_sub(*prev);
                e.1 += ram_mb(*h).unwrap_or(0.0);
                *prev = t;
            }
        }
        for (name, (d, ram)) in by {
            rows.push(CpuRow { name: format!("cpu.proceso_hijo.{}", name.replace(',', " ")), pct: pct(d), ram_mb: Some(ram) });
        }
        // la instantánea recorre todos los hilos del sistema (~30-60 ms): cada 15 s basta para ver hilos nuevos
        self.ticks += 1;
        if self.ticks.is_multiple_of(15) {
            self.refresh();
        }
        rows
    }
}

impl Drop for CpuSampler {
    fn drop(&mut self) {
        for (h, _, _) in self.threads.values().chain(self.procs.values()) {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(*h) };
        }
    }
}

fn thread_time(h: windows::Win32::Foundation::HANDLE) -> Option<u64> {
    let mut c = 0u64;
    unsafe { windows::Win32::System::WindowsProgramming::QueryThreadCycleTime(h, &mut c) }.ok()?;
    Some(c)
}

fn proc_time(h: windows::Win32::Foundation::HANDLE) -> Option<u64> {
    let mut c = 0u64;
    unsafe { windows::Win32::System::WindowsProgramming::QueryProcessCycleTime(h, &mut c) }.ok()?;
    Some(c)
}

fn ram_mb(h: windows::Win32::Foundation::HANDLE) -> Option<f32> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { GetProcessMemoryInfo(h, &mut m, m.cb) }.ok()?;
    Some(m.WorkingSetSize as f32 / 1_048_576.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Coste del muestreo de CPU (lo paga el hilo del diagnóstico). `-- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sampler_cost() {
        let mut c = CpuSampler::new();
        let t = Instant::now();
        for _ in 0..5 {
            c.refresh();
        }
        println!("refresh: {:.2} ms", t.elapsed().as_secs_f32() * 200.0);
        let t = Instant::now();
        for _ in 0..20 {
            let _ = c.sample();
        }
        println!("sample (con refresh): {:.2} ms · hilos {} · {:.0} MHz", t.elapsed().as_secs_f32() * 50.0, c.threads.len(), c.hz / 1e6);
    }

    #[test]
    fn percentiles() {
        let v: Vec<f32> = (1..=100).map(|x| x as f32).collect();
        let (avg, p95, max) = summarize(v);
        assert_eq!((avg.as_str(), p95.as_str(), max.as_str()), ("50.500", "95.000", "100.000"));
        assert_eq!(summarize(vec![]).0, "");
        assert_eq!(summarize(vec![2.0]).1, "2.000");
    }

    #[test]
    fn meta_matches_enum() {
        assert_eq!(META[Stage::Interfaz as usize].0, "interfaz.fotograma");
        assert!(META.iter().all(|(_, k)| ["cpu", "gpu", "espera", "io", "total", "contador"].contains(k)));
    }

    /// Encender, medir, apagar: el CSV tiene cabecera, etapas y CPU; apagado no se registra nada.
    #[test]
    fn session_writes_csv() {
        let dir = std::env::temp_dir().join(format!("mcs_diag_{}", std::process::id()));
        time(Stage::CompEnvio, Duration::from_millis(5), 0); // apagado: se ignora
        let f = start_in(dir.clone()).expect("start");
        for i in 0..50 {
            time(Stage::CompEnvio, Duration::from_micros(100 * i), 10);
        }
        event(Stage::FfVideoRepetidos, 3, 0);
        queue(Stage::HubVideo, 7);
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(stop(), Some(f.clone()));
        time(Stage::CompEnvio, Duration::from_millis(5), 0);
        let csv = std::fs::read_to_string(&f).unwrap();
        assert!(csv.starts_with("hora,t_s,etapa,tipo,muestras"));
        let row = csv.lines().find(|l| l.contains("compositor.envio_comandos")).expect("fila");
        let cols: Vec<&str> = row.split(',').collect();
        assert_eq!(cols[4], "50");
        assert_eq!(cols[8], "500");
        assert!(csv.lines().any(|l| l.contains("ffmpeg.video_repetidos,contador,3")));
        assert!(csv.lines().any(|l| l.contains("salida.cola_video") && l.split(',').nth(10) == Some("7")));
        assert!(csv.contains("cpu.app_total"));
        assert!(!on());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
