/* system.rs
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

// Which of the `DateStyle`s the system's own date format is: from how the
// system writes a sample day, or, where it has no data for the locale (a
// Flatpak runtime only has those of the installed languages), from the
// locale's name. The frontend asks its system; nothing here does.

use kontofux_core::{Date, DateStyle};

/// The day a frontend writes in the system's date format for
/// [`system_style`]: its day, month and year can't be taken for each other.
pub fn sample_day() -> Date {
    Date::from_day_number(SAMPLE_DAY_NUMBER)
}

/// 28 December 2026.
const SAMPLE_DAY_NUMBER: i64 = 20_815;

/// The style of the system's date format. `locale` is the name of the locale
/// for dates (e.g. "de_DE.UTF-8"), as the user set it; `sample` is
/// [`sample_day`] as the system writes it in that locale, if it has the data
/// for it. `None` if neither tells, or for the "C" locale, whose dates are a
/// programming language's and nobody's choice.
///
/// A year of two digits becomes one of four, and an order and separator that
/// aren't offered together the style with that order.
pub fn system_style(locale: &str, sample: Option<&str>) -> Option<DateStyle> {
    let (language, territory) = locale_parts(locale)?;
    // The C library's data writes dates in Austria, Belgium and Luxembourg as
    // 2026-12-28, which nobody there does.
    if language == "de" {
        return Some(DateStyle::DayMonthYearDots);
    }
    sample.and_then(style_of_sample).or_else(|| style_of_locale(language, territory))
}

/// Language and territory of a locale's name (`language_TERRITORY.codeset
/// @modifier`), the territory empty if it has none; `None` for the "C" locale.
fn locale_parts(name: &str) -> Option<(&str, &str)> {
    let name = name.split(['.', '@']).next().unwrap_or_default();
    if matches!(name, "" | "C" | "POSIX") {
        return None;
    }
    Some(name.split_once('_').unwrap_or((name, "")))
}

/// The style in which `text` is [`sample_day`]: its three numbers are the
/// day, the month and the year, in the order they are in; `None` if it holds
/// others (a month's name, another calendar, other digits).
pub(super) fn style_of_sample(text: &str) -> Option<DateStyle> {
    let mut numbers = text.split(|c: char| !c.is_ascii_digit()).filter(|number| !number.is_empty());
    let (first, second, third, None) = (numbers.next()?, numbers.next()?, numbers.next()?, numbers.next()) else {
        return None;
    };
    let is_year = |number: &str| matches!(number, "2026" | "26");
    match (first, second, third) {
        ("28", "12", year) if is_year(year) => match text.chars().find(|c| matches!(c, '.' | '/' | '-')) {
            Some('.') => Some(DateStyle::DayMonthYearDots),
            Some('-') => Some(DateStyle::DayMonthYearDashes),
            _ => Some(DateStyle::DayMonthYearSlashes),
        },
        ("12", "28", year) if is_year(year) => Some(DateStyle::MonthDayYear),
        (year, "12", "28") if is_year(year) => Some(DateStyle::YearMonthDay),
        _ => None,
    }
}

/// How dates are written in the more common locales, for systems without the
/// data of the one that is set. As in the C library's data (a test compares
/// them with what is installed).
fn style_of_locale(language: &str, territory: &str) -> Option<DateStyle> {
    Some(match (language, territory) {
        ("en", "US") => DateStyle::MonthDayYear,
        ("en" | "fr", "CA") | ("en", "DK") => DateStyle::YearMonthDay,
        ("fr" | "it", "CH") | ("fr", "LU") | ("sv", "FI") => DateStyle::DayMonthYearDots,
        (
            "be" | "bg" | "bs" | "cs" | "dsb" | "et" | "fi" | "hr" | "hsb" | "is" | "kk" | "lb" | "mk" | "nb" | "nn"
            | "pl" | "ro" | "ru" | "sk" | "sl" | "sq" | "sr" | "uk",
            _,
        ) => DateStyle::DayMonthYearDots,
        (
            "af" | "ar" | "ast" | "ca" | "el" | "en" | "es" | "fr" | "gl" | "he" | "hi" | "id" | "it" | "ms" | "mt"
            | "oc" | "pt" | "th" | "vi",
            _,
        ) => DateStyle::DayMonthYearSlashes,
        ("da" | "nl" | "tr", _) => DateStyle::DayMonthYearDashes,
        ("eo" | "hu" | "ja" | "ko" | "lt" | "lv" | "sv" | "zh", _) => DateStyle::YearMonthDay,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_day_is_28_december_2026() {
        assert_eq!(sample_day(), Date::new(2026, 12, 28).unwrap());
    }

    /// Samples as the C library writes them (`date +%x`).
    #[test]
    fn the_system_s_sample_decides() {
        for (locale, sample, style) in [
            ("de_DE.UTF-8", "28.12.2026", DateStyle::DayMonthYearDots),
            ("en_US.UTF-8", "12/28/2026", DateStyle::MonthDayYear),
            ("en_GB.UTF-8", "28/12/26", DateStyle::DayMonthYearSlashes),
            ("en_CA.UTF-8", "2026-12-28", DateStyle::YearMonthDay),
            ("en_DK.UTF-8", "2026-12-28", DateStyle::YearMonthDay),
            ("nl_NL.UTF-8", "28-12-26", DateStyle::DayMonthYearDashes),
            ("cs_CZ.UTF-8", "28.12.2026", DateStyle::DayMonthYearDots),
            ("hr_HR.UTF-8", "28.12.2026.", DateStyle::DayMonthYearDots),
            // An order and separator that aren't offered together.
            ("ja_JP.UTF-8", "2026年12月28日", DateStyle::YearMonthDay),
            ("xx_XX.UTF-8", "2026/12/28", DateStyle::YearMonthDay),
            ("xx_XX.UTF-8", "12-28-2026", DateStyle::MonthDayYear),
            ("xx_XX.UTF-8", "28 12 2026", DateStyle::DayMonthYearSlashes),
            // One the user made, with a format of its own.
            ("en_US@mine", "2026-12-28", DateStyle::YearMonthDay),
        ] {
            assert_eq!(system_style(locale, Some(sample)), Some(style), "{locale} {sample}");
        }
    }

    #[test]
    fn german_dates_have_dots_in_every_country() {
        for (locale, sample) in
            [("de_AT.UTF-8", "2026-12-28"), ("de_LU.UTF-8", "2026-12-28"), ("de_CH.UTF-8", "28.12.2026")]
        {
            assert_eq!(system_style(locale, Some(sample)), Some(DateStyle::DayMonthYearDots), "{locale}");
        }
    }

    /// Without the locale's data (the C library then writes dates as in the
    /// "C" locale, which must not be passed on), or with a sample that has no
    /// numeric month, the name decides.
    #[test]
    fn without_a_readable_sample_the_locale_s_name_decides() {
        for (locale, sample, style) in [
            ("de_DE.UTF-8", None, DateStyle::DayMonthYearDots),
            ("de", None, DateStyle::DayMonthYearDots),
            ("en_US.utf8", None, DateStyle::MonthDayYear),
            ("en_IE.UTF-8@euro", None, DateStyle::DayMonthYearSlashes),
            ("fr_FR", None, DateStyle::DayMonthYearSlashes),
            ("fr_CH.UTF-8", None, DateStyle::DayMonthYearDots),
            ("sv_SE.UTF-8", None, DateStyle::YearMonthDay),
            ("nl_BE.UTF-8", None, DateStyle::DayMonthYearDashes),
            ("nb_NO.UTF-8", Some("28. des. 2026"), DateStyle::DayMonthYearDots),
            ("th_TH.UTF-8", Some("28/12/2569"), DateStyle::DayMonthYearSlashes),
        ] {
            assert_eq!(system_style(locale, sample), Some(style), "{locale}");
        }
    }

    #[test]
    fn a_locale_nothing_is_known_about_and_the_c_locale_decide_nothing() {
        assert_eq!(system_style("xx_XX.UTF-8", None), None);
        assert_eq!(system_style("xx_XX.UTF-8", Some("28 décembre 2026")), None);
        assert_eq!(system_style("fa_IR", Some("۲۸/۱۲/۲۶")), None);
        for c in ["C", "POSIX", "C.UTF-8", "C.utf8", ""] {
            assert_eq!(system_style(c, Some("12/28/26")), None, "{c:?} isn't the United States");
        }
    }

    #[test]
    fn other_numbers_are_no_sample() {
        for text in ["", "28.12.", "28.12.2026 00:00", "26.12.28.1", "29.12.2026", "12.2026.28", "28.12.226"] {
            assert_eq!(style_of_sample(text), None, "{text}");
        }
    }
}
