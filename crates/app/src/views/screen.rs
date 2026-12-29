//! The screen of a machine that is on

use super::{Actions, machine, share, speed, usb};
use crate::{
    model::{Action, Machine, Model, Page, ScreenPicture, Shown, Status},
    style,
};
use egui::{
    Align2, Color32, CursorIcon, FontId, Rect, Response, Sense, Stroke, StrokeKind, TextureId, Ui,
    Vec2, pos2, vec2,
};
use vblub_input::Area;

const HINT_HEIGHT: f32 = 20.0;

/// Draws a picture as large as it fits. Returns where, in pixels of the window.
pub fn paint(
    ui: &Ui,
    place: Rect,
    picture: ScreenPicture,
    is_running: bool,
) -> Option<([f64; 2], Area)> {
    // In whole pixels, so that nothing gets blurred that has its own size
    let scale = ui.ctx().pixels_per_point();
    let origin = (place.min.to_vec2() * scale).ceil();
    let size = (place.size() * scale).floor();
    let area = Area::new(picture.size, [size.x as usize, size.y as usize])?;
    let start = origin + vec2(area.left as f32, area.top as f32);
    let size = vec2(area.width as f32, area.height as f32);
    let rect = Rect::from_min_size((start / scale).to_pos2(), size / scale);
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let tint = if is_running {
        Color32::WHITE
    } else {
        Color32::from_gray(140)
    };
    let texture = TextureId::User(picture.texture);
    ui.painter().image(texture, rect, whole, tint);
    Some(([origin.x.into(), origin.y.into()], area))
}

/// Says why there is no picture.
pub fn paint_reason(ui: &Ui, place: Rect, status: Status) {
    let text = match status {
        Status::Running | Status::Paused => "The screen is off",
        status => status.label(),
    };
    let font = FontId::proportional(15.0);
    let centre = Align2::CENTER_CENTER;
    ui.painter()
        .text(place.center(), centre, text, font, style::EDGE);
}

pub fn show(ui: &mut Ui, model: &mut Model, id: &str, actions: &mut Actions) {
    let Some(machine) = model.machine(id).cloned() else {
        return;
    };
    ui.spacing_mut().item_spacing.y = 12.0;
    machine::show_title(ui, model, &machine, actions);
    machine::show_power(ui, model, &machine, actions);
    machine::show_opening(ui, model, &machine, actions);
    machine::show_real_disk(ui, model, &machine, actions);
    usb::show_given(ui, model, &machine, actions);
    machine::show_no_card(ui, model, &machine, actions);
    machine::show_slow_clock(ui, model, &machine, actions);
    share::show_holding(ui, model, &machine, actions);
    speed::show_large(ui, model, &machine);
    let room = ui.available_size() - vec2(0.0, HINT_HEIGHT + 12.0);
    let response = show_screen(ui, model, &machine, room.max(vec2(1.0, 1.0)), actions);
    if model.keyboard.as_deref() == Some(id) {
        let stroke = Stroke::new(3.0, style::BLUE);
        ui.painter()
            .rect_stroke(response.rect, 8, stroke, StrokeKind::Outside);
    }
    ui.label(style::soft(hint(model, &machine)));
}

/// What to do for typing into this machine, or for the opposite
pub fn hint(model: &Model, machine: &Machine) -> String {
    let release = model.shortcuts().release;
    if machine.status != Status::Running {
        String::new()
    } else if model.keyboard.as_ref() == Some(&machine.id) {
        if model.has_mouse {
            format!("The machine has the keyboard and the mouse. {release} gives them back.")
        } else {
            format!("The machine has the keyboard. {release} gives it back.")
        }
    } else if model.is_relative(&machine.id) {
        format!(
            "Click the screen to use this machine. It takes the mouse until you press {release}."
        )
    } else {
        "Click the screen to type into this machine.".into()
    }
}

/// A screen that takes the keyboard and the mouse
pub fn show_screen(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    size: Vec2,
    actions: &mut Actions,
) -> Response {
    let id = &machine.id;
    let (place, response) = ui.allocate_exact_size(size, Sense::click());
    let label = format!("Screen of {}", machine.name());
    let is_running = machine.status == Status::Running;
    // Others can only be chosen.
    let is_enabled = is_running || model.page == Page::Running;
    response.widget_info(|| {
        let role = egui::accesskit::Role::Button;
        egui::WidgetInfo::labeled(role, is_enabled, &label)
    });
    let (corners, ground) = if model.full_screen.is_some() {
        (0, Color32::BLACK)
    } else {
        (8, style::SCREEN)
    };
    ui.painter().rect_filled(place, corners, ground);
    let picture = model.screens.get(id).and_then(|screen| screen.picture);
    if let Some(picture) = picture {
        if let Some((origin, area)) = paint(ui, place, picture, is_running) {
            model.shown.push(Shown {
                id: id.clone(),
                origin,
                area,
                is_hovered: response.contains_pointer(),
            });
        }
    } else {
        paint_reason(ui, place, machine.status);
    }
    let has_keyboard = model.keyboard.as_ref() == Some(id);
    // The guest draws its own pointer.
    let hides_mouse = is_running && picture.is_some() && !model.is_relative(id);
    if has_keyboard && model.has_mouse || hides_mouse && response.contains_pointer() {
        ui.ctx().set_cursor_icon(CursorIcon::None);
    }
    // With the mouse, the press already did it.
    if response.clicked() && is_enabled && !has_keyboard {
        actions.push(Action::UseScreen(id.clone()));
    }
    response
}
