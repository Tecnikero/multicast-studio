//! Codificador dentro del proceso con las bibliotecas de FFmpeg (libavcodec/libavformat).
//!
//! Codificador compartido: recibe NV12 y audio f32le y entrega MPEG-TS a `distribute`, del que
//! salen la emisión RTMP propia, la grabación y los demás destinos. Las DLL se cargan en diferido
//! (build.rs): si faltan, `available()` da false y la app avisa.

use ffmpeg_sys_next as ff;
use parking_lot::Mutex;
use std::ffi::{CStr, CString, c_int, c_void};
use std::io::Write;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::config::Settings;
use crate::output::Stats;

/// avfilter la carga avdevice (no se importa directamente) pero tiene que estar.
const DLLS: [&str; 7] = ["avutil-61.dll", "swresample-7.dll", "swscale-10.dll", "avcodec-63.dll", "avformat-63.dll", "avfilter-12.dll", "avdevice-63.dll"];

/// Las DLL están junto al programa (o en el PATH) y se pueden cargar.
pub fn available() -> bool {
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::core::HSTRING;
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let ok = DLLS.iter().all(|d| unsafe { LoadLibraryW(&HSTRING::from(*d)) }.is_ok());
        if ok {
            // libav escribe en stderr (sin consola no se ve): solo errores
            unsafe { ff::av_log_set_level(ff::AV_LOG_ERROR as c_int) };
        }
        ok
    })
}

pub fn version() -> String {
    if !available() {
        return "bibliotecas de FFmpeg no encontradas".into();
    }
    let v = unsafe { CStr::from_ptr(ff::av_version_info()) }.to_string_lossy().into_owned();
    format!("FFmpeg {v} (bibliotecas)")
}

fn err_str(e: c_int) -> String {
    let mut b = [0i8; 128];
    unsafe { ff::av_strerror(e, b.as_mut_ptr(), b.len()) };
    unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned()
}

fn check(e: c_int, what: &str) -> anyhow::Result<c_int> {
    if e < 0 { Err(anyhow::anyhow!("{what}: {}", err_str(e))) } else { Ok(e) }
}

struct Dict(*mut ff::AVDictionary);
impl Dict {
    fn set(&mut self, k: &str, v: &str) {
        let (k, v) = (CString::new(k).unwrap(), CString::new(v).unwrap());
        unsafe { ff::av_dict_set(&mut self.0, k.as_ptr(), v.as_ptr(), 0) };
    }
    /// Opciones que el códec no reconoció (quedan en el diccionario tras abrirlo).
    fn leftover(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut e: *const ff::AVDictionaryEntry = ptr::null();
        loop {
            e = unsafe { ff::av_dict_get(self.0, c"".as_ptr(), e, ff::AV_DICT_IGNORE_SUFFIX as c_int) };
            if e.is_null() {
                return out;
            }
            out.push(unsafe { CStr::from_ptr((*e).key) }.to_string_lossy().into_owned());
        }
    }
}
impl Drop for Dict {
    fn drop(&mut self) {
        unsafe { ff::av_dict_free(&mut self.0) };
    }
}

/// Convierte los argumentos de línea de órdenes del codificador (`video_args`) en opciones de libavcodec.
/// Devuelve (nombre del códec, opciones).
fn codec_options(args: &[String]) -> (String, Vec<(String, String)>) {
    let mut name = String::new();
    let mut opts = Vec::new();
    for p in args.chunks(2) {
        let [k, v] = p else { continue };
        let k = k.trim_start_matches('-');
        match k {
            "c:v" => name = v.clone(),
            "b:v" => opts.push(("b".into(), v.clone())),
            _ => opts.push((k.into(), v.clone())),
        }
    }
    (name, opts)
}

/// Abre el codificador de vídeo con una configuración mínima: sirve para saber si funciona en este equipo.
pub fn probe(ffmpeg_name: &str) -> bool {
    if !available() {
        return false;
    }
    let s = Settings { width: 640, height: 360, fps: 30, video_bitrate: 1000, ..Default::default() };
    let (_, opts) = codec_options(&crate::output::video_args_for(&s, ffmpeg_name));
    unsafe { open_video(ffmpeg_name, &s, &opts).map(|(mut c, _)| ff::avcodec_free_context(&mut c)).is_ok() }
}

