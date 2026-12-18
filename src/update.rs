//! Actualizaciones asistidas.
//!
//! - `latest.json` es un sobre `{ "datos": "<manifiesto JSON>", "firma": "<hex>" }`: la firma
//!   Ed25519 de `datos` se comprueba con la clave pública incluida en el ejecutable.
//! - El manifiesto firmado lleva la versión, las notas, la URL, el tamaño y el SHA-256 del
//!   instalador: así la firma autentica también el instalador (HTTPS y un hash publicado al lado
//!   no bastan: quien controle el servidor podría cambiar los dos).
//! - La descarga se reanuda si se corta (`.part` + `Range`) y solo se da por buena si el tamaño y
//!   el SHA-256 coinciden. Nada se ejecuta solo: el usuario elige instalar y el instalador se abre
//!   después de cerrar la app (y nunca con una emisión o grabación activa).

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Canal por defecto. Mientras el repositorio sea privado esta URL no es accesible sin token:
/// ver docs/beta/UPDATES.md (se puede cambiar con `MCS_UPDATE_URL`).
pub const DEFAULT_URL: &str = "https://github.com/Tecnikero/multicast-studio/releases/latest/download/latest.json";

/// Clave pública Ed25519 de firma de versiones (la privada NO está en el repositorio).
const PUBKEY_HEX: &str = include_str!("../assets/update_pubkey.hex");

const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_INSTALLER: u64 = 1 << 30;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub version: String,
    /// Resumen de cambios (texto).
    pub notes: String,
    /// Nombre del archivo del instalador (sin carpetas).
    pub file: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
pub struct Envelope {
    pub datos: String,
    pub firma: String,
}

pub fn url() -> String {
    std::env::var("MCS_UPDATE_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| DEFAULT_URL.to_string())
}

fn pubkey() -> Result<[u8; 32]> {
    let v = hex::decode(PUBKEY_HEX.trim()).context("clave pública mal formada")?;
    v.try_into().map_err(|_| anyhow!("la clave pública debe tener 32 bytes"))
}

/// HTTPS obligatorio. En pruebas (compilación de depuración) se admite http a 127.0.0.1.
fn check_scheme(u: &str) -> Result<()> {
    let l = u.to_ascii_lowercase();
    if l.starts_with("https://") {
        return Ok(());
    }
    if (cfg!(debug_assertions) || cfg!(test)) && l.starts_with("http://127.0.0.1:") {
        return Ok(());
    }
    bail!("solo se admiten direcciones https")
}

/// Comprueba la firma del sobre y devuelve el manifiesto validado.
pub fn verify_envelope(bytes: &[u8], key: &[u8; 32]) -> Result<Manifest> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let env: Envelope = serde_json::from_slice(bytes).context("el archivo de versión no es válido")?;
    let sig: [u8; 64] = hex::decode(env.firma.trim()).ok().and_then(|v| v.try_into().ok()).ok_or_else(|| anyhow!("firma mal formada"))?;
    VerifyingKey::from_bytes(key)
        .context("clave pública no válida")?
        .verify_strict(env.datos.as_bytes(), &Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("la firma de la actualización NO es válida: se ignora"))?;
    let m: Manifest = serde_json::from_str(&env.datos).context("manifiesto no válido")?;
    semver::Version::parse(&m.version).context("versión no válida en el manifiesto")?;
    check_scheme(&m.url)?;
    ensure!(m.sha256.len() == 64 && m.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "SHA-256 mal formado");
    ensure!(m.size > 0 && m.size <= MAX_INSTALLER, "tamaño de instalador no válido");
    ensure!(!m.file.is_empty() && m.file.to_ascii_lowercase().ends_with(".exe") && m.file.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)), "nombre de instalador no válido");
    Ok(m)
}

/// `true` si `candidate` es posterior a `current` (SemVer: 0.2.0-beta.1 < 0.2.0-beta.2 < 0.2.0).
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (semver::Version::parse(candidate), semver::Version::parse(current)) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(format!("MultiCastStudio/{CURRENT}"))
        .build()
        .into()
}

/// Consulta el canal. `Ok(None)` = no hay nada más nuevo.
pub fn check(url: &str) -> Result<Option<Manifest>> {
    check_with(url, &pubkey()?, CURRENT)
}

fn check_with(url: &str, key: &[u8; 32], current: &str) -> Result<Option<Manifest>> {
    check_scheme(url)?;
    let mut r = agent(Duration::from_secs(20)).get(url).call().map_err(|e| anyhow!("no se pudo consultar ({e})"))?;
    ensure!(r.status().is_success(), "el servidor respondió {}", r.status());
    let mut buf = Vec::new();
    r.body_mut().as_reader().take(MAX_MANIFEST + 1).read_to_end(&mut buf)?;
    ensure!((buf.len() as u64) <= MAX_MANIFEST, "archivo de versión demasiado grande");
    let m = verify_envelope(&buf, key)?;
    Ok(is_newer(&m.version, current).then_some(m))
}

