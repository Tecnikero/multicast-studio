//! Prueba automática (MCS_SELFTEST_DIR=<carpeta>): captura la pantalla 1, emite a dos destinos
//! de archivo (mismo camino `tee` que RTMP), graba, cambia de escena con fundido, hace una captura
//! de la ventana y se cierra. Usa un perfil de configuración temporal.

use crate::app::App;
use crate::config::{Destination, Platform, SourceKind};
use crate::output::Kind;
use eframe::egui;
use std::path::PathBuf;
use std::time::Instant;

pub struct SelfTest {
    dir: PathBuf,
    start: Instant,
    step: u32,
    media: Option<u64>,
    camera: Option<u64>,
    text: Option<u64>,
    obs: bool,
    /// Modo ciclos (MCS_SELFTEST_CYCLES=N): N veces iniciar emisión + grabación, cambiar de escena
    /// varias veces y detener.
    cycles: Option<(u32, u32, Instant)>,
    mem0: u64,
}

impl SelfTest {
    pub fn from_env() -> Option<Self> {
        let dir = PathBuf::from(std::env::var("MCS_SELFTEST_DIR").ok()?);
        std::fs::create_dir_all(&dir).ok()?;
        Some(Self { dir, start: Instant::now(), step: 0, media: None, camera: None, text: None, obs: std::env::var("MCS_SELFTEST_MODE").as_deref() == Ok("obs"), cycles: None, mem0: 0 })
    }

    fn log(&self, msg: impl AsRef<str>) {
        println!("[selftest {:>5.1}s] {}", self.start.elapsed().as_secs_f32(), msg.as_ref());
    }

