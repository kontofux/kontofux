/* trusted.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The payees a login trusts ("PSD2-Whitelist"): its bank may execute payments
//! to them without asking for a TAN. The entries as the bank lists them, and
//! the orders that change the list.
//!
//! The list belongs to a login, not to an account. An entry is carried by all
//! it says, not only by its id: a short id (`1`, `2`) may be another entry's
//! tomorrow.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::sepa;

/// Longest name of an entry, in characters.
pub const MAX_ENTRY_NAME_LEN: usize = 70;
/// Longest text of a listed entry, in characters.
pub(crate) const MAX_LISTED_LEN: usize = 99;

/// An entry as the bank lists it. What the bank doesn't say, or not in a form
/// a payment can use, is `None`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPayee {
    /// The bank's id of it.
    pub id: String,
    /// The user's name for the entry.
    pub entry_name: Option<String>,
    /// The payee's name.
    pub name: Option<String>,
    /// Without spaces.
    pub iban: Option<String>,
    /// Only with an IBAN.
    pub bic: Option<String>,
}

/// What an entry is to say.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPayeeDetails {
    pub entry_name: String,
    pub name: String,
    /// Normalized (no spaces, upper case).
    pub iban: String,
    pub bic: Option<String>,
}

/// An order that changes the list of trusted payees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustedPayeeOrder {
    Add(TrustedPayeeDetails),
    /// The entry the bank lists as `entry` is to say `details`.
    Change {
        entry: TrustedPayee,
        details: TrustedPayeeDetails,
    },
    Remove(TrustedPayee),
}

/// What of an entry the bank lets a change touch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPayeeParts {
    pub entry_name: bool,
    pub name: bool,
    /// IBAN and BIC.
    pub account: bool,
}

/// What is wrong with the details of a new or changed entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustedPayeeProblem {
    EntryName,
    Name,
    Iban,
    Bic,
    /// A change that changes nothing.
    Unchanged,
}

/// Whether `text` can be kept, compared and sent as it is.
pub(crate) fn is_plain(text: &str, max_len: usize) -> bool {
    !text.is_empty() && text.trim() == text && text.chars().count() <= max_len && !text.contains(char::is_control)
}

/// The IBAN names the account; a BIC is left out or added by the bank, and by
/// Kontofux itself once it has looked it up. Either may write the one of a head
/// office with its branch code or without.
fn may_be_same_bic(own: &Option<String>, other: &Option<String>) -> bool {
    own.as_ref().zip(other.as_ref()).is_none_or(|(own, other)| head_office(own) == head_office(other))
}

/// A BIC of 8 characters is the one of the head office, whose branch is `XXX`.
fn head_office(bic: &str) -> &str {
    bic.strip_suffix("XXX").filter(|bank| bank.len() == 8).unwrap_or(bic)
}

impl TrustedPayee {
    /// Whether the entry can be named in an order as it is listed.
    pub fn is_usable(&self) -> bool {
        let texts = [&self.entry_name, &self.name, &self.iban, &self.bic];
        is_plain(&self.id, MAX_LISTED_LEN)
            && texts.into_iter().flatten().all(|text| is_plain(text, MAX_LISTED_LEN))
            && (self.iban.is_some() || self.bic.is_none())
    }

    /// Whether the entry says `details`. A bank may leave out the BIC, or add
    /// it.
    pub fn says(&self, details: &TrustedPayeeDetails) -> bool {
        self.entry_name.as_ref() == Some(&details.entry_name)
            && self.name.as_ref() == Some(&details.name)
            && self.iban.as_ref() == Some(&details.iban)
            && may_be_same_bic(&self.bic, &details.bic)
    }

    /// Which parts of the entry `details` change. Without a BIC they leave
    /// that to the bank.
    pub fn changed_to(&self, details: &TrustedPayeeDetails) -> TrustedPayeeParts {
        TrustedPayeeParts {
            entry_name: self.entry_name.as_ref() != Some(&details.entry_name),
            name: self.name.as_ref() != Some(&details.name),
            account: self.iban.as_ref() != Some(&details.iban) || (details.bic.is_some() && self.bic != details.bic),
        }
    }
}

impl TrustedPayeeParts {
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// Whether every part of `changed` is one of these.
    pub fn allow(self, changed: TrustedPayeeParts) -> bool {
        (self.entry_name || !changed.entry_name) && (self.name || !changed.name) && (self.account || !changed.account)
    }
}

impl TrustedPayeeDetails {
    /// Checks the details of a new entry, or of `changed`: the payee as for a
    /// transfer, except for what the entry says already.
    ///
    /// # Errors
    ///
    /// The first problem.
    pub fn check(&self, changed: Option<&TrustedPayee>) -> Result<(), TrustedPayeeProblem> {
        let listed = |own: &str, text: fn(&TrustedPayee) -> Option<&String>| {
            changed.and_then(text).is_some_and(|listed| listed == own)
        };
        let unless = |fits: bool, problem| if fits { Ok(()) } else { Err(problem) };
        unless(is_plain(&self.entry_name, MAX_ENTRY_NAME_LEN), TrustedPayeeProblem::EntryName)?;
        let name = listed(&self.name, |entry| entry.name.as_ref())
            || sepa::validate_name(&self.name).as_ref() == Ok(&self.name);
        unless(name, TrustedPayeeProblem::Name)?;
        let iban = listed(&self.iban, |entry| entry.iban.as_ref())
            || sepa::validate_iban(&self.iban).as_ref() == Ok(&self.iban);
        unless(iban, TrustedPayeeProblem::Iban)?;
        let bic = self
            .bic
            .as_ref()
            .is_none_or(|bic| listed(bic, |entry| entry.bic.as_ref()) || sepa::validate_bic(bic).as_ref() == Ok(bic));
        unless(bic, TrustedPayeeProblem::Bic)?;
        unless(changed.is_none_or(|entry| !entry.changed_to(self).is_empty()), TrustedPayeeProblem::Unchanged)
    }
}

impl TrustedPayeeOrder {
    /// The entry it changes or removes.
    pub fn entry(&self) -> Option<&TrustedPayee> {
        match self {
            Self::Add(_) => None,
            Self::Change { entry, .. } | Self::Remove(entry) => Some(entry),
        }
    }

    /// What the new or changed entry is to say.
    pub fn details(&self) -> Option<&TrustedPayeeDetails> {
        match self {
            Self::Add(details) | Self::Change { details, .. } => Some(details),
            Self::Remove(_) => None,
        }
    }

    /// Whether the order can be given as it is.
    pub fn is_valid(&self) -> bool {
        self.entry().is_none_or(TrustedPayee::is_usable)
            && self.details().is_none_or(|details| details.check(self.entry()).is_ok())
    }

    /// Whether the order makes the list say what `other` makes it say, whatever
    /// the bank's ids, and with a BIC or without. Two removals do if they are
    /// about the same account; without an IBAN, if the entries say the same.
    pub fn has_result_of(&self, other: &TrustedPayeeOrder) -> bool {
        match (self.details(), other.details()) {
            (Some(own), Some(other)) => {
                own.entry_name == other.entry_name
                    && own.name == other.name
                    && own.iban == other.iban
                    && may_be_same_bic(&own.bic, &other.bic)
            }
            (None, None) => {
                self.entry().zip(other.entry()).is_some_and(|(own, other)| match (&own.iban, &other.iban) {
                    (None, None) => own == other,
                    (own, other) => own == other,
                })
            }
            _ => false,
        }
    }
}

// `Debug` is printed in logs and panics: never whom the user trusts.

impl fmt::Debug for TrustedPayee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedPayee").finish_non_exhaustive()
    }
}

impl fmt::Debug for TrustedPayeeDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedPayeeDetails").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE02120300000000202051";
    const OTHER_IBAN: &str = "DE89370400440532013000";

    fn details() -> TrustedPayeeDetails {
        TrustedPayeeDetails { entry_name: "Miete".into(), name: "Max Vermieter".into(), iban: IBAN.into(), bic: None }
    }

    fn entry() -> TrustedPayee {
        let TrustedPayeeDetails { entry_name, name, iban, bic } = details();
        TrustedPayee { id: "1".into(), entry_name: Some(entry_name), name: Some(name), iban: Some(iban), bic }
    }

    #[test]
    fn a_new_entry_is_a_payee_a_transfer_could_go_to() {
        assert_eq!(details().check(None), Ok(()));
        let wrong = |change: fn(&mut TrustedPayeeDetails)| {
            let mut details = details();
            change(&mut details);
            details.check(None).unwrap_err()
        };
        assert_eq!(wrong(|details| details.entry_name = String::new()), TrustedPayeeProblem::EntryName);
        assert_eq!(wrong(|details| details.entry_name = "Miete ".into()), TrustedPayeeProblem::EntryName);
        assert_eq!(wrong(|details| details.entry_name = "a\nb".into()), TrustedPayeeProblem::EntryName);
        assert_eq!(wrong(|details| details.entry_name = "ä".repeat(71)), TrustedPayeeProblem::EntryName);
        assert_eq!(wrong(|details| details.name = "Max § Vermieter".into()), TrustedPayeeProblem::Name);
        assert_eq!(wrong(|details| details.iban = "DE02 1203 0000 0000 2020 51".into()), TrustedPayeeProblem::Iban);
        assert_eq!(wrong(|details| details.iban = "DE03120300000000202051".into()), TrustedPayeeProblem::Iban);
        assert_eq!(wrong(|details| details.bic = Some("BYLADEM".into())), TrustedPayeeProblem::Bic);
        let longest = TrustedPayeeDetails { entry_name: "ä".repeat(70), ..details() };
        assert_eq!(longest.check(None), Ok(()));
    }

    /// What the bank has already may stay, whatever a new payee may be.
    #[test]
    fn a_change_keeps_what_the_entry_says_and_changes_something() {
        let odd = TrustedPayee { name: Some("Max § Vermieter".into()), iban: Some("XX1".into()), ..entry() };
        let renamed = TrustedPayeeDetails { name: "Max § Vermieter".into(), iban: "XX1".into(), ..details() };
        assert_eq!(renamed.check(Some(&odd)), Err(TrustedPayeeProblem::Unchanged));
        let renamed = TrustedPayeeDetails { entry_name: "Wohnung".into(), ..renamed };
        assert_eq!(renamed.check(Some(&odd)), Ok(()));
        assert_eq!(renamed.check(Some(&entry())), Err(TrustedPayeeProblem::Name), "another entry's");

        assert_eq!(details().check(Some(&entry())), Err(TrustedPayeeProblem::Unchanged));
        let nameless = TrustedPayee { entry_name: None, ..entry() };
        assert_eq!(details().check(Some(&nameless)), Ok(()));
    }

    #[test]
    fn the_bank_lets_only_some_parts_change() {
        let changed = |change: fn(&mut TrustedPayeeDetails)| {
            let mut details = details();
            change(&mut details);
            entry().changed_to(&details)
        };
        let none = TrustedPayeeParts::default();
        assert_eq!(changed(|_| {}), none);
        let name = changed(|details| details.name = "Max".into());
        let entry_name = changed(|details| details.entry_name = "Max".into());
        let account = changed(|details| details.iban = OTHER_IBAN.into());
        assert_eq!(name, TrustedPayeeParts { name: true, ..none });
        assert_eq!(entry_name, TrustedPayeeParts { entry_name: true, ..none });
        assert_eq!(account, TrustedPayeeParts { account: true, ..none });
        assert_eq!(changed(|details| details.bic = Some("BYLADEM1001".into())), account);
        for (index, part) in [name, entry_name, account].into_iter().enumerate() {
            for (other_index, other) in [name, entry_name, account].into_iter().enumerate() {
                assert_eq!(part.allow(other), index == other_index);
            }
            assert!(part.allow(none) && !none.allow(part));
        }
    }

    #[test]
    fn an_entry_says_the_details_only_if_every_one_is_the_same() {
        assert!(entry().says(&details()));
        let bic = |bic: &str| Some(bic.to_owned());
        assert!(TrustedPayee { bic: bic("BYLADEM1001"), ..entry() }.says(&details()), "added by the bank");
        let with_bic = TrustedPayeeDetails { bic: bic("BYLADEM1001"), ..details() };
        assert!(entry().says(&with_bic));
        assert!(!TrustedPayee { bic: bic("COBADEFFXXX"), ..entry() }.says(&with_bic));
        for other in [
            TrustedPayee { entry_name: Some("miete".into()), ..entry() },
            TrustedPayee { entry_name: None, ..entry() },
            TrustedPayee { name: Some("Max".into()), ..entry() },
            TrustedPayee { iban: Some(OTHER_IBAN.into()), ..entry() },
            TrustedPayee { iban: None, ..entry() },
        ] {
            assert!(!other.says(&details()));
        }
    }

    #[test]
    fn an_entry_that_cant_be_named_exactly_is_not_usable() {
        assert!(entry().is_usable());
        let bare = TrustedPayee { entry_name: None, name: None, iban: None, ..entry() };
        assert!(bare.is_usable(), "the id is enough");
        for unusable in [
            TrustedPayee { id: String::new(), ..entry() },
            TrustedPayee { id: "1\u{7}".into(), ..entry() },
            TrustedPayee { id: "1".repeat(100), ..entry() },
            TrustedPayee { entry_name: Some(" Miete".into()), ..entry() },
            TrustedPayee { name: Some(String::new()), ..entry() },
            TrustedPayee { bic: Some("BYLADEM1001".into()), ..bare },
        ] {
            assert!(!unusable.is_usable());
            assert!(!TrustedPayeeOrder::Remove(unusable).is_valid());
        }
    }

    #[test]
    fn orders_are_alike_by_what_they_leave_at_the_bank() {
        let add = TrustedPayeeOrder::Add(details());
        let change =
            TrustedPayeeOrder::Change { entry: TrustedPayee { entry_name: None, ..entry() }, details: details() };
        let remove = TrustedPayeeOrder::Remove(entry());
        assert!(add.is_valid() && change.is_valid() && remove.is_valid());
        assert!(add.has_result_of(&change) && change.has_result_of(&add));
        assert!(!add.has_result_of(&remove) && !remove.has_result_of(&add));
        assert!(remove.has_result_of(&TrustedPayeeOrder::Remove(TrustedPayee { id: "2".into(), ..entry() })));
        for other in [
            TrustedPayeeDetails { iban: OTHER_IBAN.into(), ..details() },
            TrustedPayeeDetails { entry_name: "Wohnung".into(), ..details() },
            TrustedPayeeDetails { name: "Max".into(), ..details() },
        ] {
            assert!(!add.has_result_of(&TrustedPayeeOrder::Add(other)));
        }
    }

    /// The form adds the BIC once it is looked up: the same order with and
    /// without it must not be sent twice.
    #[test]
    fn a_bic_tells_two_orders_apart_only_if_both_have_one() {
        let add = |bic: Option<&str>| {
            TrustedPayeeOrder::Add(TrustedPayeeDetails { bic: bic.map(str::to_owned), ..details() })
        };
        let (none, one, other) = (add(None), add(Some("BYLADEM1001")), add(Some("COBADEFFXXX")));
        assert!(none.has_result_of(&one) && one.has_result_of(&none) && one.has_result_of(&one));
        assert!(!one.has_result_of(&other));
        // The head office's, with its branch code or without.
        let (short, branch) = (add(Some("COBADEFF")), add(Some("COBADEFF100")));
        assert!(short.has_result_of(&other) && other.has_result_of(&short));
        assert!(!branch.has_result_of(&short) && !branch.has_result_of(&other) && !short.has_result_of(&one));
        let listed = TrustedPayee { bic: Some("COBADEFF".into()), ..entry() };
        assert!(listed.says(&TrustedPayeeDetails { bic: Some("COBADEFFXXX".into()), ..details() }));
    }

    /// Entries a bank lists by their id alone aren't one and the same.
    #[test]
    fn removals_without_an_iban_are_alike_only_for_the_same_entry() {
        let bare = TrustedPayee { entry_name: None, name: None, iban: None, ..entry() };
        let remove = TrustedPayeeOrder::Remove(bare.clone());
        assert!(remove.has_result_of(&remove));
        for other in [
            TrustedPayee { id: "2".into(), ..bare.clone() },
            TrustedPayee { name: Some("Max".into()), ..bare.clone() },
            TrustedPayee { entry_name: Some("Miete".into()), ..bare },
            entry(),
        ] {
            assert!(!remove.has_result_of(&TrustedPayeeOrder::Remove(other)));
        }
    }

    #[test]
    fn debug_says_nothing_about_the_payee() {
        let shown = format!("{:?}", TrustedPayeeOrder::Change { entry: entry(), details: details() });
        for private in ["Miete", "Max", "DE02", "\"1\""] {
            assert!(!shown.contains(private), "{shown}");
        }
    }
}
