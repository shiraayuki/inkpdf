//! The small bar over PDF text picked out with the Select tool: copies,
//! highlights or underlines it.

use adw::prelude::*;

use crate::ui::canvas::{Canvas, TextMark};
use crate::ui::widgets::text_button;

/// Room between the text and the bar, and around the bar in the view.
const GAP: f64 = 10.0;

/// Puts the bar into `overlay`, the one the canvas is in; it comes and goes
/// with the text picked out.
pub fn build(canvas: &Canvas, overlay: &gtk::Overlay) {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    bar.add_css_class("rl-float");
    bar.add_css_class("rl-chip");
    bar.set_halign(gtk::Align::Start);
    bar.set_valign(gtk::Align::Start);
    bar.set_visible(false);
    let copy = text_button("Copy");
    copy.set_tooltip_text(Some("Copy the text (Ctrl+C)"));
    let highlight = text_button("Highlight");
    highlight.set_tooltip_text(Some("Highlight the text in the highlighter's color"));
    let underline = text_button("Underline");
    underline.set_tooltip_text(Some("Underline the text in the pen's color"));
    for button in [&copy, &highlight, &underline] {
        bar.append(button);
    }
    overlay.add_overlay(&bar);

    {
        let canvas = canvas.clone();
        copy.connect_clicked(move |_| {
            canvas.copy_picked_text();
            canvas.clear_pdf_selection();
        });
    }
    for (button, mark) in [(&highlight, TextMark::Highlight), (&underline, TextMark::Underline)] {
        let canvas = canvas.clone();
        button.connect_clicked(move |_| canvas.mark_picked_text(mark));
    }

    // Out of the way while the text moves under it.
    for adjustment in [canvas.root.hadjustment(), canvas.root.vadjustment()] {
        let bar = bar.clone();
        adjustment.connect_value_changed(move |_| bar.set_visible(false));
    }
    let of = canvas.clone();
    canvas.connect_changed(move || {
        let view = (f64::from(of.root.width()), f64::from(of.root.height()));
        let Some(text) = of.picked_text_in_view() else {
            bar.set_visible(false);
            return;
        };
        // Its size is only known while it is visible, and holds the margins.
        bar.set_visible(true);
        let (_, size) = bar.preferred_size();
        let size = (f64::from(size.width() - bar.margin_start()), f64::from(size.height() - bar.margin_top()));
        let (x, y) = place(text, size, view);
        bar.set_margin_start(x as i32);
        bar.set_margin_top(y as i32);
    });
}

/// Where the bar goes, `size` large, in a view `view` large that shows the
/// text at `text` (x, y, width, height): over its middle, else under it,
/// else (it fills the view) at the view's top.
fn place((x, y, w, h): (f64, f64, f64, f64), size: (f64, f64), view: (f64, f64)) -> (f64, f64) {
    let left = (x + (w - size.0) / 2.0).min(view.0 - size.0 - GAP).max(GAP);
    let (over, under) = (y - size.1 - GAP, y + h + GAP);
    let top = if over >= GAP {
        over
    } else if under + size.1 + GAP <= view.1 {
        under
    } else {
        GAP
    };
    (left, top)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_stays_in_view_and_off_the_text() {
        let (bar, view) = ((200.0, 40.0), (1000.0, 600.0));
        assert_eq!(place((400.0, 300.0, 100.0, 12.0), bar, view), (350.0, 250.0));
        // At the view's top it goes under the text, at the side it stays in.
        assert_eq!(place((0.0, 20.0, 30.0, 12.0), bar, view), (GAP, 42.0));
        assert_eq!(place((950.0, 300.0, 50.0, 12.0), bar, view).0, 790.0);
        assert_eq!(place((100.0, 5.0, 800.0, 590.0), bar, view).1, GAP);
    }
}
