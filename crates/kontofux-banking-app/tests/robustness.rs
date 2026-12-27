/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of what the app does with a decoded helper message: the
//! statements a backend read from a file, and a depot's holdings and
//! movements from a sync, applied to the database. The decoders themselves
//! are tested in `kontofux-banking`. See `kontofux-fuzz`.

use kontofux_banking::framing::{self, HEADER_LEN};
use kontofux_banking::protocol::{RequestId, ServiceMessage};
use kontofux_banking::types::{
    MovementDirection, MovementIndicator, RemoteDepotMovements, RemoteHoldings, RemotePosition, RemoteSecurity,
    RemoteSecurityMovement,
};
use kontofux_banking::{
    AccountData, AccountFetchResult, AccountRef, Balance, DateRange, FileContent, FileFormat, ImportedAccount,
    ImportedFile, RemoteTransaction, Response,
};
use kontofux_banking_app::{import, sync};
use kontofux_core::extras::{keys, ExactAmount, Record};
use kontofux_core::{
    AccountType, BackendId, BankAccount, BankExtras, BookingStatus, ConnectionKind, Currency, Database, Date, Decimal,
    FinTsPinTan, Isin, LinkDecision, Money, PriceUnit, Quantity, QuantityKind, SecurityPrice, SyncBatch, Timestamp,
    Wkn,
};
use kontofux_fuzz::{Campaign, TrackingAllocator};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

/// The day imports in these tests happen.
const IMPORT_DAY: Date = Date::new(2026, 11, 16).unwrap();

const DAY: Date = Date::new(2026, 5, 4).unwrap();

/// What decoding and applying one of these (small) messages may allocate
/// at once (the same bound as for the frames in `kontofux-banking`).
const FRAME_ALLOCATION: usize = 4 << 20;

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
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
        extras: said_about_a_transaction(),
    }
}

/// Bank data with every shape a transaction has.
fn said_about_a_transaction() -> BankExtras {
    let amount = ExactAmount { value: "50.005".parse().unwrap(), currency: Currency::EUR };
    let mut part = Record::builder();
    part.text(keys::NAME, "Max Mustermann").put(keys::AMOUNT, amount);
    let mut extras = BankExtras::builder();
    extras
        .text(keys::ISO_CODE, "PMNT/RCDT/ESCT")
        .put(keys::ORIGINAL_AMOUNT, amount)
        .mark(keys::REVERSAL, true)
        .put(keys::BATCH_COUNT, 12)
        .records(keys::PARTS, vec![part.build().unwrap()]);
    extras.build()
}

fn imported_response() -> ServiceMessage {
    let accounts = vec![ImportedAccount {
        account: AccountRef {
            backend_ref: None,
            iban: Some("DE02120300000000202051".into()),
            account_number: Some("202051".into()),
            sub_account_id: None,
            bank_code: Some("12030000".into()),
        },
        bic: Some("GENODEF1ABC".into()),
        currency: Some(Currency::EUR),
        owner: Some("Max Mustermann".into()),
        data: AccountData {
            booked_balance: Some(Balance { amount: eur(123_456), date: Some(DAY) }),
            available_balance: Some(Balance { amount: eur(i64::MAX / 2), date: None }),
            transactions: Some(vec![transaction(-4_200, "A1"), transaction(i64::MAX / 4, "A2")]),
            read_range: None,
            incomplete: false,
            pending: kontofux_core::PendingReport::WithBooked,
            pending_list_failure: None,
            skipped_entries: 0,
            holdings: None,
            depot_movements: None,
            balance_details: kontofux_core::BankExtras::default(),
            statements: Vec::new(),
            movements_need_tan: false,
        },
    }];
    let file = ImportedFile { format: FileFormat::Camt, accounts };
    ServiceMessage::Response { request: RequestId(1), outcome: Ok(Response::Imported(FileContent::Statements(file))) }
}

fn import_into_database(file: ImportedFile) {
    let mut db = Database::default();
    let id = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
    for statement in import::to_parsed_statements(file) {
        let _ = db.match_import_account(&statement);
        let _ = db.import_transactions(&statement, id, IMPORT_DAY, Timestamp(0));
    }
}

/// Whatever a (validated) import response holds, turning it into
/// statements and importing them neither panics nor allocates without
/// bound.
#[test]
fn imported_statements_apply_safely() {
    let payload = framing::encode_message(&imported_response()).unwrap()[HEADER_LEN..].to_vec();
    Campaign::new("imported statements", [payload]).iterations(4_000).max_allocation(FRAME_ALLOCATION).run(|payload| {
        if let Ok(ServiceMessage::Response { outcome: Ok(Response::Imported(FileContent::Statements(file))), .. }) =
            framing::decode_message::<ServiceMessage>(payload)
        {
            import_into_database(file);
        }
    });
}

fn security(isin: Option<&str>, name: &str) -> RemoteSecurity {
    RemoteSecurity {
        isin: isin.map(|isin| Isin::new(isin).unwrap()),
        wkn: Some(Wkn::new("514000").unwrap()),
        name: name.into(),
        type_code: Some("111".into()),
        extras: kontofux_core::BankExtras::default(),
    }
}

