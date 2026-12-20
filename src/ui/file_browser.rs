//! A small embedded file browser, the "Files" tab of the sidebar: shortcuts
//! to the folders the user keeps their documents in ("Places"), and below
//! them the current folder - a clickable path ("Home > Uni > Analysis")
//! that says where you are, then its folders and its documents in two
//! groups. Pick a `.pdf`/`.inkpdf` file and it opens straight into a tab,
//! no dialog.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::engine::document::FILE_EXTENSION;
use crate::ui::canvas::Relative;
use crate::ui::widgets::{ROW_GAP, caption, hint, icon_button, list_row, section, tab_column};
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
    /// The path to the current folder, one button per folder on the way.
    crumbs: gtk::Box,
    crumbs_scroller: gtk::ScrolledWindow,
    /// Back to the folder shown before this one.
    back: gtk::Button,
    /// The folders shown before the current one, most recent last.
    history: RefCell<Vec<PathBuf>>,
    /// Pins the current folder to Places, or unpins it.
    pin: gtk::Button,
}

impl FileBrowser {
    pub fn new(ui: &WindowUi) -> Self {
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

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        header.add_css_class("rl-location");
        header.append(&back);
        header.append(&crumbs_scroller);
        header.append(&pin);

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
        widget.append(&places_section);
        widget.append(&folder_section);

        let browser = Rc::new(Browser {
            ui: ui.clone(),
            dir: RefCell::new(glib::home_dir()),
            places,
            entries,
            crumbs,
            crumbs_scroller,
            back,
            history: RefCell::new(Vec::new()),
            pin,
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
                        show_menu(&anchor, this.entry_menu(&path, is_dir));
                    }
                });
            }
            self.entries.append(&row);
        }
    }

    /// One row of Places. `removable`: a folder the user pinned (the
    /// standard ones stay), so right-clicking offers to take it out again.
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
        items
    }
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
/// inside it, else from the file system root.
fn crumbs(dir: &Path, home: &Path) -> Vec<(String, PathBuf)> {
    let (mut trail, rest) = match dir.strip_prefix(home) {
        Ok(rest) => (vec![("Home".to_string(), home.to_path_buf())], rest.to_path_buf()),
        Err(_) => (vec![("/".to_string(), PathBuf::from("/"))], dir.strip_prefix("/").unwrap_or(dir).to_path_buf()),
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
    if !show_hidden && name.as_encoded_bytes().starts_with(b".") {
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
}
