//! How Linux hands over a USB device: its disks are ejected through the desktop's own
//! service, a helper takes the device as root and stays (`vblub-usb`), and a thread of
//! this process carries the data. The manager itself is never root.

use super::{
    Cancel, HeldUsb, TakenUsb, UsbAdvice, UsbComputer, UsbDevice, UsbDevices, UsbFailure,
    is_back_as, system,
};
use crate::{Library, advice::shell_line};
use rustix::process::{Pid, Signal, kill_process};
use std::{
    fmt,
    fs::{self, File},
    io,
    os::{
        fd::OwnedFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::usb::Speed;
use vblub_usb::{
    data::Data,
    description::Description,
    helper::{Kernel, ThisSystem},
    installed::{self, Problem},
    link::Link,
    linux::{self, Mount, harmless, look::Wanted},
    start::{self, Taken},
    usbfs::Usbfs,
};

/// Installs the helper. It lies beside the program that runs now, with what it installs.
const SCRIPT: &str = "usb-helper.sh";
/// After this time, people hear that the helper does not answer. It is still waited for.
const LONGEST_ANSWER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });
/// How long a disk may take until Linux shows it again. In a trial it was 1.2 s, and 22 s if
/// the stick was in the middle of a command. The helper resets it now, but that can fail.
const LONGEST_RETURN: Duration = Duration::from_secs(40);
/// How long to look for a device that is gone after its reset. Linux may find it as a new one.
const LONGEST_NEW: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// How long the helper may take to end when it has nothing to do any more
const LONGEST_END: Duration = Duration::from_secs(5);

/// What this needs from the computer. Tests make it up.
pub trait Host: Send + Sync + fmt::Debug + 'static {
    /// Whether a password may be asked for. An error says what has to be done before.
    fn check(&self) -> Result<(), String>;
    /// All devices, without a look at what vBlub needs
    fn list(&self) -> Result<UsbDevices, String>;
    fn mounts(&self) -> Result<Vec<Mount>, String>;
    /// A number that no other disk with this name ever gets, or None if there is none
    fn disk(&self, name: &str) -> Option<u64>;
    /// Asks the desktop's service to do that with the file of this name in `/dev`. An
    /// error is what it says.
    fn udisks(&self, order: &str, name: &str) -> Result<(), String>;
    fn details(&self, device: &UsbDevice) -> Result<(Description, Speed), String>;
    /// Shows the window for the password, and root starts the helper after that.
    fn start(&self, wanted: Wanted) -> Result<(Link, Child), String>;
    fn kernel(&self) -> &dyn Kernel;
    fn carry(&self, way: UnixStream, what: Description, file: OwnedFd) -> io::Result<Data>;
}

#[derive(Debug)]
pub struct ThisHost;

/// What is missing on this computer, and what to do about it
pub fn advice() -> Option<UsbAdvice> {
    let problem = installed::check().err()?;
    let program = std::env::current_exe().ok();
    let script = program.map(|program| program.with_file_name(SCRIPT));
    Some(advice_for(
        &problem,
        script.filter(|script| script.is_file()),
    ))
}

fn advice_for(problem: &Problem, script: Option<PathBuf>) -> UsbAdvice {
    const INSTALL: &str = "An administrator installs it with this line in a terminal. After \
                           that, only an administrator can change it. But at the moment of \
                           installing, a bad program of yours could still exchange the files. \
                           So do it when only programs run that you trust.";
    let text = match problem {
        Problem::NoPkexec => {
            return UsbAdvice {
                text: format!(
                    "No machine can get a USB device: {problem}. On Debian, Ubuntu and Mint, it \
                     is in the package pkexec."
                ),
                command: None,
            };
        }
        Problem::NotSafe(..) => {
            return UsbAdvice {
                text: format!(
                    "No machine can get a USB device: {problem}. So another program could put its \
                     own one in the place of vBlub's helper, and your password would make that \
                     one an administrator. Somebody who knows this computer has to look why that \
                     is so: the file and all folders above it have to belong to root, nobody else \
                     may write there, and none may be a link."
                ),
                command: None,
            };
        }
        Problem::Newer => {
            return UsbAdvice {
                text: format!(
                    "No machine can get a USB device: {problem}. Start the newer vBlub for that. \
                     An older helper may have a fault that the newer one has not."
                ),
                command: None,
            };
        }
        Problem::Missing | Problem::OtherVersion => {
            format!("No machine can get a USB device yet: {problem}.")
        }
    };
    let command =
        script.map(|script| shell_line(["sudo", "/bin/sh", &script.to_string_lossy(), "install"]));
    let next = match command {
        Some(_) => INSTALL.into(),
        None => format!(
            "{SCRIPT}, which installs it, is not beside this program. Unpack the package of \
             vBlub again, and start vBlub from there."
        ),
    };
    UsbAdvice {
        text: format!("{text} {next}"),
        command,
    }
}