fn units(mantissa: i64, scale: u8) -> Quantity {
    Quantity { kind: QuantityKind::Units, value: Decimal::new(mantissa, scale).unwrap() }
}

fn per_unit(mantissa: i64, scale: u8) -> SecurityPrice {
    SecurityPrice { value: Decimal::new(mantissa, scale).unwrap(), unit: PriceUnit::PerUnit(Currency::EUR) }
}

fn movement(direction: MovementDirection, reversal: bool) -> RemoteSecurityMovement {
    RemoteSecurityMovement {
        security: security(Some("DE0005140008"), "Beispiel AG"),
        direction,
        indicator: MovementIndicator::Settlement,
        quantity: units(155, 1),
        settlement: Some(eur(-186_000)),
        price: Some(per_unit(120, 0)),
        trade_date: Some(DAY),
        settlement_date: None,
        reversal,
        narrative: "Kauf\nXETRA".into(),
        extras: kontofux_core::BankExtras::default(),
    }
}

/// A depot's sync result: holdings of a share and a bond, a purchase, a
/// sale and its reversal.
fn depot_response() -> ServiceMessage {
    let share = RemotePosition {
        security: security(Some("DE0005140008"), "Beispiel AG"),
        quantity: units(155, 1),
        price: Some(per_unit(12_345, 2)),
        price_date: Some(DAY),
        market_values: vec![eur(191_348)],
        cost_price: Some(per_unit(120, 0)),
        purchase_date: Some(DAY),
        extras: kontofux_core::BankExtras::default(),
    };
    let bond = RemotePosition {
        security: security(None, "Beispiel Finance 4,25% 2024(2031)"),
        quantity: Quantity { kind: QuantityKind::FaceAmount(Currency::EUR), value: Decimal::new(5_000, 0).unwrap() },
        price: Some(SecurityPrice { value: Decimal::new(101_375, 3).unwrap(), unit: PriceUnit::PercentOfFace }),
        price_date: None,
        market_values: vec![eur(506_875)],
        cost_price: None,
        purchase_date: None,
        extras: kontofux_core::BankExtras::default(),
    };
    let data = AccountData {
        holdings: Some(RemoteHoldings {
            as_of: Some(DAY),
            as_of_minutes: Some(1_050),
            total_value: Some(eur(698_223)),
            positions: vec![share, bond],
            incomplete: false,
            skipped: 0,
            extras: kontofux_core::BankExtras::default(),
        }),
        depot_movements: Some(RemoteDepotMovements {
            read_range: DateRange { from: Date::new(2026, 2, 1).unwrap(), to: Some(DAY) },
            entries: vec![
                movement(MovementDirection::Receipt, false),
                movement(MovementDirection::Delivery, false),
                movement(MovementDirection::Delivery, true),
            ],
            incomplete: false,
            skipped: 0,
            statements: Vec::new(),
        }),
        ..AccountData::default()
    };
    let result = AccountFetchResult { account: AccountRef::default(), outcome: Ok(data) };
    ServiceMessage::Response { request: RequestId(1), outcome: Ok(Response::AccountData(vec![result].into())) }
}

/// A database with a depot linked to a connection: its ids.
fn database_with_depot() -> (Database, u64, u64) {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.invalid/".into(),
        user_id: "user".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), None);
    let depot = db.add_account("Investments", "Depot".into(), AccountType::Depot, eur(0));
    let remote = BankAccount { backend_ref: Some("depot".into()), ..BankAccount::default() };
    db.link_bank_accounts(connection, &[(remote, LinkDecision::Link(depot))]).unwrap();
    (db, connection, depot)
}

/// Whatever a (validated) depot sync result holds, applying it twice (as
/// two syncs would) neither panics nor allocates without bound.
#[test]
fn synced_depot_data_applies_safely() {
    let payload = framing::encode_message(&depot_response()).unwrap()[HEADER_LEN..].to_vec();
    Campaign::new("synced depot data", [payload]).iterations(3_000).max_allocation(FRAME_ALLOCATION).run(|payload| {
        let Ok(ServiceMessage::Response { outcome: Ok(Response::AccountData(results)), .. }) =
            framing::decode_message::<ServiceMessage>(payload)
        else {
            return;
        };
        let (mut db, connection_id, account_id) = database_with_depot();
        for result in results.accounts {
            let Ok(data) = result.outcome else { continue };
            for fetched_on in [DAY, IMPORT_DAY] {
                let batch = SyncBatch {
                    connection_id,
                    account_id,
                    fetched_at: Timestamp(0),
                    fetched_on,
                    booked_balance: None,
                    available_balance: None,
                    balance_details: kontofux_core::BankExtras::default(),
                    statements: Vec::new(),
                    transactions: None,
                    holdings: data.holdings.clone().map(sync::sync_holdings),
                    security_movements: data.depot_movements.clone().map(|m| sync::sync_movements(m, fetched_on)),
                    movements_need_tan: None,
                };
                let _ = db.apply_sync_batch(batch);
            }
        }
        for id in db.depot_position_ids(account_id) {
            let _ = db.depot_position(account_id, id);
        }
    });
}
