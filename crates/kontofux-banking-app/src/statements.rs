/* statements.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Electronic statements, backend-neutral: which linked accounts to ask
//! ([`plan`]), the request for one connection ([`StatementPlan::request`]),
//! and what to do with what arrives.
//!
//! The backend hands the documents over with checkpoints, before it
//! acknowledges them to the bank; the app stores each batch durably before
//! answering ([`kontofux_banking::client::ClientEvent::Checkpoint`]). So a
//! document counts as delivered at the bank only once the app has it, and
//! one it couldn't store comes again with the next fetch. For a batch:
//! [`pair`] gives each document its account and hashes it (without the
//! database, so it can run on a worker thread), [`receive`] drops the ones
//! the database already has (by content alone: banks may number two
//! documents alike), and the app encrypts each new one into a blob
//! and records it with [`kontofux_core::Database::add_statement`]. The
//! response then says per account what failed and what stays at the bank
//! ([`outcomes`]).
//!
//! Statements are fetched by hand, or with a sync where the user chose a
//! schedule for an account (planned by [`crate::sync::plan`]): in the sync's own
//! request, after all account data; a TAN the bank asks for them the user
//! may skip. Either way the account's link keeps what became of it
//! ([`record`]), which decides when the next one is due
//! ([`kontofux_core::StatementFetch::is_due`]).

use std::collections::{HashMap, HashSet};
use std::fmt;

use kontofux_core::{
    content_hash, AccountLink, BankConnection, Database, Date, NewStatement, StatementAttempt, StatementInfo,
    StatementOutcome,
};

use crate::sync::account_ref;
use kontofux_banking::error::{BankError, BankErrorKind};
use kontofux_banking::protocol::Request;
use kontofux_banking::types::{
    AccountRef, AccountStatements, AccountStatementsResult, ConnectionRef, Statement, StatementsRequest,
    SupportedOperations, SyncStatements, SyncStatementsResult,
};

/// Which accounts to fetch statements for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementScope {
    /// Every linked account.
    All,
    /// The linked accounts of one group.
    Group(u64),
    /// One linked account.
    Account(u64),
}

impl StatementScope {
    fn covers(self, database: &Database, account_id: u64) -> bool {
        match self {
            StatementScope::All => true,
            StatementScope::Group(id) => database
                .account_groups
                .iter()
                .find(|group| group.id == id)
                .is_some_and(|group| group.accounts.iter().any(|account| account.id == account_id)),
            StatementScope::Account(id) => account_id == id,
        }
    }
}

/// One account to fetch statements for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedStatements {
    pub account_id: u64,
    pub account: AccountRef,
}

/// What to fetch through one connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementPlan {
    pub connection_id: u64,
    pub connection: ConnectionRef,
    pub accounts: Vec<PlannedStatements>,
}

impl StatementPlan {
    /// The bank service request for this plan.
    pub fn request(&self) -> Request {
        Request::FetchStatements {
            connection: self.connection.clone(),
            request: StatementsRequest { accounts: self.accounts.iter().map(|a| a.account.clone()).collect() },
        }
    }
}

/// One plan per connection with linked accounts in `scope` whose bank offers
/// statements for them (or didn't say); empty if the backend can't fetch
/// statements.
pub fn plan(database: &Database, scope: StatementScope, operations: SupportedOperations) -> Vec<StatementPlan> {
    if !operations.statements {
        return Vec::new();
    }
    database
        .bank_connections
        .iter()
        .filter_map(|connection| {
            let accounts: Vec<PlannedStatements> = database
                .account_links_of(connection.id)
                .filter(|link| database.account(link.account_id).is_some())
                .filter(|link| scope.covers(database, link.account_id) && may_have_statements(link))
                .map(|link| PlannedStatements { account_id: link.account_id, account: account_ref(connection, link) })
                .collect();
            (!accounts.is_empty()).then(|| StatementPlan {
                connection_id: connection.id,
                connection: ConnectionRef {
                    kind: connection.kind.clone(),
                    backend_ref: connection.backend_ref.clone(),
                },
                accounts,
            })
        })
        .collect()
}

/// The accounts of `connection` whose statements a sync on `today` fetches
/// along: those whose schedule has them due, unless the bank offers none.
/// `in_scope` tells which accounts the sync is about.
pub(crate) fn planned_with_sync(
    database: &Database,
    connection: &BankConnection,
    today: Date,
    in_scope: impl Fn(&AccountLink) -> bool,
) -> Vec<PlannedStatements> {
    database
        .account_links_of(connection.id)
        .filter(|link| database.account(link.account_id).is_some() && in_scope(link))
        .filter(|link| may_have_statements(link) && link.statement_fetch.is_due(today))
        .map(|link| PlannedStatements { account_id: link.account_id, account: account_ref(connection, link) })
        .collect()
}

/// Whether the bank said that it asks for a TAN each time it sends the
/// statements of the account of `link` (a sync asks the user for it).
pub fn asks_for_tan_each_time(link: &AccountLink) -> bool {
    link.services.is_some_and(|services| services.statements_tan_required)
}

/// Whether to ask the bank for statements of the account of `link`: unless
/// it said that it offers none.
pub fn may_have_statements(link: &AccountLink) -> bool {
    link.services.is_none_or(|services| services.statements.is_usable())
}

/// A statement the database doesn't have yet, ready to be stored.
#[derive(Clone, PartialEq, Eq)]
pub struct ReceivedStatement {
    pub statement: NewStatement,
    /// The document (plaintext; encrypt it into a blob).
    pub data: Vec<u8>,
}

impl fmt::Debug for ReceivedStatement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceivedStatement").field("statement", &self.statement).field("len", &self.data.len()).finish()
    }
}

/// The documents of one checkpoint, each with its account and hashed:
/// everything [`receive`] needs besides the database. Made by [`pair`],
/// which hashes up to a checkpoint's limit of documents (hundreds of MiB),
/// so it is `Send` and the app makes it on a worker thread.
pub struct PairedStatements {
    /// Each document with its account and [`content_hash`].
    documents: Vec<(u64, [u8; 32], Statement)>,
}

impl fmt::Debug for PairedStatements {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedStatements").field("documents", &self.documents.len()).finish()
    }
}

/// Gives each document of a checkpoint the one of the request's `accounts`
/// its index names (a protocol error if it names none) and hashes it. Needs no
/// database; see [`PairedStatements`].
pub fn pair(accounts: &[PlannedStatements], documents: Vec<(u32, Statement)>) -> Result<PairedStatements, BankError> {
    let documents = documents
        .into_iter()
        .map(|(index, statement)| {
            let planned = accounts.get(index as usize).ok_or_else(|| {
                BankError::new(BankErrorKind::Protocol, "a statement for an account that wasn't requested")
            })?;
            Ok((planned.account_id, content_hash(&statement.data), statement))
        })
        .collect::<Result<_, BankError>>()?;
    Ok(PairedStatements { documents })
}

/// What arrived at one checkpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceivedStatements {
    pub new: Vec<ReceivedStatement>,
    /// Documents the database already had (or that arrived twice).
    pub known: usize,
}

/// Keeps only the statements the database doesn't have yet: those with
/// content it holds for the account, or that arrived twice, are known.
/// Each new one gets a file name no other statement of its account has.
/// Cheap: the hashing was done by [`pair`].
pub fn receive(database: &Database, paired: PairedStatements, received_on: Date) -> ReceivedStatements {
    let mut received = ReceivedStatements::default();
    let mut seen = HashSet::new();
    // The file names in use, per account, once it has a new statement.
    let mut names: HashMap<u64, HashSet<String>> = HashMap::new();
    for (account_id, hash, statement) in paired.documents {
        if database.find_statement(account_id, &hash).is_some() || !seen.insert((account_id, hash)) {
            received.known += 1;
            continue;
        }
        let mut new = new_statement(account_id, statement, received_on);
        let taken = names.entry(account_id).or_insert_with(|| {
            database.statements_of(account_id).iter().map(|stored| stored.file_name.clone()).collect()
        });
        new.statement.file_name = unique_file_name(&new.statement.file_name, |name| taken.contains(name));
        taken.insert(new.statement.file_name.clone());
        received.new.push(new);
    }
    received
}

/// `name`, or with "-2", "-3", … before its extension, whichever is not
/// `taken` first.
fn unique_file_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    let (stem, extension) =
        name.rsplit_once('.').map_or((name, String::new()), |(stem, ext)| (stem, format!(".{ext}")));
    let mut n: u64 = 2;
    loop {
        let candidate = format!("{stem}-{n}{extension}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn new_statement(account_id: u64, statement: Statement, received_on: Date) -> ReceivedStatement {
    let info = StatementInfo {
        year: statement.year,
        number: statement.number,
        period_start: statement.period_start,
        period_end: statement.period_end,
        viewed: false,
        extras: statement.extras,
    };
    ReceivedStatement {
        statement: NewStatement {
            account_id,
            file_name: file_name(&info, received_on),
            media_type: statement.media_type,
            info,
        },
        data: statement.data,
    }
}

/// The result for one planned account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatementsOutcome {
    pub account_id: u64,
    pub result: Result<AccountStatements, BankError>,
}

/// The backend's per-account results paired with the plan's accounts: a
/// protocol error if they don't answer them one by one.
pub fn outcomes(
    plan: &StatementPlan,
    results: Vec<AccountStatementsResult>,
) -> Result<Vec<AccountStatementsOutcome>, BankError> {
    if results.len() != plan.accounts.len()
        || results.iter().zip(&plan.accounts).any(|(result, planned)| result.account != planned.account)
    {
        return Err(BankError::new(BankErrorKind::Protocol, "the statements don't match the accounts requested"));
    }
    Ok(results
        .into_iter()
        .zip(&plan.accounts)
        .map(|(result, planned)| AccountStatementsOutcome { account_id: planned.account_id, result: result.outcome })
        .collect())
}

/// What became of the statements a sync fetched along for one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedWithSync {
    pub account_id: u64,
    pub outcome: SyncStatements,
}

/// The backend's results for the statements of a sync, paired with the
/// `planned` accounts. Results that don't answer them one by one count as
/// failed (a protocol error): the sync's account data is none of their
/// business.
pub fn fetched_with_sync(planned: &[PlannedStatements], results: Vec<SyncStatementsResult>) -> Vec<FetchedWithSync> {
    let answered = results.len() == planned.len()
        && results.iter().zip(planned).all(|(result, planned)| result.account == planned.account);
    let outcomes: Vec<SyncStatements> = if answered {
        results.into_iter().map(|result| result.outcome).collect()
    } else {
        let error = BankError::new(BankErrorKind::Protocol, "the statements don't match the accounts requested");
        vec![SyncStatements::Failed(error); planned.len()]
    };
    let planned = planned.iter().map(|planned| planned.account_id);
    planned.zip(outcomes).map(|(account_id, outcome)| FetchedWithSync { account_id, outcome }).collect()
}

/// How a fetch counts for the schedule; `None` if it doesn't, so the next
/// sync tries again: the bank wasn't reached, the login failed, the user
/// cancelled, or the account's turn never came. A TAN the user skipped is
/// asked again on the next day. Every other failure is the bank's answer
/// (or the app's: a document it couldn't keep) and is tried again on
/// another day.
pub fn outcome_with_sync(outcome: &SyncStatements) -> Option<StatementOutcome> {
    match outcome {
        SyncStatements::Fetched(_) => Some(StatementOutcome::Done),
        SyncStatements::Skipped => Some(StatementOutcome::NeedsTan),
        SyncStatements::Failed(error) if error.kind == BankErrorKind::Cancelled => None,
        SyncStatements::Failed(error) => outcome_of_failure(error),
        SyncStatements::NotTried => None,
    }
}

/// How the statements a sync fetched along count for their schedules, by
/// account ([`outcome_with_sync`]), in the plan's order. A failure after a
/// skipped TAN of the same request (one bank dialog) counts as skipped as
/// well: a bank may refuse the next account while the skipped challenge is
/// open, and skipping one account must not pause another.
pub fn attempts_with_sync(fetched: &[FetchedWithSync]) -> Vec<(u64, Option<StatementOutcome>)> {
    let mut skipped = false;
    fetched
        .iter()
        .map(|FetchedWithSync { account_id, outcome }| {
            let attempt = match outcome_with_sync(outcome) {
                Some(StatementOutcome::Failed) if skipped => Some(StatementOutcome::NeedsTan),
                attempt => attempt,
            };
            skipped |= *outcome == SyncStatements::Skipped;
            (*account_id, attempt)
        })
        .collect()
}

/// [`outcome_with_sync`] for a fetch by hand. Its results don't tell an
/// account it was cancelled at from those after it: neither counts.
pub fn outcome_by_hand(result: &Result<AccountStatements, BankError>) -> Option<StatementOutcome> {
    match result {
        Ok(_) => Some(StatementOutcome::Done),
        Err(error) if error.kind == BankErrorKind::Cancelled => None,
        Err(error) => outcome_of_failure(error),
    }
}

fn outcome_of_failure(error: &BankError) -> Option<StatementOutcome> {
    match error.kind {
        BankErrorKind::Network
        | BankErrorKind::Security
        | BankErrorKind::BadCredentials
        | BankErrorKind::AccessBlocked
        | BankErrorKind::ProductNotRegistered
        | BankErrorKind::TanMethodRequired
        | BankErrorKind::LoginDataChanged => None,
        _ => Some(StatementOutcome::Failed),
    }
}

/// Keeps how the fetches that started on `today` went, by account.
pub fn record(
    database: &mut Database,
    today: Date,
    outcomes: impl IntoIterator<Item = (u64, Option<StatementOutcome>)>,
) {
    for (account_id, outcome) in outcomes {
        if let Some(outcome) = outcome {
            database.record_statement_attempt(account_id, StatementAttempt { day: today, outcome });
        }
    }
}

/// A file name for a statement: by number and year if known, else by the
/// end of its period, else by the day it arrived. ASCII only.
pub fn file_name(info: &StatementInfo, received_on: Date) -> String {
    let date = |d: Date| format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day());
    match (info.year, info.number, info.period_end) {
        (Some(year), Some(number), _) => format!("statement-{year:04}-{number:03}.pdf"),
        (_, _, Some(end)) => format!("statement-{}.pdf", date(end)),
        _ => format!("statement-received-{}.pdf", date(received_on)),
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{
        AccountType, BackendId, BankAccount, BlobId, BlobKey, ConnectionKind, Currency, FinTsPinTan, LinkDecision,
        Money, StoredBlob, Timestamp,
    };

    use super::*;

    const TODAY: Date = Date::new(2026, 6, 2).unwrap();

    fn setup() -> (Database, u64, u64) {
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
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some("1".into()));
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let savings = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        let remote =
            |r: &str| BankAccount { backend_ref: Some(r.into()), currency: Some(Currency::EUR), ..Default::default() };
        db.link_bank_accounts(
            connection,
            &[(remote("10"), LinkDecision::Link(giro)), (remote("11"), LinkDecision::Link(savings))],
        )
        .unwrap();
        (db, giro, savings)
    }

    fn statements_on() -> SupportedOperations {
        SupportedOperations { statements: true, ..SupportedOperations::default() }
    }

    fn document(content: &[u8], year: Option<i32>, number: Option<u32>) -> Statement {
        Statement {
            backend_ref: None,
            media_type: "application/pdf".into(),
            data: content.to_vec(),
            year,
            number,
            period_start: None,
            period_end: None,
            extras: kontofux_core::BankExtras::default(),
        }
    }

    #[test]
    fn plans_cover_the_linked_accounts() {
        let (db, giro, savings) = setup();
        let plans = plan(&db, StatementScope::All, statements_on());
        assert_eq!(plans.len(), 1);
        let ids: Vec<u64> = plans[0].accounts.iter().map(|a| a.account_id).collect();
        assert_eq!(ids, [giro, savings]);
        assert_eq!(plans[0].accounts[0].account.backend_ref.as_deref(), Some("10"));
        assert!(matches!(plans[0].request(), Request::FetchStatements { request, .. } if request.accounts.len() == 2));

        assert_eq!(plan(&db, StatementScope::Account(savings), statements_on())[0].accounts.len(), 1);
        assert!(plan(&db, StatementScope::Account(999), statements_on()).is_empty());
        let group = db.account_groups[0].id;
        assert_eq!(plan(&db, StatementScope::Group(group), statements_on())[0].accounts.len(), 2);
        assert!(plan(&db, StatementScope::Group(group + 1), statements_on()).is_empty());
    }

    #[test]
    fn a_group_scope_covers_only_the_accounts_of_that_group() {
        let (mut db, giro, _) = setup();
        let cash = db.add_account("Wallet", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        let (bank, wallet) = (db.account_groups[0].id, db.account_groups[1].id);
        assert!(StatementScope::Group(bank).covers(&db, giro));
        assert!(!StatementScope::Group(bank).covers(&db, cash));
        assert!(StatementScope::Group(wallet).covers(&db, cash));
        assert!(!StatementScope::Group(wallet + 1).covers(&db, cash));
        assert!(plan(&db, StatementScope::All, SupportedOperations::default()).is_empty());
    }

    #[test]
    fn known_and_repeated_documents_are_dropped_by_content() {
        let (mut db, giro, savings) = setup();
        let stored = StoredBlob {
            id: BlobId([1; 16]),
            key: BlobKey::from_bytes(&[1; 32]),
            size: 3,
            content_hash: content_hash(b"old"),
        };
        let info = StatementInfo { year: Some(2026), number: Some(4), ..StatementInfo::default() };
        let new =
            NewStatement { account_id: giro, file_name: "a.pdf".into(), media_type: "application/pdf".into(), info };
        db.add_statement(new, stored, Timestamp(1)).unwrap();
        let plan = plan(&db, StatementScope::All, statements_on()).remove(0);
        let mut notes = kontofux_core::BankExtras::builder();
        notes.text(kontofux_core::extras::keys::CLOSING_INFORMATION, "Einwendungen innerhalb von sechs Wochen.");
        let notes = notes.build();
        let documents = vec![
            (0, document(b"old", None, None)),
            (0, Statement { extras: notes.clone(), ..document(b"may", Some(2026), Some(5)) }),
            (0, document(b"may", None, None)),
            (1, document(b"savings", Some(2026), Some(4))),
        ];

        let received = receive(&db, pair(&plan.accounts, documents).unwrap(), TODAY);

        assert_eq!((received.new.len(), received.known), (2, 2));
        let may = &received.new[0];
        assert_eq!((may.statement.account_id, may.data.as_slice()), (giro, &b"may"[..]));
        assert_eq!(may.statement.file_name, "statement-2026-005.pdf");
        assert!(!may.statement.info.viewed);
        assert_eq!(may.statement.info.extras, notes);
        assert_eq!(received.new[1].statement.account_id, savings);
        assert!(!format!("{may:?}").contains("may\""), "Debug hides the document");
    }

    /// Regression: a document with a stored statement's (or an earlier
    /// one's) year and number was dropped as known whatever its content,
    /// and then acknowledged to the bank: lost on both sides.
    #[test]
    fn a_document_numbered_like_another_is_kept_under_a_name_of_its_own() {
        let (mut db, giro, _) = setup();
        let stored = StoredBlob {
            id: BlobId([1; 16]),
            key: BlobKey::from_bytes(&[1; 32]),
            size: 3,
            content_hash: content_hash(b"old"),
        };
        let info = StatementInfo { year: Some(2026), number: Some(4), ..StatementInfo::default() };
        let file_name = "statement-2026-004.pdf".to_owned();
        let new = NewStatement { account_id: giro, file_name, media_type: "application/pdf".into(), info };
        db.add_statement(new, stored, Timestamp(1)).unwrap();
        let plan = plan(&db, StatementScope::All, statements_on()).remove(0);
        let documents =
            vec![(0, document(b"corrected", Some(2026), Some(4))), (0, document(b"another", Some(2026), Some(4)))];

        let received = receive(&db, pair(&plan.accounts, documents).unwrap(), TODAY);

        assert_eq!(received.known, 0);
        let names: Vec<&str> = received.new.iter().map(|new| new.statement.file_name.as_str()).collect();
        assert_eq!(names, ["statement-2026-004-2.pdf", "statement-2026-004-3.pdf"]);
    }

    #[test]
    fn documents_belong_to_a_planned_account() {
        let (db, ..) = setup();
        let plan = plan(&db, StatementScope::All, statements_on()).remove(0);
        assert_eq!(
            pair(&plan.accounts, vec![(2, document(b"x", None, None))]).unwrap_err().kind,
            BankErrorKind::Protocol
        );
    }

    #[test]
    fn pairing_is_independent_of_the_database_and_can_move_to_a_worker() {
        fn assert_send<T: Send + 'static>() {}
        assert_send::<PairedStatements>();
        assert_send::<StatementPlan>();
    }

    #[test]
    fn results_must_answer_the_plan() {
        let (db, giro, _) = setup();
        let plan = plan(&db, StatementScope::All, statements_on()).remove(0);
        let result = |account: AccountRef, left_at_bank| AccountStatementsResult {
            account,
            outcome: Ok(AccountStatements { left_at_bank }),
        };
        let answered = plan.accounts.iter().map(|a| result(a.account.clone(), 1)).collect();
        let paired = outcomes(&plan, answered).unwrap();
        assert_eq!((paired[0].account_id, paired[0].result.clone()), (giro, Ok(AccountStatements { left_at_bank: 1 })));
        let reversed = plan.accounts.iter().rev().map(|a| result(a.account.clone(), 0)).collect();
        assert_eq!(outcomes(&plan, reversed).unwrap_err().kind, BankErrorKind::Protocol);
        let short = vec![result(plan.accounts[0].account.clone(), 0)];
        assert!(outcomes(&plan, short).is_err());
    }

    fn failed(kind: BankErrorKind) -> SyncStatements {
        SyncStatements::Failed(BankError::new(kind, "x"))
    }

    /// A bank may refuse the next account in the dialog of a skipped TAN:
    /// that failure is no failed day, so skipping one account daily can't
    /// pause another. Before the skip, and with no skip, a failure counts.
    #[test]
    fn a_failure_after_a_skipped_tan_counts_as_skipped() {
        let of = |outcomes: Vec<SyncStatements>| {
            let fetched: Vec<FetchedWithSync> =
                (1..).zip(outcomes).map(|(account_id, outcome)| FetchedWithSync { account_id, outcome }).collect();
            attempts_with_sync(&fetched).into_iter().map(|(_, attempt)| attempt).collect::<Vec<_>>()
        };
        let (rejected, skipped) = (|| failed(BankErrorKind::Rejected), || SyncStatements::Skipped);
        let (failed_day, skip) = (Some(StatementOutcome::Failed), Some(StatementOutcome::NeedsTan));
        assert_eq!(of(vec![rejected(), skipped(), rejected(), rejected()]), [failed_day, skip, skip, skip]);
        assert_eq!(of(vec![rejected(), rejected()]), [failed_day, failed_day]);
        let cancelled = failed(BankErrorKind::Cancelled);
        assert_eq!(
            of(vec![skipped(), cancelled, SyncStatements::NotTried]),
            [skip, None, None],
            "no attempt stays one"
        );
    }

    #[test]
    fn results_that_do_not_answer_the_plan_count_as_failed() {
        let (db, giro, savings) = setup();
        let planned = plan(&db, StatementScope::All, statements_on()).remove(0).accounts;
        let result = |planned: &PlannedStatements| SyncStatementsResult {
            account: planned.account.clone(),
            outcome: SyncStatements::Skipped,
        };
        let of = |results| -> Vec<(u64, Option<StatementOutcome>)> {
            let fetched = fetched_with_sync(&planned, results);
            fetched.into_iter().map(|fetched| (fetched.account_id, outcome_with_sync(&fetched.outcome))).collect()
        };
        let skipped = Some(StatementOutcome::NeedsTan);
        assert_eq!(of(planned.iter().map(result).collect()), [(giro, skipped), (savings, skipped)]);
        let failed = Some(StatementOutcome::Failed);
        assert_eq!(of(planned.iter().rev().map(result).collect()), [(giro, failed), (savings, failed)], "mixed up");
        assert_eq!(of(vec![]), [(giro, failed), (savings, failed)]);
    }

    /// What isn't an attempt is tried again by the next sync, on the same
    /// day, too.
    #[test]
    fn only_what_the_bank_answered_counts_as_an_attempt() {
        let fetched = SyncStatements::Fetched(AccountStatements { left_at_bank: 1 });
        for (outcome, counts) in [
            (fetched, Some(StatementOutcome::Done)),
            (SyncStatements::Skipped, Some(StatementOutcome::NeedsTan)),
            (SyncStatements::NotTried, None),
            (failed(BankErrorKind::Rejected), Some(StatementOutcome::Failed)),
            (failed(BankErrorKind::NotSaved), Some(StatementOutcome::Failed)),
            (failed(BankErrorKind::Network), None),
            (failed(BankErrorKind::Security), None),
            (failed(BankErrorKind::BadCredentials), None),
            (failed(BankErrorKind::AccessBlocked), None),
            (failed(BankErrorKind::Cancelled), None),
        ] {
            assert_eq!(outcome_with_sync(&outcome), counts, "{outcome:?}");
        }
        let by_hand = |kind| outcome_by_hand(&Err(BankError::new(kind, "x")));
        assert_eq!(outcome_by_hand(&Ok(AccountStatements::default())), Some(StatementOutcome::Done));
        assert_eq!(by_hand(BankErrorKind::Rejected), Some(StatementOutcome::Failed));
        assert_eq!(by_hand(BankErrorKind::Network), None);
        assert_eq!(by_hand(BankErrorKind::Cancelled), None, "perhaps before the account's turn");
    }

    #[test]
    fn file_names_use_what_is_known() {
        let info = |year, number, end| StatementInfo { year, number, period_end: end, ..StatementInfo::default() };
        let may = Some(Date::new(2026, 5, 31).unwrap());
        assert_eq!(file_name(&info(Some(2026), Some(5), may), TODAY), "statement-2026-005.pdf");
        assert_eq!(file_name(&info(Some(2026), None, may), TODAY), "statement-2026-05-31.pdf");
        assert_eq!(file_name(&info(None, None, None), TODAY), "statement-received-2026-06-02.pdf");
    }
}
