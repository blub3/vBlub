//! The device through which an emulator tells OpenBIOS about the machine
//! (QEMU documentation, "QEMU Firmware Configuration (fw_cfg) Device").
//!
//! The guest writes the key of an item to the selector and then reads the
//! item's bytes in order.

use crate::{
    board::{Access, NVRAM_BASE, Outcome},
    display,
};
use std::collections::BTreeMap;
use vblub_state::{Reader, State, StateError, Writer};

/// Which kind of drive to start from if the settings memory does not say it
const START_FROM: u16 = 0x0c;
/// Whether the console is on the serial port instead of the screen
const CONSOLE_ON_SERIAL: u16 = 4;

/// The start script of the machine, which the script in the settings memory
/// runs. For each part: its length, big-endian, and that much Forth. Zeros
/// follow, as after every item, and end it. This is our own item, with a number
/// that no document gives to another.
const START_SCRIPT: u16 = 0x9000;
/// Our own item, too, which the guest does not read. If it is there, this start
/// is from the disc, whatever the settings memory says. It is an item so that a
/// saved machine has it.
const THIS_START_FROM_DISC: u16 = 0x9001;
/// The same for all starts: the settings memory names no drive that a system or a
/// person chose.
const NO_DRIVE_IS_CHOSEN: u16 = 0x9002;

/// More than any item has
const MAX_ITEM: usize = 1 << 20;

/// Makes a part of the start script from a file with Forth: its lines without
/// the comments, one after the other.
pub fn joined_lines(source: &str) -> String {
    let lines = source.lines().map(str::trim);
    let lines = lines.filter(|line| !line.starts_with('\\') && !line.is_empty());
    lines.collect::<Vec<_>>().join(" ")
}

fn add_part(script: &mut Vec<u8>, part: &str) {
    script.extend((part.len() as u32).to_be_bytes());
    script.extend(part.as_bytes());
}

pub struct FirmwareConfig {
    items: BTreeMap<u16, Vec<u8>>,
    selected: u16,
    position: usize,
}

impl FirmwareConfig {
    pub fn new(ram_bytes: u32) -> Self {
        // Numbers are little-endian.
        let numbers = [
            // Features: only the traditional interface
            (0x0001, 1),
            (0x0003, ram_bytes),
            (CONSOLE_ON_SERIAL, 1),
            // Width, height and depth of the picture
            (0x8000, display::FIRMWARE_MODE[0]),
            (0x8001, display::FIRMWARE_MODE[1]),
            (0x8002, display::FIRMWARE_MODE[2]),
            // Processors: present and possible
            (0x0005, 1),
            (0x000f, 1),
            // Kind of machine: Power Mac with UniNorth
            (0x0006, 1),
            // Clocks: time base, processor, bus
            (0x8003, crate::TIME_BASE_HZ),
            (0x8004, 1_000_000_000),
            (0x8008, NVRAM_BASE),
            // Its bytes follow each other without gaps.
            (0x800a, 1),
            // Power management: a PMU, with keyboard and mouse on USB
            (0x800b, 1),
            (0x8009, 4 * crate::TIME_BASE_HZ),
        ];
        let mut items: BTreeMap<_, _> = numbers
            .into_iter()
            .map(|(key, value): (u16, u32)| (key, value.to_le_bytes().to_vec()))
            .collect();
        // The signature every such device has
        items.insert(0, b"QEMU".to_vec());
        let mut config = Self {
            items,
            selected: 0,
            position: 0,
        };
        config.start_from_disc(false);
        config
    }

    pub fn use_screen(&mut self) {
        self.items.insert(CONSOLE_ON_SERIAL, vec![0; 4]);
    }

    /// Lets the firmware run scripts before it starts a system, one for each
    /// device that needs it.
    pub fn set_start_script(&mut self, parts: &[String]) {
        self.items.remove(&START_SCRIPT);
        for part in parts.iter().filter(|part| !part.is_empty()) {
            self.add_start_script(part);
        }
    }

    /// Lets the firmware run one more script after the others.
    pub fn add_start_script(&mut self, part: &str) {
        add_part(self.items.entry(START_SCRIPT).or_default(), part);
    }

    pub fn has_start_script(&self) -> bool {
        self.items.contains_key(&START_SCRIPT)
    }

    /// Decides about the current start: from the disc, or as the settings memory
    /// says. Counts until the firmware reads its scripts.
    pub fn set_this_start_from_disc(&mut self, disc: bool) {
        self.set_mark(THIS_START_FROM_DISC, disc);
    }

    /// Without a choice, a disc comes first.
    pub fn set_drive_is_chosen(&mut self, chosen: bool) {
        self.set_mark(NO_DRIVE_IS_CHOSEN, !chosen);
    }

    fn set_mark(&mut self, key: u16, there: bool) {
        if there {
            self.items.insert(key, Vec::new());
        } else {
            self.items.remove(&key);
        }
    }

    /// Puts the script that chooses the disc before the others, or takes it away.
    fn choose_drive(&mut self, disc: bool) {
        let mut script = Vec::new();
        add_part(&mut script, &joined_lines(include_str!("disc.fs")));
        let old = self.items.remove(&START_SCRIPT).unwrap_or_default();
        let others = old.strip_prefix(&script[..]).unwrap_or(&old);
        if !disc {
            script.clear();
        }
        script.extend(others);
        if !script.is_empty() {
            self.items.insert(START_SCRIPT, script);
        }
    }

    /// Names the kind of drive with the letter that PCs give it.
    pub fn start_from_disc(&mut self, disc: bool) {
        let letter = if disc { b'd' } else { b'c' };
        self.items
            .insert(START_FROM, u32::from(letter).to_le_bytes().to_vec());
    }

