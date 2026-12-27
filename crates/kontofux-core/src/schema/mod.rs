/* schema/mod.rs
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

// The database schema: which version of `crate::model` the plaintext inside
// the encryption envelope encodes, and the encoding itself.
//
// The plaintext is the postcard encoding of `Database`; its schema version
// is recorded in the authenticated envelope header, outside the encoding,
// so a reader knows what it is about to decode.
//
// Kontofux 0.0.1, the first release, wrote schema version 1, 0.0.2 version 2,
// 0.0.4 version 3, 0.0.7 version 4 and 0.0.8 version 5: users have such
// databases, so the encoding of a released version never changes. Version 6
// is the current one, not released yet (`LAST_RELEASED_VERSION`). Data a
// bank sends that is stored later needs no new version: it gets a key of
// `kontofux_model::extras`. Each older version is frozen in its own module
// (`v1` to `v5`) and migrated step by step to the current version when it is
// opened: each version to the next one.
// Every change of the encoding needs a version bump and a tested migration
// — see docs/architecture.md, "Schema versioning and migration policy", and
// `tests/fixtures/README.md`.

mod v1;
mod v2;
mod v3;
mod v4;
mod v5;

use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Corruption, DatabaseError};
use crate::Database;

/// The schema version this build writes. It reads this one and every
/// older one, migrating them.
pub(crate) const CURRENT_VERSION: u32 = 6;

/// The newest schema version a release wrote (or is about to write). While
/// [`CURRENT_VERSION`] is above it, the current format may still change, and
/// the app opens only the demo data of `--dev` (`kontofux_app::data_guard`):
/// users' files would become unreadable for the released versions, and for
/// later builds of this one. Raised only by the commit that prepares the
/// release (docs/releasing.md); `build-aux/release.py check --release` refuses
/// a tree in which it is behind.
pub(crate) const LAST_RELEASED_VERSION: u32 = 5;

/// Whether the version this build writes is released.
pub(crate) const CURRENT_VERSION_RELEASED: bool = CURRENT_VERSION <= LAST_RELEASED_VERSION;

/// Decodes a payload of `schema_version`, migrating an older version to the
/// current one. Newer versions were already refused by the envelope;
/// anything else was never written by any build.
pub(crate) fn decode(schema_version: u32, plaintext: &[u8]) -> Result<Database, DatabaseError> {
    match schema_version {
        CURRENT_VERSION => decode_exact(plaintext),
        5 => v5::decode(plaintext),
        4 => v4::decode(plaintext),
        3 => v3::decode(plaintext),
        2 => v2::decode(plaintext),
        1 => v1::decode(plaintext),
        other => Err(DatabaseError::Corrupted(Corruption::UnknownSchema(other))),
    }
}

/// Encodes `database` with the current schema.
///
/// Into one buffer of the exact size, measured first: a growing buffer
/// would leave copies of the decrypted data behind in memory each time it
/// is reallocated, and only the final buffer is wiped.
pub(crate) fn encode(database: &Database) -> Result<Zeroizing<Vec<u8>>, DatabaseError> {
    let error = |e: postcard::Error| DatabaseError::Encode(e.to_string());
    let size = postcard::serialize_with_flavor(database, postcard::ser_flavors::Size::default()).map_err(error)?;
    let mut encoded = Zeroizing::new(vec![0u8; size]);
    let written = postcard::to_slice(database, &mut encoded).map_err(error)?.len();
    debug_assert_eq!(written, encoded.len());
    Ok(encoded)
}

/// Decodes exactly one `T` spanning all of `bytes`.
///
/// postcard takes every string and byte sequence from the input and only
/// preallocates a sequence whose claimed length the remaining input could
/// hold, so a bad length prefix fails without a large allocation.
fn decode_exact<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DatabaseError> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(DatabaseError::Corrupted(Corruption::Encoding)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::contacts::Contact;
    use crate::depot::{
        DepotSettings, DepotSnapshot, DividendLink, EntryKind, EntrySource, EntryState, KindSource, PaymentLink,
        Security, SecurityEntry, SecurityKind, SnapshotPosition, SnapshotSource, Trade,
    };
    use crate::extras::{keys, ExactAmount, Moment, Record, TimeOfDay};
    use crate::fingerprint::FingerprintKey;
    use crate::model::ReferenceChoice;
    use crate::plugins::{LoginPermission, PluginApproval, PluginLinks, PluginPermissions, PluginRegistry, TrustedKey};
    use crate::reports::{
        Budget, BudgetLimit, BuiltinCategory, Cadence, CategoryColor, CategoryRole, CategoryRule, Direction,
        EarlierSeries, ManualRecurring, OtherAccount, OtherAccountKind, PayeeKey, PayerKey, PeriodMode, PeriodOwner,
        RecurringDecision, RecurringOverride, RejectedContinuation, ReportSettings, RuleCondition, SalaryChoice,
        ScopePeriod, SeriesKey, TransferMark,
    };
    use crate::*;
    use kontofux_model::plugin::{
        PluginCredentials, PluginId, PluginKind, PluginLogin, PluginSetting, PluginSettings, PluginVersion, SignerId,
    };
    use kontofux_model::ImportProfile;
    use std::num::NonZeroU64;

    /// A database exercising every persisted type and enum variant, with
    /// deterministic content. `tests/fixtures/db-v6-sample.kfxdb` holds
    /// exactly this, so any change to the encoding of `crate::model` makes
    /// the format guard (`current_format_fixture_decodes_to_the_sample`)
    /// fail. Extend it whenever a persisted type or variant is added, with a
    /// new schema version and fixture once version 6 is released
    /// (`LAST_RELEASED_VERSION`); until then the fixture is generated
    /// again.
    pub(crate) fn sample_database() -> Database {
        let eur = |minor| Money::from_minor(minor, Currency::EUR);
        let date = |day| Date::new(2026, 5, day).unwrap();
        let fingerprint = TransactionFingerprint {
            key: FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "Card payment"),
            occurrence: 1,
        };
        let text = |key, text: &str| {
            let mut extras = BankExtras::builder();
            extras.text(key, text);
            extras.build()
        };
        let account = |id, account_type| Account {
            id,
            name: format!("Account {id}"),
            account_type,
            balance: eur(-123_456),
            available_balance: Some(eur(99)),
            owner: Some("Owner".to_string()),
            iban: Some("DE00100000000012340001".to_string()),
            bic: Some("DEMODEFFXXX".to_string()),
            account_number: Some("1234".to_string()),
            bank_code: Some("10000000".to_string()),
            comment: Some("Comment".to_string()),
            balance_date: Some(date(31)),
            reference: match id {
                2 => ReferenceChoice::Cleared,
                7 => ReferenceChoice::Account(1),
                _ => ReferenceChoice::Unset,
            },
            extras: if id == 1 { text(keys::PRODUCT_NAME, "Girokonto") } else { BankExtras::default() },
            // The same account at the bank as account 1, kept twice.
            same_as: (id == 2).then_some(1),
            // Every way to pay a card's bill.
            card_payment: match id {
                3 => Some(CardPayment { statement_day: 31, debit_day: Some(15), repayment: Repayment::InFull }),
                8 => Some(CardPayment { statement_day: 1, debit_day: None, repayment: Repayment::Fixed(eur(5_000)) }),
                9 => Some(CardPayment {
                    statement_day: 20,
                    debit_day: Some(28),
                    repayment: Repayment::Share { permille: 100, at_least: Some(eur(2_500)) },
                }),
                _ => None,
            },
        };
        let some = |s: &str| Some(s.to_string());
        let decimal = |text: &str| text.parse::<Decimal>().unwrap();
        let units = |text| Quantity { kind: QuantityKind::Units, value: decimal(text) };
        let face = |text| Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: decimal(text) };
        let per_unit = |text| SecurityPrice { value: decimal(text), unit: PriceUnit::PerUnit(Currency::EUR) };
        let entry = |id, kind, source, state| SecurityEntry {
            id,
            account_id: 7,
            security_id: if id % 2 == 1 { 1 } else { 2 },
            date: date(10),
            settlement_date: (id == 1).then(|| date(12)),
            kind,
            payment: match id {
                1 => PaymentLink::Chosen(1),
                2 => PaymentLink::Matched(2),
                3 => PaymentLink::Removed,
                _ => PaymentLink::Open,
            },
            source,
            state,
            note: (id == 3).then(|| "Depot transfer".to_string()),
            extras: if id == 2 { text(keys::PRICE_MARKET, "XETR") } else { BankExtras::default() },
        };
        let backend = || BackendId::new("example-backend").unwrap();
        let transaction = |id, source| Transaction {
            id,
            account_id: 1,
            counterparty: "Coffee Shop".to_string(),
            purpose: "Card payment".to_string(),
            amount: Money::from_minor(-1_500, Currency::new("JPY").unwrap()),
            booking_date: date(3),
            value_date: Some(date(4)),
            status: [BookingStatus::Booked, BookingStatus::Pending, BookingStatus::Future][(id % 3) as usize],
            counterparty_iban: some("DE00500000000098760001"),
            counterparty_bic: some("DEMODEFFXXX"),
            category_id: Some(7),
            // Both marks and none.
            transfer: [None, Some(TransferMark::Transfer), Some(TransferMark::NotTransfer)][(id % 3) as usize],
            comment: some("note"),
            checkmark: true,
            mandate_reference: some("MNDT"),
            creditor_id: some("DE98ZZZ00000012345"),
            end_to_end_reference: some("E2E"),
            customer_reference: some("KREF"),
            purpose_code: some("SALA"),
            transaction_code: some("051"),
            booking_key: some("NMSC"),
            booking_text: some("Kartenzahlung"),
            text_key_extension: some("000"),
            primanota_number: some("9999"),
            batch_reference: some("BATCH"),
            return_reason: some("AC04"),
            provenance: TransactionProvenance {
                source,
                bank_ref: some("ASR-1"),
                external_id: some("FI-1"),
                fingerprint: Some(fingerprint),
                origin_account_id: Some(1),
                import_batch: None,
            },
            extras: match id {
                1 => BankExtras::default(),
                4 => kept_by_the_app(),
                _ => every_shape(),
            },
        };
        let holders = |ids: &[u64]| ids.iter().map(|&id| NonZeroU64::new(id).unwrap()).collect();
        // From the file formats of version 5, with the record of their import.
        let imported = |id, format, batch| {
            let mut imported = transaction(id, TransactionSource::FileImport(format));
            imported.provenance.import_batch = batch;
            if id == 8 {
                let mut extras = BankExtras::builder();
                extras.mark(keys::POSSIBLE_DUPLICATE, true);
                imported.extras = extras.build();
            }
            imported
        };
        let history = |state: PaymentOrderState| {
            vec![
                PaymentOrderEvent { at: Timestamp(1_780_000_000), state: PaymentOrderState::Validated },
                PaymentOrderEvent { at: Timestamp(1_780_000_100), state },
            ]
        };
        let close_match = || Some(PayeeVerification::CloseMatch { suggested_name: some("Payee GmbH") });
        let order = |id, kind, state| PaymentOrder::sample(id, kind, close_match(), history(state));
        let schedule = |period| StandingOrderSchedule {
            period,
            cycle: 1,
            execution_day: 15,
            first_execution: Some(date(15)),
            last_execution: None,
        };
        let held_payment = || HeldPayment {
            payee_name: "Payee".to_string(),
            payee_iban: "DE00500000000098760002".to_string(),
            payee_bic: some("DEMODEFFXXX"),
            amount: eur(2_500),
            purpose: "Rent".to_string(),
            end_to_end_reference: some("KFX-E2E-2"),
        };
        let held_standing_order = || HeldStandingOrder {
            backend_ref: "STO-1".to_string(),
            payment: held_payment(),
            schedule: StandingOrderSchedule {
                last_execution: Some(date(31)),
                ..schedule(StandingOrderPeriod::Monthly)
            },
        };
        let held_transfer = || HeldTransfer {
            backend_ref: "CSE-1".to_string(),
            payment: HeldPayment { payee_bic: None, end_to_end_reference: None, ..held_payment() },
            execution_date: date(20),
        };

        let link = |account_id, schedule, outcome: Option<StatementOutcome>| AccountLink {
            account_id,
            connection_id: 1,
            backend_ref: None,
            iban: None,
            account_number: None,
            sub_account_id: None,
            last_sync: None,
            synced_through: None,
            services: None,
            depot_synced_through: None,
            backfill_due: false,
            statement_fetch: StatementFetch {
                schedule,
                last: outcome.map(|outcome| StatementAttempt { day: date(29), outcome }),
                failed_days: if outcome == Some(StatementOutcome::Failed) { 2 } else { 0 },
            },
            source_start: None,
            extras: BankExtras::default(),
        };

        Database {
            account_groups: vec![
                AccountGroup {
                    id: 1,
                    name: "Group".to_string(),
                    accounts: [
                        AccountType::Checking,
                        AccountType::Savings,
                        AccountType::CreditCard,
                        AccountType::Cash,
                        AccountType::Loan,
                        AccountType::Investment,
                        AccountType::Depot,
                        AccountType::CreditCard,
                        AccountType::CreditCard,
                    ]
                    .into_iter()
                    .zip(1..)
                    .map(|(account_type, id)| account(id, account_type))
                    .collect(),
                    show_total: true,
                },
                // Groups may be empty.
                AccountGroup { id: 2, name: "Empty".to_string(), accounts: vec![], show_total: false },
            ],
            transactions: vec![
                transaction(1, TransactionSource::Manual),
                transaction(2, TransactionSource::FileImport(ImportFormat::Camt)),
                transaction(3, TransactionSource::FileImport(ImportFormat::Mt940)),
                transaction(4, TransactionSource::BankSync { connection_id: 1 }),
                imported(5, ImportFormat::Csv, Some(ImportedIn::handed_over(1, holders(&[2, 4])))),
                imported(
                    6,
                    ImportFormat::Qif,
                    Some(ImportedIn { batch: 3, edited: true, reported_by_bank: false, also_in: Box::default() }),
                ),
                imported(
                    7,
                    ImportFormat::Ofx,
                    Some(ImportedIn { reported_by_bank: true, ..ImportedIn::handed_over(2, holders(&[4])) }),
                ),
                imported(8, ImportFormat::Spreadsheet, None),
            ]
            .into(),
            categories: sample_categories(),
            category_rules: vec![
                CategoryRule {
                    id: 1,
                    category_id: 7,
                    conditions: vec![
                        RuleCondition::CounterpartyIban("DE89370400440532013000".to_string()),
                        RuleCondition::CreditorId("DE98ZZZ09999999999".to_string()),
                        RuleCondition::MandateReference("MNDT-1".to_string()),
                        RuleCondition::TransactionCode("105".to_string()),
                        RuleCondition::CounterpartyIs("Coffee Shop".to_string()),
                        RuleCondition::CounterpartyContains("Coffee".to_string()),
                    ],
                    enabled: true,
                },
                CategoryRule {
                    id: 2,
                    category_id: 8,
                    conditions: vec![
                        RuleCondition::PurposeContains("Card payment".to_string()),
                        RuleCondition::TextContains("Kartenzahlung".to_string()),
                        RuleCondition::Direction(Direction::In),
                        RuleCondition::Direction(Direction::Out),
                        RuleCondition::AmountBetween { min: eur(100), max: eur(5_000) },
                        RuleCondition::Account(1),
                    ],
                    enabled: false,
                },
            ],
            budgets: vec![
                Budget {
                    id: 1,
                    category_id: 7,
                    limits: vec![
                        BudgetLimit { from: date(1), amount: eur(40_000) },
                        BudgetLimit { from: date(25), amount: eur(45_000) },
                    ],
                    rollover: true,
                },
                Budget {
                    id: 2,
                    category_id: 49,
                    limits: vec![BudgetLimit { from: date(25), amount: eur(5_000) }],
                    rollover: false,
                },
            ],
            report_settings: ReportSettings {
                period: PeriodMode::FixedDay(25),
                scope_periods: vec![
                    ScopePeriod { owner: PeriodOwner::Group(1), mode: PeriodMode::CalendarMonth },
                    ScopePeriod { owner: PeriodOwner::Account(1), mode: PeriodMode::Salary },
                ],
                salary: SalaryChoice::Confirmed(PayerKey {
                    iban: some("DE89370400440532013000"),
                    name: "acme".to_string(),
                }),
                disabled_builtin_rules: vec!["supermarket-rewe".to_string()],
                recurring: vec![
                    RecurringOverride {
                        key: SeriesKey {
                            payee: PayeeKey::Mandate {
                                creditor_id: "DE98ZZZ09999999999".to_string(),
                                mandate: "MNDT-1".to_string(),
                            },
                            direction: Direction::Out,
                            amount: eur(1_299),
                        },
                        decision: RecurringDecision::NotRecurring,
                    },
                    RecurringOverride {
                        key: SeriesKey {
                            payee: PayeeKey::Iban("DE89370400440532013000".to_string()),
                            direction: Direction::In,
                            amount: eur(25_000),
                        },
                        decision: RecurringDecision::Ended { last: date(20) },
                    },
                    RecurringOverride {
                        key: SeriesKey {
                            payee: PayeeKey::Name("fitness".to_string()),
                            direction: Direction::Out,
                            amount: eur(2_999),
                        },
                        decision: RecurringDecision::NotRecurring,
                    },
                ],
                manual_recurring: vec![
                    ManualRecurring {
                        key: SeriesKey {
                            payee: PayeeKey::Name("adac".to_string()),
                            direction: Direction::Out,
                            amount: eur(9_400),
                        },
                        cadence: Cadence::Yearly,
                        next: Some(date(20)),
                        transaction: 1,
                        earlier: vec![
                            EarlierSeries {
                                key: SeriesKey {
                                    payee: PayeeKey::Name("adac ev".to_string()),
                                    direction: Direction::Out,
                                    amount: eur(8_400),
                                },
                                until: date(2),
                            },
                            EarlierSeries {
                                key: SeriesKey {
                                    payee: PayeeKey::Mandate {
                                        creditor_id: "DE98ZZZ09999999999".to_string(),
                                        mandate: "MNDT-0".to_string(),
                                    },
                                    direction: Direction::Out,
                                    amount: eur(8_900),
                                },
                                until: date(9),
                            },
                        ],
                    },
                    ManualRecurring {
                        key: SeriesKey {
                            payee: PayeeKey::Iban("DE89370400440532013000".to_string()),
                            direction: Direction::Out,
                            amount: eur(1_500),
                        },
                        cadence: Cadence::Weekly,
                        next: None,
                        transaction: 2,
                        earlier: vec![],
                    },
                ],
                other_accounts: vec![
                    OtherAccount {
                        id: 1,
                        name: "Depot".to_string(),
                        iban: "DE02120300000000202051".to_string(),
                        kind: OtherAccountKind::Savings,
                    },
                    OtherAccount {
                        id: 2,
                        name: "Joint account".to_string(),
                        iban: "DE02500105170137075030".to_string(),
                        kind: OtherAccountKind::Everyday,
                    },
                ],
                rejected_transfers: vec![
                    PayeeKey::Iban("DE89370400440532013000".to_string()),
                    PayeeKey::Name("max mustermann".to_string()),
                ],
                rejected_continuations: vec![RejectedContinuation {
                    key: SeriesKey {
                        payee: PayeeKey::Name("adac".to_string()),
                        direction: Direction::Out,
                        amount: eur(9_400),
                    },
                    transaction: 2,
                }],
            },
            bank_connections: vec![
                BankConnection {
                    id: 1,
                    name: "Demo Bank".to_string(),
                    kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                        bank_code: "10000000".to_string(),
                        bic: some("DEMODEFFXXX"),
                        server_url: "https://fints.example.invalid/".to_string(),
                        user_id: "user".to_string(),
                        customer_id: some("customer"),
                        tan_method: Some(FinTsTanMethod { function: 921, name: some("chipTAN optisch") }),
                        tan_medium: some("Phone"),
                    }),
                    backend: backend(),
                    backend_ref: some("user-3"),
                    last_sync: Some(Timestamp(1_780_000_000)),
                    pin: PinStorage::Stored(LoginSecret::new("12345".to_string()).unwrap()),
                    tracked_orders: vec![
                        TrackedOrder {
                            entry: "1".into(),
                            order_ref: Some(5),
                            status: TrackedStatus::Accepted,
                            recorded_at: Timestamp(1_780_000_000),
                        },
                        TrackedOrder {
                            entry: "2".into(),
                            order_ref: None,
                            status: TrackedStatus::InDoubt(DoubtReason::NoAnswer),
                            recorded_at: Timestamp(1_780_000_001),
                        },
                    ]
                    .into_iter()
                    .chain(
                        [
                            DoubtReason::UnreadableAnswer,
                            DoubtReason::AnswerOpen,
                            DoubtReason::StatusUnknown,
                            DoubtReason::ChallengeDropped,
                            DoubtReason::Interrupted,
                            DoubtReason::Other,
                        ]
                        .into_iter()
                        .zip(3..)
                        .map(|(reason, entry)| TrackedOrder {
                            entry: entry.to_string(),
                            order_ref: Some(entry),
                            status: TrackedStatus::InDoubt(reason),
                            recorded_at: Timestamp(1_780_000_002),
                        }),
                    )
                    .collect(),
                    settled_orders: vec!["1".into()],
                    extras: text(keys::PRODUCT_NAME, "Online-Banking"),
                    // Bits this version knows, and one it doesn't.
                    services: Some(MoreServices {
                        offered: 1 << 16 | 1 << 24 | 1 << 40,
                        bank_decides: 1 << 20,
                        needs_tan: 1 << 24 | 1 << 40,
                    }),
                },
                BankConnection {
                    id: 2,
                    name: "Demo Bank".to_string(),
                    kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                        bank_code: "10000000".to_string(),
                        bic: some("DEMODEFFXXX"),
                        server_url: "https://fints.example.invalid/".to_string(),
                        user_id: "user".to_string(),
                        customer_id: some("customer"),
                        tan_method: Some(FinTsTanMethod { function: 921, name: some("chipTAN optisch") }),
                        tan_medium: some("Phone"),
                    }),
                    backend: backend(),
                    backend_ref: some("user-4"),
                    last_sync: Some(Timestamp(1_780_000_000)),
                    pin: PinStorage::Pending,
                    tracked_orders: vec![],
                    settled_orders: vec![],
                    extras: BankExtras::default(),
                    services: None,
                },
                BankConnection {
                    id: 3,
                    name: "Demo Bank".to_string(),
                    kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                        bank_code: "10000000".to_string(),
                        bic: some("DEMODEFFXXX"),
                        server_url: "https://fints.example.invalid/".to_string(),
                        user_id: "user".to_string(),
                        customer_id: some("customer"),
                        tan_method: Some(FinTsTanMethod { function: 921, name: some("chipTAN optisch") }),
                        tan_medium: some("Phone"),
                    }),
                    backend: backend(),
                    backend_ref: None,
                    last_sync: Some(Timestamp(1_780_000_000)),
                    pin: PinStorage::Off,
                    tracked_orders: vec![],
                    settled_orders: vec![],
                    extras: BankExtras::default(),
                    services: None,
                },
                BankConnection {
                    id: 4,
                    name: "Card".to_string(),
                    kind: ConnectionKind::Plugin(PluginLogin {
                        plugin: website_plugin(),
                        signer: SignerId::from_bytes([0x11; 32]),
                        settings: PluginSettings::new([
                            PluginSetting { key: "user".to_string(), value: "erika".to_string() },
                            PluginSetting { key: "region".to_string(), value: "de".to_string() },
                        ])
                        .unwrap(),
                    }),
                    backend: website_plugin().backend_id(),
                    backend_ref: some("p1.AAAAAAAAAAAAAAAAAAAAAA"),
                    last_sync: Some(Timestamp(1_780_000_200)),
                    pin: PinStorage::Pending,
                    tracked_orders: vec![],
                    settled_orders: vec![],
                    extras: {
                        let mut extras = BankExtras::builder();
                        extras.put(keys::CONSENT_VALID_UNTIL, date(28)).text(keys::PLUGIN_VERSION, "1.2.3");
                        extras.build()
                    },
                    services: None,
                },
            ],
            account_links: vec![AccountLink {
                statement_fetch: StatementFetch {
                    schedule: Some(StatementSchedule::EveryDays(3)),
                    last: Some(StatementAttempt { day: date(30), outcome: StatementOutcome::Done }),
                    failed_days: 0,
                },
                account_id: 1,
                connection_id: 1,
                backend_ref: some("account-5"),
                iban: some("DE00100000000012340001"),
                account_number: some("1234"),
                sub_account_id: some("00"),
                last_sync: Some(Timestamp(1_780_000_100)),
                synced_through: Some(date(30)),
                depot_synced_through: Some(date(29)),
                services: Some(AccountServices {
                    balance: Availability::Offered,
                    transactions: Availability::Offered,
                    statements: Availability::NotOffered,
                    transfers: Availability::BankDecides,
                    instant_transfers: Availability::NotOffered,
                    scheduled_transfers: Availability::Offered,
                    standing_orders: Availability::Offered,
                    standing_order_changes: Availability::Offered,
                    standing_order_change_rules: Some(StandingOrderChangeRules {
                        payee_name: false,
                        payee_account: false,
                        amount: true,
                        purpose: true,
                        first_execution: false,
                        period: false,
                        cycle: true,
                        execution_day: true,
                        last_execution: true,
                    }),
                    payee_verification: Availability::Offered,
                    scheduled_transfer_lead_days: Some(LeadDays { min: 1, max: 360 }),
                    standing_order_lead_days: None,
                    standing_order_dated_changes: Some(LeadDays { min: 2, max: 90 }),
                    standing_order_dated_deletions: None,
                    retention_days: Some(450),
                    holdings: Availability::Offered,
                    holdings_tan_required: true,
                    depot_movements: Availability::NotOffered,
                    statements_tan_required: true,
                    more: MoreServices {
                        offered: 1 | 1 << 3 | 1 << 63,
                        bank_decides: 1 << 1 | 1 << 63,
                        needs_tan: 1 << 6,
                    },
                }),
                backfill_due: true,
                source_start: Some(date(25)),
                extras: text(keys::PRODUCT_NAME, "Girokonto"),
            }]
            .into_iter()
            .chain([
                link(2, Some(StatementSchedule::Weekly(Weekday::Sunday)), Some(StatementOutcome::Failed)),
                link(3, Some(StatementSchedule::Monthly(31)), Some(StatementOutcome::NeedsTan)),
                link(4, Some(StatementSchedule::EveryDays(1)), Some(StatementOutcome::Declined)),
            ])
            .collect(),
            payment_orders: vec![
                order(1, PaymentOrderKind::Transfer, PaymentOrderState::Draft),
                order(2, PaymentOrderKind::InstantTransfer, PaymentOrderState::Sending),
                order(
                    3,
                    PaymentOrderKind::StandingOrder(schedule(StandingOrderPeriod::Weekly)),
                    PaymentOrderState::Accepted,
                ),
                order(
                    4,
                    PaymentOrderKind::StandingOrder(schedule(StandingOrderPeriod::Monthly)),
                    PaymentOrderState::Rejected { reason: some("limit") },
                ),
                PaymentOrder::sample(
                    5,
                    PaymentOrderKind::Transfer,
                    Some(PayeeVerification::Match),
                    history(PaymentOrderState::Unknown),
                ),
                PaymentOrder::sample(
                    6,
                    PaymentOrderKind::Transfer,
                    Some(PayeeVerification::NoMatch),
                    history(PaymentOrderState::Cancelled),
                ),
                PaymentOrder::sample(
                    7,
                    PaymentOrderKind::Transfer,
                    Some(PayeeVerification::NotPossible),
                    history(PaymentOrderState::Validated),
                ),
                order(
                    8,
                    PaymentOrderKind::StandingOrderChange {
                        held: held_standing_order(),
                        schedule: schedule(StandingOrderPeriod::Monthly),
                        effective: None,
                    },
                    PaymentOrderState::Draft,
                ),
                order(
                    9,
                    PaymentOrderKind::Transfer,
                    PaymentOrderState::NotSent { reason: NotSentReason::NotStarted, bank_message: None },
                ),
                order(
                    10,
                    PaymentOrderKind::Transfer,
                    PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: some("9800") },
                ),
            ]
            .into_iter()
            .chain([
                order(
                    30,
                    PaymentOrderKind::StandingOrderSuspension {
                        held: held_standing_order(),
                        suspension: StandingOrderSuspension::Executions(2),
                    },
                    PaymentOrderState::Accepted,
                ),
                order(
                    31,
                    PaymentOrderKind::StandingOrderSuspension {
                        held: held_standing_order(),
                        suspension: StandingOrderSuspension::Until(date(28)),
                    },
                    PaymentOrderState::Unknown,
                ),
                order(
                    32,
                    PaymentOrderKind::StandingOrderDeletion { held: held_standing_order(), effective: Some(date(20)) },
                    PaymentOrderState::Sending,
                ),
                order(
                    33,
                    PaymentOrderKind::ScheduledTransferChange { held: held_transfer() },
                    PaymentOrderState::Accepted,
                ),
                order(
                    34,
                    PaymentOrderKind::ScheduledTransferDeletion { held: held_transfer() },
                    PaymentOrderState::Cancelled,
                ),
            ])
            .chain(orders_of_version_6(history, held_payment, date))
            .chain(
                [
                    NotSentReason::Security,
                    NotSentReason::BadCredentials,
                    NotSentReason::AccessBlocked,
                    NotSentReason::Refused,
                    NotSentReason::Cancelled,
                    NotSentReason::Stale,
                    NotSentReason::OrdersUnsettled,
                    NotSentReason::Other,
                ]
                .into_iter()
                .zip(11..)
                .map(|(reason, id)| {
                    order(id, PaymentOrderKind::Transfer, PaymentOrderState::NotSent { reason, bank_message: None })
                }),
            )
            .collect(),
            attachments: [AttachmentKind::BankStatement, AttachmentKind::Receipt, AttachmentKind::Other]
                .into_iter()
                .zip(1..)
                .map(|(kind, id)| Attachment {
                    id,
                    kind,
                    account_id: Some(1),
                    transaction_id: Some(2),
                    file_name: "statement.pdf".to_string(),
                    media_type: "application/pdf".to_string(),
                    size: 12_345,
                    content_hash: [0xCD; 32],
                    blob_id: BlobId([0xAB; 16]),
                    blob_key: BlobKey::from_bytes(&[0xEF; 32]),
                    statement: Some(StatementInfo {
                        year: Some(2026),
                        number: Some(5),
                        period_start: Some(date(1)),
                        period_end: Some(date(31)),
                        viewed: true,
                        extras: text(keys::DOCUMENT_ID, "DOC-1"),
                    }),
                    created_at: Timestamp(1_780_000_000),
                })
                .collect(),
            backend_states: vec![
                BackendState {
                    backend: backend(),
                    login: "login-1".into(),
                    format: 1,
                    data: vec![1, 2, 3, 255],
                    captured_at: Timestamp(1_780_000_000),
                },
                BackendState {
                    backend: website_plugin().backend_id(),
                    login: "p1.AAAAAAAAAAAAAAAAAAAAAA".into(),
                    format: 3,
                    data: vec![9, 8, 7],
                    captured_at: Timestamp(1_780_000_200),
                },
            ],
            dismissed_bookings: vec![DismissedBooking {
                account_id: 1,
                booking_date: date(4),
                amount: eur(-420),
                booked: false,
                bank_ref: Some("ASR-DELETED".to_string()),
                fingerprint: Some(fingerprint),
                source: TransactionSource::FileImport(ImportFormat::Camt),
                cross_keys: vec!["e2e:E2E".to_string(), "iban:DE00500000000098760001".to_string()],
            }],
            next_ids: IdCounters {
                account: 10,
                group: 3,
                transaction: 9,
                attachment: 4,
                payment_order: 12,
                bank_connection: 5,
                category: 50,
                rule: 3,
                budget: 3,
                other_account: 3,
                security: 4,
                security_entry: 6,
                contact: 4,
                import_batch: 5,
                import_profile: 7,
            },
            securities: vec![
                Security {
                    id: 1,
                    isin: Some(Isin::new("DE0005140008").unwrap()),
                    wkn: Some(Wkn::new("514000").unwrap()),
                    name: "Example Share".to_string(),
                    currency: Some(Currency::EUR),
                    quantity_kind: QuantityKind::Units,
                    kind: SecurityKind::Stock,
                    kind_source: KindSource::User,
                    bank_type_code: Some("1".to_string()),
                    extras: text(keys::ISSUER_COUNTRY, "DE"),
                },
                Security {
                    id: 2,
                    isin: None,
                    wkn: None,
                    name: "Example Bond".to_string(),
                    currency: None,
                    quantity_kind: QuantityKind::FaceAmount(Currency::EUR),
                    kind: SecurityKind::Bond,
                    kind_source: KindSource::Guessed,
                    bank_type_code: None,
                    extras: BankExtras::default(),
                },
                Security {
                    id: 3,
                    isin: None,
                    wkn: None,
                    name: "Example ETF".to_string(),
                    currency: None,
                    quantity_kind: QuantityKind::Units,
                    kind: SecurityKind::Etf,
                    kind_source: KindSource::Bank,
                    bank_type_code: None,
                    extras: BankExtras::default(),
                },
            ],
            depot_settings: vec![DepotSettings {
                account_id: 7,
                dividends: vec![DividendLink { transaction_id: 4, security_id: 1 }],
                rejected_payments: vec![3],
            }],
            depot_snapshots: vec![
                DepotSnapshot {
                    account_id: 7,
                    as_of: date(30),
                    as_of_minutes: Some(600),
                    source: SnapshotSource::Bank,
                    total: Some(eur(1_234_567)),
                    incomplete: true,
                    positions: vec![
                        SnapshotPosition {
                            security_id: 1,
                            quantity: units("1.5"),
                            price: Some(per_unit("123.45")),
                            price_date: Some(date(29)),
                            value: Some(eur(18_518)),
                            bank_cost_price: Some(per_unit("100")),
                            bank_purchase_date: Some(date(2)),
                            extras: text(keys::PRICE_MARKET, "XETR"),
                        },
                        SnapshotPosition {
                            security_id: 2,
                            quantity: face("10000"),
                            price: Some(SecurityPrice { value: decimal("98.765"), unit: PriceUnit::PercentOfFace }),
                            price_date: None,
                            value: Some(eur(987_650)),
                            bank_cost_price: None,
                            bank_purchase_date: None,
                            extras: BankExtras::default(),
                        },
                    ],
                    extras: text(keys::STATEMENT_NUMBER, "7"),
                },
                DepotSnapshot {
                    account_id: 7,
                    as_of: date(31),
                    as_of_minutes: None,
                    source: SnapshotSource::Manual,
                    total: None,
                    incomplete: false,
                    positions: vec![SnapshotPosition {
                        security_id: 1,
                        quantity: units("0.412345"),
                        price: None,
                        price_date: None,
                        value: None,
                        bank_cost_price: None,
                        bank_purchase_date: None,
                        extras: BankExtras::default(),
                    }],
                    extras: BankExtras::default(),
                },
            ],
            security_entries: vec![
                entry(
                    1,
                    EntryKind::Buy(Trade {
                        quantity: units("10"),
                        price: Some(per_unit("100")),
                        settlement: Some(eur(100_500)),
                        fees: Some(eur(500)),
                        taxes: None,
                    }),
                    EntrySource::Manual,
                    EntryState::Counted,
                ),
                entry(
                    2,
                    EntryKind::Sell(Trade {
                        quantity: units("2"),
                        price: None,
                        settlement: None,
                        fees: None,
                        taxes: Some(eur(-500)),
                    }),
                    EntrySource::Bank { key: [0x11; 16], occurrence: 2 },
                    EntryState::Excluded,
                ),
                entry(
                    3,
                    EntryKind::TransferIn { quantity: face("5000"), cost: Some(eur(490_000)) },
                    EntrySource::Manual,
                    EntryState::Reversed,
                ),
                entry(4, EntryKind::TransferOut { quantity: face("1000") }, EntrySource::Manual, EntryState::Counted),
                entry(5, EntryKind::Split { new: 4, old: 1 }, EntrySource::Manual, EntryState::Counted),
            ],
            contacts: vec![
                Contact {
                    id: 1,
                    name: "Erika Mustermann".to_string(),
                    iban: "DE89370400440532013000".to_string(),
                    bic: some("COBADEFFXXX"),
                    purpose: some("Miete"),
                    note: some("Landlady"),
                },
                // Ids may have gaps: contact 2 was removed.
                Contact {
                    id: 3,
                    name: "Max Mustermann".to_string(),
                    iban: "AT611904300234573201".to_string(),
                    bic: None,
                    purpose: None,
                    note: None,
                },
            ],
            statement_records: vec![
                StatementRecord { account_id: 1, day: date(30), extras: every_shape() },
                StatementRecord { account_id: 7, day: date(31), extras: text(keys::STATEMENT_NUMBER, "8") },
            ],
            import_batches: vec![
                ImportBatch {
                    id: 1,
                    imported_at: Timestamp(1_780_000_300),
                    file_name: "Umsätze.csv".to_string(),
                    format: ImportFormat::Csv,
                    profile: Some(ProfileUsed::Saved(1)),
                    accounts: vec![1],
                    counts: ImportCounts { added: 1, known: 2, skipped: 3, unreadable: 4 },
                },
                ImportBatch {
                    id: 2,
                    imported_at: Timestamp(1_780_000_400),
                    file_name: "statement.ofx".to_string(),
                    format: ImportFormat::Ofx,
                    profile: Some(ProfileUsed::BuiltIn { id: "example-bank".to_string(), version: 2 }),
                    accounts: vec![1, 3],
                    counts: ImportCounts::default(),
                },
                // Record 3 was pruned: transaction 6 keeps naming it.
                ImportBatch {
                    id: 4,
                    imported_at: Timestamp(1_780_000_500),
                    file_name: "card.qif".to_string(),
                    format: ImportFormat::Qif,
                    profile: None,
                    accounts: vec![3],
                    counts: ImportCounts { added: 0, known: 7, skipped: 0, unreadable: 0 },
                },
            ],
            import_profiles: sample_import_profiles(),
            plugins: PluginRegistry {
                allowed: true,
                approvals: vec![
                    PluginApproval {
                        plugin: website_plugin(),
                        signer: SignerId::from_bytes([0x11; 32]),
                        enabled: true,
                        bundle_hash: [0x22; 32],
                        permissions: PluginPermissions {
                            kind: PluginKind::Website,
                            hosts: vec!["www.example.com".to_string(), "api.example.com".to_string()],
                            login_hosts: vec!["login.example.com".to_string()],
                            logins: vec![LoginPermission {
                                id: "main".to_string(),
                                start: "https://login.example.com/".to_string(),
                                success: "https://www.example.com/overview".to_string(),
                            }],
                            links: PluginLinks {
                                renew: None,
                                revoke: None,
                                help: some("https://www.example.com/help"),
                            },
                            account_types: vec![AccountType::CreditCard],
                            credentials: PluginCredentials::Password,
                        },
                        highest_version: PluginVersion { major: 1, minor: 2, patch: 3 },
                    },
                    PluginApproval {
                        plugin: PluginId::new("aggregator").unwrap(),
                        signer: SignerId::from_bytes([0x33; 32]),
                        enabled: false,
                        bundle_hash: [0x44; 32],
                        permissions: PluginPermissions {
                            kind: PluginKind::Aggregator,
                            hosts: vec!["api.example.org".to_string()],
                            login_hosts: vec![],
                            logins: vec![],
                            links: PluginLinks {
                                renew: some("https://app.example.org/renew"),
                                revoke: some("https://app.example.org/revoke"),
                                help: None,
                            },
                            account_types: vec![AccountType::Checking, AccountType::Savings],
                            credentials: PluginCredentials::CredentialBundle,
                        },
                        highest_version: PluginVersion { major: 0, minor: 10, patch: 0 },
                    },
                ],
                trusted_keys: vec![TrustedKey {
                    signer: SignerId::from_bytes([0x33; 32]),
                    name: "Erika Mustermann".to_string(),
                }],
            },
            held_orders: crate::held_orders::tests::every_form(),
        }
    }

    /// The website plugin of the sample.
    fn website_plugin() -> PluginId {
        PluginId::new("example-card").unwrap()
    }

    /// The user's import profiles of the sample: every encoding, delimiter,
    /// date format and separator, number format, sign rule, column role,
    /// status meaning and preamble field.
    fn sample_import_profiles() -> Vec<SavedImportProfile> {
        use kontofux_model::import_profile::{
            ColumnRole as Role, DateFormat, DateSeparator, Delimiter, NumberFormat, PreambleField, PreambleValue,
            SignRule, StatusMeaning, StatusValue, TextEncoding,
        };
        let roles = [
            Role::Ignore,
            Role::BookingDate,
            Role::ValueDate,
            Role::Amount,
            Role::Debit,
            Role::Credit,
            Role::Direction,
            Role::Currency,
            Role::Counterparty,
            Role::CounterpartyIban,
            Role::CounterpartyBic,
            Role::Purpose,
            Role::BookingText,
            Role::EndToEndReference,
            Role::MandateReference,
            Role::CreditorId,
            Role::Reference,
            Role::Status,
            Role::Balance,
            Role::Fee,
            Role::OriginalAmount,
            Role::OriginalCurrency,
            Role::CardHolder,
            Role::Payer,
            Role::Payee,
        ];
        let full = ImportProfile {
            name: "Every Column".to_string(),
            header: roles.iter().map(|role| format!("{role:?}")).collect(),
            preamble_labels: vec!["Kontonummer:".to_string(), "Zeitraum:".to_string()],
            encoding: Some(TextEncoding::Utf8),
            delimiter: Some(Delimiter::Semicolon),
            date_format: DateFormat::DayMonthYear(DateSeparator::Dot),
            number_format: NumberFormat::DecimalComma,
            sign: SignRule::Signed,
            columns: roles.to_vec(),
            status_values: vec![
                StatusValue { text: "Gebucht".to_string(), meaning: StatusMeaning::Booked },
                StatusValue { text: "Vorgemerkt".to_string(), meaning: StatusMeaning::Pending },
                StatusValue { text: "Abgelehnt".to_string(), meaning: StatusMeaning::Skip },
            ],
            metadata: vec![
                PreambleValue { label: "Kontonummer:".to_string(), field: PreambleField::Iban },
                PreambleValue { label: "Zeitraum:".to_string(), field: PreambleField::Period },
                PreambleValue { label: "Kontostand:".to_string(), field: PreambleField::Balance },
            ],
        };
        let variant = |name: &str, encoding, delimiter, date_format, number_format, sign| ImportProfile {
            name: name.to_string(),
            header: vec!["Date".to_string(), "Amount".to_string()],
            preamble_labels: vec![],
            encoding,
            delimiter,
            date_format,
            number_format,
            sign,
            columns: vec![Role::BookingDate, Role::Amount],
            status_values: vec![],
            metadata: vec![],
        };
        let direction = SignRule::Direction { outgoing: vec!["S".to_string()], incoming: vec!["H".to_string()] };
        let profiles = [
            full,
            variant(
                "Reversed",
                Some(TextEncoding::Utf16Le),
                Some(Delimiter::Comma),
                DateFormat::DayMonthShortYear(DateSeparator::Dash),
                NumberFormat::DecimalPoint,
                SignRule::Reversed,
            ),
            variant(
                "Debit and Credit",
                Some(TextEncoding::Utf16Be),
                Some(Delimiter::Tab),
                DateFormat::MonthDayYear(DateSeparator::Slash),
                NumberFormat::DecimalComma,
                SignRule::DebitCredit,
            ),
            variant(
                "Direction",
                Some(TextEncoding::Windows1252),
                Some(Delimiter::Pipe),
                DateFormat::MonthDayShortYear(DateSeparator::Slash),
                NumberFormat::DecimalComma,
                direction,
            ),
            variant(
                "Soll and Haben",
                Some(TextEncoding::Iso8859_15),
                None,
                DateFormat::YearMonthDay(DateSeparator::Dash),
                NumberFormat::DecimalComma,
                SignRule::SollHabenSuffix,
            ),
            variant(
                "With Fees",
                None,
                None,
                DateFormat::IsoTimestamp,
                NumberFormat::DecimalPoint,
                SignRule::AmountPlusFee,
            ),
        ];
        profiles
            .into_iter()
            .zip(1..)
            .map(|(profile, id)| SavedImportProfile {
                id,
                profile,
                last_account: match id {
                    1 => Some(1),
                    4 => Some(3),
                    _ => None,
                },
            })
            .collect()
    }

    /// Orders of the kinds version 6 added: every one without a payment this
    /// version knows, and one it doesn't.
    fn orders_of_version_6(
        history: impl Fn(PaymentOrderState) -> Vec<PaymentOrderEvent>,
        held_payment: impl Fn() -> HeldPayment,
        date: impl Fn(u32) -> Date,
    ) -> Vec<PaymentOrder> {
        let some = |s: &str| Some(s.to_string());
        let details = |text: &str| {
            let mut extras = BankExtras::builder();
            extras.text(keys::PRODUCT_NAME, text);
            extras.build()
        };
        let order = |id, kind, state| PaymentOrder::sample(id, kind, None, history(state));
        let payment = |verification, matched_transaction_id| CollectivePayment {
            payment: held_payment(),
            payee_verification: verification,
            matched_transaction_id,
            extras: details("one of several"),
        };
        let mut orders = vec![
            order(35, PaymentOrderKind::InternalTransfer, PaymentOrderState::Accepted),
            order(
                36,
                PaymentOrderKind::CollectiveTransfer {
                    instant: false,
                    single_bookings: true,
                    payments: vec![
                        payment(Some(PayeeVerification::NoDeviationReported), Some(3)),
                        payment(Some(PayeeVerification::CloseMatch { suggested_name: some("Payee GmbH") }), None),
                    ],
                },
                PaymentOrderState::Unknown,
            ),
            order(
                37,
                PaymentOrderKind::CollectiveTransfer { instant: true, single_bookings: false, payments: vec![] },
                PaymentOrderState::Draft,
            ),
            order(
                38,
                PaymentOrderKind::DirectDebitReturn(ReturnedDebit {
                    transaction: Some(3),
                    booked_on: date(3),
                    booked_time: Some(TimeOfDay::new(45_296, None).unwrap()),
                    bank_id: some("DEBIT-1"),
                    transaction_code: some("105"),
                    mandate_reference: some("MNDT"),
                    creditor_id: some("DE98ZZZ00000012345"),
                    reason: some("MD06"),
                    details: details("a debit"),
                }),
                PaymentOrderState::Sending,
            ),
            order(
                39,
                PaymentOrderKind::DirectDebitReturn(ReturnedDebit {
                    transaction: None,
                    booked_on: date(4),
                    booked_time: None,
                    bank_id: None,
                    transaction_code: None,
                    mandate_reference: None,
                    creditor_id: None,
                    reason: None,
                    details: BankExtras::default(),
                }),
                PaymentOrderState::Rejected { reason: None },
            ),
        ];
        for (id, kind) in (40..).zip(OtherOrderKind::ALL) {
            let other = OtherOrder {
                number: kind.number(),
                connection_id: Some(1),
                target: (id % 3 != 1).then(|| "ENTRY-1".to_string()),
                details: details("an entry"),
            };
            let mut other = order(id, PaymentOrderKind::Other(other), PaymentOrderState::Accepted);
            other.set_account_for_tests(0);
            orders.push(other);
        }
        let newer = OtherOrder { number: 60_000, connection_id: None, target: None, details: every_shape() };
        orders.push(order(46, PaymentOrderKind::Other(newer), PaymentOrderState::Unknown));
        orders
    }

    /// Bank data with a value of every shape (`kontofux_model::extras`).
    fn every_shape() -> BankExtras {
        let date = Date::new(2026, 5, 4).unwrap();
        let amount = |value: &str| ExactAmount { value: value.parse().unwrap(), currency: Currency::EUR };
        let mut part = Record::builder();
        part.text(keys::NAME, "Erika Mustermann").put(keys::AMOUNT, amount("-12.345"));
        let part = part.build().unwrap();
        let mut extras = BankExtras::builder();
        extras
            .mark(keys::REVERSAL, true)
            .put(keys::BATCH_COUNT, 12)
            .text(keys::ISO_CODE, "PMNT/RCDT/ESCT")
            .put(keys::DUE_DATE, date)
            .put(keys::BALANCE_AT, Moment { date, time: Some(TimeOfDay::new(45_296, Some(120)).unwrap()) })
            .put(keys::PENDING_AT, Moment { date, time: None })
            .put(keys::EXCHANGE_RATE, "1.0831".parse::<Decimal>().unwrap())
            .put(keys::EXCHANGE_FROM, Currency::EUR)
            .put(keys::ORIGINAL_AMOUNT, amount("99.99"))
            .records(keys::PARTS, vec![part.clone(), part]);
        extras.build()
    }

    /// What only the app adds to a transaction.
    fn kept_by_the_app() -> BankExtras {
        let mut extras = BankExtras::builder();
        extras
            .text(keys::LEARNED_IBAN, "DE00500000000098760001")
            .text(keys::ORDER_PAYEE_NAME, "Payee")
            .text(keys::ORDER_PAYEE_IBAN, "DE00500000000098760002")
            .text(keys::ORDER_PAYEE_BIC, "DEMODEFFXXX");
        extras.build()
    }

    /// `database` without any [`BankExtras`]: no version before 3 had them.
    fn without_extras(mut database: Database) -> Database {
        let none = BankExtras::default;
        for account in database.account_groups.iter_mut().flat_map(|group| &mut group.accounts) {
            account.extras = none();
        }
        database.transactions.filter_mut(|_| true).for_each(|transaction| transaction.extras = none());
        database.bank_connections.iter_mut().for_each(|connection| connection.extras = none());
        database.payment_orders = database.payment_orders.into_iter().map(PaymentOrder::without_extras).collect();
        for statement in database.attachments.iter_mut().filter_map(|attachment| attachment.statement.as_mut()) {
            statement.extras = none();
        }
        database.securities.iter_mut().for_each(|security| security.extras = none());
        database.security_entries.iter_mut().for_each(|entry| entry.extras = none());
        for snapshot in &mut database.depot_snapshots {
            snapshot.extras = none();
            snapshot.positions.iter_mut().for_each(|position| position.extras = none());
        }
        database
    }

    /// What the version 5 fixture (`tests/fixtures/db-v5-sample.kfxdb`,
    /// the `sample_database()` of version 5) migrates to: [`sample_database`]
    /// without what version 6 added (and the sample with it: two credit
    /// cards, the new kinds of orders).
    pub(crate) fn sample_database_v5_migrated() -> Database {
        let mut database = sample_database();
        for group in &mut database.account_groups {
            group.accounts.retain(|account| account.id <= 7);
            group.accounts.iter_mut().for_each(|account| account.card_payment = None);
        }
        database.next_ids.account = 8;
        database.payment_orders.retain(|order| order.id() < 35);
        for link in &mut database.account_links {
            link.extras = BankExtras::default();
            if let Some(services) = &mut link.services {
                services.more = MoreServices::default();
            }
        }
        database.bank_connections.iter_mut().for_each(|connection| connection.services = None);
        database.report_settings.manual_recurring.iter_mut().for_each(|marked| marked.earlier.clear());
        database.report_settings.rejected_continuations.clear();
        database.held_orders.clear();
        database
    }

    /// What the version 4 fixture (`tests/fixtures/db-v4-sample.kfxdb`,
    /// the `sample_database()` of version 4) migrates to:
    /// [`sample_database_v5_migrated`] without what version 5 added (and the
    /// sample with it: the transactions of the new formats, the plugin
    /// connection and its state).
    pub(crate) fn sample_database_v4_migrated() -> Database {
        let mut database = sample_database_v5_migrated();
        database.transactions.retain(|transaction| transaction.id <= 4);
        database.transactions.filter_mut(|_| true).for_each(|transaction| transaction.provenance.import_batch = None);
        for account in database.account_groups.iter_mut().flat_map(|group| &mut group.accounts) {
            account.same_as = None;
        }
        database.account_links.iter_mut().for_each(|link| link.source_start = None);
        database.bank_connections.retain(|connection| connection.kind.fints().is_some());
        database.backend_states.retain(|state| state.backend != website_plugin().backend_id());
        database.import_batches.clear();
        database.import_profiles.clear();
        database.plugins = PluginRegistry::default();
        database.next_ids.import_batch = 0;
        database.next_ids.import_profile = 0;
        database
    }

    /// What the version 3 fixture (`tests/fixtures/db-v3-sample.kfxdb`,
    /// the `sample_database()` of version 3) migrates to:
    /// [`sample_database_v4_migrated`] without what version 4 added (and the
    /// sample with it: an empty group, more links).
    pub(crate) fn sample_database_v3_migrated() -> Database {
        let mut database = sample_database_v4_migrated();
        database.account_groups.truncate(1);
        database.account_groups[0].show_total = false;
        database.next_ids.group = 2;
        database.account_links.truncate(1);
        for link in &mut database.account_links {
            link.statement_fetch = StatementFetch::default();
            if let Some(services) = &mut link.services {
                services.statements_tan_required = false;
            }
        }
        database
    }

    /// What the version 2 fixture (`tests/fixtures/db-v2-sample.kfxdb`,
    /// the `sample_database()` of version 2) migrates to:
    /// [`sample_database_v3_migrated`] without what version 3 added.
    pub(crate) fn sample_database_v2_migrated() -> Database {
        let mut database = without_extras(sample_database_v3_migrated());
        database.contacts.clear();
        database.next_ids.contact = 0;
        database.statement_records.clear();
        // The highest id of a transaction from a bank or a file.
        let mut read_earlier = BankExtras::builder();
        read_earlier.put(keys::READ_EARLIER_THROUGH, 4);
        database.account_mut(1).unwrap().extras = read_earlier.build();
        database
    }

    /// What the version 1 fixture (`tests/fixtures/db-v1-sample.kfxdb`,
    /// the 0.0.1 `sample_database()`) migrates to:
    /// [`sample_database_v2_migrated`] without what version 2 added.
    pub(crate) fn sample_database_v1_migrated() -> Database {
        let mut database = sample_database_v2_migrated();
        for group in &mut database.account_groups {
            group.accounts.retain(|account| account.account_type != AccountType::Depot);
            for account in &mut group.accounts {
                account.reference = ReferenceChoice::Unset;
            }
        }
        for link in &mut database.account_links {
            link.depot_synced_through = None;
            if let Some(services) = &mut link.services {
                services.holdings = Availability::BankDecides;
                services.holdings_tan_required = false;
                services.depot_movements = Availability::BankDecides;
            }
        }
        database.next_ids.account = 7;
        database.next_ids.security = 0;
        database.next_ids.security_entry = 0;
        database.securities.clear();
        database.depot_settings.clear();
        database.depot_snapshots.clear();
        database.security_entries.clear();
        database
    }

    /// The password of every database fixture in `tests/fixtures`.
    pub(crate) const FIXTURE_PASSWORD: &str = "kontofux-fixture-password";

    /// The committed sample fixture of schema `version`
    /// (`tests/fixtures/db-v<version>-sample.kfxdb`).
    pub(crate) fn fixture_path(version: u32) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(format!("db-v{version}-sample.kfxdb"))
    }

    /// The decrypted payload of the version 1 fixture, the format of
    /// Kontofux 0.0.1 (one key derivation per test run).
    pub(crate) fn v1_fixture_plaintext() -> &'static [u8] {
        static PLAINTEXT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        PLAINTEXT.get_or_init(|| fixture_plaintext(1))
    }

    /// The decrypted payload of the version 2 fixture, the format of
    /// Kontofux 0.0.2 (one key derivation per test run).
    pub(crate) fn v2_fixture_plaintext() -> &'static [u8] {
        static PLAINTEXT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        PLAINTEXT.get_or_init(|| fixture_plaintext(2))
    }

    /// The decrypted payload of the version 3 fixture, the format of
    /// Kontofux 0.0.4 to 0.0.6 (one key derivation per test run).
    pub(crate) fn v3_fixture_plaintext() -> &'static [u8] {
        static PLAINTEXT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        PLAINTEXT.get_or_init(|| fixture_plaintext(3))
    }

    /// The decrypted payload of the version 4 fixture, the format of
    /// Kontofux 0.0.7 (one key derivation per test run).
    pub(crate) fn v4_fixture_plaintext() -> &'static [u8] {
        static PLAINTEXT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        PLAINTEXT.get_or_init(|| fixture_plaintext(4))
    }

    /// The decrypted payload of the version 5 fixture, the format of
    /// Kontofux 0.0.8 and 0.0.9 (one key derivation per test run).
    pub(crate) fn v5_fixture_plaintext() -> &'static [u8] {
        static PLAINTEXT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        PLAINTEXT.get_or_init(|| fixture_plaintext(5))
    }

    fn fixture_plaintext(version: u32) -> Vec<u8> {
        let sealed = std::fs::read(fixture_path(version)).unwrap();
        let opened =
            crate::crypto::open(FIXTURE_PASSWORD, &sealed, CURRENT_VERSION, crate::crypto::KdfParams::RECOMMENDED)
                .unwrap();
        assert_eq!(opened.schema_version, version);
        opened.plaintext.to_vec()
    }

    /// One category per built-in key (every key, role and colour), and one
    /// of the user's own.
    fn sample_categories() -> Vec<Category> {
        let roles = [CategoryRole::Spending, CategoryRole::Income, CategoryRole::Saving, CategoryRole::Excluded];
        let mut categories: Vec<Category> = BuiltinCategory::ALL
            .iter()
            .zip(1u64..)
            .map(|(&key, id)| Category {
                id,
                parent_id: (id > 1).then_some(1),
                builtin: Some(key),
                name: (id % 2 == 0).then(|| format!("Category {id}")),
                role: roles[id as usize % roles.len()],
                color: CategoryColor::ALL[id as usize % CategoryColor::ALL.len()],
            })
            .collect();
        categories.push(Category {
            id: 49,
            parent_id: None,
            builtin: None,
            name: Some("Own".to_string()),
            role: CategoryRole::Spending,
            color: CategoryColor::Red,
        });
        categories
    }

    /// Report settings hold one period mode and salary choice: the sample
    /// covers one each, this the encoding of the others.
    #[test]
    fn report_setting_variants_keep_their_encoding() {
        fn encoded<T: serde::Serialize>(value: &T) -> Vec<u8> {
            postcard::to_allocvec(value).unwrap()
        }
        assert_eq!(encoded(&PeriodMode::Salary), [0]);
        assert_eq!(encoded(&PeriodMode::CalendarMonth), [1]);
        assert_eq!(encoded(&PeriodMode::FixedDay(28)), [2, 28]);
        assert_eq!(
            encoded(&SalaryChoice::Automatic { rejected: vec![PayerKey { iban: None, name: "x".to_string() }] }),
            [0, 1, 0, 1, b'x']
        );
        let cadences: Vec<Vec<u8>> = Cadence::ALL.iter().map(encoded).collect();
        assert_eq!(cadences, [[0], [1], [2], [3], [4], [5], [6]]);
    }

    /// The sample holds only some kinds of security: the others' encoding,
    /// which only grows by appending.
    #[test]
    fn security_kinds_keep_their_encoding() {
        let kinds = [
            SecurityKind::Unknown,
            SecurityKind::Stock,
            SecurityKind::Etf,
            SecurityKind::Fund,
            SecurityKind::Bond,
            SecurityKind::Certificate,
            SecurityKind::Warrant,
            SecurityKind::Etc,
            SecurityKind::Other,
        ];
        let encoded: Vec<Vec<u8>> = kinds.iter().map(|kind| postcard::to_allocvec(kind).unwrap()).collect();
        assert_eq!(encoded, [[0], [1], [2], [3], [4], [5], [6], [7], [8]]);
    }

    /// The sample holds two of a plugin's secret kinds: the encoding of
    /// all of them.
    #[test]
    fn plugin_credentials_keep_their_encoding() {
        let kinds = [PluginCredentials::None, PluginCredentials::Password, PluginCredentials::CredentialBundle];
        let encoded: Vec<Vec<u8>> = kinds.iter().map(|kind| postcard::to_allocvec(kind).unwrap()).collect();
        assert_eq!(encoded, [[0], [1], [2]]);
    }

    /// The sample holds one weekday: the encoding of all of them.
    #[test]
    fn weekdays_keep_their_encoding() {
        let encoded: Vec<Vec<u8>> = Weekday::ALL.iter().map(|day| postcard::to_allocvec(day).unwrap()).collect();
        assert_eq!(encoded, [[0], [1], [2], [3], [4], [5], [6]]);
    }

    #[test]
    fn encode_then_decode_round_trips_every_type() {
        let database = sample_database();
        let encoded = encode(&database).unwrap();
        assert_eq!(decode(CURRENT_VERSION, &encoded).unwrap(), database);
    }

    #[test]
    fn decode_rejects_trailing_bytes() {
        let mut encoded = encode(&sample_database()).unwrap().to_vec();
        encoded.push(0);
        assert!(matches!(decode(CURRENT_VERSION, &encoded), Err(DatabaseError::Corrupted(Corruption::Encoding))));
    }

    #[test]
    fn decode_rejects_truncated_payloads() {
        let encoded = encode(&sample_database()).unwrap();
        assert!(matches!(
            decode(CURRENT_VERSION, &encoded[..encoded.len() / 2]),
            Err(DatabaseError::Corrupted(Corruption::Encoding))
        ));
    }

    /// Every 0.0.1 database opens and loses nothing: the 0.0.1 sample
    /// migrates (through versions 2 to 5) to the same content in the current
    /// schema.
    #[test]
    fn the_version_1_fixture_migrates_to_the_sample_without_what_later_versions_added() {
        assert_eq!(decode(1, v1_fixture_plaintext()).unwrap(), sample_database_v1_migrated());
    }

    /// Every 0.0.2 database opens and loses nothing: the version 2 sample
    /// migrates to the same content in the current schema.
    #[test]
    fn the_version_2_fixture_migrates_to_the_sample_without_what_later_versions_added() {
        assert_eq!(decode(2, v2_fixture_plaintext()).unwrap(), sample_database_v2_migrated());
    }

    /// Every database of 0.0.4 to 0.0.6 opens and loses nothing: the version
    /// 3 sample migrates to the same content in the current schema.
    #[test]
    fn the_version_3_fixture_migrates_to_the_sample_without_what_version_4_added() {
        assert_eq!(decode(3, v3_fixture_plaintext()).unwrap(), sample_database_v3_migrated());
    }

    /// Every database of 0.0.7 opens and loses nothing: the version 4 sample
    /// migrates to the same content in the current schema.
    #[test]
    fn the_version_4_fixture_migrates_to_the_sample_without_what_version_5_added() {
        assert_eq!(decode(4, v4_fixture_plaintext()).unwrap(), sample_database_v4_migrated());
    }

    /// Every database of 0.0.8 and 0.0.9 opens and loses nothing: the version
    /// 5 sample migrates to the same content in the current schema.
    #[test]
    fn the_version_5_fixture_migrates_to_the_sample_without_what_version_6_added() {
        assert_eq!(decode(5, v5_fixture_plaintext()).unwrap(), sample_database_v5_migrated());
    }

    /// An update claims nothing about the bank: no list of its orders was
    /// read (which is not "there are none"), and no new service is offered
    /// until the bank says so. Nor does it say how a card is paid or change
    /// a recurring payment.
    #[test]
    fn migrating_starts_with_nothing_of_version_6() {
        for (version, plaintext) in older_fixtures() {
            let migrated = decode(version, plaintext).unwrap();
            assert!(!migrated.account_links.is_empty() && !migrated.payment_orders.is_empty(), "version {version}");
            assert!(migrated.held_orders.is_empty(), "version {version}");
            for account in migrated.accounts() {
                assert_eq!(migrated.held_standing_orders(account.id), HeldList::NeverRead, "version {version}");
                assert_eq!(migrated.held_scheduled_transfers(account.id), HeldList::NeverRead, "version {version}");
                assert_eq!(account.card_payment, None, "version {version}");
            }
            for link in &migrated.account_links {
                assert_eq!(link.extras, BankExtras::default(), "version {version}");
                assert!(link.services.is_none_or(|services| services.more == MoreServices::default()));
            }
            assert!(migrated.bank_connections.iter().all(|connection| connection.services.is_none()));
            let settings = &migrated.report_settings;
            assert!(!settings.manual_recurring.is_empty(), "version {version}");
            assert!(settings.manual_recurring.iter().all(|marked| marked.earlier.is_empty()), "version {version}");
            assert!(settings.rejected_continuations.is_empty(), "version {version}");
        }
    }

    /// An order or a service of a newer version of this schema (numbers this
    /// version doesn't know) is kept as it is.
    #[test]
    fn unknown_numbers_survive_a_round_trip() {
        let encoded = encode(&sample_database()).unwrap();
        let mut database = decode(CURRENT_VERSION, &encoded).unwrap();
        database.settle_after_restore(Timestamp(1_780_000_500));
        let database = decode(CURRENT_VERSION, &encode(&database).unwrap()).unwrap();
        let newer = database.payment_order(46).unwrap();
        let PaymentOrderKind::Other(other) = newer.kind() else { panic!("{newer:?}") };
        assert_eq!((other.number, other.kind()), (60_000, None));
        assert_eq!(other.details, every_shape());
        assert!(!newer.pays() && !newer.is_transfer());
        let services = database.bank_connections[0].services.unwrap();
        assert_eq!((services.offered >> 40, services.needs_tan >> 40), (1, 1));
        assert_eq!(database.account_links[0].services.unwrap().more.offered >> 63, 1);
    }

    /// An update starts no plugin and changes no account by itself: plugins
    /// are not allowed, nothing is approved or trusted, no account is a copy
    /// of another or taken over from another source, and no import was
    /// recorded.
    #[test]
    fn migrating_starts_with_plugins_off_and_nothing_of_version_5() {
        for (version, plaintext) in older_fixtures().into_iter().filter(|(version, _)| *version < 5) {
            let migrated = decode(version, plaintext).unwrap();
            assert!(!migrated.bank_connections.is_empty() && !migrated.account_links.is_empty());
            assert_eq!(*migrated.plugins(), PluginRegistry::default(), "version {version}");
            assert!(!migrated.plugins().allowed(), "version {version}");
            assert!(migrated.bank_connections.iter().all(|c| c.kind.plugin().is_none()), "version {version}");
            assert!(migrated.accounts().all(|account| account.same_as_id().is_none()), "version {version}");
            assert!(migrated.account_links.iter().all(|link| link.source_start.is_none()), "version {version}");
            assert!(migrated.transactions.iter().all(|tx| tx.provenance.import_batch.is_none()), "version {version}");
            assert!(migrated.import_batches().is_empty() && migrated.import_profiles().is_empty());
            assert_eq!((migrated.next_ids.import_batch, migrated.next_ids.import_profile), (0, 0));
        }
    }

    /// An update changes nobody's account list and fetches nothing by
    /// itself.
    #[test]
    fn migrating_switches_totals_and_automatic_statements_off() {
        for (version, plaintext) in older_fixtures().into_iter().filter(|(version, _)| *version < 4) {
            let migrated = decode(version, plaintext).unwrap();
            assert!(!migrated.account_groups.is_empty() && !migrated.account_links.is_empty());
            assert!(migrated.account_groups.iter().all(|group| !group.show_total), "version {version}");
            assert!(
                migrated.account_links.iter().all(|link| link.statement_fetch == StatementFetch::default()),
                "version {version}"
            );
        }
    }

    #[test]
    fn migrating_version_2_keeps_the_depot_data_and_starts_the_address_book_empty() {
        let migrated = decode(2, v2_fixture_plaintext()).unwrap();
        assert!(migrated.contacts().is_empty());
        assert_eq!(migrated.next_ids.contact, 0);
        assert_eq!(migrated.securities.len(), 3);
        assert_eq!(migrated.security_entries.len(), 5);
        assert_eq!(migrated.depot_snapshots.len(), 2);
        assert_eq!(migrated.depot_settings.len(), 1);
        assert_eq!((migrated.next_ids.security, migrated.next_ids.security_entry), (4, 6));
        assert!(migrated.accounts().any(|account| account.account_type == AccountType::Depot));
        assert_eq!(migrated.account(7).unwrap().reference, ReferenceChoice::Account(1));
    }

    /// The committed file of every older version, decrypted.
    fn older_fixtures() -> [(u32, &'static [u8]); 5] {
        [
            (1, v1_fixture_plaintext()),
            (2, v2_fixture_plaintext()),
            (3, v3_fixture_plaintext()),
            (4, v4_fixture_plaintext()),
            (5, v5_fixture_plaintext()),
        ]
    }

    /// Transactions stored before version 3 lack what it keeps: each linked
    /// account reads its last ones again once.
    #[test]
    fn migrating_marks_every_linked_account_to_be_completed() {
        for (version, plaintext) in [(1, v1_fixture_plaintext()), (2, v2_fixture_plaintext())] {
            let migrated = decode(version, plaintext).unwrap();
            assert!(!migrated.account_links.is_empty());
            assert!(migrated.account_links.iter().all(|link| link.backfill_due), "version {version}");
            assert!(migrated.statement_records.is_empty());
        }
    }

    #[test]
    fn migrating_keeps_every_account_type_and_starts_the_depot_data_empty() {
        let migrated = decode(1, v1_fixture_plaintext()).unwrap();
        let types: Vec<AccountType> = migrated.accounts().map(|account| account.account_type).collect();
        assert_eq!(
            types,
            [
                AccountType::Checking,
                AccountType::Savings,
                AccountType::CreditCard,
                AccountType::Cash,
                AccountType::Loan,
                AccountType::Investment
            ]
        );
        let services = migrated.account_links[0].services.unwrap();
        assert_eq!(services.holdings, Availability::BankDecides);
        assert_eq!(services.depot_movements, Availability::BankDecides);
        assert!(!services.holdings_tan_required);
        assert_eq!(services.retention_days, Some(450), "the version 1 fields are kept");
        assert_eq!(migrated.account_links[0].depot_synced_through, None);
        assert!(migrated.securities.is_empty() && migrated.security_entries.is_empty());
        assert!(migrated.depot_snapshots.is_empty() && migrated.depot_settings.is_empty());
        assert_eq!((migrated.next_ids.security, migrated.next_ids.security_entry), (0, 0));
        assert_eq!(migrated.next_ids.account, 7);
    }

    /// An empty database is all zero bytes: one for each list, counter and
    /// setting. Version 6 added two lists, version 5 two counters, two lists
    /// and the plugin registry (three bytes), version 4 nothing an empty
    /// database holds, version 3 a counter and two lists, version 2 two
    /// counters and four lists. So an empty older database is an empty
    /// current one without as many bytes.
    #[test]
    fn empty_older_databases_migrate_to_an_empty_one() {
        let current = encode(&Database::default()).unwrap();
        assert!(current.iter().all(|&byte| byte == 0));
        for (version, appended) in [(5, 2), (4, 9), (3, 9), (2, 12), (1, 18)] {
            let older = &current[..current.len() - appended];
            assert_eq!(decode(version, older).unwrap(), Database::default(), "version {version}");
            let extended = [older, &[0]].concat();
            assert!(
                matches!(decode(version, &extended), Err(DatabaseError::Corrupted(Corruption::Encoding))),
                "version {version}: trailing bytes"
            );
        }
    }

    #[test]
    fn damaged_older_payloads_are_refused() {
        for (version, plaintext) in older_fixtures() {
            assert!(
                matches!(
                    decode(version, &plaintext[..plaintext.len() - 1]),
                    Err(DatabaseError::Corrupted(Corruption::Encoding))
                ),
                "version {version}: truncated"
            );
            let mut extended = plaintext.to_vec();
            extended.push(0);
            assert!(
                matches!(decode(version, &extended), Err(DatabaseError::Corrupted(Corruption::Encoding))),
                "version {version}: extended"
            );
        }
    }

    /// Values no build ever wrote fail the migration, not just the
    /// decoding: here an invalid date, which versions 1 to 5 hold as its
    /// parts and only version 5's migration checks (the older ones' on the
    /// way through it).
    #[test]
    fn invalid_values_in_older_versions_are_refused() {
        let mut database = Database::default();
        let id = database.add_account("Group", "Cash".to_string(), AccountType::Cash, Money::zero(Currency::EUR));
        database.account_mut(id).unwrap().balance_date = Some(Date::new(2026, 2, 28).unwrap());
        let mut current = encode(&database).unwrap().to_vec();
        assert_eq!(decode(CURRENT_VERSION, &current).unwrap(), database);
        // The day is the only byte 28 (the year is two bytes, 212 and 31);
        // the account's `reference` (`Unset`, version 2), its `extras`
        // (none, version 3), `same_as` (none, version 5) and `card_payment`
        // (none, version 6) follow it, and then the group's `show_total`
        // (off, version 4) and the empty lists and settings, among them
        // version 6's `rejected_continuations`: zero bytes up to the
        // counters. The database ends in zero bytes, the last of them
        // version 6's and the seven before it version 5's (see
        // `empty_older_databases_migrate_to_an_empty_one`).
        let day = current.iter().position(|&byte| byte == 28).unwrap();
        assert_eq!(current[day + 1..day + 16], [0; 15]);
        current[day] = 30;
        let v5 = [&current[..day + 4], &current[day + 6..current.len() - 1]].concat();
        let v4 = [&v5[..day + 3], &v5[day + 4..v5.len() - 7]].concat();
        let v3 = [&v4[..day + 3], &v4[day + 4..]].concat();
        let v2 = [&v3[..=day + 1], &v3[day + 3..v3.len() - 3]].concat();
        let v1 = [&v3[..=day], &v3[day + 3..v3.len() - 9]].concat();
        for (version, older) in [(5, v5), (4, v4), (3, v3), (2, v2), (1, v1)] {
            assert!(
                matches!(decode(version, &older), Err(DatabaseError::Corrupted(Corruption::Encoding))),
                "version {version}"
            );
            let mut valid = older;
            valid[day] = 28;
            assert_eq!(decode(version, &valid).unwrap(), database, "version {version}: the valid date");
        }
    }

    #[test]
    fn decode_rejects_versions_no_build_ever_wrote() {
        let encoded = encode(&sample_database()).unwrap();
        assert!(matches!(decode(0, &encoded), Err(DatabaseError::Corrupted(Corruption::UnknownSchema(0)))));
    }
}
