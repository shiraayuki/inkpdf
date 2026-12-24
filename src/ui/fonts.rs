//! Text on a cairo context, with letters the chosen font doesn't have -
//! Greek, Chinese, arrows, emoji - drawn in one that does. cairo by itself
//! draws an empty box for them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::cairo;
use gtk::pango;
use gtk::pango::prelude::*;

/// How wide `text` is in the font selected on `c`.
pub fn advance(c: &cairo::Context, text: &str) -> f64 {
    let mut width = 0.0;
    in_fonts(c, text, |part| width += c.text_extents(part).map_or(0.0, |e| e.x_advance()));
    width
}

/// Draws `text` from the current point on in the font selected on `c`, and
/// leaves the point behind it.
pub fn show(c: &cairo::Context, text: &str) {
    in_fonts(c, text, |part| {
        let _ = c.show_text(part);
    });
}

/// How high `text` is drawn: its (top, bottom), down from the baseline;
/// `None` if nothing of it shows.
pub fn ink(c: &cairo::Context, text: &str) -> Option<(f64, f64)> {
    let mut ink: Option<(f64, f64)> = None;
    in_fonts(c, text, |part| {
        if let Ok(e) = c.text_extents(part)
            && e.height() > 0.0
        {
            let (top, bottom) = (e.y_bearing(), e.y_bearing() + e.height());
            ink = Some(ink.map_or((top, bottom), |(t, b)| (t.min(top), b.max(bottom))));
        }
    });
    ink
}

/// Calls `f` with one part of `text` after another, each with a font that
/// has its letters selected on `c`; the font from before is back after.
fn in_fonts(c: &cairo::Context, text: &str, mut f: impl FnMut(&str)) {
    if text.is_ascii() {
        if !text.is_empty() {
            f(text);
        }
        return;
    }
    let chosen = c.font_face();
    let mut start = 0;
    let mut font: Option<Rc<str>> = None;
    for (i, ch) in text.char_indices() {
        // What joins or changes the letter before it stays with that.
        let next = if joins(ch) && i > 0 { font.clone() } else { stand_in(c, &chosen, ch) };
        if next != font {
            if i > start {
                f(&text[start..i]);
            }
            start = i;
            select(c, &chosen, next.as_deref());
            font = next;
        }
    }
    f(&text[start..]);
    c.set_font_face(&chosen);
}

/// Combining accents, joiners and the signs that pick a variant.
fn joins(ch: char) -> bool {
    matches!(ch, '\u{300}'..='\u{36f}' | '\u{20d0}'..='\u{20ff}' | '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}')
}

/// Selects `family` in the style of `chosen`; `chosen` itself without one.
fn select(c: &cairo::Context, chosen: &cairo::FontFace, family: Option<&str>) {
    match family {
        Some(family) => c.select_font_face(family, chosen.toy_get_slant(), chosen.toy_get_weight()),
        None => c.set_font_face(chosen),
    }
}

/// The stand-ins found for one font, by letter.
type StandIns = HashMap<char, Option<Rc<str>>>;

/// The family to draw `ch` in instead of `chosen`, if that doesn't have it
/// and another font does.
fn stand_in(c: &cairo::Context, chosen: &cairo::FontFace, ch: char) -> Option<Rc<str>> {
    if ch.is_ascii() {
        return None;
    }
    let family = chosen.toy_get_family()?;
    thread_local! {
        static KNOWN: RefCell<HashMap<String, StandIns>> = RefCell::default();
    }
    if let Some(known) = KNOWN.with(|known| known.borrow().get(&family).and_then(|letters| letters.get(&ch).cloned())) {
        return known;
    }
    let has = |family: Option<&str>| {
        select(c, chosen, family);
        let glyphs = c.scaled_font().text_to_glyphs(0.0, 0.0, ch.encode_utf8(&mut [0; 4]));
        glyphs.is_ok_and(|(glyphs, _)| glyphs.first().is_some_and(|g| g.index() != 0))
    };
    let before = c.font_face();
    let found = if has(None) { None } else { pango_family(&family, ch).filter(|f| has(Some(f))) };
    c.set_font_face(&before);
    KNOWN.with(|known| known.borrow_mut().entry(family).or_default().insert(ch, found.clone()));
    found
}

/// The family Pango, which GTK draws its own text with, takes for `ch` in
/// text set in `family`.
fn pango_family(family: &str, ch: char) -> Option<Rc<str>> {
    let map = pangocairo::FontMap::default();
    let context = map.create_context();
    let mut wanted = pango::FontDescription::new();
    wanted.set_family(family);
    let fonts = map.load_fontset(&context, &wanted, &pango::Language::default())?;
    let font = fonts.font(ch as u32);
    Some(font.describe().family()?.as_str().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_the_font_lacks_come_from_another() {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 10, 10).unwrap();
        let c = cairo::Context::new(&surface).unwrap();
        c.select_font_face("Sans", cairo::FontSlant::Italic, cairo::FontWeight::Bold);
        c.set_font_size(20.0);
        let chosen = c.font_face();
        // Whichever of these the system has a font for: it is found, and
        // the font chosen is selected again afterwards.
        for ch in ['Ω', '→', '中', '∮', '☃'] {
            let Some(family) = stand_in(&c, &chosen, ch) else { continue };
            c.select_font_face(&family, cairo::FontSlant::Italic, cairo::FontWeight::Bold);
            let (glyphs, _) = c.scaled_font().text_to_glyphs(0.0, 0.0, &ch.to_string()).unwrap();
            assert_ne!(glyphs[0].index(), 0, "{family} has no {ch}");
            c.set_font_face(&chosen);
        }
        assert_eq!(c.font_face().toy_get_family().as_deref(), Some("Sans"));
        // Parts add up to the whole.
        let parts: f64 = ["a", "中", "b"].iter().map(|t| advance(&c, t)).sum();
        assert!((advance(&c, "a中b") - parts).abs() < 0.01);
        assert_eq!(advance(&c, ""), 0.0);
        assert_eq!(ink(&c, " "), None);
    }
}
