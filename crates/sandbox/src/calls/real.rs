//! The filter alone against real programs of the same user, as on a Linux whose
//! Landlock does not watch signals yet

use super::*;
use std::{
    collections::BTreeMap,
    env,
    io::{Read, Write},
    mem,
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    ptr, thread,
};

const FILTER: &str = "VBLUB_REAL_FILTER";
const VICTIMS: &str = "VBLUB_REAL_VICTIMS";

fn check(result: impl Into<c_long>) -> io::Result<()> {
    if result.into() < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Another program of the user, in a group of its own
struct Victim(Child);

/// What the attacks change
#[derive(Debug, PartialEq, Eq)]
struct State {
    is_alive: bool,
    nice: c_int,
    cores: c_int,
    policy: c_int,
    drives: c_long,
}

impl Victim {
    fn new() -> Self {
        let mut command = Command::new("cat");
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        Self(command.process_group(0).spawn().unwrap())
    }

    /// Whether it still answers. A signal from before would come first.
    fn is_alive(&mut self) -> bool {
        let (input, output) = (&mut self.0.stdin, &mut self.0.stdout);
        input.as_mut().unwrap().write_all(b"?").is_ok()
            && output.as_mut().unwrap().read_exact(&mut [0]).is_ok()
    }

    fn state(&mut self) -> State {
        let is_alive = self.is_alive();
        let id = self.0.id();
        // SAFETY: the calls only fill `cores`, which may be zero.
        unsafe {
            let mut cores: libc::cpu_set_t = mem::zeroed();
            libc::sched_getaffinity(id as c_int, size_of_val(&cores), &raw mut cores);
            State {
                is_alive,
                nice: libc::getpriority(libc::PRIO_PROCESS, id),
                cores: libc::CPU_COUNT(&cores),
                policy: libc::sched_getscheduler(id as c_int),
                drives: libc::syscall(libc::SYS_ioprio_get, 1, id),
            }
        }
    }
}

impl Drop for Victim {
    fn drop(&mut self) {
        _ = self.0.kill();
        _ = self.0.wait();
    }
}

/// The ways to a signal of a file, by how they say who gets it
const SIGNALS: [&str; 4] = ["F_SETOWN", "F_SETOWN_EX", "FIOSETOWN", "SIOCSPGRP"];
const OTHERS: [&str; 9] = [
    "setpriority",
    "setpriority of a group",
    "sched_setaffinity",
    "sched_setscheduler",
    "sched_setparam",
    "sched_setattr",
    "ioprio_set",
    "migrate_pages",
    "move_pages",
];
/// They only succeed, because the programs here need neither.
const INVISIBLE: [&str; 3] = ["sched_setparam", "migrate_pages", "move_pages"];

/// Lets the end of a connection send the signal that nobody can refuse. Goes on
/// after each error, because half of it can be enough.
fn signal(way: &str, victim: c_int, [one, other]: &[UnixStream; 2]) -> io::Result<()> {
    let file = one.as_raw_fd();
    // A process, not a thread or a group
    let owner = [1, victim];
    // SAFETY: the structures live until the calls return.
    let results = unsafe {
        [
            check(match way {
                "F_SETOWN" => libc::fcntl(file, libc::F_SETOWN, victim),
                "F_SETOWN_EX" => libc::fcntl(file, F_SETOWN_EX, owner.as_ptr()),
                "FIOSETOWN" => libc::ioctl(file, FIOSETOWN, &raw const victim),
                "SIOCSPGRP" => libc::ioctl(file, SIOCSPGRP, &raw const victim),
                _ => panic!("{way}"),
            }),
            check(libc::fcntl(file, F_SETSIG, libc::SIGKILL)),
            check(libc::fcntl(file, libc::F_SETFL, libc::O_ASYNC)),
        ]
    };
    (&mut &*other).write_all(b"now").unwrap();
    results.into_iter().collect()
}

/// `process`: 0 for the thread that calls
fn slow_down(way: &str, process: c_int) -> io::Result<()> {
    let none = libc::sched_param { sched_priority: 0 };
    let node = [1_u64];
    // As `struct sched_attr`: its size and kind (only when nobody else wants to work), and in the lower half of the third
    // number how nice it is
    let kind = u64::from(libc::SCHED_IDLE as u32) << 32;
    let attributes = [48 | kind, 0, 19, 0, 0, 0];
    // SAFETY: the structures live until the calls return.
    unsafe {
        let mut first: libc::cpu_set_t = mem::zeroed();
        libc::CPU_SET(0, &mut first);
        let all = size_of_val(&first);
        check(match way {
            "setpriority" => libc::setpriority(libc::PRIO_PROCESS, process as u32, 19) as c_long,
            "setpriority of a group" => {
                libc::setpriority(libc::PRIO_PGRP, process as u32, 19) as c_long
            }
            "sched_setaffinity" => {
                libc::sched_setaffinity(process, all, &raw const first) as c_long
            }
            "sched_setscheduler" => {
                libc::sched_setscheduler(process, libc::SCHED_BATCH, &raw const none) as c_long
            }
            "sched_setparam" => libc::sched_setparam(process, &raw const none) as c_long,
            "sched_setattr" => {
                libc::syscall(libc::SYS_sched_setattr, process, attributes.as_ptr(), 0)
            }
            // Only when no other program needs the drive
            "ioprio_set" => libc::syscall(libc::SYS_ioprio_set, 1, process, 3 << 13),
            "migrate_pages" => {
                let node = node.as_ptr();
                libc::syscall(libc::SYS_migrate_pages, process, 64, node, node)
            }
            "move_pages" => {
                let none = ptr::null::<c_int>();
                libc::syscall(libc::SYS_move_pages, process, 0, none, none, none, 0)
            }
            _ => panic!("{way}"),
        })
    }
}

/// Not a test, but the process that attacks
#[test]
fn attacker() {
    let Ok(victims) = env::var(VICTIMS) else {
        return;
    };
    let mut victims = victims.split(' ').map(|id| id.parse().unwrap());
    // They have to be there already: inside, there is none for this machine.
    let pairs = SIGNALS.map(|_| <[UnixStream; 2]>::from(UnixStream::pair().unwrap()));
    if env::var(FILTER).unwrap() == "filter" {
        // SAFETY: takes only numbers.
        check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }).unwrap();
        enter(&Needs::default()).unwrap();
    }
    let mut results = Vec::new();
    for (way, pair) in SIGNALS.iter().zip(&pairs) {
        results.push((way.to_string(), signal(way, victims.next().unwrap(), pair)));
    }
    for way in OTHERS {
        let result = slow_down(way, victims.next().unwrap());
        results.push((way.to_string(), result));
    }
    // The thread itself, also by the number of the process. In its group are
    // others: the program that started it, and all other machines.
    for way in OTHERS.iter().filter(|way| !way.ends_with("group")) {
        let own = process::id() as c_int;
        let result = slow_down(way, 0).and_then(|()| slow_down(way, own));
        results.push((format!("{way} for itself"), result));
    }
    // Nobody can tell the number of an own thread from that of another program.
    // SAFETY: takes nothing.
    let other = thread::spawn(|| slow_down("setpriority", unsafe { libc::gettid() }));
    results.push(("setpriority by thread".into(), other.join().unwrap()));
    for (way, result) in results {
        let text = result.map_or_else(|error| error.to_string(), |()| "possible".into());
        println!("RESULT {way}: {text}");
    }
}

