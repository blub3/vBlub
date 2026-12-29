// Without this, Windows opens a terminal next to the window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    env,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::ExitCode,
};
use vblub_app::{app::Places, failure, window};
use vblub_manager::{Library, PreferencesFile};

const USAGE: &str = "\
Usage: vblub-app [--folder FOLDER] [--program FILE]

  --folder FOLDER  where the machines are, instead of the folder in the
                   settings of vBlub
  --program FILE   the program vblub, instead of the one next to this program
  --version        tells which version this is

`vblub-manager` does the same from the command line.";

/// The folder of the machines and the program, if somebody names them. None after the help
fn options() -> Result<Option<[Option<PathBuf>; 2]>, String> {
    let mut words = env::args_os().skip(1);
    let (mut folder, mut program) = (None, None);
    while let Some(name) = words.next() {
        let name = name.to_string_lossy().into_owned();
        let mut value = || {
            let value = words.next().ok_or(format!("{name} needs a value"))?;
            std::path::absolute(Path::new(&value)).map_err(|error| error.to_string())
        };
        match name.as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "--version" => {
                println!("vblub-app {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--folder" => folder = Some(value()?),
            "--program" => program = Some(value()?),
            _ => return Err(format!("unknown option {name}\n\n{USAGE}")),
        }
    }
    Ok(Some([folder, program]))
}

fn run([folder, program]: [Option<PathBuf>; 2]) -> Result<(), String> {
    if let Some(folder) = &folder {
        // Whoever writes a name wants the folder, also a new one. If that fails, the
        // window says so.
        _ = Library::open(folder);
    } else if Library::usual_folder().is_none() {
        return Err("there is no usual place for machines here; use --folder".into());
    }
    let next_to_this = || {
        let path = env::current_exe().map_err(|error| error.to_string())?;
        Ok::<PathBuf, String>(path.with_file_name(format!("vblub{}", env::consts::EXE_SUFFIX)))
    };
    let program = program.map_or_else(next_to_this, Ok)?;
    let preferences = PreferencesFile::usual();
    let places = Places {
        folder,
        program,
        api: preferences.as_ref().map(PreferencesFile::api_folder),
        preferences,
    };
    // For example, a library of the system that is missing ends in a panic.
    match panic::catch_unwind(AssertUnwindSafe(|| window::show(places))) {
        Ok(end) => end.map_err(|error| failure::explain(&*error)),
        Err(panic) => Err(failure::panic_text(&*panic)),
    }
}

fn main() -> ExitCode {
    vblub_control::handles::keep_own();
    vblub_control::handles::allow_many();
    let end = match options() {
        Ok(Some(options)) => run(options),
        Ok(None) => Ok(()),
        // Whoever writes options has a terminal.
        Err(message) => {
            eprintln!("vblub-app: {message}");
            return ExitCode::FAILURE;
        }
    };
    match end {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            failure::tell(&message);
            ExitCode::FAILURE
        }
    }
}
