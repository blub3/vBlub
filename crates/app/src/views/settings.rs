//! The settings of a machine: which ones are shown, and how they change

use super::{Actions, disk_words, disks, network, new, power_button, share, usb, viewers};
use crate::{
    model::{Action, Draft, Editable, FileFor, Machine, Model, Power, larger_sizes},
    style::{self, Kind},
};
use egui::{Align, Label, Layout, RichText, TextEdit, Ui};
use vblub_manager::{
    ChosenDisk, Controller, Disk, MAX_FORWARDS, MAX_HEAD_START, MAX_PLACE, Near, Network,
    OPEN_WARNING, Priority, RealDisk, Settings, System, disk_size,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
    Name,
    System,
    Group,
    Place,
    HeadStart,
    Memory,
    Processor,
    Firmware,
    BootArguments,
    Sound,
    Controller,
    Priority,
    UsbDevices,
    HardDisk,
    SecondDisk,
    RealDisk,
    Disc,
    Radeon,
    Connection,
    Reach,
    Forwards,
    OpenToHome,
    NetworkName,
    OwnAddresses,
    Quality,
    Address,
    SharedFolder,
    Viewers,
}

const SECTIONS: [(&str, &[Setting]); 8] = [
    (
        "General",
        &[
            Setting::Name,
            Setting::System,
            Setting::Group,
            Setting::Place,
            Setting::HeadStart,
        ],
    ),
    (
        "Hardware",
        &[
            Setting::Memory,
            Setting::Sound,
            Setting::Controller,
            Setting::Firmware,
            Setting::BootArguments,
            Setting::Processor,
            Setting::Priority,
        ],
    ),
    (usb::TITLE, &[Setting::UsbDevices]),
    (
        "Drives",
        &[
            Setting::HardDisk,
            Setting::SecondDisk,
            Setting::RealDisk,
            Setting::Disc,
        ],
    ),
    ("Graphics", &[Setting::Radeon]),
    (
        "Network",
        &[
            Setting::Connection,
            Setting::Reach,
            Setting::Forwards,
            Setting::OpenToHome,
            Setting::NetworkName,
            Setting::OwnAddresses,
            Setting::Quality,
            Setting::Address,
        ],
    ),
    ("Shared folder", &[Setting::SharedFolder]),
    ("Network", &[Setting::Viewers]),
];

