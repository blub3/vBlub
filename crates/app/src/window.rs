//! The window, its drawing, and the dialogs of the system.

use crate::{
    app::{App, News, Places},
    controller,
    guest::GuestInput,
    logo,
    model::{Action, FileFor, Model, Preference, ScreenPicture},
    picture::{Change, Screen},
    shortcut::Key,
    style, views,
    waker::Waker,
};
use egui::ViewportId;
use egui_wgpu::{RendererOptions, SurfaceConfig, WgpuConfiguration, WgpuSetup, winit::Painter};
use egui_winit::accesskit_winit;
use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use vblub_control::Pad;
use vblub_input::{Hold, HostMouse, PATIENCE, WholeKeyboard, fill_display};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{DeviceEvent, DeviceId, ElementState, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    platform::modifier_supplement::KeyEventExtModifierSupplement,
    window::{Fullscreen, Window, WindowId},
};

const TITLE: &str = "vBlub";
#[cfg(target_os = "linux")]
const NAME: &str = "io.github.blub3.vblub";
const SIZE: LogicalSize<u32> = LogicalSize::new(1280, 860);
const LEAST_SIZE: LogicalSize<u32> = LogicalSize::new(760, 480);

const TIME_PER_PICTURE: Duration = Duration::from_millis(33);
/// For the small pictures on the cards, of which there can be many
const TIME_PER_SMALL_PICTURE: Duration = Duration::from_millis(200);
/// The last one can come a moment after the machine paused.
const TIME_PER_PAUSED_PICTURE: Duration = Duration::from_millis(500);

type Error = Box<dyn std::error::Error>;

/// Wakes the window up.
pub(crate) enum Wake {
    News,
    /// Something is due.
    Time,
    Draw(Duration),
    /// From a screen reader
    Access(accesskit_winit::Event),
    /// What a person does with a game controller
    Controller(Pad),
}

impl From<accesskit_winit::Event> for Wake {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::Access(event)
    }
}

struct Open {
    window: Arc<Window>,
    painter: Painter,
    input: egui_winit::State,
    /// The screens that were visible, with what the pages show of them
    screens: BTreeMap<String, (Screen, Option<ScreenPicture>)>,
    mouse: HostMouse,
    /// The desktop gets no keys.
    keyboard: Option<WholeKeyboard>,
    /// Nobody can see the window.
    is_covered: bool,
    /// A machine fills the display. How the window was before
    before_full: Option<Before>,
}

/// How a window was before it filled the display
enum Before {
    /// The window manager knows it.
    Known,
    /// For winit
    Winit(Option<Fullscreen>),
}

struct Handler {
    app: App,
    ctx: egui::Context,
    proxy: EventLoopProxy<Wake>,
    waker: Waker,
    open: Option<Open>,
    /// When to draw next, if nothing happens before
    draw_at: Option<Instant>,
    /// When to look at the visible screen of a machine next
    picture_at: Option<Instant>,
    /// When the small pictures may be read again
    small_at: Option<Instant>,
    guest: GuestInput,
    /// Whether game controllers are watched. Not before a machine wants one
    has_controllers: bool,
    modifiers: ModifiersState,
    /// Each open file dialog has a clone.
    dialogs: Arc<()>,
    failure: Option<Error>,
}

