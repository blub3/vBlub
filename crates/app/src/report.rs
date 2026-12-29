//! What somebody can give to others who help. It says nothing about people: no
//! names of machines or files, no folders, no addresses, nothing that a guest or
//! a log says.

use crate::model::{Machine, Model, Status, WebPage};
use std::{
    fmt::Write,
    process::{Command, Stdio},
    thread,
};
use vblub_manager::{Disk, Settings};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The first line that a program of the system prints
fn ask(program: &str, arguments: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(arguments);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?.stdout;
    let text = String::from_utf8_lossy(&output);
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.next().map(String::from)
}

/// The value of a line like `name=value` or `name : value` in a file of Linux
fn line_of(file: &str, name: &str, sign: char) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut lines = text.lines().filter_map(|line| line.split_once(sign));
    let (_, value) = lines.find(|(key, _)| key.trim() == name)?;
    Some(value.trim().trim_matches('"').into())
}

/// This computer, one line for each thing. Takes a moment.
pub fn describe_computer() -> String {
    let (system, processor) = if cfg!(windows) {
        let processor = std::env::var("PROCESSOR_IDENTIFIER").ok();
        (ask("cmd", &["/C", "ver"]), processor)
    } else if cfg!(target_os = "macos") {
        let version = ask("/usr/bin/sw_vers", &["-productVersion"]);
        let name = ["-n", "machdep.cpu.brand_string"];
        let system = version.map(|version| format!("macOS {version}"));
        (system, ask("/usr/sbin/sysctl", &name))
    } else {
        let name = line_of("/etc/os-release", "PRETTY_NAME", '=');
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok();
        let kernel = kernel.map(|kernel| format!(", Linux {}", kernel.trim()));
        let system = name.unwrap_or_else(|| "Linux".into()) + &kernel.unwrap_or_default();
        (Some(system), line_of("/proc/cpuinfo", "model name", ':'))
    };
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let unknown = || "unknown".to_string();
    format!(
        "System:     {} ({})\nProcessor:  {}, {cores} threads\n",
        system.unwrap_or_else(unknown),
        std::env::consts::ARCH,
        processor.unwrap_or_else(unknown),
    )
}

fn describe_disk(disk: Disk, size: Option<u64>) -> String {
    let kind = match disk {
        Disk::None => return "none".into(),
        Disk::Growing => "growing",
        Disk::Fixed => "fixed",
    };
    let size = size.map(|size| format!(", {} GB", size >> 30));
    format!("{kind}{}", size.unwrap_or_default())
}

fn describe_machine(text: &mut String, number: usize, machine: &Machine) {
    _ = write!(text, "\nMachine {number}: {}\n", machine.status.label());
    let Ok(settings) = &machine.settings else {
        // The reason can have a path.
        text.push_str("  its settings cannot be read\n");
        return;
    };
    let Settings {
        discards_changes,
        disk,
        second_disk,
        real_disk,
        network,
        quality,
        addresses,
        reach,
        forwards,
        open_to,
        shared_folder,
        sound,
        controller,
        usb_ports,
        priority,
        dvd,
        boot_arguments,
        ..
    } = settings;
    let yes_or_no = |yes| if yes { "yes" } else { "no" };
    let [first, second] = machine.disk_sizes;
    let lines = [
        ("system", settings.system.label().to_string()),
        ("hardware", machine.hardware()),
        ("disk", describe_disk(*disk, first)),
        ("second disk", describe_disk(*second_disk, second)),
        // Not its name and number: a report goes to others.
        (
            "disk of this computer",
            yes_or_no(real_disk.is_some()).into(),
        ),
        ("disc in the drive", yes_or_no(dvd.is_some()).into()),
        ("network", network.name().into()),
        ("quality of the connection", quality.name().into()),
        ("own addresses", yes_or_no(addresses.is_some()).into()),
        ("ports of this computer", reach.len().to_string()),
        ("forwarded ports", forwards.len().to_string()),
        ("open to a network", yes_or_no(open_to.is_some()).into()),
        ("shared folder", yes_or_no(shared_folder.is_some()).into()),
        ("sound", sound.name().into()),
        ("game controller", controller.name().into()),
        ("ports for USB devices", yes_or_no(*usb_ports).into()),
        ("priority", priority.name().into()),
        (
            "own boot arguments",
            yes_or_no(boot_arguments.is_some()).into(),
        ),
        ("discards changes", yes_or_no(*discards_changes).into()),
    ];
    for (name, value) in lines {
        _ = writeln!(text, "  {name}: {value}");
    }
}

/// The program that shows folders and web pages in what the person uses for them
const OPENER: &str = if cfg!(windows) {
    "explorer"
} else if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// Shows a page in the browser. Can take until somebody closes the browser.
pub fn open_web_page(page: WebPage) -> Result<(), String> {
    let address = page.address();
    let mut command = Command::new(OPENER);
    command.arg(address).stdin(Stdio::null());
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let result = command.status();
    // Explorer always claims that it failed.
    if result.is_ok_and(|status| cfg!(windows) || status.success()) {
        return Ok(());
    }
    Err(format!("cannot open the browser. The address is {address}"))
}

