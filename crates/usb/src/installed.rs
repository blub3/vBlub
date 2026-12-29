//! Where the helper has to be before vBlub asks for a password. It belongs to root, and so
//! does every folder above it: otherwise, any program of the user could put another one
//! there, and the user would make that one root.
//!
//! An administrator installs it with `packages/usb-helper.sh`. vBlub only shows the command.

use std::{
    fmt,
    fs::{self, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The only place from which it is started. The rule names it, too.
pub const HELPER: &str = "/usr/lib/vblub/vblub-usb";
/// The rule of polkit, which gives the window its sentence and asks each time
pub const RULE: &str = "/usr/share/polkit-1/actions/io.github.blub3.vblub.policy";
const RULE_TEXT: &str = include_str!("../../../packages/io.github.blub3.vblub.policy");
pub(crate) const PKEXEC: &str = "/usr/bin/pkexec";

/// Raise it if vBlub needs another helper than the one that people have: because both would
/// not understand each other, or because of a fault in it. Everybody has to install it
/// again then, with a password. A test tells when the sources of the helper changed. The
/// script that installs it has the same number, and refuses to put an older one in its place.
const VERSION: u32 = 2;

const NAME: &str = "vblub-usb helper";

/// What the helper answers to `--version`
pub fn version() -> String {
    format!("{NAME} {VERSION}")
}

/// Why vBlub does not ask for a password
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    NoPkexec,
    Missing,
    /// It, its rule, or a folder above them
    NotSafe(PathBuf, &'static str),
    /// Also one that does not start
    OtherVersion,
    /// Whoever installed this one has a newer vBlub, too.
    Newer,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NoPkexec => write!(
                f,
                "this computer has no {PKEXEC}, which asks for the password of an administrator"
            ),
            Self::Missing => write!(f, "vBlub's helper for USB devices is not installed"),
            Self::NotSafe(path, why) => write!(f, "{} {why}", path.display()),
            Self::OtherVersion => write!(
                f,
                "vBlub's helper for USB devices is from another version of vBlub, or damaged"
            ),
            Self::Newer => write!(
                f,
                "vBlub's helper for USB devices is from a newer version of vBlub than this one"
            ),
        }
    }
}

/// Whether everything is as it has to be. Only then a password may be asked for.
pub fn check() -> Result<(), Problem> {
    check_in(Path::new("/"), 0, &|program| {
        let mut command = Command::new(program);
        command.arg("--version").env_clear().current_dir("/");
        let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output();
        output.ok().map(|output| output.stdout)
    })
}

/// `owner` is root, and `ask` tells what a program answers to `--version`. It only gets one
/// that nobody but the owner can change.
fn check_in(
    root: &Path,
    owner: u32,
    ask: &dyn Fn(&Path) -> Option<Vec<u8>>,
) -> Result<(), Problem> {
    let place = |path: &str| root.join(path.trim_start_matches('/'));
    if !place(PKEXEC).is_file() {
        return Err(Problem::NoPkexec);
    }
    for path in [HELPER, RULE] {
        check_path(root, path, owner)?;
    }
    let answer = ask(&place(HELPER)).and_then(|answer| String::from_utf8(answer).ok());
    let number = answer.and_then(|answer| {
        let number = answer.trim_ascii().strip_prefix(NAME)?.trim_ascii_start();
        number.parse::<u32>().ok()
    });
    if number > Some(VERSION) {
        return Err(Problem::Newer);
    }
    // An older rule could ask less often.
    let is_rule = fs::read(place(RULE)).is_ok_and(|rule| rule == RULE_TEXT.as_bytes());
    match is_rule && number == Some(VERSION) {
        true => Ok(()),
        false => Err(Problem::OtherVersion),
    }
}

/// From the top down: what is below a folder of the owner cannot be exchanged meanwhile.
fn check_path(root: &Path, path: &str, owner: u32) -> Result<(), Problem> {
    let mut real = root.to_path_buf();
    let mut shown = PathBuf::from("/");
    let mut names = path.split('/').skip(1).peekable();
    loop {
        let data = match fs::symlink_metadata(&real) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Problem::Missing),
            Err(_) => return Err(Problem::NotSafe(shown, "cannot be looked at")),
            Ok(data) => data,
        };
        let is_last = names.peek().is_none();
        if let Some(why) = fault(&data, is_last, owner) {
            return Err(Problem::NotSafe(shown, why));
        }
        let Some(name) = names.next() else {
            return Ok(());
        };
        real.push(name);
        shown.push(name);
    }
}

fn fault(data: &Metadata, is_last: bool, owner: u32) -> Option<&'static str> {
    let kind = data.file_type();
    if kind.is_symlink() {
        return Some("is a link");
    }
    if is_last && !kind.is_file() {
        return Some("is no file");
    }
    if !is_last && !kind.is_dir() {
        return Some("is no folder");
    }
    if data.uid() != owner {
        return Some("does not belong to root");
    }
    // With an access list, the middle bits are the most that anybody in it may do.
    (data.mode() & 0o022 != 0).then_some("can be changed by others than root")
}

#[cfg(test)]
mod tests;
