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
// (`crate::chart`) it is split into a fixed axis and a plot that scrolls
// horizontally over the whole history; only the visible slice is drawn and
// scales the axis, so a frame costs the same however long the history is.
//
// Clicking a period selects it; hovering shows its figures. Everything the
// chart shows is also written out on the page, and the plot describes
// itself to screen readers (see `report_text::trend_summary`). The
// geometry is in pure functions, tested without a display.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use kontofux_core::reports::CategoryColor;
use kontofux_core::NumberFormat;

use crate::chart::{format_k, label_stride_for, nice_grid_values};
use crate::chart_style::{self, ChartStyle};

/// Width of one period on the plot.
pub(crate) const SLOT_WIDTH: f64 = 52.0;
/// Fixed width of the axis widget.
const AXIS_WIDTH: f64 = 52.0;
const PAD_TOP: f64 = 10.0;
const PAD_SIDE: f64 = 6.0;

/// One period of a chart.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Bar {
    pub(crate) period_index: usize,
    pub(crate) values: BarValues,
    /// Under the bars, e.g. "Nov".
    pub(crate) label: String,
    /// Shown on hover.
    pub(crate) tooltip: String,
}

/// What a period's bars show, in major units (only for drawing).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BarValues {
    IncomeSpending {
        income: f64,
        spending: f64,
        left_over: f64,
    },
    /// One category's amount and its budget.
    Category {
        amount: f64,
        budget: Option<f64>,
    },
}

impl BarValues {
    /// The values the scale must show.
    fn extent(self) -> [f64; 3] {
        match self {
            BarValues::IncomeSpending { income, spending, left_over } => [income, spending, left_over],
            BarValues::Category { amount, budget } => [amount, budget.unwrap_or(0.0), 0.0],
        }
    }
}

/// How a category trend is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Decor {
    pub(crate) color: CategoryColor,
    /// The dashed average line, in major units.
    pub(crate) average: Option<f64>,
}

impl Default for Decor {
    fn default() -> Self {
        Decor { color: CategoryColor::Slate, average: None }
    }
}

/// Where the slots of `count` periods are: each `SLOT_WIDTH` wide after a
/// margin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SlotLayout {
    pub(crate) count: usize,
}

impl SlotLayout {
    /// The plot's content width.
    pub(crate) fn width(self) -> f64 {
        2.0 * PAD_SIDE + SLOT_WIDTH * self.count as f64
    }

    /// The left edge of slot `index`.
    pub(crate) fn x(self, index: usize) -> f64 {
        PAD_SIDE + SLOT_WIDTH * index as f64
    }

    /// The slot at `x`, if any.
    pub(crate) fn index_at(self, x: f64) -> Option<usize> {
        let offset = x - PAD_SIDE;
        if offset < 0.0 || self.count == 0 {
            return None;
        }
        let index = (offset / SLOT_WIDTH).floor() as usize;
        (index < self.count).then_some(index)
    }

    /// The slots at least partly inside the viewport from `scroll` over
    /// `viewport` pixels, as an inclusive range; `None` without slots.
    pub(crate) fn visible(self, scroll: f64, viewport: f64) -> Option<(usize, usize)> {
        if self.count == 0 {
            return None;
        }
        let last = self.count - 1;
        let first = (((scroll - PAD_SIDE) / SLOT_WIDTH).floor().max(0.0) as usize).min(last);
        let end = (((scroll + viewport - PAD_SIDE) / SLOT_WIDTH).ceil().max(1.0) as usize - 1).clamp(first, last);
        Some((first, end))
    }

    /// The scroll position that shows slot `index` (unchanged if it is
    /// already in view).
    pub(crate) fn scroll_to_show(self, index: usize, scroll: f64, viewport: f64) -> f64 {
        let (left, right) = (self.x(index) - PAD_SIDE, self.x(index) + SLOT_WIDTH + PAD_SIDE);
        if left < scroll {
            left.max(0.0)
        } else if right > scroll + viewport {
            (right - viewport).max(0.0)
        } else {
            scroll
        }
    }
}

/// The single bar of a category slot: (x, width).
pub(crate) fn single_bar_position(slot_x: f64) -> (f64, f64) {
    let gap = 12.0;
    (slot_x + gap, SLOT_WIDTH - 2.0 * gap)
}

/// The two bars of a slot: (x, width) of income and spending.
pub(crate) fn bar_positions(slot_x: f64) -> ((f64, f64), (f64, f64)) {
    let gap = 4.0;
    let width = (SLOT_WIDTH - 3.0 * gap) / 2.0;
    ((slot_x + gap, width), (slot_x + 2.0 * gap + width, width))
}

/// Maps amounts to heights: from the lowest to the highest value shown,
/// always including zero (a truncated axis exaggerates), with some room
/// above and below.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ValueScale {
    /// The data range, for gridlines.
    pub(crate) data_min: f64,
    pub(crate) data_max: f64,
    min: f64,
    range: f64,
}

