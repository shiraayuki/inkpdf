//! The app's look ("Redline"): graphite-neutral surfaces, selection always
//! inked in (near-black in light mode, near-white in dark), and one vermilion
//! accent reserved for recovery and selection frames.
//!
//! What is active is filled in with ink: the tool in the rail, the sidebar
//! section, a choice in a panel. Document tabs are the exception - the
//! active one takes the canvas's color and opens into it.
//!
//! The palette is a set of named colors swapped as a whole when the color
//! scheme changes; the component rules below only ever refer to those names.

use gtk::gdk;

const PALETTE_LIGHT: &str = "\
@define-color rl_desk #E4E6EA;\
@define-color rl_chrome #FFFFFF;\
@define-color rl_line #D3D6DC;\
@define-color rl_ink #16181D;\
@define-color rl_mute #5A606B;\
@define-color rl_soft #EEF0F3;\
@define-color rl_card #F2F3F5;\
@define-color rl_on_ink #FFFFFF;\
@define-color rl_accent #CF3D22;\
@define-color rl_on_accent #FFFFFF;\
@define-color rl_shadow rgba(22, 24, 29, 0.14);";

const PALETTE_DARK: &str = "\
@define-color rl_desk #101114;\
@define-color rl_chrome #1C1E23;\
@define-color rl_line #353942;\
@define-color rl_ink #ECEDEF;\
@define-color rl_mute #A2A7B1;\
@define-color rl_soft #2A2D35;\
@define-color rl_card #25282E;\
@define-color rl_on_ink #16181D;\
@define-color rl_accent #FF6B4A;\
@define-color rl_on_accent #16181D;\
@define-color rl_shadow rgba(0, 0, 0, 0.5);";

/// libadwaita's own named colors, pointed at the palette so stock widgets
/// (dialogs, popovers, lists, focus rings) sit in the same look.
const ADWAITA_BRIDGE: &str = "\
@define-color window_bg_color @rl_desk;\
@define-color window_fg_color @rl_ink;\
@define-color view_bg_color @rl_chrome;\
@define-color view_fg_color @rl_ink;\
@define-color headerbar_bg_color @rl_chrome;\
@define-color headerbar_fg_color @rl_ink;\
@define-color sidebar_bg_color @rl_chrome;\
@define-color sidebar_fg_color @rl_ink;\
@define-color popover_bg_color @rl_chrome;\
@define-color popover_fg_color @rl_ink;\
@define-color dialog_bg_color @rl_chrome;\
@define-color dialog_fg_color @rl_ink;\
@define-color card_bg_color @rl_card;\
@define-color card_fg_color @rl_ink;\
@define-color accent_bg_color @rl_ink;\
@define-color accent_fg_color @rl_on_ink;\
@define-color accent_color @rl_ink;";

const COMPONENTS: &str = "
.rl-topbar {
  background-color: @rl_chrome;
  color: @rl_ink;
  min-height: 48px;
}
.rl-topbar-side { }
/* Sized like the section buttons beside it (their 40x34 box) and, like
   their icons, in the middle of the bar's height. */
button.rl-btn.rl-quiet.rl-sidebar-toggle,
button.rl-btn.rl-quiet.rl-sidebar-toggle:checked { min-width: 40px; min-height: 34px; border-radius: 8px; }
button.rl-btn.rl-quiet.rl-sidebar-toggle { color: @rl_ink; }
.rl-topbar-side.open { padding-right: 6px; }
/* No padding on the left: the first tab's flare is the gap. */
.rl-topbar-main { padding-right: 6px; }
.rl-float {
  background-color: @rl_chrome;
  color: @rl_ink;
  border: 1px solid @rl_line;
  box-shadow: 0 6px 20px @rl_shadow;
}
.rl-rail { border-radius: 16px; padding: 6px; }
.rl-search { border-radius: 14px; padding: 6px 6px 6px 8px; }
.rl-search entry { min-height: 34px; border-radius: 9px; }
.rl-card { border-radius: 14px; padding: 12px 14px 14px 14px; }
.rl-chip { border-radius: 15px; padding: 4px; }
.rl-chip entry.rl-page-field {
  background: none;
  border-radius: 8px;
  min-height: 32px;
  min-width: 0;
  padding: 0 5px;
  box-shadow: none;
  outline: none;
}
.rl-chip entry.rl-page-field:hover { background-color: @rl_soft; }
.rl-chip entry.rl-page-field:focus-within { background-color: @rl_desk; box-shadow: inset 0 0 0 1px @rl_ink; }
/* Night mode (Canvas::set_night): light and dark swapped, hues kept; the
   backdrop around the pages comes from behind, unfiltered. */
