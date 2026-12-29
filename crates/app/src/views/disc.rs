//! The disc of a machine that is on: a button in the window with a small menu,
//! which the bar of the full screen shows, too

use super::Actions;
use crate::{
    model::{Action, Editable, FileFor, Machine},
    style::{self, Kind},
};
use egui::{
    Align, Frame, Label, Layout, Margin, Popup, PopupCloseBehavior, RichText, Stroke, Ui,
    style::StyleModifier,
};
use std::path::Path;

/// Not "disc" alone: next to it is "Suspend to disk".
pub const NAME: &str = "CD or DVD";

pub fn show_button(ui: &mut Ui, machine: &Machine, actions: &mut Actions) {
    let button = style::button(ui, Kind::Normal, &format!("{NAME}…"));
    let frame = Frame::new()
        .fill(style::CARD)
        .stroke(Stroke::new(1.0, style::EDGE))
        .corner_radius(10)
        .inner_margin(Margin::same(10));
    Popup::menu(&button)
        .accessible_name(NAME)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        // Those of egui's menus would take the edges of the buttons.
        .style(StyleModifier::default())
        .layout(Layout::top_down(Align::Min))
        .frame(frame)
        .gap(6.0)
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            if show_menu(ui, machine, Kind::Normal, actions) {
                ui.close();
            }
        });
}

/// What is in the drive, and what can be done with it. Returns whether somebody
/// chose something.
pub fn show_menu(ui: &mut Ui, machine: &Machine, kind: Kind, actions: &mut Actions) -> bool {
    let ink = match kind {
        Kind::Dark => style::PALE_INK,
        _ => style::INK,
    };
    ui.set_width(240.0);
    let settings = machine.settings.as_ref();
    let disc = settings.ok().and_then(|settings| settings.dvd.as_deref());
    let name = disc.map(|path| {
        let name = Path::new(path).file_name();
        name.map_or(path.into(), |name| name.to_string_lossy())
    });
    let name = name.unwrap_or_else(|| "No disc".into());
    let text = |text: &str| RichText::new(text).size(14.0).color(ink);
    ui.add(Label::new(text(&name)).truncate().selectable(false));
    if settings.is_ok_and(|settings| settings.locked) {
        if let Some(reason) = Editable::Locked.explanation() {
            ui.add(Label::new(text(reason)).wrap().selectable(false));
        }
        return false;
    }
    let mut is_done = false;
    if style::button(ui, kind, "Choose a disc…").clicked() {
        actions.push(Action::ChooseFile(FileFor::OtherDisc));
        is_done = true;
    }
    if disc.is_some() && style::button(ui, kind, "Take it out").clicked() {
        actions.push(Action::ChangeDisc(machine.id.clone(), None));
        is_done = true;
    }
    is_done
}
