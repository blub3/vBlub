//! Colours, sizes and the few widgets that all pages use.

use egui::{
    Align, Button, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    FontTweak, Frame, Id, Layout, Margin, Response, RichText, Sense, Stroke, StrokeKind, TextEdit,
    TextStyle, TextWrapMode, Theme, Ui, UiBuilder, Vec2, epaint::text::VariationCoords, vec2,
};
use std::{fmt::Debug, hash::Hash};

const fn rgb(value: u32) -> Color32 {
    let [_, red, green, blue] = value.to_be_bytes();
    Color32::from_rgb(red, green, blue)
}

pub const INK: Color32 = rgb(0x15191e);
pub const SOFT_INK: Color32 = rgb(0x4a545e);
pub const PAGE: Color32 = rgb(0xe8ebee);
pub const SIDE: Color32 = rgb(0xd9dee3);
pub const CARD: Color32 = Color32::WHITE;
pub const LINE: Color32 = rgb(0xdde2e7);
pub const EDGE: Color32 = rgb(0xbfc7d0);
pub const BLUE: Color32 = rgb(0x1b58c4);
pub const DARK_BLUE: Color32 = rgb(0x15479f);
pub const PALE_BLUE: Color32 = rgb(0xe3ecfb);
pub const GREEN: Color32 = rgb(0x0b6b50);
pub const AMBER: Color32 = rgb(0x9a4f00);
pub const RED: Color32 = rgb(0xa32012);
pub const WARNING: Color32 = rgb(0xfcebd3);
pub const WARNING_INK: Color32 = rgb(0x6b3a00);
pub const SCREEN: Color32 = rgb(0x0c0f12);
/// Around screens and serial consoles
pub const DARK: Color32 = rgb(0x1d2329);
/// Behind the large logo, and the texts beside it
pub const LOGO_GROUND: Color32 = rgb(0x0e1822);
pub const LOGO_TEXT: Color32 = rgb(0xd6e6f2);
pub const LOGO_SOFT: Color32 = rgb(0xa9c3d6);
const DARK_BUTTON: Color32 = rgb(0x35404a);
const DARK_HOVERED: Color32 = rgb(0x46535f);
pub const PALE_INK: Color32 = rgb(0xf1f4f7);
pub const PALE_GREY: Color32 = rgb(0xaab5bf);
/// These are for what shows the speed, on a dark ground.
pub const KEEPS_UP: Color32 = rgb(0x62e6c4);
pub const SLOW: Color32 = rgb(0xffb454);
pub const DIM: Color32 = rgb(0x8d9aa6);
pub const TRACK_ON_DARK: Color32 = DARK_BUTTON;
pub const DARK_GRAPH: Color32 = rgb(0x161b20);
/// Between the stripes
pub const MISSING: Color32 = rgb(0x4a3517);
pub const BUSY: Color32 = rgb(0x2b5650);
/// The ground of a graph
pub const GRAPH: Color32 = rgb(0xf1f4f7);
const FOCUS: Color32 = rgb(0x7fa9f0);
const HOVERED: Color32 = rgb(0xeef1f4);
/// Dark enough for the knob to stand out
const SWITCHED_OFF: Color32 = rgb(0x77828d);
const TRACK: Color32 = rgb(0xd3d9df);
const CHOSEN_TILE: Color32 = rgb(0xf3f7fe);

const HEIGHT: f32 = 40.0;
const RADIUS: u8 = 8;
/// Width of what can be changed in a row of settings
const CONTROL_WIDTH: f32 = 400.0;

const SANS: &[u8] = include_bytes!("../fonts/HankenGrotesk.ttf");
const MONO: &[u8] = include_bytes!("../fonts/JetBrainsMono.ttf");