/// Carpeta de descargas de actualizaciones.
pub fn download_dir() -> PathBuf {
    crate::config::Config::path().parent().map(|p| p.join("actualizaciones")).unwrap_or_else(|| PathBuf::from("actualizaciones"))
}

pub fn sha256_file(p: &Path) -> Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// El archivo existe, mide lo esperado y su SHA-256 coincide.
pub fn verify_file(p: &Path, m: &Manifest) -> bool {
    std::fs::metadata(p).is_ok_and(|md| md.len() == m.size) && sha256_file(p).is_ok_and(|h| h.eq_ignore_ascii_case(&m.sha256))
}

/// Descarga (reanudable) y verifica el instalador. `done` va contando los bytes.
pub fn download(m: &Manifest, dir: &Path, done: &AtomicU64, cancel: &AtomicBool) -> Result<PathBuf> {
    check_scheme(&m.url)?;
    std::fs::create_dir_all(dir)?;
    let target = dir.join(&m.file);
    if verify_file(&target, m) {
        done.store(m.size, Ordering::Relaxed);
        return Ok(target);
    }
    let _ = std::fs::remove_file(&target);
    let part = dir.join(format!("{}.part", m.file));
    let mut have = std::fs::metadata(&part).map(|md| md.len()).unwrap_or(0);
    if have >= m.size {
        let _ = std::fs::remove_file(&part);
        have = 0;
    }
    let mut req = agent(Duration::from_secs(60 * 30)).get(&m.url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let mut r = req.call().map_err(|e| anyhow!("no se pudo descargar ({e})"))?;
    let status = r.status().as_u16();
    let append = match status {
        206 if have > 0 => true,
        200 => false,
        s => bail!("el servidor respondió {s}"),
    };
    if !append {
        have = 0;
    }
    let mut f = std::fs::OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(&part)?;
    done.store(have, Ordering::Relaxed);
    let mut reader = r.body_mut().as_reader().take(m.size - have);
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("descarga cancelada (se reanudará la próxima vez)");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        have += n as u64;
        done.store(have, Ordering::Relaxed);
    }
    f.sync_all()?;
    drop(f);
    ensure!(have == m.size, "descarga incompleta ({have} de {} bytes): se reanudará la próxima vez", m.size);
    let got = sha256_file(&part)?;
    if !got.eq_ignore_ascii_case(&m.sha256) {
        let _ = std::fs::remove_file(&part);
        bail!("el instalador descargado no coincide con el firmado (SHA-256): se descartó");
    }
    std::fs::rename(&part, &target)?;
    Ok(target)
}

