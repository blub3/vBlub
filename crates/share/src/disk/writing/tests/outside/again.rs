//! The way back of the owner's version, once more from outside

use super::*;

const EDITED: u32 = 30;
const MOST: usize = 60;

fn has(play: &Play, number: u32) -> bool {
    let [place, kept] = play.both();
    let mut all = place.values().chain(kept.values());
    all.any(|what| *what == What::Whole(number))
}

/// The guest saves both parts of a file.
fn save_both(play: &mut Play) -> [Box<dyn OpenPart>; 2] {
    let id = play.id("Letters/Text.txt");
    let mut parts =
        [Part::Data, Part::Resources].map(|part| play.folder.open_to_write(id, part).unwrap());
    for (part, number) in parts.iter_mut().zip([NEW, NEW + 1]) {
        part.set_len(0).unwrap();
        part.write_at(0, &content(number, 600)).unwrap();
    }
    parts
}

/// `rm -r` also removes the folders that are empty then. The disk has all the room that
/// anybody wants, so the version of the owner must be on it soon.
#[test]
fn cleaning_up_with_folders_leaves_a_way_back() {
    let mut lost = vec![];
    for later in 0..4 {
        for at in 0..MOST {
            let mut play = Play::new(sample);
            let [data, second] = save_both(&mut play);
            let kept = play.shared().join(KEPT);
            let has_listed = Arc::new(AtomicBool::new(false));
            let listed = has_listed.clone();
            let list = move || {
                listed.store(has_final_name(&kept), Ordering::Relaxed);
                trouble::owner_acts_again(later, Box::new(removes(kept, true)));
            };
            trouble::owner_acts(at, Box::new(list));
            let results = [data.finish(), second.finish()];
            let is_over = trouble::owner_waits();
            trouble::set(Trouble::Nothing);
            let start = Instant::now();
            // It tries again each 20 ms here.
            while !(has(&play, OLD) && has(&play, OLD_SECOND))
                && start.elapsed() < Duration::from_secs(1)
            {
                thread::sleep(Duration::from_millis(5));
            }
            let is_wanted = has_listed.load(Ordering::Relaxed) && results.iter().all(Result::is_ok);
            for old in [OLD, OLD_SECOND] {
                if !is_wanted && !has(&play, old) {
                    let notices = play.notices.lock().unwrap();
                    eprintln!(
                        "{old}, {at}+{later}: {results:?} {:?} {notices:?} writes: {}",
                        play.both(),
                        play.folder.may_write()
                    );
                    lost.push((at, later, old));
                }
            }
            if is_over {
                break;
            }
        }
    }
    assert_eq!(lost, []);
}

/// As soon as the guest's version is in its place, a program of the owner opens it and
/// writes into it. Then the command fails, and the disk is full.
#[test]
fn what_the_owner_wrote_into_the_new_version_is_not_emptied() {
    let mut lost = vec![];
    for at in 0..MOST {
        let mut play = Play::new(sample);
        let [data, second] = save_both(&mut play);
        let shared = play.shared();
        let has_written = Arc::new(AtomicBool::new(false));
        let wrote = has_written.clone();
        let act = move || {
            removes(shared.join(KEPT), false)();
            let text = shared.join("Letters/Text.txt");
            if text.exists() && what_is_in(&text) == What::Whole(NEW) {
                write_into(&text, &content(EDITED, 600));
                wrote.store(true, Ordering::Relaxed);
            }
            trouble::set(Trouble::FullFrom(0));
        };
        trouble::owner_acts(at, Box::new(act));
        let results = [data.finish(), second.finish()];
        let is_over = trouble::owner_waits();
        trouble::set(Trouble::Nothing);
        wait_for_the_homeless(&play);
        if has_written.load(Ordering::Relaxed) && !has(&play, EDITED) {
            let notices = play.notices.lock().unwrap();
            eprintln!("{at}: {results:?} {:?} {notices:?}", play.both());
            lost.push(at);
        }
        if is_over {
            break;
        }
    }
    assert_eq!(lost, []);
}

/// The same, but there is room. The guest hears that it could not save, and goes on
/// writing. That does not come into what is the owner's file now.
#[test]
fn the_guest_does_not_write_on_in_what_the_owner_changed() {
    let mut count = 0;
    for at in 0..MOST {
        let mut play = Play::new(sample);
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
        open.set_len(0).unwrap();
        open.write_at(0, &content(NEW, 600)).unwrap();
        let shared = play.shared();
        let has_written = Arc::new(AtomicBool::new(false));
        let wrote = has_written.clone();
        let act = move || {
            let text = shared.join("Letters/Text.txt");
            if what_is_in(&text) == What::Whole(NEW) {
                removes(shared.join(KEPT), false)();
                write_into(&text, &content(EDITED, 600));
                wrote.store(true, Ordering::Relaxed);
                trouble::set(Trouble::FullAfter(0));
            }
        };
        trouble::owner_acts(at, Box::new(act));
        let result = open.flush();
        let is_over = trouble::owner_waits();
        trouble::set(Trouble::Nothing);
        if has_written.load(Ordering::Relaxed) && result.is_err() {
            count += 1;
            let _ = open.write_at(0, &content(NEW + 5, 700));
            let _ = open.set_len(100);
            let _ = open.flush();
            drop(open);
            wait_for_the_homeless(&play);
            assert!(has(&play, EDITED), "{at}: {:?}", play.both());
            assert!(has(&play, OLD), "{at}: {:?}", play.both());
        }
        if is_over {
            break;
        }
    }
    assert!(count > 0);
}

