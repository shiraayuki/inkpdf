//! A small embedded file browser, the "Files" tab of the sidebar: shortcuts
//! to the folders the user keeps their documents in ("Places"), and below
//! them the current folder - pick a `.pdf`/`.inkpdf` file and it opens
//! straight into a tab, no dialog.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::engine::document::FILE_EXTENSION;
use crate::ui::canvas::Relative;
use crate::ui::widgets::{ROW_GAP, hint, icon_button, list_row, section, tab_column};
use crate::ui::window::{MenuItem, WindowUi, add_secondary_click, show_menu};

pub struct FileBrowser {
    /// The browser itself; `ui::sidebar` puts it in its "Files" tab.
    pub widget: gtk::Box,
}

/// The browser's widgets and state, shared by all of its handlers.
struct Browser {
    ui: WindowUi,
    dir: RefCell<PathBuf>,
    /// The "Places" rows: the standard folders, then the pinned ones.
    places: gtk::Box,
    /// The current folder's rows.
    entries: gtk::Box,
    path_label: gtk::Label,
    up: gtk::Button,
    /// Pins the current folder to Places, or unpins it.
    pin: gtk::Button,
}

impl FileBrowser {
    pub fn new(ui: &WindowUi) -> Self {
        let places = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let places_section = section("Places");
        places_section.append(&places);

        let path_label = gtk::Label::builder().xalign(0.0).hexpand(true).build();
        path_label.add_css_class("rl-title");
        path_label.set_ellipsize(gtk::pango::EllipsizeMode::Start);

        let up = icon_button("go-up-symbolic", "Up one folder");
        up.add_css_class("rl-small");
        up.set_valign(gtk::Align::Center);
        let pin = icon_button("non-starred-symbolic", "Add this folder to Places");
        pin.add_css_class("rl-small");
        pin.set_valign(gtk::Align::Center);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, ROW_GAP);
        header.append(&up);
        header.append(&path_label);
        header.append(&pin);

        let entries = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&entries)
            .build();

        let folder_section = section("Folder");
        folder_section.set_vexpand(true);
        folder_section.append(&header);
        folder_section.append(&scroller);

        let widget = tab_column();
        widget.append(&places_section);
        widget.append(&folder_section);

        let browser = Rc::new(Browser {
            ui: ui.clone(),
            dir: RefCell::new(glib::home_dir()),
            places,
            entries,
            path_label,
            up,
            pin,
        });
        {
            let this = browser.clone();
            browser.up.connect_clicked(move |_| {
                let parent = this.dir.borrow().parent().map(Path::to_path_buf);
                if let Some(parent) = parent {
                    this.go(parent);
                }
            });
        }
        {
            let this = browser.clone();
            browser.pin.connect_clicked(move |_| {
                let dir = this.dir.borrow().clone();
                let pinned = this.ui.places().contains(&dir);
                this.set_pinned(&dir, !pinned);
            });
        }
        browser.show();

        Self { widget }
    }
}

