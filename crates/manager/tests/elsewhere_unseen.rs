//! Until the person has accepted a machine, whoever lists or shows it looks at nothing that
//! its settings, its snapshots or links in its folder name. On Windows, a look at a path on
//! another computer is enough to tell that computer who the person is.
//!
//! On Linux and macOS, all paths go through one link, and the system notes when somebody
//! follows it. Windows notes nothing, so there all paths lead to a share of this computer
//! that does not exist, and the counters of Windows for connections must stand still. With
//! `VBLUB_PROBE_ASKS=1`, the test looks there itself at the end, to see that they move then.

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    process::{self, Command},
};
use vblub_manager::{
    Disk, Entry, KnownMachines, Library, Network, PreferencesFile, Settings, System, find_roms,
};

/// Where everything leads
struct Probe(PathBuf);

#[cfg(unix)]
impl Probe {
    fn new(place: &Path) -> Self {
        let real = place.join("real");
        fs::create_dir_all(real.join("share")).unwrap();
        fs::write(real.join("file"), [7; 4096]).unwrap();
        Self(place.join("probe"))
    }

    /// Forgets who came by. Returns when the link was used last.
    fn reset(&self) -> i64 {
        _ = fs::remove_file(&self.0);
        std::os::unix::fs::symlink("real", &self.0).unwrap();
        // The clock of files only moves every few milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(20));
        self.last_use()
    }

    fn last_use(&self) -> i64 {
        use std::os::unix::fs::MetadataExt;
        let link = self.0.symlink_metadata().unwrap();
        link.atime() * 1_000_000_000 + link.atime_nsec()
    }

    /// Some disks do not note it.
    fn works(&self) -> bool {
        let before = self.reset();
        fs::metadata(self.0.join("file")).unwrap();
        self.last_use() != before
    }

    fn link(&self, to: &str, from: &Path) -> bool {
        std::os::unix::fs::symlink(self.0.join(to), from).unwrap();
        true
    }
}

#[cfg(windows)]
impl Probe {
    fn new(_: &Path) -> Self {
        Self(r"\\localhost\vblub-probe".into())
    }

    fn reset(&self) -> i64 {
        0
    }

    fn last_use(&self) -> i64 {
        0
    }

    fn works(&self) -> bool {
        true
    }

    /// Only somebody with a certain right can make links there.
    fn link(&self, to: &str, from: &Path) -> bool {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let to = self.0.join(to);
        let made = match to.ends_with("share") {
            true => symlink_dir(to, from),
            false => symlink_file(to, from),
        };
        made.is_ok()
    }
}

impl Probe {
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().into()
    }

    /// What somebody else could write into settings
    fn greedy(&self, settings: &Settings) -> Settings {
        Settings {
            system: System::MacOs9,
            firmware: self.path("file"),
            dvd: Some(self.path("file")),
            gpu_rom: Some(self.path("file")),
            shared_folder: Some(self.path("share")),
            network: Network::Nat,
            ..settings.clone()
        }
    }
}

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for item in fs::read_dir(from).unwrap() {
        let item = item.unwrap();
        let new = to.join(item.file_name());
        match item.file_type().unwrap().is_dir() {
            true => copy(&item.path(), &new),
            false => _ = fs::copy(item.path(), new).unwrap(),
        }
    }
}

fn remove(path: &Path) {
    match path.symlink_metadata() {
        Ok(it) if it.is_dir() => fs::remove_dir_all(path).unwrap(),
        Ok(_) => fs::remove_file(path)
            .or_else(|_| fs::remove_dir(path))
            .unwrap(),
        Err(_) => {}
    }
}

/// Everything that shows a machine, without the window
fn show_all(library: &Library, known: &KnownMachines) {
    _ = known.look(library);
    let all = library.list().unwrap();
    for entry in all.iter().filter(|entry| !entry.is_link()) {
        let others = all.iter().filter(|other| other.id != entry.id);
        let others = others.filter_map(|other| other.settings.as_ref().ok());
        show(library, known, entry, others);
        _ = library.find(&entry.id);
        _ = library.with_id(&entry.id);
    }
    _ = library.trash().map(|all| library.space_in_trash(&all));
    // The person can keep discs and ROMs in the same folder.
    _ = find_roms(library.folder());
}

