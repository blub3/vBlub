use super::*;
use crate::memory::{MemoryFolder, random_bytes};

struct Guest {
    folder: MemoryFolder,
    session: Session,
}

/// A request from numbers and texts in the order of their bytes
macro_rules! request {
    ($($part:expr),*) => {
        [$(&$part.to_vec()[..]),*].concat()
    };
}

fn two(number: u16) -> [u8; 2] {
    number.to_be_bytes()
}

fn four(number: u32) -> [u8; 4] {
    number.to_be_bytes()
}

fn text(text: &[u8]) -> Vec<u8> {
    let mut all = Vec::new();
    put_string(&mut all, text);
    all
}

/// A path of long names
fn path(names: &[u8]) -> Vec<u8> {
    [vec![2], text(names)].concat()
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(data[at..at + 2].try_into().unwrap())
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
}

fn string_at(data: &[u8], at: usize) -> &[u8] {
    &data[at + 1..][..data[at].into()]
}

const NAME: u16 = 1 << 6;
const NUMBER: u16 = 1 << 8;
const LENGTHS: u16 = 1 << 9 | 1 << 10;

impl Guest {
    fn new() -> Self {
        Self {
            folder: MemoryFolder::sample(),
            session: Session::default(),
        }
    }

    /// With the volume open
    fn ready() -> Self {
        let mut guest = Self::new();
        assert_eq!(guest.ask(&log_in()), Ok(vec![]));
        let answer = guest.ask(&open_volume(b"Shared"));
        assert_eq!(answer, Ok(vec![0, 0x20, 0, 1]));
        guest
    }

    fn writer() -> Self {
        let mut guest = Self::ready();
        guest.folder.allow_writing();
        guest
    }

    fn ask(&mut self, request: &[u8]) -> Answer {
        self.session.answer(&mut self.folder, request)
    }

    fn fail(&mut self, request: &[u8]) -> Code {
        let failure = self.ask(request).unwrap_err();
        assert!(failure.data.is_empty());
        failure.code
    }

    /// Asks for one parameter of a file or folder.
    fn file(&mut self, folder: u32, names: &[u8], bits: u16) -> Result<Vec<u8>, Code> {
        let request = about(folder, names, bits, bits);
        let answer = self.ask(&request).map_err(|failure| failure.code)?;
        assert_eq!(answer[..4], [two(bits), two(bits)].concat());
        assert_eq!(answer[5], 0);
        Ok(answer[6..].to_vec())
    }

    fn number(&mut self, folder: u32, names: &[u8]) -> Result<u32, Code> {
        Ok(u32_at(&self.file(folder, names, NUMBER)?, 0))
    }

    fn open(&mut self, name: &[u8], is_resources: bool, mode: u16) -> Result<u16, Code> {
        let answer = self.ask(&open_fork(name, is_resources, mode, 0));
        let answer = answer.map_err(|failure| failure.code)?;
        assert_eq!(answer.len(), 4);
        Ok(u16_at(&answer, 2))
    }

    /// Reads as a guest does, until the end comes.
    fn read_all(&mut self, fork: u16, count: u32) -> Vec<u8> {
        let mut all = Vec::new();
        loop {
            match self.ask(&read(fork, all.len() as u32, count)) {
                Ok(data) => {
                    assert!(!data.is_empty());
                    all.extend(data);
                }
                Err(failure) => {
                    assert_eq!(failure.code, Code::EndOfFile);
                    all.extend(failure.data);
                    return all;
                }
            }
        }
    }

    /// Names in a folder, asked for in pieces
    fn list(&mut self, folder: u32, bits: [u16; 2], most: u16, room: u16) -> Vec<Vec<u8>> {
        let mut names = Vec::new();
        loop {
            let first = names.len() as u16 + 1;
            let answer = match self.ask(&list(folder, bits, most, first, room)) {
                Ok(answer) => answer,
                Err(failure) => {
                    assert_eq!(failure.code, Code::ObjectNotFound);
                    return names;
                }
            };
            assert!(answer.len() <= room.into());
            assert_eq!([u16_at(&answer, 0), u16_at(&answer, 2)], bits);
            let count = u16_at(&answer, 4);
            assert!((1..=most).contains(&count));
            let mut rest = &answer[6..];
            for _ in 0..count {
                let (entry, others) = rest.split_at(rest[0].into());
                assert_eq!(entry.len() % 2, 0);
                let at = u16_at(entry, 2);
                names.push(string_at(entry, 2 + usize::from(at)).to_vec());
                rest = others;
            }
            assert!(rest.is_empty());
        }
    }
}

fn log_in() -> Vec<u8> {
    request!([18], text(b"AFP2.2"), text(b"No User Authent"))
}

fn open_volume(name: &[u8]) -> Vec<u8> {
    request!([24, 0], two(0x20), text(name))
}

fn about(folder: u32, names: &[u8], file_bits: u16, folder_bits: u16) -> Vec<u8> {
    let bits = [two(file_bits), two(folder_bits)].concat();
    request!([34, 0], two(1), four(folder), bits, path(names))
}

fn open_fork(name: &[u8], is_resources: bool, mode: u16, bits: u16) -> Vec<u8> {
    let flag = if is_resources { 0x80 } else { 0 };
    let how = [two(bits), two(mode)].concat();
    request!([26, flag], two(1), four(2), how, path(name))
}

fn read(fork: u16, offset: u32, count: u32) -> Vec<u8> {
    request!([27, 0], two(fork), four(offset), four(count), [0, 0])
}

fn list(folder: u32, bits: [u16; 2], most: u16, first: u16, room: u16) -> Vec<u8> {
    let numbers = [bits[0], bits[1], most, first, room].map(two).concat();
    request!([9, 0], two(1), four(folder), numbers, path(b""))
}

fn lock(fork: u16, flags: u8, offset: i32, length: u32) -> Vec<u8> {
    request!([1, flags], two(fork), offset.to_be_bytes(), four(length))
}

#[test]
fn nothing_works_without_a_login() {
    let mut guest = Guest::new();
    for command in (0..=255).filter(|command| *command != 18) {
        assert_eq!(guest.fail(&[command; 40]), Code::NoLogin);
    }
    let other = request!([18], text(b"AFPVersion 1.1"), text(b"No User Authent"));
    assert_eq!(guest.fail(&other), Code::BadVersion);
    let other = request!([18], text(b"AFP2.2"), text(b"Cleartxt Passwrd"));
    assert_eq!(guest.fail(&other), Code::BadLogin);
    assert_eq!(guest.fail(&[16]), Code::NoLogin);
    guest.ask(&log_in()).unwrap();
    // The volume has to be open.
    assert_eq!(guest.fail(&about(2, b"", NAME, NAME)), Code::Parameter);
    guest.ask(&[20]).unwrap();
    assert_eq!(guest.fail(&[16]), Code::NoLogin);
}

