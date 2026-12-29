//! A server for the Model Context Protocol (MCP) that offers tools, over standard
//! input and output or anything like them. It knows nothing about what the tools do.
//!
//! An assistant starts the program and writes one JSON object per line:
//!
//! ```text
//! {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"look","arguments":{},"_meta":{…}}}
//! {"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"…"}],"isError":false,…}}
//! ```
//!
//! # Two forms
//!
//! Since version 2026-07-28 each request says which version it is in, and there is
//! no beginning. Before, a connection began with `initialize`, which decided for all
//! that followed. Assistants of both kinds are in use, and a server may speak both.
//! See "Versioning and Compatibility" at
//! <https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning>.
//!
//! # What the other side can do
//!
//! Nothing it sends makes this side keep more than one line and [`MAX_WAITING`] calls.
//! Calls happen one after the other, in their order; everything else is answered
//! meanwhile. Half a line at the end does not count.

mod base64;
mod calls;
mod message;

use calls::{Calls, Refused};
use message::{Message, Problem, parse};
use serde_json::{Map, Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

/// Without a beginning. The only one of its kind until now
const MODERN: &str = "2026-07-28";
/// With `initialize`, the newest first. Older ones can have several requests in one
/// line.
const LEGACY: [&str; 2] = ["2025-11-25", "2025-06-18"];

/// Longest line without its end. Longer ones are refused unread.
pub const MAX_LINE: usize = 1 << 20;
/// Calls that wait for their turn. Further ones are refused.
pub const MAX_WAITING: usize = 32;
/// Characters of the name that a program gives itself
const MAX_NAME: usize = 64;
/// How long an assistant may keep the list of tools, in milliseconds
const FRESH: u64 = 300_000;
/// For the call that runs at the end
const TIME_TO_STOP: Duration = Duration::from_secs(2);

const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_KEY: &str = "io.modelcontextprotocol/clientInfo";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";
const SUBSCRIPTION_KEY: &str = "io.modelcontextprotocol/subscriptionId";

/// What assistants hear about this server
#[derive(Clone, Debug)]
pub struct About {
    pub name: &'static str,
    /// For people
    pub title: &'static str,
    pub version: &'static str,
    /// For the assistant, about all tools together
    pub instructions: &'static str,
}

/// What a tool can do. Programs ask their person more or less often because of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing.
    Reads,
    /// Nothing gets lost.
    Changes,
    Destroys,
}

#[derive(Clone, Debug)]
pub struct Tool {
    /// Letters, digits, `_`, `-` and `.`
    pub name: &'static str,
    /// For people
    pub title: &'static str,
    /// For the assistant
    pub description: &'static str,
    /// The arguments, as an object in JSON Schema 2020-12. Nobody checks them before
    /// [`Tools::call`].
    pub arguments: Value,
    pub effect: Effect,
    /// Whether it can reach something outside of this computer
    pub is_open: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text(String),
    /// A file
    Png(Vec<u8>),
}

/// What a tool returns. The assistant reads errors, too, and can do better then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub content: Vec<Content>,
    pub is_error: bool,
}

impl Outcome {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![Content::Text(text.into())],
            is_error: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::text(text)
        }
    }
}

/// Says to a call that nobody waits for it any more.
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    pub fn is_set(&self) -> bool {
        *lock(&self.0.0)
    }

    /// Waits for this time, or until it is set. Returns whether it is.
    pub fn wait(&self, time: Duration) -> bool {
        let (is_set, changed) = &*self.0;
        let result = changed.wait_timeout_while(lock(is_set), time, |is_set| !*is_set);
        *result.unwrap_or_else(PoisonError::into_inner).0
    }

    fn set(&self) {
        *lock(&self.0.0) = true;
        self.0.1.notify_all();
    }
}

#[derive(Debug)]
pub struct Call {
    /// One of the names in [`Tools::list`]
    pub tool: String,
    pub arguments: Map<String, Value>,
    /// What the program of the assistant calls itself, without characters that nobody
    /// can see. Nothing should depend on it.
    pub program: Option<String>,
    pub stop: Stop,
}

pub trait Tools: Send + 'static {
    /// Always the same ones in the same order
    fn list(&self) -> Vec<Tool>;

    /// Happens on a thread of its own, one after the other.
    fn call(&mut self, call: Call) -> Outcome;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nobody leaves anything half done in there.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where answers go, each as a whole
struct Output(Mutex<Box<dyn Write + Send>>);

impl Output {
    fn send(&self, message: &Value) -> io::Result<()> {
        // Line ends in texts are escaped.
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        let mut output = lock(&self.0);
        output.write_all(&line)?;
        output.flush()
    }

    fn result(&self, id: &Value, result: &Value) -> io::Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn problem(&self, problem: Problem) -> io::Result<()> {
        let Problem {
            id,
            code,
            message,
            data,
        } = problem;
        let mut error = json!({"code": code, "message": message});
        if let Some(data) = data {
            error["data"] = data;
        }
        let mut answer = json!({"jsonrpc": "2.0", "error": error});
        if let Some(id) = id {
            answer["id"] = id;
        }
        self.send(&answer)
    }
}

