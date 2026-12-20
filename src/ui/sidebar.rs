//! The sidebar that slides in from the left: a rail of four section
//! buttons, and next to it the section on show - "Files" (the embedded file
//! browser), "Pages" (page thumbnails, add/delete, paper), "Contents" (the
//! table of contents) or "Settings" (everything about how the app
//! behaves). All of them lay their content out
//! on the spacing system in `ui/widgets.rs`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::cairo;
use adw::prelude::*;

use crate::engine::document::{Page, PagePattern};
use crate::ui::canvas::{Canvas, ContentsEntry, Relative, draw_page_pattern};
use crate::ui::file_browser::FileBrowser;
use crate::ui::flare_layout::FlareLayout;
use crate::ui::canvas::SnapGrid;
use crate::ui::style;
use crate::ui::widgets::{
    PAD, ROW_GAP, flare, hint, icon_button, mono, outline_button, section, segmented, separator, setting_row, stepper, tab_column,
};
use crate::ui::shortcuts::{self, Command};
use crate::ui::window::{WindowUi, add_secondary_click, set_dark, show_menu};

/// Width of a page thumbnail in the Pages tab (logical pixels): two
/// columns of them fit the sidebar.
const THUMB_WIDTH: i32 = 160;
/// Page thumbnails per row in the Pages tab.
const THUMB_COLUMNS: usize = 2;

/// The sidebar's sections, in rail order: (stack name, title, icon).
const SECTIONS: [(&str, &str, &str); 4] = [
    ("files", "Files", "folder-symbolic"),
    ("pages", "Pages", "inkpdf-pagestack-symbolic"),
    ("contents", "Contents", "inkpdf-contents-symbolic"),
    ("settings", "Settings", "inkpdf-settings-symbolic"),
];
/// Points added/removed per click on the page width/height steppers.
const PAGE_SIZE_STEP: f64 = 10.0;
/// Rendered thumbnails kept before the cache is dropped and rebuilt from
/// whatever is on screen - a bound for very long documents.
const THUMB_CACHE_LIMIT: usize = 240;

/// Page patterns offered for blank pages, in display order.
const PAGE_PATTERNS: [(&str, PagePattern); 4] = [
    ("Blank", PagePattern::Plain),
    ("Grid", PagePattern::Grid),
    ("Dotted", PagePattern::Dotted),
    ("Lined", PagePattern::Lined),
];

pub struct Sidebar {
    pub widget: gtk::Box,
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
    let settings = SettingsTab::build(ui);
    stack.add_named(&settings.widget, Some("settings"));

    // The section on show is named above it.
    let title = gtk::Label::new(Some(SECTIONS[0].1));
    title.set_xalign(0.0);
    title.add_css_class("rl-panel-title");
    title.set_margin_top(PAD);
    title.set_margin_start(PAD);
    title.set_margin_end(PAD);

