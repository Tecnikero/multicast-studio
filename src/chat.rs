//! Chat nativo (sin Casterlabs ni navegador): Kick (Pusher) y Twitch (IRC anónimo) por
//! websocket, YouTube por la API interna del chat en directo (la que usa la web, sin clave).
//! Solo lectura; un hilo ligero por plataforma, con reconexión.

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
    YouTube,
    TikTok,
}

impl Platform {
    pub fn tag(self) -> &'static str {
        match self {
            Platform::Kick => "K",
            Platform::Twitch => "T",
            Platform::YouTube => "Y",
            Platform::TikTok => "TT",
        }
    }
    pub fn color(self) -> [u8; 3] {
        match self {
            Platform::Kick => [83, 252, 24],
            Platform::Twitch => [145, 70, 255],
            Platform::YouTube => [255, 48, 48],
            Platform::TikTok => [37, 244, 238],
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Platform::Kick => "Kick",
            Platform::Twitch => "Twitch",
            Platform::YouTube => "YouTube",
            Platform::TikTok => "TikTok",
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
    /// El mensaje con emotes (vacío = solo `text`).
    pub parts: Vec<crate::emotes::Part>,
}

/// Tipo de evento (follow, suscripción…): cada uno con su icono y color en el panel Eventos.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum EventKind {
    Follow,
    Sub,
    Gift,
    Raid,
    Bits,
    Reward,
    Other,
}

