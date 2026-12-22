//! egui inside the window that a DAW gives a plugin. Knows nothing about plugins: `padlane-plugin` puts it to use.
//!
//! Everything here belongs to the main thread.
#![allow(unexpected_cfgs)] // from the macros of `objc`
pub use egui;

use baseview::{Size, WindowHandle, WindowOpenOptions, WindowScalePolicy};
use egui_baseview::{mark_unchanged, set_app_hooks, AppHooks, EguiWindow};
use objc::runtime::Object;
use objc::{class, msg_send, sel, sel_impl};
use raw_window_handle::{AppKitWindowHandle, HasRawWindowHandle, RawWindowHandle};
use std::ffi::{c_char, c_void, CStr};
use std::time::Duration;

/// How often the window looks for new values. It paints only when something looks different.
const LOOK: Duration = Duration::from_millis(33);

/// An open window. Dropping it closes it: nothing of it runs after that.
pub struct Window {
    handle: WindowHandle,
    ctx: egui::Context,
}

struct Parent(*mut c_void);
// SAFETY: hands on the pointer it was given; `Window::open` asks its caller for a valid one.
unsafe impl HasRawWindowHandle for Parent {
    fn raw_window_handle(&self) -> RawWindowHandle {
        let mut handle = AppKitWindowHandle::empty();
        handle.ns_view = self.0;
        RawWindowHandle::AppKit(handle)
    }
}

impl Window {
    /// Fills the `NSView` of the DAW. `draw` runs for every picture. If it panics, this window stops and says so.
    ///
    /// # Safety
    /// `parent` is a valid `NSView`, and this is the main thread.
    pub unsafe fn open(parent: *mut c_void, size: [f32; 2], mut draw: impl FnMut(&mut egui::Ui) + Send + 'static) -> Result<Window, String> {
        // Space and the other keys go to the DAW, unless somebody writes in a text field.
        set_app_hooks(AppHooks { input: |_| {}, pass_key: |_, _| true });
        let ctx = egui::Context::default();
        let (send, receive) = std::sync::mpsc::channel();
        let options = WindowOpenOptions {
            title: String::new(),
            size: Size::new(size[0].into(), size[1].into()),
            scale: WindowScalePolicy::SystemScaleFactor,
            gl_config: Some(Default::default()),
        };
        let build = move |ctx: &egui::Context, _: &mut egui_baseview::Queue, _: &mut ()| {
            let _ = send.send(ctx.clone());
        };
        let update = move |ctx: &egui::Context, _: &mut egui_baseview::Queue, _: &mut ()| {
            ctx.set_theme(if is_dark() { egui::Theme::Dark } else { egui::Theme::Light });
            egui::CentralPanel::default().show(ctx, &mut draw);
            mark_unchanged(ctx);
            ctx.request_repaint_after(LOOK);
        };
        let handle = EguiWindow::open_parented(&Parent(parent), options, Default::default(), (), build, update).map_err(|e| e.to_string())?;
        Ok(Window { handle, ctx: receive.try_recv().unwrap_or(ctx) })
    }

    /// The DAW gave the window another size. It counts from the next picture.
    pub fn resize(&self, size: [f32; 2]) {
        self.ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.handle.close();
    }
}

/// Does the DAW look dark at the moment?
fn is_dark() -> bool {
    // SAFETY: plain questions to the application, on the main thread. A missing object answers with null.
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let look: *mut Object = msg_send![app, effectiveAppearance];
        let name: *mut Object = msg_send![look, name];
        let text: *const c_char = msg_send![name, UTF8String];
        !text.is_null() && CStr::from_ptr(text).to_string_lossy().contains("Dark")
    }
}
