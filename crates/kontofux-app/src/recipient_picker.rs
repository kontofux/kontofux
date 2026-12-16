/* recipient_picker.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the recipient picker shows and how a choice fills a payment form
// (the GNOME app's `recipient_picker` is the button and its list). The
// recipients come from `kontofux_core::recipients`, in sections ("Your
// Accounts", "Address Book"). Choosing one fills the form's rows
// (`fill_plan`); what the app fills in is remembered while the row still
// holds it: the next choice replaces it and another IBAN removes it, while
// whatever the user typed stays (`RowText`).

use kontofux_core::recipients::{RecipientChoice, RecipientSearch, RecipientSection, RecipientSource};
use kontofux_core::sepa;

use crate::i18n::gettext;
use crate::iban_rows::is_auto_filled;
use crate::iban_text::IbanText;

/// A row's texts. Plain text: names can come from bank data.
#[derive(Debug, PartialEq, Eq)]
pub struct RowTexts {
    pub title: String,
    pub subtitle: IbanText,
}

/// What a row shows for `choice`. Whose account it is is said in words,
/// not only by the icon.
pub fn row_texts(choice: &RecipientChoice) -> RowTexts {
    let subtitle = match choice.source {
        // Translators: the subtitle of one of the user's accounts in the
        // recipient picker; {iban} is its IBAN.
        RecipientSource::Account(_) => IbanText::fill(&gettext("Your account · {iban}"), "{iban}", &choice.iban),
        RecipientSource::OtherAccount(_) => {
            // Translators: the subtitle of one of the user's accounts that
            // isn't in Kontofux (e.g. at another bank); {iban} is its IBAN.
            IbanText::fill(&gettext("Your account outside Kontofux · {iban}"), "{iban}", &choice.iban)
        }
        RecipientSource::Contact(_) => crate::address_book::contact_subtitle(&choice.iban, choice.note.as_deref()),
    };
    RowTexts { title: choice.label.clone(), subtitle }
}

/// The heading of a section of the picker.
pub fn section_title(section: RecipientSection) -> String {
    match section {
        RecipientSection::YourAccounts => gettext("Your Accounts"),
        RecipientSection::AddressBook => gettext("Address Book"),
    }
}

/// What the picker says when it shows nothing.
pub fn empty_text(searching: bool) -> String {
    if searching {
        gettext("No matches")
    } else {
        gettext("No other account with an IBAN for transfers, and no contacts in your address book.")
    }
}

/// The first of `choices` (in the order shown) that `search` finds: what
/// Enter in the search picks. Matched against the text the entry holds
/// when Enter is pressed, not the list as last filtered (the entry tells
/// of changes with a delay).
pub fn first_match<'a>(choices: &'a [RecipientChoice], search: &RecipientSearch) -> Option<&'a RecipientChoice> {
    choices.iter().find(|choice| choice.matches(search))
}

/// `choices` grouped by section, in the order sections are shown; within
/// a section in the order given.
pub fn sections(mut choices: Vec<RecipientChoice>) -> Vec<Vec<RecipientChoice>> {
    // Stable: the order within a section stays.
    choices.sort_by_key(RecipientChoice::section);
    let mut sections: Vec<Vec<RecipientChoice>> = Vec::new();
    for choice in choices {
        match sections.last_mut() {
            Some(section) if section[0].section() == choice.section() => section.push(choice),
            _ => sections.push(vec![choice]),
        }
    }
    sections
}

/// The row to move the focus to after filling the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillFocus {
    /// The name couldn't be filled in: the user enters it.
    Name,
    Amount,
}

/// A row the app may fill in: its text, and what the app last filled in
/// (`None` if nothing since the user could have typed in it).
#[derive(Debug, Clone, Copy, Default)]
pub struct RowText<'a> {
    pub text: &'a str,
    pub filled: Option<&'a str>,
}

impl RowText<'_> {
    /// Whether the user typed what the row holds: it is neither empty nor
    /// what the app filled in.
    fn is_typed(&self) -> bool {
        !self.text.trim().is_empty() && !self.is_app_filled()
    }

    /// Whether the row still holds what the app filled in: it goes when
    /// the IBAN changes, and the next choice replaces it.
    pub fn is_app_filled(&self) -> bool {
        is_auto_filled(self.text, self.filled)
    }
}

/// What choosing a recipient puts into the form's rows.
#[derive(Debug, PartialEq, Eq)]
pub struct FillPlan {
    /// Replaces the name (empty if the holder isn't known).
    pub name: String,
    /// Replaces the IBAN (plain).
    pub iban: String,
    /// Replaces the BIC (empty if not known: a bank lookup may fill it).
    pub bic: String,
    /// The purpose row's new text, empty to remove what the app filled in
    /// before; `None`: leave the row as it is.
    pub purpose: Option<String>,
    pub focus: FillFocus,
}

/// How choosing `choice` fills a form whose purpose row is `purpose`, and
/// may be changed only with `purpose_editable` (a standing order's change
/// may not allow it). The recipient is replaced as a whole. The choice's
/// default purpose replaces an empty purpose or one the app filled in (a
/// choice without one removes the latter); a purpose the user typed stays.
/// Amount, reference and dates are never touched.
pub fn fill_plan(purpose: RowText<'_>, purpose_editable: bool, choice: &RecipientChoice) -> FillPlan {
    let name = choice.holder.clone().unwrap_or_default();
    let focus = if name.is_empty() { FillFocus::Name } else { FillFocus::Amount };
    let replaces_purpose = purpose_editable && !purpose.is_typed();
    let new_purpose = choice.purpose.clone().unwrap_or_default();
    // Nothing to do for an empty row that stays empty.
    let purpose =
        (replaces_purpose && !(purpose.text.trim().is_empty() && new_purpose.is_empty())).then_some(new_purpose);
    FillPlan {
        name,
        iban: sepa::normalize_iban(&choice.iban),
        bic: choice.bic.clone().unwrap_or_default(),
        purpose,
        focus,
    }
}

/// What recognising a typed IBAN fills in: the holder's name, and the BIC
/// if known.
#[derive(Debug, PartialEq, Eq)]
pub struct RecognizedFill {
    pub name: String,
    pub bic: Option<String>,
}

/// What to fill in after the user typed the IBAN of `known`, with the
/// name row `name` and the BIC row `bic`: only into rows the user didn't
/// type in, and only with a holder's name to fill in. A typed name never
/// leads to an IBAN.
pub fn recognized_fill(name: RowText<'_>, bic: RowText<'_>, known: Option<&RecipientChoice>) -> Option<RecognizedFill> {
    let known = known.filter(|_| !name.is_typed())?;
    let holder = known.holder.clone()?;
    let bic = known.bic.clone().filter(|_| !bic.is_typed());
    Some(RecognizedFill { name: holder, bic })
}

/// Whether the IBAN `text` is one of the sending account's `sender_ibans`
/// (normalised).
pub fn is_sender_iban(sender_ibans: &[String], text: &str) -> bool {
    let iban = sepa::normalize_iban(text);
    !iban.is_empty() && sender_ibans.contains(&iban)
}

/// The text naming the account behind the IBAN entered (`known`, or the
/// sender's own with `is_sender`); empty for any other IBAN.
pub fn recipient_description(known: Option<&RecipientChoice>, is_sender: bool) -> String {
    if is_sender {
        return same_account_text();
    }
    let Some(known) = known else {
        return String::new();
    };
    let text = match known.source {
        // Translators: below a transfer's recipient; {name} is the name of
        // one of the user's accounts.
        RecipientSource::Account(_) => gettext("Your account “{name}”"),
        // Translators: below a transfer's recipient; {name} is the name the
        // user gave one of their accounts that isn't in Kontofux.
        RecipientSource::OtherAccount(_) => gettext("Your account “{name}” outside Kontofux"),
        // Translators: below a transfer's recipient; {name} is the name of
        // a contact in the user's address book.
        RecipientSource::Contact(_) => gettext("In your address book: {name}"),
    };
    text.replace("{name}", &known.label)
}

/// Why a payment can't go to the account it is sent from.
pub(crate) fn same_account_text() -> String {
    gettext("This is the account the money leaves from.")
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE02120300000000202051";

    fn choice(source: RecipientSource, holder: Option<&str>) -> RecipientChoice {
        RecipientChoice {
            source,
            label: "Tagesgeld".into(),
            holder: holder.map(str::to_owned),
            iban: IBAN.into(),
            bic: Some("BYLADEM1001".into()),
            purpose: None,
            note: None,
        }
    }

    #[test]
    fn sections_keep_the_order_within_them() {
        let choices = vec![
            choice(RecipientSource::Contact(5), None),
            choice(RecipientSource::Account(2), None),
            choice(RecipientSource::OtherAccount(1), None),
            choice(RecipientSource::Contact(3), None),
            choice(RecipientSource::Account(1), None),
        ];
        let grouped = sections(choices);
        assert_eq!(grouped.len(), 2);
        let sources: Vec<RecipientSource> = grouped[0].iter().map(|choice| choice.source).collect();
        assert_eq!(
            sources,
            [RecipientSource::Account(2), RecipientSource::OtherAccount(1), RecipientSource::Account(1)]
        );
        let contacts: Vec<RecipientSource> = grouped[1].iter().map(|choice| choice.source).collect();
        assert_eq!(contacts, [RecipientSource::Contact(5), RecipientSource::Contact(3)]);
        assert!(sections(Vec::new()).is_empty());
    }

    #[test]
    fn choosing_replaces_the_recipient_and_leaves_the_payment_alone() {
        let account = choice(RecipientSource::Account(1), Some("Erika Mustermann"));
        let with_purpose = RecipientChoice { purpose: Some("Rent".into()), ..account.clone() };
        let without_bic = RecipientChoice { bic: None, ..account.clone() };
        let unnamed = choice(RecipientSource::OtherAccount(1), None);

        for (purpose_text, choice, expected) in [
            (
                "",
                &account,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02120300000000202051".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Amount,
                },
            ),
            (
                "",
                &with_purpose,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02120300000000202051".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: Some("Rent".into()),
                    focus: FillFocus::Amount,
                },
            ),
            (
                "Savings plan",
                &with_purpose,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02120300000000202051".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Amount,
                },
            ),
            (
                "",
                &without_bic,
                FillPlan {
                    name: "Erika Mustermann".into(),
                    iban: "DE02120300000000202051".into(),
                    bic: String::new(),
                    purpose: None,
                    focus: FillFocus::Amount,
                },
            ),
            (
                "Savings plan",
                &unnamed,
                FillPlan {
                    name: String::new(),
                    iban: "DE02120300000000202051".into(),
                    bic: "BYLADEM1001".into(),
                    purpose: None,
                    focus: FillFocus::Name,
                },
            ),
        ] {
            let purpose = RowText { text: purpose_text, filled: None };
            assert_eq!(fill_plan(purpose, true, choice), expected, "{purpose_text:?} {choice:?}");
        }
    }

    fn contact(id: u64, purpose: Option<&str>) -> RecipientChoice {
        RecipientChoice { purpose: purpose.map(str::to_owned), ..choice(RecipientSource::Contact(id), Some("Erika")) }
    }

    #[test]
    fn the_next_choice_replaces_the_purpose_the_app_filled_in() {
        const A: &str = "Kundennr. 4711 / Miete Whg. 3";
        let b = contact(2, Some("Mitgliedsbeitrag"));
        let without = contact(3, None);
        let filled_a = RowText { text: A, filled: Some(A) };

        for (name, purpose, editable, chosen, expected) in [
            ("A's purpose, then B: B's", filled_a, true, &b, Some("Mitgliedsbeitrag")),
            ("A's purpose, then one without: removed", filled_a, true, &without, Some("")),
            ("typed: stays", RowText { text: "Rechnung 12", filled: None }, true, &b, None),
            ("A's, edited by the user: stays", RowText { text: "Kundennr. 4712", filled: Some(A) }, true, &b, None),
            ("empty: B's", RowText::default(), true, &b, Some("Mitgliedsbeitrag")),
            ("empty and none to fill: untouched", RowText::default(), true, &without, None),
            ("can't be changed: untouched", RowText::default(), false, &b, None),
            ("can't be changed, A's: untouched", filled_a, false, &without, None),
        ] {
            let plan = fill_plan(purpose, editable, chosen);
            assert_eq!(plan.purpose.as_deref(), expected, "{name}");
        }
    }

    /// The name, BIC and purpose the app filled in go when the IBAN
    /// changes; what the user typed stays.
    #[test]
    fn another_iban_removes_exactly_what_the_app_filled_in() {
        for (row, goes) in [
            (RowText { text: "Erika Mustermann", filled: Some("Erika Mustermann") }, true),
            (RowText { text: " Erika Mustermann ", filled: Some("Erika Mustermann") }, true),
            (RowText { text: "Erika Musterfrau", filled: Some("Erika Mustermann") }, false),
            (RowText { text: "Max Mustermann", filled: None }, false),
            (RowText::default(), false),
        ] {
            assert_eq!(row.is_app_filled(), goes, "{row:?}");
            assert_eq!(row.is_typed(), !goes && !row.text.trim().is_empty(), "{row:?}");
        }
    }

    #[test]
    fn enter_picks_the_first_match_of_the_text_typed() {
        let named = |source: RecipientSource, label: &str, iban: &str| RecipientChoice {
            label: label.into(),
            iban: iban.into(),
            ..choice(source, None)
        };
        let shown = [
            named(RecipientSource::Account(1), "Giro", "DE89370400440532013000"),
            named(RecipientSource::Account(2), "Tagesgeld", IBAN),
            named(RecipientSource::Contact(3), "Lisa Schmidt", "DE53123456780000004300"),
            named(RecipientSource::Contact(4), "Lisa Weber", "DE26123456780000004301"),
        ];
        let picked = |text: &str| first_match(&shown, &RecipientSearch::new(text)).map(|choice| choice.source);

        for (text, expected) in [
            ("", Some(RecipientSource::Account(1))),
            ("lisa", Some(RecipientSource::Contact(3))),
            ("lisa w", Some(RecipientSource::Contact(4))),
            ("de26 1234 5678", Some(RecipientSource::Contact(4))),
            ("tages", Some(RecipientSource::Account(2))),
            ("nobody", None),
        ] {
            assert_eq!(picked(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_typed_known_iban_fills_only_empty_rows() {
        let known = choice(RecipientSource::Account(1), Some("Erika Mustermann"));
        let filled = |name: &str, bic: &str, known: Option<&RecipientChoice>| {
            recognized_fill(RowText { text: name, filled: None }, RowText { text: bic, filled: None }, known)
        };

        assert_eq!(
            filled("", "", Some(&known)),
            Some(RecognizedFill { name: "Erika Mustermann".into(), bic: Some("BYLADEM1001".into()) })
        );
        assert_eq!(
            filled(" ", "COBADEFFXXX", Some(&known)),
            Some(RecognizedFill { name: "Erika Mustermann".into(), bic: None }),
            "a typed BIC stays"
        );
        assert_eq!(filled("Max Mustermann", "", Some(&known)), None, "a typed name stays");
        assert_eq!(filled("", "", None), None, "unknown IBAN");
        assert_eq!(filled("", "", Some(&choice(RecipientSource::Account(1), None))), None, "no holder known");
        // What the app filled in for an earlier recipient is replaced.
        let earlier = RowText { text: "Max Mustermann", filled: Some("Max Mustermann") };
        let looked_up = RowText { text: "COBADEFFXXX", filled: Some("COBADEFFXXX") };
        assert_eq!(
            recognized_fill(earlier, looked_up, Some(&known)),
            Some(RecognizedFill { name: "Erika Mustermann".into(), bic: Some("BYLADEM1001".into()) })
        );
    }

    #[test]
    fn the_description_names_the_account_behind_the_iban() {
        let own = choice(RecipientSource::Account(1), None);
        let other = RecipientChoice { label: "Bausparen".into(), ..choice(RecipientSource::OtherAccount(1), None) };
        assert_eq!(recipient_description(Some(&own), false), "Your account “Tagesgeld”");
        assert_eq!(recipient_description(Some(&other), false), "Your account “Bausparen” outside Kontofux");
        let contact = RecipientChoice { label: "Erika Mustermann".into(), ..choice(RecipientSource::Contact(1), None) };
        assert_eq!(recipient_description(Some(&contact), false), "In your address book: Erika Mustermann");
        assert_eq!(recipient_description(None, false), "");
        assert_eq!(recipient_description(None, true), "This is the account the money leaves from.");
    }

    #[test]
    fn the_senders_iban_is_recognised_however_typed() {
        let sender = vec![IBAN.to_owned(), "AT611904300234573201".to_owned()];
        assert!(is_sender_iban(&sender, "de02 1203 0000 0000 2020 51"));
        assert!(is_sender_iban(&sender, "AT61 1904 3002 3457 3201"));
        assert!(!is_sender_iban(&sender, "DE89370400440532013000"));
        assert!(!is_sender_iban(&sender, ""));
        assert!(!is_sender_iban(&[], IBAN));
    }
}
