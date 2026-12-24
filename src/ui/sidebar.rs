//! The sidebar that slides in from the left, its section buttons in the
//! top bar over it, and the section on show - "Files" (the embedded file
//! browser), "Pages" (page thumbnails, add/delete, paper), "Contents" (the
//! table of contents), "Layers" (the document's layers) or "Settings"
//! (everything about how the app behaves). All of them lay their content out
//! on the spacing system in `ui/widgets.rs`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::cairo;
use adw::prelude::*;

use crate::engine::document::{Layer, PagePattern, SharedPage};
use crate::engine::handwriting::Model;
use crate::ui::canvas::{Canvas, ContentsEntry, Relative, draw_page_pattern};
use crate::ui::file_browser::FileBrowser;
use crate::ui::flare_layout::FlareLayout;
use crate::ui::canvas::SnapGrid;
use crate::ui::style;
use crate::ui::widgets::{
    PAD, ROW_GAP, ShapeIcon, draw_shape_icon, drawn_icon, flare, hint, icon_button, figures, outline_button, section, segmented, separator, setting_row, stepper, tab_column, text_button,
};
use crate::ui::shortcuts::{self, Command};
use crate::ui::window::{WindowUi, add_secondary_click, set_dark, show_menu};

/// Width of a page thumbnail in the Pages tab (logical pixels): two
/// columns of them fit the sidebar.
const THUMB_WIDTH: i32 = 160;
/// Page thumbnails per row in the Pages tab.
const THUMB_COLUMNS: usize = 2;

/// The sidebar's sections, in rail order: (stack name, title, icon).
const SECTIONS: [(&str, &str, &str); 5] = [
    ("files", "Files", "inkpdf-folder-symbolic"),
    ("pages", "Pages", "inkpdf-pagestack-symbolic"),
    ("contents", "Contents", "inkpdf-contents-symbolic"),
    ("layers", "Layers", "inkpdf-layers-symbolic"),
    ("settings", "Settings", "inkpdf-settings-symbolic"),
];
/// Points added/removed per click on the page width/height steppers.
const PAGE_SIZE_STEP: f64 = 10.0;
/// How many bytes of rendered thumbnails are kept at most; past that the
/// least recently shown are let go.
const THUMB_CACHE_BYTES: usize = 24 << 20;

/// Page patterns offered for blank pages, in display order.
const PAGE_PATTERNS: [(&str, PagePattern); 4] = [
    ("Blank", PagePattern::Plain),
    ("Grid", PagePattern::Grid),
    ("Dotted", PagePattern::Dotted),
    ("Lined", PagePattern::Lined),
];

pub struct Sidebar {
    pub widget: gtk::Box,
    /// The section buttons, for the top bar over the sidebar.
    pub sections: gtk::Box,
    /// Brings the Pages tab in line with the canvas; wire it to
    /// `Canvas::connect_changed`. Cheap while the tab is not on screen.
    pub refresh: Rc<dyn Fn()>,
    /// Switches to the Pages tab.
    pub show_pages: Rc<dyn Fn()>,
    /// Whether the Pages tab is the one selected.
    pub showing_pages: Rc<dyn Fn() -> bool>,
    /// Switches to the Settings tab.
    pub show_settings: Rc<dyn Fn()>,
}

pub fn build(ui: &WindowUi) -> Sidebar {
    let canvas = ui.canvas();

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.add_named(&FileBrowser::new(ui).widget, Some("files"));
    let pages = PagesTab::build(&canvas);
    stack.add_named(&pages.widget, Some("pages"));
    let contents = ContentsTab::build(&canvas);
    stack.add_named(&contents.widget, Some("contents"));
    let layers = LayersTab::build(&canvas);
    stack.add_named(&layers.widget, Some("layers"));
    let settings = SettingsTab::build(ui);
    stack.add_named(&settings.widget, Some("settings"));

    // The section on show is named above it.
    let title = gtk::Label::new(Some(SECTIONS[0].1));
    title.set_xalign(0.0);
    title.add_css_class("rl-panel-title");
    title.set_margin_top(PAD);
    title.set_margin_start(PAD);
    title.set_margin_end(PAD);

    // The section buttons, for the top bar over the sidebar. Like a
    // document tab, the active one takes the panel's color and opens into
    // it, curving out into the bar's bottom edge on both sides.
    let rail = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    rail.add_css_class("rl-sections");
    // Centred over the sidebar.
    rail.set_halign(gtk::Align::Center);
    rail.set_valign(gtk::Align::End);
    let mut tabs: Vec<gtk::ToggleButton> = Vec::new();
    for (i, (name, label, icon)) in SECTIONS.into_iter().enumerate() {
        let face = gtk::Image::from_icon_name(icon);
        face.set_pixel_size(20);
        face.add_css_class("rl-rail-face");
        let button = gtk::ToggleButton::builder().child(&face).tooltip_text(label).focus_on_click(false).build();
        button.add_css_class("rl-btn");
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        if let Some(first) = tabs.first() {
            button.set_group(Some(first));
        }
        button.set_active(i == 0);
        // The flares take no room (`FlareLayout`), so the buttons sit close.
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        item.set_layout_manager(Some(FlareLayout::default()));
        item.add_css_class("rl-rail-item");
        item.set_valign(gtk::Align::End);
        let (above, below) = (flare("rl-flare-bl"), flare("rl-flare-br"));
        item.append(&above);
        item.append(&button);
        item.append(&below);
        if i == 0 {
            item.add_css_class("on");
        }
        let stack = stack.clone();
        let title = title.clone();
        let refresh_pages = pages.refresh.clone();
        let refresh_contents = contents.refresh.clone();
        let refresh_layers = layers.refresh.clone();
        let refresh_settings = settings.refresh.clone();
        let marked = item.clone();
        button.connect_toggled(move |button| {
            if !button.is_active() {
                marked.remove_css_class("on");
                return;
            }
            marked.add_css_class("on");
            stack.set_visible_child_name(name);
            title.set_text(label);
            match name {
                "pages" => refresh_pages(),
                "contents" => refresh_contents(),
                "layers" => refresh_layers(),
                "settings" => refresh_settings(),
                _ => {}
            }
        });
        rail.append(&item);
        tabs.push(button);
    }

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_hexpand(true);
    content.append(&title);
    content.append(&stack);

    let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    widget.add_css_class("rl-sidebar");
    widget.append(&content);

    let pages_button = tabs[1].clone();
    let show_pages: Rc<dyn Fn()> = {
        let pages_button = pages_button.clone();
        Rc::new(move || pages_button.set_active(true))
    };
    let showing_pages: Rc<dyn Fn() -> bool> = Rc::new(move || pages_button.is_active());
    let settings_button = tabs[4].clone();
    let show_settings: Rc<dyn Fn()> = Rc::new(move || settings_button.set_active(true));

    let refresh: Rc<dyn Fn()> = {
        let refresh_pages = pages.refresh;
        let refresh_contents = contents.refresh;
        let refresh_layers = layers.refresh;
        let refresh_settings = settings.refresh;
        Rc::new(move || {
            refresh_pages();
            refresh_contents();
            refresh_layers();
            refresh_settings();
        })
    };

    Sidebar { widget, sections: rail, refresh, show_pages, showing_pages, show_settings }
}

/// The "Layers" tab: the document's layers, the top one first. Each row
/// shows or hides its layer, makes it the one drawn on (a click on its
/// name), locks it, and has a menu to rename, reorder or delete it and to
/// move the selection onto it.
struct LayersTab {
    widget: gtk::Box,
    refresh: Rc<dyn Fn()>,
}

type Action = Rc<dyn Fn()>;

/// What the Layers tab was last built for: the layers, the active one,
/// how many marks each has and whether something is selected.
type LayersKey = (Vec<Layer>, uuid::Uuid, Vec<usize>, bool);