    /// Devuelve true cuando termina.
    pub fn tick(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        if self.obs {
            return self.tick_obs(app, ctx);
        }
        if std::env::var("MCS_SELFTEST_MODE").as_deref() == Ok("shot") {
            // captura de la ventana a los N s (MCS_SHOT_SECS) en MCS_SELFTEST_DIR/ventana.png
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            let secs: f32 = std::env::var("MCS_SHOT_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(15.0);
            let t = self.start.elapsed().as_secs_f32();
            // MCS_SHOT_ABRIR=distribucion,ajustes,enfoque: una captura más de cada parte
            let parts: Vec<String> = std::env::var("MCS_SHOT_ABRIR").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect();
            let i = (self.step / 2) as usize;
            let secs = secs + i as f32 * 2.0;
            if self.step % 2 == 1 && i < parts.len() && t > secs + 1.0 {
                app.open_for_shot(&parts[i]);
                self.step += 1;
            } else if self.step % 2 == 0 && t > secs {
                let path = self.dir.join(if i == 0 { "ventana.png".to_string() } else { format!("ventana-{}.png", parts[i - 1]) });
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                    let (w, h) = (img.resolution()[0] as u32, img.resolution()[1] as u32);
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    if let Some(buf) = image::RgbaImage::from_raw(w, h, raw) {
                        let _ = buf.save(&path);
                    }
                })));
                self.step += 1;
            } else if self.step % 2 == 1 && t > secs + 2.0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
            return false;
        }
        if std::env::var("MCS_SELFTEST_MODE").as_deref() == Ok("bench") {
            return self.tick_bench(app, ctx);
        }
        if std::env::var("MCS_SELFTEST_MODE").as_deref() == Ok("opciones") {
            return self.tick_options(app, ctx);
        }
        let t = self.start.elapsed().as_secs_f32();
        ctx.request_repaint();
        let out = self.dir.to_string_lossy().replace('\\', "/");
        match self.step {
            0 if t > 2.0 => {
                app.add_item("Pantalla 1".into(), SourceKind::Monitor { index: 1, name: String::new() });
                // fase 2: vídeo de prueba con tono de 440 Hz, cámara y texto
                let media = self.dir.join("prueba_440hz.ts");
                let ok = crate::libav::write_test_clip(&media, 6).map_err(|e| e.to_string());
                self.log(format!("vídeo de prueba generado: {ok:?}"));
                self.media = Some(app.add_item("Vídeo 440 Hz".into(), SourceKind::Media { path: media, looped: true }));
                let cams = crate::sources::list_cameras();
                self.log(format!("cámaras: {cams:?}"));
                if let Some(cam) = cams.iter().find(|c| c.contains("OBS")).or(cams.first()) {
                    self.camera = Some(app.add_item(cam.clone(), SourceKind::Camera { device: cam.clone(), width: 1280, height: 720 }));
                }
                let style = crate::config::TextStyle { text: "MultiCast Studio · fase 2".into(), size: 64.0, ..Default::default() };
                self.text = Some(app.add_item("Texto".into(), SourceKind::Text(style)));
                {
                    let mut s = app_shared(app).lock();
                    s.cfg.settings.record_path = self.dir.clone();
                    if std::env::var("MCS_SELFTEST_ENCODER").as_deref() == Ok("qsv") {
                        s.cfg.settings.encoder = crate::config::Encoder::Qsv;
                    }
                    s.cfg.destinations = ["a", "b"]
                        .iter()
                        .map(|n| {
                            let mut d = Destination::new(Platform::Custom);
                            d.name = format!("Destino {}", n.to_uppercase());
                            d.server = out.clone();
                            d.key = format!("stream_{n}.flv");
                            d.enabled = true;
                            d
                        })
                        .chain(std::iter::once({
                            let mut d = Destination::new(Platform::Custom);
                            d.name = "Apagado".into();
                            d.server = out.clone();
                            d.key = "nunca.flv".into();
                            d
                        }))
                        .collect();
                }
                app.mark_dirty();
                self.log("fuente de pantalla y destinos configurados");
                self.step = 1;
            }
            1 if t > 4.0 => {
                {
                    let mut s = app_shared(app).lock();
                    let place = [(self.media, 40.0, 40.0, 640.0, 360.0), (self.camera, 1240.0, 40.0, 640.0, 360.0)];
                    for (id, x, y, w, h) in place {
                        if let Some(id) = id {
                            crate::app::item_mut(&mut s.cfg, id, |it| {
                                (it.x, it.y, it.w, it.h) = (x, y, w, h);
                            });
                        }
                    }
                    if let Some(id) = self.text {
                        crate::app::item_mut(&mut s.cfg, id, |it| {
                            it.x = 40.0;
                            it.y = 940.0;
                        });
                    }
                }
                for (n, db, e) in app.mixer.debug_levels() {
                    self.log(format!("audio {n}: {db:.1} dBFS {}", e.unwrap_or_default()));
                }
                for (name, info) in app.source_debug() {
                    self.log(format!("fuente {name}: {info}"));
                }
                app.start_output(Kind::Stream);
                app.start_output(Kind::Record);
                self.log("emisión + grabación iniciadas");
                self.step = 2;
            }
            2 if t > 7.0 => {
                let id = {
                    let mut s = app_shared(app).lock();
                    let sc = crate::config::Scene { id: crate::config::new_id(), name: "Escena 2".into(), items: Vec::new() };
                    let id = sc.id;
                    s.cfg.scenes.push(sc);
                    id
                };
                app.switch_scene(id);
                app.add_item("Color".into(), SourceKind::Color { rgba: [200, 40, 80, 255] });
                self.log("cambio a Escena 2 con fundido");
                for (n, db, e) in app.mixer.debug_levels() {
                    self.log(format!("audio {n}: {db:.1} dBFS {}", e.unwrap_or_default()));
                }
                self.log(app.output_debug());
                self.step = 3;
            }
            3 if t > 9.0 => {
                let first = app_shared(app).lock().cfg.scenes[0].id;
                app.switch_scene(first);
                self.step = 4;
            }
            4 if t > 11.0 => {
                let path = self.dir.join("screenshot.png");
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                    let (w, h) = (img.resolution()[0] as u32, img.resolution()[1] as u32);
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    if let Some(buf) = image::RgbaImage::from_raw(w, h, raw) {
                        let _ = buf.save(&path);
                    }
                })));
                self.log("captura de la ventana solicitada");
                self.step = 5;
            }
            5 if t > 13.0 => {
                self.log(format!("memoria del proceso: {} MB", working_set_mb()));
                self.log(app.output_debug());
                for (name, info) in app.source_debug() {
                    self.log(format!("fuente {name}: {info}"));
                }
                for (n, db, e) in app.mixer.debug_levels() {
                    self.log(format!("audio {n}: {db:.1} dBFS {}", e.unwrap_or_default()));
                }
                app.outputs_stop_all();
                self.log("salidas detenidas");
                self.step = 6;
            }
            6 if t > 17.0 => {
                for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                    if let Ok(m) = e.metadata()
                        && m.is_file()
                    {
                        self.log(format!("archivo {} {} bytes", e.file_name().to_string_lossy(), m.len()));
                    }
                }
                for l in app.log_lines().iter().filter(|l| l.contains("rror")).take(10) {
                    self.log(format!("log: {l}"));
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
            _ => {}
        }
        false
    }
}

