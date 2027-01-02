/* import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Statement files (camt, MT940, MT942): the backend reads them in the
//! bank helper ([`kontofux_banking::Request::ImportFile`]), never the app,
//! with the mapping of a bank sync; here what it read becomes the
//! database's [`ParsedStatement`]s, through the same conversion as a sync
//! ([`crate::sync::to_transaction`]), so a file and a sync of the same
//! bookings produce the same transactions and are recognised as duplicates
//! of each other. Applied with [`kontofux_core::Database::import_file`].

use crate::sync::sync_statement;
use kontofux_core::{ImportFormat, ParsedStatement, TransactionSource};

use crate::sync::to_transaction;
use kontofux_banking::protocol::Request;
use kontofux_banking::types::{FileFormat, ImportFileRequest, ImportedAccount, ImportedFile};
use kontofux_banking::ReadHints;

/// The request to read `data`, as `format` or in the format the backend
/// recognises (`None`).
pub fn request(format: Option<FileFormat>, data: Vec<u8>) -> Request {
    Request::ImportFile(ImportFileRequest::statement(format, data))
}

/// [`request`], read with `hints` where the content leaves a choice (the
/// user's encoding, delimiter, a QIF file's order of day and month and its
/// currency).
pub fn request_with_hints(format: Option<FileFormat>, hints: ReadHints, data: Vec<u8>) -> Request {
    Request::ImportFile(ImportFileRequest { hints, ..ImportFileRequest::statement(format, data) })
}

/// The request to read `data` as an import profile someone exported.
pub fn profile_request(data: Vec<u8>) -> Request {
    Request::ImportFile(ImportFileRequest::profile(data))
}

/// What the backend read from a file, as statements to import. MT942
/// entries are pending (the backend reports them so); every entry is
/// marked as imported from a file of its format.
pub fn to_parsed_statements(file: ImportedFile) -> Vec<ParsedStatement> {
    let format = import_format(file.format);
    file.accounts.into_iter().map(|account| to_parsed_statement(account, format)).collect()
}

/// How the database names a file format (MT942 is a kind of MT940).
pub fn import_format(format: FileFormat) -> ImportFormat {
    match format {
        FileFormat::Camt => ImportFormat::Camt,
        FileFormat::Mt940 | FileFormat::Mt942 => ImportFormat::Mt940,
        FileFormat::Ofx => ImportFormat::Ofx,
        FileFormat::Qif => ImportFormat::Qif,
    }
}

/// A table file's bookings, as the app mapped its cells
/// (`kontofux_import::Mapping::map_table`), as the statement to import:
/// every entry marked as imported from a table of `format`
/// ([`ImportFormat::Csv`] or [`ImportFormat::Spreadsheet`]), through the
/// same conversion as a sync's.
pub fn table_statement(mapped: ImportedAccount, format: ImportFormat) -> ParsedStatement {
    to_parsed_statement(mapped, format)
}

fn to_parsed_statement(imported: ImportedAccount, format: ImportFormat) -> ParsedStatement {
    let ImportedAccount { account, bic, currency, owner, data } = imported;
    let transactions = data
        .transactions
        .unwrap_or_default()
        .into_iter()
        .map(|remote| {
            let mut tx = to_transaction(remote);
            tx.provenance.source = TransactionSource::FileImport(format);
            tx
        })
        .collect();
    ParsedStatement {
        iban: account.iban,
        currency: currency.map(|c| c.as_str().to_owned()),
        account_name: owner,
        bic,
        bank_code: account.bank_code,
        account_number: account.account_number,
        closing_balance: data.booked_balance.map(|b| b.amount),
        closing_balance_date: data.booked_balance.and_then(|b| b.date),
        closing_available_balance: data.available_balance.map(|b| b.amount),
        transactions,
        // The backend gives what each statement of a file says on its own.
        record: data.statements.into_iter().next().map(sync_statement).unwrap_or_default(),
        skipped_entries: usize::try_from(data.skipped_entries).unwrap_or(usize::MAX),
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{
        AccountType, BookingStatus, Currency, Database, Date, Money, SyncBalance, SyncBatch, SyncedTransactions,
    };

    use super::*;
    use kontofux_banking::types::{AccountData, AccountRef, Balance, RemoteStatement, RemoteTransaction};

    /// The day imports in these tests happen.
    const IMPORT_DAY: Date = Date::new(2026, 11, 16).unwrap();

    fn day(day: u32) -> Date {
        Date::new(2026, 5, day).unwrap()
    }

    fn remote(bank_ref: &str, status: BookingStatus) -> RemoteTransaction {
        RemoteTransaction {
            booking_date: day(19),
            value_date: Some(day(18)),
            amount: Money::from_minor(-4_250, Currency::EUR),
            status,
            counterparty_name: Some("Stadtwerke Musterstadt".into()),
            counterparty_iban: None,
            counterparty_bic: None,
            purpose: "Abschlag Mai Vertrag 4711".into(),
            end_to_end_reference: Some("E2E-2026-05".into()),
            customer_reference: None,
            mandate_reference: None,
            creditor_id: None,
            purpose_code: None,
            transaction_code: Some("105".into()),
            booking_key: None,
            booking_text: None,
            text_key_extension: None,
            primanota_number: None,
            batch_reference: None,
            return_reason: None,
            bank_ref: Some(bank_ref.into()),
            external_id: None,
            extras: iso_code(),
        }
    }

    fn iso_code() -> kontofux_core::BankExtras {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(kontofux_core::extras::keys::ISO_CODE, "PMNT/RDDT/ESDD");
        extras.build()
    }

    fn imported(entries: Vec<RemoteTransaction>) -> ImportedAccount {
        ImportedAccount {
            account: AccountRef {
                bank_code: Some("12030000".into()),
                account_number: Some("0000202051".into()),
                ..AccountRef::default()
            },
            bic: None,
            currency: Some(Currency::EUR),
            owner: None,
            data: AccountData {
                booked_balance: Some(Balance { amount: Money::from_minor(95_750, Currency::EUR), date: Some(day(19)) }),
                transactions: Some(entries),
                statements: vec![RemoteStatement { day: Some(day(19)), extras: notes() }],
                ..AccountData::default()
            },
        }
    }

    fn notes() -> kontofux_core::BankExtras {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(kontofux_core::extras::keys::NOTES, "Rechnungsabschluss");
        extras.build()
    }

    fn file(format: FileFormat, entries: Vec<RemoteTransaction>) -> ImportedFile {
        ImportedFile { format, accounts: vec![imported(entries)] }
    }

    #[test]
    fn entries_are_marked_as_imported_from_a_file_of_their_format() {
        let source = |format| {
            let statement = to_parsed_statements(file(format, vec![remote("BREF-1", BookingStatus::Booked)])).remove(0);
            statement.transactions[0].provenance.source
        };
        assert_eq!(source(FileFormat::Camt), TransactionSource::FileImport(ImportFormat::Camt));
        assert_eq!(source(FileFormat::Mt942), TransactionSource::FileImport(ImportFormat::Mt940));
    }

    #[test]
    fn a_mapped_table_becomes_a_statement_of_its_format() {
        let statement = table_statement(imported(vec![remote("BREF-1", BookingStatus::Pending)]), ImportFormat::Csv);
        let tx = &statement.transactions[0];
        assert_eq!(tx.provenance.source, TransactionSource::FileImport(ImportFormat::Csv));
        assert_eq!(tx.status, BookingStatus::Pending);
        assert_eq!(statement.closing_balance, Some(Money::from_minor(95_750, Currency::EUR)));
    }

    #[test]
    fn imported_accounts_become_statements_with_their_identifiers_and_closing_balance() {
        let statements = to_parsed_statements(file(FileFormat::Mt940, vec![remote("BREF-1", BookingStatus::Booked)]));
        let statement = &statements[0];
        assert_eq!(statement.bank_code.as_deref(), Some("12030000"));
        assert_eq!(statement.account_number.as_deref(), Some("0000202051"));
        assert_eq!(statement.currency.as_deref(), Some("EUR"));
        assert_eq!(statement.closing_balance, Some(Money::from_minor(95_750, Currency::EUR)));
        assert_eq!(statement.closing_balance_date, Some(day(19)));
        assert_eq!(statement.record, kontofux_core::BankStatement { day: Some(day(19)), extras: notes() });
        let tx = &statement.transactions[0];
        assert_eq!(tx.provenance.source, TransactionSource::FileImport(ImportFormat::Mt940));
        assert_eq!(tx.provenance.bank_ref.as_deref(), Some("BREF-1"));
        assert_eq!(tx.counterparty, "Stadtwerke Musterstadt");
    }

    #[test]
    fn a_file_and_a_sync_of_the_same_booking_are_recognised_as_one() {
        let mut db = Database::default();
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let connection = db.add_bank_connection(
            "Bank".into(),
            kontofux_core::ConnectionKind::FinTsPinTan(kontofux_core::FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "login".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            kontofux_core::BackendId::new("fake").unwrap(),
            None,
        );
        let bank_account = kontofux_core::BankAccount { currency: Some(Currency::EUR), ..Default::default() };
        db.link_bank_accounts(connection, &[(bank_account, kontofux_core::LinkDecision::Link(account))]).unwrap();
        let statement =
            to_parsed_statements(file(FileFormat::Mt940, vec![remote("BREF-1", BookingStatus::Booked)])).remove(0);
        assert_eq!(db.import_transactions(&statement, account, IMPORT_DAY, kontofux_core::Timestamp(0)).imported, 1);
        assert_eq!(db.transactions[0].extras, iso_code(), "what the bank says is stored with it");

        let summary = db
            .apply_sync_batch(SyncBatch {
                connection_id: connection,
                account_id: account,
                fetched_at: kontofux_core::Timestamp(1),
                fetched_on: day(20),
                booked_balance: Some(SyncBalance { amount: Money::from_minor(95_750, Currency::EUR), date: None }),
                available_balance: None,
                balance_details: kontofux_core::BankExtras::default(),
                statements: Vec::new(),
                transactions: Some(SyncedTransactions {
                    from: day(10),
                    to: day(20),
                    entries: vec![to_transaction(remote("BREF-1", BookingStatus::Booked))],
                    complete: true,
                    pending: kontofux_core::PendingReport::WithBooked,
                    pending_list_failure: None,
                    unreadable: false,
                }),
                holdings: None,
                security_movements: None,
                movements_need_tan: None,
            })
            .unwrap();

        assert_eq!((summary.new_transactions, summary.duplicates), (0, 1));
    }
}