impl Setting {
    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::System => "System",
            Self::Group => "Group",
            Self::Place => "Place in the group",
            Self::HeadStart => "Head start",
            Self::Memory => "Memory",
            Self::Processor => "Processor",
            Self::Firmware => "Firmware",
            Self::BootArguments => "Boot arguments",
            Self::Sound => "Sound",
            Self::Controller => "Game controller",
            Self::Priority => "Priority",
            Self::UsbDevices => usb::TITLE,
            Self::HardDisk => "Hard disk",
            Self::SecondDisk => "Second hard disk",
            Self::RealDisk => "Disk of this computer",
            Self::Disc => "CD or DVD",
            Self::Radeon => "Radeon",
            Self::Connection => "Connection",
            Self::Reach => "Ports of this computer",
            Self::OwnAddresses => "Address and names",
            Self::Quality => "Quality of the connection",
            Self::Forwards => "Forwarded ports",
            Self::OpenToHome => "Open to my home network",
            Self::NetworkName => "Name of the network",
            Self::Address => "Address of the card",
            Self::SharedFolder => "Shared folder",
            Self::Viewers => "Screen for VNC viewers",
        }
    }

    /// Other words that people may look for, in small letters
    fn words(self) -> &'static str {
        match self {
            Self::Name => "",
            Self::Connection => "cable nat isolated online between host localhost",
            Self::Reach => "host localhost server tcp reach",
            Self::OwnAddresses => "ip dhcp router gateway dns name server",
            Self::Quality => "speed slow modem isdn dsl wi-fi delay loss",
            Self::Forwards => "nat server localhost tcp web ssh sharing",
            Self::OpenToHome => "forwarded ports nat lan wi-fi others range",
            Self::NetworkName => "between sharing switch lan",
            Self::System => "mac os x leopard tiger mac os 9",
            Self::Group | Self::Place | Self::HeadStart => "start order wait delay",
            Self::Memory => "ram megabytes",
            Self::Processor => "cpu g4 powerpc 7400 7455 mac os 9.1",
            Self::Firmware => "rom openbios",
            Self::BootArguments => "parameters verbose nvram",
            Self::Priority => "nice speed slow background processor cpu core",
            Self::Sound => "audio speakers volume mute music",
            Self::Controller => "gamepad joystick joypad games usb bluetooth",
            Self::UsbDevices => "stick disk drive ports hand over",
            Self::HardDisk | Self::SecondDisk => {
                "drive image storage check damage repair space larger"
            }
            Self::RealDisk => "real hard drive usb adapter old mac external stick",
            Self::Disc => "disc disk cd-rom drive image iso install",
            Self::Radeon => "gpu video card ati 9700 9000 3d",
            Self::Address => "mac ethernet clone",
            Self::Viewers => "remote desktop sharing password ssh tunnel port",
            Self::SharedFolder => "finder chooser appleshare afp copy move transfer exchange",
        }
    }

    fn is_essential(self) -> bool {
        matches!(
            self,
            Self::Name
                | Self::System
                | Self::Memory
                | Self::Sound
                | Self::HardDisk
                | Self::Disc
                | Self::Connection
                | Self::Reach
                | Self::NetworkName
        )
    }

    /// Whether it has a meaning with the others as they are
    fn applies(self, draft: &Draft, saved: &Settings) -> bool {
        match self {
            Self::Place | Self::HeadStart => !draft.group.trim().is_empty(),
            Self::SecondDisk => saved.disk != Disk::None,
            Self::Reach => draft.network == Network::Host,
            Self::OwnAddresses => draft.network.can_share(),
            Self::Quality => draft.network != Network::None,
            Self::Forwards => draft.network.can_forward(),
            Self::OpenToHome => draft.network == Network::Nat && !draft.forwards.is_empty(),
            Self::NetworkName => draft.network == Network::Between,
            Self::Viewers | Self::UsbDevices => !saved.template,
            _ => true,
        }
    }

    fn can_change(self, editable: Editable) -> bool {
        match editable {
            Editable::All => true,
            Editable::Name => matches!(
                self,
                Self::Name | Self::System | Self::Group | Self::Place | Self::HeadStart
            ),
            Editable::Disc => self == Self::Disc,
            Editable::Locked | Editable::Template | Editable::Nothing => false,
        }
    }

    fn help(self, draft: &Draft, saved: &Settings) -> &'static str {
        match self {
            Self::Name | Self::Memory | Self::UsbDevices => "",
            Self::System => match draft.system {
                System::MacOs9 => {
                    "For warnings about what does not suit it. The clock of the machine shows the \
                     local time, as Classic Mac OS expects."
                }
                _ => {
                    "For warnings about what does not suit it, and for the clock of the machine: \
                     only Classic Mac OS expects the local time there."
                }
            },
            Self::Group => "Machines with the same group start one after the other.",
            Self::Place => "Lower ones start first.",
            Self::HeadStart => "How long the next machine of the group waits for this one",
            Self::Processor => new::PROCESSOR_HELP,
            Self::Firmware => "It is only read.",
            Self::BootArguments => {
                "For the system, for example -v to see its messages while it starts"
            }
            Self::Sound => new::sound_help(draft.sound),
            Self::Controller => match draft.controller {
                Controller::None => "A controller of this computer does nothing in the machine.",
                Controller::Keys => {
                    "For every game. Cross and left stick: arrows. The four buttons, from below \
                     to the right: Space, Option, Shift, Command. At the shoulders: Tab, Control, \
                     Z, X. In the middle: Escape and Return."
                }
                Controller::Gamepad => {
                    "The machine has a gamepad on its USB, which does what the controller of this \
                     computer does. For games that know one"
                }
            },
            Self::Priority => match draft.priority {
                Priority::Normal => "Like the other programs of this computer",
                Priority::Low => "If this computer is too busy, other programs come first.",
                Priority::Lowest => {
                    "The machine only gets what all other programs leave. It can become very slow."
                }
            },
            Self::HardDisk => match saved.disk {
                Disk::None => "This machine was created without one.",
                disk => disk_help(disk),
            },
            Self::SecondDisk => match saved.second_disk {
                Disk::None => "Is empty until the system erases it, for example with Disk Utility",
                disk => disk_help(disk),
            },
            Self::RealDisk => {
                "For example the hard disk of an old Mac on an adapter. The machine finds it as \
                 one more hard disk. vBlub never writes to it: what the machine changes there is \
                 forgotten when it is switched off. This computer must not use the disk meanwhile."
            }
            Self::Disc => {
                "The image is only read. If the system uses the disc, eject it there first."
            }
            Self::Radeon => {
                "The Radeon needs the contents of its ROM, which is only read; without them, the \
                 machine has a simple card. The ROM decides which one it is: a Radeon 9700, or a \
                 Radeon 9000 Pro. Mac OS 9 has a driver only for the 9000 Pro."
            }
            Self::Connection => match draft.network {
                Network::None => "No cable is connected.",
                Network::Isolated => "The machine gets an address, but there is nothing to reach.",
                Network::Between => {
                    "The machine reaches other machines in the same network, but neither the \
                     internet nor this computer. All of them run on this computer."
                }
                Network::Host => {
                    "The machine reaches the ports of this computer that you list below, and \
                     nothing else: no internet, no neighbours and no names."
                }
                Network::Nat if !draft.forwards.is_empty() && draft.is_open => {
                    "The machine reaches the internet, but neither this computer nor its \
                     neighbours. This computer and your home network reach the machine, by the \
                     forwarded ports. It uses this computer's connection, including a VPN."
                }
                Network::Nat if !draft.forwards.is_empty() => {
                    "The machine reaches the internet, but neither this computer nor its \
                     neighbours. Only this computer reaches the machine, by the forwarded ports. \
                     It uses this computer's connection, including a VPN."
                }
                Network::Nat => {
                    "The machine reaches the internet, but neither this computer nor its \
                     neighbours. Nobody reaches the machine. It uses this computer's connection, \
                     including a VPN."
                }
            },
            Self::Reach => {
                "Programs on this computer that the machine may use, for example a web server that \
                 you are writing. Without a port in this list, it reaches none."
            }
            Self::OwnAddresses if draft.has_addresses => {
                "vBlub gives these to the machine, and is the router and the name servers there. The \
                 shared folder keeps its address, 10.0.2.4. A machine that somebody set up by hand \
                 needs the same there."
            }
            Self::OwnAddresses => "The machine gets both by itself (DHCP).",
            Self::Quality => network::quality_help(draft.quality),
            Self::Forwards => {
                "They lead from this computer to servers in the machine. Every program and user of \
                 this computer can use them, and web pages in a browser can try to. Old servers \
                 have known holes."
            }
            Self::OpenToHome => {
                "Without this, only this computer can use the forwarded ports. They are never open \
                 to the internet, and closed while this computer is in another network."
            }
            Self::NetworkName if cfg!(windows) => {
                "Machines with the same name here see each other, like Macs on one cable. At most \
                 16 can run in one network. Whoever can read the folder of your machines can \
                 join, too."
            }
            Self::NetworkName => {
                "Machines with the same name here see each other, like Macs on one cable. At most \
                 16 can run in one network."
            }
            Self::Address => {
                "The system knows its network card by this address, which looks like \
                 02:12:34:56:78:9a. After a change, it sees a new card: set the network up there \
                 once. In Mac OS X, open System Preferences and click Network. Select the old \
                 card, which is “Not Connected”, click the “−” button, then Apply. Machines that \
                 run at the same time need different addresses."
            }
            Self::SharedFolder => share::HELP,
            Self::Viewers => "",
        }
    }

    /// Whether it has all words that somebody looks for, in small letters
    fn matches(self, section: &str, query: &str, draft: &Draft, saved: &Settings) -> bool {
        let label = self.label();
        let help = self.help(draft, saved);
        let words = self.words();
        let text = format!("{section} {label} {help} {words}").to_lowercase();
        query.split_whitespace().all(|word| text.contains(word))
    }

    fn show(
        self,
        ui: &mut Ui,
        label: egui::Id,
        draft: &mut Draft,
        saved: &Settings,
        actions: &mut Actions,
    ) {
        match self {
            Self::Name => _ = style::text_field(ui, &mut draft.name, label),
            Self::System => {
                let short = [
                    (System::MacOsX, "Mac OS X"),
                    (System::MacOs9, "Classic Mac OS"),
                    (System::Other, "Other"),
                ];
                style::choice(ui, &mut draft.system, &short);
            }
            Self::Group => _ = style::text_field(ui, &mut draft.group, label),
            Self::Place => {
                let range = [1, MAX_PLACE, 1];
                style::stepper(ui, &mut draft.place, self.label(), "", range);
            }
            Self::HeadStart => {
                let range = [0, MAX_HEAD_START, 5];
                let value = &mut draft.head_start;
                style::stepper(ui, value, self.label(), " seconds", range);
            }
            Self::Memory => new::memory_choice(ui, &mut draft.memory),
            Self::Processor => new::processor_choice(ui, &mut draft.processor),
            Self::Firmware => {
                let path = Some(draft.firmware.as_str());
                let purpose = FileFor::Firmware;
                new::file_choice(ui, path, "", "Choose firmware…", purpose, actions);
            }
            Self::BootArguments => {
                let options = [(false, "As the system set them"), (true, "These")];
                style::choice(ui, &mut draft.passes_boot_arguments, &options);
                if draft.passes_boot_arguments {
                    style::text_field(ui, &mut draft.boot_arguments, label);
                }
            }
            Self::Sound => new::sound_choice(ui, &mut draft.sound),
            Self::Controller => {
                let kinds = [
                    (Controller::None, "Off"),
                    (Controller::Keys, "Presses keys"),
                    (Controller::Gamepad, "Gamepad"),
                ];
                style::choice(ui, &mut draft.controller, &kinds);
            }
            Self::Priority => {
                let kinds = [
                    (Priority::Normal, "Normal"),
                    (Priority::Low, "Low"),
                    (Priority::Lowest, "Lowest"),
                ];
                style::choice(ui, &mut draft.priority, &kinds);
            }
            Self::HardDisk => {
                let name = saved.disk.file().unwrap_or("-");
                ui.add_space(10.0);
                style::file_name(ui, name);
            }
            // It is not one of the settings that get saved.
            Self::SecondDisk => {}
            // It needs to know the disks.
            Self::RealDisk => {}
            Self::Disc => {
                let path = draft.dvd.as_deref();
                let purpose = FileFor::Dvd;
                new::file_choice(ui, path, "No disc", "Choose disc…", purpose, actions);
                if draft.dvd.is_some() && style::button(ui, Kind::Quiet, "Remove disc").clicked() {
                    draft.dvd = None;
                }
            }
            Self::Radeon => {
                let path = draft.gpu_rom.as_deref();
                let missing = "Simple graphics card";
                let purpose = FileFor::GpuRom;
                new::file_choice(ui, path, missing, "Choose ROM…", purpose, actions);
                if draft.gpu_rom.is_some()
                    && style::button(ui, Kind::Quiet, "Use the simple card").clicked()
                {
                    draft.gpu_rom = None;
                }
            }
            // It has the whole width.
            Self::Connection => {}
            Self::Reach => network::show_reach(ui, draft),
            Self::Quality => network::quality_choice(ui, &mut draft.quality),
            Self::Forwards => show_forwards(ui, draft),
            // It needs to know the networks.
            Self::OpenToHome | Self::OwnAddresses => {}
            Self::NetworkName => {
                style::text_field(ui, &mut draft.shared_network, label);
                if draft.network_number != 0 {
                    let text = format!("This machine gets 10.0.3.{}.", draft.network_number);
                    ui.label(style::soft(text));
                }
            }
            Self::Address => _ = style::text_field(ui, &mut draft.mac_address, label),
            // It has a card of its own.
            Self::SharedFolder | Self::Viewers | Self::UsbDevices => {}
        }
    }
}

