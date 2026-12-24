use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use uuid::Uuid;

use crate::engine::OpenDocument;
use crate::engine::autosave::{self, AutosaveMeta};
use crate::engine::document::{A4, Color, Document, FILE_EXTENSION, FillRecord, PagePattern};
use crate::engine::pdf::PdfDocument;
use crate::engine::handwriting::{FormulaReader, Model};
use crate::engine::merge::merge;
use crate::engine::storage::{self, Stamp};
use crate::ui::canvas::{Caches, Canvas, Fit, Relative, SnapGrid, ViewPosition, Zoom};
use crate::ui::settings::{self, AppSettings, Session, SessionSplit, SessionTab};
use crate::ui::shortcuts::{self, Command, Keymap};
use crate::ui::tab_strip::TabStripLayout;
use crate::ui::widgets::{flare, icon_button, figures, outline_button, separator, text_button};
use crate::ui::{picked_text, sidebar, style, tools};

const DEFAULT_WIDTH: i32 = 1200;
const DEFAULT_HEIGHT: i32 = 800;
/// Fixed width of the sidebar (files / pages / settings).
const SIDEBAR_WIDTH: f64 = 472.0;
/// Distance of the sidebar button from the window's left edge: the same as
/// the tool buttons' from the canvas's (rail offset + border + padding).
const TOGGLE_LEFT: i32 = crate::ui::tools::RAIL_LEFT + 1 + 6;
/// Longest crash-recovery autosave interval that can be set, in minutes.
const AUTOSAVE_MAX_MINUTES: u32 = 60;
/// Seconds between looks at the open file, whether it was changed elsewhere.
const LOOK_EVERY: u32 = 5;
/// Label of a document that has no file yet.
const UNTITLED: &str = "Untitled";

/// One open document. Only the active tab's document/pdf actually live in the
/// `Canvas` at any time; `switch_to_tab` moves them in and out of here.
struct Tab {
    model: Document,
    pdf: Option<PdfDocument>,
    /// The `.inkpdf` file this tab saves to on plain "Save" (None until it has
    /// one: a fresh doc, or a PDF that has not yet been saved as `.inkpdf`).
    save_path: Option<PathBuf>,
    /// The PDF the tab was opened from, so that opening it again from the
    /// file browser - a double click, the way Windows opens files, does it
    /// twice - comes back to this tab instead of loading it a second time.
    opened_from: Option<PathBuf>,
    /// Snapshot of the document as it was last loaded/saved, to detect unsaved
    /// changes before an action that would discard them.
    saved_snapshot: Option<Document>,
    /// The file in `save_path` as it was then.
    seen: Option<Stamp>,
    /// What the file has from elsewhere and the document doesn't yet.
    pending: Option<Pending>,
    /// The file as it was when it last couldn't be read (it may still be
    /// on its way here).
    unreadable: Option<Stamp>,
    zoom: Zoom,
    label: String,
    /// Stable identity of this tab's crash-recovery autosave file.
    autosave_id: Uuid,
    /// Snapshot as of the last autosave, so unchanged tabs skip the disk write.
    autosaved_snapshot: Option<Document>,
    /// What the canvas kept for the document while it was shown, for when
    /// it is shown again.
    caches: Option<Caches>,
    /// Since when the tab is not shown (`None` while it is).
    hidden_at: Option<Instant>,
    /// Where it was scrolled to when last shown.
    view: ViewPosition,
}

/// A version of a tab's document written to its file from elsewhere (or by
/// a save that found one there and merged it), to be brought into the
/// document as soon as nothing is being drawn or typed.
struct Pending {
    /// What `theirs` and the document in the tab have in common.
    base: Option<Document>,
    theirs: Document,
    seen: Stamp,
    /// How many things are in `theirs` twice already.
    kept_twice: usize,
}

/// The two documents of a split view (their tabs' `autosave_id`), which of
/// them is worked on and the split view's name (its tab's label).
#[derive(Clone)]
struct Split {
    left: Uuid,
    right: Uuid,
    edit_right: bool,
    name: String,
}

impl Split {
    fn has(&self, id: Uuid) -> bool {
        self.left == id || self.right == id
    }

    /// The document worked on.
    fn worked(&self) -> Uuid {
        if self.edit_right { self.right } else { self.left }
    }

    /// The document read in.
    fn read(&self) -> Uuid {
        if self.edit_right { self.left } else { self.right }
    }
}

/// A split view: two documents side by side in one tab of the top bar.
/// One of them is worked on in the main canvas; the other is only read in
/// (scrolling, zooming, copying its text) - which one can be changed
/// without the two changing places. Each half has a bar with its
/// document's name, so both start at the same height.
struct Beside {
    canvas: Canvas,
    /// The reading half: its bar and the reading canvas.
    pane: gtk::Box,
    title: gtk::Label,
    /// The worked-on half's bar, shown only while split.
    main_head: gtk::Box,
    main_title: gtk::Label,
    /// Where the controls of each bar go: the one on the worked-on half,
    /// and the one on the reading half.
    main_end: gtk::Box,
    reader_end: gtk::Box,
    /// The controls of the bar on the left (swap) and on the right (match
    /// scroll, match zoom, close), whichever half is on that side.
    left_controls: gtk::Box,
    right_controls: gtk::Box,
    /// "Work on this one", on the reading half's bar.
    edit_here: gtk::Button,
    swap: gtk::Button,
    match_scroll: gtk::ToggleButton,
    match_zoom: gtk::ToggleButton,
    close: gtk::Button,
    paned: gtk::Paned,
    /// Whether the worked-on half is on the right.
    flipped: Rc<Cell<bool>>,
    /// The tab shown there (its `autosave_id`), while one is.
    tab: Cell<Option<Uuid>>,
    /// The left half's share of the width.
    share: Rc<Cell<f64>>,
    /// Set while the halves are being put where `share` says.
    placing: Rc<Cell<bool>>,
    /// Keeps the halves scrolling together while "Match scroll" is on.
    link: Rc<ScrollLink>,
    /// Folds the reading half's page and zoom chip away or brings it back.
    fold_status: Rc<dyn Fn(bool)>,
}

impl Beside {
    /// Puts the halves where `share` says.
    fn place(&self) {
        place_halves(&self.paned, &self.pane, &self.share, &self.placing, self.flipped.get());
    }

    /// Puts the worked-on half on the right (`true`) or the left, with the
    /// bar controls of each side where they belong.
    fn set_flipped(&self, flipped: bool) {
        if self.flipped.get() != flipped {
            self.flipped.set(flipped);
            // Right to left, the paned puts its first half (the worked-on
            // one) on the right; the halves themselves stay left to right.
            self.paned.set_direction(if flipped { gtk::TextDirection::Rtl } else { gtk::TextDirection::Ltr });
            self.place();
        }
        let (left, right) = if flipped { (&self.reader_end, &self.main_end) } else { (&self.main_end, &self.reader_end) };
        for (controls, end) in [(&self.left_controls, left), (&self.right_controls, right)] {
            if controls.parent().as_ref() != Some(end.upcast_ref::<gtk::Widget>()) {
                if let Some(parent) = controls.parent().and_downcast::<gtk::Box>() {
                    parent.remove(controls);
                }
                end.append(controls);
            }
        }
    }
}

/// Moves one half of a split view along when the other is scrolled: by
/// the same distance on the page (so by more on screen if it is zoomed in
/// further). Zooming and loading a document move a half too; those moves
/// aren't passed on.
#[derive(Default)]
struct ScrollLink {
    /// The last scroll positions and zooms seen: main half, reading half.
    last: Cell<[(f64, f64); 2]>,
    /// Set while one half is being moved along with the other.
    busy: Cell<bool>,
    /// Bumped by `pause`; a move is passed on only once a pause is over.
    paused: Cell<u32>,
}

impl ScrollLink {
    fn remember(&self, main: &Canvas, reader: &Canvas) {
        let at = |canvas: &Canvas| (canvas.root.vadjustment().value(), canvas.zoom());
        self.last.set([at(main), at(reader)]);
    }

    /// Stops passing moves on for a moment, while documents change places.
    fn pause(self: &Rc<Self>, main: &Canvas, reader: &Canvas) {
        self.paused.set(self.paused.get() + 1);
        let (link, main, reader) = (self.clone(), main.clone(), reader.clone());
        glib::timeout_add_local_once(Duration::from_millis(300), move || {
            link.paused.set(link.paused.get() - 1);
            link.remember(&main, &reader);
        });
    }

    /// Wires the link between the two canvases; `on` says whether it is
    /// wanted at the moment.
    fn connect(self: &Rc<Self>, main: &Canvas, reader: &Canvas, on: impl Fn() -> bool + Clone + 'static) {
        for side in 0..2 {
            let (from, to) = if side == 0 { (main.clone(), reader.clone()) } else { (reader.clone(), main.clone()) };
            let (link, on, main, reader) = (self.clone(), on.clone(), main.clone(), reader.clone());
            from.root.vadjustment().connect_value_changed(move |adjustment| {
                if link.busy.get() {
                    return;
                }
                let (value, zoom) = (adjustment.value(), from.zoom());
                let (was, was_zoom) = link.last.get()[side];
                if on() && link.paused.get() == 0 && (zoom - was_zoom).abs() < 1e-9 && zoom > 0.0 {
                    let other = to.root.vadjustment();
                    link.busy.set(true);
                    other.set_value(other.value() + (value - was) * to.zoom() / zoom);
                    link.busy.set(false);
                }
                link.remember(&main, &reader);
            });
        }
    }
}

fn place_halves(paned: &gtk::Paned, pane: &gtk::Box, share: &Cell<f64>, placing: &Cell<bool>, flipped: bool) {
    // GTK keeps the position where both halves have their least room. The
    // position is the first (worked-on) half's width, on the right when
    // flipped; `share` is the left half's.
    let width = paned.width();
    if pane.is_visible() && width > 0 {
        let first = if flipped { 1.0 - share.get() } else { share.get() };
        placing.set(true);
        paned.set_position((f64::from(width) * first).round() as i32);
        placing.set(false);
    }
}

/// How far the halves of a split view can be moved apart (left share).
const BESIDE_SHARES: (f64, f64) = (0.2, 0.8);

/// The bar over a half of a split view: the document's name, then `button`
/// and room for more (the returned box).
fn split_head(button: &gtk::Widget) -> (gtk::Box, gtk::Label, gtk::Box) {
    let title = gtk::Label::new(None);
    title.set_xalign(0.0);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    title.add_css_class("rl-split-title");
    let end = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    head.add_css_class("rl-split-head");
    head.append(&title);
    button.set_valign(gtk::Align::Center);
    head.append(button);
    head.append(&end);
    (head, title, end)
}

/// A square icon button for a split view's bar.
fn split_button(icon: &str, tip: &str) -> gtk::Button {
    let button = icon_button(icon, tip);
    button.add_css_class("rl-small");
    button.set_valign(gtk::Align::Center);
    button
}

fn split_toggle(icon: &str, name: &str, tip: &str, active: bool) -> gtk::ToggleButton {
    let toggle = gtk::ToggleButton::builder().icon_name(icon).tooltip_text(tip).focus_on_click(false).active(active).build();
    toggle.add_css_class("rl-btn");
    toggle.add_css_class("rl-small");
    toggle.set_valign(gtk::Align::Center);
    toggle.update_property(&[gtk::accessible::Property::Label(name)]);
    toggle
}

