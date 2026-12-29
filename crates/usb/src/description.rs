//! What a device can do, from the bytes with which it describes itself (USB
//! specification 2.0, 9.5 and 9.6). Nobody knows who built it, so any bytes may come.

const CONFIGURATION: u8 = 2;
const INTERFACE: u8 = 4;
const ENDPOINT: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bulk,
    Interrupt,
    /// Those of control and of sound and pictures, which no order uses
    Other,
}

/// An endpoint
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// 1 to 15, with 0x80 if it sends
    pub address: u8,
    pub kind: Kind,
}

/// One of the settings of an interface, with its lines
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    pub interface: u8,
    pub number: u8,
    pub lines: Vec<Line>,
}

/// One configuration of a device
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub configuration: u8,
    pub settings: Vec<Setting>,
}

impl Description {
    /// `bytes` describe the device or its configurations. None if they are not whole,
    /// or if the configuration is not there.
    ///
    /// A setting that makes something of another class out of its interface is left out, so no
    /// machine can choose it: whether a machine may get the device was decided by the first.
    pub fn read(bytes: &[u8], configuration: u8) -> Option<Self> {
        // With their classes
        let mut settings: Vec<(Option<u8>, Setting)> = vec![];
        let (mut is_there, mut is_meant) = (false, false);
        let mut rest = bytes;
        while let Some(&length) = rest.first() {
            let (part, others) = rest.split_at_checked(length.into())?;
            rest = others;
            match *part {
                [] | [_] => return None,
                [_, CONFIGURATION, _, _, _, number, ..] => {
                    // Two with the same number are not to be told apart.
                    if is_there && number == configuration {
                        return None;
                    }
                    is_meant = number == configuration;
                    is_there |= is_meant;
                }
                [_, INTERFACE, interface, number, ref more @ ..] if is_meant => {
                    let setting = Setting {
                        interface,
                        number,
                        lines: vec![],
                    };
                    settings.push((more.get(1).copied(), setting));
                }
                [_, ENDPOINT, address, kind, ..] if is_meant => {
                    let kind = match kind & 3 {
                        2 => Kind::Bulk,
                        3 => Kind::Interrupt,
                        _ => Kind::Other,
                    };
                    let address = address & 0x8f;
                    settings.last_mut()?.1.lines.push(Line { address, kind });
                }
                // One that is too short to say anything
                [_, CONFIGURATION, ..] => return None,
                [_, INTERFACE | ENDPOINT, ..] if is_meant => return None,
                _ => {}
            }
        }
        let mut first = settings.clone();
        first.retain(|(_, one)| one.number == 0);
        let is_like_first = |(class, setting): &(Option<u8>, Setting)| {
            let mut first = first.iter();
            let first = first.find(|(_, one)| one.interface == setting.interface);
            first.is_some_and(|(of_first, _)| of_first == class)
        };
        settings.retain(is_like_first);
        is_there.then_some(Self {
            configuration,
            settings: settings.into_iter().map(|(_, setting)| setting).collect(),
        })
    }

    pub fn setting(&self, interface: u8, number: u8) -> Option<&Setting> {
        let mut settings = self.settings.iter();
        settings.find(|one| (one.interface, one.number) == (interface, number))
    }

    /// Whether the interface has more than one setting
    pub fn has_choice(&self, interface: u8) -> bool {
        let settings = self.settings.iter();
        settings.filter(|one| one.interface == interface).count() > 1
    }
}

/// A device with two configurations. The second has a stick with two settings, and
/// something with a line of reports and one for sound.
#[cfg(test)]
pub(crate) const BYTES: &[u8] = &[
    18, 1, 0, 2, 0, 0, 0, 64, 9, 0x12, 9, 0, 0, 1, 1, 2, 3, 2, // The device
    9, 2, 25, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 1, 255, 0, 0, 0, 7, 5, 0x81, 2, 64, 0, 0, //
    9, 2, 0, 0, 2, 2, 0, 0x80, 50, // The second
    9, 4, 0, 0, 2, 8, 6, 80, 0, 7, 5, 0x81, 2, 0, 2, 0, 7, 5, 2, 2, 0, 2, 0, //
    9, 4, 0, 1, 1, 8, 6, 98, 0, 7, 5, 0x83, 2, 0, 2, 0, //
    9, 4, 1, 0, 3, 255, 0, 0, 0, 5, 36, 0, 0, 0, 7, 5, 0x84, 3, 8, 0, 10, //
    7, 5, 5, 1, 8, 0, 1, 7, 5, 6, 2, 0, 2, 0,
];

#[test]
fn the_right_configuration_is_read() {
    let line = |address, kind| Line { address, kind };
    let setting = |interface, number, lines: &[Line]| Setting {
        interface,
        number,
        lines: lines.to_vec(),
    };
    let first = Description::read(BYTES, 1).unwrap();
    assert_eq!(first.settings, [setting(0, 0, &[line(0x81, Kind::Bulk)])]);
    let second = Description::read(BYTES, 2).unwrap();
    let stick = [line(0x81, Kind::Bulk), line(2, Kind::Bulk)];
    let other = [
        line(0x84, Kind::Interrupt),
        line(5, Kind::Other),
        line(6, Kind::Bulk),
    ];
    let expected = [
        setting(0, 0, &stick),
        setting(0, 1, &[line(0x83, Kind::Bulk)]),
        setting(1, 0, &other),
    ];
    assert_eq!(second.settings, expected);
    assert_eq!(second.setting(0, 1), Some(&expected[1]));
    assert_eq!(second.setting(1, 1), None);
    assert!(second.has_choice(0) && !second.has_choice(1));
    assert_eq!(Description::read(BYTES, 3), None);
    assert_eq!(Description::read(&[], 0), None);
}

#[test]
fn any_bytes_may_come() {
    for at in 0..BYTES.len() {
        for byte in 0..=255 {
            let mut bad = BYTES.to_vec();
            bad[at] = byte;
            _ = Description::read(&bad, 2);
            _ = Description::read(&bad[..at], 2);
        }
    }
    // Two with the same number
    let twice = [&BYTES[18..], &BYTES[18..]].concat();
    assert_eq!(Description::read(&twice, 1), None);
}

/// The rule for what a machine may get looks at the setting that this computer uses. A device
/// could have something else in another one, which the machine could choose.
#[test]
fn a_setting_of_another_kind_is_not_there() {
    const HID: u8 = 3;
    const STORAGE: u8 = 8;
    let setting = |number, class| [9, 4, 0, number, 1, class, 6, 80, 0, 7, 5, 0x81, 2, 0, 2, 0];
    let read = |settings: &[[u8; 16]]| {
        let bytes = [&[9, 2, 0, 0, 1, 1, 0, 0x80, 50][..], &settings.concat()].concat();
        let description = Description::read(&bytes, 1).unwrap();
        let settings = description.settings.iter();
        settings
            .map(|one| (one.number, one.lines.len()))
            .collect::<Vec<_>>()
    };
    // As sticks with a faster way have them
    let both = [setting(0, STORAGE), setting(1, STORAGE)];
    assert_eq!(read(&both), [(0, 1), (1, 1)]);
    let (stick, other) = (setting(0, STORAGE), setting(1, HID));
    assert_eq!(read(&[stick, other]), [(0, 1)]);
    assert_eq!(read(&[other, stick]), [(0, 1)]);
    assert_eq!(read(&[other]), []);
}