fn show<'a>(
    library: &Library,
    known: &KnownMachines,
    entry: &Entry,
    others: impl Iterator<Item = &'a Settings>,
) {
    let is_theirs = library.is_theirs(&entry.folder);
    if let Ok(settings) = &entry.settings {
        _ = settings.warnings(others, is_theirs);
        _ = settings.graphics(is_theirs);
    }
    _ = known.wants_of(library, entry);
    _ = library.condition(entry);
    _ = library.snapshots(entry);
    _ = library.history(entry);
    _ = library.disk_sizes(entry);
    _ = library.automatic(entry);
    _ = library.viewers(entry);
    _ = library.assistants(entry);
    _ = (entry.rescued(), entry.share_notices());
}

const SHOWS: [&[&str]; 8] = [
    &["list"],
    &["show", "stranger"],
    &["show", "mine"],
    &["snapshots", "stranger"],
    &["vnc", "stranger"],
    &["assistants"],
    &["assistants", "--machine", "stranger"],
    &["trash"],
];

/// What the person can do before they have accepted it. The last start leaves the machine
/// alone, so that it can go to the trash.
const USES: [&[&str]; 11] = [
    &["change", "stranger", "--memory", "300"],
    &["check-disk", "stranger"],
    &["compact", "stranger"],
    &["start", "stranger"],
    &["snapshot", "stranger", "Second"],
    &["go-back", "stranger", "First"],
    &["clone", "stranger", "copy"],
    &["clone", "stranger", "whole", "--full"],
    &["delete-snapshot", "stranger", "First"],
    &["delete", "stranger"],
    &["trash"],
];

fn run_program(place: &Path, library: &Path, commands: &[&[&str]]) {
    let program = env!("CARGO_BIN_EXE_vblub-manager");
    for words in commands {
        let mut command = Command::new(program);
        for name in [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            command.env(name, place.join("home"));
        }
        // There is no such program, so a start fails at the last moment.
        command.arg("--program").arg(place.join("vblub"));
        command.arg("--folder").arg(library).args(*words);
        _ = command.stdin(process::Stdio::null()).output().unwrap();
    }
}

