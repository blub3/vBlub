//! The sandbox of Linux: <https://docs.kernel.org/userspace-api/landlock.html>
//!
//! A rule belongs to a file or folder that exists, not to its name. So files that
//! get replaced need a rule for their whole folder; the manager gives them one of
//! their own, `run/`. For the network, it knows ports but no addresses. What it does
//! not watch at all is in [`calls`].

use crate::{Needs, Network, Protection, calls};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
    ptr,
};

const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
/// Moving to another folder, since version 2. Without it, or if only one of the two
/// folders has it, this always fails.
const REFER: u64 = 1 << 13;
/// Since version 3
const TRUNCATE: u64 = 1 << 14;
/// Since version 5
const IOCTL_DEV: u64 = 1 << 15;
/// The others that can be forbidden are never allowed: running programs, and creating
/// links, sockets and devices. Folders are only created and removed, and anything only
/// moved between them, in [`Needs::change_below`].
const FOR_FILES: u64 = WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;

/// Listening and connecting with TCP, since version 4
const BIND_TCP: u64 = 1;
const CONNECT_TCP: u64 = 1 << 1;
/// Signals to other processes and their sockets without a file, since version 6
const SCOPES: u64 = 0b11;

const RULE_PATH: libc::c_int = 1;
const RULE_PORT: libc::c_int = 2;
const GET_VERSION: libc::c_uint = 1;
/// Also counts for the threads that run already, since version 8
const ALL_THREADS: u32 = 1 << 3;

/// Where the libraries, drivers and settings of the system are. The drivers of
/// graphics cards look in many places. `/proc` is not here as a whole, because
/// it shows the memory of other processes.
const SYSTEM: &[&str] = &[
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/opt",
    "/etc",
    "/sys",
    "/run/systemd/resolve",
    "/nix/store",
    "/proc/self",
    "/proc/driver",
    "/proc/modules",
    "/proc/devices",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/proc/stat",
    "/proc/sys",
];
const DEVICES: &[&str] = &["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"];
const GRAPHICS: &[&str] = &[
    "/dev/dri",
    "/dev/nvidia0",
    "/dev/nvidiactl",
    "/dev/nvidia-modeset",
    "/dev/nvidia-uvm",
    "/dev/nvidia-uvm-tools",
    "/dev/nvidia-caps",
];

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Handled {
    files: u64,
    network: u64,
    scopes: u64,
}

#[repr(C, packed)]
struct PathRule {
    allowed: u64,
    parent: i32,
}

#[repr(C)]
struct PortRule {
    allowed: u64,
    port: u64,
}

/// What this version of Landlock can forbid. Asking for more is an error.
fn handled(version: u32) -> Handled {
    let files = match version {
        0 => 0,
        1 => 13,
        2 => 14,
        3 | 4 => 15,
        _ => 16,
    };
    Handled {
        files: (1 << files) - 1,
        network: if version >= 4 {
            BIND_TCP | CONNECT_TCP
        } else {
            0
        },
        scopes: if version >= 6 { SCOPES } else { 0 },
    }
}

/// How many bytes of [`Handled`] this version knows
fn length(version: u32) -> usize {
    match version {
        0..=3 => 8,
        4 | 5 => 16,
        _ => 24,
    }
}

fn check(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

fn version() -> io::Result<u32> {
    // SAFETY: with this flag, the kernel takes no rules and only returns a number.
    let version = check(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            ptr::null::<Handled>(),
            0usize,
            GET_VERSION,
        )
    })?;
    Ok(version as u32)
}

struct Rules {
    rules: OwnedFd,
    handled: Handled,
}

