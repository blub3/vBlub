//! USB devices of this computer that a machine can get. Giving one and taking it
//! back happens at once; only the ports for them are one of the settings.

use super::{Actions, name_for};
use crate::{
    model::{Action, ClosedUsb, Draft, Machine, Model, Power, Status, UsbQuestion},
    style::{self, Kind},
};
use egui::{Color32, Frame, Label, Margin, Panel, RichText, Ui};
use vblub_manager::{
    Proof, Settings, UsbAdvice, UsbDevice, UsbNews, UsbState, quoted_name, quoted_names, shown_name,
};

pub const TITLE: &str = "USB devices of this computer";
const HELP: &str = "What you give to the machine is not usable on this computer until you take it \
                    back or the machine is suspended or switched off.";
const PORTS: &str = "Two more USB ports of the machine, for these devices. Counts from the next \
                     start.";

fn coloured(ui: &mut Ui, text: impl Into<String>, colour: Color32) {
    ui.add(Label::new(RichText::new(text).size(14.0).color(colour)).wrap());
}

pub fn show(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    draft: &mut Draft,
    saved: &Settings,
    can_change: bool,
    actions: &mut Actions,
) {
    ui.label(style::title(TITLE));
    ui.label(style::soft(HELP));
    ui.separator();
    let titles = |ui: &mut Ui| {
        let id = ui.label(style::strong("Ports for them", 15.0)).id;
        ui.label(style::soft(PORTS));
        id
    };
    style::line(ui, titles, |ui, label| {
        ui.add_enabled_ui(can_change, |ui| {
            style::switch(ui, &mut draft.usb_ports, label);
        });
    });
    let is_on = matches!(machine.status, Status::Running | Status::Paused);
    if !saved.usb_ports {
        if is_on {
            ui.label("Without them, this machine can get no device. Shut it down first.");
        }
        return;
    }
    if !is_on {
        ui.label("Start the machine to give it a device.");
    }
    show_devices(ui, model, machine, is_on && !model.is_closing, actions);
}

/// In front of the devices: until that is done, their switches do nothing.
fn show_advice(ui: &mut Ui, advice: &UsbAdvice) {
    ui.separator();
    let texts = |ui: &mut Ui| {
        coloured(ui, &advice.text, style::AMBER);
        if let Some(command) = &advice.command {
            let command = RichText::new(command).monospace();
            ui.add(Label::new(command).selectable(true).wrap());
            ui.label(style::soft("Then press “Look again” below."));
        }
    };
    style::line(ui, texts, |ui, ()| {
        if let Some(command) = &advice.command {
            let response = style::button(ui, Kind::Normal, "Copy");
            name_for(&response, "Copy the line for the terminal");
            if response.clicked() {
                ui.ctx().copy_text(command.clone());
            }
        }
    });
}

fn show_devices(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    is_possible: bool,
    actions: &mut Actions,
) {
    if let Some(advice) = &model.usb_advice {
        show_advice(ui, advice);
    }
    let news = model.usb.get(&machine.id).map_or(&[][..], Vec::as_slice);
    let empty = vec![];
    let known = match &model.usb_devices {
        Some(Ok(devices)) => &devices.offered,
        _ => &empty,
    };
    for device in known {
        let state = UsbNews::find(news, device, known).map(|at| &news[at].state);
        show_device(ui, model, machine, device, state, is_possible, actions);
    }
    // The system does not list what a machine has, or what is gone.
    let shown = known
        .iter()
        .filter_map(|device| UsbNews::find(news, device, known));
    let shown: Vec<_> = shown.collect();
    let others = news.iter().enumerate();
    for (_, news) in others.filter(|(at, _)| !shown.contains(at)) {
        let (device, state) = (&news.device, Some(&news.state));
        show_device(ui, model, machine, device, state, is_possible, actions);
    }
    match &model.usb_devices {
        None => {
            if !model.looks_for_usb {
                actions.push(Action::LookForUsb);
            }
        }
        Some(Err(problem)) => _ = ui.label(RichText::new(problem).color(style::RED)),
        Some(Ok(devices)) => {
            if devices.offered.is_empty() && news.is_empty() {
                ui.separator();
                ui.label("There is no device that a machine can get.");
            }
            for device in &devices.refused {
                ui.separator();
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(Label::new(style::strong(quoted_name(&device.name), 15.0)).wrap());
                    let text = format!("Stays here: {}", device.why);
                    ui.add(Label::new(style::soft(text)).wrap());
                });
            }
        }
    }
    ui.separator();
    let label = if model.looks_for_usb {
        "Looking…"
    } else {
        "Look again"
    };
    ui.add_enabled_ui(!model.looks_for_usb, |ui| {
        let response = style::button(ui, Kind::Normal, label);
        name_for(&response, "Look again for USB devices");
        if response.clicked() {
            actions.push(Action::LookForUsb);
        }
    });
}