/// Builds the split view around `main` (the canvas with its controls) with
/// the reading half hidden; `share` is the left half's share of the width.
fn build_beside(main: &gtk::Overlay, share: f64, match_scroll: bool, match_zoom: bool) -> Rc<Beside> {
    let canvas = Canvas::new_reader();
    let status = build_status_chip(&canvas);
    {
        let refresh = status.refresh.clone();
        canvas.connect_changed(move || refresh());
    }
    // Its page button has no sidebar to open.
    status.pages.set_can_target(false);
    let reader = gtk::Overlay::new();
    reader.set_child(Some(&canvas.root));
    reader.add_overlay(&status.widget);
    reader.set_hexpand(true);
    reader.set_vexpand(true);

    let match_scroll =
        split_toggle("inkpdf-match-scroll-symbolic", "Match scroll", "Match scroll: both documents scroll together", match_scroll);
    let match_zoom =
        split_toggle("inkpdf-match-zoom-symbolic", "Match zoom", "Match zoom: both documents at the same zoom", match_zoom);
    let swap = split_button("inkpdf-swap-symbolic", "Swap sides");
    let close = split_button("inkpdf-close-symbolic", "Close split view (both stay open in tabs)");
    let left_controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    left_controls.append(&swap);
    let right_controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    right_controls.append(&match_scroll);
    right_controls.append(&match_zoom);
    right_controls.append(&close);

    // The pen marks the half that is worked on; on the other half it is
    // the way to work on that one instead.
    let editing = split_toggle("inkpdf-pen-symbolic", "Working on this document", "Working on this document", true);
    editing.set_can_target(false);
    let edit_here = split_button("inkpdf-pen-symbolic", "Work on this document");

    let (head, title, reader_end) = split_head(edit_here.upcast_ref());
    let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
    pane.add_css_class("rl-beside");
    pane.append(&head);
    pane.append(&reader);
    pane.set_visible(false);

    let (main_head, main_title, main_end) = split_head(editing.upcast_ref());
    main_head.set_visible(false);
    let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
    left.append(&main_head);
    left.append(main);
    // Whichever side the paned puts them on, they read left to right.
    left.set_direction(gtk::TextDirection::Ltr);
    pane.set_direction(gtk::TextDirection::Ltr);

    let paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .start_child(&left)
        .end_child(&pane)
        .resize_start_child(true)
        .resize_end_child(true)
        .shrink_start_child(false)
        .shrink_end_child(false)
        .vexpand(true)
        .build();
    let share = Rc::new(Cell::new(share.clamp(BESIDE_SHARES.0, BESIDE_SHARES.1)));
    let placing = Rc::new(Cell::new(false));
    let flipped = Rc::new(Cell::new(false));
    // A move while a button or finger is down is the user's dragging the
    // halves apart: kept, as a share of the width. Any other change of
    // width (the window, the sidebar: they change the largest position
    // too) puts them back at that share.
    let pressed = Rc::new(Cell::new(false));
    {
        let presses = gtk::EventControllerLegacy::new();
        presses.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pressed = pressed.clone();
        presses.connect_event(move |_, event| {
            match event.event_type() {
                gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => pressed.set(true),
                gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd | gdk::EventType::TouchCancel => {
                    pressed.set(false)
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        paned.add_controller(presses);
    }
    {
        let (pane, share, placing, pressed, flipped) =
            (pane.clone(), share.clone(), placing.clone(), pressed.clone(), flipped.clone());
        paned.connect_max_position_notify(move |paned| {
            if !pressed.get() {
                place_halves(paned, &pane, &share, &placing, flipped.get());
            }
        });
    }
    {
        let (pane, share, placing, flipped) = (pane.clone(), share.clone(), placing.clone(), flipped.clone());
        paned.connect_position_notify(move |paned| {
            let width = paned.width();
            if pane.is_visible() && pressed.get() && !placing.get() && width > 0 {
                let first = f64::from(paned.position()) / f64::from(width);
                let left = if flipped.get() { 1.0 - first } else { first };
                share.set(left.clamp(BESIDE_SHARES.0, BESIDE_SHARES.1));
            }
        });
    }
    let beside = Rc::new(Beside {
        canvas,
        pane,
        title,
        main_head,
        main_title,
        main_end,
        reader_end,
        left_controls,
        right_controls,
        edit_here,
        swap,
        match_scroll,
        match_zoom,
        close,
        paned,
        flipped,
        tab: Cell::new(None),
        share,
        placing,
        link: Rc::new(ScrollLink::default()),
        fold_status: status.set_folded.clone(),
    });
    beside.set_flipped(false);
    beside
}

/// How long a tab may stay in the background before its PDF workers are
/// stopped and its caches let go - started again when it is shown.
const TAB_IDLE: Duration = Duration::from_secs(120);

impl Tab {
    /// A new document of one blank A4 page with the given ruling.
    fn blank(pattern: PagePattern, spacing: f64) -> Self {
        let mut model = Document::new();
        model.insert_blank_page(0, A4.0, A4.1, Color::WHITE, pattern, spacing);
        Tab {
            saved_snapshot: Some(model.clone()),
            seen: None,
            pending: None,
            unreadable: None,
            model,
            pdf: None,
            save_path: None,
            opened_from: None,
            zoom: Zoom::WHOLE_PAGE,
            label: UNTITLED.to_string(),
            autosave_id: Uuid::new_v4(),
            autosaved_snapshot: None,
            caches: None,
            view: ViewPosition::TOP,
            hidden_at: None,
        }
    }

    /// The document without unsaved changes, to tell whether there are any.
    fn clean(&self) -> Option<&Document> {
        match &self.pending {
            Some(pending) => pending.base.as_ref(),
            None => self.saved_snapshot.as_ref(),
        }
    }

    /// What the canvas needs to show the tab: its document - with its PDF
    /// workers, started again if they were stopped - zoom and caches.
    fn take_for_canvas(&mut self) -> (OpenDocument, Zoom, Option<Caches>) {
        self.hidden_at = None;
        let pdf = self.pdf.take().or_else(|| {
            PdfDocument::from_sources(self.model.sources().map(|source| source.bytes.clone())).unwrap_or_else(|e| {
                eprintln!("inkpdf: the PDF could not be opened again: {e:#}");
                None
            })
        });
        (OpenDocument { model: self.model.clone(), pdf }, self.zoom, self.caches.take())
    }
}

/// Where crash-recovery autosaves live (per user, outside the config dir).
fn autosave_dir() -> PathBuf {
    glib::user_data_dir().join("inkpdf").join("autosave")
}

/// Something the window can be asked to do later.
type Action = Rc<dyn Fn()>;

#[derive(Clone)]
pub struct WindowUi {
    window: adw::ApplicationWindow,
    canvas: Canvas,
    /// The tab strip in the top bar; filled by `rebuild_tab_bar`.
    tab_bar: gtk::Box,
    /// The active tab's unsaved-changes dot (recreated with the strip), kept
    /// so it can follow the document without rebuilding every tab.
    active_dot: Rc<RefCell<Option<gtk::Box>>>,
    tabs: Rc<RefCell<Vec<Tab>>>,
    active_tab: Rc<Cell<usize>>,
    /// Set while a background autosave write is still running; a tick that
    /// finds it set skips this round instead of piling up threads.
    autosave_busy: Arc<AtomicBool>,
    /// Minutes between crash-recovery autosaves (0 = off) and the timer that
    /// is currently armed for it.
    autosave_minutes: Rc<Cell<u32>>,
    autosave_timer: Rc<RefCell<Option<glib::SourceId>>>,
    /// Folders pinned in the file browser.
    places: Rc<RefCell<Vec<PathBuf>>>,
    /// The files opened or saved last, most recent first.
    recent: Rc<RefCell<Vec<PathBuf>>>,
    /// The tools' color swatches, as the user set them.
    palettes: tools::SharedPalettes,
    /// Whether the file browser lists hidden folders and files, and how to
    /// make it list them again once that changes (set by the browser).
    show_hidden: Rc<Cell<bool>>,
    /// Whether the open tabs come back at the next start.
    restore_tabs: Rc<Cell<bool>>,
    browser_refresh: Rc<RefCell<Option<Action>>>,
    /// Opens the sidebar on its Settings tab; set once the sidebar exists.
    settings_opener: Rc<RefCell<Option<Action>>>,
    /// Starts presenting, or stops; set once the window is put together.
    presenter: Rc<RefCell<Option<Action>>>,
    /// The split view's reading half.
    beside: Rc<Beside>,
    /// The split views.
    splits: Rc<RefCell<Vec<Split>>>,
    /// How many split views were made, to number the next one's name.
    splits_made: Rc<Cell<u32>>,
    search_bar: SearchBar,
    /// The keyboard shortcuts in force.
    keymap: Rc<RefCell<Keymap>>,
    /// Shows the shortcuts in force in the tool rail's tooltips.
    show_tool_keys: Rc<dyn Fn(&Keymap)>,
    /// Whether the page and zoom chip is folded away (as chosen; a split
    /// view folds it for as long as it is shown).
    status_folded: Rc<Cell<bool>>,
    /// Where the page to go to is typed (see `StatusChip`).
    page_field: gtk::Entry,
    /// Folds the page and zoom chip away or brings it back.
    fold_status: Rc<dyn Fn(bool)>,
    /// Shows short messages over the document (see `tell`), and the one
    /// shown last.
    messages: adw::ToastOverlay,
    message: Rc<RefCell<Option<adw::Toast>>>,
    /// Whether a file is being looked at for changes (see `look_at_file`).
    looking: Rc<Cell<bool>>,
    /// The model being downloaded, if one is.
    downloading: Rc<Cell<Option<Model>>>,
    /// Told whenever a model was downloaded or removed.
    models_listeners: Rc<RefCell<Vec<Rc<dyn Fn()>>>>,
}

impl WindowUi {
    /// Shows `text` for a few seconds at the bottom of the document, in
    /// place of the message before, with a button that runs `action`.
    fn tell(&self, text: &str, button: &str, action: impl Fn(&WindowUi) + 'static) {
        let toast = adw::Toast::builder().title(text).use_markup(false).button_label(button).build();
        let ui = self.clone();
        toast.connect_button_clicked(move |_| action(&ui));
        self.show_toast(toast);
    }

    /// Like `tell`, without a button.
    fn say(&self, text: &str) {
        self.show_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    fn show_toast(&self, toast: adw::Toast) {
        if let Some(before) = self.message.replace(Some(toast.clone())) {
            before.dismiss();
        }
        self.messages.add_toast(toast);
    }

    /// Runs `f` whenever a model to read handwriting with was downloaded or
    /// removed.
    pub(crate) fn connect_models_changed(&self, f: impl Fn() + 'static) {
        self.models_listeners.borrow_mut().push(Rc::new(f));
    }

    fn models_changed(&self) {
        let listeners = self.models_listeners.borrow().clone();
        for listener in listeners {
            listener();
        }
    }

    pub(crate) fn is_downloading(&self, model: Model) -> bool {
        self.downloading.get() == Some(model)
    }

    /// Deletes the downloaded `model`.
    pub(crate) fn remove_model(&self, model: Model) {
        if let Err(err) = model.remove() {
            show_error(&self.window, &format!("It could not be removed: {err}"));
        }
        self.models_changed();
    }

    /// Asks whether to download `model` and does so, then goes on with
    /// `and_then`.
    pub(crate) fn offer_model(&self, model: Model, and_then: impl Fn(&WindowUi) + 'static) {
        if self.downloading.get().is_some() {
            self.say("A download is still running");
            return;
        }
        let (message, use_of, of) = match model {
            Model::Text => ("Search handwriting?", "To find words in handwriting", "DE·HTR v2, made for German, Apache-2.0 license"),
            Model::Formula => ("Read handwritten formulas?", "To turn handwriting into formulas", "Pix2Text MFR 1.5, MIT license"),
        };
        let dialog = gtk::AlertDialog::builder()
            .message(message)
            .detail(format!(
                "{use_of}, inkpdf needs a model of {} MB ({of}). It is downloaded once, from huggingface.co. \
                 The reading is done on this device: your notes don't leave it.",
                model.size() / 1_000_000
            ))
            .buttons(["Cancel", "Download"])
            .cancel_button(0)
            .default_button(1)
            .modal(true)
            .build();
        let ui = self.clone();
        dialog.choose(Some(&self.window), gio::Cancellable::NONE, move |choice| {
            if choice == Ok(1) {
                ui.download_model(model, and_then);
            }
        });
    }

    fn download_model(&self, model: Model, and_then: impl Fn(&WindowUi) + 'static) {
        if self.downloading.get().is_some() {
            return;
        }
        self.downloading.set(Some(model));
        self.models_changed();
        let (done, cancelled) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let toast = adw::Toast::builder().title("Downloading…").button_label("Cancel").timeout(0).build();
        {
            let cancelled = cancelled.clone();
            toast.connect_button_clicked(move |_| cancelled.store(true, Ordering::Relaxed));
        }
        self.show_toast(toast.clone());
        let ui = self.clone();
        {
            let (ui, done, toast) = (ui.clone(), done.clone(), toast.clone());
            glib::timeout_add_local(Duration::from_millis(300), move || {
                if ui.downloading.get().is_none() {
                    return glib::ControlFlow::Break;
                }
                toast.set_title(&format!("Downloading… {} %", 100 * done.load(Ordering::Relaxed) / model.size()));
                glib::ControlFlow::Continue
            });
        }
        glib::spawn_future_local(async move {
            let stop = cancelled.clone();
            let result = gio::spawn_blocking(move || model.download(&done, &stop))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("it stopped unexpectedly")));
            ui.downloading.set(None);
            toast.dismiss();
            ui.models_changed();
            match result {
                Ok(()) => and_then(&ui),
                Err(_) if cancelled.load(Ordering::Relaxed) => {}
                Err(err) => show_error(&ui.window, &format!("The download failed: {err:#}")),
            }
        });
    }

    /// Turns the selected pen strokes into a formula.
    fn read_formula(&self) {
        let Some(written) = self.canvas.selected_ink() else {
            return;
        };
        if !Model::Formula.is_installed() {
            self.offer_model(Model::Formula, WindowUi::read_formula);
            return;
        }
        let toast = adw::Toast::builder().title("Reading the formula…").timeout(0).build();
        self.show_toast(toast.clone());
        let epoch = self.canvas.doc_epoch();
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let ink = written.ink.clone();
            let read = gio::spawn_blocking(move || FormulaReader::load()?.read(&ink))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("it stopped unexpectedly")));
            toast.dismiss();
            match read {
                Ok(latex) if latex.trim().is_empty() => ui.say("No formula could be made out"),
                Ok(latex) => {
                    if ui.canvas.doc_epoch() == epoch && ui.canvas.replace_with_formula(&written, &latex) {
                        ui.tell("Check the formula: signs are misread at times", "Undo", |ui| ui.canvas.undo());
                    }
                }
                Err(err) => show_error(&ui.window, &format!("The formula could not be read: {err:#}")),
            }
        });
    }

    /// The keyboard shortcuts in force.
    pub fn keymap(&self) -> Keymap {
        self.keymap.borrow().clone()
    }

    /// Gives `command` the one shortcut `accel` (none for `None`) and puts
    /// the shortcuts into force.
    pub fn set_shortcut(&self, command: Command, accel: Option<&str>) {
        self.keymap.borrow_mut().set(command, accel);
        self.apply_shortcuts();
        self.persist_settings();
    }

    /// Back to the default shortcuts.
    pub fn reset_shortcuts(&self) {
        self.keymap.borrow_mut().reset();
        self.apply_shortcuts();
        self.persist_settings();
    }

    /// Puts the shortcuts into force: the window commands' accelerators,
    /// and the canvas's keys.
    pub fn apply_shortcuts(&self) {
        let keymap = self.keymap.borrow().clone();
        if let Some(app) = self.window.application() {
            for command in shortcuts::WINDOW_COMMANDS {
                let accels = keymap.accels(command);
                let accels: Vec<&str> = accels.iter().map(String::as_str).collect();
                app.set_accels_for_action(&format!("win.{}", shortcuts::info(command).id), &accels);
            }
        }
        (self.show_tool_keys)(&keymap);
        self.canvas.set_keymap(keymap);
    }

    /// Lifts every shortcut while a new one is being typed in Settings, so
    /// pressing, say, Ctrl+S sets it instead of saving. `apply_shortcuts`
    /// puts them back.
    pub fn suspend_shortcuts(&self) {
        if let Some(app) = self.window.application() {
            for command in shortcuts::WINDOW_COMMANDS {
                app.set_accels_for_action(&format!("win.{}", shortcuts::info(command).id), &[]);
            }
        }
        self.canvas.set_keymap(Keymap::with_changes(
            shortcuts::COMMANDS.iter().map(|i| (i.id.to_string(), Vec::new())).collect(),
        ));
    }

    /// Brings the window to the front.
    pub fn present(&self) {
        self.window.present();
    }

    /// Loads a `.pdf` or `.inkpdf` file into the active tab.
    fn load_path(&self, path: &Path) {
        if let Some((open, seen)) = self.read_path(path) {
            self.show_opened(open, seen, path);
        }
    }

    /// Reads the `.pdf` or `.inkpdf` file `path`, or says why that failed.
    fn read_path(&self, path: &Path) -> Option<(OpenDocument, Option<Stamp>)> {
        let opened = if is_inkpdf(path) {
            OpenDocument::from_inkpdf_path(path).map(|(open, seen)| (open, Some(seen)))
        } else {
            OpenDocument::from_pdf_path(path).map(|open| (open, None))
        };
        opened
            .inspect_err(|err| show_error(&self.window, &format!("“{}” could not be opened: {err:#}", file_label(path))))
            .ok()
    }

    /// Puts the document read from `path` into the active tab.
    fn show_opened(&self, open: OpenDocument, seen: Option<Stamp>, path: &Path) {
        let is_inkpdf = is_inkpdf(path);
        self.with_active_tab(|t| {
            t.saved_snapshot = Some(open.model.clone());
            t.seen = seen;
            t.pending = None;
            t.unreadable = None;
            t.save_path = is_inkpdf.then(|| path.to_path_buf());
            t.opened_from = (!is_inkpdf).then(|| path.to_path_buf());
        });
        self.canvas.set_open_document(open);
        self.show_title(Some(path));
        self.note_recent(path, true);
        self.warn_if_unprotected();
        if is_inkpdf {
            self.look_for_copies(path);
        }
    }

    /// Looks whether the file of the active tab was changed elsewhere since
    /// it was read or written, and brings such changes in.
    fn look_at_file(&self) {
        let id = self.tab_id(self.active_tab.get());
        self.take_pending();
        let (path, seen, unreadable) = {
            let tabs = self.tabs.borrow();
            let tab = &tabs[self.active_tab.get()];
            let (Some(path), Some(seen), None) = (tab.save_path.clone(), tab.seen, &tab.pending) else {
                return;
            };
            (path, seen, tab.unreadable)
        };
        if self.looking.replace(true) {
            return;
        }
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let there = path.clone();
            let changed = gio::spawn_blocking(move || {
                let now = Stamp::at(&there).filter(|&now| now != seen && Some(now) != unreadable)?;
                Some(storage::load_stamped(&there).map_err(|_| now))
            })
            .await
            .unwrap_or(None);
            ui.looking.set(false);
            // Not if it was saved or renamed meanwhile.
            ui.with_tab(id, |t| {
                if t.seen != Some(seen) || t.pending.is_some() || t.save_path.as_ref() != Some(&path) {
                    return;
                }
                match changed {
                    Some(Ok((theirs, seen))) => {
                        t.pending = Some(Pending { base: t.saved_snapshot.clone(), theirs, seen, kept_twice: 0 });
                    }
                    Some(Err(now)) => t.unreadable = Some(now),
                    None => {}
                }
            });
            ui.take_pending();
        });
    }

    /// Brings what is pending for the active tab into its document, unless
    /// something is being drawn or typed: then it waits.
    fn take_pending(&self) {
        if self.canvas.is_busy() {
            return;
        }
        let Some(Pending { base, theirs, seen, kept_twice }) = self.with_active_tab(|t| t.pending.take()) else {
            return;
        };
        let before = self.canvas.document();
        let merged = self.canvas.merge_in(base.as_ref(), &theirs).map(|twice| twice + kept_twice);
        let news = self.canvas.document() != before;
        self.with_active_tab(|t| {
            t.seen = Some(seen);
            t.saved_snapshot = Some(theirs);
        });
        self.refresh_dirty();
        match merged {
            Ok(0) if news => self.say(&format!("“{}” was changed elsewhere: its changes are in now", self.active_label())),
            Ok(0) => {}
            Ok(twice) => self.say(&format!("“{}” was changed elsewhere. {}", self.active_label(), kept_twice_text(twice))),
            Err(err) => show_error(&self.window, &format!("The changes made elsewhere could not be brought in: {err:#}")),
        }
    }

    /// Says so if a sync program put a copy with other changes beside the
    /// document just opened from `path`.
    fn look_for_copies(&self, path: &Path) {
        let (ui, id, path) = (self.clone(), self.tab_id(self.active_tab.get()), path.to_path_buf());
        glib::spawn_future_local(async move {
            let copies = gio::spawn_blocking(move || storage::conflict_copies(&path)).await.unwrap_or_default();
            if let Some(copy) = copies.into_iter().next() {
                ui.tell("There is a copy of this document with other changes", "Merge", move |ui| {
                    if let Some(idx) = ui.index_of(id) {
                        ui.switch_to_tab(idx);
                        ui.merge_copy(&copy);
                    }
                });
            }
        });
    }

    /// Brings what the document at `path`, another copy of the active one,
    /// has and this one doesn't into it.
    fn merge_copy(&self, path: &Path) {
        let theirs = match storage::load(path) {
            Ok(theirs) => theirs,
            Err(err) => {
                show_error(&self.window, &format!("“{}” could not be opened: {err:#}", file_label(path)));
                return;
            }
        };
        let before = self.canvas.document();
        match self.canvas.merge_in(None, &theirs) {
            Ok(twice) => {
                let text = match twice {
                    0 if self.canvas.document() == before => "Everything in the copy was here already".to_string(),
                    0 => "The copy's changes are in now".to_string(),
                    _ => kept_twice_text(twice),
                };
                let copy = path.to_path_buf();
                self.tell(&text, "Trash copy", move |ui| ui.trash_copy(&copy));
            }
            Err(err) => show_error(&self.window, &format!("The copy could not be merged: {err:#}")),
        }
    }

    /// Saves the active tab and moves the copy at `path`, which was merged
    /// into it, to the trash.
    fn trash_copy(&self, path: &Path) {
        let path = path.to_path_buf();
        self.save_tab_then(self.tab_id(self.active_tab.get()), move |ui| {
            if let Err(err) = gio::File::for_path(&path).trash(gio::Cancellable::NONE) {
                show_error(&ui.window, &format!("“{}” could not be moved to the trash: {err}", file_label(&path)));
            }
            ui.refresh_browser();
        });
    }

    /// Says once if PDFs are read without the full sandbox on this system.
    fn warn_if_unprotected(&self) {
        static SAID: AtomicBool = AtomicBool::new(false);
        let Some(missing) = crate::engine::pdf::unprotected() else {
            return;
        };
        if SAID.swap(true, Ordering::Relaxed) {
            return;
        }
        self.tell("PDFs are opened with less protection on this system", "Details", move |ui| {
            let dialog = gtk::AlertDialog::builder()
                .message("Less protection from malicious PDFs")
                .detail(format!(
                    "inkpdf reads PDFs in a separate program part that is shut off from your files. \
                     Not all of that could be set up here: {missing}.\n\nOpen only PDFs you trust."
                ))
                .modal(true)
                .build();
            dialog.show(Some(&ui.window));
        });
    }

    /// The tab `id` was written to its file as `model`: there is nothing
    /// left to recover, and a copy kept for that would soon be older than
    /// the file.
    fn note_saved(&self, id: Uuid, model: Document, seen: Stamp) {
        // One being written right now is dropped by the next autosave tick.
        let writing = self.autosave_busy.load(Ordering::SeqCst);
        self.with_tab(id, |t| {
            t.saved_snapshot = Some(model);
            t.seen = Some(seen);
            t.pending = None;
            if !writing {
                t.autosaved_snapshot = None;
            }
        });
        autosave::remove(&autosave_dir(), id);
        self.refresh_dirty();
    }

    pub(crate) fn canvas(&self) -> Canvas {
        self.canvas.clone()
    }

    /// The active tab's label: its file name, or "Untitled".
    fn active_label(&self) -> String {
        self.tabs.borrow()[self.active_tab.get()].label.clone()
    }

    /// Whether tab `idx` has unsaved changes. Unlike `is_dirty`, this never
    /// commits an open text edit, so it is safe to call at any time.
    fn tab_has_changes(&self, idx: usize) -> bool {
        let tabs = self.tabs.borrow();
        let tab = &tabs[idx];
        if idx == self.active_tab.get() {
            self.canvas.differs_from(tab.clean())
        } else {
            tab.clean() != Some(&tab.model)
        }
    }

    /// Brings the active tab's unsaved-changes dot in line with the document.
    fn refresh_dirty(&self) {
        let active = self.active_tab.get();
        let read_half = self.split_of(self.tab_id(active)).and_then(|split| self.index_of(split.read()));
        let dirty = self.tab_has_changes(active) || read_half.is_some_and(|r| self.tab_has_changes(r));
        if let Some(dot) = self.active_dot.borrow().as_ref() {
            dot.set_visible(dirty);
        }
    }

    fn with_active_tab<R>(&self, f: impl FnOnce(&mut Tab) -> R) -> R {
        let mut tabs = self.tabs.borrow_mut();
        f(&mut tabs[self.active_tab.get()])
    }

    /// Runs `f` on the tab `id` names (its `autosave_id`), if it is still
    /// open - for work that ends after the user may have switched tabs.
    fn with_tab(&self, id: Uuid, f: impl FnOnce(&mut Tab)) {
        if let Some(tab) = self.tabs.borrow_mut().iter_mut().find(|t| t.autosave_id == id) {
            f(tab);
        }
    }

    /// Writes `model` to `path` on a background thread, then calls
    /// `done` with the outcome back on the main thread; the window stays
    /// responsive meanwhile.
    fn save_in_background(&self, model: Document, path: PathBuf, done: impl FnOnce(&WindowUi, anyhow::Result<Stamp>) + 'static) {
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || storage::save(&model, &path))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("saving stopped unexpectedly")));
            done(&ui, result);
        });
    }

    fn save_path(&self) -> Option<PathBuf> {
        self.tabs.borrow()[self.active_tab.get()].save_path.clone()
    }

    /// Whether the active tab's document differs from its last loaded/saved snapshot.
    fn is_dirty(&self) -> bool {
        let saved = self.tabs.borrow()[self.active_tab.get()].clean().cloned();
        match (self.canvas.document(), saved) {
            (Some(current), Some(saved)) => current != saved,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// Those of the tabs `ids` that have unsaved changes. Ends an open text
    /// edit first, so that what is being typed counts as well.
    fn unsaved_of(&self, ids: &[Uuid]) -> Vec<Uuid> {
        self.canvas.commit_editing();
        let unsaved = |&id: &Uuid| self.index_of(id).is_some_and(|i| self.tab_has_changes(i));
        ids.iter().copied().filter(unsaved).collect()
    }

    /// Goes on with `and_then` once nothing in the tabs `ids` would be lost
    /// by it: asks whether to save or discard what isn't saved yet, if
    /// anything. Cancel, there or on choosing a file, ends it.
    fn once_saved(&self, ids: &[Uuid], and_then: Rc<dyn Fn(&WindowUi)>) {
        let unsaved = self.unsaved_of(ids);
        if unsaved.is_empty() {
            and_then(self);
            return;
        }
        let names: Vec<String> =
            unsaved.iter().filter_map(|&id| self.index_of(id)).map(|i| self.tabs.borrow()[i].label.clone()).collect();
        let dialog = gtk::AlertDialog::builder()
            .message("Save changes?")
            .detail(unsaved_text(&names))
            .buttons(["Cancel", "Discard", if names.len() == 1 { "Save" } else { "Save all" }])
            .cancel_button(0)
            .default_button(2)
            .modal(true)
            .build();
        let (ui, ids) = (self.clone(), ids.to_vec());
        dialog.choose(Some(&self.window), gio::Cancellable::NONE, move |response| match response {
            Ok(1) => and_then(&ui),
            // Asks again should one of them have been changed meanwhile.
            Ok(2) => ui.save_tabs_then(unsaved, Rc::new(move |ui| ui.once_saved(&ids, and_then.clone()))),
            _ => {}
        });
    }

    /// Saves the tabs `ids` one after another, then calls `and_then`; not
    /// if one of them couldn't be saved.
    fn save_tabs_then(&self, mut ids: Vec<Uuid>, and_then: Rc<dyn Fn(&WindowUi)>) {
        if ids.is_empty() {
            and_then(self);
            return;
        }
        let id = ids.remove(0);
        self.save_tab_then(id, move |ui| ui.save_tabs_then(ids.clone(), and_then.clone()));
    }

    /// Names the active tab (and the window) after the file, or "Untitled"
    /// for a document with no file yet, and rebuilds the tab strip.
    fn show_title(&self, path: Option<&Path>) {
        let label = match path {
            Some(p) => file_label(p),
            None => UNTITLED.to_string(),
        };
        self.with_active_tab(|t| t.label = label);
        self.sync_title();
    }

    /// Brings the window title and the tab strip in line with the tabs, e.g.
    /// after another tab became the active one.
    fn sync_title(&self) {
        self.window.set_title(Some(&format!("{} - inkpdf", self.active_label())));
        self.rebuild_tab_bar();
    }

    /// Puts the cursor where the page to go to is typed, unfolding the bar
    /// it is in.
    fn type_page(&self) {
        if self.canvas.is_presenting() {
            return;
        }
        (self.fold_status)(false);
        if self.page_field.is_mapped() {
            self.page_field.grab_focus();
            return;
        }
        // Folded away it can't have the focus until it starts to show.
        let handler: Rc<Cell<Option<glib::SignalHandlerId>>> = Rc::default();
        let id = {
            let handler = handler.clone();
            self.page_field.connect_map(move |field| {
                if let Some(id) = handler.take() {
                    field.disconnect(id);
                }
                let field = field.clone();
                glib::idle_add_local_once(move || {
                    field.grab_focus();
                });
            })
        };
        handler.set(Some(id));
    }

    /// Plain save: write to the known file if there is one, else fall back to "save as".
    fn save(&self) {
        self.save_tab_then(self.tab_id(self.active_tab.get()), |_| {});
    }

    /// Saves the tab `id`, whether it is the one on show or not, and calls
    /// `and_then` once that is done; without a file yet it asks for one.
    fn save_tab_then(&self, id: Uuid, and_then: impl Fn(&WindowUi) + 'static) {
        let Some(idx) = self.index_of(id) else {
            return;
        };
        let Some(path) = self.tabs.borrow()[idx].save_path.clone() else {
            // On show, so that one sees what is to be given a name.
            self.switch_to_tab(idx);
            save_dialog_then(self, id, and_then);
            return;
        };
        let Some(model) = self.tab_document(id) else {
            return;
        };
        // What the file has from elsewhere goes along, or this would undo it.
        let (base, seen, pending) = {
            let tabs = self.tabs.borrow();
            let tab = &tabs[idx];
            match &tab.pending {
                Some(p) => (Some(p.theirs.clone()), Some(p.seen), Some((p.base.clone(), p.theirs.clone(), p.kept_twice))),
                None => (tab.saved_snapshot.clone(), tab.seen, None),
            }
        };
        let (ui, ours) = (self.clone(), model.clone());
        glib::spawn_future_local(async move {
            let saved = gio::spawn_blocking(move || {
                let mut kept_twice = 0;
                let whole = pending.map(|(base, theirs, before)| {
                    let merged = merge(base.as_ref(), &ours, &theirs);
                    kept_twice = before + merged.kept_twice;
                    merged.doc
                });
                let mut saved = storage::save_merged(whole.as_ref().unwrap_or(&ours), &path, base.as_ref(), seen)?;
                let written = saved.merged.take().map(|merged| {
                    kept_twice += merged.kept_twice;
                    merged.doc
                });
                anyhow::Ok((saved.stamp, written.or(whole).map(|doc| (doc, kept_twice))))
            })
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("saving stopped unexpectedly")));
            match saved {
                Ok((seen, None)) => ui.note_saved(id, model, seen),
                Ok((seen, Some((theirs, kept_twice)))) => {
                    ui.note_saved(id, model.clone(), seen);
                    ui.with_tab(id, |t| t.pending = Some(Pending { base: Some(model), theirs, seen, kept_twice }));
                    ui.take_pending();
                }
                Err(err) => {
                    show_error(&ui.window, &format!("{err:#}"));
                    return;
                }
            }
            and_then(&ui);
        });
    }

    /// The folder the document in tab `idx` came from, if any.
    fn folder_of(&self, idx: usize) -> Option<gio::File> {
        let tabs = self.tabs.borrow();
        let path = tabs[idx].save_path.as_ref().or(tabs[idx].opened_from.as_ref())?;
        path.parent().filter(|p| p.is_dir()).map(gio::File::for_path)
    }

    /// The document in the tab `id`, as it is now.
    fn tab_document(&self, id: Uuid) -> Option<Document> {
        let idx = self.index_of(id)?;
        if idx == self.active_tab.get() {
            return self.canvas.document();
        }
        Some(self.tabs.borrow()[idx].model.clone())
    }

    /// Minutes between crash-recovery autosaves; 0 means they are off.
    pub(crate) fn autosave_minutes(&self) -> u32 {
        self.autosave_minutes.get()
    }

    /// Changes the autosave interval and re-arms the timer for it.
    pub(crate) fn set_autosave_minutes(&self, minutes: u32) {
        self.autosave_minutes.set(minutes.min(AUTOSAVE_MAX_MINUTES));
        self.arm_autosave();
    }

    /// (Re)starts the periodic timer that snapshots unsaved tabs.
    fn arm_autosave(&self) {
        if let Some(old) = self.autosave_timer.borrow_mut().take() {
            old.remove();
        }
        let minutes = self.autosave_minutes.get();
        if minutes > 0 {
            let ui = self.clone();
            *self.autosave_timer.borrow_mut() = Some(glib::timeout_add_seconds_local(minutes * 60, move || {
                ui.autosave_all();
                glib::ControlFlow::Continue
            }));
        }
    }

    /// The folders pinned in the file browser, in the order they were pinned.
    pub(crate) fn places(&self) -> Vec<PathBuf> {
        self.places.borrow().clone()
    }

    /// The files opened or saved last that are still there, most recent
    /// first - for the file browser's Recent list.
    pub(crate) fn recent(&self) -> Vec<PathBuf> {
        self.recent.borrow().iter().filter(|p| p.is_file()).take(RECENT_SHOWN).cloned().collect()
    }

    /// Puts `path` at the top of the recent files (or takes it out, for
    /// `!keep`), writes the list to disk and shows it in the file browser.
    pub(crate) fn note_recent(&self, path: &Path, keep: bool) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        remember(&mut self.recent.borrow_mut(), &path, keep);
        self.persist_settings();
        self.refresh_browser();
    }

    fn refresh_browser(&self) {
        let refresh = self.browser_refresh.borrow().clone();
        if let Some(refresh) = refresh {
            refresh();
        }
    }

    /// Pins `folder` in the file browser or takes it out again. Written to
    /// disk right away: a pinned folder should survive even a crash.
    pub(crate) fn set_place(&self, folder: &Path, pinned: bool) {
        {
            let mut places = self.places.borrow_mut();
            places.retain(|p| p != folder);
            if pinned {
                places.push(folder.to_path_buf());
            }
        }
        self.persist_settings();
    }

    /// Writes a new note to `path`: one blank page in the ruling new pages
    /// get. Opened from the file browser, saving then writes straight to it.
    pub(crate) fn create_note(&self, path: &Path) -> anyhow::Result<()> {
        let mut model = Document::new();
        model.insert_blank_page(0, A4.0, A4.1, Color::WHITE, self.canvas.blank_pattern(), self.canvas.pattern_spacing());
        storage::save(&model, path).map(drop)
    }

    /// Tells the user something went wrong, in a dialog.
    pub(crate) fn report_error(&self, message: &str) {
        show_error(&self.window, message);
    }

    /// The file or folder `from` was renamed to `to`: tabs saved in it (or
    /// under it) save to the new place, a tab named after its file takes
    /// the new name, and pinned folders follow.
    pub(crate) fn path_moved(&self, from: &Path, to: &Path) {
        for tab in self.tabs.borrow_mut().iter_mut() {
            if let Some(new) = tab.opened_from.as_deref().and_then(|p| moved_path(p, from, to)) {
                tab.opened_from = Some(new);
            }
            let Some(new) = tab.save_path.as_deref().and_then(|p| moved_path(p, from, to)) else {
                continue;
            };
            if tab.save_path.as_deref().is_some_and(|old| tab.label == file_label(old)) {
                tab.label = file_label(&new);
            }
            tab.save_path = Some(new);
        }
        let changed = {
            let mut places = self.places.borrow_mut();
            let mut recent = self.recent.borrow_mut();
            let mut changed = false;
            for path in places.iter_mut().chain(recent.iter_mut()) {
                if let Some(new) = moved_path(path, from, to) {
                    *path = new;
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.persist_settings();
        }
        self.sync_title();
    }

    /// The file or folder `path` went to the trash: tabs saved in it forget
    /// their file - they stay open, and saving asks where to - and pinned
    /// folders in it are taken out of Places.
    pub(crate) fn path_trashed(&self, path: &Path) {
        for tab in self.tabs.borrow_mut().iter_mut() {
            if tab.save_path.as_deref().is_some_and(|p| p.starts_with(path)) {
                tab.save_path = None;
                // Now it is only here: closing it asks first.
                tab.saved_snapshot = None;
            }
            if tab.opened_from.as_deref().is_some_and(|p| p.starts_with(path)) {
                tab.opened_from = None;
            }
        }
        let before = self.places.borrow().len() + self.recent.borrow().len();
        self.places.borrow_mut().retain(|p| !p.starts_with(path));
        self.recent.borrow_mut().retain(|p| !p.starts_with(path));
        if self.places.borrow().len() + self.recent.borrow().len() != before {
            self.persist_settings();
        }
    }

    /// Whether the file browser lists hidden folders and files.
    pub(crate) fn show_hidden(&self) -> bool {
        self.show_hidden.get()
    }

    /// Shows or hides hidden folders and files in the file browser.
    pub(crate) fn set_show_hidden(&self, show: bool) {
        self.show_hidden.set(show);
        self.persist_settings();
        self.refresh_browser();
    }

    pub(crate) fn restore_tabs(&self) -> bool {
        self.restore_tabs.get()
    }

    /// Whether the tabs open at close come back at the next start.
    pub(crate) fn set_restore_tabs(&self, restore: bool) {
        self.restore_tabs.set(restore);
        self.persist_settings();
    }

    /// The open tabs that show a file, as kept for the next start. Tabs
    /// without one (never saved) are left out.
    fn current_session(&self) -> Session {
        let active = self.active_tab.get();
        let beside = self.beside_index();
        let mut session = Session { splits_made: self.splits_made.get(), ..Session::default() };
        let mut position = Vec::new();
        for (i, tab) in self.tabs.borrow().iter().enumerate() {
            let Some(path) = tab.save_path.clone().or_else(|| tab.opened_from.clone()) else {
                position.push(None);
                continue;
            };
            let (zoom, view) = if i == active {
                (self.canvas.kept_zoom(), self.canvas.view_position())
            } else if Some(i) == beside {
                (self.beside.canvas.kept_zoom(), self.beside.canvas.view_position())
            } else {
                (tab.zoom, tab.view)
            };
            position.push(Some(session.tabs.len()));
            session.tabs.push(SessionTab { path, label: tab.label.clone(), zoom: zoom.at, fit: zoom.fit, view: Some(view) });
        }
        session.active = position.get(active).copied().flatten().unwrap_or(0);
        for split in self.splits.borrow().iter() {
            let at = |id| self.index_of(id).and_then(|i| position[i]);
            if let (Some(left), Some(right)) = (at(split.left), at(split.right)) {
                session.splits.push(SessionSplit { left, right, edit_right: split.edit_right, name: split.name.clone() });
            }
        }
        session
    }

    /// Opens the tabs and split views of `session` (files that are gone
    /// are left out), the first in place of the blank tab a new window
    /// starts with.
    fn restore_session(&self, session: &Session) {
        let mut ids: Vec<Option<Uuid>> = Vec::new();
        for tab in &session.tabs {
            if !tab.path.is_file() {
                ids.push(None);
                continue;
            }
            if !self.active_tab_is_untouched() {
                self.new_tab();
            }
            self.load_path(&tab.path);
            let idx = self.active_tab.get();
            let loaded = self.tabs.borrow()[idx].save_path.is_some() || self.tabs.borrow()[idx].opened_from.is_some();
            if !loaded {
                ids.push(None);
                continue;
            }
            if self.tabs.borrow()[idx].label != tab.label {
                self.rename_tab(idx, &tab.label);
            }
            match tab.fit {
                Some(fit) => self.canvas.set_fit(fit),
                // Before 0.3.0, 100 % was this zoom; now it is the whole
                // page, which the document has been opened at.
                None if tab.zoom == 1.0 => {}
                None if tab.zoom.is_finite() && tab.zoom > 0.0 => self.canvas.set_zoom(tab.zoom),
                None => {}
            }
            if let Some(view) = tab.view.filter(|v| v.y.is_finite() && v.x.is_finite()) {
                self.canvas.set_view_position(view);
            }
            ids.push(Some(self.tab_id(idx)));
        }
        let id = |i: usize| ids.get(i).copied().flatten();
        for split in &session.splits {
            let (Some(left), Some(right)) = (id(split.left), id(split.right)) else {
                continue;
            };
            if left == right || self.split_of(left).is_some() || self.split_of(right).is_some() {
                continue;
            }
            let (Some(l), Some(r)) = (self.index_of(left), self.index_of(right)) else {
                continue;
            };
            self.switch_to_tab(l);
            self.show_beside(r);
            self.change_split(left, |s| s.name = split.name.clone());
            if split.edit_right {
                self.edit_other_side(self.active_tab.get());
            }
        }
        self.splits_made.set(self.splits_made.get().max(session.splits_made));
        if let Some(idx) = id(session.active).and_then(|id| self.index_of(id)) {
            self.switch_to_tab(idx);
        }
        self.rebuild_tab_bar();
    }

    /// Lets the file browser know how to list its folder again.
    pub(crate) fn set_browser_refresh(&self, refresh: Action) {
        *self.browser_refresh.borrow_mut() = Some(refresh);
    }

    /// Opens the sidebar on its Settings tab.
    fn toggle_presenting(&self) {
        let presenter = self.presenter.borrow().clone();
        if let Some(toggle) = presenter {
            toggle();
        }
    }

    fn show_settings(&self) {
        let opener = self.settings_opener.borrow().clone();
        if let Some(open) = opener {
            open();
        }
    }

    /// Inserts all pages of the PDF at `path` into the current document,
    /// above or below the page in view, and scrolls to the first of them.
    pub(crate) fn insert_pdf(&self, path: &Path, rel: Relative) {
        let inserted = std::fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| self.canvas.insert_pdf(file_label(path), bytes, rel));
        match inserted {
            Ok(first) => {
                // The scroll range only grows with the next layout pass, so
                // jumping right now could stop short of the new pages.
                let canvas = self.canvas.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(60), move || {
                    canvas.scroll_to_page(first);
                });
            }
            Err(err) => show_error(&self.window, &format!("Could not insert {}: {err:#}", path.display())),
        }
    }

    /// Gives tab `idx` a name of the user's choosing. Only the tab is
    /// renamed (and with it the file name suggested when saving) - a file
    /// already on disk keeps its name.
    fn rename_tab(&self, idx: usize, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        match self.tabs.borrow_mut().get_mut(idx) {
            Some(tab) => tab.label = name.to_string(),
            None => return,
        }
        self.sync_title();
    }

    /// Pops up a text field under tab `idx`'s chip to rename it: Enter
    /// applies, Escape or a click elsewhere leaves the name as it was.
    fn rename_tab_popover(&self, anchor: &gtk::Box, idx: usize) {
        let Some(label) = self.tabs.borrow().get(idx).map(|t| t.label.clone()) else {
            return;
        };
        self.name_popover(anchor, &label, move |ui, name| ui.rename_tab(idx, name));
    }

    /// A field under `anchor` to type a new name in, `current` to start
    /// with; Enter hands it to `apply`.
    fn name_popover(&self, anchor: &gtk::Box, current: &str, apply: impl Fn(&WindowUi, &str) + 'static) {
        let apply = Rc::new(apply);
        let entry = gtk::Entry::builder().text(current).width_chars(26).build();
        entry.add_css_class("rl-entry");
        entry.update_property(&[gtk::accessible::Property::Label("Tab name")]);
        let popover = gtk::Popover::builder().child(&entry).autohide(true).has_arrow(false).build();
        popover.add_css_class("rl-menu");
        popover.set_parent(anchor);
        popover.connect_closed(|p| p.unparent());
        {
            let ui = self.clone();
            let popover = popover.clone();
            entry.connect_activate(move |entry| {
                let name = entry.text().to_string();
                popover.popdown();
                // Renaming rebuilds the tab strip, this popover's anchor
                // included - so only once the popover is gone.
                let (ui, apply) = (ui.clone(), apply.clone());
                glib::idle_add_local_once(move || apply(&ui, &name));
            });
        }
        popover.popup();
        entry.grab_focus();
    }

    /// Writes the current settings to disk.
    fn persist_settings(&self) {
        if let Err(err) = settings::save(&self.current_settings()) {
            eprintln!("failed to save settings: {err:#}");
        }
    }

    /// Snapshot of everything that is kept across restarts.
    fn current_settings(&self) -> AppSettings {
        let grid = self.canvas.snap_grid();
        let (ink_palette, marker_palette) = self.palettes.borrow().saved();
        let fill = FillRecord::from(self.canvas.shape_fill());
        AppSettings {
            ink_palette,
            marker_palette,
            dark_mode: adw::StyleManager::default().is_dark(),
            autosave_minutes: self.autosave_minutes.get(),
            select_touching: self.canvas.select_touching(),
            snap_enabled: grid.enabled,
            snap_size: grid.size,
            snap_offset: grid.offset,
            straighten_lines: self.canvas.straighten(),
            hold_shapes: self.canvas.hold_shapes(),
            pressure_enabled: self.canvas.pressure_enabled(),
            grow_pages: self.canvas.grow_pages(),
            touch_draws: self.canvas.touch_draws(),
            show_grid: self.canvas.show_grid(),
            night_pages: self.canvas.night(),
            shape_regular: self.canvas.shape_regular(),
            shortcuts: self.keymap.borrow().changes().clone(),
            places: self.places.borrow().clone(),
            recent: self.recent.borrow().clone(),
            show_hidden: self.show_hidden.get(),
            restore_tabs: self.restore_tabs.get(),
            beside_share: self.beside.share.get(),
            match_scroll: self.beside.match_scroll.is_active(),
            match_zoom: self.beside.match_zoom.is_active(),
            status_folded: self.status_folded.get(),
            pen_color: self.canvas.pen_color(),
            pen_width: self.canvas.pen_width(),
            pen_dash: self.canvas.pen_dash(),
            marker_color: self.canvas.marker_color(),
            marker_width: self.canvas.marker_width(),
            shape_kind: self.canvas.shape_kind(),
            shape_color: self.canvas.shape_color(),
            shape_width: self.canvas.shape_width(),
            shape_fill: fill.fill,
            shape_fill_opacity: fill.fill_opacity,
            shape_fill_color: fill.fill_color,
            shape_dash: self.canvas.shape_dash(),
            eraser_width: self.canvas.eraser_width(),
            eraser_partial: self.canvas.eraser_partial(),
            text_size: self.canvas.text_size(),
            text_color: self.canvas.text_color(),
            text_font: self.canvas.text_font(),
            blank_pattern: self.canvas.blank_pattern(),
            blank_pattern_spacing: self.canvas.pattern_spacing(),
        }
    }

    /// Creates a fresh blank tab, stashes the previously active tab's live canvas
    /// state, and makes the new tab active.
    fn new_tab(&self) {
        let idx = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.push(Tab::blank(self.canvas.blank_pattern(), self.canvas.pattern_spacing()));
            tabs.len() - 1
        };
        self.switch_to_tab(idx);
        // A new document starts at its top, wherever the last one was scrolled to.
        self.canvas.root.vadjustment().set_value(0.0);
    }

    /// Opens `path` as chosen from the embedded file browser - no replace/new-tab
    /// prompt, unlike the header Open button. Unless `force_new_tab` (the
    /// browser's right-click "open in new tab"): if `path` is already open in
    /// a tab (saved there, or the PDF it was opened from), switches to it
    /// instead of duplicating it;
    /// else if the active tab is still the untouched initial blank page, that
    /// tab is replaced rather than leaving it around unused; else opens a
    /// fresh tab. An `.inkpdf` open already is never opened twice: the two
    /// would overwrite each other's changes.
    pub(crate) fn open_from_browser(&self, path: &Path, force_new_tab: bool) {
        if (!force_new_tab || is_inkpdf(path))
            && let Some(idx) = self.tab_index_for_path(path)
        {
            self.switch_to_tab(idx);
            return;
        }
        let Some((open, seen)) = self.read_path(path) else {
            return;
        };
        if force_new_tab || !self.active_tab_is_untouched() {
            self.new_tab();
        }
        self.show_opened(open, seen, path);
    }

    /// Opens `path` in place of the active tab's document - or goes to the
    /// tab it is open in already.
    fn open_instead(&self, path: &Path) {
        match self.tab_index_for_path(path).filter(|&idx| idx != self.active_tab.get()) {
            Some(idx) => self.switch_to_tab(idx),
            None => self.load_path(path),
        }
    }

    /// Index of the tab that saves to `path` or was opened from it
    /// (symlink/relative-path safe via canonicalization), if any.
    fn tab_index_for_path(&self, path: &Path) -> Option<usize> {
        let target = std::fs::canonicalize(path).ok()?;
        let is_target = |p: &Option<PathBuf>| p.as_deref().and_then(|p| std::fs::canonicalize(p).ok()).as_ref() == Some(&target);
        self.tabs.borrow().iter().position(|t| is_target(&t.save_path) || is_target(&t.opened_from))
    }

    /// Whether the active tab is still exactly the pristine blank page it
    /// started as: never saved/loaded from a file, and unedited.
    fn active_tab_is_untouched(&self) -> bool {
        self.beside.tab.get().is_none()
            && self.save_path().is_none()
            && self.canvas.document().is_some_and(|d| d.source.is_none())
            && !self.is_dirty()
    }

    /// Switches the canvas to a different tab, stashing the current tab's live
    /// state (document, pdf handle, zoom) back into its slot first.
    fn switch_to_tab(&self, new_idx: usize) {
        // The reading half of a split view is shown with the split view.
        let new_idx = self.shown_as(new_idx);
        let old_idx = self.active_tab.get();
        if new_idx == old_idx {
            self.sync_beside();
            return;
        }
        self.beside.link.pause(&self.canvas, &self.beside.canvas);
        // A document can't be in both halves at once.
        if self.beside_index() == Some(new_idx) {
            self.put_back_beside();
        }

        let view = self.canvas.view_position();
        if let Some((open, caches)) = self.canvas.take_open_document() {
            let zoom = self.canvas.kept_zoom();
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[old_idx];
            tab.view = view;
            tab.model = open.model;
            tab.pdf = open.pdf;
            tab.zoom = zoom;
            tab.caches = Some(caches);
            tab.hidden_at = Some(Instant::now());
            self.idle_tab_later(tab.autosave_id);
        }

        let (open, zoom, caches) = self.tabs.borrow_mut()[new_idx].take_for_canvas();
        let view = self.tabs.borrow()[new_idx].view;
        self.active_tab.set(new_idx);
        self.canvas.set_open_document_with_caches(open, zoom, caches);
        self.canvas.set_view_position(view);
        // The tab keeps its label: an opened PDF has no save path, but is
        // still named after its file.
        self.sync_title();
        self.sync_beside();
        self.look_at_file();
    }

    /// The tab shown in the split view's reading half, if one is.
    fn beside_index(&self) -> Option<usize> {
        self.index_of(self.beside.tab.get()?)
    }

    fn tab_id(&self, idx: usize) -> Uuid {
        self.tabs.borrow()[idx].autosave_id
    }

    fn index_of(&self, id: Uuid) -> Option<usize> {
        self.tabs.borrow().iter().position(|t| t.autosave_id == id)
    }

    /// The split view the tab `id` is part of, if any.
    fn split_of(&self, id: Uuid) -> Option<Split> {
        self.splits.borrow().iter().find(|split| split.has(id)).cloned()
    }

    /// Changes the split view the tab `id` is part of, if any.
    fn change_split(&self, id: Uuid, change: impl FnOnce(&mut Split)) {
        if let Some(split) = self.splits.borrow_mut().iter_mut().find(|split| split.has(id)) {
            change(split);
        }
    }

    /// The tab that stands for tab `idx`: the worked-on half of its split
    /// view, or itself.
    fn shown_as(&self, idx: usize) -> usize {
        match self.split_of(self.tab_id(idx)) {
            Some(split) => self.index_of(split.worked()).unwrap_or(idx),
            None => idx,
        }
    }

    /// Takes the tab `id` out of its split view; the other half becomes a
    /// tab of its own again.
    fn unsplit(&self, id: Uuid) {
        self.splits.borrow_mut().retain(|split| !split.has(id));
    }

    /// Brings the reading half in line with the active tab: shows the other
    /// half of its split view, on its side, or hides the reading half if
    /// it has none.
    fn sync_beside(&self) {
        let active = self.tab_id(self.active_tab.get());
        let split = self.split_of(active).filter(|split| split.worked() == active);
        let wanted = split.as_ref().map(Split::read);
        if self.beside.tab.get() != wanted {
            self.beside.link.pause(&self.canvas, &self.beside.canvas);
            self.put_back_beside();
            if let Some(idx) = wanted.and_then(|id| self.index_of(id)) {
                let (open, zoom, caches) = self.tabs.borrow_mut()[idx].take_for_canvas();
                let view = self.tabs.borrow()[idx].view;
                self.beside.canvas.set_open_document_with_caches(open, zoom, caches);
                self.beside.canvas.set_view_position(view);
                self.beside.tab.set(wanted);
                if self.beside.match_zoom.is_active() {
                    self.beside.canvas.set_zoom(self.canvas.zoom());
                }
            }
        }
        self.beside.set_flipped(split.as_ref().is_some_and(|split| split.edit_right));
        let shown = self.beside.tab.get().is_some();
        if shown != self.beside.pane.is_visible() {
            self.beside.pane.set_visible(shown);
            self.beside.main_head.set_visible(shown);
            // The page and zoom chips are folded away while split, to keep
            // the halves clear; after, the main one is as it was.
            (self.fold_status)(shown || self.status_folded.get());
            (self.beside.fold_status)(true);
            if shown {
                self.beside.place();
                // And once laid out with both halves, in case that changed the room.
                let beside = self.beside.clone();
                glib::idle_add_local_once(move || beside.place());
            }
        }
        self.rebuild_tab_bar();
    }

    /// Puts tab `idx` beside the active one, in a split view that takes the
    /// place of the active tab in the top bar. A split view the active tab
    /// or tab `idx` was in is undone first.
    fn show_beside(&self, idx: usize) {
        let active = self.active_tab.get();
        if idx == active || idx >= self.tabs.borrow().len() {
            return;
        }
        let (left, right) = (self.tab_id(active), self.tab_id(idx));
        self.put_back_beside();
        self.unsplit(left);
        self.unsplit(right);
        // Side by side in the list, so the split view's tab stays put
        // whichever half is worked on.
        {
            let mut tabs = self.tabs.borrow_mut();
            let from = tabs.iter().position(|t| t.autosave_id == right).unwrap_or(idx);
            let tab = tabs.remove(from);
            let to = tabs.iter().position(|t| t.autosave_id == left).map_or(tabs.len(), |i| i + 1);
            tabs.insert(to, tab);
        }
        if let Some(active) = self.index_of(left) {
            self.active_tab.set(active);
        }
        let number = self.splits_made.get() + 1;
        self.splits_made.set(number);
        self.splits.borrow_mut().push(Split { left, right, edit_right: false, name: format!("Split View {number}") });
        self.sync_beside();
    }

    /// Opens `path` beside the document being worked on, in a split view
    /// (from the tab it is already open in, for a file open in one).
    pub(crate) fn open_beside(&self, path: &Path) {
        let back = self.tab_id(self.active_tab.get());
        let opened = match self.tab_index_for_path(path) {
            Some(idx) => self.tab_id(idx),
            None => {
                let Some((open, seen)) = self.read_path(path) else {
                    return;
                };
                self.new_tab();
                self.show_opened(open, seen, path);
                self.tab_id(self.active_tab.get())
            }
        };
        if let Some(idx) = self.index_of(back) {
            self.switch_to_tab(idx);
        }
        if let Some(idx) = self.index_of(opened) {
            self.show_beside(idx);
        }
    }

    /// Hands the document shown beside back to its tab.
    fn put_back_beside(&self) {
        let Some(id) = self.beside.tab.take() else {
            return;
        };
        let view = self.beside.canvas.view_position();
        let Some((open, caches)) = self.beside.canvas.take_open_document() else {
            return;
        };
        let zoom = self.beside.canvas.kept_zoom();
        if let Some(tab) = self.tabs.borrow_mut().iter_mut().find(|t| t.autosave_id == id) {
            tab.view = view;
            // Only read in there: the tab's document is as it was.
            tab.pdf = open.pdf;
            tab.zoom = zoom;
            tab.caches = Some(caches);
            tab.hidden_at = Some(Instant::now());
        }
        self.idle_tab_later(id);
    }

    /// Undoes the split view of tab `idx`: both documents stay open, each
    /// in a tab of its own.
    fn close_split(&self, idx: usize) {
        self.unsplit(self.tab_id(idx));
        self.sync_beside();
    }

    /// Swaps the halves of the split view tab `idx` stands for: the two
    /// documents change places, and the one now on the worked-on side is
    /// worked on.
    fn swap_sides(&self, idx: usize) {
        let id = self.tab_id(idx);
        self.change_split(id, |split| std::mem::swap(&mut split.left, &mut split.right));
        self.follow_split(id);
    }

    /// Works on the other document of the split view tab `idx` stands for,
    /// where it is: the halves' roles change, not their places.
    fn edit_other_side(&self, idx: usize) {
        let id = self.tab_id(idx);
        self.change_split(id, |split| split.edit_right = !split.edit_right);
        self.follow_split(id);
    }

    /// Brings the canvases in line with the split view of tab `id` after
    /// which of its documents is worked on changed.
    fn follow_split(&self, id: Uuid) {
        let Some(split) = self.split_of(id) else {
            return;
        };
        let active = self.tab_id(self.active_tab.get());
        if !split.has(active) {
            self.rebuild_tab_bar();
            return;
        }
        self.beside.link.pause(&self.canvas, &self.beside.canvas);
        self.put_back_beside();
        match self.index_of(split.worked()) {
            Some(idx) if split.worked() != active => self.switch_to_tab(idx),
            _ => self.sync_beside(),
        }
    }

    /// Asks for a new name for the split view tab `idx` stands for.
    fn rename_split_popover(&self, anchor: &gtk::Box, idx: usize) {
        let id = self.tab_id(idx);
        let Some(split) = self.split_of(id) else {
            return;
        };
        self.name_popover(anchor, &split.name, move |ui, name| {
            let name = name.trim();
            if !name.is_empty() {
                ui.change_split(id, |split| split.name = name.to_string());
            }
            ui.rebuild_tab_bar();
        });
    }

    /// Stops the PDF workers of the tab `id` names and lets go of its caches
    /// once it has stayed in the background for `TAB_IDLE`.
    fn idle_tab_later(&self, id: Uuid) {
        let ui = self.clone();
        glib::timeout_add_local_once(TAB_IDLE + Duration::from_secs(1), move || {
            let active = ui.active_tab.get();
            let mut tabs = ui.tabs.borrow_mut();
            if let Some((_, tab)) = tabs.iter_mut().enumerate().find(|(i, t)| *i != active && t.autosave_id == id)
                && tab.hidden_at.is_some_and(|since| since.elapsed() >= TAB_IDLE)
            {
                tab.pdf = None;
                // Its undo history stays.
                tab.caches = tab.caches.take().map(Caches::history_only);
                drop(tabs);
                crate::ui::canvas::release_freed_memory();
            }
        });
    }

    /// Closes a tab - for a split view, both of its documents - asking
    /// first whether to save what isn't yet. No-op for the
    /// only remaining tab.
    fn close_tab(&self, idx: usize) {
        let id = self.tab_id(idx);
        // The reading half first, so that it isn't brought into the canvas
        // when the other one goes.
        let ids: Vec<Uuid> = match self.split_of(id) {
            Some(split) => vec![split.read(), split.worked()],
            None => vec![id],
        };
        if ids.len() == 1 && self.tabs.borrow().len() <= 1 {
            return;
        }
        let closing = ids.clone();
        self.once_saved(&ids, Rc::new(move |ui| ui.close_tabs_now(&closing)));
    }

    /// Closes the tab shown; if it is the only one, a blank one takes its
    /// place.
    fn close_active_tab(&self) {
        let idx = self.active_tab.get();
        if self.tabs.borrow().len() > 1 {
            self.close_tab(idx);
        } else if !self.active_tab_is_untouched() {
            let ids = [self.tab_id(idx)];
            self.once_saved(&ids, Rc::new(move |ui| ui.close_tabs_now(&ids)));
        }
    }

    /// Closes the tabs `ids` names, without asking; a blank tab is opened
    /// should none be left.
    fn close_tabs_now(&self, ids: &[Uuid]) {
        if self.tabs.borrow().len() <= ids.len() {
            self.tabs.borrow_mut().push(Tab::blank(self.canvas.blank_pattern(), self.canvas.pattern_spacing()));
        }
        for &id in ids {
            if let Some(idx) = self.index_of(id) {
                self.close_tab_now(idx);
            }
        }
    }

    fn close_tab_now(&self, idx: usize) {
        let id = self.tab_id(idx);
        if self.split_of(id).is_some() {
            self.unsplit(id);
            self.sync_beside();
        }
        let active = self.active_tab.get();
        autosave::remove(&autosave_dir(), id);
        self.tabs.borrow_mut().remove(idx);
        let count = self.tabs.borrow().len();

        if active == idx {
            let new_active = idx.min(count - 1);
            self.active_tab.set(new_active);
            // The reading half of a split view is shown with the split view.
            let shown = self.shown_as(new_active);
            if self.beside_index() == Some(shown) {
                self.put_back_beside();
            }
            self.active_tab.set(shown);
            let (open, zoom, caches) = self.tabs.borrow_mut()[shown].take_for_canvas();
            let view = self.tabs.borrow()[shown].view;
            self.canvas.set_open_document_with_caches(open, zoom, caches);
            self.canvas.set_view_position(view);
            self.sync_title();
            self.sync_beside();
        } else {
            if active > idx {
                self.active_tab.set(active - 1);
            }
            self.rebuild_tab_bar();
        }
    }

    /// Rebuilds the tab strip in the top bar from the current tab list: one
    /// text tab per document - one for both documents of a split view -
    /// (underlined when active, with a dot while it has unsaved changes and
    /// a close button that shows on hover), then the new-tab button.
    /// Right-clicking a tab offers to rename or close it.
    fn rebuild_tab_bar(&self) {
        while let Some(child) = self.tab_bar.first_child() {
            self.tab_bar.remove(&child);
        }
        *self.active_dot.borrow_mut() = None;

        let count = self.tabs.borrow().len();
        let active = self.active_tab.get();
        if let Some(i) = self.beside_index() {
            self.beside.title.set_text(&self.tabs.borrow()[i].label);
            self.beside.main_title.set_text(&self.tabs.borrow()[active].label);
        }
        for i in 0..count {
            // A split view has one tab, where the first of its documents is.
            let split = self.split_of(self.tab_id(i));
            let other = split.as_ref().and_then(|split| {
                let id = self.tab_id(i);
                self.index_of(if split.left == id { split.right } else { split.left })
            });
            if other.is_some_and(|o| o < i) {
                continue;
            }
            let (label, path) = {
                let tabs = self.tabs.borrow();
                let name = |i: usize| tabs[i].save_path.clone().or_else(|| tabs[i].opened_from.clone());
                match (&split, other) {
                    (Some(split), Some(o)) => (
                        split.name.clone(),
                        Some(
                            [i, o]
                                .map(|i| name(i).map_or_else(|| tabs[i].label.clone(), |p| p.display().to_string()))
                                .join("\n"),
                        ),
                    ),
                    _ => (tabs[i].label.clone(), tabs[i].save_path.as_ref().map(|p| p.display().to_string())),
                }
            };
            let read_half = other;

            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("rl-dot");
            dot.set_valign(gtk::Align::Center);
            dot.set_visible(self.tab_has_changes(i) || read_half.is_some_and(|r| self.tab_has_changes(r)));
            dot.set_tooltip_text(Some("Unsaved changes"));

            // Tabs are all equally wide (see `TabStripLayout`); a name that
            // doesn't fit is shortened in the middle.
            let name = gtk::Label::new(Some(&label));
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_xalign(0.0);
            name.set_hexpand(true);
            let face = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            face.append(&dot);
            if read_half.is_some() {
                let icon = gtk::Image::from_icon_name("view-dual-symbolic");
                icon.set_tooltip_text(Some("Split view"));
                face.append(&icon);
            }
            face.append(&name);

            let tip = path.unwrap_or_else(|| label.clone());
            let select = gtk::Button::builder().child(&face).tooltip_text(&tip).focus_on_click(false).build();
            select.add_css_class("rl-btn");
            select.add_css_class("rl-tab-label");
            select.set_hexpand(true);
            {
                let ui = self.clone();
                select.connect_clicked(move |_| ui.switch_to_tab(i));
            }

            // The tab's face, with a rounded flare on either side where the
            // active one meets the bar's bottom edge.
            let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            body.add_css_class("rl-tab-body");
            body.set_hexpand(true);
            body.append(&select);
            let chip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            chip.add_css_class("rl-tab");
            chip.append(&flare("rl-flare-bl"));
            chip.append(&body);
            chip.append(&flare("rl-flare-br"));
            if i == active || read_half == Some(active) {
                chip.add_css_class("on");
                *self.active_dot.borrow_mut() = Some(dot);
            }
            // The last remaining tab can't be closed, so it has no button.
            if count > 1 {
                let close = icon_button("window-close-symbolic", "Close tab");
                close.add_css_class("rl-tab-close");
                close.set_valign(gtk::Align::Center);
                let ui = self.clone();
                close.connect_clicked(move |_| ui.close_tab(i));
                body.append(&close);
            }
            {
                let ui = self.clone();
                let anchor = chip.downgrade();
                add_secondary_click(&chip, move || {
                    let Some(anchor) = anchor.upgrade() else {
                        return;
                    };
                    let close = {
                        let ui = ui.clone();
                        move || ui.close_tab(i)
                    };
                    let closable = ui.tabs.borrow().len() > 1;
                    let items: Vec<MenuItem> = if read_half.is_some() {
                        let (ui2, ui3) = (ui.clone(), ui.clone());
                        let rename = {
                            let ui = ui.clone();
                            let anchor = anchor.clone();
                            move || ui.rename_split_popover(&anchor, i)
                        };
                        vec![
                            ("Rename…", true, Box::new(rename)),
                            ("Swap sides", true, Box::new(move || ui2.swap_sides(i))),
                            ("Close split view", true, Box::new(move || ui3.close_split(i))),
                            ("Close both", true, Box::new(close)),
                        ]
                    } else {
                        let rename = {
                            let ui = ui.clone();
                            let anchor = anchor.clone();
                            move || ui.rename_tab_popover(&anchor, i)
                        };
                        let ui2 = ui.clone();
                        vec![
                            ("Rename…", true, Box::new(rename)),
                            ("Show beside", i != ui.active_tab.get(), Box::new(move || ui2.show_beside(i))),
                            ("Close tab", closable, Box::new(close)),
                        ]
                    };
                    show_menu(&anchor, items);
                });
            }
            self.tab_bar.append(&chip);
        }

        let new_tab = icon_button("list-add-symbolic", "New tab (Ctrl+T)");
        new_tab.add_css_class("rl-quiet");
        new_tab.set_valign(gtk::Align::Center);
        {
            let ui = self.clone();
            new_tab.connect_clicked(move |_| ui.new_tab());
        }
        self.tab_bar.append(&new_tab);
    }

    /// One autosave tick: snapshots every tab with unsaved changes to the
    /// autosave dir (in a background thread - documents can embed large PDFs),
    /// and drops the autosave of any tab that has been saved meanwhile.
    fn autosave_all(&self) {
        if self.autosave_busy.swap(true, Ordering::SeqCst) {
            return; // previous write still running; try again next tick
        }
        let dir = autosave_dir();
        let active = self.active_tab.get();
        let live = self.canvas.document();

        let mut jobs: Vec<(Uuid, Document, AutosaveMeta)> = Vec::new();
        {
            let mut tabs = self.tabs.borrow_mut();
            for (i, tab) in tabs.iter_mut().enumerate() {
                let model = if i == active { live.clone() } else { Some(tab.model.clone()) };
                let Some(model) = model else { continue };

                if tab.clean() == Some(&model) {
                    // Saved state on disk is current - a leftover autosave
                    // would only produce a bogus recovery prompt.
                    if tab.autosaved_snapshot.take().is_some() {
                        autosave::remove(&dir, tab.autosave_id);
                    }
                    continue;
                }
                if tab.autosaved_snapshot.as_ref() == Some(&model) {
                    continue; // unchanged since the last autosave
                }
                tab.autosaved_snapshot = Some(model.clone());
                let meta = AutosaveMeta {
                    original_path: tab.save_path.clone(),
                    label: tab.label.clone(),
                    seen: tab.seen,
                };
                jobs.push((tab.autosave_id, model, meta));
            }
        }

        if jobs.is_empty() {
            self.autosave_busy.store(false, Ordering::SeqCst);
            return;
        }
        let busy = self.autosave_busy.clone();
        std::thread::spawn(move || {
            for (id, doc, meta) in jobs {
                if let Err(err) = autosave::write(&dir, id, &doc, &meta) {
                    eprintln!("autosave failed: {err:#}");
                }
            }
            busy.store(false, Ordering::SeqCst);
        });
    }

    /// Deletes every tab's autosave file - the user is closing deliberately
    /// (unsaved changes were already confirmed away), so nothing to recover.
    fn remove_all_autosaves(&self) {
        let dir = autosave_dir();
        for tab in self.tabs.borrow().iter() {
            autosave::remove(&dir, tab.autosave_id);
        }
    }

    /// Reopens one crash autosave: loads the snapshot file, then points the
    /// tab back at the document's real path (plain save goes there, not to
    /// the autosave file) and marks it unsaved. The tab adopts the autosave's
    /// id, so later autosave ticks overwrite the same file and a clean close
    /// removes it.
    fn recover_autosave(&self, rec: &autosave::Recovered) {
        let open = match OpenDocument::from_inkpdf_path(&rec.file) {
            Ok((open, _)) => open,
            Err(err) => {
                show_error(
                    &self.window,
                    &format!("Could not restore {}: {err:#}", rec.file.display()),
                );
                return;
            }
        };
        // The file as it was last saved may be open from the last session:
        // that is the tab this belongs in.
        let there = rec.meta.original_path.as_deref().and_then(|p| self.tab_index_for_path(p));
        match there.filter(|&idx| !self.tab_has_changes(idx)) {
            Some(idx) => self.switch_to_tab(idx),
            None if self.active_tab_is_untouched() => {}
            None => self.new_tab(),
        }
        let model = open.model.clone();
        self.canvas.set_open_document(open);
        self.with_active_tab(|t| {
            t.save_path = rec.meta.original_path.clone();
            t.saved_snapshot = None; // recovered = unsaved by definition
            t.seen = rec.meta.seen;
            t.pending = None;
            t.autosave_id = rec.id;
            t.autosaved_snapshot = Some(model.clone());
        });
        self.show_title(rec.meta.original_path.as_deref());
        // A document that never had a file is known by its tab's name alone.
        if rec.meta.original_path.is_none() && !rec.meta.label.trim().is_empty() {
            self.with_active_tab(|t| t.label = rec.meta.label.clone());
            self.sync_title();
        }
    }
}

