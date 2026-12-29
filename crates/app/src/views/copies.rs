//! The snapshots of a machine, and other machines that are made of it

use super::{Actions, new, snapshots};
use crate::{
    model::{Action, Machine, Model, Status},
    style::{self, Kind},
};
use egui::Ui;
use vblub_manager::CloneKind;

pub fn show(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    let is_template = machine.status == Status::Template;
    if !is_template {
        style::card(ui, |ui| snapshots::show(ui, model, machine, actions));
        style::card(ui, |ui| {
            snapshots::show_automatic(ui, model, machine, actions)
        });
    }
    style::card(ui, |ui| show_clone(ui, model, machine, actions));
    if !is_template {
        style::card(ui, |ui| show_discarding(ui, model, machine, actions));
    }
    let (title, text, button) = if is_template {
        (
            "Template",
            "A template cannot start or change. New machines do not need it any more.",
            "Make it a machine",
        )
    } else {
        (
            "Template",
            "As a template, it cannot start or change any more. It is on the page New machine \
             then, for as many clones as you like.",
            "Use as template",
        )
    };
    let is_possible = is_template || machine.status == Status::Off;
    style::card(ui, |ui| {
        ui.label(style::title(title));
        ui.label(style::soft(text));
        ui.add_enabled_ui(is_possible && !model.is_closing, |ui| {
            if style::button(ui, Kind::Normal, button).clicked() {
                actions.push(Action::SetTemplate(machine.id.clone(), !is_template));
            }
        });
    });
}

/// Shows the suggestion until somebody types something else.
pub fn name_field(
    ui: &mut Ui,
    typed: &mut Option<String>,
    suggested: String,
    label: egui::Id,
) -> String {
    let mut name = typed.clone().unwrap_or(suggested);
    if style::text_field(ui, &mut name, label).changed() {
        *typed = Some(name.clone());
    }
    name
}

pub fn discards_changes(machine: &Machine) -> bool {
    let settings = machine.settings.as_ref();
    settings.is_ok_and(|settings| settings.discards_changes)
}

const LOST_FROM_NOW_ON: &str = "From now on, everything that changes on the disks is lost for good \
     at each shutdown. It does not go to the trash. The same happens if you force the machine off \
     or if it crashes. Only suspending keeps the changes, until the machine continues.";

fn show_discarding(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let discards = discards_changes(machine);
    let is_asking = model.sure_discarding.as_ref() == Some(&machine.id);
    ui.label(style::title("Discard changes at shutdown"));
    let help = if discards {
        "This is on: the disks go back to how they were when it was switched on."
    } else {
        "For trying things out: at each shutdown, the disks go back to how they are now."
    };
    ui.label(style::soft(help));
    if is_asking {
        style::question(ui, ("discarding", &machine.id), |ui| {
            ui.label(LOST_FROM_NOW_ON);
            show_discarding_buttons(ui, model, machine, actions);
        });
    } else {
        show_discarding_buttons(ui, model, machine, actions);
    }
}

fn show_discarding_buttons(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let discards = discards_changes(machine);
    let is_asking = model.sure_discarding.as_ref() == Some(&machine.id);
    let is_possible = machine.status == Status::Off && !model.is_closing;
    let id = || machine.id.clone();
    ui.horizontal(|ui| {
        ui.add_enabled_ui(is_possible, |ui| {
            let (kind, text, action) = if discards {
                let action = Action::SetDiscarding(id(), false);
                (Kind::Normal, "Keep changes again", action)
            } else if is_asking {
                let action = Action::SetDiscarding(id(), true);
                (Kind::Danger, "Discard from now on", action)
            } else {
                let action = Action::AskDiscarding(id());
                (Kind::Normal, "Discard changes…", action)
            };
            if style::answer(ui, kind, text) {
                actions.push(action);
            }
        });
        if is_asking && style::button(ui, Kind::Normal, "Cancel").clicked() {
            actions.push(Action::CancelQuestion);
        }
    });
}

fn show_clone(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    let is_template = machine.status == Status::Template;
    let title = if is_template {
        "New machine from this template"
    } else {
        "Clone"
    };
    ui.label(style::title(title));
    let help = "Another machine with the same system and settings. Neither needs the other \
                one: you can change or delete both.";
    ui.label(style::soft(help));
    let is_possible = is_template || machine.status == Status::Off;
    if !is_possible {
        ui.label("Clones are made of machines that are shut down.");
    }
    ui.add_enabled_ui(is_possible && !model.is_closing, |ui| {
        let mut name = String::new();
        style::row(ui, "Name of the new machine", "", |ui, label| {
            let suggested = model.suggested_clone_name(machine);
            name = name_field(ui, &mut model.clone_name, suggested, label);
        });
        let help = match model.clone_kind {
            CloneKind::Linked => {
                "Is there at once. Both share what is on the disks now, and each keeps its own \
                 changes. Does not work on FAT and exFAT."
            }
            CloneKind::Full => "Copies everything, which takes time and the full space.",
        };
        style::row(ui, "Disks", help, |ui, _| {
            let kinds = [
                (CloneKind::Linked, "Linked"),
                (CloneKind::Full, "Full copy"),
            ];
            style::choice(ui, &mut model.clone_kind, &kinds);
        });
        let help = if model.clone_keeps_address {
            "The network works at once, but use only one of both machines at a time: in one \
             network, they would disturb each other."
        } else {
            new::NEW_CARD_HELP
        };
        style::row(ui, "Network", help, |ui, _| {
            let text = "Keep the network address";
            style::check(ui, &mut model.clone_keeps_address, text);
        });
        let text = if is_template {
            "Create machine"
        } else {
            "Clone machine"
        };
        if style::button(ui, Kind::Main, text).clicked() {
            actions.push(Action::Clone {
                id: machine.id.clone(),
                name,
                kind: model.clone_kind,
                keeps_address: model.clone_keeps_address,
            });
        }
    });
}
