//! One machine: its power and its settings

use super::{
    Actions, assistants, copies, disc, disk_words, elsewhere, power_button, settings, share,
    status_label, usb,
};
use crate::{
    model::{Action, Machine, Model, Page, Power, Status, Tab},
    style::{self, Kind},
};
use egui::{Frame, Margin, RichText, Stroke, Ui};
use std::iter;
use vblub_manager::{Layout, Openness, RealDiskState};

const DISCARDS: &str = "This machine discards its changes: everything since its start is lost for \
                        good when it shuts down, is forced off or crashes. Only suspending keeps it.";

/// How many settings of the open machine are not saved yet
pub fn changes(model: &Model) -> usize {
    let Some(machine) = model.selected() else {
        return 0;
    };
    match (model.drafts.get(&machine.id), &machine.settings) {
        (Some(draft), Ok(settings)) => draft.changes(settings),
        _ => 0,
    }
}

pub fn show_changes(ui: &mut Ui, count: usize, actions: &mut Actions) {
    let frame = Frame::new().fill(style::CARD).corner_radius(12);
    let frame = frame.stroke(Stroke::new(1.0, style::BLUE));
    frame
        .inner_margin(Margin::symmetric(18, 10))
        .show(ui, |ui| {
            style::bar(ui, |ui| {
                let noun = if count == 1 { "change" } else { "changes" };
                ui.label(format!("{count} {noun} not saved yet."));
                let right = egui::Layout::right_to_left(egui::Align::Center);
                ui.with_layout(right, |ui| {
                    if style::button(ui, Kind::Main, "Save").clicked() {
                        actions.push(Action::SaveSettings);
                    }
                    if style::button(ui, Kind::Normal, "Discard").clicked() {
                        actions.push(Action::DiscardChanges);
                    }
                });
            });
        });
}

pub fn show(ui: &mut Ui, model: &mut Model, id: &str, actions: &mut Actions) {
    let Some(machine) = model.machine(id).cloned() else {
        return;
    };
    show_title(ui, model, &machine, actions);
    style::card(ui, |ui| {
        show_power(ui, model, &machine, actions);
        show_opening(ui, model, &machine, actions);
        if let Some(help) = power_help(&machine) {
            ui.label(style::soft(help));
        }
    });
    if machine
        .settings
        .as_ref()
        .is_ok_and(|own| own.discards_changes)
    {
        style::banner(ui, DISCARDS, None);
    }
    elsewhere::show_machine(ui, &machine, actions);
    show_real_disk(ui, model, &machine, actions);
    if matches!(model.tab, Tab::Copies | Tab::Assistants) {
        usb::show_given(ui, model, &machine, actions);
    }
    show_no_card(ui, model, &machine, actions);
    show_slow_clock(ui, model, &machine, actions);
    share::show_holding(ui, model, &machine, actions);
    match &machine.settings {
        Ok(_) if model.tab == Tab::Copies => copies::show(ui, model, &machine, actions),
        Ok(_) if model.tab == Tab::Assistants => {
            assistants::show_machine(ui, model, &machine, actions);
        }
        Ok(saved) => settings::show(ui, model, &machine, saved, actions),
        Err(problem) => _ = style::banner(ui, problem, None),
    }
    ui.label(style::soft(format!(
        "Everything of this machine is in {}",
        machine.folder
    )));
}

pub fn show_no_card(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    if let Some(text) = model.no_card(&machine.id)
        && style::banner(ui, &text, Some("Close"))
    {
        actions.push(Action::CloseNoCard(machine.id.clone()));
    }
}

pub fn show_slow_clock(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    if let Some(text) = model.slow_clock(machine)
        && style::banner(ui, &text, Some("Close"))
    {
        actions.push(Action::CloseClock(machine.id.clone()));
    }
}

