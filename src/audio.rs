//! Mezclador de audio: captura (cpal/WASAPI, incluido loopback del escritorio), remuestreo a
//! 48 kHz estéreo, faders, puerta de ruido, medidores y envío a las salidas (f32le por TCP local).
//!
//! El reloj de mezcla es el reloj de pared (bloques de 10 ms), igual que el compositor de vídeo,
//! así audio y vídeo avanzan al mismo ritmo aunque cada tarjeta de sonido tenga su propio reloj.

use crate::config::{AudioConfig, AudioKind, Fader};
use crate::output::OutputHub;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const RATE: u32 = 48_000;
/// Muestras por canal en cada bloque de mezcla (10 ms).
pub const BLOCK: usize = 480;
/// Latencia objetivo por entrada: si el búfer supera MAX se recorta a TARGET.
const TARGET: usize = 2 * 2400; // 50 ms estéreo
const MAX: usize = 2 * 9600; // 200 ms estéreo
const PRIME: usize = 2 * 1440; // 30 ms antes de empezar a sonar

/// Una entrada del mezclador (dispositivo o audio de un archivo multimedia).
pub struct Input {
    pub name: Mutex<String>,
    buf: Mutex<VecDeque<f32>>,
    primed: AtomicBool,
    gain: AtomicU32,
    muted: AtomicBool,
    gate: Mutex<Option<f32>>,
    gate_env: Mutex<f32>,
    /// Pico desde la última lectura de la interfaz (L, R), post-fader.
    peak: [AtomicU32; 2],
    /// Pico máximo desde la última lectura de diagnóstico.
    dbg_peak: AtomicU32,
    pub error: Mutex<Option<String>>,
    pub active: AtomicBool,
}

impl Input {
    fn new(name: &str) -> Arc<Self> {
        Arc::new(Self {
            name: Mutex::new(name.to_string()),
            buf: Mutex::new(VecDeque::with_capacity(MAX + 4096)),
            primed: AtomicBool::new(false),
            gain: AtomicU32::new(1f32.to_bits()),
            muted: AtomicBool::new(false),
            gate: Mutex::new(None),
            gate_env: Mutex::new(0.0),
            peak: [AtomicU32::new(0), AtomicU32::new(0)],
            dbg_peak: AtomicU32::new(0),
            error: Mutex::new(None),
            active: AtomicBool::new(false),
        })
    }

    #[cfg(test)]
    pub fn debug_buffer_peak(&self) -> f32 {
        self.buf.lock().iter().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    /// Añade muestras estéreo intercaladas a 48 kHz.
    pub fn push(&self, samples: &[f32]) {
        let mut b = self.buf.lock();
        b.extend(samples.iter().copied());
        if b.len() > MAX {
            let excess = b.len() - TARGET;
            b.drain(..excess & !1);
        }
        self.active.store(true, Ordering::Relaxed);
    }

    fn set_fader(&self, f: Fader) {
        self.gain.store(f.volume.max(0.0).to_bits(), Ordering::Relaxed);
        self.muted.store(f.muted, Ordering::Relaxed);
    }

    /// Lee y reinicia el pico (para los medidores).
    pub fn take_peak(&self) -> [f32; 2] {
        [f32::from_bits(self.peak[0].swap(0, Ordering::Relaxed)), f32::from_bits(self.peak[1].swap(0, Ordering::Relaxed))]
    }

    /// Mezcla un bloque de esta entrada sobre `out`.
    fn mix_into(&self, out: &mut [f32], tmp: &mut Vec<f32>) {
        let n = out.len();
        tmp.clear();
        {
            let mut b = self.buf.lock();
            if !self.primed.load(Ordering::Relaxed) {
                if b.len() < PRIME {
                    return;
                }
                self.primed.store(true, Ordering::Relaxed);
            }
            if b.len() < n {
                // vacío: el dispositivo no entrega (p. ej. loopback sin sonido) → silencio
                self.primed.store(false, Ordering::Relaxed);
                tmp.extend(b.drain(..));
            } else {
                tmp.extend(b.drain(..n));
            }
        }
        if tmp.is_empty() {
            return;
        }
        // puerta de ruido con envolvente (ataque rápido, relajación lenta)
        let mut gate_gain = 1.0f32;
        if let Some(th_db) = *self.gate.lock() {
            let rms = (tmp.iter().map(|s| s * s).sum::<f32>() / tmp.len() as f32).sqrt();
            let open = to_db(rms) > th_db;
            let mut env = self.gate_env.lock();
            *env = if open { (*env + 0.5).min(1.0) } else { (*env - 0.08).max(0.0) };
            gate_gain = *env;
        }
        let g = if self.muted.load(Ordering::Relaxed) { 0.0 } else { f32::from_bits(self.gain.load(Ordering::Relaxed)) * gate_gain };
        let mut pk = [0f32; 2];
        for (i, s) in tmp.iter().enumerate() {
            let v = s * g;
            out[i] += v;
            let c = i & 1;
            pk[c] = pk[c].max(v.abs());
        }
        for c in 0..2 {
            self.peak[c].fetch_max(pk[c].to_bits(), Ordering::Relaxed);
        }
        self.dbg_peak.fetch_max(pk[0].max(pk[1]).to_bits(), Ordering::Relaxed);
    }
}

pub fn to_db(v: f32) -> f32 {
    if v <= 1e-6 { -120.0 } else { 20.0 * v.log10() }
}

/// Remuestreo lineal + mezcla de canales a estéreo.
struct Converter {
    channels: usize,
    step: f64,
    pos: f64,
    prev: [f32; 2],
    out: Vec<f32>,
}

impl Converter {
    fn new(channels: u16, rate: u32) -> Self {
        Self { channels: channels.max(1) as usize, step: rate as f64 / RATE as f64, pos: 0.0, prev: [0.0; 2], out: Vec::new() }
    }

