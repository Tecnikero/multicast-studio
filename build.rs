fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // las DLL de FFmpeg se cargan en diferido: si faltan, la app arranca y avisa en vez de no abrir
    {
        for dll in ["avcodec-63.dll", "avformat-63.dll", "avutil-61.dll", "swresample-7.dll", "avdevice-63.dll", "swscale-10.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    chat_keys();
    embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_optional().unwrap();
}

/// Apps de chat (Twitch/Kick) del desarrollador: se leen de un archivo FUERA del repositorio
/// (MCS_CHAT_KEYS o %USERPROFILE%\\MultiCastStudio-firma\\chat-apps.env, líneas CLAVE=valor) y
/// se guardan ofuscadas en el ejecutable. Sin el archivo, quedan vacías (el usuario pone las suyas).
fn chat_keys() {
    let path = std::env::var("MCS_CHAT_KEYS").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("MultiCastStudio-firma").join("chat-apps.env")
    });
    println!("cargo:rerun-if-changed={}", path.display());
    println!("cargo:rerun-if-env-changed=MCS_CHAT_KEYS");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let get = |k: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(a, _)| a.trim() == k)
            .map(|(_, v)| v.trim().trim_matches('"').to_string())
            .unwrap_or_default()
    };
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7) | 1;
    let mut out = String::new();
    for (name, key) in [("TWITCH_ID", "TWITCH_CLIENT_ID"), ("KICK_ID", "KICK_CLIENT_ID"), ("KICK_SECRET", "KICK_CLIENT_SECRET")] {
        let v = get(key);
        let mut x = seed ^ (name.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut mask = Vec::new();
        let mut data = Vec::new();
        for b in v.bytes() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let m = (x >> 24) as u8;
            mask.push(m);
            data.push(b ^ m);
        }
        out.push_str(&format!("pub const {name}: (&[u8], &[u8]) = (&{data:?}, &{mask:?});\n"));
    }
    let dst = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("chat_keys.rs");
    std::fs::write(dst, out).unwrap();
}
