//! Draws the pages. Everything that somebody wants comes back as an action; only
//! what is being typed changes at once.

mod all;
mod assistants;
mod bar;
mod copies;
mod disc;
pub(crate) mod disk_words;
mod disks;
mod elsewhere;
mod full;
mod machine;
mod network;
mod new;
mod program;
mod running;
mod screen;
mod settings;
mod share;
mod snapshots;
mod speed;
mod table;
mod trash;
mod usb;
mod viewers;
mod welcome;

use crate::{
    logo,
    model::{Action, DiskInUse, Machine, Model, Notice, Page, Power, Status},
    style::{self, Kind},
};
use egui::{
    Align, CentralPanel, Color32, Frame, Label, Layout, Margin, Panel, RichText, ScrollArea,
    Stroke, Ui, vec2,
};
use std::{iter, num::NonZero, thread};
use vblub_manager::{Openness, memory, size};

type Actions = Vec<Action>;

/// Whether the open page shows what assistants did
pub fn shows_assistants(model: &Model) -> bool {
    assistants::is_shown(model)
}

pub fn show(ui: &mut Ui, model: &mut Model) -> Actions {
    let mut actions = Vec::new();
    // Only while a view draws it
    model.shown.clear();
    model.shows_password = false;
    model.check_full_screen();
    if let Some(id) = model.full_screen.as_ref().map(|full| full.id.clone()) {
        full::show(ui, model, &id, &mut actions);
        return actions;
    }
    model.end_told_on_page();
    let side = Frame::new()
        .fill(style::SIDE)
        .inner_margin(Margin::symmetric(14, 18));
    Panel::left("machines")
        .exact_size(248.0)
        .resizable(false)
        .show_separator_line(false)
        .frame(side)
        .show(ui, |ui| show_side(ui, model, &mut actions));
    let page = Frame::new().fill(style::PAGE).inner_margin(Margin::ZERO);
    CentralPanel::default().frame(page).show(ui, |ui| {
        show_still_open(ui, model, &mut actions);
        if let Some(question) = &model.disk_in_use {
            ask_to_eject(ui, model, question, &mut actions);
        }
        usb::ask_about_power(ui, model, &mut actions);
        if let Some(notice) = &model.notice {
            show_notice(ui, notice, &mut actions);
        }
        let changes = machine::changes(model);
        if changes > 0 {
            let frame = Frame::new().fill(style::PAGE);
            let frame = frame.inner_margin(Margin::symmetric(26, 14));
            Panel::bottom("changes")
                .show_separator_line(false)
                .frame(frame)
                .show(ui, |ui| machine::show_changes(ui, changes, &mut actions));
        }
        let margin = Frame::new().inner_margin(Margin::symmetric(26, 22));
        if let Some(id) = model.visible_screen().map(String::from) {
            // As large as it can be, and the wheel belongs to the guest.
            margin.show(ui, |ui| screen::show(ui, model, &id, &mut actions));
            return;
        }
        let open = format!("{:?}", model.page);
        // Each page keeps its own place.
        ScrollArea::vertical()
            .id_salt(open)
            .auto_shrink(false)
            .show(ui, |ui| {
                margin.show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 18.0;
                    match model.page.clone() {
                        Page::All => all::show(ui, model, &mut actions),
                        Page::Running => running::show(ui, model, &mut actions),
                        Page::New => new::show(ui, model, &mut actions),
                        Page::Trash => trash::show(ui, model, &mut actions),
                        Page::Settings => program::show(ui, model, &mut actions),
                        Page::Licences => program::show_licences(ui, model, &mut actions),
                        Page::Report => program::show_report(ui, model, &mut actions),
                        Page::Machine(id) => machine::show(ui, model, &id, &mut actions),
                    }
                });
            });
    });
    if model.is_closing {
        show_closing(ui, model);
    } else if model.asks_to_close {
        ask_to_close(ui, model, &mut actions);
    } else if let Some(question) = model.last_versions.first() {
        share::ask_for_versions(ui, model, question, &mut actions);
    }
    if !model.shows_password {
        model.hide_password();
    }
    actions
}

fn status_colour(status: Status) -> Color32 {
    match status {
        Status::Running => style::GREEN,
        Status::Damaged => style::RED,
        Status::Off | Status::Template | Status::InUse | Status::Newer => style::SOFT_INK,
        _ => style::AMBER,
    }
}

