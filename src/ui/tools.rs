//! The floating tool rail on the canvas's left edge and the options card that
//! opens beside the active tool.
//!
//! The rail always has exactly one tool active. Picking a tool only switches
//! to it; picking the active tool again opens its options card, and once more
//! folds it away - so switching tools never puts a panel over the document.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{cairo, gdk, gio, glib};

use crate::engine::document::{Color, FillChange, LineStyle, ShapeFill, ShapeKind};
use crate::ui::canvas::{Canvas, LassoShape, Restyle, Tool};
use crate::ui::shortcuts::{self, Command, Keymap};
use crate::ui::style;
use crate::ui::widgets::{
    Drawing, ShapeIcon, caption, check, color_of, draw_shape_icon, hint, icon_button,
    icon_segmented, figures, outline_button, rgba_of, same_rgb, segmented, separator,
};
use crate::ui::window::{MenuItem, add_secondary_click, insert_image_dialog, show_menu, show_menu_at};

pub const RAIL_LEFT: i32 = 12;
const RAIL_TOP: i32 = 16;
/// Left edge of the options card: past the rail (58 px wide) plus a gap.
const CARD_LEFT: i32 = RAIL_LEFT + 58 + 8;
const CARD_WIDTH: i32 = 264;
/// Vertical distance from one rail button to the next (44 px + 4 px gap).
const RAIL_PITCH: i32 = 48;
/// Keeps the card off the canvas's bottom edge when it has to slide up.
const CARD_BOTTOM_GAP: i32 = 12;

const fn rgb(hex: u32, a: f64) -> Color {
    Color {
        r: ((hex >> 16) & 0xFF) as f64 / 255.0,
        g: ((hex >> 8) & 0xFF) as f64 / 255.0,
        b: (hex & 0xFF) as f64 / 255.0,
        a,
    }
}

/// Opacity of the highlighter presets (and of the tool's default color).
const MARKER_ALPHA: f64 = 0.35;

/// Pen, shape and text colors. The first is true black, so untouched defaults
/// export as black rather than as a tinted near-black.
const INK_COLORS: [(&str, Color); 5] = [
    ("Black", rgb(0x000000, 1.0)),
    ("Blue", rgb(0x1F4FD8, 1.0)),
    ("Red", rgb(0xCF3D22, 1.0)),
    ("Green", rgb(0x1E7B4A, 1.0)),
    ("Violet", rgb(0x7A3FD1, 1.0)),
];

const MARKER_COLORS: [(&str, Color); 5] = [
    ("Yellow", rgb(0xFFD933, MARKER_ALPHA)),
    ("Green", rgb(0x7BE08A, MARKER_ALPHA)),
    ("Pink", rgb(0xFF8FB8, MARKER_ALPHA)),
    ("Sky", rgb(0x7CC4FF, MARKER_ALPHA)),
    ("Orange", rgb(0xFFAE57, MARKER_ALPHA)),
];

/// Which of the two palettes a color row offers: the ink colors (pen,
/// shapes, text and restyling a selection share them) or the highlighter's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Swatches {
    Ink,
    Marker,
}

impl Swatches {
    fn presets(self) -> &'static [(&'static str, Color); 5] {
        match self {
            Swatches::Ink => &INK_COLORS,
            Swatches::Marker => &MARKER_COLORS,
        }
    }

    fn defaults(self) -> [Color; 5] {
        self.presets().map(|(_, color)| color)
    }
}

/// The five colors of each palette, as the user set them (each swatch can
/// be given another color; the presets are where they start), and the color
/// rows to tell when one changes.
pub struct Palettes {
    ink: [Color; 5],
    marker: [Color; 5],
    listeners: Vec<Rc<dyn Fn()>>,
}

/// The palettes, shared by every color row and kept by the window (they
/// are saved with the settings).
pub type SharedPalettes = Rc<RefCell<Palettes>>;

impl Palettes {
    /// The palettes as saved: `None` for one left at its presets.
    pub fn new(ink: Option<[Color; 5]>, marker: Option<[Color; 5]>) -> SharedPalettes {
        Rc::new(RefCell::new(Palettes {
            ink: ink.unwrap_or(Swatches::Ink.defaults()),
            marker: marker.unwrap_or(Swatches::Marker.defaults()),
            listeners: Vec::new(),
        }))
    }

    /// The palettes to save: `None` for one still at its presets, so it
    /// follows them if they change.
    pub fn saved(&self) -> (Option<[Color; 5]>, Option<[Color; 5]>) {
        let changed = |which| (*self.colors(which) != which.defaults()).then(|| *self.colors(which));
        (changed(Swatches::Ink), changed(Swatches::Marker))
    }

    fn colors(&self, which: Swatches) -> &[Color; 5] {
        match which {
            Swatches::Ink => &self.ink,
            Swatches::Marker => &self.marker,
        }
    }

    fn colors_mut(&mut self, which: Swatches) -> &mut [Color; 5] {
        match which {
            Swatches::Ink => &mut self.ink,
            Swatches::Marker => &mut self.marker,
        }
    }

    fn is_default(&self, which: Swatches) -> bool {
        *self.colors(which) == which.defaults()
    }

    /// What swatch `i` is called: its preset's name while it has the
    /// preset's color, else the color's hex code.
    fn name(&self, which: Swatches, i: usize) -> String {
        let color = self.colors(which)[i];
        let (name, preset) = which.presets()[i];
        if same_rgb(color, preset) {
            return name.to_string();
        }
        let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02X}{:02X}{:02X}", byte(color.r), byte(color.g), byte(color.b))
    }

    /// Gives swatch `i` the color `rgb` (its opacity stays the palette's:
    /// opaque ink, see-through highlighter).
    fn set(&mut self, which: Swatches, i: usize, rgb: Color) {
        let a = which.presets()[i].1.a;
        self.colors_mut(which)[i] = Color { a, ..rgb };
    }

    fn reset(&mut self, which: Swatches) {
        *self.colors_mut(which) = which.defaults();
    }
}

/// Changes the palettes with `f`, then tells every color row.
fn change_palettes(palettes: &SharedPalettes, f: impl FnOnce(&mut Palettes)) {
    let listeners = {
        let mut p = palettes.borrow_mut();
        f(&mut p);
        p.listeners.clone()
    };
    listeners.iter().for_each(|listener| listener());
}

/// Background painted behind selected text by the Text tool's highlight button.
const TEXT_HIGHLIGHT: Color = rgb(0xFFE633, 0.4);

#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Select,
    Pen,
    Marker,
    Eraser,
    Shape,
    Text,
    Image,
}

/// Rail order, with each tool's icon, name and options-stack page.
const SLOTS: [(Slot, &str, &str, &str); 7] = [
    (Slot::Select, "inkpdf-select-symbolic", "Select", "select"),
    (Slot::Pen, "inkpdf-pen-symbolic", "Pen", "pen"),
    (Slot::Marker, "inkpdf-marker-symbolic", "Highlighter", "marker"),
    (Slot::Eraser, "inkpdf-eraser-symbolic", "Eraser", "eraser"),
    (Slot::Shape, "inkpdf-shapes-symbolic", "Shapes", "shape"),
    (Slot::Text, "inkpdf-text-symbolic", "Text", "text"),
    (Slot::Image, "inkpdf-image-symbolic", "Image", "image"),
];

/// The three kinds of box the Text tool places.
const TEXT_MODES: [(&str, Tool); 3] =
    [("Text", Tool::Text), ("Markdown", Tool::Markdown), ("LaTeX", Tool::Latex)];

