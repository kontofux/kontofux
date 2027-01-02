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
// overview page (and a position's value on the Holdings tab), as two widgets
// (see `window.ui`): a small fixed `axis_area` showing the Y-axis value
// labels, always fully visible, and `plot_area`, which pans horizontally
// over the actual data line, gridlines, and X-axis period labels
// (`crate::chart_pan`). Splitting them is what keeps the Y-axis on screen
// while panning — a single canvas would carry its axis labels off along
// with everything else.
//
// The plot's content is as wide as the number of points asks for (see
// `MIN_POINT_SPACING`), so a long history stays legible and pans instead of
// collapsing into an unreadable smear. Both widgets' draw functions read
// the pan's position to work out which points are actually visible: the Y-axis
// scale is computed from *only* that visible slice (so scrolling to an old
// spike doesn't flatten the current view into a straight line), and only
// that slice (plus a one-point buffer) is actually drawn — bounded work per
// frame no matter how large the underlying dataset is, which matters since
// a redraw is triggered on every change of the pan.
//
// Colours come from the theme at every draw (`crate::chart_style`): text and
// lines in the widget's foreground colour (so dark and high-contrast styles
// apply), the series in the accent colour. Labels use the desktop's font
// family at a size that follows its text scaling. The plot describes the series to assistive
// technology (first, last, lowest and highest balance). The summary, the
// labels, the gridlines, which points are in view and where the line is
// interrupted are `kontofux_app::chart`.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use crate::chart_pan::ChartPan;
use crate::chart_style::ChartStyle;
use kontofux_app::chart::{
    axis_label, content_width, format_k, has_development, label_stride_for, nice_grid_values, representative_label,
    strokes, summary, visible_range, Stroke, PAD_LEFT, PAD_RIGHT,
};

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

/// Wires up `axis_area` and `plot_area`'s draw functions to render
/// `balances` as a line chart split across the two of them (see the module
/// doc comment), and sets the content width `pan` pans `plot_area` over, so
/// it pans rather than cramming every point into whatever width happens to
/// be available. `pan` redraws both widgets when it moves (wired once by
/// its owner, since this function runs on every data/period/account-filter
/// change).
///
/// Y-axis labels use the configured number format (`settings`), also for
/// the thousands of an abbreviated "12.345,6k".
/// X-axis labels are formatted according to `period`, the granularity
/// `balances` was grouped at (see [`kontofux_core::Database::balance_history`]).
pub(crate) fn draw_balance_chart(
    axis_area: &gtk::DrawingArea,
    plot_area: &gtk::DrawingArea,
    pan: &ChartPan,
    balances: Vec<kontofux_core::BalancePoint>,
    period: kontofux_core::BalancePeriod,
    settings: kontofux_core::Settings,
) {
    let (pad_left, pad_right) = (PAD_LEFT, PAD_RIGHT);

    axis_area.set_content_width(AXIS_WIDTH as i32);

    pan.set_content_width(content_width(balances.len(), PAD_LEFT, PAD_RIGHT));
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
        let pan = pan.clone();
        axis_area.set_draw_func(move |area, cr, _width, height| {
            let style = ChartStyle::of(area);
            render_axis(cr, &style, height, &balances, period, settings, &pan, pad_left, pad_right);
        });
    }
    {
        let pan = pan.clone();
        plot_area.set_draw_func(move |area, cr, _width, height| {
            let style = ChartStyle::of(area);
            // The content is drawn in its own coordinates, moved by the pan.
            cr.translate(-pan.offset(), 0.0);
            render_plot(cr, &style, pan.extent(), height, &balances, period, pad_left, pad_right, &pan);
        });
    }
}