fn show_side(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.spacing_mut().item_spacing.y = 4.0;
    ui.spacing_mut().button_padding.x = 10.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        logo::show(ui, 48.0, "");
        ui.label(style::strong("vBlub", 21.0));
    });
    ui.add_space(12.0);
    let mut link = |ui: &mut Ui, page: Page, text: RichText, height| {
        let response = style::side_button(ui, model.page == page, text, height);
        if response.clicked() {
            actions.push(Action::Open(page));
        }
        response
    };
    link(ui, Page::All, RichText::new("All machines"), 40.0);
    link(ui, Page::Running, RichText::new("Running machines"), 40.0);
    // What was deleted still needs its space.
    let trash = match &model.trash {
        Ok(trash) if !trash.items.is_empty() => format!("Trash ({})", size(trash.space)),
        _ => "Trash".into(),
    };
    link(ui, Page::Trash, RichText::new(trash), 40.0);
    link(ui, Page::Settings, RichText::new("Settings"), 40.0);
    ui.add_space(12.0);
    let low = 90.0 + disks::height_of_jobs(model);
    let height = (ui.available_height() - low).max(80.0);
    ScrollArea::vertical().max_height(height).show(ui, |ui| {
        ui.spacing_mut().button_padding.x = 30.0;
        let groups = model.groups();
        let has_names = groups.iter().any(|group| group.name.is_some());
        let machines = groups.iter().flat_map(|group| {
            let first = [group.name.unwrap_or("Other machines")];
            let titles = first.into_iter().map(Some).chain(iter::repeat(None));
            titles.zip(&group.machines)
        });
        for (title, machine) in machines {
            if let Some(title) = title.filter(|_| has_names) {
                ui.add_space(6.0);
                let title = style::soft(format!("  {title}")).size(13.0);
                ui.add(egui::Label::new(title).truncate());
            }
            let page = Page::Machine(machine.id.clone());
            let name = RichText::new(machine.name());
            let response = link(ui, page, name, 40.0);
            let colour = status_colour(machine.status);
            let centre = response.rect.left_center() + vec2(15.0, 0.0);
            let painter = ui.painter();
            if machine.status == Status::Running {
                painter.circle_filled(centre, 5.0, colour);
            }
            painter.circle_stroke(centre, 4.0, Stroke::new(2.0, colour));
            response.on_hover_text(machine.status.label());
        }
        ui.spacing_mut().button_padding.x = 10.0;
        let new = RichText::new("+ New machine").color(style::BLUE);
        link(ui, Page::New, new, 40.0);
    });
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        // From below
        let line = |ui: &mut Ui, name: &str, value: String| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).size(13.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(value).size(13.0));
                });
            });
        };
        line(ui, "Memory for machines", memory(model.memory_in_use()));
        let all = thread::available_parallelism().map_or(1, NonZero::get);
        let cores = format!("{:.1} of {all}", model.cores_in_use());
        line(ui, "Cores in use", cores);
        ui.label("This computer");
        ui.separator();
        let size = vec2(ui.available_width(), disks::height_of_jobs(model));
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
            disks::show_jobs(ui, model, actions);
        });
    });
}

/// The state in words, coloured
fn status_label(ui: &mut Ui, status: Status) {
    let text = RichText::new(status.label()).size(13.0);
    ui.label(text.color(status_colour(status)));
}

/// A button for something that a machine can do. Asks before a loss.
fn power_button(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    power: Power,
    kind: Kind,
    actions: &mut Actions,
) {
    let is_asking =
        matches!(&model.sure, Some((id, asked)) if *id == machine.id && *asked == power);
    let (text, kind) = match model.power_question(&machine.id, power) {
        Some(question) if is_asking => (question, Kind::Danger),
        _ => (power.label(machine.status), kind),
    };
    let is_possible = model.allows(machine, power);
    ui.add_enabled_ui(is_possible, |ui| {
        let is_wanted = if is_asking {
            style::answer(ui, kind, text)
        } else {
            style::button(ui, kind, text).clicked()
        };
        if is_wanted {
            actions.push(Action::Power(machine.id.clone(), power));
        }
    });
}

/// Stays until the machines have ended or answered that they are closed.
fn show_still_open(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    let machines = model.with_openness(|own| matches!(own, Openness::StillOpen(_)));
    let Some(first) = machines.first() else {
        return;
    };
    let Some(Openness::StillOpen(problem)) = model.openness.get(&first.id) else {
        return;
    };
    let names: Vec<_> = machines.iter().map(|machine| machine.name()).collect();
    let (verb, them) = match names.len() {
        1 => ("is", "it"),
        _ => ("are", "them"),
    };
    let text = format!(
        "{} {verb} still open to your home network, because closing failed: {problem}. Suspending \
         {them} closes {them}.",
        names.join(", ")
    );
    let frame = Frame::new().fill(style::RED);
    Panel::bottom("still open")
        .show_separator_line(false)
        .frame(frame.inner_margin(Margin::symmetric(26, 8)))
        .show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_suspend = |machine: &&&Machine| model.allows(machine, Power::Suspend);
                // Another question answers that.
                let is_asking = model.sure.as_ref();
                let is_asking = is_asking.is_some_and(|(id, own)| model.pulls_out_usb(id, *own));
                let is_possible = machines.iter().any(|machine| can_suspend(&machine));
                let is_possible = is_possible && !is_asking;
                ui.add_enabled_ui(is_possible, |ui| {
                    let label = format!("Suspend {them}");
                    if style::button(ui, Kind::Normal, &label).clicked() {
                        for machine in machines.iter().filter(can_suspend) {
                            actions.push(Action::Power(machine.id.clone(), Power::Suspend));
                        }
                    }
                });
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.add_space(9.0);
                    ui.add(Label::new(RichText::new(text).color(Color32::WHITE)).wrap());
                });
            });
        });
}