/// Callbacks that bring a card page in line with the canvas.
type Refreshers = Rc<RefCell<Vec<Rc<dyn Fn()>>>>;
/// Reads one tool's current color off the canvas.
type ColorOf = Box<dyn Fn(&Canvas) -> Color>;
/// Face markup, tooltip and action of one text-style button.
type StyleButton = (&'static str, &'static str, fn(&Canvas));

pub struct ToolUi {
    /// Brings the rail and card in line with the canvas (selection count,
    /// undo/redo availability, color dots). Wire it to `Canvas::connect_changed`.
    pub refresh: Rc<dyn Fn()>,
    /// Picks the tool at a rail position (as its keyboard shortcut does),
    /// and tells which one is picked.
    pub pick: Rc<dyn Fn(usize)>,
    pub picked: Rc<dyn Fn() -> usize>,
    /// Puts the keys of `keymap` into the rail's tooltips.
    pub show_keys: Rc<dyn Fn(&Keymap)>,
}

/// "Name (Key)", or just the name for a command without a shortcut.
fn with_keys(name: &str, keymap: &Keymap, command: Command) -> String {
    let accels = keymap.accels(command);
    match accels.first() {
        Some(first) => format!("{name} ({})", shortcuts::label(std::slice::from_ref(first))),
        None => name.to_string(),
    }
}

/// Builds the rail and the options card and adds both to `overlay`, which must
/// be the overlay whose main child is the canvas.
pub fn build(canvas: &Canvas, overlay: &gtk::Overlay, palettes: &SharedPalettes) -> ToolUi {
    let active = Rc::new(Cell::new(0usize));
    let open = Rc::new(Cell::new(false));
    let text_mode = Rc::new(Cell::new(0usize));
    let refreshers: Refreshers = Rc::new(RefCell::new(Vec::new()));

    // --- options card: a header (tool name, fold-away button) over one page per tool
    let title = gtk::Label::new(None);
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.add_css_class("rl-title");
    let hide = icon_button("window-close-symbolic", "Hide options");
    hide.add_css_class("rl-small");
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    header.append(&title);
    header.append(&hide);

    let pages = gtk::Stack::new();
    pages.set_vhomogeneous(false);
    pages.set_hhomogeneous(true);

    let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    card.add_css_class("rl-float");
    card.add_css_class("rl-card");
    card.set_size_request(CARD_WIDTH, -1);
    card.append(&header);
    card.append(&pages);
    card.set_visible(false);

    // --- rail
    let rail = gtk::Box::new(gtk::Orientation::Vertical, 4);
    rail.add_css_class("rl-float");
    rail.add_css_class("rl-rail");
    rail.set_halign(gtk::Align::Start);
    rail.set_valign(gtk::Align::Start);
    rail.set_margin_start(RAIL_LEFT);
    rail.set_margin_top(RAIL_TOP);

    let mut buttons: Vec<gtk::Button> = Vec::new();
    let mut dots: Vec<gtk::DrawingArea> = Vec::new();
    for (slot, icon, name, _) in SLOTS {
        let (button, dot) = rail_button(canvas, slot, icon, name);
        rail.append(&button);
        buttons.push(button);
        dots.extend(dot);
    }
    let buttons = Rc::new(buttons);
    let dots = Rc::new(dots);
    let redraw_dots: Rc<dyn Fn()> = {
        let dots = dots.clone();
        Rc::new(move || dots.iter().for_each(|dot| dot.queue_draw()))
    };

    // Applies `active`/`open`/`text_mode` to the widgets and the canvas.
    let apply: Rc<dyn Fn()> = {
        let canvas = canvas.clone();
        let active = active.clone();
        let open = open.clone();
        let text_mode = text_mode.clone();
        let buttons = buttons.clone();
        let pages = pages.clone();
        let title = title.clone();
        let card = card.clone();
        let current_tool: Cell<Option<Tool>> = Cell::new(None);
        Rc::new(move || {
            let index = active.get();
            let (slot, _, name, page) = SLOTS[index];
            for (i, button) in buttons.iter().enumerate() {
                if i == index {
                    button.add_css_class("on");
                } else {
                    button.remove_css_class("on");
                }
            }
            // Select and Image both leave the canvas in its select-and-move
            // mode; an image is placed by the card's button, not by a click.
            let tool = match slot {
                Slot::Select | Slot::Image => Tool::Lasso,
                Slot::Pen => Tool::Pen,
                Slot::Marker => Tool::Marker,
                Slot::Eraser => Tool::Eraser,
                Slot::Shape => Tool::Shape,
                Slot::Text => TEXT_MODES[text_mode.get()].1,
            };
            // Only on an actual change: setting a tool commits an open text edit.
            if current_tool.replace(Some(tool)) != Some(tool) {
                canvas.set_tool(tool);
            }
            title.set_text(name);
            pages.set_visible_child_name(page);
            card.set_visible(open.get());
            card.queue_resize();
        })
    };

    for (i, button) in buttons.iter().enumerate() {
        let active = active.clone();
        let open = open.clone();
        let apply = apply.clone();
        button.connect_clicked(move |_| {
            if active.get() == i {
                open.set(!open.get());
            } else {
                active.set(i);
                // Switching tools leaves the options folded away. The Image
                // tool is the exception: it does nothing on the canvas, its
                // card (choose a file) is the whole tool.
                open.set(SLOTS[i].0 == Slot::Image);
            }
            apply();
        });
    }
    {
        let open = open.clone();
        let apply = apply.clone();
        hide.connect_clicked(move |_| {
            open.set(false);
            apply();
        });
    }

    pages.add_named(&select_page(canvas, palettes, &refreshers), Some("select"));
    pages.add_named(&pen_page(canvas, palettes, &redraw_dots), Some("pen"));
    pages.add_named(&marker_page(canvas, palettes, &redraw_dots), Some("marker"));
    pages.add_named(&eraser_page(canvas), Some("eraser"));
    pages.add_named(&shape_page(canvas, palettes, &redraw_dots, &refreshers), Some("shape"));
    pages.add_named(&text_page(canvas, palettes, &text_mode, &apply, &redraw_dots), Some("text"));
    pages.add_named(&image_page(canvas), Some("image"));

    // --- undo / redo under the tools
    let line = separator(gtk::Orientation::Horizontal);
    line.set_margin_top(4);
    line.set_margin_bottom(4);
    line.set_margin_start(6);
    line.set_margin_end(6);
    rail.append(&line);
    let undo = icon_button("inkpdf-undo-symbolic", "Undo (Ctrl+Z)");
    let redo = icon_button("inkpdf-redo-symbolic", "Redo (Ctrl+Y)");
    {
        let canvas = canvas.clone();
        undo.connect_clicked(move |_| canvas.undo());
    }
    {
        let canvas = canvas.clone();
        redo.connect_clicked(move |_| canvas.redo());
    }
    rail.append(&undo);
    rail.append(&redo);

    overlay.add_overlay(&rail);
    // A page fitted to the view leaves the rail beside it.
    canvas.set_side_room(CARD_LEFT.into());
    overlay.add_overlay(&card);

    // The card sits beside the active tool's button, sliding up only as far as
    // needed to stay inside the canvas.
    {
        let card = card.clone();
        let active = active.clone();
        overlay.connect_get_child_position(move |overlay, widget| {
            if widget != card.upcast_ref::<gtk::Widget>() {
                return None;
            }
            let (min_width, _, _, _) = card.measure(gtk::Orientation::Horizontal, -1);
            let width = CARD_WIDTH.max(min_width);
            let (_, height, _, _) = card.measure(gtk::Orientation::Vertical, width);
            let beside_button = RAIL_TOP + 6 + active.get() as i32 * RAIL_PITCH;
            let lowest = overlay.height() - height - CARD_BOTTOM_GAP;
            let y = beside_button.min(lowest).max(8);
            Some(gdk::Rectangle::new(CARD_LEFT, y, width, height))
        });
    }

    apply();

    let refresh: Rc<dyn Fn()> = {
        let canvas = canvas.clone();
        let refreshers = refreshers.clone();
        let (undo, redo) = (undo.clone(), redo.clone());
        Rc::new(move || {
            undo.set_sensitive(canvas.can_undo());
            redo.set_sensitive(canvas.can_redo());
            redraw_dots();
            let current: Vec<Rc<dyn Fn()>> = refreshers.borrow().clone();
            for refresher in current {
                refresher();
            }
        })
    };
    refresh();
    let pick: Rc<dyn Fn(usize)> = {
        let (active, open, apply) = (active.clone(), open.clone(), apply.clone());
        Rc::new(move |i| {
            if i >= SLOTS.len() || active.get() == i {
                return;
            }
            active.set(i);
            open.set(SLOTS[i].0 == Slot::Image);
            apply();
        })
    };
    {
        let pick = pick.clone();
        canvas.connect_select_wanted(move || pick(0));
    }
    {
        let page = canvas.clone();
        canvas.connect_menu(move |at, spot| {
            let action = |f: fn(&Canvas)| -> Box<dyn Fn()> {
                let canvas = page.clone();
                Box::new(move || f(&canvas))
            };
            let paste = page.clone();
            let any = page.has_selection();
            let written = page.selected_ink().is_some();
            show_menu_at(
                &page.root,
                Some(at),
                vec![
                    ("Cut", any, action(Canvas::cut_selection)),
                    ("Copy", any, action(|canvas| {
                        canvas.copy_selection();
                    })),
                    ("Paste", page.can_paste(), Box::new(move || paste.paste(Some(spot)))),
                    ("Duplicate", any, action(Canvas::duplicate_selection)),
                    ("Delete", any, action(Canvas::delete_selection)),
                    ("Convert to formula", written, action(|canvas| {
                        canvas.root.activate_action("win.read-formula", None).ok();
                    })),
                ],
            );
        });
    }
    {
        // While the stylus's eraser is in use, the Eraser is the chosen
        // tool; after, the one before it is back (unless another was
        // picked meanwhile).
        let (active, open, apply) = (active.clone(), open.clone(), apply.clone());
        let eraser = SLOTS.iter().position(|slot| slot.0 == Slot::Eraser).unwrap_or(0);
        let before: Cell<Option<(usize, bool)>> = Cell::new(None);
        canvas.connect_eraser_held(move |held| {
            if held {
                if active.get() != eraser {
                    before.set(Some((active.get(), open.get())));
                    active.set(eraser);
                    open.set(false);
                    apply();
                }
            } else if let Some((tool, was_open)) = before.take()
                && active.get() == eraser
            {
                active.set(tool);
                open.set(was_open);
                apply();
            }
        });
    }
    let picked: Rc<dyn Fn() -> usize> = Rc::new(move || active.get());
    let show_keys: Rc<dyn Fn(&Keymap)> = {
        let (buttons, undo, redo) = (buttons.clone(), undo.clone(), redo.clone());
        Rc::new(move |keymap: &Keymap| {
            for ((button, (_, _, name, _)), command) in buttons.iter().zip(SLOTS).zip(shortcuts::TOOLS) {
                button.set_tooltip_text(Some(&with_keys(name, keymap, command)));
            }
            undo.set_tooltip_text(Some(&with_keys("Undo", keymap, Command::Undo)));
            redo.set_tooltip_text(Some(&with_keys("Redo", keymap, Command::Redo)));
        })
    };
    ToolUi { refresh, pick, picked, show_keys }
}