    fn frame(&self, chunk: &[f32]) -> [f32; 2] {
        match self.channels {
            1 => [chunk[0], chunk[0]],
            2 | 3 | 4 => [chunk[0], chunk[1]],
            _ => {
                // 5.1 / 7.1: FL FR C LFE ... → estéreo con el central a -3 dB
                let c = chunk[2] * 0.707;
                [chunk[0] + c, chunk[1] + c]
            }
        }
    }

    fn process(&mut self, data: &[f32]) -> &[f32] {
        self.out.clear();
        let frames: Vec<[f32; 2]> = data.chunks_exact(self.channels).map(|c| self.frame(c)).collect();
        if (self.step - 1.0).abs() < 1e-9 {
            for f in frames {
                self.out.extend_from_slice(&f);
            }
            return &self.out;
        }
        // pos: posición fraccional relativa a `prev` (índice -1)
        let n = frames.len() as f64;
        while self.pos < n {
            let i = self.pos.floor();
            let t = (self.pos - i) as f32;
            let a = if i < 1.0 { self.prev } else { frames[i as usize - 1] };
            let b = frames[i as usize];
            self.out.push(a[0] + (b[0] - a[0]) * t);
            self.out.push(a[1] + (b[1] - a[1]) * t);
            self.pos += self.step;
        }
        self.pos -= n;
        if let Some(l) = frames.last() {
            self.prev = *l;
        }
        &self.out
    }
}

/// Dispositivo de sonido disponible.
#[derive(Clone)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

pub fn list_devices(output: bool) -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let devs = if output { host.output_devices().map(|d| d.collect::<Vec<_>>()) } else { host.input_devices().map(|d| d.collect::<Vec<_>>()) };
    devs.unwrap_or_default()
        .into_iter()
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let name = d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| id.clone());
            Some(DeviceInfo { id, name })
        })
        .collect()
}

fn find_device(kind: &AudioKind) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    let (output, wanted) = match kind {
        AudioKind::Output { device } => (true, device),
        AudioKind::Input { device } => (false, device),
    };
    if let Some(id) = wanted {
        if let Ok(did) = id.parse::<cpal::DeviceId>()
            && let Some(d) = host.device_by_id(&did)
        {
            return Ok(d);
        }
        return Err("El dispositivo elegido no está conectado".into());
    }
    let d = if output { host.default_output_device() } else { host.default_input_device() };
    d.ok_or_else(|| if output { "No hay dispositivo de salida".into() } else { "No hay micrófono".into() })
}

