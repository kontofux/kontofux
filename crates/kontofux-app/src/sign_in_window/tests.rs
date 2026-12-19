/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_banking::sign_in::Cookie;
use kontofux_core::plugin::PluginSetting;

use super::*;
use crate::plugins::manifest::{parse, tests::website};

const CODE: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn manifest() -> Manifest {
    parse(website("example-card", "1.0.0", CODE).as_bytes()).unwrap()
}

fn settings(user: &str) -> PluginSettings {
    PluginSettings::new([PluginSetting { key: "user".into(), value: user.into() }]).unwrap()
}

fn id(text: &str) -> PluginId {
    PluginId::new(text).unwrap()
}

fn test_server(address: &str, ca: &[u8]) -> Option<TestServer> {
    Some(TestServer { address: address.into(), ca: ca.to_vec() })
}

#[test]
fn only_outside_dev_mode_the_real_website_is_reached() {
    let card = id("example-card");
    assert_eq!(network(&card, false, None), Ok((WindowNetwork::Live, SignInTrust::System)));
    // A test server named outside dev mode is never used.
    assert_eq!(network(&card, false, test_server("127.0.0.1:4443", b"ca")).unwrap().0, WindowNetwork::Live);
    assert_eq!(network(&id("demo-website"), false, None), Err(NoWindow::DemoOutsideDevMode));
}

#[test]
fn dev_mode_reaches_only_the_demo_page_or_the_test_server() {
    assert_eq!(network(&id("demo-website"), true, None), Ok((WindowNetwork::Demo, SignInTrust::System)));
    let card = id("example-card");
    assert_eq!(network(&card, true, None), Err(NoWindow::DevModeHasNoWebsite));
    assert_eq!(
        network(&card, true, test_server("127.0.0.1:4443", b"ca")),
        Ok((WindowNetwork::TestServer { port: 4443, ca: b"ca".to_vec() }, SignInTrust::TestServer))
    );
    for address in ["192.0.2.1:4443", "127.0.0.1:0", "[::1]:4443", "localhost:4443", "127.0.0.2:4443", "x"] {
        assert_eq!(network(&card, true, test_server(address, b"ca")), Err(NoWindow::BadTestServer), "{address}");
    }
    assert_eq!(network(&card, true, test_server("127.0.0.1:4443", b"")), Err(NoWindow::BadTestServer));
    let big = vec![0; MAX_TEST_CA_LEN + 1];
    assert_eq!(network(&card, true, test_server("127.0.0.1:4443", &big)), Err(NoWindow::BadTestServer));
}

#[test]
fn the_test_server_comes_from_both_variables() {
    let var = |name: &str| match name {
        "KONTOFUX_PLUGIN_TEST_SERVER" => Some("127.0.0.1:4443".to_owned()),
        "KONTOFUX_PLUGIN_TEST_CA" => Some("/tmp/ca.der".to_owned()),
        _ => None,
    };
    let server = super::test_server(var, |path| (path == "/tmp/ca.der").then(|| b"der".to_vec()));
    assert_eq!(server, test_server("127.0.0.1:4443", b"der"));
    assert_eq!(super::test_server(|_| None, |_| Some(vec![1])), None);
    assert_eq!(super::test_server(var, |_| None), None, "an unreadable authority");
}

#[test]
fn the_request_comes_from_the_approved_manifest_and_the_connection() {
    let manifest = manifest();
    let settings = settings("erika");
    let source = SignInSource { permissions: &manifest.permissions, manifest: &manifest, settings: &settings };

    let request =
        window_request(&source, "main", Some(Secret::new("pw".into())), WindowNetwork::Live, texts(None, "Card"))
            .unwrap();

    assert_eq!(request.start, "https://login.example.com/de/");
    assert_eq!(request.success, "https://api.example.com/overview");
    assert_eq!(request.fill.page, "https://login.example.com/de/");
    assert_eq!((request.fill.username.as_str(), request.fill.password.as_str()), ("#user", "input[type=password]"));
    assert_eq!(request.hosts, ["api.example.com"]);
    assert_eq!(request.login_hosts, ["login.example.com"]);
    assert_eq!(request.username.as_deref(), Some("erika"));
    assert_eq!(request.password.as_ref().map(Secret::expose), Some("pw"));
    assert_eq!(request.timeout_secs, MAX_SIGN_IN_SECS);
    assert!(request.shown);
}

