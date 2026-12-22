use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cocoa::appkit::{
    NSApp, NSApplication, NSApplicationActivationPolicyRegular, NSBackingStoreBuffered,
    NSPasteboard, NSView, NSWindow, NSWindowStyleMask,
};
use cocoa::base::{id, nil, BOOL, NO, YES};
use cocoa::foundation::{NSAutoreleasePool, NSPoint, NSRect, NSSize, NSString};
use core_foundation::base::TCFType;
use core_foundation::date::CFDate;
use core_foundation::runloop::{
    CFRunLoop, CFRunLoopTimer, CFRunLoopTimerContext, CFRunLoopTimerGetNextFireDate,
    CFRunLoopTimerSetNextFireDate, CFRunLoopTimerSetTolerance, __CFRunLoopTimer,
    kCFRunLoopDefaultMode,
};
use keyboard_types::KeyboardEvent;
use objc::class;
use objc::{msg_send, runtime::Object, sel, sel_impl};
use raw_window_handle::{
    AppKitDisplayHandle, AppKitWindowHandle, HasRawDisplayHandle, HasRawWindowHandle,
    RawDisplayHandle, RawWindowHandle,
};

use crate::frame_rate::{
    active_grace, display_fps, frame_interval, input_frame_delay, interval_changed,
    record_input_latency, FrameState, HIDDEN_INTERVAL,
};
use crate::panic_guard::{guard, GuardedHandler};
use crate::{
    Event, EventStatus, MouseCursor, OpenError, Size, WindowHandler, WindowInfo, WindowOpenOptions,
    WindowScalePolicy,
};

use super::keyboard::KeyboardState;
use super::view::{create_view, BASEVIEW_STATE_IVAR};

#[cfg(feature = "opengl")]
use crate::gl::{GlConfig, GlContext};

pub struct WindowHandle {
    state: Rc<WindowState>,
}

impl WindowHandle {
    pub fn close(&mut self) {
        self.state.window_inner.close();
    }

    pub fn is_open(&self) -> bool {
        self.state.window_inner.open.get()
    }
}

unsafe impl HasRawWindowHandle for WindowHandle {
    fn raw_window_handle(&self) -> RawWindowHandle {
        self.state.window_inner.raw_window_handle()
    }
}

pub(super) struct WindowInner {
    open: Cell<bool>,

    /// Only set if we created the parent window, i.e. we are running in
    /// parentless mode
    ns_app: Cell<Option<id>>,
    /// Only set if we created the parent window, i.e. we are running in
    /// parentless mode
    ns_window: Cell<Option<id>>,
    /// Our subclassed NSView
    ns_view: id,

    #[cfg(feature = "opengl")]
    gl_context: Option<GlContext>,
}

impl WindowInner {
    pub(super) fn close(&self) {
        if self.open.get() {
            self.open.set(false);

            unsafe {
                // Take back ownership of the NSView's Rc<WindowState>
                let state_ptr: *const c_void = *(*self.ns_view).get_ivar(BASEVIEW_STATE_IVAR);
                let window_state = Rc::from_raw(state_ptr as *mut WindowState);

                // Cancel the frame timer
                if let Some(frame_timer) = window_state.frame_timer.take() {
                    CFRunLoop::get_current().remove_timer(&frame_timer, kCFRunLoopDefaultMode);
                }

                // Deregister NSView from NotificationCenter.
                let notification_center: id =
                    msg_send![class!(NSNotificationCenter), defaultCenter];
                let () = msg_send![notification_center, removeObserver:self.ns_view];

                // PATCH: this may drop the handler; whatever happens there, the view
                // still leaves its parent below.
                guard(|| drop(window_state));

                // Close the window if in non-parented mode
                if let Some(ns_window) = self.ns_window.take() {
                    ns_window.close();
                }

                // Ensure that the NSView is detached from the parent window
                self.ns_view.removeFromSuperview();
                let () = msg_send![self.ns_view as id, release];

                // If in non-parented mode, we want to also quit the app altogether
                let app = self.ns_app.take();
                if let Some(app) = app {
                    app.stop_(app);
                }
            }
        }
    }

    fn raw_window_handle(&self) -> RawWindowHandle {
        if self.open.get() {
            let ns_window = self.ns_window.get().unwrap_or(ptr::null_mut()) as *mut c_void;

            let mut handle = AppKitWindowHandle::empty();
            handle.ns_window = ns_window;
            handle.ns_view = self.ns_view as *mut c_void;

            return RawWindowHandle::AppKit(handle);
        }

        RawWindowHandle::AppKit(AppKitWindowHandle::empty())
    }
}