impl LayersTab {
    fn build(canvas: &Canvas) -> Self {
        let column = tab_column();
        column.set_spacing(ROW_GAP);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let add = outline_button("New layer");
        let note = hint("");
        note.set_visible(false);
        column.append(&list);
        column.append(&add);
        column.append(&note);
        column.append(&hint("Hidden layers are left out of exported PDFs. Marks on hidden or locked layers can't be selected or erased."));
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&column)
            .build();
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&scroller);

        let built: Rc<RefCell<Option<LayersKey>>> = Rc::new(RefCell::new(None));
        let refresh: Rc<RefCell<Option<Action>>> = Rc::new(RefCell::new(None));
        let again = {
            let refresh = refresh.clone();
            move || {
                let current = refresh.borrow().clone();
                if let Some(refresh) = current {
                    refresh();
                }
            }
        };
        let rebuild: Rc<dyn Fn()> = {
            let (canvas, widget, built) = (canvas.clone(), widget.clone(), built.clone());
            let again = Rc::new(again.clone());
            Rc::new(move || {
                if !widget.is_mapped() {
                    return;
                }
                let layers = canvas.layers();
                let active = canvas.active_layer();
                let counts: Vec<usize> = layers.iter().map(|l| canvas.layer_mark_count(l.id)).collect();
                let selection = canvas.has_selection();
                let key = (layers.clone(), active, counts.clone(), selection);
                if built.borrow().as_ref() == Some(&key) {
                    return;
                }
                *built.borrow_mut() = Some(key);
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                let count = layers.len();
                for (rank, layer) in layers.iter().enumerate().rev() {
                    let row = layer_row(&canvas, layer, layer.id == active, counts[rank], rank, count, selection, again.clone());
                    list.append(&row);
                }
                let note_text = layers.iter().find(|l| l.id == active).and_then(|l| {
                    if !l.visible {
                        Some(format!("“{}” is hidden: nothing is drawn on it until it is shown.", l.name))
                    } else if l.locked {
                        Some(format!("“{}” is locked: unlock it to draw on it.", l.name))
                    } else {
                        None
                    }
                });
                note.set_visible(note_text.is_some());
                note.set_text(note_text.as_deref().unwrap_or(""));
            })
        };
        *refresh.borrow_mut() = Some(rebuild.clone());
        {
            let canvas = canvas.clone();
            let again = again.clone();
            add.connect_clicked(move |_| {
                canvas.add_layer();
                again();
            });
        }
        Self { widget, refresh: rebuild }
    }
}

/// A row of the Layers tab for `layer` (at `rank` from the bottom of
/// `count`), with `marks` marks on it; `again` brings the tab up to date.
#[allow(clippy::too_many_arguments)]
fn layer_row(
    canvas: &Canvas,
    layer: &Layer,
    active: bool,
    marks: usize,
    rank: usize,
    count: usize,
    selection: bool,
    again: Rc<impl Fn() + 'static>,
) -> gtk::Box {
    let id = layer.id;
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    row.add_css_class("rl-layer-row");
    if active {
        row.add_css_class("on");
    }
    if !layer.visible {
        row.add_css_class("off");
    }

    let (eye_icon, eye_tip) =
        if layer.visible { ("view-reveal-symbolic", "Hide layer") } else { ("view-conceal-symbolic", "Show layer") };
    let eye = icon_button(eye_icon, eye_tip);
    eye.add_css_class("rl-small");
    {
        let (canvas, again, visible) = (canvas.clone(), again.clone(), layer.visible);
        eye.connect_clicked(move |_| {
            canvas.change_layer(id, |l| l.visible = !visible);
            again();
        });
    }

    let name = gtk::Label::new(Some(&layer.name));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let tally = figures(&marks.to_string());
    tally.add_css_class("rl-dim");
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    face.append(&name);
    face.append(&tally);
    let pick = gtk::Button::builder().child(&face).focus_on_click(false).hexpand(true).build();
    pick.add_css_class("rl-btn");
    pick.add_css_class("rl-row");
    pick.set_tooltip_text(Some(if active { "New marks go on this layer" } else { "Draw on this layer" }));
    {
        let (canvas, again) = (canvas.clone(), again.clone());
        pick.connect_clicked(move |_| {
            canvas.set_active_layer(id);
            again();
        });
    }

    let (lock_icon, lock_tip) =
        if layer.locked { ("changes-prevent-symbolic", "Unlock layer") } else { ("changes-allow-symbolic", "Lock layer") };
    let lock = icon_button(lock_icon, lock_tip);
    lock.add_css_class("rl-small");
    if layer.locked {
        lock.add_css_class("rl-set");
    }
    {
        let (canvas, again, locked) = (canvas.clone(), again.clone(), layer.locked);
        lock.connect_clicked(move |_| {
            canvas.change_layer(id, |l| l.locked = !locked);
            again();
        });
    }

    let more = icon_button("inkpdf-more-symbolic", "Layer options");
    more.add_css_class("rl-small");
    let open_menu = {
        let (canvas, again, row, more) = (canvas.clone(), again.clone(), row.clone(), more.clone());
        let (layer_name, editable) = (layer.name.clone(), layer.visible && !layer.locked);
        move || {
            let rename = {
                let (canvas, again, row, layer_name) = (canvas.clone(), again.clone(), row.clone(), layer_name.clone());
                move || rename_layer_popover(&canvas, &row, id, &layer_name, again.clone())
            };
            let (up, down, here) = {
                let (c1, c2, c3) = (canvas.clone(), canvas.clone(), canvas.clone());
                let (a1, a2, a3) = (again.clone(), again.clone(), again.clone());
                (
                    move || {
                        c1.move_layer(id, true);
                        a1();
                    },
                    move || {
                        c2.move_layer(id, false);
                        a2();
                    },
                    move || {
                        c3.move_selection_to_layer(id);
                        a3();
                    },
                )
            };
            let delete = {
                let (canvas, again, row, layer_name) = (canvas.clone(), again.clone(), row.clone(), layer_name.clone());
                move || delete_layer_asking(&canvas, &row, id, &layer_name, marks, again.clone())
            };
            show_menu(
                &more,
                vec![
                    ("Rename…", true, Box::new(rename)),
                    ("Move up", rank + 1 < count, Box::new(up)),
                    ("Move down", rank > 0, Box::new(down)),
                    ("Move selection here", selection && editable, Box::new(here)),
                    ("Delete layer", count > 1, Box::new(delete)),
                ],
            );
        }
    };
    {
        let open_menu = open_menu.clone();
        more.connect_clicked(move |_| open_menu());
    }
    add_secondary_click(&pick, open_menu);

    row.append(&eye);
    row.append(&pick);
    row.append(&lock);
    row.append(&more);
    row
}

/// Asks for a new name for the layer `id` in a field under `anchor`.
fn rename_layer_popover(canvas: &Canvas, anchor: &gtk::Box, id: uuid::Uuid, current: &str, again: Rc<impl Fn() + 'static>) {
    let entry = gtk::Entry::builder().text(current).width_chars(22).build();
    let popover = gtk::Popover::builder().child(&entry).autohide(true).build();
    popover.set_parent(anchor);
    popover.connect_closed(|p| p.unparent());
    {
        let (canvas, popover) = (canvas.clone(), popover.clone());
        entry.connect_activate(move |entry| {
            let name = entry.text().trim().to_string();
            if !name.is_empty() {
                canvas.change_layer(id, |l| l.name = name);
            }
            popover.popdown();
            again();
        });
    }
    popover.popup();
    entry.grab_focus();
}

/// Deletes the layer `id`, asking first if it has marks (they go with it).
fn delete_layer_asking(canvas: &Canvas, anchor: &gtk::Box, id: uuid::Uuid, name: &str, marks: usize, again: Rc<impl Fn() + 'static>) {
    if marks == 0 {
        canvas.delete_layer(id);
        again();
        return;
    }
    let detail = match marks {
        1 => "Its mark is deleted with it. Undo brings it back.".to_string(),
        n => format!("Its {n} marks are deleted with it. Undo brings them back."),
    };
    let dialog = gtk::AlertDialog::builder()
        .message(format!("Delete “{name}”?"))
        .detail(detail)
        .buttons(["Cancel", "Delete"])
        .cancel_button(0)
        .default_button(0)
        .modal(true)
        .build();
    let canvas = canvas.clone();
    let window = anchor.root().and_downcast::<gtk::Window>();
    dialog.choose(window.as_ref(), gtk::gio::Cancellable::NONE, move |response| {
        if let Ok(1) = response {
            canvas.delete_layer(id);
            again();
        }
    });
}