/// One tool button of the rail; tools with a color of their own also get a
/// small dot showing it.
fn rail_button(canvas: &Canvas, slot: Slot, icon: &str, name: &str) -> (gtk::Button, Option<gtk::DrawingArea>) {
    let button = gtk::Button::builder().tooltip_text(name).focus_on_click(false).build();
    button.add_css_class("rl-btn");
    button.update_property(&[gtk::accessible::Property::Label(name)]);

    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(20);

    let color: Option<ColorOf> = match slot {
        Slot::Pen => Some(Box::new(Canvas::pen_color)),
        Slot::Marker => Some(Box::new(Canvas::marker_color)),
        Slot::Shape => Some(Box::new(Canvas::shape_color)),
        Slot::Text => Some(Box::new(Canvas::text_color)),
        Slot::Select | Slot::Eraser | Slot::Image => None,
    };
    let Some(color) = color else {
        button.set_child(Some(&image));
        return (button, None);
    };

    let dot = gtk::DrawingArea::builder()
        .content_width(11)
        .content_height(11)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .margin_end(4)
        .margin_bottom(4)
        .can_target(false)
        .build();
    {
        let canvas = canvas.clone();
        dot.set_draw_func(move |_, c, w, h| {
            let Color { r, g, b, .. } = color(&canvas);
            let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
            let (rr, rg, rb) = style::chrome_rgb();
            c.set_source_rgb(rr, rg, rb);
            c.arc(cx, cy, 5.5, 0.0, std::f64::consts::TAU);
            let _ = c.fill();
            c.set_source_rgb(r, g, b);
            c.arc(cx, cy, 4.0, 0.0, std::f64::consts::TAU);
            let _ = c.fill();
            // Hairline so a dot in the chrome's own color (black ink in the
            // dark theme) still reads.
            let (ir, ig, ib) = style::ink_rgb();
            c.set_source_rgba(ir, ig, ib, 0.3);
            c.set_line_width(1.0);
            c.arc(cx, cy, 4.5, 0.0, std::f64::consts::TAU);
            let _ = c.stroke();
        });
    }
    let stack = gtk::Overlay::new();
    stack.set_child(Some(&image));
    stack.add_overlay(&dot);
    button.set_child(Some(&stack));
    (button, Some(dot))
}

fn page_box() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, 12)
}

/// "Color" caption over the five swatches of a palette and a custom-color
/// button. `current` is the color to mark as picked (`None`: mark nothing -
/// the row then works as a set of one-shot actions). `pick` receives every
/// choice. A right-click (or long press) on a swatch gives it another color
/// or puts the palette back to its presets.
fn color_row(
    palettes: &SharedPalettes,
    which: Swatches,
    current: impl Fn() -> Option<Color> + 'static,
    pick: impl Fn(Color) + 'static,
) -> gtk::Box {
    captioned_color_row("Color", palettes, which, None, current, pick).0
}

/// "Fill color": the ink swatches, and first one for the outline's color.
/// `current` gives the fill's and the outline's color. Also returns a
/// function that redraws the row, for when they change from elsewhere.
fn fill_color_row(
    palettes: &SharedPalettes,
    current: impl Fn() -> (Option<Color>, Color) + 'static,
    pick: impl Fn(Option<Color>) + 'static,
) -> (gtk::Box, Rc<dyn Fn()>) {
    let current = Rc::new(current);
    let pick = Rc::new(pick);
    let outline = OutlineSwatch { current: current.clone(), pick: { let pick = pick.clone(); Rc::new(move || pick(None)) } };
    captioned_color_row("Fill color", palettes, Swatches::Ink, Some(outline), move || current().0, move |color| pick(Some(color)))
}