/// For what can be pressed
fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// For titles
fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// The fonts of vBlub. Those of egui stay behind them, for characters and
/// signs that they lack.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallbacks = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(semibold(), fallbacks.clone());
    fonts.families.insert(bold(), fallbacks);
    for (name, family, file, weight) in [
        ("sans", FontFamily::Proportional, SANS, 400.0),
        ("sans semibold", semibold(), SANS, 600.0),
        ("sans bold", bold(), SANS, 700.0),
        ("mono", FontFamily::Monospace, MONO, 400.0),
    ] {
        let data = FontData::from_static(file).tweak(FontTweak {
            coords: VariationCoords::new([(b"wght", weight)]),
            ..Default::default()
        });
        fonts.font_data.insert(name.into(), data.into());
        let family = fonts.families.entry(family).or_default();
        family.insert(0, name.into());
    }
    fonts
}

pub fn apply(ctx: &Context) {
    ctx.set_fonts(fonts());
    // There are only light colours so far.
    ctx.set_theme(Theme::Light);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, 26.0, bold()),
            (TextStyle::Body, 15.0, FontFamily::Proportional),
            (TextStyle::Button, 15.0, FontFamily::Proportional),
            (TextStyle::Small, 13.0, FontFamily::Proportional),
            (TextStyle::Monospace, 13.0, FontFamily::Monospace),
        ]
        .map(|(text_style, size, family)| (text_style, FontId::new(size, family)))
        .into();
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(14.0, 6.0);
        style.interaction.selectable_labels = false;
        let visuals = &mut style.visuals;
        visuals.panel_fill = PAGE;
        visuals.window_fill = CARD;
        visuals.window_stroke = Stroke::new(1.0, EDGE);
        visuals.extreme_bg_color = CARD;
        visuals.selection.bg_fill = PALE_BLUE;
        visuals.selection.stroke = Stroke::new(1.0, BLUE);
        visuals.override_text_color = None;
        let widgets = &mut visuals.widgets;
        for widget in [
            &mut widgets.noninteractive,
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            widget.fg_stroke = Stroke::new(1.0, INK);
            widget.bg_stroke = Stroke::new(1.0, EDGE);
            widget.corner_radius = CornerRadius::same(RADIUS);
            widget.weak_bg_fill = CARD;
            widget.bg_fill = CARD;
            widget.expansion = 0.0;
        }
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        widgets.hovered.weak_bg_fill = HOVERED;
        widgets.active.weak_bg_fill = HOVERED;
    });
}

pub fn soft(text: impl Into<String>) -> RichText {
    RichText::new(text).size(14.0).color(SOFT_INK)
}

pub fn title(text: impl Into<String>) -> RichText {
    strong(text, 18.0)
}

/// A name that stands out
pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(bold_font(size))
}

pub fn bold_font(size: f32) -> FontId {
    FontId::new(size, bold())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Normal,
    /// The most important one of a page
    Main,
    /// Without a frame
    Quiet,
    Danger,
    /// On a dark ground
    Dark,
}

/// Shows where the keyboard is.
pub fn show_focus(ui: &Ui, response: &Response) {
    if response.has_focus() {
        let stroke = Stroke::new(3.0, FOCUS);
        ui.painter()
            .rect_stroke(response.rect, RADIUS, stroke, StrokeKind::Outside);
    }
}

/// A button whose colours do not come from the style
fn coloured(
    ui: &mut Ui,
    button: Button<'_>,
    [plain, hovered]: [Color32; 2],
    edge: Color32,
) -> Response {
    let mut builder = UiBuilder::new();
    let layout = *ui.layout();
    if layout.is_horizontal() && !layout.main_wrap && layout.cross_align == Align::Min {
        // In a row that is aligned at the top, egui does the same with the text of a
        // button. The place is as high as the button, so only the text moves.
        let mut place = ui.available_rect_before_wrap();
        place.max.y = place.min.y + HEIGHT;
        let layout = layout.with_cross_align(Align::Center);
        builder = builder.layout(layout).max_rect(place);
    }
    let response = ui.scope_builder(builder, |ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        for (widget, fill) in [
            (&mut widgets.inactive, plain),
            (&mut widgets.hovered, hovered),
            (&mut widgets.active, hovered),
        ] {
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, edge);
        }
        ui.add(button)
    });
    let response = response.inner;
    show_focus(ui, &response);
    response
}

