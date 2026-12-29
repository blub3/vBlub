//! What people see before they have a machine

use super::Actions;
use crate::{
    logo,
    model::{Action, Page},
    style::{self, Kind},
};
use egui::{Align, Layout, RichText, Ui, vec2};

const STEPS: [(&str, &str); 3] = [
    (
        "Have your system disc ready",
        "As an image, .iso, .cdr or .dmg: Mac OS X 10.2 to 10.5, or Mac OS 9.1 or 9.2",
    ),
    (
        "Say which system it is",
        "vBlub picks the processor, memory and disk that suit it.",
    ),
    (
        "Install it as on a real Mac",
        "Everything stays in one folder. Nothing on your computer is changed.",
    ),
];

const TEXT_WIDTH: f32 = 500.0;
const GAP: f32 = 60.0;
/// About as high as the text, which stands in the middle
const HEIGHT: f32 = 330.0;

pub fn show(ui: &mut Ui, actions: &mut Actions) {
    let room = ui.available_size();
    let logo_width = if room.x > 860.0 { 300.0 } else { 200.0 };
    if room.x < 600.0 {
        ui.vertical_centered(|ui| show_logo(ui, logo_width));
        show_steps(ui, actions);
        return;
    }
    let text_width = TEXT_WIDTH.min(room.x - logo_width - GAP);
    let window = ui.ctx().content_rect().height();
    ui.add_space(((window - HEIGHT) / 2.0 - 60.0).max(0.0));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let left = (room.x - logo_width - GAP - text_width) / 2.0;
        ui.add_space(left.max(GAP) - GAP);
        show_logo(ui, logo_width);
        let layout = Layout::top_down(Align::Min);
        ui.allocate_ui_with_layout(vec2(text_width, HEIGHT), layout, |ui| {
            ui.set_width(text_width);
            show_steps(ui, actions);
        });
    });
}

fn show_logo(ui: &mut Ui, width: f32) {
    logo::show(ui, width, "vBlub: a drop of water with a processor inside");
}

fn show_steps(ui: &mut Ui, actions: &mut Actions) {
    ui.spacing_mut().item_spacing = vec2(10.0, 16.0);
    let title = style::strong("A Power Mac G4 on your computer", 32.0);
    ui.add(egui::Label::new(title).wrap());
    for (n, (step, more)) in STEPS.into_iter().enumerate() {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(style::strong(format!("{}. {step}", n + 1), 15.0));
            ui.label(RichText::new(more).color(style::SOFT_INK));
        });
    }
    ui.horizontal(|ui| {
        if style::button(ui, Kind::Main, "Create the first machine").clicked() {
            actions.push(Action::Open(Page::New));
        }
        // The list at the side has a button with the same name.
        let response = style::button(ui, Kind::Normal, "Settings");
        if response.clicked() {
            actions.push(Action::Open(Page::Settings));
        }
    });
}
