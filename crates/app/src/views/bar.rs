//! The bar of the full screen: one row of buttons at every width, and what the
//! machine does below it

use super::{Actions, disc, power_button, screen, speed};
use crate::{
    full::Menu,
    model::{Action, FULL_SPEED, Machine, Model, Page, Power, Preference, SnapshotUse, Status},
    style::{self, DARK, Kind, PALE_GREY, PALE_INK},
};
use egui::{
    Align, Align2, Area, Color32, FontId, Frame, Id, Label, Layout, Margin, Order, Painter, Pos2,
    Rect, Response, RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder,
    WidgetInfo,
    accesskit::Role,
    pos2,
    text::{LayoutJob, TextWrapping},
    vec2,
};
use std::f32::consts::{PI, TAU};
use vblub_control::Usage;
use vblub_manager::{memory, rate};

const MAX_WIDTH: f32 = 1000.0;
/// To the edges of the display
const MARGIN: f32 = 10.0;
const PADDING: f32 = 12.0;
const HEIGHT: f32 = 54.0;
const GAP: f32 = 2.0;
const WIDTH_WITH_WORD: f32 = 74.0;
const WIDTH_OF_SYMBOL: f32 = 44.0;
/// The ring, the name and the state
const NAME_WIDTH: f32 = 200.0;
const RING_WIDTH: f32 = 46.0;
const GRAPH_WIDTH: f32 = 170.0;
const GRAPH_HEIGHT: f32 = 66.0;
/// The last minute
const VALUES: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sign {
    Pause,
    Resume,
    Suspend,
    Snapshot,
    Disc,
    Mute,
    Unmute,
    Paste,
    Picture,
    More,
    Graphs,
    Leave,
}

struct Item {
    sign: Sign,
    word: &'static str,
    help: String,
    /// None if that is not possible now
    action: Option<Action>,
    is_open: bool,
}

fn items(model: &Model, machine: &Machine) -> Vec<Item> {
    let id = &machine.id;
    let status = machine.status;
    let menu = model.full_screen.as_ref().and_then(|full| full.menu);
    let item = |sign, word, help: &str, action, is_possible: bool| Item {
        sign,
        word,
        help: help.into(),
        action: is_possible.then_some(action),
        is_open: false,
    };
    let opens = |sign, word, help: &str, own| Item {
        is_open: menu == Some(own),
        ..item(
            sign,
            word,
            help,
            Action::ShowInFullScreen((menu != Some(own)).then_some(own)),
            true,
        )
    };
    let power = |power| Action::Power(id.clone(), power);
    let has_graphs = !model.preferences.folds_graphs;
    let mut items = vec![
        if status == Status::Paused {
            item(Sign::Resume, "Resume", "Resume", power(Power::Resume), true)
        } else {
            let is_possible = status == Status::Running;
            item(
                Sign::Pause,
                "Pause",
                "Pause",
                power(Power::Pause),
                is_possible,
            )
        },
        item(
            Sign::Suspend,
            "Suspend",
            "Suspend to disk, and leave full screen",
            power(Power::Suspend),
            model.allows(machine, Power::Suspend),
        ),
        item(
            Sign::Snapshot,
            "Snapshot",
            "Take a snapshot",
            Action::TakeSnapshot(id.clone(), machine.suggested_snapshot_name()),
            status.is_on() && SnapshotUse::is_new_possible(machine) && model.can_take_snapshot(id),
        ),
        Item {
            action: status.is_on().then(|| {
                Action::ShowInFullScreen((menu != Some(Menu::Disc)).then_some(Menu::Disc))
            }),
            ..opens(Sign::Disc, "Disc", "Change the disc", Menu::Disc)
        },
        item(
            Sign::Paste,
            "Paste",
            "Type the text of the clipboard",
            Action::TypeClipboard(id.clone()),
            status == Status::Running && !model.typing.contains(id),
        ),
        item(
            Sign::Picture,
            "Picture",
            "Save a picture of the screen",
            Action::SavePicture(id.clone()),
            status.is_on(),
        ),
        opens(Sign::More, "More", "More", Menu::More),
        Item {
            is_open: has_graphs,
            ..item(
                Sign::Graphs,
                "Graphs",
                if has_graphs {
                    "Hide the graphs"
                } else {
                    "Show the graphs"
                },
                Action::Prefer(Preference::FoldsGraphs(has_graphs)),
                true,
            )
        },
        item(
            Sign::Leave,
            "Leave",
            &format!("Leave full screen ({})", model.shortcuts().full_screen),
            Action::LeaveFullScreen,
            true,
        ),
    ];
    // Only for machines that use the speakers
    if let Some(&muted) = model.muted.get(id) {
        let (sign, word, help) = if muted {
            (Sign::Unmute, "Unmute", "Hear the machine again")
        } else {
            (Sign::Mute, "Mute", "Do not hear the machine")
        };
        let action = Action::Mute(id.clone(), !muted);
        let after_disc = items.iter().position(|item| item.sign == Sign::Paste);
        let sound = item(sign, word, help, action, status.is_on());
        items.insert(after_disc.unwrap_or(items.len()), sound);
    }
    items
}