impl Rules {
    fn new(version: u32, network: &Network) -> io::Result<Self> {
        let mut handled = handled(version);
        if network.outside || network.this_computer {
            // It cannot tell this computer from others, so all ports can be reached.
            handled.network &= BIND_TCP;
        }
        // SAFETY: the kernel reads at most the length of the structure.
        let rules = check(unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const handled,
                length(version),
                0u32,
            )
        })?;
        // SAFETY: it is new, and nobody else has it.
        let rules = unsafe { OwnedFd::from_raw_fd(rules as i32) };
        Ok(Self { rules, handled })
    }

    /// Allows this for a file, or for a folder with everything in it. What is
    /// not there needs no rule.
    fn allow(&self, path: &Path, rights: u64) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.read(true).custom_flags(libc::O_PATH);
        let Ok(file) = options.open(path) else {
            return Ok(());
        };
        let is_folder = file.metadata()?.is_dir();
        self.allow_opened(
            &file,
            if is_folder {
                rights
            } else {
                rights & FOR_FILES
            },
        )
    }

    fn allow_opened(&self, file: &File, rights: u64) -> io::Result<()> {
        let rule = PathRule {
            allowed: rights & self.handled.files,
            parent: file.as_raw_fd(),
        };
        if { rule.allowed } == 0 {
            return Ok(());
        }
        self.add(RULE_PATH, (&raw const rule).cast())
    }

    fn allow_port(&self, port: u16, rights: u64) -> io::Result<()> {
        let rule = PortRule {
            allowed: rights & self.handled.network,
            port: port.into(),
        };
        if rule.allowed == 0 {
            return Ok(());
        }
        self.add(RULE_PORT, (&raw const rule).cast())
    }

    /// `rule` has to be a structure of this kind.
    fn add(&self, kind: libc::c_int, rule: *const libc::c_void) -> io::Result<()> {
        let rules = self.rules.as_raw_fd();
        // SAFETY: the callers give the structure that belongs to the kind.
        check(unsafe { libc::syscall(libc::SYS_landlock_add_rule, rules, kind, rule, 0u32) })?;
        Ok(())
    }

    /// Counts for this thread and for all that it starts later, and since version 8
    /// for all others, too.
    fn apply(self, version: u32) -> io::Result<()> {
        // SAFETY: takes only numbers. Without it, the kernel refuses the next.
        check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
        // SAFETY: takes only numbers.
        check(unsafe {
            libc::syscall(
                libc::SYS_landlock_restrict_self,
                self.rules.as_raw_fd(),
                if version >= 8 { ALL_THREADS } else { 0 },
            )
        })?;
        Ok(())
    }
}

/// The folder of a file that gets replaced
fn folder_of(path: &Path) -> &Path {
    let folder = path.parent().filter(|path| !path.as_os_str().is_empty());
    folder.unwrap_or(".".as_ref())
}

/// Changing a folder without being able to move something in it would be of no use.
fn has_moving(version: u32) -> bool {
    version >= 2
}

pub fn can_change_below() -> Result<(), String> {
    match version() {
        Ok(version) if has_moving(version) => Ok(()),
        Ok(_) => Err("this Linux is older than 5.19 and cannot allow it for one folder".into()),
        Err(error) => Err(missing(&error)),
    }
}

fn restrict(needs: &Needs, version: u32) -> io::Result<()> {
    let rules = Rules::new(version, &needs.network)?;
    const READ: u64 = READ_FILE | READ_DIR;
    const CHANGE: u64 = READ_FILE | WRITE_FILE | TRUNCATE;
    const CREATE: u64 = CHANGE | READ_DIR | MAKE_REG | REMOVE_FILE;
    const CHANGE_BELOW: u64 = CREATE | MAKE_DIR | REMOVE_DIR | REFER;
    const DEVICE: u64 = READ | WRITE_FILE | IOCTL_DEV;
    for path in SYSTEM {
        rules.allow(path.as_ref(), READ)?;
    }
    let mut devices = DEVICES.to_vec();
    if needs.graphics {
        devices.extend(GRAPHICS);
    }
    for path in devices {
        rules.allow(path.as_ref(), DEVICE)?;
    }
    for path in [&needs.read, &needs.read_below, &needs.libraries]
        .into_iter()
        .flatten()
    {
        rules.allow(path, READ)?;
    }
    for path in &needs.change {
        rules.allow(path, CHANGE)?;
    }
    for path in &needs.replace {
        rules.allow(folder_of(path), CREATE)?;
    }
    for path in &needs.create_in {
        rules.allow(path, CREATE)?;
    }
    for path in &needs.change_below {
        let rights = if has_moving(version) {
            CHANGE_BELOW
        } else {
            READ
        };
        rules.allow(path, rights)?;
    }
    let network = &needs.network;
    for port in &network.listen {
        rules.allow_port(*port, BIND_TCP | CONNECT_TCP)?;
    }
    for port in &network.reach {
        rules.allow_port(*port, CONNECT_TCP)?;
    }
    if network.this_computer {
        // Any free one. The other machines find its number in the folder where they
        // meet.
        rules.allow_port(0, BIND_TCP)?;
    }
    rules.apply(version)
}

/// Folders where files get replaced and where something else is, too. That can be
/// read and changed as well.
fn shared_folders(needs: &Needs) -> BTreeSet<PathBuf> {
    let known: BTreeSet<_> = needs.replace.iter().chain(&needs.create_in).collect();
    let is_shared = |folder: &Path| {
        let Ok(items) = fs::read_dir(folder) else {
            // If it is there, nobody knows what is in it.
            return folder.exists();
        };
        let name = |item: io::Result<fs::DirEntry>| Some(item.ok()?.file_name());
        items
            .map(name)
            .any(|name| name.is_none_or(|name| !known.contains(&in_folder(folder, name.as_ref()))))
    };
    let folders: BTreeSet<_> = needs.replace.iter().map(|path| folder_of(path)).collect();
    let shared = folders.into_iter().filter(|folder| is_shared(folder));
    shared.map(Path::to_path_buf).collect()
}

