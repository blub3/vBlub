//! Whether a machine keeps up: small on its card, and with the last minute on
//! its page. Says it with words, a sign and a colour, and nothing moves in
//! between two values.

use crate::{
    model::{FULL_SPEED, Machine, Model, Pace, SPEED_SECONDS, Status},
    style::{self, DARK, PALE_INK},
};
use egui::{
    Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, Ui, WidgetInfo,
    accesskit::Role, pos2, vec2,
};
use std::f32::consts::{PI, TAU};

const SMALL_HEIGHT: f32 = 56.0;
const GRAPH_HEIGHT: f32 = 60.0;
/// Below this, the words are above the graph.
const WIDE: f32 = 700.0;
/// What stays for the screen, or else the small form has to do
const SCREEN_HEIGHT: f32 = 300.0;
/// Percent. Somebody who waits needs less.
const LITTLE_TO_DO: u8 = 15;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Full,
    /// Keeps up and has little to do
    Resting,
    /// Percent of full speed
    Slow(u8),
    Unknown,
    Paused,
    Suspended,
    Off,
}

impl Look {
    fn new(model: &Model, machine: &Machine) -> Option<Self> {
        Some(match machine.status {
            Status::Running => match model.pace(&machine.id) {
                None => Self::Unknown,
                Some(Pace { speed, .. }) if speed < FULL_SPEED => Self::Slow(speed),
                Some(Pace {
                    busy: Some(busy), ..
                }) if busy < LITTLE_TO_DO => Self::Resting,
                Some(_) => Self::Full,
            },
            Status::Paused => Self::Paused,
            Status::Suspended => Self::Suspended,
            Status::Off => Self::Off,
            _ => return None,
        })
    }

    fn words(self) -> (String, &'static str) {
        let (title, more) = match self {
            Self::Full => ("Full speed", "Your computer keeps up"),
            Self::Resting => ("Full speed", "Has little to do"),
            Self::Slow(speed) => {
                let title = format!("{speed} % of full speed");
                return (title, "Your computer cannot keep up");
            }
            Self::Unknown => ("Speed not known", ""),
            Self::Paused => ("Paused", "Its time stands still"),
            Self::Suspended => ("Suspended", "Continues where it was"),
            Self::Off => ("Off", ""),
        };
        (title.into(), more)
    }

    /// If it runs and that is known
    fn speed(self) -> Option<u8> {
        match self {
            Self::Full | Self::Resting => Some(100),
            Self::Slow(speed) => Some(speed),
            _ => None,
        }
    }
}

fn colour(speed: u8) -> Color32 {
    if speed < FULL_SPEED {
        style::SLOW
    } else {
        style::KEEPS_UP
    }
}

/// For a card
pub fn show_small(ui: &mut Ui, model: &Model, machine: &Machine) {
    let size = vec2(ui.available_width(), SMALL_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0, DARK);
    if let Some(look) = Look::new(model, machine) {
        let (title, more) = look.words();
        response.widget_info(|| describe(machine, &title, more));
        paint_small(&painter, rect, look);
    }
}

fn describe(machine: &Machine, title: &str, more: &str) -> WidgetInfo {
    let text = format!("Speed of {}: {title}. {more}", machine.name());
    WidgetInfo::labeled(Role::Label, true, text.trim_end())
}

fn paint_small(painter: &Painter, rect: Rect, look: Look) {
    paint_look(painter, rect.left_center() + vec2(32.0, 0.0), look);
    paint_words(painter, rect.left_top() + vec2(64.0, 0.0), look, false);
}

/// The ring and the sign, for the bar of the full screen
pub fn paint_state(painter: &Painter, centre: Pos2, model: &Model, machine: &Machine) {
    if let Some(look) = Look::new(model, machine) {
        paint_look(painter, centre, look);
    }
}

/// The same in few words
pub fn state(model: &Model, machine: &Machine) -> String {
    match Look::new(model, machine) {
        Some(look) if look != Look::Unknown && model.shows_speed() => look.words().0,
        _ => machine.status.label().into(),
    }
}

fn paint_look(painter: &Painter, centre: Pos2, look: Look) {
    if let Some(speed) = look.speed() {
        let width = if look == Look::Resting { 2.5 } else { 5.0 };
        paint_ring(painter, centre, 1.0, Stroke::new(5.0, style::TRACK_ON_DARK));
        let stroke = Stroke::new(width, colour(speed));
        paint_ring(painter, centre, f32::from(speed) / 100.0, stroke);
    } else {
        let stroke = Stroke::new(2.0, style::DIM);
        if look == Look::Paused {
            paint_ring(painter, centre, 1.0, stroke);
        } else {
            let ring = ring(centre, 1.0);
            painter.extend(Shape::dashed_line(&ring, stroke, 3.0, 4.0));
        }
    }
    paint_sign(painter, centre, 10.0, look);
}

