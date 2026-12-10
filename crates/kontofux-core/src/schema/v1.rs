/* schema/v1.rs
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

// Schema version 1, written by Kontofux 0.0.1: frozen. Never edit these
// types (see docs/architecture.md, "Schema versioning and migration
// policy"); `tests/fixtures/db-v1-sample.kfxdb` guards them.
//
// Every type the 0.0.1 database encodes is copied here, self-contained, in
// its 0.0.1 shape and field order, `Deserialize` only. Value types with
// their own encoding are frozen as their wire form (a `Date` as its parts,
// `Money` as minor units and a currency code) and checked when they are
// migrated. The two secrets (a remembered PIN, an attachment's key) are
// decoded straight into the current wiping types, so they are never held
// in plain memory.
//
// `migrate` turns a version 1 database into the current one, field by
// field; what version 2 added starts empty or as the bank's default:
// - `AccountType` gained `Depot` (no existing type changes meaning);
// - `Account` gained `reference` (`ReferenceChoice::Unset`);
// - `AccountServices` gained `holdings`, `depot_movements` (both
//   `BankDecides` until the bank's next report) and
//   `holdings_tan_required` (`false`);
// - `AccountLink` gained `depot_synced_through` (`None`);
// - `IdCounters` gained `security` and `security_entry` (0);
// - `Database` gained `securities`, `depot_settings`, `depot_snapshots` and
//   `security_entries` (empty).

use serde::{Deserialize, Deserializer};
use zeroize::Zeroize;

use crate as current;
use crate::error::{Corruption, DatabaseError};

/// Decodes a version 1 payload and migrates it to the current schema.
pub(super) fn decode(plaintext: &[u8]) -> Result<current::Database, DatabaseError> {
    let database: Database = super::decode_exact(plaintext)?;
    migrate(database)
}

/// The current database holding everything `database` holds. Pure; fails
/// only for values version 1 couldn't hold either (an invalid date,
/// currency or backend id, a payment order without history).
pub(super) fn migrate(database: Database) -> Result<current::Database, DatabaseError> {
    database.migrate().map_err(|Invalid| DatabaseError::Corrupted(Corruption::Encoding))
}

/// A stored value no valid version 1 database holds.
#[derive(Debug)]
pub(super) struct Invalid;

/// Turns a frozen version 1 value into the current one.
trait Migrate {
    type Current;
    fn migrate(self) -> Result<Self::Current, Invalid>;
}

/// Values whose type and encoding are the same in both versions.
macro_rules! unchanged {
    ($($type:ty),* $(,)?) => {
        $(impl Migrate for $type {
            type Current = $type;
            fn migrate(self) -> Result<$type, Invalid> {
                Ok(self)
            }
        })*
    };
}

unchanged!(bool, u8, u16, u32, u64, i32, i64, String, [u8; 16], [u8; 32]);

impl<T: Migrate> Migrate for Option<T> {
    type Current = Option<T::Current>;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        self.map(Migrate::migrate).transpose()
    }
}

impl<T: Migrate> Migrate for Vec<T> {
    type Current = Vec<T::Current>;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        self.into_iter().map(Migrate::migrate).collect()
    }
}

/// A struct copied field by field.
macro_rules! migrate_struct {
    ($from:ident => $($to:ident)::+ { $($field:ident),* $(,)? }) => {
        impl Migrate for $from {
            type Current = $($to)::+;
            fn migrate(self) -> Result<Self::Current, Invalid> {
                Ok($($to)::+ { $($field: self.$field.migrate()?),* })
            }
        }
    };
}

/// An enum of unit variants, copied variant by variant.
macro_rules! migrate_unit_enum {
    ($from:ident => $to:ident { $($variant:ident),* $(,)? }) => {
        impl Migrate for $from {
            type Current = $to;
            fn migrate(self) -> Result<$to, Invalid> {
                Ok(match self {
                    $($from::$variant => $to::$variant),*
                })
            }
        }
    };
}

// Value types, as their wire form.

/// `kontofux_model::Date` (its `DateParts`).
#[derive(Deserialize)]
pub(super) struct Date {
    year: i32,
    month: u32,
    day: u32,
}

impl Migrate for Date {
    type Current = current::Date;
    fn migrate(self) -> Result<current::Date, Invalid> {
        current::Date::new(self.year, self.month, self.day).ok_or(Invalid)
    }
}

#[derive(Deserialize)]
pub(super) struct Timestamp(i64);

impl Migrate for Timestamp {
    type Current = current::Timestamp;
    fn migrate(self) -> Result<current::Timestamp, Invalid> {
        Ok(current::Timestamp(self.0))
    }
}

/// A three-letter code.
#[derive(Deserialize)]
pub(super) struct Currency(String);

impl Migrate for Currency {
    type Current = current::Currency;
    fn migrate(self) -> Result<current::Currency, Invalid> {
        current::Currency::new(&self.0).map_err(|_| Invalid)
    }
}

#[derive(Deserialize)]
pub(super) struct Money {
    minor: i64,
    currency: Currency,
}

impl Migrate for Money {
    type Current = current::Money;
    fn migrate(self) -> Result<current::Money, Invalid> {
        Ok(current::Money::from_minor(self.minor, self.currency.migrate()?))
    }
}

#[derive(Deserialize)]
pub(super) struct BackendId(String);

impl Migrate for BackendId {
    type Current = current::BackendId;
    fn migrate(self) -> Result<current::BackendId, Invalid> {
        current::BackendId::new(&self.0).map_err(|_| Invalid)
    }
}

/// A remembered PIN: a string, wrapped (and so wiped) at once.
pub(super) struct LoginSecret(current::LoginSecret);

impl<'de> Deserialize<'de> for LoginSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `String`'s visitor allocates exactly once.
        let text = String::deserialize(deserializer)?;
        current::LoginSecret::new(text).map(LoginSecret).map_err(serde::de::Error::custom)
    }
}

impl Migrate for LoginSecret {
    type Current = current::LoginSecret;
    fn migrate(self) -> Result<current::LoginSecret, Invalid> {
        Ok(self.0)
    }
}

/// An attachment's key: 32 bytes, wrapped (and so wiped) at once.
pub(super) struct BlobKey(current::BlobKey);

impl<'de> Deserialize<'de> for BlobKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut bytes = <[u8; 32]>::deserialize(deserializer)?;
        let key = current::BlobKey::from_bytes(&bytes);
        bytes.zeroize();
        Ok(BlobKey(key))
    }
}

impl Migrate for BlobKey {
    type Current = current::BlobKey;
    fn migrate(self) -> Result<current::BlobKey, Invalid> {
        Ok(self.0)
    }
}

// The database.

#[derive(Deserialize)]
pub(super) struct Database {
    account_groups: Vec<AccountGroup>,
    transactions: Vec<Transaction>,
    categories: Vec<Category>,
    category_rules: Vec<CategoryRule>,
    budgets: Vec<Budget>,
    report_settings: ReportSettings,
    bank_connections: Vec<BankConnection>,
    account_links: Vec<AccountLink>,
    payment_orders: Vec<PaymentOrder>,
    attachments: Vec<Attachment>,
    backend_states: Vec<BackendState>,
    dismissed_bookings: Vec<DismissedBooking>,
    next_ids: IdCounters,
}

impl Migrate for Database {
    type Current = current::Database;
    fn migrate(self) -> Result<current::Database, Invalid> {
        Ok(current::Database {
            account_groups: self.account_groups.migrate()?,
            transactions: self.transactions.migrate()?,
            categories: self.categories.migrate()?,
            category_rules: self.category_rules.migrate()?,
            budgets: self.budgets.migrate()?,
            report_settings: self.report_settings.migrate()?,
            bank_connections: self.bank_connections.migrate()?,
            account_links: self.account_links.migrate()?,
            payment_orders: self.payment_orders.migrate()?,
            attachments: self.attachments.migrate()?,
            backend_states: self.backend_states.migrate()?,
            dismissed_bookings: self.dismissed_bookings.migrate()?,
            next_ids: self.next_ids.migrate()?,
            securities: Vec::new(),
            depot_settings: Vec::new(),
            depot_snapshots: Vec::new(),
            security_entries: Vec::new(),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct IdCounters {
    account: u64,
    group: u64,
    transaction: u64,
    attachment: u64,
    payment_order: u64,
    bank_connection: u64,
    category: u64,
    rule: u64,
    budget: u64,
    other_account: u64,
}

impl Migrate for IdCounters {
    type Current = current::IdCounters;
    fn migrate(self) -> Result<current::IdCounters, Invalid> {
        Ok(current::IdCounters {
            account: self.account,
            group: self.group,
            transaction: self.transaction,
            attachment: self.attachment,
            payment_order: self.payment_order,
            bank_connection: self.bank_connection,
            category: self.category,
            rule: self.rule,
            budget: self.budget,
            other_account: self.other_account,
            security: 0,
            security_entry: 0,
        })
    }
}

// Accounts.

#[derive(Deserialize)]
pub(super) struct AccountGroup {
    id: u64,
    name: String,
    accounts: Vec<Account>,
}

migrate_struct!(AccountGroup => current::AccountGroup { id, name, accounts });

#[derive(Deserialize)]
pub(super) struct Account {
    id: u64,
    name: String,
    account_type: AccountType,
    balance: Money,
    available_balance: Option<Money>,
    owner: Option<String>,
    iban: Option<String>,
    bic: Option<String>,
    account_number: Option<String>,
    bank_code: Option<String>,
    comment: Option<String>,
    balance_date: Option<Date>,
}

impl Migrate for Account {
    type Current = current::Account;
    fn migrate(self) -> Result<current::Account, Invalid> {
        Ok(current::Account {
            id: self.id,
            name: self.name,
            account_type: self.account_type.migrate()?,
            balance: self.balance.migrate()?,
            available_balance: self.available_balance.migrate()?,
            owner: self.owner,
            iban: self.iban,
            bic: self.bic,
            account_number: self.account_number,
            bank_code: self.bank_code,
            comment: self.comment,
            balance_date: self.balance_date.migrate()?,
            reference: crate::model::ReferenceChoice::Unset,
        })
    }
}

#[derive(Deserialize)]
pub(super) enum AccountType {
    Checking,
    Savings,
    CreditCard,
    Cash,
    Loan,
    Investment,
}

use current::AccountType as CurrentAccountType;
migrate_unit_enum!(AccountType => CurrentAccountType { Checking, Savings, CreditCard, Cash, Loan, Investment });

// Transactions.

#[derive(Deserialize)]
pub(super) struct Transaction {
    id: u64,
    account_id: u64,
    counterparty: String,
    purpose: String,
    amount: Money,
    booking_date: Date,
    value_date: Option<Date>,
    status: BookingStatus,
    counterparty_iban: Option<String>,
    counterparty_bic: Option<String>,
    category_id: Option<u64>,
    transfer: Option<TransferMark>,
    comment: Option<String>,
    checkmark: bool,
    mandate_reference: Option<String>,
    creditor_id: Option<String>,
    end_to_end_reference: Option<String>,
    customer_reference: Option<String>,
    purpose_code: Option<String>,
    transaction_code: Option<String>,
    booking_key: Option<String>,
    booking_text: Option<String>,
    text_key_extension: Option<String>,
    primanota_number: Option<String>,
    batch_reference: Option<String>,
    return_reason: Option<String>,
    provenance: TransactionProvenance,
}

migrate_struct!(Transaction => current::Transaction {
    id, account_id, counterparty, purpose, amount, booking_date, value_date, status, counterparty_iban,
    counterparty_bic, category_id, transfer, comment, checkmark, mandate_reference, creditor_id,
    end_to_end_reference, customer_reference, purpose_code, transaction_code, booking_key, booking_text,
    text_key_extension, primanota_number, batch_reference, return_reason, provenance,
});

#[derive(Deserialize)]
pub(super) enum BookingStatus {
    Booked,
    Pending,
    Future,
}

use current::BookingStatus as CurrentBookingStatus;
migrate_unit_enum!(BookingStatus => CurrentBookingStatus { Booked, Pending, Future });

#[derive(Deserialize)]
pub(super) struct TransactionProvenance {
    source: TransactionSource,
    bank_ref: Option<String>,
    external_id: Option<String>,
    fingerprint: Option<TransactionFingerprint>,
    origin_account_id: Option<u64>,
}

migrate_struct!(TransactionProvenance => current::TransactionProvenance {
    source, bank_ref, external_id, fingerprint, origin_account_id,
});

#[derive(Deserialize)]
pub(super) enum TransactionSource {
    Manual,
    FileImport(ImportFormat),
    BankSync { connection_id: u64 },
}

impl Migrate for TransactionSource {
    type Current = current::TransactionSource;
    fn migrate(self) -> Result<current::TransactionSource, Invalid> {
        Ok(match self {
            TransactionSource::Manual => current::TransactionSource::Manual,
            TransactionSource::FileImport(format) => current::TransactionSource::FileImport(format.migrate()?),
            TransactionSource::BankSync { connection_id } => current::TransactionSource::BankSync { connection_id },
        })
    }
}

#[derive(Deserialize)]
pub(super) enum ImportFormat {
    Camt,
    Mt940,
}

use current::ImportFormat as CurrentImportFormat;
migrate_unit_enum!(ImportFormat => CurrentImportFormat { Camt, Mt940 });

#[derive(Deserialize)]
pub(super) struct TransactionFingerprint {
    key: FingerprintKey,
    occurrence: u32,
}

migrate_struct!(TransactionFingerprint => current::TransactionFingerprint { key, occurrence });

#[derive(Deserialize)]
pub(super) struct FingerprintKey {
    scheme: FingerprintScheme,
    digest: [u8; 16],
}

migrate_struct!(FingerprintKey => current::FingerprintKey { scheme, digest });

#[derive(Deserialize)]
pub(super) enum FingerprintScheme {
    V1,
}

use current::FingerprintScheme as CurrentFingerprintScheme;
migrate_unit_enum!(FingerprintScheme => CurrentFingerprintScheme { V1 });

#[derive(Deserialize)]
pub(super) struct DismissedBooking {
    account_id: u64,
    booking_date: Date,
    amount: Money,
    booked: bool,
    bank_ref: Option<String>,
    fingerprint: Option<TransactionFingerprint>,
    source: TransactionSource,
    cross_keys: Vec<String>,
}

migrate_struct!(DismissedBooking => current::DismissedBooking {
    account_id, booking_date, amount, booked, bank_ref, fingerprint, source, cross_keys,
});

// Categories, rules, budgets and report settings.

#[derive(Deserialize)]
pub(super) enum TransferMark {
    Transfer,
    NotTransfer,
}

use current::reports::TransferMark as CurrentTransferMark;
migrate_unit_enum!(TransferMark => CurrentTransferMark { Transfer, NotTransfer });

#[derive(Deserialize)]
pub(super) struct Category {
    id: u64,
    parent_id: Option<u64>,
    builtin: Option<BuiltinCategory>,
    name: Option<String>,
    role: CategoryRole,
    color: CategoryColor,
}

migrate_struct!(Category => current::reports::Category { id, parent_id, builtin, name, role, color });

/// Declares the frozen [`BuiltinCategory`] and its migration from one list.
macro_rules! builtin_categories {
    ($($variant:ident),* $(,)?) => {
        #[derive(Deserialize)]
        pub(super) enum BuiltinCategory {
            $($variant),*
        }

        use current::reports::BuiltinCategory as CurrentBuiltinCategory;
        migrate_unit_enum!(BuiltinCategory => CurrentBuiltinCategory { $($variant),* });
    };
}

builtin_categories! {
    Income, Salary, Benefits, InterestDividends, Refunds, OtherIncome, Housing, RentMortgage, EnergyUtilities,
    InternetPhone, BroadcastingFee, Household, Groceries, Supermarket, Drugstore, EatingOut, Mobility, FuelCharging,
    PublicTransport, Car, TaxiSharing, Insurance, Health, Pharmacy, Doctors, Shopping, Clothing, Electronics,
    OnlineShopping, Subscriptions, Leisure, SportHobbies, Travel, CultureEvents, ChildrenFamily, Education, Cash,
    GiftsDonations, TaxesFees, Taxes, BankFees, SavingsInvestments, Other, Transfers, OwnAccounts,
    CreditCardStatement,
}

#[derive(Deserialize)]
pub(super) enum CategoryRole {
    Spending,
    Income,
    Saving,
    Excluded,
}

use current::reports::CategoryRole as CurrentCategoryRole;
migrate_unit_enum!(CategoryRole => CurrentCategoryRole { Spending, Income, Saving, Excluded });

#[derive(Deserialize)]
pub(super) enum CategoryColor {
    Blue,
    Teal,
    Green,
    Yellow,
    Orange,
    Red,
    Pink,
    Purple,
    Brown,
    Slate,
}

use current::reports::CategoryColor as CurrentCategoryColor;
migrate_unit_enum!(CategoryColor => CurrentCategoryColor {
    Blue, Teal, Green, Yellow, Orange, Red, Pink, Purple, Brown, Slate,
});

#[derive(Deserialize)]
pub(super) struct CategoryRule {
    id: u64,
    category_id: u64,
    conditions: Vec<RuleCondition>,
    enabled: bool,
}

migrate_struct!(CategoryRule => current::reports::CategoryRule { id, category_id, conditions, enabled });

#[derive(Deserialize)]
pub(super) enum RuleCondition {
    CounterpartyIban(String),
    CreditorId(String),
    MandateReference(String),
    TransactionCode(String),
    CounterpartyIs(String),
    CounterpartyContains(String),
    PurposeContains(String),
    TextContains(String),
    Direction(Direction),
    AmountBetween { min: Money, max: Money },
    Account(u64),
}

impl Migrate for RuleCondition {
    type Current = current::reports::RuleCondition;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::reports::RuleCondition as Current;
        Ok(match self {
            RuleCondition::CounterpartyIban(text) => Current::CounterpartyIban(text),
            RuleCondition::CreditorId(text) => Current::CreditorId(text),
            RuleCondition::MandateReference(text) => Current::MandateReference(text),
            RuleCondition::TransactionCode(text) => Current::TransactionCode(text),
            RuleCondition::CounterpartyIs(text) => Current::CounterpartyIs(text),
            RuleCondition::CounterpartyContains(text) => Current::CounterpartyContains(text),
            RuleCondition::PurposeContains(text) => Current::PurposeContains(text),
            RuleCondition::TextContains(text) => Current::TextContains(text),
            RuleCondition::Direction(direction) => Current::Direction(direction.migrate()?),
            RuleCondition::AmountBetween { min, max } => {
                Current::AmountBetween { min: min.migrate()?, max: max.migrate()? }
            }
            RuleCondition::Account(id) => Current::Account(id),
        })
    }
}

#[derive(Deserialize)]
pub(super) enum Direction {
    In,
    Out,
}

use current::reports::Direction as CurrentDirection;
migrate_unit_enum!(Direction => CurrentDirection { In, Out });

#[derive(Deserialize)]
pub(super) struct Budget {
    id: u64,
    category_id: u64,
    limits: Vec<BudgetLimit>,
    rollover: bool,
}

migrate_struct!(Budget => current::reports::Budget { id, category_id, limits, rollover });

#[derive(Deserialize)]
pub(super) struct BudgetLimit {
    from: Date,
    amount: Money,
}

migrate_struct!(BudgetLimit => current::reports::BudgetLimit { from, amount });

#[derive(Deserialize)]
pub(super) struct ReportSettings {
    period: PeriodMode,
    scope_periods: Vec<ScopePeriod>,
    salary: SalaryChoice,
    disabled_builtin_rules: Vec<String>,
    recurring: Vec<RecurringOverride>,
    manual_recurring: Vec<ManualRecurring>,
    other_accounts: Vec<OtherAccount>,
    rejected_transfers: Vec<PayeeKey>,
}

migrate_struct!(ReportSettings => current::reports::ReportSettings {
    period, scope_periods, salary, disabled_builtin_rules, recurring, manual_recurring, other_accounts,
    rejected_transfers,
});

#[derive(Deserialize)]
pub(super) enum PeriodMode {
    Salary,
    CalendarMonth,
    FixedDay(u8),
}

impl Migrate for PeriodMode {
    type Current = current::reports::PeriodMode;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::reports::PeriodMode as Current;
        Ok(match self {
            PeriodMode::Salary => Current::Salary,
            PeriodMode::CalendarMonth => Current::CalendarMonth,
            PeriodMode::FixedDay(day) => Current::FixedDay(day),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct ScopePeriod {
    owner: PeriodOwner,
    mode: PeriodMode,
}

migrate_struct!(ScopePeriod => current::reports::ScopePeriod { owner, mode });

#[derive(Deserialize)]
pub(super) enum PeriodOwner {
    Group(u64),
    Account(u64),
}

impl Migrate for PeriodOwner {
    type Current = current::reports::PeriodOwner;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::reports::PeriodOwner as Current;
        Ok(match self {
            PeriodOwner::Group(id) => Current::Group(id),
            PeriodOwner::Account(id) => Current::Account(id),
        })
    }
}

#[derive(Deserialize)]
pub(super) enum SalaryChoice {
    Automatic { rejected: Vec<PayerKey> },
    Confirmed(PayerKey),
}

impl Migrate for SalaryChoice {
    type Current = current::reports::SalaryChoice;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::reports::SalaryChoice as Current;
        Ok(match self {
            SalaryChoice::Automatic { rejected } => Current::Automatic { rejected: rejected.migrate()? },
            SalaryChoice::Confirmed(payer) => Current::Confirmed(payer.migrate()?),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct PayerKey {
    iban: Option<String>,
    name: String,
}

migrate_struct!(PayerKey => current::reports::PayerKey { iban, name });

#[derive(Deserialize)]
pub(super) struct RecurringOverride {
    key: SeriesKey,
    decision: RecurringDecision,
}

migrate_struct!(RecurringOverride => current::reports::RecurringOverride { key, decision });

#[derive(Deserialize)]
pub(super) struct SeriesKey {
    payee: PayeeKey,
    direction: Direction,
    amount: Money,
}

migrate_struct!(SeriesKey => current::reports::SeriesKey { payee, direction, amount });

#[derive(Deserialize)]
pub(super) enum PayeeKey {
    Mandate { creditor_id: String, mandate: String },
    Iban(String),
    Name(String),
}

impl Migrate for PayeeKey {
    type Current = current::reports::PayeeKey;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::reports::PayeeKey as Current;
        Ok(match self {
            PayeeKey::Mandate { creditor_id, mandate } => Current::Mandate { creditor_id, mandate },
            PayeeKey::Iban(iban) => Current::Iban(iban),
            PayeeKey::Name(name) => Current::Name(name),
        })
    }
}

#[derive(Deserialize)]
pub(super) enum RecurringDecision {
    NotRecurring,
    Ended { last: Date },
}

impl Migrate for RecurringDecision {
    type Current = current::reports::RecurringDecision;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::reports::RecurringDecision as Current;
        Ok(match self {
            RecurringDecision::NotRecurring => Current::NotRecurring,
            RecurringDecision::Ended { last } => Current::Ended { last: last.migrate()? },
        })
    }
}

#[derive(Deserialize)]
pub(super) struct ManualRecurring {
    key: SeriesKey,
    cadence: Cadence,
    next: Option<Date>,
    transaction: u64,
}

migrate_struct!(ManualRecurring => current::reports::ManualRecurring { key, cadence, next, transaction });

#[derive(Deserialize)]
pub(super) enum Cadence {
    Weekly,
    BiWeekly,
    Monthly,
    BiMonthly,
    Quarterly,
    HalfYearly,
    Yearly,
}

use current::reports::Cadence as CurrentCadence;
migrate_unit_enum!(Cadence => CurrentCadence { Weekly, BiWeekly, Monthly, BiMonthly, Quarterly, HalfYearly, Yearly });

#[derive(Deserialize)]
pub(super) struct OtherAccount {
    id: u64,
    name: String,
    iban: String,
    kind: OtherAccountKind,
}

migrate_struct!(OtherAccount => current::reports::OtherAccount { id, name, iban, kind });

#[derive(Deserialize)]
pub(super) enum OtherAccountKind {
    Savings,
    Everyday,
}

use current::reports::OtherAccountKind as CurrentOtherAccountKind;
migrate_unit_enum!(OtherAccountKind => CurrentOtherAccountKind { Savings, Everyday });

// Bank connections.

#[derive(Deserialize)]
pub(super) struct BankConnection {
    id: u64,
    name: String,
    kind: ConnectionKind,
    backend: BackendId,
    backend_ref: Option<String>,
    last_sync: Option<Timestamp>,
    pin: PinStorage,
    tracked_orders: Vec<TrackedOrder>,
    settled_orders: Vec<String>,
}

migrate_struct!(BankConnection => current::BankConnection {
    id, name, kind, backend, backend_ref, last_sync, pin, tracked_orders, settled_orders,
});

#[derive(Deserialize)]
pub(super) enum ConnectionKind {
    FinTsPinTan(FinTsPinTan),
}

impl Migrate for ConnectionKind {
    type Current = current::ConnectionKind;
    fn migrate(self) -> Result<current::ConnectionKind, Invalid> {
        Ok(match self {
            ConnectionKind::FinTsPinTan(login) => current::ConnectionKind::FinTsPinTan(login.migrate()?),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct FinTsPinTan {
    bank_code: String,
    bic: Option<String>,
    server_url: String,
    user_id: String,
    customer_id: Option<String>,
    tan_method: Option<FinTsTanMethod>,
    tan_medium: Option<String>,
}

migrate_struct!(FinTsPinTan => current::FinTsPinTan {
    bank_code, bic, server_url, user_id, customer_id, tan_method, tan_medium,
});

#[derive(Deserialize)]
pub(super) struct FinTsTanMethod {
    function: u32,
    name: Option<String>,
}

migrate_struct!(FinTsTanMethod => current::FinTsTanMethod { function, name });

#[derive(Deserialize)]
pub(super) enum PinStorage {
    Off,
    Pending,
    Stored(LoginSecret),
}

impl Migrate for PinStorage {
    type Current = current::PinStorage;
    fn migrate(self) -> Result<current::PinStorage, Invalid> {
        Ok(match self {
            PinStorage::Off => current::PinStorage::Off,
            PinStorage::Pending => current::PinStorage::Pending,
            PinStorage::Stored(pin) => current::PinStorage::Stored(pin.migrate()?),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct TrackedOrder {
    entry: String,
    order_ref: Option<u64>,
    status: TrackedStatus,
    recorded_at: Timestamp,
}

migrate_struct!(TrackedOrder => current::TrackedOrder { entry, order_ref, status, recorded_at });

#[derive(Deserialize)]
pub(super) enum TrackedStatus {
    Accepted,
    InDoubt(DoubtReason),
}

impl Migrate for TrackedStatus {
    type Current = current::TrackedStatus;
    fn migrate(self) -> Result<current::TrackedStatus, Invalid> {
        Ok(match self {
            TrackedStatus::Accepted => current::TrackedStatus::Accepted,
            TrackedStatus::InDoubt(reason) => current::TrackedStatus::InDoubt(reason.migrate()?),
        })
    }
}

#[derive(Deserialize)]
pub(super) enum DoubtReason {
    NoAnswer,
    UnreadableAnswer,
    AnswerOpen,
    StatusUnknown,
    ChallengeDropped,
    Interrupted,
    Other,
}

use current::DoubtReason as CurrentDoubtReason;
migrate_unit_enum!(DoubtReason => CurrentDoubtReason {
    NoAnswer, UnreadableAnswer, AnswerOpen, StatusUnknown, ChallengeDropped, Interrupted, Other,
});

#[derive(Deserialize)]
pub(super) struct AccountLink {
    account_id: u64,
    connection_id: u64,
    backend_ref: Option<String>,
    iban: Option<String>,
    account_number: Option<String>,
    sub_account_id: Option<String>,
    last_sync: Option<Timestamp>,
    synced_through: Option<Date>,
    services: Option<AccountServices>,
}

impl Migrate for AccountLink {
    type Current = current::AccountLink;
    fn migrate(self) -> Result<current::AccountLink, Invalid> {
        Ok(current::AccountLink {
            account_id: self.account_id,
            connection_id: self.connection_id,
            backend_ref: self.backend_ref,
            iban: self.iban,
            account_number: self.account_number,
            sub_account_id: self.sub_account_id,
            last_sync: self.last_sync.migrate()?,
            synced_through: self.synced_through.migrate()?,
            services: self.services.migrate()?,
            depot_synced_through: None,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct AccountServices {
    balance: Availability,
    transactions: Availability,
    statements: Availability,
    transfers: Availability,
    instant_transfers: Availability,
    scheduled_transfers: Availability,
    standing_orders: Availability,
    standing_order_changes: Availability,
    standing_order_change_rules: Option<StandingOrderChangeRules>,
    payee_verification: Availability,
    scheduled_transfer_lead_days: Option<LeadDays>,
    standing_order_lead_days: Option<LeadDays>,
    standing_order_dated_changes: Option<LeadDays>,
    standing_order_dated_deletions: Option<LeadDays>,
    retention_days: Option<u16>,
}

impl Migrate for AccountServices {
    type Current = current::AccountServices;
    fn migrate(self) -> Result<current::AccountServices, Invalid> {
        Ok(current::AccountServices {
            balance: self.balance.migrate()?,
            transactions: self.transactions.migrate()?,
            statements: self.statements.migrate()?,
            transfers: self.transfers.migrate()?,
            instant_transfers: self.instant_transfers.migrate()?,
            scheduled_transfers: self.scheduled_transfers.migrate()?,
            standing_orders: self.standing_orders.migrate()?,
            standing_order_changes: self.standing_order_changes.migrate()?,
            standing_order_change_rules: self.standing_order_change_rules.migrate()?,
            payee_verification: self.payee_verification.migrate()?,
            scheduled_transfer_lead_days: self.scheduled_transfer_lead_days.migrate()?,
            standing_order_lead_days: self.standing_order_lead_days.migrate()?,
            standing_order_dated_changes: self.standing_order_dated_changes.migrate()?,
            standing_order_dated_deletions: self.standing_order_dated_deletions.migrate()?,
            retention_days: self.retention_days,
            // Harmless until the bank's next report says: holdings are only
            // asked for of depots, which version 1 didn't have.
            holdings: current::Availability::BankDecides,
            holdings_tan_required: false,
            depot_movements: current::Availability::BankDecides,
        })
    }
}

#[derive(Deserialize)]
pub(super) enum Availability {
    Offered,
    NotOffered,
    BankDecides,
}

use current::Availability as CurrentAvailability;
migrate_unit_enum!(Availability => CurrentAvailability { Offered, NotOffered, BankDecides });

#[derive(Deserialize)]
pub(super) struct StandingOrderChangeRules {
    payee_name: bool,
    payee_account: bool,
    amount: bool,
    purpose: bool,
    first_execution: bool,
    period: bool,
    cycle: bool,
    execution_day: bool,
    last_execution: bool,
}

migrate_struct!(StandingOrderChangeRules => current::StandingOrderChangeRules {
    payee_name, payee_account, amount, purpose, first_execution, period, cycle, execution_day, last_execution,
});

#[derive(Deserialize)]
pub(super) struct LeadDays {
    min: u16,
    max: u16,
}

migrate_struct!(LeadDays => current::LeadDays { min, max });

#[derive(Deserialize)]
pub(super) struct BackendState {
    backend: BackendId,
    login: String,
    format: u32,
    #[serde(with = "kontofux_model::exact_bytes")]
    data: Vec<u8>,
    captured_at: Timestamp,
}

impl Migrate for BackendState {
    type Current = current::BackendState;
    fn migrate(self) -> Result<current::BackendState, Invalid> {
        Ok(current::BackendState {
            backend: self.backend.migrate()?,
            login: self.login,
            format: self.format,
            data: self.data,
            captured_at: self.captured_at.migrate()?,
        })
    }
}

// Payments.

#[derive(Deserialize)]
pub(super) struct PaymentOrder {
    id: u64,
    account_id: u64,
    kind: PaymentOrderKind,
    payee_name: String,
    payee_iban: String,
    payee_bic: Option<String>,
    amount: Money,
    purpose: String,
    end_to_end_reference: String,
    requested_execution_date: Option<Date>,
    payee_verification: Option<PayeeVerification>,
    payee_warning_accepted: bool,
    instant_status: Option<InstantStatus>,
    matched_transaction_id: Option<u64>,
    created_at: Timestamp,
    history: Vec<PaymentOrderEvent>,
}

impl Migrate for PaymentOrder {
    type Current = current::PaymentOrder;
    fn migrate(self) -> Result<current::PaymentOrder, Invalid> {
        let stored = crate::payments::StoredPaymentOrder {
            id: self.id,
            account_id: self.account_id,
            kind: self.kind.migrate()?,
            payee_name: self.payee_name,
            payee_iban: self.payee_iban,
            payee_bic: self.payee_bic,
            amount: self.amount.migrate()?,
            purpose: self.purpose,
            end_to_end_reference: self.end_to_end_reference,
            requested_execution_date: self.requested_execution_date.migrate()?,
            payee_verification: self.payee_verification.migrate()?,
            payee_warning_accepted: self.payee_warning_accepted,
            instant_status: self.instant_status.migrate()?,
            matched_transaction_id: self.matched_transaction_id,
            created_at: self.created_at.migrate()?,
            history: self.history.migrate()?,
        };
        // The same invariants version 1 checked when decoding.
        current::PaymentOrder::try_from(stored).map_err(|_| Invalid)
    }
}

#[derive(Deserialize)]
pub(super) enum PaymentOrderKind {
    Transfer,
    InstantTransfer,
    StandingOrder(StandingOrderSchedule),
    StandingOrderChange { held: HeldStandingOrder, schedule: StandingOrderSchedule, effective: Option<Date> },
    StandingOrderSuspension { held: HeldStandingOrder, suspension: StandingOrderSuspension },
    StandingOrderDeletion { held: HeldStandingOrder, effective: Option<Date> },
    ScheduledTransferChange { held: HeldTransfer },
    ScheduledTransferDeletion { held: HeldTransfer },
}

impl Migrate for PaymentOrderKind {
    type Current = current::PaymentOrderKind;
    fn migrate(self) -> Result<current::PaymentOrderKind, Invalid> {
        use current::PaymentOrderKind as Current;
        Ok(match self {
            PaymentOrderKind::Transfer => Current::Transfer,
            PaymentOrderKind::InstantTransfer => Current::InstantTransfer,
            PaymentOrderKind::StandingOrder(schedule) => Current::StandingOrder(schedule.migrate()?),
            PaymentOrderKind::StandingOrderChange { held, schedule, effective } => Current::StandingOrderChange {
                held: held.migrate()?,
                schedule: schedule.migrate()?,
                effective: effective.migrate()?,
            },
            PaymentOrderKind::StandingOrderSuspension { held, suspension } => {
                Current::StandingOrderSuspension { held: held.migrate()?, suspension: suspension.migrate()? }
            }
            PaymentOrderKind::StandingOrderDeletion { held, effective } => {
                Current::StandingOrderDeletion { held: held.migrate()?, effective: effective.migrate()? }
            }
            PaymentOrderKind::ScheduledTransferChange { held } => {
                Current::ScheduledTransferChange { held: held.migrate()? }
            }
            PaymentOrderKind::ScheduledTransferDeletion { held } => {
                Current::ScheduledTransferDeletion { held: held.migrate()? }
            }
        })
    }
}

#[derive(Deserialize)]
pub(super) struct StandingOrderSchedule {
    period: StandingOrderPeriod,
    cycle: u8,
    execution_day: u8,
    first_execution: Option<Date>,
    last_execution: Option<Date>,
}

migrate_struct!(StandingOrderSchedule => current::StandingOrderSchedule {
    period, cycle, execution_day, first_execution, last_execution,
});

#[derive(Deserialize)]
pub(super) enum StandingOrderPeriod {
    Weekly,
    Monthly,
}

use current::StandingOrderPeriod as CurrentStandingOrderPeriod;
migrate_unit_enum!(StandingOrderPeriod => CurrentStandingOrderPeriod { Weekly, Monthly });

#[derive(Deserialize)]
pub(super) struct HeldPayment {
    payee_name: String,
    payee_iban: String,
    payee_bic: Option<String>,
    amount: Money,
    purpose: String,
    end_to_end_reference: Option<String>,
}

migrate_struct!(HeldPayment => current::HeldPayment {
    payee_name, payee_iban, payee_bic, amount, purpose, end_to_end_reference,
});

#[derive(Deserialize)]
pub(super) struct HeldStandingOrder {
    backend_ref: String,
    payment: HeldPayment,
    schedule: StandingOrderSchedule,
}

migrate_struct!(HeldStandingOrder => current::HeldStandingOrder { backend_ref, payment, schedule });

#[derive(Deserialize)]
pub(super) struct HeldTransfer {
    backend_ref: String,
    payment: HeldPayment,
    execution_date: Date,
}

migrate_struct!(HeldTransfer => current::HeldTransfer { backend_ref, payment, execution_date });

#[derive(Deserialize)]
pub(super) enum StandingOrderSuspension {
    Executions(u8),
    Until(Date),
}

impl Migrate for StandingOrderSuspension {
    type Current = current::StandingOrderSuspension;
    fn migrate(self) -> Result<current::StandingOrderSuspension, Invalid> {
        use current::StandingOrderSuspension as Current;
        Ok(match self {
            StandingOrderSuspension::Executions(count) => Current::Executions(count),
            StandingOrderSuspension::Until(date) => Current::Until(date.migrate()?),
        })
    }
}

#[derive(Deserialize)]
pub(super) enum PayeeVerification {
    Match,
    CloseMatch { suggested_name: Option<String> },
    NoMatch,
    NotPossible,
    NoDeviationReported,
}

impl Migrate for PayeeVerification {
    type Current = current::PayeeVerification;
    fn migrate(self) -> Result<current::PayeeVerification, Invalid> {
        use current::PayeeVerification as Current;
        Ok(match self {
            PayeeVerification::Match => Current::Match,
            PayeeVerification::CloseMatch { suggested_name } => Current::CloseMatch { suggested_name },
            PayeeVerification::NoMatch => Current::NoMatch,
            PayeeVerification::NotPossible => Current::NotPossible,
            PayeeVerification::NoDeviationReported => Current::NoDeviationReported,
        })
    }
}

#[derive(Deserialize)]
pub(super) enum InstantStatus {
    Executed,
    InProcess,
    Failed,
}

use current::InstantStatus as CurrentInstantStatus;
migrate_unit_enum!(InstantStatus => CurrentInstantStatus { Executed, InProcess, Failed });

#[derive(Deserialize)]
pub(super) struct PaymentOrderEvent {
    at: Timestamp,
    state: PaymentOrderState,
}

migrate_struct!(PaymentOrderEvent => current::PaymentOrderEvent { at, state });

#[derive(Deserialize)]
pub(super) enum PaymentOrderState {
    Draft,
    Validated,
    Sending,
    Accepted,
    Rejected { reason: Option<String> },
    NotSent { reason: NotSentReason, bank_message: Option<String> },
    Unknown,
    Cancelled,
}

impl Migrate for PaymentOrderState {
    type Current = current::PaymentOrderState;
    fn migrate(self) -> Result<current::PaymentOrderState, Invalid> {
        use current::PaymentOrderState as Current;
        Ok(match self {
            PaymentOrderState::Draft => Current::Draft,
            PaymentOrderState::Validated => Current::Validated,
            PaymentOrderState::Sending => Current::Sending,
            PaymentOrderState::Accepted => Current::Accepted,
            PaymentOrderState::Rejected { reason } => Current::Rejected { reason },
            PaymentOrderState::NotSent { reason, bank_message } => {
                Current::NotSent { reason: reason.migrate()?, bank_message }
            }
            PaymentOrderState::Unknown => Current::Unknown,
            PaymentOrderState::Cancelled => Current::Cancelled,
        })
    }
}

#[derive(Deserialize)]
pub(super) enum NotSentReason {
    NotStarted,
    Network,
    Security,
    BadCredentials,
    AccessBlocked,
    Refused,
    Cancelled,
    Stale,
    OrdersUnsettled,
    Other,
}

use current::NotSentReason as CurrentNotSentReason;
migrate_unit_enum!(NotSentReason => CurrentNotSentReason {
    NotStarted, Network, Security, BadCredentials, AccessBlocked, Refused, Cancelled, Stale, OrdersUnsettled, Other,
});

// Attachments.

#[derive(Deserialize)]
pub(super) struct Attachment {
    id: u64,
    kind: AttachmentKind,
    account_id: Option<u64>,
    transaction_id: Option<u64>,
    file_name: String,
    media_type: String,
    size: u64,
    content_hash: [u8; 32],
    blob_id: BlobId,
    blob_key: BlobKey,
    statement: Option<StatementInfo>,
    created_at: Timestamp,
}

migrate_struct!(Attachment => current::Attachment {
    id, kind, account_id, transaction_id, file_name, media_type, size, content_hash, blob_id, blob_key, statement,
    created_at,
});

#[derive(Deserialize)]
pub(super) enum AttachmentKind {
    BankStatement,
    Receipt,
    Other,
}

use current::AttachmentKind as CurrentAttachmentKind;
migrate_unit_enum!(AttachmentKind => CurrentAttachmentKind { BankStatement, Receipt, Other });

#[derive(Deserialize)]
pub(super) struct BlobId([u8; 16]);

impl Migrate for BlobId {
    type Current = current::BlobId;
    fn migrate(self) -> Result<current::BlobId, Invalid> {
        Ok(current::BlobId(self.0))
    }
}

#[derive(Deserialize)]
pub(super) struct StatementInfo {
    year: Option<i32>,
    number: Option<u32>,
    period_start: Option<Date>,
    period_end: Option<Date>,
    viewed: bool,
}

migrate_struct!(StatementInfo => current::StatementInfo { year, number, period_start, period_end, viewed });
