//! The page for a new machine

use super::{Actions, warn};
use crate::{
    model::{
        Action, ChosenImage, DISK_SIZES, FileFor, MEMORY_SIZES, Model, NewDisk, NewMachine, Page,
        Tab, about_system, why_this_processor,
    },
    style::{self, Kind},
};
use egui::{ProgressBar, RichText, Ui};
use vblub_manager::{Graphics, Processor, Sound, System, memory, size, space_warning};

/// For systems on a disk that they did not have in this machine
pub const NEW_CARD_HELP: &str = "The system sees a new network card. If you want to use the \
    network, set it up there once: in Mac OS X, open System Preferences and click Network. Select \
    the old card, which is “Not Connected”, click the “−” button, then Apply.";

const OLD_ADDRESS_HELP: &str = "Can stay empty. The system then sees a new network card, and you \
    set the network up there once: in Mac OS X, open System Preferences and click Network. Select \
    the old card, which is “Not Connected”, click the “−” button, then Apply. \
    If you know the address of the card in the old machine, for example 02:12:34:56:78:9a, enter it: \
    then the network works as before.";

pub fn memory_choice(ui: &mut Ui, value: &mut u32) {
    let labels = MEMORY_SIZES.map(|size| (size, memory(size)));
    let mut options: Vec<_> = labels
        .iter()
        .map(|(size, text)| (*size, text.as_str()))
        .collect();
    // The command line allows any size.
    let own = memory(*value);
    if !MEMORY_SIZES.contains(value) {
        options.push((*value, &own));
        options.sort_unstable();
    }
    style::choice(ui, value, &options);
}

pub const PROCESSOR_HELP: &str = "Mac OS 9.1 needs the 7400: with the newer 7455, its screen stays grey. \
    Mac OS 9.2.2 starts with both.";

pub fn processor_choice(ui: &mut Ui, processor: &mut Processor) {
    style::choice(
        ui,
        processor,
        &Processor::ALL.map(|kind| (kind, kind.name())),
    );
}

/// A file with a button to choose one
pub fn file_choice(
    ui: &mut Ui,
    path: Option<&str>,
    missing: &str,
    button: &str,
    purpose: FileFor,
    actions: &mut Actions,
) {
    ui.add_space(10.0);
    match path {
        Some(path) => style::file_name(ui, path),
        None => _ = ui.label(style::soft(missing)),
    }
    if style::button(ui, Kind::Normal, button).clicked() {
        actions.push(Action::ChooseFile(purpose));
    }
}

pub fn disk_size_choice(ui: &mut Ui, size: &mut u64) {
    let labels = DISK_SIZES.map(|size| (size, format!("{size} GB")));
    let options = labels.each_ref().map(|(size, text)| (*size, text.as_str()));
    style::choice(ui, size, &options);
}

pub fn warn_of_space(ui: &mut Ui, size: u64, is_growing: bool, free: Option<u64>) {
    if let Some(text) = space_warning(size, is_growing, free) {
        warn(ui, &text);
    }
}

pub fn sound_help(sound: Sound) -> &'static str {
    match sound {
        Sound::None => "The system plays sounds as usual, but you do not hear them.",
        Sound::Speakers => "You hear on this computer what the system plays.",
    }
}

pub fn sound_choice(ui: &mut Ui, sound: &mut Sound) {
    let kinds = [(Sound::None, "Off"), (Sound::Speakers, "Speakers")];
    style::choice(ui, sound, &kinds);
}

pub fn show(ui: &mut Ui, model: &mut Model, actions: &mut Actions) {
    ui.heading("New machine");
    let is_free = model.creating.is_none() && !model.is_closing;
    ui.add_enabled_ui(is_free, |ui| {
        ui.spacing_mut().item_spacing.y = 18.0;
        show_choices(ui, model, actions);
        ui.horizontal(|ui| {
            // Its disc starts it, so it can be used at once.
            if style::button(ui, Kind::Main, "Create and start").clicked() {
                actions.push(Action::Create { start: true });
            }
            if style::button(ui, Kind::Normal, "Create and adjust settings").clicked() {
                actions.push(Action::Create { start: false });
            }
        });
    });
    if let Some((done, all)) = model.copying {
        show_copying(ui, done, all, actions);
    } else if let Some(name) = &model.creating {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!("Creating {name}…"));
        });
    }
    show_templates(ui, model, actions);
}

