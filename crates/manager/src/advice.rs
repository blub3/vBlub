//! What probably does not work, and the same settings as a command

use crate::elsewhere::is_remote;
use crate::{Controller, Disk, Group, MacAddress, Quality, Settings, System, memory};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};
use vblub_control::files;

/// Something that would make a problem go away
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Megabytes
    SetMemory(u32),
    UseSimpleGraphics,
    /// For the network card
    TakeNewAddress,
    /// The one with this port of the computer
    RemoveForward(u16),
    /// Of this computer
    RemoveReach(u16),
    /// In the network between machines
    TakeNewNumber,
}

/// For everybody who lets a machine reach ports of this computer
pub const REACH_WARNING: &str = "Programs on this computer often ask for no password, because \
     only this computer can reach them. The machine is then one of those who can: an old system \
     that nobody repairs, which can do with these programs whatever you can.";

/// For everybody who opens forwarded ports to a network
pub const OPEN_WARNING: &str = "Every device in this network can then use these servers of the \
     machine. Old systems have known holes that nobody repairs any more, and passwords may cross \
     the network readable. Another network with the same addresses, for example in a café, counts \
     as this one. Switch it off when you do not need it any more.";

impl Fix {
    pub fn label(self) -> String {
        match self {
            Self::SetMemory(size) => format!("Set {}", memory(size)),
            Self::UseSimpleGraphics => "Use the simple card".into(),
            Self::TakeNewAddress => "Take a new address".into(),
            Self::RemoveForward(port) => format!("Do not forward {port}"),
            Self::RemoveReach(port) => format!("Do not reach {port}"),
            Self::TakeNewNumber => "Take a free address".into(),
        }
    }

    pub fn apply(self, settings: &mut Settings) {
        match self {
            Self::SetMemory(size) => settings.memory = size,
            Self::UseSimpleGraphics => settings.gpu_rom = None,
            Self::TakeNewAddress => settings.mac_address = MacAddress::random(),
            Self::RemoveReach(port) => settings.reach.retain(|own| own.here != port),
            Self::RemoveForward(port) => {
                settings.forwards.retain(|own| own.here != port);
                if settings.forwards.is_empty() {
                    settings.open_to = None;
                }
            }
            Self::TakeNewNumber => {
                if let Some(network) = &mut settings.shared_network {
                    network.number = 0;
                }
            }
        }
    }
}

/// Whether the numbers for PCI in the ROM say so. If the ROM is good at all is for
/// the machine to say. The settings of a machine from elsewhere can name anything here, and
/// nobody was asked yet.
fn is_radeon_9000(rom: &str) -> io::Result<bool> {
    if is_remote(rom) {
        return Err(io::Error::other("it is on another computer"));
    }
    let mut rom = files::open_file(Path::new(rom), File::options().read(true))?;
    let mut place = [0; 2];
    rom.seek(SeekFrom::Start(0x18))?;
    rom.read_exact(&mut place)?;
    rom.seek(SeekFrom::Start(u16::from_le_bytes(place).into()))?;
    let mut card = [0; 8];
    rom.read_exact(&mut card)?;
    Ok(card == *b"PCIR\x02\x10\x66\x49")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub text: String,
    pub fix: Fix,
}

/// The graphics card of a machine
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Graphics {
    Simple,
    Radeon9000,
    Radeon9700,
    /// The ROM, which decides about it, cannot be read, or nobody may look at it yet.
    Unknown,
}

impl Graphics {
    /// For the end of a list
    pub fn label(self) -> &'static str {
        match self {
            Self::Simple => "simple graphics",
            Self::Radeon9000 => "Radeon 9000 Pro",
            Self::Radeon9700 => "Radeon 9700",
            Self::Unknown => "Radeon",
        }
    }
}

