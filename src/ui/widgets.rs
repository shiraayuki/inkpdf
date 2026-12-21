//! Small building blocks shared by the window chrome, the tool rail and the
//! sidebar. All of them carry the `rl-*` classes styled in `ui/style.rs`.
//!
//! Buttons never take keyboard focus on click: focus stays on the canvas, so
//! its shortcuts (undo, delete, paste) keep working right after a click here.

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk};

use crate::engine::document::Color;

/// The sidebar's one spacing system, in pixels: `PAD` around a tab's content,
/// `SECTION_GAP` between its sections, `ROW_GAP` between a section's caption
/// and its controls and from one control to the next.
pub const PAD: i32 = 16;
pub const SECTION_GAP: i32 = 20;
pub const ROW_GAP: i32 = 8;

/// A 44 px square icon button. `tip` doubles as the accessible name.
pub fn icon_button(icon: &str, tip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tip)
        .focus_on_click(false)
        .build();
    button.add_css_class("rl-btn");
    button.update_property(&[gtk::accessible::Property::Label(tip)]);
    button
}

/// A 44 px high button with a text label.
pub fn text_button(label: &str) -> gtk::Button {
    let button = gtk::Button::builder().label(label).focus_on_click(false).build();
    button.add_css_class("rl-btn");
    button.add_css_class("rl-text");
    button
}

/// A text button with a visible border, for a card's one explicit action.
pub fn outline_button(label: &str) -> gtk::Button {
    let button = text_button(label);
    button.add_css_class("rl-outline");
    button
}

/// Small uppercase section label.
pub fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(&text.to_uppercase()));
    label.set_xalign(0.0);
    label.add_css_class("rl-caption");
    label
}

/// A label for numbers that change in place (zoom, sizes, counts), in the
/// UI's font with equally wide figures.
pub fn figures(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("rl-figures");
    label
}

pub fn separator(orientation: gtk::Orientation) -> gtk::Box {
    let line = gtk::Box::new(orientation, 0);
    line.add_css_class("rl-sep");
    line
}

/// A row of mutually exclusive choices on a soft track. `on_pick` runs with
/// the index of a choice when it becomes the active one (not for `active`,
/// which is only shown as selected). The buttons are returned too, for
/// callers that need to move the selection from outside.
pub fn segmented(
    labels: &[&str],
    active: usize,
    on_pick: impl Fn(usize) + 'static,
) -> (gtk::Box, Vec<gtk::ToggleButton>) {
    let track = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    track.set_homogeneous(true);
    track.add_css_class("rl-seg");
    let on_pick = std::rc::Rc::new(on_pick);

    let mut buttons: Vec<gtk::ToggleButton> = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        let button = gtk::ToggleButton::builder()
            .label(*label)
            .hexpand(true)
            .focus_on_click(false)
            .build();
        button.add_css_class("rl-btn");
        if let Some(first) = buttons.first() {
            button.set_group(Some(first));
        }
        button.set_active(i == active);
        let on_pick = on_pick.clone();
        button.connect_toggled(move |button| {
            if button.is_active() {
                on_pick(i);
            }
        });
        track.append(&button);
        buttons.push(button);
    }
    (track, buttons)
}

/// What a drawn icon draws: given the context (its source set to the
/// text color) and the icon's width and height.
pub type Drawing = Rc<dyn Fn(&cairo::Context, f64, f64)>;

/// A small icon drawn with cairo in the text color (so it follows the
/// theme), `width` by `height` px.
pub fn drawn_icon(width: i32, height: i32, draw: Drawing) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(width)
        .content_height(height)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .can_target(false)
        .build();
    area.set_draw_func(move |area, c, w, h| {
        let ink = area.color();
        c.set_source_rgba(ink.red().into(), ink.green().into(), ink.blue().into(), ink.alpha().into());
        c.set_line_width(1.5);
        c.set_line_join(cairo::LineJoin::Round);
        c.set_line_cap(cairo::LineCap::Round);
        draw(c, f64::from(w), f64::from(h));
    });
    area
}

