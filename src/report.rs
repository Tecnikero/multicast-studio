//! Paquete de diagnóstico para la beta: se genera solo cuando el usuario lo pide, se guarda en
//! su equipo (nunca se envía) y antes se limpian claves, tokens, direcciones con parámetros,
//! correos y la ruta de su carpeta personal.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Lo que incluye el paquete (se muestra antes de generarlo).
pub const CONTENTS: &[&str] = &[
    "Tu descripción del problema",
    "Versión de MultiCast, de Windows, CPU, memoria, GPU, FFmpeg y WebView2",
    "Ajustes de vídeo, audio y salida (resolución, FPS, codificador, tasa de bits)",
    "Cuántas escenas y fuentes hay, por tipo (sin nombres, URL ni rutas)",
    "Cuántos destinos hay y de qué plataforma (sin servidores, claves ni nombres)",
    "Registros de los últimos 3 días, limpiados",
    "Las últimas 3 mediciones de rendimiento (si las hay)",
];

/// Lo que NO incluye nunca.
pub const EXCLUDED: &[&str] = &[
    "Claves de transmisión, tokens ni contraseñas",
    "Direcciones de widgets o alertas (se quitan sus parámetros)",
    "Grabaciones, imágenes ni contenido de las escenas",
    "La configuración completa ni la colección de escenas",
];

fn reg_str(root: windows::Win32::System::Registry::HKEY, path: &str, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;
    let p: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let n: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    unsafe { RegGetValueW(root, PCWSTR(p.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) }.ok().ok()?;
    let s = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]);
    (!s.trim().is_empty()).then(|| s.trim().to_string())
}

pub fn windows_version() -> String {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let k = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let build: u32 = reg_str(HKEY_LOCAL_MACHINE, k, "CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0);
    // el registro sigue diciendo «Windows 10» en Windows 11: se distingue por la compilación
    let name = if build >= 22000 { "Windows 11".to_string() } else { reg_str(HKEY_LOCAL_MACHINE, k, "ProductName").unwrap_or_else(|| "Windows".into()) };
    let disp = reg_str(HKEY_LOCAL_MACHINE, k, "DisplayVersion").unwrap_or_default();
    format!("{name} {disp} (compilación {build})")
}

pub fn cpu_name() -> String {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    reg_str(HKEY_LOCAL_MACHINE, "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0", "ProcessorNameString").unwrap_or_else(|| "desconocida".into())
}

pub fn ram_gb() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() { m.ullTotalPhys as f64 / (1u64 << 30) as f64 } else { 0.0 }
}

/// Versión de WebView2 Runtime instalada (las fuentes de navegador y el chat la necesitan).
pub fn webview2_version() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const ID: &str = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    [
        (HKEY_LOCAL_MACHINE, format!("SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{ID}")),
        (HKEY_LOCAL_MACHINE, format!("SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{ID}")),
        (HKEY_CURRENT_USER, format!("Software\\Microsoft\\EdgeUpdate\\Clients\\{ID}")),
    ]
    .into_iter()
    .find_map(|(root, p)| reg_str(root, &p, "pv").filter(|v| v != "0.0.0.0"))
}

pub fn ffmpeg_version(custom: &str) -> String {
    let mut cmd = std::process::Command::new(crate::output::ffmpeg_path(custom));
    cmd.args(["-hide_banner", "-version"]);
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).lines().next().map(|l| l.chars().take(80).collect()).unwrap_or_default(),
        Err(_) => "NO ENCONTRADO".into(),
    }
}

/// Limpia un texto antes de exportarlo.
pub fn sanitize(text: &str, secrets: &[String]) -> String {
    let mut t = text.to_string();
    for s in secrets {
        if s.trim().len() > 3 {
            t = t.replace(s.trim(), "••••••");
        }
    }
    if let Some(home) = dirs::home_dir() {
        let h = home.to_string_lossy().to_string();
        for v in [h.clone(), h.replace('\\', "/")] {
            if v.len() > 3 {
                t = t.replace(&v, "%USERPROFILE%");
            }
        }
    }
    if let Ok(u) = std::env::var("USERNAME")
        && u.len() > 2
    {
        t = t.replace(&format!("\\{u}\\"), "\\<usuario>\\").replace(&format!("/{u}/"), "/<usuario>/");
    }
    t.lines().map(sanitize_line).collect::<Vec<_>>().join("\n")
}

fn sanitize_line(line: &str) -> String {
    let mut out = Vec::new();
    for w in line.split(' ') {
        let lw = w.to_ascii_lowercase();
        let is_url = ["http://", "https://", "rtmp://", "rtmps://", "srt://", "rtsp://", "ws://", "wss://"].iter().any(|p| lw.contains(p));
        if is_url && let Some(ix) = lw.find("://") {
            // se conserva esquema y servidor; ruta, usuario y parámetros pueden llevar claves o tokens
            let ss = w[..ix].rfind(|c: char| !c.is_ascii_alphanumeric()).map(|i| i + 1).unwrap_or(0);
            let rest = &w[ix + 3..];
            let hend = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let host = rest[..hend].rsplit('@').next().unwrap_or("");
            let tail = if hend < rest.len() { "/…" } else { "" };
            out.push(format!("{}{}://{host}{tail}", &w[..ss], &w[ss..ix]));
        } else if w.contains('@') && w.contains('.') && !w.starts_with('@') {
            out.push("<correo>".into());
        } else if ["token=", "key=", "bid=", "secret=", "password=", "auth="].iter().any(|k| lw.contains(k)) {
            out.push("<oculto>".into());
        } else {
            out.push(w.to_string());
        }
    }
    out.join(" ")
}