/// Builds and presents the main window, its sidebar closed.
pub fn build(app: &adw::Application) -> WindowUi {
    style::install();

    // Persisted tool defaults and the theme go onto the canvas before any
    // control is built, so every control starts out showing the real value.
    let saved = settings::load();
    set_dark(saved.dark_mode);

    let canvas = Canvas::new();
    canvas.set_pen_color(saved.pen_color);
    canvas.set_pen_width(saved.pen_width);
    canvas.set_pen_dash(saved.pen_dash);
    canvas.set_marker_color(saved.marker_color);
    canvas.set_marker_width(saved.marker_width);
    canvas.set_shape_kind(saved.shape_kind);
    canvas.set_shape_color(saved.shape_color);
    canvas.set_shape_width(saved.shape_width);
    canvas.set_shape_fill(saved.fill());
    canvas.set_shape_dash(saved.shape_dash);
    canvas.set_eraser_width(saved.eraser_width);
    canvas.set_eraser_partial(saved.eraser_partial);
    canvas.set_text_size(saved.text_size);
    canvas.set_text_color(saved.text_color);
    canvas.set_text_font(saved.text_font);
    canvas.set_blank_pattern(saved.blank_pattern);
    canvas.set_pattern_spacing(saved.blank_pattern_spacing);
    canvas.set_select_touching(saved.select_touching);
    canvas.set_snap_grid(SnapGrid { enabled: saved.snap_enabled, size: saved.snap_size, offset: saved.snap_offset });
    canvas.set_straighten(saved.straighten_lines);
    canvas.set_hold_shapes(saved.hold_shapes);
    canvas.set_pressure_enabled(saved.pressure_enabled);
    canvas.set_grow_pages(saved.grow_pages);
    canvas.set_touch_draws(saved.touch_draws);
    canvas.set_show_grid(saved.show_grid);
    canvas.set_shape_regular(saved.shape_regular);

    // --- the canvas with its floating controls: tool rail and options card on
    // the left, page/zoom chip in the bottom right corner
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&canvas.root));
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    let palettes = tools::Palettes::new(saved.ink_palette, saved.marker_palette);
    let tool_ui = tools::build(&canvas, &overlay, &palettes);
    let (pick_tool, picked_tool) = (tool_ui.pick.clone(), tool_ui.picked.clone());
    let status = build_status_chip(&canvas);
    overlay.add_overlay(&status.widget);
    let search_bar = build_search_bar(&canvas);
    overlay.add_overlay(&search_bar.widget);
    picked_text::build(&canvas, &overlay);

    // --- top bar: sidebar toggle, tabs, menu. Wrapped in a WindowHandle so the
    // window can be dragged by any empty part of it.
    // Over the tool rail's column, and sized like the sidebar's section
    // buttons beside it and in the middle of the bar's height like their
    // icons (see the CSS), so they line up.
    let toggle_icon = gtk::Image::from_icon_name("inkpdf-sidebar-symbolic");
    toggle_icon.set_pixel_size(20);
    let sidebar_toggle = gtk::ToggleButton::builder()
        .child(&toggle_icon)
        .tooltip_text("Sidebar: files, pages, settings")
        .focus_on_click(false)
        .valign(gtk::Align::Center)
        .margin_start(TOGGLE_LEFT + 2)
        .build();
    sidebar_toggle.add_css_class("rl-btn");
    sidebar_toggle.add_css_class("rl-quiet");
    sidebar_toggle.add_css_class("rl-sidebar-toggle");
    sidebar_toggle.update_property(&[gtk::accessible::Property::Label("Sidebar")]);

    // The tabs sit on the bar's bottom edge, so the active one runs
    // straight into the canvas below it.
    let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    tab_bar.set_valign(gtk::Align::End);
    tab_bar.set_layout_manager(Some(TabStripLayout::default()));
    // External = scrollable without a visible bar: with many tabs the strip
    // scrolls instead of pushing the menu out of the window.
    let tab_scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::External)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .child(&tab_bar)
        .build();

    let menu = build_main_menu();

    // Two parts: over the sidebar (as wide as it while it is open), and
    // over the canvas - the tabs belong to the canvas, so they start there.
    let topbar_side = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    topbar_side.add_css_class("rl-topbar-side");
    // As wide as the sidebar while it is open (see `fit` below), however
    // much room the section buttons in it would take.
    topbar_side.set_hexpand(false);
    topbar_side.append(&gtk::WindowControls::new(gtk::PackType::Start));
    topbar_side.append(&sidebar_toggle);
    // The sidebar's section buttons float over it, centred on the sidebar
    // whatever is at its start.
    let topbar_over_side = gtk::Overlay::builder().child(&topbar_side).build();
    let topbar_main = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    topbar_main.add_css_class("rl-topbar-main");
    topbar_main.set_hexpand(true);
    topbar_main.append(&tab_scroller);
    topbar_main.append(&menu);
    topbar_main.append(&gtk::WindowControls::new(gtk::PackType::End));
    menu.set_valign(gtk::Align::Center);

    let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    topbar.add_css_class("rl-topbar");
    topbar.append(&topbar_over_side);
    topbar.append(&topbar_main);
    let handle = gtk::WindowHandle::new();
    handle.set_child(Some(&topbar));

    // --- crash-recovery bar, revealed below the top bar only when leftover
    // autosaves were found (see the end of this function)
    let recover_text = gtk::Label::new(None);
    recover_text.set_xalign(0.0);
    recover_text.set_hexpand(true);
    recover_text.set_wrap(true);
    let discard = outline_button("Discard");
    let restore = text_button("Restore");
    restore.add_css_class("rl-accent");
    let recover_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    recover_row.add_css_class("rl-recover");
    recover_row.append(&recover_text);
    recover_row.append(&discard);
    recover_row.append(&restore);
    let recover = gtk::Revealer::builder()
        .child(&recover_row)
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .reveal_child(false)
        .build();

    // The sidebar is attached once `ui` exists below (the file browser needs
    // it to open files). AdwOverlaySplitView owns the sidebar's width,
    // animation and collapsing instead of hand-rolled layout math.
    let beside = build_beside(&overlay, saved.beside_share, saved.match_scroll, saved.match_zoom);
    let messages = adw::ToastOverlay::new();
    messages.set_child(Some(&beside.paned));
    let split_view = adw::OverlaySplitView::builder()
        .content(&messages)
        .sidebar_position(gtk::PackType::Start)
        .show_sidebar(false)
        .min_sidebar_width(SIDEBAR_WIDTH)
        .max_sidebar_width(SIDEBAR_WIDTH)
        .vexpand(true)
        .build();

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&handle);
    content.append(&recover);
    content.append(&split_view);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .default_width(DEFAULT_WIDTH)
        .default_height(DEFAULT_HEIGHT)
        .content(&content)
        .build();
    // Which of GTK's renderers draws the window (Vulkan, OpenGL, cairo) says
    // much about how fast it can be, so the timings start with it.
    window.connect_realize(|window| {
        if let Some(renderer) = window.renderer() {
            crate::perf!("renderer: {}", renderer.type_().name());
        }
    });

    let ui = WindowUi {
        window: window.clone(),
        canvas: canvas.clone(),
        tab_bar,
        active_dot: Rc::new(RefCell::new(None)),
        tabs: Rc::new(RefCell::new(vec![Tab::blank(saved.blank_pattern, saved.blank_pattern_spacing)])),
        active_tab: Rc::new(Cell::new(0)),
        autosave_busy: Arc::new(AtomicBool::new(false)),
        autosave_minutes: Rc::new(Cell::new(saved.autosave_minutes.min(AUTOSAVE_MAX_MINUTES))),
        autosave_timer: Rc::new(RefCell::new(None)),
        places: Rc::new(RefCell::new(saved.places.clone())),
        recent: Rc::new(RefCell::new(saved.recent.clone())),
        palettes,
        show_hidden: Rc::new(Cell::new(saved.show_hidden)),
        restore_tabs: Rc::new(Cell::new(saved.restore_tabs)),
        browser_refresh: Rc::new(RefCell::new(None)),
        settings_opener: Rc::new(RefCell::new(None)),
        presenter: Rc::new(RefCell::new(None)),
        beside: beside.clone(),
        splits: Rc::new(RefCell::new(Vec::new())),
        splits_made: Rc::new(Cell::new(0)),
        search_bar,
        keymap: Rc::new(RefCell::new(Keymap::with_changes(saved.shortcuts.clone()))),
        show_tool_keys: tool_ui.show_keys.clone(),
        status_folded: Rc::new(Cell::new(saved.status_folded)),
        page_field: status.page_field.clone(),
        fold_status: status.set_folded.clone(),
        messages: messages.clone(),
        message: Rc::default(),
        looking: Rc::default(),
        downloading: Rc::default(),
        models_listeners: Rc::default(),
    };
    {
        let ui2 = ui.clone();
        canvas.connect_layer_closed(move |layer| {
            let (what, open) = if layer.visible { ("locked", "Unlock") } else { ("hidden", "Show") };
            let id = layer.id;
            ui2.tell(&format!("“{}” is {what}", layer.name), open, move |ui| {
                ui.canvas.change_layer(id, |layer| {
                    layer.visible = true;
                    layer.locked = false;
                });
            });
        });
    }

    // Start on the first (blank) tab.
    let (open, zoom, caches) = ui.tabs.borrow_mut()[0].take_for_canvas();
    canvas.set_open_document_with_caches(open, zoom, caches);
    ui.show_title(None);

    // Sidebar: Files (the embedded browser - picking a file opens it straight
    // into a tab), Pages and Settings.
    let sidebar = sidebar::build(&ui);
    split_view.set_sidebar(Some(&sidebar.widget));
    sidebar.sections.set_visible(false);
    topbar_over_side.add_overlay(&sidebar.sections);
    split_view
        .bind_property("show-sidebar", &sidebar_toggle, "active")
        .bidirectional()
        .sync_create()
        .build();
    split_view.set_show_sidebar(false);
    {
        // The part of the top bar over the sidebar follows it: as wide as
        // the sidebar while it is open, with its section buttons after the
        // sidebar button, which stays at the window's edge.
        let sections = sidebar.sections.clone();
        let fit = move |shown: bool| {
            sections.set_visible(shown);
            topbar_side.set_size_request(if shown { SIDEBAR_WIDTH as i32 } else { -1 }, -1);
            if shown {
                topbar_side.add_css_class("open");
            } else {
                topbar_side.remove_css_class("open");
            }
        };
        fit(false);
        split_view.connect_show_sidebar_notify(move |split_view| fit(split_view.shows_sidebar()));
    }
    *ui.presenter.borrow_mut() =
        Some(presentation(
            &ui,
            &[handle.upcast_ref(), recover.upcast_ref(), beside.pane.upcast_ref(), beside.main_head.upcast_ref()],
            &split_view,
            &overlay,
        ));
    {
        let ui = ui.clone();
        beside.swap.connect_clicked(move |_| ui.swap_sides(ui.active_tab.get()));
    }
    {
        let ui = ui.clone();
        beside.close.connect_clicked(move |_| ui.close_split(ui.active_tab.get()));
    }
    {
        let ui2 = ui.clone();
        beside.match_scroll.connect_toggled(move |_| {
            ui2.beside.link.remember(&ui2.canvas, &ui2.beside.canvas);
            ui2.persist_settings();
        });
        let toggle = beside.match_scroll.clone();
        let pane = beside.pane.clone();
        beside.link.connect(&canvas, &beside.canvas, move || toggle.is_active() && pane.is_visible());
    }
    {
        let ui = ui.clone();
        beside.edit_here.connect_clicked(move |_| ui.edit_other_side(ui.active_tab.get()));
    }
    {
        // Match zoom: either half zoomed, the other follows.
        let busy = Rc::new(Cell::new(false));
        for (from, to) in [(canvas.clone(), beside.canvas.clone()), (beside.canvas.clone(), canvas.clone())] {
            let (busy, toggle, pane, from2) = (busy.clone(), beside.match_zoom.clone(), beside.pane.clone(), from.clone());
            from.connect_zoomed(move || {
                if toggle.is_active() && pane.is_visible() && !busy.get() {
                    busy.set(true);
                    to.zoom_like(&from2);
                    busy.set(false);
                }
            });
        }
        let ui2 = ui.clone();
        beside.match_zoom.connect_toggled(move |toggle| {
            if toggle.is_active() && ui2.beside.pane.is_visible() {
                ui2.beside.canvas.set_zoom(ui2.canvas.zoom());
            }
            ui2.persist_settings();
        });
    }
    {
        let split_view = split_view.clone();
        let show_settings = sidebar.show_settings.clone();
        *ui.settings_opener.borrow_mut() = Some(Rc::new(move || {
            show_settings();
            split_view.set_show_sidebar(true);
        }));
    }
    {
        // The page indicator opens the sidebar on Pages; pressed again while
        // Pages is showing, it closes the sidebar.
        let split_view = split_view.clone();
        let show_pages = sidebar.show_pages.clone();
        let showing_pages = sidebar.showing_pages.clone();
        let refresh = sidebar.refresh.clone();
        status.pages.connect_clicked(move |_| {
            if split_view.shows_sidebar() && showing_pages() {
                split_view.set_show_sidebar(false);
            } else {
                show_pages();
                split_view.set_show_sidebar(true);
                refresh();
            }
        });
    }

    {
        // Night mode (in the menu), for both halves of a split view; kept
        // across restarts.
        canvas.set_night(saved.night_pages);
        ui.beside.canvas.set_night(saved.night_pages);
        let action = gio::SimpleAction::new_stateful("night", None, &saved.night_pages.to_variant());
        let ui2 = ui.clone();
        action.connect_activate(move |action, _| {
            let on = !action.state().and_then(|v| v.get::<bool>()).unwrap_or(false);
            action.set_state(&on.to_variant());
            ui2.canvas.set_night(on);
            ui2.beside.canvas.set_night(on);
            ui2.persist_settings();
        });
        ui.window.add_action(&action);
    }
    {
        // The page and zoom chip folds away to the right; kept across
        // restarts.
        (status.set_folded)(saved.status_folded);
        let ui = ui.clone();
        let revealer = status.revealer.clone();
        // After the chip's own handler has folded or unfolded it.
        status.fold.connect_clicked(move |_| {
            ui.status_folded.set(!revealer.reveals_child());
            ui.persist_settings();
        });
    }

    // Everything that mirrors canvas state follows it from here.
    {
        let ui = ui.clone();
        let refresh_tools = tool_ui.refresh.clone();
        let refresh_status = status.refresh.clone();
        let refresh_sidebar = sidebar.refresh.clone();
        canvas.connect_changed(move || {
            refresh_tools();
            refresh_status();
            refresh_sidebar();
            ui.refresh_dirty();
        });
    }

    // Crash-recovery autosave: a periodic timer snapshots unsaved tabs. The
    // interval is set in the sidebar's Settings tab (0 = off).
    ui.arm_autosave();

    {
        let button = ui.search_bar.handwriting.clone();
        let offering = ui.clone();
        button.connect_clicked(move |_| offering.offer_model(Model::Text, |_| {}));
        let listening = ui.clone();
        ui.connect_models_changed(move || listening.search_bar.again());
    }

    // Other devices (or programs) may write to the open file as well.
    {
        let on_focus = ui.clone();
        window.connect_is_active_notify(move |window| {
            if window.is_active() {
                on_focus.look_at_file();
            }
        });
        let ui = ui.clone();
        glib::timeout_add_seconds_local(LOOK_EVERY, move || {
            ui.look_at_file();
            glib::ControlFlow::Continue
        });
    }

    // Asks first if any tab has unsaved changes, then persists the current
    // tool defaults when the window actually closes. `confirmed` tracks
    // "user already said yes" across the second, re-triggered close
    // request (see below) so it doesn't ask twice.
    {
        let ui = ui.clone();
        let confirmed = Rc::new(Cell::new(false));
        window.connect_close_request(move |_| {
            let ids: Vec<Uuid> = ui.tabs.borrow().iter().map(|t| t.autosave_id).collect();
            if !confirmed.get() && !ui.unsaved_of(&ids).is_empty() {
                let confirmed = confirmed.clone();
                ui.once_saved(
                    &ids,
                    Rc::new(move |ui| {
                        confirmed.set(true);
                        ui.window.close();
                    }),
                );
                return glib::Propagation::Stop;
            }

            ui.persist_settings();
            if ui.restore_tabs.get()
                && let Err(err) = settings::save_session(&ui.current_session())
            {
                eprintln!("failed to save the open tabs: {err:#}");
            }
            // Deliberate close (any unsaved changes were confirmed away above):
            // leftover autosaves would only trigger a bogus recovery prompt.
            ui.remove_all_autosaves();
            glib::Propagation::Proceed
        });
    }

    register_actions(&window, &ui);
    add_tool_keys(&ui, &overlay, pick_tool, picked_tool);

    window.present();
    canvas.focus();

    // The tabs open at the last close.
    if saved.restore_tabs
        && let Some(session) = settings::load_session()
    {
        ui.restore_session(&session);
    }

    // Crash recovery: leftover autosaves mean the last session never reached
    // its clean-close cleanup. Ignoring the bar keeps the files for the next
    // start; only an explicit "Discard" deletes them.
    // Should inkpdf be running already (without a D-Bus session, nothing
    // keeps it from starting twice), they are the other one's.
    let recovered = Rc::new(match autosave::claim(&autosave_dir()) {
        true => autosave::scan(&autosave_dir()),
        false => Vec::new(),
    });
    if !recovered.is_empty() {
        recover_text.set_text(&match recovered.len() {
            1 => "inkpdf closed last time with unsaved changes in 1 document.".to_string(),
            n => format!("inkpdf closed last time with unsaved changes in {n} documents."),
        });
        recover.set_reveal_child(true);
        {
            let ui = ui.clone();
            let recovered = recovered.clone();
            let recover = recover.clone();
            restore.connect_clicked(move |_| {
                for rec in recovered.iter() {
                    ui.recover_autosave(rec);
                }
                recover.set_reveal_child(false);
            });
        }
        {
            let recover = recover.clone();
            discard.connect_clicked(move |_| {
                let dir = autosave_dir();
                for rec in recovered.iter() {
                    autosave::remove(&dir, rec.id);
                }
                recover.set_reveal_child(false);
            });
        }
    }

    ui
}

