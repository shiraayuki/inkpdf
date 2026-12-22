//! Keyboard shortcuts: what can have one, the defaults, and the user's
//! changes to them. Shortcuts are written the way GTK writes accelerators
//! ("<Control><Shift>s", "p"); a command may have several.
//!
//! Window commands (open, save, ...) become application accelerators.
//! Undo, redo and zoom are handled by the canvas, and the tool keys by the
//! canvas's overlay - so a tool's single letter never fires while typing in
//! a text box or the search field.

use std::collections::BTreeMap;

use gtk::gdk;

/// Everything that can have a shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    Open,
    Save,
    SaveAs,
    ExportPdf,
    InsertPdf,
    Settings,
    Find,
    Present,
    Undo,
    Redo,
    Duplicate,
    ToFront,
    ToBack,
    ZoomIn,
    ZoomOut,
    WholePage,
    FitWidth,
    GoToPage,
    NewTab,
    CloseTab,
    Select,
    Pen,
    Highlighter,
    Eraser,
    Shapes,
    Text,
    Image,
}

/// How a command is shown in Settings and stored.
pub struct CommandInfo {
    pub command: Command,
    /// Its key in the settings file; for window commands also the action name.
    pub id: &'static str,
    pub label: &'static str,
    pub defaults: &'static [&'static str],
}

/// Every command, tools first, in the order Settings lists them.
pub const COMMANDS: [CommandInfo; 27] = [
    CommandInfo { command: Command::Select, id: "select", label: "Select", defaults: &["s"] },
    CommandInfo { command: Command::Pen, id: "pen", label: "Pen", defaults: &["p"] },
    CommandInfo { command: Command::Highlighter, id: "highlighter", label: "Highlighter", defaults: &["h"] },
    CommandInfo { command: Command::Eraser, id: "eraser", label: "Eraser", defaults: &["e"] },
    CommandInfo { command: Command::Shapes, id: "shapes", label: "Shapes", defaults: &["r"] },
    CommandInfo { command: Command::Text, id: "text", label: "Text", defaults: &["t"] },
    CommandInfo { command: Command::Image, id: "image", label: "Image", defaults: &["i"] },
    CommandInfo { command: Command::Undo, id: "undo", label: "Undo", defaults: &["<Control>z"] },
    CommandInfo { command: Command::Redo, id: "redo", label: "Redo", defaults: &["<Control>y", "<Control><Shift>z"] },
    CommandInfo { command: Command::Duplicate, id: "duplicate", label: "Duplicate", defaults: &["<Control>d"] },
    CommandInfo { command: Command::ToFront, id: "to-front", label: "Bring to front", defaults: &["Home"] },
    CommandInfo { command: Command::ToBack, id: "to-back", label: "Send to back", defaults: &["End"] },
    CommandInfo {
        command: Command::ZoomIn,
        id: "zoom-in",
        label: "Zoom in",
        defaults: &["<Control>plus", "<Control>equal", "<Control>KP_Add"],
    },
    CommandInfo {
        command: Command::ZoomOut,
        id: "zoom-out",
        label: "Zoom out",
        defaults: &["<Control>minus", "<Control>KP_Subtract"],
    },
    CommandInfo {
        command: Command::WholePage,
        id: "whole-page",
        label: "Whole page",
        defaults: &["<Control>0", "<Control>KP_0"],
    },
    CommandInfo { command: Command::FitWidth, id: "fit-width", label: "Fit width", defaults: &["<Control>2"] },
    CommandInfo { command: Command::GoToPage, id: "go-to-page", label: "Go to page", defaults: &["<Control>g"] },
    CommandInfo { command: Command::Find, id: "find", label: "Find", defaults: &["<Control>f"] },
    CommandInfo { command: Command::Present, id: "present", label: "Present", defaults: &["F5"] },
    CommandInfo { command: Command::NewTab, id: "new-tab", label: "New tab", defaults: &["<Control>t"] },
    CommandInfo { command: Command::CloseTab, id: "close-tab", label: "Close tab", defaults: &["<Control>w"] },
    CommandInfo { command: Command::Open, id: "open", label: "Open", defaults: &["<Control>o"] },
    CommandInfo { command: Command::Save, id: "save", label: "Save", defaults: &["<Control>s"] },
    CommandInfo { command: Command::SaveAs, id: "save-as", label: "Save as", defaults: &["<Control><Shift>s"] },
    CommandInfo { command: Command::ExportPdf, id: "export-pdf", label: "Export PDF", defaults: &["<Control>e"] },
    CommandInfo { command: Command::InsertPdf, id: "insert-pdf", label: "Insert PDF", defaults: &[] },
    CommandInfo { command: Command::Settings, id: "settings", label: "Settings", defaults: &["<Control>comma"] },
];

