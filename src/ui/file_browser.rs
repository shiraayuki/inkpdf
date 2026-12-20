//! A small embedded file browser, the "Files" tab of the sidebar: shortcuts
//! to the folders the user keeps their documents in ("Places"), and below
//! them the current folder - a clickable path ("Home > Uni > Analysis")
//! that says where you are, then its folders and its documents in two
//! groups. Pick a `.pdf`/`.inkpdf` file and it opens straight into a tab,
//! no dialog. New folders and notes are made here too, and entries can be
//! renamed or moved to the trash.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::{gio, glib};
use gtk::prelude::*;

use crate::engine::document::FILE_EXTENSION;
use crate::ui::canvas::Relative;
use crate::ui::widgets::{
    ROW_GAP, caption, hint, icon_button, list_row, outline_button, section, tab_column, text_button,
};
use crate::ui::window::{MenuItem, WindowUi, add_secondary_click, show_menu};

pub struct FileBrowser {
    /// The browser itself; `ui::sidebar` puts it in its "Files" tab.
    pub widget: gtk::Box,
}

/// The browser's widgets and state, shared by all of its handlers.
struct Browser {
    ui: WindowUi,
    dir: RefCell<PathBuf>,
    /// The "Recent" rows - the files opened or saved last - and their
    /// section, hidden while there are none.
    recent: gtk::Box,
    recent_section: gtk::Box,
    /// The "Places" rows: the standard folders, then the pinned ones.
    places: gtk::Box,
    /// The current folder's rows.
    entries: gtk::Box,
    /// The path to the current folder, one button per folder on the way.
    crumbs: gtk::Box,
    crumbs_scroller: gtk::ScrolledWindow,
    /// Back to the folder shown before this one.
    back: gtk::Button,
    /// The folders shown before the current one, most recent last.
    history: RefCell<Vec<PathBuf>>,
    /// Pins the current folder to Places, or unpins it.
    pin: gtk::Button,
    /// Makes a new folder or note in the current folder.
    add: gtk::Button,
}

impl FileBrowser {
    pub fn new(ui: &WindowUi) -> Self {
        let recent = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let recent_section = section("Recent");
        recent_section.append(&recent);
        let places = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let places_section = section("Places");
        places_section.append(&places);

        // The location bar: back, the path, and the pin.
        let back = icon_button("go-previous-symbolic", "Back");
        back.add_css_class("rl-small");
        back.set_valign(gtk::Align::Center);
        let crumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        // External = scrollable without a visible bar: a deep path scrolls
        // (kept at its end, the current folder) instead of widening the
        // sidebar.
        let crumbs_scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .child(&crumbs)
            .build();
        let pin = icon_button("non-starred-symbolic", "Add this folder to Places");
        pin.add_css_class("rl-small");
        pin.set_valign(gtk::Align::Center);
        let add = icon_button("list-add-symbolic", "New folder or note");
        add.add_css_class("rl-small");
        add.set_valign(gtk::Align::Center);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        header.add_css_class("rl-location");
        header.append(&back);
        header.append(&crumbs_scroller);
        header.append(&pin);
        header.append(&add);

        let entries = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // External = scrolls without a visible bar, which would otherwise
        // sit on top of the rows' details and arrows.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::External)
            .vexpand(true)
            .child(&entries)
            .build();

        let folder_section = section("Location");
        folder_section.set_vexpand(true);
        folder_section.append(&header);
        folder_section.append(&scroller);

        let widget = tab_column();
        widget.append(&recent_section);
        widget.append(&places_section);
        widget.append(&folder_section);

        let browser = Rc::new(Browser {
            ui: ui.clone(),
            dir: RefCell::new(glib::home_dir()),
            recent,
            recent_section,
            places,
            entries,
            crumbs,
            crumbs_scroller,
            back,
            history: RefCell::new(Vec::new()),
            pin,
            add,
        });
        {
            let this = browser.clone();
            browser.back.connect_clicked(move |_| this.go_back());
        }
        {
            // The mouse's back button goes back too.
            let this = browser.clone();
            let click = gtk::GestureClick::builder().button(8).build();
            click.connect_pressed(move |_, _, _, _| this.go_back());
            widget.add_controller(click);
        }
        {
            // Settings can show or hide hidden entries.
            let this = Rc::downgrade(&browser);
            ui.set_browser_refresh(Rc::new(move || {
                if let Some(this) = this.upgrade() {
                    this.show();
                }
            }));
        }
        {
            let this = browser.clone();
            browser.pin.connect_clicked(move |_| {
                let dir = this.dir.borrow().clone();
                let pinned = this.ui.places().contains(&dir);
                this.set_pinned(&dir, !pinned);
            });
        }
        {
            let this = browser.clone();
            browser.add.connect_clicked(move |add| {
                let dir = this.dir.borrow().clone();
                show_menu(add, this.create_menu(add.upcast_ref(), &dir, ""));
            });
        }
        browser.show();

        Self { widget }
    }
}