/// How wide a button is, and whether there is room for words and for the name of
/// the machine
fn sizes(width: f32, count: usize) -> (f32, bool, bool) {
    let count = count as f32;
    let fits = |start: f32, button: f32| start + count * (button + GAP) <= width;
    if fits(NAME_WIDTH, WIDTH_WITH_WORD) {
        (WIDTH_WITH_WORD, true, true)
    } else if fits(NAME_WIDTH, WIDTH_OF_SYMBOL) {
        (WIDTH_OF_SYMBOL, false, true)
    } else {
        let room = (width - RING_WIDTH) / count - GAP;
        (room.clamp(8.0, WIDTH_OF_SYMBOL), false, false)
    }
}

pub fn show(ui: &Ui, model: &Model, machine: &Machine, told: Option<&str>, actions: &mut Actions) {
    let ctx = ui.ctx();
    let width = (ctx.content_rect().width() - 2.0 * MARGIN).min(MAX_WIDTH);
    let mut below = None;
    // Without fading: it must not take clicks before it can be seen.
    Area::new(Id::unique("bar of the full screen"))
        .order(Order::Middle)
        .anchor(Align2::CENTER_TOP, vec2(0.0, MARGIN))
        .fade_in(false)
        .show(ctx, |ui| {
            Frame::new()
                .fill(DARK)
                .stroke(Stroke::new(1.0, style::TRACK_ON_DARK))
                .corner_radius(14)
                .inner_margin(Margin::same(PADDING as i8))
                .show(ui, |ui| {
                    ui.set_width(width - 2.0 * PADDING);
                    ui.spacing_mut().item_spacing = vec2(GAP, 8.0);
                    below = show_row(ui, model, machine, actions);
                    show_line(ui, model, machine, told, actions);
                    if !model.preferences.folds_graphs {
                        show_graphs(ui, model, machine);
                    }
                });
        });
    if let Some((menu, place)) = below {
        show_menu(ui, model, machine, menu, place, actions);
    }
}

