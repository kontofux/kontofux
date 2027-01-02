/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of everything this crate decodes from the other process
//! or from the bank: frames and messages in both directions (and what the
//! client session does with a decoded message), the handshake, forwarded
//! log lines, flicker codes and TAN image headers. See `kontofux-fuzz`;
//! applying imported statements to the database is tested in
//! `kontofux-banking-app`.

use std::io::{self, Cursor, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kontofux_banking::client::{ClientError, ClientSession};
use kontofux_banking::framing::{self, FrameError, HEADER_LEN, MAX_FRAME_LEN, MAX_MESSAGE_LEN};
use kontofux_banking::hhd::FlickerCode;
use kontofux_banking::image::{ImageInfo, TanImage};
use kontofux_banking::log_forward::{encode_record, parse_record};
use kontofux_banking::protocol::{
    CheckpointId, ClientMessage, Handshake, HandshakeReply, PromptId, RequestId, ServiceMessage,
};
use kontofux_banking::sandbox::SandboxReport;
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::types::{
    MovementDirection, MovementIndicator, RemoteDepotMovements, RemoteHoldings, RemotePosition, RemoteSecurity,
    RemoteSecurityMovement, RemoteStatement,
};
use kontofux_banking::{
    AccountData, AccountFetch, AccountFetchResult, AccountRef, Answer, Balance, BankBackend, BankError, BankErrorKind,
    Capabilities, ClientInfo, ConnectionProtocol, ConnectionRef, DateRange, DecoupledPrompt, Event, FetchRequest,
    FieldConversion, FileFormat, ImageFormat, ImportFileRequest, ImportedAccount, InstantStatus, OrderField,
    OrderRequest, OrderResult, OrderSummary, PayeeCheck, PayeeVerificationPrompt, PaymentKind, PaymentOutcome,
    PaymentRequest, PreparedOrder, Prompt, RemoteTransaction, Request, Response, Secret, SecretPrompt, SetupRequest,
    SupportedOperations, SupportedTanKinds, SyncStatements, TanChallenge, TanPrompt, PROTOCOL_VERSION,
};
use kontofux_banking::{AccountHeldOrders, HeldListing, HeldOrdersBatch, HeldOrdersFetch, SyncHeldOrders};
use kontofux_banking::{
    DateOrder, Dialect, DialectCandidate, EncodingSource, FileContent, ReadHints, TableRead, TableRow,
};
use kontofux_banking::{InstantAnswer, InstantOrder, InstantOutcome};
use kontofux_fuzz::{leb128, text, Campaign, TrackingAllocator};
use kontofux_model::extras::{keys, ExactAmount, Key, Moment, Record, TimeOfDay, MAX_EXTRAS_RECORDS};
use kontofux_model::import_profile::{
    ColumnRole, DateFormat, DateSeparator, Delimiter, NumberFormat, PreambleField, PreambleValue, SignRule,
    StatusMeaning, StatusValue, TextEncoding,
};
use kontofux_model::{
    BackendId, BackendState, BankExtras, ConnectionKind, Currency, Date, Decimal, FinTsPinTan, Isin, Money,
    PayeeVerification, PriceUnit, Quantity, QuantityKind, SecurityPrice, Timestamp, Wkn,
};
use kontofux_model::{BookingStatus, ImportProfile};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

/// What reading and decoding one of these (small) frames may allocate at
/// once: the payload buffer grows with the bytes that arrive, and postcard
/// never allocates for a claimed length the payload can't back, so this is
/// far below a frame's size limit whatever the frame claims.
const FRAME_ALLOCATION: usize = 4 << 20;

const DAY: Date = Date::new(2026, 5, 4).unwrap();

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn connection() -> ConnectionRef {
    ConnectionRef {
        kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12345678".into(),
            bic: Some("GENODEF1ABC".into()),
            server_url: "https://fints.invalid/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }),
        backend_ref: Some("1".into()),
    }
}

fn account() -> AccountRef {
    AccountRef {
        backend_ref: Some("3".into()),
        iban: Some("DE02120300000000202051".into()),
        account_number: Some("202051".into()),
        sub_account_id: None,
        bank_code: Some("12030000".into()),
    }
}

fn transaction(minor: i64, bank_ref: &str) -> RemoteTransaction {
    RemoteTransaction {
        booking_date: DAY,
        value_date: Some(DAY),
        amount: eur(minor),
        status: BookingStatus::Booked,
        counterparty_name: Some("Erika Mustermann".into()),
        counterparty_iban: Some("DE02120300000000202051".into()),
        counterparty_bic: None,
        purpose: "Miete Mai".into(),
        end_to_end_reference: Some("KFX0123456789ABCDEF012345".into()),
        customer_reference: None,
        mandate_reference: None,
        creditor_id: None,
        purpose_code: None,
        transaction_code: Some("166".into()),
        booking_key: None,
        booking_text: Some("GUTSCHRIFT".into()),
        text_key_extension: None,
        primanota_number: None,
        batch_reference: None,
        return_reason: None,
        bank_ref: Some(bank_ref.into()),
        external_id: None,
        extras: transaction_extras(),
    }
}

/// Bank data of one text.
fn said(key: Key<str>, text: &str) -> BankExtras {
    let mut extras = BankExtras::builder();
    extras.text(key, text);
    extras.build()
}

/// What a bank says about a transaction, with the parts of a batch.
fn transaction_extras() -> BankExtras {
    let amount = |mantissa, scale| ExactAmount { value: decimal(mantissa, scale), currency: Currency::EUR };
    let mut part = Record::builder();
    part.text(keys::NAME, "Max Mustermann").put(keys::AMOUNT, amount(-1_250, 2));
    let part = part.build().unwrap();
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ISO_CODE, "PMNT/RCDT/ESCT")
        .put(keys::ORIGINAL_AMOUNT, amount(50_005, 3))
        .mark(keys::REVERSAL, true)
        .put(keys::BATCH_COUNT, 12)
        .records(keys::PARTS, vec![part.clone(), part]);
    extras.build()
}