.rl-night { filter: invert(1) hue-rotate(180deg); }
.rl-night-desk { background-color: @rl_desk; }
/* The split view: a bar with the document's name over either half, the
   same height on both sides so their pages line up, in the canvas's color
   so the split view's tab runs into them. */
.rl-beside { border-left: 1px solid @rl_line; background-color: @rl_desk; }
.rl-split-head { background-color: @rl_desk; border-bottom: 1px solid @rl_line; padding: 0 6px 0 16px; min-height: 52px; }
.rl-split-title { font-size: 15px; font-weight: 600; }
/* Square buttons, as big as the tool rail's and with icons as big. */
.rl-split-head button.rl-btn.rl-small { min-width: 40px; min-height: 40px; padding: 0; border-radius: 10px; }
.rl-split-head button.rl-btn.rl-small image { -gtk-icon-size: 20px; }
button.rl-btn.rl-small:checked { color: @rl_on_ink; }

/* The page number shown for a moment while presenting, over any slide. */
.rl-present-hint {
  background: rgba(20, 20, 20, 0.72); color: #f2f2f2;
  border-radius: 12px; padding: 6px 14px;
  font-family: monospace; font-size: 13px;
}

.rl-sidebar {
  background-color: @rl_desk;
  color: @rl_ink;
  border-right: 1px solid @rl_line;
}

button.rl-btn,
menubutton.rl-menubutton > button {
  background: none;
  color: @rl_ink;
  min-width: 44px;
  min-height: 44px;
  padding: 0;
  margin: 0;
  border: none;
  border-radius: 11px;
  box-shadow: none;
  font-weight: normal;
}
button.rl-btn:hover,
menubutton.rl-menubutton > button:hover { background-color: @rl_soft; }
button.rl-btn:active { background-color: @rl_line; }
button.rl-btn.on,
button.rl-btn.on:hover,
button.rl-btn:checked,
button.rl-btn:checked:hover,
menubutton.rl-menubutton > button:checked,
menubutton.rl-menubutton > button:checked:hover {
  background-color: @rl_ink;
  color: @rl_on_ink;
}
button.rl-btn:disabled { color: alpha(@rl_mute, 0.45); }
button.rl-btn.rl-mute { color: @rl_mute; }
button.rl-btn.rl-quiet,
button.rl-btn.rl-quiet:checked { background: none; color: @rl_mute; min-width: 40px; min-height: 40px; }
button.rl-btn.rl-quiet:hover,
button.rl-btn.rl-quiet:checked:hover { background-color: @rl_soft; color: @rl_ink; }
button.rl-btn.rl-quiet:checked { color: @rl_ink; }
button.rl-btn.rl-small { min-width: 28px; min-height: 28px; border-radius: 8px; color: @rl_mute; }
button.rl-btn.rl-text { padding: 0 12px; }
button.rl-btn.rl-outline { border: 1px solid @rl_line; padding: 0 14px; font-weight: 500; }
button.rl-btn.rl-accent,
button.rl-btn.rl-accent:hover {
  background-color: @rl_accent;
  color: @rl_on_accent;
  padding: 0 18px;
  font-weight: 600;
}
button.rl-btn.rl-swatch { min-width: 38px; border-radius: 10px; }
.rl-seven button.rl-btn.rl-swatch { min-width: 32px; }
button.rl-btn.rl-item { padding: 0 10px; border-radius: 9px; }

/* Document tabs: the active one takes the canvas's color and opens into
   it, curving out into the bar's bottom edge on both sides; the others
   have the same shape in a color of their own, lighter on hover. */
.rl-tab { min-height: 38px; }
.rl-tab-body { border-radius: 10px 10px 0 0; padding: 0 4px; }
.rl-tab.on .rl-tab-body { background-color: @rl_desk; }
.rl-tab:not(.on) .rl-tab-body { background-color: @rl_soft; }
.rl-tab:not(.on):hover .rl-tab-body { background-color: @rl_line; }
/* A flare is filled around a transparent quarter circle centred on the
   corner named by its class (b/t = bottom/top flare, l/r = which side of
   the tab it is on). */
