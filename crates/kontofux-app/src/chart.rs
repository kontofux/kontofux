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
//
// A balance history leaves out accounts whose balance isn't known yet
// (`kontofux_core::BalanceHistory`). Where one joins, the sum differs by an
// account, not by money: the line is interrupted there ([`strokes`]), it is
// lighter and dashed where some are missing, and [`left_out_notes`] says which
// and why.

use kontofux_core::{Assumed, BalanceHistory, BalancePoint, Currency, Money, NumberFormat, Settings};

use crate::i18n::{self, gettext, ngettext};
use crate::transaction_rows::amount_text;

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
/// last, lowest and highest balance, of the points with all accounts (of all
/// points if there are none), and whether others are missing some. `None`
/// without data.
pub fn summary(balances: &[BalancePoint], settings: Settings) -> Option<String> {
    let whole = balances.iter().position(|point| point.missing == 0);
    let shown = &balances[whole.unwrap_or(0)..];
    let (first, last) = (shown.first()?, shown.last()?);
    let amount = |money: Money| {
        format!("{} {}", settings.format_money(money), crate::i18n::currency_symbol(money.currency().as_str()))
    };
    let lowest = shown.iter().min_by_key(|point| point.balance.minor())?;
    let highest = shown.iter().max_by_key(|point| point.balance.minor())?;
    let start = crate::dates::format_date(first.period_start);
    let text = gettext(
        "Balance from {start} to {end}: {first} at the start, {last} at the end, lowest {lowest}, highest {highest}.",
    )
    .replace("{start}", &start)
    .replace("{end}", &crate::dates::format_date(last.period_start))
    .replace("{first}", &amount(first.balance))
    .replace("{last}", &amount(last.balance))
    .replace("{lowest}", &amount(lowest.balance))
    .replace("{highest}", &amount(highest.balance));
    let missing = match whole {
        Some(0) => return Some(text),
        // Translators: said after the balance chart's description by screen
        // readers; {start} is a date.
        Some(_) => gettext("Before {start}, some accounts are left out.").replace("{start}", &start),
        None => gettext("Some accounts are left out."),
    };
    Some(format!("{text} {missing}"))
}

/// The currency the chart shows of `history`, which has a series for each:
/// EUR, else the first one.
pub fn chart_currency(history: &BalanceHistory) -> Currency {
    let currencies = history.points.iter().map(|point| point.balance.currency());
    let currencies = currencies.chain(history.left_out.iter().map(|left_out| left_out.currency));
    currencies.min_by_key(|currency| (*currency != Currency::EUR, *currency)).unwrap_or(Currency::EUR)
}

/// A part of the line: points next to each other that are of the same
/// accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    /// The indices of its first and last point.
    pub first: usize,
    pub last: usize,
    /// Of all accounts; else some are missing.
    pub whole: bool,
}

/// The parts of the line through the points `first` to `last` of `balances`.
/// Between two of them an account joins: nothing connects them, so that it
/// can't look like money that came in.
pub fn strokes(balances: &[BalancePoint], first: usize, last: usize) -> Vec<Stroke> {
    let mut strokes: Vec<Stroke> = Vec::new();
    for (index, point) in balances.iter().enumerate().take(last.saturating_add(1)).skip(first) {
        match strokes.last_mut() {
            Some(stroke) if balances[stroke.last].missing == point.missing => stroke.last = index,
            _ => strokes.push(Stroke { first: index, last: index, whole: point.missing == 0 }),
        }
    }
    strokes
}

/// Most accounts [`left_out_notes`] names.
const MAX_NOTES: usize = 3;

/// Below the chart in `currency`: a line per account it leaves out before
/// some day, and why, e.g. "Without “Depot” before 9 December 2026: no earlier
/// statement of its holdings.", those hiding most first; at most
/// three, then how many more there are.
///
/// Then the accounts kept by hand that count before their first entry, with
/// the balance they count with, e.g. "“Cash” counts with 500.00 €, also before
/// its first entry."; several in one line.
pub fn notes(
    history: &BalanceHistory,
    currency: Currency,
    names: &dyn Fn(u64) -> String,
    settings: Settings,
) -> Vec<String> {
    let mut notes = left_out_notes(history, currency, names);
    notes.extend(assumed_note(history, currency, names, settings));
    notes
}

