/* amount_entry.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Everything every amount entry field shares: reading what the user typed
// or pasted in the configured number format (`kontofux_core::NumberFormat`,
// which does the actual parsing), showing a parsed amount in that format
// again once the user is done with the field, and the error messages for
// text that isn't an amount.
//
// Only the text in the field changes; what is stored is always the parsed
// `Money`.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_core::{Currency, Money, NumberFormat, ParseMoneyError};

/// The currency code typed into a currency field, if it is one.
pub(crate) fn parse_currency(text: &str) -> Option<Currency> {
    Currency::new(text.trim().to_uppercase().as_str()).ok()
}

/// Reads an amount typed or pasted into a field for `currency`: like
/// [`NumberFormat::parse_amount`], which ignores the currency's ISO code
/// around the number, but also ignores the symbol the app shows for that
/// currency ("1.234,56 €", "-€5"). Any other symbol is refused.
pub(crate) fn parse_amount_text(
    format: NumberFormat,
    text: &str,
    currency: Currency,
) -> Result<Money, ParseMoneyError> {
    format.parse_amount(&strip_currency_symbol(text, currency), currency)
}

/// `text` without the display symbol of `currency` before or after the
/// number, keeping a minus sign written before the symbol ("-€5" → "-5").
pub(crate) fn strip_currency_symbol(text: &str, currency: Currency) -> String {
    let symbol = kontofux_app::i18n::currency_symbol(currency.as_str());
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
pub(crate) fn amount_error_message(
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

/// Shows the amount in `row` in `format` (configured separators, exactly
/// the currency's number of decimals) if it parses; leaves anything else
/// as typed for the field's own validation to report.
pub(crate) fn reformat_amount(row: &adw::EntryRow, format: NumberFormat, currency: Currency) {
    if let Some(formatted) = reformatted_text(format, &row.text(), currency) {
        row.set_text(&formatted);
    }
}

/// What an amount field holding `text` shows instead, if anything: the
/// parsed amount in `format`, unless it doesn't parse or already reads so.
fn reformatted_text(format: NumberFormat, text: &str, currency: Currency) -> Option<String> {
    let formatted = format.format_amount(parse_amount_text(format, text, currency).ok()?);
    (formatted != text).then_some(formatted)
}

/// Tells a paste or drop from typing: the text arriving next after a paste
/// (keyboard, menu, middle click) or a drop began is pasted; anything else,
/// even several characters at once from an input method or on-screen
/// keyboard, is typed.
#[derive(Debug, Default)]
struct PasteTracker {
    pending: Cell<bool>,
}

impl PasteTracker {
    /// A paste or drop began; its text arrives later (the clipboard is
    /// read asynchronously).
    fn paste_started(&self) {
        self.pending.set(true);
    }

    /// A key was pressed or the drop ended: a paste that brought no text
    /// is over.
    fn paste_over(&self) {
        self.pending.set(false);
    }

    /// Text was inserted: whether it is the pasted text.
    fn inserted(&self) -> bool {
        self.pending.replace(false)
    }
}

/// Shows the amount in `amount_row` in `format` whenever the user is done
/// with it: when the row loses the keyboard focus, on Enter, and right
/// after something was pasted (or dropped) into it, never while typing,
/// so the cursor never jumps. `currency` tells the row's current currency.
///
/// Rewrites from focus loss or an insertion are deferred to the next
/// main-loop iteration: changing a GtkText's contents from within its own
/// focus-out or insert-text handling is the kind of reentrancy GTK warns
/// about.
pub(crate) fn connect_amount_formatting(
    amount_row: &adw::EntryRow,
    format: NumberFormat,
    currency: impl Fn() -> Option<Currency> + 'static,
) {
    let currency: Rc<dyn Fn() -> Option<Currency>> = Rc::new(currency);
    let reformat_later = {
        let row = amount_row.downgrade();
        let currency = Rc::clone(&currency);
        move || {
            let (row, currency) = (row.clone(), Rc::clone(&currency));
            glib::idle_add_local_once(move || {
                if let (Some(row), Some(currency)) = (row.upgrade(), currency()) {
                    reformat_amount(&row, format, currency);
                }
            });
        }
    };

    let focus_controller = gtk::EventControllerFocus::new();
    let on_leave = reformat_later.clone();
    focus_controller.connect_leave(move |_| on_leave());
    amount_row.add_controller(focus_controller);

    if let Some(text) = amount_row.delegate().and_downcast::<gtk::Text>() {
        watch_pastes(&text, reformat_later);
    }

    amount_row.connect_entry_activated(move |row| {
        if let Some(currency) = currency() {
            reformat_amount(row, format, currency);
        }
    });
}

/// Calls `on_pasted` after text was pasted or dropped into `text` (see
/// [`PasteTracker`]).
fn watch_pastes(text: &gtk::Text, on_pasted: impl Fn() + 'static) {
    let tracker = Rc::new(PasteTracker::default());
    {
        // Ctrl+V, Shift+Insert and the context menu's "Paste".
        let tracker = Rc::clone(&tracker);
        text.connect_paste_clipboard(move |_| tracker.paste_started());
    }
    // Middle click pastes the primary selection. Capture phase: seen
    // before the text's own gesture handles it.
    let middle_click = gtk::GestureClick::builder().button(gtk::gdk::BUTTON_MIDDLE).build();
    middle_click.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let tracker = Rc::clone(&tracker);
        middle_click.connect_pressed(move |_, _, _, _| tracker.paste_started());
    }
    text.add_controller(middle_click);
    // A drop: from entering the field until leaving it, which happens after
    // the dropped text arrived.
    let drop_motion = gtk::DropControllerMotion::new();
    {
        let tracker = Rc::clone(&tracker);
        drop_motion.connect_enter(move |_, _, _| tracker.paste_started());
    }
    {
        let tracker = Rc::clone(&tracker);
        drop_motion.connect_leave(move |_| tracker.paste_over());
    }
    text.add_controller(drop_motion);
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let tracker = Rc::clone(&tracker);
        keys.connect_key_pressed(move |_, _, _, _| {
            tracker.paste_over();
            glib::Propagation::Proceed
        });
    }
    text.add_controller(keys);
    text.connect_insert_text(move |_, _, _| {
        if tracker.inserted() {
            on_pasted();
        }
    });
}

/// [`connect_amount_formatting`] for an amount whose currency is typed into
/// `currency_row`. Changing the currency shows the amount again for the new
/// one if it parses there ("1.500,00" EUR becomes "1.500" for JPY), so an
/// amount formatted for one currency never stays refused for the next.
pub(crate) fn connect_amount_with_currency_row(
    amount_row: &adw::EntryRow,
    currency_row: &adw::EntryRow,
    format: NumberFormat,
) {
    let currency = currency_row.downgrade();
    connect_amount_formatting(amount_row, format, move || {
        currency.upgrade().and_then(|row| parse_currency(&row.text()))
    });

    let amount = amount_row.downgrade();
    currency_row.connect_changed(move |currency_row| {
        if let (Some(amount), Some(currency)) = (amount.upgrade(), parse_currency(&currency_row.text())) {
            reformat_amount(&amount, format, currency);
        }
    });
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
    fn only_pasted_text_counts_as_pasted() {
        let tracker = PasteTracker::default();
        // An input method commits several characters at once: typed.
        assert!(!tracker.inserted());
        tracker.paste_started();
        assert!(tracker.inserted(), "the paste's text");
        assert!(!tracker.inserted(), "typing after it");
        // A paste of an empty clipboard, then typing.
        tracker.paste_started();
        tracker.paste_over();
        assert!(!tracker.inserted());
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
                    let shown =
                        format!("{} {}", settings.format_money(amount), kontofux_app::i18n::currency_symbol(code));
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
}