pub fn button(ui: &mut Ui, kind: Kind, text: &str) -> Response {
    let (ink, fill, edge) = match kind {
        Kind::Normal => (INK, [CARD, HOVERED], EDGE),
        Kind::Main => (Color32::WHITE, [BLUE, DARK_BLUE], BLUE),
        Kind::Quiet => (
            BLUE,
            [Color32::TRANSPARENT, PALE_BLUE],
            Color32::TRANSPARENT,
        ),
        Kind::Danger => (RED, [CARD, HOVERED], EDGE),
        Kind::Dark => (PALE_INK, [DARK_BUTTON, DARK_HOVERED], DARK_BUTTON),
    };
    let text = RichText::new(text).family(semibold()).color(ink);
    let button = Button::new(text).min_size(vec2(0.0, HEIGHT));
    coloured(ui, button, fill, edge)
}

/// A button that answers a question. It is often where the button was that asked,
/// so it only counts a moment after it appeared: a double click must not answer
/// what nobody could read. Returns whether somebody pressed it.
pub fn answer(ui: &mut Ui, kind: Kind, text: &str) -> bool {
    show_answer(ui, kind, text, false)
}

/// The same for the one that gets the keyboard when the question appears
pub fn first_answer(ui: &mut Ui, kind: Kind, text: &str) -> bool {
    show_answer(ui, kind, text, true)
}

fn show_answer(ui: &mut Ui, kind: Kind, text: &str, takes_keyboard: bool) -> bool {
    /// Seconds
    const TIME_TO_READ: f64 = 0.6;
    let response = button(ui, kind, text);
    let (time, is_new) = shown_for(ui, response.id.with(text));
    if is_new && takes_keyboard {
        response.request_focus();
    }
    response.clicked() && time >= TIME_TO_READ
}

/// How many seconds something has been there without a break, and whether it just
/// appeared
fn shown_for(ui: &Ui, id: Id) -> (f64, bool) {
    let (now, pass) = (ui.input(|input| input.time), ui.ctx().cumulative_pass_nr());
    ui.data_mut(|data| {
        let known = data.get_temp::<(f64, u64)>(id);
        // Otherwise it was away meanwhile.
        let known = known.filter(|(_, last)| last + 1 >= pass);
        let since = known.map_or(now, |(since, _)| since);
        data.insert_temp(id, (since, pass));
        (now - since, known.is_none())
    })
}

/// A question in a page, with its text and the buttons that answer it. It can open
/// below the edge of the window, so the page scrolls to it, once. `about` tells it from
/// the other questions.
pub fn question(ui: &mut Ui, about: impl Hash + Debug, content: impl FnOnce(&mut Ui)) {
    let place = ui.scope(content).response.rect;
    let (_, is_new) = shown_for(ui, Id::unique(("question", about)));
    if is_new {
        // One that is higher than the window is read from its beginning.
        let is_too_high = place.height() > ui.clip_rect().height();
        ui.scroll_to_rect(place, is_too_high.then_some(Align::Min));
    }
}

/// A wide button in the list at the side
pub fn side_button(ui: &mut Ui, is_open: bool, content: RichText, height: f32) -> Response {
    let fill = if is_open { CARD } else { Color32::TRANSPARENT };
    let size = vec2(ui.available_width(), height);
    let content = content.family(semibold());
    let button = Button::new(content).min_size(size).right_text("");
    let button = button.truncate();
    coloured(ui, button, [fill, HOVERED], Color32::TRANSPARENT)
}

/// Some values of which one is chosen
pub fn choice<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    let frame = Frame::new().fill(TRACK).corner_radius(10).inner_margin(3);
    let content = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.spacing_mut().button_padding.x = 11.0;
        for (option, label) in options {
            let is_chosen = value == option;
            let (ink, fill) = if is_chosen {
                (Color32::WHITE, [BLUE, BLUE])
            } else {
                (INK, [TRACK, PAGE])
            };
            let text = RichText::new(*label).family(semibold());
            let text = text.size(14.0).color(ink);
            // Read as "selected" by screen readers
            let button = Button::new(text).selected(is_chosen).fill(fill[0]);
            let button = button.corner_radius(7).min_size(vec2(0.0, 34.0));
            if coloured(ui, button, fill, Color32::TRANSPARENT).clicked() {
                *value = *option;
            }
        }
    };
    frame.show(ui, |ui| ui.horizontal(content));
}

