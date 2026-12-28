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

use kontofux_core::reports::Outlook;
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

/// What the chart shows: one value per day of the current and the next
/// period.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ForecastSeries {
    /// The balance at the end of each day so far, the last one today's.
    pub actual: Vec<f64>,
    /// From today, with the payments due by now, to the next period's end.
    pub projected: Vec<Projected>,
    /// The day the next period starts on.
    pub next_period: Option<usize>,
    /// The days with the lowest balance of each period.
    pub lowest: Vec<usize>,
    /// Day indices (from the first day) with payments due, by day.
    pub due: Vec<usize>,
    /// Under the plot, by day, the most important first: where two don't fit
    /// beside each other, the later one is left out.
    pub labels: Vec<(usize, String)>,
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

    /// The expected value on day `index` (the actual one before today).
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

/// The chart's days from `outlook` (none without a balance so far).
pub fn forecast_series(outlook: &Outlook, today: Date, settings: Settings) -> Option<ForecastSeries> {
    let first = outlook.actual.first()?;
    let last = outlook.days.last()?;
    let today_index = outlook.actual.len() - 1;
    // Late payments show today, as the forecast counts them.
    let index = |date: Date| today_index + usize::try_from(today.days_until(date).max(0)).unwrap_or(0);
    let projected = outlook.days.iter().map(|day| Projected {
        expected: day.expected.to_major_f64(),
        low: day.low.to_major_f64(),
        high: day.high.to_major_f64(),
    });
    let mut tooltips: Vec<String> = outlook
        .actual
        .iter()
        .map(|day| {
            // Translators: a day's balance in the forecast chart's tooltip.
            gettext("{date}\nBalance {amount}")
                .replace("{date}", &day_text(day.date, today))
                .replace("{amount}", &money_text(settings, day.balance))
        })
        .collect();
    tooltips.extend(outlook.days.iter().skip(1).map(|day| {
        let text = if outlook.everyday_from.is_some() {
            // Translators: a day still to come in the forecast chart's
            // tooltip; {low} and {high} are amounts.
            gettext("{date}\nExpected {amount}\nLikely between {low} and {high}")
                .replace("{low}", &money_text(settings, day.low))
                .replace("{high}", &money_text(settings, day.high))
        } else {
            gettext("{date}\nExpected {amount}")
        };
        text.replace("{date}", &day_text(day.date, today)).replace("{amount}", &money_text(settings, day.expected))
    }));
    let mut due: Vec<usize> = outlook.payments.iter().map(|payment| index(payment.date)).collect();
    due.dedup();
    let next = outlook.periods[1].start;
    let label = |date: Date| (index(date), day_text(date, today));
    Some(ForecastSeries {
        actual: outlook.actual.iter().map(|day| day.balance.to_major_f64()).collect(),
        projected: projected.collect(),
        next_period: Some(index(next)),
        lowest: outlook.periods.iter().map(|period| index(period.lowest.date)).collect(),
        due,
        labels: vec![(today_index, gettext("Today")), label(next), label(last.date), (0, day_text(first.date, today))],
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
    use super::*;
    use crate::forecast_text::tests::{outlook, TODAY};

    #[test]
    fn the_chart_spans_both_periods() {
        let outlook = outlook();
        let series = forecast_series(&outlook, TODAY, Settings::default()).unwrap();

        assert_eq!(series.actual, [950.0, 900.0]);
        assert_eq!(series.today(), 1);
        assert_eq!(series.days(), 5, "13 to 17 November");
        assert_eq!(series.tooltips.len(), 5);
        assert_eq!(series.next_period, Some(3));
        assert_eq!(series.lowest, [2, 4]);
        assert_eq!(series.due, [1, 3, 4], "the late payment shows today");
        assert_eq!(series.labels.iter().map(|(day, _)| *day).collect::<Vec<_>>(), [1, 3, 4, 0]);
        assert_eq!(series.labels[0].1, "Today");
        assert_eq!(series.expected(1), Some(860.0), "with what is late");
        assert_eq!(series.expected(0), Some(950.0));
        assert!(series.tooltips[4].contains("Likely between"), "{}", series.tooltips[4]);
        let scale = series.scale();
        assert!(scale.data_min <= -300.0, "the likely range fits");
    }

    #[test]
    fn without_an_estimate_the_tooltips_name_no_range() {
        let mut outlook = outlook();
        outlook.everyday_from = None;
        let series = forecast_series(&outlook, TODAY, Settings::default()).unwrap();
        assert!(!series.tooltips[4].contains("between"), "{}", series.tooltips[4]);
        outlook.actual.clear();
        assert_eq!(forecast_series(&outlook, TODAY, Settings::default()), None);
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