#[test]
fn nobody_looks_at_what_a_stranger_names() {
    let name = format!("unseen-{}", process::id());
    let place = Place(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    let place = &place.0;
    _ = fs::remove_dir_all(place);
    fs::create_dir_all(place.join("home")).unwrap();
    let probe = Probe::new(place);
    if !probe.works() {
        println!("this disk does not note who follows a link, so nothing was tried");
        return;
    }

    let own = place.join("own");
    let library = Library::open(&own).unwrap();
    let file = PreferencesFile::in_folder(&place.join("home"));
    let usual = own.to_str().unwrap().to_string();
    file.change(|all| all.machines = Some(usual)).unwrap();
    let known = KnownMachines::beside(&file);
    known.begin(&library).unwrap();
    let library = library.knowing(Some(known.clone()));
    fs::write(place.join("rom"), "rom").unwrap();
    let firmware = library.keep_firmware(&place.join("rom")).unwrap();
    let settings = Settings {
        network: Network::Isolated,
        ..Settings::new("Mine".into(), System::MacOsX, firmware)
    };
    let mine = library.create(&settings, 1 << 20).unwrap();
    library.add_disk(&mine, Disk::Growing, 1 << 20).unwrap();
    library.take_snapshot(&mine, "First").unwrap();
    let mine = library.with_id(&mine.id).unwrap();
    let names = fs::read_dir(&mine.folder).unwrap();
    let names = names.map(|item| item.unwrap().file_name().into_string().unwrap());
    let layer = names.into_iter().find(|name| name.starts_with("layer-"));
    let layer = layer.unwrap();
    let settings = Settings {
        name: "Stranger".into(),
        ..mine.settings.clone().unwrap()
    };

    let stranger = own.join("machines/stranger");
    let bring = || {
        remove(&stranger);
        copy(&mine.folder, &stranger);
        fs::write(stranger.join("machine.json"), settings.to_json()).unwrap();
    };
    let seen = RefCell::new(vec![]);
    let look = |what: &str| {
        let before = probe.reset();
        show_all(&library, &known);
        if probe.last_use() != before {
            seen.borrow_mut().push(format!("{what}, by the library"));
        }
        for command in SHOWS.into_iter().chain(USES) {
            let before = probe.reset();
            run_program(place, &own, &[command]);
            if probe.last_use() != before {
                let command = command.join(" ");
                seen.borrow_mut().push(format!("{what}, by `{command}`"));
            }
        }
        for made in ["machines/copy", "machines/whole", "trash"] {
            remove(&own.join(made));
        }
        fs::create_dir(own.join("trash")).unwrap();
    };

    bring();
    look("nothing");
    let greedy = probe.greedy(&settings);
    bring();
    fs::write(stranger.join("machine.json"), greedy.to_json()).unwrap();
    look("all settings");
    bring();
    fs::write(stranger.join("machine.json"), greedy.to_json()).unwrap();
    let sharing = Settings {
        shared_folder: Some(place.to_str().unwrap().into()),
        ..mine.settings.clone().unwrap()
    };
    let sharing = Entry {
        settings: Ok(sharing),
        ..mine.clone()
    };
    let claim = library.claim(&library.with_id("stranger").unwrap());
    let before = probe.reset();
    // It fails, because nothing is shared there. That does not matter here.
    _ = library.empty_kept_files(&sharing);
    if probe.last_use() != before {
        seen.borrow_mut()
            .push("the old versions of a shared folder".into());
    }
    drop(claim.unwrap());
    let only_rom = Settings {
        system: System::MacOs9,
        gpu_rom: greedy.gpu_rom.clone(),
        ..settings.clone()
    };
    bring();
    fs::write(stranger.join("machine.json"), only_rom.to_json()).unwrap();
    look("only a ROM");
    bring();
    let list = stranger.join("snapshots.json");
    let mut snapshots: serde_json::Value =
        serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
    for one in snapshots["snapshots"].as_array_mut().unwrap() {
        one["settings"] = serde_json::from_slice(&greedy.to_json()).unwrap();
        one["settings"].as_object_mut().unwrap().remove("version");
    }
    fs::write(&list, snapshots.to_string()).unwrap();
    assert_eq!(
        library
            .snapshots(&library.with_id("stranger").unwrap())
            .unwrap()
            .len(),
        1
    );
    look("the settings of a snapshot");

    let folders = ["run", "run/screen", "run/spare", "rescued"];
    let files = [
        "machine.json",
        "machine.json.lock",
        "disk.qcow2",
        "disk2.qcow2",
        &layer,
        "layers.json",
        "snapshots.json",
        "state-1",
        "nvram-1",
        "state",
        "state.lock",
        "state-start",
        "nvram",
        "run/state",
        "run/state.lock",
        "run/nvram",
        "run/disk.qcow2.saved",
        "kept.json",
        "nvram-kept",
        "Card.rom",
        "automatic.json",
        "vnc.json",
        "assistants.json",
        "share-notices.json",
        "shaders.json",
        "started-by-assistant",
        "log.txt",
    ];
    let folders = folders.map(|name| (name, "share"));
    let mut are_missing = false;
    for (name, to) in folders.into_iter().chain(files.map(|name| (name, "file"))) {
        bring();
        remove(&stranger.join(name));
        match probe.link(to, &stranger.join(name)) {
            true => look(&format!("a link at {name}")),
            false => are_missing = true,
        }
    }
    remove(&stranger);
    match probe.link("share", &stranger) {
        true => look("a link instead of the machine"),
        false => are_missing = true,
    }
    remove(&stranger);
    match probe.link("share", &own.join("trash/linked")) {
        true => look("a link in the trash"),
        false => are_missing = true,
    }
    if are_missing {
        println!("not tried with links, because this user may not make any");
    }
    if std::env::var_os("VBLUB_PROBE_ASKS").is_some() {
        println!("asked once: {:?}", fs::metadata(probe.0.join("file")).err());
    }
    let seen = seen.into_inner();
    assert!(seen.is_empty(), "somebody looked at:\n{}", seen.join("\n"));
}
