//! Put a row at the end of its line, as wide as its text needs.
//!
//! `Align::End` looks much the same, but asks a wrapping label which width goes
//! with its height. GTK answers that by laying the text out again and again,
//! which takes tens of milliseconds for a long prompt.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct EndRowLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for EndRowLayout {
        const NAME: &'static str = "AgtkEndRowLayout";
        type Type = super::EndRowLayout;
        type ParentType = gtk::LayoutManager;
    }
    impl ObjectImpl for EndRowLayout {}
    impl LayoutManagerImpl for EndRowLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let (minimum, natural) = if orientation == gtk::Orientation::Horizontal {
                children(widget)
                    .map(|child| width_range(&child))
                    .fold((0, 0), |sum, range| (sum.0 + range.0, sum.1 + range.1))
            } else {
                let width = if for_size < 0 { i32::MAX } else { for_size };
                widths(widget, width)
                    .into_iter()
                    .map(|(child, width)| child.measure(orientation, width))
                    .fold((0, 0), |most, size| {
                        (most.0.max(size.0), most.1.max(size.1))
                    })
            };
            (minimum, natural, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let widths = widths(widget, width);
            let mut x = width - widths.iter().map(|(_, width)| width).sum::<i32>();
            for (child, width) in widths {
                let place = gtk::graphene::Point::new(x as f32, 0.0);
                let transform = gtk::gsk::Transform::new().translate(&place);
                child.allocate(width, height, -1, Some(transform));
                x += width;
            }
        }
    }

    fn children(widget: &gtk::Widget) -> impl Iterator<Item = gtk::Widget> + use<> {
        std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .filter(gtk::Widget::should_layout)
    }

    /// The smallest and the natural width, whatever the height.
    fn width_range(child: &gtk::Widget) -> (i32, i32) {
        let (minimum, natural, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
        (minimum, natural)
    }

    /// Each child with its width in a row this wide: the last one, which holds
    /// the text, gives way when there is no room for all of it.
    fn widths(widget: &gtk::Widget, room: i32) -> Vec<(gtk::Widget, i32)> {
        let mut widths: Vec<_> = children(widget)
            .map(|child| {
                let natural = width_range(&child).1;
                (child, natural)
            })
            .collect();
        if let Some(((child, last), others)) = widths.split_last_mut() {
            let others: i32 = others.iter().map(|(_, width)| width).sum();
            *last = (*last).min(room - others).max(width_range(child).0);
        }
        widths
    }
}

glib::wrapper! {
    pub struct EndRowLayout(ObjectSubclass<imp::EndRowLayout>) @extends gtk::LayoutManager;
}

/// A row for `children`, of which the last one holds the text.
pub fn end_row(children: &[&gtk::Widget]) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.set_layout_manager(Some(glib::Object::new::<EndRowLayout>()));
    for child in children {
        row.append(*child);
    }
    row
}