/// Returns the open menu and where it belongs.
fn show_row(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    actions: &mut Actions,
) -> Option<(Menu, Pos2)> {
    let items = items(model, machine);
    let width = ui.available_width();
    let (button, has_words, has_name) = sizes(width, items.len());
    let menu = model.full_screen.as_ref().and_then(|full| full.menu);
    let mut below = None;
    let toggle = |own| Action::ShowInFullScreen((menu != Some(own)).then_some(own));
    let (row, _) = ui.allocate_exact_size(vec2(width, HEIGHT), Sense::hover());
    let mut left = row.right() - items.len() as f32 * (button + GAP) + GAP;
    let start = Rect::from_min_max(row.min, pos2(left - 8.0, row.bottom()));
    let is_open = menu == Some(Menu::Machines);
    if show_machine(ui, model, machine, start, has_name, is_open) {
        actions.push(toggle(Menu::Machines));
    }
    if is_open {
        below = Some((Menu::Machines, start.left_bottom()));
    }
    for item in items {
        let place = Rect::from_min_size(pos2(left, row.top()), vec2(button, HEIGHT));
        left += button + GAP;
        let response = show_button(ui, place, &item, has_words);
        let own = match item.sign {
            Sign::Disc => Some(Menu::Disc),
            Sign::More => Some(Menu::More),
            _ => None,
        };
        if let Some(own) = own.filter(|own| menu == Some(*own)) {
            below = Some((own, place.left_bottom()));
        }
        if response.clicked()
            && let Some(action) = item.action
        {
            actions.push(action);
        }
    }
    below
}

/// The machine, which is also the button for the others. Returns whether somebody
/// pressed it.
fn show_machine(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    place: Rect,
    has_name: bool,
    is_open: bool,
) -> bool {
    let state = speed::state(model, machine);
    let place = if has_name {
        let widest = NAME_WIDTH + 90.0;
        Rect::from_min_size(place.min, vec2(place.width().min(widest), place.height()))
    } else {
        Rect::from_min_size(place.min, vec2(RING_WIDTH - 2.0, place.height()))
    };
    let id = ui.scope_id().with("machines");
    let response = ui.interact(place, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Other machines"));
    if response.hovered() || is_open {
        // The ring would not be visible on the ground of the other buttons.
        ui.painter().rect_filled(place, 8, style::DARK_GRAPH);
    }
    let centre = pos2(place.left() + 22.0, place.center().y);
    speed::paint_state(ui.painter(), centre, model, machine);
    let tip = if has_name {
        pos2(place.right() - 16.0, place.center().y)
    } else {
        pos2(centre.x, place.bottom() - 2.0)
    };
    let arrow = [vec2(-5.0, -2.5), vec2(0.0, 2.5), vec2(5.0, -2.5)];
    let arrow = arrow.map(|corner| tip + corner).to_vec();
    ui.painter().line(arrow, Stroke::new(2.0, PALE_INK));
    let hover = if has_name {
        "Go to another machine".into()
    } else {
        format!("{}: {state}", machine.name())
    };
    if has_name {
        let words = Rect::from_min_max(
            pos2(place.left() + RING_WIDTH, place.top() + 7.0),
            place.max - vec2(28.0, 0.0),
        );
        ui.scope_builder(UiBuilder::new().max_rect(words), |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            let name = style::strong(machine.name(), 16.0).color(PALE_INK);
            ui.add(Label::new(name).truncate().selectable(false));
            let state = RichText::new(state).size(13.0).color(PALE_GREY);
            ui.add(Label::new(state).truncate().selectable(false));
        });
    }
    style::show_focus(ui, &response);
    response.on_hover_text(hover).clicked()
}

