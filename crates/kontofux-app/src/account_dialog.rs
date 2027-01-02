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
// to choose, the days a credit card's bill is made up and debited on and
// what its next one is, and why a securities account's balance can't be typed once
// its holdings are valued; and what a completed dialog hands over
// (`AccountDraft`).

use kontofux_core::depot::account_type_change;
use kontofux_core::reports::{Analysis, CardBillPreview, EarlierBills};
use kontofux_core::{AccountType, CardPayment, Date, Money, Repayment, Settings};

use crate::i18n::{gettext, gettext_noop, ngettext, pgettext};
use crate::report_text::{day_text, money_text};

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
/// account to transfer to, the account a credit card is paid from.
pub fn has_reference(account_type: AccountType) -> bool {
    matches!(account_type, AccountType::Depot | AccountType::Savings | AccountType::CreditCard)
}

/// What the Reference Account row is called for an account of `account_type`.
pub fn reference_title(account_type: AccountType) -> String {
    match account_type {
        // Translators: the account a credit card's bill is debited from.
        AccountType::CreditCard => gettext("Paid From"),
        AccountType::Savings
        | AccountType::Depot
        | AccountType::Checking
        | AccountType::Cash
        | AccountType::Loan
        | AccountType::Investment => gettext("Reference Account"),
    }
}

