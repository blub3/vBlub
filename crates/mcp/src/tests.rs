use super::*;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};

/// Long enough on a busy computer
const PATIENCE: Duration = Duration::from_secs(60);
/// For what should not come
const MOMENT: Duration = Duration::from_millis(50);

/// `echo` returns its arguments, `wait` waits until it is stopped, and `gate` until
/// the test lets it go on.
struct TestTools {
    done: Sender<String>,
    gate: Receiver<()>,
}

impl Tools for TestTools {
    fn list(&self) -> Vec<Tool> {
        let tool = |name, effect| Tool {
            name,
            title: "A title",
            description: "Something",
            arguments: json!({"type": "object"}),
            effect,
            is_open: false,
        };
        vec![
            tool("echo", Effect::Reads),
            tool("wait", Effect::Changes),
            tool("gate", Effect::Destroys),
            tool("picture", Effect::Reads),
            tool("panic", Effect::Reads),
        ]
    }

    fn call(&mut self, call: Call) -> Outcome {
        let program = call.program.as_deref().unwrap_or("nobody");
        _ = self.done.send(format!("{} for {program}", call.tool));
        match call.tool.as_str() {
            "echo" => Outcome::text(Value::Object(call.arguments).to_string()),
            "wait" => {
                assert!(call.stop.wait(PATIENCE));
                _ = self.done.send("stopped".into());
                Outcome::text("nobody hears this")
            }
            "gate" => {
                _ = self.gate.recv();
                Outcome::text("open")
            }
            "picture" => Outcome {
                content: vec![Content::Png(b"foobar".to_vec())],
                is_error: false,
            },
            _ => panic!("a fault on purpose"),
        }
    }
}

struct FromTest(Receiver<Vec<u8>>, Vec<u8>);

impl Read for FromTest {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        if self.1.is_empty() {
            self.1 = self.0.recv().unwrap_or_default();
        }
        let length = to.len().min(self.1.len());
        to[..length].copy_from_slice(&self.1[..length]);
        self.1.drain(..length);
        Ok(length)
    }
}

struct ToTest(Sender<Value>);

impl Write for ToTest {
    /// Every message comes as a whole.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let line = bytes.strip_suffix(b"\n").expect("a line");
        assert!(!line.contains(&b'\n'));
        let message = serde_json::from_slice(line).expect("JSON");
        let gone = |_| io::Error::from(io::ErrorKind::BrokenPipe);
        self.0.send(message).map(|()| bytes.len()).map_err(gone)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Assistant {
    input: Option<Sender<Vec<u8>>>,
    output: Receiver<Value>,
    done: Receiver<String>,
    gate: Sender<()>,
    end: Receiver<io::Result<()>>,
}

const ABOUT: About = About {
    name: "test",
    title: "Test",
    version: "1",
    instructions: "Be careful.",
};

impl Assistant {
    fn new() -> Self {
        let (input, from_test) = mpsc::channel();
        let (to_test, output) = mpsc::channel();
        let (to_done, done) = mpsc::channel();
        let (gate, from_gate) = mpsc::channel();
        let (to_end, end) = mpsc::channel();
        let tools = TestTools {
            done: to_done,
            gate: from_gate,
        };
        thread::spawn(move || {
            let input = FromTest(from_test, vec![]);
            _ = to_end.send(serve(ABOUT, tools, input, ToTest(to_test)));
        });
        Self {
            input: Some(input),
            output,
            done,
            gate,
            end,
        }
    }

    fn send(&self, bytes: impl Into<Vec<u8>>) {
        _ = self.input.as_ref().unwrap().send(bytes.into());
    }

    fn line(&self, line: &str) {
        self.send(format!("{line}\n"));
    }

    fn hear(&self) -> Value {
        self.output.recv_timeout(PATIENCE).expect("an answer")
    }

    fn hears_nothing(&self) {
        let message = self.output.recv_timeout(MOMENT);
        assert_eq!(message, Err(RecvTimeoutError::Timeout));
    }

    fn ask(&self, line: &str) -> Value {
        self.line(line);
        self.hear()
    }