/// What happened to the real disk of a machine that is on
pub fn show_real_disk(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let id = &machine.id;
    show_question(ui, model, machine, actions);
    let Some(news) = model.disk_trouble(id) else {
        let news = model.real_disk_news.get(id);
        if let Some(news) = news.filter(|news| news.state == RealDiskState::GivenUp) {
            let text = format!(
                "Until its next start, the machine goes on without {}. It cannot be suspended or \
                 get a snapshot, so shut it down when you are done.",
                news.disk
            );
            ui.label(style::soft(text));
        }
        return;
    };
    let disk = &news.disk;
    let mut text = match (news.state, &news.message) {
        // Such as after somebody gave no password
        (RealDiskState::Missing, Some(message)) => format!(
            "The machine is paused, because its disk could not be used: {message}. Look again, or \
             go on without it."
        ),
        (RealDiskState::Missing, None) => format!(
            "The disk was pulled out: {disk}. The machine is paused. Plug the disk in again, or \
             go on without it."
        ),
        (RealDiskState::Mounted, _) => format!(
            "{} started to use the disk of the machine: {disk}. The machine is paused. {}, or go \
             on without it.",
            disk_words::THIS_COMPUTER,
            disk_words::EJECT_BY_HAND
        ),
        (RealDiskState::Changed, _) => format!(
            "This is not the disk as the machine knows it: {disk}. The machine is paused, because \
             going on with other contents would damage its files. Plug in the disk with the old \
             contents, go on without it, or force the machine off."
        ),
        _ => format!("Opening the disk again: {disk}. {}.", disk_words::MAY_ASK),
    };
    // In the other states, it says the same as the text.
    if let (RealDiskState::Mounted, Some(places)) = (news.state, &news.message) {
        text += &format!(" ({places})");
    }
    let frame = Frame::new().fill(style::WARNING).corner_radius(10);
    frame
        .inner_margin(Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(style::WARNING_INK));
            ui.label(
            RichText::new(
                "Without it, everything that the machine wants from the disk fails until its next \
                 start, and it cannot be suspended or get a snapshot.",
            )
            .color(style::WARNING_INK),
        );
            ui.horizontal_wrapped(|ui| {
                let eject = disk_words::EJECT_AND_GO_ON;
                let eject = eject.filter(|_| news.state == RealDiskState::Mounted);
                if model.ejecting.contains(id) {
                    ui.spinner();
                    ui.label(RichText::new(disk_words::EJECTING).color(style::WARNING_INK));
                    return;
                }
                if let Some(eject) = eject
                    && style::button(ui, Kind::Main, eject).clicked()
                {
                    actions.push(Action::EjectAndGoOn(id.clone()));
                }
                let look = if eject.is_some() {
                    Kind::Normal
                } else {
                    Kind::Main
                };
                // Usually, the machine goes on by itself once the disk is back. But for a
                // password, vBlub asks only once by itself.
                if news.state != RealDiskState::Opening
                    && style::button(ui, look, "Look again").clicked()
                {
                    actions.push(Action::Power(id.clone(), Power::Resume));
                }
                if style::button(ui, Kind::Normal, "Go on without the disk").clicked() {
                    actions.push(Action::GoOnWithoutDisk(id.clone()));
                }
            });
        });
}

/// The window for the password belongs to the system, and names neither the machine nor
/// its disk.
fn show_question(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let settings = machine.settings.as_ref().ok();
    let disk = settings.and_then(|settings| settings.real_disk.as_ref());
    let Some(disk) = disk.filter(|_| model.has_real_disks && machine.status == Status::Starting)
    else {
        return;
    };
    let text = format!(
        "{}, so that {} can read {disk}. vBlub does not see the password.",
        disk_words::MAY_ASK,
        machine.name()
    );
    let button = disk_words::CAN_GIVE_UP.then_some("Do not start");
    if style::banner(ui, &text, button) {
        actions.push(Action::DoNotStart(machine.id.clone()));
    }
}