impl SelfTest {
    fn file_destinations(&self) -> Vec<Destination> {
        let out = self.dir.to_string_lossy().replace('\\', "/");
        ["a", "b"]
            .iter()
            .map(|n| {
                let mut d = Destination::new(Platform::Custom);
                d.name = format!("Destino {}", n.to_uppercase());
                d.server = out.clone();
                d.key = format!("stream_{n}.flv");
                d.enabled = true;
                d
            })
            .collect()
    }

    /// «Grabar siempre que emita» y deshacer el borrado de un vídeo (siempre a archivos).
    fn tick_options(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let t = self.start.elapsed().as_secs_f32();
        let feeds = |app: &App| app.source_debug().iter().filter(|(n, _)| n == "Vídeo de prueba").map(|(_, i)| i.clone()).collect::<Vec<_>>();
        match self.step {
            0 if t > 2.0 => {
                let media = self.dir.join("prueba_440hz.ts");
                let ok = crate::libav::write_test_clip(&media, 6).map_err(|e| e.to_string());
                let t0 = Instant::now();
                self.media = Some(app.add_item("Vídeo de prueba".into(), SourceKind::Media { path: media, looped: true }));
                self.log(format!("vídeo {ok:?}, añadido en {:.1} ms", t0.elapsed().as_secs_f32() * 1000.0));
                let d = self.file_destinations();
                let mut s = app_shared(app).lock();
                s.cfg.settings.record_path = self.dir.clone();
                s.cfg.settings.record_with_stream = true;
                s.cfg.destinations = d;
                self.step = 1;
            }
            1 if t > 5.0 => {
                self.log(format!("vídeo antes: {:?}", feeds(app)));
                app.start_output(Kind::Stream);
                self.log(format!("al emitir: (emite, graba) = {:?}", app.active_outputs()));
                if let Some(id) = self.media {
                    app.remove_item(id);
                }
                self.step = 2;
            }
            2 if t > 7.0 => {
                self.log(format!("vídeo borrado: {:?}", feeds(app)));
                app.undo_step(false);
                self.step = 3;
            }
            3 if t > 10.0 => {
                self.log(format!("vídeo tras deshacer: {:?}", feeds(app)));
                for (n, db, e) in app.mixer.debug_levels() {
                    self.log(format!("audio {n}: {db:.1} dBFS {}", e.unwrap_or_default()));
                }
                app.stop_stream();
                self.step = 4;
            }
            4 if t > 14.0 => {
                self.log(format!("al parar: (emite, graba) = {:?}", app.active_outputs()));
                for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                    if let Ok(m) = e.metadata()
                        && m.is_file()
                    {
                        self.log(format!("archivo {} {} bytes", e.file_name().to_string_lossy(), m.len()));
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
            _ => {}
        }
        false
    }

    fn report(&self, app: &App) {
        for (name, info) in app.source_debug() {
            self.log(format!("fuente {name}: {info}"));
        }
        for (n, db, e) in app.mixer.debug_levels() {
            self.log(format!("audio {n}: {db:.1} dBFS {}", e.unwrap_or_default()));
        }
    }

    /// Prueba de la fase 3: importa la colección real de OBS (solo lectura), emite a archivos.
    fn tick_obs(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        if self.step == 1
            && let Some(n) = std::env::var("MCS_SELFTEST_CYCLES").ok().and_then(|v| v.parse::<u32>().ok())
        {
            let (i, done, t0) = *self.cycles.get_or_insert((0, 0, Instant::now()));
            return self.tick_cycles(app, ctx, n, i, done, t0);
        }
        let mut t = self.start.elapsed().as_secs_f32();
        if self.step >= 1 {
            // tiempo extra en reposo tras importar (para medir consumo)
            t -= std::env::var("MCS_SELFTEST_IDLE").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        }
        if self.step >= 3 {
            // tiempo extra emitiendo (para medir consumo al emitir)
            t -= std::env::var("MCS_SELFTEST_HOLD").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(200)); // sin forzar redibujos: medir como en uso real
        match self.step {
            0 if t > 2.0 => {
                match app.import_obs_for_test() {
                    Ok((msg, warns)) => {
                        self.log(format!("importado: {msg}"));
                        for w in warns {
                            self.log(format!("aviso: {w}"));
                        }
                    }
                    Err(e) => self.log(format!("ERROR importando: {e}")),
                }
                {
                    let mut s = app_shared(app).lock();
                    // seguridad: solo destinos de archivo
                    s.cfg.destinations = self.file_destinations();
                    if let Ok(k) = std::env::var("MCS_SELFTEST_KICK") {
                        s.cfg.chat.kick = k;
                    }
                    s.cfg.settings.record_path = self.dir.clone();
                    match std::env::var("MCS_SELFTEST_ENCODER").as_deref() {
                        Ok("qsv") => s.cfg.settings.encoder = crate::config::Encoder::Qsv,
                        Ok("nvenc") => s.cfg.settings.encoder = crate::config::Encoder::Nvenc,
                        _ => {}
                    }
                    let c = &s.cfg;
                    self.log(format!("lienzo {}x{} {} fps {:?} {} kbps · escenas {:?} · docks {:?} · destinos {:?}", c.settings.width, c.settings.height, c.settings.fps, c.settings.encoder, c.settings.video_bitrate, c.scenes.iter().map(|s| s.name.clone()).collect::<Vec<_>>(), c.casterlabs.all_docks().iter().map(|d| d.title.clone()).collect::<Vec<_>>(), c.destinations.iter().map(|d| d.url()).collect::<Vec<_>>()));
                }
                app.mark_dirty();
                self.step = 1;
            }
            1 if t > 14.0 => {
                self.report(app);
                self.log(format!("memoria app {} MB · webview {}", working_set_mb(), webview_mb()));
                let ok = app_shared(app).lock().cfg.destinations.iter().all(|d| !d.url().contains("://"));
                if ok {
                    app.start_output(Kind::Stream);
                    self.log("emisión (a archivos) iniciada");
                } else {
                    self.log("ERROR: hay un destino de red; no se emite");
                }
                self.step = 2;
            }
            2 if t > 19.0 => {
                // la grabación se une a mitad: comparte el codificador y empieza en un fotograma clave
                app.start_output(Kind::Record);
                self.log("grabación iniciada (codificador compartido)");
                app.open_hotkeys_for_test();
                app.demo_events_for_test();
                // MCS_SELFTEST_SCENE: escena a medir durante MCS_SELFTEST_HOLD (por defecto, una de charla)
                let scene = std::env::var("MCS_SELFTEST_SCENE").unwrap_or_else(|_| "Charlando - Sin cámara".into());
                let ok = app.switch_scene_named(&scene);
                self.log(format!("cambio a «{scene}»: {ok}"));
                self.step = 3;
            }
            3 if t > 23.0 => {
                let path = self.dir.join("screenshot.png");
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                    let (w, h) = (img.resolution()[0] as u32, img.resolution()[1] as u32);
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    if let Some(buf) = image::RgbaImage::from_raw(w, h, raw) {
                        let _ = buf.save(&path);
                    }
                })));
                self.log("captura de la ventana solicitada");
                self.step = 4;
            }
            4 if t > 26.0 => {
                app.close_hotkeys_for_test();
                let ok = app.switch_scene_named("Escritorio");
                self.log(format!("cambio a «Escritorio»: {ok}"));
                // como si se arrastrara: mezclador a la derecha, Casterlabs a la izquierda

                self.step = 5;
            }
            5 if t > 30.0 => {
                let path = self.dir.join("screenshot_compacta.png");
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                    let (w, h) = (img.resolution()[0] as u32, img.resolution()[1] as u32);
                    let raw: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    if let Some(buf) = image::RgbaImage::from_raw(w, h, raw) {
                        let _ = buf.save(&path);
                    }
                })));
                self.report(app);
                self.log(format!("memoria app {} MB · webview {}", working_set_mb(), webview_mb()));
                self.log(app.output_debug());
                app.outputs_stop_all();
                self.log("salidas detenidas");
                self.step = 6;
            }
            6 if t > 34.0 => {
                for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                    if let Ok(m) = e.metadata()
                        && m.is_file()
                    {
                        self.log(format!("archivo {} {} bytes", e.file_name().to_string_lossy(), m.len()));
                    }
                }
                for l in app.log_lines().iter().filter(|l| l.contains("rror")).take(10) {
                    self.log(format!("log: {l}"));
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
            _ => {}
        }
        false
    }
}

