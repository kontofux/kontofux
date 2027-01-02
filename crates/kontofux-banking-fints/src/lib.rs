/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The kontofux-fints backend: implements `kontofux-banking`'s
//! [`BankBackend`] with the `kontofux-fints` library (its stable
//! application API, `kontofux-fints-banking`, and its HTTPS transport).
//!
//! The only crate that knows the library (docs/architecture.md §10):
//! nothing of it reaches the neutral crates or the app. It runs in the bank
//! helper, which composes [`FintsBackend`] with an [`HttpsConnector`].
//!
//! - [`access`]: the library's configuration of a login, the transport to
//!   the bank ([`Connector`], so tests use the library's mock bank) and the
//!   bank access over the login's record;
//! - [`store`]: that record, kept by the app as the login's backend state;
//! - [`identity`]: the references to logins and accounts the app stores;
//! - [`credentials`]: the login's PIN, asked once per operation;
//! - [`challenge`]: the bank's challenges (TAN, approval, payee check) as
//!   the app's prompts, answered within the operation;
//! - [`login`]: one operation on an existing login, from opening its record
//!   to the report on what the bank offers its accounts ([`services`]);
//! - [`setup`]: setting up a login, with the bank [`directory`];
//! - [`read`]: balances and transactions, mapped by [`mapping`];
//! - [`documents`]: electronic statements, acknowledged once the app has
//!   stored them;
//! - [`import`]: statement files, read and mapped like a sync's;
//! - [`listed`]: the standing orders and transfers on a later date the
//!   bank holds;
//! - [`orders`]: transfers, standing orders and changes, suspensions and
//!   deletions of what the bank holds, prepared for review and then
//!   submitted, and [`tracked`]: the library's record of orders as the
//!   app's tracked orders;
//! - [`errors`]: the library's errors as the app's;
//! - [`registration`]: the FinTS product registration built in, and
//!   scrubbing it from the bank's texts;
//! - [`demo`]: dev mode's bank, the local demo bank.

pub mod access;
pub mod challenge;
pub mod credentials;
pub mod demo;
pub mod directory;
pub mod documents;
pub mod errors;
pub mod held_ref;
pub mod identity;
pub mod import;
pub mod listed;
pub mod login;
pub mod mapping;
pub mod orders;
pub mod read;
pub mod registration;
pub mod services;
pub mod setup;
pub mod store;
pub mod tracked;

use kontofux_banking::types::{
    AccountRef, AccountStatementsResult, Capabilities, ComponentVersion, ConnectionProtocol, ConnectionRef,
    FetchRequest, FetchedData, ImportFileRequest, StatementsRequest, SupportedOperations, SupportedTanKinds,
};
use kontofux_banking::{
    BankBackend, BankError, FileContent, HeldListing, ImportFileKind, Operation, OrderRequest, OrderResult,
    PreparedOrder, SetupRequest, SetupResponse, TrustedPayees,
};
use kontofux_model::{BackendId, ListedExemptionOrder, ListedStandingOrder, ListedTransfer, ReturnableDebit};

pub use crate::access::{Connector, HttpsConnector};
pub use crate::demo::DemoBank;

/// The backend's id, stored with every connection and backend state.
pub const BACKEND_ID: &str = "kontofux-fints";

/// The banking backend of the `kontofux-fints` library.
pub struct FintsBackend<C = HttpsConnector> {
    connector: C,
}

impl<C: Connector> FintsBackend<C> {
    /// The backend, reaching banks through `connector`.
    pub fn new(connector: C) -> Self {
        Self { connector }
    }
}