/// All others, and the way back to the window
fn show_machines(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    const ROW: f32 = 56.0;
    let width = 320.0_f32.min(ui.ctx().content_rect().width() - 60.0);
    ui.set_width(width);
    // The menu begins below the buttons, and one more button is under the list.
    let height = ui.ctx().content_rect().height() - 180.0;
    let list = ScrollArea::vertical().max_height(height.max(ROW));
    list.show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for other in model.others(&machine.id) {
            let what = match other.status {
                Status::Suspended => "Suspended, continues",
                Status::Off => "Off, starts",
                status => status.label(),
            };
            let is_possible = other.status.is_on() || other.status.allows(Power::Start);
            let sense = if is_possible {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (rect, response) = ui.allocate_exact_size(vec2(width, ROW), sense);
            let label = format!("{}: {what}", other.name());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, is_possible, &label));
            let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            if response.hovered() && is_possible {
                painter.rect_filled(rect, 8, style::TRACK_ON_DARK);
            }
            let picture = Rect::from_min_size(rect.min + vec2(6.0, 4.0), vec2(64.0, 48.0));
            painter.rect_filled(picture, 4, style::DARK_GRAPH);
            let known = model.screens.get(&other.id);
            if let Some(known) = known.and_then(|screen| screen.picture) {
                screen::paint(ui, picture, known, other.status == Status::Running);
            }
            let ink = if is_possible { PALE_INK } else { style::DIM };
            let left = picture.right() + 12.0;
            let words = |y: f32, text: &str, font: FontId, ink| {
                let room = rect.right() - left - 8.0;
                let mut job = LayoutJob::simple_singleline(text.into(), font, ink);
                job.wrap = TextWrapping::truncate_at_width(room);
                let text = painter.layout_job(job);
                painter.galley(pos2(left, rect.top() + y), text, ink);
            };
            words(9.0, other.name(), style::bold_font(15.0), ink);
            words(30.0, what, FontId::proportional(13.0), PALE_GREY);
            style::show_focus(ui, &response);
            if response.clicked() {
                actions.push(Action::ShowInFullScreen(None));
                actions.push(Action::FillWith(other.id.clone()));
            }
        }
    });
    if style::button(ui, Kind::Dark, "All machines").clicked() {
        actions.push(Action::LeaveFullScreen);
        actions.push(Action::Open(Page::All));
    }
}

fn show_button(ui: &mut Ui, place: Rect, item: &Item, has_word: bool) -> Response {
    let is_possible = item.action.is_some();
    let sense = if is_possible {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(place, ui.scope_id().with(item.word), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, is_possible, item.word));
    let is_leave = item.sign == Sign::Leave;
    let fill = match (is_leave, response.hovered() && is_possible) {
        (true, false) => style::BLUE,
        (true, true) => style::DARK_BLUE,
        (false, false) if !item.is_open => Color32::TRANSPARENT,
        _ => style::TRACK_ON_DARK,
    };
    let painter = ui.painter();
    painter.rect_filled(place, 8, fill);
    let ink = if is_possible { PALE_INK } else { style::DIM };
    let lift = if has_word { 8.0 } else { 0.0 };
    // Smaller on very narrow displays
    let size = (place.width() / 2.0 - 2.0).min(11.0);
    paint(
        painter,
        place.center() - vec2(0.0, lift),
        size,
        item.sign,
        ink,
        fill,
    );
    if has_word {
        let below = place.center() + vec2(0.0, 16.0);
        let font = FontId::proportional(12.5);
        painter.text(below, Align2::CENTER_CENTER, item.word, font, ink);
    }
    style::show_focus(ui, &response);
    response.on_hover_text(&item.help)
}

