/* schema/v4.rs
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

// Schema version 4 (totals of groups, automatic statements), written by
// Kontofux 0.0.7: frozen. Never edit these types but for the ones their
// migration produces (see docs/architecture.md, "Schema versioning and
// migration policy"); `tests/fixtures/db-v4-sample.kfxdb` guards them.
// Version 3 (`super::v3`) migrates to these types, so every older database
// passes through here.
//
// Every type the version 4 database encodes is copied here, self-contained,
// in its version 4 shape and field order, `Deserialize` only; the fields are
// visible to `super` so that `v3` can build them. Value types with their own
// encoding are frozen as their wire form (a `Date` as its parts, `Money` as
// minor units and a currency code, a `Decimal` as mantissa and scale, an
// ISIN or WKN as its text), unchecked: `v5::migrate` checks them. The two
// secrets (a remembered PIN, an attachment's key) are decoded straight into
// the current wiping types, so they are never held in plain memory; so is
// `BankExtras`, whose encoding has rules of its own.
//
// `migrate` turns a version 4 database into a version 5 one (`super::v5`),
// field by field, which `v5::migrate` takes on to the current version; what
// version 5 added starts empty or switched off, and nothing existing changes
// meaning:
// - `ConnectionKind` gained `Plugin`, `ImportFormat` gained `Csv`, `Qif`,
//   `Ofx` and `Spreadsheet` (appended: no stored value changes);
// - `Account` gained `same_as` (none: no account is a copy of another);
// - `AccountLink` gained `source_start` (none: every link is its account's
//   first source);
// - `TransactionProvenance` gained `import_batch` (none: no import before
//   0.0.8 was recorded);
// - `IdCounters` gained `import_batch` and `import_profile` (0), `Database`
//   gained `import_batches`, `import_profiles` (both empty) and `plugins`
//   (plugins not allowed, nothing approved, no key trusted).

use serde::{Deserialize, Deserializer};
use zeroize::Zeroize;

use super::v5 as next;
use crate::error::DatabaseError;

/// Decodes a version 4 payload and migrates it to the current schema,
/// through version 5.
pub(super) fn decode(plaintext: &[u8]) -> Result<crate::Database, DatabaseError> {
    let database: Database = super::decode_exact(plaintext)?;
    migrate_to_current(database)
}

/// The current database holding everything `database` holds, through
/// version 5. Pure; fails only for values version 4 couldn't hold either
/// (an invalid date, currency, backend id, decimal, ISIN or WKN, a payment
/// order without history).
pub(super) fn migrate_to_current(database: Database) -> Result<crate::Database, DatabaseError> {
    super::v5::migrate(migrate(database))
}

/// The version 5 database holding everything `database` holds. Pure and
/// infallible: version 5 only added to version 4. Its values are checked
/// when `v5::migrate` takes them on.
fn migrate(database: Database) -> next::Database {
    database.migrate()
}

/// Turns a frozen version 4 value into the version 5 one.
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

/// A struct copied field by field; `new` lists the fields version 5 added
/// and what they start with.
macro_rules! migrate_struct {
    ($from:ident => $($to:ident)::+ { $($field:ident),* $(,)? } $(new { $($new:ident: $value:expr),* $(,)? })?) => {
        impl Migrate for $from {
            type Next = $($to)::+;
            fn migrate(self) -> Self::Next {
                $($to)::+ { $($field: self.$field.migrate(),)* $($($new: $value),*)? }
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
    pub(super) year: i32,
    pub(super) month: u32,
    pub(super) day: u32,
}

impl Migrate for Date {
    type Next = next::Date;
    fn migrate(self) -> next::Date {
        next::Date { year: self.year, month: self.month, day: self.day }
    }
}

#[derive(Deserialize)]
pub(super) struct Timestamp(pub(super) i64);

impl Migrate for Timestamp {
    type Next = next::Timestamp;
    fn migrate(self) -> next::Timestamp {
        next::Timestamp(self.0)
    }
}

/// A three-letter code.
#[derive(Deserialize)]
pub(super) struct Currency(pub(super) String);

impl Migrate for Currency {
    type Next = next::Currency;
    fn migrate(self) -> next::Currency {
        next::Currency(self.0)
    }
}

#[derive(Deserialize)]
pub(super) struct Money {
    pub(super) minor: i64,
    pub(super) currency: Currency,
}

impl Migrate for Money {
    type Next = next::Money;
    fn migrate(self) -> next::Money {
        next::Money { minor: self.minor, currency: self.currency.migrate() }
    }
}

#[derive(Deserialize)]
pub(super) struct BackendId(pub(super) String);

impl Migrate for BackendId {
    type Next = next::BackendId;
    fn migrate(self) -> next::BackendId {
        next::BackendId(self.0)
    }
}

/// `kontofux_model::Decimal` (its `DecimalParts`).
#[derive(Deserialize)]
pub(super) struct Decimal {
    pub(super) mantissa: i64,
    pub(super) scale: u8,
}

impl Migrate for Decimal {
    type Next = next::Decimal;
    fn migrate(self) -> next::Decimal {
        next::Decimal { mantissa: self.mantissa, scale: self.scale }
    }
}

/// An ISIN as its text.
#[derive(Deserialize)]
pub(super) struct Isin(pub(super) String);

impl Migrate for Isin {
    type Next = next::Isin;
    fn migrate(self) -> next::Isin {
        next::Isin(self.0)
    }
}

/// A WKN as its text.
#[derive(Deserialize)]
pub(super) struct Wkn(pub(super) String);

impl Migrate for Wkn {
    type Next = next::Wkn;
    fn migrate(self) -> next::Wkn {
        next::Wkn(self.0)
    }
}

/// A remembered PIN: a string, wrapped (and so wiped) at once.
pub(super) struct LoginSecret(pub(super) crate::LoginSecret);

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
pub(super) struct BlobKey(pub(super) crate::BlobKey);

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
    pub(super) account_groups: Vec<AccountGroup>,
    pub(super) transactions: Vec<Transaction>,
    pub(super) categories: Vec<Category>,
    pub(super) category_rules: Vec<CategoryRule>,
    pub(super) budgets: Vec<Budget>,
    pub(super) report_settings: ReportSettings,
    pub(super) bank_connections: Vec<BankConnection>,
    pub(super) account_links: Vec<AccountLink>,
    pub(super) payment_orders: Vec<PaymentOrder>,
    pub(super) attachments: Vec<Attachment>,
    pub(super) backend_states: Vec<BackendState>,
    pub(super) dismissed_bookings: Vec<DismissedBooking>,
    pub(super) next_ids: IdCounters,
    pub(super) securities: Vec<Security>,
    pub(super) depot_settings: Vec<DepotSettings>,
    pub(super) depot_snapshots: Vec<DepotSnapshot>,
    pub(super) security_entries: Vec<SecurityEntry>,
    pub(super) contacts: Vec<Contact>,
    pub(super) statement_records: Vec<StatementRecord>,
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
            securities: self.securities.migrate(),
            depot_settings: self.depot_settings.migrate(),
            depot_snapshots: self.depot_snapshots.migrate(),
            security_entries: self.security_entries.migrate(),
            contacts: self.contacts.migrate(),
            statement_records: self.statement_records.migrate(),
            import_batches: Vec::new(),
            import_profiles: Vec::new(),
            plugins: next::PluginRegistry { allowed: false, approvals: Vec::new(), trusted_keys: Vec::new() },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct IdCounters {
    pub(super) account: u64,
    pub(super) group: u64,
    pub(super) transaction: u64,
    pub(super) attachment: u64,
    pub(super) payment_order: u64,
    pub(super) bank_connection: u64,
    pub(super) category: u64,
    pub(super) rule: u64,
    pub(super) budget: u64,
    pub(super) other_account: u64,
    pub(super) security: u64,
    pub(super) security_entry: u64,
    pub(super) contact: u64,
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
            security: self.security,
            security_entry: self.security_entry,
            contact: self.contact,
            import_batch: 0,
            import_profile: 0,
        }
    }
}

/// What a bank said beyond the fields, decoded straight into the current
/// type: its encoding is a list of keys and values of fixed shapes, and only
/// a new schema version may change the shapes (`kontofux_model::extras`). One
/// that does freezes today's shapes here.
#[derive(Deserialize)]
pub(super) struct BankExtras(pub(super) crate::BankExtras);

impl Migrate for BankExtras {
    type Next = next::BankExtras;
    fn migrate(self) -> next::BankExtras {
        next::BankExtras(self.0)
    }
}

// Accounts.

#[derive(Deserialize)]
pub(super) struct AccountGroup {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) accounts: Vec<Account>,
    pub(super) show_total: bool,
}

migrate_struct!(AccountGroup => next::AccountGroup { id, name, accounts, show_total });

#[derive(Deserialize)]
pub(super) struct Account {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) account_type: AccountType,
    pub(super) balance: Money,
    pub(super) available_balance: Option<Money>,
    pub(super) owner: Option<String>,
    pub(super) iban: Option<String>,
    pub(super) bic: Option<String>,
    pub(super) account_number: Option<String>,
    pub(super) bank_code: Option<String>,
    pub(super) comment: Option<String>,
    pub(super) balance_date: Option<Date>,
    pub(super) reference: ReferenceChoice,
    pub(super) extras: BankExtras,
}

migrate_struct!(Account => next::Account {
    id, name, account_type, balance, available_balance, owner, iban, bic, account_number, bank_code, comment,
    balance_date, reference, extras,
} new { same_as: None });

#[derive(Deserialize)]
pub(super) enum ReferenceChoice {
    Unset,
    Cleared,
    Account(u64),
}

impl Migrate for ReferenceChoice {
    type Next = next::ReferenceChoice;
    fn migrate(self) -> Self::Next {
        use next::ReferenceChoice as Next;
        match self {
            ReferenceChoice::Unset => Next::Unset,
            ReferenceChoice::Cleared => Next::Cleared,
            ReferenceChoice::Account(id) => Next::Account(id),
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
    Depot,
}

use next::AccountType as NextAccountType;
migrate_unit_enum!(AccountType => NextAccountType {
    Checking, Savings, CreditCard, Cash, Loan, Investment, Depot,
});

// Transactions.

#[derive(Deserialize)]
pub(super) struct Transaction {
    pub(super) id: u64,
    pub(super) account_id: u64,
    pub(super) counterparty: String,
    pub(super) purpose: String,
    pub(super) amount: Money,
    pub(super) booking_date: Date,
    pub(super) value_date: Option<Date>,
    pub(super) status: BookingStatus,
    pub(super) counterparty_iban: Option<String>,
    pub(super) counterparty_bic: Option<String>,
    pub(super) category_id: Option<u64>,
    pub(super) transfer: Option<TransferMark>,
    pub(super) comment: Option<String>,
    pub(super) checkmark: bool,
    pub(super) mandate_reference: Option<String>,
    pub(super) creditor_id: Option<String>,
    pub(super) end_to_end_reference: Option<String>,
    pub(super) customer_reference: Option<String>,
    pub(super) purpose_code: Option<String>,
    pub(super) transaction_code: Option<String>,
    pub(super) booking_key: Option<String>,
    pub(super) booking_text: Option<String>,
    pub(super) text_key_extension: Option<String>,
    pub(super) primanota_number: Option<String>,
    pub(super) batch_reference: Option<String>,
    pub(super) return_reason: Option<String>,
    pub(super) extras: BankExtras,
    pub(super) provenance: TransactionProvenance,
}

migrate_struct!(Transaction => next::Transaction {
    id, account_id, counterparty, purpose, amount, booking_date, value_date, status, counterparty_iban,
    counterparty_bic, category_id, transfer, comment, checkmark, mandate_reference, creditor_id,
    end_to_end_reference, customer_reference, purpose_code, transaction_code, booking_key, booking_text,
    text_key_extension, primanota_number, batch_reference, return_reason, provenance, extras,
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
    pub(super) source: TransactionSource,
    pub(super) bank_ref: Option<String>,
    pub(super) external_id: Option<String>,
    pub(super) fingerprint: Option<TransactionFingerprint>,
    pub(super) origin_account_id: Option<u64>,
}

migrate_struct!(TransactionProvenance => next::TransactionProvenance {
    source, bank_ref, external_id, fingerprint, origin_account_id,
} new { import_batch: None });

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
    pub(super) key: FingerprintKey,
    pub(super) occurrence: u32,
}

migrate_struct!(TransactionFingerprint => next::TransactionFingerprint { key, occurrence });

#[derive(Deserialize)]
pub(super) struct FingerprintKey {
    pub(super) scheme: FingerprintScheme,
    pub(super) digest: [u8; 16],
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
    pub(super) account_id: u64,
    pub(super) booking_date: Date,
    pub(super) amount: Money,
    pub(super) booked: bool,
    pub(super) bank_ref: Option<String>,
    pub(super) fingerprint: Option<TransactionFingerprint>,
    pub(super) source: TransactionSource,
    pub(super) cross_keys: Vec<String>,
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
    pub(super) id: u64,
    pub(super) parent_id: Option<u64>,
    pub(super) builtin: Option<BuiltinCategory>,
    pub(super) name: Option<String>,
    pub(super) role: CategoryRole,
    pub(super) color: CategoryColor,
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
    pub(super) id: u64,
    pub(super) category_id: u64,
    pub(super) conditions: Vec<RuleCondition>,
    pub(super) enabled: bool,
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
    pub(super) id: u64,
    pub(super) category_id: u64,
    pub(super) limits: Vec<BudgetLimit>,
    pub(super) rollover: bool,
}

migrate_struct!(Budget => next::Budget { id, category_id, limits, rollover });

#[derive(Deserialize)]
pub(super) struct BudgetLimit {
    pub(super) from: Date,
    pub(super) amount: Money,
}

migrate_struct!(BudgetLimit => next::BudgetLimit { from, amount });

#[derive(Deserialize)]
pub(super) struct ReportSettings {
    pub(super) period: PeriodMode,
    pub(super) scope_periods: Vec<ScopePeriod>,
    pub(super) salary: SalaryChoice,
    pub(super) disabled_builtin_rules: Vec<String>,
    pub(super) recurring: Vec<RecurringOverride>,
    pub(super) manual_recurring: Vec<ManualRecurring>,
    pub(super) other_accounts: Vec<OtherAccount>,
    pub(super) rejected_transfers: Vec<PayeeKey>,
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
    pub(super) owner: PeriodOwner,
    pub(super) mode: PeriodMode,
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
    pub(super) iban: Option<String>,
    pub(super) name: String,
}

migrate_struct!(PayerKey => next::PayerKey { iban, name });

#[derive(Deserialize)]
pub(super) struct RecurringOverride {
    pub(super) key: SeriesKey,
    pub(super) decision: RecurringDecision,
}

migrate_struct!(RecurringOverride => next::RecurringOverride { key, decision });

#[derive(Deserialize)]
pub(super) struct SeriesKey {
    pub(super) payee: PayeeKey,
    pub(super) direction: Direction,
    pub(super) amount: Money,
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
    pub(super) key: SeriesKey,
    pub(super) cadence: Cadence,
    pub(super) next: Option<Date>,
    pub(super) transaction: u64,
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
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) iban: String,
    pub(super) kind: OtherAccountKind,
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
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) kind: ConnectionKind,
    pub(super) backend: BackendId,
    pub(super) backend_ref: Option<String>,
    pub(super) last_sync: Option<Timestamp>,
    pub(super) pin: PinStorage,
    pub(super) tracked_orders: Vec<TrackedOrder>,
    pub(super) settled_orders: Vec<String>,
    pub(super) extras: BankExtras,
}

migrate_struct!(BankConnection => next::BankConnection {
    id, name, kind, backend, backend_ref, last_sync, pin, tracked_orders, settled_orders, extras,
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
    pub(super) bank_code: String,
    pub(super) bic: Option<String>,
    pub(super) server_url: String,
    pub(super) user_id: String,
    pub(super) customer_id: Option<String>,
    pub(super) tan_method: Option<FinTsTanMethod>,
    pub(super) tan_medium: Option<String>,
}

migrate_struct!(FinTsPinTan => next::FinTsPinTan {
    bank_code, bic, server_url, user_id, customer_id, tan_method, tan_medium,
});

#[derive(Deserialize)]
pub(super) struct FinTsTanMethod {
    pub(super) function: u32,
    pub(super) name: Option<String>,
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
    pub(super) entry: String,
    pub(super) order_ref: Option<u64>,
    pub(super) status: TrackedStatus,
    pub(super) recorded_at: Timestamp,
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
    pub(super) account_id: u64,
    pub(super) connection_id: u64,
    pub(super) backend_ref: Option<String>,
    pub(super) iban: Option<String>,
    pub(super) account_number: Option<String>,
    pub(super) sub_account_id: Option<String>,
    pub(super) last_sync: Option<Timestamp>,
    pub(super) synced_through: Option<Date>,
    pub(super) services: Option<AccountServices>,
    pub(super) depot_synced_through: Option<Date>,
    pub(super) backfill_due: bool,
    pub(super) statement_fetch: StatementFetch,
}

migrate_struct!(AccountLink => next::AccountLink {
    account_id, connection_id, backend_ref, iban, account_number, sub_account_id, last_sync, synced_through,
    services, depot_synced_through, backfill_due, statement_fetch,
} new { source_start: None });

#[derive(Deserialize)]
pub(super) struct StatementFetch {
    pub(super) schedule: Option<StatementSchedule>,
    pub(super) last: Option<StatementAttempt>,
    pub(super) failed_days: u8,
}

migrate_struct!(StatementFetch => next::StatementFetch { schedule, last, failed_days });

#[derive(Deserialize)]
pub(super) enum StatementSchedule {
    EveryDays(u8),
    Weekly(Weekday),
    Monthly(u8),
}

impl Migrate for StatementSchedule {
    type Next = next::StatementSchedule;
    fn migrate(self) -> next::StatementSchedule {
        use next::StatementSchedule as Next;
        match self {
            StatementSchedule::EveryDays(days) => Next::EveryDays(days),
            StatementSchedule::Weekly(day) => Next::Weekly(day.migrate()),
            StatementSchedule::Monthly(day) => Next::Monthly(day),
        }
    }
}

#[derive(Deserialize)]
pub(super) enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

use next::Weekday as NextWeekday;
migrate_unit_enum!(Weekday => NextWeekday { Monday, Tuesday, Wednesday, Thursday, Friday, Saturday, Sunday });

#[derive(Deserialize)]
pub(super) struct StatementAttempt {
    pub(super) day: Date,
    pub(super) outcome: StatementOutcome,
}

migrate_struct!(StatementAttempt => next::StatementAttempt { day, outcome });

#[derive(Deserialize)]
pub(super) enum StatementOutcome {
    Done,
    Failed,
    NeedsTan,
    Declined,
}

use next::StatementOutcome as NextStatementOutcome;
migrate_unit_enum!(StatementOutcome => NextStatementOutcome { Done, Failed, NeedsTan, Declined });
#[derive(Deserialize)]
pub(super) struct AccountServices {
    pub(super) balance: Availability,
    pub(super) transactions: Availability,
    pub(super) statements: Availability,
    pub(super) transfers: Availability,
    pub(super) instant_transfers: Availability,
    pub(super) scheduled_transfers: Availability,
    pub(super) standing_orders: Availability,
    pub(super) standing_order_changes: Availability,
    pub(super) standing_order_change_rules: Option<StandingOrderChangeRules>,
    pub(super) payee_verification: Availability,
    pub(super) scheduled_transfer_lead_days: Option<LeadDays>,
    pub(super) standing_order_lead_days: Option<LeadDays>,
    pub(super) standing_order_dated_changes: Option<LeadDays>,
    pub(super) standing_order_dated_deletions: Option<LeadDays>,
    pub(super) retention_days: Option<u16>,
    pub(super) holdings: Availability,
    pub(super) holdings_tan_required: bool,
    pub(super) depot_movements: Availability,
    pub(super) statements_tan_required: bool,
}

migrate_struct!(AccountServices => next::AccountServices {
    balance, transactions, statements, transfers, instant_transfers, scheduled_transfers, standing_orders,
    standing_order_changes, standing_order_change_rules, payee_verification, scheduled_transfer_lead_days,
    standing_order_lead_days, standing_order_dated_changes, standing_order_dated_deletions, retention_days, holdings,
    holdings_tan_required, depot_movements, statements_tan_required,
});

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
    pub(super) payee_name: bool,
    pub(super) payee_account: bool,
    pub(super) amount: bool,
    pub(super) purpose: bool,
    pub(super) first_execution: bool,
    pub(super) period: bool,
    pub(super) cycle: bool,
    pub(super) execution_day: bool,
    pub(super) last_execution: bool,
}

migrate_struct!(StandingOrderChangeRules => next::StandingOrderChangeRules {
    payee_name, payee_account, amount, purpose, first_execution, period, cycle, execution_day, last_execution,
});

#[derive(Deserialize)]
pub(super) struct LeadDays {
    pub(super) min: u16,
    pub(super) max: u16,
}

migrate_struct!(LeadDays => next::LeadDays { min, max });

#[derive(Deserialize)]
pub(super) struct BackendState {
    pub(super) backend: BackendId,
    pub(super) login: String,
    pub(super) format: u32,
    #[serde(with = "kontofux_model::exact_bytes")]
    pub(super) data: Vec<u8>,
    pub(super) captured_at: Timestamp,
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
    pub(super) id: u64,
    pub(super) account_id: u64,
    pub(super) kind: PaymentOrderKind,
    pub(super) payee_name: String,
    pub(super) payee_iban: String,
    pub(super) payee_bic: Option<String>,
    pub(super) amount: Money,
    pub(super) purpose: String,
    pub(super) end_to_end_reference: String,
    pub(super) requested_execution_date: Option<Date>,
    pub(super) payee_verification: Option<PayeeVerification>,
    pub(super) payee_warning_accepted: bool,
    pub(super) instant_status: Option<InstantStatus>,
    pub(super) matched_transaction_id: Option<u64>,
    pub(super) created_at: Timestamp,
    pub(super) history: Vec<PaymentOrderEvent>,
    pub(super) extras: BankExtras,
}

impl Migrate for PaymentOrder {
    type Next = next::PaymentOrder;
    fn migrate(self) -> next::PaymentOrder {
        next::PaymentOrder {
            id: self.id,
            account_id: self.account_id,
            kind: self.kind.migrate(),
            payee_name: self.payee_name,
            payee_iban: self.payee_iban,
            payee_bic: self.payee_bic,
            amount: self.amount.migrate(),
            purpose: self.purpose,
            end_to_end_reference: self.end_to_end_reference,
            requested_execution_date: self.requested_execution_date.migrate(),
            payee_verification: self.payee_verification.migrate(),
            payee_warning_accepted: self.payee_warning_accepted,
            instant_status: self.instant_status.migrate(),
            matched_transaction_id: self.matched_transaction_id,
            created_at: self.created_at.migrate(),
            history: self.history.migrate(),
            extras: self.extras.migrate(),
        }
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
    pub(super) period: StandingOrderPeriod,
    pub(super) cycle: u8,
    pub(super) execution_day: u8,
    pub(super) first_execution: Option<Date>,
    pub(super) last_execution: Option<Date>,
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
    pub(super) payee_name: String,
    pub(super) payee_iban: String,
    pub(super) payee_bic: Option<String>,
    pub(super) amount: Money,
    pub(super) purpose: String,
    pub(super) end_to_end_reference: Option<String>,
}

migrate_struct!(HeldPayment => next::HeldPayment {
    payee_name, payee_iban, payee_bic, amount, purpose, end_to_end_reference,
});

#[derive(Deserialize)]
pub(super) struct HeldStandingOrder {
    pub(super) backend_ref: String,
    pub(super) payment: HeldPayment,
    pub(super) schedule: StandingOrderSchedule,
}

migrate_struct!(HeldStandingOrder => next::HeldStandingOrder { backend_ref, payment, schedule });

#[derive(Deserialize)]
pub(super) struct HeldTransfer {
    pub(super) backend_ref: String,
    pub(super) payment: HeldPayment,
    pub(super) execution_date: Date,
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
    pub(super) at: Timestamp,
    pub(super) state: PaymentOrderState,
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
    pub(super) id: u64,
    pub(super) kind: AttachmentKind,
    pub(super) account_id: Option<u64>,
    pub(super) transaction_id: Option<u64>,
    pub(super) file_name: String,
    pub(super) media_type: String,
    pub(super) size: u64,
    pub(super) content_hash: [u8; 32],
    pub(super) blob_id: BlobId,
    pub(super) blob_key: BlobKey,
    pub(super) statement: Option<StatementInfo>,
    pub(super) created_at: Timestamp,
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
pub(super) struct BlobId(pub(super) [u8; 16]);

impl Migrate for BlobId {
    type Next = next::BlobId;
    fn migrate(self) -> next::BlobId {
        next::BlobId(self.0)
    }
}

#[derive(Deserialize)]
pub(super) struct StatementInfo {
    pub(super) year: Option<i32>,
    pub(super) number: Option<u32>,
    pub(super) period_start: Option<Date>,
    pub(super) period_end: Option<Date>,
    pub(super) viewed: bool,
    pub(super) extras: BankExtras,
}

migrate_struct!(StatementInfo => next::StatementInfo {
    year, number, period_start, period_end, viewed, extras,
});

#[derive(Deserialize)]
pub(super) struct StatementRecord {
    pub(super) account_id: u64,
    pub(super) day: Date,
    pub(super) extras: BankExtras,
}

migrate_struct!(StatementRecord => next::StatementRecord { account_id, day, extras });

// The address book.

#[derive(Deserialize)]
pub(super) struct Contact {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) iban: String,
    pub(super) bic: Option<String>,
    pub(super) purpose: Option<String>,
    pub(super) note: Option<String>,
}

migrate_struct!(Contact => next::Contact { id, name, iban, bic, purpose, note });

// Securities accounts.

#[derive(Deserialize)]
pub(super) enum QuantityKind {
    Units,
    FaceAmount(Currency),
}

impl Migrate for QuantityKind {
    type Next = next::QuantityKind;
    fn migrate(self) -> next::QuantityKind {
        match self {
            QuantityKind::Units => next::QuantityKind::Units,
            QuantityKind::FaceAmount(currency) => next::QuantityKind::FaceAmount(currency.migrate()),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Quantity {
    pub(super) kind: QuantityKind,
    pub(super) value: Decimal,
}

migrate_struct!(Quantity => next::Quantity { kind, value });

#[derive(Deserialize)]
pub(super) enum PriceUnit {
    PerUnit(Currency),
    PercentOfFace,
}

impl Migrate for PriceUnit {
    type Next = next::PriceUnit;
    fn migrate(self) -> next::PriceUnit {
        match self {
            PriceUnit::PerUnit(currency) => next::PriceUnit::PerUnit(currency.migrate()),
            PriceUnit::PercentOfFace => next::PriceUnit::PercentOfFace,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct SecurityPrice {
    pub(super) value: Decimal,
    pub(super) unit: PriceUnit,
}

migrate_struct!(SecurityPrice => next::SecurityPrice { value, unit });

#[derive(Deserialize)]
pub(super) struct Security {
    pub(super) id: u64,
    pub(super) isin: Option<Isin>,
    pub(super) wkn: Option<Wkn>,
    pub(super) name: String,
    pub(super) currency: Option<Currency>,
    pub(super) quantity_kind: QuantityKind,
    pub(super) kind: SecurityKind,
    pub(super) kind_source: KindSource,
    pub(super) bank_type_code: Option<String>,
    pub(super) extras: BankExtras,
}

migrate_struct!(Security => next::Security {
    id, isin, wkn, name, currency, quantity_kind, kind, kind_source, bank_type_code, extras,
});

#[derive(Deserialize)]
pub(super) enum SecurityKind {
    Unknown,
    Stock,
    Etf,
    Fund,
    Bond,
    Certificate,
    Warrant,
    Etc,
    Other,
}

use next::SecurityKind as NextSecurityKind;
migrate_unit_enum!(SecurityKind => NextSecurityKind {
    Unknown, Stock, Etf, Fund, Bond, Certificate, Warrant, Etc, Other,
});

#[derive(Deserialize)]
pub(super) enum KindSource {
    Guessed,
    Bank,
    User,
}

use next::KindSource as NextKindSource;
migrate_unit_enum!(KindSource => NextKindSource { Guessed, Bank, User });

#[derive(Deserialize)]
pub(super) struct DepotSettings {
    pub(super) account_id: u64,
    pub(super) dividends: Vec<DividendLink>,
    pub(super) rejected_payments: Vec<u64>,
}

migrate_struct!(DepotSettings => next::DepotSettings { account_id, dividends, rejected_payments });

#[derive(Deserialize)]
pub(super) struct DividendLink {
    pub(super) transaction_id: u64,
    pub(super) security_id: u64,
}

migrate_struct!(DividendLink => next::DividendLink { transaction_id, security_id });

#[derive(Deserialize)]
pub(super) enum SnapshotSource {
    Bank,
    Manual,
}

use next::SnapshotSource as NextSnapshotSource;
migrate_unit_enum!(SnapshotSource => NextSnapshotSource { Bank, Manual });

#[derive(Deserialize)]
pub(super) struct DepotSnapshot {
    pub(super) account_id: u64,
    pub(super) as_of: Date,
    pub(super) as_of_minutes: Option<u16>,
    pub(super) source: SnapshotSource,
    pub(super) total: Option<Money>,
    pub(super) incomplete: bool,
    pub(super) positions: Vec<SnapshotPosition>,
    pub(super) extras: BankExtras,
}

migrate_struct!(DepotSnapshot => next::DepotSnapshot {
    account_id, as_of, as_of_minutes, source, total, incomplete, positions, extras,
});

#[derive(Deserialize)]
pub(super) struct SnapshotPosition {
    pub(super) security_id: u64,
    pub(super) quantity: Quantity,
    pub(super) price: Option<SecurityPrice>,
    pub(super) price_date: Option<Date>,
    pub(super) value: Option<Money>,
    pub(super) bank_cost_price: Option<SecurityPrice>,
    pub(super) bank_purchase_date: Option<Date>,
    pub(super) extras: BankExtras,
}

migrate_struct!(SnapshotPosition => next::SnapshotPosition {
    security_id, quantity, price, price_date, value, bank_cost_price, bank_purchase_date, extras,
});

#[derive(Deserialize)]
pub(super) struct SecurityEntry {
    pub(super) id: u64,
    pub(super) account_id: u64,
    pub(super) security_id: u64,
    pub(super) date: Date,
    pub(super) settlement_date: Option<Date>,
    pub(super) kind: EntryKind,
    pub(super) payment: PaymentLink,
    pub(super) source: EntrySource,
    pub(super) state: EntryState,
    pub(super) note: Option<String>,
    pub(super) extras: BankExtras,
}

migrate_struct!(SecurityEntry => next::SecurityEntry {
    id, account_id, security_id, date, settlement_date, kind, payment, source, state, note, extras,
});

#[derive(Deserialize)]
pub(super) enum PaymentLink {
    Open,
    Matched(u64),
    Chosen(u64),
    Removed,
}

impl Migrate for PaymentLink {
    type Next = next::PaymentLink;
    fn migrate(self) -> Self::Next {
        use next::PaymentLink as Next;
        match self {
            PaymentLink::Open => Next::Open,
            PaymentLink::Matched(id) => Next::Matched(id),
            PaymentLink::Chosen(id) => Next::Chosen(id),
            PaymentLink::Removed => Next::Removed,
        }
    }
}

#[derive(Deserialize)]
pub(super) enum EntryKind {
    Buy(Trade),
    Sell(Trade),
    TransferIn { quantity: Quantity, cost: Option<Money> },
    TransferOut { quantity: Quantity },
    Split { new: u32, old: u32 },
}

impl Migrate for EntryKind {
    type Next = next::EntryKind;
    fn migrate(self) -> Self::Next {
        use next::EntryKind as Next;
        match self {
            EntryKind::Buy(trade) => Next::Buy(trade.migrate()),
            EntryKind::Sell(trade) => Next::Sell(trade.migrate()),
            EntryKind::TransferIn { quantity, cost } => {
                Next::TransferIn { quantity: quantity.migrate(), cost: cost.migrate() }
            }
            EntryKind::TransferOut { quantity } => Next::TransferOut { quantity: quantity.migrate() },
            EntryKind::Split { new, old } => Next::Split { new, old },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Trade {
    pub(super) quantity: Quantity,
    pub(super) price: Option<SecurityPrice>,
    pub(super) settlement: Option<Money>,
    pub(super) fees: Option<Money>,
    pub(super) taxes: Option<Money>,
}

migrate_struct!(Trade => next::Trade { quantity, price, settlement, fees, taxes });

#[derive(Deserialize)]
pub(super) enum EntrySource {
    Manual,
    Bank { key: [u8; 16], occurrence: u32 },
}

impl Migrate for EntrySource {
    type Next = next::EntrySource;
    fn migrate(self) -> Self::Next {
        use next::EntrySource as Next;
        match self {
            EntrySource::Manual => Next::Manual,
            EntrySource::Bank { key, occurrence } => Next::Bank { key, occurrence },
        }
    }
}

#[derive(Deserialize)]
pub(super) enum EntryState {
    Counted,
    Excluded,
    Reversed,
}

use next::EntryState as NextEntryState;
migrate_unit_enum!(EntryState => NextEntryState { Counted, Excluded, Reversed });

#[cfg(test)]
mod tests {
    use std::mem::discriminant;

    use super::*;

    /// The version 4 fixture holds only some kinds: every byte the frozen
    /// enum reads must become version 5's kind of the same byte, which
    /// `v5` takes on to the current one (and tests that).
    #[test]
    fn every_frozen_security_kind_becomes_the_kind_of_its_byte() {
        for byte in 0u8..9 {
            let frozen: SecurityKind = postcard::from_bytes(&[byte]).unwrap();
            let next: next::SecurityKind = postcard::from_bytes(&[byte]).unwrap();
            assert_eq!(discriminant(&frozen.migrate()), discriminant(&next), "byte {byte}");
        }
        assert!(postcard::from_bytes::<SecurityKind>(&[9]).is_err());
    }

    /// Likewise the weekdays, of which the fixture holds one.
    #[test]
    fn every_frozen_weekday_becomes_the_day_of_its_byte() {
        for byte in 0u8..7 {
            let frozen: Weekday = postcard::from_bytes(&[byte]).unwrap();
            let next: next::Weekday = postcard::from_bytes(&[byte]).unwrap();
            assert_eq!(discriminant(&frozen.migrate()), discriminant(&next), "byte {byte}");
        }
        assert!(postcard::from_bytes::<Weekday>(&[7]).is_err());
    }
}