    // A slim rail of section buttons down the sidebar's left edge. Like a
    // document tab, the active one takes the panel's color and opens into
    // it, curving out into the rail's edge above and below.
    let rail = gtk::Box::new(gtk::Orientation::Vertical, 4);
    rail.add_css_class("rl-siderail");
    let mut tabs: Vec<gtk::ToggleButton> = Vec::new();
    for (i, (name, label, icon)) in SECTIONS.into_iter().enumerate() {
        let button = gtk::ToggleButton::builder().icon_name(icon).tooltip_text(label).focus_on_click(false).build();
        button.add_css_class("rl-btn");
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        if let Some(first) = tabs.first() {
            button.set_group(Some(first));
        }
        button.set_active(i == 0);
        // The flares take no room (`FlareLayout`), so the buttons sit close.
        let item = gtk::Box::new(gtk::Orientation::Vertical, 0);
        item.set_layout_manager(Some(FlareLayout::default()));
        item.add_css_class("rl-rail-item");
        let (above, below) = (flare("rl-flare-rt"), flare("rl-flare-rb"));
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
    widget.append(&rail);
    widget.append(&content);

    let pages_button = tabs[1].clone();
    let show_pages: Rc<dyn Fn()> = {
        let pages_button = pages_button.clone();
        Rc::new(move || pages_button.set_active(true))
    };
    let showing_pages: Rc<dyn Fn() -> bool> = Rc::new(move || pages_button.is_active());
    let settings_button = tabs[3].clone();
    let show_settings: Rc<dyn Fn()> = Rc::new(move || settings_button.set_active(true));

    let refresh: Rc<dyn Fn()> = {
        let refresh_pages = pages.refresh;
        let refresh_contents = contents.refresh;
        let refresh_settings = settings.refresh;
        Rc::new(move || {
            refresh_pages();
            refresh_contents();
            refresh_settings();
        })
    };

    Sidebar { widget, refresh, show_pages, showing_pages, show_settings }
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
        let number = mono(&(page + 1).to_string());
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
        shapes.add(&regular);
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

/// Rendered thumbnails by page index, each with the page state it shows.
#[derive(Default)]
struct ThumbCache {
    epoch: u64,
    entries: HashMap<usize, (Page, cairo::ImageSurface)>,
}

struct ThumbRow {
    button: gtk::Button,
    area: gtk::DrawingArea,
    /// Whether the last draw painted the real thumbnail (as opposed to the
    /// blank placeholder used while the row is scrolled out of view).
    painted: Rc<Cell<bool>>,
}

struct PagesTab {
    widget: gtk::Box,
    refresh: Rc<dyn Fn()>,
}

impl PagesTab {
    fn build(canvas: &Canvas) -> Self {
        // The thumbnail buttons bring 6 px of padding of their own; the
        // margins make up the rest of `PAD`.
        let list = gtk::Grid::builder().column_homogeneous(true).row_spacing(4).column_spacing(4).build();
        list.set_margin_top(PAD - 6);
        list.set_margin_bottom(PAD - 6);
        list.set_margin_start(PAD - 6);
        list.set_margin_end(PAD - 6);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();

        let rows: Rc<RefCell<Vec<ThumbRow>>> = Rc::new(RefCell::new(Vec::new()));
        let cache: Rc<RefCell<ThumbCache>> = Rc::new(RefCell::new(ThumbCache::default()));
        let current: Rc<Cell<usize>> = Rc::new(Cell::new(usize::MAX));
        // What the row list was last built for: the document and its page sizes.
        let built_for: RefCell<Option<RowsKey>> = RefCell::new(None);
        let checked: Cell<Option<(u64, u64)>> = Cell::new(None);

        // Rows scrolled into view still show their placeholder: paint them.
        {
            let rows = rows.clone();
            let scroller_ref = scroller.clone();
            scroller.vadjustment().connect_value_changed(move |_| {
                for row in rows.borrow().iter() {
                    if !row.painted.get() && in_view(&row.area, &scroller_ref) {
                        row.area.queue_draw();
                    }
                }
            });
        }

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
                        rebuild_rows(&canvas, &list, &scroller, &rows, &cache, &current, &key.1);
                        *built_for.borrow_mut() = Some(key);
                    }
                    changed
                };

                let index = canvas.current_index();
                let moved = current.replace(index) != index;
                for (i, row) in rows.borrow().iter().enumerate() {
                    if i == index {
                        row.button.add_css_class("on");
                    } else {
                        row.button.remove_css_class("on");
                    }
                    // Visible rows repaint (and re-render if their page
                    // changed); hidden ones fall back to the placeholder
                    // until they scroll into view again.
                    if in_view(&row.area, &scroller) || row.painted.get() {
                        row.area.queue_draw();
                    }
                }
                if (moved || rebuilt) && let Some(row) = rows.borrow().get(index) {
                    reveal(&row.button, &list, &scroller);
                }
            })
        };

        Self { widget, refresh }
    }
}

