//! PATCH: a panic in the application's update or in the window's own frame and event
//! code stops the editor instead of the process.
//!
//! [`frame`] and [`event`] are what the window's `WindowHandler` runs. They call the window's
//! frame and event code in `catch_unwind`. After a panic that code never runs again; the window
//! shows [`STOPPED_TEXT`] until it is closed. A reopened window is a new `EguiWindow`, so it
//! starts from scratch. While nothing panics they add one flag test per call and change nothing.

use std::panic::{catch_unwind, AssertUnwindSafe};

/// The only text a stopped window shows.
pub(crate) const STOPPED_TEXT: &str =
    "The editor stopped after an error. Close and reopen the window.";

/// Whether the window's own code may run, and whether the line has to be painted.
#[derive(Debug, Default)]
pub(crate) struct StopGuard {
    stopped: bool,
    line_due: bool,
    line_failed: bool,
}

/// What [`frame`] and [`event`] need from the window; `W` is the platform window.
pub(crate) trait Stoppable<W> {
    type Event;
    type Status;

    fn stop_guard(&mut self) -> &mut StopGuard;
    /// The normal frame (runs the application's update).
    fn run_frame(&mut self, window: &mut W);
    /// The normal event handler.
    fn run_event(&mut self, window: &mut W, event: Self::Event) -> Self::Status;
    /// An event of a stopped window: follows the window's size, takes no input.
    fn stopped_event(&mut self, event: Self::Event) -> Self::Status;
    /// The result of an event whose handler panicked.
    fn panicked_status() -> Self::Status;
    /// Paints the line without touching the application or its egui context.
    fn paint_line(&mut self, window: &mut W);
    /// Painting the line panicked: it is not tried again.
    fn line_failed(&mut self, window: &mut W);
}

/// Runs `f`; `None` if it panicked (the panic hook has reported the message by then).
fn catch<R>(f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => Some(result),
        Err(payload) => {
            // The payload is an arbitrary value whose own drop may panic as well.
            if let Err(second) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
                std::mem::forget(second);
            }
            None
        }
    }
}

fn stop(guard: &mut StopGuard) {
    log::error!("the editor panicked; its window is stopped");
    guard.stopped = true;
    guard.line_due = true;
}

pub(crate) fn frame<W, T: Stoppable<W>>(this: &mut T, window: &mut W) {
    if !this.stop_guard().stopped {
        if catch(|| this.run_frame(window)).is_some() {
            return;
        }
        stop(this.stop_guard());
    }
    let guard = this.stop_guard();
    if guard.line_failed || !std::mem::take(&mut guard.line_due) {
        return;
    }
    if catch(|| this.paint_line(window)).is_none() {
        this.stop_guard().line_failed = true;
        catch(|| this.line_failed(window));
    }
}

pub(crate) fn event<W, T: Stoppable<W>>(
    this: &mut T,
    window: &mut W,
    event: T::Event,
) -> T::Status {
    if this.stop_guard().stopped {
        // Any event repaints the line once (a resize needs it, the others are cheap).
        this.stop_guard().line_due = true;
        return catch(|| this.stopped_event(event)).unwrap_or_else(T::panicked_status);
    }
    match catch(|| this.run_event(window, event)) {
        Some(status) => status,
        None => {
            stop(this.stop_guard());
            T::panicked_status()
        }
    }
}