impl Browser {
    /// Makes `dir` the folder on show; Back returns to the one before.
    fn go(self: &Rc<Self>, dir: PathBuf) {
        let previous = self.dir.replace(dir.clone());
        if previous != dir {
            self.history.borrow_mut().push(previous);
        }
        self.show();
    }

    fn go_back(self: &Rc<Self>) {
        let previous = self.history.borrow_mut().pop();
        if let Some(previous) = previous {
            *self.dir.borrow_mut() = previous;
            self.show();
        }
    }

    fn set_pinned(self: &Rc<Self>, folder: &Path, pinned: bool) {
        self.ui.set_place(folder, pinned);
        self.show();
    }

    /// Rebuilds both lists for the current folder.
    fn show(self: &Rc<Self>) {
        let dir = self.dir.borrow().clone();
        let pinned = self.ui.places();
        let standard = standard_places();

        // --- Recent: the files opened or saved last.
        clear(&self.recent);
        let recent = self.ui.recent();
        self.recent_section.set_visible(!recent.is_empty());
        for path in &recent {
            self.recent.append(&self.recent_row(path));
        }

        // --- Places: the standard folders, then the pinned ones. The one
        // you are in (or deepest inside of) is marked.
        clear(&self.places);
        let extra: Vec<&PathBuf> = pinned.iter().filter(|p| standard.iter().all(|(_, _, s)| s != *p)).collect();
        let all_places = standard.iter().map(|(_, _, p)| p).chain(extra.iter().copied());
        let here = enclosing_place(all_places, &dir);
        for (icon, name, path) in &standard {
            self.places.append(&self.place_row(icon, name, path, here.as_ref(), false));
        }
        for path in extra {
            self.places.append(&self.place_row("folder-symbolic", &folder_name(path), path, here.as_ref(), true));
        }

        // --- where you are: the path, one button per folder
        clear(&self.crumbs);
        let trail = crumbs(&dir, &glib::home_dir());
        let last = trail.len().saturating_sub(1);
        for (i, (name, path)) in trail.into_iter().enumerate() {
            if i > 0 {
                let sep = gtk::Image::from_icon_name("go-next-symbolic");
                sep.add_css_class("rl-crumb-sep");
                self.crumbs.append(&sep);
            }
            let crumb = gtk::Button::builder().label(&name).focus_on_click(false).build();
            crumb.add_css_class("rl-btn");
            crumb.add_css_class("rl-crumb");
            crumb.set_tooltip_text(Some(&path.display().to_string()));
            if i == last {
                crumb.add_css_class("current");
            } else {
                let this = self.clone();
                crumb.connect_clicked(move |_| this.go(path.clone()));
            }
            self.crumbs.append(&crumb);
        }
        {
            // Keep the end of a long path - the current folder - in view.
            let scroller = self.crumbs_scroller.clone();
            glib::idle_add_local_once(move || {
                let adj = scroller.hadjustment();
                adj.set_value(adj.upper() - adj.page_size());
            });
        }
        self.back.set_sensitive(!self.history.borrow().is_empty());
        let is_standard = standard.iter().any(|(_, _, s)| *s == dir);
        let is_pinned = pinned.contains(&dir);
        self.pin.set_visible(!is_standard);
        self.pin.set_icon_name(if is_pinned { "starred-symbolic" } else { "non-starred-symbolic" });
        let tip = if is_pinned { "Remove this folder from Places" } else { "Add this folder to Places" };
        self.pin.set_tooltip_text(Some(tip));
        self.pin.update_property(&[gtk::accessible::Property::Label(tip)]);

        // --- what is in it: folders, then documents, each under a heading
        clear(&self.entries);
        let hidden = self.ui.show_hidden();
        let found = list_dir_entries(&dir, hidden);
        if found.is_empty() {
            let empty = hint("This folder has no folders or PDF documents.");
            empty.set_margin_top(ROW_GAP);
            self.entries.append(&empty);
        }
        let folders = found.iter().filter(|(_, is_dir)| *is_dir).count();
        let documents = found.len() - folders;
        for (i, (path, is_dir)) in found.into_iter().enumerate() {
            if i == 0 || i == folders {
                let (title, count) = if is_dir { ("Folders", folders) } else { ("Documents", documents) };
                let heading = caption(&format!("{title} \u{b7} {count}"));
                heading.add_css_class("rl-list-heading");
                self.entries.append(&heading);
            }
            let name = folder_name(&path);
            let row = if is_dir { folder_row(&path, &name, hidden) } else { document_row(&path, &name) };
            row.set_tooltip_text(Some(&path.display().to_string()));
            {
                let this = self.clone();
                let path = path.clone();
                row.connect_clicked(move |_| {
                    if is_dir {
                        this.go(path.clone());
                    } else {
                        this.ui.open_from_browser(&path, false);
                    }
                });
            }
            {
                let this = self.clone();
                let anchor = row.downgrade();
                add_secondary_click(&row, move || {
                    if let Some(anchor) = anchor.upgrade() {
                        show_menu(&anchor, this.entry_menu(anchor.upcast_ref(), &path, is_dir));
                    }
                });
            }
            self.entries.append(&row);
        }
    }