/// The swatch of a fill color row that stands for the outline's color.
struct OutlineSwatch {
    /// The fill's color (`None`: the outline's) and the outline's.
    current: Rc<dyn Fn() -> (Option<Color>, Color)>,
    pick: Rc<dyn Fn()>,
}

fn captioned_color_row(
    title: &str,
    palettes: &SharedPalettes,
    which: Swatches,
    outline: Option<OutlineSwatch>,
    current: impl Fn() -> Option<Color> + 'static,
    pick: impl Fn(Color) + 'static,
) -> (gtk::Box, Rc<dyn Fn()>) {
    let current: Rc<dyn Fn() -> Option<Color>> = Rc::new(current);
    let pick: Rc<dyn Fn(Color)> = Rc::new(pick);
    let areas: Rc<RefCell<Vec<gtk::DrawingArea>>> = Rc::new(RefCell::new(Vec::new()));
    let redraw = {
        let areas = areas.clone();
        move || areas.borrow().iter().for_each(|area| area.queue_draw())
    };

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.set_homogeneous(true);

    let swatch_area = || gtk::DrawingArea::builder().content_width(32).content_height(32).can_target(false).build();
    let disc = |c: &cairo::Context, w: i32, h: i32, color: Color, picked: bool| {
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        c.set_source_rgb(color.r, color.g, color.b);
        c.arc(cx, cy, 11.0, 0.0, std::f64::consts::TAU);
        let _ = c.fill();
        // Hairline so a swatch in the card's own color still reads.
        let (r, g, b) = style::ink_rgb();
        c.set_source_rgba(r, g, b, 0.22);
        c.set_line_width(1.0);
        c.arc(cx, cy, 11.0, 0.0, std::f64::consts::TAU);
        let _ = c.stroke();
        if picked {
            c.set_source_rgb(r, g, b);
            c.set_line_width(2.0);
            c.arc(cx, cy, 14.0, 0.0, std::f64::consts::TAU);
            let _ = c.stroke();
        }
    };

    if let Some(OutlineSwatch { current, pick }) = outline {
        // A ring, as the outline is one.
        let area = swatch_area();
        area.set_draw_func(move |_, c, w, h| {
            let (own, color) = current();
            let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
            let ring = |radius: f64, width: f64| {
                c.set_line_width(width);
                c.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
                let _ = c.stroke();
            };
            c.set_source_rgb(color.r, color.g, color.b);
            ring(9.0, 4.0);
            let (r, g, b) = style::ink_rgb();
            c.set_source_rgba(r, g, b, 0.22);
            ring(11.0, 1.0);
            ring(7.0, 1.0);
            if own.is_none() {
                c.set_source_rgb(r, g, b);
                ring(14.0, 2.0);
            }
        });
        let name = "Same as the outline";
        let button = gtk::Button::builder().tooltip_text(name).focus_on_click(false).child(&area).build();
        button.add_css_class("rl-btn");
        button.add_css_class("rl-swatch");
        button.update_property(&[gtk::accessible::Property::Label(name)]);
        let redraw = redraw.clone();
        button.connect_clicked(move |_| {
            pick();
            redraw();
        });
        row.append(&button);
        areas.borrow_mut().push(area);
        // One more than the card is wide for.
        row.add_css_class("rl-seven");
    }

    let mut buttons: Vec<gtk::Button> = Vec::new();
    for i in 0..5 {
        let area = swatch_area();
        {
            let current = current.clone();
            let palettes = palettes.clone();
            area.set_draw_func(move |_, c, w, h| {
                let color = palettes.borrow().colors(which)[i];
                let picked = current().is_some_and(|cur| same_rgb(cur, color));
                disc(c, w, h, color, picked);
            });
        }
        let button = gtk::Button::builder().focus_on_click(false).child(&area).build();
        button.add_css_class("rl-btn");
        button.add_css_class("rl-swatch");
        {
            let palettes = palettes.clone();
            let pick = pick.clone();
            let redraw = redraw.clone();
            button.connect_clicked(move |_| {
                let color = palettes.borrow().colors(which)[i];
                pick(color);
                redraw();
            });
        }
        let menu = {
            let palettes = palettes.clone();
            let current = current.clone();
            let pick = pick.clone();
            let button = button.downgrade();
            move || {
                let Some(button) = button.upgrade() else {
                    return;
                };
                let change = {
                    let palettes = palettes.clone();
                    let current = current.clone();
                    let pick = pick.clone();
                    let button = button.clone();
                    move || change_swatch(&button, &palettes, which, i, current.clone(), pick.clone())
                };
                let reset = {
                    let palettes = palettes.clone();
                    move || change_palettes(&palettes, |p| p.reset(which))
                };
                let items: Vec<MenuItem> = vec![
                    ("Change color…", true, Box::new(change)),
                    ("Reset palette", !palettes.borrow().is_default(which), Box::new(reset)),
                ];
                show_menu(&button, items);
            }
        };
        let menu: Rc<dyn Fn()> = Rc::new(menu);
        {
            let menu = menu.clone();
            add_secondary_click(&button, move || menu());
        }
        // A long press (finger or pen) opens the menu too, instead of picking.
        let hold = gtk::GestureLongPress::new();
        hold.connect_pressed(move |gesture, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            menu();
        });
        button.add_controller(hold);
        row.append(&button);
        buttons.push(button);
        areas.borrow_mut().push(area);
    }
    // Names each swatch after its color, now and whenever the palette changes.
    let name_swatches = {
        let palettes = palettes.clone();
        move || {
            let p = palettes.borrow();
            for (i, button) in buttons.iter().enumerate() {
                let name = p.name(which, i);
                button.set_tooltip_text(Some(&name));
                button.update_property(&[gtk::accessible::Property::Label(&name)]);
            }
        }
    };
    name_swatches();
    {
        let redraw = redraw.clone();
        palettes.borrow_mut().listeners.push(Rc::new(move || {
            name_swatches();
            redraw();
        }));
    }

    // Custom color: shows the color itself once one outside the presets is in
    // use, a plus sign until then.
    let area = swatch_area();
    {
        let current = current.clone();
        let palettes = palettes.clone();
        area.set_draw_func(move |area, c, w, h| {
            let colors = *palettes.borrow().colors(which);
            let custom = current().filter(|cur| !colors.iter().any(|color| same_rgb(*cur, *color)));
            match custom {
                Some(color) => disc(c, w, h, color, true),
                None => {
                    let fg = area.color();
                    c.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.7);
                    c.set_line_width(1.75);
                    c.set_line_cap(cairo::LineCap::Round);
                    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
                    c.move_to(cx - 6.0, cy);
                    c.line_to(cx + 6.0, cy);
                    c.move_to(cx, cy - 6.0);
                    c.line_to(cx, cy + 6.0);
                    let _ = c.stroke();
                }
            }
        });
    }
    let custom = gtk::Button::builder().tooltip_text("Custom color").focus_on_click(false).child(&area).build();
    custom.add_css_class("rl-btn");
    custom.add_css_class("rl-swatch");
    custom.update_property(&[gtk::accessible::Property::Label("Custom color")]);
    {
        let current = current.clone();
        let pick = pick.clone();
        let redraw = redraw.clone();
        custom.connect_clicked(move |button| {
            let dialog = gtk::ColorDialog::builder().title("Custom color").modal(true).build();
            let parent = button.root().and_downcast::<gtk::Window>();
            let initial = current().map(rgba_of);
            let pick = pick.clone();
            let redraw = redraw.clone();
            dialog.choose_rgba(parent.as_ref(), initial.as_ref(), gio::Cancellable::NONE, move |result| {
                if let Ok(rgba) = result {
                    pick(color_of(&rgba));
                    redraw();
                }
            });
        });
    }
    row.append(&custom);
    areas.borrow_mut().push(area);

    let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
    column.append(&caption(title));
    column.append(&row);
    (column, Rc::new(redraw))
}

