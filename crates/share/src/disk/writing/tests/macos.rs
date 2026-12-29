//! What is different on macOS: both parts are in one file, and have one draft. Compiled
//! on Linux, but nobody has run them yet.

use super::*;

/// The resources, as every program of macOS can open them
fn fork(file: &Path) -> PathBuf {
    file.join("..namedfork/rsrc")
}

fn plain(shared: &Path) {
    let file = shared.join("Plain");
    fs::write(&file, content(OLD, 1000)).unwrap();
    fs::write(fork(&file), content(OLD_SECOND, 5000)).unwrap();
    fs::write(shared.join("Bare"), content(OTHER, 800)).unwrap();
}

#[test]
fn a_part_that_gets_shorter_leaves_the_other_one() {
    let mut play = Play::new(plain);
    let file = play.shared().join("Plain");
    let id = play.id("Plain");
    let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
    open.set_len(0).unwrap();
    open.finish().unwrap();
    assert_eq!(what_is_in(&file), What::Whole(OLD));
    assert_eq!(play.read(id, Part::Data), Ok(content(OLD, 1000)));
    assert_eq!(play.read(id, Part::Resources), Ok(vec![]));

    play.write(id, Part::Resources, &content(NEW_SECOND, 700))
        .unwrap();
    play.write(id, Part::Data, &content(NEW, 300)).unwrap();
    assert_eq!(what_is_in(&file), What::Whole(NEW));
    assert_eq!(fs::read(fork(&file)).unwrap(), content(NEW_SECOND, 700));
    // The old version has both.
    assert_eq!(play.kept_numbers(), [OLD]);
    let [_, kept] = play.both();
    let (old, _) = kept
        .iter()
        .find(|(_, what)| **what == What::Whole(OLD))
        .unwrap();
    let old = fork(&play.shared().join(old));
    assert_eq!(fs::read(old).unwrap(), content(OLD_SECOND, 5000));
}

#[test]
fn a_file_without_resources_gets_some() {
    let mut play = Play::new(plain);
    let id = play.id("Bare");
    play.write(id, Part::Resources, &content(NEW_SECOND, 5000))
        .unwrap();
    let file = play.shared().join("Bare");
    assert_eq!(what_is_in(&file), What::Whole(OTHER));
    assert_eq!(fs::read(fork(&file)).unwrap(), content(NEW_SECOND, 5000));
    assert_eq!(files(&play.shared()).len(), 3, "{:?}", play.both());
}

/// The guest decides what is in it, so nobody may start it by accident.
#[test]
fn what_the_guest_writes_does_not_start() {
    let mut play = Play::new(|shared| {
        plain(shared);
        set_mode(&shared.join("Plain"), 0o755);
    });
    let id = play.id("Plain");
    play.write(id, Part::Data, &content(NEW, 300)).unwrap();
    let mode = fs::metadata(play.shared().join("Plain")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0o644);
}

/// The guest goes on with the resources, after the owner has put another file there.
#[test]
fn resources_after_a_conflict_have_their_data() {
    let mut play = Play::new(plain);
    let file = play.shared().join("Plain");
    let id = play.id("Plain");
    let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW, 600)).unwrap();
    open.flush().unwrap();
    let new = play.path.join("new");
    fs::write(&new, content(OTHER + 1, 90)).unwrap();
    fs::rename(new, &file).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW_SECOND, 700)).unwrap();
    open.finish().unwrap();
    assert_eq!(what_is_in(&file), What::Whole(OTHER + 1));
    let guests = play.shared().join("Plain (from One)");
    assert_eq!(what_is_in(&guests), What::Whole(OLD));
    assert_eq!(fs::read(fork(&guests)).unwrap(), content(NEW_SECOND, 700));
}

/// Only the process has the file, and the folder beside the machine can be on another disk.
#[test]
fn a_copy_beside_the_machine_has_both_parts() {
    let play = Play::new(plain);
    let path = play.shared().join("Plain");
    let spare = play.path.join("spare");
    fs::create_dir(&spare).unwrap();
    let open = |path: &Path| Dir::open_ambient_dir(path, cap_std::ambient_authority()).unwrap();
    let place = || (open(&play.shared()), OsString::from("Plain"));
    let file = File::open(&path).unwrap();
    let guests = Guests::of(&Metadata::from_file(&file).unwrap()).unwrap();
    let held = HeldVersion {
        version: Passing {
            file,
            place: place(),
            draft: place(),
            guests,
            has_left: true,
            host: "Plain".into(),
            part: Part::Data,
            is_returning: true,
        },
        number: 1,
        copy: None,
    };
    fs::remove_file(&path).unwrap();
    assert!(held.version.is_homeless());
    assert_eq!(held.copy_to(&open(&spare)), Ok("1 Plain".into()));
    let copy = spare.join("1 Plain");
    assert_eq!(what_is_in(&copy), What::Whole(OLD));
    assert_eq!(fs::read(fork(&copy)).unwrap(), content(OLD_SECOND, 5000));
    assert_eq!(fs::read_dir(&spare).unwrap().count(), 1);
}
