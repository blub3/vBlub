//! Layers of disk images as files

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process,
};
use vblub_control::files;
use vblub_disk::{Access, Base, BaseFormat, BaseName, Qcow2, Raw};
use vblub_manager::images::{compact, detach, merge};

const SIZE: usize = 300_000;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("images-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        // Of an older process with the same number, which was stopped
        _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn create(&self, name: &str) -> File {
        let mut options = File::options();
        let file = options.read(true).write(true).create_new(true);
        file.open(self.path(name)).unwrap()
    }

    /// The image `name` with those below it, from the top
    fn open(&self, names: &[&str]) -> Qcow2 {
        let file = File::open(self.path(names[0])).unwrap();
        let image = Qcow2::open(file, Access::Read).unwrap();
        match names[1..] {
            [] => image.without_base().unwrap(),
            _ => image.with_base(Box::new(self.open(&names[1..]))).unwrap(),
        }
    }

    fn read(&self, names: &[&str]) -> Vec<u8> {
        let mut data = vec![];
        self.open(names).read_to_end(&mut data).unwrap();
        data
    }

    /// A layer that differs from what is below it at `position`
    fn add_layer(&self, name: &str, below: &[&str], position: usize) {
        let base: Box<dyn Base> = Box::new(self.open(below));
        let link = BaseName::new(below[0], BaseFormat::Qcow2);
        let file = self.create(name);
        let mut image = Qcow2::create_linked(file, &link, base, 12).unwrap();
        image.seek(SeekFrom::Start(position as u64)).unwrap();
        image.write_all(&[position as u8 | 1; 50_000]).unwrap();
        image.flush().unwrap();
    }

    fn names(&self) -> Vec<String> {
        let files = fs::read_dir(&self.0).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    fn all(&self) -> Vec<Vec<u8>> {
        let files = self.names().into_iter();
        files
            .map(|name| fs::read(self.path(&name)).unwrap())
            .collect()
    }

    /// `one` below `two` below `three`
    fn with_layers(name: &str) -> Self {
        let folder = Self::new(name);
        let mut image = Qcow2::create(folder.create("one"), SIZE as u64, 12).unwrap();
        image.write_all(&[5; 200_000]).unwrap();
        drop(image);
        folder.add_layer("two", &["one"], 10_000);
        folder.add_layer("three", &["two", "one"], 40_002);
        folder
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
fn assert_refused<T>(folder: &Folder, result: Result<T, String>, part: &str) {
    match result {
        Ok(_) => panic!("it worked"),
        Err(message) => assert!(message.contains(part), "{message}"),
    }
    assert!(!folder.names().iter().any(|name| name.ends_with(".new")));
}

#[test]
fn layers_merge_one_after_the_other() {
    let folder = Folder::with_layers("merge");
    let top = folder.read(&["three", "two", "one"]);
    let middle = folder.read(&["two", "one"]);
    // The lower one first: its name stays, so the upper one finds it.
    merge(&folder.path("two")).unwrap();
    assert_eq!(folder.names(), ["three", "two"]);
    assert!(folder.read(&["two"]) == middle);
    assert!(folder.read(&["three", "two"]) == top);
    compact(&folder.path("three")).unwrap();
    assert!(folder.read(&["three", "two"]) == top);
    merge(&folder.path("three")).unwrap();
    assert_eq!(folder.names(), ["three"]);
    assert!(folder.read(&["three"]) == top);
    assert_refused(&folder, merge(&folder.path("three")), "not linked");
}

#[test]
fn upper_layers_merge_first() {
    let folder = Folder::with_layers("upper");
    let top = folder.read(&["three", "two", "one"]);
    merge(&folder.path("three")).unwrap();
    assert_eq!(folder.names(), ["one", "three"]);
    assert!(folder.read(&["three", "one"]) == top);
    // As if the program had died before the files were exchanged
    let file = File::options()
        .read(true)
        .write(true)
        .open(folder.path("one"));
    let one = Qcow2::open(file.unwrap(), Access::Write).unwrap();
    let three = File::open(folder.path("three")).unwrap();
    let three = Qcow2::open(three, Access::Read).unwrap();
    three.merge_into(&mut one.without_base().unwrap()).unwrap();
    assert!(folder.read(&["three", "one"]) == top);
    merge(&folder.path("three")).unwrap();
    assert!(folder.read(&["three"]) == top);
}

#[test]
fn shared_bases_never_change() {
    let folder = Folder::with_layers("shared");
    folder.add_layer("other", &["one"], 70_000);
    let before = folder.all();
    let other = folder.read(&["other", "one"]);
    for layer in ["two", "other"] {
        assert_refused(&folder, merge(&folder.path(layer)), "is also the base of");
    }
    assert!(folder.all() == before);
    let (one, two) = (
        fs::read(folder.path("one")).unwrap(),
        folder.read(&["two", "one"]),
    );
    detach(&folder.path("two")).unwrap();
    assert!(fs::read(folder.path("one")).unwrap() == one);
    assert!(folder.read(&["two"]) == two);
    // Now only one image needs it.
    merge(&folder.path("other")).unwrap();
    assert!(folder.read(&["other"]) == other);
    assert!(folder.read(&["two"]) == two);
}

#[test]
fn images_in_use_are_left_alone() {
    let folder = Folder::with_layers("used");
    let before = folder.all();
    for (name, exclusive) in [("two", true), ("one", true), ("one", false)] {
        let file = File::options()
            .read(true)
            .write(true)
            .open(folder.path(name))
            .unwrap();
        let path = folder.path(name);
        files::lock(&file, path.to_str().unwrap(), exclusive).unwrap();
        assert!(merge(&folder.path("two")).is_err());
        if exclusive {
            assert_refused(&folder, detach(&folder.path("two")), "in use");
            assert_refused(&folder, compact(&folder.path("two")), "in use");
        }
        drop(file);
        assert!(folder.all() == before);
    }
    // A saved machine needs its disk as it is.
    for name in ["two.saved", "one.saved"] {
        fs::write(folder.path(name), "1").unwrap();
        assert_refused(&folder, merge(&folder.path("two")), "saved machine");
        if name == "two.saved" {
            assert_refused(&folder, detach(&folder.path("two")), "saved machine");
            assert_refused(&folder, compact(&folder.path("two")), "saved machine");
        }
        fs::remove_file(folder.path(name)).unwrap();
        assert!(folder.all() == before);
    }
}

#[test]
fn strange_bases_are_refused() {
    let folder = Folder::new("strange");
    fs::write(folder.path("raw"), [3; SIZE]).unwrap();
    let raw = || {
        let file = File::open(folder.path("raw")).unwrap();
        Box::new(Raw::open(file, Access::Read).unwrap())
    };
    for (n, name) in ["../secret", "/etc/passwd", "a/raw", "./raw", "."]
        .into_iter()
        .enumerate()
    {
        let layer = format!("layer{n}");
        let link = BaseName::new(name, BaseFormat::Raw);
        Qcow2::create_linked(folder.create(&layer), &link, raw(), 12).unwrap();
        for action in [merge, detach] {
            assert_refused(
                &folder,
                action(&folder.path(&layer)),
                "not in the same folder",
            );
        }
        fs::remove_file(folder.path(&layer)).unwrap();
    }
    // Linked to itself
    let link = BaseName::new("loop", BaseFormat::Qcow2);
    Qcow2::create_linked(folder.create("loop"), &link, raw(), 12).unwrap();
    assert!(merge(&folder.path("loop")).is_err());
    assert!(detach(&folder.path("loop")).is_err());
    fs::remove_file(folder.path("loop")).unwrap();

    let link = BaseName::new("raw", BaseFormat::Raw);
    Qcow2::create_linked(folder.create("layer"), &link, raw(), 12).unwrap();
    assert_refused(&folder, merge(&folder.path("layer")), "not a growing disk");
    detach(&folder.path("layer")).unwrap();
    assert!(folder.read(&["layer"]) == [3; SIZE]);
}
