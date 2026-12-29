//! Boots the real OpenBIOS, which is not part of this repository. README.md
//! says where to get it. Run with
//! `cargo test --release -p vblub-machine -- --ignored`.

use std::{collections::BTreeMap, fs, io::Cursor, path::Path};
use vblub_machine::{CardRom, Drive, Event, Machine, Port};
use vblub_ppc::Bus;

/// Runs until the console shows `text`, and returns all output up to then.
fn run_until(machine: &mut Machine, text: &str) -> String {
    let mut output = String::new();
    // The program of the Radeon needs almost 4 million of them.
    for _ in 0..12_000_000 {
        machine
            .run(1000, |_, _| {})
            .unwrap_or_else(|stop| panic!("{stop:x?} after:\n{output}"));
        let bytes = machine.board.take_serial_output(Port::A);
        output += &String::from_utf8_lossy(&bytes);
        if output.contains(text) {
            return output;
        }
    }
    panic!("no {text:?} in:\n{output}");
}

#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_reaches_its_prompt() {
    boot(false);
}

#[test]
#[ignore = "needs roms/openbios-ppc"]
fn translated_openbios_reaches_its_prompt() {
    boot(true);
}

/// An image with this text in its second sector
fn image(text: &[u8]) -> Box<Cursor<Vec<u8>>> {
    let mut data = vec![0; 1 << 20];
    data[2048..2048 + text.len()].copy_from_slice(text);
    Box::new(Cursor::new(data))
}

fn new_machine(translate: bool) -> Machine {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms/openbios-ppc");
    let firmware = fs::read(path).expect("roms/openbios-ppc must exist");
    let mut machine = Machine::new(256 << 20, &firmware).unwrap();
    if translate {
        assert!(machine.use_translator().unwrap());
    }
    let drives = [
        Drive::HardDisk(image(b"written on the disk")),
        Drive::Disc(image(b"written on the disc")),
    ];
    for (bus, drive) in drives.into_iter().enumerate() {
        machine.board.connect(bus, 0, drive).unwrap();
    }
    let second = Drive::HardDisk(image(b"written on disk two"));
    machine.board.connect(0, 1, second).unwrap();
    machine
}

fn boot(translate: bool) {
    let mut machine = new_machine(translate);
    let output = run_until(&mut machine, "0 > ");
    assert!(output.contains("Memory: 256M"), "{output}");
    assert!(output.contains("CPU type PowerPC,G4"), "{output}");
    machine.board.send_serial_input(Port::A, b"3 4 + .\r");
    run_until(&mut machine, "7  ok");
    // Its own drivers read both drives.
    // It starts systems from the first of the two hard disks.
    read_text(&mut machine, "hd", "on the disk");
    let second = "mac-io/ata-3@20000/@1";
    read_text(&mut machine, second, "on disk two");
    read_text(&mut machine, "cd", "on the disc");
    // It notices another disc: opening it fails until the drive is ready.
    let drive = Drive::Disc(image(b"written on another"));
    assert!(machine.board.change_disc(1, 0, drive).unwrap());
    for _ in 0..3 {
        let line = b"\" cd\" open-dev drop\r";
        machine.board.send_serial_input(Port::A, line);
        run_until(&mut machine, " ok");
    }
    read_text(&mut machine, "cd", "on another");
}

/// The first bank with a changed setting, or without it
fn with_setting(mut contents: Vec<u8>, name: &str, value: Option<&str>) -> Vec<u8> {
    const SETTINGS: std::ops::Range<usize> = 0x30..0x1020;
    let bank = &mut contents[..0x2000];
    let start = format!("{name}=");
    let old = bank[SETTINGS].split(|&byte| byte == 0);
    let old = old.take_while(|setting| !setting.is_empty());
    let kept = old.filter(|setting| !setting.starts_with(start.as_bytes()));
    let mut new = kept
        .map(|setting| [setting, b"\0"].concat())
        .collect::<Vec<_>>();
    new.extend(value.map(|value| format!("{start}{value}\0").into_bytes()));
    let mut new = new.concat();
    new.resize(SETTINGS.len(), 0);
    bank[SETTINGS].copy_from_slice(&new);
    // Adler's checksum
    let (low, high) = bank[20..].iter().fold((1, 0), |(low, high), &byte| {
        let low = (low + u32::from(byte)) % 65521;
        (low, (high + low) % 65521)
    });
    bank[16..20].copy_from_slice(&(high << 16 | low).to_be_bytes());
    contents
}

