/* report_charts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the bar charts of the Reports tab show and where (the GNOME app's
// `report_charts` draws them): the periods' bars, where each period's
// slot is and which slots are in view, where its bars go, and the scale,
// which always includes zero (a truncated axis exaggerates). Positions
// are in pixels of the plot's content.

use kontofux_core::reports::CategoryColor;
use kontofux_core::NumberFormat;

/// Width of one period on the plot.
pub const SLOT_WIDTH: f64 = 52.0;

const PAD_SIDE: f64 = 6.0;

/// One period of a chart.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub period_index: usize,
    pub values: BarValues,
    /// Under the bars, e.g. "Nov".
    pub label: String,
    /// Shown on hover.
    pub tooltip: String,
}

/// What a period's bars show, in major units (only for drawing).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BarValues {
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
    pub fn extent(self) -> [f64; 3] {
        match self {
            BarValues::IncomeSpending { income, spending, left_over } => [income, spending, left_over],
            BarValues::Category { amount, budget } => [amount, budget.unwrap_or(0.0), 0.0],
        }
    }
}

/// How a category trend is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decor {
    pub color: CategoryColor,
    /// The dashed average line, in major units.
    pub average: Option<f64>,
}

impl Default for Decor {
    fn default() -> Self {
        Decor { color: CategoryColor::Slate, average: None }
    }
}

/// Where the slots of `count` periods are: each `SLOT_WIDTH` wide after a
/// margin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotLayout {
    pub count: usize,
}

impl SlotLayout {
    /// The plot's content width.
    pub fn width(self) -> f64 {
        2.0 * PAD_SIDE + SLOT_WIDTH * self.count as f64
    }

    /// The left edge of slot `index`.
    pub fn x(self, index: usize) -> f64 {
        PAD_SIDE + SLOT_WIDTH * index as f64
    }

    /// The slot at `x`, if any.
    pub fn index_at(self, x: f64) -> Option<usize> {
        let offset = x - PAD_SIDE;
        if offset < 0.0 || self.count == 0 {
            return None;
        }
        let index = (offset / SLOT_WIDTH).floor() as usize;
        (index < self.count).then_some(index)
    }

    /// The slots at least partly inside the viewport from `scroll` over
    /// `viewport` pixels, as an inclusive range; `None` without slots.
    pub fn visible(self, scroll: f64, viewport: f64) -> Option<(usize, usize)> {
        if self.count == 0 {
            return None;
        }
        let last = self.count - 1;
        let first = (((scroll - PAD_SIDE) / SLOT_WIDTH).floor().max(0.0) as usize).min(last);
        let end = (((scroll + viewport - PAD_SIDE) / SLOT_WIDTH).ceil().max(1.0) as usize - 1).clamp(first, last);
        Some((first, end))
    }

    /// The span of slot `index` with the margin on both sides: what
    /// showing it brings into view.
    pub fn span(self, index: usize) -> (f64, f64) {
        (self.x(index) - PAD_SIDE, self.x(index) + SLOT_WIDTH + PAD_SIDE)
    }
}

/// The single bar of a category slot: (x, width).
pub fn single_bar_position(slot_x: f64) -> (f64, f64) {
    let gap = 12.0;
    (slot_x + gap, SLOT_WIDTH - 2.0 * gap)
}

/// The two bars of a slot: (x, width) of income and spending.
pub fn bar_positions(slot_x: f64) -> ((f64, f64), (f64, f64)) {
    let gap = 4.0;
    let width = (SLOT_WIDTH - 3.0 * gap) / 2.0;
    ((slot_x + gap, width), (slot_x + 2.0 * gap + width, width))
}

/// Maps amounts to heights: from the lowest to the highest value shown,
/// always including zero (a truncated axis exaggerates), with some room
/// above and below.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueScale {
    /// The data range, for gridlines.
    pub data_min: f64,
    pub data_max: f64,
    pub min: f64,
    pub range: f64,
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
    pub fn y(self, value: f64, top: f64, height: f64) -> f64 {
        top + (1.0 - (value - self.min) / self.range) * height
    }
}

/// The scale of the bars in slots `first..=last` (and the average line).
pub fn scale_of(data: &Data, first: usize, last: usize) -> ValueScale {
    ValueScale::fit(data.bars[first..=last].iter().flat_map(|bar| bar.values.extent()).chain(data.decor.average))
}

/// What the chart shows.
#[derive(Debug, Default)]
pub struct Data {
    pub bars: Vec<Bar>,
    /// Index into `bars`.
    pub selected: Option<usize>,
    pub format: Option<NumberFormat>,
    pub decor: Decor,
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
    fn showing_a_slot_pans_only_as_far_as_needed() {
        use crate::chart_pan::revealed;
        let layout = SlotLayout { count: 100 };
        let viewport = 5.0 * SLOT_WIDTH;
        let show = |index: usize, value: f64| {
            let (left, right) = layout.span(index);
            revealed(value, left, right, viewport)
        };

        assert_eq!(show(3, 0.0), 0.0);
        assert_eq!(show(50, 0.0), layout.x(50) + SLOT_WIDTH + PAD_SIDE - viewport);
        assert_eq!(show(2, 4000.0), layout.x(2) - PAD_SIDE);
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