/// What a bank says in a statement: an entry for information with its
/// dates, and the period.
fn statement() -> RemoteStatement {
    let moment = Moment { date: DAY, time: Some(TimeOfDay::new(36_000, Some(120)).unwrap()) };
    let mut entry = Record::builder();
    entry.text(keys::PURPOSE, "Ankündigung").put(keys::BOOKING_DATE, DAY).put(keys::ENTRY_STATUS, 4);
    let mut extras = BankExtras::builder();
    extras
        .text(keys::STATEMENT_ID, "STMT-1")
        .put(keys::CURRENCY, Currency::EUR)
        .put(keys::PERIOD_START, moment)
        .records(keys::INFORMATION_ENTRIES, vec![entry.build().unwrap()]);
    RemoteStatement { day: Some(DAY), extras: extras.build() }
}

fn table_read() -> TableRead {
    let dialect = Dialect { delimiter: Delimiter::Semicolon, quoted: true };
    TableRead {
        encoding: TextEncoding::Windows1252,
        encoding_source: EncodingSource::Guessed,
        dialect,
        delimiter_requested: false,
        candidates: vec![DialectCandidate { dialect, score: 900, columns: 2, run_start: 3, run_len: 20 }],
        rows: vec![],
    }
}

fn import_profile() -> ImportProfile {
    ImportProfile {
        name: "Musterbank".into(),
        header: vec!["Buchungstag".into(), "Betrag".into()],
        preamble_labels: vec!["Kontonummer:".into()],
        encoding: Some(TextEncoding::Iso8859_15),
        delimiter: Some(Delimiter::Semicolon),
        date_format: DateFormat::DayMonthShortYear(DateSeparator::Dot),
        number_format: NumberFormat::DecimalComma,
        sign: SignRule::Direction { outgoing: vec!["S".into()], incoming: vec!["H".into()] },
        columns: vec![ColumnRole::BookingDate, ColumnRole::Amount],
        status_values: vec![StatusValue { text: "Vorgemerkt".into(), meaning: StatusMeaning::Pending }],
        metadata: vec![PreambleValue { label: "Kontonummer:".into(), field: PreambleField::Iban }],
    }
}

fn account_data() -> AccountData {
    AccountData {
        booked_balance: Some(Balance { amount: eur(123_456), date: Some(DAY) }),
        available_balance: Some(Balance { amount: eur(i64::MAX / 2), date: None }),
        transactions: Some(vec![transaction(-4_200, "A1"), transaction(i64::MAX / 4, "A2")]),
        read_range: Some(DateRange { from: DAY, to: None }),
        incomplete: false,
        pending: kontofux_model::PendingReport::Listed,
        pending_list_failure: None,
        skipped_entries: 0,
        holdings: None,
        depot_movements: None,
        balance_details: said(keys::PRODUCT_NAME, "Girokonto"),
        statements: vec![statement()],
        movements_need_tan: false,
    }
}

fn security(isin: Option<&str>) -> RemoteSecurity {
    RemoteSecurity {
        isin: isin.map(|isin| Isin::new(isin).unwrap()),
        wkn: Some(Wkn::new("514000").unwrap()),
        name: "Beispiel AG Namensaktien".into(),
        type_code: Some("1".into()),
        extras: said(keys::ISSUER_COUNTRY, "DE"),
    }
}

fn decimal(mantissa: i64, scale: u8) -> Decimal {
    Decimal::new(mantissa, scale).unwrap()
}

fn movement(reversal: bool) -> RemoteSecurityMovement {
    RemoteSecurityMovement {
        security: security(Some("DE0005140008")),
        direction: MovementDirection::Delivery,
        indicator: MovementIndicator::CorporateAction,
        quantity: Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: decimal(5_000, 0) },
        settlement: Some(eur(-498_750)),
        price: Some(SecurityPrice { value: decimal(9_975, 2), unit: PriceUnit::PercentOfFace }),
        trade_date: Some(DAY),
        settlement_date: None,
        reversal,
        narrative: "Verkauf\nAnleihe".into(),
        extras: said(keys::PRICE_MARKET, "XETR"),
    }
}

/// A depot's data: holdings of a share and a bond, two movements.
fn depot_data() -> AccountData {
    let share = RemotePosition {
        security: security(Some("DE0005140008")),
        quantity: Quantity { kind: QuantityKind::Units, value: decimal(12_345, 3) },
        price: Some(SecurityPrice { value: decimal(1_234, 2), unit: PriceUnit::PerUnit(Currency::EUR) }),
        price_date: Some(DAY),
        market_values: vec![eur(15_234), Money::from_minor(16_000, Currency::new("USD").unwrap())],
        cost_price: Some(SecurityPrice { value: decimal(10, 0), unit: PriceUnit::PerUnit(Currency::EUR) }),
        purchase_date: Some(DAY),
        extras: {
            let mut extras = said(keys::PRICE_MARKET, "XETR").edit();
            extras.put(keys::EXCHANGE_RATE, decimal(108_315, 5));
            extras.build()
        },
    };
    let bond = RemotePosition {
        security: security(None),
        quantity: Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: decimal(10_000, 0) },
        price: Some(SecurityPrice { value: decimal(9_875, 2), unit: PriceUnit::PercentOfFace }),
        price_date: None,
        market_values: vec![],
        cost_price: None,
        purchase_date: None,
        extras: kontofux_model::BankExtras::default(),
    };
    AccountData {
        holdings: Some(RemoteHoldings {
            as_of: Some(DAY),
            as_of_minutes: Some(1_020),
            total_value: Some(eur(1_002_734)),
            positions: vec![share, bond],
            incomplete: false,
            skipped: 1,
            extras: said(keys::STATEMENT_NUMBER, "7"),
        }),
        depot_movements: Some(RemoteDepotMovements {
            read_range: DateRange { from: DAY, to: Some(DAY) },
            entries: vec![movement(false), movement(true)],
            incomplete: true,
            skipped: 0,
            statements: vec![statement()],
        }),
        ..AccountData::default()
    }
}

fn capabilities() -> Capabilities {
    Capabilities {
        backend: BackendId::new("fake").unwrap(),
        backend_name: "Fake".into(),
        components: vec![],
        protocols: vec![ConnectionProtocol::FinTsPinTan],
        verification_of_payee: false,
        operations: SupportedOperations::default(),
        tan_kinds: SupportedTanKinds::default(),
    }
}