/// Without a system's decision, a disc comes first and the disk follows, in a new
/// machine and in one from before the settings for that. Only the start area of the
/// disc waits until the disk has started nothing. After it, only what the
/// system named counts, unless the disc is asked for. An empty drive is not asked,
/// because OpenBIOS stops for ever then.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_tries_the_disc_and_then_the_disk() {
    let places = |output: &str| {
        let lines = output.lines().filter_map(|line| line.split_once("Trying "));
        let places = lines.map(|(_, place)| place.trim_end_matches('.').to_string());
        places.collect::<Vec<_>>()
    };
    let of = |drive: &str| {
        let places = [r"\\:tbxi", r"\ppc\bootinfo.txt", "%BOOT"];
        places.map(|place| format!("{drive}:,{place}")).to_vec()
    };
    // The settings, which can be in another order
    let sorted = |contents: Vec<u8>| {
        let settings = contents[0x30..0x1020].split(|&byte| byte == 0);
        let mut settings: Vec<_> = settings.map(|setting| setting.to_vec()).collect();
        settings.sort();
        settings
    };
    let disc = || Drive::Disc(image(b"none here"));
    for drive in [None, Some(Drive::NoDisc), Some(disc())] {
        let has_disc = matches!(drive, Some(Drive::Disc(_)));
        let has_drive = drive.is_some();
        let mut machine = Machine::new(256 << 20, &read_rom("openbios-ppc")).unwrap();
        machine.use_translator().unwrap();
        let disk = Drive::HardDisk(image(b"no system"));
        machine.board.connect(0, 0, disk).unwrap();
        if let Some(drive) = drive {
            machine.board.connect(1, 0, drive).unwrap();
        }
        let start = |machine: &mut Machine, from_disc: bool| {
            machine.restart();
            if from_disc {
                machine.board.start_from_disc();
            }
            let output = run_until(machine, "0 > ");
            assert!(!output.contains("failed"), "{output}");
            // OpenBIOS takes a missing file on some discs for one that it found, and
            // then tries nothing else. So it gets the places there one by one.
            let ends = output.matches("No valid state").count();
            let places = places(&output);
            let on_disc = places.iter().filter(|place| place.starts_with("cd:"));
            assert_eq!(ends, on_disc.count() + 1, "{output}");
            places
        };
        let around = |disk: Vec<String>| {
            let mut disc = of("cd");
            let start_area = disc.split_off(2);
            disc.truncate(1); // no folder \ppc
            [disc, disk, start_area].concat()
        };
        let with_disc = around(of("hd"));
        let usual = if has_disc { &with_disc } else { &of("hd") };
        assert_eq!(start(&mut machine, false), *usual);

        let new = machine.board.nvram();
        let mut old = new.clone();
        for name in ["boot-device", "boot-file", "boot-command"] {
            old = with_setting(old, name, None);
        }
        assert!(old != new && machine.board.set_nvram(old));
        assert!(sorted(machine.board.nvram()) == sorted(new));
        assert_eq!(start(&mut machine, false), *usual);

        // As the installer of Mac OS X names the disk
        let device = r"mac-io/ata-3@20000/@0:3,\\:tbxi";
        let written = with_setting(machine.board.nvram(), "boot-device", Some(device));
        let written = with_setting(written, "boot-command", Some("mac-boot"));
        assert!(machine.board.set_nvram(written.clone()));
        assert_eq!(start(&mut machine, false), [device]);
        let asked = start(&mut machine, true);
        let disk = vec![device.to_string()];
        let expected = if has_disc { around(disk) } else { disk };
        assert_eq!(asked, expected);
        assert!(machine.board.nvram() == written, "the settings changed");

        // The disc comes or goes while the machine is there.
        if has_drive {
            let other = if has_disc { Drive::NoDisc } else { disc() };
            assert!(machine.board.change_disc(1, 0, other).unwrap());
            let written = with_setting(written, "boot-device", None);
            assert!(machine.board.set_nvram(written));
            let expected = if has_disc { of("hd") } else { with_disc };
            assert_eq!(start(&mut machine, false), expected);
        }
    }
}

