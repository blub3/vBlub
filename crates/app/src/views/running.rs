//! The machines that run, side by side, and more about one of them

use super::{Actions, machine, power_button, screen, status_label, usb};
use crate::{
    model::{Action, HISTORY, Machine, Model, Page, Status},
    style::{self, Kind},
};
use egui::{
    Align, Button, Frame, Key, Label, Layout, Margin, RichText, ScrollArea, Stroke, StrokeKind,
    TextEdit, Ui, vec2,
};
use vblub_control::Usage;
use vblub_manager::{memory, rate};

const SIDE_WIDTH: f32 = 300.0;
/// Narrower pages have the side below the screens.
const WIDTH_WITH_SIDE: f32 = 800.0;
const GAP: f32 = 18.0;
const MAX_SCREEN_HEIGHT: f32 = 640.0;
const SERIAL_HEIGHT: f32 = 200.0;

pub fn show(ui: &mut Ui, model: &mut Model, actions: &mut Actions) {
    style::bar(ui, |ui| _ = ui.heading("Running machines"));
    let machines: Vec<Machine> = model.running().cloned().collect();
    let Some(chosen) = model.chosen().cloned() else {
        style::card(ui, |ui| {
            ui.label(style::title("No machine is running"));
            if style::button(ui, Kind::Normal, "Choose one to start").clicked() {
                actions.push(Action::Open(Page::All));
            }
        });
        return;
    };
    let width = ui.available_width();
    if width < WIDTH_WITH_SIDE {
        show_screens(ui, model, &machines, &chosen, actions);
        show_serial(ui, model, &chosen, actions);
        show_chosen(ui, model, &chosen, actions);
        return;
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let layout = Layout::top_down(Align::Min);
        let left = width - SIDE_WIDTH - GAP;
        ui.allocate_ui_with_layout(vec2(left, 0.0), layout, |ui| {
            ui.set_width(left);
            ui.spacing_mut().item_spacing.x = 8.0;
            show_screens(ui, model, &machines, &chosen, actions);
            show_serial(ui, model, &chosen, actions);
        });
        ui.add_space(GAP);
        ui.allocate_ui_with_layout(vec2(SIDE_WIDTH, 0.0), layout, |ui| {
            ui.set_width(SIDE_WIDTH);
            ui.spacing_mut().item_spacing.x = 8.0;
            show_chosen(ui, model, &chosen, actions);
        });
    });
}

fn show_screens(
    ui: &mut Ui,
    model: &mut Model,
    machines: &[Machine],
    chosen: &Machine,
    actions: &mut Actions,
) {
    // One machine gets all of the room.
    let least = if machines.len() == 1 {
        ui.available_width()
    } else {
        300.0
    };
    style::grid(ui, least, 14.0, machines, |ui, width, machine| {
        let frame = Frame::new().fill(style::DARK).corner_radius(10);
        let response = frame.show(ui, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            show_tile(ui, width, model, machine, actions);
        });
        let colour = if model.keyboard.as_ref() == Some(&machine.id) {
            style::BLUE
        } else if machine.id == chosen.id {
            style::EDGE
        } else {
            return;
        };
        let stroke = Stroke::new(3.0, colour);
        let rect = response.response.rect;
        ui.painter()
            .rect_stroke(rect, 10, stroke, StrokeKind::Outside);
    });
}

fn show_tile(ui: &mut Ui, width: f32, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    let bar = Frame::new().inner_margin(Margin::symmetric(8, 4));
    bar.show(ui, |ui| {
        style::bar(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match machine.status.main_power() {
                    Some(power) => power_button(ui, model, machine, power, Kind::Dark, actions),
                    None => {
                        let text = RichText::new(machine.status.label()).size(13.0);
                        ui.label(text.color(style::EDGE));
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let name = RichText::new(machine.name()).color(style::PALE_INK);
                    let response = ui.add(Button::new(name).frame(false).truncate());
                    let label = format!("Open {}", machine.name());
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, &label)
                    });
                    if response.clicked() {
                        actions.push(Action::Open(Page::Machine(machine.id.clone())));
                    }
                });
            });
        });
    });
    let size = vec2(width, (width * 0.75).min(MAX_SCREEN_HEIGHT));
    screen::show_screen(ui, model, machine, size, actions);
    // The picture has no round corners.
    ui.add_space(8.0);
}