fn payment() -> OrderRequest {
    OrderRequest::Transfer(PaymentRequest {
        order_ref: 9,
        account: account(),
        kind: PaymentKind::Scheduled(DAY),
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: eur(100),
        purpose: "Test".into(),
        end_to_end_reference: "KFX0123456789ABCDEF012345".into(),
    })
}

fn prepared() -> PreparedOrder {
    PreparedOrder {
        summary: OrderSummary {
            kind: kontofux_banking::OrderKind::Transfer(PaymentKind::Scheduled(DAY)),
            account_iban: Some("DE89370400440532013000".into()),
            ordering_name: "Max Mustermann".into(),
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: eur(100),
            purpose: "Test".into(),
            end_to_end_reference: None,
            price: None,
        },
        conversions: vec![FieldConversion {
            field: OrderField::OrderingName,
            original: "Max Müller".into(),
            sent: "Max Mueller".into(),
        }],
        recipe: b"KFPO recipe".to_vec(),
    }
}

fn held_payment() -> kontofux_model::HeldPayment {
    kontofux_model::HeldPayment {
        payee_name: "Hausverwaltung".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: Some("BYLADEM1001".into()),
        amount: eur(75_000),
        purpose: "Miete".into(),
        end_to_end_reference: None,
    }
}

fn schedule() -> kontofux_model::StandingOrderSchedule {
    kontofux_model::StandingOrderSchedule {
        period: kontofux_model::StandingOrderPeriod::Monthly,
        cycle: 1,
        execution_day: 99,
        first_execution: Some(DAY),
        last_execution: None,
    }
}

fn listed_standing_order(backend_ref: Option<&str>) -> kontofux_model::ListedStandingOrder {
    kontofux_model::ListedStandingOrder {
        payment: held_payment(),
        schedule: schedule(),
        suspension: Some(kontofux_model::ListedSuspension {
            yearly: true,
            from: Some(DAY),
            end: Some(kontofux_model::StandingOrderSuspension::Executions(2)),
            amount: Some(Money::from_minor(500, Currency::EUR)),
        }),
        change: kontofux_model::Availability::Offered,
        suspend: kontofux_model::Availability::BankDecides,
        delete: kontofux_model::Availability::NotOffered,
        backend_ref: backend_ref.map(str::to_owned),
        extras: BankExtras::default(),
    }
}

fn listed_transfer() -> kontofux_model::ListedTransfer {
    kontofux_model::ListedTransfer {
        payment: held_payment(),
        execution_date: DAY,
        change: kontofux_model::Availability::Offered,
        delete: kontofux_model::Availability::Offered,
        backend_ref: None,
        extras: BankExtras::default(),
    }
}

fn held_standing_order() -> kontofux_model::HeldStandingOrder {
    kontofux_model::HeldStandingOrder { backend_ref: "STO-1".into(), payment: held_payment(), schedule: schedule() }
}

fn returnable_debit() -> kontofux_model::ReturnableDebit {
    kontofux_model::ReturnableDebit {
        payment: held_payment(),
        details: kontofux_model::DebitDetails {
            booked_on: DAY,
            booked_time: None,
            bank_id: Some("D-1".into()),
            transaction_code: Some("NDDT+105".into()),
            mandate_reference: Some("MANDAT-7".into()),
            creditor_id: None,
            value_date: Some(DAY),
        },
        returned: true,
        returned_on: Some(DAY),
    }
}

fn trusted_payee() -> kontofux_model::TrustedPayee {
    kontofux_model::TrustedPayee {
        id: "1".into(),
        entry_name: Some("Miete".into()),
        name: Some("Hausverwaltung".into()),
        iban: Some("DE02120300000000202051".into()),
        bic: Some("BYLADEM1001".into()),
    }
}

fn trusted_payee_change() -> OrderRequest {
    OrderRequest::TrustedPayee {
        order_ref: 13,
        order: kontofux_model::TrustedPayeeOrder::Change {
            entry: trusted_payee(),
            details: kontofux_model::TrustedPayeeDetails {
                entry_name: "Wohnung".into(),
                name: "Hausverwaltung".into(),
                iban: "DE02120300000000202051".into(),
                bic: None,
            },
        },
    }
}

fn exemption_order() -> kontofux_model::ListedExemptionOrder {
    kontofux_model::ListedExemptionOrder {
        certificate: false,
        id: Some("1".into()),
        institution: Some("Fondsgesellschaft".into()),
        bank_code: Some("70022200".into()),
        place: kontofux_model::ExemptionPlace::OtherInstitution,
        valid_from: DAY,
        valid_to: None,
        amount: Some(Money::from_minor(30_000, Currency::EUR)),
        marital_status: Some(kontofux_model::MaritalStatus::MarriedJointly),
        used: Some(Money::from_minor(1_200, Currency::EUR)),
        remaining: Some(Money::from_minor(28_800, Currency::EUR)),
        submitted: Some(DAY),
        has_unread_entry: false,
    }
}

fn exemption_change() -> OrderRequest {
    OrderRequest::Exemption {
        order_ref: 16,
        order: kontofux_model::ExemptionChange::Change {
            held: exemption_order().held().unwrap(),
            details: kontofux_model::ExemptionDetails {
                amount: Money::from_minor(20_000, Currency::EUR),
                valid_from: DAY,
                valid_to: Some(DAY),
                marital_status: kontofux_model::MaritalStatus::MarriedJointly,
                partner_consent: true,
            },
        },
        listed_times: 1,
    }
}

/// The orders on what the bank holds: changing a standing order, deleting
/// a transfer on a later date.
fn held_orders() -> [OrderRequest; 3] {
    let standing = kontofux_banking::StandingOrderRequest {
        order_ref: 10,
        account: account(),
        payee_name: "Hausverwaltung".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: eur(78_000),
        purpose: "Miete".into(),
        end_to_end_reference: "KFX0123456789ABCDEF012346".into(),
        schedule: schedule(),
    };
    [
        OrderRequest::ChangeStandingOrder { held: held_standing_order(), order: standing, effective: Some(DAY) },
        OrderRequest::DeleteScheduled {
            order_ref: 11,
            account: account(),
            held: kontofux_model::HeldTransfer {
                backend_ref: "CSE-1".into(),
                payment: held_payment(),
                execution_date: DAY,
            },
        },
        OrderRequest::ReturnDebit {
            order_ref: 12,
            account: account(),
            payment: held_payment(),
            details: returnable_debit().details,
            reason: kontofux_model::ReturnReason::NoMandate,
        },
    ]
}