#[test]
fn the_volume_tells_about_itself() {
    let mut guest = Guest::ready();
    let answer = guest.ask(&[16]).unwrap();
    assert_eq!(answer[4..6], [1, 0]);
    assert_eq!(string_at(&answer, 6), b"Shared");
    let now = date(SystemTime::now());
    assert!((0..5).contains(&(now - u32_at(&answer, 0) as i32)));

    // Everything, as one guest sends it with a zero at the end
    let answer = guest.ask(&request!([17, 0], two(1), two(0xfff), [0]));
    let answer = answer.unwrap();
    assert_eq!(u16_at(&answer, 0), 0xfff);
    let all = &answer[2..];
    assert_eq!([u16_at(all, 0), u16_at(all, 2)], [1, 2]);
    // 1 May 2004, counted by hand: 1582 days and 12 hours
    assert_eq!(u32_at(all, 4), 1582 * 86_400 + 43_200);
    assert_eq!(u32_at(all, 12), 0x8000_0000);
    assert_eq!(u16_at(all, 16), 1);
    assert_eq!([u32_at(all, 18), u32_at(all, 22)], [u32::MAX; 2]);
    assert_eq!(string_at(all, u16_at(all, 26).into()), b"Shared");
    let long = |at: usize| u64::from_be_bytes(all[at..at + 8].try_into().unwrap());
    assert_eq!([long(28), long(36)], [5 << 30, 80 << 30]);
    assert_eq!(u32_at(all, 44), 4096);

    for bits in [0, 0x1000] {
        let request = request!([17, 0], two(1), two(bits));
        assert_eq!(guest.fail(&request), Code::Bitmap);
    }
    assert_eq!(
        guest.fail(&request!([17, 0], two(2), two(1))),
        Code::Parameter
    );
    assert_eq!(guest.fail(&open_volume(b"Other")), Code::Parameter);
    // Closed: nothing in it can be asked, and it can be opened again.
    let fork = guest.open(b"Read Me.txt", false, 1).unwrap();
    guest.ask(&request!([2, 0], two(1))).unwrap();
    assert_eq!(
        guest.fail(&request!([17, 0], two(1), two(1))),
        Code::Parameter
    );
    guest.ask(&open_volume(b"SHARED")).unwrap();
    assert_eq!(guest.fail(&read(fork, 0, 5)), Code::Parameter);
}

#[test]
fn paths_lead_to_files() {
    let mut guest = Guest::ready();
    let folder = guest.number(2, b"Folder").unwrap();
    let deeper = guest.number(folder, b"Deeper").unwrap();
    let file = guest.number(deeper, b"Deepest.txt").unwrap();
    for (start, names) in [
        (2, &b"Folder\0Deeper\0Deepest.txt"[..]),
        (2, b"\0folder\0DEEPER\0deepest.txt\0"),
        (1, b"Shared\0Folder\0Deeper\0Deepest.txt"),
        (folder, b"\0\0Folder\0Deeper\0Deepest.txt"),
        (deeper, b"\0\0\0Folder\0Deeper\0Deepest.txt"),
        (deeper, b"\0\0\0\0Shared\0Folder\0Deeper\0Deepest.txt"),
        (2, b"Folder\0Deeper\0\0Deeper\0Deepest.txt"),
        (file, b""),
    ] {
        assert_eq!(guest.number(start, names), Ok(file), "{names:?}");
    }
    assert_eq!(guest.number(2, b""), Ok(2));
    assert_eq!(guest.number(1, b"shared"), Ok(2));
    for (start, names) in [
        (2, &b"Nothing"[..]),
        (1, b""),
        (1, b"Other"),
        (2, b"\0\0"),
        (2, b"\0\0\0"),
        (2, &[0; 255]),
        (2, b".."),
        (2, b"../Folder"),
        (2, b"."),
        (0, b""),
        (3, b""),
        (u32::MAX, b"Folder"),
    ] {
        let expected = Err(Code::ObjectNotFound);
        assert_eq!(guest.number(start, names), expected, "{names:?}");
    }
    let colon = guest.number(2, b":Folder");
    assert_eq!(colon, Err(Code::Parameter));
    assert_eq!(guest.number(2, &[b'x'; 32]), Err(Code::Parameter));
    // Through a file
    let through = guest.number(2, b"Empty\0Inside.txt");
    assert_eq!(through, Err(Code::WrongKind));
    // Not a kind of name that this version has
    let mut other = about(2, b"Folder", NAME, NAME);
    other[12] = 3;
    assert_eq!(guest.fail(&other), Code::Parameter);

    let open = |start, names| request!([25, 0], two(1), four(start), path(names));
    assert_eq!(
        guest.ask(&open(2, b"Folder")),
        Ok(folder.to_be_bytes().to_vec())
    );
    assert_eq!(guest.fail(&open(2, b"Empty")), Code::WrongKind);
    guest.ask(&request!([3, 0], two(1), four(folder))).unwrap();
}

#[test]
fn files_have_their_parameters() {
    let mut guest = Guest::ready();
    let all = guest.file(2, b"Two parts", 0x7ff).unwrap();
    assert_eq!(u16_at(&all, 0), 0);
    assert_eq!(u32_at(&all, 2), 2);
    assert_eq!(u32_at(&all, 10) - u32_at(&all, 6), 3600);
    assert_eq!(u32_at(&all, 14), 0x8000_0000);
    assert_eq!(all[18..26], *b"TEXTttxt");
    assert_eq!(all[26..50], [0; 24]);
    assert_eq!(string_at(&all, u16_at(&all, 50).into()), b"Two parts");
    let number = u32_at(&all, 54);
    let short = format!("{number:08X}");
    assert_eq!(string_at(&all, u16_at(&all, 52).into()), short.as_bytes());
    assert_eq!([u32_at(&all, 58), u32_at(&all, 62)], [5, 321]);

    let all = guest.file(2, b"Folder", 0x1fff).unwrap();
    assert_eq!(all[18..50], [0; 32]);
    assert_eq!(u16_at(&all, 58), 2);
    assert_eq!([u32_at(&all, 60), u32_at(&all, 64)], [0; 2]);
    assert_eq!(u32_at(&all, 68), 0x0303_0303);

    // One that cannot be shown must not look empty.
    let mut info = guest.folder.info(Id(2)).unwrap();
    info.kind = Kind::Folder {
        children: None,
        finder: [0; 32],
    };
    for may_write in [false, true] {
        let closed = guest.session.parameters(&info, 1 << 9 | 1 << 12, may_write);
        assert_eq!(closed, Ok(vec![0; 6]));
    }

    // The flag says which one it is, and only its own bits count.
    let answer = guest.ask(&about(2, b"Folder", 0xffff, 0)).unwrap();
    assert_eq!(answer, [0xff, 0xff, 0, 0, 0x80, 0]);
    let answer = guest.ask(&about(2, b"Empty", 0, 0xffff)).unwrap();
    assert_eq!(answer, [0, 0, 0xff, 0xff, 0, 0]);
    assert_eq!(guest.file(2, b"Empty", 1 << 11), Err(Code::Bitmap));
    assert_eq!(guest.file(2, b"Folder", 1 << 13), Err(Code::Bitmap));
}

