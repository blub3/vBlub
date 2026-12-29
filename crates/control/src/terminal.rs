//! Text of a guest for the terminal of a person. Terminals obey some characters: they
//! change the title of the window, hide lines, or set the clipboard. A guest gets none of
//! that.

/// Whether a terminal does something else with it than showing it. That is also true for
/// the signs that turn the direction of a text around.
fn is_order(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A text of several lines, with a question mark for each sign that a terminal obeys
pub fn harmless(text: &str) -> String {
    let is_kept = |c| matches!(c, '\n' | '\t') || !is_order(c);
    let signs = text.chars();
    signs.map(|c| if is_kept(c) { c } else { '?' }).collect()
}

/// The same for a message that begins behind the name of a machine. Its other lines are
/// moved to the right, so that none of them looks like a message of somebody else.
pub fn message(text: &str) -> String {
    harmless(text).replace('\n', "\n  ")
}

/// Leaves out the sequences that begin with Escape, and single signs that a terminal
/// obeys. They can be cut anywhere. Of a sequence with a text, such as a title, the text
/// stays: if it had to be left out up to its end, a guest could hide everything after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Escapes {
    #[default]
    None,
    Started,
    /// After `ESC [`, until a letter ends it
    Sequence,
}

impl Escapes {
    /// Whether this sign is to be shown. The ends of lines, tabs and steps back are, too:
    /// they only change the last line.
    pub fn lets_through(&mut self, c: char) -> bool {
        match (*self, c) {
            (_, '\x1b') => *self = Self::Started,
            (Self::Started, '[') => *self = Self::Sequence,
            (Self::Started, _) | (Self::Sequence, '\x40'..='\x7e') => *self = Self::None,
            (Self::Sequence, _) => {}
            (Self::None, c) => return matches!(c, '\n' | '\r' | '\t' | '\x08') || !is_order(c),
        }
        false
    }
}

/// What a guest sends to a serial port, for a terminal
#[derive(Debug, Default)]
pub struct SerialText {
    escapes: Escapes,
    /// The beginning of a letter whose other bytes have not come yet
    rest: Vec<u8>,
}

impl SerialText {
    /// The next bytes, as text in UTF-8. What is no text becomes a sign that says so.
    pub fn add(&mut self, bytes: &[u8]) -> String {
        self.rest.extend(bytes);
        let mut text = String::new();
        let mut chunks = self.rest.utf8_chunks().peekable();
        let mut kept = 0;
        while let Some(chunk) = chunks.next() {
            text.push_str(chunk.valid());
            let invalid = chunk.invalid();
            let is_cut = chunks.peek().is_none()
                && std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none());
            if is_cut {
                kept = invalid.len();
            } else if !invalid.is_empty() {
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
        self.rest.drain(..self.rest.len() - kept);
        text.retain(|c| self.escapes.lets_through(c));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_stay_messages() {
        assert_eq!(harmless("a\tb\nü 漢"), "a\tb\nü 漢");
        let bad = "\x1b[2J\r\x07\u{9b}\x7f\u{202e}\u{2066}";
        assert_eq!(harmless(bad), "?[2J??????");
        assert_eq!(message("one\nB: two\r"), "one\n  B: two?");
    }

    #[test]
    fn serial_text_can_be_cut_anywhere() {
        let bytes = "a\x1b]0;b\x07\x1b[31mc\x1b[2J\u{9b}d\tü漢\r\n\x08\u{202e}e";
        let bytes = [bytes.as_bytes(), b"\xff\xe6\xbcf\x1b(g"].concat();
        let expected = "a0;bcd\tü漢\r\n\x08e\u{fffd}\u{fffd}fg";
        for length in 1..=bytes.len() {
            let mut serial = SerialText::default();
            let text: String = bytes.chunks(length).map(|part| serial.add(part)).collect();
            assert_eq!(text, expected, "{length}");
            assert!(serial.rest.is_empty());
        }
        // Not lost: it comes as soon as it is whole.
        let mut serial = SerialText::default();
        assert_eq!(serial.add(b"a\xe6\xbc"), "a");
        assert_eq!(serial.add(b"\xa2"), "漢");
    }
}
