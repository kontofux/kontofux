/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of what the app does with a decoded helper message: the
//! statements a backend read from a file, applied to the database. The
//! decoders themselves are tested in `kontofux-banking`. See
//! `kontofux-fuzz`.

use kontofux_banking::framing::{self, HEADER_LEN};
use kontofux_banking::protocol::{RequestId, ServiceMessage};
use kontofux_banking::{
    AccountData, AccountRef, Balance, FileFormat, ImportedAccount, ImportedFile, RemoteTransaction, Response,
};
use kontofux_banking_app::import;
use kontofux_core::{AccountType, BookingStatus, Currency, Database, Date, Money, Timestamp};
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
    }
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
            skipped_entries: 0,
        },
    }];
    let file = ImportedFile { format: FileFormat::Camt, accounts };
    ServiceMessage::Response { request: RequestId(1), outcome: Ok(Response::Imported(file)) }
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
        if let Ok(ServiceMessage::Response { outcome: Ok(Response::Imported(file)), .. }) =
            framing::decode_message::<ServiceMessage>(payload)
        {
            import_into_database(file);
        }
    });
}
