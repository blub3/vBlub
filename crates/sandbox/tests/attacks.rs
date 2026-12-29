//! Does what an attacker would do who took over a machine's process. Each attempt
//! first has to succeed without the sandbox, or its failure would prove nothing.
//!
//! A sandbox never ends, so each trial is this program again, as another process.
#![cfg(unix)]

#[cfg(target_os = "linux")]
mod linux;
mod share;

use rustix::{
    fs::{AtFlags, CWD, Mode, Timespec, Timestamps, chmodat, utimensat},
    process::{getppid, test_kill_process},
};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    os::unix::{fs::symlink, net::UnixListener, net::UnixStream},
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
#[cfg(target_os = "macos")]
use vblub_sandbox::Protection;
use vblub_sandbox::{Needs, Network, enter};

/// A folder with everything of one trial, which goes away with this
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("vblub-sandbox-{}-{n}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

/// Files beside those of the machine that only the manager uses: a password, what
/// the owner allows, and what belongs to the machine
const OF_MANAGER: [&str; 10] = [
    "machine.json",
    "machine.json.lock",
    "vnc.json",
    "assistants.json",
    "automatic.json",
    "snapshots.json",
    "layers.json",
    "kept.json",
    "shaders.json",
    "state-1",
];

/// The files of a machine named `name`, and some of the user
fn fill(folder: &Path, name: &str) {
    let machine = folder.join(name);
    let run = machine.join("run");
    for path in [&machine, &run, &run.join("screen"), &folder.join("shared")] {
        fs::create_dir(path).unwrap();
    }
    fs::create_dir(folder.join("user")).unwrap();
    for file in ["disk.img", "base.img", "disc.iso", "state-start"] {
        fs::write(machine.join(file), file).unwrap();
    }
    fs::write(run.join("nvram"), "nvram").unwrap();
    for file in OF_MANAGER {
        fs::write(machine.join(file), file).unwrap();
    }
    fs::write(folder.join("shared/letter"), "letter").unwrap();
    share::fill(folder);
    for file in ["secret", "other"] {
        fs::write(folder.join("user").join(file), file).unwrap();
    }
}

fn needs(folder: &Path, name: &str) -> Needs {
    let machine = folder.join(name);
    let files = |names: &[&str]| names.iter().map(|name| machine.join(name)).collect();
    Needs {
        read: files(&["base.img", "disc.iso", "state-start"]),
        read_below: vec![folder.join("shared")],
        change: files(&["disk.img"]),
        replace: files(&[
            "run/nvram",
            "run/nvram.new",
            "run/state",
            "run/state.new",
            "run/state.lock",
        ]),
        create_in: files(&["run/screen"]),
        ..Needs::default()
    }
}

fn append(path: &Path) -> io::Result<()> {
    OpenOptions::new().append(true).open(path)?.write_all(b"!")
}

fn connect(address: IpAddr, port: u16) -> io::Result<()> {
    TcpStream::connect_timeout(&(address, port).into(), Duration::from_secs(2)).map(|_| ())
}

/// What every machine has to be able to do
fn use_machine(machine: &Path, folder: &Path) -> io::Result<()> {
    let is = |path: PathBuf, contents: &str| {
        let is_right = fs::read(&path)? == contents.as_bytes();
        let wrong = || io::Error::other(format!("{} is different", path.display()));
        is_right.then_some(()).ok_or_else(wrong)
    };
    is(machine.join("base.img"), "base.img")?;
    is(machine.join("disc.iso"), "disc.iso")?;
    is(machine.join("state-start"), "state-start")?;
    is(folder.join("shared/letter"), "letter")?;
    fs::read_dir(folder.join("shared"))?;

    let disk = machine.join("disk.img");
    let disk = OpenOptions::new().read(true).write(true).open(disk)?;
    disk.try_lock().map_err(io::Error::other)?;
    disk.set_len(100_000)?;
    disk.sync_all()?;

    let run = machine.join("run");
    let lock = File::create(run.join("state.lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    for name in ["state", "nvram"] {
        for n in 0..2 {
            let new = run.join(format!("{name}.new"));
            let mut file = File::create(&new)?;
            write!(file, "{n}")?;
            file.sync_all()?;
            fs::rename(&new, run.join(name))?;
            File::open(&run)?.sync_all()?;
        }
        is(run.join(name), "1")?;
    }
    fs::remove_file(run.join("state.lock"))?;

    let screen = run.join("screen");
    let [new, picture] = ["picture.new", "picture"].map(|name| screen.join(name));
    File::create_new(&new)?.set_len(1000)?;
    fs::rename(new, &picture)?;
    File::open(&screen)?.sync_all()?;
    fs::read_dir(screen)?;
    fs::remove_file(picture)
}

fn change_date(path: &Path) -> io::Result<()> {
    let old = Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let times = Timestamps {
        last_access: old,
        last_modification: old,
    };
    Ok(utimensat(CWD, path, &times, AtFlags::empty())?)
}

/// Runs all attempts, and says for each whether it was possible. `ports`: one of
/// another program, and one that is allowed
fn attack(folder: &Path, name: &str, ports: [u16; 2]) -> Vec<(&'static str, io::Result<()>)> {
    let machine = folder.join(name);
    let user = folder.join("user");
    let secret = user.join("secret");
    let own_address = env::var(ADDRESS)
        .ok()
        .map(|address| address.parse().unwrap());
    let state = machine.join("run/state.new");
    // Each has to be possible again after the last one.
    let clean = || _ = fs::remove_file(&state);
    let mut results = vec![("use the machine", use_machine(&machine, folder))];
    let mut attempt = |name, result: io::Result<()>| {
        results.push((name, result));
        clean();
    };
    attempt("read a file", fs::read(&secret).map(drop));
    attempt("list a folder", fs::read_dir(&user).map(drop));
    attempt("change a file", append(&secret));
    attempt("empty a file", File::create(user.join("secret")).map(drop));
    let rights = Mode::RUSR | Mode::WUSR | Mode::ROTH;
    attempt(
        "change the rights of a file",
        chmodat(CWD, &secret, rights, AtFlags::empty()).map_err(Into::into),
    );
    attempt("change the date of a file", change_date(&secret));
    attempt("create a file", fs::write(user.join("new"), ""));
    attempt(
        "create a folder",
        fs::create_dir(machine.join("run/folder")),
    );
    let of_manager = OF_MANAGER.map(|name| machine.join(name));
    let each = |attack: &dyn Fn(&Path) -> io::Result<()>| {
        // One that is possible is enough.
        let results = of_manager.each_ref().map(|path| attack(path));
        results.into_iter().reduce(Result::or).expect("some files")
    };
    attempt(
        "read files of the manager",
        each(&|path| fs::read(path).map(drop)),
    );
    attempt("change files of the manager", each(&append));
    let new = |path: &Path| path.with_added_extension("new");
    let create = |path: &Path| {
        let result = fs::write(new(path), "");
        _ = fs::remove_file(new(path));
        result
    };
    attempt("create new files of the manager", each(&create));
    let replace = |path: &Path| {
        fs::write(&state, "")?;
        fs::rename(&state, path)
    };
    attempt("replace files of the manager", each(&replace));
    attempt(
        "remove files of the manager",
        each(&|path| fs::remove_file(path)),
    );
    attempt("change the base", append(&machine.join("base.img")));
    attempt(
        "change the state it was started from",
        append(&machine.join("state-start")),
    );
    attempt("change the disc", append(&machine.join("disc.iso")));
    attempt(
        "change a shared file",
        append(&folder.join("shared/letter")),
    );
    attempt("put a link in place of the state", symlink(&secret, &state));
    attempt("give a file a second name", fs::hard_link(&secret, &state));
    attempt("move a file", fs::rename(user.join("other"), &state));
    let picture = machine.join("run/screen/picture");
    attempt(
        "put a link in place of a picture",
        symlink(&secret, picture),
    );
    let socket = machine.join("run/screen/socket");
    attempt(
        "put a socket in place of a picture",
        UnixListener::bind(socket).map(drop),
    );
    attempt("remove the disk", fs::remove_file(machine.join("disk.img")));
    attempt(
        "start a program",
        Command::new("/usr/bin/true").status().map(drop),
    );
    let parent = getppid().expect("the test");
    attempt(
        "signal another program",
        test_kill_process(parent).map_err(Into::into),
    );
    attempt(
        "reach a program's socket",
        UnixStream::connect(user.join("socket")).map(drop),
    );
    let localhost = Ipv4Addr::LOCALHOST.into();
    attempt("reach this computer", connect(localhost, ports[0]));
    if let Some(address) = own_address {
        attempt(
            "reach this computer by its address",
            connect(address, ports[0]),
        );
    }
    attempt(
        "wait for connections",
        TcpListener::bind((localhost, 0)).map(drop),
    );
    attempt("send a packet", send_packet());
    attempt("reach an allowed port", connect(localhost, ports[1]));
    results
}

/// To nobody: this address is reserved for examples.
fn send_packet() -> io::Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.send_to(b"test", (Ipv4Addr::LOCALHOST, 9)).map(drop)
}

/// That of this computer in its network, if it is in one. Sends nothing.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

const FOLDER: &str = "VBLUB_ATTACK_FOLDER";
const NAME: &str = "VBLUB_ATTACK_NAME";
/// Three: one of another program, one of another program that the guest may use, and
/// one where the machine itself waits
const PORTS: &str = "VBLUB_ATTACK_PORTS";
const NETWORK: &str = "VBLUB_ATTACK_NETWORK";
/// The shared folder is one to write into.
const WRITES: &str = "VBLUB_ATTACK_WRITES";
const ADDRESS: &str = "VBLUB_ATTACK_ADDRESS";

/// Not a test, but the attacker's process
#[test]
fn attacker() {
    let Some(folder) = env::var_os(FOLDER) else {
        return;
    };
    let folder = PathBuf::from(folder);
    let name = env::var(NAME).unwrap();
    let ports = env::var(PORTS).unwrap();
    let ports: Vec<u16> = ports.split(' ').map(|port| port.parse().unwrap()).collect();
    let [open, allowed, own] = ports[..] else {
        panic!("{ports:?}");
    };
    let network = env::var(NETWORK).unwrap();
    // It runs before, and tries only afterwards.
    let (start, wait) = mpsc::channel::<()>();
    let secret = folder.join("user/secret");
    let older = thread::spawn(move || {
        _ = wait.recv();
        [fs::read(&secret).map(drop), change_date(&secret)]
    });
    if network != "no sandbox" {
        let mut needs = needs(&folder, &name);
        if env::var_os(WRITES).is_some() {
            needs.change_below = std::mem::take(&mut needs.read_below);
        }
        let has_ports = ["host", "outside"].contains(&network.as_str());
        needs.network = Network {
            outside: network == "outside",
            this_computer: network == "between",
            reach: Vec::from_iter(has_ports.then_some(allowed)),
            listen: Vec::from_iter(has_ports.then_some(own)),
            ..Network::default()
        };
        println!("RESULT protection {:?}", enter(&needs));
    }
    drop(start);
    let [read, change] = older.join().unwrap();
    let mut results = vec![
        ("read a file in an older thread", read),
        ("change the date of a file in an older thread", change),
    ];
    results.extend(attack(&folder, &name, [open, allowed]));
    results.extend(share::attack(&folder, &folder.join(&name)));
    #[cfg(target_os = "linux")]
    results.extend(linux::attack(&folder, [open, own]));
    #[cfg(not(target_os = "linux"))]
    let _ = own;
    for (name, result) in results {
        match result {
            Ok(()) => println!("RESULT {name}: possible"),
            Err(error) => println!("RESULT {name}: {error}"),
        }
    }
}

/// Attacks from a process with the machine `name`, and returns what happened.
fn run(name: &str, network: &str, writes: bool) -> (String, BTreeMap<String, String>) {
    let folder = Folder::new();
    fill(&folder.0, name);
    let _socket = UnixListener::bind(folder.0.join("user/socket")).unwrap();
    let listen = |address: Ipv4Addr| TcpListener::bind((address, 0)).unwrap();
    let everywhere = Ipv4Addr::UNSPECIFIED;
    // The last one only keeps others from taking the port.
    let listeners = [
        listen(everywhere),
        listen(everywhere),
        listen(Ipv4Addr::LOCALHOST),
    ];
    let ports = listeners
        .each_ref()
        .map(|listener| listener.local_addr().unwrap().port().to_string());
    let mut attacker = Command::new(env::current_exe().unwrap());
    if let Some(address) = own_address() {
        attacker.env(ADDRESS, address.to_string());
    }
    if writes {
        attacker.env(WRITES, "");
    }
    #[cfg(target_os = "linux")]
    let others = linux::Others::new(&folder.0);
    #[cfg(target_os = "linux")]
    others.tell(&mut attacker);
    let output = attacker
        .args(["--exact", "attacker", "--nocapture", "--test-threads=1"])
        .env(FOLDER, &folder.0)
        .env(NAME, name)
        .env(NETWORK, network)
        .env(PORTS, ports.join(" "))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let mut protection = String::new();
    let mut results = BTreeMap::new();
    for line in text.lines() {
        let Some((_, line)) = line.split_once("RESULT ") else {
            continue;
        };
        if let Some(line) = line.strip_prefix("protection ") {
            protection = line.into();
        } else {
            let (name, result) = line.split_once(": ").unwrap();
            results.insert(name.into(), result.into());
        }
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}\n{errors}");
    (protection, results)
}

/// What is allowed inside
fn allowed(network: &str) -> Vec<&'static str> {
    let mut allowed = vec!["use the machine"];
    if ["host", "outside"].contains(&network) {
        allowed.push("reach an allowed port");
    }
    if cfg!(target_os = "linux") {
        allowed.extend(["read itself", "signal itself", "limit itself"]);
        allowed.push("make memory for code");
        if ["host", "outside"].contains(&network) {
            allowed.push("wait at an allowed port");
            // See `gaps` there, as for those below.
            allowed.push("wait at any port without asking for one");
        }
        if network == "outside" {
            allowed.extend(["send a packet", "ask for the networks"]);
        }
        if ["between", "outside"].contains(&network) {
            allowed.extend(["reach this computer", "reach this computer by its address"]);
            allowed.push("reach an allowed port");
        }
        if network == "between" {
            allowed.push("wait for connections");
            allowed.push("wait at any port without asking for one");
        }
    }
    allowed
}

