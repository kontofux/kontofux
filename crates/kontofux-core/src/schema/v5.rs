/* schema/v5.rs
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

// Schema version 5 (imports of more formats, plugins), written by Kontofux
// 0.0.8 and 0.0.9: frozen. Never edit these types but for the ones their
// migration produces (see docs/architecture.md, "Schema versioning and
// migration policy"); `tests/fixtures/db-v5-sample.kfxdb` guards them.
// Version 4 (`super::v4`) migrates to these types, so every older database
// passes through here.
//
// Every type the version 5 database encodes is copied here, self-contained,
// in its version 5 shape and field order, `Deserialize` only; the fields are
// visible to `super` so that `v4` can build them. Value types with their own
// encoding are frozen as their wire form (a `Date` as its parts, `Money` as
// minor units and a currency code, a `Decimal` as mantissa and scale, an
// ISIN, a WKN or a plugin's id as its text) and checked when they are
// migrated. The two secrets (a remembered PIN, an attachment's key) are
// decoded straight into the current wiping types, so they are never held in
// plain memory; so is `BankExtras`, whose encoding has rules of its own.
//
// `migrate` turns a version 5 database into the current one, field by
// field; what version 6 added starts empty or not offered, and nothing
// existing changes meaning:
// - `Database` gained `held_orders` (empty: no list was ever read);
// - `PaymentOrderKind` gained `InternalTransfer`, `CollectiveTransfer`,
//   `DirectDebitReturn` and `Other` (appended: no stored value changes);
// - `AccountServices` gained `more` (nothing offered until the bank's next
//   report), `AccountLink` gained `extras` (nothing said), `BankConnection`
//   gained `services` (not reported);
// - `Account` gained `card_payment` (not set);
// - `ManualRecurring` gained `earlier` and `ReportSettings` gained
//   `rejected_continuations` (both empty).

use std::num::NonZeroU64;

use serde::{Deserialize, Deserializer};
use zeroize::Zeroize;

use kontofux_model::{import_profile, plugin};

use crate as current;
use crate::error::{Corruption, DatabaseError};

/// Decodes a version 5 payload and migrates it to the current schema.
pub(super) fn decode(plaintext: &[u8]) -> Result<current::Database, DatabaseError> {
    let database: Database = super::decode_exact(plaintext)?;
    migrate(database)
}

/// The current database holding everything `database` holds. Pure; fails
/// only for values version 5 couldn't hold either (an invalid date,
/// currency, backend id, plugin id or setting, decimal, ISIN or WKN, a
/// payment order without history).
pub(super) fn migrate(database: Database) -> Result<current::Database, DatabaseError> {
    database.migrate().map_err(|Invalid| DatabaseError::Corrupted(Corruption::Encoding))
}

/// A stored value no valid version 5 database holds.
#[derive(Debug)]
pub(super) struct Invalid;

/// Turns a frozen version 5 value into the current one.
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

/// A struct copied field by field; `new` lists the fields version 6 added
/// and what they start with.
macro_rules! migrate_struct {
    ($from:ident => $($to:ident)::+ { $($field:ident),* $(,)? } $(new { $($new:ident: $value:expr),* $(,)? })?) => {
        impl Migrate for $from {
            type Current = $($to)::+;
            fn migrate(self) -> Result<Self::Current, Invalid> {
                Ok($($to)::+ { $($field: self.$field.migrate()?,)* $($($new: $value),*)? })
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
    pub(super) year: i32,
    pub(super) month: u32,
    pub(super) day: u32,
}

impl Migrate for Date {
    type Current = current::Date;
    fn migrate(self) -> Result<current::Date, Invalid> {
        current::Date::new(self.year, self.month, self.day).ok_or(Invalid)
    }
}

#[derive(Deserialize)]
pub(super) struct Timestamp(pub(super) i64);

impl Migrate for Timestamp {
    type Current = current::Timestamp;
    fn migrate(self) -> Result<current::Timestamp, Invalid> {
        Ok(current::Timestamp(self.0))
    }
}

/// A three-letter code.
#[derive(Deserialize)]
pub(super) struct Currency(pub(super) String);

impl Migrate for Currency {
    type Current = current::Currency;
    fn migrate(self) -> Result<current::Currency, Invalid> {
        current::Currency::new(&self.0).map_err(|_| Invalid)
    }
}

#[derive(Deserialize)]
pub(super) struct Money {
    pub(super) minor: i64,
    pub(super) currency: Currency,
}

impl Migrate for Money {
    type Current = current::Money;
    fn migrate(self) -> Result<current::Money, Invalid> {
        Ok(current::Money::from_minor(self.minor, self.currency.migrate()?))
    }
}

#[derive(Deserialize)]
pub(super) struct BackendId(pub(super) String);

impl Migrate for BackendId {
    type Current = current::BackendId;
    fn migrate(self) -> Result<current::BackendId, Invalid> {
        current::BackendId::new(&self.0).map_err(|_| Invalid)
    }
}

/// `kontofux_model::Decimal` (its `DecimalParts`).
#[derive(Deserialize)]
pub(super) struct Decimal {
    pub(super) mantissa: i64,
    pub(super) scale: u8,
}

impl Migrate for Decimal {
    type Current = current::Decimal;
    fn migrate(self) -> Result<current::Decimal, Invalid> {
        current::Decimal::new(self.mantissa, self.scale).map_err(|_| Invalid)
    }
}

/// An ISIN as its text.
#[derive(Deserialize)]
pub(super) struct Isin(pub(super) String);

impl Migrate for Isin {
    type Current = current::Isin;
    fn migrate(self) -> Result<current::Isin, Invalid> {
        current::Isin::new(&self.0).map_err(|_| Invalid)
    }
}

/// A WKN as its text.
#[derive(Deserialize)]
pub(super) struct Wkn(pub(super) String);

impl Migrate for Wkn {
    type Current = current::Wkn;
    fn migrate(self) -> Result<current::Wkn, Invalid> {
        current::Wkn::new(&self.0).map_err(|_| Invalid)
    }
}

/// A remembered PIN: a string, wrapped (and so wiped) at once.
pub(super) struct LoginSecret(pub(super) current::LoginSecret);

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
pub(super) struct BlobKey(pub(super) current::BlobKey);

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
    pub(super) import_batches: Vec<ImportBatch>,
    pub(super) import_profiles: Vec<SavedImportProfile>,
    pub(super) plugins: PluginRegistry,
}

impl Migrate for Database {
    type Current = current::Database;
    fn migrate(self) -> Result<current::Database, Invalid> {
        Ok(current::Database {
            account_groups: self.account_groups.migrate()?,
            transactions: self.transactions.migrate()?.into(),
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
            securities: self.securities.migrate()?,
            depot_settings: self.depot_settings.migrate()?,
            depot_snapshots: self.depot_snapshots.migrate()?,
            security_entries: self.security_entries.migrate()?,
            contacts: self.contacts.migrate()?,
            statement_records: self.statement_records.migrate()?,
            import_batches: self.import_batches.migrate()?,
            import_profiles: self.import_profiles.migrate()?,
            plugins: self.plugins.migrate()?,
            held_orders: Vec::new(),
        })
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
    pub(super) import_batch: u64,
    pub(super) import_profile: u64,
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
            security: self.security,
            security_entry: self.security_entry,
            contact: self.contact,
            import_batch: self.import_batch,
            import_profile: self.import_profile,
        })
    }
}

/// What a bank said beyond the fields, decoded straight into the current
/// type: its encoding is a list of keys and values of fixed shapes, and only
/// a new schema version may change the shapes (`kontofux_model::extras`). One
/// that does freezes today's shapes here.
#[derive(Deserialize)]
pub(super) struct BankExtras(pub(super) current::BankExtras);

impl Migrate for BankExtras {
    type Current = current::BankExtras;
    fn migrate(self) -> Result<current::BankExtras, Invalid> {
        Ok(self.0)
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

migrate_struct!(AccountGroup => current::AccountGroup { id, name, accounts, show_total });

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
    pub(super) same_as: Option<u64>,
}

migrate_struct!(Account => current::Account {
    id, name, account_type, balance, available_balance, owner, iban, bic, account_number, bank_code, comment,
    balance_date, reference, extras, same_as,
} new { card_payment: None });

#[derive(Deserialize)]
pub(super) enum ReferenceChoice {
    Unset,
    Cleared,
    Account(u64),
}

impl Migrate for ReferenceChoice {
    type Current = current::model::ReferenceChoice;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::model::ReferenceChoice as Current;
        Ok(match self {
            ReferenceChoice::Unset => Current::Unset,
            ReferenceChoice::Cleared => Current::Cleared,
            ReferenceChoice::Account(id) => Current::Account(id),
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
    Depot,
}

use current::AccountType as CurrentAccountType;
migrate_unit_enum!(AccountType => CurrentAccountType {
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

migrate_struct!(Transaction => current::Transaction {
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

use current::BookingStatus as CurrentBookingStatus;
migrate_unit_enum!(BookingStatus => CurrentBookingStatus { Booked, Pending, Future });

#[derive(Deserialize)]
pub(super) struct TransactionProvenance {
    pub(super) source: TransactionSource,
    pub(super) bank_ref: Option<String>,
    pub(super) external_id: Option<String>,
    pub(super) fingerprint: Option<TransactionFingerprint>,
    pub(super) origin_account_id: Option<u64>,
    pub(super) import_batch: Option<ImportedIn>,
}

migrate_struct!(TransactionProvenance => current::TransactionProvenance {
    source, bank_ref, external_id, fingerprint, origin_account_id, import_batch,
});

#[derive(Deserialize)]
pub(super) struct ImportedIn {
    pub(super) batch: u64,
    pub(super) edited: bool,
    pub(super) reported_by_bank: bool,
    /// None is 0 (`NonZeroU64`).
    pub(super) also_in: Vec<u64>,
}

impl Migrate for ImportedIn {
    type Current = current::ImportedIn;
    fn migrate(self) -> Result<current::ImportedIn, Invalid> {
        let also_in: Option<Vec<NonZeroU64>> = self.also_in.into_iter().map(NonZeroU64::new).collect();
        Ok(current::ImportedIn {
            batch: self.batch,
            edited: self.edited,
            reported_by_bank: self.reported_by_bank,
            also_in: also_in.ok_or(Invalid)?.into_boxed_slice(),
        })
    }
}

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
    Csv,
    Qif,
    Ofx,
    Spreadsheet,
}

use current::ImportFormat as CurrentImportFormat;
migrate_unit_enum!(ImportFormat => CurrentImportFormat { Camt, Mt940, Csv, Qif, Ofx, Spreadsheet });

#[derive(Deserialize)]
pub(super) struct TransactionFingerprint {
    pub(super) key: FingerprintKey,
    pub(super) occurrence: u32,
}

migrate_struct!(TransactionFingerprint => current::TransactionFingerprint { key, occurrence });

#[derive(Deserialize)]
pub(super) struct FingerprintKey {
    pub(super) scheme: FingerprintScheme,
    pub(super) digest: [u8; 16],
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
    pub(super) account_id: u64,
    pub(super) booking_date: Date,
    pub(super) amount: Money,
    pub(super) booked: bool,
    pub(super) bank_ref: Option<String>,
    pub(super) fingerprint: Option<TransactionFingerprint>,
    pub(super) source: TransactionSource,
    pub(super) cross_keys: Vec<String>,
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
    pub(super) id: u64,
    pub(super) parent_id: Option<u64>,
    pub(super) builtin: Option<BuiltinCategory>,
    pub(super) name: Option<String>,
    pub(super) role: CategoryRole,
    pub(super) color: CategoryColor,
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
    pub(super) id: u64,
    pub(super) category_id: u64,
    pub(super) conditions: Vec<RuleCondition>,
    pub(super) enabled: bool,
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
    pub(super) id: u64,
    pub(super) category_id: u64,
    pub(super) limits: Vec<BudgetLimit>,
    pub(super) rollover: bool,
}

migrate_struct!(Budget => current::reports::Budget { id, category_id, limits, rollover });

#[derive(Deserialize)]
pub(super) struct BudgetLimit {
    pub(super) from: Date,
    pub(super) amount: Money,
}

migrate_struct!(BudgetLimit => current::reports::BudgetLimit { from, amount });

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

migrate_struct!(ReportSettings => current::reports::ReportSettings {
    period, scope_periods, salary, disabled_builtin_rules, recurring, manual_recurring, other_accounts,
    rejected_transfers,
} new { rejected_continuations: Vec::new() });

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
    pub(super) owner: PeriodOwner,
    pub(super) mode: PeriodMode,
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
    pub(super) iban: Option<String>,
    pub(super) name: String,
}

migrate_struct!(PayerKey => current::reports::PayerKey { iban, name });

#[derive(Deserialize)]
pub(super) struct RecurringOverride {
    pub(super) key: SeriesKey,
    pub(super) decision: RecurringDecision,
}

migrate_struct!(RecurringOverride => current::reports::RecurringOverride { key, decision });

#[derive(Deserialize)]
pub(super) struct SeriesKey {
    pub(super) payee: PayeeKey,
    pub(super) direction: Direction,
    pub(super) amount: Money,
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
    pub(super) key: SeriesKey,
    pub(super) cadence: Cadence,
    pub(super) next: Option<Date>,
    pub(super) transaction: u64,
}

migrate_struct!(ManualRecurring => current::reports::ManualRecurring { key, cadence, next, transaction } new {
    earlier: Vec::new(),
});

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
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) iban: String,
    pub(super) kind: OtherAccountKind,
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

migrate_struct!(BankConnection => current::BankConnection {
    id, name, kind, backend, backend_ref, last_sync, pin, tracked_orders, settled_orders, extras,
} new { services: None });

#[derive(Deserialize)]
pub(super) enum ConnectionKind {
    FinTsPinTan(FinTsPinTan),
    Plugin(PluginLogin),
}

impl Migrate for ConnectionKind {
    type Current = current::ConnectionKind;
    fn migrate(self) -> Result<current::ConnectionKind, Invalid> {
        Ok(match self {
            ConnectionKind::FinTsPinTan(login) => current::ConnectionKind::FinTsPinTan(login.migrate()?),
            ConnectionKind::Plugin(login) => current::ConnectionKind::Plugin(login.migrate()?),
        })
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

migrate_struct!(FinTsPinTan => current::FinTsPinTan {
    bank_code, bic, server_url, user_id, customer_id, tan_method, tan_medium,
});

#[derive(Deserialize)]
pub(super) struct FinTsTanMethod {
    pub(super) function: u32,
    pub(super) name: Option<String>,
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
    pub(super) entry: String,
    pub(super) order_ref: Option<u64>,
    pub(super) status: TrackedStatus,
    pub(super) recorded_at: Timestamp,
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
    pub(super) source_start: Option<Date>,
}

migrate_struct!(AccountLink => current::AccountLink {
    account_id, connection_id, backend_ref, iban, account_number, sub_account_id, last_sync, synced_through,
    services, depot_synced_through, backfill_due, statement_fetch, source_start,
} new { extras: current::BankExtras::default() });

#[derive(Deserialize)]
pub(super) struct StatementFetch {
    pub(super) schedule: Option<StatementSchedule>,
    pub(super) last: Option<StatementAttempt>,
    pub(super) failed_days: u8,
}

migrate_struct!(StatementFetch => current::StatementFetch { schedule, last, failed_days });

#[derive(Deserialize)]
pub(super) enum StatementSchedule {
    EveryDays(u8),
    Weekly(Weekday),
    Monthly(u8),
}

impl Migrate for StatementSchedule {
    type Current = current::StatementSchedule;
    fn migrate(self) -> Result<current::StatementSchedule, Invalid> {
        use current::StatementSchedule as Current;
        Ok(match self {
            StatementSchedule::EveryDays(days) => Current::EveryDays(days),
            StatementSchedule::Weekly(day) => Current::Weekly(day.migrate()?),
            StatementSchedule::Monthly(day) => Current::Monthly(day),
        })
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

use current::Weekday as CurrentWeekday;
migrate_unit_enum!(Weekday => CurrentWeekday { Monday, Tuesday, Wednesday, Thursday, Friday, Saturday, Sunday });

#[derive(Deserialize)]
pub(super) struct StatementAttempt {
    pub(super) day: Date,
    pub(super) outcome: StatementOutcome,
}

migrate_struct!(StatementAttempt => current::StatementAttempt { day, outcome });

#[derive(Deserialize)]
pub(super) enum StatementOutcome {
    Done,
    Failed,
    NeedsTan,
    Declined,
}

use current::StatementOutcome as CurrentStatementOutcome;
migrate_unit_enum!(StatementOutcome => CurrentStatementOutcome { Done, Failed, NeedsTan, Declined });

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

migrate_struct!(AccountServices => current::AccountServices {
    balance, transactions, statements, transfers, instant_transfers, scheduled_transfers, standing_orders,
    standing_order_changes, standing_order_change_rules, payee_verification, scheduled_transfer_lead_days,
    standing_order_lead_days, standing_order_dated_changes, standing_order_dated_deletions, retention_days, holdings,
    holdings_tan_required, depot_movements, statements_tan_required,
} new { more: current::MoreServices::default() });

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

migrate_struct!(StandingOrderChangeRules => current::StandingOrderChangeRules {
    payee_name, payee_account, amount, purpose, first_execution, period, cycle, execution_day, last_execution,
});

#[derive(Deserialize)]
pub(super) struct LeadDays {
    pub(super) min: u16,
    pub(super) max: u16,
}

migrate_struct!(LeadDays => current::LeadDays { min, max });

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
            extras: self.extras.migrate()?,
        };
        // The same invariants version 5 checked when decoding.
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
    pub(super) period: StandingOrderPeriod,
    pub(super) cycle: u8,
    pub(super) execution_day: u8,
    pub(super) first_execution: Option<Date>,
    pub(super) last_execution: Option<Date>,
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
    pub(super) payee_name: String,
    pub(super) payee_iban: String,
    pub(super) payee_bic: Option<String>,
    pub(super) amount: Money,
    pub(super) purpose: String,
    pub(super) end_to_end_reference: Option<String>,
}

migrate_struct!(HeldPayment => current::HeldPayment {
    payee_name, payee_iban, payee_bic, amount, purpose, end_to_end_reference,
});

#[derive(Deserialize)]
pub(super) struct HeldStandingOrder {
    pub(super) backend_ref: String,
    pub(super) payment: HeldPayment,
    pub(super) schedule: StandingOrderSchedule,
}

migrate_struct!(HeldStandingOrder => current::HeldStandingOrder { backend_ref, payment, schedule });

#[derive(Deserialize)]
pub(super) struct HeldTransfer {
    pub(super) backend_ref: String,
    pub(super) payment: HeldPayment,
    pub(super) execution_date: Date,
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
    pub(super) at: Timestamp,
    pub(super) state: PaymentOrderState,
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
pub(super) struct BlobId(pub(super) [u8; 16]);

impl Migrate for BlobId {
    type Current = current::BlobId;
    fn migrate(self) -> Result<current::BlobId, Invalid> {
        Ok(current::BlobId(self.0))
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

migrate_struct!(StatementInfo => current::StatementInfo {
    year, number, period_start, period_end, viewed, extras,
});

#[derive(Deserialize)]
pub(super) struct StatementRecord {
    pub(super) account_id: u64,
    pub(super) day: Date,
    pub(super) extras: BankExtras,
}

migrate_struct!(StatementRecord => current::StatementRecord { account_id, day, extras });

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

migrate_struct!(Contact => current::contacts::Contact { id, name, iban, bic, purpose, note });

// Securities accounts.

#[derive(Deserialize)]
pub(super) enum QuantityKind {
    Units,
    FaceAmount(Currency),
}

impl Migrate for QuantityKind {
    type Current = current::QuantityKind;
    fn migrate(self) -> Result<current::QuantityKind, Invalid> {
        Ok(match self {
            QuantityKind::Units => current::QuantityKind::Units,
            QuantityKind::FaceAmount(currency) => current::QuantityKind::FaceAmount(currency.migrate()?),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Quantity {
    pub(super) kind: QuantityKind,
    pub(super) value: Decimal,
}

migrate_struct!(Quantity => current::Quantity { kind, value });

#[derive(Deserialize)]
pub(super) enum PriceUnit {
    PerUnit(Currency),
    PercentOfFace,
}

impl Migrate for PriceUnit {
    type Current = current::PriceUnit;
    fn migrate(self) -> Result<current::PriceUnit, Invalid> {
        Ok(match self {
            PriceUnit::PerUnit(currency) => current::PriceUnit::PerUnit(currency.migrate()?),
            PriceUnit::PercentOfFace => current::PriceUnit::PercentOfFace,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct SecurityPrice {
    pub(super) value: Decimal,
    pub(super) unit: PriceUnit,
}

migrate_struct!(SecurityPrice => current::SecurityPrice { value, unit });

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

migrate_struct!(Security => current::depot::Security {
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

use current::depot::SecurityKind as CurrentSecurityKind;
migrate_unit_enum!(SecurityKind => CurrentSecurityKind {
    Unknown, Stock, Etf, Fund, Bond, Certificate, Warrant, Etc, Other,
});

#[derive(Deserialize)]
pub(super) enum KindSource {
    Guessed,
    Bank,
    User,
}

use current::depot::KindSource as CurrentKindSource;
migrate_unit_enum!(KindSource => CurrentKindSource { Guessed, Bank, User });

#[derive(Deserialize)]
pub(super) struct DepotSettings {
    pub(super) account_id: u64,
    pub(super) dividends: Vec<DividendLink>,
    pub(super) rejected_payments: Vec<u64>,
}

migrate_struct!(DepotSettings => current::depot::DepotSettings { account_id, dividends, rejected_payments });

#[derive(Deserialize)]
pub(super) struct DividendLink {
    pub(super) transaction_id: u64,
    pub(super) security_id: u64,
}

migrate_struct!(DividendLink => current::depot::DividendLink { transaction_id, security_id });

#[derive(Deserialize)]
pub(super) enum SnapshotSource {
    Bank,
    Manual,
}

use current::depot::SnapshotSource as CurrentSnapshotSource;
migrate_unit_enum!(SnapshotSource => CurrentSnapshotSource { Bank, Manual });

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

migrate_struct!(DepotSnapshot => current::depot::DepotSnapshot {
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

migrate_struct!(SnapshotPosition => current::depot::SnapshotPosition {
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

migrate_struct!(SecurityEntry => current::depot::SecurityEntry {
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
    type Current = current::depot::PaymentLink;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::depot::PaymentLink as Current;
        Ok(match self {
            PaymentLink::Open => Current::Open,
            PaymentLink::Matched(id) => Current::Matched(id),
            PaymentLink::Chosen(id) => Current::Chosen(id),
            PaymentLink::Removed => Current::Removed,
        })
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
    type Current = current::depot::EntryKind;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::depot::EntryKind as Current;
        Ok(match self {
            EntryKind::Buy(trade) => Current::Buy(trade.migrate()?),
            EntryKind::Sell(trade) => Current::Sell(trade.migrate()?),
            EntryKind::TransferIn { quantity, cost } => {
                Current::TransferIn { quantity: quantity.migrate()?, cost: cost.migrate()? }
            }
            EntryKind::TransferOut { quantity } => Current::TransferOut { quantity: quantity.migrate()? },
            EntryKind::Split { new, old } => Current::Split { new, old },
        })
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

migrate_struct!(Trade => current::depot::Trade { quantity, price, settlement, fees, taxes });

#[derive(Deserialize)]
pub(super) enum EntrySource {
    Manual,
    Bank { key: [u8; 16], occurrence: u32 },
}

impl Migrate for EntrySource {
    type Current = current::depot::EntrySource;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use current::depot::EntrySource as Current;
        Ok(match self {
            EntrySource::Manual => Current::Manual,
            EntrySource::Bank { key, occurrence } => Current::Bank { key, occurrence },
        })
    }
}

#[derive(Deserialize)]
pub(super) enum EntryState {
    Counted,
    Excluded,
    Reversed,
}

use current::depot::EntryState as CurrentEntryState;
migrate_unit_enum!(EntryState => CurrentEntryState { Counted, Excluded, Reversed });

// Imports.

#[derive(Deserialize)]
pub(super) struct ImportBatch {
    pub(super) id: u64,
    pub(super) imported_at: Timestamp,
    pub(super) file_name: String,
    pub(super) format: ImportFormat,
    pub(super) profile: Option<ProfileUsed>,
    pub(super) accounts: Vec<u64>,
    pub(super) counts: ImportCounts,
}

migrate_struct!(ImportBatch => current::ImportBatch { id, imported_at, file_name, format, profile, accounts, counts });

#[derive(Deserialize)]
pub(super) enum ProfileUsed {
    BuiltIn { id: String, version: u32 },
    Saved(u64),
}

impl Migrate for ProfileUsed {
    type Current = current::ProfileUsed;
    fn migrate(self) -> Result<current::ProfileUsed, Invalid> {
        Ok(match self {
            ProfileUsed::BuiltIn { id, version } => current::ProfileUsed::BuiltIn { id, version },
            ProfileUsed::Saved(id) => current::ProfileUsed::Saved(id),
        })
    }
}

#[derive(Deserialize)]
pub(super) struct ImportCounts {
    pub(super) added: u32,
    pub(super) known: u32,
    pub(super) skipped: u32,
    pub(super) unreadable: u32,
}

migrate_struct!(ImportCounts => current::ImportCounts { added, known, skipped, unreadable });

#[derive(Deserialize)]
pub(super) struct SavedImportProfile {
    pub(super) id: u64,
    pub(super) profile: ImportProfile,
    pub(super) last_account: Option<u64>,
}

migrate_struct!(SavedImportProfile => current::SavedImportProfile { id, profile, last_account });

#[derive(Deserialize)]
pub(super) struct ImportProfile {
    pub(super) name: String,
    pub(super) header: Vec<String>,
    pub(super) preamble_labels: Vec<String>,
    pub(super) encoding: Option<TextEncoding>,
    pub(super) delimiter: Option<Delimiter>,
    pub(super) date_format: DateFormat,
    pub(super) number_format: NumberFormat,
    pub(super) sign: SignRule,
    pub(super) columns: Vec<ColumnRole>,
    pub(super) status_values: Vec<StatusValue>,
    pub(super) metadata: Vec<PreambleValue>,
}

migrate_struct!(ImportProfile => import_profile::ImportProfile {
    name, header, preamble_labels, encoding, delimiter, date_format, number_format, sign, columns, status_values,
    metadata,
});

#[derive(Deserialize)]
pub(super) enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
    Iso8859_15,
}

use import_profile::TextEncoding as CurrentTextEncoding;
migrate_unit_enum!(TextEncoding => CurrentTextEncoding { Utf8, Utf16Le, Utf16Be, Windows1252, Iso8859_15 });

#[derive(Deserialize)]
pub(super) enum Delimiter {
    Semicolon,
    Comma,
    Tab,
    Pipe,
}

use import_profile::Delimiter as CurrentDelimiter;
migrate_unit_enum!(Delimiter => CurrentDelimiter { Semicolon, Comma, Tab, Pipe });

#[derive(Deserialize)]
pub(super) enum DateFormat {
    DayMonthYear(DateSeparator),
    DayMonthShortYear(DateSeparator),
    MonthDayYear(DateSeparator),
    MonthDayShortYear(DateSeparator),
    YearMonthDay(DateSeparator),
    IsoTimestamp,
}

impl Migrate for DateFormat {
    type Current = import_profile::DateFormat;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use import_profile::DateFormat as Current;
        Ok(match self {
            DateFormat::DayMonthYear(separator) => Current::DayMonthYear(separator.migrate()?),
            DateFormat::DayMonthShortYear(separator) => Current::DayMonthShortYear(separator.migrate()?),
            DateFormat::MonthDayYear(separator) => Current::MonthDayYear(separator.migrate()?),
            DateFormat::MonthDayShortYear(separator) => Current::MonthDayShortYear(separator.migrate()?),
            DateFormat::YearMonthDay(separator) => Current::YearMonthDay(separator.migrate()?),
            DateFormat::IsoTimestamp => Current::IsoTimestamp,
        })
    }
}

#[derive(Deserialize)]
pub(super) enum DateSeparator {
    Dot,
    Dash,
    Slash,
}

use import_profile::DateSeparator as CurrentDateSeparator;
migrate_unit_enum!(DateSeparator => CurrentDateSeparator { Dot, Dash, Slash });

#[derive(Deserialize)]
pub(super) enum NumberFormat {
    DecimalComma,
    DecimalPoint,
}

use import_profile::NumberFormat as CurrentNumberFormat;
migrate_unit_enum!(NumberFormat => CurrentNumberFormat { DecimalComma, DecimalPoint });

#[derive(Deserialize)]
pub(super) enum SignRule {
    Signed,
    Reversed,
    DebitCredit,
    Direction { outgoing: Vec<String>, incoming: Vec<String> },
    SollHabenSuffix,
    AmountPlusFee,
}

impl Migrate for SignRule {
    type Current = import_profile::SignRule;
    fn migrate(self) -> Result<Self::Current, Invalid> {
        use import_profile::SignRule as Current;
        Ok(match self {
            SignRule::Signed => Current::Signed,
            SignRule::Reversed => Current::Reversed,
            SignRule::DebitCredit => Current::DebitCredit,
            SignRule::Direction { outgoing, incoming } => Current::Direction { outgoing, incoming },
            SignRule::SollHabenSuffix => Current::SollHabenSuffix,
            SignRule::AmountPlusFee => Current::AmountPlusFee,
        })
    }
}

/// Declares the frozen [`ColumnRole`] and its migration from one list.
macro_rules! column_roles {
    ($($variant:ident),* $(,)?) => {
        #[derive(Deserialize)]
        pub(super) enum ColumnRole {
            $($variant),*
        }

        use import_profile::ColumnRole as CurrentColumnRole;
        migrate_unit_enum!(ColumnRole => CurrentColumnRole { $($variant),* });
    };
}

column_roles! {
    Ignore, BookingDate, ValueDate, Amount, Debit, Credit, Direction, Currency, Counterparty, CounterpartyIban,
    CounterpartyBic, Purpose, BookingText, EndToEndReference, MandateReference, CreditorId, Reference, Status, Balance,
    Fee, OriginalAmount, OriginalCurrency, CardHolder, Payer, Payee,
}

#[derive(Deserialize)]
pub(super) struct StatusValue {
    pub(super) text: String,
    pub(super) meaning: StatusMeaning,
}

migrate_struct!(StatusValue => import_profile::StatusValue { text, meaning });

#[derive(Deserialize)]
pub(super) enum StatusMeaning {
    Booked,
    Pending,
    Skip,
}

use import_profile::StatusMeaning as CurrentStatusMeaning;
migrate_unit_enum!(StatusMeaning => CurrentStatusMeaning { Booked, Pending, Skip });

#[derive(Deserialize)]
pub(super) struct PreambleValue {
    pub(super) label: String,
    pub(super) field: PreambleField,
}

migrate_struct!(PreambleValue => import_profile::PreambleValue { label, field });

#[derive(Deserialize)]
pub(super) enum PreambleField {
    Iban,
    Period,
    Balance,
}

use import_profile::PreambleField as CurrentPreambleField;
migrate_unit_enum!(PreambleField => CurrentPreambleField { Iban, Period, Balance });

// Plugins.

#[derive(Deserialize)]
pub(super) struct PluginRegistry {
    pub(super) allowed: bool,
    pub(super) approvals: Vec<PluginApproval>,
    pub(super) trusted_keys: Vec<TrustedKey>,
}

migrate_struct!(PluginRegistry => current::PluginRegistry { allowed, approvals, trusted_keys });

#[derive(Deserialize)]
pub(super) struct PluginApproval {
    pub(super) plugin: PluginId,
    pub(super) signer: SignerId,
    pub(super) enabled: bool,
    pub(super) bundle_hash: [u8; 32],
    pub(super) permissions: PluginPermissions,
    pub(super) highest_version: PluginVersion,
}

migrate_struct!(PluginApproval => current::PluginApproval {
    plugin, signer, enabled, bundle_hash, permissions, highest_version,
});

#[derive(Deserialize)]
pub(super) struct PluginPermissions {
    pub(super) kind: PluginKind,
    pub(super) hosts: Vec<String>,
    pub(super) login_hosts: Vec<String>,
    pub(super) logins: Vec<LoginPermission>,
    pub(super) links: PluginLinks,
    pub(super) account_types: Vec<AccountType>,
    pub(super) credentials: PluginCredentials,
}

migrate_struct!(PluginPermissions => current::PluginPermissions {
    kind, hosts, login_hosts, logins, links, account_types, credentials,
});

#[derive(Deserialize)]
pub(super) struct LoginPermission {
    pub(super) id: String,
    pub(super) start: String,
    pub(super) success: String,
}

migrate_struct!(LoginPermission => current::LoginPermission { id, start, success });

#[derive(Deserialize)]
pub(super) struct PluginLinks {
    pub(super) renew: Option<String>,
    pub(super) revoke: Option<String>,
    pub(super) help: Option<String>,
}

migrate_struct!(PluginLinks => current::PluginLinks { renew, revoke, help });

#[derive(Deserialize)]
pub(super) struct TrustedKey {
    pub(super) signer: SignerId,
    pub(super) name: String,
}

migrate_struct!(TrustedKey => current::TrustedKey { signer, name });

/// A plugin's id as its text.
#[derive(Deserialize)]
pub(super) struct PluginId(pub(super) String);

impl Migrate for PluginId {
    type Current = plugin::PluginId;
    fn migrate(self) -> Result<plugin::PluginId, Invalid> {
        plugin::PluginId::new(&self.0).map_err(|_| Invalid)
    }
}

#[derive(Deserialize)]
pub(super) struct SignerId(pub(super) [u8; 32]);

impl Migrate for SignerId {
    type Current = plugin::SignerId;
    fn migrate(self) -> Result<plugin::SignerId, Invalid> {
        Ok(plugin::SignerId::from_bytes(self.0))
    }
}

#[derive(Deserialize)]
pub(super) struct PluginVersion {
    pub(super) major: u32,
    pub(super) minor: u32,
    pub(super) patch: u32,
}

migrate_struct!(PluginVersion => plugin::PluginVersion { major, minor, patch });

#[derive(Deserialize)]
pub(super) enum PluginKind {
    Website,
    Aggregator,
}

use plugin::PluginKind as CurrentPluginKind;
migrate_unit_enum!(PluginKind => CurrentPluginKind { Website, Aggregator });

#[derive(Deserialize)]
pub(super) enum PluginCredentials {
    None,
    Password,
    CredentialBundle,
}

use plugin::PluginCredentials as CurrentPluginCredentials;
migrate_unit_enum!(PluginCredentials => CurrentPluginCredentials { None, Password, CredentialBundle });

#[derive(Deserialize)]
pub(super) struct PluginLogin {
    pub(super) plugin: PluginId,
    pub(super) signer: SignerId,
    pub(super) settings: PluginSettings,
}

migrate_struct!(PluginLogin => plugin::PluginLogin { plugin, signer, settings });

/// A plugin login's settings, ascending by key.
#[derive(Deserialize)]
pub(super) struct PluginSettings(pub(super) Vec<PluginSetting>);

impl Migrate for PluginSettings {
    type Current = plugin::PluginSettings;
    fn migrate(self) -> Result<plugin::PluginSettings, Invalid> {
        // Checks them, and their order, as version 5 did when decoding.
        plugin::PluginSettings::try_from(self.0.migrate()?).map_err(|_| Invalid)
    }
}

#[derive(Deserialize)]
pub(super) struct PluginSetting {
    pub(super) key: String,
    pub(super) value: String,
}

migrate_struct!(PluginSetting => plugin::PluginSetting { key, value });

#[cfg(test)]
mod tests {
    use super::*;

    /// The version 5 fixture holds only some kinds: every byte the frozen
    /// enum reads must become the current kind 0.0.8 meant by it (the
    /// current encoding has its own test).
    #[test]
    fn every_frozen_security_kind_becomes_the_kind_of_its_byte() {
        let meant = [
            CurrentSecurityKind::Unknown,
            CurrentSecurityKind::Stock,
            CurrentSecurityKind::Etf,
            CurrentSecurityKind::Fund,
            CurrentSecurityKind::Bond,
            CurrentSecurityKind::Certificate,
            CurrentSecurityKind::Warrant,
            CurrentSecurityKind::Etc,
            CurrentSecurityKind::Other,
        ];
        for (byte, kind) in (0u8..).zip(meant) {
            let frozen: SecurityKind = postcard::from_bytes(&[byte]).unwrap();
            assert_eq!(frozen.migrate().ok(), Some(kind), "byte {byte}");
        }
        assert!(postcard::from_bytes::<SecurityKind>(&[9]).is_err());
    }

    /// Likewise the weekdays, of which the fixture holds one.
    #[test]
    fn every_frozen_weekday_becomes_the_day_of_its_byte() {
        for (byte, day) in (0u8..).zip(current::Weekday::ALL) {
            let frozen: Weekday = postcard::from_bytes(&[byte]).unwrap();
            assert_eq!(frozen.migrate().ok(), Some(day), "byte {byte}");
        }
        assert!(postcard::from_bytes::<Weekday>(&[7]).is_err());
    }
    /// Likewise a plugin's secret kinds, of which the fixture holds two.
    #[test]
    fn every_frozen_plugin_credential_becomes_the_kind_of_its_byte() {
        let meant = [
            CurrentPluginCredentials::None,
            CurrentPluginCredentials::Password,
            CurrentPluginCredentials::CredentialBundle,
        ];
        for (byte, kind) in (0u8..).zip(meant) {
            let frozen: PluginCredentials = postcard::from_bytes(&[byte]).unwrap();
            assert_eq!(frozen.migrate().ok(), Some(kind), "byte {byte}");
        }
        assert!(postcard::from_bytes::<PluginCredentials>(&[3]).is_err());
    }

    /// The new kinds of orders are version 6's: a version 5 payload that
    /// names one is damaged.
    #[test]
    fn a_kind_of_order_version_5_did_not_have_is_refused() {
        assert!(postcard::from_bytes::<PaymentOrderKind>(&[1]).is_ok());
        assert!(postcard::from_bytes::<PaymentOrderKind>(&[8]).is_err());
    }
}
