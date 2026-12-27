/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The readers of the files a user imports, which run in the bank helper
//! (docs/architecture.md, "File import"): untrusted bytes in, checked and
//! bounded values out.
//!
//! [`WithFileReaders`] wraps the helper's banking backend: it answers
//! [`Request::ImportFile`](kontofux_banking::Request::ImportFile) itself
//! and passes everything else on. A file is read as
//!
//! - a profile file ([`ImportFileKind::Profile`]) by
//!   [`kontofux_import::profile`];
//! - the format the user named, else the one its content shows: a ZIP
//!   archive of statement files ([`bundle`]), OFX ([`ofx`]), QIF ([`qif`]),
//!   or a statement format of the backend (camt, MT940, MT942), whose
//!   readers are the ones it reads synced statements with;
//! - otherwise, if it is text, a table ([`table`]): its cells, for the app
//!   to map.
//!
//! Spreadsheets (XLSX, XLS, ODS) and PDF files are recognised and refused
//! as unsupported. Whatever comes out passes the protocol's validation
//! before it leaves, so a file never makes the helper send something the
//! app would refuse.

#![forbid(unsafe_code)]

pub mod bundle;
mod numbers;
pub mod ofx;
pub mod qif;
pub mod table;
pub mod text;

use kontofux_banking::types::{
    AccountRef, AccountStatementsResult, Capabilities, ConnectionRef, FetchRequest, FetchedData, ImportedFile,
    StatementsRequest,
};
use kontofux_banking::{
    BankBackend, BankError, BankErrorKind, FileContent, FileFormat, HeldListing, ImportFileKind, ImportFileRequest,
    Operation, OrderRequest, OrderResult, PreparedOrder, RequestProblem, SetupRequest, SetupResponse, TableRead,
    Validate,
};
use kontofux_model::{BackendId, ListedStandingOrder, ListedTransfer};

use crate::table::TableError;

// The protocol's bound on profile files is the format's.
const _: () =
    assert!(kontofux_banking::validate::MAX_PROFILE_FILE_LEN == kontofux_import::profile::MAX_PROFILE_FILE_LEN);

/// The start of an old Office (OLE2) file, e.g. an XLS spreadsheet.
const OLE2_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";
const PDF_MAGIC: &[u8] = b"%PDF-";

/// A banking backend that reads imported files itself, beside `B`'s
/// statement formats.
///
/// Every operation but [`BankBackend::import_file`] goes to `B` unchanged;
/// a method added to [`BankBackend`] must be passed on here too.
pub struct WithFileReaders<B> {
    inner: B,
}

impl<B: BankBackend> WithFileReaders<B> {
    pub fn new(inner: B) -> Self {
        Self { inner }
    }
}

impl<B: BankBackend> BankBackend for WithFileReaders<B> {
    fn id(&self) -> BackendId {
        self.inner.id()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        let mut capabilities = self.inner.capabilities()?;
        capabilities.operations.import_files = true;
        Ok(capabilities)
    }

    fn setup(&mut self, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
        self.inner.setup(op, request)
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
        self.inner.fetch_account_data(op, connection, fetch)
    }

    fn fetch_statements(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        request: &StatementsRequest,
    ) -> Result<Vec<AccountStatementsResult>, BankError> {
        self.inner.fetch_statements(op, connection, request)
    }

    fn import_file(&mut self, op: &Operation, file: &ImportFileRequest) -> Result<FileContent, BankError> {
        let inner = &mut self.inner;
        let mut statements = |request: &ImportFileRequest| inner.import_file(op, request);
        let cancelled = || op.check_cancelled().map_err(BankError::from);
        read_file(file, &mut statements, &cancelled)
    }

    fn prepare_order(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
    ) -> Result<PreparedOrder, BankError> {
        self.inner.prepare_order(op, connection, order)
    }

    fn submit_order(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
        prepared: &PreparedOrder,
    ) -> Result<OrderResult, BankError> {
        self.inner.submit_order(op, connection, order, prepared)
    }

