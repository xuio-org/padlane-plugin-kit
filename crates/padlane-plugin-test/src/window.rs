//! The window of a plugin, in a window of the test host that nobody sees. Only for the main thread.

use std::ffi::{c_char, c_void};
use std::sync::Arc;
use std::time::Duration;

use objc::runtime::Object;
use objc::{class, msg_send, sel, sel_impl, Encode, Encoding};
use vst3::ComPtr;
use vst3::Steinberg::Vst::IEditControllerTrait;
use vst3::Steinberg::*;

use crate::host::{Instance, Module};
use crate::{err, run_main_queue, Result};

type Id = *mut Object;

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect([f64; 4]);
// SAFETY: the same four numbers as an NSRect.
unsafe impl Encode for Rect {
    fn encode() -> Encoding {
        // SAFETY: a valid encoding of that struct.
        unsafe { Encoding::from_str("{CGRect={CGPoint=dd}{CGSize=dd}}") }
    }
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}
#[link(name = "OpenGL", kind = "framework")]
extern "C" {
    fn glReadPixels(x: i32, y: i32, w: i32, h: i32, format: u32, kind: u32, to: *mut c_void);
    fn glReadBuffer(which: u32);
    fn glPixelStorei(what: u32, value: i32);
}
extern "C" {
    fn pthread_main_np() -> i32;
}

fn text(s: &std::ffi::CStr) -> Id {
    let s: *const c_char = s.as_ptr();
    // SAFETY: makes a string from a valid C string.
    unsafe { msg_send![class!(NSString), stringWithUTF8String: s] }
}

/// Shows plugins dark or light from now on, as if the Mac was set that way.
pub fn set_dark(dark: bool) {
    // SAFETY: plain calls to the application of this program.
    unsafe {
        let app: Id = msg_send![class!(NSApplication), sharedApplication];
        let name = text(if dark { c"NSAppearanceNameDarkAqua" } else { c"NSAppearanceNameAqua" });
        let look: Id = msg_send![class!(NSAppearance), appearanceNamed: name];
        let _: () = msg_send![app, setAppearance: look];
    }
}

/// A picture, four bytes (red, green, blue, opacity) for each pixel, from the top.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Picture {
    /// Writes a PNG file.
    pub fn write(&self, path: impl AsRef<std::path::Path>) -> Result<()> {
        let path = path.as_ref();
        let bad = |e: &dyn std::fmt::Display| err(format!("{}: {e}", path.display()));
        let file = std::fs::File::create(path).map_err(|e| bad(&e))?;
        let mut png = png::Encoder::new(std::io::BufWriter::new(file), self.width as u32, self.height as u32);
        png.set_color(png::ColorType::Rgba);
        png.set_depth(png::BitDepth::Eight);
        png.write_header().and_then(|mut w| w.write_image_data(&self.pixels)).map_err(|e| bad(&e))
    }
}

/// The open or closed window of an instance. It may live longer than the instance.
pub struct Window {
    view: Option<ComPtr<IPlugView>>,
    window: Id,
    open: bool,
    // Last, so that the code stays loaded until everything above is released.
    _module: Arc<Module>,
}

impl Instance {
    /// Asks the plugin for its window. `None` if it has none. It isn't open yet.
    pub fn window(&self) -> Result<Option<Window>> {
        // SAFETY: a plain question.
        if unsafe { pthread_main_np() } == 0 {
            return Err(err("A window needs the main thread."));
        }
        let Some(controller) = self.controller() else { return Ok(None) };
        // SAFETY: a valid controller; the view comes with a reference for us.
        let view = unsafe { ComPtr::from_raw(controller.createView(Vst::ViewType::kEditor)) };
        let Some(view) = view else { return Ok(None) };
        // SAFETY: a valid view, and a window that is never put on the screen.
        unsafe {
            if view.isPlatformTypeSupported(kPlatformTypeNSView) != kResultTrue {
                return Err(err("The plugin has a window, but not for the Mac."));
            }
            let app: Id = msg_send![class!(NSApplication), sharedApplication];
            let _: bool = msg_send![app, setActivationPolicy: 2isize]; // no icon in the Dock
            let window: Id = msg_send![class!(NSWindow), alloc];
            let frame = Rect([0.0, 0.0, 100.0, 100.0]);
            let window: Id = msg_send![window, initWithContentRect: frame styleMask: 9usize backing: 2usize defer: false];
            let _: () = msg_send![window, setReleasedWhenClosed: false];
            Ok(Some(Window { view: Some(view), window, open: false, _module: self.module() }))
        }
    }
}

impl Window {
    fn view(&self) -> &ComPtr<IPlugView> {
        self.view.as_ref().expect("only `drop` takes it")
    }

    fn content(&self) -> Id {
        // SAFETY: our own window.
        unsafe { msg_send![self.window, contentView] }
    }

    pub fn size(&self) -> (i32, i32) {
        let mut r = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: a valid view and a rectangle of our own.
        unsafe { self.view().getSize(&mut r) };
        (r.right - r.left, r.bottom - r.top)
    }

    fn fit_window(&self) {
        let (w, h) = self.size();
        // SAFETY: our own window.
        unsafe { msg_send![self.window, setContentSize: Rect2([w as f64, h as f64])] }
    }

