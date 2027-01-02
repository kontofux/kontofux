/* backend.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The interface every banking backend implements.

use kontofux_model::{BackendId, ListedExemptionOrder, ListedStandingOrder, ListedTransfer, ReturnableDebit};

use crate::error::BankError;
use crate::held::{HeldListing, TrustedPayees};
use crate::import::{FileContent, ImportFileKind};
use crate::operation::Operation;
use crate::orders::{OrderRequest, OrderResult, PreparedOrder};
use crate::protocol::{Request, Response, SetupRequest, SetupResponse};
use crate::types::{
    AccountRef, AccountStatementsResult, Capabilities, ConnectionRef, FetchRequest, FetchedData, ImportFileRequest,
    StatementsRequest,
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
    /// accounts (e.g. a rejected PIN) fails the whole operation. The lists
    /// of held orders and the statements come after all account data and
    /// never cost them.
    fn fetch_account_data(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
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

    /// Reads a file the user imports: a statement file into the accounts
    /// it contains, in the format it names or one recognised from its
    /// content; a table file into its cells; a profile file into its
    /// profile ([`crate::ImportFileKind`]). Offline; gets no backend state.
    /// The file is untrusted.
    fn import_file(&mut self, _op: &Operation, _file: &ImportFileRequest) -> Result<FileContent, BankError> {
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
    ) -> Result<HeldListing<ListedStandingOrder>, BankError> {
        Err(BankError::unsupported("standing orders"))
    }

    /// The transfers on a later date the bank holds for an account, not
    /// executed yet. Changing and deleting them are orders.
    fn list_scheduled_transfers(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _account: &AccountRef,
    ) -> Result<HeldListing<ListedTransfer>, BankError> {
        Err(BankError::unsupported("transfers on a later date"))
    }

    /// The direct debits of an account the bank lets its user return.
    /// Returning one is an order.
    fn list_returnable_debits(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
        _account: &AccountRef,
    ) -> Result<HeldListing<ReturnableDebit>, BankError> {
        Err(BankError::unsupported("returnable direct debits"))
    }

    /// The payees the login trusts: the bank may execute payments to them
    /// without a TAN. Adding, changing and removing one are orders.
    fn list_trusted_payees(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
    ) -> Result<TrustedPayees, BankError> {
        Err(BankError::unsupported("trusted payees"))
    }

    /// The exemption orders the bank holds for the login, of all years it
    /// lists. Submitting, changing and deleting one are orders.
    fn list_exemption_orders(
        &mut self,
        _op: &Operation,
        _connection: &ConnectionRef,
    ) -> Result<HeldListing<ListedExemptionOrder>, BankError> {
        Err(BankError::unsupported("exemption orders"))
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
        Request::Setup(setup) => {
            let response = backend.setup(op, setup).map(Response::Setup)?;
            if !crate::protocol::ExpectedLogin::fits(request.expected_plugin_login().as_ref(), &response) {
                return Err(BankError::new(
                    crate::BankErrorKind::Backend,
                    "the backend's login is not the one the request named",
                ));
            }
            Ok(response)
        }
        Request::FetchAccountData { connection, fetch } => {
            let data = backend.fetch_account_data(op, connection, fetch)?;
            if !data.answers(fetch) {
                return Err(BankError::new(
                    crate::BankErrorKind::Backend,
                    "the backend's account data doesn't match the accounts requested",
                ));
            }
            Ok(Response::AccountData(data))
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
            let content = backend.import_file(op, file)?;
            if let Some(problem) = mismatch(file, &content) {
                return Err(BankError::new(crate::BankErrorKind::Backend, problem));
            }
            Ok(Response::Imported(content))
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
        Request::ListReturnableDebits { connection, account } => {
            backend.list_returnable_debits(op, connection, account).map(Response::ReturnableDebits)
        }
        Request::ListTrustedPayees { connection } => {
            backend.list_trusted_payees(op, connection).map(Response::TrustedPayees)
        }
        Request::ListExemptionOrders { connection } => {
            backend.list_exemption_orders(op, connection).map(Response::ExemptionOrders)
        }
    }
}

/// What about `content` doesn't answer `file`: a profile for a statement
/// file or the other way round, or statements in another format than the
/// one asked for (which is never read as a table).
fn mismatch(file: &ImportFileRequest, content: &FileContent) -> Option<&'static str> {
    match (file.kind, content) {
        (ImportFileKind::Profile, FileContent::Profile(_)) => None,
        (ImportFileKind::Profile, _) | (ImportFileKind::Statement, FileContent::Profile(_)) => {
            Some("the backend read the file as another kind of file than the one asked for")
        }
        (ImportFileKind::Statement, FileContent::Statements(imported))
            if file.format.is_some_and(|format| format != imported.format) =>
        {
            Some("the backend read the file in another format than the one asked for")
        }
        (ImportFileKind::Statement, FileContent::Table(_)) if file.format.is_some() => {
            Some("the backend read the file in another format than the one asked for")
        }
        (ImportFileKind::Statement, _) => None,
    }
}

#[cfg(test)]
mod tests {
    use kontofux_model::{ConnectionKind, Date, FinTsPinTan};

    use super::*;
    use crate::testing::ScriptedInteraction;
    use crate::types::{AccountData, AccountFetch, AccountFetchResult, DateRange, SupportedOperations};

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
        ) -> Result<FetchedData, BankError> {
            Ok((self.0)(fetch).into())
        }
    }

    fn fetch_request(balances_only: bool) -> Request {
        let account = |r: &str| AccountFetch {
            account: AccountRef { backend_ref: Some(r.into()), ..AccountRef::default() },
            balances: true,
            transactions: (!balances_only).then_some(DateRange { from: Date::new(2026, 1, 1).unwrap(), to: None }),
            holdings: false,
            pending_list: false,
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
            fetch: FetchRequest {
                held_orders: vec![],
                instant_orders: vec![],
                accounts: vec![account("a"), account("b")],
                movements_without_tan: false,
                statements: vec![],
            },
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

    /// Answers a setup with a login of this reference and the request's
    /// own kind.
    struct NamingLogin(&'static str);

    impl BankBackend for NamingLogin {
        fn id(&self) -> BackendId {
            BackendId::new("plugin-demo").unwrap()
        }

        fn capabilities(&mut self) -> Result<Capabilities, BankError> {
            Answering(|_| vec![]).capabilities()
        }

        fn setup(&mut self, _op: &Operation, request: &SetupRequest) -> Result<crate::SetupResponse, BankError> {
            let SetupRequest::CreateLogin { kind, .. } = request else { unreachable!() };
            Ok(crate::SetupResponse::Login(crate::LoginInfo {
                backend_ref: self.0.into(),
                kind: kind.clone(),
                tan_methods: vec![],
                status: crate::LoginStatus::Ready,
            }))
        }
    }

    /// The service side never sends a plugin login other than the one the
    /// app chose: the client's check has a backstop.
    #[test]
    fn a_new_plugin_login_must_be_the_one_the_request_chose() {
        let chosen = "p1.AAECAwQFBgcICQoLDA0ODw";
        let request = Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: ConnectionKind::Plugin(kontofux_model::PluginLogin {
                plugin: kontofux_model::PluginId::new("demo").unwrap(),
                signer: kontofux_model::SignerId::from_bytes([1; 32]),
                settings: kontofux_model::PluginSettings::default(),
            }),
            login: Some(chosen.into()),
        });
        let run = |backend: &mut NamingLogin| {
            let op = Operation::new(backend.id(), Box::new(ScriptedInteraction::new()), None);
            dispatch(backend, &op, &request)
        };
        assert!(run(&mut NamingLogin(chosen)).is_ok());
        let error = run(&mut NamingLogin("p1.BBECAwQFBgcICQoLDA0ODw")).unwrap_err();
        assert_eq!(error.kind, crate::BankErrorKind::Backend);
    }

    #[test]
    fn account_data_must_answer_each_requested_account_in_order() {
        let mut faithful = Answering(|fetch| fetch.accounts.iter().map(with_transactions).collect());
        assert!(
            matches!(run(&mut faithful, &fetch_request(false)), Ok(Response::AccountData(r)) if r.accounts.len() == 2)
        );

        let mut reversed = Answering(|fetch| fetch.accounts.iter().rev().map(with_transactions).collect());
        let mut short = Answering(|fetch| fetch.accounts.iter().take(1).map(with_transactions).collect());
        for backend in [&mut reversed, &mut short] {
            assert_eq!(run(backend, &fetch_request(false)).unwrap_err().kind, crate::BankErrorKind::Backend);
        }
        // Transactions nobody asked for.
        assert!(run(&mut faithful, &fetch_request(true)).is_err());
    }

    #[test]
    fn what_a_file_is_read_as_must_answer_the_request() {
        use crate::import::{Dialect, EncodingSource, TableRead};
        use crate::types::{FileFormat, ImportedFile};
        use kontofux_model::import_profile::{Delimiter, TextEncoding};

        let statements = |format| FileContent::Statements(ImportedFile { format, accounts: vec![] });
        let dialect = Dialect { delimiter: Delimiter::Comma, quoted: true };
        let table = FileContent::Table(TableRead {
            encoding: TextEncoding::Utf8,
            encoding_source: EncodingSource::ValidUtf8,
            dialect,
            delimiter_requested: false,
            candidates: vec![],
            rows: vec![],
        });
        let profile = FileContent::Profile(kontofux_model::ImportProfile {
            name: "x".into(),
            header: vec!["Datum".into()],
            preamble_labels: vec![],
            encoding: None,
            delimiter: None,
            date_format: kontofux_model::import_profile::DateFormat::IsoTimestamp,
            number_format: kontofux_model::import_profile::NumberFormat::DecimalPoint,
            sign: kontofux_model::import_profile::SignRule::Signed,
            columns: vec![kontofux_model::import_profile::ColumnRole::BookingDate],
            status_values: vec![],
            metadata: vec![],
        });
        let any = ImportFileRequest::statement(None, vec![]);
        let ofx = ImportFileRequest::statement(Some(FileFormat::Ofx), vec![]);
        let profile_file = ImportFileRequest::profile(vec![]);

        assert_eq!(mismatch(&any, &statements(FileFormat::Qif)), None);
        assert_eq!(mismatch(&any, &table), None);
        assert_eq!(mismatch(&ofx, &statements(FileFormat::Ofx)), None);
        assert_eq!(mismatch(&profile_file, &profile), None);
        for (request, content) in [
            (&any, &profile),
            (&ofx, &statements(FileFormat::Qif)),
            (&ofx, &table),
            (&profile_file, &table),
            (&profile_file, &statements(FileFormat::Camt)),
        ] {
            assert!(mismatch(request, content).is_some(), "{request:?} → {content:?}");
        }
    }
}