/// The same for longer texts, which can need several lines
pub fn options<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, String)]) {
    ui.horizontal_wrapped(|ui| {
        for (option, label) in options {
            let is_chosen = value == option;
            let (ink, fill, edge) = if is_chosen {
                (Color32::WHITE, [BLUE, BLUE], BLUE)
            } else {
                (INK, [CARD, HOVERED], EDGE)
            };
            let text = RichText::new(label).family(semibold()).color(ink);
            let button = Button::new(text.size(14.0)).selected(is_chosen);
            let button = button.fill(fill[0]).min_size(vec2(0.0, HEIGHT));
            // It goes to the next line as a whole.
            let button = button.wrap_mode(egui::TextWrapMode::Extend);
            let font = FontId::new(14.0, semibold());
            let text = ui.painter().layout_no_wrap(label.clone(), font, ink);
            let width = text.size().x + 2.0 * ui.spacing().button_padding.x;
            if width > ui.available_size_before_wrap().x {
                ui.end_row();
            }
            if coloured(ui, button, fill, edge).clicked() {
                *value = *option;
            }
        }
    });
}

/// Something that is on or off. Returns whether somebody changed it.
pub fn switch(ui: &mut Ui, value: &mut bool, label: egui::Id) -> bool {
    let response = draw_switch(ui, value, "").labelled_by(label);
    show_focus(ui, &response);
    response.changed()
}

/// The same without a text beside it. The name is for screen readers.
pub fn named_switch(ui: &mut Ui, value: &mut bool, name: &str) -> bool {
    let response = draw_switch(ui, value, name);
    show_focus(ui, &response);
    response.changed()
}

fn draw_switch(ui: &mut Ui, value: &mut bool, name: &str) -> Response {
    let (place, mut response) = ui.allocate_exact_size(vec2(52.0, HEIGHT), Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    let (is_enabled, is_on) = (ui.is_enabled(), *value);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::accesskit::Role::Switch, is_enabled, is_on, name)
    });
    let track = egui::Rect::from_center_size(place.center(), vec2(52.0, 30.0));
    let painter = ui.painter();
    painter.rect_filled(track, 15, if is_on { BLUE } else { SWITCHED_OFF });
    let x = if is_on { 11.0 } else { -11.0 };
    painter.circle_filled(track.center() + vec2(x, 0.0), 11.0, CARD);
    response
}

/// A large button with an explanation, for something that is chosen
pub fn tile(ui: &mut Ui, width: f32, is_chosen: bool, label: &str, help: &str) -> Response {
    let (edge, fill) = if is_chosen {
        (BLUE, CHOSEN_TILE)
    } else {
        (Color32::TRANSPARENT, CARD)
    };
    let height = 52.0 + 20.0 * help.lines().count() as f32;
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let is_enabled = ui.is_enabled();
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::accesskit::Role::Button, is_enabled, is_chosen, label)
    });
    let fill = if response.hovered() && !is_chosen {
        HOVERED
    } else {
        fill
    };
    let painter = ui.painter();
    painter.rect(rect, 12, fill, Stroke::new(2.0, edge), StrokeKind::Inside);
    let start = rect.left_top() + vec2(16.0, 14.0);
    let left = egui::Align2::LEFT_TOP;
    painter.text(start, left, label, FontId::new(16.0, bold()), INK);
    let below = start + vec2(0.0, 24.0);
    painter.text(below, left, help, FontId::proportional(14.0), SOFT_INK);
    show_focus(ui, &response);
    response
}