impl EventKind {
    pub const ALL: [EventKind; 7] = [EventKind::Follow, EventKind::Sub, EventKind::Gift, EventKind::Raid, EventKind::Bits, EventKind::Reward, EventKind::Other];
    pub fn label(self) -> &'static str {
        match self {
            EventKind::Follow => "Seguidores",
            EventKind::Sub => "Suscripciones",
            EventKind::Gift => "Regalos",
            EventKind::Raid => "Raids / hosts",
            EventKind::Bits => "Bits / Kicks",
            EventKind::Reward => "Recompensas",
            EventKind::Other => "Otros",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            EventKind::Follow => "F",
            EventKind::Sub => "S",
            EventKind::Gift => "G",
            EventKind::Raid => "R",
            EventKind::Bits => "B",
            EventKind::Reward => "P",
            EventKind::Other => "·",
        }
    }
    pub fn color(self) -> [u8; 3] {
        match self {
            EventKind::Follow => [255, 99, 132],
            EventKind::Sub => [255, 196, 0],
            EventKind::Gift => [0, 200, 150],
            EventKind::Raid => [255, 128, 40],
            EventKind::Bits => [80, 170, 255],
            EventKind::Reward => [180, 120, 255],
            EventKind::Other => [150, 160, 180],
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatEvent {
    pub platform: Platform,
    pub kind: EventKind,
    pub user: String,
    /// Qué pasó («se suscribió (3 meses)»).
    pub detail: String,
    /// Mensaje que acompaña al evento (si lo hay).
    pub message: String,
    /// Hora local HH:MM.
    pub time: String,
    /// Cuándo llegó (para resaltarlo unos segundos).
    pub born: std::time::Instant,
}

impl ChatEvent {
    pub fn new(platform: Platform, kind: EventKind, user: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { platform, kind, user: user.into(), detail: detail.into(), message: String::new(), time: crate::output::clock_hm(), born: std::time::Instant::now() }
    }
}

#[derive(Default)]
pub struct ChatState {
    pub msgs: VecDeque<Arc<ChatMsg>>,
    /// Eventos, aparte del chat (más nuevo al final).
    pub events: VecDeque<ChatEvent>,
    /// Estado de cada conexión, para mostrarlo en el panel.
    pub status: Vec<(Platform, String)>,
    /// Sube con cada mensaje (para redibujar solo si hay algo nuevo).
    pub version: u64,
    /// Mensajes propios ya mostrados al enviar: cuando vuelven por el chat no se repiten.
    pub echo: Vec<(Platform, String, String, std::time::Instant)>,
}

impl ChatState {
    /// Muestra al instante un mensaje propio (sin esperar a que vuelva por el chat).
    pub fn push_own(&mut self, m: ChatMsg) {
        self.echo.push((m.platform, m.user.to_lowercase(), m.text.trim().to_string(), std::time::Instant::now()));
        if self.msgs.len() >= MAX_MSGS {
            self.msgs.pop_front();
        }
        self.msgs.push_back(Arc::new(m));
        self.version += 1;
    }

    pub(crate) fn push(&mut self, m: ChatMsg) {
        if !self.echo.is_empty() {
            self.echo.retain(|e| e.3.elapsed() < Duration::from_secs(20));
            let u = m.user.to_lowercase();
            if let Some(i) = self.echo.iter().position(|e| e.0 == m.platform && e.1 == u && e.2 == m.text.trim()) {
                self.echo.remove(i);
                return;
            }
        }
        if self.msgs.len() >= MAX_MSGS {
            self.msgs.pop_front();
        }
        self.msgs.push_back(Arc::new(m));
        self.version += 1;
    }
    pub fn push_event(&mut self, e: ChatEvent) {
        if self.events.len() >= 150 {
            self.events.pop_front();
        }
        self.events.push_back(e);
        self.version += 1;
    }
    pub(crate) fn set_status(&mut self, p: Platform, s: impl Into<String>) {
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
    pub channels: crate::config::ChatCfg,
    stop: Arc<AtomicBool>,
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Chat {
    pub fn start(cfg: &crate::config::ChatCfg, notify: Notify) -> Self {
        let state = Arc::new(Mutex::new(ChatState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let cfg = cfg.normalized();
        for (p, ch) in [(Platform::Kick, cfg.kick.clone()), (Platform::Twitch, cfg.twitch.clone()), (Platform::YouTube, cfg.youtube.clone()), (Platform::TikTok, cfg.tiktok.clone())] {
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
                        let t0 = std::time::Instant::now();
                        let r = match p {
                            Platform::Kick => run_kick(&ch, &st, &sp, &n),
                            Platform::Twitch => run_twitch(&ch, &st, &sp, &n),
                            Platform::YouTube => run_youtube(&ch, &st, &sp, &n),
                            Platform::TikTok => crate::tiktok::run(&ch, &st, &sp, &n),
                        };
                        if sp.load(Ordering::Acquire) {
                            break;
                        }
                        // estuvo conectado un buen rato: fue un corte suelto, se vuelve enseguida
                        if t0.elapsed() > Duration::from_secs(60) {
                            wait = 2;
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
        Self { state, channels: cfg, stop }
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

fn kick_ids(slug: &str) -> Result<(u64, u64, u64), String> {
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
    Ok((room, v["id"].as_u64().unwrap_or(0), v["user_id"].as_u64().unwrap_or(0)))
}

fn run_kick(slug: &str, st: &Mutex<ChatState>, stop: &AtomicBool, n: &Notify) -> Result<(), String> {
    let (room, channel, kick_user) = kick_ids(slug)?;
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
        if ev == "ChatMessageEvent" {
            let m = ChatMsg {
                platform: Platform::Kick,
                user: data["sender"]["username"].as_str().unwrap_or("?").to_string(),
                color: data["sender"]["identity"]["color"].as_str().and_then(hex_color),
                text: kick_text(data["content"].as_str().unwrap_or("")),
                parts: crate::emotes::third_party(crate::emotes::kick_parts(data["content"].as_str().unwrap_or("")), Some(&format!("k:{kick_user}"))),
            };
            st.lock().push(m);
            n();
        } else if let Some(e) = kick_event(ev, &data) {
            st.lock().push_event(e);
            n();
        }
    }
    Ok(())
}

/// Eventos de Kick (Pusher). Los campos cambian entre versiones: se leen con alternativas.
fn kick_event(ev: &str, d: &serde_json::Value) -> Option<ChatEvent> {
    let s = |v: &serde_json::Value| v.as_str().map(str::to_string);
    let user = |keys: &[&serde_json::Value]| keys.iter().find_map(|v| s(v)).unwrap_or_else(|| "Alguien".into());
    let k = Platform::Kick;
    Some(match ev {
        "SubscriptionEvent" => {
            let m = d["months"].as_u64().unwrap_or(1);
            ChatEvent::new(k, EventKind::Sub, user(&[&d["username"]]), if m > 1 { format!("se suscribió · {m} meses") } else { "se suscribió".into() })
        }
        "GiftedSubscriptionsEvent" => {
            let n = d["gifted_usernames"].as_array().map(|a| a.len()).unwrap_or(1);
            ChatEvent::new(k, EventKind::Gift, user(&[&d["gifter_username"]]), if n == 1 { "regaló 1 suscripción".into() } else { format!("regaló {n} suscripciones") })
        }
        "StreamHostEvent" => ChatEvent::new(k, EventKind::Raid, user(&[&d["host_username"]]), format!("te hostea con {} espectadores", d["number_viewers"].as_u64().unwrap_or(0))),
        "FollowersUpdated" if d["followed"].as_bool() == Some(true) => ChatEvent::new(k, EventKind::Follow, user(&[&d["username"]]), "te sigue"),
        "KicksGifted" | "KicksGiftedEvent" => {
            let amount = d["gift"]["amount"].as_u64().or(d["amount"].as_u64()).unwrap_or(0);
            let mut e = ChatEvent::new(k, EventKind::Bits, user(&[&d["sender"]["username"], &d["username"]]), format!("envió {amount} Kicks"));
            e.message = s(&d["message"]).unwrap_or_default();
            e
        }
        "RewardRedeemedEvent" => {
            let mut e = ChatEvent::new(k, EventKind::Reward, user(&[&d["user_display_name"], &d["username"]]), format!("canjeó «{}»", s(&d["reward_title"]).unwrap_or_default()));
            e.message = s(&d["user_input"]).unwrap_or_default();
            e
        }
        _ => return None,
    })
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

fn twitch_line(line: &str) -> (Option<ChatMsg>, Option<ChatEvent>) {
    let (tags, rest) = irc_tags(line);
    let mut parts = rest.splitn(3, ' ');
    let (Some(prefix), Some(cmd)) = (parts.next(), parts.next()) else { return (None, None) };
    let tail = parts.next().unwrap_or("");
    let text = tail.split_once(" :").map(|x| x.1).unwrap_or("").to_string();
    let user = tags.get("display-name").filter(|s| !s.is_empty()).map(|s| s.to_string()).unwrap_or_else(|| prefix.trim_start_matches(':').split('!').next().unwrap_or("?").to_string());
    let tag = |k: &str| tags.get(k).map(|s| irc_unescape(s)).unwrap_or_default();
    let t = Platform::Twitch;
    match cmd {
        "PRIVMSG" => {
            let text = text.strip_prefix("\u{1}ACTION ").map(|t| t.trim_end_matches('\u{1}').to_string()).unwrap_or(text);
            let ev = tags.get("bits").and_then(|b| b.parse::<u64>().ok()).map(|b| {
                let mut e = ChatEvent::new(t, EventKind::Bits, user.clone(), format!("envió {b} bits"));
                e.message = text.clone();
                e
            });
            let parts = crate::emotes::twitch_parts(&text, tags.get("emotes").copied().unwrap_or(""));
            let room = tags.get("room-id").map(|r| format!("t:{r}"));
            let parts = crate::emotes::third_party(parts, room.as_deref());
            (Some(ChatMsg { platform: t, user, color: tags.get("color").and_then(|c| hex_color(c)), text, parts }), ev)
        }
        "USERNOTICE" => {
            let months = tag("msg-param-cumulative-months");
            let (kind, detail) = match tags.get("msg-id").copied().unwrap_or("") {
                "sub" => (EventKind::Sub, "se suscribió".to_string()),
                "resub" => (EventKind::Sub, format!("se suscribió · {months} meses")),
                "subgift" | "anonsubgift" => (EventKind::Gift, format!("regaló una suscripción a {}", tag("msg-param-recipient-display-name"))),
                "submysterygift" | "anonsubmysterygift" => (EventKind::Gift, format!("regaló {} suscripciones", tag("msg-param-mass-gift-count"))),
                "raid" => (EventKind::Raid, format!("te raidea con {} espectadores", tag("msg-param-viewerCount"))),
                _ => (EventKind::Other, tag("system-msg")),
            };
            let mut e = ChatEvent::new(t, kind, user, detail);
            e.message = text;
            (None, Some(e))
        }
        _ => (None, None),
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
            } else {
                let (m, e) = twitch_line(line);
                if m.is_none() && e.is_none() {
                    continue;
                }
                let mut g = st.lock();
                if let Some(m) = m {
                    g.push(m);
                }
                if let Some(e) = e {
                    g.push_event(e);
                }
                drop(g);
                n();
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- YouTube

const YT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

fn yt_get(a: &ureq::Agent, url: &str) -> Result<String, String> {
    let mut r = a
        .get(url)
        .header("User-Agent", YT_UA)
        .header("Accept-Language", "es-ES,es;q=0.9")
        // sin esto, en algunos países sale la página de consentimiento de cookies
        .header("Cookie", "SOCS=CAI; CONSENT=YES+1")
        .call()
        .map_err(|e| format!("YouTube no responde: {e}"))?;
    r.body_mut().with_config().limit(30 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())
}

/// Texto entre `key` y la siguiente comilla (valores simples del JSON incrustado en la página).
fn yt_find<'a>(html: &'a str, key: &str) -> Option<&'a str> {
    let i = html.find(key)? + key.len();
    let rest = &html[i..];
    Some(&rest[..rest.find('"')?])
}

/// ID del vídeo en directo a partir de lo que escribió el usuario: un ID, un enlace del vídeo,
/// o un canal (@nombre, enlace del canal) cuyo directo actual se busca.
fn yt_video_id(a: &ureq::Agent, src: &str) -> Result<String, String> {
    let s = src.trim();
    let is_id = |x: &str| x.len() == 11 && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if is_id(s) {
        return Ok(s.to_string());
    }
    for pat in ["v=", "youtu.be/", "/live/", "/shorts/"] {
        if let Some(i) = s.find(pat) {
            let id: String = s[i + pat.len()..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
            if is_id(&id) {
                return Ok(id);
            }
        }
    }
    let base = if s.starts_with("http") {
        s.trim_end_matches('/').to_string()
    } else if s.starts_with("UC") && s.len() == 24 {
        format!("https://www.youtube.com/channel/{s}")
    } else {
        format!("https://www.youtube.com/@{}", s.trim_start_matches('@'))
    };
    let html = yt_get(a, &format!("{base}/live"))?;
    // si el canal está en directo, /live es la página de ese vídeo
    let canon = yt_find(&html, "<link rel=\"canonical\" href=\"").unwrap_or_default();
    if let Some(i) = canon.find("v=") {
        let id = &canon[i + 2..];
        if is_id(id) && html.contains("\"isLive\":true") {
            return Ok(id.to_string());
        }
    }
    if canon.is_empty() && !html.contains("\"channelId\"") {
        return Err("canal de YouTube no encontrado".into());
    }
    Err("el canal no está en directo ahora".into())
}

fn yt_runs(v: &serde_json::Value) -> String {
    if let Some(t) = v["simpleText"].as_str() {
        return t.to_string();
    }
    let mut out = String::new();
    for r in v["runs"].as_array().into_iter().flatten() {
        if let Some(t) = r["text"].as_str() {
            out.push_str(t);
        } else if let Some(e) = r.get("emoji") {
            // emojis propios del canal: su atajo (:nombre:); los normales traen el carácter
            let id = e["emojiId"].as_str().unwrap_or_default();
            if id.chars().count() <= 4 {
                out.push_str(id);
            } else if let Some(sc) = e["shortcuts"][0].as_str() {
                out.push_str(sc);
            }
        }
    }
    out
}

/// Un elemento del chat de YouTube: mensaje y/o evento (Super Chat, miembro, regalo…).
fn yt_item(item: &serde_json::Value) -> (Option<ChatMsg>, Option<ChatEvent>) {
    let (kind, r) = match item.as_object().and_then(|o| o.iter().next()) {
        Some((k, v)) => (k.as_str(), v),
        None => return (None, None),
    };
    let user = yt_runs(&r["authorName"]);
    let text = yt_runs(&r["message"]);
    let member = r["authorBadges"].as_array().is_some_and(|b| b.iter().any(|x| x["liveChatAuthorBadgeRenderer"]["customThumbnail"].is_object()));
    let owner = r["authorBadges"].as_array().is_some_and(|b| b.iter().any(|x| x["liveChatAuthorBadgeRenderer"]["icon"]["iconType"] == "OWNER"));
    let moder = r["authorBadges"].as_array().is_some_and(|b| b.iter().any(|x| x["liveChatAuthorBadgeRenderer"]["icon"]["iconType"] == "MODERATOR"));
    let color = if owner {
        Some([255, 214, 0])
    } else if moder {
        Some([94, 132, 241])
    } else if member {
        Some([43, 166, 64])
    } else {
        None
    };
    let msg = |text: String| (!user.is_empty() && !text.is_empty()).then(|| ChatMsg { platform: Platform::YouTube, user: user.clone(), color, parts: crate::emotes::third_party(vec![crate::emotes::Part::Text(text.clone())], None), text });
    match kind {
        "liveChatTextMessageRenderer" => (msg(text), None),
        "liveChatPaidMessageRenderer" | "liveChatPaidStickerRenderer" => {
            let amount = yt_runs(&r["purchaseAmountText"]);
            let mut e = ChatEvent::new(Platform::YouTube, EventKind::Bits, user.clone(), format!("Super Chat · {amount}"));
            e.message = text.clone();
            (msg(text), Some(e))
        }
        "liveChatMembershipItemRenderer" => {
            let head = yt_runs(&r["headerSubtext"]);
            let head = if head.is_empty() { yt_runs(&r["headerPrimaryText"]) } else { head };
            let mut e = ChatEvent::new(Platform::YouTube, EventKind::Sub, user.clone(), if head.is_empty() { "se hizo miembro".to_string() } else { head });
            e.message = text.clone();
            (msg(text), Some(e))
        }
        "liveChatSponsorshipsGiftPurchaseAnnouncementRenderer" => {
            let h = &r["header"]["liveChatSponsorshipsHeaderRenderer"];
            let who = yt_runs(&h["authorName"]);
            (None, Some(ChatEvent::new(Platform::YouTube, EventKind::Gift, who, yt_runs(&h["primaryText"]))))
        }
        _ => (None, None),
    }
}

fn run_youtube(src: &str, st: &Mutex<ChatState>, stop: &AtomicBool, n: &Notify) -> Result<(), String> {
    let a = agent();
    let vid = yt_video_id(&a, src)?;
    let html = yt_get(&a, &format!("https://www.youtube.com/live_chat?is_popout=1&v={vid}"))?;
    let mut cont = yt_find(&html, "\"continuation\":\"").ok_or("el chat de este directo no está disponible")?.to_string();
    let ver = yt_find(&html, "\"clientVersion\":\"").unwrap_or("2.20241201.00.00").to_string();
    st.lock().set_status(Platform::YouTube, "conectado");
    n();
    let mut first = true;
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let body = serde_json::json!({"context": {"client": {"clientName": "WEB", "clientVersion": ver, "hl": "es"}}, "continuation": cont});
        let mut r = a
            .post("https://www.youtube.com/youtubei/v1/live_chat/get_live_chat?prettyPrint=false")
            .header("User-Agent", YT_UA)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|e| format!("YouTube: {e}"))?;
        let text = r.body_mut().with_config().limit(30 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| "respuesta no válida".to_string())?;
        let lc = &v["continuationContents"]["liveChatContinuation"];
        if lc.is_null() {
            return Err("el directo terminó".into());
        }
        let mut any = false;
        for act in lc["actions"].as_array().into_iter().flatten() {
            let (m, e) = yt_item(&act["addChatItemAction"]["item"]);
            let mut s = st.lock();
            if let Some(m) = m {
                s.push(m);
                any = true;
            }
            // la primera tanda es historial: sus eventos ya pasaron
            if let Some(e) = e
                && !first
            {
                s.push_event(e);
                any = true;
            }
        }
        first = false;
        if any {
            n();
        }
        let c = &lc["continuations"][0];
        let d = ["invalidationContinuationData", "timedContinuationData", "reloadContinuationData"].iter().map(|k| &c[*k]).find(|d| d.is_object()).ok_or("el chat se cerró")?;
        cont = d["continuation"].as_str().ok_or("el chat se cerró")?.to_string();
        let wait = d["timeoutMs"].as_u64().unwrap_or(5000).clamp(1000, 10_000);
        for _ in 0..wait / 100 {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_items() {
        let v: serde_json::Value = serde_json::from_str(r#"{"liveChatTextMessageRenderer":{"authorName":{"simpleText":"Pepe"},"message":{"runs":[{"text":"hola "},{"emoji":{"emojiId":"😀"}},{"emoji":{"emojiId":"UCx/abc","shortcuts":[":gato:"]}}]},"authorBadges":[{"liveChatAuthorBadgeRenderer":{"icon":{"iconType":"MODERATOR"}}}]}}"#).unwrap();
        let (m, e) = yt_item(&v);
        let m = m.unwrap();
        assert!(e.is_none());
        assert_eq!((m.user.as_str(), m.text.as_str(), m.color), ("Pepe", "hola 😀:gato:", Some([94, 132, 241])));
        let v: serde_json::Value = serde_json::from_str(r#"{"liveChatPaidMessageRenderer":{"authorName":{"simpleText":"Rico"},"purchaseAmountText":{"simpleText":"$5.00"},"message":{"runs":[{"text":"saludos"}]}}}"#).unwrap();
        let e = yt_item(&v).1.unwrap();
        assert!(e.kind == EventKind::Bits && e.detail == "Super Chat · $5.00" && e.message == "saludos");
        assert_eq!(yt_video_id(&agent(), "https://www.youtube.com/watch?v=jfKfPfyJRdk&t=3").unwrap(), "jfKfPfyJRdk");
        assert_eq!(yt_video_id(&agent(), "youtu.be/jfKfPfyJRdk").unwrap(), "jfKfPfyJRdk");
    }

    /// Red real: un canal 24/7 (MCS_YT=@canal para otro).
    #[test]
    #[ignore]
    fn youtube_live_chat() {
        let ch = std::env::var("MCS_YT").unwrap_or("@LofiGirl".into());
        let chat = Chat::start(&crate::config::ChatCfg { youtube: ch, ..Default::default() }, Arc::new(|| {}));
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(60) && chat.state.lock().msgs.is_empty() {
            std::thread::sleep(Duration::from_millis(500));
        }
        let st = chat.state.lock();
        println!("estado: {:?}", st.status);
        for m in st.msgs.iter().take(5) {
            println!("{}: {}", m.user, m.text);
        }
        assert!(!st.msgs.is_empty(), "sin mensajes en 60 s");
    }

    #[test]
    fn parses_messages() {
        assert_eq!(kick_text("hola [emote:37226:KEKW] jaja"), "hola :KEKW: jaja");
        let m = twitch_line("@color=#FF0000;display-name=Pepe;emotes= :pepe!pepe@pepe.tmi.twitch.tv PRIVMSG #canal :buenas tardes").0.unwrap();
        assert_eq!((m.user.as_str(), m.text.as_str(), m.color), ("Pepe", "buenas tardes", Some([255, 0, 0])));
        let (m, e) = twitch_line("@display-name=Ana;msg-id=resub;msg-param-cumulative-months=5;system-msg=Ana\\ssubscribed :tmi.twitch.tv USERNOTICE #canal :hola");
        let e = e.unwrap();
        assert!(m.is_none() && e.kind == EventKind::Sub && e.detail == "se suscribió · 5 meses" && e.message == "hola");
        let (m, e) = twitch_line("@bits=100;display-name=Leo :leo!leo@leo.tmi.twitch.tv PRIVMSG #canal :cheer100 toma");
        assert!(m.is_some() && e.unwrap().detail == "envió 100 bits");
        let d: serde_json::Value = serde_json::json!({"gifter_username": "Rita", "gifted_usernames": ["a", "b", "c"]});
        let e = kick_event("GiftedSubscriptionsEvent", &d).unwrap();
        assert_eq!((e.kind, e.user.as_str(), e.detail.as_str()), (EventKind::Gift, "Rita", "regaló 3 suscripciones"));
    }

    /// Conecta de verdad a un canal público de Kick y espera mensajes.
    #[test]
    #[ignore]
    fn kick_live_probe() {
        let chat = Chat::start(&crate::config::ChatCfg { kick: std::env::var("MCS_KICK").unwrap_or("xqc".into()), ..Default::default() }, Arc::new(|| {}));
        std::thread::sleep(Duration::from_secs(30));
        let s = chat.state.lock();
        println!("estado {:?}", s.status);
        for m in s.msgs.iter().take(5) {
            println!("{}: {}", m.user, m.text);
        }
        assert!(!s.msgs.is_empty(), "sin mensajes");
    }
}
