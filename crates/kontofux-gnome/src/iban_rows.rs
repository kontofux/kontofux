/* iban_rows.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The IBAN, Bank and BIC rows that the payment forms and the address book's
// editor share. Leaving the IBAN row formats a valid IBAN in groups of four
// (an invalid one is marked) and looks a German IBAN's bank up in the bank
// directory: its name is shown in the Bank row, and its BIC goes into an
// empty BIC row.
//
// The rows never change what the user entered behind their back: a BIC the
// app filled in (from the bank directory, or by whoever uses the rows, see
// `IbanRows::fill_bic`) is removed again when the IBAN changes; one the
// user typed stays. Formatting the IBAN (spaces, case) is no change.
//
// Whoever uses the rows hears of both events through `IbanHooks`, called
// by the rows' own handlers after they are done: a change to another IBAN,
// and the focus leaving the IBAN row once it is formatted. One handler per
// event, so the order never depends on GTK's order of signal handlers or
// event controllers.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_core::sepa;

use crate::application::KontofuxApplication;
use crate::plain_text;
use crate::widgets::mark_invalid;

/// Whether a row's `text` is the one the app filled in (`auto`), so that
/// it goes when the IBAN changes; what the user typed stays.
pub(crate) fn is_auto_filled(text: &str, auto: Option<&str>) -> bool {
    auto.is_some_and(|auto| auto == text.trim())
}

/// Whether the IBAN row's `text` is another IBAN than `previous`
/// (normalised). Formatting it (spaces, case) is no change.
pub(crate) fn is_other_iban(previous: &str, text: &str) -> bool {
    sepa::normalize_iban(text) != previous
}

/// The BIC to fill in after a lookup found `found` for the IBAN's bank:
/// only into an empty row.
fn bic_to_fill(text: &str, found: Option<&str>) -> Option<String> {
    found.filter(|_| text.trim().is_empty()).map(str::to_owned)
}

/// Calls `on_leave` whenever the keyboard focus leaves `row`.
fn on_focus_leave(row: &impl IsA<gtk::Widget>, on_leave: impl Fn() + 'static) {
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(move |_| on_leave());
    row.add_controller(focus);
}

/// What the owner of [`IbanRows`] is told, after the rows handled it.
#[derive(Default)]
pub(crate) struct IbanHooks {
    /// The IBAN changed to another one; what the app filled in for the old
    /// one is gone from the BIC row already.
    pub(crate) changed: Option<Box<dyn Fn()>>,
    /// The keyboard focus left the IBAN row; a valid IBAN is formatted
    /// already, so recognising it can't be undone by the formatting.
    pub(crate) left: Option<Box<dyn Fn()>>,
}

/// The IBAN row with the Bank and BIC rows it fills in (see the module
/// documentation). Its owner adds the rows to a group, in this order.
pub(crate) struct IbanRows {
    app: glib::WeakRef<KontofuxApplication>,
    pub(crate) iban: adw::EntryRow,
    /// The bank from the bank directory; shown once known.
    pub(crate) bank: adw::ActionRow,
    pub(crate) bic: adw::EntryRow,
    /// The bank code last looked up, so each is looked up once.
    looked_up: RefCell<Option<String>>,
    /// The BIC the app filled in, while the BIC row still holds it.
    auto_bic: RefCell<Option<String>>,
    /// The IBAN the row holds, normalised, to tell a change from formatting.
    current: RefCell<String>,
    hooks: IbanHooks,
}

impl IbanRows {
    /// The rows, holding `iban` (shown formatted) and `bic`, telling
    /// `hooks`.
    pub(crate) fn new(app: &KontofuxApplication, iban: &str, bic: &str, hooks: IbanHooks) -> Rc<Self> {
        let rows = Rc::new(Self {
            app: app.downgrade(),
            iban: plain_text::entry_row(&gettext("IBAN")),
            bank: plain_text::action_row(&gettext("Bank"), ""),
            bic: plain_text::entry_row(&gettext("BIC (Optional)")),
            looked_up: RefCell::new(None),
            auto_bic: RefCell::new(None),
            current: RefCell::new(sepa::normalize_iban(iban)),
            hooks,
        });
        rows.iban.set_text(&sepa::format_iban(iban));
        rows.bic.set_text(bic);
        rows.bank.set_subtitle_selectable(true);
        rows.bank.set_visible(false);
        rows.bank.add_css_class("property");
        rows.iban.set_input_hints(gtk::InputHints::UPPERCASE_CHARS | gtk::InputHints::NO_SPELLCHECK);
        rows.bic.set_input_hints(gtk::InputHints::UPPERCASE_CHARS | gtk::InputHints::NO_SPELLCHECK);
        let weak = Rc::downgrade(&rows);
        rows.iban.connect_changed(move |_| {
            if let Some(rows) = weak.upgrade() {
                rows.iban_changed();
            }
        });
        let weak = Rc::downgrade(&rows);
        on_focus_leave(&rows.iban, move || {
            if let Some(rows) = weak.upgrade() {
                rows.iban_left();
                if let Some(left) = &rows.hooks.left {
                    left();
                }
            }
        });
        rows
    }

    /// The BIC the app filled in, while the BIC row still holds it.
    pub(crate) fn filled_bic(&self) -> Option<String> {
        self.auto_bic.borrow().clone()
    }

    /// Puts `bic` into the BIC row as filled in by the app: it goes when
    /// the IBAN changes. An empty one empties the row.
    pub(crate) fn fill_bic(&self, bic: &str) {
        self.bic.set_text(bic);
        self.auto_bic.replace(Some(bic.to_owned()).filter(|bic| !bic.is_empty()));
    }

    /// The IBAN row's text changed. If it is another IBAN (not only
    /// formatted), what was looked up or filled in for the old one no
    /// longer applies: a BIC the app filled in goes, leaving the row looks
    /// the bank up again, and the owner is told.
    fn iban_changed(&self) {
        let text = self.iban.text();
        if !is_other_iban(&self.current.borrow(), &text) {
            return;
        }
        self.current.replace(sepa::normalize_iban(&text));
        let auto = self.auto_bic.take();
        if is_auto_filled(&self.bic.text(), auto.as_deref()) {
            self.bic.set_text("");
        }
        self.bank.set_visible(false);
        self.looked_up.replace(None);
        if let Some(changed) = &self.hooks.changed {
            changed();
        }
    }

    /// Formats a valid IBAN (marks an invalid one) and looks up its bank
    /// (German IBANs only).
    pub(crate) fn iban_left(self: &Rc<Self>) {
        let text = self.iban.text();
        if text.trim().is_empty() {
            return;
        }
        let Ok(iban) = sepa::validate_iban(&text) else {
            mark_invalid(&self.iban, true);
            return;
        };
        let formatted = sepa::format_iban(&iban);
        if text != formatted {
            self.iban.set_text(&formatted);
        }
        self.look_up_bank(&iban);
    }

    fn look_up_bank(self: &Rc<Self>, iban: &str) {
        let Some(app) = self.app.upgrade() else { return };
        let Some(bank_code) = sepa::german_bank_code(iban) else {
            self.bank.set_visible(false);
            return;
        };
        if self.looked_up.borrow().as_deref() == Some(bank_code.as_str()) || app.bank_service().is_busy() {
            return;
        }
        self.looked_up.replace(Some(bank_code.clone()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            // A quick local query: a payment check started meanwhile waits
            // for it instead of failing as busy.
            let entry = crate::bank_service::lookup_bank(&app, "de", &bank_code).await.unwrap_or_else(|failure| {
                log::info!("Bank lookup failed: {failure}");
                None
            });
            let Some(rows) = weak.upgrade() else {
                return;
            };
            // The IBAN may have changed meanwhile.
            let current = sepa::german_bank_code(&rows.iban.text());
            match entry.filter(|_| current.as_deref() == Some(bank_code.as_str())) {
                Some(entry) => {
                    let bic = entry.bic.as_deref().and_then(|bic| sepa::validate_bic(bic).ok());
                    let name = entry.name.unwrap_or_default();
                    let subtitle = match &bic {
                        Some(bic) if !name.is_empty() => format!("{name} · {bic}"),
                        Some(bic) => bic.clone(),
                        None => name,
                    };
                    rows.bank.set_subtitle(&subtitle);
                    rows.bank.set_visible(!subtitle.is_empty());
                    if let Some(bic) = bic_to_fill(&rows.bic.text(), bic.as_deref()) {
                        rows.fill_bic(&bic);
                    }
                }
                None => rows.bank.set_visible(false),
            }
        });
    }

    /// Adds the rows to `group`, in their order.
    pub(crate) fn add_to(&self, group: &adw::PreferencesGroup) {
        group.add(&self.iban);
        group.add(&self.bank);
        group.add(&self.bic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_auto_filled_bic_goes_with_the_iban_but_a_typed_one_stays() {
        // Filled in for bank A, then the IBAN changed to bank B.
        assert!(is_auto_filled("BYLADEM1001", Some("BYLADEM1001")));
        assert!(is_auto_filled(" BYLADEM1001 ", Some("BYLADEM1001")));
        // The user typed their own, or edited the one filled in.
        assert!(!is_auto_filled("COBADEFFXXX", None));
        assert!(!is_auto_filled("COBADEFFXXX", Some("BYLADEM1001")));
        // The same for a name filled in for a recognised IBAN.
        assert!(is_auto_filled("Erika Mustermann", Some("Erika Mustermann")));
        assert!(!is_auto_filled("Erika Musterfrau", Some("Erika Mustermann")));
        // A lookup fills only an empty row.
        assert_eq!(bic_to_fill("", Some("BYLADEM1001")).as_deref(), Some("BYLADEM1001"));
        assert_eq!(bic_to_fill("  ", Some("BYLADEM1001")).as_deref(), Some("BYLADEM1001"));
        assert_eq!(bic_to_fill("COBADEFFXXX", Some("BYLADEM1001")), None);
        assert_eq!(bic_to_fill("", None), None);
    }

    #[test]
    fn formatting_the_iban_is_no_change() {
        const IBAN: &str = "DE02120300000000202051";
        for (previous, text, other) in [
            (IBAN, "DE02 1203 0000 0000 2020 51", false),
            (IBAN, "de02120300000000202051", false),
            (IBAN, " DE02 1203 0000 0000 2020 51 ", false),
            (IBAN, "DE02 1203 0000 0000 2020 5", true),
            (IBAN, "DE89370400440532013000", true),
            (IBAN, "", true),
            ("", "", false),
            ("", "D", true),
            ("DE0212", "de02 12", false),
        ] {
            assert_eq!(is_other_iban(previous, text), other, "{previous:?} → {text:?}");
        }
    }
}
