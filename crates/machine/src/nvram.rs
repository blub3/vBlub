//! The settings memory: its contents in a new machine, and the flash chip that
//! holds it.
//!
//! The format is that of Macs from the Power Mac G4 on: two banks, of which
//! the one with valid checksums and the higher generation counts. Apple's
//! AppleCore99NVRAM and IONVRAM show how Darwin reads it. A bank has
//! partitions as the CHRP specification describes them.
//!
//! Darwin writes with the commands of Intel's flash chips (AppleCore99NVRAM).
//! OpenBIOS stores its settings directly instead, as if this were RAM, so both
//! ways have to work.

use vblub_ppc::{Bus, Ram};
use vblub_state::{Reader, StateError, Writer};

pub const BANK: usize = 0x2000;
const HEADER: usize = 16;
/// Part of a bank that Adler's checksum covers
const CHECKED_FROM: usize = 20;

const SIGNATURE: u8 = 0x5a;
/// Where the first partition after the bank's own header starts
const COMMON_START: usize = 32;
/// Firmware settings as `name=value`, each with a zero at the end
const COMMON: (u8, &str, usize) = (0x70, "common", 0x1000);
/// Mac OS 9 keeps its settings here.
const CLASSIC: (u8, &str, usize) = (0xa0, "APL,MacOS75", 0x500);
const FREE: (u8, &str) = (0x7f, "wwwwwwwwwwww");

// Commands of the flash chip
const ERASE: u8 = 0x20;
const CONFIRM: u8 = 0xd0;
const PROGRAM: u8 = 0x40;
const SHOW_CONTENTS: u8 = 0xff;
/// Status: ready, and no errors
const READY: u8 = 0x80;

#[derive(Clone, Copy, Default)]
enum State {
    /// Reading gives the contents.
    #[default]
    Contents,
    /// The first byte of a command was written, but it may also be meant for
    /// the memory itself.
    Begun { at: usize, command: u8, old: u8 },
    /// Reading gives the status.
    Status,
    /// The first byte of another command was written.
    Next { at: usize, command: u8 },
}

/// The flash chip. What the guest reads is in the ROM, where translated code
/// reads it without coming here.
pub struct Nvram {
    contents: Vec<u8>,
    state: State,
    /// Where the status covers the contents: at the start of the bank and at the
    /// last address. That is where Darwin looks.
    covered: [usize; 2],
    changed: bool,
}

impl Nvram {
    pub fn new() -> Self {
        Self {
            contents: vec![0; 2 * BANK],
            state: State::default(),
            covered: [0; 2],
            changed: false,
        }
    }

    /// Replaces the contents. `start` is the address in the ROM.
    pub fn load(&mut self, rom: &Ram, start: u32, contents: Vec<u8>) {
        assert_eq!(contents.len(), 2 * BANK);
        self.changed |= self.contents != contents;
        self.contents = contents;
        self.show(rom, start);
    }

    /// Puts the contents into the ROM and forgets unfinished commands.
    pub fn show(&mut self, rom: &Ram, start: u32) {
        rom.load(start, &self.contents)
            .expect("the ROM contains the settings memory");
        self.state = State::Contents;
    }

    pub fn contents(&self) -> &[u8] {
        &self.contents
    }

    /// Whether the contents changed since the last call. Waits for the end of a
    /// series of commands.
    pub fn take_changed(&mut self) -> bool {
        matches!(self.state, State::Contents | State::Begun { .. })
            && std::mem::take(&mut self.changed)
    }

    pub fn write(&mut self, rom: &Ram, start: u32, at: usize, bytes: &[u8]) {
        for (at, &byte) in (at..).zip(bytes) {
            if let Some(bank) = self.write_byte(at, byte) {
                _ = rom.load(start + bank as u32, &self.contents[bank..bank + BANK]);
            }
            // The ROM contains the settings memory, so this cannot fail.
            let show = |at: usize, byte| _ = rom.write_u8(start + at as u32, byte);
            match self.state {
                State::Contents | State::Begun { .. } => {
                    for at in self.covered.into_iter().chain([at]) {
                        show(at, self.contents[at]);
                    }
                }
                State::Status | State::Next { .. } => {
                    for at in self.covered {
                        show(at, self.contents[at]);
                    }
                    self.covered = [at / BANK * BANK, at];
                    for at in self.covered {
                        show(at, READY);
                    }
                }
            }
        }
    }

