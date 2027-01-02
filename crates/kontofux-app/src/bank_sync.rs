/* bank_sync.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// One connection's part of a synchronization (`App::synchronize_connection`;
// the GNOME app's `bank_sync` runs the series) and what the whole reports:
// what it fetched, what failed, with the banks' own messages (untrusted,
// plain text), and what the user should know although nothing failed.
// One failing account or connection doesn't stop the others; a cancel, or
// a bank service that can't run, stops the series.
//
// Electronic statements due by the accounts' schedules come along with the
// connection's account data, after them. The progress names each account's
// step ("Fetching statements for Giro"), so a TAN the bank asks for them is
// asked like any other, and the user may skip it: then they are tried again
// on the next day with a sync. They never count as a failure of the
// synchronization, and what went wrong with them is said quietly, in the
// summary: a bank that keeps refusing them would otherwise bring a dialog
// with every day's first sync (after a few days the schedule pauses). A
// PIN declined for a connection that was contacted only for statements
// skips that connection for the day, not the series.
//
// The lists of the orders the bank holds for the accounts (standing orders,
// scheduled transfers) come along as well, right after the account data,
// unless the user fetches them by hand. They ask for a TAN only for an account
// whose user wants them with each synchronization all the same; then it may be
// skipped like one for statements. As with those only the summary says that one
// failed; what a list left out means, its own view says. Before anything that
// may ask for a TAN the bank is asked what became of instant transfers it
// hadn't settled: one that failed after all is a notice, any other answer only
// shows in Payment Orders.

use std::rc::Rc;

use kontofux_banking::{BankErrorKind, FetchedData, InstantAnswer, Response, SyncStatements};
use kontofux_banking_app::held_orders::NotBrought;
use kontofux_banking_app::instant_orders::Breakdown;
use kontofux_banking_app::statements::{self, FetchedWithSync};
use kontofux_banking_app::sync::{self, AccountFailure, AccountReport, ConnectionPlan, SyncNotes};
use kontofux_banking_app::{held_orders, instant_orders};
use kontofux_core::{Date, Pause, PaymentOrder, Settings, StatementOutcome, SyncError, Timestamp};

use crate::accounts::new_statements_text;
use crate::application::App;
use crate::bank_progress::{
    bank_statements_step, scheduled_transfers_step, securities_step, standing_orders_step, statements_step,
    transactions_step, StepNames,
};
use crate::bank_service::{BankFailure, BankService, Counterpart, DocumentStore};
use crate::change::Change;
use crate::dates::{format_date, format_timestamp};
use crate::i18n::{gettext, ngettext};
use crate::import_dialog::completed_text;
use crate::payment_form::format_amount;
use crate::statement_fetch::Receiver;

/// "Last synchronized: …" or "Not synchronized yet".
pub fn last_sync_text(last_sync: Option<Timestamp>) -> String {
    match last_sync {
        // Translators: {} is a date and time.
        Some(timestamp) => gettext("Last synchronized: {}").replace("{}", &format_timestamp(timestamp)),
        None => gettext("Not synchronized yet"),
    }
}

impl App {
    /// Synchronizes the accounts of `plan`, and fetches the statements that
    /// are due with them, through `service`: everything it brings is stored
    /// before this returns, account by account, and told in `report`. The
    /// sync started on the local day `today`; `series_cancelled` tells
    /// whether the user cancelled it (rather than declined the PIN).
    pub async fn synchronize_connection(
        &self,
        service: &Rc<BankService>,
        plan: &ConnectionPlan,
        today: Date,
        series_cancelled: impl Fn() -> bool,
        report: &mut SyncReport,
    ) {
        report.settings = self.settings();
        let receiver = Receiver::new(self, plan.statements.clone(), today);
        let documents = (!plan.statements.is_empty()).then_some(&receiver as &dyn DocumentStore);
        let fetched = service.fetch(plan.request(), &self.sync_steps(plan), documents).await;
        report.new_statements += receiver.stored();
        let data = match fetched.response {
            Ok(Response::AccountData(data)) => Ok(data),
            Ok(_) => Err(BankFailure::Interrupted("unexpected response to a fetch request".into())),
            Err(failure) => Err(failure),
        };
        let applied = data.and_then(|FetchedData { accounts, held_orders, instant_orders, statements }| {
            // First: account data that don't answer the plan are no reason
            // to ask for the rest again.
            let skipped = self.note_held_orders(plan, held_orders, today, report);
            self.note_instant_orders(plan, instant_orders, today, report);
            self.note_statements(plan, statements, skipped, today, report);
            sync::batches(plan, accounts, Timestamp::now(), crate::dates::today()).map_err(BankFailure::Bank)
        });
        let expired_consent = |error: &kontofux_banking::BankError| error.kind == BankErrorKind::ConsentExpired;
        let mut expired = false;
        let counterpart = Counterpart::of(&plan.connection.kind);
        match applied {
            Ok(outcomes) if outcomes.is_empty() => {}
            Ok(outcomes) => {
                let accounts = self.mutate(Change::Ledger, |db| sync::apply(db, outcomes)).unwrap_or_default();
                for account in &accounts {
                    expired |= matches!(&account.result, Err(AccountFailure::Bank(error)) if expired_consent(error));
                    report.add_account(self.account_name(account.account_id), account, counterpart);
                }
            }
            // Only statements were due, and the user declined the PIN: not
            // asked again today, and the next connection's turn. Any other
            // Cancel stops the synchronization, as everywhere.
            Err(failure)
                if plan.accounts.is_empty()
                    && failure.is_cancelled()
                    && fetched.pin_declined
                    && !series_cancelled() =>
            {
                let declined = plan.statements.iter().map(|s| (s.account_id, Some(StatementOutcome::Declined)));
                self.record_statement_attempts(today, declined);
                report.statements_declined.push(self.connection_name(plan.connection_id));
            }
            Err(failure) => {
                if let Some(breakdown) = broke_down(&failure) {
                    // Perhaps over the lists, the questions or the
                    // statements: without them today, the next sync brings
                    // at least the account data.
                    if !(plan.held_orders.is_empty() && plan.instant_orders.is_empty()) {
                        self.mutate(Change::Hidden, |db| {
                            held_orders::record_breakdown(db, plan.connection_id, &plan.held_orders, today);
                            instant_orders::record_breakdown(db, &plan.instant_orders, breakdown, today);
                        });
                    }
                    let failed = plan.statements.iter().map(|s| (s.account_id, Some(StatementOutcome::Failed)));
                    self.record_statement_attempts(today, failed);
                }
                expired |= matches!(&failure, BankFailure::Bank(error) if expired_consent(error));
                report.add_connection_failure(self.connection_name(plan.connection_id), &failure, counterpart);
            }
        }
        self.note_consent(plan.connection_id, expired, today, report);
        if fetched.cancelled {
            // The app's own record of the user's Cancel, whatever the helper
            // reported (e.g. a skip): the series stops.
            report.note_cancelled();
        }
    }

    /// Tells in `report` what the consent of the connection `id` needs
    /// (see [`SyncReport::add_consent`]).
    fn note_consent(&self, id: u64, expired: bool, today: Date, report: &mut SyncReport) {
        let found = self.with_database(|db| {
            let connection = db.bank_connection(id)?;
            connection.kind.plugin()?;
            let note = crate::consent::note(connection, today);
            Some((connection.name.clone(), note, crate::consent::renew_link(db, connection)))
        });
        if let Some((name, note, link)) = found.flatten() {
            report.add_consent(name, expired, note, link);
        }
    }

    /// What the steps of `plan` are called, by its accounts' names. A login
    /// for statements alone is for those of all its accounts: it is named
    /// by the bank connection.
    fn sync_steps(&self, plan: &ConnectionPlan) -> StepNames {
        let account_data = plan.accounts.iter().map(|planned| {
            let name = self.account_name(planned.account_id);
            let depot = planned.fetch.transactions.is_none()
                && (planned.fetch.holdings || planned.fetch.depot_movements.is_some());
            if depot {
                securities_step(&name)
            } else {
                transactions_step(&name)
            }
        });
        let lists_of = |step: fn(&str) -> String| {
            plan.held_orders.iter().map(|planned| step(&self.account_name(planned.account_id))).collect()
        };
        let statements = plan.statements.iter().map(|planned| statements_step(&self.account_name(planned.account_id)));
        let logging_in =
            plan.accounts.is_empty().then(|| bank_statements_step(&self.connection_name(plan.connection_id)));
        StepNames {
            account_data: account_data.collect(),
            standing_orders: lists_of(standing_orders_step),
            scheduled_transfers: lists_of(scheduled_transfers_step),
            statements: statements.collect(),
            logging_in,
            ..StepNames::default()
        }
    }

    /// Keeps the lists of held orders fetched for `plan`, and reports those
    /// that failed or were skipped; whether the user skipped the TAN for one.
    fn note_held_orders(
        &self,
        plan: &ConnectionPlan,
        results: Vec<kontofux_banking::AccountHeldOrders>,
        today: Date,
        report: &mut SyncReport,
    ) -> bool {
        if plan.held_orders.is_empty() {
            return false;
        }
        let kept = self.mutate(Change::Hidden, |db| {
            held_orders::apply(db, plan.connection_id, &plan.held_orders, results, today, Timestamp::now())
        });
        let NotBrought { failed, skipped, tan_refused } = kept.unwrap_or_default();
        report.held_orders_failed.extend(failed.into_iter().map(|account_id| self.account_name(account_id)));
        let names = skipped.iter().map(|account_id| self.account_name(*account_id));
        report.held_orders_skipped.extend(names);
        report.tan_refused.extend(tan_refused.map(|account_id| self.account_name(account_id)));
        !skipped.is_empty()
    }

    /// Keeps what the bank said about the instant transfers of `plan`, and
    /// tells about those that failed after all.
    fn note_instant_orders(
        &self,
        plan: &ConnectionPlan,
        answers: Vec<InstantAnswer>,
        today: Date,
        report: &mut SyncReport,
    ) {
        if plan.instant_orders.is_empty() {
            return;
        }
        let at = Timestamp::now();
        let settings = report.settings;
        let failed = self.mutate(Change::Hidden, |db| {
            let failed = instant_orders::apply(db, &plan.instant_orders, answers, today, at);
            let orders = failed.into_iter().filter_map(|id| db.payment_order(id));
            orders.map(|order| (order.account_id(), failed_instant_transfer_text(order, settings))).collect::<Vec<_>>()
        });
        for (account_id, message) in failed.unwrap_or_default() {
            report.notices.push(Failure { subject: self.account_name(account_id), message, bank_message: None });
        }
    }

    /// Keeps and reports what became of the statements of `plan`;
    /// `skipped_before`: the user skipped a TAN before they were read.
    fn note_statements(
        &self,
        plan: &ConnectionPlan,
        results: Vec<kontofux_banking::SyncStatementsResult>,
        skipped_before: bool,
        today: Date,
        report: &mut SyncReport,
    ) {
        if plan.statements.is_empty() {
            return;
        }
        let fetched = statements::fetched_with_sync(&plan.statements, results);
        self.record_statement_attempts(today, statements::attempts_with_sync(&fetched, skipped_before).into_iter());
        for FetchedWithSync { account_id, outcome } in fetched {
            let paused =
                self.with_database(|db| db.account_link(account_id).and_then(|link| link.statement_fetch.pause()));
            report.add_statements(
                self.account_name(account_id),
                &outcome,
                paused.flatten() == Some(Pause::KeepsFailing),
            );
        }
    }

    fn record_statement_attempts(&self, today: Date, attempts: impl Iterator<Item = (u64, Option<StatementOutcome>)>) {
        let attempts: Vec<_> = attempts.filter(|(_, outcome)| outcome.is_some()).collect();
        if !attempts.is_empty() {
            self.mutate(Change::Sidebar, |db| statements::record(db, today, attempts));
        }
    }

    /// The name of account `id`, empty if it is gone.
    pub(crate) fn account_name(&self, id: u64) -> String {
        self.with_database(|db| db.account(id).map(|account| account.name.clone())).flatten().unwrap_or_default()
    }
}

/// An instant transfer that failed although the bank had accepted it: what
/// that means for the user, who may have to pay again.
fn failed_instant_transfer_text(order: &PaymentOrder, settings: Settings) -> String {
    // Translators: {amount} is e.g. "42.00 €", {payee} the recipient's name.
    gettext("The instant transfer of {amount} to {payee} failed after your bank had accepted it. The money should come back to your account: check that it did before you send the transfer again.")
        .replace("{amount}", &format_amount(settings, order.amount()))
        .replace("{payee}", order.payee_name())
}

/// How a request failed because the helper or the backend did, not by what
/// the bank or the user said; `None` for any other failure.
fn broke_down(failure: &BankFailure) -> Option<Breakdown> {
    match failure {
        BankFailure::Interrupted(_) | BankFailure::NotResponding => Some(Breakdown::HelperLost),
        BankFailure::Bank(error) if matches!(error.kind, BankErrorKind::Backend | BankErrorKind::Protocol) => {
            Some(Breakdown::Reported)
        }
        _ => None,
    }
}

/// Something that went wrong, for the list of failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The account or connection concerned.
    pub subject: String,
    pub message: String,
    /// What the bank said (untrusted, plain text).
    pub bank_message: Option<String>,
}

/// What a whole synchronization did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// How its texts write amounts: the app's, set by each connection's
    /// synchronization.
    pub settings: Settings,
    pub new_transactions: usize,
    /// Stored transactions that learned something the bank says about them.
    pub completed: usize,
    /// New movements of securities accounts.
    pub new_security_entries: usize,
    pub updated_accounts: usize,
    /// New electronic statements that came along and were stored.
    pub new_statements: usize,
    /// Statements banks offer that Kontofux can't store.
    pub statements_left_at_bank: u32,
    /// Payment orders recorded as not executed whose booking arrived.
    pub payments_executed_despite: usize,
    pub failures: Vec<Failure>,
    /// What the user should know although nothing failed.
    pub notices: Vec<Failure>,
    /// Securities accounts "Synchronize All" left out because their bank
    /// asks for a TAN every time.
    pub left_out_for_tan: usize,
    /// Securities accounts it synchronized without their movements, for
    /// which their bank asks for a TAN every time.
    pub movements_left_out: usize,
    /// Accounts whose bank turned out to want a TAN for its list of pending
    /// transactions: they are synchronized without it from now on.
    pub pending_lists_need_tan: Vec<String>,
    /// Accounts with a list of standing orders or scheduled transfers that
    /// could not be fetched, or not completely, so that the last one stays.
    pub held_orders_failed: Vec<String>,
    /// Accounts with such a list the user skipped a TAN for (asked again on
    /// another day).
    pub held_orders_skipped: Vec<String>,
    /// Accounts for whose lists or statements the bank refused the TAN or
    /// approval: nothing after them was asked for.
    pub tan_refused: Vec<String>,
    /// Accounts whose statements could not be fetched along (tried again
    /// on another day).
    pub statements_failed: Vec<String>,
    /// Accounts whose statements are no longer fetched along: it failed on
    /// several days.
    pub statements_paused: Vec<String>,
    /// Accounts whose statements the user skipped a TAN for (tried again
    /// on another day).
    pub statements_skipped: Vec<String>,
    /// Connections contacted only for statements, whose PIN the user
    /// declined.
    pub statements_declined: Vec<String>,
    pub cancelled: bool,
    /// No further connection should be synchronized (cancelled, or the bank
    /// service can't run).
    pub stopped: bool,
    /// Where the user renews the consent of connections whose consent
    /// ended or ends soon (see [`crate::consent`]), each page once.
    pub renew: Vec<RenewAccess>,
}

/// A page where the user renews a connection's consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewAccess {
    /// The connection's name.
    pub connection: String,
    /// The approved plugin's `renew` page.
    pub link: String,
}

impl SyncReport {
    /// What became of the account `name` of a connection to `counterpart`.
    pub fn add_account(&mut self, name: String, account: &AccountReport, counterpart: Counterpart) {
        match &account.result {
            Ok(summary) => {
                self.new_transactions += summary.new_transactions;
                self.new_security_entries += summary.new_security_entries;
                self.completed += summary.completed + summary.completed_security_entries;
                self.movements_left_out += usize::from(account.notes.movements_left_out);
                self.updated_accounts += 1;
                self.payments_executed_despite += summary.payments_executed_despite;
                if summary.pending_list_needs_tan {
                    self.pending_lists_need_tan.push(name.clone());
                }
                if summary.converted_to_depot {
                    self.notices.push(Failure {
                        subject: name.clone(),
                        message: gettext(
                            "The bank reports this account as a securities account, so it is one now. While it has no entries, Edit Account can change its type back.",
                        ),
                        bank_message: None,
                    });
                }
            }
            Err(AccountFailure::Bank(error)) if error.kind == BankErrorKind::Cancelled => {
                self.cancelled = true;
                self.stopped = true;
            }
            Err(AccountFailure::Bank(error)) => {
                let failure = BankFailure::Bank(error.clone());
                self.failures.push(Failure {
                    subject: name.clone(),
                    message: failure.user_message_for(counterpart),
                    bank_message: failure.bank_message().map(str::to_owned),
                });
            }
            Err(AccountFailure::Database(error)) => self.failures.push(Failure {
                subject: name.clone(),
                message: database_failure_message(*error),
                bank_message: None,
            }),
        }
        if let Ok(summary) = &account.result {
            // Movements the database couldn't use count as entries left out.
            let unusable = u32::try_from(summary.skipped_security_movements).unwrap_or(u32::MAX);
            let notes =
                SyncNotes { skipped_entries: account.notes.skipped_entries.saturating_add(unusable), ..account.notes };
            for message in notes_text(&notes) {
                self.failures.push(Failure { subject: name.clone(), message, bank_message: None });
            }
            if summary.other_currency > 0 {
                let left_out = summary.other_currency;
                let message = ngettext(
                    "{} transaction (booked or pending) in another currency than the account's was not imported.",
                    "{} transactions (booked or pending) in another currency than the account's were not imported.",
                    count(left_out),
                )
                .replace("{}", &left_out.to_string());
                self.failures.push(Failure { subject: name.clone(), message, bank_message: None });
            }
            // What was left out or marked as another source's.
            for message in crate::source_switch::sync_notes(summary, self.settings) {
                self.notices.push(Failure { subject: name.clone(), message, bank_message: None });
            }
        }
    }

    /// What became of the statements of the account `name` that were fetched
    /// along; `paused`: failing again paused its schedule. Nothing to say if
    /// its turn never came (what ended the operation is reported elsewhere)
    /// or the user cancelled it.
    fn add_statements(&mut self, name: String, outcome: &SyncStatements, paused: bool) {
        if matches!(outcome, SyncStatements::Failed(error) if error.kind == BankErrorKind::TanRefused) {
            self.tan_refused.push(name.clone());
        }
        match outcome {
            SyncStatements::Fetched(fetched) => {
                self.statements_left_at_bank = self.statements_left_at_bank.saturating_add(fetched.left_at_bank);
            }
            SyncStatements::Failed(error) if error.kind == BankErrorKind::Cancelled => self.note_cancelled(),
            SyncStatements::Failed(_) if paused => self.statements_paused.push(name),
            SyncStatements::Failed(_) => self.statements_failed.push(name),
            SyncStatements::Skipped => self.statements_skipped.push(name),
            SyncStatements::NotTried => {}
        }
    }

    /// What the consent of the connection `name` needs: `expired`, its
    /// sync failed because the consent ended; `note`, what its connection
    /// says of the consent's end; `link`, its renew page. Notes an ending
    /// consent (an ended one failed already, saying so) and offers the
    /// page.
    pub fn add_consent(
        &mut self,
        name: String,
        expired: bool,
        note: Option<crate::consent::ConsentNote>,
        link: Option<String>,
    ) {
        if let Some(note) = note.filter(|_| !expired) {
            let message = crate::consent::note_text(note);
            self.notices.push(Failure { subject: name.clone(), message, bank_message: None });
        }
        if expired || note.is_some() {
            if let Some(link) = link.filter(|link| !self.renew.iter().any(|known| known.link == *link)) {
                self.renew.push(RenewAccess { connection: name, link });
            }
        }
    }

    /// The user cancelled the synchronization.
    pub fn note_cancelled(&mut self) {
        self.cancelled = true;
        self.stopped = true;
    }

    /// Why the connection `name` to `counterpart` failed as a whole.
    pub fn add_connection_failure(&mut self, name: String, failure: &BankFailure, counterpart: Counterpart) {
        if failure.is_cancelled() {
            self.cancelled = true;
        } else {
            self.failures.push(Failure {
                subject: name,
                message: failure.user_message_for(counterpart),
                bank_message: failure.bank_message().map(str::to_owned),
            });
        }
        // A cancel stops everything; so does a bank service that can't run.
        // A failed login (e.g. a wrong PIN) only concerns its connection.
        self.stopped |= failure.is_cancelled() || !matches!(failure, BankFailure::Bank(_));
    }

    /// "12 new transactions, 2 accounts updated"; with "3 new securities
    /// transactions" where a securities account brought any, and "40
    /// completed with more details" where the bank said more about stored
    /// ones (as after an update that keeps more of it).
    pub fn summary(&self) -> String {
        let mut transactions = ngettext("{} new transaction", "{} new transactions", count(self.new_transactions))
            .replace("{}", &self.new_transactions.to_string());
        if self.new_security_entries > 0 {
            let securities = ngettext(
                "{} new securities transaction",
                "{} new securities transactions",
                count(self.new_security_entries),
            )
            .replace("{}", &self.new_security_entries.to_string());
            // Translators: e.g. "12 new transactions, 3 new securities transactions".
            transactions = gettext("{transactions}, {securities}")
                .replace("{transactions}", &transactions)
                .replace("{securities}", &securities);
        }
        if self.completed > 0 {
            // Translators: e.g. "12 new transactions, 40 completed with more details".
            transactions = gettext("{transactions}, {completed}")
                .replace("{transactions}", &transactions)
                .replace("{completed}", &completed_text(self.completed));
        }
        let accounts = ngettext("{} account updated", "{} accounts updated", count(self.updated_accounts))
            .replace("{}", &self.updated_accounts.to_string());
        // Translators: e.g. "12 new transactions, 2 accounts updated".
        let mut summary = gettext("{transactions}, {accounts}")
            .replace("{transactions}", &transactions)
            .replace("{accounts}", &accounts);
        if self.new_statements > 0 {
            // Translators: a synchronization's summary, then e.g. "2 new
            // statements".
            summary = gettext("{summary}, {statements}")
                .replace("{summary}", &summary)
                .replace("{statements}", &new_statements_text(self.new_statements));
        }
        let left_out = [
            left_out_text(self.left_out_for_tan),
            movements_left_out_text(self.movements_left_out),
            names_text(&self.pending_lists_need_tan, |names| {
                // Translators: {accounts} are the names of one or more
                // accounts. Said once per account.
                gettext("Pending transactions of {accounts} may be missing: the bank asks for a TAN for them.")
                    .replace("{accounts}", names)
            }),
            names_text(&self.held_orders_failed, |names| {
                // Translators: {accounts} are the names of one or more accounts.
                gettext("Standing orders or scheduled transfers of {accounts} could not all be fetched.")
                    .replace("{accounts}", names)
            }),
            names_text(&self.held_orders_skipped, |names| {
                // Translators: {accounts} are the names of one or more accounts.
                gettext("Standing orders or scheduled transfers of {accounts} were skipped; asked again tomorrow.")
                    .replace("{accounts}", names)
            }),
            names_text(&self.tan_refused, |names| {
                // Translators: {accounts} are the names of one or more accounts.
                gettext("The TAN or approval for {accounts} was refused, so nothing more was asked for after it.")
                    .replace("{accounts}", names)
            }),
            (self.statements_left_at_bank > 0)
                .then(|| crate::statement_fetch::left_at_bank_text(self.statements_left_at_bank)),
            names_text(&self.statements_failed, |names| {
                // Translators: {accounts} are the names of one or more accounts.
                gettext("Statements of {accounts} could not be fetched; tried again tomorrow.")
                    .replace("{accounts}", names)
            }),
            names_text(&self.statements_paused, |names| {
                // Translators: {accounts} are the names of one or more accounts.
                gettext(
                    "Statements of {accounts} could not be fetched on several days, so they are no longer fetched automatically. Use “Fetch New” on the Statements page to try.",
                )
                .replace("{accounts}", names)
            }),
            names_text(&self.statements_skipped, |names| {
                // Translators: {accounts} are the names of one or more accounts.
                gettext("Statements of {accounts} were skipped; asked again tomorrow.").replace("{accounts}", names)
            }),
            names_text(&self.statements_declined, |names| {
                // Translators: {connections} are the names of one or more bank connections.
                gettext("No PIN was entered for the statements of {connections}; asked again tomorrow.")
                    .replace("{connections}", names)
            }),
        ];
        let left_out = left_out.into_iter().flatten().collect::<Vec<_>>().join(" ");
        if left_out.is_empty() {
            return summary;
        }
        // Translators: a synchronization's summary, then what it left out
        // (a sentence of its own).
        gettext("{summary}. {left_out}").replace("{summary}", &summary).replace("{left_out}", &left_out)
    }

    /// The heading of the dialog listing failures and notices.
    pub fn heading(&self) -> String {
        if self.cancelled {
            gettext("Synchronization Cancelled")
        } else if self.failures.is_empty() {
            gettext("Synchronization Complete")
        } else {
            gettext("Synchronization Incomplete")
        }
    }
}

/// What the user should know about the transactions of an account that
/// synced, one sentence each.
fn notes_text(notes: &SyncNotes) -> Vec<String> {
    let mut texts = Vec::new();
    if notes.skipped_entries > 0 {
        let count = notes.skipped_entries;
        texts.push(
            ngettext(
                "{} entry from the bank could not be read and was left out.",
                "{} entries from the bank could not be read and were left out.",
                count,
            )
            .replace("{}", &count.to_string()),
        );
    }
    if notes.incomplete {
        texts.push(gettext(
            "The bank did not send all transactions. The booked ones it sent were added; pending ones were left as they were, and the next synchronization tries again.",
        ));
    }
    if let Some(since) = notes.kept_since {
        // Translators: {} is a date.
        texts.push(
            gettext("The bank keeps transactions only since {}; older ones can't be fetched.")
                .replace("{}", &format_date(since)),
        );
    }
    if notes.depot_incomplete {
        texts.push(gettext(
            "The bank did not send all of the securities account's data. What it sent was added, and the next synchronization tries again.",
        ));
    }
    texts
}

/// Says that "Synchronize All" left out `n` securities accounts because
/// their bank asks for a TAN every time; `None` for none.
pub fn left_out_text(n: usize) -> Option<String> {
    (n > 0).then(|| {
        ngettext(
            "{n} securities account was left out: its bank asks for a TAN every time. Synchronize it on its own.",
            "{n} securities accounts were left out: their banks ask for a TAN every time. Synchronize them on their own.",
            count(n),
        )
        .replace("{n}", &n.to_string())
    })
}

/// Says that "Synchronize All" left out the movements of `n` securities
/// accounts because their bank asks for a TAN for them every time; `None`
/// for none.
fn movements_left_out_text(n: usize) -> Option<String> {
    (n > 0).then(|| {
        ngettext(
            "The movements of {n} securities account were left out: its bank asks for a TAN every time. Synchronize it on its own.",
            "The movements of {n} securities accounts were left out: their banks ask for a TAN every time. Synchronize them on their own.",
            count(n),
        )
        .replace("{n}", &n.to_string())
    })
}

/// A sentence about `names` (joined by commas); `None` for none.
fn names_text(names: &[String], sentence: impl Fn(&str) -> String) -> Option<String> {
    (!names.is_empty()).then(|| sentence(&names.join(", ")))
}

/// Counts for `ngettext`, which takes a `u32`.
pub fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn database_failure_message(error: SyncError) -> String {
    match error {
        SyncError::UnknownAccount(_) | SyncError::NotLinked { .. } => {
            gettext("The account was removed or unlinked while it was being synchronized.")
        }
        SyncError::InvalidRange => gettext("The bank's data could not be used."),
    }
}

#[cfg(test)]
mod tests {
    use kontofux_banking::BankError;
    use kontofux_core::{Currency, Date, LeftOutEntry, MatchedElsewhere, Money, SyncSummary};

    use super::*;

    fn ok(new_transactions: usize) -> AccountReport {
        AccountReport {
            account_id: 1,
            result: Ok(SyncSummary { new_transactions, ..SyncSummary::default() }),
            notes: SyncNotes::default(),
        }
    }

    fn failed(kind: BankErrorKind) -> AccountReport {
        AccountReport {
            account_id: 2,
            result: Err(AccountFailure::Bank(BankError::new(kind, "x").with_bank_message("9010 abgelehnt"))),
            notes: SyncNotes::default(),
        }
    }

    #[test]
    fn the_dialog_heading_says_cancelled_before_anything_else() {
        let notice = Failure { subject: "Depot".into(), message: "converted".into(), bank_message: None };
        let cases = [
            // (cancelled, failures, notices, heading)
            (false, 0, 1, "Synchronization Complete"),
            (false, 1, 0, "Synchronization Incomplete"),
            (true, 0, 1, "Synchronization Cancelled"),
            (true, 1, 1, "Synchronization Cancelled"),
        ];
        for (cancelled, failures, notices, heading) in cases {
            let report = SyncReport {
                cancelled,
                failures: vec![notice.clone(); failures],
                notices: vec![notice.clone(); notices],
                ..SyncReport::default()
            };
            assert_eq!(report.heading(), heading, "{cancelled} {failures} {notices}");
        }
    }

    #[test]
    fn successful_accounts_are_counted() {
        let mut report = SyncReport::default();
        report.add_account("Giro".into(), &ok(12), Counterpart::Bank);
        report.add_account("Savings".into(), &ok(0), Counterpart::Bank);
        assert_eq!((report.new_transactions, report.updated_accounts), (12, 2));
        assert!(report.failures.is_empty() && !report.stopped);
        assert_eq!(report.summary(), "12 new transactions, 2 accounts updated");
    }

    #[test]
    fn payments_executed_after_all_are_counted_for_the_warning() {
        let mut report = SyncReport::default();
        let mut account = ok(1);
        if let Ok(summary) = &mut account.result {
            summary.payments_executed_despite = 2;
        }
        report.add_account("Giro".into(), &account, Counterpart::Bank);
        report.add_account("Savings".into(), &ok(0), Counterpart::Bank);
        assert_eq!(report.payments_executed_despite, 2);
    }

    #[test]
    fn bookings_in_another_currency_are_said_to_be_left_out() {
        let mut report = SyncReport::default();
        let mut account = ok(1);
        if let Ok(summary) = &mut account.result {
            summary.other_currency = 2;
        }
        report.add_account("Giro".into(), &account, Counterpart::Bank);
        let [failure] = &report.failures[..] else { panic!("{:?}", report.failures) };
        assert_eq!(failure.subject, "Giro");
        assert!(
            failure.message.starts_with("2 transactions (booked or pending) in another currency"),
            "{}",
            failure.message
        );
        report.add_account("Savings".into(), &ok(0), Counterpart::Bank);
        assert_eq!(report.failures.len(), 1, "only where some were");
    }

    #[test]
    fn a_consent_that_ends_is_noted_and_its_page_offered_once() {
        let until = Date::new(2026, 12, 30).unwrap();
        let ending = crate::consent::ConsentNote { until, ended: false };
        let note = Some(ending);
        let link = || Some("https://service.example/renew".to_owned());

        let mut report = SyncReport::default();
        report.add_consent("Service".into(), false, note, link());
        assert_eq!(report.notices.len(), 1);
        assert_eq!(report.notices[0].message, crate::consent::note_text(ending));
        report.add_consent("Service".into(), true, note, link());
        assert_eq!(report.notices.len(), 1, "an ended one failed, saying so");
        assert_eq!(report.renew, [RenewAccess { connection: "Service".into(), link: link().unwrap() }], "once");

        let mut expired = SyncReport::default();
        expired.add_consent("Service".into(), true, None, link());
        assert!(expired.notices.is_empty());
        assert_eq!(expired.renew.len(), 1);

        let mut nothing = SyncReport::default();
        nothing.add_consent("Service".into(), false, None, link());
        nothing.add_consent("Other".into(), true, None, None);
        assert_eq!(nothing, SyncReport::default());
    }

    #[test]
    fn failed_accounts_are_listed_with_the_banks_words() {
        let mut report = SyncReport::default();
        report.add_account("Giro".into(), &failed(BankErrorKind::Rejected), Counterpart::Bank);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].subject, "Giro");
        assert_eq!(report.failures[0].bank_message.as_deref(), Some("9010 abgelehnt"));
        assert!(!report.stopped, "other accounts and connections go on");

        let removed = AccountReport {
            account_id: 3,
            result: Err(AccountFailure::Database(SyncError::UnknownAccount(3))),
            notes: SyncNotes::default(),
        };
        report.add_account("Old".into(), &removed, Counterpart::Bank);
        assert_eq!(report.failures.len(), 2);
    }

    #[test]
    fn unreadable_entries_are_reported() {
        let mut report = SyncReport::default();
        let notes = SyncNotes { skipped_entries: 2, ..SyncNotes::default() };
        report.add_account("Giro".into(), &AccountReport { notes, ..ok(1) }, Counterpart::Bank);
        assert_eq!(report.updated_accounts, 1);
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].message.starts_with("2 entries"));
    }

    #[test]
    fn an_incomplete_or_shortened_sync_is_said_so() {
        let mut report = SyncReport::default();
        let since = Date::new(2026, 3, 1).unwrap();
        let notes = SyncNotes { incomplete: true, kept_since: Some(since), ..SyncNotes::default() };
        report.add_account("Giro".into(), &AccountReport { notes, ..ok(1) }, Counterpart::Bank);
        assert_eq!(report.updated_accounts, 1, "what was read counts");
        assert_eq!(report.failures.len(), 2);
        assert!(report.failures[0].message.contains("did not send all transactions"));
        assert!(report.failures[1].message.contains(&format_date(since)));
    }

    #[test]
    fn cancelling_stops_without_counting_as_failure() {
        let mut report = SyncReport::default();
        report.add_account("Giro".into(), &ok(3), Counterpart::Bank);
        report.add_account("Savings".into(), &failed(BankErrorKind::Cancelled), Counterpart::Bank);
        assert!(report.cancelled && report.stopped && report.failures.is_empty());

        let mut report = SyncReport::default();
        report.add_connection_failure("Bank".into(), &BankFailure::Bank(BankError::cancelled()), Counterpart::Bank);
        assert!(report.cancelled && report.stopped && report.failures.is_empty());

        let mut report = SyncReport::default();
        report.add_connection_failure("Bank".into(), &BankFailure::CancelledBeforeStart, Counterpart::Bank);
        assert!(report.cancelled && report.stopped && report.failures.is_empty(), "the series was cancelled");
    }

    /// A plugin connection's refused login or blocked access names the
    /// provider, a bank's the bank.
    #[test]
    fn a_refusal_is_worded_for_who_refused() {
        let mut report = SyncReport::default();
        let refused = BankFailure::Bank(BankError::new(BankErrorKind::BadCredentials, "401"));
        report.add_connection_failure("Card".into(), &refused, Counterpart::Provider);
        report.add_account("Card".into(), &failed(BankErrorKind::AccessBlocked), Counterpart::Provider);
        report.add_connection_failure("Bank".into(), &refused, Counterpart::Bank);
        let messages: Vec<&str> = report.failures.iter().map(|failure| failure.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "The provider did not accept the login or the credentials.",
                "The provider has blocked access for this login. Only the provider can unblock it.",
                "The bank did not accept the login name or PIN.",
            ]
        );
    }

    #[test]
    fn a_failed_login_only_stops_its_connection() {
        let mut report = SyncReport::default();
        let wrong_pin = BankError::new(BankErrorKind::BadCredentials, "9942").with_bank_message("9942 PIN falsch");
        report.add_connection_failure("Bank A".into(), &BankFailure::Bank(wrong_pin), Counterpart::Bank);
        assert!(!report.stopped);
        assert_eq!(report.failures[0].bank_message.as_deref(), Some("9942 PIN falsch"));

        report.add_connection_failure(
            "Bank B".into(),
            &BankFailure::Unavailable("no helper".into()),
            Counterpart::Bank,
        );
        assert!(report.stopped, "the bank service itself can't run");
        report.add_connection_failure("Bank C".into(), &BankFailure::Busy, Counterpart::Bank);
        assert_eq!(report.failures.len(), 3);
    }

    #[test]
    fn securities_transactions_are_counted_where_there_are_any() {
        let mut report = SyncReport::default();
        let mut depot = ok(0);
        if let Ok(summary) = &mut depot.result {
            summary.new_security_entries = 3;
        }
        report.add_account("Giro".into(), &ok(2), Counterpart::Bank);
        report.add_account("Depot".into(), &depot, Counterpart::Bank);
        assert_eq!(report.summary(), "2 new transactions, 3 new securities transactions, 2 accounts updated");
        assert!(report.failures.is_empty() && report.notices.is_empty());
    }

    #[test]
    fn transactions_that_got_more_details_are_counted_where_there_are_any() {
        let mut report = SyncReport::default();
        let mut more = ok(0);
        if let Ok(summary) = &mut more.result {
            summary.completed = 40;
        }
        report.add_account("Giro".into(), &more, Counterpart::Bank);
        assert_eq!(report.summary(), "0 new transactions, 40 completed with more details, 1 account updated");
    }

    #[test]
    fn what_a_switched_account_left_out_or_marked_is_noticed_without_failing() {
        let mut report = SyncReport::default();
        let left_out = kontofux_core::SwitchLeftOut { first_day: Date::new(2026, 5, 11).unwrap(), known: 2, other: 0 };
        let entry = |day, minor, who: &str| LeftOutEntry {
            day: Date::new(2026, 5, day).unwrap(),
            amount: Money::from_minor(minor, Currency::EUR),
            counterparty: who.into(),
        };
        let entries = vec![entry(12, -700, "REWE\nBerlin"), entry(11, 5_000, "")];
        let summary = SyncSummary {
            new_transactions: 3,
            left_out_before_source: 2,
            switch_left_out: Some(left_out),
            matched_elsewhere: MatchedElsewhere { count: 2, first: entries.clone() },
            possible_duplicates: 1,
            ..SyncSummary::default()
        };
        report.add_account(
            "Giro".into(),
            &AccountReport { account_id: 1, result: Ok(summary), notes: SyncNotes::default() },
            Counterpart::Bank,
        );

        assert!(report.failures.is_empty());
        assert_eq!(report.notices.len(), 3);
        assert!(report.notices[0].message.starts_with("2 older bookings were left out"));
        let expected = "2 bookings were left out as ones the account has from another source: \
                        2026-05-12, -7,00 €, REWE Berlin; 2026-05-11, 50,00 €";
        assert_eq!(report.notices[1].message, expected);
        assert!(report.notices[2].message.starts_with("1 booking may already be in the account"));
        assert_eq!(report.notices[1].subject, "Giro");
        // Later syncs leave out silently what the first one said.
        let quiet = SyncSummary { new_transactions: 3, left_out_before_source: 4, ..SyncSummary::default() };
        let mut report = SyncReport::default();
        report.add_account(
            "Giro".into(),
            &AccountReport { account_id: 1, result: Ok(quiet), notes: SyncNotes::default() },
            Counterpart::Bank,
        );
        assert!(report.notices.is_empty());
    }

    #[test]
    fn an_account_that_became_a_securities_account_is_mentioned_without_failing() {
        let mut report = SyncReport::default();
        let mut converted = ok(0);
        if let Ok(summary) = &mut converted.result {
            summary.converted_to_depot = true;
        }
        report.add_account("Depot".into(), &converted, Counterpart::Bank);
        assert!(report.failures.is_empty());
        assert_eq!(report.notices.len(), 1);
        assert_eq!(report.notices[0].subject, "Depot");
        assert!(report.notices[0].message.contains("securities account"));
    }

    #[test]
    fn securities_movements_the_database_couldnt_use_count_as_left_out() {
        let mut report = SyncReport::default();
        let mut depot = ok(0);
        if let Ok(summary) = &mut depot.result {
            summary.skipped_security_movements = 2;
        }
        depot.notes.skipped_entries = 1;
        report.add_account("Depot".into(), &depot, Counterpart::Bank);
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].message.starts_with("3 entries"));
    }

    #[test]
    fn incomplete_securities_data_is_said_so() {
        let notes = SyncNotes { depot_incomplete: true, ..SyncNotes::default() };
        let texts = notes_text(&notes);
        assert_eq!(texts.len(), 1);
        assert!(texts[0].contains("securities account"));
    }

    #[test]
    fn securities_accounts_left_out_for_a_tan_are_named_in_the_summary() {
        let report =
            SyncReport { new_transactions: 2, updated_accounts: 1, left_out_for_tan: 1, ..SyncReport::default() };
        assert_eq!(
            report.summary(),
            "2 new transactions, 1 account updated. 1 securities account was left out: its bank asks for a TAN every time. Synchronize it on its own."
        );
        assert_eq!(left_out_text(0), None);
        assert!(left_out_text(2).is_some_and(|text| text.starts_with("2 securities accounts were left out")));
    }

    #[test]
    fn movements_left_out_for_a_tan_are_named_in_the_summary() {
        let mut report = SyncReport::default();
        let notes = SyncNotes { movements_left_out: true, ..SyncNotes::default() };
        report.add_account("Depot".into(), &AccountReport { notes, ..ok(0) }, Counterpart::Bank);
        assert!(report.failures.is_empty(), "nothing went wrong");
        let movements = "The movements of 1 securities account were left out: its bank asks for a TAN every time. Synchronize it on its own.";
        assert_eq!(report.summary(), format!("0 new transactions, 1 account updated. {movements}"));
        report.left_out_for_tan = 2;
        assert!(report.summary().ends_with(&format!("Synchronize them on their own. {movements}")));
    }

    /// Not a failure and not a notice: nothing went wrong, and the booked
    /// transactions are there.
    #[test]
    fn pending_transactions_left_out_for_a_tan_are_said_in_the_summary() {
        let mut report = SyncReport::default();
        let mut account = ok(2);
        if let Ok(summary) = &mut account.result {
            summary.pending_list_needs_tan = true;
        }
        report.add_account("Giro".into(), &account, Counterpart::Bank);
        report.add_account("Savings".into(), &ok(0), Counterpart::Bank);
        assert!(report.failures.is_empty() && report.notices.is_empty());
        let left_out = "Pending transactions of Giro may be missing: the bank asks for a TAN for them.";
        assert_eq!(report.summary(), format!("2 new transactions, 2 accounts updated. {left_out}"));
    }

    /// A bank that refuses statements would bring a dialog every day, and
    /// a skipped TAN was the user's choice: neither is a failure or a
    /// notice.
    #[test]
    fn what_goes_wrong_with_statements_is_said_in_the_summary_and_never_a_failure() {
        let mut report = SyncReport::default();
        report.add_account("Giro".into(), &ok(2), Counterpart::Bank);
        let rejected = BankError::new(BankErrorKind::Rejected, "x").with_bank_message("9010 abgelehnt");
        report.add_statements("Giro".into(), &SyncStatements::Failed(rejected.clone()), false);
        report.add_statements("Card".into(), &SyncStatements::Failed(rejected.clone()), false);
        report.add_statements("Savings".into(), &SyncStatements::NotTried, false);
        report.add_statements("Depot".into(), &SyncStatements::Skipped, false);

        assert!(report.failures.is_empty() && report.notices.is_empty() && !report.stopped && !report.cancelled);
        assert_eq!(report.heading(), "Synchronization Complete");
        assert_eq!(
            report.summary(),
            "2 new transactions, 1 account updated. Statements of Giro, Card could not be fetched; tried again tomorrow. Statements of Depot were skipped; asked again tomorrow."
        );

        let mut paused = SyncReport::default();
        paused.add_statements("Giro".into(), &SyncStatements::Failed(rejected), true);
        assert!(paused.notices.is_empty() && paused.statements_failed.is_empty());
        assert!(paused.summary().contains("Statements of Giro could not be fetched on several days"));
    }

    /// The account data are there, and the view of the list says more.
    #[test]
    fn a_failed_list_of_held_orders_is_said_in_the_summary_and_never_a_failure() {
        let mut report = SyncReport { held_orders_failed: vec!["Giro".into(), "Card".into()], ..SyncReport::default() };
        report.add_account("Giro".into(), &ok(2), Counterpart::Bank);
        assert!(report.failures.is_empty() && report.notices.is_empty() && !report.stopped);
        let failed = "Standing orders or scheduled transfers of Giro, Card could not all be fetched.";
        assert_eq!(report.summary(), format!("2 new transactions, 1 account updated. {failed}"));
    }

    /// Nothing more was asked for: the user should know why the rest is missing.
    #[test]
    fn a_refused_tan_is_said_in_the_summary() {
        let of_a_list = SyncReport { tan_refused: vec!["Giro".into()], ..SyncReport::default() };
        let mut of_statements = SyncReport::default();
        let refused = BankError::new(BankErrorKind::TanRefused, "x");
        of_statements.add_statements("Giro".into(), &SyncStatements::Failed(refused), false);
        for report in [of_a_list, of_statements] {
            assert!(report.failures.is_empty() && !report.stopped);
            let text = "The TAN or approval for Giro was refused, so nothing more was asked for after it.";
            assert!(report.summary().contains(text), "{}", report.summary());
        }
    }

    #[test]
    fn a_declined_pin_for_statements_is_said_in_the_summary() {
        let report = SyncReport { statements_declined: vec!["Bank".into()], ..SyncReport::default() };
        assert!(!report.stopped && report.notices.is_empty());
        assert!(report.summary().ends_with(". No PIN was entered for the statements of Bank; asked again tomorrow."));
    }

    #[test]
    fn cancelling_at_the_statements_cancels_the_synchronization() {
        let mut report = SyncReport::default();
        report.add_statements("Giro".into(), &SyncStatements::Failed(BankError::cancelled()), false);
        assert!(report.cancelled && report.stopped && report.notices.is_empty());
    }

    #[test]
    fn new_statements_and_those_left_at_the_bank_are_in_the_summary() {
        let report =
            SyncReport { new_transactions: 12, updated_accounts: 2, new_statements: 1, ..SyncReport::default() };
        assert_eq!(report.summary(), "12 new transactions, 2 accounts updated, 1 new statement");
        let mut report = SyncReport::default();
        let left = kontofux_banking::AccountStatements { left_at_bank: 1 };
        report.add_statements("Giro".into(), &SyncStatements::Fetched(left), false);
        assert!(report.summary().contains("updated. Your bank offers 1 statement Kontofux can't store."));
    }

    #[test]
    fn summaries_count_in_singular_and_plural() {
        let report = SyncReport { new_transactions: 1, updated_accounts: 1, ..SyncReport::default() };
        assert_eq!(report.summary(), "1 new transaction, 1 account updated");
    }

    #[test]
    fn sync_times_are_described() {
        assert_eq!(last_sync_text(None), "Not synchronized yet");
        assert!(last_sync_text(Some(Timestamp(1_780_000_000))).starts_with("Last synchronized: "));
    }
}