/// What to say of a device, whether the machine has it, and whether something can be
/// done now
struct Line {
    text: String,
    colour: Color32,
    is_given: bool,
    can_switch: bool,
}

fn line_of(model: &Model, machine: &Machine, device: &UsbDevice, state: Option<&UsbState>) -> Line {
    let is_listed = model
        .usb_devices
        .iter()
        .flatten()
        .any(|known| known.offered.iter().any(|known| known.is_still(device)));
    let line = |text: &str, colour, is_given, can_switch| Line {
        text: text.into(),
        colour,
        is_given,
        can_switch,
    };
    let is_wished =
        |(id, plugged_in): &(String, u64)| *id == machine.id && *plugged_in == device.plugged_in;
    if model.wished_usb.as_ref().is_some_and(is_wished) {
        return line("Looking…", style::SOFT_INK, false, true);
    }
    let owner = device.machine.as_ref().filter(|id| **id != machine.id);
    if let Some(id) = owner {
        let name = model.machine(id).map_or(&**id, Machine::name);
        let text = format!("In the machine {name} now");
        return line(&text, style::SOFT_INK, false, false);
    }
    match state {
        Some(UsbState::Ejecting) => line(
            "This computer closes its files…",
            style::AMBER,
            false,
            false,
        ),
        Some(UsbState::AsksPassword) => line(
            &format!(
                "This computer asks for the password of an administrator, in a window of its \
                 own.{WAITING}"
            ),
            style::AMBER,
            false,
            false,
        ),
        Some(UsbState::InMachine) => line("In the machine now", style::GREEN, true, true),
        Some(UsbState::GivingBack) => line(
            "On its way back to this computer…",
            style::AMBER,
            false,
            false,
        ),
        Some(UsbState::GivenBack) if device.is_empty => line(
            &format!("Back on this computer, but empty. {EMPTY}"),
            style::AMBER,
            false,
            is_listed,
        ),
        Some(UsbState::GivenBack)
            if model.closed_usb.get(&device.plugged_in) == Some(&ClosedUsb::Stays) =>
        {
            let text = "Back on this computer, but not open. If you want to see its files, open it \
                        in the program for files.";
            line(text, style::AMBER, false, is_listed)
        }
        Some(UsbState::GivenBack) => {
            line("Back on this computer", style::SOFT_INK, false, is_listed)
        }
        Some(UsbState::PulledOut) if !is_listed => line(
            "It was pulled out while the machine had it. If it keeps files, check them: what the \
             machine was still writing is lost.",
            style::RED,
            false,
            false,
        ),
        Some(UsbState::PulledOut) => line(
            "On this computer. It was pulled out while the machine had it. If it keeps files, \
             check them: what the machine was still writing is lost.",
            style::RED,
            false,
            true,
        ),
        Some(UsbState::NoPassword) => line(
            "You did not give the password. It stays on this computer.",
            style::SOFT_INK,
            false,
            is_listed,
        ),
        Some(UsbState::Failed { why, is_here }) => {
            let what = if *is_here {
                "It stays on this computer."
            } else {
                "Pull it out and plug it in again, so that this computer can use it."
            };
            let text = format!("That did not work: {why}. {what}");
            line(&text, style::RED, false, *is_here && is_listed)
        }
        None if !device.mounted.is_empty() => line(
            &format!(
                "On this computer, which uses {}. vBlub closes that first. Do not eject it yourself.",
                quoted_names(&device.mounted)
            ),
            style::SOFT_INK,
            false,
            true,
        ),
        None if device.is_empty => line(
            &format!("On this computer, but empty. {EMPTY}"),
            style::AMBER,
            false,
            true,
        ),
        None => line("On this computer", style::SOFT_INK, false, true),
    }
}