    /// Returns the start of a bank that was erased.
    fn write_byte(&mut self, at: usize, byte: u8) -> Option<usize> {
        match self.state {
            State::Begun {
                at: place,
                command,
                old,
            } if place == at && (command == PROGRAM || byte == CONFIRM) => {
                self.contents[at] = old;
                return self.execute(at, command, byte);
            }
            State::Contents | State::Begun { .. } => {
                self.state = match byte {
                    ERASE | PROGRAM => State::Begun {
                        at,
                        command: byte,
                        old: self.contents[at],
                    },
                    _ => State::Contents,
                };
                self.changed |= self.contents[at] != byte;
                self.contents[at] = byte;
            }
            State::Next { at: place, command }
                if place == at && (command == PROGRAM || byte == CONFIRM) =>
            {
                return self.execute(at, command, byte);
            }
            State::Status | State::Next { .. } => {
                self.state = match byte {
                    SHOW_CONTENTS => State::Contents,
                    ERASE | PROGRAM => State::Next { at, command: byte },
                    _ => State::Status,
                };
            }
        }
        None
    }

    fn execute(&mut self, at: usize, command: u8, byte: u8) -> Option<usize> {
        self.changed = true;
        self.state = State::Status;
        if command == PROGRAM {
            // Only erasing sets bits.
            self.contents[at] &= byte;
            return None;
        }
        let bank = at / BANK * BANK;
        self.contents[bank..bank + BANK].fill(0xff);
        Some(bank)
    }
}

fn put_header(partition: &mut [u8], signature: u8, name: &str, bytes: usize) {
    partition[0] = signature;
    let length = (bytes / 16) as u16;
    partition[2..4].copy_from_slice(&length.to_be_bytes());
    partition[4..4 + name.len()].copy_from_slice(name.as_bytes());
    put_checksum(partition);
}

/// The sum of the header's other bytes, in which carries are added again
fn put_checksum(partition: &mut [u8]) {
    let others = partition[..1].iter().chain(&partition[2..HEADER]);
    partition[1] = others.fold(0, |sum, &byte| {
        let (sum, carry) = u8::overflowing_add(sum, byte);
        sum + u8::from(carry)
    });
}

fn adler32(bytes: &[u8]) -> u32 {
    let (low, high) = bytes.iter().fold((1, 0), |(low, high), &byte| {
        let low = (low + u32::from(byte)) % 65521;
        (low, (high + low) % 65521)
    });
    high << 16 | low
}

/// The generation of a bank, or None if it is damaged
fn generation(bank: &[u8]) -> Option<u32> {
    let mut header = bank[..HEADER].to_vec();
    put_checksum(&mut header);
    let word = |at| u32::from_be_bytes([bank[at], bank[at + 1], bank[at + 2], bank[at + 3]]);
    let valid = bank[0] == SIGNATURE
        && header[1] == bank[1]
        && word(HEADER) == adler32(&bank[CHECKED_FROM..]);
    valid.then(|| word(CHECKED_FROM))
}

/// Mac OS X has the firmware start the system with the command `mac-boot`, which
/// OpenBIOS does not know. This script, which firmware runs first, adds it.
///
/// Then it runs the start script of the machine, which is empty unless a device
/// needs it: see `set_start_script` in `firmware_config.rs`. That is too long
/// for the settings memory, where the system needs the space. If a part of it
/// fails, the start goes on.
const SCRIPT: &str = "device-end : mac-boot boot ; base @ hex \
    : fw-byte f0000512 c@ ; \
    : run-part dup alloc-mem swap 2dup bounds do fw-byte i c! loop \
    ['] eval catch if 2drop 0 state ! .\" A start script failed\" cr then device-end ; \
    : run-parts base @ >r 9000 f0000510 w! begin 0 4 0 do 8 lshift fw-byte or loop \
    ?dup while run-part repeat r> base ! ; base ! run-parts";
/// What earlier versions wrote there
const OLD_SCRIPT: &str = ": mac-boot boot ;";

