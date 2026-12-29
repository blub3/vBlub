use super::*;
use crate::double::tests::write as write_double;
use std::{env, fs::OpenOptions, process};

/// A folder for one test, and what the guest sees of it
struct Test {
    path: PathBuf,
    folder: DiskFolder,
}

impl Test {
    /// `make` fills the folder "Shared"; "outside" is beside it, with a secret.
    fn new(name: &str, make: impl FnOnce(&Path)) -> Self {
        let path = env::temp_dir().join(format!("vblub-share-{name}-{}", process::id()));
        // From a run before that was stopped
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("outside")).unwrap();
        fs::write(path.join("outside/file"), "secret").unwrap();
        let shared = path.join("Shared");
        fs::create_dir(&shared).unwrap();
        make(&shared);
        let folder = DiskFolder::open(&shared, &[]).unwrap();
        Self { path, folder }
    }

    fn shared(&self) -> PathBuf {
        self.path.join("Shared")
    }

    /// The names in a folder, as the guest gets them
    fn names(&mut self, id: Id) -> Vec<String> {
        let entries = self.folder.list(id).unwrap();
        let name = |entry: Entry| {
            let info = self.folder.info(entry.id).unwrap();
            assert_eq!((info.parent, info.is_folder()), (id, entry.is_folder));
            assert_eq!(self.folder.look_up(id, &info.name), Ok(entry.id));
            String::from_utf8_lossy(&info.name).into_owned()
        };
        entries.into_iter().map(name).collect()
    }

    fn id(&mut self, way: &str) -> Id {
        let mut id = ROOT;
        for name in way.split('/') {
            id = self.folder.look_up(id, name.as_bytes()).unwrap();
        }
        id
    }

    fn read(&mut self, id: Id) -> Result<Vec<u8>> {
        read(&mut self.folder, id)
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn folder_with(children: Option<usize>) -> Kind {
    let finder = [0; 32];
    Kind::Folder { children, finder }
}

fn read(folder: &mut DiskFolder, id: Id) -> Result<Vec<u8>> {
    let mut part = folder.open(id, Part::Data)?;
    let mut room = [0; 100];
    let length = part.read_at(0, &mut room)?;
    Ok(room[..length].to_vec())
}

#[test]
fn a_folder_can_be_read() {
    let mut test = Test::new("read", |shared| {
        fs::write(shared.join("Read Me.TXT"), "Hello").unwrap();
        fs::write(shared.join("archive.sit"), [7; 1000]).unwrap();
        fs::write(shared.join("empty"), "").unwrap();
        fs::create_dir_all(shared.join("Folder/Deeper")).unwrap();
        fs::write(shared.join("Folder/a"), "a").unwrap();
        for hidden in [".DS_Store", ".ssh", "Thumbs.db", "Folder/.hidden"] {
            fs::write(shared.join(hidden), "").unwrap();
        }
    });
    let names = test.names(ROOT);
    assert_eq!(names, ["archive.sit", "empty", "Folder", "Read Me.TXT"]);
    let root = test.folder.info(ROOT).unwrap();
    assert_eq!((root.parent, root.name), (ABOVE_ROOT, b"Shared".to_vec()));
    assert_eq!(root.kind, folder_with(Some(4)));

    let file = test.id("read me.txt");
    let info = test.folder.info(file).unwrap();
    let kind = |data, type_and_creator: &[u8; 8]| {
        let mut finder = [0; 32];
        finder[..8].copy_from_slice(type_and_creator);
        Kind::File {
            data,
            resources: Some(0),
            finder,
        }
    };
    assert_eq!(info.kind, kind(5, b"TEXTttxt"));
    let on_host = fs::metadata(test.shared().join("Read Me.TXT")).unwrap();
    assert_eq!(info.modified, on_host.modified().unwrap());
    let empty = test.id("empty");
    let info = test.folder.info(empty).unwrap();
    assert_eq!(info.kind, kind(0, &UNKNOWN));

    let mut part = test.folder.open(file, Part::Data).unwrap();
    let mut room = [0; 3];
    assert_eq!(part.len(), Ok(5));
    assert_eq!((part.read_at(1, &mut room), &room), (Ok(3), b"ell"));
    assert_eq!((part.read_at(4, &mut room), room[0]), (Ok(1), b'o'));
    assert_eq!(part.read_at(5, &mut room), Ok(0));
    assert_eq!(part.read_at(u64::MAX, &mut room), Ok(0));
    let mut part = test.folder.open(file, Part::Resources).unwrap();
    assert_eq!((part.len(), part.read_at(0, &mut room)), (Ok(0), Ok(0)));

    let folder = test.id("Folder");
    let info = test.folder.info(folder).unwrap();
    assert_eq!(info.kind, folder_with(Some(2)));
    assert_eq!(test.names(folder), ["a", "Deeper"]);
    assert_eq!(test.folder.list(file), Err(Error::WrongKind));
    assert_eq!(test.folder.look_up(file, b"a"), Err(Error::WrongKind));
    assert_eq!(test.read(folder), Err(Error::WrongKind));

    let space = test.folder.space().unwrap();
    assert!(space.total > 0 && space.free <= space.total);
}

/// Whatever a guest makes up is not there.
/// The type and the creator of a file, and how long its resources are
fn second(test: &mut Test, name: &str) -> ([u8; 8], Option<u64>) {
    let id = test.id(name);
    match test.folder.info(id).unwrap().kind {
        Kind::File {
            finder, resources, ..
        } => (finder[..8].try_into().unwrap(), resources),
        other => panic!("{other:?}"),
    }
}

fn read_resources(test: &mut Test, name: &str) -> Result<Vec<u8>> {
    let id = test.id(name);
    let mut part = test.folder.open(id, Part::Resources)?;
    let mut all = vec![0; part.len()? as usize];
    // In two steps, as guests do it
    let half = all.len() / 2;
    assert_eq!(part.read_at(0, &mut all[..half])?, half);
    let rest = all.len() - half;
    let mut room = vec![0; rest + 100];
    assert_eq!(part.read_at(half as u64, &mut room)?, rest);
    all[half..].copy_from_slice(&room[..rest]);
    assert_eq!(part.read_at(all.len() as u64, &mut room), Ok(0));
    Ok(all)
}

/// Another Mac wrote the files, on a disk that cannot store it in another way.
#[test]
fn files_beside_have_the_resources() {
    let resources: Vec<u8> = (0..5000).map(|at| (at % 251) as u8).collect();
    let finder: [u8; 32] = std::array::from_fn(|at| if at < 8 { b"APPLvBlu"[at] } else { 7 });
    let whole = write_double(&[(9, &finder), (2, &resources)]);
    let mut test = Test::new("beside", |shared| {
        for name in [
            "Program",
            "Damaged.txt",
            "Only a type",
            "Plain.txt",
            "Nothing",
        ] {
            fs::write(shared.join(name), "data").unwrap();
        }
        fs::write(shared.join("._Program"), &whole).unwrap();
        // The end is missing.
        fs::write(shared.join("._Damaged.txt"), &whole[..5000]).unwrap();
        let only_type = write_double(&[(9, &finder)]);
        fs::write(shared.join("._Only a type"), only_type).unwrap();
        fs::write(shared.join("._Nothing"), "").unwrap();
        // It belongs to no file.
        fs::write(shared.join("._Alone"), &whole).unwrap();
        // There is no room for more characters.
        fs::write(shared.join("z".repeat(255)), "data").unwrap();
    });
    let names = [
        "Damaged.txt",
        "Nothing",
        "Only a type",
        "Plain.txt",
        "Program",
    ];
    let mut found = test.names(ROOT);
    let long = found.pop().unwrap();
    assert_eq!(found, names);
    assert_eq!(second(&mut test, &long), (UNKNOWN, Some(0)));
    assert_eq!(second(&mut test, "Program"), (*b"APPLvBlu", Some(5000)));
    let id = test.id("Program");
    match test.folder.info(id).unwrap().kind {
        Kind::File {
            data, finder: all, ..
        } => assert_eq!((data, all), (4, finder)),
        other => panic!("{other:?}"),
    }
    assert_eq!(read_resources(&mut test, "Program"), Ok(resources));
    assert_eq!(test.read(id), Ok(b"data".to_vec()));
    assert_eq!(second(&mut test, "Only a type"), (*b"APPLvBlu", Some(0)));
    assert_eq!(second(&mut test, "Plain.txt"), (*b"TEXTttxt", Some(0)));
    assert_eq!(read_resources(&mut test, "Plain.txt"), Ok(vec![]));
    // Nobody may take these for files without resources.
    for (name, kind) in [("Damaged.txt", b"TEXTttxt"), ("Nothing", &UNKNOWN)] {
        assert_eq!(second(&mut test, name), (*kind, None));
        assert_eq!(read_resources(&mut test, name), Err(Error::Broken));
    }

    // Somebody cuts it off while the guest reads.
    let mut part = test.folder.open(id, Part::Resources).unwrap();
    let file = OpenOptions::new()
        .write(true)
        .open(test.shared().join("._Program"))
        .unwrap();
    file.set_len(1000).unwrap();
    assert_eq!(part.read_at(0, &mut [0; 5000]), Err(Error::Broken));
}

#[test]
fn huge_files_beside_need_no_memory() {
    // The entry says 3 GB, and the file has them, but as a hole.
    let mut start = write_double(&[(2, &[])]);
    start[34..38].copy_from_slice(&(3_u32 << 30).to_be_bytes());
    let mut test = Test::new("huge", |shared| {
        fs::write(shared.join("a"), "data").unwrap();
        fs::write(shared.join("._a"), &start).unwrap();
        let file = OpenOptions::new().write(true).open(shared.join("._a"));
        file.unwrap().set_len(4 << 30).unwrap();
    });
    assert_eq!(second(&mut test, "a"), (UNKNOWN, Some(3 << 30)));
    let id = test.id("a");
    let mut part = test.folder.open(id, Part::Resources).unwrap();
    assert_eq!(part.read_at((3 << 30) - 5, &mut [1; 100]), Ok(5));
}

#[cfg(unix)]
#[test]
fn only_files_are_opened_beside() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let whole = write_double(&[(2, b"secret")]);
    let mut test = Test::new("beside-links", |shared| {
        for name in ["link", "folder", "pipe", "locked"] {
            fs::write(shared.join(name), "data").unwrap();
        }
        fs::write(shared.join("../outside/double"), &whole).unwrap();
        symlink("../outside/double", shared.join("._link")).unwrap();
        fs::create_dir(shared.join("._folder")).unwrap();
        let pipe = process::Command::new("mkfifo")
            .arg(shared.join("._pipe"))
            .status();
        assert!(pipe.unwrap().success());
        fs::write(shared.join("._locked"), &whole).unwrap();
        let nobody = fs::Permissions::from_mode(0o0);
        fs::set_permissions(shared.join("._locked"), nobody).unwrap();
    });
    // An administrator may read everything.
    let is_locked = File::open(test.shared().join("._locked")).is_err();
    let names = ["link", "folder", "pipe", "locked"];
    for name in &names[..if is_locked { 4 } else { 3 }] {
        assert_eq!(second(&mut test, name), (UNKNOWN, None), "{name}");
        assert_eq!(
            read_resources(&mut test, name),
            Err(Error::Denied),
            "{name}"
        );
    }
}

