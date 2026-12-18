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
    // Eight periods part time, then full time again.
    let leave = |period: usize| if (EVENT..EVENT + 8).contains(&period) { 1_200 } else { 0 };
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
        scenario("fall, extra in 1st", |p| (3_000 - since(p, 1_200), at(p, 1_500), 0), |p| 3_000 - since(p, 1_200)),
        scenario(
            "fall, extra in 2nd",
            |p| (3_000 - since(p, 1_200), at(p.saturating_sub(1), 1_500), 0),
            |p| 3_000 - since(p, 1_200),
        ),
        scenario(
            "fall, extra in 3rd",
            |p| (3_000 - since(p, 1_200), at(p.saturating_sub(2), 1_500), 0),
            |p| 3_000 - since(p, 1_200),
        ),
        scenario("parental leave", |p| (3_000 - leave(p), 0, 0), |p| 3_000 - leave(p)),
        scenario(
            "spending falls, one-off",
            |p| (1_200 - since(p, 400), everyday(p) + at(p.saturating_sub(1), 1_500), 0),
            |p| 2_100 - since(p, 400),
        ),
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
    println!("How far off at worst, from the 4th period after a change on:");
    for (name, method) in METHODS {
        let row: Vec<String> = scenarios.iter().map(|s| format!("{} {}", s.name, worst(method, s, 4))).collect();
        println!("{name}: {}", row.join(", "));
    }
    let of = |method: &str, scenario: &str| {
        let method = METHODS.iter().find(|(name, _)| *name == method).unwrap().1;
        worst(method, scenarios.iter().find(|s| s.name == scenario).unwrap(), 4)
    };

    // The method in use is never far off …
    for scenario in &scenarios {
        let off = worst(in_use, scenario, 4);
        assert!(off <= 90, "{}: {off} off", scenario.name);
    }
    // … where each other one fails at something.
    assert!(of("mean of 6", "one-time bonus") > 800 && of("mean of 12", "one-time bonus") > 400);
    assert!(of("median of 12", "pay rise") == 300 && of("median of 6", "fall, extra in 1st") == 600);
    assert!(of("trimmed mean", "pay rise") > 200 && of("winsorised mean", "new rent") > 200);
    assert!(of("weighted median", "fall, extra in 2nd") == 1_200);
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
fn a_clean_change_counts_from_the_third_period_on() {
    let scenarios = scenarios();
    for name in ["pay rise", "new rent", "parental leave"] {
        let scenario = scenarios.iter().find(|s| s.name == name).unwrap();
        assert!(worst(in_use, scenario, 3) <= 90, "{name}");
    }
}

/// A pseudo-random number generator, the same on every run.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

#[test]
fn after_spending_falls_random_one_offs_rarely_keep_the_old_level() {
    // Everyday spending of about 2,100 falls by 400; in one period of eight
    // something costs 500 to 3,000 more.
    let mut kept = 0;
    let runs = 400;
    for seed in 0..runs {
        let mut random = Lcg(seed);
        let values: Vec<i128> = (0..EVENT + 6)
            .map(|period| {
                let level = if period >= EVENT { 1_700 } else { 2_100 };
                let one_off = if random.below(8) == 0 { 500 + random.below(2_500) as i128 } else { 0 };
                level + random.below(200) as i128 - 100 + one_off
            })
            .collect();
        if typical(&values).unwrap().value > 1_900 {
            kept += 1;
        }
    }
    assert!(kept * 100 <= runs * 20, "{kept} of {runs} still more than half the change off in the 6th period");
}

#[test]
fn noise_alone_seldom_looks_like_a_change() {
    let mut changes = 0;
    let runs = 400;
    for seed in 0..runs {
        let mut random = Lcg(seed + 1_000);
        let values: Vec<i128> = (0..12).map(|_| 2_000 + random.below(200) as i128 - 100).collect();
        changes += usize::from(typical(&values).unwrap().since_change);
    }
    assert!(changes * 100 <= runs as usize * 6, "{changes} of {runs}");
    // A change of less than 5 % is none.
    let small = [[2_000; 9].as_slice(), &[2_080, 2_090, 2_085]].concat();
    assert!(!typical(&small).unwrap().since_change);
}

impl Lcg {
    /// About normally distributed around 0 with standard deviation `sd`
    /// (the sum of twelve uniform values).
    fn normal(&mut self, sd: i128) -> i128 {
        let sum: i128 = (0..12).map(|_| self.below(1_000) as i128).sum();
        (sum - 6_000) * sd / 1_000
    }
}

#[test]
fn noise_seldom_looks_like_a_lasting_change_and_usual_stays_steady() {
    for (sd, most_percent) in [(100, 6), (200, 13)] {
        let (mut changes, mut off, mut off_median) = (0, 0, 0);
        let runs = 1_000;
        for seed in 0..runs {
            let mut random = Lcg(seed + 5_000);
            let mut values: Vec<i128> = (0..12).map(|_| 2_100 + random.normal(sd)).collect();
            let usual = typical(&values).unwrap();
            changes += usize::from(usual.since_change);
            off += (usual.value - 2_100).abs();
            off_median += (median(&mut values).unwrap() - 2_100).abs();
        }
        assert!(changes * 100 <= runs as usize * most_percent, "sd {sd}: {changes} of {runs}");
        assert!(off * 100 <= off_median * 115, "sd {sd}: {off} against {off_median} for the plain median");
    }
}

#[test]
fn dear_winter_months_are_no_lasting_change_once_a_year_shows_them() {
    // About 2,000 a month; three dear winter months each year.
    let winter = |period: usize| match period % 12 {
        0 => 2_400,
        1 => 2_700,
        2 => 2_500,
        _ => 2_000 + (period as i128 % 3) * 20,
    };
    let values: Vec<i128> = (0..27).map(winter).collect();
    assert_eq!(values.len(), MAX_USUAL_PERIODS + SEASON_PERIODS + 6);
    let usual = typical(&values).unwrap();
    assert!(!usual.since_change && usual.value < 2_100, "{usual:?}");
    // Without a year before, three dear months look like a change.
    assert!(typical(&values[3..15]).unwrap().since_change);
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
