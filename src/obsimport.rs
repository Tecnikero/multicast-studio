//! Importación desde OBS Studio: colección de escenas (escenas, grupos, fuentes, posiciones),
//! fuentes de audio, perfil (resolución, FPS, codificador, servidor y clave) y docks de navegador.
//! Solo lee los archivos de OBS; nunca los modifica.

use crate::config::{
    AudioKind, AudioSource, DockCfg, Encoder, Fader, Item, Platform, Scene, Destination, SourceKind, TextAlign, TextStyle, Transition,
    new_id,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MAIN_CANVAS: &str = "6c69626f-6273-4c00-9d88-c5136d61696e";
const OBS_DEFAULT_CSS: &str = "body { background-color: rgba(0, 0, 0, 0); margin: 0px auto; overflow: hidden; }";

/// Instalación de OBS encontrada en este PC.
#[derive(Clone, Debug, Default)]
pub struct ObsInstall {
    pub base: PathBuf,
    /// (nombre visible, archivo .json)
    pub collections: Vec<(String, PathBuf)>,
    /// (nombre visible, carpeta del perfil)
    pub profiles: Vec<(String, PathBuf)>,
    pub current_collection: usize,
    pub current_profile: usize,
}

/// Lo que se va a importar, ya convertido.
#[derive(Clone, Debug, Default)]
pub struct Imported {
    pub scenes: Vec<Scene>,
    pub active_scene: Option<String>,
    /// Elementos de tamaño desconocido hasta el primer frame: (id, escala de OBS).
    pub rescale: Vec<(u64, f32)>,
    pub audio: Vec<AudioSource>,
    pub transition: Option<(Transition, u32)>,
    /// Stinger de OBS: (ruta del vídeo, punto de cambio en ms).
    pub stinger: Option<(String, u32)>,
    pub video: Option<VideoProfile>,
    pub destination: Option<Destination>,
    pub docks: Vec<DockCfg>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct VideoProfile {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_bitrate: Option<u32>,
    pub audio_bitrate: Option<u32>,
    pub encoder: Option<Encoder>,
    pub keyframe_sec: Option<u32>,
    pub record_path: Option<PathBuf>,
    pub record_mkv: Option<bool>,
}

impl Imported {
    pub fn summary(&self) -> String {
        let items: usize = self.scenes.iter().map(|s| s.items.len()).sum();
        let browsers = self
            .scenes
            .iter()
            .flat_map(|s| s.items.iter())
            .filter_map(|i| match &i.kind {
                SourceKind::Browser { url, .. } => Some(url.clone()),
                _ => None,
            })
            .collect::<std::collections::HashSet<_>>()
            .len();
        format!(
            "{} escenas · {} elementos ({} páginas web distintas) · {} fuentes de audio · {} docks",
            self.scenes.len(),
            items,
            browsers,
            self.audio.len(),
            self.docks.len()
        )
    }
}

/// Busca la carpeta de configuración de OBS (instalada o portable en la carpeta típica).
pub fn detect() -> Option<ObsInstall> {
    let base = dirs::config_dir()?.join("obs-studio");
    if !base.join("basic").is_dir() {
        return None;
    }
    let mut inst = ObsInstall { base: base.clone(), ..Default::default() };
    let user_ini = read_ini(&base.join("user.ini")).or_else(|| read_ini(&base.join("global.ini"))).unwrap_or_default();
    let cur_coll = ini_get(&user_ini, "Basic", "SceneCollectionFile").unwrap_or_default();
    let cur_prof = ini_get(&user_ini, "Basic", "ProfileDir").unwrap_or_default();
    if let Ok(rd) = std::fs::read_dir(base.join("basic").join("scenes")) {
        let mut v: Vec<(String, PathBuf)> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "json").unwrap_or(false))
            .map(|p| {
                let name = std::fs::read_to_string(&p)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .and_then(|v| v["name"].as_str().map(String::from))
                    .unwrap_or_else(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                (name, p)
            })
            .collect();
        v.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        inst.current_collection = v.iter().position(|(_, p)| p.file_stem().map(|s| s.to_string_lossy() == cur_coll.trim_end_matches(".json")).unwrap_or(false)).unwrap_or(0);
        inst.collections = v;
    }
    if let Ok(rd) = std::fs::read_dir(base.join("basic").join("profiles")) {
        let mut v: Vec<(String, PathBuf)> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("basic.ini").is_file())
            .map(|p| {
                let name = read_ini(&p.join("basic.ini"))
                    .and_then(|i| ini_get(&i, "General", "Name"))
                    .unwrap_or_else(|| p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
                (name, p)
            })
            .collect();
        v.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        inst.current_profile = v.iter().position(|(_, p)| p.file_name().map(|s| s.to_string_lossy() == cur_prof).unwrap_or(false)).unwrap_or(0);
        inst.profiles = v;
    }
    (!inst.collections.is_empty()).then_some(inst)
}

// ------------------------------------------------------------------ INI

type Ini = HashMap<String, HashMap<String, String>>;

fn read_ini(p: &Path) -> Option<Ini> {
    let text = std::fs::read_to_string(p).ok()?;
    let mut out: Ini = HashMap::new();
    let mut sec = String::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let l = line.trim();
        if l.starts_with('[') && l.ends_with(']') {
            sec = l[1..l.len() - 1].to_string();
        } else if let Some((k, v)) = l.split_once('=') {
            out.entry(sec.clone()).or_default().insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    Some(out)
}

fn ini_get(ini: &Ini, sec: &str, key: &str) -> Option<String> {
    ini.get(sec).and_then(|s| s.get(key)).cloned().filter(|v| !v.is_empty())
}

// ------------------------------------------------------------------ docks

/// Docks de navegador personalizados de OBS (Docks → Docks de navegador personalizados).
pub fn read_docks(base: &Path) -> Vec<DockCfg> {
    for f in ["user.ini", "global.ini"] {
        if let Some(ini) = read_ini(&base.join(f))
            && let Some(raw) = ini_get(&ini, "BasicWindow", "ExtraBrowserDocks")
            && let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&raw)
        {
            return a
                .iter()
                .filter_map(|d| {
                    let url = d["url"].as_str()?.to_string();
                    let title = d["title"].as_str().unwrap_or("Dock").to_string();
                    Some(DockCfg { title, url })
                })
                .collect();
        }
    }
    Vec::new()
}

// ------------------------------------------------------------------ perfil

/// Resolución, FPS, codificador, grabación y destino de emisión del perfil.
pub fn read_profile(dir: &Path, out: &mut Imported) {
    let Some(ini) = read_ini(&dir.join("basic.ini")) else {
        out.warnings.push("No se pudo leer el perfil de OBS.".into());
        return;
    };
    let num = |s: &str, k: &str| ini_get(&ini, s, k).and_then(|v| v.parse::<f64>().ok());
    let width = num("Video", "BaseCX").unwrap_or(1920.0) as u32;
    let height = num("Video", "BaseCY").unwrap_or(1080.0) as u32;
    let fps = match ini_get(&ini, "Video", "FPSType").as_deref() {
        Some("1") => num("Video", "FPSInt").unwrap_or(30.0),
        Some("2") => num("Video", "FPSNum").unwrap_or(30.0) / num("Video", "FPSDen").unwrap_or(1.0).max(1.0),
        _ => ini_get(&ini, "Video", "FPSCommon").and_then(|v| v.parse::<f64>().ok()).unwrap_or(30.0),
    }
    .round()
    .clamp(10.0, 60.0) as u32;
    if let (Some(ow), Some(oh)) = (num("Video", "OutputCX"), num("Video", "OutputCY"))
        && (ow as u32, oh as u32) != (width, height)
    {
        out.warnings.push(format!("OBS escalaba la salida a {ow}×{oh}; aquí se emite a la resolución del lienzo ({width}×{height})."));
    }
    let advanced = ini_get(&ini, "Output", "Mode").map(|m| m == "Advanced").unwrap_or(false);
    let enc_json: Value = std::fs::read_to_string(dir.join("streamEncoder.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let (enc_name, vb, ab, rec_path, rec_fmt) = if advanced {
        (
            ini_get(&ini, "AdvOut", "Encoder").unwrap_or_default(),
            enc_json["bitrate"].as_u64().map(|v| v as u32).or(Some(2500)),
            ini_get(&ini, "AdvOut", "Track1Bitrate").and_then(|v| v.parse().ok()),
            ini_get(&ini, "AdvOut", "RecFilePath"),
            ini_get(&ini, "AdvOut", "RecFormat2").or_else(|| ini_get(&ini, "AdvOut", "RecFormat")),
        )
    } else {
        (
            ini_get(&ini, "SimpleOutput", "StreamEncoder").unwrap_or_default(),
            ini_get(&ini, "SimpleOutput", "VBitrate").and_then(|v| v.parse().ok()).or(Some(2500)),
            ini_get(&ini, "SimpleOutput", "ABitrate").and_then(|v| v.parse().ok()),
            ini_get(&ini, "SimpleOutput", "FilePath"),
            ini_get(&ini, "SimpleOutput", "RecFormat2").or_else(|| ini_get(&ini, "SimpleOutput", "RecFormat")),
        )
    };
    let e = enc_name.to_lowercase();
    let encoder = if e.contains("nvenc") {
        Encoder::Nvenc
    } else if e.contains("qsv") {
        Encoder::Qsv
    } else if e.contains("amf") || e.contains("amd") {
        Encoder::Amf
    } else {
        Encoder::X264
    };
    out.video = Some(VideoProfile {
        width,
        height,
        fps,
        video_bitrate: vb,
        audio_bitrate: ab,
        encoder: Some(encoder),
        keyframe_sec: enc_json["keyint_sec"].as_u64().filter(|v| *v > 0).map(|v| v as u32),
        record_path: rec_path.map(PathBuf::from),
        record_mkv: rec_fmt.map(|f| f.contains("mkv")),
    });

    // servicio de emisión
    let svc: Value = match std::fs::read_to_string(dir.join("service.json")).ok().and_then(|t| serde_json::from_str(&t).ok()) {
        Some(v) => v,
        None => return,
    };
    let st = &svc["settings"];
    let key = st["key"].as_str().unwrap_or("").trim().to_string();
    let service = st["service"].as_str().unwrap_or("");
    let mut server = st["server"].as_str().unwrap_or("").trim().to_string();
    let hay = format!("{service} {server}").to_lowercase();
    let platform = if hay.contains("fa723fc1b171") || hay.contains("kick") {
        Platform::Kick
    } else if hay.contains("twitch") || hay.contains("contribute.live-video.net") {
        Platform::Twitch
    } else if hay.contains("youtube") {
        Platform::YouTube
    } else if hay.contains("facebook") {
        Platform::Facebook
    } else if hay.contains("trovo") {
        Platform::Trovo
    } else if hay.contains("tiktok") {
        Platform::TikTok
    } else {
        Platform::Custom
    };
    // servicios predefinidos con servidor "auto" o vacío: el servidor por defecto de la plataforma
    if server.is_empty() || server == "auto" || !server.contains("://") {
        server = platform.default_server().to_string();
    }
    if server.is_empty() {
        out.warnings.push(format!("El servicio de emisión de OBS ({service}) no tiene un servidor que se pueda importar."));
        return;
    }
    let mut d = Destination::new(platform);
    d.name = format!("{} (de OBS)", platform.name());
    d.server = server;
    d.key = key;
    d.enabled = true;
    out.destination = Some(d);
}

// ------------------------------------------------------------------ colección de escenas

/// Datos de una fuente de OBS por nombre.
struct Src<'a> {
    id: &'a str,
    settings: &'a Value,
    v: &'a Value,
}

/// Convierte una colección de escenas.
pub fn read_collection(path: &Path, canvas: (u32, u32), out: &mut Imported) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("No se pudo leer {}: {e}", path.display()))?;
    let root: Value = serde_json::from_str(&text).map_err(|e| format!("La colección no es JSON válido: {e}"))?;
    let empty = Value::Null;
    let mut by_name: HashMap<&str, Src> = HashMap::new();
    let mut scene_srcs: Vec<&Value> = Vec::new();
    for v in root["sources"].as_array().into_iter().flatten().chain(root["groups"].as_array().into_iter().flatten()) {
        let Some(name) = v["name"].as_str() else { continue };
        let id = v["id"].as_str().unwrap_or("");
        let main = v["canvas_uuid"].as_str().map(|c| c == MAIN_CANVAS).unwrap_or(true);
        if id == "scene" && !main {
            continue; // escenas de otro lienzo (p. ej. vertical)
        }
        if id == "scene" {
            scene_srcs.push(v);
        }
        by_name.entry(name).or_insert(Src { id, settings: v.get("settings").unwrap_or(&empty), v });
    }
    let skipped_canvas = root["sources"].as_array().into_iter().flatten().filter(|v| v["id"] == "scene" && v["canvas_uuid"].as_str().map(|c| c != MAIN_CANVAS).unwrap_or(false)).count();
    if skipped_canvas > 0 {
        out.warnings.push(format!("{skipped_canvas} escena(s) de un segundo lienzo (vertical) no se importan."));
    }

    // orden de escenas
    let mut order: Vec<String> = root["scene_order"].as_array().into_iter().flatten().filter_map(|s| s["name"].as_str().map(String::from)).collect();
    for s in &scene_srcs {
        let n = s["name"].as_str().unwrap_or("").to_string();
        if !order.contains(&n) {
            order.push(n);
        }
    }
    let monitors = monitor_ids();
    let mut ctx = Ctx { by_name: &by_name, canvas, monitors: &monitors, unsupported: HashMap::new(), warned_crop: false, warned_rot: false, out_rescale: Vec::new() };
    for name in order {
        let Some(src) = by_name.get(name.as_str()) else { continue };
        if src.id != "scene" {
            continue;
        }
        let mut items = Vec::new();
        ctx.flatten(src.settings, Xf::identity(), true, 0, &mut items);
        out.scenes.push(Scene { id: new_id(), name, items });
    }
    out.rescale.append(&mut ctx.out_rescale);
    for (kind, n) in ctx.unsupported {
        out.warnings.push(format!("{n} fuente(s) de tipo «{}» no tienen equivalente y se omitieron.", obs_kind_name(&kind)));
    }
    out.active_scene = root["current_program_scene"].as_str().or(root["current_scene"].as_str()).map(String::from);

    // audio: fuentes globales del escritorio/micro y fuentes WASAPI de las escenas
    let mut seen = std::collections::HashSet::new();
    let globals = ["DesktopAudioDevice1", "DesktopAudioDevice2", "AuxAudioDevice1", "AuxAudioDevice2", "AuxAudioDevice3", "AuxAudioDevice4"];
    let mut audio_vals: Vec<&Value> = globals.iter().filter_map(|k| root.get(*k)).collect();
    audio_vals.extend(root["sources"].as_array().into_iter().flatten());
    for v in audio_vals {
        let id = v["id"].as_str().unwrap_or("");
        let name = v["name"].as_str().unwrap_or("Audio").to_string();
        let dev = v["settings"]["device_id"].as_str().unwrap_or("default");
        let device = (dev != "default" && !dev.is_empty()).then(|| format!("wasapi:{dev}"));
        let kind = match id {
            "wasapi_input_capture" => AudioKind::Input { device },
            "wasapi_output_capture" => AudioKind::Output { device },
            "wasapi_process_output_capture" => {
                if seen.insert("__app".into()) {
                    out.warnings.push("La captura de audio de aplicación de OBS no se importa: usa una salida de audio o Voicemeeter.".into());
                }
                continue;
            }
            _ => continue,
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        let gate_db = v["filters"].as_array().into_iter().flatten().find(|f| f["id"] == "noise_gate_filter" && f["enabled"].as_bool().unwrap_or(true)).map(|f| f["settings"]["open_threshold"].as_f64().unwrap_or(-26.0) as f32);
        let volume = v["volume"].as_f64().unwrap_or(1.0) as f32;
        let muted = v["muted"].as_bool().unwrap_or(false);
        out.audio.push(AudioSource { id: new_id(), name, kind, fader: Fader { volume, muted }, gate_db });
    }

    // transición
    let cur = root["current_transition"].as_str().unwrap_or("");
    let ttype = root["transitions"].as_array().into_iter().flatten().find(|t| t["name"].as_str() == Some(cur)).and_then(|t| t["id"].as_str()).unwrap_or(if cur.to_lowercase().contains("corte") || cur.to_lowercase() == "cut" { "cut_transition" } else { "fade_transition" });
    let ms = root["transition_duration"].as_u64().unwrap_or(300) as u32;
    let mut tr = if ttype == "cut_transition" { Transition::Cut } else { Transition::Fade };
    let tset = root["transitions"].as_array().into_iter().flatten().find(|t| t["name"].as_str() == Some(cur)).map(|t| &t["settings"]);
    if ttype == "obs_stinger_transition"
        && let Some(path) = tset.and_then(|t| t["path"].as_str()).filter(|p| !p.is_empty())
    {
        let point = tset.and_then(|t| t["transition_point"].as_u64()).unwrap_or(500) as u32;
        if !std::path::Path::new(path).exists() {
            out.warnings.push(format!("El vídeo de la transición «{cur}» no existe: {path}"));
        }
        out.stinger = Some((path.to_string(), point));
        tr = Transition::Stinger;
    } else if ttype != "cut_transition" && ttype != "fade_transition" {
        out.warnings.push(format!("La transición «{cur}» se sustituye por un fundido de {ms} ms."));
    }
    out.transition = Some((tr, ms));
    Ok(())
}

