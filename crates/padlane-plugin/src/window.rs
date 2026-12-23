//! The window of a plugin, drawn with [`egui`].
//!
//! It runs on Live's main thread and never on the audio thread. Return your own from
//! [`Plugin::window`](crate::Plugin::window):
//!
//! ```ignore
//! fn window(setup: &Setup) -> Window {
//!     let (depth, roll) = (setup.number("depth"), setup.trigger("roll"));
//!     Window::new([300.0, 120.0], move |ui| {
//!         window::slider(ui, &depth, "Depth");
//!         window::button(ui, &roll, "Roll");
//!     })
//! }
//! ```
//!
//! The controls here change values so that Live records them and can undo them. It doesn't record a press of
//! [`button`] or [`hold`]. Everything else is plain [`egui`]: paint what you like, and give the values that it changes
//! to [`change`]. The handles read them (`depth.get()`). Don't use `set` of a handle here: that is a change by the
//! plugin itself, so `Control::changed` isn't called, and a drag would be many steps to undo.
use crate::bins::Bins;
use crate::core::Core;
use crate::handles::{Choice, Hold, Number, Plain, Switch, Trigger};
use padlane_model::{Gesture, Id, Type, Value};
pub use padlane_plugin_ui::egui;
use std::collections::BTreeMap;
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
    /// A window of this size (width, height) in points. `draw` runs up to 30 times a second and whenever the mouse
    /// moves, so it only shows and doesn't calculate for long. If it panics, the window stops; the sound goes on.
    pub fn new(size: [f32; 2], draw: impl FnMut(&mut egui::Ui) + Send + 'static) -> Window {
        Window { size, smallest: size, largest: size, draw: Box::new(draw) }
    }

    /// Lets people pull the window to another size within these limits.
    pub fn resizable(self, smallest: [f32; 2], largest: [f32; 2]) -> Window {
        Window { smallest, largest, ..self }
    }

    /// The small window of a plugin that has none of its own: its name and the connection to Padlane.
    pub fn standard() -> Window {
        let draw = |ui: &mut egui::Ui| {
            let Some(hands) = Hands::of(ui.ctx()) else { return };
            let manifest = hands.core.store.manifest();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(&manifest.name);
                ui.weak(&manifest.version);
            });
            ui.add_space(6.0);
            connection(ui);
        };
        Window::new([320.0, 120.0], draw).resizable([320.0, 120.0], [640.0, 240.0])
    }
}