    /// One row of Places. `removable`: a folder the user pinned (the
    /// standard ones stay), so right-clicking offers to take it out again.
    /// A row of the Recent list: opens the file on a click (or goes to its
    /// tab); its right-click menu also opens it in a tab of its own or
    /// beside, or takes it off the list.
    fn recent_row(self: &Rc<Self>, path: &Path) -> gtk::Button {
        let is_inkpdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(FILE_EXTENSION));
        let icon = if is_inkpdf { "document-edit-symbolic" } else { "x-office-document-symbolic" };
        let row = list_row(icon, &folder_name(path));
        // The folder it is in, so that two files of one name tell apart.
        if let (Some(face), Some(folder)) = (row.child().and_downcast::<gtk::Box>(), path.parent()) {
            let place = gtk::Label::new(Some(&place_name(folder)));
            place.add_css_class("rl-meta");
            place.set_ellipsize(gtk::pango::EllipsizeMode::End);
            place.set_max_width_chars(14);
            face.append(&place);
        }
        row.set_tooltip_text(Some(&path.display().to_string()));
        {
            let ui = self.ui.clone();
            let path = path.to_path_buf();
            row.connect_clicked(move |_| ui.open_from_browser(&path, false));
        }
        let ui = self.ui.clone();
        let path = path.to_path_buf();
        let anchor = row.downgrade();
        add_secondary_click(&row, move || {
            let Some(anchor) = anchor.upgrade() else {
                return;
            };
            let item = |action: fn(&WindowUi, &Path)| -> Box<dyn Fn()> {
                let (ui, path) = (ui.clone(), path.clone());
                Box::new(move || action(&ui, &path))
            };
            show_menu(&anchor, vec![
                ("Open in new tab", true, item(|ui, path| ui.open_from_browser(path, true))),
                ("Open beside", true, item(|ui, path| ui.open_beside(path))),
                ("Remove from Recent", true, item(|ui, path| ui.note_recent(path, false))),
            ]);
        });
        row
    }

    fn place_row(self: &Rc<Self>, icon: &str, name: &str, path: &Path, here: Option<&PathBuf>, removable: bool) -> gtk::Button {
        let row = list_row(icon, name);
        row.set_tooltip_text(Some(&path.display().to_string()));
        if here.is_some_and(|here| here == path) {
            row.add_css_class("on");
        }
        {
            let this = self.clone();
            let path = path.to_path_buf();
            row.connect_clicked(move |_| this.go(path.clone()));
        }
        if removable {
            let this = self.clone();
            let path = path.to_path_buf();
            let anchor = row.downgrade();
            add_secondary_click(&row, move || {
                let Some(anchor) = anchor.upgrade() else {
                    return;
                };
                let this = this.clone();
                let path = path.clone();
                show_menu(&anchor, vec![("Remove from Places", true, Box::new(move || this.set_pinned(&path, false)))]);
            });
        }
        row
    }

    /// The right-click menu of a row in the folder list. A folder can be
    /// pinned; a document can be opened in a tab of its own (a plain click
    /// may reuse the current tab), and a PDF can also be inserted into the
    /// document that is open.
    fn entry_menu(self: &Rc<Self>, anchor: &gtk::Widget, path: &Path, is_dir: bool) -> Vec<MenuItem> {
        if is_dir {
            let pinned = self.ui.places().contains(&path.to_path_buf());
            let label = if pinned { "Remove from Places" } else { "Add to Places" };
            let pin = {
                let this = self.clone();
                let path = path.to_path_buf();
                move || this.set_pinned(&path, !pinned)
            };
            let mut items: Vec<MenuItem> = vec![(label, true, Box::new(pin))];
            items.extend(self.create_menu(anchor, path, " here"));
            items.extend(self.change_menu(anchor, path, true));
            return items;
        }

        let open = {
            let ui = self.ui.clone();
            let path = path.to_path_buf();
            move || ui.open_from_browser(&path, true)
        };
        let beside = {
            let ui = self.ui.clone();
            let path = path.to_path_buf();
            move || ui.open_beside(&path)
        };
        let mut items: Vec<MenuItem> =
            vec![("Open in new tab", true, Box::new(open)), ("Open beside", true, Box::new(beside))];
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) {
            for (label, rel) in
                [("Insert above current page", Relative::Before), ("Insert below current page", Relative::After)]
            {
                let ui = self.ui.clone();
                let path = path.to_path_buf();
                items.push((label, true, Box::new(move || ui.insert_pdf(&path, rel))));
            }
        }
        items.extend(self.change_menu(anchor, path, false));
        items
    }

    /// "New folder…" and "New note…" in `dir`, each asking for a name in a
    /// form under `anchor`. `here`: added to the labels in a folder's menu.
    fn create_menu(self: &Rc<Self>, anchor: &gtk::Widget, dir: &Path, here: &str) -> Vec<MenuItem> {
        let (folder_label, note_label) = if here.is_empty() {
            ("New folder\u{2026}", "New note\u{2026}")
        } else {
            ("New folder here\u{2026}", "New note here\u{2026}")
        };
        let folder = {
            let this = self.clone();
            let anchor = anchor.downgrade();
            let dir = dir.to_path_buf();
            move || {
                let Some(anchor) = anchor.upgrade() else { return };
                let place = place_name(&dir);
                let check = {
                    let dir = dir.clone();
                    move |name: &str| {
                        target_path(&dir, name, None, None).map(|_| format!("Made in \u{201c}{place}\u{201d}"))
                    }
                };
                let make = {
                    let this = this.clone();
                    let dir = dir.clone();
                    move |name: &str| {
                        let path = target_path(&dir, name, None, None)?;
                        std::fs::create_dir(&path).map_err(|e| format!("Could not make the folder: {e}"))?;
                        let this = this.clone();
                        glib::idle_add_local_once(move || this.show());
                        Ok(())
                    }
                };
                ask_name(&anchor, "New folder", "Create", "", check, make);
            }
        };
        let note = {
            let this = self.clone();
            let anchor = anchor.downgrade();
            let dir = dir.to_path_buf();
            move || {
                let Some(anchor) = anchor.upgrade() else { return };
                let place = place_name(&dir);
                let check = {
                    let dir = dir.clone();
                    move |name: &str| {
                        target_path(&dir, name, Some(FILE_EXTENSION), None)
                            .map(|path| format!("Saved as {} in \u{201c}{place}\u{201d}", folder_name(&path)))
                    }
                };
                let make = {
                    let this = this.clone();
                    let dir = dir.clone();
                    move |name: &str| {
                        let path = target_path(&dir, name, Some(FILE_EXTENSION), None)?;
                        this.ui.create_note(&path).map_err(|e| format!("Could not make the note: {e:#}"))?;
                        // Opened once the form is gone.
                        let this = this.clone();
                        glib::idle_add_local_once(move || {
                            this.ui.open_from_browser(&path, false);
                            this.show();
                        });
                        Ok(())
                    }
                };
                ask_name(&anchor, "New note", "Create", "", check, make);
            }
        };
        vec![(folder_label, true, Box::new(folder)), (note_label, true, Box::new(note))]
    }

    /// "Rename…" and "Move to Trash" for the entry at `path`. A document
    /// keeps its extension: only the name before it is asked for.
    fn change_menu(self: &Rc<Self>, anchor: &gtk::Widget, path: &Path, is_dir: bool) -> Vec<MenuItem> {
        let rename = {
            let this = self.clone();
            let anchor = anchor.downgrade();
            let path = path.to_path_buf();
            move || {
                let Some(anchor) = anchor.upgrade() else { return };
                let Some(dir) = path.parent().map(Path::to_path_buf) else { return };
                let extension = (!is_dir).then(|| path.extension().map(|e| e.to_string_lossy().into_owned())).flatten();
                let current = if extension.is_some() {
                    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                } else {
                    folder_name(&path)
                };
                let check = {
                    let dir = dir.clone();
                    let path = path.clone();
                    let extension = extension.clone();
                    move |name: &str| {
                        let to = target_path(&dir, name, extension.as_deref(), Some(&path))?;
                        Ok(if is_dir || to == path { String::new() } else { format!("Becomes {}", folder_name(&to)) })
                    }
                };
                let apply = {
                    let this = this.clone();
                    let path = path.clone();
                    move |name: &str| {
                        let to = target_path(&dir, name, extension.as_deref(), Some(&path))?;
                        if to != path {
                            std::fs::rename(&path, &to).map_err(|e| format!("Could not rename it: {e}"))?;
                        }
                        let this = this.clone();
                        let path = path.clone();
                        glib::idle_add_local_once(move || {
                            this.ui.path_moved(&path, &to);
                            this.show();
                        });
                        Ok(())
                    }
                };
                let title = if is_dir { "Rename folder" } else { "Rename document" };
                ask_name(&anchor, title, "Rename", &current, check, apply);
            }
        };
        let trash = {
            let this = self.clone();
            let path = path.to_path_buf();
            move || match gio::File::for_path(&path).trash(None::<&gio::Cancellable>) {
                Ok(()) => {
                    this.ui.path_trashed(&path);
                    this.show();
                }
                Err(e) => this.ui.report_error(&format!("Could not move {} to the trash: {e}", folder_name(&path))),
            }
        };
        vec![("Rename\u{2026}", true, Box::new(rename)), ("Move to Trash", true, Box::new(trash))]
    }
}

