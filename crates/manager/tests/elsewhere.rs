//! Machines from elsewhere, and which ones count as the person's. The library and the
//! settings are made up, in a folder of the test.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{self, Command, Output},
};
use vblub_manager::{
    Abilities, Ability, AssistantChoice, CloneKind, Disk, Elsewhere, Entry, KnownMachines, Library,
    Network, Preferences, PreferencesFile, Settings, System, ViewerSettings, Want,
};

struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let name = format!("elsewhere-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        #[cfg(unix)]
        let path = path.canonicalize().unwrap();
        for folder in ["bin/firmware", "shared", "home"] {
            fs::create_dir_all(path.join(folder)).unwrap();
        }
        fs::write(path.join("secret"), "a private text").unwrap();
        fs::write(path.join("disc.iso"), "disc").unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().into()
    }

    fn preferences(&self) -> PreferencesFile {
        let home = self.0.join("home");
        PreferencesFile::in_folder(&if cfg!(windows) {
            home.join("vBlub")
        } else if cfg!(target_os = "macos") {
            home.join("Library/Application Support/vBlub")
        } else {
            home.join("vblub")
        })
    }

    fn known(&self) -> KnownMachines {
        KnownMachines::beside(&self.preferences())
    }

    /// With the settings of vBlub that name it
    fn library(&self) -> Library {
        let library = Library::open(&self.0.join("library")).unwrap();
        let folder = Some(self.path("library"));
        let file = self.preferences();
        file.change(|all| all.machines.clone_from(&folder)).unwrap();
        library
    }

    /// Everything that the settings can name
    fn settings(&self, library: &Library, name: &str) -> Settings {
        fs::write(self.0.join("openbios"), "firmware").unwrap();
        let firmware = library.keep_firmware(&self.0.join("openbios")).unwrap();
        Settings {
            network: Network::Nat,
            disk: Disk::Growing,
            shared_folder: Some(self.path("shared")),
            dvd: Some(self.path("disc.iso")),
            forwards: vec!["8022:22".parse().unwrap()],
            open_to: Some("192.168.1.0/24".parse().unwrap()),
            ..Settings::new(name.into(), System::MacOsX, firmware)
        }
    }

    /// As if somebody copied a machine into the folder
    fn bring(&self, library: &Library, name: &str) -> Entry {
        let settings = self.settings(library, name);
        library.create(&settings, 1 << 20).unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn questions(known: &KnownMachines, library: &Library) -> BTreeMap<String, Elsewhere> {
    known.look(library).unwrap()
}

/// Yes to all that the questions show
fn accept(known: &KnownMachines, library: &Library, ids: &[&str]) {
    let shown = questions(known, library).into_iter();
    let shown = shown.filter(|(id, _)| ids.contains(&&**id));
    let shown: Vec<_> = shown.map(|(id, own)| (id, own.wants)).collect();
    assert_eq!(shown.len(), ids.len());
    known.accept(library, &shown).unwrap();
}

fn now(library: &Library, entry: &Entry) -> Settings {
    library.with_id(&entry.id).unwrap().settings.unwrap()
}

fn viewers() -> ViewerSettings {
    ViewerSettings {
        is_on: true,
        port: 5999,
        only_looks: false,
        layout: Default::default(),
    }
}

/// The library of somebody who had vBlub before it told machines apart: five machines with
/// all kinds of things, a template and a snapshot, and no list yet.
#[test]
fn an_old_library_sees_no_question() {
    let place = Place::new("old");
    let library = place.library();
    let mut machines = vec![];
    for name in ["Tiger", "Leopard", "Mac OS 9", "Panther", "Linux"] {
        machines.push(place.bring(&library, name));
    }
    library.set_viewers(&machines[0], &viewers()).unwrap();
    library.take_snapshot(&machines[1], "Before").unwrap();
    library.set_template(&machines[2], true).unwrap();
    let before: Vec<_> = machines.iter().map(|one| now(&library, one)).collect();
    let list = place.preferences().api_folder();
    let list = list.with_file_name("known-machines.json");
    assert!(!list.exists());

    let known = place.known();
    for _ in 0..3 {
        assert_eq!(questions(&known, &library), BTreeMap::new());
    }
    assert!(list.exists());
    let after: Vec<_> = machines.iter().map(|one| now(&library, one)).collect();
    assert_eq!(after, before);

    // Another name of the folder of all machines changes nothing on the same disk.
    drop(library);
    fs::rename(place.0.join("library"), place.0.join("moved")).unwrap();
    let library = Library::open(&place.0.join("moved")).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());

    // One that comes now is not among them.
    let new = place.bring(&library, "From a friend");
    assert_eq!(
        questions(&known, &library).into_keys().collect::<Vec<_>>(),
        [new.id]
    );
}

