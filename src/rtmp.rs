//! Cliente RTMP / RTMPS propio (sin FFmpeg) para emitir: una conexión por destino, con
//! reconexión automática. También convierte el MPEG-TS del codificador en paquetes FLV
//! (H.264 + AAC) que es lo que viaja por RTMP.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ paquetes de medios

/// Un fotograma de vídeo o bloque de audio listo para RTMP (timestamps en unidades de 90 kHz).
pub enum Media {
    Video {
        dts: i64,
        /// pts - dts en milisegundos
        cts: i32,
        key: bool,
        /// NAL con prefijo de longitud (formato AVCC), sin SPS/PPS/AUD
        data: Vec<u8>,
        /// AVCDecoderConfigurationRecord (en los fotogramas clave)
        config: Option<Arc<Vec<u8>>>,
    },
    Audio {
        dts: i64,
        /// AAC crudo (sin cabecera ADTS)
        data: Vec<u8>,
        /// AudioSpecificConfig
        asc: [u8; 2],
    },
}

impl Media {
    pub fn is_key(&self) -> bool {
        matches!(self, Media::Video { key: true, config: Some(_), .. })
    }
    pub fn len(&self) -> usize {
        match self {
            Media::Video { data, .. } | Media::Audio { data, .. } => data.len(),
        }
    }
}

// ------------------------------------------------------------------ MPEG-TS -> Media

/// Separa el MPEG-TS del codificador en fotogramas H.264 y bloques AAC.
#[derive(Default)]
pub struct TsDemux {
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video: Vec<u8>,
    audio: Vec<u8>,
    last_video_dts: Option<i64>,
    last_audio_dts: Option<i64>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    config: Option<Arc<Vec<u8>>>,
    rest: Vec<u8>,
}

impl TsDemux {
    pub fn push(&mut self, data: &[u8], out: &mut impl FnMut(Media)) {
        const P: usize = 188;
        let mut buf = std::mem::take(&mut self.rest);
        buf.extend_from_slice(data);
        let full = buf.len() / P * P;
        for off in (0..full).step_by(P) {
            self.packet(&buf[off..off + P], out);
        }
        self.rest = buf[full..].to_vec();
    }

    fn packet(&mut self, p: &[u8], out: &mut impl FnMut(Media)) {
        if p[0] != 0x47 {
            return;
        }
        let pid = (((p[1] & 0x1f) as u16) << 8) | p[2] as u16;
        let pusi = p[1] & 0x40 != 0;
        let afc = (p[3] >> 4) & 3;
        let mut i = 4;
        if afc & 2 != 0 {
            i += 1 + p[4] as usize;
        }
        if afc & 1 == 0 || i >= p.len() {
            return;
        }
        let payload = &p[i..];
        if pid == 0 {
            if pusi && let Some(s) = section(payload) {
                self.pmt_pid = parse_pat(s);
            }
            return;
        }
        if Some(pid) == self.pmt_pid {
            if pusi && let Some(s) = section(payload) {
                let (v, a) = parse_pmt(s);
                self.video_pid = v.or(self.video_pid);
                self.audio_pid = a.or(self.audio_pid);
            }
            return;
        }
        if Some(pid) == self.video_pid {
            if pusi && !self.video.is_empty() {
                let pes = std::mem::take(&mut self.video);
                self.video_pes(&pes, out);
            }
            if pusi || !self.video.is_empty() {
                self.video.extend_from_slice(payload);
            }
        } else if Some(pid) == self.audio_pid {
            if pusi && !self.audio.is_empty() {
                let pes = std::mem::take(&mut self.audio);
                self.audio_pes(&pes, out);
            }
            if pusi || !self.audio.is_empty() {
                self.audio.extend_from_slice(payload);
            }
        }
    }

    fn video_pes(&mut self, pes: &[u8], out: &mut impl FnMut(Media)) {
        let Some((pts, dts, es)) = parse_pes(pes) else { return };
        let dts = unwrap33(dts, self.last_video_dts);
        let pts = unwrap33(pts, Some(dts));
        self.last_video_dts = Some(dts);
        let mut data = Vec::with_capacity(es.len() + 16);
        let (mut key, mut new_sps, mut new_pps) = (false, None, None);
        for nal in nal_units(es) {
            if nal.is_empty() {
                continue;
            }
            match nal[0] & 0x1f {
                7 => new_sps = Some(nal),
                8 => new_pps = Some(nal),
                9 => {}
                t => {
                    if t == 5 {
                        key = true;
                    }
                    data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    data.extend_from_slice(nal);
                }
            }
        }
        if let (Some(s), Some(p)) = (new_sps, new_pps)
            && (s != self.sps.as_slice() || p != self.pps.as_slice())
        {
            self.sps = s.to_vec();
            self.pps = p.to_vec();
            self.config = Some(Arc::new(avc_config(s, p)));
        }
        if data.is_empty() {
            return;
        }
        let config = if key { self.config.clone() } else { None };
        out(Media::Video { dts, cts: ((pts - dts) / 90) as i32, key, data, config });
    }

