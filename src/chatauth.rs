//! Escribir en el chat: inicio de sesión en Twitch (código de dispositivo, sin secreto) y Kick
//! (OAuth con PKCE y redirección a localhost), y envío de mensajes por sus API oficiales.
//! Las sesiones se guardan cifradas con DPAPI (solo este usuario de Windows puede leerlas).

use crate::chat::{Notify, Platform};
use crate::config::{ChatApps, ChatCfg, dpapi};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod keys {
    include!(concat!(env!("OUT_DIR"), "/chat_keys.rs"));
}

fn unmask(k: (&[u8], &[u8])) -> String {
    String::from_utf8(k.0.iter().zip(k.1).map(|(a, b)| a ^ b).collect()).unwrap_or_default()
}

/// Apps propias del desarrollador incluidas al compilar (vacías si no se dieron).
pub fn builtin() -> ChatApps {
    ChatApps { twitch_client_id: unmask(keys::TWITCH_ID), kick_client_id: unmask(keys::KICK_ID), kick_secret: unmask(keys::KICK_SECRET), ..Default::default() }
}

/// Las del usuario si las puso; si no, las incluidas.
pub fn effective(user: &ChatApps) -> ChatApps {
    let b = builtin();
    let pick = |u: &str, b: String| if u.trim().is_empty() { b } else { u.trim().to_string() };
    let kick_user = !user.kick_client_id.trim().is_empty();
    ChatApps {
        twitch_client_id: pick(&user.twitch_client_id, b.twitch_client_id),
        kick_client_id: pick(&user.kick_client_id, b.kick_client_id),
        // el secreto va con su ID: no mezclar el ID del usuario con el secreto incluido
        kick_secret: if kick_user { user.kick_secret.trim().to_string() } else { b.kick_secret },
        ..Default::default()
    }
}
/// Dirección de vuelta registrada en la app de Kick.
pub const KICK_REDIRECT: &str = "http://localhost:53682/callback";
const KICK_PORT: u16 = 53682;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Token {
    pub access: String,
    pub refresh: String,
    pub user_id: String,
    pub login: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sessions {
    pub twitch: Option<Token>,
    pub kick: Option<Token>,
}

#[derive(Clone, Debug, Default)]
pub enum Login {
    #[default]
    Idle,
    /// Esperando al navegador (texto, y para Twitch: enlace + código a introducir).
    Waiting(String, Option<(String, String)>),
    Error(String),
}

#[derive(Default)]
pub struct Inner {
    pub s: Sessions,
    pub twitch: Login,
    pub kick: Login,
    /// Último resultado de un envío (para mostrarlo bajo la barra).
    pub last: Option<(String, bool, Instant)>,
    /// canal → id de usuario del emisor
    ids: HashMap<String, String>,
    /// Datos de emisión traídos de la cuenta, para que la app cree/actualice el destino.
    pub pending: Vec<StreamInfo>,
}

/// Servidor, clave y canal de la cuenta conectada.
#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub platform: Platform,
    pub server: String,
    pub key: String,
    pub channel: String,
}

impl Inner {
    pub fn clone_login(&self, p: Platform) -> Login {
        if p == Platform::Twitch { self.twitch.clone() } else { self.kick.clone() }
    }
    pub fn set(&mut self, p: Platform, l: Login) {
        if p == Platform::Twitch {
            self.twitch = l;
        } else {
            self.kick = l;
        }
    }
}

#[derive(Clone)]
pub struct Auth(pub Arc<Mutex<Inner>>);

fn file() -> std::path::PathBuf {
    crate::access::data_dir().join("sesiones-chat.dat")
}

/// Un solo agente para toda la app: reutiliza la conexión TLS (cada mensaje no paga el saludo).
fn shared_agent() -> &'static ureq::Agent {
    static A: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    A.get_or_init(agent)
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&")
}

/// (estado HTTP, JSON)
fn post_form(url: &str, body: &str) -> Result<(u16, serde_json::Value), String> {
    let mut r = shared_agent().post(url).header("Content-Type", "application/x-www-form-urlencoded").send(body.to_string()).map_err(|e| e.to_string())?;
    let st = r.status().as_u16();
    let t = r.body_mut().read_to_string().unwrap_or_default();
    Ok((st, serde_json::from_str(&t).unwrap_or(serde_json::Value::Null)))
}