/// The "Contents" tab: the table of contents of the document's PDFs, an
/// entry per row (indented by how deep it is nested) with its page number;
/// clicking one goes to its place. Entries with entries under them fold
/// open and shut; a long table starts folded to its top level. The entry
/// of the section on show is marked.
struct ContentsTab {
    widget: gtk::Box,
    refresh: Rc<dyn Fn()>,
}

/// A row of the Contents tab.
struct ContentsRow {
    /// The whole row: indent, fold button (or the room for one), entry.
    widget: gtk::Box,
    button: gtk::Button,
    fold: Option<gtk::Button>,
    depth: usize,
    page: Option<usize>,
    open: Cell<bool>,
}

/// Up to this many entries, the table starts all open.
const CONTENTS_OPEN_LIMIT: usize = 40;

impl ContentsTab {
    fn build(canvas: &Canvas) -> Self {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.set_margin_top(PAD - 6);
        list.set_margin_bottom(PAD);
        list.set_margin_start(PAD - 10);
        list.set_margin_end(PAD - 6);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        let empty = hint("This document has no table of contents. PDFs that come with one show it here.");
        empty.set_margin_top(PAD - 6);
        empty.set_margin_start(PAD);
        empty.set_margin_end(PAD);
        empty.set_valign(gtk::Align::Start);

        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&scroller);
        widget.append(&empty);

        // What the rows were last built for, the rows, and the row last
        // clicked (marked while its page is on show).
        let built: RefCell<Option<Vec<ContentsEntry>>> = RefCell::new(None);
        // The pages' layout the rows were last checked against.
        let checked: Cell<Option<(u64, u64)>> = Cell::new(None);
        let rows: Rc<RefCell<Vec<ContentsRow>>> = Rc::new(RefCell::new(Vec::new()));
        let clicked: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
        let refresh: Rc<dyn Fn()> = {
            let canvas = canvas.clone();
            let widget = widget.clone();
            Rc::new(move || {
                if !widget.is_mapped() {
                    return;
                }
                // The entries only change with the pages' layout.
                let layout = canvas.layout_key();
                if checked.replace(Some(layout)) == Some(layout) {
                    mark_current_row(&rows.borrow(), canvas.current_index(), clicked.get());
                    return;
                }
                let entries = canvas.contents();
                if built.borrow().as_ref() != Some(&entries) {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    let open = entries.len() <= CONTENTS_OPEN_LIMIT;
                    let built_rows = entries
                        .iter()
                        .enumerate()
                        .map(|(i, entry)| {
                            let has_children = entries.get(i + 1).is_some_and(|next| next.depth > entry.depth);
                            contents_row(entry, has_children, open)
                        })
                        .collect::<Vec<_>>();
                    for (i, (row, entry)) in built_rows.iter().zip(&entries).enumerate() {
                        list.append(&row.widget);
                        if let Some(page) = entry.page {
                            let (canvas, clicked, top) = (canvas.clone(), clicked.clone(), entry.top);
                            row.button.connect_clicked(move |_| {
                                clicked.set(Some(i));
                                match top {
                                    Some(top) => canvas.scroll_to_page_point(page, top),
                                    None => canvas.scroll_to_page(page),
                                }
                            });
                        }
                        if let Some(fold) = &row.fold {
                            let (rows, canvas, clicked) = (rows.clone(), canvas.clone(), clicked.clone());
                            fold.connect_clicked(move |_| {
                                let rows = rows.borrow();
                                if let Some(row) = rows.get(i) {
                                    row.open.set(!row.open.get());
                                }
                                show_open_rows(&rows);
                                mark_current_row(&rows, canvas.current_index(), clicked.get());
                            });
                        }
                    }
                    scroller.set_visible(!entries.is_empty());
                    empty.set_visible(entries.is_empty());
                    *rows.borrow_mut() = built_rows;
                    show_open_rows(&rows.borrow());
                    clicked.set(None);
                    *built.borrow_mut() = Some(entries);
                }
                mark_current_row(&rows.borrow(), canvas.current_index(), clicked.get());
            })
        };
        Self { widget, refresh }
    }
}

/// One row of the Contents tab (its click is wired up by the caller).
fn contents_row(entry: &ContentsEntry, has_children: bool, open: bool) -> ContentsRow {
    let title = gtk::Label::new(Some(if entry.title.is_empty() { "Untitled" } else { &entry.title }));
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    face.append(&title);
    if let Some(page) = entry.page {
        let number = figures(&(page + 1).to_string());
        number.add_css_class("rl-hint");
        face.append(&number);
    }
    let button = gtk::Button::builder().child(&face).focus_on_click(false).hexpand(true).build();
    button.add_css_class("rl-btn");
    button.add_css_class("rl-row");
    if entry.depth == 0 {
        button.add_css_class("rl-top");
    }
    button.set_tooltip_text(Some(&entry.title));
    if entry.page.is_none() {
        button.set_sensitive(false);
    }

    let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    widget.set_margin_start(16 * entry.depth.min(6) as i32);
    let fold = has_children.then(|| {
        let fold = icon_button(if open { "pan-down-symbolic" } else { "pan-end-symbolic" }, "Fold open or shut");
        fold.add_css_class("rl-fold");
        fold.set_valign(gtk::Align::Center);
        fold
    });
    match &fold {
        Some(fold) => widget.append(fold),
        None => {
            let room = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            room.set_size_request(24, -1);
            widget.append(&room);
        }
    }
    widget.append(&button);
    ContentsRow { widget, button, fold, depth: entry.depth, page: entry.page, open: Cell::new(open) }
}

/// Shows the rows whose every enclosing entry is open, and turns each fold
/// button to match.
fn show_open_rows(rows: &[ContentsRow]) {
    let mut shut_above: Option<usize> = None;
    for row in rows {
        if let Some(depth) = shut_above {
            if row.depth > depth {
                row.widget.set_visible(false);
                continue;
            }
            shut_above = None;
        }
        row.widget.set_visible(true);
        if let Some(fold) = &row.fold {
            fold.set_icon_name(if row.open.get() { "pan-down-symbolic" } else { "pan-end-symbolic" });
            if !row.open.get() {
                shut_above = Some(row.depth);
            }
        }
    }
}

/// Marks the entry of the section on show: the row last clicked while its
/// page is the current one, else the last entry at or before the current
/// page - or, when that one is folded away, the open entry it is under.
fn mark_current_row(rows: &[ContentsRow], current: usize, clicked: Option<usize>) {
    let on = clicked
        .filter(|&i| rows.get(i).is_some_and(|row| row.page == Some(current)))
        .or_else(|| rows.iter().rposition(|row| row.page.is_some_and(|p| p <= current)));
    let on = on.map(|mut i| {
        while !rows[i].widget.is_visible() && i > 0 {
            let depth = rows[i].depth;
            i = rows[..i].iter().rposition(|row| row.depth < depth).unwrap_or(0);
        }
        i
    });
    for (i, row) in rows.iter().enumerate() {
        if Some(i) == on {
            row.button.add_css_class("on");
        } else {
            row.button.remove_css_class("on");
        }
    }
}

/// The "Settings" tab: how the app looks and behaves, in groups of rows on
/// a card each. Everything here is kept across restarts.
struct SettingsTab {
    widget: adw::PreferencesPage,
    /// Brings the controls in line with the canvas - some of these settings
    /// can also be changed from a tool's options card.
    refresh: Rc<dyn Fn()>,
}