impl Settings {
    /// Looks into the ROM, but only if the machine is the person's, see
    /// [`crate::Library::is_theirs`]. Somebody else can have named any file.
    pub fn graphics(&self, is_theirs: bool) -> Graphics {
        let rom = self.gpu_rom.as_deref();
        match rom.map(|rom| is_theirs.then(|| is_radeon_9000(rom))) {
            None => Graphics::Simple,
            Some(Some(Ok(true))) => Graphics::Radeon9000,
            Some(Some(Ok(false))) => Graphics::Radeon9700,
            Some(Some(Err(_)) | None) => Graphics::Unknown,
        }
    }

    /// The machine can start with these settings, but its system may not like
    /// them. `others` are the settings of all other machines. `is_theirs` as in
    /// [`Self::graphics`]
    pub fn warnings<'a>(
        &self,
        others: impl IntoIterator<Item = &'a Self>,
        is_theirs: bool,
    ) -> Vec<Warning> {
        let mut warnings = Vec::new();
        let mut warn = |text: String, fix| warnings.push(Warning { text, fix });
        let system = self.system.label();
        if self.system == System::MacOsX && self.memory < 512 {
            let text = format!(
                "{system} 10.5 needs at least {} of memory, and 10.4 at least {}.",
                memory(512),
                memory(256)
            );
            warn(text, Fix::SetMemory(512));
        }
        if self.system == System::MacOs9 {
            if self.memory > 1536 {
                let text = format!("{system} can use at most {} of memory.", memory(1536));
                warn(text, Fix::SetMemory(1536));
            }
            // Nobody looks at a ROM on another computer or of a stranger, so it can be that
            // of a Radeon 9000.
            let is_unseen = !is_theirs || self.gpu_rom.as_deref().is_some_and(is_remote);
            let has_driver = matches!(
                self.graphics(is_theirs),
                Graphics::Simple | Graphics::Radeon9000
            );
            if !has_driver && !is_unseen {
                let text = format!("{system} has no driver for the Radeon 9700.");
                warn(text, Fix::UseSimpleGraphics);
            }
        }
        let others: Vec<_> = others.into_iter().filter(|other| !other.template).collect();
        for port in self.forwards.iter().map(|forward| forward.here) {
            let has_port = |other: &&&Self| other.forwards.iter().any(|own| own.here == port);
            if let Some(other) = others.iter().find(has_port) {
                let text = format!(
                    "Port {port} of this computer also leads to {}. Only the one that starts first \
                     gets it.",
                    other.name
                );
                warn(text, Fix::RemoveForward(port));
            }
            let reaches = |other: &&&Self| other.reach.iter().any(|own| own.here == port);
            if let Some(other) = others.iter().find(reaches) {
                let text = format!(
                    "{} uses port {port} of this computer, so it would reach this machine, too.",
                    other.name
                );
                warn(text, Fix::RemoveForward(port));
            }
        }
        for port in self.reach.iter().map(|reach| reach.here) {
            let has_port = |other: &&&Self| other.forwards.iter().any(|own| own.here == port);
            if let Some(other) = others.iter().find(has_port) {
                let text = format!(
                    "Port {port} of this computer leads to {}, so this machine would reach it, too.",
                    other.name
                );
                warn(text, Fix::RemoveReach(port));
            }
        }
        if let Some(own) = &self.shared_network
            && let Some(address) = own.address()
        {
            let has_number = |other: &&&Self| {
                let network = other.shared_network.as_ref();
                network.is_some_and(|other| other.is_same(own) && other.number == own.number)
            };
            if let Some(other) = others.iter().find(has_number) {
                let text = format!(
                    "{} also gets the address {address} in this network.",
                    other.name
                );
                warn(text, Fix::TakeNewNumber);
            }
        }
        let same_card = |other: &&&Self| other.mac_address == self.mac_address;
        if let Some(other) = others.iter().find(same_card) {
            let text = format!("{} has a network card with the same address.", other.name);
            warn(text, Fix::TakeNewAddress);
        }
        warnings
    }

    /// The options that make these settings from `old` ones, or from those of a
    /// new machine
    fn options(&self, old: Option<&Self>) -> Vec<String> {
        let mut words = Vec::new();
        // The option for a value, and the one for none
        let mut file =
            |option: &str, none: &str, new: Option<&str>, old: Option<Option<&str>>| match new {
                _ if old == Some(new) => {}
                Some(new) => words.extend([option.into(), new.into()]),
                None if old.is_some() => words.push(none.into()),
                None => {}
            };
        let get = |value: fn(&Self) -> Option<&str>| (value(self), old.map(value));
        let (new, before) = get(|settings| Some(&settings.firmware));
        file("--firmware", "", new, before);
        let (new, before) = get(|settings| Some(settings.system.name()));
        file("--system", "", new, before);
        let (new, before) = get(|settings| settings.dvd.as_deref());
        file("--dvd", "--no-dvd", new, before);
        let (new, before) = get(|settings| settings.boot_arguments.as_deref());
        file("--boot-args", "--no-boot-args", new, before);
        let (new, before) = get(|settings| settings.gpu_rom.as_deref());
        file("--gpu-rom", "--no-gpu-rom", new, before);
        let (new, before) = get(|settings| Some(settings.network.name()));
        file("--network", "", new, before);
        if let Some(network) = &self.shared_network {
            let before = old.and_then(|old| old.shared_network.as_ref());
            if before.is_none_or(|before| before.name != network.name) {
                file("--network-name", "", Some(&network.name), None);
            }
            let number = network.number.to_string();
            if before.is_some_and(|before| before.number != network.number) && network.number != 0 {
                file("--network-number", "", Some(&number), None);
            }
        }
        let (new, before) = get(|settings| Some(settings.quality.name()));
        if old.is_some() || self.quality != Quality::Full {
            file("--quality", "", new, before);
        }
        let (new, before) = get(|settings| settings.shared_folder.as_deref());
        file("--share", "--no-share", new, before);
        let (new, before) = get(|settings| Some(settings.sound.name()));
        file("--sound", "", new, before);
        let (new, before) = get(|settings| Some(settings.controller.name()));
        if old.is_some() || self.controller != Controller::None {
            file("--controller", "", new, before);
        }
        let (new, before) = get(|settings| Some(settings.processor.name()));
        file("--processor", "", new, before);
        let (new, before) = get(|settings| Some(settings.priority.name()));
        file("--priority", "", new, before);
        let (new, before) = get(|settings| settings.group.as_ref().map(|group| &*group.name));
        file("--group", "--no-group", new, before);
        if let Some(group) = &self.group {
            let none = Group::new("");
            let before = old.and_then(|old| old.group.as_ref()).unwrap_or(&none);
            if group.place != before.place {
                words.extend(["--place".into(), group.place.to_string()]);
            }
            if group.head_start != before.head_start {
                words.extend(["--head-start".into(), group.head_start.to_string()]);
            }
        }
        let before = old.map_or(&[][..], |old| &old.forwards);
        if before != self.forwards {
            if !before.is_empty() {
                words.push("--no-forwards".into());
            }
            for forward in &self.forwards {
                words.extend(["--forward".into(), forward.to_string()]);
            }
        }
        let before = old.map_or(&[][..], |old| &old.reach);
        if before != self.reach {
            if !before.is_empty() {
                words.push("--no-reach".into());
            }
            for reach in &self.reach {
                words.extend(["--reach".into(), reach.to_string()]);
            }
        }
        if old.and_then(|old| old.addresses.as_ref()) != self.addresses.as_ref() {
            match &self.addresses {
                // This forgets the others.
                Some(own) => {
                    words.extend(["--address".into(), own.machine.to_string()]);
                    if let Some(router) = own.router {
                        words.extend(["--router".into(), router.to_string()]);
                    }
                    for server in &own.name_servers {
                        words.extend(["--name-server".into(), server.to_string()]);
                    }
                }
                None => words.push("--no-address".into()),
            }
        }
        if old.and_then(|old| old.open_to) != self.open_to {
            match self.open_to {
                Some(network) => words.extend(["--open-to".into(), network.to_string()]),
                None => words.push("--not-open".into()),
            }
        }
        if old.is_none_or(|old| old.memory != self.memory) {
            words.extend(["--memory".into(), self.memory.to_string()]);
        }
        if old.is_some_and(|old| old.mac_address != self.mac_address) {
            words.extend(["--mac".into(), self.mac_address.to_string()]);
        }
        if old.map_or(self.locked, |old| old.locked != self.locked) {
            words.push(if self.locked { "--lock" } else { "--unlock" }.into());
        }
        if self.usb_ports != old.is_some_and(|old| old.usb_ports) {
            let has = self.usb_ports;
            words.push(if has { "--usb-ports" } else { "--no-usb-ports" }.into());
        }
        words
    }

    /// The words of a command that makes another machine like this. The address
    /// of the network card, the size of the disk, a second disk and one of this
    /// computer are not in it.
    pub fn create_command(&self) -> Vec<String> {
        let mut words = vec!["create".into(), self.name.clone()];
        words.extend(self.options(None));
        match self.disk {
            Disk::None => words.push("--no-disk".into()),
            Disk::Growing => {}
            Disk::Fixed => words.push("--fixed-disk".into()),
        }
        words
    }

    /// What was different at the time of a snapshot, whose settings are `then`.
    /// Going back does not change these.
    pub fn differences(&self, then: &Self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut compare = |what: &str, now: String, then: String| {
            if now != then {
                lines.push(format!("{what} was {then} then, now {now}"));
            }
        };
        let or = |value: &Option<String>, none: &str| value.clone().unwrap_or(none.into());
        compare("the memory", memory(self.memory), memory(then.memory));
        let [now, before] = [self, then].map(|settings| settings.processor.name().into());
        compare("the processor", now, before);
        compare("the firmware", self.firmware.clone(), then.firmware.clone());
        let simple = "the simple card";
        compare(
            "the graphics card",
            or(&self.gpu_rom, simple),
            or(&then.gpu_rom, simple),
        );
        compare("the disc", or(&self.dvd, "none"), or(&then.dvd, "none"));
        let [now, before] = [self, then].map(|settings| {
            let disk = settings.real_disk.as_ref();
            disk.map_or("none".into(), ToString::to_string)
        });
        compare("the disk of this computer", now, before);
        let [now, before] = [self, then].map(|settings| or(&settings.boot_arguments, "none"));
        compare("the arguments for the system", now, before);
        let [now, before] = [self, then].map(Self::network_text);
        compare("the network", now, before);
        let [now, before] = [self, then].map(Self::forwards_text);
        compare("the list of forwarded ports", now, before);
        let [now, before] = [self, then].map(Self::reach_text);
        compare("the list of ports of this computer", now, before);
        let [now, before] = [self, then].map(Self::addresses_text);
        compare("the addresses", now, before);
        let [now, before] = [self, then].map(|settings| settings.quality.name().into());
        compare("the quality of the connection", now, before);
        let [now, before] = [self, then].map(Self::open_text);
        compare("the network that they are open to", now, before);
        let [now, before] = [self, then].map(|settings| or(&settings.shared_folder, "none"));
        compare("the shared folder", now, before);
        let [now, before] = [self, then].map(|settings| settings.mac_address.to_string());
        compare("the address of the network card", now, before);
        let [now, before] = [self, then].map(|settings| settings.sound.name().into());
        compare("the sound", now, before);
        let [now, before] = [self, then].map(|settings| settings.controller.name().into());
        compare("the game controller", now, before);
        let yes_or_no = |settings: &Self| if settings.usb_ports { "yes" } else { "no" };
        let [now, before] = [self, then].map(|settings| yes_or_no(settings).into());
        compare("ports for USB devices of this computer", now, before);
        let [now, before] = [self, then].map(|settings| settings.priority.name().into());
        compare("the priority", now, before);
        lines
    }

    /// With its name and the address there, if it is one between machines
    pub fn network_text(&self) -> String {
        let mut text = self.network.name().to_string();
        if let Some(network) = &self.shared_network {
            text = format!("{text} {:?}", network.name);
            if let Some(address) = network.address() {
                text = format!("{text}, {address}");
            }
        }
        text
    }

    pub fn forwards_text(&self) -> String {
        let forwards: Vec<_> = self.forwards.iter().map(ToString::to_string).collect();
        if forwards.is_empty() {
            "none".into()
        } else {
            forwards.join(" ")
        }
    }

    pub fn reach_text(&self) -> String {
        let reach: Vec<_> = self.reach.iter().map(ToString::to_string).collect();
        if reach.is_empty() {
            "none".into()
        } else {
            reach.join(" ")
        }
    }

    pub fn addresses_text(&self) -> String {
        let Some(own) = &self.addresses else {
            return "automatic".into();
        };
        let mut text = own.machine.to_string();
        if let Some(router) = own.router {
            text += &format!(", router {router}");
        }
        for server in &own.name_servers {
            text += &format!(", name server {server}");
        }
        text
    }

    pub fn open_text(&self) -> String {
        self.open_to
            .map_or("none".into(), |network| network.to_string())
    }

    /// The words of the command that changes a machine from `old` to this
    pub fn change_command(&self, old: &Self) -> Vec<String> {
        let mut words = vec!["change".into(), old.name.clone()];
        if self.name != old.name {
            words.extend(["--name".into(), self.name.clone()]);
        }
        words.extend(self.options(Some(old)));
        words
    }
}