/// Something else than a full disk is in the way. The notice says so, and the version
/// comes back when that is gone.
#[test]
fn without_a_place_for_old_versions_it_waits_too() {
    let mut count = 0;
    for at in 0..MOST {
        let mut play = Play::new(sample);
        let [data, second] = save_both(&mut play);
        let kept = play.shared().join(KEPT);
        let act = {
            let kept = kept.clone();
            move || {
                removes(kept.clone(), true)();
                let _ = fs::write(kept, "in the way");
            }
        };
        trouble::owner_acts(at, Box::new(act));
        let results = [data.finish(), second.finish()];
        let is_over = trouble::owner_waits();
        trouble::set(Trouble::Nothing);
        if !play.folder.may_write() {
            count += 1;
            assert!(results.iter().any(Result::is_err));
            let notices = play.notices.lock().unwrap().clone();
            let is_said =
                |notice: &Notice| matches!(notice, Notice::Homeless { is_full, .. } if !is_full);
            assert!(notices.iter().any(is_said), "{notices:?}");
            fs::remove_file(&kept).unwrap();
            wait_for_the_homeless(&play);
        }
        if kept.is_file() {
            fs::remove_file(&kept).unwrap();
        }
        for old in [OLD, OLD_SECOND] {
            assert!(has(&play, old), "{at}: {results:?} {:?}", play.both());
        }
        if is_over {
            break;
        }
    }
    assert!(count > 0);
}

/// The owner saves a new version in the way of most programs, by a rename, after the
/// guest's came to the place. If the command then fails, for any reason, the owner's last
/// version stays in its place, or somebody tells them where it is.
#[test]
fn a_failed_command_does_not_take_back_what_the_owner_saved() {
    let mut is_good = true;
    for cleans in [false, true] {
        let (mut gone, mut hidden) = (vec![], vec![]);
        for later in 0..12 {
            for at in 0..MOST {
                let mut play = Play::new(sample);
                let [data, second] = save_both(&mut play);
                let shared = play.shared();
                let has_saved = Arc::new(AtomicBool::new(false));
                let saved = has_saved.clone();
                let act = move || {
                    if cleans {
                        removes(shared.join(KEPT), false)();
                    }
                    let text = shared.join("Letters/Text.txt");
                    let save = move || {
                        if text.exists() && what_is_in(&text) == What::Whole(NEW) {
                            let new = text.with_file_name("new");
                            fs::write(&new, content(EDITED, 700)).unwrap();
                            fs::rename(new, text).unwrap();
                            saved.store(true, Ordering::Relaxed);
                        }
                        if !cleans {
                            trouble::set(Trouble::FullAfter(later));
                        }
                    };
                    match cleans {
                        true => {
                            trouble::set(Trouble::FullAfter(0));
                            trouble::owner_acts_again(later, Box::new(save));
                        }
                        false => save(),
                    }
                };
                trouble::owner_acts(at, Box::new(act));
                let results = [data.finish(), second.finish()];
                let is_over = trouble::owner_waits();
                trouble::set(Trouble::Nothing);
                wait_for_the_homeless(&play);
                let place = &play.both()[0];
                let is_there = place.values().any(|what| *what == What::Whole(EDITED));
                let notices = play.notices.lock().unwrap().clone();
                if has_saved.load(Ordering::Relaxed) && !is_there && notices.is_empty() {
                    let is_lost = !has(&play, EDITED);
                    let list = if is_lost { &mut gone } else { &mut hidden };
                    if list.len() < 3 {
                        eprintln!(
                            "cleans {cleans} {at}+{later}: {results:?} {:?}",
                            play.both()
                        );
                    }
                    list.push((at, later));
                }
                if is_over {
                    break;
                }
            }
        }
        eprintln!("cleans {cleans}: gone {gone:?}, hidden {hidden:?}");
        is_good &= gone.is_empty() && hidden.is_empty();
    }
    assert!(is_good);
}