fn convert_raw(data: &cpal::Data, out: &mut Vec<f32>) -> bool {
    use cpal::SampleFormat as F;
    out.clear();
    match data.sample_format() {
        F::F32 => out.extend_from_slice(data.as_slice::<f32>().unwrap_or(&[])),
        F::F64 => out.extend(data.as_slice::<f64>().unwrap_or(&[]).iter().map(|&s| s as f32)),
        F::I16 => out.extend(data.as_slice::<i16>().unwrap_or(&[]).iter().map(|&s| s as f32 / 32768.0)),
        F::I32 => out.extend(data.as_slice::<i32>().unwrap_or(&[]).iter().map(|&s| s as f32 / 2147483648.0)),
        F::U16 => out.extend(data.as_slice::<u16>().unwrap_or(&[]).iter().map(|&s| (s as f32 - 32768.0) / 32768.0)),
        F::U8 => out.extend(data.as_slice::<u8>().unwrap_or(&[]).iter().map(|&s| (s as f32 - 128.0) / 128.0)),
        F::I8 => out.extend(data.as_slice::<i8>().unwrap_or(&[]).iter().map(|&s| s as f32 / 128.0)),
        _ => return false,
    }
    true
}

fn open_stream(kind: &AudioKind, input: Arc<Input>) -> Result<cpal::Stream, String> {
    let dev = find_device(kind)?;
    let cfg = match kind {
        // loopback: abrir como entrada un dispositivo de salida con su formato de salida
        AudioKind::Output { .. } => dev.default_output_config(),
        AudioKind::Input { .. } => dev.default_input_config(),
    }
    .map_err(|e| format!("Formato no disponible: {e}"))?;
    let fmt = cfg.sample_format();
    let mut conv = Converter::new(cfg.channels(), cfg.sample_rate());
    let mut scratch = Vec::new();
    let err_input = input.clone();
    let stream = dev
        .build_input_stream_raw(
            cfg.config(),
            fmt,
            move |data: &cpal::Data, _: &cpal::InputCallbackInfo| {
                if convert_raw(data, &mut scratch) {
                    let out = conv.process(&scratch);
                    input.push(out);
                }
            },
            move |e: cpal::Error| {
                // un Xrun es un microcorte puntual: no deja el dispositivo inservible
                if e.kind() != cpal::ErrorKind::Xrun {
                    *err_input.error.lock() = Some(format!("Error de audio: {e}"));
                }
            },
            None,
        )
        .map_err(|e| format!("No se pudo abrir el dispositivo: {e}"))?;
    stream.play().map_err(|e| format!("No se pudo iniciar: {e}"))?;
    Ok(stream)
}

/// Dispositivo predeterminado de Windows ahora mismo (None si la fuente usa uno fijo).
fn default_id(kind: &AudioKind) -> Option<String> {
    let host = cpal::default_host();
    let d = match kind {
        AudioKind::Output { device: None } => host.default_output_device(),
        AudioKind::Input { device: None } => host.default_input_device(),
        _ => return None,
    };
    d?.id().ok().map(|i| i.to_string())
}

struct DeviceRun {
    kind: AudioKind,
    /// Predeterminado que se abrió (para seguirlo si cambia en Windows).
    default: Option<String>,
    _stream: Option<cpal::Stream>,
}

pub struct Mixer {
    inputs: Mutex<HashMap<u64, Arc<Input>>>,
    devices: Mutex<HashMap<u64, DeviceRun>>,
    master_gain: AtomicU32,
    master_muted: AtomicBool,
    master_peak: [AtomicU32; 2],
}

