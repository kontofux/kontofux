/* amount_entry.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Reading what the user typed or pasted into an amount field, in the
// configured number format (`kontofux_core::NumberFormat`, which does the
// actual parsing), and the error messages for text that isn't an amount.
// The GNOME app's `amount_entry` connects them to its fields.

use kontofux_core::{Currency, Money, NumberFormat, ParseMoneyError};

use crate::i18n::{gettext, ngettext};

/// The currency code typed into a currency field, if it is one.
pub fn parse_currency(text: &str) -> Option<Currency> {
    Currency::new(text.trim().to_uppercase().as_str()).ok()
}

/// Reads an amount typed or pasted into a field for `currency`: like
/// [`NumberFormat::parse_amount`], which ignores the currency's ISO code
/// around the number, but also ignores the symbol the app shows for that
/// currency ("1.234,56 €", "-€5"). Any other symbol is refused.
pub fn parse_amount_text(format: NumberFormat, text: &str, currency: Currency) -> Result<Money, ParseMoneyError> {
    format.parse_amount(&strip_currency_symbol(text, currency), currency)
}

/// `text` without the display symbol of `currency` before or after the
/// number, keeping a minus sign written before the symbol ("-€5" → "-5").
pub fn strip_currency_symbol(text: &str, currency: Currency) -> String {
    let symbol = crate::i18n::currency_symbol(currency.as_str());
    let text = text.trim();
    if symbol == currency.as_str() {
        // The ISO code is handled by the core parser.
        return text.to_owned();
    }
    let (sign, unsigned) = match text.chars().next() {
        Some(c @ ('-' | '\u{2212}' | '+')) => (&text[..c.len_utf8()], &text[c.len_utf8()..]),
        _ => ("", text),
    };
    if let Some(rest) = unsigned.trim_start().strip_prefix(symbol.as_str()) {
        return format!("{sign}{}", rest.trim_start());
    }
    match text.strip_suffix(symbol.as_str()) {
        Some(rest) => rest.trim_end().to_owned(),
        None => text.to_owned(),
    }
}

/// The message for an amount field whose text didn't parse. Every message
/// shows an example in the configured format and the currency's precision.
/// `not_a_number` is the field's own message for text that isn't a number
/// at all, with an `{example}` placeholder.
pub fn amount_error_message(
    error: ParseMoneyError,
    not_a_number: &str,
    format: NumberFormat,
    currency: Currency,
) -> String {
    let message = match error {
        ParseMoneyError::Empty | ParseMoneyError::Invalid => not_a_number.to_owned(),
        ParseMoneyError::MisplacedSeparator => {
            gettext("The separators in this amount don't fit together. Write it like {example}.")
        }
        ParseMoneyError::TooManyDecimals { max: 0 } => {
            gettext("Enter a whole number without decimal places, for example {example}.")
        }
        ParseMoneyError::TooManyDecimals { max } => ngettext(
            "Use at most {n} decimal place, for example {example}.",
            "Use at most {n} decimal places, for example {example}.",
            max,
        )
        .replace("{n}", &max.to_string()),
        ParseMoneyError::OutOfRange => gettext("This amount is too large."),
    };
    message.replace("{example}", &format.example(currency))
}

/// What an amount field holding `text` shows instead, if anything: the
/// parsed amount in `format`, unless it doesn't parse or already reads so.
pub fn reformatted_text(format: NumberFormat, text: &str, currency: Currency) -> Option<String> {
    let formatted = format.format_amount(parse_amount_text(format, text, currency).ok()?);
    (formatted != text).then_some(formatted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::DecimalSeparator;

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);
    const PERIOD: NumberFormat = NumberFormat::new(DecimalSeparator::Period, true);

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn parse_currency_accepts_lower_case_and_whitespace() {
        assert_eq!(parse_currency(" eur "), Some(Currency::EUR));
        assert_eq!(parse_currency("EURO"), None);
    }

    #[test]
    fn the_display_symbol_of_the_field_currency_is_ignored() {
        for text in ["1.234,56 €", "€1.234,56", "€ 1.234,56", " 1.234,56€ "] {
            assert_eq!(parse_amount_text(COMMA, text, Currency::EUR), Ok(eur(123_456)), "{text:?}");
        }
        assert_eq!(parse_amount_text(PERIOD, "-€5", Currency::EUR), Ok(eur(-500)));
        assert_eq!(parse_amount_text(PERIOD, "- € 5.10", Currency::EUR), Ok(eur(-510)));
        assert_eq!(parse_amount_text(PERIOD, "€-5", Currency::EUR), Ok(eur(-500)));
        assert_eq!(parse_amount_text(PERIOD, "5 EUR", Currency::EUR), Ok(eur(500)));
        let dollar = Currency::new("USD").unwrap();
        assert_eq!(parse_amount_text(PERIOD, "$1,234.50", dollar), Ok(Money::from_minor(123_450, dollar)));
    }

    /// An amount copied from a list (`Settings::format_money` plus the
    /// currency's symbol, as `transactions.rs`/`accounts.rs` show it) and
    /// pasted into a field reads back as the same amount.
    #[test]
    fn a_displayed_amount_pastes_back_to_the_same_amount() {
        for (decimal_separator, grouped) in
            [(DecimalSeparator::Comma, true), (DecimalSeparator::Period, true), (DecimalSeparator::Comma, false)]
        {
            let settings = kontofux_core::Settings {
                decimal_separator,
                thousands_separator_enabled: grouped,
                ..Default::default()
            };
            for code in ["EUR", "USD", "CHF", "JPY", "KWD", "SEK"] {
                let currency = Currency::new(code).unwrap();
                for minor in [0, 5, -123_456_789, 100_000, i64::MAX] {
                    let amount = Money::from_minor(minor, currency);
                    let shown = format!("{} {}", settings.format_money(amount), crate::i18n::currency_symbol(code));
                    assert_eq!(parse_amount_text(settings.number_format(), &shown, currency), Ok(amount), "{shown:?}");
                }
            }
        }
    }

    #[test]
    fn another_currency_symbol_is_refused() {
        assert_eq!(parse_amount_text(COMMA, "$5", Currency::EUR), Err(ParseMoneyError::Invalid));
        assert_eq!(parse_amount_text(COMMA, "5 € €", Currency::EUR), Err(ParseMoneyError::Invalid));
    }

    #[test]
    fn error_messages_show_an_example_in_the_configured_format() {
        let not_a_number = "Amount must be a number, for example {example}.";
        let message = |error, format, currency| amount_error_message(error, not_a_number, format, currency);
        assert_eq!(
            message(ParseMoneyError::Invalid, COMMA, Currency::EUR),
            "Amount must be a number, for example 1.234,56."
        );
        assert_eq!(
            message(ParseMoneyError::Empty, PERIOD, Currency::EUR),
            "Amount must be a number, for example 1,234.56."
        );
        assert_eq!(
            message(ParseMoneyError::MisplacedSeparator, COMMA, Currency::EUR),
            "The separators in this amount don't fit together. Write it like 1.234,56."
        );
        assert_eq!(
            message(ParseMoneyError::TooManyDecimals { max: 2 }, PERIOD, Currency::EUR),
            "Use at most 2 decimal places, for example 1,234.56."
        );
        let yen = Currency::new("JPY").unwrap();
        assert_eq!(
            message(ParseMoneyError::TooManyDecimals { max: 0 }, COMMA, yen),
            "Enter a whole number without decimal places, for example 1.234."
        );
        assert_eq!(message(ParseMoneyError::OutOfRange, COMMA, Currency::EUR), "This amount is too large.");
    }

    #[test]
    fn a_parsed_amount_is_shown_in_the_configured_format() {
        assert_eq!(reformatted_text(COMMA, "1500", Currency::EUR).as_deref(), Some("1.500,00"));
        assert_eq!(reformatted_text(PERIOD, " 1234.5 ", Currency::EUR).as_deref(), Some("1,234.50"));
        assert_eq!(reformatted_text(COMMA, "1,234.56 €", Currency::EUR).as_deref(), Some("1.234,56"));
        assert_eq!(reformatted_text(PERIOD, "12,5", Currency::EUR).as_deref(), Some("12.50"));
        assert_eq!(reformatted_text(COMMA, "1.500,00", Currency::EUR), None);
        // Text that doesn't parse stays as typed.
        assert_eq!(reformatted_text(COMMA, "12,345", Currency::EUR), None);
        assert_eq!(reformatted_text(COMMA, "abc", Currency::EUR), None);
        assert_eq!(reformatted_text(COMMA, "", Currency::EUR), None);
    }

    /// A changed currency shows the same amount with the new currency's
    /// decimals, and never turns one amount into another.
    #[test]
    fn a_new_currency_keeps_the_amount() {
        let yen = Currency::new("JPY").unwrap();
        let dinar = Currency::new("KWD").unwrap();
        assert_eq!(reformatted_text(COMMA, "1.500,00", yen).as_deref(), Some("1.500"));
        assert_eq!(reformatted_text(COMMA, "1.500", dinar).as_deref(), Some("1.500,000"));
        assert_eq!(reformatted_text(COMMA, "1.500,000", Currency::EUR).as_deref(), Some("1.500,00"));
        assert_eq!(reformatted_text(PERIOD, "1,500.00", yen).as_deref(), Some("1,500"));
        // Cents can't become yen, and one dinar is not a thousand euro.
        assert_eq!(reformatted_text(COMMA, "12,50", yen), None);
        assert_eq!(reformatted_text(PERIOD, "1.000", Currency::EUR), None);
    }
}