/// The path an entry named `name` gets in `dir`, for a new one or for
/// `current` renamed. `extension`: a document's, added unless typed. Err:
/// why the name can't be used, to show under the field.
fn target_path(dir: &Path, name: &str, extension: Option<&str>, current: Option<&Path>) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type a name.".to_string());
    }
    if name.contains(['/', '\0']) {
        return Err("A name can't contain \u{201c}/\u{201d}.".to_string());
    }
    if name == "." || name == ".." {
        return Err("That name can't be used.".to_string());
    }
    let file = match extension {
        Some(ext)
            if !Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) =>
        {
            format!("{name}.{ext}")
        }
        _ => name.to_string(),
    };
    let path = dir.join(&file);
    if current != Some(path.as_path()) && path.symlink_metadata().is_ok() {
        return Err(format!("\u{201c}{file}\u{201d} is already here."));
    }
    Ok(path)
}

/// Pops up a small form under `anchor` asking for a name: `title`, the
/// field (filled with `text`, all of it selected), a line under it and the
/// buttons. The line says what `check` makes of the name as it is typed -
/// where it will go, or why it can't be used, and then `action` can't be
/// pressed. Enter or `action` runs `apply`; its error is shown in the line,
/// else the form closes.
fn ask_name(
    anchor: &gtk::Widget,
    title: &str,
    action: &str,
    text: &str,
    check: impl Fn(&str) -> Result<String, String> + 'static,
    apply: impl Fn(&str) -> Result<(), String> + 'static,
) {
    let heading = gtk::Label::new(Some(title));
    heading.set_xalign(0.0);
    heading.add_css_class("rl-form-title");
    let entry = gtk::Entry::builder().text(text).width_chars(26).build();
    entry.add_css_class("rl-entry");
    entry.update_property(&[gtk::accessible::Property::Label("Name")]);
    let line = gtk::Label::new(None);
    line.set_xalign(0.0);
    line.set_wrap(true);
    line.set_max_width_chars(30);
    line.add_css_class("rl-hint");
    let cancel = outline_button("Cancel");
    let confirm = text_button(action);
    confirm.add_css_class("rl-accent");
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.append(&cancel);
    buttons.append(&confirm);
    let form = gtk::Box::new(gtk::Orientation::Vertical, 10);
    form.add_css_class("rl-form");
    form.append(&heading);
    form.append(&entry);
    form.append(&line);
    form.append(&buttons);

    let popover = gtk::Popover::builder().child(&form).autohide(true).has_arrow(false).build();
    popover.add_css_class("rl-menu");
    popover.set_parent(anchor);
    popover.connect_closed(|p| p.unparent());

    let check = Rc::new(check);
    let show_check = {
        let check = check.clone();
        let line = line.clone();
        let confirm = confirm.clone();
        move |name: &str| {
            // Nothing typed yet is no mistake to point out.
            if name.trim().is_empty() {
                show_verdict(&line, Ok(""));
                confirm.set_sensitive(false);
                return;
            }
            let verdict = check(name);
            show_verdict(&line, verdict.as_ref().map(String::as_str).map_err(String::as_str));
            confirm.set_sensitive(verdict.is_ok());
        }
    };
    show_check(text);
    entry.connect_changed(move |entry| show_check(&entry.text()));
    let submit = {
        let popover = popover.clone();
        let entry = entry.clone();
        let line = line.clone();
        move || {
            let name = entry.text().to_string();
            if check(&name).is_err() {
                return;
            }
            match apply(&name) {
                Ok(()) => popover.popdown(),
                Err(e) => show_verdict(&line, Err(&e)),
            }
        }
    };
    let submit = Rc::new(submit);
    {
        let submit = submit.clone();
        entry.connect_activate(move |_| submit());
    }
    confirm.connect_clicked(move |_| submit());
    {
        let popover = popover.clone();
        cancel.connect_clicked(move |_| popover.popdown());
    }
    popover.popup();
    entry.grab_focus();
    entry.select_region(0, -1);
}

