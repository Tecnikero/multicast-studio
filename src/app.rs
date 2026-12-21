//! Interfaz (egui): vista previa editable, escenas, fuentes, destinos, ajustes y controles.

use crate::audio::{self, DeviceInfo, Mixer};
use crate::config::{Hotkey, HotkeyAction, MASTER_ID, DockArea, DockId, DockPlace, LayoutCfg, 
    AudioKind, AudioSource, BROWSER_AUDIO_ID, CasterlabsConfig, Config, Destination, DockCfg, Encoder, Fader, Item, Platform, SYSTEM_FONTS, Scene, Settings, SourceKind,
    TextAlign, TextStyle, Transition, new_id,
};
use std::collections::HashMap;
use crate::output::{Kind, Level, OutputHub, OutputManager};
use crate::sources::{self, CaptureTarget, SourceManager};
use crate::state::{CompStats, Preview, Shared, SharedRef, TransitionState};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use eframe::wgpu;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ACCENT: Color32 = Color32::from_rgb(70, 110, 190);
const LIVE: Color32 = Color32::from_rgb(255, 59, 78);
const OK: Color32 = Color32::from_rgb(46, 204, 113);
const MUTED: Color32 = Color32::from_rgb(140, 140, 145);

#[derive(Clone, Copy)]
enum Handle {
    Move,
    Resize { left: bool, top: bool, right: bool, bottom: bool },
}

/// Altos de filas ya medidos: las que quedan fuera de la vista no se vuelven a maquetar.
struct RowCache<K> {
    key: (u32, u32, bool),
    h: HashMap<K, f32>,
}

impl<K> Default for RowCache<K> {
    fn default() -> Self {
        Self { key: (0, 0, false), h: HashMap::new() }
    }
}

impl<K: std::hash::Hash + Eq + Copy + std::fmt::Debug> RowCache<K> {
    /// Dibuja la fila si se ve (o si aún no se sabe su alto); si no, solo deja el hueco.
    fn row(&mut self, ui: &mut egui::Ui, k: K, draw: impl FnOnce(&mut egui::Ui)) {
        let top = ui.cursor().min.y;
        let clip = ui.clip_rect();
        if let Some(h) = self.h.get(&k)
            && (top + h < clip.min.y - 40.0 || top > clip.max.y + 40.0)
        {
            ui.allocate_space(Vec2::new(ui.available_width(), *h));
            return;
        }
        let r = ui.push_id(k, draw).response.rect;
        self.h.insert(k, r.height());
    }

    /// Lo medido solo vale para este ancho, letra y modo.
    fn set_key(&mut self, w: f32, font: f32, flag: bool) {
        let k = (w.round() as u32, (font * 10.0) as u32, flag);
        if self.key != k {
            self.key = k;
            self.h.clear();
        }
    }
}

/// Deshacer / rehacer de escenas y fuentes. Los pasos se cierran al guardar (medio segundo sin
/// cambios), así un arrastre entero es un solo paso.
#[derive(Default)]
struct Undo {
    /// Último estado cerrado.
    base: Vec<Scene>,
    back: Vec<Snapshot>,
    fwd: Vec<Snapshot>,
}

struct Snapshot {
    scenes: Vec<Scene>,
    /// Volumen de los vídeos (por si se recupera uno borrado).
    media: Vec<(u64, Fader)>,
}

impl Undo {
    const MAX: usize = 50;

    fn media(c: &Config) -> Vec<(u64, Fader)> {
        c.audio.media.iter().map(|(k, v)| (*k, *v)).collect()
    }

    /// Cierra el paso en curso si las escenas cambiaron.
    fn commit(&mut self, c: &Config) {
        if self.base == c.scenes {
            return;
        }
        if !self.base.is_empty() {
            let scenes = std::mem::take(&mut self.base);
            self.back.push(Snapshot { scenes, media: Self::media(c) });
            if self.back.len() > Self::MAX {
                self.back.remove(0);
            }
            self.fwd.clear();
        }
        self.base = c.scenes.clone();
    }

    /// El tamaño automático de una fuente nueva no es un paso aparte.
    fn absorb(&mut self, it: &Item) {
        for b in self.base.iter_mut().flat_map(|s| s.items.iter_mut()).filter(|b| b.id == it.id) {
            (b.x, b.y, b.w, b.h) = (it.x, it.y, it.w, it.h);
        }
    }

    /// Aplica el paso anterior (o siguiente). false = no hay más.
    fn step(&mut self, c: &mut Config, redo: bool) -> bool {
        self.commit(c);
        let (from, to) = if redo { (&mut self.fwd, &mut self.back) } else { (&mut self.back, &mut self.fwd) };
        let Some(s) = from.pop() else { return false };
        let media = Self::media(c);
        to.push(Snapshot { scenes: std::mem::take(&mut c.scenes), media });
        c.scenes = s.scenes;
        for (id, f) in s.media {
            c.audio.media.entry(id).or_insert(f);
        }
        if !c.scenes.iter().any(|x| x.id == c.active_scene)
            && let Some(first) = c.scenes.first()
        {
            c.active_scene = first.id;
        }
        self.base = c.scenes.clone();
        true
    }
}

/// Lo que se puede hacer con una escena desde su menú (clic derecho) o los botones.
#[derive(Clone, Copy)]
enum SceneAct {
    Rename,
    Duplicate,
    Up,
    Down,
    Delete,
}

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    Eye,
    Lock,
}

/// Botón pequeño con icono dibujado (la letra de la app no trae estos símbolos).
fn icon_button(ui: &mut egui::Ui, icon: Icon, on: bool, tip: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, tip));
    let p = ui.painter();
    if r.hovered() {
        p.rect_filled(rect, CornerRadius::same(4), Color32::from_gray(58));
    }
    let col = match (icon, on, r.hovered()) {
        (Icon::Lock, true, _) => Color32::from_rgb(241, 196, 15),
        (_, true, _) => Color32::from_gray(215),
        (_, false, true) => Color32::from_gray(170),
        (_, false, false) => Color32::from_gray(95),
    };
    let st = egui::Stroke::new(1.5, col);
    let c = rect.center();
    match icon {
        Icon::Eye => {
            // párpados: dos arcos; pupila; tachado si está oculta
            let arc = |up: f32| (0..=10).map(|i| { let t = i as f32 / 10.0; Pos2::new(c.x - 7.0 + 14.0 * t, c.y + up * 4.6 * (std::f32::consts::PI * t).sin()) }).collect::<Vec<_>>();
            p.add(egui::Shape::line(arc(-1.0), st));
            p.add(egui::Shape::line(arc(1.0), st));
            p.circle_filled(c, 2.2, col);
            if !on {
                p.line_segment([c + Vec2::new(-6.0, 5.5), c + Vec2::new(6.0, -5.5)], st);
            }
        }
        Icon::Lock => {
            let body = Rect::from_center_size(c + Vec2::new(0.0, 2.5), Vec2::new(10.0, 7.5));
            p.rect_filled(body, CornerRadius::same(2), col);
            // arco: cerrado, o girado hacia un lado si está libre
            let x = if on { 0.0 } else { 4.0 };
            let mut pts = vec![Pos2::new(c.x - 3.0 + x, body.top())];
            pts.extend((0..=8).map(|i| { let a = std::f32::consts::PI * (1.0 - i as f32 / 8.0); Pos2::new(c.x + x + 3.0 * a.cos(), c.y - 3.5 - 3.0 * a.sin()) }));
            pts.push(Pos2::new(c.x + 3.0 + x, if on { body.top() } else { c.y - 2.0 }));
            p.add(egui::Shape::line(pts, st));
        }
    }
    r.on_hover_text(tip).clicked()
}

/// Lo que se puede hacer con una fuente desde su menú (clic derecho).
enum ItemAct {
    Props,
    Duplicate,
    CopyTo(u64),
    Fit(bool),
    Center,
    Flip,
    Vis,
    Lock,
    Move(i32),
    Restart,
    Delete,
}

struct Drag {
    id: u64,
    handle: Handle,
    start: Pos2,
    orig: (f32, f32, f32, f32),
}

enum Dialog {
    AddSource { step: AddStep },
    Properties { id: u64, name: String, opacity: f32, flip: bool, kind: SourceKind, cams: Vec<String>, targets: Vec<CaptureTarget> },
    Audio { src: AudioSource, is_new: bool, devices: Vec<DeviceInfo> },
    Destinations(Vec<Destination>),
    Settings(Box<Settings>),
    Casterlabs(CasterlabsConfig),
    ImportObs(Box<ImportState>),
    RenameScene { id: u64, name: String, is_new: bool },
    ConfirmStop,
    Log,
    About { desc: String, result: Option<Result<std::path::PathBuf, String>> },
    ConfirmExit,
}

/// Estado del buscador de actualizaciones (hilo en segundo plano).
#[derive(Clone, Default)]
pub enum UpdState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(crate::update::Manifest),
    Downloading(crate::update::Manifest, Arc<std::sync::atomic::AtomicU64>),
    Ready(crate::update::Manifest, std::path::PathBuf),
    Error(String),
}

/// Acceso a la beta por invitación (crate::access).
pub struct AccessUi {
    /// El sistema está configurado en esta compilación.
    enabled: bool,
    valid: Option<crate::access::License>,
    reason: crate::access::LicErr,
    code: String,
    busy: bool,
    result: Arc<Mutex<Option<Result<crate::access::License, crate::access::ApiErr>>>>,
    error: Option<String>,
    online: Arc<Mutex<Option<bool>>>,
    /// Solo depuración: código para la prueba automática de la pantalla (MCS_TEST_ACCESS_CODE).
    test_code: Option<String>,
}

impl AccessUi {
    fn new() -> Self {
        use crate::access::*;
        let cfg = config();
        let mut a = Self {
            enabled: cfg.enabled(),
            valid: None,
            reason: LicErr::Missing,
            code: String::new(),
            busy: false,
            result: Arc::new(Mutex::new(None)),
            error: None,
            online: Arc::new(Mutex::new(None)),
            test_code: if cfg!(debug_assertions) { std::env::var("MCS_TEST_ACCESS_CODE").ok() } else { None },
        };
        if !a.enabled {
            return a;
        }
        let dir = data_dir();
        let now = now_secs();
        match installation_id(&dir).map_err(|_| LicErr::Corrupt).and_then(|id| load(&dir, &cfg.pubkey().unwrap_or_default(), &id, now)) {
            Ok(l) => {
                crate::output::log_to_file(&format!("[ACCESO] beta activada (caduca en {} días)", l.days_left(now)));
                if l.needs_renewal(now) {
                    // en segundo plano; sin conexión no pasa nada hasta que caduque
                    let act = l.activation.clone();
                    std::thread::spawn(move || match renew(config(), &data_dir(), &act) {
                        Ok(l) => crate::output::log_to_file(&format!("[ACCESO] autorización renovada (caduca en {} días)", l.days_left(now_secs()))),
                        Err(ApiErr::Revoked) => crate::output::log_to_file("[ACCESO] el servidor indica que el acceso fue retirado: termina al cerrar la app"),
                        Err(e) => crate::output::log_to_file(&format!("[ACCESO] no se pudo renovar ahora ({e:?}); se reintentará")),
                    });
                }
                a.valid = Some(l);
            }
            Err(e) => {
                let why = match &e {
                    LicErr::Expired(_) => "caducada".to_string(),
                    other => format!("{other:?}"),
                };
                crate::output::log_to_file(&format!("[ACCESO] sin autorización válida: {why}"));
                a.reason = e;
                a.ping();
            }
        }
        a
    }

    fn ping(&self) {
        let online = self.online.clone();
        *online.lock() = None;
        std::thread::spawn(move || *online.lock() = Some(crate::access::ping(crate::access::config())));
    }

    /// `renew_activation`: renovar una autorización caducada en vez de canjear un código.
    fn start(&mut self, renew_activation: Option<String>) {
        self.busy = true;
        self.error = None;
        let (slot, code) = (self.result.clone(), self.code.clone());
        std::thread::spawn(move || {
            let (cfg, dir) = (crate::access::config(), crate::access::data_dir());
            let r = match renew_activation {
                Some(a) => crate::access::renew(cfg, &dir, &a),
                None => crate::access::activate(cfg, &dir, &code),
            };
            *slot.lock() = Some(r);
        });
    }

    pub fn allowed(&self) -> bool {
        !self.enabled || self.valid.is_some()
    }
}

const RELEASE_NOTES: &str = include_str!("../docs/beta/CHANGELOG_BETA.md");

enum AddStep {
    Pick,
    Capture { targets: Vec<CaptureTarget>, filter: String },
    Camera { cams: Vec<String>, res: (u32, u32) },
    Browser { url: String, size: (u32, u32) },
}

/// Tamaños típicos de una fuente de navegador.
const BROWSER_SIZES: [(&str, (u32, u32)); 4] = [("Alertas / widget", (800, 600)), ("Chat vertical", (400, 800)), ("Pantalla completa", (1920, 1080)), ("Barra inferior", (1920, 200))];

/// Estado del diálogo de importación desde OBS.
pub struct ImportState {
    inst: crate::obsimport::ObsInstall,
    coll: usize,
    prof: usize,
    analyzed: Option<(usize, usize)>,
    result: Option<Result<crate::obsimport::Imported, String>>,
    replace: bool,
    audio: bool,
    video: bool,
    stream: bool,
    docks: bool,
}

const CAMERA_RES: [(u32, u32); 4] = [(1280, 720), (1920, 1080), (854, 480), (640, 360)];

struct Toast {
    text: String,
    error: bool,
    until: Instant,
}

