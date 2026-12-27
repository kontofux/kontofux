/* documents_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Electronic statements and statement-file import the way the app runs
//! them: one service session over a pair of pipes, driven by
//! `ClientSession`, against a fake backend; then the neutral
//! post-processing (`statements::pair`/`receive` of what a checkpoint
//! handed over, `import::to_parsed_statements`) and the database.

use std::thread;
use std::time::Duration;

use kontofux_banking::client::{ClientEvent, ClientSession};
use kontofux_banking::framing;
use kontofux_banking::protocol::{ClientMessage, ServiceMessage};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::testing::duplex_pipe;
use kontofux_banking::{
    AccountData, AccountRef, AccountStatements, AccountStatementsResult, Answer, Balance, BankBackend, BankError,
    BankErrorKind, Capabilities, ClientInfo, ConnectionRef, FileContent, FileFormat, ImportFileRequest,
    ImportedAccount, ImportedFile, Operation, Prompt, RemoteTransaction, Request, RequestProblem, Response, Secret,
    SecretPrompt, Statement, StatementsRequest, SupportedOperations,
};
use kontofux_banking_app::import;
use kontofux_banking_app::statements::{self, StatementScope};
use kontofux_core::{
    AccountType, BackendId, BankAccount, BookingStatus, ConnectionKind, Currency, Database, Date, FinTsPinTan,
    ImportAccountMatch, LinkDecision, Money, StoredBlob, Timestamp,
};

const PIN: &str = "12345";
const TODAY: Date = Date::new(2026, 6, 2).unwrap();

fn operations() -> SupportedOperations {
    SupportedOperations { statements: true, import_files: true, ..SupportedOperations::default() }
}

/// Account "11" has two statements (one of them sent twice) and one it
/// can't hand over, "12" none at this bank. Files: one line per booking,
/// `IBAN;amount in cents;ref`, the only format it recognises.
struct FakeBackend;

impl BankBackend for FakeBackend {
    fn id(&self) -> BackendId {
        BackendId::new("fakefints").unwrap()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: self.id(),
            backend_name: "Fake".into(),
            components: vec![],
            protocols: vec![],
            verification_of_payee: false,
            operations: operations(),
            tan_kinds: kontofux_banking::SupportedTanKinds::default(),
        })
    }

    fn fetch_statements(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        request: &StatementsRequest,
    ) -> Result<Vec<AccountStatementsResult>, BankError> {
        let prompt =
            SecretPrompt { text: "Enter your PIN".into(), min_len: 4, max_len: 20, numeric: false, login: None };
        let pin = op.ask_secret(prompt).map_err(BankError::from)?;
        if pin.expose() != PIN {
            return Err(BankError::new(BankErrorKind::BadCredentials, "wrong PIN"));
        }
        let document = |data: &[u8], number| Statement {
            backend_ref: None,
            media_type: "application/pdf".into(),
            data: data.to_vec(),
            year: Some(2026),
            number,
            period_start: None,
            period_end: None,
            extras: kontofux_core::BankExtras::default(),
        };
        Ok((0..)
            .zip(&request.accounts)
            .map(|(index, account)| AccountStatementsResult {
                account: account.clone(),
                outcome: match account.backend_ref.as_deref() {
                    Some("11") => {
                        let documents = vec![
                            document(b"%PDF-1.7 April", Some(4)),
                            document(b"%PDF-1.7 May", Some(5)),
                            document(b"%PDF-1.7 May", Some(5)),
                        ];
                        op.store_statements(index, documents).map(|()| AccountStatements { left_at_bank: 1 })
                    }
                    _ => Err(BankError::new(BankErrorKind::Unsupported, "no e-statements for this account")),
                },
            })
            .collect())
    }

    fn import_file(&mut self, op: &Operation, file: &ImportFileRequest) -> Result<FileContent, BankError> {
        assert!(op.backend_state().is_none(), "files are parsed without the bank login data");
        let unknown = || BankError::invalid_request(RequestProblem::UnknownFormat, "unknown format");
        let format = file.format.unwrap_or(FileFormat::Mt940);
        let text = std::str::from_utf8(&file.data).map_err(|_| unknown())?;
        let mut iban = None;
        let mut transactions = Vec::new();
        for line in text.lines() {
            let fields: Vec<&str> = line.split(';').collect();
            let [account, cents, bank_ref] = fields[..] else {
                return Err(match file.format {
                    None => unknown(),
                    Some(_) => BankError::new(BankErrorKind::InvalidRequest, "not a statement file"),
                });
            };
            iban = Some(account.to_owned());
            transactions.push(RemoteTransaction {
                booking_date: TODAY,
                value_date: None,
                amount: Money::from_minor(cents.parse().unwrap(), Currency::EUR),
                status: BookingStatus::Booked,
                counterparty_name: Some("Counterparty".into()),
                counterparty_iban: None,
                counterparty_bic: None,
                purpose: format!("Booking {bank_ref}"),
                end_to_end_reference: None,
                customer_reference: None,
                mandate_reference: None,
                creditor_id: None,
                purpose_code: None,
                transaction_code: None,
                booking_key: None,
                booking_text: None,
                text_key_extension: None,
                primanota_number: None,
                batch_reference: None,
                return_reason: None,
                bank_ref: Some(bank_ref.to_owned()),
                external_id: None,
                extras: kontofux_core::BankExtras::default(),
            });
        }
        let account = ImportedAccount {
            account: AccountRef { iban, ..AccountRef::default() },
            bic: None,
            currency: Some(Currency::EUR),
            owner: None,
            data: AccountData {
                booked_balance: Some(Balance { amount: Money::from_minor(1_000, Currency::EUR), date: Some(TODAY) }),
                transactions: Some(transactions),
                ..AccountData::default()
            },
        };
        Ok(FileContent::Statements(ImportedFile { format, accounts: vec![account] }))
    }
}

/// What one run of a request showed and handed over.
struct Run {
    outcome: Result<Response, BankError>,
    prompts: usize,
    /// The documents handed over at checkpoints the app stored.
    stored: Vec<(u32, Statement)>,
}

/// Runs `request` in a fresh service session, answering PIN prompts with
/// `pin` and checkpoints with `stored`.
fn run_storing(request: Request, pin: &'static str, stored: bool) -> Run {
    let (mut client, service) = duplex_pipe().unwrap();
    let config = ServiceConfig {
        handshake_timeout: Duration::from_secs(5),
        prompt_timeout: Duration::from_secs(5),
        ..ServiceConfig::default()
    };
    let thread = thread::spawn(move || {
        let (input, output) = service.into_split();
        serve(FakeBackend, input, output, config)
    });
    let mut session = ClientSession::new();
    framing::write_frame(&mut client, &framing::frame_bytes(&ClientSession::handshake()).unwrap()).unwrap();
    session.receive_handshake(&framing::read_frame(&mut client).unwrap()).unwrap();
    let ready: ServiceMessage = framing::read_message(&mut client).unwrap();
    assert!(matches!(session.receive(ready).unwrap(), ClientEvent::Ready(_)));
    let start = session.start(request, None, vec![], ClientInfo::default()).unwrap();
    framing::write_message(&mut client, &start).unwrap();
    let mut prompts = 0;
    let mut kept = Vec::new();
    let outcome = loop {
        let message: ServiceMessage = framing::read_message(&mut client).unwrap();
        match session.receive(message).unwrap() {
            ClientEvent::Prompt { id, prompt } => {
                assert!(matches!(prompt, Prompt::Secret(_)));
                prompts += 1;
                if let Some(message) = session.answer(id, Answer::Secret(Secret::new(pin.into()))) {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            // The app stores what it got and answers.
            ClientEvent::Checkpoint { id, statements, .. } => {
                if stored {
                    kept.extend(statements);
                }
                if let Some(message) = session.checkpoint_done(id, stored) {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            ClientEvent::Finished { outcome, .. } => break outcome,
            ClientEvent::Event(_) | ClientEvent::PromptClosed(_) | ClientEvent::Received => {}
            ClientEvent::Ready(_) => panic!("second ready"),
        }
    };
    framing::write_message(&mut client, &ClientMessage::Shutdown).unwrap();
    thread.join().unwrap().unwrap();
    Run { outcome, prompts, stored: kept }
}

fn run(request: Request, pin: &'static str) -> Run {
    run_storing(request, pin, true)
}

fn database() -> (Database, u64, u64) {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    });
    let connection =
        db.add_bank_connection("Bank".into(), kind, BackendId::new("fakefints").unwrap(), Some("1".into()));
    let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
    db.account_mut(giro).unwrap().iban = Some("DE02120300000000202051".into());
    let remote =
        |r: &str| BankAccount { backend_ref: Some(r.into()), currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(
        connection,
        &[(remote("11"), LinkDecision::Link(giro)), (remote("12"), LinkDecision::Link(savings))],
    )
    .unwrap();
    (db, giro, savings)
}

/// Stores what a checkpoint handed over as the app does, with a stand-in
/// for the blob; returns how many were new.
fn store(db: &mut Database, plan: &statements::StatementPlan, documents: Vec<(u32, Statement)>) -> usize {
    let received = statements::receive(db, statements::pair(&plan.accounts, documents).unwrap(), TODAY);
    let mut stored = 0;
    for new in received.new {
        let hash = kontofux_core::content_hash(&new.data);
        let blob = StoredBlob {
            id: kontofux_core::BlobId([stored as u8; 16]),
            key: kontofux_core::BlobKey::from_bytes(&[stored as u8; 32]),
            size: new.data.len() as u64,
            content_hash: hash,
        };
        db.add_statement(new.statement, blob, Timestamp(1)).unwrap();
        stored += 1;
    }
    stored
}

#[test]
fn new_statements_are_stored_once_and_failures_stay_per_account() {
    let (mut db, giro, savings) = database();
    let plan = statements::plan(&db, StatementScope::All, operations()).remove(0);

    let run1 = run(plan.request(), PIN);
    let Ok(Response::Statements(results)) = run1.outcome else { panic!("{:?}", run1.outcome) };
    let outcomes = statements::outcomes(&plan, results).unwrap();

    assert_eq!(run1.prompts, 1);
    assert_eq!(outcomes[0].result, Ok(AccountStatements { left_at_bank: 1 }));
    assert_eq!(outcomes[1].account_id, savings);
    assert_eq!(outcomes[1].result.as_ref().unwrap_err().kind, BankErrorKind::Unsupported);
    assert_eq!(store(&mut db, &plan, run1.stored), 2);
    assert_eq!(db.statement_counts()[&giro].unviewed, 2);

    // What comes again is known.
    let again = run(plan.request(), PIN);
    assert_eq!(store(&mut db, &plan, again.stored), 0);
}

#[test]
fn statements_the_app_couldnt_store_fail_their_account() {
    let (db, ..) = database();
    let plan = statements::plan(&db, StatementScope::All, operations()).remove(0);

    let refused = run_storing(plan.request(), PIN, false);

    let Ok(Response::Statements(results)) = refused.outcome else { panic!("{:?}", refused.outcome) };
    let outcomes = statements::outcomes(&plan, results).unwrap();
    assert_eq!(outcomes[0].result.as_ref().unwrap_err().kind, BankErrorKind::NotSaved);
    assert!(refused.stored.is_empty());
}

#[test]
fn a_wrong_pin_fetches_nothing() {
    let (db, ..) = database();
    let plan = statements::plan(&db, StatementScope::All, operations()).remove(0);
    assert_eq!(run(plan.request(), "0000").outcome.unwrap_err().kind, BankErrorKind::BadCredentials);
}

#[test]
fn a_read_file_is_matched_previewed_and_imported_without_duplicates() {
    let (mut db, giro, _) = database();
    let file = b"DE02120300000000202051;-1250;REF-1\nDE02120300000000202051;9900;REF-2\n".to_vec();

    let first = run(import::request(None, file.clone()), PIN);
    let Ok(Response::Imported(FileContent::Statements(imported))) = first.outcome else {
        panic!("{:?}", first.outcome)
    };
    assert_eq!(imported.format, FileFormat::Mt940, "the backend recognised it");
    let statements = import::to_parsed_statements(imported);

    assert_eq!(first.prompts, 0, "reading a file never asks anything");
    assert_eq!(db.match_import_account(&statements[0]), ImportAccountMatch::Matched(giro));
    let preview = db.account_snapshot(giro).unwrap().import_transactions(
        &statements[0],
        giro,
        TODAY,
        kontofux_core::Timestamp(0),
    );
    assert_eq!(preview.imported, 2);
    assert_eq!(db.import_transactions(&statements[0], giro, TODAY, kontofux_core::Timestamp(0)), preview);
    assert_eq!(db.account(giro).unwrap().balance, Money::from_minor(1_000, Currency::EUR));

    let again = run(import::request(Some(FileFormat::Mt940), file), PIN);
    let Ok(Response::Imported(FileContent::Statements(imported))) = again.outcome else { panic!() };
    let summary =
        db.import_transactions(&import::to_parsed_statements(imported)[0], giro, TODAY, kontofux_core::Timestamp(0));
    assert_eq!((summary.imported, summary.skipped_duplicates), (0, 2));

    let unknown = run(import::request(None, b"garbage".to_vec()), PIN).outcome.unwrap_err();
    assert_eq!(unknown.problem, Some(RequestProblem::UnknownFormat), "the user is asked which format it is");
    let refused = run(import::request(Some(FileFormat::Mt940), b"garbage".to_vec()), PIN).outcome.unwrap_err();
    assert_eq!(refused.kind, BankErrorKind::InvalidRequest);
}
