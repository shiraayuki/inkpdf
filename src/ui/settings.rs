//! Persists the app's settings (tool defaults, blank-page pattern, theme,
//! grid, folder shortcuts) across restarts as a small JSON file under the
//! user's config dir.

use std::path::PathBuf;

use anyhow::Result;
use gtk::glib;
use serde::{Deserialize, Serialize};

use crate::engine::document::{Color, DEFAULT_PATTERN_SPACING, LineStyle, FillName, FillRecord, PagePattern, ShapeFill, ShapeKind, TextStyle};

const FILE_NAME: &str = "settings.json";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    pub dark_mode: bool,
    pub pen_color: Color,
    pub pen_width: f64,
    pub pen_dash: LineStyle,
    pub marker_color: Color,
    pub marker_width: f64,
    pub shape_kind: ShapeKind,
    pub shape_color: Color,
    pub shape_width: f64,
    /// The shape tool's fill, as in a document (see `FillRecord`).
    pub shape_fill: FillName,
    pub shape_fill_opacity: Option<f64>,
    pub shape_fill_color: Option<Color>,
    pub shape_dash: LineStyle,
    pub eraser_width: f64,
    /// Whether the eraser cuts away only what it touches.
    pub eraser_partial: bool,
    pub text_size: f64,
    pub text_color: Color,
    pub text_font: String,
    /// The five ink and highlighter swatches, where the user changed them
    /// (`None`: the presets).
    pub ink_palette: Option<[Color; 5]>,
    pub marker_palette: Option<[Color; 5]>,
    pub blank_pattern: PagePattern,
    pub blank_pattern_spacing: f64,
    /// Minutes between crash-recovery autosaves; 0 disables them.
    pub autosave_minutes: u32,
    /// Whether a selection drag also takes objects it only touches, rather
    /// than just those it fully encloses.
    pub select_touching: bool,
    /// The invisible grid newly placed and drawn objects snap to: on/off,
    /// cell size and the first line's distance from the page edge (points).
    pub snap_enabled: bool,
    pub snap_size: f64,
    pub snap_offset: f64,
    /// Whether straight-ish pen and highlighter strokes are straightened.
    pub straighten_lines: bool,
    /// Whether a stroke held still at its end becomes a shape.
    pub hold_shapes: bool,
    /// Whether pen strokes follow the stylus pressure.
    pub pressure_enabled: bool,
    /// Whether a finger on a touchscreen draws (else it scrolls).
    pub touch_draws: bool,
    /// Whether a page grows to take strokes written past its edge.
    pub grow_pages: bool,
    /// Whether the snap grid is drawn over the pages.
    pub show_grid: bool,
    /// Night mode: pages shown dark with light ink.
    pub night_pages: bool,
    /// Rectangles and ellipses are drawn as squares and circles.
    pub shape_regular: bool,
    /// Keyboard shortcuts changed from their defaults, by command id.
    pub shortcuts: std::collections::BTreeMap<String, Vec<String>>,
    /// Folders the user pinned in the file browser, in the order pinned.
    pub places: Vec<PathBuf>,
    /// The files opened or saved last, most recent first.
    pub recent: Vec<PathBuf>,
    /// Whether the file browser lists hidden folders and files (names
    /// starting with a dot).
    pub show_hidden: bool,
    /// The left half's share of the window's width in a split view.
    pub beside_share: f64,
    /// Whether the page and zoom chip in the corner is folded away.
    pub status_folded: bool,
    /// Whether the halves of a split view scroll together.
    pub match_scroll: bool,
    /// Whether the halves of a split view zoom together.
    pub match_zoom: bool,
    /// Whether the tabs and split views open at the last close come back
    /// at the next start (see `Session`).
    pub restore_tabs: bool,
}

