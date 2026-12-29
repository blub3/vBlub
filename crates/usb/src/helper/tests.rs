//! The real helper in a thread, the real side of the manager, and a real socket between
//! them. The computer is made up: no window, no root, no device. Its folders `sys` and
//! `proc` are files, which the real look of root reads.

use super::*;
use crate::{
    STARTS,
    data::{Data, End, tests::MadeUp},
    description::{BYTES, Description},
    linux::tests::Made,
    start::Taken,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::retry_on_intr,
    net::{Shutdown, shutdown},
};
use std::{
    fs::{self, File},
    io,
    os::unix::{fs::MetadataExt, net::UnixStream},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};
use vblub_control::usb::{Order, read_reply};

const NEVER: usize = usize::MAX;
pub const DEVICE: &str = "sys/devices/usb1/1-1";
const DRIVERS: [Option<&str>; 3] = [Some("usb-storage"), Some("ch341"), None];
const MOUNT: (&str, &str, &str) = ("8:17", "/media/somebody/a", "/dev/sdb1");
const MOUNT_OF_SECOND: (&str, &str, &str) = ("8:32", "/media/somebody/b", "/dev/sdc");

type Change = fn(&mut World);

pub struct World {
    pub made: Made,
    kinds: Kinds,
    is_root: bool,
    /// Interfaces that a program has
    claimed: Vec<u8>,
    pub under_way: usize,
    /// The device waits for the rest of a command. A driver that gets it then hears nothing.
    is_in_a_command: bool,
    /// A reset does not work.
    ignores_reset: bool,
    /// The driver of the disk had to wait.
    was_silent: bool,
    log: Vec<String>,
    // How this computer is
    becomes_user: bool,
    /// The number of the interface that is not handed over
    refuses: Option<u8>,
    /// Which of the two ways the kernel has
    disk_closes_parts: bool,
    /// Something of it is in use, but not in the list of what is mounted
    is_in_use: Option<&'static str>,
    /// What the helper opened alone, and the other end, which tells when it is closed
    held: Vec<(String, io::PipeReader)>,
    /// Something happens before this call of the helper.
    change: Option<(usize, Change)>,
    has_changed: bool,
    was_taken_while_mounted: bool,
    // Who dies
    helper_calls: usize,
    vblub_calls: usize,
    helper_dies_at: usize,
    vblub_dies_at: usize,
    /// All of vBlub is killed when the helper comes to this call.
    vblub_dies_at_helper: usize,
    vblub_is_dead: bool,
    /// Nobody wants it from this call of the helper on, which waits until vBlub knows.
    cancelled_at_helper: usize,
    is_cancelled: bool,
    has_noticed: bool,
    /// The socket of vBlub
    link: Option<OwnedFd>,
}

/// One of the two sides of it
#[derive(Clone)]
pub struct Fake {
    world: Arc<Mutex<World>>,
    is_helper: bool,
}

impl World {
    fn mount(&mut self, one: (&str, &str, &str)) {
        self.made.mounts(&[one]);
    }

    fn mounted(&self) -> Option<&'static str> {
        let table = fs::read_to_string(self.made.0.join("proc/self/mountinfo")).unwrap();
        let mut disks = ["sdb1", "sdc"].into_iter();
        disks.find(|one| table.contains(one))
    }

    fn interface(number: u8) -> String {
        format!("{DEVICE}/1-1:1.{number}")
    }

    fn holds(&self, name: &str) -> bool {
        let is_open = |reader: &io::PipeReader| {
            let mut look = [PollFd::new(reader, PollFlags::empty())];
            retry_on_intr(|| poll(&mut look, Some(&Timespec::default()))).unwrap();
            !look[0].revents().contains(PollFlags::HUP)
        };
        let mut held = self.held.iter();
        held.any(|(one, reader)| one == name && is_open(reader))
    }

    /// Whether the kernel lets somebody have this alone
    fn is_free(&self, name: &str) -> bool {
        let is_used = |one: &str| {
            self.holds(one) || self.is_in_use == Some(one) || self.mounted() == Some(one)
        };
        let is_first = name.starts_with("sdb");
        let is_closed = self.disk_closes_parts && is_first && (is_used("sdb") || is_used("sdb1"));
        !is_used(name) && !is_closed
    }

    /// As the desktop does it
    fn mount_if_free(&mut self, one: (&str, &str, &str), name: &str) {
        let has_disk = self.made.0.join(World::interface(0)).join("host6").exists();
        if has_disk && self.is_free(name) {
            self.mount(one);
        }
    }

    /// Whether this computer has the whole device, as before
    pub fn is_well(&self) -> bool {
        let is_so = |(number, driver): (usize, &Option<&str>)| {
            let link = self
                .made
                .0
                .join(World::interface(number as u8))
                .join("driver");
            let is_there = fs::read_link(link).ok();
            is_there.map(|link| link.ends_with(driver.unwrap_or("nothing"))) == driver.map(|_| true)
        };
        let host = self.made.0.join(World::interface(0)).join("host6");
        self.claimed.is_empty() && host.exists() && DRIVERS.iter().enumerate().all(is_so)
    }

    /// How often each thing was done
    fn count(&self, what: &str) -> usize {
        self.log.iter().filter(|line| line.contains(what)).count()
    }

    /// Every interface was given back once, and every driver that was there was called
    /// once.
    #[track_caller]
    pub fn went_back_once(&self) {
        assert!(self.is_well(), "{:?}", self.log);
        for (number, driver) in DRIVERS.iter().enumerate() {
            assert_eq!(
                self.count(&format!("release {number}")),
                1,
                "{:?}",
                self.log
            );
            let expected = usize::from(driver.is_some());
            assert_eq!(self.count(&format!("connect {number}")), expected);
        }
    }
}