pub(crate) fn set_dark(dark: bool) {
    adw::StyleManager::default().set_color_scheme(if dark {
        adw::ColorScheme::ForceDark
    } else {
        adw::ColorScheme::ForceLight
    });
}

/// The "…" menu at the right end of the top bar: the file actions, then the
/// way to the settings.
fn build_main_menu() -> gtk::MenuButton {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.set_size_request(276, -1);
    let popover = gtk::Popover::builder().child(&list).has_arrow(false).build();
    popover.add_css_class("rl-menu");

    // The actions themselves are registered on the window (`register_actions`),
    // which is also where their keyboard shortcuts come from; each item
    // shows the shortcut its action has when the menu opens.
    let hints: Rc<RefCell<Vec<(gtk::Label, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let item = |label: &str, action: &str| {
        let name = gtk::Label::new(Some(label));
        name.set_xalign(0.0);
        name.set_hexpand(true);
        let keys = figures("");
        hints.borrow_mut().push((keys.clone(), action.to_string()));
        keys.add_css_class("rl-hint");
        let face = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        face.append(&name);
        face.append(&keys);
        let item = gtk::Button::builder().child(&face).action_name(action).focus_on_click(false).build();
        item.add_css_class("rl-btn");
        item.add_css_class("rl-item");
        let popover = popover.clone();
        item.connect_clicked(move |_| popover.popdown());
        item
    };
    let line = || {
        let line = separator(gtk::Orientation::Horizontal);
        line.set_margin_top(6);
        line.set_margin_bottom(6);
        line.set_margin_start(10);
        line.set_margin_end(10);
        line
    };

    list.append(&item("Open…", "win.open"));
    list.append(&item("Save", "win.save"));
    list.append(&item("Save as…", "win.save-as"));
    list.append(&item("Export as PDF…", "win.export-pdf"));
    list.append(&line());
    list.append(&item("Insert PDF into this document…", "win.insert-pdf"));
    list.append(&item("Merge another copy…", "win.merge-copy"));
    list.append(&line());
    // Night mode: on or off, a check mark shows which.
    let night = item("Night mode", "win.night");
    let night_check = gtk::Image::from_icon_name("object-select-symbolic");
    if let Some(face) = night.child().and_downcast::<gtk::Box>() {
        face.append(&night_check);
    }
    night.set_tooltip_text(Some("Dark pages, light ink"));
    list.append(&night);
    list.append(&item("Present", "win.present"));
    list.append(&item("Settings", "win.settings"));
    list.append(&item("About inkpdf", "win.about"));
    popover.connect_show(move |popover| {
        let app = popover.root().and_downcast::<gtk::Window>().and_then(|w| w.application());
        let Some(app) = app else {
            return;
        };
        let night_on = popover
            .root()
            .and_downcast::<gtk::ApplicationWindow>()
            .and_then(|w| w.lookup_action("night"))
            .and_then(|a| a.state())
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
        night_check.set_opacity(if night_on { 1.0 } else { 0.0 });
        for (keys, action) in hints.borrow().iter() {
            let accels: Vec<String> = app.accels_for_action(action).iter().take(1).map(|a| a.to_string()).collect();
            keys.set_text(&if accels.is_empty() { String::new() } else { shortcuts::label(&accels) });
        }
    });

    let button = gtk::MenuButton::builder()
        .icon_name("inkpdf-more-symbolic")
        .tooltip_text("Menu")
        .popover(&popover)
        .valign(gtk::Align::Center)
        .build();
    button.add_css_class("rl-menubutton");
    button
}

/// The page meant by `typed` in a document of `count` pages, as an index:
/// the last one for a number too high, none for no number.
fn typed_page(typed: &str, count: usize) -> Option<usize> {
    let page: usize = typed.trim().parse().ok()?;
    Some(page.clamp(1, count.max(1)) - 1)
}

/// The chip in the canvas's bottom right corner: a button that opens the
/// Pages sidebar, which page is in view and the zoom controls.
struct StatusChip {
    widget: gtk::Box,
    pages: gtk::Button,
    page_field: gtk::Entry,
    /// The `>` / `<` button that folds the chip away to the right and back.
    fold: gtk::Button,
    /// Folds the chip (`true`) or unfolds it, without telling anyone.
    set_folded: Rc<dyn Fn(bool)>,
    revealer: gtk::Revealer,
    refresh: Rc<dyn Fn()>,
}


/// The search field over the top right of the canvas (Ctrl+F): finds
/// text in the document's PDF pages; Enter and Shift+Enter step through
/// the hits, Escape closes it.
#[derive(Clone)]
struct SearchBar {
    widget: gtk::Box,
    entry: gtk::SearchEntry,
    /// Offers what it takes to look through handwriting too.
    handwriting: gtk::Button,
    canvas: Canvas,
}

impl SearchBar {
    /// Shows the offer if there is handwriting that isn't looked through.
    fn refresh(&self) {
        self.handwriting.set_visible(!Model::Text.is_installed() && self.canvas.has_handwriting());
    }

    /// Searches once more, with what can be read now.
    fn again(&self) {
        self.refresh();
        self.canvas.search(&self.entry.text());
    }

    /// Shows the bar and puts the cursor in it, the text selected.
    fn open(&self) {
        self.refresh();
        self.widget.set_visible(true);
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }
}

fn build_search_bar(canvas: &Canvas) -> SearchBar {
    let entry = gtk::SearchEntry::builder().placeholder_text("Find in document").width_chars(22).build();
    entry.add_css_class("rl-search-entry");
    let count = gtk::Label::new(None);
    count.add_css_class("rl-hint");
    count.set_width_chars(7);
    let previous = icon_button("go-up-symbolic", "Previous match");
    let next = icon_button("go-down-symbolic", "Next match");
    let close = icon_button("window-close-symbolic", "Close search");
    let handwriting = text_button("Handwriting…");
    handwriting.set_tooltip_text(Some("Look through handwriting as well"));
    handwriting.set_valign(gtk::Align::Center);
    for button in [&previous, &next, &close] {
        button.add_css_class("rl-small");
        button.set_valign(gtk::Align::Center);
    }

    let widget = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    widget.add_css_class("rl-float");
    widget.add_css_class("rl-search");
    widget.set_halign(gtk::Align::End);
    widget.set_valign(gtk::Align::Start);
    widget.set_margin_top(12);
    widget.set_margin_end(12);
    widget.append(&entry);
    widget.append(&count);
    widget.append(&handwriting);
    widget.append(&previous);
    widget.append(&next);
    widget.append(&close);
    widget.set_visible(false);

    {
        let count = count.clone();
        let entry = entry.clone();
        let searched = canvas.clone();
        canvas.set_search_listener(move |found| {
            count.set_text(&match found {
                Some((current, total)) => format!("{} / {}", current + 1, total),
                None if entry.text().trim().is_empty() => String::new(),
                None => searched.search_progress().map_or("No match".to_string(), |percent| format!("{percent} %")),
            });
        });
    }
    {
        let canvas = canvas.clone();
        entry.connect_search_changed(move |entry| {
            canvas.search(&entry.text());
        });
    }
    {
        let canvas = canvas.clone();
        entry.connect_activate(move |_| {
            canvas.search_step(true);
        });
    }
    {
        // Shift+Enter goes back.
        let canvas = canvas.clone();
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            if enter && state.contains(gdk::ModifierType::SHIFT_MASK) {
                canvas.search_step(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        entry.add_controller(keys);
    }
    {
        let canvas = canvas.clone();
        previous.connect_clicked(move |_| {
            canvas.search_step(false);
        });
    }
    {
        let canvas = canvas.clone();
        next.connect_clicked(move |_| {
            canvas.search_step(true);
        });
    }
    let hide = {
        let (canvas, widget, entry) = (canvas.clone(), widget.clone(), entry.clone());
        move || {
            entry.set_text("");
            canvas.clear_search();
            widget.set_visible(false);
            canvas.focus();
        }
    };
    {
        let hide = hide.clone();
        entry.connect_stop_search(move |_| hide());
    }
    close.connect_clicked(move |_| hide());

    SearchBar { widget, entry, handwriting, canvas: canvas.clone() }
}

fn build_status_chip(canvas: &Canvas) -> StatusChip {
    let pages = icon_button("inkpdf-pagestack-symbolic", "Pages");
    // The page in view, to type another one over.
    let page_field = gtk::Entry::builder()
        .xalign(1.0)
        .valign(gtk::Align::Center)
        .input_purpose(gtk::InputPurpose::Digits)
        .tooltip_text("Go to page")
        .build();
    page_field.add_css_class("rl-page-field");
    page_field.add_css_class("rl-figures");
    page_field.update_property(&[gtk::accessible::Property::Label("Go to page")]);
    let page_count = figures("");
    page_count.set_margin_end(10);

    let divider = separator(gtk::Orientation::Vertical);
    divider.set_margin_top(11);
    divider.set_margin_bottom(11);
    divider.set_margin_start(4);
    divider.set_margin_end(4);

    let zoom_out = icon_button("list-remove-symbolic", "Zoom out (Ctrl+-)");
    let zoom_in = icon_button("list-add-symbolic", "Zoom in (Ctrl++)");
    let fit_width = icon_button("inkpdf-fit-width-symbolic", "Fit width (Ctrl+2)");
    let zoom_label = figures("");
    zoom_label.set_width_chars(5);
    let zoom_reset = gtk::Button::builder()
        .child(&zoom_label)
        .tooltip_text("Whole page, 100% (Ctrl+0)")
        .focus_on_click(false)
        .build();
    zoom_reset.add_css_class("rl-btn");

    // Everything but the fold button, which tucks it away to the right.
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    content.append(&pages);
    content.append(&page_field);
    content.append(&page_count);
    content.append(&divider);
    content.append(&zoom_out);
    content.append(&zoom_reset);
    content.append(&zoom_in);
    content.append(&fit_width);
    let fold_divider = separator(gtk::Orientation::Vertical);
    fold_divider.set_margin_top(11);
    fold_divider.set_margin_bottom(11);
    fold_divider.set_margin_start(4);
    fold_divider.set_margin_end(2);
    content.append(&fold_divider);
    let revealer = gtk::Revealer::builder()
        .child(&content)
        .transition_type(gtk::RevealerTransitionType::SlideLeft)
        .transition_duration(160)
        .reveal_child(true)
        .build();
    let fold = icon_button("go-next-symbolic", "Hide the page and zoom bar");
    fold.add_css_class("rl-fold-bar");

    let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    widget.add_css_class("rl-float");
    widget.add_css_class("rl-chip");
    widget.set_halign(gtk::Align::End);
    widget.set_valign(gtk::Align::End);
    widget.set_margin_end(12);
    widget.set_margin_bottom(12);
    widget.append(&revealer);
    widget.append(&fold);
    let set_folded: Rc<dyn Fn(bool)> = {
        let (revealer, fold) = (revealer.clone(), fold.clone());
        Rc::new(move |folded: bool| {
            revealer.set_reveal_child(!folded);
            fold.set_icon_name(if folded { "go-previous-symbolic" } else { "go-next-symbolic" });
            let tip = if folded { "Show the page and zoom bar" } else { "Hide the page and zoom bar" };
            fold.set_tooltip_text(Some(tip));
            fold.update_property(&[gtk::accessible::Property::Label(tip)]);
        })
    };
    {
        let (set_folded, revealer) = (set_folded.clone(), revealer.clone());
        fold.connect_clicked(move |_| set_folded(revealer.reveals_child()));
    }

    let refresh: Rc<dyn Fn()> = {
        let canvas = canvas.clone();
        let page_field = page_field.clone();
        let zoom_reset = zoom_reset.clone();
        Rc::new(move || {
            let count = canvas.page_count();
            let page = if count == 0 { 0 } else { canvas.current_index() + 1 };
            // The entry counts in average characters, which digits are wider
            // than: from three on it takes one more not to cut the last.
            let digits = count.to_string().len() as i32;
            let digits = if digits > 2 { digits + 1 } else { digits };
            page_field.set_width_chars(digits);
            page_field.set_max_width_chars(digits);
            // Not while a page is being typed.
            if !page_field.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN) {
                page_field.set_text(&page.to_string());
            }
            page_count.set_text(&format!("/ {count}"));
            let percent = canvas.shown_percent().round() as i32;
            zoom_label.set_text(&format!("{percent}%"));
            zoom_reset.update_property(&[gtk::accessible::Property::Label(&format!(
                "Zoom {percent} percent, show the whole page"
            ))]);
        })
    };
    {
        let canvas = canvas.clone();
        page_field.connect_activate(move |field| {
            if let Some(index) = typed_page(&field.text(), canvas.page_count()) {
                canvas.scroll_to_page(index);
            }
            // Which puts the number of the page in view back.
            canvas.focus();
        });
    }
    {
        let keys = gtk::EventControllerKey::new();
        // Ahead of the field's own keys.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let canvas = canvas.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            canvas.focus();
            glib::Propagation::Stop
        });
        page_field.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        {
            // After the click that brought the focus has put the cursor.
            let field = page_field.clone();
            focus.connect_enter(move |_| {
                let field = field.clone();
                glib::idle_add_local_once(move || field.select_region(0, -1));
            });
        }
        {
            let (field, refresh) = (page_field.clone(), refresh.clone());
            focus.connect_leave(move |_| {
                let (field, refresh) = (field.clone(), refresh.clone());
                glib::idle_add_local_once(move || {
                    field.select_region(0, 0);
                    refresh();
                });
            });
        }
        page_field.add_controller(focus);
    }
    {
        let canvas = canvas.clone();
        let refresh = refresh.clone();
        fit_width.connect_clicked(move |_| {
            canvas.set_fit(Fit::Width);
            refresh();
        });
    }
    {
        let canvas = canvas.clone();
        let refresh = refresh.clone();
        zoom_out.connect_clicked(move |_| {
            canvas.zoom_out();
            refresh();
        });
    }
    {
        let canvas = canvas.clone();
        let refresh = refresh.clone();
        zoom_in.connect_clicked(move |_| {
            canvas.zoom_in();
            refresh();
        });
    }
    {
        let canvas = canvas.clone();
        let refresh = refresh.clone();
        zoom_reset.connect_clicked(move |_| {
            canvas.set_fit(Fit::Page);
            refresh();
        });
    }
    refresh();

    StatusChip { widget, pages, page_field, fold, set_folded, revealer, refresh }
}

