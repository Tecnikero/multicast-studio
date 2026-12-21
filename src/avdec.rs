//! Decodificación con las bibliotecas de FFmpeg (sin ffmpeg.exe): archivos de vídeo, el stinger y
//! las cámaras (DirectShow por libavdevice). Entrega fotogramas ya escalados en RGBA o YUVA 4:2:0
//! y, si se pide, el audio en f32 estéreo 48 kHz entrelazado (lo que espera el mezclador).

use ffmpeg_sys_next as ff;
use std::ffi::{CStr, CString, c_int};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutFmt {
    Rgba,
    /// Planos Y, U, V y A seguidos (2,5 bytes por píxel); la GPU lo convierte.
    Yuva420p,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    /// Escala exactamente al tamaño pedido.
    Stretch,
    /// Mantiene la proporción y rellena con transparente.
    Pad,
}

pub struct Opts<'a> {
    pub url: &'a str,
    /// Formato de entrada (p. ej. "dshow"); None = detectar
    pub format: Option<&'a str>,
    pub input_opts: Vec<(&'a str, String)>,
    /// Decodificador de vídeo forzado (p. ej. "libvpx-vp9" para el alfa de los webm)
    pub decoder: Option<&'a str>,
    pub width: u32,
    pub height: u32,
    pub out: OutFmt,
    pub fit: Fit,
    /// Al ritmo del vídeo (archivos); las cámaras ya van en tiempo real
    pub realtime: bool,
    pub looped: bool,
    pub threads: u32,
    /// Si devuelve false, el fotograma se decodifica (el reloj y el bucle siguen) pero no se
    /// convierte ni se entrega: nadie lo está mostrando.
    pub want: Option<&'a (dyn Fn() -> bool + Sync)>,
}

fn err_str(e: c_int) -> String {
    let mut b = [0i8; 128];
    unsafe { ff::av_strerror(e, b.as_mut_ptr(), b.len()) };
    unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned()
}

pub fn init() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        if !crate::libav::available() {
            return false;
        }
        unsafe { ff::avdevice_register_all() };
        true
    })
}

/// (ancho, alto, tiene audio) de un archivo.
pub fn probe(path: &str) -> Result<(u32, u32, bool), String> {
    if !init() {
        return Err("Faltan las bibliotecas de FFmpeg (reinstala MultiCast Studio)".into());
    }
    unsafe {
        let mut ctx = open_input(path, None, &[])?;
        let r = ff::avformat_find_stream_info(ctx, ptr::null_mut());
        let res = if r < 0 {
            Err(format!("No se pudo leer el archivo: {}", err_str(r)))
        } else {
            let v = ff::av_find_best_stream(ctx, ff::AVMediaType::AVMEDIA_TYPE_VIDEO, -1, -1, ptr::null_mut(), 0);
            let a = ff::av_find_best_stream(ctx, ff::AVMediaType::AVMEDIA_TYPE_AUDIO, -1, -1, ptr::null_mut(), 0);
            if v < 0 {
                Err("El archivo no tiene vídeo legible.".into())
            } else {
                let par = (**(*ctx).streams.add(v as usize)).codecpar;
                Ok(((*par).width as u32, (*par).height as u32, a >= 0))
            }
        };
        ff::avformat_close_input(&mut ctx);
        res
    }
}

/// Dispositivos de vídeo DirectShow (nombres).
pub fn list_dshow_video() -> Vec<String> {
    if !init() {
        return Vec::new();
    }
    unsafe {
        let fmt = ff::av_find_input_format(c"dshow".as_ptr());
        if fmt.is_null() {
            return Vec::new();
        }
        let mut list: *mut ff::AVDeviceInfoList = ptr::null_mut();
        if ff::avdevice_list_input_sources(fmt, ptr::null(), ptr::null_mut(), &mut list) < 0 || list.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for i in 0..(*list).nb_devices as usize {
            let d = *(*list).devices.add(i);
            let is_video = (0..(*d).nb_media_types as usize).any(|k| *(*d).media_types.add(k) == ff::AVMediaType::AVMEDIA_TYPE_VIDEO);
            if is_video && !(*d).device_description.is_null() {
                out.push(CStr::from_ptr((*d).device_description).to_string_lossy().into_owned());
            }
        }
        ff::avdevice_free_list_devices(&mut list);
        out
    }
}