fn left_out_notes(history: &BalanceHistory, currency: Currency, names: &dyn Fn(u64) -> String) -> Vec<String> {
    let left_out: Vec<_> = history.left_out.iter().filter(|left_out| left_out.currency == currency).collect();
    // One more line would say as much as naming it.
    let named = if left_out.len() == MAX_NOTES + 1 { MAX_NOTES + 1 } else { MAX_NOTES };
    let mut notes: Vec<String> = left_out
        .iter()
        .take(named)
        .map(|left_out| {
            let text = match left_out.since {
                // Translators: an account the balance chart leaves out before
                // a day, and why, e.g. "Without “Depot” before 9 December
                // 2026: no earlier transactions."
                Some(since) => gettext("Without “{account}” before {date}: {reason}")
                    .replace("{date}", &crate::dates::format_long_date(since)),
                // Translators: an account the balance chart leaves out, and
                // why.
                None => gettext("Without “{account}”: {reason}"),
            };
            text.replace("{reason}", &crate::overview::unknown_balance_text(left_out.reason))
                .replace("{account}", &names(left_out.account_id))
        })
        .collect();
    let more = u32::try_from(left_out.len().saturating_sub(named)).unwrap_or(u32::MAX);
    if more > 0 {
        // Translators: after the accounts the balance chart leaves out before
        // some day.
        let text = ngettext("And without {n} more account.", "And without {n} more accounts.", more);
        notes.push(text.replace("{n}", &more.to_string()));
    }
    notes
}

/// The line of [`notes`] for the accounts that count before their first
/// entry, if there are any.
fn assumed_note(
    history: &BalanceHistory,
    currency: Currency,
    names: &dyn Fn(u64) -> String,
    settings: Settings,
) -> Option<String> {
    let assumed: Vec<_> = history.assumed.iter().filter(|assumed| assumed.balance.currency() == currency).collect();
    let amount = |assumed: &Assumed| amount_text(assumed.balance, settings);
    if let [only] = assumed[..] {
        // Translators: an account kept by hand in the sum the balance chart
        // shows, e.g. "“Cash” counts with 500.00 €, also before its first
        // entry."
        let text = gettext("“{account}” counts with {amount}, also before its first entry.");
        return Some(text.replace("{amount}", &amount(only)).replace("{account}", &names(only.account_id)));
    }
    let each = assumed.iter().take(MAX_NOTES).map(|assumed| {
        // Translators: one of several accounts and the balance it counts
        // with.
        gettext("“{account}” with {amount}")
            .replace("{amount}", &amount(assumed))
            .replace("{account}", &names(assumed.account_id))
    });
    let mut list: Vec<String> = each.collect();
    if list.is_empty() {
        return None;
    }
    let more = u32::try_from(assumed.len() - list.len()).unwrap_or(u32::MAX);
    if more > 0 {
        // Translators: at the end of a list of accounts.
        list.push(ngettext("{n} more account", "{n} more accounts", more).replace("{n}", &more.to_string()));
    }
    // Translators: {accounts} is a list like "“Cash” with 500.00 €, “Wallet”
    // with 20.00 €": accounts kept by hand in the sum the balance chart shows.
    let text = gettext("Also before their first entries count: {accounts}.");
    // Translators: separates the accounts of such a list.
    Some(text.replace("{accounts}", &list.join(&gettext(", "))))
}

