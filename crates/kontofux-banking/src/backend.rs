/* backend.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The interface every banking backend implements.

use kontofux_model::BackendId;

use crate::error::BankError;
use crate::held::{ScheduledTransfer, StandingOrder};
use crate::operation::Operation;
use crate::orders::{OrderRequest, OrderResult, PreparedOrder};
use crate::protocol::{Request, Response, SetupRequest, SetupResponse};
use crate::types::{
    AccountFetchResult, AccountRef, AccountStatementsResult, Capabilities, ConnectionRef, FetchRequest,
    ImportFileRequest, ImportedFile, StatementsRequest,
};

/// A banking backend: the bridge between Kontofux's neutral operations and
/// one bank-connection implementation (a library, a native protocol
/// implementation, a web API, ...).
///
/// The bank service calls one method per operation, on its own thread,
/// one operation at a time. Each method gets the running [`Operation`],
/// through which it
///
/// - asks the user (PIN, TAN, confirmations) and reports progress,
/// - checks for cancellation ([`Operation::check_cancelled`]) wherever it
///   can stop safely,
/// - reads its persistent state ([`Operation::backend_state`]) and stores
///   the updated state ([`Operation::store_state`]) whenever it may have
///   changed — also when the operation fails, because the bank may have
///   registered something (e.g. a system id) before the failure.
///
/// Operations a backend doesn't implement keep the default, which reports
/// [`crate::BankErrorKind::Unsupported`]; [`BankBackend::capabilities`] must
/// not claim them.
pub trait BankBackend {
    /// The backend's id. Never changes: it is stored with every connection
    /// and with the backend's state.
    fn id(&self) -> BackendId;

    /// What the backend supports. Must not need the backend state or the
    /// network.
    fn capabilities(&mut self) -> Result<Capabilities, BankError>;

    /// Login setup and maintenance.
    fn setup(&mut self, _op: &Operation, _request: &SetupRequest) -> Result<SetupResponse, BankError> {
        Err(BankError::unsupported("login setup"))
    }

    /// Balances and/or transactions of accounts. Returns one result per
    /// requested account, in order; an account that fails gets its error
    /// there, without failing the others. Only a failure that affects all
    /// accounts (e.g. a rejected PIN) fails the whole operation.
    fn fetch_account_data(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _fetch: &FetchRequest,
    ) -> Result<Vec<AccountFetchResult>, BankError> {
        Err(BankError::unsupported("fetching balances and transactions"))
    }

    /// New electronic statements of some accounts. Each account's documents
    /// go to the app with [`Operation::store_statements`]; only once that
    /// succeeded may the backend acknowledge them to the bank. Returns one
    /// result per requested account, in order (like
    /// [`Self::fetch_account_data`]).
    fn fetch_statements(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _request: &StatementsRequest,
    ) -> Result<Vec<AccountStatementsResult>, BankError> {
        Err(BankError::unsupported("electronic statements"))
    }

    /// Reads a statement file into the accounts it contains, in the format
    /// it names or one recognised from its content. Offline; gets no
    /// backend state. The file is untrusted.
    fn import_file(&mut self, _op: &Operation, _file: &ImportFileRequest) -> Result<ImportedFile, BankError> {
        Err(BankError::unsupported("reading statement files"))
    }

    /// Checks an order against the backend's and the bank's rules for the
    /// account and writes it as it would be sent, for the user to review.
    /// Offline: sends nothing and asks nothing; needs the login's state.
    fn prepare_order(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _order: &OrderRequest,
    ) -> Result<PreparedOrder, BankError> {
        Err(BankError::unsupported("sending payments"))
    }

    /// Sends the order the user reviewed: exactly `prepared`, which
    /// [`BankBackend::prepare_order`] returned for `order` (it came back
    /// through the app, so it is checked against `order` first).
    ///
    /// Money may leave the account here, so the result must be exact:
    /// return an [`OrderResult`] whenever the outcome is known — also when
    /// the bank refused the order, a check failed before sending, or the
    /// user declined to authorize it — and [`crate::PaymentOutcome::Unknown`]
    /// when it isn't. Never retry on your own. An `Err` tells the app that
    /// the outcome is unknown.
    fn submit_order(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _order: &OrderRequest,
        _prepared: &PreparedOrder,
    ) -> Result<OrderResult, BankError> {
        Err(BankError::unsupported("sending payments"))
    }

    /// The standing orders the bank holds for an account. Creating,
    /// changing, suspending and deleting them are orders
    /// ([`BankBackend::prepare_order`]).
    fn list_standing_orders(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _account: &AccountRef,
    ) -> Result<Vec<StandingOrder>, BankError> {
        Err(BankError::unsupported("standing orders"))
    }

    /// The transfers on a later date the bank holds for an account, not
    /// executed yet. Changing and deleting them are orders.
    fn list_scheduled_transfers(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _account: &AccountRef,
    ) -> Result<Vec<ScheduledTransfer>, BankError> {
        Err(BankError::unsupported("transfers on a later date"))
    }
}

/// Runs `request` on `backend`.
pub(crate) fn dispatch<B: BankBackend + ?Sized>(
    backend: &mut B,
    op: &Operation,
    request: &Request,
) -> Result<Response, BankError> {
    match request {
        Request::Capabilities => backend.capabilities().map(Response::Capabilities),
        Request::Setup(setup) => backend.setup(op, setup).map(Response::Setup),
        Request::FetchAccountData { connection, fetch } => {
            let results = backend.fetch_account_data(op, connection, fetch)?;
            if results.len() != fetch.accounts.len()
                || results.iter().zip(&fetch.accounts).any(|(result, account)| !result.answers(account))
            {
                return Err(BankError::new(
                    crate::BankErrorKind::Backend,
                    "the backend's account data doesn't match the accounts requested",
                ));
            }
            Ok(Response::AccountData(results))
        }
        Request::FetchStatements { connection, request } => {
            let results = backend.fetch_statements(op, connection, request)?;
            if results.len() != request.accounts.len()
                || results.iter().zip(&request.accounts).any(|(result, account)| result.account != *account)
            {
                return Err(BankError::new(
                    crate::BankErrorKind::Backend,
                    "the backend's statements don't match the accounts requested",
                ));
            }
            Ok(Response::Statements(results))
        }
        Request::ImportFile(file) => {
            let imported = backend.import_file(op, file)?;
            if file.format.is_some_and(|format| format != imported.format) {
                return Err(BankError::new(
                    crate::BankErrorKind::Backend,
                    "the backend read the file in another format than the one asked for",
                ));
            }
            Ok(Response::Imported(imported))
        }
        Request::PrepareOrder { connection, order } => {
            backend.prepare_order(op, connection, order).map(Response::Prepared)
        }
        Request::SubmitOrder { connection, order, prepared } => {
            let result = backend.submit_order(op, connection, order, prepared)?;
            if result.order_ref != order.order_ref() {
                return Err(BankError::new(
                    crate::BankErrorKind::Backend,
                    "the backend's order result is for another order",
                ));
            }
            Ok(Response::Order(result))
        }
        Request::ListStandingOrders { connection, account } => {
            backend.list_standing_orders(op, connection, account).map(Response::StandingOrders)
        }
        Request::ListScheduledTransfers { connection, account } => {
            backend.list_scheduled_transfers(op, connection, account).map(Response::ScheduledTransfers)
        }
    }
}

#[cfg(test)]
mod tests {
    use kontofux_model::{ConnectionKind, Date, FinTsPinTan};

    use super::*;
    use crate::testing::ScriptedInteraction;
    use crate::types::{AccountData, AccountFetch, DateRange, SupportedOperations};

    /// Answers every fetch with the results `answer` makes from it.
    struct Answering(fn(&FetchRequest) -> Vec<AccountFetchResult>);

    impl BankBackend for Answering {
        fn id(&self) -> BackendId {
            BackendId::new("fake").unwrap()
        }

        fn capabilities(&mut self) -> Result<Capabilities, BankError> {
            Ok(Capabilities {
                backend: self.id(),
                backend_name: "Fake".into(),
                components: vec![],
                protocols: vec![],
                verification_of_payee: false,
                operations: SupportedOperations::default(),
                tan_kinds: crate::SupportedTanKinds::default(),
            })
        }

        fn fetch_account_data(
            &mut self,
            _op: &Operation,
            _connection: &ConnectionRef,
            fetch: &FetchRequest,
        ) -> Result<Vec<AccountFetchResult>, BankError> {
            Ok((self.0)(fetch))
        }
    }

    fn fetch_request(balances_only: bool) -> Request {
        let account = |r: &str| AccountFetch {
            account: AccountRef { backend_ref: Some(r.into()), ..AccountRef::default() },
            balances: true,
            transactions: (!balances_only).then_some(DateRange { from: Date::new(2026, 1, 1).unwrap(), to: None }),
            holdings: false,
            depot_movements: None,
        };
        Request::FetchAccountData {
            connection: ConnectionRef {
                kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                    bank_code: "12030000".into(),
                    bic: None,
                    server_url: "https://fints.example.com/".into(),
                    user_id: "login".into(),
                    customer_id: None,
                    tan_method: None,
                    tan_medium: None,
                }),
                backend_ref: Some("1".into()),
            },
            fetch: FetchRequest { accounts: vec![account("a"), account("b")], movements_without_tan: false },
        }
    }

    fn run(backend: &mut Answering, request: &Request) -> Result<Response, BankError> {
        let op = Operation::new(backend.id(), Box::new(ScriptedInteraction::new()), None);
        dispatch(backend, &op, request)
    }

    fn with_transactions(fetch: &AccountFetch) -> AccountFetchResult {
        AccountFetchResult {
            account: fetch.account.clone(),
            outcome: Ok(AccountData {
                transactions: Some(vec![]),
                read_range: fetch.transactions,
                ..AccountData::default()
            }),
        }
    }

    #[test]
    fn account_data_must_answer_each_requested_account_in_order() {
        let mut faithful = Answering(|fetch| fetch.accounts.iter().map(with_transactions).collect());
        assert!(matches!(run(&mut faithful, &fetch_request(false)), Ok(Response::AccountData(r)) if r.len() == 2));

        let mut reversed = Answering(|fetch| fetch.accounts.iter().rev().map(with_transactions).collect());
        let mut short = Answering(|fetch| fetch.accounts.iter().take(1).map(with_transactions).collect());
        for backend in [&mut reversed, &mut short] {
            assert_eq!(run(backend, &fetch_request(false)).unwrap_err().kind, crate::BankErrorKind::Backend);
        }
        // Transactions nobody asked for.
        assert!(run(&mut faithful, &fetch_request(true)).is_err());
    }
}