    fn audio_pes(&mut self, pes: &[u8], out: &mut impl FnMut(Media)) {
        let Some((pts, _, mut es)) = parse_pes(pes) else { return };
        let mut dts = unwrap33(pts, self.last_audio_dts);
        self.last_audio_dts = Some(dts);
        // un PES puede llevar varios bloques ADTS
        while es.len() >= 7 && es[0] == 0xFF && es[1] & 0xF0 == 0xF0 {
            let hdr = if es[1] & 1 == 1 { 7 } else { 9 };
            let len = (((es[3] & 3) as usize) << 11) | ((es[4] as usize) << 3) | ((es[5] as usize) >> 5);
            if len <= hdr || len > es.len() {
                break;
            }
            let obj = (es[2] >> 6) + 1;
            let sf = (es[2] >> 2) & 0xF;
            let ch = ((es[2] & 1) << 2) | (es[3] >> 6);
            let asc = [(obj << 3) | (sf >> 1), ((sf & 1) << 7) | (ch << 3)];
            out(Media::Audio { dts, data: es[hdr..len].to_vec(), asc });
            let rate = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350].get(sf as usize).copied().unwrap_or(48000);
            dts += 1024 * 90000 / rate;
            es = &es[len..];
        }
    }
}

/// Ajusta el reloj de 33 bits del MPEG-TS cuando da la vuelta (cada ~26 h).
fn unwrap33(v: i64, prev: Option<i64>) -> i64 {
    const W: i64 = 1 << 33;
    let Some(prev) = prev else { return v };
    let mut v = v + prev.div_euclid(W) * W;
    if v - prev < -W / 2 {
        v += W;
    } else if v - prev > W / 2 {
        v -= W;
    }
    v
}

fn ts_time(b: &[u8]) -> i64 {
    (((b[0] as i64 >> 1) & 7) << 30) | ((b[1] as i64) << 22) | (((b[2] as i64) >> 1) << 15) | ((b[3] as i64) << 7) | ((b[4] as i64) >> 1)
}

/// (pts, dts, datos) de un PES.
fn parse_pes(p: &[u8]) -> Option<(i64, i64, &[u8])> {
    if p.len() < 9 || p[0..3] != [0, 0, 1] {
        return None;
    }
    let flags = p[7];
    let hl = p[8] as usize;
    let es = p.get(9 + hl..)?;
    if flags & 0x80 == 0 || p.len() < 14 {
        return None;
    }
    let pts = ts_time(&p[9..14]);
    let dts = if flags & 0x40 != 0 && p.len() >= 19 { ts_time(&p[14..19]) } else { pts };
    // longitud del PES (0 = sin límite, el vídeo)
    let len = ((p[4] as usize) << 8) | p[5] as usize;
    let es = if len > 0 { &es[..(6 + len).saturating_sub(9 + hl).min(es.len())] } else { es };
    Some((pts, dts, es))
}

/// NAL de un flujo H.264 Annex B (separadas por 00 00 01 / 00 00 00 01).
fn nal_units(es: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= es.len() {
        if es[i] == 0 && es[i + 1] == 0 && es[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut e = starts.get(n + 1).map(|x| x - 3).unwrap_or(es.len());
        while e > s && es[e - 1] == 0 {
            e -= 1; // ceros del siguiente código de inicio de 4 bytes
        }
        out.push(&es[s..e]);
    }
    out
}

fn avc_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut v = vec![1, sps.get(1).copied().unwrap_or(100), sps.get(2).copied().unwrap_or(0), sps.get(3).copied().unwrap_or(40), 0xFF, 0xE1];
    v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    v.extend_from_slice(sps);
    v.push(1);
    v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    v.extend_from_slice(pps);
    if matches!(sps.get(1), Some(100 | 110 | 122 | 144)) {
        // perfiles High: 4:2:0, 8 bits (lo que entrega el codificador)
        v.extend_from_slice(&[0xFC | 1, 0xF8, 0xF8, 0]);
    }
    v
}

fn section(payload: &[u8]) -> Option<&[u8]> {
    let ptr = *payload.first()? as usize;
    payload.get(1 + ptr..)
}

