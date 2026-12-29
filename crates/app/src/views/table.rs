//! All machines as a table, with what they use

use super::{Actions, power_button, status_label};
use crate::{
    model::{Action, Machine, Model, Page},
    style::{self, Kind},
};
use egui::{Align, Button, Frame, Label, Layout, Rect, RichText, Sense, Ui, UiBuilder, vec2};
use vblub_manager::{Network, rate};

const HEIGHT: f32 = 52.0;
/// Of the line below it
const SUMMARY_HEIGHT: f32 = 28.0;
const HEADER_HEIGHT: f32 = 40.0;
/// Narrower tables leave out some columns.
const FULL_WIDTH: f32 = 900.0;
const SPACE: f32 = 14.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Machine,
    Status,
    Processor,
    Disks,
    Network,
    Actions,
}

/// With their parts of the width
const COLUMNS: [(Column, &str, f32); 6] = [
    (Column::Machine, "Machine", 0.26),
    (Column::Status, "Status", 0.14),
    (Column::Processor, "Processor", 0.13),
    (Column::Disks, "Disks", 0.12),
    (Column::Network, "Network", 0.12),
    (Column::Actions, "Actions", 0.23),
];
const FEW_COLUMNS: [(Column, &str, f32); 4] = [
    (Column::Machine, "Machine", 0.31),
    (Column::Status, "Status", 0.24),
    (Column::Processor, "Processor", 0.20),
    (Column::Actions, "Actions", 0.25),
];

/// Draws a row, with a line above it.
fn show_row(ui: &mut Ui, height: f32, has_line: bool, mut show: impl FnMut(&mut Ui, Column, &str)) {
    let width = ui.available_width();
    let columns: &[_] = if width < FULL_WIDTH {
        &FEW_COLUMNS
    } else {
        &COLUMNS
    };
    let (row, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if has_line {
        let line = egui::Stroke::new(1.0, style::LINE);
        ui.painter().hline(row.x_range(), row.top(), line);
    }
    let mut left = row.left();
    for (column, title, part) in columns {
        let size = vec2(part * width, height);
        let cell = Rect::from_min_size(egui::pos2(left, row.top()), size);
        left += size.x;
        let place = cell.shrink2(vec2(SPACE / 2.0, 0.0));
        let builder = UiBuilder::new().max_rect(place);
        let layout = Layout::left_to_right(Align::Center);
        ui.scope_builder(builder.layout(layout), |ui| show(ui, *column, title));
    }
}

pub fn show(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    let frame = Frame::new().fill(style::CARD).corner_radius(12);
    let frame = frame.inner_margin(egui::Margin::symmetric(8, 0));
    frame.show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
        show_row(ui, HEADER_HEIGHT, false, |ui, _, title| {
            ui.label(style::soft(title));
        });
        for group in model.groups() {
            for machine in group.machines {
                show_row(ui, HEIGHT, true, |ui, column, _| {
                    show_cell(ui, column, model, machine, actions);
                });
                show_summary(ui, machine);
            }
        }
    });
}

/// What the machine is, which needs more room than a column has
fn show_summary(ui: &mut Ui, machine: &Machine) {
    let size = vec2(ui.available_width(), SUMMARY_HEIGHT);
    let (row, _) = ui.allocate_exact_size(size, Sense::hover());
    // The cells above have some space at their ends.
    let place = row.shrink2(vec2(SPACE / 2.0, 0.0));
    let place = place.translate(vec2(0.0, -5.0));
    let layout = Layout::top_down(Align::Min);
    ui.scope_builder(UiBuilder::new().max_rect(place).layout(layout), |ui| {
        ui.add(Label::new(style::soft(machine.summary())).truncate());
    });
    // Not after the text, which ends higher
    ui.advance_cursor_after_rect(row);
}

fn show_cell(ui: &mut Ui, column: Column, model: &Model, machine: &Machine, actions: &mut Actions) {
    let usage = model.usage.get(&machine.id);
    let settings = machine.settings.as_ref().ok();
    let text = match column {
        Column::Machine => {
            let name = RichText::new(machine.name()).color(style::BLUE);
            let response = ui.add(Button::new(name).frame(false).truncate());
            let label = format!("Open {}", machine.name());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, &label)
            });
            if response.clicked() {
                actions.push(Action::Open(Page::Machine(machine.id.clone())));
            }
            return;
        }
        Column::Status => return status_label(ui, machine.status),
        Column::Actions => {
            if let Some(power) = machine.status.main_power() {
                power_button(ui, model, machine, power, Kind::Normal, actions);
            }
            // Otherwise the name leads there.
            if ui.available_width() > 80.0 && style::button(ui, Kind::Normal, "Settings").clicked()
            {
                actions.push(Action::OpenSettings(machine.id.clone()));
            }
            return;
        }
        Column::Processor => usage.map(|usage| format!("{} %", usage.processor)),
        Column::Disks => usage.map(|usage| rate(usage.disks)),
        Column::Network => match settings {
            Some(settings) if settings.network == Network::None => Some("None".into()),
            _ => usage.map(|usage| rate(usage.network)),
        },
    };
    let text = text.unwrap_or_else(|| "–".into());
    ui.add(Label::new(text).truncate());
}