pub struct Window<'a> {
    inner: &'a WindowInner,
}

impl<'a> Window<'a> {
    pub fn open_parented<P, H, B>(
        parent: &P, options: WindowOpenOptions, build: B,
    ) -> Result<WindowHandle, OpenError>
    where
        P: HasRawWindowHandle,
        H: WindowHandler + 'static,
        B: FnOnce(&mut crate::Window) -> Result<H, OpenError>,
        B: Send + 'static,
    {
        let handle = match parent.raw_window_handle() {
            RawWindowHandle::AppKit(handle) if !handle.ns_view.is_null() => handle,
            _ => return Err(OpenError::UnsupportedParent),
        };

        let pool = unsafe { NSAutoreleasePool::new(nil) };

        let scaling = match options.scale {
            WindowScalePolicy::ScaleFactor(scale) => scale,
            WindowScalePolicy::SystemScaleFactor => 1.0,
        };

        let window_info = WindowInfo::from_logical_size(options.size, scaling);

        let ns_view = unsafe { create_view(&options) };

        // PATCH
        #[cfg(feature = "opengl")]
        let gl_context = match Self::create_gl_context(None, ns_view, options.gl_config) {
            Ok(gl_context) => gl_context,
            Err(e) => unsafe {
                discard_view(ns_view);
                let () = msg_send![pool, drain];
                return Err(e);
            },
        };

        let window_inner = WindowInner {
            open: Cell::new(true),
            ns_app: Cell::new(None),
            ns_window: Cell::new(None),
            ns_view,

            #[cfg(feature = "opengl")]
            gl_context,
        };

        let window_handle = match Self::init(window_inner, window_info, build) {
            Ok(window_handle) => window_handle,
            Err(e) => unsafe {
                let () = msg_send![pool, drain];
                return Err(e);
            },
        };

        unsafe {
            let _: id = msg_send![handle.ns_view as *mut Object, addSubview: ns_view];

            // PATCH: pick the frame rate for the window the view now lives in.
            window_handle.state.refresh_frame_timer(false);

            let () = msg_send![pool, drain];
        }

        Ok(window_handle)
    }

    pub fn open_blocking<H, B>(options: WindowOpenOptions, build: B) -> Result<(), OpenError>
    where
        H: WindowHandler + 'static,
        B: FnOnce(&mut crate::Window) -> Result<H, OpenError>,
        B: Send + 'static,
    {
        let pool = unsafe { NSAutoreleasePool::new(nil) };

        // It seems prudent to run NSApp() here before doing other
        // work. It runs [NSApplication sharedApplication], which is
        // what is run at the very start of the Xcode-generated main
        // function of a cocoa app according to:
        // https://developer.apple.com/documentation/appkit/nsapplication
        let app = unsafe { NSApp() };

        unsafe {
            app.setActivationPolicy_(NSApplicationActivationPolicyRegular);
        }

        let scaling = match options.scale {
            WindowScalePolicy::ScaleFactor(scale) => scale,
            WindowScalePolicy::SystemScaleFactor => 1.0,
        };

        let window_info = WindowInfo::from_logical_size(options.size, scaling);

        let rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(window_info.logical_size().width, window_info.logical_size().height),
        );

        let ns_window = unsafe {
            let ns_window = NSWindow::alloc(nil).initWithContentRect_styleMask_backing_defer_(
                rect,
                NSWindowStyleMask::NSTitledWindowMask
                    | NSWindowStyleMask::NSClosableWindowMask
                    | NSWindowStyleMask::NSMiniaturizableWindowMask,
                NSBackingStoreBuffered,
                NO,
            );
            ns_window.center();

            let title = NSString::alloc(nil).init_str(&options.title).autorelease();
            ns_window.setTitle_(title);

            ns_window.makeKeyAndOrderFront_(nil);

            ns_window
        };

        let ns_view = unsafe { create_view(&options) };

        // PATCH
        #[cfg(feature = "opengl")]
        let gl_context = match Self::create_gl_context(Some(ns_window), ns_view, options.gl_config)
        {
            Ok(gl_context) => gl_context,
            Err(e) => unsafe {
                discard_view(ns_view);
                ns_window.close();
                let () = msg_send![pool, drain];
                return Err(e);
            },
        };

