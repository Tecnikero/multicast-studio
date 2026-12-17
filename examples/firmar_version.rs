//! Herramienta del responsable de versiones (no se distribuye).
//!
//! Generar el par de claves (una sola vez; guardar la privada FUERA del repositorio y con copia):
//!   cargo run --release --example firmar_version -- generar <carpeta>
//! Firmar una versión (crea `latest.json` junto al instalador):
//!   cargo run --release --example firmar_version -- firmar <clave-privada.hex> <instalador.exe> <versión> <notas.txt> <url-base>

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::path::Path;

fn random_seed() -> [u8; 32] {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut seed = [0u8; 32];
    unsafe { BCryptGenRandom(None, &mut seed, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().expect("sin generador aleatorio del sistema");
    seed
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("generar") if a.len() == 2 => {
            let dir = Path::new(&a[1]);
            std::fs::create_dir_all(dir).unwrap();
            let priv_path = dir.join("clave-privada.hex");
            assert!(!priv_path.exists(), "ya existe {}: no se sobrescribe", priv_path.display());
            let k = SigningKey::from_bytes(&random_seed());
            std::fs::write(&priv_path, hex::encode(k.to_bytes())).unwrap();
            std::fs::write(dir.join("clave-publica.hex"), hex::encode(k.verifying_key().to_bytes())).unwrap();
            println!("Claves creadas en {}. Copia clave-publica.hex a assets/update_pubkey.hex.", dir.display());
        }
        Some("firmar") if a.len() == 6 => {
            let seed: [u8; 32] = hex::decode(std::fs::read_to_string(&a[1]).unwrap().trim()).unwrap().try_into().expect("clave de 32 bytes");
            let k = SigningKey::from_bytes(&seed);
            let exe = Path::new(&a[2]);
            let data = std::fs::read(exe).unwrap();
            let file = exe.file_name().unwrap().to_string_lossy().to_string();
            let notes = std::fs::read_to_string(&a[4]).unwrap();
            semver::Version::parse(&a[3]).expect("versión SemVer");
            let manifest = serde_json::json!({
                "version": a[3],
                "notes": notes.trim(),
                "file": file,
                "url": format!("{}/{}", a[5].trim_end_matches('/'), file),
                "size": data.len(),
                "sha256": hex::encode(Sha256::digest(&data)),
            });
            let datos = serde_json::to_string(&manifest).unwrap();
            let firma = hex::encode(k.sign(datos.as_bytes()).to_bytes());
            let out = exe.with_file_name("latest.json");
            std::fs::write(&out, serde_json::to_string_pretty(&serde_json::json!({"datos": datos, "firma": firma})).unwrap()).unwrap();
            println!("{} (clave pública {})", out.display(), hex::encode(k.verifying_key().to_bytes()));
        }
        _ => eprintln!("uso: generar <carpeta> | firmar <clave-privada.hex> <instalador.exe> <versión> <notas.txt> <url-base>"),
    }
}
