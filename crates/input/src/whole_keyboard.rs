//! Takes the whole keyboard for a window on X11, so that a guest also gets the keys that
//! the desktop keeps for itself otherwise.
//!
//! winit has nothing for this. A thread with a connection of its own holds the keyboard
//! and passes each key on to the window, where winit treats it like any other. So if the
//! window hangs, the thread still gives the keyboard back, and if all of vBlub is gone,
//! the X server does.
//!
//! After each key, the server waits until the thread has passed it on. Otherwise the
//! window could hear of the next modifier before this key.

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};
use std::{
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};
use winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    errors::ReplyError,
    protocol::{
        Event,
        xkb::{BoolCtrl, ConnectionExt as _, ID, PerClientFlag},
        xproto::{Allow, ConnectionExt as _, EventMask, GrabMode, GrabStatus, KeyPressEvent},
    },
    rust_connection::RustConnection,
};

/// A window that says nothing for this long hangs.
pub const PATIENCE: Duration = Duration::from_secs(3);
/// How often the thread looks whether it does. The keyboard also comes back that much later.
const TIME_PER_LOOK: Duration = Duration::from_millis(250);
/// The desktop can have the keyboard for a moment after a click.
const ATTEMPTS: usize = 10;
const TIME_PER_ATTEMPT: Duration = Duration::from_millis(50);

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Soon
    Waiting,
    Taken,
    /// Another program has it, or the X server does not give it.
    Refused,
    /// The desktop has it again, because the window said nothing.
    Lost,
}

struct State {
    hold: Hold,
    /// When the window said that it works
    answered: Instant,
    is_over: bool,
    connection: Option<Arc<RustConnection>>,
}

/// The desktop gets the keyboard back when this is dropped.
pub struct WholeKeyboard(Arc<Mutex<State>>);

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Its number, if it is one of X11
pub(crate) fn number(window: &Window) -> Option<u32> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(own) => own.window.try_into().ok(),
        RawWindowHandle::Xcb(own) => Some(own.window.get()),
        _ => None,
    }
}

impl WholeKeyboard {
    /// Whether vBlub can take it here. On Wayland, only the desktop decides.
    pub fn is_possible(window: &Window) -> bool {
        number(window).is_some()
    }

    /// The window must be the one that gets the keys now.
    pub fn take(window: &Window) -> Option<Self> {
        let connect = || Ok(RustConnection::connect(None)?.0);
        Some(Self::start(number(window)?, PATIENCE, connect))
    }

    fn start(
        window: u32,
        patience: Duration,
        connect: impl FnOnce() -> Result<RustConnection, Error> + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(State {
            hold: Hold::Waiting,
            answered: Instant::now(),
            is_over: false,
            connection: None,
        }));
        let own = state.clone();
        let thread = thread::Builder::new().name("keyboard".into());
        let started = thread.spawn(move || {
            let result = connect().and_then(|connection| {
                let connection = Arc::new(connection);
                lock(&own).connection = Some(connection.clone());
                let result = hold(&own, &connection, window, patience);
                give_back(&connection);
                result
            });
            let mut state = lock(&own);
            state.connection = None;
            state.hold = result.unwrap_or(Hold::Refused);
        });
        if started.is_err() {
            lock(&state).hold = Hold::Refused;
        }
        Self(state)
    }

    /// To be called more often than [`PATIENCE`], by the thread of the window
    pub fn answer(&self) -> Hold {
        let mut state = lock(&self.0);
        state.answered = Instant::now();
        state.hold
    }
}

impl Drop for WholeKeyboard {
    fn drop(&mut self) {
        let mut state = lock(&self.0);
        state.is_over = true;
        // At once: the next key is for the desktop.
        if let Some(connection) = &state.connection {
            give_back(connection);
        }
    }
}

fn give_back(connection: &RustConnection) {
    // Fails only without an X server, and then nobody has a keyboard.
    if let Ok(request) = connection.ungrab_keyboard(CURRENT_TIME) {
        request.ignore_error();
    }
    _ = connection.flush();
}

/// Holds the keyboard until nobody wants it any more, or until the window hangs.
fn hold(
    state: &Mutex<State>,
    connection: &RustConnection,
    window: u32,
    patience: Duration,
) -> Result<Hold, Error> {
    connection.xkb_use_extension(1, 0)?.reply()?;
    // A key that is held repeats without going up between, and the layout is in the events.
    let flags = PerClientFlag::DETECTABLE_AUTO_REPEAT | PerClientFlag::GRABS_USE_XKB_STATE;
    let none = BoolCtrl::from(0u32);
    let keyboard = ID::USE_CORE_KBD.into();
    let request = connection.xkb_per_client_flags(keyboard, flags, flags, none, none, none)?;
    request.reply()?;
    if !take(state, connection, window)? {
        return Ok(Hold::Refused);
    }
    lock(state).hold = Hold::Taken;
    loop {
        while let Some(event) = connection.poll_for_event()? {
            if let Event::KeyPress(key) | Event::KeyRelease(key) = event {
                pass_on(connection, window, key)?;
            }
        }
        let own = lock(state);
        if own.is_over {
            return Ok(own.hold);
        }
        if own.answered.elapsed() > patience {
            return Ok(Hold::Lost);
        }
        drop(own);
        wait(connection)?;
    }
}

