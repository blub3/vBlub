//! The snapshots of a machine: a tree if there is room for it, otherwise a list
//! with the same lines. Both have the same order for the keyboard and for screen
//! readers.

use super::{Actions, copies};
use crate::{
    model::{Action, Machine, Model, Moment, SnapshotUse, Status},
    style::{self, Kind},
};
use egui::{
    Align2, FontId, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, epaint::text::LayoutJob,
    pos2, text::TextWrapping, vec2,
};
use vblub_manager::{Automatic, Often, SnapshotSize, date, size};

const BOX: egui::Vec2 = vec2(192.0, 96.0);
const GAP: egui::Vec2 = vec2(46.0, 20.0);
const LINE_HEIGHT: f32 = 56.0;
const LINE_GAP: f32 = 8.0;
/// How far a branch of the list is to the right of what it comes from
const INDENT: f32 = 24.0;
/// Deeper branches have no more room.
const MAX_INDENT: usize = 5;
const MARGIN: f32 = 12.0;

/// Where a snapshot is. What the machine has now is the last one of all.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    at: usize,
    before: Option<usize>,
    /// The machine has it now, or came from it.
    is_on_way: bool,
    column: usize,
    /// In the tree. Between those of its branches
    row: f32,
    /// In the list
    indent: usize,
}

/// In the order of the list: what came from a snapshot follows it, and the way to what
/// the machine has now is at the end. `before` is always an earlier one.
fn places(before: &[Option<usize>]) -> Vec<Place> {
    let mut is_on_way = vec![false; before.len()];
    let mut next = before.len().checked_sub(1);
    while let Some(at) = next {
        is_on_way[at] = true;
        next = before[at];
    }
    let mut after = vec![vec![]; before.len()];
    let mut first = vec![];
    for (at, before) in before.iter().enumerate() {
        before
            .map_or(&mut first, |before| &mut after[before])
            .push(at);
    }
    for branches in after.iter_mut().chain([&mut first]) {
        branches.sort_by_key(|at| is_on_way[*at]);
    }

    let mut places = Vec::new();
    // Those that come next are at the end.
    let mut open: Vec<_> = first.iter().rev().map(|at| (*at, 0, 0)).collect();
    while let Some((at, column, indent)) = open.pop() {
        places.push(Place {
            at,
            before: before[at],
            is_on_way: is_on_way[at],
            column,
            row: 0.0,
            indent,
        });
        for (from_end, next) in after[at].iter().rev().enumerate() {
            // The last one stays below it.
            let indent = if from_end == 0 { indent } else { indent + 1 };
            open.push((*next, column + 1, indent));
        }
    }

    // From above: the way to now, and later ones before that are further down. All
    // branches of a snapshot are known when it is its turn.
    let mut rows = vec![0.0; before.len()];
    let mut free = 0.0;
    for place in places.iter_mut().rev() {
        let branches = &after[place.at];
        rows[place.at] = match (branches.first(), branches.last()) {
            (Some(first), Some(last)) => (rows[*first] + rows[*last]) / 2.0,
            _ => {
                free += 1.0;
                free - 1.0
            }
        };
        place.row = rows[place.at];
    }
    places
}

fn space(size: SnapshotSize) -> String {
    let kind = if size.memory.is_some() {
        "Open programs"
    } else {
        "Only the disks"
    };
    format!("{kind}, {}", vblub_manager::size(size.total()))
}

/// What a box says
struct Texts {
    title: String,
    below: String,
    space: String,
    is_now: bool,
    is_chosen: bool,
}

fn write(
    ui: &Ui,
    start: Pos2,
    align: Align2,
    width: f32,
    text: &str,
    font: FontId,
    ink: egui::Color32,
) {
    let mut job = LayoutJob::simple_singleline(text.into(), font, ink);
    job.wrap = TextWrapping::truncate_at_width(width);
    let galley = ui.painter().layout_job(job);
    let rect = align.anchor_size(start, galley.size());
    ui.painter().galley(rect.min, galley, ink);
}

