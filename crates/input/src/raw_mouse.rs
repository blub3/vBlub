//! Tells each movement of the mouse once while a window holds it on X11.
//!
//! From version 2.1 of its input extension on, the X server tells the program that holds
//! the mouse each movement twice: once for holding it as winit does, and once for
//! listening to all movements. Nothing in what winit passes on says whether two equal
//! movements are one. A second connection does not hold the mouse, so it hears each of
//! them once, whatever the first one hears.

use std::{fmt, time::Instant};
use winit::{
    event_loop::EventLoopBuilder,
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xinput::{ConnectionExt as _, Device, EventMask, RawMotionEvent, XIEventMask},
        xproto::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Before this version, nobody else hears of the mouse while a program holds it.
const VERSION: (u16, u16) = (2, 1);

/// Only Windows needs it.
pub fn watch_mouse<T>(_: &mut EventLoopBuilder<T>) {}

pub fn describe_mouse() -> Option<&'static str> {
    None
}

pub struct RawMouse {
    /// Not set any more once it failed
    connection: Option<RustConnection>,
    /// The server has told it a movement, so it tells all.
    is_proven: bool,
}

impl fmt::Debug for RawMouse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawMouse")
            .field("is_proven", &self.is_proven)
            .finish_non_exhaustive()
    }
}

impl RawMouse {
    /// X11 keeps the pointer in the window, but not in one place.
    pub const LETS_IT_WANDER: bool = true;

    /// Returns nothing if the window is not one of X11.
    pub fn listen(window: &Window) -> Option<Self> {
        let handle = window.window_handle().ok()?.as_raw();
        matches!(handle, RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_)).then(|| {
            Self::start(|| {
                let (connection, screen) = RustConnection::connect(None)?;
                let root = connection.setup().roots[screen].root;
                Ok((connection, root))
            })
        })
    }

    fn start(connect: impl FnOnce() -> Result<(RustConnection, u32), Error>) -> Self {
        let connection = connect().and_then(|(connection, root)| {
            select(&connection, root)?;
            Ok(connection)
        });
        Self {
            connection: connection.ok(),
            is_proven: false,
        }
    }

    /// Movements have no end here.
    pub fn go_on(&mut self, _: &Window) -> (Option<(f64, f64)>, Option<Instant>) {
        (None, None)
    }

    /// To be called for each movement that winit tells. Returns how far the mouse moved
    /// since the last call, if it did.
    ///
    /// Without word from the server, the movement of winit counts: a mouse that is twice
    /// as fast is better than one that stops.
    pub fn move_by(&mut self, way: (f64, f64)) -> Option<(f64, f64)> {
        let Some(connection) = &self.connection else {
            return Some(way);
        };
        match read(connection) {
            Ok(Some(own)) => {
                self.is_proven = true;
                Some(own)
            }
            Ok(None) => (!self.is_proven).then_some(way),
            Err(_) => {
                self.connection = None;
                Some(way)
            }
        }
    }
}

fn select(connection: &RustConnection, root: u32) -> Result<(), Error> {
    let version = connection.xinput_xi_query_version(VERSION.0, VERSION.1)?;
    let version = version.reply()?;
    if (version.major_version, version.minor_version) < VERSION {
        return Err("the input extension of the X server is too old".into());
    }
    let mask = EventMask {
        deviceid: Device::ALL_MASTER.into(),
        mask: vec![XIEventMask::RAW_MOTION],
    };
    Ok(connection.xinput_xi_select_events(root, &[mask])?.check()?)
}

/// All movements that the server knows by now, in one
fn read(connection: &RustConnection) -> Result<Option<(f64, f64)>, Error> {
    let mut way = read_waiting(connection)?;
    if way.is_none() {
        // What it has told winit can still be on its way to here. The server answers
        // after it.
        connection.get_input_focus()?.reply()?;
        way = read_waiting(connection)?;
    }
    Ok(way)
}