/// Abre el instalador verificado (se llama al cerrar la app). Se vuelve a comprobar el hash
/// justo antes, por si el archivo cambió desde la descarga.
pub fn launch_installer(p: &Path, m: &Manifest) -> Result<()> {
    ensure!(verify_file(p, m), "el instalador cambió desde la descarga: no se ejecuta");
    std::process::Command::new(p).spawn().context("no se pudo abrir el instalador")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn envelope(m: &Manifest, k: &SigningKey) -> Vec<u8> {
        let datos = serde_json::to_string(m).unwrap();
        let firma = hex::encode(k.sign(datos.as_bytes()).to_bytes());
        serde_json::to_vec(&Envelope { datos, firma }).unwrap()
    }

    fn manifest(url: &str, data: &[u8]) -> Manifest {
        Manifest {
            version: "0.2.0-beta.2".into(),
            notes: "cambios".into(),
            file: "MultiCastStudio-0.2.0-beta.2-Setup.exe".into(),
            url: url.into(),
            size: data.len() as u64,
            sha256: hex::encode(Sha256::digest(data)),
        }
    }

    #[test]
    fn versions_order_with_prereleases() {
        assert!(is_newer("0.2.0-beta.2", "0.2.0-beta.1"));
        assert!(is_newer("0.2.0-beta.10", "0.2.0-beta.2"));
        assert!(is_newer("0.2.0", "0.2.0-beta.9"));
        assert!(is_newer("0.2.1-beta.1", "0.2.0"));
        assert!(!is_newer("0.2.0-beta.1", "0.2.0-beta.1"));
        assert!(!is_newer("0.1.9", "0.2.0-beta.1"));
        assert!(!is_newer("basura", "0.2.0-beta.1"));
    }

    #[test]
    fn signature_is_required_and_checked() {
        let k = key();
        let pk = k.verifying_key().to_bytes();
        let m = manifest("https://ejemplo.invalid/s.exe", b"hola");
        assert_eq!(verify_envelope(&envelope(&m, &k), &pk).unwrap(), m);
        // manifiesto alterado tras firmar
        let mut env: Envelope = serde_json::from_slice(&envelope(&m, &k)).unwrap();
        env.datos = env.datos.replace("ejemplo.invalid", "malo.invalid");
        assert!(verify_envelope(&serde_json::to_vec(&env).unwrap(), &pk).is_err());
        // firmado con otra clave
        let otra = SigningKey::from_bytes(&[9u8; 32]);
        assert!(verify_envelope(&envelope(&m, &otra), &pk).is_err());
        // URL sin https (en release; en depuración solo se admite 127.0.0.1)
        let m2 = manifest("http://ejemplo.invalid/s.exe", b"hola");
        assert!(verify_envelope(&envelope(&m2, &k), &pk).is_err());
        // nombre de archivo con carpetas
        let mut m3 = manifest("https://ejemplo.invalid/s.exe", b"hola");
        m3.file = "..\\x.exe".into();
        assert!(verify_envelope(&envelope(&m3, &k), &pk).is_err());
    }

    #[test]
    fn embedded_pubkey_is_valid() {
        let k = pubkey().unwrap();
        assert!(ed25519_dalek::VerifyingKey::from_bytes(&k).is_ok());
    }

    /// Servidor HTTP mínimo: sirve `latest.json` y el instalador; la primera descarga completa se
    /// corta a la mitad y admite `Range` para reanudar.
    fn serve(installer: Vec<u8>, tamper: bool) -> (String, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let manifest = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let man = manifest.clone();
        std::thread::spawn(move || {
            let mut first = true;
            for s in l.incoming() {
                let Ok(mut s) = s else { break };
                let mut req = [0u8; 2048];
                let n = s.read(&mut req).unwrap_or(0);
                let req = String::from_utf8_lossy(&req[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let send = |s: &mut std::net::TcpStream, code: &str, len: usize, body: &[u8]| {
                    let _ = write!(s, "HTTP/1.1 {code}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
                    let _ = s.write_all(body);
                };
                if path == "/latest.json" {
                    let m = man.lock().unwrap().clone();
                    send(&mut s, "200 OK", m.len(), &m);
                    continue;
                }
                let mut body = installer.clone();
                if tamper {
                    body[0] ^= 1;
                }
                let from = req.lines().find_map(|l| l.strip_prefix("Range: bytes=")).and_then(|r| r.trim_end_matches('-').parse::<usize>().ok()).unwrap_or(0);
                if from > 0 {
                    send(&mut s, "206 Partial Content", body.len() - from, &body[from..]);
                } else if first {
                    first = false; // anuncia todo pero corta a la mitad (descarga interrumpida)
                    send(&mut s, "200 OK", body.len(), &body[..body.len() / 2]);
                } else {
                    send(&mut s, "200 OK", body.len(), &body);
                }
            }
        });
        (base, manifest)
    }

    #[test]
    fn check_download_resume_and_verify() {
        let k = key();
        let pk = k.verifying_key().to_bytes();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let (base, man) = serve(data.clone(), false);
        let m = manifest(&format!("{base}/s.exe"), &data);
        *man.lock().unwrap() = envelope(&m, &k);
        let found = check_with(&format!("{base}/latest.json"), &pk, "0.2.0-beta.1").unwrap().expect("debe haber versión");
        assert_eq!(found, m);
        assert!(check_with(&format!("{base}/latest.json"), &pk, "0.2.0").unwrap().is_none(), "no es más nueva");
        assert!(check_with(&format!("{base}/latest.json"), &SigningKey::from_bytes(&[1u8; 32]).verifying_key().to_bytes(), "0.1.0").is_err(), "otra clave");

        let dir = std::env::temp_dir().join(format!("mcs_upd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (done, cancel) = (AtomicU64::new(0), AtomicBool::new(false));
        assert!(download(&found, &dir, &done, &cancel).is_err(), "la primera descarga se corta");
        assert!(dir.join(format!("{}.part", found.file)).exists());
        let p = download(&found, &dir, &done, &cancel).expect("la segunda reanuda y termina");
        assert!(verify_file(&p, &found));
        assert_eq!(done.load(Ordering::Relaxed), data.len() as u64);

        // instalador alterado en el servidor: nunca queda un .exe
        let (base2, _) = serve(data.clone(), true);
        let mut bad = found.clone();
        bad.url = format!("{base2}/s.exe");
        bad.file = "otro.exe".into();
        assert!(download(&bad, &dir, &done, &cancel).is_err());
        assert!(download(&bad, &dir, &done, &cancel).is_err());
        assert!(!dir.join("otro.exe").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
