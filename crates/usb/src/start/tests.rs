//! The parts that need no device, no password and no root

use super::*;

const WANTED: Wanted = Wanted {
    bus: 3,
    device: 14,
    vendor: 5,
    product: 6,
    plugged_in: 77,
};

/// No shell, no other program, and no way around the window
#[test]
fn only_the_installed_helper_becomes_root() {
    let command = command(WANTED);
    assert_eq!(command.get_program(), "/usr/bin/pkexec");
    let arguments: Vec<_> = command.get_args().collect();
    let expected = [
        "--disable-internal-agent",
        "/usr/lib/vblub/vblub-usb",
        "3",
        "14",
        "5",
        "6",
        "77",
    ];
    assert_eq!(arguments, expected);
}

#[test]
fn a_program_gets_the_other_end() {
    let _starts = crate::STARTS.write();
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "echo here >&0; read answer <&0; exit 3"]);
    let (link, mut child) = spawn(command).unwrap();
    assert_eq!(link.hear().unwrap().text, "here");
    drop(link);
    assert_eq!(child.wait().unwrap().code(), Some(3));
}

#[test]
#[should_panic(expected = "a test wanted to touch this computer")]
fn no_test_asks_for_a_password() {
    _ = start(WANTED);
}
