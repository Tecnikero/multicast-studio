//! Emotes del chat: los nativos (Twitch, Kick) vienen en el propio mensaje; los de terceros
//! (BetterTTV, FrankerFaceZ, 7TV) se cargan por canal y se buscan palabra a palabra.
//! Las imágenes se descargan en segundo plano y se guardan como texturas (ver `Cache`).

use eframe::egui;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Trozo de un mensaje.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Emote { name: String, url: String },
}

/// Mostrar emotes (Opciones del chat). Si está apagado no se piden los de terceros.
pub static ENABLED: AtomicBool = AtomicBool::new(true);

type Set = HashMap<String, String>;

/// Conjuntos cargados: "global" y "t:<id de Twitch>" / "k:<id de Kick>". None = cargando.
static SETS: std::sync::LazyLock<Mutex<HashMap<String, Option<Arc<Set>>>>> = std::sync::LazyLock::new(Default::default);

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into()
}

fn get_json(url: &str) -> Option<serde_json::Value> {
    let mut r = agent().get(url).header("User-Agent", "MultiCastStudio").call().ok()?;
    if r.status().as_u16() != 200 {
        return None;
    }
    serde_json::from_str(&r.body_mut().read_to_string().ok()?).ok()
}

/// BetterTTV: lista de {id, code}.
fn add_bttv(set: &mut Set, list: &serde_json::Value) {
    for e in list.as_array().into_iter().flatten() {
        if let (Some(id), Some(code)) = (e["id"].as_str(), e["code"].as_str()) {
            set.insert(code.to_string(), format!("https://cdn.betterttv.net/emote/{id}/1x"));
        }
    }
}

/// FrankerFaceZ (vía la caché de BetterTTV): lista de {code, images: {"1x": url}}.
fn add_ffz(set: &mut Set, list: &serde_json::Value) {
    for e in list.as_array().into_iter().flatten() {
        if let (Some(code), Some(url)) = (e["code"].as_str(), e["images"]["1x"].as_str()) {
            set.insert(code.to_string(), url.to_string());
        }
    }
}

/// 7TV: emote set {emotes: [{name, data: {host: {url}}}]}.
fn add_7tv(set: &mut Set, es: &serde_json::Value) {
    for e in es["emotes"].as_array().into_iter().flatten() {
        if let (Some(name), Some(host)) = (e["name"].as_str(), e["data"]["host"]["url"].as_str()) {
            set.insert(name.to_string(), format!("https:{host}/1x.webp"));
        }
    }
}

fn load(key: &str) -> Set {
    let mut set = Set::new();
    if key == "global" {
        if let Some(v) = get_json("https://api.betterttv.net/3/cached/emotes/global") {
            add_bttv(&mut set, &v);
        }
        if let Some(v) = get_json("https://api.betterttv.net/3/cached/frankerfacez/emotes/global") {
            add_ffz(&mut set, &v);
        }
        if let Some(v) = get_json("https://7tv.io/v3/emote-sets/global") {
            add_7tv(&mut set, &v);
        }
    } else if let Some(id) = key.strip_prefix("t:") {
        if let Some(v) = get_json(&format!("https://api.betterttv.net/3/cached/users/twitch/{id}")) {
            add_bttv(&mut set, &v["channelEmotes"]);
            add_bttv(&mut set, &v["sharedEmotes"]);
        }
        if let Some(v) = get_json(&format!("https://api.betterttv.net/3/cached/frankerfacez/users/twitch/{id}")) {
            add_ffz(&mut set, &v);
        }
        if let Some(v) = get_json(&format!("https://7tv.io/v3/users/twitch/{id}")) {
            add_7tv(&mut set, &v["emote_set"]);
        }
    } else if let Some(id) = key.strip_prefix("k:")
        && let Some(v) = get_json(&format!("https://7tv.io/v3/users/kick/{id}"))
    {
        add_7tv(&mut set, &v["emote_set"]);
    }
    crate::output::log_to_file(&format!("[CHAT] emotes {key}: {}", set.len()));
    set
}

