//! Docks web integrados (chat y actividad de Casterlabs, o cualquier página): WebView2 como
//! ventanas hijas de la ventana principal, colocadas donde egui reserva su hueco
//! (`egui::EmbeddedView`). Cuando un menú o diálogo de egui pasa por encima, el dock se oculta
//! para no taparlo.

use eframe::egui;
use std::path::PathBuf;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{Rect, WebContext, WebView, WebViewBuilder};

struct View {
    url: String,
    id: egui::Id,
    wv: WebView,
    shown: bool,
}

pub struct Docks {
    host: Option<eframe::EmbeddedViews>,
    ctx: WebContext,
    views: Vec<View>,
    pub error: Option<String>,
}

fn data_dir() -> PathBuf {
    crate::config::Config::path().parent().map(|p| p.join("webview-docks")).unwrap_or_else(|| PathBuf::from("webview-docks"))
}

impl Docks {
    pub fn new(host: Option<eframe::EmbeddedViews>) -> Self {
        Self { host, ctx: WebContext::new(Some(data_dir())), views: Vec::new(), error: None }
    }

    pub fn id_for(url: &str) -> egui::Id {
        egui::Id::unique(("dock", url))
    }

    /// Reserva `rect` de `ui` para el dock de `url`, creándolo la primera vez.
    pub fn show(&mut self, ui: &egui::Ui, rect: egui::Rect, url: &str) {
        let id = Self::id_for(url);
        if !self.views.iter().any(|v| v.url == url) {
            let Some(host) = &self.host else {
                self.error = Some("Esta ventana no admite vistas web".into());
                return;
            };
            let built = WebViewBuilder::new_with_web_context(&mut self.ctx)
                .with_url(crate::browser::to_url(url))
                .with_bounds(Rect { position: PhysicalPosition::new(-10000, -10000).into(), size: PhysicalSize::new(10u32, 10u32).into() })
                .with_visible(false)
                .with_autoplay(true)
                .with_devtools(false)
                .with_background_color((24, 24, 30, 255))
                .build_as_child(host);
            match built {
                Ok(wv) => {
                    self.error = None;
                    self.views.push(View { url: url.to_string(), id, wv, shown: false });
                }
                Err(e) => {
                    self.error = Some(format!("No se pudo crear el dock: {e} (¿falta el runtime de WebView2?)"));
                    return;
                }
            }
        }
        egui::EmbeddedView::new(id).above().show_in(ui, rect);
    }

    /// Cierra los docks que ya no están configurados.
    pub fn retain(&mut self, urls: &[String]) {
        self.views.retain(|v| urls.contains(&v.url));
    }

    pub fn reload(&self, url: &str) {
        if let Some(v) = self.views.iter().find(|v| v.url == url) {
            let _ = v.wv.reload();
        }
    }

    /// Coloca cada dock donde egui lo dejó en esta pasada (o lo oculta).
    pub fn place(&mut self, out: &egui::FullOutput, ppp: f32) {
        for v in &mut self.views {
            let place = out.platform_output.embedded_views.iter().find(|e| e.id == v.id);
            let target = place.filter(|p| p.egui_paint_areas.is_empty() && p.visible.width() >= 8.0 && p.visible.height() >= 8.0).map(|p| p.visible);
            match target {
                Some(r) => {
                    let x = (r.min.x * ppp).round() as i32;
                    let y = (r.min.y * ppp).round() as i32;
                    let w = (r.width() * ppp).round().max(1.0) as u32;
                    let h = (r.height() * ppp).round().max(1.0) as u32;
                    let _ = v.wv.set_bounds(Rect { position: PhysicalPosition::new(x, y).into(), size: PhysicalSize::new(w, h).into() });
                    if !v.shown {
                        let _ = v.wv.set_visible(true);
                        v.shown = true;
                    }
                }
                None => {
                    if v.shown {
                        let _ = v.wv.set_visible(false);
                        v.shown = false;
                    }
                }
            }
        }
    }
}
