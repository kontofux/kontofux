/* tests.rs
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

// What "usual" must achieve, on simulated histories, and how other methods
// do there: `the_methods_compared` prints the table (`cargo test
// the_methods_compared -- --nocapture`).

use super::super::stats::div_round;
use super::*;

/// One period's figure, in major units.
#[derive(Debug, Clone, Copy)]
struct Figure {
    /// Payments of a fixed amount every month: salary, rent.
    regular: i128,
    /// Everything else.
    other: i128,
    /// Payments that come once a year.
    yearly: i128,
}

/// A history: the figure of every period, and what to expect of the one
/// after it (yearly payments with their share).
struct Scenario {
    name: &'static str,
    figures: Vec<Figure>,
    expected: Vec<i128>,
    /// From which number of periods on the methods are judged.
    from: usize,
}

const PERIODS: usize = 28;
/// When something happens.
const EVENT: usize = 14;

/// Everyday spending of about 900, differing by up to 150, the same on
/// every run.
fn everyday(period: usize) -> i128 {
    const DIFFERENCES: [i128; 11] = [40, -110, 85, -20, 150, -70, 10, -140, 120, -45, 60];
    900 + DIFFERENCES[period % DIFFERENCES.len()]
}

fn scenario(
    name: &'static str,
    figure: impl Fn(usize) -> (i128, i128, i128),
    expected: impl Fn(usize) -> i128,
) -> Scenario {
    Scenario {
        name,
        figures: (0..PERIODS).map(figure).map(|(regular, other, yearly)| Figure { regular, other, yearly }).collect(),
        expected: (0..PERIODS).map(expected).collect(),
        from: MAX_USUAL_PERIODS,
    }
}

fn at(period: usize, amount: i128) -> i128 {
    if period == EVENT {
        amount
    } else {
        0
    }
}

fn scenarios() -> Vec<Scenario> {
    let since = |period: usize, amount: i128| if period >= EVENT { amount } else { 0 };
    let partner = [600, 600, 0, 1_200, 600, 0, 600, 1_200, 600, 600, 0, 600, 1_200];
    vec![
        scenario("one-time bonus", |p| (3_000, at(p, 5_000), 0), |_| 3_000),
        scenario("13th salary each year", |p| (3_000, if p % 12 == 10 { 3_000 } else { 0 }, 0), |_| 3_000),
        scenario("pay rise", |p| (3_000 + since(p, 300), 0, 0), |p| 3_000 + since(p, 300)),
        scenario(
            "pay rise after a bonus",
            |p| (3_000 + since(p, 300), if p == EVENT - 3 { 5_000 } else { 0 }, 0),
            |p| 3_000 + since(p, 300),
        ),
        scenario("yearly insurance", |p| (1_200, everyday(p), if p % 12 == 4 { 900 } else { 0 }), |_| 2_175),
        scenario("tax refund", |p| (3_000, if p % 12 == 6 { 900 } else { 0 }, 0), |_| 3_000),
        scenario("irregular partner", |p| (3_000, partner[p % partner.len()], 0), |_| 3_600),
        scenario("one holiday", |p| (1_200, everyday(p) + at(p, 3_000), 0), |_| 2_100),
        scenario(
            "two one-offs",
            |p| (1_200, everyday(p) + at(p, 3_000) + at(p.saturating_sub(2), 2_500), 0),
            |_| 2_100,
        ),
        scenario("new rent", |p| (1_200 + since(p, 400), everyday(p), 0), |p| 2_100 + since(p, 400)),
        Scenario {
            from: MIN_USUAL_PERIODS,
            ..scenario("3 or 4 periods", |p| (1_200, if p == 1 { 3_900 } else { everyday(p) }, 0), |_| 2_100)
        },
    ]
}

type Method = fn(&[Figure]) -> i128;

fn totals(figures: &[Figure], most: usize) -> Vec<i128> {
    figures[figures.len().saturating_sub(most)..].iter().map(|f| f.regular + f.other + f.yearly).collect()
}

fn mean(values: &[i128]) -> i128 {
    div_round(values.iter().sum(), values.len() as i128)
}

/// The mean without the lowest and highest `cut` of `values`.
fn trimmed(mut values: Vec<i128>, cut: usize) -> i128 {
    let cut = cut.min((values.len() - 1) / 2);
    values.sort_unstable();
    mean(&values[cut..values.len() - cut])
}

/// The mean with the lowest and highest `cut` of `values` set to the next.
fn winsorised(mut values: Vec<i128>, cut: usize) -> i128 {
    let cut = cut.min((values.len() - 1) / 2);
    values.sort_unstable();
    let (low, high) = (values[cut], values[values.len() - 1 - cut]);
    mean(&values.iter().map(|value| (*value).clamp(low, high)).collect::<Vec<_>>())
}

/// The median, the newest of `values` counting most.
fn weighted_median(values: Vec<i128>) -> i128 {
    let total: usize = (1..=values.len()).sum();
    let mut weighted: Vec<(i128, usize)> = values.into_iter().zip(1..).collect();
    weighted.sort_unstable();
    let mut sum = 0;
    weighted
        .iter()
        .find(|(_, weight)| {
            sum += weight;
            2 * sum >= total
        })
        .unwrap()
        .0
}

/// Regular payments at their latest amount, once it came three times, and
/// the median of the rest.
fn regular_and_rest(figures: &[Figure]) -> i128 {
    let latest = figures.last().unwrap().regular;
    let seen = figures.iter().rev().take_while(|f| f.regular == latest).count();
    // Before that it is neither the old payment (ended) nor a new one.
    let regular = if seen >= 3 { latest } else { 0 };
    let rest: Vec<i128> = figures[figures.len().saturating_sub(MAX_USUAL_PERIODS)..].iter().map(|f| f.other).collect();
    regular + median(&mut rest.clone()).unwrap()
}

/// The method in use: yearly payments by their share, then [`typical`].
fn in_use(figures: &[Figure]) -> i128 {
    let values: Vec<i128> = figures.iter().map(|f| f.regular + f.other).collect();
    let yearly = figures.iter().rev().map(|f| f.yearly).find(|&amount| amount > 0).unwrap_or(0);
    typical(&values).unwrap().value + yearly / 12
}

const METHODS: [(&str, Method); 9] = [
    ("mean of 6", |f| mean(&totals(f, 6))),
    ("mean of 12", |f| mean(&totals(f, 12))),
    ("median of 6", |f| median(&mut totals(f, 6)).unwrap()),
    ("median of 12", |f| median(&mut totals(f, 12)).unwrap()),
    ("trimmed mean", |f| trimmed(totals(f, 12), 3)),
    ("winsorised mean", |f| winsorised(totals(f, 12), 2)),
    ("weighted median", |f| weighted_median(totals(f, 12))),
    ("regular + rest", regular_and_rest),
    ("in use", in_use),
];

/// How far `method` is off, at worst, over the periods judged; after a
/// change of the level only from the `settled`th period with it on.
fn worst(method: Method, scenario: &Scenario, settled: usize) -> i128 {
    let last = if scenario.from == MIN_USUAL_PERIODS { MIN_USUAL_PERIODS + 1 } else { PERIODS - 1 };
    (scenario.from..=last)
        .filter(|&count| {
            let expected = scenario.expected[count - 1];
            scenario.expected[..count].iter().rev().take(settled).all(|&e| e == expected)
        })
        .map(|count| (method(&scenario.figures[..count]) - scenario.expected[count - 1]).abs())
        .max()
        .unwrap()
}

#[test]
fn the_methods_compared() {
    let scenarios = scenarios();
    println!("How far off at worst, from the 3rd period after a change on:");
    for (name, method) in METHODS {
        let row: Vec<String> = scenarios.iter().map(|s| format!("{} {}", s.name, worst(method, s, 3))).collect();
        println!("{name}: {}", row.join(", "));
    }
    let of = |method: &str, scenario: &str| {
        let method = METHODS.iter().find(|(name, _)| *name == method).unwrap().1;
        worst(method, scenarios.iter().find(|s| s.name == scenario).unwrap(), 3)
    };

    // The method in use is never far off …
    for scenario in &scenarios {
        let off = worst(in_use, scenario, 3);
        assert!(off <= 90, "{}: {off} off", scenario.name);
    }
    // … where each other one fails at something.
    assert!(of("mean of 6", "one-time bonus") > 800 && of("mean of 12", "one-time bonus") > 400);
    assert!(of("median of 12", "pay rise") == 300 && of("median of 6", "pay rise") == 150);
    assert!(of("trimmed mean", "pay rise") > 200 && of("winsorised mean", "new rent") > 200);
    assert!(of("weighted median", "pay rise") == 300);
    assert!(of("median of 12", "yearly insurance") >= 75, "the insurance is missing");
}

#[test]
fn until_a_new_contract_is_known_regular_payments_alone_would_miss_a_whole_rent() {
    let scenarios = scenarios();
    let new_rent = scenarios.iter().find(|s| s.name == "new rent").unwrap();
    assert!(worst(regular_and_rest, new_rent, 1) > 1_500);
    assert!(worst(in_use, new_rent, 1) < 500, "the old level until the new one lasts");
}

#[test]
fn one_odd_period_changes_nothing_and_a_lasting_change_counts_from_the_third_period_on() {
    let of = |values: &[i128]| typical(values).unwrap();
    let before = vec![3_000; 12];
    assert_eq!(of(&before), Typical { value: 3_000, periods: 12, since_change: false });

    let with = |new: &[i128]| of(&[before.as_slice(), new].concat());
    assert_eq!(with(&[8_000]).value, 3_000);
    assert_eq!(with(&[3_300, 3_300]), Typical { value: 3_000, periods: 12, since_change: false });
    assert_eq!(with(&[3_300, 3_300, 3_300]), Typical { value: 3_300, periods: 3, since_change: true });
    assert_eq!(with(&[3_300; 5]), Typical { value: 3_300, periods: 5, since_change: true });
    assert_eq!(with(&[3_300; 12]), Typical { value: 3_300, periods: 12, since_change: false });
    assert_eq!(with(&[2_000; 3]).value, 2_000, "downwards as well");
    assert_eq!(of(&[3_000, 3_000, 3_000, 8_000, 3_000, 3_000, 3_300, 3_300, 3_300]).value, 3_300, "after a bonus");
    // One-offs within three periods are no new level.
    assert_eq!(with(&[8_000, 3_100, 7_000]).value, 3_000);
    // A bonus after the change doesn't hide it.
    assert_eq!(with(&[3_300, 3_300, 3_300, 9_000]).value, 3_300);
}

#[test]
fn fewer_than_three_periods_show_nothing_usual() {
    assert_eq!(typical(&[]), None);
    assert_eq!(typical(&[3_000, 3_000]), None);
    assert_eq!(typical(&[3_000, 9_000, 3_100]).map(|t| (t.value, t.periods)), Some((3_100, 3)));
    assert_eq!(typical(&[3_000, 9_000, 3_100, 3_000]).map(|t| (t.value, t.periods)), Some((3_050, 4)));
}

#[test]
fn values_of_one_level_are_not_taken_apart() {
    for count in 6..=PERIODS {
        let values: Vec<i128> = (0..count).map(everyday).collect();
        let typical = typical(&values).unwrap();
        assert!((840..=960).contains(&typical.value), "{count}: {typical:?}");
    }
}