#[test]
fn folders_are_listed_in_pieces() {
    let mut guest = Guest::ready();
    let all = guest.list(2, [NAME, NAME], 100, 4000);
    assert_eq!(all.len(), 7);
    // "Größe.txt" in Mac Roman, and a name that is too long for it
    assert!(all.contains(&b"Gr\x9a\xa7e.txt".to_vec()));
    assert!(
        all.iter()
            .any(|name| name.starts_with(b"Holiday pictures of th#"))
    );
    for (most, room) in [(1, 4000), (2, 4000), (100, 50), (100, 90)] {
        assert_eq!(guest.list(2, [NAME, NAME], most, room), all);
    }
    assert_eq!(guest.list(2, [0, NAME], 100, 4000), [b"Folder"]);
    assert_eq!(guest.list(2, [NAME, 0], 100, 4000).len(), 6);

    let both = [NAME, NAME];
    assert_eq!(guest.fail(&list(2, [0, 0], 9, 1, 4000)), Code::Bitmap);
    assert_eq!(guest.fail(&list(2, both, 9, 0, 4000)), Code::Parameter);
    assert_eq!(guest.fail(&list(2, both, 9, 1, 10)), Code::Parameter);
    assert_eq!(guest.fail(&list(9, both, 9, 1, 4000)), Code::FolderNotFound);
    let file = guest.number(2, b"Empty").unwrap();
    assert_eq!(guest.fail(&list(file, both, 9, 1, 4000)), Code::WrongKind);
}

#[test]
fn a_file_that_goes_does_not_hide_others() {
    let mut guest = Guest::ready();
    let all = guest.list(2, [NAME, NAME], 100, 4000);
    let first = guest.ask(&list(2, [NUMBER, NUMBER], 2, 1, 4000)).unwrap();
    assert_eq!(u16_at(&first, 4), 2);
    // The guest has two; the third is deleted before it asks for more.
    let gone = guest.number(2, &all[2]).unwrap();
    guest.folder.remove(Id(gone));
    let next = guest.ask(&list(2, [NAME, NAME], 1, 3, 4000)).unwrap();
    let at = 8 + usize::from(u16_at(&next, 8));
    assert_eq!(string_at(&next, at), all[3]);
    // From the start again it is a new list.
    assert_eq!(guest.list(2, [NAME, NAME], 100, 4000).len(), 6);
    assert_eq!(guest.number(gone, b""), Err(Code::ObjectNotFound));
}

#[test]
fn files_are_read_to_the_last_byte() {
    let mut guest = Guest::ready();
    let big = guest.open(b"3 MB.bin", false, 1).unwrap();
    let expected = random_bytes(3 << 20);
    for count in [65_536, 100_001, 1 << 20, i32::MAX as u32] {
        // assert_eq would print all of it.
        assert!(guest.read_all(big, count) == expected, "{count}");
    }
    assert_eq!(guest.ask(&read(big, 10, 4)), Ok(expected[10..14].to_vec()));
    assert_eq!(guest.ask(&read(big, 0, 0)), Ok(vec![]));
    let end = expected.len() as u32;
    assert_eq!(guest.ask(&read(big, end - 4, 4)).unwrap().len(), 4);
    assert_eq!(guest.fail(&read(big, end, 1)), Code::EndOfFile);
    assert_eq!(guest.fail(&read(big, end + 9, 1)), Code::EndOfFile);
    for (offset, count) in [(1 << 31, 1), (0, 1 << 31)] {
        let request = read(big, offset, count);
        assert_eq!(guest.fail(&request), Code::Parameter);
    }

    let empty = guest.open(b"Empty", true, 1).unwrap();
    assert_eq!(guest.fail(&read(empty, 0, 100)), Code::EndOfFile);
    let resources = guest.open(b"Two parts", true, 1).unwrap();
    assert_eq!(guest.read_all(resources, 100).len(), 321);
    let data = guest.open(b"Two parts", false, 1).unwrap();
    assert_eq!(guest.read_all(data, 100), b"Data\r");
    // Only a line, or up to a letter that is one of two
    let line = |mask, end| request!([27, 0], two(data), four(1), four(100), [mask, end]);
    assert_eq!(guest.ask(&line(0xff, b't')), Ok(b"at".to_vec()));
    assert_eq!(guest.ask(&line(0x0f, 0x0d)), Ok(b"ata\r".to_vec()));
    assert_eq!(
        guest.ask(&line(0xff, b'x')).unwrap_err().code,
        Code::EndOfFile
    );

    let length = |fork, bits| request!([14, 0], two(fork), two(bits));
    let answer = guest.ask(&length(resources, LENGTHS)).unwrap();
    assert_eq!([u32_at(&answer, 2), u32_at(&answer, 6)], [5, 321]);
    assert_eq!(guest.fail(&length(data, 0)), Code::Bitmap);
    // Resources that nobody can read must not look like none.
    let name = b"Read Me.txt";
    let number = guest.number(2, name).unwrap();
    guest.folder.damage_resources(Id(number));
    let lengths = guest.file(2, name, LENGTHS).unwrap();
    assert_eq!([u32_at(&lengths, 0), u32_at(&lengths, 4)], [18, 1]);
    assert_eq!(guest.open(name, true, 1), Err(Code::Fault));
    guest.open(name, false, 1).unwrap();
    // It is deleted, but who has it open can go on.
    let number = guest.number(2, b"Two parts").unwrap();
    guest.folder.remove(Id(number));
    assert_eq!(guest.read_all(data, 100), b"Data\r");
    let answer = guest.ask(&length(data, 1 << 9)).unwrap();
    assert_eq!(answer, [2, 0, 0, 0, 0, 5]);
    assert_eq!(guest.fail(&length(data, 1 << 10)), Code::ObjectNotFound);

    guest.ask(&request!([11, 0], two(data))).unwrap();
    guest.ask(&request!([4, 0], two(data))).unwrap();
    for command in [4, 11] {
        let request = request!([command, 0], two(data));
        assert_eq!(guest.fail(&request), Code::Parameter);
    }
    assert_eq!(guest.fail(&read(data, 0, 1)), Code::Parameter);
}