/// Pide (una vez) el conjunto `key` en segundo plano.
pub fn ensure(key: &str) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let mut g = SETS.lock();
    if g.contains_key(key) {
        return;
    }
    g.insert(key.to_string(), None);
    let k = key.to_string();
    std::thread::spawn(move || {
        let s = load(&k);
        SETS.lock().insert(k, Some(Arc::new(s)));
    });
}

fn set(key: &str) -> Option<Arc<Set>> {
    SETS.lock().get(key).cloned().flatten()
}

/// Cambia las palabras que son emotes de terceros (del canal o globales) por emotes.
pub fn third_party(parts: Vec<Part>, channel_key: Option<&str>) -> Vec<Part> {
    if !ENABLED.load(Ordering::Relaxed) {
        return parts;
    }
    ensure("global");
    if let Some(k) = channel_key {
        ensure(k);
    }
    let sets: Vec<Arc<Set>> = channel_key.and_then(set).into_iter().chain(set("global")).collect();
    if sets.is_empty() {
        return parts;
    }
    let mut out = Vec::new();
    for p in parts {
        let Part::Text(t) = p else {
            out.push(p);
            continue;
        };
        let mut buf = String::new();
        for (i, w) in t.split(' ').enumerate() {
            if i > 0 {
                buf.push(' ');
            }
            match sets.iter().find_map(|s| s.get(w)) {
                Some(url) if !w.is_empty() => {
                    if !buf.trim().is_empty() {
                        out.push(Part::Text(std::mem::take(&mut buf)));
                    }
                    buf.clear();
                    out.push(Part::Emote { name: w.to_string(), url: url.clone() });
                }
                _ => buf.push_str(w),
            }
        }
        if !buf.trim().is_empty() {
            out.push(Part::Text(buf));
        }
    }
    out
}

/// Twitch: etiqueta `emotes` («25:0-4,12-16/1902:6-10», posiciones en caracteres).
pub fn twitch_parts(text: &str, tag: &str) -> Vec<Part> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans: Vec<(usize, usize, String)> = Vec::new();
    for e in tag.split('/').filter(|s| !s.is_empty()) {
        let Some((id, ranges)) = e.split_once(':') else { continue };
        for r in ranges.split(',') {
            if let Some((a, b)) = r.split_once('-')
                && let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>())
                && a <= b
                && b < chars.len()
            {
                spans.push((a, b, id.to_string()));
            }
        }
    }
    spans.sort();
    let mut out = Vec::new();
    let mut pos = 0;
    for (a, b, id) in spans {
        if a < pos {
            continue;
        }
        if a > pos {
            out.push(Part::Text(chars[pos..a].iter().collect()));
        }
        out.push(Part::Emote { name: chars[a..=b].iter().collect(), url: format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/1.0") });
        pos = b + 1;
    }
    if pos < chars.len() {
        out.push(Part::Text(chars[pos..].iter().collect()));
    }
    out
}

/// Kick: `[emote:123:nombre]` dentro del texto.
pub fn kick_parts(s: &str) -> Vec<Part> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("[emote:") {
        if i > 0 {
            out.push(Part::Text(rest[..i].to_string()));
        }
        let tail = &rest[i + 7..];
        let Some(j) = tail.find(']') else {
            out.push(Part::Text(rest[i..].to_string()));
            rest = "";
            break;
        };
        let (id, name) = tail[..j].split_once(':').unwrap_or((&tail[..j], ""));
        out.push(Part::Emote { name: name.to_string(), url: format!("https://files.kick.com/emotes/{id}/fullsize") });
        rest = &tail[j + 1..];
    }
    if !rest.is_empty() {
        out.push(Part::Text(rest.to_string()));
    }
    out
}

// ---------------------------------------------------------------------- imágenes

/// Estado de la imagen de un emote.
pub enum Img {
    Loading,
    Ready(egui::TextureHandle),
    Failed,
}

