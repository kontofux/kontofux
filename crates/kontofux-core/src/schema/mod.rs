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
// Kontofux has not been released yet, so no database written by a released
// build exists: until the first release the schema stays at version 1 and
// may change in place (regenerate the guard fixture, see
// `tests/fixtures/README.md`). From the first release on, every change of the
// encoding needs a version bump and a tested migration — see
// docs/architecture.md, "Schema versioning and migration policy".

use serde::de::DeserializeOwned;
use zeroize::Zeroizing;

use crate::error::{Corruption, DatabaseError};
use crate::Database;

/// The schema version this build writes (and the only one it reads).
pub(crate) const CURRENT_VERSION: u32 = 1;

/// Decodes a payload of `schema_version`. Newer versions were already
/// refused by the envelope; anything else that isn't [`CURRENT_VERSION`] was
/// never written by any build.
pub(crate) fn decode(schema_version: u32, plaintext: &[u8]) -> Result<Database, DatabaseError> {
    match schema_version {
        CURRENT_VERSION => decode_exact(plaintext),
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
    use crate::fingerprint::FingerprintKey;
    use crate::reports::{
        Budget, BudgetLimit, BuiltinCategory, Cadence, CategoryColor, CategoryRole, CategoryRule, Direction,
        ManualRecurring, OtherAccount, OtherAccountKind, PayeeKey, PayerKey, PeriodMode, PeriodOwner,
        RecurringDecision, RecurringOverride, ReportSettings, RuleCondition, SalaryChoice, ScopePeriod, SeriesKey,
        TransferMark,
    };
    use crate::*;

    /// A database exercising every persisted type and enum variant, with
    /// deterministic content. `tests/fixtures/db-v1-sample.kfxdb` holds
    /// exactly this, so any change to the encoding of `crate::model` makes
    /// the format guard (`current_format_fixture_decodes_to_the_sample`)
    /// fail. Extend it whenever a persisted type or variant is added.
    pub(crate) fn sample_database() -> Database {
        let eur = |minor| Money::from_minor(minor, Currency::EUR);
        let date = |day| Date::new(2026, 5, day).unwrap();
        let fingerprint = TransactionFingerprint {
            key: FingerprintKey::compute(date(3), eur(-420), "Coffee Shop", "Card payment"),
            occurrence: 1,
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
        };
        let some = |s: &str| Some(s.to_string());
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
            },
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

        Database {
            account_groups: vec![AccountGroup {
                id: 1,
                name: "Group".to_string(),
                accounts: [
                    AccountType::Checking,
                    AccountType::Savings,
                    AccountType::CreditCard,
                    AccountType::Cash,
                    AccountType::Loan,
                    AccountType::Investment,
                ]
                .into_iter()
                .zip(1..)
                .map(|(account_type, id)| account(id, account_type))
                .collect(),
            }],
            transactions: vec![
                transaction(1, TransactionSource::Manual),
                transaction(2, TransactionSource::FileImport(ImportFormat::Camt)),
                transaction(3, TransactionSource::FileImport(ImportFormat::Mt940)),
                transaction(4, TransactionSource::BankSync { connection_id: 1 }),
            ],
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
                },
            ],
            account_links: vec![AccountLink {
                account_id: 1,
                connection_id: 1,
                backend_ref: some("account-5"),
                iban: some("DE00100000000012340001"),
                account_number: some("1234"),
                sub_account_id: some("00"),
                last_sync: Some(Timestamp(1_780_000_100)),
                synced_through: Some(date(30)),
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
                }),
            }],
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
                    }),
                    created_at: Timestamp(1_780_000_000),
                })
                .collect(),
            backend_states: vec![BackendState {
                backend: backend(),
                login: "login-1".into(),
                format: 1,
                data: vec![1, 2, 3, 255],
                captured_at: Timestamp(1_780_000_000),
            }],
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
                account: 7,
                group: 2,
                transaction: 9,
                attachment: 4,
                payment_order: 12,
                bank_connection: 5,
                category: 50,
                rule: 3,
                budget: 3,
                other_account: 3,
            },
        }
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

    #[test]
    fn decode_rejects_versions_no_build_ever_wrote() {
        let encoded = encode(&sample_database()).unwrap();
        assert!(matches!(decode(0, &encoded), Err(DatabaseError::Corrupted(Corruption::UnknownSchema(0)))));
    }
}