fn obs_kind_name(k: &str) -> &str {
    match k {
        "slideshow" | "slideshow_v2" => "presentación de imágenes",
        "vlc_source" => "lista VLC",
        "wasapi_process_output_capture" => "audio de aplicación",
        "ndi_source" => "NDI",
        "obs_spout2_source" => "Spout",
        _ => k,
    }
}

/// Transformación acumulada (grupos y escenas anidadas): punto = off + k·p.
#[derive(Clone, Copy)]
struct Xf {
    ox: f32,
    oy: f32,
    kx: f32,
    ky: f32,
}

impl Xf {
    fn identity() -> Self {
        Self { ox: 0.0, oy: 0.0, kx: 1.0, ky: 1.0 }
    }
}

struct Ctx<'a, 'b> {
    by_name: &'b HashMap<&'a str, Src<'a>>,
    canvas: (u32, u32),
    monitors: &'b [(usize, String, (u32, u32))],
    unsupported: HashMap<String, usize>,
    warned_crop: bool,
    warned_rot: bool,
    out_rescale: Vec<(u64, f32)>,
}

impl Ctx<'_, '_> {
    fn flatten(&mut self, scene_settings: &Value, xf: Xf, visible: bool, depth: u32, out: &mut Vec<Item>) {
        if depth > 6 {
            return;
        }
        for it in scene_settings["items"].as_array().into_iter().flatten() {
            // copias de compatibilidad de los elementos de un grupo: el grupo ya los incluye
            if it["group_item_backup"].as_bool().unwrap_or(false) {
                continue;
            }
            let name = it["name"].as_str().unwrap_or("");
            let Some(src) = self.by_name.get(name) else { continue };
            let vis = visible && it["visible"].as_bool().unwrap_or(true);
            let f = |v: &Value, d: f64| v.as_f64().unwrap_or(d) as f32;
            let (px, py) = (f(&it["pos"]["x"], 0.0), f(&it["pos"]["y"], 0.0));
            let (sx, sy) = (f(&it["scale"]["x"], 1.0), f(&it["scale"]["y"], 1.0));
            if f(&it["rot"], 0.0).abs() > 0.5 && !self.warned_rot {
                self.warned_rot = true;
                self.unsupported_note("rotación");
            }
            if ["crop_left", "crop_top", "crop_right", "crop_bottom"].iter().any(|k| it[*k].as_i64().unwrap_or(0) != 0) && !self.warned_crop {
                self.warned_crop = true;
                self.unsupported_note("recorte");
            }
            if src.id == "group" || src.id == "scene" {
                // los elementos de un grupo van relativos a su esquina; una escena anidada, al lienzo
                let inner = Xf { ox: xf.ox + xf.kx * px, oy: xf.oy + xf.ky * py, kx: xf.kx * sx, ky: xf.ky * sy };
                self.flatten(src.settings, inner, vis, depth + 1, out);
                continue;
            }
            let Some((kind, size)) = self.convert(src) else { continue };
            let align = it["align"].as_u64().unwrap_or(5);
            let bounds_type = it["bounds_type"].as_u64().unwrap_or(0);
            let (bw, bh) = (f(&it["bounds"]["x"], 0.0), f(&it["bounds"]["y"], 0.0));
            let flip = sx < 0.0;
            let (asx, asy) = (sx.abs(), sy.abs());
            // tamaño del recuadro en coordenadas de la escena
            let (mut w, mut h, mut known) = match size {
                Some((sw, sh)) => (sw as f32 * asx, sh as f32 * asy, true),
                None => (0.0, 0.0, false),
            };
            let mut box_wh = (w, h);
            if bounds_type != 0 && bw > 1.0 && bh > 1.0 {
                box_wh = (bw, bh);
                match (bounds_type, size) {
                    (1, _) => {
                        w = bw;
                        h = bh;
                        known = true;
                    }
                    (_, Some((sw, sh))) => {
                        let (sw, sh) = (sw as f32, sh as f32);
                        let k = match bounds_type {
                            3 => (bw / sw).max(bh / sh),
                            4 => bw / sw,
                            5 => bh / sh,
                            6 => (bw / sw).min(bh / sh).min(1.0),
                            _ => (bw / sw).min(bh / sh),
                        };
                        w = sw * k;
                        h = sh * k;
                    }
                    (_, None) => {
                        // tamaño de la fuente desconocido: ocupar el recuadro
                        w = bw;
                        h = bh;
                        known = true;
                    }
                }
            }
            let (ow, oh) = box_wh;
            let mut x = px - if align & 2 != 0 { ow } else if align & 1 != 0 { 0.0 } else { ow / 2.0 };
            let mut y = py - if align & 8 != 0 { oh } else if align & 4 != 0 { 0.0 } else { oh / 2.0 };
            if flip {
                x -= ow;
            }
            if sy < 0.0 {
                y -= oh;
            }
            // contenido centrado dentro del recuadro de límites
            x += (ow - w) / 2.0;
            y += (oh - h) / 2.0;
            let id = new_id();
            if !known {
                self.out_rescale.push((id, asx * xf.kx));
            }
            out.push(Item {
                id,
                name: name.to_string(),
                kind,
                visible: vis,
                locked: it["locked"].as_bool().unwrap_or(false),
                x: (xf.ox + xf.kx * x).round(),
                y: (xf.oy + xf.ky * y).round(),
                w: if known { (w * xf.kx).round() } else { 0.0 },
                h: if known { (h * xf.ky).round() } else { 0.0 },
                opacity: 1.0,
                flip_h: flip,
            });
        }
    }

