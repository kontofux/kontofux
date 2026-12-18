/* import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Statement files (docs/architecture.md, "File import"): camt.052/053/054,
//! MT940 and MT942, read by the library's readers (the ones it reads
//! synced statements with) and mapped like a sync ([`crate::mapping`]), so
//! that a file and a sync of the same bookings give the app the same
//! transactions.
//!
//! The file is untrusted: the readers are bounded ([`Limits`]) and run in
//! the bank helper, never in the app. Its format is the one the user named,
//! else the one its content shows; a file that shows none is refused with
//! [`RequestProblem::UnknownFormat`] so that the app asks the user.

use kontofux_banking::types::{FileFormat, ImportFileRequest, ImportedAccount, ImportedFile};
use kontofux_banking::validate::{MAX_CHOICES, MAX_IMPORT_FILE_LEN};
use kontofux_banking::{BankError, BankErrorKind, RequestProblem};
use kontofux_fints_formats::iso20022::Message;
use kontofux_fints_formats::{camt, detect, mt940, Format, Limits, ReadError};

use crate::mapping::accounts::imported_account;
use crate::mapping::Budget;

/// Reads `file`, a statement file (the kind and the hints don't matter:
/// these formats leave nothing open).
///
/// # Errors
///
/// [`BankErrorKind::InvalidRequest`]: the format isn't recognised
/// ([`RequestProblem::UnknownFormat`]), the file can't be read in it, or
/// it names more accounts than one answer may carry;
/// [`BankErrorKind::Unsupported`] for an ISO 20022 document that holds no
/// statement (e.g. a pain.001 transfer).
pub fn read_file(file: &ImportFileRequest) -> Result<ImportedFile, BankError> {
    let format = match file.format {
        Some(format) => format,
        None => recognise(&file.data)?,
    };
    let mut limits = Limits::default();
    limits.max_len = MAX_IMPORT_FILE_LEN;
    let read = match format {
        FileFormat::Camt => camt::read(&file.data, &limits),
        FileFormat::Mt940 | FileFormat::Mt942 => mt940::read(&file.data, &limits),
        // Read by the bank helper's file readers, not by this backend.
        FileFormat::Ofx | FileFormat::Qif => return Err(BankError::unsupported("reading OFX and QIF files")),
    }
    .map_err(|error| unreadable(format, &error))?;
    if read.value.len() > MAX_CHOICES {
        return Err(BankError::new(BankErrorKind::InvalidRequest, "the file holds too many statements"));
    }
    let mut budget = Budget::default();
    let accounts: Vec<ImportedAccount> =
        read.value.iter().map(|statement| imported_account(statement, &mut budget)).collect();
    budget.log_left_out();
    Ok(ImportedFile { format, accounts })
}

/// The format `data` shows.
fn recognise(data: &[u8]) -> Result<FileFormat, BankError> {
    match detect(data) {
        Some(Format::Mt940) => Ok(FileFormat::Mt940),
        Some(Format::Mt942) => Ok(FileFormat::Mt942),
        Some(Format::Iso20022(schema)) => match schema.message() {
            Message::Camt052 | Message::Camt053 | Message::Camt054 => Ok(FileFormat::Camt),
            _ => Err(BankError::unsupported("this kind of ISO 20022 document")),
        },
        _ => Err(BankError::invalid_request(RequestProblem::UnknownFormat, "the file's format isn't recognised")),
    }
}

fn unreadable(format: FileFormat, error: &ReadError) -> BankError {
    let name = match format {
        FileFormat::Camt => "camt",
        FileFormat::Mt940 => "MT940",
        FileFormat::Mt942 => "MT942",
        FileFormat::Ofx => "OFX",
        FileFormat::Qif => "QIF",
    };
    BankError::new(BankErrorKind::InvalidRequest, format!("the file can't be read as {name}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_recognised_from_the_content() {
        let mt940 = b":20:STARTUMS\r\n:25:12030000/202051\r\n:28C:1/1\r\n:60F:C260501EUR0,00\r\n";
        assert_eq!(recognise(mt940).unwrap(), FileFormat::Mt940);
        let mt942 = b":20:STARTDISPE\r\n:25:12030000/202051\r\n:28C:0/1\r\n:34F:EURD0,00\r\n";
        assert_eq!(recognise(mt942).unwrap(), FileFormat::Mt942);
        for message in ["camt.052.001.08", "camt.053.001.08", "camt.054.001.02"] {
            let camt = format!(r#"<?xml version="1.0"?><Document xmlns="urn:iso:std:iso:20022:tech:xsd:{message}"/>"#);
            assert_eq!(recognise(camt.as_bytes()).unwrap(), FileFormat::Camt, "{message}");
        }
    }

    #[test]
    fn a_file_of_no_known_format_is_left_to_the_user() {
        for unknown in [&b"Datum;Betrag\n"[..], b"", b"<?xml version=\"1.0\"?><Other/>"] {
            let error = recognise(unknown).unwrap_err();
            assert_eq!(error.problem, Some(RequestProblem::UnknownFormat), "{unknown:?}");
        }
        let transfer = br#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:pain.001.001.09"/>"#;
        assert_eq!(recognise(transfer).unwrap_err().kind, BankErrorKind::Unsupported);
    }

    #[test]
    fn a_file_that_isnt_what_the_user_said_is_refused() {
        let file = ImportFileRequest::statement(Some(FileFormat::Camt), b":20:STARTUMS\r\n".to_vec());
        let error = read_file(&file).unwrap_err();
        assert_eq!(error.kind, BankErrorKind::InvalidRequest);
        assert!(error.detail.contains("camt"), "{}", error.detail);
    }
}