/// The other networks that exist, to choose instead of typing
fn show_networks(ui: &mut Ui, model: &Model, draft: &mut Draft) {
    let own = draft.shared_network.trim().to_lowercase();
    let names = model.network_names();
    let mut others = names
        .iter()
        .filter(|name| name.to_lowercase() != own)
        .peekable();
    if others.peek().is_none() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(style::soft("Others that exist:"));
        for name in others.take(8) {
            if style::button(ui, Kind::Quiet, name).clicked() {
                draft.shared_network.clone_from(name);
            }
        }
    });
}

fn show_home(
    ui: &mut Ui,
    label: egui::Id,
    model: &Model,
    draft: &mut Draft,
    actions: &mut Actions,
) {
    let home = &model.home;
    let mut is_open = draft.is_open;
    style::choice(ui, &mut is_open, &[(false, "Off"), (true, "On")]);
    if is_open != draft.is_open {
        draft.set_open(is_open, home);
    }
    if !is_open {
        return;
    }
    let is_allowed = model.preferences.allowed.home_network;
    if !is_allowed {
        ui.label(super::machine::NOT_ALLOWED);
        super::machine::show_way_to_settings(ui, actions);
    }
    ui.label(RichText::new(OPEN_WARNING).color(style::AMBER));
    let range = draft.open_to.trim().to_string();
    let is_chosen = |near: &&Near| near.network.to_string() == range;
    let text = match home.iter().find(is_chosen) {
        Some(near) => format!(
            "{} {range}, the network that this computer is in now, by {}",
            if is_allowed { "Open to" } else { "Set up for" },
            near.name
        ),
        None if home.is_empty() => "This computer is in no home network now.".into(),
        None => format!("This computer is not in the network {range:?} now."),
    };
    ui.label(text);
    // Hardly anybody needs this.
    if !draft.edits_network && !range.is_empty() {
        if style::button(ui, Kind::Quiet, "Another network…").clicked() {
            draft.edits_network = true;
        }
        return;
    }
    style::text_field(ui, &mut draft.open_to, label);
    for near in home.iter().filter(|near| !is_chosen(near)).take(4) {
        let text = format!("Use {} ({})", near.network, near.name);
        if style::button(ui, Kind::Quiet, &text).clicked() {
            draft.open_to = near.network.to_string();
        }
    }
}