fn show_copying(ui: &mut Ui, done: u64, all: u64, actions: &mut Actions) {
    style::card(ui, |ui| {
        if all == 0 {
            ui.label("Copying the disk…");
        } else {
            ui.label(format!("Copying the disk: {} of {}", size(done), size(all)));
        }
        let share = done as f32 / all.max(1) as f32;
        ui.add(
            ProgressBar::new(share)
                .fill(style::BLUE)
                .desired_height(8.0),
        );
        if style::button(ui, Kind::Normal, "Cancel").clicked() {
            actions.push(Action::CancelCopying);
        }
    });
}

/// The image that a disk becomes a copy of, and what is known about it
fn show_image(ui: &mut Ui, image: Option<&ChosenImage>, actions: &mut Actions) {
    let path = image.map(|image| image.path.as_str());
    let (missing, button) = ("No image yet", "Choose image…");
    file_choice(ui, path, missing, button, FileFor::NewDisk, actions);
    match image.and_then(|image| image.check.as_ref()) {
        None => {}
        Some(Err(problem)) => _ = ui.label(RichText::new(problem).color(style::RED)),
        Some(Ok(found)) => {
            ui.label(style::soft(size(found.size)));
            if !found.has_partitions {
                let warning = "It has no partition table, so the machine may not start from it.";
                ui.label(RichText::new(warning).color(style::AMBER));
            }
        }
    }
}

/// Their pages make machines of them.
fn show_templates(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    let templates: Vec<_> = model.templates().collect();
    if templates.is_empty() {
        return;
    }
    ui.label(style::title("Or from a template"));
    ui.scope(|ui| {
        style::grid(ui, 300.0, 10.0, &templates, |ui, width, machine| {
            let summary = match machine.system() {
                Some(system) => format!("{system}\n{}", machine.hardware()),
                None => machine.hardware(),
            };
            if style::tile(ui, width, false, machine.name(), &summary).clicked() {
                actions.push(Action::Open(Page::Machine(machine.id.clone())));
                actions.push(Action::Show(Tab::Copies));
            }
        });
    });
}

fn show_choices(ui: &mut Ui, model: &mut Model, actions: &mut Actions) {
    let free_space = model.free_space;
    ui.label(style::title("Which system will it run?"));
    let mut chosen = None;
    let system = model.new.system;
    ui.scope(|ui| {
        style::grid(ui, 210.0, 12.0, &System::ALL, |ui, width, item| {
            let is_chosen = *item == system;
            if style::tile(ui, width, is_chosen, item.label(), about_system(*item)).clicked() {
                chosen = Some(*item);
            }
        });
    });
    if let Some(system) = chosen {
        let machines = model.machines.as_deref().unwrap_or_default();
        model.new.choose(system, machines);
    }
    let files = model.preferences.files.as_deref();
    let new = &mut model.new;
    style::card(ui, |ui| {
        ui.label(style::title("vBlub suggests"));
        style::row(ui, "Name", "", |ui, label| {
            style::text_field(ui, &mut new.name, label);
        });
        if new.included_firmware.is_none() {
            let help = "ROM contents or an ELF file, for example OpenBIOS. It is only read.";
            style::row(ui, "Firmware", help, |ui, _| {
                let path = new.firmware.as_deref();
                let purpose = FileFor::NewFirmware;
                file_choice(ui, path, "None yet", "Choose firmware…", purpose, actions);
            });
        }
        let help = "Image of an install disc of your own, .iso, .cdr or .dmg. It is only read.";
        style::row(ui, "System disc", help, |ui, _| show_disc(ui, new, actions));
        style::row(ui, "Processor", why_this_processor(new.system), |ui, _| {
            processor_choice(ui, &mut new.processor);
            if new.system == System::MacOs9 && new.processor == Processor::Ppc7455 {
                warn(
                    ui,
                    "Mac OS 9.1 does not start with the 7455: its screen stays grey. 9.2.2 does.",
                );
            }
        });
        let help = "3D needs a Radeon and its ROM: the 9700 for Mac OS X, the 9000 Pro for \
                    Classic Mac OS. vBlub looks for ROMs in your folder of discs and ROMs.";
        style::row(ui, "Graphics", help, |ui, _| {
            show_cards(ui, new, files, actions);
        });
        style::row(ui, "Memory and disk", "", |ui, _| {
            show_size(ui, new);
            if matches!(new.disk, NewDisk::Growing | NewDisk::Fixed) {
                let is_growing = new.disk == NewDisk::Growing;
                warn_of_space(ui, new.disk_size, is_growing, free_space);
            }
        });
        if new.shows_details {
            show_details(ui, new, actions);
        }
        if new.firmware.is_none() && new.included_firmware.is_none() {
            ui.separator();
            warn(ui, "Choose a firmware first.");
        } else if new.lacks_install_disc() {
            ui.separator();
            let hint = "The first start needs the install disc: the system gets installed from it. \
                        You can also choose it later in the settings.";
            warn(ui, hint);
        }
    });
}

