//! Lines of JSON-RPC 2.0, as MCP uses it: one message in each, and a number or a
//! text as `id`.

use serde_json::{Map, Value};

pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const UNKNOWN_METHOD: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;
pub const UNSUPPORTED_VERSION: i32 = -32022;

/// Why there is no result. Never repeats what somebody sent, except the version.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    /// None if nobody can tell
    pub id: Option<Value>,
    pub code: i32,
    pub message: &'static str,
    pub data: Option<Value>,
}

impl Problem {
    pub fn new(code: i32, message: &'static str) -> Self {
        Self {
            id: None,
            code,
            message,
            data: None,
        }
    }

    pub fn with_id(self, id: Value) -> Self {
        let id = Some(id);
        Self { id, ..self }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Request {
        id: Value,
        method: String,
        params: Map<String, Value>,
    },
    /// Never gets an answer, whatever is wrong with it.
    Notification {
        method: String,
        params: Map<String, Value>,
    },
    /// To a request
    Answer,
}

pub fn parse(line: &[u8]) -> Result<Message, Problem> {
    // This also refuses what is nested too deeply.
    let message = serde_json::from_slice(line);
    let message = message.map_err(|_| Problem::new(PARSE_ERROR, "the line is not JSON"))?;
    let Value::Object(mut message) = message else {
        let text = "a line has exactly one message, which is an object";
        return Err(Problem::new(INVALID_REQUEST, text));
    };
    let has_id = message.contains_key("id");
    let id = message.remove("id");
    let id = id.filter(|id| id.is_string() || id.is_i64() || id.is_u64());
    let refuse = |code, text| Problem {
        id: id.clone(),
        ..Problem::new(code, text)
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(refuse(INVALID_REQUEST, "the message is not JSON-RPC 2.0"));
    }
    let method = match message.remove("method") {
        Some(Value::String(method)) => method,
        None if message.contains_key("result") || message.contains_key("error") => {
            return Ok(Message::Answer);
        }
        _ => return Err(refuse(INVALID_REQUEST, "the method is missing")),
    };
    let params = match message.remove("params") {
        None => Some(Map::new()),
        Some(Value::Object(params)) => Some(params),
        Some(_) => None,
    };
    if !has_id {
        let params = params.unwrap_or_default();
        return Ok(Message::Notification { method, params });
    }
    let text = "the id must be a text or a whole number";
    let known = id.clone().ok_or_else(|| refuse(INVALID_REQUEST, text))?;
    let params = params.ok_or_else(|| refuse(INVALID_PARAMS, "the params are no object"))?;
    Ok(Message::Request {
        id: known,
        method,
        params,
    })
}