/// A Mac's volume (HFS) with nothing in it
fn empty_volume() -> Vec<u8> {
    const BLOCK: usize = 512;
    let mut data = vec![0; 1 << 20];
    let mut put = |at: usize, bytes: &[u8]| data[at..at + bytes.len()].copy_from_slice(bytes);
    // The volume: blocks from sector 4 on, one for the list of extents, two for the
    // catalogue
    let volume = 2 * BLOCK;
    put(volume, b"BD");
    put(volume + 14, &3u16.to_be_bytes()); // where the map of blocks is
    put(volume + 18, &2000u16.to_be_bytes());
    put(volume + 20, &(BLOCK as u32).to_be_bytes());
    put(volume + 24, &(BLOCK as u32).to_be_bytes());
    put(volume + 28, &4u16.to_be_bytes());
    put(volume + 30, &16u32.to_be_bytes());
    put(volume + 34, &1997u16.to_be_bytes());
    put(volume + 36, b"\x01V");
    put(volume + 130, &(BLOCK as u32).to_be_bytes());
    put(volume + 134, &[0, 0, 0, 1]);
    put(volume + 146, &(2 * BLOCK as u32).to_be_bytes());
    put(volume + 150, &[0, 1, 0, 2]);
    put(3 * BLOCK, &[0b1110_0000]);
    // The first node of each: depth, root, records, first and last leaf, sizes
    for (sector, key, nodes, leaves) in [(4, 7u16, 1u32, 0u32), (5, 37, 2, 1)] {
        let node = sector * BLOCK;
        put(node + 8, &[1, 0, 0, 3]);
        put(node + 14, &(leaves as u16).to_be_bytes());
        let numbers = [leaves, 2 * leaves, leaves, leaves];
        put(node + 16, &numbers.map(u32::to_be_bytes).concat());
        put(node + 32, &(BLOCK as u16).to_be_bytes());
        put(node + 34, &key.to_be_bytes());
        put(node + 36, &nodes.to_be_bytes());
        let ends = [504u16, 248, 120, 14];
        put(node + 504, &ends.map(u16::to_be_bytes).concat());
    }
    // The only leaf: the volume's own folder, and its name
    let leaf = 6 * BLOCK;
    put(leaf + 8, &[0xff, 1, 0, 2]);
    put(leaf + 14, &[7, 0, 0, 0, 0, 1, 1, b'V', 1]);
    put(leaf + 14 + 8 + 6, &2u32.to_be_bytes());
    put(leaf + 92, &[6, 0, 0, 0, 0, 2, 0, 0, 3]);
    put(leaf + 92 + 8 + 10, &[0, 0, 0, 1, 1, b'V']);
    let ends = [146u16, 92, 14];
    put(leaf + 506, &ends.map(u16::to_be_bytes).concat());
    data
}

/// A disc with only somebody's files must not keep the disk from starting.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_goes_on_after_a_disc_without_a_system() {
    let volume = || Box::new(Cursor::new(empty_volume()));
    let mut machine = Machine::new(256 << 20, &read_rom("openbios-ppc")).unwrap();
    machine.use_translator().unwrap();
    machine
        .board
        .connect(0, 0, Drive::HardDisk(volume()))
        .unwrap();
    machine.board.connect(1, 0, Drive::Disc(volume())).unwrap();
    machine.restart();
    let output = run_until(&mut machine, "0 > ");
    assert!(output.contains("Trying hd:,%BOOT"), "{output}");
    // Only a volume that the firmware can read answers without an error.
    let answer = ask(&mut machine, "dir cd:,\\");
    assert!(!answer.contains("Unable"), "{answer}");
}

