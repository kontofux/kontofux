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
// `Money` as minor units and a currency code). The two secrets (a
// remembered PIN, an attachment's key) are decoded straight into the
// current wiping types, so they are never held in plain memory.
//
// `migrate` turns a version 1 database into a version 2 one (`super::v2`),
// field by field, which `v2` takes on through versions 3 and 4 (`super::v4`,
// which checks the values) to the current version. What version 2 added
// starts empty or as the bank's default:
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

use super::v2 as next;
use crate::error::DatabaseError;

/// Decodes a version 1 payload and migrates it to the current schema,
/// through versions 2 to 4.
pub(super) fn decode(plaintext: &[u8]) -> Result<crate::Database, DatabaseError> {
    let database: Database = super::decode_exact(plaintext)?;
    super::v2::migrate_to_current(migrate(database))
}

/// The version 2 database holding everything `database` holds. Pure and
/// infallible: version 2 only added to version 1. Its values are checked
/// when `v4::migrate` takes them on.
pub(super) fn migrate(database: Database) -> next::Database {
    database.migrate()
}

/// Turns a frozen version 1 value into the version 2 one.
trait Migrate {
    type Next;
    fn migrate(self) -> Self::Next;
}

/// Values whose type and encoding are the same in both versions.
macro_rules! unchanged {
    ($($type:ty),* $(,)?) => {
        $(impl Migrate for $type {
            type Next = $type;
            fn migrate(self) -> $type {
                self
            }
        })*
    };
}

unchanged!(bool, u8, u16, u32, u64, i32, i64, String, [u8; 16], [u8; 32]);

impl<T: Migrate> Migrate for Option<T> {
    type Next = Option<T::Next>;
    fn migrate(self) -> Self::Next {
        self.map(Migrate::migrate)
    }
}

impl<T: Migrate> Migrate for Vec<T> {
    type Next = Vec<T::Next>;
    fn migrate(self) -> Self::Next {
        self.into_iter().map(Migrate::migrate).collect()
    }
}

/// A struct copied field by field.
macro_rules! migrate_struct {
    ($from:ident => $($to:ident)::+ { $($field:ident),* $(,)? }) => {
        impl Migrate for $from {
            type Next = $($to)::+;
            fn migrate(self) -> Self::Next {
                $($to)::+ { $($field: self.$field.migrate()),* }
            }
        }
    };
}

/// An enum of unit variants, copied variant by variant.
macro_rules! migrate_unit_enum {
    ($from:ident => $to:ident { $($variant:ident),* $(,)? }) => {
        impl Migrate for $from {
            type Next = $to;
            fn migrate(self) -> $to {
                match self {
                    $($from::$variant => $to::$variant),*
                }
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
    type Next = next::Date;
    fn migrate(self) -> next::Date {
        next::Date { year: self.year, month: self.month, day: self.day }
    }
}

#[derive(Deserialize)]
pub(super) struct Timestamp(i64);

impl Migrate for Timestamp {
    type Next = next::Timestamp;
    fn migrate(self) -> next::Timestamp {
        next::Timestamp(self.0)
    }
}

/// A three-letter code.
#[derive(Deserialize)]
pub(super) struct Currency(String);

impl Migrate for Currency {
    type Next = next::Currency;
    fn migrate(self) -> next::Currency {
        next::Currency(self.0)
    }
}

#[derive(Deserialize)]
pub(super) struct Money {
    minor: i64,
    currency: Currency,
}

migrate_struct!(Money => next::Money { minor, currency });

#[derive(Deserialize)]
pub(super) struct BackendId(String);

impl Migrate for BackendId {
    type Next = next::BackendId;
    fn migrate(self) -> next::BackendId {
        next::BackendId(self.0)
    }
}

/// A remembered PIN: a string, wrapped (and so wiped) at once.
pub(super) struct LoginSecret(crate::LoginSecret);

impl<'de> Deserialize<'de> for LoginSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `String`'s visitor allocates exactly once.
        let text = String::deserialize(deserializer)?;
        crate::LoginSecret::new(text).map(LoginSecret).map_err(serde::de::Error::custom)
    }
}

impl Migrate for LoginSecret {
    type Next = next::LoginSecret;
    fn migrate(self) -> next::LoginSecret {
        next::LoginSecret(self.0)
    }
}

/// An attachment's key: 32 bytes, wrapped (and so wiped) at once.
pub(super) struct BlobKey(crate::BlobKey);

impl<'de> Deserialize<'de> for BlobKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut bytes = <[u8; 32]>::deserialize(deserializer)?;
        let key = crate::BlobKey::from_bytes(&bytes);
        bytes.zeroize();
        Ok(BlobKey(key))
    }
}