fn read_waiting(connection: &RustConnection) -> Result<Option<(f64, f64)>, Error> {
    let mut way = None;
    while let Some(event) = connection.poll_for_event()? {
        if let Event::XinputRawMotion(event) = event {
            let [x, y] = find_way(&event);
            let (all_x, all_y) = way.unwrap_or_default();
            way = Some((all_x + x, all_y + y));
        }
    }
    Ok(way)
}

/// The first two axes. Others belong to the wheel.
fn find_way(event: &RawMotionEvent) -> [f64; 2] {
    let has_axis = |axis: usize| {
        let mask = event.valuator_mask.first();
        mask.is_some_and(|mask| mask & (1 << axis) != 0)
    };
    // Only the axes that moved have a value.
    let mut values = event.axisvalues_raw.iter();
    [0, 1].map(|axis| {
        let value = has_axis(axis).then(|| values.next()).flatten();
        value.map_or(0.0, |value| {
            f64::from(value.integral) + f64::from(value.frac) / 2f64.powi(32)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{self, Read, Write},
        net::Shutdown,
        os::unix::net::UnixStream,
        sync::{Arc, Mutex},
        thread,
    };
    use x11rb::{protocol::xproto::Setup, rust_connection::DefaultStream};

    const ROOT: u32 = 0x123;
    const XINPUT: u8 = 131;
    const RIGHT: (f64, f64) = (1.0, 0.0);

    /// Speaks as much of X11 as is needed here.
    struct Server {
        stream: UnixStream,
        state: Arc<Mutex<State>>,
    }

    #[derive(Default)]
    struct State {
        /// The number of the last request, which events carry
        number: u16,
        /// Told only right before the next answer
        late: Vec<(f64, f64)>,
    }

    fn event(number: u16, (x, y): (f64, f64)) -> Vec<u8> {
        let axes = [(1u32, x), (2, y)];
        let moved = axes.iter().filter(|(_, value)| *value != 0.0);
        // The wheel turns, too.
        let (mut mask, mut values) = (4, vec![]);
        for (bit, value) in moved.chain(&[(4, 99.0)]) {
            mask |= bit;
            values.extend((value.floor() as i32).to_ne_bytes());
            values.extend((((value - value.floor()) * 2f64.powi(32)) as u32).to_ne_bytes());
        }
        let mut event = vec![0; 32];
        event[..2].copy_from_slice(&[35, XINPUT]);
        event[2..4].copy_from_slice(&number.to_ne_bytes());
        let length = (4 + 2 * values.len() as u32) / 4;
        event[4..8].copy_from_slice(&length.to_ne_bytes());
        // RawMotion with one word for the mask
        event[8..10].copy_from_slice(&17u16.to_ne_bytes());
        event[22..24].copy_from_slice(&1u16.to_ne_bytes());
        event.extend(mask.to_ne_bytes());
        // How far the pointer goes on the screen is something else.
        event.extend(values.iter().map(|_| 7));
        event.extend(values);
        event
    }

    /// Answers until the other side is gone.
    fn serve(mut stream: UnixStream, state: &Mutex<State>, minor: u16) -> io::Result<()> {
        loop {
            let mut request = vec![0; 4];
            stream.read_exact(&mut request)?;
            let length = 4 * usize::from(u16::from_ne_bytes([request[2], request[3]]));
            request.resize(length, 0);
            stream.read_exact(&mut request[4..])?;
            let mut state = state.lock().unwrap();
            state.number += 1;
            let mut reply = [0; 32];
            reply[0] = 1;
            reply[2..4].copy_from_slice(&state.number.to_ne_bytes());
            match (request[0], request[1]) {
                // QueryExtension
                (98, _) => reply[8..10].copy_from_slice(&[1, XINPUT]),
                (XINPUT, 47) => {
                    reply[8..10].copy_from_slice(&2u16.to_ne_bytes());
                    reply[10..12].copy_from_slice(&minor.to_ne_bytes());
                }
                (XINPUT, 46) => {
                    assert_eq!(request[4..8], ROOT.to_ne_bytes());
                    continue;
                }
                // GetInputFocus
                (43, _) => {
                    let number = state.number - 1;
                    for way in state.late.drain(..) {
                        stream.write_all(&event(number, way))?;
                    }
                }
                other => panic!("unexpected request {other:?}"),
            }
            stream.write_all(&reply)?;
        }
    }

    impl Server {
        fn start(minor: u16) -> (Self, RawMouse) {
            let (stream, own) = UnixStream::pair().unwrap();
            let state = Arc::<Mutex<State>>::default();
            let (other, its) = (own.try_clone().unwrap(), state.clone());
            thread::spawn(move || _ = serve(other, &its, minor));
            let mouse = RawMouse::start(|| {
                let setup = Setup {
                    maximum_request_length: u16::MAX,
                    resource_id_mask: 0x1f_ffff,
                    ..Setup::default()
                };
                let (stream, _) = DefaultStream::from_unix_stream(stream)?;
                Ok((RustConnection::for_connected_stream(stream, setup)?, ROOT))
            });
            (Self { stream: own, state }, mouse)
        }

        fn tell(&mut self, way: (f64, f64)) {
            let state = self.state.lock().unwrap();
            self.stream.write_all(&event(state.number, way)).unwrap();
        }

        fn tell_late(&mut self, way: (f64, f64)) {
            self.state.lock().unwrap().late.push(way);
        }
    }

    fn sum(ways: impl IntoIterator<Item = Option<(f64, f64)>>) -> (f64, f64) {
        let add = |(x, y), (more_x, more_y)| (x + more_x, y + more_y);
        ways.into_iter().flatten().fold((0.0, 0.0), add)
    }

    /// As from a fast mouse that moves slowly: all movements are the same.
    #[test]
    fn each_movement_counts_once_however_often_winit_tells_it() {
        let (mut server, mut mouse) = Server::start(3);
        assert!(mouse.connection.is_some());
        // Pairs, single ones, and changes between them
        let mut moved = |times: usize, is_late| {
            sum((0..300).flat_map(|_| {
                match is_late {
                    true => server.tell_late(RIGHT),
                    false => server.tell(RIGHT),
                }
                (0..times).map(|_| mouse.move_by(RIGHT)).collect::<Vec<_>>()
            }))
        };
        for (times, is_late) in [(2, false), (1, false), (2, true), (1, true), (3, false)] {
            assert_eq!(moved(times, is_late), (300.0, 0.0), "{times}, {is_late}");
        }
    }

    #[test]
    fn several_movements_add_up() {
        let (mut server, mut mouse) = Server::start(1);
        for way in [(0.0, -2.25), (3.5, 0.0), (-1.0, 1.0)] {
            server.tell(way);
        }
        assert_eq!(mouse.move_by(RIGHT), Some((2.5, -1.25)));
        assert_eq!(mouse.move_by(RIGHT), None);
    }

    /// Then those of winit count, all of them.
    #[test]
    fn no_movement_is_lost_without_the_server() {
        let count = |mouse: &mut RawMouse| sum((0..100).map(|_| mouse.move_by(RIGHT)));
        // It cannot be reached, is too old, or never says anything.
        let mut nobody = RawMouse::start(|| Err("no server".into()));
        assert_eq!(count(&mut nobody), (100.0, 0.0));
        let (_server, mut old) = Server::start(0);
        assert!(old.connection.is_none());
        assert_eq!(count(&mut old), (100.0, 0.0));
        let (mut server, mut mouse) = Server::start(3);
        assert_eq!(count(&mut mouse), (100.0, 0.0));
        // It speaks, and is gone later.
        server.tell(RIGHT);
        assert_eq!([(); 2].map(|()| mouse.move_by(RIGHT)), [Some(RIGHT), None]);
        server.stream.shutdown(Shutdown::Both).unwrap();
        assert_eq!(count(&mut mouse), (100.0, 0.0));
    }
}