unsafe fn open_input(url: &str, format: Option<&str>, opts: &[(&str, String)]) -> Result<*mut ff::AVFormatContext, String> {
    unsafe {
        let curl = CString::new(url).map_err(|_| "ruta no válida")?;
        let fmt = match format {
            Some(f) => {
                let cf = CString::new(f).unwrap();
                let p = ff::av_find_input_format(cf.as_ptr());
                if p.is_null() {
                    return Err(format!("este FFmpeg no incluye la entrada {f}"));
                }
                p
            }
            None => ptr::null(),
        };
        let mut d: *mut ff::AVDictionary = ptr::null_mut();
        for (k, v) in opts {
            let (k, v) = (CString::new(*k).unwrap(), CString::new(v.as_str()).unwrap());
            ff::av_dict_set(&mut d, k.as_ptr(), v.as_ptr(), 0);
        }
        let mut ctx: *mut ff::AVFormatContext = ptr::null_mut();
        let r = ff::avformat_open_input(&mut ctx, curl.as_ptr(), fmt, &mut d);
        ff::av_dict_free(&mut d);
        if r < 0 {
            return Err(err_str(r));
        }
        Ok(ctx)
    }
}

unsafe fn open_decoder(ctx: *mut ff::AVFormatContext, idx: c_int, forced: Option<&str>, threads: u32) -> Result<*mut ff::AVCodecContext, String> {
    unsafe {
        let par = (**(*ctx).streams.add(idx as usize)).codecpar;
        let mut codec = ptr::null();
        if let Some(n) = forced {
            let cn = CString::new(n).unwrap();
            codec = ff::avcodec_find_decoder_by_name(cn.as_ptr());
        }
        if codec.is_null() {
            codec = ff::avcodec_find_decoder((*par).codec_id);
        }
        if codec.is_null() {
            return Err("formato no compatible".into());
        }
        let mut c = ff::avcodec_alloc_context3(codec);
        ff::avcodec_parameters_to_context(c, par);
        (*c).thread_count = threads as c_int;
        (*c).pkt_timebase = (**(*ctx).streams.add(idx as usize)).time_base;
        let r = ff::avcodec_open2(c, codec, ptr::null_mut());
        if r < 0 {
            ff::avcodec_free_context(&mut c);
            return Err(err_str(r));
        }
        Ok(c)
    }
}

/// Lo que devuelve `run`: hubo fotogramas (y por qué terminó).
pub struct Ended {
    pub frames: u64,
    /// None = fin del archivo o parada pedida
    pub error: Option<String>,
}