/// Where macOS keeps them on its own disks
#[cfg(target_os = "macos")]
#[test]
fn macos_keeps_resources_with_the_file() {
    let resources: Vec<u8> = (0..9000).map(|at| (at % 253) as u8).collect();
    let other = write_double(&[(9, &[b'x'; 32]), (2, b"other")]);
    let mut test = Test::new("native", |shared| {
        for name in ["Both", "Type", "Beside"] {
            fs::write(shared.join(name), "data").unwrap();
            fs::write(shared.join(format!("._{name}")), &other).unwrap();
        }
        fs::write(shared.join("Both/..namedfork/rsrc"), &resources).unwrap();
        for name in ["Both", "Type"] {
            let mut finder = [0; 32];
            finder[..10].copy_from_slice(b"APPLvBlu  ");
            let path = shared.join(name);
            let flags = rustix::fs::XattrFlags::empty();
            rustix::fs::setxattr(path, "com.apple.FinderInfo", &finder, flags).unwrap();
        }
    });
    assert_eq!(second(&mut test, "Both"), (*b"APPLvBlu", Some(9000)));
    assert_eq!(read_resources(&mut test, "Both"), Ok(resources));
    // What is missing there can be beside it, such as in an unpacked archive.
    assert_eq!(second(&mut test, "Type"), (*b"APPLvBlu", Some(5)));
    assert_eq!(second(&mut test, "Beside"), (*b"xxxxxxxx", Some(5)));

    // Another file with the name is another one, also for this part.
    let id = test.id("Both");
    fs::remove_file(test.shared().join("Both")).unwrap();
    fs::write(test.shared().join("Both"), "new").unwrap();
    assert!(test.folder.open(id, Part::Resources).is_err());
}