fn state() -> BackendState {
    BackendState {
        backend: BackendId::new("fake").unwrap(),
        login: "1".into(),
        format: 1,
        data: b"backend state".to_vec(),
        captured_at: Timestamp(1_780_000_000),
    }
}

fn png() -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    data.extend(200u32.to_be_bytes());
    data.extend(100u32.to_be_bytes());
    data.extend(b"\x08\x06\0\0\0rest");
    data
}

fn jpeg() -> Vec<u8> {
    let mut data = b"\xff\xd8\xff\xe0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0".to_vec();
    data.extend([0xFF, 0xFF, 0xC0, 0, 17, 8, 0, 100, 0, 200]);
    data.extend([3; 10]);
    data
}

fn client_messages() -> Vec<ClientMessage> {
    let request = |id, state: Option<BackendState>, request| ClientMessage::Request {
        id: RequestId(id),
        settled: if state.is_some() { vec!["3".into(), "4".into()] } else { vec![] },
        state,
        client: ClientInfo::default(),
        request,
    };
    vec![
        request(1, None, Request::Capabilities),
        request(
            2,
            Some(state()),
            Request::FetchAccountData {
                connection: connection(),
                fetch: FetchRequest {
                    instant_orders: vec![InstantOrder { order_ref: 5, account: account(), order_id: "IP-1".into() }],
                    held_orders: vec![HeldOrdersFetch {
                        account: account(),
                        standing_orders: true,
                        scheduled_transfers: false,
                        ask_for_tan: true,
                    }],
                    accounts: vec![
                        AccountFetch {
                            account: account(),
                            balances: true,
                            transactions: Some(DateRange { from: DAY, to: None }),
                            holdings: false,
                            pending_list: true,
                            depot_movements: None,
                        },
                        AccountFetch {
                            account: account(),
                            balances: false,
                            transactions: None,
                            holdings: true,
                            pending_list: true,
                            depot_movements: Some(DateRange { from: DAY, to: Some(DAY) }),
                        },
                    ],
                    movements_without_tan: false,
                    statements: vec![account()],
                },
            },
        ),
        request(3, Some(state()), Request::PrepareOrder { connection: connection(), order: payment() }),
        request(6, Some(state()), Request::PrepareOrder { connection: connection(), order: held_orders()[0].clone() }),
        request(7, Some(state()), Request::PrepareOrder { connection: connection(), order: held_orders()[1].clone() }),
        request(8, Some(state()), Request::ListScheduledTransfers { connection: connection(), account: account() }),
        request(11, Some(state()), Request::ListReturnableDebits { connection: connection(), account: account() }),
        request(12, Some(state()), Request::PrepareOrder { connection: connection(), order: held_orders()[2].clone() }),
        request(13, Some(state()), Request::ListTrustedPayees { connection: connection() }),
        request(14, Some(state()), Request::PrepareOrder { connection: connection(), order: trusted_payee_change() }),
        request(15, Some(state()), Request::ListExemptionOrders { connection: connection() }),
        request(16, Some(state()), Request::PrepareOrder { connection: connection(), order: exemption_change() }),
        request(
            4,
            Some(state()),
            Request::SubmitOrder { connection: connection(), order: payment(), prepared: prepared() },
        ),
        request(
            5,
            None,
            Request::ImportFile(ImportFileRequest::statement(Some(FileFormat::Mt940), b":20:STARTUMS".to_vec())),
        ),
        request(
            9,
            None,
            Request::ImportFile(ImportFileRequest {
                hints: ReadHints {
                    encoding: Some(TextEncoding::Utf16Le),
                    delimiter: Some(Delimiter::Tab),
                    date_order: Some(DateOrder::MonthDay),
                    currency: Some(Currency::EUR),
                },
                ..ImportFileRequest::statement(None, b"a\tb".to_vec())
            }),
        ),
        request(10, None, Request::ImportFile(ImportFileRequest::profile(b"name = \"x\"".to_vec()))),
        ClientMessage::Answer { prompt: PromptId(1), answer: Answer::Secret(Secret::new("12345".into())) },
        ClientMessage::Answer { prompt: PromptId(2), answer: Answer::Approved },
        ClientMessage::Answer { prompt: PromptId(3), answer: Answer::Cancel },
        ClientMessage::Answer { prompt: PromptId(4), answer: Answer::CheckNow },
        ClientMessage::Answer { prompt: PromptId(5), answer: Answer::Skip },
        ClientMessage::Cancel { request: RequestId(1) },
        ClientMessage::CheckpointDone { request: RequestId(3), id: CheckpointId(1), stored: true },
        ClientMessage::Shutdown,
    ]
}

