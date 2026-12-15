//! Captura del audio de un proceso y sus hijos (WASAPI "process loopback", Windows 10 2004+).
//! Se usa para el audio de las fuentes de navegador: alertas, TTS, música de widgets.

use crate::audio::Input;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface, implement};

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(std::sync::mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _op: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// Captura en marcha; se detiene al soltarla.
pub struct ProcessCapture {
    stop: Arc<AtomicBool>,
}

impl Drop for ProcessCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl ProcessCapture {
    /// Captura `pid` y todo su árbol de procesos hacia `input` (48 kHz estéreo f32).
    pub fn start(pid: u32, input: Arc<Input>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        std::thread::Builder::new()
            .name("audio-proceso".into())
            .spawn(move || {
                if let Err(e) = run(pid, &input, &s) {
                    *input.error.lock() = Some(format!("Audio de los widgets: {e}"));
                }
            })
            .expect("hilo de audio de proceso");
        Self { stop }
    }
}

fn activate(pid: u32) -> Result<IAudioClient, String> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // ManuallyDrop: el blob apunta a `params` (pila); no debe liberarse con PropVariantClear
    let prop = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB { cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32, pBlobData: &mut params as *mut _ as *mut u8 },
                },
            }),
        },
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
    let op = unsafe { ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*prop as *const PROPVARIANT), &handler) }
        .map_err(|e| format!("no disponible en esta versión de Windows ({})", e.message()))?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "sin respuesta del sistema de audio".to_string())?;
    let mut hr = HRESULT(0);
    let mut unk: Option<IUnknown> = None;
    unsafe { op.GetActivateResult(&mut hr, &mut unk) }.map_err(|e| e.message())?;
    hr.ok().map_err(|e| e.message())?;
    let c: IAudioClient = unk.ok_or("sin cliente de audio")?.cast().map_err(|e| e.message())?;
    Ok(c)
}

fn run(pid: u32, input: &Arc<Input>, stop: &AtomicBool) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let client = activate(pid)?;
    let fmt_float = WAVEFORMATEX {
        wFormatTag: 3u16 /* WAVE_FORMAT_IEEE_FLOAT */,
        nChannels: 2,
        nSamplesPerSec: 48000,
        nAvgBytesPerSec: 48000 * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let fmt_pcm = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: 48000,
        nAvgBytesPerSec: 48000 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
    let mut is_float = true;
    let init = |f: &WAVEFORMATEX| unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, f, None) };
    let r = init(&fmt_float);
    if r.is_err() {
        // un cliente que falló Initialize no puede reutilizarse: activar otro
        let c2 = activate(pid)?;
        unsafe { c2.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt_pcm, None) }.map_err(|e| e.message())?;
        is_float = false;
        return pump(&c2, is_float, input, stop);
    }
    pump(&client, is_float, input, stop)
}

fn pump(client: &IAudioClient, is_float: bool, input: &Arc<Input>, stop: &AtomicBool) -> Result<(), String> {
    let event = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| e.message())?;
    let res = (|| -> Result<(), String> {
        unsafe { client.SetEventHandle(event) }.map_err(|e| e.message())?;
        let cap: IAudioCaptureClient = unsafe { client.GetService() }.map_err(|e| e.message())?;
        unsafe { client.Start() }.map_err(|e| e.message())?;
        *input.error.lock() = None;
        let mut buf: Vec<f32> = Vec::with_capacity(9600);
        while !stop.load(Ordering::Acquire) {
            let w = unsafe { WaitForSingleObject(event, 100) };
            if w != WAIT_OBJECT_0 {
                continue;
            }
            loop {
                let n = unsafe { cap.GetNextPacketSize() }.map_err(|e| e.message())?;
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut fl = 0u32;
                unsafe { cap.GetBuffer(&mut data, &mut frames, &mut fl, None, None) }.map_err(|e| e.message())?;
                buf.clear();
                let count = frames as usize * 2;
                if fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    buf.resize(count, 0.0);
                } else if is_float {
                    buf.extend_from_slice(unsafe { std::slice::from_raw_parts(data as *const f32, count) });
                } else {
                    let s = unsafe { std::slice::from_raw_parts(data as *const i16, count) };
                    buf.extend(s.iter().map(|v| *v as f32 / 32768.0));
                }
                unsafe { cap.ReleaseBuffer(frames) }.map_err(|e| e.message())?;
                input.push(&buf);
            }
        }
        unsafe {
            let _ = client.Stop();
        }
        Ok(())
    })();
    unsafe {
        let _ = CloseHandle(event);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::{BrowserSource, BrowserSpec};
    use crate::sources::Feed;
    use std::time::Instant;

    #[test]
    #[ignore]
    fn activate_self() {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let c = activate(std::process::id());
        println!("activar propio: {:?}", c.as_ref().map(|_| ()));
    }

    /// Una página que toca un tono bajito con Web Audio; su audio debe llegar por process loopback.
    #[test]
    #[ignore]
    fn browser_audio_probe() {
        let html = std::env::temp_dir().join("mcs_tone.html");
        std::fs::write(&html, "<html><body><script>var c=new AudioContext();var o=c.createOscillator();var g=c.createGain();g.gain.value=0.03;o.frequency.value=440;o.connect(g);g.connect(c.destination);o.start();</script></body></html>").unwrap();
        let feed = Arc::new(Feed::default());
        let spec = BrowserSpec { url: html.to_string_lossy().into_owned(), width: 64, height: 64, css: String::new(), fps: 10, muted: false };
        let src = BrowserSource::start(spec, feed.clone());
        let t0 = Instant::now();
        while src.browser_pid.load(Ordering::Acquire) == 0 && t0.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let pid = src.browser_pid.load(Ordering::Acquire);
        assert!(pid != 0, "sin pid");
        let mixer = crate::audio::Mixer::new();
        let input = mixer.register_external(1, "widgets");
        let cap = ProcessCapture::start(pid, input.clone());
        let mut best = 0.0f32;
        while t0.elapsed() < Duration::from_secs(12) {
            std::thread::sleep(Duration::from_millis(200));
            if let Some(e) = input.error.lock().clone() { panic!("{e}"); }
            best = best.max(input.debug_buffer_peak());
            if best > 0.01 { break; }
        }
        drop(cap);
        drop(src);
        println!("pico capturado {best:.4} ({:.1} dBFS)", crate::audio::to_db(best));
        assert!(best > 0.01, "no llegó audio del navegador");
    }
}