/// Shows the interface until somebody closes it and all machines are saved.
///
/// Must be called on the main thread, which macOS requires.
pub fn show(places: Places) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    if !crate::failure::has_desktop(|name| std::env::var_os(name)) {
        return Err(crate::failure::NO_DESKTOP.into());
    }
    let mut builder = EventLoop::with_user_event();
    vblub_input::watch_mouse(&mut builder);
    // Its shortcuts, for example Command+Q, belong to the guest that is typed into.
    #[cfg(target_os = "macos")]
    winit::platform::macos::EventLoopBuilderExtMacOS::with_default_menu(&mut builder, false);
    let events = builder.build()?;
    let proxy = events.create_proxy();
    let ctx = egui::Context::default();
    style::apply(&ctx);
    let drawing = proxy.clone();
    ctx.set_request_repaint_callback(move |info| _ = drawing.send_event(Wake::Draw(info.delay)));
    let sleeper = proxy.clone();
    let waker = Waker::new(move |wake| sleeper.send_event(wake).is_ok())?;
    let news = waker.clone();
    let mut handler = Handler {
        app: App::new(places, move || news.tell_news()),
        ctx,
        proxy,
        waker,
        open: None,
        draw_at: None,
        picture_at: None,
        small_at: None,
        guest: GuestInput::default(),
        has_controllers: false,
        modifiers: ModifiersState::empty(),
        dialogs: Arc::new(()),
        failure: None,
    };
    events.run_app(&mut handler)?;
    handler.app.end();
    handler.failure.map_or(Ok(()), Err)
}

impl Handler {
    fn open_window(&self, events: &ActiveEventLoop) -> Result<Open, Error> {
        // Hidden until a screen reader could connect
        let attributes = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(SIZE)
            .with_min_inner_size(LEAST_SIZE)
            .with_window_icon(logo::icon())
            .with_visible(false);
        #[cfg(windows)]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes.with_taskbar_icon(logo::icon())
        };
        // Wayland takes the icon from the file with this name, which is in the
        // package.
        #[cfg(target_os = "linux")]
        let attributes = {
            use winit::platform::{wayland, x11};
            let attributes =
                wayland::WindowAttributesExtWayland::with_name(attributes, NAME, "vblub-app");
            x11::WindowAttributesExtX11::with_name(attributes, NAME, "vblub-app")
        };
        let window = Arc::new(events.create_window(attributes)?);
        let configuration = WgpuConfiguration {
            wgpu_setup: WgpuSetup::from_display_handle(events.owned_display_handle()),
            surface: SurfaceConfig::LOW_LATENCY,
            ..Default::default()
        };
        let ctx = self.ctx.clone();
        let options = RendererOptions::default();
        let mut painter = pollster::block_on(Painter::new(ctx, configuration, false, options));
        pollster::block_on(painter.set_window(ViewportId::ROOT, Some(window.clone())))?;
        let mut input = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            painter.max_texture_side(),
        );
        input.init_accesskit(events, &window, self.proxy.clone());
        window.set_visible(true);
        Ok(Open {
            window,
            painter,
            input,
            screens: BTreeMap::new(),
            mouse: HostMouse::default(),
            keyboard: None,
            is_covered: false,
            before_full: None,
        })
    }

    fn draw(&mut self, events: &ActiveEventLoop) {
        let Some(open) = &mut self.open else {
            return;
        };
        self.draw_at = None;
        let input = open.input.take_egui_input(&open.window);
        let model = &mut self.app.model;
        let mut actions = Vec::new();
        let output = self
            .ctx
            .run_ui(input, |ui| actions.extend(views::show(ui, model)));
        open.input.handle_platform_output_with_event_loop(
            &open.window,
            events,
            output.platform_output,
        );
        let scale = output.pixels_per_point;
        let shapes = self.ctx.tessellate(output.shapes, scale);
        let mut textures = output.textures_delta;
        open.painter.paint_and_update_textures(
            ViewportId::ROOT,
            scale,
            egui::Rgba::from(style::PAGE).to_array(),
            &shapes,
            &mut textures,
            vec![],
            &open.window,
        );
        if !actions.is_empty() {
            for action in actions {
                if let Action::TypeClipboard(id) = action {
                    let text = open.input.clipboard_text();
                    self.app.type_text(id, text);
                } else {
                    self.app.act(action);
                }
            }
            open.window.request_redraw();
        }
        self.guest.point(&self.app.model);
        self.open_dialog();
        self.settle();
    }

    /// Asks for a file. The dialog belongs to the main thread, but waiting for
    /// its end does not.
    fn open_dialog(&mut self) {
        let (Some(open), Some(purpose)) = (&self.open, self.app.wanted_file.take()) else {
            return;
        };
        let title = match purpose {
            FileFor::NewFirmware | FileFor::Firmware => "Choose the firmware",
            FileFor::NewDvd | FileFor::Dvd | FileFor::OtherDisc => {
                "Choose the image of a CD or DVD"
            }
            FileFor::NewDisk => "Choose the image of a hard disk",
            FileFor::GpuRom | FileFor::NewGpuRom => "Choose the ROM of a Radeon 9700 or 9000 Pro",
            FileFor::Shared => "Choose the folder that the machine can read",
            FileFor::Report => "Save the report",
            FileFor::Machines => "Choose the folder of the machines",
            FileFor::Files => "Choose the folder of your discs and ROMs",
        };
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(title)
            .set_parent(&open.window);
        if let Some(folder) = self.app.model.folder_for(purpose) {
            dialog = dialog.set_directory(folder);
        }
        let messenger = self.app.messenger();
        let is_open = self.dialogs.clone();
        let start = Instant::now();
        let send = move |file: Option<rfd::FileHandle>| {
            let path = file.map(|file| file.path().to_path_buf());
            drop(is_open);
            messenger.send(News::after_dialog(purpose, path, start.elapsed()));
        };
        match purpose {
            FileFor::Machines | FileFor::Files | FileFor::Shared => {
                let choice = dialog.pick_folder();
                thread::spawn(move || send(pollster::block_on(choice)));
            }
            FileFor::Report => {
                let choice = dialog.set_file_name("vBlub report.txt").save_file();
                thread::spawn(move || send(pollster::block_on(choice)));
            }
            _ => {
                let choice = dialog.pick_file();
                thread::spawn(move || send(pollster::block_on(choice)));
            }
        }
    }

    fn redraw(&self) {
        if let Some(open) = &self.open {
            open.window.request_redraw();
        }
    }

    fn end_if_possible(&self, events: &ActiveEventLoop) {
        if self.app.may_end() {
            events.exit();
        }
    }
}

