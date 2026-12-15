/* report_charts.rs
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

// The Reports tab's charts over periods. The income and spending chart
// draws per period a pair of bars (income in green, spending in the red of
// negative amounts, always in that order) and a left-over mark; the category trend one bar in
// the category's colour, its budget as a mark and the average as a dashed
// line. The selected period is highlighted. Like the balance chart
// (`crate::chart`) it is split into a fixed axis and a plot that pans
// horizontally over the whole history (`crate::chart_pan`); only the visible
// slice is drawn and scales the axis, so a frame costs the same however
// long the history is.
//
// Clicking a period selects it; hovering shows its figures. Everything the
// chart shows is also written out on the page, and the plot describes
// itself to screen readers (see `report_text::trend_summary`). The bars
// and the geometry are `kontofux_app::report_charts`, tested without a
// display.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use kontofux_core::NumberFormat;

use crate::chart_pan::ChartPan;
use crate::chart_style::{self, ChartStyle};
use kontofux_app::chart::{format_k, label_stride_for, nice_grid_values};
use kontofux_app::report_charts::{
    bar_positions, scale_of, single_bar_position, Bar, BarValues, Data, Decor, SlotLayout, SLOT_WIDTH,
};

/// Fixed width of the axis widget.
const AXIS_WIDTH: f64 = 52.0;
const PAD_TOP: f64 = 10.0;
/// A chart's widgets and data; built once per chart of the Reports tab.
pub(crate) struct PeriodChart {
    axis: gtk::DrawingArea,
    plot: gtk::DrawingArea,
    pan: ChartPan,
    data: Rc<RefCell<Data>>,
}

impl PeriodChart {
    /// Draws into `axis` and `plot`, which pans with `scrollbar`;
    /// `on_select` gets the period index of a clicked period.
    pub(crate) fn new(
        axis: &gtk::DrawingArea,
        plot: &gtk::DrawingArea,
        scrollbar: &gtk::Scrollbar,
        on_select: impl Fn(usize) + 'static,
    ) -> Rc<Self> {
        let pan = ChartPan::new(plot, axis, scrollbar);
        let chart = Rc::new(PeriodChart { axis: axis.clone(), plot: plot.clone(), pan, data: Rc::default() });
        axis.set_content_width(AXIS_WIDTH as i32);
        crate::chart::redraw_on_style_changes(&[plot, axis]);

        let data = Rc::clone(&chart.data);
        let pan = chart.pan.clone();
        axis.set_draw_func(move |area, cr, _, height| {
            let viewport = if pan.page_size() > 0.0 { pan.page_size() } else { pan.extent() };
            draw_axis(cr, &ChartStyle::of(area), f64::from(height), &data.borrow(), pan.offset(), viewport);
        });
        let data = Rc::clone(&chart.data);
        let pan = chart.pan.clone();
        plot.set_draw_func(move |area, cr, width, height| {
            let viewport = if pan.page_size() > 0.0 { pan.page_size() } else { f64::from(width) };
            // The slots are drawn at their content positions, moved by the pan.
            cr.translate(-pan.offset(), 0.0);
            draw_plot(cr, &ChartStyle::of(area), f64::from(height), &data.borrow(), pan.offset(), viewport);
        });

        let click = gtk::GestureClick::new();
        let data = Rc::clone(&chart.data);
        let pan = chart.pan.clone();
        click.connect_released(move |gesture, _, x, _| {
            let index = {
                let data = data.borrow();
                SlotLayout { count: data.bars.len() }.index_at(pan.content_x(x)).map(|i| data.bars[i].period_index)
            };
            if let Some(index) = index {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                on_select(index);
            }
        });
        plot.add_controller(click);

        plot.set_has_tooltip(true);
        let data = Rc::clone(&chart.data);
        let pan = chart.pan.clone();
        plot.connect_query_tooltip(move |_, x, _, _, tooltip| {
            let data = data.borrow();
            match (SlotLayout { count: data.bars.len() }).index_at(pan.content_x(f64::from(x))) {
                Some(index) => {
                    tooltip.set_text(Some(&data.bars[index].tooltip));
                    true
                }
                None => false,
            }
        });
        chart
    }

    /// Shows `bars` (oldest first) with the one of `selected_period`
    /// highlighted and in view; `description` tells screen readers what it
    /// shows.
    pub(crate) fn set(
        &self,
        bars: Vec<Bar>,
        selected_period: usize,
        description: Option<&str>,
        format: NumberFormat,
        decor: Decor,
    ) {
        let selected = bars.iter().position(|bar| bar.period_index == selected_period);
        let layout = SlotLayout { count: bars.len() };
        {
            let mut data = self.data.borrow_mut();
            data.bars = bars;
            data.selected = selected;
            data.format = Some(format);
            data.decor = decor;
        }
        self.pan.set_content_width(layout.width());
        match description {
            Some(text) => self.plot.update_property(&[gtk::accessible::Property::Description(text)]),
            None => self.plot.reset_property(gtk::AccessibleProperty::Description),
        }
        self.axis.queue_draw();
        self.plot.queue_draw();
        if let Some(index) = selected {
            let (left, right) = layout.span(index);
            self.pan.reveal(left, right);
        }
    }

    /// Forgets the figures (the database locked).
    pub(crate) fn clear(&self) {
        let format = self.data.borrow().format.unwrap_or_default();
        self.set(Vec::new(), 0, None, format, Decor::default());
    }
}

/// Room below the plot for the period labels, in `style`'s font.
fn label_band(style: &ChartStyle) -> f64 {
    style.font_px * 1.5 + 6.0
}

fn plot_height(height: f64, style: &ChartStyle) -> f64 {
    (height - PAD_TOP - label_band(style)).max(1.0)
}

fn draw_axis(cr: &gtk::cairo::Context, style: &ChartStyle, height: f64, data: &Data, scroll: f64, viewport: f64) {
    let layout = SlotLayout { count: data.bars.len() };
    let Some((first, last)) = layout.visible(scroll, viewport) else { return };
    let scale = scale_of(data, first, last);
    let format = data.format.unwrap_or_default();
    style.apply_font(cr);
    let chart_h = plot_height(height, style);
    let right = AXIS_WIDTH - 6.0;
    let mut values = nice_grid_values(scale.data_min, scale.data_max, 4);
    if !values.iter().any(|value| value.abs() < f64::EPSILON) {
        values.push(0.0);
    }
    for value in values {
        let y = scale.y(value, PAD_TOP, chart_h);
        let label = format_k(value, format);
        if let Ok(extents) = cr.text_extents(&label) {
            style.value_label(cr, value, if value.abs() < f64::EPSILON { 1.0 } else { 0.7 });
            cr.move_to(right - extents.width(), y - extents.y_bearing() / 2.0);
            let _ = cr.show_text(&label);
        }
    }
}

fn draw_plot(cr: &gtk::cairo::Context, style: &ChartStyle, height: f64, data: &Data, scroll: f64, viewport: f64) {
    let layout = SlotLayout { count: data.bars.len() };
    let Some((first, last)) = layout.visible(scroll, viewport) else { return };
    let scale = scale_of(data, first, last);
    style.apply_font(cr);
    let chart_h = plot_height(height, style);
    let y = |value: f64| scale.y(value, PAD_TOP, chart_h);
    let zero = y(0.0);
    let (left, right) = (layout.x(first), layout.x(last) + SLOT_WIDTH);

    // Gridlines and the zero line.
    cr.set_line_width(1.0);
    for value in nice_grid_values(scale.data_min, scale.data_max, 4) {
        if value.abs() < f64::EPSILON {
            continue;
        }
        style.text(cr, 0.15);
        cr.set_dash(&[4.0, 4.0], 0.0);
        cr.move_to(left, y(value));
        cr.line_to(right, y(value));
        let _ = cr.stroke();
    }
    cr.set_dash(&[], 0.0);
    style.text(cr, 0.5);
    cr.move_to(left, zero);
    cr.line_to(right, zero);
    let _ = cr.stroke();

    // Labels are horizontal: every slot's if the widest fits, else every
    // n-th (large text scaling).
    let stride = label_stride_for(label_width(cr), SLOT_WIDTH);
    for index in first..=last {
        let bar = &data.bars[index];
        let x = layout.x(index);
        if data.selected == Some(index) {
            cr.rectangle(x + 1.0, PAD_TOP - 6.0, SLOT_WIDTH - 2.0, chart_h + label_band(style) + 4.0);
            style.accent(cr, 0.14);
            let _ = cr.fill();
        }
        match bar.values {
            BarValues::IncomeSpending { income: income_value, spending, left_over } => {
                let ((income_x, width), (spending_x, _)) = bar_positions(x);
                fill_bar(cr, income_x, width, y(income_value), zero);
                style.positive(cr, 1.0);
                let _ = cr.fill();
                fill_bar(cr, spending_x, width, y(spending), zero);
                style.negative(cr, 1.0);
                let _ = cr.fill();
                // The left-over mark across both bars.
                draw_mark(cr, style, income_x - 1.0, spending_x + width + 1.0, y(left_over));
            }
            BarValues::Category { amount, budget } => {
                let (bar_x, width) = single_bar_position(x);
                fill_bar(cr, bar_x, width, y(amount), zero);
                chart_style::set(cr, style.category(data.decor.color), 1.0);
                let _ = cr.fill();
                if let Some(budget) = budget {
                    draw_mark(cr, style, bar_x - 4.0, bar_x + width + 4.0, y(budget));
                }
            }
        }

        if index % stride == 0 || index + 1 == layout.count || data.selected == Some(index) {
            if let Ok(extents) = cr.text_extents(&bar.label) {
                style.text(cr, if data.selected == Some(index) { 1.0 } else { 0.7 });
                cr.move_to(x + (SLOT_WIDTH - extents.width()) / 2.0, PAD_TOP + chart_h + label_band(style) - 6.0);
                let _ = cr.show_text(&bar.label);
            }
        }
    }
    if let Some(average) = data.decor.average {
        draw_average(cr, style, left, right, y(average));
    }
}

/// The dashed average line over the slots shown.
fn draw_average(cr: &gtk::cairo::Context, style: &ChartStyle, left: f64, right: f64, y: f64) {
    style.text(cr, 0.8);
    cr.set_line_width(1.5);
    cr.set_dash(&[6.0, 4.0], 0.0);
    cr.move_to(left, y);
    cr.line_to(right, y);
    let _ = cr.stroke();
    cr.set_dash(&[], 0.0);
}

/// A solid horizontal mark from `left` to `right` (left over, budget).
fn draw_mark(cr: &gtk::cairo::Context, style: &ChartStyle, left: f64, right: f64, y: f64) {
    style.text(cr, 1.0);
    cr.set_line_width(2.0);
    cr.move_to(left, y);
    cr.line_to(right, y);
    let _ = cr.stroke();
}

/// The widest label's width, measured on a sample.
fn label_width(cr: &gtk::cairo::Context) -> f64 {
    cr.text_extents("Sep '26").map(|e| e.width()).unwrap_or(30.0)
}

/// A bar from the zero line to `top` (above or below it).
fn fill_bar(cr: &gtk::cairo::Context, x: f64, width: f64, top: f64, zero: f64) {
    let (y, height) = if top <= zero { (top, zero - top) } else { (zero, top - zero) };
    cr.rectangle(x, y, width, height.max(if height > 0.0 { 1.0 } else { 0.0 }));
}
