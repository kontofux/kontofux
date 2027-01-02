/* import/statement.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Applying an imported account statement to the database: its
//! transactions, merged like a sync's, and its closing balance.

use std::collections::{HashMap, HashSet};

use super::duplicates::{DuplicateDecisions, FileEntries, PossibleCheck, PossibleDuplicate};
use super::records::{ImportCounts, ProfileUsed};
use crate::sync::{BankStatement, Merge, ReadFrom};
use crate::{Database, Date, ImportFormat, ImportedIn, Money, Timestamp, Transaction};

/// One account statement of an imported file, as the banking backend read
/// it (camt, MT940, MT942): a file may hold several, of several accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedStatement {
    /// The account's IBAN, if the file gave one — the primary key
    /// [`Database::match_import_account`] matches against. `None` if the
    /// account was identified some other way (a proprietary bank-internal
    /// id, which this doesn't attempt to match against anything).
    pub iban: Option<String>,
    /// ISO 4217 currency code the account reported itself as, if given.
    pub currency: Option<String>,
    /// The account holder name, if the file gave one — mainly useful as a
    /// hint when *creating* a new account for a statement nothing matched.
    pub account_name: Option<String>,
    pub bic: Option<String>,
    /// National bank code and account number, for files that identify the
    /// account that way (MT940 `:25:`); see [`Database::match_import_account`].
    pub bank_code: Option<String>,
    pub account_number: Option<String>,
    pub closing_balance: Option<Money>,
    /// The day `closing_balance` refers to, if the file said.
    pub closing_balance_date: Option<Date>,
    /// Closing *available* balance, if the file distinguished one from
    /// the closing booked balance (`closing_balance`) — see
    /// [`crate::Account::available_balance`].
    pub closing_available_balance: Option<Money>,
    /// The transactions, ready to import via
    /// [`Database::import_transactions`]. `id` and `account_id` are
    /// placeholders (`0`) — both are only meaningful once a transaction
    /// has actually been assigned to a real account, which is that
    /// method's job. Each carries its provenance (the entry's bank
    /// reference where the file had one); the import numbers identical
    /// bookings like a sync does.
    pub transactions: Vec<Transaction>,
    /// What the statement says beyond them; nothing (an empty one) if that
    /// is all.
    pub record: BankStatement,
    /// Entries of the file that were not imported: unreadable ones and ones
    /// the app can't hold exactly (an amount, a missing date).
    pub skipped_entries: usize,
}

/// The result of [`Database::import_transactions`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// Entries not seen before.
    pub imported: usize,
    /// Entries that replaced a pending entry stored earlier (it has been
    /// booked meanwhile); the user's changes moved to them.
    pub replaced_pending: usize,
    /// Transactions already present (matched by bank reference or
    /// fingerprint) and therefore left alone — not an error, just what
    /// makes importing the same statement twice harmless. Includes entries
    /// the user deleted after an earlier import or sync.
    pub skipped_duplicates: usize,
    /// Of those stored, the ones that learned something the statement says
    /// about them.
    pub completed: usize,
    /// New entries that may be a booking the account has from another
    /// source (`crate::import::duplicates`), or a part or the total of one
    /// (`crate::sync::batches`). Those not left out are among `imported`.
    pub possible_duplicates: usize,
    /// Of the possible duplicates, those left out as the user decided.
    pub left_out: usize,
    /// Entries of the file that couldn't be imported (see
    /// [`ParsedStatement::skipped_entries`]).
    pub skipped_entries: usize,
    /// Sent payment orders whose booking arrived with this statement (see
    /// [`Database::reconcile_payment_orders`]).
    pub reconciled_payments: usize,
    /// Of those, orders that were recorded as not executed: the booking
    /// shows they were (see [`crate::PaymentOrder::executed_despite`]).
    pub payments_executed_despite: usize,
    /// Whether the account's balance was set from the statement's closing
    /// balance. `false` if the statement had none, reported it in a
    /// different currency than the account's (never converted), the
    /// account already has a balance of a later date, or the account's
    /// balance has a date and the statement's has none.
    pub balance_updated: bool,
}

impl ImportSummary {
    /// Entries not seen before that aren't possible duplicates either.
    pub fn certainly_new(&self) -> usize {
        self.imported.saturating_sub(self.possible_duplicates.saturating_sub(self.left_out))
    }
}

/// One statement of a file, and the account it goes to.
#[derive(Debug, Clone, Copy)]
pub struct ImportPart<'a> {
    /// The statement's position in the file: possible duplicates and the
    /// user's decisions about them name it.
    pub position: usize,
    pub statement: &'a ParsedStatement,
    pub account_id: u64,
}

/// What an import of a file is recorded as ([`crate::ImportBatch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRecord {
    /// For display only.
    pub file_name: String,
    pub format: ImportFormat,
    /// How a table file was read.
    pub profile: Option<ProfileUsed>,
}

/// What [`Database::import_parts`] and [`Database::import_file`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The record of the import, if one was made.
    pub batch: Option<u64>,
    /// For each part, in their order.
    pub summaries: Vec<ImportSummary>,
    /// The possible duplicates found, imported or left out as `decisions`
    /// said; in the order of the parts and their entries.
    pub possible_duplicates: Vec<PossibleDuplicate>,
}

impl Database {
    /// Imports `parts` of a file, each like [`Self::import_transactions`],
    /// with possible duplicates imported or left out as `decisions` say
    /// (`crate::import::duplicates`): one the user didn't decide about is
    /// imported and noted (`keys::POSSIBLE_DUPLICATE`). Makes no record of
    /// the import: for a preview on a copy ([`Self::account_snapshot`]);
    /// what the user imports goes through [`Self::import_file`]. A part
    /// for an account that doesn't exist is left out.
    pub fn import_parts(
        &mut self,
        parts: &[ImportPart<'_>],
        decisions: &DuplicateDecisions,
        today: Date,
        now: Timestamp,
    ) -> ImportOutcome {
        self.import_into_batch(None, parts, decisions, today, now)
    }

    /// [`Self::import_parts`] as the import the user made: recorded as an
    /// [`crate::ImportBatch`] (also if it brought nothing new), which its
    /// new transactions name (`TransactionProvenance::import_batch`), so
    /// that it can be removed again ([`Self::remove_import`]). No record if
    /// no part goes to an account that exists.
    pub fn import_file(
        &mut self,
        record: &ImportRecord,
        parts: &[ImportPart<'_>],
        decisions: &DuplicateDecisions,
        today: Date,
        now: Timestamp,
    ) -> ImportOutcome {
        let accounts: Vec<u64> =
            parts.iter().map(|part| part.account_id).filter(|&id| self.account(id).is_some()).collect();
        if accounts.is_empty() {
            return self.import_parts(parts, decisions, today, now);
        }
        let ImportRecord { file_name, format, profile } = record;
        let batch =
            self.record_import_batch(now, file_name, *format, profile.clone(), accounts, ImportCounts::default());
        let outcome = self.import_into_batch(Some(batch), parts, decisions, today, now);
        let sum = |count: fn(&ImportSummary) -> usize| {
            let total = outcome.summaries.iter().map(count).fold(0usize, usize::saturating_add);
            u32::try_from(total).unwrap_or(u32::MAX)
        };
        let counts = ImportCounts {
            added: sum(|summary| summary.imported.saturating_add(summary.replaced_pending)),
            known: sum(|summary| summary.skipped_duplicates),
            skipped: sum(|summary| summary.left_out),
            unreadable: sum(|summary| summary.skipped_entries),
        };
        if let Some(recorded) = self.import_batches.iter_mut().find(|recorded| recorded.id == batch) {
            recorded.counts = counts;
        }
        outcome
    }

    fn import_into_batch(
        &mut self,
        batch: Option<u64>,
        parts: &[ImportPart<'_>],
        decisions: &DuplicateDecisions,
        today: Date,
        now: Timestamp,
    ) -> ImportOutcome {
        let mut outcome = ImportOutcome { batch, ..ImportOutcome::default() };
        // What every statement recognises, before any is merged: no
        // statement pairs a booking another one is, and whether a booking
        // has another candidate counts the whole file.
        let mut taken = HashSet::new();
        let mut new_entries: HashMap<u64, Vec<_>> = HashMap::new();
        for (index, part) in parts.iter().enumerate().filter(|(_, part)| self.account(part.account_id).is_some()) {
            let (transactions, _, _) = self.importable(part.statement, part.account_id, None);
            let (recognised, new) = self.recognised_by(part.account_id, transactions);
            taken.extend(recognised);
            new_entries.entry(part.account_id).or_default().extend(new.into_iter().map(|key| (index, key)));
        }
        let file_entries: HashMap<u64, FileEntries> =
            new_entries.into_iter().map(|(account, entries)| (account, FileEntries::new(entries))).collect();
        let none = FileEntries::default();
        for (index, part) in parts.iter().enumerate() {
            if self.account(part.account_id).is_none() {
                outcome.summaries.push(ImportSummary::default());
                continue;
            }
            let mut check = PossibleCheck {
                batch,
                statement: part.position,
                entries: Vec::new(),
                decisions,
                taken: &mut taken,
                file_entries: file_entries.get(&part.account_id).unwrap_or(&none),
                part: index,
                found: Vec::new(),
                left_out: 0,
            };
            let summary = self.import_statement(part.statement, part.account_id, batch, &mut check, today, now);
            outcome.possible_duplicates.append(&mut check.found);
            outcome.summaries.push(summary);
        }
        outcome
    }

    /// Imports `statement`'s transactions into the account `account_id` —
    /// chosen by the caller, either from [`Self::match_import_account`]'s
    /// suggestion or picked by the user when that wasn't conclusive.
    ///
    /// Transactions already present in that account are skipped rather
    /// than duplicated, so importing the same (or an overlapping) statement
    /// twice is harmless — see [`ImportSummary`]. Duplicates are recognised
    /// exactly as in a bank sync (by bank reference, else by fingerprint
    /// *and occurrence index*, so identical bookings on the same day are
    /// neither merged nor duplicated), and a booking replaces the pending
    /// entry a bank sync stored for it; see [`Database::apply_sync_batch`].
    ///
    /// Bookings in another currency than the account's are left out and
    /// counted with [`ImportSummary::skipped_entries`].
    ///
    /// Also updates `account_id`'s balance (and available balance, if the
    /// statement distinguished one) from the statement's closing balance,
    /// when it reported one in the account's currency: a statement's
    /// closing balance is the authoritative figure as of that date, more
    /// trustworthy than whatever the account happened to show before —
    /// unless the account's balance is of a later date. A date after
    /// `today` (the import day), the statement's or the account's, is not
    /// believed and counts as missing, so one absurd date can't freeze the
    /// balance; only a closing date of tomorrow (the bank's day in another
    /// time zone) counts as today. Without a closing date, the balance is only taken if the
    /// account's has no date either; a believable date is never erased.
    ///
    /// What the statement says beyond its transactions is kept with the
    /// account (`sync/statements.rs`).
    ///
    /// Finally, sent payment orders whose booking the statement brought are
    /// reconciled ([`Database::reconcile_payment_orders`], at `now`).
    ///
    /// Possible duplicates (`crate::import::duplicates`) are imported and
    /// noted; no record of the import is made. For tests and the merge of
    /// statement files alone: an import the user makes goes through
    /// [`Self::import_file`].
    pub fn import_transactions(
        &mut self,
        statement: &ParsedStatement,
        account_id: u64,
        today: Date,
        now: Timestamp,
    ) -> ImportSummary {
        let part = ImportPart { position: 0, statement, account_id };
        let outcome = self.import_parts(&[part], &DuplicateDecisions::default(), today, now);
        outcome.summaries.first().copied().unwrap_or_default()
    }

    /// The entries of `statement` an import into `account_id` merges, each
    /// naming `batch`, with their indices in the statement, and how many are
    /// left out for another currency than the account's: such a booking
    /// can't be one of its bookings (a file that names no currency, like
    /// QIF, is read in one the user may not have meant), and is never
    /// stored with a wrong currency.
    fn importable(
        &self,
        statement: &ParsedStatement,
        account_id: u64,
        batch: Option<u64>,
    ) -> (Vec<Transaction>, Vec<usize>, usize) {
        let account_currency = self.account(account_id).map(|account| account.currency());
        let mut other_currency = 0;
        let mut transactions = Vec::with_capacity(statement.transactions.len());
        let mut entries = Vec::with_capacity(statement.transactions.len());
        for (index, tx) in statement.transactions.iter().enumerate() {
            if account_currency.is_some_and(|currency| tx.amount.currency() != currency) {
                other_currency += 1;
                continue;
            }
            let mut tx = tx.clone();
            // What a file says is never taken for membership in an import.
            tx.provenance.import_batch = batch.map(ImportedIn::new);
            transactions.push(tx);
            entries.push(index);
        }
        (transactions, entries, other_currency)
    }

    /// [`Self::import_transactions`] as a part of an import: its new
    /// transactions name `batch`, and possible duplicates go as `check`
    /// says.
    fn import_statement(
        &mut self,
        statement: &ParsedStatement,
        account_id: u64,
        batch: Option<u64>,
        check: &mut PossibleCheck<'_>,
        today: Date,
        now: Timestamp,
    ) -> ImportSummary {
        let (transactions, entries, other_currency) = self.importable(statement, account_id, batch);
        check.entries = entries;
        let merged = self.merge_transactions(account_id, transactions, None, Merge::Import(check));

        let mut balance_updated = false;
        if let Some(account) = self.account_mut(account_id) {
            let currency = account.currency();
            // A stored date later than the import day is not believed
            // either (it can only come from bad data).
            let known_date = account.balance_date.filter(|date| *date <= today);
            // The bank's day may already be tomorrow (another time zone):
            // that is today's balance, as a sync treats it.
            let new_date =
                statement.closing_balance_date.filter(|date| *date <= today.add_days(1)).map(|date| date.min(today));
            let current = match (known_date, new_date) {
                (Some(known), Some(new)) => known <= new,
                (Some(_), None) => false,
                (None, _) => true,
            };
            if let Some(balance) = statement.closing_balance.filter(|b| b.currency() == currency && current) {
                account.replace_balance(balance, new_date.or(known_date));
                balance_updated = true;
            }
            if let Some(available) = statement.closing_available_balance.filter(|b| b.currency() == currency && current)
            {
                account.available_balance = Some(available);
            }
        }

        self.record_statements(account_id, vec![statement.record.clone()], ReadFrom::File, today);

        let reconciled = self.reconcile_payment_orders(account_id, now);
        self.match_depot_payments();
        ImportSummary {
            imported: merged.inserted - merged.successors,
            replaced_pending: merged.successors,
            skipped_duplicates: merged.duplicates,
            completed: merged.completed,
            possible_duplicates: check.found.len() + merged.flagged,
            left_out: check.left_out,
            skipped_entries: statement.skipped_entries + other_currency,
            reconciled_payments: reconciled.matched.len(),
            payments_executed_despite: reconciled.executed_despite.len(),
            balance_updated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BookingStatus;
    use crate::{AccountType, Currency, ImportFormat, TransactionProvenance, TransactionSource};

    /// The day imports in these tests happen.
    const IMPORT_DAY: Date = Date::new(2026, 11, 16).unwrap();
    const IBAN: &str = "DE89370400440532013000";

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn day(month: u32, day: u32) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn booking(day: Date, minor: i64, counterparty: &str, purpose: &str, bank_ref: Option<&str>) -> Transaction {
        Transaction {
            booking_date: day,
            amount: eur(minor),
            counterparty: counterparty.into(),
            purpose: purpose.into(),
            provenance: imported(bank_ref),
            ..Transaction::default()
        }
    }

    /// The provenance the app gives what a file brought (`kontofux-banking-app`'s
    /// `import::to_parsed_statements`).
    fn imported(bank_ref: Option<&str>) -> TransactionProvenance {
        TransactionProvenance {
            bank_ref: bank_ref.map(Into::into),
            source: TransactionSource::FileImport(ImportFormat::Camt),
            ..TransactionProvenance::default()
        }
    }

    fn salary() -> Transaction {
        booking(day(5, 1), 320_000, "Employer GmbH", "Salary May 2026", Some("ASR-SALARY-05"))
    }

    fn rent() -> Transaction {
        booking(day(5, 2), -85_099, "Landlord Properties", "Rent May 2026", Some("ASR-RENT-05"))
    }

    fn coffee() -> Transaction {
        booking(day(5, 3), -420, "Coffee  Shop", "Card payment", None)
    }

    /// A statement of the salary and the rent, closing on 31 May.
    fn statement() -> ParsedStatement {
        ParsedStatement {
            iban: Some(IBAN.into()),
            currency: Some("EUR".into()),
            closing_balance: Some(eur(334_901)),
            closing_balance_date: Some(day(5, 31)),
            closing_available_balance: Some(eur(320_000)),
            transactions: vec![salary(), rent()],
            ..ParsedStatement::default()
        }
    }

    /// A statement with two identical bookings that have no reference.
    fn two_coffees() -> ParsedStatement {
        ParsedStatement { transactions: vec![salary(), coffee(), coffee()], ..statement() }
    }

    fn database_with_account() -> (Database, u64) {
        let mut db = Database::default();
        let id = db.add_account("Checking", "Main".to_string(), AccountType::Checking, eur(0));
        db.account_mut(id).unwrap().iban = Some(IBAN.to_string());
        (db, id)
    }

    fn import(db: &mut Database, id: u64, statement: &ParsedStatement) -> ImportSummary {
        db.import_transactions(statement, id, IMPORT_DAY, Timestamp(0))
    }

    fn coffees(db: &Database) -> usize {
        db.transactions.iter().filter(|t| t.counterparty == "Coffee  Shop").count()
    }

    #[test]
    fn the_transactions_go_to_the_target_account() {
        let (mut db, id) = database_with_account();

        let summary = import(&mut db, id, &statement());

        assert_eq!(summary, ImportSummary { imported: 2, balance_updated: true, ..ImportSummary::default() });
        assert!(db.transactions.iter().all(|tx| tx.account_id == id));
        let mut ids: Vec<u64> = db.transactions.iter().map(|tx| tx.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2]);
        assert!(db.transactions.iter().all(|tx| tx.provenance.fingerprint.is_some()), "numbered like a sync");
    }

    #[test]
    fn the_closing_balance_becomes_the_accounts() {
        let (mut db, id) = database_with_account();

        import(&mut db, id, &statement());

        let account = db.account(id).unwrap();
        assert_eq!((account.balance, account.balance_date), (eur(334_901), Some(day(5, 31))));
        assert_eq!(account.available_balance, Some(eur(320_000)));
    }

    /// The day on which the bank dated the balance a file replaces, if it is
    /// later than the file's, would say that the file's has bookings up to
    /// then.
    #[test]
    fn a_later_day_of_the_bank_s_own_balance_goes_with_it() {
        use crate::extras::{keys, Moment};
        use crate::BankExtras;
        // The bank's balance, its day, the day the bank dated it itself and
        // the file's closing day; the day the bank dated it afterwards.
        let after = |balance, known: Option<Date>, dated: Date, closing: Option<Date>| {
            let (mut db, id) = database_with_account();
            let account = db.account_mut(id).unwrap();
            (account.balance, account.balance_date) = (eur(balance), known);
            let at = Moment { date: dated, time: None };
            account.extras = BankExtras::builder().put(keys::BALANCE_AT, at).clone().build();
            import(&mut db, id, &closing_on(closing));
            db.account(id).unwrap().extras.get(keys::BALANCE_AT).map(|at| at.date)
        };
        let (last, next) = (day(5, 31), day(6, 1));
        assert_eq!(after(1, Some(day(5, 29)), next, Some(last)), None);
        assert_eq!(after(334_901, Some(day(5, 29)), next, Some(last)), None, "another day's balance");
        assert_eq!(after(1, Some(last), next, Some(last)), None, "another balance of the day");
        assert_eq!(after(1, None, next, None), None, "nothing says it is no older one");
        assert_eq!(after(1, Some(day(5, 29)), last, Some(last)), Some(last));
        assert_eq!(after(1, Some(day(5, 29)), day(5, 29), Some(last)), Some(day(5, 29)));
        // The same one, and an older one that replaces nothing.
        assert_eq!(after(334_901, Some(last), next, Some(last)), Some(next));
        assert_eq!(after(1, Some(next), day(6, 2), Some(last)), Some(day(6, 2)));
    }

    #[test]
    fn a_balance_in_another_currency_is_never_converted() {
        let mut db = Database::default();
        let usd = Money::from_minor(500, Currency::new("USD").unwrap());
        let id = db.add_account("Checking", "Dollars".to_string(), AccountType::Checking, usd);

        let summary = import(&mut db, id, &statement());

        // Nor are its euro bookings stored in the dollar account.
        assert_eq!((summary.imported, summary.skipped_entries), (0, 2));
        assert!(!summary.balance_updated);
        let account = db.account(id).unwrap();
        assert_eq!((account.balance, account.available_balance), (usd, None));
    }

    #[test]
    fn what_a_statement_says_beyond_its_transactions_is_kept_once() {
        let (mut db, id) = database_with_account();
        let mut extras = crate::BankExtras::builder();
        extras.text(crate::extras::keys::NOTES, "Rechnungsabschluss");
        let record = BankStatement { day: Some(day(5, 31)), extras: extras.build() };
        let statement = ParsedStatement { record, ..statement() };
        import(&mut db, id, &statement);
        import(&mut db, id, &statement);
        let [kept] = &db.statement_records[..] else { panic!("{:?}", db.statement_records) };
        assert_eq!((kept.account_id, kept.day), (id, day(5, 31)));
        assert_eq!(kept.extras, statement.record.extras);
    }

    #[test]
    fn importing_the_same_statement_twice_is_harmless() {
        let (mut db, id) = database_with_account();

        let first = import(&mut db, id, &statement());
        let second = import(&mut db, id, &statement());

        assert_eq!(first, ImportSummary { imported: 2, balance_updated: true, ..ImportSummary::default() });
        assert_eq!(second, ImportSummary { skipped_duplicates: 2, balance_updated: true, ..ImportSummary::default() });
        assert_eq!(db.transactions.len(), 2);
    }

    #[test]
    fn identical_bookings_without_references_are_neither_merged_nor_duplicated() {
        let (mut db, id) = database_with_account();

        let first = import(&mut db, id, &two_coffees());
        assert_eq!(first.imported, 3);
        assert_eq!(coffees(&db), 2, "two identical coffees in one statement are two bookings");

        let second = import(&mut db, id, &two_coffees());
        assert_eq!((second.imported, second.skipped_duplicates), (0, 3));
        assert_eq!(coffees(&db), 2);
    }

    #[test]
    fn a_later_statement_with_an_extra_identical_booking_imports_only_that_one() {
        let (mut db, id) = database_with_account();
        import(&mut db, id, &two_coffees());

        let three = ParsedStatement { transactions: vec![salary(), coffee(), coffee(), coffee()], ..statement() };
        let summary = import(&mut db, id, &three);

        assert_eq!((summary.imported, summary.skipped_duplicates), (1, 3));
        assert_eq!(coffees(&db), 3);
    }

    #[test]
    fn bookings_in_another_currency_than_the_account_s_are_left_out_and_counted() {
        let (mut db, id) = database_with_account();
        let mut dollars = coffee();
        dollars.amount = Money::from_minor(-350, Currency::new("USD").unwrap());
        let statement = ParsedStatement { transactions: vec![salary(), dollars], ..statement() };
        let summary = import(&mut db, id, &statement);
        assert_eq!((summary.imported, summary.skipped_entries), (1, 1));
        assert!(db.transactions.iter().all(|tx| tx.amount.currency() == Currency::EUR));
    }

    #[test]
    fn entries_the_file_couldnt_give_are_counted() {
        let (mut db, id) = database_with_account();
        let statement = ParsedStatement { skipped_entries: 1, ..statement() };
        assert_eq!(import(&mut db, id, &statement).skipped_entries, 1);
    }

    fn with_balance_date(db: &mut Database, id: u64, date: Option<Date>) {
        db.account_mut(id).unwrap().balance_date = date;
    }

    fn closing_on(date: Option<Date>) -> ParsedStatement {
        ParsedStatement { closing_balance_date: date, ..statement() }
    }

    #[test]
    fn a_closing_date_after_the_import_day_is_not_believed() {
        let (mut db, id) = database_with_account();
        with_balance_date(&mut db, id, Some(day(5, 15)));

        let summary = import(&mut db, id, &closing_on(Date::new(9999, 12, 31)));

        assert!(!summary.balance_updated, "no date counts as no date, and the account has one");
        assert_eq!(db.account(id).unwrap().balance_date, Some(day(5, 15)));
        // So the next real statement still updates it (no frozen balance).
        assert!(import(&mut db, id, &statement()).balance_updated);
        assert_eq!(db.account(id).unwrap().balance_date, Some(day(5, 31)));
    }

    #[test]
    fn a_closing_date_of_tomorrow_is_the_bank_day_in_another_time_zone() {
        let (mut db, id) = database_with_account();
        with_balance_date(&mut db, id, Some(IMPORT_DAY));

        let summary = import(&mut db, id, &closing_on(Some(IMPORT_DAY.add_days(1))));

        assert!(summary.balance_updated);
        assert_eq!(db.account(id).unwrap().balance_date, Some(IMPORT_DAY));
    }

    #[test]
    fn a_stored_balance_date_in_the_future_does_not_freeze_the_balance() {
        let (mut db, id) = database_with_account();
        with_balance_date(&mut db, id, Some(Date::MAX));

        assert!(import(&mut db, id, &statement()).balance_updated);
        assert_eq!(db.account(id).unwrap().balance_date, Some(day(5, 31)));
    }

    #[test]
    fn a_statement_without_closing_date_never_replaces_a_dated_balance() {
        let (mut db, id) = database_with_account();
        with_balance_date(&mut db, id, Some(day(4, 1)));

        let summary = import(&mut db, id, &closing_on(None));

        assert!(!summary.balance_updated);
        let account = db.account(id).unwrap();
        assert_eq!((account.balance, account.balance_date), (eur(0), Some(day(4, 1))));

        // Without a date on either side, the statement's balance is taken.
        let (mut db, id) = database_with_account();
        assert!(import(&mut db, id, &closing_on(None)).balance_updated);
        let account = db.account(id).unwrap();
        assert_eq!((account.balance, account.balance_date), (eur(334_901), None));
    }

    #[test]
    fn a_pending_entry_is_replaced_by_its_booking() {
        let (mut db, id) = database_with_account();
        // The intraday report: the rent is still pending, dated the day it
        // was submitted, with the bank's provisional reference.
        let pending_rent = Transaction {
            status: BookingStatus::Pending,
            booking_date: day(4, 30),
            provenance: imported(Some("PRELIM-77")),
            ..rent()
        };
        let report = ParsedStatement {
            transactions: vec![Transaction { status: BookingStatus::Pending, ..salary() }, pending_rent],
            ..statement()
        };
        assert_eq!(import(&mut db, id, &report).imported, 2);
        let rent_id = db.transactions.iter().find(|t| t.amount == eur(-85_099)).unwrap().id;
        db.transaction_mut(rent_id).unwrap().comment = Some("May rent".into());

        let second = import(&mut db, id, &statement());

        assert_eq!((second.imported, second.replaced_pending), (0, 2));
        assert_eq!(db.transactions.len(), 2, "no pending duplicate stays");
        assert!(db.transactions.iter().all(|t| t.status.is_booked()));
        let booked_rent = db.transactions.iter().find(|t| t.amount == eur(-85_099)).unwrap();
        assert_eq!(booked_rent.comment.as_deref(), Some("May rent"));
        assert_eq!(booked_rent.booking_date, day(5, 2));
    }

    /// Imports `statement` twice: the second import finds nothing new,
    /// replaces nothing and keeps every entry as it was (its id included).
    fn assert_imports_once(statement: &ParsedStatement) {
        let (mut db, id) = database_with_account();
        let first = import(&mut db, id, statement);
        assert_eq!(first.imported, statement.transactions.len());
        let before = db.transactions.clone();

        let second = import(&mut db, id, statement);

        let skipped = statement.transactions.len();
        assert_eq!(
            second,
            ImportSummary { skipped_duplicates: skipped, balance_updated: true, ..ImportSummary::default() },
            "nothing new, nothing replaced"
        );
        assert_eq!(db.transactions, before, "the same entries");
    }

    #[test]
    fn a_pending_entry_next_to_the_booking_that_supersedes_it_imports_once() {
        // The rent booked, and the same rent still listed as pending under
        // the same reference: two entries of the statement, kept as such.
        assert_imports_once(&ParsedStatement {
            transactions: vec![salary(), rent(), Transaction { status: BookingStatus::Pending, ..rent() }],
            ..statement()
        });
    }

    #[test]
    fn a_pending_entry_next_to_an_identical_booking_imports_once() {
        // Two coffees of the same day and shop, one booked, one pending: no
        // references, so only their content tells them apart.
        assert_imports_once(&ParsedStatement {
            transactions: vec![salary(), coffee(), Transaction { status: BookingStatus::Pending, ..coffee() }],
            ..statement()
        });
    }
}