/// Opens an image picker and inserts the chosen file as an image annotation
/// on the current page (the encoded bytes are embedded verbatim).
pub(crate) fn insert_image_dialog(anchor: &gtk::Button, canvas: &Canvas) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Images"));
    filter.add_mime_type("image/png");
    filter.add_mime_type("image/jpeg");
    filter.add_suffix("png");
    filter.add_suffix("jpg");
    filter.add_suffix("jpeg");

    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);

    let dialog = gtk::FileDialog::builder()
        .title("Insert image")
        .filters(&filters)
        .modal(true)
        .build();

    let canvas = canvas.clone();
    let window = anchor.root().and_downcast::<adw::ApplicationWindow>();
    let parent = window.clone();
    dialog.open(window.as_ref(), gio::Cancellable::NONE, move |result| {
        let Ok(file) = result else {
            return;
        };
        let Some(path) = file.path() else {
            return;
        };
        let inserted = std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| canvas.insert_image_bytes(bytes));
        if let (Err(err), Some(window)) = (&inserted, &parent) {
            show_error(window, &format!("{err:#}"));
        }
    });
}

/// Registers the window's actions - the menu's items activate them by name -
/// and their keyboard shortcuts, where they have one.
fn register_actions(window: &adw::ApplicationWindow, ui: &WindowUi) {
    type Handler = Box<dyn Fn(&WindowUi)>;
    // Their keys come from the keymap (`apply_shortcuts`).
    let actions: [(&str, Handler); 14] = [
        ("open", Box::new(open_entry)),
        ("save", Box::new(|ui: &WindowUi| ui.save())),
        ("save-as", Box::new(save_dialog)),
        ("export-pdf", Box::new(export_pdf_dialog)),
        ("insert-pdf", Box::new(insert_pdf_dialog)),
        ("merge-copy", Box::new(merge_copy_dialog)),
        ("read-formula", Box::new(WindowUi::read_formula)),
        ("settings", Box::new(|ui: &WindowUi| ui.show_settings())),
        ("find", Box::new(|ui: &WindowUi| ui.search_bar.open())),
        ("new-tab", Box::new(|ui: &WindowUi| if !ui.canvas.is_presenting() { ui.new_tab() })),
        ("close-tab", Box::new(|ui: &WindowUi| if !ui.canvas.is_presenting() { ui.close_active_tab() })),
        ("go-to-page", Box::new(WindowUi::type_page)),
        ("present", Box::new(|ui: &WindowUi| ui.toggle_presenting())),
        ("about", Box::new(show_about)),
    ];
    for (name, handler) in actions {
        let action = gio::SimpleAction::new(name, None);
        let ui = ui.clone();
        action.connect_activate(move |_, _| handler(&ui));
        window.add_action(&action);
    }
    ui.apply_shortcuts();
}