impl AppSettings {
    /// The shape tool's fill.
    pub fn fill(&self) -> ShapeFill {
        FillRecord {
            fill: self.shape_fill,
            fill_opacity: self.shape_fill_opacity,
            fill_color: self.shape_fill_color,
        }
        .into()
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        let text_style = TextStyle::default();
        Self {
            dark_mode: true,
            pen_color: Color::BLACK,
            pen_width: 3.0,
            pen_dash: LineStyle::Solid,
            marker_color: Color { r: 1.0, g: 0.85, b: 0.2, a: 0.35 },
            marker_width: 12.0,
            shape_kind: ShapeKind::Rectangle,
            shape_color: Color::BLACK,
            shape_width: 3.0,
            shape_fill: FillName::None,
            shape_fill_opacity: None,
            shape_fill_color: None,
            shape_dash: LineStyle::Solid,
            eraser_width: 10.0,
            eraser_partial: false,
            text_size: 16.0,
            text_color: text_style.color,
            text_font: text_style.font,
            ink_palette: None,
            marker_palette: None,
            blank_pattern: PagePattern::Plain,
            blank_pattern_spacing: DEFAULT_PATTERN_SPACING,
            autosave_minutes: 2,
            select_touching: true,
            snap_enabled: true,
            snap_size: 10.0,
            snap_offset: 0.0,
            straighten_lines: true,
            hold_shapes: true,
            pressure_enabled: false,
            grow_pages: false,
            touch_draws: false,
            show_grid: false,
            night_pages: false,
            shape_regular: false,
            shortcuts: Default::default(),
            places: Vec::new(),
            recent: Vec::new(),
            show_hidden: false,
            beside_share: 0.5,
            status_folded: false,
            match_scroll: false,
            match_zoom: false,
            restore_tabs: false,
        }
    }
}

fn path() -> PathBuf {
    glib::user_config_dir().join("inkpdf").join(FILE_NAME)
}

/// The tabs open when the window was last closed, for "Reopen tabs on
/// start": the files they show, in order, which one was active and the
/// split views among them (by position in `tabs`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
    pub splits: Vec<SessionSplit>,
    /// How many split views had been made, to number the next one.
    pub splits_made: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SessionTab {
    pub path: PathBuf,
    pub label: String,
    pub zoom: f64,
    /// How that was fitted to the view, if it was (missing before 0.3.0).
    #[serde(default)]
    pub fit: Option<crate::ui::canvas::Fit>,
    /// Where it was scrolled to (missing in sessions kept before 0.1.2).
    #[serde(default)]
    pub view: Option<crate::ui::canvas::ViewPosition>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SessionSplit {
    pub left: usize,
    pub right: usize,
    pub edit_right: bool,
    pub name: String,
}

fn session_path() -> PathBuf {
    glib::user_config_dir().join("inkpdf").join("session.json")
}

/// The session saved at the last close, if there is one.
pub fn load_session() -> Option<Session> {
    let data = std::fs::read_to_string(session_path()).ok()?;
    serde_json::from_str(&data).ok()
}

pub fn save_session(session: &Session) -> Result<()> {
    let path = session_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(session)?)?;
    Ok(())
}

/// Loads settings from disk, falling back to defaults if the file is missing
/// or unreadable (never surfaces an error to the user for this).
pub fn load() -> AppSettings {
    load_from(&path())
}

pub fn save(settings: &AppSettings) -> Result<()> {
    save_to(&path(), settings)
}

fn load_from(path: &std::path::Path) -> AppSettings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str(&data).ok())
        .unwrap_or_default()
}

fn save_to(path: &std::path::Path, settings: &AppSettings) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(settings)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_settings() {
        let path = std::env::temp_dir().join(format!("inkpdf-settings-test-{}.json", uuid::Uuid::new_v4()));

        let mut settings = AppSettings::default();
        settings.dark_mode = false;
        settings.pen_width = 7.5;
        settings.blank_pattern = PagePattern::Grid;

        save_to(&path, &settings).unwrap();
        let loaded = load_from(&path);
        std::fs::remove_file(&path).ok();

        assert_eq!(settings, loaded);
    }

    #[test]
    fn load_from_missing_file_returns_defaults() {
        let path = std::env::temp_dir().join(format!("inkpdf-settings-missing-{}.json", uuid::Uuid::new_v4()));
        assert_eq!(load_from(&path), AppSettings::default());
    }
}