impl ValueScale {
    pub(crate) fn fit(values: impl Iterator<Item = f64>) -> Self {
        let (mut low, mut high) = (0.0f64, 0.0f64);
        for value in values.filter(|v| v.is_finite()) {
            low = low.min(value);
            high = high.max(value);
        }
        let range = (high - low).max(1.0);
        let pad = range * 0.08;
        ValueScale {
            data_min: low,
            data_max: high,
            min: if low < 0.0 { low - pad } else { low },
            range: range + pad + if low < 0.0 { pad } else { 0.0 },
        }
    }

    /// The y coordinate of `value` in a plot from `top` over `height`.
    pub(crate) fn y(self, value: f64, top: f64, height: f64) -> f64 {
        top + (1.0 - (value - self.min) / self.range) * height
    }
}

/// The scale of the bars in slots `first..=last` (and the average line).
fn scale_of(data: &Data, first: usize, last: usize) -> ValueScale {
    ValueScale::fit(data.bars[first..=last].iter().flat_map(|bar| bar.values.extent()).chain(data.decor.average))
}

/// What the chart shows.
#[derive(Debug, Default)]
struct Data {
    bars: Vec<Bar>,
    /// Index into `bars`.
    selected: Option<usize>,
    format: Option<NumberFormat>,
    decor: Decor,
}

/// A chart's widgets and data; built once per chart of the Reports tab.
pub(crate) struct PeriodChart {
    axis: gtk::DrawingArea,
    plot: gtk::DrawingArea,
    scroller: gtk::ScrolledWindow,
    data: Rc<RefCell<Data>>,
}