/// The tool commands, in tool rail order.
pub const TOOLS: [Command; 7] =
    [Command::Select, Command::Pen, Command::Highlighter, Command::Eraser, Command::Shapes, Command::Text, Command::Image];

/// The window commands: application accelerators on `win.<id>`.
pub const WINDOW_COMMANDS: [Command; 11] = [
    Command::NewTab,
    Command::CloseTab,
    Command::Open,
    Command::Save,
    Command::SaveAs,
    Command::ExportPdf,
    Command::InsertPdf,
    Command::Settings,
    Command::Find,
    Command::GoToPage,
    Command::Present,
];

pub fn info(command: Command) -> &'static CommandInfo {
    COMMANDS.iter().find(|i| i.command == command).expect("every command is listed")
}

/// The shortcuts in force: the defaults, with the user's changes (by
/// command id) over them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keymap {
    changed: BTreeMap<String, Vec<String>>,
}

impl Keymap {
    /// A keymap with the user's changes, as stored in the settings file.
    /// Changes to commands that no longer exist are dropped, and a command
    /// that came with a later version leaves its default to the one the
    /// user gave that shortcut to.
    pub fn with_changes(changed: BTreeMap<String, Vec<String>>) -> Self {
        let mut changed: BTreeMap<_, _> =
            changed.into_iter().filter(|(id, _)| COMMANDS.iter().any(|i| i.id == id)).collect();
        let taken: Vec<_> = changed.values().flatten().filter_map(|accel| parse(accel)).collect();
        for info in COMMANDS.iter().filter(|i| !changed.contains_key(i.id)).collect::<Vec<_>>() {
            let free: Vec<String> =
                info.defaults.iter().filter(|a| parse(a).is_none_or(|a| !taken.contains(&a))).map(|a| a.to_string()).collect();
            if free.len() != info.defaults.len() {
                changed.insert(info.id.to_string(), free);
            }
        }
        Self { changed }
    }

    /// The user's changes, for the settings file.
    pub fn changes(&self) -> &BTreeMap<String, Vec<String>> {
        &self.changed
    }