/// Procesos de WebView2 hijos de esta app: número y memoria total.
fn webview_mb() -> String {
    let script = format!(
        "$all = Get-CimInstance Win32_Process; $ids = @({pid}); $found = $true; while ($found) {{ $found = $false; foreach ($p in $all) {{ if ($ids -contains $p.ParentProcessId -and -not ($ids -contains $p.ProcessId)) {{ $ids += $p.ProcessId; $found = $true }} }} }}; $w = $all | Where-Object {{ $ids -contains $_.ProcessId -and $_.Name -like 'msedgewebview2*' }}; \"$($w.Count) procesos, $([math]::Round((($w | Measure-Object WorkingSetSize -Sum).Sum)/1MB)) MB\"",
        pid = std::process::id()
    );
    std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

impl SelfTest {
    fn tick_cycles(&mut self, app: &mut App, ctx: &egui::Context, n: u32, i: u32, phase: u32, t0: Instant) -> bool {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let t = t0.elapsed().as_secs_f32();
        let next = |s: &mut Self, ph: u32| s.cycles = Some((i, ph, t0));
        if i == n {
            if t > 4.0 {
                let (mut mkv, mut flv, mut empty) = (0, 0, 0);
                for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    let len = e.metadata().map(|m| m.len()).unwrap_or(0);
                    mkv += name.ends_with(".mkv") as u32;
                    flv += name.ends_with(".flv") as u32;
                    empty += (len == 0) as u32;
                }
                self.log(format!("ciclos {n}: grabaciones {mkv} · archivos de emisión {flv} · vacíos {empty}"));
                self.log(format!("memoria: al empezar {} MB, al terminar {} MB", self.mem0, working_set_mb()));
                for l in app.log_lines().iter().filter(|l| l.contains("rror") || l.contains("inesperad")).take(10) {
                    self.log(format!("log: {l}"));
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
            return false;
        }
        match phase {
            0 => {
                if i == 0 {
                    self.mem0 = working_set_mb();
                }
                {
                    let mut s = app_shared(app).lock();
                    let mut d = self.file_destinations();
                    for x in &mut d {
                        x.key = x.key.replace(".flv", &format!("_{i:02}.flv"));
                    }
                    s.cfg.destinations = d;
                }
                app.start_output(Kind::Stream);
                app.start_output(Kind::Record);
                next(self, 1);
            }
            1..=4 if t > 1.5 + phase as f32 * 0.6 => {
                let scene = if phase % 2 == 1 { "Escritorio" } else { "Charlando - Sin cámara" };
                if !app.switch_scene_named(scene) {
                    self.log(format!("ciclo {i}: no existe la escena «{scene}»"));
                }
                next(self, phase + 1);
            }
            5 if t > 5.0 => {
                app.outputs_stop_all();
                next(self, 6);
            }
            6 if t > 7.5 => {
                self.log(format!("ciclo {} de {n} hecho · {}", i + 1, app.output_debug().chars().take(120).collect::<String>()));
                self.cycles = Some((i + 1, 0, Instant::now()));
            }
            _ => {}
        }
        false
    }
}

impl SelfTest {
    /// Prueba de consumo (MCS_SELFTEST_MODE=bench): pantalla 1 en reposo 20 s, luego emisión a un
    /// archivo + grabación 30 s. El consumo se mide desde fuera (marcas «FASE» en la salida).
    fn tick_bench(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let t = self.start.elapsed().as_secs_f32();
        let secs = |k: &str, d: f32| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let (idle, live) = (secs("MCS_BENCH_IDLE", 20.0), secs("MCS_BENCH_LIVE", 30.0));
        match self.step {
            0 if t > 2.0 => {
                app.add_item("Pantalla 1".into(), SourceKind::Monitor { index: 1, name: String::new() });
                {
                    let mut s = app_shared(app).lock();
                    s.cfg.settings.record_path = self.dir.clone();
                    let mut d = self.file_destinations();
                    d.truncate(1);
                    s.cfg.destinations = d;
                }
                app.mark_dirty();
                self.log(format!("diagnóstico: {:?}", crate::diag::start()));
                self.log("FASE reposo");
                self.step = 1;
            }
            1 if t > 2.0 + idle => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                self.log("FASE minimizada");
                // minimizada, egui no llama a la interfaz: restaurar desde otro hilo
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(15));
                    let h = crate::compositor::MAIN_HWND.load(std::sync::atomic::Ordering::Relaxed);
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(windows::Win32::Foundation::HWND(h as *mut _), windows::Win32::UI::WindowsAndMessaging::SW_RESTORE);
                    }
                });
                self.step = 2;
            }
            2 if t > 17.5 + idle => {
                app.start_output(Kind::Stream);
                app.start_output(Kind::Record);
                self.log("FASE directo");
                self.step = 3;
            }
            3 if t > 17.0 + idle + live => {
                self.log(app.output_debug());
                app.outputs_stop_all();
                self.log("FASE fin");
                self.log(format!("diagnóstico guardado: {:?}", crate::diag::stop()));
                self.step = 4;
            }
            4 if t > 20.0 + idle + live => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
            _ => {}
        }
        false
    }
}

fn app_shared(app: &App) -> &crate::state::SharedRef {
    app.shared_ref()
}

fn working_set_mb() -> u64 {
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &format!("(Get-Process -Id {}).WorkingSet64", std::process::id())])
        .output();
    out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()).unwrap_or(0) / 1_048_576
}
