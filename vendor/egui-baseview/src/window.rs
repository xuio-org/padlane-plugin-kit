use std::time::Instant;

use baseview::{
    OpenError,
    Event, EventStatus, PhySize, Window, WindowHandle, WindowHandler, WindowOpenOptions,
    WindowScalePolicy,
};
use copypasta::ClipboardProvider;
use egui::{pos2, vec2, Pos2, Rect, Rgba, ViewportCommand};
use keyboard_types::Modifiers;
use raw_window_handle::HasRawWindowHandle;

use crate::stop::{self, StopGuard, Stoppable};
use crate::{renderer::Renderer, GraphicsConfig};

pub struct Queue<'a> {
    bg_color: &'a mut Rgba,
    close_requested: &'a mut bool,
    physical_size: &'a mut PhySize,
}

impl<'a> Queue<'a> {
    pub(crate) fn new(
        bg_color: &'a mut Rgba,
        close_requested: &'a mut bool,
        physical_size: &'a mut PhySize,
    ) -> Self {
        Self {
            bg_color,
            //renderer,
            //repaint_requested,
            close_requested,
            physical_size,
        }
    }

    /// Set the background color.
    pub fn bg_color(&mut self, bg_color: Rgba) {
        *self.bg_color = bg_color;
    }

    /// Set size of the window.
    pub fn resize(&mut self, physical_size: PhySize) {
        *self.physical_size = physical_size;
    }

    /// Close the window.
    pub fn close_window(&mut self) {
        *self.close_requested = true;
    }
}

struct OpenSettings {
    scale_policy: WindowScalePolicy,
    logical_width: f64,
    logical_height: f64,
    title: String,
}

impl OpenSettings {
    fn new(settings: &WindowOpenOptions) -> Self {
        // WindowScalePolicy does not implement copy/clone.
        let scale_policy = match &settings.scale {
            WindowScalePolicy::SystemScaleFactor => WindowScalePolicy::SystemScaleFactor,
            WindowScalePolicy::ScaleFactor(scale) => WindowScalePolicy::ScaleFactor(*scale),
        };

        Self {
            scale_policy,
            logical_width: settings.size.width,
            logical_height: settings.size.height,
            title: settings.title.clone(),
        }
    }
}

/// Handles an egui-baseview application
pub struct EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    user_state: Option<State>,
    user_update: U,

    egui_ctx: egui::Context,
    viewport_id: egui::ViewportId,
    start_time: Instant,
    egui_input: egui::RawInput,
    pointer_pos_in_points: Option<egui::Pos2>,
    current_cursor_icon: baseview::MouseCursor,

    renderer: Renderer,

    clipboard_ctx: Option<copypasta::ClipboardContext>,

    physical_size: PhySize,
    scale_policy: WindowScalePolicy,
    pixels_per_point: f32,
    points_per_pixel: f32,
    bg_color: Rgba,
    close_requested: bool,
    repaint_after: Option<Instant>,
    /// PATCH: an event arrived since the last pass (the next frame runs a pass).
    input_pending: bool,
    /// PATCH: texture changes of passes that were not painted, uploaded by the next
    /// painted pass before its own.
    pending_textures: egui::TexturesDelta,
    /// PATCH: set by a panic in the frame or event code.
    stop: StopGuard,
    /// PATCH: the shapes of the last painted pass.
    painted_shapes: Vec<egui::epaint::ClippedShape>,
}