#[test]
fn made_up_names_and_numbers_lead_nowhere() {
    let mut test = Test::new("made-up", |shared| {
        fs::create_dir(shared.join("Folder")).unwrap();
        fs::write(shared.join("Folder/file"), "").unwrap();
        fs::write(shared.join(".hidden"), "").unwrap();
    });
    for name in [
        "..",
        ".",
        "",
        "/",
        "../outside",
        "../outside/file",
        "Folder/file",
        "Folder/..",
        ".hidden",
        "file\0",
    ] {
        let found = test.folder.look_up(ROOT, name.as_bytes());
        assert_eq!(found, Err(Error::NotFound), "{name}");
    }
    for id in [Id(0), ABOVE_ROOT, Id(3), Id(16), Id(1000), Id(u32::MAX)] {
        assert_eq!(test.folder.info(id), Err(Error::NotFound));
        assert_eq!(test.folder.list(id), Err(Error::NotFound));
        assert_eq!(test.folder.look_up(id, b"file"), Err(Error::NotFound));
        assert_eq!(test.read(id), Err(Error::NotFound));
    }
}

#[test]
fn odd_names_can_be_opened() {
    // One "é" is a character, the other an "e" and a mark.
    let mut names = vec!["Gr\u{f6}\u{df}e", "Cafe\u{301}", "日本"];
    // As the guest writes them, in Mac Roman
    let mut in_guest = vec![b"Gr\x9a\xa7e".as_slice(), b"CAF\x83"];
    // Windows has no such names.
    if cfg!(not(windows)) {
        names.extend(["a\nb", "a\\b", "c:d"]);
        in_guest.push(b"c/d");
    }
    let long = "x".repeat(200);
    let mut test = Test::new("names", |shared| {
        for name in names.iter().copied().chain([long.as_str()]) {
            fs::write(shared.join(name), name).unwrap();
        }
    });
    let entries = test.folder.list(ROOT).unwrap();
    let mut contents: Vec<_> = entries
        .iter()
        .map(|entry| {
            let info = test.folder.info(entry.id).unwrap();
            assert!(info.name.len() <= names::MAX_NAME);
            String::from_utf8(test.read(entry.id).unwrap()).unwrap()
        })
        .collect();
    contents.sort();
    let mut expected: Vec<_> = names.iter().map(ToString::to_string).collect();
    expected.push("x".repeat(100));
    expected.sort();
    assert_eq!(contents, expected);
    for name in in_guest {
        assert!(test.folder.look_up(ROOT, name).is_ok(), "{name:?}");
    }
}

