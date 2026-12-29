//! Machines that assistants make, copy and delete, and the trash.

use super::*;

const CREATE: &str = r#""request":"create-machine","name":"New","system":"mac-os-9""#;

fn created(client: &mut Client, fields: &str) -> String {
    match client.ask(fields) {
        api::Answer::Created { machine } => machine,
        other => panic!("{fields}: {other:?}"),
    }
}

fn copy(client: &mut Client, machine: &str, name: &str) -> String {
    let fields = format!(r#""machine":"{machine}","request":"copy-machine","name":"{name}""#);
    created(client, &fields)
}

impl Used {
    fn switch(&self, change: impl FnOnce(&mut AssistantSettings)) {
        self.file.change(change).unwrap();
    }

    fn known(&self, client: &mut Client) -> (Vec<(String, Abilities)>, usize) {
        match client.ask(FREE[1]) {
            api::Answer::AllMachines { machines, others } => {
                let machines = machines.into_iter().map(|one| (one.machine, one.may));
                (machines.collect(), others)
            }
            other => panic!("{other:?}"),
        }
    }
}

pub fn assistants_make_machines_within_limits() {
    let used = Used::new("ai-create", "none");
    let mut client = used.assistant();
    let message = client.refused(CREATE, ErrorKind::NotAllowed);
    assert!(message.contains("\"Create machines\" is off"), "{message}");
    used.switch(|all| all.creates = true);
    client.refused(&format!(r#""machine":"one",{CREATE}"#), ErrorKind::Invalid);
    assert_eq!(created(&mut client, CREATE), "new");
    let entry = used.library.with_id("new").unwrap();
    let settings = entry.settings.clone().unwrap();
    let one = used.library.with_id("one").unwrap().settings.unwrap();
    let mac_address = settings.mac_address;
    let expected = Settings {
        memory: 256,
        processor: Processor::Ppc7400,
        mac_address,
        ..Settings::new("New".into(), System::MacOs9, one.firmware)
    };
    assert_eq!(settings, expected);
    assert_eq!(used.library.disk_sizes(&entry), [Some(10 << 30), None]);
    assert!(
        used.library
            .assistants(&entry)
            .unwrap()
            .is_made_by_assistant()
    );

    // The person has to allow it, or everything with such machines.
    let one = ("one".to_string(), abilities(&Ability::ALL));
    assert_eq!(used.known(&mut client), (vec![one.clone()], 2));
    used.switch(|all| all.uses_own = true);
    let new = ("new".to_string(), abilities(&Ability::ALL));
    assert_eq!(used.known(&mut client), (vec![new, one], 1));

    // The internet and discs belong to another switch, also here.
    let connected = CREATE.replace("New", "Connected") + r#","internet":true"#;
    let with_disc = CREATE.replace("New", "Disc") + r#","disc":"Tools.iso""#;
    let without: Vec<_> = Ability::ALL
        .into_iter()
        .filter(|one| *one != Ability::Settings)
        .collect();
    used.allow_all(&without);
    for fields in [&connected, &with_disc] {
        let message = client.refused(fields, ErrorKind::NotAllowed);
        assert!(
            message.contains("\"Settings and discs\" is off"),
            "{message}"
        );
    }
    used.allow_all(&Ability::ALL);
    client.refused(&with_disc, ErrorKind::Failed);
    let discs = used.choose_discs();
    let settings = |id: &str| used.library.with_id(id).unwrap().settings.unwrap();
    let id = created(&mut client, &with_disc);
    let path = discs.canonicalize().unwrap().join("Tools.iso");
    let dvd = settings(&id).dvd.unwrap();
    assert_eq!(Path::new(&dvd).canonicalize().unwrap(), path);
    let id = created(&mut client, &connected);
    assert_eq!(settings(&id).network, Network::Nat);

    // Nothing is left of what fails.
    let count = || used.library.list().unwrap().len();
    let before = count();
    for wrong in [
        CREATE.into(),
        CREATE.replace("New", "Small") + r#","disk":0"#,
        CREATE.replace("New", "Large") + r#","memory":4096"#,
        CREATE.replace("New", "Out") + r#","disc":"../outside.iso""#,
    ] {
        client.refused(&wrong, ErrorKind::Failed);
    }
    client.refused(
        &(CREATE.to_string() + r#","firmware":"/a""#),
        ErrorKind::Invalid,
    );
    assert_eq!(count(), before);

    // Three are there already.
    for number in 3..20 {
        copy(&mut client, "new", &format!("Copy {number}"));
    }
    for fields in [
        CREATE.replace("New", "One more"),
        r#""machine":"one","request":"copy-machine","name":"One more""#.into(),
    ] {
        let message = client.refused(&fields, ErrorKind::Failed);
        assert!(
            message.contains("20 machines that assistants made"),
            "{message}"
        );
    }
    // The person can have more.
    let mut person = used.served.person();
    let id = created(&mut person, &CREATE.replace("New", "Of the person"));
    let entry = used.library.with_id(&id).unwrap();
    assert!(!own_file(&entry).exists());

    wait_until(|| {
        used.deeds().iter().any(|one| {
            let what = (one.deed, &*one.machine, one.about.as_deref());
            what == (Deed::CreateMachine, "", Some("New")) && one.done == 1
        })
    });
    let deeds = used.deeds();
    let refused = deeds.iter().find(|one| one.refused.is_some()).unwrap();
    assert!(
        refused.refused.as_ref().unwrap().contains("is off"),
        "{refused:?}"
    );
}

pub fn copies_show_no_more_than_the_original() {
    let used = Used::new("ai-copy", "none");
    let entry = used.library.with_id("one").unwrap();
    let add = used.library.add_disk(&entry, Disk::Growing, 1 << 20);
    add.unwrap();
    used.switch(|all| {
        all.creates = true;
        all.uses_own = true;
    });
    let mut client = used.assistant();
    let of =
        |machine: &str| format!(r#""machine":"{machine}","request":"copy-machine","name":"No""#);
    // Not one that it may not use, and nobody learns that it is there.
    let [two, three] = ["two", "three"].map(|machine| {
        let message = client.refused(&of(machine), ErrorKind::NotAllowed);
        message.replace(machine, "")
    });
    assert_eq!(two, three);

    used.allow("one", &[Ability::Power, Ability::See]);
    let first = copy(&mut client, "one", "First");
    // Whatever the person allows for the original later
    used.allow("one", &Ability::ALL);
    let second = copy(&mut client, &first, "Second");
    let expected = abilities(&[
        Ability::See,
        Ability::Power,
        Ability::Snapshots,
        Ability::Delete,
    ]);
    let (machines, _) = used.known(&mut client);
    for id in [&first, &second] {
        let found = machines.iter().find(|(machine, _)| machine == id);
        assert_eq!(found.unwrap().1, expected);
    }
    // Only the person allows more.
    used.allow(&first, &Ability::ALL);
    let third = copy(&mut client, &first, "Third");
    let (machines, _) = used.known(&mut client);
    let found = machines.iter().find(|(machine, _)| *machine == third);
    assert_eq!(found.unwrap().1, abilities(&Ability::ALL));

    // It has to be off.
    assert_eq!(client.one("start"), api::Answer::Done);
    let message = client.refused(&of("one"), ErrorKind::NotNow);
    assert!(message.contains("machine that is off"), "{message}");
    assert_eq!(client.one("suspend"), api::Answer::Done);
    let library = &used.library;
    wait_until(|| library.claim(&library.with_id("one").unwrap()).is_ok());
    let message = client.refused(&of("one"), ErrorKind::Failed);
    assert!(message.contains("the machine is saved"), "{message}");
}

pub fn assistants_empty_the_trash_only_if_they_know_it() {
    let used = Used::new("ai-trash", "none");
    used.allow("two", &[Ability::See]);
    let mut client = used.assistant();
    let delete = |machine: &str| format!(r#""machine":"{machine}","request":"delete-machine""#);
    let empty = |count: usize| format!(r#""request":"empty-trash","count":{count}"#);
    client.refused(&delete("two"), ErrorKind::NotAllowed);
    client.refused(&empty(0), ErrorKind::NotAllowed);

    // Neither one that is on nor a locked one
    assert_eq!(client.one("start"), api::Answer::Done);
    client.refused(&delete("one"), ErrorKind::NotNow);
    assert_eq!(client.one("power-off"), api::Answer::Done);
    let library = &used.library;
    let entry = library.with_id("one").unwrap();
    wait_until(|| library.claim(&entry).is_ok());
    let lock = |locked| {
        let old = library.with_id("one").unwrap().settings.unwrap();
        library.change(&entry, &Settings { locked, ..old }).unwrap();
    };
    lock(true);
    let message = client.refused(&delete("one"), ErrorKind::Failed);
    assert!(message.contains("locked"), "{message}");
    lock(false);
    assert_eq!(client.ask(&delete("one")), api::Answer::Done);
    library.with_id("one").unwrap_err();
    let trash = library.trash().unwrap();
    assert_eq!(trash.len(), 1);
    assert!(!trash[0].path.join("assistants.json").exists());

    used.switch(|all| all.empties_trash = true);
    // The person deletes something, too, whose name is not for assistants.
    library.delete(&library.with_id("two").unwrap()).unwrap();
    let message = client.refused(&empty(1), ErrorKind::Failed);
    assert!(
        message.contains("are 2 things in the trash and not 1"),
        "{message}"
    );
    assert!(!message.contains("Two"), "{message}");
    assert_eq!(library.trash().unwrap().len(), 2);
    assert_eq!(client.ask(&empty(2)), api::Answer::Done);
    assert_eq!(library.trash(), Ok(vec![]));
    assert_eq!(client.ask(&empty(0)), api::Answer::Done);

    // Their ends come a little later.
    let is_done = |deed: Deed, machine: &str, about: Option<&str>| {
        used.deeds().iter().any(|one| {
            let what = (one.deed, &*one.machine, one.about.as_deref());
            what == (deed, machine, about) && one.done == 1
        })
    };
    wait_until(|| is_done(Deed::DeleteMachine, "one", None));
    wait_until(|| is_done(Deed::EmptyTrash, "", Some("2 things")));
}