        let window_inner = WindowInner {
            open: Cell::new(true),
            ns_app: Cell::new(Some(app)),
            ns_window: Cell::new(Some(ns_window)),
            ns_view,

            #[cfg(feature = "opengl")]
            gl_context,
        };

        let window_handle = match Self::init(window_inner, window_info, build) {
            Ok(window_handle) => window_handle,
            Err(e) => unsafe {
                ns_window.close();
                let () = msg_send![pool, drain];
                return Err(e);
            },
        };

        unsafe {
            ns_window.setContentView_(ns_view);
            ns_window.setDelegate_(ns_view);

            // PATCH: pick the frame rate for the window the view now lives in.
            window_handle.state.refresh_frame_timer(false);

            let () = msg_send![pool, drain];

            app.run();
        }

        Ok(())
    }

    /// PATCH: an error has already discarded the view and its context.
    fn init<H, B>(
        window_inner: WindowInner, window_info: WindowInfo, build: B,
    ) -> Result<WindowHandle, OpenError>
    where
        H: WindowHandler + 'static,
        B: FnOnce(&mut crate::Window) -> Result<H, OpenError>,
        B: Send + 'static,
    {
        let mut window = crate::Window::new(Window { inner: &window_inner });
        let built = guard(|| build(&mut window)).unwrap_or(Err(OpenError::BuildPanicked));

        let ns_view = window_inner.ns_view;

        let window_handler = match built {
            Ok(handler) => GuardedHandler::new(handler),
            Err(e) => {
                // A build that stopped half-way may have left its context current.
                #[cfg(feature = "opengl")]
                if let Some(gl_context) = &window_inner.gl_context {
                    unsafe { gl_context.make_not_current() };
                }
                drop(window_inner);
                unsafe { discard_view(ns_view) };
                return Err(e);
            }
        };

        let window_state = Rc::new(WindowState {
            window_inner,
            window_handler: RefCell::new(window_handler),
            keyboard_state: KeyboardState::new(),
            frame_timer: Cell::new(None),
            frame_interval: Cell::new(Duration::ZERO),
            display_interval: Cell::new(Duration::from_secs_f64(1.0 / 60.0)),
            last_frame: Cell::new(None),
            input_since: Cell::new(None),
            last_activity: Cell::new(Some(Instant::now())),
            window_info: Cell::new(window_info),
            deferred_events: RefCell::default(),
        });

        let window_state_ptr = Rc::into_raw(Rc::clone(&window_state));

        unsafe {
            (*ns_view).set_ivar(BASEVIEW_STATE_IVAR, window_state_ptr as *const c_void);

            // PATCH: arms the frame timer at the rate for the current state.
            (*window_state_ptr).refresh_frame_timer(false);
        }

        Ok(WindowHandle { state: window_state })
    }

    pub fn close(&mut self) {
        self.inner.close();
    }

    pub fn has_focus(&mut self) -> bool {
        unsafe {
            let view = self.inner.ns_view.as_mut().unwrap();
            let window: id = msg_send![view, window];
            if window == nil {
                return false;
            };
            let first_responder: id = msg_send![window, firstResponder];
            let is_key_window: BOOL = msg_send![window, isKeyWindow];
            let is_focused: BOOL = msg_send![view, isEqual: first_responder];
            is_key_window == YES && is_focused == YES
        }
    }

    pub fn focus(&mut self) {
        unsafe {
            let view = self.inner.ns_view.as_mut().unwrap();
            let window: id = msg_send![view, window];
            if window != nil {
                msg_send![window, makeFirstResponder:view]
            }
        }
    }

    pub fn resize(&mut self, size: Size) {
        if self.inner.open.get() {
            // NOTE: macOS gives you a personal rave if you pass in fractional pixels here. Even
            // though the size is in fractional pixels.
            let size = NSSize::new(size.width.round(), size.height.round());

            unsafe { NSView::setFrameSize(self.inner.ns_view, size) };
            unsafe {
                let _: () = msg_send![self.inner.ns_view, setNeedsDisplay: YES];
            }

            // When using OpenGL the `NSOpenGLView` needs to be resized separately? Why? Because
            // macOS.
            #[cfg(feature = "opengl")]
            if let Some(gl_context) = &self.inner.gl_context {
                gl_context.resize(size);
            }

            // If this is a standalone window then we'll also need to resize the window itself
            if let Some(ns_window) = self.inner.ns_window.get() {
                unsafe { NSWindow::setContentSize_(ns_window, size) };
            }
        }
    }

    pub fn set_mouse_cursor(&mut self, _mouse_cursor: MouseCursor) {
        todo!()
    }

    #[cfg(feature = "opengl")]
    pub fn gl_context(&self) -> Option<&GlContext> {
        self.inner.gl_context.as_ref()
    }

    #[cfg(feature = "opengl")]
    fn create_gl_context(
        ns_window: Option<id>, ns_view: id, config: Option<GlConfig>,
    ) -> Result<Option<GlContext>, OpenError> {
        let Some(config) = config else { return Ok(None) };
        let mut handle = AppKitWindowHandle::empty();
        handle.ns_window = ns_window.unwrap_or(ptr::null_mut()) as *mut c_void;
        handle.ns_view = ns_view as *mut c_void;
        let handle = RawWindowHandle::AppKit(handle);

        unsafe { GlContext::create(&handle, config) }.map(Some).map_err(OpenError::OpenGl)
    }
}

