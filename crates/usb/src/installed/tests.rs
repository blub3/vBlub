use super::*;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    process,
};

/// A made-up computer whose root is this user
struct Computer(PathBuf);

impl Computer {
    fn new(name: &str) -> Self {
        let name = format!("vblub-installed-{name}-{}", process::id());
        let computer = Self(std::env::temp_dir().join(name));
        for (path, text) in [(PKEXEC, ""), (HELPER, "helper"), (RULE, RULE_TEXT)] {
            let path = computer.at(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        for path in [HELPER, RULE] {
            for path in Path::new(path).ancestors() {
                computer.set_mode(path.to_str().unwrap(), 0o755);
            }
        }
        computer
    }

    fn at(&self, path: &str) -> PathBuf {
        self.0.join(path.trim_start_matches('/'))
    }

    fn set_mode(&self, path: &str, mode: u32) {
        fs::set_permissions(self.at(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The result, and whether the helper was asked for its version
    fn check(&self, answer: Option<&str>) -> (Result<(), Problem>, bool) {
        let is_asked = std::cell::Cell::new(false);
        let owner = self.0.metadata().unwrap().uid();
        let result = check_in(&self.0, owner, &|program| {
            is_asked.set(true);
            assert_eq!(program, self.at(HELPER));
            answer.map(Into::into)
        });
        (result, is_asked.get())
    }

    /// Nothing of it was started.
    #[track_caller]
    fn refuses(&self, expected: Problem) {
        assert_eq!(self.check(Some(&version())), (Err(expected), false));
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn only_the_right_helper_is_used() {
    let computer = Computer::new("right");
    let line = format!("{}\n", version());
    assert_eq!(computer.check(Some(&line)), (Ok(()), true));
    let other = (Err(Problem::OtherVersion), true);
    for answer in [
        None,
        Some(""),
        Some("vblub-usb helper 0"),
        Some("vblub-usb helper"),
        Some("vblub-usb helper -2"),
        Some("vblub-usb helper 99999999999"),
        Some("other 2"),
    ] {
        assert_eq!(computer.check(answer), other);
    }
    let newer = format!("vblub-usb helper {}\n", VERSION + 1);
    assert_eq!(computer.check(Some(&newer)), (Err(Problem::Newer), true));
    // A rule that keeps the permission for a while
    let kept = RULE_TEXT.replace(">auth_admin<", ">auth_admin_keep<");
    assert_ne!(kept, RULE_TEXT);
    fs::write(computer.at(RULE), kept).unwrap();
    assert_eq!(computer.check(Some(&line)), other);
    // It came with a rule of its own.
    assert_eq!(computer.check(Some(&newer)), (Err(Problem::Newer), true));
}

/// So the script knows which helper is older.
#[test]
fn the_script_has_the_number_of_the_helper() {
    let script = include_str!("../../../../packages/usb-helper.sh");
    let mut numbers = script.lines().filter(|line| line.starts_with("version="));
    assert_eq!(numbers.next(), Some(&*format!("version={VERSION}")));
    assert_eq!(numbers.next(), None);
}

#[test]
fn what_is_missing_is_said() {
    for (path, problem) in [
        (PKEXEC, Problem::NoPkexec),
        (HELPER, Problem::Missing),
        (RULE, Problem::Missing),
    ] {
        let computer = Computer::new("missing");
        fs::remove_file(computer.at(path)).unwrap();
        computer.refuses(problem);
    }
    let computer = Computer::new("missing");
    fs::remove_dir_all(computer.at("/usr/lib/vblub")).unwrap();
    computer.refuses(Problem::Missing);
}

/// Each folder up to `/` counts, and so does the rule.
#[test]
fn nobody_else_may_change_anything_on_the_way() {
    let computer = Computer::new("way");
    let paths = [HELPER, RULE].map(|path| Path::new(path).ancestors());
    for path in paths.into_iter().flatten() {
        let name = path.to_str().unwrap();
        for mode in [0o775, 0o757, 0o1777] {
            computer.set_mode(name, mode);
            let why = "can be changed by others than root";
            computer.refuses(Problem::NotSafe(path.into(), why));
        }
        computer.set_mode(name, 0o755);
        if name == "/" {
            continue;
        }
        // The same thing behind a link
        let moved = computer.0.with_extension("moved");
        fs::rename(computer.at(name), &moved).unwrap();
        symlink(&moved, computer.at(name)).unwrap();
        computer.refuses(Problem::NotSafe(path.into(), "is a link"));
        fs::remove_file(computer.at(name)).unwrap();
        fs::rename(&moved, computer.at(name)).unwrap();
    }
    assert_eq!(computer.check(Some(&version())), (Ok(()), true));
}

#[test]
fn other_owners_and_kinds_are_refused() {
    let computer = Computer::new("owner");
    let owner = computer.0.metadata().unwrap().uid();
    let result = check_in(&computer.0, owner + 1, &|_| panic!("it was started"));
    let why = "does not belong to root";
    assert_eq!(result, Err(Problem::NotSafe("/".into(), why)));
    fs::remove_file(computer.at(HELPER)).unwrap();
    fs::create_dir(computer.at(HELPER)).unwrap();
    computer.set_mode(HELPER, 0o755);
    computer.refuses(Problem::NotSafe(HELPER.into(), "is no file"));
    fs::remove_dir_all(computer.at("/usr/lib/vblub")).unwrap();
    fs::write(computer.at("/usr/lib/vblub"), "").unwrap();
    computer.set_mode("/usr/lib/vblub", 0o755);
    computer.refuses(Problem::NotSafe("/usr/lib/vblub".into(), "is no folder"));
}

#[test]
fn the_rule_asks_each_time_and_only_whoever_sits_here() {
    for part in [
        "<allow_any>no</allow_any>",
        "<allow_inactive>no</allow_inactive>",
        "<allow_active>auth_admin</allow_active>",
        "<message>vBlub wants to give a USB device of this computer to a machine</message>",
        &format!("<annotate key=\"org.freedesktop.policykit.exec.path\">{HELPER}</annotate>"),
    ] {
        assert_eq!(RULE_TEXT.matches(part).count(), 1, "{part}");
    }
    assert_eq!(RULE_TEXT.matches("<action ").count(), 1);
    assert_eq!(RULE_TEXT.matches("<allow_").count(), 3);
}

/// People keep the helper that they have until [`VERSION`] is raised. So nobody may change
/// it without thinking of them.
#[test]
fn a_changed_helper_is_noticed() {
    const KNOWN: u64 = 0xb56c_1457_5f1e_5983;
    let sources = [
        include_str!("../helper.rs"),
        include_str!("../installed.rs"),
        include_str!("../kernel.rs"),
        include_str!("../lib.rs"),
        include_str!("../link.rs"),
        include_str!("../linux.rs"),
        include_str!("../linux/look.rs"),
        include_str!("../main.rs"),
        // It is installed with the helper, under the same number.
        RULE_TEXT,
    ];
    // FNV-1a
    let sum = sources
        .join("\0")
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |sum, byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    assert_eq!(
        sum, KNOWN,
        "The sources of vblub-usb or its rule changed. If people need the new one, because of a fault or \
         because the manager would not understand the old one, raise VERSION. In any case, put \
         the new sum {sum:#x} into KNOWN."
    );
}