/// Shows under a name field where the entry will go, or what is wrong.
fn show_verdict(line: &gtk::Label, verdict: Result<&str, &str>) {
    match verdict {
        Ok(note) => {
            line.remove_css_class("rl-error");
            line.set_text(note);
        }
        Err(problem) => {
            line.add_css_class("rl-error");
            line.set_text(problem);
        }
    }
    line.set_visible(!line.text().is_empty());
}

/// A folder in the list: its name, how much is in it, and an arrow that
/// says a click goes into it.
fn folder_row(path: &Path, name: &str, show_hidden: bool) -> gtk::Button {
    let count = count_dir_entries(path, show_hidden);
    let meta = match count {
        0 => "Empty".to_string(),
        1 => "1 item".to_string(),
        n => format!("{n} items"),
    };
    entry_row("folder-symbolic", "rl-folder", name, &[meta], true)
}

/// A document in the list: its name, its type and when it last changed.
fn document_row(path: &Path, name: &str) -> gtk::Button {
    let is_inkpdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case(FILE_EXTENSION));
    let (icon, kind) = if is_inkpdf { ("document-edit-symbolic", "INKPDF") } else { ("x-office-document-symbolic", "PDF") };
    let mut meta = vec![kind.to_string()];
    if let Some(changed) = modified_label(path) {
        meta.push(changed);
    }
    entry_row(icon, "rl-document", name, &meta, false)
}

