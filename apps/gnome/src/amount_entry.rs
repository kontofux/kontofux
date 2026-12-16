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
// text that isn't an amount (the reading and the messages are
// `kontofux_app::amount_entry`).
//
// Only the text in the field changes; what is stored is always the parsed
// `Money`.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use kontofux_app::amount_entry::{parse_amount_text, parse_currency};
use kontofux_core::{Currency, NumberFormat};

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