fn newest(dir: &Path, n: usize, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case(ext)))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.0));
    v.into_iter().take(n).map(|(_, p)| p).collect()
}

/// Genera `MultiCast-diagnostico-<fecha>.zip` en la carpeta de informes y devuelve su ruta.
pub fn build(description: &str, info: &str, secrets: &[String]) -> Result<PathBuf> {
    let base = crate::config::Config::path().parent().map(|p| p.join("informes")).unwrap_or_else(|| PathBuf::from("informes"));
    build_in(&base, &crate::output::log_dir(), description, info, secrets)
}

fn build_in(base: &Path, logs: &Path, description: &str, info: &str, secrets: &[String]) -> Result<PathBuf> {
    let stamp = crate::output::timestamp().replace(' ', "_");
    let work = base.join(format!("MultiCast-diagnostico-{stamp}"));
    std::fs::create_dir_all(&work).context("no se pudo crear la carpeta de informes")?;
    let mut txt = format!("MultiCast Studio: paquete de diagnóstico\r\nGenerado: {}\r\n\r\n== Descripción del problema ==\r\n{}\r\n\r\n", crate::output::clock_hms(), description.trim());
    txt.push_str(info);
    std::fs::write(work.join("informe.txt"), sanitize(&txt, secrets))?;
    for p in newest(logs, 3, "log") {
        let s = String::from_utf8_lossy(&std::fs::read(&p)?).to_string();
        std::fs::write(work.join(p.file_name().unwrap()), sanitize(&s, secrets))?;
    }
    for p in newest(&logs.join("diagnostico"), 3, "csv") {
        let s = String::from_utf8_lossy(&std::fs::read(&p)?).to_string();
        std::fs::write(work.join(p.file_name().unwrap()), sanitize(&s, secrets))?;
    }
    let zip = base.join(format!("MultiCast-diagnostico-{stamp}.zip"));
    // tar.exe viene con Windows 10 (1803+) y 11; si falla, queda la carpeta sin comprimir
    let tar = std::env::var("SystemRoot").map(|r| PathBuf::from(r).join("System32").join("tar.exe")).unwrap_or_else(|_| PathBuf::from("tar.exe"));
    let mut cmd = std::process::Command::new(tar);
    cmd.arg("-a").arg("-c").arg("-f").arg(&zip).arg("-C").arg(&work).arg(".");
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.status() {
        Ok(s) if s.success() && zip.exists() => {
            let _ = std::fs::remove_dir_all(&work);
            Ok(zip)
        }
        _ => Ok(work),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_is_zipped_and_clean() {
        let root = std::env::temp_dir().join(format!("mcs_rep_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join("logs");
        std::fs::create_dir_all(logs.join("diagnostico")).unwrap();
        std::fs::write(logs.join("MultiCast 2026-12-16.log"), "[EMISIÓN] rtmp://live.ejemplo.com/app/clave_SUPER_secreta caída\nwidget https://w.ejemplo.com/a?bid=TOKEN987 ok\n").unwrap();
        std::fs::write(logs.join("diagnostico").join("rendimiento x optimizado.csv"), "hora,t_s\n1,2\n").unwrap();
        let out = build_in(&root.join("informes"), &logs, "se cortó con persona@correo.com", "info", &["clave_SUPER_secreta".into()]).unwrap();
        assert_eq!(out.extension().and_then(|e| e.to_str()), Some("zip"), "debe quedar un .zip");
        let x = root.join("x");
        std::fs::create_dir_all(&x).unwrap();
        assert!(std::process::Command::new("tar").arg("-xf").arg(&out).arg("-C").arg(&x).status().unwrap().success());
        let mut all = String::new();
        for e in std::fs::read_dir(&x).unwrap().flatten() {
            all.push_str(&std::fs::read_to_string(e.path()).unwrap());
        }
        assert!(all.contains("informe") || all.contains("Descripción"));
        assert!(all.contains("rtmp://live.ejemplo.com/…") && all.contains("hora,t_s"));
        for bad in ["clave_SUPER_secreta", "TOKEN987", "persona@correo.com"] {
            assert!(!all.contains(bad), "quedó {bad}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_removes_secrets_urls_and_mail() {
        let secrets = vec!["sk_live_ABC123xyz".to_string()];
        let s = sanitize(
            "[EMISIÓN] conectando a rtmps://fa723fc1b171.global-contribute.live-video.net/app/sk_live_ABC123xyz ok\n\
             navegador https://widgets.ejemplo.com/alert?bid=SECRETO123&x=1 cargado\n\
             contacto persona@correo.com clave sk_live_ABC123xyz token=zzz\n\
             srt://usuario:pass@10.0.0.1:9000?streamid=abc",
            &secrets,
        );
        for bad in ["sk_live_ABC123xyz", "SECRETO123", "bid=", "persona@correo.com", "zzz", "pass@", "streamid", "/app/"] {
            assert!(!s.contains(bad), "quedó «{bad}» en:\n{s}");
        }
        assert!(s.contains("rtmps://fa723fc1b171.global-contribute.live-video.net/…"), "{s}");
        assert!(s.contains("https://widgets.ejemplo.com/…"), "{s}");
        assert!(s.contains("srt://10.0.0.1:9000/…"), "{s}");
    }
}
