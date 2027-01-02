/* errors.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The library's errors as the app's [`BankError`]s (docs/architecture.md,
//! "Protocol").
//!
//! A refused PIN is `BadCredentials` and a locked access `AccessBlocked`,
//! also when the refusal comes inside an order in doubt, so the app drops a
//! remembered PIN; new login data (3072) is `LoginDataChanged` and a TAN
//! method or medium to choose `TanMethodRequired`, so the app says what to
//! edit. The bank's own words go along as the error's bank message, and an
//! order the library refused before sending says what to change
//! ([`RequestProblem`]). The detail for the log names the error and the
//! bank's return codes only: the bank's text can name accounts, payees or
//! amounts, and the journal gets no account data.
//!
//! What a failed order means for the app ([`order_outcome`]) is decided by
//! the library's fate of the order first: an order in doubt is never
//! reported as failed or not sent, whatever the error.

use kontofux_banking::{BankError, BankErrorKind, OrderField, PaymentOutcome, RequestProblem};
use kontofux_fints_banking::transport::Kind as TransportKind;
use kontofux_fints_banking::{Error, Field, FieldProblem, NotOffered, OrderFate, Remedy};

use crate::challenge::Failure;
use crate::{mapping, registration, services};

impl From<Failure> for BankError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Bank(error) => bank_error(&error),
            Failure::Stopped(error) => error,
            // Only where the caller goes on without the call: never seen.
            Failure::Skipped => BankError::new(BankErrorKind::Cancelled, "a TAN the user skipped"),
            Failure::NotAsked => not_asked(),
        }
    }
}

/// The app's error for the library's `error`, with the bank's words for
/// it.
pub fn bank_error(error: &Error) -> BankError {
    let mut mapped = BankError::new(kind(error), detail(error));
    mapped.problem = problem(error);
    match bank_text(error) {
        Some(text) => mapped.with_bank_message(&text),
        None => mapped,
    }
}

/// For a TAN nobody was asked for ([`Failure::NotAsked`]).
fn not_asked() -> BankError {
    BankError::new(BankErrorKind::TanRefused, "the bank wanted another TAN after it refused one")
}

/// What became of an order whose submission failed with `failure`.
///
/// The library's fate decides first: an order in doubt is
/// [`PaymentOutcome::Unknown`], also when the error is a refused PIN or a
/// cancellation (a decoupled approval given up). Otherwise nothing was
/// executed: the user's cancellation (of the PIN, a TAN, the payee warning,
/// or the whole operation before the order left), the bank's refusal, or
/// why it never reached the bank.
pub fn order_outcome(failure: &Failure) -> PaymentOutcome {
    let error = match failure {
        Failure::Bank(error) => error,
        Failure::Stopped(error) if error.kind == BankErrorKind::Cancelled => return PaymentOutcome::Cancelled,
        Failure::Stopped(error) => return PaymentOutcome::NotSent(error.clone()),
        // Never for an order: the user is there to authorise it.
        Failure::Skipped => return PaymentOutcome::Cancelled,
        Failure::NotAsked => return PaymentOutcome::NotSent(not_asked()),
    };
    if error.order_fate() != OrderFate::NotExecuted {
        return PaymentOutcome::Unknown;
    }
    match error {
        Error::Cancelled => PaymentOutcome::Cancelled,
        Error::Transport(transport) if transport.kind() == TransportKind::Cancelled => PaymentOutcome::Cancelled,
        Error::Rejected(_) => PaymentOutcome::Rejected { reason: bank_text(error), over_tan: false },
        Error::WrongTan(_) => PaymentOutcome::Rejected { reason: bank_text(error), over_tan: true },
        other => PaymentOutcome::NotSent(bank_error(other)),
    }
}

/// Whether `failure` says that the bank doesn't offer internal transfers for
/// the account, or tells only with a TAN which accounts it takes them to.
pub fn no_internal_transfers(failure: &Failure) -> bool {
    let Failure::Bank(Error::NotOffered(refused)) = failure else { return false };
    match refused {
        NotOffered::Transaction { segment }
        | NotOffered::NotPermitted { segment }
        | NotOffered::NotAllowed { segment, .. }
        | NotOffered::AuthenticationRequired { segment } => {
            [services::INTERNAL_RECIPIENTS, services::INTERNAL_TRANSFER].contains(segment)
        }
        _ => false,
    }
}

/// What to change about an order the library refused before sending.
fn problem(error: &Error) -> Option<RequestProblem> {
    match error {
        Error::Field(field) => {
            let unlisted = matches!(field.problem(), FieldProblem::NotListed | FieldProblem::ListIncomplete);
            let order_field = match field.field() {
                Field::PayeeIban | Field::PayeeBic if unlisted => return Some(RequestProblem::NotAnInternalRecipient),
                Field::TrustedPayee | Field::ExemptionOrder if unlisted => {
                    return Some(RequestProblem::ListedEntryChanged)
                }
                Field::EntryName => OrderField::EntryName,
                Field::OrderingName => OrderField::OrderingName,
                Field::PayeeName => OrderField::PayeeName,
                Field::Purpose => OrderField::Purpose,
                _ => return Some(RequestProblem::NotAccepted),
            };
            Some(match field.problem() {
                FieldProblem::Character { character, position } => RequestProblem::CharacterNotAccepted {
                    field: order_field,
                    character: *character,
                    position: u32::try_from(*position).unwrap_or(u32::MAX),
                },
                FieldProblem::TooLong { max } => {
                    let max_len = u32::try_from(*max).ok();
                    match order_field {
                        OrderField::Purpose => RequestProblem::PurposeTooLong { max_len },
                        OrderField::OrderingName | OrderField::PayeeName => RequestProblem::NameTooLong { max_len },
                        OrderField::EntryName => RequestProblem::NotAccepted,
                    }
                }
                _ => RequestProblem::NotAccepted,
            })
        }
        Error::DateOutOfRange { earliest, latest } => Some(RequestProblem::ExecutionDateNotAllowed {
            earliest: mapping::date(*earliest),
            latest: latest.and_then(mapping::date),
        }),
        _ => None,
    }
}

/// The bank's code and text that say most about `error`: the one the
/// refusal names, else the last error the bank sent (the message's
/// general codes, such as 9050 "Die Nachricht enthält Fehler", come before
/// the ones about its segments).
fn bank_text(error: &Error) -> Option<String> {
    let feedback = error.feedback()?;
    let named = match error {
        Error::WrongPin(refusal) | Error::AccessLocked(refusal) | Error::NewLoginData(refusal) => {
            feedback.iter().find(|item| refusal.codes().contains(&item.code()))
        }
        _ => None,
    };
    let item = named.or_else(|| feedback.errors().last())?;
    Some(format!("{} {}", item.code(), registration::scrub(item.text())))
}

/// What the log learns about `error`: what failed and the bank's return
/// codes, never the bank's text nor a field of an order.
fn detail(error: &Error) -> String {
    let mut detail = String::from(name(error));
    match error {
        Error::Transport(transport) => detail.push_str(&format!(" ({:?})", transport.kind())),
        Error::InDoubt(doubt) => detail.push_str(&format!(" ({:?})", doubt.reason())),
        Error::Store(store) => detail.push_str(&format!(" ({:?})", store.kind())),
        _ => {}
    }
    let codes: Vec<String> =
        error.feedback().into_iter().flat_map(|feedback| feedback.iter()).map(|item| item.code().to_string()).collect();
    if !codes.is_empty() {
        detail.push_str(&format!(", codes {}", codes.join(" ")));
    }
    detail
}

/// The library's error, named in a few words.
fn name(error: &Error) -> &'static str {
    match error {
        Error::WrongPin(_) => "the bank refused the PIN",
        Error::AccessLocked(_) => "the access is locked",
        Error::NewLoginData(_) => "the bank changed the login data",
        Error::WrongTan(_) => "the bank refused the TAN",
        Error::Rejected(_) => "the bank declined the request",
        Error::InDoubt(_) => "the order is in doubt",
        Error::Transport(_) => "transport failure",
        Error::Protocol(_) => "the bank's answer breaks the protocol",
        Error::Limit(_) => "a bound of the access was hit",
        Error::NotOffered(_) => "not offered",
        Error::OrdersUnsettled(_) => "the record of orders is full",
        Error::Setup(_) => "the access needs a setup step",
        Error::Choice(_) => "a choice the bank doesn't offer",
        Error::State(_) => "the stored state can't be loaded",
        Error::Store(_) => "the store failed",
        Error::Cancelled => "cancelled",
        Error::DialogGone(_) => "the bank no longer knows the dialog",
        Error::Busy => "the dialog is busy",
        Error::NotLoggedIn => "not logged in",
        Error::Stale => "prepared under other bank parameters",
        Error::Field(_) => "a field of the order doesn't fit",
        Error::DateOutOfRange { .. } => "the execution date is out of range",
        Error::Incomplete(_) => "an incomplete answer",
        Error::Statement(_) => "an unreadable document",
        Error::Document(_) => "the payment document can't be written",
        Error::PinChanged(_) => "the bank changed the PIN",
        Error::Other(_) => "another failure of the library",
        _ => "an unknown failure",
    }
}

fn kind(error: &Error) -> BankErrorKind {
    match error {
        Error::WrongPin(_) => BankErrorKind::BadCredentials,
        Error::AccessLocked(_) => BankErrorKind::AccessBlocked,
        Error::NewLoginData(_) => BankErrorKind::LoginDataChanged,
        Error::InDoubt(doubt) if doubt.credentials_refusal().is_some() => match error.remedy() {
            Remedy::AskForPin => BankErrorKind::BadCredentials,
            Remedy::UpdateLoginData => BankErrorKind::LoginDataChanged,
            _ => BankErrorKind::AccessBlocked,
        },
        Error::Cancelled => BankErrorKind::Cancelled,
        Error::Transport(transport) if transport.kind() == TransportKind::Cancelled => BankErrorKind::Cancelled,
        Error::Transport(_) => BankErrorKind::Network,
        // A TAN method or medium to choose first (none chosen, or the bank
        // refused the one chosen), whatever form the refusal took.
        _ if error.remedy() == Remedy::ChooseTanMethod => BankErrorKind::TanMethodRequired,
        Error::WrongTan(_) => BankErrorKind::TanRefused,
        Error::Rejected(_) => BankErrorKind::Rejected,
        Error::NotOffered(_) => BankErrorKind::Unsupported,
        Error::OrdersUnsettled(_) => BankErrorKind::OrdersUnsettled,
        Error::Stale => BankErrorKind::Stale,
        Error::Store(_) => BankErrorKind::NotSaved,
        Error::State(_) => BankErrorKind::InvalidState,
        Error::Field(_) | Error::DateOutOfRange { .. } | Error::Choice(_) => BankErrorKind::InvalidRequest,
        _ => BankErrorKind::Backend,
    }
}

#[cfg(test)]
mod tests {
    use kontofux_fints_banking::SegmentId;

    use super::*;

    #[test]
    fn only_a_refusal_of_internal_transfers_leads_to_a_normal_one() {
        let segment = SegmentId::from_static;
        let refused = |refused| no_internal_transfers(&Failure::Bank(Error::NotOffered(refused)));
        for name in ["HKCUB", "HKCUM"] {
            assert!(refused(NotOffered::Transaction { segment: segment(name) }), "{name}");
            assert!(refused(NotOffered::NotPermitted { segment: segment(name) }), "{name}");
            assert!(refused(NotOffered::AuthenticationRequired { segment: segment(name) }), "{name}");
        }
        assert!(!refused(NotOffered::Transaction { segment: segment("HKCCS") }));
        assert!(!refused(NotOffered::AuthenticationRequired { segment: segment("HKSPA") }));
        assert!(!no_internal_transfers(&Failure::Skipped));
    }
}