/// Draws a symbol that is about twice `size` large.
fn paint(painter: &Painter, centre: Pos2, size: f32, sign: Sign, ink: Color32, ground: Color32) {
    let at = |x: f32, y: f32| centre + size * vec2(x, y);
    let stroke = Stroke::new((0.17 * size).max(1.0), ink);
    let line = |points: &[(f32, f32)]| {
        let points = points.iter().map(|(x, y)| at(*x, *y)).collect();
        painter.line(points, stroke);
    };
    let frame = |[left, top, right, bottom]: [f32; 4]| {
        let rect = Rect::from_min_max(at(left, top), at(right, bottom));
        painter.rect_stroke(rect, 0.15 * size, stroke, StrokeKind::Middle);
    };
    match sign {
        Sign::Pause => {
            for x in [-0.55, 0.15] {
                let bar = Rect::from_min_max(at(x, -0.7), at(x + 0.4, 0.7));
                painter.rect_filled(bar, 0.1 * size, ink);
            }
        }
        Sign::Resume => {
            let points = vec![at(-0.5, -0.75), at(0.75, 0.0), at(-0.5, 0.75)];
            painter.add(Shape::convex_polygon(points, ink, Stroke::NONE));
        }
        Sign::Suspend => {
            painter.circle_filled(centre, 0.8 * size, ink);
            let ground = if ground == Color32::TRANSPARENT {
                DARK
            } else {
                ground
            };
            painter.circle_filled(at(0.4, -0.3), 0.68 * size, ground);
        }
        Sign::Snapshot => {
            // A clock that goes back
            let point = |n| {
                let angle = -PI + 0.35 + (TAU - 0.9) * n as f32 / 24.0;
                at(0.8 * angle.cos(), 0.8 * angle.sin())
            };
            painter.line((0..=24).map(point).collect(), stroke);
            line(&[(-1.0, -0.65), (-0.75, -0.2), (-0.3, -0.45)]);
            line(&[(0.0, -0.4), (0.0, 0.05), (0.35, 0.25)]);
        }
        Sign::Disc => {
            painter.circle_stroke(centre, 0.85 * size, stroke);
            painter.circle_stroke(centre, 0.25 * size, stroke);
        }
        Sign::Mute | Sign::Unmute => {
            // A loudspeaker as it is now: with waves, or with a cross
            let points = [
                (-0.9, -0.3),
                (-0.5, -0.3),
                (-0.05, -0.7),
                (-0.05, 0.7),
                (-0.5, 0.3),
                (-0.9, 0.3),
                (-0.9, -0.3),
            ];
            line(&points);
            if sign == Sign::Unmute {
                line(&[(0.35, -0.3), (0.95, 0.3)]);
                line(&[(0.35, 0.3), (0.95, -0.3)]);
            } else {
                for radius in [0.4, 0.8] {
                    let point = |n| {
                        let angle = 0.8 * (n as f32 / 6.0 - 1.0);
                        at(0.1 + radius * angle.cos(), radius * angle.sin())
                    };
                    painter.line((0..=12).map(point).collect(), stroke);
                }
            }
        }
        Sign::Paste => {
            frame([-0.65, -0.65, 0.65, 0.9]);
            let clip = Rect::from_min_max(at(-0.35, -0.95), at(0.35, -0.45));
            painter.rect_filled(clip, 0.1 * size, ink);
            line(&[(-0.3, 0.05), (0.3, 0.05)]);
            line(&[(-0.3, 0.45), (0.3, 0.45)]);
        }
        Sign::Picture => {
            frame([-0.95, -0.45, 0.95, 0.75]);
            line(&[(-0.4, -0.45), (-0.25, -0.8), (0.25, -0.8), (0.4, -0.45)]);
            painter.circle_stroke(at(0.0, 0.15), 0.35 * size, stroke);
        }
        Sign::More => {
            for x in [-0.6, 0.0, 0.6] {
                painter.circle_filled(at(x, 0.0), 0.17 * size, ink);
            }
        }
        Sign::Graphs => {
            line(&[(-0.85, -0.8), (-0.85, 0.8), (0.9, 0.8)]);
            line(&[(-0.5, 0.35), (-0.1, -0.2), (0.25, 0.1), (0.8, -0.6)]);
        }
        Sign::Leave => {
            // Two corners that point inwards
            for one in [-1.0, 1.0] {
                line(&[
                    (one * 0.2, one * 0.8),
                    (one * 0.2, one * 0.2),
                    (one * 0.8, one * 0.2),
                ]);
                line(&[(one * 0.2, one * 0.2), (one * 0.85, one * 0.85)]);
            }
        }
    }
}