impl Fake {
    /// A device with two disks, of which the first has a partition, something with a
    /// driver of its own, and something without one
    pub fn new() -> Self {
        let made = Made::new();
        let first = made.stick();
        let second = first.replace("host6", "host7").replace("sdb", "sdc");
        made.write(&format!("{second}/dev"), "8:32\n");
        fs::create_dir(made.0.join(second).join("holders")).unwrap();
        let other = made.interface(DEVICE, [0xff, 0, 0]);
        made.driver(&other, "ch341");
        made.interface(DEVICE, [0xff, 0, 0]);
        Self::with(made)
    }

    fn with(made: Made) -> Self {
        let world = World {
            made,
            kinds: Kinds::Every,
            is_root: false,
            claimed: vec![],
            under_way: 0,
            is_in_a_command: false,
            ignores_reset: false,
            was_silent: false,
            log: vec![],
            becomes_user: true,
            refuses: None,
            disk_closes_parts: true,
            is_in_use: None,
            held: vec![],
            change: None,
            has_changed: false,
            was_taken_while_mounted: false,
            helper_calls: 0,
            vblub_calls: 0,
            helper_dies_at: NEVER,
            vblub_dies_at: NEVER,
            vblub_dies_at_helper: NEVER,
            vblub_is_dead: false,
            cancelled_at_helper: NEVER,
            is_cancelled: false,
            has_noticed: false,
            link: None,
        };
        Self {
            world: Arc::new(Mutex::new(world)),
            is_helper: false,
        }
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    /// Each call to the system. A side that dies here says nothing more, and all its
    /// files are closed, as with a killed process.
    pub fn call(&self, name: &str) -> MutexGuard<'_, World> {
        let mut world = self.world();
        let is_dead = if self.is_helper {
            world.helper_calls += 1;
            let count = world.helper_calls;
            if count == world.vblub_dies_at_helper {
                world.vblub_is_dead = true;
                // The process is gone, so its end is closed, whatever it waited for.
                shutdown(world.link.as_ref().unwrap(), Shutdown::Both).unwrap();
            }
            if count == world.cancelled_at_helper {
                world.is_cancelled = true;
                while !world.has_noticed {
                    drop(world);
                    thread::sleep(Duration::from_millis(1));
                    world = self.world();
                }
            }
            if let Some((_, change)) = world.change.take_if(|(at, _)| *at == count) {
                change(&mut world);
                world.has_changed = true;
            }
            count == world.helper_dies_at
        } else {
            world.vblub_calls += 1;
            world.vblub_is_dead |= world.vblub_calls == world.vblub_dies_at;
            world.vblub_is_dead
        };
        if is_dead {
            world.is_root &= !self.is_helper;
            drop(world);
            resume_unwind(Box::new("killed"));
        }
        if !name.is_empty() {
            let who = match (self.is_helper, world.is_root) {
                (true, true) => "root",
                (true, false) => "helper",
                (false, _) => "vblub",
            };
            world.log.push(format!("{who}: {name}"));
        }
        world
    }

    fn wanted(&self) -> Wanted {
        let folder = self.world().made.0.join(DEVICE);
        Wanted {
            bus: 1,
            device: 7,
            vendor: 0x1209,
            product: 9,
            plugged_in: fs::metadata(folder).unwrap().ino(),
        }
    }