fn parse_pat(s: &[u8]) -> Option<u16> {
    if s.len() < 12 || s[0] != 0 {
        return None;
    }
    let len = (((s[1] & 0x0f) as usize) << 8) | s[2] as usize;
    let end = (3 + len).saturating_sub(4).min(s.len());
    let mut i = 8;
    while i + 4 <= end {
        let prog = ((s[i] as u16) << 8) | s[i + 1] as u16;
        if prog != 0 {
            return Some((((s[i + 2] & 0x1f) as u16) << 8) | s[i + 3] as u16);
        }
        i += 4;
    }
    None
}

/// (pid de vídeo H.264, pid de audio AAC)
fn parse_pmt(s: &[u8]) -> (Option<u16>, Option<u16>) {
    let (mut v, mut a) = (None, None);
    if s.len() < 12 || s[0] != 2 {
        return (v, a);
    }
    let len = (((s[1] & 0x0f) as usize) << 8) | s[2] as usize;
    let end = (3 + len).saturating_sub(4).min(s.len());
    let mut i = 12 + ((((s[10] & 0x0f) as usize) << 8) | s[11] as usize);
    while i + 5 <= end {
        let pid = (((s[i + 1] & 0x1f) as u16) << 8) | s[i + 2] as u16;
        match s[i] {
            0x1b => v = v.or(Some(pid)),
            0x0f => a = a.or(Some(pid)),
            _ => {}
        }
        i += 5 + ((((s[i + 3] & 0x0f) as usize) << 8) | s[i + 4] as usize);
    }
    (v, a)
}

// ------------------------------------------------------------------ AMF0

#[derive(Clone, Debug)]
pub enum Amf {
    Num(f64),
    Bool(bool),
    Str(String),
    Obj(Vec<(String, Amf)>),
    Null,
}

impl Amf {
    fn get(&self, key: &str) -> Option<&Amf> {
        match self {
            Amf::Obj(v) => v.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            Amf::Str(s) => Some(s),
            _ => None,
        }
    }
}

fn amf_str_raw(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn amf_write(out: &mut Vec<u8>, v: &Amf) {
    match v {
        Amf::Num(n) => {
            out.push(0);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Amf::Bool(b) => out.extend_from_slice(&[1, *b as u8]),
        Amf::Str(s) => {
            out.push(2);
            amf_str_raw(out, s);
        }
        Amf::Obj(props) => {
            out.push(3);
            for (k, v) in props {
                amf_str_raw(out, k);
                amf_write(out, v);
            }
            out.extend_from_slice(&[0, 0, 9]);
        }
        Amf::Null => out.push(5),
    }
}

fn amf_read(b: &[u8], i: &mut usize) -> Option<Amf> {
    let t = *b.get(*i)?;
    *i += 1;
    let rd_str = |b: &[u8], i: &mut usize| -> Option<String> {
        let l = u16::from_be_bytes([*b.get(*i)?, *b.get(*i + 1)?]) as usize;
        let s = String::from_utf8_lossy(b.get(*i + 2..*i + 2 + l)?).into_owned();
        *i += 2 + l;
        Some(s)
    };
    let props = |b: &[u8], i: &mut usize| -> Option<Vec<(String, Amf)>> {
        let mut v = Vec::new();
        loop {
            if b.get(*i..*i + 3)? == [0, 0, 9] {
                *i += 3;
                return Some(v);
            }
            let k = rd_str(b, i)?;
            let val = amf_read(b, i)?;
            v.push((k, val));
        }
    };
    Some(match t {
        0 => {
            let n = f64::from_be_bytes(b.get(*i..*i + 8)?.try_into().ok()?);
            *i += 8;
            Amf::Num(n)
        }
        1 => {
            let v = *b.get(*i)? != 0;
            *i += 1;
            Amf::Bool(v)
        }
        2 => Amf::Str(rd_str(b, i)?),
        3 => Amf::Obj(props(b, i)?),
        5 | 6 => Amf::Null,
        8 => {
            *i += 4;
            Amf::Obj(props(b, i)?)
        }
        0x0a => {
            let n = u32::from_be_bytes(b.get(*i..*i + 4)?.try_into().ok()?) as usize;
            *i += 4;
            for _ in 0..n {
                amf_read(b, i)?;
            }
            Amf::Null
        }
        _ => return None,
    })
}

// ------------------------------------------------------------------ conexión

enum Net {
    Plain(TcpStream),
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Net {
    fn tcp(&self) -> &TcpStream {
        match self {
            Net::Plain(s) => s,
            Net::Tls(s) => s.get_ref(),
        }
    }
}

impl Read for Net {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Net::Plain(s) => s.read(b),
            Net::Tls(s) => s.read(b),
        }
    }
}

impl Write for Net {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        match self {
            Net::Plain(s) => s.write(b),
            Net::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Net::Plain(s) => s.flush(),
            Net::Tls(s) => s.flush(),
        }
    }
}

