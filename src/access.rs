//! Acceso a la beta por invitación (ver docs/beta/ACCESS_SYSTEM.md).
//!
//! - Identificador de instalación: 32 bytes aleatorios creados en la primera ejecución
//!   (`instalacion.id`). No usa MAC, disco, CPU ni datos personales.
//! - Autorización: sobre `{datos, firma}` firmado con Ed25519 por la Edge Function; aquí solo
//!   está la clave pública. Se guarda en `licencia-beta.json` y se verifica al iniciar, sin red.
//! - Ambos archivos viven en la carpeta de datos del usuario (no junto al ejecutable): la versión
//!   instalada y la portable comparten la activación y una actualización no la pierde.
//! - Validez 30 días; desde el día 7 se renueva en segundo plano si hay conexión. Si la
//!   invitación se revoca, la renovación falla y el acceso termina al caducar (o al reiniciar
//!   si el servidor responde «revocada»). Nunca se corta una emisión o grabación en curso.

use anyhow::{Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const LICENSE_FILE: &str = "licencia-beta.json";
const REVOKED_FILE: &str = "licencia-beta.revocada.json";
const INSTALL_FILE: &str = "instalacion.id";
const PRODUCT: &str = "multicast-studio";

/// Configuración de compilación (`assets/beta_access.json`). Vacía = sistema de invitaciones
/// desactivado en esta compilación (desarrollo); la beta distribuida debe compilarse configurada.
#[derive(Deserialize, Default, Clone)]
pub struct AccessConfig {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub license_pubkey: String,
    #[serde(default)]
    pub request_info: String,
}

impl AccessConfig {
    pub fn pubkey(&self) -> Option<[u8; 32]> {
        hex::decode(self.license_pubkey.trim()).ok()?.try_into().ok()
    }
    pub fn enabled(&self) -> bool {
        !self.endpoint.trim().is_empty() && self.pubkey().is_some()
    }
}

pub fn config() -> &'static AccessConfig {
    static C: OnceLock<AccessConfig> = OnceLock::new();
    C.get_or_init(|| {
        let mut c: AccessConfig = serde_json::from_str(include_str!("../assets/beta_access.json")).unwrap_or_default();
        // solo en compilaciones de depuración: apuntar a un servidor de pruebas local
        if cfg!(debug_assertions) {
            if let Ok(e) = std::env::var("MCS_ACCESS_ENDPOINT") {
                c.endpoint = e;
            }
            if let Ok(k) = std::env::var("MCS_ACCESS_PUBKEY") {
                c.license_pubkey = k;
            }
        }
        c
    })
}

pub fn data_dir() -> PathBuf {
    crate::config::Config::path().parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn random_hex32() -> Result<String> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut b = [0u8; 32];
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().context("sin generador aleatorio del sistema")?;
    Ok(hex::encode(b))
}

/// Identificador aleatorio de esta instalación (se crea la primera vez y no cambia).
pub fn installation_id(dir: &Path) -> Result<String> {
    let p = dir.join(INSTALL_FILE);
    if let Ok(s) = std::fs::read_to_string(&p) {
        let s = s.trim().to_ascii_lowercase();
        if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(s);
        }
    }
    std::fs::create_dir_all(dir)?;
    let id = random_hex32()?;
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, &id)?;
    std::fs::rename(tmp, &p)?;
    Ok(id)
}

