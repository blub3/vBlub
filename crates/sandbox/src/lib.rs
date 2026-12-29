//! Takes away from this process what it does not need. A guest that finds a fault
//! in a device can then only reach the files of its own machine, not everything
//! that the user can.
//!
//! The process does it itself, once, before it opens the first file of the
//! machine or starts a thread. There is no way back.
//!
//! macOS: Seatbelt, with rules written here. Apple does not document them, and
//! can change them with each version; Chromium uses them in the same way.
//! Linux: Landlock, as much of it as the kernel knows, and a filter for the calls that
//! it does not watch. Windows: only a job, which keeps this process from starting others.
//! It can still reach all files of the user there.
//!
//! What stays possible also with full protection:
//! - Whoever knows the complete path of a file can ask whether it is there, how
//!   large it is and when it changed, but not read it, nor list a folder. The
//!   system asks the same when it follows a link, and nobody can say before
//!   which links and folders lead to the files of a machine; without this, a
//!   machine in an unusual place would not start.
//! - A guest with a network reaches everything outside of this computer, also the
//!   other devices at home. The network of the machine forbids those, but it is in
//!   this process, too.
//! - The files of the machine itself get any contents. So nobody else may trust
//!   them: a disk, a saved machine, the settings memory, a picture.
//!   The same counts for the folder with its translated shaders, which macOS
//!   loads into the next process of this machine, but of no other.
//! - Faults in the system itself: its kernel, and its services for graphics and
//!   sound if the machine uses them. On Linux, those for sound are only reached from
//!   another process.

// The systems offer this only as interfaces of C. All of it is in this crate.
#![allow(unsafe_code)]

use std::{io, path::PathBuf};

#[cfg(target_os = "linux")]
mod calls;
#[cfg(windows)]
mod job;
#[cfg(target_os = "linux")]
mod landlock;
#[cfg(target_os = "macos")]
mod seatbelt;

/// Everything that a machine may still do. Files can be missing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Files that are only read
    pub read: Vec<PathBuf>,
    /// Folders that are only read, with everything in them
    pub read_below: Vec<PathBuf>,
    /// Libraries that are loaded
    pub libraries: Vec<PathBuf>,
    /// Files that are there already and get other contents. They cannot be
    /// replaced: who puts a link to another file in their place would get that
    /// one at the next start.
    pub change: Vec<PathBuf>,
    /// Files that are created, replaced and removed
    pub replace: Vec<PathBuf>,
    /// Folders where files are created, changed and removed
    pub create_in: Vec<PathBuf>,
    /// Folders where files and folders are created, changed, moved and removed, at any
    /// depth. Nothing can be moved between them and other places, but from one of them to
    /// another. Only for a folder that the user shares and lets the guest write into:
    /// whoever breaks out of the machine can remove everything there. They can also write
    /// into a file that has a second name outside. See [`can_change_below`].
    pub change_below: Vec<PathBuf>,
    pub network: Network,
    /// Only macOS can open them alone. On Linux, sounds go to a program that also has
    /// the microphones and waits at a socket, like those that start other programs. So
    /// there, another process has to play, and this counts for nothing.
    pub speakers: bool,
    pub graphics: bool,
    /// With graphics: where macOS keeps this machine's translated shaders. Without
    /// it, each start translates all of them again, which can take minutes.
    pub shaders: Option<ShaderFolder>,
}

/// A folder for the translated shaders of one machine. Only macOS has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderFolder(String);

impl ShaderFolder {
    /// `number` has 32 digits from 0 to f. None if it is something else.
    pub fn new(number: &str) -> Option<Self> {
        let is_digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        (number.len() == 32 && number.bytes().all(is_digit)).then(|| Self(number.into()))
    }

    pub fn number(&self) -> &str {
        &self.0
    }

    /// Removes the folder with everything in it. No process may use it.
    pub fn remove(&self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        return seatbelt::remove_shaders(self);
        #[cfg(not(target_os = "macos"))]
        Ok(())
    }
}

/// What of the network a machine needs
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    /// Other computers, and their names
    pub outside: bool,
    /// Ports where this process waits for connections from this computer
    pub listen: Vec<u16>,
    /// The same ports for other computers, too
    pub listen_to_others: bool,
    /// Ports of this computer that the guest may use
    pub reach: Vec<u16>,
    /// Any port of this computer. Machines that share a network find each other
    /// there.
    pub this_computer: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Protection {
    /// Only what is in [`Needs`] is possible.
    Full,
    /// More is possible than that, for this reason.
    Part(String),
    /// Everything is possible that the user can do.
    None(String),
}

/// Whether the sandbox of this system can allow [`Needs::change_below`], or why not.
/// Then these folders can only be read.
pub fn can_change_below() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return Ok(());
    #[cfg(target_os = "linux")]
    return landlock::can_change_below();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err("vBlub cannot close off files on this system yet".into())
}

/// Limits this process and all of its threads to `needs`. If that is not
/// possible, it goes on without.
pub fn enter(needs: &Needs) -> Protection {
    #[cfg(target_os = "macos")]
    return seatbelt::enter(needs);
    #[cfg(target_os = "linux")]
    return landlock::enter(needs);
    #[cfg(windows)]
    return job::enter(needs);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        _ = needs;
        Protection::None("vBlub has no sandbox for this system yet".into())
    }
}