/// A box that can be chosen, except the one of now
fn show_box(ui: &mut Ui, rect: Rect, texts: &Texts, is_line: bool) -> Response {
    let sense = if texts.is_now {
        Sense::hover()
    } else {
        Sense::click()
    };
    let response = ui.allocate_rect(rect, sense);
    let is_enabled = ui.is_enabled();
    let label = format!("{}, {}, {}", texts.title, texts.below, texts.space);
    response.widget_info(|| {
        if texts.is_now {
            egui::WidgetInfo::labeled(egui::accesskit::Role::Label, is_enabled, &label)
        } else {
            let role = egui::accesskit::Role::Button;
            egui::WidgetInfo::selected(role, is_enabled, texts.is_chosen, &label)
        }
    });
    let (fill, edge) = if texts.is_chosen {
        (style::PALE_BLUE, Stroke::new(2.0, style::BLUE))
    } else if response.hovered() && !texts.is_now {
        (style::GRAPH, Stroke::new(1.0, style::EDGE))
    } else {
        (style::CARD, Stroke::new(1.0, style::EDGE))
    };
    ui.painter().rect(rect, 8, fill, edge, StrokeKind::Inside);
    style::show_focus(ui, &response);
    let ink = if texts.is_now {
        style::BLUE
    } else {
        style::INK
    };
    let (bold, small) = (style::bold_font(15.0), FontId::proportional(13.0));
    let inner = rect.shrink2(vec2(MARGIN, 9.0));
    let width = inner.width();
    let left_top = Align2::LEFT_TOP;
    write(ui, inner.min, left_top, width, &texts.title, bold, ink);
    if is_line {
        let text = format!("{}  –  {}", texts.below, texts.space);
        let start = inner.left_bottom();
        write(
            ui,
            start,
            Align2::LEFT_BOTTOM,
            width,
            &text,
            small,
            style::SOFT_INK,
        );
    } else {
        let start = inner.min + vec2(0.0, 21.0);
        write(
            ui,
            start,
            left_top,
            width,
            &texts.below,
            small.clone(),
            style::SOFT_INK,
        );
        let start = inner.left_bottom();
        write(
            ui,
            start,
            Align2::LEFT_BOTTOM,
            width,
            &texts.space,
            small,
            style::SOFT_INK,
        );
    }
    response
}

/// Draws the ways between the snapshots; that to now over the others.
fn show_ways(ui: &Ui, places: &[Place], corner: impl Fn(&Place, &Place) -> [Pos2; 4]) {
    for is_on_way in [false, true] {
        let colour = if is_on_way { style::BLUE } else { style::EDGE };
        for place in places.iter().filter(|place| place.is_on_way == is_on_way) {
            let before = places.iter().find(|other| Some(other.at) == place.before);
            if let Some(before) = before {
                let points = corner(before, place).to_vec();
                ui.painter().line(points, Stroke::new(2.0, colour));
            }
        }
    }
}

pub fn show(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    ui.label(style::title("Snapshots"));
    let help = "Go back to any of them. What you have now is kept as a snapshot first.";
    ui.label(style::soft(help));
    let snapshots = match &machine.snapshots {
        Ok(snapshots) => snapshots,
        Err(problem) => {
            style::banner(ui, problem, None);
            return;
        }
    };
    if snapshots.is_empty() {
        let text = "There is none yet. A snapshot takes only the space of what changes afterwards, \
                    and of the memory if the machine is on.";
        ui.label(style::soft(text));
    } else {
        show_all(ui, model, machine, snapshots, actions);
    }
    show_new(ui, model, machine, actions);
}