fn service_messages() -> Vec<ServiceMessage> {
    let prompt = |id, body| ServiceMessage::Prompt { request: RequestId(1), prompt: PromptId(id), body };
    let tan = |challenge| {
        Prompt::Tan(TanPrompt {
            text: "Bitte TAN eingeben".into(),
            challenge,
            medium: Some("Handy".into()),
            payee_check: None,
            min_len: 6,
            max_len: 6,
            numeric: true,
            skippable: false,
        })
    };
    let response = |outcome| ServiceMessage::Response { request: RequestId(1), outcome };
    vec![
        ServiceMessage::State { request: RequestId(1), state: state() },
        ServiceMessage::Checkpoint { request: RequestId(1), id: CheckpointId(1) },
        ServiceMessage::LoginReport {
            request: RequestId(1),
            report: kontofux_banking::LoginReport {
                services: kontofux_model::MoreServices { offered: 1 << 24, bank_decides: 0, needs_tan: 1 << 63 },
                accounts: vec![],
                tracked_orders: vec![kontofux_model::TrackedOrder {
                    entry: "3".into(),
                    order_ref: Some(9),
                    status: kontofux_model::TrackedStatus::InDoubt(kontofux_model::DoubtReason::NoAnswer),
                    recorded_at: Timestamp(1_780_000_000),
                }],
            },
        },
        ServiceMessage::Transactions {
            request: RequestId(1),
            account: 0,
            transactions: vec![transaction(-4_200, "A1"), transaction(1, "A2")],
        },
        ServiceMessage::DepotMovements { request: RequestId(1), account: 1, movements: vec![movement(false)] },
        ServiceMessage::Ready {
            backend: BackendId::new("fake").unwrap(),
            sandbox: SandboxReport::TurnedOff,
            plugin: None,
        },
        ServiceMessage::Event {
            request: RequestId(1),
            event: Event::LeftOut(kontofux_banking::LeftOut::UnreadableOrders { count: 4 }),
        },
        ServiceMessage::Event {
            request: RequestId(1),
            event: Event::PinChecked { login: "17".into(), accepted: false },
        },
        ServiceMessage::Event {
            request: RequestId(1),
            event: Event::BankMessage { subject: "Hinweis".into(), text: "Neue Bedingungen ab März".into() },
        },
        ServiceMessage::Event {
            request: RequestId(1),
            event: Event::Progress(kontofux_banking::Progress::Statements { account: 1 }),
        },
        ServiceMessage::Event { request: RequestId(1), event: Event::Progress(kontofux_banking::Progress::LoggingIn) },
        ServiceMessage::Event {
            request: RequestId(1),
            event: Event::Progress(kontofux_banking::Progress::TrustedPayees),
        },
        ServiceMessage::Event {
            request: RequestId(1),
            event: Event::Progress(kontofux_banking::Progress::ExemptionOrders),
        },
        prompt(
            1,
            Prompt::Secret(SecretPrompt {
                text: "PIN für login".into(),
                min_len: 5,
                max_len: 20,
                numeric: false,
                login: Some("17".into()),
            }),
        ),
        prompt(2, tan(TanChallenge::Flicker { code: "1784011049063F059876543210041234567844312C303019".into() })),
        prompt(3, tan(TanChallenge::Image(TanImage::new(4, 2, (0..32).collect()).unwrap()))),
        prompt(4, tan(TanChallenge::ChipTanManual { code: Some("0a04123456780312345682".into()) })),
        prompt(
            5,
            Prompt::Decoupled(DecoupledPrompt {
                text: "Freigeben".into(),
                polls_left: Some(9),
                automatic: true,
                retry: true,
                payee_check: Some(PayeeCheck { result: Some(PayeeVerification::Match), detail: String::new() }),
                skippable: false,
            }),
        ),
        prompt(
            6,
            Prompt::PayeeVerification(PayeeVerificationPrompt {
                bank_message: "Name weicht ab".into(),
                check: PayeeCheck {
                    result: Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika M.".into()) }),
                    detail: "Abweichung".into(),
                },
            }),
        ),
        ServiceMessage::PromptClosed { request: RequestId(1), prompt: PromptId(1) },
        response(Ok(Response::Capabilities(capabilities()))),
        response(Ok(Response::AccountData(kontofux_banking::FetchedData {
            accounts: vec![
                kontofux_banking::AccountFetchResult { account: account(), outcome: Ok(account_data()) },
                kontofux_banking::AccountFetchResult { account: account(), outcome: Ok(depot_data()) },
            ],
            held_orders: vec![
                AccountHeldOrders {
                    account: account(),
                    standing_orders: Some(SyncHeldOrders::Read(HeldListing::all(vec![listed_standing_order(None)]))),
                    scheduled_transfers: None,
                },
                AccountHeldOrders {
                    account: account(),
                    standing_orders: Some(SyncHeldOrders::Failed(BankError::cancelled())),
                    scheduled_transfers: None,
                },
                AccountHeldOrders {
                    account: account(),
                    standing_orders: Some(SyncHeldOrders::NotOffered),
                    scheduled_transfers: Some(SyncHeldOrders::NeedsTan),
                },
                AccountHeldOrders {
                    account: account(),
                    standing_orders: Some(SyncHeldOrders::Skipped),
                    scheduled_transfers: Some(SyncHeldOrders::Ended(BankError::cancelled())),
                },
                AccountHeldOrders {
                    account: account(),
                    standing_orders: None,
                    scheduled_transfers: Some(SyncHeldOrders::NotTried),
                },
            ],
            instant_orders: [
                InstantOutcome::Reported { status: InstantStatus::Failed, code: Some(9) },
                InstantOutcome::Reported { status: InstantStatus::InProcess, code: None },
                InstantOutcome::WantsTan,
                InstantOutcome::NotAnswered,
            ]
            .map(|outcome| InstantAnswer { order_ref: 5, outcome })
            .into(),
            statements: [
                SyncStatements::Fetched(kontofux_banking::AccountStatements { left_at_bank: 2 }),
                SyncStatements::Skipped,
                SyncStatements::Failed(BankError::cancelled()),
                SyncStatements::NotTried,
            ]
            .map(|outcome| kontofux_banking::SyncStatementsResult { account: account(), outcome })
            .into(),
        }))),
        response(Ok(Response::Imported(FileContent::Statements(kontofux_banking::ImportedFile {
            format: FileFormat::Camt,
            accounts: vec![ImportedAccount {
                account: AccountRef { backend_ref: None, ..account() },
                bic: Some("GENODEF1ABC".into()),
                currency: Some(Currency::EUR),
                owner: Some("Max Mustermann".into()),
                data: AccountData { balance_details: BankExtras::default(), ..account_data() },
            }],
        })))),
        response(Ok(Response::Imported(FileContent::Table(table_read())))),
        response(Ok(Response::Imported(FileContent::Profile(import_profile())))),
        ServiceMessage::TableRows {
            request: RequestId(1),
            rows: vec![TableRow::from_cells(["Buchungstag", "Betrag"]), TableRow::from_cells(["01.12.26", "-1,00"])],
        },
        response(Err(BankError::invalid_request(kontofux_banking::RequestProblem::AmbiguousDateOrder, "dates"))),
        response(Err(BankError::invalid_request(kontofux_banking::RequestProblem::UnknownFormat, "unknown format"))),
        response(Ok(Response::Prepared(prepared()))),
        response(Ok(Response::StandingOrders(HeldListing::all(vec![listed_standing_order(Some("STO-1"))])))),
        response(Ok(Response::ScheduledTransfers(HeldListing {
            orders: vec![listed_transfer()],
            cut_short: true,
            left_out: 3,
        }))),
        response(Ok(Response::ReturnableDebits(HeldListing::all(vec![returnable_debit()])))),
        response(Ok(Response::TrustedPayees(kontofux_banking::TrustedPayees {
            listing: HeldListing::all(vec![trusted_payee()]),
            changeable: Some(kontofux_model::TrustedPayeeParts { entry_name: true, name: false, account: false }),
        }))),
        response(Ok(Response::ExemptionOrders(HeldListing::all(vec![exemption_order()])))),
        response(Err(BankError::invalid_request(kontofux_banking::RequestProblem::ListedEntryChanged, "changed"))),
        ServiceMessage::HeldOrders {
            request: RequestId(1),
            account: 0,
            orders: HeldOrdersBatch::StandingOrders(vec![listed_standing_order(Some("STO-1"))]),
        },
        ServiceMessage::HeldOrders {
            request: RequestId(1),
            account: 1,
            orders: HeldOrdersBatch::ScheduledTransfers(vec![listed_transfer()]),
        },
        response(Ok(Response::Order(OrderResult {
            order_ref: 9,
            outcome: PaymentOutcome::Accepted,
            payee_verification: Some(PayeeVerification::CloseMatch { suggested_name: Some("Erika M.".into()) }),
            payee_warning_accepted: true,
            instant_status: Some(InstantStatus::InProcess),
            extras: said(keys::ORDER_ID, "ORDER-1"),
        }))),
        response(Err(BankError::new(BankErrorKind::Rejected, "abgelehnt").with_bank_message("9010 Auftrag abgelehnt"))),
        response(Err(BankError::invalid_request(
            kontofux_banking::RequestProblem::CharacterNotAccepted {
                field: OrderField::Purpose,
                character: '€',
                position: 3,
            },
            "purpose",
        ))),
        response(Err(BankError::invalid_request(
            kontofux_banking::RequestProblem::ExecutionDateNotAllowed { earliest: Some(DAY), latest: None },
            "date",
        ))),
        response(Err(BankError::invalid_request(
            kontofux_banking::RequestProblem::NotChangeable(kontofux_model::StandingOrderPart::ExecutionDay),
            "execution day",
        ))),
        ServiceMessage::Statement {
            request: RequestId(1),
            account: 0,
            statement: kontofux_banking::Statement {
                backend_ref: Some("20260131-1".into()),
                media_type: "application/pdf".into(),
                data: b"%PDF-1.7\n%%EOF\n".to_vec(),
                year: Some(2026),
                number: Some(1),
                period_start: None,
                period_end: None,
                extras: said(keys::CLOSING_INFORMATION, "Einwendungen innerhalb von sechs Wochen"),
            },
        },
    ]
}