/// The path of a file as it is in [`Needs`]
fn in_folder(folder: &Path, name: &Path) -> PathBuf {
    if folder == Path::new(".") {
        name.into()
    } else {
        folder.join(name)
    }
}

/// How many threads run in this process
fn threads() -> usize {
    fs::read_dir("/proc/self/task").map_or(1, Iterator::count)
}

/// What is still possible although no machine needs it. The filter for the calls
/// closes much of what older versions leave open.
fn gaps(
    needs: &Needs,
    version: u32,
    shared: &BTreeSet<PathBuf>,
    has_threads: bool,
    without_filter: Option<io::Error>,
) -> Vec<String> {
    let network = &needs.network;
    let mut gaps = Vec::new();
    for folder in shared {
        gaps.push(format!(
            "all files in {} can be read and changed",
            folder.display()
        ));
    }
    if network.outside || network.this_computer {
        gaps.push("programs on this computer can be reached through the network".into());
    } else if !network.listen.is_empty() || !network.reach.is_empty() {
        gaps.push(if version < 4 {
            "this Linux cannot close single ports".into()
        } else {
            "the allowed ports can be reached on other computers, too".into()
        });
    }
    if !network.listen.is_empty() || network.this_computer {
        // Landlock is only asked for a port that somebody chose.
        gaps.push("it can wait for connections at any free port".into());
    }
    if version < 3 {
        gaps.push("this Linux cannot protect files from being emptied".into());
    }
    if version < 8 && has_threads {
        gaps.push("this Linux cannot limit the threads that ran before".into());
    }
    if let Some(error) = without_filter {
        gaps.push(format!(
            "other programs of the user can be reached and ended, because this Linux takes no \
             filter for its calls: {error}"
        ));
    }
    gaps
}

/// Why there is no Landlock
fn missing(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(libc::ENOSYS) => "this Linux is older than 5.13, without Landlock".into(),
        Some(libc::EOPNOTSUPP) => "Landlock is switched off in this Linux".into(),
        _ => format!("Landlock: {error}"),
    }
}

pub fn enter(needs: &Needs) -> Protection {
    let version = match version() {
        Ok(version) => version,
        Err(error) => return Protection::None(missing(&error)),
    };
    // Both are not possible inside any more.
    let has_threads = threads() > 1;
    let shared = shared_folders(needs);
    if let Err(error) = restrict(needs, version) {
        return Protection::None(format!("Landlock {version}: {error}"));
    }
    let filter = calls::enter(needs);
    let gaps = gaps(needs, version, &shared, has_threads, filter.err());
    if gaps.is_empty() {
        Protection::Full
    } else {
        Protection::Part(gaps.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, process::Command};

    const FOLDER: &str = "VBLUB_OLD_LANDLOCK";

    /// Not a test, but the process for the one below: there is no way out again.
    #[test]
    fn on_an_older_kernel() {
        let Some(folder) = env::var_os(FOLDER).map(PathBuf::from) else {
            return;
        };
        let needs = Needs {
            change_below: vec![folder.clone()],
            ..Needs::default()
        };
        restrict(&needs, 1).unwrap();
        assert_eq!(fs::read(folder.join("file")).unwrap(), b"file");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::write(folder.join("file"), "").unwrap_err();
        fs::write(folder.join("new"), "").unwrap_err();
        fs::create_dir(folder.join("new")).unwrap_err();
        fs::rename(folder.join("file"), folder.join("new")).unwrap_err();
        fs::remove_file(folder.join("file")).unwrap_err();
    }

    #[test]
    fn older_kernels_only_let_a_folder_be_read() {
        assert!(!has_moving(1) && has_moving(2));
        if version().is_err() {
            return;
        }
        let folder = env::temp_dir().join(format!("vblub-landlock-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file"), "file").unwrap();
        let name = "landlock::tests::on_an_older_kernel";
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(FOLDER, &folder)
            .output()
            .unwrap();
        fs::remove_dir_all(&folder).unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{errors}");
    }

    #[test]
    fn older_kernels_are_not_asked_for_more() {
        assert_eq!(size_of::<PathRule>(), 12);
        assert_eq!(size_of::<Handled>(), length(6));
        let known = |version| {
            let Handled {
                files,
                network,
                scopes,
            } = handled(version);
            (files, network, scopes)
        };
        assert_eq!(known(1), (0x1fff, 0, 0));
        assert_eq!(known(3), (0x7fff, 0, 0));
        assert_eq!(known(4), (0x7fff, 3, 0));
        assert_eq!(known(6), (0xffff, 3, 3));
    }
}