fn show_forwards(ui: &mut Ui, draft: &mut Draft) {
    // The first text of a row would stand higher than the fields after it.
    ui.spacing_mut().interact_size.y = 40.0;
    let mut unwanted = None;
    for (n, [here, machine]) in draft.forwards.iter_mut().enumerate() {
        let number = n + 1;
        ui.horizontal(|ui| {
            ui.label("localhost:");
            style::port_field(ui, here, &format!("Port here {number}"));
            ui.label("to port");
            style::port_field(ui, machine, &format!("Port of the machine {number}"));
            if style::button(ui, Kind::Quiet, "Remove").clicked() {
                unwanted = Some(n);
            }
        });
    }
    if let Some(n) = unwanted {
        draft.forwards.remove(n);
    }
    let has_room = draft.forwards.len() < MAX_FORWARDS;
    if has_room && style::button(ui, Kind::Normal, "Add port").clicked() {
        draft.add_forward();
    }
}

pub fn show(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    saved: &Settings,
    actions: &mut Actions,
) {
    let editable = machine.editable();
    let id = &machine.id;
    // Out of the model for as long as it changes
    let draft = model.drafts.remove(id);
    let mut draft = draft.unwrap_or_else(|| Draft::new(saved));
    if !matches!(editable, Editable::All | Editable::Name) {
        // It was started without the changes, so they do not count any more.
        draft = Draft::new(saved);
    }
    let has_changes = draft.changes(saved) > 0;
    show_choice(ui, model, machine, editable, has_changes, actions);
    if let Some(mut text) = editable.explanation() {
        if editable == Editable::Disc && model.has_usb && saved.usb_ports {
            text = "Settings can change while the machine is off. Only the disc and USB devices can \
                    change now.";
        }
        let (label, action) = match editable {
            Editable::Locked => (Some("Unlock settings"), Action::Lock(id.clone(), false)),
            Editable::Template => {
                let action = Action::SetTemplate(id.clone(), false);
                (Some("Make it a machine"), action)
            }
            _ => (None, Action::CloseNotice),
        };
        if style::banner(ui, text, label) {
            actions.push(action);
        }
    }
    let new = draft.settings(saved);
    for warning in new.iter().flat_map(|new| model.warnings(id, new)) {
        let label = warning.fix.label();
        let action = (editable == Editable::All).then_some(label.as_str());
        if style::banner(ui, &warning.text, action)
            && let Ok(mut fixed) = new.clone()
        {
            warning.fix.apply(&mut fixed);
            draft = Draft::new(&fixed);
        }
    }
    show_sections(ui, model, machine, &mut draft, saved, actions);
    if let Ok(new) = draft.settings(saved) {
        show_command(ui, model, saved, &new);
    }
    model.drafts.insert(id.clone(), draft);
}