/// Has a place of its own, too, because a group can start from any page.
fn ask_to_eject(ui: &mut Ui, model: &Model, question: &DiskInUse, actions: &mut Actions) {
    let id = &question.machine;
    let name = model.machine(id).map_or(&**id, Machine::name);
    let text = format!(
        "{name} has not started, because {} uses its disk: {}. Leave the disk plugged in. \
         vBlub never writes to it.",
        disk_words::COMPUTER,
        question.volumes.join(", ")
    );
    let frame = Frame::new().fill(style::WARNING);
    Panel::bottom("disk in use")
        .show_separator_line(false)
        .frame(frame.inner_margin(Margin::symmetric(26, 10)))
        .show(ui, |ui| {
            ui.add(Label::new(RichText::new(text).color(style::WARNING_INK)).wrap());
            ui.horizontal(|ui| {
                if question.is_ejecting {
                    ui.spinner();
                    ui.label(RichText::new(disk_words::EJECTING).color(style::WARNING_INK));
                    return;
                }
                if style::button(ui, Kind::Main, disk_words::EJECT_AND_START).clicked() {
                    actions.push(Action::EjectAndStart);
                }
                if style::button(ui, Kind::Normal, "Do not start").clicked() {
                    actions.push(Action::KeepDisk);
                }
            });
        });
}

/// Has a place of its own, so that it covers nothing that can be used.
fn show_notice(ui: &mut Ui, notice: &Notice, actions: &mut Actions) {
    let fill = if notice.is_problem {
        style::RED
    } else {
        style::INK
    };
    let frame = Frame::new().fill(fill);
    Panel::bottom("notice")
        .show_separator_line(false)
        .frame(frame.inner_margin(Margin::symmetric(26, 8)))
        .show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if style::button(ui, Kind::Normal, "Close").clicked() {
                    actions.push(Action::CloseNotice);
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    let text = RichText::new(&notice.text).color(Color32::WHITE);
                    ui.add_space(9.0);
                    ui.add(Label::new(text).wrap());
                });
            });
        });
}

fn ask_to_close(ui: &Ui, model: &Model, actions: &mut Actions) {
    let names: Vec<_> = model.running().map(Machine::name).collect();
    let frame = Frame::new()
        .fill(style::CARD)
        .corner_radius(12)
        .inner_margin(20);
    egui::Modal::new(egui::Id::unique("ask to close"))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.label(style::title("Suspend all machines and close?"));
            ui.label(style::soft(names.join(", ")));
            ui.label("Without the window, no machine runs. They continue where they were.");
            let stuck = model.running().filter(|one| !model.can_save(&one.id));
            let stuck: Vec<_> = stuck.map(Machine::name).collect();
            if !stuck.is_empty() {
                let text = format!(
                    "Not possible now without a real disk: {}. Shut down or force off first.",
                    stuck.join(", ")
                );
                warn(ui, &text);
            }
            let given = model
                .running()
                .filter(|one| model.used_usb_ports(&one.id) > 0);
            let given: Vec<_> = given.map(Machine::name).collect();
            if !given.is_empty() {
                let text = format!(
                    "These have USB devices of this computer: {}. The devices come back. Eject \
                     those with files in the machine first.",
                    given.join(", ")
                );
                warn(ui, &text);
            }
            ui.horizontal(|ui| {
                ui.add_enabled_ui(stuck.is_empty(), |ui| {
                    if style::button(ui, Kind::Main, "Suspend and close").clicked() {
                        actions.push(Action::Close);
                    }
                });
                if style::button(ui, Kind::Normal, "Keep open").clicked() {
                    actions.push(Action::CancelQuestion);
                }
            });
        });
}

fn show_closing(ui: &Ui, model: &Model) {
    let left = model
        .machines()
        .iter()
        .filter(|m| m.status == Status::Suspending);
    let names: Vec<_> = left.map(Machine::name).collect();
    let frame = Frame::new()
        .fill(style::CARD)
        .corner_radius(12)
        .inner_margin(20);
    egui::Modal::new(egui::Id::unique("closing"))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width(360.0);
            ui.label(style::title("Suspending the machines…"));
            ui.label(style::soft(names.join(", ")));
            ui.label("The program ends as soon as they are safe on the disk.");
        });
}

/// For screen readers, because several buttons have the same text
/// Something that somebody should know before going on
pub fn warn(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(style::AMBER));
}

pub fn name_for(response: &egui::Response, name: &str) {
    let is_enabled = response.enabled();
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, is_enabled, name));
}