/// One egui pass with only the line. The context is new each time, so the output carries the
/// whole font texture and depends on nothing the application left behind.
pub(crate) fn line_pass(
    size: egui::Vec2,
    pixels_per_point: f32,
) -> (egui::Context, egui::FullOutput) {
    let ctx = egui::Context::default();
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(pixels_per_point);
    let output = ctx.run(input, |ctx| {
        let frame = egui::Frame::new()
            .fill(egui::Color32::from_gray(27))
            .inner_margin(16.0);
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            ui.centered_and_justified(|ui| {
                let text = egui::RichText::new(STOPPED_TEXT)
                    .size(16.0)
                    .color(egui::Color32::from_gray(220));
                ui.add(egui::Label::new(text).wrap().selectable(false));
            });
        });
    });
    (ctx, output)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window without a platform: counts the calls and panics where it is told to.
    #[derive(Default)]
    struct Fake {
        guard: StopGuard,
        panic_in: &'static str,
        updates: u32,
        events: u32,
        stopped_events: u32,
        lines: u32,
        failed: u32,
    }

    impl Stoppable<()> for Fake {
        type Event = u32;
        type Status = Option<u32>;

        fn stop_guard(&mut self) -> &mut StopGuard {
            &mut self.guard
        }
        fn run_frame(&mut self, _: &mut ()) {
            self.updates += 1;
            assert!(self.panic_in != "frame", "test: update");
        }
        fn run_event(&mut self, _: &mut (), event: u32) -> Option<u32> {
            self.events += 1;
            assert!(self.panic_in != "event", "test: event");
            Some(event)
        }
        fn stopped_event(&mut self, _: u32) -> Option<u32> {
            self.stopped_events += 1;
            None
        }
        fn panicked_status() -> Option<u32> {
            None
        }
        fn paint_line(&mut self, _: &mut ()) {
            self.lines += 1;
            assert!(self.failed == 0 && self.panic_in != "event", "test: line");
        }
        fn line_failed(&mut self, _: &mut ()) {
            self.failed += 1;
            panic!("test: line_failed");
        }
    }

    #[test]
    fn without_a_panic_every_call_passes_through() {
        let mut w = Fake::default();
        for n in 1..=3 {
            frame(&mut w, &mut ());
            assert_eq!(event(&mut w, &mut (), n), Some(n));
        }
        assert_eq!(
            (w.updates, w.events, w.stopped_events, w.lines),
            (3, 3, 0, 0)
        );
    }

    #[test]
    fn a_panic_in_the_update_stops_it_and_shows_the_line() {
        let mut w = Fake {
            panic_in: "frame",
            ..Default::default()
        };
        // The line comes in the frame that panicked, then only after an event.
        for _ in 0..3 {
            frame(&mut w, &mut ());
        }
        assert_eq!((w.updates, w.lines), (1, 1));
        assert_eq!(event(&mut w, &mut (), 5), None);
        for _ in 0..3 {
            frame(&mut w, &mut ());
        }
        assert_eq!(
            (w.updates, w.events, w.stopped_events, w.lines),
            (1, 0, 1, 2)
        );
    }

    #[test]
    fn a_panic_in_an_event_stops_the_update_and_a_failing_line_is_not_retried() {
        let mut w = Fake {
            panic_in: "event",
            ..Default::default()
        };
        frame(&mut w, &mut ());
        assert_eq!(event(&mut w, &mut (), 1), None);
        for n in 0..3 {
            frame(&mut w, &mut ());
            assert_eq!(event(&mut w, &mut (), n), None);
        }
        assert_eq!((w.updates, w.events, w.lines, w.failed), (1, 1, 1, 1));
    }

    fn line_text(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Text(t) => {
                out.push((t.galley.text().to_owned(), t.visual_bounding_rect()))
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| line_text(s, out)),
            _ => {}
        }
    }

    /// The line is the only text, lies inside the window at every size and scale, and the pass
    /// brings the whole font texture.
    #[test]
    fn the_line_fits_and_brings_its_font_texture() {
        for (w, h, ppp) in [
            (900.0, 600.0, 1.0),
            (900.0, 600.0, 2.0),
            (260.0, 160.0, 1.5),
        ] {
            for _ in 0..2 {
                let (ctx, out) = line_pass(egui::vec2(w, h), ppp);
                assert_eq!(ctx.pixels_per_point(), ppp);
                let mut texts = Vec::new();
                out.shapes
                    .iter()
                    .for_each(|s| line_text(&s.shape, &mut texts));
                assert_eq!(texts.len(), 1, "{texts:?}");
                assert_eq!(texts[0].0, STOPPED_TEXT);
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                assert!(
                    screen.contains_rect(texts[0].1),
                    "{:?} in {screen:?}",
                    texts[0].1
                );
                assert!(!out.textures_delta.set.is_empty());
                assert!(out.textures_delta.set.iter().all(|(_, d)| d.pos.is_none()));
            }
        }
    }
}
