/* worlds.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Plugins keep working with every new Kontofux: each released world of
//! the plugin interface stays exactly as it was released (its files are
//! pinned here), the host serves every one of them, and each world's
//! compatibility plugin (`tests/worlds/<version>/plugin.wasm`, built once
//! for that world and kept, see `tests/worlds/README.md`) runs against
//! this host: if a change breaks plugins built for a released world, these
//! tests fail. A later world than the host knows is refused when linked.

mod common;

use std::path::{Path, PathBuf};

use kontofux_banking::log_forward::LogFilter;
use kontofux_banking::plugin::{PluginApi, PLUGIN_API};
use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{AccountFetch, DateRange, FetchRequest};
use kontofux_banking::{
    AccountRef, Answer, BankBackend, BankError, BankErrorKind, ConnectionRef, Event, Operation, Progress, Prompt,
    Secret, SetupRequest, SetupResponse, SignInAnswer,
};
use kontofux_model::extras::{keys, ExactAmount};
use kontofux_model::plugin::PluginSetting;
use kontofux_model::{AccountType, ConnectionKind, Currency, Date, Money, PluginKind, PluginLogin, PluginSettings};
use kontofux_plugin_host::egress::{self, Destination, Resolve};
use kontofux_plugin_host::world::WORLDS;
use kontofux_plugin_host::{HostConfig, PluginBackend, PluginRuntime, RuntimeLimits};
use sha2::{Digest, Sha256};

use common::{code, plugin_id, signer, TestServer};

/// Every file of every released world, by its path below `plugin-api/wit`,
/// with its SHA-256. A released world never changes: a change to the
/// interface is a new world in a folder of its own (docs/development.md,
/// "Changing the plugin interface"). Until Kontofux 0.0.8 is released, 1.0
/// may still change: then its pin changes and its plugin is built again.
const RELEASED: &[(&str, &str)] =
    &[("1.0/plugin.wit", "2cbe848902912cfb0948d1d760996381c3f70fe72f3e1627dae74237d2c67458")];

/// Each released world's compatibility plugin, with its SHA-256: built once
/// and never again (`tests/worlds/README.md`), so a plugin that changed is
/// no longer the one that stands for its world's plugins.
const PLUGINS: &[(&str, &str)] = &[("1.0", "1aaaf32dda6c6a0f4d6f02223e8ae507db512459402a39fd050cb762738246af")];

/// The app's choice of the new login's reference.
const LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

fn repository() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The files below `directory`, by their path relative to `root`.
fn files(root: &Path, directory: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(root, &path, found);
        } else {
            found.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

#[test]
fn released_worlds_never_change() {
    let root = repository().join("plugin-api/wit");
    let mut found = Vec::new();
    files(&root, &root, &mut found);
    found.sort();
    let mut pinned: Vec<String> = RELEASED.iter().map(|(path, _)| (*path).to_owned()).collect();
    pinned.sort();
    assert_eq!(found, pinned, "every file of a released world, and nothing else, is pinned");
    for (path, pin) in RELEASED {
        let hash = sha256(&std::fs::read(root.join(path)).unwrap());
        assert_eq!(&hash, pin, "{path} changed: a released world never does; add a new world instead");
    }
}

/// The host serves every released world: each folder is one of its
/// worlds, every minor of its newest major is there, the newest is the
/// one this build names, and each has its compatibility plugin.
#[test]
fn every_released_world_is_served_and_has_its_plugin() {
    let folders: Vec<String> = {
        let mut names: Vec<String> =
            RELEASED.iter().map(|(path, _)| path.split('/').next().unwrap().to_owned()).collect();
        names.dedup();
        names
    };
    let served: Vec<String> = WORLDS.iter().map(|world| world.api.to_string()).collect();
    assert_eq!(folders, served);
    assert_eq!(WORLDS.last().unwrap().api, PLUGIN_API);
    let newest_major: Vec<u16> =
        WORLDS.iter().filter(|world| world.api.major == PLUGIN_API.major).map(|world| world.api.minor).collect();
    assert_eq!(newest_major, (0..=PLUGIN_API.minor).collect::<Vec<_>>(), "no minor left out");
    for world in WORLDS {
        let plugin = load(fixture(world.api), PluginKind::Aggregator, world.api)
            .unwrap_or_else(|e| panic!("the plugin of {} doesn't run: {e}", world.api));
        drop(plugin);
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn each_world_s_plugin_is_the_one_built_for_it() {
    let pinned: Vec<String> = PLUGINS.iter().map(|(world, _)| (*world).to_owned()).collect();
    let served: Vec<String> = WORLDS.iter().map(|world| world.api.to_string()).collect();
    assert_eq!(pinned, served, "every world has its plugin pinned");
    for (world, pin) in PLUGINS {
        let api = PluginApi::parse(world).unwrap();
        assert_eq!(&sha256(&fixture(api)), pin, "the plugin of {world} changed: it is never built again");
    }
}

/// Each world's plugin imports every WASI interface the host provides and
/// every interface of its world, so a change of the host that breaks one of
/// them for released plugins fails here.
#[test]
fn each_world_s_plugin_imports_every_interface_the_host_provides() {
    let engine = wasmtime::Engine::default();
    for world in WORLDS {
        let component = wasmtime::component::Component::new(&engine, fixture(world.api)).unwrap();
        let imported: Vec<String> = component
            .component_type()
            .imports(&engine)
            .map(|(name, _)| name.split('@').next().unwrap_or_default().to_owned())
            .collect();
        for provided in kontofux_plugin_host::wasi::PROVIDED {
            assert!(imported.iter().any(|name| name == provided), "the plugin of {} lacks {provided}", world.api);
        }
        for plugin_interface in world.imports {
            let name = format!("kontofux:plugin/{plugin_interface}");
            assert!(imported.contains(&name), "the plugin of {} lacks {name}", world.api);
        }
    }
}

fn fixture(api: PluginApi) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/worlds/{api}/plugin.wasm"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Answers every name with no address: nothing is reached but the test
/// server.
struct Nowhere;

impl Resolve for Nowhere {
    fn resolve(&self, _host: &str) -> std::io::Result<Vec<std::net::IpAddr>> {
        Ok(vec![])
    }
}

fn load_to(wasm: Vec<u8>, kind: PluginKind, api: PluginApi, destination: Destination) -> Result<PluginBackend, String> {
    let config = HostConfig {
        limits: RuntimeLimits::default(),
        http: egress::Limits::default(),
        destination,
        resolver: Box::new(|| Box::new(Nowhere)),
        today: Date::new(2026, 12, 19).unwrap(),
        locale: "de-DE".into(),
        log_filter: LogFilter::from_spec(None).0,
        tap: None,
        extras: kontofux_plugin_host::extras::LeftOut::Logged,
    };
    let code = kontofux_banking::plugin::PluginCode { api, ..code(kind, wasm) };
    PluginRuntime::load(code, config).map(PluginBackend::new)
}

fn load(wasm: Vec<u8>, kind: PluginKind, api: PluginApi) -> Result<PluginBackend, String> {
    load_to(wasm, kind, api, Destination::Offline)
}

/// The 1.0 plugin, as an aggregator or a website plugin.
fn plugin_1_0(kind: PluginKind) -> PluginBackend {
    load(fixture(PluginApi { major: 1, minor: 0 }), kind, PluginApi { major: 1, minor: 0 }).unwrap()
}

fn kind(settings: &[(&str, &str)]) -> ConnectionKind {
    let settings = settings.iter().map(|(key, value)| PluginSetting { key: (*key).into(), value: (*value).into() });
    ConnectionKind::Plugin(PluginLogin {
        plugin: plugin_id(),
        signer: signer(),
        settings: PluginSettings::new(settings).unwrap(),
    })
}

fn op(script: &ScriptedInteraction) -> Operation {
    Operation::new(plugin_id().backend_id(), Box::new(script.clone()), None)
}

/// Runs a setup with these settings: its state's text (format 1 if it
/// succeeded, 99 with the plugin's report), or its error.
fn setup(
    backend: &mut PluginBackend,
    script: &ScriptedInteraction,
    settings: &[(&str, &str)],
) -> Result<String, BankError> {
    let operation = op(script);
    let request = SetupRequest::CreateLogin { name: "Test".into(), kind: kind(settings), login: Some(LOGIN.into()) };
    let result = backend.setup(&operation, &request);
    let state = operation.backend_state();
    match (result, state) {
        (Ok(SetupResponse::Login(login)), Some(state)) if state.format == 1 => {
            assert_eq!(login.backend_ref, LOGIN);
            Ok(String::from_utf8(state.data).unwrap())
        }
        (Err(error), Some(state)) if state.format == 99 && error.detail == "the plugin failed" => {
            Ok(String::from_utf8(state.data).unwrap())
        }
        (Err(error), _) => Err(error),
        (Ok(response), state) => panic!("{response:?} {state:?}"),
    }
}

#[test]
fn the_1_0_plugin_uses_the_host_s_functions() {
    let mut backend = plugin_1_0(PluginKind::Aggregator);
    let script = ScriptedInteraction::new();
    let found = setup(&mut backend, &script, &[("scenario", "host")]).unwrap();
    assert_eq!(found, "today=2026-12-19 locale=de-DE cancelled=false before=None");
    let events = script.events();
    assert!(events.contains(&Event::Progress(Progress::LoggingIn)), "{events:?}");
    assert!(events.contains(&Event::ConsentExpires { until: Date::new(2026, 12, 30).unwrap() }), "{events:?}");
    let described = setup(&mut backend, &script, &[("scenario", "describe")]).unwrap();
    assert_eq!(described, "PluginKind::Aggregator 5 true Some(400)");
}

/// What the standard library takes from WASI, and the interfaces it
/// doesn't import itself, all as the host provides them.
#[test]
fn the_1_0_plugin_gets_what_the_standard_library_needs() {
    let mut backend = plugin_1_0(PluginKind::Aggregator);
    let found = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "wasi")]).unwrap();
    assert_eq!(
        found,
        "wall=Ok(true) monotonic=true hashed=1 stdin-empty=Ok(true) stdout=true stderr=true args=0 vars=0 \
         clock=true ready=true random=true insecure=true"
    );
}

#[test]
fn the_1_0_plugin_asks_in_every_kind() {
    let mut backend = plugin_1_0(PluginKind::Aggregator);
    let script = ScriptedInteraction::new();
    script.answer(Answer::Credential(Secret::new("bundle-1234".into())));
    script.answer(Answer::Secret(Secret::new("123456".into())));
    script.answer(Answer::CheckNow);
    script.answer(Answer::Approved);
    let found = setup(&mut backend, &script, &[("scenario", "prompts")]).unwrap();
    // A sign-in is refused to an aggregator, without asking.
    let refused =
        "Err(LoginError { code: 3, name: \"refused\", message: \"A certificate error or an undeclared host.\" })";
    assert_eq!(found, format!("Ok(11) Err(PromptError::NotAllowed) Ok(6) Ok(()) Ok(()) {refused}"));
    let prompts = script.prompts();
    assert!(
        matches!(prompts[..], [Prompt::Credential(_), Prompt::Tan(_), Prompt::Decoupled(_), Prompt::OpenLink(_)]),
        "{prompts:?}"
    );
    assert!(script.events().contains(&Event::PinChecked { login: LOGIN.into(), accepted: true }));
}

#[test]
fn the_1_0_plugin_signs_in_through_the_window() {
    let mut backend = plugin_1_0(PluginKind::Website);
    let script = ScriptedInteraction::new();
    let cookie = kontofux_banking::sign_in::Cookie {
        name: "session".into(),
        value: "session-value-0123456789".into(),
        domain: "api.example.com".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: Some(1_800_000_000),
    };
    let hosts: Vec<String> = common::HOSTS.iter().map(|host| (*host).to_owned()).collect();
    let cookies = kontofux_banking::sign_in::Cookies::for_hosts(vec![cookie], &hosts).unwrap();
    script.answer(Answer::SignIn(SignInAnswer::SignedIn(cookies)));
    let found = setup(&mut backend, &script, &[("scenario", "sign-in")]).unwrap();
    assert_eq!(found, "session@api.example.com/ true true Some(1800000000)");
}

#[test]
fn the_1_0_plugin_reaches_its_hosts() {
    let server = TestServer::start();
    let destination = Destination::TestServer { address: server.address, ca: server.authority.root() };
    let api = PluginApi { major: 1, minor: 0 };
    let mut backend = load_to(fixture(api), PluginKind::Aggregator, api, destination).unwrap();
    let found = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "http")]).unwrap();
    assert_eq!(found, "200 echoed=true headers=true");
}

fn connection() -> ConnectionRef {
    ConnectionRef { kind: kind(&[]), backend_ref: Some(LOGIN.into()) }
}

#[test]
fn the_1_0_plugin_s_accounts_and_data_arrive_whole() {
    let mut backend = plugin_1_0(PluginKind::Aggregator);
    let script = ScriptedInteraction::new();
    let refresh = SetupRequest::RefreshAccounts { connection: connection() };
    let SetupResponse::Accounts(accounts) = backend.setup(&op(&script), &refresh).unwrap() else {
        panic!("no accounts")
    };
    let [card, plain] = &accounts[..] else { panic!("{accounts:?}") };
    assert_eq!(card.reference.backend_ref.as_deref(), Some("card-1"));
    assert_eq!(card.reference.iban.as_deref(), Some("DE02120300000000202051"));
    assert_eq!(card.reference.account_number.as_deref(), Some("202051"));
    assert_eq!(card.bic.as_deref(), Some("BYLADEM1001"));
    assert_eq!((card.name.as_deref(), card.owner.as_deref()), (Some("Fixture Card"), Some("Erika Mustermann")));
    assert_eq!((card.currency, card.account_type), (Some(Currency::EUR), Some(AccountType::CreditCard)));
    assert_eq!((plain.reference.iban.as_ref(), plain.name.as_ref(), plain.account_type), (None, None, None));

    let account = |reference: &str| AccountFetch {
        account: AccountRef { backend_ref: Some(reference.into()), ..AccountRef::default() },
        balances: true,
        transactions: Some(DateRange { from: Date::new(2026, 12, 1).unwrap(), to: None }),
        holdings: false,
        pending_list: true,
        depot_movements: None,
    };
    let fetch = FetchRequest {
        held_orders: vec![],
        accounts: vec![account("card-1"), account("gone")],
        statements: vec![],
        movements_without_tan: false,
    };
    let data = backend.fetch_account_data(&op(&script), &connection(), &fetch).unwrap();
    assert!(data.answers(&fetch));
    let card = data.accounts[0].outcome.as_ref().unwrap();
    assert_eq!(card.booked_balance.as_ref().unwrap().amount.minor(), -5410);
    assert_eq!(card.booked_balance.as_ref().unwrap().date, Date::new(2026, 12, 18));
    assert_eq!(card.available_balance.as_ref().unwrap().amount.minor(), 94590);
    assert_eq!(card.read_range, Some(DateRange { from: Date::new(2026, 12, 1).unwrap(), to: None }));
    assert!(!card.incomplete);
    let eur = Currency::new("EUR").unwrap();
    let details = &card.balance_details;
    assert_eq!(details.get(keys::CREDIT_LINE), ExactAmount::of(Money::from_minor(500_000, eur)));
    assert_eq!(details.get(keys::PENDING_BALANCE), ExactAmount::of(Money::from_minor(-1_200, eur)));
    assert_eq!(details.get(keys::DUE_DATE), Date::new(2027, 1, 15));
    let [booked, pending] = &card.transactions.as_ref().unwrap()[..] else { panic!("{:?}", card.transactions) };
    assert_eq!((booked.booking_date, booked.value_date), (Date::new(2026, 12, 3).unwrap(), Date::new(2026, 12, 2)));
    assert_eq!(booked.amount.minor(), -5410);
    assert_eq!(booked.counterparty_name.as_deref(), Some("Example Shop"));
    assert_eq!(booked.counterparty_iban.as_deref(), Some("DE89370400440532013000"));
    assert_eq!(booked.counterparty_bic.as_deref(), Some("COBADEFFXXX"));
    assert_eq!(booked.purpose, "Order 4711");
    assert_eq!(booked.end_to_end_reference.as_deref(), Some("E2E-4711"));
    assert_eq!(
        (booked.mandate_reference.as_deref(), booked.creditor_id.as_deref()),
        (Some("MANDATE-1"), Some("DE98ZZZ09999999999"))
    );
    assert_eq!(booked.booking_text.as_deref(), Some("Card payment"));
    assert_eq!(booked.bank_ref.as_deref(), Some("booking-1"));
    assert_eq!(booked.extras.text(keys::CARD_HOLDER), Some("Erika Mustermann"));
    assert_eq!(booked.extras.text(keys::ULTIMATE_PARTY), Some("Example Marketplace"));
    assert_eq!(booked.extras.text(keys::CARD_NUMBER), Some("4111 11** **** 1111"));
    assert_eq!(booked.extras.text(keys::TERMINAL_NAME), Some("Example Shop Terminal 3"));
    assert_eq!(booked.extras.text(keys::UETR), Some("123e4567-e89b-12d3-a456-426614174000"));
    assert_eq!(booked.extras.get(keys::CHARGES), ExactAmount::of(Money::from_minor(150, eur)));
    assert!(pending.extras.is_empty());
    let original = booked.extras.get(keys::ORIGINAL_AMOUNT).unwrap();
    assert_eq!(original, ExactAmount::of(Money::from_minor(6000, Currency::new("USD").unwrap())).unwrap());
    assert!(!pending.status.is_booked() && pending.bank_ref.is_none(), "{pending:?}");
    assert_eq!(data.accounts[1].outcome.as_ref().unwrap_err().kind, BankErrorKind::NotFound);
}

#[test]
fn the_1_0_plugin_s_errors_keep_their_meaning() {
    let mut backend = plugin_1_0(PluginKind::Aggregator);
    for (error, kind) in [
        ("outdated", BankErrorKind::PluginOutdated),
        ("human-check", BankErrorKind::HumanCheckRequired),
        ("consent", BankErrorKind::ConsentExpired),
        ("rate", BankErrorKind::RateLimited),
        ("unavailable", BankErrorKind::ServiceUnavailable),
        ("credentials", BankErrorKind::BadCredentials),
        ("blocked", BankErrorKind::AccessBlocked),
        ("network", BankErrorKind::Network),
        ("cancelled", BankErrorKind::Cancelled),
        ("not-found", BankErrorKind::NotFound),
        ("something else", BankErrorKind::Backend),
    ] {
        let failure = setup(&mut backend, &ScriptedInteraction::new(), &[("scenario", "error"), ("error", error)]);
        assert_eq!(failure.unwrap_err().kind, kind, "{error}");
    }
}

/// The plugin with its plugin interface's version `@1.0.0` replaced by
/// `version` (as long): a component built for that world.
fn renamed(version: &str) -> Vec<u8> {
    let (from, to) = (b"@1.0.0".as_slice(), format!("@{version}").into_bytes());
    assert_eq!(to.len(), from.len());
    let mut wasm = fixture(PluginApi { major: 1, minor: 0 });
    let mut replaced = 0;
    let mut at = 0;
    while let Some(found) = wasm[at..].windows(from.len()).position(|window| window == from) {
        wasm[at + found..at + found + from.len()].copy_from_slice(&to);
        at += found + from.len();
        replaced += 1;
    }
    assert!(replaced >= 5, "every plugin interface it names: {replaced}");
    wasm
}

/// A plugin of a later world, or one built for the interface's test
/// versions before 1.0, is refused before it runs, whatever its manifest
/// says, even though wasmtime would link its imports by name.
#[test]
fn a_plugin_of_a_later_or_unreleased_world_is_refused_when_linked() {
    for (version, api) in [("1.1.0", (1, 1)), ("2.0.0", (2, 0))] {
        let api = PluginApi { major: api.0, minor: api.1 };
        let Err(error) = load(renamed(version), PluginKind::Aggregator, api) else { panic!("{version} loaded") };
        assert!(error.contains(version) && error.ends_with("needs a newer Kontofux"), "{version}: {error}");
    }
    let Err(error) = load(renamed("0.1.0"), PluginKind::Aggregator, PluginApi { major: 0, minor: 1 }) else {
        panic!("0.1.0 loaded")
    };
    assert!(error.contains("0.1.0") && error.ends_with("which Kontofux doesn't run"), "{error}");
}

/// The code runs only as the world its manifest names: a manifest can't
/// claim an older world than its code is built for.
#[test]
fn a_plugin_runs_only_as_the_world_its_manifest_names() {
    let api = PluginApi { major: 1, minor: 1 };
    let Err(error) = load(fixture(PluginApi { major: 1, minor: 0 }), PluginKind::Aggregator, api) else {
        panic!("loaded")
    };
    assert_eq!(error, "the plugin is built for the plugin interface 1.0.0, but its manifest says 1.1");
    // Checked first: a later world's plugin whose manifest names this
    // Kontofux's world is refused for that, not as needing a newer one.
    for version in ["1.1.0", "2.0.0", "1.0.1", "0.1.0"] {
        let Err(error) = load(renamed(version), PluginKind::Aggregator, PLUGIN_API) else { panic!("{version} loaded") };
        assert_eq!(error, format!("the plugin is built for the plugin interface {version}, but its manifest says 1.0"));
    }
}