/// [`segmented`] with drawn icons for labels: `(name, drawing)` pairs,
/// the name the button's tooltip and accessible name.
pub fn icon_segmented(
    items: Vec<(&str, Drawing)>,
    size: (i32, i32),
    active: usize,
    on_pick: impl Fn(usize) + 'static,
) -> (gtk::Box, Vec<gtk::ToggleButton>) {
    let track = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    track.set_homogeneous(true);
    track.add_css_class("rl-seg");
    let on_pick = Rc::new(on_pick);
    let mut buttons: Vec<gtk::ToggleButton> = Vec::new();
    for (i, (name, draw)) in items.into_iter().enumerate() {
        let button = gtk::ToggleButton::builder()
            .child(&drawn_icon(size.0, size.1, draw))
            .hexpand(true)
            .focus_on_click(false)
            .tooltip_text(name)
            .build();
        button.add_css_class("rl-btn");
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        if let Some(first) = buttons.first() {
            button.set_group(Some(first));
        }
        button.set_active(i == active);
        let on_pick = on_pick.clone();
        button.connect_toggled(move |button| {
            if button.is_active() {
                on_pick(i);
            }
        });
        track.append(&button);
        buttons.push(button);
    }
    (track, buttons)
}

/// The shapes there are icons of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShapeIcon {
    Line,
    Arrow,
    Rectangle,
    Ellipse,
    Triangle,
    Diamond,
}

/// Draws (and strokes) `shape` as an icon in a `w` by `h` box.
pub fn draw_shape_icon(c: &cairo::Context, shape: ShapeIcon, w: f64, h: f64) {
    // A square in the middle, for the shapes that don't stretch.
    let s = w.min(h);
    let (ox, oy) = ((w - s) / 2.0, (h - s) / 2.0);
    match shape {
        ShapeIcon::Line => {
            c.move_to(ox + 1.5, oy + s - 1.5);
            c.line_to(ox + s - 1.5, oy + 1.5);
        }
        ShapeIcon::Arrow => {
            let barb = (s * 0.4).max(5.0);
            c.move_to(ox + 1.5, oy + s - 1.5);
            c.line_to(ox + s - 1.5, oy + 1.5);
            c.move_to(ox + s - 1.5 - barb, oy + 1.5);
            c.line_to(ox + s - 1.5, oy + 1.5);
            c.line_to(ox + s - 1.5, oy + 1.5 + barb);
        }
        ShapeIcon::Rectangle => {
            let side = s * 0.22;
            c.rectangle(ox + 1.5, oy + side, s - 3.0, s - 2.0 * side);
        }
        ShapeIcon::Ellipse => {
            c.arc(w / 2.0, h / 2.0, s / 2.0 - 1.5, 0.0, std::f64::consts::TAU);
        }
        ShapeIcon::Triangle => {
            c.move_to(ox + s / 2.0, oy + 1.5);
            c.line_to(ox + s - 1.5, oy + s - 2.5);
            c.line_to(ox + 1.5, oy + s - 2.5);
            c.close_path();
        }
        ShapeIcon::Diamond => {
            c.move_to(ox + s / 2.0, oy + 1.0);
            c.line_to(ox + s - 1.0, oy + s / 2.0);
            c.line_to(ox + s / 2.0, oy + s - 1.0);
            c.line_to(ox + 1.0, oy + s / 2.0);
            c.close_path();
        }
    }
    let _ = c.stroke();
}

/// A square filled `opacity` of the way (0 none, 1 solid), as an icon of
/// a shape's fill.
pub fn draw_fill_icon(c: &cairo::Context, opacity: f64, w: f64, h: f64) {
    let s = w.min(h) - 3.0;
    let (x, y) = ((w - s) / 2.0, (h - s) / 2.0);
    c.rectangle(x, y, s, s);
    if opacity > 0.0
        && let Ok(ink) = cairo::SolidPattern::try_from(c.source())
        && let Ok((r, g, b, a)) = ink.rgba()
    {
        c.set_source_rgba(r, g, b, a * opacity);
        let _ = c.fill_preserve();
        c.set_source_rgba(r, g, b, a);
    }
    let _ = c.stroke();
}