fn show_serial(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    let is_open = model.shows_serial;
    let frame = Frame::new().fill(style::DARK).corner_radius(10);
    frame.inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        let title = style::bar(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = if is_open { "Hide" } else { "Show" };
                let response = style::button(ui, Kind::Dark, text);
                let label = format!("{text} the serial console");
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, &label)
                });
                if response.clicked() {
                    actions.push(Action::ShowSerial(!is_open));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let title = format!("Serial console, {}", machine.name());
                    let title = RichText::new(title).color(style::PALE_INK);
                    ui.add(Label::new(title).truncate()).id
                })
                .inner
            })
            .inner
        });
        if !is_open {
            return;
        }
        let console = model.consoles.entry(machine.id.clone()).or_default();
        ScrollArea::vertical()
            // Each machine keeps its own place.
            .id_salt(&machine.id)
            .max_height(SERIAL_HEIGHT)
            .min_scrolled_height(SERIAL_HEIGHT)
            .auto_shrink([false, true])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let text = if console.log.is_empty() {
                    "The machine has not sent anything yet.".into()
                } else {
                    console.log.text()
                };
                let text = RichText::new(text).monospace().color(style::PALE_INK);
                ui.add(Label::new(text).selectable(true).wrap());
            });
        let can_send = machine.status == Status::Running;
        ui.add_enabled_ui(can_send, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut sends = style::button(ui, Kind::Dark, "Send").clicked();
                    let edit = TextEdit::singleline(&mut console.line)
                        .font(egui::TextStyle::Monospace)
                        .margin(Margin::symmetric(12, 10))
                        .char_limit(1000)
                        .desired_width(ui.available_width());
                    let response = ui.add(edit).labelled_by(title);
                    if response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                        sends = true;
                        response.request_focus();
                    }
                    if sends {
                        actions.push(Action::SendSerial(machine.id.clone()));
                    }
                });
            });
        });
    });
}

/// The machine that the page tells more about
fn show_chosen(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    style::card(ui, |ui| {
        ui.add(Label::new(style::title(machine.name())).truncate());
        status_label(ui, machine.status);
        let hint = screen::hint(model, machine);
        if !hint.is_empty() {
            ui.label(style::soft(hint));
        }
        let usage = model.usage.get(&machine.id);
        let history = model.history.get(&machine.id);
        let mut line = |name: &str, text: fn(&Usage) -> String, value: fn(&Usage) -> f32, least| {
            show_line(ui, name, usage.map_or_else(|| "–".into(), text));
            let values: Vec<_> = history.into_iter().flatten().map(value).collect();
            let most = values.iter().copied().fold(least, f32::max);
            style::graph(ui, &values, HISTORY, most);
        };
        let percent = |usage: &Usage| format!("{} %", usage.processor);
        line("Processor", percent, |usage| usage.processor.into(), 100.0);
        // Without a least one, a few bytes would look like much.
        let least = 100_000.0;
        let disks = |usage: &Usage| rate(usage.disks);
        line("Disks", disks, |usage| usage.disks as f32, least);
        let network = |usage: &Usage| rate(usage.network);
        line("Network", network, |usage| usage.network as f32, least);
        if let Ok(settings) = &machine.settings {
            show_line(ui, "Memory", memory(settings.memory));
        }
        ui.separator();
        machine::show_opening(ui, model, machine, actions);
        machine::show_real_disk(ui, model, machine, actions);
        usb::show_given(ui, model, machine, actions);
        machine::show_power(ui, model, machine, actions);
        ui.separator();
        if machine.status == Status::Running {
            machine::show_typing(ui, model, machine, actions);
            ui.separator();
        }
        ui.horizontal(|ui| {
            if style::button(ui, Kind::Normal, "Larger screen").clicked() {
                actions.push(Action::Open(Page::Machine(machine.id.clone())));
            }
            if style::button(ui, Kind::Normal, "Settings").clicked() {
                actions.push(Action::OpenSettings(machine.id.clone()));
            }
        });
    });
}

fn show_line(ui: &mut Ui, name: &str, value: String) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).size(14.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).size(14.0));
        });
    });
}