/// The form of the answers
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Modern,
    Legacy,
}

impl Form {
    /// Adds what every result has.
    fn complete(self, mut result: Value, about: &About) -> Value {
        if self == Self::Modern {
            result["resultType"] = "complete".into();
            result["_meta"] = json!({SERVER_KEY: describe(about)});
        }
        result
    }
}

fn describe(about: &About) -> Value {
    json!({"name": about.name, "title": about.title, "version": about.version})
}

fn describe_tool(tool: &Tool) -> Value {
    json!({
        "name": tool.name,
        "title": tool.title,
        "description": tool.description,
        "inputSchema": tool.arguments,
        "annotations": {
            "readOnlyHint": tool.effect == Effect::Reads,
            "destructiveHint": tool.effect == Effect::Destroys,
            "openWorldHint": tool.is_open,
        },
    })
}

fn describe_outcome(outcome: &Outcome) -> Value {
    let content = outcome.content.iter().map(|content| match content {
        Content::Text(text) => json!({"type": "text", "text": text}),
        Content::Png(file) => {
            json!({"type": "image", "data": base64::encode(file), "mimeType": "image/png"})
        }
    });
    json!({"content": content.collect::<Vec<_>>(), "isError": outcome.is_error})
}

/// A text of somebody else for people, in one line. Without characters that nobody sees
/// or that turn the direction of a text: a list of what happened should not lie.
pub fn plain(text: &str, max: usize) -> String {
    let is_hidden = |c: &char| {
        matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}'
            | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
    };
    // Also those that begin a new line without being control characters
    let is_space = |c: char| c.is_control() || c.is_whitespace();
    let visible = text.chars().filter(|c| !is_hidden(c));
    let visible = visible.map(|c| if is_space(c) { ' ' } else { c });
    let text: String = visible.skip_while(|c| *c == ' ').take(max).collect();
    text.trim_end().into()
}

/// The name in a description of a program, if there is something to read
fn name_of(program: Option<&Value>) -> Option<String> {
    let name = plain(program?.get("name")?.as_str()?, MAX_NAME);
    (!name.is_empty()).then_some(name)
}

enum Line {
    Complete(Vec<u8>),
    TooLong,
    End,
}

fn read_line(input: &mut impl BufRead) -> io::Result<Line> {
    let mut line = vec![];
    let most = MAX_LINE as u64 + 1;
    input.by_ref().take(most).read_until(b'\n', &mut line)?;
    if line.pop_if(|last| *last == b'\n').is_some() {
        return Ok(Line::Complete(line));
    }
    if line.len() <= MAX_LINE {
        return Ok(Line::End);
    }
    // Without its end, nobody wants to hear of it.
    input.skip_until(b'\n')?;
    Ok(Line::TooLong)
}

/// Answers until the input ends, or nobody reads the answers any more. A call that
/// does not stop then is left alone after a moment, so the program should end.
pub fn serve(
    about: About,
    tools: impl Tools,
    input: impl Read,
    output: impl Write + Send + 'static,
) -> io::Result<()> {
    let output = Arc::new(Output(Mutex::new(Box::new(output))));
    let calls = Arc::new(Calls::default());
    let mut server = Server {
        about: about.clone(),
        tools: tools.list(),
        output: output.clone(),
        calls: calls.clone(),
        introduced: None,
    };
    let worker = calls.clone();
    thread::Builder::new()
        .name("tools".into())
        .spawn(move || worker.work(tools, &about, &output))?;
    let result = server.read(&mut BufReader::new(input));
    calls.end(TIME_TO_STOP);
    result
}

struct Server {
    about: About,
    tools: Vec<Tool>,
    output: Arc<Output>,
    calls: Arc<Calls>,
    /// Since `initialize`, with the name of the program
    introduced: Option<Option<String>>,
}

/// Whoever asks, and how they want their answers
struct Client {
    form: Form,
    program: Option<String>,
}

impl Server {
    fn read(&mut self, input: &mut impl BufRead) -> io::Result<()> {
        loop {
            let line = match read_line(input)? {
                Line::Complete(line) => line,
                Line::TooLong => {
                    let problem = Problem::new(message::INVALID_REQUEST, "the line is too long");
                    self.output.problem(problem)?;
                    continue;
                }
                Line::End => return Ok(()),
            };
            if line.trim_ascii().is_empty() {
                continue;
            }
            match parse(&line) {
                Ok(Message::Request { id, method, params }) => {
                    if let Err(problem) = self.answer(&id, &method, params)? {
                        self.output.problem(problem.with_id(id))?;
                    }
                }
                Ok(Message::Notification { method, params }) => {
                    if method == "notifications/cancelled"
                        && let Some(id) = params.get("requestId")
                    {
                        self.calls.cancel(id);
                    }
                }
                // We ask nothing.
                Ok(Message::Answer) => {}
                Err(problem) => self.output.problem(problem)?,
            }
        }
    }

