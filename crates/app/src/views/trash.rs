//! What was deleted, until somebody destroys it for good

use super::Actions;
use crate::{
    model::{Action, Model},
    style::{self, Kind},
};
use egui::{Align, Label, Layout, Ui};
use vblub_manager::{date, size};

pub fn show(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.heading("Trash");
    let trash = match (&model.sure_trash, &model.trash) {
        // Exactly what gets destroyed, also if more came since
        (Some(asked), _) => asked,
        (None, Ok(trash)) => trash,
        (None, Err(problem)) => {
            style::banner(ui, problem, None);
            return;
        }
    };
    if trash.items.is_empty() {
        ui.label("There is nothing in the trash.");
        return;
    }
    let space = size(trash.space);
    style::card(ui, |ui| {
        if model.sure_trash.is_some() {
            style::question(ui, "trash", |ui| {
                ui.label(style::title("Destroy all of this for good?"));
                ui.label(format!(
                    "Nothing brings back what is in the list below. This frees {space}."
                ));
                ui.horizontal(|ui| {
                    if style::answer(ui, Kind::Danger, "Destroy for good") {
                        actions.push(Action::EmptyTrash);
                    }
                    if style::button(ui, Kind::Normal, "Cancel").clicked() {
                        actions.push(Action::CancelQuestion);
                    }
                });
            });
        } else {
            ui.label(style::title(format!("Emptying it frees {space}")));
            ui.label(style::soft(
                "What is here still takes its space. Files that machines share with it do not \
                 count, and stay. Nothing is ever destroyed by itself.",
            ));
            if style::button(ui, Kind::Danger, "Empty trash…").clicked() {
                actions.push(Action::AskEmptyTrash);
            }
        }
    });
    style::card(ui, |ui| {
        for (number, item) in trash.items.iter().enumerate() {
            if number > 0 {
                ui.separator();
            }
            let place = item.path.display().to_string();
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let title = Label::new(&item.title).truncate();
                ui.add(title).on_hover_text(place);
                if let Some(time) = item.time {
                    ui.label(style::soft(format!("Last changed: {}", date(time))));
                }
            });
        }
    });
}