/// The About dialog: version, links, license - and poppler's, since every
/// build of inkpdf includes it.
fn show_about(ui: &WindowUi) {
    let about = adw::AboutDialog::builder()
        .application_name("inkpdf")
        .application_icon(crate::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .comments("Write on PDFs with a pen.")
        .website("https://shiraayuki.github.io/inkpdf/")
        .issue_url("https://github.com/shiraayuki/inkpdf/issues")
        .support_url("https://github.com/shiraayuki/inkpdf")
        .developer_name("shiraayuki")
        .license_type(gtk::License::MitX11)
        .build();
    about.add_legal_section(
        "poppler",
        Some("Copyright © the poppler developers"),
        gtk::License::Custom,
        Some(
            "inkpdf reads and renders PDFs with poppler, which is licensed under the \
             <a href=\"https://www.gnu.org/licenses/old-licenses/gpl-2.0.html\">GNU General Public License</a>. \
             inkpdf's own code is MIT licensed; a build of it, which includes poppler, is \
             distributed under the terms of the GPL.",
        ),
    );
    about.add_legal_section("GTK and libadwaita", None, gtk::License::Lgpl21, None);
    about.present(Some(&ui.window));
}

/// How long the page number shows while presenting, after a page turn.
const PRESENT_HINT: std::time::Duration = std::time::Duration::from_secs(2);

/// What presenting put away, to bring back afterwards.
struct Hidden {
    fullscreen: bool,
    sidebar: bool,
    /// The bars and floating controls that were showing.
    widgets: Vec<gtk::Widget>,
}

/// Sets up presenting and returns what starts or stops it. Presenting
/// fills the screen with the page on show: `bars` (above the canvas), the
/// sidebar of `split_view` and every control floating over the canvas in
/// `overlay` go away. Keys and the scroll wheel turn the pages, L turns the
/// laser pointer on and off, Escape stops; the page number shows for a
/// moment after each turn.
fn presentation(ui: &WindowUi, bars: &[&gtk::Widget], split_view: &adw::OverlaySplitView, overlay: &gtk::Overlay) -> Action {
    let hint = gtk::Label::new(None);
    hint.add_css_class("rl-present-hint");
    hint.set_halign(gtk::Align::Center);
    hint.set_valign(gtk::Align::End);
    hint.set_margin_bottom(24);
    hint.set_can_target(false);
    hint.set_visible(false);
    overlay.add_overlay(&hint);

    // Shows "page / pages · Esc" for a moment.
    let hide_later: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let show_hint: Rc<dyn Fn()> = {
        let (canvas, hint) = (ui.canvas.clone(), hint.clone());
        Rc::new(move || {
            let Some((page, count)) = canvas.presenting_page() else {
                return;
            };
            let laser = if canvas.laser_on() { "  ·  Laser" } else { "" };
            hint.set_text(&format!("{} / {count}{laser}  ·  Esc", page + 1));
            hint.set_visible(true);
            if let Some(id) = hide_later.borrow_mut().take() {
                id.remove();
            }
            let (hint, again) = (hint.clone(), hide_later.clone());
            *hide_later.borrow_mut() = Some(glib::timeout_add_local_once(PRESENT_HINT, move || {
                again.borrow_mut().take();
                hint.set_visible(false);
            }));
        })
    };

    let hidden: Rc<RefCell<Option<Hidden>>> = Rc::new(RefCell::new(None));
    let toggle: Action = {
        let (ui, hidden, hint, show_hint) = (ui.clone(), hidden.clone(), hint.clone(), show_hint.clone());
        let bars: Vec<gtk::Widget> = bars.iter().map(|bar| (*bar).clone()).collect();
        let (split_view, overlay) = (split_view.clone(), overlay.clone());
        Rc::new(move || {
            let window = &ui.window;
            if let Some(was) = hidden.borrow_mut().take() {
                ui.canvas.stop_presenting();
                hint.set_visible(false);
                for widget in &was.widgets {
                    widget.set_visible(true);
                }
                split_view.set_show_sidebar(was.sidebar);
                if !was.fullscreen {
                    window.unfullscreen();
                }
                return;
            }
            if ui.canvas.page_count() == 0 {
                return;
            }
            // Everything over the canvas but the canvas itself (and the
            // page number, which shows on its own).
            let mut floating = Vec::new();
            let mut child = overlay.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                if widget != ui.canvas.root.clone().upcast::<gtk::Widget>() && widget != hint.clone().upcast::<gtk::Widget>() {
                    floating.push(widget);
                }
            }
            let widgets: Vec<gtk::Widget> =
                bars.iter().cloned().chain(floating).filter(|widget| widget.is_visible()).collect();
            for widget in &widgets {
                widget.set_visible(false);
            }
            *hidden.borrow_mut() =
                Some(Hidden { fullscreen: window.is_fullscreen(), sidebar: split_view.shows_sidebar(), widgets });
            split_view.set_show_sidebar(false);
            window.fullscreen();
            ui.canvas.start_presenting();
            show_hint();
        })
    };

    // Keys that turn the pages, and Escape, while presenting (unless a text
    // box is being typed in).
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (ui, toggle, show_hint) = (ui.clone(), toggle.clone(), show_hint.clone());
        keys.connect_key_pressed(move |_, key, _, mods| {
            let canvas = &ui.canvas;
            if !canvas.is_presenting() || !canvas.takes_shortcut_keys() || !mods.is_empty() {
                return glib::Propagation::Proceed;
            }
            let count = canvas.presenting_page().map_or(0, |(_, count)| count);
            match key {
                gdk::Key::Escape => toggle(),
                gdk::Key::Right | gdk::Key::Down | gdk::Key::Page_Down | gdk::Key::space => canvas.present_step(1),
                gdk::Key::Left | gdk::Key::Up | gdk::Key::Page_Up | gdk::Key::BackSpace => canvas.present_step(-1),
                gdk::Key::Home => canvas.present_page(0),
                gdk::Key::End => canvas.present_page(count.saturating_sub(1)),
                gdk::Key::l | gdk::Key::L => canvas.toggle_laser(),
                _ => return glib::Propagation::Proceed,
            }
            show_hint();
            glib::Propagation::Stop
        });
    }
    ui.window.add_controller(keys);

    // A page turned by scrolling shows its number too.
    {
        let (canvas, show_hint) = (ui.canvas.clone(), show_hint.clone());
        let shown: Cell<Option<usize>> = Cell::new(None);
        ui.canvas.connect_changed(move || {
            let page = canvas.presenting_page().map(|(page, _)| page);
            if shown.replace(page) != page && page.is_some() {
                show_hint();
            }
        });
    }
    toggle
}