fn payloads<T: framing::Message>(messages: &[T]) -> Vec<Vec<u8>> {
    messages.iter().map(|message| framing::encode_message(message).unwrap()[HEADER_LEN..].to_vec()).collect()
}

/// Message payloads as the service decodes them (the app is untrusted to
/// the service, too).
#[test]
fn client_messages_decode_safely() {
    Campaign::new("client messages", payloads(&client_messages()))
        .iterations(4_000)
        .max_allocation(FRAME_ALLOCATION)
        .run(|payload| {
            if let Ok(message) = framing::decode_message::<ClientMessage>(payload) {
                // Whatever decodes must encode again (validation is symmetric).
                framing::encode_message(&message).expect("a decoded message is valid");
            }
        });
}

/// Message payloads as the app decodes them, followed by what the app does
/// with a valid one: the client session's checks and, for imported files,
/// the mapping and the import into a database.
#[test]
fn service_messages_decode_and_apply_safely() {
    Campaign::new("service messages", payloads(&service_messages()))
        .iterations(4_000)
        .max_allocation(FRAME_ALLOCATION)
        .run(|payload| {
            let Ok(message) = framing::decode_message::<ServiceMessage>(payload) else { return };
            framing::encode_message(&message).expect("a decoded message is valid");
            if let ServiceMessage::Prompt { body: Prompt::Tan(tan), .. } = &message {
                match &tan.challenge {
                    TanChallenge::Flicker { code } => {
                        let _ = FlickerCode::from_payload(code).map(|code| code.frames());
                    }
                    TanChallenge::Image(image) => {
                        let pixels = image.width() as usize * image.height() as usize;
                        assert_eq!(image.rgba().len(), pixels * TanImage::BYTES_PER_PIXEL);
                    }
                    _ => {}
                }
            }
            // Once against a request without and once against one with a
            // login; a message is consumed, so decode it again.
            let _ = running_session(Request::Capabilities).receive(message);
            if let Ok(message) = framing::decode_message::<ServiceMessage>(payload) {
                let read = Request::Setup(SetupRequest::ReadLogin { connection: connection() });
                let _ = running_session(read).receive(message);
            }
        });
}

/// TAN images as the bank helper decodes them (feature `decode`, which the
/// workspace build turns on through the kontofux-fints backend): mutated
/// PNG and JPEG data never panics the caller, allocates no more than the
/// largest image accepted, and decodes only to the size its header states.
#[cfg(feature = "decode")]
#[test]
fn tan_images_decode_safely() {
    let corpus: [&[u8]; 2] = [include_bytes!("fixtures/tan-4x3.png"), include_bytes!("fixtures/tan-3x2.jpg")];
    Campaign::new("tan images", corpus).iterations(3_000).max_allocation(48 << 20).run(|data| {
        if let Ok(image) = kontofux_banking::image::decode(data) {
            let info = kontofux_banking::image::ImageInfo::read(data).expect("decoded data passed the check");
            assert_eq!((image.width(), image.height()), (info.width, info.height));
        }
    });
}