    fn list_standing_orders(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ListedStandingOrder>, BankError> {
        self.inner.list_standing_orders(op, connection, account)
    }

    fn list_scheduled_transfers(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ListedTransfer>, BankError> {
        self.inner.list_scheduled_transfers(op, connection, account)
    }
}

/// The backend's reader of its statement formats (camt, MT940, MT942).
pub type StatementReader<'a> = dyn FnMut(&ImportFileRequest) -> Result<FileContent, BankError> + 'a;

/// Reads `file` (see the crate's documentation), with `statements` for the
/// backend's formats; `check_cancelled` is asked between the entries of an
/// archive.
///
/// # Errors
///
/// [`BankErrorKind::InvalidRequest`] for a file that can't be read in its
/// format or is too large in what it holds, with
/// [`RequestProblem::UnknownFormat`] if no format is recognised and with
/// [`RequestProblem::AmbiguousDateOrder`] for a QIF file whose dates leave
/// the order open; [`BankErrorKind::Unsupported`] for a recognised format
/// that isn't read (spreadsheets, PDF, investment statements); whatever the
/// backend's reader returns.
pub fn read_file(
    file: &ImportFileRequest,
    statements: &mut StatementReader<'_>,
    check_cancelled: &dyn Fn() -> Result<(), BankError>,
) -> Result<FileContent, BankError> {
    let content = match file.kind {
        ImportFileKind::Profile => {
            let parsed = kontofux_import::profile::parse(&file.data)
                .map_err(|e| BankError::new(BankErrorKind::InvalidRequest, e.0))?;
            FileContent::Profile(parsed.profile)
        }
        ImportFileKind::Statement => statement_file(file, statements, check_cancelled)?,
    };
    let checked = match &content {
        FileContent::Table(table) => content.validate().and_then(|()| table.check_runs()),
        _ => content.validate(),
    };
    checked.map_err(|e| {
        BankError::new(BankErrorKind::InvalidRequest, format!("the file holds more than an import may carry: {e}"))
    })?;
    Ok(content)
}

fn statement_file(
    file: &ImportFileRequest,
    statements: &mut StatementReader<'_>,
    check_cancelled: &dyn Fn() -> Result<(), BankError>,
) -> Result<FileContent, BankError> {
    let data = file.data.as_slice();
    match file.format {
        Some(FileFormat::Ofx) => return ofx::read(data, &file.hints).map(FileContent::Statements),
        Some(FileFormat::Qif) => return read_qif(file).map(FileContent::Statements),
        Some(FileFormat::Camt | FileFormat::Mt940 | FileFormat::Mt942) => return statements(file),
        None => {}
    }
    if bundle::sniff(data) {
        let mut read_entry = |content: Vec<u8>| bundle_entry(content, statements);
        return bundle::read(data, &mut read_entry, check_cancelled).map(FileContent::Statements);
    }
    if data.starts_with(OLE2_MAGIC) {
        return Err(BankError::unsupported("reading spreadsheet files"));
    }
    if data.starts_with(PDF_MAGIC) {
        return Err(BankError::unsupported("reading PDF statements"));
    }
    if ofx::sniff(data) {
        return ofx::read(data, &file.hints).map(FileContent::Statements);
    }
    let head = String::from_utf8_lossy(&data[..data.len().min(64)]);
    if qif::sniff(&head) {
        return read_qif(file).map(FileContent::Statements);
    }
    match statements(file) {
        Err(error) if error.problem == Some(RequestProblem::UnknownFormat) => read_table(file),
        other => other,
    }
}

fn read_qif(file: &ImportFileRequest) -> Result<ImportedFile, BankError> {
    let decoded = text::decode(&file.data, file.hints.encoding);
    qif::read(&decoded.text, &file.hints)
}

/// An archive's entry: its statements if the backend reads it, `None` if
/// it is no statement file of the backend's formats.
fn bundle_entry(content: Vec<u8>, statements: &mut StatementReader<'_>) -> Result<Option<ImportedFile>, BankError> {
    match statements(&ImportFileRequest::statement(None, content)) {
        Ok(FileContent::Statements(file)) => Ok(Some(file)),
        Ok(_) => Err(BankError::new(BankErrorKind::Backend, "the backend read a statement file as something else")),
        Err(error)
            if error.problem == Some(RequestProblem::UnknownFormat) || error.kind == BankErrorKind::Unsupported =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn unknown_format() -> BankError {
    BankError::invalid_request(RequestProblem::UnknownFormat, "the file's format isn't recognised")
}

fn read_table(file: &ImportFileRequest) -> Result<FileContent, BankError> {
    let decoded = text::decode(&file.data, file.hints.encoding);
    if !text::looks_like_text(&decoded.text) {
        return Err(unknown_format());
    }
    let table = table::read(&decoded.text, file.hints.delimiter).map_err(|error| match error {
        TableError::NotATable => unknown_format(),
        TableError::TooLarge(problem) => BankError::new(BankErrorKind::InvalidRequest, problem),
    })?;
    Ok(FileContent::Table(TableRead {
        encoding: decoded.encoding,
        encoding_source: decoded.source,
        dialect: table.dialect,
        delimiter_requested: file.hints.delimiter.is_some(),
        candidates: table.candidates,
        rows: table.rows,
    }))
}

#[cfg(test)]
mod tests;