/// How the firmware starts a system, as long as none decided about it: from the disk,
/// as in a Mac. If there is a disc, `disc.fs` tries that before.
///
/// The variables have to exist: the program `nvram` of Mac OS X 10.2, and with it
/// `bless`, only changes those that do. Otherwise the installer cannot name the disk,
/// and the machine starts from the disc again.
///
/// The places are those that OpenBIOS tries without the variable, and `boot` and no
/// file are its own values. Macs have `mac-boot`, but that needs our script.
const START_SETTINGS: [(&str, &str); 3] = [
    (
        "boot-device",
        r"hd:,\\:tbxi hd:,\ppc\bootinfo.txt hd:,%BOOT",
    ),
    ("boot-file", ""),
    ("boot-command", "boot"),
];

/// Prepares the contents for the start of the machine. Returns false if both
/// banks are damaged.
///
/// The bank that counts comes first, because OpenBIOS reads only that one while
/// Darwin writes them in turn.
pub fn prepare(contents: &mut Vec<u8>) -> bool {
    let (first, second) = contents.split_at_mut(BANK);
    let generations = (generation(first), generation(second));
    if generations == (None, None) {
        return false;
    }
    if generations.0 < generations.1 {
        first.swap_with_slice(second);
    }
    // The user's own script stays.
    let script = settings(contents).find_map(|setting| setting.strip_prefix(b"nvramrc="));
    let is_old = script == Some(OLD_SCRIPT.as_bytes());
    let new: &[_] = match script {
        None => &[("use-nvramrc?", "true"), ("nvramrc", SCRIPT)],
        Some(_) if is_old => &[("nvramrc", SCRIPT)],
        Some(_) => &[],
    };
    for (name, value) in new {
        // Without enough space, the contents stay as they are.
        if let Some(changed) = with_setting(contents, name, value) {
            *contents = changed;
        }
    }
    // Without our script, the firmware has to choose between disc and disk.
    if runs_start_script(contents) {
        // Memories from earlier versions lack them, too. What a system wrote stays.
        for (name, value) in START_SETTINGS {
            if setting(contents, name).is_none()
                && let Some(changed) = with_setting(contents, name, value)
            {
                *contents = changed;
            }
        }
    }
    true
}

/// Whether no system or user chose a drive to start from
pub fn names_no_drive(contents: &[u8]) -> bool {
    let (name, value) = START_SETTINGS[0];
    setting(contents, name).is_none_or(|chosen| chosen == value.as_bytes())
}

/// Whether the firmware will run the start script of the machine. Not if the
/// user or the system has a script instead, or switched scripts off.
pub fn runs_start_script(contents: &[u8]) -> bool {
    let has = |name: &str, value: &str| {
        let expected = format!("{name}={value}");
        settings(contents).any(|setting| setting == expected.as_bytes())
    };
    has("use-nvramrc?", "true") && has("nvramrc", SCRIPT)
}

/// The settings in the first bank, as `name=value`
fn settings(contents: &[u8]) -> impl Iterator<Item = &[u8]> {
    let area = &contents[COMMON_START + HEADER..COMMON_START + COMMON.2];
    let settings = area.split(|&byte| byte == 0);
    // Nothing follows the last setting.
    settings.take_while(|setting| !setting.is_empty())
}

/// The value of a setting in the first bank
fn setting<'a>(contents: &'a [u8], name: &str) -> Option<&'a [u8]> {
    settings(contents).find_map(|setting| setting.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
}

/// Changes or adds a setting in the first bank. Returns None if it does not fit
/// or contains a zero, or if the bank is divided in an unknown way.
pub fn with_setting(contents: &[u8], name: &str, value: &str) -> Option<Vec<u8>> {
    let mut contents = contents.to_vec();
    let mut header = [0; HEADER];
    put_header(&mut header, COMMON.0, COMMON.1, COMMON.2);
    if contents[COMMON_START..][..HEADER] != header || value.contains('\0') {
        return None;
    }
    let start = format!("{name}=");
    let mut new = Vec::new();
    for setting in settings(&contents) {
        if !setting.starts_with(start.as_bytes()) {
            new.extend(setting);
            new.push(0);
        }
    }
    new.extend(format!("{start}{value}\0").as_bytes());
    let area = &mut contents[COMMON_START + HEADER..COMMON_START + COMMON.2];
    if new.len() > area.len() {
        return None;
    }
    area.fill(0);
    area[..new.len()].copy_from_slice(&new);
    let sum = adler32(&contents[CHECKED_FROM..BANK]);
    contents[HEADER..CHECKED_FROM].copy_from_slice(&sum.to_be_bytes());
    Some(contents)
}