/// How long a tool key must be held for the tool to last only while it is
/// held: a quick tap switches for good.
const HOLD_TOOL: std::time::Duration = std::time::Duration::from_millis(350);

/// Lets the tools' keys pick them while the pages have the focus. Held
/// down instead of tapped, a tool key switches back to the tool before it
/// on release - hold E to erase a slip, let go to keep writing.
fn add_tool_keys(ui: &WindowUi, overlay: &gtk::Overlay, pick: Rc<dyn Fn(usize)>, picked: Rc<dyn Fn() -> usize>) {
    // The key held, the tool before it, and since when.
    let held: Rc<RefCell<Option<(gdk::Key, usize, std::time::Instant)>>> = Rc::new(RefCell::new(None));
    let keys = gtk::EventControllerKey::new();
    {
        let (ui, held, pick) = (ui.clone(), held.clone(), pick.clone());
        keys.connect_key_pressed(move |_, key, _, mods| {
            if !ui.canvas.takes_shortcut_keys() {
                return glib::Propagation::Proceed;
            }
            let Some(command) = ui.keymap.borrow().find(&shortcuts::TOOLS, key, mods) else {
                return glib::Propagation::Proceed;
            };
            // Key repeat while held: nothing new.
            if held.borrow().as_ref().is_some_and(|(k, ..)| *k == key.to_lower()) {
                return glib::Propagation::Stop;
            }
            let slot = shortcuts::TOOLS.iter().position(|c| *c == command).unwrap_or(0);
            *held.borrow_mut() = Some((key.to_lower(), picked(), std::time::Instant::now()));
            pick(slot);
            glib::Propagation::Stop
        });
    }
    keys.connect_key_released(move |_, key, _, _| {
        let Some((held_key, before, since)) = held.borrow().as_ref().copied() else {
            return;
        };
        if held_key != key.to_lower() {
            return;
        }
        *held.borrow_mut() = None;
        if since.elapsed() >= HOLD_TOOL {
            pick(before);
        }
    });
    overlay.add_controller(keys);

    // Undo, redo and zoom work wherever the focus is - a menu that closed
    // or the sidebar may have it - except in a text field.
    let keys = gtk::EventControllerKey::new();
    let ui2 = ui.clone();
    keys.connect_key_pressed(move |_, key, _, mods| {
        let typing = gtk::prelude::GtkWindowExt::focus(&ui2.window).is_some_and(|w| w.is::<gtk::Text>() || w.is::<gtk::TextView>());
        if typing { glib::Propagation::Proceed } else { ui2.canvas.on_view_key(key, mods) }
    });
    ui.window.add_controller(keys);
}