/// An on/off row; `on_toggle` runs on every change.
fn switch_row(title: &str, active: bool, on_toggle: impl Fn(bool) + 'static) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder().title(title).active(active).build();
    row.connect_active_notify(move |row| on_toggle(row.is_active()));
    row
}

/// A settings row holding a whole number: - and + either side of a field
/// you can also type into.
#[derive(Clone)]
struct NumberRow {
    row: adw::ActionRow,
    adjustment: gtk::Adjustment,
}

impl NumberRow {
    fn value(&self) -> f64 {
        self.adjustment.value()
    }

    fn set_value(&self, value: f64) {
        self.adjustment.set_value(value);
    }

    fn set_sensitive(&self, sensitive: bool) {
        self.row.set_sensitive(sensitive);
    }
}

/// A `NumberRow` from `min` to `max`; `on_change` runs on every change.
fn number_row(title: &str, min: f64, max: f64, value: f64, on_change: impl Fn(f64) + 'static) -> NumberRow {
    let adjustment = gtk::Adjustment::new(value, min, max, 1.0, 10.0, 0.0);
    let minus = icon_button("list-remove-symbolic", "Decrease");
    let plus = icon_button("list-add-symbolic", "Increase");
    for button in [&minus, &plus] {
        button.add_css_class("rl-step");
        button.set_valign(gtk::Align::Center);
    }
    let field = gtk::Entry::builder().width_chars(3).max_width_chars(3).xalign(0.5).valign(gtk::Align::Center).build();
    field.add_css_class("rl-number-field");
    field.update_property(&[gtk::accessible::Property::Label(title)]);

    let show = {
        let (field, minus, plus) = (field.clone(), minus.clone(), plus.clone());
        move |adjustment: &gtk::Adjustment| {
            let value = adjustment.value();
            field.set_text(&format!("{value:.0}"));
            minus.set_sensitive(value > adjustment.lower());
            plus.set_sensitive(value < adjustment.upper());
        }
    };
    show(&adjustment);
    adjustment.connect_value_changed(move |adjustment| {
        show(adjustment);
        on_change(adjustment.value());
    });
    {
        let adjustment = adjustment.clone();
        minus.connect_clicked(move |_| adjustment.set_value(adjustment.value() - 1.0));
    }
    {
        let adjustment = adjustment.clone();
        plus.connect_clicked(move |_| adjustment.set_value(adjustment.value() + 1.0));
    }
    // A typed number counts on Enter or when the field loses focus; one
    // that doesn't parse puts the current value back.
    let commit = {
        let adjustment = adjustment.clone();
        move |field: &gtk::Entry| match field.text().trim().parse::<f64>() {
            Ok(typed) => {
                adjustment.set_value(typed.round());
                field.set_text(&format!("{:.0}", adjustment.value()));
            }
            Err(_) => field.set_text(&format!("{:.0}", adjustment.value())),
        }
    };
    {
        let commit = commit.clone();
        field.connect_activate(move |field| commit(field));
    }
    {
        // Clicking in selects the number, so typing replaces it.
        let focus = gtk::EventControllerFocus::new();
        let field_ref = field.clone();
        focus.connect_enter(move |focus| {
            if let Some(field) = focus.widget().and_downcast::<gtk::Entry>() {
                gtk::glib::idle_add_local_once(move || field.select_region(0, -1));
            }
        });
        focus.connect_leave(move |_| commit(&field_ref));
        field.add_controller(focus);
    }

    let control = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    control.add_css_class("rl-number");
    control.append(&minus);
    control.append(&field);
    control.append(&plus);
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&control);
    NumberRow { row, adjustment }
}

impl SettingsTab {
    fn build(ui: &WindowUi) -> Self {
        let canvas = ui.canvas();
        let page = adw::PreferencesPage::new();
        page.add_css_class("rl-prefs");

        // --- Appearance
        let appearance = adw::PreferencesGroup::builder().title("Appearance").build();
        let dark = adw::StyleManager::default().is_dark();
        let (scheme, _) = segmented(&["Light", "Dark"], usize::from(dark), |i| set_dark(i == 1));
        scheme.set_size_request(140, -1);
        scheme.set_valign(gtk::Align::Center);
        let theme = adw::ActionRow::builder().title("Theme").build();
        theme.add_suffix(&scheme);
        appearance.add(&theme);
        page.add(&appearance);

        // --- Saving: autosave on/off, and how often. Off is stored as an
        // interval of 0, so the interval row remembers the last real value.
        let saving = adw::PreferencesGroup::builder().title("Saving").build();
        let minutes = ui.autosave_minutes();
        let interval = {
            let ui = ui.clone();
            number_row("Autosave interval (min)", 1.0, 60.0, f64::from(minutes.max(2)), move |v| {
                if ui.autosave_minutes() > 0 {
                    ui.set_autosave_minutes(v as u32);
                }
            })
        };
        interval.set_sensitive(minutes > 0);
        let autosave = {
            let ui = ui.clone();
            let interval = interval.clone();
            switch_row("Autosave", minutes > 0, move |on| {
                interval.set_sensitive(on);
                ui.set_autosave_minutes(if on { interval.value() as u32 } else { 0 });
            })
        };
        saving.add(&autosave);
        saving.add(&interval.row);
        let reopen = {
            let ui = ui.clone();
            switch_row("Reopen tabs on start", ui.restore_tabs(), move |on| ui.set_restore_tabs(on))
        };
        reopen.set_subtitle("The files and split views open when inkpdf closed");
        saving.add(&reopen);
        page.add(&saving);

        // --- Pen
        let pen = adw::PreferencesGroup::builder().title("Pen").build();
        let pressure = {
            let canvas = canvas.clone();
            switch_row("Pressure sensitivity", canvas.pressure_enabled(), move |on| canvas.set_pressure_enabled(on))
        };
        pen.add(&pressure);
        // What a finger on a touchscreen does: scroll (and pinch to zoom),
        // leaving drawing to the stylus, or draw like it.
        let (touch_choice, _) = {
            let canvas = canvas.clone();
            segmented(&["Scroll", "Draw"], usize::from(canvas.touch_draws()), move |i| canvas.set_touch_draws(i == 1))
        };
        touch_choice.set_size_request(140, -1);
        touch_choice.set_valign(gtk::Align::Center);
        let touch = adw::ActionRow::builder().title("Touch").build();
        touch.add_suffix(&touch_choice);
        pen.add(&touch);
        let grow = {
            let canvas = canvas.clone();
            switch_row("Grow pages while writing", canvas.grow_pages(), move |on| canvas.set_grow_pages(on))
        };
        pen.add(&grow);
        page.add(&pen);

        // --- Handwriting: what is downloaded to read it with.
        let handwriting = adw::PreferencesGroup::builder().title("Handwriting").build();
        for (model, title) in [(Model::Text, "Search handwriting"), (Model::Formula, "Handwriting to formulas")] {
            let row = adw::ActionRow::builder().title(title).build();
            row.set_subtitle(&format!("{} MB, read on this device", model.size() / 1_000_000));
            let button = text_button("Download");
            button.set_valign(gtk::Align::Center);
            row.add_suffix(&button);
            handwriting.add(&row);
            let show = {
                let (ui, button) = (ui.clone(), button.clone());
                move || {
                    button.set_label(if model.is_installed() { "Remove" } else { "Download" });
                    button.set_sensitive(!ui.is_downloading(model));
                }
            };
            show();
            ui.connect_models_changed(show);
            let ui = ui.clone();
            button.connect_clicked(move |_| {
                if model.is_installed() {
                    ui.remove_model(model);
                } else {
                    ui.offer_model(model, |_| {});
                }
            });
        }
        page.add(&handwriting);

        // --- Selection
        let selection = adw::PreferencesGroup::builder().title("Selection").build();
        let touching = {
            let canvas = canvas.clone();
            switch_row("Select touched objects", canvas.select_touching(), move |on| canvas.set_select_touching(on))
        };
        selection.add(&touching);
        page.add(&selection);

        // --- Files
        let files = adw::PreferencesGroup::builder().title("Files").build();
        let hidden = {
            let ui = ui.clone();
            switch_row("Show hidden files", ui.show_hidden(), move |on| ui.set_show_hidden(on))
        };
        files.add(&hidden);
        page.add(&files);

        // --- Grid
        let grid_group = adw::PreferencesGroup::builder().title("Grid").build();
        let grid = canvas.snap_grid();
        let snap = {
            let canvas = canvas.clone();
            switch_row("Snap to grid", grid.enabled, move |on| {
                canvas.set_snap_grid(SnapGrid { enabled: on, ..canvas.snap_grid() });
            })
        };
        let show = {
            let canvas = canvas.clone();
            switch_row("Show grid", canvas.show_grid(), move |on| canvas.set_show_grid(on))
        };
        let size = {
            let canvas = canvas.clone();
            number_row("Cell size (pt)", SnapGrid::MIN_SIZE, SnapGrid::MAX_SIZE, grid.size, move |v| {
                canvas.set_snap_grid(SnapGrid { size: v, ..canvas.snap_grid() });
            })
        };
        let offset = {
            let canvas = canvas.clone();
            // `set_snap_grid` keeps the offset within one cell.
            number_row("Offset (pt)", 0.0, SnapGrid::MAX_SIZE, grid.offset, move |v| {
                canvas.set_snap_grid(SnapGrid { offset: v, ..canvas.snap_grid() });
            })
        };
        let straighten = {
            let canvas = canvas.clone();
            switch_row("Straighten lines", canvas.straighten(), move |on| canvas.set_straighten(on))
        };
        grid_group.add(&snap);
        grid_group.add(&show);
        grid_group.add(&size.row);
        grid_group.add(&offset.row);
        grid_group.add(&straighten);
        page.add(&grid_group);

        // --- Shapes
        let shapes = adw::PreferencesGroup::builder().title("Shapes").build();
        let regular = {
            let canvas = canvas.clone();
            switch_row("Perfect circles and squares", canvas.shape_regular(), move |on| canvas.set_shape_regular(on))
        };
        // What a held stroke may become is shown rather than said, between
        // the title and the switch.
        let hold = gtk::Switch::builder().active(canvas.hold_shapes()).valign(gtk::Align::Center).build();
        {
            let canvas = canvas.clone();
            hold.connect_active_notify(move |switch| canvas.set_hold_shapes(switch.is_active()));
        }
        let hold_row = adw::ActionRow::builder().title("Hold to draw").activatable_widget(&hold).build();
        let held = held_shapes_strip();
        held.set_tooltip_text(Some(
            "Rest the pen at a stroke's end: it becomes a line, arrow, rectangle, ellipse, triangle or diamond",
        ));
        hold_row.add_suffix(&held);
        hold_row.add_suffix(&hold);
        shapes.add(&regular);
        shapes.add(&hold_row);
        page.add(&shapes);

        // --- Keyboard shortcuts
        let (keys_group, refresh_keys) = shortcuts_group(ui);
        page.add(&keys_group);

        let refresh: Rc<dyn Fn()> = {
            let page = page.clone();
            Rc::new(move || {
                if !page.is_mapped() {
                    return;
                }
                // Setting a control to the value it already has fires no
                // handler, so following the canvas here cannot loop.
                let grid = canvas.snap_grid();
                touching.set_active(canvas.select_touching());
                pressure.set_active(canvas.pressure_enabled());
                grow.set_active(canvas.grow_pages());
                snap.set_active(grid.enabled);
                show.set_active(canvas.show_grid());
                size.set_value(grid.size);
                offset.set_value(grid.offset);
                straighten.set_active(canvas.straighten());
                regular.set_active(canvas.shape_regular());
                hold.set_active(canvas.hold_shapes());
                size.set_sensitive(grid.enabled);
                offset.set_sensitive(grid.enabled);
                refresh_keys();
            })
        };

        Self { widget: page, refresh }
    }
}