/// What to show, and the lock
fn show_choice(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    editable: Editable,
    has_changes: bool,
    actions: &mut Actions,
) {
    let is_wide = ui.available_width() > 560.0;
    let can_lock = matches!(editable, Editable::All | Editable::Name) && !has_changes;
    let mut lock = |ui: &mut Ui| {
        ui.add_enabled_ui(can_lock, |ui| {
            if style::button(ui, Kind::Normal, "Lock settings").clicked() {
                actions.push(Action::Lock(machine.id.clone(), true));
            }
        });
    };
    style::bar(ui, |ui| {
        let label = ui.label("Find").id;
        let field = TextEdit::singleline(&mut model.query)
            .hint_text("memory, disc, start…")
            .margin(egui::Margin::symmetric(12, 10))
            .desired_width(170.0);
        ui.add(field).labelled_by(label);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if is_wide {
                lock(ui);
            }
            // It is as high as the bar.
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let amounts = [(true, "Everything"), (false, "Essentials")];
                style::choice(ui, &mut model.shows_everything, &amounts);
            });
        });
    });
    if !is_wide {
        lock(ui);
    }
}

fn show_sections(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    draft: &mut Draft,
    saved: &Settings,
    actions: &mut Actions,
) {
    let (id, editable) = (&machine.id, machine.editable());
    let query = model.query.trim().to_lowercase();
    let mut any = false;
    let mut hidden = 0;
    for (title, settings) in SECTIONS {
        let applying = settings
            .iter()
            .filter(|setting| setting.applies(draft, saved))
            .filter(|setting| **setting != Setting::UsbDevices || model.has_usb)
            .filter(|setting| {
                // Whoever has one can always give it back.
                **setting != Setting::RealDisk || model.has_real_disks || saved.real_disk.is_some()
            });
        let (shown, others): (Vec<Setting>, Vec<Setting>) = applying.partition(|setting| {
            if query.is_empty() {
                // Whoever has let others in should see that.
                let is_chosen = **setting == Setting::RealDisk && saved.real_disk.is_some();
                let is_open = **setting == Setting::Viewers
                    && machine.viewers.as_ref().is_ok_and(|viewers| viewers.is_on);
                let is_given = **setting == Setting::UsbDevices && model.usb.contains_key(id);
                let is_chosen = is_chosen || is_given;
                model.shows_everything || setting.is_essential() || is_open || is_chosen
            } else {
                setting.matches(title, &query, draft, saved)
            }
        });
        hidden += others.len();
        if shown.is_empty() {
            continue;
        }
        any = true;
        style::card(ui, |ui| {
            if shown == [Setting::SharedFolder] {
                share::show(ui, model, machine, draft, saved, actions);
                return;
            }
            if shown == [Setting::Viewers] {
                viewers::show(ui, model, machine, actions);
                return;
            }
            if shown == [Setting::UsbDevices] {
                let can_change = Setting::UsbDevices.can_change(editable);
                usb::show(ui, model, machine, draft, saved, can_change, actions);
                return;
            }
            ui.label(style::title(title));
            for setting in shown {
                let mut help = setting.help(draft, saved);
                if setting == Setting::Connection && !model.preferences.allowed.home_network {
                    // Nobody at home reaches it then, whatever its own switch says.
                    let mut closed = draft.clone();
                    closed.is_open = false;
                    help = setting.help(&closed, saved);
                }
                if setting == Setting::Disc && editable == Editable::Disc && saved.dvd.is_some() {
                    help = DISC_IN_USE;
                }
                if setting == Setting::Connection {
                    let may_open = model.preferences.allowed.home_network;
                    ui.add_enabled_ui(setting.can_change(editable), |ui| {
                        network::show_connection(ui, draft, help, may_open);
                    });
                    continue;
                }
                ui.add_enabled_ui(setting.can_change(editable), |ui| {
                    style::row(ui, setting.label(), help, |ui, label| {
                        if setting == Setting::HardDisk {
                            setting.show(ui, label, draft, saved, actions);
                            show_enlarging(ui, model, machine, false, actions);
                        } else if setting == Setting::SecondDisk {
                            show_second_disk(ui, model, machine, saved, actions);
                        } else if setting == Setting::RealDisk {
                            show_real_disk(ui, model, draft, actions);
                        } else if setting == Setting::OwnAddresses {
                            network::show_addresses(ui, model, draft);
                        } else if setting == Setting::NetworkName {
                            setting.show(ui, label, draft, saved, actions);
                            show_networks(ui, model, draft);
                        } else if setting == Setting::OpenToHome {
                            show_home(ui, label, model, draft, actions);
                        } else if setting == Setting::Disc && editable == Editable::Disc {
                            show_disc(ui, id, saved, actions);
                        } else {
                            setting.show(ui, label, draft, saved, actions);
                        }
                    });
                });
                if setting == Setting::HardDisk && saved.disk != Disk::None {
                    disks::show(ui, model, machine, false, actions);
                } else if setting == Setting::SecondDisk && saved.second_disk != Disk::None {
                    disks::show(ui, model, machine, true, actions);
                }
            }
        });
    }
    if !any {
        ui.label("No setting has these words.");
    }
    if query.is_empty() && hidden > 0 {
        let noun = if hidden == 1 { "setting" } else { "settings" };
        let text = format!("Show {hidden} more {noun}");
        if style::button(ui, Kind::Quiet, &text).clicked() {
            model.shows_everything = true;
        }
    }
}

