//! The manager's side, always as the ordinary user: how it starts the helper as root, and
//! how it gets the device from it and gives it back.

use crate::{
    helper::{self, GIVE_BACK, IS_BACK, IS_USER, Kernel, NOT_BACK, STOPPED, TAKE_IT, TAKES, short},
    installed::{self, HELPER, PKEXEC},
    link::Link,
    linux::look::{Interface, Wanted},
};
use std::{
    io,
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    time::Duration,
};

/// Shows the window for the password. Afterwards the installed helper takes the device as
/// root. [`Taken::wait`] tells how that went. If nobody waits any more, dropping the link
/// is enough: the helper takes nothing then. If the helper is not as it has to be, there is
/// no window, only an error.
///
/// The caller must keep the `Child` and wait for its end, always: after the window was
/// dismissed, after the device was given back, and if the helper dies before that.
/// Otherwise a helper that has ended stays in the list of processes as long as the manager
/// runs. It ends by itself soon after [`Taken::give_back`], or after the link is dropped.
pub fn start(wanted: Wanted) -> Result<(Link, Child), String> {
    helper::not_in_tests();
    installed::check().map_err(short)?;
    spawn(command(wanted)).map_err(|error| format!("{PKEXEC}: {error}"))
}

/// `--disable-internal-agent`: only the desktop's window asks for the password, never a
/// terminal. polkit finds its rule for the window by the path of the helper.
fn command(wanted: Wanted) -> Command {
    let mut command = Command::new(PKEXEC);
    command.args(["--disable-internal-agent", HELPER]);
    command.args(wanted.arguments()).current_dir("/");
    command
}

/// Its standard input is the socket. It is no part of the group of programs that Ctrl+C in
/// a terminal ends: so only vBlub ends then, and the helper notices that and gives the
/// device back.
fn spawn(mut command: Command) -> io::Result<(Link, Child)> {
    let (link, theirs) = Link::pair()?;
    let child = command
        .stdin(Stdio::from(theirs))
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    // `command` ends here, and with it our copy of the other end.
    Ok((link, child))
}

/// A device that the manager has. The helper has it, too, and gives it back if this
/// program ends in any way.
pub struct Taken {
    link: Link,
    file: OwnedFd,
    interfaces: Vec<Interface>,
}

impl Taken {
    /// Waits until the helper has the device and is root no more. An error says why no
    /// machine gets it; then it is given back, as far as that works. That can take a
    /// moment longer, until the helper ends. So it is as soon as `is_wanted` says no; but
    /// while the helper takes the device, this waits for it, because it could die.
    pub fn wait(
        link: Link,
        kernel: &dyn Kernel,
        is_wanted: &dyn Fn() -> bool,
    ) -> Result<Self, String> {
        let mut held: Option<(OwnedFd, Vec<Interface>)> = None;
        loop {
            loop {
                // In this order: what the helper said before that is heard.
                let is_wanted = is_wanted();
                if link.has_news(Duration::from_millis(50)) {
                    break;
                }
                // Nothing is taken yet, and nothing will be, because the link ends here.
                if !is_wanted && held.is_none() {
                    return Err("nobody wants it any more".into());
                }
            }
            let message = link.hear();
            let text = message.as_ref().map(|message| message.text.as_str());
            if text == Some(IS_USER)
                && let Some((file, interfaces)) = held
            {
                let taken = Self {
                    link,
                    file,
                    interfaces,
                };
                if !is_wanted() {
                    // Not only by the end of the link: the user can end the helper now, and
                    // then this side has to do it.
                    _ = taken.give_back(kernel);
                    return Err("nobody wants it any more".into());
                }
                return Ok(taken);
            }
            // It has given the device back itself, if it ever had it.
            if let Some(why) = text.and_then(|text| text.strip_prefix(STOPPED)) {
                return Err(why.into());
            }
            let list = text.and_then(|text| text.strip_prefix(TAKES));
            let list = list.and_then(helper::read);
            let file = message.and_then(|message| message.file);
            if let (None, Some(file), Some(list)) = (&held, file, list) {
                // Without the answer, the helper takes nothing.
                if !is_wanted() {
                    return Err("nobody wants it any more".into());
                }
                _ = link.say(TAKE_IT);
                held = Some((file, list));
                continue;
            }
            // It is dead, or it talks nonsense. A living one notices the end of the link
            // and gives back by itself.
            let is_dead = !link.is_open();
            if let Some((file, interfaces)) = held.filter(|_| is_dead) {
                _ = helper::give_back(kernel, &file, &interfaces);
            }
            return Err("the helper ended too early".into());
        }
    }

    /// For the transfers. Only one process may send and collect them: the kernel writes
    /// one that has ended into the memory of whoever collects it, at the address that the
    /// sender gave.
    pub fn file(&self) -> &OwnedFd {
        &self.file
    }

    /// Nothing may be under way any more. An error says what did not work; whether the
    /// device is there again is in the list of devices.
    pub fn give_back(self, kernel: &dyn Kernel) -> Result<(), String> {
        self.ask_back().finish(kernel)
    }

    /// The first half of [`Self::give_back`], which does not wait
    pub fn ask_back(self) -> Returning {
        _ = self.link.say(GIVE_BACK);
        Returning(self)
    }
}

/// A device that the helper gives back. Whoever drops this gives up the only other copy of
/// its file: if the helper is killed after that, nobody has the device.
pub struct Returning(Taken);

impl Returning {
    /// Waits so long until the helper has answered or is gone. Whether it is so
    pub fn is_decided(&self, longest: Duration) -> bool {
        self.0.link.has_news(longest)
    }

    /// Waits for that without an end. The kernel resets a device that does not answer several
    /// times, and nobody can say how long that takes.
    pub fn finish(self, kernel: &dyn Kernel) -> Result<(), String> {
        let Taken {
            link,
            file,
            interfaces,
        } = self.0;
        let answer = link.hear().map(|message| message.text);
        match answer.as_deref() {
            Some(IS_BACK) => Ok(()),
            Some(text) => Err(text.strip_prefix(NOT_BACK).unwrap_or(text).into()),
            // The helper is dead. Nobody else can do it now.
            None => helper::give_back_used(kernel, &file, &interfaces),
        }
    }
}

#[cfg(test)]
mod tests;
