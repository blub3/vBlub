//! What somebody reads if vBlub ends without a window that could say it.

use egui_wgpu::WgpuError;
use rfd::{MessageDialog, MessageLevel};
use std::{
    any::Any,
    error::Error,
    io::{self, IsTerminal},
};

#[cfg(target_os = "linux")]
const NO_GRAPHICS: &str = "\
vBlub found no graphics driver with Vulkan, which its window needs. Install the driver of your \
graphics card. On Debian, Ubuntu and Mint, the package mesa-vulkan-drivers has those for AMD and \
Intel, and a slow one for computers without any. vblub-manager does the same as this window in a \
terminal, without such a driver.";
#[cfg(not(target_os = "linux"))]
const NO_GRAPHICS: &str = "\
vBlub found no graphics driver that its window can use. Install the newest one for your graphics \
card. vblub-manager does the same as this window in a terminal, without such a driver.";

/// The names of the packages are those of Debian, Ubuntu and Mint.
const NO_LIBRARY: &str = "\
A library that the window of vBlub needs is missing on this computer. On Debian, Ubuntu and Mint, \
this installs all of them:

sudo apt install libx11-6 libx11-xcb1 libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0 \
libwayland-client0

vblub-manager does the same as this window in a terminal, without them.";

#[cfg(target_os = "linux")]
pub(crate) const NO_DESKTOP: &str = "\
there is no desktop here on which vBlub could open its window. vblub-manager does the same in a \
terminal. (None of WAYLAND_DISPLAY, WAYLAND_SOCKET and DISPLAY is set.)";

/// Whether this is a terminal without any desktop, for example through SSH
#[cfg(target_os = "linux")]
pub(crate) fn has_desktop(variable: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"]
        .iter()
        .any(|name| variable(name).is_some_and(|value| !value.is_empty()))
}

/// What somebody can do about it, and then what the system says
pub fn explain(error: &(dyn Error + 'static)) -> String {
    let text = error.to_string();
    // The place in the source of a library says nothing to somebody who only wants to start.
    let place = text.strip_prefix("os error at ");
    let text = match place.and_then(|text| text.split_once(".rs:")?.1.split_once(": ")) {
        Some((_line, text)) => text.into(),
        None => text,
    };
    if error.is::<WgpuError>() {
        format!("{NO_GRAPHICS}\n\n{text}")
    } else {
        explain_text(text)
    }
}

/// The libraries of the window are only known by what is said when one is missing.
fn explain_text(text: String) -> String {
    let is_library = text.contains("shared libraries")
        || text.contains("wayland library could not be loaded")
        || text.contains("Library lib") && text.contains("could not be loaded");
    if cfg!(target_os = "linux") && is_library {
        format!("{NO_LIBRARY}\n\n{text}")
    } else {
        text
    }
}

/// What a panic said
pub fn panic_text(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    let text = text.or_else(|| panic.downcast_ref::<&str>().copied());
    let text = text.unwrap_or("it does not say more");
    let explained = explain_text(text.into());
    if explained != text {
        return explained;
    }
    format!("vBlub ended because of a fault in it: {text}")
}

/// Says why vBlub ends. Whoever starts it from a menu has no terminal, so the system
/// shows it in a window of its own then, and this returns when somebody has closed that.
pub fn tell(message: &str) {
    eprintln!("vblub-app: {message}");
    if io::stderr().is_terminal() {
        return;
    }
    let dialog = MessageDialog::new().set_level(MessageLevel::Error);
    // On Linux, this is the program zenity. If there is none, nothing more can be done.
    _ = dialog.set_title("vBlub").set_description(message).show();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic;

    #[test]
    fn panics_are_told() {
        let missing = "libteapot.so";
        let texts = [
            panic::catch_unwind(|| panic!("no teapot")),
            panic::catch_unwind(|| panic!("no {missing}")),
            panic::catch_unwind(|| panic::panic_any(418)),
        ]
        .map(|result| panic_text(&*result.unwrap_err()));
        let start = "vBlub ended because of a fault in it: ";
        let expected = ["no teapot", "no libteapot.so", "it does not say more"];
        assert_eq!(texts, expected.map(|text| format!("{start}{text}")));
    }

    #[test]
    fn a_missing_driver_is_explained() {
        let nothing = wgpu::InstanceDescriptor {
            backends: wgpu::Backends::empty(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        };
        let adapter = wgpu::Instance::new(nothing).request_adapter(&Default::default());
        let error = WgpuError::from(pollster::block_on(adapter).unwrap_err());
        // As the window returns it
        let error: Box<dyn Error> = Box::new(error);
        let text = explain(&*error);
        assert_eq!(text, format!("{NO_GRAPHICS}\n\n{error}"));
        assert!(!text.contains("  "), "{text}");
    }

    #[test]
    fn other_errors_stay_as_they_are() {
        let error: Box<dyn Error> = "no teapot could be loaded".into();
        assert_eq!(explain(&*error), "no teapot could be loaded");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_missing_library_is_explained() {
        for text in [
            "Failed to load one of xlib's shared libraries",
            "The wayland library could not be loaded",
        ] {
            let error: Box<dyn Error> = format!("os error at /a: b/c.rs:12: {text}").into();
            assert_eq!(explain(&*error), format!("{NO_LIBRARY}\n\n{text}"));
        }
        let text = "Library libxkbcommon-x11.so could not be loaded.";
        let panic = panic::catch_unwind(|| panic!("{text}")).unwrap_err();
        assert_eq!(panic_text(&*panic), format!("{NO_LIBRARY}\n\n{text}"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_desktop_is_one_that_is_named() {
        for (name, value, expected) in [
            ("DISPLAY", ":0", true),
            ("DISPLAY", "", false),
            ("WAYLAND_DISPLAY", "wayland-0", true),
            ("WAYLAND_SOCKET", "3", true),
            ("TEAPOT", "1", false),
        ] {
            let has = has_desktop(|asked| (asked == name).then(|| value.into()));
            assert_eq!(has, expected, "{name}={value}");
        }
    }
}
