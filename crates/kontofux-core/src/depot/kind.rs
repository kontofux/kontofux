/* depot/kind.rs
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

// Guessing what kind of security a name describes (pure). Deliberately
// conservative: only the product words fund providers put into the names
// of exchange-traded products count, as whole words. Anything else stays
// `Unknown` for the user to choose; a wrong guess would put a security
// into the wrong group of a report without anyone noticing.

use super::SecurityKind;

/// The kind `name` names: `Etf` for a name with the word "ETF" (as in
/// "… UCITS ETF"), `Etc` for one with "ETC" or "ETN"; `Unknown` otherwise,
/// and for a name with words of both.
pub fn guess_kind(name: &str) -> SecurityKind {
    let words = || name.split(|c: char| !c.is_alphanumeric());
    let has = |wanted: &[&str]| words().any(|word| wanted.iter().any(|w| word.eq_ignore_ascii_case(w)));
    match (has(&["ETF"]), has(&["ETC", "ETN"])) {
        (true, false) => SecurityKind::Etf,
        (false, true) => SecurityKind::Etc,
        _ => SecurityKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_words_of_exchange_traded_products_are_recognised() {
        let cases = [
            ("ISHS CORE MSCI WORLD UCITS ETF", SecurityKind::Etf),
            ("Xtrackers MSCI World UCITS ETF 1C", SecurityKind::Etf),
            ("Demo World Equity ETF (Acc)", SecurityKind::Etf),
            ("Vanguard FTSE All-World etf", SecurityKind::Etf),
            ("WisdomTree Physical Gold ETC", SecurityKind::Etc),
            ("Example Bitcoin ETN", SecurityKind::Etc),
            ("ETC-Gold Example", SecurityKind::Etc),
            // Not words of their own.
            ("Netflix Inc.", SecurityKind::Unknown),
            ("BETFAIR GROUP", SecurityKind::Unknown),
            ("Fetch Robotics", SecurityKind::Unknown),
            ("Etcetera Holdings", SecurityKind::Unknown),
            // Nothing a name alone tells reliably.
            ("Example Industries AG", SecurityKind::Unknown),
            ("Global Equity Fund", SecurityKind::Unknown),
            ("4,25% Bundesanleihe 2034", SecurityKind::Unknown),
            ("", SecurityKind::Unknown),
            // Contradicting words: no guess.
            ("Example ETF on ETC Basket", SecurityKind::Unknown),
        ];
        for (name, expected) in cases {
            assert_eq!(guess_kind(name), expected, "{name:?}");
        }
    }
}