/// Draws the sticky Y-axis widget's value labels (plus a distinct "0"
/// label — see [`render_plot`] for the corresponding baseline it lines up
/// with), scaled identically to the plot's current visible window so
/// gridlines and labels stay aligned. Reads the plot's width from `pan`
/// (everything else needed to reproduce the plot's scale is either passed
/// in directly or, like `pad_top`/`pad_bottom`, deterministic from `period`
/// alone — see [`rotated_label_footprint`]).
#[allow(clippy::too_many_arguments)]
fn render_axis(
    cr: &gtk::cairo::Context,
    style: &ChartStyle,
    height: i32,
    balances: &[kontofux_core::BalancePoint],
    period: kontofux_core::BalancePeriod,
    settings: kontofux_core::Settings,
    pan: &ChartPan,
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

    let chart_w = (pan.extent().max(1.0) - plot_pad_left - plot_pad_right).max(1.0);
    let scale = visible_scale(balances, pan, plot_pad_left, chart_w);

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

/// Draws the panned plot widget, `width` being its content's: gridlines, the 0 baseline, the data
/// line/fill/dots, and rotated X-axis period labels. Y-axis *value* labels
/// live in the separate sticky `axis_area` instead (see [`render_axis`]),
/// which this stays in scale with by computing its Y range the same way,
/// from the same [`visible_scale`].
///
/// Only draws the points currently visible in `pan`'s viewport
/// (plus a one-point buffer on each side, so a line segment entering or
/// leaving the viewport still renders instead of stopping short) — the
/// data line/fill/dots/labels are therefore bounded work regardless of how
/// many points `balances` holds in total, which matters because this runs
/// on every change of the pan, not just when the data itself changes.
#[allow(clippy::too_many_arguments)]
fn render_plot(
    cr: &gtk::cairo::Context,
    style: &ChartStyle,
    width: f64,
    height: i32,
    balances: &[kontofux_core::BalancePoint],
    period: kontofux_core::BalancePeriod,
    pad_left: f64,
    pad_right: f64,
    pan: &ChartPan,
) {
    if !has_development(balances) {
        return;
    }
    let n = balances.len();
    style.apply_font(cr);

    let pad_top = 8.0f64;
    let footprint = rotated_label_footprint(cr, period);
    let pad_bottom = LABEL_GAP + footprint + LABEL_BOTTOM_MARGIN;
    let chart_w = width - pad_left - pad_right;
    let chart_h = height as f64 - pad_top - pad_bottom;

    let scale = visible_scale(balances, pan, pad_left, chart_w);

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

    // --- The data line with the area under it and its dots ---
    //
    // Interrupted where an account joins. Where some are missing it is
    // lighter and, not to depend on the colour, dashed.
    let position = |i: usize| (x_of(i), y_of(balances[i].balance.to_major_f64()));
    for Stroke { first, last, whole } in strokes(balances, draw_start, draw_end) {
        let (area, line) = if whole { (0.15, 1.0) } else { (0.07, 0.65) };
        let trace = || {
            let (x, y) = position(first);
            cr.move_to(x, y);
            for (x, y) in (first + 1..=last).map(position) {
                cr.line_to(x, y);
            }
        };
        trace();
        cr.line_to(x_of(last), pad_top + chart_h);
        cr.line_to(x_of(first), pad_top + chart_h);
        cr.close_path();
        style.accent(cr, area);
        let _ = cr.fill();

        trace();
        style.accent(cr, line);
        cr.set_line_width(2.0);
        if !whole {
            cr.set_dash(&[6.0, 4.0], 0.0);
        }
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);

        for (x, y) in (first..=last).map(position) {
            cr.arc(x, y, if whole { 3.5 } else { 2.5 }, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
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

/// The index range currently visible in the pan's viewport, and the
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

/// Computes [`VisibleScale`] — recomputed on every change of the pan so
/// panning to an old spike (or dip) rescales the visible window to it,
/// instead of a single fixed scale (based on the *entire* history) leaving
/// most positions looking like a flat line.
///
/// `pad_left`/`chart_w` are the *plot* widget's own — used to translate
/// the pan's pixel position into a data-point index range — regardless of
/// which widget calls this (`render_axis` has no position or width of its
/// own).
fn visible_scale(
    balances: &[kontofux_core::BalancePoint],
    pan: &ChartPan,
    pad_left: f64,
    chart_w: f64,
) -> VisibleScale {
    let page_size = pan.page_size();
    // Not yet laid out (e.g. the very first draw): assume the whole plot
    // is visible rather than an empty range.
    let viewport_w = if page_size > 0.0 { page_size } else { chart_w };
    let (start, end) = visible_range(balances.len(), pan.offset(), viewport_w, pad_left, chart_w);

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