/// The name, and a way to the other side of the page if there is one
pub fn show_title(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let gap = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 2.0);
    style::bar(ui, |ui| {
        // The choice has the same height as the bar.
        let right = egui::Layout::right_to_left(egui::Align::Min);
        ui.with_layout(right, |ui| {
            if machine.settings.is_ok() {
                // From the right to the left
                let tabs = [
                    (Tab::Assistants, "AI assistants"),
                    (Tab::Copies, "Copies"),
                    (Tab::Settings, "Settings"),
                    (Tab::Screen, "Screen"),
                ];
                let has_screen = machine.status.has_screen();
                let count = if has_screen { 4 } else { 3 };
                let now = match model.tab {
                    Tab::Screen if !has_screen => Tab::Settings,
                    tab => tab,
                };
                let mut tab = now;
                style::choice(ui, &mut tab, &tabs[..count]);
                if tab != now {
                    actions.push(Action::Show(tab));
                }
            }
            let left = egui::Layout::left_to_right(egui::Align::Center);
            ui.with_layout(left, |ui| {
                ui.add(egui::Label::new(RichText::new(machine.name()).heading()).truncate());
            });
        });
    });
    ui.spacing_mut().item_spacing.y = gap;
    // It needs the whole width of a narrow window.
    ui.horizontal(|ui| {
        status_label(ui, machine.status);
        let summary = style::soft(machine.summary());
        ui.add(egui::Label::new(summary).truncate());
    });
}

/// Says all the time whether others can reach a machine that is set up for that.
/// While it runs, only its own answer counts.
pub fn show_opening(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let Ok(settings) = &machine.settings else {
        return;
    };
    let Some(network) = settings.open_to else {
        return;
    };
    let ports = settings.forwards.iter().map(|own| own.here.to_string());
    let ports: Vec<_> = ports.collect();
    let noun = if ports.len() == 1 { "port" } else { "ports" };
    let ports = format!("{noun} {}", ports.join(", "));
    let is_allowed = model.preferences.allowed.home_network;
    let text = match model.openness.get(&machine.id) {
        Some(Openness::Private) => return,
        Some(Openness::StillOpen(_)) => {
            let text = format!("Still open to the network {network}: {ports}");
            ui.label(style::strong(text, 15.0).color(style::RED));
            return;
        }
        Some(Openness::Open) => {
            let Some(near) = model.home.iter().find(|near| near.network == network) else {
                let text = format!("Closed to others: this computer is not in {network} now");
                ui.label(style::soft(text));
                return;
            };
            let text = format!("Open to the network {network}: {}, {ports}", near.own);
            ui.label(style::strong(text, 15.0).color(style::AMBER));
            return;
        }
        Some(Openness::Closed) if is_allowed => "Closed to others until the next start",
        Some(Openness::Closed) => NOT_ALLOWED,
        // Nothing is known about one that another program runs.
        None if !is_allowed && matches!(machine.status, Status::Off | Status::Suspended) => {
            NOT_ALLOWED
        }
        None => return,
    };
    let show = |ui: &mut Ui| {
        ui.label(style::soft(text));
        if !is_allowed {
            show_way_to_settings(ui, actions);
        }
    };
    if ui.available_width() > 680.0 {
        ui.scope(|ui| {
            // The text comes first and would stand higher than the button.
            ui.spacing_mut().interact_size.y = 40.0;
            ui.horizontal(show);
        });
    } else {
        ui.vertical(show);
    }
}

pub const NOT_ALLOWED: &str = "Closed to others: vBlub opens no machine to your home network";

pub fn show_way_to_settings(ui: &mut Ui, actions: &mut Actions) {
    if style::button(ui, Kind::Quiet, "Open the settings of vBlub").clicked() {
        actions.push(Action::Open(Page::Settings));
    }
}

/// A button for a machine
enum Control {
    Power(Power, Kind),
    Disc,
    FullScreen,
}

