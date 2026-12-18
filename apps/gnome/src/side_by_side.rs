/* side_by_side.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Widgets beside each other where all of them fit in whole lines, else below
// each other: a text and the buttons that go with it. And the figures at the
// end of a row, in whole lines where it has room for them
// (`in_whole_lines`).
//
// Why not a `GtkBox`: it asks a child how wide it wants to be for the height
// it has, and a label that may wrap answers with the least width at which
// its text still fits that height. A row is high enough for two lines, so
// "Booked" came out as "Bo-/oked" beside an empty half of the row, and
// "Transfer" beside a wide button as "Trans-/fer". `AdwWrapBox` asks for
// whole lines, but as the suffix of an `AdwActionRow` it is in such a box
// itself. This layout asks for whole lines, whatever height it is asked for,
// and gives every child that width if there is room for it at all.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// The room between two widgets, beside and below each other.
const SPACING: i32 = 6;

/// How many widgets are on each line, the first being the one the others go
/// with: all on one if they fit into `room` at their natural widths, else the
/// first alone and as many of the others on each line as fit.
fn lines(naturals: &[i32], room: i32) -> Vec<usize> {
    let width = |widgets: &[i32]| widgets.iter().sum::<i32>() + SPACING * (widgets.len() as i32 - 1);
    let others = match naturals {
        [] => return Vec::new(),
        all if width(all) <= room => return vec![all.len()],
        [_, others @ ..] => others,
    };
    let mut lines = vec![1];
    let mut start = 0;
    for next in 0..others.len() {
        if next > start && width(&others[start..=next]) > room {
            lines.push(next - start);
            start = next;
        }
    }
    lines.extend(Some(others.len() - start).filter(|rest| *rest > 0));
    lines
}

/// Where the widgets of one line start and how wide they are: in a line
/// that has all of them (`whole`) the first takes the room the others
/// leave, so they are at its end; in others they start at its start, as wide
/// as they like, a single text as wide as there is room.
fn places(naturals: &[i32], whole: bool, room: i32) -> Vec<(i32, i32)> {
    let others: i32 = naturals.iter().skip(1).map(|natural| natural + SPACING).sum();
    let mut x = 0;
    naturals
        .iter()
        .enumerate()
        .map(|(index, &natural)| {
            let width = if whole && index == 0 { room - others } else { natural.min(room) };
            let place = (x, width);
            x += width + SPACING;
            place
        })
        .collect()
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SideBySideLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for SideBySideLayout {
        const NAME: &'static str = "KontofuxSideBySideLayout";
        type Type = super::SideBySideLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for SideBySideLayout {}

    impl LayoutManagerImpl for SideBySideLayout {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let children = children(widget);
            let widths = widths(&children);
            let least = widths.iter().map(|(least, _)| *least).max().unwrap_or(0);
            let spacing = SPACING * (children.len() as i32 - 1).max(0);
            let natural = widths.iter().map(|(_, natural)| *natural).sum::<i32>() + spacing;
            if orientation == gtk::Orientation::Horizontal {
                // Whatever the height (`for_size`): see the module's comment.
                return (least, natural, -1, -1);
            }
            let room = if for_size < 0 { natural } else { for_size.max(least) };
            let height = height_of(&laid_out(&children, &widths, room));
            (height, height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _: i32) {
            let children = children(widget);
            let lines = laid_out(&children, &widths(&children), width);
            let mut y = ((height - height_of(&lines)) / 2).max(0);
            for line in lines {
                for (child, (x, child_width)) in line.children {
                    let x = if widget.direction() == gtk::TextDirection::Rtl { width - x - child_width } else { x };
                    child.size_allocate(&gtk::Allocation::new(x, y, child_width, line.height), -1);
                }
                y += line.height + SPACING;
            }
        }
    }

    /// One line: its widgets, each with its place ([`places`]), and the
    /// height they need.
    struct Line<'a> {
        children: Vec<(&'a gtk::Widget, (i32, i32))>,
        height: i32,
    }

    /// The height `lines` need below each other.
    fn height_of(lines: &[Line<'_>]) -> i32 {
        lines.iter().map(|line| line.height).sum::<i32>() + SPACING * (lines.len() as i32 - 1).max(0)
    }

    fn laid_out<'a>(children: &'a [gtk::Widget], widths: &[(i32, i32)], room: i32) -> Vec<Line<'a>> {
        let naturals: Vec<i32> = widths.iter().map(|(_, natural)| *natural).collect();
        let lines = lines(&naturals, room);
        let whole = lines.len() == 1;
        let mut rest = children.iter().zip(&naturals);
        let line = |count: usize| {
            let (children, naturals): (Vec<&gtk::Widget>, Vec<i32>) = rest.by_ref().take(count).unzip();
            let children: Vec<_> = children.into_iter().zip(places(&naturals, whole, room)).collect();
            let heights =
                children.iter().map(|(child, (_, width))| child.measure(gtk::Orientation::Vertical, *width).0);
            let height = heights.max().unwrap_or(0);
            Line { children, height }
        };
        lines.into_iter().map(line).collect()
    }

    fn children(widget: &gtk::Widget) -> Vec<gtk::Widget> {
        std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .filter(gtk::Widget::should_layout)
            .collect()
    }

    /// The least and natural widths of `children`, their texts in whole
    /// lines.
    fn widths(children: &[gtk::Widget]) -> Vec<(i32, i32)> {
        children
            .iter()
            .map(|child| {
                let (least, natural, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                (least, natural)
            })
            .collect()
    }
}

glib::wrapper! {
    /// Lays out the children of [`side_by_side`].
    pub struct SideBySideLayout(ObjectSubclass<imp::SideBySideLayout>) @extends gtk::LayoutManager;
}

/// `children` beside each other where all fit in whole lines, the first
/// taking the room the others leave; else the first above the others. Needs
/// no more width than the widest of them can be made.
pub(crate) fn side_by_side(children: &[&gtk::Widget]) -> gtk::Box {
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    container.set_layout_manager(Some(glib::Object::new::<SideBySideLayout>()));
    for child in children {
        container.append(*child);
    }
    container
}

/// Figures up to this wide never break in [`in_whole_lines`]: half the row
/// of GNOME's least window (360 px, less a page's margins), the texts beside
/// keeping the other half.
const WHOLE_FIGURES: i32 = (360 - 2 * 12) / 2;

mod whole {
    use super::*;

    #[derive(Default)]
    pub struct WholeLinesLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for WholeLinesLayout {
        const NAME: &'static str = "KontofuxWholeLinesLayout";
        type Type = super::WholeLinesLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WholeLinesLayout {}

    impl LayoutManagerImpl for WholeLinesLayout {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child().filter(gtk::Widget::should_layout) else {
                return (0, 0, -1, -1);
            };
            let (least, natural, ..) = child.measure(gtk::Orientation::Horizontal, -1);
            if orientation == gtk::Orientation::Horizontal {
                // Whatever the height (`for_size`): see `in_whole_lines`.
                return (least.max(natural.min(WHOLE_FIGURES)), natural, -1, -1);
            }
            let width = if for_size < 0 { natural } else { for_size.max(least) };
            let (least_height, natural_height, ..) = child.measure(gtk::Orientation::Vertical, width);
            (least_height, natural_height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _: i32) {
            if let Some(child) = widget.first_child().filter(gtk::Widget::should_layout) {
                child.size_allocate(&gtk::Allocation::new(0, 0, width, height), -1);
            }
        }
    }
}

glib::wrapper! {
    /// Lays out the child of [`in_whole_lines`].
    pub struct WholeLinesLayout(ObjectSubclass<whole::WholeLinesLayout>) @extends gtk::LayoutManager;
}

/// `figures`, an amount or a box of them, for the end of a row, beside a
/// title (in an `AdwActionRow`'s suffixes) or a name (in a horizontal box):
/// in one line wherever the row has room for them, so the texts beside give
/// way first. They break only where they are wider than [`WHOLE_FIGURES`]
/// and the row has no room for them: with large text in a narrow window.
///
/// A wrapping label put there itself breaks as the row's height allows (see
/// the module's comment): beside a title and a subtitle, "-54,10 €" as
/// "-54," and "10 €". Asking for whole lines alone isn't enough: the box
/// asks the texts beside how wide they want to be for its height too, a
/// long title answers with nearly all of the row, and the figures would
/// get no more than their least width. So they claim their natural width,
/// up to [`WHOLE_FIGURES`], as the least they need.
///
/// Shown only while `figures` are, so a box's spacing isn't kept for them.
pub(crate) fn in_whole_lines(figures: &impl IsA<gtk::Widget>) -> gtk::Box {
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    container.set_layout_manager(Some(glib::Object::new::<WholeLinesLayout>()));
    container.append(figures);
    figures.bind_property("visible", &container, "visible").sync_create().build();
    container
}

/// Whether [`in_whole_lines`] keeps `figures` in whole lines whatever is
/// beside them: whether they are at most [`WHOLE_FIGURES`] wide.
#[cfg(test)]
pub(crate) fn always_whole(figures: &impl IsA<gtk::Widget>) -> bool {
    figures.measure(gtk::Orientation::Horizontal, -1).1 <= WHOLE_FIGURES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_share_a_line_only_if_they_fit_in_whole() {
        // Widths, room, how many are on each line.
        type Case = (&'static [i32], i32, &'static [usize]);
        let cases: [Case; 9] = [
            (&[], 100, &[]),
            (&[50], 100, &[1]),
            // Wider than the room: wraps in its line.
            (&[500], 100, &[1]),
            (&[50, 44], 100, &[2]),
            (&[51, 44], 100, &[1, 1]),
            (&[500, 40, 40], 100, &[1, 2]),
            (&[500, 60, 60], 100, &[1, 1, 1]),
            (&[500, 60, 30, 60], 100, &[1, 2, 1]),
            (&[10, 400, 20], 100, &[1, 1, 1]),
        ];
        for (naturals, room, expected) in cases {
            assert_eq!(lines(naturals, room), expected, "{naturals:?} in {room}");
        }
    }

    #[test]
    fn the_first_takes_what_the_others_leave() {
        assert_eq!(places(&[50, 20, 10], true, 200), [(0, 158), (164, 20), (190, 10)]);
        assert_eq!(places(&[50], true, 200), [(0, 200)]);
        // Below each other: as wide as they like, if there is room.
        assert_eq!(places(&[40, 30], false, 200), [(0, 40), (46, 30)]);
        assert_eq!(places(&[500], false, 200), [(0, 200)]);
    }

    /// A wrapping label in a row that is high enough for two lines: what
    /// [`gtk::Box`] would squeeze (see the module's comment).
    #[test]
    fn figures_in_whole_lines_are_shown_only_while_they_are() {
        crate::display_test::with_gtk(|| {
            let figures = gtk::Label::new(Some("-54,10 €"));
            let container = in_whole_lines(&figures);
            figures.set_visible(false);
            assert!(!container.is_visible());
            figures.set_visible(true);
            assert!(container.is_visible());
        });
    }

    #[test]
    fn a_label_keeps_its_line_in_a_high_row() {
        crate::display_test::with_gtk(|| {
            let label = || {
                let label = gtk::Label::builder().label("Booked").wrap(true).build();
                label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                label
            };
            let (text, figure) = (label(), label());
            text.set_hexpand(true);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            row.append(&text);
            row.append(&side_by_side(&[figure.upcast_ref()]));
            row.measure(gtk::Orientation::Horizontal, -1);
            row.measure(gtk::Orientation::Vertical, 400);
            row.allocate(400, 100, -1, None);
            assert_eq!(figure.layout().line_count(), 1);
            assert!(figure.width() >= figure.measure(gtk::Orientation::Horizontal, -1).1);
        });
    }
}
