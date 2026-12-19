/* import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Statement file import, independent of the file's format: the banking
//! backend reads the file (camt, MT940, MT942) in the bank helper process,
//! never the app, and the app gets one [`ParsedStatement`] per account
//! statement in it. Here: finding the account a statement belongs to
//! ([`Database::match_import_account`]), previewing an import off the main
//! thread ([`Database::account_snapshot`]) and applying it
//! ([`Database::import_transactions`], [`statement`]), which shares the
//! sync's duplicate detection.

pub(crate) mod duplicates;
mod records;
mod removal;
mod statement;

use crate::bank_link::normalize_account_number;
use crate::sepa::normalize_iban;
use crate::{Account, AccountGroup, Database, Transactions};

pub use duplicates::{
    DuplicateConfidence, DuplicateDecision, DuplicateDecisions, PossibleDuplicate, POSSIBLE_DUPLICATE_DAYS,
};
pub use kontofux_model::MAX_IMPORT_FILE_LEN;
pub use records::{
    displayable_file_name, ImportBatch, ImportCounts, ProfileUsed, SavedImportProfile, MAX_IMPORT_BATCHES,
    MAX_IMPORT_FILE_NAME_LEN,
};
pub use removal::ImportRemoval;
pub use statement::{ImportOutcome, ImportPart, ImportRecord, ImportSummary, ParsedStatement};

/// Which existing account a statement belongs to — see
/// [`Database::match_import_account`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportAccountMatch {
    /// Exactly one account matches.
    Matched(u64),
    /// Several accounts match; the user must choose.
    Ambiguous(Vec<u64>),
    /// The statement identifies its account, but no account matches.
    NoMatch,
    /// The statement doesn't identify its account at all.
    NoIdentifier,
}

/// A German account as (bank code, normalised account number), from
/// explicit fields or derived from a German IBAN.
fn german_account(iban: Option<&str>, bank_code: Option<&str>, number: Option<&str>) -> Option<(String, String)> {
    let explicit = bank_code
        .map(|code| code.split_whitespace().collect::<String>())
        .filter(|code| !code.is_empty())
        .zip(number.map(normalize_account_number).filter(|n| !n.is_empty()));
    explicit.or_else(|| {
        let iban = normalize_iban(iban?);
        (iban.len() == 22 && iban.starts_with("DE") && iban.bytes().skip(2).all(|b| b.is_ascii_digit()))
            .then(|| (iban[4..12].to_owned(), normalize_account_number(&iban[12..])))
    })
}

fn non_empty(text: &Option<String>) -> Option<&str> {
    text.as_deref().map(str::trim).filter(|t| !t.is_empty())
}

/// Whether `account` is the account `statement` describes: equal IBANs —
/// or, where one side has no IBAN, the same bank code and account number
/// (a German IBAN counts as both). Different IBANs never match.
fn describes(statement: &ParsedStatement, account: &Account) -> bool {
    let statement_iban = non_empty(&statement.iban);
    let account_iban = non_empty(&account.iban);
    if let (Some(a), Some(b)) = (statement_iban, account_iban) {
        return normalize_iban(a) == normalize_iban(b);
    }
    let statement_account =
        german_account(statement_iban, non_empty(&statement.bank_code), non_empty(&statement.account_number));
    let account_account =
        german_account(account_iban, non_empty(&account.bank_code), non_empty(&account.account_number));
    statement_account.is_some() && statement_account == account_account
}

impl Database {
    /// Which existing account `statement` belongs to, by IBAN, else bank
    /// code + account number (zero padding ignored). Only *reports* the
    /// result: an ambiguous or missing match is the user's decision, never
    /// guessed. An account kept twice (a separate copy, see
    /// [`Database::twins_of`]) matches with its twins, so it is ambiguous
    /// even where only one of them names the account.
    pub fn match_import_account(&self, statement: &ParsedStatement) -> ImportAccountMatch {
        let identified = non_empty(&statement.iban).is_some()
            || (non_empty(&statement.bank_code).is_some() && non_empty(&statement.account_number).is_some());
        if !identified {
            return ImportAccountMatch::NoIdentifier;
        }
        let mut matching: Vec<u64> = self
            .accounts()
            .filter(|account| describes(statement, account))
            .flat_map(|account| self.twins_of(account.id))
            .collect();
        matching.sort_unstable();
        matching.dedup();
        match matching.as_slice() {
            [] => ImportAccountMatch::NoMatch,
            [id] => ImportAccountMatch::Matched(*id),
            _ => ImportAccountMatch::Ambiguous(matching),
        }
    }

    /// A copy holding only `account_id`, the transactions an import into it
    /// looks at and their attachments: enough for
    /// [`Database::import_transactions`] to compute what an import would do
    /// (a preview), on another thread, without copying the whole database.
    /// `None` for an unknown account.
    ///
    /// The transactions are those of the account and those its data
    /// brought in that the user moved to another account since: the merge
    /// recognises a booking by the account whose data brought it in
    /// (`origin_account_id`), so the preview must see them too.
    pub fn account_snapshot(&self, account_id: u64) -> Option<Database> {
        let account = self.account(account_id)?.clone();
        let transactions: Transactions = self
            .transactions
            .iter_shared()
            .filter(|tx| tx.account_id == account_id || tx.provenance.origin_account_id == Some(account_id))
            .cloned()
            .collect();
        let ids: std::collections::HashSet<u64> = transactions.iter().map(|tx| tx.id).collect();
        let attachments =
            self.attachments.iter().filter(|a| a.transaction_id.is_some_and(|id| ids.contains(&id))).cloned().collect();
        Some(Database {
            account_groups: vec![AccountGroup {
                id: 1,
                name: String::new(),
                accounts: vec![account],
                show_total: false,
            }],
            transactions,
            attachments,
            dismissed_bookings: self
                .dismissed_bookings
                .iter()
                .filter(|d| d.account_id == account_id)
                .cloned()
                .collect(),
            // So that the preview also counts the orders an import
            // reconciles.
            payment_orders: self.payment_orders_of(account_id),
            next_ids: self.next_ids,
            ..Database::default()
        })
    }
}

#[cfg(test)]
mod file_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountType, Currency, Date, Money, Transaction};

    /// The day imports in these tests happen.
    const IMPORT_DAY: Date = Date::new(2026, 11, 16).unwrap();

    fn database(accounts: &[(Option<&str>, Option<&str>, Option<&str>)]) -> Database {
        let mut db = Database::default();
        for (iban, bank_code, number) in accounts {
            let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
            let account = db.account_mut(id).unwrap();
            account.iban = iban.map(Into::into);
            account.bank_code = bank_code.map(Into::into);
            account.account_number = number.map(Into::into);
        }
        db
    }

    fn statement(iban: Option<&str>, bank_code: Option<&str>, number: Option<&str>) -> ParsedStatement {
        ParsedStatement {
            iban: iban.map(Into::into),
            bank_code: bank_code.map(Into::into),
            account_number: number.map(Into::into),
            ..ParsedStatement::default()
        }
    }

    const IBAN: &str = "DE02120300000000202051";

    #[test]
    fn accounts_match_by_iban_ignoring_spacing_and_case() {
        let db = database(&[
            (Some("de02 1203 0000 0000 2020 51"), None, None),
            (Some("DE89370400440532013000"), None, None),
        ]);
        assert_eq!(db.match_import_account(&statement(Some(IBAN), None, None)), ImportAccountMatch::Matched(1));
    }

    #[test]
    fn an_account_kept_twice_is_ambiguous_also_where_only_one_names_it() {
        // Giro, its separate copy (without the IBAN), another account.
        let mut db =
            database(&[(Some(IBAN), None, None), (None, None, None), (Some("DE89370400440532013000"), None, None)]);
        db.set_same_as(2, Some(1)).unwrap();
        let by_iban = statement(Some(IBAN), None, None);

        assert_eq!(db.match_import_account(&by_iban), ImportAccountMatch::Ambiguous(vec![1, 2]));

        db.account_mut(2).unwrap().iban = Some(IBAN.into());
        assert_eq!(db.match_import_account(&by_iban), ImportAccountMatch::Ambiguous(vec![1, 2]), "each once");
        db.set_same_as(2, None).unwrap();
        db.account_mut(2).unwrap().iban = None;
        assert_eq!(db.match_import_account(&by_iban), ImportAccountMatch::Matched(1), "no longer a copy");
    }

    #[test]
    fn mt940_accounts_match_by_bank_code_and_number_or_the_derived_iban() {
        let mt940 = statement(None, Some("12030000"), Some("0000202051"));
        assert_eq!(database(&[(Some(IBAN), None, None)]).match_import_account(&mt940), ImportAccountMatch::Matched(1));
        let by_number = database(&[(None, Some("12030000"), Some("202051"))]);
        assert_eq!(by_number.match_import_account(&mt940), ImportAccountMatch::Matched(1));
        // An IBAN statement finds an account known only by number.
        assert_eq!(by_number.match_import_account(&statement(Some(IBAN), None, None)), ImportAccountMatch::Matched(1));
        // Another bank code is another account.
        let other_bank = database(&[(None, Some("37040044"), Some("202051"))]);
        assert_eq!(other_bank.match_import_account(&mt940), ImportAccountMatch::NoMatch);
    }

    #[test]
    fn different_ibans_never_match_through_the_account_number() {
        let db = database(&[(Some("DE89370400440532013000"), Some("12030000"), Some("202051"))]);
        assert_eq!(
            db.match_import_account(&statement(Some(IBAN), Some("12030000"), Some("202051"))),
            ImportAccountMatch::NoMatch
        );
    }

    #[test]
    fn several_matches_are_left_to_the_user() {
        let db = database(&[(Some(IBAN), None, None), (None, Some("12030000"), Some("202051"))]);
        assert_eq!(
            db.match_import_account(&statement(None, Some("12030000"), Some("202051"))),
            ImportAccountMatch::Ambiguous(vec![1, 2])
        );
    }

    #[test]
    fn statements_without_identifiers_are_reported_as_such() {
        let db = database(&[(Some(IBAN), None, None)]);
        assert_eq!(db.match_import_account(&statement(None, None, None)), ImportAccountMatch::NoIdentifier);
        assert_eq!(
            db.match_import_account(&statement(Some(" "), Some("12030000"), None)),
            ImportAccountMatch::NoIdentifier
        );
    }

    #[test]
    fn snapshots_preview_an_import_without_touching_the_database() {
        let mut db = database(&[(Some(IBAN), None, None), (None, None, None)]);
        let day = Date::new(2026, 5, 4).unwrap();
        let tx = |account_id, purpose: &str| Transaction {
            account_id,
            purpose: purpose.into(),
            amount: Money::from_minor(-500, Currency::EUR),
            booking_date: day,
            ..Transaction::default()
        };
        let parsed = ParsedStatement {
            transactions: vec![tx(0, "rent"), tx(0, "power")],
            iban: Some(IBAN.into()),
            ..ParsedStatement::default()
        };
        db.import_transactions(
            &ParsedStatement { transactions: vec![tx(0, "rent")], ..parsed.clone() },
            1,
            IMPORT_DAY,
            crate::Timestamp(0),
        );
        db.transactions.push(Transaction { id: 99, ..tx(2, "other account") });

        let mut snapshot = db.account_snapshot(1).unwrap();
        assert_eq!(snapshot.transactions.len(), 1);
        let preview = snapshot.import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0));

        assert_eq!((preview.imported, preview.skipped_duplicates), (1, 1));
        assert_eq!(db.transactions.len(), 2, "the database itself is unchanged");
        assert_eq!(
            db.import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0)),
            preview,
            "the preview predicts the import"
        );
        assert!(db.account_snapshot(42).is_none());
    }

    #[test]
    fn snapshots_know_the_deleted_bookings_of_their_account() {
        let mut db = database(&[(Some(IBAN), None, None)]);
        let rent = Transaction {
            purpose: "rent".into(),
            amount: Money::from_minor(-500, Currency::EUR),
            booking_date: Date::new(2026, 5, 4).unwrap(),
            provenance: crate::TransactionProvenance {
                source: crate::TransactionSource::FileImport(crate::ImportFormat::Camt),
                ..crate::TransactionProvenance::default()
            },
            ..Transaction::default()
        };
        let parsed = ParsedStatement { transactions: vec![rent], ..ParsedStatement::default() };
        db.import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0));
        let id = db.transactions[0].id;
        db.remove_transaction(id).unwrap();

        let preview = db.account_snapshot(1).unwrap().import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0));

        assert_eq!((preview.imported, preview.skipped_duplicates), (0, 1));
    }

    #[test]
    fn previews_recognise_bookings_moved_to_another_account() {
        let mut db = database(&[(Some(IBAN), None, None), (None, None, None)]);
        let rent = Transaction {
            purpose: "rent".into(),
            amount: Money::from_minor(-500, Currency::EUR),
            booking_date: Date::new(2026, 5, 4).unwrap(),
            ..Transaction::default()
        };
        let parsed = ParsedStatement { transactions: vec![rent], ..ParsedStatement::default() };
        db.import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0));
        let id = db.transactions[0].id;
        let moved = Transaction::clone(&db.transactions[0]);
        db.update_transaction(id, 2, moved).unwrap();

        let preview = db.account_snapshot(1).unwrap().import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0));

        assert_eq!((preview.imported, preview.skipped_duplicates), (0, 1));
        assert_eq!(db.import_transactions(&parsed, 1, IMPORT_DAY, crate::Timestamp(0)), preview);
    }
}