    /// In the newest form
    fn request(&self, id: impl Into<Value>, method: &str, mut params: Value) {
        params["_meta"] = json!({
            VERSION_KEY: MODERN,
            CAPABILITIES_KEY: {},
            CLIENT_KEY: {"name": "Tester", "version": "1"},
        });
        let id = id.into();
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.line(&request.to_string());
    }

    fn call(&self, id: impl Into<Value>, tool: &str) {
        self.request(id, "tools/call", json!({"name": tool}));
    }

    fn cancel(&self, id: &Value) {
        let params = json!({"requestId": id});
        let method = "notifications/cancelled";
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.line(&message.to_string());
    }

    fn does(&self) -> String {
        self.done.recv_timeout(PATIENCE).expect("a call")
    }

    fn end(mut self) -> io::Result<()> {
        self.input = None;
        self.end.recv_timeout(PATIENCE).expect("the end")
    }
}

fn code(answer: &Value) -> i64 {
    answer["error"]["code"].as_i64().expect("an error")
}

#[test]
fn the_newest_form_needs_no_beginning() {
    let assistant = Assistant::new();
    assistant.request("a", "server/discover", json!({}));
    let answer = assistant.hear();
    assert_eq!(answer["id"], "a");
    let result = &answer["result"];
    assert_eq!(result["supportedVersions"][0], MODERN);
    assert_eq!(result["capabilities"], json!({"tools": {}}));
    assert_eq!(result["instructions"], "Be careful.");

    assistant.request(2, "tools/list", json!({}));
    let list = assistant.hear();
    let tools = list["result"]["tools"].as_array().unwrap();
    let hints = |tool: usize| {
        let hints = &tools[tool]["annotations"];
        [&hints["readOnlyHint"], &hints["destructiveHint"]].map(|hint| hint.as_bool().unwrap())
    };
    assert_eq!(tools[0]["name"], "echo");
    assert_eq!(tools[0]["inputSchema"], json!({"type": "object"}));
    assert_eq!(
        [0, 1, 2].map(hints),
        [[true, false], [false, false], [false, true]]
    );

    let params = json!({"name": "echo", "arguments": {"a": "two\nlines"}});
    assistant.request(3, "tools/call", params);
    let called = assistant.hear();
    let content = json!([{"type": "text", "text": r#"{"a":"two\nlines"}"#}]);
    assert_eq!(called["result"]["content"], content);
    assert_eq!(called["result"]["isError"], false);
    assert_eq!(assistant.does(), "echo for Tester");

    for (answer, is_kept) in [(answer, true), (list, true), (called, false)] {
        let result = &answer["result"];
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["_meta"][SERVER_KEY]["name"], "test");
        assert_eq!(result["ttlMs"].is_u64(), is_kept);
        assert_eq!(result["cacheScope"].is_string(), is_kept);
    }
    // It has nothing to tell, and says so.
    assistant.request(
        4,
        "subscriptions/listen",
        json!({"notifications": {"toolsListChanged": true}}),
    );
    let heard = assistant.hear();
    assert_eq!(heard["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(heard["params"]["_meta"][SUBSCRIPTION_KEY], 4);
    assert_eq!(heard["params"]["notifications"], json!({}));
    // `ping` is gone in this form.
    assistant.request(5, "ping", json!({}));
    assert_eq!(code(&assistant.hear()), -32601);
    assistant.end().unwrap();
}

#[test]
fn older_forms_begin_with_initialize() {
    for (wanted, given) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        // Whoever cannot use ours leaves.
        ("2024-11-05", "2025-11-25"),
        (MODERN, "2025-11-25"),
    ] {
        let assistant = Assistant::new();
        let list = r#"{"jsonrpc":"2.0","id":0,"method":"tools/list"}"#;
        assert_eq!(code(&assistant.ask(list)), -32602);
        let params = json!({
            "protocolVersion": wanted,
            "capabilities": {},
            "clientInfo": {"name": "Old one", "version": "1"},
        });
        let begin = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params});
        let result = &assistant.ask(&begin.to_string())["result"];
        assert_eq!(result["protocolVersion"], given);
        assert_eq!(result["serverInfo"]["name"], "test");
        assistant.line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
        assert_eq!(
            assistant.ask(ping),
            json!({"jsonrpc": "2.0", "id": 2, "result": {}})
        );
        let result = &assistant.ask(list)["result"];
        assert_eq!(result.as_object().unwrap().len(), 1);
        assert_eq!(result["tools"][0]["name"], "echo");
        let call = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"picture"}}"#;
        let image = json!({"type": "image", "data": "Zm9vYmFy", "mimeType": "image/png"});
        let expected = json!({"content": [image], "isError": false});
        assert_eq!(assistant.ask(call)["result"], expected);
        assert_eq!(assistant.does(), "picture for Old one");
        assistant.end().unwrap();
    }
}