/// One row of the folder list. `meta`: muted details on the right - the
/// first of a document's is its type, shown as a small badge.
fn entry_row(icon: &str, class: &str, name: &str, meta: &[String], opens_folder: bool) -> gtk::Button {
    let image = gtk::Image::from_icon_name(icon);
    image.add_css_class("rl-entry-icon");
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    label.add_css_class("rl-entry-name");
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    face.append(&image);
    face.append(&label);
    for (i, text) in meta.iter().enumerate() {
        let detail = gtk::Label::new(Some(text));
        detail.add_css_class(if i == 0 && !opens_folder { "rl-badge" } else { "rl-meta" });
        detail.set_valign(gtk::Align::Center);
        face.append(&detail);
    }
    if opens_folder {
        let arrow = gtk::Image::from_icon_name("go-next-symbolic");
        arrow.add_css_class("rl-entry-arrow");
        face.append(&arrow);
    }
    let button = gtk::Button::builder().child(&face).focus_on_click(false).build();
    button.add_css_class("rl-btn");
    button.add_css_class("rl-row");
    button.add_css_class(class);
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

/// When `path` last changed, short: the time if today, else the date.
fn modified_label(path: &Path) -> Option<String> {
    let changed = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = changed.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let then = glib::DateTime::from_unix_local(secs as i64).ok()?;
    let now = glib::DateTime::now_local().ok()?;
    let format = if then.ymd() == now.ymd() {
        "%H:%M"
    } else if then.year() == now.year() {
        "%-d %b"
    } else {
        "%-d %b %Y"
    };
    then.format(format).ok().map(|s| s.to_string())
}

/// The path to `dir` as (name, folder) steps: from Home when `dir` is
/// inside it, else from the file system root - "/", or on Windows the
/// drive ("D:\\").
fn crumbs(dir: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    let (mut trail, rest) = match dir.strip_prefix(home) {
        Ok(rest) => (vec![("Home".to_string(), home.to_path_buf())], rest.to_path_buf()),
        Err(_) => {
            let root: PathBuf = dir
                .components()
                .take_while(|part| matches!(part, std::path::Component::Prefix(_) | std::path::Component::RootDir))
                .collect();
            let rest = dir.strip_prefix(&root).unwrap_or(dir).to_path_buf();
            (vec![(root.display().to_string(), root)], rest)
        }
    };
    let mut at = trail[0].1.clone();
    for part in rest.components() {
        at.push(part);
        trail.push((part.as_os_str().to_string_lossy().into_owned(), at.clone()));
    }
    trail
}

/// The place `dir` is in: the place itself, or the deepest one it is
/// inside of.
fn enclosing_place<'a>(places: impl Iterator<Item = &'a PathBuf>, dir: &Path) -> Option<PathBuf> {
    places.filter(|place| dir.starts_with(place)).max_by_key(|place| place.components().count()).cloned()
}