/// Lets go of the texture that egui has for a screen.
fn forget(painter: &Painter, picture: Option<ScreenPicture>) {
    if let (Some(state), Some(picture)) = (painter.render_state(), picture) {
        let texture = egui::TextureId::User(picture.texture);
        state.renderer.write().free_texture(&texture);
    }
}

impl Open {
    /// Brings a new picture of a machine to the window. Returns whether there
    /// was one.
    fn update_screen(&mut self, app: &mut App, id: &str) -> bool {
        let Some(state) = self.painter.render_state() else {
            return false;
        };
        let Some(reader) = app.picture(id) else {
            return false;
        };
        let new = || (Screen::new(&state.device, &state.queue), None);
        let (screen, picture) = self.screens.entry(id.into()).or_insert_with(new);
        let change = screen.update(reader);
        match change {
            Change::None => return false,
            Change::Contents => {}
            Change::Off => forget(&self.painter, picture.take()),
            Change::Texture(view, size) => {
                forget(&self.painter, picture.take());
                let filter = wgpu::FilterMode::Linear;
                let mut renderer = state.renderer.write();
                let id = renderer.register_native_texture(&state.device, &view, filter);
                if let egui::TextureId::User(texture) = id {
                    *picture = Some(ScreenPicture { texture, size });
                }
            }
        }
        // Also without a new texture: after a snapshot, the machine has a new
        // process, and the page does not know its picture yet.
        if let Some(screen) = app.model.screens.get_mut(id) {
            screen.picture = *picture;
        }
        true
    }