pub struct App {
    shared: SharedRef,
    sources: Arc<Mutex<SourceManager>>,
    preview: Arc<Mutex<Preview>>,
    stats: Arc<Mutex<CompStats>>,
    outputs: OutputManager,
    device: wgpu::Device,
    renderer: Arc<egui::mutex::RwLock<egui_wgpu::Renderer>>,
    preview_tex: Option<(u64, egui::TextureId)>,
    selected: Option<u64>,
    drag: Option<Drag>,
    dialog: Option<Dialog>,
    toasts: Vec<Toast>,
    save_due: Option<Instant>,
    encoders: (bool, Vec<Encoder>),
    selftest: Option<crate::selftest::SelfTest>,
    chat_auth: crate::chatauth::Auth,
    chat_input: String,
    /// None = todas las plataformas con sesión
    chat_target: Option<crate::chat::Platform>,
    chat_warm: Option<std::time::Instant>,
    emote_cache: crate::emotes::Cache,
    /// Motor gráfico y desde cuándo dibuja (a los 5 s se da por bueno, ver gpu.rs).
    gpu_check: Option<(std::time::Instant, eframe::wgpu::Backend)>,
    accounts_open: bool,
    /// Mensajes del chat para dibujar: (versión, copia).
    chat_view: (u64, Vec<Arc<crate::chat::ChatMsg>>),
    /// Alto ya medido de cada mensaje del chat (por su dirección) y de cada evento.
    chat_rows: RowCache<usize>,
    ev_rows: RowCache<Instant>,
    /// Escala de la interfaz elegida en la barra pero aún sin soltar.
    scale_edit: Option<f32>,
    /// Escala aplicada y última vista en egui (para adoptar Ctrl + / Ctrl −).
    zoom: (f32, f32),
    undo: Undo,
    /// Solo la vista previa (F11): paneles escondidos.
    focus_mode: bool,
    /// La grabación en marcha la empezó la emisión: se para con ella.
    auto_rec: bool,
    save_err: Arc<Mutex<Option<String>>>,
    pub mixer: Arc<Mixer>,
    meters: HashMap<u64, [f32; 2]>,
    master_meter: [f32; 2],
    /// Texto editado: (escala actual, tamaño anterior) para mantener la escala al re-renderizar.
    rescale: HashMap<u64, (f32, (u32, u32))>,
    docks: crate::docks::Docks,
    dock_tab: usize,
    /// Stinger preparado para la próxima transición.
    stinger: Option<crate::stinger::Stinger>,
    playing_stinger: Option<crate::stinger::Stinger>,
    layout_open: bool,
    /// Panel que se está arrastrando en modo edición.
    drag_dock: Option<DockId>,
    chat: Option<crate::chat::Chat>,
    /// Tras reiniciarse por un fallo: qué retomar (emisión / grabación) y desde cuándo.
    resume: Option<(Instant, String)>,
    /// Tipos de evento ocultos en el panel Eventos.
    ev_hidden: std::collections::HashSet<crate::chat::EventKind>,
    /// Eventos de ejemplo (botón «Probar»).
    ev_demo: Vec<crate::chat::ChatEvent>,
    hotkeys: crate::hotkeys::Hotkeys,
    hk_open: bool,
    /// Icono de micrófono silenciado (vista previa) y estado mostrado en la barra de tareas.
    mute_tex: Option<egui::TextureHandle>,
    taskbar_muted: Option<bool>,
    upd: Arc<Mutex<UpdState>>,
    upd_hidden: bool,
    /// Instalador verificado que se abrirá al cerrar la app.
    install_on_exit: Option<(crate::update::Manifest, std::path::PathBuf)>,
    /// Información del sistema para «Acerca de» y el paquete de diagnóstico (se calcula aparte).
    sysinfo: Arc<Mutex<Option<String>>>,
    gpu_name: String,
    exit_ok: bool,
    access: AccessUi,
    /// Atajo que se está asignando (esperando la tecla).
    hk_capture: Option<HotkeyAction>,
    hk_probe: crate::hotkeys::KeyProbe,
    /// Rectángulos de los paneles del último frame (para soltar).
    dock_rects: Vec<(DockId, DockArea, Rect)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let rs = cc.wgpu_render_state.as_ref().expect("se requiere el backend wgpu");
        {
            let i = rs.adapter.get_info();
            crate::output::log_to_file(&format!("GPU: {} ({:?}, controlador {} {})", i.name, i.backend, i.driver, i.driver_info));
            // si la GPU se reinicia (TDR / controlador), queda el motivo y la app se reabre sola
            let backend = i.backend;
            *crate::gpu::CURRENT.lock().unwrap() = Some(backend);
            // un error de validación de la GPU (p. ej. «Failed to wait for GPU to come idle» al
            // reconfigurar la ventana con un juego ocupando la GPU) cerraba la app: se registra
            // y se sigue; el siguiente frame lo reintenta
            rs.device.on_uncaptured_error(std::sync::Arc::new(|e| {
                use std::sync::atomic::{AtomicU64, Ordering};
                static N: AtomicU64 = AtomicU64::new(0);
                let n = N.fetch_add(1, Ordering::Relaxed);
                if n < 10 || n % 500 == 0 {
                    let msg = e.to_string().replace('\n', " ");
                    crate::output::log_to_file(&format!("[GPU] error recuperable #{}: {}", n + 1, msg.chars().take(300).collect::<String>()));
                }
            }));
            rs.device.set_device_lost_callback(move |reason, msg| {
                crate::output::log_to_file(&format!("[ERROR GRAVE] se perdió la GPU ({reason:?}): {msg}"));
                if reason != eframe::wgpu::DeviceLostReason::Destroyed {
                    crate::gpu::on_lost(backend);
                    crate::relaunch_after_gpu_loss();
                }
            });
        }
        style(&cc.egui_ctx);
        let cfg = Config::load();
        let fps = cfg.settings.fps;
        let hub = Arc::new(OutputHub::default());
        let mixer = Mixer::new();
        mixer.sync(&cfg.audio);
        mixer.spawn(hub.clone());
        let shared: SharedRef = Arc::new(Mutex::new(Shared { cfg, transition: None }));
        let sources = Arc::new(Mutex::new(SourceManager::new(fps, mixer.clone())));
        let preview = Arc::new(Mutex::new(Preview::default()));
        let stats = Arc::new(Mutex::new(CompStats::default()));
        let ctx = cc.egui_ctx.clone();
        crate::compositor::spawn(
            rs.device.clone(),
            rs.queue.clone(),
            shared.clone(),
            sources.clone(),
            preview.clone(),
            stats.clone(),
            hub.clone(),
            {
                // la vista previa se redibuja a sus propios FPS (por defecto 30), no a los del lienzo
                let sh = shared.clone();
                let last = Mutex::new(Instant::now());
                move || {
                    let fps = sh.lock().cfg.settings.preview_fps;
                    if fps == 0 {
                        return;
                    }
                    let mut l = last.lock();
                    if l.elapsed() + Duration::from_millis(2) >= Duration::from_micros(1_000_000 / fps as u64) {
                        *l = Instant::now();
                        // con retraso > 0 egui dibuja UN fotograma; `request_repaint()` dibuja dos
                        // («para que se asiente»): la interfaz iba al doble de los FPS de la vista previa
                        if crate::diag::legacy() {
                            ctx.request_repaint();
                        } else {
                            ctx.request_repaint_after(Duration::from_millis(1));
                        }
                    }
                }
            },
        );
        let mut app = Self {
            shared,
            sources,
            preview,
            stats,
            outputs: OutputManager::new(hub),
            device: rs.device.clone(),
            renderer: rs.renderer.clone(),
            preview_tex: None,
            selected: None,
            drag: None,
            dialog: None,
            toasts: Vec::new(),
            save_due: None,
            encoders: crate::output::available_encoders(),
            selftest: crate::selftest::SelfTest::from_env(),
            chat_auth: crate::chatauth::Auth::load(),
            chat_input: String::new(),
            chat_target: None,
            chat_warm: None,
            emote_cache: Default::default(),
            gpu_check: Some((std::time::Instant::now(), rs.adapter.get_info().backend)),
            accounts_open: false,
            chat_view: (u64::MAX, Vec::new()),
            chat_rows: RowCache::default(),
            ev_rows: RowCache::default(),
            scale_edit: None,
            zoom: (1.0, 1.0),
            undo: Undo::default(),
            focus_mode: false,
            auto_rec: false,
            save_err: Default::default(),
            mixer,
            meters: HashMap::new(),
            master_meter: [0.0; 2],
            rescale: HashMap::new(),
            docks: crate::docks::Docks::new(Some(cc.embedded_views().clone())),
            dock_tab: 0,
            stinger: None,
            playing_stinger: None,
            layout_open: false,
            drag_dock: None,
            chat: None,
            resume: std::env::var("MCS_RESUME").ok().filter(|v| !v.is_empty()).map(|v| (Instant::now(), v)),
            ev_hidden: Default::default(),
            ev_demo: Vec::new(),
            hotkeys: {
                let c = cc.egui_ctx.clone();
                crate::hotkeys::Hotkeys::start(move || c.request_repaint())
            },
            hk_open: false,
            mute_tex: None,
            taskbar_muted: None,
            upd: Arc::new(Mutex::new(UpdState::Idle)),
            upd_hidden: false,
            install_on_exit: None,
            sysinfo: Arc::new(Mutex::new(None)),
            gpu_name: {
                let i = rs.adapter.get_info();
                format!("{} ({:?}, controlador {})", i.name, i.backend, i.driver_info)
            },
            exit_ok: false,
            access: AccessUi::new(),
            hk_capture: None,
            hk_probe: Default::default(),
            dock_rects: Vec::new(),
        };
        app.sync_sources();
        app.mixer.spawn_watch();
        {
            let s = app.shared.lock();
            app.undo.commit(&s.cfg);
        }
        let keys = app.shared.lock().cfg.hotkeys.clone();
        app.hotkeys.set(&keys);
        if !app.encoders.0 {
            app.toast("Faltan las bibliotecas de FFmpeg (avcodec, avformat…): reinstala MultiCast Studio. Sin ellas no se puede emitir ni grabar.", true);
        }
        if crate::report::webview2_version().is_none() {
            app.toast("No se encontró WebView2 Runtime: las fuentes de navegador y el chat no funcionarán. Instálalo desde la web de Microsoft.", true);
        }
        if app.shared.lock().cfg.settings.update_check && app.selftest.is_none() {
            app.check_updates(Duration::from_secs(20));
        }
        app
    }

    /// Busca actualizaciones en segundo plano (no bloquea la interfaz).
    fn check_updates(&self, delay: Duration) {
        let upd = self.upd.clone();
        {
            let mut u = upd.lock();
            if matches!(*u, UpdState::Checking | UpdState::Downloading(..)) {
                return;
            }
            *u = UpdState::Checking;
        }
        let _ = std::thread::Builder::new().name("actualizaciones".into()).spawn(move || {
            std::thread::sleep(delay);
            let r = crate::update::check(&crate::update::url());
            let new = match r {
                Ok(Some(m)) => {
                    crate::output::log_to_file(&format!("[ACTUALIZACIÓN] disponible {} (firma verificada)", m.version));
                    // si ya estaba descargada y verificada, queda lista
                    let p = crate::update::download_dir().join(&m.file);
                    if crate::update::verify_file(&p, &m) { UpdState::Ready(m, p) } else { UpdState::Available(m) }
                }
                Ok(None) => UpdState::UpToDate,
                Err(e) => {
                    crate::output::log_to_file(&format!("[ACTUALIZACIÓN] no se pudo comprobar: {e}"));
                    UpdState::Error(e.to_string())
                }
            };
            *upd.lock() = new;
        });
    }

    fn download_update(&self, m: crate::update::Manifest) {
        let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
        *self.upd.lock() = UpdState::Downloading(m.clone(), done.clone());
        let upd = self.upd.clone();
        let _ = std::thread::Builder::new().name("actualizaciones".into()).spawn(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let new = match crate::update::download(&m, &crate::update::download_dir(), &done, &cancel) {
                Ok(p) => {
                    crate::output::log_to_file(&format!("[ACTUALIZACIÓN] {} descargada y verificada (SHA-256 firmado)", m.version));
                    UpdState::Ready(m, p)
                }
                Err(e) => {
                    crate::output::log_to_file(&format!("[ACTUALIZACIÓN] {e}"));
                    UpdState::Error(e.to_string())
                }
            };
            *upd.lock() = new;
        });
    }

    fn activation_screen(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let done = self.access.result.lock().take();
        if let Some(r) = done {
            self.access.busy = false;
            match r {
                Ok(l) => {
                    crate::output::log_to_file(&format!("[ACCESO] beta activada en esta instalación (caduca en {} días)", l.days_left(crate::access::now_secs())));
                    self.access.code.clear();
                    self.access.valid = Some(l);
                    self.toast("Beta activada. ¡Bienvenido a MultiCast Studio!", false);
                    ctx.request_repaint();
                    return;
                }
                Err(e) => {
                    crate::output::log_to_file(&format!("[ACCESO] activación fallida: {e:?}"));
                    *self.access.online.lock() = Some(!matches!(e, crate::access::ApiErr::Offline | crate::access::ApiErr::Unavailable));
                    self.access.error = Some(e.message().to_string());
                }
            }
        }
        if let Some(code) = self.access.test_code.take() {
            self.access.code = code;
            self.access.start(None);
        }
        if self.access.busy || self.access.online.lock().is_none() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        let expired = match &self.access.reason {
            crate::access::LicErr::Expired(l) => Some(l.activation.clone()),
            _ => None,
        };
        let online = *self.access.online.lock();
        let upd = self.upd.lock().clone();
        let mut go: Option<Option<String>> = None;
        let mut retry = false;
        let mut upd_action = 0u8;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.18).max(20.0));
                ui.label(egui::RichText::new("MULTICAST STUDIO BETA").size(12.0).color(ACCENT).strong());
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Bienvenido a MultiCast Studio Beta").size(24.0).strong());
                ui.add_space(6.0);
                ui.label("Esta versión está disponible mediante invitación.");
                ui.label("Introduce tu código para comenzar.");
                if !matches!(self.access.reason, crate::access::LicErr::Missing) {
                    ui.add_space(8.0);
                    ui.colored_label(Color32::from_rgb(245, 166, 35), self.access.reason.message());
                }
                ui.add_space(14.0);
                let edit = ui.add_enabled(
                    !self.access.busy,
                    egui::TextEdit::singleline(&mut self.access.code).hint_text("MCS-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX").desired_width(380.0).font(egui::TextStyle::Monospace),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(4.0);
                if ui.add_enabled(!self.access.busy, egui::Button::new("Pegar código")).clicked() {
                    match clipboard_text() {
                        Some(t) => {
                            // admite el código con espacios, saltos de línea o texto alrededor
                            let t = t.trim();
                            let t = t.find("MCS").map(|i| &t[i..]).unwrap_or(t);
                            self.access.code = t.split_whitespace().next().unwrap_or("").chars().take(60).collect();
                            self.access.error = None;
                        }
                        None => self.access.error = Some("El portapapeles no tiene texto. Copia el código y vuelve a intentarlo.".into()),
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let w = if expired.is_some() { 300.0 } else { 160.0 };
                    ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                    let can = !self.access.busy && self.access.code.trim().len() >= 10;
                    let b = egui::Button::new(egui::RichText::new("Activar beta").strong().color(Color32::WHITE)).fill(ACCENT).min_size(Vec2::new(150.0, 32.0));
                    if ui.add_enabled(can, b).clicked() || (enter && can) {
                        go = Some(None);
                    }
                    if let Some(act) = &expired
                        && ui.add_enabled(!self.access.busy, egui::Button::new("Renovar").min_size(Vec2::new(120.0, 32.0))).clicked()
                    {
                        go = Some(Some(act.clone()));
                    }
                });
                ui.add_space(8.0);
                if self.access.busy {
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 160.0).max(0.0) / 2.0);
                        ui.spinner();
                        ui.label("Comprobando el código…");
                    });
                } else if let Some(e) = &self.access.error {
                    ui.colored_label(LIVE, e);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 260.0).max(0.0) / 2.0);
                    let (dot, txt) = match online {
                        None => (MUTED, "Comprobando la conexión…"),
                        Some(true) => (OK, "Servicio de activación disponible"),
                        Some(false) => (LIVE, "Sin conexión con el servicio"),
                    };
                    ui.label(egui::RichText::new("●").color(dot));
                    ui.label(egui::RichText::new(txt).size(12.0).color(MUTED));
                    if online == Some(false) && ui.small_button("Reintentar").clicked() {
                        retry = true;
                    }
                });
                ui.add_space(16.0);
                let info = &crate::access::config().request_info;
                if !info.is_empty() {
                    ui.label(egui::RichText::new(info).size(12.0).color(MUTED));
                }
                ui.label(egui::RichText::new("Tras activar, MultiCast funciona sin conexión. Tus escenas y ajustes no se modifican.").size(11.0).color(MUTED));
                ui.add_space(18.0);
                ui.label(egui::RichText::new(format!("Versión {}", crate::update::CURRENT)).size(11.0).color(MUTED));
                // las actualizaciones (incluidas las de seguridad) no dependen de la activación
                match &upd {
                    UpdState::Available(m) => {
                        if ui.button(format!("Descargar la actualización {} (verificada)", m.version)).clicked() {
                            upd_action = 1;
                        }
                    }
                    UpdState::Downloading(m, d) => {
                        let p = d.load(std::sync::atomic::Ordering::Relaxed) as f32 / m.size.max(1) as f32;
                        ui.add(egui::ProgressBar::new(p).desired_width(240.0).show_percentage());
                    }
                    UpdState::Ready(m, _) => {
                        if self.install_on_exit.is_some() {
                            ui.label(format!("La actualización {} se instalará al cerrar.", m.version));
                        } else if ui.button(format!("Instalar {} al cerrar", m.version)).clicked() {
                            upd_action = 2;
                        }
                    }
                    _ => {}
                }
            });
        });
        if let Some(r) = go {
            self.access.start(r);
        }
        if retry {
            self.access.ping();
        }
        match (upd_action, upd) {
            (1, UpdState::Available(m)) => self.download_update(m),
            (2, UpdState::Ready(m, p)) => self.install_on_exit = Some((m, p)),
            _ => {}
        }
    }

    fn open_about(&mut self) {
        if self.sysinfo.lock().is_none() {
            let (slot, gpu) = (self.sysinfo.clone(), self.gpu_name.clone());
            std::thread::spawn(move || {
                let s = format!(
                    "MultiCast Studio {} (beta)\nSistema: {}\nCPU: {}\nMemoria: {:.1} GB\nGPU: {gpu}\nFFmpeg: {}\nWebView2: {}",
                    crate::update::CURRENT,
                    crate::report::windows_version(),
                    crate::report::cpu_name(),
                    crate::report::ram_gb(),
                    crate::report::ffmpeg_version(),
                    crate::report::webview2_version().unwrap_or_else(|| "NO INSTALADO".into())
                );
                *slot.lock() = Some(s);
            });
        }
        self.dialog = Some(Dialog::About { desc: String::new(), result: None });
    }

    /// Resumen de la configuración para el diagnóstico: solo números y tipos, nada privado.
    fn config_summary(&self) -> String {
        let c = self.shared.lock().cfg.clone();
        let s = &c.settings;
        let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();
        for it in c.scenes.iter().flat_map(|s| s.items.iter()) {
            let k = format!("{:?}", it.kind);
            *kinds.entry(k.split([' ', '{', '(']).next().unwrap_or("?").to_string()).or_default() += 1;
        }
        let mut plats: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        for d in &c.destinations {
            let e = plats.entry(d.platform.name().to_string()).or_default();
            e.0 += 1;
            e.1 += d.enabled as usize;
        }
        format!(
            "\n== Ajustes ==\nLienzo {}x{} a {} FPS · codificador {:?} · vídeo {} kb/s · audio {} kb/s · fotograma clave {} s · grabación {} · vista previa {} FPS · transición {:?}\n\n== Escenas ==\n{} escenas · fuentes por tipo: {:?}\n\n== Destinos ==\n{:?} (plataforma: (total, activos))\n\n== Salidas ahora ==\nemitiendo: {} · grabando: {}\n",
            s.width,
            s.height,
            s.fps,
            s.encoder,
            s.video_bitrate,
            s.audio_bitrate,
            s.keyframe_sec,
            if s.record_mkv { "MKV" } else { "MP4" },
            s.preview_fps,
            s.transition,
            c.scenes.len(),
            kinds,
            plats,
            self.outputs.is_active(Kind::Stream),
            self.outputs.is_active(Kind::Record),
        )
    }

    // ------------------------------------------------------------ atajos de teclado
    fn run_hotkeys(&mut self) {
        for a in self.hotkeys.poll() {
            match a {
                HotkeyAction::Scene(id) => self.switch_scene(id),
                HotkeyAction::Mute(id) => {
                    self.with_cfg(|c| {
                        if id == MASTER_ID {
                            c.audio.master.muted = !c.audio.master.muted;
                        } else if let Some(x) = c.audio.sources.iter_mut().find(|x| x.id == id) {
                            x.fader.muted = !x.fader.muted;
                        }
                    });
                    self.sync_audio();
                }
                HotkeyAction::Stream => {
                    if self.outputs.is_active(Kind::Stream) {
                        self.outputs.stop(Kind::Stream);
                    } else {
                        self.start_output(Kind::Stream);
                    }
                }
                HotkeyAction::Record => {
                    if self.outputs.is_active(Kind::Record) {
                        self.outputs.stop(Kind::Record);
                    } else {
                        self.start_output(Kind::Record);
                    }
                }
            }
        }
    }

    fn hotkeys_window(&mut self, ctx: &egui::Context) {
        if !self.hk_open {
            return;
        }
        // tecla pulsada mientras se asigna (leída de Windows: distingue el teclado numérico)
        if let Some(action) = self.hk_capture {
            ctx.request_repaint_after(Duration::from_millis(16));
            if let Some((vk, ctrl, alt, shift)) = self.hk_probe.poll() {
                match vk {
                    0x1B => self.hk_capture = None, // Esc
                    0x08 => {
                        // Retroceso
                        self.with_cfg(|c| c.hotkeys.retain(|h| h.action != action));
                        self.hk_capture = None;
                    }
                    _ => {
                        let hk = Hotkey { action, ctrl, alt, shift, key: vk };
                        self.with_cfg(|c| {
                            // una combinación solo puede hacer una cosa
                            c.hotkeys.retain(|h| h.action != action && (h.ctrl, h.alt, h.shift, h.key) != (hk.ctrl, hk.alt, hk.shift, hk.key));
                            c.hotkeys.push(hk);
                        });
                        self.hk_capture = None;
                    }
                }
                if self.hk_capture.is_none() {
                    let keys = self.shared.lock().cfg.hotkeys.clone();
                    self.hotkeys.set(&keys);
                }
            }
        }
        let (rows, keys) = {
            let s = self.shared.lock();
            let mut rows: Vec<(String, HotkeyAction)> = vec![
                ("Iniciar / detener emisión".into(), HotkeyAction::Stream),
                ("Iniciar / detener grabación".into(), HotkeyAction::Record),
            ];
            rows.extend(s.cfg.scenes.iter().map(|sc| (format!("Escena: {}", sc.name), HotkeyAction::Scene(sc.id))));
            rows.extend(s.cfg.audio.sources.iter().map(|a| (format!("Silenciar: {}", a.name), HotkeyAction::Mute(a.id))));
            rows.push(("Silenciar: Master".into(), HotkeyAction::Mute(MASTER_ID)));
            (rows, s.cfg.hotkeys.clone())
        };
        let failed = self.hotkeys.failed.lock().clone();
        let mut open = true;
        let mut clear = None;
        dialog_window(ctx, "Atajos de teclado", 460.0, 500.0).open(&mut open).show(ctx, |ui| {
            ui.label(egui::RichText::new("Funcionan en todo Windows, también jugando. Pulsa un botón y luego la combinación (Esc cancela, Retroceso borra).").color(MUTED));
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                egui::Grid::new("atajos").num_columns(3).striped(true).spacing([12.0, 6.0]).show(ui, |ui| {
                    for (name, action) in &rows {
                        ui.label(name);
                        let idx = keys.iter().position(|h| h.action == *action);
                        let text = if self.hk_capture == Some(*action) {
                            "Pulsa una tecla…".to_string()
                        } else {
                            idx.map(|i| crate::hotkeys::label(&keys[i])).unwrap_or_else(|| "Ninguno".into())
                        };
                        let busy = idx.is_some_and(|i| failed.contains(&i));
                        let b = ui.add_sized([170.0, 20.0], egui::Button::new(if busy { format!("{text}") } else { text }));
                        let b = if busy { b.on_hover_text("Otro programa ya usa esta combinación: elige otra") } else { b };
                        if b.clicked() {
                            self.hk_capture = Some(*action);
                            self.hk_probe.reset();
                        }
                        if idx.is_some() && ui.small_button("✕").on_hover_text("Quitar").clicked() {
                            clear = Some(*action);
                        }
                        ui.end_row();
                    }
                });
            });
        });
        if let Some(a) = clear {
            self.with_cfg(|c| c.hotkeys.retain(|h| h.action != a));
            let keys = self.shared.lock().cfg.hotkeys.clone();
            self.hotkeys.set(&keys);
        }
        if !open {
            self.hk_open = false;
            self.hk_capture = None;
        }
    }

    // ------------------------------------------------------------ utilidades
    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast { text: text.into(), error, until: Instant::now() + Duration::from_secs(if error { 8 } else { 4 }) });
    }

    pub fn mark_dirty(&mut self) {
        self.save_due = Some(Instant::now() + Duration::from_millis(500));
    }

    pub fn sync_sources(&mut self) {
        let (items, fps) = {
            let s = self.shared.lock();
            let items: Vec<(u64, SourceKind)> =
                s.cfg.scenes.iter().flat_map(|sc| sc.items.iter().map(|i| (i.id, i.kind.clone()))).collect();
            (items, s.cfg.settings.fps)
        };
        let mut src = self.sources.lock();
        src.fps = fps;
        src.sync(&items);
    }

    pub fn sync_audio(&self) {
        let a = self.shared.lock().cfg.audio.clone();
        self.mixer.sync(&a);
    }

    fn with_cfg<R>(&mut self, f: impl FnOnce(&mut Config) -> R) -> R {
        let r = f(&mut self.shared.lock().cfg);
        self.mark_dirty();
        r
    }

    pub fn add_item(&mut self, name: String, kind: SourceKind) -> u64 {
        let id = new_id();
        let (w, h) = {
            let s = self.shared.lock();
            (s.cfg.settings.width as f32, s.cfg.settings.height as f32)
        };
        let full = matches!(kind, SourceKind::Color { .. });
        let is_media = matches!(kind, SourceKind::Media { .. });
        let known = match &kind {
            SourceKind::Browser { width, height, .. } => Some((*width as f32, *height as f32)),
            _ => None,
        };
        let item = Item {
            id,
            name,
            kind,
            visible: true,
            locked: false,
            x: 0.0,
            y: 0.0,
            w: if full { w } else { known.map(|k| k.0).unwrap_or(0.0) },
            h: if full { h } else { known.map(|k| k.1).unwrap_or(0.0) },
            opacity: 1.0,
            flip_h: false,
        };
        self.with_cfg(|c| {
            if let Some(sc) = c.active_mut() {
                sc.items.push(item);
            }
            if is_media {
                c.audio.media.insert(id, Fader::default());
            }
        });
        self.selected = Some(id);
        self.sync_sources();
        id
    }

    pub fn remove_item(&mut self, id: u64) {
        self.with_cfg(|c| {
            for sc in &mut c.scenes {
                sc.items.retain(|i| i.id != id);
            }
            c.audio.media.remove(&id);
        });
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.sync_sources();
    }

    /// Mantiene un stinger preparado (FFmpeg en espera con el primer frame) si la transición lo usa.
    fn prepare_stinger(&mut self) {
        if self.playing_stinger.as_ref().map(|p| p.finished.load(std::sync::atomic::Ordering::Acquire)).unwrap_or(false) {
            self.playing_stinger = None;
        }
        let spec = {
            let s = self.shared.lock();
            let st = &s.cfg.settings;
            (st.transition == Transition::Stinger && !st.stinger_path.trim().is_empty()).then(|| crate::stinger::StingerSpec {
                path: st.stinger_path.trim().to_string(),
                width: st.width,
                height: st.height,
                fps: st.fps,
            })
        };
        match spec {
            None => self.stinger = None,
            Some(spec) => {
                let stale = self.stinger.as_ref().map(|s| s.spec != spec || s.finished.load(std::sync::atomic::Ordering::Acquire)).unwrap_or(true);
                if stale && self.playing_stinger.is_none() {
                    self.stinger = Some(crate::stinger::Stinger::prepare(spec));
                }
            }
        }
    }

    pub fn switch_scene(&mut self, id: u64) {
        let mut s = self.shared.lock();
        if s.cfg.active_scene == id {
            return;
        }
        let from = s.cfg.active_scene;
        s.cfg.active_scene = id;
        let ms = s.cfg.settings.transition_ms;
        let point = Duration::from_millis(s.cfg.settings.stinger_point_ms as u64);
        s.transition = match s.cfg.settings.transition {
            Transition::Fade if ms > 0 => Some(TransitionState { from, to: id, start: Instant::now(), dur: Duration::from_millis(ms as u64), stinger: None }),
            Transition::Stinger => match self.stinger.take().filter(|st| st.ready()) {
                Some(mut st) => {
                    st.play();
                    let t = TransitionState { from, to: id, start: Instant::now(), dur: Duration::from_secs(15), stinger: Some((st.feed.clone(), st.finished.clone(), point)) };
                    self.playing_stinger = Some(st);
                    Some(t)
                }
                // aún no está listo: fundido corto
                None => Some(TransitionState { from, to: id, start: Instant::now(), dur: Duration::from_millis(300), stinger: None }),
            },
            _ => None,
        };
        drop(s);
        self.selected = None;
        self.mark_dirty();
    }

    pub fn start_output(&mut self, kind: Kind) {
        if !self.access.allowed() {
            self.toast("Activa la beta con tu código de invitación para emitir o grabar.", true);
            return;
        }
        // si el codificador elegido no funciona en este equipo (p. ej. driver NVIDIA antiguo), usar
        // el mejor que sí funcione en vez de fallar
        let fallback = {
            let mut s = self.shared.lock();
            let cur = s.cfg.settings.encoder;
            let ok = &self.encoders.1;
            if self.encoders.0 && !ok.contains(&cur) {
                let best = [Encoder::Nvenc, Encoder::Qsv, Encoder::Amf, Encoder::X264].into_iter().find(|e| ok.contains(e)).unwrap_or(Encoder::X264);
                s.cfg.settings.encoder = best;
                Some((cur, best))
            } else {
                None
            }
        };
        if let Some((from, to)) = fallback {
            let why = if from == Encoder::Nvenc { " (el driver de NVIDIA es antiguo: actualízalo a la versión 610 o superior para usar NVENC)" } else { "" };
            self.toast(format!("{} no funciona en este equipo{why}. Se usa {}.", from.label(), to.label()), true);
            self.mark_dirty();
        }
        let (settings, dests) = {
            let s = self.shared.lock();
            (s.cfg.settings.clone(), s.cfg.destinations.clone())
        };
        let started = self.outputs.start(kind, &settings, &dests);
        if started.is_ok() && kind == Kind::Stream && settings.record_with_stream && !self.outputs.is_active(Kind::Record) {
            self.start_output(Kind::Record);
            self.auto_rec = self.outputs.is_active(Kind::Record);
        }
        match started {
            Ok(()) => self.toast(
                match kind {
                    Kind::Stream => "● ¡En directo! Enviando a todos los destinos activos.",
                    Kind::Record => "● Grabando…",
                },
                false,
            ),
            Err(e) => {
                let msg = e.to_string();
                self.toast(msg.clone(), true);
                if msg.contains("destino") || msg.contains("clave") {
                    self.dialog = Some(Dialog::Destinations(dests));
                }
            }
        }
    }

    /// Ajusta el tamaño de las fuentes nuevas al recibir su primer frame.
    fn auto_size(&mut self) {
        let src = self.sources.lock();
        let mut s = self.shared.lock();
        let (cw, ch) = (s.cfg.settings.width as f32, s.cfg.settings.height as f32);
        let mut changed = false;
        for sc in &mut s.cfg.scenes {
            for it in &mut sc.items {
                if let Some((k, old)) = self.rescale.get(&it.id).copied()
                    && let Some(feed) = src.feed(it.id)
                {
                    let size = feed.size();
                    if size.0 > 0 && size != old {
                        it.w = (size.0 as f32 * k).round();
                        it.h = (size.1 as f32 * k).round();
                        self.rescale.remove(&it.id);
                        self.undo.absorb(it);
                        changed = true;
                    }
                }
                if it.w > 0.0 && it.h > 0.0 {
                    continue;
                }
                let Some(feed) = src.feed(it.id) else { continue };
                let (fw, fh) = feed.size();
                if fw == 0 {
                    continue;
                }
                let k = (cw / fw as f32).min(ch / fh as f32).min(1.0);
                it.w = (fw as f32 * k).round();
                it.h = (fh as f32 * k).round();
                it.x = ((cw - it.w) / 2.0).round();
                it.y = ((ch - it.h) / 2.0).round();
                self.undo.absorb(it);
                changed = true;
            }
        }
        drop(s);
        drop(src);
        if changed {
            self.mark_dirty();
        }
    }

    fn preview_texture(&mut self) -> Option<(egui::TextureId, (u32, u32))> {
        let p = self.preview.lock();
        let view = p.view.as_ref()?;
        match self.preview_tex {
            Some((g, _)) if g == p.generation => {}
            Some((_, id)) => {
                self.renderer.write().update_egui_texture_from_wgpu_texture(&self.device, view, wgpu::FilterMode::Linear, id);
                self.preview_tex = Some((p.generation, id));
            }
            None => {
                let id = self.renderer.write().register_native_texture(&self.device, view, wgpu::FilterMode::Linear);
                self.preview_tex = Some((p.generation, id));
            }
        }
        Some((self.preview_tex.unwrap().1, p.size))
    }

    // ------------------------------------------------------------ paneles
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(egui::RichText::new("● ").color(ACCENT).size(16.0));
            ui.label(egui::RichText::new("MultiCast").size(16.0));
            ui.label(egui::RichText::new("Studio").size(16.0).color(ACCENT).strong());
            ui.add_space(14.0);
            let live = self.outputs.session(Kind::Stream);
            ui.label(egui::RichText::new(format!("BETA {}", crate::update::CURRENT)).size(10.0).color(Color32::from_rgb(245, 166, 35)))
                .on_hover_text("Versión de prueba (beta cerrada). Si algo falla: «Acerca de» → Exportar diagnóstico.");
            ui.add_space(8.0);
            badge(ui, if live.is_some() { "EN DIRECTO" } else { "OFFLINE" }, if live.is_some() { LIVE } else { Color32::from_gray(60) });
            if let Some(r) = self.outputs.session(Kind::Record) {
                badge(ui, &format!("● REC {}", fmt_time(r.started.elapsed())), Color32::from_rgb(120, 30, 40));
            }
            ui.add_space(8.0);
            let dests = self.shared.lock().cfg.destinations.clone();
            let errs = live.map(|s| s.dest_errors.lock().clone()).unwrap_or_default();
            for d in &dests {
                let color = if !d.enabled {
                    Color32::from_gray(70)
                } else if live.is_some() {
                    if errs.contains(&d.id) { LIVE } else { OK }
                } else {
                    MUTED
                };
                let r = ui.label(egui::RichText::new(format!("● {}", d.name)).color(color).size(12.0));
                r.on_hover_text(if !d.enabled {
                    "Desactivado"
                } else if errs.contains(&d.id) {
                    "Error de conexión (ver Registro)"
                } else {
                    "Activo"
                });
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                #[derive(PartialEq)]
                enum Pick {
                    None,
                    Dest,
                    Settings,
                    Hotkeys,
                    Layout,
                    Focus,
                    Import,
                    About,
                }
                let mut pick = Pick::None;
                {
                    use egui::containers::menu::{MenuButton, MenuConfig};
                    MenuButton::new("Ajustes").config(MenuConfig::new()).ui(ui, |ui| {
                        ui.set_min_width(220.0);
                        let mut item = |ui: &mut egui::Ui, label: &str, hint: &str, p: Pick| {
                            if ui.button(label).on_hover_text(hint).clicked() {
                                pick = p;
                                ui.close();
                            }
                        };
                        item(ui, "Plataformas", "Cuentas, dónde emitir y canales del chat: todo en un sitio", Pick::Dest);
                        item(ui, "General", "Vídeo, audio, codificador, grabación y avanzado", Pick::Settings);
                        item(ui, "Atajos", "Atajos de teclado globales: funcionan aunque estés en el juego", Pick::Hotkeys);
                        item(ui, "Distribución", "Activa la edición: arrastra los paneles a donde quieras", Pick::Layout);
                        item(ui, "Solo vista previa   (F11)", "Esconde los paneles para ver la escena en grande", Pick::Focus);
                        item(ui, "Importar de OBS", "Trae tus escenas, fuentes, audio, perfil y docks de OBS Studio", Pick::Import);
                        ui.separator();
                        item(ui, "Acerca de", "Versión, notas, actualizaciones y exportar diagnóstico", Pick::About);
                    });
                }
                if self.focus_mode && ui.button("Mostrar paneles").on_hover_text("F11").clicked() {
                    self.focus_mode = false;
                }
                let upd = self.upd.lock().clone();
                if !self.upd_hidden
                    && let UpdState::Available(m) | UpdState::Ready(m, _) = &upd
                    && ui.button(egui::RichText::new(format!("{}", m.version)).color(OK)).on_hover_text("Hay una versión nueva").clicked()
                {
                    pick = Pick::About;
                }
                match pick {
                    Pick::None => {}
                    Pick::Dest => {
                        let d = self.shared.lock().cfg.destinations.clone();
                        self.dialog = Some(Dialog::Destinations(d));
                    }
                    Pick::Settings => {
                        let s = self.shared.lock().cfg.settings.clone();
                        self.dialog = Some(Dialog::Settings(Box::new(s)));
                    }
                    Pick::Hotkeys => {
                        self.hk_open = !self.hk_open;
                        self.hk_capture = None;
                    }
                    Pick::Layout => self.layout_open = !self.layout_open,
                    Pick::Focus => self.focus_mode = !self.focus_mode,
                    Pick::Import => self.open_import(),
                    Pick::About => self.open_about(),
                }
            });
        });
    }

    fn casterlabs_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let docks = self.shared.lock().cfg.casterlabs.all_docks();
        if self.dock_tab >= docks.len() {
            self.dock_tab = 0;
        }
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Casterlabs").strong().size(15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("...").on_hover_text("Configurar docks").clicked() {
                    let c = self.shared.lock().cfg.casterlabs.clone();
                    self.dialog = Some(Dialog::Casterlabs(c));
                }
                if let Some(d) = docks.get(self.dock_tab) {
                    if ui.small_button("⟳").on_hover_text("Recargar este dock").clicked() {
                        self.docks.reload(&d.url);
                    }
                    if ui.small_button("Abrir").on_hover_text("Abrir en el navegador").clicked() {
                        open_url(&d.url);
                    }
                }
            });
        });
        if docks.is_empty() {
            ui.separator();
            ui.label(egui::RichText::new(
                "Aquí aparecen integrados el chat y la actividad de Casterlabs (o cualquier página web).\n\n\
                 1. Abre Casterlabs Caffeinated en este PC e inicia sesión.\n\
                 2. En Caffeinated → Docks, copia la URL de cada dock.\n\
                 3. Pulsa y pégalas, o usa «Importar de OBS» si ya los tenías en OBS.\n\n\
                 Las alertas y widgets de Caffeinated se añaden a la escena como fuente Navegador.",
            ).color(MUTED));
            ui.add_space(8.0);
            if ui.link("Descargar Casterlabs").clicked() {
                open_url("https://casterlabs.co");
            }
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for (i, d) in docks.iter().enumerate() {
                if ui.selectable_label(self.dock_tab == i, &d.title).clicked() {
                    self.dock_tab = i;
                }
            }
        });
        ui.add_space(2.0);
        let rect = ui.available_rect_before_wrap().shrink2(Vec2::new(0.0, 2.0));
        ui.painter().rect_filled(rect, CornerRadius::same(2), Color32::from_rgb(24, 24, 30));
        if let Some(e) = &self.docks.error {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, e, egui::FontId::proportional(12.0), LIVE);
        }
        let url = docks[self.dock_tab].url.clone();
        if self.layout_open {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "(la web se oculta mientras editas)", egui::FontId::proportional(12.0), MUTED);
        } else {
            self.docks.show(ui, rect, &url);
        }
        ui.allocate_rect(rect, Sense::hover());
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_rect_before_wrap();
        if self.shared.lock().cfg.settings.preview_fps == 0 {
            ui.centered_and_justified(|ui| ui.label(egui::RichText::new("Vista previa desactivada (Distribución)").color(MUTED)));
            return;
        }
        let Some((tex, (w, h))) = self.preview_texture() else {
            ui.centered_and_justified(|ui| ui.label("Iniciando GPU…"));
            return;
        };
        let k = (avail.width() / w as f32).min((avail.height() - 18.0) / h as f32).max(0.01);
        let size = Vec2::new(w as f32 * k, h as f32 * k);
        let rect = Rect::from_center_size(Pos2::new(avail.center().x, avail.top() + size.y / 2.0), size);
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let painter = ui.painter_at(rect.expand(6.0));
        painter.rect_filled(rect, CornerRadius::ZERO, Color32::BLACK);
        painter.image(tex, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        // aviso grande: micrófono silenciado (solo en la app, no sale en la emisión)
        if self.mic_muted_warning() {
            let mtex = self
                .mute_tex
                .get_or_insert_with(|| {
                    let n = 128;
                    ui.ctx().load_texture("mic-silenciado", egui::ColorImage::from_rgba_unmultiplied([n, n], &mic_off_rgba(n)), egui::TextureOptions::LINEAR)
                })
                .id();
            let h = (rect.height() * 0.16).clamp(44.0, 96.0);
            let band = Rect::from_min_size(Pos2::new(rect.min.x, rect.min.y), Vec2::new(rect.width(), h));
            painter.rect_filled(band, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(150, 20, 30, 215));
            let icon = Rect::from_min_size(Pos2::new(band.min.x + h * 0.15, band.min.y + h * 0.1), Vec2::splat(h * 0.8));
            painter.image(mtex, icon, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            painter.text(Pos2::new(icon.max.x + h * 0.2, band.center().y), egui::Align2::LEFT_CENTER, "MICRÓFONO SILENCIADO", egui::FontId::proportional((h * 0.42).max(16.0)), Color32::WHITE);
        }

        let to_canvas = |p: Pos2| Pos2::new((p.x - rect.min.x) / k, (p.y - rect.min.y) / k);
        let to_screen = |x: f32, y: f32| Pos2::new(rect.min.x + x * k, rect.min.y + y * k);
        let items: Vec<Item> = self.shared.lock().cfg.active().map(|s| s.items.clone()).unwrap_or_default();

        let hit = |p: Pos2| -> Option<u64> {
            items.iter().rev().find(|i| i.visible && !i.locked && i.w > 0.0 && p.x >= i.x && p.x <= i.x + i.w && p.y >= i.y && p.y <= i.y + i.h).map(|i| i.id)
        };
        let handle_at = |p: Pos2, it: &Item| -> Option<Handle> {
            if it.locked {
                return None;
            }
            let tol = 9.0 / k;
            let near = |a: f32, b: f32| (a - b).abs() <= tol;
            let (l, t, r, b) = (it.x, it.y, it.x + it.w, it.y + it.h);
            let in_x = p.x >= l - tol && p.x <= r + tol;
            let in_y = p.y >= t - tol && p.y <= b + tol;
            let left = near(p.x, l) && in_y;
            let right = near(p.x, r) && in_y;
            let top = near(p.y, t) && in_x;
            let bottom = near(p.y, b) && in_x;
            let mx = near(p.x, (l + r) / 2.0);
            let my = near(p.y, (t + b) / 2.0);
            let corner = (left || right) && (top || bottom);
            let edge = ((left || right) && my) || ((top || bottom) && mx);
            (corner || edge).then_some(Handle::Resize { left, top, right, bottom })
        };

        let selected_item = self.selected.and_then(|id| items.iter().find(|i| i.id == id)).cloned();
        if let Some(pos) = resp.hover_pos() {
            let p = to_canvas(pos);
            let over_handle = selected_item.as_ref().and_then(|it| handle_at(p, it));
            let cursor = match over_handle {
                Some(Handle::Resize { left, top, right, bottom }) => {
                    if (left && top) || (right && bottom) {
                        egui::CursorIcon::ResizeNwSe
                    } else if (right && top) || (left && bottom) {
                        egui::CursorIcon::ResizeNeSw
                    } else if left || right {
                        egui::CursorIcon::ResizeHorizontal
                    } else {
                        egui::CursorIcon::ResizeVertical
                    }
                }
                _ if hit(p).is_some() => egui::CursorIcon::Move,
                _ => egui::CursorIcon::Default,
            };
            ui.ctx().set_cursor_icon(cursor);
            if let Some(id) = hit(p)
                && Some(id) != self.selected
                && let Some(it) = items.iter().find(|i| i.id == id)
            {
                painter.rect_stroke(
                    Rect::from_min_max(to_screen(it.x, it.y), to_screen(it.x + it.w, it.y + it.h)),
                    CornerRadius::ZERO,
                    Stroke::new(1.0, ACCENT.gamma_multiply(0.7)),
                    StrokeKind::Middle,
                );
            }
        }

        if resp.drag_started_by(egui::PointerButton::Primary)
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let p = to_canvas(pos);
            let handle = selected_item.as_ref().and_then(|it| handle_at(p, it).map(|h| (it.id, h)));
            let target = handle.or_else(|| hit(p).map(|id| (id, Handle::Move)));
            if let Some((id, h)) = target
                && let Some(it) = items.iter().find(|i| i.id == id)
            {
                self.selected = Some(id);
                self.drag = Some(Drag { id, handle: h, start: p, orig: (it.x, it.y, it.w, it.h) });
            } else {
                self.selected = None;
            }
        } else if resp.clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            self.selected = hit(to_canvas(pos));
        }
        if resp.double_clicked()
            && let Some(id) = self.selected
        {
            self.open_properties(id);
        }

        if resp.secondary_clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            // también las bloqueadas: es la forma de desbloquearlas desde aquí
            let p = to_canvas(pos);
            self.selected = hit(p).or_else(|| items.iter().rev().find(|i| i.visible && p.x >= i.x && p.x <= i.x + i.w && p.y >= i.y && p.y <= i.y + i.h).map(|i| i.id));
        }
        let mut act = None;
        let menu_item = self.selected.and_then(|id| items.iter().find(|i| i.id == id));
        resp.context_menu(|ui| match menu_item {
            Some(it) => act = Self::item_menu(ui, it, &self.other_scenes(), false).map(|a| (it.id, a)),
            None => {
                if ui.button("Añadir fuente").clicked() {
                    self.dialog = Some(Dialog::AddSource { step: AddStep::Pick });
                    ui.close();
                }
            }
        });
        if let Some((id, a)) = act {
            self.item_act(id, a);
            return;
        }

        if let Some(d) = &self.drag {
            if resp.dragged()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let p = to_canvas(pos);
                let (dx, dy) = (p.x - d.start.x, p.y - d.start.y);
                let (ox, oy, ow, oh) = d.orig;
                let (free, no_snap) = ui.input(|i| (i.modifiers.shift, i.modifiers.ctrl));
                let snap = if no_snap { 0.0 } else { 12.0 / k };
                let (cw, chh) = (w as f32, h as f32);
                let id = d.id;
                let handle = d.handle;
                let mut s = self.shared.lock();
                if let Some(it) = s.cfg.active_mut().and_then(|sc| sc.items.iter_mut().find(|i| i.id == id)) {
                    match handle {
                        Handle::Move => {
                            let mut nx = ox + dx;
                            let mut ny = oy + dy;
                            for t in [0.0, cw - ow, (cw - ow) / 2.0] {
                                if (nx - t).abs() < snap {
                                    nx = t;
                                    break;
                                }
                            }
                            for t in [0.0, chh - oh, (chh - oh) / 2.0] {
                                if (ny - t).abs() < snap {
                                    ny = t;
                                    break;
                                }
                            }
                            it.x = nx.round();
                            it.y = ny.round();
                        }
                        Handle::Resize { left, top, right, bottom } => {
                            let (mut x, mut y, mut nw, mut nh) = (ox, oy, ow, oh);
                            if right {
                                nw = ow + dx;
                            }
                            if bottom {
                                nh = oh + dy;
                            }
                            if left {
                                nw = ow - dx;
                                x = ox + dx;
                            }
                            if top {
                                nh = oh - dy;
                                y = oy + dy;
                            }
                            let corner = (left || right) && (top || bottom);
                            if corner && !free && oh > 0.0 {
                                let ratio = ow / oh;
                                if (nw / ow).abs() > (nh / oh).abs() {
                                    nh = nw / ratio;
                                } else {
                                    nw = nh * ratio;
                                }
                                if left {
                                    x = ox + ow - nw;
                                }
                                if top {
                                    y = oy + oh - nh;
                                }
                            }
                            it.x = x.round();
                            it.y = y.round();
                            it.w = nw.max(8.0).round();
                            it.h = nh.max(8.0).round();
                        }
                    }
                }
            }
            if resp.drag_stopped() {
                self.drag = None;
                self.mark_dirty();
            }
        }

        // contorno de selección (solo en la vista previa, no sale en la emisión)
        if let Some(id) = self.selected
            && let Some(it) = self.shared.lock().cfg.active().and_then(|s| s.items.iter().find(|i| i.id == id)).cloned()
            && it.w > 0.0
        {
            let r = Rect::from_min_max(to_screen(it.x, it.y), to_screen(it.x + it.w, it.y + it.h));
            painter.rect_stroke(r, CornerRadius::ZERO, Stroke::new(2.0, LIVE), StrokeKind::Middle);
            if !it.locked {
                for p in [r.left_top(), r.center_top(), r.right_top(), r.right_center(), r.right_bottom(), r.center_bottom(), r.left_bottom(), r.left_center()] {
                    painter.rect_filled(Rect::from_center_size(p, Vec2::splat(8.0)), CornerRadius::ZERO, LIVE);
                }
            }
        }

        // teclado: deshacer, rehacer y duplicar (si no se está escribiendo en un campo)
        if self.dialog.is_none() && !ui.ctx().egui_wants_keyboard_input() {
            use egui::{Key, Modifiers};
            let (undo, redo, dup) = ui.input_mut(|i| {
                let redo = i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Z) || i.consume_key(Modifiers::CTRL, Key::Y);
                (i.consume_key(Modifiers::CTRL, Key::Z), redo, i.consume_key(Modifiers::CTRL, Key::D))
            });
            if undo || redo {
                self.undo_step(redo);
            } else if dup && let Some(id) = self.selected {
                self.copy_item(id, None);
            }
        }
        // teclado: flechas y Supr
        if self.dialog.is_none()
            && let Some(id) = self.selected
            && !ui.ctx().egui_wants_keyboard_input()
        {
            let (dl, step, del) = ui.input(|i| {
                let step = if i.modifiers.shift { 10.0 } else { 1.0 };
                let mut d = (0.0f32, 0.0f32);
                if i.key_pressed(egui::Key::ArrowLeft) {
                    d.0 -= 1.0;
                }
                if i.key_pressed(egui::Key::ArrowRight) {
                    d.0 += 1.0;
                }
                if i.key_pressed(egui::Key::ArrowUp) {
                    d.1 -= 1.0;
                }
                if i.key_pressed(egui::Key::ArrowDown) {
                    d.1 += 1.0;
                }
                (d, step, i.key_pressed(egui::Key::Delete))
            });
            if dl != (0.0, 0.0) {
                self.with_cfg(|c| {
                    if let Some(it) = c.active_mut().and_then(|s| s.items.iter_mut().find(|i| i.id == id)) {
                        it.x += dl.0 * step;
                        it.y += dl.1 * step;
                    }
                });
            }
            if del {
                self.item_act(id, ItemAct::Delete);
            }
        }

        let hint = "Arrastrar: mover · bordes: escalar (Shift = libre, Ctrl = sin imán) · clic derecho: opciones · Ctrl+Z: deshacer · F11: solo vista previa";
        // la ayuda más larga que quepa (cortada por los lados no se entendía)
        for t in [hint, "Clic derecho: opciones · Ctrl+Z: deshacer · F11: solo vista previa", "Clic derecho: opciones"] {
            let g = ui.painter().layout_no_wrap(t.to_string(), egui::FontId::proportional(11.0), MUTED);
            if g.size().x <= avail.width() {
                ui.painter().galley(Pos2::new(avail.center().x - g.size().x / 2.0, rect.bottom() + 10.0 - g.size().y / 2.0), g, MUTED);
                break;
            }
        }
    }

    fn scenes_dock(&mut self, ui: &mut egui::Ui) {
        dock_title(ui, "ESCENAS");
        let live = self.outputs.is_active(Kind::Stream);
        let (scenes, active): (Vec<(u64, String)>, u64) = {
            let s = self.shared.lock();
            (s.cfg.scenes.iter().map(|s| (s.id, s.name.clone())).collect(), s.cfg.active_scene)
        };
        let mut act = None;
        egui::ScrollArea::vertical().id_salt("scenes").max_height(ui.available_height() - 34.0).show(ui, |ui| {
            for (i, (id, name)) in scenes.iter().enumerate() {
                let mark = if *id == active && live { "• EN VIVO" } else { "" };
                let r = ui.add_sized([ui.available_width(), 24.0], egui::Button::selectable(*id == active, name).wrap_mode(egui::TextWrapMode::Truncate).right_text(egui::RichText::new(mark).size(11.0).color(LIVE)));
                if r.clicked() {
                    self.switch_scene(*id);
                }
                if r.double_clicked() {
                    self.dialog = Some(Dialog::RenameScene { id: *id, name: name.clone(), is_new: false });
                }
                let r = if i < 9 { r.on_hover_text(format!("Atajo: Ctrl+{} · clic derecho: opciones", i + 1)) } else { r };
                r.context_menu(|ui| {
                    ui.set_min_width(150.0);
                    for (t, a) in [("Renombrar", SceneAct::Rename), ("Duplicar", SceneAct::Duplicate), ("Subir", SceneAct::Up), ("Bajar", SceneAct::Down), ("Eliminar", SceneAct::Delete)] {
                        if ui.button(t).clicked() {
                            act = Some((*id, a));
                            ui.close();
                        }
                    }
                });
            }
        });
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.horizontal(|ui| {
                if ui.button("+").on_hover_text("Añadir escena").clicked() {
                    let n = self.shared.lock().cfg.scenes.len() + 1;
                    self.dialog = Some(Dialog::RenameScene { id: 0, name: format!("Escena {n}"), is_new: true });
                }
                if ui.button("−").on_hover_text("Eliminar escena").clicked() {
                    act = Some((active, SceneAct::Delete));
                }
                if ui.available_width() > 170.0 && ui.button("Renombrar").on_hover_text("También con doble clic").clicked() {
                    act = Some((active, SceneAct::Rename));
                }
                if ui.button("⧉").on_hover_text("Duplicar").clicked() {
                    act = Some((active, SceneAct::Duplicate));
                }
                if ui.button("▲").on_hover_text("Subir").clicked() {
                    act = Some((active, SceneAct::Up));
                }
                if ui.button("▼").on_hover_text("Bajar").clicked() {
                    act = Some((active, SceneAct::Down));
                }
            });
        });
        if let Some((id, a)) = act {
            self.scene_act(id, a);
        }
    }

    /// (emitiendo, grabando), para las pruebas.
    pub fn active_outputs(&self) -> (bool, bool) {
        (self.outputs.is_active(Kind::Stream), self.outputs.is_active(Kind::Record))
    }

    pub fn stop_stream(&mut self) {
        self.outputs.stop(Kind::Stream);
    }

    /// Solo para las capturas de prueba (`MCS_SHOT_ABRIR`): deja abierta una parte de la interfaz.
    pub fn open_for_shot(&mut self, what: &str) {
        self.dialog = None;
        self.layout_open = what == "distribucion";
        self.focus_mode = what == "enfoque";
        if what == "ajustes" {
            let s = self.shared.lock().cfg.settings.clone();
            self.dialog = Some(Dialog::Settings(Box::new(s)));
        }
    }

    fn scene_act(&mut self, id: u64, act: SceneAct) {
        match act {
            SceneAct::Rename => {
                let name = self.shared.lock().cfg.scenes.iter().find(|s| s.id == id).map(|s| s.name.clone());
                if let Some(name) = name {
                    self.dialog = Some(Dialog::RenameScene { id, name, is_new: false });
                }
            }
            SceneAct::Duplicate => {
                self.with_cfg(|c| {
                    let Some(idx) = c.scenes.iter().position(|s| s.id == id) else { return };
                    let mut copy = c.scenes[idx].clone();
                    copy.id = new_id();
                    copy.name = format!("{} (copia)", copy.name);
                    for it in &mut copy.items {
                        let old = std::mem::replace(&mut it.id, new_id());
                        if let Some(f) = c.audio.media.get(&old).copied() {
                            c.audio.media.insert(it.id, f);
                        }
                    }
                    c.scenes.insert(idx + 1, copy);
                });
                self.sync_sources();
            }
            SceneAct::Up => self.with_cfg(|c| move_scene(c, id, -1)),
            SceneAct::Down => self.with_cfg(|c| move_scene(c, id, 1)),
            SceneAct::Delete => {
                let ok = self.with_cfg(|c| {
                    let Some(idx) = c.scenes.iter().position(|s| s.id == id) else { return true };
                    if c.scenes.len() <= 1 {
                        return false;
                    }
                    c.scenes.remove(idx);
                    if c.active_scene == id {
                        c.active_scene = c.scenes[idx.saturating_sub(1).min(c.scenes.len() - 1)].id;
                    }
                    true
                });
                if ok {
                    self.shared.lock().transition = None;
                    self.sync_sources();
                    self.toast("Escena eliminada (Ctrl+Z para recuperarla).", false);
                } else {
                    self.toast("Debe quedar al menos una escena.", true);
                }
            }
        }
    }

    /// Escenas que no son la activa (para copiar fuentes a ellas).
    fn other_scenes(&self) -> Vec<(u64, String)> {
        let s = self.shared.lock();
        s.cfg.scenes.iter().filter(|x| x.id != s.cfg.active_scene).map(|x| (x.id, x.name.clone())).collect()
    }

    fn sources_dock(&mut self, ui: &mut egui::Ui) {
        dock_title(ui, "FUENTES");
        let items: Vec<Item> = self.shared.lock().cfg.active().map(|s| s.items.clone()).unwrap_or_default();
        let errors: Vec<(u64, Option<String>, bool)> = {
            let src = self.sources.lock();
            items
                .iter()
                .map(|i| match src.feed(i.id) {
                    Some(f) => (i.id, f.error.lock().clone(), f.size().0 > 0),
                    None => (i.id, None, true),
                })
                .collect()
        };
        let mut toggle_vis = None;
        let mut toggle_lock = None;
        let mut act = None;
        let others = self.other_scenes();
        egui::ScrollArea::vertical().id_salt("sources").max_height(ui.available_height() - 34.0).show(ui, |ui| {
            if items.is_empty() {
                ui.label(egui::RichText::new("Sin fuentes. Pulsa + para añadir.").color(MUTED));
            }
            for it in items.iter().rev() {
                let (_, err, ready) = errors.iter().find(|e| e.0 == it.id).cloned().unwrap_or((it.id, None, true));
                ui.horizontal(|ui| {
                    let mut text = format!("{} {}", it.kind.icon(), it.name);
                    if err.is_some() {
                        text.push_str("  (!)");
                    } else if !ready {
                        text.push_str("  …");
                    }
                    let mut rt = egui::RichText::new(text);
                    if !it.visible {
                        rt = rt.color(MUTED).strikethrough();
                    }
                    // nombre a la izquierda; los dos iconos con ancho fijo a la derecha
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let w = ui.available_width() - 2.0 * 24.0 - 2.0 * ui.spacing().item_spacing.x;
                    let r = ui.add_sized([w.max(40.0), 22.0], egui::Button::selectable(self.selected == Some(it.id), rt).wrap_mode(egui::TextWrapMode::Truncate).right_text(""));
                    if r.clicked() {
                        self.selected = Some(it.id);
                    }
                    if r.double_clicked() {
                        self.open_properties(it.id);
                    }
                    let r = match &err {
                        Some(e) => r.on_hover_text(format!("{e}\n(clic derecho → reintentar)")),
                        None => r,
                    };
                    if r.secondary_clicked() {
                        self.selected = Some(it.id);
                    }
                    r.context_menu(|ui| {
                        if let Some(a) = Self::item_menu(ui, it, &others, err.is_some()) {
                            act = Some((it.id, a));
                        }
                    });
                    if icon_button(ui, Icon::Eye, it.visible, if it.visible { "Visible: clic para ocultar" } else { "Oculta: clic para mostrar" }) {
                        toggle_vis = Some(it.id);
                    }
                    if icon_button(ui, Icon::Lock, it.locked, if it.locked { "Bloqueada: clic para poder moverla" } else { "Libre: clic para que no se mueva sin querer" }) {
                        toggle_lock = Some(it.id);
                    }
                });
            }
        });
        if let Some(id) = toggle_vis {
            self.with_cfg(|c| item_mut(c, id, |i| i.visible = !i.visible));
        }
        if let Some(id) = toggle_lock {
            self.with_cfg(|c| item_mut(c, id, |i| i.locked = !i.locked));
        }
        if let Some((id, a)) = act {
            self.item_act(id, a);
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.horizontal(|ui| {
                if ui.button("+").on_hover_text("Añadir fuente").clicked() {
                    self.dialog = Some(Dialog::AddSource { step: AddStep::Pick });
                }
                let sel = self.selected;
                if ui.add_enabled(sel.is_some(), egui::Button::new("−")).on_hover_text("Eliminar fuente").clicked()
                    && let Some(id) = sel
                {
                    self.item_act(id, ItemAct::Delete);
                }
                if ui.available_width() > 190.0
                    && ui.add_enabled(sel.is_some(), egui::Button::new("Propiedades")).on_hover_text("También con doble clic").clicked()
                    && let Some(id) = sel
                {
                    self.open_properties(id);
                }
                if ui.add_enabled(sel.is_some(), egui::Button::new("▲")).on_hover_text("Traer adelante").clicked() {
                    self.move_selected(1);
                }
                if ui.add_enabled(sel.is_some(), egui::Button::new("▼")).on_hover_text("Enviar atrás").clicked() {
                    self.move_selected(-1);
                }
                if ui.add_enabled(sel.is_some(), egui::Button::new("⤢")).on_hover_text("Ajustar a pantalla (Shift: estirar)").clicked() {
                    let stretch = ui.input(|i| i.modifiers.shift);
                    self.fit_selected(stretch);
                }
            });
        });
    }

    pub fn undo_step(&mut self, redo: bool) {
        let ok = self.undo.step(&mut self.shared.lock().cfg, redo);
        if !ok {
            self.toast(if redo { "Nada que rehacer." } else { "Nada que deshacer." }, false);
            return;
        }
        {
            let mut s = self.shared.lock();
            s.transition = None;
            if let Some(id) = self.selected
                && !s.cfg.active().is_some_and(|sc| sc.items.iter().any(|i| i.id == id))
            {
                self.selected = None;
            }
        }
        self.drag = None;
        self.mark_dirty();
        self.sync_sources();
        self.sync_audio();
        self.toast(if redo { "Rehecho." } else { "Deshecho (Ctrl+Y para rehacer)." }, false);
    }

    /// Menú de una fuente (clic derecho en la lista o en la vista previa).
    fn item_menu(ui: &mut egui::Ui, it: &Item, scenes: &[(u64, String)], failed: bool) -> Option<ItemAct> {
        let mut act = None;
        let mut b = |ui: &mut egui::Ui, t: &str, a: ItemAct| {
            if ui.button(t).clicked() {
                act = Some(a);
                ui.close();
            }
        };
        ui.set_min_width(190.0);
        ui.label(egui::RichText::new(&it.name).size(11.0).color(MUTED));
        b(ui, "Propiedades", ItemAct::Props);
        if failed {
            b(ui, "Reintentar captura", ItemAct::Restart);
        }
        ui.separator();
        b(ui, "Duplicar   (Ctrl+D)", ItemAct::Duplicate);
        if !scenes.is_empty() {
            ui.menu_button("Copiar a otra escena", |ui| {
                for (id, name) in scenes {
                    b(ui, name, ItemAct::CopyTo(*id));
                }
            });
        }
        ui.separator();
        b(ui, "Ajustar a la pantalla", ItemAct::Fit(false));
        b(ui, "Estirar a la pantalla", ItemAct::Fit(true));
        b(ui, "Centrar", ItemAct::Center);
        b(ui, "Voltear", ItemAct::Flip);
        ui.separator();
        b(ui, "Traer adelante", ItemAct::Move(1));
        b(ui, "Enviar atrás", ItemAct::Move(-1));
        b(ui, if it.visible { "Ocultar" } else { "Mostrar" }, ItemAct::Vis);
        b(ui, if it.locked { "Desbloquear" } else { "Bloquear" }, ItemAct::Lock);
        ui.separator();
        b(ui, "Eliminar   (Supr)", ItemAct::Delete);
        act
    }

    fn item_act(&mut self, id: u64, act: ItemAct) {
        self.selected = Some(id);
        match act {
            ItemAct::Props => self.open_properties(id),
            ItemAct::Duplicate => self.copy_item(id, None),
            ItemAct::CopyTo(scene) => self.copy_item(id, Some(scene)),
            ItemAct::Fit(stretch) => self.fit_selected(stretch),
            ItemAct::Center => self.with_cfg(|c| {
                let (cw, ch) = (c.settings.width as f32, c.settings.height as f32);
                item_mut(c, id, |i| (i.x, i.y) = (((cw - i.w) / 2.0).round(), ((ch - i.h) / 2.0).round()));
            }),
            ItemAct::Flip => self.with_cfg(|c| {
                item_mut(c, id, |i| i.flip_h = !i.flip_h);
            }),
            ItemAct::Vis => self.with_cfg(|c| {
                item_mut(c, id, |i| i.visible = !i.visible);
            }),
            ItemAct::Lock => self.with_cfg(|c| {
                item_mut(c, id, |i| i.locked = !i.locked);
            }),
            ItemAct::Move(d) => self.move_selected(d),
            ItemAct::Restart => self.sources.lock().restart(id),
            ItemAct::Delete => {
                self.remove_item(id);
                self.toast("Fuente eliminada (Ctrl+Z para recuperarla).", false);
            }
        }
    }

    /// Copia una fuente a su lado (`scene` = None) o a otra escena, con su volumen.
    fn copy_item(&mut self, id: u64, scene: Option<u64>) {
        let new = self.with_cfg(|c| {
            let mut it = c.active()?.items.iter().find(|i| i.id == id)?.clone();
            it.id = new_id();
            let new = it.id;
            let to = match scene {
                Some(s) => c.scenes.iter_mut().find(|x| x.id == s)?,
                None => {
                    it.name = format!("{} (copia)", it.name);
                    if it.w > 0.0 {
                        (it.x, it.y) = (it.x + 30.0, it.y + 30.0);
                    }
                    c.active_mut()?
                }
            };
            to.items.push(it);
            if let Some(f) = c.audio.media.get(&id).copied() {
                c.audio.media.insert(new, f);
            }
            Some(new)
        });
        if let Some(n) = new {
            self.sync_sources();
            self.sync_audio();
            match scene {
                None => self.selected = Some(n),
                Some(_) => self.toast("Copiada a la otra escena.", false),
            }
        }
    }

    fn move_selected(&mut self, dir: i32) {
        let Some(id) = self.selected else { return };
        self.with_cfg(|c| {
            if let Some(sc) = c.active_mut()
                && let Some(i) = sc.items.iter().position(|x| x.id == id)
            {
                let j = i as i32 + dir;
                if j >= 0 && (j as usize) < sc.items.len() {
                    sc.items.swap(i, j as usize);
                }
            }
        });
    }

    fn fit_selected(&mut self, stretch: bool) {
        let Some(id) = self.selected else { return };
        let size = self.sources.lock().feed(id).map(|f| f.size());
        self.with_cfg(|c| {
            let (cw, ch) = (c.settings.width as f32, c.settings.height as f32);
            item_mut(c, id, |it| {
                let (nw, nh) = match size {
                    Some((w, h)) if w > 0 && !stretch => (w as f32, h as f32),
                    _ => (cw, ch),
                };
                let k = (cw / nw).min(ch / nh);
                it.w = (nw * k).round();
                it.h = (nh * k).round();
                it.x = ((cw - it.w) / 2.0).round();
                it.y = ((ch - it.h) / 2.0).round();
            })
        });
    }

    pub fn open_import(&mut self) {
        let inst = crate::obsimport::detect().unwrap_or_default();
        let (coll, prof) = (inst.current_collection, inst.current_profile);
        self.dialog = Some(Dialog::ImportObs(Box::new(ImportState {
            inst,
            coll,
            prof,
            analyzed: None,
            result: None,
            replace: true,
            audio: true,
            video: true,
            stream: true,
            docks: true,
        })));
    }

    /// Aplica una importación de OBS. Devuelve el mensaje para el usuario.
    pub fn apply_import(&mut self, r: crate::obsimport::Imported, st: &ImportState) -> String {
        let mut notes: Vec<String> = Vec::new();
        let avail = self.encoders.1.clone();
        let n_scenes = r.scenes.len();
        let fps_before = self.shared.lock().cfg.settings.fps;
        for (id, k) in &r.rescale {
            self.rescale.insert(*id, (*k, (0, 0)));
        }
        self.with_cfg(|c| {
            if st.replace {
                c.scenes = r.scenes.clone();
                c.audio.media.retain(|id, _| *id == BROWSER_AUDIO_ID);
            } else {
                c.scenes.extend(r.scenes.iter().cloned());
            }
            if let Some(name) = &r.active_scene
                && let Some(sc) = c.scenes.iter().find(|s| &s.name == name)
            {
                c.active_scene = sc.id;
            }
            if c.scene(c.active_scene).is_none()
                && let Some(sc) = c.scenes.first()
            {
                c.active_scene = sc.id;
            }
            for it in c.scenes.iter().flat_map(|s| s.items.iter()) {
                if matches!(it.kind, SourceKind::Media { .. }) {
                    c.audio.media.entry(it.id).or_default();
                }
            }
            if st.audio && !r.audio.is_empty() {
                c.audio.sources = r.audio.clone();
            }
            if let Some((t, ms)) = r.transition {
                c.settings.transition = t;
                c.settings.transition_ms = ms;
            }
            if let Some((path, point)) = &r.stinger {
                c.settings.stinger_path = path.clone();
                c.settings.stinger_point_ms = *point;
            }
            if st.video
                && let Some(v) = &r.video
            {
                c.settings.width = v.width.clamp(320, 3840) & !1;
                c.settings.height = v.height.clamp(240, 2160) & !1;
                c.settings.fps = v.fps;
                if let Some(b) = v.video_bitrate {
                    c.settings.video_bitrate = b.clamp(500, 50000);
                }
                if let Some(b) = v.audio_bitrate {
                    c.settings.audio_bitrate = b.clamp(64, 320);
                }
                if let Some(k) = v.keyframe_sec {
                    c.settings.keyframe_sec = k.clamp(1, 10);
                }
                if let Some(e) = v.encoder {
                    if avail.contains(&e) {
                        c.settings.encoder = e;
                    } else {
                        notes.push(format!("el codificador {e:?} de OBS no está disponible en FFmpeg; se mantiene {:?}", c.settings.encoder));
                    }
                }
                if let Some(p) = &v.record_path
                    && p.is_dir()
                {
                    c.settings.record_path = p.clone();
                }
                if let Some(m) = v.record_mkv {
                    c.settings.record_mkv = m;
                }
            }
            if st.stream
                && let Some(d) = &r.destination
            {
                // sustituir un destino vacío de la misma plataforma o uno idéntico
                if let Some(slot) = c.destinations.iter_mut().find(|x| x.platform == d.platform && (x.key.is_empty() || x.server == d.server)) {
                    let id = slot.id;
                    *slot = d.clone();
                    slot.id = id;
                } else {
                    c.destinations.push(d.clone());
                }
            }
            if st.docks {
                for d in &r.docks {
                    if !c.casterlabs.docks.iter().any(|x| x.url == d.url) && c.casterlabs.chat_url != d.url && c.casterlabs.activity_url != d.url {
                        c.casterlabs.docks.push(d.clone());
                    }
                }
            }
        });
        self.selected = None;
        self.sync_sources();
        if self.shared.lock().cfg.settings.fps != fps_before {
            self.sources.lock().restart_all();
        }
        self.sync_audio();
        let _ = self.shared.lock().cfg.save();
        let mut msg = format!("Importadas {n_scenes} escenas de OBS.");
        if !notes.is_empty() {
            msg.push_str(&format!(" Nota: {}.", notes.join("; ")));
        }
        msg
    }

    fn open_properties(&mut self, id: u64) {
        let s = self.shared.lock();
        if let Some(it) = s.cfg.scenes.iter().flat_map(|sc| sc.items.iter()).find(|i| i.id == id) {
            let kind = it.kind.clone();
            let d0 = (it.name.clone(), it.opacity, it.flip_h);
            drop(s);
            let cams = if matches!(kind, SourceKind::Camera { .. }) { sources::list_cameras() } else { Vec::new() };
            let targets = if matches!(kind, SourceKind::Monitor { .. } | SourceKind::Window { .. }) { sources::list_targets() } else { Vec::new() };
            self.dialog = Some(Dialog::Properties { id, name: d0.0, opacity: d0.1, flip: d0.2, kind, cams, targets });
        }
    }

    /// Cambia el contenido de una fuente (reinicia su captura/render).
    fn apply_kind(&mut self, id: u64, kind: SourceKind) {
        let size = self.sources.lock().feed(id).map(|f| f.size()).unwrap_or((0, 0));
        let mut rescale = None;
        let mut changed = false;
        self.with_cfg(|c| {
            item_mut(c, id, |it| {
                if it.kind == kind {
                    return;
                }
                changed = true;
                match &kind {
                    // el texto mantiene la escala actual al cambiar de tamaño
                    SourceKind::Text(_) if size.0 > 0 && it.w > 0.0 => rescale = Some((it.w / size.0 as f32, size)),
                    SourceKind::Browser { width, height, .. } => {
                        let k = if size.0 > 0 && it.w > 0.0 { it.w / size.0 as f32 } else { 1.0 };
                        it.w = (*width as f32 * k).round();
                        it.h = (*height as f32 * k).round();
                    }
                    SourceKind::Color { .. } => {}
                    // otro contenido: tamaño automático al llegar su primer frame
                    _ => {
                        it.w = 0.0;
                        it.h = 0.0;
                    }
                }
                it.kind = kind;
            })
        });
        if let Some(r) = rescale {
            self.rescale.insert(id, r);
        }
        if changed {
            self.sync_sources();
        }
    }

    fn audio_dock(&mut self, ui: &mut egui::Ui) {
        dock_title(ui, "MEZCLADOR DE AUDIO");
        let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.2);
        let decay = 0.5f32.powf(dt / 0.12);
        struct Row {
            target: Option<(u64, bool)>, // (id, es_multimedia); None = master
            name: String,
            fader: Fader,
            error: Option<String>,
            level: [f32; 2],
        }
        let mut rows: Vec<Row> = Vec::new();
        {
            let s = self.shared.lock();
            for src in &s.cfg.audio.sources {
                rows.push(Row { target: Some((src.id, false)), name: src.name.clone(), fader: src.fader, error: None, level: [0.0; 2] });
            }
            for it in s.cfg.scenes.iter().flat_map(|sc| sc.items.iter()) {
                if matches!(it.kind, SourceKind::Media { .. }) && self.mixer.input(it.id).is_some() {
                    rows.push(Row {
                        target: Some((it.id, true)),
                        name: format!("{}", it.name),
                        fader: s.cfg.audio.media.get(&it.id).copied().unwrap_or_default(),
                        error: None,
                        level: [0.0; 2],
                    });
                }
            }
            if self.mixer.input(BROWSER_AUDIO_ID).is_some() {
                rows.push(Row {
                    target: Some((BROWSER_AUDIO_ID, true)),
                    name: "Widgets".into(),
                    fader: s.cfg.audio.media.get(&BROWSER_AUDIO_ID).copied().unwrap_or_default(),
                    error: None,
                    level: [0.0; 2],
                });
            }
            rows.push(Row { target: None, name: "Master".into(), fader: s.cfg.audio.master, error: None, level: [0.0; 2] });
        }
        for r in &mut rows {
            let peak = match r.target {
                Some((id, _)) => match self.mixer.input(id) {
                    Some(inp) => {
                        r.error = inp.error.lock().clone();
                        inp.take_peak()
                    }
                    None => [0.0; 2],
                },
                None => self.mixer.take_master_peak(),
            };
            let slot = match r.target {
                Some((id, _)) => self.meters.entry(id).or_insert([0.0; 2]),
                None => &mut self.master_meter,
            };
            for c in 0..2 {
                slot[c] = peak[c].max(slot[c] * decay);
            }
            r.level = *slot;
        }
        let mut changes: Vec<(Option<(u64, bool)>, Fader)> = Vec::new();
        let mut edit = None;
        egui::ScrollArea::vertical().id_salt("mixer").max_height(ui.available_height() - 30.0).show(ui, |ui| {
            for r in &rows {
                let master = r.target.is_none();
                if master {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    let mut name = egui::RichText::new(&r.name).size(12.0);
                    if master {
                        name = name.strong();
                    }
                    if r.error.is_some() {
                        name = name.color(LIVE);
                    }
                    ui.spacing_mut().slider_width = 90.0;
                    let nr = ui
                        .allocate_ui_with_layout(Vec2::new(118.0, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_min_width(118.0);
                            ui.add(egui::Label::new(name).truncate())
                        })
                        .inner;
                    if let Some(e) = &r.error {
                        nr.on_hover_text(format!("{e}\n(→ Guardar para reintentar)"));
                    }
                    // medidor | dB | fader | mute | ⚙  (5 huecos entre widgets)
                    let rest = 50.0 + 96.0 + 26.0 + 26.0 + 5.0 * ui.spacing().item_spacing.x + 6.0;
                    let mw = (ui.available_width() - rest).max(40.0);
                    meter(ui, r.level, mw);
                    let mut db = if r.fader.volume <= 0.001 { -60.0 } else { audio::to_db(r.fader.volume).clamp(-60.0, 6.0) };
                    let label = if db <= -59.9 { "−∞".to_string() } else { format!("{db:+.1} dB") };
                    ui.add_sized([50.0, 18.0], egui::Label::new(egui::RichText::new(label).size(11.0).monospace().color(MUTED)));
                    let resp = ui.add_sized([96.0, 18.0], egui::Slider::new(&mut db, -60.0..=6.0).show_value(false));
                    let mut f = r.fader;
                    if resp.changed() {
                        f.volume = if db <= -59.9 { 0.0 } else { 10f32.powf(db / 20.0) };
                    }
                    if resp.double_clicked() {
                        f.volume = 1.0;
                    }
                    resp.on_hover_text("Doble clic: 0 dB");
                    let mute = ui.add_sized(
                        [26.0, 18.0],
                        egui::Button::new(if f.muted { "OFF" } else { "ON" }).fill(if f.muted { Color32::from_rgb(120, 30, 40) } else { Color32::from_gray(40) }),
                    );
                    if mute.on_hover_text("Silenciar").clicked() {
                        f.muted = !f.muted;
                    }
                    if f != r.fader {
                        changes.push((r.target, f));
                    }
                    if let Some((id, false)) = r.target {
                        if ui.add_sized([26.0, 18.0], egui::Button::new("...")).on_hover_text("Dispositivo y puerta de ruido").clicked() {
                            edit = Some(id);
                        }
                    } else {
                        ui.add_space(26.0);
                    }
                });
            }
        });
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if ui.button("+ Añadir audio").on_hover_text("Otro micrófono, entrada de línea o salida (p. ej. Voicemeeter)").clicked() {
                let src = AudioSource { id: new_id(), name: "Micrófono 2".into(), kind: AudioKind::Input { device: None }, fader: Fader::default(), gate_db: None };
                self.dialog = Some(Dialog::Audio { src, is_new: true, devices: audio::list_devices(false) });
            }
        });
        if !changes.is_empty() {
            self.with_cfg(|c| {
                for (t, f) in changes {
                    match t {
                        None => c.audio.master = f,
                        Some((id, true)) => {
                            c.audio.media.insert(id, f);
                        }
                        Some((id, false)) => {
                            if let Some(s) = c.audio.sources.iter_mut().find(|s| s.id == id) {
                                s.fader = f;
                            }
                        }
                    }
                }
            });
            self.sync_audio();
        }
        if let Some(id) = edit {
            let src = self.shared.lock().cfg.audio.sources.iter().find(|s| s.id == id).cloned();
            if let Some(src) = src {
                let devices = audio::list_devices(matches!(src.kind, AudioKind::Output { .. }));
                self.dialog = Some(Dialog::Audio { src, is_new: false, devices });
            }
        }
    }

    fn transition_dock(&mut self, ui: &mut egui::Ui) {
        dock_title(ui, "TRANSICIÓN");
        let mut s = self.shared.lock();
        let set = &mut s.cfg.settings;
        let before = (set.transition, set.transition_ms, set.stinger_path.clone(), set.stinger_point_ms);
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut set.transition, Transition::Fade, "Fundido");
            ui.radio_value(&mut set.transition, Transition::Cut, "Corte");
            ui.radio_value(&mut set.transition, Transition::Stinger, "Stinger");
        });
        ui.add_space(4.0);
        let mut pick = false;
        match set.transition {
            Transition::Fade => {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Duración (ms)").color(MUTED));
                    ui.add(egui::DragValue::new(&mut set.transition_ms).range(0..=5000).speed(10));
                });
            }
            Transition::Stinger => {
                ui.horizontal(|ui| {
                    let name = std::path::Path::new(&set.stinger_path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "(sin vídeo)".into());
                    pick = ui.button("...").on_hover_text("Elegir vídeo").clicked();
                    ui.add(egui::Label::new(egui::RichText::new(name).color(MUTED)).truncate());
                });
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Cambio a los (ms)").color(MUTED));
                    ui.add(egui::DragValue::new(&mut set.stinger_point_ms).range(0..=10000).speed(10));
                });
            }
            Transition::Cut => {}
        }
        let changed = before != (set.transition, set.transition_ms, set.stinger_path.clone(), set.stinger_point_ms);
        drop(s);
        if pick
            && let Some(p) = rfd::FileDialog::new().add_filter("Vídeo", &["webm", "mov", "mp4", "mkv", "avi"]).pick_file()
        {
            self.shared.lock().cfg.settings.stinger_path = p.to_string_lossy().into_owned();
            self.mark_dirty();
        }
        if changed {
            self.mark_dirty();
        }
    }

    fn controls_dock(&mut self, ui: &mut egui::Ui) {
        dock_title(ui, "CONTROLES");
        let live = self.outputs.is_active(Kind::Stream);
        let rec = self.outputs.is_active(Kind::Record);
        let wide = [ui.available_width(), 34.0];
        let b = egui::Button::new(egui::RichText::new(if live { "Detener transmisión" } else { "Iniciar transmisión" }).strong().color(Color32::WHITE))
            .fill(if live { LIVE } else { ACCENT });
        if ui.add_sized(wide, b).clicked() {
            if live {
                self.dialog = Some(Dialog::ConfirmStop);
            } else {
                self.start_output(Kind::Stream);
            }
        }
        ui.add_space(4.0);
        let b = egui::Button::new(if rec { "Detener grabación" } else { "Iniciar grabación" }).fill(if rec { Color32::from_rgb(150, 30, 45) } else { Color32::from_gray(48) });
        if ui.add_sized(wide, b).clicked() {
            if rec {
                self.outputs.stop(Kind::Record);
            } else {
                self.start_output(Kind::Record);
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("Registro").clicked() {
                self.dialog = Some(Dialog::Log);
            }
            if let Some(f) = self.outputs.last_recording.clone()
                && !rec
                && ui.button("Abrir grabación").clicked()
            {
                let _ = std::process::Command::new("explorer").arg("/select,").arg(&f).spawn();
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let small = |t: String, c: Color32| egui::RichText::new(t).size(11.0).color(c);
            match self.outputs.session(Kind::Stream) {
                Some(s) => {
                    ui.label(small(format!("● EN DIRECTO {}", fmt_time(s.started.elapsed())), LIVE));
                }
                None => {
                    ui.label(small("Sin transmitir".into(), MUTED));
                }
            }
            let sess = self.outputs.session(Kind::Stream).or_else(|| self.outputs.session(Kind::Record));
            if let Some(s) = sess {
                let st = s.stats.lock().clone();
                let cfg_br = {
                    let c = self.shared.lock();
                    c.cfg.settings.video_bitrate + c.cfg.settings.audio_bitrate
                };
                let br = st.bitrate.map(|b| format!("{b:.0} kb/s")).unwrap_or_else(|| format!("≈{cfg_br} kb/s (CBR)"));
                ui.label(small(br, MUTED));
                ui.label(small(format!("{:.0} fps", st.fps), MUTED));
                let slow = st.speed.parse::<f32>().map(|v| v < 0.95).unwrap_or(false);
                ui.label(small(format!("velocidad {}x", st.speed), if slow { LIVE } else { MUTED }));
                let dropped = self.outputs.hub.dropped.load(std::sync::atomic::Ordering::Relaxed);
                if dropped > 0 || st.drop > 0 {
                    ui.label(small(format!("perdidos {}", dropped + st.drop), LIVE));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let st = *self.stats.lock();
                let (w, h, fps) = {
                    let c = self.shared.lock();
                    (c.cfg.settings.width, c.cfg.settings.height, c.cfg.settings.fps)
                };
                ui.label(small(format!("GPU {:.1} ms · {:.0}/{} fps · lienzo {w}×{h}", st.render_ms, st.fps, fps), MUTED));
            });
        });
    }

    // ------------------------------------------------------------ diálogos
    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut keep = true;
        let mut open = true;
        match &mut dialog {
            Dialog::AddSource { step } => {
                let mut next: Option<AddStep> = None;
                let mut add: Option<(String, SourceKind)> = None;
                let mut open_props = false;
                dialog_window(ctx, "Añadir fuente", 520.0, 260.0).open(&mut open).show(ctx, |ui| match step {
                    AddStep::Pick => {
                        ui.label("¿Qué quieres añadir a la escena?");
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if big_button(ui, " Pantalla / ventana").clicked() {
                                next = Some(AddStep::Capture { targets: sources::list_targets(), filter: String::new() });
                            }
                            if big_button(ui, " Imagen").clicked()
                                && let Some(p) = rfd::FileDialog::new().add_filter("Imágenes", &["png", "jpg", "jpeg", "gif", "webp", "bmp"]).pick_file()
                            {
                                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("Imagen".into());
                                add = Some((name, SourceKind::Image { path: p }));
                            }
                            if big_button(ui, " Color sólido").clicked() {
                                add = Some(("Color".into(), SourceKind::Color { rgba: [124, 92, 255, 255] }));
                            }
                            if big_button(ui, " Cámara").clicked() {
                                next = Some(AddStep::Camera { cams: sources::list_cameras(), res: CAMERA_RES[0] });
                            }
                            if big_button(ui, " Texto").clicked() {
                                add = Some(("Texto".into(), SourceKind::Text(TextStyle::default())));
                                open_props = true;
                            }
                            if big_button(ui, " Vídeo / multimedia").clicked()
                                && let Some(p) = rfd::FileDialog::new().add_filter("Vídeo y audio", &["mp4", "mkv", "mov", "webm", "avi", "flv", "m4v", "gif", "mp3", "wav"]).pick_file()
                            {
                                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("Vídeo".into());
                                add = Some((name, SourceKind::Media { path: p, looped: true }));
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            if big_button(ui, " Navegador / widget").on_hover_text("Alertas, chat, widgets de Casterlabs u overlays HTML").clicked() {
                                next = Some(AddStep::Browser { url: String::new(), size: BROWSER_SIZES[0].1 });
                            }
                        });
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new("Las alertas y widgets de Casterlabs: Caffeinated → Widgets → copia la URL y añádela como Navegador.").color(MUTED).size(11.0));
                    }
                    AddStep::Browser { url, size } => {
                        ui.label("URL de la página o archivo HTML local:");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(url).desired_width(360.0).hint_text("https://… o C:\\overlay.html"));
                            if ui.button("Archivo local…").clicked()
                                && let Some(p) = rfd::FileDialog::new().add_filter("Página web", &["html", "htm"]).pick_file()
                            {
                                *url = p.to_string_lossy().into_owned();
                            }
                        });
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Tamaño:");
                            for (label, sz) in BROWSER_SIZES {
                                ui.selectable_value(size, sz, format!("{label} ({}×{})", sz.0, sz.1));
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Ancho");
                            ui.add(egui::DragValue::new(&mut size.0).range(16..=3840));
                            ui.label("Alto");
                            ui.add(egui::DragValue::new(&mut size.1).range(16..=2160));
                        });
                        ui.add_space(8.0);
                        let ok = !url.trim().is_empty();
                        if ui.add_enabled(ok, egui::Button::new(egui::RichText::new("Añadir").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                            let u = url.trim().to_string();
                            let name = if u.contains("casterlabs") {
                                "Widget de Casterlabs".to_string()
                            } else {
                                std::path::Path::new(&u).file_stem().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty() && !u.contains("://")).unwrap_or_else(|| "Navegador".into())
                            };
                            add = Some((name, SourceKind::Browser { url: u, width: size.0, height: size.1, css: crate::browser::DEFAULT_CSS.into(), fps: 30, muted: false }));
                        }
                    }
                    AddStep::Camera { cams, res } => {
                        if cams.is_empty() {
                            ui.label("No se encontró ninguna cámara (DirectShow). Conecta una o abre la app de tu cámara virtual.");
                        }
                        ui.horizontal(|ui| {
                            ui.label("Resolución:");
                            egui::ComboBox::from_id_salt("camres").selected_text(format!("{}×{}", res.0, res.1)).show_ui(ui, |ui| {
                                for r in CAMERA_RES {
                                    ui.selectable_value(res, r, format!("{}×{}", r.0, r.1));
                                }
                            });
                            if ui.button("⟳").on_hover_text("Buscar cámaras").clicked() {
                                *cams = sources::list_cameras();
                            }
                        });
                        ui.separator();
                        for c in cams.iter() {
                            if ui.add_sized([ui.available_width(), 26.0], egui::Button::new(format!("{c}"))).clicked() {
                                add = Some((c.clone(), SourceKind::Camera { device: c.clone(), width: res.0, height: res.1 }));
                            }
                        }
                    }
                    AddStep::Capture { targets, filter } => {
                        ui.horizontal(|ui| {
                            ui.label("Buscar:");
                            ui.text_edit_singleline(filter);
                            if ui.button("⟳").on_hover_text("Actualizar lista").clicked() {
                                *targets = sources::list_targets();
                            }
                        });
                        ui.separator();
                        egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                            let f = filter.to_lowercase();
                            for t in targets.iter().filter(|t| f.is_empty() || t.label.to_lowercase().contains(&f)) {
                                if ui.add_sized([ui.available_width(), 26.0], egui::Button::new(&t.label).wrap_mode(egui::TextWrapMode::Truncate)).clicked() {
                                    let name = match &t.kind {
                                        SourceKind::Monitor { index, .. } => format!("Pantalla {index}"),
                                        SourceKind::Window { title, .. } => title.chars().take(40).collect(),
                                        _ => "Captura".into(),
                                    };
                                    add = Some((name, t.kind.clone()));
                                }
                            }
                        });
                    }
                });
                if let Some(n) = next {
                    *step = n;
                }
                if let Some((name, kind)) = add {
                    let id = self.add_item(name, kind);
                    keep = false;
                    if open_props {
                        self.open_properties(id);
                        return;
                    }
                }
            }
            Dialog::Properties { id, name, opacity, flip, kind, cams, targets } => {
                let id = *id;
                let before = kind.clone();
                let mut apply = false;
                dialog_window(ctx, "Propiedades", 460.0, 330.0).open(&mut open).show(ctx, |ui| {
                    egui::Grid::new("props").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        ui.label("Nombre");
                        ui.text_edit_singleline(name);
                        ui.end_row();
                        ui.label("Opacidad");
                        ui.add(egui::Slider::new(opacity, 0.0..=1.0));
                        ui.end_row();
                        ui.label("Voltear horizontal");
                        ui.checkbox(flip, "");
                        ui.end_row();
                        match kind {
                            SourceKind::Color { rgba } => {
                                ui.label("Color");
                                ui.color_edit_button_srgba_unmultiplied(rgba);
                                ui.end_row();
                            }
                            SourceKind::Text(st) => text_editor(ui, st),
                            SourceKind::Monitor { .. } | SourceKind::Window { .. } => {
                                ui.label("Capturar");
                                ui.horizontal(|ui| {
                                    let current = match &*kind {
                                        SourceKind::Window { title, process } => format!("{title}  [{process}]"),
                                        SourceKind::Monitor { index, name } => format!("Pantalla {index} — {name}"),
                                        _ => String::new(),
                                    };
                                    egui::ComboBox::from_id_salt("captarget").selected_text(current).width(330.0).height(360.0).show_ui(ui, |ui| {
                                        for t in targets.iter() {
                                            if ui.selectable_label(t.kind == *kind, &t.label).clicked() {
                                                *kind = t.kind.clone();
                                            }
                                        }
                                    });
                                    if ui.button("Actualizar").on_hover_text("Actualizar la lista (abre el juego primero)").clicked() {
                                        *targets = sources::list_targets();
                                    }
                                });
                                ui.end_row();
                            }
                            SourceKind::Camera { device, width, height } => {
                                ui.label("Cámara");
                                egui::ComboBox::from_id_salt("cam").selected_text(device.as_str()).width(260.0).show_ui(ui, |ui| {
                                    for c in cams.iter() {
                                        ui.selectable_value(device, c.clone(), c);
                                    }
                                });
                                ui.end_row();
                                ui.label("Resolución");
                                let mut r = (*width, *height);
                                egui::ComboBox::from_id_salt("camres2").selected_text(format!("{}×{}", r.0, r.1)).show_ui(ui, |ui| {
                                    for x in CAMERA_RES {
                                        ui.selectable_value(&mut r, x, format!("{}×{}", x.0, x.1));
                                    }
                                });
                                (*width, *height) = r;
                                ui.end_row();
                            }
                            SourceKind::Media { path, looped } => {
                                ui.label("Archivo");
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).size(11.0));
                                    if ui.button("Cambiar…").clicked()
                                        && let Some(p) = rfd::FileDialog::new().pick_file()
                                    {
                                        *path = p;
                                    }
                                });
                                ui.end_row();
                                ui.label("Repetir en bucle");
                                ui.checkbox(looped, "");
                                ui.end_row();
                                ui.label("");
                                ui.label(egui::RichText::new("El volumen del vídeo se ajusta en el mezclador de audio.").size(11.0).color(MUTED));
                                ui.end_row();
                            }
                            SourceKind::Browser { url, width, height, css, fps, muted } => {
                                ui.label("URL / archivo");
                                ui.horizontal(|ui| {
                                    ui.add(egui::TextEdit::singleline(url).desired_width(250.0));
                                    if ui.button("…").on_hover_text("Archivo HTML local").clicked()
                                        && let Some(p) = rfd::FileDialog::new().add_filter("Página web", &["html", "htm"]).pick_file()
                                    {
                                        *url = p.to_string_lossy().into_owned();
                                    }
                                });
                                ui.end_row();
                                ui.label("Tamaño");
                                ui.horizontal(|ui| {
                                    ui.add(egui::DragValue::new(width).range(16..=3840));
                                    ui.label("×");
                                    ui.add(egui::DragValue::new(height).range(16..=2160));
                                });
                                ui.end_row();
                                ui.label("FPS");
                                ui.add(egui::Slider::new(fps, 1..=60));
                                ui.end_row();
                                ui.label("Silenciar su audio");
                                ui.checkbox(muted, "");
                                ui.end_row();
                                ui.label("CSS personalizado");
                                ui.add(egui::TextEdit::multiline(css).desired_rows(3).desired_width(280.0).font(egui::TextStyle::Monospace));
                                ui.end_row();
                                ui.label("");
                                ui.horizontal(|ui| {
                                    if ui.button("Recargar página").clicked() {
                                        self.sources.lock().reload_browser(id);
                                    }
                                    ui.label(egui::RichText::new("Su audio va al canal «Widgets» del mezclador.").size(11.0).color(MUTED));
                                });
                                ui.end_row();
                            }
                            SourceKind::Image { path } => {
                                ui.label("Imagen");
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).size(11.0));
                                    if ui.button("Cambiar…").clicked()
                                        && let Some(p) = rfd::FileDialog::new().add_filter("Imágenes", &["png", "jpg", "jpeg", "gif", "webp", "bmp"]).pick_file()
                                    {
                                        *path = p;
                                    }
                                });
                                ui.end_row();
                            }
                        }
                    });
                    ui.add_space(8.0);
                    if ui.add(egui::Button::new(egui::RichText::new("Guardar").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                        apply = true;
                    }
                });
                // el texto se aplica en vivo para ver el resultado mientras se escribe
                let live = matches!(kind, SourceKind::Text(_)) && *kind != before;
                if live || apply {
                    let k = kind.clone();
                    self.apply_kind(id, k);
                }
                if apply {
                    let (n, o, f) = (name.clone(), *opacity, *flip);
                    self.with_cfg(|cfg| {
                        item_mut(cfg, id, |it| {
                            it.name = n;
                            it.opacity = o;
                            it.flip_h = f;
                        })
                    });
                    keep = false;
                }
            }
            Dialog::Audio { src, is_new, devices } => {
                let mut save = false;
                let mut delete = false;
                let output = matches!(src.kind, AudioKind::Output { .. });
                dialog_window(ctx, if *is_new { "Añadir audio" } else { "Fuente de audio" }, 440.0, 250.0).open(&mut open).show(ctx, |ui| {
                    egui::Grid::new("aud").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        ui.label("Nombre");
                        ui.text_edit_singleline(&mut src.name);
                        ui.end_row();
                        ui.label("Tipo");
                        ui.horizontal(|ui| {
                            let mut out = output;
                            ui.radio_value(&mut out, true, "Lo que suena (salida)");
                            ui.radio_value(&mut out, false, "Micrófono / entrada");
                            if out != output {
                                src.kind = if out { AudioKind::Output { device: None } } else { AudioKind::Input { device: None } };
                                *devices = audio::list_devices(out);
                            }
                        });
                        ui.end_row();
                        ui.label("Dispositivo");
                        let dev = match &mut src.kind {
                            AudioKind::Output { device } | AudioKind::Input { device } => device,
                        };
                        let cur = dev
                            .as_ref()
                            .and_then(|id| devices.iter().find(|d| &d.id == id))
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| if dev.is_some() { "(desconectado)".into() } else { "Predeterminado de Windows".into() });
                        egui::ComboBox::from_id_salt("dev").selected_text(cur).width(280.0).show_ui(ui, |ui| {
                            ui.selectable_value(dev, None, "Predeterminado de Windows");
                            for d in devices.iter() {
                                ui.selectable_value(dev, Some(d.id.clone()), &d.name);
                            }
                        });
                        ui.end_row();
                        ui.label("Puerta de ruido");
                        ui.horizontal(|ui| {
                            let mut on = src.gate_db.is_some();
                            ui.checkbox(&mut on, "");
                            if on != src.gate_db.is_some() {
                                src.gate_db = on.then_some(-45.0);
                            }
                            if let Some(th) = &mut src.gate_db {
                                ui.add(egui::Slider::new(th, -80.0..=-10.0).suffix(" dB"));
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.label(egui::RichText::new("La puerta silencia el micro cuando no hablas (ruido de fondo, teclado).").size(11.0).color(MUTED));
                        ui.end_row();
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(egui::RichText::new("Guardar").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                            save = true;
                        }
                        if !*is_new && ui.button("Eliminar").clicked() {
                            delete = true;
                        }
                    });
                });
                if save || delete {
                    let (w, new) = (src.clone(), *is_new);
                    self.with_cfg(|c| {
                        if delete {
                            c.audio.sources.retain(|s| s.id != w.id);
                        } else if new {
                            c.audio.sources.push(w);
                        } else if let Some(s) = c.audio.sources.iter_mut().find(|s| s.id == w.id) {
                            *s = w;
                        }
                    });
                    let cfg = self.shared.lock().cfg.audio.clone();
                    // reabrir el dispositivo (por si cambió o estaba desconectado)
                    self.mixer.restart(src.id, &cfg);
                    keep = false;
                }
            }
            Dialog::Destinations(work) => {
                let mut save = false;
                let live = self.outputs.is_active(Kind::Stream);
                let shared = self.shared.clone();
                let auth = self.chat_auth.clone();
                let notify: crate::chat::Notify = {
                    let c = ctx.clone();
                    Arc::new(move || c.request_repaint())
                };
                let mut chat_changed = false;
                dialog_window(ctx, "Plataformas", 640.0, 560.0).open(&mut open).show(ctx, |ui| {
                    ui.label(egui::RichText::new("Todo en un sitio: marca dónde emitir y pon tu canal para el chat. En Twitch y Kick basta con conectar la cuenta: la clave se pone sola.").color(MUTED).size(11.5));
                    if live {
                        ui.colored_label(Color32::from_rgb(245, 166, 35), "Estás en directo: los cambios de emisión se aplican la próxima vez que inicies.");
                    }
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 220.0).max(200.0)).show(ui, |ui| {
                        use crate::chat::Platform as CP;
                        for (plat, cp) in [(Platform::Twitch, CP::Twitch), (Platform::Kick, CP::Kick), (Platform::YouTube, CP::YouTube), (Platform::TikTok, CP::TikTok)] {
                            egui::Frame::NONE.fill(Color32::from_gray(30)).stroke(egui::Stroke::new(1.0, Color32::from_gray(48))).corner_radius(CornerRadius::same(2)).inner_margin(8).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let idx = work.iter().position(|d| d.platform == plat);
                                ui.horizontal(|ui| {
                                    platform_badge(ui, cp, true);
                                    ui.label(egui::RichText::new(plat.name()).strong().size(14.0));
                                    // cuenta (solo Twitch y Kick)
                                    if matches!(cp, CP::Twitch | CP::Kick) {
                                        account_row(ui, cp, &auth, &shared, &notify);
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        let mut on = idx.map(|i| work[i].enabled).unwrap_or(false);
                                        if ui.checkbox(&mut on, "Emitir aquí").changed() {
                                            match idx {
                                                Some(i) => work[i].enabled = on,
                                                None => {
                                                    let mut d = Destination::new(plat);
                                                    d.enabled = on;
                                                    work.push(d);
                                                }
                                            }
                                        }
                                    });
                                });
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("Chat").color(MUTED));
                                    let mut s = shared.lock();
                                    let field = match cp {
                                        CP::Twitch => &mut s.cfg.chat.twitch,
                                        CP::Kick => &mut s.cfg.chat.kick,
                                        CP::YouTube => &mut s.cfg.chat.youtube,
                                        CP::TikTok => &mut s.cfg.chat.tiktok,
                                    };
                                    let hint = match cp {
                                        CP::YouTube => "@canal o enlace del directo",
                                        CP::TikTok => "@usuario",
                                        _ => "canal (se pone solo al conectar la cuenta)",
                                    };
                                    chat_changed |= ui.add(egui::TextEdit::singleline(field).hint_text(hint).desired_width(260.0)).changed();
                                });
                                let idx = work.iter().position(|d| d.platform == plat);
                                let has_key = idx.is_some_and(|i| !work[i].key.is_empty());
                                let auto = matches!(cp, CP::Twitch | CP::Kick) && auth.logged(cp).is_some();
                                egui::CollapsingHeader::new(egui::RichText::new(if auto && has_key { "Clave de emisión (puesta desde tu cuenta)" } else if has_key { "Clave de emisión (puesta)" } else { "Clave de emisión" }).size(11.5).color(MUTED))
                                    .id_salt(("key", plat.name()))
                                    .show(ui, |ui| {
                                        let i = match idx {
                                            Some(i) => i,
                                            None => {
                                                work.push(Destination::new(plat));
                                                work.len() - 1
                                            }
                                        };
                                        let d = &mut work[i];
                                        egui::Grid::new(("kg", plat.name())).num_columns(2).show(ui, |ui| {
                                            ui.label("Servidor");
                                            ui.add(egui::TextEdit::singleline(&mut d.server).hint_text("rtmp(s)://…").desired_width(320.0));
                                            ui.end_row();
                                            ui.label("Clave");
                                            ui.add(egui::TextEdit::singleline(&mut d.key).password(true).hint_text("clave secreta").desired_width(320.0));
                                            ui.end_row();
                                        });
                                        ui.label(egui::RichText::new(plat.help()).size(10.5).color(MUTED));
                                    });
                            });
                            ui.add_space(4.0);
                        }
                        // otros destinos (Facebook, Trovo, RTMP personalizado, o un segundo destino de la misma plataforma)
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new("OTROS DESTINOS").size(11.0).color(MUTED));
                        let fixed = [Platform::Twitch, Platform::Kick, Platform::YouTube, Platform::TikTok];
                        let mut seen: Vec<Platform> = Vec::new();
                        let mut remove = None;
                        for (i, d) in work.iter_mut().enumerate() {
                            // el primero de cada plataforma fija ya tiene su tarjeta
                            if fixed.contains(&d.platform) && !seen.contains(&d.platform) {
                                seen.push(d.platform);
                                continue;
                            }
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut d.enabled, "");
                                let before = d.platform;
                                egui::ComboBox::from_id_salt(("plat", d.id)).selected_text(d.platform.name()).width(120.0).show_ui(ui, |ui| {
                                    for p in Platform::ALL {
                                        ui.selectable_value(&mut d.platform, p, p.name());
                                    }
                                });
                                if before != d.platform {
                                    if d.server.is_empty() || d.server == before.default_server() {
                                        d.server = d.platform.default_server().into();
                                    }
                                    if d.name.is_empty() || d.name == before.name() {
                                        d.name = d.platform.name().into();
                                    }
                                }
                                ui.add(egui::TextEdit::singleline(&mut d.server).hint_text("rtmp(s)://…").desired_width(190.0));
                                ui.add(egui::TextEdit::singleline(&mut d.key).password(true).hint_text("clave").desired_width(140.0));
                                ui.label("?").on_hover_text(d.platform.help());
                                if ui.small_button("Quitar").clicked() {
                                    remove = Some(i);
                                }
                            });
                        }
                        if let Some(i) = remove {
                            work.remove(i);
                        }
                        if ui.button("+ Añadir otro destino").clicked() {
                            let mut d = Destination::new(Platform::Custom);
                            d.enabled = true;
                            work.push(d);
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Las claves se guardan cifradas (DPAPI de Windows).").size(10.5).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(egui::Button::new(egui::RichText::new("Guardar").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                                save = true;
                            }
                        });
                    });
                });
                if chat_changed {
                    self.mark_dirty();
                }
                if save {
                    // las tarjetas crean destinos vacíos al abrir la clave: no guardar los que no sirven
                    let w: Vec<Destination> = work.iter().filter(|d| d.enabled || !d.key.is_empty() || d.key_unreadable).cloned().collect();
                    self.with_cfg(|c| c.destinations = w);
                    keep = false;
                }
            }
            Dialog::Settings(s) => {
                let mut save = false;
                let busy = !self.outputs.sessions.is_empty();
                let encoders = self.encoders.clone();
                dialog_window(ctx, "Ajustes", 520.0, 640.0).open(&mut open).show(ctx, |ui| {
                    if busy {
                        ui.colored_label(Color32::from_rgb(245, 166, 35), "Hay una salida activa: detenla para cambiar resolución o FPS.");
                    }
                    egui::Grid::new("settings").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        section(ui, "Vídeo");
                        ui.label("Resolución");
                        ui.add_enabled_ui(!busy, |ui| {
                            let cur = format!("{}x{}", s.width, s.height);
                            egui::ComboBox::from_id_salt("res").selected_text(&cur).show_ui(ui, |ui| {
                                for (w, h, l) in [(1920, 1080, "1920×1080"), (2560, 1440, "2560×1440"), (1600, 900, "1600×900"), (1280, 720, "1280×720"), (1080, 1920, "1080×1920 (vertical)"), (720, 1280, "720×1280 (vertical)")] {
                                    if ui.selectable_label(s.width == w && s.height == h, l).clicked() {
                                        s.width = w;
                                        s.height = h;
                                    }
                                }
                            });
                        });
                        ui.end_row();
                        ui.label("FPS");
                        ui.add_enabled_ui(!busy, |ui| {
                            egui::ComboBox::from_id_salt("fps").selected_text(s.fps.to_string()).show_ui(ui, |ui| {
                                for f in [24, 30, 48, 60] {
                                    ui.selectable_value(&mut s.fps, f, f.to_string());
                                }
                            });
                        });
                        ui.end_row();
                        section(ui, "Emisión");
                        ui.label("Bitrate de vídeo (kb/s)");
                        ui.add(egui::DragValue::new(&mut s.video_bitrate).range(500..=50000).speed(50));
                        ui.end_row();
                        ui.label("");
                        ui.label(egui::RichText::new("Tu subida debe aguantar bitrate × nº de destinos.").size(11.0).color(MUTED));
                        ui.end_row();
                        ui.label("Bitrate de audio");
                        egui::ComboBox::from_id_salt("abr").selected_text(format!("{} kb/s", s.audio_bitrate)).show_ui(ui, |ui| {
                            for b in [96, 128, 160, 192, 256, 320] {
                                ui.selectable_value(&mut s.audio_bitrate, b, format!("{b} kb/s"));
                            }
                        });
                        ui.end_row();
                        ui.label("Codificador");
                        egui::ComboBox::from_id_salt("enc").selected_text(s.encoder.label()).show_ui(ui, |ui| {
                            for e in &encoders.1 {
                                ui.selectable_value(&mut s.encoder, *e, e.label());
                            }
                        });
                        ui.end_row();
                        ui.label("Preset x264");
                        egui::ComboBox::from_id_salt("preset").selected_text(&s.x264_preset).show_ui(ui, |ui| {
                            for p in ["ultrafast", "superfast", "veryfast", "faster", "fast", "medium"] {
                                ui.selectable_value(&mut s.x264_preset, p.to_string(), p);
                            }
                        });
                        ui.end_row();
                        ui.label("Keyframe cada (s)");
                        ui.add(egui::DragValue::new(&mut s.keyframe_sec).range(1..=10));
                        ui.end_row();
                        section(ui, "Grabación");
                        ui.label("Carpeta");
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(s.record_path.to_string_lossy()).size(11.0));
                            if ui.button("Examinar…").clicked()
                                && let Some(p) = rfd::FileDialog::new().pick_folder()
                            {
                                s.record_path = p;
                            }
                        });
                        ui.end_row();
                        ui.label("Formato");
                        ui.horizontal(|ui| {
                            ui.radio_value(&mut s.record_mkv, true, "MKV (recomendado)");
                            ui.radio_value(&mut s.record_mkv, false, "MP4");
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(&mut s.record_with_stream, "Grabar siempre que emita").on_hover_text("La grabación empieza y termina con el directo.");
                        ui.end_row();
                        section(ui, "Avanzado");
                        ui.label("Micrófono silenciado");
                        ui.checkbox(&mut s.mute_warning, "Avisar en grande y en la barra de tareas").on_hover_text("Muestra un aviso sobre la vista previa y un icono en la barra de tareas mientras un micrófono esté silenciado. No sale en la emisión.");
                        ui.end_row();
                        ui.label("Actualizaciones");
                        ui.checkbox(&mut s.update_check, "Buscar al iniciar").on_hover_text("Solo consulta si hay una versión nueva; no envía datos tuyos");
                        ui.end_row();
                        ui.label("Motor gráfico");
                        ui.horizontal(|ui| {
                            let cur = crate::gpu::cached_choice();
                            let txt = |b: Option<eframe::wgpu::Backend>| b.map(crate::gpu::label).unwrap_or("Automático (recomendado)");
                            let mut sel = cur;
                            egui::ComboBox::from_id_salt("gpu").selected_text(txt(cur)).show_ui(ui, |ui| {
                                ui.selectable_value(&mut sel, None, txt(None));
                                for b in crate::gpu::ORDER {
                                    ui.selectable_value(&mut sel, Some(b), crate::gpu::label(b));
                                }
                            })
                            .response
                            .on_hover_text("Automático prueba DirectX 12, luego Vulkan y luego OpenGL: si uno falla con tu controlador, la app pasa sola al siguiente. Cámbialo solo si tienes cierres o imagen rara.");
                            if sel != cur {
                                crate::gpu::set_user_choice(sel);
                            }
                            let now = *crate::gpu::CURRENT.lock().unwrap();
                            if let Some(n) = now {
                                let pending = sel.is_some_and(|b| b != n);
                                ui.label(egui::RichText::new(if pending { format!("ahora {} · se aplica al reiniciar", crate::gpu::label(n)) } else { format!("en uso: {}", crate::gpu::label(n)) }).size(11.0).color(MUTED));
                            }
                        });
                        ui.end_row();
                        ui.label("FFmpeg");
                        ui.label(egui::RichText::new(if encoders.0 { crate::output::libav_status() } else { "Faltan las bibliotecas de FFmpeg: reinstala MultiCast Studio".into() }).size(11.0).color(if encoders.0 { MUTED } else { LIVE }));
                        ui.end_row();
                    });
                    ui.add_space(8.0);
                    if ui.add(egui::Button::new(egui::RichText::new("Guardar").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                        save = true;
                    }
                });
                if save {
                    let mut new = (**s).clone();
                    {
                        // estos se cambian en sus paneles con el diálogo abierto
                        let g = self.shared.lock();
                        let cur = &g.cfg.settings;
                        (new.transition, new.transition_ms, new.stinger_point_ms, new.preview_fps) = (cur.transition, cur.transition_ms, cur.stinger_point_ms, cur.preview_fps);
                        new.stinger_path = cur.stinger_path.clone();
                    }
                    let fps_changed = self.shared.lock().cfg.settings.fps != new.fps;
                    self.with_cfg(|c| c.settings = new);
                    if fps_changed {
                        // reiniciar capturas con el nuevo límite de FPS
                        self.sync_sources();
                        self.sources.lock().restart_all();
                    }
                    self.toast("Ajustes guardados.", false);
                    keep = false;
                }
            }
            Dialog::Casterlabs(c) => {
                let mut save = false;
                dialog_window(ctx, "Casterlabs", 520.0, 330.0).open(&mut open).show(ctx, |ui| {
                    ui.label(egui::RichText::new("Copia cada URL desde Casterlabs Caffeinated → Docks y pégala aquí. Caffeinated debe estar abierto en este PC.").color(MUTED));
                    ui.add_space(6.0);
                    egui::Grid::new("cl").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        ui.label("Chat");
                        ui.add(egui::TextEdit::singleline(&mut c.chat_url).desired_width(340.0));
                        ui.end_row();
                        ui.label("Actividad");
                        ui.add(egui::TextEdit::singleline(&mut c.activity_url).desired_width(340.0));
                        ui.end_row();
                        ui.label("Espectadores");
                        ui.add(egui::TextEdit::singleline(&mut c.viewers_url).desired_width(340.0));
                        ui.end_row();
                    });
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Otros docks (cualquier página web)").strong());
                    let mut del = None;
                    for (i, d) in c.docks.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut d.title).desired_width(110.0).hint_text("Título"));
                            ui.add(egui::TextEdit::singleline(&mut d.url).desired_width(300.0).hint_text("https://…"));
                            if ui.small_button("Borrar").clicked() {
                                del = Some(i);
                            }
                        });
                    }
                    if let Some(i) = del {
                        c.docks.remove(i);
                    }
                    if ui.small_button("+ Añadir dock").clicked() {
                        c.docks.push(DockCfg { title: "Dock".into(), url: String::new() });
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(egui::RichText::new("Guardar").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                            save = true;
                        }
                        if ui.link("Guía de docks").clicked() {
                            open_url("https://docs.casterlabs.co/caffeinated/docks");
                        }
                    });
                });
                if save {
                    let bad = [&c.chat_url, &c.activity_url, &c.viewers_url].into_iter().chain(c.docks.iter().map(|d| &d.url)).any(|u| !u.trim().is_empty() && !u.trim().starts_with("http"));
                    if bad {
                        self.toast("Las URLs deben empezar por http:// o https://", true);
                    } else {
                        let v = c.clone();
                        self.with_cfg(|cfg| cfg.casterlabs = v);
                        keep = false;
                    }
                }
            }
            Dialog::ImportObs(st) => {
                let mut do_import = false;
                if st.analyzed != Some((st.coll, st.prof)) && !st.inst.collections.is_empty() {
                    st.analyzed = Some((st.coll, st.prof));
                    st.result = Some(crate::obsimport::import(&st.inst, st.coll, (!st.inst.profiles.is_empty()).then_some(st.prof)));
                }
                dialog_window(ctx, "Importar de OBS Studio", 600.0, 480.0).open(&mut open).show(ctx, |ui| {
                    if st.inst.collections.is_empty() {
                        ui.label("No se encontró OBS Studio en este PC. Puedes elegir una colección exportada (OBS → Colección de escenas → Exportar).");
                    }
                    egui::Grid::new("imp").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                        ui.label("Colección de escenas");
                        ui.horizontal(|ui| {
                            let cur = st.inst.collections.get(st.coll).map(|c| c.0.clone()).unwrap_or_default();
                            egui::ComboBox::from_id_salt("impcoll").selected_text(cur).width(260.0).show_ui(ui, |ui| {
                                for (i, (n, _)) in st.inst.collections.iter().enumerate() {
                                    ui.selectable_value(&mut st.coll, i, n);
                                }
                            });
                            if ui.button("Archivo .json…").clicked()
                                && let Some(p) = rfd::FileDialog::new().add_filter("Colección de OBS", &["json"]).pick_file()
                            {
                                let n = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                                st.inst.collections.push((format!("{n} (archivo)"), p));
                                st.coll = st.inst.collections.len() - 1;
                            }
                        });
                        ui.end_row();
                        if !st.inst.profiles.is_empty() {
                            ui.label("Perfil");
                            let cur = st.inst.profiles.get(st.prof).map(|c| c.0.clone()).unwrap_or_default();
                            egui::ComboBox::from_id_salt("impprof").selected_text(cur).width(260.0).show_ui(ui, |ui| {
                                for (i, (n, _)) in st.inst.profiles.iter().enumerate() {
                                    ui.selectable_value(&mut st.prof, i, n);
                                }
                            });
                            ui.end_row();
                        }
                    });
                    ui.separator();
                    match &st.result {
                        None => {}
                        Some(Err(e)) => {
                            ui.colored_label(LIVE, e);
                        }
                        Some(Ok(r)) => {
                            ui.label(egui::RichText::new(r.summary()).strong());
                            ui.label(egui::RichText::new(r.scenes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(" · ")).color(MUTED).size(11.0));
                            ui.add_space(6.0);
                            ui.checkbox(&mut st.replace, "Reemplazar mis escenas actuales (si no, se añaden)");
                            ui.checkbox(&mut st.audio, format!("Fuentes de audio ({}) — reemplazan las del mezclador", r.audio.len()));
                            if let Some(v) = &r.video {
                                ui.checkbox(&mut st.video, format!("Vídeo: {}×{} a {} fps, {} kbps, codificador {:?}", v.width, v.height, v.fps, v.video_bitrate.unwrap_or(0), v.encoder.unwrap_or(Encoder::X264)));
                            }
                            if let Some(d) = &r.destination {
                                ui.checkbox(&mut st.stream, format!("Destino de emisión: {} (clave incluida: {})", d.name, if d.key.is_empty() { "no" } else { "sí, se guarda cifrada" }));
                            }
                            if !r.docks.is_empty() {
                                ui.checkbox(&mut st.docks, format!("Docks: {}", r.docks.iter().map(|d| d.title.as_str()).collect::<Vec<_>>().join(", ")));
                            }
                            if !r.warnings.is_empty() {
                                ui.add_space(6.0);
                                ui.label(egui::RichText::new("Avisos").strong());
                                for w in &r.warnings {
                                    ui.label(egui::RichText::new(format!("• {w}")).size(11.0).color(MUTED));
                                }
                            }
                            ui.add_space(8.0);
                            if ui.add(egui::Button::new(egui::RichText::new("Importar").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                                do_import = true;
                            }
                        }
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new("Los archivos de OBS solo se leen; no se modifican.").size(11.0).color(MUTED));
                });
                if do_import && let Some(Ok(r)) = st.result.take() {
                    let msg = self.apply_import(r, st);
                    self.toast(msg, false);
                    keep = false;
                }
            }
            Dialog::RenameScene { id, name, is_new } => {
                let mut ok = false;
                dialog_window(ctx, if *is_new { "Nueva escena" } else { "Renombrar escena" }, 340.0, 120.0).open(&mut open).show(ctx, |ui| {
                    let r = ui.text_edit_singleline(name);
                    r.request_focus();
                    if ui.button("Aceptar").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        ok = true;
                    }
                });
                if ok && !name.trim().is_empty() {
                    let (n, sid, new) = (name.trim().to_string(), *id, *is_new);
                    let mut created = None;
                    self.with_cfg(|c| {
                        if new {
                            let sc = Scene { id: new_id(), name: n, items: Vec::new() };
                            created = Some(sc.id);
                            c.scenes.push(sc);
                        } else if let Some(sc) = c.scenes.iter_mut().find(|s| s.id == sid) {
                            sc.name = n;
                        }
                    });
                    if let Some(id) = created {
                        self.switch_scene(id);
                    }
                    keep = false;
                }
            }
            Dialog::ConfirmStop => {
                dialog_window(ctx, "Detener transmisión", 340.0, 120.0).resizable(false).show(ctx, |ui| {
                    ui.label("¿Terminar el directo en todas las plataformas?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                        if ui.add(egui::Button::new(egui::RichText::new("Detener").color(Color32::WHITE)).fill(LIVE)).clicked() {
                            self.outputs.stop(Kind::Stream);
                            keep = false;
                        }
                    });
                });
            }
            Dialog::ConfirmExit => {
                dialog_window(ctx, "Cerrar MultiCast", 340.0, 120.0).resizable(false).show(ctx, |ui| {
                    ui.label("Hay una emisión o grabación activa. Al cerrar se detienen y la grabación se guarda.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancelar").clicked() {
                            keep = false;
                        }
                        if ui.add(egui::Button::new(egui::RichText::new("Detener y cerrar").color(Color32::WHITE)).fill(LIVE)).clicked() {
                            self.exit_ok = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            keep = false;
                        }
                    });
                });
            }
            Dialog::About { desc, result } => {
                let info = self.sysinfo.lock().clone();
                let upd = self.upd.lock().clone();
                let busy = !self.outputs.sessions.is_empty();
                let mut gen_pkg = false;
                let mut action: Option<u8> = None;
                dialog_window(ctx, "Acerca de MultiCast Studio", 620.0, 500.0).open(&mut open).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(format!("MultiCast Studio {}", crate::update::CURRENT)).size(16.0).strong());
                        ui.label(egui::RichText::new("BETA CERRADA").color(Color32::from_rgb(245, 166, 35)).strong());
                    });
                    ui.label(egui::RichText::new("Versión de prueba: puede tener errores. Licencia MIT. FFmpeg es un programa aparte (LGPL/GPL).").color(MUTED).size(11.0));
                    let acc = if !self.access.enabled {
                        "Acceso por invitación: no configurado en esta compilación".to_string()
                    } else if let Some(l) = &self.access.valid {
                        format!("Beta activada · la autorización caduca en {} días (se renueva sola con conexión)", l.days_left(crate::access::now_secs()))
                    } else {
                        "Beta sin activar".to_string()
                    };
                    ui.label(egui::RichText::new(acc).color(MUTED).size(11.0));
                    ui.add_space(6.0);
                    egui::CollapsingHeader::new("Información técnica").default_open(false).show(ui, |ui| {
                        ui.label(egui::RichText::new(info.clone().unwrap_or_else(|| "Calculando…".into())).monospace().size(11.0));
                    });
                    egui::CollapsingHeader::new("Notas de la versión").default_open(false).show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                            ui.label(egui::RichText::new(RELEASE_NOTES).size(11.5));
                        });
                    });
                    ui.separator();
                    ui.label(egui::RichText::new("Actualizaciones").strong());
                    match &upd {
                        UpdState::Idle => {
                            ui.label("Sin comprobar.");
                        }
                        UpdState::Checking => {
                            ui.label("Comprobando…");
                        }
                        UpdState::UpToDate => {
                            ui.label("Tienes la versión más reciente.");
                        }
                        UpdState::Error(e) => {
                            ui.colored_label(Color32::from_rgb(245, 166, 35), format!("No se pudo comprobar: {e}"));
                        }
                        UpdState::Available(m) | UpdState::Ready(m, _) | UpdState::Downloading(m, _) => {
                            ui.label(egui::RichText::new(format!("Disponible: {} (firma verificada)", m.version)).color(OK));
                            egui::ScrollArea::vertical().id_salt("notas_upd").max_height(120.0).show(ui, |ui| {
                                ui.label(egui::RichText::new(&m.notes).size(11.5));
                            });
                            ui.label(egui::RichText::new(format!("Instalador: {} · {:.1} MB · SHA-256 {}…", m.file, m.size as f64 / 1048576.0, &m.sha256[..16])).color(MUTED).size(11.0));
                        }
                    }
                    ui.horizontal(|ui| {
                        if !matches!(upd, UpdState::Checking | UpdState::Downloading(..)) && ui.button("Buscar actualizaciones").clicked() {
                            action = Some(0);
                        }
                        match &upd {
                            UpdState::Available(_) => {
                                if ui.add_enabled(!busy, egui::Button::new("Descargar")).on_disabled_hover_text("Detén la emisión y la grabación primero").clicked() {
                                    action = Some(1);
                                }
                                if ui.button("Más tarde").clicked() {
                                    action = Some(3);
                                }
                            }
                            UpdState::Downloading(m, done) => {
                                let d = done.load(std::sync::atomic::Ordering::Relaxed);
                                ui.add(egui::ProgressBar::new(d as f32 / m.size.max(1) as f32).desired_width(240.0).show_percentage());
                            }
                            UpdState::Ready(..) => {
                                if self.install_on_exit.is_some() {
                                    ui.label("Se instalará al cerrar MultiCast.");
                                } else if ui
                                    .add_enabled(!busy, egui::Button::new("Instalar al cerrar"))
                                    .on_hover_text("Se abre el instalador verificado cuando cierres MultiCast. Tu configuración se conserva.")
                                    .on_disabled_hover_text("Detén la emisión y la grabación primero")
                                    .clicked()
                                {
                                    action = Some(2);
                                }
                                if ui.button("Más tarde").clicked() {
                                    action = Some(3);
                                }
                            }
                            _ => {}
                        }
                    });
                    ui.separator();
                    ui.label(egui::RichText::new("Informar de un problema").strong());
                    ui.label(egui::RichText::new("Se crea un paquete .zip en tu equipo. No se envía nada: tú decides a quién pasarlo.").color(MUTED).size(11.0));
                    ui.add(egui::TextEdit::multiline(desc).hint_text("¿Qué pasó? ¿Qué estabas haciendo? ¿Se repite?").desired_rows(3).desired_width(f32::INFINITY));
                    ui.columns(2, |c| {
                        c[0].label(egui::RichText::new("Incluye:").size(11.0).strong());
                        for l in crate::report::CONTENTS {
                            c[0].label(egui::RichText::new(format!("• {l}")).size(11.0));
                        }
                        c[1].label(egui::RichText::new("Nunca incluye:").size(11.0).strong());
                        for l in crate::report::EXCLUDED {
                            c[1].label(egui::RichText::new(format!("• {l}")).size(11.0));
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.add_enabled(info.is_some(), egui::Button::new("Generar paquete de diagnóstico")).clicked() {
                            gen_pkg = true;
                        }
                        if ui.button("Carpeta de registros").clicked() {
                            let _ = std::process::Command::new("explorer").arg(crate::output::log_dir()).spawn();
                        }
                    });
                    match result {
                        Some(Ok(p)) => {
                            ui.colored_label(OK, format!("Paquete creado: {}", p.display()));
                            if ui.button("Mostrar en la carpeta").clicked() {
                                let _ = std::process::Command::new("explorer").arg("/select,").arg(p.as_os_str()).spawn();
                            }
                        }
                        Some(Err(e)) => {
                            ui.colored_label(LIVE, format!("No se pudo crear: {e}"));
                        }
                        None => {}
                    }
                });
                if gen_pkg {
                    let secrets: Vec<String> = self.shared.lock().cfg.destinations.iter().map(|d| d.key.clone()).filter(|k| !k.is_empty()).collect();
                    let info_txt = format!("== Sistema ==\n{}\n{}", info.clone().unwrap_or_default(), self.config_summary());
                    *result = Some(crate::report::build(desc, &info_txt, &secrets).map_err(|e| e.to_string()));
                }
                match action {
                    Some(0) => self.check_updates(Duration::ZERO),
                    Some(1) => {
                        if let UpdState::Available(m) = upd {
                            self.download_update(m);
                        }
                    }
                    Some(2) => {
                        if let UpdState::Ready(m, p) = upd {
                            self.install_on_exit = Some((m, p));
                        }
                    }
                    Some(3) => {
                        self.upd_hidden = true;
                        keep = false;
                    }
                    _ => {}
                }
            }
            Dialog::Log => {
                let lines: Vec<_> = self.outputs.log.lock().iter().cloned().collect();
                egui::Window::new("Registro").open(&mut open).default_size([820.0, 440.0]).show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Abrir carpeta de registros").on_hover_text("Cada día se guarda en un archivo (se conservan 10 días): útil si la app se cierra o la emisión se corta").clicked() {
                            let dir = crate::output::log_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                        }
                        if ui.button("Copiar todo").clicked() {
                            ui.ctx().copy_text(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n"));
                        }
                        ui.separator();
                        match crate::diag::file() {
                            None => {
                                if ui.button("Medir rendimiento").on_hover_text("Guarda cada segundo, en un CSV, cuánto tarda cada etapa (captura, compositor, GPU, FFmpeg, red) y la CPU de cada hilo. Úsalo mientras juegas y emites; luego detenlo.").clicked() {
                                    match crate::diag::start() {
                                        Ok(f) => crate::output::push_line(&self.outputs.log, "DIAGNÓSTICO", crate::output::Level::Info, &format!("midiendo rendimiento en {}", f.display())),
                                        Err(e) => crate::output::push_line(&self.outputs.log, "DIAGNÓSTICO", crate::output::Level::Error, &e),
                                    }
                                }
                            }
                            Some(f) => {
                                ui.label(egui::RichText::new("● midiendo").color(egui::Color32::from_rgb(230, 80, 80)));
                                if ui.button("Detener medición").clicked() {
                                    crate::diag::stop();
                                    crate::output::push_line(&self.outputs.log, "DIAGNÓSTICO", crate::output::Level::Info, &format!("medición guardada en {}", f.display()));
                                }
                            }
                        }
                        if ui.button("Mediciones").on_hover_text("Abre la carpeta de los CSV de rendimiento").clicked() {
                            let dir = crate::diag::dir();
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                        for l in &lines {
                            let c = match l.level {
                                Level::Error => Color32::from_rgb(255, 123, 136),
                                Level::Warn => Color32::from_rgb(245, 166, 35),
                                Level::Info => Color32::from_gray(200),
                            };
                            ui.label(egui::RichText::new(&l.text).monospace().size(11.0).color(c));
                        }
                    });
                });
            }
        }
        if keep && open {
            self.dialog = Some(dialog);
        }
    }

    /// Dibuja los paneles de una zona, uno junto a otro (`horizontal`) o apilados, con divisores
    /// que se arrastran. Si no caben, la zona se desplaza en vez de aplastarlos.
    fn dock_area(&mut self, ui: &mut egui::Ui, docks: &[DockPlace], horizontal: bool) {
        const GAP: f32 = 10.0;
        let min = if horizontal { 170.0 } else { 120.0 };
        let r = ui.available_rect_before_wrap();
        let n = docks.len();
        let avail = if horizontal { r.width() } else { r.height() };
        let total_w: f32 = docks.iter().map(|d| d.weight).sum::<f32>().max(0.001);
        let span = (avail - GAP * (n - 1) as f32).max(min * n as f32);
        let sizes: Vec<f32> = docks.iter().map(|d| (span * d.weight / total_w).max(min)).collect();
        let full: f32 = sizes.iter().sum::<f32>() + GAP * (n - 1) as f32;
        let mut drag: Option<(usize, f32)> = None;
        let mut body = |ui: &mut egui::Ui, this: &mut Self| {
            let origin = ui.min_rect().min;
            let content = if horizontal { Vec2::new(full, r.height()) } else { Vec2::new(r.width(), full) };
            let (area, _) = ui.allocate_exact_size(content, Sense::hover());
            let _ = origin;
            let mut pos = 0.0;
            for (i, d) in docks.iter().enumerate() {
                let sz = sizes[i];
                let sub = if horizontal {
                    Rect::from_min_size(Pos2::new(area.min.x + pos, area.min.y), Vec2::new(sz, area.height()))
                } else {
                    Rect::from_min_size(Pos2::new(area.min.x, area.min.y + pos), Vec2::new(area.width(), sz))
                };
                this.dock_rects.push((d.id, d.area, sub));
                let mut inner = sub;
                if this.layout_open {
                    // barra para arrastrar el panel (y ocultarlo)
                    let bar = Rect::from_min_size(sub.min, Vec2::new(sub.width(), 24.0));
                    inner.min.y += 26.0;
                    let dragging = this.drag_dock == Some(d.id);
                    let p = ui.painter();
                    p.rect_filled(bar, CornerRadius::same(2), if dragging { ACCENT } else { Color32::from_rgb(52, 46, 92) });
                    p.rect_stroke(sub, CornerRadius::same(2), Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
                    p.text(bar.left_center() + Vec2::new(8.0, 0.0), egui::Align2::LEFT_CENTER, format!("⠿  {}", d.id.label()), egui::FontId::proportional(13.0), Color32::WHITE);
                    let close = Rect::from_center_size(Pos2::new(bar.max.x - 14.0, bar.center().y), Vec2::splat(20.0));
                    let cr = ui.interact(close, ui.scope_id().with(("hide", d.id)), Sense::click());
                    p.text(close.center(), egui::Align2::CENTER_CENTER, "✕", egui::FontId::proportional(13.0), if cr.hovered() { LIVE } else { Color32::WHITE });
                    if cr.on_hover_text("Ocultar panel").clicked() {
                        this.move_dock(d.id, DockArea::Hidden, None);
                    }
                    let grab = Rect::from_min_max(bar.min, Pos2::new(close.min.x - 2.0, bar.max.y));
                    let br = ui.interact(grab, ui.scope_id().with(("grab", d.id)), Sense::drag());
                    if br.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    }
                    if br.drag_started() {
                        this.drag_dock = Some(d.id);
                    }
                }
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                    ui.set_clip_rect(inner.intersect(ui.clip_rect()));
                    this.draw_dock(ui, d.id);
                });
                pos += sz;
                if i + 1 < n {
                    let hr = if horizontal {
                        Rect::from_min_size(Pos2::new(area.min.x + pos, area.min.y), Vec2::new(GAP, area.height()))
                    } else {
                        Rect::from_min_size(Pos2::new(area.min.x, area.min.y + pos), Vec2::new(area.width(), GAP))
                    };
                    let resp = ui.interact(hr, ui.scope_id().with(("split", i)), Sense::drag());
                    let hot = resp.hovered() || resp.dragged();
                    if hot {
                        ui.ctx().set_cursor_icon(if horizontal { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
                    }
                    let c = hr.center();
                    let line = if horizontal { [Pos2::new(c.x, hr.min.y + 8.0), Pos2::new(c.x, hr.max.y - 8.0)] } else { [Pos2::new(hr.min.x + 8.0, c.y), Pos2::new(hr.max.x - 8.0, c.y)] };
                    ui.painter().line_segment(line, Stroke::new(1.0, if hot { ACCENT } else { Color32::from_gray(45) }));
                    if resp.dragged()
                        && let Some(p) = resp.interact_pointer_pos()
                    {
                        // el divisor va donde está el ratón (sumar desplazamientos lo dejaba atrás
                        // al llegar a un tope)
                        drag = Some((i, if horizontal { p.x - c.x } else { p.y - c.y }));
                    }
                    pos += GAP;
                }
            }
        };
        if full > avail + 1.0 {
            let sa = if horizontal { egui::ScrollArea::horizontal() } else { egui::ScrollArea::vertical() };
            sa.id_salt(("dock_area", horizontal, docks[0].id)).auto_shrink([false, false]).show(ui, |ui| body(ui, self));
        } else {
            body(ui, self);
        }
        if let Some((i, delta)) = drag
            && delta.abs() > 0.5
        {
            let (a, b) = (docks[i].id, docks[i + 1].id);
            let dw = delta / span * total_w;
            let floor = total_w * min / span;
            let mut s = self.shared.lock();
            let l = &mut s.cfg.layout.docks;
            let wa = l.iter().find(|d| d.id == a).map(|d| d.weight).unwrap_or(0.2);
            let wb = l.iter().find(|d| d.id == b).map(|d| d.weight).unwrap_or(0.2);
            let Some(dw) = clamp_split(dw, wa, wb, floor) else { return };
            for d in l.iter_mut() {
                if d.id == a {
                    d.weight = wa + dw;
                } else if d.id == b {
                    d.weight = wb - dw;
                }
            }
            drop(s);
            self.mark_dirty();
        }
    }

    /// Mueve un panel a una zona; `before` = delante de ese panel (o al final si es None).
    pub fn move_dock(&mut self, id: DockId, area: DockArea, before: Option<DockId>) {
        let mut s = self.shared.lock();
        let l = &mut s.cfg.layout.docks;
        let Some(i) = l.iter().position(|d| d.id == id) else { return };
        let mut d = l.remove(i);
        d.area = area;
        // peso parecido al de sus nuevos vecinos
        let ws: Vec<f32> = l.iter().filter(|x| x.area == area).map(|x| x.weight).collect();
        if !ws.is_empty() {
            d.weight = ws.iter().sum::<f32>() / ws.len() as f32;
        }
        let at = before.and_then(|b| l.iter().position(|x| x.id == b)).unwrap_or_else(|| l.iter().rposition(|x| x.area == area).map(|p| p + 1).unwrap_or(l.len()));
        l.insert(at, d);
        drop(s);
        self.mark_dirty();
    }

    /// Mientras se arrastra un panel: dónde caería y, al soltar, moverlo.
    fn dock_drag(&mut self, ctx: &egui::Context) {
        let Some(id) = self.drag_dock else { return };
        let Some(pos) = ctx.pointer_latest_pos() else { return };
        let screen = ctx.content_rect();
        // (zona, delante de, rectángulo a resaltar)
        let mut target: Option<(DockArea, Option<DockId>, Rect)> = None;
        if let Some((oid, area, r)) = self.dock_rects.iter().find(|(o, _, r)| *o != id && r.contains(pos)).copied() {
            let horizontal = area == DockArea::Bottom;
            let first_half = if horizontal { pos.x < r.center().x } else { pos.y < r.center().y };
            let before = if first_half {
                Some(oid)
            } else {
                let list: Vec<DockId> = self.dock_rects.iter().filter(|(o, a, _)| *a == area && *o != id).map(|x| x.0).collect();
                list.iter().position(|x| *x == oid).and_then(|i| list.get(i + 1).copied())
            };
            let hl = match (horizontal, first_half) {
                (true, true) => Rect::from_min_max(r.min, Pos2::new(r.center().x, r.max.y)),
                (true, false) => Rect::from_min_max(Pos2::new(r.center().x, r.min.y), r.max),
                (false, true) => Rect::from_min_max(r.min, Pos2::new(r.max.x, r.center().y)),
                (false, false) => Rect::from_min_max(Pos2::new(r.min.x, r.center().y), r.max),
            };
            target = Some((area, before, hl));
        } else if pos.x < screen.min.x + 90.0 {
            target = Some((DockArea::Left, None, Rect::from_min_max(screen.min, Pos2::new(screen.min.x + 90.0, screen.max.y))));
        } else if pos.x > screen.max.x - 90.0 {
            target = Some((DockArea::Right, None, Rect::from_min_max(Pos2::new(screen.max.x - 90.0, screen.min.y), screen.max)));
        } else if pos.y > screen.max.y - 110.0 {
            target = Some((DockArea::Bottom, None, Rect::from_min_max(Pos2::new(screen.min.x, screen.max.y - 110.0), screen.max)));
        }
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("dock_drag")));
        if let Some((_, _, r)) = target {
            p.rect_filled(r, CornerRadius::same(2), Color32::from_rgba_unmultiplied(124, 92, 255, 70));
            p.rect_stroke(r, CornerRadius::same(2), Stroke::new(2.0, ACCENT), egui::StrokeKind::Inside);
        }
        let label = Rect::from_min_size(pos + Vec2::new(12.0, 12.0), Vec2::new(160.0, 26.0));
        p.rect_filled(label, CornerRadius::same(2), ACCENT);
        p.text(label.left_center() + Vec2::new(8.0, 0.0), egui::Align2::LEFT_CENTER, format!("⠿  {}", id.label()), egui::FontId::proportional(13.0), Color32::WHITE);
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        if !ctx.input(|i| i.pointer.any_down()) {
            self.drag_dock = None;
            if let Some((area, before, _)) = target {
                self.move_dock(id, area, before);
            }
        }
    }

    /// Conecta o desconecta el chat según los canales configurados.
    fn sync_chat(&mut self, ctx: &egui::Context) {
        let want = self.shared.lock().cfg.chat.normalized();
        if self.chat.as_ref().map(|c| &c.channels) != Some(&want) {
            self.chat = (!want.is_empty()).then(|| {
                let c = ctx.clone();
                crate::chat::Chat::start(&want, Arc::new(move || c.request_repaint()))
            });
        }
    }

    /// Menú desplegable compacto («Opciones») que no se cierra al escribir dentro.
    fn options_menu(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
        use egui::containers::menu::{MenuButton, MenuConfig};
        MenuButton::new(egui::RichText::new(label).size(11.5))
            .config(MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
            .ui(ui, |ui| {
                ui.set_min_width(260.0);
                add(ui);
            });
    }

    /// Cuadritos K/T/Y con el estado de cada conexión (pasando el ratón se ve el detalle).
    fn chat_status_badges(&self, ui: &mut egui::Ui) {
        let Some(chat) = &self.chat else { return };
        let st = chat.state.lock();
        for (p, s) in &st.status {
            let ok = s.starts_with("conectado") && !s.starts_with("conectando");
            platform_badge(ui, *p, ok).on_hover_text(format!("{}: {s}", p.name()));
        }
    }

    /// «Cuentas…» abre la ventana Plataformas (cuentas, emisión y chat en un solo sitio).
    fn accounts_window(&mut self, _ctx: &egui::Context) {
        if std::mem::take(&mut self.accounts_open) && self.dialog.is_none() {
            let d = self.shared.lock().cfg.destinations.clone();
            self.dialog = Some(Dialog::Destinations(d));
        }
    }

    /// Aplica los datos de emisión traídos de las cuentas: crea o actualiza el destino y el canal del chat.
    fn apply_account_streams(&mut self) {
        let pending = std::mem::take(&mut self.chat_auth.0.lock().pending);
        if pending.is_empty() {
            return;
        }
        let mut msgs = Vec::new();
        {
            let mut s = self.shared.lock();
            for i in pending {
                let plat = match i.platform {
                    crate::chat::Platform::Twitch => crate::config::Platform::Twitch,
                    _ => crate::config::Platform::Kick,
                };
                match s.cfg.destinations.iter_mut().find(|d| d.platform == plat) {
                    Some(d) => {
                        if !i.server.is_empty() {
                            d.server = i.server.clone();
                        }
                        d.key = i.key.clone();
                        d.key_unreadable = false;
                        msgs.push(format!("{}: clave de emisión actualizada desde tu cuenta", plat.name()));
                    }
                    None => {
                        let mut d = crate::config::Destination::new(plat);
                        if !i.server.is_empty() {
                            d.server = i.server.clone();
                        }
                        d.key = i.key.clone();
                        d.enabled = true;
                        s.cfg.destinations.push(d);
                        msgs.push(format!("{}: destino creado desde tu cuenta", plat.name()));
                    }
                }
                let ch = match plat {
                    crate::config::Platform::Twitch => &mut s.cfg.chat.twitch,
                    _ => &mut s.cfg.chat.kick,
                };
                if ch.trim().is_empty() {
                    *ch = i.channel.clone();
                }
            }
        }
        // si la ventana Plataformas está abierta, que su copia no pise lo traído al guardar
        if let Some(Dialog::Destinations(work)) = &mut self.dialog {
            let cfg = self.shared.lock().cfg.destinations.clone();
            for d in cfg {
                match work.iter_mut().find(|w| w.platform == d.platform && matches!(d.platform, Platform::Twitch | Platform::Kick)) {
                    Some(w) => {
                        w.server = d.server.clone();
                        w.key = d.key.clone();
                        w.key_unreadable = false;
                    }
                    None if matches!(d.platform, Platform::Twitch | Platform::Kick) => work.push(d),
                    None => {}
                }
            }
        }
        self.mark_dirty();
        let txt = msgs.join(" · ");
        crate::output::log_to_file(&format!("[CUENTAS] {txt}"));
        self.chat_auth.0.lock().last = Some((txt, true, std::time::Instant::now()));
    }

    fn chat_panel(&mut self, ui: &mut egui::Ui) {
        let mut clear = false;
        ui.horizontal(|ui| {
            dock_title(ui, "CHAT");
            ui.spacing_mut().item_spacing.x = 3.0;
            self.chat_status_badges(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                use crate::chat::Platform as CP;
                let shared = self.shared.clone();
                let auth = self.chat_auth.clone();
                let mut changed = false;
                let mut open_acc = false;
                Self::options_menu(ui, "Opciones", |ui| {
                    ui.label(egui::RichText::new("CANALES").size(11.0).color(MUTED));
                    let mut s = shared.lock();
                    let before = s.cfg.chat.clone();
                    egui::Grid::new("chat_cfg").num_columns(2).show(ui, |ui| {
                        ui.label("Kick");
                        ui.add(egui::TextEdit::singleline(&mut s.cfg.chat.kick).hint_text("tu canal (kick.com/…)").desired_width(200.0));
                        ui.end_row();
                        ui.label("Twitch");
                        ui.add(egui::TextEdit::singleline(&mut s.cfg.chat.twitch).hint_text("canal").desired_width(200.0));
                        ui.end_row();
                        ui.label("YouTube");
                        ui.add(egui::TextEdit::singleline(&mut s.cfg.chat.youtube).hint_text("@canal o enlace del directo").desired_width(200.0));
                        ui.end_row();
                        ui.label("TikTok");
                        ui.add(egui::TextEdit::singleline(&mut s.cfg.chat.tiktok).hint_text("@usuario").desired_width(200.0));
                        ui.end_row();
                    });
                    changed = before != s.cfg.chat;
                    drop(s);
                    ui.label(egui::RichText::new("Con YouTube y TikTok basta el @canal: se conecta solo cuando empieza el directo.").color(MUTED).size(11.0));
                    ui.separator();
                    ui.horizontal(|ui| {
                        for p in [CP::Twitch, CP::Kick] {
                            let on = auth.logged(p).is_some();
                            platform_badge(ui, p, on).on_hover_text(if on { "sesión iniciada: puedes escribir" } else { "sin sesión" });
                        }
                        if ui.button("Cuentas…").on_hover_text("Inicia sesión en Twitch y Kick para escribir en el chat y configurar la emisión sola").clicked() {
                            open_acc = true;
                            ui.close();
                        }
                    });
                    ui.separator();
                    {
                        let mut e = shared.lock().cfg.chat_emotes;
                        if ui.checkbox(&mut e, "Emotes (Twitch, Kick, BetterTTV, FFZ, 7TV)").on_hover_text("Muestra los emotes como imagen. Apágalo si prefieres solo texto.").changed() {
                            shared.lock().cfg.chat_emotes = e;
                            changed = true;
                        }
                    }
                    ui.horizontal(|ui| {
                        ui.label("Letra");
                        let mut t = shared.lock().cfg.chat_text;
                        let before = t;
                        if ui.button("A−").clicked() {
                            t -= 1.0;
                        }
                        ui.label(format!("{t:.0}"));
                        if ui.button("A+").clicked() {
                            t += 1.0;
                        }
                        if t != before {
                            shared.lock().cfg.chat_text = t.clamp(10.0, 24.0);
                            changed = true;
                        }
                    });
                    ui.separator();
                    if ui.button("Vaciar el chat").clicked() {
                        clear = true;
                        ui.close();
                    }
                });
                if changed {
                    self.mark_dirty();
                }
                if open_acc {
                    self.accounts_open = true;
                }
            });
        });
        if clear && let Some(c) = &self.chat {
            c.state.lock().msgs.clear();
        }
        if self.chat.is_none() {
            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("Sin canales").size(13.0).color(Color32::from_gray(80)));
                ui.label(egui::RichText::new("Pon tu canal de Kick, Twitch o YouTube en Opciones.").color(MUTED).size(11.5));
            });
            return;
        }
        let (show_emotes, font) = {
            let s = self.shared.lock();
            (s.cfg.chat_emotes, s.cfg.chat_text)
        };
        crate::emotes::ENABLED.store(show_emotes, std::sync::atomic::Ordering::Relaxed);
        let Some(chat) = &self.chat else { return };
        let cache = &mut self.emote_cache;
        // copia de los mensajes (solo cuando cambian); el cerrojo no se tiene mientras se dibuja
        {
            let st = chat.state.lock();
            if self.chat_view.0 != st.version || self.chat_view.1.is_empty() != st.msgs.is_empty() {
                let new: Vec<_> = st.msgs.iter().cloned().collect();
                let ids: std::collections::HashSet<usize> = new.iter().map(|m| Arc::as_ptr(m) as usize).collect();
                self.chat_rows.h.retain(|k, _| ids.contains(k));
                self.chat_view = (st.version, new);
            }
        }
        let msgs = &self.chat_view.1;
        let rows = &mut self.chat_rows;
        egui::ScrollArea::vertical().id_salt("chat_scroll").stick_to_bottom(true).auto_shrink([false, false]).max_height((ui.available_height() - 34.0).max(40.0)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.style_mut().text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(font));
            rows.set_key(ui.available_width(), font, show_emotes);
            for m in msgs {
                rows.row(ui, Arc::as_ptr(m) as usize, |ui| { ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    platform_badge(ui, m.platform, true);
                    let col = m.color.map(readable).unwrap_or(ACCENT);
                    ui.label(egui::RichText::new(&m.user).strong().color(col));
                    if !show_emotes || m.parts.is_empty() {
                        ui.label(&m.text);
                    } else {
                        for p in &m.parts {
                            match p {
                                crate::emotes::Part::Text(t) => {
                                    // palabra a palabra para que el texto se parta bien entre emotes
                                    for w in t.split_whitespace() {
                                        ui.label(w);
                                    }
                                }
                                crate::emotes::Part::Emote { name, url } => match cache.get(ui.ctx(), url) {
                                    crate::emotes::Img::Ready(tex) => {
                                        let [w, h] = tex.resolution();
                                        let hh = font * 1.8;
                                        let size = egui::vec2(w as f32 * hh / h.max(1) as f32, hh);
                                        ui.add(egui::Image::new((tex.id(), size))).on_hover_text(name.as_str());
                                    }
                                    _ => {
                                        ui.label(egui::RichText::new(name.as_str()).color(MUTED));
                                    }
                                },
                            }
                        }
                    }
                }); });
            }
        });
        self.chat_send_bar(ui);
    }

    /// Barra para escribir: [destino ▾] [texto] [Enviar]. Solo Twitch y Kick admiten escribir.
    fn chat_send_bar(&mut self, ui: &mut egui::Ui) {
        use crate::chat::Platform as CP;
        let logged: Vec<CP> = [CP::Twitch, CP::Kick].into_iter().filter(|p| self.chat_auth.logged(*p).is_some()).collect();
        if let Some(t) = self.chat_target
            && !logged.contains(&t)
        {
            self.chat_target = None;
        }
        let label = |t: Option<CP>| t.map(|p| p.name().to_string()).unwrap_or_else(|| "Todas".into());
        let mut send = false;
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            egui::ComboBox::from_id_salt("chat_target").width(78.0).selected_text(label(self.chat_target)).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.chat_target, None, "Todas");
                for p in [CP::Kick, CP::Twitch, CP::YouTube, CP::TikTok] {
                    let ok = logged.contains(&p);
                    let txt = match p {
                        CP::YouTube | CP::TikTok => format!("{} (solo lectura)", p.name()),
                        _ if !ok => format!("{} (inicia sesión)", p.name()),
                        _ => p.name().to_string(),
                    };
                    ui.add_enabled_ui(ok, |ui| {
                        ui.selectable_value(&mut self.chat_target, Some(p), txt);
                    });
                }
            });
            let hint = if logged.is_empty() { "Inicia sesión en Opciones para escribir" } else { "Escribe un mensaje…" };
            let w = (ui.available_width() - 62.0).max(60.0);
            let r = ui.add_enabled(!logged.is_empty(), egui::TextEdit::singleline(&mut self.chat_input).hint_text(hint).char_limit(500).desired_width(w));
            // al empezar a escribir se deja todo listo (ids de canal, conexión abierta)
            if r.changed() && self.chat_warm.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(60)) {
                self.chat_warm = Some(std::time::Instant::now());
                let chans = self.shared.lock().cfg.chat.clone();
                self.chat_auth.warm(chans);
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                send = true;
                r.request_focus();
            }
            send |= ui.add_enabled(!logged.is_empty() && !self.chat_input.trim().is_empty(), egui::Button::new("Enviar")).clicked();
        });
        // pruebas: MCS_AUTOENVIO=s envía «prueba N» cada 3 s a partir de s segundos (5 veces)
        static AUTO: std::sync::LazyLock<Option<f32>> = std::sync::LazyLock::new(|| std::env::var("MCS_AUTOENVIO").ok()?.parse().ok());
        if let Some(start) = *AUTO {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let t = T0.get_or_init(std::time::Instant::now).elapsed().as_secs_f32();
            let n = N.load(std::sync::atomic::Ordering::Relaxed);
            if n < 5 && t > start + n as f32 * 3.0 {
                N.store(n + 1, std::sync::atomic::Ordering::Relaxed);
                self.chat_input = format!("prueba {}", n + 1);
                send = true;
                crate::output::log_to_file(&format!("[PRUEBA] envío automático {}", n + 1));
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        if send && !self.chat_input.trim().is_empty() {
            let to = self.chat_target.map(|p| vec![p]).unwrap_or(logged);
            let (apps, chans) = {
                let s = self.shared.lock();
                (s.cfg.chat_apps.clone(), s.cfg.chat.clone())
            };
            let c = ui.ctx().clone();
            let text = std::mem::take(&mut self.chat_input).trim().to_string();
            // se ve al momento en el chat; cuando la plataforma lo devuelve no se repite
            // (nada de otros cerrojos con el del chat tomado: así no se pueden esperar entre sí)
            let own: Vec<crate::chat::ChatMsg> = to
                .iter()
                .filter_map(|p| {
                    let user = self.chat_auth.logged(*p)?;
                    let parts = crate::emotes::third_party(vec![crate::emotes::Part::Text(text.clone())], None);
                    Some(crate::chat::ChatMsg { platform: *p, user, color: None, text: text.clone(), parts })
                })
                .collect();
            if let Some(chat) = &self.chat {
                let mut st = chat.state.lock();
                for m in own {
                    st.push_own(m);
                }
            }
            self.chat_auth.send(to, apps, chans, text, Arc::new(move || c.request_repaint()));
        }
        let last = self.chat_auth.0.lock().last.clone();
        if let Some((msg, ok, t)) = last
            && t.elapsed() < std::time::Duration::from_secs(if ok { 3 } else { 10 })
        {
            ui.label(egui::RichText::new(msg).size(10.5).color(if ok { MUTED } else { Color32::from_rgb(230, 110, 110) }));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    /// Panel de eventos (follows, subs, regalos, raids, bits…), aparte del chat, en tarjetas.
    fn events_panel(&mut self, ui: &mut egui::Ui) {
        use crate::chat::{ChatEvent, EventKind, Platform as CP};
        let (mut demo, mut clear) = (false, false);
        let mut hidden = std::mem::take(&mut self.ev_hidden);
        ui.horizontal(|ui| {
            dock_title(ui, "EVENTOS");
            if !hidden.is_empty() {
                ui.label(egui::RichText::new(format!("{} ocultos", hidden.len())).size(11.0).color(MUTED));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                Self::options_menu(ui, "Opciones", |ui| {
                    ui.label(egui::RichText::new("MOSTRAR").size(11.0).color(MUTED));
                    for k in EventKind::ALL {
                        let mut on = !hidden.contains(&k);
                        let [r, g, b] = k.color();
                        if ui.checkbox(&mut on, egui::RichText::new(k.label()).color(Color32::from_rgb(r, g, b))).changed() {
                            if on {
                                hidden.remove(&k);
                            } else {
                                hidden.insert(k);
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("Probar con eventos de ejemplo").clicked() {
                        demo = true;
                        ui.close();
                    }
                    if ui.button("Vaciar la lista").clicked() {
                        clear = true;
                        ui.close();
                    }
                });
            });
        });
        self.ev_hidden = hidden;
        if clear {
            self.ev_demo.clear();
            if let Some(c) = &self.chat {
                c.state.lock().events.clear();
            }
        }
        if demo {
            let mk = |p, k, u: &str, d: &str, m: &str| {
                let mut e = ChatEvent::new(p, k, u, d);
                e.message = m.into();
                e
            };
            self.ev_demo.extend([
                mk(CP::Kick, EventKind::Follow, "PepeGamer", "te sigue", ""),
                mk(CP::Kick, EventKind::Sub, "LunaMC", "se suscribió · 6 meses", "¡seis meses ya! "),
                mk(CP::YouTube, EventKind::Bits, "ElRico", "Super Chat · $5.00", "saludos desde Chile"),
                mk(CP::Twitch, EventKind::Raid, "StreamerAmigo", "te raidea con 48 espectadores", ""),
                mk(CP::YouTube, EventKind::Sub, "Leo", "se hizo miembro", ""),
                mk(CP::Kick, EventKind::Reward, "Sofi", "canjeó «Elige la música»", "pon algo de reggaetón"),
            ]);
        }
        ui.add_space(4.0);
        let mut list: Vec<ChatEvent> = self.chat.as_ref().map(|c| c.state.lock().events.iter().cloned().collect()).unwrap_or_default();
        list.extend(self.ev_demo.iter().cloned());
        list.sort_by_key(|e| std::cmp::Reverse(e.born));
        list.retain(|e| !self.ev_hidden.contains(&e.kind));
        if list.is_empty() {
            ui.add_space(12.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("Sin eventos").size(13.0).color(Color32::from_gray(80)));
                ui.label(egui::RichText::new("Aquí aparecerán seguidores, suscripciones, regalos, raids, bits y Super Chats de Kick, Twitch y YouTube.").color(MUTED).size(11.5));
                if self.chat.is_none() {
                    ui.label(egui::RichText::new("Pon tus canales en Chat → Opciones para recibirlos.").color(MUTED).size(11.5));
                }
            });
            return;
        }
        let mut glowing = false;
        let rows = &mut self.ev_rows;
        if rows.h.len() > 600 {
            rows.h.clear();
        }
        egui::ScrollArea::vertical().id_salt("events_scroll").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            rows.set_key(ui.available_width(), 0.0, false);
            for e in &list { rows.row(ui, e.born, |ui| {
                let [r, g, b] = e.kind.color();
                let kc = Color32::from_rgb(r, g, b);
                // recién llegado: brilla unos segundos
                let age = e.born.elapsed().as_secs_f32();
                let glow = (1.0 - age / 4.0).clamp(0.0, 1.0);
                glowing |= glow > 0.0;
                let fill = Color32::from_rgba_unmultiplied(r, g, b, (14.0 + 40.0 * glow) as u8);
                let resp = egui::Frame::NONE
                    .fill(fill)
                    .stroke(egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(r, g, b, (50.0 + 150.0 * glow) as u8)))
                    .corner_radius(CornerRadius::same(2))
                    .inner_margin(egui::Margin { left: 10, right: 8, top: 6, bottom: 6 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            // icono en un círculo del color del tipo
                            let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                            ui.painter().circle_filled(rect.center(), 15.0, Color32::from_rgba_unmultiplied(r, g, b, 60));
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, e.kind.icon(), egui::FontId::proportional(15.0), kc);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.label(egui::RichText::new(&e.user).strong().size(13.5).color(Color32::WHITE));
                                    platform_badge(ui, e.platform, true);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(egui::RichText::new(&e.time).size(10.5).color(MUTED));
                                    });
                                });
                                ui.label(egui::RichText::new(&e.detail).size(12.0).color(kc));
                                if !e.message.is_empty() {
                                    ui.label(egui::RichText::new(format!("“{}”", e.message)).italics().size(11.5).color(Color32::from_gray(200)));
                                }
                            });
                        });
                    })
                    .response;
                // franja del color del tipo a la izquierda
                let st = egui::Rect::from_min_size(resp.rect.min + Vec2::new(1.0, 6.0), Vec2::new(3.0, resp.rect.height() - 12.0));
                ui.painter().rect_filled(st, CornerRadius::same(2), kc);
            }); }
        });
        if glowing {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    fn draw_dock(&mut self, ui: &mut egui::Ui, id: DockId) {
        match id {
            DockId::Casterlabs => self.casterlabs_panel(ui),
            DockId::Chat => self.chat_panel(ui),
            DockId::Events => self.events_panel(ui),
            _ => {
                egui::ScrollArea::vertical().id_salt(("dock", id)).auto_shrink([false, false]).show(ui, |ui| match id {
                    DockId::Scenes => self.scenes_dock(ui),
                    DockId::Sources => self.sources_dock(ui),
                    DockId::Mixer => self.audio_dock(ui),
                    DockId::Transition => self.transition_dock(ui),
                    _ => self.controls_dock(ui),
                });
            }
        }
    }

    /// Ventana de distribución: dónde va cada panel, orden, tamaño de la interfaz y vista previa.
    fn layout_dialog(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut changed = false;
        let mut restore = None;
        let mut done = false;
        let mut s = self.shared.lock();
        egui::Window::new("Editando la distribución").open(&mut open).collapsible(true).resizable(false).default_width(380.0).default_pos([ctx.content_rect().center().x - 190.0, 52.0]).movable(true).show(ctx, |ui| {
            ui.label(egui::RichText::new("Arrastra cada panel por su barra y suéltalo donde quieras: junto a otro panel o en el borde izquierdo, derecho o inferior de la ventana. Los divisores cambian el tamaño.").color(MUTED));
            ui.add_space(4.0);
            let l = &mut s.cfg.layout;
            let hidden: Vec<DockId> = l.docks.iter().filter(|d| d.area == DockArea::Hidden).map(|d| d.id).collect();
            if !hidden.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Ocultos:");
                    for id in hidden {
                        if ui.button(format!("{}", id.label())).on_hover_text("Mostrar abajo").clicked() {
                            restore = Some(id);
                        }
                    }
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Tamaño de la interfaz");
                if let Some(v) = scale_control(ui, l.ui_scale, &mut self.scale_edit) {
                    l.ui_scale = v;
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Restablecer").clicked() {
                    *l = LayoutCfg::default();
                    changed = true;
                }
                if ui.button("Compacta (pantalla pequeña)").clicked() {
                    *l = LayoutCfg::compact();
                    changed = true;
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Vista previa");
                let set = &mut s.cfg.settings;
                egui::ComboBox::from_id_salt("pv_fps")
                    .selected_text(if set.preview_fps == 0 { "Desactivada".to_string() } else { format!("{} fps", set.preview_fps) })
                    .show_ui(ui, |ui| {
                        for f in [0u32, 15, 30, 60] {
                            changed |= ui.selectable_value(&mut set.preview_fps, f, if f == 0 { "Desactivada".to_string() } else { format!("{f} fps") }).changed();
                        }
                    });
            });
            ui.label(egui::RichText::new("La vista previa no afecta a la emisión; bajarla ahorra GPU.").color(MUTED).size(11.0));
            ui.add_space(4.0);
            if ui.add_sized([ui.available_width(), 30.0], egui::Button::new(egui::RichText::new("Listo").strong()).fill(ACCENT)).clicked() {
                done = true;
            }
        });
        drop(s);
        if let Some(id) = restore {
            self.move_dock(id, DockArea::Bottom, None);
        }
        if done {
            open = false;
        }
        if changed {
            self.mark_dirty();
        }
        if !open {
            self.layout_open = false;
        }
    }

    fn draw_toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.until > Instant::now());
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts")).anchor(egui::Align2::RIGHT_BOTTOM, [-16.0, -40.0]).show(ctx, |ui| {
            for t in &self.toasts {
                egui::Frame::popup(ui.style()).stroke(Stroke::new(1.0, if t.error { LIVE } else { ACCENT })).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(&t.text);
                });
                ui.add_space(6.0);
            }
        });
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