/// A session running `request` as request 1.
fn running_session(request: Request) -> ClientSession {
    let mut session = ClientSession::new();
    let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
    session.receive_handshake(&reply).unwrap();
    session
        .receive(ServiceMessage::Ready {
            backend: BackendId::new("fake").unwrap(),
            sandbox: SandboxReport::TurnedOff,
            plugin: None,
        })
        .unwrap();
    session.start(request, None, vec![], ClientInfo::default()).unwrap();
    session
}

/// A helper taken over by an imported file (or while answering
/// capabilities) must not be able to replace the stored backend state: the
/// client refuses state in the response to a request that sent none.
#[test]
fn stateless_requests_cannot_return_a_backend_state() {
    let import = Request::ImportFile(ImportFileRequest::statement(Some(FileFormat::Mt940), b":20:X".to_vec()));
    for request in [Request::Capabilities, import] {
        let mut session = running_session(request);
        let state = ServiceMessage::State { request: RequestId(1), state: state() };
        assert!(matches!(session.receive(state), Err(ClientError::Protocol(_))));
    }
}

/// Every byte of every message replaced by a varint claiming a huge length
/// (more than the payload, a 4 GiB and a 64 MiB string or element count):
/// wherever the decoder reads a length or count from it, the claim must
/// fail without a matching allocation.
#[test]
fn huge_declared_lengths_are_refused_without_allocating_them() {
    let all = payloads(&client_messages()).into_iter().chain(payloads(&service_messages()));
    for payload in all {
        for claim in [u64::MAX, u64::from(u32::MAX), MAX_FRAME_LEN as u64] {
            let varint = leb128(claim);
            for at in 0..payload.len() {
                let mut data = payload[..at].to_vec();
                data.extend_from_slice(&varint);
                data.extend_from_slice(&payload[at + 1..]);
                TrackingAllocator::reset_peak();
                let _ = framing::decode_message::<ClientMessage>(&data);
                let _ = framing::decode_message::<ServiceMessage>(&data);
                let peak = TrackingAllocator::peak();
                assert!(peak < FRAME_ALLOCATION, "claim {claim} at {at} of {}: {peak} bytes", payload.len());
            }
        }
    }
}

/// Whole frames (header included) read from a stream, as both ends do.
#[test]
fn frames_read_safely() {
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    for payload in payloads(&client_messages()).into_iter().chain(payloads(&service_messages())) {
        corpus.push(framing::frame_bytes(&payload).unwrap().to_vec());
    }
    corpus.push(framing::frame_bytes(&Handshake::current().encode()).unwrap().to_vec());
    // A header announcing a payload of 1 MiB that never comes, so mutated
    // lengths are near the interesting range.
    corpus.push((1u32 << 20).to_le_bytes().to_vec());
    Campaign::new("frames", corpus).iterations(3_000).max_allocation(FRAME_ALLOCATION).run(|bytes| {
        let mut reader = Cursor::new(bytes);
        for _ in 0..4 {
            match framing::read_frame(&mut reader) {
                Ok(payload) => {
                    assert!(!payload.is_empty() && payload.len() <= MAX_FRAME_LEN);
                    let _ = framing::decode_message::<ClientMessage>(&payload);
                    let _ = framing::decode_message::<ServiceMessage>(&payload);
                }
                Err(FrameError::Closed | FrameError::Io(_) | FrameError::BadLength(_)) => break,
                Err(other) => panic!("read_frame doesn't decode: {other}"),
            }
        }
    });
}

#[test]
fn handshakes_decode_safely() {
    let corpus = [
        Handshake::current().encode(),
        HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode(),
        HandshakeReply { version: 1, accepted: false }.encode(),
    ];
    Campaign::new("handshakes", corpus).iterations(2_000).run(|bytes| {
        if let Some(handshake) = Handshake::decode(bytes) {
            assert_eq!(handshake.encode(), bytes);
        }
        if let Some(reply) = HandshakeReply::decode(bytes) {
            assert_eq!(reply.encode(), bytes);
        }
        let _ = ClientSession::new().receive_handshake(bytes);
    });
}

/// A backend that supports nothing: the service loop itself is the target.
struct NothingBackend;

impl BankBackend for NothingBackend {
    fn id(&self) -> BackendId {
        BackendId::new("nothing").unwrap()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(capabilities())
    }
}

/// The service's output, kept to check that it stays a frame stream.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whole sessions (handshake and messages) as the helper reads them.
#[test]
fn service_sessions_survive_mutated_input() {
    let handshake = framing::frame_bytes(&Handshake::current().encode()).unwrap().to_vec();
    let session = |messages: &[ClientMessage]| {
        let mut bytes = handshake.clone();
        for message in messages {
            bytes.extend_from_slice(&framing::encode_message(message).unwrap());
        }
        bytes
    };
    let messages = client_messages();
    let mut capabilities_then_shutdown = client_messages();
    capabilities_then_shutdown.truncate(1);
    capabilities_then_shutdown.push(ClientMessage::Shutdown);
    let corpus = [
        session(&messages[..1]),
        session(&messages[1..2]),
        session(&capabilities_then_shutdown),
        session(&messages[4..]),
    ];
    let config = ServiceConfig {
        handshake_timeout: Duration::from_secs(5),
        prompt_timeout: Duration::from_millis(50),
        ..ServiceConfig::default()
    };
    Campaign::new("service sessions", corpus).iterations(400).run(|bytes| {
        let output = Output::default();
        let input: Box<dyn Read + Send> = Box::new(Cursor::new(bytes.to_vec()));
        let _ = serve(NothingBackend, input, output.clone(), config.clone());
        // Everything the service wrote is a sequence of complete frames.
        let written = output.0.lock().unwrap().clone();
        let mut reader = Cursor::new(&written[..]);
        loop {
            match framing::read_frame(&mut reader) {
                Ok(_) => {}
                Err(FrameError::Closed) => break,
                Err(e) => panic!("the service wrote a broken frame: {e}"),
            }
        }
    });
}

