//! Starts the real program where it cannot open its window.
//!
//! It gets no variables of whoever runs the tests, so it cannot find their desktop, and
//! nothing appears there.
#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{self, Command, Output, Stdio},
    sync::{Mutex, PoisonError},
};

/// A script that was just written cannot start while another thread starts a program,
/// which has the open file for a moment.
static ONE_BY_ONE: Mutex<()> = Mutex::new(());

/// A folder that goes away with this
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("start-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

/// Starts it with a program that only writes down which window it should open.
fn start(
    folder: &Folder,
    options: &[&str],
    variables: &[(&str, &str)],
) -> (Output, Option<String>) {
    let _guard = ONE_BY_ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let [programs, home, told] = ["programs", "home", "told"].map(|name| folder.0.join(name));
    fs::create_dir(&programs).unwrap();
    fs::create_dir(&home).unwrap();
    let dialog = programs.join("zenity");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", told.display());
    fs::write(&dialog, script).unwrap();
    fs::set_permissions(&dialog, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vblub-app"))
        .args(options)
        .env_clear()
        .env("PATH", &programs)
        .env("HOME", &home)
        .envs(variables.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (output, fs::read_to_string(told).ok())
}

/// What it says in the window, which has to be the same as in the terminal
fn message((output, told): (Output, Option<String>)) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = String::from_utf8(output.stderr).unwrap();
    // A panic says something of its own before.
    let (_, message) = text.split_once("vblub-app: ").expect(&text);
    let expected = format!("--no-markup\n--error\n--title\nvBlub\n--text\n{message}");
    assert_eq!(told.as_deref(), Some(&*expected));
    message.trim_end().into()
}

#[test]
fn a_start_without_a_desktop_says_what_works_there() {
    let folder = Folder::new("desktop");
    let message = message(start(&folder, &[], &[]));
    let first = "there is no desktop here on which vBlub could open its window. vblub-manager does";
    assert!(message.starts_with(first), "{message}");
}

/// Nobody has a screen with this number.
const NO_SCREEN: (&str, &str) = ("DISPLAY", ":4242");

#[test]
fn a_missing_library_is_told_with_its_package() {
    let folder = Folder::new("library");
    let libraries = folder.0.join("libraries");
    fs::create_dir(&libraries).unwrap();
    // Another library with this name has nothing of what the window looks for.
    let maps = fs::read_to_string("/proc/self/maps").unwrap();
    let paths = maps
        .lines()
        .filter_map(|line| line.split_whitespace().nth(5));
    let other = paths.into_iter().find(|path| path.contains("/libgcc_s"));
    fs::copy(other.unwrap(), libraries.join("libXcursor.so.1")).unwrap();
    let path = ("LD_LIBRARY_PATH", libraries.to_str().unwrap());
    let message = message(start(&folder, &[], &[NO_SCREEN, path]));
    assert!(
        message.contains("A library that the window of vBlub needs is missing"),
        "{message}"
    );
    assert!(message.contains(" libxcursor1 "), "{message}");
}

#[test]
fn a_desktop_that_does_not_answer_is_told() {
    let folder = Folder::new("silent");
    let message = message(start(&folder, &[], &[NO_SCREEN]));
    assert_eq!(message, "Failed to open connection to X server");
}

#[test]
fn the_version_is_told_without_a_window() {
    let folder = Folder::new("version");
    let (output, told) = start(&folder, &["--version"], &[]);
    let version = concat!("vblub-app ", env!("CARGO_PKG_VERSION"), "\n");
    assert!(output.status.success(), "{output:?}");
    assert_eq!((output.stdout, told), (version.into(), None));
}

#[test]
fn wrong_options_open_no_window() {
    let folder = Folder::new("options");
    let (output, told) = start(&folder, &["--teapot"], &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        text.starts_with("vblub-app: unknown option --teapot"),
        "{text}"
    );
    assert_eq!(told, None);
}
