//! Tests what assistants learn of others, and what they leave to them.

use super::*;

pub fn refusals_have_no_paths() {
    let used = Used::new("ai-paths", "none");
    let mut client = used.assistant();
    client.one("start");
    // Something is in the place of the folder for pictures, as if the disk were full.
    let entry = used.library.with_id("one").unwrap();
    let screen = entry.folder.join("run/screen");
    _ = fs::remove_dir_all(&screen);
    fs::write(&screen, "x").unwrap();
    let picture = client.refused(r#""machine":"one","request":"picture""#, ErrorKind::Failed);
    fs::remove_file(&screen).unwrap();
    client.one("power-off");
    fs::write(entry.folder.join("layers.json"), "x").unwrap();
    let start = client.refused(r#""machine":"one","request":"start""#, ErrorKind::Failed);
    // Nor the name of a file, which can be a private one.
    let whole = used.library.folder().to_str().unwrap();
    let above = used.library.folder().parent().unwrap().to_str().unwrap();
    for message in [picture, start] {
        assert!(
            !message.contains(whole) && !message.contains(above),
            "{message}"
        );
        assert!(message.contains("(a file)"), "{message}");
        assert!(
            !message.contains("screen") && !message.contains("layers"),
            "{message}"
        );
    }
    let mut person = used.served.person();
    let message = person.refused(r#""machine":"one","request":"start""#, ErrorKind::Failed);
    assert!(
        message.contains(used.library.folder().to_str().unwrap()),
        "{message}"
    );
}

pub fn texts_belong_to_who_types_them() {
    let used = Used::new("ai-texts", "types slowly");
    let (mut person, mut client) = (used.served.person(), used.assistant());
    person.one("start");
    person.one("follow");
    client.one("follow");
    let text = r#""machine":"one","request":"type","text":"secret""#;
    assert_eq!(person.ask(text), api::Answer::Done);
    // It stops only its own, and there is none.
    assert_eq!(client.one("stop-typing"), api::Answer::Done);
    client.refused(text, ErrorKind::Failed);
    let is_typed = |event: &api::Event| matches!(event, api::Event::Typed { .. });
    person.ask(r#""machine":"one","request":"scroll","steps":1"#);
    assert!(!person.events.iter().any(|(_, event)| is_typed(event)));
    person.one("stop-typing");
    person.wait_for(is_typed);
    client.ask(r#""request":"machines""#);
    assert!(!client.events.iter().any(|(_, event)| is_typed(event)));
    // It hears of the own end, and stops it.
    assert_eq!(client.ask(text), api::Answer::Done);
    client.one("stop-typing");
    client.wait_for(is_typed);
}

pub fn machines_have_one_name() {
    let used = Used::new("ai-names", "none");
    let mut client = used.assistant();
    for name in ["ONE", "One", "one ", "oNe"] {
        let fields = format!(r#""machine":"{name}","request":"follow""#);
        client.refused(&fields, ErrorKind::NotAllowed);
    }
    assert_eq!(client.one("follow"), api::Answer::Done);
}

pub fn silent_ones_keep_nobody_out() {
    let used = Used::new("ai-silent", "none");
    let mut early = used.assistant();
    // More than there are places, but not more at once than may wait for one
    let mut silent = vec![];
    for _ in 0..40 {
        silent.push(used.stranger());
        thread::sleep(Duration::from_millis(20));
    }
    // Whoever says hello has a place at once, and not only when the others must have said
    // it. Nobody who had one loses it.
    let mut person = used.stranger();
    let hello = HELLO.replace("assistant", "person");
    let answer = person.ask(&hello);
    assert!(matches!(answer, api::Answer::Hello { .. }), "{answer:?}");
    assert_eq!(person.one("start"), api::Answer::Done);
    assert_eq!(early.one("pause"), api::Answer::Done);
    drop(silent);
}

pub fn snapshots_are_left_for_the_person() {
    let used = Used::new("ai-places", "none");
    let entry = used.library.with_id("one").unwrap();
    used.library
        .add_disk(&entry, Disk::Growing, 1 << 20)
        .unwrap();
    for number in 0..39 {
        used.library
            .take_snapshot(&entry, &format!("{number}"))
            .unwrap();
    }
    let mut client = used.assistant();
    assert_eq!(client.one("start"), api::Answer::Done);
    let take = |name: &str| format!(r#""machine":"one","request":"snapshot","name":"{name}""#);
    // Names like those of automatic ones would take them away, and others mislead.
    let message = client.refused(&take("Automatic 4294967295"), ErrorKind::Failed);
    assert!(message.contains("automatic"), "{message}");
    let answer = client.ask(&take(r" A\u202eB\u2028C\u3164 "));
    assert_eq!(answer, api::Answer::Done);
    let all = used.library.snapshots(&entry).unwrap();
    assert_eq!(all.last().unwrap().name, "AB C");
    let message = client.refused(&take("One more"), ErrorKind::Failed);
    assert!(message.contains("for the person"), "{message}");
    let mut person = used.served.person();
    assert_eq!(person.ask(&take("One more")), api::Answer::Done);
}

pub fn starts_push_out_no_snapshots_of_the_person() {
    use vblub_manager::{Automatic, Often};
    let used = Used::new("ai-automatic", "none");
    let (library, id) = (&used.library, "one");
    let entry = library.with_id(id).unwrap();
    library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
    let (often, kept) = (Often::Start, 2);
    let automatic = Automatic { often, kept };
    library.set_automatic(&entry, Some(automatic)).unwrap();
    let start = |client: &mut Client| {
        assert_eq!(client.one("start"), api::Answer::Done);
        assert_eq!(client.one("power-off"), api::Answer::Done);
        wait_until(|| library.claim(&library.with_id(id).unwrap()).is_ok());
    };
    let names = || {
        let all = library.snapshots(&entry).unwrap().into_iter();
        all.map(|one| one.name).collect::<Vec<_>>()
    };
    let mut person = used.served.person();
    // With one switch, and not that for snapshots
    used.allow(id, &[Ability::Power]);
    let mut client = used.assistant();
    start(&mut person);
    // The first one keeps what the person did, and the others would push it out.
    for _ in 0..4 {
        start(&mut client);
        assert_eq!(names(), ["Automatic 1", "Automatic 2"]);
    }
    start(&mut person);
    assert_eq!(names(), ["Automatic 2", "Automatic 3"]);
    for _ in 0..2 {
        start(&mut client);
        assert_eq!(names(), ["Automatic 3", "Automatic 4"]);
    }
}

/// Otherwise an assistant could open a window for a password that nobody expects.
#[cfg(unix)]
pub fn only_the_person_starts_machines_with_real_disks() {
    use super::real_disks::{Fake, chosen};
    use std::sync::Arc;
    let used = Used::new("ai-password", "none");
    let entry = used.library.with_id("one").unwrap();
    let with_disk = Settings {
        real_disk: Some(chosen()),
        ..entry.settings.clone().unwrap()
    };
    used.library.change(&entry, &with_disk).unwrap();
    let disk = Fake::new(used.served._folder.0.join("disk"));
    used.served.host.use_computer(Arc::new(disk.clone()));
    let (mut person, mut client) = (used.served.person(), used.assistant());
    let mut refused = || {
        let start = r#""machine":"one","request":"start""#;
        let message = client.refused(start, ErrorKind::NotAllowed);
        assert!(message.contains("only the person"), "{message}");
        assert!(!message.contains("Old Disk"), "{message}");
        wait_until(|| used.library.claim(&entry).is_ok());
    };
    refused();
    assert_eq!(disk.opened(), 0);
    // Also if the person has given the password before
    assert_eq!(person.one("start"), api::Answer::Done);
    assert_eq!(person.one("power-off"), api::Answer::Done);
    wait_until(|| used.library.claim(&entry).is_ok());
    refused();
    // Continuing a suspended one opens the disk as well.
    assert_eq!(person.one("start"), api::Answer::Done);
    assert_eq!(person.one("suspend"), api::Answer::Done);
    wait_until(|| used.library.claim(&entry).is_ok());
    refused();
    assert_eq!(disk.opened(), 2);
    // While it is on, they use it as any other.
    assert_eq!(person.one("start"), api::Answer::Done);
    assert_eq!(client.one("pause"), api::Answer::Done);
    assert_eq!(client.one("resume"), api::Answer::Done);
    assert_eq!(client.one("power-off"), api::Answer::Done);
    wait_until(|| used.library.claim(&entry).is_ok());

    let entry = used.library.with_id("one").unwrap();
    let without = Settings {
        real_disk: None,
        ..with_disk
    };
    used.library.change(&entry, &without).unwrap();
    assert_eq!(client.one("start"), api::Answer::Done);
    assert_eq!(disk.opened(), 3);
}

pub fn bursts_are_taken_back() {
    let used = Used::new("ai-burst", "types slowly");
    let mut person = used.served.person();
    let (mut client, mut other) = (used.assistant(), used.assistant());
    person.one("follow");
    client.one("start");
    let button = r#""machine":"one","request":"pointer-button","button":1,"pressed":true"#;
    assert_eq!(other.ask(button), api::Answer::Done);
    // All in one piece, so that most of it waits when the switch goes off
    let key = |usage| format!(r#""request":"key","usage":{usage},"pressed":true"#);
    let text = r#""request":"type","text":"a""#.to_string();
    let burst = [key(4), text.clone(), key(5), text.clone(), key(6), text];
    let lines: String = (100..)
        .zip(&burst)
        .map(|(id, fields)| format!("{{\"id\":{id},\"machine\":\"one\",{fields}}}\n"))
        .collect();
    client.writer.write_all(lines.as_bytes()).unwrap();
    used.allow("one", &[Ability::See]);
    let begin = Instant::now();
    for _ in &burst {
        client.answer();
    }
    // Everything has its answer, so nothing new begins, and what did must end.
    let mut held = vec![];
    let mut texts = 0;
    let mut note = |event: &api::Event| {
        match event {
            api::Event::Serial { text, .. } => {
                if let Some(what) = text.strip_suffix("pressed: true }") {
                    held.push(what.to_string());
                } else if let Some(what) = text.strip_suffix("pressed: false }") {
                    held.retain(|one| one != what);
                } else if text.starts_with('[') {
                    texts += 1;
                }
            }
            api::Event::Typed { .. } => texts -= 1,
            _ => {}
        }
        (held.is_empty(), texts)
    };
    // The button was pressed before, so this begins with something held.
    person.wait_for(|event| !note(event).0);
    person.wait_for(|event| note(event) == (true, 0));
    let time = begin.elapsed();
    assert!(time < Duration::from_secs(10), "{time:?}");
    client.refused(
        r#""machine":"one","request":"stop-typing""#,
        ErrorKind::NotAllowed,
    );
    other.refused(button, ErrorKind::NotAllowed);
    person.ask(r#""request":"machines""#);
    for (_, event) in std::mem::take(&mut person.events) {
        assert_eq!(note(&event), (true, 0), "{event:?}");
    }
}

/// The name of a disk comes from whoever made it, and the password window belongs to the
/// person.
#[cfg(unix)]
pub fn real_disks_are_left_to_the_person() {
    use super::real_disks::{Fake, chosen};
    use std::sync::Arc;
    use vblub_manager::{DiskEvent, RealDiskState};

    let used = Used::new("ai-disk", "none");
    let entry = used.library.with_id("one").unwrap();
    let settings = Settings {
        real_disk: Some(chosen()),
        ..entry.settings.clone().unwrap()
    };
    used.library.change(&entry, &settings).unwrap();
    let disk = Fake::new(used.served._folder.0.join("disk"));
    used.served.host.use_computer(Arc::new(disk.clone()));
    let (mut person, mut client) = (used.served.person(), used.assistant());
    person.one("follow");
    client.one("follow");
    assert_eq!(person.one("start"), api::Answer::Done);
    let mut wait_for = |wanted: RealDiskState| {
        person.wait_for(
            |event| matches!(event, api::Event::RealDisk { state, .. } if *state == wanted),
        );
    };
    wait_for(RealDiskState::There);
    disk.fails("no password for Old Disk (2 MB)");
    disk.happens(DiskEvent::Gone);
    wait_for(RealDiskState::Missing);
    client.wait_for(|event| {
        let state = MachineState::Paused;
        *event == api::Event::State { state }
    });

    let opened = disk.opened();
    let one = |request: &str| format!(r#""machine":"one","request":"{request}""#);
    let sentence = "something is wrong with the real disk of the machine, and only the person \
                    can help";
    for request in ["resume", "suspend", "reset"] {
        let message = client.refused(&one(request), ErrorKind::Failed);
        assert_eq!(message, sentence, "{request}");
    }
    client.refused(&one("go-on-without-real-disk"), ErrorKind::NotAllowed);
    // Nothing has opened a window.
    assert_eq!(disk.opened(), opened);
    let message = person.refused(&one("suspend"), ErrorKind::Failed);
    assert!(message.contains("Old Disk (2 MB)"), "{message}");
    person.refused(&one("resume"), ErrorKind::Failed);
    assert_eq!(disk.opened(), opened + 1);

    let state = |client: &mut Client| match client.ask(FREE[0]) {
        api::Answer::Machines { machines } => machines[0].real_disk,
        other => panic!("{other:?}"),
    };
    assert_eq!(state(&mut person), Some(RealDiskState::Missing));
    assert_eq!(state(&mut client), None);

    assert_eq!(client.one("power-off"), api::Answer::Done);
    client.wait_for(|event| matches!(event, api::Event::Ended { .. }));
    client.refused(&one("start"), ErrorKind::NotAllowed);
    let is_told = |event: &api::Event| matches!(event, api::Event::RealDisk { .. });
    assert!(!client.events.iter().any(|(_, event)| is_told(event)));
}