    /// The selector is at offset 0 and the data at offset 2. If there is a disc,
    /// `disc_key` tells whether the key is held that starts a Mac from it.
    pub fn access(&mut self, offset: u32, access: Access, disc_key: Option<bool>) -> Outcome {
        match (offset, access) {
            (0, Access::Write(&[high, low])) => {
                self.selected = u16::from_be_bytes([high, low]);
                self.position = 0;
                if self.selected == START_SCRIPT {
                    let marks = [THIS_START_FROM_DISC, NO_DRIVE_IS_CHOSEN];
                    let wanted = marks.iter().any(|mark| self.items.contains_key(mark));
                    self.choose_drive(disc_key.is_some_and(|key| key || wanted));
                }
                // Most machines have none.
                let known = self.selected == START_SCRIPT;
                if !known && !self.items.contains_key(&self.selected) {
                    return Outcome::UnknownFirmwareItem(self.selected);
                }
            }
            (2, Access::Read(data)) => {
                // Zeros follow the end of an item.
                let item = self.items.get(&self.selected);
                for byte in data {
                    *byte = item
                        .and_then(|item| item.get(self.position))
                        .copied()
                        .unwrap_or(0);
                    self.position = self.position.saturating_add(1);
                }
            }
            // Data can no longer be written this way.
            (2, Access::Write(_)) => {}
            _ => return Outcome::UnknownRegister,
        }
        Outcome::Done
    }
}

impl State for FirmwareConfig {
    fn save(&self, to: &mut Writer) {
        let Self {
            items,
            selected,
            position,
        } = self;
        to.section("firmware-config", 1, |to| {
            to.count(items.len());
            for (key, item) in items {
                to.u16(*key);
                to.bytes(item);
            }
            to.u16(*selected);
            to.count(*position);
        });
    }

    /// The items become those of the saved machine.
    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("firmware-config", 1, |from, _| {
            let mut items = BTreeMap::new();
            for _ in 0..from.count(usize::from(u16::MAX) + 1)? {
                let key = from.u16()?;
                let is_next = items.last_key_value().is_none_or(|(last, _)| *last < key);
                from.check(is_next, "key of an item")?;
                items.insert(key, from.bytes(MAX_ITEM)?);
            }
            *self = Self {
                items,
                selected: from.u16()?,
                position: from.count(usize::MAX)?,
            };
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::testing;

    #[test]
    fn scripts_have_no_comments() {
        let source = "\\ A comment\n: one 1 ;\n\n  one .\n";
        assert_eq!(joined_lines(source), ": one 1 ; one .");
    }

    #[test]
    fn state_continues_inside_an_item() {
        let read = |config: &mut FirmwareConfig| {
            let mut data = [0; 3];
            config.access(2, Access::Read(&mut data), None);
            data
        };
        let mut config = FirmwareConfig::new(64 << 20);
        config.start_from_disc(true);
        config.access(0, Access::Write(&[0, 0]), None);
        assert_eq!(read(&mut config), *b"QEM");
        let fresh = || FirmwareConfig::new(1 << 20);
        let mut other = fresh();
        testing::transfer(&config, &mut other);
        assert_eq!(read(&mut other), *b"U\0\0");
        other.access(0, Access::Write(&START_FROM.to_be_bytes()), None);
        assert_eq!(read(&mut other), *b"d\0\0");
        testing::damage(&config, fresh, |config| _ = read(config));

        // In the middle of the start script, whose text comes along
        config.set_start_script(&["ab".into(), String::new(), "c".into()]);
        config.access(0, Access::Write(&START_SCRIPT.to_be_bytes()), None);
        assert_eq!(read(&mut config), [0; 3]);
        testing::transfer(&config, &mut other);
        assert!(other.has_start_script());
        assert_eq!(read(&mut other), *b"\x02ab");
        assert_eq!(read(&mut other), [0; 3]);
        assert_eq!(read(&mut other), *b"\x01c\0");
        // Without parts it is empty, which is nothing to report.
        config.set_start_script(&[]);
        let outcome = config.access(0, Access::Write(&START_SCRIPT.to_be_bytes()), None);
        assert!(matches!(outcome, Outcome::Done) && !config.has_start_script());
        assert_eq!(read(&mut config), [0; 3]);
    }

    #[test]
    fn this_start_is_from_the_disc() {
        let mut config = FirmwareConfig::new(1 << 20);
        config.set_start_script(&["ab".into()]);
        let script = |config: &mut FirmwareConfig, key| {
            config.access(0, Access::Write(&START_SCRIPT.to_be_bytes()), key);
            String::from_utf8_lossy(&config.items[&START_SCRIPT]).into_owned()
        };
        let others = "\0\0\0\x02ab";
        assert_eq!(script(&mut config, Some(false)), others);
        // The key counts at the moment when the firmware asks.
        for _ in 0..2 {
            let with_disc = script(&mut config, Some(true));
            assert!(with_disc.contains("cd:") && with_disc.ends_with(others));
        }
        assert_eq!(script(&mut config, Some(false)), others);
        // The order counts until it is taken back, also in a saved machine.
        config.set_this_start_from_disc(true);
        let mut other = FirmwareConfig::new(1 << 20);
        testing::transfer(&config, &mut other);
        config.set_this_start_from_disc(false);
        assert!(script(&mut other, Some(false)).contains("cd:"));
        // An empty drive is never asked.
        assert_eq!(script(&mut other, None), others);
        assert_eq!(script(&mut config, Some(false)), others);
        config.set_drive_is_chosen(false);
        testing::transfer(&config, &mut other);
        assert!(script(&mut other, Some(false)).contains("cd:"));
        assert_eq!(script(&mut other, None), others);
        config.set_drive_is_chosen(true);
        assert_eq!(script(&mut config, Some(false)), others);
    }
}