impl<State, U> EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    fn new<B>(
        window: &mut baseview::Window<'_>,
        open_settings: OpenSettings,
        graphics_config: GraphicsConfig,
        mut build: B,
        update: U,
        mut state: State,
    ) -> Result<EguiWindow<State, U>, OpenError>
    where
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        // PATCH: no renderer, no window; the caller of `open_parented` gets the error.
        let renderer = Renderer::new(window, graphics_config)
            .map_err(|err| OpenError::Build(err.to_string()))?;
        let egui_ctx = egui::Context::default();

        // Assume scale for now until there is an event with a new one.
        let pixels_per_point = match open_settings.scale_policy {
            WindowScalePolicy::ScaleFactor(scale) => scale,
            WindowScalePolicy::SystemScaleFactor => 1.0,
        } as f32;
        let points_per_pixel = pixels_per_point.recip();

        let screen_rect = Rect::from_min_size(
            Pos2::new(0f32, 0f32),
            vec2(
                open_settings.logical_width as f32,
                open_settings.logical_height as f32,
            ),
        );

        let viewport_info = egui::ViewportInfo {
            parent: None,
            title: Some(open_settings.title),
            native_pixels_per_point: Some(pixels_per_point),
            focused: Some(true),
            inner_rect: Some(screen_rect),
            ..Default::default()
        };
        let viewport_id = egui::ViewportId::default();

        let mut egui_input = egui::RawInput {
            max_texture_side: Some(renderer.max_texture_side()),
            screen_rect: Some(screen_rect),
            ..Default::default()
        };
        let _ = egui_input.viewports.insert(viewport_id, viewport_info);

        let mut physical_size = PhySize {
            width: (open_settings.logical_width * pixels_per_point as f64).round() as u32,
            height: (open_settings.logical_height * pixels_per_point as f64).round() as u32,
        };

        let mut bg_color = Rgba::BLACK;
        let mut close_requested = false;
        let mut queue = Queue::new(&mut bg_color, &mut close_requested, &mut physical_size);
        (build)(&egui_ctx, &mut queue, &mut state);

        let clipboard_ctx = match copypasta::ClipboardContext::new() {
            Ok(clipboard_ctx) => Some(clipboard_ctx),
            Err(e) => {
                log::error!("Failed to initialize clipboard: {}", e);
                None
            }
        };

        let start_time = Instant::now();

        Ok(Self {
            user_state: Some(state),
            user_update: update,

            egui_ctx,
            viewport_id,
            start_time,
            egui_input,
            pointer_pos_in_points: None,
            current_cursor_icon: baseview::MouseCursor::Default,

            renderer,

            clipboard_ctx,

            physical_size,
            pixels_per_point,
            points_per_pixel,
            scale_policy: open_settings.scale_policy,
            bg_color,
            close_requested,
            repaint_after: Some(start_time),
            input_pending: true,
            pending_textures: egui::TexturesDelta::default(),
            stop: StopGuard::default(),
            painted_shapes: Vec::new(),
        })
    }

    /// Open a new child window.
    ///
    /// * `parent` - The parent window.
    /// * `settings` - The settings of the window.
    /// * `state` - The initial state of your application.
    /// * `build` - Called once before the first frame. Allows you to do setup code and to
    /// call `ctx.set_fonts()`. Optional.
    /// * `update` - Called before each frame. Here you should update the state of your
    /// application and build the UI.
    pub fn open_parented<P, B>(
        parent: &P,
        #[allow(unused_mut)] mut settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        state: State,
        build: B,
        update: U,
    ) -> Result<WindowHandle, OpenError>
    where
        P: HasRawWindowHandle,
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        #[cfg(feature = "opengl")]
        if settings.gl_config.is_none() {
            settings.gl_config = Some(Default::default());
        }

        let open_settings = OpenSettings::new(&settings);

        Window::open_parented(
            parent,
            settings,
            move |window: &mut baseview::Window<'_>| -> Result<EguiWindow<State, U>, OpenError> {
                EguiWindow::new(window, open_settings, graphics_config, build, update, state)
            },
        )
    }

    /// Open a new window that blocks the current thread until the window is destroyed.
    ///
    /// * `settings` - The settings of the window.
    /// * `state` - The initial state of your application.
    /// * `build` - Called once before the first frame. Allows you to do setup code and to
    /// call `ctx.set_fonts()`. Optional.
    /// * `update` - Called before each frame. Here you should update the state of your
    /// application and build the UI.
    pub fn open_blocking<B>(
        #[allow(unused_mut)] mut settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        state: State,
        build: B,
        update: U,
    ) -> Result<(), OpenError>
    where
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        #[cfg(feature = "opengl")]
        if settings.gl_config.is_none() {
            settings.gl_config = Some(Default::default());
        }

        let open_settings = OpenSettings::new(&settings);

        Window::open_blocking(
            settings,
            move |window: &mut baseview::Window<'_>| -> Result<EguiWindow<State, U>, OpenError> {
                EguiWindow::new(window, open_settings, graphics_config, build, update, state)
            },
        )
    }

    /// The scale and the size of the window after a `Resized` event.
    fn follow_resize(&mut self, window_info: &baseview::WindowInfo) {
        self.pixels_per_point = match self.scale_policy {
            WindowScalePolicy::ScaleFactor(scale) => scale,
            WindowScalePolicy::SystemScaleFactor => window_info.scale(),
        } as f32;
        self.points_per_pixel = self.pixels_per_point.recip();
        self.physical_size = window_info.physical_size();
    }

    /// Update the pressed key modifiers when a mouse event has sent a new set of modifiers.
    fn update_modifiers(&mut self, modifiers: &Modifiers) {
        // PATCH: upstream set `command` from CONTROL on every mouse event, so on macOS
        // Cmd never counted and a held Cmd was cleared by the next mouse move.
        self.egui_input.modifiers = map_modifiers(*modifiers, cfg!(target_os = "macos"));
    }
}

impl<State, U> WindowHandler for EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    // PATCH: the bodies are `run_frame` and `run_event` below.
    fn on_frame(&mut self, window: &mut Window) {
        stop::frame(self, window);
    }

    fn on_event(&mut self, window: &mut Window, event: Event) -> EventStatus {
        stop::event(self, window, event)
    }
}

