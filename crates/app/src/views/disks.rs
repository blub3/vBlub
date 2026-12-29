//! What a look at the disks of a machine found, and the jobs that take long

use super::{Actions, name_for};
use crate::{
    model::{Action, Job, Machine, Model, Status},
    style::{self, Kind},
};
use egui::{Label, ProgressBar, RichText, ScrollArea, Sense, Ui, vec2};
use vblub_manager::{DiskCheck, DiskCondition, disk_size};

/// Giving back less than this is not worth the wait.
const WORTH: u64 = 10_000_000;

/// How much of the disk is used, and how much more its file has
fn show_bar(ui: &mut Ui, found: &DiskCheck, used: u64) {
    let width = ui.available_width().min(480.0);
    let (place, _) = ui.allocate_exact_size(vec2(width, 12.0), Sense::hover());
    let all = found.size.max(found.files).max(1);
    let parts = [
        (all, style::PAGE),
        (found.files, style::EDGE),
        (used, style::BLUE),
    ];
    for (part, colour) in parts {
        let mut place = place;
        place.set_width(width * (part as f64 / all as f64) as f32);
        ui.painter().rect_filled(place, 4, colour);
    }
}

/// Blocks of zeros take no space in the file, so it can be smaller than what the machine
/// uses. That helps nobody, and reads like a fault. A larger one says what is to be gained.
fn describe_space(found: &DiskCheck) -> String {
    let files = disk_size(found.files);
    let used = match found.used {
        Some(used) if found.files <= used || disk_size(used) == files => {
            return format!("{} used by the machine.", disk_size(used));
        }
        Some(used) => format!("{} used by the machine", disk_size(used)),
        None => "Nobody can say how much the machine uses".into(),
    };
    let subject = if found.has_layers {
        "Its files on this computer, with those that snapshots and clones need, have"
    } else {
        "The file on this computer has"
    };
    format!("{used}. {subject} {files}.")
}

fn show_found(ui: &mut Ui, found: &DiskCheck) {
    if let Some(used) = found.used {
        show_bar(ui, found, used);
    }
    ui.label(describe_space(found));
    let colour = match found.condition {
        DiskCondition::NothingFound => style::GREEN,
        DiskCondition::NotClosed | DiskCondition::Unknown => style::AMBER,
        DiskCondition::Damaged(_) | DiskCondition::FileDamaged(_) => style::RED,
    };
    let title = found.condition.title();
    ui.label(RichText::new(title).strong().color(colour));
    ui.label(style::soft(found.condition.advice()));
    if !found.findings.is_empty() {
        ui.collapsing("What was found", |ui| {
            for finding in &found.findings {
                ui.label(style::soft(finding));
            }
        });
    }
    if found.condition != DiskCondition::NothingFound || found.is_fixed {
        return;
    }
    let mut text = if found.can_give_back >= WORTH {
        format!(
            "{} are empty and can be given back to this computer.",
            disk_size(found.can_give_back)
        )
    } else {
        "There is nothing to give back to this computer.".into()
    };
    if found.has_layers {
        text += " Only what came since the last snapshot or linked clone counts. What was there \
                 before keeps its space.";
    }
    ui.label(style::soft(text));
}

