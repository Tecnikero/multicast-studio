//! Chat de TikTok LIVE (solo lectura), por el websocket que usa la web (protobuf, sin firmas).
//! Es una interfaz no documentada: puede cambiar sin aviso.

use crate::chat::{ChatEvent, ChatMsg, ChatState, EventKind, Notify, Platform};
use parking_lot::Mutex;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tungstenite::Message;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

// ------------------------------------------------------------------ protobuf mínimo

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}
fn put_uint(out: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(out, (field as u64) << 3);
    put_varint(out, v);
}
fn put_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    put_varint(out, ((field as u64) << 3) | 2);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

#[derive(Clone, Copy)]
enum Val<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

fn get_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let x = *b.get(*i)?;
        *i += 1;
        v |= ((x & 0x7f) as u64) << shift;
        if x & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Campos de un mensaje protobuf (número, valor). Los de 32/64 bits fijos se saltan.
fn fields(b: &[u8]) -> Vec<(u32, Val<'_>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(key) = get_varint(b, &mut i) else { break };
        let (num, wt) = ((key >> 3) as u32, key & 7);
        match wt {
            0 => match get_varint(b, &mut i) {
                Some(v) => out.push((num, Val::Int(v))),
                None => break,
            },
            2 => {
                let Some(len) = get_varint(b, &mut i) else { break };
                let end = i.saturating_add(len as usize);
                if end > b.len() {
                    break;
                }
                out.push((num, Val::Bytes(&b[i..end])));
                i = end;
            }
            1 => i += 8,
            5 => i += 4,
            _ => break,
        }
    }
    out
}