.rl-tab.on .rl-flare-bl { background-image: radial-gradient(circle at 0 0, transparent 9.5px, @rl_desk 10.5px); }
.rl-tab.on .rl-flare-br { background-image: radial-gradient(circle at 100% 0, transparent 9.5px, @rl_desk 10.5px); }
.rl-tab:not(.on) .rl-flare-bl { background-image: radial-gradient(circle at 0 0, transparent 9.5px, @rl_soft 10.5px); }
.rl-tab:not(.on) .rl-flare-br { background-image: radial-gradient(circle at 100% 0, transparent 9.5px, @rl_soft 10.5px); }
.rl-tab:not(.on):hover .rl-flare-bl { background-image: radial-gradient(circle at 0 0, transparent 9.5px, @rl_line 10.5px); }
.rl-tab:not(.on):hover .rl-flare-br { background-image: radial-gradient(circle at 100% 0, transparent 9.5px, @rl_line 10.5px); }
button.rl-btn.rl-tab-label { padding: 0 12px; min-height: 38px; color: @rl_mute; }
button.rl-btn.rl-tab-label:hover { background: none; color: @rl_ink; }
.rl-tab.on button.rl-btn.rl-tab-label { color: @rl_ink; font-weight: 600; }
button.rl-btn.rl-tab-close {
  min-width: 24px;
  min-height: 24px;
  border-radius: 6px;
  color: @rl_mute;
  margin-right: 4px;
  opacity: 0;
}
.rl-tab:hover button.rl-btn.rl-tab-close,
.rl-tab.on button.rl-btn.rl-tab-close { opacity: 1; }
.rl-dot { background-color: @rl_ink; border-radius: 50%; min-width: 7px; min-height: 7px; }

/* The sidebar's section buttons stand in the top bar over it; like a
   document tab, the active one takes the panel's (the canvas's) color and
   runs into it. Their icons are in the middle of the bar's height (48px:
   a 34px box 7px from the top). */
.rl-rail-item button.rl-btn {
  min-width: 0;
  min-height: 0;
  padding: 2px 2px 7px 2px;
  border-radius: 10px 10px 0 0;
  color: @rl_ink;
}
.rl-rail-item button.rl-btn:hover,
.rl-rail-item button.rl-btn:active { background: none; }
.rl-rail-face { min-width: 40px; min-height: 34px; border-radius: 8px; }
.rl-rail-item button.rl-btn:hover .rl-rail-face { background-color: @rl_soft; }
.rl-rail-item.on button.rl-btn,
.rl-rail-item.on button.rl-btn:hover { background-color: @rl_desk; }
.rl-rail-item.on button.rl-btn:hover .rl-rail-face { background: none; }
.rl-rail-item.on .rl-flare-bl { background-image: radial-gradient(circle at 0 0, transparent 9.5px, @rl_desk 10.5px); }
.rl-rail-item.on .rl-flare-br { background-image: radial-gradient(circle at 100% 0, transparent 9.5px, @rl_desk 10.5px); }
.rl-panel-title { font-size: 15px; font-weight: 600; }

button.rl-btn.rl-row { min-height: 36px; padding: 0 8px; border-radius: 8px; }
button.rl-btn.rl-row.rl-top { font-weight: 600; }
/* Layers: the row of the layer drawn on is filled in; a hidden one's name
   is muted. */
.rl-layer-row { border-radius: 10px; padding: 2px; }
.rl-layer-row.on { background-color: @rl_soft; }
.rl-layer-row.on button.rl-row { font-weight: 600; }
.rl-layer-row.off button.rl-row label { color: @rl_mute; }
.rl-layer-row button.rl-btn.rl-small { min-width: 36px; min-height: 36px; padding: 0; border-radius: 8px; }
.rl-layer-row button.rl-btn.rl-small.rl-set { color: @rl_ink; background-color: @rl_line; }
.rl-dim { color: @rl_mute; }
button.rl-btn.rl-fold { min-width: 24px; min-height: 24px; padding: 0; border-radius: 6px; }
button.rl-btn.rl-key { min-height: 30px; padding: 0 12px; border-radius: 8px; background-color: @rl_soft; font-size: 13px; }
button.rl-btn.rl-key.on { background-color: @rl_ink; color: @rl_on_ink; }
button.rl-btn.rl-row.on,
button.rl-btn.rl-row.on:hover { background-color: @rl_soft; color: @rl_ink; font-weight: 600; }

checkbutton.rl-check { min-height: 36px; padding: 0; color: @rl_ink; }
checkbutton.rl-check label { margin-left: 6px; }

