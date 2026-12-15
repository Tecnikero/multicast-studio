//! Chat nativo (sin Casterlabs ni navegador): Kick (Pusher) y Twitch (IRC anónimo) por
//! websocket. Solo lectura; un hilo ligero por plataforma, con reconexión.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const MAX_MSGS: usize = 200;
/// Clave de Pusher de Kick por si falla la consulta (la web la pide a su API en cada conexión).
const KICK_KEY: &str = "34bf7a0ff419a2a775b9";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Kick,
    Twitch,
}

impl Platform {
    pub fn tag(self) -> &'static str {
        match self {
            Platform::Kick => "K",
            Platform::Twitch => "T",
        }
    }
    pub fn color(self) -> [u8; 3] {
        match self {
            Platform::Kick => [83, 252, 24],
            Platform::Twitch => [145, 70, 255],
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatMsg {
    pub platform: Platform,
    pub user: String,
    /// Color del nombre (el que eligió el usuario en la plataforma).
    pub color: Option<[u8; 3]>,
    pub text: String,
    /// Suscripción, regalo, raid… (se muestra resaltado).
    pub event: bool,
}

#[derive(Default)]
pub struct ChatState {
    pub msgs: VecDeque<ChatMsg>,
    /// Estado de cada conexión, para mostrarlo en el panel.
    pub status: Vec<(Platform, String)>,
    /// Sube con cada mensaje (para redibujar solo si hay algo nuevo).
    pub version: u64,
}

impl ChatState {
    fn push(&mut self, m: ChatMsg) {
        if self.msgs.len() >= MAX_MSGS {
            self.msgs.pop_front();
        }
        self.msgs.push_back(m);
        self.version += 1;
    }
    fn set_status(&mut self, p: Platform, s: impl Into<String>) {
        let s = s.into();
        match self.status.iter_mut().find(|x| x.0 == p) {
            Some(x) => x.1 = s,
            None => self.status.push((p, s)),
        }
        self.version += 1;
    }
}

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Conexiones de chat activas. Al soltarlo, los hilos terminan.
pub struct Chat {
    pub state: Arc<Mutex<ChatState>>,
    pub channels: (String, String),
    stop: Arc<AtomicBool>,
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Chat {
    pub fn start(kick: &str, twitch: &str, notify: Notify) -> Self {
        let state = Arc::new(Mutex::new(ChatState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let kick = kick.trim().trim_start_matches('@').to_lowercase();
        let twitch = twitch.trim().trim_start_matches('#').to_lowercase();
        for (p, ch) in [(Platform::Kick, kick.clone()), (Platform::Twitch, twitch.clone())] {
            if ch.is_empty() {
                continue;
            }
            let (st, sp, n) = (state.clone(), stop.clone(), notify.clone());
            std::thread::Builder::new()
                .name(format!("chat-{}", p.tag()))
                .spawn(move || {
                    let mut wait = 2u64;
                    while !sp.load(Ordering::Acquire) {
                        st.lock().set_status(p, "conectando…");
                        n();
                        let r = match p {
                            Platform::Kick => run_kick(&ch, &st, &sp, &n),
                            Platform::Twitch => run_twitch(&ch, &st, &sp, &n),
                        };
                        if sp.load(Ordering::Acquire) {
                            break;
                        }
                        st.lock().set_status(p, format!("desconectado ({}), reintentando…", r.err().unwrap_or_default()));
                        n();
                        for _ in 0..wait * 10 {
                            if sp.load(Ordering::Acquire) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        wait = (wait * 2).min(60);
                    }
                })
                .expect("hilo de chat");
        }
        Self { state, channels: (kick, twitch), stop }
    }
}

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

fn connect(url: &str) -> Result<Ws, String> {
    let (ws, _) = tungstenite::connect(url).map_err(|e| e.to_string())?;
    // tiempo de espera de lectura para poder comprobar la señal de parada
    let t = Some(Duration::from_millis(500));
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(t).ok(),
        MaybeTlsStream::NativeTls(s) => s.get_ref().set_read_timeout(t).ok(),
        _ => None,
    };
    Ok(ws)
}

/// Lee un mensaje de texto; `Ok(None)` si venció el tiempo de espera.
fn read_text(ws: &mut Ws) -> Result<Option<String>, String> {
    match ws.read() {
        Ok(Message::Text(t)) => Ok(Some(t.as_str().to_string())),
        Ok(Message::Close(f)) => Err(format!("cerrado: {}", f.map(|f| f.reason.to_string()).unwrap_or_default())),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn hex_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

// ------------------------------------------------------------------------------- Kick

/// `[emote:123:nombre]` → `:nombre:`
fn kick_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("[emote:") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 7..];
        match tail.find(']') {
            Some(j) => {
                let name = tail[..j].split_once(':').map(|x| x.1).unwrap_or("");
                out.push(':');
                out.push_str(name);
                out.push(':');
                rest = &tail[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into()
}

/// (clave, clúster) de Pusher que Kick asigna a este canal.
fn kick_realtime(channel: u64) -> Option<(String, String)> {
    let body = serde_json::json!({"client": {"id": format!("mcs-{}", std::process::id()), "type": "web"}, "capabilities": {"accepted_providers": [{"provider": "pusher"}]}});
    let mut r = agent()
        .post(format!("https://web.kick.com/api/v1/realtime/channels/{channel}/chat/connection"))
        .header("User-Agent", "Mozilla/5.0")
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&r.body_mut().read_to_string().ok()?).ok()?;
    let c = v["data"]["connections"].as_array()?.iter().find(|c| c["provider"] == "pusher")?;
    Some((c["credentials"]["app_key"].as_str()?.to_string(), c["credentials"]["cluster"].as_str().unwrap_or("us2").to_string()))
}

fn kick_ids(slug: &str) -> Result<(u64, u64), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let mut r = agent
        .get(format!("https://kick.com/api/v2/channels/{slug}"))
        .header("User-Agent", "Mozilla/5.0")
        .header("Accept", "application/json")
        .call()
        .map_err(|e| format!("canal no encontrado: {e}"))?;
    let body = r.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| "respuesta no válida".to_string())?;
    let room = v["chatroom"]["id"].as_u64().ok_or("sin sala de chat")?;
    Ok((room, v["id"].as_u64().unwrap_or(0)))
}

fn run_kick(slug: &str, st: &Mutex<ChatState>, stop: &AtomicBool, n: &Notify) -> Result<(), String> {
    let (room, channel) = kick_ids(slug)?;
    let (key, cluster) = kick_realtime(channel).unwrap_or_else(|| (KICK_KEY.into(), "us2".into()));
    let mut ws = connect(&format!("wss://ws-{cluster}.pusher.com/app/{key}?protocol=7&client=js&version=8.4.0&flash=false"))?;
    for ch in [format!("chatrooms.{room}.v2"), format!("chatrooms.{room}"), format!("chatroom_{room}"), format!("channel.{channel}"), format!("channel_{channel}")] {
        let sub = serde_json::json!({"event": "pusher:subscribe", "data": {"auth": "", "channel": ch}});
        ws.send(Message::Text(sub.to_string().into())).map_err(|e| e.to_string())?;
    }
    st.lock().set_status(Platform::Kick, format!("conectado a {slug}"));
    n();
    while !stop.load(Ordering::Acquire) {
        let Some(t) = read_text(&mut ws)? else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
        let ev = v["event"].as_str().unwrap_or("");
        if ev == "pusher:error" {
            return Err(format!("Kick: {}", v["data"]["message"].as_str().unwrap_or("error")));
        }
        if ev == "pusher:ping" {
            let _ = ws.send(Message::Text(r#"{"event":"pusher:pong","data":{}}"#.into()));
            continue;
        }
        let data: serde_json::Value = v["data"].as_str().and_then(|d| serde_json::from_str(d).ok()).unwrap_or_default();
        // los nombres llevan o no el prefijo «App\\Events\\» según la versión de Kick
        let ev = ev.rsplit('\\').next().unwrap_or(ev);
        let msg = match ev {
            "ChatMessageEvent" => Some(ChatMsg {
                platform: Platform::Kick,
                user: data["sender"]["username"].as_str().unwrap_or("?").to_string(),
                color: data["sender"]["identity"]["color"].as_str().and_then(hex_color),
                text: kick_text(data["content"].as_str().unwrap_or("")),
                event: false,
            }),
            "SubscriptionEvent" => Some(ChatMsg {
                platform: Platform::Kick,
                user: data["username"].as_str().unwrap_or("?").to_string(),
                color: None,
                text: format!("se suscribió ({} meses)", data["months"].as_u64().unwrap_or(1)),
                event: true,
            }),
            "GiftedSubscriptionsEvent" => Some(ChatMsg {
                platform: Platform::Kick,
                user: data["gifter_username"].as_str().unwrap_or("?").to_string(),
                color: None,
                text: format!("regaló {} suscripciones", data["gifted_usernames"].as_array().map(|a| a.len()).unwrap_or(1)),
                event: true,
            }),
            "StreamHostEvent" => Some(ChatMsg {
                platform: Platform::Kick,
                user: data["host_username"].as_str().unwrap_or("?").to_string(),
                color: None,
                text: format!("te hostea con {} espectadores", data["number_viewers"].as_u64().unwrap_or(0)),
                event: true,
            }),
            "FollowersUpdated" if data["followed"].as_bool() == Some(true) => Some(ChatMsg {
                platform: Platform::Kick,
                user: data["username"].as_str().unwrap_or("Alguien").to_string(),
                color: None,
                text: "te sigue".into(),
                event: true,
            }),
            _ => None,
        };
        if let Some(m) = msg {
            st.lock().push(m);
            n();
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------- Twitch

fn irc_tags(line: &str) -> (std::collections::HashMap<&str, &str>, &str) {
    let mut map = std::collections::HashMap::new();
    if let Some(rest) = line.strip_prefix('@')
        && let Some((tags, rest)) = rest.split_once(' ')
    {
        for kv in tags.split(';') {
            if let Some((k, v)) = kv.split_once('=') {
                map.insert(k, v);
            }
        }
        return (map, rest);
    }
    (map, line)
}

fn irc_unescape(s: &str) -> String {
    s.replace("\\s", " ").replace("\\:", ";").replace("\\\\", "\\")
}

fn twitch_line(line: &str) -> Option<ChatMsg> {
    let (tags, rest) = irc_tags(line);
    let mut parts = rest.splitn(3, ' ');
    let prefix = parts.next()?;
    let cmd = parts.next()?;
    let tail = parts.next().unwrap_or("");
    let text = tail.split_once(" :").map(|x| x.1).unwrap_or("").to_string();
    let user = tags.get("display-name").filter(|s| !s.is_empty()).map(|s| s.to_string()).unwrap_or_else(|| prefix.trim_start_matches(':').split('!').next().unwrap_or("?").to_string());
    match cmd {
        "PRIVMSG" => {
            let text = text.strip_prefix("\u{1}ACTION ").map(|t| t.trim_end_matches('\u{1}').to_string()).unwrap_or(text);
            Some(ChatMsg { platform: Platform::Twitch, user, color: tags.get("color").and_then(|c| hex_color(c)), text, event: false })
        }
        "USERNOTICE" => {
            let sys = tags.get("system-msg").map(|s| irc_unescape(s)).unwrap_or_default();
            let t = if text.is_empty() { sys } else { format!("{sys} — {text}") };
            Some(ChatMsg { platform: Platform::Twitch, user, color: None, text: t, event: true })
        }
        _ => None,
    }
}

fn run_twitch(ch: &str, st: &Mutex<ChatState>, stop: &AtomicBool, n: &Notify) -> Result<(), String> {
    let mut ws = connect("wss://irc-ws.chat.twitch.tv:443")?;
    for l in ["CAP REQ :twitch.tv/tags twitch.tv/commands", "PASS SCHMOOPIIE", "NICK justinfan48213"] {
        ws.send(Message::Text(l.into())).map_err(|e| e.to_string())?;
    }
    ws.send(Message::Text(format!("JOIN #{ch}").into())).map_err(|e| e.to_string())?;
    st.lock().set_status(Platform::Twitch, format!("conectado a {ch}"));
    n();
    while !stop.load(Ordering::Acquire) {
        let Some(t) = read_text(&mut ws)? else { continue };
        for line in t.split("\r\n").filter(|l| !l.is_empty()) {
            if let Some(p) = line.strip_prefix("PING") {
                let _ = ws.send(Message::Text(format!("PONG{p}").into()));
            } else if let Some(m) = twitch_line(line) {
                st.lock().push(m);
                n();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_messages() {
        assert_eq!(kick_text("hola [emote:37226:KEKW] jaja"), "hola :KEKW: jaja");
        let m = twitch_line("@color=#FF0000;display-name=Pepe;emotes= :pepe!pepe@pepe.tmi.twitch.tv PRIVMSG #canal :buenas tardes").unwrap();
        assert_eq!((m.user.as_str(), m.text.as_str(), m.color), ("Pepe", "buenas tardes", Some([255, 0, 0])));
        let s = twitch_line("@display-name=Ana;msg-id=sub;system-msg=Ana\\ssubscribed :tmi.twitch.tv USERNOTICE #canal").unwrap();
        assert!(s.event && s.text == "Ana subscribed");
    }

    /// Conecta de verdad a un canal público de Kick y espera mensajes.
    #[test]
    #[ignore]
    fn kick_live_probe() {
        let chat = Chat::start(&std::env::var("MCS_KICK").unwrap_or("xqc".into()), "", Arc::new(|| {}));
        std::thread::sleep(Duration::from_secs(30));
        let s = chat.state.lock();
        println!("estado {:?}", s.status);
        for m in s.msgs.iter().take(5) {
            println!("{}: {}", m.user, m.text);
        }
        assert!(!s.msgs.is_empty(), "sin mensajes");
    }
}
