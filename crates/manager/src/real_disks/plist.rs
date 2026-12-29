//! Reads property lists as text, as far as `ioreg` writes them.

use std::{collections::BTreeMap, str::Chars};

/// Deeper than any list of devices
const MAX_DEPTH: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Dictionary(BTreeMap<String, Value>),
    List(Vec<Value>),
    Text(String),
    Number(u64),
    Truth(bool),
    /// Data, dates and numbers that nobody here needs
    Other,
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Dictionary(values) => values.get(key),
            _ => None,
        }
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn number(&self, key: &str) -> Option<u64> {
        match self.get(key)? {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }

    pub fn truth(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            Self::Truth(truth) => Some(*truth),
            _ => None,
        }
    }
}

/// None if anything is not understood: half a list would be a wrong one.
pub fn parse(text: &str) -> Option<Value> {
    let mut parts = Parts(text);
    loop {
        match parts.tag()? {
            tag if tag.starts_with('?') || tag.starts_with('!') => {}
            tag if tag == "plist" || tag.starts_with("plist ") => break,
            _ => return None,
        }
    }
    let first = parts.tag()?;
    let value = parts.value(first, 0)?;
    (parts.tag()? == "/plist" && parts.0.trim().is_empty()).then_some(value)
}

struct Parts<'a>(&'a str);

impl<'a> Parts<'a> {
    /// The next tag, with only space before it
    fn tag(&mut self) -> Option<&'a str> {
        let (before, rest) = self.0.split_once('<')?;
        let (tag, rest) = rest.split_once('>')?;
        self.0 = rest;
        before.trim().is_empty().then_some(tag)
    }

    /// What is between a tag and its end
    fn text(&mut self, tag: &str) -> Option<&'a str> {
        let (text, rest) = self.0.split_once('<')?;
        let (end, rest) = rest.split_once('>')?;
        self.0 = rest;
        (end.strip_prefix('/')? == tag).then_some(text)
    }

    fn value(&mut self, tag: &str, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match tag {
            "dict/" => Value::Dictionary(BTreeMap::new()),
            "array/" => Value::List(vec![]),
            "string/" => Value::Text(String::new()),
            "data/" => Value::Other,
            "true/" => Value::Truth(true),
            "false/" => Value::Truth(false),
            "dict" => {
                let mut values = BTreeMap::new();
                loop {
                    let key = match self.tag()? {
                        "/dict" => break Value::Dictionary(values),
                        "key" => plain(self.text("key")?)?,
                        "key/" => String::new(),
                        _ => return None,
                    };
                    let tag = self.tag()?;
                    let value = self.value(tag, depth + 1)?;
                    // Nobody could say which of two counts.
                    if values.insert(key, value).is_some() {
                        return None;
                    }
                }
            }
            "array" => {
                let mut values = vec![];
                loop {
                    match self.tag()? {
                        "/array" => break Value::List(values),
                        tag => values.push(self.value(tag, depth + 1)?),
                    }
                }
            }
            "string" => Value::Text(plain(self.text(tag)?)?),
            "integer" => {
                let number = self.text(tag)?.trim();
                number.parse().map_or(Value::Other, Value::Number)
            }
            "data" | "real" | "date" => {
                self.text(tag)?;
                Value::Other
            }
            _ => return None,
        })
    }
}

/// Replaces names like `&amp;`.
fn plain(text: &str) -> Option<String> {
    let mut plain = String::with_capacity(text.len());
    let mut rest: Chars = text.chars();
    while let Some(character) = rest.next() {
        if character != '&' {
            plain.push(character);
            continue;
        }
        let (name, behind) = rest.as_str().split_once(';')?;
        rest = behind.chars();
        plain.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = name.strip_prefix('#')?;
                let code = match number.strip_prefix('x') {
                    Some(digits) => u32::from_str_radix(digits, 16),
                    None => number.parse(),
                };
                char::from_u32(code.ok()?)?
            }
        });
    }
    Some(plain)
}

#[test]
fn lists_are_understood_or_refused() {
    let list = |inside: &str| {
        parse(&format!(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD\" \"x\">\n\
             <plist version=\"1.0\">\n{inside}\n</plist>\n"
        ))
    };
    let value = list(
        "<dict><key>a &amp; b</key><string>&lt;&#65;&#x42;&gt;</string>\n<key>n</key>\
         <integer>18446744073709551615</integer><key>minus</key><integer>-1</integer>\
         <key>t</key><true/><key>l</key><array><data>AAA=</data><false/><dict/></array></dict>",
    )
    .unwrap();
    assert_eq!(value.text("a & b"), Some("<AB>"));
    assert_eq!(value.number("n"), Some(u64::MAX));
    assert_eq!(value.get("minus"), Some(&Value::Other));
    assert_eq!(value.truth("t"), Some(true));
    let items = [
        Value::Other,
        Value::Truth(false),
        Value::Dictionary(BTreeMap::new()),
    ];
    assert_eq!(value.get("l"), Some(&Value::List(items.to_vec())));
    for bad in [
        "",
        "text",
        "<array>",
        "<array/><array/>",
        "<unknown/>",
        "<dict><string>a</string></dict>",
        "<dict><key>a</key></dict>",
        "<dict><key>a</key><true/><key>a</key><false/></dict>",
        "<array>text<true/></array>",
        "<string>&unknown;</string>",
        "<string>a</integer>",
    ] {
        assert_eq!(list(bad), None, "{bad}");
    }
    let deep = 1000;
    let text = ["<array>".repeat(deep), "</array>".repeat(deep)].concat();
    assert_eq!(list(&text), None);
}
