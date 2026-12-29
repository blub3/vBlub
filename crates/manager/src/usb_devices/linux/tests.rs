//! No window, no root and no device: the desktop and the helper are made up. The helper
//! speaks over a real link, and a real process stands for its own.

use super::*;
use crate::usb_devices::RefusedUsbDevice;
use rustix::event::PollFlags;
use std::{
    io::{PipeReader, PipeWriter, pipe},
    os::fd::{AsFd, BorrowedFd},
    path::Path,
    process::ChildStdin,
    sync::MutexGuard,
};
use vblub_usb::{
    data::{Device, Finished, Problem, Transfer},
    helper::{GIVE_BACK, IS_BACK, IS_USER, STOPPED, TAKE_IT, TAKES},
};

const PLACE: &str = "/media/somebody/My Stick";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Window {
    Password,
    Dismissed,
    NotAllowed,
    /// Nobody does anything with it.
    StaysOpen,
    /// The helper refuses the device.
    Refused,
    /// Somebody kills the helper once it has the device.
    Killed,
    /// The helper does not get on with giving back, and somebody kills it then.
    Hangs,
}

#[derive(Debug)]
struct State {
    window: Window,
    /// None if it is pulled out
    device: Option<UsbDevice>,
    is_taken: bool,
    /// So many looks after its return the disk is not there yet.
    late: usize,
    /// Linux finds it as this one after the reset.
    comes_as: Option<UsbDevice>,
    /// Another one, which stays plugged in
    other: Option<UsbDevice>,
    mounts: Vec<(String, String)>,
    disk: u64,
    refuses: Option<&'static str>,
    cannot_carry: bool,
    /// Only for a helper that hangs
    is_killed: bool,
    log: Vec<String>,
    children: Vec<u32>,
    open_window: Option<ChildStdin>,
}

#[derive(Clone, Debug)]
struct Fake(Arc<Mutex<State>>);