/// Asks for a new color for swatch `i` of `which`. The tool goes along with
/// it if it was using the swatch's old color.
fn change_swatch(
    button: &gtk::Button,
    palettes: &SharedPalettes,
    which: Swatches,
    i: usize,
    current: Rc<dyn Fn() -> Option<Color>>,
    pick: Rc<dyn Fn(Color)>,
) {
    let old = palettes.borrow().colors(which)[i];
    let dialog = gtk::ColorDialog::builder().title("Swatch color").modal(true).with_alpha(false).build();
    let parent = button.root().and_downcast::<gtk::Window>();
    let palettes = palettes.clone();
    dialog.choose_rgba(parent.as_ref(), Some(&rgba_of(old)), gio::Cancellable::NONE, move |result| {
        let Ok(rgba) = result else {
            return;
        };
        let was_in_use = current().is_some_and(|cur| same_rgb(cur, old));
        change_palettes(&palettes, |p| p.set(which, i, color_of(&rgba)));
        if was_in_use {
            pick(palettes.borrow().colors(which)[i]);
        }
    });
}

/// A captioned slider with its value shown at the right. Values snap to
/// `step`; `on_change` runs for every new value.
fn slider(
    label: &str,
    (min, max, step): (f64, f64, f64),
    value: f64,
    on_change: impl Fn(f64) + 'static,
) -> gtk::Box {
    let decimals = if step < 1.0 { 1 } else { 0 };
    slider_showing(label, (min, max, step), value, move |v| format!("{v:.decimals$} pt"), on_change).0
}

/// `slider` with its value shown as `show` writes it. Also returns the
/// scale, and a function that moves it to a value without `on_change`.
fn slider_showing(
    label: &str,
    (min, max, step): (f64, f64, f64),
    value: f64,
    show: impl Fn(f64) -> String + 'static,
    on_change: impl Fn(f64) + 'static,
) -> (gtk::Box, gtk::Scale, Rc<dyn Fn(f64)>) {
    let show = Rc::new(show);
    let readout = figures(&show(value));
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let name = caption(label);
    name.set_hexpand(true);
    head.append(&name);
    head.append(&readout);

    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, step);
    scale.set_draw_value(false);
    scale.set_focus_on_click(false);
    scale.set_value(value.clamp(min, max));
    scale.update_property(&[gtk::accessible::Property::Label(label)]);
    let last = Rc::new(Cell::new(value));
    let set: Rc<dyn Fn(f64)> = {
        let (scale, readout, show, last) = (scale.downgrade(), readout.clone(), show.clone(), last.clone());
        Rc::new(move |v| {
            let Some(scale) = scale.upgrade() else { return };
            if (v - last.replace(v)).abs() >= f64::EPSILON {
                readout.set_text(&show(v));
                scale.set_value(v);
            }
        })
    };
    scale.connect_value_changed(move |scale| {
        let v = ((scale.value() / step).round() * step).clamp(min, max);
        if (v - last.replace(v)).abs() < f64::EPSILON {
            return;
        }
        readout.set_text(&show(v));
        on_change(v);
    });

    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.append(&head);
    column.append(&scale);
    (column, scale, set)
}

/// The fills the slider catches at, in percent.
const FILL_MARKS: [(f64, &str); 3] = [(0.0, "None"), (20.0, "Light"), (100.0, "Max")];

/// The fill (in percent) the slider takes when dragged to `value`: a mark's
/// when near one.
fn caught(value: f64) -> f64 {
    const REACH: f64 = 4.0;
    let value = value.clamp(0.0, 100.0);
    FILL_MARKS.iter().map(|(mark, _)| *mark).find(|mark| (mark - value).abs() <= REACH).unwrap_or(value.round())
}

/// "Fill": how much a shape's fill covers, from not at all to fully. The
/// slider catches a little at none, light and full. Also returns a
/// function that shows another fill.
fn fill_slider(fill: ShapeFill, on_change: impl Fn(f64) + 'static) -> (gtk::Box, Rc<dyn Fn(ShapeFill)>) {
    let percent = |fill: ShapeFill| (fill.opacity * 100.0).round();
    let (column, scale, set) = slider_showing(
        "Fill",
        (0.0, 100.0, 1.0),
        percent(fill),
        |v| if v == 0.0 { "None".to_string() } else { format!("{v:.0} %") },
        move |v| on_change(v / 100.0),
    );
    for (value, name) in FILL_MARKS {
        scale.add_mark(value, gtk::PositionType::Bottom, Some(name));
    }
    // A key or a notch of the wheel goes further than a mark holds on.
    scale.set_increments(5.0, 20.0);
    scale.connect_change_value(|scale, by, value| {
        if by != gtk::ScrollType::Jump {
            return glib::Propagation::Proceed;
        }
        scale.set_value(caught(value));
        glib::Propagation::Stop
    });
    (column, Rc::new(move |fill| set(percent(fill))))
}

/// Runs `begin` when a slider in `widget` is pressed, scrolled over or
/// moved with a key: before it changes its value.
fn on_slide(widget: &gtk::Box, begin: impl Fn() + 'static) {
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    events.connect_event(move |_, event| {
        use gdk::EventType::{ButtonPress, KeyPress, Scroll, TouchBegin};
        if matches!(event.event_type(), ButtonPress | KeyPress | Scroll | TouchBegin) {
            begin();
        }
        glib::Propagation::Proceed
    });
    widget.add_controller(events);
}

