/* chart.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Renders the "Financial Development" balance-over-time chart on the
// overview page, as two widgets (see `window.ui`): a small fixed `axis_area`
// showing the Y-axis value labels, always fully visible, and a wider
// `plot_area` inside a horizontally-scrolling `GtkScrolledWindow` showing
// the actual data line, gridlines, and X-axis period labels. Splitting them
// is what keeps the Y-axis on screen while scrolling — a single scrolling
// canvas would carry its axis labels off along with everything else.
//
// `plot_area` requests a minimum content width proportional to the number
// of points (see `MIN_POINT_SPACING`), so a long history stays legible and
// scrolls instead of collapsing into an unreadable smear. Both widgets'
// draw functions read the plot's scroll position (via the shared
// `hadjustment`) to work out which points are actually visible: the Y-axis
// scale is computed from *only* that visible slice (so scrolling to an old
// spike doesn't flatten the current view into a straight line), and only
// that slice (plus a one-point buffer) is actually drawn — bounded work per
// frame no matter how large the underlying dataset is, which matters since
// a redraw is triggered on every scroll-position change.
//
// Colours come from the theme at every draw (`crate::chart_style`): text and
// lines in the widget's foreground colour (so dark and high-contrast styles
// apply), the series in the accent colour. Labels use the desktop's font
// family at a size that follows its text scaling. The plot describes the series to assistive
// technology (first, last, lowest and highest balance).

use std::cell::RefCell;
use std::rc::Rc;

use gettextrs::gettext;
use gtk::prelude::*;
use kontofux_core::{Money, NumberFormat};

use crate::chart_style::ChartStyle;
use crate::i18n;

/// Minimum horizontal space, in pixels, reserved per data point. Chosen to
/// comfortably fit a 45°-rotated axis label (see `axis_label`) without
/// crowding; `draw_balance_chart` requests at least `MIN_POINT_SPACING *
/// (n - 1)` of content width so the chart becomes horizontally scrollable
/// rather than cramped once there are more points than fit.
const MIN_POINT_SPACING: f64 = 40.0;

/// Breathing room at the plot's own left and right edges.
const PAD_LEFT: f64 = 8.0;
const PAD_RIGHT: f64 = 12.0;

/// Fixed width of the sticky Y-axis widget.
const AXIS_WIDTH: f64 = 52.0;

/// Gap between the plot area and the near end of a rotated X-axis label,
/// and between its far end and the widget's true bottom edge — without
/// both, labels would either crowd the plot or get clipped off past the
/// bottom of the widget.
const LABEL_GAP: f64 = 4.0;
const LABEL_BOTTOM_MARGIN: f64 = 4.0;

/// Redraws `areas` when the accent colour, the style or the colour
/// palette changes (their foreground colour follows on its own). The
/// handlers go with the first area.
pub(crate) fn redraw_on_style_changes(areas: &[&gtk::DrawingArea]) {
    let manager = adw::StyleManager::default();
    let weak: Vec<_> = areas.iter().map(|area| area.downgrade()).collect();
    let redraw = move |_: &adw::StyleManager| {
        for area in weak.iter().filter_map(|area| area.upgrade()) {
            area.queue_draw();
        }
    };
    let handlers = vec![
        manager.connect_accent_color_notify(redraw.clone()),
        manager.connect_dark_notify(redraw.clone()),
        manager.connect_high_contrast_notify(redraw),
    ];
    for area in areas {
        crate::style::redraw_on_palette_change(area);
    }
    let Some(owner) = areas.first() else { return };
    let handlers = RefCell::new(handlers);
    owner.connect_destroy(move |_| {
        for handler in handlers.take() {
            manager.disconnect(handler);
        }
    });
}

/// What the chart shows, for screen readers: the time span and the first,
/// last, lowest and highest balance. `None` without data.
pub(crate) fn summary(balances: &[kontofux_core::BalancePoint], settings: kontofux_core::Settings) -> Option<String> {
    let (first, last) = (balances.first()?, balances.last()?);
    let amount = |money: Money| {
        format!("{} {}", settings.format_money(money), crate::i18n::currency_symbol(money.currency().as_str()))
    };
    let lowest = balances.iter().min_by_key(|point| point.balance.minor())?;
    let highest = balances.iter().max_by_key(|point| point.balance.minor())?;
    Some(
        gettext(
            "Balance from {start} to {end}: {first} at the start, {last} at the end, lowest {lowest}, highest {highest}.",
        )
        .replace("{start}", &crate::dates::format_date(first.period_start))
        .replace("{end}", &crate::dates::format_date(last.period_start))
        .replace("{first}", &amount(first.balance))
        .replace("{last}", &amount(last.balance))
        .replace("{lowest}", &amount(lowest.balance))
        .replace("{highest}", &amount(highest.balance)),
    )
}

/// Whether a series has enough points for a line (else the overview says
/// there is nothing to show yet).
pub(crate) fn has_development(balances: &[kontofux_core::BalancePoint]) -> bool {
    balances.len() >= 2
}

/// Wires up `axis_area` and `plot_area`'s draw functions to render
/// `balances` as a line chart split across the two of them (see the module
/// doc comment), and sets `plot_area`'s minimum content width so it
/// scrolls horizontally rather than cramming every point into whatever
/// width happens to be available. `hadjustment` is `plot_area`'s
/// containing `GtkScrolledWindow`'s horizontal adjustment — the caller is
/// responsible for redrawing both widgets when it changes (see
/// `window.rs`, which wires that once rather than here, since this
/// function runs on every data/period/account-filter change and must not
/// pile up duplicate signal connections each time it does).
///
/// Y-axis labels use the configured number format (`settings`), also for
/// the thousands of an abbreviated "12.345,6k".
/// X-axis labels are formatted according to `period`, the granularity
/// `balances` was grouped at (see [`kontofux_core::Database::balance_history`]).
///
/// Returns the plot's new content width (for [`scroll_to_end_of`]).
pub(crate) fn draw_balance_chart(
    axis_area: &gtk::DrawingArea,
    plot_area: &gtk::DrawingArea,
    hadjustment: &gtk::Adjustment,
    balances: Vec<kontofux_core::BalancePoint>,
    period: kontofux_core::BalancePeriod,
    settings: kontofux_core::Settings,
) -> f64 {
    let (pad_left, pad_right) = (PAD_LEFT, PAD_RIGHT);

    axis_area.set_content_width(AXIS_WIDTH as i32);

    let min_content_width = content_width(balances.len(), PAD_LEFT, PAD_RIGHT);
    plot_area.set_content_width(min_content_width.ceil() as i32);
    match summary(&balances, settings) {
        Some(text) => plot_area.update_property(&[gtk::accessible::Property::Description(&text)]),
        None => plot_area.reset_property(gtk::AccessibleProperty::Description),
    }

    // Shared, not cloned: both draw closures need their own reference to
    // the same data, and an `Rc` makes that an O(1) refcount bump instead
    // of an O(n) deep copy of a potentially large history.
    let balances = Rc::new(balances);

    {
        let balances = balances.clone();
        let hadjustment = hadjustment.clone();
        let plot_area = plot_area.clone();
        // Weak: the plot is a sibling, not owned by this closure.
        let plot_area = plot_area.downgrade();
        axis_area.set_draw_func(move |area, cr, _width, height| {
            let Some(plot_area) = plot_area.upgrade() else { return };
            let style = ChartStyle::of(area);
            render_axis(cr, &style, height, &balances, period, settings, &hadjustment, &plot_area, pad_left, pad_right);
        });
    }
    {
        let hadjustment = hadjustment.clone();
        plot_area.set_draw_func(move |area, cr, width, height| {
            let style = ChartStyle::of(area);
            render_plot(cr, &style, width, height, &balances, period, pad_left, pad_right, &hadjustment);
        });
    }
    min_content_width
}

/// Draws the sticky Y-axis widget's value labels (plus a distinct "0"
/// label — see [`render_plot`] for the corresponding baseline it lines up
/// with), scaled identically to `plot_area`'s current visible window so
/// gridlines and labels stay aligned. Reads `plot_area`'s live allocated
/// width rather than being told it, since that's the one number this
/// widget has no other way to learn (everything else needed to reproduce
/// the plot's scale is either passed in directly or, like `pad_top`/
/// `pad_bottom`, deterministic from `period` alone — see
/// [`rotated_label_footprint`]).
#[allow(clippy::too_many_arguments)]
fn render_axis(
    cr: &gtk::cairo::Context,
    style: &ChartStyle,
    height: i32,
    balances: &[kontofux_core::BalancePoint],
    period: kontofux_core::BalancePeriod,
    settings: kontofux_core::Settings,
    hadjustment: &gtk::Adjustment,
    plot_area: &gtk::DrawingArea,
    plot_pad_left: f64,
    plot_pad_right: f64,
) {
    if !has_development(balances) {
        return;
    }
    style.apply_font(cr);

    let pad_top = 8.0f64;
    let pad_bottom = LABEL_GAP + rotated_label_footprint(cr, period) + LABEL_BOTTOM_MARGIN;
    let chart_h = height as f64 - pad_top - pad_bottom;

    let plot_width = plot_area.width().max(1) as f64;
    let chart_w = (plot_width - plot_pad_left - plot_pad_right).max(1.0);
    let scale = visible_scale(balances, hadjustment, plot_pad_left, chart_w);

    let y_of = |bal: f64| pad_top + (1.0 - (bal - scale.scale_min) / scale.scale_range) * chart_h;
    let right_edge = AXIS_WIDTH - 6.0;

    let grid_vals: Vec<f64> =
        nice_grid_values(scale.data_min, scale.data_max, 4).into_iter().filter(|v| v.abs() > f64::EPSILON).collect();
    for &val in &grid_vals {
        let y = y_of(val);
        if y < pad_top - 1.0 || y > pad_top + chart_h + 1.0 {
            continue;
        }
        let label = format_k(val, settings.number_format());
        if let Ok(ext) = cr.text_extents(&label) {
            style.value_label(cr, val, 0.7);
            // baseline placed so the text is vertically centred on the line
            cr.move_to(right_edge - ext.width(), y - ext.y_bearing() / 2.0);
            let _ = cr.show_text(&label);
        }
    }

    // The 0 label: bolder than the "nice" gridline labels, matching the
    // solid (rather than dashed) baseline `render_plot` draws for it.
    let y = y_of(0.0);
    let label = format_k(0.0, settings.number_format());
    if let Ok(ext) = cr.text_extents(&label) {
        style.text(cr, 1.0);
        cr.move_to(right_edge - ext.width(), y - ext.y_bearing() / 2.0);
        let _ = cr.show_text(&label);
    }
}

/// Draws the scrollable plot widget: gridlines, the 0 baseline, the data
/// line/fill/dots, and rotated X-axis period labels. Y-axis *value* labels
/// live in the separate sticky `axis_area` instead (see [`render_axis`]),
/// which this stays in scale with by computing its Y range the same way,
/// from the same [`visible_scale`].
///
/// Only draws the points currently visible in `hadjustment`'s viewport
/// (plus a one-point buffer on each side, so a line segment entering or
/// leaving the viewport still renders instead of stopping short) — the
/// data line/fill/dots/labels are therefore bounded work regardless of how
/// many points `balances` holds in total, which matters because this runs
/// on every scroll-position change, not just when the data itself changes.
#[allow(clippy::too_many_arguments)]
fn render_plot(
    cr: &gtk::cairo::Context,
    style: &ChartStyle,
    width: i32,
    height: i32,
    balances: &[kontofux_core::BalancePoint],
    period: kontofux_core::BalancePeriod,
    pad_left: f64,
    pad_right: f64,
    hadjustment: &gtk::Adjustment,
) {
    if !has_development(balances) {
        return;
    }
    let n = balances.len();
    style.apply_font(cr);

    let pad_top = 8.0f64;
    let footprint = rotated_label_footprint(cr, period);
    let pad_bottom = LABEL_GAP + footprint + LABEL_BOTTOM_MARGIN;
    let chart_w = width as f64 - pad_left - pad_right;
    let chart_h = height as f64 - pad_top - pad_bottom;

    let scale = visible_scale(balances, hadjustment, pad_left, chart_w);

    let x_of = |i: usize| pad_left + (i as f64 / (n - 1) as f64) * chart_w;
    let y_of = |bal: f64| pad_top + (1.0 - (bal - scale.scale_min) / scale.scale_range) * chart_h;

    // --- Grid lines (values shown in the sticky axis widget instead) ---
    let grid_vals: Vec<f64> =
        nice_grid_values(scale.data_min, scale.data_max, 4).into_iter().filter(|v| v.abs() > f64::EPSILON).collect();
    cr.set_line_width(1.0);
    for &val in &grid_vals {
        let y = y_of(val);
        if y < pad_top - 1.0 || y > pad_top + chart_h + 1.0 {
            continue;
        }
        style.text(cr, 0.2);
        cr.set_dash(&[4.0, 4.0], 0.0);
        cr.move_to(pad_left, y);
        cr.line_to(pad_left + chart_w, y);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
    }

    // --- The 0 baseline: always drawn, solid rather than dashed, so it
    // reads as a fixed reference rather than just another gridline.
    {
        let y = y_of(0.0);
        style.text(cr, 0.5);
        cr.set_dash(&[], 0.0);
        cr.move_to(pad_left, y);
        cr.line_to(pad_left + chart_w, y);
        let _ = cr.stroke();
    }

    let draw_start = scale.start.saturating_sub(1);
    let draw_end = (scale.end + 1).min(n - 1);
    let draw_count = draw_end - draw_start + 1;
    let visible_points = || balances.iter().enumerate().skip(draw_start).take(draw_count);

    // --- Filled area under the data line ---
    cr.move_to(x_of(draw_start), y_of(balances[draw_start].balance.to_major_f64()));
    for (i, b) in visible_points().skip(1) {
        cr.line_to(x_of(i), y_of(b.balance.to_major_f64()));
    }
    cr.line_to(x_of(draw_end), pad_top + chart_h);
    cr.line_to(x_of(draw_start), pad_top + chart_h);
    cr.close_path();
    style.accent(cr, 0.15);
    let _ = cr.fill();

    // --- Data line ---
    style.accent(cr, 1.0);
    cr.set_line_width(2.0);
    cr.move_to(x_of(draw_start), y_of(balances[draw_start].balance.to_major_f64()));
    for (i, b) in visible_points().skip(1) {
        cr.line_to(x_of(i), y_of(b.balance.to_major_f64()));
    }
    let _ = cr.stroke();

    // --- Dots at each visible data point ---
    for (i, b) in visible_points() {
        cr.arc(x_of(i), y_of(b.balance.to_major_f64()), 3.5, 0.0, std::f64::consts::TAU);
        style.accent(cr, 1.0);
        let _ = cr.fill();
    }

    // --- Period labels, rotated 45° under each shown data point ---
    //
    // Rotating buys some room, but isn't enough on its own once there are
    // many points crammed at `MIN_POINT_SPACING`: a label is only actually
    // drawn every `label_stride`-th point (always including the very last
    // point in the whole series, when it's in view), with the stride
    // chosen from the widest label's rotated footprint so no two shown
    // labels can ever overlap, regardless of how many points there are.
    // The stride is computed from the *global* per-point spacing, not
    // anything scroll-dependent, so which points get a label doesn't
    // shift around as you scroll.
    style.text(cr, 0.7);
    let step = if n > 1 { chart_w / (n - 1) as f64 } else { chart_w };
    let label_stride = label_stride_for(footprint, step);
    let last = n - 1;
    let label_anchor_y = pad_top + chart_h + LABEL_GAP;
    for (i, b) in visible_points() {
        if i % label_stride != 0 && i != last {
            continue;
        }
        let label = axis_label(b.period_start, period);
        let x_anchor = x_of(i);
        let text_w = cr.text_extents(&label).map(|e| e.width()).unwrap_or(0.0);
        let _ = cr.save();
        cr.translate(x_anchor, label_anchor_y);
        cr.rotate(-std::f64::consts::FRAC_PI_4);
        // Right-aligned at the anchor, so the label reads bottom-left to
        // top-right with its end sitting under the data point.
        cr.move_to(-text_w, 0.0);
        let _ = cr.show_text(&label);
        let _ = cr.restore();
    }
}

/// The index range currently visible in `hadjustment`'s viewport, and the
/// Y-axis scale that fits just that range.
struct VisibleScale {
    start: usize,
    end: usize,
    /// Unpadded min/max of the visible balances (always including 0, same
    /// reasoning as [`render_plot`]'s 0 baseline), for [`nice_grid_values`]
    /// to pick gridlines from.
    data_min: f64,
    data_max: f64,
    scale_min: f64,
    scale_range: f64,
}

/// Computes [`VisibleScale`] — recomputed on every scroll change so
/// scrolling to an old spike (or dip) rescales the visible window to it,
/// instead of a single fixed scale (based on the *entire* history) leaving
/// most scroll positions looking like a flat line.
///
/// `pad_left`/`chart_w` are the *plot* widget's own — used to translate
/// `hadjustment`'s pixel-based scroll position into a data-point index
/// range — regardless of which widget calls this (`render_axis` passes
/// them in from its captured reference to the plot widget, since it has no
/// scroll position or width of its own).
fn visible_scale(
    balances: &[kontofux_core::BalancePoint],
    hadjustment: &gtk::Adjustment,
    pad_left: f64,
    chart_w: f64,
) -> VisibleScale {
    let page_size = hadjustment.page_size();
    // Not yet laid out (e.g. the very first draw): assume the whole plot
    // is visible rather than an empty range.
    let viewport_w = if page_size > 0.0 { page_size } else { chart_w };
    let (start, end) = visible_range(balances.len(), hadjustment.value(), viewport_w, pad_left, chart_w);

    let visible = &balances[start..=end];
    let raw_min = visible.iter().map(|b| b.balance.to_major_f64()).fold(f64::INFINITY, f64::min);
    let raw_max = visible.iter().map(|b| b.balance.to_major_f64()).fold(f64::NEG_INFINITY, f64::max);
    // Always include 0 in the visible range: a truncated axis makes small
    // fluctuations look like large swings, which is exactly the kind of
    // misleading presentation financial data shouldn't have. Scaling
    // stays plain linear throughout — never logarithmic.
    let data_min = raw_min.min(0.0);
    let data_max = raw_max.max(0.0);

    // Add 10 % visual padding so the line never touches the top/bottom edge.
    let data_range = (data_max - data_min).max(1.0);
    let v_pad = data_range * 0.10;

    VisibleScale {
        start,
        end,
        data_min,
        data_max,
        scale_min: data_min - v_pad,
        scale_range: (data_range + 2.0 * v_pad).max(1.0),
    }
}

/// The content width the plot asks for with `points` points: at least
/// `MIN_POINT_SPACING` per point, so a long history scrolls.
pub(crate) fn content_width(points: usize, pad_left: f64, pad_right: f64) -> f64 {
    pad_left + pad_right + MIN_POINT_SPACING * points.saturating_sub(1) as f64
}

/// The first and last index of `n` points (`n` ≥ 1) spread over a plot
/// `chart_w` wide after `pad_left`, that lie in (or, at the edges, half
/// in) a viewport `viewport_w` wide scrolled to `scroll_x`.
pub(crate) fn visible_range(n: usize, scroll_x: f64, viewport_w: f64, pad_left: f64, chart_w: f64) -> (usize, usize) {
    let last = n.saturating_sub(1);
    let step = if n > 1 { chart_w / last as f64 } else { 0.0 };
    if step <= 0.0 || !step.is_finite() {
        return (0, last);
    }
    // Point `i` is at `pad_left + i * step`.
    let index_at = |x: f64| ((x - pad_left) / step).max(0.0);
    let end = (index_at(scroll_x + viewport_w).ceil() as usize).min(last);
    let start = (index_at(scroll_x).floor() as usize).min(end);
    (start, end)
}

/// Where the chart is scrolled to show its end: the adjustment's upper
/// bound and value for a plot `content_width` wide in a viewport
/// `viewport_width` wide (the plot fills the viewport if it is narrower).
pub(crate) fn end_position(content_width: f64, viewport_width: f64) -> (f64, f64) {
    let upper = content_width.max(viewport_width);
    (upper, (upper - viewport_width).max(0.0))
}

/// Scrolls `hadjustment` to the end of a plot that is about to become
/// `content_width` wide, before the layout allocates it.
///
/// The scrolled window allocates the plot at the adjustment's value while
/// it updates the adjustment for the new width, and only notifies about the
/// new `upper` afterwards. Moving the value from that notification is too
/// late for this layout, and GTK drops the new allocation the viewport asks
/// for from within its own allocation: the plot stayed where the old series
/// ended while the draw functions read the new value, so the line started
/// part-way across the chart until the next scroll. Setting the bounds and
/// value for the new width up front lets the layout place the plot at the
/// end right away. Without a viewport width yet (before the first layout)
/// there is nothing to do: the first allocation follows the end anyway.
pub(crate) fn scroll_to_end_of(hadjustment: &gtk::Adjustment, content_width: f64) {
    let page_size = hadjustment.page_size();
    if page_size <= 0.0 {
        return;
    }
    let (upper, value) = end_position(content_width, page_size);
    hadjustment.configure(
        value,
        hadjustment.lower(),
        upper,
        hadjustment.step_increment(),
        hadjustment.page_increment(),
        page_size,
    );
}

/// A representative sample label for `period`, standing in for whatever
/// labels actually end up drawn: real X-axis labels for a given period all
/// have essentially the same shape ("13 Aug", "Q3 '26", ...), so measuring
/// one fixed, deliberately-wide sample instead of the real ones is both
/// cheap — O(1) regardless of how many points there are, unlike scanning
/// every label in a potentially huge history — and, just as importantly,
/// *stable*: the reserved label band stops jittering in height as you
/// scroll past labels of slightly different width.
fn representative_label(period: kontofux_core::BalancePeriod) -> &'static str {
    use kontofux_core::BalancePeriod;
    match period {
        // "31" is the widest day-of-month; every month abbreviation is
        // comparably short, so which one doesn't matter much here.
        BalancePeriod::Day | BalancePeriod::Week => "31 Aug",
        BalancePeriod::Month => "Sep",
        BalancePeriod::Quarter => "Q4 '26",
        BalancePeriod::Year => "2026",
    }
}

/// Rotated (45°) bounding-box footprint of [`representative_label`] for
/// `period`. At exactly 45° a rotated rectangle's horizontal and vertical
/// projections are equal, so this one figure sizes both how much of the X
/// axis one label needs (see [`label_stride_for`]) and how tall the label
/// band at the bottom of the plot needs to be.
fn rotated_label_footprint(cr: &gtk::cairo::Context, period: kontofux_core::BalancePeriod) -> f64 {
    let font_height = cr.font_extents().map(|e| e.height()).unwrap_or(12.0);
    let label_w = cr.text_extents(representative_label(period)).map(|e| e.width()).unwrap_or(30.0);
    (label_w + font_height) * std::f64::consts::FRAC_1_SQRT_2
}

/// How many points to skip between shown X-axis labels so that, even
/// rotated 45°, no two of them can overlap: `rotated_footprint` (see
/// [`rotated_label_footprint`]) divided by the per-point spacing `step`,
/// rounded up. `1` (show every label) if there's no measurable risk of
/// overlap.
pub(crate) fn label_stride_for(rotated_footprint: f64, step: f64) -> usize {
    if step <= 0.0 {
        return 1;
    }
    // A 15 % slack factor leaves a small gap between adjacent labels
    // rather than letting them just barely touch.
    (rotated_footprint * 1.15 / step).ceil().max(1.0) as usize
}

/// An X-axis label for one balance-history point, shaped to fit the
/// granularity it was grouped at: a specific day for Day/Week (the latter
/// labelled by the Monday that starts it), just the month for Month
/// (unambiguous enough at a glance, same as before this app had other
/// granularities), the quarter number plus a 2-digit year for Quarter
/// (quarters alone would repeat every year), and the full year for Year.
fn axis_label(period_start: kontofux_core::Date, period: kontofux_core::BalancePeriod) -> String {
    use kontofux_core::BalancePeriod;
    match period {
        BalancePeriod::Day | BalancePeriod::Week => crate::dates::format_short_day(period_start),
        BalancePeriod::Month => i18n::month_abbr(period_start.month()),
        BalancePeriod::Quarter => {
            let quarter = (period_start.month() - 1) / 3 + 1;
            // Translators: a quarter on the balance chart's axis, e.g.
            // "Q3 '26": {quarter} is 1 to 4, {year} the year's last two
            // digits.
            gettext("Q{quarter} '{year}")
                .replace("{quarter}", &quarter.to_string())
                .replace("{year}", &format!("{:02}", period_start.year().rem_euclid(100)))
        }
        BalancePeriod::Year => format!("{}", period_start.year()),
    }
}

/// Returns a small set of "nice" round Y values within [min, max] suitable for
/// chart gridlines.  Uses the standard algorithm: pick a step that is a
/// power-of-10 scaled by 1, 2, or 5, then enumerate grid values from the
/// first multiple of that step that falls inside the data range.
pub(crate) fn nice_grid_values(min: f64, max: f64, target_count: usize) -> Vec<f64> {
    let range = (max - min).max(1.0);
    let rough_step = range / target_count.max(1) as f64;
    let magnitude = 10f64.powf(rough_step.log10().floor());
    let nice_step = if rough_step / magnitude <= 1.5 {
        magnitude
    } else if rough_step / magnitude <= 3.5 {
        2.0 * magnitude
    } else if rough_step / magnitude <= 7.5 {
        5.0 * magnitude
    } else {
        10.0 * magnitude
    };

    let first = (min / nice_step).ceil() * nice_step;
    let mut vals = Vec::new();
    let mut v = first;
    while v <= max + nice_step * 0.01 {
        vals.push(v);
        v += nice_step;
    }
    vals
}

/// Formats a monetary value as a compact string for chart axis labels in
/// `format`, e.g. 11200.0 → "11,2k" and 1234500.0 → "1.234,5k" (decimal
/// comma, grouped), 950.0 → "950".
pub(crate) fn format_k(val: f64, format: NumberFormat) -> String {
    if val.abs() >= 1_000.0 {
        // Tenths of thousands; the cast saturates for absurd values.
        let tenths = (val / 100.0).round() as i64;
        format!("{}k", format.format_fixed(tenths, 1))
    } else {
        format.format_fixed(val.round() as i64, 0)
    }
}

/// Whether a horizontal scroll position is at the end (newest data), with
/// a pixel of slack for rounding: the chart keeps following the newest data
/// while it is.
pub(crate) fn is_at_end(value: f64, upper: f64, page_size: f64) -> bool {
    value >= upper - page_size - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::DecimalSeparator;

    /// A throwaway in-memory (no display needed) Cairo context for
    /// exercising `rotated_label_footprint`, which only needs one to
    /// measure text.
    fn test_context() -> gtk::cairo::Context {
        let surface = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 10, 10)
            .expect("failed to create in-memory Cairo surface");
        let cr = gtk::cairo::Context::new(&surface).expect("failed to create Cairo context");
        cr.set_font_size(10.0);
        cr
    }

    fn point(year: i32, month: u32, minor: i64) -> kontofux_core::BalancePoint {
        kontofux_core::BalancePoint {
            period_start: kontofux_core::Date::new(year, month, 1).unwrap(),
            balance: Money::from_minor(minor, kontofux_core::Currency::EUR),
        }
    }

    #[test]
    fn the_summary_names_the_span_and_the_extremes() {
        let settings = kontofux_core::Settings::default();
        let series = [point(2026, 1, 10_000), point(2026, 2, -5_000), point(2026, 3, 250_000), point(2026, 4, 20_000)];
        let text = summary(&series, settings).unwrap();
        for part in ["100,00", "-50,00", "2.500,00", "200,00"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(text.find("100,00") < text.find("200,00"), "first before last: {text}");
        assert_eq!(summary(&[], settings), None);
        assert!(!has_development(&series[..1]) && has_development(&series[..2]));
    }

    #[test]
    fn rotated_label_footprint_is_positive_for_every_period() {
        let cr = test_context();
        for period in [
            kontofux_core::BalancePeriod::Day,
            kontofux_core::BalancePeriod::Week,
            kontofux_core::BalancePeriod::Month,
            kontofux_core::BalancePeriod::Quarter,
            kontofux_core::BalancePeriod::Year,
        ] {
            assert!(rotated_label_footprint(&cr, period) > 0.0);
        }
    }

    #[test]
    fn label_stride_for_is_one_when_labels_comfortably_fit() {
        assert_eq!(label_stride_for(30.0, 200.0), 1);
    }

    #[test]
    fn label_stride_for_skips_labels_when_spacing_is_too_tight_to_fit_even_rotated() {
        let stride = label_stride_for(30.0, 4.0);

        assert!(stride > 1, "expected labels to be skipped at 4px spacing, got stride {stride}");
    }

    #[test]
    fn label_stride_for_never_returns_zero_even_at_zero_spacing() {
        assert_eq!(label_stride_for(30.0, 0.0), 1);
    }

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);
    const PERIOD: NumberFormat = NumberFormat::new(DecimalSeparator::Period, true);

    #[test]
    fn format_k_abbreviates_values_of_a_thousand_or_more() {
        assert_eq!(format_k(11_200.0, PERIOD), "11.2k");
        assert_eq!(format_k(1_000.0, PERIOD), "1.0k");
        assert_eq!(format_k(-11_200.0, COMMA), "-11,2k");
    }

    #[test]
    fn format_k_leaves_smaller_values_as_a_plain_whole_number() {
        assert_eq!(format_k(950.0, PERIOD), "950");
        assert_eq!(format_k(950.0, COMMA), "950");
        assert_eq!(format_k(0.0, COMMA), "0");
    }

    #[test]
    fn format_k_uses_the_configured_number_format() {
        assert_eq!(format_k(11_200.0, COMMA), "11,2k");
        assert_eq!(format_k(1_234_500.0, COMMA), "1.234,5k");
        assert_eq!(format_k(1_234_500.0, PERIOD), "1,234.5k");
        assert_eq!(format_k(1_234_500.0, NumberFormat::new(DecimalSeparator::Comma, false)), "1234,5k");
    }

    #[test]
    fn the_chart_follows_the_end_only_while_scrolled_to_it() {
        assert!(is_at_end(600.0, 1000.0, 400.0));
        assert!(is_at_end(599.5, 1000.0, 400.0), "rounding");
        assert!(!is_at_end(300.0, 1000.0, 400.0));
        assert!(is_at_end(0.0, 400.0, 400.0), "everything fits");
    }

    #[test]
    fn the_visible_range_covers_the_points_in_the_viewport() {
        // 11 points 40 px apart after an 8 px pad: point i at 8 + 40 i.
        let chart_w = 400.0;
        assert_eq!(visible_range(11, 0.0, 120.0, PAD_LEFT, chart_w), (0, 3));
        // Scrolled to 124: point 2 (at 88) is off screen, but its segment
        // to point 3 (at 128) isn't; up to point 7 (at 288) in view.
        assert_eq!(visible_range(11, 124.0, 160.0, PAD_LEFT, chart_w), (2, 7));
        assert_eq!(visible_range(11, 5_000.0, 160.0, PAD_LEFT, chart_w), (10, 10), "clamped to the last point");
        assert_eq!(visible_range(1, 0.0, 160.0, PAD_LEFT, chart_w), (0, 0));
        assert_eq!(visible_range(5, 0.0, 160.0, PAD_LEFT, 0.0), (0, 4), "not laid out yet: everything");
    }

    #[test]
    fn the_end_position_fits_the_plot_into_the_viewport() {
        assert_eq!(end_position(4_000.0, 800.0), (4_000.0, 3_200.0));
        assert_eq!(end_position(500.0, 800.0), (800.0, 0.0), "a narrow plot fills the viewport");
    }

    /// Regression: switching the overview from Month to Week drew the line
    /// from half-way across the chart until the user scrolled. The longer
    /// series must open at its own end, computed from its own width before
    /// the layout, not at the position where the shorter series ended.
    #[test]
    fn a_longer_series_opens_at_its_own_end() {
        let viewport = 800.0;
        let (months, weeks) = (24, 104);
        let (_, month_end) = end_position(content_width(months, PAD_LEFT, PAD_RIGHT), viewport);
        let week_width = content_width(weeks, PAD_LEFT, PAD_RIGHT);
        let chart_w = week_width - PAD_LEFT - PAD_RIGHT;

        let (upper, value) = end_position(week_width, viewport);

        assert_eq!(upper, week_width);
        let (start, end) = visible_range(weeks, value, viewport, PAD_LEFT, chart_w);
        assert_eq!(end, weeks - 1, "the newest week shows");
        assert_eq!(start, weeks - 1 - 20, "a viewport full of weeks (800 px / 40 px)");
        let (_, stale_end) = visible_range(weeks, month_end, viewport, PAD_LEFT, chart_w);
        assert!(stale_end < start, "the old position shows other weeks entirely");
    }

    #[test]
    fn axis_label_shows_day_and_month_for_day_and_week_granularity() {
        let date = kontofux_core::Date::new(2026, 8, 13).unwrap();
        assert_eq!(axis_label(date, kontofux_core::BalancePeriod::Day), "13 Aug");
        assert_eq!(axis_label(date, kontofux_core::BalancePeriod::Week), "13 Aug");
    }

    #[test]
    fn axis_label_shows_just_the_month_for_month_granularity() {
        let date = kontofux_core::Date::new(2026, 8, 13).unwrap();
        assert_eq!(axis_label(date, kontofux_core::BalancePeriod::Month), "Aug");
    }

    #[test]
    fn axis_label_shows_quarter_number_and_two_digit_year() {
        assert_eq!(
            axis_label(kontofux_core::Date::new(2026, 8, 1).unwrap(), kontofux_core::BalancePeriod::Quarter),
            "Q3 '26"
        );
        assert_eq!(
            axis_label(kontofux_core::Date::new(2026, 1, 1).unwrap(), kontofux_core::BalancePeriod::Quarter),
            "Q1 '26"
        );
    }

    #[test]
    fn axis_label_shows_full_year_for_year_granularity() {
        assert_eq!(
            axis_label(kontofux_core::Date::new(2026, 1, 1).unwrap(), kontofux_core::BalancePeriod::Year),
            "2026"
        );
    }
}