    fn unsupported_note(&mut self, what: &str) {
        *self.unsupported.entry(format!("__{what}")).or_insert(0) += 1;
    }

    /// Fuente de OBS → fuente propia y su tamaño natural (si se conoce sin arrancarla).
    fn convert(&mut self, s: &Src) -> Option<(SourceKind, Option<(u32, u32)>)> {
        let st = s.settings;
        let get = |k: &str| st[k].as_str().unwrap_or("").to_string();
        let (cw, ch) = self.canvas;
        let r = match s.id {
            "browser_source" => {
                let local = st["is_local_file"].as_bool().unwrap_or(false);
                let url = if local { get("local_file") } else { get("url") };
                let url = if url.is_empty() { get("url") } else { url };
                let width = st["width"].as_u64().unwrap_or(800) as u32;
                let height = st["height"].as_u64().unwrap_or(600) as u32;
                let css = st.get("css").and_then(|c| c.as_str()).map(String::from).unwrap_or_else(|| OBS_DEFAULT_CSS.into());
                let fps = if st["fps_custom"].as_bool().unwrap_or(false) { st["fps"].as_u64().unwrap_or(30) as u32 } else { 30 };
                let muted = s.v["muted"].as_bool().unwrap_or(false);
                (SourceKind::Browser { url, width, height, css, fps, muted }, Some((width, height)))
            }
            "monitor_capture" => {
                let want = get("monitor_id");
                let idx = st["monitor"].as_u64().map(|i| i as usize + 1);
                let m = self.monitors.iter().find(|(_, id, _)| !want.is_empty() && id.eq_ignore_ascii_case(&want)).or_else(|| idx.and_then(|i| self.monitors.iter().find(|m| m.0 == i))).or(self.monitors.first());
                match m {
                    // el tamaño real llega con el primer frame (el modo de pantalla puede variar)
                    Some((index, _, _)) => (SourceKind::Monitor { index: *index, name: String::new() }, None),
                    None => (SourceKind::Monitor { index: 1, name: String::new() }, None),
                }
            }
            "window_capture" | "game_capture" => {
                let mode = get("capture_mode");
                let win = get("window");
                if s.id == "game_capture" && (mode == "any_fullscreen" || win.is_empty()) {
                    *self.unsupported.entry("__juego_pantalla_completa".into()).or_insert(0) += 1;
                    (SourceKind::Monitor { index: 1, name: String::new() }, None)
                } else {
                    let parts: Vec<String> = win.split(':').map(obs_unescape).collect();
                    let title = parts.first().cloned().unwrap_or_default();
                    let process = parts.get(2).cloned().unwrap_or_default();
                    (SourceKind::Window { title, process }, None)
                }
            }
            "dshow_input" => {
                let dev = get("video_device_id");
                let device = obs_unescape(dev.split(':').next().unwrap_or(""));
                let res = get("resolution");
                let (w, h) = res.split_once('x').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?))).unwrap_or((1280, 720));
                (SourceKind::Camera { device, width: w, height: h }, Some((w, h)))
            }
            "ffmpeg_source" => {
                let local = st["is_local_file"].as_bool().unwrap_or(true);
                let p = if local { get("local_file") } else { get("input") };
                (SourceKind::Media { path: PathBuf::from(p), looped: st["looping"].as_bool().unwrap_or(false) }, None)
            }
            "image_source" => {
                let p = PathBuf::from(get("file"));
                let size = image::image_dimensions(&p).ok();
                (SourceKind::Image { path: p }, size)
            }
            "color_source" | "color_source_v2" | "color_source_v3" => {
                let c = st["color"].as_u64().unwrap_or(0xFFFF_FFFF) as u32;
                let w = st["width"].as_u64().map(|v| v as u32).unwrap_or(cw);
                let h = st["height"].as_u64().map(|v| v as u32).unwrap_or(ch);
                (SourceKind::Color { rgba: abgr(c) }, Some((w, h)))
            }
            "text_gdiplus" | "text_gdiplus_v2" | "text_gdiplus_v3" | "text_ft2_source" | "text_ft2_source_v2" => {
                let ft = s.id.starts_with("text_ft2");
                let font = &st["font"];
                let face = font["face"].as_str().unwrap_or("Arial");
                let flags = font["flags"].as_u64().unwrap_or(0);
                let bold = flags & 1 != 0 || font["style"].as_str().map(|x| x.contains("Bold") || x.contains("Negrita")).unwrap_or(false);
                let italic = flags & 2 != 0;
                let size = font["size"].as_f64().unwrap_or(if ft { 32.0 } else { 36.0 }) as f32;
                let color = if ft { abgr(st["color1"].as_u64().unwrap_or(0xFFFF_FFFF) as u32) } else { with_opacity(abgr(st["color"].as_u64().unwrap_or(0xFFFF_FFFF) as u32), st["opacity"].as_u64()) };
                let outline_on = st["outline"].as_bool().unwrap_or(false);
                let outline = if outline_on { if ft { 2.0 } else { st["outline_size"].as_f64().unwrap_or(2.0) as f32 } } else { 0.0 };
                let outline_color = if ft { [0, 0, 0, 255] } else { with_opacity(abgr(st["outline_color"].as_u64().unwrap_or(0xFF00_0000) as u32), st["outline_opacity"].as_u64()) };
                let background = if ft { [0, 0, 0, 0] } else { with_opacity(abgr(st["bk_color"].as_u64().unwrap_or(0) as u32), Some(st["bk_opacity"].as_u64().unwrap_or(0))) };
                let align = match get("align").as_str() {
                    "center" => TextAlign::Center,
                    "right" => TextAlign::Right,
                    _ => TextAlign::Left,
                };
                let text = get("text");
                let style = TextStyle {
                    text: if text.is_empty() { " ".into() } else { text },
                    font: font_file(face, bold, italic).unwrap_or_else(|| TextStyle::default().font),
                    size,
                    color,
                    outline,
                    outline_color,
                    background,
                    padding: if background[3] > 0 { 8.0 } else { 0.0 },
                    align,
                };
                (SourceKind::Text(style), None)
            }
            "wasapi_input_capture" | "wasapi_output_capture" | "coreaudio_input_capture" | "coreaudio_output_capture" => return None, // van al mezclador
            other => {
                *self.unsupported.entry(other.to_string()).or_insert(0) += 1;
                return None;
            }
        };
        Some(r)
    }
}