fn show_all(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    snapshots: &[Moment],
    actions: &mut Actions,
) {
    let before = snapshots.iter().map(|one| one.before);
    let places = places(&before.chain([machine.now.before]).collect::<Vec<_>>());
    // Asking for something also chooses it.
    if let Some((id, name, _)) = &model.sure_snapshot
        && *id == machine.id
    {
        model.chosen_snapshot = Some(name.clone());
    }
    let chosen = model.chosen_snapshot.clone();
    let texts = |place: &Place| match snapshots.get(place.at) {
        Some(snapshot) => Texts {
            title: snapshot.name.clone(),
            below: date(snapshot.time),
            space: space(snapshot.size),
            is_now: false,
            is_chosen: chosen.as_ref() == Some(&snapshot.name),
        },
        None => Texts {
            title: "Now".into(),
            below: machine.status.label().into(),
            space: "Not a snapshot yet".into(),
            is_now: true,
            is_chosen: false,
        },
    };
    let mut choose = |place: &Place, response: &Response| {
        if response.clicked() {
            model.chosen_snapshot = snapshots.get(place.at).map(|one| one.name.clone());
            // The old question was about another one.
            if model.sure_snapshot.is_some() {
                actions.push(Action::CancelQuestion);
            }
        }
    };

    let columns = places.iter().map(|place| place.column).max().unwrap_or(0) + 1;
    let width = columns as f32 * (BOX.x + GAP.x) - GAP.x;
    ui.add_space(4.0);
    if width <= ui.available_width() {
        let start = ui.cursor().min;
        let rect_of = |place: &Place| {
            let step = BOX + GAP;
            let at = vec2(place.column as f32 * step.x, place.row * step.y);
            Rect::from_min_size(start + at, BOX)
        };
        show_ways(ui, &places, |before, place| {
            let (from, to) = (rect_of(before).right_center(), rect_of(place).left_center());
            let middle = to.x - GAP.x / 2.0;
            [from, pos2(middle, from.y), pos2(middle, to.y), to]
        });
        let mut all = Rect::from_min_size(start, vec2(1.0, 1.0));
        ui.scope(|ui| {
            for place in &places {
                all |= rect_of(place);
                let response = show_box(ui, rect_of(place), &texts(place), false);
                choose(place, &response);
            }
        });
        ui.advance_cursor_after_rect(all);
        let found = snapshots
            .iter()
            .find(|one| model.chosen_snapshot.as_ref() == Some(&one.name));
        if let Some(snapshot) = found {
            ui.separator();
            ui.label(style::strong(&snapshot.name, 16.0));
            show_chosen(ui, model, machine, snapshot, actions);
        } else {
            ui.label(style::soft("Choose a snapshot to use it."));
        }
        return;
    }

    // The question about the chosen one is below it, so the places are only known
    // afterwards.
    let left = ui.cursor().min.x;
    let mut rects = vec![Rect::NOTHING; places.len()];
    for place in &places {
        let indent = place.indent.min(MAX_INDENT) as f32 * INDENT + INDENT;
        let start = ui.cursor().min + vec2(indent, 0.0);
        let end = pos2(ui.max_rect().right(), start.y + LINE_HEIGHT);
        let rect = Rect::from_min_max(start, end);
        rects[place.at] = rect;
        let texts = texts(place);
        let response = show_box(ui, rect, &texts, true);
        if response.clicked() {
            model.chosen_snapshot = Some(texts.title.clone());
            if model.sure_snapshot.is_some() {
                actions.push(Action::CancelQuestion);
            }
        }
        if let Some(snapshot) = snapshots.get(place.at)
            && texts.is_chosen
        {
            let place = ui.cursor().with_min_x(start.x + MARGIN);
            let below = ui.scope_builder(egui::UiBuilder::new().max_rect(place), |ui| {
                show_chosen(ui, model, machine, snapshot, actions);
            });
            ui.advance_cursor_after_rect(below.response.rect.with_min_x(left));
        }
        ui.add_space(LINE_GAP - ui.spacing().item_spacing.y);
    }
    show_ways(ui, &places, |before, place| {
        let (from, to) = (rects[before.at], rects[place.at].left_center());
        let x = from.left() - INDENT / 2.0;
        let start = from.left_center();
        [start, pos2(x, start.y), pos2(x, to.y), to]
    });
    ui.add_space(LINE_GAP);
}

fn show_chosen(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    snapshot: &Moment,
    actions: &mut Actions,
) {
    let name = &snapshot.name;
    let has_memory = snapshot.size.memory.is_some();
    let asked = model.sure_snapshot.as_ref();
    let asked = asked.filter(|(id, asked, _)| *id == machine.id && asked == name);
    let asked = asked.map(|(.., purpose)| *purpose);
    let is_possible = |purpose: SnapshotUse| purpose.is_possible(machine) && !model.is_closing;
    let texts = |ui: &mut Ui| {
        ui.label(style::soft(if has_memory {
            "Goes on exactly there, with everything that was open."
        } else {
            "Only the disks: the system starts from them as they were."
        }));
        let hint = match machine.status {
            Status::Running | Status::Paused | Status::TakingSnapshot => {
                "To go back, suspend the machine or shut it down first."
            }
            Status::Suspended => "It can only move to the trash while the machine is off.",
            _ => "",
        };
        if !hint.is_empty() {
            ui.label(style::soft(hint));
        }
    };
    style::line(ui, texts, |ui, ()| {
        ui.horizontal(|ui| {
            for (purpose, kind, text) in [
                (SnapshotUse::GoBack, Kind::Main, "Go back to this…"),
                (SnapshotUse::Delete, Kind::Normal, "Move to trash…"),
            ] {
                let is_enabled = is_possible(purpose) && asked.is_none();
                ui.add_enabled_ui(is_enabled, |ui| {
                    if style::button(ui, kind, text).clicked() {
                        let id = machine.id.clone();
                        actions.push(Action::AskSnapshot(id, name.clone(), purpose));
                    }
                });
            }
        });
    });
    let Some(purpose) = asked else {
        return;
    };
    style::question(ui, (&machine.id, name, purpose), |ui| {
        match purpose {
            SnapshotUse::GoBack => ask_to_go_back(ui, machine, snapshot),
            SnapshotUse::Delete => {
                let text = format!(
                    "Delete “{name}”? It moves to the trash, so this frees no space until somebody \
                 empties that. The disks of the machine stay as they are now."
                );
                ui.label(text);
            }
        }
        ui.horizontal(|ui| {
            let (kind, text) = match purpose {
                SnapshotUse::GoBack => (Kind::Main, "Go back now"),
                SnapshotUse::Delete => (Kind::Danger, "Move to trash now"),
            };
            ui.add_enabled_ui(is_possible(purpose), |ui| {
                if style::answer(ui, kind, text) {
                    let id = machine.id.clone();
                    actions.push(Action::UseSnapshot(id, name.clone(), purpose));
                }
            });
            if style::button(ui, Kind::Normal, "Cancel").clicked() {
                actions.push(Action::CancelQuestion);
            }
        });
    });
}

