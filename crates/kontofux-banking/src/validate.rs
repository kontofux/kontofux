/* validate.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Strict validation of protocol messages.
//!
//! Both ends of the protocol treat the other as untrusted: every decoded
//! message is checked against these limits before it is used, and messages
//! are checked before they are sent, so a bug on one side shows up as a
//! clear error instead of as surprising data on the other.

use std::fmt;

use kontofux_model::extras::Scope;
use kontofux_model::{BackendState, BankExtras, Currency, Money, PriceUnit, Quantity, QuantityKind, SecurityPrice};

use crate::display;

/// Largest encoded frame, in bytes (length prefix not included). Only
/// messages whose size is a byte string (backend state, a document, a file
/// to import) may be this large; every other message must fit in
/// [`MAX_MESSAGE_LEN`] (see [`crate::framing`]).
pub const MAX_FRAME_LEN: usize = 64 << 20;
/// Largest encoded frame of a message that consists of many small parts
/// (e.g. transactions), which decode into several times their encoded
/// size.
pub const MAX_MESSAGE_LEN: usize = 8 << 20;
/// Largest backend state blob, in bytes.
pub const MAX_STATE_LEN: usize = 32 << 20;
/// Largest encoded TAN image the helper decodes, in bytes.
pub const MAX_IMAGE_LEN: usize = 8 << 20;
/// Largest document (e.g. an e-statement PDF), in bytes.
pub const MAX_DOCUMENT_LEN: usize = 16 << 20;
/// Where the header of a PDF document may start at the latest (PDF 1.7,
/// annex H.3).
const PDF_HEADER_WINDOW: usize = 1024;
/// Largest total size of the documents the app stores at one checkpoint,
/// with what the bank says about each
/// ([`crate::types::Statement::stored_len`]). They travel in frames of their
/// own ahead of it ([`crate::protocol::ServiceMessage::Statement`]), so this
/// bounds memory, not a frame.
pub const MAX_STATEMENT_BYTES_PER_CHECKPOINT: usize = 256 << 20;
/// Largest total size of the documents of one request, over all its
/// checkpoints, counted the same way: years of statements of several
/// accounts fit many times, a helper taken over can't fill the disk.
pub const MAX_STATEMENT_BYTES_PER_REQUEST: usize = 1 << 30;
/// Most statements the app stores at one checkpoint.
pub const MAX_STATEMENTS_PER_CHECKPOINT: usize = 4096;
/// Largest statement file sent for parsing ([`crate::ImportFileRequest`]).
pub const MAX_IMPORT_FILE_LEN: usize = kontofux_model::MAX_IMPORT_FILE_LEN;
/// Largest import profile file ([`crate::ImportFileKind::Profile`]).
pub const MAX_PROFILE_FILE_LEN: usize = 64 << 10;
/// Most account statements one imported file may hold
/// ([`crate::ImportedFile::accounts`]): a ZIP archive of a few years of
/// daily statements. At least [`MAX_CHOICES`], so the index of any result a
/// [`crate::protocol::ServiceMessage::Transactions`] frame names is below
/// it.
pub const MAX_IMPORTED_STATEMENTS: usize = 1024;
/// Most rows of a table file ([`crate::TableRead`]).
pub const MAX_TABLE_ROWS: usize = 200_000;
/// Most cells of one row of a table.
pub const MAX_TABLE_COLUMNS: usize = kontofux_model::import_profile::MAX_COLUMNS;
/// Longest cell of a table, in bytes.
pub const MAX_TABLE_CELL_LEN: usize = 4 << 10;
/// Most cells of a table, over all its rows.
pub const MAX_TABLE_CELLS: usize = 4 << 20;
/// Most text of a table, over all its cells, in bytes: with the cells'
/// offsets and the rows' own size a table takes about twice a file of
/// [`MAX_IMPORT_FILE_LEN`] at most.
pub const MAX_TABLE_TEXT: usize = 32 << 20;
/// Most rows in one frame ([`crate::protocol::ServiceMessage::TableRows`]).
pub const MAX_TABLE_ROWS_PER_FRAME: usize = 10_000;
/// Longest title, label or short identifier, in bytes.
pub const MAX_SHORT_TEXT: usize = 1024;
/// Longest message text (prompt text, purpose, bank messages), in bytes.
pub const MAX_LONG_TEXT: usize = 64 << 10;
/// Longest secret (PIN, password, TAN), in bytes.
pub const MAX_SECRET_LEN: usize = 1024;
/// Longest credential bundle a plugin may be given
/// ([`crate::Prompt::Credential`]: an API key and private key), in bytes.
/// Only that prompt's answer may be this long; every other secret is held
/// to [`MAX_SECRET_LEN`].
pub const MAX_CREDENTIAL_LEN: usize = 8 << 10;
/// Longest message a plugin adds to one of its prompts, in bytes: one
/// plain line, shown below Kontofux's own words.
pub const MAX_PLUGIN_MESSAGE_LEN: usize = 512;
/// Most entries in one list of a message (e.g. the transactions of one
/// account in one fetch).
pub const MAX_ITEMS: usize = 100_000;
/// Most transactions in one frame
/// ([`crate::protocol::ServiceMessage::Transactions`]).
pub const MAX_TRANSACTIONS_PER_FRAME: usize = 10_000;
/// Most transactions in one response, over all its accounts. They travel in
/// frames of their own ahead of it, so this bounds memory, not a frame.
pub const MAX_TRANSACTIONS_TOTAL: usize = 200_000;
/// Most positions of one depot's statement of holdings.
pub const MAX_DEPOT_POSITIONS: usize = 5_000;
/// Most positions in one response, over all its depots. Positions travel
/// in the response itself: with [`MAX_SECURITY_NAME_LEN`] and
/// [`MAX_SECURITY_TYPE_CODE_LEN`] they stay well within its frame.
pub const MAX_POSITIONS_TOTAL: usize = 10_000;
/// Most movements of one depot in one fetch, and in one response over all
/// its depots. They travel in frames of their own ahead of it
/// ([`crate::protocol::ServiceMessage::DepotMovements`]).
pub const MAX_DEPOT_MOVEMENTS: usize = 20_000;
/// Most depot movements in one frame.
pub const MAX_MOVEMENTS_PER_FRAME: usize = 5_000;
/// Longest name of a security, in bytes (banks give four lines of 35
/// characters at most).
pub const MAX_SECURITY_NAME_LEN: usize = 256;
/// Longest code of a type of security, in bytes.
pub const MAX_SECURITY_TYPE_CODE_LEN: usize = 35;
/// Longest text of a depot movement, in bytes.
pub const MAX_NARRATIVE_LEN: usize = 1024;
/// Most market values of one position (one per currency the bank values
/// it in).
pub const MAX_MARKET_VALUES: usize = 4;
/// Most statements of one account whose content beyond the transactions
/// travels ([`crate::types::RemoteStatement`]): more than ten years of one
/// per booking day.
pub const MAX_STATEMENT_RECORDS: usize = 5_000;
/// Most of them in one response, over all its accounts.
pub const MAX_STATEMENT_RECORDS_TOTAL: usize = 10_000;
/// Largest total size ([`BankExtras::size`]) of the extras that travel in
/// an account data or import response itself (of statements, balances and
/// positions): it stays within its frame with the most positions it may
/// have. A backend leaves out what is beyond.
pub const MAX_EXTRAS_IN_RESPONSE: usize = 3 << 20;
/// Largest total size of the extras of the transactions and movements of
/// one response, which travel ahead of it: this bounds memory, not a frame.
/// A backend leaves out what is beyond.
pub const MAX_EXTRAS_TOTAL: usize = 64 << 20;
/// Most entries of a short list (the accounts of a request, TAN media,
/// conversions).
pub const MAX_CHOICES: usize = 256;
const _: () = assert!(MAX_IMPORTED_STATEMENTS >= MAX_CHOICES);
/// Most orders a bank may list as held for one account (standing orders,
/// transfers on a later date).
pub const MAX_HELD_ORDERS: usize = 1_000;
/// Most held orders of one response, over all its accounts and lists. They
/// travel in frames of their own ahead of it
/// ([`crate::protocol::ServiceMessage::HeldOrders`]), so this bounds memory,
/// not a frame. A backend leaves out what is beyond.
pub const MAX_HELD_ORDERS_TOTAL: usize = 10_000;
/// Most instant transfers a sync asks a bank about
/// ([`crate::FetchRequest::instant_orders`]).
pub const MAX_INSTANT_ORDERS: usize = 10;
/// Longest backend reference of a held order, in bytes: it may carry the
/// order as the bank listed it (a single payment is a few KiB).
pub const MAX_HELD_REF_LEN: usize = 16 << 10;
/// Longest detail and longest text of the bank's in why a sync couldn't read
/// one list of held orders, in bytes ([`crate::SyncHeldOrders::failed`]):
/// there may be two lists for each account, and they must
/// leave the response's frame to the account data.
pub const MAX_HELD_FAILURE_TEXT: usize = 256;

/// Longest text of a returnable direct debit, in bytes: a full list fits into
/// one message ([`MAX_MESSAGE_LEN`]).
pub const MAX_DEBIT_TEXT: usize = 256;
/// Largest total size of the references of one response: a full list's.
/// Only a list the user asked for has any.
pub const MAX_HELD_REFS_TOTAL: usize = MAX_HELD_ORDERS * MAX_HELD_REF_LEN;

/// A message that broke one of the protocol's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// The offending field, e.g. `"prompt.title"`.
    pub field: &'static str,
    /// What is wrong with it.
    pub problem: &'static str,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.field, self.problem)
    }
}

impl std::error::Error for ValidationError {}

pub(crate) type Result = std::result::Result<(), ValidationError>;

/// Implemented by every type that crosses the protocol.
pub trait Validate {
    /// Checks the protocol's limits and invariants.
    fn validate(&self) -> Result;
}

pub(crate) fn fail(field: &'static str, problem: &'static str) -> Result {
    Err(ValidationError { field, problem })
}

pub(crate) fn ensure(condition: bool, field: &'static str, problem: &'static str) -> Result {
    if condition {
        Ok(())
    } else {
        fail(field, problem)
    }
}

/// Text of at most `max` bytes without NUL characters (which no display or
/// C library downstream handles consistently).
pub(crate) fn text(field: &'static str, value: &str, max: usize) -> Result {
    ensure(value.len() <= max, field, "too long")?;
    ensure(!value.contains('\0'), field, "contains a NUL character")
}

pub(crate) fn short(field: &'static str, value: &str) -> Result {
    text(field, value, MAX_SHORT_TEXT)
}

/// A backend's reference: short text, never empty.
pub(crate) fn reference(field: &'static str, value: &str) -> Result {
    ensure(!value.is_empty(), field, "empty")?;
    short(field, value)
}

pub(crate) fn long(field: &'static str, value: &str) -> Result {
    text(field, value, MAX_LONG_TEXT)
}

/// Text shown as one line (a heading, label, choice or name): see
/// [`crate::display`].
pub(crate) fn line(field: &'static str, value: &str) -> Result {
    line_within(field, value, display::MAX_LINE)
}

/// [`line()`] with another length limit.
pub(crate) fn line_within(field: &'static str, value: &str, max: usize) -> Result {
    ensure(value.len() <= max, field, "too long")?;
    ensure(display::is_line(value, max), field, "contains a line break, control or invisible formatting character")
}

pub(crate) fn opt_line(field: &'static str, value: &Option<String>) -> Result {
    value.as_deref().map_or(Ok(()), |value| line(field, value))
}

/// Text shown as a message (a prompt's or the bank's text, a notice): see
/// [`crate::display`].
pub(crate) fn message(field: &'static str, value: &str) -> Result {
    ensure(value.len() <= display::MAX_MESSAGE, field, "too long")?;
    ensure(
        display::is_message(value, display::MAX_MESSAGE),
        field,
        "contains a control or invisible formatting character, or too many lines",
    )
}

pub(crate) fn opt_message(field: &'static str, value: &Option<String>) -> Result {
    value.as_deref().map_or(Ok(()), |value| message(field, value))
}

/// A backend's reference of a held order: bounded by
/// [`MAX_HELD_REF_LEN`], never empty.
pub(crate) fn held_ref(field: &'static str, value: &str) -> Result {
    text(field, value, MAX_HELD_REF_LEN)?;
    ensure(!value.is_empty(), field, "empty")
}

pub(crate) fn opt_short(field: &'static str, value: &Option<String>) -> Result {
    value.as_deref().map_or(Ok(()), |value| short(field, value))
}

pub(crate) fn opt_long(field: &'static str, value: &Option<String>) -> Result {
    value.as_deref().map_or(Ok(()), |value| long(field, value))
}

/// A list of at most `max` items, each valid.
pub(crate) fn items<T: Validate>(field: &'static str, values: &[T], max: usize) -> Result {
    ensure(values.len() <= max, field, "too many entries")?;
    values.iter().try_for_each(Validate::validate)
}

/// Amounts are exact by construction; only the currency needs checking,
/// which `Currency`'s deserialisation already enforces. Kept as a hook so
/// every amount in the protocol goes through one place.
pub(crate) fn money(field: &'static str, value: &Money) -> Result {
    currency(field, &value.currency())
}

pub(crate) fn currency(field: &'static str, value: &Currency) -> Result {
    ensure(Currency::new(value.as_str()).as_ref() == Ok(value), field, "invalid currency")
}

/// Decimals are exact by construction (scale and mantissa are checked when
/// decoded); a nominal amount's currency is checked here.
pub(crate) fn quantity(field: &'static str, value: &Quantity) -> Result {
    match &value.kind {
        QuantityKind::Units => Ok(()),
        QuantityKind::FaceAmount(currency) => self::currency(field, currency),
    }
}

/// A price's currency, if it has one.
pub(crate) fn price(field: &'static str, value: &SecurityPrice) -> Result {
    match &value.unit {
        PriceUnit::PerUnit(currency) => self::currency(field, currency),
        PriceUnit::PercentOfFace => Ok(()),
    }
}

pub(crate) fn opt_price(field: &'static str, value: &Option<SecurityPrice>) -> Result {
    value.as_ref().map_or(Ok(()), |value| price(field, value))
}

/// What a bank said about a `scope` beyond its fields: only known keys
/// that belong there, within their limits
/// ([`BankExtras::check`]).
pub(crate) fn extras(field: &'static str, value: &BankExtras, scope: Scope) -> Result {
    value.check(scope).or_else(|problem| fail(field, problem))
}

pub(crate) fn state(field: &'static str, value: &BackendState) -> Result {
    ensure(!value.login.is_empty(), field, "backend state of no login")?;
    short(field, &value.login)?;
    ensure(value.data.len() <= MAX_STATE_LEN, field, "backend state too large")
}

pub(crate) fn opt_state(field: &'static str, value: &Option<BackendState>) -> Result {
    value.as_ref().map_or(Ok(()), |value| state(field, value))
}

/// Whether `data` is a PDF document: its header within the first KiB. The
/// only thing Kontofux ever looks at in one.
pub fn is_pdf(data: &[u8]) -> bool {
    let window = data.get(..PDF_HEADER_WINDOW).unwrap_or(data);
    window.windows(5).any(|bytes| bytes == b"%PDF-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_documents_are_recognised_by_their_header() {
        assert!(is_pdf(b"%PDF-1.7\n%%EOF"));
        let mut late = vec![b' '; PDF_HEADER_WINDOW - 5];
        late.extend_from_slice(b"%PDF-1.4");
        assert!(is_pdf(&late), "a header within the first KiB");
        late.insert(0, b' ');
        assert!(!is_pdf(&late), "too late");
        assert!(!is_pdf(b":20:STARTUMS"));
        assert!(!is_pdf(b""));
    }

    #[test]
    fn text_limits() {
        assert!(short("t", &"a".repeat(MAX_SHORT_TEXT)).is_ok());
        assert_eq!(short("t", &"a".repeat(MAX_SHORT_TEXT + 1)), fail("t", "too long"));
        assert!(short("t", "a\0b").is_err());
    }

    #[test]
    fn shown_text_must_be_plain() {
        assert!(line("t", "PIN for Bank A").is_ok());
        for bad in ["two\nlines", "tab\there", "rlo\u{202E}", "zero\u{200B}width", "nul\0"] {
            assert!(line("t", bad).is_err(), "{bad:?}");
        }
        assert!(line("t", &"a".repeat(display::MAX_LINE + 1)).is_err());
        assert!(message("t", "line one\nline two").is_ok());
        assert!(message("t", "carriage\rreturn").is_err());
        assert!(message("t", "isolate\u{2067}").is_err());
        assert!(message("t", &"a".repeat(display::MAX_MESSAGE + 1)).is_err());
    }
}