/// A sample stroke on paper in the tool's current color and width.
fn stroke_preview(look: impl Fn() -> (Color, f64, LineStyle) + 'static) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder().content_height(44).hexpand(true).build();
    area.set_draw_func(move |_, c, w, h| {
        let (w, h) = (w as f64, h as f64);
        let radius = 10.0;
        c.new_sub_path();
        c.arc(w - radius, radius, radius, -std::f64::consts::FRAC_PI_2, 0.0);
        c.arc(w - radius, h - radius, radius, 0.0, std::f64::consts::FRAC_PI_2);
        c.arc(radius, h - radius, radius, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
        c.arc(radius, radius, radius, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
        c.close_path();
        let (r, g, b) = style::paper_rgb();
        c.set_source_rgb(r, g, b);
        let _ = c.fill_preserve();
        c.clip();

        let (color, width, dash) = look();
        let sx = w / 236.0;
        c.set_source_rgba(color.r, color.g, color.b, color.a);
        c.set_line_width(width);
        c.set_line_cap(cairo::LineCap::Round);
        c.set_dash(&dash.pattern(width), 0.0);
        c.move_to(22.0 * sx, 28.0);
        c.curve_to(70.0 * sx, 4.0, 120.0 * sx, 44.0, 214.0 * sx, 16.0);
        let _ = c.stroke();
    });
    area
}

/// Select: how a drag builds a selection, plus actions on what is selected.
fn select_page(canvas: &Canvas, palettes: &SharedPalettes, refreshers: &Refreshers) -> gtk::Box {
    let page = page_box();

    // Text: a drag picks out PDF text to copy (Ctrl+C) instead of objects.
    const SHAPES: [LassoShape; 3] = [LassoShape::Rect, LassoShape::Freeform, LassoShape::Text];
    let initial = SHAPES.iter().position(|s| *s == canvas.lasso_shape()).unwrap_or(0);
    let (modes, _) = {
        let canvas = canvas.clone();
        segmented(&["Rectangle", "Freeform", "Text"], initial, move |i| canvas.set_lasso_shape(SHAPES[i]))
    };
    page.append(&modes);

    let touching = {
        let canvas = canvas.clone();
        check("Select touched objects", canvas.select_touching(), move |on| canvas.set_select_touching(on))
    };
    touching.set_tooltip_text(Some("Off: only objects that are completely inside the frame are selected"));
    page.append(&touching);

    let restyle = gtk::Box::new(gtk::Orientation::Vertical, 12);
    {
        let canvas = canvas.clone();
        restyle.append(&color_row(palettes, Swatches::Ink, || None, move |color| {
            canvas.restyle_selection(Restyle { color: Some(color), ..Default::default() });
        }));
    }
    {
        let canvas = canvas.clone();
        let press = canvas.clone();
        let width = slider("Width", (1.0, 20.0, 1.0), 3.0, move |width| {
            canvas.restyle_selection(Restyle { width: Some(width), ..Default::default() });
        });
        on_slide(&width, move || press.begin_slide());
        restyle.append(&width);
    }
    // Shown only with something selected whose line can be dashed.
    let (dash_row, show_dash) = {
        let canvas = canvas.clone();
        line_style_row(None, move |dash| {
            canvas.restyle_selection(Restyle { dash: Some(dash), ..Default::default() });
        })
    };
    restyle.append(&dash_row);
    // Fills selected rectangles and ellipses (shown only when there are some).
    let (fill_row, show_fill) = {
        let canvas = canvas.clone();
        fill_slider(ShapeFill::NONE, move |opacity| {
            canvas.restyle_selection(Restyle { fill: Some(FillChange::Opacity(opacity)), ..Default::default() });
        })
    };
    let (fill_colors, redraw_fill_colors) = {
        let (get, set) = (canvas.clone(), canvas.clone());
        fill_color_row(
            palettes,
            move || get.selection_fill().map_or((None, Color::BLACK), |(fill, outline)| (fill.color, outline)),
            move |color| set.restyle_selection(Restyle { fill: Some(FillChange::Color(color)), ..Default::default() }),
        )
    };
    {
        let canvas = canvas.clone();
        on_slide(&fill_row, move || canvas.begin_slide());
    }
    restyle.append(&fill_row);
    restyle.append(&fill_colors);
    // In front of or behind the page's other objects.
    let order = gtk::Box::new(gtk::Orientation::Vertical, 2);
    order.append(&caption("Order"));
    let order_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    order_buttons.set_homogeneous(true);
    let to_front = outline_button("To front");
    let to_back = outline_button("To back");
    for (button, front) in [(&to_front, true), (&to_back, false)] {
        let canvas = canvas.clone();
        button.connect_clicked(move |_| canvas.arrange_selection(front));
        order_buttons.append(button);
    }
    order.append(&order_buttons);
    restyle.append(&order);
    page.append(&restyle);

    // For the pen and touch; the keys and a right-click do the same.
    let clipboard = gtk::Box::new(gtk::Orientation::Vertical, 2);
    clipboard.append(&caption("Clipboard"));
    let [cut, copy, paste, duplicate] = ["Cut", "Copy", "Paste", "Duplicate"].map(outline_button);
    let grid = gtk::Grid::builder().row_spacing(6).column_spacing(6).column_homogeneous(true).build();
    for (i, button) in [&cut, &copy, &paste, &duplicate].into_iter().enumerate() {
        grid.attach(button, i as i32 % 2, i as i32 / 2, 1, 1);
    }
    clipboard.append(&grid);
    cut.set_tooltip_text(Some("Cut (Ctrl+X)"));
    copy.set_tooltip_text(Some("Copy (Ctrl+C)"));
    paste.set_tooltip_text(Some("Paste (Ctrl+V)"));
    {
        let canvas = canvas.clone();
        cut.connect_clicked(move |_| canvas.cut_selection());
    }
    {
        let canvas = canvas.clone();
        copy.connect_clicked(move |_| {
            canvas.copy_selection();
        });
    }
    {
        let canvas = canvas.clone();
        paste.connect_clicked(move |_| canvas.paste(None));
    }
    {
        let canvas = canvas.clone();
        duplicate.connect_clicked(move |_| canvas.duplicate_selection());
    }
    page.append(&clipboard);

    page.append(&separator(gtk::Orientation::Horizontal));
    let count = gtk::Label::new(None);
    count.set_xalign(0.0);
    count.set_hexpand(true);
    count.add_css_class("rl-hint");
    let delete = outline_button("Delete");
    {
        let canvas = canvas.clone();
        delete.connect_clicked(move |_| canvas.delete_selection());
    }
    // Crops a selected picture (a double-click on it does the same).
    let crop = outline_button("Crop");
    crop.set_tooltip_text(Some("Crop the selected picture (or double-click it); Enter keeps the crop, Escape drops it"));
    {
        let canvas = canvas.clone();
        crop.connect_clicked(move |_| canvas.crop_selection());
    }
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.append(&count);
    footer.append(&crop);
    footer.append(&delete);
    page.append(&footer);

    let canvas = canvas.clone();
    refreshers.borrow_mut().push(Rc::new(move || {
        let n = canvas.selection_count();
        count.set_text(&match n {
            0 => "Nothing selected".to_string(),
            1 => "1 object selected".to_string(),
            n => format!("{n} objects selected"),
        });
        restyle.set_sensitive(n > 0);
        for button in [&cut, &copy, &duplicate] {
            button.set_sensitive(n > 0);
        }
        let keymap = canvas.keymap();
        duplicate.set_tooltip_text(Some(&with_keys("Duplicate", &keymap, Command::Duplicate)));
        to_front.set_tooltip_text(Some(&with_keys("Bring to front", &keymap, Command::ToFront)));
        to_back.set_tooltip_text(Some(&with_keys("Send to back", &keymap, Command::ToBack)));
        let dash = canvas.selection_dash();
        dash_row.set_visible(dash.is_some());
        show_dash(dash.flatten());
        let fill = canvas.selection_fill();
        fill_row.set_visible(fill.is_some());
        fill_colors.set_visible(fill.is_some());
        if let Some((fill, _)) = fill {
            show_fill(fill);
            redraw_fill_colors();
        }
        delete.set_sensitive(n > 0);
        crop.set_visible(canvas.can_crop_selection());
        // The same setting also lives in the sidebar's Settings tab.
        if touching.is_active() != canvas.select_touching() {
            touching.set_active(canvas.select_touching());
        }
    }));
    page
}

fn pen_page(canvas: &Canvas, palettes: &SharedPalettes, redraw_dots: &Rc<dyn Fn()>) -> gtk::Box {
    let page = page_box();
    let preview = {
        let canvas = canvas.clone();
        stroke_preview(move || (canvas.pen_color(), canvas.pen_width(), canvas.pen_dash()))
    };
    {
        let get = canvas.clone();
        let set = canvas.clone();
        let preview = preview.clone();
        let redraw_dots = redraw_dots.clone();
        page.append(&color_row(palettes, Swatches::Ink, move || Some(get.pen_color()), move |color| {
            set.set_pen_color(color);
            preview.queue_draw();
            redraw_dots();
        }));
    }
    {
        let canvas = canvas.clone();
        let redraw = preview.clone();
        let width = slider("Width", (0.5, 20.0, 0.5), canvas.pen_width(), move |width| {
            canvas.set_pen_width(width);
            redraw.queue_draw();
        });
        width.append(&preview);
        page.append(&width);
    }
    {
        let canvas = canvas.clone();
        let preview = preview.clone();
        let (row, _) = line_style_row(Some(canvas.pen_dash()), move |dash| {
            canvas.set_pen_dash(dash);
            preview.queue_draw();
        });
        page.append(&row);
    }
    page
}

/// "Line": solid, dashed, dotted or dash-dot, each button showing its line;
/// none pressed for `None`. With it comes how to show another one as
/// pressed (without picking it).
fn line_style_row(
    active: Option<LineStyle>,
    on_pick: impl Fn(LineStyle) + 'static,
) -> (gtk::Box, impl Fn(Option<LineStyle>)) {
    const STYLES: [(LineStyle, &str); 4] = [
        (LineStyle::Solid, "Solid"),
        (LineStyle::Dashed, "Dashed"),
        (LineStyle::Dotted, "Dotted"),
        (LineStyle::DashDot, "Dash-dot"),
    ];
    let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
    row.append(&caption("Line"));
    let items = STYLES
        .iter()
        .map(|&(style, name)| {
            let draw: Drawing = Rc::new(move |c: &cairo::Context, w, h| {
                c.set_line_width(2.0);
                c.set_dash(&style.pattern(2.0), 0.0);
                c.move_to(3.0, h / 2.0);
                c.line_to(w - 3.0, h / 2.0);
                let _ = c.stroke();
            });
            (name, draw)
        })
        .collect();
    let place = |active: Option<LineStyle>| STYLES.iter().position(|(style, _)| Some(*style) == active);
    let showing = Rc::new(Cell::new(false));
    let (track, buttons) = {
        let showing = showing.clone();
        icon_segmented(items, (40, 14), place(active).unwrap_or(usize::MAX), move |i| {
            if !showing.get() {
                on_pick(STYLES[i].0);
            }
        })
    };
    row.append(&track);
    let show = move |active: Option<LineStyle>| {
        showing.set(true);
        for (i, button) in buttons.iter().enumerate() {
            button.set_active(Some(i) == place(active));
        }
        showing.set(false);
    };
    (row, show)
}

fn marker_page(canvas: &Canvas, palettes: &SharedPalettes, redraw_dots: &Rc<dyn Fn()>) -> gtk::Box {
    let page = page_box();
    let preview = {
        let canvas = canvas.clone();
        stroke_preview(move || (canvas.marker_color(), canvas.marker_width(), LineStyle::Solid))
    };
    {
        let get = canvas.clone();
        let set = canvas.clone();
        let preview = preview.clone();
        let redraw_dots = redraw_dots.clone();
        page.append(&color_row(palettes, Swatches::Marker, move || Some(get.marker_color()), move |color| {
            set.set_marker_color(color);
            preview.queue_draw();
            redraw_dots();
        }));
    }
    {
        let canvas = canvas.clone();
        let redraw = preview.clone();
        let width = slider("Width", (2.0, 40.0, 1.0), canvas.marker_width(), move |width| {
            canvas.set_marker_width(width);
            redraw.queue_draw();
        });
        width.append(&preview);
        page.append(&width);
    }
    page
}

fn eraser_page(canvas: &Canvas) -> gtk::Box {
    let page = page_box();
    let (modes, buttons) = {
        let canvas = canvas.clone();
        segmented(&["Whole stroke", "Partial"], usize::from(canvas.eraser_partial()), move |i| {
            canvas.set_eraser_partial(i == 1)
        })
    };
    buttons[0].set_tooltip_text(Some("Erase every stroke and shape the eraser touches, whole"));
    buttons[1].set_tooltip_text(Some("Erase only what the eraser goes over; shapes become strokes"));
    page.append(&modes);
    let canvas = canvas.clone();
    page.append(&slider("Size", (1.0, 40.0, 0.5), canvas.eraser_width(), move |size| {
        canvas.set_eraser_width(size);
    }));
    page
}

fn shape_page(
    canvas: &Canvas,
    palettes: &SharedPalettes,
    redraw_dots: &Rc<dyn Fn()>,
    refreshers: &Refreshers,
) -> gtk::Box {
    let page = page_box();

    // How rectangles and ellipses are filled; a line has nothing to fill.
    let (cover, show_fill) = {
        let canvas = canvas.clone();
        fill_slider(canvas.shape_fill(), move |opacity| canvas.change_shape_fill(FillChange::Opacity(opacity)))
    };
    cover.set_tooltip_text(Some("How much the fill covers. Tap inside a shape to fill it so."));
    let (fill_colors, redraw_fill_colors) = {
        let (get, set) = (canvas.clone(), canvas.clone());
        fill_color_row(palettes, move || (get.shape_fill().color, get.shape_color()), move |color| {
            set.change_shape_fill(FillChange::Color(color));
            // A color for no fill makes it a light one.
            show_fill(set.shape_fill());
        })
    };
    let fill_row = gtk::Box::new(gtk::Orientation::Vertical, 12);
    fill_row.append(&cover);
    fill_row.append(&fill_colors);
    fill_row.set_sensitive(canvas.shape_kind().closed());

    let kinds = [ShapeKind::Rectangle, ShapeKind::Ellipse, ShapeKind::Line, ShapeKind::Arrow];
    let initial = kinds.iter().position(|kind| *kind == canvas.shape_kind()).unwrap_or(0);
    let (modes, _) = {
        let canvas = canvas.clone();
        let fill_row = fill_row.clone();
        let items = [
            ("Rectangle", ShapeIcon::Rectangle),
            ("Ellipse", ShapeIcon::Ellipse),
            ("Line", ShapeIcon::Line),
            ("Arrow", ShapeIcon::Arrow),
        ]
        .into_iter()
        .map(|(name, icon)| (name, Rc::new(move |c: &cairo::Context, w, h| draw_shape_icon(c, icon, w, h)) as Drawing))
        .collect();
        icon_segmented(items, (20, 20), initial, move |i| {
            canvas.set_shape_kind(kinds[i]);
            fill_row.set_sensitive(kinds[i].closed());
        })
    };
    page.append(&modes);

    let regular = {
        let canvas = canvas.clone();
        check("Perfect circles and squares", canvas.shape_regular(), move |on| canvas.set_shape_regular(on))
    };
    regular.set_tooltip_text(Some("Ellipses become circles, rectangles squares. Holding Shift does the same."));
    page.append(&regular);
    {
        // The same setting also lives in the sidebar's Settings tab.
        let canvas = canvas.clone();
        refreshers.borrow_mut().push(Rc::new(move || {
            if regular.is_active() != canvas.shape_regular() {
                regular.set_active(canvas.shape_regular());
            }
        }));
    }

    let preview = {
        let canvas = canvas.clone();
        stroke_preview(move || (canvas.shape_color(), canvas.shape_width(), canvas.shape_dash()))
    };
    {
        let get = canvas.clone();
        let set = canvas.clone();
        let preview = preview.clone();
        let redraw_dots = redraw_dots.clone();
        page.append(&color_row(palettes, Swatches::Ink, move || Some(get.shape_color()), move |color| {
            set.set_shape_color(color);
            preview.queue_draw();
            redraw_dots();
            redraw_fill_colors();
        }));
    }
    {
        let canvas = canvas.clone();
        let redraw = preview.clone();
        let width = slider("Width", (1.0, 20.0, 1.0), canvas.shape_width(), move |width| {
            canvas.set_shape_width(width);
            redraw.queue_draw();
        });
        width.append(&preview);
        page.append(&width);
    }
    {
        let canvas = canvas.clone();
        let preview = preview.clone();
        let (row, _) = line_style_row(Some(canvas.shape_dash()), move |dash| {
            canvas.set_shape_dash(dash);
            preview.queue_draw();
        });
        page.append(&row);
    }
    page.append(&fill_row);
    page
}

/// Text: one tool for plain text, Markdown and LaTeX boxes. All three share
/// the size; color, font and inline styles exist for plain text only (the
/// other two render from their source).
fn text_page(
    canvas: &Canvas,
    palettes: &SharedPalettes,
    text_mode: &Rc<Cell<usize>>,
    apply: &Rc<dyn Fn()>,
    redraw_dots: &Rc<dyn Fn()>,
) -> gtk::Box {
    let page = page_box();

    let color = {
        let get = canvas.clone();
        let set = canvas.clone();
        let redraw_dots = redraw_dots.clone();
        color_row(palettes, Swatches::Ink, move || Some(get.text_color()), move |color| {
            set.set_text_color(color);
            redraw_dots();
        })
    };

    let size = {
        let canvas = canvas.clone();
        slider("Size", (8.0, 72.0, 1.0), canvas.text_size(), move |size| canvas.set_text_size(size))
    };

    // Font family: shows the current family, opens the system picker. Only the
    // family is taken from it - size and style have their own controls here.
    let font_name = gtk::Label::new(Some(&canvas.text_font()));
    font_name.set_xalign(0.0);
    font_name.set_hexpand(true);
    font_name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let font_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    font_row.append(&font_name);
    font_row.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
    let font = gtk::Button::builder().tooltip_text("Font").focus_on_click(false).child(&font_row).build();
    font.add_css_class("rl-btn");
    font.add_css_class("rl-outline");
    {
        let canvas = canvas.clone();
        font.connect_clicked(move |button| {
            let dialog = gtk::FontDialog::builder().title("Font").modal(true).build();
            let parent = button.root().and_downcast::<gtk::Window>();
            let canvas = canvas.clone();
            let font_name = font_name.clone();
            let initial: Option<&gtk::pango::FontFamily> = None;
            dialog.choose_family(parent.as_ref(), initial, gio::Cancellable::NONE, move |result| {
                if let Ok(family) = result {
                    let name = family.name().to_string();
                    font_name.set_text(&name);
                    canvas.set_text_font(name);
                }
            });
        });
    }

    // Momentary buttons, not toggles: they act on the selected text (or on
    // what is typed next) and have no state of their own to show.
    let styles = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    styles.set_homogeneous(true);
    let marked: [StyleButton; 4] = [
        ("<b>B</b>", "Bold", Canvas::toggle_bold),
        ("<i>I</i>", "Italic", Canvas::toggle_italic),
        ("<u>U</u>", "Underline", Canvas::toggle_underline),
        ("<s>S</s>", "Strikethrough", Canvas::toggle_strikethrough),
    ];
    for (markup, tip, action) in marked {
        let button = markup_button(&format!("<span size=\"large\">{markup}</span>"), tip);
        let canvas = canvas.clone();
        button.connect_clicked(move |_| action(&canvas));
        styles.append(&button);
    }
    let highlight = markup_button(
        "<span background=\"#FFD933\" foreground=\"#16181D\" weight=\"600\"> A </span>",
        "Highlight selected text",
    );
    {
        let canvas = canvas.clone();
        highlight.connect_clicked(move |_| canvas.toggle_highlight(TEXT_HIGHLIGHT));
    }
    styles.append(&highlight);

    let plain = gtk::Box::new(gtk::Orientation::Vertical, 8);
    plain.append(&font);
    plain.append(&styles);

    let hint = hint("");
    hint.set_max_width_chars(30);

    let show_mode: Rc<dyn Fn(usize)> = {
        let color = color.clone();
        let plain = plain.clone();
        let hint = hint.clone();
        Rc::new(move |mode: usize| {
            color.set_visible(mode == 0);
            plain.set_visible(mode == 0);
            hint.set_visible(mode != 0);
            hint.set_text(match mode {
                1 => "Shift+Enter renders the box. Inline math goes between $…$.",
                2 => "Shift+Enter renders the formula. To resize it, select it and drag a corner.",
                _ => "",
            });
        })
    };
    show_mode(text_mode.get());

    let labels: Vec<&str> = TEXT_MODES.iter().map(|(label, _)| *label).collect();
    let (modes, _) = {
        let text_mode = text_mode.clone();
        let apply = apply.clone();
        segmented(&labels, text_mode.get(), move |i| {
            text_mode.set(i);
            show_mode(i);
            apply();
        })
    };

    page.append(&modes);
    page.append(&color);
    page.append(&size);
    page.append(&plain);
    page.append(&hint);
    page
}

/// A 44 px button whose face is Pango markup (a styled letter).
fn markup_button(markup: &str, tip: &str) -> gtk::Button {
    let face = gtk::Label::new(None);
    face.set_markup(markup);
    let button = gtk::Button::builder().tooltip_text(tip).focus_on_click(false).child(&face).build();
    button.add_css_class("rl-btn");
    button.update_property(&[gtk::accessible::Property::Label(tip)]);
    button
}

fn image_page(canvas: &Canvas) -> gtk::Box {
    let page = page_box();
    page.set_spacing(8);
    let choose = outline_button("Choose image…");
    {
        let canvas = canvas.clone();
        choose.connect_clicked(move |button| insert_image_dialog(button, &canvas));
    }
    page.append(&choose);
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fill_slider_catches_at_its_marks_and_a_key_step_gets_off_them() {
        assert_eq!([-3.0, 3.6, 5.2, 16.4, 23.9, 25.0, 95.0, 96.5].map(caught), [0.0, 0.0, 5.0, 20.0, 20.0, 25.0, 95.0, 100.0]);
        assert_eq!(FILL_MARKS.map(|(mark, _)| mark / 100.0), [ShapeFill::NONE, ShapeFill::LIGHT, ShapeFill::SOLID].map(|f| f.opacity));
    }

    #[test]
    fn a_changed_swatch_is_named_by_its_color_and_saved_until_reset() {
        let palettes = Palettes::new(None, None);
        assert_eq!(palettes.borrow().saved(), (None, None), "presets are not saved");
        assert_eq!(palettes.borrow().name(Swatches::Ink, 1), "Blue");

        let told = Rc::new(Cell::new(0));
        {
            let told = told.clone();
            palettes.borrow_mut().listeners.push(Rc::new(move || told.set(told.get() + 1)));
        }
        let teal = Color { r: 0.0, g: 0.5, b: 0.5, a: 1.0 };
        change_palettes(&palettes, |p| p.set(Swatches::Ink, 1, teal));
        change_palettes(&palettes, |p| p.set(Swatches::Marker, 0, teal));
        assert_eq!(told.get(), 2);

        let p = palettes.borrow();
        assert_eq!(p.name(Swatches::Ink, 1), "#008080");
        assert!(!p.is_default(Swatches::Ink));
        // The highlighter keeps its see-through opacity.
        assert_eq!(p.colors(Swatches::Marker)[0].a, MARKER_ALPHA);
        let (ink, marker) = p.saved();
        assert_eq!(ink.map(|c| c[1]), Some(teal));
        assert_eq!(ink.map(|c| c[0]), Some(INK_COLORS[0].1));
        drop(p);

        // Loaded back as saved.
        let again = Palettes::new(ink, marker);
        assert_eq!(again.borrow().colors(Swatches::Ink)[1], teal);

        change_palettes(&palettes, |p| p.reset(Swatches::Ink));
        assert_eq!(palettes.borrow().saved().0, None);
        assert!(palettes.borrow().saved().1.is_some(), "only the one palette is reset");
    }
}
