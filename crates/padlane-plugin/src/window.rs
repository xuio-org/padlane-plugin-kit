//! The window of a plugin, drawn with [`egui`].
//!
//! It runs on Live's main thread and never on the audio thread. Handles read the values.
use crate::core::Core;
use padlane_model::Id;
pub use padlane_plugin_ui::egui;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub(crate) type Draw = Box<dyn FnMut(&mut egui::Ui) + Send>;

/// How large the window is and what is in it.
pub struct Window {
    pub(crate) size: [f32; 2],
    pub(crate) smallest: [f32; 2],
    pub(crate) largest: [f32; 2],
    pub(crate) draw: Draw,
}

impl Window {
    /// The small window of a plugin that has none of its own: its name and the connection to Padlane.
    pub fn standard() -> Window {
        let draw = |ui: &mut egui::Ui| {
            let Some(hands) = Hands::of(ui) else { return };
            let manifest = hands.core.store.manifest();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(&manifest.name);
                ui.weak(&manifest.version);
            });
            ui.add_space(6.0);
            connection(ui);
        };
        let (size, largest) = ([320.0, 120.0], [640.0, 240.0]);
        Window { size, smallest: size, largest, draw: Box::new(draw) }
    }
}

/// The connection to Padlane in a line, with the reason below it if somebody has to do something.
pub fn connection(ui: &mut egui::Ui) {
    let Some(now) = Hands::of(ui).and_then(|h| (h.connection)()) else { return };
    ui.horizontal(|ui| {
        let (place, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        let colour = if now.good { egui::Color32::from_rgb(52, 168, 83) } else { egui::Color32::from_rgb(230, 145, 30) };
        ui.painter().circle_filled(place.center(), 4.5, colour);
        ui.label(now.what);
    });
    if !now.why.is_empty() {
        ui.weak(now.why);
    }
}

/// The connection to Padlane in words.
pub(crate) struct Connection {
    pub good: bool,
    pub what: &'static str,
    pub why: String,
}

/// What one window holds and moves at the moment, so that nothing stays pressed when it closes.
pub(crate) struct Hands {
    pub core: Arc<Core>,
    connection: Box<dyn Fn() -> Option<Connection> + Send + Sync>,
    /// Passes the changes on to Live.
    pub tell_live: Box<dyn Fn() + Send + Sync>,
    /// Under this name the window presses holds.
    pub name: String,
    /// The values that somebody is dragging.
    pub moving: Mutex<Vec<Id>>,
}

impl Hands {
    pub fn new(core: Arc<Core>, connection: impl Fn() -> Option<Connection> + Send + Sync + 'static, tell_live: impl Fn() + Send + Sync + 'static) -> Arc<Hands> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let name = format!("window {}", COUNT.fetch_add(1, Relaxed));
        Arc::new(Hands { core, connection: Box::new(connection), tell_live: Box::new(tell_live), name, moving: Mutex::default() })
    }

    /// The hands of the window that `ui` belongs to.
    pub fn of(ui: &egui::Ui) -> Option<Arc<Hands>> {
        ui.data(|d| d.get_temp(egui::Id::NULL))
    }

    pub fn give_to(self: &Arc<Self>, ui: &egui::Ui) {
        ui.data_mut(|d| d.insert_temp(egui::Id::NULL, self.clone()));
    }

    pub fn let_go(&self) {
        for &hold in &self.core.holds {
            let _ = self.core.store.hold(hold, &self.name, false);
        }
        let moving = std::mem::take(&mut *crate::core::lock(&self.moving));
        self.core.store.end_gestures(&moving);
        (self.tell_live)();
    }
}