impl eframe::App for App {
    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        self.docks.place(output, ctx.pixels_per_point());
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let _diag = crate::diag::scope(crate::diag::Stage::Interfaz);
        let ctx = ui.ctx().clone();
        if let Some((t, b)) = self.gpu_check
            && t.elapsed() > std::time::Duration::from_secs(5)
        {
            self.gpu_check = None;
            crate::gpu::mark_ok(b);
            if std::env::var("MCS_TRAS_GPU").is_ok() {
                self.toast(format!("La GPU se reinició (controlador). MultiCast se volvió a abrir solo con {}.", crate::gpu::label(b)), true);
            }
        }
        if crate::compositor::MAIN_HWND.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = _frame.window_handle()
                && let RawWindowHandle::Win32(w) = h.as_raw()
            {
                crate::compositor::MAIN_HWND.store(w.hwnd.get(), std::sync::atomic::Ordering::Relaxed);
                crate::hangdump::HWND_MAIN.store(w.hwnd.get(), std::sync::atomic::Ordering::Relaxed);
            }
        }
        {
            let muted = self.mic_muted_warning();
            if self.taskbar_muted != Some(muted) {
                self.taskbar_muted = Some(muted);
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(h) = _frame.window_handle()
                    && let RawWindowHandle::Win32(w) = h.as_raw()
                {
                    set_taskbar_muted(w.hwnd.get(), muted);
                }
            }
        }
        if crate::diag::on() {
            for c in ctx.repaint_causes() {
                crate::diag::repaint_cause(c.file, c.line);
            }
        }
        // cerrar con una emisión o grabación activa: pedir confirmación
        if ctx.input(|i| i.viewport().close_requested()) && !self.exit_ok && !self.outputs.sessions.is_empty() && self.selftest.is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::ConfirmExit);
        }
        // beta por invitación: sin autorización válida solo se muestra la pantalla de activación
        if !self.access.allowed() {
            self.activation_screen(ui);
            return;
        }
        // solo para probar el reinicio: fallo provocado a los N s de emitir (MCS_CRASH_TEST=N)
        if std::env::var("MCS_RESTARTS").is_err()
            && let Some(n) = std::env::var("MCS_CRASH_TEST").ok().and_then(|v| v.parse::<u64>().ok())
            && let Some(sess) = self.outputs.session(Kind::Stream)
            && sess.started.elapsed().as_secs() >= n
        {
            panic!("fallo provocado para probar el reinicio");
        }
        // retomar lo que estaba en marcha antes del fallo (con unos segundos para que carguen las fuentes)
        if let Some((t, what)) = &self.resume {
            if t.elapsed().as_secs() >= 5 {
                let what = what.clone();
                self.resume = None;
                if what.contains("stream") {
                    self.start_output(Kind::Stream);
                }
                if what.contains("record") {
                    self.start_output(Kind::Record);
                }
                crate::output::log_to_file(&format!("[REINICIO] retomado: {what}"));
                self.toast("La app se cerró por un fallo y se reabrió sola: se retomó el directo. El motivo está en el registro.".to_string(), true);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        // fin de sesiones de salida
        for e in self.outputs.poll_ended() {
            // la grabación que empezó con la emisión termina con ella (si la emisión se cayó, no:
            // así no se pierde el resto)
            if e.kind == Kind::Record {
                self.auto_rec = false;
            } else if e.expected && self.auto_rec {
                self.outputs.stop(Kind::Record);
            }
            let name = if e.kind == Kind::Stream { "La transmisión" } else { "La grabación" };
            if e.expected && e.kind == Kind::Record {
                // no se da por guardada hasta comprobar que FFmpeg cerró bien y el archivo tiene datos
                let size = e.file.as_ref().and_then(|f| std::fs::metadata(f).ok()).map(|m| m.len()).unwrap_or(0);
                match (&e.file, e.code) {
                    (Some(f), Some(0)) if size > 0 => self.toast(format!("Grabación guardada ({} MB): {}", size >> 20, f.display()), false),
                    (Some(f), _) if size > 0 => self.toast(
                        format!("La grabación se cerró con un aviso (código {:?}); el archivo puede estar incompleto pero se puede reproducir: {}", e.code, f.display()),
                        true,
                    ),
                    _ => self.toast("La grabación terminó sin datos: revisa el Registro.".to_string(), true),
                }
            } else if e.expected {
                self.toast(format!("{name} se detuvo."), false);
            } else {
                let tail: Vec<String> = self.outputs.log.lock().iter().rev().filter(|l| l.level == Level::Error).take(2).map(|l| l.text.clone()).collect();
                let code = e.code.map(|c| format!(" (código {c})")).unwrap_or_default();
                self.toast(format!("{name} terminó inesperadamente{code}. {}", tail.join(" · ")), true);
            }
        }
        self.auto_size();
        if self.sources.lock().poll() {
            self.sync_audio();
        }
        // si el panel web de Casterlabs está oculto, sus WebView se cierran (liberan memoria)
        let dock_urls: Vec<String> = {
            let s = self.shared.lock();
            let shown = s.cfg.layout.docks.iter().any(|d| d.id == DockId::Casterlabs && d.area != DockArea::Hidden);
            if shown { s.cfg.casterlabs.all_docks().into_iter().map(|d| d.url).collect() } else { Vec::new() }
        };
        self.docks.retain(&dock_urls);
        self.prepare_stinger();
        self.sync_chat(&ctx);
        self.apply_account_streams();
        self.accounts_window(&ctx);
        self.run_hotkeys();

        // atajos Ctrl+1..9
        if self.dialog.is_none() && self.hk_capture.is_none() {
            let n = ui.input(|i| {
                if !i.modifiers.ctrl {
                    return None;
                }
                [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5, egui::Key::Num6, egui::Key::Num7, egui::Key::Num8, egui::Key::Num9]
                    .iter()
                    .position(|k| i.key_pressed(*k))
            });
            if let Some(n) = n {
                let id = self.shared.lock().cfg.scenes.get(n).map(|s| s.id);
                if let Some(id) = id {
                    self.switch_scene(id);
                }
            }
        }

        let layout = self.shared.lock().cfg.layout.clone();
        self.dock_rects.clear();
        let z = ctx.zoom_factor();
        if (self.zoom.0 - layout.ui_scale).abs() > 0.001 {
            self.zoom.0 = layout.ui_scale;
            ctx.set_zoom_factor(layout.ui_scale);
        } else if (self.zoom.1 - z).abs() > 0.001 && (z - self.zoom.0).abs() > 0.001 {
            // Ctrl + / Ctrl − / Ctrl 0 (los trae egui): se guarda como tamaño de la interfaz
            let n = z.clamp(0.7, 1.5);
            self.with_cfg(|c| c.layout.ui_scale = n);
            self.zoom.0 = n;
            if n != z {
                ctx.set_zoom_factor(n);
            }
        }
        self.zoom.1 = z;
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F11)) {
            self.focus_mode = !self.focus_mode;
        }
        egui::Panel::top("top").exact_size(40.0).show(ui, |ui| {
            egui::ScrollArea::horizontal().id_salt("top_scroll").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| self.top_bar(ui));
        });
        egui::Panel::bottom("status").exact_size(24.0).show(ui, |ui| self.status_bar(ui));
        let focus = self.focus_mode && !self.layout_open;
        let in_area = |a: DockArea| -> Vec<DockPlace> { layout.docks.iter().filter(|d| d.area == a && !focus).copied().collect() };
        let (bottom, left, right) = (in_area(DockArea::Bottom), in_area(DockArea::Left), in_area(DockArea::Right));
        // límites para que nada se rompa en pantallas pequeñas
        let screen = ui.max_rect();
        let mut new_sizes = (layout.bottom_h, layout.left_w, layout.right_w);
        if !bottom.is_empty() {
            let max_h = (screen.height() - 220.0).max(120.0);
            let r = egui::Panel::bottom("docks")
                .resizable(true)
                .default_size(layout.bottom_h.min(max_h))
                .size_range(110.0..=max_h)
                .show(ui, |ui| self.dock_area(ui, &bottom, true));
            new_sizes.0 = r.response.rect.height();
        }
        if !left.is_empty() {
            let max_w = (screen.width() * 0.4).max(180.0);
            let r = egui::Panel::left("left_docks")
                .resizable(true)
                .default_size(layout.left_w.min(max_w))
                .size_range(160.0..=max_w)
                .show(ui, |ui| self.dock_area(ui, &left, false));
            new_sizes.1 = r.response.rect.width();
        }
        if !right.is_empty() {
            let max_w = (screen.width() * 0.45).max(200.0);
            let r = egui::Panel::right("right_docks")
                .resizable(true)
                .default_size(layout.right_w.min(max_w))
                .size_range(180.0..=max_w)
                .show(ui, |ui| self.dock_area(ui, &right, false));
            new_sizes.2 = r.response.rect.width();
        }
        if (new_sizes.0 - layout.bottom_h).abs() > 2.0 || (new_sizes.1 - layout.left_w).abs() > 2.0 || (new_sizes.2 - layout.right_w).abs() > 2.0 {
            let mut s = self.shared.lock();
            if !bottom.is_empty() {
                s.cfg.layout.bottom_h = new_sizes.0;
            }
            if !left.is_empty() {
                s.cfg.layout.left_w = new_sizes.1;
            }
            if !right.is_empty() {
                s.cfg.layout.right_w = new_sizes.2;
            }
            drop(s);
            self.mark_dirty();
        }
        egui::CentralPanel::default().show(ui, |ui| self.preview(ui));

        self.dialogs(&ctx);
        self.hotkeys_window(&ctx);
        if self.layout_open {
            self.layout_dialog(&ctx);
            self.dock_drag(&ctx);
        } else {
            self.drag_dock = None;
        }
        self.draw_toasts(&ctx);

        if let Some(t) = self.save_due
            && Instant::now() >= t
        {
            self.save_due = None;
            // la copia se escribe en otro hilo: cifrar y escribir con el cerrojo tomado paraba al
            // compositor (un tirón en el directo con cada cambio)
            let cfg = {
                let s = self.shared.lock();
                self.undo.commit(&s.cfg);
                s.cfg.clone()
            };
            let (turn, err) = (Config::save_turn(), self.save_err.clone());
            std::thread::spawn(move || {
                if let Err(e) = cfg.save_as(turn) {
                    *err.lock() = Some(e.to_string());
                }
            });
        } else if self.save_due.is_some() {
            // con la vista previa apagada nadie más pediría otro fotograma
            ctx.request_repaint_after(Duration::from_millis(550));
        }
        let failed = self.save_err.lock().take();
        if let Some(e) = failed {
            self.toast(format!("No se pudo guardar la configuración: {e}"), true);
        }
        if let Some(mut st) = self.selftest.take() {
            let done = st.tick(self, &ctx);
            if !done {
                self.selftest = Some(st);
            }
        }
    }

    fn on_exit(&mut self) {
        self.outputs.stop_all();
        let cfg = self.shared.lock().cfg.clone();
        let _ = cfg.save();
        // esperar a que FFmpeg cierre la grabación (hasta 12 s; a los 10 se fuerza su cierre)
        let t = Instant::now();
        while !self.outputs.sessions.is_empty() && t.elapsed() < Duration::from_secs(12) {
            for e in self.outputs.poll_ended() {
                crate::output::log_to_file(&format!("[SALIDA] {:?} cerrada al salir (código {:?})", e.kind, e.code));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.sources.lock().stop_all();
        std::thread::sleep(Duration::from_millis(300));
        if let Some((m, p)) = self.install_on_exit.take() {
            match crate::update::launch_installer(&p, &m) {
                Ok(()) => crate::output::log_to_file(&format!("[ACTUALIZACIÓN] se abre el instalador de {}", m.version)),
                Err(e) => crate::output::log_to_file(&format!("[ACTUALIZACIÓN] {e}")),
            }
        }
    }
}

// ------------------------------------------------------------ helpers
pub fn item_mut(c: &mut Config, id: u64, f: impl FnOnce(&mut Item)) {
    if let Some(it) = c.scenes.iter_mut().flat_map(|s| s.items.iter_mut()).find(|i| i.id == id) {
        f(it);
    }
}

fn move_scene(c: &mut Config, id: u64, dir: i32) {
    if let Some(i) = c.scenes.iter().position(|s| s.id == id) {
        let j = i as i32 + dir;
        if j >= 0 && (j as usize) < c.scenes.len() {
            c.scenes.swap(i, j as usize);
        }
    }
}

/// Medidor estéreo de picos con escala -60…0 dBFS.
fn meter(ui: &mut egui::Ui, level: [f32; 2], width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 14.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), Color32::from_gray(18));
    let frac = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let zones = [
        (-60.0, -20.0, Color32::from_rgb(46, 204, 113)),
        (-20.0, -9.0, Color32::from_rgb(241, 196, 15)),
        (-9.0, 0.0, Color32::from_rgb(231, 76, 60)),
    ];
    for (c, lv) in level.iter().enumerate() {
        let y0 = rect.min.y + 1.5 + c as f32 * 6.0;
        let v = frac(audio::to_db(*lv));
        let seg = |x0: f32, x1: f32| Rect::from_min_max(Pos2::new(rect.min.x + x0 * width, y0), Pos2::new(rect.min.x + x1 * width, y0 + 5.0));
        for (lo, hi, col) in zones {
            let (a, b) = (frac(lo), frac(hi));
            p.rect_filled(seg(a, b), CornerRadius::ZERO, col.gamma_multiply(0.15));
            if v > a {
                p.rect_filled(seg(a, b.min(v)), CornerRadius::ZERO, col);
            }
        }
    }
}

