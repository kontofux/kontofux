/* account_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The rules of the account dialog (the GNOME app's `account_dialog` is
// the dialog): which types the Type row offers (a securities account's
// type rules, `kontofux_core::depot::account_type_change`), what a type
// change deletes, the group a new account goes to, the reference account
// to choose, and why a securities account's balance can't be typed once
// its holdings are valued; and what a completed dialog hands over
// (`AccountDraft`).

use kontofux_core::depot::account_type_change;
use kontofux_core::{AccountType, Date, Money};

use crate::i18n::{gettext, gettext_noop, ngettext};

/// The account types offered in the dialog's Type dropdown, paired with
/// their (untranslated) display labels; translated at the point of use,
/// see `setup`.
pub const ACCOUNT_TYPES: &[(kontofux_core::AccountType, &str)] = &[
    (kontofux_core::AccountType::Checking, gettext_noop("Checking")),
    (kontofux_core::AccountType::Savings, gettext_noop("Savings")),
    (kontofux_core::AccountType::CreditCard, gettext_noop("Credit Card")),
    (kontofux_core::AccountType::Cash, gettext_noop("Cash")),
    (kontofux_core::AccountType::Loan, gettext_noop("Loan")),
    (kontofux_core::AccountType::Investment, gettext_noop("Investment")),
    (kontofux_core::AccountType::Depot, gettext_noop("Securities Account")),
];

/// What the Type row offers an account: the types it may change to (see
/// `account_type_change`), whether it can change at all, and why not or
/// what it can't become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeChoices {
    pub types: Vec<AccountType>,
    pub sensitive: bool,
    pub subtitle: Option<String>,
}

/// The Type row of a new account (`current` `None`) or of one of type
/// `current` with or without transactions and securities entries.
pub fn type_choices(current: Option<AccountType>, has_transactions: bool, has_entries: bool) -> TypeChoices {
    let types: Vec<AccountType> = ACCOUNT_TYPES
        .iter()
        .map(|(account_type, _)| *account_type)
        .filter(|target| {
            current.is_none_or(|current| account_type_change(current, *target, has_transactions, has_entries).is_ok())
        })
        .collect();
    let subtitle = match current {
        Some(AccountType::Depot) if has_entries => Some(gettext("A securities account with entries keeps its type.")),
        Some(current) if current != AccountType::Depot && has_transactions => {
            Some(gettext("Only an account without transactions can become a securities account."))
        }
        _ => None,
    };
    TypeChoices { sensitive: types.len() > 1, types, subtitle }
}

/// What the user confirms before a securities account of `current` type
/// becomes one of `target` type: that its `snapshots` records of holdings
/// and prices are deleted with the change; `None` if nothing is lost.
pub fn type_change_warning(current: AccountType, target: AccountType, snapshots: usize) -> Option<String> {
    if current != AccountType::Depot || target == AccountType::Depot || snapshots == 0 {
        return None;
    }
    let n = u32::try_from(snapshots).unwrap_or(u32::MAX);
    Some(
        ngettext(
            "Its record of holdings and prices will be deleted.",
            "Its {n} records of holdings and prices will be deleted.",
            n,
        )
        .replace("{n}", &snapshots.to_string()),
    )
}

/// Where a new account goes unless the user picks a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupDefault {
    /// The Group row's first choice, as the dialog opens.
    First,
    /// The existing group at this index.
    Existing(u32),
    /// A new group of this name.
    New(String),
}

/// The group a new account of `account_type` goes to by default: a
/// securities account to the first of `names` (an "Investments" group,
/// translated first) that exists, else to a new group of the first name;
/// other types to the first group (also after the type was a securities
/// account for a moment).
pub fn default_group(account_type: AccountType, existing: &[String], names: &[&str]) -> GroupDefault {
    if account_type != AccountType::Depot {
        return GroupDefault::First;
    }
    let found = names.iter().find_map(|name| existing.iter().position(|group| group == name));
    match (found.and_then(|index| u32::try_from(index).ok()), names.first()) {
        (Some(index), _) => GroupDefault::Existing(index),
        (None, Some(name)) => GroupDefault::New(name.to_string()),
        (None, None) => GroupDefault::First,
    }
}

/// Whether an account of `account_type` has a reference account to
/// choose: a securities account's clearing account, a savings account's
/// account to transfer to.
pub fn has_reference(account_type: AccountType) -> bool {
    matches!(account_type, AccountType::Depot | AccountType::Savings)
}

/// What the Reference Account row says it is for an account of
/// `account_type` (see [`has_reference`]).
pub fn reference_subtitle(account_type: AccountType) -> String {
    match account_type {
        AccountType::Savings => gettext("Where transfers from this account go"),
        AccountType::Depot
        | AccountType::Checking
        | AccountType::CreditCard
        | AccountType::Cash
        | AccountType::Loan
        | AccountType::Investment => gettext("Where its money moves to and from"),
    }
}

/// An account that can be another's reference account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceCandidate {
    pub id: u64,
    /// "Giro (Bank)".
    pub label: String,
    pub account_type: AccountType,
}

/// The Reference Account row's choices for the account `own` (`None`: a
/// new one): none, then every other account that isn't a securities
/// account.
pub fn reference_choices(candidates: &[ReferenceCandidate], own: Option<u64>) -> Vec<(Option<u64>, String)> {
    std::iter::once((None, gettext("None")))
        .chain(
            candidates
                .iter()
                .filter(|candidate| Some(candidate.id) != own && candidate.account_type != AccountType::Depot)
                .map(|candidate| (Some(candidate.id), candidate.label.clone())),
        )
        .collect()
}

/// What the account edited holds, for the rules of its Type and Balance
/// rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccountFacts {
    pub has_transactions: bool,
    /// Entries, snapshots or dividends of a securities account.
    pub has_depot_data: bool,
    /// Entries of a securities account: it keeps its type then.
    pub has_entries: bool,
    /// A securities account whose holdings are valued: its balance is
    /// their value.
    pub has_valuation: bool,
    pub reference: Option<u64>,
}

/// Why the balance rows can't be edited, `None` if they can: a securities
/// account's value comes from its valued holdings.
pub fn balance_lock(account_type: AccountType, facts: AccountFacts) -> Option<String> {
    (account_type == AccountType::Depot && facts.has_valuation)
        .then(|| gettext("The value comes from the holdings and their prices."))
}

/// The user's input from a completed dialog, whether creating or editing.
pub struct AccountDraft {
    pub name: String,
    pub account_type: kontofux_core::AccountType,
    pub group: String,
    /// In the account's (possibly just changed) currency, like
    /// `available_balance`.
    pub balance: Money,
    pub available_balance: Option<Money>,
    pub owner: Option<String>,
    pub iban: Option<String>,
    pub bic: Option<String>,
    pub account_number: Option<String>,
    pub bank_code: Option<String>,
    pub comment: Option<String>,
    pub balance_date: Option<Date>,
    /// The chosen reference account, for a type that has one (see
    /// [`has_reference`]).
    pub reference_account: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_securities_account_goes_to_the_investments_group() {
        let groups = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let names = ["Geldanlagen", "Investments"];
        let cases = [
            (AccountType::Depot, groups(&["Bank", "Geldanlagen"]), GroupDefault::Existing(1)),
            (AccountType::Depot, groups(&["Investments", "Bank"]), GroupDefault::Existing(0)),
            (AccountType::Depot, groups(&["Investments", "Geldanlagen"]), GroupDefault::Existing(1)),
            (AccountType::Depot, groups(&["Bank"]), GroupDefault::New("Geldanlagen".into())),
            (AccountType::Depot, groups(&[]), GroupDefault::New("Geldanlagen".into())),
            // Another type (also after a securities account was chosen)
            // goes back to where the dialog started.
            (AccountType::Savings, groups(&["Bank", "Investments"]), GroupDefault::First),
            (AccountType::Checking, groups(&["Bank", "Geldanlagen"]), GroupDefault::First),
            (AccountType::Checking, groups(&[]), GroupDefault::First),
        ];
        for (account_type, existing, expected) in cases {
            assert_eq!(default_group(account_type, &existing, &names), expected, "{account_type:?} {existing:?}");
        }
    }

    #[test]
    fn every_account_type_is_offered_once() {
        let all = [
            AccountType::Checking,
            AccountType::Savings,
            AccountType::CreditCard,
            AccountType::Cash,
            AccountType::Loan,
            AccountType::Investment,
            AccountType::Depot,
        ];
        for account_type in all {
            // Exhaustive: a new type doesn't compile until it is listed here.
            match account_type {
                AccountType::Checking
                | AccountType::Savings
                | AccountType::CreditCard
                | AccountType::Cash
                | AccountType::Loan
                | AccountType::Investment
                | AccountType::Depot => {}
            }
            assert_eq!(ACCOUNT_TYPES.iter().filter(|(offered, _)| *offered == account_type).count(), 1);
        }
        assert_eq!(ACCOUNT_TYPES.len(), all.len());
    }

    #[test]
    fn an_account_can_become_a_securities_account_only_without_transactions() {
        use AccountType::{Checking, Depot};
        let all: Vec<AccountType> = ACCOUNT_TYPES.iter().map(|(t, _)| *t).collect();
        let without_depot: Vec<AccountType> = all.iter().copied().filter(|t| *t != Depot).collect();
        let cases = [
            (None, true, true, all.clone(), true, false),
            (Some(Checking), false, false, all.clone(), true, false),
            (Some(Checking), true, false, without_depot, true, true),
            (Some(Depot), false, false, all.clone(), true, false),
            (Some(Depot), false, true, vec![Depot], false, true),
        ];
        for (current, transactions, entries, types, sensitive, explained) in cases {
            let choices = type_choices(current, transactions, entries);
            assert_eq!(choices.types, types, "{current:?} {transactions} {entries}");
            assert_eq!(choices.sensitive, sensitive, "{current:?}");
            assert_eq!(choices.subtitle.is_some(), explained, "{current:?}");
        }
    }

    #[test]
    fn converting_a_securities_account_back_names_the_records_it_deletes() {
        use AccountType::{Checking, Depot, Savings};
        assert_eq!(type_change_warning(Depot, Depot, 3), None, "no change");
        assert_eq!(type_change_warning(Checking, Savings, 3), None, "no securities account");
        assert_eq!(type_change_warning(Depot, Checking, 0), None, "nothing to delete");
        assert_eq!(
            type_change_warning(Depot, Checking, 1).as_deref(),
            Some("Its record of holdings and prices will be deleted.")
        );
        assert_eq!(
            type_change_warning(Depot, Savings, 52).as_deref(),
            Some("Its 52 records of holdings and prices will be deleted.")
        );
    }

    #[test]
    fn a_reference_account_is_any_other_account_but_a_securities_account() {
        let candidate = |id, account_type| ReferenceCandidate { id, label: format!("Account {id}"), account_type };
        let candidates = [
            candidate(1, AccountType::Checking),
            candidate(2, AccountType::Depot),
            candidate(3, AccountType::Savings),
            candidate(4, AccountType::Cash),
        ];
        let ids = |own| reference_choices(&candidates, own).into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids(Some(3)), [None, Some(1), Some(4)]);
        assert_eq!(ids(None), [None, Some(1), Some(3), Some(4)]);
        assert_eq!(reference_choices(&candidates, None)[1].1, "Account 1");
        let with_reference: Vec<AccountType> =
            ACCOUNT_TYPES.iter().map(|(t, _)| *t).filter(|t| has_reference(*t)).collect();
        assert_eq!(with_reference, [AccountType::Savings, AccountType::Depot]);
    }

    #[test]
    fn the_reference_row_says_what_the_reference_is_for() {
        assert_eq!(reference_subtitle(AccountType::Savings), "Where transfers from this account go");
        assert_eq!(reference_subtitle(AccountType::Depot), "Where its money moves to and from");
    }

    #[test]
    fn a_valued_securities_account_s_balance_is_locked() {
        let valued = AccountFacts { has_valuation: true, ..AccountFacts::default() };
        assert!(balance_lock(AccountType::Depot, valued).is_some());
        assert_eq!(balance_lock(AccountType::Depot, AccountFacts::default()), None);
        assert_eq!(balance_lock(AccountType::Checking, valued), None);
    }
}