const DISC_IN_USE: &str = "If the system uses the disc, eject it there first. To start from it, restart the system and hold the C key.";

fn disk_help(disk: Disk) -> &'static str {
    if disk == Disk::Fixed {
        "Its file has the full size."
    } else {
        "Its file grows as the machine fills it."
    }
}

/// Also happens at once.
fn show_enlarging(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    is_second: bool,
    actions: &mut Actions,
) {
    let Some(now) = machine.disk_sizes[usize::from(is_second)] else {
        return;
    };
    let now_text = format!("{} now", disk_size(now));
    let settings = machine.settings.as_ref();
    let discards = settings.is_ok_and(|settings| settings.discards_changes);
    let sizes = larger_sizes(now);
    let Some(first) = sizes.first().filter(|_| !discards) else {
        ui.label(style::soft(now_text));
        return;
    };
    let text = format!("{now_text}. It can become larger, but never smaller again:");
    ui.label(style::soft(text));
    let chosen = &mut model.larger_sizes[usize::from(is_second)];
    let mut size = chosen.filter(|size| sizes.contains(size)).unwrap_or(*first);
    let labels: Vec<_> = sizes.iter().map(|size| format!("{size} GB")).collect();
    let options: Vec<_> = sizes
        .iter()
        .copied()
        .zip(labels.iter().map(String::as_str))
        .collect();
    style::choice(ui, &mut size, &options);
    *chosen = Some(size);
    // Both disks can have the same button.
    let which = if is_second { "second disk" } else { "disk" };
    if style::button(ui, Kind::Normal, &format!("Enlarge {which} to {size} GB")).clicked() {
        actions.push(Action::EnlargeDisk(machine.id.clone(), is_second, size));
    }
}