/// Things of the same width, as many in a row as fit
pub fn grid<T>(
    ui: &mut Ui,
    least_width: f32,
    gap: f32,
    items: &[T],
    mut show: impl FnMut(&mut Ui, f32, &T),
) {
    let room = ui.available_width();
    let columns = (((room + gap) / (least_width + gap)) as usize).max(1);
    let width = (room - gap * (columns - 1) as f32) / columns as f32;
    ui.spacing_mut().item_spacing.y = gap;
    for row in items.chunks(columns) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for item in row {
                let layout = Layout::top_down(Align::Min);
                ui.allocate_ui_with_layout(vec2(width, 0.0), layout, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing = Vec2::splat(8.0);
                    show(ui, width, item);
                });
            }
        });
    }
}

/// A row as high as its buttons, with the text in the middle
pub fn bar<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let layout = Layout::left_to_right(Align::Center);
    let size = vec2(ui.available_width(), HEIGHT);
    ui.allocate_ui_with_layout(size, layout, content).inner
}

pub fn card(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    let frame = Frame::new().fill(CARD).corner_radius(12);
    let frame = frame.inner_margin(Margin::symmetric(20, 16));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 10.0;
        content(ui);
    });
}

/// A label with help at the left, and what can be changed at the right. The
/// content gets the label, which names it for screen readers.
pub fn row(ui: &mut Ui, label: &str, help: &str, content: impl FnOnce(&mut Ui, egui::Id)) {
    ui.separator();
    let is_narrow = ui.available_width() < 2.0 * CONTROL_WIDTH;
    let texts = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let id = ui.label(label).id;
        if !help.is_empty() {
            ui.label(soft(help));
        }
        id
    };
    if is_narrow {
        let id = texts(ui);
        content(ui, id);
        ui.add_space(4.0);
        return;
    }
    ui.horizontal_top(|ui| {
        let width = ui.available_width() - CONTROL_WIDTH - 20.0;
        let layout = Layout::top_down(Align::Min);
        let id = ui.allocate_ui_with_layout(vec2(width, 0.0), layout, |ui| {
            ui.set_width(width);
            // As high as the text in a button next to it
            ui.add_space(10.0);
            texts(ui)
        });
        ui.add_space(12.0);
        let id = id.inner;
        ui.allocate_ui_with_layout(vec2(CONTROL_WIDTH, 0.0), layout, |ui| content(ui, id));
    });
}

/// Texts at the left, and something small at the right edge, or below them if there
/// is little room
pub fn line<T>(ui: &mut Ui, texts: impl FnOnce(&mut Ui) -> T, content: impl FnOnce(&mut Ui, T)) {
    const LEAST_TEXT: f32 = 300.0;
    let texts = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        texts(ui)
    };
    // How wide the content was the last time. It is only known afterwards.
    let id = ui.next_auto_id().with("content of a line");
    let known = ui.data(|data| data.get_temp::<f32>(id));
    let room = known.unwrap_or(200.0);
    let width = ui.available_width() - room - 20.0;
    let shown = if width < LEAST_TEXT {
        let result = ui.scope(texts).inner;
        ui.scope(|ui| content(ui, result)).response
    } else {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let layout = Layout::top_down(Align::Min);
            let texts = ui.allocate_ui_with_layout(vec2(width, 0.0), layout, |ui| {
                ui.set_width(width);
                texts(ui)
            });
            ui.add_space(20.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                // Else a button whose words get longer breaks them, stays as narrow as it
                // was the last time, and never gets more room.
                ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                content(ui, texts.inner);
            })
            .response
        })
        .inner
    };
    let now = shown.rect.width();
    if known.is_none_or(|known| (known - now).abs() > 0.5) {
        ui.data_mut(|data| data.insert_temp(id, now));
        ui.ctx().request_repaint();
    }
}

/// A number with buttons for less and more
pub fn stepper(
    ui: &mut Ui,
    value: &mut u32,
    name: &str,
    unit: &str,
    [least, most, step]: [u32; 3],
) {
    ui.horizontal(|ui| {
        let now = *value;
        let mut change = |ui: &mut Ui, sign: &str, word: &str, new: u32| {
            let is_possible = new != now;
            ui.add_enabled_ui(is_possible, |ui| {
                let response = button(ui, Kind::Normal, sign);
                let label = format!("{name}: {word}");
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::Button, is_possible, &label)
                });
                if response.clicked() {
                    *value = new;
                }
            });
        };
        change(ui, "-", "less", now.saturating_sub(step).max(least));
        change(ui, "+", "more", (now + step).min(most));
        ui.label(format!("{value}{unit}"));
    });
}

