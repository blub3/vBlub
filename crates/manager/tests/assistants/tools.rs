//! Tests the server for assistants as a program of its own, as an assistant starts it.

use super::*;
use serde_json::{Value, json};
use std::time::SystemTime;

struct Assistant {
    process: process::Child,
    input: Option<process::ChildStdin>,
    output: BufReader<process::ChildStdout>,
    next: u64,
}

impl Assistant {
    fn start(folder: &Folder) -> Self {
        let mut command = command(folder, &["assistant"]);
        let mut process = command.stderr(Stdio::inherit()).spawn().unwrap();
        let mut assistant = Self {
            input: process.stdin.take(),
            output: BufReader::new(process.stdout.take().unwrap()),
            process,
            next: 1,
        };
        let hello = json!({
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "Test assistant", "version": "1"},
        });
        let answer = assistant.ask("initialize", &hello);
        assert_eq!(answer["serverInfo"]["name"], "vblub");
        assistant.say(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        assistant
    }

    fn say(&mut self, message: &Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }

    fn send(&mut self, method: &str, params: &Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.say(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn result(&mut self, id: u64) -> Value {
        let mut line = String::new();
        io::BufRead::read_line(&mut self.output, &mut line).unwrap();
        let mut answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], id, "{line}");
        answer["result"].take()
    }

    fn ask(&mut self, method: &str, params: &Value) -> Value {
        let id = self.send(method, params);
        self.result(id)
    }

    fn begin(&mut self, tool: &str, arguments: &Value) -> u64 {
        self.send("tools/call", &json!({"name": tool, "arguments": arguments}))
    }

    /// The text, and whether it is an error
    fn end(&mut self, id: u64) -> (String, bool) {
        let result = self.result(id);
        let content = result["content"].as_array().unwrap();
        let text = content.last().unwrap()["text"].as_str().unwrap();
        (text.into(), result["isError"].as_bool().unwrap())
    }

    #[track_caller]
    fn done(&mut self, tool: &str, arguments: &Value) -> String {
        let id = self.begin(tool, arguments);
        let (text, is_error) = self.end(id);
        assert!(!is_error, "{tool} {arguments}: {text}");
        text
    }

    #[track_caller]
    fn fails(&mut self, tool: &str, arguments: &Value, part: &str) {
        let id = self.begin(tool, arguments);
        let (text, is_error) = self.end(id);
        assert!(
            is_error && text.contains(part),
            "{tool} {arguments}: {text}"
        );
    }
}

impl Drop for Assistant {
    fn drop(&mut self) {
        // It ends with its input.
        drop(self.input.take());
        let result = self.process.wait();
        assert!(thread::panicking() || result.unwrap().success());
    }
}

/// Like [`Used`], where the command line looks for it
fn open(folder: Folder, faults: &str) -> Used {
    let library = folder.library();
    for name in ["One", "Two"] {
        library.create(&folder.settings(name, faults), 0).unwrap();
    }
    let preferences = folder.preferences();
    let file = AssistantsFile::beside(&preferences);
    let api = preferences.api_folder();
    let (sender, news) = mpsc::channel();
    let tell = move |id: &str, one| _ = sender.send((id.to_string(), one));
    let host = Host::start(env::current_exe().unwrap(), Some(preferences), false, tell);
    host.listen(api.clone())().unwrap();
    host.use_library(library.folder().into(), true);
    let served = Served {
        host,
        news,
        api: Folder(api),
        _folder: folder,
    };
    let used = Used {
        served,
        file,
        library,
    };
    used.allow_all(&Ability::ALL);
    used.allow("one", &Ability::ALL);
    used
}

/// What the machine got from keyboard and pointer, as many as these
fn inputs(person: &mut Client, count: usize) -> Vec<String> {
    let mut found = vec![];
    while found.len() < count {
        person.wait_for(|event| {
            if let api::Event::Serial { port: 1, text } = event
                // Comes before each text.
                && text != "ReleaseKeys"
            {
                found.push(
                    text.replace(", pressed: true", " down")
                        .replace(", pressed: false", " up"),
                );
                return true;
            }
            false
        });
    }
    found
}

