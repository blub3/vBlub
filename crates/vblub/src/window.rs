//! The window that shows the machine's screen and takes input for it.

use softbuffer::{Context, Surface};
use std::{
    num::NonZeroU32,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use vblub_control::CommandKey;
use vblub_input::{Area, HostMouse, Movements};
use vblub_machine::{Board, Keyboard, Picture, WatchedScreen};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{DeviceEvent, DeviceId, ElementState, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::PhysicalKey,
    window::{Window, WindowId},
};

const TIME_PER_FRAME: Duration = Duration::from_millis(33);
/// Size of the window at the start: that of the firmware's picture
const SIZE: LogicalSize<u32> = LogicalSize::new(1024, 768);
const TITLE: &str = "vBlub";
/// While the window has the host's mouse
const TITLE_WITH_MOUSE: &str = "vBlub \u{2013} Control+Alt (\u{2303}\u{2325}) releases the mouse";

/// Tells the window that the machine has stopped
pub struct MachineStopped;

type Error = Box<dyn std::error::Error>;

struct Screen {
    window: Rc<Window>,
    surface: Surface<Rc<Window>, Rc<Window>>,
}

struct Application {
    board: Arc<Board>,
    screen: Option<Screen>,
    watched: WatchedScreen,
    /// The host's mouse stays in the window, and the guest gets its movements:
    /// for guests that do not understand places.
    mouse: HostMouse,
    movements: Movements,
    command_key: CommandKey,
    failure: Option<Error>,
}

/// Opens the window and shows the screen until the user closes it or the
/// machine stops. `start` gets the means to report the latter.
///
/// Must be called on the main thread, which macOS requires.
pub fn show(
    board: Arc<Board>,
    command_key: CommandKey,
    start: impl FnOnce(EventLoopProxy<MachineStopped>),
) -> Result<(), Error> {
    let mut builder = EventLoop::with_user_event();
    vblub_input::watch_mouse(&mut builder);
    let events = builder.build()?;
    start(events.create_proxy());
    let mut application = Application {
        board,
        screen: None,
        watched: WatchedScreen::default(),
        mouse: HostMouse::default(),
        movements: Movements::default(),
        command_key,
        failure: None,
    };
    events.run_app(&mut application)?;
    application.failure.map_or(Ok(()), Err)
}

impl Application {
    fn open(&self, events: &ActiveEventLoop) -> Result<Screen, Error> {
        let attributes = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(SIZE);
        let window = Rc::new(events.create_window(attributes)?);
        // The guest draws its own pointer.
        window.set_cursor_visible(false);
        let context = Context::new(window.clone())?;
        let surface = Surface::new(&context, window.clone())?;
        Ok(Screen { window, surface })
    }

    /// Reads the machine's screen, and has it drawn if it changed.
    fn refresh(&mut self) {
        if self.board.watch_screen(&mut self.watched)
            && let Some(screen) = &self.screen
        {
            screen.window.request_redraw();
        }
    }

    fn draw(&mut self) -> Result<(), Error> {
        let Some(screen) = &mut self.screen else {
            return Ok(());
        };
        let size = screen.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        screen.surface.resize(width, height)?;
        let mut buffer = screen.surface.buffer_mut()?;
        scale(self.watched.picture(), &mut buffer, size.width as usize);
        buffer.present()?;
        Ok(())
    }
}

impl Application {
    fn move_pointer(&self, position: PhysicalPosition<f64>) {
        let Some(screen) = &self.screen else {
            return;
        };
        let PhysicalSize { width, height } = screen.window.inner_size();
        let picture = self.watched.picture();
        let area = Area::new(
            [picture.width, picture.height],
            [width as usize, height as usize],
        );
        if let Some(area) = area {
            let [x, y] = area.position(position.x, position.y);
            self.board.use_pointer(|pointer| pointer.move_to(x, y));
        }
    }

    fn move_by(&mut self, way: (f64, f64)) {
        let [x, y] = self.movements.move_by(way).map(i32::from);
        self.board.use_pointer(|pointer| pointer.move_by(x, y));
    }

    /// Takes the host's mouse for the guest, or gives it back.
    fn set_mouse(&mut self, take: bool) {
        let Some(screen) = &self.screen else {
            return;
        };
        if take == self.mouse.is_held() {
            return;
        }
        let has_mouse = self.mouse.hold(&screen.window, take);
        self.movements.stop();
        let title = if has_mouse { TITLE_WITH_MOUSE } else { TITLE };
        screen.window.set_title(title);
    }

    fn uses_movements(&self) -> bool {
        let mut relative = false;
        self.board
            .use_pointer(|pointer| relative = pointer.is_relative());
        relative
    }
}

impl ApplicationHandler<MachineStopped> for Application {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.screen.is_none() {
            match self.open(events) {
                Ok(screen) => self.screen = Some(screen),
                Err(error) => {
                    self.failure = Some(error);
                    events.exit();
                }
            }
        }
        events.set_control_flow(ControlFlow::WaitUntil(Instant::now()));
    }

    fn new_events(&mut self, events: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            self.refresh();
            if self.mouse.is_held() && !self.uses_movements() {
                // Another system started.
                self.set_mouse(false);
            }
            events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TIME_PER_FRAME));
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, _: MachineStopped) {
        events.exit();
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event
            && let Some(screen) = &self.screen
            && let Some(delta) = self.mouse.move_by(&screen.window, delta)
        {
            self.move_by(delta);
        }
    }

    fn about_to_wait(&mut self, _: &ActiveEventLoop) {
        // The next frame comes soon enough for the next step.
        if let Some(screen) = &self.screen
            && let (Some(way), _) = self.mouse.go_on(&screen.window)
        {
            self.move_by(way);
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::RedrawRequested => {
                if let Err(error) = self.draw() {
                    self.failure = Some(error);
                    events.exit();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                if let PhysicalKey::Code(code) = event.physical_key
                    && let Some(key) = vblub_input::usage(code, self.command_key)
                {
                    let pressed = event.state == ElementState::Pressed;
                    self.board
                        .use_keyboard(|keyboard| keyboard.set_key(key, pressed));
                }
            }
            // Another window gets the releases.
            WindowEvent::Focused(false) => {
                self.board.use_keyboard(Keyboard::release_all);
                self.set_mouse(false);
            }
            WindowEvent::ModifiersChanged(modifiers)
                if vblub_input::is_release(modifiers.state()) =>
            {
                self.set_mouse(false);
            }
            WindowEvent::CursorMoved { position, .. } => self.move_pointer(position),
            WindowEvent::MouseInput { state, button, .. } => {
                let Some(button) = vblub_input::button(button) else {
                    return;
                };
                let pressed = state == ElementState::Pressed;
                if !self.mouse.is_held() && self.uses_movements() {
                    // This click is not for the guest.
                    return self.set_mouse(pressed);
                }
                self.board
                    .use_pointer(|pointer| pointer.set_button(button, pressed));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = self.movements.turn_wheel(delta);
                self.board.use_pointer(|pointer| pointer.scroll(steps));
            }
            _ => {}
        }
    }
}