fn show_disc(ui: &mut Ui, new: &mut NewMachine, actions: &mut Actions) {
    let Some(path) = new.dvd.as_deref() else {
        if style::button(ui, Kind::Normal, "Choose disc…").clicked() {
            actions.push(Action::ChooseFile(FileFor::NewDvd));
        }
        return;
    };
    ui.add_space(10.0);
    style::file_name(ui, path);
    ui.horizontal(|ui| {
        if style::button(ui, Kind::Normal, "Choose disc…").clicked() {
            actions.push(Action::ChooseFile(FileFor::NewDvd));
        }
        if style::button(ui, Kind::Quiet, "Remove disc").clicked() {
            new.dvd = None;
        }
    });
}

/// The simple card, and those that need a ROM. Says what is missing.
fn show_cards(ui: &mut Ui, new: &mut NewMachine, files: Option<&str>, actions: &mut Actions) {
    let cards = [Graphics::Simple, Graphics::Radeon9700, Graphics::Radeon9000];
    let options = cards.map(|card| {
        let label = match card {
            Graphics::Simple => "Simple card".into(),
            _ if new.rom(card).is_some() => format!("{}, ROM found", card.label()),
            _ => card.label().into(),
        };
        (card, label)
    });
    style::options(ui, &mut new.card, &options);
    if new.card == Graphics::Simple {
        return;
    }
    let name = new.card.label();
    if let Some(rom) = new.rom(new.card) {
        style::file_name(ui, rom);
    } else {
        let place = match files {
            Some(_) => "Your folder of discs and ROMs has none.",
            None => "You have not chosen a folder of discs and ROMs yet.",
        };
        warn(ui, &format!("The ROM of the {name} is missing. {place}"));
        ui.label(style::soft("Use the ROM of a card of your own."));
        ui.horizontal(|ui| {
            if style::button(ui, Kind::Normal, "Choose ROM…").clicked() {
                actions.push(Action::ChooseFile(FileFor::NewGpuRom));
            }
            if files.is_none() && style::button(ui, Kind::Quiet, "Choose the folder…").clicked() {
                actions.push(Action::ChooseFile(FileFor::Files));
            }
        });
    }
    if new.card == Graphics::Radeon9700 && new.system == System::MacOs9 {
        warn(ui, "Mac OS 9 has no driver for the Radeon 9700.");
    } else if new.card == Graphics::Radeon9000 {
        let text = "Few programs with 3D were tried with this card so far.";
        ui.label(style::soft(text));
    }
}

fn show_size(ui: &mut Ui, new: &mut NewMachine) {
    style::bar(ui, |ui| {
        ui.label(new.size());
        if new.shows_details {
            return;
        }
        ui.add_space(8.0);
        new.shows_details = style::button(ui, Kind::Normal, "Change…").clicked();
        if style::button(ui, Kind::Quiet, "Use existing disk…").clicked() {
            new.disk = NewDisk::Copy;
            new.shows_details = true;
        }
    });
}

fn show_details(ui: &mut Ui, new: &mut NewMachine, actions: &mut Actions) {
    style::row(ui, "Memory", "", |ui, _| memory_choice(ui, &mut new.memory));
    let help = match new.disk {
        NewDisk::None => "The machine can only start from a disc.",
        NewDisk::Growing => "The file grows as the machine fills it.",
        NewDisk::Fixed => "The file has its full size from the start. Creating it takes longer.",
        NewDisk::Copy => {
            "The machine gets a copy of a disk image that you have: a raw one, .dmg or .qcow2. Your \
             file is only read."
        }
    };
    style::row(ui, "Hard disk", help, |ui, _| {
        let kinds = [
            (NewDisk::Growing, "Growing"),
            (NewDisk::Fixed, "Fixed"),
            (NewDisk::Copy, "Existing"),
            (NewDisk::None, "None"),
        ];
        style::choice(ui, &mut new.disk, &kinds);
        match new.disk {
            NewDisk::Growing | NewDisk::Fixed => disk_size_choice(ui, &mut new.disk_size),
            NewDisk::Copy => show_image(ui, new.image.as_ref(), actions),
            NewDisk::None => {}
        }
    });
    if new.disk == NewDisk::Copy {
        style::row(ui, "Old network address", OLD_ADDRESS_HELP, |ui, label| {
            style::text_field(ui, &mut new.old_address, label);
        });
    }
    style::row(ui, "Sound", sound_help(new.sound), |ui, _| {
        sound_choice(ui, &mut new.sound);
    });
}
