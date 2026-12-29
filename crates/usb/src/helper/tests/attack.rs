//! What a review of the helper found: ways to lose a device, and devices that people need.

use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// The made-up computer with a clock. Taking an interface takes a while, as with a disk that
/// has to wake up, or one that does not answer. The kernel ends the helper as the real one
/// would: after the order that it is in.
struct Slow {
    fake: Fake,
    seconds_for_each: u32,
    left: AtomicU32,
    /// How many seconds went by
    passed: AtomicU32,
    start: Instant,
}

impl Slow {
    fn new(fake: &Fake, seconds_for_each: u32) -> Self {
        Self {
            fake: Fake {
                is_helper: true,
                ..fake.clone()
            },
            seconds_for_each,
            left: AtomicU32::new(0),
            passed: AtomicU32::new(0),
            start: Instant::now(),
        }
    }
}

impl System for Slow {
    fn caller(&self, link: &Link) -> Result<(u32, u32), String> {
        self.fake.caller(link)
    }

    fn limit(&self, seconds: u32) {
        self.left.store(seconds, Ordering::Relaxed);
        self.fake.limit(seconds);
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_secs(self.passed.load(Ordering::Relaxed).into())
    }

    fn look(&self, wanted: Wanted) -> Result<Target, String> {
        self.fake.look(wanted)
    }

    fn open(&self, wanted: Wanted) -> Result<OwnedFd, String> {
        self.fake.open(wanted)
    }

    fn open_alone(&self, volume: &Volume) -> Result<Option<OwnedFd>, String> {
        self.fake.open_alone(volume)
    }

    fn take(&self, file: &OwnedFd, interface: &Interface) -> Result<(), String> {
        let result = self.fake.take(file, interface);
        self.passed
            .fetch_add(self.seconds_for_each, Ordering::Relaxed);
        let left = self.left.load(Ordering::Relaxed);
        if left > 0 && left <= self.seconds_for_each {
            self.fake.world().is_root = false;
            resume_unwind(Box::new("killed"));
        }
        let left = left.saturating_sub(self.seconds_for_each);
        self.left.store(left, Ordering::Relaxed);
        result
    }

    fn become_user(&self, user: u32, group: u32) -> Result<(), String> {
        self.fake.become_user(user, group)
    }
}

impl Kernel for Slow {
    fn release(&self, file: &OwnedFd, interface: u8) -> Result<(), String> {
        self.fake.release(file, interface)
    }

    fn reset(&self, file: &OwnedFd) -> Result<(), String> {
        self.fake.reset(file)
    }

    fn connect(&self, file: &OwnedFd, interface: u8) -> Result<(), String> {
        self.fake.connect(file, interface)
    }
}

/// Whether this computer has the device afterwards, or a machine got it
fn is_nowhere(seconds_for_each: u32) -> bool {
    let _starts = STARTS.read();
    let fake = Fake::new();
    let numbers = fake.wanted().arguments();
    let (link, theirs) = Link::pair().unwrap();
    let slow = Slow::new(&fake, seconds_for_each);
    let thread = thread::spawn(move || run(&slow, &Link::new(theirs), &numbers));
    let taken = Taken::wait(link, &fake, &|| true);
    let has_it = taken.is_ok();
    if let Ok(taken) = taken {
        taken.give_back(&fake).unwrap();
    }
    _ = thread.join();
    let world = fake.world();
    !has_it && !world.is_well()
}

/// The kernel can end the helper between any two parts.
#[test]
fn a_slow_device_does_not_get_lost() {
    for seconds_for_each in [1, 4, 6, 10, 20] {
        let is_nowhere = is_nowhere(seconds_for_each);
        assert!(!is_nowhere, "{seconds_for_each}: nobody has it");
    }
}

/// Not a test of its own: the next one starts it with a clock of the caller.
#[test]
#[ignore = "another test starts it"]
fn work_after_forgetting() {
    if std::env::var_os("PKEXEC_UID").is_none() {
        return;
    }
    kernel::forget_the_caller("PKEXEC_UID").unwrap();
    let link = Link::new(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    link.say("ready").unwrap();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        std::hint::spin_loop();
    }
    link.say("still here").unwrap();
}

/// Clocks and limits that the caller has set go on in another program. They would end the
/// helper at a moment that the caller chooses.
#[test]
fn no_clock_of_the_caller_ends_the_helper() {
    let _starts = STARTS.write();
    for clock in [
        "signal.setitimer(signal.ITIMER_REAL, 0.5)",
        "signal.setitimer(signal.ITIMER_VIRTUAL, 0.5)",
        "signal.setitimer(signal.ITIMER_PROF, 0.5)",
        // As `ulimit -St 1`
        "resource.setrlimit(resource.RLIMIT_CPU, (1, resource.getrlimit(resource.RLIMIT_CPU)[1]))",
    ] {
        let (link, theirs) = Link::pair().unwrap();
        let mut command = std::process::Command::new("/usr/bin/python3");
        command.args([
            "-c",
            &format!(
                "import os, resource, signal, sys\n{clock}\n\
                 os.execv(sys.argv[1], sys.argv[1:])"
            ),
        ]);
        command.arg(std::env::current_exe().unwrap()).args([
            "--exact",
            "--ignored",
            "--test-threads=1",
            "helper::tests::attack::work_after_forgetting",
        ]);
        let mut child = command
            .env("PKEXEC_UID", "1000")
            .stdin(theirs)
            .spawn()
            .unwrap();
        drop(command);
        assert_eq!(link.hear().unwrap().text, "ready");
        let end = link.hear().map(|message| message.text);
        let status = child.wait().unwrap();
        assert_eq!(end.as_deref(), Some("still here"), "{clock}: {status}");
    }
}

