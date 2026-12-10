/* support/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The adapter against the library's mock bank: a login of the mock bank's
//! user, kept by the app across operations (never the network, never a
//! real bank).

#![allow(dead_code)]

pub mod app;
pub mod depot;

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::ClientInfo;
use kontofux_banking::{BankBackend, Operation};
use kontofux_banking_fints::access::{self, Connector};
use kontofux_banking_fints::identity;
use kontofux_banking_fints::store::{Checkpoints, OperationStore};
use kontofux_banking_fints::FintsBackend;
use kontofux_fints_banking::blocking::Bank;
use kontofux_fints_banking::{ProductId, Step, TanMethodId};
use kontofux_fints_testkit::bank::MockBank;
use kontofux_fints_testkit::fixtures;
use kontofux_model::{BackendState, FinTsPinTan};

/// Connects every login to one mock bank, with the test application's
/// registration (not a registered one).
pub struct MockConnector(pub MockBank);

impl Connector for MockConnector {
    type Transport = MockBank;

    fn connect(&self, _server_url: &str) -> Result<MockBank, kontofux_banking::BankError> {
        Ok(self.0.clone())
    }

    fn is_demo(&self) -> bool {
        false
    }

    fn registration(&self) -> Option<ProductId> {
        Some(fixtures::product().id().clone())
    }
}

/// [`MockConnector`] of a build without a product registration.
pub struct UnregisteredConnector(pub MockBank);

impl Connector for UnregisteredConnector {
    type Transport = MockBank;

    fn connect(&self, _server_url: &str) -> Result<MockBank, kontofux_banking::BankError> {
        Ok(self.0.clone())
    }

    fn is_demo(&self) -> bool {
        false
    }

    fn registration(&self) -> Option<ProductId> {
        None
    }
}

pub const SERVER: &str = "https://fints.invalid/";

/// The mock bank's user, as the app keeps the login.
pub fn settings() -> FinTsPinTan {
    FinTsPinTan {
        bank_code: fixtures::BANK_CODE.into(),
        bic: None,
        server_url: SERVER.into(),
        user_id: fixtures::USER.into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    }
}

pub fn client() -> ClientInfo {
    ClientInfo { product_version: Some("1.0".into()) }
}

pub fn login() -> String {
    identity::login_ref(&identity::access_of(&settings()).unwrap())
}

/// One operation of the app: an operation over `state` (the login's state
/// as the app stored it), with a bank access over its record.
pub struct Run {
    pub script: ScriptedInteraction,
    pub op: Operation,
    pub bank: Bank<MockBank, OperationStore>,
}

pub fn run(mock: &MockBank, state: Option<BackendState>, checkpoints: Checkpoints) -> Run {
    let script = ScriptedInteraction::new();
    let backend = FintsBackend::new(MockConnector(mock.clone()));
    let op = Operation::new(backend.id(), Box::new(script.clone()), state);
    let setup = access::setup(&settings(), &client(), MockConnector(mock.clone()).registration()).unwrap();
    let store = OperationStore::new(&op, setup.access().clone(), &login(), checkpoints).unwrap();
    let bank = access::open(&MockConnector(mock.clone()), &op, setup, SERVER, store).unwrap();
    Run { script, op, bank }
}

/// Answers every challenge of `step` with the mock bank's TAN.
pub fn finish<V, O: kontofux_fints_banking::Request<Value = V>>(
    bank: &mut Bank<MockBank, OperationStore>,
    mut step: Step<kontofux_fints_banking::Reply<V>, O>,
) -> V {
    let credentials = fixtures::credentials();
    loop {
        match step {
            Step::Done(reply) => return reply.into_value(),
            Step::Challenge(kontofux_fints_banking::Challenge::Tan(challenge)) => {
                step = bank.resume(&credentials, challenge.answer(fixtures::tan())).unwrap();
            }
            Step::Challenge(other) => panic!("unexpected challenge {other:?}"),
        }
    }
}

/// Synchronises and selects the mock bank's TAN method, as a setup does;
/// returns the login's state the app got.
pub fn set_up(mock: &MockBank) -> BackendState {
    set_up_with(mock, fixtures::tan_method())
}

/// [`set_up`] with the TAN method `method`.
pub fn set_up_with(mock: &MockBank, method: TanMethodId) -> BackendState {
    let mut run = run(mock, None, Checkpoints::Unavailable);
    let step = run.bank.synchronize(&fixtures::credentials()).unwrap();
    finish(&mut run.bank, step);
    run.bank.select_tan_method(method).unwrap();
    // Selecting a method is saved with the next write; logging in writes.
    let step = run.bank.login(&fixtures::credentials()).unwrap();
    finish(&mut run.bank, step);
    run.bank.logout(&fixtures::credentials()).unwrap();
    run.op.backend_state().expect("the login's record was handed to the app")
}
