//! The window as Live sees it. Live makes one, puts it into a view of its own, takes it out again and may do so
//! several times. It may also outlive the plugin, so it keeps everything it needs.
use crate::core::lock;
use crate::guard::ffi;
use crate::window::{Draw, Hands, Window};
use padlane_plugin_ui as ui;
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, CStr};
use std::sync::{Arc, Mutex};
use vst3::Class;
use vst3::Steinberg::*;

pub struct View {
    hands: Arc<Hands>,
    size: Cell<[f32; 2]>,
    smallest: [f32; 2],
    largest: [f32; 2],
    draw: Arc<Mutex<Draw>>,
    open: RefCell<Option<ui::Window>>,
}

impl Class for View {
    type Interfaces = (IPlugView,);
}

impl View {
    pub fn new(window: Window, hands: Arc<Hands>) -> Self {
        let Window { size, smallest, largest, draw } = window;
        View { hands, size: Cell::new(size), smallest, largest, draw: Arc::new(Mutex::new(draw)), open: RefCell::new(None) }
    }

    fn fit(&self, size: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|i| size[i].min(self.largest[i]).max(self.smallest[i]))
    }

    fn close(&self) {
        let open = self.open.borrow_mut().take();
        if open.is_some() {
            drop(open);
            self.hands.let_go();
            (self.hands.tell_live)();
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // Not every host calls `removed` first.
        ffi((), || self.close());
    }
}

fn size_of(r: &ViewRect) -> [f32; 2] {
    [(r.right - r.left) as f32, (r.bottom - r.top) as f32]
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, kind: FIDString) -> tresult {
        // SAFETY: the host passes a C string or null.
        let ours = !kind.is_null() && CStr::from_ptr(kind) == CStr::from_ptr(kPlatformTypeNSView);
        if ours { kResultTrue } else { kResultFalse }
    }
    unsafe fn attached(&self, parent: *mut c_void, kind: FIDString) -> tresult {
        ffi(kInternalError, || {
            if parent.is_null() || self.isPlatformTypeSupported(kind) != kResultTrue {
                return kInvalidArgument;
            }
            self.close();
            let (draw, hands) = (self.draw.clone(), self.hands.clone());
            let all = move |ui: &mut ui::egui::Ui| {
                hands.give_to(ui);
                let drawn = hands.core.careful("Drawing the window", || (*lock(&draw))(ui));
                if let Err(why) = drawn {
                    hands.let_go();
                    (hands.tell_live)();
                    // The window stops here and says so. The message of the first panic is in the log.
                    std::panic::resume_unwind(Box::new(why.to_string()));
                }
                hands.look_at_mouse(ui.ctx());
                (hands.tell_live)();
            };
            // SAFETY: the host gives a valid NSView, on the main thread.
            match ui::Window::open(parent, self.size.get(), all) {
                Ok(window) => {
                    *self.open.borrow_mut() = Some(window);
                    kResultOk
                }
                Err(e) => {
                    self.hands.core.log(true, format!("The window didn't open: {e}"));
                    kResultFalse
                }
            }
        })
    }
    unsafe fn removed(&self) -> tresult {
        ffi(kInternalError, || {
            self.close();
            kResultOk
        })
    }
    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        kResultFalse // the view gets its events from the system
    }
    unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }
    unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }
    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        let Some(size) = size.as_mut() else { return kInvalidArgument };
        let [w, h] = self.size.get();
        *size = ViewRect { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        kResultOk
    }
    unsafe fn onSize(&self, size: *mut ViewRect) -> tresult {
        ffi(kInternalError, || {
            let Some(size) = size.as_ref() else { return kInvalidArgument };
            self.size.set(self.fit(size_of(size)));
            if let Some(window) = &*self.open.borrow() {
                window.resize(self.size.get());
            }
            kResultOk
        })
    }
    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setFrame(&self, _frame: *mut IPlugFrame) -> tresult {
        kResultOk // only needed by a window that changes its size by itself
    }
    unsafe fn canResize(&self) -> tresult {
        if self.smallest == self.largest { kResultFalse } else { kResultTrue }
    }
    unsafe fn checkSizeConstraint(&self, rect: *mut ViewRect) -> tresult {
        let Some(r) = rect.as_mut() else { return kInvalidArgument };
        let [w, h] = self.fit(size_of(r));
        (r.right, r.bottom) = (r.left + w as i32, r.top + h as i32);
        kResultOk
    }
}