    pub fn open(&mut self) -> Result<()> {
        self.fit_window();
        // SAFETY: a valid view and parent, on the main thread.
        let answer = unsafe { self.view().attached(self.content() as *mut c_void, kPlatformTypeNSView) };
        if answer != kResultOk {
            return Err(err(format!("The window of the plugin didn't open (answer {answer}).")));
        }
        self.open = true;
        Ok(())
    }

    pub fn close(&mut self) {
        if std::mem::take(&mut self.open) {
            // SAFETY: it is open.
            unsafe { self.view().removed() };
        }
    }

    /// Asks for another size, as when somebody pulls at the window. Answers the size that the plugin allows.
    pub fn resize(&self, width: i32, height: i32) -> (i32, i32) {
        let mut r = ViewRect { left: 0, top: 0, right: width, bottom: height };
        // SAFETY: a valid view and a rectangle of our own.
        unsafe {
            if self.view().canResize() == kResultTrue {
                self.view().checkSizeConstraint(&mut r);
                self.view().onSize(&mut r);
            }
        }
        self.fit_window();
        self.size()
    }

    /// How many views the plugin has in the window at the moment.
    pub fn views(&self) -> usize {
        // SAFETY: our own window.
        unsafe {
            let all: Id = msg_send![self.content(), subviews];
            msg_send![all, count]
        }
    }

    /// Presses or lets go of the left mouse button, or moves the mouse while it is pressed. From the top left.
    pub fn mouse(&self, what: Mouse, x: f64, y: f64) {
        let kind: usize = match what {
            Mouse::Down => 1,
            Mouse::Up => 2,
            Mouse::Move => 5,
            Mouse::Drag => 6,
        };
        let at = Rect2([x, self.size().1 as f64 - y]);
        // SAFETY: an event for our own window, given to the view of the plugin, as AppKit does it.
        unsafe {
            let number: isize = msg_send![self.window, windowNumber];
            let none: Id = std::ptr::null_mut();
            let event: Id = msg_send![class!(NSEvent), mouseEventWithType: kind location: at modifierFlags: 0usize timestamp: 0f64
                windowNumber: number context: none eventNumber: 0isize clickCount: 1isize pressure: 1f32];
            let all: Id = msg_send![self.content(), subviews];
            let view: Id = msg_send![all, firstObject];
            match what {
                Mouse::Down => {
                    // Without a move first nobody knows where the mouse is.
                    let _: () = msg_send![view, mouseMoved: event];
                    let _: () = msg_send![view, mouseDown: event];
                }
                Mouse::Up => msg_send![view, mouseUp: event],
                Mouse::Move => msg_send![view, mouseMoved: event],
                Mouse::Drag => msg_send![view, mouseDragged: event],
            }
        }
        run_main_queue(Duration::from_millis(60));
    }

    /// What the window shows. Works for windows that are drawn with OpenGL, as those of `padlane-plugin`.
    pub fn picture(&self) -> Result<Picture> {
        // SAFETY: looks for the OpenGL view of the plugin and reads its pixels into memory of the right size.
        unsafe {
            let gl = find_gl(self.content()).ok_or_else(|| err("The window isn't drawn with OpenGL, so there is no picture of it."))?;
            let context: Id = msg_send![gl, openGLContext];
            let bounds: Rect = msg_send![gl, bounds];
            let real: Rect = msg_send![gl, convertRectToBacking: bounds];
            let (width, height) = (real.0[2] as usize, real.0[3] as usize);
            let mut pixels = vec![0u8; width * height * 4];
            let _: () = msg_send![context, makeCurrentContext];
            glReadBuffer(0x0404); // GL_FRONT: what was painted last
            glPixelStorei(0x0D05, 1); // GL_PACK_ALIGNMENT
            glReadPixels(0, 0, width as i32, height as i32, 0x1908, 0x1401, pixels.as_mut_ptr().cast());
            let _: () = msg_send![class!(NSOpenGLContext), clearCurrentContext];
            let pixels = pixels.chunks(width * 4).rev().flatten().copied().collect();
            Ok(Picture { width, height, pixels })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    Down,
    Up,
    Move,
    Drag,
}

#[repr(C)]
struct Rect2([f64; 2]);
// SAFETY: the same two numbers as an NSPoint or NSSize.
unsafe impl Encode for Rect2 {
    fn encode() -> Encoding {
        // SAFETY: a valid encoding of that struct.
        unsafe { Encoding::from_str("{CGSize=dd}") }
    }
}

unsafe fn find_gl(view: Id) -> Option<Id> {
    let is: bool = msg_send![view, isKindOfClass: class!(NSOpenGLView)];
    if is {
        return Some(view);
    }
    let all: Id = msg_send![view, subviews];
    let count: usize = msg_send![all, count];
    (0..count).find_map(|i| find_gl(msg_send![all, objectAtIndex: i]))
}

impl Drop for Window {
    fn drop(&mut self) {
        self.close();
        drop(self.view.take());
        // SAFETY: our own window, and nobody else has it.
        unsafe {
            let _: () = msg_send![self.window, close];
            let _: () = msg_send![self.window, release];
        }
    }
}
