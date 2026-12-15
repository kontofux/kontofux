/* chart.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the balance chart shows besides its drawing (the GNOME app's
// `chart` draws it): its summary for screen readers, how wide it is and
// which points are in view, its axis labels and how many of them fit, and
// the gridlines. Positions are in pixels of the plot's content.

use kontofux_core::{Money, NumberFormat};

use crate::i18n::{self, gettext};

/// Minimum horizontal space, in pixels, reserved per data point. Chosen to
/// comfortably fit a 45°-rotated axis label (see `axis_label`) without
/// crowding; `draw_balance_chart` requests at least `MIN_POINT_SPACING *
/// (n - 1)` of content width so the chart pans horizontally
/// rather than cramped once there are more points than fit.
const MIN_POINT_SPACING: f64 = 40.0;

/// Breathing room at the plot's own left and right edges.
pub const PAD_LEFT: f64 = 8.0;
pub const PAD_RIGHT: f64 = 12.0;

/// What the chart shows, for screen readers: the time span and the first,
/// last, lowest and highest balance. `None` without data.
pub fn summary(balances: &[kontofux_core::BalancePoint], settings: kontofux_core::Settings) -> Option<String> {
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
pub fn has_development(balances: &[kontofux_core::BalancePoint]) -> bool {
    balances.len() >= 2
}

/// The content width the plot asks for with `points` points: at least
/// `MIN_POINT_SPACING` per point, so a long history pans.
pub fn content_width(points: usize, pad_left: f64, pad_right: f64) -> f64 {
    pad_left + pad_right + MIN_POINT_SPACING * points.saturating_sub(1) as f64
}

/// The first and last index of `n` points (`n` ≥ 1) spread over a plot
/// `chart_w` wide after `pad_left`, that lie in (or, at the edges, half
/// in) a viewport `viewport_w` wide scrolled to `scroll_x`.
pub fn visible_range(n: usize, scroll_x: f64, viewport_w: f64, pad_left: f64, chart_w: f64) -> (usize, usize) {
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

/// A representative sample label for `period`, standing in for whatever
/// labels actually end up drawn: real X-axis labels for a given period all
/// have essentially the same shape ("13 Aug", "Q3 '26", ...), so measuring
/// one fixed, deliberately-wide sample instead of the real ones is both
/// cheap — O(1) regardless of how many points there are, unlike scanning
/// every label in a potentially huge history — and, just as importantly,
/// *stable*: the reserved label band stops jittering in height as you
/// scroll past labels of slightly different width.
pub fn representative_label(period: kontofux_core::BalancePeriod) -> &'static str {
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

/// How many points to skip between shown X-axis labels so that, even
/// rotated 45°, no two of them can overlap: `rotated_footprint` (see
/// the GNOME app's `rotated_label_footprint`) divided by the per-point spacing `step`,
/// rounded up. `1` (show every label) if there's no measurable risk of
/// overlap.
pub fn label_stride_for(rotated_footprint: f64, step: f64) -> usize {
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
pub fn axis_label(period_start: kontofux_core::Date, period: kontofux_core::BalancePeriod) -> String {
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
pub fn nice_grid_values(min: f64, max: f64, target_count: usize) -> Vec<f64> {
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
pub fn format_k(val: f64, format: NumberFormat) -> String {
    if val.abs() >= 1_000.0 {
        // Tenths of thousands; the cast saturates for absurd values.
        let tenths = (val / 100.0).round() as i64;
        format!("{}k", format.format_fixed(tenths, 1))
    } else {
        format.format_fixed(val.round() as i64, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::DecimalSeparator;

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);
    const PERIOD: NumberFormat = NumberFormat::new(DecimalSeparator::Period, true);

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
