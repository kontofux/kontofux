/* forecast_chart.rs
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

// The forecast chart of the Reports tab: the balance of the current period
// so far as a solid line, from today to the end of the next period the
// expected balance as a dashed line in a shaded band (the likely range), dots
// where payments are due, rings around the lowest balance of each period and
// a line where the next one starts. Two periods fit the width, so it doesn't
// scroll. Hovering shows a day's figures; the rows around it write everything
// out, and the chart describes itself to screen readers
// (`forecast_text::chart_summary`). What it shows
// and the geometry are `kontofux_app::forecast_chart`, tested without a
// display.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use kontofux_core::NumberFormat;

use crate::chart_style::ChartStyle;
use kontofux_app::chart::{format_k, nice_grid_values};
use kontofux_app::forecast_chart::{day_at, day_x, ForecastSeries, DOT_RADIUS};

/// Width of the value labels on the left.
const AXIS_WIDTH: f64 = 52.0;
const PAD_TOP: f64 = 10.0;
const PAD_RIGHT: f64 = 10.0;
/// The forecast chart's area and data.
pub(crate) struct ForecastChart {
    area: gtk::DrawingArea,
    data: Rc<RefCell<(ForecastSeries, NumberFormat)>>,
}

impl ForecastChart {
    pub(crate) fn new(area: &gtk::DrawingArea) -> Rc<Self> {
        let chart = Rc::new(ForecastChart { area: area.clone(), data: Rc::default() });
        crate::chart::redraw_on_style_changes(&[area]);
        let data = Rc::clone(&chart.data);
        area.set_draw_func(move |area, cr, width, height| {
            let data = data.borrow();
            draw(cr, &ChartStyle::of(area), f64::from(width), f64::from(height), &data.0, data.1);
        });
        area.set_has_tooltip(true);
        let data = Rc::clone(&chart.data);
        area.connect_query_tooltip(move |area, x, _, _, tooltip| {
            let data = data.borrow();
            let series = &data.0;
            let right = f64::from(area.width()) - PAD_RIGHT;
            match day_at(f64::from(x), series.days(), AXIS_WIDTH, right).and_then(|day| series.tooltips.get(day)) {
                Some(text) => {
                    tooltip.set_text(Some(text));
                    true
                }
                None => false,
            }
        });
        chart
    }

    /// Shows `series`; `description` tells screen readers what it shows.
    pub(crate) fn set(&self, series: ForecastSeries, description: Option<&str>, format: NumberFormat) {
        *self.data.borrow_mut() = (series, format);
        match description {
            Some(text) => self.area.update_property(&[gtk::accessible::Property::Description(text)]),
            None => self.area.reset_property(gtk::AccessibleProperty::Description),
        }
        self.area.queue_draw();
    }

    /// Forgets the figures (the database locked).
    pub(crate) fn clear(&self) {
        let format = self.data.borrow().1;
        self.set(ForecastSeries::default(), None, format);
    }
}

fn draw(
    cr: &gtk::cairo::Context,
    style: &ChartStyle,
    width: f64,
    height: f64,
    series: &ForecastSeries,
    format: NumberFormat,
) {
    let count = series.days();
    if count == 0 {
        return;
    }
    style.apply_font(cr);
    let label_band = style.font_px * 1.5 + 6.0;
    let plot_h = (height - PAD_TOP - label_band).max(1.0);
    let (left, right) = (AXIS_WIDTH, (width - PAD_RIGHT).max(AXIS_WIDTH + 1.0));
    let scale = series.scale();
    let y = |value: f64| scale.y(value, PAD_TOP, plot_h);
    let x = |index: usize| day_x(index, count, left, right);

    // Value labels and gridlines; the zero line stronger.
    cr.set_line_width(1.0);
    let mut values = nice_grid_values(scale.data_min, scale.data_max, 4);
    if !values.iter().any(|value| value.abs() < f64::EPSILON) {
        values.push(0.0);
    }
    for value in values {
        let zero = value.abs() < f64::EPSILON;
        let label = format_k(value, format);
        if let Ok(extents) = cr.text_extents(&label) {
            style.value_label(cr, value, if zero { 1.0 } else { 0.7 });
            cr.move_to(AXIS_WIDTH - 6.0 - extents.width(), y(value) - extents.y_bearing() / 2.0);
            let _ = cr.show_text(&label);
        }
        style.text(cr, if zero { 0.5 } else { 0.15 });
        cr.set_dash(if zero { &[] } else { &[4.0, 4.0] }, 0.0);
        cr.move_to(left, y(value));
        cr.line_to(right, y(value));
        let _ = cr.stroke();
    }
    cr.set_dash(&[], 0.0);

    let today = series.today();
    if !series.projected.is_empty() {
        // The likely range.
        for (offset, day) in series.projected.iter().enumerate() {
            let point = (x(today + offset), y(day.high));
            if offset == 0 {
                cr.move_to(point.0, point.1);
            } else {
                cr.line_to(point.0, point.1);
            }
        }
        for (offset, day) in series.projected.iter().enumerate().rev() {
            cr.line_to(x(today + offset), y(day.low));
        }
        cr.close_path();
        style.accent(cr, 0.18);
        let _ = cr.fill();
        // The expected balance.
        cr.set_line_width(2.0);
        cr.set_dash(&[6.0, 4.0], 0.0);
        // Payments due by now lie between the balance and today's expected
        // one.
        cr.move_to(x(today), y(series.actual.last().copied().unwrap_or_default()));
        for (offset, day) in series.projected.iter().enumerate() {
            cr.line_to(x(today + offset), y(day.expected));
        }
        style.accent(cr, 1.0);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
    }

    // The balance so far.
    cr.set_line_width(2.0);
    for (index, value) in series.actual.iter().enumerate() {
        if index == 0 {
            cr.move_to(x(index), y(*value));
        } else {
            cr.line_to(x(index), y(*value));
        }
    }
    if series.actual.len() == 1 {
        cr.arc(x(0), y(series.actual[0]), DOT_RADIUS, 0.0, std::f64::consts::TAU);
        style.accent(cr, 1.0);
        let _ = cr.fill();
    } else {
        style.accent(cr, 1.0);
        let _ = cr.stroke();
    }

    // Payments due.
    for &index in &series.due {
        if let Some(value) = series.expected(index) {
            cr.arc(x(index), y(value), DOT_RADIUS, 0.0, std::f64::consts::TAU);
            style.text(cr, 1.0);
            let _ = cr.fill();
        }
    }

    // The lowest balance of each period.
    cr.set_line_width(2.0);
    for &index in &series.lowest {
        if let Some(value) = series.expected(index) {
            cr.new_sub_path();
            cr.arc(x(index), y(value), DOT_RADIUS * 2.0, 0.0, std::f64::consts::TAU);
            style.text(cr, 1.0);
            let _ = cr.stroke();
        }
    }

    // Lines at today and at the start of the next period, and the labels.
    cr.set_line_width(1.0);
    for index in std::iter::once(today).chain(series.next_period) {
        style.text(cr, 0.35);
        cr.move_to(x(index), PAD_TOP);
        cr.line_to(x(index), PAD_TOP + plot_h);
        let _ = cr.stroke();
    }
    let baseline = PAD_TOP + plot_h + label_band - 6.0;
    let mut placed: Vec<(f64, f64)> = Vec::new();
    for (index, label) in &series.labels {
        let Ok(extents) = cr.text_extents(label) else { continue };
        let start = (x(*index) - extents.width() / 2.0).clamp(left, (right - extents.width()).max(left));
        let end = start + extents.width();
        // An earlier label wins over a later one it would overlap.
        if placed.iter().any(|&(a, b)| start < b + 6.0 && end + 6.0 > a) {
            continue;
        }
        placed.push((start, end));
        style.text(cr, if *index == today { 1.0 } else { 0.7 });
        cr.move_to(start, baseline);
        let _ = cr.show_text(label);
    }
}
