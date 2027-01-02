/* window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the main window's account and transaction commands apply and say
// (the GNOME app's `window` runs them): what deleting an account takes
// with it, how a completed account or transaction dialog changes the
// stored data, the choices those dialogs offer, and why a change was
// refused.

use kontofux_core::MoneyError;

use crate::account_dialog::{AccountDraft, ReferenceCandidate};
use crate::i18n::{gettext, ngettext};
use crate::statement_export::Exported;
use crate::transaction_dialog::{AccountChoice, TransactionDraft};

/// The body of the "Delete Account?" question: what goes with the account,
/// and what became of its statements if they were `exported` just before.
pub fn account_deletion_text(
    name: &str,
    deletion: &kontofux_core::AccountDeletion,
    exported: Option<&Exported>,
) -> String {
    let question = deletion_text(name, deletion);
    // Some may have arrived while the others were exported.
    let not_asked_for = deletion.statements > exported.map_or(0, Exported::asked_for);
    let hint =
        not_asked_for.then(|| gettext("Your bank may not send the statements again. To keep them, export them first."));
    let exported = exported.map(Exported::text).filter(|text| !text.is_empty());
    [exported, Some(question), hint].into_iter().flatten().collect::<Vec<_>>().join("\n\n")
}

fn deletion_text(name: &str, deletion: &kontofux_core::AccountDeletion) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut parts = Vec::new();
    if deletion.transactions > 0 {
        parts.push(
            ngettext("{n} transaction", "{n} transactions", count(deletion.transactions))
                .replace("{n}", &deletion.transactions.to_string()),
        );
    }
    if deletion.statements > 0 {
        parts.push(
            ngettext("{n} bank statement", "{n} bank statements", count(deletion.statements))
                .replace("{n}", &deletion.statements.to_string()),
        );
    }
    if deletion.other_documents > 0 {
        parts.push(
            ngettext("{n} other stored document", "{n} other stored documents", count(deletion.other_documents))
                .replace("{n}", &deletion.other_documents.to_string()),
        );
    }
    if deletion.linked {
        parts.push(gettext("its link to the bank account"));
    }
    if deletion.payment_orders > 0 {
        parts.push(
            ngettext("{n} payment order", "{n} payment orders", count(deletion.payment_orders))
                .replace("{n}", &deletion.payment_orders.to_string()),
        );
    }
    if deletion.security_entries > 0 {
        parts.push(
            ngettext(
                "{n} purchase, sale, transfer or split of securities",
                "{n} purchases, sales, transfers and splits of securities",
                count(deletion.security_entries),
            )
            .replace("{n}", &deletion.security_entries.to_string()),
        );
    }
    if deletion.depot_snapshots > 0 {
        parts.push(
            ngettext(
                "{n} record of its holdings and prices",
                "{n} records of its holdings and prices",
                count(deletion.depot_snapshots),
            )
            .replace("{n}", &deletion.depot_snapshots.to_string()),
        );
    }
    if parts.is_empty() {
        return gettext("“{name}” will be deleted. You can undo this right afterwards.").replace("{name}", name);
    }
    let list: String = parts.iter().map(|part| format!("\n• {part}")).collect();
    // Translators: {list} is a bulleted list, one item per line, e.g.
    // "• 4213 transactions".
    gettext("“{name}” will be deleted together with:{list}\n\nYou can undo this right afterwards.")
        .replace("{name}", name)
        .replace("{list}", &list)
}

/// Copies every field on `draft` beyond name/type/group (which
/// `add_account`/`move_account_to_group` already handle) onto the account
/// with `id`; with `keeps_value` not its balances, which come from its
/// holdings then. Shared by both the create and edit flows: a freshly created
/// account starts with these all `None`/default, so overwriting them
/// unconditionally is correct in both cases.
pub fn apply_account_draft_extras(db: &mut kontofux_core::Database, id: u64, draft: &AccountDraft, keeps_value: bool) {
    let Some(account) = db.account_mut(id) else {
        return;
    };
    if !keeps_value {
        account.available_balance =
            draft.available_balance.filter(|_| account.account_type != kontofux_core::AccountType::Depot);
        if account.balance != draft.balance {
            account.replace_balance(draft.balance, draft.balance_date);
        }
        account.balance_date = draft.balance_date;
    }
    account.owner = draft.owner.clone();
    account.iban = draft.iban.clone();
    account.bic = draft.bic.clone();
    account.account_number = draft.account_number.clone();
    account.bank_code = draft.bank_code.clone();
    account.comment = draft.comment.clone();
}

/// Sets the reference account the dialog chose, for a type that has one.
pub fn apply_reference_account(db: &mut kontofux_core::Database, id: u64, draft: &AccountDraft) {
    if !crate::account_dialog::has_reference(draft.account_type) {
        return;
    }
    if let Err(error) = db.set_reference_account(id, draft.reference_account) {
        // The choices were valid when the dialog opened; one may have
        // changed since.
        log::warn!("The reference account was not set: {error}");
    }
}

/// Stores how the bill of a credit card is paid as the dialog says. Another
/// type has none: changing it took that away, and if it couldn't be changed the
/// card keeps what it had.
pub fn apply_card_payment(db: &mut kontofux_core::Database, id: u64, draft: &AccountDraft) {
    let credit_card = kontofux_core::AccountType::CreditCard;
    let is_card = db.account(id).is_some_and(|account| account.account_type == credit_card);
    if !is_card || draft.account_type != credit_card {
        return;
    }
    if let Err(error) = db.set_card_payment(id, draft.card_payment) {
        log::warn!("The credit card's days were not set: {error}");
    }
}

/// The accounts the account dialog offers as reference accounts.
pub fn reference_candidates(database: &kontofux_core::Database) -> Vec<ReferenceCandidate> {
    database
        .account_groups
        .iter()
        .flat_map(|group| {
            group.accounts.iter().map(|account| ReferenceCandidate {
                id: account.id,
                label: format!("{} ({})", account.name, group.name),
                account_type: account.account_type,
            })
        })
        .collect()
}

/// Why an account's type wasn't changed.
pub fn account_type_error_text(error: kontofux_core::depot::AccountTypeError) -> String {
    use kontofux_core::depot::AccountTypeError;
    match error {
        AccountTypeError::UnknownAccount => gettext("This account no longer exists."),
        AccountTypeError::HasTransactions => {
            gettext("The type wasn’t changed: only an account without transactions can become a securities account.")
        }
        AccountTypeError::HasEntries => {
            gettext("The type wasn’t changed: a securities account with entries keeps its type.")
        }
    }
}

/// Every account across every group — the account picker every
/// transaction dialog offers.
pub fn account_options(database: &kontofux_core::Database) -> Vec<AccountChoice> {
    database
        .account_groups
        .iter()
        .flat_map(|group| {
            group.accounts.iter().map(|account| AccountChoice {
                id: account.id,
                label: format!("{} ({})", account.name, group.name),
                currency: account.currency(),
            })
        })
        .collect()
}

/// Overwrites the fields a transaction dialog edits on `base` — a fresh
/// `Transaction::default()` for a new one, the stored transaction for an
/// edit, so fields the dialog doesn't show survive. `id`/`account_id` are
/// assigned by `Database::add_transaction`/`update_transaction`.
pub fn apply_transaction_draft(
    base: kontofux_core::Transaction,
    draft: &TransactionDraft,
) -> kontofux_core::Transaction {
    kontofux_core::Transaction {
        status: base.status.with_booked(draft.booked),
        counterparty: draft.counterparty.clone(),
        purpose: draft.purpose.clone(),
        amount: draft.amount,
        booking_date: draft.booking_date,
        value_date: draft.value_date,
        checkmark: draft.checkmark,
        category_id: draft.category_id,
        comment: draft.comment.clone(),
        ..base
    }
}

/// Why a change to the database was refused.
pub fn money_error_message(error: MoneyError) -> String {
    match error {
        MoneyError::Overflow => gettext("This amount is too large."),
        MoneyError::CurrencyMismatch { .. } => gettext("Amounts in different currencies can’t be combined."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statement_export::ExportFailure;
    use kontofux_core::{AccountDeletion, Money};

    fn draft_of(
        account_type: kontofux_core::AccountType,
        balance: Money,
        balance_date: Option<kontofux_core::Date>,
    ) -> AccountDraft {
        AccountDraft {
            name: "Visa".to_string(),
            account_type,
            group: "Bank".to_string(),
            balance,
            available_balance: None,
            owner: None,
            iban: None,
            bic: None,
            account_number: None,
            bank_code: None,
            comment: None,
            balance_date,
            reference_account: None,
            card_payment: None,
        }
    }

    /// A typed balance isn't the one the bank dated on a later day; a typed
    /// name or day alone leaves it the bank's.
    #[test]
    fn a_changed_balance_drops_the_later_day_the_bank_gave_the_old_one() {
        use kontofux_core::{extras::keys, extras::Moment, AccountType, BankExtras, Currency, Database};
        let day = |day| kontofux_core::Date::new(2026, 12, day).unwrap();
        let eur = |minor| Money::from_minor(minor, Currency::EUR);
        let after = |balance, balance_date, keeps_value| {
            let mut database = Database::empty();
            let id = database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(100));
            let account = database.account_mut(id).unwrap();
            account.balance_date = Some(day(26));
            account.extras =
                BankExtras::builder().put(keys::BALANCE_AT, Moment { date: day(28), time: None }).clone().build();
            let draft = draft_of(AccountType::Checking, eur(balance), balance_date);
            apply_account_draft_extras(&mut database, id, &draft, keeps_value);
            let account = database.account(id).unwrap();
            (account.balance, account.balance_date, account.extras.get(keys::BALANCE_AT).map(|at| at.date))
        };
        assert_eq!(after(200, Some(day(26)), false), (eur(200), Some(day(26)), None));
        assert_eq!(after(200, None, false), (eur(200), None, None));
        assert_eq!(after(200, Some(day(28)), false), (eur(200), Some(day(28)), Some(day(28))));
        assert_eq!(after(100, Some(day(26)), false), (eur(100), Some(day(26)), Some(day(28))));
        assert_eq!(after(100, Some(day(27)), false), (eur(100), Some(day(27)), Some(day(28))));
        assert_eq!(after(200, Some(day(27)), true), (eur(100), Some(day(26)), Some(day(28))), "its holdings' value");
    }

    #[test]
    fn only_a_credit_card_keeps_how_its_bill_is_paid() {
        use kontofux_core::{AccountType, CardPayment, Currency, Database, Repayment};
        let zero = Money::zero(Currency::EUR);
        let mut database = Database::empty();
        let giro = database.add_account("Bank", "Giro".to_string(), AccountType::Checking, zero);
        let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, zero);
        let payment = CardPayment { statement_day: 21, debit_day: Some(2), repayment: Repayment::InFull };
        let draft = |account_type, card_payment| AccountDraft {
            reference_account: Some(giro),
            card_payment,
            ..draft_of(account_type, zero, None)
        };
        let paid = draft(AccountType::CreditCard, Some(payment));
        apply_reference_account(&mut database, card, &paid);
        apply_card_payment(&mut database, card, &paid);
        assert_eq!(database.reference_account(card).map(|account| account.id), Some(giro));
        assert_eq!(database.account(card).unwrap().card_payment(), Some(payment));
        apply_card_payment(&mut database, card, &draft(AccountType::CreditCard, None));
        assert_eq!(database.account(card).unwrap().card_payment(), None);

        apply_card_payment(&mut database, card, &paid);
        // The change to another type was refused.
        apply_card_payment(&mut database, card, &draft(AccountType::Depot, None));
        assert_eq!(database.account(card).unwrap().card_payment(), Some(payment));
        database.set_account_type(card, AccountType::Checking).unwrap();
        apply_card_payment(&mut database, card, &draft(AccountType::Checking, None));
        database.set_account_type(card, AccountType::CreditCard).unwrap();
        assert_eq!(database.account(card).unwrap().card_payment(), None);
    }

    #[test]
    fn apply_transaction_draft_keeps_fields_the_dialog_does_not_edit() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(kontofux_core::extras::keys::ULTIMATE_PARTY, "Shop");
        let extras = extras.build();
        let existing = kontofux_core::Transaction {
            id: 7,
            extras: extras.clone(),
            mandate_reference: Some("MNDT".to_string()),
            provenance: kontofux_core::TransactionProvenance {
                bank_ref: Some("ASR-1".to_string()),
                ..Default::default()
            },
            ..kontofux_core::Transaction::default()
        };
        let draft = TransactionDraft {
            account_id: 1,
            booking_date: kontofux_core::Date::new(2026, 5, 1).unwrap(),
            value_date: None,
            counterparty: "New".to_string(),
            purpose: "Edited".to_string(),
            amount: Money::from_minor(-500, kontofux_core::Currency::EUR),
            category_id: None,
            comment: None,
            booked: true,
            checkmark: true,
        };

        let edited = apply_transaction_draft(existing, &draft);

        assert_eq!(edited.counterparty, "New");
        assert_eq!(edited.amount, draft.amount);
        assert_eq!(edited.mandate_reference.as_deref(), Some("MNDT"));
        assert_eq!(edited.extras, extras);
        assert_eq!(edited.provenance.bank_ref.as_deref(), Some("ASR-1"));
    }

    #[test]
    fn apply_transaction_draft_keeps_a_future_entry_future_until_it_is_booked() {
        let future = kontofux_core::Transaction {
            status: kontofux_core::BookingStatus::Future,
            ..kontofux_core::Transaction::default()
        };
        let draft = |booked| TransactionDraft {
            account_id: 1,
            booking_date: kontofux_core::Date::new(2026, 5, 1).unwrap(),
            value_date: None,
            counterparty: "Insurance".to_string(),
            purpose: String::new(),
            amount: Money::from_minor(-500, kontofux_core::Currency::EUR),
            category_id: None,
            comment: None,
            booked,
            checkmark: false,
        };

        assert_eq!(apply_transaction_draft(future.clone(), &draft(false)).status, kontofux_core::BookingStatus::Future);
        assert_eq!(apply_transaction_draft(future, &draft(true)).status, kontofux_core::BookingStatus::Booked);
    }

    #[test]
    fn deleting_an_account_names_what_goes_with_it() {
        let everything = AccountDeletion {
            transactions: 4213,
            statements: 36,
            other_documents: 1,
            linked: true,
            payment_orders: 1,
            security_entries: 1,
            depot_snapshots: 52,
        };

        let text = account_deletion_text("Giro", &everything, None);

        assert!(text.starts_with("“Giro” will be deleted together with:"), "{text}");
        for part in [
            "• 4213 transactions",
            "• 36 bank statements",
            "• 1 other stored document",
            "• its link to the bank account",
            "• 1 payment order",
            "• 1 purchase, sale, transfer or split of securities",
            "• 52 records of its holdings and prices",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert_eq!(
            account_deletion_text("Cash", &AccountDeletion::default(), None),
            "“Cash” will be deleted. You can undo this right afterwards."
        );
    }

    /// The question comes back after an export with what became of it.
    #[test]
    fn after_an_export_the_question_says_what_failed() {
        let deletion = AccountDeletion { statements: 36, ..AccountDeletion::default() };
        let hint = "To keep them, export them first.";
        assert!(account_deletion_text("Giro", &deletion, None).ends_with(hint));

        let mut exported = Exported { folder: "Auszüge".into(), written: 35, ..Exported::default() };
        exported.failed.push(("Statement 5/2026".into(), ExportFailure::Damaged));
        let text = account_deletion_text("Giro", &deletion, Some(&exported));

        assert!(text.starts_with("35 statements were exported to “Auszüge”."), "{text}");
        assert!(text.contains("• Statement 5/2026: its stored file is damaged\n\n“Giro” will be deleted"), "{text}");
        assert!(!text.contains(hint), "{text}");

        // A synchronization brought another one meanwhile.
        let deletion = AccountDeletion { statements: 37, ..deletion };
        assert!(account_deletion_text("Giro", &deletion, Some(&exported)).ends_with(hint));
        let stopped = Exported::nothing(crate::statement_export::ExportStop::Cancelled, 37);
        assert!(!account_deletion_text("Giro", &deletion, Some(&stopped)).contains(hint));
    }
}
