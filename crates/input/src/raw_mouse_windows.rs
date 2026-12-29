//! Tells movements of the mouse while a window holds it on Windows, also of a mouse that
//! only tells places. See `places` for the reason.
//!
//! winit does not pass on which of both it was. So this reads each message before winit
//! does, on the thread of the window, and what winit tells afterwards only says when to
//! look.
//!
//! winit holds the pointer in one pixel. There, it cannot jump, and a remote client hears
//! of nothing that it could follow. So once the mouse tells a place, the pointer gets the
//! inner part of the window. It stays inside, because clicks go to what is under it.

use crate::places::{Follows, Kind, Places, Room, Screens, Told};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    mem, ptr,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    UI::{
        Input::{
            GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, MOUSE_VIRTUAL_DESKTOP, RAWINPUT,
            RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
        },
        WindowsAndMessaging::{
            ClipCursor, GetClipCursor, GetCursorPos, GetSystemMetrics, MSG, SM_CXSCREEN,
            SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, SetCursorPos, WM_INPUT,
        },
    },
};
use winit::{
    event_loop::EventLoopBuilder, platform::windows::EventLoopBuilderExtWindows, window::Window,
};

thread_local! {
    /// While a window of this thread has the mouse
    static PLACES: RefCell<Option<Places>> = const { RefCell::new(None) };
    /// What was known of it when the last window gave it back
    static KIND: Cell<Kind> = const { Cell::new(Kind::Unknown) };
}

/// To be called before the first window opens
pub fn watch_mouse<T>(builder: &mut EventLoopBuilder<T>) {
    builder.with_msg_hook(|message| {
        PLACES.with_borrow_mut(|places| {
            if let Some(places) = places
                && let Some(told) = read(message).and_then(|input| find_told(&input))
            {
                places.tell(told, Instant::now());
            }
        });
        // winit gets it, too.
        false
    });
}

/// For a report: how the mouse tells what it does, if a window had it
pub fn describe_mouse() -> Option<&'static str> {
    let kind = PLACES.with_borrow(|places| places.as_ref().map(Places::kind));
    Some(match kind.unwrap_or(KIND.get()) {
        Kind::Unknown => "not used yet by a system that needs movements",
        Kind::Movements => "tells movements",
        Kind::Places(Follows::Unknown) => "tells places, not known if it follows jumps",
        Kind::Places(Follows::Yes) => "tells places and follows jumps",
        Kind::Places(Follows::No) => "tells places and ignores jumps",
    })
}

/// Nobody has the mouse any more when this is dropped.
#[derive(Debug, Default)]
pub struct RawMouse {
    /// Where the pointer has to stay, if this said so, and what the system made of it:
    /// it leaves out what is not on a screen.
    own_clip: Option<(Clip, Option<Clip>)>,
}

impl RawMouse {
    /// winit holds it in one place.
    pub const LETS_IT_WANDER: bool = false;

    pub fn listen(_: &Window) -> Option<Self> {
        Some(Self::start())
    }

    fn start() -> Self {
        PLACES.set(Some(Places::new(KIND.get())));
        Self::default()
    }

    /// To be called whenever something could have happened, and at the time that it
    /// returns. Also returns a movement that nobody else will tell.
    pub fn go_on(&mut self, window: &Window) -> (Option<(f64, f64)>, Option<Instant>) {
        // Ordinary mice end here, and winit alone holds their pointer.
        let has_place = PLACES.with_borrow(|places| places.as_ref().is_some_and(Places::has_place));
        let Some((inside, screen)) = has_place.then(|| find_window(window)).flatten() else {
            return (None, None);
        };
        self.go_on_in(inside, &Room::new(inside, screen))
    }