/// Clockwise from the top
fn ring(centre: Pos2, part: f32) -> Vec<Pos2> {
    const RADIUS: f32 = 17.0;
    let count = (64.0 * part).ceil().max(1.0) as usize;
    let place = |n| {
        let angle = TAU * part * n as f32 / count as f32 - PI / 2.0;
        centre + RADIUS * vec2(angle.cos(), angle.sin())
    };
    (0..=count).map(place).collect()
}

fn paint_ring(painter: &Painter, centre: Pos2, part: f32, stroke: Stroke) {
    let mut points = ring(centre, part);
    if part >= 1.0 {
        points.pop();
        painter.add(Shape::closed_line(points, stroke));
    } else {
        painter.line(points, stroke);
    }
}

/// Another shape for each state, as large as twice `size`
fn paint_sign(painter: &Painter, centre: Pos2, size: f32, look: Look) {
    let at = |x: f32, y: f32| centre + size * vec2(x, y);
    let stroke = |colour| Stroke::new((0.24 * size).max(2.0), colour);
    match look {
        Look::Full => {
            let points = vec![at(-0.55, 0.0), at(-0.15, 0.42), at(0.6, -0.43)];
            painter.line(points, stroke(style::KEEPS_UP));
        }
        Look::Resting => {
            let point = |n: i32| {
                let x = n as f32 / 8.0;
                at(0.6 * x, -0.25 * (PI * x).sin())
            };
            painter.line((-8..=8).map(point).collect(), stroke(style::KEEPS_UP));
        }
        Look::Slow(_) => {
            painter.line_segment([at(0.0, -0.6), at(0.0, 0.1)], stroke(style::SLOW));
            painter.circle_filled(at(0.0, 0.52), 0.16 * size, style::SLOW);
        }
        Look::Paused => {
            for x in [-0.28, 0.28] {
                painter.line_segment([at(x, -0.45), at(x, 0.45)], stroke(style::PALE_GREY));
            }
        }
        Look::Suspended => {
            painter.circle_filled(centre, 0.62 * size, style::PALE_GREY);
            painter.circle_filled(at(0.34, -0.24), 0.52 * size, DARK);
        }
        Look::Off => {
            painter.line_segment([at(0.0, -0.65), at(0.0, -0.1)], stroke(style::DIM));
            let point = |n| {
                let angle = -PI / 2.0 + 0.7 + (TAU - 1.4) * n as f32 / 24.0;
                at(0.55 * angle.cos(), 0.55 * angle.sin())
            };
            painter.line((0..=24).map(point).collect(), stroke(style::DIM));
        }
        Look::Unknown => {}
    }
}

/// `top` is that of a row as high as the small form.
fn paint_words(painter: &Painter, top: Pos2, look: Look, is_large: bool) {
    let (title, more) = look.words();
    let (size, soft_size, shift) = if is_large {
        (22.0, 15.0, 15.0)
    } else {
        (15.0, 13.0, 9.0)
    };
    let ink = if look.speed().is_some() {
        PALE_INK
    } else {
        style::PALE_GREY
    };
    let middle = top + vec2(0.0, SMALL_HEIGHT / 2.0);
    let shift = if more.is_empty() { 0.0 } else { shift };
    let place = middle - vec2(0.0, shift);
    let left = Align2::LEFT_CENTER;
    painter.text(place, left, title, style::bold_font(size), ink);
    let font = FontId::proportional(soft_size);
    let place = middle + vec2(0.0, shift);
    painter.text(place, left, more, font, style::PALE_GREY);
}

/// For the page of a machine. Shows nothing if nothing was measured.
pub fn show_large(ui: &mut Ui, model: &Model, machine: &Machine) {
    let speeds = model.speeds.get(&machine.id);
    let Some(speeds) = speeds.filter(|_| model.shows_speed()) else {
        return;
    };
    let Some(look) = Look::new(model, machine) else {
        return;
    };
    if speeds.iter().all(|pace| pace.is_none()) {
        return;
    }
    let width = ui.available_width();
    let is_wide = width >= WIDE;
    // Room for the graph, the words below it and its edges
    let graph = GRAPH_HEIGHT + 50.0;
    let height = if is_wide {
        graph
    } else {
        SMALL_HEIGHT + graph + 8.0
    };
    let is_large = ui.available_height() - height >= SCREEN_HEIGHT;
    let height = if is_large { height } else { SMALL_HEIGHT };
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let (title, more) = look.words();
    response.widget_info(|| describe(machine, &title, more));
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 8, DARK);
    if !is_large {
        return paint_small(&painter, rect, look);
    }
    let left = if is_wide { 330.0 } else { 20.0 };
    let words = if is_wide {
        (height - SMALL_HEIGHT) / 2.0
    } else {
        10.0
    };
    paint_words(&painter, rect.min + vec2(20.0, words), look, true);
    let bottom = rect.bottom() - 32.0;
    let place = Rect::from_min_max(
        pos2(rect.left() + left, bottom - GRAPH_HEIGHT),
        pos2(rect.right() - 100.0, bottom),
    );
    paint_horizon(&painter, place, speeds, look);
}