fn text_editor(ui: &mut egui::Ui, st: &mut TextStyle) {
    ui.label("Texto");
    ui.add(egui::TextEdit::multiline(&mut st.text).desired_rows(3).desired_width(280.0));
    ui.end_row();
    ui.label("Fuente");
    ui.horizontal(|ui| {
        let cur = SYSTEM_FONTS
            .iter()
            .find(|f| f.1.eq_ignore_ascii_case(&st.font))
            .map(|f| f.0.to_string())
            .unwrap_or_else(|| std::path::Path::new(&st.font).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        egui::ComboBox::from_id_salt("font").selected_text(cur).width(180.0).show_ui(ui, |ui| {
            for (label, file) in SYSTEM_FONTS {
                ui.selectable_value(&mut st.font, file.to_string(), *label);
            }
        });
        if ui.button("Otra…").clicked()
            && let Some(p) = rfd::FileDialog::new().add_filter("Fuentes", &["ttf", "otf"]).pick_file()
        {
            st.font = p.to_string_lossy().into_owned();
        }
    });
    ui.end_row();
    ui.label("Tamaño");
    ui.add(egui::DragValue::new(&mut st.size).range(6.0..=600.0).speed(1.0).suffix(" px"));
    ui.end_row();
    ui.label("Color");
    ui.color_edit_button_srgba_unmultiplied(&mut st.color);
    ui.end_row();
    ui.label("Contorno");
    ui.horizontal(|ui| {
        ui.add(egui::DragValue::new(&mut st.outline).range(0.0..=40.0).speed(0.2).suffix(" px"));
        ui.color_edit_button_srgba_unmultiplied(&mut st.outline_color);
    });
    ui.end_row();
    ui.label("Fondo");
    ui.horizontal(|ui| {
        ui.color_edit_button_srgba_unmultiplied(&mut st.background);
        ui.label(egui::RichText::new("margen").color(MUTED));
        ui.add(egui::DragValue::new(&mut st.padding).range(0.0..=200.0).speed(0.5));
    });
    ui.end_row();
    ui.label("Alineación");
    ui.horizontal(|ui| {
        ui.radio_value(&mut st.align, TextAlign::Left, "Izq.");
        ui.radio_value(&mut st.align, TextAlign::Center, "Centro");
        ui.radio_value(&mut st.align, TextAlign::Right, "Der.");
    });
    ui.end_row();
}

/// Aclara los colores de nombre demasiado oscuros para leerse sobre el fondo (hay quien elige negro).
fn readable([r, g, b]: [u8; 3]) -> Color32 {
    let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    const MIN: f32 = 115.0;
    let k = if lum < MIN { (MIN - lum) / (255.0 - lum) } else { 0.0 };
    let f = |c: u8| (c as f32 + (255.0 - c as f32) * k) as u8;
    Color32::from_rgb(f(r), f(g), f(b))
}

/// Barra del tamaño de la interfaz: [−] barra [+] 100 %. Devuelve el tamaño nuevo solo al SOLTAR:
/// si se aplicara mientras se arrastra, la propia barra se movería y crecería bajo el ratón y no
/// habría forma de acertar. `edit` guarda el valor elegido hasta entonces.
fn scale_control(ui: &mut egui::Ui, scale: f32, edit: &mut Option<f32>) -> Option<f32> {
    let mut v = edit.unwrap_or(scale);
    if ui.button("−").on_hover_text("Más pequeño (Ctrl −)").clicked() {
        *edit = Some(((v - 0.05) * 20.0).round() / 20.0);
    }
    if ui.add(egui::Slider::new(&mut v, 0.7..=1.5).step_by(0.05).show_value(false)).changed() {
        *edit = Some(v);
    }
    if ui.button("+").on_hover_text("Más grande (Ctrl +)").clicked() {
        *edit = Some(((v + 0.05) * 20.0).round() / 20.0);
    }
    ui.add_sized([44.0, 18.0], egui::Label::new(format!("{:.0} %", edit.unwrap_or(scale) * 100.0)));
    if (scale - 1.0).abs() > 0.001 && ui.button("100 %").clicked() {
        *edit = Some(1.0);
    }
    if ui.input(|i| i.pointer.any_down()) {
        return None;
    }
    edit.take().map(|v| v.clamp(0.7, 1.5))
}

/// Cuánto se puede mover un divisor sin dejar ningún panel por debajo de `floor`. Con poco sitio
/// los topes se cruzan (`clamp` cerraba la app): None = no hay nada que mover.
fn clamp_split(dw: f32, wa: f32, wb: f32, floor: f32) -> Option<f32> {
    let (lo, hi) = (floor - wa, wb - floor);
    (lo < hi).then(|| dw.clamp(lo, hi))
}

/// Ventana de diálogo que nace centrada (`w`×`h` aproximado) y después NO se mueve sola: crece
/// hacia abajo y a la derecha. Centrada por el medio se desplazaba cada vez que cambiaba su
/// contenido, y las barras deslizantes se escapaban del ratón al arrastrarlas.
fn dialog_window(ctx: &egui::Context, title: &'static str, w: f32, h: f32) -> egui::Window<'static> {
    let r = ctx.content_rect();
    let pos = Pos2::new((r.center().x - w / 2.0).max(r.min.x + 8.0), (r.center().y - h / 2.0).max(r.min.y + 44.0));
    egui::Window::new(title).collapsible(false).default_width(w).default_pos(pos).constrain(true)
}

fn dock_title(ui: &mut egui::Ui, t: &str) {
    ui.label(egui::RichText::new(t).size(11.0).color(MUTED).strong());
    ui.add_space(2.0);
}

fn section(ui: &mut egui::Ui, t: &str) {
    ui.label(egui::RichText::new(t.to_uppercase()).size(11.0).color(MUTED).strong());
    ui.end_row();
}

fn badge(ui: &mut egui::Ui, text: &str, fill: Color32) {
    egui::Frame::new().fill(fill).corner_radius(CornerRadius::same(2)).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
        ui.label(egui::RichText::new(text).size(11.0).strong().color(Color32::WHITE));
    });
}