unsafe fn open_video(name: &str, s: &Settings, opts: &[(String, String)]) -> anyhow::Result<(*mut ff::AVCodecContext, Vec<String>)> {
    unsafe {
        let cname = CString::new(name)?;
        let codec = ff::avcodec_find_encoder_by_name(cname.as_ptr());
        anyhow::ensure!(!codec.is_null(), "este FFmpeg no incluye el codificador {name}");
        let mut c = ff::avcodec_alloc_context3(codec);
        anyhow::ensure!(!c.is_null(), "sin memoria para el codificador");
        let fps = s.fps.max(1) as c_int;
        (*c).width = (s.width & !1) as c_int;
        (*c).height = (s.height & !1) as c_int;
        (*c).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        (*c).time_base = ff::AVRational { num: 1, den: fps };
        (*c).framerate = ff::AVRational { num: fps, den: 1 };
        // el compositor ya entrega BT.709 rango limitado: solo se marca, no se convierte
        (*c).color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        (*c).colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
        (*c).color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
        (*c).color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        let mut d = Dict(ptr::null_mut());
        for (k, v) in opts {
            d.set(k, v);
        }
        let r = ff::avcodec_open2(c, codec, &mut d.0);
        if r < 0 {
            ff::avcodec_free_context(&mut c);
            anyhow::bail!("no se pudo abrir {name}: {}", err_str(r));
        }
        Ok((c, d.leftover()))
    }
}

unsafe fn open_audio(s: &Settings) -> anyhow::Result<*mut ff::AVCodecContext> {
    unsafe {
        let codec = ff::avcodec_find_encoder_by_name(c"aac".as_ptr());
        anyhow::ensure!(!codec.is_null(), "este FFmpeg no incluye el codificador AAC");
        let mut c = ff::avcodec_alloc_context3(codec);
        (*c).sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
        (*c).sample_rate = 48000;
        ff::av_channel_layout_default(&mut (*c).ch_layout, 2);
        (*c).bit_rate = s.audio_bitrate.max(32) as i64 * 1000;
        (*c).time_base = ff::AVRational { num: 1, den: 48000 };
        let r = ff::avcodec_open2(c, codec, ptr::null_mut());
        if r < 0 {
            ff::avcodec_free_context(&mut c);
            anyhow::bail!("no se pudo abrir AAC: {}", err_str(r));
        }
        Ok(c)
    }
}

/// Destino del MPEG-TS (lo lee `distribute`).
type TsSink = Box<dyn Write + Send>;

unsafe extern "C" fn write_cb(opaque: *mut c_void, buf: *const u8, len: c_int) -> c_int {
    let sink = unsafe { &mut *(opaque as *mut TsSink) };
    let data = unsafe { std::slice::from_raw_parts(buf, len.max(0) as usize) };
    match sink.write_all(data) {
        Ok(()) => len,
        Err(_) => ff::AVERROR_EOF,
    }
}

struct Inner {
    fmt: *mut ff::AVFormatContext,
    venc: *mut ff::AVCodecContext,
    aenc: *mut ff::AVCodecContext,
    vframe: *mut ff::AVFrame,
    aframe: *mut ff::AVFrame,
    pkt: *mut ff::AVPacket,
    /// Muestras f32 entrelazadas a la espera de completar un bloque AAC
    pending: Vec<f32>,
    vpts: i64,
    apts: i64,
    sink: *mut TsSink,
    broken: bool,
    /// Medida del retraso del codificador: (pts, cuándo entró) y acumulados.
    vtimes: std::collections::VecDeque<(i64, Instant)>,
    lat: (f64, f64, u32),
}

// los punteros solo se usan con el Mutex tomado
unsafe impl Send for Inner {}

/// Codificador compartido en proceso. Se cierra (vacía los códecs y termina el TS) al soltar la última copia.
pub struct LibEnc {
    inner: Mutex<Inner>,
    stats: Arc<Mutex<Stats>>,
    finished: Arc<AtomicBool>,
    started: Instant,
}

