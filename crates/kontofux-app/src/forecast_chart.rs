/* forecast_chart.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the forecast chart shows (the GNOME app's `forecast_chart` draws
// it): one value per day of the period, the balance so far and the
// projection with its range, the days with payments due, and where each
// day is across the plot's width.

use kontofux_core::reports::Forecast;
use kontofux_core::{Date, Settings};

use crate::i18n::gettext;
use crate::report_charts::ValueScale;
use crate::report_text::{day_text, money_text};

/// Radius of a due payment's dot.
pub const DOT_RADIUS: f64 = 3.5;

/// One day still to come, in major units (only for drawing).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projected {
    pub expected: f64,
    pub low: f64,
    pub high: f64,
}

/// What the chart shows: one value per day of the period.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ForecastSeries {
    /// The balance at the end of each day so far, the last one today's.
    pub actual: Vec<f64>,
    /// From today (the same as the last actual value) to the period's
    /// end; empty without a projection.
    pub projected: Vec<Projected>,
    /// Day indices (from the first day) with payments due.
    pub due: Vec<usize>,
    /// Under the plot: the first day, today and the last day.
    pub labels: [String; 3],
    /// Per day, shown on hover.
    pub tooltips: Vec<String>,
}

impl ForecastSeries {
    /// How many days the chart spans.
    pub fn days(&self) -> usize {
        self.actual.len() + self.projected.len().saturating_sub(1)
    }

    /// The index of today.
    pub fn today(&self) -> usize {
        self.actual.len().saturating_sub(1)
    }

    /// The expected value on day `index` (the actual one up to today).
    pub fn expected(&self, index: usize) -> Option<f64> {
        match index.checked_sub(self.today()) {
            Some(offset) if !self.projected.is_empty() => self.projected.get(offset).map(|p| p.expected),
            _ => self.actual.get(index).copied(),
        }
    }

    pub fn scale(&self) -> ValueScale {
        ValueScale::fit(self.actual.iter().copied().chain(self.projected.iter().flat_map(|p| [p.low, p.high])))
    }
}

/// The chart's days from `forecast` (none without a balance so far).
pub fn forecast_series(forecast: &Forecast, today: Date, settings: Settings) -> Option<ForecastSeries> {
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
pub fn day_x(index: usize, count: usize, left: f64, right: f64) -> f64 {
    if count <= 1 {
        return (left + right) / 2.0;
    }
    left + (right - left) * index as f64 / (count - 1) as f64
}

/// The day nearest to `x`, if `x` is over the plot.
pub fn day_at(x: f64, count: usize, left: f64, right: f64) -> Option<usize> {
    if count == 0 || x < left - DOT_RADIUS * 2.0 || x > right + DOT_RADIUS * 2.0 {
        return None;
    }
    if count == 1 {
        return Some(0);
    }
    let step = (right - left) / (count - 1) as f64;
    Some((((x - left) / step).round().max(0.0) as usize).min(count - 1))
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
            ahead: Vec::new(),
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
