/* address_book.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the address book says (the GNOME app's `address_book` is the
// dialog and the contact editor): a contact's row, why a change was
// refused, what shows instead of an empty list, and a contact's fields as
// the editor shows them.

use kontofux_core::contacts::{Contact, ContactError, NoteError, MAX_CONTACTS};
use kontofux_core::PaymentProblem;

use crate::i18n::{gettext, ngettext};
use crate::iban_text::{IbanText, Piece};
use crate::payment_form::problem_text;

/// What a contact's row says under its name: the IBAN (plain, shown in
/// blocks) and the note, if any.
pub fn contact_subtitle(iban: &str, note: Option<&str>) -> IbanText {
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    let pieces = std::iter::once(Piece::Iban(iban.to_owned())).chain(note.map(|note| Piece::Text(note.to_owned())));
    IbanText::join(pieces, " · ")
}

/// Why a note was refused, in the user's words.
fn note_problem(error: NoteError) -> String {
    match error {
        NoteError::TooLong { max } => ngettext(
            "The note may have at most {max} character.",
            "The note may have at most {max} characters.",
            u32::try_from(max).unwrap_or(u32::MAX),
        )
        .replace("{max}", &max.to_string()),
        NoteError::ControlCharacter => gettext("The note must be a single line without invisible characters."),
    }
}

/// Why a change to the address book was refused, in the user's words.
/// `existing` is the name of the contact a [`ContactError::DuplicateIban`]
/// names, if it is still there.
pub fn contact_error_text(error: ContactError, existing: Option<&str>) -> String {
    match error {
        ContactError::UnknownContact => gettext("This contact is no longer in your address book."),
        ContactError::TooManyContacts => ngettext(
            "Your address book is full: it holds at most {max} contact.",
            "Your address book is full: it holds at most {max} contacts.",
            u32::try_from(MAX_CONTACTS).unwrap_or(u32::MAX),
        )
        .replace("{max}", &MAX_CONTACTS.to_string()),
        // The account holder's name and the purpose are checked as in a
        // transfer, which says the same.
        ContactError::Name(error) => problem_text(PaymentProblem::PayeeName(error)),
        ContactError::Iban(error) => problem_text(PaymentProblem::PayeeIban(error)),
        ContactError::Bic(error) => problem_text(PaymentProblem::PayeeBic(error)),
        ContactError::Purpose(error) => problem_text(PaymentProblem::Purpose(error)),
        ContactError::Note(error) => note_problem(error),
        ContactError::DuplicateIban { .. } => match existing {
            // Translators: {name} is a contact in the user's address book.
            Some(name) => gettext("“{name}” in your address book has this IBAN already.").replace("{name}", name),
            None => gettext("A contact in your address book has this IBAN already."),
        },
        ContactError::OwnAccount => {
            gettext("This IBAN is one of your own accounts: “Choose…” in a transfer offers it already.")
        }
    }
}

/// What the address book shows instead of its list, if anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListState {
    /// No contacts at all.
    Empty,
    /// None of them matches the search.
    NoMatches,
    List,
}

/// What to show for `total` contacts of which `shown` match the search.
pub fn list_state(total: u32, shown: u32) -> ListState {
    match (total, shown) {
        (0, _) => ListState::Empty,
        (_, 0) => ListState::NoMatches,
        _ => ListState::List,
    }
}

/// A contact's fields as the editor shows them; empty for none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactDraft {
    pub name: String,
    pub iban: String,
    pub bic: String,
    pub purpose: String,
    pub note: String,
}

impl ContactDraft {
    pub fn of(contact: &Contact) -> Self {
        ContactDraft {
            name: contact.name.clone(),
            iban: contact.iban.clone(),
            bic: contact.bic.clone().unwrap_or_default(),
            purpose: contact.purpose.clone().unwrap_or_default(),
            note: contact.note.clone().unwrap_or_default(),
        }
    }

    /// A new contact for a payee: as given (bank data is checked like
    /// typed text when it is saved, and shown to be corrected).
    pub fn payee(name: &str, iban: &str, bic: Option<&str>) -> Self {
        ContactDraft {
            name: name.trim().to_owned(),
            iban: iban.to_owned(),
            bic: bic.unwrap_or_default().trim().to_owned(),
            ..ContactDraft::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::sepa::{BicError, IbanError, TextError};

    use super::*;

    #[test]
    fn a_row_shows_the_iban_and_the_note() {
        let shown = contact_subtitle("DE53 1234 5678 0000 0043 00", Some("Nachbarin"));
        assert_eq!(shown.text, "DE53123456780000004300 · Nachbarin");
        assert_eq!(shown.iban, Some(0..22));
        assert_eq!(shown.spoken(), "DE53 1234 5678 0000 0043 00 · Nachbarin");
        assert_eq!(contact_subtitle("DE53123456780000004300", None), IbanText::detect("DE53123456780000004300"));
        assert_eq!(contact_subtitle("DE53123456780000004300", Some("  ")), IbanText::detect("DE53123456780000004300"));
    }

    #[test]
    fn every_refusal_has_its_own_message() {
        let errors = [
            ContactError::UnknownContact,
            ContactError::TooManyContacts,
            ContactError::Name(TextError::Empty),
            ContactError::Name(TextError::TooLong { max: 70 }),
            ContactError::Name(TextError::InvalidCharacter('€')),
            ContactError::Iban(IbanError::Checksum),
            ContactError::Iban(IbanError::Empty),
            ContactError::Bic(BicError::Malformed),
            ContactError::Purpose(TextError::TooLong { max: 140 }),
            ContactError::Note(NoteError::TooLong { max: 100 }),
            ContactError::Note(NoteError::ControlCharacter),
            ContactError::DuplicateIban { existing: 3 },
            ContactError::OwnAccount,
        ];
        let texts: Vec<String> = errors.iter().map(|error| contact_error_text(*error, None)).collect();
        for (error, text) in errors.iter().zip(&texts) {
            assert!(!text.is_empty(), "{error:?}");
        }
        let unique: std::collections::HashSet<&String> = texts.iter().collect();
        assert_eq!(unique.len(), texts.len(), "{texts:#?}");
        assert!(contact_error_text(ContactError::TooManyContacts, None).contains("1000"));
        assert!(contact_error_text(ContactError::Note(NoteError::TooLong { max: 100 }), None).contains("100"));
    }

    #[test]
    fn a_duplicate_iban_names_the_contact_that_has_it() {
        let error = ContactError::DuplicateIban { existing: 3 };
        assert_eq!(
            contact_error_text(error, Some("Erika Mustermann")),
            "“Erika Mustermann” in your address book has this IBAN already."
        );
        assert_eq!(contact_error_text(error, None), "A contact in your address book has this IBAN already.");
    }

    #[test]
    fn the_list_says_why_it_is_empty() {
        for (total, shown, expected) in
            [(0, 0, ListState::Empty), (3, 0, ListState::NoMatches), (3, 1, ListState::List), (3, 3, ListState::List)]
        {
            assert_eq!(list_state(total, shown), expected, "{total} {shown}");
        }
    }

    #[test]
    fn a_payee_is_proposed_as_given_and_a_contact_as_stored() {
        assert_eq!(
            ContactDraft::payee(" Hausverwaltung Schmidt ", "DE70500105170000000002", Some(" COBADEFFXXX")),
            ContactDraft {
                name: "Hausverwaltung Schmidt".into(),
                iban: "DE70500105170000000002".into(),
                bic: "COBADEFFXXX".into(),
                purpose: String::new(),
                note: String::new(),
            }
        );
        assert_eq!(ContactDraft::payee("Erika", "DE53", None).bic, "");
        let contact = Contact {
            id: 1,
            name: "Erika Mustermann".into(),
            iban: "DE53123456780000004300".into(),
            bic: None,
            purpose: Some("Miete".into()),
            note: Some("Nachbarin".into()),
        };
        let draft = ContactDraft::of(&contact);
        assert_eq!((draft.bic.as_str(), draft.purpose.as_str(), draft.note.as_str()), ("", "Miete", "Nachbarin"));
    }
}