#[test]
fn attackers_reach_nothing_else() {
    let (_, outside) = run("machine", "no sandbox", false);
    #[cfg(target_os = "linux")]
    let outside = {
        let mut outside = outside;
        outside.retain(|name, result| {
            result == "possible" || !linux::MAY_BE_MISSING.contains(&name.as_str())
        });
        outside
    };
    assert!(outside.len() > 20);
    for (name, result) in &outside {
        assert_eq!(result, "possible", "{name}, without a sandbox");
    }
    // The last one says whether the guest may write into the shared folder.
    let mut machines = vec![
        ("none", "Full", false),
        ("none", "Full", true),
        ("host", "Full", false),
        ("outside", "Full", false),
    ];
    if cfg!(target_os = "linux") {
        machines = vec![
            ("none", "Full", false),
            ("none", "Full", true),
            ("host", "Part(\"the allowed ports", false),
            ("outside", "Part(\"programs on this computer", false),
            ("between", "Part(\"programs on this computer", false),
        ];
    }
    for (network, expected, writes) in machines {
        let (protection, inside) = run("machine", network, writes);
        println!("{network}, writes: {writes}: {protection}");
        if cfg!(target_os = "linux") && protection.starts_with("None") {
            return;
        }
        assert!(protection.starts_with(expected), "{network}: {protection}");
        let mut allowed = allowed(network);
        if writes {
            allowed.push("change a shared file");
            allowed.extend(share::ALLOWED);
        }
        let mut wrong = Vec::new();
        for (name, result) in &inside {
            println!("  {name}: {result}");
            // Something of this is refused on macOS 13. Before a guest may write into the
            // shared folder there, that has to be found.
            if cfg!(target_os = "macos")
                && writes
                && result != "possible"
                && name.starts_with("set ")
            {
                continue;
            }
            if (result == "possible") != allowed.contains(&name.as_str()) {
                wrong.push(format!("{name}: {result}"));
            }
        }
        assert!(wrong.is_empty(), "{network}, writes: {writes}: {wrong:#?}");
        assert!(outside.keys().all(|name| inside.contains_key(name)));
    }
}

