/* support/app.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The app's side of a login over operations: what the order tests drive
//! the backend with.

use std::time::{SystemTime, UNIX_EPOCH};

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{ConnectionRef, LoginReport};
use kontofux_banking::{
    Answer, BankBackend, BankError, BankErrorKind, Operation, OrderRequest, OrderResult, PaymentOutcome, PreparedOrder,
    Secret,
};
use kontofux_banking_fints::FintsBackend;
use kontofux_fints_testkit::bank::{MockBank, Scenario};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{BackendState, ConnectionKind, Date, TrackedOrder, TrackedStatus};

use super::{client, login, set_up_with, settings, MockConnector};

/// The app's side of one login: its state, kept from one operation to the
/// next, the tracked orders it has settled, and what the last operation
/// showed and reported.
pub struct App {
    pub mock: MockBank,
    pub state: Option<BackendState>,
    pub settled: Vec<String>,
    pub report: Option<LoginReport>,
    pub script: ScriptedInteraction,
}

impl App {
    /// A login of `scenario`'s bank set up with the two-step TAN method.
    pub fn new(scenario: Scenario) -> Self {
        Self::with_method(scenario, fixtures::tan_method())
    }

    pub fn with_method(scenario: Scenario, method: kontofux_fints_banking::TanMethodId) -> Self {
        let mock = MockBank::new(scenario);
        let state = Some(set_up_with(&mock, method));
        Self { mock, state, settled: Vec::new(), report: None, script: ScriptedInteraction::new() }
    }

    /// Runs one operation; `answers` scripts the user.
    pub fn run<T>(
        &mut self,
        answers: impl FnOnce(&ScriptedInteraction),
        call: impl FnOnce(&mut FintsBackend<MockConnector>, &Operation) -> T,
    ) -> T {
        let script = ScriptedInteraction::new();
        answers(&script);
        let mut backend = FintsBackend::new(MockConnector(self.mock.clone()));
        let op = Operation::for_client(backend.id(), Box::new(script.clone()), self.state.clone(), client())
            .with_settled_orders(std::mem::take(&mut self.settled));
        let result = call(&mut backend, &op);
        if let Some(state) = op.backend_state() {
            self.state = Some(state);
        }
        self.report = op.login_report();
        self.script = script;
        result
    }

    pub fn prepare(&mut self, order: &OrderRequest) -> Result<PreparedOrder, BankError> {
        self.run(|_| {}, |backend, op| backend.prepare_order(op, &connection(), order))
    }

    pub fn submit(
        &mut self,
        order: &OrderRequest,
        prepared: &PreparedOrder,
        answers: impl FnOnce(&ScriptedInteraction),
    ) -> OrderResult {
        let result = self.run(answers, |backend, op| backend.submit_order(op, &connection(), order, prepared));
        result.expect("a submitted order always has a result")
    }

    /// Prepares and submits `order` with the PIN and the TAN.
    pub fn send(&mut self, order: &OrderRequest) -> OrderResult {
        let prepared = self.prepare(order).expect("prepared");
        self.submit(order, &prepared, |script| answers(script, &[fixtures::PIN, fixtures::TAN]))
    }

    /// The orders the backend reported it keeps track of.
    pub fn tracked(&self) -> Vec<TrackedOrder> {
        self.report.as_ref().expect("a login report").tracked_orders.clone()
    }

    /// The app settles every tracked order with the next operation.
    pub fn settle_all(&mut self) {
        self.settled = self.tracked().iter().map(|order| order.entry.clone()).collect();
    }

    /// How many messages the bank received so far.
    pub fn messages(&self) -> usize {
        self.mock.ledger().messages().len()
    }

    /// What the bank executed.
    pub fn executed(&self) -> usize {
        self.mock.ledger().executed().len()
    }

    /// A crash of the app before it stored the response: its state is the
    /// one it stored at the last checkpoint.
    pub fn crash_before_the_response_was_stored(&mut self) {
        self.state = self.script.checkpoints().last().cloned().flatten();
        assert!(self.state.is_some(), "the order's checkpoint was stored");
    }
}

pub fn answers(script: &ScriptedInteraction, secrets: &[&str]) {
    for secret in secrets {
        script.answer(Answer::Secret(Secret::new((*secret).into())));
    }
}

pub fn connection() -> ConnectionRef {
    ConnectionRef { kind: ConnectionKind::FinTsPinTan(settings()), backend_ref: Some(login()) }
}

pub fn tracked(order_ref: u64, status: TrackedStatus) -> (Option<u64>, TrackedStatus) {
    (Some(order_ref), status)
}

pub fn statuses(app: &App) -> Vec<(Option<u64>, TrackedStatus)> {
    app.tracked().into_iter().map(|order| (order.order_ref, order.status)).collect()
}

pub fn not_sent_kind(result: &OrderResult) -> BankErrorKind {
    let PaymentOutcome::NotSent(error) = &result.outcome else { panic!("not 'not sent': {result:?}") };
    error.kind
}

pub fn today() -> Date {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    Date::from_day_number(i64::try_from(seconds / 86_400).unwrap())
}