/// Root itself refuses these, which this computer or its people may need.
#[test]
fn devices_that_people_need_here_are_refused() {
    fn input(made: &Made, description: &[u8]) -> String {
        let interface = made.interface(DEVICE, [3, 0, 0]);
        made.driver(&interface, "usbhid");
        let folder = format!("{interface}/0003:1209:0009.0001");
        made.write(&format!("{folder}/report_descriptor"), description);
        folder
    }
    type Change = fn(&Made);
    let cases: [(&str, Change); 4] = [
        ("a screen", |made| {
            let interface = made.interface(DEVICE, [0xff, 0, 0]);
            made.driver(&interface, "udl");
            made.write(&format!("{interface}/drm/card1/dev"), "226:1\n");
        }),
        // Its gamepad has the letters of a keyboard, and the kernel knows that.
        ("a gamepad with letters", |made| {
            let gamepad = [
                5, 1, 9, 5, 0xa1, 1, 5, 7, 0x19, 4, 0x29, 0x1d, 0x15, 0, 0x25, 1, 0x75, 1, 0x95,
                26, 0x81, 2, 0xc0,
            ];
            let folder = input(made, &gamepad);
            made.write(
                &format!("{folder}/input/input9/capabilities/key"),
                "7f07fc3ff0000\n",
            );
        }),
        ("a braille display", |made| {
            input(made, &[5, 0x41, 9, 1, 0xa1, 1, 0xc0]);
        }),
        ("the battery for a power failure", |made| {
            input(made, &[5, 0x84, 9, 4, 0xa1, 1, 0xc0]);
        }),
    ];
    let mut taken = vec![];
    for (name, change) in cases {
        let made = Made::new();
        made.device("1-1", "removable\n");
        change(&made);
        let fake = Fake::with(made);
        let wanted = fake.wanted();
        let result = look(&fake.world().made.0, wanted, Kinds::Every);
        if result.is_ok() {
            taken.push(name);
        }
    }
    assert!(taken.is_empty(), "root would take {taken:?}");
}

/// "Keep it here" at any moment, and the helper dies at any moment after that, also when it is
/// the user and gives back.
#[test]
fn no_moment_of_both_loses_the_device() {
    let mut lost = vec![];
    for cancelled in 1..=16 {
        for dies in cancelled..=23 {
            let fake = Fake::new();
            fake.world().cancelled_at_helper = cancelled;
            fake.world().helper_dies_at = dies;
            _ = fake.run(drop);
            let world = fake.world();
            if !world.is_well() {
                lost.push((cancelled, dies, world.count("take")));
            }
        }
    }
    assert!(lost.is_empty(), "{lost:?}");
}

/// vBlub ends while a slow device is taken. Then no clock may end the helper.
#[test]
fn a_slow_device_is_not_lost_with_vblub() {
    for seconds_for_each in [1, 4, 6, 10, 20] {
        lose_vblub_while_taking(seconds_for_each);
    }
}

fn lose_vblub_while_taking(seconds_for_each: u32) {
    let _starts = STARTS.read();
    let fake = Fake::new();
    let numbers = fake.wanted().arguments();
    let (link, theirs) = Link::pair().unwrap();
    let slow = Slow::new(&fake, seconds_for_each);
    let thread = thread::spawn(move || run(&slow, &Link::new(theirs), &numbers));
    // The file arrives, and the process that has it ends.
    let message = link.hear().unwrap();
    assert!(message.text.starts_with(TAKES) && message.file.is_some());
    link.say(TAKE_IT).unwrap();
    drop((message, link));
    _ = thread.join();
    let world = fake.world();
    assert!(world.is_well(), "nobody has it: {:?}", world.log);
}

/// Something changes at any call as root until the taking, and the helper dies at any call
/// after that. Nothing may be taken, whoever ends when.
#[test]
fn outside_no_change_before_the_taking_is_missed() {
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
    let mut missed = vec![];
    for change in [appears as Change, is_mounted] {
        // From the second look on, because the first one would see it as a part of the device.
        for at in 4..=11 {
            for dies in std::iter::once(0).chain(at..=20) {
                let fake = Fake::new();
                fake.world().change = Some((at, change));
                fake.world().helper_dies_at = dies;
                _ = fake.run(drop);
                let world = fake.world();
                if world.has_changed && (world.count("take") > 0 || !world.is_well()) {
                    missed.push((at, dies, world.count("take")));
                }
            }
        }
    }
    assert!(missed.is_empty(), "{missed:?}");
}

/// A caller answers before it is asked, or says something else, or nothing and goes.
#[test]
fn outside_strange_answers_lose_nothing() {
    let _starts = STARTS.read();
    for (words, goes_before) in [
        (&[TAKE_IT][..], true),
        (&[TAKE_IT, TAKE_IT], true),
        (&["", TAKE_IT], true),
        (&["take it now"], false),
        (&[GIVE_BACK, TAKE_IT], false),
        (&[], true),
    ] {
        let fake = Fake::new();
        let numbers = fake.wanted().arguments();
        let (link, theirs) = Link::pair().unwrap();
        let slow = Slow::new(&fake, 1);
        for word in words {
            _ = link.say(word);
        }
        let mut link = Some(link);
        if goes_before {
            link = None;
        }
        let thread = thread::spawn(move || run(&slow, &Link::new(theirs), &numbers));
        _ = thread.join();
        drop(link);
        let world = fake.world();
        assert!(world.is_well(), "{words:?}: {:?}", world.log);
        let is_asked_for = words.first() == Some(&TAKE_IT);
        assert!(is_asked_for || world.count("take") == 0, "{words:?}");
    }
}