.rl-seg { background-color: @rl_soft; border-radius: 11px; padding: 3px; }
.rl-seg button.rl-btn { min-width: 0; min-height: 38px; border-radius: 8px; padding: 0 10px; font-size: 12.5px; font-weight: 500; }
.rl-seg button.rl-btn:hover { background-color: alpha(@rl_ink, 0.06); }
.rl-seg button.rl-btn:checked:hover { background-color: @rl_ink; }

.rl-caption { font-size: 11.5px; font-weight: 600; letter-spacing: 0.04em; color: @rl_mute; }
/* Numbers that change in place: the UI's font and size, with figures all
   equally wide so they don't jitter. */
.rl-figures { font-feature-settings: 'tnum'; }
.rl-hint { font-size: 12px; color: @rl_mute; }
.rl-title { font-weight: 600; }

/* The file browser: the location bar (Home > Uni > Analysis) reads as
   one field; folders and documents differ by icon, weight and details. */
.rl-location { background-color: @rl_soft; border-radius: 10px; padding: 3px; }
button.rl-btn.rl-crumb { min-height: 30px; padding: 0 8px; border-radius: 7px; color: @rl_mute; font-weight: 500; }
button.rl-btn.rl-crumb:hover { background-color: alpha(@rl_ink, 0.07); color: @rl_ink; }
button.rl-btn.rl-crumb.current,
button.rl-btn.rl-crumb.current:hover { background: none; color: @rl_ink; font-weight: 600; }
.rl-crumb-sep { color: @rl_mute; -gtk-icon-size: 12px; opacity: 0.7; }
.rl-list-heading { margin: 12px 8px 4px 8px; }
.rl-folder .rl-entry-icon { color: @rl_ink; }
.rl-folder .rl-entry-name { font-weight: 500; }
.rl-document .rl-entry-icon { color: @rl_mute; }
.rl-entry-arrow { color: @rl_mute; -gtk-icon-size: 14px; }
.rl-meta { font-size: 12px; color: @rl_mute; }
.rl-badge {
  font-size: 10px;
  font-weight: 600;
  letter-spacing: 0.04em;
  color: @rl_mute;
  border: 1px solid @rl_line;
  border-radius: 5px;
  padding: 1px 5px;
}
.rl-sep { background-color: @rl_line; min-width: 1px; min-height: 1px; }

entry.rl-entry { min-height: 36px; border-radius: 9px; }

/* Settings: groups of rows on a card, on the sidebar's spacing system. */
preferencespage.rl-prefs > scrolledwindow > viewport > clamp > box { margin: 16px; border-spacing: 20px; }
preferencespage.rl-prefs list.boxed-list { border: 1px solid @rl_line; border-radius: 12px; box-shadow: none; }
preferencespage.rl-prefs list.boxed-list > row { border-color: @rl_line; }
preferencespage.rl-prefs switch:checked { background-color: @rl_ink; }
preferencespage.rl-prefs switch:checked > slider { background-color: @rl_on_ink; }
/* Number rows: - and + either side of a darker field. */
.rl-number button.rl-btn.rl-step { min-width: 30px; min-height: 30px; border-radius: 15px; padding: 0; background-color: alpha(@rl_ink, 0.07); }
.rl-number button.rl-btn.rl-step:hover { background-color: alpha(@rl_ink, 0.13); }
.rl-number entry.rl-number-field {
  background-color: @rl_desk;
  border-radius: 8px;
  min-height: 32px;
  min-width: 0;
  padding: 0 4px;
  box-shadow: none;
  outline: none;
}
.rl-number entry.rl-number-field:focus-within { box-shadow: inset 0 0 0 1px @rl_ink; }

.rl-float scale { min-height: 44px; padding: 0; }
/* With marks (the fill): their names small, for the outer ones to stay
   inside the card. */
.rl-float scale.marks-after { padding-top: 10px; }
.rl-float scale marks label { font-size: 11px; }
.rl-float scale trough { min-height: 4px; border-radius: 2px; background-color: @rl_line; }
.rl-float scale highlight { min-height: 4px; border-radius: 2px; background-color: @rl_ink; }
.rl-float scale slider {
  min-width: 14px;
  min-height: 14px;
  margin: -7px;
  border-radius: 50%;
  background-color: @rl_chrome;
  border: 2px solid @rl_ink;
  box-shadow: none;
}

.rl-form { padding: 10px; }
.rl-form-title { font-weight: 600; }
.rl-hint.rl-error { color: @rl_accent; font-weight: 500; }