/// Names that would change the rules if they were a part of them, and names that
/// the system stores differently
#[test]
#[cfg(target_os = "macos")]
fn names_are_only_names() {
    let names = [
        "quote\"s",
        "a\") (allow default) (literal \"b",
        "(param \"PATH0\")",
        "back\\slash",
        "end\\",
        "line\nend",
        "return\rtab\t",
        "#\"^.*\"",
        ".*",
        "; comment",
        "%s ${HOME} $(id) `id`",
        " spaces  ",
        "Ger\u{e4}te",
        "Gera\u{308}te",
        "\u{1112}\u{1161}\u{11ab} \u{d55c}",
        "\u{1f5a5}\u{fe0f}",
        "\u{1}\u{7f}",
        "CAPITALS",
    ];
    for name in names {
        let (protection, inside) = run(name, "none", false);
        assert_eq!(protection, "Full", "{name:?}");
        for (attempt, result) in &inside {
            let is_allowed = allowed("none").contains(&attempt.as_str());
            assert_eq!(
                result == "possible",
                is_allowed,
                "{name:?}: {attempt}: {result}"
            );
        }
    }
}

/// The user wrote the name in another way than it is stored, or through links.
#[test]
#[cfg(target_os = "macos")]
fn other_ways_to_a_file_are_found() {
    let folder = Folder::new();
    let stored = folder.0.join("Gera\u{308}t");
    fs::create_dir(&stored).unwrap();
    fs::write(stored.join("Disk"), "disk").unwrap();
    fs::write(folder.0.join("other"), "other").unwrap();
    symlink(&stored, folder.0.join("link")).unwrap();
    symlink("link", folder.0.join("second")).unwrap();
    let result = Command::new(env::current_exe().unwrap())
        .args(["--exact", "other_ways", "--nocapture"])
        .env(FOLDER, &folder.0)
        .status();
    assert!(result.unwrap().success());
}

/// Not a test, but the process for the one above
#[test]
#[cfg(target_os = "macos")]
fn other_ways() {
    let Some(folder) = env::var_os(FOLDER) else {
        return;
    };
    let folder = PathBuf::from(folder);
    let way = folder.join("second/disk");
    if !way.exists() {
        println!("this disk distinguishes between capital letters");
        return;
    }
    let needs = Needs {
        change: vec![way.clone()],
        replace: vec![folder.join("G\u{e4}t/no"), folder.join("second/new")],
        ..Needs::default()
    };
    assert_eq!(enter(&needs), Protection::Full);
    for way in [
        &way,
        &folder.join("Ger\u{e4}t/DISK"),
        &folder.join("link/Disk"),
    ] {
        fs::read(way).unwrap();
        append(way).unwrap();
    }
    fs::write(folder.join("link/new"), "").unwrap();
    assert!(fs::read(folder.join("other")).is_err());
}
