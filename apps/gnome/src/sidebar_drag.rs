/* sidebar_drag.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Dragging accounts and groups in the account sidebar. What a drop at a
// place does and where it is marked is decided by
// `kontofux_app::sidebar_moves` (`drop_at`); this file connects that with
// the pointer.
//
// One drag source and one drop target sit on the list, not on its rows: a
// refresh may rebuild the rows while something is dragged (a sync), which
// then neither ends the drag nor leaves anything behind. What is dragged is
// an id, and everything is decided anew from the rows there are, at every
// motion and at the drop.
//
// - `GtkDragSource` starts only once the pointer left the system's drag
//   threshold, so a click still selects a row; starting cancels the list's
//   own click, so a drag selects nothing.
// - Touch never drags: there, moving scrolls and a long press opens the
//   menu, which offers the same moves.
// - The content is a type of this program: other programs can neither
//   receive nor offer it.
// - A place between rows is marked by one straight line, a widget over the
//   list in the middle of the gap (a row's own border or shadow would
//   follow its rounded corners). A drop into a group highlights its row.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};
use kontofux_app::accounts::AccountFilter;
use kontofux_app::sidebar_moves::{
    line_height, scroll_speed, DropMark, RowPlace, SidebarDrop, SidebarItem, SidebarMove,
};

use crate::accounts::{find_row, row_filter};

/// The dragged account or group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, glib::Boxed)]
#[boxed_type(name = "KontofuxDraggedSidebarItem")]
struct Dragged(SidebarItem);

/// What a drop of an item at a height of the list does, given its rows.
type FindDrop = Box<dyn Fn(SidebarItem, &[RowPlace], f64) -> Option<SidebarDrop>>;

/// Something dragged over the list.
#[derive(Debug, Clone, Copy)]
struct Hovering {
    item: SidebarItem,
    /// The pointer's height in the visible part of the list.
    y: f64,
}

/// The state of the list as a drop target. The list's controllers hold it,
/// and it holds the list weakly.
struct DropState {
    list: glib::WeakRef<gtk::ListBox>,
    /// The line between rows, over the list (see [`connect`]).
    line: glib::WeakRef<gtk::Widget>,
    find_drop: FindDrop,
    hovering: Cell<Option<Hovering>>,
    /// The group row a drop goes into.
    into: RefCell<Option<IntoMark>>,
    /// Whether the tick that scrolls near the edges runs.
    scrolling: Cell<bool>,
}

/// Lets the rows of `list` be dragged to another place: `find_drop` says
/// what a drop does (`None`: nothing, then it isn't offered), `on_drop` does
/// it. `line` marks a place between rows: a hidden widget over the list (in
/// a `GtkOverlay` whose child is the list), placed at the top, which this
/// moves down and shows. Connect it once per list.
pub(crate) fn connect(
    list: &gtk::ListBox,
    line: &impl IsA<gtk::Widget>,
    find_drop: impl Fn(SidebarItem, &[RowPlace], f64) -> Option<SidebarDrop> + 'static,
    on_drop: impl Fn(SidebarMove) + 'static,
) {
    let state = Rc::new(DropState {
        list: list.downgrade(),
        line: line.upcast_ref().downgrade(),
        find_drop: Box::new(find_drop),
        hovering: Cell::new(None),
        into: RefCell::default(),
        scrolling: Cell::new(false),
    });
    connect_source(list, &state);
    connect_target(list, state, on_drop);
}

fn connect_source(list: &gtk::ListBox, state: &Rc<DropState>) {
    let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
    // The dragged row's look, taken as the drag starts: the row itself may
    // be gone before it ends.
    let icon: Rc<RefCell<Option<DragIcon>>> = Rc::default();
    let weak = list.downgrade();
    let taken = Rc::clone(&icon);
    source.connect_prepare(move |source, x, y| {
        if source.current_event().is_some_and(|event| is_touch(event.event_type())) {
            return None;
        }
        let list = weak.upgrade()?;
        let row = list.row_at_y(y as i32)?;
        let item = SidebarItem::of(row_filter(&row)?)?;
        taken.replace(DragIcon::of(&row, &list, x, y));
        Some(gdk::ContentProvider::for_value(&Dragged(item).to_value()))
    });
    source.connect_drag_begin(move |_, drag| {
        if let Some(icon) = icon.take() {
            icon.show(drag);
        }
    });
    let state = Rc::clone(state);
    source.connect_drag_end(move |_, _, _| state.end());
    list.add_controller(source);
}

fn connect_target(list: &gtk::ListBox, state: Rc<DropState>, on_drop: impl Fn(SidebarMove) + 'static) {
    let target = gtk::DropTarget::new(Dragged::static_type(), gdk::DragAction::MOVE);
    // Known while hovering, not only at the drop: it decides the mark.
    target.set_preload(true);
    let entered = Rc::clone(&state);
    target.connect_enter(move |target, _, y| entered.hover(target, y));
    let moved = Rc::clone(&state);
    target.connect_motion(move |target, _, y| moved.hover(target, y));
    let left = Rc::clone(&state);
    target.connect_leave(move |_| left.end());
    target.connect_drop(move |_, value, _, y| {
        state.end();
        let Ok(Dragged(item)) = value.get::<Dragged>() else { return false };
        match state.drop_at(item, y) {
            Some(drop) => {
                on_drop(drop.change);
                true
            }
            None => false,
        }
    });
    list.add_controller(target);
}

/// Whether an event of this type comes from a touch screen.
fn is_touch(event: gdk::EventType) -> bool {
    use gdk::EventType;
    matches!(event, EventType::TouchBegin | EventType::TouchUpdate | EventType::TouchEnd | EventType::TouchCancel)
}

impl DropState {
    /// The pointer is at `y` of the list with what `target` was offered:
    /// marks the drop there. The answer says whether there is one.
    fn hover(self: &Rc<Self>, target: &gtk::DropTarget, y: f64) -> gdk::DragAction {
        // Not loaded yet: the next motion knows.
        let Some(Dragged(item)) = target.value_as::<Dragged>() else {
            return gdk::DragAction::empty();
        };
        let scrolled = self.adjustment().map_or(0.0, |adjustment| adjustment.value());
        self.hovering.set(Some(Hovering { item, y: y - scrolled }));
        self.scroll_near_edges();
        if self.show_mark(item, y) {
            gdk::DragAction::MOVE
        } else {
            gdk::DragAction::empty()
        }
    }

    /// Nothing is dragged over the list any more.
    fn end(&self) {
        self.hovering.set(None);
        self.into.take();
        if let Some(line) = self.line.upgrade() {
            line.set_visible(false);
        }
    }

    fn drop_at(&self, item: SidebarItem, y: f64) -> Option<SidebarDrop> {
        (self.find_drop)(item, &row_places(&self.list.upgrade()?), y)
    }

    /// Marks what a drop of `item` at `y` does; whether it does anything.
    fn show_mark(&self, item: SidebarItem, y: f64) -> bool {
        let Some(list) = self.list.upgrade() else { return false };
        let rows = row_places(&list);
        let mark = (self.find_drop)(item, &rows, y).map(|drop| drop.mark);
        let into = match mark {
            Some(DropMark::Into(row)) => Some(row),
            _ => None,
        };
        if self.into.borrow().as_ref().and_then(IntoMark::shows) != into {
            self.into.replace(into.and_then(|row| IntoMark::new(&list, row)));
        }
        let line = match mark {
            Some(DropMark::Line { above, account }) => line_height(&rows, above).map(|height| (height, account)),
            _ => None,
        };
        self.place_line(&list, line);
        mark.is_some()
    }

    /// Shows the line with its middle at `height` of `list`, indented for
    /// an account's place; hides it for `None`.
    fn place_line(&self, list: &gtk::ListBox, line: Option<(f64, bool)>) {
        let Some(widget) = self.line.upgrade() else { return };
        let Some((height, account)) = line else {
            widget.set_visible(false);
            return;
        };
        let thickness = widget.measure(gtk::Orientation::Vertical, -1).0.max(1);
        let top = (height - f64::from(thickness) / 2.0).round() as i32;
        widget.set_margin_top(top.clamp(0, (list.height() - thickness).max(0)));
        // As wide as the rows (their margins), an account's place as far in
        // as the accounts.
        let row = list.row_at_index(0).and_then(|row| row.compute_bounds(list));
        let (start, width) = row.map_or((0, list.width()), |bounds| (bounds.x() as i32, bounds.width() as i32));
        let start = start.max(0);
        let indent = if account { crate::sidebar_layout::indent_for(1).unwrap_or(0) } else { 0 };
        widget.set_margin_start(start + indent);
        widget.set_margin_end((list.width() - start - width).max(0));
        widget.set_visible(true);
    }

    /// The scrolling of the list: its value is the first visible height,
    /// its page the visible one.
    fn adjustment(&self) -> Option<gtk::Adjustment> {
        self.list.upgrade()?.adjustment()
    }

    /// Scrolls with every frame as long as the pointer is near the upper or
    /// lower edge.
    fn scroll_near_edges(self: &Rc<Self>) {
        if self.scroll_speed() == 0.0 || self.scrolling.replace(true) {
            return;
        }
        let Some(list) = self.list.upgrade() else { return };
        let state = Rc::downgrade(self);
        let last_frame = Cell::new(None);
        list.add_tick_callback(move |_, clock| {
            let Some(state) = state.upgrade() else { return glib::ControlFlow::Break };
            let now = clock.frame_time();
            // Microseconds; a long pause doesn't become a jump.
            let elapsed = last_frame.replace(Some(now)).map_or(0.0, |last| (now - last).clamp(0, 100_000) as f64 / 1e6);
            if state.scroll_by(elapsed) {
                glib::ControlFlow::Continue
            } else {
                state.scrolling.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    /// How fast the list scrolls now; 0 if nothing hovers near an edge.
    fn scroll_speed(&self) -> f64 {
        let (Some(hovering), Some(adjustment)) = (self.hovering.get(), self.adjustment()) else { return 0.0 };
        scroll_speed(hovering.y, adjustment.page_size())
    }

    /// Scrolls for `elapsed` seconds and marks what is under the resting
    /// pointer now; whether to go on.
    fn scroll_by(&self, elapsed: f64) -> bool {
        let speed = self.scroll_speed();
        let (Some(hovering), Some(adjustment)) = (self.hovering.get(), self.adjustment()) else { return false };
        if speed == 0.0 {
            return false;
        }
        adjustment.set_value(adjustment.value() + speed * elapsed);
        self.show_mark(hovering.item, hovering.y + adjustment.value());
        true
    }
}

/// Where the rows of `list` are, top to bottom.
fn row_places(list: &gtk::ListBox) -> Vec<RowPlace> {
    (0..)
        .map_while(|index| list.row_at_index(index))
        .filter_map(|row| {
            let bounds = row.compute_bounds(list)?;
            let top = f64::from(bounds.y());
            Some(RowPlace { filter: row_filter(&row)?, top, bottom: top + f64::from(bounds.height()) })
        })
        .collect()
}

/// The highlight of the group row a drop goes into: gone once this is
/// dropped, or with the row.
struct IntoMark {
    row: glib::WeakRef<gtk::ListBoxRow>,
    filter: AccountFilter,
}

/// The style class of the highlight (see `crate::style`).
const INTO_CLASS: &str = "kontofux-drop-into";

impl IntoMark {
    fn new(list: &gtk::ListBox, filter: AccountFilter) -> Option<Self> {
        let row = find_row(list, filter)?;
        row.add_css_class(INTO_CLASS);
        Some(IntoMark { row: row.downgrade(), filter })
    }

    /// The row highlighted; `None` if it is gone from the list.
    fn shows(&self) -> Option<AccountFilter> {
        self.row.upgrade().filter(|row| row.parent().is_some()).map(|_| self.filter)
    }
}

impl Drop for IntoMark {
    fn drop(&mut self) {
        if let Some(row) = self.row.upgrade() {
            row.remove_css_class(INTO_CLASS);
        }
    }
}

/// What the pointer carries: the picture of a row.
struct DragIcon {
    picture: gdk::Paintable,
    /// Where in the picture the pointer is.
    hotspot: (i32, i32),
}

impl DragIcon {
    /// `row` as it looks now, with the pointer at `x`, `y` of `list`.
    fn of(row: &gtk::ListBoxRow, list: &gtk::ListBox, x: f64, y: f64) -> Option<Self> {
        let bounds = row.compute_bounds(list)?;
        let hotspot = ((x - f64::from(bounds.x())) as i32, (y - f64::from(bounds.y())) as i32);
        Some(DragIcon { picture: gtk::WidgetPaintable::new(Some(row)).current_image(), hotspot })
    }

    fn show(self, drag: &gdk::Drag) {
        let picture = gtk::Picture::for_paintable(&self.picture);
        picture.set_can_shrink(false);
        // A row has no background of its own.
        picture.add_css_class("kontofux-dragged-row");
        if let Ok(icon) = gtk::DragIcon::for_drag(drag).downcast::<gtk::DragIcon>() {
            icon.set_child(Some(&picture));
            drag.set_hotspot(self.hotspot.0, self.hotspot.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_touch_never_drags() {
        use gdk::EventType;
        for touch in [EventType::TouchBegin, EventType::TouchUpdate, EventType::TouchEnd] {
            assert!(is_touch(touch), "{touch:?}");
        }
        for pointer in [EventType::ButtonPress, EventType::MotionNotify] {
            assert!(!is_touch(pointer), "{pointer:?}");
        }
    }

    /// The rows of the groups 1 and 2 without accounts.
    fn list() -> gtk::ListBox {
        let list = gtk::ListBox::new();
        fill(&list);
        list
    }

    fn fill(list: &gtk::ListBox) {
        for name in ["all-accounts", "group:1", "group:2"] {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(name);
            list.append(&row);
        }
    }

    /// The state of `list`, where an account's drop always goes into group
    /// `row`, and a group's before it (a line).
    fn state(list: &gtk::ListBox, line: &gtk::Box, row: &Rc<Cell<Option<u64>>>) -> DropState {
        let row = Rc::clone(row);
        DropState {
            list: list.downgrade(),
            line: line.upcast_ref::<gtk::Widget>().downgrade(),
            find_drop: Box::new(move |item, _, _| {
                let group = row.get()?;
                Some(match item {
                    SidebarItem::Account(id) => SidebarDrop {
                        change: SidebarMove::Account { id, group, before: None },
                        mark: DropMark::Into(AccountFilter::Group(group)),
                    },
                    SidebarItem::Group(id) => SidebarDrop {
                        change: SidebarMove::Group { id, before: Some(group) },
                        mark: DropMark::Line { above: Some(AccountFilter::Group(group)), account: false },
                    },
                })
            }),
            hovering: Cell::new(None),
            into: RefCell::default(),
            scrolling: Cell::new(false),
        }
    }

    /// The indexes of the marked rows.
    fn marked(list: &gtk::ListBox) -> Vec<i32> {
        (0..)
            .map_while(|index| Some((index, list.row_at_index(index)?)))
            .filter(|(_, row)| row.has_css_class(INTO_CLASS))
            .map(|(index, _)| index)
            .collect()
    }

    #[test]
    fn one_row_is_marked_at_most_and_none_once_the_drag_left_or_ended() {
        crate::display_test::with_gtk(|| {
            let (list, line) = (list(), gtk::Box::new(gtk::Orientation::Horizontal, 0));
            let target = Rc::new(Cell::new(Some(1)));
            let state = state(&list, &line, &target);
            let item = SidebarItem::Account(7);

            assert!(state.show_mark(item, 0.0));
            assert_eq!(marked(&list), [1]);
            target.set(Some(2));
            assert!(state.show_mark(item, 0.0));
            assert_eq!(marked(&list), [2], "the mark follows the pointer");
            target.set(None);
            assert!(!state.show_mark(item, 0.0));
            assert_eq!(marked(&list), Vec::<i32>::new(), "where a drop does nothing");

            target.set(Some(1));
            state.show_mark(item, 0.0);
            state.end();
            assert_eq!(marked(&list), Vec::<i32>::new(), "left, dropped or cancelled");
        });
    }

    /// A refresh during the drag makes the rows anew.
    #[test]
    fn rebuilt_rows_are_marked_anew() {
        crate::display_test::with_gtk(|| {
            let (list, line) = (list(), gtk::Box::new(gtk::Orientation::Horizontal, 0));
            let target = Rc::new(Cell::new(Some(1)));
            let state = state(&list, &line, &target);
            let item = SidebarItem::Account(7);
            state.show_mark(item, 0.0);
            // Something still holds the old row (as an animation would).
            let old = list.row_at_index(1).unwrap();

            list.remove_all();
            fill(&list);
            assert_eq!(marked(&list), Vec::<i32>::new());
            state.show_mark(item, 0.0);

            assert_eq!(marked(&list), [1]);
            assert!(!old.has_css_class("kontofux-drop-into"));
            state.end();
            assert_eq!(marked(&list), Vec::<i32>::new());
        });
    }

    /// A line or a highlighted row, never both, and nothing once the drag
    /// left.
    #[test]
    fn a_place_between_rows_shows_the_line_and_no_highlight() {
        crate::display_test::with_gtk(|| {
            let (list, line) = (list(), gtk::Box::new(gtk::Orientation::Horizontal, 0));
            line.set_visible(false);
            let target = Rc::new(Cell::new(Some(2)));
            let state = state(&list, &line, &target);

            assert!(state.show_mark(SidebarItem::Group(1), 0.0));
            assert!(line.is_visible());
            assert_eq!(line.margin_start(), 0, "a group's place isn't indented");
            assert_eq!(marked(&list), Vec::<i32>::new());

            assert!(state.show_mark(SidebarItem::Account(7), 0.0));
            assert!(!line.is_visible(), "into a group: its row is highlighted instead");
            assert_eq!(marked(&list), [2]);

            state.show_mark(SidebarItem::Group(1), 0.0);
            state.end();
            assert!(!line.is_visible());
            assert_eq!(marked(&list), Vec::<i32>::new());
        });
    }

    #[test]
    fn the_controllers_do_not_keep_the_list_alive() {
        crate::display_test::with_gtk(|| {
            let (list, line) = (list(), gtk::Box::new(gtk::Orientation::Horizontal, 0));
            connect(&list, &line, |_, _, _| None, |_| {});
            let weak = list.downgrade();
            drop(list);
            assert!(weak.upgrade().is_none());
        });
    }
}