/// Returns whether vBlub has it now.
fn take(
    state: &Mutex<State>,
    connection: &RustConnection,
    window: u32,
) -> Result<bool, ReplyError> {
    for _ in 0..ATTEMPTS {
        if lock(state).is_over {
            return Ok(false);
        }
        // Only the keyboard: the mouse still reaches everything.
        let (pointer, keyboard) = (GrabMode::ASYNC, GrabMode::SYNC);
        let answer = connection.grab_keyboard(false, window, CURRENT_TIME, pointer, keyboard)?;
        if answer.reply()?.status == GrabStatus::SUCCESS {
            connection.allow_events(Allow::SYNC_KEYBOARD, CURRENT_TIME)?;
            connection.flush()?;
            return Ok(true);
        }
        thread::sleep(TIME_PER_ATTEMPT);
    }
    Ok(false)
}

/// Gives a key to the window and lets the server go on with the next one.
fn pass_on(connection: &RustConnection, window: u32, key: KeyPressEvent) -> Result<(), ReplyError> {
    // winit takes the modifiers from here. The event has those before the key, but the
    // window has already heard of those after it.
    let state = connection.query_pointer(key.root)?.reply()?.mask;
    let key = KeyPressEvent {
        event: window,
        child: NONE,
        state,
        ..key
    };
    // Without a mask, only the program gets it that made the window.
    connection.send_event(false, window, EventMask::NO_EVENT, key)?;
    connection.allow_events(Allow::SYNC_KEYBOARD, CURRENT_TIME)?;
    Ok(connection.flush()?)
}

