/* statements.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Electronic statements through the backend against the library's mock
//! bank: the documents reach the app with a checkpoint, and a bank that
//! wants an acknowledgement gets it only once the app has stored them.

mod support;

use kontofux_banking::types::{AccountRef, AccountStatements, AccountStatementsResult, StatementsRequest};
use kontofux_banking::{BankBackend, BankErrorKind, Interrupted};
use kontofux_fints_banking::SegmentId;
use kontofux_fints_testkit::bank::{At, MockAccount, MockElectronicStatement, Reshape, Sca, Scenario, Transaction};
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::{keys, Scope};
use kontofux_model::Date;

use crate::support::app::{answers, connection, App};

fn statement(number: u32) -> MockElectronicStatement {
    MockElectronicStatement::new(fixtures::iban(fixtures::IBAN), number, fixtures::pdf_document(number))
}

/// A bank holding `statements` for the account, which wants each fetch
/// acknowledged.
fn bank(statements: impl IntoIterator<Item = MockElectronicStatement>) -> Scenario {
    statements.into_iter().fold(Scenario::new().statement_receipts(true), Scenario::electronic_statement)
}

fn request() -> StatementsRequest {
    StatementsRequest { accounts: vec![AccountRef { iban: Some(fixtures::IBAN.into()), ..AccountRef::default() }] }
}

impl App {
    /// Fetches the new statements; `script` scripts the user and the app's
    /// checkpoints.
    fn fetch_statements(
        &mut self,
        script: impl FnOnce(&kontofux_banking::testing::ScriptedInteraction),
    ) -> Vec<AccountStatementsResult> {
        self.run(script, |backend, op| backend.fetch_statements(op, &connection(), &request()))
            .expect("the login worked")
    }

    /// The numbers of the statements the app stored in the last operation.
    fn stored(&self) -> Vec<Option<u32>> {
        self.script.stored_statements().iter().map(|(_, statement)| statement.number).collect()
    }

    fn acknowledgements(&self) -> usize {
        self.mock.ledger().services().acknowledged().len()
    }
}

fn pin(script: &kontofux_banking::testing::ScriptedInteraction) {
    answers(script, &[fixtures::PIN]);
}

#[test]
fn statements_are_acknowledged_only_after_the_app_stored_them() {
    let mut app = App::new(bank([statement(1), statement(2)]));

    let results = app.fetch_statements(pin);

    assert_eq!(results[0].outcome, Ok(AccountStatements::default()));
    assert_eq!(app.stored(), [Some(1), Some(2)]);
    let stored = app.script.stored_statements();
    assert!(stored.iter().all(|(account, statement)| *account == 0 && statement.media_type == "application/pdf"));
    assert_eq!(stored[0].1.data, fixtures::pdf_document(1));
    assert_eq!(app.acknowledgements(), 2, "both acknowledged");
    assert_eq!(app.mock.ledger().services().refused_acknowledgements(), 0, "it followed that answer");

    let again = app.fetch_statements(pin);
    assert_eq!(again[0].outcome, Ok(AccountStatements::default()));
    assert!(app.stored().is_empty(), "acknowledged statements aren't new any more");
}

#[test]
fn a_refused_checkpoint_acknowledges_nothing_and_the_bank_delivers_again() {
    let mut app = App::new(bank([statement(1)]));

    let results = app.fetch_statements(|script| {
        pin(script);
        script.refuse_checkpoint();
    });

    assert_eq!(results[0].outcome.as_ref().unwrap_err().kind, BankErrorKind::NotSaved);
    assert!(app.stored().is_empty());
    assert_eq!(app.acknowledgements(), 0, "nothing the app hasn't stored counts as delivered");

    app.fetch_statements(pin);
    assert_eq!(app.stored(), [Some(1)], "the bank delivers it again");
    assert_eq!(app.acknowledgements(), 1);
}

/// The bank may lock the TAN method after a few wrong TANs: the next account
/// isn't even asked for.
#[test]
fn after_a_wrong_tan_no_other_account_is_asked_for_one() {
    let accounts = [fixtures::IBAN, fixtures::SECOND_IBAN];
    let held = accounts.map(|iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER));
    let document = Transaction::ElectronicStatementPdf;
    let mut app = App::new(bank([statement(1)]).accounts(held.into()).sca(document, Sca::Required));
    let account = |iban: &str| AccountRef { iban: Some(iban.into()), ..AccountRef::default() };
    let request = StatementsRequest { accounts: accounts.map(account).into() };

    let results = app
        .run(
            |script| answers(script, &[fixtures::PIN, "000000"]),
            |backend, op| backend.fetch_statements(op, &connection(), &request),
        )
        .unwrap();

    let kinds: Vec<_> = results.iter().map(|result| result.outcome.as_ref().unwrap_err().kind).collect();
    assert_eq!(kinds, [BankErrorKind::TanRefused; 2]);
    assert_eq!(app.script.prompts().len(), 2, "the PIN and one TAN");
    assert_eq!(app.mock.ledger().submissions(document), 1);
}

#[test]
fn a_lost_app_during_the_checkpoint_acknowledges_nothing() {
    let mut app = App::new(bank([statement(1)]));

    let results = app.fetch_statements(|script| {
        pin(script);
        script.fail_checkpoint(Interrupted::Disconnected);
    });

    assert!(results[0].outcome.is_err());
    assert_eq!(app.acknowledgements(), 0);
}

#[test]
fn a_bank_with_more_statements_delivers_them_after_each_acknowledgement() {
    let mut app = App::new(bank([statement(1), statement(2), statement(3)]).electronic_statements_per_page(1));

    app.fetch_statements(pin);

    assert_eq!(app.stored(), [Some(1), Some(2), Some(3)]);
    assert_eq!(app.acknowledgements(), 3);
    assert_eq!(app.script.checkpoints().len(), 3, "each part stored before its acknowledgement");
    assert_eq!(app.mock.ledger().services().refused_acknowledgements(), 0);
}

#[test]
fn a_bank_that_wants_no_acknowledgement_gets_none() {
    let mut app = App::new(Scenario::new().electronic_statement(statement(1)));

    app.fetch_statements(pin);

    assert_eq!(app.stored(), [Some(1)]);
    assert_eq!(app.acknowledgements(), 0);
}

/// Regression: one document the app can't take kept the whole fetch from
/// being acknowledged, so a bank delivering in order could block the
/// account's later statements for good.
#[test]
fn a_document_the_app_cant_take_stays_new_at_the_bank_and_the_others_are_acknowledged() {
    let not_a_pdf = MockElectronicStatement::new(fixtures::iban(fixtures::IBAN), 2, b"MT940, not a PDF".to_vec())
        .receipt_code(b"QTG-2");
    let mut app = App::new(bank([statement(1).receipt_code(b"QTG-1"), not_a_pdf, statement(3).receipt_code(b"QTG-3")]));

    let results = app.fetch_statements(pin);

    assert_eq!(results[0].outcome, Ok(AccountStatements { left_at_bank: 1 }));
    assert_eq!(app.stored(), [Some(1), Some(3)], "the PDFs are kept");
    let acknowledged = app.mock.ledger().services().acknowledged().to_vec();
    assert_eq!(acknowledged, [Some(b"QTG-1".to_vec()), Some(b"QTG-3".to_vec())], "all but the one left");

    let again = app.fetch_statements(pin);
    assert_eq!(again[0].outcome, Ok(AccountStatements { left_at_bank: 1 }), "it comes again");
    assert!(app.stored().is_empty());
}

#[test]
fn what_the_bank_says_about_a_statement_comes_with_it() {
    let november = MockElectronicStatement::new(fixtures::iban(fixtures::IBAN), 11, fixtures::pdf_document(11))
        .year(2026)
        .period(fixtures::date(11, 1), fixtures::date(11, 30));
    let mut app = App::new(bank([november]));

    app.fetch_statements(pin);

    let stored = app.script.stored_statements();
    let (_, statement) = &stored[0];
    assert_eq!((statement.year, statement.number), (Some(2026), Some(11)));
    assert_eq!((statement.period_start, statement.period_end), (Date::new(2026, 11, 1), Date::new(2026, 11, 30)));
}

/// A bank without PDF documents of their own sends them as printable
/// statements, with what it has to say about the closing of the account.
#[test]
fn the_notes_on_the_closing_of_the_account_come_with_its_statement() {
    let hieka = SegmentId::from_static("HIEKA");
    let edit = |find: &str, replace: &str| Reshape::Bytes {
        segment: hieka,
        find: find.as_bytes().to_vec(),
        replace: replace.as_bytes().to_vec(),
    };
    let notes = "Einwendungen innerhalb von sechs Wochen.";
    let said = [
        edit("++++DE", &format!("+{notes}+Neue Bedingungen ab Januar.+Jetzt sparen!+DE")),
        edit(fixtures::HOLDER, &format!("{}+Max Mustermann+++DOC-4711", fixtures::HOLDER)),
    ];
    let scenario = Scenario::new()
        .electronic_statement(statement(12))
        .not_offered(Transaction::ElectronicStatementPdf)
        .reshape(At::Transaction(Transaction::ElectronicStatement), said);
    let mut app = App::new(scenario);

    app.fetch_statements(pin);

    let stored = app.script.stored_statements();
    let extras = &stored[0].1.extras;
    assert_eq!(extras.text(keys::CLOSING_INFORMATION), Some(notes));
    assert_eq!(extras.text(keys::TERMS), Some("Neue Bedingungen ab Januar."));
    assert_eq!(extras.text(keys::ADVERTISEMENT), Some("Jetzt sparen!"));
    assert_eq!(extras.text(keys::DOCUMENT_ID), Some("DOC-4711"));
    assert_eq!(extras.text(keys::NAME), Some(&*format!("{}\nMax Mustermann", fixtures::HOLDER)));
    assert_eq!(extras.text(keys::IBAN), Some(fixtures::IBAN));
    assert!(extras.get(keys::CREATED_ON).is_some());
    assert_eq!(extras.check(Scope::Document), Ok(()));
}

#[test]
fn the_banks_file_name_is_kept_as_it_is() {
    let mut app = App::new(bank([statement(1).file_name("../Auszug 1.pdf")]));
    app.fetch_statements(pin);
    let extras = &app.script.stored_statements()[0].1.extras;
    assert_eq!(extras.text(keys::FILE_NAME), Some("../Auszug 1.pdf"), "only text, never a path");
}