/// `[-]  value  [+]`: the row, its value label, and the two buttons (wired by
/// the caller). `what` names the quantity for the buttons' accessible names.
pub fn stepper(what: &str) -> (gtk::Box, gtk::Label, gtk::Button, gtk::Button) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let minus = icon_button("list-remove-symbolic", &format!("Decrease {what}"));
    let plus = icon_button("list-add-symbolic", &format!("Increase {what}"));
    let label = figures("");
    label.set_width_chars(7);
    row.append(&minus);
    row.append(&label);
    row.append(&plus);
    (row, label, minus, plus)
}

/// Size of the rounded flares where an active tab runs into the area
/// below or beside it (logical pixels); matches the tabs' corner radius.
pub const FLARE: i32 = 10;

/// One rounded flare: a `FLARE`-sized square filled with the active tab's
/// color except for a quarter circle, so the tab's edge curves outwards
/// into the edge it stands on. `class` picks the corner - see the
/// `rl-flare-*` rules in `ui/style.rs`.
pub fn flare(class: &str) -> gtk::Box {
    let flare = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    flare.add_css_class("rl-flare");
    flare.add_css_class(class);
    flare.set_size_request(FLARE, FLARE);
    flare.set_valign(gtk::Align::End);
    flare.set_can_target(false);
    flare
}

/// A labelled checkbox. `on_toggle` runs with the new state on every change.
pub fn check(label: &str, active: bool, on_toggle: impl Fn(bool) + 'static) -> gtk::CheckButton {
    let button = gtk::CheckButton::builder().label(label).active(active).focus_on_click(false).build();
    button.add_css_class("rl-check");
    if let Some(text) = button.child().and_downcast::<gtk::Label>() {
        text.set_wrap(true);
        text.set_xalign(0.0);
    }
    button.connect_toggled(move |button| on_toggle(button.is_active()));
    button
}

/// One setting: its name on the left, its control on the right.
pub fn setting_row(name: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, ROW_GAP);
    row.append(&label);
    row.append(control);
    row
}

/// A captioned group of controls.
pub fn section(title: &str) -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Vertical, ROW_GAP);
    group.append(&caption(title));
    group
}

/// The column a sidebar tab puts its sections in: `PAD` all round,
/// `SECTION_GAP` between the sections.
pub fn tab_column() -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, SECTION_GAP);
    column.set_margin_top(PAD);
    column.set_margin_bottom(PAD);
    column.set_margin_start(PAD);
    column.set_margin_end(PAD);
    column
}

/// A full-width list entry: icon, then a name that ellipsizes in the middle.
pub fn list_row(icon: &str, name: &str) -> gtk::Button {
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    face.append(&gtk::Image::from_icon_name(icon));
    face.append(&label);
    let button = gtk::Button::builder().child(&face).focus_on_click(false).build();
    button.add_css_class("rl-btn");
    button.add_css_class("rl-row");
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

/// A small muted explanation under a control.
pub fn hint(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("rl-hint");
    label
}

pub fn rgba_of(color: Color) -> gdk::RGBA {
    gdk::RGBA::new(color.r as f32, color.g as f32, color.b as f32, color.a as f32)
}

pub fn color_of(rgba: &gdk::RGBA) -> Color {
    Color {
        r: rgba.red() as f64,
        g: rgba.green() as f64,
        b: rgba.blue() as f64,
        a: rgba.alpha() as f64,
    }
}

/// Whether two colors are the same hue, ignoring opacity (a highlighter preset
/// still counts as picked after its opacity was changed).
pub fn same_rgb(a: Color, b: Color) -> bool {
    const EPS: f64 = 0.012;
    (a.r - b.r).abs() < EPS && (a.g - b.g).abs() < EPS && (a.b - b.b).abs() < EPS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_rgb_ignores_alpha_but_not_hue() {
        let yellow = Color { r: 1.0, g: 0.85, b: 0.2, a: 0.35 };
        assert!(same_rgb(yellow, Color { a: 1.0, ..yellow }));
        assert!(!same_rgb(yellow, Color { g: 0.6, ..yellow }));
    }
}
