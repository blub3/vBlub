//! Lets a window fill the display on X11, and puts it back where it was.
//!
//! winit also moves the window itself, at the same moment as it asks the window manager
//! for the change. When the display is given back, some window managers then put the
//! contents where the frame was, so that the window wanders a bit up and left each time.
//! Others take the position of a maximized window for the wish to fill the display again,
//! and it never gets small. They all know the old place and size themselves if nobody
//! moves the window.

use crate::whole_keyboard::number;
use winit::window::Window;
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask},
    rust_connection::RustConnection,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Asks the window manager for it. Returns false if winit has to do it: without X11, or
/// if the window manager does not know this.
pub fn fill_display(window: &Window, fills: bool) -> bool {
    let Some(window) = number(window) else {
        return false;
    };
    let connect = || Ok::<_, Error>(RustConnection::connect(None)?.0);
    connect()
        .and_then(|connection| ask(&connection, window, fills))
        .unwrap_or(false)
}

fn ask(connection: &impl Connection, window: u32, fills: bool) -> Result<bool, Error> {
    let atom = |name: &[u8]| connection.intern_atom(false, name);
    let known = atom(b"_NET_SUPPORTED")?;
    let state = atom(b"_NET_WM_STATE")?;
    let full = atom(b"_NET_WM_STATE_FULLSCREEN")?;
    let root = connection.get_geometry(window)?;
    let [known, state, full] = [known.reply()?.atom, state.reply()?.atom, full.reply()?.atom];
    let root = root.reply()?.root;
    let request = connection.get_property(false, root, known, AtomEnum::ATOM, 0, u32::MAX)?;
    let reply = request.reply()?;
    if !reply
        .value32()
        .is_some_and(|mut all| all.any(|own| own == full))
    {
        return Ok(false);
    }
    // The 1 says that a program asks, not a pager.
    let message = ClientMessageEvent::new(32, window, state, [fills.into(), full, 0, 1, 0]);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    connection.send_event(false, root, mask, message)?.check()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{self, Read, Write},
        os::unix::net::UnixStream,
        thread,
    };
    use x11rb::{protocol::xproto::Setup, rust_connection::DefaultStream};

    const WINDOW: u32 = 0x0060_0007;
    const ROOT: u32 = 0x123;
    /// What the server calls the three names, in the order in which it is asked
    const KNOWN: u32 = 301;
    const STATE: u32 = 302;
    const FULL: u32 = 303;

    /// Speaks as much of X11 as this needs, for a window manager that knows `all`.
    /// Returns the events that it got. Anything else, such as moving the window, is a
    /// fault.
    fn serve(mut stream: UnixStream, all: &[u32]) -> Vec<Vec<u8>> {
        let mut events = Vec::new();
        let mut names = KNOWN..;
        for number in 1u16.. {
            let mut request = vec![0; 4];
            if stream.read_exact(&mut request).is_err() {
                break;
            }
            let length = 4 * usize::from(u16::from_ne_bytes([request[2], request[3]]));
            request.resize(length, 0);
            stream.read_exact(&mut request[4..]).unwrap();
            let mut reply = vec![0; 32];
            reply[0] = 1;
            reply[2..4].copy_from_slice(&number.to_ne_bytes());
            match request[0] {
                // InternAtom
                16 => {
                    let name = names.next().unwrap();
                    reply[8..12].copy_from_slice(&name.to_ne_bytes());
                }
                // GetGeometry
                14 => {
                    assert_eq!(request[4..8], WINDOW.to_ne_bytes());
                    reply[8..12].copy_from_slice(&ROOT.to_ne_bytes());
                }
                // GetProperty
                20 => {
                    assert_eq!(request[4..8], ROOT.to_ne_bytes());
                    assert_eq!(request[8..12], KNOWN.to_ne_bytes());
                    let count = u32::try_from(all.len()).unwrap().to_ne_bytes();
                    reply[1] = 32;
                    reply[4..8].copy_from_slice(&count);
                    reply[8..12].copy_from_slice(&u32::from(AtomEnum::ATOM).to_ne_bytes());
                    reply[16..20].copy_from_slice(&count);
                    reply.extend(all.iter().flat_map(|own| own.to_ne_bytes()));
                }
                // SendEvent
                25 => {
                    events.push(request);
                    continue;
                }
                // GetInputFocus, with which the other side waits
                43 => {}
                other => panic!("unexpected request {other}"),
            }
            stream.write_all(&reply).unwrap();
        }
        events
    }

    fn asks(all: &'static [u32], fills: bool) -> io::Result<(bool, Vec<Vec<u8>>)> {
        let (stream, own) = UnixStream::pair()?;
        let server = thread::spawn(move || serve(own, all));
        let setup = Setup {
            maximum_request_length: u16::MAX,
            resource_id_mask: 0x1f_ffff,
            ..Setup::default()
        };
        let (stream, _) = DefaultStream::from_unix_stream(stream)?;
        let connection = RustConnection::for_connected_stream(stream, setup).unwrap();
        let is_done = ask(&connection, WINDOW, fills).unwrap();
        drop(connection);
        Ok((is_done, server.join().unwrap()))
    }

    #[test]
    fn only_the_window_manager_moves_the_window() {
        for fills in [true, false] {
            let (is_done, events) = asks(&[7, FULL, 9], fills).unwrap();
            assert!(is_done);
            let [event] = &events[..] else {
                panic!("{events:?}");
            };
            let number = |place: usize| {
                let bytes = event[place..place + 4].try_into().unwrap();
                u32::from_ne_bytes(bytes)
            };
            // To the root window, for the window manager
            assert_eq!([number(4), number(8)], [ROOT, 1 << 20 | 1 << 19]);
            // ClientMessage, in parts of 32 bits
            assert_eq!(event[12..14], [33, 32]);
            let expected = [WINDOW, STATE, fills.into(), FULL, 0, 1, 0];
            assert_eq!([16, 20, 24, 28, 32, 36, 40].map(number), expected);
        }
    }

    #[test]
    fn winit_does_it_where_the_window_manager_cannot() {
        for all in [&[][..], &[7, 9]] {
            assert_eq!(asks(all, true).unwrap(), (false, Vec::new()));
        }
    }
}
