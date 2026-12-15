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
// The decisions are `kontofux_app::chart_pan` (`route_scroll`, `panned`,
// `revealed`, `is_at_end`), tested without a display.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use kontofux_app::chart_pan::{
    dominant_axis, is_at_end, panned, position, route_scroll, wheel_step, Axis, ScrollRoute,
};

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
