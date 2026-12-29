//! Tests what becomes of requests that wait when somebody switches off what they need.

use super::*;

const SNAPSHOT: &str = r#""request":"snapshot","name":"Busy""#;
const TEXT: &str = r#""request":"type","text":"ls""#;
const PRESS: &str = r#""request":"key","usage":227,"pressed":true"#;

/// A machine with a disk, so that it can have snapshots, and an assistant that has
/// started it
fn begin(name: &str, faults: &str) -> (Used, Entry, Client) {
    let used = Used::new(name, faults);
    let entry = used.library.with_id("one").unwrap();
    let size = 1 << 20;
    used.library.add_disk(&entry, Disk::Growing, size).unwrap();
    let mut client = used.assistant();
    assert_eq!(client.one("start"), api::Answer::Done);
    (used, entry, client)
}

/// All in one write, as fast as anybody can be
fn send(client: &mut Client, all: &[(u64, &str)]) {
    let line =
        |(id, request): &(u64, &str)| format!("{{\"id\":{id},\"machine\":\"one\",{request}}}\n");
    let text: String = all.iter().map(line).collect();
    client.writer.write_all(text.as_bytes()).unwrap();
}

pub fn waiting_requests_end_with_their_switch() {
    let (used, entry, mut client) = begin("wait-all", "none");
    let names: Vec<_> = (0..12)
        .map(|n| format!(r#""request":"snapshot","name":"s{n}""#))
        .collect();
    let mut all: Vec<_> = (10..).zip(names.iter().map(|name| &**name)).collect();
    all.push((50, r#""request":"power-off""#));
    send(&mut client, &all);
    // All were heard. What is only read after the switch is refused, and not in the list.
    wait_until(|| used.deeds().iter().any(|one| one.deed == Deed::PowerOff));
    assert_eq!(client.answer().1, api::Answer::Done);
    let count = || used.library.snapshots(&entry).unwrap().len();
    // The person does not wait for all of them.
    let mut person = used.served.person();
    assert_eq!(person.one("pause"), api::Answer::Done);
    let before = count();
    assert!(before < 8, "{before}");
    used.file.switch_off().unwrap();
    while client.read().is_some() {}
    // What was at the machine at that moment is finished, and nothing else begins.
    assert_eq!(person.one("resume"), api::Answer::Done);
    let after = count();
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(count(), after);
    assert_eq!(used.library.condition(&entry), Ok(Condition::InUse));
    let deeds = used.deeds();
    let of = |deed: Deed| deeds.iter().filter(move |one| one.deed == deed);
    let done: u32 = of(Deed::Snapshot).map(|one| one.done).sum();
    let failed: u32 = of(Deed::Snapshot).map(|one| one.failed).sum();
    assert_eq!((done as usize, done + failed), (after, 12));
    let off = of(Deed::PowerOff).next().unwrap();
    assert_eq!([off.done, off.failed, off.unknown], [0, 1, 0]);
}

pub fn waiting_requests_are_decided_again() {
    let (used, entry, mut client) = begin("wait-again", "none");
    let names: Vec<_> = (0..6)
        .map(|n| format!(r#""request":"snapshot","name":"s{n}""#))
        .collect();
    let mut all: Vec<_> = (10..).zip(names.iter().map(|name| &**name)).collect();
    all.push((50, r#""request":"power-off""#));
    send(&mut client, &all);
    // It was allowed, and waits.
    wait_until(|| used.deeds().iter().any(|one| one.deed == Deed::PowerOff));
    used.allow("one", &[Ability::Snapshots]);
    for _ in &all {
        // What does not wait any more can overtake the others.
        match client.answer() {
            (Some(50), api::Answer::Error { kind, .. }) => assert_eq!(kind, ErrorKind::NotAllowed),
            (Some(10..=15), answer) => assert_eq!(answer, api::Answer::Done),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(used.library.condition(&entry), Ok(Condition::InUse));
}

/// Whether the machine still types or holds a key for an assistant, after all that
/// it said until now
fn what_is_left(person: &mut Client) -> (bool, bool) {
    // Its own key is the last one.
    person.ask(r#""machine":"one","request":"key","usage":9,"pressed":false"#);
    let (mut types, mut holds, mut is_end) = (false, false, false);
    while !is_end {
        person.wait_for(|event| {
            match event {
                api::Event::Serial { port: 0, text } if text.starts_with("[[") => types = true,
                api::Event::Typed { .. } => types = false,
                api::Event::Serial { port: 1, text } => {
                    holds |= text.contains("usage: 227, pressed: true");
                    holds &= !text.contains("usage: 227, pressed: false");
                    is_end = text.contains("usage: 9,");
                }
                _ => return false,
            }
            true
        });
    }
    (types, holds)
}

pub fn nothing_is_typed_or_held_without_a_switch() {
    let stop = r#""request":"stop-typing""#;
    let (pause, resume) = (r#""request":"pause""#, r#""request":"resume""#);
    let all = [
        ("text", vec![TEXT, stop, TEXT]),
        ("late-text", vec![SNAPSHOT, TEXT]),
        ("key", vec![SNAPSHOT, PRESS]),
        ("paused", vec![pause, resume, PRESS]),
    ];
    for (name, requests) in all {
        for ends in [false, true] {
            let name = format!("left-{name}-{ends}");
            let (used, _, mut client) = begin(&name, "types slowly");
            let mut person = used.served.person();
            person.one("follow");
            let numbered: Vec<_> = (10..).zip(requests.iter().copied()).collect();
            send(&mut client, &numbered);
            for _ in &requests {
                assert_eq!(client.answer().1, api::Answer::Done, "{name}");
            }
            if ends {
                drop(client);
            } else {
                used.allow("one", &[Ability::See]);
            }
            // The look comes every 500 ms.
            thread::sleep(Duration::from_millis(1500));
            assert_eq!(what_is_left(&mut person), (false, false), "{name}");
        }
    }
}

pub fn ends_belong_to_their_requests() {
    let (used, _, mut client) = begin("wait-ids", "none");
    let (reset, resume) = (r#""request":"reset""#, r#""request":"resume""#);
    // The same number twice; the last one fails, because nothing is paused.
    send(&mut client, &[(50, SNAPSHOT), (7, reset), (7, resume)]);
    for _ in 0..3 {
        client.answer();
    }
    let Used { served, file, .. } = used;
    let Served { host, _folder, .. } = served;
    host.end();
    let deeds = file.deeds().unwrap();
    let ends = |wanted: Deed| {
        let deed = deeds.iter().find(|one| one.deed == wanted).unwrap();
        [deed.done, deed.failed, deed.unknown]
    };
    assert_eq!(ends(Deed::Reset), [1, 0, 0]);
    assert_eq!(ends(Deed::Resume), [0, 1, 0]);
}