impl Host for ThisHost {
    fn check(&self) -> Result<(), String> {
        advice().map_or(Ok(()), |advice| Err(advice.to_string()))
    }

    fn list(&self) -> Result<UsbDevices, String> {
        linux::list(&Ok(vec![]))
    }

    fn mounts(&self) -> Result<Vec<Mount>, String> {
        let table = fs::read("/proc/self/mountinfo");
        let table = table.map_err(|error| format!("nobody knows what is mounted: {error}"))?;
        let lines = table.split(|byte| *byte == b'\n');
        let mounts = lines.filter(|line| !line.is_empty()).map(Mount::parse);
        let mounts: Option<_> = mounts.collect();
        mounts.ok_or("nobody understands what is mounted".into())
    }

    fn disk(&self, name: &str) -> Option<u64> {
        let folder = PathBuf::from("/sys/class/block").join(name);
        Some(folder.metadata().ok()?.ino())
    }

    fn udisks(&self, order: &str, name: &str) -> Result<(), String> {
        // Never asks for a password: whoever sits here may do this with a stick, or not.
        let output = Command::new("/usr/bin/udisksctl")
            .args([order, "--no-user-interaction", "--block-device"])
            .arg(format!("/dev/{name}"))
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output();
        let output = output.map_err(|error| format!("cannot start udisksctl: {error}"))?;
        match output.status.success() {
            true => Ok(()),
            false => Err(String::from_utf8_lossy(&output.stderr).into()),
        }
    }

    fn details(&self, device: &UsbDevice) -> Result<(Description, Speed), String> {
        Ok((linux::description(device)?, linux::speed(device)?))
    }

    fn start(&self, wanted: Wanted) -> Result<(Link, Child), String> {
        start::start(wanted)
    }

    fn kernel(&self) -> &dyn Kernel {
        &ThisSystem
    }

    fn carry(&self, way: UnixStream, what: Description, file: OwnedFd) -> io::Result<Data> {
        Data::start(way, what, || Usbfs::new(file))
    }
}

/// A disk or a part of it that was ejected
#[derive(Debug)]
struct Ejected {
    place: String,
    name: String,
    disk: u64,
}

#[derive(Debug)]
pub struct Linux<H> {
    host: Arc<H>,
    ejected: Mutex<Vec<Ejected>>,
}

impl Linux<ThisHost> {
    pub fn new() -> Self {
        Self::with(ThisHost)
    }
}

/// What the service says, for people. It does not name the program that uses a disk.
fn refusal(text: &str) -> String {
    if text.contains("DeviceBusy") || text.contains("target is busy") {
        return "a program still uses it. Close the windows and programs that use it".into();
    }
    if text.contains("NotAuthorized") {
        return "Linux does not allow it without a password".into();
    }
    harmless(text).chars().take(300).collect()
}

impl<H: Host> Linux<H> {
    fn with(host: H) -> Self {
        Self {
            host: Arc::new(host),
            ejected: Mutex::default(),
        }
    }

    /// Forgets what was ejected at the places of this device, and returns it.
    fn take_ejected(&self, device: &UsbDevice) -> Vec<Ejected> {
        let mut ejected = self.ejected.lock().unwrap_or_else(PoisonError::into_inner);
        let of_device = ejected.extract_if(.., |one| device.mounted.contains(&one.place));
        of_device.collect()
    }
}

impl<H: Host> UsbComputer for Linux<H> {
    fn check(&self) -> Result<(), String> {
        self.host.check()
    }

    fn list(&self, library: &Library) -> Result<UsbDevices, String> {
        system::list(library)
    }

