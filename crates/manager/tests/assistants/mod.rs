//! Tests what AI assistants may do.

pub mod brakes;
pub mod changes;
pub mod machines;
pub mod others;
pub mod tools;
pub mod waiting;

use super::*;
use vblub_manager::{
    Abilities, Ability, AssistantChoice, AssistantDeed, AssistantsFile, ChosenDisk, Deed,
    KnownMachines, assistant_warnings,
};

fn abilities(names: &[Ability]) -> Abilities {
    names.iter().copied().collect()
}

fn on(names: &[Ability]) -> AssistantChoice {
    AssistantChoice {
        is_on: true,
        abilities: abilities(names),
    }
}

fn own_file(entry: &Entry) -> PathBuf {
    entry.folder.join("assistants.json")
}

/// Writes a file with the rights that vBlub gives it. On some systems, such as Linux
/// Mint, the group can change new files, and vBlub refuses those.
fn put(path: &Path, text: impl AsRef<[u8]>) {
    fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

pub fn switches_are_off_at_first() {
    let folder = Folder::new("switches");
    let file = AssistantsFile::beside(&folder.preferences());
    assert_eq!(file.read(), Ok(AssistantSettings::default()));
    let all = file
        .change(|all| {
            all.is_on = true;
            all.abilities = Ability::ALL.into();
        })
        .unwrap();
    assert_eq!(file.read(), Ok(all.clone()));
    assert!(!(all.creates || all.uses_own || all.opens_machines || all.empties_trash));
    let path = folder.preferences().api_folder();
    let path = path.with_file_name("assistants.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o622)).unwrap();
        assert_refused(file.read(), "others can change");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    // Switched off, the choices stay.
    file.switch_off().unwrap();
    let is_on = false;
    assert_eq!(file.read(), Ok(AssistantSettings { is_on, ..all }));

    // Whatever nobody understands allows nothing, and can be switched off.
    let whole = fs::read_to_string(&path).unwrap();
    for (old, new) in [
        ("\"version\": 1", "\"version\": 2"),
        ("\"version\"", "\"other\""),
        ("\"see\"", "\"see-more\""),
        ("\"creates\": false,", ""),
        ("{", "{\"new\": true,"),
        ("}", ""),
    ] {
        let changed = whole.replacen(old, new, 1);
        assert_ne!(changed, whole, "{old}");
        put(&path, changed);
        assert_refused(file.read(), "damaged");
        assert_refused(file.change(|all| all.is_on = true), "damaged");
        file.switch_off().unwrap();
        assert_eq!(file.read(), Ok(AssistantSettings::default()));
        put(&path, &whole);
    }
}

pub fn switches_belong_to_one_machine() {
    let folder = Folder::new("switches-of-one");
    let library = folder.library();
    let entry = &folder.machine("none");
    library.add_disk(entry, Disk::Growing, 1 << 20).unwrap();
    let all = AssistantSettings {
        is_on: true,
        uses_own: true,
        ..AssistantSettings::default()
    };
    let choice = |entry: &Entry| library.assistants(entry).unwrap().choice(&all);
    assert_eq!(choice(entry), AssistantChoice::default());
    library.take_snapshot(entry, "Off").unwrap();
    let wanted = on(&[Ability::See, Ability::Use]);
    library.set_assistants(entry, &wanted).unwrap();
    assert_eq!(choice(entry), wanted);
    library.take_snapshot(entry, "On").unwrap();

    // Not in a clone
    for (name, kind) in [("Linked", CloneKind::Linked), ("Full", CloneKind::Full)] {
        let clone = library.clone_machine(entry, name, kind, false).unwrap();
        assert!(!own_file(&clone).exists());
        assert_eq!(choice(&clone), AssistantChoice::default());
    }
    // Going back changes nothing of it, whatever it was then.
    let program = env::current_exe().unwrap();
    library.go_back(entry, "Off", &program).unwrap();
    assert_eq!(choice(entry), wanted);
    let off = AssistantChoice {
        is_on: false,
        ..wanted.clone()
    };
    library.set_assistants(entry, &off).unwrap();
    library.go_back(entry, "On", &program).unwrap();
    assert_eq!(choice(entry), off);

    // Locked, it can only become less.
    library.set_assistants(entry, &wanted).unwrap();
    let mut settings = library.with_id(&entry.id).unwrap().settings.unwrap();
    settings.locked = true;
    library.change(entry, &settings).unwrap();
    let more = on(&[Ability::See, Ability::Use, Ability::Delete]);
    assert_refused(library.set_assistants(entry, &more), "locked");
    let less = on(&[Ability::See]);
    library.set_assistants(entry, &less).unwrap();
    assert_refused(library.set_assistants(entry, &wanted), "locked");
    library.set_assistants(entry, &off).unwrap();
    assert_refused(library.set_assistants(entry, &less), "locked");
    settings.locked = false;
    library.change(entry, &settings).unwrap();

    // A template is another thing than the machine, and the machine than the template.
    library.set_assistants(entry, &wanted).unwrap();
    library.set_template(entry, true).unwrap();
    assert!(!own_file(entry).exists());
    library.set_assistants(entry, &less).unwrap();
    library.set_template(entry, true).unwrap();
    assert_eq!(choice(entry), less);
    let clone = library.clone_machine(entry, "From it", CloneKind::Linked, false);
    assert_eq!(choice(&clone.unwrap()), AssistantChoice::default());
    library.set_template(entry, false).unwrap();
    assert!(!own_file(entry).exists());

    // If the switches cannot go, it stays what it was.
    fs::create_dir(own_file(entry)).unwrap();
    library.set_template(entry, true).unwrap_err();
    assert!(
        !library
            .with_id(&entry.id)
            .unwrap()
            .settings
            .unwrap()
            .template
    );
    fs::remove_dir(own_file(entry)).unwrap();

    // A damaged file allows nothing, and can be switched off.
    put(&own_file(entry), "{\"version\": 1, \"choices\": {}}");
    assert_refused(library.assistants(entry), "damaged");
    assert_refused(library.set_assistants(entry, &less), "damaged");
    library.set_assistants(entry, &off).unwrap();
    assert_eq!(choice(entry), AssistantChoice::default());

    // The person's choice counts more than who made the machine.
    let made = "{\"version\": 1, \"made\": [\"use\", \"power\"]}";
    put(&own_file(entry), made);
    assert_eq!(choice(entry), on(&[Ability::Use, Ability::Power]));
    // On a locked one, less than that is possible, and nothing else.
    settings.locked = true;
    library.change(entry, &settings).unwrap();
    let change = |new: &[Ability]| library.change_assistants(entry, &on(new), &all);
    assert_refused(change(&[Ability::See]), "locked");
    change(&[Ability::Use]).unwrap();
    fs::write(own_file(entry), made).unwrap();
    settings.locked = false;
    library.change(entry, &settings).unwrap();
    let nothing_own = AssistantSettings {
        uses_own: false,
        ..all.clone()
    };
    let own = library.assistants(entry).unwrap();
    assert_eq!(own.choice(&nothing_own), AssistantChoice::default());
    library.set_assistants(entry, &off).unwrap();
    assert_eq!(choice(entry), off);
    assert!(library.assistants(entry).unwrap().is_made_by_assistant());

    // In the trash, too, nothing is left of it.
    library.set_assistants(entry, &wanted).unwrap();
    let place = library.delete(entry).unwrap();
    assert!(!place.join("assistants.json").exists());
}

pub fn switches_warn_of_side_doors() {
    let folder = Folder::new("side-doors");
    let mut settings = folder.settings("Test", "none");
    let count = |settings: &Settings| assistant_warnings(settings).len();
    assert_eq!(count(&settings), 0);
    settings.shared_folder = Some("/somewhere".into());
    assert_eq!(count(&settings), 1);
    settings.real_disk = Some(ChosenDisk {
        model: "Old Disk".into(),
        serial: None,
        size: 1 << 30,
    });
    assert_eq!(count(&settings), 2);
    settings.real_disk = None;
    settings.network = Network::Host;
    assert_eq!(count(&settings), 1);
    settings.reach = vec![Reach {
        machine: 631,
        here: 631,
    }];
    assert_eq!(count(&settings), 2);
    settings.network = Network::Between;
    settings.shared_folder = None;
    assert_eq!(count(&settings), 1);
}

pub fn commands_switch_assistants() {
    let folder = Folder::new("switches-commands");
    let library = folder.library();
    let entry = folder.machine("none");
    let run = |arguments: &[&str]| execute(&folder, arguments, "");
    let (is_right, text) = run(&["assistants"]);
    assert!(is_right && text.contains("assistants: off\nall:        nothing\n"));
    let of_one = ["assistants", "--machine", "Test"];
    let one = |options: &[&str]| run(&[&of_one[..], options].concat());
    let (_, text) = one(&["on", "--allow", "see,use,delete", "--forbid", "delete"]);
    assert!(text.contains("see, use, but `assistants off` stops"));
    let expected = on(&[Ability::See, Ability::Use]);
    let own = library.assistants(&entry).unwrap();
    assert_eq!(own.choice(&AssistantSettings::default()), expected);
    let (_, text) = run(&["assistants", "on", "--allow", "see,create"]);
    assert!(text.contains("create:     yes") && text.contains("own:        no"));
    assert!(text.contains("see, use, but for all machines only see"));
    let file = AssistantsFile::beside(&folder.preferences());
    let all = file.read().unwrap();
    assert!(all.is_on && all.creates && all.abilities == abilities(&[Ability::See]));
    for wrong in [
        &["assistants", "often"][..],
        &["assistants", "--allow"],
        &["assistants", "off", "--allow", "see,everything"],
        &["assistants", "--machine", "Test", "on", "--allow", "create"],
        &["assistants", "--machine", "Other", "on"],
        &["assistants", "--machine"],
    ] {
        assert!(!run(wrong).0, "{wrong:?}");
        assert_eq!(file.read().as_ref(), Ok(&all));
    }
    let (_, text) = run(&["show", "Test"]);
    assert!(text.contains("assistants: see, use, but"));
    assert!(one(&["off"]).0 && run(&["assistants", "off"]).0);
    assert!(!file.read().unwrap().is_on);
    assert!(run(&["show", "Test"]).1.contains("assistants: off\n"));
}

/// A host with the machines "one" and "two", and the switches for assistants
struct Used {
    served: Served,
    file: AssistantsFile,
    library: Library,
}

impl Used {
    /// Everything with the machine "one" is allowed, and nothing else.
    fn new(name: &str, faults: &str) -> Self {
        let served = Served::with(name, faults, |folder| Some(folder.preferences()));
        // The person changes their machines with vBlub.
        let known = KnownMachines::beside(&served._folder.preferences());
        let used = Self {
            file: AssistantsFile::beside(&served._folder.preferences()),
            library: served._folder.library().knowing(Some(known)),
            served,
        };
        used.allow_all(&Ability::ALL);
        used.allow("one", &Ability::ALL);
        used
    }

    fn allow_all(&self, names: &[Ability]) {
        let change = |all: &mut AssistantSettings| {
            all.is_on = true;
            all.abilities = abilities(names);
        };
        self.file.change(change).unwrap();
    }

    fn set(&self, machine: &str, choice: &AssistantChoice) {
        let entry = self.library.with_id(machine).unwrap();
        self.library.set_assistants(&entry, choice).unwrap();
    }

    fn allow(&self, machine: &str, names: &[Ability]) {
        self.set(machine, &on(names));
    }

    /// One that has not said hello
    fn stranger(&self) -> Client {
        self.served.connect()
    }

    fn assistant(&self) -> Client {
        let mut client = self.stranger();
        // The path of the library has the name of the user in it.
        match client.ask(HELLO) {
            api::Answer::Hello { library: None, .. } => client,
            other => panic!("{other:?}"),
        }
    }

    fn deeds(&self) -> Vec<AssistantDeed> {
        self.file.deeds().unwrap()
    }
}

const HELLO: &str =
    r#""request":"hello","protocol":1,"program":"Test\u202e\nProgram","for":"assistant""#;

/// Every request that names a machine, and the switch that it needs. None if assistants
/// never may
const REQUESTS: &[(&str, Option<Ability>)] = &[
    (r#""request":"start""#, Some(Ability::Power)),
    (r#""request":"start","from":"disc""#, Some(Ability::Power)),
    (r#""request":"pause""#, Some(Ability::Power)),
    (r#""request":"resume""#, Some(Ability::Power)),
    (r#""request":"reset""#, Some(Ability::Power)),
    (r#""request":"shut-down""#, Some(Ability::Power)),
    (r#""request":"suspend""#, Some(Ability::Power)),
    (r#""request":"power-off""#, Some(Ability::Power)),
    (
        r#""request":"snapshot","name":"Then""#,
        Some(Ability::Snapshots),
    ),
    (
        r#""request":"key","usage":4,"pressed":true"#,
        Some(Ability::Use),
    ),
    (r#""request":"release-keys""#, Some(Ability::Use)),
    (
        r#""request":"move-pointer","x":1,"y":1"#,
        Some(Ability::Use),
    ),
    (
        r#""request":"move-pointer-by","x":1,"y":1"#,
        Some(Ability::Use),
    ),
    (
        r#""request":"pointer-button","button":0,"pressed":true"#,
        Some(Ability::Use),
    ),
    (r#""request":"scroll","steps":1"#, Some(Ability::Use)),
    (r#""request":"type","text":"a""#, Some(Ability::Use)),
    (r#""request":"stop-typing""#, Some(Ability::Use)),
    (r#""request":"picture""#, Some(Ability::See)),
    (
        r#""request":"go-back","snapshot":"Then""#,
        Some(Ability::Snapshots),
    ),
    (
        r#""request":"change-settings","memory":128"#,
        Some(Ability::Settings),
    ),
    (r#""request":"discs""#, Some(Ability::Settings)),
    (r#""request":"insert-disc""#, Some(Ability::Settings)),
    (
        r#""request":"insert-disc","name":"a.iso""#,
        Some(Ability::Settings),
    ),
    (r#""request":"change-disc""#, Some(Ability::Settings)),
    (NAMES_A_FILE, None),
    (r#""request":"delete-machine""#, Some(Ability::Delete)),
    // It needs a switch for all of vBlub, which is off here.
    (r#""request":"copy-machine","name":"Copy""#, None),
    (r#""request":"serial","text":"a""#, None),
    (r#""request":"mute","muted":true"#, None),
    (r#""request":"go-on-without-real-disk""#, None),
    (r#""request":"look-again""#, None),
];

/// With a complete path, because any other is refused without a look at the switches
#[cfg(not(windows))]
const NAMES_A_FILE: &str = r#""request":"change-disc","path":"/etc/passwd""#;
#[cfg(windows)]
const NAMES_A_FILE: &str = r#""request":"change-disc","path":"C:\\Windows\\win.ini""#;

/// What needs no switch besides the first one
const FREE: [&str; 2] = [r#""request":"machines""#, r#""request":"all-machines""#];

pub fn assistants_need_their_switches() {
    let used = Used::new("ai-switches", "none");
    // It starts nothing for others, so whatever is allowed fails for another reason.
    used.served
        .host
        .use_library(used.library.folder().into(), false);
    let mut client = used.assistant();
    let mut check = |allowed: &[Ability], machine: &str| {
        for (request, need) in REQUESTS {
            let is_allowed = need.is_some_and(|need| allowed.contains(&need));
            let fields = format!(r#""machine":"{machine}",{request}"#);
            match client.ask(&fields) {
                api::Answer::Error { kind, message } => {
                    let is_refused = kind == ErrorKind::NotAllowed;
                    assert_eq!(is_refused, !is_allowed, "{request} {allowed:?}: {message}");
                }
                other => panic!("{request}: {other:?}"),
            }
        }
    };
    check(&Ability::ALL, "one");
    for ability in Ability::ALL {
        // One switch at a time, first for all machines and then for this one
        used.allow_all(&[ability]);
        used.allow("one", &Ability::ALL);
        check(&[ability], "one");
        used.allow_all(&Ability::ALL);
        used.allow("one", &[ability]);
        check(&[ability], "one");
    }
    used.allow("one", &Ability::ALL);
    // Switched off, not there, or no name at all
    for machine in [
        "two", "three", "../one", "..", ".", "", "one/", "one/.", "/",
    ] {
        check(&[], machine);
    }
    let off = AssistantChoice {
        is_on: false,
        ..on(&Ability::ALL)
    };
    used.set("one", &off);
    check(&[], "one");
    let mut why = |machine: &str| {
        let fields = format!(r#""machine":"{machine}","request":"follow""#);
        let message = client.refused(&fields, ErrorKind::NotAllowed);
        message.replace(machine, "")
    };
    // Nobody learns which machines there are.
    assert_eq!(why("two"), why("three"));
    // Damaged files allow nothing.
    used.allow("one", &Ability::ALL);
    let entry = used.library.with_id("one").unwrap();
    let whole = fs::read_to_string(own_file(&entry)).unwrap();
    fs::write(own_file(&entry), whole.replace("true", "1")).unwrap();
    assert_eq!(why("one"), why("three"));
    client.refused(r#""request":"follow""#, ErrorKind::NotAllowed);
    // It is not even in the list.
    let all = client.ask(FREE[1]);
    let nothing = api::Answer::AllMachines {
        machines: vec![],
        others: 2,
    };
    assert_eq!(all, nothing);
    assert!(
        matches!(client.ask(FREE[0]), api::Answer::Machines { machines } if machines.is_empty())
    );
    match used.served.person().ask(FREE[1]) {
        api::Answer::AllMachines { machines, others } => {
            assert_eq!((machines.len(), others), (2, 0));
        }
        other => panic!("{other:?}"),
    }
    client.refused(HELLO, ErrorKind::NotNow);
    // One that forgot to say for whom it asks is nobody.
    let mut nobody = used.stranger();
    let hello = r#""request":"hello","protocol":1,"program":"x""#;
    nobody.refused(hello, ErrorKind::Invalid);
}

/// The first thing that an assistant does with new rights already meets a folder that is
/// read-only.
#[cfg(unix)]
pub fn writing_ends_before_an_assistant_acts() {
    let used = Used::new("ai-writes", "");
    let place = format!("vblub-manager-ai-writes-{}", process::id());
    let place = Folder(place_to_share().join(place));
    fs::create_dir(&place.0).unwrap();
    let entry = used.library.with_id("one").unwrap();
    let mut settings = entry.settings.clone().unwrap();
    settings.shared_folder = Some(place.0.to_str().unwrap().into());
    used.library.change(&entry, &settings).unwrap();
    used.allow("one", &[Ability::Power]);
    let preferences = used.served._folder.preferences();
    preferences
        .allow_share_writing(&entry.folder, &place.0, false)
        .unwrap();
    let (mut person, mut client) = (used.served.person(), used.assistant());
    person.ask(r#""machine":"one","request":"follow""#);
    assert_eq!(client.one("start"), api::Answer::Done);
    assert!(log_of(&entry).contains("--share-writable"));
    assert!(!log_of(&entry).contains("only reads now"));

    used.allow("one", &[Ability::Power, Ability::Use]);
    let press = r#""machine":"one","request":"key","usage":4,"pressed":true"#;
    assert_eq!(client.ask(press), api::Answer::Done);
    person.wait_for(|event| {
        matches!(event, api::Event::Serial { text, .. } if text == "Key { usage: 4, pressed: true }")
    });
    // It comes on another way than the events.
    wait_until(|| log_of(&entry).contains("only reads now"));
}

/// They have no way to lose the last version of a file, whatever they may do.
pub fn assistants_never_lose_the_last_version() {
    let used = Used::new("ai-last-version", "keeps a version");
    let entry = used.library.with_id("one").unwrap();
    let (mut person, mut client) = (used.served.person(), used.assistant());
    assert_eq!(client.one("start"), api::Answer::Done);
    let refused = |client: &mut Client| {
        for request in ["power-off", "suspend"] {
            match client.one(request) {
                api::Answer::Error { message, .. } => {
                    assert!(message.contains("“Letter"), "{message}");
                    assert!(message.contains("Make room on the disk"), "{message}");
                }
                other => panic!("{request}: {other:?}"),
            }
        }
        assert_eq!(used.library.condition(&entry), Ok(Condition::InUse));
    };
    refused(&mut client);
    // More words change nothing.
    for words in [r#""lose_versions":true"#, r#""lose-versions":true"#] {
        let fields = format!(r#""machine":"one","request":"power-off",{words}"#);
        assert!(matches!(client.ask(&fields), api::Answer::Error { .. }));
    }
    let give_up = r#""machine":"one","request":"give-up-versions""#;
    client.refused(give_up, ErrorKind::UnknownRequest);
    client.ask(r#""machine":"one","request":"delete-machine""#);
    refused(&mut client);
    // Neither does it help to leave.
    drop(client);
    let mut client = used.assistant();
    refused(&mut client);
    let failed = |deed: Deed| {
        let deeds = used.deeds();
        let of = deeds.iter().filter(|one| one.deed == deed);
        of.map(|one| [one.done, one.failed]).collect::<Vec<_>>()
    };
    assert!(failed(Deed::PowerOff).iter().all(|[done, _]| *done == 0));

    // With room, it works like always.
    let room = entry.folder.join("run").join(ROOM);
    fs::write(room, "").unwrap();
    assert_eq!(client.one("power-off"), api::Answer::Done);
    wait_until(|| used.library.condition(&entry) != Ok(Condition::InUse));
    // A machine with a rescued version stays out of the trash, too.
    let rescued = entry.folder.join("rescued");
    fs::create_dir(&rescued).unwrap();
    fs::write(rescued.join("1 Letter"), "mine").unwrap();
    match client.ask(r#""machine":"one","request":"delete-machine""#) {
        api::Answer::Error { message, .. } => assert!(message.contains("1 Letter"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(rescued.join("1 Letter").exists());
    person.one("status");
}

/// Whoever sent the machine can have allowed it.
pub fn assistants_do_not_see_machines_from_elsewhere() {
    let used = Used::new("ai-strange", "none");
    let known = KnownMachines::beside(&used.served._folder.preferences());
    known.begin(&used.library).unwrap();
    let settings = used.served._folder.settings("Gift", "none");
    // Not with the library of the person, which would note it as theirs
    let other = Library::open(used.library.folder()).unwrap();
    let gift = other.create(&settings, 0).unwrap();
    used.allow(&gift.id, &Ability::ALL);
    let mut client = used.assistant();
    let start = |machine: &str| format!(r#""machine":"{machine}","request":"start""#);
    let mut why = |machine: &str| {
        let message = client.refused(&start(machine), ErrorKind::NotAllowed);
        message.replace(machine, "")
    };
    assert_eq!(why(&gift.id), why("nothing"));
    let mut names = || match client.ask(FREE[1]) {
        api::Answer::AllMachines { machines, .. } => machines
            .into_iter()
            .map(|one| one.machine)
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(names(), ["one"]);
    known
        .accept(
            &used.library,
            &[(gift.id.clone(), known.wants_of(&used.library, &gift))],
        )
        .unwrap();
    assert_eq!(names(), [&*gift.id, "one"]);

    // One that an assistant makes is no stranger.
    used.file
        .change(|all| (all.creates, all.uses_own) = (true, true))
        .unwrap();
    let copy = r#""machine":"one","request":"copy-machine","name":"Copy""#;
    assert!(matches!(client.ask(copy), api::Answer::Created { .. }));
    assert!(known.look(&used.library).unwrap().is_empty());
}

pub fn assistants_lose_what_is_switched_off() {
    let used = Used::new("ai-off", "types slowly");
    let (mut person, mut client) = (used.served.person(), used.assistant());
    person.ask(r#""machine":"one","request":"follow""#);
    assert_eq!(client.one("follow"), api::Answer::Done);
    assert_eq!(client.one("start"), api::Answer::Done);
    let press = r#""machine":"one","request":"key","usage":4,"pressed":true"#;
    let text = r#""machine":"one","request":"type","text":"a""#;
    let mut other = used.assistant();
    let button = r#""machine":"one","request":"pointer-button","button":1,"pressed":true"#;
    assert_eq!(other.ask(button), api::Answer::Done);
    let without_use = [Ability::See, Ability::Power];
    // For this machine, and for all of them
    for is_for_all in [false, true] {
        assert_eq!(client.ask(press), api::Answer::Done);
        assert_eq!(client.ask(text), api::Answer::Done);
        if is_for_all {
            used.allow_all(&without_use);
        } else {
            used.allow("one", &without_use);
        }
        let mut left = vec!["Key { usage: 4, pressed: false }", "typed"];
        while !left.is_empty() {
            person.wait_for(|event| {
                let what = match event {
                    api::Event::Serial { text, .. } => text,
                    api::Event::Typed { left: 2 } => "typed",
                    _ => return false,
                };
                left.retain(|one| *one != what);
                true
            });
        }
        client.refused(press, ErrorKind::NotAllowed);
        used.allow_all(&Ability::ALL);
        used.allow("one", &Ability::ALL);
    }
    // It still hears of the machine, until that is off for assistants.
    assert_eq!(person.one("pause"), api::Answer::Done);
    let paused = api::Event::State {
        state: MachineState::Paused,
    };
    client.wait_for(|event| *event == paused);
    used.set("one", &AssistantChoice::default());
    client.refused(press, ErrorKind::NotAllowed);
    // The look comes every 500 ms.
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(person.one("resume"), api::Answer::Done);
    client.events.clear();
    client.ask(r#""request":"machines""#);
    assert_eq!(client.events, []);

    // Without the first switch, there is no connection.
    used.allow("one", &Ability::ALL);
    assert_eq!(client.ask(press), api::Answer::Done);
    used.file.switch_off().unwrap();
    person.wait_for(|event| {
        matches!(event, api::Event::Serial { text, .. } if text.contains("4, pressed: false"))
    });
    while client.read().is_some() {}
    while other.read().is_some() {}
    let mut late = used.stranger();
    late.refused(HELLO, ErrorKind::NotAllowed);
    assert_eq!(late.read(), None);
    // The person does not notice any of it.
    assert_eq!(person.one("pause"), api::Answer::Done);
}

pub fn assistants_learn_only_what_they_may() {
    let used = Used::new("ai-learns", "cannot save");
    let (mut person, mut client) = (used.served.person(), used.assistant());
    for machine in ["one", "two"] {
        person.ask(&format!(r#""machine":"{machine}","request":"start""#));
        person.ask(&format!(r#""machine":"{machine}","request":"follow""#));
    }
    assert_eq!(person.one("reset"), api::Answer::Done);
    person.wait_for(|event| matches!(event, api::Event::Usage(_)));
    let mut machines = || match client.ask(r#""request":"machines""#) {
        api::Answer::Machines { machines } => machines,
        answer => panic!("{answer:?}"),
    };
    let found = machines();
    assert_eq!((found.len(), &*found[0].machine), (1, "one"));
    assert!(found[0].usage.is_some());
    used.allow("one", &[Ability::Power]);
    let found = machines();
    assert!(found.len() == 1 && found[0].usage.is_none());
    used.set("one", &AssistantChoice::default());
    assert!(machines().is_empty());

    // Of all that happens, it hears only of states, and in problems are no paths.
    used.allow("one", &Ability::ALL);
    assert_eq!(client.one("follow"), api::Answer::Done);
    person.ask(r#""machine":"one","request":"serial","text":"secret""#);
    person.one("reset");
    let fields = r#""machine":"one","request":"snapshot","name":"a""#;
    let message = client.refused(fields, ErrorKind::Failed);
    let library = used.library.folder().to_str().unwrap();
    assert!(!message.contains(library), "{message}");
    let is_state = |event: &api::Event| matches!(event, api::Event::State { .. });
    assert!(client.events.iter().all(|(_, event)| is_state(event)));
    person.ask(r#""machine":"one","request":"key","usage":255,"pressed":true"#);
    client.wait_for(|event| {
        let problem = Some("something went wrong".into());
        assert!(is_state(event) || *event == api::Event::Ended { problem });
        !is_state(event)
    });
}

/// Whether something exists must not follow from what fits into the list.
pub fn refusals_tell_nothing_about_others() {
    for name in ["two", "three", "ghost"] {
        let used = Used::new(&format!("ai-refusals-{name}"), "none");
        let host = &used.served.host;
        host.use_library(used.library.folder().into(), false);
        let mut client = used.assistant();
        // One less than the list takes in a minute, if each title counts
        for number in 0..58 {
            let fields = format!(r#""machine":"x","request":"snapshot","name":"{number}""#);
            client.refused(&fields, ErrorKind::NotAllowed);
        }
        client.refused(r#""machine":"x","request":"reset""#, ErrorKind::NotAllowed);
        let fields = format!(r#""machine":"{name}","request":"reset""#);
        client.refused(&fields, ErrorKind::NotAllowed);
        let answer = client.one("pause");
        assert!(
            matches!(
                answer,
                api::Answer::Error {
                    kind: ErrorKind::NotHere,
                    ..
                }
            ),
            "{name}: {answer:?}"
        );
    }
}

pub fn deeds_of_assistants_are_listed() {
    let used = Used::new("ai-deeds", "none");
    let mut client = used.assistant();
    let one = |request: &str| format!(r#""machine":"one",{request}"#);
    client.one("start");
    for _ in 0..3 {
        client.one("picture");
        client.reader.read_exact(&mut [0; 12]).unwrap();
    }
    client.ask(&one(r#""request":"type","text":"my secret""#));
    client.ask(&one(r#""request":"key","usage":4,"pressed":true"#));
    client.ask(&one(r#""request":"move-pointer","x":77,"y":99"#));
    client.refused(&one(NAMES_A_FILE), ErrorKind::NotAllowed);
    let elsewhere = r#""machine":"not-there","request":"reset""#;
    client.refused(elsewhere, ErrorKind::NotAllowed);
    client.refused(
        r#""machine":"two","request":"reset""#,
        ErrorKind::NotAllowed,
    );
    used.allow("one", &[Ability::See, Ability::Power]);
    client.refused(
        &one(r#""request":"snapshot","name":"Then\u0007""#),
        ErrorKind::NotAllowed,
    );
    client.one("resume");
    // Not worth a line
    client.one("follow");
    client.ask(r#""request":"machines""#);

    // Without a line, nothing happens. The last end may come after the answer, and would
    // make the file again.
    let is_over = |one: &AssistantDeed| one.deed == Deed::Resume && one.unknown == 0;
    wait_until(|| used.deeds().iter().any(is_over));
    let path = used.served._folder.preferences().api_folder();
    let path = path.with_file_name("assistants-log.jsonl");
    let aside = path.with_extension("aside");
    fs::rename(&path, &aside).unwrap();
    fs::create_dir(&path).unwrap();
    let message = client.refused(&one(r#""request":"pause""#), ErrorKind::NotAllowed);
    assert!(message.starts_with("the list of what assistants did cannot be written"));
    let mut person = used.served.person();
    assert_eq!(person.one("pause"), api::Answer::Done);
    fs::remove_dir(&path).unwrap();
    fs::rename(&aside, &path).unwrap();

    let Used { served, file, .. } = used;
    let Served { host, _folder, .. } = served;
    host.end();
    let mut deeds = file.deeds().unwrap();
    deeds.reverse();
    let short = |deed: &AssistantDeed| {
        assert_eq!(deed.program, "Test Program");
        let name = if deed.machine.is_empty() { "" } else { "One" };
        assert!(deed.name == name || deed.machine == "two" && deed.name == "Two");
        let counts = [deed.done, deed.failed, deed.unknown];
        (
            deed.deed,
            deed.machine.clone(),
            deed.refused.is_some(),
            counts,
        )
    };
    let found: Vec<_> = deeds.iter().map(short).collect();
    let expected = [
        (Deed::Start, "one", false, [1, 0, 0]),
        (Deed::See, "one", false, [3, 0, 0]),
        (Deed::Type, "one", false, [1, 0, 0]),
        (Deed::Use, "one", false, [2, 0, 0]),
        (Deed::Forbidden, "one", true, [0, 1, 0]),
        (Deed::Reset, "", true, [0, 1, 0]),
        (Deed::Reset, "two", true, [0, 1, 0]),
        (Deed::Snapshot, "one", true, [0, 1, 0]),
        // It was not paused.
        (Deed::Resume, "one", false, [0, 1, 0]),
    ];
    let expected = expected.map(|(deed, machine, no, counts)| (deed, machine.into(), no, counts));
    assert_eq!(found, expected);
    // Only of snapshots that somebody can find
    assert_eq!(deeds[7].about, None);
    let text = fs::read_to_string(&path).unwrap();
    for wrong in ["secret", "Then", "passwd", "win.ini", "not-there", "\\u"] {
        assert!(!text.contains(wrong), "{wrong}: {text}");
    }
    // Nowhere is a place for keys, positions or how long a text was.
    let beginning = [
        "id", "time", "program", "machine", "name", "deed", "about", "refused",
    ];
    let end = ["id", "until", "done", "failed", "unknown"];
    for line in text.lines() {
        let fields: serde_json::Map<_, _> = serde_json::from_str(line).unwrap();
        let has_only = |known: &[&str]| fields.keys().all(|key| known.contains(&&**key));
        assert!(has_only(&beginning) || has_only(&end), "{line}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

pub fn assistants_leave_room_for_the_person() {
    let used = Used::new("ai-room", "none");
    let mut all: Vec<_> = (0..8).map(|_| used.assistant()).collect();
    let mut late = used.stranger();
    late.refused(HELLO, ErrorKind::NotNow);
    assert_eq!(late.read(), None);
    let mut person = used.served.person();
    assert_eq!(person.one("start"), api::Answer::Done);
    all.pop();
    wait_until(|| {
        let mut client = used.stranger();
        matches!(client.ask(HELLO), api::Answer::Hello { .. })
    });
    assert_eq!(used.deeds(), []);
}
