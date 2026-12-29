//! One machine that fills the display

use super::{Actions, bar, screen};
use crate::{
    model::{Action, Model},
    style,
};
use egui::{
    Align2, Area, CentralPanel, Color32, Frame, Id, Key, Label, Margin, Order, RichText, Ui, vec2,
};
use std::time::Duration;

pub fn show(ui: &mut Ui, model: &mut Model, id: &str, actions: &mut Actions) {
    let Some(machine) = model.machine(id).cloned() else {
        return;
    };
    let frame = Frame::new().fill(Color32::BLACK);
    CentralPanel::default().frame(frame).show(ui, |ui| {
        let size = ui.available_size();
        screen::show_screen(ui, model, &machine, size, actions);
    });
    let ctx = ui.ctx().clone();
    let now = ctx.input(|input| input.time);
    let (told, left) = model.told_in_full_screen(now);
    if let Some(left) = left {
        ctx.request_repaint_after(Duration::from_secs_f64(left));
    }
    if model.has_full_screen_bar() {
        let has_menu = model
            .full_screen
            .as_ref()
            .is_some_and(|it| it.menu.is_some());
        if has_menu && ctx.input(|input| input.key_pressed(Key::Escape)) {
            actions.push(Action::ShowInFullScreen(None));
        }
        return bar::show(ui, model, &machine, told.as_deref(), actions);
    }
    let shortcuts = model.shortcuts();
    let full = model.full_screen.as_mut();
    let hint = full.and_then(|full| full.hint_left(now));
    let text = if let Some(told) = told {
        told
    } else if let Some(left) = hint {
        ctx.request_repaint_after(Duration::from_secs_f64(left));
        let full = model.full_screen.as_ref();
        if full.is_some_and(|full| full.is_next()) {
            machine.name().into()
        } else {
            format!(
                "{} shows a bar. {} leaves full screen.",
                shortcuts.release, shortcuts.full_screen
            )
        }
    } else {
        return;
    };
    Area::new(Id::unique("line over the full screen"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -80.0))
        .interactable(false)
        .show(&ctx, |ui| {
            let frame = Frame::new().fill(style::INK).corner_radius(12);
            let margin = Margin::symmetric(22, 14);
            frame.inner_margin(margin).show(ui, |ui| {
                ui.set_max_width(ctx.content_rect().width() - 80.0);
                let text = RichText::new(text).size(18.0).color(Color32::WHITE);
                ui.add(Label::new(text).selectable(false));
            });
        });
}
