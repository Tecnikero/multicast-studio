//! Estado compartido entre la interfaz y el hilo del compositor.

use crate::config::Config;
use eframe::wgpu;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct TransitionState {
    pub from: u64,
    pub to: u64,
    pub start: Instant,
    pub dur: Duration,
    /// Stinger en reproducción: (frames, terminado, punto de cambio de escena).
    pub stinger: Option<(Arc<crate::sources::Feed>, Arc<std::sync::atomic::AtomicBool>, Duration)>,
}

pub struct Shared {
    pub cfg: Config,
    pub transition: Option<TransitionState>,
}

pub type SharedRef = Arc<Mutex<Shared>>;

/// Textura de programa publicada por el compositor para la vista previa.
#[derive(Default)]
pub struct Preview {
    pub generation: u64,
    pub view: Option<wgpu::TextureView>,
    pub size: (u32, u32),
}

#[derive(Default, Clone, Copy, Debug)]
pub struct CompStats {
    pub render_ms: f32,
    pub fps: f32,
    pub frames: u64,
}