fn b64url(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

impl Auth {
    pub fn load() -> Self {
        let s = std::fs::read_to_string(file()).ok().and_then(|h| dpapi::decrypt_hex(h.trim())).and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        Self(Arc::new(Mutex::new(Inner { s, ..Default::default() })))
    }

    fn save(&self) {
        let j = serde_json::to_string(&self.0.lock().s).unwrap_or_default();
        if let Ok(h) = dpapi::encrypt_hex(&j) {
            let _ = std::fs::write(file(), h);
        }
    }

    pub fn logged(&self, p: Platform) -> Option<String> {
        let g = self.0.lock();
        match p {
            Platform::Twitch => g.s.twitch.as_ref().map(|t| t.login.clone()),
            Platform::Kick => g.s.kick.as_ref().map(|t| t.login.clone()),
            _ => None,
        }
    }

    pub fn logout(&self, p: Platform) {
        {
            let mut g = self.0.lock();
            match p {
                Platform::Twitch => (g.s.twitch, g.twitch) = (None, Login::Idle),
                Platform::Kick => (g.s.kick, g.kick) = (None, Login::Idle),
                _ => {}
            }
            g.ids.clear();
        }
        self.save();
    }

    fn set_login(&self, p: Platform, l: Login, n: &Notify) {
        match p {
            Platform::Twitch => self.0.lock().twitch = l,
            _ => self.0.lock().kick = l,
        }
        n();
    }

    // ------------------------------------------------------------ Twitch

    pub fn login_twitch(&self, client_id: String, n: Notify) {
        let me = self.clone();
        std::thread::spawn(move || {
            let r = me.twitch_device(&client_id, &n);
            match r {
                Ok(t) => {
                    me.0.lock().s.twitch = Some(t);
                    me.save();
                    me.fetch_stream(Platform::Twitch, &ChatApps { twitch_client_id: client_id.clone(), ..Default::default() });
                    me.set_login(Platform::Twitch, Login::Idle, &n);
                }
                Err(e) => me.set_login(Platform::Twitch, Login::Error(e), &n),
            }
        });
    }

    fn twitch_device(&self, cid: &str, n: &Notify) -> Result<Token, String> {
        if cid.is_empty() {
            return Err("falta el ID de cliente de Twitch (Opciones → Apps de desarrollador)".into());
        }
        let scopes = "user:write:chat channel:read:stream_key";
        let (_, v) = post_form("https://id.twitch.tv/oauth2/device", &form(&[("client_id", cid), ("scopes", scopes)]))?;
        let dev = v["device_code"].as_str().ok_or(format!("Twitch: {}", v["message"].as_str().unwrap_or("no dio código")))?.to_string();
        let uri = v["verification_uri"].as_str().unwrap_or("https://www.twitch.tv/activate").to_string();
        let code = v["user_code"].as_str().unwrap_or_default().to_string();
        let every = v["interval"].as_u64().unwrap_or(5).max(1);
        crate::app::open_url(&uri);
        self.set_login(Platform::Twitch, Login::Waiting("Autoriza en el navegador".into(), Some((uri, code))), n);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(v["expires_in"].as_u64().unwrap_or(1800)) {
            std::thread::sleep(Duration::from_secs(every));
            if matches!(self.0.lock().twitch, Login::Idle) {
                return Err("cancelado".into());
            }
            let (st, v) = post_form(
                "https://id.twitch.tv/oauth2/token",
                &form(&[("client_id", cid), ("scopes", scopes), ("device_code", &dev), ("grant_type", "urn:ietf:params:oauth:grant-type:device_code")]),
            )?;
            if st == 200 {
                let mut t = Token { access: v["access_token"].as_str().unwrap_or_default().into(), refresh: v["refresh_token"].as_str().unwrap_or_default().into(), ..Default::default() };
                let (_, u) = twitch_get(cid, &t.access, "https://api.twitch.tv/helix/users")?;
                t.user_id = u["data"][0]["id"].as_str().unwrap_or_default().into();
                t.login = u["data"][0]["login"].as_str().unwrap_or_default().into();
                return Ok(t);
            }
            let msg = v["message"].as_str().unwrap_or_default();
            if msg != "authorization_pending" && msg != "slow_down" {
                return Err(format!("Twitch: {msg}"));
            }
        }
        Err("se acabó el tiempo para autorizar".into())
    }

    fn twitch_refresh(&self, cid: &str) -> Result<(), String> {
        let rt = self.0.lock().s.twitch.as_ref().map(|t| t.refresh.clone()).unwrap_or_default();
        let (st, v) = post_form("https://id.twitch.tv/oauth2/token", &form(&[("client_id", cid), ("grant_type", "refresh_token"), ("refresh_token", &rt)]))?;
        if st != 200 {
            // un fallo del servidor (500, límite de peticiones…) no es una sesión caducada
            if !matches!(st, 400 | 401 | 403) {
                return Err(format!("Twitch no responde bien ahora ({st}): inténtalo en un momento"));
            }
            {
                let mut g = self.0.lock();
                // otro hilo la renovó mientras tanto: la clave vieja ya no vale, pero la sesión sí
                if g.s.twitch.as_ref().is_some_and(|t| t.refresh != rt) {
                    return Ok(());
                }
                g.s.twitch = None;
            }
            self.save();
            return Err("la sesión de Twitch caducó: inicia sesión otra vez".into());
        }
        if let Some(t) = self.0.lock().s.twitch.as_mut() {
            t.access = v["access_token"].as_str().unwrap_or_default().into();
            if let Some(r) = v["refresh_token"].as_str() {
                t.refresh = r.into();
            }
        }
        self.save();
        Ok(())
    }

    fn twitch_send(&self, cid: &str, channel: &str, text: &str) -> Result<(), String> {
        for attempt in 0..2 {
            let Some(t) = self.0.lock().s.twitch.clone() else { return Err("no has iniciado sesión en Twitch".into()) };
            let key = format!("t:{channel}");
            let cached = self.0.lock().ids.get(&key).cloned();
            let bid = match cached {
                Some(b) => b,
                None => {
                    let (st, u) = twitch_get(cid, &t.access, &format!("https://api.twitch.tv/helix/users?login={}", enc(channel)))?;
                    if st == 401 && attempt == 0 {
                        self.twitch_refresh(cid)?;
                        continue;
                    }
                    let b = u["data"][0]["id"].as_str().ok_or("canal de Twitch no encontrado")?.to_string();
                    self.0.lock().ids.insert(key, b.clone());
                    b
                }
            };
            let body = serde_json::json!({"broadcaster_id": bid, "sender_id": t.user_id, "message": text});
            let mut r = shared_agent()
                .post("https://api.twitch.tv/helix/chat/messages")
                .header("Authorization", &format!("Bearer {}", t.access))
                .header("Client-Id", cid)
                .header("Content-Type", "application/json")
                .send(body.to_string())
                .map_err(|e| e.to_string())?;
            let st = r.status().as_u16();
            let v: serde_json::Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default();
            if st == 401 && attempt == 0 {
                self.twitch_refresh(cid)?;
                continue;
            }
            if st != 200 {
                return Err(format!("Twitch: {}", v["message"].as_str().unwrap_or("error al enviar")));
            }
            if v["data"][0]["is_sent"] == false {
                return Err(format!("Twitch no lo publicó: {}", v["data"][0]["drop_reason"]["message"].as_str().unwrap_or("motivo desconocido")));
            }
            return Ok(());
        }
        Err("Twitch rechazó la sesión".into())
    }

    // ------------------------------------------------------------ Kick

    pub fn login_kick(&self, client_id: String, secret: String, n: Notify) {
        let me = self.clone();
        std::thread::spawn(move || match me.kick_oauth(&client_id, &secret, &n) {
            Ok(t) => {
                me.0.lock().s.kick = Some(t);
                me.save();
                me.fetch_stream(Platform::Kick, &ChatApps { kick_client_id: client_id.clone(), kick_secret: secret.clone(), ..Default::default() });
                me.set_login(Platform::Kick, Login::Idle, &n);
            }
            Err(e) => me.set_login(Platform::Kick, Login::Error(e), &n),
        });
    }

    fn kick_oauth(&self, cid: &str, secret: &str, n: &Notify) -> Result<Token, String> {
        if cid.is_empty() || secret.is_empty() {
            return Err("faltan el ID de cliente y el secreto de Kick (Opciones → Apps de desarrollador)".into());
        }
        let verifier = crate::access::random_hex32().map_err(|e| e.to_string())? + &crate::access::random_hex32().map_err(|e| e.to_string())?;
        let state = crate::access::random_hex32().map_err(|e| e.to_string())?;
        let challenge = {
            use sha2::Digest;
            b64url(&sha2::Sha256::digest(verifier.as_bytes()))
        };
        // localhost puede resolverse a IPv4 o IPv6: escuchar en las dos
        let listeners: Vec<std::net::TcpListener> = ["127.0.0.1", "[::1]"].iter().filter_map(|h| std::net::TcpListener::bind(format!("{h}:{KICK_PORT}")).ok()).collect();
        if listeners.is_empty() {
            return Err(format!("el puerto {KICK_PORT} está ocupado"));
        }
        for l in &listeners {
            let _ = l.set_nonblocking(true);
        }
        let url = format!(
            "https://id.kick.com/oauth/authorize?client_id={}&response_type=code&redirect_uri={}&state={state}&scope={}&code_challenge={challenge}&code_challenge_method=S256",
            enc(cid),
            enc(KICK_REDIRECT),
            enc("user:read chat:write channel:read streamkey:read")
        );
        crate::app::open_url(&url);
        self.set_login(Platform::Kick, Login::Waiting("Autoriza en el navegador".into(), None), n);
        let t0 = Instant::now();
        let code = 'wait: loop {
            if t0.elapsed() > Duration::from_secs(300) {
                return Err("se acabó el tiempo para autorizar".into());
            }
            if matches!(self.0.lock().kick, Login::Idle) {
                return Err("cancelado".into());
            }
            for l in &listeners {
                let Ok((mut s, _)) = l.accept() else { continue };
                let _ = s.set_nonblocking(false);
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let mut line = String::new();
                let _ = BufReader::new(&s).read_line(&mut line);
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_string();
                let q: HashMap<String, String> = path
                    .split_once('?')
                    .map(|(_, q)| q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), urldecode(v))).collect())
                    .unwrap_or_default();
                let ok = q.get("state") == Some(&state) && q.contains_key("code");
                let html = if ok { "Listo: MultiCast Studio ya puede escribir en tu chat de Kick. Puedes cerrar esta pestaña." } else { "No se pudo iniciar sesión. Vuelve a MultiCast Studio e inténtalo otra vez." };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<html><body style=\"font-family:sans-serif;background:#1c1c1e;color:#ddd;padding:40px\">{html}</body></html>");
                if ok {
                    break 'wait q["code"].clone();
                }
                if let Some(e) = q.get("error") {
                    return Err(format!("Kick: {e}"));
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let (st, v) = post_form(
            "https://id.kick.com/oauth/token",
            &form(&[("code", &code), ("client_id", cid), ("client_secret", secret), ("redirect_uri", KICK_REDIRECT), ("grant_type", "authorization_code"), ("code_verifier", &verifier)]),
        )?;
        if st != 200 {
            return Err(format!("Kick rechazó el inicio de sesión ({st}): {}", v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("")));
        }
        let mut t = Token { access: v["access_token"].as_str().unwrap_or_default().into(), refresh: v["refresh_token"].as_str().unwrap_or_default().into(), ..Default::default() };
        let mut r = shared_agent().get("https://api.kick.com/public/v1/users").header("Authorization", &format!("Bearer {}", t.access)).call().map_err(|e| e.to_string())?;
        let u: serde_json::Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default();
        t.user_id = u["data"][0]["user_id"].as_u64().map(|x| x.to_string()).unwrap_or_default();
        t.login = u["data"][0]["name"].as_str().unwrap_or_default().into();
        Ok(t)
    }

    fn kick_refresh(&self, apps: &ChatApps) -> Result<(), String> {
        let rt = self.0.lock().s.kick.as_ref().map(|t| t.refresh.clone()).unwrap_or_default();
        let (st, v) = post_form(
            "https://id.kick.com/oauth/token",
            &form(&[("refresh_token", &rt), ("client_id", &apps.kick_client_id), ("client_secret", &apps.kick_secret), ("grant_type", "refresh_token")]),
        )?;
        if st != 200 {
            // un fallo del servidor (500, límite de peticiones…) no es una sesión caducada
            if !matches!(st, 400 | 401 | 403) {
                return Err(format!("Kick no responde bien ahora ({st}): inténtalo en un momento"));
            }
            {
                let mut g = self.0.lock();
                // otro hilo la renovó mientras tanto: la clave vieja ya no vale, pero la sesión sí
                if g.s.kick.as_ref().is_some_and(|t| t.refresh != rt) {
                    return Ok(());
                }
                g.s.kick = None;
            }
            self.save();
            return Err("la sesión de Kick caducó: inicia sesión otra vez".into());
        }
        if let Some(t) = self.0.lock().s.kick.as_mut() {
            t.access = v["access_token"].as_str().unwrap_or_default().into();
            if let Some(r) = v["refresh_token"].as_str() {
                t.refresh = r.into();
            }
        }
        self.save();
        Ok(())
    }

    /// Id de usuario del dueño de un canal de Kick (se guarda).
    fn kick_id(&self, channel: &str) -> Result<String, String> {
        let key = format!("k:{channel}");
        let cached = self.0.lock().ids.get(&key).cloned();
        if let Some(b) = cached {
            return Ok(b);
        }
        let mut r = shared_agent()
            .get(format!("https://kick.com/api/v2/channels/{channel}"))
            .header("User-Agent", "Mozilla/5.0")
            .header("Accept", "application/json")
            .call()
            .map_err(|e| e.to_string())?;
        let v: serde_json::Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).map_err(|_| "canal de Kick no encontrado".to_string())?;
        let b = v["user_id"].as_u64().ok_or("canal de Kick no encontrado")?.to_string();
        self.0.lock().ids.insert(key, b.clone());
        Ok(b)
    }

    fn kick_send(&self, apps: &ChatApps, channel: &str, text: &str) -> Result<(), String> {
        let bid = self.kick_id(channel)?;
        for attempt in 0..2 {
            let Some(t) = self.0.lock().s.kick.clone() else { return Err("no has iniciado sesión en Kick".into()) };
            let body = serde_json::json!({"broadcaster_user_id": bid.parse::<u64>().unwrap_or(0), "content": text, "type": "user"});
            let mut r = shared_agent()
                .post("https://api.kick.com/public/v1/chat")
                .header("Authorization", &format!("Bearer {}", t.access))
                .header("Content-Type", "application/json")
                .send(body.to_string())
                .map_err(|e| e.to_string())?;
            let st = r.status().as_u16();
            let v: serde_json::Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default();
            if st == 401 && attempt == 0 {
                self.kick_refresh(apps)?;
                continue;
            }
            if st != 200 {
                return Err(format!("Kick ({st}): {}", v["message"].as_str().unwrap_or("error al enviar")));
            }
            if v["data"]["is_sent"] == false {
                return Err("Kick no publicó el mensaje".into());
            }
            return Ok(());
        }
        Err("Kick rechazó la sesión".into())
    }

    // ------------------------------------------------------------ datos de emisión

    /// Trae servidor y clave de emisión de la cuenta y los deja en `pending` (o el error en `last`).
    pub fn fetch_stream(&self, p: Platform, apps: &ChatApps) {
        let r = match p {
            Platform::Twitch => self.twitch_stream(&apps.twitch_client_id),
            Platform::Kick => self.kick_stream(apps),
            _ => return,
        };
        let mut g = self.0.lock();
        match r {
            Ok(i) => g.pending.push(i),
            Err(e) => g.last = Some((format!("{}: no se pudo traer la clave de emisión ({e})", p.name()), false, Instant::now())),
        }
    }

    fn twitch_stream(&self, cid: &str) -> Result<StreamInfo, String> {
        for attempt in 0..2 {
            let Some(t) = self.0.lock().s.twitch.clone() else { return Err("sin sesión".into()) };
            let (st, v) = twitch_get(cid, &t.access, &format!("https://api.twitch.tv/helix/streams/key?broadcaster_id={}", t.user_id))?;
            if st == 401 && attempt == 0 {
                self.twitch_refresh(cid)?;
                continue;
            }
            let key = v["data"][0]["stream_key"].as_str().ok_or_else(|| v["message"].as_str().unwrap_or("vuelve a iniciar sesión para dar permiso").to_string())?;
            return Ok(StreamInfo { platform: Platform::Twitch, server: crate::config::Platform::Twitch.default_server().into(), key: key.into(), channel: t.login });
        }
        Err("Twitch rechazó la sesión".into())
    }

    fn kick_stream(&self, apps: &ChatApps) -> Result<StreamInfo, String> {
        for attempt in 0..2 {
            let Some(t) = self.0.lock().s.kick.clone() else { return Err("sin sesión".into()) };
            let mut r = shared_agent().get("https://api.kick.com/public/v1/channels").header("Authorization", &format!("Bearer {}", t.access)).call().map_err(|e| e.to_string())?;
            let st = r.status().as_u16();
            let v: serde_json::Value = serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default();
            if st == 401 && attempt == 0 {
                self.kick_refresh(apps)?;
                continue;
            }
            let c = &v["data"][0];
            let key = c["stream"]["key"].as_str().filter(|k| !k.is_empty()).ok_or("Kick no dio la clave: activa «Leer clave de retransmisión» en tu app de Kick y vuelve a iniciar sesión")?;
            let mut server = c["stream"]["url"].as_str().unwrap_or_default().trim_end_matches('/').to_string();
            if !server.is_empty() && !server.ends_with("/app") {
                server.push_str("/app");
            }
            return Ok(StreamInfo { platform: Platform::Kick, server, key: key.into(), channel: c["slug"].as_str().unwrap_or(&t.login).to_string() });
        }
        Err("Kick rechazó la sesión".into())
    }

    // ------------------------------------------------------------ envío

    /// Envía `text` a las plataformas indicadas (en otro hilo); el resultado queda en `last`.
    /// Mientras se escribe: deja resueltos los ids de los canales y la conexión abierta, para
    /// que al pulsar Enviar solo quede la petición del mensaje.
    pub fn warm(&self, chans: ChatCfg) {
        let me = self.clone();
        std::thread::spawn(move || {
            let chans = chans.normalized();
            if !chans.kick.is_empty() && me.logged(Platform::Kick).is_some() {
                let _ = me.kick_id(&chans.kick);
                if let Ok(mut r) = shared_agent().get("https://api.kick.com/public/v1/chat").call() {
                    let _ = r.body_mut().read_to_string();
                }
            }
            let tw = me.0.lock().s.twitch.clone();
            if !chans.twitch.is_empty()
                && let Some(t) = tw
            {
                let key = format!("t:{}", chans.twitch);
                let cached = me.0.lock().ids.contains_key(&key);
                if !cached {
                    let cid = effective(&ChatApps::default()).twitch_client_id;
                    if let Ok((200, u)) = twitch_get(&cid, &t.access, &format!("https://api.twitch.tv/helix/users?login={}", enc(&chans.twitch)))
                        && let Some(id) = u["data"][0]["id"].as_str()
                    {
                        me.0.lock().ids.insert(key, id.to_string());
                    }
                }
            }
        });
    }

    pub fn send(&self, to: Vec<Platform>, apps: ChatApps, chans: ChatCfg, text: String, n: Notify) {
        let me = self.clone();
        std::thread::spawn(move || {
            let chans = chans.normalized();
            let apps = effective(&apps);
            let cid = apps.twitch_client_id.clone();
            // a cada plataforma en paralelo: el tiempo total es el de la más lenta, no la suma
            let handles: Vec<_> = to
                .into_iter()
                .map(|p| {
                    let (me, apps, chans, text, cid) = (me.clone(), apps.clone(), chans.clone(), text.clone(), cid.clone());
                    std::thread::spawn(move || {
                        let t0 = Instant::now();
                        let r = match p {
                            Platform::Twitch if chans.twitch.is_empty() => Err("pon tu canal de Twitch en Opciones".into()),
                            Platform::Twitch => me.twitch_send(&cid, &chans.twitch, &text),
                            Platform::Kick if chans.kick.is_empty() => Err("pon tu canal de Kick en Opciones".into()),
                            Platform::Kick => me.kick_send(&apps, &chans.kick, &text),
                            _ => Err(format!("{} es solo lectura", p.name())),
                        };
                        crate::output::log_to_file(&format!("[CHAT] envío a {}: {} ms{}", p.name(), t0.elapsed().as_millis(), if r.is_ok() { "" } else { " (error)" }));
                        (p, r)
                    })
                })
                .collect();
            let mut errs = Vec::new();
            let mut sent = Vec::new();
            for h in handles {
                if let Ok((p, r)) = h.join() {
                    match r {
                        Ok(()) => sent.push(p.name()),
                        Err(e) => errs.push(e),
                    }
                }
            }
            let msg = if errs.is_empty() { format!("Enviado a {}", sent.join(", ")) } else { errs.join(" · ") };
            me.0.lock().last = Some((msg, errs.is_empty(), Instant::now()));
            n();
        });
    }
}

