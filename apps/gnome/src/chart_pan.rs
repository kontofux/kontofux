/* chart_pan.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Horizontal panning of a chart's plot inside a vertically scrolling page.
//
// A chart with a long history is wider than its space. It used to sit in a
// horizontal-only `GtkScrolledWindow`, whose scroll controller stops every
// scroll event while it can scroll in either direction: a vertical wheel or
// touchpad scroll over the chart never reached the page. `GtkScrolledWindow`
// can't be told otherwise, so the plot pans without one: the `DrawingArea`
// is as wide as its space, and a `ChartPan` keeps an own adjustment (upper =
// the content width, page = the allocated width) whose value the draw
// functions translate by and that a `GtkScrollbar` below the chart shows.
// Its scroll controller pans on horizontal scrolling and Shift+wheel and
// lets everything else through to the page, which keeps its kinetic
// scrolling; a touchpad gesture keeps the axis it started with, so a
// slightly diagonal vertical swipe never pans. Clicks and tooltips add the
// offset to their position (`content_x`). The scrollbar scrolls the same
// way: GTK's own handling would pan the chart with a vertical wheel, too,
// and stop the page whenever the pointer crosses the thin strip.
//
// The decisions are pure functions (`route_scroll`, `panned`, `revealed`,
// `is_at_end`), tested without a display.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

/// The axis of a scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    Horizontal,
    Vertical,
}

/// Where a scroll event over the chart goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ScrollRoute {
    /// On to the page (and its scrolled window).
    Page,
    /// Pans the chart by this delta, in the event's unit.
    Pan(f64),
}

/// The axis a scroll by (`dx`, `dy`) mostly moves along; `None` if it
/// doesn't move.
pub(crate) fn dominant_axis(dx: f64, dy: f64) -> Option<Axis> {
    if dx == 0.0 && dy == 0.0 {
        None
    } else if dx.abs() > dy.abs() {
        Some(Axis::Horizontal)
    } else {
        Some(Axis::Vertical)
    }
}

/// Where a scroll by (`dx`, `dy`) goes: a horizontal one, or a vertical one
/// with Shift held, pans the chart if there is something to pan
/// (`can_pan`); everything else, Ctrl+scroll included (charts don't zoom),
/// goes to the page. `locked` is the axis of the touchpad gesture the event
/// belongs to, which wins over the event's own direction.
pub(crate) fn route_scroll(
    dx: f64,
    dy: f64,
    shift: bool,
    ctrl: bool,
    can_pan: bool,
    locked: Option<Axis>,
) -> ScrollRoute {
    if ctrl || !can_pan {
        return ScrollRoute::Page;
    }
    match locked.or_else(|| dominant_axis(dx, dy)) {
        Some(Axis::Horizontal) => ScrollRoute::Pan(dx),
        Some(Axis::Vertical) if shift => ScrollRoute::Pan(dy),
        Some(Axis::Vertical) | None => ScrollRoute::Page,
    }
}

/// The value after panning `value` by `delta`, kept within the bounds of an
/// adjustment from `lower` to `upper` showing `page` of it.
pub(crate) fn panned(value: f64, delta: f64, lower: f64, upper: f64, page: f64) -> f64 {
    (value + delta).clamp(lower, (upper - page).max(lower))
}

/// The value that shows the content from `left` to `right` in a viewport
/// `page` wide at `value`, moving only as far as needed (to its start if it
/// is wider than the viewport).
pub(crate) fn revealed(value: f64, left: f64, right: f64, page: f64) -> f64 {
    if left < value || right - left > page {
        left.max(0.0)
    } else if right > value + page {
        (right - page).max(0.0)
    } else {
        value
    }
}

/// Whether a position is at the end (newest data), with a pixel of slack
/// for rounding: the chart keeps following the newest data while it is.
pub(crate) fn is_at_end(value: f64, upper: f64, page_size: f64) -> bool {
    value >= upper - page_size - 1.0
}

/// The adjustment's upper bound and value for content `content_width` wide
/// in a viewport `page` wide (0 before the layout), from `value`: at the end
/// while `follows_end`, else showing `reveal` if given, else kept within
/// the bounds. A narrower content fills the viewport.
pub(crate) fn position(
    content_width: f64,
    page: f64,
    value: f64,
    follows_end: bool,
    reveal: Option<(f64, f64)>,
) -> (f64, f64) {
    let upper = content_width.max(page);
    let value = match reveal {
        _ if follows_end => upper - page,
        Some((left, right)) => revealed(value, left, right, page),
        None => value,
    };
    (upper, panned(value, 0.0, 0.0, upper, page))
}

/// Turns off the scrollbar's own scroll handling, which takes a scroll in
/// any direction; dragging, clicks and keys stay. Should a later GTK handle
/// scrolling differently, the scrollbar just keeps doing so.
fn ignore_scrolling(scrollbar: &gtk::Scrollbar) {
    let mut part = scrollbar.first_child();
    while let Some(current) = part {
        for controller in scroll_controllers(&current) {
            controller.set_propagation_phase(gtk::PropagationPhase::None);
        }
        part = current.next_sibling();
    }
}

/// The scroll controllers of `widget` itself.
fn scroll_controllers(widget: &gtk::Widget) -> Vec<gtk::EventControllerScroll> {
    let controllers = widget.observe_controllers();
    (0..controllers.n_items()).filter_map(|index| controllers.item(index).and_downcast()).collect()
}

/// How far one step of a mouse wheel pans a viewport `page` wide: the
/// distance `GtkScrolledWindow` scrolls, so the chart feels like the page.
fn wheel_step(page: f64) -> f64 {
    page.max(1.0).powf(2.0 / 3.0)
}

#[derive(Debug, Default)]
struct State {
    /// The width the chart's content asks for.
    content_width: Cell<f64>,
    /// The chart shows (and keeps showing) its end; cleared when the user
    /// pans away from it.
    follows_end: Cell<bool>,
    /// Set while the pan moves the adjustment itself, not the user.
    moving: Cell<bool>,
    /// A span to bring into view once the plot has a width.
    pending_reveal: Cell<Option<(f64, f64)>>,
    /// A touchpad gesture is running, locked to this axis once it moved.
    gesture: Cell<Option<Option<Axis>>>,
}

/// The pan of one chart's plot; see the module documentation. Cheap to
/// clone: the clones share the adjustment and state.
#[derive(Debug, Clone)]
pub(crate) struct ChartPan {
    adjustment: gtk::Adjustment,
    state: Rc<State>,
}

impl ChartPan {
    /// Makes `plot` pan over its content, shown by `scrollbar` (visible only
    /// while there is something to pan); `axis` is redrawn with the plot,
    /// since its scale follows the visible slice.
    pub(crate) fn new(plot: &gtk::DrawingArea, axis: &gtk::DrawingArea, scrollbar: &gtk::Scrollbar) -> Self {
        let pan = ChartPan { adjustment: gtk::Adjustment::default(), state: Rc::default() };
        scrollbar.set_adjustment(Some(&pan.adjustment));
        scrollbar.set_visible(false);

        let (weak_plot, weak_axis) = (plot.downgrade(), axis.downgrade());
        let state = Rc::downgrade(&pan.state);
        pan.adjustment.connect_value_changed(move |adjustment| {
            for area in [weak_plot.upgrade(), weak_axis.upgrade()].into_iter().flatten() {
                area.queue_draw();
            }
            if let Some(state) = state.upgrade() {
                if !state.moving.get() {
                    state.follows_end.set(is_at_end(adjustment.value(), adjustment.upper(), adjustment.page_size()));
                }
            }
        });
        let weak_scrollbar = scrollbar.downgrade();
        pan.adjustment.connect_changed(move |adjustment| {
            if let Some(scrollbar) = weak_scrollbar.upgrade() {
                scrollbar.set_visible(adjustment.upper() - adjustment.page_size() > 0.5);
            }
        });

        let resized = pan.clone();
        plot.connect_resize(move |_, width, _| resized.relayout(f64::from(width)));
        plot.add_controller(pan.scroll_controller());
        ignore_scrolling(scrollbar);
        scrollbar.add_controller(pan.scroll_controller());
        pan
    }

    /// The pan's position: how far the content is moved to the left.
    pub(crate) fn offset(&self) -> f64 {
        self.adjustment.value()
    }

    /// The visible width, 0 before the plot is laid out.
    pub(crate) fn page_size(&self) -> f64 {
        self.adjustment.page_size()
    }

    /// The width the plot draws over: its content's, at least the visible
    /// width (a narrow content is stretched over the plot).
    pub(crate) fn extent(&self) -> f64 {
        self.adjustment.upper()
    }

    /// The content coordinate of `x` on the plot (a click, a tooltip).
    pub(crate) fn content_x(&self, x: f64) -> f64 {
        x + self.offset()
    }

    /// Sets the width the content asks for, keeping the position (or the
    /// end, while following it).
    pub(crate) fn set_content_width(&self, width: f64) {
        self.state.content_width.set(width.max(0.0));
        self.relayout(self.page_size());
    }

    /// Shows the end of the content, and keeps showing it (also when the
    /// plot is resized) until the user pans away from it.
    pub(crate) fn follow_end(&self) {
        self.state.follows_end.set(true);
        self.state.pending_reveal.set(None);
        self.relayout(self.page_size());
    }

    /// Brings the content from `left` to `right` into view, moving only as
    /// far as needed; before the plot is laid out, once it is.
    pub(crate) fn reveal(&self, left: f64, right: f64) {
        self.state.follows_end.set(false);
        self.state.pending_reveal.set(Some((left, right)));
        self.relayout(self.page_size());
    }

    /// Fits the adjustment to a plot `page` wide and the content width,
    /// at the position the state asks for.
    fn relayout(&self, page: f64) {
        let state = &self.state;
        let reveal = if page > 0.0 { state.pending_reveal.take() } else { None };
        let (upper, value) =
            position(state.content_width.get(), page, self.adjustment.value(), state.follows_end.get(), reveal);
        state.moving.set(true);
        self.adjustment.configure(value, 0.0, upper, 40.0, (page * 0.9).max(1.0), page);
        state.moving.set(false);
    }

    /// Pans by `delta` pixels, as the user.
    fn pan_by(&self, delta: f64) {
        let adjustment = &self.adjustment;
        adjustment.set_value(panned(adjustment.value(), delta, 0.0, adjustment.upper(), adjustment.page_size()));
    }

    fn can_pan(&self) -> bool {
        self.adjustment.upper() - self.adjustment.page_size() > 0.5
    }

    /// Pans on horizontal scrolling and Shift+wheel; the rest goes on.
    fn scroll_controller(&self) -> gtk::EventControllerScroll {
        let controller = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let state = Rc::downgrade(&self.state);
        controller.connect_scroll_begin(move |_| {
            if let Some(state) = state.upgrade() {
                state.gesture.set(Some(None));
            }
        });
        let state = Rc::downgrade(&self.state);
        controller.connect_scroll_end(move |_| {
            if let Some(state) = state.upgrade() {
                state.gesture.set(None);
            }
        });
        // The plot (or scrollbar) owns the controller; the pan owns
        // neither.
        let pan = self.clone();
        controller.connect_scroll(move |controller, dx, dy| {
            let wheel = controller.unit() == gdk::ScrollUnit::Wheel;
            // A wheel has no gestures (and may never end one); a touchpad
            // gesture's first movement decides its axis.
            let locked = match pan.state.gesture.get() {
                _ if wheel => None,
                Some(None) => {
                    let axis = dominant_axis(dx, dy);
                    pan.state.gesture.set(Some(axis));
                    axis
                }
                Some(axis) => axis,
                None => None,
            };
            let modifiers = controller.current_event_state();
            let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            let ctrl = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            match route_scroll(dx, dy, shift, ctrl, pan.can_pan(), locked) {
                ScrollRoute::Page => glib::Propagation::Proceed,
                ScrollRoute::Pan(delta) => {
                    let pixels = if wheel { delta * wheel_step(pan.page_size()) } else { delta };
                    pan.pan_by(pixels);
                    glib::Propagation::Stop
                }
            }
        });
        controller
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use Axis::{Horizontal, Vertical};
    use ScrollRoute::{Page, Pan};

    #[test]
    fn scrolls_go_to_the_page_unless_they_pan_the_chart() {
        // (dx, dy, shift, ctrl, can_pan, locked) -> route
        let cases = [
            ((0.0, 3.0, false, false, true, None), Page, "plain vertical"),
            ((0.0, -1.0, false, false, true, None), Page, "plain vertical up"),
            ((5.0, 0.0, false, false, true, None), Pan(5.0), "horizontal"),
            ((-2.0, 0.0, false, false, true, None), Pan(-2.0), "horizontal left"),
            ((0.0, 1.0, true, false, true, None), Pan(1.0), "Shift+wheel"),
            ((0.0, 1.0, false, true, true, None), Page, "Ctrl: no zoom, the page decides"),
            ((5.0, 0.0, false, true, true, None), Page, "Ctrl+horizontal"),
            ((5.0, 0.0, false, false, false, None), Page, "nothing to pan"),
            ((0.0, 1.0, true, false, false, None), Page, "Shift+wheel, nothing to pan"),
            ((2.0, 3.0, false, false, true, None), Page, "diagonal, mostly vertical"),
            ((3.0, 2.0, false, false, true, None), Pan(3.0), "diagonal, mostly horizontal"),
            ((2.0, 2.0, false, false, true, None), Page, "exactly diagonal: vertical"),
            ((4.0, 1.0, false, false, true, Some(Vertical)), Page, "locked vertical, drifting sideways"),
            ((1.0, 4.0, false, false, true, Some(Horizontal)), Pan(1.0), "locked horizontal, drifting down"),
            ((0.0, 0.0, false, false, true, None), Page, "no movement"),
        ];
        for ((dx, dy, shift, ctrl, can_pan, locked), expected, name) in cases {
            assert_eq!(route_scroll(dx, dy, shift, ctrl, can_pan, locked), expected, "{name}");
        }
    }

    #[test]
    fn the_dominant_axis_decides_a_gesture() {
        assert_eq!(dominant_axis(0.0, 0.0), None);
        assert_eq!(dominant_axis(-3.0, 1.0), Some(Horizontal));
        assert_eq!(dominant_axis(0.5, -0.6), Some(Vertical));
    }

    #[test]
    fn panning_stays_within_the_content() {
        assert_eq!(panned(100.0, 50.0, 0.0, 1000.0, 400.0), 150.0);
        assert_eq!(panned(100.0, -500.0, 0.0, 1000.0, 400.0), 0.0, "not before the start");
        assert_eq!(panned(500.0, 500.0, 0.0, 1000.0, 400.0), 600.0, "not past the end");
        assert_eq!(panned(0.0, 10.0, 0.0, 400.0, 400.0), 0.0, "everything fits");
        assert_eq!(panned(0.0, 10.0, 0.0, 300.0, 400.0), 0.0, "narrower than the viewport");
    }

    #[test]
    fn revealing_moves_only_as_far_as_needed() {
        let page = 300.0;
        assert_eq!(revealed(0.0, 100.0, 160.0, page), 0.0, "already in view");
        assert_eq!(revealed(0.0, 500.0, 560.0, page), 260.0, "right of the view: to its right edge");
        assert_eq!(revealed(1000.0, 200.0, 260.0, page), 200.0, "left of the view: to its left edge");
        assert_eq!(revealed(0.0, 100.0, 900.0, page), 100.0, "wider than the view: its start");
        assert_eq!(revealed(50.0, -10.0, 40.0, page), 0.0, "never before the start");
    }

    #[test]
    fn the_chart_follows_the_end_only_while_scrolled_to_it() {
        assert!(is_at_end(600.0, 1000.0, 400.0));
        assert!(is_at_end(599.5, 1000.0, 400.0), "rounding");
        assert!(!is_at_end(300.0, 1000.0, 400.0));
        assert!(is_at_end(0.0, 400.0, 400.0), "everything fits");
    }

    #[test]
    fn the_position_follows_the_end_reveals_or_stays() {
        assert_eq!(position(4_000.0, 800.0, 0.0, true, None), (4_000.0, 3_200.0), "at the end");
        assert_eq!(position(500.0, 800.0, 0.0, true, None), (800.0, 0.0), "a narrow plot fills the viewport");
        assert_eq!(position(4_000.0, 0.0, 0.0, true, None), (4_000.0, 4_000.0), "before the layout");
        assert_eq!(position(4_000.0, 800.0, 1_000.0, false, None), (4_000.0, 1_000.0), "kept");
        assert_eq!(position(1_000.0, 800.0, 3_000.0, false, None), (1_000.0, 200.0), "kept within a shorter content");
        assert_eq!(position(4_000.0, 800.0, 0.0, false, Some((2_000.0, 2_100.0))), (4_000.0, 1_300.0), "revealed");
        assert_eq!(position(4_000.0, 800.0, 0.0, true, Some((0.0, 10.0))), (4_000.0, 3_200.0), "the end wins");
    }

    /// Regression: switching the overview from Month to Week drew the line
    /// from half-way across the chart until the user scrolled. The longer
    /// series must open at its own end, not where the shorter one ended.
    #[test]
    fn a_longer_series_opens_at_its_own_end() {
        use crate::chart::{content_width, visible_range};
        let (pad_left, pad_right) = (8.0, 12.0);
        let viewport = 800.0;
        let (months, weeks) = (24, 104);
        let (_, month_end) = position(content_width(months, pad_left, pad_right), viewport, 0.0, true, None);
        let week_width = content_width(weeks, pad_left, pad_right);
        let chart_w = week_width - pad_left - pad_right;

        let (upper, value) = position(week_width, viewport, month_end, true, None);

        assert_eq!(upper, week_width);
        let (start, end) = visible_range(weeks, value, viewport, pad_left, chart_w);
        assert_eq!(end, weeks - 1, "the newest week shows");
        assert_eq!(start, weeks - 1 - 20, "a viewport full of weeks (800 px / 40 px)");
        let (_, stale_end) = visible_range(weeks, month_end, viewport, pad_left, chart_w);
        assert!(stale_end < start, "the old position shows other weeks entirely");
    }

    #[test]
    fn a_wheel_step_grows_slower_than_the_viewport() {
        assert_eq!(wheel_step(1000.0).round(), 100.0);
        assert!(wheel_step(0.0) > 0.0, "a step even before the layout");
    }

    #[test]
    fn hit_testing_adds_the_offset() {
        // A slot layout hit-tests content coordinates: with the plot panned
        // by 520 px, a click 30 px into the plot is at 550 in the content.
        let layout = crate::report_charts::SlotLayout { count: 20 };
        let offset = 520.0;
        assert_eq!(layout.index_at(30.0 + offset), Some(10));
        assert_eq!(layout.index_at(30.0), Some(0), "the unpanned position names another slot");
    }

    /// A vertical wheel over the scrollbar goes to the page like one over
    /// the plot: only the pan's own controller handles scrolling there.
    #[test]
    fn the_scrollbar_leaves_scrolling_to_the_pan() {
        crate::display_test::with_gtk(|| {
            let scrollbar = gtk::Scrollbar::new(gtk::Orientation::Horizontal, None::<&gtk::Adjustment>);
            let range = scrollbar.first_child().expect("the scrollbar's range");
            assert_eq!(scroll_controllers(&range).len(), 1, "GTK's own handling");

            ChartPan::new(&gtk::DrawingArea::new(), &gtk::DrawingArea::new(), &scrollbar);

            assert!(scroll_controllers(&range).iter().all(|c| c.propagation_phase() == gtk::PropagationPhase::None));
            let own = scroll_controllers(scrollbar.upcast_ref());
            assert_eq!(own.len(), 1);
            assert_eq!(own[0].propagation_phase(), gtk::PropagationPhase::Bubble);
        });
    }
}