fn clear(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// What a folder is called where it is named to the user: Home for the
/// home folder (as in the path above the list), else its name.
fn place_name(dir: &Path) -> String {
    if dir == glib::home_dir() { "Home".to_string() } else { folder_name(dir) }
}

/// The last component of `path` for display; the whole path if it has none
/// (the file system root).
fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// The places every user has: Home, and Documents and Downloads where the
/// system knows them and they exist; on Windows also the drives. (icon,
/// name, folder)
fn standard_places() -> Vec<(&'static str, String, PathBuf)> {
    let home = glib::home_dir();
    let mut places = vec![("user-home-symbolic", "Home".to_string(), home.clone())];
    let special = [
        ("folder-documents-symbolic", "Documents", glib::UserDirectory::Documents),
        ("folder-download-symbolic", "Downloads", glib::UserDirectory::Downloads),
    ];
    for (icon, name, which) in special {
        if let Some(path) = glib::user_special_dir(which)
            && path != home
            && path.is_dir()
        {
            places.push((icon, name.to_string(), path));
        }
    }
    #[cfg(windows)]
    for drive in drives() {
        let name = format!("Drive {}", drive.display().to_string().trim_end_matches('\\'));
        places.push(("drive-harddisk-symbolic", name, drive));
    }
    places
}

/// The drives worth listing - fixed, removable (USB sticks) and network
/// ones - as their roots ("C:\\"). Told from what Windows knows of them,
/// without touching a drive (an empty card reader would take its time).
#[cfg(windows)]
fn drives() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    // GetDriveTypeW's DRIVE_REMOVABLE, DRIVE_FIXED and DRIVE_REMOTE.
    const SHOWN: [u32; 3] = [2, 3, 4];
    // SAFETY: takes no arguments, returns a bit per drive letter.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", char::from(b'A' + i));
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated wide string that outlives the call.
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            SHOWN.contains(&kind).then(|| PathBuf::from(root))
        })
        .collect()
}

/// Lists `dir`'s entries for the browser: directories first, then
/// `.pdf`/`.inkpdf` files (other files are hidden), both alphabetical.
/// Hidden entries (names starting with a dot) only with `show_hidden`.
fn list_dir_entries(dir: &std::path::Path, show_hidden: bool) -> Vec<(PathBuf, bool)> {
    let mut found: Vec<(PathBuf, bool)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| Some((entry.path(), shown_entry(&entry, show_hidden)?)))
        .collect();
    found.sort_by(|(a, a_dir), (b, b_dir)| b_dir.cmp(a_dir).then_with(|| a.file_name().cmp(&b.file_name())));
    found
}

/// How many entries `list_dir_entries` would list, without listing them.
fn count_dir_entries(dir: &std::path::Path, show_hidden: bool) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| shown_entry(entry, show_hidden).is_some())
        .count()
}

/// Whether the browser shows `entry`, and if so whether as a folder:
/// folders (also behind a link) and `.pdf`/`.inkpdf` files. Told from the
/// directory listing itself - only a link is followed to see what it is.
fn shown_entry(entry: &std::fs::DirEntry, show_hidden: bool) -> Option<bool> {
    let name = entry.file_name();
    if !show_hidden && (name.as_encoded_bytes().starts_with(b".") || hidden_by_windows(entry)) {
        return None;
    }
    let kind = entry.file_type().ok()?;
    if kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()) {
        return Some(true);
    }
    let is_doc = Path::new(&name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf") || ext.eq_ignore_ascii_case(FILE_EXTENSION));
    is_doc.then_some(false)
}

/// Whether Windows marks `entry` hidden or as part of the system (as it
/// does AppData or desktop.ini). On Windows a directory listing already
/// carries the attributes, so this costs no extra look at the disk.
#[cfg(windows)]
fn hidden_by_windows(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
    entry.metadata().is_ok_and(|m| m.file_attributes() & (0x2 | 0x4) != 0)
}