/// macOS does not let anybody make such names.
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_no_text_can_be_opened() {
    use std::os::unix::ffi::OsStrExt;
    let names = [b"a\xff.txt".as_slice(), b"a\xfe.txt", b"\xc3"].map(OsStr::from_bytes);
    let mut test = Test::new("no-text", |shared| {
        for name in names {
            fs::write(shared.join(name), name.as_bytes()).unwrap();
        }
    });
    let entries = test.folder.list(ROOT).unwrap();
    let mut contents: Vec<_> = entries
        .iter()
        .map(|entry| test.read(entry.id).unwrap())
        .collect();
    contents.sort();
    assert_eq!(contents, [b"a\xfe.txt".as_slice(), b"a\xff.txt", b"\xc3"]);
}

#[test]
fn a_number_means_one_file_only() {
    let mut test = Test::new("replaced", |shared| {
        for name in ["changed", "deleted", "replaced", "renamed"] {
            fs::write(shared.join(name), "old").unwrap();
        }
        fs::create_dir(shared.join("folder")).unwrap();
        fs::write(shared.join("folder/file"), "old").unwrap();
    });
    let shared = test.shared();
    let ways = ["changed", "deleted", "replaced", "renamed", "folder/file"];
    let [changed, deleted, replaced, renamed, inside] = ways.map(|way| test.id(way));
    let mut open = test.folder.open(replaced, Part::Data).unwrap();

    fs::write(shared.join("changed"), "new content").unwrap();
    fs::remove_file(shared.join("deleted")).unwrap();
    // As programs do that save a document
    fs::write(shared.join("new"), "new").unwrap();
    fs::rename(shared.join("new"), shared.join("replaced")).unwrap();
    fs::rename(shared.join("renamed"), shared.join("other name")).unwrap();
    fs::rename(shared.join("folder"), test.path.join("outside/folder")).unwrap();
    fs::create_dir(shared.join("folder")).unwrap();
    fs::write(shared.join("folder/file"), "new").unwrap();

    assert_eq!(test.read(changed).unwrap(), b"new content");
    let info = test.folder.info(changed).unwrap();
    assert!(matches!(info.kind, Kind::File { data: 11, .. }));
    for id in [deleted, replaced, renamed, inside] {
        assert_eq!(test.read(id), Err(Error::NotFound));
        assert_eq!(test.folder.info(id), Err(Error::NotFound));
    }
    // What is open stays the same file.
    let mut room = [0; 10];
    assert_eq!(
        (open.read_at(0, &mut room), &room[..3]),
        (Ok(3), b"old".as_slice())
    );

    // The new files have new numbers, the one that stayed keeps its own.
    let names = test.names(ROOT);
    assert_eq!(names, ["changed", "folder", "other name", "replaced"]);
    assert_eq!(test.id("changed"), changed);
    for (way, old) in [("replaced", replaced), ("folder/file", inside)] {
        let new = test.id(way);
        assert!(new > old);
        assert_eq!(test.read(new).unwrap(), b"new");
    }
    // Nothing is left of the others.
    assert_eq!(test.folder.disk().nodes.len(), 6);
}