/// The Settings group listing every keyboard shortcut. Clicking one takes
/// the next key press as its new shortcut (Escape keeps the old one,
/// Backspace leaves none); a shortcut another command had moves over.
/// Returns the group and how to bring its labels up to date.
fn shortcuts_group(ui: &WindowUi) -> (adw::PreferencesGroup, Rc<dyn Fn()>) {
    let group = adw::PreferencesGroup::builder()
        .title("Keyboard shortcuts")
        .description("Hold a tool's key to use it only until you let go.")
        .build();
    let keymap = ui.keymap();
    let buttons: Rc<Vec<(Command, gtk::Button)>> = Rc::new(
        shortcuts::COMMANDS
            .iter()
            .map(|info| {
                let button = gtk::Button::builder()
                    .label(shortcuts::label(&keymap.accels(info.command)))
                    .valign(gtk::Align::Center)
                    .tooltip_text("Click, then press the new shortcut")
                    .build();
                button.add_css_class("rl-btn");
                button.add_css_class("rl-key");
                let row = adw::ActionRow::builder().title(info.label).build();
                row.add_suffix(&button);
                group.add(&row);
                (info.command, button)
            })
            .collect(),
    );
    let refresh: Rc<dyn Fn()> = {
        let (ui, buttons) = (ui.clone(), buttons.clone());
        Rc::new(move || {
            let keymap = ui.keymap();
            for (command, button) in buttons.iter() {
                button.set_label(&shortcuts::label(&keymap.accels(*command)));
                button.remove_css_class("on");
            }
        })
    };
    // The command whose new shortcut is being typed.
    let capturing: Rc<Cell<Option<Command>>> = Rc::new(Cell::new(None));
    let stop: Rc<dyn Fn()> = {
        let (ui, capturing, refresh) = (ui.clone(), capturing.clone(), refresh.clone());
        Rc::new(move || {
            if capturing.take().is_some() {
                ui.apply_shortcuts();
                refresh();
            }
        })
    };
    for (command, button) in buttons.iter() {
        let command = *command;
        {
            let (ui, capturing, stop) = (ui.clone(), capturing.clone(), stop.clone());
            button.connect_clicked(move |button| {
                stop();
                capturing.set(Some(command));
                ui.suspend_shortcuts();
                button.set_label("Press keys…");
                button.add_css_class("on");
                button.grab_focus();
            });
        }
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let (ui, capturing, stop) = (ui.clone(), capturing.clone(), stop.clone());
            keys.connect_key_pressed(move |_, key, _, mods| {
                if capturing.get() != Some(command) {
                    return gtk::glib::Propagation::Proceed;
                }
                let plain = !mods.intersects(
                    gtk::gdk::ModifierType::CONTROL_MASK
                        | gtk::gdk::ModifierType::SHIFT_MASK
                        | gtk::gdk::ModifierType::ALT_MASK
                        | gtk::gdk::ModifierType::SUPER_MASK,
                );
                match key {
                    gtk::gdk::Key::Escape if plain => stop(),
                    gtk::gdk::Key::BackSpace | gtk::gdk::Key::Delete if plain => {
                        ui.set_shortcut(command, None);
                        stop();
                    }
                    _ => {
                        // A modifier on its own waits for the rest.
                        if let Some(accel) = shortcuts::accel_name(key, mods) {
                            ui.set_shortcut(command, Some(&accel));
                            stop();
                        }
                    }
                }
                gtk::glib::Propagation::Stop
            });
        }
        button.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        {
            let (capturing, stop) = (capturing.clone(), stop.clone());
            focus.connect_leave(move |_| {
                if capturing.get() == Some(command) {
                    stop();
                }
            });
        }
        button.add_controller(focus);
    }
    let reset = gtk::Button::builder().label("Reset to defaults").valign(gtk::Align::Center).build();
    reset.add_css_class("rl-btn");
    reset.add_css_class("rl-key");
    {
        let (ui, refresh, stop) = (ui.clone(), refresh.clone(), stop.clone());
        reset.connect_clicked(move |_| {
            stop();
            ui.reset_shortcuts();
            refresh();
        });
    }
    let reset_row = adw::ActionRow::builder().title("All shortcuts").build();
    reset_row.add_suffix(&reset);
    group.add(&reset_row);
    (group, refresh)
}