#[test]
fn forks_are_opened_by_the_rules() {
    let mut guest = Guest::ready();
    let name = b"Read Me.txt";
    assert_eq!(guest.open(b"Folder", false, 1), Err(Code::WrongKind));
    assert_eq!(guest.open(b"Nothing", false, 1), Err(Code::ObjectNotFound));
    assert_eq!(guest.open(name, false, 3), Err(Code::VolumeLocked));
    // Neither to read nor to write is allowed, but then nothing is read.
    let looking = guest.open(name, false, 0).unwrap();
    assert_eq!(guest.fail(&read(looking, 0, 1)), Code::AccessDenied);

    // The file shows which of its parts are open.
    assert_eq!(guest.file(2, name, 1), Ok(vec![0, 1 << 3]));
    let resources = guest.open(name, true, 0x11).unwrap();
    assert_eq!(guest.file(2, name, 1), Ok(vec![0, 3 << 3]));
    // Nobody else may read it now, and the guest learns about the file anyway.
    let answer = guest.ask(&open_fork(name, true, 1, NUMBER)).unwrap_err();
    assert_eq!(answer.code, Code::DenyConflict);
    assert_eq!(u16_at(&answer.data, 2), 0);
    assert_eq!(Ok(u32_at(&answer.data, 4)), guest.number(2, name));
    guest.ask(&request!([4, 0], two(resources))).unwrap();
    let reading = guest.open(name, true, 1).unwrap();
    assert!(reading > resources);
    assert_eq!(guest.open(name, true, 0x11), Err(Code::DenyConflict));
    assert_eq!(
        guest.fail(&open_fork(name, false, 1, 1 << 11)),
        Code::Bitmap
    );

    while guest.session.forks.len() < MAX_FORKS {
        guest.open(b"Empty", false, 1).unwrap();
    }
    assert_eq!(guest.open(b"Empty", false, 1), Err(Code::TooManyFiles));
    // Numbers come again after the last one, but not one in use.
    guest.ask(&request!([4, 0], two(looking))).unwrap();
    guest.session.last_fork = u16::MAX;
    assert_eq!(guest.open(b"Empty", false, 1), Ok(looking));
    assert_eq!(looking, 1);
}

#[test]
fn ranges_are_locked_once() {
    let mut guest = Guest::ready();
    let fork = guest.open(b"Read Me.txt", false, 1).unwrap();
    assert_eq!(guest.ask(&lock(fork, 0, 2, 3)), Ok(vec![0, 0, 0, 2]));
    assert_eq!(guest.fail(&lock(fork, 0, 4, 9)), Code::RangeOverlaps);
    // From the end: the file has 18 bytes.
    assert_eq!(guest.ask(&lock(fork, 0x80, -8, 8)), Ok(vec![0, 0, 0, 10]));
    assert_eq!(guest.fail(&lock(fork, 0x80, -19, 1)), Code::Parameter);
    assert_eq!(guest.fail(&lock(fork, 0, -1, 1)), Code::Parameter);
    assert_eq!(guest.fail(&lock(fork, 0, 0, 0)), Code::Parameter);
    assert_eq!(guest.fail(&lock(fork, 1, 2, 2)), Code::RangeNotLocked);
    guest.ask(&lock(fork, 1, 2, 3)).unwrap();
    guest.ask(&lock(fork, 1, 10, 8)).unwrap();
    // All of it
    guest.ask(&lock(fork, 0, 0, u32::MAX)).unwrap();
    assert_eq!(guest.fail(&lock(fork, 0, i32::MAX, 1)), Code::RangeOverlaps);
    guest.ask(&lock(fork, 1, 0, u32::MAX)).unwrap();
    for at in 0..MAX_LOCKS as i32 {
        guest.ask(&lock(fork, 0, at, 1)).unwrap();
    }
    assert_eq!(guest.fail(&lock(fork, 0, 100, 1)), Code::TooManyLocks);
}

#[test]
fn nobody_and_no_icons_are_known() {
    let mut guest = Guest::ready();
    for function in [1, 2] {
        let name = |user| request!([21, function], four(user));
        assert_eq!(guest.ask(&name(0)), Ok(vec![0]));
        assert_eq!(guest.fail(&name(501)), Code::ItemNotFound);
    }
    let number = |name| request!([22, 3], text(name));
    assert_eq!(guest.ask(&number(b"")), Ok(vec![0; 4]));
    assert_eq!(guest.fail(&number(b"root")), Code::ItemNotFound);
    assert_eq!(guest.fail(&[21, 9, 0, 0, 0, 0]), Code::Parameter);
    assert_eq!(guest.fail(&[22, 1, 0]), Code::Parameter);

    let desktop = guest.ask(&request!([48, 0], two(1))).unwrap();
    for command in [51, 52, 55, 58] {
        let request = request!([command, 0], desktop, [0; 20]);
        assert_eq!(guest.fail(&request), Code::ItemNotFound);
        assert_eq!(guest.fail(&[command; 20]), Code::Parameter);
    }
    guest.ask(&request!([49, 0], desktop)).unwrap();
}

#[test]
fn nothing_can_be_written() {
    let mut guest = Guest::ready();
    // Every command that changes something in AFP 2.2, by its number
    for command in [
        5, 6, 7, 8, 23, 28, 29, 30, 31, 32, 33, 35, 39, 40, 42, 53, 54, 56, 57, 192,
    ] {
        assert_eq!(guest.fail(&[command; 60]), Code::VolumeLocked);
    }
    guest.ask(&request!([10, 0], two(1))).unwrap();
}

fn create(folder: u32, name: &[u8], is_hard: bool) -> Vec<u8> {
    let flag = if is_hard { 0x80 } else { 0 };
    request!([7, flag], two(1), four(folder), path(name))
}

fn create_folder(folder: u32, name: &[u8]) -> Vec<u8> {
    request!([6, 0], two(1), four(folder), path(name))
}

fn write(fork: u16, flag: u8, offset: i32, data: &[u8]) -> Vec<u8> {
    let count = four(data.len() as u32);
    request!([33, flag], two(fork), offset.to_be_bytes(), count, data)
}

fn close(fork: u16) -> Vec<u8> {
    request!([4, 0], two(fork))
}

fn set_length(fork: u16, bits: u16, length: u32) -> Vec<u8> {
    request!([31, 0], two(fork), two(bits), four(length))
}