/// PATCH: releases a view that never got its state: no notification may reach it.
unsafe fn discard_view(ns_view: id) {
    let notification_center: id = msg_send![class!(NSNotificationCenter), defaultCenter];
    let () = msg_send![notification_center, removeObserver: ns_view];
    let () = msg_send![ns_view, release];
}

pub(super) struct WindowState {
    pub(super) window_inner: WindowInner,
    window_handler: RefCell<GuardedHandler>,
    keyboard_state: KeyboardState,
    frame_timer: Cell<Option<CFRunLoopTimer>>,
    /// PATCH: the interval the frame timer runs at (ZERO before the first arm).
    frame_interval: Cell<Duration>,
    /// PATCH: one frame at the display rate (minimum gap of input frames).
    display_interval: Cell<Duration>,
    /// PATCH: start of the last frame.
    last_frame: Cell<Option<Instant>>,
    /// PATCH: first input event since the last frame started.
    input_since: Cell<Option<Instant>>,
    /// PATCH: when the window opened or last got input (`frame_rate::active_grace`).
    last_activity: Cell<Option<Instant>>,
    /// The last known window info for this window.
    pub window_info: Cell<WindowInfo>,

    /// Events that will be triggered at the end of `window_handler`'s borrow.
    deferred_events: RefCell<VecDeque<Event>>,
}

impl WindowState {
    /// Gets the `WindowState` held by a given `NSView`.
    ///
    /// This method returns a cloned `Rc<WindowState>` rather than just a `&WindowState`, since the
    /// original `Rc<WindowState>` owned by the `NSView` can be dropped at any time
    /// (including during an event handler).
    pub(super) unsafe fn from_view(view: &Object) -> Rc<WindowState> {
        let state_ptr: *const c_void = *view.get_ivar(BASEVIEW_STATE_IVAR);

        let state_rc = Rc::from_raw(state_ptr as *const WindowState);
        let state = Rc::clone(&state_rc);
        let _ = Rc::into_raw(state_rc);

        state
    }

    /// Trigger the event immediately and return the event status.
    /// Will panic if `window_handler` is already borrowed (see `trigger_deferrable_event`).
    pub(super) fn trigger_event(&self, event: Event) -> EventStatus {
        // PATCH: input asks for its own frame (after the handler saw it).
        let _input_frame = InputFrameGuard::new(self, &event);
        let mut window = crate::Window::new(Window { inner: &self.window_inner });
        let mut window_handler = self.window_handler.borrow_mut();
        let status = window_handler.on_event(&mut window, event);
        self.send_deferred_events(&mut **window_handler);
        status
    }

    /// Trigger the event immediately if `window_handler` can be borrowed mutably,
    /// otherwise add the event to a queue that will be cleared once `window_handler`'s mutable borrow ends.
    /// As this method might result in the event triggering asynchronously, it can't reliably return the event status.
    pub(super) fn trigger_deferrable_event(&self, event: Event) {
        // PATCH: input asks for its own frame (after the handler saw it).
        let _input_frame = InputFrameGuard::new(self, &event);
        if let Ok(mut window_handler) = self.window_handler.try_borrow_mut() {
            let mut window = crate::Window::new(Window { inner: &self.window_inner });
            window_handler.on_event(&mut window, event);
            self.send_deferred_events(&mut **window_handler);
        } else {
            self.deferred_events.borrow_mut().push_back(event);
        }
    }