/// What a list of thumbnail rows was built for: the document (by epoch) and
/// its pages' rounded sizes.
type RowsKey = (u64, Vec<(i32, i32)>);

/// One thumbnail of the Pages tab: its page and the page's rounded size.
#[derive(Clone, Copy)]
struct Thumb {
    index: usize,
    size: (i32, i32),
}

/// Rendered thumbnails by page index, each with the page state it shows,
/// up to `THUMB_CACHE_BYTES`.
#[derive(Default)]
struct ThumbCache {
    epoch: u64,
    entries: HashMap<usize, ThumbEntry>,
    bytes: usize,
    clock: u64,
    /// The pages whose thumbnails are being rendered, at what width.
    pending: HashMap<usize, i32>,
}

struct ThumbEntry {
    page: SharedPage,
    surface: cairo::ImageSurface,
    used: u64,
}

impl ThumbCache {
    /// Forgets everything when another document is on show.
    fn follow(&mut self, epoch: u64) {
        if self.epoch != epoch {
            *self = ThumbCache { epoch, ..ThumbCache::default() };
        }
    }

    /// Page `index`'s thumbnail, `width` pixels wide, if it shows the page
    /// as it is.
    fn fresh(&mut self, canvas: &Canvas, index: usize, width: i32) -> Option<cairo::ImageSurface> {
        self.clock += 1;
        let entry = self.entries.get_mut(&index)?;
        if entry.surface.width() != width || !canvas.page_matches(index, &entry.page) {
            return None;
        }
        entry.used = self.clock;
        Some(entry.surface.clone())
    }

    fn insert(&mut self, index: usize, page: SharedPage, surface: cairo::ImageSurface) {
        self.clock += 1;
        self.bytes += surface_bytes(&surface);
        let entry = ThumbEntry { page, surface, used: self.clock };
        if let Some(old) = self.entries.insert(index, entry) {
            self.bytes -= surface_bytes(&old.surface);
        }
        while self.bytes > THUMB_CACHE_BYTES {
            let oldest = self.entries.iter().filter(|(i, _)| **i != index).min_by_key(|(_, e)| e.used).map(|(i, _)| *i);
            let Some(old) = oldest.and_then(|i| self.entries.remove(&i)) else {
                break;
            };
            self.bytes -= surface_bytes(&old.surface);
        }
    }
}

fn surface_bytes(surface: &cairo::ImageSurface) -> usize {
    surface.stride().max(0) as usize * surface.height().max(0) as usize
}

/// The widgets of a thumbnail on show.
struct ThumbWidgets {
    button: gtk::Button,
    area: gtk::DrawingArea,
}

struct PagesTab {
    widget: gtk::Box,
    refresh: Rc<dyn Fn()>,
}

impl PagesTab {
    fn build(canvas: &Canvas) -> Self {
        let cache: Rc<RefCell<ThumbCache>> = Rc::new(RefCell::new(ThumbCache::default()));
        let current: Rc<Cell<usize>> = Rc::new(Cell::new(usize::MAX));
        // The thumbnails on show, by page.
        let shown: Rc<RefCell<HashMap<usize, ThumbWidgets>>> = Rc::default();
        // What the list was last built for: the document and its page sizes.
        let built_for: RefCell<Option<RowsKey>> = RefCell::new(None);
        let checked: Cell<Option<(u64, u64)>> = Cell::new(None);

        // A grid view makes widgets only for the thumbnails on show (and
        // a few either side), however long the document.
        let store = gtk::gio::ListStore::new::<gtk::glib::BoxedAnyObject>();
        let factory = thumb_factory(canvas, &cache, &current, &shown);
        let list = gtk::GridView::new(Some(gtk::NoSelection::new(Some(store.clone()))), Some(factory));
        list.set_min_columns(THUMB_COLUMNS as u32);
        list.set_max_columns(THUMB_COLUMNS as u32);
        list.add_css_class("rl-thumbs");
        // The thumbnail buttons bring 6 px of padding of their own and the
        // grid's cells 2 px; the margins make up the rest of `PAD`.
        list.set_margin_top(PAD - 8);
        list.set_margin_bottom(PAD - 8);
        list.set_margin_start(PAD - 8);
        list.set_margin_end(PAD - 8);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();

        let paper = PaperSection::build(canvas);

        let add = outline_button("Add page");
        add.set_tooltip_text(Some("Add a page after the current one (right-click for more)"));
        let remove = outline_button("Delete page");
        remove.set_tooltip_text(Some("Delete the current page (right-click for more)"));
        {
            let canvas = canvas.clone();
            add.connect_clicked(move |_| canvas.insert_blank_page(Relative::After));
        }
        {
            let canvas = canvas.clone();
            remove.connect_clicked(move |_| canvas.delete_current_page());
        }
        {
            let canvas = canvas.clone();
            let anchor = add.clone();
            add_secondary_click(&add, move || {
                let before = canvas.clone();
                let after = canvas.clone();
                show_menu(
                    &anchor,
                    vec![
                        ("Insert before current page", true, Box::new(move || before.insert_blank_page(Relative::Before))),
                        ("Insert after current page", true, Box::new(move || after.insert_blank_page(Relative::After))),
                    ],
                );
            });
        }
        {
            let canvas = canvas.clone();
            let anchor = remove.clone();
            add_secondary_click(&remove, move || {
                let count = canvas.page_count();
                let index = canvas.current_index();
                let before = canvas.clone();
                let after = canvas.clone();
                show_menu(
                    &anchor,
                    vec![
                        (
                            "Delete page before current",
                            count > 0 && index > 0,
                            Box::new(move || before.delete_page(Relative::Before)),
                        ),
                        (
                            "Delete page after current",
                            count > 0 && index + 1 < count,
                            Box::new(move || after.delete_page(Relative::After)),
                        ),
                    ],
                );
            });
        }
        let page_actions = gtk::Box::new(gtk::Orientation::Horizontal, ROW_GAP);
        page_actions.set_homogeneous(true);
        page_actions.append(&add);
        page_actions.append(&remove);

        let controls = tab_column();
        controls.append(&page_actions);
        controls.append(&paper.widget);

        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.append(&scroller);
        widget.append(&separator(gtk::Orientation::Horizontal));
        widget.append(&controls);

        let refresh: Rc<dyn Fn()> = {
            let canvas = canvas.clone();
            let widget = widget.clone();
            let refresh_paper = paper.refresh;
            Rc::new(move || {
                // Nothing to keep current while the tab is not on screen; it
                // refreshes when it is switched to.
                if !widget.is_mapped() {
                    return;
                }
                refresh_paper();

                // The rows only change with the pages' layout.
                let layout = canvas.layout_key();
                let rebuilt = checked.replace(Some(layout)) != Some(layout) && {
                    let key: RowsKey = (
                        canvas.doc_epoch(),
                        canvas
                            .page_sizes()
                            .iter()
                            .map(|(w, h)| (w.round() as i32, h.round() as i32))
                            .collect::<Vec<_>>(),
                    );
                    let changed = built_for.borrow().as_ref() != Some(&key);
                    if changed {
                        let thumbs: Vec<_> = key
                            .1
                            .iter()
                            .enumerate()
                            .map(|(index, &size)| gtk::glib::BoxedAnyObject::new(Thumb { index, size }))
                            .collect();
                        store.splice(0, store.n_items(), &thumbs);
                        *built_for.borrow_mut() = Some(key);
                    }
                    changed
                };

                // The thumbnails on show repaint (rendered again if their
                // page changed), the current one marked.
                let index = canvas.current_index();
                let moved = current.replace(index) != index;
                for (&i, thumb) in shown.borrow().iter() {
                    if i == index {
                        thumb.button.add_css_class("on");
                    } else {
                        thumb.button.remove_css_class("on");
                    }
                    thumb.area.queue_draw();
                }
                if (moved || rebuilt) && index < store.n_items() as usize {
                    list.scroll_to(index as u32, gtk::ListScrollFlags::NONE, None);
                }
            })
        };

        Self { widget, refresh }
    }
}