/// An installed Mac OS X names its disk in the settings memory. The disc comes
/// first if it was asked for once, or while the C key is held.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_starts_from_the_disc_when_asked() {
    const KEY_C: u8 = 6;
    let mut machine = new_machine(true);
    let written = with_setting(machine.board.nvram(), "boot-device", Some("hd:3,\\\\:tbxi"));
    assert!(machine.board.set_nvram(written));
    let settings = machine.board.nvram();
    let (disk, disc) = ("Trying hd:3,\\\\:tbxi", "Trying cd:,\\\\:tbxi");
    for (once, key, from_disc) in [
        (false, false, false),
        (true, false, true),
        (false, false, false),
        (false, true, true),
        (false, false, false),
    ] {
        machine.restart();
        if once {
            machine.board.start_from_disc();
        }
        // A person presses it when the machine has just started again.
        machine.run(1000, |_, _| {}).unwrap();
        machine
            .board
            .use_keyboard(|keyboard| keyboard.set_key(KEY_C, key));
        let output = run_until(&mut machine, "0 > ");
        assert!(!output.contains("script failed"), "{output}");
        // The disk still follows a disc from which nothing starts.
        let disc_at = output.find(disc);
        let disk_at = output.find(disk).expect(&output);
        assert_eq!(
            disc_at.is_some_and(|at| at < disk_at),
            from_disc,
            "{output}"
        );
        assert_eq!(machine.board.nvram(), settings, "the settings changed");
    }
}

/// Lets OpenBIOS read "written" and `text` from a drive.
fn read_text(machine: &mut Machine, device: &str, text: &str) {
    // It accepts 80 characters per line. Numbers are hexadecimal.
    for line in [
        format!("\" {device}\" open-dev value drive"),
        "800 0 \" seek\" drive $call-method drop".into(),
        "here 13 \" read\" drive $call-method drop".into(),
    ] {
        machine.board.send_serial_input(Port::A, line.as_bytes());
        machine.board.send_serial_input(Port::A, b"\r");
        run_until(machine, " ok");
    }
    machine.board.send_serial_input(Port::A, b"here 13 type\r");
    run_until(machine, &format!("written {text}"));
}

/// A machine that is moved while OpenBIOS starts must do the same as one that
/// is not.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_continues_in_new_machines() {
    for translate in [false, true] {
        let mut control = new_machine(translate);
        let mut machine = new_machine(translate);
        let mut outputs = [String::new(), String::new()];
        let mut moves = 0;
        let mut steps_at_prompt = 0;
        while steps_at_prompt < 5 {
            let mut saved = Vec::new();
            machine.save(&mut saved).unwrap();
            machine = new_machine(translate).restore(&mut &saved[..]).unwrap();
            moves += 1;
            assert!(moves < 1000, "no prompt in:\n{}", outputs[0]);
            for (machine, output) in [&mut control, &mut machine].into_iter().zip(&mut outputs) {
                machine.run(20_000_003, |_, _| {}).unwrap();
                let bytes = machine.board.take_serial_output(Port::A);
                *output += &String::from_utf8_lossy(&bytes);
            }
            assert_eq!(control.cpu, machine.cpu, "after {moves} moves");
            assert_eq!(outputs[0], outputs[1]);
            if outputs[0].contains("0 > ") {
                if steps_at_prompt == 0 {
                    for machine in [&control, &machine] {
                        machine.board.send_serial_input(Port::A, b"3 4 + .\r");
                    }
                }
                steps_at_prompt += 1;
            }
        }
        assert!(outputs[0].contains("7  ok"), "{}", outputs[0]);
        let [mut one, mut other] = [Vec::new(), Vec::new()];
        control.save(&mut one).unwrap();
        machine.save(&mut other).unwrap();
        assert!(one == other, "RAM or devices differ");
        println!("{moves} moves");
    }
}

fn read_rom(name: &str) -> Vec<u8> {
    let roms = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    fs::read(roms.join(name)).expect(name)
}

/// Types a command and returns what the firmware answers.
fn ask(machine: &mut Machine, command: &str) -> String {
    let input = format!("{command}\r");
    machine.board.send_serial_input(Port::A, input.as_bytes());
    run_until(machine, " ok")
}

/// Switches the script in the settings memory off.
fn switch_script_off(machine: &Machine) {
    let mut contents = machine.board.nvram();
    let on = b"use-nvramrc?=true";
    let at = contents.windows(on.len()).position(|text| text == on);
    let end = at.expect("the script is on") + on.len();
    contents[end - 4..end].copy_from_slice(b"nope");
    // The bank's checksum, Adler's
    let (low, high) = contents[20..0x2000].iter().fold((1, 0), |(low, high), &n| {
        let low = (low + u32::from(n)) % 65521;
        (low, (high + low) % 65521)
    });
    contents[16..20].copy_from_slice(&(high << 16 | low).to_be_bytes());
    assert!(machine.board.set_nvram(contents));
}