/// Also if the first program after the update opens another folder of machines
#[test]
fn the_usual_library_counts_whichever_comes_first() {
    let place = Place::new("first");
    let library = place.library();
    place.bring(&library, "Tiger");
    let other = Library::open(&place.0.join("other")).unwrap();
    let known = place.known();
    known.begin(&other).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());
}

/// Most people never choose a folder. Then the machines are beside the settings.
#[test]
fn a_library_that_nobody_chose_counts_too() {
    let place = Place::new("default");
    let beside = place.preferences().api_folder();
    let library = Library::open(beside.parent().unwrap()).unwrap();
    let entry = place.bring(&library, "Tiger");
    // It names what no machine may have without a question.
    assert_eq!(now(&library, &entry).network, Network::Nat);
    let other = Library::open(&place.0.join("other")).unwrap();
    let known = place.known();
    known.begin(&other).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());
}

/// Another drive could have the place of one that was not connected.
#[test]
fn a_missing_library_is_asked_about_later() {
    let place = Place::new("missing");
    let library = place.library();
    place.bring(&library, "Tiger");
    fs::rename(place.0.join("library"), place.0.join("away")).unwrap();
    let other = Library::open(&place.0.join("other")).unwrap();
    let known = place.known();
    known.begin(&other).unwrap();
    fs::rename(place.0.join("away"), place.0.join("library")).unwrap();
    assert_eq!(questions(&known, &library).len(), 1);
}

/// Somebody new, who has no machines yet
fn begin(place: &Place) -> (Library, KnownMachines) {
    let library = place.library();
    let known = place.known();
    known.begin(&library).unwrap();
    (library, known)
}

#[test]
fn everything_that_counts_is_named() {
    let place = Place::new("named");
    let (library, known) = begin(&place);
    let entry = place.bring(&library, "Gift");
    let choice = AssistantChoice {
        is_on: true,
        abilities: Abilities::from([Ability::See]),
    };
    library.set_assistants(&entry, &choice).unwrap();
    library.set_viewers(&entry, &viewers()).unwrap();
    let settings = Settings {
        firmware: place.path("secret"),
        ..now(&library, &entry)
    };
    library.change(&entry, &settings).unwrap();
    let all = questions(&known, &library);
    let elsewhere = &all[&entry.id];
    assert!(!elsewhere.is_refused);
    let password = elsewhere.wants.iter().find_map(|want| match want {
        Want::Viewers { password, .. } => Some(password.clone()),
        _ => None,
    });
    assert_eq!(
        elsewhere.wants,
        [
            Want::Folder(place.path("shared")),
            Want::Disc(place.path("disc.iso")),
            Want::Internet,
            Want::Forwards {
                ports: vec![8022],
                network: now(&library, &entry).open_to.map(|it| it.to_string()),
            },
            Want::Firmware(place.path("secret")),
            Want::Viewers {
                port: 5999,
                can_use: !viewers().only_looks,
                password: password.unwrap(),
            },
            Want::Assistants(choice.abilities),
        ]
    );
}

#[test]
fn a_machine_that_wants_nothing_leads_to_no_question() {
    let place = Place::new("nothing");
    let (library, known) = begin(&place);
    let settings = Settings {
        network: Network::Isolated,
        shared_folder: None,
        dvd: None,
        forwards: vec![],
        open_to: None,
        ..place.settings(&library, "Quiet")
    };
    let entry = library.create(&settings, 1 << 20).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());

    // What the person adds is theirs.
    let library = library.knowing(Some(known.clone()));
    let more = Settings {
        shared_folder: Some(place.path("shared")),
        network: Network::Nat,
        ..settings
    };
    library.change(&entry, &more).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());
}

/// But a snapshot of it can bring something back.
#[test]
fn snapshots_hide_nothing() {
    let place = Place::new("snapshot");
    let (library, known) = begin(&place);
    let entry = place.bring(&library, "Gift");
    let settings = now(&library, &entry);
    library.take_snapshot(&entry, "Before").unwrap();
    let quiet = Settings {
        network: Network::Isolated,
        shared_folder: None,
        dvd: None,
        forwards: vec![],
        open_to: None,
        ..settings
    };
    library.change(&entry, &quiet).unwrap();
    let wants = questions(&known, &library).remove(&entry.id).unwrap().wants;
    assert!(wants.contains(&Want::Internet), "{wants:?}");

    assert_eq!(known.accept_without(&library, &entry.id), Ok(true));
    let snapshots = library.snapshots(&entry).unwrap();
    assert_eq!(snapshots[0].settings, quiet);
    assert_eq!(questions(&known, &library), BTreeMap::new());
}