fn twitch_get(cid: &str, token: &str, url: &str) -> Result<(u16, serde_json::Value), String> {
    let mut r = shared_agent().get(url).header("Authorization", &format!("Bearer {token}")).header("Client-Id", cid).call().map_err(|e| e.to_string())?;
    let st = r.status().as_u16();
    Ok((st, serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default()))
}

fn urldecode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Enviar a Kick con el canal sin cachear dejaba el cerrojo tomado y se colgaba la app entera.
    /// Sin sesión, debe responder con un error en vez de quedarse bloqueado. Necesita red.
    /// Cuánto tarda una petición a la API de Kick con conexión nueva y reutilizada. Necesita red.
    #[test]
    #[ignore]
    fn send_latency() {
        for i in 0..3 {
            let t = Instant::now();
            let _ = agent().post("https://api.kick.com/public/v1/chat").send("{}");
            println!("agente nuevo #{i}: {} ms", t.elapsed().as_millis());
        }
        let a = shared_agent();
        for i in 0..4 {
            let t = Instant::now();
            if let Ok(mut r) = a.post("https://api.kick.com/public/v1/chat").send("{}") {
                let _ = r.body_mut().read_to_string();
            }
            println!("agente reutilizado #{i}: {} ms", t.elapsed().as_millis());
        }
    }

    /// Con sesión de Twitch y Kick, escribir (warm) y enviar a las dos no deben dejar el cerrojo
    /// tomado: la interfaz lo pide en cada fotograma. Necesita red (los tokens son falsos).
    #[test]
    #[ignore]
    fn warm_and_send_never_block_the_ui() {
        let a = Auth(Arc::new(Mutex::new(Inner::default())));
        let tok = |l: &str| Some(Token { access: "x".into(), refresh: "x".into(), user_id: "1".into(), login: l.into() });
        a.0.lock().s.twitch = tok("prueba");
        a.0.lock().s.kick = tok("prueba");
        let chans = ChatCfg { twitch: "xqc".into(), kick: "xqc".into(), ..Default::default() };
        a.warm(chans.clone());
        a.send(vec![Platform::Twitch, Platform::Kick], ChatApps::default(), chans, "hola".into(), Arc::new(|| {}));
        // como la interfaz: pedir el cerrojo muchas veces mientras trabajan los hilos
        let t = Instant::now();
        let mut worst = std::time::Duration::ZERO;
        while t.elapsed() < std::time::Duration::from_secs(8) {
            let t0 = Instant::now();
            let g = a.0.try_lock_for(std::time::Duration::from_secs(3));
            assert!(g.is_some(), "la interfaz se quedaría colgada: el cerrojo no se suelta");
            drop(g);
            worst = worst.max(t0.elapsed());
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        println!("espera máxima del cerrojo: {} ms · resultado: {:?}", worst.as_millis(), a.0.lock().last.as_ref().map(|l| l.0.clone()));
        assert!(worst < std::time::Duration::from_millis(50), "la interfaz se trabaría {} ms", worst.as_millis());
    }

    #[test]
    #[ignore]
    fn kick_send_does_not_deadlock() {
        let a = Auth(Arc::new(Mutex::new(Inner::default())));
        let (tx, rx) = std::sync::mpsc::channel();
        let a2 = a.clone();
        std::thread::spawn(move || {
            let _ = tx.send(a2.kick_send(&ChatApps::default(), "xqc", "hola"));
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("kick_send se quedó bloqueado");
        println!("resultado: {r:?}");
        // la interfaz debe poder tomar el cerrojo
        assert!(a.0.try_lock().is_some());
        assert!(r.is_err());
    }

    #[test]
    fn helpers() {
        // RFC 7636, apéndice B
        use sha2::Digest;
        assert_eq!(b64url(&sha2::Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(urldecode("a%20b+c%3D"), "a b c=");
        assert_eq!(enc("user:read chat:write"), "user%3Aread%20chat%3Awrite");
    }
}