/// Replaces the thumbnail rows with one per page of the current document.
fn rebuild_rows(
    canvas: &Canvas,
    list: &gtk::Grid,
    scroller: &gtk::ScrolledWindow,
    rows: &Rc<RefCell<Vec<ThumbRow>>>,
    cache: &Rc<RefCell<ThumbCache>>,
    current: &Rc<Cell<usize>>,
    sizes: &[(i32, i32)],
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let mut built = Vec::with_capacity(sizes.len());

    for (index, (page_w, page_h)) in sizes.iter().copied().enumerate() {
        let height = (THUMB_WIDTH as f64 * page_h as f64 / page_w.max(1) as f64).round() as i32;
        let area = gtk::DrawingArea::builder()
            .content_width(THUMB_WIDTH)
            .content_height(height.clamp(24, 4 * THUMB_WIDTH))
            .halign(gtk::Align::Center)
            .can_target(false)
            .build();
        let painted = Rc::new(Cell::new(false));
        {
            let canvas = canvas.clone();
            let cache = cache.clone();
            let current = current.clone();
            let painted = painted.clone();
            let scroller = scroller.clone();
            area.set_draw_func(move |area, c, w, h| {
                let (r, g, b) = style::paper_rgb();
                c.set_source_rgb(r, g, b);
                let _ = c.paint();

                let visible = in_view(area, &scroller);
                painted.set(visible);
                if visible {
                    let scale = area.scale_factor().max(1);
                    if let Some(surface) = thumbnail(&canvas, &cache, index, w * scale) {
                        let _ = c.save();
                        c.scale(1.0 / scale as f64, 1.0 / scale as f64);
                        let _ = c.set_source_surface(&surface, 0.0, 0.0);
                        let _ = c.paint();
                        let _ = c.restore();
                    }
                }

                // Outline: inked in for the current page, hairline otherwise.
                if index == current.get() {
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

        let number = mono(&(index + 1).to_string());
        let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
        column.append(&area);
        column.append(&number);

        let tip = format!("Go to page {} (right-click for more, drag to move)", index + 1);
        let button = gtk::Button::builder().tooltip_text(&tip).focus_on_click(false).child(&column).build();
        button.add_css_class("rl-btn");
        button.add_css_class("rl-thumb");
        button.update_property(&[gtk::accessible::Property::Label(&tip)]);
        {
            let canvas = canvas.clone();
            button.connect_clicked(move |_| canvas.scroll_to_page(index));
        }
        {
            let canvas = canvas.clone();
            let anchor = button.clone();
            add_secondary_click(&button, move || show_page_menu(&canvas, &anchor, index));
        }
        // Drag a thumbnail onto another to move its page there.
        let drag = gtk::DragSource::builder().actions(gtk::gdk::DragAction::MOVE).build();
        drag.connect_prepare(move |_, _, _| Some(gtk::gdk::ContentProvider::for_value(&(index as u32).to_value())));
        button.add_controller(drag);
        let drop = gtk::DropTarget::new(u32::static_type(), gtk::gdk::DragAction::MOVE);
        {
            let canvas = canvas.clone();
            drop.connect_drop(move |_, value, _, _| {
                let Ok(from) = value.get::<u32>() else {
                    return false;
                };
                canvas.move_page(from as usize, index);
                true
            });
        }
        button.add_controller(drop);
        // Top-aligned: pages of different heights in one row line up at the top.
        button.set_valign(gtk::Align::Start);
        list.attach(&button, (index % THUMB_COLUMNS) as i32, (index / THUMB_COLUMNS) as i32, 1, 1);
        built.push(ThumbRow { button, area, painted });
    }
    // A lone page keeps to its column instead of stretching across both.
    for column in built.len()..THUMB_COLUMNS {
        list.attach(&gtk::Box::new(gtk::Orientation::Horizontal, 0), column as i32, 0, 1, 1);
    }
    *rows.borrow_mut() = built;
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

/// The thumbnail of page `index`, `width` device pixels wide: from the cache
/// if the page still looks the same, freshly rendered otherwise.
fn thumbnail(canvas: &Canvas, cache: &Rc<RefCell<ThumbCache>>, index: usize, width: i32) -> Option<cairo::ImageSurface> {
    let mut cache = cache.borrow_mut();
    let epoch = canvas.doc_epoch();
    if cache.epoch != epoch || cache.entries.len() > THUMB_CACHE_LIMIT {
        cache.entries.clear();
        cache.epoch = epoch;
    }
    let fresh = cache
        .entries
        .get(&index)
        .is_some_and(|(page, surface)| surface.width() == width && canvas.page_matches(index, page));
    if !fresh {
        let page = canvas.page_snapshot(index)?;
        let surface = canvas.render_page_thumbnail(index, width)?;
        cache.entries.insert(index, (page, surface));
    }
    cache.entries.get(&index).map(|(_, surface)| surface.clone())
}

/// Whether any part of `widget` lies inside `scroller`'s viewport.
fn in_view(widget: &impl IsA<gtk::Widget>, scroller: &gtk::ScrolledWindow) -> bool {
    widget.compute_bounds(scroller).is_some_and(|bounds| {
        bounds.y() + bounds.height() >= 0.0 && bounds.y() <= scroller.height() as f32
    })
}

/// Scrolls `list` inside `scroller` just far enough that `row` is fully visible.
fn reveal(row: &impl IsA<gtk::Widget>, list: &gtk::Grid, scroller: &gtk::ScrolledWindow) {
    let Some(bounds) = row.compute_bounds(list) else {
        return;
    };
    let adjustment = scroller.vadjustment();
    // Bounds are relative to the grid, which sits one top margin into the
    // scrolled area.
    let top = bounds.y() as f64 + list.margin_top() as f64;
    let bottom = top + bounds.height() as f64;
    let view_top = adjustment.value();
    let view_bottom = view_top + adjustment.page_size();
    if top < view_top {
        adjustment.set_value(top);
    } else if bottom > view_bottom {
        adjustment.set_value(bottom - adjustment.page_size());
    }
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