#[test]
fn yes_and_no_end_the_question() {
    let place = Place::new("answers");
    let (library, known) = begin(&place);
    let (yes, no) = (place.bring(&library, "Yes"), place.bring(&library, "No"));
    library.set_viewers(&no, &viewers()).unwrap();
    let before = now(&library, &yes);
    accept(&known, &library, &[&yes.id]);
    assert_eq!(now(&library, &yes), before);
    assert_eq!(
        questions(&known, &library).into_keys().collect::<Vec<_>>(),
        [&*no.id]
    );

    // Also if its settings are locked
    let locked = Settings {
        locked: true,
        ..now(&library, &no)
    };
    library.change(&no, &locked).unwrap();
    assert_eq!(known.accept_without(&library, &no.id), Ok(true));
    let after = now(&library, &no);
    assert_eq!(
        (after.network, after.dvd.clone()),
        (Network::Isolated, None)
    );
    assert_eq!((after.shared_folder.clone(), after.open_to), (None, None));
    assert!(after.forwards.is_empty() && after.locked && after.check().is_ok());
    assert!(!library.viewers(&no).unwrap().is_on);
    assert_eq!(questions(&known, &library), BTreeMap::new());

    // What the person adds later is theirs.
    let library = library.knowing(Some(known.clone()));
    let open = Settings {
        locked: false,
        network: Network::Nat,
        ..after
    };
    library.change(&no, &open).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());
}

/// While it runs or is suspended, its settings stay, but the answer counts.
#[test]
fn a_no_waits_until_the_machine_is_off() {
    let place = Place::new("later");
    let (library, known) = begin(&place);
    let entry = place.bring(&library, "Gift");
    let claim = library.claim(&entry).unwrap();
    assert_eq!(known.accept_without(&library, &entry.id), Ok(false));
    assert!(questions(&known, &library)[&entry.id].is_refused);
    drop(claim);
    let state = entry.folder.join("state");
    fs::write(&state, "saved").unwrap();
    assert!(questions(&known, &library)[&entry.id].is_refused);
    fs::remove_file(&state).unwrap();
    assert_eq!(questions(&known, &library), BTreeMap::new());
    assert_eq!(now(&library, &entry).network, Network::Isolated);
}

#[test]
fn own_machines_and_their_clones_are_known() {
    let place = Place::new("own");
    let (library, known) = begin(&place);
    let foreign = place.bring(&library, "Gift");
    let library = library.knowing(Some(known.clone()));
    let own = place.bring(&library, "Own");
    let clone = |entry: &Entry, name: &str| {
        let kind = CloneKind::Full;
        library.clone_machine(entry, name, kind, false).unwrap()
    };
    clone(&own, "Clone of my own");
    let copy = clone(&foreign, "Clone of the gift");
    let all = questions(&known, &library);
    let mut ids = [foreign.id.clone(), copy.id.clone()];
    ids.sort();
    assert_eq!(all.keys().cloned().collect::<Vec<_>>(), ids);

    // The trash and back
    let trashed = library.delete(&own).unwrap();
    fs::rename(trashed, &own.folder).unwrap();
    assert_eq!(questions(&known, &library).len(), 2);

    // After a move to another computer, one answer is enough.
    accept(&known, &library, &[&ids[0], &ids[1]]);
    assert_eq!(questions(&known, &library), BTreeMap::new());
}

/// Another folder at the same path is another machine.
#[test]
fn a_replaced_machine_is_not_the_old_one() {
    let place = Place::new("replaced");
    let (library, known) = begin(&place);
    let library = library.knowing(Some(known.clone()));
    let own = place.bring(&library, "Own");
    let copy = place.0.join("copy");
    fs::create_dir(&copy).unwrap();
    for file in fs::read_dir(&own.folder).unwrap() {
        let file = file.unwrap();
        if file.path().is_file() {
            fs::copy(file.path(), copy.join(file.file_name())).unwrap();
        }
    }
    fs::rename(&own.folder, place.0.join("old")).unwrap();
    fs::rename(&copy, &own.folder).unwrap();
    assert!(questions(&known, &library).contains_key(&own.id));
}