    /// Starts the helper, does `then` with the device, and waits for the end of both.
    /// `None`: this side was killed.
    pub fn run<R>(&self, then: impl FnOnce(Taken) -> R) -> Option<Result<R, String>> {
        let _starts = STARTS.read();
        let numbers = self.wanted().arguments();
        let (link, theirs) = Link::pair().unwrap();
        self.world().link = Some(link.socket().try_clone_to_owned().unwrap());
        let helper = Self {
            is_helper: true,
            ..self.clone()
        };
        let thread = thread::spawn(move || {
            let result = run(&helper, &Link::new(theirs), &numbers);
            helper.world().is_root = false;
            result
        });
        let is_wanted = || {
            let mut world = self.world();
            world.has_noticed = world.is_cancelled;
            !world.is_cancelled
        };
        let side = AssertUnwindSafe(|| Taken::wait(link, self, &is_wanted).map(then));
        let result = catch_unwind(side);
        // Also the copy of the test, or nobody would seem to be gone
        self.world().link = None;
        // Both hold the lock only while they do something, so no panic was hidden.
        let helper = thread.join();
        if let Err(panic) = helper {
            assert_eq!(panic.downcast_ref(), Some(&"killed"), "the helper is wrong");
        }
        match result {
            Ok(result) => Some(result),
            Err(panic) => {
                assert_eq!(panic.downcast_ref(), Some(&"killed"), "vBlub is wrong");
                None
            }
        }
    }

    /// As a machine that uses the device: some transfers, and it goes back.
    fn use_it(&self, taken: Taken) -> Result<(), String> {
        for _ in 0..3 {
            let mut world = self.call("send");
            world.under_way += 1;
            world.is_in_a_command = true;
        }
        let mut world = self.call("collect");
        (world.under_way, world.is_in_a_command) = (0, false);
        drop(world);
        taken.give_back(self)
    }
}

impl System for Fake {
    fn caller(&self, _: &Link) -> Result<(u32, u32), String> {
        assert!(self.is_helper);
        self.call("").is_root = true;
        Ok((1000, 1000))
    }

    fn limit(&self, seconds: u32) {
        // The user who it becomes could not stop a clock of root's time any more.
        assert!(self.call("").is_root, "{seconds}");
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn look(&self, wanted: Wanted) -> Result<Target, String> {
        let world = self.call("");
        assert!(world.is_root);
        look(&world.made.0, wanted, world.kinds)
    }

    fn open(&self, wanted: Wanted) -> Result<OwnedFd, String> {
        assert!(self.call("open").is_root);
        assert_eq!((wanted.bus, wanted.device), (1, 7));
        Ok(File::open("/dev/null").unwrap().into())
    }

    fn open_alone(&self, volume: &Volume) -> Result<Option<OwnedFd>, String> {
        let mut world = self.call(&format!("hold {}", volume.name));
        assert!(world.is_root);
        if !world.is_free(&volume.name) {
            return Ok(None);
        }
        let (reader, writer) = io::pipe().unwrap();
        world.held.push((volume.name.clone(), reader));
        Ok(Some(writer.into()))
    }

    fn take(&self, _: &OwnedFd, interface: &Interface) -> Result<(), String> {
        let number = interface.number;
        let mut world = self.call(&format!("take {number}"));
        assert!(world.is_root);
        if world.refuses == Some(number) {
            return Err("refused".into());
        }
        assert!(world.holds("sdb") && world.holds("sdc"));
        assert_eq!(interface.driver.as_deref(), DRIVERS[usize::from(number)]);
        world.was_taken_while_mounted |= world.mounted().is_some();
        // As Linux names a program that has it
        world.made.driver(&World::interface(number), "usbfs");
        if number == 0 {
            let place = world.made.0.join(World::interface(0));
            for host in ["host6", "host7"] {
                fs::rename(place.join(host), world.made.0.join(host)).unwrap();
            }
        }
        world.claimed.push(number);
        Ok(())
    }

    fn become_user(&self, user: u32, group: u32) -> Result<(), String> {
        let mut world = self.call("become user");
        assert_eq!((user, group), (1000, 1000));
        if !world.becomes_user {
            return Err("refused".into());
        }
        world.is_root = false;
        Ok(())
    }
}

impl Kernel for Fake {
    fn release(&self, _: &OwnedFd, interface: u8) -> Result<(), String> {
        let mut world = self.call(&format!("release {interface}"));
        // Only the kernel may end transfers here, and only those of the dead.
        assert!(world.under_way == 0 || world.vblub_is_dead);
        world.under_way = 0;
        let at = world.claimed.iter().position(|one| *one == interface);
        let Some(at) = at else {
            return Ok(());
        };
        world.claimed.remove(at);
        let link = world
            .made
            .0
            .join(World::interface(interface))
            .join("driver");
        fs::remove_file(link).unwrap();
        Ok(())
    }

    fn reset(&self, _: &OwnedFd) -> Result<(), String> {
        let mut world = self.call("reset");
        assert!(world.claimed.is_empty() && world.under_way == 0);
        if world.ignores_reset {
            return Err("refused".into());
        }
        world.is_in_a_command = false;
        Ok(())
    }