/// Until the server says something, but not for long
fn wait(connection: &RustConnection) -> io::Result<()> {
    let time = Timespec::try_from(TIME_PER_LOOK).expect("less than a second");
    let mut streams = [PollFd::new(connection.stream(), PollFlags::IN)];
    match poll(&mut streams, Some(&time)) {
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::mpsc::{Receiver, Sender, channel},
    };
    use x11rb::{protocol::xproto::Setup, rust_connection::DefaultStream};

    const WINDOW: u32 = 0x0060_0007;
    const ROOT: u32 = 0x123;
    const XKB: u8 = 135;
    /// Longer than any computer needs that is busy with other tests
    const LONG: Duration = Duration::from_secs(60);

    /// What the server is asked for
    #[derive(Debug, PartialEq, Eq)]
    enum Request {
        Grab {
            window: u32,
            waits_after_keys: bool,
        },
        GoOn,
        /// Type, key and modifiers
        Send {
            to: u32,
            mask: u32,
            event: [u8; 2],
            state: u16,
        },
        GiveBack,
        /// The connection is closed.
        End,
    }
    use Request::*;

    /// Speaks as much of X11 as the thread needs.
    struct Server {
        stream: UnixStream,
        requests: Receiver<Request>,
        /// The number of the last request, which events carry
        number: Arc<Mutex<u16>>,
    }

    fn number_at(bytes: &[u8], place: usize) -> u32 {
        u32::from_ne_bytes(bytes[place..place + 4].try_into().unwrap())
    }

    /// Answers until the other side is gone. Refuses the keyboard as often as told.
    fn serve(
        mut stream: UnixStream,
        number: &Mutex<u16>,
        requests: &Sender<Request>,
        mut refusals: usize,
        modifiers: u16,
    ) -> io::Result<()> {
        loop {
            let mut request = vec![0; 4];
            stream.read_exact(&mut request)?;
            let length = 4 * usize::from(u16::from_ne_bytes([request[2], request[3]]));
            request.resize(length, 0);
            stream.read_exact(&mut request[4..])?;
            let mut number = number.lock().unwrap();
            *number += 1;
            let mut reply = [0; 32];
            reply[0] = 1;
            reply[2..4].copy_from_slice(&number.to_ne_bytes());
            let told = match (request[0], request[1]) {
                // QueryExtension
                (98, _) => {
                    reply[8..10].copy_from_slice(&[1, XKB]);
                    None
                }
                // UseExtension, PerClientFlags
                (XKB, 0 | 21) => None,
                (31, _) => {
                    assert_eq!(request[12], 1, "the mouse stays free");
                    if refusals > 0 {
                        refusals -= 1;
                        reply[1] = 1;
                    }
                    Some(Grab {
                        window: number_at(&request, 4),
                        waits_after_keys: request[13] == 0,
                    })
                }
                (38, _) => {
                    assert_eq!(number_at(&request, 4), ROOT);
                    reply[24..26].copy_from_slice(&modifiers.to_ne_bytes());
                    None
                }
                (25, _) => {
                    let event = &request[12..];
                    let [to, own] = [number_at(&request, 4), number_at(event, 12)];
                    assert_eq!(to, own);
                    reply[0] = 0;
                    Some(Send {
                        to,
                        mask: number_at(&request, 8),
                        event: [event[0], event[1]],
                        state: u16::from_ne_bytes([event[28], event[29]]),
                    })
                }
                (32, _) => {
                    reply[0] = 0;
                    Some(GiveBack)
                }
                // The next key, please
                (35, 4) => {
                    reply[0] = 0;
                    Some(GoOn)
                }
                other => panic!("unexpected request {other:?}"),
            };
            if reply[0] != 0 {
                stream.write_all(&reply)?;
            }
            if let Some(told) = told {
                _ = requests.send(told);
            }
        }
    }

    impl Server {
        /// `modifiers` are those that count after each key.
        fn start(refusals: usize, modifiers: u16, patience: Duration) -> (Self, WholeKeyboard) {
            let (stream, own) = UnixStream::pair().unwrap();
            let number = Arc::<Mutex<u16>>::default();
            let (sender, requests) = channel();
            let (other, counter) = (own.try_clone().unwrap(), number.clone());
            thread::spawn(move || {
                _ = serve(other, &counter, &sender, refusals, modifiers);
                _ = sender.send(End);
            });
            let connect = move || {
                let setup = Setup {
                    maximum_request_length: u16::MAX,
                    resource_id_mask: 0x1f_ffff,
                    ..Setup::default()
                };
                let (stream, _) = DefaultStream::from_unix_stream(stream)?;
                Ok(RustConnection::for_connected_stream(stream, setup)?)
            };
            let keyboard = WholeKeyboard::start(WINDOW, patience, connect);
            let server = Self {
                stream: own,
                requests,
                number,
            };
            (server, keyboard)
        }

        fn next(&self) -> Request {
            self.requests.recv_timeout(LONG).unwrap()
        }

        fn has_keyboard_taken(&self) {
            let grab = Grab {
                window: WINDOW,
                waits_after_keys: true,
            };
            assert_eq!(self.next(), grab);
        }

        /// Without modifiers, as they were before the key
        fn use_key(&mut self, kind: u8, key: u8) {
            let number = self.number.lock().unwrap();
            let mut event = [0; 32];
            event[..2].copy_from_slice(&[kind, key]);
            event[2..4].copy_from_slice(&number.to_ne_bytes());
            event[8..12].copy_from_slice(&ROOT.to_ne_bytes());
            event[12..16].copy_from_slice(&WINDOW.to_ne_bytes());
            self.stream.write_all(&event).unwrap();
        }
    }

    /// The thread says it a moment after the server does.
    fn wait_for(keyboard: &WholeKeyboard, expected: Hold) {
        let start = Instant::now();
        while lock(&keyboard.0).hold != expected {
            assert!(start.elapsed() < LONG, "never {expected:?}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn keys_reach_the_window_until_the_desktop_gets_them_back() {
        const CONTROL: u16 = 1 << 2;
        let (mut server, keyboard) = Server::start(0, CONTROL, LONG);
        server.has_keyboard_taken();
        assert_eq!(server.next(), GoOn);
        wait_for(&keyboard, Hold::Taken);
        for (kind, key) in [(2, 37), (2, 39), (3, 39), (3, 37)] {
            server.use_key(kind, key);
            let sent = Send {
                to: WINDOW,
                mask: 0,
                event: [kind, key],
                state: CONTROL,
            };
            assert_eq!(server.next(), sent);
            assert_eq!(server.next(), GoOn);
        }
        assert_eq!(keyboard.answer(), Hold::Taken);
        drop(keyboard);
        assert_eq!(server.next(), GiveBack);
        // The thread says it, too, before it ends.
        assert_eq!(server.next(), GiveBack);
        assert_eq!(server.next(), End);
    }

    #[test]
    fn window_that_hangs_loses_the_keyboard() {
        let (server, keyboard) = Server::start(0, 0, Duration::ZERO);
        server.has_keyboard_taken();
        assert_eq!(server.next(), GoOn);
        assert_eq!(server.next(), GiveBack);
        assert_eq!(server.next(), End);
        wait_for(&keyboard, Hold::Lost);
        assert_eq!(keyboard.answer(), Hold::Lost);
        // Nobody is left who could be asked.
        drop(keyboard);
    }

    #[test]
    fn another_program_can_have_the_keyboard() {
        let (server, keyboard) = Server::start(2, 0, LONG);
        for _ in 0..3 {
            server.has_keyboard_taken();
        }
        assert_eq!(server.next(), GoOn);
        wait_for(&keyboard, Hold::Taken);

        let (server, keyboard) = Server::start(usize::MAX, 0, LONG);
        for _ in 0..ATTEMPTS {
            server.has_keyboard_taken();
        }
        assert_eq!(server.next(), GiveBack);
        assert_eq!(server.next(), End);
        wait_for(&keyboard, Hold::Refused);
    }

    #[test]
    fn without_a_server_nothing_is_taken() {
        let keyboard = WholeKeyboard::start(WINDOW, LONG, || Err("no server".into()));
        wait_for(&keyboard, Hold::Refused);
    }
}
