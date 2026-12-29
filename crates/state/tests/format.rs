use vblub_state::{Problem, Reader, State, StateError, Writer, restore, save, testing};

#[derive(Clone, Debug, Default, PartialEq)]
struct Part {
    number: u16,
    wide: [u128; 2],
    flag: bool,
    data: Vec<u8>,
    choice: Option<u64>,
    position: usize,
}

const MAX_DATA: usize = 100;

impl State for Part {
    fn save(&self, to: &mut Writer) {
        let Self {
            number,
            wide,
            flag,
            data,
            choice,
            position,
        } = self;
        to.section("part", 2, |to| {
            to.u16(*number);
            to.u128s(wide);
            to.section("inner", 1, |to| to.bool(*flag));
            to.bytes(data);
            to.option(*choice, Writer::u64);
            to.count(*position);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("part", 2, |from, version| {
            self.number = from.u16()?;
            self.wide = from.u128s()?;
            self.flag = from.section("inner", 1, |from, _| from.bool())?;
            self.data = from.bytes(MAX_DATA)?;
            // Version 1 did not have it.
            self.choice = if version >= 2 {
                from.option(Reader::u64)?
            } else {
                None
            };
            self.position = from.count(self.data.len())?;
            Ok(())
        })
    }
}

fn example() -> Part {
    Part {
        number: 0x1234,
        wide: [1 << 127, 5],
        flag: true,
        data: vec![7, 8, 9],
        choice: Some(u64::MAX - 1),
        position: 3,
    }
}

/// A part that only writes or only reads what a test needs
struct Raw<W, R>(W, R);

impl<W: Fn(&mut Writer), R: Fn(&mut Reader) -> Result<(), StateError>> State for Raw<W, R> {
    fn save(&self, to: &mut Writer) {
        self.0(to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.1(from)
    }
}

/// What reading gives after writing
fn problem(
    write: impl Fn(&mut Writer),
    read: impl Fn(&mut Reader) -> Result<(), StateError>,
) -> Option<(&'static str, Problem)> {
    let mut raw = Raw(write, read);
    let saved = save(&raw);
    let result = restore(&mut raw, &saved);
    result.err().map(|error| (error.section, error.problem))
}

#[test]
fn values_come_back() {
    let mut copy = Part::default();
    testing::transfer(&example(), &mut copy);
    assert_eq!(copy, example());
    testing::transfer(&Part::default(), &mut copy);
    assert_eq!(copy, Part::default());
}

/// Files of users depend on this.
#[test]
fn the_format_stays_the_same() {
    let raw = Raw(
        |to: &mut Writer| {
            to.section("ab", 0x0102, |to| {
                to.u32(0x0a0b_0c0d);
                to.bytes(&[9]);
            });
        },
        |_: &mut Reader| Ok(()),
    );
    let saved = save(&raw);
    let (contents, _checksum) = saved.split_last_chunk::<4>().unwrap();
    let mut expected = b"vBlub\0\0\0\x01\0".to_vec();
    expected.extend(b"\x02ab\x02\x01\x0d\0\0\0\0\0\0\0");
    expected.extend(b"\x0d\x0c\x0b\x0a\x01\0\0\0\0\0\0\0\x09");
    assert_eq!(contents, expected);
}

#[test]
fn damaged_data_are_refused() {
    testing::damage(&example(), Part::default, |part| {
        assert!(part.position <= part.data.len());
    });
    let saved = save(&example());
    let error = |data: &[u8]| restore(&mut Part::default(), data).unwrap_err().problem;
    assert_eq!(error(b""), Problem::NotAState);
    assert_eq!(error(b"something else"), Problem::NotAState);
    assert_eq!(error(&saved[..saved.len() - 1]), Problem::Damaged);
    let mut newer = saved.clone();
    newer[8] = 2;
    assert_eq!(error(&newer), Problem::UnknownVersion(2));
}

#[test]
fn sections_must_be_the_expected_ones() {
    let read = |from: &mut Reader| from.section("a", 2, |from, _| from.u8().map(drop));
    let write = |name, version, bytes: &'static [u8]| {
        move |to: &mut Writer| {
            to.section(name, version, |to| {
                bytes.iter().for_each(|byte| to.u8(*byte))
            });
        }
    };
    assert_eq!(problem(write("a", 1, &[1]), read), None);
    assert_eq!(problem(write("a", 2, &[1]), read), None);
    for (name, version, bytes, expected) in [
        ("b", 1, &[1][..], Problem::WrongSection),
        ("ab", 1, &[1], Problem::WrongSection),
        ("a", 0, &[1], Problem::UnknownVersion(0)),
        ("a", 3, &[1], Problem::UnknownVersion(3)),
        ("a", 1, &[], Problem::TooShort),
        ("a", 1, &[1, 2], Problem::TooLong),
    ] {
        let found = problem(write(name, version, bytes), read);
        assert_eq!(found, Some(("a", expected)));
    }
    // One section too many
    let twice = |to: &mut Writer| (0..2).for_each(|_| to.section("a", 1, |to| to.u8(1)));
    assert_eq!(problem(twice, read), Some(("", Problem::TooLong)));
}

/// A section cannot read what follows it.
#[test]
fn sections_end_where_they_say() {
    let write = |to: &mut Writer| {
        to.section("a", 1, |to| to.u8(1));
        to.section("b", 1, |to| to.u8(2));
    };
    let read = |from: &mut Reader| from.section("a", 1, |from, _| from.u16().map(drop));
    assert_eq!(problem(write, read), Some(("a", Problem::TooShort)));
}

#[test]
fn lengths_are_checked_before_they_are_used() {
    for length in [5, 1 << 40, u64::MAX] {
        let write = move |to: &mut Writer| to.u64(length);
        let read = |from: &mut Reader| from.bytes(usize::MAX).map(drop);
        assert_eq!(problem(write, read), Some(("", Problem::TooShort)));
        let read = |from: &mut Reader| from.bytes(4).map(drop);
        let expected = Problem::Invalid("a number is too large");
        assert_eq!(problem(write, read), Some(("", expected)));
    }
}

#[test]
fn parts_can_refuse_values() {
    let write = |to: &mut Writer| to.section("a", 1, |to| to.u8(2));
    let read = |from: &mut Reader| from.section("a", 1, |from, _| from.bool().map(drop));
    let expected = Problem::Invalid("neither true nor false");
    assert_eq!(problem(write, read), Some(("a", expected)));
    let read = |from: &mut Reader| {
        from.section("a", 1, |from, _| {
            let value = from.u8()?;
            from.check(value == 2, "value")?;
            from.check_same(value == 3, "size")
        })
    };
    let expected = Problem::Mismatch("size");
    assert_eq!(problem(write, read), Some(("a", expected)));
    let error = StateError {
        section: "a",
        problem: expected,
    };
    assert_eq!(
        error.to_string(),
        "section \"a\": this machine is different: size"
    );
}
