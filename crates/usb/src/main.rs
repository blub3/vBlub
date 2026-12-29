//! `vblub-usb`: takes one USB device of this computer for a machine, and gives it back.
//! The manager starts it as root, and only the installed one; see [`vblub_usb::helper`].

use std::process::ExitCode;

/// The installer asks for it, to see whether this program starts here.
#[cfg(target_os = "linux")]
const HELP: &str = "Usage: only vBlub starts this, to give a USB device of this computer to a machine. It has to \
     be in /usr/lib/vblub, where usb-helper.sh installs it. --version tells which one it is.";

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    let words: Vec<_> = std::env::args_os().skip(1).collect();
    let answer = match words.first().and_then(|word| word.to_str()) {
        Some("--help") => HELP.into(),
        // vBlub asks for it before it asks for a password.
        Some("--version") => vblub_usb::installed::version(),
        _ => String::new(),
    };
    if words.len() == 1 && !answer.is_empty() {
        println!("{answer}");
        return ExitCode::SUCCESS;
    }
    match vblub_usb::helper::main(words) {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("This program is only for Linux.");
    ExitCode::FAILURE
}