    fn eject(&self, place: &str) -> Result<(), String> {
        let mounts = self.host.mounts()?;
        // The last one hides the others.
        let mut mounts = mounts.into_iter().rev();
        let Some(mount) = mounts.find(|mount| mount.place.as_os_str() == place) else {
            // Somebody was faster.
            return Ok(());
        };
        let file = linux::file_of_disk(mount.source);
        let name = file
            .strip_prefix("/dev")
            .ok()
            .and_then(|name| name.to_str());
        let is_plain = |name: &&str| name.bytes().all(|byte| byte.is_ascii_alphanumeric());
        let name = name.filter(is_plain).ok_or("nobody knows its disk")?;
        let disk = self.host.disk(name).ok_or("its disk is gone")?;
        let result = self.host.udisks("unmount", name);
        result.map_err(|text| refusal(&text))?;
        let mut ejected = self.ejected.lock().unwrap_or_else(PoisonError::into_inner);
        ejected.push(Ejected {
            place: place.into(),
            name: name.into(),
            disk,
        });
        Ok(())
    }

    fn mount_again(&self, device: &UsbDevice) -> Result<(), String> {
        let mut result = Ok(());
        for one in self.take_ejected(device) {
            // If the helper had the device, its disks are new ones, maybe with other names.
            // The desktop mounts those by itself, as if they were just plugged in.
            if self.host.disk(&one.name) != Some(one.disk) {
                continue;
            }
            match self.host.udisks("mount", &one.name) {
                Err(text) if !text.contains("AlreadyMounted") => {
                    result = result.and(Err(refusal(&text)));
                }
                _ => {}
            }
        }
        result
    }

    /// The window cannot name the machine.
    fn take(&self, device: &UsbDevice, _: &str, cancel: &Cancel) -> Result<TakenUsb, UsbFailure> {
        let is_here = |why: String| UsbFailure {
            why,
            is_here: true,
            is_declined: false,
        };
        let wanted = Wanted::new(device);
        let wanted = wanted.ok_or_else(|| is_here("nobody knows where it is".into()))?;
        let (description, speed) = self.host.details(device).map_err(is_here)?;
        let (link, child) = self.host.start(wanted).map_err(is_here)?;
        let helper = Helper(Some(child));
        let is_wanted = || !cancel.is_cancelled();
        let taken = match Taken::wait(link, self.host.kernel(), &is_wanted) {
            Ok(taken) => taken,
            Err(why) => {
                // The link is closed. So whatever still runs takes nothing, and gives back
                // what it has before it ends.
                if cancel.is_cancelled() {
                    helper.close_window();
                }
                let end = helper.end();
                // pkexec(1): somebody closed the window. 127 is everything else.
                let is_declined = end == Some(126);
                let why = match end {
                    Some(126) => "the window for the password was closed".into(),
                    Some(127) => "this computer did not allow it, or could not show the window \
                                  for the password"
                        .into(),
                    _ => why,
                };
                let back = wait_until_back(&*self.host, device, None);
                let is_here = matches!(back, Ok(Some(_)));
                return Err(UsbFailure {
                    why,
                    is_here,
                    is_declined,
                });
            }
        };
        let mut held = Held {
            data: None,
            taken: None,
            ended: helper.watch(),
            device: device.clone(),
            host: self.host.clone(),
        };
        let way = UnixStream::pair().and_then(|(way, ours)| {
            let file = taken.file().try_clone()?;
            Ok((way, self.host.carry(ours, description, file)?))
        });
        held.taken = Some(taken);
        match way {
            Ok((way, data)) => {
                self.take_ejected(device);
                held.data = Some(data);
                Ok(TakenUsb {
                    way: File::from(OwnedFd::from(way)),
                    speed,
                    held: Box::new(held),
                })
            }
            Err(error) => {
                let back = Box::new(held).give_back();
                Err(UsbFailure {
                    why: format!("cannot make a way to it: {error}"),
                    is_here: matches!(back, Ok(Some(_))),
                    is_declined: false,
                })
            }
        }
    }
}

/// The process of the helper, which first is the one that shows the window. Whatever
/// happens, somebody waits for its end, so that it does not stay in the list of
/// processes.
struct Helper(Option<Child>);

