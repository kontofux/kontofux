/* tests/read_log.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The lines a sync logs per account on what the bank sent of its transactions
//! and offers: they tell "no pending document" from "an empty one" and what
//! became of the bank's own list, and say nothing about whose account it is or
//! what was paid. A file of its
//! own: a process has one logger.

mod support;

use std::cell::RefCell;

use kontofux_banking::types::{AccountFetch, AccountRef, DateRange, FetchRequest};
use kontofux_banking::BankBackend;
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::{ReturnCode, SegmentId};
use kontofux_fints_testkit::bank::{
    At, Fault, MockAccount, MockPendingItems, MockStatement, Reshape, Sca, Scenario, Transaction,
};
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

/// The line about the transactions of an account that a sync of the mock
/// bank's first account logs, and how many pending transactions it brought.
fn synced(scenario: Scenario) -> (Vec<String>, usize) {
    let (lines, pending) = logged(scenario);
    (lines.into_iter().filter(|line| line.starts_with(START)).collect(), pending)
}

/// What became of the bank's own list, as the line says it.
fn list_of(scenario: Scenario) -> String {
    let (lines, _) = synced(scenario);
    lines[0].split_once("own list of them (HKVMK): ").expect(&lines[0]).1.to_owned()
}

/// All lines about an account that a sync of the mock bank's first account
/// logs, and how many pending transactions it brought.
fn logged(scenario: Scenario) -> (Vec<String>, usize) {
    logged_with(scenario, true)
}

/// [`logged`], and whether the app wants the bank's own list.
fn logged_with(scenario: Scenario, pending_list: bool) -> (Vec<String>, usize) {
    // Set by the first test; the others find it set.
    let _ = log::set_logger(&Capture);
    log::set_max_level(LevelFilter::Info);
    let mut app = App::new(scenario);
    LINES.take();
    let account = AccountRef { iban: Some(fixtures::IBAN.to_owned()), ..AccountRef::default() };
    let range = DateRange { from: Date::new(2026, 1, 1).unwrap(), to: None };
    let wanted = AccountFetch {
        account,
        balances: false,
        transactions: Some(range),
        holdings: false,
        pending_list,
        depot_movements: None,
    };
    let fetch = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![wanted],
        movements_without_tan: false,
        statements: Vec::new(),
    };
    let fetched = app.run(
        |script| answers(script, &[fixtures::PIN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &fetch),
    );
    let data = fetched.unwrap().accounts.remove(0).outcome.unwrap();
    let pending = data.transactions.unwrap().iter().filter(|entry| !entry.status.is_booked()).count();
    let lines = LINES.take();
    for (_, _, line) in &lines {
        for personal in
            [fixtures::IBAN, fixtures::HOLDER, fixtures::USER, "532013000", "Geheim", "47", "4711", "35", SAID]
        {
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
/// What the bank says with a refusal: its words name accounts.
const SAID: &str = "Konto von Max Mustermann";
const VMK: Transaction = Transaction::PendingTransactions;

/// A list of the items of the fixtures: two.
fn items() -> MockPendingItems {
    MockPendingItems::new(fixtures::iban(fixtures::IBAN), vec![fixtures::pending_items_document()])
}

#[test]
fn no_pending_document_is_told_from_an_empty_one() {
    let head = format!("{START} 2 booked and 0 pending transactions");
    let format =
        "(0 entries for information only, 0 left out), format camt.052.001.08; document of pending transactions";
    let bank = |pending| camt(&["BOOK", "BOOK"], pending).not_offered(VMK);
    let (none, _) = synced(bank(None));
    assert_eq!(none, [format!("{head} {format}: none sent; the bank's own list of them (HKVMK): not offered")]);
    let (empty, _) = synced(bank(Some(&[])));
    let not_given = "the bank's own list of them (HKVMK): not given, the empty document counts";
    assert_eq!(empty, [format!("{head} {format}: sent, but empty; {not_given}")]);
}

#[test]
fn what_became_of_the_banks_own_list_is_said_with_its_codes() {
    let bank = || camt(&["BOOK"], None).pending_items(items());
    let (lines, pending) = synced(bank());
    assert_eq!(pending, 2);
    assert!(lines[0].contains("read 1 booked and 2 pending transactions"), "{lines:?}");
    let listed = "transactions: none sent, or empty; the bank's own list of them (HKVMK): listed 2 (codes 0010 0020)";
    assert!(lines[0].ends_with(listed), "{lines:?}");

    let none = list_of(camt(&["BOOK"], None));
    assert!(none.starts_with("listed 0 (codes ") && none.contains("3010"), "{none}");
    let gap = b"\r\n:20:X\r\n:25:00000000/0532013000\r\n:28C:0\r\n:34F:EURD1,\r\n:13D:2601021000+0100\r\n\
        :61:260103D35,00NTRFNONREF\r\n:61:260103DX,YZNTRFNONREF\r\n-";
    let gap = MockPendingItems::new(fixtures::iban(fixtures::IBAN), vec![gap.to_vec()]);
    assert_eq!(list_of(camt(&["BOOK"], None).pending_items(gap)), "listed 1, incomplete (codes 0010 0020)");
    assert_eq!(list_of(bank().not_offered(VMK)), "not offered");
    let account = MockAccount::new(fixtures::iban(fixtures::IBAN), fixtures::HOLDER).forbid(VMK);
    assert_eq!(list_of(bank().accounts(vec![account])), "not permitted for this account");
    assert_eq!(list_of(bank().sca(VMK, Sca::Required)), "needs a TAN, left out");
    let after_all = list_of(bank().sca(VMK, Sca::Required).hipins_without_tan(VMK));
    assert!(after_all.starts_with("needs a TAN, left out (codes ") && after_all.contains("9075"), "{after_all}");

    let refused = list_of(bank().reject(VMK, ReturnCode::new(9210).unwrap(), SAID));
    assert!(refused.starts_with("failed (codes ") && refused.contains("9210"), "{refused}");
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    assert_eq!(list_of(bank().fault(At::Transaction(VMK), lost)), "failed, connection lost");
    let ended = list_of(bank().fault(At::Transaction(VMK), Fault::Refused(ReturnCode::new(9800).unwrap())));
    assert!(ended.starts_with("failed, dialog ended (codes ") && ended.contains("9800"), "{ended}");

    let lately = "not asked for, the bank refused it or ended the dialog over it lately";
    for scenario in [bank(), camt(&["BOOK"], Some(&[]))] {
        let (lines, _) = logged_with(scenario, false);
        assert!(lines.last().unwrap().ends_with(&format!("(HKVMK): {lately}")), "{lines:?}");
    }

    let empty = camt(&["BOOK"], Some(&[])).reject(VMK, ReturnCode::new(9210).unwrap(), SAID);
    let empty = list_of(empty);
    assert!(empty.starts_with("not given, the empty document counts (codes ") && empty.contains("9210"), "{empty}");
}

#[test]
fn pending_entries_are_counted_wherever_the_bank_puts_them() {
    let (lines, pending) = synced(camt(&["BOOK", "PDNG"], Some(&["PDNG", "BOOK"])));
    assert_eq!(pending, 3);
    assert!(lines[0].starts_with(&format!("{START} 1 booked and 3 pending transactions (0 entries")), "{lines:?}");
    assert!(lines[0].contains("sent, 2 entries;"), "{lines:?}");
}

/// Entries of the pending document without a usable status are pending; what
/// the bank says is for information only isn't, and the line shows that it
/// sent some.
#[test]
fn entries_of_the_pending_document_that_are_no_transactions_show() {
    let (lines, pending) = synced(camt(&["BOOK"], Some(&["INFO", "", "XXXX"])));
    assert_eq!(pending, 2);
    assert!(lines[0].contains(" 2 pending transactions (1 entries for information only, 0 left out)"), "{lines:?}");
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

/// Also of orders Kontofux doesn't use, from the bank's parameters and the
/// account's.
#[test]
fn the_orders_the_bank_offers_for_the_account_are_named() {
    let orders = |scenario: Scenario| {
        let recipients = [Transaction::RecipientAccounts, Transaction::InternalTransfer];
        let (lines, _) = logged(recipients.into_iter().fold(scenario, Scenario::not_offered));
        let line = lines.into_iter().find(|line| !line.starts_with(START)).unwrap();
        line.strip_prefix("account 1 of the synchronization: orders of the bank: ").unwrap().to_owned()
    };
    let none = "HKCUB not offered; HKCUM not offered; HKPOF not offered";
    assert_eq!(orders(camt(&["BOOK"], None)), format!("HKVMK without a TAN; {none}"));
    assert_eq!(orders(camt(&["BOOK"], None).sca(VMK, Sca::Required)), format!("HKVMK with a TAN; {none}"));
    assert_eq!(orders(camt(&["BOOK"], None).not_offered(VMK)), format!("HKVMK not offered; {none}"));

    let offers = || Reshape::Bytes {
        segment: SegmentId::from_static("HIPINS"),
        find: b"HKSAL".to_vec(),
        replace: b"HKCUB:N:HKCUM:J:HKSAL".to_vec(),
    };
    // With the first message the bank sends its parameters.
    let bank = || camt(&["BOOK"], None).reshape(At::Message(1), [offers()]);
    let not_for_it = "HKCUB without a TAN, but not for this account; HKCUM with a TAN, but not for this account";
    assert_eq!(orders(bank()), format!("HKVMK without a TAN; {not_for_it}; HKPOF not offered"));
    let not_said = "HKCUB without a TAN, not said if for this account; HKCUM with a TAN, not said if for this account";
    let undecided = orders(bank().upd_lists_all(false));
    assert!(undecided.contains(not_said), "{undecided}");
}