/// Log lines forwarded by the helper (the app parses them).
#[test]
fn log_records_parse_safely() {
    let corpus = [
        encode_record(log::Level::Info, "kontofux_banking", "sync: 3 accounts"),
        encode_record(log::Level::Error, "kontofux_fints::dialog", "9010 - Auftrag abgelehnt\nzweite Zeile"),
        "garbage".to_owned(),
    ];
    Campaign::new("log records", corpus).iterations(3_000).max_allocation(1 << 20).run(|bytes| {
        let _ = parse_record(&text(bytes));
    });
}

/// Flicker codes from the bank, both as raw HHD challenge and as encoded
/// payload, and the frames drawn from a valid one.
#[test]
fn flicker_codes_parse_safely() {
    let corpus = [
        "039870110490631098765432100812345678041,00",
        "018081234567806123456",
        "1784011049063F059876543210041234567844312C303019",
        "0a04123456780312345682",
        "",
    ];
    Campaign::new("flicker codes", corpus)
        .dictionary(["0", "F", "1784", "C", ",", "41", "8"])
        .iterations(5_000)
        .max_allocation(1 << 20)
        .run(|bytes| {
            let input = text(bytes);
            for code in [FlickerCode::from_challenge(&input), FlickerCode::from_payload(&input)].into_iter().flatten() {
                let frames = code.frames();
                assert!(!frames.is_empty());
                // A valid code survives its own encoding.
                let again = FlickerCode::from_payload(&code.payload()).expect("an encoded code parses");
                assert_eq!(again.payload(), code.payload());
            }
        });
}

/// TAN image headers (signature sniffing and dimensions).
#[test]
fn tan_images_are_checked_safely() {
    let mut hidden_frame = b"\xff\xd8\xff\x00\x00\x0f\xff\xc0\x00\x0b\x08\xff\xff\xff\xff\x01\x01\x11\x00".to_vec();
    hidden_frame.extend(&jpeg()[2..]);
    Campaign::new("tan images", [png(), jpeg(), hidden_frame, Vec::new()])
        .dictionary([&b"\xff\xd8"[..], b"\xff\xc0", b"\xff\xda", b"\xff\x00", b"IHDR"])
        .iterations(5_000)
        .max_allocation(1 << 20)
        .run(|data| {
            if let Ok(info) = ImageInfo::read(data) {
                assert!(info.width > 0 && info.height > 0);
                assert_eq!(ImageFormat::sniff(data), Some(info.format));
            }
        });
    // The seed hiding a 65535 × 65535 frame header behind `FF 00`.
    let mut hidden_frame = b"\xff\xd8\xff\x00\x00\x0f\xff\xc0\x00\x0b\x08\xff\xff\xff\xff\x01\x01\x11\x00".to_vec();
    hidden_frame.extend(&jpeg()[2..]);
    assert!(ImageInfo::read(&hidden_frame).is_err());
}

/// Regression: a frame of the largest size full of minimal transactions
/// decoded into about a gigabyte before validation. Now such messages are
/// limited to [`MAX_MESSAGE_LEN`]: measured on a smaller frame, what a full
/// one decodes into stays within a budget.
#[test]
fn a_full_message_frame_decodes_into_bounded_memory() {
    const BUDGET: usize = 256 << 20;
    let minimal = RemoteTransaction {
        value_date: None,
        counterparty_name: None,
        counterparty_iban: None,
        end_to_end_reference: None,
        transaction_code: None,
        booking_text: None,
        bank_ref: None,
        purpose: String::new(),
        extras: BankExtras::default(),
        ..transaction(1, "x")
    };
    // The bank data that decode into the most for their size: many records
    // of one value without content.
    let mut reversed = Record::builder();
    reversed.mark(keys::REVERSAL, true);
    let records = vec![reversed.build().unwrap(); MAX_EXTRAS_RECORDS];
    let mut extras = BankExtras::builder();
    extras.records(keys::INFORMATION_ENTRIES, records.clone()).records(keys::UNUSABLE_ENTRIES, records);
    let full_of_records = RemoteStatement { day: None, extras: extras.build() };
    let with =
        |transactions, statements| AccountData { transactions: Some(transactions), statements, ..account_data() };
    decodes_within(BUDGET, with(vec![minimal; 20_000], vec![]));
    decodes_within(BUDGET, with(vec![], vec![full_of_records; 50]));
}

/// Checks what a full frame of `data` decodes into, measured on a smaller
/// one.
fn decodes_within(budget: usize, data: AccountData) {
    let response = ServiceMessage::Response {
        request: RequestId(1),
        outcome: Ok(Response::AccountData(vec![AccountFetchResult { account: account(), outcome: Ok(data) }].into())),
    };
    let frame = framing::encode_message(&response).unwrap();
    let payload = &frame[HEADER_LEN..];

    TrackingAllocator::reset_held_peak();
    let decoded = framing::decode_message::<ServiceMessage>(payload).unwrap();
    let held = TrackingAllocator::held_peak();
    drop(decoded);

    if TrackingAllocator::is_active() {
        let full = held as f64 * (MAX_MESSAGE_LEN as f64 / payload.len() as f64);
        assert!(full < budget as f64, "a full frame would decode into {} MiB", full as usize >> 20);
    }
    // A frame above the limit is refused before decoding.
    let mut oversized = payload.to_vec();
    oversized.resize(MAX_MESSAGE_LEN + 1, 0);
    TrackingAllocator::reset_held_peak();
    assert!(matches!(framing::decode_message::<ServiceMessage>(&oversized), Err(FrameError::Decode)));
    assert!(TrackingAllocator::held_peak() < 1 << 20);
}

/// Regression test: a frame header announcing a large payload, followed by
/// a few bytes, makes the reader allocate for the bytes that arrived, not
/// for the announced length.
#[test]
fn announced_frame_lengths_dont_allocate() {
    let mut frame = (60u32 << 20).to_le_bytes().to_vec();
    frame.extend_from_slice(b"short");
    TrackingAllocator::reset_peak();
    assert!(matches!(framing::read_frame(&mut &frame[..]), Err(FrameError::Io(_))));
    assert!(TrackingAllocator::peak() < 1 << 20, "reading allocated {} bytes", TrackingAllocator::peak());
}