/// What the Reference Account row says it is for an account of
/// `account_type` (see [`has_reference`]).
pub fn reference_subtitle(account_type: AccountType) -> String {
    match account_type {
        AccountType::Savings => gettext("Where transfers from this account go"),
        AccountType::CreditCard => gettext("The checking account its bill is debited from"),
        AccountType::Depot
        | AccountType::Checking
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
/// new one) of `account_type`: none, then every other account that isn't a
/// securities account; for a credit card the checking accounts and the one
/// `chosen` before.
pub fn reference_choices(
    candidates: &[ReferenceCandidate],
    own: Option<u64>,
    account_type: AccountType,
    chosen: Option<u64>,
) -> Vec<(Option<u64>, String)> {
    let fits = |candidate: &ReferenceCandidate| match account_type {
        AccountType::CreditCard => candidate.account_type == AccountType::Checking || Some(candidate.id) == chosen,
        AccountType::Savings
        | AccountType::Depot
        | AccountType::Checking
        | AccountType::Cash
        | AccountType::Loan
        | AccountType::Investment => true,
    };
    std::iter::once((None, gettext("None")))
        .chain(
            candidates
                .iter()
                .filter(|candidate| Some(candidate.id) != own && candidate.account_type != AccountType::Depot)
                .filter(|candidate| fits(candidate))
                .map(|candidate| (Some(candidate.id), candidate.label.clone())),
        )
        .collect()
}

/// The choices of the rows for a credit card's days: none, then the days of a
/// month, each at the index that is its number.
pub fn day_choices() -> Vec<String> {
    // Translators: no day of the month was chosen.
    std::iter::once(gettext("Not Set")).chain((1..=31).map(|index: u8| index.to_string())).collect()
}

/// How a credit card is paid with the days chosen at these indexes of
/// [`day_choices`]; `stored`: how it was until now. Without a statement day
/// nothing is known about its bills.
pub fn card_payment(statement_day: u32, debit_day: u32, stored: Option<CardPayment>) -> Option<CardPayment> {
    let day = |index: u32| u8::try_from(index).ok().filter(|day| (1..=31).contains(day));
    Some(CardPayment {
        statement_day: day(statement_day)?,
        debit_day: day(debit_day),
        repayment: stored.map_or(Repayment::InFull, |stored| stored.repayment),
    })
}

/// What the dialog says of a credit card's bills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NextDebit {
    /// The Next Debit row, and whether it names money that goes out.
    pub debit: Option<String>,
    pub negative: bool,
    /// What is missing or can't be.
    pub hint: Option<String>,
}

/// What is said of the credit card `card`, paid from `payer` as `payment`
/// says; nothing as long as a day isn't chosen, or the analysis doesn't know
/// yet what was saved (`is_saved`: the account is a credit card already).
pub fn next_debit(
    analysis: &Analysis,
    (card, is_saved): (u64, bool),
    payer: Option<u64>,
    payment: Option<CardPayment>,
    today: Date,
    settings: Settings,
) -> NextDebit {
    let Some(payment) = payment.filter(|payment| payment.debit_day.is_some()) else { return NextDebit::default() };
    let hint = |text: String| NextDebit { hint: Some(text), ..NextDebit::default() };
    let Some(payer) = payer else { return hint(gettext("Choose the account it is paid from.")) };
    let (next, earlier) = match analysis.card_bill_preview(card, payer, payment) {
        Ok(CardBillPreview::Bills { next, earlier }) => (next, earlier),
        Ok(CardBillPreview::NotKnown) if is_saved => return NextDebit::default(),
        // Its type was only changed in the dialog.
        Ok(CardBillPreview::NotKnown) => {
            return hint(gettext("The next debit is shown here once the account is saved as a credit card."));
        }
        Ok(CardBillPreview::Impossible) => {
            return hint(gettext(
                "Only a bill paid in full from a checking account in the card’s currency can be foreseen.",
            ));
        }
        Err(error) => {
            log::warn!("A credit card's next bill can't be told: {error}");
            return NextDebit::default();
        }
    };
    let debit = match next {
        // Translators: a credit card's next bill; {amount} e.g. "780,00 €",
        // {date} e.g. "2 Dec".
        Some((date, amount)) => gettext("About {amount} on {date}")
            .replace("{amount}", &money_text(settings, amount))
            .replace("{date}", &day_text(date, today)),
        None => gettext("No debit is expected."),
    };
    let hint = match earlier {
        EarlierBills::Found => None,
        EarlierBills::Unclear => Some(gettext(
            "Earlier bills may be for this card or another one. Set the days of your other cards, too.",
        )),
        // Translators: {category} is the category "Credit Card Statement".
        EarlierBills::Missing => Some(
            gettext("No earlier bill was found on this account. Give the last ones the category “{category}”, so that they aren’t counted twice.")
                .replace("{category}", &pgettext("category", "Credit Card Statement")),
        ),
    };
    NextDebit { debit: Some(debit), negative: next.is_some(), hint }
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
    /// How a credit card's bill is paid.
    pub card_payment: Option<CardPayment>,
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
    /// How its bill is paid, for a credit card.
    pub card_payment: Option<CardPayment>,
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
        let choices = |own, account_type, chosen| {
            let choices = reference_choices(&candidates, own, account_type, chosen);
            choices.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
        };
        let ids = |own| choices(own, AccountType::Savings, None);
        assert_eq!(ids(Some(3)), [None, Some(1), Some(4)]);
        assert_eq!(ids(None), [None, Some(1), Some(3), Some(4)]);
        assert_eq!(reference_choices(&candidates, None, AccountType::Depot, None)[1].1, "Account 1");
        // A credit card is paid from a checking account.
        assert_eq!(choices(Some(9), AccountType::CreditCard, None), [None, Some(1)]);
        assert_eq!(choices(Some(9), AccountType::CreditCard, Some(4)), [None, Some(1), Some(4)], "chosen before");
        let with_reference: Vec<AccountType> =
            ACCOUNT_TYPES.iter().map(|(t, _)| *t).filter(|t| has_reference(*t)).collect();
        assert_eq!(with_reference, [AccountType::Savings, AccountType::CreditCard, AccountType::Depot]);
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

    #[test]
    fn a_card_is_paid_as_the_days_chosen_say() {
        let choices = day_choices();
        assert_eq!(
            (choices.len(), choices[0].as_str(), choices[1].as_str(), choices[31].as_str()),
            (32, "Not Set", "1", "31")
        );
        let paid = |statement_day, debit_day, repayment| Some(CardPayment { statement_day, debit_day, repayment });
        assert_eq!(card_payment(21, 2, None), paid(21, Some(2), Repayment::InFull));
        assert_eq!(card_payment(21, 0, None), paid(21, None, Repayment::InFull));
        assert_eq!(card_payment(0, 2, None), None);
        assert_eq!(card_payment(32, 2, None), None);
        assert_eq!(card_payment(u32::MAX, 2, None), None);
        // What this dialog can't show stays.
        let fixed = Repayment::Fixed(Money::from_minor(5_000, kontofux_core::Currency::EUR));
        assert_eq!(card_payment(1, 32, paid(3, None, fixed)), paid(1, None, fixed));
    }

    #[test]
    fn the_next_debit_is_told() {
        use kontofux_core::{BookingStatus, Currency, Database, Transaction};
        let date = |month, day| Date::new(2026, month, day).unwrap();
        let eur = |minor| Money::from_minor(minor, Currency::EUR);
        let mut database = Database::empty();
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, eur(200_000));
        let savings = database.add_account("Bank", "Savings".into(), AccountType::Savings, eur(0));
        let card = database.add_account("Bank", "Visa".into(), AccountType::CreditCard, eur(-78_000));
        let mut add = |account_id, minor, booking_date| {
            let id = database.transactions.len() as u64 + 1;
            let status = BookingStatus::Booked;
            database.transactions.push(Transaction {
                id,
                account_id,
                counterparty: "Laden".into(),
                amount: eur(minor),
                booking_date,
                status,
                ..Transaction::default()
            });
        };
        add(giro, -100, date(7, 1));
        add(card, -78_000, date(11, 12));
        let today = date(11, 25);
        let text = |database: &Database, payer, payment| {
            let analysis = Analysis::build(database, today);
            let is_saved = database.account(card).unwrap().account_type == AccountType::CreditCard;
            next_debit(&analysis, (card, is_saved), payer, payment, today, Settings::default())
        };
        let days = card_payment(21, 2, None);
        let due = NextDebit { debit: Some("About 780,00 € on 2 Dec".into()), negative: true, hint: None };
        assert_eq!(text(&database, Some(giro), days), due);
        for payment in [None, card_payment(21, 0, None)] {
            assert_eq!(text(&database, Some(giro), payment), NextDebit::default(), "not chosen yet");
        }
        let hint = |text: &str| NextDebit { hint: Some(text.into()), ..NextDebit::default() };
        assert_eq!(text(&database, None, days), hint("Choose the account it is paid from."));
        let impossible = "Only a bill paid in full from a checking account in the card’s currency can be foreseen.";
        assert_eq!(text(&database, Some(savings), days), hint(impossible));
        let unsaved = "The next debit is shown here once the account is saved as a credit card.";
        assert_eq!(text(&database, Some(99), days), NextDebit::default(), "not in the analysis yet");
        let mut loan = database.clone();
        loan.set_account_type(card, AccountType::Loan).unwrap();
        assert_eq!(text(&loan, Some(giro), days), hint(unsaved), "its type was just changed");
        assert_eq!(text(&loan, Some(giro), None), NextDebit::default());

        // Bought for the bill of 2 November, which the account doesn't show.
        let mut unpaid = database.clone();
        for (account_id, day) in [(card, date(9, 1)), (card, date(10, 12))] {
            let mut bought = Transaction::clone(&unpaid.transactions[1]);
            (bought.id, bought.account_id, bought.booking_date) =
                (unpaid.transactions.len() as u64 + 1, account_id, day);
            unpaid.transactions.push(bought);
        }
        let missing = text(&unpaid, Some(giro), days);
        assert!(missing.debit.is_some() && missing.negative);
        let hint = missing.hint.unwrap();
        assert!(hint.starts_with("No earlier bill was found") && hint.contains("“Credit Card Statement”"), "{hint}");

        database.account_mut(card).unwrap().balance = eur(0);
        database.transactions.retain(|tx| tx.account_id != card);
        let nothing = NextDebit { debit: Some("No debit is expected.".into()), ..NextDebit::default() };
        assert_eq!(text(&database, Some(giro), days), nothing);
    }
}
