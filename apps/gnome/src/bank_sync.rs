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
// account's holdings and movements), and the electronic statements due by
// the accounts' schedules, from the banks and stores them (see
// `App::synchronize_connection`). One bank-helper run per connection, one
// after the other, in one progress dialog that names the bank, how many are
// left and the current step ("Fetching statements for Giro"), with PIN/TAN
// prompts and Cancel (see `bank_service`); a TAN for statements may be
// skipped. Every connection's results are stored
// and saved as soon as they arrive, account by account, so one failing
// account or connection doesn't cost the others. Afterwards a toast
// summarizes what happened, or — if something failed — a dialog lists the
// failures with the banks' own messages (plain text). The report and its
// texts are `kontofux_app::bank_sync`.

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking_app::sync::{self, SyncOptions, SyncScope};
use kontofux_core::Date;

use crate::application::KontofuxApplication;
use crate::bank_setup::bank_message_label;
use crate::plain_text;
use crate::KontofuxWindow;
use kontofux_app::accounts::AccountFilter;
use kontofux_app::bank_service::ProgressScope;
use kontofux_app::bank_sync::{left_out_text, Failure, SyncReport};
use kontofux_app::dates::today;

/// The response of the summary that shows the new statements.
const SHOW_STATEMENTS: &str = "show-statements";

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
    let _unlocked = app.core().hold_unlocked();
    let progress = ProgressScope::dialog(app.bank_service());
    let capabilities = match app.bank_service().capabilities().await {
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
    let total = u32::try_from(plans.len()).unwrap_or(u32::MAX);
    for (number, plan) in (1..).zip(plans) {
        progress.set_step(&app.core().connection_name(plan.connection_id), number, total);
        let cancelled = || progress.is_cancelled();
        app.core().synchronize_connection(app.bank_service(), &plan, options.today, cancelled, &mut report).await;
        if progress.is_cancelled() {
            // Also when the dialog's Cancel came between two banks.
            report.note_cancelled();
        }
        if report.stopped {
            break;
        }
    }
    drop(progress);
    present(&report, window);
    crate::payment_orders_view::warn_executed_despite(window, report.payments_executed_despite);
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

/// Tells the user what `report` says: a toast, or a dialog listing its
/// failures and notices. Both offer to show new statements.
fn present(report: &SyncReport, window: &KontofuxWindow) {
    if report.failures.is_empty() && report.notices.is_empty() {
        let text = if report.cancelled {
            // Translators: {} is a summary like "3 new transactions, 1 account updated".
            gettext("Synchronization cancelled: {}").replace("{}", &report.summary())
        } else {
            report.summary()
        };
        let toast = plain_text::toast(&text);
        if report.new_statements > 0 {
            toast.set_button_label(Some(&gettext("_Show")));
            let weak = window.downgrade();
            toast.connect_button_clicked(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.show_statements(AccountFilter::All);
                }
            });
        }
        window.add_toast(toast);
        return;
    }
    let dialog = adw::AlertDialog::new(Some(&report.heading()), Some(&report.summary()));
    dialog.set_body_use_markup(false);
    let listed: Vec<Failure> = report.failures.iter().chain(&report.notices).cloned().collect();
    dialog.set_extra_child(Some(&failure_list(&listed)));
    dialog.add_response("close", &gettext("_Close"));
    if report.new_statements > 0 {
        dialog.add_response(SHOW_STATEMENTS, &gettext("_Show Statements"));
        let weak = window.downgrade();
        dialog.connect_response(Some(SHOW_STATEMENTS), move |_, _| {
            if let Some(window) = weak.upgrade() {
                window.show_statements(AccountFilter::All);
            }
        });
    }
    // The pages where the user renews an ended or ending consent: each
    // opens only when clicked, in the browser.
    let several = report.renew.len() > 1;
    for (index, renew) in report.renew.iter().enumerate() {
        let response = format!("renew-{index}");
        let label = kontofux_app::consent::renew_label(several.then_some(renew.connection.as_str()));
        dialog.add_response(&response, &label);
        let (weak, link) = (window.downgrade(), renew.link.clone());
        dialog.connect_response(Some(&response), move |_, _| {
            open_page(weak.upgrade().map(Cast::upcast), &link);
        });
    }
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(window));
}

/// Opens `link` (an approved plugin's declared page) in the browser.
pub(crate) fn open_page(window: Option<gtk::Window>, link: &str) {
    let link = link.to_owned();
    glib::spawn_future_local(async move {
        if let Err(e) = gtk::UriLauncher::new(&link).launch_future(window.as_ref()).await {
            log::warn!("Could not open the page to renew the access: {e}");
        }
    });
}