popover.rl-menu > contents {
  background-color: @rl_chrome;
  color: @rl_ink;
  border: 1px solid @rl_line;
  border-radius: 14px;
  padding: 6px;
  box-shadow: 0 6px 20px @rl_shadow;
}

toast {
  background-color: @rl_chrome;
  color: @rl_ink;
  border: 1px solid @rl_line;
  box-shadow: 0 6px 20px @rl_shadow;
}

.rl-recover {
  background-color: @rl_chrome;
  color: @rl_ink;
  border-bottom: 1px solid @rl_line;
  padding: 6px 12px 6px 16px;
}

gridview.rl-thumbs { background: none; }
gridview.rl-thumbs > child { padding: 2px; background: none; box-shadow: none; outline: none; }
button.rl-btn.rl-thumb { padding: 6px; border-radius: 11px; }
button.rl-btn.rl-thumb:drop(active) { box-shadow: inset 0 0 0 2px @rl_accent; }
button.rl-btn.rl-thumb.on,
button.rl-btn.rl-thumb.on:hover { background-color: @rl_soft; color: @rl_ink; }
button.rl-btn.rl-tile { padding: 6px 2px; border-radius: 10px; font-size: 11.5px; }
button.rl-btn.rl-tile:checked,
button.rl-btn.rl-tile:checked:hover { background-color: @rl_soft; color: @rl_ink; font-weight: 600; }
";

/// Installs the look for the default display, once: the palette (kept in step
/// with the light/dark color scheme), the component rules, and the bundled
/// tool icons.
pub fn install() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Some(display) = gdk::Display::default() else {
            return;
        };

        let palette = gtk::CssProvider::new();
        let load_palette = {
            let palette = palette.clone();
            move |dark: bool| {
                let colors = if dark { PALETTE_DARK } else { PALETTE_LIGHT };
                palette.load_from_string(&format!("{colors}{ADWAITA_BRIDGE}"));
            }
        };
        let manager = adw::StyleManager::default();
        load_palette(manager.is_dark());
        manager.connect_dark_notify(move |manager| load_palette(manager.is_dark()));

        let components = gtk::CssProvider::new();
        components.load_from_string(COMPONENTS);

        for provider in [&palette, &components] {
            gtk::style_context_add_provider_for_display(
                &display,
                provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        // Bundled tool icons (under a hicolor tree, so every theme finds them).
        // `add_search_path` is a no-op for a path that doesn't exist, so it's
        // safe to register both candidates unconditionally: the installed
        // location (relative to the running binary - works for both the
        // Flatpak's /app prefix and a hypothetical system package) and the
        // `cargo run`-from-checkout location. These deliberately live under
        // `share/inkpdf/icons`, not the shared `share/icons` hicolor tree -
        // Flatpak's export step silently drops icon files there unless
        // their name matches the app ID, which our per-tool icon names don't.
        // A release build run from a checkout (target/release/inkpdf) finds
        // the checkout's icons two folders up; only debug builds also know
        // where they were built, so packages don't carry a build path.
        let icon_theme = gtk::IconTheme::for_display(&display);
        if let Ok(exe) = std::env::current_exe()
            && let Some(prefix) = exe.parent().and_then(|bin| bin.parent())
        {
            icon_theme.add_search_path(prefix.join("share/inkpdf/icons"));
            if let Some(checkout) = prefix.parent() {
                icon_theme.add_search_path(checkout.join("data/icons"));
            }
        }
        #[cfg(debug_assertions)]
        icon_theme.add_search_path(concat!(env!("CARGO_MANIFEST_DIR"), "/data/icons"));
    });
}

/// The palette's "paper" tone behind stroke previews and page thumbnails:
/// white in light mode, a warm off-white in dark mode so it doesn't glare.
pub fn paper_rgb() -> (f64, f64, f64) {
    if adw::StyleManager::default().is_dark() {
        (0.937, 0.933, 0.914)
    } else {
        (1.0, 1.0, 1.0)
    }
}

/// The palette's chrome tone (bars, floating panels) for custom-drawn widgets.
pub fn chrome_rgb() -> (f64, f64, f64) {
    if adw::StyleManager::default().is_dark() {
        (0.110, 0.118, 0.137)
    } else {
        (1.0, 1.0, 1.0)
    }
}

/// The palette's ink tone (selection, outlines) for custom-drawn widgets.
pub fn ink_rgb() -> (f64, f64, f64) {
    if adw::StyleManager::default().is_dark() {
        (0.925, 0.929, 0.937)
    } else {
        (0.086, 0.094, 0.114)
    }
}
