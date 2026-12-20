//! Layout of the document tabs in the top bar: every tab is equally wide,
//! whatever its name, as wide as `TAB_MAX` while the bar has room for that
//! and narrower (down to `TAB_MIN`) once it fills up - past that the strip
//! scrolls. Children without the `rl-tab` class (the new-tab button) keep
//! their natural width and follow the tabs, tucked `TUCK` pixels into the
//! last tab's (transparent) flare so they sit close to it.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// Width of a tab while the bar has room (logical pixels).
pub const TAB_MAX: i32 = 340;
/// Narrowest a tab gets before the strip starts to scroll.
pub const TAB_MIN: i32 = 120;

/// How far a child that follows a tab moves into that tab's flare.
pub const TUCK: i32 = 8;

/// The CSS class that marks a child as a tab.
pub const TAB_CLASS: &str = "rl-tab";

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TabStripLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for TabStripLayout {
        const NAME: &'static str = "InkpdfTabStripLayout";
        type Type = super::TabStripLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for TabStripLayout {}

    impl LayoutManagerImpl for TabStripLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let parts = Parts::of(widget);
            if orientation == gtk::Orientation::Horizontal {
                let tab_min = parts.tab_min.max(TAB_MIN);
                let tab_nat = parts.tab_min.max(TAB_MAX);
                let tuck = parts.tuck();
                (parts.tabs * tab_min + parts.others_min - tuck, parts.tabs * tab_nat + parts.others_nat - tuck, -1, -1)
            } else {
                let (mut min, mut nat) = (0, 0);
                for child in children(widget) {
                    let (child_min, child_nat, _, _) = child.measure(gtk::Orientation::Vertical, -1);
                    min = min.max(child_min);
                    nat = nat.max(child_nat);
                }
                (min, nat, -1, -1)
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let parts = Parts::of(widget);
            let tab_width = tab_width(width, &parts);
            let mut x = 0;
            let mut after_tab = false;
            for child in children(widget) {
                let is_tab = child.has_css_class(TAB_CLASS);
                let child_width = if is_tab {
                    tab_width
                } else {
                    if after_tab {
                        x -= TUCK;
                    }
                    child.measure(gtk::Orientation::Horizontal, -1).1
                };
                after_tab = is_tab;
                child.size_allocate(&gtk::Allocation::new(x, 0, child_width, height), -1);
                x += child_width;
            }
        }
    }
}

glib::wrapper! {
    pub struct TabStripLayout(ObjectSubclass<imp::TabStripLayout>) @extends gtk::LayoutManager;
}

impl Default for TabStripLayout {
    fn default() -> Self {
        glib::Object::new()
    }
}

/// What the strip holds: how many tabs, the widest minimum among them, and
/// the room everything else takes.
struct Parts {
    tabs: i32,
    tab_min: i32,
    others_min: i32,
    others_nat: i32,
}

impl Parts {
    /// The room saved by tucking the first child after the tabs in.
    fn tuck(&self) -> i32 {
        if self.tabs > 0 && self.others_nat > 0 { TUCK } else { 0 }
    }

    fn of(widget: &gtk::Widget) -> Self {
        let mut parts = Parts { tabs: 0, tab_min: 0, others_min: 0, others_nat: 0 };
        for child in children(widget) {
            let (min, nat, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
            if child.has_css_class(TAB_CLASS) {
                parts.tabs += 1;
                parts.tab_min = parts.tab_min.max(min);
            } else {
                parts.others_min += min;
                parts.others_nat += nat;
            }
        }
        parts
    }
}

/// The width each tab gets when the strip is `width` wide.
fn tab_width(width: i32, parts: &Parts) -> i32 {
    if parts.tabs == 0 {
        return 0;
    }
    let lower = parts.tab_min.max(TAB_MIN);
    let upper = parts.tab_min.max(TAB_MAX);
    ((width - parts.others_nat + parts.tuck()) / parts.tabs).clamp(lower, upper)
}

/// The children that take part in layout, in order.
fn children(widget: &gtk::Widget) -> impl Iterator<Item = gtk::Widget> {
    std::iter::successors(widget.first_child(), |child| child.next_sibling()).filter(|child| child.should_layout())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(tabs: i32) -> Parts {
        Parts { tabs, tab_min: 60, others_min: 40, others_nat: 40 }
    }

    #[test]
    fn tabs_are_full_width_while_there_is_room() {
        assert_eq!(tab_width(2000, &parts(3)), TAB_MAX);
    }

    #[test]
    fn tabs_share_the_room_once_it_runs_out() {
        // 1000 - 40 for the new-tab button + 8 tucked in, over 4 tabs.
        assert_eq!(tab_width(1000, &parts(4)), 242);
    }

    #[test]
    fn tabs_stop_shrinking_at_the_minimum() {
        assert_eq!(tab_width(500, &parts(10)), TAB_MIN);
    }
}