fn big_button(ui: &mut egui::Ui, t: &str) -> egui::Response {
    ui.add_sized([150.0, 60.0], egui::Button::new(t))
}

fn fmt_time(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// Estado de la cuenta y botón para conectar/desconectar (Twitch y Kick).
fn account_row(ui: &mut egui::Ui, p: crate::chat::Platform, auth: &crate::chatauth::Auth, shared: &crate::state::SharedRef, notify: &crate::chat::Notify) {
    use crate::chatauth::Login;
    let login = auth.0.lock().clone_login(p);
    if let Some(name) = auth.logged(p) {
        ui.label(egui::RichText::new(format!("conectado como {name}")).color(Color32::from_rgb(120, 200, 120)));
        if ui.small_button("Desconectar").clicked() {
            auth.logout(p);
        }
        if ui.small_button("Traer clave").on_hover_text("Vuelve a leer el servidor y la clave de emisión de la cuenta").clicked() {
            let (a, apps, n) = (auth.clone(), crate::chatauth::effective(&shared.lock().cfg.chat_apps), notify.clone());
            std::thread::spawn(move || {
                a.fetch_stream(p, &apps);
                n();
            });
        }
    } else if let Login::Waiting(t, code) = &login {
        ui.label(egui::RichText::new(t).color(MUTED));
        if let Some((uri, code)) = code
            && ui.link(egui::RichText::new(format!("código {code}")).strong()).on_hover_text(uri.as_str()).clicked()
        {
            open_url(uri);
        }
        if ui.small_button("Cancelar").clicked() {
            auth.0.lock().set(p, Login::Idle);
        }
    } else {
        if ui.button("Conectar cuenta").clicked() {
            let apps = crate::chatauth::effective(&shared.lock().cfg.chat_apps);
            match p {
                crate::chat::Platform::Twitch => auth.login_twitch(apps.twitch_client_id, notify.clone()),
                _ => auth.login_kick(apps.kick_client_id, apps.kick_secret, notify.clone()),
            }
        }
        if let Login::Error(e) = &login {
            ui.label(egui::RichText::new(e).color(Color32::from_rgb(230, 110, 110)).size(11.0));
        }
    }
    let last = auth.0.lock().last.clone();
    if let Some((msg, ok, t)) = last
        && t.elapsed() < std::time::Duration::from_secs(8)
        && msg.starts_with(p.name())
    {
        ui.label(egui::RichText::new(msg).size(10.5).color(if ok { MUTED } else { Color32::from_rgb(230, 110, 110) }));
    }
}

/// Cuadrito con la letra de la plataforma (atenuado si `on` es false).
fn platform_badge(ui: &mut egui::Ui, p: crate::chat::Platform, on: bool) -> egui::Response {
    let [r, g, b] = p.color();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(if p.tag().len() > 1 { 18.0 } else { 14.0 }, 14.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(2), if on { Color32::from_rgb(r, g, b) } else { Color32::from_gray(70) });
    let fs = if p.tag().len() > 1 { 8.5 } else { 10.0 };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, p.tag(), egui::FontId::proportional(fs), if on { Color32::BLACK } else { Color32::from_gray(160) });
    resp
}

