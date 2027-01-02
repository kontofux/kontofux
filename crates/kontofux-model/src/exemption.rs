/* exemption.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Exemption orders ("Freistellungsaufträge"): up to their amount a bank pays
//! investment income without withholding tax. They hold for all accounts of a
//! login at the bank, not for one.
//!
//! A bank lists an order once for each year it holds, and again where it
//! changed within a year: entries with one id are one order, and are changed
//! and deleted together ([`listed_times`]). An order names all
//! that the bank listed, not only the id: a short id (`1`, `2`) may be another
//! order's tomorrow.
//!
//! All of it is tax data: nothing here prints it in `Debug`. No legal limit is
//! checked, as it changes with the law; the bank refuses what doesn't fit.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::trusted::{is_plain, MAX_LISTED_LEN};
use crate::{Currency, Date, Money};

/// The marital status an exemption order is given for. The numbers are stored:
/// never change or reuse one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum MaritalStatus {
    Single = 1,
    /// Married or in a civil partnership, taxed together: the order is a joint
    /// one and needs the partner's agreement.
    MarriedJointly = 2,
    MarriedSeparately = 3,
    Divorced = 4,
    /// Permanently.
    Separated = 5,
    Widowed = 6,
}

impl MaritalStatus {
    pub const ALL: [MaritalStatus; 6] = [
        MaritalStatus::Single,
        MaritalStatus::MarriedJointly,
        MaritalStatus::MarriedSeparately,
        MaritalStatus::Divorced,
        MaritalStatus::Separated,
        MaritalStatus::Widowed,
    ];

    pub const fn number(self) -> u8 {
        self as u8
    }

    pub fn from_number(number: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|status| i64::from(status.number()) == number)
    }

    /// Whether the order is one of both partners.
    pub fn is_joint(self) -> bool {
        self == Self::MarriedJointly
    }
}

/// Where an entry of the list is held. Many banks answer for other
/// institutions of their group, too, e.g. for a fund company.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExemptionPlace {
    /// The login's bank: where a new order goes.
    LoginBank,
    /// Another institution, named by its bank code.
    OtherInstitution,
    /// The bank doesn't say at which one: no order on the entry could be sent
    /// to the right one.
    Unclear,
}

/// An entry of the bank's list.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedExemptionOrder {
    /// A certificate of the tax office ("NV-Bescheinigung"): all income is paid
    /// without tax. No order changes or deletes it.
    pub certificate: bool,
    /// The bank's id of the order.
    pub id: Option<String>,
    /// The name of the institution, where the bank answers for several.
    pub institution: Option<String>,
    /// The bank code of the institution, where the bank names it.
    pub bank_code: Option<String>,
    pub place: ExemptionPlace,
    pub valid_from: Date,
    /// `None`: until it is revoked.
    pub valid_to: Option<Date>,
    /// The amount a year.
    pub amount: Option<Money>,
    pub marital_status: Option<MaritalStatus>,
    /// What was used of the amount, and what is left of it, in the year.
    pub used: Option<Money>,
    pub remaining: Option<Money>,
    pub submitted: Option<Date>,
    /// The bank lists another entry of the same order that isn't in this list,
    /// as it can't be read: what the order says now may be there.
    pub has_unread_entry: bool,
}

/// An exemption order at the bank, as an order that changes or deletes it names
/// it: everything the bank is told of it, as it listed it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldExemptionOrder {
    pub id: String,
    /// The bank code of the institution that holds it; `None`: the login's bank.
    pub bank_code: Option<String>,
    pub valid_from: Date,
    pub valid_to: Option<Date>,
    pub amount: Money,
    /// Where the bank says it. For a deletion the bank is always told one: then
    /// it is the user's where the bank doesn't say it.
    pub marital_status: Option<MaritalStatus>,
    pub submitted: Option<Date>,
}

/// What the user declares with an exemption order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExemptionDetails {
    /// The amount a year, in euro. Zero is an amount, too.
    pub amount: Money,
    pub valid_from: Date,
    /// `None`: until it is revoked.
    pub valid_to: Option<Date>,
    pub marital_status: MaritalStatus,
    /// The partner agrees, as the user stated by turning on a switch; never
    /// concluded from anything else.
    pub partner_consent: bool,
}

/// An order on the exemption orders.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExemptionChange {
    Create(ExemptionDetails),
    /// The order the bank lists as `held` is to say `details`.
    Change {
        held: HeldExemptionOrder,
        details: ExemptionDetails,
    },
    Delete {
        held: HeldExemptionOrder,
        /// As [`ExemptionDetails::partner_consent`].
        partner_consent: bool,
    },
}

/// What is wrong with the details of a new or changed order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExemptionProblem {
    /// Negative, or not in euro.
    Amount,
    /// The last day is before the first.
    ValidTo,
    /// A joint order without the partner's agreement, or an agreement where
    /// there is no partner.
    PartnerConsent,
    /// A change that changes nothing.
    Unchanged,
}

/// Whether an order can name `amount`.
fn is_exemptable(amount: Money) -> bool {
    amount.currency() == Currency::EUR && !amount.is_negative()
}

impl ListedExemptionOrder {
    /// Whether its texts can be shown and compared.
    pub fn is_usable(&self) -> bool {
        [&self.id, &self.institution, &self.bank_code].into_iter().flatten().all(|text| is_plain(text, MAX_LISTED_LEN))
    }

    fn is_same_order(&self, other: &ListedExemptionOrder) -> bool {
        self.id.is_some() && self.id == other.id && self.bank_code == other.bank_code
    }

    /// The entry as an order names it; `None` for one no order can name: a
    /// certificate, one without id or amount, at an institution the bank
    /// doesn't say, or with entries the user can't see.
    pub fn held(&self) -> Option<HeldExemptionOrder> {
        if self.certificate || self.has_unread_entry || self.place == ExemptionPlace::Unclear {
            return None;
        }
        let held = HeldExemptionOrder {
            id: self.id.clone()?,
            bank_code: self.bank_code.clone(),
            valid_from: self.valid_from,
            valid_to: self.valid_to,
            amount: self.amount?,
            marital_status: self.marital_status,
            submitted: self.submitted,
        };
        held.is_usable().then_some(held)
    }

    /// Whether `list`, which the entry is in, has no later entry of the same
    /// order: the one that says what holds now.
    pub fn is_latest_in(&self, list: &[ListedExemptionOrder]) -> bool {
        let end = |entry: &ListedExemptionOrder| (entry.valid_from, entry.valid_to.is_none(), entry.valid_to);
        !list.iter().any(|other| self.is_same_order(other) && end(other) > end(self))
    }

    /// Whether the entry still says what an order calls `held`. Where the bank
    /// lists no marital status, the order may have the user's.
    pub fn is_still(&self, held: &HeldExemptionOrder) -> bool {
        let Some(mut now) = self.held() else { return false };
        now.marital_status = now.marital_status.or(held.marital_status);
        now == *held
    }

    /// Whether the entry says `details`. A bank may leave out the marital
    /// status.
    pub fn says(&self, details: &ExemptionDetails) -> bool {
        !self.certificate
            && self.amount == Some(details.amount)
            && (self.valid_from, self.valid_to) == (details.valid_from, details.valid_to)
            && self.marital_status.is_none_or(|status| status == details.marital_status)
    }
}

impl HeldExemptionOrder {
    /// Whether an order can name it.
    pub fn is_usable(&self) -> bool {
        is_plain(&self.id, MAX_LISTED_LEN)
            && self.bank_code.as_ref().is_none_or(|code| is_plain(code, MAX_LISTED_LEN))
            && is_exemptable(self.amount)
    }

    /// Whether `listed` is an entry of this order, for whatever period.
    fn is_order_of(&self, listed: &ListedExemptionOrder) -> bool {
        listed.id.as_ref() == Some(&self.id) && listed.bank_code == self.bank_code
    }

    /// Whether nobody can rule out that `listed` is this order, perhaps under
    /// another id.
    fn may_be(&self, listed: &ListedExemptionOrder) -> bool {
        let alike =
            (listed.amount, listed.valid_from, listed.valid_to) == (Some(self.amount), self.valid_from, self.valid_to);
        !listed.certificate && (alike || listed.id.as_ref().is_none_or(|id| *id == self.id))
    }

    fn says(&self, details: &ExemptionDetails) -> bool {
        (self.amount, self.valid_from, self.valid_to) == (details.amount, details.valid_from, details.valid_to)
            && self.marital_status == Some(details.marital_status)
    }
}

/// How many entries of `list` are the order `held`: they all go with it.
pub fn listed_times(list: &[ListedExemptionOrder], held: &HeldExemptionOrder) -> u32 {
    u32::try_from(list.iter().filter(|entry| held.is_order_of(entry)).count()).unwrap_or(u32::MAX)
}

impl ExemptionDetails {
    /// Checks the details of a new order, or of `changed`.
    ///
    /// # Errors
    ///
    /// The first problem.
    pub fn check(&self, changed: Option<&HeldExemptionOrder>) -> Result<(), ExemptionProblem> {
        let unless = |fits: bool, problem| if fits { Ok(()) } else { Err(problem) };
        unless(is_exemptable(self.amount), ExemptionProblem::Amount)?;
        unless(self.valid_to.is_none_or(|valid_to| valid_to >= self.valid_from), ExemptionProblem::ValidTo)?;
        unless(self.partner_consent == self.marital_status.is_joint(), ExemptionProblem::PartnerConsent)?;
        unless(changed.is_none_or(|held| !held.says(self)), ExemptionProblem::Unchanged)
    }
}

impl ExemptionChange {
    /// The order at the bank it changes or deletes.
    pub fn held(&self) -> Option<&HeldExemptionOrder> {
        match self {
            Self::Create(_) => None,
            Self::Change { held, .. } | Self::Delete { held, .. } => Some(held),
        }
    }

    /// What the new or changed order is to say.
    pub fn details(&self) -> Option<&ExemptionDetails> {
        match self {
            Self::Create(details) | Self::Change { details, .. } => Some(details),
            Self::Delete { .. } => None,
        }
    }

    /// The amount exempted from then on, or no longer.
    pub fn amount(&self) -> Money {
        match self {
            Self::Create(details) | Self::Change { details, .. } => details.amount,
            Self::Delete { held, .. } => held.amount,
        }
    }

    /// The marital status the bank is told (`None` only in a deletion that isn't
    /// valid), and whether the partner agrees.
    pub fn declared(&self) -> (Option<MaritalStatus>, bool) {
        match self {
            Self::Create(details) | Self::Change { details, .. } => {
                (Some(details.marital_status), details.partner_consent)
            }
            Self::Delete { held, partner_consent } => (held.marital_status, *partner_consent),
        }
    }

    /// Whether the order can be given as it is.
    pub fn is_valid(&self) -> bool {
        if !self.held().is_none_or(HeldExemptionOrder::is_usable) {
            return false;
        }
        match self {
            Self::Create(details) => details.check(None).is_ok(),
            Self::Change { held, details } => details.check(Some(held)).is_ok(),
            Self::Delete { held, partner_consent } => {
                held.marital_status.is_some_and(|status| *partner_consent == status.is_joint())
            }
        }
    }

    /// Whether `listed` is at the institution the order goes to.
    fn goes_to(&self, listed: &ListedExemptionOrder) -> bool {
        match self.held() {
            None => listed.place == ExemptionPlace::LoginBank,
            Some(held) => listed.place != ExemptionPlace::Unclear && listed.bank_code == held.bank_code,
        }
    }

    /// Whether `listed` is what a new or changed order is to say.
    pub fn is_shown_by(&self, listed: &ListedExemptionOrder) -> bool {
        self.details().is_some_and(|details| listed.says(details)) && self.goes_to(listed)
    }

    /// Whether nothing of `list`, which is the bank's complete list, may be what
    /// a new or changed order is to say: only then does an entry that says it
    /// later show that the order was carried out.
    pub fn is_new_to(&self, list: &[ListedExemptionOrder]) -> bool {
        self.details().is_some_and(|details| {
            !list
                .iter()
                .any(|entry| entry.says(details) && (self.goes_to(entry) || entry.place == ExemptionPlace::Unclear))
        })
    }

    /// Whether `list` has an entry other than those of the order it changes that
    /// says already what it is to say.
    pub fn is_listed_already(&self, list: &[ListedExemptionOrder]) -> bool {
        let own = |entry: &ListedExemptionOrder| self.held().is_some_and(|held| held.is_order_of(entry));
        list.iter().any(|entry| self.is_shown_by(entry) && !own(entry))
    }

    /// Whether the bank's complete `list` no longer has the order this one
    /// changes as it was, or the one it deletes at all.
    pub fn is_former_gone_from(&self, list: &[ListedExemptionOrder]) -> bool {
        match self {
            Self::Create(_) => true,
            Self::Change { held, .. } => !list.iter().any(|entry| entry.is_still(held)),
            Self::Delete { held, .. } => !list.iter().any(|entry| held.may_be(entry)),
        }
    }

    /// Whether the order makes the bank hold what `other` makes it hold. A new
    /// order and a changed one are taken for alike wherever the changed one is
    /// held.
    pub fn has_result_of(&self, other: &ExemptionChange) -> bool {
        match (self.details(), other.details()) {
            (Some(own_details), Some(other_details)) => {
                let places = self.held().zip(other.held());
                own_details == other_details && places.is_none_or(|(own, other)| own.bank_code == other.bank_code)
            }
            (None, None) => self
                .held()
                .zip(other.held())
                .is_some_and(|(own, other)| (&own.id, &own.bank_code) == (&other.id, &other.bank_code)),
            _ => false,
        }
    }
}

// `Debug` is printed in logs and panics: never the user's tax data.

impl fmt::Debug for ListedExemptionOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListedExemptionOrder").finish_non_exhaustive()
    }
}

impl fmt::Debug for HeldExemptionOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldExemptionOrder").finish_non_exhaustive()
    }
}

impl fmt::Debug for ExemptionDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExemptionDetails").finish_non_exhaustive()
    }
}

impl fmt::Debug for ExemptionChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Create(_) => "Create",
            Self::Change { .. } => "Change",
            Self::Delete { .. } => "Delete",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn euros(euros: i64) -> Money {
        Money::from_minor(euros * 100, Currency::EUR)
    }

    fn listed(year: i32) -> ListedExemptionOrder {
        ListedExemptionOrder {
            certificate: false,
            id: Some("1".into()),
            institution: None,
            bank_code: None,
            place: ExemptionPlace::LoginBank,
            valid_from: date(year, 1, 1),
            valid_to: None,
            amount: Some(euros(300)),
            marital_status: Some(MaritalStatus::Single),
            used: Some(euros(12)),
            remaining: None,
            submitted: None,
            has_unread_entry: false,
        }
    }

    fn held() -> HeldExemptionOrder {
        listed(2026).held().unwrap()
    }

    fn details() -> ExemptionDetails {
        ExemptionDetails {
            amount: euros(300),
            valid_from: date(2026, 1, 1),
            valid_to: None,
            marital_status: MaritalStatus::Single,
            partner_consent: false,
        }
    }

    #[test]
    fn the_numbers_of_the_marital_status_stay() {
        let numbers: Vec<u8> = MaritalStatus::ALL.iter().map(|status| status.number()).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 6]);
        for status in MaritalStatus::ALL {
            assert_eq!(MaritalStatus::from_number(status.number().into()), Some(status));
            assert_eq!(status.is_joint(), status == MaritalStatus::MarriedJointly);
        }
        assert_eq!((MaritalStatus::from_number(0), MaritalStatus::from_number(258)), (None, None));
    }

    #[test]
    fn only_what_the_bank_describes_enough_can_be_named() {
        let named = |change: fn(&mut ListedExemptionOrder)| {
            let mut entry = listed(2026);
            change(&mut entry);
            entry.held()
        };
        assert!(named(|_| {}).is_some());
        assert!(named(|entry| entry.marital_status = None).is_some());
        assert!(named(|entry| entry.amount = Some(euros(0))).is_some());
        for unnamed in [
            (|entry| entry.certificate = true) as fn(&mut ListedExemptionOrder),
            |entry| entry.place = ExemptionPlace::Unclear,
            |entry| entry.has_unread_entry = true,
            |entry| entry.id = None,
            |entry| entry.id = Some("1\n".into()),
            |entry| entry.amount = None,
            |entry| entry.amount = Some(euros(-1)),
            |entry| entry.amount = Some(Money::from_minor(1, Currency::new("USD").unwrap())),
        ] {
            assert_eq!(named(unnamed), None);
        }
    }

    /// One order listed for several years is one: all its entries are counted,
    /// and the latest says what holds.
    #[test]
    fn entries_with_one_id_are_one_order() {
        let elsewhere = ListedExemptionOrder { bank_code: Some("12030000".into()), ..listed(2027) };
        let without = ListedExemptionOrder { id: None, ..listed(2028) };
        let ended = ListedExemptionOrder { valid_to: Some(date(2027, 12, 31)), ..listed(2027) };
        let list = [listed(2026), ended.clone(), listed(2027), elsewhere.clone(), without.clone()];
        assert_eq!(listed_times(&list, &held()), 3);
        assert_eq!(listed_times(&list, &elsewhere.held().unwrap()), 1);
        let latest: Vec<bool> = list.iter().map(|entry| entry.is_latest_in(&list)).collect();
        assert_eq!(latest, [false, false, true, true, true]);
    }

    #[test]
    fn details_are_checked_without_a_legal_limit() {
        let check = |change: fn(&mut ExemptionDetails)| {
            let mut details = details();
            change(&mut details);
            details.check(None)
        };
        assert_eq!(check(|_| {}), Ok(()));
        assert_eq!(check(|details| details.amount = euros(0)), Ok(()));
        assert_eq!(check(|details| details.amount = euros(1_000_000)), Ok(()), "the bank decides");
        assert_eq!(check(|details| details.amount = euros(-1)), Err(ExemptionProblem::Amount));
        let dollars =
            |details: &mut ExemptionDetails| details.amount = Money::from_minor(1, Currency::new("USD").unwrap());
        assert_eq!(check(dollars), Err(ExemptionProblem::Amount));
        assert_eq!(check(|details| details.valid_to = Some(details.valid_from)), Ok(()));
        let before = |details: &mut ExemptionDetails| details.valid_to = Some(details.valid_from.add_days(-1));
        assert_eq!(check(before), Err(ExemptionProblem::ValidTo));
    }

    /// Neither a joint order without the switch nor the switch without a joint
    /// order.
    #[test]
    fn a_joint_order_needs_the_partners_agreement_and_no_other_has_one() {
        for status in MaritalStatus::ALL {
            for consent in [false, true] {
                let fits = consent == (status == MaritalStatus::MarriedJointly);
                let declared = ExemptionDetails { marital_status: status, partner_consent: consent, ..details() };
                assert_eq!(declared.check(None).is_ok(), fits, "{status:?} {consent}");
                let of_status = |marital_status| ExemptionChange::Delete {
                    held: HeldExemptionOrder { marital_status, ..held() },
                    partner_consent: consent,
                };
                assert_eq!(of_status(Some(status)).is_valid(), fits, "{status:?} {consent}");
                assert!(!of_status(None).is_valid(), "the bank must be told a status");
            }
        }
    }

    #[test]
    fn a_change_changes_something() {
        assert_eq!(details().check(Some(&held())), Err(ExemptionProblem::Unchanged));
        for change in [
            (|details| details.amount = euros(200)) as fn(&mut ExemptionDetails),
            |details| details.valid_from = date(2026, 2, 1),
            |details| details.valid_to = Some(date(2026, 12, 31)),
            |details| details.marital_status = MaritalStatus::Widowed,
        ] {
            let mut changed = details();
            change(&mut changed);
            assert_eq!(changed.check(Some(&held())), Ok(()));
            assert!(!listed(2026).says(&changed));
        }
        assert!(listed(2026).says(&details()));
        assert!(ListedExemptionOrder { marital_status: None, ..listed(2026) }.says(&details()));
        assert!(!ListedExemptionOrder { certificate: true, ..listed(2026) }.says(&details()));
        // Nobody knows what status the bank has.
        let unsaid = HeldExemptionOrder { marital_status: None, ..held() };
        assert_eq!(details().check(Some(&unsaid)), Ok(()));
    }

    /// Every field counts; a status the bank doesn't list is the user's.
    #[test]
    fn an_entry_is_still_the_one_the_user_saw() {
        assert!(listed(2026).is_still(&held()));
        let meanwhile = ListedExemptionOrder { used: Some(euros(99)), remaining: Some(euros(201)), ..listed(2026) };
        assert!(meanwhile.is_still(&held()), "income was paid meanwhile");
        let unsaid = ListedExemptionOrder { marital_status: None, ..listed(2026) };
        assert!(unsaid.is_still(&held()) && !listed(2026).is_still(&unsaid.held().unwrap()));
        for change in [
            (|entry| entry.id = Some("2".into())) as fn(&mut ListedExemptionOrder),
            |entry| entry.bank_code = Some("12030000".into()),
            |entry| entry.valid_from = date(2026, 1, 2),
            |entry| entry.valid_to = Some(date(2026, 12, 31)),
            |entry| entry.amount = Some(euros(301)),
            |entry| entry.marital_status = Some(MaritalStatus::Widowed),
            |entry| entry.submitted = Some(date(2025, 12, 1)),
            |entry| entry.certificate = true,
            |entry| entry.place = ExemptionPlace::Unclear,
        ] {
            let mut now = listed(2026);
            change(&mut now);
            assert!(!now.is_still(&held()));
        }
    }

    /// The same amount and period at another institution is another order.
    #[test]
    fn a_list_shows_an_order_only_where_it_was_given() {
        let own = listed(2026);
        let other = ListedExemptionOrder {
            bank_code: Some("70022200".into()),
            place: ExemptionPlace::OtherInstitution,
            ..listed(2026)
        };
        let unclear = ListedExemptionOrder { place: ExemptionPlace::Unclear, ..listed(2026) };
        let create = ExemptionChange::Create(details());
        let former = ListedExemptionOrder { amount: Some(euros(1)), ..other.clone() };
        let change = ExemptionChange::Change { held: former.held().unwrap(), details: details() };
        for (order, shown) in [(&create, [true, false, false]), (&change, [false, true, false])] {
            let entries = [&own, &other, &unclear];
            assert_eq!(entries.map(|entry| order.is_shown_by(entry)), shown);
            // One that may be it was there before.
            let new = entries.map(|entry| order.is_new_to(std::slice::from_ref(entry)));
            assert_eq!(new, [!shown[0], !shown[1], false]);
        }
        assert!(
            create.is_listed_already(std::slice::from_ref(&own))
                && !create.is_listed_already(std::slice::from_ref(&other))
        );
        // Another entry of the order being changed doesn't stand in its way.
        assert!(!change.is_listed_already(&[former.clone(), other.clone()]));
        let second = ListedExemptionOrder { id: Some("2".into()), ..other };
        assert!(change.is_listed_already(&[former, second]));
    }

    #[test]
    fn a_former_order_is_gone_only_if_nothing_may_be_it() {
        let change =
            ExemptionChange::Change { held: held(), details: ExemptionDetails { amount: euros(1), ..details() } };
        let delete = ExemptionChange::Delete { held: held(), partner_consent: false };
        let changed = ListedExemptionOrder { amount: Some(euros(1)), ..listed(2026) };
        let renumbered = ListedExemptionOrder { id: Some("7".into()), ..listed(2026) };
        let unnamed = ListedExemptionOrder { id: None, amount: Some(euros(5)), ..listed(2026) };
        let other = ListedExemptionOrder { id: Some("7".into()), amount: Some(euros(5)), ..listed(2026) };
        let certificate = ListedExemptionOrder { certificate: true, id: None, amount: None, ..listed(2026) };
        for (entry, change_gone, delete_gone) in [
            (listed(2026), false, false),
            (changed, true, false),
            (renumbered, true, false),
            (unnamed, true, false),
            (other, true, true),
            (certificate, true, true),
        ] {
            let list = [entry];
            assert_eq!(change.is_former_gone_from(&list), change_gone);
            assert_eq!(delete.is_former_gone_from(&list), delete_gone);
        }
        assert!(change.is_former_gone_from(&[]) && delete.is_former_gone_from(&[]));
    }

    #[test]
    fn orders_are_alike_by_what_they_leave_at_the_bank() {
        let delete = |held| ExemptionChange::Delete { held, partner_consent: false };
        let new = ExemptionDetails { amount: euros(100), ..details() };
        let create = ExemptionChange::Create(new.clone());
        let change = ExemptionChange::Change { held: held(), details: new };
        assert!(create.has_result_of(&change) && !create.has_result_of(&ExemptionChange::Create(details())));
        assert!(!create.has_result_of(&delete(held())) && !delete(held()).has_result_of(&create));
        assert!(delete(held()).has_result_of(&delete(HeldExemptionOrder { amount: euros(1), ..held() })));
        assert!(!delete(held()).has_result_of(&delete(HeldExemptionOrder { id: "2".into(), ..held() })));
        let elsewhere = HeldExemptionOrder { bank_code: Some("12030000".into()), ..held() };
        assert!(!delete(held()).has_result_of(&delete(elsewhere.clone())));
        let there =
            ExemptionChange::Change { held: elsewhere, details: ExemptionDetails { amount: euros(100), ..details() } };
        assert!(!there.has_result_of(&change) && there.has_result_of(&create) && create.has_result_of(&there));
    }

    #[test]
    fn debug_says_nothing_of_the_tax_data() {
        let change = ExemptionChange::Change { held: held(), details: details() };
        for shown in [format!("{change:?}"), format!("{:?}{:?}{:?}", listed(2026), held(), details())] {
            for private in ["300", "30000", "Single", "2026", "\"1\""] {
                assert!(!shown.contains(private), "{shown}");
            }
        }
    }
}