/// How texts call a device. Where two look the same, only the socket tells them apart: no
/// device can choose that, and it stays when others come and go.
fn call(model: &Model, id: &str, device: &UsbDevice) -> String {
    let shown = shown_name(&device.name);
    let is_other = |other: &UsbDevice| !other.is_still(device) && shown_name(&other.name) == shown;
    let listed = model.usb_devices.iter().flatten().next();
    let listed = listed.map_or(&[][..], |devices| &devices.offered);
    let news = model.usb.get(id).map_or(&[][..], Vec::as_slice);
    // One that is plugged in again elsewhere is no other one.
    let has_row = |at| {
        !listed
            .iter()
            .any(|one| UsbNews::find(news, one, listed) == Some(at))
    };
    let mut gone = news.iter().enumerate().filter(|(at, _)| has_row(*at));
    let has_other = listed.iter().any(is_other) || gone.any(|(_, news)| is_other(&news.device));
    let name = quoted_name(&device.name);
    match &device.socket {
        Some(socket) if has_other => format!("{name} at USB socket {socket}"),
        _ => name,
    }
}

fn show_device(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    device: &UsbDevice,
    state: Option<&UsbState>,
    is_possible: bool,
    actions: &mut Actions,
) {
    let id = &machine.id;
    let name = &call(model, id, device);
    let line = line_of(model, machine, device, state);
    // What a machine has can always come back.
    let is_possible = is_possible && (line.is_given || model.usb_advice.is_none());
    // Its number says which one it is, whatever comes or goes above it.
    ui.push_id(device.plugged_in, |ui| {
        ui.separator();
        let is_full = !line.is_given && model.used_usb_ports(id) >= USB_PORTS;
        let texts = |ui: &mut Ui| {
            ui.add(Label::new(style::strong(&*name, 15.0)).wrap());
            coloured(ui, &line.text, line.colour);
            if line.can_switch && is_full && is_possible {
                ui.label(style::soft("Both ports of the machine are taken."));
            }
        };
        style::line(ui, texts, |ui, ()| match state {
            Some(UsbState::AsksPassword) => {
                let response = style::button(ui, Kind::Normal, "Keep it here");
                name_for(&response, &format!("Keep {name} here"));
                if response.clicked() {
                    actions.push(Action::TakeUsbBack(id.clone(), device.plugged_in));
                }
            }
            Some(UsbState::PulledOut | UsbState::NoPassword | UsbState::Failed { .. })
                if !line.can_switch =>
            {
                let response = style::button(ui, Kind::Quiet, "Close");
                name_for(&response, &format!("Close: {name}"));
                if response.clicked() {
                    actions.push(Action::CloseUsb(id.clone(), device.plugged_in));
                }
            }
            _ if line.can_switch => {
                ui.add_enabled_ui(is_possible && !is_full, |ui| {
                    // It only asks. Until the answer, the switch shows what is.
                    let mut is_on = line.is_given;
                    let label = format!("{name} in the machine");
                    if style::named_switch(ui, &mut is_on, &label) {
                        actions.push(Action::AskUsb(id.clone(), device.clone(), is_on));
                    }
                });
            }
            _ => {}
        });
        let question = model.sure_usb.as_ref();
        let question = question.filter(|asked| asked.machine == *id && asked.device == *device);
        if let Some(question) = question.filter(|_| line.can_switch && is_possible) {
            style::question(ui, ("usb", id, device.plugged_in), |ui| {
                ask(ui, machine, name, question, actions);
            });
        }
    });
}