#[test]
fn new_files_are_found_by_name() {
    let mut test = Test::new("new", |_| ());
    assert_eq!(test.folder.look_up(ROOT, b"file"), Err(Error::NotFound));
    let file = test.shared().join("file");
    fs::write(&file, "").unwrap();
    let id = test.folder.look_up(ROOT, b"file").unwrap();
    let info = test.folder.info(ROOT).unwrap();
    assert_eq!(info.kind, folder_with(Some(1)));
    fs::remove_file(&file).unwrap();
    assert_eq!(test.folder.look_up(ROOT, b"file"), Err(Error::NotFound));
    assert_eq!(test.folder.info(id), Err(Error::NotFound));

    // A folder that has not changed for some time is not read again.
    fs::write(&file, "").unwrap();
    let old = SystemTime::now() - Duration::from_secs(3600);
    let shared = test.shared();
    let set = |time| File::open(&shared).unwrap().set_modified(time).unwrap();
    if cfg!(unix) {
        set(old);
        let id = test.folder.look_up(ROOT, b"file").unwrap();
        let next = test.folder.disk().next;
        test.folder
            .disk()
            .nodes
            .get_mut(&id)
            .unwrap()
            .found
            .identity
            .number ^= 1;
        assert_eq!(test.folder.look_up(ROOT, b"FILE"), Ok(id));
        assert_eq!(test.folder.look_up(ROOT, b"none"), Err(Error::NotFound));
        assert_eq!(test.folder.disk().next, next);
        set(old + Duration::from_secs(1));
        assert_eq!(test.folder.look_up(ROOT, b"file"), Ok(Id(next)));
    }
}

#[test]
fn limits_hold() {
    let mut test = Test::new("limits", |shared| {
        let deep = ["d"; MAX_DEPTH + 1].join("/");
        fs::create_dir_all(shared.join("Deep").join(deep)).unwrap();
        fs::create_dir(shared.join("Many")).unwrap();
        for n in 0..MAX_CHILDREN {
            File::create(shared.join(format!("Many/A long name with the number {n}"))).unwrap();
        }
    });
    let mut deepest = test.id("Deep");
    let mut depth = 1;
    while let Ok(list) = test.folder.list(deepest) {
        deepest = list[0].id;
        depth += 1;
    }
    assert_eq!(depth, MAX_DEPTH);
    assert_eq!(test.folder.info(deepest).unwrap().kind, folder_with(None));

    // This took minutes if it were quadratic.
    let many = test.id("Many");
    let start = std::time::Instant::now();
    let entries = test.folder.list(many).unwrap();
    assert_eq!(entries.len(), MAX_CHILDREN);
    for entry in &entries {
        test.folder.info(entry.id).unwrap();
    }
    println!("{MAX_CHILDREN} files: {:?}", start.elapsed());
    let children = Some(MAX_CHILDREN);
    assert_eq!(test.folder.info(many).unwrap().kind, folder_with(children));

    // No list is better than one that is not complete. Others still work.
    let more = test.shared().join("Many/one more");
    File::create(&more).unwrap();
    assert_eq!(test.folder.list(many), Err(Error::Denied));
    let info = test.folder.info(many).unwrap();
    assert_eq!(info.kind, folder_with(None));
    fs::remove_file(more).unwrap();
    let nodes = test.folder.disk().nodes.len();
    test.folder.disk().forget(many);
    assert_eq!(test.folder.disk().nodes.len(), nodes - MAX_CHILDREN - 1);
    test.folder.disk().max_nodes = 5000;
    test.folder.list(ROOT).unwrap();
    let many = test.id("Many");
    assert_eq!(test.folder.list(many), Err(Error::Denied));
    assert_eq!(test.names(ROOT), ["Deep", "Many"]);
    assert!(test.folder.disk().nodes.len() < 5000);
}