impl<C: Connector> BankBackend for FintsBackend<C> {
    fn id(&self) -> BackendId {
        // A constant that follows the rules of a backend id (tested).
        BackendId::new(BACKEND_ID).unwrap_or_else(|_| unreachable!("BACKEND_ID is a valid backend id"))
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: self.id(),
            // Dev mode says that it only reaches the demo bank.
            backend_name: if self.connector.is_demo() { "kontofux-fints (demo bank)" } else { "kontofux-fints" }.into(),
            components: vec![ComponentVersion {
                name: "kontofux-fints".into(),
                version: kontofux_fints_banking::VERSION.into(),
            }],
            protocols: vec![ConnectionProtocol::FinTsPinTan],
            // The library checks payees with the bank (Verification of
            // Payee) for every transfer it sends.
            verification_of_payee: true,
            operations: SupportedOperations {
                setup: true,
                balances: true,
                transactions: true,
                statements: true,
                holdings: true,
                depot_movements: true,
                import_files: true,
                transfers: true,
                instant_transfers: true,
                dated_transfers: true,
                standing_orders: true,
                standing_order_changes: true,
                debit_returns: true,
                trusted_payees: true,
                exemption_orders: true,
            },
            tan_kinds: SupportedTanKinds {
                text: true,
                chiptan_manual: true,
                chiptan_flicker: true,
                image: true,
                decoupled: true,
            },
        })
    }

    fn setup(&mut self, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
        setup::run(&self.connector, op, request)
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
        read::fetch_account_data(&self.connector, op, connection, fetch)
    }

    fn fetch_statements(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        request: &StatementsRequest,
    ) -> Result<Vec<AccountStatementsResult>, BankError> {
        documents::fetch_statements(&self.connector, op, connection, request)
    }

    fn import_file(&mut self, _op: &Operation, file: &ImportFileRequest) -> Result<FileContent, BankError> {
        if file.kind != ImportFileKind::Statement {
            return Err(BankError::unsupported("reading profile files"));
        }
        import::read_file(file).map(FileContent::Statements)
    }

    fn prepare_order(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
    ) -> Result<PreparedOrder, BankError> {
        orders::prepare(&self.connector, op, connection, order)
    }

    fn submit_order(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
        prepared: &PreparedOrder,
    ) -> Result<OrderResult, BankError> {
        Ok(orders::submit(&self.connector, op, connection, order, prepared))
    }

    fn list_standing_orders(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ListedStandingOrder>, BankError> {
        listed::standing_orders(&self.connector, op, connection, account)
    }

    fn list_scheduled_transfers(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ListedTransfer>, BankError> {
        listed::scheduled_transfers(&self.connector, op, connection, account)
    }

    fn list_returnable_debits(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ReturnableDebit>, BankError> {
        listed::returnable_debits(&self.connector, op, connection, account)
    }

    fn list_trusted_payees(&mut self, op: &Operation, connection: &ConnectionRef) -> Result<TrustedPayees, BankError> {
        listed::trusted_payees(&self.connector, op, connection)
    }

    fn list_exemption_orders(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
    ) -> Result<HeldListing<ListedExemptionOrder>, BankError> {
        listed::exemption_orders(&self.connector, op, connection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backend_id_is_valid_and_stable() {
        let backend = FintsBackend::new(HttpsConnector::Banks);
        assert_eq!(backend.id().as_str(), "kontofux-fints");
    }

    #[test]
    fn the_capabilities_claim_every_operation() {
        let mut backend = FintsBackend::new(HttpsConnector::Banks);
        let capabilities = backend.capabilities().unwrap();
        assert_eq!(capabilities.backend, backend.id());
        let operations = capabilities.operations;
        assert!(operations.setup && operations.balances && operations.transactions);
        assert!(operations.holdings && operations.depot_movements);
        assert!(operations.transfers && operations.instant_transfers && operations.dated_transfers);
        assert!(capabilities.verification_of_payee);
        assert!(operations.standing_orders && operations.standing_order_changes);
        assert!(operations.statements && operations.import_files);
        assert!(capabilities.tan_kinds.decoupled && capabilities.tan_kinds.chiptan_flicker);
        assert_eq!(capabilities.components[0].version, kontofux_fints_banking::VERSION);
        assert_eq!(capabilities.protocols, [ConnectionProtocol::FinTsPinTan]);
        assert_eq!(capabilities.backend_name, "kontofux-fints");
        let ca = include_bytes!("../tests/fixtures/test-ca.der").to_vec();
        let mut demo = FintsBackend::new(HttpsConnector::Demo(DemoBank::new(ca).unwrap()));
        assert_eq!(demo.capabilities().unwrap().backend_name, "kontofux-fints (demo bank)");
    }
}
