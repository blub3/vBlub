//! What a machine needs from this computer, so that its process can give away
//! everything else before the guest starts

use crate::{
    Cable, Options,
    speakers::{Silence, Sound},
};
use std::{env, path::PathBuf};
use vblub_control::{
    Protection, Sandbox,
    advice::may_be_sandbox,
    files::{lock_file, new_file, number_file},
};
use vblub_sandbox::{Needs, Network};
use vblub_share::disk::untried_writing_on;

/// `problem`, with the way without the sandbox if that can help: a new version of a system
/// can need more than is known here.
pub fn explain(problem: String, is_locked_in: bool, can_be_sandbox: bool) -> String {
    if is_locked_in && can_be_sandbox {
        return may_be_sandbox(&problem);
    }
    problem
}

/// Why the guest cannot change its shared folder, if it should: nobody has tried it on this
/// system, or the sandbox cannot let it
pub fn no_writing(options: &Options) -> Option<String> {
    no_writing_on(env::consts::OS, options)
}

fn no_writing_on(system: &str, options: &Options) -> Option<String> {
    options.share_writer.as_ref()?;
    // Also without the sandbox
    if let Some(reason) = untried_writing_on(system) {
        return Some(reason.into());
    }
    let problem = options
        .sandbox
        .then(vblub_sandbox::can_change_below)?
        .err()?;
    Some(format!("the sandbox does not allow it: {problem}"))
}

fn needs(options: &Options) -> Needs {
    let path = |path: &String| PathBuf::from(path);
    let mut needs = Needs {
        // On Linux, another process has them.
        speakers: options.speakers && !cfg!(target_os = "linux"),
        graphics: options.gpu_rom.is_some(),
        ..Needs::default()
    };
    // For the texts of crashes
    needs.read.extend(env::current_exe().ok());
    needs.read.push(path(&options.firmware));
    let read = [&options.gpu_rom, &options.dvd, &options.restore];
    needs.read.extend(read.into_iter().flatten().map(path));
    for base in options.disk_bases.iter().chain(&options.second_disk_bases) {
        needs.read.push(path(base));
        needs.read.push(number_file(base).into());
    }
    let below = match no_writing(options) {
        None if options.share_writer.is_some() => &mut needs.change_below,
        _ => &mut needs.read_below,
    };
    below.extend(crate::good_share(options));
    for disk in [&options.disk, &options.second_disk].into_iter().flatten() {
        needs.change.push(path(disk));
        let number = options.number_of(disk);
        needs.replace.push(new_file(&number).into());
        needs.replace.push(number.into());
    }
    for file in [&options.nvram, &options.save_to].into_iter().flatten() {
        let files = [path(file), new_file(file).into(), lock_file(file).into()];
        needs.replace.extend(files);
    }
    needs.replace.extend(options.sound_file.as_ref().map(path));
    needs
        .create_in
        .extend(options.screen_folder.as_ref().map(path));
    needs.create_in.extend(options.spare.as_ref().map(path));
    if needs.graphics {
        needs.libraries = vblub_radeon_vulkan::libraries();
        needs.shaders = options.shader_cache.clone();
    }
    let listen = options.forwards.iter().map(|(here, _)| *here).collect();
    needs.network = match options.network {
        Cable::None | Cable::Isolated => Network::default(),
        Cable::Nat => Network {
            outside: true,
            listen,
            listen_to_others: options.open_to.is_some(),
            ..Network::default()
        },
        Cable::Host => Network {
            listen,
            reach: options.reach.iter().map(|(_, here)| *here).collect(),
            ..Network::default()
        },
        Cable::Between => Network {
            this_computer: true,
            ..Network::default()
        },
    };
    if let Some((folder, _)) = &options.meeting {
        needs.create_in.push(path(folder));
    }
    needs
}

/// What the user has to know, because the machine starts anyway
pub fn problem(is_wanted: bool, sandbox: &Sandbox) -> Option<String> {
    let is_missing = is_wanted && sandbox.protection == Protection::None;
    is_missing.then(|| {
        format!(
            "the machine is not locked in, so a guest that breaks out of it reaches your files: \
             {}",
            sandbox.reason.as_deref().unwrap_or("nobody knows why")
        )
    })
}

/// The way to the speakers that has to be there before the sandbox closes. None if there
/// is no such. Without the sandbox, it is the same, because opening the speakers of Linux
/// can take forever, and only the other process waits then.
pub fn sound(options: &Options) -> Option<Result<Sound, Silence>> {
    #[cfg(target_os = "linux")]
    if options.speakers {
        return Some(crate::player::start());
    }
    _ = options;
    None
}