fn ask_to_go_back(ui: &mut Ui, machine: &Machine, snapshot: &Moment) {
    let kept = size(machine.now.size.total());
    let kept = if machine.now.size.memory.is_some() {
        format!("{kept} with its open programs")
    } else {
        kept
    };
    let until = match machine.automatic {
        Ok(Some(_)) => {
            "It counts as an automatic one, so it goes for good after enough newer ones."
        }
        _ => "You can delete that one later.",
    };
    ui.label(format!(
        "Go back to “{}”? What you have now is kept as a snapshot first, and goes on taking its \
         space, {kept}. {until}",
        snapshot.name
    ));
    let lines = |ui: &mut Ui| {
        for line in &snapshot.differences {
            ui.label(style::soft(format!("•  {line}")));
        }
    };
    if snapshot.size.memory.is_some() {
        ui.label(
            "The hardware and the disc in the drive become those of then, too. The name, the \
             network, and the shared folder stay as they are now.",
        );
        lines(ui);
        ui.label(
            "The clock of the system then shows the time of the snapshot, usually until its next \
             restart.",
        );
    } else if !snapshot.differences.is_empty() {
        ui.label("The settings stay as they are now, but some were different then:");
        lines(ui);
    }
}

fn show_new(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    let discards = copies::discards_changes(machine);
    let help = match machine.status {
        _ if discards => "Not while the machine discards its changes.",
        _ if !model.can_save(&machine.id) => "Not while the machine is without its real disk.",
        _ if !model.can_take_snapshot(&machine.id) => {
            "Not while the machine has a USB device of this computer. Take it back first."
        }
        Status::Running => {
            "With its open programs. The machine stands still for some seconds, and its connections \
             to other computers break."
        }
        Status::Paused => "With its open programs. Its connections to other computers break.",
        Status::TakingSnapshot => "The machine goes on in a moment.",
        Status::Suspended => "With its open programs, because the machine is suspended.",
        Status::Off => "Only the disks. Of a machine that is on, its open programs, too.",
        _ => "",
    };
    let can_save = model.can_take_snapshot(&machine.id);
    let is_possible = SnapshotUse::is_new_possible(machine) && can_save && !model.is_closing;
    ui.add_enabled_ui(is_possible, |ui| {
        style::row(ui, "New snapshot", help, |ui, label| {
            let suggested = machine.suggested_snapshot_name();
            let name = copies::name_field(ui, &mut model.snapshot_name, suggested, label);
            if style::button(ui, Kind::Main, "Take snapshot").clicked() {
                actions.push(Action::TakeSnapshot(machine.id.clone(), name));
            }
        });
    });
}

/// How much the automatic ones may take, by those that are there. None if there is
/// nothing to go by
fn likely_space(machine: &Machine, kept: usize) -> Option<u64> {
    let snapshots = machine.snapshots.as_ref().ok()?;
    // The first of all has the whole system.
    let known = snapshots
        .iter()
        .filter(|one| one.is_automatic && one.before.is_some());
    let sizes: Vec<_> = known.map(|one| one.size.total()).collect();
    let average = sizes.iter().sum::<u64>().checked_div(sizes.len() as u64)?;
    Some(average * kept as u64)
}