/// What happened, a question, or how to go on. Always one line, so that nothing
/// jumps.
fn show_line(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    told: Option<&str>,
    actions: &mut Actions,
) {
    let id = &machine.id;
    let going_to = model.full_screen.as_ref().and_then(|full| full.going_to());
    let going_to = going_to.and_then(|id| model.machine(id));
    style::bar(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let asked = model.sure_text.as_ref().filter(|(own, _)| own == id);
            let text = if let Some((_, text)) = asked {
                if style::button(ui, Kind::Dark, "Cancel").clicked() {
                    actions.push(Action::CancelQuestion);
                }
                if style::button(ui, Kind::Main, "Type it").clicked() {
                    actions.push(Action::TypeLines);
                }
                format!(
                    "Type {} lines? Each line end is the Enter key, which can start commands.",
                    text.lines().count()
                )
            } else if model.typing.contains(id) {
                if style::button(ui, Kind::Dark, "Stop typing").clicked() {
                    actions.push(Action::StopTyping(id.clone()));
                }
                "Typing the text of the clipboard".into()
            } else if let Some(other) = going_to {
                format!("{} starts. You go there as soon as it runs.", other.name())
            } else if let Some(told) = told {
                told.into()
            } else if machine.status == Status::Running {
                format!(
                    "Click the screen or press {} to use the machine.",
                    model.shortcuts().release
                )
            } else {
                machine.status.label().into()
            };
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let label = RichText::new(&text).size(14.0).color(PALE_INK);
                ui.add(Label::new(label).truncate().selectable(false))
                    .on_hover_text(&text);
            });
        });
    });
}

fn show_graphs(ui: &mut Ui, model: &Model, machine: &Machine) {
    let id = &machine.id;
    let usage = model.usage.get(id);
    let history = model.history.get(id);
    let last = |value: fn(&Usage) -> f32| -> Vec<Option<f32>> {
        let all = history.into_iter().flatten().map(|one| Some(value(one)));
        let all: Vec<_> = all.collect();
        all[all.len().saturating_sub(VALUES)..].to_vec()
    };
    let text = |text: fn(&Usage) -> String| usage.map_or_else(|| "–".into(), text);
    // Without a least one, a few bytes would look like much.
    let least = 100_000.0;
    let mut graphs = vec![];
    if model.shows_speed() {
        let pace = model.pace(id);
        let speeds = model.speeds.get(id);
        let speeds = speeds.into_iter().flatten();
        let speeds = speeds.map(|one| one.map(|one| f32::from(one.speed)));
        let is_slow = pace.is_some_and(|pace| pace.speed < FULL_SPEED);
        let colour = if is_slow {
            style::SLOW
        } else {
            style::KEEPS_UP
        };
        let value = pace.map_or_else(|| "–".into(), |pace| format!("{} %", pace.speed));
        graphs.push(("Speed", value, speeds.collect(), 100.0, colour));
    }
    let ink = style::KEEPS_UP;
    let processor = last(|usage| usage.processor.into());
    let percent = text(|usage| format!("{} %", usage.processor));
    graphs.push(("Processor", percent, processor, 100.0, ink));
    let disks = last(|usage| usage.disks as f32);
    graphs.push(("Disks", text(|usage| rate(usage.disks)), disks, least, ink));
    let network = last(|usage| usage.network as f32);
    let now = text(|usage| rate(usage.network));
    graphs.push(("Network", now, network, least, ink));

    let width = ui.available_width();
    let columns = if width >= 4.0 * GRAPH_WIDTH {
        graphs.len()
    } else {
        2
    };
    const BETWEEN: f32 = 8.0;
    let size = vec2(
        ((width + BETWEEN) / columns as f32 - BETWEEN).floor(),
        GRAPH_HEIGHT,
    );
    for row in graphs.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = BETWEEN;
            for (name, value, values, most, colour) in row {
                let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
                let label = format!("{name}: {value}");
                response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
                let painter = ui.painter().with_clip_rect(rect);
                painter.rect_filled(rect, 8, style::DARK_GRAPH);
                let small = FontId::proportional(12.5);
                let corner = rect.min + vec2(10.0, 13.0);
                painter.text(corner, Align2::LEFT_CENTER, name, small, PALE_GREY);
                let corner = pos2(rect.right() - 10.0, corner.y);
                let ink = if *colour == style::SLOW {
                    *colour
                } else {
                    PALE_INK
                };
                let font = style::bold_font(13.5);
                painter.text(corner, Align2::RIGHT_CENTER, value, font, ink);
                let place =
                    Rect::from_min_max(rect.min + vec2(10.0, 27.0), rect.max - vec2(10.0, 8.0));
                paint_values(&painter, place, values, *most, *colour);
            }
        });
    }
    let picture = model.screens.get(id).and_then(|screen| screen.picture);
    let shown = model.shown.first().filter(|shown| shown.id == *id);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 22.0;
        let small = |ui: &mut Ui, text: String| {
            let text = RichText::new(text).size(12.5).color(PALE_GREY);
            ui.add(Label::new(text).selectable(false));
        };
        if let Ok(settings) = &machine.settings {
            small(ui, format!("Memory {}", memory(settings.memory)));
        }
        if let (Some(picture), Some(shown)) = (picture, shown) {
            let [width, height] = picture.size;
            let change = match shown.area.width.cmp(&width) {
                std::cmp::Ordering::Less => ", made smaller",
                std::cmp::Ordering::Equal => "",
                std::cmp::Ordering::Greater => ", enlarged",
            };
            small(ui, format!("{width} x {height}{change}"));
        }
        small(ui, "Last minute".into());
    });
}

