//! Layout of an item with rounded flares (see `widgets::flare`) that take
//! no room of their own: the item is as big as its middle child, and the
//! first and last child - the flares - are placed just outside it, before
//! and after it along `orientation`, overlapping whatever is there. That
//! lets the sidebar's section buttons sit close together while the active
//! one still curves out into the edge they stand on. A horizontal item has
//! its flares left and right of it instead, at its bottom edge.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FlareLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for FlareLayout {
        const NAME: &'static str = "InkpdfFlareLayout";
        type Type = super::FlareLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for FlareLayout {}

    impl LayoutManagerImpl for FlareLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            // Measure every child (GTK expects it), but only the middle one
            // counts.
            let parts = Parts::of(widget);
            for flare in [&parts.before, &parts.after].into_iter().flatten() {
                flare.measure(orientation, -1);
            }
            match parts.main {
                Some(main) => {
                    let (min, nat, _, _) = main.measure(orientation, for_size);
                    (min, nat, -1, -1)
                }
                None => (0, 0, -1, -1),
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let parts = Parts::of(widget);
            if let Some(main) = &parts.main {
                main.size_allocate(&gtk::Allocation::new(0, 0, width, height), -1);
            }
            // A vertical item has its flares above and below, at the trailing
            // edge; a horizontal one left and right, at the bottom edge.
            let horizontal = widget
                .dynamic_cast_ref::<gtk::Orientable>()
                .is_some_and(|o| o.orientation() == gtk::Orientation::Horizontal);
            for (flare, before) in [(&parts.before, true), (&parts.after, false)] {
                let Some(flare) = flare else { continue };
                let w = flare.measure(gtk::Orientation::Horizontal, -1).1;
                let h = flare.measure(gtk::Orientation::Vertical, -1).1;
                let at = if horizontal {
                    gtk::Allocation::new(if before { -w } else { width }, height - h, w, h)
                } else {
                    gtk::Allocation::new(width - w, if before { -h } else { height }, w, h)
                };
                flare.size_allocate(&at, -1);
            }
        }
    }
}

glib::wrapper! {
    /// Lays out [flare above, item, flare below] with the flares outside
    /// the item's bounds, at its trailing (right) edge - or, for a
    /// horizontal item, [flare left, item, flare right] at its bottom edge.
    pub struct FlareLayout(ObjectSubclass<imp::FlareLayout>) @extends gtk::LayoutManager;
}

impl Default for FlareLayout {
    fn default() -> Self {
        glib::Object::new()
    }
}

/// The three children: flare before, the item itself, flare after.
struct Parts {
    before: Option<gtk::Widget>,
    main: Option<gtk::Widget>,
    after: Option<gtk::Widget>,
}

impl Parts {
    fn of(widget: &gtk::Widget) -> Self {
        let before = widget.first_child();
        let main = before.as_ref().and_then(|c| c.next_sibling());
        let after = main.as_ref().and_then(|c| c.next_sibling());
        Parts { before, main, after }
    }
}