/// The page `item` shows, if any.
fn thumb_of(item: &gtk::glib::WeakRef<gtk::ListItem>) -> Option<Thumb> {
    let object = item.upgrade()?.item()?.downcast::<gtk::glib::BoxedAnyObject>().ok()?;
    let thumb = *object.borrow::<Thumb>();
    Some(thumb)
}

/// Makes the thumbnails of the Pages tab: each a button with the page
/// drawn and its number under it; click to go to the page, right-click
/// for its menu, drag onto another to move it there.
fn thumb_factory(
    canvas: &Canvas,
    cache: &Rc<RefCell<ThumbCache>>,
    current: &Rc<Cell<usize>>,
    shown: &Rc<RefCell<HashMap<usize, ThumbWidgets>>>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    {
        let (canvas, cache, current) = (canvas.clone(), cache.clone(), current.clone());
        factory.connect_setup(move |_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            item.set_activatable(false);
            let weak = item.downgrade();
            let area = gtk::DrawingArea::builder()
                .content_width(THUMB_WIDTH)
                .halign(gtk::Align::Center)
                .can_target(false)
                .build();
            {
                let (canvas, cache, current, weak) = (canvas.clone(), cache.clone(), current.clone(), weak.clone());
                area.set_draw_func(move |area, c, w, h| {
                    let (r, g, b) = style::paper_rgb();
                    c.set_source_rgb(r, g, b);
                    let _ = c.paint();
                    let Some(thumb) = thumb_of(&weak) else {
                        return;
                    };
                    let scale = area.scale_factor().max(1);
                    if let Some(surface) = thumbnail(&canvas, &cache, thumb.index, w * scale, area) {
                        let _ = c.save();
                        c.scale(1.0 / scale as f64, 1.0 / scale as f64);
                        let _ = c.set_source_surface(&surface, 0.0, 0.0);
                        let _ = c.paint();
                        let _ = c.restore();
                    }
                    // Outline: inked in for the current page, hairline otherwise.
                    if thumb.index == current.get() {
                        let (r, g, b) = style::ink_rgb();
                        c.set_source_rgb(r, g, b);
                        c.set_line_width(2.0);
                        c.rectangle(1.0, 1.0, w as f64 - 2.0, h as f64 - 2.0);
                    } else {
                        c.set_source_rgba(0.0, 0.0, 0.0, 0.3);
                        c.set_line_width(1.0);
                        c.rectangle(0.5, 0.5, w as f64 - 1.0, h as f64 - 1.0);
                    }
                    let _ = c.stroke();
                });
            }

            let number = figures("");
            let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
            column.append(&area);
            column.append(&number);
            let button = gtk::Button::builder().focus_on_click(false).child(&column).build();
            button.add_css_class("rl-btn");
            button.add_css_class("rl-thumb");
            // Top-aligned: pages of different heights in one row line up at the top.
            button.set_valign(gtk::Align::Start);
            {
                let (canvas, weak) = (canvas.clone(), weak.clone());
                button.connect_clicked(move |_| {
                    if let Some(thumb) = thumb_of(&weak) {
                        canvas.scroll_to_page(thumb.index);
                    }
                });
            }
            {
                let (canvas, weak, anchor) = (canvas.clone(), weak.clone(), button.clone());
                add_secondary_click(&button, move || {
                    if let Some(thumb) = thumb_of(&weak) {
                        show_page_menu(&canvas, &anchor, thumb.index);
                    }
                });
            }
            let drag = gtk::DragSource::builder().actions(gtk::gdk::DragAction::MOVE).build();
            {
                let weak = weak.clone();
                drag.connect_prepare(move |_, _, _| {
                    let thumb = thumb_of(&weak)?;
                    Some(gtk::gdk::ContentProvider::for_value(&(thumb.index as u32).to_value()))
                });
            }
            button.add_controller(drag);
            let drop = gtk::DropTarget::new(u32::static_type(), gtk::gdk::DragAction::MOVE);
            {
                let canvas = canvas.clone();
                drop.connect_drop(move |_, value, _, _| {
                    let (Ok(from), Some(to)) = (value.get::<u32>(), thumb_of(&weak)) else {
                        return false;
                    };
                    canvas.move_page(from as usize, to.index);
                    true
                });
            }
            button.add_controller(drop);
            item.set_child(Some(&button));
        });
    }
    {
        let (current, shown) = (current.clone(), shown.clone());
        factory.connect_bind(move |_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(thumb), Some(button)) = (thumb_of(&item.downgrade()), item.child().and_downcast::<gtk::Button>())
            else {
                return;
            };
            let column = button.child();
            let area = column.as_ref().and_then(|c| c.first_child()).and_downcast::<gtk::DrawingArea>();
            let number = area.as_ref().and_then(|a| a.next_sibling()).and_downcast::<gtk::Label>();
            let (Some(area), Some(number)) = (area, number) else {
                return;
            };
            let (page_w, page_h) = thumb.size;
            let height = (THUMB_WIDTH as f64 * page_h as f64 / page_w.max(1) as f64).round() as i32;
            area.set_content_height(height.clamp(24, 4 * THUMB_WIDTH));
            number.set_text(&(thumb.index + 1).to_string());
            let tip = format!("Go to page {} (right-click for more, drag to move)", thumb.index + 1);
            button.set_tooltip_text(Some(&tip));
            button.update_property(&[gtk::accessible::Property::Label(&tip)]);
            if thumb.index == current.get() {
                button.add_css_class("on");
            } else {
                button.remove_css_class("on");
            }
            area.queue_draw();
            shown.borrow_mut().insert(thumb.index, ThumbWidgets { button, area });
        });
    }
    {
        let shown = shown.clone();
        factory.connect_unbind(move |_, object| {
            let Some(button) = object.downcast_ref::<gtk::ListItem>().and_then(|item| item.child()) else {
                return;
            };
            shown.borrow_mut().retain(|_, thumb| thumb.button.upcast_ref::<gtk::Widget>() != &button);
        });
    }
    factory
}

/// The right-click menu of page `index`'s thumbnail.
fn show_page_menu(canvas: &Canvas, anchor: &gtk::Button, index: usize) {
    let count = canvas.page_count();
    let action = |f: fn(&Canvas, usize)| -> Box<dyn Fn()> {
        let canvas = canvas.clone();
        Box::new(move || f(&canvas, index))
    };
    show_menu(
        anchor,
        vec![
            ("Move earlier", index > 0, action(|c, i| c.move_page(i, i - 1))),
            ("Move later", index + 1 < count, action(|c, i| c.move_page(i, i + 1))),
            ("Duplicate", true, action(|c, i| c.duplicate_page(i))),
            ("Rotate clockwise", true, action(|c, i| c.rotate_page(i, true))),
            ("Rotate counterclockwise", true, action(|c, i| c.rotate_page(i, false))),
            ("Remove extra space", canvas.page_has_margins(index), action(|c, i| c.trim_margins(i))),
            ("Delete", count > 1, action(|c, i| c.remove_page(i))),
        ],
    );
}

/// The thumbnail of page `index`, `width` device pixels wide, from the
/// cache if it shows the page as it is; else it is rendered in the
/// background and `area` redrawn when it comes - meanwhile the one from
/// before (if any) shows.
fn thumbnail(
    canvas: &Canvas,
    cache: &Rc<RefCell<ThumbCache>>,
    index: usize,
    width: i32,
    area: &gtk::DrawingArea,
) -> Option<cairo::ImageSurface> {
    let mut thumbs = cache.borrow_mut();
    thumbs.follow(canvas.doc_epoch());
    if let Some(surface) = thumbs.fresh(canvas, index, width) {
        return Some(surface);
    }
    if thumbs.pending.get(&index) != Some(&width) {
        thumbs.pending.insert(index, width);
        let render = canvas.render_page_thumbnail_later(index, width);
        let (cache, area, epoch) = (cache.clone(), area.downgrade(), thumbs.epoch);
        gtk::glib::spawn_future_local(async move {
            let rendered = render.await;
            let mut thumbs = cache.borrow_mut();
            if thumbs.pending.get(&index) == Some(&width) {
                thumbs.pending.remove(&index);
            }
            // Gone (no such page any more), or another document by now.
            let Some((page, surface)) = rendered.filter(|_| thumbs.epoch == epoch) else {
                return;
            };
            thumbs.insert(index, page, surface);
            drop(thumbs);
            if let Some(area) = area.upgrade() {
                area.queue_draw();
            }
        });
    }
    thumbs.entries.get(&index).map(|entry| entry.surface.clone())
}