fn delete(folder: u32, names: &[u8]) -> Vec<u8> {
    request!([8, 0], two(1), four(folder), path(names))
}

fn rename(folder: u32, names: &[u8], name: &[u8]) -> Vec<u8> {
    request!([28, 0], two(1), four(folder), path(names), path(name))
}

/// From a folder and a path there to another folder, perhaps with a new name
fn put(from: u32, names: &[u8], to: u32, name: &[u8]) -> Vec<u8> {
    let numbers = [four(from), four(to)].concat();
    let names = [path(names), path(b""), path(name)].concat();
    request!([23, 0], two(1), numbers, names)
}

fn exchange(one: &[u8], other: &[u8]) -> Vec<u8> {
    let numbers = [four(2); 2].concat();
    request!([42, 0], two(1), numbers, path(one), path(other))
}

/// Commands 29, 30 and 35
fn change(command: u8, names: &[u8], bits: u16, values: &[u8]) -> Vec<u8> {
    let mut request = request!([command, 0], two(1), four(2), two(bits), path(names));
    request.resize(request.len().next_multiple_of(2), 0);
    request.extend(values);
    request
}

#[test]
fn files_are_written_and_read_again() {
    let mut guest = Guest::writer();
    let attributes = guest.ask(&request!([17, 0], two(1), two(1)));
    assert_eq!(attributes, Ok(vec![0, 1, 0, 0]));
    let rights = guest.file(2, b"", 1 << 12).unwrap();
    assert_eq!(u32_at(&rights, 0), 0x8707_0707);

    let folder = guest.ask(&create_folder(2, b"New")).unwrap();
    let folder = u32_at(&folder, 0);
    assert_eq!(guest.number(2, b"new"), Ok(folder));
    let name = b"New\0Icon\r";
    assert_eq!(guest.ask(&create(2, name, false)), Ok(vec![]));
    let all = guest.file(2, name, 0x7ff).unwrap();
    assert_eq!(string_at(&all, u16_at(&all, 50).into()), b"Icon\r");
    assert_eq!([u32_at(&all, 2), u32_at(&all, 58)], [folder, 0]);
    assert_eq!(all[18..50], [0; 32]);

    let big = random_bytes(300_000);
    for is_resources in [false, true] {
        let fork = guest.open(name, is_resources, 3).unwrap();
        let mut at = 0;
        for data in big.chunks(100_000) {
            let answer = guest.ask(&write(fork, 0, at, data)).unwrap();
            at += data.len() as i32;
            assert_eq!(answer, at.to_be_bytes());
        }
        // From the end, into it, and behind it with a gap
        let end = guest.ask(&write(fork, 0x80, -2, b"xyz")).unwrap();
        assert_eq!(u32_at(&end, 0), 300_001);
        guest.ask(&write(fork, 0, 300_003, b"!")).unwrap();
        guest.ask(&write(fork, 0, 9, b"")).unwrap();
        // Everybody sees it before it is closed.
        let other = guest.open(name, is_resources, 1).unwrap();
        let expected = [&big[..299_998], b"xyz\0\0!"].concat();
        assert!(guest.read_all(other, 70_000) == expected);
        let bits = length_bit(if is_resources {
            Part::Resources
        } else {
            Part::Data
        });
        guest.ask(&set_length(fork, bits, 3)).unwrap();
        guest.ask(&set_length(fork, bits, 5)).unwrap();
        assert_eq!(guest.file(2, name, bits), Ok(vec![0, 0, 0, 5]));
        for (request, code) in [
            (set_length(fork, LENGTHS, 1), Code::Bitmap),
            (set_length(fork, bits, 1 << 31), Code::Parameter),
            (set_length(fork, bits, i32::MAX as u32), Code::DiskFull),
            (write(fork, 0, i32::MAX, b"a"), Code::Parameter),
            (write(fork, 0, i32::MAX - 1, b"a"), Code::DiskFull),
            (write(fork, 0, -1, b"a"), Code::Parameter),
            (write(other, 0, 0, b"a"), Code::AccessDenied),
            (set_length(other, bits, 1), Code::AccessDenied),
            (write(99, 0, 0, b"a"), Code::Parameter),
        ] {
            assert_eq!(guest.fail(&request), code);
        }
        // More announced than there is
        let mut short = write(fork, 0, 0, b"abc");
        short.pop();
        assert_eq!(guest.fail(&short), Code::Parameter);
        for command in [10, 11] {
            let number = if command == 10 { 1 } else { fork };
            guest.ask(&request!([command, 0], two(number))).unwrap();
        }
        guest.ask(&close(fork)).unwrap();
        guest.ask(&close(other)).unwrap();
        let fork = guest.open(name, is_resources, 1).unwrap();
        assert_eq!(guest.read_all(fork, 9), [&big[..3], &[0; 2]].concat());
    }
}

#[test]
fn only_what_is_closed_counts() {
    let mut guest = Guest::writer();
    let name = b"Read Me.txt";
    let before = guest.file(2, name, 1 << 3).unwrap();
    let write_there = |guest: &mut Guest| {
        let fork = guest.open(name, false, 3).unwrap();
        guest.ask(&set_length(fork, 1 << 9, 0)).unwrap();
        guest.ask(&write(fork, 0, 0, b"new")).unwrap();
        fork
    };
    let content = |guest: &mut Guest| {
        guest.ask(&log_in()).unwrap();
        guest.ask(&open_volume(b"Shared")).unwrap();
        let fork = guest.open(name, false, 1).unwrap();
        guest.read_all(fork, 100)
    };
    write_there(&mut guest);
    // The connection ends in the middle.
    guest.session = Session::default();
    assert_eq!(content(&mut guest), b"Hello from vBlub.\r");
    assert_eq!(guest.file(2, name, 1 << 3), Ok(before.clone()));
    // Opened for writing, but nothing was written
    let fork = guest.open(name, false, 3).unwrap();
    guest.ask(&set_length(fork, 1 << 9, 18)).unwrap();
    guest.ask(&close(fork)).unwrap();
    assert_eq!(guest.file(2, name, 1 << 3), Ok(before.clone()));
    // All of these are a good end.
    for leave in [request!([2, 0], two(1)), vec![20]] {
        write_there(&mut guest);
        guest.ask(&leave).unwrap();
        assert_eq!(content(&mut guest), b"new");
        assert_ne!(guest.file(2, name, 1 << 3), Ok(before.clone()));
    }
    // Two have it open: the first one that closes it saves both.
    let one = write_there(&mut guest);
    let two = guest.open(name, false, 3).unwrap();
    guest.ask(&write(two, 0, 3, b"er")).unwrap();
    guest.ask(&close(one)).unwrap();
    guest.ask(&write(two, 0, 0, b"lost")).unwrap();
    guest.session = Session::default();
    assert_eq!(content(&mut guest), b"newer");
}

