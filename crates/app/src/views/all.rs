//! All machines as cards

use super::{Actions, elsewhere, power_button, screen, speed, status_label, table, welcome};
use crate::{
    model::{Action, Machine, Members, Model, Page, Power, Status},
    style::{self, Kind},
};
use egui::{Align, Frame, Layout, Margin, Sense, Ui, vec2};

const SCREEN_HEIGHT: f32 = 176.0;

pub fn show(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    if let Some(problem) = &model.library_problem {
        ui.heading("All machines");
        let text = format!("vBlub cannot show your machines: {problem}.");
        if style::banner(ui, &text, Some("Open the settings")) {
            actions.push(Action::Open(Page::Settings));
        }
        return;
    }
    if model.machines.as_ref().is_some_and(Vec::is_empty) {
        return welcome::show(ui, actions);
    }
    style::bar(ui, |ui| {
        // The list at the side has the same button.
        let has_room = ui.available_width() > 560.0;
        ui.heading("All machines");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if has_room && style::button(ui, Kind::Main, "New machine").clicked() {
                actions.push(Action::Open(Page::New));
            }
            let mut machines = model.machines().iter();
            let is_possible = machines.any(|m| m.status.allows(Power::Pause)) && !model.is_closing;
            ui.add_enabled_ui(is_possible, |ui| {
                if style::button(ui, Kind::Normal, "Pause all").clicked() {
                    actions.push(Action::PauseAll);
                }
            });
            let mut is_table = model.is_table;
            // It is as high as the bar.
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                // From the right to the left
                style::choice(ui, &mut is_table, &[(true, "Table"), (false, "Cards")]);
            });
            if is_table != model.is_table {
                actions.push(Action::ShowTable(is_table));
            }
        });
    });
    if model.machines.is_none() {
        ui.label(style::soft("Reading the machines…"));
        return;
    }
    elsewhere::show_all(ui, model, actions);
    if model.is_table {
        return table::show(ui, model, actions);
    }
    let groups = model.groups();
    if groups.is_empty() {
        ui.label("There are only templates. Machines are made of them on the page New machine.");
    }
    let has_names = groups.iter().any(|group| group.name.is_some());
    for group in &groups {
        if has_names {
            show_group(ui, model, group, actions);
        }
        style::grid(ui, 310.0, 18.0, &group.machines, |ui, width, machine| {
            show_card(ui, width, model, machine, actions);
        });
    }
}

/// The name of a group and what all of its machines can do
fn show_group(ui: &mut Ui, model: &Model, group: &Members, actions: &mut Actions) {
    style::bar(ui, |ui| {
        ui.label(style::title(group.name.unwrap_or("Other machines")));
        let Some(name) = group.name else {
            return;
        };
        let any = |power| group.machines.iter().any(|m| model.allows(m, power));
        let mut button = |ui: &mut Ui, text: &str, is_possible: bool, action: Action| {
            ui.add_enabled_ui(is_possible && !model.is_closing, |ui| {
                let response = style::button(ui, Kind::Quiet, text);
                // Several groups have the same buttons.
                let label = format!("{text}: {name}");
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::Button, is_possible, &label)
                });
                if response.clicked() {
                    actions.push(action);
                }
            });
        };
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let action = Action::SuspendGroup(name.into());
            button(ui, "Suspend group", any(Power::Suspend), action);
            if model.starting.contains(&name.to_lowercase()) {
                button(ui, "Stop starting", true, Action::StopStarting(name.into()));
                ui.spinner();
            } else {
                let is_possible = any(Power::Start) || any(Power::Resume);
                let action = Action::StartGroup(name.into());
                button(ui, "Start in order", is_possible, action);
            }
        });
    });
}

fn show_card(ui: &mut Ui, width: f32, model: &Model, machine: &Machine, actions: &mut Actions) {
    Frame::new()
        .fill(style::CARD)
        .corner_radius(12)
        .show(ui, |ui| {
            ui.set_width(width);
            let size = vec2(width, SCREEN_HEIGHT);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let label = format!("Open {}", machine.name());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, &label)
            });
            let corners = egui::CornerRadius {
                nw: 12,
                ne: 12,
                sw: 0,
                se: 0,
            };
            ui.painter().rect_filled(rect, corners, style::SCREEN);
            let picture = model.screens.get(&machine.id);
            match picture.and_then(|screen| screen.picture) {
                Some(picture) => {
                    let is_running = machine.status == Status::Running;
                    screen::paint(ui, rect, picture, is_running);
                }
                None => screen::paint_reason(ui, rect, machine.status),
            }
            if response.clicked() {
                actions.push(Action::Open(Page::Machine(machine.id.clone())));
            }
            // All of them or none, so that they have the same height
            if model.shows_speed() {
                // Right below the screen
                ui.add_space(-ui.spacing().item_spacing.y);
                speed::show_small(ui, model, machine);
            }
            Frame::new()
                .inner_margin(Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            status_label(ui, machine.status);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let name = style::strong(machine.name(), 17.0);
                                ui.add(egui::Label::new(name).truncate());
                            });
                        });
                    });
                    // Two lines in any case, so that the cards have the same height
                    match machine.system() {
                        Some(system) => {
                            ui.label(style::strong(system, 15.0));
                            ui.label(style::soft(machine.hardware()));
                        }
                        None => {
                            ui.label(style::soft(machine.hardware()));
                            ui.label("");
                        }
                    }
                    ui.horizontal(|ui| {
                        if let Some(power) = machine.status.main_power() {
                            power_button(ui, model, machine, power, Kind::Normal, actions);
                        }
                        if style::button(ui, Kind::Normal, "Settings").clicked() {
                            actions.push(Action::OpenSettings(machine.id.clone()));
                        }
                    });
                });
        });
}