    /// Fills the display that the window is on, or makes the window what it was.
    fn fill_display(&mut self, fills: bool) {
        if fills == self.before_full.is_some() {
            return;
        }
        // The menu bar of macOS would come at the same edge as that of a guest.
        #[cfg(target_os = "macos")]
        winit::platform::macos::WindowExtMacOS::set_borderless_game(&*self.window, fills);
        match self.before_full.take() {
            Some(Before::Known) => {
                fill_display(&self.window, false);
            }
            Some(Before::Winit(before)) => self.window.set_fullscreen(before),
            None if fill_display(&self.window, true) => self.before_full = Some(Before::Known),
            None => {
                self.before_full = Some(Before::Winit(self.window.fullscreen()));
                let here = Fullscreen::Borderless(None);
                self.window.set_fullscreen(Some(here));
            }
        }
        self.window.request_redraw();
    }

    /// Forgets the screens of machines that are gone.
    fn remove_screens(&mut self, model: &Model) {
        let painter = &self.painter;
        self.screens.retain(|id, (_, picture)| {
            let is_there = model.screens.contains_key(id);
            if !is_there {
                forget(painter, picture.take());
            }
            is_there
        });
    }
}

impl Handler {
    /// Does what follows from events: sends input to machines, and takes or
    /// gives back the host's mouse.
    fn settle(&mut self) {
        self.guest.check(&mut self.app.model);
        if self.guest.wants_controller(&self.app.model) && !self.has_controllers {
            self.has_controllers = true;
            let proxy = self.proxy.clone();
            controller::watch(move |pad| proxy.send_event(Wake::Controller(pad)).is_ok());
        }
        if let Some(shortcuts) = self.guest.chosen.take() {
            self.app
                .act(Action::Prefer(Preference::Shortcuts(shortcuts)));
        }
        for (id, input) in std::mem::take(&mut self.guest.waiting) {
            self.app.send_input(&id, input);
        }
        let Some(open) = &mut self.open else {
            return;
        };
        // While a dialog hangs on the window, macOS leaves it as large as it is.
        // The news of the dialog's end come here again.
        if Arc::strong_count(&self.dialogs) == 1 {
            open.fill_display(self.app.model.full_screen.is_some());
        }
        let has_mouse = &mut self.app.model.has_mouse;
        if *has_mouse != open.mouse.is_held() {
            *has_mouse = open.mouse.hold(&open.window, *has_mouse);
            open.window.request_redraw();
        }
        if !self.guest.wants_whole_keyboard(&self.app.model) {
            open.keyboard = None;
        } else if open.keyboard.is_none() {
            open.keyboard = WholeKeyboard::take(&open.window);
        }
    }

    /// Says that the window works, and hears whether a machine still has all keys.
    fn watch_keyboard(&mut self) {
        let keyboard = self.open.as_ref().and_then(|open| open.keyboard.as_ref());
        let text = match keyboard.map(WholeKeyboard::answer) {
            None => return,
            // Maybe nobody is there any more.
            Some(Hold::Waiting | Hold::Taken) => return self.settle(),
            Some(Hold::Refused) => {
                self.guest.wait_for_click();
                "Another program has the keyboard, so your desktop keeps its keys. A click into \
                 the screen tries it again."
            }
            Some(Hold::Lost) => {
                self.guest.release(&mut self.app.model);
                "vBlub took too long to answer, so your desktop has the keyboard again."
            }
        };
        self.app.model.complain(text);
        self.settle();
        self.redraw();
    }

    /// Does what is due by now.
    fn go_on(&mut self) {
        let now = Instant::now();
        if self.app.next_time().is_some_and(|time| time <= now) && self.app.go_on() {
            self.redraw();
        }
        if self.picture_at.is_some_and(|time| time <= now) {
            self.update_screens();
        }
        if self.draw_at.is_some_and(|time| time <= now) {
            self.draw_at = None;
            self.redraw();
        }
    }