/// Partes de una dirección RTMP.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub app: String,
    pub tc_url: String,
    pub name: String,
}

/// `server` = rtmp[s]://host[:puerto]/app[/...] ; `key` = nombre de la emisión.
/// Si no hay clave, la última parte de la ruta del servidor es la clave.
pub fn parse_target(server: &str, key: &str) -> Result<Target, String> {
    let server = server.trim().trim_end_matches('/');
    let (scheme, rest) = server.split_once("://").ok_or("la dirección del servidor no empieza por rtmp:// o rtmps://")?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "rtmp" => false,
        "rtmps" => true,
        _ => return Err(format!("protocolo «{scheme}» no admitido (usa rtmp:// o rtmps://)")),
    };
    let (hostport, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.contains(']') || h.ends_with(']') => (h.to_string(), p.parse::<u16>().map_err(|_| format!("puerto no válido: {p}"))?),
        _ => (hostport.to_string(), if tls { 443 } else { 1935 }),
    };
    anyhow_check(!host.is_empty(), "falta el servidor")?;
    let key = key.trim();
    let (app, name) = if key.is_empty() {
        let (a, n) = path.rsplit_once('/').unwrap_or(("", path));
        (a.to_string(), n.to_string())
    } else {
        (path.to_string(), key.to_string())
    };
    anyhow_check(!name.is_empty(), "falta la clave de transmisión")?;
    let tc_url = format!("{scheme}://{hostport}/{app}");
    Ok(Target { tls, host, port, app, tc_url, name })
}

fn anyhow_check(ok: bool, msg: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(msg.to_string()) }
}

#[derive(Clone, Default)]
struct InChunk {
    ts: u32,
    len: usize,
    ty: u8,
    msid: u32,
    ext: bool,
    buf: Vec<u8>,
}

/// Mensaje recibido del servidor.
struct Msg {
    ty: u8,
    data: Vec<u8>,
}

pub struct Conn {
    net: Net,
    out_chunk: usize,
    in_chunk: usize,
    inbuf: Vec<u8>,
    chunks: std::collections::HashMap<u32, InChunk>,
    stream_id: u32,
    name: String,
    pub sent: u64,
}

const CMD_CS: u32 = 3;
const AUDIO_CS: u32 = 4;
const DATA_CS: u32 = 5;
const VIDEO_CS: u32 = 6;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Tamaño del búfer de envío (o de recepción) del socket.
pub(crate) fn set_sock_buf(s: &impl std::os::windows::io::AsRawSocket, bytes: usize, receive: bool) {
    use windows::Win32::Networking::WinSock::{SO_RCVBUF, SO_SNDBUF, SOCKET, SOL_SOCKET, setsockopt};
    let v = (bytes as i32).to_ne_bytes();
    unsafe {
        setsockopt(SOCKET(s.as_raw_socket() as usize), SOL_SOCKET, if receive { SO_RCVBUF } else { SO_SNDBUF }, Some(&v));
    }
}

fn io_err(e: std::io::Error, what: &str) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        TimedOut | WouldBlock => format!("{what}: el servidor no responde (tiempo de espera agotado)"),
        ConnectionReset | ConnectionAborted | UnexpectedEof | BrokenPipe => format!("{what}: el servidor cerró la conexión"),
        _ => format!("{what}: {e}"),
    }
}