/// The script in the settings memory lets OpenBIOS find the card and run the
/// program in its ROM, which has a driver for Mac OS X.
#[test]
#[ignore = "needs roms/openbios-ppc and the ROM of a Radeon 9700"]
fn openbios_runs_the_program_of_the_radeon() {
    run_card_program(0x4e44, "ATY,GoldenEye");
}

#[test]
#[ignore = "needs roms/openbios-ppc and the ROM of a Radeon 9000"]
fn openbios_runs_the_program_of_the_radeon_9000() {
    run_card_program(0x4966, "ATY,Pheonix");
}

/// The ROM in the folder `roms` that belongs to the card with this number. Its
/// name does not matter.
fn read_card_rom(device: u16) -> CardRom {
    let roms = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    let files = fs::read_dir(roms).unwrap().map(|file| file.unwrap());
    // Discs lie there, too.
    let small = files.filter(|file| fs::metadata(file.path()).unwrap().len() <= 1 << 20);
    small
        .filter_map(|file| fs::read(file.path()).ok())
        .filter(|rom| {
            // The smallest size of a ROM
            if rom.len() < 2048 {
                return false;
            }
            let data = usize::from(u16::from_le_bytes([rom[0x18], rom[0x19]]));
            rom.get(data + 6..data + 8) == Some(&device.to_le_bytes())
        })
        .find_map(|rom| CardRom::new(rom).ok())
        .unwrap_or_else(|| panic!("no ROM of the card {device:04x} in roms"))
}

/// `name` is what the program calls the card.
fn run_card_program(device: u16, name: &str) {
    let rom = read_card_rom(device);
    let mut machine = Machine::with_radeon(256 << 20, &read_rom("openbios-ppc"), rom).unwrap();
    machine.use_translator().unwrap();
    // As for a window. OpenBIOS would stop if it used the screen of this card.
    machine.board.use_screen();
    assert!(machine.board.set_boot_arguments("-v"));
    let start = run_until(&mut machine, "0 > ");
    assert!(!start.contains("failed"), "{start}");
    let nodes = ask(&mut machine, "dev /pci@f0000000 ls");
    assert!(nodes.contains(&format!("{name}Parent@10")), "{nodes}");
    // The bridge passes on the memory at 90000000 and at f1000000, not that at
    // f0000000, where its own registers are.
    let bridge = 0x848_u32.swap_bytes();
    machine.board.write_u32(0xf080_0000, bridge).unwrap();
    let areas = machine.board.read_u32(0xf0c0_0000).map(u32::swap_bytes);
    assert_eq!(areas, Ok(0x0200_0002));
    // The size of the list, and where its first area starts and how long it is
    let areas = ask(
        &mut machine,
        "hex \" ranges\" active-package get-package-property . u. dup 8 + l@ u. 14 + l@ u.",
    );
    assert!(areas.contains("0 48 f1000000 1000000 "), "{areas}");
    let slots = ask(
        &mut machine,
        "\" slot-names\" active-package get-package-property . u. dup l@ u. 4 + 6 type",
    );
    assert!(slots.contains("0 b 10000 SLOT-1"), "{slots}");
    let heads = ask(&mut machine, &format!("dev {name}Parent ls"));
    assert!(heads.contains(&format!("{name}_A@0")), "{heads}");
    assert!(heads.contains(&format!("{name}_B@1")), "{heads}");
    let head = ask(&mut machine, &format!("dev {name}_A .properties"));
    for property in ["driver,AAPL,MacOS,PowerPC", "EDID", "\"display\""] {
        // The properties contain parts of the ROM, so they are not shown.
        assert!(head.contains(property), "{property} is missing");
    }
    // Mac OS X's loader finds the head with the monitor here.
    let aliases = ask(&mut machine, "dev /aliases .properties");
    let screen = aliases.lines().find(|line| line.starts_with("screen "));
    let screen = screen.expect("a screen");
    assert!(screen.contains(&format!("{name}_A@0\"")), "{aliases}");
    let options = ask(&mut machine, "dev /options .properties");
    assert!(options.contains("\"-v\""), "{options}");
    // The command that Mac OS X starts with. There is no drive.
    let start = ask(&mut machine, "device-end mac-boot");
    assert!(start.contains("Trying"), "{start}");
}

