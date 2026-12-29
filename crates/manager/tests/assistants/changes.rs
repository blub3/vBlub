//! What assistants change in the files of a machine: snapshots, settings and discs.

use super::*;
use vblub_manager::Forward;

/// Something about the machine "one"
fn about(fields: &str) -> String {
    format!(r#""machine":"one",{fields}"#)
}

fn describe(client: &mut Client) -> (Option<api::KnownSettings>, Option<Vec<api::KnownSnapshot>>) {
    match client.one("describe") {
        api::Answer::Description {
            settings,
            snapshots,
        } => (settings, snapshots),
        other => panic!("{other:?}"),
    }
}

impl Used {
    fn settings(&self) -> Settings {
        self.library.with_id("one").unwrap().settings.unwrap()
    }

    fn change(&self, change: impl FnOnce(&mut Settings)) {
        let entry = self.library.with_id("one").unwrap();
        let mut settings = entry.settings.clone().unwrap();
        change(&mut settings);
        self.library.change(&entry, &settings).unwrap();
    }

    /// The folder of discs, with one that is good, and one beside the folder
    pub fn choose_discs(&self) -> PathBuf {
        let folder = self.served._folder.0.join("discs");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Tools.iso"), [0; 4096]).unwrap();
        fs::write(folder.join("letter.txt"), "private").unwrap();
        fs::write(folder.join("../outside.iso"), "private").unwrap();
        let path = folder.to_str().unwrap().to_string();
        let preferences = self.served._folder.preferences();
        preferences.change(|all| all.files = Some(path)).unwrap();
        folder
    }
}

pub fn assistants_go_back_and_keep_everything() {
    let used = Used::new("ai-back", "none");
    let entry = used.library.with_id("one").unwrap();
    let add = used.library.add_disk(&entry, Disk::Growing, 1 << 20);
    add.unwrap();
    let mut client = used.assistant();
    let take = about(r#""request":"snapshot","name":"First""#);
    assert_eq!(client.ask(&take), api::Answer::Done);
    let back = about(r#""request":"go-back","snapshot":"First""#);
    let went = |changed, kept: Option<&str>| api::Answer::WentBack {
        changed,
        kept: kept.map(String::from),
        only_disks: false,
    };
    assert_eq!(client.ask(&back), went(false, None));
    // On, it cannot go back. Saved, it has something new, which is kept.
    assert_eq!(client.one("start"), api::Answer::Done);
    let message = client.refused(&back, ErrorKind::NotNow);
    assert!(message.contains("machine that is off"), "{message}");
    assert_eq!(client.one("suspend"), api::Answer::Done);
    let library = &used.library;
    wait_until(|| library.claim(&library.with_id("one").unwrap()).is_ok());
    // The memory of the saved one comes back later, too.
    let kept = "Before going back to First";
    assert_eq!(client.ask(&back), went(true, Some(kept)));
    let (_, snapshots) = describe(&mut client);
    let snapshots = snapshots.unwrap();
    let found: Vec<_> = snapshots
        .iter()
        .map(|one| (&*one.name, one.has_memory, one.is_automatic))
        .collect();
    // An automatic one would push out those of the person.
    assert_eq!(found, [("First", false, false), (kept, true, false)]);
    // The window shows it.
    let news = |served: &Served| {
        served
            .news
            .try_iter()
            .any(|(id, one)| id.is_empty() && matches!(one, HostNews::LibraryChanged))
    };
    assert!(news(&used.served));
    let message = client.refused(
        &about(r#""request":"go-back","snapshot":"Other""#),
        ErrorKind::Failed,
    );
    assert!(message.contains("Other"), "{message}");
    // Somebody holds it, such as another program.
    let claim = library.claim(&entry).unwrap();
    client.refused(&take.replace("First", "Second"), ErrorKind::Failed);
    drop(claim);

    // The last places are for the person here, too.
    for number in 0..38 {
        library.take_snapshot(&entry, &format!("{number}")).unwrap();
    }
    let message = client.refused(&back, ErrorKind::Failed);
    assert!(message.contains("for the person"), "{message}");
    let mut person = used.served.person();
    assert!(matches!(
        person.ask(&back),
        api::Answer::WentBack { changed: false, .. }
    ));

    let deeds = used.deeds();
    let one = deeds.iter().find(|one| {
        one.deed == Deed::GoBack && one.about.as_deref() == Some("First") && one.done > 0
    });
    assert!(one.is_some(), "{deeds:?}");
}

pub fn discs_come_back_only_with_their_switch() {
    let used = Used::new("ai-old-disc", "none");
    let entry = used.library.with_id("one").unwrap();
    let add = used.library.add_disk(&entry, Disk::Growing, 1 << 20);
    add.unwrap();
    let folder = used.choose_discs();
    let path = |name: &str| Some(folder.join(name).to_str().unwrap().to_string());
    let mut person = used.served.person();
    // With the memory, a snapshot brings the disc of its time back.
    for (name, disc) in [("Private", "../outside.iso"), ("Tools", "Tools.iso")] {
        used.change(|settings| settings.dvd = path(disc));
        assert_eq!(person.one("start"), api::Answer::Done);
        let take = about(&format!(r#""request":"snapshot","name":"{name}""#));
        assert_eq!(person.ask(&take), api::Answer::Done);
        assert_eq!(person.one("power-off"), api::Answer::Done);
        wait_until(|| used.library.claim(&entry).is_ok());
    }
    used.change(|settings| settings.dvd = None);

    let back = |name: &str| about(&format!(r#""request":"go-back","snapshot":"{name}""#));
    let mut client = used.assistant();
    used.allow("one", &[Ability::Snapshots, Ability::Power, Ability::Use]);
    for name in ["Private", "Tools"] {
        let message = client.refused(&back(name), ErrorKind::NotAllowed);
        assert!(message.contains("\"Settings and discs\""), "{message}");
        assert!(!message.contains(".iso"), "{message}");
        assert_eq!(used.settings().dvd, None);
    }
    // Only one that it could put into the drive itself
    used.allow("one", &Ability::ALL);
    let message = client.refused(&back("Private"), ErrorKind::NotAllowed);
    assert!(message.contains("only the person"), "{message}");
    assert!(!message.contains("outside"), "{message}");
    assert_eq!(used.settings().dvd, None);
    let went = client.ask(&back("Tools"));
    assert!(matches!(went, api::Answer::WentBack { changed: true, .. }));
    assert_eq!(used.settings().dvd, path("Tools.iso"));
}

pub fn assistants_change_only_some_settings() {
    let used = Used::new("ai-change", "none");
    let mut client = used.assistant();
    let change = |fields: &str| about(&format!(r#""request":"change-settings",{fields}"#));
    let old = used.settings();
    let all = change(
        r#""name":" New\u202e \nname","memory":512,"processor":"7400","internet":true,
        "forwards":[{"here":8080,"machine":80}],"disk":2,"second-disk":1"#,
    );
    let all = all.replace('\n', "");
    assert_eq!(client.ask(&all), api::Answer::Done);
    let expected = Settings {
        name: "New  name".into(),
        memory: 512,
        processor: Processor::Ppc7400,
        network: Network::Nat,
        forwards: vec![Forward {
            here: 8080,
            machine: 80,
        }],
        disk: Disk::Growing,
        second_disk: Disk::Growing,
        ..old.clone()
    };
    assert_eq!(used.settings(), expected);
    let (settings, _) = describe(&mut client);
    let settings = settings.unwrap();
    assert_eq!(settings.disk, Some(2 << 30));
    assert_eq!(settings.second_disk, Some(1 << 30));
    assert_eq!((settings.memory, settings.open), (512, false));
    assert_eq!(client.ask(&change(r#""disk":3"#)), api::Answer::Done);
    let size = describe(&mut client).0.unwrap().disk;
    assert_eq!(size, Some(3 << 30));

    // Nothing of it happens if a part is wrong.
    for (fields, part) in [
        (r#""memory":64,"disk":3"#, "only become larger"),
        (r#""memory":64,"second-disk":4000"#, "1 to 2048"),
        (r#""memory":4096"#, "the memory"),
        (r#""memory":64,"internet":false"#, "forwarded ports"),
        (r#""name":"Two","memory":64"#, "Two"),
    ] {
        let message = client.refused(&change(fields), ErrorKind::Failed);
        assert!(message.contains(part), "{message}");
        assert_eq!(used.settings(), expected);
    }
    for wrong in [
        r#""firmware":"/x""#,
        r#""memory":64,"gpu-rom":"/x""#,
        r#""network":"host""#,
        r#""shared-folder":"/x""#,
        r#""locked":false"#,
        r#""name":"x","dvd":"/etc/passwd""#,
    ] {
        client.refused(&change(wrong), ErrorKind::Invalid);
    }

    // The home network needs its own switch, and what vBlub allows at all.
    let open = change(r#""open":true"#);
    let more = change(r#""forwards":[{"here":8080,"machine":80},{"here":9090,"machine":22}]"#);
    let home = "192.168.77.0/24".parse().unwrap();
    used.change(|settings| settings.open_to = Some(home));
    let preferences = used.served._folder.preferences();
    let allow = |assistants, all| {
        used.file
            .change(|switches| switches.opens_machines = assistants)
            .unwrap();
        preferences
            .change(|preferences| preferences.allowed.home_network = all)
            .unwrap();
    };
    for (assistants, all) in [(false, false), (true, false), (false, true)] {
        allow(assistants, all);
        for request in [&open, &more] {
            let message = client.refused(request, ErrorKind::Failed);
            assert!(message.contains("home network"), "{message}");
        }
    }
    allow(true, true);
    assert_eq!(client.ask(&open), api::Answer::Done);
    assert_eq!(client.ask(&more), api::Answer::Done);
    let settings = used.settings();
    assert_eq!((settings.open_to, settings.forwards.len()), (Some(home), 2));
    allow(false, false);
    assert_eq!(client.ask(&change(r#""open":false"#)), api::Answer::Done);
    assert_eq!(used.settings().open_to, None);

    // What the person locks stays, and what is on, too.
    used.change(|settings| settings.locked = true);
    let less = change(r#""memory":64"#);
    let message = client.refused(&less, ErrorKind::Failed);
    assert!(message.contains("locked"), "{message}");
    used.change(|settings| settings.locked = false);
    assert_eq!(client.one("start"), api::Answer::Done);
    client.refused(&less, ErrorKind::NotNow);
    assert_eq!(client.one("suspend"), api::Answer::Done);
    wait_until(|| {
        used.library
            .claim(&used.library.with_id("one").unwrap())
            .is_ok()
    });
    let message = client.refused(&less, ErrorKind::Failed);
    assert!(message.contains("is saved"), "{message}");

    let deeds = used.deeds();
    let first = deeds
        .iter()
        .rev()
        .find(|one| one.deed == Deed::ChangeSettings);
    let expected = "memory 512 MB, processor 7400, internet on, disk 2 GB, second disk 1 GB, \
                    name \"New  name\", ports 8080:80";
    assert_eq!(first.unwrap().about.as_deref(), Some(expected));
}

pub fn assistants_insert_only_discs_of_the_folder() {
    let used = Used::new("ai-discs", "changes discs");
    let mut client = used.assistant();
    let insert = |name: &str| about(&format!(r#""request":"insert-disc","name":"{name}""#));
    let message = client.refused(&insert("Tools.iso"), ErrorKind::Failed);
    assert!(message.contains("has not chosen a folder"), "{message}");
    client.refused(&about(r#""request":"discs""#), ErrorKind::Failed);

    let folder = used.choose_discs();
    let expected = api::Answer::Discs {
        discs: vec![api::KnownDisc {
            name: "Tools.iso".into(),
            bytes: 4096,
        }],
        others: 0,
    };
    assert_eq!(client.one("discs"), expected);
    let place = folder.join("Tools.iso").to_str().unwrap().to_string();
    let quoted = place.replace('\\', r"\\");
    // First for a machine that is off, then for one that runs
    for is_on in [false, true] {
        assert_eq!(client.ask(&insert("Tools.iso")), api::Answer::Done);
        assert_eq!(used.settings().dvd.as_ref(), Some(&place));
        let disc = describe(&mut client).0.unwrap().disc;
        assert_eq!(disc.as_deref(), Some("Tools.iso"));
        for wrong in [
            "",
            "../outside.iso",
            "letter.txt",
            "./Tools.iso",
            "none.iso",
            &quoted,
        ] {
            let message = client.refused(&insert(wrong), ErrorKind::Failed);
            assert!(message.contains("no such disc"), "{message}");
            assert_eq!(used.settings().dvd.as_ref(), Some(&place));
        }
        assert_eq!(client.one("insert-disc"), api::Answer::Done);
        assert_eq!(used.settings().dvd, None);
        if !is_on {
            assert_eq!(client.one("start"), api::Answer::Done);
        }
    }
    // Many long names are not one line that nobody can read.
    for number in 0..400 {
        let name = format!("{number} {}.iso", "\u{e4}".repeat(100));
        fs::write(folder.join(name), "").unwrap();
    }
    match client.one("discs") {
        api::Answer::Discs { discs, others } => {
            assert!(discs.len() > 100 && others > 100);
            assert_eq!(discs.len() + others, 401);
        }
        other => panic!("{other:?}"),
    }
    let deeds = used.deeds();
    let one = deeds.iter().rev().find(|one| one.deed == Deed::InsertDisc);
    assert_eq!(one.unwrap().about.as_deref(), Some("Tools.iso"));
    assert!(deeds.iter().any(|one| one.deed == Deed::ListDiscs));
}

pub fn descriptions_leave_out_what_is_off() {
    let used = Used::new("ai-describes", "none");
    let folder = used.choose_discs();
    let disc = folder.join("Tools.iso").to_str().unwrap().to_string();
    used.change(|settings| settings.dvd = Some(disc));
    let mut client = used.assistant();
    for (abilities, has) in [
        (&Ability::ALL[..], [true, true]),
        (&[Ability::Settings], [true, false]),
        (&[Ability::Snapshots], [false, true]),
        (&[Ability::See, Ability::Use], [false, false]),
    ] {
        used.allow("one", abilities);
        let (settings, snapshots) = describe(&mut client);
        assert_eq!([settings.is_some(), snapshots.is_some()], has);
    }
    // No place of any file is in there.
    used.allow("one", &Ability::ALL);
    let id = client.send(&about(r#""request":"describe""#));
    let mut line = String::new();
    io::BufRead::read_line(&mut client.reader, &mut line).unwrap();
    assert!(line.contains(&format!("\"id\":{id}")) && line.contains("Tools.iso"));
    assert!(!line.contains(['/', '\\']), "{line}");
    for machine in ["two", "three", "../one"] {
        let fields = format!(r#""machine":"{machine}","request":"describe""#);
        client.refused(&fields, ErrorKind::NotAllowed);
    }
    // Nobody has to hear of that.
    assert!(used.deeds().is_empty());
    let mut person = used.served.person();
    let (settings, snapshots) = describe(&mut person);
    assert!(settings.is_some() && snapshots.is_some());
}