/// The newest at the right, one step for each second
fn paint_values(
    painter: &Painter,
    place: Rect,
    values: &[Option<f32>],
    least: f32,
    colour: Color32,
) {
    let most = values.iter().flatten().copied().fold(least, f32::max);
    let step = place.width() / (VALUES - 1) as f32;
    let mut points = vec![];
    let finish = |points: &mut Vec<Pos2>| {
        painter.line(std::mem::take(points), Stroke::new(1.8, colour));
    };
    for (age, value) in values.iter().rev().take(VALUES).enumerate() {
        match value {
            Some(value) => points.push(pos2(
                place.right() - age as f32 * step,
                place.bottom() - value / most * place.height(),
            )),
            None => finish(&mut points),
        }
    }
    finish(&mut points);
}

fn show_menu(
    ui: &Ui,
    model: &Model,
    machine: &Machine,
    menu: Menu,
    place: Pos2,
    actions: &mut Actions,
) {
    Area::new(Id::unique("menu of the full screen"))
        .order(Order::Foreground)
        .fixed_pos(place + vec2(0.0, 6.0))
        .constrain(true)
        .fade_in(false)
        .show(ui.ctx(), |ui| {
            Frame::new()
                .fill(DARK)
                .stroke(Stroke::new(1.0, style::DIM))
                .corner_radius(10)
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    match menu {
                        Menu::Machines => show_machines(ui, model, machine, actions),
                        Menu::Disc => {
                            if disc::show_menu(ui, machine, Kind::Dark, actions) {
                                actions.push(Action::ShowInFullScreen(None));
                            }
                        }
                        Menu::More => show_more(ui, model, machine, actions),
                    }
                });
        });
}

fn show_more(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    // These two ask, as in the window.
    for power in [Power::Reset, Power::Off] {
        power_button(ui, model, machine, power, Kind::Dark, actions);
    }
    if style::button(ui, Kind::Dark, "Settings of the machine").clicked() {
        actions.push(Action::OpenSettings(machine.id.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_are_in_one_row_at_every_width() {
        for count in [9, 10] {
            for width in (320..=1000).map(|width| width as f32 - 2.0 * PADDING) {
                let (button, has_words, has_name) = sizes(width, count);
                let start = if has_name { NAME_WIDTH } else { RING_WIDTH };
                assert!(
                    start + count as f32 * (button + GAP) <= width + 0.01,
                    "{width}"
                );
                assert!(button >= 20.0 && (has_name || !has_words), "{width}");
            }
            let widest = MAX_WIDTH - 2.0 * PADDING;
            assert_eq!(sizes(widest, count), (WIDTH_WITH_WORD, true, true));
        }
    }
}