/// Adding and removing it happens at once.
fn show_second_disk(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    saved: &Settings,
    actions: &mut Actions,
) {
    if let Some(name) = saved.second_disk.second_file() {
        ui.add_space(10.0);
        style::file_name(ui, name);
        show_enlarging(ui, model, machine, true, actions);
        power_button(ui, model, machine, Power::RemoveDisk, Kind::Quiet, actions);
        return;
    }
    new::disk_size_choice(ui, &mut model.second_disk_size);
    new::warn_of_space(ui, model.second_disk_size, true, model.free_space);
    if style::button(ui, Kind::Normal, "Add disk").clicked() {
        actions.push(Action::AddDisk(machine.id.clone(), model.second_disk_size));
    }
}

fn show_real_disk(ui: &mut Ui, model: &Model, draft: &mut Draft, actions: &mut Actions) {
    match &draft.real_disk {
        Some(disk) => {
            ui.add_space(10.0);
            ui.add(Label::new(disk.to_string()).wrap());
            if let Some(serial) = &disk.serial {
                ui.label(style::soft(format!("Serial number {serial}")));
            }
            ui.label(style::soft(format!(
                "Each start needs this disk, and {}. This computer can write to a disk as soon as \
                 you plug it in; if it is your only copy, use an adapter with write protection.{}",
                disk_words::ASKS,
                disk_words::AFTERWARDS
            )));
            if draft.system == System::MacOs9 {
                ui.label(style::soft(
                    "Mac OS 9 only sees it if a disk program of Mac OS has prepared it.",
                ));
            }
            ui.label(style::soft(
                "Snapshots cannot contain the memory meanwhile. After going back to one that does, \
                 choose the disk here again.",
            ));
            if style::button(ui, Kind::Quiet, "Do not use this disk").clicked() {
                draft.real_disk = None;
            }
        }
        None => {
            ui.add_space(10.0);
            ui.label(style::soft("None"));
        }
    }
    if !model.has_real_disks {
        return;
    }
    super::warn(ui, disk_words::TRIED);
    let label = match (&model.real_disks, model.looks_for_disks) {
        (_, true) => "Looking…",
        (None, false) => "Choose disk…",
        (Some(_), false) => "Look again",
    };
    ui.add_enabled_ui(!model.looks_for_disks, |ui| {
        if style::button(ui, Kind::Normal, label).clicked() {
            actions.push(Action::LookForDisks);
        }
    });
    match &model.real_disks {
        None => {}
        Some(Err(problem)) => _ = ui.label(RichText::new(problem).color(style::RED)),
        Some(Ok(disks)) => {
            if disks.offered.is_empty() {
                ui.label(style::soft(
                    "No disk that a machine may get. vBlub only offers what is surely not needed \
                     by this computer.",
                ));
            }
            for (n, disk) in disks.offered.iter().enumerate() {
                show_offered(ui, n, disk, draft);
            }
        }
    }
}