pub fn show_automatic(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let automatic = match &machine.automatic {
        Ok(automatic) => *automatic,
        Err(problem) => {
            style::banner(ui, problem, None);
            return;
        }
    };
    let settings = machine.settings.as_ref();
    let hint = match settings {
        Ok(settings) if settings.discards_changes => {
            Some("Not while the machine discards its changes.")
        }
        Ok(settings) if settings.locked => Some("Not while the machine is locked."),
        _ => None,
    };
    let is_possible = !model.is_closing;
    let mut new = automatic;
    let texts = |ui: &mut Ui| {
        let title = ui.label(style::title("Automatic snapshots")).id;
        let text = "While the machine runs, or at each start. The oldest automatic one goes for \
                    good, not to the trash; yours always stay.";
        ui.label(style::soft(text));
        if let Some(hint) = hint {
            ui.label(hint);
        }
        title
    };
    style::line(ui, texts, |ui, title| {
        // Off is always possible.
        let is_possible = is_possible && (hint.is_none() || automatic.is_some());
        ui.add_enabled_ui(is_possible, |ui| {
            let mut is_on = automatic.is_some();
            if style::switch(ui, &mut is_on, title) {
                new = is_on.then_some(Automatic {
                    often: Often::Hour,
                    kept: 5,
                });
            }
        });
    });
    if let Some(automatic) = &mut new
        && machine.automatic != Ok(None)
    {
        ui.add_enabled_ui(is_possible && hint.is_none(), |ui| {
            let help = match automatic.often {
                Often::Hour | Often::Day => {
                    "Not in the first ten minutes. Each time, the machine stands still for some \
                     seconds, and its connections to other computers break."
                }
                Often::Start => {
                    "Before the system begins. Only the disks, unless it was suspended."
                }
            };
            style::row(ui, "How often", help, |ui, _| {
                let often = [
                    (Often::Hour, "Every hour"),
                    (Often::Day, "Every day"),
                    (Often::Start, "At each start"),
                ];
                style::choice(ui, &mut automatic.often, &often);
            });
            let help = match likely_space(machine, automatic.kept) {
                Some(space) => format!(
                    "About {} on this computer, by the last ones. Those from before going back \
                     count, too.",
                    size(space)
                ),
                None => {
                    "Each takes what changed on the disks, and the memory if the machine is on. \
                         Those from before going back count, too."
                        .into()
                }
            };
            style::row(ui, "How many are kept", &help, |ui, _| {
                let mut kept = [3, 5, 10].map(|kept| (kept, kept.to_string())).to_vec();
                // The command line can have chosen another number.
                if !kept.iter().any(|(kept, _)| *kept == automatic.kept) {
                    kept.push((automatic.kept, automatic.kept.to_string()));
                    kept.sort_unstable();
                }
                let kept: Vec<_> = kept.iter().map(|(kept, text)| (*kept, &**text)).collect();
                style::choice(ui, &mut automatic.kept, &kept);
            });
        });
    }
    if new != automatic {
        actions.push(Action::SetAutomatic(machine.id.clone(), new));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(places: &[Place]) -> Vec<(usize, usize, f32, usize)> {
        let one = |place: &Place| (place.at, place.column, place.row, place.indent);
        places.iter().map(one).collect()
    }

    #[test]
    fn branches_have_places() {
        // As in the drawing: the second branch came later, but now is on the first.
        let places = places(&[None, Some(0), Some(0), Some(1), Some(3)]);
        let expected = [
            (0, 0, 0.5, 0),
            (2, 1, 1.0, 1),
            (1, 1, 0.0, 0),
            (3, 2, 0.0, 0),
            (4, 3, 0.0, 0),
        ];
        assert_eq!(order(&places), expected);
        let on_way = places.iter().filter(|place| !place.is_on_way);
        assert_eq!(on_way.map(|place| place.at).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn long_histories_stay_at_the_edge() {
        let before: Vec<_> = (0..30_usize).map(|at| at.checked_sub(1)).collect();
        let places = places(&before);
        assert!(places.iter().all(|one| one.indent == 0 && one.row == 0.0));
        assert_eq!(places[29].column, 29);
    }

    #[test]
    fn all_are_shown_once() {
        // Two beginnings, because the one before them was deleted
        for before in [
            &[None][..],
            &[None, None, Some(0), Some(1)],
            &[None, Some(0), Some(0), Some(0), Some(2), None],
        ] {
            let mut places = places(before);
            let mut taken: Vec<_> = places
                .iter()
                .map(|one| (one.column, one.row as i32))
                .collect();
            taken.sort_unstable();
            taken.dedup();
            assert_eq!(taken.len(), before.len(), "{places:?}");
            for (n, place) in places.iter().enumerate() {
                let earlier = places[..n].iter().any(|one| Some(one.at) == place.before);
                assert!(earlier || place.before.is_none());
            }
            assert_eq!(places.last().unwrap().at, before.len() - 1);
            places.sort_by_key(|one| one.at);
            assert!(places.iter().enumerate().all(|(at, one)| one.at == at));
        }
    }
}