/// Writes words so that a shell of this system reads them as they are.
pub fn shell_line<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    let words: Vec<_> = words.into_iter().map(quote).collect();
    words.join(" ")
}

fn quote(word: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "/._-+=:,@".contains(c);
    if !word.is_empty()
        && word
            .chars()
            .all(|c| is_plain(c) || cfg!(windows) && c == '\\')
    {
        word.into()
    } else if cfg!(windows) {
        format!("\"{}\"", word.replace('"', "\\\""))
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Forward, Network, Priority, Processor, SharedNetwork, Sound};

    fn example() -> Settings {
        Settings {
            name: "Leopard".into(),
            system: System::MacOsX,
            locked: false,
            template: false,
            discards_changes: false,
            firmware: "/rom".into(),
            memory: 1024,
            processor: Processor::default(),
            disk: Disk::Growing,
            second_disk: Disk::None,
            real_disk: None,
            network: Network::Isolated,
            quality: Quality::Full,
            addresses: None,
            reach: vec![],
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            shared_network: None,
            mac_address: MacAddress::random(),
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            priority: Priority::Normal,
            dvd: None,
            boot_arguments: None,
            gpu_rom: None,
            group: None,
        }
    }

    #[test]
    fn differences_are_named() {
        let now = example();
        assert!(now.differences(&now).is_empty());
        let then = Settings {
            name: "Old name".into(),
            memory: 512,
            gpu_rom: Some("/card".into()),
            real_disk: Some(crate::settings::ChosenDisk {
                model: "Old Disk".into(),
                serial: None,
                size: 40_020_664_320,
            }),
            ..now.clone()
        };
        assert_eq!(
            now.differences(&then),
            [
                "the memory was 512 MB then, now 1 GB",
                "the graphics card was /card then, now the simple card",
                "the disk of this computer was Old Disk (40.0 GB) then, now none"
            ]
        );
    }

    #[test]
    fn the_shared_folder_is_part_of_the_command() {
        let old = example();
        let new = Settings {
            shared_folder: Some("/for it".into()),
            ..old.clone()
        };
        let words = |new: &Settings, old| new.change_command(old).join(" ");
        assert_eq!(words(&new, &old), "change Leopard --share /for it");
        assert_eq!(words(&old, &new), "change Leopard --no-share");
        assert_eq!(
            new.differences(&old),
            ["the shared folder was none then, now /for it"]
        );
    }

    #[test]
    fn the_processor_is_part_of_the_command() {
        let old = example();
        let mut new = old.clone();
        new.processor = Processor::Ppc7400;
        let words = new.change_command(&old).join(" ");
        assert_eq!(words, "change Leopard --processor 7400");
        assert_eq!(
            new.differences(&old),
            ["the processor was 7455 then, now 7400"]
        );
    }

    #[test]
    fn priority_is_part_of_the_command() {
        let old = example();
        let mut new = old.clone();
        new.priority = Priority::Lowest;
        let words = new.change_command(&old).join(" ");
        assert_eq!(words, "change Leopard --priority lowest");
        assert_eq!(
            new.differences(&old),
            ["the priority was normal then, now lowest"]
        );
    }

    #[test]
    fn commands_replace_all_forwards() {
        let mut old = example();
        old.network = Network::Nat;
        let mut new = old.clone();
        new.forwards = ["8080:80", "2222:22"]
            .map(|text| text.parse().unwrap())
            .into();
        let words = new.change_command(&old).join(" ");
        assert_eq!(words, "change Leopard --forward 8080:80 --forward 2222:22");
        let words = new.create_command().join(" ");
        assert!(
            words.contains("--forward 8080:80 --forward 2222:22"),
            "{words}"
        );
        old.forwards = new.forwards.split_off(1);
        let words = new.change_command(&old).join(" ");
        assert_eq!(words, "change Leopard --no-forwards --forward 8080:80");
        assert_eq!(
            new.differences(&old),
            ["the list of forwarded ports was 2222:22 then, now 8080:80"]
        );
    }

    #[test]
    fn commands_choose_networks() {
        let old = example();
        let mut new = old.clone();
        new.network = Network::Between;
        new.shared_network = Some(SharedNetwork::new("My office"));
        let change = "change Leopard --network between --network-name My office";
        assert_eq!(new.change_command(&old).join(" "), change);
        let mut numbered = new.clone();
        numbered.shared_network.as_mut().unwrap().number = 7;
        // The number of a new machine is chosen there.
        assert_eq!(numbered.change_command(&old).join(" "), change);
        let words = numbered.change_command(&new).join(" ");
        assert_eq!(words, "change Leopard --network-number 7");
        assert_eq!(
            numbered.differences(&old),
            ["the network was isolated then, now between \"My office\", 10.0.3.7"]
        );

        let mut other = numbered.clone();
        other.name = "Tiger".into();
        other.mac_address = MacAddress::random();
        other.shared_network.as_mut().unwrap().name = "my OFFICE".into();
        let warnings = numbered.warnings([&other], true);
        let warning = warnings
            .iter()
            .find(|warning| warning.fix == Fix::TakeNewNumber);
        let text = &warning.unwrap().text;
        assert_eq!(
            text,
            "Tiger also gets the address 10.0.3.7 in this network."
        );
        Fix::TakeNewNumber.apply(&mut numbered);
        assert_eq!(numbered.shared_network, new.shared_network);
        other.shared_network.as_mut().unwrap().name = "Home".into();
        numbered.shared_network.as_mut().unwrap().number = 7;
        assert!(numbered.warnings([&other], true).is_empty());
    }

    #[test]
    fn each_problem_has_a_way_out() {
        let other = example();
        assert_eq!(example().warnings([&other], true), []);
        let bad = |change: fn(&mut Settings)| {
            let mut settings = example();
            change(&mut settings);
            settings
        };
        let mut same = example();
        same.mac_address = other.mac_address;
        let mut other = other;
        let forward = Forward {
            here: 8080,
            machine: 80,
        };
        (other.network, other.forwards) = (Network::Nat, vec![forward]);
        for (mut settings, part) in [
            (bad(|s| s.memory = 511), "10.5 needs at least 512 MB"),
            (bad(|s| s.memory = 1), "10.4 at least 256 MB"),
            (
                bad(|s| (s.system, s.memory) = (System::MacOs9, 2048)),
                "at most 1.5 GB",
            ),
            (
                bad(|s| (s.system, s.gpu_rom) = (System::MacOs9, Some("/rom".into()))),
                "no driver",
            ),
            (same, "same address"),
            (
                bad(|s| {
                    let forwards = ["2222:22", "8080:8080"].map(|text| text.parse().unwrap());
                    (s.network, s.forwards) = (Network::Nat, forwards.into());
                }),
                "Port 8080",
            ),
            (
                bad(|s| (s.network, s.reach) = (Network::Host, vec!["8080".parse().unwrap()])),
                "leads to Leopard",
            ),
        ] {
            let warnings = settings.warnings([&other], true);
            assert_eq!(warnings.len(), 1, "{part}");
            assert!(warnings[0].text.contains(part), "{}", warnings[0].text);
            warnings[0].fix.apply(&mut settings);
            assert_eq!(settings.warnings([&other], true), [], "{part}");
        }
        // The other way round, too
        let mut reaches = example();
        (reaches.network, reaches.reach) = (Network::Host, vec!["8080".parse().unwrap()]);
        let warnings = other.warnings([&reaches], true);
        let fix = Fix::RemoveForward(8080);
        assert!(warnings.iter().any(|one| one.fix == fix), "{warnings:?}");
        let unknown = bad(|s| (s.system, s.memory) = (System::Other, 1));
        assert_eq!(unknown.warnings([], true), []);
    }

    #[test]
    fn mac_os_9_knows_the_radeon_9000() {
        let name = format!("vblub-advice-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let settings = Settings {
            system: System::MacOs9,
            memory: 512,
            gpu_rom: Some(path.to_str().unwrap().into()),
            ..example()
        };
        let mut rom = [0; 0x28];
        rom[0x18] = 0x20;
        assert_eq!(settings.graphics(true), Graphics::Unknown);
        for (card, warnings, graphics) in [
            (b"\x66\x49", 0, Graphics::Radeon9000),
            (b"\x44\x4e", 1, Graphics::Radeon9700),
        ] {
            rom[0x20..0x26].copy_from_slice(b"PCIR\x02\x10");
            rom[0x26..].copy_from_slice(card);
            std::fs::write(&path, rom).unwrap();
            assert_eq!(settings.warnings([], true).len(), warnings);
            assert_eq!(settings.graphics(true), graphics);
        }
        // One on another computer is not opened. Here, both paths are the same file.
        let start = if cfg!(windows) { r"\\?\" } else { "/" };
        let remote = Settings {
            gpu_rom: Some(format!("{start}{}", path.to_str().unwrap())),
            ..settings
        };
        assert_eq!(remote.graphics(true), Graphics::Unknown);
        assert_eq!(remote.warnings([], true), []);
        std::fs::remove_file(&path).unwrap();
    }

    /// Whoever looked at it waited for ever.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_no_rom() {
        let name = format!("vblub-advice-pipe-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        let settings = Settings {
            gpu_rom: Some(path.to_str().unwrap().into()),
            ..example()
        };
        let (answer, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || answer.send(settings.graphics(true)));
        let patience = std::time::Duration::from_secs(20);
        let graphics = answers.recv_timeout(patience);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(graphics, Ok(Graphics::Unknown));
    }

    #[test]
    fn words_survive_a_shell() {
        let line = shell_line(["change", "My Mac", "-v", ""]);
        if cfg!(windows) {
            assert_eq!(line, r#"change "My Mac" -v """#);
        } else {
            assert_eq!(line, "change 'My Mac' -v ''");
            assert_eq!(quote("it's $1"), r"'it'\''s $1'");
        }
    }
}