/// OBS escapa `:` como `#3A` y `#` como `#22` en los identificadores de ventana/dispositivo.
fn obs_unescape(s: &str) -> String {
    s.replace("#3A", ":").replace("#22", "#")
}

/// Color de OBS (0xAABBGGRR) → RGBA.
fn abgr(c: u32) -> [u8; 4] {
    [(c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8, ((c >> 24) & 0xFF) as u8]
}

fn with_opacity(mut c: [u8; 4], opacity: Option<u64>) -> [u8; 4] {
    if let Some(o) = opacity {
        c[3] = ((o.min(100) as f32 / 100.0) * 255.0).round() as u8;
    }
    c
}

/// Archivo de fuente instalado para una familia (registro de Windows, usuario y sistema).
fn font_file(face: &str, bold: bool, italic: bool) -> Option<String> {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let mut want = face.to_string();
    if bold {
        want.push_str(" Bold");
    }
    if italic {
        want.push_str(" Italic");
    }
    let mut best: Option<(u8, String)> = None;
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut key = HKEY::default();
        if unsafe { RegOpenKeyExW(root, w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts"), Some(0), KEY_READ, &mut key) }.is_err() {
            continue;
        }
        let mut i = 0u32;
        loop {
            let mut name = [0u16; 512];
            let mut nlen = name.len() as u32;
            let mut data = [0u8; 1024];
            let mut dlen = data.len() as u32;
            let mut ty = 0u32;
            let r = unsafe { RegEnumValueW(key, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut ty as *mut u32), Some(data.as_mut_ptr()), Some(&mut dlen)) };
            if r.is_err() {
                break;
            }
            i += 1;
            let n = String::from_utf16_lossy(&name[..nlen as usize]);
            let wide: Vec<u16> = data[..dlen as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
            let file = String::from_utf16_lossy(&wide);
            let label = n.split(" (").next().unwrap_or("").trim();
            // "Arial Bold" o colecciones "Arial Bold & Arial Black"
            let score = if label.eq_ignore_ascii_case(&want) {
                3
            } else if label.split(" & ").any(|p| p.trim().eq_ignore_ascii_case(&want)) {
                2
            } else if !bold && !italic && label.eq_ignore_ascii_case(&format!("{face} Regular")) {
                2
            } else if label.eq_ignore_ascii_case(face) {
                1
            } else {
                0
            };
            if score > 0 && best.as_ref().map(|b| score > b.0).unwrap_or(true) && (file.to_lowercase().ends_with(".ttf") || file.to_lowercase().ends_with(".otf")) {
                best = Some((score, file));
            }
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    best.map(|b| b.1)
}

/// Monitores: (índice de windows-capture, id de interfaz de dispositivo, resolución).
fn monitor_ids() -> Vec<(usize, String, (u32, u32))> {
    use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
    use windows::core::HSTRING;
    let mut out = Vec::new();
    // índice = posición en la enumeración (lo que usa Monitor::from_index), no el número de DISPLAY
    for (i, m) in windows_capture::monitor::Monitor::enumerate().unwrap_or_default().into_iter().enumerate() {
        let index = i + 1;
        let Ok(dev) = m.device_name() else { continue };
        let size = (m.width().unwrap_or(1920), m.height().unwrap_or(1080));
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let id = if unsafe { EnumDisplayDevicesW(&HSTRING::from(dev.as_str()), 0, &mut dd, 1 /* EDD_GET_DEVICE_INTERFACE_NAME */) }.as_bool() {
            String::from_utf16_lossy(&dd.DeviceID).trim_end_matches('\0').to_string()
        } else {
            String::new()
        };
        out.push((index, id, size));
    }
    out
}

/// Notas legibles para los avisos especiales que guarda `unsupported` con prefijo `__`.
pub fn tidy_warnings(w: &mut Vec<String>) {
    for x in w.iter_mut() {
        if x.contains("«__rotación»") {
            *x = "Algunos elementos estaban rotados en OBS; aquí aparecen sin rotar.".into();
        } else if x.contains("«__recorte»") {
            *x = "Algunos elementos tenían recorte en OBS; aquí aparecen completos.".into();
        } else if x.contains("«__juego_pantalla_completa»") {
            *x = "La captura de juego «cualquier pantalla completa» se cambia por la captura de la pantalla 1.".into();
        }
    }
}

/// Lee todo lo elegido de una instalación.
pub fn import(inst: &ObsInstall, collection: usize, profile: Option<usize>) -> Result<Imported, String> {
    let mut out = Imported::default();
    if let Some(p) = profile.and_then(|i| inst.profiles.get(i)) {
        read_profile(&p.1, &mut out);
    }
    let canvas = out.video.as_ref().map(|v| (v.width, v.height)).unwrap_or((1920, 1080));
    let (_, path) = inst.collections.get(collection).ok_or("Colección no encontrada")?;
    read_collection(path, canvas, &mut out)?;
    out.docks = read_docks(&inst.base);
    tidy_warnings(&mut out.warnings);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_escapes() {
        assert_eq!(abgr(0xFF0000FF), [255, 0, 0, 255]);
        assert_eq!(abgr(0x80FF8000), [0, 128, 255, 128]);
        assert_eq!(obs_unescape("Minecraft* 26.4"), "Minecraft* 26.4");
        assert_eq!(obs_unescape("a#3Ab#22c"), "a:b#c");
    }

    /// Colección mínima con grupo, alineación, límites y audio.
    #[test]
    fn converts_scene_with_group() {
        let json = r##"{
          "name": "Prueba", "current_scene": "A", "current_program_scene": "A",
          "scene_order": [{"name": "A"}],
          "transitions": [], "current_transition": "Fundido", "transition_duration": 500,
          "DesktopAudioDevice1": {"id": "wasapi_output_capture", "name": "Audio del escritorio", "settings": {"device_id": "default"}, "volume": 0.5, "muted": true},
          "sources": [
            {"id": "browser_source", "name": "Alertas", "settings": {"url": "https://example.com/a", "width": 400, "height": 200}},
            {"id": "browser_source", "name": "Fondo", "settings": {"is_local_file": true, "local_file": "Z:/x.html", "width": 1920, "height": 1080}},
            {"id": "wasapi_input_capture", "name": "Mic", "settings": {"device_id": "{0.0.1.00000000}.{abc}"}, "volume": 1.0,
             "filters": [{"id": "noise_gate_filter", "settings": {"open_threshold": -30.0}}]},
            {"id": "scene", "name": "A", "canvas_uuid": "6c69626f-6273-4c00-9d88-c5136d61696e", "settings": {"items": [
               {"name": "Fondo", "visible": true, "pos": {"x": 0, "y": 0}, "scale": {"x": 1, "y": 1}, "align": 5, "bounds_type": 0},
               {"name": "G", "visible": true, "pos": {"x": 100, "y": 50}, "scale": {"x": 2, "y": 2}, "align": 5, "bounds_type": 0},
               {"name": "Mic", "visible": true, "pos": {"x": 0, "y": 0}, "scale": {"x": 1, "y": 1}, "align": 5},
               {"name": "Alertas", "visible": true, "pos": {"x": 120, "y": 90}, "scale": {"x": 1, "y": 1}, "align": 5, "group_item_backup": true},
               {"name": "Fotos", "visible": true, "pos": {"x": 0, "y": 0}, "scale": {"x": 1, "y": 1}, "align": 5}
            ]}},
            {"id": "slideshow", "name": "Fotos", "settings": {}}
          ],
          "groups": [
            {"id": "group", "name": "G", "settings": {"items": [
               {"name": "Alertas", "visible": true, "pos": {"x": 10, "y": 20}, "scale": {"x": 0.5, "y": 0.5}, "align": 5, "bounds_type": 0}
            ]}}
          ]
        }"##;
        let p = std::env::temp_dir().join("mcs_obs_test.json");
        std::fs::write(&p, json).unwrap();
        let mut out = Imported::default();
        read_collection(&p, (1920, 1080), &mut out).unwrap();
        assert_eq!(out.scenes.len(), 1);
        let items = &out.scenes[0].items;
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].name, "Fondo");
        assert!(matches!(&items[0].kind, SourceKind::Browser { url, .. } if url == "Z:/x.html"));
        assert_eq!((items[0].w, items[0].h), (1920.0, 1080.0));
        // grupo en (100,50) ×2; alerta en (10,20) ×0.5 dentro → (120,90), 400×200 total
        let a = &items[1];
        assert_eq!((a.x, a.y, a.w, a.h), (120.0, 90.0, 400.0, 200.0));
        assert_eq!(out.audio.len(), 2);
        assert_eq!(out.audio[0].kind, AudioKind::Output { device: None });
        assert!(out.audio[0].fader.muted);
        assert_eq!(out.audio[1].kind, AudioKind::Input { device: Some("wasapi:{0.0.1.00000000}.{abc}".into()) });
        assert_eq!(out.audio[1].gate_db, Some(-30.0));
        assert_eq!(out.transition, Some((Transition::Fade, 500)));
        assert!(out.warnings.iter().any(|w| w.contains("presentación")), "{:?}", out.warnings);
    }

    /// Lee la instalación real de OBS si existe (no modifica nada).
    #[test]
    #[ignore]
    fn real_obs_install() {
        let Some(inst) = detect() else { return };
        let r = import(&inst, inst.current_collection, Some(inst.current_profile)).unwrap();
        println!("{}", r.summary());
        for s in &r.scenes {
            println!("escena {}: {}", s.name, s.items.iter().map(|i| format!("{} {}x{}@{},{}{}", i.name, i.w, i.h, i.x, i.y, if i.visible { "" } else { " (oculto)" })).collect::<Vec<_>>().join(" | "));
        }
        for a in &r.audio {
            println!("audio {} {:?} vol {:.2} mute {}", a.name, a.kind, a.fader.volume, a.fader.muted);
        }
        println!("vídeo {:?}", r.video);
        println!("monitores {:?}", monitor_ids().iter().map(|m| (m.0, m.2)).collect::<Vec<_>>());
        println!("destino {:?}", r.destination.as_ref().map(|d| (d.platform, d.server.clone(), !d.key.is_empty())));
        println!("docks {:?}", r.docks.iter().map(|d| d.title.clone()).collect::<Vec<_>>());
        println!("avisos {:?}", r.warnings);
    }
}