#[test]
fn an_undeclared_login_or_a_manifest_unlike_the_approval_opens_nothing() {
    let manifest = manifest();
    let settings = settings("erika");
    let source = SignInSource { permissions: &manifest.permissions, manifest: &manifest, settings: &settings };
    let request = |source: &SignInSource<'_>, login: &str| {
        window_request(source, login, None, WindowNetwork::Live, texts(None, "Card")).map(|_| ())
    };
    assert_eq!(request(&source, "other"), Err(NoWindow::NotDeclared));

    let mut moved = manifest.permissions.clone();
    moved.logins[0].start = "https://login.example.com/other/".into();
    let changed = SignInSource { permissions: &moved, ..source };
    assert_eq!(request(&changed, "main"), Err(NoWindow::NotDeclared));

    let mut more_hosts = manifest.permissions.clone();
    more_hosts.hosts.push("evil.example.net".into());
    assert_eq!(request(&SignInSource { permissions: &more_hosts, ..source }, "main"), Err(NoWindow::NotDeclared));

    let mut aggregator = manifest.permissions.clone();
    aggregator.kind = kontofux_core::plugin::PluginKind::Aggregator;
    assert_eq!(request(&SignInSource { permissions: &aggregator, ..source }, "main"), Err(NoWindow::NotDeclared));
}

#[test]
fn the_window_names_the_connection_and_the_plugin() {
    assert_eq!(texts(Some("Gold Card"), "Amex DE").title, "Sign In to “Gold Card” (Plugin “Amex DE”)");
    assert_eq!(texts(Some("  "), "Amex DE").title, "Sign In (Plugin “Amex DE”)");
    assert!(!texts(Some("a\nb"), "Amex DE").title.contains('\n'));
    // A name holding a placeholder stays as it is.
    assert_eq!(texts(Some("{plugin}"), "Amex DE").title, "Sign In to “{plugin}” (Plugin “Amex DE”)");
    assert_eq!(texts(Some("Card"), "{connection}").title, "Sign In to “Card” (Plugin “{connection}”)");
}

fn cookie(name: &str, domain: &str) -> Cookie {
    Cookie {
        name: name.into(),
        value: "value-0123456789".into(),
        domain: domain.into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    }
}

#[test]
fn the_plugin_gets_only_its_hosts_cookies_and_why_a_sign_in_ended() {
    let hosts = ["api.example.com".to_owned()];
    let all = |cookies| Cookies::for_hosts(cookies, &["api.example.com".to_owned(), "login.example.com".into()]);
    let reply = WindowReply::SignedIn {
        cookies: all(vec![cookie("session", "api.example.com"), cookie("login", "login.example.com")]).unwrap(),
        fields_missing: true,
        password_worked: true,
    };
    let signed_in = outcome(Some(reply), &hosts);
    assert!(signed_in.signed_in && signed_in.page_changed && signed_in.password_worked);
    match signed_in.answer {
        Answer::SignIn(SignInAnswer::SignedIn(cookies)) => {
            let names: Vec<&str> = cookies.as_slice().iter().map(|cookie| cookie.name.as_str()).collect();
            assert_eq!(names, ["session"]);
        }
        other => panic!("{other:?}"),
    }

    let ended = |end, fields_missing| outcome(Some(WindowReply::Ended { end, fields_missing }), &hosts);
    assert_eq!(ended(WindowEnd::Cancelled, false).answer, Answer::Cancel);
    assert_eq!(
        ended(WindowEnd::Cancelled, true),
        Outcome { answer: Answer::Cancel, signed_in: false, password_worked: false, page_changed: true }
    );
    assert_eq!(ended(WindowEnd::TimedOut, false).answer, Answer::SignIn(SignInAnswer::TimedOut));
    assert_eq!(ended(WindowEnd::TimedOut, true).answer, Answer::SignIn(SignInAnswer::PageChanged));
    assert_eq!(ended(WindowEnd::Refused, false).answer, Answer::SignIn(SignInAnswer::Refused));
    assert_eq!(ended(WindowEnd::Unavailable, false).answer, Answer::SignIn(SignInAnswer::Unavailable));
    assert_eq!(outcome(None, &hosts).answer, Answer::SignIn(SignInAnswer::Unavailable));
}

#[test]
fn the_changed_page_is_told_in_the_plugin_s_name() {
    let (heading, body) = page_changed_texts("Amex DE");
    assert_eq!(heading, "Sign-In Page Changed");
    assert!(body.contains("“Amex DE”"));
}

/// The window's verdict on the filled-in password reaches the app through
/// its reply frame: an edited (or refused) password arrives as not worked.
#[test]
fn the_window_s_password_verdict_survives_the_frame() {
    use kontofux_banking::framing::{decode_message, encode_message, HEADER_LEN};
    let hosts = ["api.example.com".to_owned()];
    for worked in [false, true] {
        let reply = WindowReply::SignedIn {
            cookies: Cookies::for_hosts(vec![cookie("session", "api.example.com")], &hosts).unwrap(),
            fields_missing: false,
            password_worked: worked,
        };
        let frame = encode_message(&reply).unwrap();
        let decoded: WindowReply = decode_message(&frame[HEADER_LEN..]).unwrap();
        assert_eq!(outcome(Some(decoded), &hosts).password_worked, worked);
    }
}
