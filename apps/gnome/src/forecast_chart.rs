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
// so far as a solid line, from today on the expected balance as a dashed
// line in a shaded band (the likely range), and dots where payments are
// due. One period fits the width, so it doesn't scroll. Hovering shows a
// day's figures; the card writes everything out, and the chart describes
// itself to screen readers (`report_text::forecast_summary`). The geometry
// is in pure functions, tested without a display.

use std::cell::RefCell;
use std::rc::Rc;

use gettextrs::gettext;
use gtk::prelude::*;
use kontofux_core::reports::Forecast;
use kontofux_core::{Date, NumberFormat, Settings};

use crate::chart::{format_k, nice_grid_values};
use crate::chart_style::ChartStyle;
use crate::report_charts::ValueScale;
use kontofux_app::report_text::{day_text, money_text};

/// Width of the value labels on the left.
const AXIS_WIDTH: f64 = 52.0;
const PAD_TOP: f64 = 10.0;
const PAD_RIGHT: f64 = 10.0;
/// Radius of a due payment's dot.
const DOT_RADIUS: f64 = 3.5;

/// One day still to come, in major units (only for drawing).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Projected {
    pub(crate) expected: f64,
    pub(crate) low: f64,
    pub(crate) high: f64,
}

/// What the chart shows: one value per day of the period.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ForecastSeries {
    /// The balance at the end of each day so far, the last one today's.
    pub(crate) actual: Vec<f64>,
    /// From today (the same as the last actual value) to the period's
    /// end; empty without a projection.
    pub(crate) projected: Vec<Projected>,
    /// Day indices (from the first day) with payments due.
    pub(crate) due: Vec<usize>,
    /// Under the plot: the first day, today and the last day.
    pub(crate) labels: [String; 3],
    /// Per day, shown on hover.
    pub(crate) tooltips: Vec<String>,
}

impl ForecastSeries {
    /// How many days the chart spans.
    pub(crate) fn days(&self) -> usize {
        self.actual.len() + self.projected.len().saturating_sub(1)
    }

    /// The index of today.
    fn today(&self) -> usize {
        self.actual.len().saturating_sub(1)
    }

    /// The expected value on day `index` (the actual one up to today).
    fn expected(&self, index: usize) -> Option<f64> {
        match index.checked_sub(self.today()) {
            Some(offset) if !self.projected.is_empty() => self.projected.get(offset).map(|p| p.expected),
            _ => self.actual.get(index).copied(),
        }
    }

    fn scale(&self) -> ValueScale {
        ValueScale::fit(self.actual.iter().copied().chain(self.projected.iter().flat_map(|p| [p.low, p.high])))
    }
}

/// The chart's days from `forecast` (none without a balance so far).
pub(crate) fn forecast_series(forecast: &Forecast, today: Date, settings: Settings) -> Option<ForecastSeries> {
    let first = forecast.actual.first()?;
    let projected: Vec<Projected> = forecast
        .projection
        .iter()
        .flat_map(|projection| &projection.days)
        .map(|day| Projected {
            expected: day.expected.to_major_f64(),
            low: day.low.to_major_f64(),
            high: day.high.to_major_f64(),
        })
        .collect();
    let mut tooltips: Vec<String> = forecast
        .actual
        .iter()
        .map(|day| {
            // Translators: a day's balance in the forecast chart's tooltip.
            gettext("{date}\nBalance {amount}")
                .replace("{date}", &day_text(day.date, today))
                .replace("{amount}", &money_text(settings, day.balance))
        })
        .collect();
    for day in forecast.projection.iter().flat_map(|projection| projection.days.iter().skip(1)) {
        // Translators: a day still to come in the forecast chart's tooltip;
        // {low} and {high} are amounts.
        tooltips.push(
            gettext("{date}\nExpected {amount}\nLikely between {low} and {high}")
                .replace("{date}", &day_text(day.date, today))
                .replace("{amount}", &money_text(settings, day.expected))
                .replace("{low}", &money_text(settings, day.low))
                .replace("{high}", &money_text(settings, day.high)),
        );
    }
    let today_index = forecast.actual.len() - 1;
    let due = if projected.len() > 1 {
        // Late payments (and those due today) show from tomorrow, as the
        // projection counts them.
        let mut due: Vec<usize> = forecast
            .due
            .iter()
            .map(|payment| {
                let offset = usize::try_from(today.days_until(payment.date).max(1)).unwrap_or(usize::MAX);
                today_index.saturating_add(offset)
            })
            .filter(|&index| index < today_index + projected.len())
            .collect();
        due.dedup();
        due
    } else {
        Vec::new()
    };
    let last = forecast.projection.as_ref().and_then(|p| p.days.last()).map_or(today, |day| day.date);
    Some(ForecastSeries {
        actual: forecast.actual.iter().map(|day| day.balance.to_major_f64()).collect(),
        projected,
        due,
        labels: [day_text(first.date, today), gettext("Today"), day_text(last, today)],
        tooltips,
    })
}

/// The x coordinate of day `index` of `count` between `left` and `right`.
pub(crate) fn day_x(index: usize, count: usize, left: f64, right: f64) -> f64 {
    if count <= 1 {
        return (left + right) / 2.0;
    }
    left + (right - left) * index as f64 / (count - 1) as f64
}