impl Helper {
    /// Ends it as long as it only shows the window. The helper itself does not listen to
    /// that, because it may have the device.
    fn close_window(&self) {
        if let Some(child) = &self.0 {
            // It has not been waited for, so the number is still its own.
            _ = kill_process(Pid::from_child(child), Signal::TERM);
        }
    }

    /// Tells the code of its end later, or None if a signal ended it.
    fn watch(mut self) -> Receiver<Option<i32>> {
        self.wait_for_it()
    }

    /// Waits for its end, but not for ever.
    fn end(self) -> Option<i32> {
        self.watch().recv_timeout(LONGEST_END).ok().flatten()
    }

    fn wait_for_it(&mut self) -> Receiver<Option<i32>> {
        let (sender, ended) = mpsc::channel();
        if let Some(mut child) = self.0.take() {
            _ = thread::Builder::new().spawn(move || {
                let status = child.wait();
                _ = sender.send(status.ok().and_then(|status| status.code()));
            });
        }
        ended
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.wait_for_it();
    }
}

/// The numbers of all devices that a machine could get, if this one is plugged in
fn others_beside(host: &impl Host, device: &UsbDevice) -> Option<Vec<u64>> {
    let UsbDevices { offered, refused } = host.list().ok()?;
    let is_it = |one: &UsbDevice| one.plugged_in == device.plugged_in;
    let mut places = refused.iter().map(|one| one.location);
    let is_there = offered.iter().any(is_it) || places.any(|one| one == Some(device.location));
    is_there.then(|| offered.iter().map(|one| one.plugged_in).collect())
}

/// Waits until Linux uses the device again. None: it is not plugged in any more. `others`
/// were there before it was reset. Without them, it does not count if it comes as a new one.
fn wait_until_back(
    host: &impl Host,
    device: &UsbDevice,
    others: Option<&[u64]>,
) -> Result<Option<UsbDevice>, String> {
    let end = Instant::now() + LONGEST_RETURN;
    let end_of_new = Instant::now() + LONGEST_NEW;
    loop {
        let UsbDevices { offered, refused } = host.list()?;
        let is_it = |one: &UsbDevice| {
            let is_new = others.is_some_and(|others| !others.contains(&one.plugged_in));
            one.plugged_in == device.plugged_in || is_new && is_back_as(device, one)
        };
        if let Some(device) = offered.into_iter().find(is_it) {
            return Ok(Some(device));
        }
        let mut refused = refused.into_iter();
        let Some(refused) = refused.find(|one| one.location == Some(device.location)) else {
            if others.is_none() || Instant::now() >= end_of_new {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        if Instant::now() >= end {
            return Err(format!(
                "this computer does not use it again: {}",
                refused.why
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

struct Held<H: Host> {
    data: Option<Data>,
    /// None once it was given back
    taken: Option<Taken>,
    ended: Receiver<Option<i32>>,
    device: UsbDevice,
    host: Arc<H>,
}

impl<H: Host> fmt::Debug for Held<H> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Held")
    }
}

impl<H: Host> Held<H> {
    fn release(&mut self) -> Result<(), String> {
        // First, nothing may be under way any more.
        self.data = None;
        let Some(taken) = self.taken.take() else {
            return Ok(());
        };
        let returning = taken.ask_back();
        if returning.is_decided(LONGEST_ANSWER) {
            return returning.finish(self.host.kernel());
        }
        // It keeps the file: if somebody kills the helper, only this program can give back.
        let host = self.host.clone();
        _ = thread::Builder::new().spawn(move || returning.finish(host.kernel()));
        Err("the helper does not answer".into())
    }
}

impl<H: Host> Drop for Held<H> {
    fn drop(&mut self) {
        // Also if the helper is dead, which could not do it any more
        _ = self.release();
    }
}

impl<H: Host> HeldUsb for Held<H> {
    fn give_back(mut self: Box<Self>) -> Result<Option<UsbDevice>, String> {
        let others = others_beside(&*self.host, &self.device);
        let given = self.release();
        _ = self.ended.recv_timeout(LONGEST_END);
        let back = wait_until_back(&*self.host, &self.device, others.as_deref())?;
        // Linux shows whether it uses a disk. Of the others, it only shows that they are
        // there.
        match given {
            Err(why) if back.is_some() && !self.device.keeps_files => Err(why),
            _ => Ok(back),
        }
    }
}

#[cfg(test)]
mod tests;
