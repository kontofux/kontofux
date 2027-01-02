/* tests/support/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! An account whose bookings come from two sources that word them
//! differently, synchronized day by day the way the app does: the range each
//! sync asks for comes from the plan, the bank answers with what it lists
//! for it that day, and the result is applied.

#![allow(dead_code)]

use std::collections::BTreeMap;

use kontofux_banking::types::{AccountData, AccountFetchResult};
use kontofux_banking::{RemoteTransaction, SupportedOperations};
use kontofux_banking_app::sync::{self, SyncOptions, SyncScope};
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, BackendId, BankAccount, BankExtras, BookingStatus, ConnectionKind, Currency, Database, Date,
    DuplicateDecisions, FinTsPinTan, ImportFormat, ImportOutcome, ImportPart, ImportRecord, LinkDecision, Money,
    ParsedStatement, SwitchStart, SyncSummary, Timestamp, Transaction, TransactionProvenance, TransactionSource,
};

/// The day the tests count from: the account is switched or linked on it.
const DAY_0: Date = Date::new(2026, 5, 20).unwrap();

/// A payment as the two sources book it, in days from [`DAY_0`]. The earlier
/// source is a connection, or a file.
#[derive(Clone)]
pub struct Payment {
    pub name: String,
    pub minor: i64,
    /// The booking date at the earlier source; `None` if that never had it.
    pub earlier: Option<i64>,
    /// The booking date at the new source.
    pub date: i64,
    /// The day from which the bank lists it as booked.
    pub listed: i64,
    /// The day from which the new source lists it as pending until then.
    pub pending: Option<i64>,
    /// Neither source names who it went to: the text is in the purpose.
    pub unnamed: bool,
    /// Both sources give the same purpose, as a bank's own table does.
    pub same_text: bool,
    /// The value date at the new source.
    pub value: Option<i64>,
}

/// How the new source words `name`: in other letters, some with what a card
/// payment adds.
pub fn at_bank(name: &str) -> String {
    let name = name.to_uppercase();
    match name.bytes().map(usize::from).sum::<usize>() % 3 {
        0 => name,
        1 => format!("KARTENZAHLUNG {name} MUSTERSTADT 4711"),
        _ => format!("{name} GMBH"),
    }
}

/// One both sources book on `date` (and list from then on).
pub fn payment(name: &str, minor: i64, date: i64) -> Payment {
    Payment {
        name: name.into(),
        minor,
        earlier: Some(date),
        date,
        listed: date,
        pending: None,
        unnamed: false,
        same_text: false,
        value: Some(date),
    }
}

pub fn at(days: i64) -> Date {
    DAY_0.add_days(days)
}

fn entry(payment: &Payment, new_source: bool, references: bool, status: BookingStatus) -> RemoteTransaction {
    // Nothing but the amount and the days tie the two sources' texts.
    let (who, date, prefix) = match new_source {
        true => (at_bank(&payment.name), payment.date, "N"),
        false => (payment.name.clone(), payment.earlier.unwrap(), "E"),
    };
    let booked = status.is_booked();
    let value = if new_source { payment.value } else { None };
    let (counterparty_name, purpose) = match (payment.unnamed, booked) {
        (true, _) => (None, who),
        (false, true) if payment.same_text => (Some(who), format!("Payment to {}", payment.name)),
        (false, true) => (Some(who), format!("{prefix} text")),
        (false, false) => (Some(who), "announced".into()),
    };
    RemoteTransaction {
        booking_date: at(date),
        amount: Money::from_minor(payment.minor, Currency::EUR),
        counterparty_name,
        purpose,
        status,
        // A bank gives an announced payment no reference.
        bank_ref: (booked && references).then(|| format!("{prefix}-{}", payment.name)),
        value_date: value.map(at),
        counterparty_iban: None,
        counterparty_bic: None,
        end_to_end_reference: None,
        customer_reference: None,
        mandate_reference: None,
        creditor_id: None,
        purpose_code: None,
        transaction_code: None,
        booking_key: None,
        booking_text: None,
        text_key_extension: None,
        primanota_number: None,
        batch_reference: None,
        return_reason: None,
        external_id: None,
        extras: BankExtras::default(),
    }
}

pub struct Account {
    pub db: Database,
    pub id: u64,
    /// Whether the banks give their bookings references.
    references: bool,
    /// Another account at the new source's bank, and its payments.
    second: Option<(u64, Vec<Payment>)>,
}

impl Account {
    /// An account linked to the earlier source.
    pub fn new(references: bool) -> Self {
        let mut account = Self::unlinked(references);
        account.link(1);
        account
    }

    /// One linked to neither.
    pub fn unlinked(references: bool) -> Self {
        let mut db = Database::default();
        let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        for name in ["Earlier", "New"] {
            let settings = FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: name.into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            };
            let backend = BackendId::new("fake").unwrap();
            db.add_bank_connection(name.into(), ConnectionKind::FinTsPinTan(settings), backend, Some(name.into()));
        }
        Self { db, id, references, second: None }
    }

    /// Links the account to the earlier source (1) or the new one (2).
    pub fn link(&mut self, connection: u64) {
        self.db.link_bank_accounts(connection, &[(Self::remote(), LinkDecision::Link(self.id))]).unwrap();
    }

    /// Adds a second account at the new source's bank, which knows
    /// `payments` of it.
    pub fn add_second(&mut self, payments: Vec<Payment>) -> u64 {
        let zero = Money::zero(Currency::EUR);
        let id = self.db.add_account("Bank", "Savings".into(), AccountType::Savings, zero);
        let remote = BankAccount { backend_ref: Some("2".into()), ..Self::remote() };
        self.db.link_bank_accounts(2, &[(remote, LinkDecision::Link(id))]).unwrap();
        self.second = Some((id, payments));
        id
    }

    /// Imports the file the earlier source gives on `day` with its bookings
    /// from `from` on, nothing decided about possible duplicates.
    pub fn import(&mut self, day: i64, from: i64, payments: &[Payment]) -> ImportOutcome {
        let source = TransactionSource::FileImport(ImportFormat::Csv);
        let in_file = |payment: &&Payment| payment.earlier.is_some_and(|date| date >= from && date <= day);
        let transactions = payments.iter().filter(in_file).map(|payment| Transaction {
            provenance: TransactionProvenance { source, ..TransactionProvenance::default() },
            ..sync::to_transaction(entry(payment, false, false, BookingStatus::Booked))
        });
        let file = ParsedStatement { transactions: transactions.collect(), ..ParsedStatement::default() };
        let record = ImportRecord { file_name: "bookings.csv".into(), format: ImportFormat::Csv, profile: None };
        let part = ImportPart { position: 0, statement: &file, account_id: self.id };
        self.db.import_file(&record, &[part], &DuplicateDecisions::default(), at(day), Timestamp(day))
    }

    fn remote() -> BankAccount {
        BankAccount { backend_ref: Some("1".into()), currency: Some(Currency::EUR), ..BankAccount::default() }
    }

    pub fn switch(&mut self) {
        self.db.switch_account_source(self.id, 2, &Self::remote(), SwitchStart::Continue).unwrap();
    }

    /// Synchronizes the account on `day` with the source it is linked to,
    /// which knows `payments`.
    pub fn sync(&mut self, day: i64, payments: &[Payment]) -> SyncSummary {
        self.sync_from(day, None, payments)
    }

    /// "Fetch Older Transactions": [`Self::sync`] from `from` on.
    pub fn sync_from(&mut self, day: i64, from: Option<i64>, payments: &[Payment]) -> SyncSummary {
        let operations = SupportedOperations { transactions: true, ..SupportedOperations::default() };
        let options = SyncOptions { today: at(day), history_from: from.map(at) };
        let [plan] = <[_; 1]>::try_from(sync::plan(&self.db, SyncScope::All, options, operations)).unwrap();
        let new_source = plan.connection_id == 2;
        let answer = |account: &sync::PlannedAccount| {
            let asked = account.fetch.transactions.unwrap();
            let payments = match &self.second {
                Some((id, theirs)) if *id == account.account_id => theirs,
                _ => payments,
            };
            let lists = |payment: &&Payment| new_source || payment.earlier.is_some();
            let entries = payments.iter().filter(lists).filter_map(|payment| {
                let status = match payment.pending {
                    _ if payment.listed <= day => BookingStatus::Booked,
                    Some(from) if new_source && from <= day => BookingStatus::Pending,
                    _ => return None,
                };
                Some(entry(payment, new_source, self.references, status))
            });
            let data = AccountData {
                read_range: Some(asked),
                transactions: Some(entries.filter(|entry| entry.booking_date >= asked.from).collect()),
                ..AccountData::default()
            };
            AccountFetchResult { account: account.fetch.account.clone(), outcome: Ok(data) }
        };
        let results = plan.accounts.iter().map(answer).collect();
        let outcomes = sync::batches(&plan, results, Timestamp(1_000 + day), at(day)).unwrap();
        let reports = sync::apply(&mut self.db, outcomes);
        reports.into_iter().find(|report| report.account_id == self.id).unwrap().result.unwrap()
    }

    /// Leaves the account as Kontofux 0.0.8 would have stored it.
    pub fn forget_notes(&mut self) {
        let mut forgotten = 0;
        for tx in self.db.transactions.filter_mut(|tx| tx.extras.text(keys::ALSO_REPORTED_AS).is_some()) {
            let mut extras = tx.extras.edit();
            extras.remove(keys::ALSO_REPORTED_AS.number());
            tx.extras = extras.build();
            forgotten += 1;
        }
        assert!(forgotten > 0);
    }

    /// What is stored, by its id: who, whether it is booked, and whether it
    /// is marked as a possible duplicate.
    pub fn stored(&self) -> BTreeMap<u64, (String, bool, bool)> {
        let mark = |tx: &Transaction| tx.extras.has(keys::POSSIBLE_DUPLICATE);
        self.db
            .transactions
            .iter()
            .filter(|tx| tx.account_id == self.id)
            .map(|tx| {
                let who = if tx.counterparty.is_empty() { &tx.purpose } else { &tx.counterparty };
                (tx.id, (who.clone(), tx.status.is_booked(), mark(tx)))
            })
            .collect()
    }

    /// The bookings of the payment `name`, with whether they are marked.
    pub fn copies(&self, name: &str) -> Vec<(String, bool)> {
        let of_payment = |entry: &&(String, bool, bool)| entry.0 == name || entry.0 == at_bank(name);
        self.stored().values().filter(of_payment).map(|(who, _, marked)| (who.clone(), *marked)).collect()
    }

    /// Deletes the bookings stored as `who` as the user does.
    pub fn delete(&mut self, who: &str) {
        let stored = self.stored().into_iter();
        let ids: Vec<u64> = stored.filter(|(_, (stored, ..))| stored == who).map(|(id, _)| id).collect();
        assert!(!ids.is_empty(), "{who}");
        ids.into_iter().for_each(|id| assert!(self.db.remove_transaction(id).unwrap()));
    }
}
