//! What a job of Windows keeps a machine's process from, and what it does not.
#![cfg(windows)]

use std::{env, fs, process::Command};
use vblub_sandbox::{Needs, Protection, enter};

/// Says to the process of a test which needs it has.
const NEEDS: &str = "VBLUB_JOB";

fn start_another() -> std::io::Result<bool> {
    let program = env::current_exe()?;
    let output = Command::new(program).arg("--list").output()?;
    Ok(output.status.success())
}

/// Not a test, but the process for the one below: there is no way out of a job.
#[test]
fn locked_in() {
    let Some(kind) = env::var_os(NEEDS) else {
        return;
    };
    assert!(start_another().unwrap(), "it has to work before");
    let needs = Needs {
        graphics: kind == "graphics",
        ..Needs::default()
    };
    let protection = enter(&needs);
    let Protection::Part(reason) = &protection else {
        panic!("{protection:?}");
    };
    // The promise is not larger than what follows.
    assert!(reason.contains("still reach your files"), "{reason}");
    assert!(!start_another().unwrap_or(false), "it started a program");
    fs::read(env::current_exe().unwrap()).unwrap();
    // This does not make it any wider.
    _ = enter(&Needs::default());
    assert!(!start_another().unwrap_or(false), "it started a program");
    println!("locked in");
}

#[test]
fn machines_start_no_programs() {
    for kind in ["simple", "graphics"] {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "locked_in", "--nocapture"])
            .env(NEEDS, kind)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let problem = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{kind}: {text}{problem}");
        assert!(text.contains("locked in\n"), "{kind}: {text}");
    }
}