#[test]
fn wrong_requests_get_errors() {
    let assistant = Assistant::new();
    let with = |id: &str, more: &str| format!(r#"{{"jsonrpc":"2.0","id":{id}{more}}}"#);
    let meta = format!(r#""_meta":{{"{VERSION_KEY}":"{MODERN}","{CAPABILITIES_KEY}":{{}}}}"#);
    let call = |params: &str| {
        let params = format!(r#"{{{meta}{params}}}"#);
        with("7", &format!(r#","method":"tools/call","params":{params}"#))
    };
    let deep = "[".repeat(10_000);
    let list = with("7", r#","method":"tools/list""#);
    let other = |version: &str| {
        let meta = format!(r#"{{"_meta":{{"{VERSION_KEY}":{version}}}}}"#);
        with("7", &format!(r#","method":"tools/list","params":{meta}"#))
    };
    let page = with(
        "7",
        &format!(r#","method":"tools/list","params":{{{meta},"cursor":"2"}}"#),
    );
    let method = with(
        "7",
        &format!(r#","method":"resources/list","params":{{{meta}}}"#),
    );
    for (line, id, expected) in [
        ("{", json!(null), -32700),
        (r#"{"jsonrpc":"2.0","id":7"#, json!(null), -32700),
        (&deep, json!(null), -32700),
        ("7", json!(null), -32600),
        // Several in one line, which only some older versions know
        (&format!("[{list}]"), json!(null), -32600),
        (r#"{"id":7,"method":"ping"}"#, json!(7), -32600),
        (
            r#"{"jsonrpc":"1.0","id":"x","method":"ping"}"#,
            json!("x"),
            -32600,
        ),
        (&with("7", ""), json!(7), -32600),
        (&with("7", r#","method":7"#), json!(7), -32600),
        (&with("null", r#","method":"ping""#), json!(null), -32600),
        (&with("1.5", r#","method":"ping""#), json!(null), -32600),
        (&with("{}", r#","method":"ping""#), json!(null), -32600),
        (
            &with("7", r#","method":"ping","params":[]"#),
            json!(7),
            -32602,
        ),
        // Without a version
        (&list, json!(7), -32602),
        (&other("7"), json!(7), -32602),
        // Without capabilities
        (&other(&format!("{MODERN:?}")), json!(7), -32602),
        (&other(r#""1900-01-01""#), json!(7), -32022),
        (&page, json!(7), -32602),
        (&method, json!(7), -32601),
        (&call(""), json!(7), -32602),
        (&call(r#","name":["echo"]"#), json!(7), -32602),
        (&call(r#","name":"remove everything""#), json!(7), -32602),
        (&call(r#","name":"echo","arguments":[1]"#), json!(7), -32602),
    ] {
        let answer = assistant.ask(line);
        assert_eq!((&answer["id"], code(&answer)), (&id, expected), "{line}");
        // It is absent then, and not null.
        assert_eq!(answer.get("id").is_none(), id.is_null());
        let is_version = expected == -32022;
        assert_eq!(
            answer["error"]["data"]["supported"][0] == MODERN,
            is_version
        );
    }
    let not_text = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"\xff\"}\n";
    assistant.send(*not_text);
    assert_eq!(code(&assistant.hear()), -32700);
    // None of this gets an answer.
    for line in [
        "",
        " \r",
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"echo"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":[]}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":[7]}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/other"}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"x"}}"#,
    ] {
        assistant.line(line);
    }
    assistant.hears_nothing();
    // It still works.
    assistant.call(8, "echo");
    assert_eq!(assistant.hear()["id"], 8);
    assistant.end().unwrap();
}

#[test]
fn long_and_half_lines() {
    let assistant = Assistant::new();
    // The number is also the id.
    let request = |filling: usize| {
        let id = filling % 10;
        let filling = "x".repeat(filling);
        let meta = json!({VERSION_KEY: MODERN, CAPABILITIES_KEY: {}});
        let params = json!({"_meta": meta, "name": "echo", "arguments": {"a": filling}});
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}).to_string()
    };
    let longest = request(MAX_LINE - request(0).len());
    assert_eq!(longest.len(), MAX_LINE);
    assert!(assistant.ask(&longest)["result"].is_object());
    assistant.does();
    let too_long = request(MAX_LINE + 1 - request(0).len());
    assert_eq!(code(&assistant.ask(&too_long)), -32600);
    // It never keeps this.
    for _ in 0..20 {
        assistant.send(vec![b'x'; MAX_LINE]);
    }
    assistant.hears_nothing();
    assistant.line("");
    assert_eq!(code(&assistant.hear()), -32600);
    // In small pieces
    for byte in request(3).bytes() {
        assistant.send([byte]);
    }
    assistant.hears_nothing();
    // Two at once
    assistant.send(format!("\n{}\n", request(4)));
    for id in [3, 4] {
        let answer = assistant.hear();
        assert_eq!(answer["id"], id);
        assert!(answer["result"].is_object());
    }
    assistant.does();
    assistant.does();
    // Without its end, nobody finished it.
    assistant.send(request(5));
    let Assistant {
        input,
        output,
        done,
        end,
        ..
    } = assistant;
    drop(input);
    end.recv_timeout(PATIENCE).unwrap().unwrap();
    assert!(output.recv_timeout(PATIENCE).is_err());
    assert!(done.recv_timeout(PATIENCE).is_err());
}

#[test]
fn calls_keep_their_order_and_can_be_cancelled() {
    let assistant = Assistant::new();
    assistant.call(1, "gate");
    assert_eq!(assistant.does(), "gate for Tester");
    // Everything else goes on meanwhile.
    assistant.request(2, "tools/list", json!({}));
    assert_eq!(assistant.hear()["id"], 2);
    assistant.call("3", "echo");
    assistant.call(4, "echo");
    assistant.call(5, "echo");
    // A text is not a number, and nobody knows 99.
    for id in [json!("4"), json!(99), json!(4)] {
        assistant.cancel(&id);
    }
    // The same ids again, while they have no answer
    for id in [json!(1), json!(5)] {
        assistant.call(id.clone(), "echo");
        let answer = assistant.hear();
        assert_eq!((&answer["id"], code(&answer)), (&id, -32600));
    }
    assistant.gate.send(()).unwrap();
    let ids = [1, 2, 3].map(|_| assistant.hear()["id"].clone());
    assert_eq!(ids, [json!(1), json!("3"), json!(5)]);
    assert_eq!([assistant.does(), assistant.does()], ["echo for Tester"; 2]);

    // One that runs
    assistant.call(6, "wait");
    assert_eq!(assistant.does(), "wait for Tester");
    assistant.cancel(&json!(6));
    assert_eq!(assistant.does(), "stopped");
    // The id is free again, and only this one gets an answer.
    assistant.call(7, "echo");
    assert_eq!(assistant.hear()["id"], 7);
    assistant.hears_nothing();
    assistant.end().unwrap();
}

#[test]
fn too_many_calls_are_refused() {
    let assistant = Assistant::new();
    assistant.call("first", "gate");
    assistant.does();
    for id in 0..MAX_WAITING + 3 {
        assistant.call(id, "echo");
    }
    for id in MAX_WAITING..MAX_WAITING + 3 {
        let answer = assistant.hear();
        assert_eq!(answer["id"], id);
        assert_eq!(answer["result"]["isError"], true);
    }
    assistant.gate.send(()).unwrap();
    assert_eq!(assistant.hear()["id"], "first");
    for id in 0..MAX_WAITING {
        assert_eq!(assistant.hear()["id"], id);
    }
    assistant.end().unwrap();
}

#[test]
fn the_end_stops_everything() {
    let assistant = Assistant::new();
    assistant.call(1, "wait");
    assistant.does();
    assistant.call(2, "echo");
    // Its answer shows that the one before has arrived, too.
    assistant.request(3, "tools/list", json!({}));
    assert_eq!(assistant.hear()["id"], 3);
    let Assistant {
        input,
        output,
        done,
        end,
        ..
    } = assistant;
    drop(input);
    end.recv_timeout(PATIENCE).unwrap().unwrap();
    assert_eq!(done.recv_timeout(PATIENCE).unwrap(), "stopped");
    // The other one never begins, and nobody writes any more.
    assert!(done.recv_timeout(PATIENCE).is_err());
    assert!(output.recv_timeout(PATIENCE).is_err());
}

#[test]
fn nobody_reads_the_answers() {
    let Assistant {
        input, output, end, ..
    } = Assistant::new();
    drop(output);
    _ = input.as_ref().unwrap().send(b"nonsense\n".to_vec());
    assert!(end.recv_timeout(PATIENCE).unwrap().is_err());
}

#[test]
fn a_fault_in_a_tool_is_no_silence() {
    let assistant = Assistant::new();
    assistant.call(1, "gate");
    assistant.does();
    assistant.call(2, "panic");
    assistant.call(3, "echo");
    assistant.request(4, "tools/list", json!({}));
    assert_eq!(assistant.hear()["id"], 4);
    assistant.gate.send(()).unwrap();
    assert_eq!(assistant.hear()["id"], 1);
    let mut answers = [assistant.hear(), assistant.hear()];
    answers.sort_by_key(|answer| answer["id"].as_i64());
    assert_eq!([&answers[0], &answers[1]].map(code), [-32603; 2]);
    // The program should end now, so that somebody starts a new one.
    assistant.call(5, "echo");
    assert!(assistant.end.recv_timeout(PATIENCE).unwrap().is_err());
}

#[test]
fn names_of_programs_are_readable() {
    let name = |name: &str| name_of(Some(&json!({"name": name})));
    assert_eq!(name("Claude"), Some("Claude".into()));
    assert_eq!(name(" a\nb\u{202e}\u{200b}c "), Some("a bc".into()));
    let odd = "A\u{2028}B\u{61c}C\u{ad}D\u{feff}E\u{3164}F\u{2029}G\u{34f}H\u{a0}";
    assert_eq!(name(odd), Some("A BCDEF GH".into()));
    assert_eq!(name(&"ä".repeat(100)), Some("ä".repeat(MAX_NAME)));
    assert_eq!(name("\u{feff} \t"), None);
    assert_eq!(name_of(Some(&json!({"name": 7}))), None);
    assert_eq!(name_of(Some(&json!("Claude"))), None);
}

/// Whatever comes, there is no panic and only messages in the right form.
#[test]
fn random_changes_of_messages() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as usize % below
    };
    let meta = json!({VERSION_KEY: MODERN, CAPABILITIES_KEY: {}});
    let params = json!({"_meta": meta, "name": "echo", "arguments": {"a": [1, "ä", null]}});
    let begin = json!({"protocolVersion": "2025-11-25", "clientInfo": {"name": "x"}});
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}),
        json!({"jsonrpc": "2.0", "id": "a", "method": "server/discover", "params": params}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": begin}),
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}),
    ]
    .map(|message| message.to_string().into_bytes());
    let mut input = vec![];
    for _ in 0..5000 {
        let mut line = messages[random(messages.len())].clone();
        for _ in 0..random(4) {
            let place = random(line.len());
            match random(3) {
                0 => line[place] = random(256) as u8,
                1 => line.truncate(place + 1),
                _ => line.insert(place, b"\"{}[]:,\n\\0"[random(10)]),
            }
        }
        input.extend(line);
        input.push(b'\n');
    }
    let assistant = Assistant::new();
    assistant.send(input);
    assistant.request("last", "server/discover", json!({}));
    loop {
        let message = assistant.hear();
        assert_eq!(message["jsonrpc"], "2.0");
        assert!(message.get("result").is_some() != message.get("error").is_some());
        if message["id"] == "last" {
            break;
        }
    }
    assistant.end().unwrap();
}
