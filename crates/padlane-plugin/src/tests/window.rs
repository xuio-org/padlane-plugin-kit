//! The controls of a window without a window: egui gets the mouse from the test.
use crate::core::Core;
use crate::model::*;
use crate::window::{self, egui, Hands};
use crate::{Reason, Setup};
use egui::{Event, PointerButton, Pos2};
use std::sync::Arc;

/// Draws one control again and again, and says where it is.
struct Panel {
    ctx: egui::Context,
    hands: Arc<Hands>,
    draw: Box<dyn FnMut(&mut egui::Ui) -> egui::Response>,
    place: egui::Rect,
}

impl Panel {
    fn new(core: &Arc<Core>, draw: impl FnMut(&mut egui::Ui) -> egui::Response + 'static) -> Panel {
        let hands = Hands::new(core.clone(), || None, || ());
        let mut panel = Panel { ctx: egui::Context::default(), hands, draw: Box::new(draw), place: egui::Rect::NOTHING };
        panel.show(vec![]);
        panel.show(vec![]);
        panel
    }

    fn show(&mut self, events: Vec<Event>) {
        let input = egui::RawInput { events, ..Default::default() };
        let _ = self.ctx.clone().run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                self.hands.give_to(ui);
                self.place = (self.draw)(ui).rect;
                self.hands.look_at_mouse(ctx);
            });
        });
    }

    /// A place in the control, from 0 (left) to 1 (right).
    fn at(&self, x: f32) -> Pos2 {
        egui::pos2(self.place.left() + x * self.place.width(), self.place.center().y)
    }
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }
}

fn setup() -> Setup {
    let value = |t: Type| t.value().automate();
    let manifest = Manifest::new("org.example.panel", "Panel", "0.1.0", Class::Effect)
        .value("cutoff", value(Type::number(20.0, 20000.0).unit("Hz").log()).default(200.0))
        .value("steps", value(Type::int(0, 7)))
        .value("on", value(Type::Bool))
        .value("rate", value(Type::choice(["1/4", "1/8", "1/16"])))
        .trigger("roll", Press::new())
        .hold("fill", Press::new());
    let core = Core::new(manifest).unwrap();
    Setup { sample_rate: 48000.0, max_block: 512, offline: false, reason: Reason::First, core }
}

#[test]
fn a_trigger_fires_once_when_it_is_pressed() {
    let setup = setup();
    let (store, roll) = (&setup.core.store, setup.trigger("roll"));
    let id = roll.id;
    let mut panel = Panel::new(&setup.core, move |ui| window::button(ui, &roll, "Roll"));
    let at = panel.at(0.5);
    panel.show(vec![Event::PointerMoved(at), button(at, true)]);
    assert_eq!(store.take_triggers(id), 1, "at once, not when it is let go");
    panel.show(vec![]);
    panel.show(vec![button(at, false)]);
    panel.show(vec![]);
    assert_eq!(store.take_triggers(id), 0);
    panel.show(vec![button(at, true), button(at, false)]);
    panel.show(vec![]);
    assert_eq!(store.take_triggers(id), 1, "down and up between two pictures");
}

#[test]
fn a_hold_is_on_as_long_as_it_is_pressed() {
    let setup = setup();
    let (store, fill) = (&setup.core.store, setup.hold("fill"));
    let id = fill.id;
    let mut panel = Panel::new(&setup.core, move |ui| window::hold(ui, &fill, "Fill"));
    let at = panel.at(0.5);
    panel.show(vec![Event::PointerMoved(at), button(at, true)]);
    panel.show(vec![Event::PointerMoved(at + egui::vec2(300.0, 90.0))]);
    assert!(store.is_on(id), "also when the mouse leaves the button");
    panel.show(vec![button(at + egui::vec2(300.0, 90.0), false)]);
    assert!(!store.is_on(id));
    assert_eq!(store.take_presses(id), 1);
    panel.show(vec![button(at, true), button(at, false)]);
    assert!(!store.is_on(id));
    assert_eq!(store.take_presses(id), 1, "the sound hears of a tap between two pictures");
}

#[test]
fn a_drag_is_one_movement() {
    let setup = setup();
    let (store, cutoff) = (&setup.core.store, setup.number("cutoff"));
    let mut panel = Panel::new(&setup.core, move |ui| {
        ui.spacing_mut().slider_width = 200.0;
        window::slider(ui, &cutoff, "")
    });
    let left = panel.place.left();
    let y = panel.place.center().y;
    let at = |x: f32| egui::pos2(left + x, y);
    panel.show(vec![Event::PointerMoved(at(100.0)), button(at(100.0), true)]);
    let middle = store.get(store.id("cutoff").unwrap());
    assert!((500.0..800.0).contains(&middle), "the middle between 20 and 20000 is about 632: {middle}");
    panel.show(vec![Event::PointerMoved(at(150.0))]);
    panel.show(vec![Event::PointerMoved(at(190.0))]);
    assert_eq!(store.open_gestures().len(), 1);
    panel.show(vec![button(at(190.0), false)]);
    assert!(store.open_gestures().is_empty());
    let edits: Vec<_> = store.take_live_edits().iter().map(|e| e.edit).collect();
    assert!(matches!(edits[..], [Edit::Begin, Edit::Change(_), Edit::Change(_), Edit::Change(_), Edit::End]), "{edits:?}");
}

#[test]
fn a_click_and_a_control_of_its_own() {
    let setup = setup();
    let store = &setup.core.store;
    let on = setup.switch("on");
    let mut panel = Panel::new(&setup.core, move |ui| window::switch(ui, &on, "On"));
    let at = panel.at(0.5);
    panel.show(vec![Event::PointerMoved(at), button(at, true)]);
    panel.show(vec![button(at, false)]);
    assert_eq!(store.value(store.id("on").unwrap()), Value::Bool(true));
    let edits: Vec<_> = store.take_live_edits().iter().map(|e| e.edit).collect();
    assert_eq!(edits, [Edit::Begin, Edit::Change(1.0), Edit::End]);

    // A painted control may offer anything; the manifest decides.
    let (steps, rate) = (setup.number("steps"), setup.choice("rate"));
    let mut panel = Panel::new(&setup.core, move |ui| {
        let response = ui.allocate_response(egui::vec2(50.0, 20.0), egui::Sense::click());
        if response.clicked() {
            window::change(&response, &steps, 99.0);
            window::change(&response, &rate, 2.0);
        }
        response
    });
    let at = panel.at(0.5);
    panel.show(vec![Event::PointerMoved(at), button(at, true)]);
    panel.show(vec![button(at, false)]);
    let now = |name: &str| store.value(store.id(name).unwrap());
    assert_eq!((now("steps"), now("rate")), (Value::Int(7), Value::Text("1/16".into())));
    assert!(store.open_gestures().is_empty());
}
