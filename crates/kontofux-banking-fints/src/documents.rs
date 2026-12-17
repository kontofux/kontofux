/* documents.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Electronic statements (docs/architecture.md §9): fetched as
//! PDF documents, handed to the app, and acknowledged to a bank that wants
//! that only once the app has stored them.
//!
//! For each account the library fetches the new documents up to the first
//! answer that needs an acknowledgement. The adapter hands them to the app
//! with a checkpoint ([`Operation::store_statements`]), in parts that fit
//! one checkpoint; only when every part is stored does it acknowledge them,
//! as the very next message to the bank, and fetch the rest where the bank
//! has more. A document it can't hand over (not a PDF, larger than the app
//! takes) is left out of the acknowledgement (one receipt per document):
//! the bank offers it again, the others are delivered, and the app tells
//! the user it is waiting there. A refused checkpoint sends no
//! acknowledgement at all, so nothing the app hasn't stored ever counts as
//! delivered.
//!
//! Statements also come along with a sync ([`fetch_unattended`]), in its
//! dialog, after all account data. Nobody asked for them at that moment, so
//! a bank that wants a TAN for them gets none, and whatever goes wrong is
//! only their result.

use kontofux_banking::types::{
    AccountRef, AccountStatements, AccountStatementsResult, ConnectionRef, Statement, StatementsRequest,
    UnattendedStatements, UnattendedStatementsResult,
};
use kontofux_banking::validate::{
    MAX_DOCUMENT_LEN, MAX_SHORT_TEXT, MAX_STATEMENTS_PER_CHECKPOINT, MAX_STATEMENT_BYTES_PER_CHECKPOINT,
};
use kontofux_banking::{BankError, Operation};
use kontofux_fints_banking::ops::ElectronicStatement;
use kontofux_fints_banking::{Account, Documents, Error};
use kontofux_model::extras::keys;
use kontofux_model::BankExtras;

use crate::access::Connector;
use crate::challenge::Failure;
use crate::login::{LoginOperation, Turn};
use crate::mapping::{self, transactions::bounded};
use crate::services;
use crate::store::Checkpoints;

/// The media type of every document the app takes.
const PDF: &str = "application/pdf";

/// Where the PDF header may start at the latest (PDF 1.7, annex H.3).
const PDF_HEADER_WINDOW: usize = 1024;

/// The most fetches of one account's documents in one operation: each
/// follows an acknowledgement of the ones before (the bank delivers in
/// parts); a bank with more waits for the next operation.
const MAX_FETCHES_PER_ACCOUNT: usize = 32;

/// Fetches the new statements of the accounts `request` names; one result
/// per account, in its order. The documents went to the app with
/// checkpoints.
///
/// # Errors
///
/// Why the operation couldn't start: the login can't be opened or the
/// bank refused the login.
pub fn fetch_statements<C: Connector>(
    connector: &C,
    op: &Operation,
    connection: &ConnectionRef,
    request: &StatementsRequest,
) -> Result<Vec<AccountStatementsResult>, BankError> {
    let mut login = LoginOperation::open(connector, op, connection, Checkpoints::Available)?;
    let outcomes = login.per_account(
        &request.accounts,
        |account| account,
        |login, index, _, account| fetch_account(login, index, account),
    );
    login.finish();
    Ok(request
        .accounts
        .iter()
        .zip(outcomes?)
        .map(|(account, outcome)| AccountStatementsResult { account: account.clone(), outcome })
        .collect())
}

/// [`fetch_unattended`] for an operation that fetches nothing else: it logs
/// in first, also without asking for a TAN. Where the bank wants one to log
/// in, the accounts need one.
///
/// # Errors
///
/// Why else the login failed or its accounts can't be listed.
pub fn fetch_alone_unattended<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    wanted: &[AccountRef],
) -> Result<Vec<UnattendedStatementsResult>, BankError> {
    login.leave_user_alone();
    match login.log_in().and_then(|()| login.accounts()) {
        Ok(accounts) => Ok(fetch_unattended(login, &accounts, wanted)),
        Err(Failure::Declined) => Ok(wanted
            .iter()
            .map(|account| UnattendedStatementsResult {
                account: account.clone(),
                outcome: UnattendedStatements::NeedsTan,
            })
            .collect()),
        Err(failure) => Err(failure.into()),
    }
}

/// Fetches the new statements of those of the login's `accounts` that
/// `wanted` names, in the open dialog of `login` and without asking the user
/// anything; one result per account, in its order. Where the bank wants a
/// TAN for one account, it would for the next ones, too, and cancelling it
/// ended the dialog: all of them need one.
pub fn fetch_unattended<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    accounts: &[Account],
    wanted: &[AccountRef],
) -> Vec<UnattendedStatementsResult> {
    login.leave_user_alone();
    let mut declined_from: Option<u32> = None;
    if services::statements_need_tan(&login.bank.capabilities()) {
        // Asking would only send the user an approval to their phone.
        log::info!("left out electronic statements: the bank asks for a TAN for them");
        declined_from = Some(0);
    }
    let turns = if declined_from.is_some() {
        Vec::new()
    } else {
        login.each_account(
            accounts,
            wanted,
            |account| account,
            |login, index, _, account| {
                fetch_account(login, index, account).inspect_err(|failure| {
                    if matches!(failure, Failure::Declined) {
                        declined_from = Some(index);
                    }
                })
            },
        )
    };
    let mut turns = turns.into_iter();
    let outcome = |index: u32| match turns.next() {
        _ if declined_from.is_some_and(|from| index >= from) => UnattendedStatements::NeedsTan,
        Some(Turn::Taken(Ok(statements))) => UnattendedStatements::Fetched(statements),
        Some(Turn::Taken(Err(error))) => UnattendedStatements::Failed(error),
        Some(Turn::NeverCame(_)) | None => UnattendedStatements::NotTried,
    };
    let outcomes: Vec<UnattendedStatements> = (0..).take(wanted.len()).map(outcome).collect();
    wanted
        .iter()
        .zip(outcomes)
        .map(|(account, outcome)| UnattendedStatementsResult { account: account.clone(), outcome })
        .collect()
}

/// The new statements of `account`, the request's account number `index`,
/// if the bank offers them.
fn fetch_account<C: Connector>(
    login: &mut LoginOperation<'_, C>,
    index: u32,
    account: &Account,
) -> Result<AccountStatements, Failure> {
    let mut result = AccountStatements::default();
    if !services::of_account(&login.bank.capabilities(), account).statements.is_usable() {
        return Ok(result);
    }
    for _ in 0..MAX_FETCHES_PER_ACCOUNT {
        let mut documents =
            match login.session().run(|bank, credentials| bank.statement_documents(credentials, account)) {
                Ok(reply) => reply.into_value(),
                Err(Failure::Bank(Error::NotOffered(_))) => break,
                Err(failure) => return Err(failure),
            };
        let handed = HandOver::of(documents.statements());
        let stored_any = !handed.parts.is_empty();
        for part in handed.parts {
            login.op().store_statements(index, part)?;
        }
        if !handed.left.is_empty() {
            log::warn!("{} electronic statements can't be taken; they stay new at the bank", handed.left.len());
            // A document left at the bank comes again with the next fetch:
            // the most left in one fetch is how many wait there (at least).
            let left = u32::try_from(handed.left.len()).unwrap_or(u32::MAX);
            result.left_at_bank = result.left_at_bank.max(left);
        }
        for left in handed.left {
            documents.leave_at_bank(left);
        }
        if !documents.needs_acknowledgement() || !stored_any {
            break;
        }
        acknowledge(login, &documents)?;
        if !documents.has_more() {
            break;
        }
    }
    Ok(result)
}

/// Acknowledges `documents`, which the app has stored, as the next message
/// to the bank.
fn acknowledge<C: Connector>(login: &mut LoginOperation<'_, C>, documents: &Documents) -> Result<(), Failure> {
    let session = login.session();
    let credentials = session.pins.credentials()?;
    let acknowledged = session.bank.acknowledge_documents(credentials, documents);
    session.pins.note(&acknowledged);
    acknowledged.map(drop).map_err(Failure::Bank)
}

/// One fetch's documents as the app takes them: in parts of at most one
/// checkpoint each, and those it can't take (by their index in the fetch).
#[derive(Debug, Default)]
struct HandOver {
    parts: Vec<Vec<Statement>>,
    left: Vec<usize>,
}

impl HandOver {
    fn of(statements: &[ElectronicStatement]) -> Self {
        let mut handed = Self::default();
        let mut part: Vec<Statement> = Vec::new();
        let mut bytes = 0;
        for (index, statement) in statements.iter().enumerate() {
            let Some(document) = statement_of(statement) else {
                handed.left.push(index);
                continue;
            };
            let len = document.stored_len();
            if part.len() >= MAX_STATEMENTS_PER_CHECKPOINT || bytes + len > MAX_STATEMENT_BYTES_PER_CHECKPOINT {
                handed.parts.push(std::mem::take(&mut part));
                bytes = 0;
            }
            bytes += len;
            part.push(document);
        }
        if !part.is_empty() {
            handed.parts.push(part);
        }
        handed
    }
}

/// `statement` as the app's document; `None` if it isn't a PDF of a size
/// the app takes.
fn statement_of(statement: &ElectronicStatement) -> Option<Statement> {
    let data = statement.document().bytes();
    if data.is_empty() || data.len() > MAX_DOCUMENT_LEN || !is_pdf(data) {
        return None;
    }
    let period = statement.period();
    Some(Statement {
        backend_ref: statement.document_id().map(|id| bounded(id.as_str(), MAX_SHORT_TEXT)),
        media_type: PDF.into(),
        data: data.to_vec(),
        year: statement.year().map(i32::from),
        number: statement.number(),
        period_start: period.and_then(|(start, _)| mapping::date(start)),
        period_end: period.and_then(|(_, end)| end).and_then(mapping::date),
        extras: about(statement),
    })
}

/// What the bank says about the document `statement`.
fn about(statement: &ElectronicStatement) -> BankExtras {
    let mut extras = BankExtras::builder();
    extras
        .put(keys::CREATED_ON, statement.created().and_then(mapping::date))
        .text(keys::DOCUMENT_ID, statement.document_id().map(|id| id.as_str()))
        .text(keys::NAME, &*statement.names().join("\n"))
        .text(keys::IBAN, statement.iban().map(|iban| iban.as_str()))
        .text(keys::BIC, statement.bic().map(|bic| bic.as_str()))
        .text(keys::FILE_NAME, statement.file_name())
        .text(keys::CLOSING_INFORMATION, statement.closing_info())
        .text(keys::TERMS, statement.terms())
        .text(keys::ADVERTISEMENT, statement.advertisement());
    extras.build()
}

/// Whether `data` is a PDF document: its header within the first KiB.
fn is_pdf(data: &[u8]) -> bool {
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
}