    pub(super) fn trigger_frame(&self) {
        // PATCH: frame start for the input-frame gap; input latency statistics.
        self.last_frame.set(Some(Instant::now()));
        let input_since = self.input_since.take();

        let mut window = crate::Window::new(Window { inner: &self.window_inner });
        let mut window_handler = self.window_handler.borrow_mut();
        window_handler.on_frame(&mut window);
        self.send_deferred_events(&mut **window_handler);

        if let Some(t) = input_since {
            record_input_latency(t.elapsed());
        }
    }

    /// PATCH: an input event moves the next frame to now (or to one display
    /// interval after the last frame, if a frame just ran), whatever the timer's throttled
    /// interval is. The timer keeps its interval from that fire on. Events of one run-loop pass
    /// share the frame, as it fires only after they were handled.
    fn request_input_frame(&self) {
        let now = Instant::now();
        // PATCH: input keeps the visible frame rate for a grace period.
        self.last_activity.set(Some(now));
        if self.input_since.get().is_none() {
            self.input_since.set(Some(now));
        }
        let Some(timer) = self.frame_timer.take() else {
            return;
        };
        let since_last = self.last_frame.get().map(|t| now.saturating_duration_since(t));
        let delay = input_frame_delay(since_last, self.display_interval.get());
        let fire = CFDate::now().abs_time() + delay.as_secs_f64();
        unsafe {
            let timer_ref = timer.as_concrete_TypeRef();
            // The ~2 Hz hidden timer has a 10 % tolerance (up to 50 ms late): an input frame is
            // exact. The tolerance comes back after that frame (`refresh_frame_timer`).
            CFRunLoopTimerSetTolerance(timer_ref, 0.0);
            if fire < CFRunLoopTimerGetNextFireDate(timer_ref) {
                CFRunLoopTimerSetNextFireDate(timer_ref, fire);
            }
        }
        self.frame_timer.set(Some(timer));
    }

    pub(super) fn keyboard_state(&self) -> &KeyboardState {
        &self.keyboard_state
    }

    pub(super) fn process_native_key_event(&self, event: *mut Object) -> Option<KeyboardEvent> {
        self.keyboard_state.process_native_event(event)
    }

    /// PATCH: what the frame rate depends on (see `crate::frame_rate`).
    ///
    /// A view that is not in a window yet counts as visible and unfocused at an unknown display
    /// rate (60 Hz) until it is attached; `refresh_frame_timer` runs again then and on every tick.
    fn frame_state(&self) -> FrameState {
        unsafe {
            let view = self.window_inner.ns_view;
            let window: id = msg_send![view, window];
            if window == nil {
                return FrameState { max_fps: None, focused: false, visible: true };
            }
            // NSWindowOcclusionStateVisible = 1 << 1 (macOS 10.9+).
            let occlusion: usize = msg_send![window, occlusionState];
            let miniaturized: BOOL = msg_send![window, isMiniaturized];
            let hidden: BOOL = msg_send![view, isHiddenOrHasHiddenAncestor];
            let on_screen = occlusion & (1 << 1) != 0 && miniaturized == NO && hidden == NO;
            // PATCH: just opened or got input: visible rate whatever the occlusion.
            let since_activity =
                self.last_activity.get().map(|t| Instant::now().saturating_duration_since(t));
            let visible = on_screen || active_grace(since_activity);
            let key: BOOL = msg_send![window, isKeyWindow];
            let screen: id = msg_send![window, screen];
            let mut max_fps = None;
            if screen != nil {
                // NSScreen.maximumFramesPerSecond exists from macOS 12 on.
                let has: BOOL = msg_send![screen, respondsToSelector: sel!(maximumFramesPerSecond)];
                if has != NO {
                    let fps: isize = msg_send![screen, maximumFramesPerSecond];
                    max_fps = Some(fps as f64);
                }
            }
            FrameState { max_fps, focused: key != NO, visible }
        }
    }

