//! Linux without one of the measures: a filter answers in its place.

use super::*;
use crate::enter;
use std::{env, process::Command};

const MISSING: &str = "VBLUB_MISSING";

/// Not a test, but the process of a machine: a filter never ends.
#[test]
fn machine() {
    let Ok(missing) = env::var(MISSING) else {
        return;
    };
    let (call, number) = match missing.as_str() {
        "landlock" => (libc::SYS_landlock_create_ruleset, libc::ENOSYS),
        "landlock, switched off" => (libc::SYS_landlock_create_ruleset, libc::EOPNOTSUPP),
        "locking in" => (libc::SYS_landlock_restrict_self, libc::E2BIG),
        "filter" => (libc::SYS_seccomp, libc::EINVAL),
        _ => panic!("{missing}"),
    };
    // SAFETY: takes only numbers. Without it, the kernel takes no filter.
    let result = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    assert_eq!(result, 0);
    let mut filter = Filter(vec![statement(LOAD, 0)]);
    filter.rule(call, &[], ALLOW, error(number));
    filter.0.push(statement(RETURN, ALLOW));
    set(filter).unwrap();
    println!("RESULT {:?}", enter(&Needs::default()));
}

#[test]
fn a_machine_starts_without_a_measure_and_says_so() {
    let mut results = Vec::new();
    for missing in ["landlock", "landlock, switched off", "locking in", "filter"] {
        let mut machine = Command::new(env::current_exe().unwrap());
        machine.args(["--exact", "calls::missing::machine", "--nocapture"]);
        let output = machine.env(MISSING, missing).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{missing}: {text}");
        let result = text.lines().find_map(|line| line.split_once("RESULT "));
        results.push(result.expect(missing).1.to_string());
    }
    println!("{results:#?}");
    assert_eq!(
        results[..2],
        [
            r#"None("this Linux is older than 5.13, without Landlock")"#,
            r#"None("Landlock is switched off in this Linux")"#
        ]
    );
    // This Linux itself can be one without Landlock.
    if !results[3].starts_with("None") {
        assert!(results[2].starts_with("None(\"Landlock "), "{results:?}");
        assert!(results[3].starts_with("Part("), "{results:?}");
        assert!(
            results[3].contains("takes no filter for its calls"),
            "{results:?}"
        );
    }
}