impl Conn {
    /// Conecta, hace el saludo RTMP y empieza a publicar. Devuelve un error legible.
    /// `kbps` = tasa total de la emisión (para el tamaño del búfer de envío).
    pub fn publish(t: &Target, kbps: u32) -> Result<Conn, String> {
        let addrs: Vec<_> = (t.host.as_str(), t.port).to_socket_addrs().map_err(|e| format!("no se encontró el servidor {} ({e}); ¿hay internet?", t.host))?.collect();
        let mut last = String::from("sin direcciones");
        let mut tcp = None;
        for a in addrs {
            match TcpStream::connect_timeout(&a, IO_TIMEOUT) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last = e.to_string(),
            }
        }
        let tcp = tcp.ok_or_else(|| format!("no se pudo conectar con {}:{} ({last})", t.host, t.port))?;
        let _ = tcp.set_nodelay(true);
        // búfer de envío de ~0,5 s de emisión: sin esto Windows lo agranda solo hasta varios MB
        // y, si la subida no da abasto, el retraso se esconde ahí y crece sin aviso
        set_sock_buf(&tcp, (kbps as usize * 1000 / 8 / 2).clamp(32 * 1024, 1024 * 1024), false);
        let _ = tcp.set_read_timeout(Some(IO_TIMEOUT));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(15)));
        let net = if t.tls {
            let mut b = native_tls::TlsConnector::builder();
            // solo en las pruebas: servidor local con certificado autofirmado
            if cfg!(test) && t.host == "localhost" {
                b.danger_accept_invalid_certs(true);
            }
            let cx = b.build().map_err(|e| format!("TLS: {e}"))?;
            Net::Tls(Box::new(cx.connect(&t.host, tcp).map_err(|e| format!("falló la conexión segura (TLS) con {}: {e}", t.host))?))
        } else {
            Net::Plain(tcp)
        };
        let mut c = Conn { net, out_chunk: 128, in_chunk: 128, inbuf: Vec::new(), chunks: Default::default(), stream_id: 0, name: t.name.clone(), sent: 0 };
        c.handshake()?;
        // tamaño de bloque grande: menos cabeceras
        c.send(2, 1, 0, 0, &4096u32.to_be_bytes())?;
        c.out_chunk = 4096;
        c.command(
            CMD_CS,
            0,
            &[
                Amf::Str("connect".into()),
                Amf::Num(1.0),
                Amf::Obj(vec![
                    ("app".into(), Amf::Str(t.app.clone())),
                    ("type".into(), Amf::Str("nonprivate".into())),
                    ("flashVer".into(), Amf::Str("FMLE/3.0 (compatible; FMSc/1.0)".into())),
                    ("swfUrl".into(), Amf::Str(t.tc_url.clone())),
                    ("tcUrl".into(), Amf::Str(t.tc_url.clone())),
                ]),
            ],
        )?;
        c.wait_result(1, "conectar")?;
        c.command(CMD_CS, 0, &[Amf::Str("releaseStream".into()), Amf::Num(2.0), Amf::Null, Amf::Str(t.name.clone())])?;
        c.command(CMD_CS, 0, &[Amf::Str("FCPublish".into()), Amf::Num(3.0), Amf::Null, Amf::Str(t.name.clone())])?;
        c.command(CMD_CS, 0, &[Amf::Str("createStream".into()), Amf::Num(4.0), Amf::Null])?;
        let r = c.wait_result(4, "crear la emisión")?;
        c.stream_id = r.iter().find_map(|v| if let Amf::Num(n) = v { Some(*n as u32) } else { None }).unwrap_or(1);
        c.command(8, c.stream_id, &[Amf::Str("publish".into()), Amf::Num(5.0), Amf::Null, Amf::Str(t.name.clone()), Amf::Str("live".into())])?;
        c.wait_publish()?;
        let _ = c.net.tcp().set_read_timeout(Some(IO_TIMEOUT));
        Ok(c)
    }

    fn handshake(&mut self) -> Result<(), String> {
        let mut c01 = vec![0u8; 1537];
        c01[0] = 3;
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7);
        let mut x = seed | 1;
        for b in c01[9..].iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        self.net.write_all(&c01).map_err(|e| io_err(e, "saludo RTMP"))?;
        let mut s01 = vec![0u8; 1537];
        self.net.read_exact(&mut s01).map_err(|e| io_err(e, "saludo RTMP"))?;
        if s01[0] != 3 {
            return Err(format!("el servidor no habla RTMP (versión {})", s01[0]));
        }
        self.net.write_all(&s01[1..]).map_err(|e| io_err(e, "saludo RTMP"))?;
        let mut s2 = vec![0u8; 1536];
        self.net.read_exact(&mut s2).map_err(|e| io_err(e, "saludo RTMP"))?;
        Ok(())
    }

    /// Envía un mensaje partido en bloques (siempre con cabecera completa: tipo 0).
    fn send(&mut self, cs: u32, ty: u8, ts: u32, msid: u32, payload: &[u8]) -> Result<(), String> {
        let mut out = Vec::with_capacity(payload.len() + 16 + payload.len() / self.out_chunk * 5);
        let ext = ts >= 0xFF_FFFF;
        let t3 = if ext { 0xFF_FFFF } else { ts };
        out.push(cs as u8);
        out.extend_from_slice(&t3.to_be_bytes()[1..]);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
        out.push(ty);
        out.extend_from_slice(&msid.to_le_bytes());
        if ext {
            out.extend_from_slice(&ts.to_be_bytes());
        }
        for (n, part) in payload.chunks(self.out_chunk).enumerate() {
            if n > 0 {
                out.push(0xC0 | cs as u8);
                if ext {
                    out.extend_from_slice(&ts.to_be_bytes());
                }
            }
            out.extend_from_slice(part);
        }
        self.net.write_all(&out).map_err(|e| io_err(e, "envío"))?;
        self.sent += out.len() as u64;
        Ok(())
    }

    fn command(&mut self, cs: u32, msid: u32, vals: &[Amf]) -> Result<(), String> {
        let mut p = Vec::new();
        for v in vals {
            amf_write(&mut p, v);
        }
        self.send(cs, 20, 0, msid, &p)
    }

    /// Lee del socket (bloqueante, con el tiempo de espera puesto) y procesa los mensajes completos.
    fn read_some(&mut self) -> Result<Vec<Msg>, String> {
        let mut b = [0u8; 8192];
        let n = self.net.read(&mut b).map_err(|e| io_err(e, "recepción"))?;
        if n == 0 {
            return Err("el servidor cerró la conexión".into());
        }
        self.inbuf.extend_from_slice(&b[..n]);
        let mut msgs = Vec::new();
        while let Some(m) = self.parse_chunk()? {
            if let Some(m) = m {
                self.control(&m)?;
                msgs.push(m);
            }
        }
        Ok(msgs)
    }

    /// Un bloque del búfer de entrada. None = faltan bytes; Some(None) = bloque sin mensaje completo.
    fn parse_chunk(&mut self) -> Result<Option<Option<Msg>>, String> {
        let b = &self.inbuf;
        if b.is_empty() {
            return Ok(None);
        }
        let fmt = b[0] >> 6;
        let (cs, mut i) = match b[0] & 0x3f {
            0 if b.len() >= 2 => (64 + b[1] as u32, 2),
            1 if b.len() >= 3 => (64 + b[1] as u32 + 256 * b[2] as u32, 3),
            0 | 1 => return Ok(None),
            x => (x as u32, 1),
        };
        let hl = [11, 7, 3, 0][fmt as usize];
        if b.len() < i + hl {
            return Ok(None);
        }
        let mut st = self.chunks.get(&cs).cloned().unwrap_or_default();
        let h = &b[i..i + hl];
        let u24 = |x: &[u8]| ((x[0] as u32) << 16) | ((x[1] as u32) << 8) | x[2] as u32;
        if fmt <= 2 {
            let t = u24(&h[0..3]);
            st.ext = t == 0xFF_FFFF;
            if !st.ext {
                st.ts = if fmt == 0 { t } else { st.ts.wrapping_add(t) };
            }
        }
        if fmt <= 1 {
            st.len = u24(&h[3..6]) as usize;
            st.ty = h[6];
        }
        if fmt == 0 {
            st.msid = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
        }
        i += hl;
        if st.ext {
            if b.len() < i + 4 {
                return Ok(None);
            }
            i += 4;
        }
        if fmt != 3 && !st.buf.is_empty() {
            st.buf.clear();
        }
        let want = (st.len - st.buf.len().min(st.len)).min(self.in_chunk);
        if b.len() < i + want {
            return Ok(None);
        }
        st.buf.extend_from_slice(&b[i..i + want]);
        i += want;
        let msg = if st.buf.len() >= st.len {
            Some(Msg { ty: st.ty, data: std::mem::take(&mut st.buf) })
        } else {
            None
        };
        self.chunks.insert(cs, st);
        self.inbuf.drain(..i);
        Ok(Some(msg))
    }

    /// Mensajes de control del protocolo.
    fn control(&mut self, m: &Msg) -> Result<(), String> {
        match m.ty {
            1 if m.data.len() >= 4 => self.in_chunk = (u32::from_be_bytes(m.data[..4].try_into().unwrap()) & 0x7FFF_FFFF).max(1) as usize,
            4 if m.data.len() >= 6 && m.data[0..2] == [0, 6] => {
                // ping del servidor -> respuesta
                let mut r = vec![0, 7];
                r.extend_from_slice(&m.data[2..6]);
                self.send(2, 4, 0, 0, &r)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn wait_result(&mut self, txn: u32, what: &str) -> Result<Vec<Amf>, String> {
        let deadline = Instant::now() + IO_TIMEOUT;
        while Instant::now() < deadline {
            for m in self.read_some().map_err(|e| format!("al {what}: {e}"))? {
                if m.ty != 20 {
                    continue;
                }
                let v = decode_all(&m.data);
                let name = v.first().and_then(Amf::str).unwrap_or("");
                let id = matches!(v.get(1), Some(Amf::Num(n)) if *n as u32 == txn);
                if name == "_result" && id {
                    return Ok(v[2..].to_vec());
                }
                if name == "_error" && id {
                    return Err(format!("el servidor rechazó {what}: {}", describe(&v)));
                }
            }
        }
        Err(format!("al {what}: el servidor no respondió"))
    }

    fn wait_publish(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + IO_TIMEOUT;
        while Instant::now() < deadline {
            let msgs = self.read_some().map_err(|e| {
                if e.contains("cerró") { "el servidor cerró la conexión al publicar (¿clave de transmisión incorrecta o ya hay otra emisión con esa clave?)".to_string() } else { format!("al publicar: {e}") }
            })?;
            for m in msgs {
                if m.ty != 20 {
                    continue;
                }
                let v = decode_all(&m.data);
                if v.first().and_then(Amf::str) == Some("onStatus") {
                    let code = v.iter().find_map(|x| x.get("code").and_then(Amf::str)).unwrap_or("").to_string();
                    if code == "NetStream.Publish.Start" {
                        return Ok(());
                    }
                    if code.contains("Error") || code.contains("Bad") || code.contains("Fail") || code.contains("Rejected") {
                        return Err(format!("el servidor rechazó la emisión: {}", describe(&v)));
                    }
                } else if v.first().and_then(Amf::str) == Some("_error") {
                    return Err(format!("el servidor rechazó la emisión: {}", describe(&v)));
                }
            }
        }
        Err("el servidor no confirmó la emisión".into())
    }

    /// Atiende lo que mande el servidor durante la emisión (pings, avisos) sin bloquear.
    pub fn poll(&mut self) -> Result<(), String> {
        let tcp = self.net.tcp();
        let _ = tcp.set_nonblocking(true);
        let mut probe = [0u8; 1];
        let r = tcp.peek(&mut probe);
        let _ = tcp.set_nonblocking(false);
        match r {
            Ok(0) => Err("el servidor cerró la conexión".into()),
            Ok(_) => {
                for m in self.read_some()? {
                    if m.ty == 20 {
                        let v = decode_all(&m.data);
                        let code = v.iter().find_map(|x| x.get("code").and_then(Amf::str)).unwrap_or("");
                        if code.contains("Error") || code.contains("Failed") || code.contains("UnpublishNotify") {
                            return Err(format!("el servidor terminó la emisión: {}", describe(&v)));
                        }
                    }
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(io_err(e, "conexión")),
        }
    }

    pub fn metadata(&mut self, w: u32, h: u32, fps: u32, vkbps: u32, akbps: u32) -> Result<(), String> {
        let mut p = Vec::new();
        amf_write(&mut p, &Amf::Str("@setDataFrame".into()));
        amf_write(&mut p, &Amf::Str("onMetaData".into()));
        let props: Vec<(&str, Amf)> = vec![
            ("duration", Amf::Num(0.0)),
            ("width", Amf::Num(w as f64)),
            ("height", Amf::Num(h as f64)),
            ("videodatarate", Amf::Num(vkbps as f64)),
            ("framerate", Amf::Num(fps as f64)),
            ("videocodecid", Amf::Num(7.0)),
            ("audiodatarate", Amf::Num(akbps as f64)),
            ("audiosamplerate", Amf::Num(48000.0)),
            ("audiosamplesize", Amf::Num(16.0)),
            ("audiochannels", Amf::Num(2.0)),
            ("stereo", Amf::Bool(true)),
            ("audiocodecid", Amf::Num(10.0)),
            ("encoder", Amf::Str(format!("MultiCast Studio {}", env!("CARGO_PKG_VERSION")))),
        ];
        // ECMA array
        p.push(8);
        p.extend_from_slice(&(props.len() as u32).to_be_bytes());
        for (k, v) in props {
            amf_str_raw(&mut p, k);
            amf_write(&mut p, &v);
        }
        p.extend_from_slice(&[0, 0, 9]);
        self.send(DATA_CS, 18, 0, self.stream_id, &p)
    }

    pub fn video_config(&mut self, config: &[u8]) -> Result<(), String> {
        let mut p = vec![0x17, 0, 0, 0, 0];
        p.extend_from_slice(config);
        self.send(VIDEO_CS, 9, 0, self.stream_id, &p)
    }

    pub fn audio_config(&mut self, asc: [u8; 2]) -> Result<(), String> {
        self.send(AUDIO_CS, 8, 0, self.stream_id, &[0xAF, 0, asc[0], asc[1]])
    }

    pub fn video(&mut self, ts: u32, cts: i32, key: bool, data: &[u8]) -> Result<(), String> {
        let mut p = Vec::with_capacity(data.len() + 5);
        p.push(if key { 0x17 } else { 0x27 });
        p.push(1);
        p.extend_from_slice(&cts.to_be_bytes()[1..]);
        p.extend_from_slice(data);
        self.send(VIDEO_CS, 9, ts, self.stream_id, &p)
    }

    pub fn audio(&mut self, ts: u32, data: &[u8]) -> Result<(), String> {
        let mut p = Vec::with_capacity(data.len() + 2);
        p.extend_from_slice(&[0xAF, 1]);
        p.extend_from_slice(data);
        self.send(AUDIO_CS, 8, ts, self.stream_id, &p)
    }

    /// Cierre ordenado (el servidor da la emisión por terminada al momento).
    pub fn close(mut self) {
        let _ = self.net.tcp().set_write_timeout(Some(Duration::from_secs(2)));
        let name = self.name.clone();
        let _ = self.command(CMD_CS, 0, &[Amf::Str("FCUnpublish".into()), Amf::Num(6.0), Amf::Null, Amf::Str(name)]);
        let sid = self.stream_id;
        let _ = self.command(CMD_CS, 0, &[Amf::Str("deleteStream".into()), Amf::Num(7.0), Amf::Null, Amf::Num(sid as f64)]);
        if let Net::Tls(s) = &mut self.net {
            let _ = s.shutdown();
        }
        let _ = self.net.tcp().shutdown(std::net::Shutdown::Both);
    }
}

fn decode_all(b: &[u8]) -> Vec<Amf> {
    let mut i = 0;
    let mut v = Vec::new();
    while i < b.len() {
        match amf_read(b, &mut i) {
            Some(x) => v.push(x),
            None => break,
        }
    }
    v
}

/// Texto del error que manda el servidor (code + description).
fn describe(v: &[Amf]) -> String {
    let code = v.iter().find_map(|x| x.get("code").and_then(Amf::str)).unwrap_or("");
    let desc = v.iter().find_map(|x| x.get("description").and_then(Amf::str)).unwrap_or("");
    match (code.is_empty(), desc.is_empty()) {
        (true, true) => "sin detalles".into(),
        (false, true) => code.into(),
        (true, false) => desc.into(),
        _ => format!("{code} ({desc})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let t = parse_target("rtmps://fa723fc1b171.global-contribute.live-video.net/app", "sk_x").unwrap();
        assert_eq!((t.tls, t.port, t.app.as_str(), t.name.as_str()), (true, 443, "app", "sk_x"));
        assert_eq!(t.tc_url, "rtmps://fa723fc1b171.global-contribute.live-video.net/app");
        let t = parse_target("rtmp://a.rtmp.youtube.com/live2/", "k").unwrap();
        assert_eq!((t.tls, t.port, t.host.as_str(), t.app.as_str()), (false, 1935, "a.rtmp.youtube.com", "live2"));
        let t = parse_target("rtmps://live-api-s.facebook.com:443/rtmp", "FB-1?s_bl=1").unwrap();
        assert_eq!((t.port, t.app.as_str(), t.name.as_str()), (443, "rtmp", "FB-1?s_bl=1"));
        let t = parse_target("rtmp://127.0.0.1:1935/live/clave", "").unwrap();
        assert_eq!((t.app.as_str(), t.name.as_str()), ("live", "clave"));
        assert!(parse_target("srt://x", "k").is_err());
    }

    #[test]
    fn amf_roundtrip() {
        let mut b = Vec::new();
        let v = [Amf::Str("_result".into()), Amf::Num(1.0), Amf::Null, Amf::Obj(vec![("code".into(), Amf::Str("NetStream.Publish.Start".into())), ("ok".into(), Amf::Bool(true))])];
        for x in &v {
            amf_write(&mut b, x);
        }
        let d = decode_all(&b);
        assert_eq!(d.len(), 4);
        assert_eq!(d[3].get("code").and_then(Amf::str), Some("NetStream.Publish.Start"));
    }

    #[test]
    fn nals_and_wrap() {
        let es = [0, 0, 0, 1, 9, 0xF0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4, 5];
        let n = nal_units(&es);
        assert_eq!(n, vec![&[9u8, 0xF0][..], &[0x67, 1, 2], &[0x68, 3], &[0x65, 4, 5]]);
        let w = 1i64 << 33;
        assert_eq!(unwrap33(5, Some(w - 10)), w + 5);
        assert_eq!(unwrap33(w - 10, Some(w + 5)), w - 10);
    }
}