    fn go_on_in(&mut self, window: Screens, room: &Room) -> (Option<(f64, f64)>, Option<Instant>) {
        // winit can have put its own one back.
        let clip = Clip::inside(window);
        if self.own_clip != Some((clip, Clip::present())) {
            clip.set();
            self.own_clip = Some((clip, Clip::present()));
        }
        let now = Instant::now();
        let has_to_jump = PLACES.with_borrow_mut(|places| {
            let places = places.as_mut();
            places.is_some_and(|places| {
                let has_to_jump = places.go_on(room, now);
                if has_to_jump {
                    places.jump(room.middle, now);
                }
                has_to_jump
            })
        });
        // Not inside: nobody promises that no message comes meanwhile.
        if has_to_jump {
            jump_to(room.middle);
        }
        PLACES.with_borrow_mut(|places| {
            let Some(places) = places else {
                return (None, None);
            };
            // It has told something, so the movement of winit does not count.
            (places.take((0.0, 0.0)), places.next_time(now))
        })
    }

    /// To be called for each movement that winit tells. Returns how far the mouse moved
    /// since the last call, if it did.
    pub fn move_by(&mut self, way: (f64, f64)) -> Option<(f64, f64)> {
        PLACES.with_borrow_mut(|places| match places {
            Some(places) => places.take(way),
            None => Some(way),
        })
    }
}

impl Drop for RawMouse {
    fn drop(&mut self) {
        if let Some(places) = PLACES.take() {
            KIND.set(places.kind());
        }
        // winit does not do it for a window that is no longer in front.
        if self
            .own_clip
            .is_some_and(|(_, made)| made == Clip::present())
        {
            Clip::end();
        }
    }
}

/// The inside of the window, and the screen that shows it
fn find_window(window: &Window) -> Option<(Screens, Screens)> {
    let screens = |left, top, width: u32, height: u32| Screens {
        left,
        top,
        width: width as i32,
        height: height as i32,
    };
    let (place, size) = (window.inner_position().ok()?, window.inner_size());
    let monitor = window.current_monitor()?;
    let (corner, whole) = (monitor.position(), monitor.size());
    Some((
        screens(place.x, place.y, size.width, size.height),
        screens(corner.x, corner.y, whole.width, whole.height),
    ))
}

/// Where the pointer has to stay: the left, top, right and bottom
#[derive(Clone, Copy, Debug, PartialEq)]
struct Clip([i32; 4]);

impl Clip {
    /// Far enough from the frame of the window and from what appears at the sides of a
    /// screen. The places go on outside.
    fn inside(window: Screens) -> Self {
        let Screens {
            left,
            top,
            width,
            height,
        } = window;
        Self([
            left + width / 16,
            top + height / 16,
            left + width - width / 16,
            top + height - height / 16,
        ])
    }

    #[expect(unsafe_code, reason = "calls the system")]
    fn present() -> Option<Self> {
        let mut clip = RECT::default();
        // SAFETY: The system writes one rectangle.
        let result = unsafe { GetClipCursor(&mut clip) };
        (result != 0).then_some(Self([clip.left, clip.top, clip.right, clip.bottom]))
    }

    #[expect(unsafe_code, reason = "calls the system")]
    fn set(self) {
        let Self([left, top, right, bottom]) = self;
        let clip = RECT {
            left,
            top,
            right,
            bottom,
        };
        // SAFETY: The system only reads the rectangle. If it fails, winit's clip stays.
        _ = unsafe { ClipCursor(&clip) };
    }

    #[expect(unsafe_code, reason = "calls the system")]
    fn end() {
        // SAFETY: Without a rectangle, the pointer is free.
        _ = unsafe { ClipCursor(ptr::null()) };
    }
}

/// If the system refuses it, that is like a mouse that ignores it.
#[expect(unsafe_code, reason = "calls the system")]
fn jump_to([x, y]: [i32; 2]) {
    let mut now = POINT::default();
    // SAFETY: The system writes one point.
    let is_known = unsafe { GetCursorPos(&mut now) } != 0;
    // A remote client hears of it only if it is another place.
    let aside = i32::from(is_known && [now.x, now.y] == [x, y]);
    // SAFETY: It only takes numbers.
    _ = unsafe { SetCursorPos(x + aside, y) };
}

