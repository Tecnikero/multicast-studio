//! Configuración persistente: escenas, ajustes, destinos (claves cifradas con DPAPI).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Identificador único sencillo (tiempo + contador).
pub fn new_id() -> u64 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    t.wrapping_mul(1000).wrapping_add(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceKind {
    /// Monitor completo (índice 1-based de windows-capture).
    Monitor { index: usize, name: String },
    /// Ventana, buscada por título y, si cambia, por proceso.
    Window { title: String, process: String },
    Image { path: PathBuf },
    Color { rgba: [u8; 4] },
    /// Cámara DirectShow (vía FFmpeg), escalada a `width`×`height`.
    Camera { device: String, width: u32, height: u32 },
    /// Texto renderizado con una fuente TTF.
    Text(TextStyle),
    /// Vídeo/audio de archivo (vía FFmpeg); su audio entra en el mezclador.
    Media { path: PathBuf, looped: bool },
    /// Página web (widget, alerta, overlay HTML) con fondo transparente. `url` puede ser una ruta local.
    Browser { url: String, width: u32, height: u32, css: String, fps: u32, muted: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TextStyle {
    pub text: String,
    /// Archivo de fuente: nombre en C:\Windows\Fonts o ruta completa.
    pub font: String,
    pub size: f32,
    pub color: [u8; 4],
    pub outline: f32,
    pub outline_color: [u8; 4],
    pub background: [u8; 4],
    pub padding: f32,
    pub align: TextAlign,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            text: "¡Bienvenidos al directo!".into(),
            font: "segoeuib.ttf".into(),
            size: 72.0,
            color: [255, 255, 255, 255],
            outline: 4.0,
            outline_color: [0, 0, 0, 255],
            background: [0, 0, 0, 0],
            padding: 12.0,
            align: TextAlign::Left,
        }
    }
}

/// Fuentes del sistema ofrecidas en el selector (nombre visible, archivo).
pub const SYSTEM_FONTS: &[(&str, &str)] = &[
    ("Segoe UI", "segoeui.ttf"),
    ("Segoe UI Negrita", "segoeuib.ttf"),
    ("Segoe UI Black", "seguibl.ttf"),
    ("Arial", "arial.ttf"),
    ("Arial Negrita", "arialbd.ttf"),
    ("Arial Black", "ariblk.ttf"),
    ("Bahnschrift", "bahnschrift.ttf"),
    ("Impact", "impact.ttf"),
    ("Verdana", "verdana.ttf"),
    ("Georgia", "georgia.ttf"),
    ("Consolas", "consola.ttf"),
    ("Comic Sans MS", "comic.ttf"),
    ("Times New Roman", "times.ttf"),
];

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Fader {
    /// Ganancia lineal (1.0 = 0 dB).
    pub volume: f32,
    pub muted: bool,
}

impl Default for Fader {
    fn default() -> Self {
        Self { volume: 1.0, muted: false }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AudioKind {
    /// Lo que suena en un dispositivo de salida (loopback WASAPI). `None` = predeterminado.
    Output { device: Option<String> },
    /// Micrófono / entrada de línea. `None` = predeterminado.
    Input { device: Option<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioSource {
    pub id: u64,
    pub name: String,
    pub kind: AudioKind,
    #[serde(default)]
    pub fader: Fader,
    /// Puerta de ruido: umbral en dBFS (None = desactivada).
    #[serde(default)]
    pub gate_db: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub master: Fader,
    pub sources: Vec<AudioSource>,
    /// Faders del audio de las fuentes multimedia (clave = id del elemento).
    pub media: std::collections::HashMap<u64, Fader>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            master: Fader::default(),
            sources: vec![
                AudioSource { id: new_id(), name: "Audio del escritorio".into(), kind: AudioKind::Output { device: None }, fader: Fader::default(), gate_db: None },
                AudioSource { id: new_id(), name: "Micrófono".into(), kind: AudioKind::Input { device: None }, fader: Fader::default(), gate_db: None },
            ],
            media: Default::default(),
        }
    }
}

impl SourceKind {
    pub fn icon(&self) -> &'static str {
        match self {
            SourceKind::Monitor { .. } => "[PAN]",
            SourceKind::Window { .. } => "[VEN]",
            SourceKind::Image { .. } => "[IMG]",
            SourceKind::Color { .. } => "[COL]",
            SourceKind::Camera { .. } => "[CAM]",
            SourceKind::Text(_) => "[TXT]",
            SourceKind::Media { .. } => "[VID]",
            SourceKind::Browser { .. } => "[WEB]",
        }
    }
    /// ¿Necesita un hilo de captura / carga?
    pub fn has_feed(&self) -> bool {
        !matches!(self, SourceKind::Color { .. })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: u64,
    pub name: String,
    pub kind: SourceKind,
    pub visible: bool,
    #[serde(default)]
    pub locked: bool,
    /// Posición y tamaño en píxeles del lienzo. w/h = 0 => tamaño automático al recibir el primer frame.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default = "one")]
    pub opacity: f32,
    #[serde(default)]
    pub flip_h: bool,
}

fn one() -> f32 {
    1.0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Scene {
    pub id: u64,
    pub name: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Platform {
    Twitch,
    YouTube,
    Kick,
    Facebook,
    Trovo,
    TikTok,
    Custom,
}

impl Platform {
    pub const ALL: [Platform; 7] = [
        Platform::Twitch,
        Platform::YouTube,
        Platform::Kick,
        Platform::Facebook,
        Platform::Trovo,
        Platform::TikTok,
        Platform::Custom,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Platform::Twitch => "Twitch",
            Platform::YouTube => "YouTube",
            Platform::Kick => "Kick",
            Platform::Facebook => "Facebook",
            Platform::Trovo => "Trovo",
            Platform::TikTok => "TikTok",
            Platform::Custom => "RTMP personalizado",
        }
    }
    pub fn default_server(self) -> &'static str {
        match self {
            Platform::Twitch => "rtmp://live.twitch.tv/app",
            Platform::YouTube => "rtmp://a.rtmp.youtube.com/live2",
            Platform::Facebook => "rtmps://live-api-s.facebook.com:443/rtmp",
            Platform::Trovo => "rtmp://livepush.trovo.live/live",
            _ => "",
        }
    }
    pub fn help(self) -> &'static str {
        match self {
            Platform::Twitch => "Clave en dashboard.twitch.tv → Configuración → Transmisión.",
            Platform::YouTube => "Clave en YouTube Studio → Emitir en directo.",
            Platform::Kick => "Copia la Stream URL (rtmps://…) y la Stream Key de kick.com → Dashboard → Settings → Stream. Si la URL no termina en /app, se añade sola.",
            Platform::Facebook => "Clave en Facebook → Live Producer → Usar clave de transmisión.",
            Platform::Trovo => "Clave en Trovo → Creator Studio → Stream Settings.",
            Platform::TikTok => "TikTok entrega URL de servidor y clave en LIVE Center (solo cuentas con acceso).",
            Platform::Custom => "Cualquier servidor RTMP/RTMPS (p. ej. rtmp://mi-servidor/live).",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Destination {
    pub id: u64,
    pub platform: Platform,
    pub name: String,
    pub server: String,
    /// Clave en claro solo en memoria; en disco se guarda `key_enc`.
    #[serde(skip)]
    pub key: String,
    #[serde(default)]
    pub key_enc: String,
    pub enabled: bool,
    /// La clave cifrada no se pudo descifrar (config copiada de otro usuario o equipo): se
    /// conserva `key_enc` tal cual al guardar hasta que el usuario escriba una clave nueva.
    #[serde(skip)]
    pub key_unreadable: bool,
}

impl Destination {
    pub fn new(platform: Platform) -> Self {
        Self {
            id: new_id(),
            platform,
            name: platform.name().to_string(),
            server: platform.default_server().to_string(),
            key: String::new(),
            key_enc: String::new(),
            enabled: false,
            key_unreadable: false,
        }
    }
    /// URL completa servidor/clave.
    pub fn url(&self) -> String {
        let s = self.server_url();
        if self.key.trim().is_empty() { s } else { format!("{}/{}", s, self.key.trim()) }
    }

    /// Servidor tal como se usa al conectar (sin la clave).
    pub fn server_url(&self) -> String {
        let mut s = self.server.trim().trim_end_matches('/').to_string();
        // Kick (Amazon IVS) da el servidor sin ruta: OBS lo acepta, pero FFmpeg toma la primera
        // parte de la ruta como «app» de RTMP y usaría la clave como app. IVS espera /app/<clave>.
        let host_only = s.split_once("://").map(|(_, rest)| !rest.contains('/')).unwrap_or(false);
        if host_only && (self.platform == Platform::Kick || s.contains("live-video.net")) {
            s.push_str("/app");
        }
        s
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Encoder {
    X264,
    Nvenc,
    Qsv,
    Amf,
}

impl Encoder {
    pub const ALL: [Encoder; 4] = [Encoder::X264, Encoder::Nvenc, Encoder::Qsv, Encoder::Amf];
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Encoder::X264 => "libx264",
            Encoder::Nvenc => "h264_nvenc",
            Encoder::Qsv => "h264_qsv",
            Encoder::Amf => "h264_amf",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Encoder::X264 => "x264 (CPU)",
            Encoder::Nvenc => "NVIDIA NVENC",
            Encoder::Qsv => "Intel QuickSync",
            Encoder::Amf => "AMD AMF",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Transition {
    Cut,
    Fade,
    /// Vídeo que tapa el cambio (archivo en `stinger_path`).
    Stinger,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Buscar actualizaciones al iniciar (solo consulta el canal de versiones; no envía datos).
    pub update_check: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_bitrate: u32,
    pub audio_bitrate: u32,
    pub keyframe_sec: u32,
    pub encoder: Encoder,
    pub x264_preset: String,
    pub record_path: PathBuf,
    pub record_mkv: bool,
    pub transition: Transition,
    pub transition_ms: u32,
    pub stinger_path: String,
    /// Momento (ms) del vídeo en que se cambia de escena.
    pub stinger_point_ms: u32,
    /// FPS de la vista previa (la emisión no se ve afectada). 0 = sin vista previa.
    pub preview_fps: u32,
    /// Aviso grande y en la barra de tareas cuando el micrófono está silenciado.
    pub mute_warning: bool,
    /// Grabar en el disco cada vez que se emite (y parar la grabación al parar la emisión).
    pub record_with_stream: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 30,
            video_bitrate: 6000,
            audio_bitrate: 160,
            keyframe_sec: 2,
            encoder: Encoder::X264,
            x264_preset: "veryfast".into(),
            record_path: dirs::video_dir().unwrap_or_else(|| PathBuf::from(".")),
            record_mkv: true,
            transition: Transition::Fade,
            stinger_path: String::new(),
            stinger_point_ms: 500,
            preview_fps: 30,
            transition_ms: 300,
            update_check: true,
            mute_warning: true,
            record_with_stream: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CasterlabsConfig {
    pub chat_url: String,
    pub activity_url: String,
    pub viewers_url: String,
    /// Docks adicionales (cualquier página web), p. ej. importados de OBS.
    pub docks: Vec<DockCfg>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct DockCfg {
    pub title: String,
    pub url: String,
}

impl CasterlabsConfig {
    /// Todos los docks con URL, en orden de pestañas.
    pub fn all_docks(&self) -> Vec<DockCfg> {
        let mut v: Vec<DockCfg> = [("Chat", &self.chat_url), ("Actividad", &self.activity_url), ("Espectadores", &self.viewers_url)]
            .into_iter()
            .filter(|(_, u)| !u.trim().is_empty())
            .map(|(t, u)| DockCfg { title: t.into(), url: u.trim().into() })
            .collect();
        v.extend(self.docks.iter().filter(|d| !d.url.trim().is_empty()).cloned());
        v
    }
}

/// Id de la entrada del mezclador para el audio de las fuentes de navegador.
pub const BROWSER_AUDIO_ID: u64 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub settings: Settings,
    pub scenes: Vec<Scene>,
    pub active_scene: u64,
    pub destinations: Vec<Destination>,
    pub casterlabs: CasterlabsConfig,
    pub audio: AudioConfig,
    pub layout: LayoutCfg,
    pub chat: ChatCfg,
    /// Emotes en el chat (Twitch, Kick, BetterTTV, FFZ, 7TV).
    pub chat_emotes: bool,
    /// Tamaño de la letra del chat (puntos).
    pub chat_text: f32,
    /// Apps de desarrollador para escribir en el chat (Twitch, Kick).
    pub chat_apps: ChatApps,
    pub hotkeys: Vec<Hotkey>,
}

/// Qué hace un atajo de teclado global.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    /// Cambiar a la escena con este id.
    Scene(u64),
    /// Silenciar / activar la entrada de audio con este id (`MASTER_ID` = salida general).
    Mute(u64),
    Stream,
    Record,
}

/// Id de «Master» en `HotkeyAction::Mute`.
pub const MASTER_ID: u64 = u64::MAX;

/// Combinación de teclas (`key` = código de tecla virtual de Windows).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hotkey {
    pub action: HotkeyAction,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: u32,
}

/// Apps registradas en Twitch y Kick para iniciar sesión y escribir en el chat. El ID de cliente
/// no es secreto; el secreto de Kick se guarda cifrado (DPAPI) como las claves de emisión.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ChatApps {
    pub twitch_client_id: String,
    pub kick_client_id: String,
    pub kick_secret_enc: String,
    #[serde(skip)]
    pub kick_secret: String,
}

/// Chat nativo: canales a leer (vacío = no conectar).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ChatCfg {
    pub kick: String,
    pub twitch: String,
    /// Canal (@nombre, enlace del canal) o enlace/ID del directo.
    pub youtube: String,
    /// @usuario de TikTok.
    pub tiktok: String,
}

impl ChatCfg {
    /// Canales tal como se conectan (sin @, # ni espacios), para comparar si cambió algo.
    pub fn normalized(&self) -> Self {
        Self {
            kick: self.kick.trim().trim_start_matches('@').to_lowercase(),
            twitch: self.twitch.trim().trim_start_matches('#').to_lowercase(),
            youtube: self.youtube.trim().to_string(),
            tiktok: self.tiktok.trim().trim_start_matches('@').to_lowercase(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.kick.trim().is_empty() && self.twitch.trim().is_empty() && self.youtube.trim().is_empty() && self.tiktok.trim().is_empty()
    }
}

/// Paneles de la ventana.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum DockId {
    Scenes,
    Sources,
    Mixer,
    Transition,
    Controls,
    Casterlabs,
    Chat,
    Events,
}

impl DockId {
    pub const ALL: [DockId; 8] = [DockId::Scenes, DockId::Sources, DockId::Mixer, DockId::Transition, DockId::Controls, DockId::Events, DockId::Chat, DockId::Casterlabs];
    pub fn label(self) -> &'static str {
        match self {
            DockId::Scenes => "Escenas",
            DockId::Sources => "Fuentes",
            DockId::Mixer => "Mezclador de audio",
            DockId::Transition => "Transición",
            DockId::Controls => "Controles",
            DockId::Casterlabs => "Casterlabs (web)",
            DockId::Chat => "Chat",
            DockId::Events => "Eventos",
        }
    }
}

/// Zona donde va un panel.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum DockArea {
    Bottom,
    Left,
    Right,
    Hidden,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct DockPlace {
    pub id: DockId,
    pub area: DockArea,
    /// Parte del espacio de la zona (relativo a los demás de la misma zona).
    pub weight: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LayoutCfg {
    /// Orden = orden en pantalla dentro de cada zona.
    pub docks: Vec<DockPlace>,
    pub bottom_h: f32,
    pub left_w: f32,
    pub right_w: f32,
    /// Tamaño de letra/interfaz (1.0 = normal).
    pub ui_scale: f32,
}

impl Default for LayoutCfg {
    fn default() -> Self {
        let b = |id, weight| DockPlace { id, area: DockArea::Bottom, weight };
        Self {
            docks: vec![
                b(DockId::Scenes, 0.16),
                b(DockId::Sources, 0.21),
                b(DockId::Mixer, 0.34),
                b(DockId::Transition, 0.11),
                b(DockId::Controls, 0.18),
                DockPlace { id: DockId::Events, area: DockArea::Right, weight: 0.4 },
                DockPlace { id: DockId::Chat, area: DockArea::Right, weight: 0.6 },
                // la versión web gasta mucha más memoria: oculta salvo que la pidas
                DockPlace { id: DockId::Casterlabs, area: DockArea::Hidden, weight: 1.0 },
            ],
            bottom_h: 230.0,
            left_w: 260.0,
            right_w: 300.0,
            ui_scale: 1.0,
        }
    }
}

impl LayoutCfg {
    /// Para pantallas pequeñas: escenas y fuentes a la izquierda, mezclador y controles abajo,
    /// transición y Casterlabs a la derecha.
    pub fn compact() -> Self {
        let p = |id, area, weight| DockPlace { id, area, weight };
        Self {
            docks: vec![
                p(DockId::Scenes, DockArea::Left, 0.45),
                p(DockId::Sources, DockArea::Left, 0.55),
                p(DockId::Mixer, DockArea::Bottom, 0.7),
                p(DockId::Controls, DockArea::Bottom, 0.3),
                p(DockId::Transition, DockArea::Right, 0.25),
                p(DockId::Events, DockArea::Right, 0.3),
                p(DockId::Chat, DockArea::Right, 0.45),
                p(DockId::Casterlabs, DockArea::Hidden, 1.0),
            ],
            bottom_h: 170.0,
            left_w: 220.0,
            right_w: 260.0,
            ui_scale: 0.9,
        }
    }
    /// Completa la lista si falta algún panel (configuraciones antiguas).
    pub fn fix(&mut self) {
        // configuraciones anteriores al chat nativo: el chat ocupa el sitio de Casterlabs web
        if !self.docks.iter().any(|d| d.id == DockId::Chat) {
            let at = self.docks.iter().position(|d| d.id == DockId::Casterlabs);
            let area = at.map(|i| self.docks[i].area).filter(|a| *a != DockArea::Hidden).unwrap_or(DockArea::Right);
            if let Some(i) = at {
                self.docks[i].area = DockArea::Hidden;
            }
            self.docks.insert(at.unwrap_or(self.docks.len()), DockPlace { id: DockId::Chat, area, weight: 1.0 });
        }
        // configuraciones anteriores al panel de eventos: va encima del chat, en su misma zona
        if !self.docks.iter().any(|d| d.id == DockId::Events)
            && let Some(i) = self.docks.iter().position(|d| d.id == DockId::Chat)
        {
            let (area, w) = (self.docks[i].area, self.docks[i].weight);
            self.docks[i].weight = w * 0.6;
            self.docks.insert(i, DockPlace { id: DockId::Events, area, weight: w * 0.4 });
        }
        for id in DockId::ALL {
            if !self.docks.iter().any(|d| d.id == id) {
                self.docks.push(DockPlace { id, area: DockArea::Bottom, weight: 0.2 });
            }
        }
        let mut seen = std::collections::HashSet::new();
        self.docks.retain(|d| seen.insert(d.id));
        for d in &mut self.docks {
            if !d.weight.is_finite() || d.weight <= 0.0 {
                d.weight = 0.2;
            }
        }
        self.ui_scale = if self.ui_scale.is_finite() { self.ui_scale.clamp(0.7, 1.5) } else { 1.0 };
    }
}

impl Default for Config {
    fn default() -> Self {
        let scene = Scene {
            id: new_id(),
            name: "Escena principal".into(),
            items: vec![Item {
                id: new_id(),
                name: "Fondo".into(),
                kind: SourceKind::Color { rgba: [32, 28, 64, 255] },
                visible: true,
                locked: false,
                x: 0.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0,
                opacity: 1.0,
                flip_h: false,
            }],
        };
        Self {
            settings: Settings::default(),
            active_scene: scene.id,
            scenes: vec![scene],
            destinations: vec![
                Destination::new(Platform::Twitch),
                Destination::new(Platform::YouTube),
                Destination::new(Platform::Kick),
            ],
            casterlabs: CasterlabsConfig::default(),
            audio: AudioConfig::default(),
            layout: LayoutCfg::default(),
            chat: ChatCfg::default(),
            chat_emotes: true,
            chat_text: 13.0,
            chat_apps: ChatApps::default(),
            hotkeys: Vec::new(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        if let Ok(dir) = std::env::var("MCS_CONFIG_DIR") {
            return PathBuf::from(dir).join("config.json");
        }
        // las pruebas nunca tocan el perfil real (config, sesiones del chat, registro…)
        #[cfg(test)]
        return std::env::temp_dir().join("mcs-pruebas").join("config.json");
        #[allow(unreachable_code)]
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("MultiCastStudio").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        let mut cfg: Config = match std::fs::read_to_string(&path) {
            Err(_) => Config::default(), // primera vez
            Ok(s) => match serde_json::from_str(&s) {
                Ok(c) => c,
                Err(e) => {
                    // nunca sobrescribir una configuración que no se pudo leer: se aparta una copia
                    let bak = path.with_extension(format!("json.ilegible-{}", crate::output::timestamp().replace(' ', "_")));
                    let _ = std::fs::copy(&path, &bak);
                    crate::output::log_to_file(&format!("[CONFIG] no se pudo leer la configuración ({e}); copia guardada en {}", bak.display()));
                    Config::default()
                }
            },
        };
        if cfg.scenes.is_empty() {
            cfg = Config::default();
        }
        if !cfg.scenes.iter().any(|s| s.id == cfg.active_scene) {
            cfg.active_scene = cfg.scenes[0].id;
        }
        for d in &mut cfg.destinations {
            match dpapi::decrypt_hex(&d.key_enc) {
                Some(k) => d.key = k,
                None if !d.key_enc.is_empty() => {
                    d.key_unreadable = true;
                    crate::output::log_to_file(&format!("[CONFIG] la clave del destino \"{}\" no se puede descifrar con este usuario de Windows: escríbela de nuevo (la cifrada se conserva)", d.name));
                }
                None => {}
            }
        }
        if let Some(k) = dpapi::decrypt_hex(&cfg.chat_apps.kick_secret_enc) {
            cfg.chat_apps.kick_secret = k;
        }
        cfg.layout.fix();
        cfg.chat_text = if cfg.chat_text.is_finite() { cfg.chat_text.clamp(10.0, 24.0) } else { 13.0 };
        cfg
    }

    /// Turno para guardar: se pide al copiar la configuración (así una copia vieja que se
    /// escribe tarde, desde otro hilo, nunca pisa a una más nueva).
    pub fn save_turn() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_as(Self::save_turn())
    }

    pub fn save_as(&self, turn: u64) -> anyhow::Result<()> {
        static LAST: parking_lot::Mutex<u64> = parking_lot::Mutex::new(0);
        let mut last = LAST.lock();
        if turn < *last {
            return Ok(());
        }
        self.write()?;
        *last = turn;
        Ok(())
    }

    fn write(&self) -> anyhow::Result<()> {
        let mut copy = self.clone();
        for d in &mut copy.destinations {
            if d.key.is_empty() && d.key_unreadable {
                continue; // conservar la cifrada que no se pudo leer
            }
            d.key_enc = if d.key.is_empty() { String::new() } else { dpapi::encrypt_hex(&d.key)? };
        }
        if copy.chat_apps.kick_secret.is_empty() {
            copy.chat_apps.kick_secret_enc.clear();
        } else if dpapi::decrypt_hex(&copy.chat_apps.kick_secret_enc).as_deref() != Some(copy.chat_apps.kick_secret.as_str()) {
            copy.chat_apps.kick_secret_enc = dpapi::encrypt_hex(&copy.chat_apps.kick_secret)?;
        }
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&copy)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn scene(&self, id: u64) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.id == id)
    }
    pub fn active(&self) -> Option<&Scene> {
        self.scene(self.active_scene)
    }
    pub fn active_mut(&mut self) -> Option<&mut Scene> {
        let id = self.active_scene;
        self.scenes.iter_mut().find(|s| s.id == id)
    }
}

/// Cifrado de claves con la API de protección de datos de Windows (ligado al usuario).
pub mod dpapi {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn from_hex(s: &str) -> Option<Vec<u8>> {
        if s.len() % 2 != 0 {
            return None;
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
    }

    pub fn encrypt_hex(plain: &str) -> anyhow::Result<String> {
        let input = CRYPT_INTEGER_BLOB { cbData: plain.len() as u32, pbData: plain.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
            Ok(to_hex(&bytes))
        }
    }

    pub fn decrypt_hex(hex: &str) -> Option<String> {
        if hex.is_empty() {
            return Some(String::new());
        }
        let mut data = from_hex(hex)?;
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_mut_ptr() };
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
            String::from_utf8(bytes).ok()
        }
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn kick_url_gets_app() {
        let mut d = Destination::new(Platform::Kick);
        d.server = "rtmps://fa723fc1b171.global-contribute.live-video.net".into();
        d.key = "sk_x".into();
        assert_eq!(d.url(), "rtmps://fa723fc1b171.global-contribute.live-video.net/app/sk_x");
        d.server = "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app/".into();
        assert_eq!(d.url(), "rtmps://fa723fc1b171.global-contribute.live-video.net:443/app/sk_x");
        let mut t = Destination::new(Platform::Twitch);
        t.server = "rtmp://live.twitch.tv/app".into();
        t.key = "k".into();
        assert_eq!(t.url(), "rtmp://live.twitch.tv/app/k");
        let mut f = Destination::new(Platform::Custom);
        f.server = "C:/grabaciones/a.flv".into();
        assert_eq!(f.url(), "C:/grabaciones/a.flv");
    }
}

#[cfg(test)]
mod crash_cfg {
    use super::*;

    /// Prepara un perfil (MCS_CONFIG_DIR) que emite a un servidor RTMP local, para probar el
    /// reinicio tras un fallo. `MCS_CONFIG_DIR=… cargo test make_local_profile -- --ignored`
    #[test]
    #[ignore]
    fn make_local_profile() {
        let mut c = Config::default();
        c.settings.width = 640;
        c.settings.height = 360;
        c.settings.encoder = Encoder::X264;
        c.settings.x264_preset = "ultrafast".into();
        c.settings.record_path = std::env::temp_dir().join("mcs_crash_test");
        let mut d = Destination::new(Platform::Custom);
        d.name = "Local".into();
        d.server = "rtmp://127.0.0.1:19360/live".into();
        d.key = "prueba".into();
        d.enabled = true;
        c.destinations = vec![d];
        c.save().unwrap();
        println!("perfil en {}", Config::path().display());
    }
}

#[cfg(test)]
mod save_order {
    use super::*;

    /// Una copia vieja que llega tarde no pisa a la nueva.
    #[test]
    fn old_copy_never_wins() {
        let (mut a, mut b) = (Config::default(), Config::default());
        a.chat_text = 11.0;
        b.chat_text = 19.0;
        let (ta, tb) = (Config::save_turn(), Config::save_turn());
        b.save_as(tb).unwrap();
        a.save_as(ta).unwrap();
        assert_eq!(Config::load().chat_text, 19.0);
    }
}