/// Commands 10, for the volume, and 11, for one fork
#[test]
fn saving_is_enough_without_closing() {
    let name = b"Read Me.txt";
    for command in [10, 11] {
        let mut guest = Guest::writer();
        let data = guest.open(name, false, 3).unwrap();
        let resources = guest.open(name, true, 3).unwrap();
        guest.ask(&set_length(data, 1 << 9, 0)).unwrap();
        guest.ask(&write(data, 0, 0, b"Saved")).unwrap();
        guest.ask(&write(resources, 0, 0, b"Styles")).unwrap();
        for fork in [data, resources] {
            let number = if command == 10 { 1 } else { fork };
            guest.ask(&request!([command, 0], two(number))).unwrap();
        }
        // This does not count any more: the guest is gone.
        guest.ask(&write(data, 0, 0, b"Later")).unwrap();
        guest.session = Session::default();
        guest.ask(&log_in()).unwrap();
        guest.ask(&open_volume(b"Shared")).unwrap();
        let data = guest.open(name, false, 1).unwrap();
        assert_eq!(guest.read_all(data, 9), b"Saved");
        let resources = guest.open(name, true, 1).unwrap();
        assert_eq!(guest.read_all(resources, 9), b"Styles");
    }
}

struct Broken;

impl OpenPart for Broken {
    fn len(&mut self) -> crate::folder::Result<u64> {
        Ok(0)
    }

    fn read_at(&mut self, _: u64, _: &mut [u8]) -> crate::folder::Result<usize> {
        Ok(0)
    }

    fn flush(&mut self) -> crate::folder::Result<()> {
        Err(Error::Full)
    }
}

/// The guest hears of the one that fails, and all others are saved.
#[test]
fn one_file_that_fails_does_not_stop_the_others() {
    let names: [&[u8]; 3] = [b"Read Me.txt", b"Empty", b"Two parts"];
    let mut guest = Guest::writer();
    let forks = names.map(|name| guest.open(name, false, 3).unwrap());
    for fork in forks {
        guest.ask(&write(fork, 0, 0, b"Saved")).unwrap();
    }
    guest.session.forks.get_mut(&forks[0]).unwrap().open = Box::new(Broken);
    assert_eq!(guest.fail(&request!([10, 0], two(1))), Code::DiskFull);
    for name in &names[1..] {
        let number = Id(guest.number(2, name).unwrap());
        assert!(guest.folder.has_saved(number, b"Saved"));
    }
}

/// The parts of a file wait for each other.
#[test]
fn half_a_file_is_not_saved() {
    let mut guest = Guest::writer();
    let name = b"Read Me.txt";
    let data = guest.open(name, false, 3).unwrap();
    let resources = guest.open(name, true, 3).unwrap();
    guest.ask(&write(resources, 0, 0, b"Styles")).unwrap();
    guest.ask(&write(data, 0, 0, b"Saved")).unwrap();
    guest.ask(&request!([11, 0], two(data))).unwrap();
    let number = Id(guest.number(2, name).unwrap());
    assert!(!guest.folder.has_saved(number, b"Saved"));
    guest.ask(&close(resources)).unwrap();
    assert!(guest.folder.has_saved(number, b"Saved"));
    assert!(guest.folder.has_saved(number, b"Styles"));
}

#[test]
fn files_are_made_and_deleted_by_the_rules() {
    let mut guest = Guest::writer();
    let name = b"Two parts";
    let number = guest.number(2, name).unwrap();
    guest.open(name, false, 1).unwrap();
    for (request, code) in [
        (create(2, b"TWO PARTS", false), Code::ObjectExists),
        (create(2, name, true), Code::FileBusy),
        (create(2, b"Folder", true), Code::WrongKind),
        (create_folder(2, name), Code::ObjectExists),
        (create_folder(2, b"Folder"), Code::ObjectExists),
        (create(2, b"Nothing\0New", false), Code::ObjectNotFound),
        (create(2, b"Empty\0New", false), Code::WrongKind),
        (create(2, b"", false), Code::Parameter),
        (create(2, b"Folder\0\0", false), Code::Parameter),
        (create(1, b"New", false), Code::ObjectNotFound),
        (create(2, &[b'x'; 32], false), Code::Parameter),
        (delete(2, name), Code::FileBusy),
        (delete(2, b"Folder"), Code::FolderNotEmpty),
        (delete(2, b"Nothing"), Code::ObjectNotFound),
    ] {
        assert_eq!(guest.fail(&request), code, "{request:?}");
    }
    // Names that nobody would see, or that lead somewhere else
    for bad in [&b".DS_Store"[..], b"..", b".", b"desktop.ini", b"a\x7f"] {
        for request in [
            create(2, bad, false),
            create_folder(2, bad),
            rename(2, b"Empty", bad),
            put(2, b"Empty", 2, bad),
        ] {
            assert_eq!(guest.fail(&request), Code::AccessDenied, "{bad:?}");
        }
    }
    // The shared folder itself
    assert_eq!(guest.fail(&rename(2, b"", b"New")), Code::CannotRename);
    assert_eq!(guest.fail(&put(2, b"", 2, b"New")), Code::CannotMove);
    guest.folder.remove(Id(number));
    let mut empty = Guest {
        folder: MemoryFolder::new("Shared"),
        session: Session::default(),
    };
    empty.folder.allow_writing();
    empty.ask(&log_in()).unwrap();
    empty.ask(&open_volume(b"Shared")).unwrap();
    assert_eq!(empty.fail(&delete(2, b"")), Code::AccessDenied);

    let mut guest = Guest::writer();
    guest.ask(&create(2, name, true)).unwrap();
    assert_ne!(guest.number(2, name), Ok(number));
    assert_eq!(guest.file(2, name, LENGTHS), Ok(vec![0; 8]));
    guest.ask(&delete(2, b"Folder\0Inside.txt")).unwrap();
    guest
        .ask(&delete(2, b"Folder\0Deeper\0Deepest.txt"))
        .unwrap();
    guest.ask(&delete(2, b"Folder\0Deeper")).unwrap();
    guest.ask(&delete(2, b"Folder")).unwrap();
    assert_eq!(guest.number(2, b"Folder"), Err(Code::ObjectNotFound));
}

