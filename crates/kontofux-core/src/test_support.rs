/* test_support.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Helpers for tests of this crate and of the app (the `test-support`
// feature, enabled only from `[dev-dependencies]`): never part of a build
// that ships.

use crate::{
    AccountServices, AccountType, Availability, BankExtras, BookingStatus, Currency, Database, Date, Money, OtherOrder,
    PaymentOrderKind, ReturnedDebit, Transaction, TransactionFingerprint, TransactionProvenance, TransactionSource,
};

/// The database dev mode starts with, made on `today`.
pub fn demo_database(today: Date) -> Database {
    Database::seeded(today)
}

/// The kinds of orders the database can hold but no version sends yet; those
/// for a login are for `connection_id`, the last is one of a newer version.
pub fn unsent_order_kinds(connection_id: u64) -> Vec<PaymentOrderKind> {
    let collective =
        |instant| PaymentOrderKind::CollectiveTransfer { instant, single_bookings: false, payments: Vec::new() };
    let debit = ReturnedDebit {
        transaction: None,
        booked_on: Date::new(2026, 11, 10).expect("a valid date"),
        booked_time: None,
        bank_id: None,
        transaction_code: None,
        mandate_reference: None,
        creditor_id: None,
        reason: None,
        details: BankExtras::default(),
    };
    let other = |number| {
        let connection_id = Some(connection_id);
        PaymentOrderKind::Other(OtherOrder { number, connection_id, target: None, details: BankExtras::default() })
    };
    let known = crate::OtherOrderKind::ALL.map(|kind| other(kind.number()));
    [
        PaymentOrderKind::InternalTransfer,
        collective(false),
        collective(true),
        PaymentOrderKind::DirectDebitReturn(debit),
    ]
    .into_iter()
    .chain(known)
    .chain([other(60_000)])
    .collect()
}

/// The services of an account whose bank offers none: for tests that need
/// only some of them.
pub fn no_bank_services() -> AccountServices {
    use Availability::NotOffered;
    AccountServices {
        balance: NotOffered,
        transactions: NotOffered,
        statements: NotOffered,
        transfers: NotOffered,
        instant_transfers: NotOffered,
        scheduled_transfers: NotOffered,
        standing_orders: NotOffered,
        standing_order_changes: NotOffered,
        standing_order_change_rules: None,
        payee_verification: NotOffered,
        scheduled_transfer_lead_days: None,
        standing_order_lead_days: None,
        standing_order_dated_changes: None,
        standing_order_dated_deletions: None,
        retention_days: None,
        holdings: NotOffered,
        holdings_tan_required: false,
        depot_movements: NotOffered,
        statements_tan_required: false,
        more: Default::default(),
    }
}

/// The size of the big databases the default test suite uses: 10 accounts
/// with 10 years of 25 bookings a month, 30,000 transactions. Large enough
/// to show a cost that grows with the history, small enough for the
/// suite's memory.
pub const BIG: BigDatabase = BigDatabase { accounts: 10, years: 10, per_month: 25 };

/// The size of the history the performance work aims at: 10 accounts with
/// 15 years of 83 bookings a month, about 150,000 transactions. Only for
/// `#[ignore]`d timing guards.
pub const HUGE: BigDatabase = BigDatabase { accounts: 10, years: 15, per_month: 83 };

/// The shape of a database [`big_database`] generates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BigDatabase {
    pub accounts: u64,
    pub years: u32,
    /// Bookings per account and month.
    pub per_month: u32,
}

impl BigDatabase {
    /// How many transactions [`big_database`] generates for this shape.
    pub fn transactions(self) -> usize {
        let per_account = u64::from(self.years) * 12 * u64::from(self.per_month);
        usize::try_from(self.accounts * per_account).unwrap_or(usize::MAX)
    }
}

/// A deterministic database of `shape.accounts` checking accounts (one
/// group) whose histories end in December 2026: bank-synced bookings with
/// the text fields real bank data has (counterparty, purpose, IBAN, BIC,
/// references, fingerprints), so that copying or encoding it costs what a
/// real history of that size costs. The same shape always gives the same
/// database.
pub fn big_database(shape: BigDatabase) -> Database {
    let mut database = Database::empty();
    let mut random = Lcg(0x4b6f_6e74_6f66_7578);
    let first_year = 2027 - i32::try_from(shape.years).unwrap_or(i32::MAX);
    let mut transactions = Vec::with_capacity(shape.transactions());
    for index in 0..shape.accounts {
        let account_id =
            database.add_account("Accounts", format!("Account {}", index + 1), AccountType::Checking, eur(0));
        if let Some(account) = database.account_mut(account_id) {
            account.iban = Some(format!("DE00100000000000{:06}", index + 1));
            // The day of the last bookings.
            account.balance_date = Date::new(2026, 12, 28);
        }
        for year in first_year..2027 {
            for month in 1..=12 {
                for booking in 0..shape.per_month {
                    // Spread over the days every month has.
                    let day = 1 + booking * 28 / shape.per_month;
                    let date = Date::new(year, month, day).expect("days 1 to 28 exist in every month");
                    transactions.push(booking_on(&mut random, account_id, date));
                }
            }
        }
    }
    for (id, transaction) in (1..).zip(&mut transactions) {
        transaction.id = id;
    }
    database.mark_transaction_ids_used(u64::try_from(transactions.len()).unwrap_or(u64::MAX));
    database.transactions = transactions.into();
    database
}

const COUNTERPARTIES: [&str; 12] = [
    "REWE Markt GmbH",
    "Stadtwerke Musterstadt",
    "Deutsche Bahn Fernverkehr AG",
    "Amazon EU S.a.r.l.",
    "Bäckerei Schmidt",
    "Allianz Versicherungs-AG",
    "Muster Arbeitgeber GmbH",
    "Telekom Deutschland GmbH",
    "Aral Tankstelle",
    "Hausverwaltung Meier & Söhne",
    "PayPal Europe S.a.r.l. et Cie S.C.A",
    "Apotheke am Markt",
];

fn booking_on(random: &mut Lcg, account_id: u64, date: Date) -> Transaction {
    let pick = random.next();
    let counterparty = COUNTERPARTIES[(pick % 12) as usize].to_string();
    let amount = Money::from_minor(-(i64::try_from(pick % 20_000).unwrap_or(0)) - 1, Currency::EUR);
    let reference = random.next();
    let purpose = format!(
        "{counterparty} SAGT DANKE {reference:016X} EREF+{:012} MREF+M{:08} CRED+DE98ZZZ0000{:07} Kartenzahlung {date}",
        reference % 1_000_000_000_000,
        reference % 100_000_000,
        reference % 10_000_000,
    );
    let fingerprint = TransactionFingerprint {
        key: crate::FingerprintKey::compute(date, amount, &counterparty, &purpose),
        occurrence: 1,
    };
    let direct_debit = pick.is_multiple_of(3);
    Transaction {
        account_id,
        amount,
        booking_date: date,
        value_date: Some(date),
        status: BookingStatus::Booked,
        counterparty_iban: Some(format!("DE{:02}500000000{:09}", pick % 100, reference % 1_000_000_000)),
        counterparty_bic: Some("DEMODEFFXXX".to_string()),
        checkmark: pick.is_multiple_of(2),
        mandate_reference: direct_debit.then(|| format!("M{:08}", reference % 100_000_000)),
        creditor_id: direct_debit.then(|| format!("DE98ZZZ0000{:07}", reference % 10_000_000)),
        end_to_end_reference: Some(format!("E2E{:016X}", reference)),
        transaction_code: Some(if direct_debit { "105" } else { "106" }.to_string()),
        booking_text: Some(if direct_debit { "Lastschrift" } else { "Kartenzahlung" }.to_string()),
        primanota_number: Some(format!("{:04}", pick % 10_000)),
        provenance: TransactionProvenance {
            import_batch: None,
            source: TransactionSource::BankSync { connection_id: 1 },
            bank_ref: Some(format!("ASR{reference:016X}")),
            external_id: None,
            fingerprint: Some(fingerprint),
            origin_account_id: Some(account_id),
        },
        counterparty,
        purpose,
        ..Transaction::default()
    }
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A small deterministic pseudo-random sequence (Knuth's MMIX constants):
/// varied test data without a dependency.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }
}

/// A saved way to read a semicolon-separated file with German dates and
/// amounts: for tests that need any import profile.
pub fn sample_import_profile() -> kontofux_model::ImportProfile {
    use kontofux_model::import_profile::{
        ColumnRole, DateFormat, DateSeparator, Delimiter, ImportProfile, NumberFormat, SignRule, TextEncoding,
    };
    ImportProfile {
        name: "Example Bank".to_string(),
        header: ["Buchungstag", "Empfänger", "Verwendungszweck", "Betrag"].map(String::from).to_vec(),
        preamble_labels: vec![],
        encoding: Some(TextEncoding::Utf8),
        delimiter: Some(Delimiter::Semicolon),
        date_format: DateFormat::DayMonthYear(DateSeparator::Dot),
        number_format: NumberFormat::DecimalComma,
        sign: SignRule::Signed,
        columns: vec![ColumnRole::BookingDate, ColumnRole::Counterparty, ColumnRole::Purpose, ColumnRole::Amount],
        status_values: vec![],
        metadata: vec![],
    }
}