/// What the window for the password does not say itself. On Linux, any other program can ask
/// for it, too. So only the moment tells people whether it is ours.
const WINDOW: &str = if cfg!(target_os = "linux") {
    " Its window says that vBlub wants to give a USB device to a machine, and has to come right \
     after your click on \"Give it to the machine\". If it comes at any other time, or says \
     something else, press Cancel there."
} else {
    ""
};

/// While that window is there
const WAITING: &str = if cfg!(target_os = "linux") {
    " If you did not just click on \"Give it to the machine\", press Cancel there."
} else {
    ""
};

/// What a machine can do with something that people prove themselves with
fn proves(proof: Proof) -> &'static str {
    match proof {
        Proof::Key => {
            "This is a key for logging in. While the machine has it, the machine can try to log \
             in as you with it. It can also erase the key, and then you cannot log in with it any \
             more."
        }
        Proof::CardReader => {
            "This reads cards with a chip, for example of a bank or an office. While the machine \
             has it, the machine can use the card in it as you, and block the card with wrong \
             PINs. Take out a card that the machine does not need."
        }
    }
}

/// Why a device can have no medium. This computer cannot tell the reasons apart.
const EMPTY: &str = "A stick or a disk is empty after it was ejected, here or in a machine: pull \
                     it out and put it in again, and its files are there. A reader for cards is \
                     empty without a card.";

/// How many devices a machine can have at once
const USB_PORTS: usize = 2;

fn ask(ui: &mut Ui, machine: &Machine, name: &str, question: &UsbQuestion, actions: &mut Actions) {
    let title = if question.gives {
        format!("Give {name} to {}?", machine.name())
    } else {
        format!("Take {name} back from {}?", machine.name())
    };
    let mut texts = vec![];
    if question.gives {
        // Two devices can have the same name, and one can have the name of another.
        let UsbDevice {
            vendor, product, ..
        } = question.device;
        texts.push(format!(
            "The USB numbers of its maker and its kind are {vendor:04x}:{product:04x}."
        ));
        texts.push(
            "Close programs that use it. This computer cannot use it meanwhile. It comes back when you take it back, or when \
             the machine is suspended or switched off."
                .to_string(),
        );
        let what = if question.device.keeps_files {
            "The machine can change or delete all files on it. That happens on the device itself, \
             and no snapshot brings them back. It can also change the device itself for good."
        } else {
            "The machine can do everything with it that this computer can, and also change it for \
             good."
        };
        texts.push(format!(
            "{what} Afterwards, the device can also harm this computer. Only give it to a machine \
             that you trust."
        ));
        texts.extend(question.device.proof.map(|proof| proves(proof).into()));
        let places = &question.device.mounted;
        if !places.is_empty() {
            texts.push(format!(
                "vBlub closes this first: {}. Do not eject it yourself: many sticks are empty \
                 then until they are plugged in again. If a program still uses a file there, \
                 nothing else happens.",
                quoted_names(places)
            ));
        }
        if question.device.is_empty {
            texts.push(format!(
                "It is empty now, and also for the machine. {EMPTY}"
            ));
        }
        texts.push(format!(
            "Then this computer asks for the password of an administrator. vBlub does not see \
             it.{WINDOW}"
        ));
    } else {
        texts.push(
            "For the machine, that is like pulling it out. If it keeps files, eject it in the \
             machine first, or they can be damaged. Many sticks are empty after that until they \
             are pulled out and put in again. vBlub cannot see whether the machine still uses it."
                .into(),
        );
    }
    let frame = Frame::new().fill(style::WARNING).corner_radius(10);
    let frame = frame.inner_margin(Margin::symmetric(16, 12));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        let ink = style::WARNING_INK;
        ui.add(Label::new(style::strong(title, 15.0).color(ink)).wrap());
        for text in texts {
            ui.add(Label::new(RichText::new(text).color(ink)).wrap());
        }
        let (id, device) = (&question.machine, &question.device);
        let (yes, no) = if question.gives {
            ("Give it to the machine", "Keep it here")
        } else {
            ("Take it back now", "Leave it in the machine")
        };
        // The first one is blue and has the keyboard. That is the answer that changes nothing
        // where files can get lost. Also before giving anything: this question opens only after
        // a look, and somebody can already type something else.
        let is_careful = device.keeps_files || question.gives;
        ui.horizontal(|ui| {
            for says_yes in [!is_careful, is_careful] {
                let is_first = says_yes != is_careful;
                let kind = if is_first { Kind::Main } else { Kind::Normal };
                let text = if says_yes { yes } else { no };
                let is_wanted = if is_first {
                    style::first_answer(ui, kind, text)
                } else {
                    style::answer(ui, kind, text)
                };
                if !is_wanted {
                    continue;
                }
                actions.push(match (says_yes, question.gives) {
                    (false, _) => Action::CancelQuestion,
                    (true, true) => Action::GiveUsb(id.clone(), device.plugged_in),
                    (true, false) => Action::TakeUsbBack(id.clone(), device.plugged_in),
                });
            }
        });
    });
}