/// Whether a series has enough points for a line (else the overview says
/// there is nothing to show yet).
pub fn has_development(balances: &[BalancePoint]) -> bool {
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
    use kontofux_core::{DecimalSeparator, LeftOut, UnknownBalance};

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);
    const PERIOD: NumberFormat = NumberFormat::new(DecimalSeparator::Period, true);

    fn point(year: i32, month: u32, minor: i64) -> BalancePoint {
        BalancePoint {
            period_start: kontofux_core::Date::new(year, month, 1).unwrap(),
            balance: Money::from_minor(minor, Currency::EUR),
            missing: 0,
        }
    }

    fn without(missing: u32, point: BalancePoint) -> BalancePoint {
        BalancePoint { missing, ..point }
    }

    /// The jump where an account joins is no gain: nothing connects its two
    /// sides, and the figures read out are those of all accounts.
    #[test]
    fn the_line_is_interrupted_where_an_account_joins() {
        let points = [
            without(2, point(2026, 1, 1_000)),
            without(2, point(2026, 2, 900)),
            without(1, point(2026, 3, -15_000_000)),
            point(2026, 4, 20_000),
            point(2026, 5, 30_000),
        ];
        let stroke = |first, last, whole| Stroke { first, last, whole };
        assert_eq!(strokes(&points, 0, 4), [stroke(0, 1, false), stroke(2, 2, false), stroke(3, 4, true)]);
        assert_eq!(strokes(&points, 1, 3), [stroke(1, 1, false), stroke(2, 2, false), stroke(3, 3, true)]);
        assert_eq!(strokes(&[], 0, 0), []);

        let text = summary(&points, kontofux_core::Settings::default()).unwrap();
        assert!(text.contains("200,00") && text.contains("300,00") && !text.contains("150.000"), "{text}");
        assert!(text.ends_with("Before 2026-04-01, some accounts are left out."), "{text}");
        let partial = summary(&points[..3], kontofux_core::Settings::default()).unwrap();
        assert!(partial.contains("-150.000,00") && partial.ends_with(" Some accounts are left out."), "{partial}");
    }

    #[test]
    fn the_accounts_left_out_are_named_with_the_reason() {
        let usd = Currency::new("USD").unwrap();
        let left_out = |account_id, currency, day: Option<u32>, reason| LeftOut {
            account_id,
            currency,
            since: day.and_then(|day| kontofux_core::Date::new(2026, 12, day)),
            reason,
        };
        let names = |id: u64| format!("Account {id}");
        let mut history = BalanceHistory {
            left_out: vec![
                left_out(1, Currency::EUR, None, UnknownBalance::Undated),
                left_out(9, usd, Some(20), UnknownBalance::NoHistory),
                left_out(2, Currency::EUR, Some(9), UnknownBalance::NoStatement),
            ],
            ..BalanceHistory::default()
        };
        assert_eq!(chart_currency(&history), Currency::EUR);
        let notes = |history: &BalanceHistory| left_out_notes(history, Currency::EUR, &names);
        let first = [
            "Without “Account 1”: enter its balance and the balance date in Edit Account.",
            "Without “Account 2” before 9 December 2026: no earlier statement of its holdings.",
        ];
        assert_eq!(notes(&history), first);
        let more = |history: &mut BalanceHistory, id| {
            history.left_out.push(left_out(id, Currency::EUR, Some(1), UnknownBalance::Duplicates));
        };
        more(&mut history, 3);
        more(&mut history, 4);
        assert_eq!(notes(&history).len(), 4, "the fourth one takes no more room than its number");
        more(&mut history, 5);
        assert_eq!(notes(&history).len(), 4);
        assert_eq!(notes(&history)[3], "And without 2 more accounts.");
        assert_eq!(left_out_notes(&history, usd, &names).len(), 1);
        assert_eq!(notes(&BalanceHistory::default()), Vec::<String>::new());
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
    fn accounts_kept_by_hand_are_named_with_the_balance_they_count_with() {
        let usd = Currency::new("USD").unwrap();
        let assumed = |account_id, minor, currency| Assumed { account_id, balance: Money::from_minor(minor, currency) };
        let names = |id: u64| format!("Cash {id}");
        let settings = Settings::default();
        let of = |assumed: Vec<Assumed>| {
            let history = BalanceHistory { assumed, ..BalanceHistory::default() };
            notes(&history, Currency::EUR, &names, settings)
        };
        let one = vec![assumed(1, 50_000, Currency::EUR), assumed(9, 1, usd)];
        assert_eq!(of(one), ["“Cash 1” counts with 500,00 €, also before its first entry."]);
        let several = |count: u64| (1..=count).map(|id| assumed(id, 1_000, Currency::EUR)).collect::<Vec<_>>();
        assert_eq!(
            of(several(2)),
            ["Also before their first entries count: “Cash 1” with 10,00 €, “Cash 2” with 10,00 €."]
        );
        assert!(of(several(5))[0].ends_with("“Cash 3” with 10,00 €, 2 more accounts."), "{:?}", of(several(5)));
        // After what is left out.
        let since = kontofux_core::Date::new(2026, 12, 9);
        let left_out = LeftOut { account_id: 7, currency: Currency::EUR, since, reason: UnknownBalance::NoHistory };
        let both = BalanceHistory { left_out: vec![left_out], assumed: several(1), ..BalanceHistory::default() };
        let lines = notes(&both, Currency::EUR, &names, settings);
        assert!(lines.len() == 2 && lines[0].starts_with("Without") && lines[1].starts_with("“Cash 1”"), "{lines:?}");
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