/// For the first or second disk of a machine
pub fn show(ui: &mut Ui, model: &Model, machine: &Machine, is_second: bool, actions: &mut Actions) {
    let which = if is_second { "second disk" } else { "disk" };
    let disk = (machine.id.clone(), is_second);
    let found = model.checks.get(&disk);
    let is_working = model
        .jobs
        .iter()
        .any(|job| job.disk == disk && job.result.is_none());
    let is_possible = machine.status == Status::Off && !model.is_closing;
    let discards = machine
        .settings
        .as_ref()
        .is_ok_and(|own| own.discards_changes);
    let back = found.map_or(0, |found| found.can_give_back);
    let can_shrink = back >= WORTH && !discards;
    if can_shrink && model.sure_shrinking.as_ref() == Some(&disk) {
        ui.add_space(6.0);
        style::question(ui, ("shrinking", &disk), |ui| {
            ui.label(format!(
            "Give back {}? The disk is written again without it, and everything that the machine \
             uses is compared. Then the old file goes for good, not to the trash: files that were \
             deleted in the machine cannot be brought back any more. This can take minutes, and \
             meanwhile needs room for the new file.",
            disk_size(back)
        ));
            ui.horizontal(|ui| {
                ui.add_enabled_ui(is_possible, |ui| {
                    if style::answer(ui, Kind::Danger, "Give back, old file goes for good") {
                        actions.push(Action::ShrinkDisk(disk.0.clone(), is_second));
                    }
                });
                if style::button(ui, Kind::Normal, "Cancel").clicked() {
                    actions.push(Action::CancelQuestion);
                }
            });
        });
        return;
    }
    let texts = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        match found {
            Some(found) => show_found(ui, found),
            None => _ = ui.label(style::soft(format!("The {which} was not checked yet."))),
        }
        if is_working {
            ui.label("Works on it now. The bar at the left shows how far it is.");
        } else {
            let text = "A check only reads. It can take some minutes, and the machine has to be \
                        off.";
            ui.label(style::soft(text));
        }
        if back >= WORTH && discards {
            ui.label("Nothing can be given back while the machine discards its changes.");
        }
    };
    ui.add_space(6.0);
    style::line(ui, texts, |ui, ()| {
        ui.add_enabled_ui(is_possible, |ui| {
            ui.vertical(|ui| {
                if can_shrink {
                    let text = format!("Give back {}…", disk_size(back));
                    if style::button(ui, Kind::Main, &text).clicked() {
                        actions.push(Action::AskShrinking(disk.0.clone(), is_second));
                    }
                }
                let again = if found.is_some() { " again" } else { "" };
                let text = format!("Check {which}{again}");
                if style::button(ui, Kind::Normal, &text).clicked() {
                    actions.push(Action::CheckDisk(disk.0.clone(), is_second));
                }
            });
        });
    });
}

/// How high the jobs are in the bar at the left
pub fn height_of_jobs(model: &Model) -> f32 {
    (model.jobs.len() as f32 * 95.0).min(240.0)
}

fn show_job(ui: &mut Ui, job: &Job, actions: &mut Actions) {
    let small = |text: String| Label::new(RichText::new(text).size(13.0)).wrap();
    ui.spacing_mut().item_spacing.y = 3.0;
    let what = job.what();
    let Some(result) = &job.result else {
        ui.add(small(format!("{what}: {} %", job.percent())));
        let share = job.percent() as f32 / 100.0;
        ui.add(
            ProgressBar::new(share)
                .fill(style::BLUE)
                .desired_height(6.0),
        );
        ui.add_enabled_ui(!job.is_cancelled, |ui| {
            let text = if job.is_cancelled {
                "Stopping…"
            } else {
                "Cancel"
            };
            let response = style::button(ui, Kind::Quiet, text);
            name_for(&response, &format!("Cancel: {what}"));
            if response.clicked() {
                actions.push(Action::CancelJob(job.number));
            }
        });
        return;
    };
    let (text, colour) = match result {
        Ok(text) => (text, style::INK),
        Err(problem) => (problem, style::RED),
    };
    let text = format!("{}: {text}", job.machine);
    let label = ui.add(Label::new(RichText::new(&text).size(13.0).color(colour)).truncate());
    label.on_hover_text(&text);
    let response = style::button(ui, Kind::Quiet, "Close");
    name_for(&response, &format!("Close: {what}"));
    if response.clicked() {
        actions.push(Action::CloseJob(job.number));
    }
}

/// What works in the background, and what has ended, until somebody closes it
pub fn show_jobs(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    if model.jobs.is_empty() {
        return;
    }
    let scroll = ScrollArea::vertical().id_salt("jobs");
    scroll.auto_shrink([false, true]).show(ui, |ui| {
        for job in &model.jobs {
            ui.separator();
            ui.push_id(job.number, |ui| show_job(ui, job, actions));
        }
    });
}