/// It never says anything.
struct Quiet(PipeReader, #[expect(dead_code)] PipeWriter, Fake);

impl Drop for Quiet {
    fn drop(&mut self) {
        self.2.log("no data any more");
    }
}

impl Device for Quiet {
    fn ready(&self) -> (BorrowedFd<'_>, PollFlags) {
        (self.0.as_fd(), PollFlags::IN)
    }

    fn start(&mut self, _: u32, _: Transfer) -> Result<(), Problem> {
        Err(Problem::Silent)
    }

    fn cancel(&mut self, _: u32) {}

    fn collect(&mut self) -> Result<Option<Finished>, Problem> {
        Ok(None)
    }

    fn choose(&mut self, _: u8, _: u8) -> Result<(), Problem> {
        Ok(())
    }

    fn clear(&mut self, _: u8) -> Result<(), Problem> {
        Ok(())
    }
}

fn device() -> UsbDevice {
    UsbDevice {
        plugged_in: 77,
        name: "Stick".into(),
        vendor: 1,
        product: 2,
        serial: None,
        location: 0x107,
        socket: None,
        mounted: vec![PLACE.into()],
        keeps_files: true,
        is_empty: false,
        proof: None,
        machine: None,
    }
}

impl Fake {
    fn new(window: Window) -> (Linux<Self>, Self) {
        let state = State {
            window,
            device: Some(device()),
            is_taken: false,
            late: 0,
            comes_as: None,
            other: None,
            mounts: vec![
                ("/".into(), "/dev/vblub-none-a1".into()),
                (PLACE.into(), "/dev/vblubnoneb1".into()),
            ],
            disk: 5,
            refuses: None,
            cannot_carry: false,
            is_killed: false,
            log: vec![],
            children: vec![],
            open_window: None,
        };
        let fake = Self(Arc::new(Mutex::new(state)));
        (Linux::with(fake.clone()), fake)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn log(&self, what: &str) {
        self.state().log.push(what.into());
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.state().log)
    }

    fn goes_back(&self, who: &str) {
        let mut state = self.state();
        state.log.push(format!("{who} gives back"));
        state.is_taken = false;
        state.late = 2;
        if let Some(new) = state.comes_as.take() {
            state.device = Some(new);
        }
        // The disk is a new one.
        state.disk += 1;
    }

    /// What the helper does after the password. The end of `process` ends its process.
    fn help(&self, link: &Link, process: Option<ChildStdin>, window: Window) {
        match window {
            Window::Dismissed | Window::NotAllowed => return,
            Window::StaysOpen => {
                // A window does not close because nobody listens any more.
                self.state().open_window = process;
                drop(link.hear());
                return;
            }
            Window::Refused => {
                _ = link.say(&format!("{STOPPED}it is a hub"));
                return;
            }
            Window::Password | Window::Killed | Window::Hangs => {}
        }
        let file = File::open("/dev/null").unwrap().into();
        _ = link.pass(&format!("{TAKES}0 usb-storage"), &file);
        if link.hear().is_none_or(|message| message.text != TAKE_IT) {
            return;
        }
        self.state().is_taken = true;
        _ = link.say(IS_USER);
        if window == Window::Killed {
            return;
        }
        let order = link.hear().map(|message| message.text);
        assert!(order.is_none_or(|order| order == GIVE_BACK));
        if window == Window::Hangs {
            while !self.state().is_killed {
                thread::sleep(Duration::from_millis(1));
            }
            return;
        }
        self.goes_back("helper");
        _ = link.say(IS_BACK);
    }

    /// Nobody of those that were started is left, also not as one that has ended.
    #[track_caller]
    fn has_no_children(&self) {
        let end = Instant::now() + Duration::from_secs(60);
        let children = std::mem::take(&mut self.state().children);
        for child in children {
            while Path::new(&format!("/proc/{child}")).exists() {
                assert!(Instant::now() < end, "nobody waited for {child}");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

impl Kernel for Fake {
    fn release(&self, _: &OwnedFd, _: u8) -> Result<(), String> {
        Ok(())
    }

    fn reset(&self, _: &OwnedFd) -> Result<(), String> {
        Ok(())
    }

    fn connect(&self, _: &OwnedFd, _: u8) -> Result<(), String> {
        self.goes_back("manager");
        Ok(())
    }
}

impl Host for Fake {
    fn check(&self) -> Result<(), String> {
        Ok(())
    }

    fn list(&self) -> Result<UsbDevices, String> {
        let mut state = self.state();
        let mut devices = UsbDevices::default();
        devices.offered.extend(state.other.clone());
        let Some(device) = state.device.clone() else {
            return Ok(devices);
        };
        if state.is_taken || state.late > 0 {
            state.late = state.late.saturating_sub(1);
            devices.refused.push(RefusedUsbDevice {
                name: device.name,
                location: Some(device.location),
                why: "Linux does not show the disk in it yet".into(),
            });
        } else {
            devices.offered.push(device);
        }
        Ok(devices)
    }

    fn mounts(&self) -> Result<Vec<Mount>, String> {
        let mount = |(place, source): &(String, String)| Mount {
            number: "8:17".into(),
            place: place.into(),
            source: source.into(),
        };
        Ok(self.state().mounts.iter().map(mount).collect())
    }

    fn disk(&self, _: &str) -> Option<u64> {
        Some(self.state().disk)
    }

    fn udisks(&self, order: &str, name: &str) -> Result<(), String> {
        self.log(&format!("{order} {name}"));
        self.state().refuses.map_or(Ok(()), |why| Err(why.into()))
    }

    fn details(&self, _: &UsbDevice) -> Result<(Description, Speed), String> {
        let bytes = [9, 2, 18, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 0, 8, 6, 80, 0];
        Ok((Description::read(&bytes, 1).unwrap(), Speed::High))
    }

    fn start(&self, wanted: Wanted) -> Result<(Link, Child), String> {
        assert_eq!((wanted.bus, wanted.device), (1, 7));
        let window = self.state().window;
        let code = match window {
            Window::Dismissed => 126,
            Window::NotAllowed => 127,
            Window::Refused => 1,
            _ => 0,
        };
        let (link, theirs) = Link::pair().unwrap();
        // It ends when its input does, or with the signal that closes a window.
        let mut child = Command::new("/bin/sh")
            .args(["-c", &format!("read -r _; exit {code}")])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        self.state().children.push(child.id());
        let (fake, process) = (self.clone(), child.stdin.take());
        thread::spawn(move || fake.help(&Link::new(theirs), process, window));
        Ok((link, child))
    }

    fn kernel(&self) -> &dyn Kernel {
        self
    }

    fn carry(&self, way: UnixStream, what: Description, file: OwnedFd) -> io::Result<Data> {
        drop(file);
        if self.state().cannot_carry {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let (reader, writer) = pipe()?;
        let fake = self.clone();
        Data::start(way, what, move || Quiet(reader, writer, fake))
    }
}

fn take(linux: &Linux<Fake>) -> Result<TakenUsb, UsbFailure> {
    linux.take(&device(), "Leopard", &Cancel::default())
}

#[test]
fn a_device_goes_to_the_machine_and_back() {
    let (linux, fake) = Fake::new(Window::Password);
    let taken = take(&linux).unwrap();
    assert_eq!(taken.speed, Speed::High);
    assert_eq!(fake.take_log(), [""; 0]);
    let back = taken.held.give_back();
    assert_eq!(back, Ok(Some(device())));
    // Nothing may be under way any more when it goes back.
    assert_eq!(fake.take_log(), ["no data any more", "helper gives back"]);
    fake.has_no_children();
}

/// After a reset, Linux can find a stick as a new one.
#[test]
fn a_stick_that_comes_back_as_a_new_one_is_found() {
    let socket = |text: &str| Some(text.to_string());
    let old = UsbDevice {
        socket: socket("2-4"),
        ..device()
    };
    let new = UsbDevice {
        plugged_in: 78,
        location: 0x108,
        ..old.clone()
    };
    let with_serial = |device: &UsbDevice, text| UsbDevice {
        serial: vblub_usb::UsbSerial::new(text),
        ..device.clone()
    };
    let elsewhere = UsbDevice {
        location: 0x302,
        socket: socket("3-4"),
        ..new.clone()
    };
    let other_model = UsbDevice {
        product: 3,
        ..new.clone()
    };
    let take = |old: &UsbDevice| {
        let (linux, fake) = Fake::new(Window::Password);
        fake.state().device = Some(old.clone());
        let taken = linux.take(old, "Leopard", &Cancel::default());
        (taken.unwrap().held, fake)
    };
    let cases = [
        (old.clone(), new.clone(), true),
        // Slower, on another bus
        (with_serial(&old, "A"), with_serial(&elsewhere, "A"), true),
        (old.clone(), elsewhere, false),
        (with_serial(&old, "A"), with_serial(&new, "B"), false),
        (old.clone(), other_model, false),
    ];
    for (at, (old, new, is_found)) in cases.into_iter().enumerate() {
        let (held, fake) = take(&old);
        fake.state().comes_as = Some(new.clone());
        assert_eq!(held.give_back(), Ok(is_found.then_some(new)), "{at}");
    }

    // One with the same number was there before.
    let old_with_serial = with_serial(&old, "A");
    let (held, fake) = take(&old_with_serial);
    fake.state().other = Some(UsbDevice {
        plugged_in: 60,
        location: 0x103,
        ..old_with_serial
    });
    fake.state().comes_as = Some(with_serial(&new, "B"));
    assert_eq!(held.give_back(), Ok(None));

    // Somebody pulled it out before, and people have to hear of that.
    let (held, fake) = take(&old);
    fake.state().device = None;
    fake.state().comes_as = Some(new);
    assert_eq!(held.give_back(), Ok(None));
}

/// Mac OS ejects a stick when somebody drags it to the trash, and many sticks stay empty then.
#[test]
fn a_stick_that_the_machine_ejected_comes_back_empty() {
    let (linux, fake) = Fake::new(Window::Password);
    let taken = take(&linux).unwrap();
    fake.state().device.as_mut().unwrap().is_empty = true;
    let back = taken.held.give_back().unwrap().unwrap();
    assert!(back.is_empty && back.is_still(&device()));
}

#[test]
fn a_device_that_is_only_dropped_goes_back() {
    for (window, who) in [
        (Window::Password, "helper gives back"),
        (Window::Killed, "manager gives back"),
    ] {
        let (linux, fake) = Fake::new(window);
        drop(take(&linux).unwrap());
        fake.has_no_children();
        assert_eq!(fake.take_log(), ["no data any more", who]);
    }
}

/// The kernel can need long for a device that does not answer. The helper is killed only
/// after people have heard that it does not answer.
#[test]
fn a_helper_that_hangs_and_dies_does_not_lose_the_device() {
    let (linux, fake) = Fake::new(Window::Hangs);
    let start = Instant::now();
    drop(take(&linux).unwrap());
    // This did not wait for the end of the helper.
    assert!(start.elapsed() >= LONGEST_ANSWER);
    assert_eq!(fake.take_log(), ["no data any more"]);
    fake.state().is_killed = true;
    let end = Instant::now() + Duration::from_secs(20);
    while fake.state().is_taken {
        assert!(Instant::now() < end, "nobody has the device");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(fake.take_log(), ["manager gives back"]);
    fake.has_no_children();
}

#[test]
fn the_manager_gives_back_if_the_helper_is_dead() {
    let (linux, fake) = Fake::new(Window::Killed);
    let taken = take(&linux).unwrap();
    // While the machine still has it
    fake.has_no_children();
    assert_eq!(taken.held.give_back(), Ok(Some(device())));
    assert_eq!(fake.take_log(), ["no data any more", "manager gives back"]);
}

#[test]
fn a_device_that_was_pulled_out_is_not_back() {
    let (linux, fake) = Fake::new(Window::Password);
    let taken = take(&linux).unwrap();
    fake.state().device = None;
    assert_eq!(taken.held.give_back(), Ok(None));
    fake.has_no_children();
}

#[test]
fn without_the_password_it_stays_here() {
    for (window, expected) in [
        (Window::Dismissed, "the window for the password was closed"),
        (Window::NotAllowed, "did not allow it"),
        (Window::Refused, "it is a hub"),
    ] {
        let (linux, fake) = Fake::new(window);
        let failure = take(&linux).unwrap_err();
        assert!(failure.why.contains(expected), "{failure:?}");
        assert!(failure.is_here);
        assert_eq!(failure.is_declined, matches!(window, Window::Dismissed));
        fake.has_no_children();
        assert_eq!(fake.take_log(), [""; 0]);
    }
}

#[test]
fn the_window_closes_when_nobody_wants_it() {
    let (linux, fake) = Fake::new(Window::StaysOpen);
    let cancel = Cancel::default();
    let start = Instant::now();
    let failure = thread::scope(|scope| {
        let taking = scope.spawn(|| linux.take(&device(), "Leopard", &cancel));
        while fake.state().children.is_empty() {
            thread::sleep(Duration::from_millis(1));
        }
        cancel.cancel();
        taking.join().unwrap().unwrap_err()
    });
    assert!(failure.is_here, "{failure:?}");
    fake.has_no_children();
    assert!(start.elapsed() < Duration::from_secs(60));
}

#[test]
fn a_device_without_a_way_goes_back() {
    let (linux, fake) = Fake::new(Window::Password);
    fake.state().cannot_carry = true;
    let failure = take(&linux).unwrap_err();
    assert!(failure.is_here && failure.why.contains("cannot make a way"));
    assert_eq!(fake.take_log(), ["helper gives back"]);
    fake.has_no_children();
}

#[test]
fn disks_are_ejected_and_mounted_again() {
    let (linux, fake) = Fake::new(Window::Dismissed);
    linux.eject(PLACE).unwrap();
    linux.mount_again(&device()).unwrap();
    // It is done.
    linux.mount_again(&device()).unwrap();
    assert_eq!(
        fake.take_log(),
        ["unmount vblubnoneb1", "mount vblubnoneb1"]
    );

    // What nobody has mounted, and something that has no file of a disk
    linux.eject("/media/somebody/Other").unwrap();
    assert!(linux.eject("/").is_err());
    assert_eq!(fake.take_log(), [""; 0]);

    // A name can belong to another disk by now.
    linux.eject(PLACE).unwrap();
    fake.state().disk += 1;
    linux.mount_again(&device()).unwrap();
    assert_eq!(fake.take_log(), ["unmount vblubnoneb1"]);

    // The desktop was faster.
    linux.eject(PLACE).unwrap();
    fake.state().refuses = Some("Error.AlreadyMounted: it is");
    linux.mount_again(&device()).unwrap();
    fake.state().refuses = None;
    linux.eject(PLACE).unwrap();
    fake.state().refuses = Some("wrong\u{1b}[2J");
    let why = linux.mount_again(&device()).unwrap_err();
    assert_eq!(why, "wrong?[2J");

    fake.state().refuses = Some("UDisks2.Error.DeviceBusy: Error unmounting SECRET");
    let why = linux.eject(PLACE).unwrap_err();
    assert!(why.contains("Close the windows and programs"), "{why}");
}

#[test]
fn what_is_missing_comes_with_what_to_do() {
    let script = || Some(PathBuf::from("/home/a b/usb-helper.sh"));
    for problem in [
        installed::Problem::Missing,
        installed::Problem::OtherVersion,
    ] {
        let advice = advice_for(&problem, script());
        let line = "sudo /bin/sh '/home/a b/usb-helper.sh' install";
        assert_eq!(advice.command.as_deref(), Some(line));
        assert!(advice.text.contains(&problem.to_string()));
        assert!(advice.text.contains("could still exchange the files"));
        assert!(advice.to_string().ends_with(&format!("\n    {line}")));
        // A build that is no package
        let advice = advice_for(&problem, None);
        assert_eq!(advice.command, None);
        assert!(advice.text.contains("Unpack the package"));
    }
    // Installing would not repair that.
    let path = "/usr/lib/vblub".into();
    let problem = installed::Problem::NotSafe(path, "can be changed by others than root");
    let advice = advice_for(&problem, script());
    assert_eq!(advice.command, None);
    let text = "/usr/lib/vblub can be changed by others than root";
    assert!(advice.text.contains(text));
    let problem = installed::Problem::NoPkexec;
    assert_eq!(advice_for(&problem, script()).command, None);
    // Nobody is told to put an older helper in the place of a newer one.
    let advice = advice_for(&installed::Problem::Newer, script());
    assert_eq!(advice.command, None);
    assert!(advice.text.contains("Start the newer vBlub"));
}