pub(crate) fn open_url(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        // ShellExecute abre el navegador predeterminado; `explorer <url>` falla con direcciones
        // largas o con ciertos caracteres y abre Documentos
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, w};
        unsafe {
            ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
        }
    }
}

/// Añade Segoe UI Symbol / Emoji de Windows como respaldo para los iconos.
fn fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
    for (name, file) in [("segoe-symbol", "seguisym.ttf"), ("segoe-emoji", "seguiemj.ttf")] {
        if let Ok(bytes) = std::fs::read(dir.join(file)) {
            fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(fam).or_default().push(name.into());
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn style(ctx: &egui::Context) {
    fonts(ctx);
    // estilo sobrio: grises neutros, bordes finos, esquinas casi rectas, un solo color de acento
    let mut v = egui::Visuals::dark();
    let r = CornerRadius::same(2);
    v.panel_fill = Color32::from_rgb(22, 22, 24);
    v.window_fill = Color32::from_rgb(26, 26, 28);
    v.extreme_bg_color = Color32::from_rgb(14, 14, 16);
    v.faint_bg_color = Color32::from_rgb(28, 28, 31);
    v.window_corner_radius = r;
    v.menu_corner_radius = r;
    v.window_stroke = egui::Stroke::new(1.0, Color32::from_rgb(48, 48, 52));
    v.selection.bg_fill = Color32::from_rgb(45, 70, 120);
    v.selection.stroke = egui::Stroke::new(1.0, Color32::from_rgb(150, 175, 220));
    v.hyperlink_color = Color32::from_rgb(120, 155, 215);
    for (w, bg, line) in [
        (&mut v.widgets.noninteractive, Color32::from_rgb(22, 22, 24), Color32::from_rgb(44, 44, 48)),
        (&mut v.widgets.inactive, Color32::from_rgb(34, 34, 37), Color32::from_rgb(54, 54, 58)),
        (&mut v.widgets.hovered, Color32::from_rgb(42, 42, 46), Color32::from_rgb(80, 80, 86)),
        (&mut v.widgets.active, Color32::from_rgb(50, 50, 55), Color32::from_rgb(110, 110, 118)),
        (&mut v.widgets.open, Color32::from_rgb(38, 38, 42), Color32::from_rgb(70, 70, 76)),
    ] {
        w.corner_radius = r;
        w.weak_bg_fill = bg;
        w.bg_fill = bg;
        w.bg_stroke = egui::Stroke::new(1.0, line);
        w.expansion = 0.0;
    }
    // nada de sombras ni animaciones: menos trabajo para dibujar la interfaz
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.animation_time = 0.0;
        s.scroll_animation = egui::style::ScrollAnimation::none();
    });
}