/// Entry point for "Open": asks whether to replace the active tab's document or
/// open the new file in a fresh tab, then proceeds accordingly.
fn open_entry(ui: &WindowUi) {
    let dialog = gtk::AlertDialog::builder()
        .message("Open a document")
        .detail("Replace the current document, or open the file in a new tab?")
        .buttons(["Cancel", "New tab", "Replace"])
        .cancel_button(0)
        .default_button(2)
        .modal(true)
        .build();

    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.choose(
        Some(&parent),
        gio::Cancellable::NONE,
        move |response| match response {
            Ok(1) => open_dialog(&ui, |ui, path| ui.open_from_browser(path, false)),
            Ok(2) => ui.once_saved(
                &[ui.tab_id(ui.active_tab.get())],
                Rc::new(|ui| open_dialog(ui, |ui, path| ui.open_instead(path))),
            ),
            _ => {}
        },
    );
}

/// Asks for a document's file and hands it to `open`.
fn open_dialog(ui: &WindowUi, open: impl Fn(&WindowUi, &Path) + 'static) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("PDF or inkpdf"));
    filter.add_mime_type("application/pdf");
    filter.add_suffix("pdf");
    filter.add_suffix(FILE_EXTENSION);

    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);

    let dialog = gtk::FileDialog::builder()
        .title("Open")
        .filters(&filters)
        .modal(true)
        .build();

    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.open(Some(&parent), gio::Cancellable::NONE, move |result| {
        let file = match result {
            Ok(file) => file,
            Err(_) => return,
        };
        match file.path() {
            Some(path) => open(&ui, &path),
            None => show_error(&ui.window, "The file has no local path."),
        }
    });
}

/// "Insert PDF": picks a PDF file, then asks where its pages should go.
fn insert_pdf_dialog(ui: &WindowUi) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("PDF"));
    filter.add_mime_type("application/pdf");
    filter.add_suffix("pdf");

    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);

    let dialog = gtk::FileDialog::builder()
        .title("Insert PDF")
        .filters(&filters)
        .modal(true)
        .build();

    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.open(Some(&parent), gio::Cancellable::NONE, move |result| {
        let Ok(file) = result else {
            return;
        };
        match file.path() {
            Some(path) => ask_insert_position(&ui, path),
            None => show_error(&ui.window, "The file has no local path."),
        }
    });
}

/// Asks for another copy of the active document, to bring its changes in.
fn merge_copy_dialog(ui: &WindowUi) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("inkpdf documents"));
    filter.add_suffix(FILE_EXTENSION);
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder().title("Merge another copy").filters(&filters).modal(true).build();
    dialog.set_initial_folder(ui.folder_of(ui.active_tab.get()).as_ref());
    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.open(Some(&parent), gio::Cancellable::NONE, move |result| {
        if let Some(path) = result.ok().and_then(|file| file.path()) {
            ui.merge_copy(&path);
        }
    });
}

/// Asks whether the pages of the PDF at `path` go above or below the page in
/// view, then inserts them there.
fn ask_insert_position(ui: &WindowUi, path: PathBuf) {
    let dialog = gtk::AlertDialog::builder()
        .message("Insert PDF")
        .detail(format!("Where should the pages of “{}” go?", file_label(&path)))
        .buttons(["Cancel", "Above current page", "Below current page"])
        .cancel_button(0)
        .default_button(2)
        .modal(true)
        .build();

    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.choose(Some(&parent), gio::Cancellable::NONE, move |response| match response {
        Ok(1) => ui.insert_pdf(&path, Relative::Before),
        Ok(2) => ui.insert_pdf(&path, Relative::After),
        _ => {}
    });
}

fn save_dialog(ui: &WindowUi) {
    save_dialog_then(ui, ui.tab_id(ui.active_tab.get()), |_| {});
}

/// Asks where to save the tab `tab`, and calls `and_then` once the file has
/// actually been written.
fn save_dialog_then(ui: &WindowUi, tab: Uuid, and_then: impl Fn(&WindowUi) + 'static) {
    let (Some(model), Some(idx)) = (ui.tab_document(tab), ui.index_of(tab)) else {
        return;
    };

    // Default the file name to the opened document's name (with the .inkpdf ext).
    let initial = suggested_name(&ui.tabs.borrow()[idx].label, FILE_EXTENSION);

    let dialog = gtk::FileDialog::builder()
        .title("Save as")
        .initial_name(initial)
        .modal(true)
        .build();
    dialog.set_initial_folder(ui.folder_of(idx).as_ref());

    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.save(Some(&parent), gio::Cancellable::NONE, move |result| {
        let file = match result {
            Ok(file) => file,
            Err(_) => return,
        };
        let Some(path) = file.path() else {
            show_error(&ui.window, "The file has no local path.");
            return;
        };
        once_replaceable(&ui, &path, FILE_EXTENSION, move |ui, path| {
            let saved = model.clone();
            ui.save_in_background(model, path.clone(), move |ui, result| match result {
                Ok(seen) => {
                    ui.with_tab(tab, |t| {
                        t.save_path = Some(path.clone());
                        t.label = file_label(&path);
                    });
                    ui.note_recent(&path, true);
                    ui.sync_title();
                    ui.note_saved(tab, saved, seen);
                    and_then(ui);
                }
                Err(err) => show_error(&ui.window, &format!("{err:#}")),
            });
        });
    });
}

/// Asks for a save location, then flattens the current document (backgrounds +
/// annotations) into a real PDF file there.
fn export_pdf_dialog(ui: &WindowUi) {
    if ui.canvas.document().is_none() {
        return;
    }

    let dialog = gtk::FileDialog::builder()
        .title("Export as PDF")
        .initial_name(suggested_name(&ui.active_label(), "pdf"))
        .modal(true)
        .build();
    dialog.set_initial_folder(ui.folder_of(ui.active_tab.get()).as_ref());

    let ui = ui.clone();
    let parent = ui.window.clone();
    dialog.save(Some(&parent), gio::Cancellable::NONE, move |result| {
        let file = match result {
            Ok(file) => file,
            Err(_) => return,
        };
        match file.path() {
            Some(path) => once_replaceable(&ui, &path, "pdf", export_pdf),
            None => show_error(&ui.window, "The file has no local path."),
        }
    });
}

/// Flattens the active document into a PDF at `path`, in the background:
/// for a long document that takes a while.
fn export_pdf(ui: &WindowUi, path: PathBuf) {
    let Some(doc) = ui.canvas.document() else {
        return;
    };
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        let exported = path.clone();
        let result = gio::spawn_blocking(move || crate::engine::pdf_worker::spawn_export_worker(&doc, &path))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("exporting stopped unexpectedly")));
        match result {
            Ok(_) => ui.tell(&format!("Exported “{}”", file_label(&exported)), "Open", move |ui| {
                let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(&exported)));
                let window = ui.window.clone();
                launcher.launch(Some(&ui.window), gio::Cancellable::NONE, move |result| {
                    if let Err(err) = result
                        && !err.matches(gtk::DialogError::Dismissed)
                    {
                        show_error(&window, &format!("Could not open the exported file: {err}"));
                    }
                });
            }),
            Err(err) => show_error(&ui.window, &format!("{err:#}")),
        }
    });
}

/// What is told when `count` things are in the document twice after merging.
fn kept_twice_text(count: usize) -> String {
    match count {
        1 => "Something was changed in both: both versions are there now".to_string(),
        n => format!("{n} things were changed in both: both versions are there now"),
    }
}

/// What the question before closing says of the documents `names`.
fn unsaved_text(names: &[String]) -> String {
    const SHOWN: usize = 8;
    if let [name] = names {
        return format!("“{name}” has changes that aren't saved yet. Discarding them can't be undone.");
    }
    let mut text = "These documents have changes that aren't saved yet. Discarding them can't be undone.\n".to_string();
    // One more is named rather than counted.
    let shown = if names.len() <= SHOWN + 1 { names.len() } else { SHOWN };
    for name in &names[..shown] {
        text += &format!("\n• {name}");
    }
    if shown < names.len() {
        text += &format!("\nand {} more", names.len() - shown);
    }
    text
}

/// The file name to suggest for a document called `label`: its name with
/// the ending `extension` in place of a document's one, if it has that.
/// Anything else after a dot is part of the name ("Lecture 1.2").
fn suggested_name(label: &str, extension: &str) -> String {
    // A tab can be given any name, a file can't.
    let safe = label.replace(['/', '\\'], "-");
    let path = Path::new(&safe);
    let ours = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(FILE_EXTENSION) || e.eq_ignore_ascii_case("pdf"));
    let name = if ours { path.file_stem().unwrap_or_default().to_string_lossy() } else { safe.as_str().into() };
    if name.trim().is_empty() || label == UNTITLED {
        return format!("untitled.{extension}");
    }
    format!("{name}.{extension}")
}

fn is_inkpdf(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(FILE_EXTENSION))
}

/// `path` with the ending `extension`, added to the name if it isn't there.
fn with_extension(path: &Path, extension: &str) -> PathBuf {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension)) {
        return path.to_path_buf();
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(extension);
    path.with_file_name(name)
}

/// Calls `write` with the path chosen in a file dialog, once it has the
/// ending `extension`. If adding that names a file which is there already,
/// asks first: the dialog asked only about the name as it was typed.
fn once_replaceable(ui: &WindowUi, chosen: &Path, extension: &str, write: impl FnOnce(&WindowUi, PathBuf) + 'static) {
    let path = with_extension(chosen, extension);
    if path == chosen || !path.exists() {
        write(ui, path);
        return;
    }
    let dialog = gtk::AlertDialog::builder()
        .message(format!("Replace “{}”?", file_label(&path)))
        .detail("A file with this name is there already. Replacing it overwrites what is in it.")
        .buttons(["Cancel", "Replace"])
        .cancel_button(0)
        .default_button(0)
        .modal(true)
        .build();
    let ui = ui.clone();
    let window = ui.window.clone();
    dialog.choose(Some(&window), gio::Cancellable::NONE, move |response| {
        if response == Ok(1) {
            write(&ui, path);
        }
    });
}

fn show_error(window: &adw::ApplicationWindow, message: &str) {
    let dialog = gtk::AlertDialog::builder()
        .message("Something went wrong")
        .detail(message)
        .modal(true)
        .build();
    dialog.show(Some(window));
}

/// How many recent files the file browser shows, and how many are kept
/// (more than shown, so that files gone missing don't empty the list).
const RECENT_SHOWN: usize = 5;
const RECENT_KEPT: usize = 12;

/// Puts `path` at the front of `recent` (once), or takes it out for
/// `!keep`; at most `RECENT_KEPT` stay.
fn remember(recent: &mut Vec<PathBuf>, path: &Path, keep: bool) {
    recent.retain(|p| p != path);
    if keep {
        recent.insert(0, path.to_path_buf());
        recent.truncate(RECENT_KEPT);
    }
}

/// Where `path` is after `from` was renamed to `to`, if it was `from` or
/// inside it.
fn moved_path(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Runs `on_press` when the widget receives a right-click.
pub(crate) fn add_secondary_click(widget: &impl IsA<gtk::Widget>, on_press: impl Fn() + 'static) {
    let gesture = gtk::GestureClick::builder()
        .button(gdk::BUTTON_SECONDARY)
        .build();
    gesture.connect_pressed(move |_, _, _, _| on_press());
    widget.add_controller(gesture);
}

pub(crate) type MenuItem = (&'static str, bool, Box<dyn Fn()>);

/// Pops up a small menu of labelled actions anchored to `anchor`. Picking
/// one closes the menu first and runs the action right after - an action may
/// well remove the very widget the menu hangs on (closing a tab, say).
pub(crate) fn show_menu(anchor: &impl IsA<gtk::Widget>, items: Vec<MenuItem>) {
    show_menu_at(anchor, None, items);
}

/// Like `show_menu`, but at the point `at` of `anchor`, if there is one.
pub(crate) fn show_menu_at(anchor: &impl IsA<gtk::Widget>, at: Option<(f64, f64)>, items: Vec<MenuItem>) {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let popover = gtk::Popover::builder().autohide(true).has_arrow(false).build();
    popover.add_css_class("rl-menu");

    for (label, enabled, callback) in items {
        let face = gtk::Label::new(Some(label));
        face.set_xalign(0.0);
        let item = gtk::Button::builder().child(&face).sensitive(enabled).build();
        item.add_css_class("rl-btn");
        item.add_css_class("rl-item");
        let popover = popover.clone();
        let callback: Rc<dyn Fn()> = Rc::from(callback);
        item.connect_clicked(move |_| {
            popover.popdown();
            let callback = callback.clone();
            glib::idle_add_local_once(move || callback());
        });
        list.append(&item);
    }

    popover.set_child(Some(&list));
    popover.set_parent(anchor);
    if let Some((x, y)) = at {
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.set_halign(gtk::Align::Start);
        popover.set_position(gtk::PositionType::Bottom);
    }
    popover.connect_closed(|p| p.unparent());
    popover.popup();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_page_is_one_there_is() {
        assert_eq!(typed_page(" 7 ", 40), Some(6));
        assert_eq!(typed_page("0", 40), Some(0));
        assert_eq!(typed_page("400", 40), Some(39));
        assert_eq!(typed_page("", 40), None);
        assert_eq!(typed_page("-3", 40), None);
        assert_eq!(typed_page("x", 40), None);
    }

    #[test]
    fn a_dot_in_a_name_is_no_ending() {
        let ended = |name: &str| with_extension(Path::new(name), "inkpdf");
        assert_eq!(ended("/a.b/VL 1.2"), Path::new("/a.b/VL 1.2.inkpdf"));
        assert_eq!(ended("/a/VL 1"), Path::new("/a/VL 1.inkpdf"));
        assert_eq!(ended("/a/VL 1.INKPDF"), Path::new("/a/VL 1.INKPDF"));
        assert_eq!(with_extension(Path::new("a.inkpdf"), "pdf"), Path::new("a.inkpdf.pdf"));

        assert_eq!(suggested_name("VL 1.2", "inkpdf"), "VL 1.2.inkpdf");
        assert_eq!(suggested_name("VL 1.2.pdf", "inkpdf"), "VL 1.2.inkpdf");
        assert_eq!(suggested_name("a/b.inkpdf", "pdf"), "a-b.pdf");
        assert_eq!(suggested_name(UNTITLED, "pdf"), "untitled.pdf");
    }

    #[test]
    fn the_question_before_closing_names_the_documents() {
        let names = |n: usize| -> Vec<String> { (1..=n).map(|i| format!("{i}.pdf")).collect() };
        assert!(unsaved_text(&names(1)).starts_with("“1.pdf” has changes"));
        assert!(unsaved_text(&names(2)).ends_with("\n\n• 1.pdf\n• 2.pdf"));
        assert!(unsaved_text(&names(9)).ends_with("• 8.pdf\n• 9.pdf"));
        assert!(unsaved_text(&names(10)).ends_with("• 8.pdf\nand 2 more"));
    }

    #[test]
    fn a_recent_file_comes_first_once_and_the_list_stays_short() {
        let mut recent = Vec::new();
        for i in 0..20 {
            remember(&mut recent, Path::new(&format!("/notes/{i}.pdf")), true);
        }
        assert_eq!(recent.len(), RECENT_KEPT);
        assert_eq!(recent[0], Path::new("/notes/19.pdf"));
        remember(&mut recent, Path::new("/notes/15.pdf"), true);
        assert_eq!(recent[0], Path::new("/notes/15.pdf"));
        assert_eq!(recent.iter().filter(|p| p.ends_with("15.pdf")).count(), 1);
        remember(&mut recent, Path::new("/notes/15.pdf"), false);
        assert!(!recent.iter().any(|p| p.ends_with("15.pdf")));
    }

    #[test]
    fn a_renamed_folder_takes_the_paths_inside_it_along() {
        let (from, to) = (Path::new("/u/Analysis"), Path::new("/u/Analysis I"));
        assert_eq!(moved_path(from, from, to), Some(to.to_path_buf()));
        assert_eq!(moved_path(Path::new("/u/Analysis/VL3.inkpdf"), from, to), Some(to.join("VL3.inkpdf")));
        // A sibling that merely starts with the same letters stays.
        assert_eq!(moved_path(Path::new("/u/Analysis2/x.inkpdf"), from, to), None);
    }
}