#[test]
fn files_move() {
    let mut guest = Guest::writer();
    let folder = guest.number(2, b"Folder").unwrap();
    let deeper = guest.number(folder, b"Deeper").unwrap();
    let file = guest.number(2, b"Read Me.txt").unwrap();
    let empty = guest.number(2, b"Empty").unwrap();
    // Only other capitals
    guest.ask(&rename(2, b"Read Me.txt", b"READ ME")).unwrap();
    guest.ask(&rename(2, b"Read me", b"read me")).unwrap();
    let name = guest.file(2, b"READ ME", NAME).unwrap();
    assert_eq!(string_at(&name, 2), b"read me");
    guest.ask(&put(2, b"read me", deeper, b"")).unwrap();
    assert_eq!(guest.number(deeper, b"read me"), Ok(file));
    guest.ask(&put(file, b"", folder, b"Other")).unwrap();
    assert_eq!(guest.number(folder, b"Other"), Ok(file));
    // A name that the guest knows only in short stays whole on the host.
    let all = guest.list(2, [NAME, NAME], 100, 4000);
    let short = all.iter().find(|name| name.contains(&b'#')).unwrap();
    let number = guest.number(2, short).unwrap();
    guest.ask(&put(2, short, folder, b"")).unwrap();
    assert_eq!(guest.number(folder, short), Ok(number));

    for (request, code) in [
        (rename(folder, b"Other", b"INSIDE.txt"), Code::ObjectExists),
        (rename(folder, b"Other", b""), Code::Parameter),
        (rename(folder, b"Other", b"a:b"), Code::Parameter),
        (put(folder, b"Other", 2, b"Empty"), Code::ObjectExists),
        (put(folder, b"", deeper, b""), Code::CannotMove),
        (put(folder, b"", folder, b""), Code::CannotMove),
        (put(folder, b"Other", empty, b""), Code::WrongKind),
        (put(folder, b"Other", 99, b""), Code::ObjectNotFound),
    ] {
        assert_eq!(guest.fail(&request), code, "{request:?}");
    }
    assert_eq!(guest.number(folder, b"Other"), Ok(file));
    guest.ask(&put(folder, b"Deeper", 2, b"")).unwrap();
    assert_eq!(guest.number(2, b"Deeper\0Deepest.txt").map(|_| ()), Ok(()));
}

#[test]
fn files_change_places() {
    let mut guest = Guest::writer();
    let names = [&b"Read Me.txt"[..], b"Two parts"];
    let numbers = names.map(|name| guest.number(2, name).unwrap());
    let open = guest.open(names[0], false, 3).unwrap();
    guest.ask(&exchange(names[0], names[1])).unwrap();
    assert_eq!(names.map(|name| guest.number(2, name).unwrap()), numbers);
    let lengths = guest.file(2, names[0], LENGTHS).unwrap();
    assert_eq!([u32_at(&lengths, 0), u32_at(&lengths, 4)], [5, 321]);
    // What is open goes with the content, and so does what is written there.
    let answer = guest.ask(&request!([14, 0], two(open), two(NUMBER)));
    assert_eq!(u32_at(&answer.unwrap(), 2), numbers[1]);
    guest.ask(&write(open, 0, 0, b"J")).unwrap();
    guest.ask(&close(open)).unwrap();
    let read = guest.open(names[1], false, 1).unwrap();
    assert_eq!(guest.read_all(read, 100), b"Jello from vBlub.\r");
    for (one, other, code) in [
        (names[0], names[0], Code::SameObject),
        (names[0], b"Folder", Code::WrongKind),
        (b"Nothing", names[0], Code::ObjectNotFound),
    ] {
        assert_eq!(guest.fail(&exchange(one, other)), code);
    }
}

#[test]
fn types_and_dates_are_set() {
    let mut guest = Guest::writer();
    let mut finder = *b"APPLttxt........................";
    let bits = 1 << 2 | 1 << 3 | 1 << 5;
    let values = |finder: &[u8; 32]| [&four(1000)[..], &(-9_i32).to_be_bytes(), finder].concat();
    // Names of an odd and of an even length, for both kinds
    for (command, name) in [
        (30, &b"Empty"[..]),
        (35, b"Read Me.txt"),
        (35, b"3 MB.bin"),
        (29, b"Folder"),
        (35, b"Folder\0Deeper"),
        (29, b""),
    ] {
        finder[0] += 1;
        let answer = guest.ask(&change(command, name, bits, &values(&finder)));
        if name.is_empty() {
            assert_eq!(answer.unwrap_err().code, Code::AccessDenied);
            continue;
        }
        assert_eq!(answer, Ok(vec![]));
        assert_eq!(guest.file(2, name, bits), Ok(values(&finder)));
    }
    // Accepted, although nobody keeps them
    let ignored = [&two(0x8020)[..], &four(7)].concat();
    guest
        .ask(&change(30, b"Empty", 1 | 1 << 4, &ignored))
        .unwrap();
    guest
        .ask(&change(29, b"Folder", 7 << 10, &[0; 12]))
        .unwrap();
    for (request, code) in [
        (change(29, b"Empty", 1 << 2, &[0; 4]), Code::WrongKind),
        (change(30, b"Folder", 1 << 2, &[0; 4]), Code::WrongKind),
        (change(35, b"Folder", 1 << 12, &[0; 4]), Code::Bitmap),
        (change(35, b"Empty", 1 << 9, &[0; 4]), Code::Bitmap),
        (change(35, b"Empty", bits, &[0; 39]), Code::Parameter),
    ] {
        assert_eq!(guest.fail(&request), code, "{request:?}");
    }
}

#[test]
fn writers_can_keep_others_out() {
    let mut guest = Guest::writer();
    let name = b"Read Me.txt";
    let writing = guest.open(name, false, 0x23).unwrap();
    assert_eq!(guest.open(name, false, 3), Err(Code::DenyConflict));
    guest.open(name, false, 1).unwrap();
    // The other part is free.
    guest.open(name, true, 0x33).unwrap();
    assert_eq!(guest.open(name, true, 1), Err(Code::DenyConflict));
    guest.ask(&close(writing)).unwrap();
    guest.open(name, false, 2).unwrap();
    // Now somebody writes, and nobody can forbid it any more.
    assert_eq!(guest.open(name, false, 0x21), Err(Code::DenyConflict));
}

#[test]
fn some_commands_are_refused() {
    let mut guest = Guest::writer();
    for command in [5, 32, 39, 40] {
        assert_eq!(guest.fail(&[command; 60]), Code::NotSupported);
    }
}