/// What the mouse or keyboard told, if the message is about that
#[expect(unsafe_code, reason = "calls the system")]
fn read(message: *const c_void) -> Option<RAWINPUT> {
    // SAFETY: winit calls this with the message that it has just got.
    let message = unsafe { &*message.cast::<MSG>() };
    if message.message != WM_INPUT {
        return None;
    }
    let mut input = RAWINPUT::default();
    let mut size = mem::size_of::<RAWINPUT>() as u32;
    // SAFETY: The system writes at most `size` bytes, and all bytes are valid there. It
    // keeps its own copy until the message is handled, so winit can still read it.
    let length = unsafe {
        GetRawInputData(
            message.lParam as HRAWINPUT,
            RID_INPUT,
            (&raw mut input).cast(),
            &mut size,
            mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    (length != 0 && length != u32::MAX).then_some(input)
}

#[expect(unsafe_code, reason = "the types of the system have a union")]
fn find_told(input: &RAWINPUT) -> Option<Told> {
    if input.header.dwType != RIM_TYPEMOUSE {
        return None;
    }
    // SAFETY: The header says that it is a mouse.
    let mouse = unsafe { input.data.mouse };
    let place = [mouse.lLastX, mouse.lLastY];
    // SAFETY: All bytes of the union are numbers.
    let has_button = unsafe { mouse.Anonymous.Anonymous.usButtonFlags } != 0;
    if has_button && place == [0; 2] {
        // Some tell no place with a button, whatever their flags say.
        return Some(Told::Movement(place));
    }
    if mouse.usFlags & MOUSE_MOVE_ABSOLUTE == 0 {
        return Some(Told::Movement(place));
    }
    Some(Told::Place {
        device: input.header.hDevice as usize,
        place,
        screens: find_screens(mouse.usFlags & MOUSE_VIRTUAL_DESKTOP != 0),
    })
}

/// All of them, or only the first
fn find_screens(all: bool) -> Screens {
    #[expect(unsafe_code, reason = "calls the system")]
    // SAFETY: It only returns a number.
    let measure = |what| unsafe { GetSystemMetrics(what) };
    match all {
        true => Screens {
            left: measure(SM_XVIRTUALSCREEN),
            top: measure(SM_YVIRTUALSCREEN),
            width: measure(SM_CXVIRTUALSCREEN),
            height: measure(SM_CYVIRTUALSCREEN),
        },
        false => Screens {
            left: 0,
            top: 0,
            width: measure(SM_CXSCREEN),
            height: measure(SM_CYSCREEN),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::{RAWINPUT_0, RAWMOUSE, RIM_TYPEKEYBOARD};

    fn input(flags: u16, x: i32, y: i32) -> RAWINPUT {
        let mouse = RAWMOUSE {
            usFlags: flags,
            lLastX: x,
            lLastY: y,
            ..RAWMOUSE::default()
        };
        RAWINPUT {
            header: RAWINPUTHEADER {
                dwType: RIM_TYPEMOUSE,
                hDevice: 5 as _,
                ..RAWINPUTHEADER::default()
            },
            data: RAWINPUT_0 { mouse },
        }
    }

    #[test]
    fn flags_tell_places_from_movements() {
        // With what Windows also sets there, for example not to join movements
        for flags in [0, 4, 8] {
            let told = find_told(&input(flags, 3, -4));
            assert_eq!(told, Some(Told::Movement([3, -4])));
        }
        for (flags, all) in [(1, false), (3, true), (9, false)] {
            let place = Told::Place {
                device: 5,
                place: [32768, 100],
                screens: find_screens(all),
            };
            assert_eq!(find_told(&input(flags, 32768, 100)), Some(place));
        }
        let mut keyboard = input(1, 3, 4);
        keyboard.header.dwType = RIM_TYPEKEYBOARD;
        assert_eq!(find_told(&keyboard), None);
    }

    #[test]
    fn only_a_window_with_the_mouse_listens() {
        let tell = |flags, x, y| {
            let told = find_told(&input(flags, x, y)).unwrap();
            PLACES.with_borrow_mut(|places| {
                places
                    .as_mut()
                    .map(|places| places.tell(told, Instant::now()))
            })
        };
        assert_eq!(tell(1, 9, 9), None);
        for _ in 0..2 {
            let mut mouse = RawMouse::start();
            assert_eq!(mouse.move_by((9.0, 9.0)), Some((9.0, 9.0)));
            // Where it is, which winit takes for a movement
            assert_eq!(tell(1, 40000, 40000), Some(()));
            assert_eq!(mouse.move_by((40000.0, 40000.0)), None);
            tell(0, 1, 2);
            assert_eq!(mouse.move_by((1.0, 2.0)), Some((1.0, 2.0)));
            drop(mouse);
            assert_eq!(tell(1, 9, 9), None);
        }
    }

    #[test]
    fn buttons_without_a_place_are_no_movement() {
        let mut button = input(1, 0, 0);
        button.data.mouse.Anonymous.Anonymous.usButtonFlags = 1;
        assert_eq!(find_told(&button), Some(Told::Movement([0, 0])));
        let mut dragged = input(1, 5, 0);
        dragged.data.mouse.Anonymous.Anonymous.usButtonFlags = 1;
        assert!(matches!(find_told(&dragged), Some(Told::Place { .. })));
    }

    #[test]
    fn reports_say_how_the_mouse_tells() {
        let says = |part| assert!(describe_mouse().unwrap().contains(part), "{part}");
        says("not used yet");
        let mouse = RawMouse::start();
        let tell = |flags| {
            let told = find_told(&input(flags, 30000, 30000)).unwrap();
            PLACES.with_borrow_mut(|places| {
                places.as_mut().unwrap().tell(told, Instant::now());
            });
        };
        tell(0);
        says("tells movements");
        tell(1);
        says("tells places, not known");
        drop(mouse);
        says("tells places, not known");
        // The next window begins with what is known.
        let _mouse = RawMouse::start();
        says("tells places, not known");
    }

    #[expect(unsafe_code, reason = "calls the system")]
    fn pointer() -> [i32; 2] {
        let mut now = POINT::default();
        // SAFETY: The system writes one point.
        assert_ne!(unsafe { GetCursorPos(&mut now) }, 0);
        [now.x, now.y]
    }

    #[test]
    #[ignore = "moves the pointer of whoever runs it"]
    fn the_pointer_jumps_and_is_free_again() {
        let screen = find_screens(false);
        let free = Clip::present().unwrap();
        let window = Screens {
            left: 100,
            top: 100,
            width: 400,
            height: 300,
        };
        let room = Room::new(window, screen);
        let tell = |x| {
            let told = find_told(&input(1, x, 30000)).unwrap();
            PLACES.with_borrow_mut(|places| {
                places.as_mut().unwrap().tell(told, Instant::now());
            });
        };
        let mut mouse = RawMouse::start();
        // As winit holds it
        let start = [150, 120];
        jump_to(start);
        Clip([150, 120, 151, 121]).set();
        assert_eq!(pointer(), start);

        tell(65000);
        assert_eq!(mouse.go_on_in(window, &room).0, None);
        assert_eq!(Clip::present(), Some(Clip([125, 118, 475, 382])));
        assert_eq!(pointer(), [300, 250]);
        // It has to move each time, or nobody hears of it.
        jump_to([300, 250]);
        assert_eq!(pointer(), [301, 250]);
        // Another program can have closed the pointer in meanwhile.
        drop(mouse);
        assert_eq!(Clip::present(), Some(free));
        let mut mouse = RawMouse::start();
        tell(65000);
        mouse.go_on_in(window, &room);
        let other = Clip([10, 10, 20, 20]);
        other.set();
        drop(mouse);
        assert_eq!(Clip::present(), Some(other));
        Clip::end();
        assert_eq!(Clip::present(), Some(free));
    }

    #[test]
    fn other_messages_are_left_alone() {
        let message = MSG {
            message: 0x0200,
            ..MSG::default()
        };
        assert!(read((&raw const message).cast()).is_none());
        // Nothing that the system knows
        let message = MSG {
            message: WM_INPUT,
            ..MSG::default()
        };
        assert!(read((&raw const message).cast()).is_none());
    }
}
