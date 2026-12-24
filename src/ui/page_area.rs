//! The drawing area the pages are drawn in: as big as the whole document,
//! like any drawing area in a scrolled window, but painting only the part
//! of it in view, on a surface that starts there. A plain
//! `gtk::DrawingArea` starts its surface at its own top left corner, and
//! cairo can't count further than some 8.4 million pixels from there: the
//! last pages of a very long document stayed blank when zoomed in.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, graphene, gsk};

/// The part of the area in view: x, y, width, height.
type View = (f64, f64, f64, f64);

mod imp {
    use super::*;
    use std::cell::RefCell;

    type Painter = Box<dyn Fn(&cairo::Context, i32, View)>;

    #[derive(Default)]
    pub struct PageArea {
        pub adjustments: RefCell<Option<(gtk::Adjustment, gtk::Adjustment)>>,
        pub painter: RefCell<Option<Painter>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PageArea {
        const NAME: &'static str = "InkpdfPageArea";
        type Type = super::PageArea;
        type ParentType = gtk::DrawingArea;
    }

    impl ObjectImpl for PageArea {}
    impl DrawingAreaImpl for PageArea {}

    impl WidgetImpl for PageArea {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (painter, adjustments) = (self.painter.borrow(), self.adjustments.borrow());
            let (Some(painter), Some((hadj, vadj))) = (painter.as_ref(), adjustments.as_ref()) else {
                return;
            };
            let (width, height) = (self.obj().width(), self.obj().height());
            let view = (hadj.value(), vadj.value(), hadj.page_size(), vadj.page_size());
            let (x, w) = whole_pixels(view.0, view.2, width);
            let (y, h) = whole_pixels(view.1, view.3, height);
            if w <= 0 || h <= 0 {
                return;
            }
            // A node of its own, moved into place: `Snapshot::translate`
            // would put the place into the node, and so into cairo.
            let part = gsk::CairoNode::new(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32));
            let c = part.draw_context();
            // The painter still works in the whole area's coordinates.
            c.translate(-f64::from(x), -f64::from(y));
            painter(&c, width, view);
            drop(c);
            let place = gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
            snapshot.append_node(gsk::TransformNode::new(&part, Some(&place)));
        }
    }
}

glib::wrapper! {
    pub struct PageArea(ObjectSubclass<imp::PageArea>)
        @extends gtk::DrawingArea, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PageArea {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Has `painter` paint the area, given its width and the part of it in
    /// view by the scrolled window's adjustments.
    pub fn set_painter(
        &self,
        hadj: gtk::Adjustment,
        vadj: gtk::Adjustment,
        painter: impl Fn(&cairo::Context, i32, View) + 'static,
    ) {
        *self.imp().adjustments.borrow_mut() = Some((hadj, vadj));
        *self.imp().painter.borrow_mut() = Some(Box::new(painter));
        self.queue_draw();
    }
}

impl Default for PageArea {
    fn default() -> Self {
        Self::new()
    }
}

/// The whole pixels that `length` from `start` on touches, and one more
/// either side (GTK places the area at whole pixels), within `size`: where
/// they start and how many.
fn whole_pixels(start: f64, length: f64, size: i32) -> (i32, i32) {
    let from = (start.floor() as i32).saturating_sub(1).clamp(0, size.max(0));
    let to = ((start + length).ceil() as i32).saturating_add(1).clamp(from, size.max(0));
    (from, to - from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_part_painted_covers_the_view_and_stays_inside() {
        assert_eq!(whole_pixels(0.0, 800.0, 5000), (0, 801));
        assert_eq!(whole_pixels(100.5, 800.0, 5000), (99, 803));
        assert_eq!(whole_pixels(25_000_000.0, 900.0, 25_000_900), (24_999_999, 901));
        assert_eq!(whole_pixels(0.0, 800.0, 300), (0, 300));
        assert_eq!(whole_pixels(900.0, 800.0, 300), (300, 0));
    }
}