#[cfg(not(windows))]
fn hidden_by_windows(_entry: &std::fs::DirEntry) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crumbs_start_at_home_inside_it() {
        let trail = crumbs(Path::new("/home/me/Uni/Analysis"), Path::new("/home/me"));
        let names: Vec<&str> = trail.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Home", "Uni", "Analysis"]);
        assert_eq!(trail[1].1, PathBuf::from("/home/me/Uni"));
    }

    #[test]
    fn crumbs_start_at_the_root_outside_home() {
        let trail = crumbs(Path::new("/mnt/usb"), Path::new("/home/me"));
        let names: Vec<&str> = trail.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["/", "mnt", "usb"]);
        assert_eq!(crumbs(Path::new("/"), Path::new("/home/me")).len(), 1);
    }

    #[test]
    fn the_deepest_enclosing_place_is_marked() {
        let places = [PathBuf::from("/home/me"), PathBuf::from("/home/me/Documents")];
        let here = |dir: &str| enclosing_place(places.iter(), Path::new(dir));
        assert_eq!(here("/home/me/Documents/Uni"), Some(places[1].clone()));
        assert_eq!(here("/home/me/Music"), Some(places[0].clone()));
        assert_eq!(here("/home/me/DocumentsOld"), Some(places[0].clone()));
        assert_eq!(here("/tmp"), None);
    }

    #[test]
    #[cfg(unix)]
    fn list_dir_entries_shows_dirs_and_pdf_inkpdf_only() {
        let root = std::env::temp_dir().join(format!("inkpdf-browser-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("zsubdir")).unwrap();
        std::fs::create_dir_all(root.join("asubdir")).unwrap();
        std::fs::write(root.join("notes.pdf"), b"").unwrap();
        std::fs::write(root.join("doc.inkpdf"), b"").unwrap();
        std::fs::write(root.join("ignore.txt"), b"").unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join(".secret.pdf"), b"").unwrap();
        // Links count as what they lead to.
        std::os::unix::fs::symlink(root.join("asubdir"), root.join("linked")).unwrap();
        std::os::unix::fs::symlink(root.join("notes.pdf"), root.join("linked.pdf")).unwrap();
        std::os::unix::fs::symlink(root.join("ignore.txt"), root.join("linked.txt")).unwrap();
        let counts = (count_dir_entries(&root, false), count_dir_entries(&root, true));

        let names = |show_hidden: bool| -> Vec<String> {
            list_dir_entries(&root, show_hidden)
                .iter()
                .map(|(p, is_dir)| format!("{}{}", p.file_name().unwrap().to_string_lossy(), if *is_dir { "/" } else { "" }))
                .collect()
        };
        let (shown, all) = (names(false), names(true));

        std::fs::remove_dir_all(&root).ok();

        // Dirs first (alphabetical), then only the pdf/inkpdf files (alphabetical).
        assert_eq!(shown, vec!["asubdir/", "linked/", "zsubdir/", "doc.inkpdf", "linked.pdf", "notes.pdf"]);
        assert_eq!(
            all,
            vec![".hidden/", "asubdir/", "linked/", "zsubdir/", ".secret.pdf", "doc.inkpdf", "linked.pdf", "notes.pdf"]
        );
        assert_eq!(counts, (shown.len(), all.len()));
    }

    #[test]
    fn a_name_is_checked_and_a_note_gets_its_extension() {
        let root = std::env::temp_dir().join(format!("inkpdf-name-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("Klausur")).unwrap();
        std::fs::write(root.join("VL3.inkpdf"), b"").unwrap();
        std::fs::write(root.join("Skript.pdf"), b"").unwrap();
        let ink = Some(FILE_EXTENSION);

        let new_note = target_path(&root, "  VL4  ", ink, None);
        let typed_extension = target_path(&root, "VL4.INKPDF", ink, None);
        let taken_note = target_path(&root, "VL3", ink, None);
        let taken_folder = target_path(&root, "Klausur", None, None);
        let empty = target_path(&root, "   ", None, None);
        let slash = target_path(&root, "a/b", None, None);
        let dots = target_path(&root, "..", None, None);
        // Renaming to its own name, or keeping the extension, is no clash.
        let same = target_path(&root, "Skript", Some("pdf"), Some(&root.join("Skript.pdf")));
        let renamed = target_path(&root, "Skript 2", Some("pdf"), Some(&root.join("Skript.pdf")));
        std::fs::remove_dir_all(&root).ok();

        assert_eq!(new_note, Ok(root.join("VL4.inkpdf")));
        assert_eq!(typed_extension, Ok(root.join("VL4.INKPDF")));
        assert!(taken_note.unwrap_err().contains("VL3.inkpdf"));
        assert!(taken_folder.is_err());
        assert!(empty.is_err() && slash.is_err() && dots.is_err());
        assert_eq!(same, Ok(root.join("Skript.pdf")));
        assert_eq!(renamed, Ok(root.join("Skript 2.pdf")));
    }
}