pub fn assistants_use_tools() {
    let folder = Folder::short("tools");
    let mut early = Assistant::start(&folder);
    early.fails("list_machines", &json!({}), "vBlub is not open");
    let used = open(folder, "shows its size");
    // The same one finds it now.
    let mut assistant = early;
    let tools = assistant.ask("tools/list", &json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 17);

    let list = |assistant: &mut Assistant| -> Value {
        serde_json::from_str(&assistant.done("list_machines", &json!({}))).unwrap()
    };
    let found = list(&mut assistant);
    let one = &found["machines"][0];
    assert_eq!((&one["id"], &one["state"]), (&json!("one"), &json!("off")));
    assert_eq!(one["you_may"].as_array().unwrap().len(), 6);
    assert_eq!(one["switched_off_for_you"], json!([]));
    assert_eq!(found["machines"].as_array().unwrap().len(), 1);
    assert_eq!(found["others_that_you_may_not_use"], 1);
    let see = json!({"machine": "one"});
    assistant.fails("see_screen", &see, "the machine is not on");
    let control = |action: &str| json!({"machine": "one", "action": action});
    assistant.done("control_machine", &control("start"));
    assistant.fails("control_machine", &control("start"), "on already");
    assert_eq!(list(&mut assistant)["machines"][0]["state"], "running");

    let id = assistant.begin("see_screen", &see);
    let shot = assistant.result(id);
    let [picture, text] = shot["content"].as_array().unwrap().as_slice() else {
        panic!("{shot}");
    };
    // The beginning of every PNG
    assert!(picture["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    let text = text["text"].as_str().unwrap();
    assert!(text.starts_with("The screen has 2 x 2 pixels. It stands still, which does not"));

    let mut person = used.served.person();
    person.one("follow");
    let press = json!({"machine": "one", "keys": "command+shift+s"});
    assistant.done("press_keys", &press);
    let expected = [
        "Key { usage: 227 down }",
        "Key { usage: 225 down }",
        "Key { usage: 22 down }",
        "Key { usage: 22 up }",
        "Key { usage: 225 up }",
        "Key { usage: 227 up }",
    ];
    assert_eq!(inputs(&mut person, 6), expected);
    let click = json!({
        "machine": "one", "action": "click", "x": 1, "y": 0, "button": "right", "hold": ["shift"],
    });
    assistant.done("use_mouse", &click);
    let expected = [
        "MovePointer { x: 32767, y: 0 }",
        "Key { usage: 225 down }",
        "PointerButton { button: 1 down }",
        "PointerButton { button: 1 up }",
        "Key { usage: 225 up }",
    ];
    assert_eq!(inputs(&mut person, 5), expected);
    let drag = json!({
        "machine": "one", "action": "drag", "x": 0, "y": 0, "to_x": 1, "to_y": 1,
    });
    assistant.done("use_mouse", &drag);
    let found = inputs(&mut person, 15);
    assert_eq!(found[1], "PointerButton { button: 0 down }");
    assert_eq!(found[13], "MovePointer { x: 32767, y: 32767 }");
    assert_eq!(found[14], "PointerButton { button: 0 up }");
    // Longer than one piece
    let text = "ab\r\n".repeat(60);
    assistant.done("type_text", &json!({"machine": "one", "text": text}));

    // Whatever is wrong is found before anything of it happens.
    for (tool, arguments, part) in [
        (
            "use_mouse",
            json!({"machine": "one", "action": "move_by", "x": 1, "y": 1}),
            "knows places",
        ),
        (
            "use_mouse",
            json!({"machine": "one", "action": "click", "x": 2, "y": 0}),
            "outside",
        ),
        (
            "use_mouse",
            json!({"machine": "one", "action": "click", "x": 1}),
            "both x and y",
        ),
        (
            "use_mouse",
            json!({"machine": "one", "action": "drag", "x": 1, "y": 1}),
            "needs",
        ),
        (
            "use_mouse",
            json!({"machine": "one", "action": "scroll"}),
            "needs steps",
        ),
        (
            "use_mouse",
            json!({"machine": "one", "action": "fly"}),
            "arguments are wrong",
        ),
        (
            "type_text",
            json!({"machine": "one", "text": "a\u{2192}"}),
            "no keys for",
        ),
        (
            "press_keys",
            json!({"machine": "one", "keys": "power"}),
            "no key",
        ),
        ("see_screen", json!({}), "missing field"),
        (
            "see_screen",
            json!({"machine": "one", "path": "/x"}),
            "unknown field",
        ),
        (
            "see_screen",
            json!({"machine": "two"}),
            "no machine with the id \"two\"",
        ),
        (
            "see_screen",
            json!({"machine": "three"}),
            "no machine with the id \"three\"",
        ),
        (
            "control_machine",
            json!({"machine": "two", "action": "start"}),
            "no machine with the id \"two\"",
        ),
        (
            "force_machine",
            json!({"machine": "one", "action": "start"}),
            "arguments are wrong",
        ),
    ] {
        assistant.fails(tool, &arguments, part);
    }
    used.allow("one", &[Ability::See]);
    // It can tell the person which switch it would need.
    let one = &list(&mut assistant)["machines"][0];
    assert_eq!(one["you_may"], json!(["See the screen"]));
    let off = one["switched_off_for_you"].as_array().unwrap();
    assert!(off.len() == 5 && off.contains(&json!("Mouse and keyboard")));
    assistant.fails(
        "press_keys",
        &press,
        "\"Mouse and keyboard\" is off for this machine",
    );
    let force = json!({"machine": "one", "action": "power_off"});
    assistant.fails("force_machine", &force, "\"Start and stop\" is off");
    // Nothing of this arrived. A key of the person did.
    person.ask(r#""machine":"one","request":"key","usage":9,"pressed":true"#);
    assert_eq!(inputs(&mut person, 1), ["Key { usage: 9 down }"]);
    used.allow("one", &Ability::ALL);
    assistant.done("force_machine", &force);
    wait_until(|| list(&mut assistant)["machines"][0]["state"] == "off");
    assert!(
        used.deeds()
            .iter()
            .all(|deed| deed.program == "Test assistant")
    );
    change_files(&used, &mut assistant);
    make_machines(&used, &mut assistant);
    used.file.switch_off().unwrap();
    assistant.fails(
        "list_machines",
        &json!({}),
        "AI assistants may not use vBlub",
    );
}

/// Snapshots, settings and discs of the machine, which is off
fn change_files(used: &Used, assistant: &mut Assistant) {
    let folder = used.served._folder.0.join("discs");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("Tools.iso"), [0; 4096]).unwrap();
    let path = folder.to_str().unwrap().to_string();
    let preferences = used.served._folder.preferences();
    preferences.change(|all| all.files = Some(path)).unwrap();
    let entry = used.library.with_id("one").unwrap();
    wait_until(|| used.library.claim(&entry).is_ok());
    used.library
        .add_disk(&entry, Disk::Growing, 1 << 20)
        .unwrap();

    let one = json!({"machine": "one"});
    let read = |text: String| serde_json::from_str::<Value>(&text).unwrap();
    let discs = read(assistant.done("list_discs", &one));
    assert_eq!(
        discs,
        json!({"discs": [{"name": "Tools.iso", "megabytes": 1}]})
    );
    assistant.done(
        "insert_disc",
        &json!({"machine": "one", "disc": "Tools.iso"}),
    );
    assistant.fails(
        "insert_disc",
        &json!({"machine": "one", "disc": "../x.iso"}),
        "no such disc",
    );
    assistant.done(
        "take_snapshot",
        &json!({"machine": "one", "name": "Before"}),
    );
    let change = json!({"machine": "one", "memory_mb": 256, "internet": true, "disk_gb": 1});
    assistant.done("change_settings", &change);
    assistant.fails("change_settings", &one, "nothing to change");
    let found = read(assistant.done("describe_machine", &one));
    let settings = &found["settings"];
    assert_eq!(settings["memory_mb"], 256);
    assert_eq!(settings["internet"], true);
    assert_eq!(settings["disk_gb"], 1.0);
    assert_eq!(settings["disc_in_the_drive"], "Tools.iso");
    assert_eq!(found["snapshots"][0]["name"], "Before");
    let back = json!({"machine": "one", "snapshot": "Before"});
    let text = assistant.done("go_back", &back);
    assert!(
        text.contains("in the snapshot \"Before going back to Before\""),
        "{text}"
    );
    let text = assistant.done("go_back", &back);
    assert!(text.contains("like that already"), "{text}");
    used.allow("one", &[Ability::See]);
    let found = read(assistant.done("describe_machine", &one));
    assert_eq!(found["snapshots"], "\"Snapshots\" is off for you");
    used.allow("one", &Ability::ALL);
}

fn make_machines(used: &Used, assistant: &mut Assistant) {
    let new = json!({"name": "New", "system": "mac-os-x", "memory_mb": 512, "disc": "Tools.iso"});
    assistant.fails("create_machine", &new, "\"Create machines\" is off");
    let change = |all: &mut AssistantSettings| {
        (all.creates, all.uses_own, all.empties_trash) = (true, true, true);
    };
    used.file.change(change).unwrap();
    let text = assistant.done("create_machine", &new);
    assert!(text.contains("Its id is \"new\""), "{text}");
    let text = assistant.done("copy_machine", &json!({"machine": "new", "name": "Copy"}));
    assert!(text.contains("Its id is \"copy\""), "{text}");
    assistant.done("delete_machine", &json!({"machine": "copy"}));
    assistant.fails("empty_trash", &json!({"count": 0}), "there is 1 thing");
    assistant.done("empty_trash", &json!({"count": 1}));
}

pub fn refused_assistants_are_heard() {
    let used = open(Folder::short("heard"), "none");
    let host = &used.served.host;
    let switch = |is_on| used.file.change(|all| all.is_on = is_on).unwrap();
    switch(false);
    // A program of the person, such as the command line, is none.
    used.served.person().ask(FREE[1]);
    let mut assistant = Assistant::start(&used.served._folder);
    assert_eq!(host.last_heard(), None);
    assistant.fails("list_machines", &json!({}), "may not use vBlub");
    let refused = host.last_heard().unwrap();
    assert!(refused.program.starts_with("Test assistant"), "{refused:?}");
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    assert!(now - refused.time < 60);
    // Also one that only looks at the list. Neither is a deed.
    switch(true);
    let mut client = used.assistant();
    assert_eq!(host.last_heard().unwrap().program, "Test Program");
    // One that stays is heard with each request.
    assistant.done("list_machines", &json!({}));
    assert_eq!(host.last_heard().unwrap().program, refused.program);
    client.ask(FREE[0]);
    assert_eq!(host.last_heard().unwrap().program, "Test Program");
    assert_eq!(used.deeds(), []);
}

pub fn tools_end_when_somebody_stops_them() {
    let used = open(Folder::short("stop"), "types slowly");
    let mut assistant = Assistant::start(&used.served._folder);
    let mut person = used.served.person();
    assert_eq!(person.one("start"), api::Answer::Done);
    person.one("follow");
    let text = json!({"machine": "one", "text": "abc"});
    let mut wait = |wanted: &str| {
        person.wait_for(|event| match event {
            api::Event::Serial { port: 0, text } => wanted == "begun" && text.starts_with("[["),
            api::Event::Typed { left: 2 } => wanted == "stopped",
            _ => false,
        });
    };
    // The person switches it off in the middle. That is not found out only at the end.
    let start = Instant::now();
    let id = assistant.begin("type_text", &text);
    wait("begun");
    used.allow("one", &[Ability::See]);
    wait("stopped");
    let (why, is_error) = assistant.end(id);
    assert!(
        is_error && why.contains("Of 3 characters, the first 0 were typed"),
        "{why}"
    );
    used.allow("one", &Ability::ALL);
    // The assistant does not want it any more, and gets no answer.
    let id = assistant.begin("type_text", &text);
    wait("begun");
    let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": {"requestId": id}});
    assistant.say(&cancel);
    wait("stopped");
    assistant.done("list_machines", &json!({}));
    // It goes away.
    assistant.begin("type_text", &text);
    wait("begun");
    drop(assistant);
    wait("stopped");
    assert!(start.elapsed() < Duration::from_secs(40));
}