/// The connection to Padlane in a line, with the reason below it if somebody has to do something.
pub fn connection(ui: &mut egui::Ui) {
    let Some(now) = Hands::of(ui.ctx()).and_then(|h| (h.connection)()) else { return };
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

/// A slider for a `number` or `int`, with the limits, steps and unit of the manifest.
pub fn slider(ui: &mut egui::Ui, value: &Number, text: &str) -> egui::Response {
    let (store, id) = (&value.core.store, value.id);
    let Some(Type::Number(range) | Type::Int(range)) = value.core.value_type(id) else { unreachable!("a number has a range") };
    let mut now = value.get();
    let limits = range.min.unwrap_or(0.0)..=range.max.unwrap_or(1.0);
    let slider = egui::Slider::new(&mut now, limits)
        .logarithmic(range.log)
        .text(text)
        .custom_formatter(|v, _| store.to_text(id, v))
        .custom_parser(|typed| store.from_text(id, typed));
    let response = ui.add(slider);
    if response.changed() {
        change(&response, value, now);
    }
    response
}

/// A box to tick for a `bool`.
pub fn switch(ui: &mut egui::Ui, value: &Switch, text: &str) -> egui::Response {
    let mut on = value.is_on();
    let response = ui.checkbox(&mut on, text);
    if response.changed() {
        change(&response, value, f64::from(on));
    }
    response
}

/// A list to pick from for a `choice`.
pub fn choice(ui: &mut egui::Ui, value: &Choice, text: &str) -> egui::Response {
    let Some(Type::Choice { options }) = value.core.value_type(value.id) else { unreachable!("a choice has options") };
    let (now, mut new) = (value.index(), value.index());
    let list = egui::ComboBox::from_label(text).selected_text(&options[now]).show_ui(ui, |ui| {
        for (i, option) in options.iter().enumerate() {
            ui.selectable_value(&mut new, i, option);
        }
    });
    if new != now {
        change(&list.response, value, new as f64);
    }
    list.response
}

/// A button for a trigger. It acts when it is pressed, not when it is let go.
pub fn button(ui: &mut egui::Ui, trigger: &Trigger, text: &str) -> egui::Response {
    let response = ui.button(text);
    if pressed(&response) {
        trigger.press();
    }
    response
}

/// A button for a hold: on as long as it is pressed, and off when the window closes.
pub fn hold(ui: &mut egui::Ui, hold: &Hold, text: &str) -> egui::Response {
    let response = ui.add(egui::Button::new(text).selected(hold.is_on()));
    if pressed(&response) {
        if let Some(hands) = Hands::of(&response.ctx) {
            hands.busy_with(hold.id);
            let _ = hold.core.store.hold(hold.id, &hands.name, true); // fails only for what isn't a hold
        }
    }
    response
}

/// A stream of the type `bins` as a line across the whole width: a spectrum or an oscilloscope.
pub fn bins(ui: &mut egui::Ui, bins: &Bins, height: f32) -> egui::Response {
    let (area, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::hover());
    ui.painter().rect_filled(area, 3.0, ui.visuals().extreme_bg_color);
    let points = bins.latest().unwrap_or_default();
    let step = area.width() / points.len().max(2).saturating_sub(1) as f32;
    let place = |(i, v): (usize, &u8)| egui::pos2(area.left() + i as f32 * step, area.bottom() - *v as f32 / 255.0 * height);
    let line = points.iter().enumerate().map(place).collect();
    ui.painter().add(egui::Shape::line(line, egui::Stroke::new(1.5, ui.visuals().selection.bg_fill)));
    response
}

/// Was the mouse button pressed on it just now? Also if it is up again already.
fn pressed(response: &egui::Response) -> bool {
    response.ctx.input(|i| i.pointer.primary_pressed()) && (response.is_pointer_button_down_on() || response.clicked())
}

/// For controls that you paint yourself: somebody moved `response` and `value` should be `new` now. A switch is 0 or
/// 1, a choice its index. Call it only when something changed. As long as the mouse button is down, all changes are
/// one movement for Live, which it undoes in one step.
pub fn change(response: &egui::Response, value: &impl Plain, new: f64) {
    let Some(hands) = Hands::of(&response.ctx) else { return };
    let (core, id) = (&hands.core, value.id());
    let new = match core.value_type(id) {
        Some(Type::Bool) => Value::Bool(new != 0.0),
        Some(Type::Int(_)) => Value::Int(new.round() as i64),
        Some(Type::Choice { options }) => Value::Text(options[(new.max(0.0) as usize).min(options.len() - 1)].clone()),
        _ => Value::Number(new),
    };
    let drags = response.ctx.input(|i| i.pointer.any_down());
    let gesture = if drags { Gesture::Change } else { Gesture::Whole };
    match core.store.set_many(&BTreeMap::from([(core.store.name(id).to_string(), new)]), gesture) {
        Ok(_) if drags => hands.busy_with(id),
        Ok(_) => {}
        Err(e) => core.log(true, format!("The window can't change {}: {e}", core.store.name(id))),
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
    /// The values that somebody drags and the holds that somebody presses.
    busy: Mutex<Vec<Id>>,
}

impl Hands {
    pub fn new(core: Arc<Core>, connection: impl Fn() -> Option<Connection> + Send + Sync + 'static, tell_live: impl Fn() + Send + Sync + 'static) -> Arc<Hands> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let name = format!("window {}", COUNT.fetch_add(1, Relaxed));
        Arc::new(Hands { core, connection: Box::new(connection), tell_live: Box::new(tell_live), name, busy: Mutex::default() })
    }

    /// The hands of the window that this belongs to.
    pub fn of(ctx: &egui::Context) -> Option<Arc<Hands>> {
        ctx.data(|d| d.get_temp(egui::Id::NULL))
    }

    pub fn give_to(self: &Arc<Self>, ui: &egui::Ui) {
        ui.data_mut(|d| d.insert_temp(egui::Id::NULL, self.clone()));
    }

    fn busy_with(&self, id: Id) {
        let mut busy = crate::core::lock(&self.busy);
        if !busy.contains(&id) {
            busy.push(id);
        }
    }

    /// After each picture: if no button is down, nobody drags or holds anything any more.
    pub fn look_at_mouse(&self, ctx: &egui::Context) {
        if !ctx.input(|i| i.pointer.any_down()) {
            self.let_go();
        }
    }

    /// Ends every drag and hold of this window.
    pub fn let_go(&self) {
        let busy = std::mem::take(&mut *crate::core::lock(&self.busy));
        for &id in busy.iter().filter(|id| self.core.store.is_hold(**id)) {
            let _ = self.core.store.hold(id, &self.name, false);
        }
        if !busy.is_empty() {
            self.core.store.end_gestures(&busy);
        }
    }
}