/// Systems find the sound chip where the start script describes it, and see
/// that the USB controller is part of the Mac.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_knows_devices_of_the_mac() {
    let start = |script: bool| {
        let mut machine = Machine::new(256 << 20, &read_rom("openbios-ppc")).unwrap();
        machine.use_translator().unwrap();
        if !script {
            switch_script_off(&machine);
        }
        let output = run_until(&mut machine, "0 > ");
        assert!(!output.contains("failed"), "{output}");
        let nodes = ask(&mut machine, "dev /pci@f2000000/mac-io ls");
        assert_eq!(nodes.contains("davbus@14000"), script, "{nodes}");
        // Everything else is there anyway.
        assert!(nodes.contains("via-pmu@16000"), "{nodes}");
        machine
    };
    start(false);
    let mut machine = start(true);
    let chip = ask(&mut machine, "dev davbus .properties");
    assert!(chip.contains("interrupt-parent"), "{chip}");
    let sound = ask(&mut machine, "dev sound .properties");
    assert!(sound.contains("343S0184"), "{sound}");
    // The last one that Mac OS 9 needs
    assert!(sound.contains("default-monitor"), "{sound}");
    // The words of an output are in one string.
    machine
        .board
        .send_serial_input(Port::A, b"\" sound-objects\" active-package\r");
    run_until(&mut machine, " ok");
    ask(
        &mut machine,
        "get-package-property . constant len constant at",
    );
    let objects = ask(&mut machine, "at len type").replace('\0', "\n");
    let line = "output index 1 model OutputPort device-mask 2 device-match 0 port-connection 2 \
                port-type 0x6973706b\n";
    assert!(objects.contains(line), "{objects}");
    // An empty one is the last.
    assert!(objects.contains("port-type 0x73696e6a\n\n"), "{objects}");
    let nodes = ask(&mut machine, "dev / ls");
    let places = ["uni-n", "pci@", "cpus", "memory", "chosen"].map(|name| nodes.find(name));
    assert!(places.iter().all(Option::is_some), "{nodes}");
    assert_eq!(places.iter().min(), Some(&places[0]), "{nodes}");
    let usb = ask(&mut machine, "dev /pci@f2000000/usb@d .properties");
    assert!(usb.contains("usb0u048") && usb.contains("\"usb\""), "{usb}");
}

/// Both nodes are the same but for the number, who runs, and their lines, which are
/// as on a real Power Mac G4 (MDD). With one processor nothing speaks of lines.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn openbios_knows_the_second_processor() {
    let properties = |has_second: bool, node: &str| {
        let mut machine = Machine::new(256 << 20, &read_rom("openbios-ppc")).unwrap();
        machine.use_translator().unwrap();
        if has_second {
            machine.add_processor().unwrap();
        }
        let output = run_until(&mut machine, "0 > ");
        assert!(!output.contains("failed"), "{output}");
        let nodes = ask(&mut machine, "dev /cpus ls");
        assert_eq!(nodes.contains("PowerPC,G4@1"), has_second, "{nodes}");
        assert_eq!(
            nodes.matches("PowerPC,G4@").count(),
            1 + usize::from(has_second)
        );
        let text = ask(&mut machine, &format!("dev {node} .properties"));
        let count = ask(&mut machine, "dev /cpus .properties");
        assert_eq!(count.contains("#cpus"), has_second, "{count}");
        let gpio = ask(
            &mut machine,
            "\" /pci@f2000000/mac-io/gpio\" find-package drop u.",
        );
        let gpio = gpio.split_whitespace().rev().nth(1).unwrap().to_string();
        // The command comes first. More lines of a value start with spaces.
        let lines = text.lines().filter(|line| !line.contains("dev "));
        let lines = lines.filter(|line| !line.starts_with(' '));
        let lines = lines.filter_map(|line| line.trim().split_once(char::is_whitespace));
        let lines = lines.map(|(name, value)| (name.to_string(), value.trim().to_string()));
        (lines.collect::<BTreeMap<_, _>>(), gpio)
    };
    let (mut alone, _) = properties(false, "PowerPC,G4@0");
    let (mut first, gpio) = properties(true, "PowerPC,G4@0");
    let (mut second, _) = properties(true, "PowerPC,G4@1");
    let mut take = |name: &str| [&mut first, &mut second].map(|node| node.remove(name));
    let both = |one: &str, other: &str| [one, other].map(|value| Some(value.to_string()));
    assert_eq!(take("state"), both("\"running\"", "\"stopped\""));
    assert_eq!(take("reg"), both("00000000", "00000001"));
    assert_eq!(take("soft-reset"), both("71", "72"));
    assert_eq!(take("timebase-enable"), both("73", "73"));
    assert_eq!(take("gpio-parent"), both(&gpio, &gpio));
    assert_eq!(take("gpio-mask"), both("1", "1"));
    assert_eq!(take("gpio-value"), both("1", "1"));
    let [none, enable] = take("cpu-interrupt-enable");
    assert_eq!((none, enable.as_deref()), (None, Some("74")));
    // The first one goes on with the firmware's memory.
    for name in ["available", "translations"] {
        let [own, none] = take(name);
        assert!(own.is_some() && none.is_none(), "{name}");
    }
    assert_eq!(first, second);
    // Alone it has the rest, and nothing else.
    for name in ["state", "reg", "available", "translations"] {
        assert!(alone.remove(name).is_some(), "{name}");
    }
    assert_eq!(alone, first);
}