/// The day nearest to `x`, if `x` is over the plot.
pub(crate) fn day_at(x: f64, count: usize, left: f64, right: f64) -> Option<usize> {
    if count == 0 || x < left - DOT_RADIUS * 2.0 || x > right + DOT_RADIUS * 2.0 {
        return None;
    }
    if count == 1 {
        return Some(0);
    }
    let step = (right - left) / (count - 1) as f64;
    Some((((x - left) / step).round().max(0.0) as usize).min(count - 1))
}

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
        for (offset, day) in series.projected.iter().enumerate() {
            let (px, py) = (x(today + offset), y(day.expected));
            if offset == 0 {
                cr.move_to(px, py);
            } else {
                cr.line_to(px, py);
            }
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

    // Today's line and the labels: first day, today, last day.
    style.text(cr, 0.35);
    cr.set_line_width(1.0);
    cr.move_to(x(today), PAD_TOP);
    cr.line_to(x(today), PAD_TOP + plot_h);
    let _ = cr.stroke();
    let baseline = PAD_TOP + plot_h + label_band - 6.0;
    let mut placed: Vec<(f64, f64)> = Vec::new();
    for (index, label) in [(today, &series.labels[1]), (0, &series.labels[0]), (count - 1, &series.labels[2])] {
        let Ok(extents) = cr.text_extents(label) else { continue };
        let start = (x(index) - extents.width() / 2.0).clamp(left, (right - extents.width()).max(left));
        let end = start + extents.width();
        // Today's label wins over an edge label it would overlap.
        if placed.iter().any(|&(a, b)| start < b + 6.0 && end + 6.0 > a) {
            continue;
        }
        placed.push((start, end));
        style.text(cr, if index == today { 1.0 } else { 0.7 });
        cr.move_to(start, baseline);
        let _ = cr.show_text(label);
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::{
        Cadence, Direction, DuePayment, Forecast, ForecastDay, PayeeKey, Projection, SeriesKey,
    };
    use kontofux_core::{Currency, Money};

    use super::*;

    fn date(month: u32, day: u32) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn forecast(projection: bool) -> Forecast {
        let today = date(11, 17);
        let due = |date: Date| DuePayment {
            date,
            amount: eur(-1_000),
            name: "Telekom".into(),
            category: None,
            cadence: Cadence::Monthly,
            key: SeriesKey { payee: PayeeKey::Name("telekom".into()), direction: Direction::Out, amount: eur(1_000) },
        };
        Forecast {
            currency: Currency::EUR,
            period_end: date(11, 20),
            days_left: 3,
            balance_now: eur(10_000),
            due: vec![due(date(11, 15)), due(date(11, 19))],
            due_in: eur(0),
            due_out: eur(2_000),
            salary_overdue: false,
            projection: projection.then(|| Projection {
                expected_end: eur(7_000),
                low_end: eur(6_000),
                high_end: eur(7_500),
                everyday_out: eur(1_000),
                per_day: None,
                periods: 3,
                days: (0..4)
                    .map(|offset| kontofux_core::reports::ProjectedDay {
                        date: today.add_days(offset),
                        expected: eur(10_000 - offset * 1_000),
                        low: eur(10_000 - offset * 1_300),
                        high: eur(10_000 - offset * 800),
                    })
                    .collect(),
            }),
            actual: (15..=17).map(|day| ForecastDay { date: date(11, day), balance: eur(10_000) }).collect(),
        }
    }

    #[test]
    fn the_chart_spans_the_days_so_far_and_to_come() {
        let series = forecast_series(&forecast(true), date(11, 17), Settings::default()).unwrap();

        assert_eq!(series.actual, [100.0, 100.0, 100.0]);
        assert_eq!(series.projected.len(), 4, "today to 20 November");
        assert_eq!(series.days(), 6, "15 to 20 November");
        assert_eq!(series.tooltips.len(), 6);
        assert_eq!(series.due, [3, 4], "the late payment shows tomorrow, the other on its day");
        assert_eq!(series.labels[1], "Today");
        assert_eq!(series.expected(4), Some(80.0));
        assert_eq!(series.expected(1), Some(100.0));
    }

    #[test]
    fn without_a_projection_only_the_days_so_far_show() {
        let series = forecast_series(&forecast(false), date(11, 17), Settings::default()).unwrap();

        assert_eq!(series.days(), 3);
        assert!(series.projected.is_empty() && series.due.is_empty());
    }

    #[test]
    fn days_spread_over_the_width_and_are_found_again_by_position() {
        assert_eq!(day_x(0, 5, 50.0, 250.0), 50.0);
        assert_eq!(day_x(4, 5, 50.0, 250.0), 250.0);
        assert_eq!(day_x(0, 1, 50.0, 250.0), 150.0, "a single day in the middle");
        assert_eq!(day_at(149.0, 5, 50.0, 250.0), Some(2));
        assert_eq!(day_at(10.0, 5, 50.0, 250.0), None, "over the axis");
        assert_eq!(day_at(255.0, 5, 50.0, 250.0), Some(4));
        assert_eq!(day_at(100.0, 0, 50.0, 250.0), None);
    }
}