    fn connect(&self, _: &OwnedFd, interface: u8) -> Result<(), String> {
        let mut world = self.call(&format!("connect {interface}"));
        assert!(world.claimed.is_empty(), "a driver may want all of them");
        world.was_silent |= interface == 0 && world.is_in_a_command;
        let place = World::interface(interface);
        let driver = DRIVERS[usize::from(interface)];
        world.made.driver(&place, driver.expect("none was there"));
        if interface == 0 {
            for host in ["host6", "host7"] {
                let away = world.made.0.join(host);
                if away.exists() {
                    fs::rename(away, world.made.0.join(&place).join(host)).unwrap();
                }
            }
        }
        Ok(())
    }
}

#[test]
fn a_device_is_taken_and_given_back() {
    let fake = Fake::new();
    fake.run(|taken| fake.use_it(taken))
        .unwrap()
        .unwrap()
        .unwrap();
    let expected = [
        "root: open",
        // Every disk is held.
        "root: hold sdb1",
        "root: hold sdb",
        "root: hold sdb1",
        "root: hold sdc",
        "root: take 0",
        "root: take 1",
        "root: take 2",
        "root: become user",
        "vblub: send",
        "vblub: send",
        "vblub: send",
        "vblub: collect",
        "helper: release 0",
        "helper: release 1",
        "helper: release 2",
        "helper: reset",
        "helper: connect 0",
        "helper: connect 1",
    ];
    assert_eq!(fake.world().log, expected);
    fake.world().went_back_once();
}

/// Whether anything was taken and by whom it was given back, once
#[track_caller]
fn is_left_well(fake: &Fake, by: &str) {
    let world = fake.world();
    assert!(!world.is_root);
    if world.count("take") == 0 {
        assert!(world.is_well() && world.count("release") == 0);
        return;
    }
    if world.count("take 2") == 1 {
        world.went_back_once();
    }
    assert!(world.is_well(), "{:?}", world.log);
    let gave = |line: &&String| line.contains("release") || line.contains("connect");
    assert!(
        world
            .log
            .iter()
            .filter(gave)
            .all(|line| line.starts_with(by)),
        "{:?}",
        world.log
    );
}

/// While the helper is at any of its calls, also those with which it gives back
#[test]
fn vblub_can_be_killed_at_every_call_of_the_helper() {
    let mut was_taken = 0;
    for at in 1.. {
        let fake = Fake::new();
        fake.world().vblub_dies_at_helper = at;
        let result = fake.run(|taken| fake.use_it(taken));
        let world = fake.world();
        if !world.vblub_is_dead {
            assert!(result.unwrap().unwrap().is_ok());
            assert!(at > 20, "{at}");
            break;
        }
        was_taken += usize::from(world.count("take 2") > 0);
        // Nobody wants it, so it stays, unless root is taking it just now.
        assert_eq!(at < 11, world.count("take") == 0, "{at}: {:?}", world.log);
        drop(world);
        is_left_well(&fake, "helper");
    }
    assert!(was_taken > 5);
}

/// Whether the helper was just taking it or not, only the helper gives it back.
#[test]
fn nobody_may_want_it_any_more() {
    for at in 1..=16 {
        let fake = Fake::new();
        fake.world().cancelled_at_helper = at;
        let why = fake.run(drop).unwrap().unwrap_err();
        assert_eq!(why, "nobody wants it any more");
        assert_eq!(fake.world().count("vblub"), 0);
        is_left_well(&fake, "helper");
    }
}

/// Nobody wants it any more, and then the helper dies while it takes the device.
#[test]
fn an_unwanted_device_is_not_lost_with_the_helper() {
    for at in 13..=17 {
        let fake = Fake::new();
        fake.world().cancelled_at_helper = 13;
        fake.world().helper_dies_at = at;
        fake.run(drop).unwrap().unwrap_err();
        let world = fake.world();
        assert_eq!(world.count("take"), (at - 13).min(3), "{:?}", world.log);
        world.went_back_once();
        assert_eq!(world.count("vblub: release"), 3);
    }
}

/// While it uses the device, with transfers under way or without
#[test]
fn vblub_can_be_killed_while_it_uses_the_device() {
    let mut were_under_way = 0;
    for at in 1.. {
        let fake = Fake::new();
        fake.world().vblub_dies_at = at;
        let result = fake.run(|taken| fake.use_it(taken));
        if !fake.world().vblub_is_dead {
            assert!(result.unwrap().unwrap().is_ok());
            assert_eq!(at, 5);
            break;
        }
        let world = fake.world();
        assert_eq!((world.count("reset"), world.was_silent), (1, false));
        were_under_way += usize::from(world.count("send") > world.count("collect"));
        drop(world);
        is_left_well(&fake, "helper");
        assert_eq!(fake.world().under_way, 0);
    }
    assert_eq!(were_under_way, 3);
}

/// The machine or vBlub ends in the middle of a command of the disk. A real stick was silent
/// for 22 seconds after that.
#[test]
fn a_stick_in_the_middle_of_a_command_is_reset() {
    let end_in_a_command = |fake: &Fake, taken: Taken| {
        fake.call("send").is_in_a_command = true;
        taken.give_back(fake)
    };
    // The helper does it, and this side if the helper is dead: after the 14 calls until the
    // device is taken, and at its first one with which it gives back.
    for (dies_at, by) in [(NEVER, "helper: reset"), (17, "vblub: reset")] {
        let fake = Fake::new();
        fake.world().helper_dies_at = dies_at;
        let result = fake.run(|taken| end_in_a_command(&fake, taken));
        result.unwrap().unwrap().unwrap();
        let world = fake.world();
        assert_eq!(
            (world.count("reset"), world.count(by)),
            (1, 1),
            "{:?}",
            world.log
        );
        assert!(!world.was_silent && !world.is_in_a_command);
        world.went_back_once();
    }
    // If it does not work, everything else goes on, and the driver has to wait.
    let fake = Fake::new();
    fake.world().ignores_reset = true;
    let result = fake.run(|taken| end_in_a_command(&fake, taken));
    result.unwrap().unwrap().unwrap();
    assert!(fake.world().was_silent);
    fake.world().went_back_once();
    // No machine had it yet.
    let fake = Fake::new();
    fake.world().refuses = Some(2);
    fake.run(drop).unwrap().unwrap_err();
    assert_eq!(fake.world().count("reset"), 0);
}

/// The same with the real thread for the data, whose transfers nobody answers
#[test]
fn vblub_can_be_killed_while_data_is_under_way() {
    let (mut were_under_way, mut is_done) = (0, false);
    for at in 1.. {
        let fake = Fake::new();
        fake.world().vblub_dies_at = at;
        let result = fake.run(|taken| {
            let hook = fake.clone();
            let hook = move |what: &str| {
                let mut world = hook.call(what);
                match what {
                    "send" => world.under_way += 1,
                    "collect" => world.under_way -= 1,
                    _ => {}
                }
            };
            let (mut machine, socket) = UnixStream::pair().unwrap();
            let description = Description::read(BYTES, 2).unwrap();
            let device = move || MadeUp::new(Box::new(hook)).0;
            let data = Data::start(socket, description, device).unwrap();
            let silent = || Order::Receive {
                endpoint: 4,
                length: 8,
            };
            let orders = [Order::Configure(2), silent(), silent(), silent()];
            for (number, order) in (0..).zip(orders) {
                // If the thread is dead already, the socket is closed.
                _ = order.write(number, &mut machine);
            }
            // The machine takes back only one of them.
            _ = Order::Cancel(2).write(9, &mut machine);
            for number in [0, 2] {
                if let Ok(Some((is_it, _))) = read_reply(&mut machine) {
                    assert_eq!(is_it, number);
                }
            }
            let end = data.stop();
            drop(fake.call("stopped"));
            assert_eq!(end, Some(End::Closed));
            taken.give_back(&fake)
        });
        let world = fake.world();
        assert_eq!(world.under_way, 0);
        if !world.vblub_is_dead {
            assert!(result.unwrap().unwrap().is_ok());
            assert_eq!((world.count("send"), world.count("collect")), (3, 3));
            is_done = true;
        }
        were_under_way += usize::from(world.count("send") > world.count("collect"));
        drop(world);
        is_left_well(&fake, "helper");
        if is_done {
            break;
        }
    }
    assert!(were_under_way >= 6, "{were_under_way}");
}

/// Then vBlub gives the device back with its own copy of the file, also if the helper has
/// only taken a part of it.
#[test]
fn the_helper_can_be_killed_at_every_call() {
    for at in 1.. {
        let fake = Fake::new();
        fake.world().helper_dies_at = at;
        let result = fake.run(|taken| fake.use_it(taken)).unwrap();
        let world = fake.world();
        if world.helper_calls < at {
            assert!(at > 20, "{at}");
            break;
        }
        let was_passed = at >= 12;
        let was_sent = world.count("send") > 0;
        assert_eq!(result.is_ok(), was_sent, "{at}");
        assert!(world.is_well(), "{at}: {:?}", world.log);
        if was_passed && world.count("helper: release") == 0 {
            world.went_back_once();
            assert_eq!(world.count("vblub: release"), 3);
        }
    }
}

/// The list of the manager may be old or wrong, and whoever starts the helper may lie.
#[test]
fn root_refuses_by_itself() {
    type Change = fn(&Made);
    const KEYBOARD: &[u8] = &[5, 1, 9, 6, 0xa1, 1, 0xc0];
    const MOUSE: &[u8] = &[5, 1, 9, 2, 0xa1, 1, 0xc0];
    fn input(made: &Made, description: &[u8]) {
        let interface = made.interface(DEVICE, [3, 0, 0]);
        made.write(
            &format!("{interface}/0003:1/report_descriptor"),
            description,
        );
    }
    let cases: [(Change, &str); 24] = [
        (
            |made| made.write(&format!("{DEVICE}/removable"), "fixed\n"),
            "built into",
        ),
        (
            |made| made.write(&format!("{DEVICE}/removable"), "unknown\n"),
            "does not say",
        ),
        (
            |made| made.write(&format!("{DEVICE}/bDeviceClass"), "09\n"),
            "hub",
        ),
        (
            |made| made.write(&format!("{DEVICE}/idVendor"), "05ac\n"),
            "Apple",
        ),
        (|made| drop(made.interface(DEVICE, [9, 0, 0])), "hub"),
        (|made| drop(made.interface(DEVICE, [3, 1, 1])), "keyboard"),
        (|made| drop(made.interface(DEVICE, [3, 1, 2])), "mouse"),
        (|made| input(made, KEYBOARD), "keyboard"),
        (|made| input(made, MOUSE), "mouse"),
        (|made| drop(made.interface(DEVICE, [2, 6, 0])), "network"),
        (
            |made| made.write(&format!("{DEVICE}/1-1:1.1/net/eth1/mtu"), "1500"),
            "network",
        ),
        (
            |made| drop(made.interface(DEVICE, [0xe0, 1, 1])),
            "Bluetooth",
        ),
        (
            |made| made.mounts(&[("8:17", "/", "/dev/sdb1")]),
            "needs it for /",
        ),
        (
            |made| made.mounts(&[("8:17", "/boot/efi", "/dev/sdb1")]),
            "needs it for /boot",
        ),
        // The second disk, and one that has a number of its own
        (
            |made| made.mounts(&[("8:32", "/home", "/dev/sdc")]),
            "needs it for /home",
        ),
        (
            |made| made.mounts(&[("0:41", "/srv", "/dev/sdc")]),
            "needs it for /srv",
        ),
        // Where people have their disks, but still in use
        (|made| made.mounts(&[MOUNT]), "mounted again"),
        (|made| made.mounts(&[MOUNT_OF_SECOND]), "mounted again"),
        (
            |made| made.mounts(&[("8:17", "/mnt", "/dev/sdb1")]),
            "mounted again",
        ),
        (
            |made| made.write("proc/swaps", "Filename\n/dev/sdb1 partition 1\n"),
            "memory",
        ),
        (
            |made| {
                let holders = "1-1:1.0/host7/target6:0:0/6:0:0:0/block/sdc/holders";
                made.write(&format!("{DEVICE}/{holders}/dm-0"), "");
            },
            "another disk",
        ),
        (
            |made| made.driver(&World::interface(1), "usbfs"),
            "another program",
        ),
        (
            |made| made.write(&format!("{DEVICE}/idProduct"), "0010\n"),
            "another device",
        ),
        (
            |made| made.write(&format!("{DEVICE}/devnum"), "8\n"),
            "another device",
        ),
    ];
    for (change, expected) in cases {
        let fake = Fake::new();
        change(&fake.world().made);
        let why = fake.run(drop).unwrap().unwrap_err();
        assert!(why.contains(expected), "{expected}: {why}");
        assert_eq!(fake.world().log, [""; 0], "{expected}");
    }

    // Another one with the same numbers, and none at all
    let fake = Fake::new();
    let numbers = Wanted {
        plugged_in: fake.wanted().plugged_in + 1,
        ..fake.wanted()
    };
    let helper = Fake {
        is_helper: true,
        ..fake.clone()
    };
    let (link, theirs) = Link::pair().unwrap();
    let theirs = Link::new(theirs);
    let why = run(&helper, &theirs, &numbers.arguments()).unwrap_err();
    assert_eq!(why, "another device is there now");
    assert_eq!(link.hear().unwrap().text, format!("{STOPPED}{why}"));
    fs::remove_file(fake.world().made.0.join("sys/dev/char/189:6")).unwrap();
    let why = run(&helper, &theirs, &numbers.arguments()).unwrap_err();
    assert_eq!(why, "it is not there any more");
    let why = run(&helper, &theirs, &["1".into()]).unwrap_err();
    assert!(why.contains("something else"));
    assert_eq!(fake.world().log, [""; 0]);
}

/// Whatever the manager says. The real helper looks with this rule.
#[test]
fn root_gives_only_sticks_and_disks() {
    let only_disks = |made| {
        let fake = Fake::with(made);
        fake.world().kinds = Kinds::Disks;
        fake
    };
    // It has parts of other kinds.
    let fake = Fake::new();
    fake.world().kinds = Kinds::Disks;
    let made = Made::new();
    let printer = made.device("1-1", "removable\n");
    made.interface(&printer, [7, 1, 2]);
    for fake in [fake, only_disks(made)] {
        let why = fake.run(drop).unwrap().unwrap_err();
        assert!(why.contains("only gives sticks and disks"), "{why}");
        assert_eq!(fake.world().log, [""; 0]);
    }
    let made = Made::new();
    made.stick();
    let fake = only_disks(made);
    let wanted = fake.wanted();
    let world = fake.world();
    assert!(look(&world.made.0, wanted, Kinds::Disks).is_ok());
}

/// The desktop may mount one of the disks at any time, if the kernel lets it.
#[test]
fn a_mounted_disk_is_never_taken() {
    for closes in [true, false] {
        let mounts: [fn(&mut World); 2] = [
            |world| world.mount_if_free(MOUNT, "sdb1"),
            |world| world.mount_if_free(MOUNT_OF_SECOND, "sdc"),
        ];
        for mount in mounts {
            let mut refused = 0;
            for at in 1.. {
                let fake = Fake::new();
                fake.world().disk_closes_parts = closes;
                fake.world().change = Some((at, mount));
                let result = fake.run(|taken| fake.use_it(taken)).unwrap();
                let world = fake.world();
                if !world.has_changed {
                    assert!(at > 20, "{at}");
                    break;
                }
                assert!(!world.was_taken_while_mounted, "{at}");
                assert!(world.is_well());
                assert_eq!(result.is_err(), world.count("take") == 0, "{at}");
                refused += usize::from(result.is_err());
            }
            assert!(refused > 5, "{refused}");
        }
    }
}

#[test]
fn what_changes_or_is_in_use_is_not_taken() {
    for name in ["sdb", "sdb1", "sdc"] {
        let fake = Fake::new();
        fake.world().is_in_use = Some(name);
        let why = fake.run(drop).unwrap().unwrap_err();
        assert_eq!(why, "a disk in it is in use");
        assert_eq!(fake.world().count("take"), 0);
    }
    // caller, limit, look, open, look, holding of sdb1, sdb, sdb1 and sdc, look, look
    for at in 4..=5 {
        let fake = Fake::new();
        let change = |world: &mut World| drop(world.made.interface(DEVICE, [0xff, 1, 1]));
        fake.world().change = Some((at, change));
        assert!(fake.run(drop).unwrap().unwrap_err().contains("changed"));
        assert_eq!(fake.world().count("take"), 0);
    }
}

/// A second card, or a disk that woke up, between the file and the answer: nobody holds it, so
/// it can be mounted.
#[test]
fn a_disk_that_appears_while_the_helper_waits_is_not_taken() {
    fn appears(world: &mut World) {
        let disk = format!(
            "{}/host8/target8:0:0/8:0:0:0/block/sdd",
            World::interface(0)
        );
        world.made.write(&format!("{disk}/dev"), "8:48\n");
        fs::create_dir(world.made.0.join(disk).join("holders")).unwrap();
    }
    fn is_mounted(world: &mut World) {
        appears(world);
        world.mount(("8:48", "/media/somebody/c", "/dev/sdd"));
    }
    let waited = Some("it changed while the helper waited");
    for (change, expected) in [(appears as Change, waited), (is_mounted, None)] {
        let fake = Fake::new();
        fake.world().change = Some((11, change));
        let result = fake.run(drop).unwrap();
        let world = fake.world();
        assert!(world.has_changed);
        assert_eq!(world.count("take"), 0, "{:?}", world.log);
        assert!(world.is_well(), "{:?}", world.log);
        let why = result.unwrap_err();
        assert!(expected.is_none_or(|expected| why == expected), "{why}");
    }
}

/// The manager has to hear of all parts, or of none.
#[test]
fn a_list_that_does_not_fit_is_refused_before_the_taking() {
    let one_long: fn(&Made) = |made| made.driver(&World::interface(1), &"x".repeat(LONGEST));
    let many: fn(&Made) = |made| {
        for _ in 0..30 {
            let interface = made.interface(DEVICE, [0xff, 0, 0]);
            made.driver(&interface, &"x".repeat(40));
        }
    };
    for change in [one_long, many] {
        let fake = Fake::new();
        change(&fake.world().made);
        assert_eq!(
            fake.run(drop).unwrap().unwrap_err(),
            "it has too many parts"
        );
        assert_eq!(fake.world().log, [""; 0]);
    }
}

#[test]
fn what_fails_on_the_way_is_given_back() {
    for number in 0..3 {
        let fake = Fake::new();
        fake.world().refuses = Some(number);
        assert_eq!(fake.run(drop).unwrap().unwrap_err(), "refused");
        let world = fake.world();
        assert!(world.is_well());
        // All of it, because the kernel may have done a part of what it refused.
        world.went_back_once();
    }
    let fake = Fake::new();
    fake.world().becomes_user = false;
    let why = fake.run(drop).unwrap().unwrap_err();
    assert!(why.contains("did not become"), "{why}");
    fake.world().went_back_once();
    assert_eq!(fake.world().count("vblub: release"), 0);
}

/// Without a word, for example after a panic in the manager
#[test]
fn a_device_that_is_dropped_goes_back() {
    let fake = Fake::new();
    fake.run(drop).unwrap().unwrap();
    is_left_well(&fake, "helper");
}

#[test]
fn interfaces_are_told_as_text() {
    let interface = |number, driver: Option<&str>| Interface {
        number,
        driver: driver.map(Into::into),
    };
    let interfaces = vec![interface(0, Some("usb-storage")), interface(12, None)];
    assert_eq!(write(&interfaces), "0 usb-storage, 12 -");
    assert_eq!(read("0 usb-storage, 12 -"), Some(interfaces));
    for bad in ["", "x usb-storage", "300 -", "1"] {
        assert_eq!(read(bad), None);
    }
}

/// Before it looks at anything
#[test]
fn a_helper_that_is_not_root_does_nothing() {
    if geteuid().is_root() {
        return;
    }
    let (link, theirs) = Link::pair().unwrap();
    let result = run(&ThisSystem, &Link::new(theirs), &["1".into()]);
    assert_eq!(result.unwrap_err(), "the helper is not root");
    let text = link.hear().unwrap().text;
    assert_eq!(text, "Stopped: the helper is not root");
}

#[test]
#[should_panic(expected = "a test wanted to touch this computer")]
fn no_test_opens_a_device() {
    _ = ThisSystem.open(Fake::new().wanted());
}

/// Not a test of its own: [`nothing_of_the_caller_stays`] starts it, and it tells what it
/// still has.
#[test]
#[ignore = "another test starts it"]
fn what_is_left() {
    if std::env::var_os("PKEXEC_UID").is_none() {
        return;
    }
    let link = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    // As the real helper, it opens its own end only afterwards.
    drop(link);
    kernel::forget_the_caller("PKEXEC_UID").unwrap();
    let link = Link::new(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    let status = fs::read_to_string("/proc/thread-self/status").unwrap();
    let signals = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        u64::from_str_radix(line.unwrap().trim(), 16).unwrap()
    };
    let files = fs::read_dir("/proc/self/fd").unwrap().flatten();
    // Without the file with this list, and the link
    let files = files.filter_map(|file| fs::read_link(file.path()).ok());
    let files = files.filter(|file| !file.starts_with("/proc"));
    let files: Vec<_> = files
        .map(|file| {
            file.to_string_lossy()
                .split(':')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    let variables: Vec<_> = std::env::vars_os().collect();
    let folder = std::env::current_dir().unwrap();
    let ignored = signals("SigIgn:");
    link.say(&format!(
        "{files:?} {variables:?} {folder:?} {:#x} {:#x} {:#x}",
        signals("SigBlk:"),
        // HUP, INT, QUIT, TERM, TSTP, TTIN, TTOU
        ignored & 0x38_4007,
        ignored & 1 << (libc::SIGALRM - 1),
    ))
    .unwrap();
    // Its own end comes from the signal.
    kernel::limit(1);
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

#[test]
fn nothing_of_the_caller_stays() {
    use std::os::unix::process::ExitStatusExt;
    let _starts = crate::STARTS.write();
    let (link, theirs) = Link::pair().unwrap();
    let mut command = std::process::Command::new("/bin/sh");
    command.args([
        "-c",
        "exec 5< /etc/passwd 9> /dev/null; exec /usr/bin/env --ignore-signal=ALRM \
         --block-signal=ALRM --block-signal=TERM \"$0\" --exact --ignored --test-threads=1 \
         helper::tests::what_is_left",
    ]);
    command.arg(std::env::current_exe().unwrap());
    command.env("PKEXEC_UID", "1000").env("LD_SOMETHING", "x");
    let mut child = command.stdin(theirs).spawn().unwrap();
    drop(command);
    let text = link.hear().unwrap().text;
    let expected = "[\"socket\", \"/dev/null\", \"/dev/null\", \"socket\"] \
                    [(\"PKEXEC_UID\", \"1000\")] \"/\" 0x0 0x384007 0x0";
    assert_eq!(text, expected);
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGALRM));
}

mod attack;
