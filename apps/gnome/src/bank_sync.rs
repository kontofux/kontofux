/* bank_sync.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Synchronize": fetches balances and transactions (a securities
// account's holdings and movements) from the banks and stores them (see `kontofux_banking_app::sync` and
// `Database::apply_sync_batch`). One bank-helper run per connection, one
// after the other, in one progress dialog that names the bank and how many
// are left, with PIN/TAN prompts and Cancel (see `bank_service`). Every connection's results are stored
// and saved as soon as they arrive, account by account, so one failing
// account or connection doesn't cost the others. Afterwards a toast
// summarizes what happened, or — if something failed — a dialog lists the
// failures with the banks' own messages (plain text).

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use kontofux_banking::{BankErrorKind, Response};
use kontofux_banking_app::sync::{self, AccountFailure, AccountReport, SyncNotes, SyncOptions, SyncScope};
use kontofux_core::{Date, SyncError, Timestamp};

use crate::application::KontofuxApplication;
use crate::bank_service::{self, BankFailure};
use crate::bank_setup::bank_message_label;
use crate::import_dialog::completed_text;
use crate::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::dates::{format_date, format_timestamp, today};

/// Synchronizes the accounts in `scope`, fetching transactions from
/// `history_from` on at least (if given; the bank may then ask for a TAN).
/// Reports the result on `window`.
pub(crate) async fn synchronize(window: &KontofuxWindow, scope: SyncScope, history_from: Option<Date>) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    let has_links = app.session().as_ref().is_some_and(|session| !session.database.account_links.is_empty());
    if !has_links {
        window.show_toast(&gettext("There are no bank accounts to synchronize."));
        return;
    }
    let Some(_running) = app.bank_service().begin_sync() else {
        window.show_toast(&gettext("A synchronization is already running."));
        return;
    };
    // The results of every connection are stored before the database may
    // lock.
    let _unlocked = app.hold_unlocked();
    let progress = bank_service::ProgressScope::dialog(&app);
    let capabilities = match bank_service::capabilities(&app).await {
        Ok(capabilities) => capabilities,
        Err(failure) => {
            crate::bank_setup::show_failure(window, &gettext("Could Not Synchronize"), &failure);
            return;
        }
    };
    let options = SyncOptions { today: today(), history_from };
    let planned = app.with_database(|database| {
        (sync::plan(database, scope, options, capabilities.operations), sync::left_out_for_tan(database, scope).len())
    });
    let Some((plans, left_out)) = planned else {
        return;
    };
    if plans.is_empty() {
        window.show_toast(
            &left_out_text(left_out).unwrap_or_else(|| gettext("There are no bank accounts to synchronize.")),
        );
        return;
    }

    let mut report = SyncReport { left_out_for_tan: left_out, ..SyncReport::default() };
    let total = plans.len();
    for (index, plan) in plans.into_iter().enumerate() {
        let connection_name = connection_name(&app, plan.connection_id);
        progress.set_step(&connection_name, index + 1, total);
        let response = bank_service::run(&app, plan.request()).await;
        let fetched_at = Timestamp::now();
        let outcomes = match response {
            Ok(Response::AccountData(results)) => {
                sync::batches(&plan, results, fetched_at, today()).map_err(BankFailure::Bank)
            }
            Ok(_) => Err(BankFailure::Interrupted("unexpected response to a fetch request".into())),
            Err(failure) => Err(failure),
        };
        match outcomes {
            Ok(outcomes) => {
                let reports =
                    app.mutate(Change::Ledger, |database| sync::apply(database, outcomes)).unwrap_or_default();
                for account in &reports {
                    let name = account_name(&app, account.account_id);
                    report.add_account(name, account);
                }
            }
            Err(failure) => report.add_connection_failure(connection_name, &failure),
        }
        if progress.is_cancelled() {
            // Also when the dialog's Cancel came between two banks.
            report.note_cancelled();
        }
        if report.stopped {
            break;
        }
    }
    drop(progress);
    report.present(window);
    crate::payment_orders_view::warn_executed_despite(window, report.payments_executed_despite);
}

/// "Last synchronized: …" or "Not synchronized yet".
pub(crate) fn last_sync_text(last_sync: Option<Timestamp>) -> String {
    match last_sync {
        // Translators: {} is a date and time.
        Some(timestamp) => gettext("Last synchronized: {}").replace("{}", &format_timestamp(timestamp)),
        None => gettext("Not synchronized yet"),
    }
}

/// The name of bank connection `id`, empty if it is gone.
pub(crate) fn connection_name(app: &KontofuxApplication, id: u64) -> String {
    let session = app.session();
    session
        .as_ref()
        .and_then(|session| session.database.bank_connection(id).map(|connection| connection.name.clone()))
        .unwrap_or_default()
}

fn account_name(app: &KontofuxApplication, id: u64) -> String {
    let session = app.session();
    session
        .as_ref()
        .and_then(|session| session.database.account(id).map(|account| account.name.clone()))
        .unwrap_or_default()
}

/// Something that went wrong, for the list of failures.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure {
    /// The account or connection concerned.
    subject: String,
    message: String,
    /// What the bank said (untrusted, plain text).
    bank_message: Option<String>,
}

/// What a whole synchronization did.
#[derive(Debug, Default, PartialEq, Eq)]
struct SyncReport {
    new_transactions: usize,
    /// Stored transactions that learned something the bank says about them.
    completed: usize,
    /// New movements of securities accounts.
    new_security_entries: usize,
    updated_accounts: usize,
    /// Payment orders recorded as not executed whose booking arrived.
    payments_executed_despite: usize,
    failures: Vec<Failure>,
    /// What the user should know although nothing failed.
    notices: Vec<Failure>,
    /// Securities accounts "Synchronize All" left out because their bank
    /// asks for a TAN every time.
    left_out_for_tan: usize,
    /// Securities accounts it synchronized without their movements, for
    /// which their bank asks for a TAN every time.
    movements_left_out: usize,
    cancelled: bool,
    /// No further connection should be synchronized (cancelled, or the bank
    /// service can't run).
    stopped: bool,
}

impl SyncReport {
    fn add_account(&mut self, name: String, account: &AccountReport) {
        match &account.result {
            Ok(summary) => {
                self.new_transactions += summary.new_transactions;
                self.new_security_entries += summary.new_security_entries;
                self.completed += summary.completed + summary.completed_security_entries;
                self.movements_left_out += usize::from(account.notes.movements_left_out);
                self.updated_accounts += 1;
                self.payments_executed_despite += summary.payments_executed_despite;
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
                    message: failure.user_message(),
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
        }
    }

    /// The user cancelled the synchronization.
    fn note_cancelled(&mut self) {
        self.cancelled = true;
        self.stopped = true;
    }

    fn add_connection_failure(&mut self, name: String, failure: &BankFailure) {
        if failure.is_cancelled() {
            self.cancelled = true;
        } else {
            self.failures.push(Failure {
                subject: name,
                message: failure.user_message(),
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
    fn summary(&self) -> String {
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
        let summary = gettext("{transactions}, {accounts}")
            .replace("{transactions}", &transactions)
            .replace("{accounts}", &accounts);
        let left_out = [left_out_text(self.left_out_for_tan), movements_left_out_text(self.movements_left_out)];
        let left_out = left_out.into_iter().flatten().collect::<Vec<_>>().join(" ");
        if left_out.is_empty() {
            return summary;
        }
        // Translators: a synchronization's summary, then which securities
        // accounts it left out (a sentence of its own).
        gettext("{summary}. {left_out}").replace("{summary}", &summary).replace("{left_out}", &left_out)
    }

    /// The heading of the dialog listing failures and notices.
    fn heading(&self) -> String {
        if self.cancelled {
            gettext("Synchronization Cancelled")
        } else if self.failures.is_empty() {
            gettext("Synchronization Complete")
        } else {
            gettext("Synchronization Incomplete")
        }
    }

    fn present(&self, window: &KontofuxWindow) {
        if self.failures.is_empty() && self.notices.is_empty() {
            let text = if self.cancelled {
                // Translators: {} is a summary like "3 new transactions, 1 account updated".
                gettext("Synchronization cancelled: {}").replace("{}", &self.summary())
            } else {
                self.summary()
            };
            window.show_toast(&text);
            return;
        }
        let dialog = adw::AlertDialog::new(Some(&self.heading()), Some(&self.summary()));
        dialog.set_body_use_markup(false);
        let listed: Vec<Failure> = self.failures.iter().chain(&self.notices).cloned().collect();
        dialog.set_extra_child(Some(&failure_list(&listed)));
        dialog.add_response("close", &gettext("_Close"));
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("close");
        dialog.present(Some(window));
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
fn left_out_text(n: usize) -> Option<String> {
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

/// Counts for `ngettext`, which takes a `u32`.
fn count(n: usize) -> u32 {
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

/// The failures as plain, selectable text, scrollable if long.
fn failure_list(failures: &[Failure]) -> gtk::Widget {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for failure in failures {
        let entry = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let subject = gtk::Label::new(Some(&failure.subject));
        subject.set_use_markup(false);
        subject.set_xalign(0.0);
        subject.set_wrap(true);
        subject.add_css_class("heading");
        let message = gtk::Label::new(Some(&failure.message));
        message.set_use_markup(false);
        message.set_xalign(0.0);
        message.set_wrap(true);
        entry.append(&subject);
        entry.append(&message);
        if let Some(bank_message) = &failure.bank_message {
            entry.append(&bank_message_label(bank_message));
        }
        list.append(&entry);
    }
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
    scrolled.set_propagate_natural_height(true);
    scrolled.set_max_content_height(320);
    scrolled.set_child(Some(&list));
    scrolled.upcast()
}

#[cfg(test)]
mod tests {
    use kontofux_banking::BankError;
    use kontofux_core::SyncSummary;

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
        report.add_account("Giro".into(), &ok(12));
        report.add_account("Savings".into(), &ok(0));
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
        report.add_account("Giro".into(), &account);
        report.add_account("Savings".into(), &ok(0));
        assert_eq!(report.payments_executed_despite, 2);
    }

    #[test]
    fn failed_accounts_are_listed_with_the_banks_words() {
        let mut report = SyncReport::default();
        report.add_account("Giro".into(), &failed(BankErrorKind::Rejected));
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].subject, "Giro");
        assert_eq!(report.failures[0].bank_message.as_deref(), Some("9010 abgelehnt"));
        assert!(!report.stopped, "other accounts and connections go on");

        let removed = AccountReport {
            account_id: 3,
            result: Err(AccountFailure::Database(SyncError::UnknownAccount(3))),
            notes: SyncNotes::default(),
        };
        report.add_account("Old".into(), &removed);
        assert_eq!(report.failures.len(), 2);
    }

    #[test]
    fn unreadable_entries_are_reported() {
        let mut report = SyncReport::default();
        let notes = SyncNotes { skipped_entries: 2, ..SyncNotes::default() };
        report.add_account("Giro".into(), &AccountReport { notes, ..ok(1) });
        assert_eq!(report.updated_accounts, 1);
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].message.starts_with("2 entries"));
    }

    #[test]
    fn an_incomplete_or_shortened_sync_is_said_so() {
        let mut report = SyncReport::default();
        let since = Date::new(2026, 3, 1).unwrap();
        let notes = SyncNotes { incomplete: true, kept_since: Some(since), ..SyncNotes::default() };
        report.add_account("Giro".into(), &AccountReport { notes, ..ok(1) });
        assert_eq!(report.updated_accounts, 1, "what was read counts");
        assert_eq!(report.failures.len(), 2);
        assert!(report.failures[0].message.contains("did not send all transactions"));
        assert!(report.failures[1].message.contains(&format_date(since)));
    }

    #[test]
    fn cancelling_stops_without_counting_as_failure() {
        let mut report = SyncReport::default();
        report.add_account("Giro".into(), &ok(3));
        report.add_account("Savings".into(), &failed(BankErrorKind::Cancelled));
        assert!(report.cancelled && report.stopped && report.failures.is_empty());

        let mut report = SyncReport::default();
        report.add_connection_failure("Bank".into(), &BankFailure::Bank(BankError::cancelled()));
        assert!(report.cancelled && report.stopped && report.failures.is_empty());

        let mut report = SyncReport::default();
        report.add_connection_failure("Bank".into(), &BankFailure::CancelledBeforeStart);
        assert!(report.cancelled && report.stopped && report.failures.is_empty(), "the series was cancelled");
    }

    #[test]
    fn a_failed_login_only_stops_its_connection() {
        let mut report = SyncReport::default();
        let wrong_pin = BankError::new(BankErrorKind::BadCredentials, "9942").with_bank_message("9942 PIN falsch");
        report.add_connection_failure("Bank A".into(), &BankFailure::Bank(wrong_pin));
        assert!(!report.stopped);
        assert_eq!(report.failures[0].bank_message.as_deref(), Some("9942 PIN falsch"));

        report.add_connection_failure("Bank B".into(), &BankFailure::Unavailable("no helper".into()));
        assert!(report.stopped, "the bank service itself can't run");
        report.add_connection_failure("Bank C".into(), &BankFailure::Busy);
        assert_eq!(report.failures.len(), 3);
    }

    #[test]
    fn securities_transactions_are_counted_where_there_are_any() {
        let mut report = SyncReport::default();
        let mut depot = ok(0);
        if let Ok(summary) = &mut depot.result {
            summary.new_security_entries = 3;
        }
        report.add_account("Giro".into(), &ok(2));
        report.add_account("Depot".into(), &depot);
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
        report.add_account("Giro".into(), &more);
        assert_eq!(report.summary(), "0 new transactions, 40 completed with more details, 1 account updated");
    }

    #[test]
    fn an_account_that_became_a_securities_account_is_mentioned_without_failing() {
        let mut report = SyncReport::default();
        let mut converted = ok(0);
        if let Ok(summary) = &mut converted.result {
            summary.converted_to_depot = true;
        }
        report.add_account("Depot".into(), &converted);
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
        report.add_account("Depot".into(), &depot);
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
        report.add_account("Depot".into(), &AccountReport { notes, ..ok(0) });
        assert!(report.failures.is_empty(), "nothing went wrong");
        let movements = "The movements of 1 securities account were left out: its bank asks for a TAN every time. Synchronize it on its own.";
        assert_eq!(report.summary(), format!("0 new transactions, 1 account updated. {movements}"));
        report.left_out_for_tan = 2;
        assert!(report.summary().ends_with(&format!("Synchronize them on their own. {movements}")));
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