impl Mixer {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inputs: Mutex::new(HashMap::new()),
            devices: Mutex::new(HashMap::new()),
            master_gain: AtomicU32::new(1f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
        })
    }

    pub fn input(&self, id: u64) -> Option<Arc<Input>> {
        self.inputs.lock().get(&id).cloned()
    }

    /// Registra una entrada alimentada desde fuera (audio de un archivo multimedia).
    pub fn register_external(&self, id: u64, name: &str) -> Arc<Input> {
        let inp = Input::new(name);
        self.inputs.lock().insert(id, inp.clone());
        inp
    }

    /// Como `register_external`, salvo que `stop` ya esté puesta (la fuente se quitó). Se mira con
    /// el cerrojo tomado: quien la quita pone `stop` y luego llama a `unregister`.
    pub fn register_unless(&self, id: u64, name: &str, stop: &AtomicBool) -> Option<Arc<Input>> {
        let mut g = self.inputs.lock();
        if stop.load(Ordering::Acquire) {
            return None;
        }
        let inp = Input::new(name);
        g.insert(id, inp.clone());
        Some(inp)
    }

    pub fn unregister(&self, id: u64) {
        self.inputs.lock().remove(&id);
    }

    /// Pico (dBFS) de cada entrada desde la última llamada (diagnóstico).
    pub fn debug_levels(&self) -> Vec<(String, f32, Option<String>)> {
        self.inputs
            .lock()
            .values()
            .map(|i| {
                let pk = f32::from_bits(i.dbg_peak.swap(0, Ordering::Relaxed));
                (i.name.lock().clone(), to_db(pk), i.error.lock().clone())
            })
            .collect()
    }

    pub fn take_master_peak(&self) -> [f32; 2] {
        [f32::from_bits(self.master_peak[0].swap(0, Ordering::Relaxed)), f32::from_bits(self.master_peak[1].swap(0, Ordering::Relaxed))]
    }

    /// Ajusta dispositivos y faders a la configuración (llamar cuando cambie).
    pub fn sync(&self, cfg: &AudioConfig) {
        self.master_gain.store(cfg.master.volume.max(0.0).to_bits(), Ordering::Relaxed);
        self.master_muted.store(cfg.master.muted, Ordering::Relaxed);
        let mut devices = self.devices.lock();
        // parar los que ya no existen o cambiaron de dispositivo
        let stale: Vec<u64> = devices
            .iter()
            .filter(|(id, run)| !cfg.sources.iter().any(|s| s.id == **id && s.kind == run.kind))
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            devices.remove(&id);
            self.inputs.lock().remove(&id);
        }
        for s in &cfg.sources {
            if !devices.contains_key(&s.id) {
                let inp = Input::new(&s.name);
                let stream = match open_stream(&s.kind, inp.clone()) {
                    Ok(st) => Some(st),
                    Err(e) => {
                        *inp.error.lock() = Some(e);
                        None
                    }
                };
                self.inputs.lock().insert(s.id, inp);
                devices.insert(s.id, DeviceRun { kind: s.kind.clone(), default: default_id(&s.kind), _stream: stream });
            }
            if let Some(inp) = self.inputs.lock().get(&s.id) {
                inp.set_fader(s.fader);
                *inp.gate.lock() = s.gate_db;
                *inp.name.lock() = s.name.clone();
            }
        }
        for (id, f) in &cfg.media {
            if let Some(inp) = self.inputs.lock().get(id) {
                inp.set_fader(*f);
            }
        }
    }

    /// Reabre un dispositivo (tras desconectarlo/conectarlo).
    pub fn restart(&self, id: u64, cfg: &AudioConfig) {
        self.devices.lock().remove(&id);
        self.inputs.lock().remove(&id);
        self.sync(cfg);
    }

    /// Vigila los dispositivos: si uno falla (USB desconectado) o cambia el predeterminado de
    /// Windows, lo vuelve a abrir solo. Nunca abre nada con los cerrojos tomados.
    pub fn spawn_watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("audio-reconexion".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(4));
                let Some(me) = me.upgrade() else { return };
                me.reconnect();
            }
        });
    }

    fn reconnect(&self) {
        let list: Vec<(u64, AudioKind, Option<String>)> = self.devices.lock().iter().map(|(id, r)| (*id, r.kind.clone(), r.default.clone())).collect();
        for (id, kind, old) in list {
            let Some(inp) = self.input(id) else { continue };
            let failed = inp.error.lock().is_some();
            let now = default_id(&kind);
            let moved = now.is_some() && now != old;
            if !failed && !moved {
                continue;
            }
            let Ok(stream) = open_stream(&kind, inp.clone()) else { continue };
            let mut d = self.devices.lock();
            // mientras se abría pudieron quitar la fuente o cambiarla de dispositivo
            if let Some(run) = d.get_mut(&id)
                && run.kind == kind
                && self.input(id).is_some_and(|i| Arc::ptr_eq(&i, &inp))
            {
                run.default = now;
                let before = run._stream.replace(stream);
                drop(d);
                drop(before);
                *inp.error.lock() = None;
                crate::output::log_to_file(&format!("[AUDIO] «{}» {}", inp.name.lock(), if failed { "reconectado" } else { "pasa al nuevo dispositivo predeterminado" }));
            }
        }
    }

    /// Hilo de mezcla: bloques de 10 ms al ritmo del reloj de pared.
    pub fn spawn(self: &Arc<Self>, hub: Arc<OutputHub>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("mezclador".into())
            .spawn(move || {
                let period = Duration::from_micros(1_000_000 * BLOCK as u64 / RATE as u64);
                let mut next = Instant::now();
                let mut mix = vec![0f32; BLOCK * 2];
                let mut tmp = Vec::with_capacity(BLOCK * 2);
                loop {
                    next += period;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else if now - next > Duration::from_millis(200) {
                        // el sistema se durmió/atascó: no intentar recuperar todo
                        next = now;
                    }
                    mix.iter_mut().for_each(|s| *s = 0.0);
                    let inputs: Vec<Arc<Input>> = me.inputs.lock().values().cloned().collect();
                    for inp in &inputs {
                        inp.mix_into(&mut mix, &mut tmp);
                    }
                    let g = if me.master_muted.load(Ordering::Relaxed) { 0.0 } else { f32::from_bits(me.master_gain.load(Ordering::Relaxed)) };
                    let mut pk = [0f32; 2];
                    for (i, s) in mix.iter_mut().enumerate() {
                        let mut v = *s * g;
                        // limitador suave por encima de -1 dBFS
                        if v.abs() > 0.89 {
                            v = v.signum() * (0.89 + (1.0 - 0.89) * ((v.abs() - 0.89) / (1.0 - 0.89)).tanh());
                        }
                        *s = v;
                        pk[i & 1] = pk[i & 1].max(v.abs());
                    }
                    for c in 0..2 {
                        me.master_peak[c].fetch_max(pk[c].to_bits(), Ordering::Relaxed);
                    }
                    if hub.audio_active() {
                        hub.push_audio(Arc::new(bytemuck::cast_slice(&mix).to_vec()));
                    }
                }
            })
            .expect("hilo de mezcla");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_44k_to_48k_keeps_length() {
        let mut c = Converter::new(2, 44_100);
        let input = vec![0.5f32; 441 * 2 * 10];
        let mut total = 0;
        for chunk in input.chunks(441 * 2) {
            total += c.process(chunk).len();
        }
        let expected = 480 * 2 * 10;
        assert!((total as i64 - expected as i64).abs() <= 4, "{total}");
    }

    #[test]
    fn mono_and_surround_downmix() {
        let mut m = Converter::new(1, RATE);
        assert_eq!(m.process(&[0.25, 0.5]), &[0.25, 0.25, 0.5, 0.5]);
        let mut s = Converter::new(6, RATE);
        let out = s.process(&[0.1, 0.2, 0.3, 0.0, 0.0, 0.0]).to_vec();
        assert!((out[0] - (0.1 + 0.3 * 0.707)).abs() < 1e-5);
    }

    #[test]
    fn input_trims_latency() {
        let i = Input::new("x");
        i.push(&vec![0.1; MAX + 1000]);
        assert!(i.buf.lock().len() <= TARGET);
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    /// Diagnóstico manual: `cargo test loopback_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn loopback_probe() {
        let host = cpal::default_host();
        let dev = host.default_output_device().expect("salida");
        println!("salida predeterminada: {:?}", dev.description().map(|d| d.name().to_string()));
        let cfg = dev.default_output_config().unwrap();
        println!("formato: {:?} {} Hz {} canales", cfg.sample_format(), cfg.sample_rate(), cfg.channels());
        let inp = Input::new("probe");
        let _s = open_stream(&AudioKind::Output { device: None }, inp.clone()).unwrap();
        let mut max_peak = 0f32;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            let n = inp.buf.lock().len();
            let pk = inp.buf.lock().iter().fold(0f32, |a, s| a.max(s.abs()));
            max_peak = max_peak.max(pk);
            inp.buf.lock().clear();
            print!("{n} ");
        }
        println!("\npico máx {:.1} dBFS, error {:?}", to_db(max_peak), inp.error.lock());
    }
}

#[cfg(test)]
mod device_list_probe {
    #[test]
    #[ignore]
    fn print_devices() {
        for out in [false, true] {
            for d in super::list_devices(out) {
                println!("{} | {} | {}", if out { "out" } else { "in " }, d.id, d.name);
            }
        }
    }
}