impl Browser {
    /// Makes `dir` the folder on show.
    fn go(self: &Rc<Self>, dir: PathBuf) {
        *self.dir.borrow_mut() = dir;
        self.show();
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

        // --- Places: the standard folders, then the pinned ones.
        clear(&self.places);
        for (icon, name, path) in &standard {
            self.places.append(&self.place_row(icon, name, path, &dir, false));
        }
        for path in pinned.iter().filter(|p| standard.iter().all(|(_, _, s)| s != *p)) {
            self.places.append(&self.place_row("folder-symbolic", &folder_name(path), path, &dir, true));
        }

        // --- the folder itself
        self.path_label.set_text(&folder_name(&dir));
        self.path_label.set_tooltip_text(Some(&dir.display().to_string()));
        self.up.set_sensitive(dir.parent().is_some());
        let is_standard = standard.iter().any(|(_, _, s)| *s == dir);
        let is_pinned = pinned.contains(&dir);
        self.pin.set_visible(!is_standard);
        self.pin.set_icon_name(if is_pinned { "starred-symbolic" } else { "non-starred-symbolic" });
        let tip = if is_pinned { "Remove this folder from Places" } else { "Add this folder to Places" };
        self.pin.set_tooltip_text(Some(tip));
        self.pin.update_property(&[gtk::accessible::Property::Label(tip)]);

        clear(&self.entries);
        let found = list_dir_entries(&dir);
        if found.is_empty() {
            let empty = hint("No folders or PDF documents here.");
            empty.set_margin_top(ROW_GAP);
            self.entries.append(&empty);
        }
        for (path, is_dir) in found {
            let name = folder_name(&path);
            let row = list_row(if is_dir { "folder-symbolic" } else { "x-office-document-symbolic" }, &name);
            row.set_tooltip_text(Some(&name));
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
                        show_menu(&anchor, this.entry_menu(&path, is_dir));
                    }
                });
            }
            self.entries.append(&row);
        }
    }

    /// One row of Places. `removable`: a folder the user pinned (the
    /// standard ones stay), so right-clicking offers to take it out again.
    fn place_row(self: &Rc<Self>, icon: &str, name: &str, path: &Path, current: &Path, removable: bool) -> gtk::Button {
        let row = list_row(icon, name);
        row.set_tooltip_text(Some(&path.display().to_string()));
        if path == current {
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
    fn entry_menu(self: &Rc<Self>, path: &Path, is_dir: bool) -> Vec<MenuItem> {
        if is_dir {
            let pinned = self.ui.places().contains(&path.to_path_buf());
            let this = self.clone();
            let path = path.to_path_buf();
            let label = if pinned { "Remove from Places" } else { "Add to Places" };
            return vec![(label, true, Box::new(move || this.set_pinned(&path, !pinned)))];
        }

        let open = {
            let ui = self.ui.clone();
            let path = path.to_path_buf();
            move || ui.open_from_browser(&path, true)
        };
        let mut items: Vec<MenuItem> = vec![("Open in new tab", true, Box::new(open))];
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) {
            for (label, rel) in
                [("Insert above current page", Relative::Before), ("Insert below current page", Relative::After)]
            {
                let ui = self.ui.clone();
                let path = path.to_path_buf();
                items.push((label, true, Box::new(move || ui.insert_pdf(&path, rel))));
            }
        }
        items
    }
}

fn clear(list: &gtk::Box) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// The last component of `path` for display; the whole path if it has none
/// (the file system root).
fn folder_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// The places every user has: Home, and Documents and Downloads where the
/// system knows them and they exist. (icon, name, folder)
fn standard_places() -> Vec<(&'static str, &'static str, PathBuf)> {
    let home = glib::home_dir();
    let mut places = vec![("user-home-symbolic", "Home", home.clone())];
    let special = [
        ("folder-documents-symbolic", "Documents", glib::UserDirectory::Documents),
        ("folder-download-symbolic", "Downloads", glib::UserDirectory::Downloads),
    ];
    for (icon, name, which) in special {
        if let Some(path) = glib::user_special_dir(which)
            && path != home
            && path.is_dir()
        {
            places.push((icon, name, path));
        }
    }
    places
}

/// Lists `dir`'s entries for the browser: directories first, then
/// `.pdf`/`.inkpdf` files (other files are hidden), both alphabetical.
fn list_dir_entries(dir: &std::path::Path) -> Vec<(PathBuf, bool)> {
    let mut found: Vec<(PathBuf, bool)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                return Some((path, true));
            }
            let is_doc = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf") || ext.eq_ignore_ascii_case(FILE_EXTENSION));
            is_doc.then_some((path, false))
        })
        .collect();
    found.sort_by(|(a, a_dir), (b, b_dir)| b_dir.cmp(a_dir).then_with(|| a.file_name().cmp(&b.file_name())));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_dir_entries_shows_dirs_and_pdf_inkpdf_only() {
        let root = std::env::temp_dir().join(format!("inkpdf-browser-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("zsubdir")).unwrap();
        std::fs::create_dir_all(root.join("asubdir")).unwrap();
        std::fs::write(root.join("notes.pdf"), b"").unwrap();
        std::fs::write(root.join("doc.inkpdf"), b"").unwrap();
        std::fs::write(root.join("ignore.txt"), b"").unwrap();

        let found = list_dir_entries(&root);
        let names: Vec<String> =
            found.iter().map(|(p, is_dir)| format!("{}{}", p.file_name().unwrap().to_string_lossy(), if *is_dir { "/" } else { "" })).collect();

        std::fs::remove_dir_all(&root).ok();

        // Dirs first (alphabetical), then only the pdf/inkpdf files (alphabetical).
        assert_eq!(names, vec!["asubdir/", "zsubdir/", "doc.inkpdf", "notes.pdf"]);
    }
}
