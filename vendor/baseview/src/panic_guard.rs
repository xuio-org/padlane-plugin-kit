//! PATCH: no panic unwinds through a callback the system calls.
//!
//! The Objective-C runtime, CoreFoundation, USER32 and OLE call into this crate through
//! `extern "C"` / `extern "system"` functions. A panic that reaches the end of such a function
//! aborts the process, i.e. the DAW. Every callback that runs the window handler therefore runs
//! its body in [`guard`]. The panic hook has already reported the message by then.

use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::WindowHandler;

/// Runs `f`; `None` if it panicked.
pub(crate) fn guard<R>(f: impl FnOnce() -> R) -> Option<R> {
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

/// The window handler. Its drop runs application code (the editor's state) wherever the last
/// reference to the window state goes away, so that drop is guarded here, in its usual place in
/// the field order.
pub(crate) struct GuardedHandler(ManuallyDrop<Box<dyn WindowHandler>>);

impl GuardedHandler {
    pub(crate) fn new(handler: impl WindowHandler + 'static) -> Self {
        Self(ManuallyDrop::new(Box::new(handler)))
    }
}

impl Deref for GuardedHandler {
    type Target = dyn WindowHandler;

    fn deref(&self) -> &Self::Target {
        &**self.0
    }
}

impl DerefMut for GuardedHandler {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut **self.0
    }
}

impl Drop for GuardedHandler {
    fn drop(&mut self) {
        // SAFETY: dropped once, here; the field is not used afterwards.
        guard(|| unsafe { ManuallyDrop::drop(&mut self.0) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, EventStatus, Window};
    use std::cell::Cell;
    use std::rc::Rc;

    struct PanicsOnDrop(Rc<Cell<u32>>);

    impl Drop for PanicsOnDrop {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
            panic!("test: panic in drop");
        }
    }

    impl WindowHandler for PanicsOnDrop {
        fn on_frame(&mut self, _window: &mut Window) {}
        fn on_event(&mut self, _window: &mut Window, _event: Event) -> EventStatus {
            EventStatus::Ignored
        }
    }

    #[test]
    fn guard_returns_the_value_or_none_after_a_panic() {
        assert_eq!(guard(|| 7), Some(7));
        assert_eq!(guard(|| -> i32 { panic!("test: caught") }), None);
        assert_eq!(guard(|| 8), Some(8));
    }

    #[test]
    fn guard_survives_a_payload_that_panics_when_dropped() {
        struct Payload;
        impl Drop for Payload {
            fn drop(&mut self) {
                panic!("test: panic in the payload's drop");
            }
        }
        assert_eq!(guard(|| std::panic::panic_any(Payload)), None::<()>);
    }

    #[test]
    fn a_panic_in_the_handlers_drop_stays_inside() {
        let drops = Rc::new(Cell::new(0));
        drop(GuardedHandler::new(PanicsOnDrop(Rc::clone(&drops))));
        assert_eq!(drops.get(), 1);
    }
}