pub fn show_power(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let others: &[(Power, Kind)] = match machine.status {
        Status::Off if has_disc(machine) => &[
            (Power::StartFromDisc, Kind::Quiet),
            (Power::Delete, Kind::Quiet),
        ],
        Status::Off | Status::Template | Status::Damaged | Status::Newer => {
            &[(Power::Delete, Kind::Quiet)]
        }
        Status::Suspended => &[
            (Power::DiscardState, Kind::Normal),
            (Power::Delete, Kind::Quiet),
        ],
        Status::Running | Status::Paused => &[
            (Power::Suspend, Kind::Normal),
            (Power::ShutDown, Kind::Normal),
            (Power::Reset, Kind::Normal),
            (Power::Off, Kind::Danger),
        ],
        _ => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(machine.status.label());
            });
            return;
        }
    };
    let main = machine.status.main_power().map(|power| (power, Kind::Main));
    let buttons = main.into_iter().chain(others.iter().copied());
    let buttons = buttons.map(|(power, kind)| Control::Power(power, kind));
    let mut buttons: Vec<_> = buttons.collect();
    if machine.status.is_on() {
        buttons.push(Control::Disc);
    }
    if model.has_fill_button().as_ref() == Some(&machine.id) {
        buttons.push(Control::FullScreen);
    }
    let in_a_row = match ui.available_width() {
        ..330.0 => 2,
        ..560.0 => 3,
        // Room for the longest question, too
        ..900.0 if buttons.len() > 5 => 4,
        _ => buttons.len(),
    };
    let (first, rest) = buttons.split_at(in_a_row.min(buttons.len()));
    // The last one gets no row of its own if there is room: those after the first row
    // are short. One that asks is longer.
    let asks = matches!(&model.sure, Some((id, _)) if *id == machine.id);
    let is_wide = !asks || ui.available_width() > 442.0;
    let in_a_row = match rest.len() {
        4 if in_a_row == 3 && is_wide => 4,
        _ => in_a_row,
    };
    for row in iter::once(first).chain(rest.chunks(in_a_row)) {
        ui.horizontal(|ui| {
            for button in row {
                match button {
                    Control::Power(power, kind) => {
                        power_button(ui, model, machine, *power, *kind, actions);
                    }
                    Control::Disc => disc::show_button(ui, machine, actions),
                    Control::FullScreen => {
                        let shortcut = model.shortcuts().full_screen.to_string();
                        ui.add_enabled_ui(model.can_fill().is_some(), |ui| {
                            let button = style::button(ui, Kind::Normal, "Full screen");
                            if button.on_hover_text(shortcut).clicked() {
                                actions.push(Action::EnterFullScreen(machine.id.clone()));
                            }
                        });
                    }
                }
            }
        });
    }
}

/// Types the clipboard into a machine that runs.
pub fn show_typing(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    if machine.status != Status::Running {
        return;
    }
    let id = &machine.id;
    if model.typing.contains(id) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Typing");
            if style::button(ui, Kind::Normal, "Stop typing").clicked() {
                actions.push(Action::StopTyping(id.clone()));
            }
        });
        return;
    }
    if let Some((_, text)) = model.sure_text.as_ref().filter(|(own, _)| own == id) {
        let lines = text.lines().count();
        let noun = if lines == 1 { "line" } else { "lines" };
        style::question(ui, ("text", id), |ui| {
            ui.label(format!(
                "The text has {lines} {noun}. Each line end is the Enter key, which can start \
             commands or send messages."
            ));
            ui.horizontal(|ui| {
                if style::button(ui, Kind::Main, &format!("Type {lines} {noun}")).clicked() {
                    actions.push(Action::TypeLines);
                }
                if style::button(ui, Kind::Normal, "Cancel").clicked() {
                    actions.push(Action::CancelQuestion);
                }
            });
        });
        return;
    }
    if style::button(ui, Kind::Normal, "Type clipboard text").clicked() {
        actions.push(Action::TypeClipboard(id.clone()));
    }
    ui.label(style::soft(
        "Which keyboard is set in the machine’s system?",
    ));
    let layouts = [Layout::Us, Layout::German].map(|layout| (layout, layout.name()));
    style::choice(ui, &mut model.layout, &layouts);
}

fn has_disc(machine: &Machine) -> bool {
    let settings = machine.settings.as_ref();
    settings.is_ok_and(|settings| settings.dvd.is_some())
}

fn power_help(machine: &Machine) -> Option<&'static str> {
    match machine.status {
        Status::Off if has_disc(machine) => Some(
            "Start from the disc to repair the system or to install it again. This counts once: \
             after a restart, the machine starts as usual.",
        ),
        Status::Running | Status::Paused => Some(
            "Shut down asks the system, and you answer on its screen. Resetting and forcing \
                 off lose what the system has not written to its disk.",
        ),
        Status::Suspended => Some("It continues where it was suspended."),
        Status::InUse => Some("Another program runs this machine, or it is still saving itself."),
        _ => None,
    }
}