fn f_bytes<'a>(f: &[(u32, Val<'a>)], n: u32) -> Option<&'a [u8]> {
    f.iter().find_map(|(k, v)| match v {
        Val::Bytes(b) if *k == n => Some(*b),
        _ => None,
    })
}
fn f_str(f: &[(u32, Val<'_>)], n: u32) -> String {
    f_bytes(f, n).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default()
}
fn f_int(f: &[(u32, Val<'_>)], n: u32) -> u64 {
    f.iter()
        .find_map(|(k, v)| match v {
            Val::Int(x) if *k == n => Some(*x),
            _ => None,
        })
        .unwrap_or(0)
}

/// PushFrame: log_id=2, payload_encoding=6, payload_type=7, payload=8.
fn push_frame(log_id: u64, kind: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if log_id != 0 {
        put_uint(&mut out, 2, log_id);
    }
    put_bytes(&mut out, 6, b"pb");
    put_bytes(&mut out, 7, kind.as_bytes());
    put_bytes(&mut out, 8, payload);
    out
}

// ------------------------------------------------------------------ HTTP

fn agent(redirects: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(if redirects { 5 } else { 0 })
        .http_status_as_error(false)
        .build()
        .into()
}

/// (room_id) del directo actual; error si no existe o no está en directo.
fn room_id(user: &str) -> Result<u64, String> {
    let url = format!(
        "https://www.tiktok.com/api-live/user/room?aid=1988&app_name=tiktok_web&device_platform=web_pc&app_language=es&browser_language=es-ES&region=ES&user_is_login=false&uniqueId={user}&sourceType=54&staleTime=600000"
    );
    let mut r = agent(true).get(&url).header("User-Agent", UA).header("Referer", "https://www.tiktok.com/").call().map_err(|e| format!("TikTok no responde: {e}"))?;
    if matches!(r.status().as_u16(), 403 | 429) {
        return Err("TikTok bloqueó la consulta, se reintentará".into());
    }
    let body = r.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| "TikTok bloqueó la consulta, se reintentará".to_string())?;
    match v["statusCode"].as_i64() {
        Some(0) => {}
        Some(19881007) => return Err("usuario de TikTok no encontrado".into()),
        _ => return Err(format!("TikTok respondió con un error ({})", v["statusCode"])),
    }
    let rid = v["data"]["user"]["roomId"].as_str().unwrap_or("0").parse::<u64>().unwrap_or(0);
    let status = v["data"]["liveRoom"]["status"].as_i64().or(v["data"]["user"]["status"].as_i64()).unwrap_or(0);
    if rid == 0 || status != 2 {
        return Err("el usuario no está en directo ahora".into());
    }
    Ok(rid)
}

/// Cookie `ttwid` anónima (TikTok no siempre la da a la primera).
fn ttwid() -> Result<String, String> {
    let a = agent(false);
    for _ in 0..8 {
        if let Ok(r) = a.get("https://www.tiktok.com/").header("User-Agent", UA).call() {
            for h in r.headers().get_all("set-cookie") {
                if let Ok(s) = h.to_str()
                    && let Some(rest) = s.strip_prefix("ttwid=")
                {
                    return Ok(rest.split(';').next().unwrap_or_default().to_string());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(750));
    }
    Err("TikTok no dio la cookie de sesión anónima".into())
}

// ------------------------------------------------------------------ mensajes

fn user_name(b: Option<&[u8]>) -> String {
    let f = fields(b.unwrap_or_default());
    let nick = f_str(&f, 3);
    if nick.trim().is_empty() { f_str(&f, 38) } else { nick }
}

fn handle(method: &str, payload: &[u8]) -> (Option<ChatMsg>, Option<ChatEvent>) {
    let f = fields(payload);
    match method {
        "WebcastChatMessage" => {
            let text = f_str(&f, 3);
            let user = user_name(f_bytes(&f, 2));
            ((!text.is_empty()).then_some(ChatMsg { platform: Platform::TikTok, user, color: None, parts: Vec::new(), text }), None)
        }
        "WebcastGiftMessage" => {
            // los regalos en racha llegan muchas veces: solo cuenta el último (repeat_end=1)
            let gift_type = fields(f_bytes(&f, 15).unwrap_or_default());
            let streak = f_int(&gift_type, 11) == 1;
            if streak && f_int(&f, 9) != 1 {
                return (None, None);
            }
            let name = f_str(&gift_type, 16);
            let n = f_int(&f, 5).max(1);
            let diamonds = f_int(&gift_type, 12) * n;
            let what = if name.is_empty() { "un regalo".to_string() } else { name };
            let detail = if diamonds > 0 { format!("envió {n}× {what} · {diamonds} diamantes") } else { format!("envió {n}× {what}") };
            (None, Some(ChatEvent::new(Platform::TikTok, EventKind::Gift, user_name(f_bytes(&f, 7)), detail)))
        }
        "WebcastSocialMessage" if f_int(&f, 4) == 1 => (None, Some(ChatEvent::new(Platform::TikTok, EventKind::Follow, user_name(f_bytes(&f, 2)), "te sigue"))),
        "WebcastSubNotifyMessage" => (None, Some(ChatEvent::new(Platform::TikTok, EventKind::Sub, user_name(f_bytes(&f, 2)), "se suscribió"))),
        _ => (None, None),
    }
}

pub(crate) fn run(user: &str, st: &Mutex<ChatState>, stop: &AtomicBool, n: &Notify) -> Result<(), String> {
    let user = user.trim().trim_start_matches('@').to_string();
    let rid = room_id(&user)?;
    let tt = ttwid()?;
    let last_rtt = 100.0 + (std::process::id() % 100_000) as f64 / 1000.0;
    let url = format!(
        "wss://webcast-ws.tiktok.com/webcast/im/ws_proxy/ws_reuse_supplement/?version_code=180800&device_platform=web&cookie_enabled=true&screen_width=1920&screen_height=1080&browser_language=es-ES&browser_platform=Win32&browser_name=Mozilla&browser_version=5.0&browser_online=true&tz_name=UTC&app_name=tiktok_web&sup_ws_ds_opt=1&update_version_code=2.0.0&compress=gzip&webcast_language=es&ws_direct=1&aid=1988&live_id=12&app_language=es&client_enter=1&room_id={rid}&identity=audience&history_comment_count=6&last_rtt={last_rtt:.3}&heartbeat_duration=10000&resp_content_type=protobuf&did_rule=3"
    );
    let mut req = url.into_client_request().map_err(|e| e.to_string())?;
    for (k, v) in [
        ("User-Agent", UA.to_string()),
        ("Referer", "https://www.tiktok.com/".into()),
        ("Origin", "https://www.tiktok.com".into()),
        ("Accept-Language", "es-ES,es;q=0.9".into()),
        ("Cache-Control", "no-cache".into()),
        ("Cookie", format!("ttwid={tt}")),
    ] {
        req.headers_mut().insert(k, v.parse().map_err(|_| "cabecera no válida".to_string())?);
    }
    let (mut ws, resp) = tungstenite::connect(req).map_err(|e| match &e {
        tungstenite::Error::Http(r) if r.headers().get("handshake-msg").is_some() => "TikTok rechazó la conexión (DEVICE_BLOCKED), se reintentará".to_string(),
        _ => format!("no se pudo conectar: {e}"),
    })?;
    drop(resp);
    if let MaybeTlsStream::NativeTls(s) = ws.get_ref() {
        let _ = s.get_ref().set_read_timeout(Some(Duration::from_millis(500)));
    }
    let mut hb = Vec::new();
    put_uint(&mut hb, 1, rid);
    let mut enter = Vec::new();
    put_uint(&mut enter, 1, rid);
    put_uint(&mut enter, 4, 12);
    put_bytes(&mut enter, 5, b"audience");
    put_bytes(&mut enter, 9, b"0");
    ws.send(Message::binary(push_frame(0, "hb", &hb))).map_err(|e| e.to_string())?;
    ws.send(Message::binary(push_frame(0, "im_enter_room", &enter))).map_err(|e| e.to_string())?;
    st.lock().set_status(Platform::TikTok, format!("conectado a @{user}"));
    n();
    let (mut last_hb, mut last_rx) = (Instant::now(), Instant::now());
    loop {
        if stop.load(Ordering::Acquire) {
            let _ = ws.close(None);
            return Ok(());
        }
        if last_hb.elapsed() >= Duration::from_secs(10) {
            ws.send(Message::binary(push_frame(0, "hb", &hb))).map_err(|e| e.to_string())?;
            last_hb = Instant::now();
        }
        if last_rx.elapsed() > Duration::from_secs(60) {
            return Err("sin datos de TikTok en 60 s".into());
        }
        let data = match ws.read() {
            Ok(Message::Binary(b)) => b,
            Ok(Message::Close(_)) => return Err("TikTok cerró la conexión (¿terminó el directo?)".into()),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e.to_string()),
        };
        last_rx = Instant::now();
        let frame = fields(&data);
        if f_str(&frame, 7) != "msg" {
            continue;
        }
        let raw = f_bytes(&frame, 8).unwrap_or_default();
        let mut unz = Vec::new();
        let body: &[u8] = if raw.starts_with(&[0x1f, 0x8b]) {
            if flate2::read::GzDecoder::new(raw).read_to_end(&mut unz).is_err() {
                continue;
            }
            &unz
        } else {
            raw
        };
        let resp = fields(body);
        // confirmar la recepción si lo pide
        if f_int(&resp, 9) == 1
            && let Some(ext) = f_bytes(&resp, 5)
            && !ext.is_empty()
        {
            let _ = ws.send(Message::binary(push_frame(f_int(&frame, 2), "ack", ext)));
        }
        let mut any = false;
        for (k, v) in &resp {
            let (1, Val::Bytes(m)) = (*k, *v) else { continue };
            let mf = fields(m);
            let (msg, ev) = handle(&f_str(&mf, 1), f_bytes(&mf, 2).unwrap_or_default());
            let mut s = st.lock();
            if let Some(m) = msg {
                s.push(m);
                any = true;
            }
            if let Some(e) = ev {
                s.push_event(e);
                any = true;
            }
        }
        if any {
            n();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protobuf_roundtrip() {
        let mut user = Vec::new();
        put_bytes(&mut user, 3, "Ana".as_bytes());
        let mut chat = Vec::new();
        put_bytes(&mut chat, 2, &user);
        put_bytes(&mut chat, 3, "hola tiktok".as_bytes());
        let (m, e) = handle("WebcastChatMessage", &chat);
        let m = m.unwrap();
        assert!(e.is_none() && m.user == "Ana" && m.text == "hola tiktok");
        let pf = push_frame(77, "ack", b"x");
        let f = fields(&pf);
        assert_eq!((f_int(&f, 2), f_str(&f, 7), f_bytes(&f, 8)), (77, "ack".to_string(), Some(&b"x"[..])));
    }

    /// Red real: MCS_TIKTOK=@usuario que esté en directo.
    #[test]
    #[ignore]
    fn tiktok_live_probe() {
        let Ok(u) = std::env::var("MCS_TIKTOK") else { return };
        let chat = crate::chat::Chat::start(&crate::config::ChatCfg { tiktok: u, ..Default::default() }, std::sync::Arc::new(|| {}));
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(45) && chat.state.lock().msgs.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
        }
        let s = chat.state.lock();
        println!("estado: {:?}", s.status);
        for m in s.msgs.iter().take(8) {
            println!("{}: {}", m.user, m.text);
        }
        for e in s.events.iter().take(5) {
            println!("[{:?}] {} {}", e.kind, e.user, e.detail);
        }
        assert!(!s.msgs.is_empty());
    }
}

#[cfg(test)]
mod probe {
    /// Busca quién está en directo de una lista (MCS_TIKTOK_LIST=a,b,c).
    #[test]
    #[ignore]
    fn who_is_live() {
        let list = std::env::var("MCS_TIKTOK_LIST").unwrap_or_default();
        for u in list.split(',') {
            println!("{u}: {:?}", super::room_id(u.trim()));
        }
    }
}
