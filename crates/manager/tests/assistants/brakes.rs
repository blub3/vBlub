//! Tests that switching assistants off works whatever is in the way.

use super::*;

/// The result, if it comes in time. Whoever waits without an end stays behind.
#[cfg(unix)]
#[track_caller]
fn soon<T: Send + 'static>(what: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, result) = mpsc::channel();
    thread::spawn(move || _ = sender.send(what()));
    let result = result.recv_timeout(Duration::from_secs(10));
    result.expect("it waits for something in the way")
}

/// Waits for whoever opens it, unless they say that they do not want that.
#[cfg(unix)]
fn pipe(path: &Path) {
    _ = fs::remove_file(path);
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

#[cfg(unix)]
pub fn pipes_stop_no_switch() {
    let used = Used::new("ai-pipes", "none");
    used.allow("two", &Ability::ALL);
    let two = used.library.with_id("two").unwrap();
    let (mut person, mut client) = (used.served.person(), used.assistant());
    person.one("follow");
    client.one("start");
    // So that it is looked at all the time
    client.ask(r#""machine":"two","request":"follow""#);
    let press = r#""machine":"one","request":"key","usage":227,"pressed":true"#;
    assert_eq!(client.ask(press), api::Answer::Done);
    let switches = own_file(&two);
    pipe(&switches);
    thread::sleep(Duration::from_millis(800));
    // Somebody else learns of the machine that can still be used.
    let follow = r#""machine":"two","request":"follow""#;
    let mut other = used.assistant();
    other.refused(follow, ErrorKind::NotAllowed);
    match other.ask(r#""request":"machines""#) {
        api::Answer::Machines { machines } => assert_eq!(machines.len(), 1),
        answer => panic!("{answer:?}"),
    }
    let file = used.file.clone();
    soon(move || file.switch_off()).unwrap();
    person.wait_for(|event| match event {
        api::Event::Serial { text, .. } => text == "Key { usage: 227, pressed: false }",
        _ => false,
    });
    // Also the switch of the machine itself, whatever has the name of its file
    let off = || {
        let (folder, entry) = (used.library.folder().to_path_buf(), two.clone());
        soon(move || {
            let library = Library::open(&folder).unwrap();
            library.set_assistants(&entry, &AssistantChoice::default())
        })
    };
    assert_eq!(off(), Ok(()));
    assert!(!switches.exists());
    std::os::unix::fs::symlink(own_file(&used.library.with_id("one").unwrap()), &switches).unwrap();
    used.allow_all(&Ability::ALL);
    let mut other = used.assistant();
    assert_eq!(other.one("follow"), api::Answer::Done);
    other.refused(follow, ErrorKind::NotAllowed);
    assert_eq!(off(), Ok(()));
    assert!(!switches.is_symlink());
    // The file that keeps two programs apart
    pipe(Path::new(&files::lock_file(
        used.served
            ._folder
            .preferences()
            .api_folder()
            .with_file_name("assistants.json")
            .to_str()
            .unwrap(),
    )));
    let file = used.file.clone();
    soon(move || file.switch_off()).unwrap();
    assert!(!used.file.read().unwrap().is_on);
}

pub fn leftovers_stop_no_switch() {
    let used = Used::new("ai-leftovers", "none");
    let one = used.library.with_id("one").unwrap();
    let mut client = used.assistant();
    let new = own_file(&one).with_file_name("assistants.json.new");
    let block = || fs::create_dir_all(new.join("something")).unwrap();
    block();
    // Allowing something needs the place, and says so.
    let less = on(&[Ability::See]);
    assert!(used.library.set_assistants(&one, &less).is_err());
    assert_eq!(client.one("follow"), api::Answer::Done);
    let off = AssistantChoice::default();
    assert_eq!(used.library.set_assistants(&one, &off), Ok(()));
    let follow = r#""machine":"one","request":"follow""#;
    client.refused(follow, ErrorKind::NotAllowed);
    // A template and the trash begin without switches as well.
    fs::remove_dir_all(&new).unwrap();
    used.allow("one", &Ability::ALL);
    block();
    used.library.set_template(&one, true).unwrap();
    assert!(!own_file(&one).exists());
    used.library.set_template(&one, false).unwrap();
    used.library.delete(&one).unwrap();
}

pub fn decisions_get_not_old() {
    let used = Used::new("ai-old", "none");
    let entry = used.library.with_id("one").unwrap();
    let mut client = used.assistant();
    assert_eq!(client.one("start"), api::Answer::Done);
    // As if the disk were slow
    let list = used.served._folder.preferences().api_folder();
    let list = list.with_file_name("assistants-log.jsonl");
    let lock = files::lock_file(list.to_str().unwrap());
    let lock = fs::File::options().write(true).open(lock).unwrap();
    lock.lock().unwrap();
    let power_off = r#""machine":"one","request":"power-off""#;
    client.send(power_off);
    thread::sleep(Duration::from_millis(300));
    used.allow("one", &[Ability::See]);
    drop(lock);
    match client.answer().1 {
        api::Answer::Error { kind, .. } => assert_eq!(kind, ErrorKind::NotAllowed),
        answer => panic!("{answer:?}"),
    }
    assert_eq!(used.library.condition(&entry), Ok(Condition::InUse));
    let is_there = |deed: &AssistantDeed| {
        deed.deed == Deed::PowerOff && [deed.done, deed.failed, deed.unknown] == [0, 1, 0]
    };
    wait_until(|| used.deeds().iter().any(is_there));
}

pub fn texts_of_the_window_are_private() {
    let used = Used::new("ai-window", "types slowly");
    let mut client = used.assistant();
    client.one("start");
    client.one("follow");
    let host = &used.served.host;
    let picture = used.served._folder.0.join("picture.ppm");
    let is_typed = |event: &api::Event| matches!(event, api::Event::Typed { .. });
    for waits in [false, true].repeat(5) {
        let text = WorkerCommand::Type("secret".into(), Layout::Us);
        if waits {
            assert_eq!(host.ask("one", text), Some(Ok(())));
        } else {
            host.send("one", text);
        }
        // So that the assistant asks before the text has ended
        for _ in 0..40 {
            host.send("one", WorkerCommand::TakePicture(picture.clone()));
        }
        host.send("one", WorkerCommand::StopTyping);
        let answer = client.ask(r#""machine":"one","request":"type","text":"a""#);
        assert_eq!(answer, api::Answer::Done);
        // This is not about the text of the assistant.
        let heard = client.events.iter().find(|(_, event)| is_typed(event));
        assert_eq!(heard, None);
        client.one("stop-typing");
        client.wait_for(is_typed);
    }
    // Nobody waits, so the person hears of it in another way.
    client.ask(r#""machine":"one","request":"type","text":"a""#);
    while used.served.news.try_recv().is_ok() {}
    host.send("one", WorkerCommand::Type("secret".into(), Layout::Us));
    let is_problem = |news: &HostNews| matches!(news, HostNews::Report(Report::Problem(text)) if text.contains("not now"));
    while !is_problem(&used.served.news.recv_timeout(PATIENCE).unwrap().1) {}
}