    /// Finds out in which form somebody asks.
    fn client(&self, params: &Map<String, Value>) -> Result<Client, Problem> {
        let meta = params.get("_meta");
        let of_meta = |key| meta.and_then(|meta| meta.get(key));
        let invalid = |message| Problem::new(message::INVALID_PARAMS, message);
        let Some(version) = of_meta(VERSION_KEY) else {
            let program = self.introduced.clone().ok_or_else(|| {
                invalid(
                    "the request does not say its protocol version in _meta, and there was no \
                     initialize",
                )
            })?;
            let form = Form::Legacy;
            return Ok(Client { form, program });
        };
        let version = version.as_str();
        let version = version.ok_or_else(|| invalid("the protocol version is no text"))?;
        let form = if version == MODERN {
            if !of_meta(CAPABILITIES_KEY).is_some_and(Value::is_object) {
                return Err(invalid(
                    "the capabilities of the client are missing in _meta",
                ));
            }
            Form::Modern
        } else if LEGACY.contains(&version) {
            Form::Legacy
        } else {
            let mut problem = Problem::new(message::UNSUPPORTED_VERSION, "unknown version of MCP");
            problem.data = Some(json!({"supported": versions(), "requested": version}));
            return Err(problem);
        };
        let program = name_of(of_meta(CLIENT_KEY));
        Ok(Client { form, program })
    }

    /// The outer result is about the connection.
    fn answer(
        &mut self,
        id: &Value,
        method: &str,
        mut params: Map<String, Value>,
    ) -> io::Result<Result<(), Problem>> {
        if method == "initialize" {
            let result = self.introduce(&params);
            return self.output.result(id, &result).map(Ok);
        }
        let client = match self.client(&params) {
            Ok(client) => client,
            Err(problem) => return Ok(Err(problem)),
        };
        let invalid = |message| Ok(Err(Problem::new(message::INVALID_PARAMS, message)));
        let mut form = client.form;
        let result = match (method, form) {
            ("ping", Form::Legacy) => json!({}),
            ("server/discover", _) => {
                form = Form::Modern;
                json!({
                    "supportedVersions": versions(),
                    "capabilities": {"tools": {}},
                    "instructions": self.about.instructions,
                    "ttlMs": FRESH,
                    "cacheScope": "public",
                })
            }
            ("tools/list", _) => {
                if params.contains_key("cursor") {
                    return invalid("there is only one page of tools");
                }
                let tools: Vec<_> = self.tools.iter().map(describe_tool).collect();
                let mut result = json!({"tools": tools});
                if form == Form::Modern {
                    result["ttlMs"] = FRESH.into();
                    result["cacheScope"] = "public".into();
                }
                result
            }
            ("tools/call", _) => {
                let Some(Value::String(tool)) = params.remove("name") else {
                    return invalid("the name of the tool is missing");
                };
                if !self.tools.iter().any(|own| own.name == tool) {
                    return invalid("there is no such tool");
                }
                let arguments = match params.remove("arguments") {
                    None => Map::new(),
                    Some(Value::Object(arguments)) => arguments,
                    Some(_) => return invalid("the arguments are no object"),
                };
                let call = Call {
                    tool,
                    arguments,
                    program: client.program,
                    stop: Stop::default(),
                };
                match self.calls.add(id, form, call) {
                    Ok(()) => return Ok(Ok(())),
                    Err(Refused::SameId) => {
                        let message = "another request with this id has no answer yet";
                        return Ok(Err(Problem::new(message::INVALID_REQUEST, message)));
                    }
                    // For the assistant, who can wait
                    Err(Refused::TooMany) => describe_outcome(&Outcome::error(
                        "Too many calls wait already. Wait for their answers.",
                    )),
                    Err(Refused::Ended) => {
                        return Err(io::Error::other("the tools have ended"));
                    }
                }
            }
            ("subscriptions/listen", Form::Modern) => {
                // Nothing here ever changes. So this says which of the wishes come
                // true, none, and then there is nothing to say any more.
                let params = json!({"_meta": {SUBSCRIPTION_KEY: id}, "notifications": {}});
                let method = "notifications/subscriptions/acknowledged";
                let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
                return self.output.send(&message).map(Ok);
            }
            _ => {
                let problem =
                    Problem::new(message::UNKNOWN_METHOD, "this server has no such method");
                return Ok(Err(problem));
            }
        };
        let result = form.complete(result, &self.about);
        self.output.result(id, &result).map(Ok)
    }

    /// The beginning of older versions. Whoever wants another version than ours gets
    /// our newest one and can leave.
    fn introduce(&mut self, params: &Map<String, Value>) -> Value {
        self.introduced = Some(name_of(params.get("clientInfo")));
        let wanted = params.get("protocolVersion").and_then(Value::as_str);
        let version = LEGACY.into_iter().find(|own| Some(*own) == wanted);
        json!({
            "protocolVersion": version.unwrap_or(LEGACY[0]),
            "capabilities": {"tools": {}},
            "serverInfo": describe(&self.about),
            "instructions": self.about.instructions,
        })
    }
}

fn versions() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

#[cfg(test)]
mod tests;