impl LibEnc {
    /// `ts` recibe el MPEG-TS. Devuelve además los avisos (opciones ignoradas).
    pub fn new(s: &Settings, video_args: &[String], ts: TsSink, stats: Arc<Mutex<Stats>>, finished: Arc<AtomicBool>) -> anyhow::Result<(Arc<Self>, Vec<String>)> {
        anyhow::ensure!(available(), "no se encontraron las bibliotecas de FFmpeg");
        let (name, opts) = codec_options(video_args);
        let mut warn = Vec::new();
        unsafe {
            let (venc, left) = open_video(&name, s, &opts)?;
            if !left.is_empty() {
                warn.push(format!("{name} ignoró las opciones: {}", left.join(", ")));
            }
            let mut inner = Inner {
                fmt: ptr::null_mut(),
                venc,
                aenc: ptr::null_mut(),
                vframe: ff::av_frame_alloc(),
                aframe: ff::av_frame_alloc(),
                pkt: ff::av_packet_alloc(),
                pending: Vec::new(),
                vpts: 0,
                apts: 0,
                vtimes: Default::default(),
                lat: (0.0, 0.0, 0),
                sink: Box::into_raw(Box::new(ts)),
                broken: false,
            };
            // a partir de aquí, Drop de Inner libera todo si algo falla
            let r = (|| -> anyhow::Result<()> {
                inner.aenc = open_audio(s)?;
                let f = inner.vframe;
                (*f).format = ff::AVPixelFormat::AV_PIX_FMT_NV12 as c_int;
                (*f).width = (*venc).width;
                (*f).height = (*venc).height;
                (*f).color_range = (*venc).color_range;
                (*f).colorspace = (*venc).colorspace;
                (*f).color_primaries = (*venc).color_primaries;
                (*f).color_trc = (*venc).color_trc;
                check(ff::av_frame_get_buffer(f, 0), "búfer de vídeo")?;
                let a = inner.aframe;
                (*a).format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as c_int;
                (*a).nb_samples = (*inner.aenc).frame_size.max(1024);
                (*a).sample_rate = 48000;
                check(ff::av_channel_layout_copy(&mut (*a).ch_layout, &(*inner.aenc).ch_layout), "canales")?;
                check(ff::av_frame_get_buffer(a, 0), "búfer de audio")?;

                check(ff::avformat_alloc_output_context2(&mut inner.fmt, ptr::null(), c"mpegts".as_ptr(), ptr::null()), "MPEG-TS")?;
                let size = 64 * 1024;
                let buf = ff::av_malloc(size) as *mut u8;
                let pb = ff::avio_alloc_context(buf, size as c_int, 1, inner.sink as *mut c_void, None, Some(write_cb), None);
                anyhow::ensure!(!pb.is_null(), "sin memoria para la salida");
                (*inner.fmt).pb = pb;
                for enc in [inner.venc, inner.aenc] {
                    let st = ff::avformat_new_stream(inner.fmt, ptr::null());
                    anyhow::ensure!(!st.is_null(), "sin memoria para la pista");
                    check(ff::avcodec_parameters_from_context((*st).codecpar, enc), "parámetros")?;
                    (*st).time_base = (*enc).time_base;
                }
                // cada paquete sale enseguida (sin esperar a llenar el búfer de 64 KB)
                (*inner.fmt).flush_packets = 1;
                let mut d = Dict(ptr::null_mut());
                d.set("mpegts_flags", "+resend_headers");
                check(ff::avformat_write_header(inner.fmt, &mut d.0), "cabecera MPEG-TS")?;
                Ok(())
            })();
            let enc = Self { inner: Mutex::new(inner), stats, finished, started: Instant::now() };
            r?;
            Ok((Arc::new(enc), warn))
        }
    }

