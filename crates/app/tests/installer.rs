//! The script that makes the packages, and the installers of the one for Linux: that for one
//! user, and that of an administrator for the helper for USB devices. Their tests are in
//! Python.

#![cfg(target_os = "linux")]

use std::{path::Path, process::Command};

#[test]
fn installer_works() {
    run("test_install.py");
}

#[test]
fn usb_helper_can_be_installed() {
    run("test_usb_helper.py");
}

#[test]
fn packages_do_not_tell_who_built_them() {
    run("test_make.py");
}

fn run(name: &str) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages");
    let file = folder.join(name);
    let result = match Command::new("python3").arg(file).output() {
        Ok(result) => result,
        Err(error) => {
            eprintln!("skipped, because python3 does not start: {error}");
            return;
        }
    };
    let text = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{text}");
}