    /// The shortcuts of `command`.
    pub fn accels(&self, command: Command) -> Vec<String> {
        let info = info(command);
        match self.changed.get(info.id) {
            Some(accels) => accels.clone(),
            None => info.defaults.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Gives `command` the one shortcut `accel` (none for `None`). A command
    /// that had the same shortcut loses it.
    pub fn set(&mut self, command: Command, accel: Option<&str>) {
        if let Some(accel) = accel
            && let Some(wanted) = parse(accel)
        {
            for other in COMMANDS.iter().filter(|i| i.command != command) {
                let had = self.accels(other.command);
                let kept: Vec<String> = had.iter().filter(|a| parse(a) != Some(wanted)).cloned().collect();
                if kept.len() != had.len() {
                    self.put(other.command, kept);
                }
            }
        }
        self.put(command, accel.map(|a| vec![a.to_string()]).unwrap_or_default());
    }

    /// Back to the default shortcuts.
    pub fn reset(&mut self) {
        self.changed.clear();
    }

    /// Whether the key press (`key`, `mods`) is one of `command`'s shortcuts.
    pub fn matches(&self, command: Command, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        self.accels(command).iter().any(|accel| accel_matches(accel, key, mods))
    }

    /// The first of `commands` the key press (`key`, `mods`) is a shortcut of.
    pub fn find(&self, commands: &[Command], key: gdk::Key, mods: gdk::ModifierType) -> Option<Command> {
        commands.iter().copied().find(|&command| self.matches(command, key, mods))
    }

    fn put(&mut self, command: Command, accels: Vec<String>) {
        let info = info(command);
        let is_default = accels.iter().map(String::as_str).eq(info.defaults.iter().copied());
        if is_default {
            self.changed.remove(info.id);
        } else {
            self.changed.insert(info.id.to_string(), accels);
        }
    }
}

/// The modifiers a shortcut can use.
fn shortcut_mods(mods: gdk::ModifierType) -> gdk::ModifierType {
    mods & (gdk::ModifierType::CONTROL_MASK
        | gdk::ModifierType::SHIFT_MASK
        | gdk::ModifierType::ALT_MASK
        | gdk::ModifierType::SUPER_MASK)
}

/// Reads a shortcut as GTK writes accelerators ("<Control><Shift>s"): its
/// key (lower case) and modifiers. (GTK's own parser needs a display.)
pub fn parse(accel: &str) -> Option<(gdk::Key, gdk::ModifierType)> {
    let mut mods = gdk::ModifierType::empty();
    let mut rest = accel.trim();
    while let Some(after) = rest.strip_prefix('<') {
        let (name, tail) = after.split_once('>')?;
        mods |= match name.to_ascii_lowercase().as_str() {
            "control" | "ctrl" | "primary" => gdk::ModifierType::CONTROL_MASK,
            "shift" => gdk::ModifierType::SHIFT_MASK,
            "alt" | "mod1" => gdk::ModifierType::ALT_MASK,
            "super" => gdk::ModifierType::SUPER_MASK,
            _ => return None,
        };
        rest = tail;
    }
    let key = gdk::Key::from_name(rest)?;
    Some((key.to_lower(), mods))
}

/// Writes the key press (`key`, `mods`) as a shortcut; `None` for a lone
/// modifier key, which is no shortcut by itself.
pub fn accel_name(key: gdk::Key, mods: gdk::ModifierType) -> Option<String> {
    let key = key.to_lower();
    let lone_modifier = matches!(
        key,
        gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::Meta_L
            | gdk::Key::Meta_R
            | gdk::Key::ISO_Level3_Shift
    );
    if lone_modifier {
        return None;
    }
    let mods = shortcut_mods(mods);
    let mut name = String::new();
    for (mask, text) in [
        (gdk::ModifierType::CONTROL_MASK, "<Control>"),
        (gdk::ModifierType::SHIFT_MASK, "<Shift>"),
        (gdk::ModifierType::ALT_MASK, "<Alt>"),
        (gdk::ModifierType::SUPER_MASK, "<Super>"),
    ] {
        if mods.contains(mask) {
            name.push_str(text);
        }
    }
    name.push_str(&key.name()?);
    Some(name)
}

/// Whether the key press (`key`, `mods`) is the shortcut `accel`. A Shift
/// that only picks a symbol (Ctrl+Shift+= typing "+") counts as part of
/// the key rather than as a modifier of its own.
fn accel_matches(accel: &str, key: gdk::Key, mods: gdk::ModifierType) -> bool {
    let Some((want_key, want_mods)) = parse(accel) else {
        return false;
    };
    let (key, mods) = (key.to_lower(), shortcut_mods(mods));
    if key != want_key {
        return false;
    }
    let is_letter = key.to_unicode().is_some_and(char::is_alphabetic);
    mods == want_mods || (!is_letter && mods - gdk::ModifierType::SHIFT_MASK == want_mods)
}

/// How a command's shortcuts read: "Ctrl+Shift+S", several joined by
/// commas, "None" for none.
pub fn label(accels: &[String]) -> String {
    let labels: Vec<String> = accels.iter().filter_map(|a| accel_label(a)).collect();
    if labels.is_empty() { "None".to_string() } else { labels.join(", ") }
}

fn accel_label(accel: &str) -> Option<String> {
    let (key, mods) = parse(accel)?;
    let mut text = String::new();
    for (mask, name) in [
        (gdk::ModifierType::CONTROL_MASK, "Ctrl+"),
        (gdk::ModifierType::SHIFT_MASK, "Shift+"),
        (gdk::ModifierType::ALT_MASK, "Alt+"),
        (gdk::ModifierType::SUPER_MASK, "Super+"),
    ] {
        if mods.contains(mask) {
            text.push_str(name);
        }
    }
    let name = key.name()?;
    // Keypad keys type the same as the main ones; tell them apart.
    let keypad = if name.starts_with("KP_") { "Num " } else { "" };
    let key_text = match key.to_unicode() {
        Some(' ') => "Space".to_string(),
        Some(ch) if !ch.is_control() => format!("{keypad}{}", ch.to_uppercase()),
        _ => name.to_string(),
    };
    text.push_str(&key_text);
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;
    const SHIFT: gdk::ModifierType = gdk::ModifierType::SHIFT_MASK;

    #[test]
    fn shortcuts_read_and_write_like_gtk_accelerators() {
        assert_eq!(parse("<Control><Shift>s"), Some((gdk::Key::s, CTRL | SHIFT)));
        assert_eq!(parse("<Primary>comma"), Some((gdk::Key::comma, CTRL)));
        assert_eq!(parse("p"), Some((gdk::Key::p, gdk::ModifierType::empty())));
        assert_eq!(parse("<Hyper>x"), None);
        assert_eq!(parse("nosuchkey"), None);
        assert_eq!(accel_name(gdk::Key::S, CTRL | SHIFT).as_deref(), Some("<Control><Shift>s"));
        assert_eq!(accel_name(gdk::Key::Control_L, CTRL), None);
    }

    #[test]
    fn key_presses_match_their_shortcuts() {
        let keymap = Keymap::default();
        assert!(keymap.matches(Command::Undo, gdk::Key::z, CTRL));
        // Caps or Shift-produced capitals still match a letter shortcut...
        assert!(keymap.matches(Command::Redo, gdk::Key::Z, CTRL | SHIFT));
        // ...but Shift on a letter is a modifier of its own.
        assert!(!keymap.matches(Command::Undo, gdk::Key::Z, CTRL | SHIFT));
        // Ctrl+Shift+= types "+": that is Ctrl++.
        assert!(keymap.matches(Command::ZoomIn, gdk::Key::plus, CTRL | SHIFT));
        assert!(!keymap.matches(Command::Pen, gdk::Key::p, CTRL));
        assert_eq!(keymap.find(&TOOLS, gdk::Key::e, gdk::ModifierType::empty()), Some(Command::Eraser));
    }

    #[test]
    fn a_new_command_leaves_a_shortcut_to_the_one_it_was_given_to() {
        let keymap = Keymap::with_changes([("text".to_string(), vec!["<Control>t".to_string()])].into());
        assert!(keymap.matches(Command::Text, gdk::Key::t, CTRL));
        assert!(!keymap.matches(Command::NewTab, gdk::Key::t, CTRL));
        assert!(keymap.matches(Command::CloseTab, gdk::Key::w, CTRL));
    }

    #[test]
    fn a_shortcut_moves_from_the_command_that_had_it() {
        let mut keymap = Keymap::default();
        keymap.set(Command::Pen, Some("e"));
        assert_eq!(keymap.accels(Command::Pen), vec!["e"]);
        assert!(keymap.accels(Command::Eraser).is_empty());
        // Only the changes are stored, and setting a default back drops it.
        keymap.set(Command::Eraser, Some("e"));
        keymap.set(Command::Pen, Some("p"));
        assert!(keymap.changes().is_empty());
        keymap.set(Command::Save, None);
        assert_eq!(label(&keymap.accels(Command::Save)), "None");
        keymap.reset();
        assert_eq!(label(&keymap.accels(Command::Save)), "Ctrl+S");
        assert_eq!(label(&keymap.accels(Command::Redo)), "Ctrl+Y, Ctrl+Shift+Z");
        assert_eq!(label(&keymap.accels(Command::ZoomOut)), "Ctrl+-, Ctrl+Num -");
    }

    #[test]
    fn changes_to_unknown_commands_are_dropped() {
        let changed = BTreeMap::from([("gone".to_string(), vec!["x".to_string()]), ("pen".to_string(), vec!["b".to_string()])]);
        let keymap = Keymap::with_changes(changed);
        assert_eq!(keymap.changes().len(), 1);
        assert_eq!(keymap.accels(Command::Pen), vec!["b"]);
    }
}