/// The owner's version waits for room, and there is some, but not enough. A program of the
/// owner that needs only a little of it must get that. (In the program it tries each 2 s.)
#[test]
#[cfg(target_os = "linux")]
fn waiting_for_room_does_not_fill_the_disk() {
    const NAME: &str =
        "disk::writing::tests::outside::again::waiting_for_room_does_not_fill_the_disk";
    if env::var_os(SMALL_DISK).is_none() {
        let mut trial = process::Command::new("unshare");
        let can = trial.args(["-Urm", "true"]).output();
        if !can.is_ok_and(|output| output.status.success()) {
            println!("not tried: this computer lets nobody mount");
            return;
        }
        let output = process::Command::new("unshare")
            .arg("-Urm")
            .arg(env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--include-ignored"])
            .env(SMALL_DISK, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}{error}");
        assert!(text.contains("it was held"), "{text}{error}");
        return;
    }
    const MB: usize = 1 << 20;
    let limits = Limits { free: 0, ..LIMITS };
    for at in 0..MOST {
        let mut play = Play::with(limits, |shared| {
            let mut command = process::Command::new("mount");
            command.args(["-t", "tmpfs", "-o", "size=64M", "none"]);
            assert!(command.arg(shared).status().unwrap().success());
            fs::write(shared.join("Text"), content(OLD, 30 * MB)).unwrap();
        });
        let shared = play.shared();
        let id = play.id("Text");
        let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
        open.set_len(0).unwrap();
        open.write_at(0, &content(NEW, MB)).unwrap();
        let (kept, filler) = (shared.join(KEPT), shared.join("Filler"));
        let act = {
            let filler = filler.clone();
            move || {
                removes(kept, false)();
                let mut file = File::create(filler).unwrap();
                while file.write_all(&[1; 4096]).is_ok() {}
            }
        };
        trouble::owner_acts(at, Box::new(act));
        let _ = open.flush();
        let is_over = trouble::owner_waits();
        trouble::set(Trouble::Nothing);
        let is_held = !play.folder.may_write();
        let (mut failed, mut saved, mut least) = (0, 0, u64::MAX);
        if is_held {
            // The owner makes 20 MB free, and the version needs 30.
            let file = File::options().write(true).open(&filler).unwrap();
            file.set_len(file.metadata().unwrap().len() - 20 * MB as u64)
                .unwrap();
            drop(file);
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                let system = rustix::fs::statvfs(&shared).unwrap();
                least = least.min(system.f_bavail * system.f_frsize);
                match fs::write(shared.join("Notes"), vec![1; 100_000]) {
                    Ok(()) => saved += 1,
                    Err(_) => failed += 1,
                }
                let _ = fs::remove_file(shared.join("Notes"));
                thread::sleep(Duration::from_millis(1));
            }
            println!("it was held: least free {least}, notes saved {saved}, failed {failed}");
            fs::remove_file(&filler).unwrap();
            wait_for_the_homeless(&play);
            assert_eq!(what_is_in(&shared.join("Text")), What::Whole(OLD));
        }
        let mut command = process::Command::new("umount");
        assert!(command.arg("-l").arg(&shared).status().unwrap().success());
        assert_eq!(failed, 0, "a program of the owner could not save");
        if is_held || is_over {
            return;
        }
    }
}

/// Two machines save the same files at the same time. For each one, the other is the owner.
/// So what the owner had, and what each one saved last, is always somewhere.
#[test]
fn two_machines_in_one_folder_lose_nothing() {
    const FILES: usize = 4;
    const SAVES: u32 = 150;
    for names in [["One", "Two"], ["One", "One"]] {
        let play = Play::new(|shared| {
            for file in 0..FILES {
                fs::write(shared.join(format!("T{file}")), content(OLD, 500 + file)).unwrap();
            }
        });
        let shared = play.shared();
        // Two processes have two numbers, and here is only one, so they start one by one.
        let (turn, together) = (Mutex::new(()), std::sync::Barrier::new(2));
        let work = |machine: usize| {
            trouble::be_quick();
            trouble::wait_for(Duration::ZERO);
            let start = turn.lock().unwrap();
            let mut folder = DiskFolder::open(&shared, &[]).unwrap();
            let notice = Box::new(|_| ());
            let allowed = folder
                .disk()
                .allow_writing(names[machine], LIMITS, None, notice);
            allowed.unwrap();
            drop(start);
            let mut last = [None; FILES];
            let (mut good, mut bad) = (0, BTreeMap::new());
            for save in 0..SAVES {
                together.wait();
                let file = save as usize % FILES;
                let number = 1000 * (machine as u32 + 1) + save;
                let mut write = || {
                    let id = folder.look_up(ROOT, format!("T{file}").as_bytes())?;
                    let mut open = folder.open_to_write(id, Part::Data)?;
                    open.set_len(0)?;
                    open.write_at(0, &content(number, 700))?;
                    open.finish()
                };
                match write() {
                    Ok(()) => {
                        last[file] = Some(number);
                        good += 1;
                    }
                    Err(error) => *bad.entry(format!("{error:?}")).or_insert(0) += 1,
                }
            }
            println!("{names:?} {machine}: {good} saves, {bad:?}");
            last
        };
        let lasts = thread::scope(|scope| {
            let all = [0, 1].map(|machine| {
                let work = &work;
                scope.spawn(move || work(machine))
            });
            all.map(|one| one.join().unwrap())
        });
        let [place, kept] = play.both();
        let all: Vec<_> = place.values().chain(kept.values()).collect();
        let olds = all
            .iter()
            .filter(|what| ***what == What::Whole(OLD))
            .count();
        assert_eq!(olds, FILES, "{names:?}");
        for number in lasts.into_iter().flatten().flatten() {
            assert!(all.contains(&&What::Whole(number)), "{names:?}: {number}");
        }
    }
}
