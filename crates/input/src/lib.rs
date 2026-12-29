//! What windows need that show the screen of a guest and take input for it: the
//! one of `vblub` and the interface for several machines.

mod area;
mod keys;
mod mouse;
#[cfg(any(windows, test))]
mod places;
#[cfg(target_os = "linux")]
mod raw_mouse;
#[cfg(windows)]
#[path = "raw_mouse_windows.rs"]
mod raw_mouse;
#[cfg(not(any(target_os = "linux", windows)))]
#[path = "no_raw_mouse.rs"]
mod raw_mouse;
#[cfg(target_os = "linux")]
mod whole_display;
#[cfg(not(target_os = "linux"))]
#[path = "no_whole_display.rs"]
mod whole_display;
#[cfg(target_os = "linux")]
mod whole_keyboard;
#[cfg(not(target_os = "linux"))]
#[path = "no_whole_keyboard.rs"]
mod whole_keyboard;

pub use area::{Area, MAX_POSITION};
pub use keys::usage;
pub use mouse::{HostMouse, Movements, button, is_release};
pub use raw_mouse::{describe_mouse, watch_mouse};
pub use whole_display::fill_display;
pub use whole_keyboard::{Hold, PATIENCE, WholeKeyboard};