#[test]
fn a_damaged_list_makes_nobody_known() {
    let place = Place::new("damaged");
    let library = place.library();
    let entry = place.bring(&library, "Own");
    let known = place.known();
    known.begin(&library).unwrap();
    let folder = place.preferences().api_folder();
    let list = folder.with_file_name("known-machines.json");
    fs::write(&list, "{").unwrap();
    assert!(questions(&known, &library).contains_key(&entry.id));
    accept(&known, &library, &[&entry.id]);
    assert_eq!(questions(&known, &library), BTreeMap::new());
    let old = folder.with_file_name("known-machines.json.old");
    assert_eq!(fs::read_to_string(old).unwrap(), "{");
}

/// Nobody listens for viewers before the yes, so there is no address yet.
#[test]
fn the_command_line_shows_an_address_only_if_somebody_listens() {
    let place = Place::new("no-address");
    let library = place.library();
    // From now on, new machines come from elsewhere.
    assert!(execute(&place, &["list"]).0);
    let entry = place.bring(&library, "Gift");
    let viewers = ViewerSettings {
        is_on: true,
        ..library.viewers(&entry).unwrap()
    };
    library.set_viewers(&entry, &viewers).unwrap();
    let password = || library.viewer_password(&entry).unwrap().unwrap();
    let strange = password();

    let (is_done, text) = execute(&place, &["vnc", "Gift"]);
    assert!(is_done && text.contains(FROM), "{text}");
    assert!(text.contains("nobody can connect until you accept"));
    assert!(!text.contains("vnc://") && !text.contains(&strange));

    assert!(execute(&place, &["accept", "Gift"]).0);
    let (_, text) = execute(&place, &["vnc", "Gift"]);
    let address = format!("vnc://127.0.0.1:{}", viewers.port);
    assert!(text.contains(&address) && !text.contains(FROM), "{text}");
    assert!(password() != strange && text.contains(&password()));
}

const FROM: &str = "comes from elsewhere";

/// `vblub-manager` with the settings of this place, as after an update: no `--folder`
fn execute(place: &Place, arguments: &[&str]) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vblub-manager"));
    for name in ["HOME", "LOCALAPPDATA", "XDG_DATA_HOME"] {
        command.env(name, place.0.join("home"));
    }
    let Output {
        status,
        stdout,
        stderr,
    } = command
        .args(arguments)
        .current_dir(&place.0)
        .output()
        .unwrap();
    let text = String::from_utf8(stdout).unwrap() + std::str::from_utf8(&stderr).unwrap();
    (status.success(), text)
}

#[test]
fn the_command_line_says_and_answers_it() {
    let place = Place::new("commands");
    let library = place.library();
    place.bring(&library, "Old");
    let (is_done, text) = execute(&place, &["show", "Old"]);
    assert!(is_done && !text.contains(FROM), "{text}");

    place.bring(&library, "Gift");
    place.bring(&library, "Other");
    let (_, text) = execute(&place, &["show", "Gift"]);
    assert!(text.contains(FROM), "{text}");
    assert!(text.contains("Connections from your home network 192.168.1.0/24, at port 8022"));
    let (is_done, text) = execute(&place, &["accept", "Gift", "--without"]);
    assert!(
        is_done && text.contains("do not name these things any more"),
        "{text}"
    );
    let (_, text) = execute(&place, &["show", "Gift"]);
    assert!(!text.contains(FROM), "{text}");
    assert_eq!(
        execute(&place, &["accept", "--all"]),
        (true, "1 machine accepted\n".into())
    );
    let (_, text) = execute(&place, &["show", "Other"]);
    assert!(!text.contains(FROM), "{text}");
    assert!(!execute(&place, &["accept", "--all", "--without"]).0);

    let preferences: Preferences = place.preferences().read().unwrap();
    assert_eq!(preferences.machines, Some(place.path("library")));
}

#[test]
fn nobody_accepts_what_only_a_newer_version_can_read() {
    let place = Place::new("accept-newer");
    let library = place.library();
    assert!(execute(&place, &["list"]).0);
    let entry = place.bring(&library, "Gift");
    let settings = entry.folder.join("machine.json");
    let newer = r#"{"version": 1000, "name": "Gift", "teapot": true}"#;
    fs::write(&settings, newer).unwrap();
    for arguments in [&["accept", "Gift"][..], &["accept", "Gift", "--without"]] {
        let (is_done, text) = execute(&place, arguments);
        let reason = "A newer version of vBlub made or changed this machine";
        assert!(!is_done && text.contains(reason), "{text}");
    }
    assert_eq!(fs::read_to_string(&settings).unwrap(), newer);
}