/// Fills `target`, whose lines have `width` pixels, with the picture as large
/// as it fits without distortion, and black around it.
fn scale(picture: &Picture, target: &mut [u32], width: usize) {
    target.fill(0);
    let Some(area) = Area::new(
        [picture.width, picture.height],
        [width, target.len() / width],
    ) else {
        return;
    };
    let columns: Vec<_> = (0..area.width)
        .map(|x| x * picture.width / area.width)
        .collect();
    let lines = target
        .chunks_exact_mut(width)
        .skip(area.top)
        .take(area.height);
    for (y, line) in lines.enumerate() {
        let source = &picture.pixels[y * picture.height / area.height * picture.width..];
        for (pixel, column) in line[area.left..].iter_mut().zip(&columns) {
            *pixel = source[*column];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scaled(width: usize, height: usize) -> Vec<u32> {
        let picture = Picture {
            width: 2,
            height: 2,
            pixels: vec![1, 2, 3, 4],
        };
        let mut target = vec![9; width * height];
        scale(&picture, &mut target, width);
        target
    }

    #[test]
    fn picture_fills_the_window_without_distortion() {
        assert_eq!(scaled(2, 2), [1, 2, 3, 4]);
        assert_eq!(scaled(3, 2), [1, 2, 0, 3, 4, 0]);
        #[rustfmt::skip]
        assert_eq!(scaled(4, 6), [
            0, 0, 0, 0,
            1, 1, 2, 2,
            1, 1, 2, 2,
            3, 3, 4, 4,
            3, 3, 4, 4,
            0, 0, 0, 0,
        ]);
        assert_eq!(scaled(1, 1), [1]);
        assert_eq!(scaled(1, 9).iter().sum::<u32>(), 1);
    }

    #[test]
    fn places_mean_the_same_to_the_window_and_the_guest() {
        assert_eq!(vblub_input::MAX_POSITION, vblub_machine::Pointer::MAX);
    }

    #[test]
    fn screen_that_is_off_is_black() {
        let mut target = [9; 6];
        scale(&Picture::default(), &mut target, 3);
        assert_eq!(target, [0; 6]);
    }
}
