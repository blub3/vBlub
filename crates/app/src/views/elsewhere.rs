//! The question about machines that come from elsewhere: whether they get what their
//! settings name. It stands on the pages and not above them, so nobody has to click it away.

use super::Actions;
use crate::{
    model::{Action, Machine, Model, Status},
    style::{self, Kind},
};
use egui::Ui;
use vblub_manager::Want;

pub const YES: &str = "Give it these things";
pub const NO: &str = "Leave them out";
pub const ALL: &str = "They are all mine";
const UNSURE: &str = "vBlub cannot tell at the moment which machines are yours";

fn list<'a>(ui: &mut Ui, wants: impl IntoIterator<Item = &'a Want>) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        for want in wants {
            ui.label(format!("•  {want}"));
        }
    });
}

/// There is nothing to answer, because nobody could keep the answer.
fn show_unsure(ui: &mut Ui, problem: &str) {
    style::card(ui, |ui| {
        ui.label(style::title(UNSURE));
        ui.label(
            "Until it can, all machines start without the things of yours that their settings \
             name, such as folders, discs and the internet. The settings stay as they are.",
        );
        super::warn(ui, problem);
    });
}

/// On the page of the machine
pub fn show_machine(ui: &mut Ui, machine: &Machine, actions: &mut Actions) {
    if let Some(problem) = &machine.unsure {
        return show_unsure(ui, problem);
    }
    let Some(elsewhere) = &machine.elsewhere else {
        return;
    };
    // Exactly what stands here, because there can be more by the time of the click.
    let shown = || vec![(machine.id.clone(), elsewhere.wants.clone())];
    style::card(ui, |ui| {
        if elsewhere.is_refused {
            ui.label(style::title("These things are left out"));
            ui.label("The machine does not get them. They go out of its settings once it is off:");
            list(ui, &elsewhere.wants);
            if style::button(ui, Kind::Normal, YES).clicked() {
                actions.push(Action::AcceptMachines(shown()));
            }
            return;
        }
        let was_known = elsewhere.agreed.is_some();
        ui.label(style::title(match was_known {
            false => "This machine comes from elsewhere",
            true => "This machine names more than you agreed to",
        }));
        let start = match machine.status {
            Status::Template => "Machines made from it start",
            _ => "Until you answer, it starts",
        };
        if was_known {
            ui.label(
                "Not vBlub, but something else has changed it: maybe another machine was copied \
                 over it, or it came back from a backup. These things of yours or of this \
                 computer are new:",
            );
            list(ui, elsewhere.new_wants());
            let new: Vec<_> = elsewhere.new_wants().collect();
            let mut old = elsewhere.wants.iter().filter(|want| !new.contains(want));
            if let Some(first) = old.next() {
                ui.label("You agreed to these before:");
                list(ui, std::iter::once(first).chain(old));
            }
            ui.label(format!("{start} without all of them."));
        } else {
            ui.label(format!(
                "Its settings name these things of yours or of this computer. {start} without \
                 them:"
            ));
            list(ui, &elsewhere.wants);
        }
        if machine.status == Status::Suspended {
            ui.label(
                "If it was suspended with a disc or a real disk, it can only go on after a yes, \
                 or after you discard its saved state.",
            );
        }
        ui.label(style::soft(
            "Give them only to a machine that you made yourself, or if you trust whoever made it. \
             The system in it can use all of them, and everything in a shared folder. Viewers \
             get a new password.",
        ));
        ui.horizontal_wrapped(|ui| {
            // Neither is the usual one.
            if style::button(ui, Kind::Normal, YES).clicked() {
                actions.push(Action::AcceptMachines(shown()));
            }
            if style::button(ui, Kind::Normal, NO).clicked() {
                actions.push(Action::LeaveOut(machine.id.clone()));
            }
        });
    });
}

/// On the page with all machines: one question, however many there are
pub fn show_all(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    // It is the same for all.
    let mut all = model.machines().iter();
    if let Some(problem) = all.find_map(|machine| machine.unsure.as_ref()) {
        return show_unsure(ui, problem);
    }
    let is_open = |machine: &&Machine| {
        let elsewhere = machine.elsewhere.as_ref();
        elsewhere.is_some_and(|elsewhere| !elsewhere.is_refused)
    };
    let machines: Vec<_> = model.machines().iter().filter(is_open).collect();
    let Some(first) = machines.first() else {
        return;
    };
    style::card(ui, |ui| {
        if machines.len() == 1 {
            ui.label(style::title(format!(
                "{} comes from elsewhere",
                first.name()
            )));
            ui.label(
                "Its settings name things of yours or of this computer. Until you answer, it \
                 starts without them.",
            );
            if style::button(ui, Kind::Normal, "See what it wants").clicked() {
                actions.push(Action::OpenSettings(first.id.clone()));
            }
            return;
        }
        ui.label(style::title(format!(
            "{} machines come from elsewhere",
            machines.len()
        )));
        ui.label(
            "You see this after your machines were moved to another disk or computer or came back \
             from a backup, and also if somebody else made them. Until you answer, they start \
             without these things that their settings name:",
        );
        for machine in &machines {
            let wants = machine.elsewhere.iter().flat_map(|own| &own.wants);
            let wants: Vec<_> = wants.map(ToString::to_string).collect();
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(style::strong(machine.name(), 15.0));
                ui.label(style::soft(wants.join("; ")));
            });
        }
        ui.label(style::soft(
            "If one of them is from somebody else, do not answer here: open each machine, and \
             answer there for it alone.",
        ));
        if style::button(ui, Kind::Normal, ALL).clicked() {
            let shown = machines.iter().filter_map(|machine| {
                let elsewhere = machine.elsewhere.as_ref()?;
                Some((machine.id.clone(), elsewhere.wants.clone()))
            });
            actions.push(Action::AcceptMachines(shown.collect()));
        }
    });
}