#[test]
fn folders_with_too_much_are_refused() {
    let test = Test::new("refused", |shared| {
        fs::create_dir_all(shared.join("Library/machine")).unwrap();
        fs::write(shared.join("file"), "").unwrap();
    });
    let shared = test.shared();
    let library = shared.join("Library");
    let open = |path: &Path| DiskFolder::open(path, &[&library, Path::new("/not/there")]);
    // Around vBlub's own folder, this itself, and inside of it
    for path in [
        &shared,
        &library,
        &library.join("machine"),
        &shared.join("Library/.."),
    ] {
        assert!(matches!(open(path), Err(Refusal::TooMuch)), "{path:?}");
    }
    assert!(open(&test.path.join("outside")).is_ok());
    assert!(matches!(
        open(&shared.join("file")),
        Err(Refusal::NotAFolder)
    ));
    assert!(matches!(
        open(&shared.join("none")),
        Err(Refusal::Failed(_))
    ));
    let home = env::home_dir().unwrap();
    for path in [Path::new("/"), &home, home.parent().unwrap()] {
        assert!(matches!(open(path), Err(Refusal::TooMuch)), "{path:?}");
    }
    let home = Path::new("/home/somebody");
    assert!(may_share(&home.join("Shared"), Some(home), &[]));
    assert!(may_share(Path::new("/home/somebody else"), Some(home), &[]));
    for hidden in [".ssh", ".config/vblub", "Work/.git/hooks", ".Trash"] {
        assert!(!may_share(&home.join(hidden), Some(home), &[]), "{hidden}");
    }
    assert!(!may_share(Path::new("/other/.hidden/a"), Some(home), &[]));
    for private in PRIVATE {
        assert!(!may_share(&home.join(private), Some(home), &[]));
        assert!(!may_share(&home.join(private).join("a"), Some(home), &[]));
        assert!(may_share(
            &Path::new("/other").join(private),
            Some(home),
            &[]
        ));
    }
    if cfg!(target_os = "macos") {
        for path in [
            "/home/SOMEBODY/library/Keychains",
            "/system/Library",
            "/HOME",
        ] {
            assert!(!may_share(Path::new(path), Some(home), &[]), "{path}");
        }
        let library = env::home_dir().unwrap().join("library");
        assert!(matches!(open(&library), Err(Refusal::TooMuch)));
    }
    for system in SYSTEM {
        assert!(!may_share(Path::new(system), None, &[]));
        assert!(!may_share(&Path::new(system).join("a/b"), None, &[]));
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        },
        process::Command,
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::Instant,
    };

    fn make_pipe(path: &Path) {
        assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
    }

    #[test]
    fn links_are_not_there() {
        let mut test = Test::new("links", |shared| {
            fs::write(shared.join("file"), "inside").unwrap();
            fs::create_dir(shared.join("folder")).unwrap();
            symlink("../outside", shared.join("folder out")).unwrap();
            symlink("../outside/file", shared.join("file out")).unwrap();
            symlink("folder", shared.join("folder in")).unwrap();
            symlink("file", shared.join("file in")).unwrap();
            symlink("/", shared.join("root")).unwrap();
            symlink("nothing", shared.join("dangling")).unwrap();
            symlink("loop", shared.join("loop")).unwrap();
        });
        assert_eq!(test.names(ROOT), ["file", "folder"]);
        for name in ["folder out", "file out", "folder in", "root"] {
            let found = test.folder.look_up(ROOT, name.as_bytes());
            assert_eq!(found, Err(Error::NotFound));
        }
    }

    /// Something else takes the place of what the guest already knows.
    #[test]
    fn what_becomes_a_link_or_a_pipe_is_gone() {
        for kind in ["link out", "link in", "pipe", "folder"] {
            let mut test = Test::new("becomes", |shared| {
                fs::create_dir_all(shared.join("a/b")).unwrap();
                fs::write(shared.join("a/b/file"), "inside").unwrap();
                fs::write(shared.join("file"), "inside").unwrap();
            });
            let shared = test.shared();
            let [file, inner] = ["file", "a/b/file"].map(|way| test.id(way));
            let [a, b] = ["a", "a/b"].map(|way| test.id(way));
            let moved = test.path.join("moved");
            fs::create_dir(&moved).unwrap();
            // The folder on the way is the outer one.
            for name in ["file", "a"] {
                let place = shared.join(name);
                fs::rename(&place, moved.join(name)).unwrap();
                match kind {
                    // To the very same file or folder
                    "link out" => symlink(moved.join(name), &place).unwrap(),
                    "link in" => {
                        fs::rename(moved.join(name), shared.join(format!("{name} 2"))).unwrap();
                        symlink(format!("{name} 2"), &place).unwrap();
                    }
                    "pipe" => make_pipe(&place),
                    _ => fs::create_dir(&place).unwrap(),
                }
            }
            for id in [file, inner, a, b] {
                assert_eq!(test.folder.info(id), Err(Error::NotFound), "{kind}");
            }
            assert_eq!(test.read(file), Err(Error::NotFound), "{kind}");
            assert_eq!(test.read(inner), Err(Error::NotFound), "{kind}");
            for id in [a, b] {
                assert_eq!(test.folder.list(id), Err(Error::NotFound), "{kind}");
                let found = test.folder.look_up(id, b"file");
                assert_eq!(found, Err(Error::NotFound), "{kind}");
            }
        }
    }

    #[test]
    fn pipes_and_sockets_are_not_there() {
        let mut listener = None;
        let mut test = Test::new("pipes", |shared| {
            make_pipe(&shared.join("pipe"));
            // The path of a socket must be short.
            let short = env::temp_dir().join(format!("vb{}", process::id()));
            listener = Some(UnixListener::bind(&short).unwrap());
            fs::rename(short, shared.join("socket")).unwrap();
            fs::write(shared.join("file"), "").unwrap();
        });
        assert_eq!(test.names(ROOT), ["file"]);
        assert_eq!(test.folder.info(ROOT).unwrap().kind, folder_with(Some(1)));
    }

    #[test]
    fn what_the_host_may_not_read_is_denied() {
        let mut test = Test::new("denied", |shared| {
            fs::write(shared.join("file"), "closed").unwrap();
            fs::create_dir(shared.join("folder")).unwrap();
            fs::write(shared.join("folder/inside"), "").unwrap();
            fs::write(shared.join("open"), "open").unwrap();
        });
        let inside = test.id("folder/inside");
        let paths = ["file", "folder"].map(|name| test.shared().join(name));
        let set = |mode| {
            for path in &paths {
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        set(0);
        // An administrator may read everything.
        if File::open(&paths[0]).is_err() {
            // They are shown, as on the host.
            assert_eq!(test.names(ROOT), ["file", "folder", "open"]);
            let [file, folder, open] = ["file", "folder", "open"].map(|way| test.id(way));
            assert_eq!(test.read(file), Err(Error::Denied));
            assert_eq!(test.folder.list(folder), Err(Error::Denied));
            assert_eq!(test.folder.info(inside), Err(Error::Denied));
            assert_eq!(test.read(open).unwrap(), b"open");
        }
        set(0o700);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn files_with_the_hidden_flag_are_not_there() {
        let mut test = Test::new("flag", |shared| {
            fs::write(shared.join("file"), "").unwrap();
            fs::write(shared.join("flagged"), "").unwrap();
            let mut command = Command::new("chflags");
            let status = command.arg("hidden").arg(shared.join("flagged")).status();
            assert!(status.unwrap().success());
        });
        assert_eq!(test.names(ROOT), ["file"]);
    }

    /// What is only in iCloud is shown, but nothing makes the host load it.
    #[cfg(target_os = "macos")]
    #[test]
    fn what_is_away_is_not_read() {
        let mut test = Test::new("away", |shared| {
            fs::create_dir_all(shared.join("folder/deeper")).unwrap();
            for name in ["file", "folder/inside"] {
                fs::write(shared.join(name), "content").unwrap();
            }
        });
        let [file, folder, inside] = ["file", "folder", "folder/inside"].map(|way| test.id(way));
        let mut open = test.folder.open(file, Part::Data).unwrap();
        let shared = test.shared();
        let mark = |mark, name| {
            let mut command = Command::new("chflags");
            let status = command.arg(mark).arg(shared.join(name)).status();
            assert!(status.unwrap().success());
        };
        mark("opaque", "file");
        mark("opaque", "folder");
        assert_eq!(test.names(ROOT), ["file", "folder"]);
        let info = test.folder.info(file).unwrap();
        assert!(matches!(
            info.kind,
            Kind::File {
                data: 7,
                resources: None,
                ..
            }
        ));
        assert_eq!(test.read(file), Err(Error::Denied));
        let resources = test.folder.open(file, Part::Resources);
        assert_eq!(resources.err(), Some(Error::Denied));
        assert_eq!(open.read_at(0, &mut [0; 7]), Err(Error::Denied));
        let info = test.folder.info(folder).unwrap();
        assert_eq!(info.kind, folder_with(None));
        assert_eq!(test.folder.list(folder), Err(Error::Denied));
        assert_eq!(test.folder.look_up(folder, b"inside"), Err(Error::Denied));
        assert_eq!(test.folder.info(inside), Err(Error::Denied));
        mark("noopaque", "file");
        assert_eq!(test.read(file).unwrap(), b"content");
        mark("noopaque", "folder");
        assert_eq!(test.read(inside).unwrap(), b"content");
    }

    /// Runs `swap` again and again in another thread while `look` looks.
    fn race(swap: impl Fn() + Sync, mut look: impl FnMut()) {
        let ended = AtomicBool::new(false);
        let start = Instant::now();
        // The second limit is for a look that fails.
        let limit = Duration::from_secs(5);
        thread::scope(|scope| {
            scope.spawn(|| {
                while !ended.load(Ordering::Relaxed) && start.elapsed() < limit {
                    swap();
                }
            });
            while start.elapsed() < Duration::from_secs(1) {
                look();
            }
            ended.store(true, Ordering::Relaxed);
        });
    }

    /// The folder on the way is a link that leads out for some of the time, and
    /// another folder for some.
    #[test]
    fn a_folder_that_is_swapped_never_leads_out() {
        let mut test = Test::new("swapped", |shared| {
            fs::create_dir_all(shared.join("way/inner")).unwrap();
            fs::write(shared.join("way/inner/file"), "inside").unwrap();
            fs::write(shared.join("way/file"), "inside").unwrap();
        });
        let outside = test.path.join("outside");
        fs::create_dir(outside.join("inner")).unwrap();
        fs::write(outside.join("inner/file"), "secret").unwrap();
        fs::write(outside.join("only outside"), "secret").unwrap();
        fs::write(outside.join("inner/only outside"), "secret").unwrap();
        let ways = ["way", "way/inner", "way/file", "way/inner/file"];
        let [way, inner, file, deeper] = ways.map(|way| test.id(way));
        let shared = test.shared();
        let [place, moved] = ["way", "moved"].map(|name| shared.join(name));
        let swap = || {
            fs::rename(&place, &moved).unwrap();
            symlink(&outside, &place).unwrap();
            fs::remove_file(&place).unwrap();
            fs::rename(&outside, &place).unwrap();
            fs::rename(&place, &outside).unwrap();
            fs::rename(&moved, &place).unwrap();
        };
        let (mut good, mut bad) = (0, 0);
        let folder = &mut test.folder;
        race(swap, || {
            for id in [file, deeper] {
                match read(folder, id) {
                    Ok(content) => {
                        assert_eq!(content, b"inside");
                        good += 1;
                    }
                    Err(_) => bad += 1,
                }
            }
            for id in [way, inner] {
                let found = folder.look_up(id, b"only outside");
                assert!(found.is_err());
                let _ = folder.list(id);
                // Not even for a moment
                let disk = folder.disk();
                let mut nodes = disk.nodes.values();
                assert!(nodes.all(|node| node.host != "only outside"));
            }
        });
        println!("{good} reads worked, {bad} did not");
        assert!(good > 0 && bad > 0);
    }

    /// The exchange can come between the look at a folder and its opening.
    #[test]
    fn a_folder_that_is_swapped_while_it_opens_is_not_read() {
        let mut test = Test::new("opening", |shared| {
            fs::create_dir(shared.join("way")).unwrap();
            fs::write(shared.join("way/file"), "inside").unwrap();
        });
        let outside = test.path.join("outside");
        fs::rename(outside.join("file"), outside.join("only outside")).unwrap();
        let way = test.id("way");
        let [place, moved] = ["way", "moved"].map(|name| test.shared().join(name));
        let swap = || {
            fs::rename(&place, &moved).unwrap();
            fs::rename(&outside, &place).unwrap();
            fs::rename(&place, &outside).unwrap();
            fs::rename(&moved, &place).unwrap();
        };
        let folder = &mut test.folder;
        race(swap, || {
            let _ = folder.list(way);
            let disk = folder.disk();
            let mut nodes = disk.nodes.values();
            assert!(nodes.all(|node| node.host != "only outside"));
        });
    }

    /// The same with the file itself: a link to a secret, another file, and a pipe
    /// on which a plain opening would wait for ever.
    #[test]
    fn a_file_that_is_swapped_stays_inside_and_never_blocks() {
        let mut test = Test::new("file-swapped", |shared| {
            fs::write(shared.join("file"), "inside").unwrap();
        });
        let file = test.id("file");
        let shared = test.shared();
        let [place, moved, link, pipe, other] =
            ["file", ".moved", ".link", ".pipe", ".other"].map(|name| shared.join(name));
        symlink(test.path.join("outside/file"), &link).unwrap();
        make_pipe(&pipe);
        fs::write(&other, "secret").unwrap();
        let swap = || {
            fs::rename(&place, &moved).unwrap();
            for other in [&link, &other, &pipe] {
                fs::rename(other, &place).unwrap();
                fs::rename(&place, other).unwrap();
            }
            fs::rename(&moved, &place).unwrap();
        };
        let (mut good, mut bad) = (0, 0);
        let folder = &mut test.folder;
        race(swap, || match read(folder, file) {
            Ok(content) => {
                assert_eq!(content, b"inside");
                good += 1;
            }
            Err(_) => bad += 1,
        });
        println!("{good} reads worked, {bad} did not");
        assert!(good > 0 && bad > 0);
    }
}