pub fn install_hash(id: &str) -> String {
    hex::encode(Sha256::digest(format!("mcs-install-v1:{id}").as_bytes()))
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct License {
    pub v: u32,
    pub id: String,
    pub activation: String,
    pub install: String,
    pub product: String,
    pub scope: String,
    pub iat: i64,
    pub renew_after: i64,
    pub exp: i64,
}

impl License {
    pub fn needs_renewal(&self, now: i64) -> bool {
        now >= self.renew_after
    }
    pub fn days_left(&self, now: i64) -> i64 {
        (self.exp - now).max(0) / 86400
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LicErr {
    Missing,
    Corrupt,
    BadSignature,
    OtherInstall,
    WrongProduct,
    /// La fecha de Windows es anterior a la de emisión (reloj atrasado).
    Clock,
    /// Firma válida pero caducada: se puede renovar con `activation`.
    Expired(Box<License>),
    /// El servidor indicó que la activación fue retirada.
    Revoked,
}

impl LicErr {
    pub fn message(&self) -> &'static str {
        match self {
            LicErr::Missing => "Esta versión está disponible mediante invitación. Introduce tu código para comenzar.",
            LicErr::Corrupt => "La autorización guardada está dañada. Vuelve a introducir tu código (tus escenas y ajustes no se tocan).",
            LicErr::BadSignature => "La autorización guardada no supera la verificación criptográfica. Vuelve a introducir tu código.",
            LicErr::OtherInstall => "La autorización guardada pertenece a otra instalación. Introduce tu código para activar esta.",
            LicErr::WrongProduct => "La autorización guardada no es de esta beta. Introduce tu código.",
            LicErr::Clock => "La fecha y hora de Windows parecen incorrectas. Corrígelas y vuelve a abrir MultiCast.",
            LicErr::Expired(_) => "Tu autorización caducó. Conéctate a Internet y pulsa «Renovar» (o introduce tu código).",
            LicErr::Revoked => "El acceso de esta instalación a la beta fue retirado. Si crees que es un error, pide un código nuevo.",
        }
    }
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[derive(Deserialize)]
struct Envelope {
    datos: String,
    firma: String,
}

/// Verifica firma, producto, instalación y fechas.
pub fn verify(bytes: &[u8], key: &[u8; 32], install_id: &str, now: i64) -> Result<License, LicErr> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let env: Envelope = serde_json::from_slice(bytes).map_err(|_| LicErr::Corrupt)?;
    let sig: [u8; 64] = hex::decode(env.firma.trim()).ok().and_then(|v| v.try_into().ok()).ok_or(LicErr::Corrupt)?;
    let vk = VerifyingKey::from_bytes(key).map_err(|_| LicErr::BadSignature)?;
    vk.verify_strict(env.datos.as_bytes(), &Signature::from_bytes(&sig)).map_err(|_| LicErr::BadSignature)?;
    let lic: License = serde_json::from_str(&env.datos).map_err(|_| LicErr::Corrupt)?;
    if lic.v != 1 || lic.product != PRODUCT || lic.scope != "beta" {
        return Err(LicErr::WrongProduct);
    }
    if lic.install != install_hash(install_id) {
        return Err(LicErr::OtherInstall);
    }
    if lic.iat > now + 86400 {
        return Err(LicErr::Clock);
    }
    if now >= lic.exp {
        return Err(LicErr::Expired(Box::new(lic)));
    }
    Ok(lic)
}

pub fn load(dir: &Path, key: &[u8; 32], install_id: &str, now: i64) -> Result<License, LicErr> {
    match std::fs::read(dir.join(LICENSE_FILE)) {
        Ok(b) => verify(&b, key, install_id, now),
        Err(_) if dir.join(REVOKED_FILE).exists() => Err(LicErr::Revoked),
        Err(_) => Err(LicErr::Missing),
    }
}

fn save(dir: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let p = dir.join(LICENSE_FILE);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, p)?;
    let _ = std::fs::remove_file(dir.join(REVOKED_FILE));
    Ok(())
}

/// El servidor dijo «revocada»: se aparta la autorización (efecto al reiniciar).
pub fn mark_revoked(dir: &Path) {
    let _ = std::fs::rename(dir.join(LICENSE_FILE), dir.join(REVOKED_FILE));
}

#[derive(Debug, Clone, PartialEq)]
pub enum ApiErr {
    InvalidCode,
    Expired,
    Full,
    Revoked,
    RateLimited,
    Unavailable,
    Offline,
    BadResponse,
}

impl ApiErr {
    pub fn message(&self) -> &'static str {
        match self {
            ApiErr::InvalidCode => "El código no es válido. Revisa que esté bien escrito (los guiones y las mayúsculas dan igual).",
            ApiErr::Expired => "Este código de invitación ha caducado. Pide uno nuevo.",
            ApiErr::Full => "Este código ya se usó en todas las instalaciones permitidas.",
            ApiErr::Revoked => "El acceso de esta instalación fue retirado.",
            ApiErr::RateLimited => "Demasiados intentos. Espera un rato y vuelve a probar.",
            ApiErr::Unavailable => "El servicio de activación no está disponible ahora mismo. Inténtalo más tarde.",
            ApiErr::Offline => "No hay conexión con el servicio de activación. Revisa tu conexión a Internet.",
            ApiErr::BadResponse => "El servidor respondió algo inesperado o con una firma no válida. Inténtalo más tarde.",
        }
    }
}

fn check_endpoint(u: &str) -> Result<(), ApiErr> {
    let l = u.to_ascii_lowercase();
    if l.starts_with("https://") || (cfg!(any(debug_assertions, test)) && l.starts_with("http://127.0.0.1:")) { Ok(()) } else { Err(ApiErr::BadResponse) }
}

