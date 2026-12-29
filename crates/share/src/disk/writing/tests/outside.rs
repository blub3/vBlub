//! What comes between the two steps in which the owner's old version gets its name

use super::*;

/// Removes what it has listed, as `rm -r` does: the files by their names, and then each
/// folder if it is empty.
fn removes(folder: PathBuf, with_folders: bool) -> impl FnOnce() {
    let mut folders = vec![folder];
    let mut files = vec![];
    let mut at = 0;
    while let Some(folder) = folders.get(at).cloned() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let is_folder = entry.file_type().unwrap().is_dir();
            if is_folder { &mut folders } else { &mut files }.push(entry.path());
        }
        at += 1;
    }
    move || {
        for file in files {
            let _ = fs::remove_file(file);
        }
        for folder in folders.iter().rev().filter(|_| with_folders) {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// The cleaning up begins while the guest writes, and ends before each of the calls with
/// which it saves. `then` comes right after that. Says where the owner's file was lost.
fn clean_up(part: Part, with_folders: bool, then: Trouble) -> Vec<usize> {
    let mut lost = vec![];
    for at in 0.. {
        let mut play = Play::new(sample);
        let old = match part {
            Part::Data => OLD,
            Part::Resources => OLD_SECOND,
        };
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, part).unwrap();
        open.set_len(0).unwrap();
        open.write_at(0, &content(NEW, 600)).unwrap();
        let removes = removes(play.shared().join(KEPT), with_folders);
        let act = move || {
            removes();
            if then != Trouble::Nothing {
                trouble::set(then);
            }
        };
        trouble::owner_acts(at, Box::new(act));
        let result = open.flush();
        let is_over = trouble::owner_waits();
        trouble::set(Trouble::Nothing);
        let [place, kept] = play.both();
        let mut all = place.values().chain(kept.values());
        if !all.any(|what| *what == What::Whole(old)) {
            eprintln!("{part:?} before call {at}: {result:?}, {place:?}, {kept:?}");
            lost.push(at);
        }
        if is_over {
            return lost;
        }
    }
    lost
}

#[test]
fn cleaning_up_files_never_takes_the_version_of_the_owner() {
    for part in [Part::Data, Part::Resources] {
        assert_eq!(clean_up(part, false, Trouble::Nothing), []);
    }
}

#[test]
fn cleaning_up_with_folders_never_takes_the_version_of_the_owner() {
    for part in [Part::Data, Part::Resources] {
        assert_eq!(clean_up(part, true, Trouble::Nothing), []);
    }
}

#[test]
fn cleaning_up_a_full_disk_never_takes_the_version_of_the_owner() {
    for most in 0..6 {
        let lost = clean_up(Part::Data, false, Trouble::FullAfter(most));
        assert_eq!(lost, [], "full after {most} more calls");
    }
}

/// A step fails, so everything goes back, and the owner's version passes the place of the
/// draft once more. Somebody who has listed that name before removes it just then.
#[test]
fn cleaning_up_never_takes_what_goes_back() {
    let mut lost = vec![];
    for most in 0..20 {
        for at in most..40 {
            let mut play = Play::new(sample);
            let id = play.id("Letters/Text.txt");
            let mut parts = [Part::Data, Part::Resources]
                .map(|part| play.folder.open_to_write(id, part).unwrap());
            for (part, number) in parts.iter_mut().zip([NEW, NEW + 1]) {
                part.set_len(0).unwrap();
                part.write_at(0, &content(number, 600)).unwrap();
            }
            let removes = removes(play.shared().join(KEPT), false);
            trouble::owner_acts(at, Box::new(removes));
            trouble::set(Trouble::FullAfter(most));
            let [data, second] = parts;
            let results = [data.finish(), second.finish()];
            let is_over = trouble::owner_waits();
            trouble::set(Trouble::Nothing);
            let [place, kept] = play.both();
            for old in [OLD, OLD_SECOND] {
                let mut all = place.values().chain(kept.values());
                if !all.any(|what| *what == What::Whole(old)) {
                    eprintln!("{old}, full at {most}, clean at {at}: {results:?} {place:?}");
                    lost.push((most, at));
                }
            }
            if is_over {
                break;
            }
        }
    }
    assert_eq!(lost, []);
}

/// Whether an old version among the kept files has its name for good. Whoever removes it
/// by that one wants to.
fn has_final_name(kept: &Path) -> bool {
    files(kept).into_iter().any(|(path, what)| {
        let is_old = [OLD, OLD_SECOND].map(What::Whole).contains(&what);
        is_old && !path.to_string_lossy().contains("(from One")
    })
}

/// Waits until the owner's version that only the process has is back.
fn wait_for_the_homeless(play: &Play) {
    let start = Instant::now();
    let count = |wanted: fn(&Notice) -> bool| {
        let notices = play.notices.lock().unwrap();
        notices.iter().filter(|notice| wanted(notice)).count()
    };
    let homeless = |notice: &Notice| matches!(notice, Notice::Homeless { .. });
    let back = |notice: &Notice| matches!(notice, Notice::CameBack { .. });
    while count(homeless) > count(back) {
        assert!(start.elapsed() < Duration::from_secs(60));
        thread::sleep(Duration::from_millis(1));
    }
}

/// The worst case: somebody lists the kept files at any moment while the guest saves, and
/// removes them a little later, and from any moment on the disk is full. The version of
/// the owner then goes back to its place. If there is no room for that either, the guest
/// can only read, and it comes later.
#[test]
fn cleaning_up_a_full_disk_at_any_moment_takes_nothing() {
    const MOST: usize = 60;
    let (mut held, mut lost) = (0, vec![]);
    for later in 0..4 {
        for full in 0..25 {
            let mut is_over = false;
            for at in 0..MOST {
                let mut play = Play::new(sample);
                let id = play.id("Letters/Text.txt");
                let mut parts = [Part::Data, Part::Resources]
                    .map(|part| play.folder.open_to_write(id, part).unwrap());
                for (part, number) in parts.iter_mut().zip([NEW, NEW + 1]) {
                    part.set_len(0).unwrap();
                    part.write_at(0, &content(number, 600)).unwrap();
                }
                let kept = play.shared().join(KEPT);
                let has_listed = Arc::new(AtomicBool::new(false));
                let listed = has_listed.clone();
                let list = move || {
                    listed.store(has_final_name(&kept), Ordering::Relaxed);
                    trouble::owner_acts_again(later, Box::new(removes(kept, false)));
                };
                trouble::owner_acts(at, Box::new(list));
                trouble::set(Trouble::FullFrom(full));
                let [data, second] = parts;
                let results = [data.finish(), second.finish()];
                is_over = trouble::owner_waits();
                trouble::set(Trouble::Nothing);
                let is_held = play.notices.lock().unwrap().iter().any(|notice| {
                    let file = OsString::from("Text.txt");
                    *notice
                        == Notice::Homeless {
                            file,
                            is_full: true,
                        }
                });
                assert_eq!(play.folder.may_write(), !is_held);
                assert!(!is_held || results.iter().any(Result::is_err));
                held += usize::from(is_held);
                wait_for_the_homeless(&play);
                let [place, kept] = play.both();
                // The third call writes the head of the resources. If it fails, the data
                // come alone when the guest closes the file, and that works.
                let is_saved = full < 3 || results.iter().all(Result::is_ok);
                let is_wanted = has_listed.load(Ordering::Relaxed) && is_saved;
                for old in [OLD, OLD_SECOND] {
                    let mut all = place.values().chain(kept.values());
                    if !is_wanted && !all.any(|what| *what == What::Whole(old)) {
                        eprintln!("{old}, full {full}, {at}+{later}: {results:?} {place:?}");
                        lost.push((full, at, later));
                    }
                }
                // What the guest heard to have failed is in no place.
                if is_held {
                    assert_eq!(place[Path::new("Letters/Text.txt")], What::Whole(OLD));
                }
                if is_over {
                    break;
                }
            }
            assert!(is_over, "it takes more calls");
        }
    }
    assert_eq!(lost, []);
    println!("{held} times only the process had it");
    assert!(held > 0);
}

#[cfg(target_os = "linux")]
const SMALL_DISK: &str = "VBLUB_SHARE_SMALL_DISK";

/// The same with a real disk that is really full. Only a process with a world of its own
/// can mount one, so this test starts itself there.
#[test]
#[cfg(target_os = "linux")]
fn a_disk_that_is_really_full_takes_nothing_either() {
    if env::var_os(SMALL_DISK).is_none() {
        let mut trial = process::Command::new("unshare");
        let can = trial.args(["-Urm", "true"]).output();
        if !can.is_ok_and(|output| output.status.success()) {
            println!("not tried: this computer lets nobody mount");
            return;
        }
        let name = "disk::writing::tests::outside::a_disk_that_is_really_full_takes_nothing_either";
        let output = process::Command::new("unshare")
            .arg("-Urm")
            .arg(env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(SMALL_DISK, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}{error}");
        assert!(text.contains("it was full"), "{text}{error}");
        return;
    }
    let limits = Limits { free: 0, ..LIMITS };
    // The guest's version is longer than the owner's, or shorter.
    for (old, new) in [(200_000, 300_000), (300_000, 100_000)] {
        let (mut back, mut held) = (0, 0);
        for at in 0.. {
            let mut play = Play::with(limits, |shared| {
                let mut command = process::Command::new("mount");
                command.args(["-t", "tmpfs", "-o", "size=1M", "none"]);
                assert!(command.arg(shared).status().unwrap().success());
                fs::write(shared.join("Text"), content(OLD, old)).unwrap();
            });
            let shared = play.shared();
            let id = play.id("Text");
            let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
            open.set_len(0).unwrap();
            open.write_at(0, &content(NEW, new)).unwrap();
            let (kept, filler) = (shared.join(KEPT), shared.join("Filler"));
            let has_listed = Arc::new(AtomicBool::new(false));
            let list = {
                let (filler, listed) = (filler.clone(), has_listed.clone());
                move || {
                    listed.store(has_final_name(&kept), Ordering::Relaxed);
                    let removes = removes(kept, false);
                    let act = move || {
                        removes();
                        let mut file = File::create(filler).unwrap();
                        while file.write_all(&[1; 4096]).is_ok() {}
                    };
                    trouble::owner_acts_again(0, Box::new(act));
                }
            };
            trouble::owner_acts(at, Box::new(list));
            let result = open.flush();
            let is_over = trouble::owner_waits();
            trouble::set(Trouble::Nothing);
            let text = shared.join("Text");
            let is_there = |play: &Play| {
                let [place, kept] = play.both();
                let mut all = place.values().chain(kept.values());
                all.any(|what| *what == What::Whole(OLD))
            };
            if !play.folder.may_write() {
                held += 1;
                assert!(result.is_err() && !text.exists());
                fs::remove_file(&filler).unwrap();
                wait_for_the_homeless(&play);
                assert_eq!(what_is_in(&text), What::Whole(OLD));
            }
            let is_wanted = has_listed.load(Ordering::Relaxed) && result.is_ok();
            assert!(
                is_wanted || is_there(&play),
                "{at}: {result:?}, {:?}",
                play.both()
            );
            if result.is_err() && what_is_in(&text) == What::Whole(OLD) {
                back += 1;
                // The draft may have given its room away, so it must not come later.
                let _ = fs::remove_file(&filler);
                let _ = open.flush();
                drop(open);
                assert!(is_there(&play), "{at}: {:?}", play.both());
                let now = what_is_in(&text);
                assert!([OLD, NEW].map(What::Whole).contains(&now), "{at}: {now:?}");
            }
            let mut command = process::Command::new("umount");
            assert!(
                command
                    .args(["-l"])
                    .arg(&shared)
                    .status()
                    .unwrap()
                    .success()
            );
            if is_over {
                break;
            }
        }
        println!("it was full: {back} times back, {held} times held");
        assert_eq!(held > 0, old > new);
        assert!(back > 0);
    }
}

mod again;

/// Nothing can be made or removed in the shared folder, or it is so again.
fn forbid(shared: &Path, is_forbidden: bool) {
    let mode = if is_forbidden { 0o500 } else { 0o755 };
    let mut folders = vec![shared.to_path_buf()];
    while let Some(folder) = folders.pop() {
        set_mode(&folder, mode);
        let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
        let inner = entries.filter(|entry| entry.file_type().unwrap().is_dir());
        folders.extend(inner.map(|entry| entry.path()));
    }
}

/// While the guest saves, somebody removes the old versions and forbids everything in the
/// shared folder, so there is no way back for the owner's. Returns the plays in which only
/// the process has them.
fn without_a_way_back(spare: Option<&str>, takes: bool) -> Vec<Play> {
    let mut plays = vec![];
    for at in 0.. {
        let mut play = Play::new(sample);
        if let Some(spare) = spare {
            let spare = play.path.join(spare);
            fs::create_dir(&spare).unwrap();
            (play.folder, play.notices) = open(&play.shared(), LIMITS, Some(&spare));
            if !takes {
                set_mode(&spare, 0o500);
            }
        }
        let id = play.id("Letters/Text.txt");
        let mut file = play.folder.open_to_write(id, Part::Data).unwrap();
        file.set_len(0).unwrap();
        file.write_at(0, &content(NEW, 600)).unwrap();
        let shared = play.shared();
        let act = move || {
            removes(shared.join(KEPT), false)();
            forbid(&shared, true);
        };
        trouble::owner_acts(at, Box::new(act));
        let _ = file.finish();
        let is_over = trouble::owner_waits();
        let notices = play.notices.lock().unwrap().clone();
        if notices
            .iter()
            .any(|it| matches!(it, Notice::Homeless { .. }))
        {
            plays.push(play);
        } else {
            forbid(&play.shared(), false);
        }
        if is_over {
            break;
        }
    }
    assert!(!plays.is_empty());
    plays
}

/// Somebody moves the old versions into the trash while the guest saves, and the disk is
/// full. The owner's version cannot be written once more, but it is not lost either. So
/// nobody may believe for ever that only the process has it.
#[test]
fn a_version_that_was_moved_away_is_not_held() {
    let is_returning = |one: &Notice| matches!(one, Notice::Returning { .. });
    let is_returned = |one: &Notice| matches!(one, Notice::Returned { .. });
    let is_homeless = |one: &Notice| matches!(one, Notice::Homeless { .. });
    let (mut failed, mut held) = (0, vec![]);
    for full in 0..6 {
        for at in 0.. {
            let mut play = Play::new(sample);
            let id = play.id("Letters/Text.txt");
            let mut file = play.folder.open_to_write(id, Part::Data).unwrap();
            file.set_len(0).unwrap();
            file.write_at(0, &content(NEW, 600)).unwrap();
            let (kept, trash) = (play.shared().join(KEPT), play.path.join("trash"));
            let (from, to) = (kept.clone(), trash.clone());
            let act = move || {
                fs::create_dir(&to).unwrap();
                for (number, file) in files(&from).into_keys().enumerate() {
                    fs::rename(from.join(file), to.join(number.to_string())).unwrap();
                }
                trouble::set(Trouble::FullFrom(full));
            };
            trouble::owner_acts(at, Box::new(act));
            let result = file.finish();
            let is_over = trouble::owner_waits();
            trouble::set(Trouble::Nothing);
            let notices = play.notices.lock().unwrap().clone();
            let count =
                |wanted: fn(&Notice) -> bool| notices.iter().filter(|it| wanted(it)).count();
            assert_eq!(count(is_homeless), 0);
            failed += usize::from(count(is_returning) > 0 && result.is_err());
            let names = play.folder.writing_end().only_here();
            if count(is_returning) != count(is_returned) || !names.is_empty() {
                held.push((full, at));
            }
            let [place, kept] = play.both();
            let trash = if is_over {
                BTreeMap::new()
            } else {
                files(&trash)
            };
            let mut all = place.values().chain(kept.values()).chain(trash.values());
            assert!(all.any(|what| *what == What::Whole(OLD)), "{full}, {at}");
            if is_over {
                break;
            }
        }
    }
    assert_eq!(held, []);
    assert!(failed > 0);
}

/// Both parts of a file have one name, and a copy in the spare folder is safe.
#[test]
fn the_only_copies_are_counted() {
    let copies = OnlyCopies::default();
    let file = || OsString::from("a");
    let copy = || OsString::from("1 a");
    let came_back = |copy| Notice::CameBack { file: file(), copy };
    let is_full = true;
    for (notice, is_here) in [
        (came_back(None), false),
        (Notice::Returning { file: file() }, true),
        (Notice::Returning { file: file() }, true),
        (Notice::Returned { file: file() }, true),
        (
            Notice::Homeless {
                file: file(),
                is_full,
            },
            true,
        ),
        (
            Notice::Copied {
                file: file(),
                copy: copy(),
            },
            false,
        ),
        (Notice::Returning { file: file() }, true),
        (came_back(Some(copy())), true),
        (came_back(None), false),
    ] {
        copies.follow(&notice);
        assert_eq!(!copies.names().is_empty(), is_here, "{notice:?}");
    }
}

/// Nobody may end the process without having asked, and it tries once more for that.
#[test]
fn whoever_asks_hears_what_only_the_process_has() {
    for play in without_a_way_back(None, true) {
        let end = play.folder.writing_end();
        assert_eq!(end.only_here(), ["Text.txt"]);
        assert_eq!(end.only_here(), ["Text.txt"]);
        forbid(&play.shared(), false);
        assert_eq!(end.only_here(), Vec::<OsString>::new());
        let [place, _] = play.both();
        assert_eq!(place[Path::new("Letters/Text.txt")], What::Whole(OLD));
    }
}

/// A copy that is safe beside the machine is enough to let the process go, and it goes away
/// itself once the version is back.
#[test]
fn a_version_without_a_way_back_goes_to_the_spare_folder() {
    let file = || OsString::from("Text.txt");
    let copy = || OsString::from("1 Text.txt");
    for play in without_a_way_back(Some("spare"), true) {
        let end = play.folder.writing_end();
        assert_eq!(end.only_here(), Vec::<OsString>::new());
        let spare = play.path.join("spare");
        let expected = BTreeMap::from([(copy().into(), What::Whole(OLD))]);
        assert_eq!(files(&spare), expected);
        let copied = Notice::Copied {
            file: file(),
            copy: copy(),
        };
        assert!(play.notices.lock().unwrap().contains(&copied));
        forbid(&play.shared(), false);
        wait_for_the_homeless(&play);
        assert_eq!(files(&spare), BTreeMap::new());
        let [place, _] = play.both();
        assert_eq!(place[Path::new("Letters/Text.txt")], What::Whole(OLD));
    }
}

/// If nothing can be written there, it does not count as safe, and nothing half stays there.
#[test]
fn a_spare_folder_that_takes_nothing_is_no_way_out() {
    for play in without_a_way_back(Some("spare"), false) {
        let end = play.folder.writing_end();
        assert_eq!(end.only_here(), ["Text.txt"]);
        forbid(&play.shared(), false);
        assert_eq!(end.only_here(), Vec::<OsString>::new());
    }
}

/// Linux allows names that are no text, such as those of old archives (Latin-1). What the
/// spare folder has then, and what the process says about it. The manager reads that folder.
#[test]
#[cfg(target_os = "linux")]
fn a_name_that_is_no_text_goes_to_the_spare_folder_as_it_is() {
    use std::os::unix::ffi::OsStringExt;
    let name = OsString::from_vec(b"Br\xfccke.txt".to_vec());
    let mut held = 0;
    for at in 0..60 {
        let named = name.clone();
        let mut play = Play::new(move |shared| {
            fs::write(shared.join(named), content(OLD, 500)).unwrap();
        });
        let spare = play.path.join("spare");
        fs::create_dir(&spare).unwrap();
        (play.folder, play.notices) = open(&play.shared(), LIMITS, Some(&spare));
        // The guest finds it in the list, with a name that only it has.
        let all = play.folder.list(ROOT).unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
        let mut file = play.folder.open_to_write(all[0].id, Part::Data).unwrap();
        file.set_len(0).unwrap();
        file.write_at(0, &content(NEW, 600)).unwrap();
        let shared = play.shared();
        let act = move || {
            removes(shared.join(KEPT), false)();
            forbid(&shared, true);
        };
        trouble::owner_acts(at, Box::new(act));
        let _ = file.finish();
        let is_over = trouble::owner_waits();
        if !play.folder.may_write() {
            held += 1;
            let only_here = play.folder.writing_end().only_here();
            let there: Vec<_> = files(&spare).into_keys().collect();
            println!("at {at}: only here {only_here:?}, in the spare folder {there:?}");
            assert_eq!(only_here, Vec::<OsString>::new());
            assert_eq!(there.len(), 1);
            assert!(there[0].to_str().is_none());
        }
        forbid(&play.shared(), false);
        if is_over {
            break;
        }
    }
    assert!(held > 0);
}
