//! What takes the place of `whole_display` where X11 does not exist: winit does it.

use winit::window::Window;

pub fn fill_display(_: &Window, _: bool) -> bool {
    false
}