/// PATCH: the window's frame and event code, stopped by its first panic.
impl<State, U> Stoppable<Window<'_>> for EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    type Event = Event;
    type Status = EventStatus;

    fn stop_guard(&mut self) -> &mut StopGuard {
        &mut self.stop
    }

    fn stopped_event(&mut self, event: Event) -> EventStatus {
        if let Event::Window(baseview::WindowEvent::Resized(window_info)) = event {
            self.follow_resize(&window_info);
        }
        // Keys go to the host, drags are refused.
        EventStatus::Ignored
    }

    fn panicked_status() -> EventStatus {
        EventStatus::Ignored
    }

    fn paint_line(&mut self, window: &mut Window) {
        let size = calculate_screen_rect(self.physical_size, self.points_per_pixel).size();
        let (mut ctx, mut output) = stop::line_pass(size, self.pixels_per_point);
        self.renderer.render(
            #[cfg(feature = "opengl")]
            window,
            Rgba::BLACK,
            self.physical_size,
            self.pixels_per_point,
            &mut ctx,
            &mut output,
        );
    }

    fn line_failed(&mut self, _window: &mut Window) {
        // The renderer may have panicked with its context current on the host's thread.
        #[cfg(feature = "opengl")]
        if let Some(context) = _window.gl_context() {
            unsafe { context.make_not_current() };
        }
    }

    fn run_frame(&mut self, window: &mut Window) {
        let Some(state) = &mut self.user_state else {
            return;
        };

        // PATCH: reactive passes. Upstream ran the whole egui pass (and the
        // application's update) on every platform frame and only skipped the GL render; now a
        // frame without input whose requested repaint is not due yet does nothing.
        if !self.input_pending && !self.repaint_after.is_some_and(|t| Instant::now() >= t) {
            return;
        }
        self.input_pending = false;

        self.egui_input.time = Some(self.start_time.elapsed().as_secs_f64());
        // PATCH: the context's zoom factor scales the content (points per pixel).
        let zoom = self.egui_ctx.zoom_factor();
        self.egui_input.screen_rect = Some(calculate_screen_rect(
            self.physical_size,
            self.points_per_pixel / zoom,
        ));

        // PATCH: the application's raw-input filter.
        let mut input = self.egui_input.take();
        if let Some(h) = APP_HOOKS.get() {
            (h.input)(&mut input);
        }
        self.egui_ctx.begin_pass(input);

        //let mut repaint_requested = false;
        let mut queue = Queue::new(
            &mut self.bg_color,
            &mut self.close_requested,
            &mut self.physical_size,
        );

        (self.user_update)(&self.egui_ctx, &mut queue, state);

        if self.close_requested {
            window.close();
        }

        // Prevent data from being allocated every frame by storing this
        // in a member field.
        let mut full_output = self.egui_ctx.end_pass();

        let Some(viewport_output) = full_output.viewport_output.get(&self.viewport_id) else {
            // The main window was closed by egui.
            window.close();
            return;
        };

        for command in viewport_output.commands.iter() {
            match command {
                ViewportCommand::Close => {
                    window.close();
                }
                ViewportCommand::InnerSize(size) => {
                    let (w, h) = (size.x.max(1.0) as f64, size.y.max(1.0) as f64);
                    window.resize(baseview::Size {
                        width: w,
                        height: h,
                    });
                    // PATCH: baseview reports no Resized event for a resize the
                    // window itself asked for (macOS sends one only on a backing change), so
                    // the screen rect and the render size stayed at the old size. Follow the
                    // new logical size at the current scale from the next frame on.
                    let ppp = self.pixels_per_point as f64;
                    self.physical_size = PhySize {
                        width: (w * ppp).round() as u32,
                        height: (h * ppp).round() as u32,
                    };
                    self.repaint_after = Some(Instant::now());
                }
                _ => {}
            }
        }

        let now = Instant::now();
        let repaint_delay = viewport_output.repaint_delay;
        // PATCH: a pass the application marked unchanged ([`mark_unchanged`]) and
        // that egui wants no immediate repaint for draws nothing.
        let unchanged = self
            .egui_ctx
            .data_mut(|d| d.remove_temp::<bool>(egui::Id::new(UNCHANGED_ID)))
            .unwrap_or(false);
        // PATCH: upstream dropped the texture changes of a pass that is not painted
        // (stale or missing textures later). Every pass merges its delta into the pending one; a
        // painted pass uploads all of it.
        merge_textures_delta(
            &mut self.pending_textures,
            std::mem::take(&mut full_output.textures_delta),
        );
        // PATCH: unless its shapes are not those on screen, or an earlier pass left
        // pixels that no paint has shown.
        let do_repaint_now = paint_due(
            unchanged,
            !self.pending_textures.set.is_empty(),
            &full_output.shapes,
            &self.painted_shapes,
            self.repaint_after,
            now,
            repaint_delay,
        );

        if do_repaint_now {
            full_output.textures_delta = std::mem::take(&mut self.pending_textures);
            self.painted_shapes.clone_from(&full_output.shapes);
            self.renderer.render(
                #[cfg(feature = "opengl")]
                window,
                self.bg_color,
                self.physical_size,
                // PATCH: render at the zoomed scale.
                self.pixels_per_point * self.egui_ctx.zoom_factor(),
                &mut self.egui_ctx,
                &mut full_output,
            );

        }
        // PATCH: the next pass comes when the pass just run asked for it (upstream:
        // None after a render, as every frame ran a pass anyway); None = on input only.
        // PATCH: a pass that did not paint never pushes an armed repaint later.
        self.repaint_after =
            next_repaint_after(do_repaint_now, self.repaint_after, now, repaint_delay);

        for command in full_output.platform_output.commands {
            match command {
                egui::OutputCommand::CopyText(text) => {
                    if let Some(clipboard_ctx) = &mut self.clipboard_ctx {
                        if let Err(err) = clipboard_ctx.set_contents(text) {
                            log::error!("Copy/Cut error: {}", err);
                        }
                    }
                }
                egui::OutputCommand::CopyImage(_) => {
                    log::warn!("Copying images is not supported in egui_baseview.");
                }
                egui::OutputCommand::OpenUrl(open_url) => {
                    if let Err(err) = open::that_detached(&open_url.url) {
                        log::error!("Open error: {}", err);
                    }
                }
            }
        }

        let cursor_icon =
            crate::translate::translate_cursor_icon(full_output.platform_output.cursor_icon);
        if self.current_cursor_icon != cursor_icon {
            self.current_cursor_icon = cursor_icon;

            // TODO: Set mouse cursor for MacOS once baseview supports it.
            #[cfg(not(target_os = "macos"))]
            window.set_mouse_cursor(cursor_icon);
        }

        // A temporary workaround for keyboard input not working sometimes in Windows.
        // See https://github.com/BillyDM/egui-baseview/issues/20
        #[cfg(feature = "windows_keyboard_workaround")]
        {
            #[cfg(target_os = "windows")]
            {
                if !full_output.platform_output.events.is_empty()
                    || full_output.platform_output.ime.is_some()
                {
                    window.focus();
                }
            }
        }
    }

    fn run_event(&mut self, _window: &mut Window, event: Event) -> EventStatus {
        // PATCH: any event wakes the next frame's pass.
        self.input_pending = true;
        match &event {
            baseview::Event::Mouse(event) => match event {
                baseview::MouseEvent::CursorMoved {
                    position,
                    modifiers,
                } => {
                    self.update_modifiers(modifiers);

                    // PATCH: logical position -> zoomed points.
                    let z = self.egui_ctx.zoom_factor();
                    let pos = pos2(position.x as f32 / z, position.y as f32 / z);
                    self.pointer_pos_in_points = Some(pos);
                    self.egui_input.events.push(egui::Event::PointerMoved(pos));
                }
                baseview::MouseEvent::ButtonPressed { button, modifiers } => {
                    self.update_modifiers(modifiers);

                    if let Some(pos) = self.pointer_pos_in_points {
                        if let Some(button) = crate::translate::translate_mouse_button(*button) {
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button,
                                pressed: true,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                }
                baseview::MouseEvent::ButtonReleased { button, modifiers } => {
                    self.update_modifiers(modifiers);

                    if let Some(pos) = self.pointer_pos_in_points {
                        if let Some(button) = crate::translate::translate_mouse_button(*button) {
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button,
                                pressed: false,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                }
                baseview::MouseEvent::WheelScrolled {
                    delta: scroll_delta,
                    modifiers,
                } => {
                    self.update_modifiers(modifiers);

                    #[allow(unused_mut)]
                    let (unit, mut delta) = match scroll_delta {
                        baseview::ScrollDelta::Lines { x, y } => {
                            (egui::MouseWheelUnit::Line, egui::vec2(*x, *y))
                        }

                        baseview::ScrollDelta::Pixels { x, y } => (
                            egui::MouseWheelUnit::Point,
                            egui::vec2(*x, *y) * self.points_per_pixel,
                        ),
                    };

                    if cfg!(target_os = "macos") {
                        // This is still buggy in winit despite
                        // https://github.com/rust-windowing/winit/issues/1695 being closed
                        //
                        // TODO: See if this is an issue in baseview as well.
                        delta.x *= -1.0;
                    }

                    self.egui_input.events.push(egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers: self.egui_input.modifiers,
                    });
                }
                baseview::MouseEvent::CursorLeft => {
                    self.pointer_pos_in_points = None;
                    self.egui_input.events.push(egui::Event::PointerGone);
                }
                // PATCH: file drag-and-drop to egui's hovered/dropped files.
                other => {
                    if let Some(status) = apply_drag_event(&mut self.egui_input, other) {
                        return status;
                    }
                }
            },
            baseview::Event::Keyboard(event) => {
                use keyboard_types::Code;

                let pressed = event.state == keyboard_types::KeyState::Down;

                // PATCH: take the modifier state the key event carries (a host may
                // deliver a key without the flags-changed event of its modifiers); the
                // modifier-key arms below still apply the key's own press/release on top.
                self.update_modifiers(&event.modifiers);

                // PATCH/11: the application decides per key whether the key is used
                // or passes to the host (unless a text field has the focus).
                if key_goes_to_host(
                    &self.egui_ctx,
                    crate::translate::translate_virtual_key(&event.key),
                    self.egui_input.modifiers,
                    APP_HOOKS.get().map(|h| h.pass_key),
                ) {
                    return EventStatus::Ignored;
                }

                match event.code {
                    Code::ShiftLeft | Code::ShiftRight => self.egui_input.modifiers.shift = pressed,
                    Code::ControlLeft | Code::ControlRight => {
                        self.egui_input.modifiers.ctrl = pressed;

                        #[cfg(not(target_os = "macos"))]
                        {
                            self.egui_input.modifiers.command = pressed;
                        }
                    }
                    Code::AltLeft | Code::AltRight => self.egui_input.modifiers.alt = pressed,
                    Code::MetaLeft | Code::MetaRight => {
                        #[cfg(target_os = "macos")]
                        {
                            self.egui_input.modifiers.mac_cmd = pressed;
                            self.egui_input.modifiers.command = pressed;
                        }
                        // prevent `rustfmt` from breaking this
                    }
                    _ => (),
                }

                if let Some(key) = crate::translate::translate_virtual_key(&event.key) {
                    self.egui_input.events.push(egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: event.repeat,
                        modifiers: self.egui_input.modifiers,
                    });
                }

                if pressed {
                    // VirtualKeyCode::Paste etc in winit are broken/untrustworthy,
                    // so we detect these things manually:
                    //
                    // TODO: See if this is an issue in baseview as well.
                    if is_cut_command(self.egui_input.modifiers, event.code) {
                        self.egui_input.events.push(egui::Event::Cut);
                    } else if is_copy_command(self.egui_input.modifiers, event.code) {
                        self.egui_input.events.push(egui::Event::Copy);
                    } else if is_paste_command(self.egui_input.modifiers, event.code) {
                        if let Some(clipboard_ctx) = &mut self.clipboard_ctx {
                            match clipboard_ctx.get_contents() {
                                Ok(contents) => {
                                    self.egui_input.events.push(egui::Event::Text(contents))
                                }
                                Err(err) => {
                                    log::error!("Paste error: {}", err);
                                }
                            }
                        }
                    } else if let keyboard_types::Key::Character(written) = &event.key {
                        if !self.egui_input.modifiers.ctrl && !self.egui_input.modifiers.command {
                            self.egui_input
                                .events
                                .push(egui::Event::Text(written.clone()));
                        }
                    }
                }
            }
            baseview::Event::Window(event) => match event {
                baseview::WindowEvent::Resized(window_info) => {
                    self.follow_resize(window_info);

                    // PATCH: zoomed points.
                    let screen_rect = calculate_screen_rect(
                        self.physical_size,
                        self.points_per_pixel / self.egui_ctx.zoom_factor(),
                    );

                    self.egui_input.screen_rect = Some(screen_rect);

                    let viewport_info = self
                        .egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap();
                    viewport_info.native_pixels_per_point = Some(self.pixels_per_point);
                    viewport_info.inner_rect = Some(screen_rect);

                    // Schedule to repaint on the next frame.
                    self.repaint_after = Some(Instant::now());
                }
                baseview::WindowEvent::Focused => {
                    apply_focus(&mut self.egui_input, self.viewport_id, true);
                }
                baseview::WindowEvent::Unfocused => {
                    apply_focus(&mut self.egui_input, self.viewport_id, false);
                }
                baseview::WindowEvent::WillClose => {}
            },
        }

        EventStatus::Captured
    }
}

/// PATCH/11: whether the window leaves a key event to the host. A focused text field
/// takes every key; else the application decides (`AppHooks::pass_key`), without it no key passes.
fn key_goes_to_host(
    ctx: &egui::Context,
    key: Option<egui::Key>,
    modifiers: egui::Modifiers,
    pass_key: Option<fn(Option<egui::Key>, egui::Modifiers) -> bool>,
) -> bool {
    !ctx.wants_keyboard_input() && pass_key.is_some_and(|pass| pass(key, modifiers))
}

/// PATCH: a focus event of the window. Upstream left `RawInput::focused` at its
/// default (true) for good.
pub fn apply_focus(input: &mut egui::RawInput, viewport: egui::ViewportId, focused: bool) {
    input.focused = focused;
    input.events.push(egui::Event::WindowFocused(focused));
    if let Some(v) = input.viewports.get_mut(&viewport) {
        v.focused = Some(focused);
    }
}

/// PATCH: whether the pass at `now` is painted. `unchanged`: the application marked
/// it so ([`mark_unchanged`]); that covers its own pixels only, so a pass whose shapes differ
/// from the painted ones (a menu, a dialog or a text drawn with egui) is painted all the same.
/// So is one with `pending` textures: pixels of an earlier pass that came before its repaint was
/// due, which nothing has shown yet.
pub fn paint_due(
    unchanged: bool,
    pending: bool,
    shapes: &[egui::epaint::ClippedShape],
    painted: &[egui::epaint::ClippedShape],
    repaint_after: Option<Instant>,
    now: Instant,
    delay: std::time::Duration,
) -> bool {
    delay.is_zero()
        || if unchanged {
            pending || shapes != painted
        } else {
            repaint_after.is_some_and(|t| now >= t)
        }
}

/// PATCH: baseview modifiers -> egui modifiers. On macOS `ctrl` is Control and
/// `mac_cmd` = `command` is Cmd (baseview reports NSCommandKeyMask as META); elsewhere `ctrl` =
/// `command` is Control. Pure, so the mapping is unit tested on every platform.
pub(crate) fn map_modifiers(modifiers: Modifiers, macos: bool) -> egui::Modifiers {
    let ctrl = modifiers.contains(Modifiers::CONTROL);
    let meta = modifiers.contains(Modifiers::META);
    egui::Modifiers {
        alt: modifiers.contains(Modifiers::ALT),
        ctrl,
        shift: modifiers.contains(Modifiers::SHIFT),
        mac_cmd: macos && meta,
        command: if macos { meta } else { ctrl },
    }
}

fn is_cut_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyX)
        || (cfg!(target_os = "windows")
            && modifiers.shift
            && keycode == keyboard_types::Code::Delete)
}