/// The idle one of two may sleep, unless the user decided about it.
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn two_processors_may_sleep_in_mac_os_x() {
    let options = |has_second: bool, given: &str| {
        let mut machine = Machine::new(256 << 20, &read_rom("openbios-ppc")).unwrap();
        machine.use_translator().unwrap();
        if has_second {
            machine.add_processor().unwrap();
        }
        assert!(machine.board.set_boot_arguments(given));
        let output = run_until(&mut machine, "0 > ");
        assert!(!output.contains("failed"), "{output}");
        // The words of an output are in one string.
        machine
            .board
            .send_serial_input(Port::A, b"dev /options \" boot-args\" active-package\r");
        run_until(&mut machine, " ok");
        ask(
            &mut machine,
            "get-package-property . constant len constant at",
        );
        let text = ask(&mut machine, "char [ emit at len type char ] emit");
        let (_, text) = text.rsplit_once('[').unwrap();
        let (text, _) = text.split_once(']').unwrap();
        text.trim_end_matches('\0').to_string()
    };
    assert_eq!(options(false, "-v debug=0x8"), "-v debug=0x8");
    assert_eq!(options(false, ""), "");
    assert_eq!(options(true, ""), " fn=1");
    assert_eq!(options(true, "-v debug=0x8"), "-v debug=0x8 fn=1");
    assert_eq!(options(true, "-v selfn=3"), "-v selfn=3 fn=1");
    for own in ["fn=0", "-v fn=0", "-v fn=0 debug=0x8"] {
        assert_eq!(options(true, own), own);
    }
    let long = "x".repeat(235);
    assert_eq!(options(true, &long), long);
}

/// A program of our own in the card's ROM, which only throws an error
#[test]
#[ignore = "needs roms/openbios-ppc"]
fn the_start_goes_on_without_the_program_of_the_card() {
    let mut rom = vec![0; 4096];
    rom[..4].copy_from_slice(&[0x55, 0xaa, 0x40, 0]);
    rom[0x18..0x24].copy_from_slice(b"\x1c\0\0\0PCIR\x02\x10\x44\x4e");
    rom[0x30] = 1;
    // start1, format, checksum, length; -1 throw; end
    let program = [
        0xf1, 8, 0, 0, 0, 0, 0, 16, 0x10, 0xff, 0xff, 0xff, 0xff, 2, 0x18, 0,
    ];
    rom[0x40..0x50].copy_from_slice(&program);
    let start = |script: bool| {
        let rom = CardRom::new(rom.clone()).unwrap();
        let mut machine = Machine::with_radeon(256 << 20, &read_rom("openbios-ppc"), rom).unwrap();
        machine.use_translator().unwrap();
        if !script {
            switch_script_off(&machine);
        }
        let mut events = Vec::new();
        let run = machine.run(100_000, |_, event| events.push(event));
        run.unwrap();
        // The user learns why there is no driver.
        assert_eq!(events.contains(&Event::StartScriptNotUsed), !script);
        run_until(&mut machine, "0 > ")
    };
    const MESSAGE: &str = "byte-load: exception caught!";
    let output = start(true);
    assert!(output.contains(MESSAGE), "{output}");
    let output = start(false);
    assert!(!output.contains(MESSAGE), "{output}");
}