/// Before the machine loses its devices. Has a place of its own, because the button can be
/// on any page.
pub fn ask_about_power(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    let Some((id, power)) = &model.sure else {
        return;
    };
    let Some(machine) = model
        .machine(id)
        .filter(|_| model.pulls_out_usb(id, *power))
    else {
        return;
    };
    let text = format!(
        "{} has a USB device of this computer. Now, that is like pulling it out: if it keeps \
         files, eject it in the machine first, or they can be damaged. Then the device comes back \
         to this computer.",
        machine.name()
    );
    let frame = Frame::new().fill(style::WARNING);
    Panel::bottom("usb and power")
        .show_separator_line(false)
        .frame(frame.inner_margin(Margin::symmetric(26, 10)))
        .show(ui, |ui| {
            ui.add(Label::new(RichText::new(text).color(style::WARNING_INK)).wrap());
            ui.horizontal(|ui| {
                let answer = match power {
                    Power::Suspend => "Suspend, although it has the device",
                    _ => "Force off, although it has the device",
                };
                if style::answer(ui, Kind::Danger, answer) {
                    actions.push(Action::Power(id.clone(), *power));
                }
                if style::button(ui, Kind::Normal, "Do nothing").clicked() {
                    actions.push(Action::CancelQuestion);
                }
            });
        });
}

/// For the pages that show a machine without its settings
pub fn show_given(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let id = &machine.id;
    for news in model.usb.get(id).into_iter().flatten() {
        let name = call(model, id, &news.device);
        let text = match &news.state {
            UsbState::InMachine => {
                let text = format!(
                    "{name} of this computer is in the machine. Suspending the machine or \
                     switching it off gives it back; if it keeps files, eject it in the machine \
                     first."
                );
                ui.label(style::soft(text));
                continue;
            }
            UsbState::PulledOut => format!(
                "{name} was pulled out while the machine had it. If it keeps files, check them."
            ),
            UsbState::Failed { why, .. } => format!("{name}: {why}"),
            _ => continue,
        };
        if style::banner(ui, &text, Some("Close")) {
            actions.push(Action::CloseUsb(id.clone(), news.device.plugged_in));
        }
    }
}