fn show_offered(ui: &mut Ui, number: usize, disk: &RealDisk, draft: &mut Draft) {
    let chosen = ChosenDisk::new(disk);
    ui.add_space(6.0);
    ui.add(Label::new(style::strong(chosen.to_string(), 15.0)).wrap());
    let mut about = vec![format!("{}, by {}", disk.name, disk.bus)];
    about.extend(
        disk.serial
            .iter()
            .map(|serial| format!("serial number {serial}")),
    );
    if !disk.partitions.is_empty() {
        about.push(format!("with {}", disk.partitions.join(", ")));
    }
    ui.add(Label::new(style::soft(about.join(", "))).wrap());
    if !disk.mounted.is_empty() {
        let text = format!(
            "This computer uses it now. vBlub asks you to {} it when the machine starts. Leave it \
             plugged in.",
            disk_words::EJECT
        );
        ui.label(RichText::new(text).color(style::AMBER));
    }
    if draft.real_disk.as_ref() == Some(&chosen) {
        ui.label(style::soft("Chosen"));
        return;
    }
    let button = style::button(ui, Kind::Normal, "Use this disk");
    super::name_for(&button, &format!("Use disk {}: {chosen}", number + 1));
    if button.clicked() {
        draft.real_disk = Some(chosen);
    }
}

/// The disc of a machine that is on, which changes at once
fn show_disc(ui: &mut Ui, id: &str, saved: &Settings, actions: &mut Actions) {
    let path = saved.dvd.as_deref();
    let purpose = FileFor::OtherDisc;
    new::file_choice(ui, path, "No disc", "Change disc…", purpose, actions);
    if path.is_some() && style::button(ui, Kind::Quiet, "Take disc out").clicked() {
        actions.push(Action::ChangeDisc(id.into(), None));
    }
}

fn show_command(ui: &mut Ui, model: &Model, saved: &Settings, new: &Settings) {
    let command = model.command(saved, new);
    let help = if saved == new {
        "Makes another machine like this, with a disk of the usual size"
    } else {
        "Saves these changes"
    };
    style::card(ui, |ui| {
        style::bar(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if style::button(ui, Kind::Quiet, "Copy").clicked() {
                    ui.ctx().copy_text(command.clone());
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(Label::new(style::title("On the command line")).truncate());
                });
            });
        });
        ui.label(style::soft(help));
        let text = RichText::new(command).monospace();
        ui.add(Label::new(text).selectable(true).wrap());
    });
}