impl App {
    /// ¿Hay que avisar? Opción activa y algún micrófono (entrada) silenciado o a volumen 0,
    /// o el máster silenciado.
    fn mic_muted_warning(&self) -> bool {
        let g = self.shared.lock();
        let cfg = &g.cfg;
        if !cfg.settings.mute_warning {
            return false;
        }
        let off = |f: &crate::config::Fader| f.muted || f.volume <= 0.0;
        off(&cfg.audio.master) || cfg.audio.sources.iter().any(|s| matches!(s.kind, crate::config::AudioKind::Input { .. }) && off(&s.fader))
    }
}

/// Icono de micrófono tachado: círculo rojo, micrófono blanco y raya. RGBA sin premultiplicar.
fn mic_off_rgba(n: usize) -> Vec<u8> {
    let s = n as f32 / 32.0;
    let mut px = vec![0u8; n * n * 4];
    let seg = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
    };
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
            let r = ((fx - 16.0).powi(2) + (fy - 16.0).powi(2)).sqrt();
            let a = (15.5 - r).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            // micrófono: cápsula, arco del soporte, pie y base
            let capsule = 3.6 - seg(fx, fy, 16.0, 9.5, 16.0, 14.0);
            let arc = if fy >= 14.0 { 1.0 - ((((fx - 16.0).powi(2) + (fy - 14.0).powi(2)).sqrt() - 6.5).abs()) } else { -1.0 };
            let stem = 1.0 - seg(fx, fy, 16.0, 20.5, 16.0, 24.0);
            let base = 1.0 - seg(fx, fy, 12.5, 24.0, 19.5, 24.0);
            let slash = 1.4 - seg(fx, fy, 8.5, 8.5, 23.5, 23.5);
            let w = capsule.max(arc).max(stem).max(base).max(slash).clamp(0.0, 1.0);
            let o = (y * n + x) * 4;
            let mix = |bg: f32| (bg * (1.0 - w) + 255.0 * w) as u8;
            px[o] = mix(205.0);
            px[o + 1] = mix(35.0);
            px[o + 2] = mix(45.0);
            px[o + 3] = (a * 255.0) as u8;
        }
    }
    px
}