/// Has to come before the first thread, and before anything that comes from the
/// guest or from a file is read.
pub fn confine(options: &Options) -> Sandbox {
    if !options.sandbox {
        return Sandbox {
            protection: Protection::None,
            reason: Some("it was switched off".into()),
        };
    }
    if let Some((folder, _)) = &options.meeting {
        // Only files can be created inside. `Between` says if this failed.
        _ = vblub_net::create_meeting_folder(folder.as_ref());
    }
    let (protection, reason) = match vblub_sandbox::enter(&needs(options)) {
        vblub_sandbox::Protection::Full => (Protection::Full, None),
        vblub_sandbox::Protection::Part(reason) => (Protection::Part, Some(reason)),
        vblub_sandbox::Protection::None(reason) => (Protection::None, Some(reason)),
    };
    Sandbox { protection, reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::path::Path;

    /// What a machine needs that shares `folder` and has its disk in `disk`
    #[cfg(unix)]
    fn needs_with(folder: &Path, disk: &Path) -> Needs {
        let [folder, disk] = [folder, disk].map(|path| path.to_str().unwrap().to_string());
        let arguments = ["--firmware", "rom", "--share", &folder, "--disk", &disk];
        let arguments = arguments.map(String::from).into_iter();
        needs(&crate::parse(arguments).unwrap())
    }

    #[test]
    fn writing_needs_a_system_where_it_was_tried() {
        for sandbox in [true, false] {
            let options = |more: &[&str]| {
                let arguments = ["--firmware", "rom", "--control", "--share", "folder"];
                let arguments = arguments.iter().chain(more).map(|text| text.to_string());
                let mut options = crate::parse(arguments).unwrap();
                options.sandbox = sandbox;
                options
            };
            let wants = options(&["--share-writable", "A Mac"]);
            for (system, name) in [
                ("macos", "macOS"),
                ("windows", "Windows"),
                ("freebsd", "this system"),
            ] {
                let reason = no_writing_on(system, &wants).unwrap();
                assert!(
                    reason.contains(&format!("not tried enough on {name} yet")),
                    "{reason}"
                );
                assert_eq!(no_writing_on(system, &options(&[])), None);
            }
            // There, only the sandbox can be in the way.
            let reason = no_writing_on("linux", &wants);
            let is_possible = !sandbox || vblub_sandbox::can_change_below().is_ok();
            assert_eq!(reason.is_none(), is_possible, "{reason:?}");
        }
        let is_linux = cfg!(target_os = "linux");
        assert_eq!(vblub_share::disk::untried_writing().is_none(), is_linux);
    }

    /// The sandbox opens a folder with all that is in it. So one that is refused must not
    /// get there, also not before anybody says no.
    #[test]
    #[cfg(unix)]
    fn a_shared_folder_is_checked_and_only_read() {
        use std::{fs, os::unix::fs::symlink, process};
        let around = env::temp_dir().join(format!("vblub-checked-{}", process::id()));
        fs::create_dir_all(around.join("Good")).unwrap();
        let around = around.canonicalize().unwrap();
        fs::write(around.join("disk"), "").unwrap();
        fs::write(around.join("file"), "").unwrap();
        let home = env::home_dir().unwrap();
        for (name, target) in [("good link", "Good"), ("home link", home.to_str().unwrap())] {
            symlink(target, around.join(name)).unwrap();
        }
        let good = around.join("Good");
        let looked_at = [
            (good.clone(), true),
            (around.join("good link"), true),
            // With the machine's disk in it
            (around.clone(), false),
            (home, false),
            (around.join("home link"), false),
            ("/".into(), false),
            ("/etc".into(), false),
            (around.join("file"), false),
            (around.join("missing"), false),
        ];
        let needs = looked_at.map(|(folder, is_good)| {
            let needs = needs_with(&folder, &around.join("disk"));
            (folder, is_good, needs)
        });
        fs::remove_dir_all(&around).unwrap();
        for (folder, is_good, needs) in needs {
            // The folder itself, not the link to it
            let expected = if is_good { vec![good.clone()] } else { vec![] };
            assert_eq!(needs.read_below, expected, "{folder:?}");
            assert_eq!(needs.change_below, Vec::<PathBuf>::new(), "{folder:?}");
        }
    }

    #[cfg(unix)]
    const FOLDER: &str = "VBLUB_WRITING_FOLDER";

    /// Not a test, but the process for the one below: there is no way out of a sandbox.
    /// It does all that a guest can ask for, so a call that the sandbox refuses is seen.
    #[test]
    #[cfg(unix)]
    fn writer() -> Result<(), vblub_share::folder::Error> {
        use std::time::SystemTime;
        use vblub_share::{
            disk::DiskFolder,
            folder::{Change, Folder, Part, ROOT},
        };
        let Some(path) = env::var_os(FOLDER).map(PathBuf::from) else {
            return Ok(());
        };
        let needs = Needs {
            change_below: vec![path.clone()],
            ..Needs::default()
        };
        let protection = vblub_sandbox::enter(&needs);
        // An older Linux leaves something open, but not here.
        let is_there = !matches!(protection, vblub_sandbox::Protection::None(_));
        assert!(is_there, "{protection:?}");
        let mut folder = DiskFolder::open(&path, &[]).unwrap();
        folder
            .allow_writing("Test", None, Box::new(|_| ()))
            .unwrap();

        let old = folder.look_up(ROOT, b"Old")?;
        for text in [b"first", b"again"] {
            for part in [Part::Resources, Part::Data] {
                let mut open = folder.open_to_write(old, part)?;
                open.set_len(0)?;
                open.write_at(0, text)?;
                open.flush()?;
                open.finish()?;
            }
        }
        let change = Change {
            finder: Some(*b"TEXTttxt\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            created: None,
            modified: Some(SystemTime::UNIX_EPOCH),
        };
        folder.change(old, &change)?;
        let inner = folder.create(ROOT, b"Inner", true)?;
        let deeper = folder.create(inner, b"Deeper", true)?;
        let new = folder.create(deeper, b"New", false)?;
        folder.exchange(old, new)?;
        folder.put(deeper, ROOT, Some(b"Moved"))?;
        let new = folder.look_up(deeper, b"New")?;
        folder.put(new, inner, None)?;
        let old = folder.look_up(ROOT, b"Old")?;
        let old = folder.replace(old)?;
        folder.delete(old)?;
        folder.delete(deeper)
    }

    #[test]
    #[cfg(unix)]
    fn the_guest_can_write_with_the_sandbox() {
        use std::{fs, process};
        if let Err(reason) = vblub_sandbox::can_change_below() {
            println!("not possible here: {reason}");
            return;
        }
        let folder = env::temp_dir().join(format!("vblub-confined-{}", process::id()));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Old"), "of the owner").unwrap();
        let output = process::Command::new(env::current_exe().unwrap())
            .args(["--exact", "confine::tests::writer", "--nocapture"])
            .env(FOLDER, &folder)
            .output()
            .unwrap();
        let written = fs::read(folder.join("Inner/New"));
        let names = fs::read_dir(&folder).unwrap().count();
        let kept = fs::read_dir(folder.join(".vblub-kept")).map(Iterator::count);
        fs::remove_dir_all(&folder).unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}\n{errors}");
        assert_eq!(written.unwrap(), b"again");
        // `Inner` and the kept files
        assert_eq!(names, 2);
        assert!(kept.unwrap() > 0);
    }

    #[cfg(unix)]
    const MOVED: &str = "VBLUB_MOVED_FOLDER";

    /// Not a test, but the process for the one below. It writes a file, waits until the
    /// owner has moved the kept ones away, and saves.
    #[test]
    #[cfg(unix)]
    fn waiting_writer() {
        use std::{fs, thread, time::Duration};
        use vblub_share::{
            disk::DiskFolder,
            folder::{Folder, Part, ROOT},
        };
        let Some(path) = env::var_os(MOVED).map(PathBuf::from) else {
            return;
        };
        let needs = Needs {
            change_below: vec![path.clone()],
            ..Needs::default()
        };
        let protection = vblub_sandbox::enter(&needs);
        let is_there = !matches!(protection, vblub_sandbox::Protection::None(_));
        assert!(is_there, "{protection:?}");
        let mut folder = DiskFolder::open(&path, &[]).unwrap();
        folder
            .allow_writing("Test", None, Box::new(|_| ()))
            .unwrap();
        let old = folder.look_up(ROOT, b"Old").unwrap();
        let mut open = folder.open_to_write(old, Part::Data).unwrap();
        open.write_at(0, b"by the guest").unwrap();
        fs::write(path.join("ready"), "").unwrap();
        for _ in 0..3000 {
            if path.join("go").exists() {
                assert!(open.flush().is_err());
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("nobody has moved it");
    }

    #[test]
    #[cfg(unix)]
    fn no_old_version_leaves_the_folder_with_the_sandbox() {
        use std::{fs, process, thread, time::Duration};
        if let Err(reason) = vblub_sandbox::can_change_below() {
            println!("not possible here: {reason}");
            return;
        }
        let around = env::temp_dir().join(format!("vblub-moved-{}", process::id()));
        let folder = around.join("shared");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Old"), "of the owner").unwrap();
        let mut writer = process::Command::new(env::current_exe().unwrap())
            .args(["--exact", "confine::tests::waiting_writer", "--nocapture"])
            .env(MOVED, &folder)
            .spawn()
            .unwrap();
        while !folder.join("ready").exists() && writer.try_wait().unwrap().is_none() {
            thread::sleep(Duration::from_millis(5));
        }
        let moved = fs::rename(folder.join(".vblub-kept"), around.join("trash"));
        fs::write(folder.join("go"), "").unwrap();
        let status = writer.wait().unwrap();
        let old = fs::read(folder.join("Old"));
        fs::remove_dir_all(&around).unwrap();
        assert!(status.success() && moved.is_ok(), "{status}, {moved:?}");
        assert_eq!(old.unwrap(), b"of the owner");
    }

    #[test]
    fn only_a_missing_sandbox_is_a_problem() {
        let is_told = |is_wanted, protection| {
            let reason = Some("too old".to_string());
            let problem = problem(is_wanted, &Sandbox { protection, reason });
            problem.is_some_and(|text| text.ends_with("reaches your files: too old"))
        };
        assert!(is_told(true, Protection::None));
        // Switched off, or as good as it gets for this machine
        assert!(!is_told(false, Protection::None));
        assert!(!is_told(true, Protection::Part));
        assert!(!is_told(true, Protection::Full));
    }
}
