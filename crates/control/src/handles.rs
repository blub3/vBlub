//! What programs that are started get from the one that starts them.
//!
//! Unix has a mark for each open file, and everything here sets it. On Windows, a program
//! gets every handle that can be inherited, also if nobody tells it. The standard library
//! and this project open none of that kind, except for a moment while a program starts. But
//! whoever started vBlub can have given it such ones: a terminal, a log, or the pipes that
//! an assistant speaks through. No guest that breaks out of its machine should have those.

/// Keeps the standard input and output of this program to itself. Programs that get them
/// on purpose still do. To be called first of all, by programs that start others.
///
/// A starter can have left other handles open for us, as `cargo test` does, and those still
/// go on to every program. Windows has no documented way to find them.
pub fn keep_own() {
    #[cfg(windows)]
    for handle in standard() {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        #[allow(unsafe_code, reason = "only the system's interface of C can do it")]
        // SAFETY: takes only numbers. It fails for a handle that is not there, and then
        // there is nothing to keep.
        unsafe {
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0)
        };
    }
}

/// How many files and connections a machine or a window may have open at once. A machine
/// can hold more than 200 connections of its guest alone.
#[cfg(unix)]
const OPEN_FILES: u64 = 4096;

/// Lets this program, and those that it starts, have enough files open at once. macOS
/// allows only 256 unless a program asks for more. To be called at the start.
///
/// If the system refuses, the program goes on with what it has.
pub fn allow_many() {
    #[cfg(unix)]
    {
        use rustix::process::{Resource, getrlimit, setrlimit};
        let mut limit = getrlimit(Resource::Nofile);
        if let Some(current) = limit.current
            && let wanted = limit
                .maximum
                .map_or(OPEN_FILES, |most| most.min(OPEN_FILES))
            && current < wanted
        {
            limit.current = Some(wanted);
            _ = setrlimit(Resource::Nofile, limit);
        }
    }
}

#[cfg(windows)]
fn standard() -> [std::os::windows::io::RawHandle; 3] {
    use std::{io, os::windows::io::AsRawHandle};
    [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ]
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{
        env,
        net::{TcpListener, TcpStream},
        process::{Command, Stdio},
    };
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};

    const STEP: &str = "VBLUB_TEST_HANDLES";

    fn is_inherited(handle: usize) -> bool {
        let mut flags = 0;
        #[allow(unsafe_code, reason = "only the system's interface of C can do it")]
        // SAFETY: fails for a number that is no handle, and else writes one number.
        let is_known = unsafe { GetHandleInformation(handle as _, &mut flags) } != 0;
        is_known && flags & HANDLE_FLAG_INHERIT != 0
    }

    /// Of all handles of this program; their numbers are small multiples of four.
    fn inherited() -> Vec<usize> {
        let all = (4..1 << 16).step_by(4);
        all.filter(|handle| is_inherited(*handle)).collect()
    }

    fn next(step: &str) -> Command {
        let mut command = Command::new(env::current_exe().unwrap());
        let test = "handles::tests::programs_get_only_what_is_for_them";
        command
            .args(["--exact", test, "--nocapture"])
            .env(STEP, step);
        command
    }

    /// Starts itself, so that it is alone in its process.
    #[test]
    fn programs_get_only_what_is_for_them() {
        match env::var(STEP).as_deref() {
            Err(_) => {
                let mut command = next("first");
                let output = command.stdin(Stdio::piped()).output().unwrap();
                let text = String::from_utf8_lossy(&output.stdout);
                let errors = String::from_utf8_lossy(&output.stderr);
                assert!(output.status.success(), "{text}\n{errors}");
                assert!(text.contains("the second one speaks"), "{text}");
            }
            Ok("first") => {
                let is_own = |handle: &usize| standard().iter().any(|own| *own as usize == *handle);
                assert!(inherited().iter().any(is_own));
                keep_own();
                // What else the starter of the tests has left open
                let before = inherited();
                assert!(!before.iter().any(is_own));
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let one = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
                let other = listener.accept().unwrap();
                let file = std::fs::File::open(env::current_exe().unwrap()).unwrap();
                let copy = file.try_clone().unwrap();
                let mut child = next("wait").stdin(Stdio::piped()).spawn().unwrap();
                assert_eq!(inherited(), before);
                drop((one, other, file, copy, child.stdin.take()));
                child.wait().unwrap();
                // What it gives on purpose still arrives.
                assert!(next("second").status().unwrap().success());
            }
            Ok("second") => println!("the second one speaks"),
            // Until its input ends
            Ok(_) => _ = std::io::stdin().read_line(&mut String::new()),
        }
    }
}

#[cfg(all(test, unix))]
mod limit_tests {
    use super::*;
    use rustix::process::{Resource, getrlimit};
    use std::{env, process::Command};

    const STEP: &str = "VBLUB_TEST_OPEN_FILES";

    /// Starts itself with other limits, because they count for the whole process.
    #[test]
    fn programs_may_have_many_files_open() {
        if let Ok(expected) = env::var(STEP) {
            let maximum = getrlimit(Resource::Nofile).maximum;
            allow_many();
            let limit = getrlimit(Resource::Nofile);
            assert_eq!(limit.current, Some(expected.parse().unwrap()));
            assert_eq!(limit.maximum, maximum);
            println!("it has them");
            return;
        }
        let maximum = getrlimit(Resource::Nofile).maximum;
        if maximum.is_some_and(|most| most < 5000) {
            println!("left out: this computer allows only {maximum:?}");
            return;
        }
        for (limits, expected) in [
            ("ulimit -Sn 256", "4096"),
            // Never less than before, and never more than the system allows
            ("ulimit -Sn 5000", "5000"),
            ("ulimit -Sn 256; ulimit -Hn 300", "300"),
        ] {
            let test = "handles::limit_tests::programs_may_have_many_files_open";
            let output = Command::new("/bin/sh")
                .args([
                    "-c",
                    &format!("{limits} && exec \"$0\" --exact {test} --nocapture"),
                ])
                .arg(env::current_exe().unwrap())
                .env(STEP, expected)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stdout);
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{limits}: {text}\n{errors}");
            assert!(text.contains("it has them"), "{limits}: {text}");
        }
    }
}