/// Pone o quita el icono de micrófono silenciado sobre el botón de la barra de tareas.
fn set_taskbar_muted(hwnd: isize, muted: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(tb) = CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER) else { return };
        if tb.HrInit().is_err() {
            return;
        }
        let hwnd = HWND(hwnd as *mut _);
        if !muted {
            let _ = tb.SetOverlayIcon(hwnd, HICON::default(), windows::core::w!(""));
            return;
        }
        let n = 32usize;
        let rgba = mic_off_rgba(n);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: n as i32, biHeight: -(n as i32), biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { return };
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, n * n * 4);
        for i in 0..n * n {
            let a = rgba[i * 4 + 3] as u32;
            // BGRA premultiplicado
            dst[i * 4] = (rgba[i * 4 + 2] as u32 * a / 255) as u8;
            dst[i * 4 + 1] = (rgba[i * 4 + 1] as u32 * a / 255) as u8;
            dst[i * 4 + 2] = (rgba[i * 4] as u32 * a / 255) as u8;
            dst[i * 4 + 3] = a as u8;
        }
        let mask = CreateBitmap(n as i32, n as i32, 1, 1, None);
        let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        if let Ok(icon) = CreateIconIndirect(&ii) {
            let _ = tb.SetOverlayIcon(hwnd, icon, windows::core::w!("Micrófono silenciado"));
            let _ = DestroyIcon(icon);
        }
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
    }
}

// accesos usados por la prueba automática
impl App {
    pub fn shared_ref(&self) -> &SharedRef {
        &self.shared
    }
    /// Importación sin diálogo (prueba automática). Nunca importa el destino de emisión.
    pub fn import_obs_for_test(&mut self) -> Result<(String, Vec<String>), String> {
        let inst = crate::obsimport::detect().ok_or("OBS no encontrado")?;
        let r = crate::obsimport::import(&inst, inst.current_collection, Some(inst.current_profile))?;
        let summary = r.summary();
        let warnings = r.warnings.clone();
        let st = ImportState { inst, coll: 0, prof: 0, analyzed: None, result: None, replace: true, audio: true, video: true, stream: false, docks: true };
        let msg = self.apply_import(r, &st);
        Ok((format!("{summary} → {msg}"), warnings))
    }
    pub fn open_hotkeys_for_test(&mut self) {
        self.hk_open = true;
    }
    pub fn demo_events_for_test(&mut self) {
        use crate::chat::{ChatEvent, EventKind, Platform as CP};
        self.ev_demo.push(ChatEvent::new(CP::Kick, EventKind::Follow, "PepeGamer", "te sigue"));
        let mut e = ChatEvent::new(CP::Kick, EventKind::Sub, "LunaMC", "se suscribió · 6 meses");
        e.message = "¡seis meses ya!".into();
        self.ev_demo.push(e);
        self.ev_demo.push(ChatEvent::new(CP::Kick, EventKind::Gift, "ElRico", "regaló 5 suscripciones"));
        let mut e = ChatEvent::new(CP::Twitch, EventKind::Bits, "Leo", "envió 500 bits");
        e.message = "toma pa'l café".into();
        self.ev_demo.push(e);
    }
    pub fn close_hotkeys_for_test(&mut self) {
        self.hk_open = false;
    }

    pub fn switch_scene_named(&mut self, name: &str) -> bool {
        let id = self.shared.lock().cfg.scenes.iter().find(|s| s.name == name).map(|s| s.id);
        if let Some(id) = id {
            self.switch_scene(id);
        }
        id.is_some()
    }
    pub fn outputs_stop_all(&mut self) {
        self.outputs.stop_all();
    }
    pub fn source_debug(&self) -> Vec<(String, String)> {
        let items: Vec<(u64, String)> = self.shared.lock().cfg.scenes.iter().flat_map(|s| s.items.iter().map(|i| (i.id, format!("{} [{}x{} en {},{}]", i.name, i.w, i.h, i.x, i.y)))).collect();
        let src = self.sources.lock();
        items
            .into_iter()
            .map(|(id, n)| {
                let info = match src.feed(id) {
                    Some(f) => format!("tamaño {:?} frames {} (llegados {}, usada hace {} ms) error {:?}", f.size(), f.frames.load(std::sync::atomic::Ordering::Relaxed), f.arrived.load(std::sync::atomic::Ordering::Relaxed), f.used_age_ms(), f.error.lock().clone()),
                    None => "sin feed".into(),
                };
                (n, info)
            })
            .collect()
    }
    pub fn output_debug(&self) -> String {
        let mut out = format!("perdidos en la app: {} · GPU {:?}", self.outputs.hub.dropped.load(std::sync::atomic::Ordering::Relaxed), *self.stats.lock());
        for k in [Kind::Stream, Kind::Record] {
            if let Some(s) = self.outputs.session(k) {
                let st = s.stats.lock().clone();
                out += &format!(" · {k:?}: fps {:.1} speed {} drop {} dup {}", st.fps, st.speed, st.drop, st.dup);
            }
        }
        out
    }
    pub fn log_lines(&self) -> Vec<String> {
        self.outputs.log.lock().iter().map(|l| l.text.clone()).collect()
    }
}

/// Texto del portapapeles de Windows (CF_UNICODETEXT), sin depender de egui.
fn clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        OpenClipboard(None).ok()?;
        let out = (|| {
            let h: HANDLE = GetClipboardData(CF_UNICODETEXT).ok()?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while *p.add(n) != 0 && n < 4096 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            Some(s)
        })();
        let _ = CloseClipboard();
        out
    }
}

#[cfg(test)]
mod mute_icon_tests {
    #[test]
    fn mic_off_icon_renders() {
        let n = 128;
        let px = super::mic_off_rgba(n);
        assert_eq!(px.len(), n * n * 4);
        if let Ok(p) = std::env::var("MCS_ICON_PNG") {
            image::save_buffer(p, &px, n as u32, n as u32, image::ColorType::Rgba8).unwrap();
        }
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    /// Arrastrar la barra de tamaño: nada cambia hasta soltar y queda el valor bajo el ratón.
    #[test]
    fn scale_slider_applies_on_release() {
        let ctx = egui::Context::default();
        let (mut scale, mut edit) = (1.0f32, None);
        let mut rect = egui::Rect::NOTHING;
        let mut frame = |events: Vec<egui::Event>, scale: &mut f32| {
            let input = egui::RawInput { events, screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))), ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                egui::Window::new("t").default_pos([200.0, 200.0]).show(ui.ctx(), |ui| {
                    let r = ui.horizontal(|ui| {
                        if let Some(v) = scale_control(ui, *scale, &mut edit) {
                            *scale = v;
                        }
                    });
                    rect = r.response.rect;
                });
            });
            (rect, edit)
        };
        let press = |p, pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        for _ in 0..3 {
            frame(vec![], &mut scale);
        }
        let (r, _) = frame(vec![], &mut scale);
        let y = r.center().y;
        let p0 = Pos2::new(r.min.x + 60.0, y);
        frame(vec![egui::Event::PointerMoved(p0)], &mut scale);
        frame(vec![press(p0, true)], &mut scale);
        let mut last = None;
        for i in 1..=10 {
            let (rr, e) = frame(vec![egui::Event::PointerMoved(p0 + Vec2::new(i as f32 * 4.0, 0.0))], &mut scale);
            assert_eq!(scale, 1.0, "cambió antes de soltar");
            assert_eq!(rr.min, r.min, "la barra se movió");
            assert!(e >= last, "el valor debe seguir al ratón: {e:?} < {last:?}");
            last = e;
        }
        let want = last.expect("sin valor");
        frame(vec![press(p0 + Vec2::new(40.0, 0.0), false)], &mut scale);
        frame(vec![], &mut scale);
        assert_eq!(scale, want);
        assert!((scale - 1.0).abs() > 0.01);
    }

    #[test]
    fn dark_names_are_readable() {
        for c in [[0, 0, 0], [0, 0, 255], [90, 0, 0]] {
            let k = readable(c);
            assert!(0.299 * k.r() as f32 + 0.587 * k.g() as f32 + 0.114 * k.b() as f32 > 110.0);
        }
        assert_eq!(readable([255, 255, 0]), Color32::from_rgb(255, 255, 0));
    }

    #[test]
    fn split_never_panics() {
        assert_eq!(clamp_split(50.0, 100.0, 100.0, 80.0), Some(20.0));
        assert_eq!(clamp_split(-50.0, 100.0, 100.0, 80.0), Some(-20.0));
        assert_eq!(clamp_split(10.0, 60.0, 60.0, 80.0), None);
    }

    #[test]
    fn undo_redo() {
        let mut c = Config::default();
        if c.scenes.is_empty() {
            c.scenes.push(Scene { id: 1, name: "A".into(), items: vec![] });
        }
        c.active_scene = c.scenes[0].id;
        let mut u = Undo::default();
        u.commit(&c);
        assert!(!u.step(&mut c, false));
        c.scenes[0].name = "B".into();
        u.commit(&c);
        c.scenes[0].name = "C".into(); // sin cerrar aún: deshacer lo cierra antes
        assert!(u.step(&mut c, false));
        assert_eq!(c.scenes[0].name, "B");
        assert!(u.step(&mut c, false));
        assert_ne!(c.scenes[0].name, "B");
        assert!(!u.step(&mut c, false));
        assert!(u.step(&mut c, true) && u.step(&mut c, true));
        assert_eq!(c.scenes[0].name, "C");
        assert!(!u.step(&mut c, true));
        // borrar la escena activa y deshacer: la activa siempre existe
        c.scenes.push(Scene { id: 77, name: "N".into(), items: vec![] });
        c.active_scene = 77;
        assert!(u.step(&mut c, false));
        assert!(c.scenes.iter().any(|s| s.id == c.active_scene));
    }
}
