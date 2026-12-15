/* contacts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The address book: people and companies the user pays, or is paid by,
//! regularly. Each [`Contact`] is one SEPA payee: the exact name of the
//! account holder (Verification of Payee compares it with the bank's) and
//! one IBAN, with an optional BIC, a default purpose for new transfers and
//! a private note (a nickname or what it is for; never sent). A person with
//! two accounts has two contacts.
//!
//! The persisted list is changed only through the [`Database`] methods
//! here, which check every field and keep these invariants:
//! - every field is valid as [`Contact`] describes it;
//! - no two contacts have the same IBAN;
//! - a new or changed IBAN is none of the user's own accounts' that the
//!   payment form offers as theirs already
//!   ([`own_recipient_ibans`](crate::recipients::own_recipient_ibans));
//!   one that became theirs later is kept;
//! - ids are never handed out twice, so a removal that is undone brings
//!   back the same id;
//! - at most [`MAX_CONTACTS`] contacts.
//!
//! A change either applies completely or not at all, so an undo snapshot
//! taken before it restores the address book exactly.
//!
//! Names, IBANs, purposes and notes are third parties' personal data:
//! [`Contact`]'s and [`ContactInput`]'s `Debug` show none of them, and
//! [`ContactError`] carries nothing of a field but a refused character (for
//! the message naming it).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::database::allocate_id;
use crate::sepa::{
    normalize_iban, validate_bic, validate_iban, validate_name, validate_purpose, BicError, IbanError, TextError,
};
use crate::Database;

/// Most contacts the address book holds. The database is rewritten on
/// every save; a full address book adds about 150 KB.
pub const MAX_CONTACTS: usize = 1_000;
/// Longest note, in characters.
pub const MAX_NOTE_CHARS: usize = 100;

/// One entry of the address book. Part of the on-disk format: the fields
/// are encoded in this order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub id: u64,
    /// The account holder's name as sent: trimmed, 1 to
    /// [`sepa::MAX_NAME_LEN`](crate::sepa::MAX_NAME_LEN) characters of
    /// the German SEPA character set.
    pub name: String,
    /// A valid SEPA IBAN, normalised (upper case, no spaces).
    pub iban: String,
    /// A valid BIC, normalised.
    pub bic: Option<String>,
    /// The purpose proposed for a new transfer to this contact: a valid
    /// SEPA purpose, trimmed.
    pub purpose: Option<String>,
    /// The user's own note, never sent: trimmed, not empty, at most
    /// [`MAX_NOTE_CHARS`] characters, no control characters.
    pub note: Option<String>,
}

/// Names, IBANs, purposes and notes stay out of logs and panic messages.
impl fmt::Debug for Contact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Contact").field("id", &self.id).finish_non_exhaustive()
    }
}

/// A contact's fields as the user typed them: surrounding white space is
/// ignored, and an empty BIC, purpose or note means none.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct ContactInput<'a> {
    pub name: &'a str,
    pub iban: &'a str,
    pub bic: &'a str,
    pub purpose: &'a str,
    pub note: &'a str,
}

/// Shows none of the typed text.
impl fmt::Debug for ContactInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContactInput").finish_non_exhaustive()
    }
}

/// A field of a contact, for marking the row an error belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContactField {
    Name,
    Iban,
    Bic,
    Purpose,
    Note,
}

/// Why a note was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteError {
    TooLong {
        max: usize,
    },
    /// Holds a control character (such as a line break).
    ControlCharacter,
}

/// Why a change to the address book was refused. The fields are checked
/// in the order name, IBAN, BIC, purpose, note; the first problem is
/// reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactError {
    /// No contact has this id.
    UnknownContact,
    /// The address book holds [`MAX_CONTACTS`] contacts already.
    TooManyContacts,
    Name(TextError),
    Iban(IbanError),
    Bic(BicError),
    Purpose(TextError),
    Note(NoteError),
    /// The contact with id `existing` has this IBAN. (An id, not its name:
    /// errors carry no names; the UI looks the name up.)
    DuplicateIban {
        existing: u64,
    },
    /// One of the user's own accounts, in Kontofux or outside it, has this
    /// IBAN, and the payment form offers it as theirs already (see
    /// [`own_recipient_ibans`](crate::recipients::own_recipient_ibans)).
    OwnAccount,
}

impl ContactError {
    /// The field the problem is in; `None` for problems of the address
    /// book as a whole.
    pub fn field(self) -> Option<ContactField> {
        match self {
            ContactError::UnknownContact | ContactError::TooManyContacts => None,
            ContactError::Name(_) => Some(ContactField::Name),
            ContactError::Iban(_) | ContactError::DuplicateIban { .. } | ContactError::OwnAccount => {
                Some(ContactField::Iban)
            }
            ContactError::Bic(_) => Some(ContactField::Bic),
            ContactError::Purpose(_) => Some(ContactField::Purpose),
            ContactError::Note(_) => Some(ContactField::Note),
        }
    }
}

impl ContactInput<'_> {
    /// The contact with `id` these fields describe, each checked and
    /// normalised on its own (see [`ContactError`] for the order). What
    /// depends on the rest of the database is [`Database`]'s to check.
    fn checked(&self, id: u64) -> Result<Contact, ContactError> {
        let name = validate_name(self.name).map_err(ContactError::Name)?;
        let iban = validate_iban(self.iban).map_err(ContactError::Iban)?;
        let bic = optional(self.bic).map(validate_bic).transpose().map_err(ContactError::Bic)?;
        let purpose = optional(self.purpose).map(validate_purpose).transpose().map_err(ContactError::Purpose)?;
        let note = optional(self.note).map(checked_note).transpose().map_err(ContactError::Note)?;
        Ok(Contact { id, name, iban, bic, purpose, note })
    }
}

/// `text` trimmed, or `None` if that leaves nothing.
fn optional(text: &str) -> Option<&str> {
    Some(text.trim()).filter(|text| !text.is_empty())
}

/// A note (trimmed, not empty) after checking it.
fn checked_note(note: &str) -> Result<String, NoteError> {
    if note.chars().any(char::is_control) {
        return Err(NoteError::ControlCharacter);
    }
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(NoteError::TooLong { max: MAX_NOTE_CHARS });
    }
    Ok(note.to_string())
}

impl Database {
    /// The address book, in the order the contacts were added.
    pub fn contacts(&self) -> &[Contact] {
        &self.contacts
    }

    pub fn contact(&self, id: u64) -> Option<&Contact> {
        self.contacts.iter().find(|contact| contact.id == id)
    }

    /// The contact with `iban` (spaces and letter case ignored), if any:
    /// for naming the payee of a typed IBAN.
    pub fn contact_by_iban(&self, iban: &str) -> Option<&Contact> {
        let iban = normalize_iban(iban);
        if iban.is_empty() {
            return None;
        }
        self.contacts.iter().find(|contact| contact.iban == iban)
    }

    /// Adds a contact and returns its id.
    pub fn add_contact(&mut self, input: &ContactInput) -> Result<u64, ContactError> {
        if self.contacts.len() >= MAX_CONTACTS {
            return Err(ContactError::TooManyContacts);
        }
        let mut contact = input.checked(0)?;
        self.check_contact_iban(&contact.iban, None)?;
        contact.id = allocate_id(&mut self.next_ids.contact, self.contacts.iter().map(|contact| contact.id));
        let id = contact.id;
        self.contacts.push(contact);
        Ok(id)
    }

    /// Replaces the fields of the contact with `id`; it keeps its id and
    /// place.
    pub fn update_contact(&mut self, id: u64, input: &ContactInput) -> Result<(), ContactError> {
        let index = self.contacts.iter().position(|contact| contact.id == id).ok_or(ContactError::UnknownContact)?;
        let contact = input.checked(id)?;
        self.check_contact_iban(&contact.iban, Some(index))?;
        self.contacts[index] = contact;
        Ok(())
    }

    /// Removes the contact with `id` and returns it (for naming it in an
    /// undo notice); `None` if there is none. Its id is never handed out
    /// again.
    pub fn remove_contact(&mut self, id: u64) -> Option<Contact> {
        let index = self.contacts.iter().position(|contact| contact.id == id)?;
        Some(self.contacts.remove(index))
    }

    /// Whether the normalised `iban` may be the IBAN of a new contact
    /// (`changing`: `None`) or of the contact at index `changing`. An own
    /// account's IBAN is reported as such even if a contact has it too:
    /// that says more.
    fn check_contact_iban(&self, iban: &str, changing: Option<usize>) -> Result<(), ContactError> {
        // A contact whose IBAN became one of the user's own accounts later
        // stays editable without changing it.
        let unchanged = changing.is_some_and(|index| self.contacts[index].iban == iban);
        if !unchanged && crate::recipients::own_recipient_ibans(self).contains(iban) {
            return Err(ContactError::OwnAccount);
        }
        let mut others = self.contacts.iter().enumerate().filter(|&(index, _)| Some(index) != changing);
        match others.find(|(_, other)| other.iban == iban) {
            Some((_, other)) => Err(ContactError::DuplicateIban { existing: other.id }),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::OtherAccountKind;
    use crate::sepa::MAX_NAME_LEN;
    use crate::{AccountType, Currency, Money};

    /// Valid SEPA IBANs (checksums correct).
    const ERIKA: &str = "DE89370400440532013000";
    const LANDLORD: &str = "DE02120300000000202051";
    const AUSTRIAN: &str = "AT611904300234573201";
    const OWN: &str = "DE02500105170137075030";
    const OUTSIDE: &str = "DE12500105170648489890";

    fn input<'a>(name: &'a str, iban: &'a str) -> ContactInput<'a> {
        ContactInput { name, iban, ..ContactInput::default() }
    }

    fn full_input() -> ContactInput<'static> {
        ContactInput {
            name: "  Erika Mustermann ",
            iban: "de89 3704 0044 0532 0130 00",
            bic: " cobadeffxxx ",
            purpose: " Miete ",
            note: " Landlady ",
        }
    }

    #[test]
    fn a_contact_is_stored_trimmed_and_normalised() {
        let mut db = Database::default();

        let id = db.add_contact(&full_input()).unwrap();

        let contact = db.contact(id).unwrap();
        assert_eq!(contact.name, "Erika Mustermann");
        assert_eq!(contact.iban, ERIKA);
        assert_eq!(contact.bic.as_deref(), Some("COBADEFFXXX"));
        assert_eq!(contact.purpose.as_deref(), Some("Miete"));
        assert_eq!(contact.note.as_deref(), Some("Landlady"));
    }

    #[test]
    fn empty_optional_fields_are_none() {
        let mut db = Database::default();
        let blank = ContactInput { bic: " ", purpose: "\t", note: "", ..input("Erika", ERIKA) };

        let id = db.add_contact(&blank).unwrap();

        let contact = db.contact(id).unwrap();
        assert_eq!((&contact.bic, &contact.purpose, &contact.note), (&None, &None, &None));
    }

    #[test]
    fn every_field_is_checked_in_order() {
        let long_name = "x".repeat(MAX_NAME_LEN + 1);
        let long_note = "n".repeat(MAX_NOTE_CHARS + 1);
        let long_purpose = "p".repeat(crate::sepa::MAX_PURPOSE_LEN + 1);
        let cases: Vec<(&str, ContactInput, ContactError)> = vec![
            ("empty name", input(" ", ERIKA), ContactError::Name(TextError::Empty)),
            ("long name", input(&long_name, ERIKA), ContactError::Name(TextError::TooLong { max: MAX_NAME_LEN })),
            ("name charset", input("Erika <b>", ERIKA), ContactError::Name(TextError::InvalidCharacter('<'))),
            ("empty IBAN", input("Erika", ""), ContactError::Iban(IbanError::Empty)),
            ("IBAN typo", input("Erika", "DE89370400440532013001"), ContactError::Iban(IbanError::Checksum)),
            (
                "non-SEPA IBAN",
                input("Erika", "BR1500000000000010932840814P2"),
                ContactError::Iban(IbanError::NotSepaCountry),
            ),
            ("BIC", ContactInput { bic: "COBA", ..input("Erika", ERIKA) }, ContactError::Bic(BicError::Malformed)),
            (
                "purpose charset",
                ContactInput { purpose: "Miete @ Mai", ..input("Erika", ERIKA) },
                ContactError::Purpose(TextError::InvalidCharacter('@')),
            ),
            (
                "long purpose",
                ContactInput { purpose: &long_purpose, ..input("Erika", ERIKA) },
                ContactError::Purpose(TextError::TooLong { max: crate::sepa::MAX_PURPOSE_LEN }),
            ),
            (
                "long note",
                ContactInput { note: &long_note, ..input("Erika", ERIKA) },
                ContactError::Note(NoteError::TooLong { max: MAX_NOTE_CHARS }),
            ),
            (
                "note with a line break",
                ContactInput { note: "two\nlines", ..input("Erika", ERIKA) },
                ContactError::Note(NoteError::ControlCharacter),
            ),
            ("name before IBAN", input("", "nonsense"), ContactError::Name(TextError::Empty)),
        ];
        for (case, contact, expected) in cases {
            let mut db = Database::default();
            assert_eq!(db.add_contact(&contact), Err(expected), "{case}");
            assert!(db.contacts().is_empty(), "{case}: nothing stored");
            assert_eq!(db.next_ids.contact, 0, "{case}: no id used");
        }
    }

    #[test]
    fn a_note_may_use_any_printable_character_up_to_the_limit() {
        let mut db = Database::default();
        let note = "é".repeat(MAX_NOTE_CHARS - 1) + "@";

        let id = db.add_contact(&ContactInput { note: &note, ..input("Erika", ERIKA) }).unwrap();

        assert_eq!(db.contact(id).unwrap().note.as_deref(), Some(note.as_str()));
    }

    #[test]
    fn errors_name_the_field_to_mark() {
        let cases = [
            (ContactError::UnknownContact, None),
            (ContactError::TooManyContacts, None),
            (ContactError::Name(TextError::Empty), Some(ContactField::Name)),
            (ContactError::Iban(IbanError::Checksum), Some(ContactField::Iban)),
            (ContactError::DuplicateIban { existing: 1 }, Some(ContactField::Iban)),
            (ContactError::OwnAccount, Some(ContactField::Iban)),
            (ContactError::Bic(BicError::Malformed), Some(ContactField::Bic)),
            (ContactError::Purpose(TextError::Empty), Some(ContactField::Purpose)),
            (ContactError::Note(NoteError::ControlCharacter), Some(ContactField::Note)),
        ];
        for (error, field) in cases {
            assert_eq!(error.field(), field, "{error:?}");
        }
    }

    #[test]
    fn an_iban_is_in_the_address_book_once() {
        let mut db = Database::default();
        let erika = db.add_contact(&input("Erika", ERIKA)).unwrap();

        let spaced = "DE89 3704 0044 0532 0130 00";
        assert_eq!(db.add_contact(&input("Erika M", spaced)), Err(ContactError::DuplicateIban { existing: erika }));
        let landlord = db.add_contact(&input("Landlord", LANDLORD)).unwrap();
        assert_eq!(
            db.update_contact(landlord, &input("Landlord", ERIKA)),
            Err(ContactError::DuplicateIban { existing: erika })
        );
        assert_eq!(db.contact(landlord).unwrap().iban, LANDLORD, "unchanged");
    }

    #[test]
    fn own_accounts_are_refused() {
        let mut db = Database::default();
        let account = db.add_account("Group", "Checking".into(), AccountType::Checking, Money::zero(Currency::EUR));
        db.account_mut(account).unwrap().iban = Some(OWN.to_string());
        db.add_other_account("Building society", OUTSIDE, OtherAccountKind::Savings).unwrap();

        assert_eq!(db.add_contact(&input("Me", OWN)), Err(ContactError::OwnAccount));
        assert_eq!(db.add_contact(&input("Me", OUTSIDE)), Err(ContactError::OwnAccount));
        assert!(db.contacts().is_empty());
    }

    /// Own accounts the payment form doesn't offer (it can't send to them)
    /// can be contacts, so they can be chosen at all.
    #[test]
    fn own_accounts_that_cant_receive_a_transfer_may_be_contacts() {
        let mut db = Database::default();
        let dollars = db.add_account("Group", "Dollars".into(), AccountType::Checking, Money::zero(Currency::EUR));
        db.account_mut(dollars).unwrap().iban = Some(OWN.to_string());
        db.account_mut(dollars).unwrap().balance = Money::zero(Currency::new("USD").unwrap());
        let depot = db.add_account("Group", "Depot".into(), AccountType::Depot, Money::zero(Currency::EUR));
        db.account_mut(depot).unwrap().iban = Some(OUTSIDE.to_string());

        assert!(db.add_contact(&input("Dollar account", OWN)).is_ok());
        assert!(db.add_contact(&input("Depot", OUTSIDE)).is_ok());
    }

    #[test]
    fn a_contact_whose_iban_became_an_own_account_stays_editable() {
        let mut db = Database::default();
        let id = db.add_contact(&input("Partner", OUTSIDE)).unwrap();
        db.add_other_account("Joint account", OUTSIDE, OtherAccountKind::Everyday).unwrap();

        db.update_contact(id, &ContactInput { note: "Joint", ..input("Partner", OUTSIDE) }).unwrap();

        assert_eq!(db.contact(id).unwrap().note.as_deref(), Some("Joint"));
        let other = db.add_contact(&input("Other", ERIKA)).unwrap();
        assert_eq!(db.update_contact(other, &input("Other", OUTSIDE)), Err(ContactError::OwnAccount), "new IBAN");
    }

    #[test]
    fn updating_replaces_every_field_in_place() {
        let mut db = Database::default();
        let first = db.add_contact(&full_input()).unwrap();
        let second = db.add_contact(&input("Landlord", LANDLORD)).unwrap();

        db.update_contact(first, &input("Erika Musterfrau", AUSTRIAN)).unwrap();

        let ids: Vec<u64> = db.contacts().iter().map(|contact| contact.id).collect();
        assert_eq!(ids, [first, second], "same place");
        let contact = db.contact(first).unwrap();
        assert_eq!((contact.name.as_str(), contact.iban.as_str()), ("Erika Musterfrau", AUSTRIAN));
        assert_eq!((&contact.bic, &contact.purpose, &contact.note), (&None, &None, &None));
    }

    #[test]
    fn a_contact_may_keep_its_own_iban() {
        let mut db = Database::default();
        let id = db.add_contact(&input("Erika", ERIKA)).unwrap();

        db.update_contact(id, &input("Erika Mustermann", ERIKA)).unwrap();

        assert_eq!(db.contact(id).unwrap().name, "Erika Mustermann");
    }

    #[test]
    fn a_refused_update_changes_nothing() {
        let mut db = Database::default();
        let id = db.add_contact(&full_input()).unwrap();
        let before = db.clone();

        assert_eq!(
            db.update_contact(id, &ContactInput { note: "a\u{7}", ..full_input() }),
            Err(ContactError::Note(NoteError::ControlCharacter))
        );
        assert_eq!(db.update_contact(id + 1, &full_input()), Err(ContactError::UnknownContact));
        assert_eq!(db, before);
    }

    #[test]
    fn ids_are_never_handed_out_twice() {
        let mut db = Database::default();
        let first = db.add_contact(&input("Erika", ERIKA)).unwrap();
        let second = db.add_contact(&input("Landlord", LANDLORD)).unwrap();

        let removed = db.remove_contact(second).unwrap();
        let third = db.add_contact(&input("Austrian", AUSTRIAN)).unwrap();

        assert_eq!(removed.name, "Landlord");
        assert!(first < second && second < third, "{first} {second} {third}");
        assert_eq!(db.remove_contact(second), None, "already gone");
    }

    #[test]
    fn removing_and_restoring_a_snapshot_brings_back_the_same_contact() {
        let mut db = Database::default();
        let id = db.add_contact(&full_input()).unwrap();
        let snapshot = db.clone();

        db.remove_contact(id).unwrap();
        db = snapshot;

        assert_eq!(db.contact(id).unwrap().name, "Erika Mustermann");
        assert_eq!(db.next_ids.contact, id + 1);
    }

    #[test]
    fn the_address_book_is_capped() {
        let mut db = Database::default();
        // Distinct valid IBANs: German ones with computed check digits.
        let ibans: Vec<String> = (0..MAX_CONTACTS as u64).map(german_iban).collect();
        for iban in &ibans {
            db.add_contact(&ContactInput { name: "Payee", iban, ..ContactInput::default() }).unwrap();
        }

        assert_eq!(db.add_contact(&input("One more", ERIKA)), Err(ContactError::TooManyContacts));
        assert_eq!(db.contacts().len(), MAX_CONTACTS);
        db.update_contact(db.contacts()[0].id, &input("Still editable", ERIKA)).unwrap();
    }

    #[test]
    fn a_contact_is_found_by_its_iban_in_any_spelling() {
        let mut db = Database::default();
        let id = db.add_contact(&input("Erika", ERIKA)).unwrap();

        assert_eq!(db.contact_by_iban("de89 3704 0044 0532 0130 00").map(|contact| contact.id), Some(id));
        assert_eq!(db.contact_by_iban(LANDLORD), None);
        assert_eq!(db.contact_by_iban(" "), None);
    }

    #[test]
    fn debug_output_shows_no_personal_data() {
        let mut db = Database::default();
        let id = db.add_contact(&full_input()).unwrap();
        let contact = db.contact(id).unwrap();

        for shown in [format!("{contact:?}"), format!("{:?}", full_input()), format!("{db:?}")] {
            for secret in ["Erika", "DE89", "COBADEFF", "Miete", "Landlady"] {
                assert!(!shown.contains(secret), "{secret} in {shown}");
            }
        }
        assert!(format!("{contact:?}").contains(&format!("id: {id}")));
    }

    /// A valid German IBAN for account number `account`.
    fn german_iban(account: u64) -> String {
        let bban = format!("37040044{account:010}");
        let check = 98 - mod97(&format!("{bban}131400"));
        format!("DE{check:02}{bban}")
    }

    fn mod97(digits: &str) -> u64 {
        digits.bytes().fold(0, |rest, digit| (rest * 10 + u64::from(digit - b'0')) % 97)
    }
}