fn is_copy_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyC)
        || (cfg!(target_os = "windows")
            && modifiers.ctrl
            && keycode == keyboard_types::Code::Insert)
}

fn is_paste_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyV)
        || (cfg!(target_os = "windows")
            && modifiers.shift
            && keycode == keyboard_types::Code::Insert)
}

/// Calculate screen rectangle in logical size.
fn calculate_screen_rect(physical_size: PhySize, points_per_pixel: f32) -> Rect {
    let logical_size = (
        physical_size.width as f32 * points_per_pixel,
        physical_size.height as f32 * points_per_pixel,
    );
    Rect::from_min_size(Pos2::new(0f32, 0f32), vec2(logical_size.0, logical_size.1))
}

// PATCH: tests for the modifier mapping.
/// PATCH: applies a baseview drag-and-drop event to egui's raw input and returns
/// the status baseview hands back to the platform (macOS: the NSDragOperation of
/// draggingEntered/draggingUpdated and the BOOL of performDragOperation; Windows: the
/// IDropTarget `pdwEffect`). Files being dragged over the window are egui's `hovered_files`
/// (kept until the drag leaves or drops: `RawInput::take` clones them); a drop moves them to
/// `dropped_files` (taken by the next frame), in the order the platform lists them. A drag
/// with files is accepted as a copy (without the accept the platform never delivers the
/// drop); a drag without files is ignored. The drag position is not forwarded (no pointer
/// event: baseview's macOS position is in window coordinates, not the view's). `None`: not a
/// drag event.
pub fn apply_drag_event(
    input: &mut egui::RawInput,
    event: &baseview::MouseEvent,
) -> Option<EventStatus> {
    use baseview::{DropData, DropEffect, MouseEvent};
    let files = |data: &DropData| match data {
        DropData::Files(f) if !f.is_empty() => Some(f.clone()),
        _ => None,
    };
    Some(match event {
        MouseEvent::DragEntered { data, .. } | MouseEvent::DragMoved { data, .. } => {
            match files(data) {
                Some(f) => {
                    input.hovered_files = f
                        .into_iter()
                        .map(|path| egui::HoveredFile {
                            path: Some(path),
                            ..Default::default()
                        })
                        .collect();
                    EventStatus::AcceptDrop(DropEffect::Copy)
                }
                None => {
                    input.hovered_files.clear();
                    EventStatus::Ignored
                }
            }
        }
        MouseEvent::DragLeft => {
            input.hovered_files.clear();
            EventStatus::Ignored
        }
        MouseEvent::DragDropped { data, .. } => {
            input.hovered_files.clear();
            match files(data) {
                Some(f) => {
                    input.dropped_files.extend(f.into_iter().map(|path| {
                        egui::DroppedFile {
                            name: path
                                .file_name()
                                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                            path: Some(path),
                            ..Default::default()
                        }
                    }));
                    EventStatus::AcceptDrop(DropEffect::Copy)
                }
                None => EventStatus::Ignored,
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod kit_drop_tests {
    use super::apply_drag_event;
    use baseview::{DropData, DropEffect, EventStatus, MouseEvent, Point};
    use keyboard_types::Modifiers;
    use std::path::PathBuf;

    fn paths() -> Vec<PathBuf> {
        vec![PathBuf::from("/x/b.mtpreset"), PathBuf::from("/x/a.mtdrum")]
    }

    fn at(data: DropData) -> (Point, Modifiers, DropData) {
        (Point::new(10.0, 20.0), Modifiers::empty(), data)
    }

    const COPY: EventStatus = EventStatus::AcceptDrop(DropEffect::Copy);

    #[test]
    fn drag_with_files_hovers_then_drops_in_order() {
        let mut input = egui::RawInput::default();
        let (position, modifiers, data) = at(DropData::Files(paths()));
        let enter = MouseEvent::DragEntered {
            position,
            modifiers,
            data: data.clone(),
        };
        assert_eq!(apply_drag_event(&mut input, &enter), Some(COPY));
        let hovered: Vec<_> = input
            .hovered_files
            .iter()
            .map(|f| f.path.clone().unwrap())
            .collect();
        assert_eq!(hovered, paths());
        assert!(input.events.is_empty() && input.dropped_files.is_empty());
        let moved = MouseEvent::DragMoved {
            position,
            modifiers,
            data: data.clone(),
        };
        assert_eq!(apply_drag_event(&mut input, &moved), Some(COPY));
        assert_eq!(input.hovered_files.len(), 2);
        // A frame in between keeps the hover and has no drop yet.
        let frame = input.take();
        assert_eq!(frame.hovered_files.len(), 2);
        assert!(frame.dropped_files.is_empty());
        let drop = MouseEvent::DragDropped {
            position,
            modifiers,
            data,
        };
        assert_eq!(apply_drag_event(&mut input, &drop), Some(COPY));
        assert!(input.hovered_files.is_empty());
        let names: Vec<_> = input
            .dropped_files
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, ["b.mtpreset", "a.mtdrum"]);
        let dropped: Vec<_> = input
            .dropped_files
            .iter()
            .map(|f| f.path.clone().unwrap())
            .collect();
        assert_eq!(dropped, paths());
        assert!(
            input.events.is_empty(),
            "no pointer or key events from a drag"
        );
        // The next frame gets the drop once.
        assert_eq!(input.take().dropped_files.len(), 2);
        assert!(input.take().dropped_files.is_empty());
    }

    #[test]
    fn drag_left_clears_hover_and_nothing_drops() {
        let mut input = egui::RawInput::default();
        let (position, modifiers, data) = at(DropData::Files(paths()));
        let enter = MouseEvent::DragEntered {
            position,
            modifiers,
            data,
        };
        apply_drag_event(&mut input, &enter);
        assert_eq!(
            apply_drag_event(&mut input, &MouseEvent::DragLeft),
            Some(EventStatus::Ignored)
        );
        assert!(input.hovered_files.is_empty() && input.dropped_files.is_empty());
    }

    #[test]
    fn drag_without_files_is_not_accepted() {
        let mut input = egui::RawInput::default();
        for data in [DropData::None, DropData::Files(Vec::new())] {
            let (position, modifiers, data) = at(data);
            let enter = MouseEvent::DragEntered {
                position,
                modifiers,
                data: data.clone(),
            };
            assert_eq!(
                apply_drag_event(&mut input, &enter),
                Some(EventStatus::Ignored)
            );
            let drop = MouseEvent::DragDropped {
                position,
                modifiers,
                data,
            };
            assert_eq!(
                apply_drag_event(&mut input, &drop),
                Some(EventStatus::Ignored)
            );
        }
        assert!(input.hovered_files.is_empty() && input.dropped_files.is_empty());
    }

    #[test]
    fn other_mouse_events_are_not_drag_events() {
        let mut input = egui::RawInput::default();
        assert_eq!(apply_drag_event(&mut input, &MouseEvent::CursorLeft), None);
        let moved = MouseEvent::CursorMoved {
            position: Point::new(1.0, 2.0),
            modifiers: Modifiers::empty(),
        };
        assert_eq!(apply_drag_event(&mut input, &moved), None);
        assert_eq!(input, egui::RawInput::default());
    }
}

#[cfg(test)]
mod kit_modifier_tests {
    use super::map_modifiers;
    use keyboard_types::Modifiers;

    #[test]
    fn macos_cmd_is_command_and_ctrl_is_not() {
        let m = map_modifiers(Modifiers::META, true);
        assert!(m.command && m.mac_cmd && !m.ctrl);
        let m = map_modifiers(Modifiers::CONTROL, true);
        assert!(m.ctrl && !m.command && !m.mac_cmd);
        let m = map_modifiers(Modifiers::META | Modifiers::SHIFT | Modifiers::ALT, true);
        assert!(m.command && m.shift && m.alt && !m.ctrl);
    }

    #[test]
    fn other_platforms_ctrl_is_command_and_meta_is_ignored() {
        let m = map_modifiers(Modifiers::CONTROL, false);
        assert!(m.ctrl && m.command && !m.mac_cmd);
        let m = map_modifiers(Modifiers::META, false);
        assert!(!m.ctrl && !m.command && !m.mac_cmd);
        assert_eq!(map_modifiers(Modifiers::empty(), false), egui::Modifiers::NONE);
        assert_eq!(map_modifiers(Modifiers::empty(), true), egui::Modifiers::NONE);
    }
}

/// PATCH: egui temp-data key of [`mark_unchanged`].
const UNCHANGED_ID: &str = "kit-unchanged";

/// PATCH: tells the window that this pass changed nothing on screen, so the frame
/// skips the GL render unless egui itself asks for an immediate repaint (input, widgets). Call
/// it from the update closure.
pub fn mark_unchanged(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(UNCHANGED_ID), true));
}

/// PATCH: process-wide application hooks of every window.
pub struct AppHooks {
    /// Runs on the raw input of each frame before egui sees it.
    pub input: fn(&mut egui::RawInput),
    /// PATCH: called for each key event (press and release) with the key and the
    /// modifiers it carries (`None` for keys egui has no name for, such as the modifier keys).
    /// `true`: the event is not taken (EventStatus::Ignored), so the host gets it.
    pub pass_key: fn(Option<egui::Key>, egui::Modifiers) -> bool,
}

static APP_HOOKS: std::sync::OnceLock<AppHooks> = std::sync::OnceLock::new();

/// PATCH: installs the hooks (the first call wins).
pub fn set_app_hooks(h: AppHooks) {
    let _ = APP_HOOKS.set(h);
}

/// PATCH: merges the texture changes of a newer pass into the pending (not yet
/// uploaded) ones, so that uploading the result equals uploading both in order. A whole-image
/// set replaces the pending sets of its id; partial sets stay in order after them. A set also
/// drops a pending free of its id (the renderer frees after the sets, which would free the new
/// image). A free drops the pending sets of its id and is kept.
pub fn merge_textures_delta(pending: &mut egui::TexturesDelta, newer: egui::TexturesDelta) {
    for (id, delta) in newer.set {
        if delta.pos.is_none() {
            pending.set.retain(|(i, _)| *i != id);
        }
        pending.free.retain(|i| *i != id);
        pending.set.push((id, delta));
    }
    for id in newer.free {
        pending.set.retain(|(i, _)| *i != id);
        if !pending.free.contains(&id) {
            pending.free.push(id);
        }
    }
}

/// PATCH: the repaint time after a pass. A painted pass arms `now + delay` (`None`:
/// on input only). A pass that did not paint keeps an armed time that is still ahead when that
/// is earlier (it never pushes a requested repaint later); a due time was consumed by the pass.
pub fn next_repaint_after(
    painted: bool,
    armed: Option<Instant>,
    now: Instant,
    delay: std::time::Duration,
) -> Option<Instant> {
    let fresh = now.checked_add(delay);
    if painted {
        return fresh;
    }
    match (armed.filter(|t| *t > now), fresh) {
        (Some(t), Some(f)) => Some(t.min(f)),
        (Some(t), None) => Some(t),
        (None, f) => f,
    }
}

#[cfg(test)]
mod kit_patch14_tests {
    use super::{
        apply_focus, key_goes_to_host, merge_textures_delta, next_repaint_after, paint_due,
    };
    use egui::epaint::{ImageData, ImageDelta, TextureId};
    use egui::TexturesDelta;
    use egui::{Color32, ColorImage, TextureOptions};
    use std::time::{Duration, Instant};

    fn img(c: u8, pos: Option<[usize; 2]>) -> ImageDelta {
        let im = ImageData::Color(ColorImage::new([2, 2], Color32::from_gray(c)).into());
        match pos {
            None => ImageDelta::full(im, TextureOptions::NEAREST),
            Some(p) => ImageDelta::partial(p, im, TextureOptions::NEAREST),
        }
    }

    fn delta(set: Vec<(TextureId, ImageDelta)>, free: Vec<TextureId>) -> TexturesDelta {
        TexturesDelta { set, free }
    }

    fn tag(d: &ImageDelta) -> (u8, Option<[usize; 2]>) {
        match &d.image {
            ImageData::Color(c) => (c.pixels[0].r(), d.pos),
            _ => unreachable!(),
        }
    }

    fn tags(p: &TexturesDelta) -> Vec<(TextureId, u8, Option<[usize; 2]>)> {
        p.set.iter().map(|(i, d)| (*i, tag(d).0, tag(d).1)).collect()
    }

    const A: TextureId = TextureId::Managed(1);
    const B: TextureId = TextureId::Managed(2);

    #[test]
    fn full_set_replaces_partials_stay_in_order() {
        let mut p = TexturesDelta::default();
        merge_textures_delta(&mut p, delta(vec![(A, img(1, None)), (B, img(2, None))], vec![]));
        merge_textures_delta(&mut p, delta(vec![(A, img(3, Some([0, 0])))], vec![]));
        merge_textures_delta(&mut p, delta(vec![(A, img(4, Some([1, 1])))], vec![]));
        assert_eq!(
            tags(&p),
            vec![(A, 1, None), (B, 2, None), (A, 3, Some([0, 0])), (A, 4, Some([1, 1]))]
        );
        merge_textures_delta(&mut p, delta(vec![(A, img(5, None))], vec![]));
        assert_eq!(tags(&p), vec![(B, 2, None), (A, 5, None)]);
        assert!(p.free.is_empty());
    }

    #[test]
    fn free_drops_sets_and_a_later_set_drops_the_free() {
        let mut p = TexturesDelta::default();
        merge_textures_delta(&mut p, delta(vec![(A, img(1, None)), (B, img(2, None))], vec![]));
        merge_textures_delta(&mut p, delta(vec![], vec![A]));
        assert_eq!(tags(&p), vec![(B, 2, None)]);
        assert_eq!(p.free, vec![A]);
        merge_textures_delta(&mut p, delta(vec![], vec![A]));
        assert_eq!(p.free, vec![A]);
        // Set after free: the renderer frees after uploading, so the free must go.
        merge_textures_delta(&mut p, delta(vec![(A, img(7, None))], vec![]));
        assert_eq!(tags(&p), vec![(B, 2, None), (A, 7, None)]);
        assert!(p.free.is_empty());
    }

    #[test]
    fn empty_merge_is_identity() {
        let mut p = TexturesDelta::default();
        merge_textures_delta(&mut p, delta(vec![(A, img(1, None))], vec![B]));
        merge_textures_delta(&mut p, TexturesDelta::default());
        assert_eq!(tags(&p), vec![(A, 1, None)]);
        assert_eq!(p.free, vec![B]);
    }

    #[test]
    fn a_focused_text_field_keeps_every_key() {
        fn unused(key: Option<egui::Key>, _: egui::Modifiers) -> bool {
            key != Some(egui::Key::Z)
        }
        let ctx = egui::Context::default();
        let mods = egui::Modifiers::NONE;
        let space = Some(egui::Key::Space);
        let mut text = String::new();
        let mut pass = |focus: bool| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let field = ui.text_edit_singleline(&mut text);
                    if focus {
                        field.request_focus();
                    } else {
                        field.surrender_focus();
                    }
                });
            });
        };
        pass(false);
        assert!(key_goes_to_host(&ctx, space, mods, Some(unused)));
        assert!(key_goes_to_host(&ctx, None, mods, Some(unused)), "a modifier key");
        assert!(!key_goes_to_host(&ctx, Some(egui::Key::Z), mods, Some(unused)));
        assert!(!key_goes_to_host(&ctx, space, mods, None));
        pass(true);
        assert!(!key_goes_to_host(&ctx, space, mods, Some(unused)));
        assert!(!key_goes_to_host(&ctx, None, mods, Some(unused)));
        pass(false);
        assert!(key_goes_to_host(&ctx, space, mods, Some(unused)));
    }

    #[test]
    fn focus_events_reach_the_input_of_every_later_pass() {
        let id = egui::ViewportId::ROOT;
        let mut i = egui::RawInput::default();
        assert!(i.focused, "unknown counts as focused");
        for on in [false, true] {
            apply_focus(&mut i, id, on);
            let first = i.take();
            assert_eq!(first.events, vec![egui::Event::WindowFocused(on)]);
            assert_eq!(first.viewports[&id].focused, Some(on));
            assert!(first.focused == on && i.take().focused == on);
        }
    }

    #[test]
    fn unchanged_pass_paints_only_new_shapes() {
        let now = Instant::now();
        let shape = |x: f32| egui::epaint::ClippedShape {
            clip_rect: egui::Rect::EVERYTHING,
            shape: egui::Shape::circle_filled(egui::pos2(x, 0.0), 1.0, egui::Color32::RED),
        };
        let (a, b) = ([shape(1.0)], [shape(2.0)]);
        let ms = Duration::from_millis(20);
        assert!(!paint_due(true, false, &a, &a, Some(now), now, ms));
        assert!(paint_due(true, false, &b, &a, Some(now), now, ms));
        assert!(paint_due(true, false, &a, &a, None, now, Duration::ZERO));
        assert!(paint_due(false, false, &a, &a, Some(now), now, ms));
        assert!(!paint_due(false, false, &b, &a, Some(now + ms), now, ms));
    }

    /// New pixels in a pass before the armed time are not painted by it; the pass at that time
    /// has nothing new of its own and must show them.
    #[test]
    fn unchanged_pass_paints_the_pixels_an_earlier_pass_left() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let armed = Some(now + ms(5));
        assert!(!paint_due(false, true, &[], &[], armed, now, ms(20)));
        let armed = next_repaint_after(false, armed, now, ms(20));
        assert_eq!(armed, Some(now + ms(5)));
        assert!(paint_due(true, true, &[], &[], armed, now + ms(5), ms(20)));
    }

    #[test]
    fn unpainted_pass_never_pushes_an_armed_repaint_later() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        // Painted: always now + delay.
        assert_eq!(next_repaint_after(true, Some(now + ms(5)), now, ms(20)), Some(now + ms(20)));
        assert_eq!(next_repaint_after(true, Some(now), now, Duration::MAX), None);
        // Unpainted, armed ahead: kept when earlier.
        assert_eq!(next_repaint_after(false, Some(now + ms(5)), now, ms(20)), Some(now + ms(5)));
        assert_eq!(next_repaint_after(false, Some(now + ms(30)), now, ms(20)), Some(now + ms(20)));
        assert_eq!(next_repaint_after(false, Some(now + ms(5)), now, Duration::MAX), Some(now + ms(5)));
        // Unpainted, armed time due (consumed by this pass) or none: now + delay.
        assert_eq!(next_repaint_after(false, Some(now), now, ms(20)), Some(now + ms(20)));
        assert_eq!(next_repaint_after(false, None, now, ms(20)), Some(now + ms(20)));
        assert_eq!(next_repaint_after(false, None, now, Duration::MAX), None);
        // Input passes 5 ms apart that do not paint: the 20 ms repaint stays where it was.
        let mut armed = Some(now + ms(20));
        for t in [1, 6, 11, 16] {
            armed = next_repaint_after(false, armed, now + ms(t), ms(20));
        }
        assert_eq!(armed, Some(now + ms(20)));
    }
}
