/* tests/read_log.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The line a sync logs per account on what the bank sent of its
//! transactions: it tells "no pending document" from "an empty one", and
//! says nothing about whose account it is or what was paid. A file of its
//! own: a process has one logger.

mod support;

use std::cell::RefCell;

use kontofux_banking::types::{AccountFetch, AccountRef, DateRange, FetchRequest};
use kontofux_banking::BankBackend;
use kontofux_fints_banking::SegmentId;
use kontofux_fints_testkit::bank::{At, MockStatement, Reshape, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::Date;
use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::support::app::{answers, connection, App};

thread_local! {
    /// What the test on this thread logged, with level and target.
    static LINES: RefCell<Vec<(Level, String, String)>> = const { RefCell::new(Vec::new()) };
}

struct Capture;

impl Log for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &Record<'_>) {
        let line = (record.level(), record.target().to_owned(), record.args().to_string());
        LINES.with_borrow_mut(|lines| lines.push(line));
    }

    fn flush(&self) {}
}

/// An entry of a report with the status `status` (nothing for none).
fn entry(status: &str) -> String {
    let status = if status.is_empty() { String::new() } else { format!("<Sts><Cd>{status}</Cd></Sts>") };
    format!(
        "<Ntry><Amt Ccy=\"EUR\">47.11</Amt><CdtDbtInd>DBIT</CdtDbtInd>{status}\
         <BookgDt><Dt>2026-01-05</Dt></BookgDt><NtryDtls><TxDtls><RltdPties><Cdtr><Pty><Nm>Geheimer Laden</Nm></Pty>\
         </Cdtr></RltdPties></TxDtls></NtryDtls></Ntry>"
    )
}

fn report(statuses: &[&str]) -> Vec<u8> {
    let entries: String = statuses.iter().map(|status| entry(status)).collect();
    format!(
        "<Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:camt.052.001.08\"><BkToCstmrAcctRpt><GrpHdr>\
         <MsgId>M</MsgId><CreDtTm>2026-01-05T10:00:00+01:00</CreDtTm></GrpHdr><Rpt><Id>R</Id><Acct><Id><IBAN>{}</IBAN>\
         </Id></Acct>{entries}</Rpt></BkToCstmrAcctRpt></Document>",
        fixtures::IBAN
    )
    .into_bytes()
}

fn camt(booked: &[&str], pending: Option<&[&str]>) -> Scenario {
    let account = fixtures::iban(fixtures::IBAN);
    let statement = MockStatement::camt(account, fixtures::camt_052(), vec![report(booked)]);
    Scenario::new().statement(match pending {
        Some(statuses) => statement.pending(report(statuses)),
        None => statement,
    })
}

/// The lines about the transactions of an account that a sync of the mock
/// bank's first account logs, and how many pending transactions it brought.
fn synced(scenario: Scenario) -> (Vec<String>, usize) {
    // Set by the first test; the others find it set.
    let _ = log::set_logger(&Capture);
    log::set_max_level(LevelFilter::Info);
    let mut app = App::new(scenario);
    LINES.take();
    let account = AccountRef { iban: Some(fixtures::IBAN.to_owned()), ..AccountRef::default() };
    let range = DateRange { from: Date::new(2026, 1, 1).unwrap(), to: None };
    let wanted =
        AccountFetch { account, balances: false, transactions: Some(range), holdings: false, depot_movements: None };
    let fetch = FetchRequest { accounts: vec![wanted], movements_without_tan: false, statements: Vec::new() };
    let fetched = app.run(
        |script| answers(script, &[fixtures::PIN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &fetch),
    );
    let data = fetched.unwrap().accounts.remove(0).outcome.unwrap();
    let pending = data.transactions.unwrap().iter().filter(|entry| !entry.status.is_booked()).count();
    let lines = LINES.take();
    for (_, _, line) in &lines {
        for personal in [fixtures::IBAN, fixtures::HOLDER, fixtures::USER, "532013000", "Geheim", "47", "4711"] {
            assert!(!line.contains(personal), "{personal} in {line:?}");
        }
    }
    let about = lines.into_iter().filter(|(_, _, line)| line.starts_with("account ")).map(|(level, target, line)| {
        assert_eq!((level, target.as_str()), (Level::Info, "kontofux_banking_fints::read"), "as documented");
        line
    });
    (about.collect(), pending)
}

const START: &str = "account 1 of the synchronization: read";
const NOT_ASKED: &str = "separate request for them (HKVMK) offered: no";

#[test]
fn no_pending_document_is_told_from_an_empty_one() {
    let head = format!("{START} 2 booked and 0 pending transactions");
    let format =
        "(0 entries for information only, 0 left out), format camt.052.001.08; document of pending transactions";
    let (none, _) = synced(camt(&["BOOK", "BOOK"], None));
    assert_eq!(none, [format!("{head} {format}: none sent; {NOT_ASKED}")]);
    let (empty, _) = synced(camt(&["BOOK", "BOOK"], Some(&[])));
    assert_eq!(empty, [format!("{head} {format}: sent, but empty; {NOT_ASKED}")]);
}

#[test]
fn pending_entries_are_counted_wherever_the_bank_puts_them() {
    let (lines, pending) = synced(camt(&["BOOK", "PDNG"], Some(&["PDNG", "BOOK"])));
    assert_eq!(pending, 3);
    assert!(lines[0].starts_with(&format!("{START} 1 booked and 3 pending transactions (0 entries")), "{lines:?}");
    assert!(lines[0].contains("sent, 2 entries;"), "{lines:?}");
}

/// Entries of the pending document that aren't marked as pending are taken
/// for information only: the line shows that the bank sent some.
#[test]
fn entries_of_the_pending_document_that_are_no_transactions_show() {
    let (lines, pending) = synced(camt(&["BOOK"], Some(&["INFO", "", "XXXX"])));
    assert_eq!(pending, 0);
    assert!(lines[0].contains(" 0 pending transactions (3 entries for information only, 0 left out)"), "{lines:?}");
    assert!(lines[0].contains("sent, 3 entries;"), "{lines:?}");
}

#[test]
fn an_mt940_answer_says_its_format() {
    let account = fixtures::iban(fixtures::IBAN);
    let scenario = Scenario::new()
        .statement(MockStatement::mt940(account, vec![fixtures::statement_document()]))
        .not_offered(Transaction::StatementCamt);
    let (lines, _) = synced(scenario);
    assert!(lines[0].contains(" 3 booked and 0 pending "), "{lines:?}");
    assert!(lines[0].contains("format MT940; document of pending transactions: none sent"), "{lines:?}");
}

#[test]
fn a_bank_with_a_request_of_its_own_for_pending_transactions_is_named() {
    let listed = Reshape::Bytes {
        segment: SegmentId::from_static("HIPINS"),
        find: b"HKSAL".to_vec(),
        replace: b"HKVMK:N:HKSAL".to_vec(),
    };
    // With the first message the bank sends its parameters.
    let scenario = camt(&["BOOK"], None).reshape(At::Message(1), [listed]);
    let (lines, _) = synced(scenario);
    assert!(lines[0].ends_with("(HKVMK) offered: yes"), "{lines:?}");
}