    /// PATCH: re-arms the frame timer when the interval for the current window state
    /// differs from the running one (> 1 %). Runs after every frame (`from_timer`), on the window
    /// notifications registered in `view.rs` and once the view is attached. A shorter interval
    /// outside the timer callback fires at once (e.g. the window became visible again); otherwise
    /// the first frame is one new interval away.
    pub(super) fn refresh_frame_timer(&self, from_timer: bool) {
        if !self.window_inner.open.get() {
            return;
        }
        let current = self.frame_interval.get();
        let state = self.frame_state();
        self.display_interval.set(Duration::from_secs_f64(1.0 / display_fps(state.max_fps)));
        let wanted = frame_interval(state);
        if current != Duration::ZERO && !interval_changed(current, wanted) {
            // Restore the hidden timer's tolerance after an exact input frame.
            if from_timer && current >= HIDDEN_INTERVAL {
                if let Some(timer) = self.frame_timer.take() {
                    unsafe {
                        CFRunLoopTimerSetTolerance(
                            timer.as_concrete_TypeRef(),
                            current.as_secs_f64() * 0.1,
                        );
                    }
                    self.frame_timer.set(Some(timer));
                }
            }
            return;
        }
        let first_delay = if current == Duration::ZERO || (!from_timer && wanted < current) {
            0.0
        } else {
            wanted.as_secs_f64()
        };
        unsafe { self.arm_frame_timer(wanted, first_delay) };
    }

    unsafe fn arm_frame_timer(&self, interval: Duration, first_delay: f64) {
        extern "C" fn timer_callback(_: *mut __CFRunLoopTimer, window_state_ptr: *mut c_void) {
            unsafe {
                // PATCH
                guard(|| {
                    // PATCH: hold a reference for the whole callback, since the state is
                    // used again after the frame (the handler may close the window in `on_frame`).
                    let ptr = window_state_ptr as *const WindowState;
                    Rc::increment_strong_count(ptr);
                    let window_state = Rc::from_raw(ptr);

                    guard(|| window_state.trigger_frame());
                    // PATCH: follow focus, occlusion and display-rate changes.
                    window_state.refresh_frame_timer(true);
                });
            }
        }

        if let Some(old) = self.frame_timer.take() {
            CFRunLoop::get_current().remove_timer(&old, kCFRunLoopDefaultMode);
        }

        let mut timer_context = CFRunLoopTimerContext {
            version: 0,
            info: self as *const WindowState as *mut c_void,
            retain: None,
            release: None,
            copyDescription: None,
        };

        let fire_date = CFDate::now().abs_time() + first_delay;
        let timer = CFRunLoopTimer::new(
            fire_date,
            interval.as_secs_f64(),
            0,
            0,
            timer_callback,
            &mut timer_context,
        );
        // Let the OS coalesce the ~2 Hz wakeups of a hidden window; exact cadence otherwise.
        if interval >= HIDDEN_INTERVAL {
            CFRunLoopTimerSetTolerance(timer.as_concrete_TypeRef(), interval.as_secs_f64() * 0.1);
        }

        CFRunLoop::get_current().add_timer(&timer, kCFRunLoopDefaultMode);

        self.frame_timer.set(Some(timer));
        self.frame_interval.set(interval);
    }

    fn send_deferred_events(&self, window_handler: &mut dyn WindowHandler) {
        let mut window = crate::Window::new(Window { inner: &self.window_inner });
        loop {
            let next_event = self.deferred_events.borrow_mut().pop_front();
            if let Some(event) = next_event {
                window_handler.on_event(&mut window, event);
            } else {
                break;
            }
        }
    }
}

unsafe impl<'a> HasRawWindowHandle for Window<'a> {
    fn raw_window_handle(&self) -> RawWindowHandle {
        self.inner.raw_window_handle()
    }
}

unsafe impl<'a> HasRawDisplayHandle for Window<'a> {
    fn raw_display_handle(&self) -> RawDisplayHandle {
        RawDisplayHandle::AppKit(AppKitDisplayHandle::empty())
    }
}

pub fn copy_to_clipboard(string: &str) {
    unsafe {
        let pb = NSPasteboard::generalPasteboard(nil);

        let ns_str = NSString::alloc(nil).init_str(string);

        pb.clearContents();
        pb.setString_forType(ns_str, cocoa::appkit::NSPasteboardTypeString);
    }
}

/// PATCH: requests the input frame when dropped, i.e. after the event handler ran
/// (and released its borrow); only for mouse and keyboard events.
struct InputFrameGuard<'a> {
    state: Option<&'a WindowState>,
}

impl<'a> InputFrameGuard<'a> {
    fn new(state: &'a WindowState, event: &Event) -> Self {
        let input = matches!(event, Event::Mouse(_) | Event::Keyboard(_));
        InputFrameGuard { state: input.then_some(state) }
    }
}

impl Drop for InputFrameGuard<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.state {
            if state.window_inner.open.get() {
                state.request_input_frame();
            }
        }
    }
}