/// Texturas de emotes por URL, descargadas en segundo plano (como mucho 6 a la vez).
#[derive(Default)]
pub struct Cache {
    tex: HashMap<String, Img>,
    done: Arc<Mutex<Vec<(String, Option<egui::ColorImage>)>>>,
    active: Arc<std::sync::atomic::AtomicUsize>,
}

impl Cache {
    pub fn get(&mut self, ctx: &egui::Context, url: &str) -> &Img {
        // pasar a texturas lo descargado
        let ready = std::mem::take(&mut *self.done.lock());
        for (u, img) in ready {
            let v = match img {
                Some(i) => Img::Ready(ctx.load_texture(format!("emote:{u}"), i, egui::TextureOptions::LINEAR)),
                None => Img::Failed,
            };
            self.tex.insert(u, v);
        }
        if !self.tex.contains_key(url) {
            if self.active.load(Ordering::Relaxed) >= 6 {
                ctx.request_repaint_after(Duration::from_millis(100));
                return &Img::Loading;
            }
            self.tex.insert(url.to_string(), Img::Loading);
            self.active.fetch_add(1, Ordering::Relaxed);
            let (u, done, active, c) = (url.to_string(), self.done.clone(), self.active.clone(), ctx.clone());
            std::thread::spawn(move || {
                let img = download(&u);
                done.lock().push((u, img));
                active.fetch_sub(1, Ordering::Relaxed);
                c.request_repaint();
            });
        }
        // muchas texturas: vaciar la caché (se vuelven a pedir las que se vean)
        if self.tex.len() > 800 {
            self.tex.retain(|k, _| k == url);
        }
        &self.tex[url]
    }
}

/// Descarga y decodifica (primer fotograma si es animado), a 56 px de alto como mucho.
fn download(url: &str) -> Option<egui::ColorImage> {
    let mut r = agent().get(url).header("User-Agent", "Mozilla/5.0").call().ok()?;
    if r.status().as_u16() != 200 {
        return None;
    }
    let bytes = r.body_mut().with_config().limit(4 * 1024 * 1024).read_to_vec().ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let img = if img.height() > 56 { img.resize(img.width() * 56 / img.height().max(1), 56, image::imageops::FilterType::Triangle) } else { img };
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_native_emotes() {
        let p = twitch_parts("Kappa hola Kappa", "25:0-4,11-15");
        assert_eq!(p.len(), 3);
        assert!(matches!(&p[0], Part::Emote { name, .. } if name == "Kappa"));
        assert_eq!(p[1], Part::Text(" hola ".into()));
        // emojis: las posiciones son en caracteres, no en bytes
        let p = twitch_parts("😀 Kappa", "25:2-6");
        assert_eq!(p[0], Part::Text("😀 ".into()));
        let k = kick_parts("hola [emote:37226:KEKW] jaja");
        assert_eq!(k[1], Part::Emote { name: "KEKW".into(), url: "https://files.kick.com/emotes/37226/fullsize".into() });
        assert_eq!(k[2], Part::Text(" jaja".into()));
    }

    /// Descarga los conjuntos reales y una imagen de cada tipo. Necesita red.
    #[test]
    #[ignore]
    fn loads_third_party_sets() {
        let g = load("global");
        // canal de Twitch de prueba: xqc (71092938)
        let t = load("t:71092938");
        println!("global {} · twitch xqc {}", g.len(), t.len());
        assert!(g.len() > 50, "pocos emotes globales");
        assert!(t.len() > 10, "pocos emotes del canal");
        for url in [g.values().find(|u| u.contains("betterttv")), g.values().find(|u| u.contains("7tv")), Some(&"https://static-cdn.jtvnw.net/emoticons/v2/25/default/dark/1.0".to_string()), Some(&"https://files.kick.com/emotes/37226/fullsize".to_string())].into_iter().flatten() {
            let i = download(url);
            println!("{url} → {:?}", i.as_ref().map(|i| i.resolution()));
            assert!(i.is_some(), "no se pudo descargar {url}");
        }
    }
}
