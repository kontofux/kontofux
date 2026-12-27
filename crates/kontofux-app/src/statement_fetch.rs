/* statement_fetch.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Keeping the electronic statements a bank operation brings, and fetching
// them by hand ("Fetch New"; with a sync: `crate::bank_sync`). Each batch
// is stored encrypted and saved before the bank may count it as delivered
// (`Receiver`, at the operation's checkpoints; see
// `kontofux_banking_app::statements`); hashing, encrypting and writing the
// documents run on worker threads. Fetching goes connection by connection,
// so one that fails doesn't cost the others theirs.

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use kontofux_banking::{Response, Statement};
use kontofux_banking_app::statements::{self, PlannedStatements, ReceivedStatement, StatementPlan, StatementScope};
use kontofux_core::{AttachmentError, AttachmentKind, Database, Date, StatementSchedule, Timestamp};

use crate::accounts::new_statements_text;
use crate::application::App;
use crate::bank_progress::{statements_step, StepNames};
use crate::bank_service::{BankFailure, BankService, DocumentStore, ProgressScope};
use crate::change::Change;
use crate::i18n::{gettext, ngettext};
use crate::undo::UndoToken;
use crate::worker;

/// What became of a statement the database was asked to record.
#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    Stored,
    /// The same document is stored already.
    AlreadyStored,
    /// Its account was deleted meanwhile, or the database locked: not
    /// kept, so the bank must offer it again.
    NotKept,
}

fn recorded(added: Option<Result<u64, AttachmentError>>) -> Recorded {
    match added {
        Some(Ok(_)) => Recorded::Stored,
        Some(Err(AttachmentError::Duplicate(_))) => Recorded::AlreadyStored,
        Some(Err(AttachmentError::UnknownAccount(_))) | None => Recorded::NotKept,
    }
}

/// Stores the statements of one request as they arrive, at its checkpoints.
pub(crate) struct Receiver {
    app: App,
    /// The accounts the request names for its statements.
    accounts: Vec<PlannedStatements>,
    received_on: Date,
    /// How many new statements were stored.
    stored: Cell<usize>,
}

impl Receiver {
    pub(crate) fn new(app: &App, accounts: Vec<PlannedStatements>, received_on: Date) -> Self {
        Receiver { app: app.clone(), accounts, received_on, stored: Cell::new(0) }
    }

    /// How many new statements were stored so far.
    pub(crate) fn stored(&self) -> usize {
        self.stored.get()
    }

    /// Stores `documents`; whether every one is kept, or was known already.
    async fn keep(&self, documents: Vec<(u32, Statement)>) -> bool {
        // Hashing up to hundreds of MiB of documents: not on the main
        // thread.
        let accounts = self.accounts.clone();
        let paired = match worker::run("statement-hash", move || statements::pair(&accounts, documents)).await {
            Ok(Ok(paired)) => paired,
            Ok(Err(error)) => {
                log::error!("Statements that can't be stored arrived: {error}");
                return false;
            }
            Err(_) => {
                log::error!("Hashing the statements failed");
                return false;
            }
        };
        let received = self.app.with_database(|db| statements::receive(db, paired, self.received_on));
        // Locked meanwhile: nothing is stored, so nothing counts as
        // delivered.
        let Some(received) = received else { return false };
        let mut all_kept = true;
        for statement in received.new {
            all_kept &= self.store_one(statement).await;
        }
        all_kept
    }

    /// Encrypts `statement` into a blob and records it; the checkpoint that
    /// handed it over saves the database. Whether it is kept.
    async fn store_one(&self, statement: ReceivedStatement) -> bool {
        if self.app.with_database(|_| ()).is_none() {
            return false;
        }
        let ReceivedStatement { statement, data } = statement;
        let store = self.app.dirs().attachment_store();
        let blob = match worker::run("statement-store", move || store.write(&data)).await {
            Ok(Ok(blob)) => blob,
            Ok(Err(e)) => {
                log::error!("Could not store a statement: {e}");
                return false;
            }
            Err(_) => {
                log::error!("Could not store a statement");
                return false;
            }
        };
        let blob_id = blob.id;
        let added = self.app.try_mutate(Change::Sidebar, |db| db.add_statement(statement, blob, Timestamp::now()));
        let recorded = recorded(added);
        if recorded == Recorded::Stored {
            self.stored.set(self.stored.get() + 1);
            return true;
        }
        if let Err(e) = self.app.dirs().attachment_store().remove(blob_id) {
            log::warn!("Could not remove an unused statement file: {e}");
        }
        recorded == Recorded::AlreadyStored
    }
}

impl DocumentStore for Receiver {
    fn store(&self, documents: Vec<(u32, Statement)>) -> Pin<Box<dyn Future<Output = bool> + '_>> {
        Box::pin(self.keep(documents))
    }
}

/// What fetching statements by hand brought.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FetchedStatements {
    /// How many new statements were stored.
    pub stored: usize,
    /// Documents the bank offers that Kontofux can't take: they stay new at
    /// the bank.
    pub left_at_bank: u32,
    pub failures: Vec<BankFailure>,
    /// No bank offers statements for the accounts asked for: nothing was
    /// tried.
    pub none_offered: bool,
}

impl FetchedStatements {
    /// What it brought, for a toast.
    pub fn summary(&self, scope: StatementScope) -> String {
        if self.none_offered {
            crate::statements_view::none_offered_text(scope)
        } else if self.stored == 0 {
            gettext("No new statements")
        } else {
            new_statements_text(self.stored)
        }
    }
}

/// What the user should know about `count` statements their bank offers that
/// Kontofux can't take (not a PDF, too large).
pub fn left_at_bank_text(count: u32) -> String {
    ngettext(
        "Your bank offers {n} statement Kontofux can't store. It stays available in your online banking: download it there.",
        "Your bank offers {n} statements Kontofux can't store. They stay available in your online banking: download them there.",
        count,
    )
    .replace("{n}", &count.to_string())
}

impl App {
    /// Fetches the new statements of `scope` by hand, on the local day
    /// `today`, with the progress dialog of `service`. Every account's
    /// attempt is kept, so its schedule goes on from there. `Err` if online
    /// banking can't run; `None` while locked.
    pub async fn fetch_statements(
        &self,
        service: &Rc<BankService>,
        scope: StatementScope,
        today: Date,
    ) -> Option<Result<FetchedStatements, BankFailure>> {
        // What the bank sends is stored before the database may lock.
        let _unlocked = self.hold_unlocked();
        let operations = match service.capabilities().await {
            Ok(capabilities) => capabilities.operations,
            Err(failure) => return Some(Err(failure)),
        };
        let plans = self.with_database(|db| statements::plan(db, scope, operations))?;
        let mut fetched = FetchedStatements { none_offered: plans.is_empty(), ..FetchedStatements::default() };
        let total = u32::try_from(plans.len()).unwrap_or(u32::MAX);
        let progress = ProgressScope::dialog(service);
        for (number, plan) in (1..).zip(plans) {
            if progress.is_cancelled() {
                break;
            }
            progress.set_step(&self.connection_name(plan.connection_id), number, total);
            if let Err(failure) = self.fetch_connection_statements(service, plan, today, &mut fetched).await {
                let stop = failure.is_cancelled();
                fetched.failures.push(failure);
                if stop {
                    break;
                }
            }
        }
        Some(Ok(fetched))
    }

    /// Fetches what `plan` names into `fetched`; `Err` if the whole request
    /// failed.
    async fn fetch_connection_statements(
        &self,
        service: &Rc<BankService>,
        plan: StatementPlan,
        today: Date,
        fetched: &mut FetchedStatements,
    ) -> Result<(), BankFailure> {
        let receiver = Receiver::new(self, plan.accounts.clone(), today);
        let names = plan.accounts.iter().map(|planned| statements_step(&self.account_name(planned.account_id)));
        let steps = StepNames { statements: names.collect(), ..StepNames::default() };
        let response = service.fetch(plan.request(), &steps, Some(&receiver)).await.response;
        fetched.stored += receiver.stored();
        let outcomes = match response? {
            Response::Statements(results) => statements::outcomes(&plan, results).map_err(BankFailure::Bank)?,
            _ => return Err(BankFailure::Interrupted("unexpected response to a statements request".into())),
        };
        let attempts = outcomes.iter().map(|o| (o.account_id, statements::outcome_by_hand(&o.result)));
        self.mutate(Change::Sidebar, |db| statements::record(db, today, attempts));
        for outcome in outcomes {
            match outcome.result {
                Ok(result) => fetched.left_at_bank = fetched.left_at_bank.saturating_add(result.left_at_bank),
                Err(error) => fetched.failures.push(BankFailure::Bank(error)),
            }
        }
        Ok(())
    }

    /// Marks a statement as seen (no longer "New").
    pub fn mark_statement_viewed(&self, id: u64) {
        // Refused, and so not saved, if it is marked already.
        let _ = self.try_mutate(Change::Sidebar, |db| db.mark_statement_viewed(id).then_some(()).ok_or(()));
    }

    /// Deletes the statement stored as attachment `id`, with a backup before
    /// it or before the run of deletions it is part of; `None` if there is none (any more). Its document stays on disk as
    /// long as the undo or a backup may need it. Ask first (see
    /// [`crate::statements_view::delete_question`]).
    pub fn delete_statement(&self, id: u64) -> Option<UndoToken> {
        let statement = |db: &Database| {
            db.attachment(id).filter(|stored| stored.kind == AttachmentKind::BankStatement).map(|stored| stored.blob_id)
        };
        let document = self.with_database(statement)??;
        let (_, undo) = self
            .with_statement_backup(document, |app| {
                app.mutate_with_undo(Change::Sidebar, |db| db.remove_attachment(id).ok_or(()))
            })?
            .ok()?;
        Some(undo)
    }

    /// Sets when a sync fetches the statements of `account_id` (`None`: only
    /// by hand).
    pub fn set_statement_schedule(&self, account_id: u64, schedule: Option<StatementSchedule>) {
        let _ = self
            .try_mutate(Change::Sidebar, |db| db.set_statement_schedule(account_id, schedule).then_some(()).ok_or(()));
    }

    /// The name of the bank connection `id`, empty if it is gone.
    pub fn connection_name(&self, id: u64) -> String {
        self.with_database(|db| db.bank_connection(id).map(|connection| connection.name.clone()))
            .flatten()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a statement of an account deleted while the fetch ran
    /// counted as neither stored nor failed, so the bank was told it had
    /// arrived.
    #[test]
    fn a_statement_of_a_deleted_account_is_not_kept() {
        assert_eq!(recorded(Some(Err(AttachmentError::UnknownAccount(3)))), Recorded::NotKept);
        assert_eq!(recorded(None), Recorded::NotKept);
        assert_eq!(recorded(Some(Err(AttachmentError::Duplicate(1)))), Recorded::AlreadyStored);
        assert_eq!(recorded(Some(Ok(1))), Recorded::Stored);
    }

    #[test]
    fn a_fetch_by_hand_says_what_it_brought() {
        let scope = StatementScope::All;
        let fetched = |stored| FetchedStatements { stored, ..FetchedStatements::default() };
        assert_eq!(fetched(0).summary(scope), "No new statements");
        assert_eq!(fetched(2).summary(scope), "2 new statements");
        let none = FetchedStatements { none_offered: true, ..FetchedStatements::default() };
        assert_eq!(none.summary(scope), "No bank offers electronic statements for these accounts.");
    }
}