/// Decodifica hasta el final (o hasta `stop`). `on_frame` recibe cada fotograma ya convertido;
/// `on_audio` (si hay pista de audio y se pasa) recibe f32 estéreo 48 kHz entrelazado.
/// Devuelve Err si no se pudo ni abrir.
pub fn run(o: &Opts, stop: &AtomicBool, on_frame: &mut dyn FnMut(Vec<u8>) -> bool, mut on_audio: Option<&mut dyn FnMut(&[f32])>) -> Result<Ended, String> {
    if !init() {
        return Err("Faltan las bibliotecas de FFmpeg (reinstala MultiCast Studio)".into());
    }
    unsafe {
        let mut ctx = open_input(o.url, o.format, &o.input_opts)?;
        let mut st = State { ctx, vdec: ptr::null_mut(), adec: ptr::null_mut(), sws: ptr::null_mut(), swr: ptr::null_mut(), frame: ff::av_frame_alloc(), pkt: ff::av_packet_alloc() };
        let r = (|| -> Result<Ended, String> {
            let r = ff::avformat_find_stream_info(ctx, ptr::null_mut());
            if r < 0 {
                return Err(err_str(r));
            }
            let vi = ff::av_find_best_stream(ctx, ff::AVMediaType::AVMEDIA_TYPE_VIDEO, -1, -1, ptr::null_mut(), 0);
            if vi < 0 {
                return Err("sin vídeo".into());
            }
            st.vdec = open_decoder(ctx, vi, o.decoder, o.threads)?;
            let ai = if on_audio.is_some() { ff::av_find_best_stream(ctx, ff::AVMediaType::AVMEDIA_TYPE_AUDIO, -1, -1, ptr::null_mut(), 0) } else { -1 };
            if ai >= 0 {
                match open_decoder(ctx, ai, None, 1) {
                    Ok(a) => st.adec = a,
                    Err(_) => on_audio = None,
                }
            }
            let vtb = (**(*ctx).streams.add(vi as usize)).time_base;
            let (w, h) = (o.width as usize, o.height as usize);
            let mut frames = 0u64;
            // reloj para el ritmo real: pts (s) del primer fotograma de cada vuelta -> instante
            let mut clock: Option<(f64, Instant)> = None;
            let mut loop_base = 0.0f64; // segundos acumulados de vueltas anteriores
            let mut last_pts = 0.0f64;
            let mut audio_buf: Vec<f32> = Vec::new();
            loop {
                if stop.load(Ordering::Acquire) {
                    return Ok(Ended { frames, error: None });
                }
                let r = ff::av_read_frame(ctx, st.pkt);
                if r < 0 {
                    if r == ff::AVERROR_EOF || ff::avio_feof((*ctx).pb) != 0 {
                        if o.looped && frames > 0 {
                            ff::av_seek_frame(ctx, -1, 0, ff::AVSEEK_FLAG_BACKWARD as c_int);
                            ff::avcodec_flush_buffers(st.vdec);
                            if !st.adec.is_null() {
                                ff::avcodec_flush_buffers(st.adec);
                            }
                            loop_base = last_pts + 1.0 / 30.0;
                            continue;
                        }
                        // vaciar el decodificador
                        ff::avcodec_send_packet(st.vdec, ptr::null());
                        while ff::avcodec_receive_frame(st.vdec, st.frame) >= 0 {
                            if let Some(buf) = st.convert(o, w, h) {
                                frames += 1;
                                if !on_frame(buf) {
                                    return Ok(Ended { frames, error: None });
                                }
                            }
                        }
                        return Ok(Ended { frames, error: None });
                    }
                    if r == ff::AVERROR(ff::EAGAIN) {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    return Ok(Ended { frames, error: Some(err_str(r)) });
                }
                let si = (*st.pkt).stream_index;
                if si == vi {
                    if ff::avcodec_send_packet(st.vdec, st.pkt) >= 0 {
                        while ff::avcodec_receive_frame(st.vdec, st.frame) >= 0 {
                            let ts = (*st.frame).best_effort_timestamp;
                            let pts = if ts == ff::AV_NOPTS_VALUE { last_pts + 1.0 / 30.0 - loop_base } else { ts as f64 * vtb.num as f64 / vtb.den as f64 };
                            let t = pts + loop_base;
                            last_pts = t;
                            if o.realtime {
                                let (t0, i0) = *clock.get_or_insert((t, Instant::now()));
                                let due = i0 + Duration::from_secs_f64((t - t0).max(0.0));
                                let now = Instant::now();
                                if due > now {
                                    std::thread::sleep((due - now).min(Duration::from_secs(1)));
                                } else if now - due > Duration::from_millis(500) {
                                    // muy atrasado (equipo lento): no acumular retraso
                                    clock = Some((t, now));
                                }
                            }
                            if !o.want.is_none_or(|f| f()) {
                                frames += 1;
                                continue;
                            }
                            if let Some(buf) = st.convert(o, w, h) {
                                frames += 1;
                                if !on_frame(buf) {
                                    return Ok(Ended { frames, error: None });
                                }
                            }
                        }
                    }
                } else if si == ai && !st.adec.is_null() {
                    if let Some(cb) = on_audio.as_mut()
                        && ff::avcodec_send_packet(st.adec, st.pkt) >= 0
                    {
                        while ff::avcodec_receive_frame(st.adec, st.frame) >= 0 {
                            if st.resample(&mut audio_buf) {
                                cb(&audio_buf);
                            }
                        }
                    }
                }
                ff::av_packet_unref(st.pkt);
            }
        })();
        drop(st);
        ctx = ptr::null_mut();
        let _ = ctx;
        r
    }
}

struct State {
    ctx: *mut ff::AVFormatContext,
    vdec: *mut ff::AVCodecContext,
    adec: *mut ff::AVCodecContext,
    sws: *mut ff::SwsContext,
    swr: *mut ff::SwrContext,
    frame: *mut ff::AVFrame,
    pkt: *mut ff::AVPacket,
}

impl State {
    /// Escala el fotograma decodificado al formato de salida.
    unsafe fn convert(&mut self, o: &Opts, w: usize, h: usize) -> Option<Vec<u8>> {
        unsafe {
            let f = self.frame;
            let (sw, sh) = ((*f).width, (*f).height);
            if sw <= 0 || sh <= 0 {
                return None;
            }
            // tamaño de la imagen dentro del lienzo
            let (dw, dh) = match o.fit {
                Fit::Stretch => (w, h),
                Fit::Pad => {
                    let k = (w as f64 / sw as f64).min(h as f64 / sh as f64);
                    (((sw as f64 * k) as usize).clamp(2, w) & !1, ((sh as f64 * k) as usize).clamp(2, h) & !1)
                }
            };
            let (dst_fmt, flags) = match o.out {
                OutFmt::Rgba => (ff::AVPixelFormat::AV_PIX_FMT_RGBA, 2),
                OutFmt::Yuva420p => (ff::AVPixelFormat::AV_PIX_FMT_YUVA420P, 1),
            };
            let src_fmt: ff::AVPixelFormat = std::mem::transmute((*f).format);
            self.sws = ff::sws_getCachedContext(self.sws, sw, sh, src_fmt, dw as c_int, dh as c_int, dst_fmt, flags, ptr::null_mut(), ptr::null_mut(), ptr::null());
            if self.sws.is_null() {
                return None;
            }
            match o.out {
                OutFmt::Rgba => {
                    let mut buf = crate::sources::take_buf(w * h * 4);
                    buf.resize(w * h * 4, 0);
                    let (ox, oy) = ((w - dw) / 2, (h - dh) / 2);
                    let dst = [buf.as_mut_ptr().add((oy * w + ox) * 4), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()];
                    let ls = [(w * 4) as c_int, 0, 0, 0];
                    ff::sws_scale(self.sws, (*f).data.as_ptr() as *const *const u8, (*f).linesize.as_ptr(), 0, sh, dst.as_ptr(), ls.as_ptr());
                    Some(buf)
                }
                OutFmt::Yuva420p => {
                    // planos seguidos sin relleno (lo que espera el compositor); Fit::Stretch
                    let (cw, ch) = (dw / 2, dh / 2);
                    let mut buf = crate::sources::take_buf(dw * dh * 2 + cw * ch * 2);
                    buf.resize(dw * dh * 2 + cw * ch * 2, 0);
                    let p = buf.as_mut_ptr();
                    let dst = [p, p.add(dw * dh), p.add(dw * dh + cw * ch), p.add(dw * dh + cw * ch * 2)];
                    let ls = [dw as c_int, cw as c_int, cw as c_int, dw as c_int];
                    // sin canal alfa en el origen: sws deja A sin tocar -> opaco
                    if !matches!(src_fmt, ff::AVPixelFormat::AV_PIX_FMT_YUVA420P) {
                        buf[dw * dh + cw * ch * 2..].fill(255);
                    }
                    let p = buf.as_mut_ptr();
                    let dst2 = [p, p.add(dw * dh), p.add(dw * dh + cw * ch), p.add(dw * dh + cw * ch * 2)];
                    let _ = dst;
                    ff::sws_scale(self.sws, (*f).data.as_ptr() as *const *const u8, (*f).linesize.as_ptr(), 0, sh, dst2.as_ptr(), ls.as_ptr());
                    Some(buf)
                }
            }
        }
    }

    /// Audio decodificado -> f32 estéreo 48 kHz entrelazado en `out`.
    unsafe fn resample(&mut self, out: &mut Vec<f32>) -> bool {
        unsafe {
            let f = self.frame;
            if self.swr.is_null() {
                let mut dst_layout: ff::AVChannelLayout = std::mem::zeroed();
                ff::av_channel_layout_default(&mut dst_layout, 2);
                let src_fmt: ff::AVSampleFormat = std::mem::transmute((*f).format);
                let r = ff::swr_alloc_set_opts2(&mut self.swr, &dst_layout, ff::AVSampleFormat::AV_SAMPLE_FMT_FLT, 48000, &(*f).ch_layout, src_fmt, (*f).sample_rate, 0, ptr::null_mut());
                ff::av_channel_layout_uninit(&mut dst_layout);
                if r < 0 || ff::swr_init(self.swr) < 0 {
                    ff::swr_free(&mut self.swr);
                    return false;
                }
            }
            let max = ff::swr_get_out_samples(self.swr, (*f).nb_samples).max(0) as usize + 256;
            out.resize(max * 2, 0.0);
            let mut dst = out.as_mut_ptr() as *mut u8;
            let n = ff::swr_convert(self.swr, &mut dst, max as c_int, (*f).extended_data as *mut *const u8, (*f).nb_samples);
            if n <= 0 {
                return false;
            }
            out.truncate(n as usize * 2);
            true
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            ff::sws_freeContext(self.sws);
            ff::swr_free(&mut self.swr);
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.pkt);
            ff::avcodec_free_context(&mut self.vdec);
            ff::avcodec_free_context(&mut self.adec);
            ff::avformat_close_input(&mut self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Genera un archivo de prueba con ffmpeg.exe (solo en pruebas; la app no lo usa).
    fn make(name: &str, args: &[&str]) -> String {
        let dir = std::env::temp_dir().join("mcs_avdec");
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join(name);
        let ok = std::process::Command::new("ffmpeg").args(["-hide_banner", "-loglevel", "error", "-y"]).args(args).arg(&out).status().map(|s| s.success()).unwrap_or(false);
        assert!(ok, "no se pudo generar {name}");
        out.to_string_lossy().into_owned()
    }

    #[test]
    #[ignore] // necesita las DLL en el PATH y ffmpeg.exe para generar los archivos
    fn media_with_audio_and_loop() {
        let f = make("v.mp4", &["-f", "lavfi", "-i", "testsrc=s=320x240:r=30:d=1", "-f", "lavfi", "-i", "sine=f=440:d=1", "-c:v", "libx264", "-c:a", "aac"]);
        assert_eq!(probe(&f).unwrap(), (320, 240, true));
        let stop = AtomicBool::new(false);
        let o = Opts { url: &f, format: None, input_opts: vec![], decoder: None, width: 160, height: 120, out: OutFmt::Rgba, fit: Fit::Stretch, realtime: true, looped: true, threads: 0, want: None };
        let (mut frames, mut samples) = (0u32, 0usize);
        let t0 = Instant::now();
        let mut on_frame = |b: Vec<u8>| {
            assert_eq!(b.len(), 160 * 120 * 4);
            frames += 1;
            frames < 45 // vuelta y media
        };
        let mut on_audio = |s: &[f32]| samples += s.len() / 2;
        let end = run(&o, &stop, &mut on_frame, Some(&mut on_audio)).unwrap();
        let el = t0.elapsed().as_secs_f32();
        println!("fotogramas {} muestras {samples} en {el:.2} s", end.frames);
        assert_eq!(end.frames, 45);
        assert!((1.3..2.2).contains(&el), "ritmo real: {el}");
        assert!(samples > 40000, "audio: {samples}");
    }

    #[test]
    #[ignore] // necesita las DLL en el PATH
    fn test_clip_roundtrip_without_ffmpeg_exe() {
        let f = std::env::temp_dir().join("mcs_avdec_clip.ts");
        crate::libav::write_test_clip(&f, 2).unwrap();
        let url = f.to_string_lossy().into_owned();
        assert_eq!(probe(&url).unwrap(), (640, 360, true));
        let stop = AtomicBool::new(false);
        let o = Opts { url: &url, format: None, input_opts: vec![], decoder: None, width: 320, height: 180, out: OutFmt::Rgba, fit: Fit::Stretch, realtime: false, looped: false, threads: 0, want: None };
        let mut samples = 0usize;
        let mut on_frame = |_b: Vec<u8>| true;
        let mut on_audio = |s: &[f32]| samples += s.len() / 2;
        let end = run(&o, &stop, &mut on_frame, Some(&mut on_audio)).unwrap();
        println!("fotogramas {} muestras {samples}", end.frames);
        assert!(end.frames >= 58, "{}", end.frames);
        assert!(samples > 90000, "{samples}");
    }

    #[test]
    #[ignore]
    fn webm_alpha_to_yuva() {
        let f = make("a.webm", &["-f", "lavfi", "-i", "color=c=red@0.5:s=64x64:r=30:d=0.5,format=yuva420p", "-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p"]);
        let stop = AtomicBool::new(false);
        let o = Opts { url: &f, format: None, input_opts: vec![], decoder: Some("libvpx-vp9"), width: 32, height: 32, out: OutFmt::Yuva420p, fit: Fit::Stretch, realtime: false, looped: false, threads: 2, want: None };
        let mut alpha = Vec::new();
        let mut on_frame = |b: Vec<u8>| {
            assert_eq!(b.len(), 32 * 32 * 5 / 2);
            alpha.push(b[32 * 32 * 3 / 2 + 100]);
            true
        };
        let end = run(&o, &stop, &mut on_frame, None).unwrap();
        println!("fotogramas {} alfa {:?}", end.frames, &alpha[..3]);
        assert!(end.frames >= 14);
        assert!(alpha.iter().all(|&a| (100..160).contains(&a)), "alfa {alpha:?}");
    }

    #[test]
    #[ignore]
    fn list_cameras_does_not_crash() {
        let cams = list_dshow_video();
        println!("cámaras: {cams:?}");
        // la primera que entregue imagen en 3 s
        for c in cams {
            let url = format!("video={c}");
            let stop = AtomicBool::new(false);
            let o = Opts { url: &url, format: Some("dshow"), input_opts: vec![("rtbufsize", "100M".into())], decoder: None, width: 320, height: 180, out: OutFmt::Rgba, fit: Fit::Pad, realtime: false, looped: false, threads: 0, want: None };
            let t0 = Instant::now();
            let mut n = 0;
            let mut on_frame = |b: Vec<u8>| {
                assert_eq!(b.len(), 320 * 180 * 4);
                n += 1;
                t0.elapsed().as_secs() < 3
            };
            let r = run(&o, &stop, &mut on_frame, None);
            println!("{c}: {:?}", r.map(|e| (e.frames, e.error)));
        }
    }
}