fn post(endpoint: &str, body: serde_json::Value) -> Result<serde_json::Value, ApiErr> {
    check_endpoint(endpoint)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .user_agent(format!("MultiCastStudio/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut r = agent.post(endpoint).header("Content-Type", "application/json").send(body.to_string()).map_err(|_| ApiErr::Offline)?;
    let status = r.status().as_u16();
    if status == 429 {
        return Err(ApiErr::RateLimited);
    }
    if status >= 500 {
        return Err(ApiErr::Unavailable);
    }
    let text = r.body_mut().with_config().limit(64 * 1024).read_to_string().map_err(|_| ApiErr::BadResponse)?;
    serde_json::from_str(&text).map_err(|_| ApiErr::BadResponse)
}

/// Respuesta con autorización: se verifica ANTES de guardarla.
fn accept(v: &serde_json::Value, dir: &Path, key: &[u8; 32], install_id: &str) -> Result<License, ApiErr> {
    if v["ok"] != true {
        return Err(match v["error"].as_str() {
            Some("invalid_code") => ApiErr::InvalidCode,
            Some("expired") => ApiErr::Expired,
            Some("full") => ApiErr::Full,
            Some("revoked") => ApiErr::Revoked,
            Some("rate_limited") => ApiErr::RateLimited,
            Some("unavailable") => ApiErr::Unavailable,
            _ => ApiErr::BadResponse,
        });
    }
    let bytes = serde_json::to_vec(&v["license"]).map_err(|_| ApiErr::BadResponse)?;
    let lic = verify(&bytes, key, install_id, now_secs()).map_err(|_| ApiErr::BadResponse)?;
    save(dir, &bytes).map_err(|_| ApiErr::BadResponse)?;
    Ok(lic)
}

pub fn activate(cfg: &AccessConfig, dir: &Path, code: &str) -> Result<License, ApiErr> {
    let key = cfg.pubkey().ok_or(ApiErr::BadResponse)?;
    let install = installation_id(dir).map_err(|_| ApiErr::BadResponse)?;
    let v = post(&cfg.endpoint, serde_json::json!({"action": "activate", "code": code.trim(), "installation_id": install, "client_version": env!("CARGO_PKG_VERSION")}))?;
    accept(&v, dir, &key, &install)
}

/// Renueva la autorización. Si el servidor responde «revocada», se aparta la local.
pub fn renew(cfg: &AccessConfig, dir: &Path, activation: &str) -> Result<License, ApiErr> {
    let key = cfg.pubkey().ok_or(ApiErr::BadResponse)?;
    let install = installation_id(dir).map_err(|_| ApiErr::BadResponse)?;
    let v = post(&cfg.endpoint, serde_json::json!({"action": "renew", "activation_id": activation, "installation_id": install, "client_version": env!("CARGO_PKG_VERSION")}))?;
    let r = accept(&v, dir, &key, &install);
    if r == Err(ApiErr::Revoked) {
        mark_revoked(dir);
    }
    r
}

/// ¿Responde el servicio? (indicador de conexión de la pantalla de activación)
pub fn ping(cfg: &AccessConfig) -> bool {
    post(&cfg.endpoint, serde_json::json!({"action": "ping"})).is_ok_and(|v| v["ok"] == true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::io::{Read, Write};

    fn sk() -> SigningKey {
        SigningKey::from_bytes(&[5u8; 32])
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mcs_acc_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sign(k: &SigningKey, install_id: &str, iat: i64, exp: i64, product: &str) -> Vec<u8> {
        let datos = serde_json::json!({"v": 1, "id": "l1", "activation": "6f1c2c4e-0000-4000-8000-000000000001", "install": install_hash(install_id),
            "product": product, "scope": "beta", "iat": iat, "renew_after": iat + 7 * 86400, "exp": exp})
        .to_string();
        let firma = hex::encode(k.sign(datos.as_bytes()).to_bytes());
        serde_json::to_vec(&serde_json::json!({"datos": datos, "firma": firma})).unwrap()
    }

    #[test]
    fn license_signed_by_edge_function_verifies() {
        // generado por supabase/tests (Edge Function real + firma de Web Crypto)
        let f: serde_json::Value = serde_json::from_str(include_str!("../supabase/tests/fixtures/license_from_edge.json")).unwrap();
        let key: [u8; 32] = hex::decode(f["pubkey"].as_str().unwrap()).unwrap().try_into().unwrap();
        let bytes = serde_json::to_vec(&f["license"]).unwrap();
        let inst = f["installation_id"].as_str().unwrap();
        let datos: serde_json::Value = serde_json::from_str(f["license"]["datos"].as_str().unwrap()).unwrap();
        let iat = datos["iat"].as_i64().unwrap();
        let lic = verify(&bytes, &key, inst, iat + 60).expect("debe verificar");
        assert_eq!(lic.scope, "beta");
        assert!(!lic.needs_renewal(iat + 60) && lic.needs_renewal(iat + 8 * 86400));
        assert!(matches!(verify(&bytes, &key, inst, iat + 31 * 86400), Err(LicErr::Expired(_))));
    }

    #[test]
    fn tampering_and_corruption_are_detected() {
        let k = sk();
        let key = k.verifying_key().to_bytes();
        let id = "a".repeat(64);
        let now = 1_800_000_000;
        let good = sign(&k, &id, now, now + 30 * 86400, PRODUCT);
        assert!(verify(&good, &key, &id, now + 10).is_ok());
        // datos modificados (alargar la caducidad)
        let mut env: serde_json::Value = serde_json::from_slice(&good).unwrap();
        env["datos"] = env["datos"].as_str().unwrap().replace(&format!("\"exp\":{}", now + 30 * 86400), "\"exp\":9999999999").into();
        assert_eq!(verify(&serde_json::to_vec(&env).unwrap(), &key, &id, now), Err(LicErr::BadSignature));
        // firma modificada
        let mut env: serde_json::Value = serde_json::from_slice(&good).unwrap();
        let mut f = env["firma"].as_str().unwrap().to_string();
        f.replace_range(0..2, if &f[0..2] == "00" { "01" } else { "00" });
        env["firma"] = f.into();
        assert_eq!(verify(&serde_json::to_vec(&env).unwrap(), &key, &id, now), Err(LicErr::BadSignature));
        // firmada con otra clave
        assert_eq!(verify(&sign(&SigningKey::from_bytes(&[6u8; 32]), &id, now, now + 100, PRODUCT), &key, &id, now), Err(LicErr::BadSignature));
        // archivo dañado
        assert_eq!(verify(b"{\"datos\": 3", &key, &id, now), Err(LicErr::Corrupt));
        assert_eq!(verify(&good[..good.len() / 2], &key, &id, now), Err(LicErr::Corrupt));
        // otra instalación, otro producto, reloj atrasado, caducada
        assert_eq!(verify(&good, &key, &"b".repeat(64), now), Err(LicErr::OtherInstall));
        assert_eq!(verify(&sign(&k, &id, now, now + 100, "otro"), &key, &id, now), Err(LicErr::WrongProduct));
        assert_eq!(verify(&good, &key, &id, now - 3 * 86400), Err(LicErr::Clock));
        assert!(matches!(verify(&good, &key, &id, now + 31 * 86400), Err(LicErr::Expired(_))));
    }

    #[test]
    fn installation_id_and_license_survive_restart_and_updates() {
        let d = tmp("persist");
        let id1 = installation_id(&d).unwrap();
        assert_eq!(id1.len(), 64);
        assert_eq!(installation_id(&d).unwrap(), id1, "no cambia entre arranques");
        let k = sk();
        let now = now_secs();
        save(&d, &sign(&k, &id1, now, now + 30 * 86400, PRODUCT)).unwrap();
        // «reinicio» / otra copia del ejecutable (instalada o portable): solo depende de la carpeta de datos
        assert!(load(&d, &k.verifying_key().to_bytes(), &installation_id(&d).unwrap(), now).is_ok());
        // sin Internet no hace falta nada más: load() no usa la red
        mark_revoked(&d);
        assert_eq!(load(&d, &k.verifying_key().to_bytes(), &id1, now), Err(LicErr::Revoked));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(load(&d, &k.verifying_key().to_bytes(), &id1, now), Err(LicErr::Missing));
    }

    /// Servidor de pruebas que responde como la Edge Function (firma con la clave de prueba).
    fn mock(responses: Vec<(u16, serde_json::Value)>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/functions/v1/multicast-beta-activate", l.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for (code, body) in responses {
                let Ok((mut s, _)) = l.accept() else { return };
                // leer la petición entera (cabeceras + cuerpo) antes de responder
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let Ok(n) = s.read(&mut buf) else { break };
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let len = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                        if req.len() >= h + 4 + len {
                            break;
                        }
                    }
                }
                let b = body.to_string();
                let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len());
            }
        });
        url
    }

    fn cfg(endpoint: &str) -> AccessConfig {
        AccessConfig { endpoint: endpoint.into(), license_pubkey: hex::encode(sk().verifying_key().to_bytes()), request_info: String::new() }
    }

    #[test]
    fn client_maps_server_answers() {
        let d = tmp("client");
        let id = installation_id(&d).unwrap();
        let now = now_secs();
        let lic: serde_json::Value = serde_json::from_slice(&sign(&sk(), &id, now, now + 30 * 86400, PRODUCT)).unwrap();
        let wrong: serde_json::Value = serde_json::from_slice(&sign(&SigningKey::from_bytes(&[9u8; 32]), &id, now, now + 100, PRODUCT)).unwrap();
        let url = mock(vec![
            (200, serde_json::json!({"ok": false, "error": "invalid_code"})),
            (200, serde_json::json!({"ok": false, "error": "expired"})),
            (200, serde_json::json!({"ok": false, "error": "full"})),
            (429, serde_json::json!({"ok": false, "error": "rate_limited"})),
            (503, serde_json::json!({"ok": false, "error": "unavailable"})),
            (200, serde_json::json!({"ok": true, "license": wrong})),
            (200, serde_json::json!({"ok": true, "license": lic.clone()})),
            (200, serde_json::json!({"ok": true, "license": lic})),
            (200, serde_json::json!({"ok": false, "error": "revoked"})),
            (200, serde_json::json!({"ok": true, "service": "multicast-beta"})),
        ]);
        let c = cfg(&url);
        let code = "MCS-AAAAA-BBBBB-CCCCC-DDDDD-EEEEE";
        assert_eq!(activate(&c, &d, code), Err(ApiErr::InvalidCode));
        assert_eq!(activate(&c, &d, code), Err(ApiErr::Expired));
        assert_eq!(activate(&c, &d, code), Err(ApiErr::Full));
        assert_eq!(activate(&c, &d, code), Err(ApiErr::RateLimited));
        assert_eq!(activate(&c, &d, code), Err(ApiErr::Unavailable));
        assert_eq!(activate(&c, &d, code), Err(ApiErr::BadResponse), "firma de otra clave: se rechaza");
        assert_eq!(load(&d, &sk().verifying_key().to_bytes(), &id, now), Err(LicErr::Missing), "nada se guardó todavía");
        let l = activate(&c, &d, code).expect("activación válida");
        assert!(load(&d, &sk().verifying_key().to_bytes(), &id, now).is_ok(), "guardada y verificable sin red");
        assert!(renew(&c, &d, &l.activation).is_ok());
        assert_eq!(renew(&c, &d, &l.activation), Err(ApiErr::Revoked));
        assert_eq!(load(&d, &sk().verifying_key().to_bytes(), &id, now), Err(LicErr::Revoked), "revocada: efecto al reiniciar");
        assert!(ping(&c));
        // sin Internet / servicio caído: error de conexión, nada se borra
        let off = cfg("http://127.0.0.1:9/x");
        assert_eq!(activate(&off, &d, code), Err(ApiErr::Offline));
        assert!(!ping(&off));
        assert_eq!(activate(&cfg("http://ejemplo.invalid/x"), &d, code), Err(ApiErr::BadResponse), "solo https");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Extremo a extremo con la Edge Function y la migración reales (Postgres embebido):
    /// `node supabase/tests/e2e_server.mjs` y luego
    /// `MCS_E2E=<ruta del json que imprime> cargo test e2e_against_edge_function -- --ignored`
    #[test]
    #[ignore]
    fn e2e_against_edge_function() {
        let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(std::env::var("MCS_E2E").unwrap()).unwrap()).unwrap();
        let c = AccessConfig { endpoint: info["endpoint"].as_str().unwrap().into(), license_pubkey: info["pubkey"].as_str().unwrap().into(), request_info: String::new() };
        let code = info["code"].as_str().unwrap();
        let (a, b, x) = (tmp("e2e_a"), tmp("e2e_b"), tmp("e2e_c"));
        assert!(ping(&c));
        assert_eq!(activate(&c, &a, "MCS-00000-00000-00000-00000-00000"), Err(ApiErr::InvalidCode));
        let la = activate(&c, &a, code).expect("primera activación");
        let la2 = activate(&c, &a, &code.to_lowercase()).expect("reintento");
        assert_eq!(la.activation, la2.activation, "el reintento no consume otra plaza");
        activate(&c, &b, code).expect("segunda instalación (2 plazas)");
        assert_eq!(activate(&c, &x, code), Err(ApiErr::Full));
        assert!(renew(&c, &a, &la.activation).is_ok());
        let key = c.pubkey().unwrap();
        assert!(load(&a, &key, &installation_id(&a).unwrap(), now_secs()).is_ok());
        for d in [a, b, x] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