impl PeriodChart {
    /// Draws into `axis` and `plot` (inside `scroller`); `on_select` gets
    /// the period index of a clicked period.
    pub(crate) fn new(
        axis: &gtk::DrawingArea,
        plot: &gtk::DrawingArea,
        scroller: &gtk::ScrolledWindow,
        on_select: impl Fn(usize) + 'static,
    ) -> Rc<Self> {
        let chart = Rc::new(PeriodChart {
            axis: axis.clone(),
            plot: plot.clone(),
            scroller: scroller.clone(),
            data: Rc::default(),
        });
        axis.set_content_width(AXIS_WIDTH as i32);
        crate::chart::redraw_on_style_changes(&[plot, axis]);

        let adjustment = scroller.hadjustment();
        for area in [axis, plot] {
            let weak = area.downgrade();
            adjustment.connect_value_changed(move |_| {
                if let Some(area) = weak.upgrade() {
                    area.queue_draw();
                }
            });
        }

        let data = Rc::clone(&chart.data);
        let weak_adjustment = adjustment.downgrade();
        let weak_plot = plot.downgrade();
        axis.set_draw_func(move |area, cr, _, height| {
            let (Some(adjustment), Some(plot)) = (weak_adjustment.upgrade(), weak_plot.upgrade()) else { return };
            let viewport = if adjustment.page_size() > 0.0 { adjustment.page_size() } else { f64::from(plot.width()) };
            draw_axis(cr, &ChartStyle::of(area), f64::from(height), &data.borrow(), adjustment.value(), viewport);
        });
        let data = Rc::clone(&chart.data);
        let weak_adjustment = adjustment.downgrade();
        plot.set_draw_func(move |area, cr, width, height| {
            let Some(adjustment) = weak_adjustment.upgrade() else { return };
            let viewport = if adjustment.page_size() > 0.0 { adjustment.page_size() } else { f64::from(width) };
            draw_plot(cr, &ChartStyle::of(area), f64::from(height), &data.borrow(), adjustment.value(), viewport);
        });

        let click = gtk::GestureClick::new();
        let data = Rc::clone(&chart.data);
        click.connect_released(move |gesture, _, x, _| {
            let index = {
                let data = data.borrow();
                SlotLayout { count: data.bars.len() }.index_at(x).map(|i| data.bars[i].period_index)
            };
            if let Some(index) = index {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                on_select(index);
            }
        });
        plot.add_controller(click);

        plot.set_has_tooltip(true);
        let data = Rc::clone(&chart.data);
        plot.connect_query_tooltip(move |_, x, _, _, tooltip| {
            let data = data.borrow();
            match (SlotLayout { count: data.bars.len() }).index_at(f64::from(x)) {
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
        self.plot.set_content_width(layout.width().ceil() as i32);
        match description {
            Some(text) => self.plot.update_property(&[gtk::accessible::Property::Description(text)]),
            None => self.plot.reset_property(gtk::AccessibleProperty::Description),
        }
        self.axis.queue_draw();
        self.plot.queue_draw();
        if let Some(index) = selected {
            self.show_slot(index);
        }
    }

    /// Scrolls slot `index` into view, once the new width is laid out.
    fn show_slot(&self, index: usize) {
        let scroller = self.scroller.downgrade();
        let data = Rc::downgrade(&self.data);
        gtk::glib::idle_add_local_once(move || {
            let (Some(scroller), Some(data)) = (scroller.upgrade(), data.upgrade()) else { return };
            let layout = SlotLayout { count: data.borrow().bars.len() };
            if index >= layout.count {
                return;
            }
            let adjustment = scroller.hadjustment();
            let page = if adjustment.page_size() > 0.0 { adjustment.page_size() } else { layout.width() };
            adjustment.set_value(layout.scroll_to_show(index, adjustment.value(), page));
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_laid_out_from_the_margin_and_found_again_by_position() {
        let layout = SlotLayout { count: 3 };

        assert_eq!(layout.width(), 2.0 * PAD_SIDE + 3.0 * SLOT_WIDTH);
        assert_eq!(layout.index_at(PAD_SIDE + 1.0), Some(0));
        assert_eq!(layout.index_at(layout.x(2) + SLOT_WIDTH - 1.0), Some(2));
        assert_eq!(layout.index_at(layout.x(3) + 1.0), None, "past the last");
        assert_eq!(layout.index_at(1.0), None, "in the margin");
        assert_eq!(SlotLayout { count: 0 }.index_at(10.0), None);
    }

    #[test]
    fn only_the_slots_in_view_are_visible() {
        let layout = SlotLayout { count: 100 };

        assert_eq!(layout.visible(0.0, 3.0 * SLOT_WIDTH), Some((0, 2)));
        assert_eq!(layout.visible(PAD_SIDE + 10.0 * SLOT_WIDTH, 2.0 * SLOT_WIDTH), Some((10, 11)));
        assert_eq!(layout.visible(PAD_SIDE + 10.5 * SLOT_WIDTH, 2.0 * SLOT_WIDTH), Some((10, 12)), "partly visible");
        assert_eq!(layout.visible(1e9, 100.0), Some((99, 99)), "clamped to the last");
        assert_eq!(SlotLayout { count: 0 }.visible(0.0, 100.0), None);
        assert_eq!(SlotLayout { count: 1 }.visible(0.0, 1000.0), Some((0, 0)));
    }

    #[test]
    fn showing_a_slot_scrolls_only_as_far_as_needed() {
        let layout = SlotLayout { count: 100 };
        let viewport = 5.0 * SLOT_WIDTH;

        let in_view = layout.scroll_to_show(3, 0.0, viewport);
        assert_eq!(in_view, 0.0);
        let right = layout.scroll_to_show(50, 0.0, viewport);
        assert_eq!(right, layout.x(50) + SLOT_WIDTH + PAD_SIDE - viewport);
        let left = layout.scroll_to_show(2, 4000.0, viewport);
        assert_eq!(left, layout.x(2) - PAD_SIDE);
    }

    #[test]
    fn the_scale_includes_zero_and_negative_values() {
        let positive = ValueScale::fit([100.0, 300.0].into_iter());
        assert_eq!((positive.data_min, positive.data_max), (0.0, 300.0));
        assert_eq!(positive.y(0.0, 0.0, 100.0), 100.0, "zero at the bottom");
        assert!(positive.y(300.0, 0.0, 100.0) > 0.0, "room above the highest");

        let mixed = ValueScale::fit([-100.0, 300.0].into_iter());
        let zero = mixed.y(0.0, 0.0, 100.0);
        assert!(zero < 100.0 && zero > 0.0, "zero inside: {zero}");
        assert!(mixed.y(-100.0, 0.0, 100.0) < 100.0, "room below the lowest");

        let empty = ValueScale::fit(std::iter::empty());
        assert!(empty.y(0.0, 0.0, 100.0).is_finite());
        let nan = ValueScale::fit([f64::NAN].into_iter());
        assert_eq!(nan.data_max, 0.0);
    }

    #[test]
    fn a_category_bar_is_centred_in_its_slot() {
        let (x, width) = single_bar_position(100.0);
        assert!(width > 0.0);
        assert!((x - 100.0 - (100.0 + SLOT_WIDTH - x - width)).abs() < 1e-9, "same margin on both sides");
    }

    #[test]
    fn the_scale_covers_budgets_and_the_average() {
        let bar = |amount, budget| Bar {
            period_index: 0,
            values: BarValues::Category { amount, budget },
            label: String::new(),
            tooltip: String::new(),
        };
        let data = Data {
            bars: vec![bar(100.0, Some(400.0)), bar(-50.0, None)],
            selected: None,
            format: None,
            decor: Decor { color: CategoryColor::Blue, average: Some(500.0) },
        };
        let scale = scale_of(&data, 0, 1);
        assert_eq!((scale.data_min, scale.data_max), (-50.0, 500.0));
    }

    #[test]
    fn the_two_bars_of_a_slot_stay_inside_it_without_overlapping() {
        let ((income_x, width), (spending_x, spending_width)) = bar_positions(100.0);

        assert!(income_x > 100.0 && width > 0.0);
        assert_eq!(width, spending_width);
        assert!(spending_x >= income_x + width);
        assert!(spending_x + width < 100.0 + SLOT_WIDTH);
    }
}
