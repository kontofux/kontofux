/* access.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The library's access to one login: its configuration ([`setup`]), the
//! transport to the bank's server ([`Connector`]) and the bank access
//! itself, over the login's record ([`open`]).

use kontofux_banking::types::ClientInfo;
use kontofux_banking::{BankError, BankErrorKind, Operation};
use kontofux_fints_banking::blocking::{Bank, Transport};
use kontofux_fints_banking::env::{TraceEvent, TraceLevel, TraceSink};
use kontofux_fints_banking::{CancelToken, Product, ProductId, Setup};
use kontofux_fints_http::{BuildError, HttpsTransport};
use kontofux_model::FinTsPinTan;

use crate::demo::{self, DemoBank};
use crate::store::OperationStore;
use crate::{identity, registration};

/// The `User-Agent` of every request to a bank.
const USER_AGENT: &str = concat!("Kontofux/", env!("CARGO_PKG_VERSION"));

/// The log target of the bank traces ([`open`]). Not one of Kontofux's own
/// targets, so only `KONTOFUX_LOG=bank_trace=debug` turns them on, never a
/// bare level.
pub const TRACE_TARGET: &str = "bank_trace";

/// How the helper reaches banks: the transport to a bank's server (HTTPS
/// in the helper, the library's mock bank in tests) and the product
/// registration it identifies itself with there.
pub trait Connector {
    type Transport: Transport;

    /// A transport to the server at `server_url`. Nothing is sent yet.
    ///
    /// # Errors
    ///
    /// Why the server can't be used, before any contact.
    fn connect(&self, server_url: &str) -> Result<Self::Transport, BankError>;

    /// Whether this connects to the demo bank only (dev mode).
    fn is_demo(&self) -> bool;

    /// The FinTS product registration sent to the banks this connects to;
    /// `None` if there is none: then no bank is contacted.
    fn registration(&self) -> Option<ProductId>;
}

/// HTTPS to real banks with the system's trust store and the registration
/// built in ([`registration::built_in`]), or, in dev mode, to the demo bank
/// on this machine with only its certificate authority and the demo bank's
/// registration ([`demo::DEMO_PRODUCT_ID`]).
#[derive(Debug, Clone)]
pub enum HttpsConnector {
    Banks,
    Demo(DemoBank),
}

impl Connector for HttpsConnector {
    type Transport = HttpsTransport;

    fn connect(&self, server_url: &str) -> Result<HttpsTransport, BankError> {
        let builder = HttpsTransport::builder(server_url).user_agent(USER_AGENT);
        let builder = match self {
            Self::Banks => builder,
            Self::Demo(demo_bank) => {
                if !demo::admits_server(server_url) {
                    return Err(BankError::new(
                        BankErrorKind::InvalidRequest,
                        "dev mode only connects to the demo bank on this machine",
                    ));
                }
                builder.root_certificate(demo_bank.ca().to_vec()).without_platform_roots()
            }
        };
        builder.build().map_err(|error| transport_error(&error))
    }

    fn is_demo(&self) -> bool {
        matches!(self, Self::Demo(_))
    }

    fn registration(&self) -> Option<ProductId> {
        match self {
            // Revealed only now, when a login's access is configured.
            Self::Banks => registration::built_in(),
            Self::Demo(_) => ProductId::new(demo::DEMO_PRODUCT_ID).ok(),
        }
    }
}

fn transport_error(error: &BuildError) -> BankError {
    let kind = match error {
        BuildError::NotHttps | BuildError::InvalidUrl => BankErrorKind::InvalidRequest,
        BuildError::Verifier(_) | BuildError::NoRoots => BankErrorKind::Security,
        _ => BankErrorKind::Backend,
    };
    BankError::new(kind, format!("can't connect to the bank: {error}"))
}

/// The library's configuration of the login `settings`, as the client
/// identifies itself: with `registration` ([`Connector::registration`])
/// and the app's version. Real banks only admit registered software, so
/// without a registration nothing is set up and nothing sent.
///
/// # Errors
///
/// [`BankErrorKind::ProductNotRegistered`] without a registration,
/// [`BankErrorKind::InvalidRequest`] for settings FinTS doesn't allow.
pub fn setup(settings: &FinTsPinTan, client: &ClientInfo, registration: Option<ProductId>) -> Result<Setup, BankError> {
    let access = identity::access_of(settings)?;
    let id = registration.ok_or_else(|| {
        BankError::new(BankErrorKind::ProductNotRegistered, "this build has no FinTS product registration")
    })?;
    let invalid = |what: &str| BankError::new(BankErrorKind::InvalidRequest, format!("the {what} is invalid"));
    let version = client
        .product_version
        .clone()
        .or_else(|| kontofux_model::fints::product_version(env!("CARGO_PKG_VERSION")))
        .ok_or_else(|| invalid("product version"))?;
    let product = Product::new(id, &version).map_err(|_| invalid("product version"))?;
    let mut builder = Setup::builder(access.bank().clone(), access.user().clone()).product(product);
    if let Some(customer) = settings.customer_id.as_deref() {
        builder =
            builder.customer(kontofux_fints_banking::CustomerId::new(customer).map_err(|_| invalid("customer id"))?);
    }
    builder.build().map_err(|_| invalid("login setup"))
}

/// The bank access of `setup` at `server_url` for `op`, holding the
/// login's record from `store`. Nothing is sent. Cancelling the operation
/// interrupts the access's calls, a request in flight included (the
/// library's cancel token). With `KONTOFUX_LOG=bank_trace=debug` the
/// messages are traced to the log, redacted (still personal data: only on
/// request).
///
/// # Errors
///
/// The connector's; [`BankErrorKind::InvalidState`] if the record can't be
/// used.
pub fn open<C: Connector>(
    connector: &C,
    op: &Operation,
    setup: Setup,
    server_url: &str,
    store: OperationStore,
) -> Result<Bank<C::Transport, OperationStore>, BankError> {
    let transport = connector.connect(server_url)?;
    // The operation ends with its cancellation: one token serves it.
    let cancel = CancelToken::new();
    let notify = cancel.clone();
    op.on_cancel(move || notify.cancel());
    let mut builder = Bank::builder(setup, transport).cancel_token(cancel);
    if log::log_enabled!(target: TRACE_TARGET, log::Level::Debug) {
        builder = builder.trace(TraceLevel::Redacted, LogTrace);
    }
    builder
        .store(store)
        .load()
        .map_err(|_| BankError::new(BankErrorKind::InvalidState, "the login's stored bank data can't be used"))
}

/// Bank traces into the log. The library redacts the registration in what
/// it sends; a bank quoting it in a text is scrubbed here.
struct LogTrace;

impl TraceSink for LogTrace {
    fn record(&mut self, event: &TraceEvent<'_>) {
        let rendering = registration::scrub(event.rendering().unwrap_or_default());
        log::debug!(target: TRACE_TARGET, "{:?} {} bytes\n{rendering}", event.direction(), event.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(server_url: &str) -> FinTsPinTan {
        FinTsPinTan {
            bank_code: "99912345".into(),
            bic: None,
            server_url: server_url.into(),
            user_id: "alice".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }
    }

    fn client() -> ClientInfo {
        ClientInfo { product_version: kontofux_model::fints::product_version(env!("CARGO_PKG_VERSION")) }
    }

    /// An invented registration: never a registered one.
    fn registration() -> Option<ProductId> {
        ProductId::new("TEST0123456789ABCDEFNOREG").ok()
    }

    #[test]
    fn without_a_product_registration_nothing_is_set_up() {
        let error = setup(&settings("https://fints.example.com/"), &client(), None).unwrap_err();
        assert_eq!(error.kind, BankErrorKind::ProductNotRegistered);
        assert!(!error.detail.contains("Preferences"));
    }

    #[test]
    fn the_registration_and_version_identify_the_client() {
        let setup = setup(&settings("https://fints.example.com/"), &client(), registration()).unwrap();
        assert_eq!(setup.product().id(), &registration().unwrap());
        assert_eq!(setup.access(), &identity::access_of(&settings("https://fints.example.com/")).unwrap());
    }

    #[test]
    fn the_version_sent_is_the_apps() {
        let version = kontofux_model::fints::product_version(env!("CARGO_PKG_VERSION")).unwrap();
        assert!(env!("CARGO_PKG_VERSION").starts_with(&version) && version.len() <= 5);
        let without = ClientInfo { product_version: None };
        let setup = setup(&settings("https://fints.example.com/"), &without, registration()).unwrap();
        assert_eq!(setup.product().version(), version);
        let given = super::setup(&settings("https://fints.example.com/"), &client(), registration()).unwrap();
        assert_eq!(given.product().version(), version);
    }

    #[test]
    fn dev_mode_sends_the_demo_registration() {
        let ca = include_bytes!("../tests/fixtures/test-ca.der").to_vec();
        let demo = HttpsConnector::Demo(DemoBank::new(ca).unwrap());
        assert_eq!(demo.registration().unwrap().as_str(), demo::DEMO_PRODUCT_ID);
    }

    #[test]
    fn the_demo_connector_refuses_every_server_but_loopback() {
        let ca = include_bytes!("../tests/fixtures/test-ca.der").to_vec();
        let demo = HttpsConnector::Demo(DemoBank::new(ca).unwrap());
        assert!(demo.is_demo());
        assert!(demo.connect("https://127.0.0.1:3443/fints/demo").is_ok());
        let refused = demo.connect("https://fints.example.com/").unwrap_err();
        assert_eq!(refused.kind, BankErrorKind::InvalidRequest);
    }

    #[test]
    fn plain_http_is_refused() {
        let error = HttpsConnector::Banks.connect("http://fints.example.com/").unwrap_err();
        assert_eq!(error.kind, BankErrorKind::InvalidRequest);
    }
}