    fn update_screens(&mut self) {
        self.picture_at = None;
        let Some(open) = &mut self.open else {
            return;
        };
        open.remove_screens(&self.app.model);
        let ids = self.app.model.visible_screens();
        if ids.is_empty() || open.is_covered {
            return;
        }
        let large = self.app.model.usable_screens();
        let now = Instant::now();
        let reads_small = self.small_at.is_none_or(|time| time <= now);
        if reads_small {
            self.small_at = Some(now + TIME_PER_SMALL_PICTURE);
        }
        let mut is_any_new = false;
        let mut time = TIME_PER_PAUSED_PICTURE;
        for id in &ids {
            let is_large = large.contains(id);
            if is_large || reads_small {
                is_any_new |= open.update_screen(&mut self.app, id);
            }
            if self.app.model.is_running(id) {
                time = time.min(if is_large {
                    TIME_PER_PICTURE
                } else {
                    TIME_PER_SMALL_PICTURE
                });
            }
        }
        if is_any_new {
            open.window.request_redraw();
        }
        self.picture_at = Some(Instant::now() + time);
    }

    /// Whether a machine got the event, so that the interface must not
    fn is_for_guest(&mut self, event: &WindowEvent) -> bool {
        let (guest, model) = (&mut self.guest, &mut self.app.model);
        match event {
            // Keys that were down already when the window came back. The window manager can
            // take it away for a moment in the middle of a shortcut, which would count twice.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: true,
                ..
            } if event.state == ElementState::Pressed => true,
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(key) = event.physical_key else {
                    return model.keyboard.is_some() || model.listening.is_some();
                };
                let pressed = event.state == ElementState::Pressed;
                let sign = event.key_without_modifiers();
                let own = Key::new(key, sign.to_text());
                guest.find_shortcut(model, key, own, pressed, event.repeat)
                    || guest.key(model, key, pressed, event.repeat)
            }
            // What the host makes of several keys
            WindowEvent::Ime(_) => model.keyboard.is_some(),
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = *state == ElementState::Pressed;
                vblub_input::button(*button)
                    .is_some_and(|button| guest.button(model, button, pressed))
            }
            WindowEvent::MouseWheel { delta, .. } => guest.turn_wheel(model, *delta),
            WindowEvent::CursorMoved { position, .. } => {
                guest.move_to(model, position.x, position.y);
                model.has_mouse
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                guest.change_modifiers(model, modifiers.state());
                false
            }
            WindowEvent::Focused(false) => {
                guest.leave(model);
                false
            }
            WindowEvent::Focused(true) => {
                guest.come_back();
                false
            }
            _ => false,
        }
    }

    /// Command+Q. Without the menu of the system, nobody else notices it.
    fn is_quit(&self, event: &WindowEvent) -> bool {
        let WindowEvent::KeyboardInput { event, .. } = event else {
            return false;
        };
        cfg!(target_os = "macos")
            && self.modifiers == ModifiersState::SUPER
            && event.state == ElementState::Pressed
            && event.physical_key == PhysicalKey::Code(KeyCode::KeyQ)
    }

    fn close(&mut self, events: &ActiveEventLoop) {
        self.app.ask_to_close();
        self.redraw();
        self.end_if_possible(events);
    }
}

