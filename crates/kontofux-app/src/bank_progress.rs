/* bank_progress.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the progress of a running bank operation says, and when it is shown
// (the GNOME app's `bank_progress` shows it in a dialog). What the backend
// itself reports comes as typed events, worded here in the user's
// language; the bank's own text is kept as it is. A fetch reports each
// account's turn by its index in the request, which the app names from its
// own data (`StepNames`): "Fetching statements for Giro".
//
// The progress never covers what the user has to deal with: a question of
// the operation (PIN, TAN, approval, payee warning), a notice between the
// operations of a series, or the question whether to cancel. The one
// decision when it is presented is `ProgressGate`'s: never while such a
// dialog is open or about to open, whatever timer or event makes the
// progress due.

use std::collections::HashSet;

use kontofux_banking::protocol::PromptId;
use kontofux_banking::{Event, LeftOut, OrderRequest, PaymentKind, Progress, Prompt, Request, Severity};

use crate::i18n::{gettext, ngettext};

/// The log line an event adds, if any: the bank's own text as it is, the
/// backend's reports worded in the user's language.
pub fn log_line(event: &Event) -> Option<(Severity, String)> {
    match event {
        Event::Log { severity, text } => Some((*severity, text.clone())),
        Event::LeftOut(left_out) => Some((Severity::Warning, left_out_text(*left_out))),
        Event::AnswerNotDelivered => {
            Some((Severity::Warning, gettext("Your last answer did not reach the bank. Please answer again.")))
        }
        Event::PinChecked { .. } | Event::BankMessage { .. } | Event::Progress(_) | Event::ConsentExpires { .. } => {
            None
        }
    }
}

/// What the steps of a fetch are called ([`Event::Progress`]), by the
/// indexes of the request the app built: worded from the app's own data,
/// never from what the helper says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepNames {
    /// By the index of the request's accounts to fetch data for.
    pub account_data: Vec<String>,
    /// By the index of the request's accounts to fetch held orders for.
    pub standing_orders: Vec<String>,
    pub scheduled_transfers: Vec<String>,
    /// By the index of the request's accounts to fetch statements for.
    pub statements: Vec<String>,
    /// While logging in, if the login is for something to name (it is for
    /// everything that follows), or comes before an order.
    pub logging_in: Option<String>,
    /// Reading the list an order is compared with before it is sent, and
    /// sending the order then.
    pub comparing: Option<String>,
    pub sending: Option<String>,
}

/// What an operation that sends an order does before the order's turn: a TAN or
/// approval the bank wants then is not the order's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeOrder {
    /// Logging in.
    Login,
    /// Reading the trusted payees, which the order is compared with.
    TrustedPayees,
    /// Reading the exemption orders, for the same.
    ExemptionOrders,
}

impl BeforeOrder {
    /// What comes before the order while `step` runs; `None` for the order
    /// itself.
    pub fn during(step: Progress) -> Option<Self> {
        match step {
            Progress::LoggingIn => Some(Self::Login),
            Progress::TrustedPayees => Some(Self::TrustedPayees),
            Progress::ExemptionOrders => Some(Self::ExemptionOrders),
            _ => None,
        }
    }

    /// What `prompt`, asked at `step`, is for instead of the order; `None` if it
    /// is about the order, as the payee check always is.
    pub fn asked_by(prompt: &Prompt, step: Option<Progress>) -> Option<Self> {
        if matches!(prompt, Prompt::PayeeVerification(_)) {
            return None;
        }
        step.and_then(Self::during)
    }
}

/// The step an operation that sends an order is at, after `last`, when the
/// helper reports `reported`. The helper is believed only in this order: the
/// login, the list the order is `compared` with, if it is
/// ([`OrderRequest::compared_list`]), the order. Anything else counts as the
/// order itself, and nothing comes after that, so that a question about the
/// order is always shown with it.
pub fn order_step(last: Option<Progress>, reported: Progress, compared: Option<Progress>) -> Progress {
    match (last, reported) {
        (None, Progress::LoggingIn) => reported,
        (None | Some(Progress::LoggingIn), _) if compared == Some(reported) => reported,
        _ => Progress::Order,
    }
}

impl StepNames {
    /// The steps of sending `order`.
    pub fn of_order(order: &OrderRequest) -> Self {
        let instant = matches!(order, OrderRequest::Transfer(payment) if payment.kind == PaymentKind::Instant);
        let sending = if instant { gettext("Sending Instant Transfer…") } else { gettext("Sending your order") };
        let comparing = order.compared_list().and_then(BeforeOrder::during).and_then(|before| match before {
            BeforeOrder::Login => None,
            BeforeOrder::TrustedPayees => Some(gettext("Reading the list of trusted recipients")),
            BeforeOrder::ExemptionOrders => Some(gettext("Reading the list of exemption orders")),
        });
        Self {
            logging_in: Some(gettext("Logging in to your bank")),
            comparing,
            sending: Some(sending),
            ..Self::default()
        }
    }

    /// What `step` is called; `None` for an account the request doesn't
    /// have.
    pub fn of(&self, step: Progress) -> Option<&str> {
        let (names, account) = match step {
            Progress::LoggingIn => return self.logging_in.as_deref(),
            Progress::TrustedPayees | Progress::ExemptionOrders => return self.comparing.as_deref(),
            Progress::Order => return self.sending.as_deref(),
            Progress::AccountData { account } => (&self.account_data, account),
            Progress::StandingOrders { account } => (&self.standing_orders, account),
            Progress::ScheduledTransfers { account } => (&self.scheduled_transfers, account),
            Progress::Statements { account } => (&self.statements, account),
        };
        names.get(usize::try_from(account).ok()?).map(String::as_str)
    }
}

/// The step of fetching an account's balance and transactions, e.g.
/// "Fetching transactions for Giro".
pub fn transactions_step(account: &str) -> String {
    // Translators: {account} is the name of an account.
    gettext("Fetching transactions for {account}").replace("{account}", account)
}

/// The step of fetching a securities account's holdings and movements.
pub fn securities_step(account: &str) -> String {
    // Translators: {account} is the name of a securities account.
    gettext("Fetching securities for {account}").replace("{account}", account)
}

/// The step of fetching the list of the standing orders the bank holds for an
/// account.
pub fn standing_orders_step(account: &str) -> String {
    // Translators: {account} is the name of an account.
    gettext("Fetching standing orders for {account}").replace("{account}", account)
}

/// The step of fetching the list of the transfers on a later date the bank
/// holds for an account.
pub fn scheduled_transfers_step(account: &str) -> String {
    // Translators: {account} is the name of an account.
    gettext("Fetching scheduled transfers for {account}").replace("{account}", account)
}

/// The step of fetching an account's electronic statements.
pub fn statements_step(account: &str) -> String {
    // Translators: {account} is the name of an account.
    gettext("Fetching statements for {account}").replace("{account}", account)
}

/// The step of logging in to fetch only statements, those of every due
/// account of the bank connection.
pub fn bank_statements_step(connection: &str) -> String {
    // Translators: {bank} is the name of a bank connection.
    gettext("Fetching statements from {bank}").replace("{bank}", connection)
}

/// What the backend left out of a list of the bank's, as a sentence.
pub fn left_out_text(left_out: LeftOut) -> String {
    match left_out {
        LeftOut::Accounts => gettext("Your bank listed accounts Kontofux can't use. They are left out."),
        LeftOut::OrdersBeyondLimit { count } => ngettext(
            "Your bank lists more orders than Kontofux shows: {n} is left out.",
            "Your bank lists more orders than Kontofux shows: {n} are left out.",
            count,
        )
        .replace("{n}", &count.to_string()),
        LeftOut::UnreadableOrders { count } => ngettext(
            "Your bank lists {n} order Kontofux can't read. It is left out.",
            "Your bank lists {n} orders Kontofux can't read. They are left out.",
            count,
        )
        .replace("{n}", &count.to_string()),
        LeftOut::OrdersCutShort => gettext("Your bank's list was cut short: it may hold more orders than shown."),
    }
}

/// What the dialog says while nothing more specific is known.
pub fn default_status() -> String {
    gettext("Communicating with your bank…")
}

/// What the dialog says while `request` sends an instant transfer, and below
/// it why that takes longer than for others: once the bank accepted it, the
/// backend asks for its status for up to half a minute. `None` for any other
/// request.
pub fn instant_transfer_status(request: &Request) -> Option<(String, String)> {
    let Request::SubmitOrder { order: OrderRequest::Transfer(payment), .. } = request else { return None };
    (payment.kind == PaymentKind::Instant).then(|| {
        (
            gettext("Sending Instant Transfer…"),
            gettext("This can take half a minute: Kontofux waits for your bank to confirm that the money arrived."),
        )
    })
}

/// "{name} ({n} of {total})": which of a series of operations runs, for
/// the dialog of a `ProgressScope` (the GNOME app's `bank_service`).
pub fn step_subtitle(name: &str, number: u32, total: u32) -> String {
    let name = name.trim();
    if total <= 1 {
        return name.to_owned();
    }
    // Translators: e.g. "2 of 3": the second of three banks being contacted.
    let count = gettext("{n} of {total}").replace("{n}", &number.to_string()).replace("{total}", &total.to_string());
    if name.is_empty() {
        count
    } else {
        format!("{name} ({count})")
    }
}

/// What to warn about before an operation is cancelled from the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelWarning {
    /// Cancel right away.
    None,
    /// The operation sends an order the bank may already have received:
    /// cancelling leaves its outcome unknown, so the user confirms first.
    OrderOutcome,
}

/// Something the user has to deal with while an operation, or a series of
/// them, runs; the progress dialog must not cover it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserTurn {
    /// A question of the running operation, from the moment it arrives
    /// (before its dialog is shown) until it is answered or closed.
    Prompt(PromptId),
    /// Another dialog of the app, open until closed: a notice between the
    /// operations of a series, or the window's question whether to cancel.
    Dialog(u64),
}

/// What the progress display does after a change of its [`ProgressGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum GateStep {
    /// Nothing changes.
    Keep,
    /// Present the dialog now.
    Present,
    /// Close the dialog for good.
    Close,
}

/// When the progress dialog is presented: the one decision, so that no
/// timer, event or answer can put it on top of what the user has to deal
/// with.
///
/// The progress is due once the operation has taken noticeable time or
/// reported something; the dialog is presented once it is due and nothing
/// is the user's turn. Once presented it stays until the end: what the user
/// is asked afterwards opens on top of it. Between the operations of a
/// series nothing is presented until the next one begins, and after the end
/// nothing is presented any more.
#[derive(Debug, Default)]
pub struct ProgressGate {
    due: bool,
    turns: HashSet<UserTurn>,
    presented: bool,
    /// An operation of a series ended and the next one hasn't begun: a
    /// question of the ended one closing late must not present the
    /// progress of an operation that no longer runs.
    between_runs: bool,
    ended: bool,
}

impl ProgressGate {
    /// The progress is due: the operation has taken noticeable time or
    /// reported something.
    pub fn make_due(&mut self) -> GateStep {
        self.due = true;
        self.settle()
    }

    /// `turn` is the user's: nothing is presented until it ends.
    pub fn begin_turn(&mut self, turn: UserTurn) {
        if !self.ended {
            self.turns.insert(turn);
        }
    }

    /// `turn` is over (ending it again changes nothing).
    pub fn end_turn(&mut self, turn: UserTurn) -> GateStep {
        self.turns.remove(&turn);
        self.settle()
    }

    /// The running operation is over: its questions are moot. Presents
    /// nothing until the series' next operation begins with
    /// [`ProgressGate::begin_run`]: the series may be over as well.
    pub fn end_operation(&mut self) {
        self.turns.retain(|turn| !matches!(turn, UserTurn::Prompt(_)));
        self.between_runs = true;
    }

    /// Another operation of a series begins: the progress shows if it was
    /// due already.
    pub fn begin_run(&mut self) -> GateStep {
        self.between_runs = false;
        self.settle()
    }

    /// The operation, or the series, is over: the dialog closes if it was
    /// presented, and nothing is presented any more.
    pub fn end(&mut self) -> GateStep {
        self.ended = true;
        self.turns.clear();
        if std::mem::take(&mut self.presented) {
            GateStep::Close
        } else {
            GateStep::Keep
        }
    }

    fn settle(&mut self) -> GateStep {
        if self.ended || self.between_runs || self.presented || !self.due || !self.turns.is_empty() {
            return GateStep::Keep;
        }
        self.presented = true;
        GateStep::Present
    }
}

#[cfg(test)]
mod tests {
    use kontofux_banking::{DecoupledPrompt, PayeeCheck, PayeeVerificationPrompt};
    use kontofux_core::{TrustedPayeeDetails, TrustedPayeeOrder};

    use super::*;

    #[test]
    fn the_backends_reports_are_worded_here_the_banks_text_kept() {
        let bank = Event::Log { severity: Severity::Info, text: "Kontoauszug bereit".into() };
        assert_eq!(log_line(&bank), Some((Severity::Info, "Kontoauszug bereit".into())));
        let (severity, text) = log_line(&Event::LeftOut(LeftOut::UnreadableOrders { count: 2 })).unwrap();
        assert_eq!(severity, Severity::Warning);
        assert!(text.contains('2'), "{text}");
        for left_out in [LeftOut::Accounts, LeftOut::OrdersBeyondLimit { count: 1 }, LeftOut::OrdersCutShort] {
            assert!(log_line(&Event::LeftOut(left_out)).is_some_and(|(_, text)| !text.is_empty()));
        }
        assert!(log_line(&Event::AnswerNotDelivered).is_some());
        assert_eq!(log_line(&Event::PinChecked { login: "1".into(), accepted: true }), None);
        let message = Event::BankMessage { subject: "s".into(), text: "t".into() };
        assert_eq!(log_line(&message), None, "shown after the operation");
    }

    #[test]
    fn a_fetch_s_steps_are_named_by_the_app_s_own_accounts() {
        let names = StepNames {
            account_data: vec![transactions_step("Giro"), securities_step("Depot")],
            standing_orders: vec![standing_orders_step("Giro")],
            scheduled_transfers: vec![scheduled_transfers_step("Giro")],
            statements: vec![statements_step("Giro")],
            ..StepNames::default()
        };
        assert_eq!(names.of(Progress::AccountData { account: 0 }), Some("Fetching transactions for Giro"));
        assert_eq!(names.of(Progress::AccountData { account: 1 }), Some("Fetching securities for Depot"));
        assert_eq!(names.of(Progress::StandingOrders { account: 0 }), Some("Fetching standing orders for Giro"));
        assert_eq!(
            names.of(Progress::ScheduledTransfers { account: 0 }),
            Some("Fetching scheduled transfers for Giro")
        );
        assert_eq!(names.of(Progress::Statements { account: 0 }), Some("Fetching statements for Giro"));
        assert_eq!(names.of(Progress::Statements { account: 1 }), None, "not in the request");
        assert_eq!(names.of(Progress::AccountData { account: u32::MAX }), None);
        assert_eq!(names.of(Progress::LoggingIn), None, "a login on its own is not named");
        let alone = StepNames { logging_in: Some(bank_statements_step("Sparkasse")), ..names };
        assert_eq!(alone.of(Progress::LoggingIn), Some("Fetching statements from Sparkasse"));
        assert_eq!(log_line(&Event::Progress(Progress::Statements { account: 0 })), None, "no log line");
    }

    /// The step before an order names what is read, so that a TAN asked for then
    /// isn't taken for the order's.
    #[test]
    fn an_order_compared_with_a_list_first_names_both_steps() {
        let of = |order| StepNames::of_order(&OrderRequest::TrustedPayee { order_ref: 1, order });
        let [entry, _] = kontofux_core::offline_demo::trusted_payees();
        let details = TrustedPayeeDetails {
            entry_name: "Miete".into(),
            name: "Max Vermieter".into(),
            iban: "DE89370400440532013000".into(),
            bic: None,
        };
        let add = of(TrustedPayeeOrder::Add(details));
        assert_eq!(add.of(Progress::TrustedPayees), None, "no list is read");
        assert_eq!(add.of(Progress::Order), Some("Sending your order"));
        let names = of(TrustedPayeeOrder::Remove(entry));
        assert_eq!(names.of(Progress::TrustedPayees), Some("Reading the list of trusted recipients"));
        assert_eq!(names.of(Progress::Order), Some("Sending your order"));
        assert_eq!(names.of(Progress::LoggingIn), Some("Logging in to your bank"));
        let held = kontofux_core::offline_demo::exemption_orders(kontofux_core::Date::new(2027, 1, 2).unwrap());
        let order = kontofux_core::ExemptionChange::Delete { held: held[0].held().unwrap(), partner_consent: false };
        let names = StepNames::of_order(&OrderRequest::Exemption { order_ref: 1, order, listed_times: 2 });
        assert_eq!(names.of(Progress::ExemptionOrders), Some("Reading the list of exemption orders"));
    }

    /// Whatever the helper reports, the order's turn is never taken back, and a
    /// list is believed only where the app knows that it is read.
    #[test]
    fn the_steps_before_an_order_are_believed_only_in_their_order() {
        use Progress::{AccountData, ExemptionOrders, LoggingIn, Order, TrustedPayees};
        let steps = |reported: &[Progress], compared| {
            let mut last = None;
            let mut before = |&step| {
                let now = order_step(last, step, compared);
                last = Some(now);
                BeforeOrder::during(now)
            };
            reported.iter().map(&mut before).collect::<Vec<_>>()
        };
        let (login, list) = (Some(BeforeOrder::Login), Some(BeforeOrder::TrustedPayees));
        let (trusted, exemptions) = (Some(TrustedPayees), Some(ExemptionOrders));
        for (reported, compared, before) in [
            (&[LoggingIn, TrustedPayees, Order][..], trusted, &[login, list, None][..]),
            (&[LoggingIn, Order], None, &[login, None]),
            (&[TrustedPayees, Order], trusted, &[list, None]),
            (&[LoggingIn, TrustedPayees], None, &[login, None]),
            (&[LoggingIn, LoggingIn], None, &[login, None]),
            (&[Order, LoggingIn, TrustedPayees], trusted, &[None, None, None]),
            (&[LoggingIn, TrustedPayees, LoggingIn], trusted, &[login, list, None]),
            (&[LoggingIn, TrustedPayees, TrustedPayees], trusted, &[login, list, None]),
            (&[AccountData { account: 0 }, LoggingIn], trusted, &[None, None]),
            (&[LoggingIn, ExemptionOrders, Order], exemptions, &[login, Some(BeforeOrder::ExemptionOrders), None]),
            (&[LoggingIn, TrustedPayees], exemptions, &[login, None]),
            (&[LoggingIn, ExemptionOrders], trusted, &[login, None]),
        ] {
            assert_eq!(steps(reported, compared), before, "{reported:?}");
        }
    }

    #[test]
    fn a_payee_check_is_about_the_order_at_any_step() {
        let check = PayeeCheck { result: None, detail: String::new() };
        let payee = Prompt::PayeeVerification(PayeeVerificationPrompt { bank_message: "x".into(), check });
        let approval = Prompt::Decoupled(DecoupledPrompt {
            text: "x".into(),
            polls_left: None,
            automatic: true,
            retry: false,
            payee_check: None,
            skippable: false,
        });
        for (step, before) in [
            (Some(Progress::LoggingIn), Some(BeforeOrder::Login)),
            (Some(Progress::TrustedPayees), Some(BeforeOrder::TrustedPayees)),
            (Some(Progress::Order), None),
            (None, None),
        ] {
            assert_eq!(BeforeOrder::asked_by(&approval, step), before);
            assert_eq!(BeforeOrder::asked_by(&payee, step), None, "{step:?}");
        }
    }

    #[test]
    fn a_series_names_its_current_step() {
        assert_eq!(step_subtitle("Sparkasse", 2, 3), "Sparkasse (2 of 3)");
        assert_eq!(step_subtitle("Sparkasse", 1, 1), "Sparkasse");
        assert_eq!(step_subtitle(" ", 1, 2), "1 of 2");
    }

    fn prompt(id: u64) -> UserTurn {
        UserTurn::Prompt(PromptId(id))
    }

    #[test]
    fn the_progress_is_presented_once_due_and_then_stays() {
        let mut gate = ProgressGate::default();
        assert_eq!(gate.begin_run(), GateStep::Keep, "not due yet");
        assert_eq!(gate.make_due(), GateStep::Present);
        assert_eq!(gate.make_due(), GateStep::Keep, "presented already");
        assert_eq!(gate.end(), GateStep::Close);
    }

    #[test]
    fn progress_due_while_a_question_is_open_waits_for_its_answer() {
        // The reported bug: the PIN dialog opened, then the progress delay
        // ran out and the progress dialog covered the PIN dialog.
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep, "the delay ran out");
        assert_eq!(gate.make_due(), GateStep::Keep, "the backend logged something");
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Present, "answered: waiting on the bank again");
    }

    #[test]
    fn a_question_asked_while_the_progress_shows_opens_on_top_of_it() {
        let mut gate = ProgressGate::default();
        assert_eq!(gate.make_due(), GateStep::Present);
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep, "never presented again on top of the question");
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "still shown beneath it");
    }

    #[test]
    fn a_waiting_approval_is_never_covered_while_the_bank_is_polled() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(2));
        for _ in 0..10 {
            // Log lines while the backend asks the bank about the approval.
            assert_eq!(gate.make_due(), GateStep::Keep);
        }
        // The backend closes the approval once the bank has it.
        assert_eq!(gate.end_turn(prompt(2)), GateStep::Present);
    }

    #[test]
    fn the_progress_waits_until_every_question_and_notice_is_over() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(UserTurn::Dialog(0));
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "the notice is still open");
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "ending a turn twice changes nothing");
        assert_eq!(gate.end_turn(UserTurn::Dialog(0)), GateStep::Present);
    }

    #[test]
    fn the_end_of_an_operation_drops_its_questions_but_not_other_dialogs() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        gate.begin_turn(UserTurn::Dialog(0));
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.end_operation();
        // The next operation numbers its prompts from 1 again.
        assert_eq!(gate.begin_run(), GateStep::Keep, "the notice is still open");
        assert_eq!(gate.end_turn(UserTurn::Dialog(0)), GateStep::Present);
    }

    #[test]
    fn the_next_operation_of_a_series_shows_progress_that_was_due() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        // The operation ends (cancelled from its question, say): nothing is
        // presented that the end of the series would close right away.
        gate.end_operation();
        assert_eq!(gate.begin_run(), GateStep::Present, "the next operation begins");
    }

    #[test]
    fn a_question_closing_after_its_operation_ended_presents_nothing() {
        // The ended operation's question dialog is closed with it; its
        // answer arrives later and ends a turn that is gone already.
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.end_operation();
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep, "no operation runs");
        assert_eq!(gate.make_due(), GateStep::Keep, "no operation runs");
        gate.begin_turn(UserTurn::Dialog(0));
        assert_eq!(gate.end_turn(UserTurn::Dialog(0)), GateStep::Keep, "a notice between operations closed");
        assert_eq!(gate.end(), GateStep::Keep, "the series ended: nothing flashed");
    }

    #[test]
    fn a_question_closing_late_waits_for_the_next_operation_of_the_series() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.end_operation();
        assert_eq!(gate.end_turn(prompt(1)), GateStep::Keep);
        assert_eq!(gate.begin_run(), GateStep::Present, "the next operation begins");
    }

    #[test]
    fn nothing_is_presented_after_the_end() {
        let mut gate = ProgressGate::default();
        gate.begin_turn(prompt(1));
        assert_eq!(gate.end(), GateStep::Keep, "never presented: nothing to close");
        assert_eq!(gate.make_due(), GateStep::Keep);
        gate.begin_turn(prompt(2));
        assert_eq!(gate.end_turn(prompt(2)), GateStep::Keep);
        assert_eq!(gate.begin_run(), GateStep::Keep);
        assert_eq!(gate.end(), GateStep::Keep, "closed once only");
    }
}
