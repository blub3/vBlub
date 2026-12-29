//! Compares docs/API.md with the program, so that it cannot get old unnoticed.

use serde_json::Value;
use std::{collections::BTreeSet, fs};
use vblub_control::{ErrorKind, MAX_LINE, MachineState, to_line};
use vblub_manager::{
    Openness,
    api::{Answer, Event, HostMessage, PROTOCOL, Request, parse_request},
};

/// The names of all variants, and which one something is. With a variant that is
/// missing here, this does not compile: add it, then the tests ask for it in the
/// document.
macro_rules! names {
    ($all:ident, $name_of:ident, $kind:ident: $($variant:ident $name:literal),+ $(,)?) => {
        const $all: &[&str] = &[$($name),+];

        fn $name_of(one: &$kind) -> &'static str {
            match one {
                $($kind::$variant { .. } => $name,)+
                $kind::Unknown => panic!("the program does not know it"),
            }
        }
    };
}

names!(REQUESTS, name_of_request, Request:
    Hello "hello",
    Machines "machines",
    AllMachines "all-machines",
    Follow "follow",
    Start "start",
    Pause "pause",
    Resume "resume",
    Reset "reset",
    ShutDown "shut-down",
    Suspend "suspend",
    PowerOff "power-off",
    Snapshot "snapshot",
    Key "key",
    ReleaseKeys "release-keys",
    MovePointer "move-pointer",
    MovePointerBy "move-pointer-by",
    PointerButton "pointer-button",
    Scroll "scroll",
    Type "type",
    StopTyping "stop-typing",
    Mute "mute",
    Serial "serial",
    ChangeDisc "change-disc",
    GoOnWithoutRealDisk "go-on-without-real-disk",
    GoBack "go-back",
    Describe "describe",
    ChangeSettings "change-settings",
    Discs "discs",
    InsertDisc "insert-disc",
    CreateMachine "create-machine",
    CopyMachine "copy-machine",
    DeleteMachine "delete-machine",
    EmptyTrash "empty-trash",
    Picture "picture",
    LookAgain "look-again",
);

names!(ANSWERS, name_of_answer, Answer:
    Done "done",
    Hello "hello",
    Machines "machines",
    AllMachines "all-machines",
    Description "description",
    WentBack "went-back",
    Discs "discs",
    Created "created",
    Picture "picture",
    Error "error",
);

names!(EVENTS, name_of_event, Event:
    Begun "begun",
    State "state",
    Ended "ended",
    Openness "openness",
    Muted "muted",
    DiscChanged "disc-changed",
    RealDisk "real-disk",
    Restarted "restarted",
    Usage "usage",
    PictureSize "picture-size",
    PointerKind "pointer-kind",
    Typed "typed",
    Serial "serial",
    Error "error",
    Closing "closing",
    GoingOn "going-on",
);

names!(STATES, name_of_state, MachineState:
    Running "running",
    Paused "paused",
    Off "off",
    Failed "failed",
);

names!(ERRORS, name_of_error, ErrorKind:
    Malformed "malformed",
    TooLong "too-long",
    UnknownRequest "unknown-request",
    Invalid "invalid",
    NotNow "not-now",
    // Only a machine's process says these, to its manager.
    NotSaved "not-saved",
    OnlyHere "only-here",
    TooLate "too-late",
    Failed "failed",
    NotAllowed "not-allowed",
    NotHere "not-here",
);

fn name_of_openness(openness: &Openness) -> &'static str {
    match openness {
        Openness::Private => "private",
        Openness::Closed => "closed",
        Openness::Open => "open",
        Openness::StillOpen(_) => "still-open",
    }
}

fn document() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/API.md");
    fs::read_to_string(path).unwrap()
}

/// The lines in all blocks of this language
fn examples<'a>(document: &'a str, language: &str) -> Vec<&'a str> {
    let mut lines = document.lines();
    let mut found = vec![];
    while let Some(line) = lines.next() {
        if let Some(own) = line.strip_prefix("```") {
            let block = lines.by_ref().take_while(|line| *line != "```");
            if own == language {
                found.extend(block);
            } else {
                block.for_each(drop);
            }
        }
    }
    found
}

#[test]
fn examples_are_what_the_program_says_and_understands() {
    let document = document();
    let [mut requests, mut answers, mut events] = [(); 3].map(|()| BTreeSet::new());
    let mut described = BTreeSet::new();
    for line in examples(&document, "json") {
        // Those of the document are complete only on the other systems.
        let on_windows = line.replace("\"/home/", "\"C:/home/");
        let line = if cfg!(windows) { &on_windows } else { line };
        let example: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        let again = if example.get("request").is_some() {
            let message =
                parse_request(line.as_bytes()).unwrap_or_else(|e| panic!("{line}: {e:?}"));
            requests.insert(name_of_request(&message.request));
            if let Request::Hello { protocol, .. } = message.request {
                assert_eq!(protocol, PROTOCOL);
            }
            to_line(&message)
        } else {
            let message = serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
            match &message {
                HostMessage::Answer { answer, .. } => {
                    answers.insert(name_of_answer(answer));
                    if let Answer::Error { kind, .. } = answer {
                        described.insert(name_of_error(kind));
                    }
                }
                HostMessage::Event { event, .. } => {
                    events.insert(name_of_event(event));
                    match event {
                        Event::State { state } => _ = described.insert(name_of_state(state)),
                        Event::Openness { openness } => {
                            described.insert(name_of_openness(openness));
                        }
                        _ => {}
                    }
                }
            }
            to_line(&message)
        };
        // Otherwise, the example has a field that does not exist.
        let again: Value = serde_json::from_slice(&again.unwrap()).unwrap();
        assert_eq!(again, example, "{line}");
    }
    assert_eq!(requests, REQUESTS.iter().copied().collect());
    assert_eq!(answers, ANSWERS.iter().copied().collect());
    assert_eq!(events, EVENTS.iter().copied().collect());
    for name in described {
        assert!(document.contains(&format!("`{name}`")), "{name}");
    }
}

#[test]
fn everything_is_described() {
    let document = document();
    for name in REQUESTS.iter().chain(EVENTS) {
        assert!(document.contains(&format!("**`{name}`**")), "{name}");
    }
    for name in STATES {
        assert!(document.contains(&format!("`{name}`")), "{name}");
    }
    for name in ERRORS
        .iter()
        .filter(|name| !["not-saved", "only-here", "too-late"].contains(name))
    {
        assert!(document.contains(&format!("\n| `{name}` |")), "{name}");
    }
    assert!(document.contains(&format!("| {MAX_LINE} bytes |")));
    assert!(!examples(&document, "python").is_empty());
}
