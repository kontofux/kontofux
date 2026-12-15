/* chart_pan.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The arithmetic of panning a chart sideways (the GNOME app's `chart_pan`
// connects it to the scroll events and the scrollbar): where a scroll
// goes, how far a pan moves and that it stays within the content, what
// showing a part of the content scrolls to, and following the newest
// data while the chart shows its end. Charts don't zoom.

/// The axis of a scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// Where a scroll event over the chart goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollRoute {
    /// On to the page (and its scrolled window).
    Page,
    /// Pans the chart by this delta, in the event's unit.
    Pan(f64),
}

/// The axis a scroll by (`dx`, `dy`) mostly moves along; `None` if it
/// doesn't move.
pub fn dominant_axis(dx: f64, dy: f64) -> Option<Axis> {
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
pub fn route_scroll(dx: f64, dy: f64, shift: bool, ctrl: bool, can_pan: bool, locked: Option<Axis>) -> ScrollRoute {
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
pub fn panned(value: f64, delta: f64, lower: f64, upper: f64, page: f64) -> f64 {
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
pub fn is_at_end(value: f64, upper: f64, page_size: f64) -> bool {
    value >= upper - page_size - 1.0
}

/// The adjustment's upper bound and value for content `content_width` wide
/// in a viewport `page` wide (0 before the layout), from `value`: at the end
/// while `follows_end`, else showing `reveal` if given, else kept within
/// the bounds. A narrower content fills the viewport.
pub fn position(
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

/// How far one step of a mouse wheel pans a viewport `page` wide: the
/// distance `GtkScrolledWindow` scrolls, so the chart feels like the page.
pub fn wheel_step(page: f64) -> f64 {
    page.max(1.0).powf(2.0 / 3.0)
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
}