    /// Un fotograma NV12 completo (anchura × altura × 1,5 bytes, sin relleno).
    pub fn video(&self, nv12: &[u8]) -> std::io::Result<()> {
        let mut g = self.inner.lock();
        if g.broken {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let frames = unsafe {
            let f = g.vframe;
            if ff::av_frame_make_writable(f) < 0 {
                return Err(std::io::Error::other("búfer de vídeo"));
            }
            let (w, h) = ((*f).width as usize, (*f).height as usize);
            if nv12.len() < w * h * 3 / 2 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            for (plane, rows, off) in [(0usize, h, 0usize), (1, h / 2, w * h)] {
                let ls = (*f).linesize[plane] as usize;
                let dst = (*f).data[plane];
                for y in 0..rows {
                    ptr::copy_nonoverlapping(nv12.as_ptr().add(off + y * w), dst.add(y * ls), w);
                }
            }
            (*f).pts = g.vpts;
            let p = g.vpts;
            g.vtimes.push_back((p, Instant::now()));
            if g.vtimes.len() > 240 {
                g.vtimes.pop_front();
            }
            g.vpts += 1;
            let enc = g.venc;
            g.encode(enc, f, 0)
        };
        let n = g.vpts as u64;
        drop(g);
        if frames.is_err() {
            return frames;
        }
        let el = self.started.elapsed().as_secs_f32();
        let mut st = self.stats.lock();
        st.frame = n;
        if n % 15 == 0 && el > 0.5 {
            st.fps = n as f32 / el;
            st.speed = "1x".into();
        }
        Ok(())
    }

    /// Audio f32le estéreo 48 kHz entrelazado.
    pub fn audio(&self, f32le: &[u8]) -> std::io::Result<()> {
        let mut g = self.inner.lock();
        if g.broken {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        g.pending.extend(f32le.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        unsafe {
            let a = g.aframe;
            let n = (*a).nb_samples as usize;
            while g.pending.len() >= n * 2 {
                if ff::av_frame_make_writable(a) < 0 {
                    return Err(std::io::Error::other("búfer de audio"));
                }
                let (l, r) = ((*a).data[0] as *mut f32, (*a).data[1] as *mut f32);
                for i in 0..n {
                    *l.add(i) = g.pending[i * 2];
                    *r.add(i) = g.pending[i * 2 + 1];
                }
                g.pending.drain(..n * 2);
                (*a).pts = g.apts;
                g.apts += n as i64;
                let enc = g.aenc;
                g.encode(enc, a, 1)?;
            }
        }
        Ok(())
    }
}

impl Inner {
    /// Envía `frame` (null = vaciar) y escribe en el TS todos los paquetes que salgan.
    unsafe fn encode(&mut self, enc: *mut ff::AVCodecContext, frame: *mut ff::AVFrame, stream: c_int) -> std::io::Result<()> {
        unsafe {
            let r = ff::avcodec_send_frame(enc, frame);
            if r < 0 && r != ff::AVERROR_EOF {
                self.broken = true;
                return Err(std::io::Error::other(format!("codificador: {}", err_str(r))));
            }
            loop {
                let r = ff::avcodec_receive_packet(enc, self.pkt);
                if r == ff::AVERROR(ff::EAGAIN) || r == ff::AVERROR_EOF {
                    return Ok(());
                }
                if r < 0 {
                    self.broken = true;
                    return Err(std::io::Error::other(format!("codificador: {}", err_str(r))));
                }
                if stream == 0 {
                    let pts = (*self.pkt).pts;
                    while let Some(&(p, t)) = self.vtimes.front() {
                        if p > pts {
                            break;
                        }
                        self.vtimes.pop_front();
                        if p == pts {
                            let ms = t.elapsed().as_secs_f64() * 1000.0;
                            self.lat.0 += ms;
                            self.lat.1 = self.lat.1.max(ms);
                            self.lat.2 += 1;
                            if self.lat.2 >= 600 {
                                crate::output::log_to_file(&format!("[CODIFICADOR] retraso del codificador: {:.0} ms de media, {:.0} ms como mucho", self.lat.0 / self.lat.2 as f64, self.lat.1));
                                self.lat = (0.0, 0.0, 0);
                            }
                        }
                    }
                }
                let st = *(*self.fmt).streams.add(stream as usize);
                ff::av_packet_rescale_ts(self.pkt, (*enc).time_base, (*st).time_base);
                (*self.pkt).stream_index = stream;
                if ff::av_interleaved_write_frame(self.fmt, self.pkt) < 0 {
                    self.broken = true;
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        unsafe {
            if !self.fmt.is_null() && !(*self.fmt).pb.is_null() {
                if !self.broken {
                    let (v, a) = (self.venc, self.aenc);
                    let _ = self.encode(v, ptr::null_mut(), 0);
                    if !a.is_null() {
                        let _ = self.encode(a, ptr::null_mut(), 1);
                    }
                    ff::av_write_trailer(self.fmt);
                }
                ff::avio_flush((*self.fmt).pb);
                let mut pb = (*self.fmt).pb;
                ff::av_freep(&mut (*pb).buffer as *mut *mut u8 as *mut c_void);
                ff::avio_context_free(&mut pb);
                (*self.fmt).pb = ptr::null_mut();
            }
            if !self.fmt.is_null() {
                ff::avformat_free_context(self.fmt);
            }
            ff::avcodec_free_context(&mut self.venc);
            ff::avcodec_free_context(&mut self.aenc);
            ff::av_frame_free(&mut self.vframe);
            ff::av_frame_free(&mut self.aframe);
            ff::av_packet_free(&mut self.pkt);
            // cerrar el TS: `distribute` ve el fin y cierra las salidas
            drop(Box::from_raw(self.sink));
        }
    }
}

impl Drop for LibEnc {
    fn drop(&mut self) {
        // Inner se suelta justo después y vacía los códecs
        self.finished.store(true, Ordering::Release);
    }
}

/// Lado de vídeo con interfaz de escritura: cada `write_all` es un fotograma completo.
pub struct VideoIn(pub Arc<LibEnc>);
impl Write for VideoIn {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.video(b).map(|_| b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub struct AudioIn(pub Arc<LibEnc>);
impl Write for AudioIn {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.audio(b).map(|_| b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Una salida del remux: archivo de grabación o destino que no es RTMP propio (copia, sin recodificar).
pub struct RemuxOut {
    /// Destino (para marcar sus errores); None en la grabación
    pub id: Option<u64>,
    pub url: String,
    pub format: &'static str,
    pub opts: Vec<(&'static str, &'static str)>,
}

unsafe extern "C" fn read_cb(opaque: *mut c_void, buf: *mut u8, len: c_int) -> c_int {
    let src = unsafe { &mut *(opaque as *mut Box<dyn std::io::Read + Send>) };
    let dst = unsafe { std::slice::from_raw_parts_mut(buf, len.max(0) as usize) };
    match src.read(dst) {
        Ok(0) | Err(_) => ff::AVERROR_EOF,
        Ok(n) => n as c_int,
    }
}

struct Out {
    id: Option<u64>,
    ctx: *mut ff::AVFormatContext,
    alive: bool,
}

/// Copia el MPEG-TS del codificador a las salidas (sin recodificar), dentro del proceso.
/// Una salida que falla se cierra sola y las demás siguen (como `onfail=ignore`).
/// `on_err(id, texto)` informa de cada fallo; `on_bytes(n)` de lo escrito. Devuelve true si todo fue bien.
pub fn remux(input: Box<dyn std::io::Read + Send>, outs: Vec<RemuxOut>, on_err: &dyn Fn(Option<u64>, String), on_bytes: &mut dyn FnMut(usize)) -> bool {
    if !available() {
        on_err(None, "no se encontraron las bibliotecas de FFmpeg".into());
        return false;
    }
    unsafe {
        let src = Box::into_raw(Box::new(input));
        let mut ictx = ff::avformat_alloc_context();
        let size = 64 * 1024;
        let pb = ff::avio_alloc_context(ff::av_malloc(size) as *mut u8, size as c_int, 0, src as *mut c_void, Some(read_cb), None, None);
        (*ictx).pb = pb;
        (*ictx).flags |= ff::AVFMT_FLAG_CUSTOM_IO as c_int;
        let ifmt = ff::av_find_input_format(c"mpegts".as_ptr());
        let mut ok = true;
        let mut list: Vec<Out> = Vec::new();
        'run: {
            let r = ff::avformat_open_input(&mut ictx, ptr::null(), ifmt, ptr::null_mut());
            if r < 0 {
                // sin datos: la salida se paró antes de empezar
                ictx = ptr::null_mut();
                break 'run;
            }
            if ff::avformat_find_stream_info(ictx, ptr::null_mut()) < 0 {
                on_err(None, "no se pudo leer el MPEG-TS del codificador".into());
                ok = false;
                break 'run;
            }
            let n_in = (*ictx).nb_streams as usize;
            for o in outs {
                match open_out(ictx, &o) {
                    Ok(ctx) => list.push(Out { id: o.id, ctx, alive: true }),
                    Err(e) => {
                        on_err(o.id, e.to_string());
                        ok = false;
                    }
                }
            }
            let pkt = ff::av_packet_alloc();
            let tmp = ff::av_packet_alloc();
            while !list.iter().all(|o| !o.alive) && ff::av_read_frame(ictx, pkt) >= 0 {
                let si = (*pkt).stream_index as usize;
                if si < n_in {
                    on_bytes((*pkt).size.max(0) as usize);
                    let itb = (**(*ictx).streams.add(si)).time_base;
                    for o in list.iter_mut().filter(|o| o.alive) {
                        ff::av_packet_ref(tmp, pkt);
                        let ost = *(*o.ctx).streams.add(si);
                        // AAC del TS lleva cabecera ADTS: fuera de TS va crudo (lo que hace aac_adtstoasc)
                        if (*(*ost).codecpar).codec_id == ff::AVCodecID::AV_CODEC_ID_AAC && (*tmp).size > 7 {
                            let d = std::slice::from_raw_parts((*tmp).data, 2);
                            if d[0] == 0xff && d[1] & 0xf0 == 0xf0 {
                                let h = if d[1] & 1 == 0 { 9 } else { 7 };
                                (*tmp).data = (*tmp).data.add(h);
                                (*tmp).size -= h as c_int;
                            }
                        }
                        ff::av_packet_rescale_ts(tmp, itb, (*ost).time_base);
                        (*tmp).pos = -1;
                        let r = ff::av_interleaved_write_frame(o.ctx, tmp);
                        ff::av_packet_unref(tmp);
                        if r < 0 {
                            on_err(o.id, format!("error al escribir: {}", err_str(r)));
                            ok = false;
                            o.alive = false;
                        }
                    }
                }
                ff::av_packet_unref(pkt);
            }
            let (mut pkt, mut tmp) = (pkt, tmp);
            ff::av_packet_free(&mut pkt);
            ff::av_packet_free(&mut tmp);
        }
        for o in list {
            if o.alive && ff::av_write_trailer(o.ctx) < 0 {
                on_err(o.id, "no se pudo cerrar la salida".into());
                ok = false;
            }
            if (*(*o.ctx).oformat).flags & ff::AVFMT_NOFILE as c_int == 0 {
                ff::avio_closep(&mut (*o.ctx).pb);
            }
            ff::avformat_free_context(o.ctx);
        }
        if !ictx.is_null() {
            ff::avformat_close_input(&mut ictx);
        }
        let mut pb = pb;
        ff::av_freep(&mut (*pb).buffer as *mut *mut u8 as *mut c_void);
        ff::avio_context_free(&mut pb);
        drop(Box::from_raw(src));
        ok
    }
}

unsafe fn open_out(ictx: *mut ff::AVFormatContext, o: &RemuxOut) -> anyhow::Result<*mut ff::AVFormatContext> {
    unsafe {
        let (fmt, url) = (CString::new(o.format)?, CString::new(o.url.as_str())?);
        let mut ctx: *mut ff::AVFormatContext = ptr::null_mut();
        check(ff::avformat_alloc_output_context2(&mut ctx, ptr::null(), fmt.as_ptr(), url.as_ptr()), "formato de salida")?;
        let r = (|| -> anyhow::Result<()> {
            for i in 0..(*ictx).nb_streams as usize {
                let ist = *(*ictx).streams.add(i);
                let st = ff::avformat_new_stream(ctx, ptr::null());
                anyhow::ensure!(!st.is_null(), "sin memoria para la pista");
                check(ff::avcodec_parameters_copy((*st).codecpar, (*ist).codecpar), "parámetros")?;
                (*(*st).codecpar).codec_tag = 0;
                let par = (*st).codecpar;
                if (*par).codec_id == ff::AVCodecID::AV_CODEC_ID_AAC && (*par).extradata_size == 0 {
                    // AudioSpecificConfig: tipo de objeto, índice de frecuencia, canales
                    const RATES: [c_int; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
                    let obj = ((*par).profile.max(0) + 1) as u8;
                    let fi = RATES.iter().position(|&r| r == (*par).sample_rate).unwrap_or(3) as u8;
                    let ch = (*par).ch_layout.nb_channels.clamp(1, 7) as u8;
                    let asc = [(obj << 3) | (fi >> 1), ((fi & 1) << 7) | (ch << 3)];
                    let e = ff::av_mallocz(2 + ff::AV_INPUT_BUFFER_PADDING_SIZE as usize) as *mut u8;
                    anyhow::ensure!(!e.is_null(), "sin memoria");
                    ptr::copy_nonoverlapping(asc.as_ptr(), e, 2);
                    (*par).extradata = e;
                    (*par).extradata_size = 2;
                }
                (*st).time_base = (*ist).time_base;
            }
            // la salida empieza en 0 (el TS del codificador no)
            (*ctx).avoid_negative_ts = ff::AVFMT_AVOID_NEG_TS_MAKE_ZERO as c_int;
            let mut d = Dict(ptr::null_mut());
            for (k, v) in &o.opts {
                d.set(k, v);
            }
            if (*(*ctx).oformat).flags & ff::AVFMT_NOFILE as c_int == 0 {
                check(ff::avio_open2(&mut (*ctx).pb, url.as_ptr(), ff::AVIO_FLAG_WRITE as c_int, ptr::null(), &mut d.0), "no se pudo abrir")?;
            }
            check(ff::avformat_write_header(ctx, &mut d.0), "cabecera")?;
            Ok(())
        })();
        if let Err(e) = r {
            if !(*ctx).pb.is_null() {
                ff::avio_closep(&mut (*ctx).pb);
            }
            ff::avformat_free_context(ctx);
            return Err(e);
        }
        Ok(ctx)
    }
}

/// Escribe un vídeo de prueba (.ts) de `secs` segundos: barras que se mueven y un tono de 440 Hz.
/// Lo usa la autoprueba (sin ffmpeg.exe).
pub fn write_test_clip(path: &std::path::Path, secs: u32) -> anyhow::Result<()> {
    let s = Settings { width: 640, height: 360, fps: 30, video_bitrate: 1500, x264_preset: "ultrafast".into(), encoder: crate::config::Encoder::X264, ..Default::default() };
    let file = std::fs::File::create(path)?;
    let (stats, fin) = (Arc::new(Mutex::new(Stats::default())), Arc::new(AtomicBool::new(false)));
    let (enc, _) = LibEnc::new(&s, &crate::output::video_args_for(&s, "libx264"), Box::new(std::io::BufWriter::new(file)), stats, fin)?;
    let (w, h) = (640usize, 360usize);
    let mut frame = vec![128u8; w * h * 3 / 2];
    let mut k = 0u64;
    for i in 0..(secs * 30) as usize {
        for y in 0..h {
            for x in 0..w {
                frame[y * w + x] = (((x + i * 4) / 80 % 2) * 160 + 40) as u8;
            }
        }
        enc.video(&frame)?;
        // 1600 muestras por fotograma (48000 / 30)
        let mut a = Vec::with_capacity(1600 * 8);
        for _ in 0..1600 {
            let v = ((k as f64 * 440.0 * std::f64::consts::TAU / 48000.0).sin() * 0.3) as f32;
            a.extend_from_slice(&v.to_le_bytes());
            a.extend_from_slice(&v.to_le_bytes());
            k += 1;
        }
        enc.audio(&a)?;
    }
    drop(enc); // vacía los códecs y cierra el archivo
    Ok(())
}