/// Both banks of a new machine. The first one counts.
pub fn formatted() -> Vec<u8> {
    let mut bank = vec![0; BANK];
    let used = COMMON_START + COMMON.2 + CLASSIC.2;
    let mut at = 0;
    for (signature, name, bytes) in [
        (SIGNATURE, "nvram", COMMON_START),
        COMMON,
        CLASSIC,
        (FREE.0, FREE.1, BANK - used),
    ] {
        put_header(&mut bank[at..], signature, name, bytes);
        at += bytes;
    }

    let mut banks = Vec::new();
    for generation in [2u32, 1] {
        bank[CHECKED_FROM..][..4].copy_from_slice(&generation.to_be_bytes());
        let sum = adler32(&bank[CHECKED_FROM..]);
        bank[HEADER..CHECKED_FROM].copy_from_slice(&sum.to_be_bytes());
        banks.extend(&bank);
    }
    banks
}

impl vblub_state::State for Nvram {
    fn save(&self, to: &mut Writer) {
        let Self {
            contents,
            state,
            covered,
            changed,
        } = self;
        to.section("nvram", 1, |to| {
            to.bytes(contents);
            let (kind, at, command, old) = match *state {
                State::Contents => (0, 0, 0, 0),
                State::Begun { at, command, old } => (1, at, command, old),
                State::Status => (2, 0, 0, 0),
                State::Next { at, command } => (3, at, command, 0),
            };
            to.u8(kind);
            to.count(at);
            to.u8(command);
            to.u8(old);
            covered.iter().for_each(|at| to.count(*at));
            to.bool(*changed);
        });
    }