impl Migrate for BlobKey {
    type Next = next::BlobKey;
    fn migrate(self) -> next::BlobKey {
        next::BlobKey(self.0)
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
    type Next = next::Database;
    fn migrate(self) -> next::Database {
        next::Database {
            account_groups: self.account_groups.migrate(),
            transactions: self.transactions.migrate(),
            categories: self.categories.migrate(),
            category_rules: self.category_rules.migrate(),
            budgets: self.budgets.migrate(),
            report_settings: self.report_settings.migrate(),
            bank_connections: self.bank_connections.migrate(),
            account_links: self.account_links.migrate(),
            payment_orders: self.payment_orders.migrate(),
            attachments: self.attachments.migrate(),
            backend_states: self.backend_states.migrate(),
            dismissed_bookings: self.dismissed_bookings.migrate(),
            next_ids: self.next_ids.migrate(),
            securities: Vec::new(),
            depot_settings: Vec::new(),
            depot_snapshots: Vec::new(),
            security_entries: Vec::new(),
        }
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
    type Next = next::IdCounters;
    fn migrate(self) -> next::IdCounters {
        next::IdCounters {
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
        }
    }
}

// Accounts.

#[derive(Deserialize)]
pub(super) struct AccountGroup {
    id: u64,
    name: String,
    accounts: Vec<Account>,
}

migrate_struct!(AccountGroup => next::AccountGroup { id, name, accounts });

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
    type Next = next::Account;
    fn migrate(self) -> next::Account {
        next::Account {
            id: self.id,
            name: self.name,
            account_type: self.account_type.migrate(),
            balance: self.balance.migrate(),
            available_balance: self.available_balance.migrate(),
            owner: self.owner,
            iban: self.iban,
            bic: self.bic,
            account_number: self.account_number,
            bank_code: self.bank_code,
            comment: self.comment,
            balance_date: self.balance_date.migrate(),
            reference: next::ReferenceChoice::Unset,
        }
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

use next::AccountType as NextAccountType;
migrate_unit_enum!(AccountType => NextAccountType { Checking, Savings, CreditCard, Cash, Loan, Investment });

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

migrate_struct!(Transaction => next::Transaction {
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

use next::BookingStatus as NextBookingStatus;
migrate_unit_enum!(BookingStatus => NextBookingStatus { Booked, Pending, Future });

#[derive(Deserialize)]
pub(super) struct TransactionProvenance {
    source: TransactionSource,
    bank_ref: Option<String>,
    external_id: Option<String>,
    fingerprint: Option<TransactionFingerprint>,
    origin_account_id: Option<u64>,
}

migrate_struct!(TransactionProvenance => next::TransactionProvenance {
    source, bank_ref, external_id, fingerprint, origin_account_id,
});

#[derive(Deserialize)]
pub(super) enum TransactionSource {
    Manual,
    FileImport(ImportFormat),
    BankSync { connection_id: u64 },
}

impl Migrate for TransactionSource {
    type Next = next::TransactionSource;
    fn migrate(self) -> next::TransactionSource {
        match self {
            TransactionSource::Manual => next::TransactionSource::Manual,
            TransactionSource::FileImport(format) => next::TransactionSource::FileImport(format.migrate()),
            TransactionSource::BankSync { connection_id } => next::TransactionSource::BankSync { connection_id },
        }
    }
}

#[derive(Deserialize)]
pub(super) enum ImportFormat {
    Camt,
    Mt940,
}

use next::ImportFormat as NextImportFormat;
migrate_unit_enum!(ImportFormat => NextImportFormat { Camt, Mt940 });

#[derive(Deserialize)]
pub(super) struct TransactionFingerprint {
    key: FingerprintKey,
    occurrence: u32,
}

migrate_struct!(TransactionFingerprint => next::TransactionFingerprint { key, occurrence });

#[derive(Deserialize)]
pub(super) struct FingerprintKey {
    scheme: FingerprintScheme,
    digest: [u8; 16],
}

migrate_struct!(FingerprintKey => next::FingerprintKey { scheme, digest });

#[derive(Deserialize)]
pub(super) enum FingerprintScheme {
    V1,
}

use next::FingerprintScheme as NextFingerprintScheme;
migrate_unit_enum!(FingerprintScheme => NextFingerprintScheme { V1 });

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

migrate_struct!(DismissedBooking => next::DismissedBooking {
    account_id, booking_date, amount, booked, bank_ref, fingerprint, source, cross_keys,
});

// Categories, rules, budgets and report settings.

#[derive(Deserialize)]
pub(super) enum TransferMark {
    Transfer,
    NotTransfer,
}

use next::TransferMark as NextTransferMark;
migrate_unit_enum!(TransferMark => NextTransferMark { Transfer, NotTransfer });

#[derive(Deserialize)]
pub(super) struct Category {
    id: u64,
    parent_id: Option<u64>,
    builtin: Option<BuiltinCategory>,
    name: Option<String>,
    role: CategoryRole,
    color: CategoryColor,
}

migrate_struct!(Category => next::Category { id, parent_id, builtin, name, role, color });

/// Declares the frozen [`BuiltinCategory`] and its migration from one list.
macro_rules! builtin_categories {
    ($($variant:ident),* $(,)?) => {
        #[derive(Deserialize)]
        pub(super) enum BuiltinCategory {
            $($variant),*
        }

        use next::BuiltinCategory as NextBuiltinCategory;
        migrate_unit_enum!(BuiltinCategory => NextBuiltinCategory { $($variant),* });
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

use next::CategoryRole as NextCategoryRole;
migrate_unit_enum!(CategoryRole => NextCategoryRole { Spending, Income, Saving, Excluded });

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

use next::CategoryColor as NextCategoryColor;
migrate_unit_enum!(CategoryColor => NextCategoryColor {
    Blue, Teal, Green, Yellow, Orange, Red, Pink, Purple, Brown, Slate,
});

#[derive(Deserialize)]
pub(super) struct CategoryRule {
    id: u64,
    category_id: u64,
    conditions: Vec<RuleCondition>,
    enabled: bool,
}

migrate_struct!(CategoryRule => next::CategoryRule { id, category_id, conditions, enabled });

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
    type Next = next::RuleCondition;
    fn migrate(self) -> Self::Next {
        use next::RuleCondition as Next;
        match self {
            RuleCondition::CounterpartyIban(text) => Next::CounterpartyIban(text),
            RuleCondition::CreditorId(text) => Next::CreditorId(text),
            RuleCondition::MandateReference(text) => Next::MandateReference(text),
            RuleCondition::TransactionCode(text) => Next::TransactionCode(text),
            RuleCondition::CounterpartyIs(text) => Next::CounterpartyIs(text),
            RuleCondition::CounterpartyContains(text) => Next::CounterpartyContains(text),
            RuleCondition::PurposeContains(text) => Next::PurposeContains(text),
            RuleCondition::TextContains(text) => Next::TextContains(text),
            RuleCondition::Direction(direction) => Next::Direction(direction.migrate()),
            RuleCondition::AmountBetween { min, max } => Next::AmountBetween { min: min.migrate(), max: max.migrate() },
            RuleCondition::Account(id) => Next::Account(id),
        }
    }
}

#[derive(Deserialize)]
pub(super) enum Direction {
    In,
    Out,
}

use next::Direction as NextDirection;
migrate_unit_enum!(Direction => NextDirection { In, Out });

#[derive(Deserialize)]
pub(super) struct Budget {
    id: u64,
    category_id: u64,
    limits: Vec<BudgetLimit>,
    rollover: bool,
}

migrate_struct!(Budget => next::Budget { id, category_id, limits, rollover });

#[derive(Deserialize)]
pub(super) struct BudgetLimit {
    from: Date,
    amount: Money,
}

migrate_struct!(BudgetLimit => next::BudgetLimit { from, amount });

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

migrate_struct!(ReportSettings => next::ReportSettings {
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
    type Next = next::PeriodMode;
    fn migrate(self) -> Self::Next {
        use next::PeriodMode as Next;
        match self {
            PeriodMode::Salary => Next::Salary,
            PeriodMode::CalendarMonth => Next::CalendarMonth,
            PeriodMode::FixedDay(day) => Next::FixedDay(day),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ScopePeriod {
    owner: PeriodOwner,
    mode: PeriodMode,
}

migrate_struct!(ScopePeriod => next::ScopePeriod { owner, mode });

#[derive(Deserialize)]
pub(super) enum PeriodOwner {
    Group(u64),
    Account(u64),
}

impl Migrate for PeriodOwner {
    type Next = next::PeriodOwner;
    fn migrate(self) -> Self::Next {
        use next::PeriodOwner as Next;
        match self {
            PeriodOwner::Group(id) => Next::Group(id),
            PeriodOwner::Account(id) => Next::Account(id),
        }
    }
}

#[derive(Deserialize)]
pub(super) enum SalaryChoice {
    Automatic { rejected: Vec<PayerKey> },
    Confirmed(PayerKey),
}

impl Migrate for SalaryChoice {
    type Next = next::SalaryChoice;
    fn migrate(self) -> Self::Next {
        use next::SalaryChoice as Next;
        match self {
            SalaryChoice::Automatic { rejected } => Next::Automatic { rejected: rejected.migrate() },
            SalaryChoice::Confirmed(payer) => Next::Confirmed(payer.migrate()),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct PayerKey {
    iban: Option<String>,
    name: String,
}

migrate_struct!(PayerKey => next::PayerKey { iban, name });

#[derive(Deserialize)]
pub(super) struct RecurringOverride {
    key: SeriesKey,
    decision: RecurringDecision,
}

migrate_struct!(RecurringOverride => next::RecurringOverride { key, decision });

#[derive(Deserialize)]
pub(super) struct SeriesKey {
    payee: PayeeKey,
    direction: Direction,
    amount: Money,
}

migrate_struct!(SeriesKey => next::SeriesKey { payee, direction, amount });

#[derive(Deserialize)]
pub(super) enum PayeeKey {
    Mandate { creditor_id: String, mandate: String },
    Iban(String),
    Name(String),
}

impl Migrate for PayeeKey {
    type Next = next::PayeeKey;
    fn migrate(self) -> Self::Next {
        use next::PayeeKey as Next;
        match self {
            PayeeKey::Mandate { creditor_id, mandate } => Next::Mandate { creditor_id, mandate },
            PayeeKey::Iban(iban) => Next::Iban(iban),
            PayeeKey::Name(name) => Next::Name(name),
        }
    }
}

#[derive(Deserialize)]
pub(super) enum RecurringDecision {
    NotRecurring,
    Ended { last: Date },
}

impl Migrate for RecurringDecision {
    type Next = next::RecurringDecision;
    fn migrate(self) -> Self::Next {
        use next::RecurringDecision as Next;
        match self {
            RecurringDecision::NotRecurring => Next::NotRecurring,
            RecurringDecision::Ended { last } => Next::Ended { last: last.migrate() },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ManualRecurring {
    key: SeriesKey,
    cadence: Cadence,
    next: Option<Date>,
    transaction: u64,
}

migrate_struct!(ManualRecurring => next::ManualRecurring { key, cadence, next, transaction });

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

use next::Cadence as NextCadence;
migrate_unit_enum!(Cadence => NextCadence { Weekly, BiWeekly, Monthly, BiMonthly, Quarterly, HalfYearly, Yearly });

#[derive(Deserialize)]
pub(super) struct OtherAccount {
    id: u64,
    name: String,
    iban: String,
    kind: OtherAccountKind,
}

migrate_struct!(OtherAccount => next::OtherAccount { id, name, iban, kind });

#[derive(Deserialize)]
pub(super) enum OtherAccountKind {
    Savings,
    Everyday,
}

use next::OtherAccountKind as NextOtherAccountKind;
migrate_unit_enum!(OtherAccountKind => NextOtherAccountKind { Savings, Everyday });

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

migrate_struct!(BankConnection => next::BankConnection {
    id, name, kind, backend, backend_ref, last_sync, pin, tracked_orders, settled_orders,
});

#[derive(Deserialize)]
pub(super) enum ConnectionKind {
    FinTsPinTan(FinTsPinTan),
}

impl Migrate for ConnectionKind {
    type Next = next::ConnectionKind;
    fn migrate(self) -> next::ConnectionKind {
        match self {
            ConnectionKind::FinTsPinTan(login) => next::ConnectionKind::FinTsPinTan(login.migrate()),
        }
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

migrate_struct!(FinTsPinTan => next::FinTsPinTan {
    bank_code, bic, server_url, user_id, customer_id, tan_method, tan_medium,
});

#[derive(Deserialize)]
pub(super) struct FinTsTanMethod {
    function: u32,
    name: Option<String>,
}

migrate_struct!(FinTsTanMethod => next::FinTsTanMethod { function, name });

#[derive(Deserialize)]
pub(super) enum PinStorage {
    Off,
    Pending,
    Stored(LoginSecret),
}

impl Migrate for PinStorage {
    type Next = next::PinStorage;
    fn migrate(self) -> next::PinStorage {
        match self {
            PinStorage::Off => next::PinStorage::Off,
            PinStorage::Pending => next::PinStorage::Pending,
            PinStorage::Stored(pin) => next::PinStorage::Stored(pin.migrate()),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct TrackedOrder {
    entry: String,
    order_ref: Option<u64>,
    status: TrackedStatus,
    recorded_at: Timestamp,
}

migrate_struct!(TrackedOrder => next::TrackedOrder { entry, order_ref, status, recorded_at });

#[derive(Deserialize)]
pub(super) enum TrackedStatus {
    Accepted,
    InDoubt(DoubtReason),
}

impl Migrate for TrackedStatus {
    type Next = next::TrackedStatus;
    fn migrate(self) -> next::TrackedStatus {
        match self {
            TrackedStatus::Accepted => next::TrackedStatus::Accepted,
            TrackedStatus::InDoubt(reason) => next::TrackedStatus::InDoubt(reason.migrate()),
        }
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

use next::DoubtReason as NextDoubtReason;
migrate_unit_enum!(DoubtReason => NextDoubtReason {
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
    type Next = next::AccountLink;
    fn migrate(self) -> next::AccountLink {
        next::AccountLink {
            account_id: self.account_id,
            connection_id: self.connection_id,
            backend_ref: self.backend_ref,
            iban: self.iban,
            account_number: self.account_number,
            sub_account_id: self.sub_account_id,
            last_sync: self.last_sync.migrate(),
            synced_through: self.synced_through.migrate(),
            services: self.services.migrate(),
            depot_synced_through: None,
        }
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
    type Next = next::AccountServices;
    fn migrate(self) -> next::AccountServices {
        next::AccountServices {
            balance: self.balance.migrate(),
            transactions: self.transactions.migrate(),
            statements: self.statements.migrate(),
            transfers: self.transfers.migrate(),
            instant_transfers: self.instant_transfers.migrate(),
            scheduled_transfers: self.scheduled_transfers.migrate(),
            standing_orders: self.standing_orders.migrate(),
            standing_order_changes: self.standing_order_changes.migrate(),
            standing_order_change_rules: self.standing_order_change_rules.migrate(),
            payee_verification: self.payee_verification.migrate(),
            scheduled_transfer_lead_days: self.scheduled_transfer_lead_days.migrate(),
            standing_order_lead_days: self.standing_order_lead_days.migrate(),
            standing_order_dated_changes: self.standing_order_dated_changes.migrate(),
            standing_order_dated_deletions: self.standing_order_dated_deletions.migrate(),
            retention_days: self.retention_days,
            // Harmless until the bank's next report says: holdings are only
            // asked for of depots, which version 1 didn't have.
            holdings: next::Availability::BankDecides,
            holdings_tan_required: false,
            depot_movements: next::Availability::BankDecides,
        }
    }
}

#[derive(Deserialize)]
pub(super) enum Availability {
    Offered,
    NotOffered,
    BankDecides,
}

use next::Availability as NextAvailability;
migrate_unit_enum!(Availability => NextAvailability { Offered, NotOffered, BankDecides });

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

migrate_struct!(StandingOrderChangeRules => next::StandingOrderChangeRules {
    payee_name, payee_account, amount, purpose, first_execution, period, cycle, execution_day, last_execution,
});

#[derive(Deserialize)]
pub(super) struct LeadDays {
    min: u16,
    max: u16,
}

migrate_struct!(LeadDays => next::LeadDays { min, max });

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
    type Next = next::BackendState;
    fn migrate(self) -> next::BackendState {
        next::BackendState {
            backend: self.backend.migrate(),
            login: self.login,
            format: self.format,
            data: self.data,
            captured_at: self.captured_at.migrate(),
        }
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

migrate_struct!(PaymentOrder => next::PaymentOrder {
    id, account_id, kind, payee_name, payee_iban, payee_bic, amount, purpose, end_to_end_reference,
    requested_execution_date, payee_verification, payee_warning_accepted, instant_status, matched_transaction_id,
    created_at, history,
});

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
    type Next = next::PaymentOrderKind;
    fn migrate(self) -> next::PaymentOrderKind {
        use next::PaymentOrderKind as Next;
        match self {
            PaymentOrderKind::Transfer => Next::Transfer,
            PaymentOrderKind::InstantTransfer => Next::InstantTransfer,
            PaymentOrderKind::StandingOrder(schedule) => Next::StandingOrder(schedule.migrate()),
            PaymentOrderKind::StandingOrderChange { held, schedule, effective } => Next::StandingOrderChange {
                held: held.migrate(),
                schedule: schedule.migrate(),
                effective: effective.migrate(),
            },
            PaymentOrderKind::StandingOrderSuspension { held, suspension } => {
                Next::StandingOrderSuspension { held: held.migrate(), suspension: suspension.migrate() }
            }
            PaymentOrderKind::StandingOrderDeletion { held, effective } => {
                Next::StandingOrderDeletion { held: held.migrate(), effective: effective.migrate() }
            }
            PaymentOrderKind::ScheduledTransferChange { held } => {
                Next::ScheduledTransferChange { held: held.migrate() }
            }
            PaymentOrderKind::ScheduledTransferDeletion { held } => {
                Next::ScheduledTransferDeletion { held: held.migrate() }
            }
        }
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

migrate_struct!(StandingOrderSchedule => next::StandingOrderSchedule {
    period, cycle, execution_day, first_execution, last_execution,
});

#[derive(Deserialize)]
pub(super) enum StandingOrderPeriod {
    Weekly,
    Monthly,
}

use next::StandingOrderPeriod as NextStandingOrderPeriod;
migrate_unit_enum!(StandingOrderPeriod => NextStandingOrderPeriod { Weekly, Monthly });

#[derive(Deserialize)]
pub(super) struct HeldPayment {
    payee_name: String,
    payee_iban: String,
    payee_bic: Option<String>,
    amount: Money,
    purpose: String,
    end_to_end_reference: Option<String>,
}

migrate_struct!(HeldPayment => next::HeldPayment {
    payee_name, payee_iban, payee_bic, amount, purpose, end_to_end_reference,
});

#[derive(Deserialize)]
pub(super) struct HeldStandingOrder {
    backend_ref: String,
    payment: HeldPayment,
    schedule: StandingOrderSchedule,
}

migrate_struct!(HeldStandingOrder => next::HeldStandingOrder { backend_ref, payment, schedule });

#[derive(Deserialize)]
pub(super) struct HeldTransfer {
    backend_ref: String,
    payment: HeldPayment,
    execution_date: Date,
}

migrate_struct!(HeldTransfer => next::HeldTransfer { backend_ref, payment, execution_date });

#[derive(Deserialize)]
pub(super) enum StandingOrderSuspension {
    Executions(u8),
    Until(Date),
}

impl Migrate for StandingOrderSuspension {
    type Next = next::StandingOrderSuspension;
    fn migrate(self) -> next::StandingOrderSuspension {
        use next::StandingOrderSuspension as Next;
        match self {
            StandingOrderSuspension::Executions(count) => Next::Executions(count),
            StandingOrderSuspension::Until(date) => Next::Until(date.migrate()),
        }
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
    type Next = next::PayeeVerification;
    fn migrate(self) -> next::PayeeVerification {
        use next::PayeeVerification as Next;
        match self {
            PayeeVerification::Match => Next::Match,
            PayeeVerification::CloseMatch { suggested_name } => Next::CloseMatch { suggested_name },
            PayeeVerification::NoMatch => Next::NoMatch,
            PayeeVerification::NotPossible => Next::NotPossible,
            PayeeVerification::NoDeviationReported => Next::NoDeviationReported,
        }
    }
}

#[derive(Deserialize)]
pub(super) enum InstantStatus {
    Executed,
    InProcess,
    Failed,
}

use next::InstantStatus as NextInstantStatus;
migrate_unit_enum!(InstantStatus => NextInstantStatus { Executed, InProcess, Failed });

#[derive(Deserialize)]
pub(super) struct PaymentOrderEvent {
    at: Timestamp,
    state: PaymentOrderState,
}

migrate_struct!(PaymentOrderEvent => next::PaymentOrderEvent { at, state });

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
    type Next = next::PaymentOrderState;
    fn migrate(self) -> next::PaymentOrderState {
        use next::PaymentOrderState as Next;
        match self {
            PaymentOrderState::Draft => Next::Draft,
            PaymentOrderState::Validated => Next::Validated,
            PaymentOrderState::Sending => Next::Sending,
            PaymentOrderState::Accepted => Next::Accepted,
            PaymentOrderState::Rejected { reason } => Next::Rejected { reason },
            PaymentOrderState::NotSent { reason, bank_message } => {
                Next::NotSent { reason: reason.migrate(), bank_message }
            }
            PaymentOrderState::Unknown => Next::Unknown,
            PaymentOrderState::Cancelled => Next::Cancelled,
        }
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

use next::NotSentReason as NextNotSentReason;
migrate_unit_enum!(NotSentReason => NextNotSentReason {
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

migrate_struct!(Attachment => next::Attachment {
    id, kind, account_id, transaction_id, file_name, media_type, size, content_hash, blob_id, blob_key, statement,
    created_at,
});

#[derive(Deserialize)]
pub(super) enum AttachmentKind {
    BankStatement,
    Receipt,
    Other,
}

use next::AttachmentKind as NextAttachmentKind;
migrate_unit_enum!(AttachmentKind => NextAttachmentKind { BankStatement, Receipt, Other });

#[derive(Deserialize)]
pub(super) struct BlobId([u8; 16]);

impl Migrate for BlobId {
    type Next = next::BlobId;
    fn migrate(self) -> next::BlobId {
        next::BlobId(self.0)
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

migrate_struct!(StatementInfo => next::StatementInfo { year, number, period_start, period_end, viewed });