/// The line is at the top while the machine keeps up. What is missing is striped,
/// and the filled part shows how much it does: a slow machine that is busy all
/// the time does little.
fn paint_horizon(painter: &Painter, place: Rect, speeds: &[Option<Pace>], look: Look) {
    let step = place.width() / (SPEED_SECONDS - 1) as f32;
    let point = |second: usize, percent: u8| {
        let up = f32::from(percent.min(100)) / 100.0 * place.height();
        pos2(place.left() + second as f32 * step, place.bottom() - up)
    };
    // Stripes everywhere, and then the ground over all but what is missing
    painter.rect_filled(place, 0, style::MISSING);
    let inside = painter.with_clip_rect(place.intersect(painter.clip_rect()));
    let mut x = place.left() - place.height();
    while x < place.right() {
        let ends = [
            pos2(x, place.bottom()),
            pos2(x + place.height(), place.top()),
        ];
        inside.line_segment(ends, Stroke::new(2.0, style::SLOW));
        x += 8.0;
    }
    let mut ground = Mesh::default();
    let mut busy = Mesh::default();
    let mut lines = vec![];
    for second in 1..SPEED_SECONDS {
        let get = |second: usize| speeds.get(second).copied().flatten();
        let (Some(before), Some(now)) = (get(second - 1), get(second)) else {
            let ends = [point(second - 1, 100), point(second, 100)];
            fill(&mut ground, place, ends, style::DARK_GRAPH);
            continue;
        };
        let ends = [point(second - 1, before.speed), point(second, now.speed)];
        fill(&mut ground, place, ends, style::DARK_GRAPH);
        if let (Some(one), Some(two)) = (before.busy, now.busy) {
            // Nothing can be busier than it is fast.
            let ends = [
                point(second - 1, one.min(before.speed)),
                point(second, two.min(now.speed)),
            ];
            fill(&mut busy, place, ends, style::BUSY);
        }
        lines.push((ends, colour(before.speed.min(now.speed))));
    }
    painter.add(ground);
    painter.add(busy);
    for (ends, colour) in lines {
        painter.line_segment(ends, Stroke::new(3.0, colour));
    }
    let small = FontId::proportional(13.0);
    let right = place.right() + 14.0;
    let (left_centre, grey) = (Align2::LEFT_CENTER, style::PALE_GREY);
    let ceiling = [place.left_top(), place.right_top()];
    painter.extend(Shape::dashed_line(
        &ceiling,
        Stroke::new(1.0, PALE_INK),
        2.0,
        4.0,
    ));
    let top = pos2(right, place.top());
    painter.text(top, left_centre, "Full speed", small.clone(), grey);
    if let (Some(speed), Some(Some(last))) = (look.speed(), speeds.last()) {
        let last = point(speeds.len() - 1, last.speed);
        painter.circle_filled(last, 5.0, colour(speed));
        if speed < FULL_SPEED {
            // Not over the words above it
            let y = point(0, speed).y.max(place.top() + 20.0);
            let font = style::bold_font(15.0);
            let text = format!("{speed} %");
            painter.text(pos2(right, y), left_centre, text, font, style::SLOW);
        }
    }
    let known = || speeds.iter().flatten();
    let mut key = "The last minute".to_string();
    if known().any(|pace| pace.busy.is_some()) {
        key += "    Filled: work done";
    }
    if known().any(|pace| pace.speed < FULL_SPEED) {
        key += "    Striped: what is missing";
    }
    let below = place.left_bottom() + vec2(0.0, 16.0);
    painter.text(below, left_centre, key, small, grey);
}

/// Everything below a line. As one mesh, there are no seams.
fn fill(mesh: &mut Mesh, place: Rect, [one, two]: [Pos2; 2], colour: Color32) {
    let first = mesh.vertices.len() as u32;
    let (left, right) = (pos2(one.x, place.bottom()), pos2(two.x, place.bottom()));
    for corner in [one, two, right, left] {
        mesh.colored_vertex(corner, colour);
    }
    mesh.add_triangle(first, first + 1, first + 2);
    mesh.add_triangle(first, first + 2, first + 3);
}
