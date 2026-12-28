/* gate/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_banking::types::{AccountFetch, AccountRef, ConnectionRef, DateRange, FetchRequest, StatementsRequest};
use kontofux_core::plugin::{PluginSetting, PluginSettings};
use kontofux_core::{BackendState, BankAccount, ConnectionKind, Date, LinkDecision, Timestamp, TrustedKey};

use super::super::catalog::tests::verified;
use super::super::signature::Signer;
use super::super::{approve, Trust};
use super::*;

const LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";
const HOST: &str = "/usr/libexec/kontofux-plugin-host";

fn signer(byte: u8) -> Signer {
    Signer::Key { signer: SignerId::from_bytes([byte; 32]), key_id: [byte; 8] }
}

fn plugin_login(by: u8, user: &str) -> PluginLogin {
    PluginLogin {
        plugin: PluginId::new("example-card").unwrap(),
        signer: signer(by).id(),
        settings: PluginSettings::new([PluginSetting { key: "user".into(), value: user.into() }]).unwrap(),
    }
}

/// A database with "example-card" by signer 1 installed, approved,
/// switched on and allowed, and a connection through it with two linked
/// accounts; a FinTS connection with one.
struct World {
    database: Database,
    installed: Vec<VerifiedPlugin>,
    roots: TrustRoots,
    dev_mode: bool,
    host: Option<PathBuf>,
}

fn bank_account(reference: &str) -> BankAccount {
    BankAccount { backend_ref: Some(reference.into()), ..BankAccount::default() }
}

impl World {
    fn new() -> Self {
        let plugin = verified("example-card", "1.0.0", signer(1), Trust::Project);
        let mut database = Database::empty();
        approve(&mut database, &plugin, false).unwrap();
        database.set_plugins_allowed(true);
        let backend = plugin.manifest.id.backend_id();
        let kind = ConnectionKind::Plugin(plugin_login(1, "erika"));
        let card = database.add_bank_connection("Card".into(), kind, backend, Some(LOGIN.into()));
        let create = |name: &str| LinkDecision::Create { group: "Cards".into(), name: name.into() };
        let decisions = [(bank_account("gold"), create("Gold")), (bank_account("blue"), create("Blue"))];
        database.link_bank_accounts(card, &decisions).unwrap();
        let fints = ConnectionKind::FinTsPinTan(kontofux_core::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "erika".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let fints_backend = kontofux_core::BackendId::new("kontofux-fints").unwrap();
        let bank = database.add_bank_connection("Bank".into(), fints, fints_backend, Some("7".into()));
        database.link_bank_accounts(bank, &[(bank_account("giro"), create("Giro"))]).unwrap();
        World {
            database,
            installed: vec![plugin],
            roots: TrustRoots::of(vec![signer(1).id()]),
            dev_mode: false,
            host: Some(PathBuf::from(HOST)),
        }
    }

    fn context(&self) -> GateContext<'_> {
        GateContext {
            host: self.host.as_deref(),
            dev_mode: self.dev_mode,
            database: &self.database,
            installed: &self.installed,
            roots: &self.roots,
        }
    }

    fn gate(&self, request: &Request) -> Result<PluginLaunch, BankFailure> {
        let target = PluginTarget::of_request(request).unwrap_or_else(|| target(1));
        gate(request, &target, &self.context())
    }

    fn card(&self) -> &kontofux_core::BankConnection {
        self.database.bank_connections.iter().find(|connection| connection.name == "Card").unwrap()
    }

    /// How the request of the card connection names its linked account
    /// `reference`.
    fn account(&self, reference: &str) -> AccountRef {
        let card = self.card();
        let link = self
            .database
            .account_links
            .iter()
            .find(|link| link.connection_id == card.id && link.backend_ref.as_deref() == Some(reference))
            .unwrap();
        kontofux_banking_app::sync::account_ref(card, link)
    }

    fn fetch(&self, accounts: &[&str]) -> Request {
        fetch_of(connection(1, "erika"), accounts.iter().map(|reference| self.account(reference)).collect())
    }
}

fn target(by: u8) -> PluginTarget {
    PluginTarget { plugin: PluginId::new("example-card").unwrap(), signer: signer(by).id() }
}

fn connection(by: u8, user: &str) -> ConnectionRef {
    ConnectionRef { kind: ConnectionKind::Plugin(plugin_login(by, user)), backend_ref: Some(LOGIN.into()) }
}

fn account_fetch(account: AccountRef) -> AccountFetch {
    let range = DateRange { from: Date::new(2026, 1, 1).unwrap(), to: None };
    AccountFetch {
        account,
        balances: true,
        transactions: Some(range),
        holdings: false,
        pending_list: true,
        depot_movements: None,
    }
}

fn fetch_of(connection: ConnectionRef, accounts: Vec<AccountRef>) -> Request {
    let accounts = accounts.into_iter().map(account_fetch).collect();
    Request::FetchAccountData {
        connection,
        fetch: FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts,
            statements: vec![],
            movements_without_tan: false,
        },
    }
}

fn refresh() -> Request {
    Request::Setup(SetupRequest::RefreshAccounts { connection: connection(1, "erika") })
}

fn create(by: u8, reference: &str) -> Request {
    Request::Setup(SetupRequest::CreateLogin {
        name: "Card".into(),
        kind: ConnectionKind::Plugin(plugin_login(by, "max")),
        login: Some(reference.into()),
    })
}

const NEW_LOGIN: &str = "p1.BBECAwQFBgcICQoLDA0ODw";

/// Every request a plugin serves, of the card connection (or a new login).
fn served(world: &World) -> Vec<Request> {
    vec![world.fetch(&["gold", "blue"]), refresh(), create(1, NEW_LOGIN), Request::Capabilities]
}

#[test]
fn the_approved_enabled_bundle_runs_its_own_requests() {
    let world = World::new();
    for request in served(&world) {
        let launch = world.gate(&request).unwrap_or_else(|failure| panic!("{request:?}: {failure:?}"));
        assert_eq!(launch.host, PathBuf::from(HOST));
        assert_eq!(launch.bundle, world.installed[0]);
        assert_eq!(launch.approval.bundle_hash, world.installed[0].manifest_hash);
        assert!(!launch.dev_mode);
    }
}

/// Each condition fails closed with its own reason, for every request, a
/// setup's included: nothing starts.
#[test]
fn every_gate_fails_closed_for_every_request() {
    type Change = fn(&mut World);
    let cases: [(&str, Change, BankFailure); 9] = [
        ("no host", |w| w.host = None, BankFailure::NoPluginHost),
        ("plugins off", |w| w.database.set_plugins_allowed(false), BankFailure::PluginsOff),
        (
            "plugin off",
            |w| {
                w.database.set_plugin_enabled(&PluginId::new("example-card").unwrap(), false);
            },
            BankFailure::PluginOff,
        ),
        (
            "not approved",
            |w| {
                w.database.forget_plugin(&PluginId::new("example-card").unwrap());
            },
            BankFailure::PluginNeedsApproval,
        ),
        ("not installed", |w| w.installed.clear(), BankFailure::PluginMissing),
        (
            "only another signer's bundle installed",
            |w| w.installed = vec![verified("example-card", "1.0.0", signer(2), Trust::Project)],
            BankFailure::PluginMissing,
        ),
        ("another version installed", |w| w.installed[0].manifest_hash[0] ^= 1, BankFailure::PluginNeedsApproval),
        (
            "permissions differ from the approved ones",
            |w| w.installed[0].manifest.permissions.hosts.push("evil.example.net".into()),
            BankFailure::PluginNeedsApproval,
        ),
        ("the signer is no longer trusted", |w| w.roots = TrustRoots::default(), BankFailure::PluginNeedsApproval),
    ];
    for (case, change, expected) in cases {
        let mut world = World::new();
        change(&mut world);
        for request in served(&world) {
            assert_eq!(world.gate(&request).map(|_| ()), Err(expected.clone()), "{case}: {request:?}");
        }
    }
}

/// A connection set up with a forgotten signer's plugin never runs with
/// the newly approved one: it is to be set up again.
#[test]
fn a_connection_of_another_signer_is_to_be_set_up_again() {
    let mut world = World::new();
    world.database.forget_plugin(&PluginId::new("example-card").unwrap());
    let other = verified("example-card", "1.0.0", signer(2), Trust::Developer("Max".into()));
    world.database.trust_signer(TrustedKey { signer: signer(2).id(), name: "Max".into() });
    approve(&mut world.database, &other, false).unwrap();
    world.installed = vec![other];

    for request in [world.fetch(&["gold"]), refresh(), create(1, NEW_LOGIN)] {
        assert_eq!(world.gate(&request).map(|_| ()), Err(BankFailure::PluginSignerChanged), "{request:?}");
    }
    assert!(world.gate(&create(2, NEW_LOGIN)).is_ok(), "the new signer's own setup runs");
}

/// A distrusted developer key stops its approved plugins.
#[test]
fn a_distrusted_developer_stops_its_plugins() {
    let mut world = World::new();
    world.roots = TrustRoots::default();
    world.database.trust_signer(TrustedKey { signer: signer(1).id(), name: "Erika".into() });
    assert!(world.gate(&refresh()).is_ok());
    world.database.distrust_signer(&signer(1).id());
    assert_eq!(world.gate(&refresh()).map(|_| ()), Err(BankFailure::PluginNeedsApproval));
}

/// Plugins only read: whatever a plugin claims, orders, statements and
/// securities are refused before anything starts.
#[test]
fn plugins_only_read_accounts() {
    let world = World::new();
    let gold = world.account("gold");
    let mut with_statements = world.fetch(&["gold"]);
    if let Request::FetchAccountData { fetch, .. } = &mut with_statements {
        fetch.statements.push(gold.clone());
    }
    let mut with_holdings = world.fetch(&["gold"]);
    if let Request::FetchAccountData { fetch, .. } = &mut with_holdings {
        fetch.accounts[0].holdings = true;
    }
    let mut with_movements = world.fetch(&["gold"]);
    if let Request::FetchAccountData { fetch, .. } = &mut with_movements {
        fetch.accounts[0].depot_movements = Some(DateRange { from: Date::new(2026, 1, 1).unwrap(), to: None });
    }
    let refused = [
        with_statements,
        with_holdings,
        with_movements,
        Request::FetchStatements {
            connection: connection(1, "erika"),
            request: StatementsRequest { accounts: vec![gold.clone()] },
        },
        Request::ListStandingOrders { connection: connection(1, "erika"), account: gold.clone() },
        Request::ListScheduledTransfers { connection: connection(1, "erika"), account: gold },
        Request::Setup(SetupRequest::ActivateLogin { connection: connection(1, "erika") }),
        Request::Setup(SetupRequest::ReadLogin { connection: connection(1, "erika") }),
        Request::Setup(SetupRequest::ListTanMedia { connection: connection(1, "erika") }),
        Request::Setup(SetupRequest::SelectTanMethod { connection: connection(1, "erika"), method: 942, medium: None }),
        Request::Setup(SetupRequest::LookupBank { country: "DE".into(), bank_code: "12030000".into() }),
    ];
    for request in refused {
        assert_eq!(
            gate(&request, &target(1), &world.context()).map(|_| ()),
            Err(BankFailure::NotForPlugins),
            "{request:?}"
        );
    }
}

/// Demo plugins and unsigned bundles run only in dev mode.
#[test]
fn demo_and_unsigned_plugins_run_only_in_dev_mode() {
    let mut world = World::new();
    let demo = verified("demo-card", "1.0.0", Signer::Unsigned, Trust::Unsigned);
    approve(&mut world.database, &demo, true).unwrap();
    world.installed.push(demo.clone());
    let demo_target = PluginTarget { plugin: demo.manifest.id.clone(), signer: Signer::Unsigned.id() };
    let signed_demo = PluginTarget { plugin: PluginId::new("demo-signed").unwrap(), signer: signer(1).id() };
    let unsigned = PluginTarget { plugin: PluginId::new("example-card").unwrap(), signer: Signer::Unsigned.id() };
    for target in [&demo_target, &signed_demo, &unsigned] {
        assert_eq!(gate(&Request::Capabilities, target, &world.context()).map(|_| ()), Err(BankFailure::DemoOnly));
    }
    world.dev_mode = true;
    let launch = gate(&Request::Capabilities, &demo_target, &world.context()).unwrap();
    assert!(launch.dev_mode);
}

/// A request carries only its own connection's data: its stored
/// connection exactly, only that connection's accounts, and for a new
/// login a reference nothing has.
#[test]
fn a_request_carries_only_its_own_connections_data() {
    let world = World::new();
    assert!(world.gate(&world.fetch(&["gold"])).is_ok());

    // An account of the FinTS connection, or one of nobody.
    let giro = AccountRef { backend_ref: Some("giro".into()), ..AccountRef::default() };
    let stranger = AccountRef {
        backend_ref: Some("gold".into()),
        iban: Some("DE02120300000000202051".into()),
        ..AccountRef::default()
    };
    for account in [giro, stranger] {
        let request = fetch_of(connection(1, "erika"), vec![world.account("gold"), account.clone()]);
        assert!(matches!(world.gate(&request), Err(BankFailure::StateMismatch(_))), "{account:?}");
    }
    // A connection the database doesn't have like this.
    for other in [connection(1, "max"), ConnectionRef { backend_ref: Some(NEW_LOGIN.into()), ..connection(1, "erika") }]
    {
        let request = Request::Setup(SetupRequest::RefreshAccounts { connection: other.clone() });
        assert!(matches!(world.gate(&request), Err(BankFailure::StateMismatch(_))), "{other:?}");
    }
    // A new login under no reference, or one the app didn't choose (the
    // protocol refuses these too; the gate doesn't rely on it).
    for reference in [None, Some("7"), Some("p1.short")] {
        let request = Request::Setup(SetupRequest::CreateLogin {
            name: "Card".into(),
            kind: ConnectionKind::Plugin(plugin_login(1, "max")),
            login: reference.map(str::to_owned),
        });
        assert!(matches!(world.gate(&request), Err(BankFailure::StateMismatch(_))), "{reference:?}");
    }
    // A new login under a reference in use, by a connection or a state.
    assert!(matches!(world.gate(&create(1, LOGIN)), Err(BankFailure::StateMismatch(_))));
    let mut world = world;
    world.database.set_backend_state(BackendState {
        backend: kontofux_core::BackendId::new("plugin-other").unwrap(),
        login: NEW_LOGIN.into(),
        format: 1,
        data: vec![1],
        captured_at: Timestamp(0),
    });
    assert!(matches!(world.gate(&create(1, NEW_LOGIN)), Err(BankFailure::StateMismatch(_))));
}

/// Two connections of one plugin share nothing: each request names only
/// its own.
#[test]
fn two_connections_of_one_plugin_share_nothing() {
    let mut world = World::new();
    let backend = PluginId::new("example-card").unwrap().backend_id();
    let kind = ConnectionKind::Plugin(plugin_login(1, "max"));
    let second = world.database.add_bank_connection("Max".into(), kind, backend, Some(NEW_LOGIN.into()));
    let decision = LinkDecision::Create { group: "Cards".into(), name: "Max".into() };
    world.database.link_bank_accounts(second, &[(bank_account("max-gold"), decision)]).unwrap();
    let max =
        ConnectionRef { kind: ConnectionKind::Plugin(plugin_login(1, "max")), backend_ref: Some(NEW_LOGIN.into()) };
    let erikas = world.account("gold");
    assert!(matches!(world.gate(&fetch_of(max, vec![erikas])), Err(BankFailure::StateMismatch(_))));
}

#[test]
fn the_target_is_the_requests_own_plugin() {
    let world = World::new();
    let other = PluginTarget { plugin: PluginId::new("other").unwrap(), signer: signer(1).id() };
    assert!(matches!(gate(&refresh(), &other, &world.context()), Err(BankFailure::StateMismatch(_))));
    assert!(matches!(gate(&refresh(), &target(2), &world.context()), Err(BankFailure::StateMismatch(_))));
    let fints = Request::Setup(SetupRequest::RefreshAccounts {
        connection: ConnectionRef {
            kind: world.database.bank_connections[1].kind.clone(),
            backend_ref: Some("7".into()),
        },
    });
    assert_eq!(PluginTarget::of_request(&fints), None);
    assert!(matches!(gate(&fints, &target(1), &world.context()), Err(BankFailure::StateMismatch(_))));
    assert_eq!(PluginTarget::of_request(&refresh()), Some(target(1)));
    assert_eq!(PluginTarget::of_request(&create(2, NEW_LOGIN)), Some(target(2)));
    assert_eq!(PluginTarget::of_request(&Request::Capabilities), None);
}

/// The app chooses every new plugin login's reference, at random.
#[test]
fn new_login_refs_are_random_and_of_the_apps_form() {
    let first = new_login_ref().unwrap();
    let second = new_login_ref().unwrap();
    assert!(kontofux_core::plugin::is_plugin_login_ref(&first), "{first}");
    assert_ne!(first, second);
    let request = create_login_request("Card".into(), plugin_login(1, "erika")).unwrap();
    assert!(kontofux_banking::validate::Validate::validate(&request).is_ok());
    assert!(request.new_login_ref().is_some_and(kontofux_core::plugin::is_plugin_login_ref));
}

/// Outside dev mode the plugin host never gets the test server.
#[test]
fn the_test_server_reaches_the_plugin_host_only_in_dev_mode() {
    let vars = || {
        [
            ("KONTOFUX_LOG", "plugin=debug"),
            ("KONTOFUX_PLUGIN_TEST_SERVER", "127.0.0.1:8443"),
            ("KONTOFUX_PLUGIN_TEST_CA", "/tmp/ca.der"),
            ("LC_TIME", "de_DE.UTF-8"),
            ("HOME", "/home/erika"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("SSL_CERT_FILE", "/etc/ssl/evil.pem"),
        ]
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
    };
    let names = |dev_mode| -> Vec<String> {
        plugin_host_environment(vars(), dev_mode).into_iter().map(|(name, _)| name.into_string().unwrap()).collect()
    };
    assert_eq!(names(false), ["KONTOFUX_LOG", "LC_TIME"]);
    assert_eq!(names(true), ["KONTOFUX_LOG", "KONTOFUX_PLUGIN_TEST_SERVER", "KONTOFUX_PLUGIN_TEST_CA", "LC_TIME"]);
}

/// A login two stored connections name, or one recorded under another
/// backend than its plugin's, runs nothing (only a damaged file holds
/// either).
#[test]
fn a_connection_that_is_not_exactly_one_of_its_plugins_runs_nothing() {
    let mut twice = World::new();
    let kind = ConnectionKind::Plugin(plugin_login(1, "erika"));
    twice.database.bank_connections.push(kontofux_core::BankConnection { id: 99, ..twice.card().clone() });
    assert!(matches!(twice.gate(&refresh()), Err(BankFailure::StateMismatch(_))));

    let mut elsewhere = World::new();
    elsewhere.database.bank_connections.retain(|connection| connection.name != "Card");
    let fints = kontofux_core::BackendId::new("kontofux-fints").unwrap();
    elsewhere.database.add_bank_connection("Card".into(), kind, fints, Some(LOGIN.into()));
    assert!(matches!(elsewhere.gate(&refresh()), Err(BankFailure::StateMismatch(_))));
}

/// A plugin asks only what its kind and declared secret allow.
#[test]
fn a_plugin_asks_only_the_prompts_it_may() {
    use kontofux_banking::prompt::{CredentialPrompt, DecoupledPrompt, PayeeCheck, PayeeVerificationPrompt};
    use kontofux_banking::{SecretPrompt, TanChallenge, TanPrompt};
    use kontofux_core::plugin::{PluginCredentials, PluginKind};
    let password =
        Prompt::Secret(SecretPrompt { text: String::new(), min_len: 0, max_len: 64, numeric: false, login: None });
    let bundle = Prompt::Credential(CredentialPrompt { message: String::new(), login: LOGIN.into() });
    let code = Prompt::Tan(TanPrompt {
        text: String::new(),
        challenge: TanChallenge::Text,
        medium: None,
        payee_check: None,
        min_len: 0,
        max_len: 8,
        numeric: true,
        skippable: false,
    });
    let approval = Prompt::Decoupled(DecoupledPrompt {
        text: String::new(),
        polls_left: None,
        automatic: true,
        retry: false,
        payee_check: None,
        skippable: false,
    });
    let payee = Prompt::PayeeVerification(PayeeVerificationPrompt {
        bank_message: String::new(),
        check: PayeeCheck { result: None, detail: String::new() },
    });
    let mut permissions = World::new().installed[0].manifest.permissions.clone();
    let allowed = |permissions: &PluginPermissions| -> [bool; 5] {
        [&password, &bundle, &code, &approval, &payee].map(|prompt| prompt_permitted(permissions, prompt))
    };
    // A website plugin with a remembered password: never asked for it.
    assert_eq!(allowed(&permissions), [false, false, true, true, false]);
    permissions.kind = PluginKind::Aggregator;
    assert_eq!(allowed(&permissions), [true, false, true, true, false]);
    permissions.credentials = PluginCredentials::CredentialBundle;
    assert_eq!(allowed(&permissions), [false, true, true, true, false]);
    permissions.credentials = PluginCredentials::None;
    assert_eq!(allowed(&permissions), [false, false, true, true, false]);
}

/// A plugin may ask to open only a page its approval declares, and the
/// address opened is the approval's.
#[test]
fn only_a_declared_page_is_opened_at_the_approval_s_address() {
    use kontofux_banking::plugin::PluginLink;
    let link = |link| Prompt::OpenLink(kontofux_banking::LinkPrompt { link });
    let mut permissions = World::new().installed[0].manifest.permissions.clone();
    permissions.links.renew = None;
    permissions.links.revoke = Some("https://www.example.com/revoke".into());
    permissions.links.help = Some("https://www.example.com/help".into());

    assert!(!prompt_permitted(&permissions, &link(PluginLink::Renew)));
    assert!(prompt_permitted(&permissions, &link(PluginLink::Revoke)));
    assert_eq!(link_address(&permissions, PluginLink::Renew), None);
    assert_eq!(link_address(&permissions, PluginLink::Revoke), Some("https://www.example.com/revoke"));
    assert_eq!(link_address(&permissions, PluginLink::Help), Some("https://www.example.com/help"));
}

/// Only a website plugin opens the sign-in window, and only for a login
/// its approval declares.
#[test]
fn only_a_declared_login_of_a_website_plugin_opens_the_sign_in_window() {
    use kontofux_core::plugin::PluginKind;
    let sign_in = |login: &str| Prompt::SignIn(kontofux_banking::SignInPrompt { login: login.into() });
    let mut permissions = World::new().installed[0].manifest.permissions.clone();
    assert_eq!(permissions.kind, PluginKind::Website);
    assert!(prompt_permitted(&permissions, &sign_in("main")));
    assert!(!prompt_permitted(&permissions, &sign_in("other")));
    assert_eq!(declared_login(&permissions, "main").map(|login| login.id.as_str()), Some("main"));
    permissions.kind = PluginKind::Aggregator;
    assert!(!prompt_permitted(&permissions, &sign_in("main")));
    assert_eq!(declared_login(&permissions, "main"), None);
}

/// What the host is sent comes from the approval: its permissions and
/// signer, the approved bundle's version and the code read for it.
#[test]
fn the_plugin_s_grant_is_the_approval_s() {
    let world = World::new();
    let mut launch = world.gate(&refresh()).unwrap();
    let code = plugin_code(&launch, vec![1, 2, 3]);
    let permissions = &launch.approval.permissions;
    assert_eq!(code.plugin, launch.approval.plugin);
    assert_eq!(code.signer, launch.approval.signer);
    assert_eq!(code.version, launch.bundle.manifest.version);
    assert_eq!(code.grant.kind, permissions.kind);
    assert_eq!(code.grant.hosts, permissions.hosts);
    assert_eq!(code.grant.credentials, permissions.credentials);
    assert_eq!(code.code, vec![1, 2, 3]);
    assert!(kontofux_banking::validate::Validate::validate(&code).is_ok());

    // A host the bundle on disk names but the approval doesn't never
    // reaches the plugin host.
    launch.bundle.manifest.permissions.hosts.push("evil.example.com".into());
    launch.approval.permissions.links = kontofux_core::PluginLinks {
        renew: Some("https://example.com/renew".into()),
        revoke: None,
        help: Some("https://example.com/help".into()),
    };
    let code = plugin_code(&launch, vec![1]);
    assert!(!code.grant.hosts.contains(&"evil.example.com".to_owned()));
    use kontofux_banking::plugin::PluginLink;
    assert_eq!(code.grant.links, [PluginLink::Renew, PluginLink::Help]);
}

/// An approval changed or switched off after the gate, or its developer
/// distrusted, stops the operation before its plugin or request is sent.
#[test]
fn an_approval_is_checked_again_before_sending() {
    let mut world = World::new();
    let launch = world.gate(&refresh()).unwrap();
    let check = |world: &World, launch: &PluginLaunch| still_approved(&world.database, launch, &world.roots);
    assert_eq!(check(&world, &launch), Ok(()));
    world.database.set_plugins_allowed(false);
    assert_eq!(check(&world, &launch), Err(BankFailure::PluginsOff));
    world.database.set_plugins_allowed(true);
    world.database.set_plugin_enabled(&launch.approval.plugin, false);
    assert_eq!(check(&world, &launch), Err(BankFailure::PluginOff));
    world.database.set_plugin_enabled(&launch.approval.plugin, true);
    let changed = PluginLaunch {
        approval: PluginApproval { bundle_hash: [42; 32], ..launch.approval.clone() },
        ..launch.clone()
    };
    assert_eq!(check(&world, &changed), Err(BankFailure::PluginNeedsApproval));
    world.database.forget_plugin(&launch.approval.plugin);
    assert_eq!(check(&world, &launch), Err(BankFailure::PluginNeedsApproval));
}

#[test]
fn a_developer_distrusted_after_the_gate_stops_the_operation() {
    let mut world = World::new();
    world.roots = TrustRoots::default();
    world.database.trust_signer(TrustedKey { signer: signer(1).id(), name: "Erika".into() });
    let launch = world.gate(&refresh()).unwrap();
    assert_eq!(still_approved(&world.database, &launch, &world.roots), Ok(()));
    world.database.distrust_signer(&signer(1).id());
    assert_eq!(still_approved(&world.database, &launch, &world.roots), Err(BankFailure::PluginNeedsApproval));
}