#[test]
fn programs_and_comments_are_taken_but_not_kept() {
    let mut guest = Guest::writer();
    let desktop = guest.ask(&request!([48, 0], two(1))).unwrap();
    // What Mac OS 9 sends after it has copied Apple's Script Editor
    let program = request!([53, 0], desktop, four(2), b"ToyS", [0; 4], path(b"Empty"));
    guest.ask(&program).unwrap();
    for command in [54, 56, 57, 192] {
        let request = request!([command, 0], desktop, [0; 20]);
        assert_eq!(guest.ask(&request), Ok(vec![]));
        assert_eq!(guest.fail(&[command; 60]), Code::Parameter);
    }
    for command in [51, 52, 55, 58] {
        let request = request!([command, 0], desktop, [0; 20]);
        assert_eq!(guest.fail(&request), Code::ItemNotFound);
    }
}

/// One of each command that writes
fn writing_examples() -> Vec<Vec<u8>> {
    vec![
        create_folder(2, b"New"),
        create(2, b"New", false),
        create(2, b"Empty", true),
        delete(2, b"Empty"),
        request!([10, 0], two(1)),
        request!([11, 0], two(1)),
        put(2, b"Empty", 2, b"New"),
        open_fork(b"Empty", true, 3, NAME),
        rename(2, b"Empty", b"New"),
        change(29, b"Folder", 1 << 2, &[0; 4]),
        change(30, b"Empty", 1 << 5 | 1 << 2, &[0; 36]),
        set_length(1, 1 << 9, 3),
        write(1, 0, 3, b"data"),
        change(35, b"Folder", 1 << 3, &[0; 4]),
        exchange(b"Empty", b"Two parts"),
    ]
}

/// One of each command that can succeed
fn examples() -> Vec<Vec<u8>> {
    vec![
        log_in(),
        request!([1, 0], two(1), four(0), four(1)),
        request!([2, 0], two(1)),
        request!([4, 0], two(1)),
        list(2, [NAME, NAME], 9, 1, 4000),
        request!([14, 0], two(1), two(LENGTHS)),
        request!([17, 0], two(1), two(1)),
        request!([21, 1], four(0)),
        request!([22, 3], text(b"")),
        open_volume(b"Shared"),
        request!([25, 0], two(1), four(2), path(b"Folder")),
        open_fork(b"Empty", false, 1, NAME),
        read(1, 0, 0),
        about(2, b"Folder", NAME, NAME),
        request!([48, 0], two(1)),
        request!([49, 0], two(1)),
    ]
}

#[test]
fn requests_of_any_length_are_safe() {
    for request in examples() {
        let ready = || {
            let mut guest = Guest::ready();
            assert_eq!(guest.open(b"Read Me.txt", false, 1), Ok(1));
            guest
        };
        for length in 1..request.len() {
            let code = ready().fail(&request[..length]);
            assert_eq!(code, Code::Parameter, "{length} of {request:?}");
        }
        let expected = ready().ask(&request);
        assert!(expected.is_ok(), "{request:?}");
        // More than needed is no fault: one guest fills up with zeros.
        let more = [&request[..], &[0; 3]].concat();
        assert_eq!(ready().ask(&more), expected);
    }
    for request in writing_examples() {
        let ready = || {
            let mut guest = Guest::writer();
            assert_eq!(guest.open(b"Read Me.txt", false, 3), Ok(1));
            guest
        };
        for length in 1..request.len() {
            let code = ready().fail(&request[..length]);
            assert_eq!(code, Code::Parameter, "{length} of {request:?}");
        }
        let more = [&request[..], &[0; 3]].concat();
        for request in [request, more] {
            assert!(ready().ask(&request).is_ok(), "{request:?}");
        }
    }
    assert_eq!(Guest::ready().fail(&[]), Code::Parameter);
}

#[test]
fn random_requests_are_safe() {
    let mut random = random_bytes(2_000_000).into_iter();
    let mut next = |below: usize| {
        let number = u16::from_be_bytes([random.next().unwrap(), random.next().unwrap()]);
        usize::from(number) % below
    };
    let examples = examples();
    let mut guest = Guest::ready();
    let mut good = 0;
    for _ in 0..50_000 {
        let mut request = examples[next(examples.len())].clone();
        for _ in 0..next(4) {
            let place = next(request.len());
            // Small numbers fit more often.
            request[place] = if next(2) == 0 { next(8) } else { next(256) } as u8;
        }
        if next(8) == 0 {
            request.truncate(next(request.len()));
        }
        let answer = guest.ask(&request);
        good += u32::from(answer.is_ok());
        let data = answer.unwrap_or_else(|failure| failure.data);
        assert!(data.len() <= MAX_READ);
        assert!(guest.session.forks.len() <= MAX_FORKS);
        if !guest.session.is_volume_open {
            guest.ask(&log_in()).unwrap();
            guest.ask(&open_volume(b"Shared")).unwrap();
            guest.open(b"Read Me.txt", false, 1).unwrap();
        }
    }
    // Otherwise it would try nothing but the first check.
    assert!((10_000..40_000).contains(&good), "{good}");

    let examples = [examples, writing_examples()].concat();
    let mut good = 0;
    for round in 0..50_000 {
        if round % 100 == 0 {
            guest = Guest::writer();
        }
        let mut request = examples[next(examples.len())].clone();
        for _ in 0..next(3) {
            let place = next(request.len());
            request[place] = if next(2) == 0 { next(8) } else { next(256) } as u8;
        }
        good += u32::from(guest.ask(&request).is_ok());
        // Whatever happened, each file can be reached, and in one place only.
        if round % 100 == 99 {
            guest.session = Session::default();
            guest.ask(&log_in()).unwrap();
            guest.ask(&open_volume(b"Shared")).unwrap();
            let mut seen = BTreeSet::new();
            let mut folders = vec![ROOT];
            while let Some(folder) = folders.pop() {
                for entry in guest.folder.list(folder).unwrap() {
                    let info = guest.folder.info(entry.id).unwrap();
                    assert_eq!(info.parent, folder);
                    assert_eq!(guest.folder.look_up(folder, &info.name), Ok(entry.id));
                    assert!(seen.insert(entry.id));
                    folders.extend(entry.is_folder.then_some(entry.id));
                }
            }
        }
    }
    assert!((5_000..40_000).contains(&good), "{good}");
}

#[test]
fn dates_count_from_2000() {
    let at = |seconds: i64| {
        let time = Duration::from_secs(seconds.unsigned_abs());
        if seconds < 0 {
            SystemTime::UNIX_EPOCH - time
        } else {
            SystemTime::UNIX_EPOCH + time
        }
    };
    assert_eq!(date(at(946_684_800)), 0);
    assert_eq!(date(at(946_684_799)), -1);
    for date in [0, 1, -1, 860_000_000, NEVER + 1, i32::MAX] {
        assert_eq!(super::date(time(date)), date);
    }
    assert_eq!(date(at(-8_000_000_000)), NEVER + 1);
    assert_eq!(date(at(8_000_000_000)), i32::MAX);
}
