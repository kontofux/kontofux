/* settings_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the Preferences offer (the GNOME app's `settings_dialog` is the
// dialog): the languages, number and date formats and auto-lock times in the
// order of their dropdowns, with their labels, and the palette the colour-blind
// switch stands for.

use kontofux_core::{
    AutoLock, ColorPalette, Currency, Date, DateStyle, DecimalSeparator, Language, Money, NumberFormat,
};

use crate::dates;
use crate::i18n::{gettext, AVAILABLE_LANGUAGES};

/// The number formats offered, in the order of the dropdown: a period or
/// a comma as thousands separator (with the other one for the decimals),
/// or no thousands separator. Each is shown as an example amount written
/// in it, see [`number_format_label`].
pub const NUMBER_FORMATS: [NumberFormat; 4] = [
    NumberFormat::new(DecimalSeparator::Comma, true),
    NumberFormat::new(DecimalSeparator::Period, true),
    NumberFormat::new(DecimalSeparator::Comma, false),
    NumberFormat::new(DecimalSeparator::Period, false),
];

/// The language row lists "System Default" first, then
/// [`AVAILABLE_LANGUAGES`].
pub fn index_of_language(language: Language) -> u32 {
    AVAILABLE_LANGUAGES.iter().position(|info| info.language == language).map_or(0, |index| index as u32 + 1)
}

pub fn language_at_index(index: u32) -> Language {
    index
        .checked_sub(1)
        .and_then(|index| AVAILABLE_LANGUAGES.get(index as usize))
        .map_or(Language::System, |info| info.language)
}

pub fn index_of_number_format(format: NumberFormat) -> u32 {
    NUMBER_FORMATS.iter().position(|candidate| *candidate == format).unwrap_or(0) as u32
}

pub fn number_format_at_index(index: u32) -> NumberFormat {
    NUMBER_FORMATS.get(index as usize).copied().unwrap_or_default()
}

/// The date format row lists the system's first, then [`DateStyle::ALL`].
pub fn index_of_date_style(style: Option<DateStyle>) -> u32 {
    let place = style.and_then(|style| DateStyle::ALL.iter().position(|candidate| *candidate == style));
    place.map_or(0, |index| index as u32 + 1)
}

pub fn date_style_at_index(index: u32) -> Option<DateStyle> {
    index.checked_sub(1).and_then(|index| DateStyle::ALL.get(index as usize)).copied()
}

/// The dropdown entries of the date format row, in its order: the last day
/// of `today`'s year in each format.
pub fn date_style_labels(today: Date) -> Vec<String> {
    // Translators: the entry of the date format list that follows the
    // system's settings; {example} is a date in that format.
    let system = gettext("System Default ({example})").replace("{example}", &dates::example(None, today));
    std::iter::once(system).chain(DateStyle::ALL.into_iter().map(|style| dates::example(Some(style), today))).collect()
}

pub fn index_of_auto_lock(auto_lock: AutoLock) -> u32 {
    AutoLock::ALL.iter().position(|candidate| *candidate == auto_lock).unwrap_or(0) as u32
}

pub fn auto_lock_at_index(index: u32) -> AutoLock {
    AutoLock::ALL.get(index as usize).copied().unwrap_or_default()
}

/// The dropdown entry for `auto_lock`.
pub fn auto_lock_label(auto_lock: AutoLock) -> String {
    match auto_lock {
        AutoLock::After5Minutes => gettext("5 Minutes"),
        AutoLock::After15Minutes => gettext("15 Minutes"),
        AutoLock::After30Minutes => gettext("30 Minutes"),
        AutoLock::After1Hour => gettext("1 Hour"),
        AutoLock::Never => gettext("Never"),
    }
}

/// The palette the colour-blindness switch stands for.
pub fn palette_for(red_green_safe: bool) -> ColorPalette {
    if red_green_safe {
        ColorPalette::RedGreenSafe
    } else {
        ColorPalette::Standard
    }
}

/// The dropdown entry for `format`: an amount written in it, rendered by
/// the same formatter as every amount in the app.
pub fn number_format_label(format: NumberFormat) -> String {
    format.format_amount(Money::from_minor(123_456_789, Currency::EUR))
}

#[cfg(test)]
mod tests {
    use kontofux_core::Settings;

    use super::*;

    #[test]
    fn language_index_round_trips_for_every_variant() {
        for info in AVAILABLE_LANGUAGES {
            assert_eq!(language_at_index(index_of_language(info.language)), info.language);
        }
        assert_eq!(index_of_language(Language::System), 0);
        assert_eq!(language_at_index(0), Language::System);
    }

    #[test]
    fn every_number_format_is_offered_once() {
        for separator in [DecimalSeparator::Comma, DecimalSeparator::Period] {
            for grouped in [true, false] {
                let format = NumberFormat::new(separator, grouped);
                assert_eq!(number_format_at_index(index_of_number_format(format)), format);
            }
        }
    }

    #[test]
    fn every_auto_lock_choice_is_offered_once_with_its_own_label() {
        for auto_lock in AutoLock::ALL {
            assert_eq!(auto_lock_at_index(index_of_auto_lock(auto_lock)), auto_lock);
        }
        assert_eq!(auto_lock_at_index(99), AutoLock::default());
        let labels: Vec<String> = AutoLock::ALL.into_iter().map(auto_lock_label).collect();
        assert_eq!(labels, ["5 Minutes", "15 Minutes", "30 Minutes", "1 Hour", "Never"]);
    }

    #[test]
    fn number_formats_are_shown_as_examples() {
        let labels: Vec<String> = NUMBER_FORMATS.into_iter().map(number_format_label).collect();
        assert_eq!(labels, ["1.234.567,89", "1,234,567.89", "1234567,89", "1234567.89"]);
    }

    #[test]
    fn every_date_style_is_offered_once_as_an_example_after_the_system_s() {
        for style in DateStyle::ALL.map(Some).into_iter().chain([None]) {
            assert_eq!(date_style_at_index(index_of_date_style(style)), style);
        }
        assert_eq!(index_of_date_style(None), 0);
        assert_eq!(date_style_at_index(99), None);
        assert_eq!(
            date_style_labels(Date::new(2027, 4, 3).unwrap()),
            ["System Default (2027-12-31)", "31.12.2027", "31/12/2027", "31-12-2027", "12/31/2027", "2027-12-31"]
        );
    }

    #[test]
    fn default_settings_map_to_the_first_combo_row_entry() {
        let defaults = Settings::default();

        assert_eq!(index_of_language(defaults.language), 0);
        assert_eq!(index_of_number_format(defaults.number_format()), 0);
    }

    #[test]
    fn out_of_range_index_falls_back_to_the_default_rather_than_panicking() {
        assert_eq!(language_at_index(99), Language::System);
        assert_eq!(number_format_at_index(99), Settings::default().number_format());
    }
}