/// Shows a folder in the program for files of this system.
pub fn open_folder(folder: &str) -> Result<(), String> {
    if !std::path::Path::new(folder).is_dir() {
        return Err(format!("the folder {folder} is not there"));
    }
    let result = Command::new(OPENER).arg(folder).output();
    let output = result.map_err(|error| format!("cannot open {folder}: {error}"))?;
    // Explorer always claims that it failed.
    if !cfg!(windows) && !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(format!("cannot open {folder}: {}", reason.trim()));
    }
    Ok(())
}

/// `computer` is from [`describe_computer`].
pub fn write(model: &Model, computer: &str) -> String {
    let mut text = format!("vBlub {VERSION}\n{computer}");
    let graphics = model.host_graphics.as_deref().unwrap_or("unknown");
    _ = writeln!(text, "Graphics:   {graphics}");
    // A laptop can have two chips, and only one of them draws the window.
    let others = model.all_graphics.iter();
    for other in others.filter(|other| Some(*other) != model.host_graphics.as_ref()) {
        _ = writeln!(text, "  or:       {other}");
    }
    // Only on Windows, where nobody sees which kind of mouse it is
    if let Some(kind) = vblub_input::describe_mouse() {
        _ = writeln!(text, "Mouse:      {kind}");
    }
    let has_firmware = model.included_firmware.is_some();
    let kind = if has_firmware { "yes" } else { "no" };
    _ = writeln!(text, "OpenBIOS included: {kind}");
    let own = &model.preferences;
    let folder = |is_own| {
        if is_own {
            "another one"
        } else {
            "the usual one"
        }
    };
    let is_own = own.machines.is_some() || model.is_library_given;
    _ = write!(
        text,
        "\nSettings of vBlub\n  folder of the machines: {}\n  folder of discs and ROMs: {}\n  \
         asks before closing: {}\n  shows the speed: {}\n  allows open ports: {}\n  \
         protection: {}\n",
        folder(is_own),
        if own.files.is_some() {
            "chosen"
        } else {
            "none"
        },
        if own.asks_before_closing { "yes" } else { "no" },
        if own.shows_speed { "yes" } else { "no" },
        if own.allowed.home_network {
            "yes"
        } else {
            "no"
        },
        if own.allowed.no_sandbox { "off" } else { "on" },
    );
    if model.preferences_problem.is_some() {
        text.push_str("  their file cannot be used\n");
    }
    for (n, machine) in model.machines().iter().enumerate() {
        describe_machine(&mut text, n + 1, machine);
    }
    let running = model.machines().iter();
    let running = running.filter(|machine| machine.status == Status::Running);
    let speeds = running.filter_map(|machine| model.pace(&machine.id));
    for pace in speeds {
        _ = write!(text, "\nMeasured speed: {} %\n", pace.speed);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::machine;
    use vblub_manager::{Group, SharedNetwork};

    #[test]
    fn reports_say_nothing_about_people() {
        let mut model = Model::default();
        let mut one = machine("Secret name", Status::Running);
        one.folder = "/home/somebody/secret".into();
        let settings = one.settings.as_mut().unwrap();
        settings.boot_arguments = Some("secret=1".into());
        settings.group = Some(Group::new("Secret group"));
        settings.shared_network = Some(SharedNetwork::new("Secret network"));
        settings.gpu_rom = settings.dvd.clone();
        settings.forwards = vec!["8080:80".parse().unwrap()];
        settings.open_to = Some("192.168.1.0/24".parse().unwrap());
        let (dvd, address) = (settings.dvd.clone().unwrap(), settings.mac_address);
        let mut two = machine("Other", Status::Damaged);
        two.settings = Err("/home/somebody/secret is damaged".into());
        model.set_machines(vec![one, two]);
        model.library = "/home/somebody/library".into();
        model.preferences.machines = Some(model.library.clone());
        model.preferences.files = Some("/home/somebody/discs".into());
        model.preferences_problem = Some("/home/somebody/vblub.json is damaged".into());
        model.complain("/home/somebody");
        model.host_graphics = Some("Large card, Vulkan 1".into());
        let small = "Small chip, Dx12 2".to_string();
        model.all_graphics = vec![small, "Large card, Vulkan 1".into()];
        let computer = describe_computer();
        let text = write(&model, &computer);
        assert!(text.starts_with(&format!("vBlub {VERSION}\n")) && text.contains(&computer));
        assert!(text.contains("forwarded ports: 1"), "{text}");
        assert!(text.contains("G4 7455, 1 GB"), "{text}");
        assert!(text.contains("Graphics:   Large card, Vulkan 1\n  or:       Small chip"));
        assert_eq!(text.matches("Large card").count(), 1, "{text}");
        let folder = std::env::current_dir().unwrap();
        for secret in [
            "ecret",
            "somebody",
            "8080",
            "192.168",
            &dvd,
            "leopard.iso",
            &address.to_string(),
            folder.to_str().unwrap(),
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        // Nor does this computer say who uses it.
        for name in ["USER", "USERNAME", "HOME", "HOSTNAME", "COMPUTERNAME"] {
            // Short ones can be a part of something else.
            let value = std::env::var(name).ok();
            if let Some(value) = value.filter(|value| value.len() > 4) {
                assert!(!computer.contains(&value), "{name} in {computer}");
            }
        }
    }
}