    /// What the guest sees in the ROM is restored with the ROM.
    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        const LAST: usize = 2 * BANK - 1;
        from.section("nvram", 1, |from, _| {
            let contents = from.bytes(2 * BANK)?;
            from.check(contents.len() == 2 * BANK, "size")?;
            let (kind, at) = (from.u8()?, from.count(LAST)?);
            let (command, old) = (from.u8()?, from.u8()?);
            let state = match (kind, command) {
                (0, _) => State::Contents,
                (1, ERASE | PROGRAM) => State::Begun { at, command, old },
                (2, _) => State::Status,
                (3, ERASE | PROGRAM) => State::Next { at, command },
                _ => return Err(from.invalid("command")),
            };
            *self = Self {
                contents,
                state,
                covered: [from.count(LAST)?, from.count(LAST)?],
                changed: from.bool()?,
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
    fn partitions_fill_each_bank() {
        let banks = formatted();
        for (n, bank) in banks.chunks(BANK).enumerate() {
            let mut names = Vec::new();
            let mut at = 0;
            while at < BANK {
                let header = &bank[at..at + HEADER];
                // All bytes together, without the checksum itself
                let sum = header.iter().map(|&b| u32::from(b)).sum::<u32>();
                let sum = sum - u32::from(header[1]);
                assert_eq!((sum - 1) % 255 + 1, header[1].into());
                names.push(String::from_utf8(header[4..].to_vec()).unwrap());
                at += 16 * usize::from(u16::from_be_bytes([header[2], header[3]]));
            }
            assert_eq!(at, BANK);
            let names: Vec<_> = names.iter().map(|n| n.trim_end_matches('\0')).collect();
            assert_eq!(names, ["nvram", "common", "APL,MacOS75", "wwwwwwwwwwww"]);
            assert_eq!(bank[23], 2 - n as u8);
            assert_eq!(bank[16..20], adler32(&bank[20..]).to_be_bytes());
            assert_eq!(generation(bank), Some(2 - n as u32));
        }
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    #[test]
    fn settings_replace_the_old_ones() {
        let all = |contents: &[u8]| {
            let all: Vec<_> = settings(contents).map(|s| s.to_vec()).collect();
            String::from_utf8(all.join(&b' ')).unwrap()
        };
        let mut contents = formatted();
        assert_eq!(all(&contents), "");
        for (name, value) in [("a", "1"), ("boot-args", "-v"), ("boot-args", "-x")] {
            contents = with_setting(&contents, name, value).unwrap();
        }
        assert_eq!(all(&contents), "a=1 boot-args=-x");
        assert_eq!(generation(&contents[..BANK]), Some(2));
        assert_eq!(with_setting(&contents, "a", "b\0c"), None);
        assert_eq!(with_setting(&contents, "a", &"x".repeat(0x1000)), None);

        assert!(prepare(&mut contents));
        let script = format!("nvramrc={SCRIPT}");
        let start = START_SETTINGS.map(|(name, value)| format!("{name}={value}"));
        let start = start.join(" ");
        let expected = format!("a=1 boot-args=-x use-nvramrc?=true {script} {start}");
        assert_eq!(all(&contents), expected);
        assert!(runs_start_script(&contents) && names_no_drive(&contents));
        let off = with_setting(&contents, "use-nvramrc?", "false").unwrap();
        assert!(!runs_start_script(&off));
        // One that is there already, and one from an earlier version
        assert!(prepare(&mut contents));
        assert_eq!(all(&contents), expected);
        let mut contents = formatted();
        let on = ("use-nvramrc?", "true");
        for (name, value) in [on, ("nvramrc", OLD_SCRIPT), ("a", "1")] {
            contents = with_setting(&contents, name, value).unwrap();
        }
        assert!(prepare(&mut contents));
        assert_eq!(
            all(&contents),
            format!("use-nvramrc?=true a=1 {script} {start}")
        );
        // Most of the space is for the system.
        assert!(script.len() < 0x180);
        // The user's own script stays.
        let mut contents = with_setting(&formatted(), "nvramrc", "beep").unwrap();
        assert!(prepare(&mut contents));
        assert_eq!(all(&contents), "nvramrc=beep");
        assert!(!runs_start_script(&contents) && names_no_drive(&contents));
        // So does what a system wrote about the start; only the rest is added.
        let mut contents = formatted();
        for (name, value) in [("boot-command", "mac-boot"), ("boot-device", "")] {
            contents = with_setting(&contents, name, value).unwrap();
        }
        assert!(prepare(&mut contents));
        let expected = "boot-command=mac-boot boot-device= use-nvramrc?=true";
        assert_eq!(all(&contents), format!("{expected} {script} boot-file="));
        assert!(!names_no_drive(&contents));
        // A full memory stays usable.
        let mut contents = with_setting(&formatted(), "a", &"x".repeat(0xf00)).unwrap();
        assert!(prepare(&mut contents));
        assert!(all(&contents).starts_with("a=xxx") && generation(&contents[..BANK]).is_some());
        contents[COMMON_START + 3] ^= 1;
        assert_eq!(with_setting(&contents, "a", "1"), None);
    }

    /// Writes one bank as Darwin does, and checks what it sees meanwhile.
    fn write_bank(nvram: &mut Nvram, rom: &Ram, bank: usize, new: &[u8]) {
        let mut put = |at: usize, byte| nvram.write(rom, START, bank + at, &[byte]);
        let get = |at: usize| rom.read_u8(START + (bank + at) as u32).unwrap();
        put(0, ERASE);
        put(0, CONFIRM);
        assert_eq!(get(0), READY);
        put(0, SHOW_CONTENTS);
        assert!((0..BANK).all(|at| get(at) == 0xff));
        for (at, &byte) in new.iter().enumerate() {
            put(at, PROGRAM);
            put(at, byte);
            assert_eq!(get(0), READY);
        }
        put(0, SHOW_CONTENTS);
        assert!((0..BANK).all(|at| get(at) == new[at]));
    }

    const START: u32 = 0x4000;

    fn chip() -> (Nvram, Ram) {
        let (mut nvram, rom) = (Nvram::new(), Ram::new(0x1_0000));
        nvram.load(&rom, START, formatted());
        assert!(nvram.take_changed() && !nvram.take_changed());
        (nvram, rom)
    }

    #[test]
    fn darwin_writes_the_other_bank_with_commands() {
        let (mut nvram, rom) = chip();
        let old = nvram.contents()[..BANK].to_vec();
        // Every value, also those that are commands
        let mut new: Vec<_> = (0..BANK).map(|at| (at ^ at >> 8) as u8).collect();
        write_bank(&mut nvram, &rom, BANK, &new);
        assert_eq!(nvram.contents(), [&old[..], &new].concat());
        assert!(nvram.take_changed());

        // A newer bank comes first after a restart, a damaged one does not.
        new.copy_from_slice(&old);
        new[CHECKED_FROM + 3] = 3;
        write_bank(&mut nvram, &rom, BANK, &new);
        let mut contents = nvram.contents().to_vec();
        assert!(prepare(&mut contents));
        assert_eq!(contents[BANK..], new);
        let sum = adler32(&new[CHECKED_FROM..]);
        new[HEADER..CHECKED_FROM].copy_from_slice(&sum.to_be_bytes());
        write_bank(&mut nvram, &rom, BANK, &new);
        let mut contents = nvram.contents().to_vec();
        assert!(prepare(&mut contents));
        assert_eq!(contents[BANK..], old);
        assert_eq!(generation(&contents[..BANK]), Some(3));
        assert!(!prepare(&mut vec![0; 2 * BANK]));
    }

    #[test]
    fn changes_are_complete_when_they_are_reported() {
        let (mut nvram, rom) = chip();
        for byte in [ERASE, CONFIRM, PROGRAM, 0x12] {
            nvram.write(&rom, START, 5, &[byte]);
            // The chip may still get a plain byte that looks like a command.
            assert_eq!(nvram.take_changed(), byte == ERASE);
        }
        nvram.write(&rom, START, 0, &[SHOW_CONTENTS]);
        assert!(nvram.take_changed());
        assert_eq!(nvram.contents()[4..7], [0xff, 0x12, 0xff]);
        // Programming cannot set bits.
        for byte in [PROGRAM, 0xf0, SHOW_CONTENTS] {
            nvram.write(&rom, START, 5, &[byte]);
        }
        assert_eq!(nvram.contents()[5], 0x10);
    }

    #[test]
    fn firmware_can_store_directly() {
        let (mut nvram, rom) = chip();
        let text = [PROGRAM, ERASE, CONFIRM, ERASE, 0x31, PROGRAM, 0];
        nvram.write(&rom, START, 100, &text[..4]);
        for (at, &byte) in text.iter().enumerate().skip(4) {
            nvram.write(&rom, START, 100 + at, &[byte]);
        }
        assert_eq!(nvram.contents()[100..107], text);
        let shown = (100..107).map(|at| rom.read_u8(START + at).unwrap());
        assert!(shown.eq(text));
        assert!(nvram.take_changed());
    }

    /// Both flash chips see the same writes, one of them being replaced before
    /// each.
    #[test]
    fn state_continues_between_all_commands() {
        let bytes = |rom: &Ram| -> Vec<_> {
            let cells = (START..).step_by(8).take(2 * BANK / 8);
            cells.map(|at| rom.read_u64(at).unwrap()).collect()
        };
        let ((mut one, rom), (mut other, other_rom)) = (chip(), chip());
        let writes = [
            (7, ERASE),
            (7, 0x33), // not a command after all
            (7, PROGRAM),
            (7, 0x12),
            (9, PROGRAM), // begun while the status shows
            (9, 0x34),
            (BANK, ERASE),
            (BANK, CONFIRM),
            (0, SHOW_CONTENTS),
            (3, PROGRAM),
            (4, 1),
        ];
        for (at, byte) in writes {
            let mut next = Nvram::new();
            testing::transfer(&other, &mut next);
            other = next;
            one.write(&rom, START, at, &[byte]);
            other.write(&other_rom, START, at, &[byte]);
            assert_eq!(one.contents(), other.contents());
            assert_eq!(bytes(&rom), bytes(&other_rom));
            assert_eq!(one.take_changed(), other.take_changed());
        }
    }

    #[test]
    fn damaged_state_is_refused() {
        let (mut nvram, rom) = chip();
        nvram.write(&rom, START, 2 * BANK - 1, &[PROGRAM]);
        testing::damage(&nvram, Nvram::new, |nvram| {
            for (at, byte) in [(2 * BANK - 1, 1), (0, ERASE), (0, CONFIRM)] {
                nvram.write(&rom, START, at, &[byte]);
            }
            nvram.take_changed();
        });
    }
}