pub fn text_field(ui: &mut Ui, value: &mut String, label: egui::Id) -> Response {
    let edit = TextEdit::singleline(value).margin(Margin::symmetric(12, 10));
    let edit = edit.desired_width(ui.available_width().min(CONTROL_WIDTH));
    let response = ui.add(edit).labelled_by(label);
    show_focus(ui, &response);
    response
}

/// A box that somebody can tick
pub fn check(ui: &mut Ui, value: &mut bool, text: &str) {
    ui.spacing_mut().interact_size.y = 40.0;
    ui.spacing_mut().icon_width = 20.0;
    ui.spacing_mut().icon_width_inner = 12.0;
    let response = ui.checkbox(value, text);
    show_focus(ui, &response);
}

/// For a port, whose name only screen readers need
pub fn port_field(ui: &mut Ui, value: &mut String, name: &str) {
    let edit = TextEdit::singleline(value).margin(Margin::symmetric(12, 10));
    let response = ui.add(edit.char_limit(5).desired_width(72.0));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_label(name));
    show_focus(ui, &response);
}

/// The end of a path, which says more than its start. All of it is in the tooltip.
pub fn file_name(ui: &mut Ui, path: &str) {
    let name = std::path::Path::new(path).file_name();
    let name = name.map_or(path.into(), |name| name.to_string_lossy());
    let text = RichText::new(name).monospace().size(14.0);
    ui.label(text).on_hover_text(path);
}

/// Values from the oldest to the newest, on a scale up to `most`. There is room
/// for `room` of them, and they come in from the right.
pub fn graph(ui: &mut Ui, values: &[f32], room: usize, most: f32) {
    let size = vec2(ui.available_width(), 44.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 4, GRAPH);
    let inner = rect.shrink2(vec2(0.0, 2.0));
    let step = inner.width() / (room - 1) as f32;
    let place = |(age, value): (usize, &f32)| {
        let x = inner.right() - age as f32 * step;
        egui::pos2(x, inner.bottom() - value / most * inner.height())
    };
    let points: Vec<_> = values.iter().rev().enumerate().map(place).collect();
    painter.line(points, Stroke::new(2.0, BLUE));
}

/// Something that people should know, in the way of nothing. Returns whether the
/// button was pressed.
pub fn banner(ui: &mut Ui, text: &str, action: Option<&str>) -> bool {
    let frame = Frame::new().fill(WARNING).corner_radius(10);
    let content = |ui: &mut Ui| {
        ui.set_width(ui.available_width());
        let text = RichText::new(text).color(WARNING_INK);
        let Some(action) = action else {
            ui.label(text);
            return false;
        };
        bar(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let is_pressed = button(ui, Kind::Normal, action).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(text).wrap());
                });
                is_pressed
            })
            .inner
        })
    };
    frame
        .inner_margin(Margin::symmetric(16, 10))
        .show(ui, content)
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;

    #[test]
    fn a_button_beside_a_text_keeps_its_words_on_one_line() {
        let show = |ui: &mut Ui, words: &mut String| {
            // One below the other, as for a disk
            let content = |ui: &mut Ui, ()| {
                ui.vertical(|ui| button(ui, Kind::Normal, words));
            };
            line(ui, |ui| _ = ui.label("Found"), content);
        };
        let mut harness = Harness::builder()
            .with_size(vec2(800.0, 200.0))
            .with_context_setup(apply)
            .build_ui_state(show, "Check".to_owned());
        harness.run();
        let height = |harness: &Harness<String>| {
            use egui_kittest::kittest::Queryable;
            harness.get_by_label(harness.state()).rect().height()
        };
        let before = height(&harness);
        *harness.state_mut() = "Check the second disk again".into();
        harness.run();
        assert_eq!(height(&harness), before);
    }
}
