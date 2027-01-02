/* error.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Why a bank operation failed.

use std::fmt;

use kontofux_model::{Date, StandingOrderPart};
use serde::{Deserialize, Serialize};

use crate::display;
use crate::orders::OrderField;
use crate::validate::{self, Validate};

/// Category of a [`BankError`]. The UI picks its (translated) message by
/// kind; the error's `detail` is for logs only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BankErrorKind {
    /// The user cancelled (a prompt or the whole operation).
    Cancelled,
    /// Nobody answered a prompt in time.
    TimedOut,
    /// Another operation is still running; the service runs one at a time.
    Busy,
    /// The backend doesn't support this operation (yet).
    Unsupported,
    /// Network problem: DNS, connection refused or reset, timeout.
    Network,
    /// TLS or other security problem, e.g. a rejected server certificate.
    Security,
    /// Wrong PIN/password (or login name).
    BadCredentials,
    /// The bank has blocked the login or PIN (e.g. after too many wrong
    /// PINs); only the bank can unblock it.
    AccessBlocked,
    /// The backend has no product registration to identify the client
    /// with (FinTS clients need one of the German banking industry, built
    /// into the backend), so nothing was sent. Only a build with a
    /// registration helps.
    ProductNotRegistered,
    /// The login needs a TAN method (or a TAN medium for its method)
    /// chosen before the bank serves it: the user chooses one for the
    /// connection.
    TanMethodRequired,
    /// The bank changed the login data (user or customer id); the user
    /// edits the connection.
    LoginDataChanged,
    /// The bank refused the request.
    Rejected,
    /// The backend keeps track of as many orders as it can (orders the
    /// bank accepted or whose outcome is in doubt) that the app hasn't
    /// settled yet: no further order is sent until the user has checked
    /// those in doubt.
    OrdersUnsettled,
    /// The order was reviewed under other bank parameters than the bank
    /// has now: nothing was sent, the user reviews it again.
    Stale,
    /// The requested login, account or object doesn't exist.
    NotFound,
    /// The request or its data is invalid.
    InvalidRequest,
    /// The backend's stored state is unusable (damaged, or written by a
    /// newer version).
    InvalidState,
    /// The backend can't run in this environment (e.g. no private runtime
    /// directory).
    Unavailable,
    /// The protocol between app and helper was violated.
    Protocol,
    /// The app could not store the backend's data durably when the backend
    /// needed it to ([`crate::Operation::checkpoint`]), so the backend did
    /// not go on: nothing was sent that the app couldn't remember.
    NotSaved,
    /// Any other failure inside the backend.
    Backend,
    /// A plugin's website or service changed, and the plugin can't read
    /// it any more.
    PluginOutdated,
    /// The website asked for a check (a CAPTCHA) that can't be answered
    /// automatically.
    HumanCheckRequired,
    /// The user's consent at the provider (open banking) ended; it is
    /// renewed there.
    ConsentExpired,
    /// The provider limits requests; try again later (never retried
    /// automatically).
    RateLimited,
    /// The provider's service is not available now.
    ServiceUnavailable,
    /// The bank refused a TAN (wrong, used before, too late), or the approval
    /// in its app was refused. Nothing was carried out.
    TanRefused,
}

/// What about a request breaks the bank's rules, where the backend can
/// tell before anything is sent (with [`BankErrorKind::InvalidRequest`]),
/// so the app can say what to change. Limits are what the bank announced,
/// where known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestProblem {
    /// A name, the IBAN or the BIC has a form the payment scheme doesn't
    /// accept.
    NotAccepted,
    /// The bank didn't name the payee's account among those it takes internal
    /// transfers to, as far as could be read, or doesn't offer them (any more):
    /// another kind of transfer may do.
    NotAnInternalRecipient,
    /// A text of the order has a character the payment scheme doesn't
    /// accept and that has no replacement, at `position` (in characters,
    /// from zero).
    CharacterNotAccepted { field: OrderField, character: char, position: u32 },
    /// The purpose is longer than the bank allows (`max_len` characters),
    /// as it would be sent.
    PurposeTooLong { max_len: Option<u32> },
    /// The payee's name is longer than the bank allows.
    NameTooLong { max_len: Option<u32> },
    /// The bank doesn't offer this standing order schedule (interval or
    /// execution day).
    ScheduleNotOffered,
    /// The (first) execution date lies outside what the bank allows: not
    /// before `earliest`, not after `latest`, where known.
    ExecutionDateNotAllowed { earliest: Option<Date>, latest: Option<Date> },
    /// The change of a standing order touches a part the bank doesn't let
    /// change.
    NotChangeable(StandingOrderPart),
    /// A statement file whose format isn't recognised from its content:
    /// the user says which it is ([`crate::ImportFileRequest::format`]).
    UnknownFormat,
    /// A file's dates could be read day first or month first, and none of
    /// them tells which: the user says ([`crate::ReadHints::date_order`]).
    AmbiguousDateOrder,
    /// The bank doesn't list the entry the order changes or removes as it was
    /// shown to the user, or not for sure: the user looks at the list again.
    ListedEntryChanged,
}

/// A failed bank operation.
///
/// `detail` is an English description for the log. It must never contain
/// secrets and should not contain account data; the UI doesn't show it.
///
/// `bank_message` is what the bank itself said about the failure (e.g.
/// "9942 PIN falsch"), if anything: untrusted plain text, shown to the user
/// as is (never as markup) and not logged.
///
/// `problem` says what to change about a refused request, if known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BankError {
    pub kind: BankErrorKind,
    pub detail: String,
    pub bank_message: Option<String>,
    pub problem: Option<RequestProblem>,
}

impl BankError {
    /// An error of `kind`; `detail` (for the log) is made a single line of
    /// at most [`validate::MAX_SHORT_TEXT`] bytes ([`display::line()`]), so it
    /// can't forge log lines.
    pub fn new(kind: BankErrorKind, detail: impl Into<String>) -> Self {
        let detail = display::line(&detail.into(), validate::MAX_SHORT_TEXT);
        Self { kind, detail, bank_message: None, problem: None }
    }

    /// Adds what the bank said, made fit for display
    /// ([`display::message`]); empty text is ignored.
    pub fn with_bank_message(mut self, message: &str) -> Self {
        let message = display::message(message, display::MAX_MESSAGE);
        if !message.is_empty() {
            self.bank_message = Some(message);
        }
        self
    }

    /// A request refused before sending because of `problem`.
    pub fn invalid_request(problem: RequestProblem, detail: impl Into<String>) -> Self {
        Self { problem: Some(problem), ..Self::new(BankErrorKind::InvalidRequest, detail) }
    }

    /// The operation isn't supported by this backend; `what` names it.
    pub fn unsupported(what: &str) -> Self {
        Self::new(BankErrorKind::Unsupported, format!("{what} is not supported by this banking backend"))
    }

    pub fn cancelled() -> Self {
        Self::new(BankErrorKind::Cancelled, "cancelled by the user")
    }
}

impl fmt::Display for BankError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.detail)
    }
}

impl std::error::Error for BankError {}

impl Validate for BankError {
    fn validate(&self) -> validate::Result {
        validate::line_within("error.detail", &self.detail, validate::MAX_SHORT_TEXT)?;
        validate::opt_message("error.bank_message", &self.bank_message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_are_bounded_and_nul_free() {
        let error = BankError::new(BankErrorKind::Backend, "ä".repeat(validate::MAX_SHORT_TEXT));
        assert!(error.detail.len() <= validate::MAX_SHORT_TEXT);
        assert!(error.validate().is_ok());
        assert_eq!(BankError::new(BankErrorKind::Backend, "a\0b").detail, "a\u{fffd}b");
    }

    /// Regression: a detail with line breaks was logged verbatim by the
    /// app, so a helper could forge log lines.
    #[test]
    fn details_are_single_lines() {
        let error = BankError::new(BankErrorKind::Backend, "failed\nINFO kontofux::saver: saved\u{2028}x");
        assert_eq!(error.detail, "failed INFO kontofux::saver: saved x");
        assert!(error.validate().is_ok());
        let forged = BankError { detail: "a\nb".into(), ..BankError::cancelled() };
        assert!(forged.validate().is_err());
    }

    #[test]
    fn bank_messages_are_bounded_trimmed_and_optional() {
        let error = BankError::new(BankErrorKind::Rejected, "x").with_bank_message("  9942 PIN falsch \n");
        assert_eq!(error.bank_message.as_deref(), Some("9942 PIN falsch"));
        assert_eq!(BankError::cancelled().with_bank_message("  ").bank_message, None);
        let long = BankError::cancelled().with_bank_message(&"ü".repeat(display::MAX_MESSAGE));
        assert!(long.bank_message.as_ref().unwrap().len() <= display::MAX_MESSAGE);
        assert!(long.validate().is_ok());
    }

    #[test]
    fn refused_requests_carry_their_problem() {
        let error = BankError::invalid_request(RequestProblem::PurposeTooLong { max_len: Some(140) }, "purpose");
        assert_eq!(error.kind, BankErrorKind::InvalidRequest);
        assert_eq!(error.problem, Some(RequestProblem::PurposeTooLong { max_len: Some(140) }));
        assert_eq!(BankError::cancelled().problem, None);
    }

    #[test]
    fn unsupported_names_the_operation() {
        let error = BankError::unsupported("standing orders");
        assert_eq!(error.kind, BankErrorKind::Unsupported);
        assert!(error.detail.contains("standing orders"));
    }
}
