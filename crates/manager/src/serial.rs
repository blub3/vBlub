//! What a guest sent to its serial port, as a terminal would show it

use std::collections::VecDeque;
use vblub_control::terminal::Escapes;

const MAX_LINES: usize = 1000;
const MAX_COLUMNS: usize = 1000;
const TAB: usize = 8;

/// The last lines. Colours and other sequences for terminals are left out.
#[derive(Clone, Debug, Default)]
pub struct SerialLog {
    lines: VecDeque<String>,
    /// The last line, which can still change
    line: Vec<char>,
    column: usize,
    escapes: Escapes,
}

impl SerialLog {
    /// Takes in the text of [`vblub_control::Event::Serial`].
    pub fn add(&mut self, text: &str) {
        for c in text.chars() {
            if !self.escapes.lets_through(c) {
                continue;
            }
            match c {
                '\n' => self.end_line(),
                '\r' => self.column = 0,
                '\x08' => self.column = self.column.saturating_sub(1),
                '\t' => {
                    for _ in self.column % TAB..TAB {
                        self.put(' ');
                    }
                }
                c => self.put(c),
            }
        }
    }

    fn put(&mut self, c: char) {
        if self.column == MAX_COLUMNS {
            self.end_line();
        }
        match self.line.get_mut(self.column) {
            Some(old) => *old = c,
            None => self.line.push(c),
        }
        self.column += 1;
    }

    fn end_line(&mut self) {
        self.lines.push_back(self.line.drain(..).collect());
        self.column = 0;
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.line.is_empty()
    }

    pub fn text(&self) -> String {
        let mut text = String::new();
        for line in &self.lines {
            text.push_str(line);
            text.push('\n');
        }
        text.extend(&self.line);
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_looks_as_on_a_terminal() {
        let mut log = SerialLog::default();
        assert!(log.is_empty());
        log.add("\x1b[1;32mhello\x1b[0m\r\na\tb\x07\r\n50 %\r10");
        assert_eq!(log.text(), "hello\na       b\n10 %");
        // A sequence can be cut between two messages.
        log.add("\x1b");
        log.add("[2");
        log.add("K0\x08 %\n\r\u{fc}");
        assert_eq!(log.text(), "hello\na       b\n10 %\n\u{fc}");
    }

    #[test]
    fn old_lines_go_away() {
        let mut log = SerialLog::default();
        for n in 0..2 * MAX_LINES {
            log.add(&format!("{n}\n"));
        }
        log.add(&"x".repeat(MAX_COLUMNS + 1));
        let text = log.text();
        assert_eq!(text.lines().count(), MAX_LINES);
        assert!(text.ends_with("xx\nx"), "the long line was cut");
        assert!(!text.contains("\n999\n"));
    }
}