impl ApplicationHandler<Wake> for Handler {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        match self.open_window(events) {
            Ok(open) => {
                self.app.model.can_take_keyboard = WholeKeyboard::is_possible(&open.window);
                let state = open.painter.render_state();
                let describe = |adapter: &wgpu::Adapter| {
                    let info = adapter.get_info();
                    let text = format!("{}, {} {}", info.name, info.backend, info.driver_info);
                    text.trim_end().to_string()
                };
                if let Some(state) = state {
                    let all = state.available_adapters.iter().map(describe);
                    self.app.model.all_graphics = all.collect();
                    self.app.model.has_card = state.available_adapters.iter().any(|adapter| {
                        let info = adapter.get_info();
                        // Machines use Vulkan, which draws with Metal on macOS.
                        let is_theirs =
                            matches!(info.backend, wgpu::Backend::Vulkan | wgpu::Backend::Metal);
                        is_theirs && info.device_type != wgpu::DeviceType::Cpu
                    });
                    self.app.model.host_graphics = Some(describe(&state.adapter));
                }
                open.window.request_redraw();
                self.open = Some(open);
            }
            Err(error) => {
                self.failure = Some(error);
                events.exit();
            }
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, wake: Wake) {
        match wake {
            Wake::News => {
                if self.app.handle_news() {
                    self.redraw();
                }
                self.settle();
                self.end_if_possible(events);
            }
            Wake::Time => self.go_on(),
            Wake::Draw(delay) if delay.is_zero() => self.redraw(),
            Wake::Draw(delay) => {
                // Without a time if there is nothing to draw any more
                if let Some(time) = Instant::now().checked_add(delay) {
                    self.draw_at = Some(self.draw_at.map_or(time, |other| other.min(time)));
                }
            }
            Wake::Controller(pad) => {
                self.guest.use_controller(pad);
                self.settle();
            }
            Wake::Access(event) => {
                match event.window_event {
                    accesskit_winit::WindowEvent::InitialTreeRequested => {
                        self.ctx.enable_accesskit();
                    }
                    accesskit_winit::WindowEvent::ActionRequested(request) => {
                        if let Some(open) = &mut self.open {
                            open.input.on_accesskit_action_request(request);
                        }
                    }
                    accesskit_winit::WindowEvent::AccessibilityDeactivated => {
                        self.ctx.disable_accesskit();
                    }
                }
                self.redraw();
            }
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event
            && let Some(open) = &mut self.open
            && let Some(delta) = open.mouse.move_by(&open.window, delta)
        {
            self.guest.move_by(&self.app.model, delta);
            self.settle();
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let shown = |model: &Model| {
            let keys = model.listening.as_ref();
            let keys = keys.map(|own| (own.keys(), own.problem.clone()));
            (model.keyboard.is_some(), model.full_screen.is_some(), keys)
        };
        let before = shown(&self.app.model);
        let is_for_guest = self.is_for_guest(&event);
        self.settle();
        if shown(&self.app.model) != before {
            self.redraw();
        }
        if is_for_guest {
            return;
        }
        if self.is_quit(&event) {
            return self.close(events);
        }
        let Some(open) = &mut self.open else {
            return;
        };
        match &event {
            WindowEvent::RedrawRequested => return self.draw(events),
            WindowEvent::CloseRequested => return self.close(events),
            WindowEvent::Occluded(is_covered) => open.is_covered = *is_covered,
            WindowEvent::Resized(size) => {
                // Somebody can leave it by means of the system, too.
                let is_winits = matches!(open.before_full, Some(Before::Winit(_)));
                if is_winits && open.window.fullscreen().is_none() {
                    open.before_full = Some(Before::Winit(None));
                    self.app.model.leave_full_screen();
                }
                let size = [size.width, size.height].map(NonZeroU32::new);
                if let [Some(width), Some(height)] = size {
                    let painter = &mut open.painter;
                    painter.on_window_resized(ViewportId::ROOT, width, height);
                }
            }
            // Other programs may have changed the machines meanwhile.
            WindowEvent::Focused(true) => self.app.look(),
            _ => {}
        }
        if open.input.on_window_event(&open.window, &event).repaint {
            open.window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        self.watch_keyboard();
        if self.picture_at.is_none() {
            // Another screen can be visible now.
            self.update_screens();
        }
        let holds_keyboard = self
            .open
            .as_ref()
            .is_some_and(|open| open.keyboard.is_some());
        let mut push_at = None;
        if let Some(open) = &mut self.open {
            let way;
            (way, push_at) = open.mouse.go_on(&open.window);
            if let Some(way) = way {
                self.guest.move_by(&self.app.model, way);
                self.settle();
            }
        }
        let answer_at = holds_keyboard.then(|| Instant::now() + PATIENCE / 3);
        let next = [
            self.draw_at,
            self.picture_at,
            self.app.next_time(),
            answer_at,
            push_at,
        ]
        .into_iter()
        .flatten()
        .min();
        // Not `ControlFlow::WaitUntil`, see `waker`
        self.waker.set_time(next);
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        // The painter must go before its window.
        self.open = None;
    }
}