/// "Paper": the ruling of blank pages (pattern and spacing) and the size of
/// the current blank page. Picking a pattern sets the default for new blank
/// pages and restyles the current page if it is blank.
struct PaperSection {
    widget: gtk::Box,
    refresh: Rc<dyn Fn()>,
}

impl PaperSection {
    fn build(canvas: &Canvas) -> Self {
        let widget = section("Paper");

        let tiles = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        tiles.set_homogeneous(true);
        let mut group: Option<gtk::ToggleButton> = None;
        for (label, pattern) in PAGE_PATTERNS {
            let face = gtk::Box::new(gtk::Orientation::Vertical, 4);
            face.append(&pattern_thumbnail(pattern));
            face.append(&gtk::Label::new(Some(label)));
            let tile = gtk::ToggleButton::builder().focus_on_click(false).child(&face).build();
            tile.add_css_class("rl-btn");
            tile.add_css_class("rl-tile");
            tile.update_property(&[gtk::accessible::Property::Label(label)]);
            if let Some(first) = &group {
                tile.set_group(Some(first));
            } else {
                group = Some(tile.clone());
            }
            // Set before the handler is connected: showing the stored default
            // must not count as picking it (which would restyle the page).
            tile.set_active(pattern == canvas.blank_pattern());
            let canvas = canvas.clone();
            tile.connect_toggled(move |tile| {
                if tile.is_active() {
                    canvas.set_blank_pattern(pattern);
                }
            });
            tiles.append(&tile);
        }
        widget.append(&tiles);

        let (spacing_row, spacing_label, spacing_minus, spacing_plus) = stepper("line spacing");
        let (width_row, width_label, width_minus, width_plus) = stepper("page width");
        let (height_row, height_label, height_minus, height_plus) = stepper("page height");
        widget.append(&setting_row("Spacing", &spacing_row));
        let size_rows = gtk::Box::new(gtk::Orientation::Vertical, ROW_GAP);
        size_rows.append(&setting_row("Width", &width_row));
        size_rows.append(&setting_row("Height", &height_row));
        widget.append(&size_rows);

        let apply_all = outline_button("Apply to all pages");
        apply_all.set_tooltip_text(Some("Use this pattern and spacing on every blank page"));
        {
            let canvas = canvas.clone();
            apply_all.connect_clicked(move |_| {
                canvas.apply_blank_style_to_all(canvas.blank_pattern(), canvas.pattern_spacing());
            });
        }
        widget.append(&apply_all);

        let refresh: Rc<dyn Fn()> = {
            let canvas = canvas.clone();
            Rc::new(move || {
                spacing_label.set_text(&format!("{} pt", canvas.pattern_spacing().round() as i32));
                if let Some((w, h)) = canvas.current_page_size() {
                    width_label.set_text(&format!("{} pt", w.round() as i32));
                    height_label.set_text(&format!("{} pt", h.round() as i32));
                }
                // Only blank pages can be resized; a PDF page keeps its size.
                size_rows.set_sensitive(canvas.current_page_is_blank());
            })
        };

        let step_spacing = |delta: f64| {
            let canvas = canvas.clone();
            let refresh = refresh.clone();
            move |_: &gtk::Button| {
                canvas.set_pattern_spacing((canvas.pattern_spacing() + delta).clamp(4.0, 60.0));
                refresh();
            }
        };
        spacing_minus.connect_clicked(step_spacing(-1.0));
        spacing_plus.connect_clicked(step_spacing(1.0));

        let step_size = |dw: f64, dh: f64| {
            let canvas = canvas.clone();
            let refresh = refresh.clone();
            move |_: &gtk::Button| {
                if let Some((w, h)) = canvas.current_page_size() {
                    canvas.resize_current_page(w + dw, h + dh);
                    refresh();
                }
            }
        };
        width_minus.connect_clicked(step_size(-PAGE_SIZE_STEP, 0.0));
        width_plus.connect_clicked(step_size(PAGE_SIZE_STEP, 0.0));
        height_minus.connect_clicked(step_size(0.0, -PAGE_SIZE_STEP));
        height_plus.connect_clicked(step_size(0.0, PAGE_SIZE_STEP));

        refresh();
        Self { widget, refresh }
    }
}

/// A small live preview of a page pattern, drawn with the same code the
/// canvas uses.
/// Small drawings of the shapes a held stroke can become, in the text color.
fn held_shapes_strip() -> gtk::Box {
    const SIDE: i32 = 16;
    let strip = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    strip.set_valign(gtk::Align::Center);
    strip.set_margin_end(8);
    for shape in [
        ShapeIcon::Line,
        ShapeIcon::Arrow,
        ShapeIcon::Rectangle,
        ShapeIcon::Ellipse,
        ShapeIcon::Triangle,
        ShapeIcon::Diamond,
    ] {
        strip.append(&drawn_icon(SIDE, SIDE, Rc::new(move |c: &cairo::Context, w, h| draw_shape_icon(c, shape, w, h))));
    }
    strip
}

fn pattern_thumbnail(pattern: PagePattern) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(30)
        .content_height(40)
        .halign(gtk::Align::Center)
        .can_target(false)
        .build();
    area.set_draw_func(move |_, c, w, h| {
        c.set_source_rgb(1.0, 1.0, 1.0);
        let _ = c.paint();
        draw_page_pattern(c, pattern, 7.0, w as f64, h as f64);
        c.set_source_rgba(0.0, 0.0, 0.0, 0.35);
        c.set_line_width(1.0);
        c.rectangle(0.5, 0.5, w as f64 - 1.0, h as f64 - 1.0);
        let _ = c.stroke();
    });
    area
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::document::{Color, Margins, Page, PageKind};

    #[test]
    fn thumbnails_are_kept_up_to_a_number_of_bytes_least_recently_shown_first() {
        let page: SharedPage = Page {
            id: uuid::Uuid::new_v4(),
            kind: PageKind::Blank { color: Color::WHITE, pattern: PagePattern::Plain, pattern_spacing: 20.0 },
            width: 595.0,
            height: 842.0,
            margins: Margins::default(),
            annotations: vec![],
        }
        .into();
        // Each a quarter of the budget.
        let side = ((THUMB_CACHE_BYTES / 4 / 4) as f64).sqrt() as i32;
        let surface = || cairo::ImageSurface::create(cairo::Format::ARgb32, side, side).unwrap();
        let mut cache = ThumbCache::default();
        for index in 0..4 {
            cache.insert(index, page.clone(), surface());
        }
        assert_eq!(cache.entries.len(), 4);
        // Page 0 shown again, then a fifth: page 1 goes.
        cache.clock += 1;
        cache.entries.get_mut(&0).unwrap().used = cache.clock;
        cache.insert(4, page.clone(), surface());
        assert!(cache.bytes <= THUMB_CACHE_BYTES);
        assert!(!cache.entries.contains_key(&1));
        assert!(cache.entries.contains_key(&0) && cache.entries.contains_key(&4));
        // Replacing one counts its bytes once.
        let before = cache.bytes;
        cache.insert(4, page.clone(), surface());
        assert_eq!(cache.bytes, before);
        // Another document: all gone.
        cache.follow(7);
        assert!(cache.entries.is_empty() && cache.bytes == 0);
    }
}