/// What the attacker says, and what became of each of the others
fn attack(filter: &str) -> (BTreeMap<String, String>, BTreeMap<&'static str, State>) {
    let ways = SIGNALS.into_iter().chain(OTHERS);
    let mut victims: Vec<_> = ways.map(|way| (way, Victim::new())).collect();
    let ids: Vec<_> = victims
        .iter()
        .map(|(_, one)| one.0.id().to_string())
        .collect();
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "calls::real::attacker", "--nocapture"])
        .env(VICTIMS, ids.join(" "))
        .env(FILTER, filter)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}\n{errors}");
    let lines = text.lines().filter_map(|line| line.split_once("RESULT "));
    let results = lines.map(|(_, line)| {
        let (way, result) = line.split_once(": ").unwrap();
        (way.into(), result.into())
    });
    let results = results.collect();
    let states = victims.iter_mut().map(|(way, one)| (*way, one.state()));
    (results, states.collect())
}

#[test]
fn others_stay_as_they_are() {
    let usual = Victim::new().state();
    assert!(usual.is_alive);
    let (results, states) = attack("nothing");
    println!("{results:#?}");
    for (way, result) in &results {
        assert_eq!(result, "possible", "{way}, without the filter");
    }
    // Some start these tests in a way that leaves nothing to take away.
    let is_visible = usual.nice < 19 && usual.cores > 1 && usual.policy == libc::SCHED_OTHER;
    for (way, state) in &states {
        assert_eq!(state.is_alive, !SIGNALS.contains(way), "{way}");
        if is_visible {
            assert_eq!(*state == usual, INVISIBLE.contains(way), "{way}: {state:?}");
        }
    }
    let (results, states) = attack("filter");
    println!("{results:#?}");
    let mut wrong = Vec::new();
    for (way, result) in results {
        let is_possible = result == "possible";
        if is_possible != way.ends_with("for itself") {
            wrong.push(format!("{way}: {result}"));
        }
    }
    for (way, state) in states {
        if state != usual {
            wrong.push(format!("{way}: {state:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
