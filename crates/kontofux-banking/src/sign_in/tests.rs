/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::framing::{decode_message, encode_message, HEADER_LEN};

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn cookie(name: &str, domain: &str) -> Cookie {
    Cookie {
        name: name.into(),
        value: format!("value-of-{name}"),
        domain: domain.into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    }
}

fn changed(mut cookie: Cookie, change: impl FnOnce(&mut Cookie)) -> Cookie {
    change(&mut cookie);
    cookie
}

fn request() -> WindowRequest {
    WindowRequest {
        texts: WindowTexts {
            title: "Sign In to Gold Card".into(),
            cancel: "Cancel".into(),
            blocked: "A page outside the sign-in was stopped.".into(),
        },
        start: "https://login.bank.test/signin".into(),
        success: "https://api.bank.test/overview".into(),
        fill: Fill {
            page: "https://login.bank.test/signin".into(),
            username: "#user".into(),
            password: "#pass".into(),
        },
        hosts: names(&["api.bank.test"]),
        login_hosts: names(&["login.bank.test"]),
        username: Some("erika".into()),
        password: Some(Secret::new("pass word".into())),
        network: WindowNetwork::Live,
        timeout_secs: MAX_SIGN_IN_SECS,
        shown: true,
    }
}

#[test]
fn an_address_s_host_is_an_exact_name_on_port_443() {
    for (url, host) in [
        ("https://login.bank.test/", Some("login.bank.test")),
        ("https://login.bank.test", Some("login.bank.test")),
        ("https://login.bank.test:443/x?y#z", Some("login.bank.test")),
        ("https://login.bank.test?q", Some("login.bank.test")),
        ("https://login.bank.test#f", Some("login.bank.test")),
        ("http://login.bank.test/", None),
        ("https://login.bank.test:8443/", None),
        ("https://login.bank.test:443:443/", None),
        ("https://user@login.bank.test/", None),
        ("https://evil.test@login.bank.test/", None),
        ("https://Login.bank.test/", None),
        ("https://127.0.0.1/", None),
        ("https://[::1]/", None),
        ("https://login.bank.test./", None),
        ("https://*.bank.test/", None),
        ("https://login%2ebank.test/", None),
        ("https:/login.bank.test/", None),
        ("HTTPS://login.bank.test/", None),
        ("about:blank", None),
        ("data:text/html,x", None),
        ("", None),
    ] {
        assert_eq!(https_host(url), host, "{url}");
    }
}

#[test]
fn only_declared_hosts_count() {
    let (hosts, login_hosts) = (names(&["api.bank.test"]), names(&["login.bank.test"]));
    assert!(on_declared_host("https://api.bank.test/x", &hosts, &login_hosts));
    assert!(on_declared_host("https://login.bank.test/x", &hosts, &login_hosts));
    assert!(!on_declared_host("https://bank.test/", &hosts, &login_hosts));
    assert!(!on_declared_host("https://evil.api.bank.test/", &hosts, &login_hosts));
    assert!(!on_declared_host("https://api.bank.test.evil.test/", &hosts, &login_hosts));
    assert!(!on_declared_host("https://api.bank.test:444/", &hosts, &login_hosts));
    assert!(!on_declared_host("http://api.bank.test/", &hosts, &login_hosts));
}

#[test]
fn a_page_prefix_matches_only_its_own_host() {
    assert!(is_page("https://login.bank.test/signin?next=1", "https://login.bank.test/signin"));
    assert!(is_page("https://login.bank.test:443/signin", "https://login.bank.test:443/signin"));
    assert!(!is_page("https://login.bank.test/sign", "https://login.bank.test/signin"));
    // A prefix without its path's slash can't match a longer host name.
    assert!(!is_page("https://login.bank.test.evil.test/", "https://login.bank.test"));
    assert!(!is_page("http://login.bank.test/signin", "http://login.bank.test/signin"));
    assert!(!is_page("https://user@login.bank.test/signin", "https://user@login.bank.test/signin"));
}

#[test]
fn cookies_go_only_to_the_declared_hosts() {
    let hosts = names(&["api.bank.test", "card.example.test"]);
    for (domain, sent) in [
        ("api.bank.test", true),
        (".api.bank.test", true),
        (".bank.test", true),
        (".example.test", true),
        ("card.example.test", true),
        // A sign-in host's own cookie, or another host's.
        ("login.bank.test", false),
        (".login.bank.test", false),
        ("bank.test", false),
        ("evil.test", false),
        (".test", false),
        (".", false),
        ("", false),
        (".ank.test", false),
        ("pi.bank.test", false),
        (".pi.bank.test", false),
        ("api.bank.test.", false),
        ("API.bank.test", false),
    ] {
        assert_eq!(cookie_is_for(domain, &hosts), sent, "{domain}");
    }
}

#[test]
fn only_the_declared_hosts_cookies_are_handed_over() {
    let hosts = names(&["api.bank.test"]);
    let all = vec![
        cookie("session", "api.bank.test"),
        cookie("shared", ".bank.test"),
        cookie("login-only", "login.bank.test"),
        cookie("tracker", ".tracker.test"),
        changed(cookie("odd-path", "api.bank.test"), |c| c.path = "relative".into()),
        changed(cookie("control", "api.bank.test"), |c| c.value = "a\nb".into()),
        changed(cookie("x", "api.bank.test"), |c| c.name = String::new()),
    ];

    let kept = Cookies::for_hosts(all, &hosts).unwrap();

    let names: Vec<&str> = kept.as_slice().iter().map(|cookie| cookie.name.as_str()).collect();
    assert_eq!(names, ["session", "shared"]);
    assert!(kept.all_for(&hosts));
    assert!(!kept.all_for(&["other.test".to_owned()]));
}

#[test]
fn too_many_cookies_or_bytes_are_refused_not_cut() {
    let hosts = names(&["api.bank.test"]);
    let many = (0..=MAX_COOKIES).map(|n| cookie(&format!("c{n}"), "api.bank.test")).collect();
    assert_eq!(Cookies::for_hosts(many, &hosts), Err(CookiesTooLarge::TooMany));

    let big = |name: &str| changed(cookie(name, "api.bank.test"), |c| c.value = "v".repeat(MAX_COOKIE_BYTES / 2));
    assert_eq!(Cookies::for_hosts(vec![big("a"), big("b")], &hosts), Err(CookiesTooLarge::TooManyBytes));

    // Exactly at the limit: kept.
    let fixed = cookie("a", "api.bank.test").size() - "value-of-a".len();
    let exact = changed(cookie("a", "api.bank.test"), |c| c.value = "v".repeat(MAX_COOKIE_BYTES - fixed));
    assert_eq!(Cookies::for_hosts(vec![exact], &hosts).map(|kept| kept.len()), Ok(1));
}

#[test]
fn a_cookie_s_debug_output_shows_no_value() {
    let shown = format!("{:?}", cookie("session", "api.bank.test"));
    assert!(shown.contains("session") && !shown.contains("value-of"), "{shown}");
}

#[test]
fn a_request_round_trips_and_its_password_stays_out_of_debug_output() {
    let frame = encode_message(&request()).unwrap();
    let decoded: WindowRequest = decode_message(&frame[HEADER_LEN..]).unwrap();
    assert_eq!(decoded, request());
    assert!(!format!("{decoded:?}").contains("pass word"));
}

#[test]
fn a_request_names_only_addresses_on_its_declared_hosts() {
    let refused = |change: fn(&mut WindowRequest)| {
        let mut request = request();
        change(&mut request);
        request.validate().is_err()
    };
    assert!(request().validate().is_ok());
    assert!(refused(|r| r.start = "https://evil.test/signin".into()));
    assert!(refused(|r| r.success = "http://api.bank.test/overview".into()));
    assert!(refused(|r| r.fill.page = "https://login.bank.test:8443/signin".into()));
    assert!(refused(|r| r.start = "https://login.bank.test".into()));
    assert!(refused(|r| r.start = "https://login.bank.test/a#b".into()));
    assert!(refused(|r| r.start = "https://login.bank.test/a\\b".into()));
    assert!(refused(|r| r.start = format!("https://login.bank.test/{}", "a".repeat(MAX_URL_LEN))));
    assert!(refused(|r| r.hosts.clear()));
    assert!(refused(|r| r.hosts.push("api.bank.test".into())));
    assert!(refused(|r| r.hosts.push("*.bank.test".into())));
    assert!(refused(|r| r.hosts.push("127.0.0.1".into())));
    assert!(refused(|r| r.login_hosts.push("api.bank.test".into())));
    assert!(refused(|r| r.hosts = (0..=MAX_PLUGIN_HOSTS).map(|n| format!("h{n}.bank.test")).collect()));
}

#[test]
fn a_request_s_values_are_bounded() {
    let refused = |change: fn(&mut WindowRequest)| {
        let mut request = request();
        change(&mut request);
        request.validate().is_err()
    };
    assert!(refused(|r| r.fill.username = " ".into()));
    assert!(refused(|r| r.fill.password = "a".repeat(MAX_SELECTOR_LEN + 1)));
    assert!(refused(|r| r.fill.password = "#a\n#b".into()));
    assert!(refused(|r| r.username = Some("a\nb".into())));
    assert!(refused(|r| r.username = Some("a".repeat(MAX_USERNAME_LEN + 1))));
    assert!(refused(|r| r.password = Some(Secret::new(String::new()))));
    assert!(refused(|r| r.password = Some(Secret::new("a".repeat(MAX_SECRET_LEN + 1)))));
    assert!(refused(|r| r.password = Some(Secret::new("a\0b".into()))));
    assert!(refused(|r| r.timeout_secs = 0));
    assert!(refused(|r| r.timeout_secs = MAX_SIGN_IN_SECS + 1));
    assert!(refused(|r| r.texts.title = String::new()));
    assert!(refused(|r| r.texts.blocked = "a\u{202e}b".into()));
    assert!(refused(|r| r.network = WindowNetwork::TestServer { port: 0, ca: vec![1] }));
    assert!(refused(|r| r.network = WindowNetwork::TestServer { port: 4443, ca: Vec::new() }));
    assert!(refused(|r| r.network = WindowNetwork::TestServer { port: 4443, ca: vec![0; MAX_TEST_CA_LEN + 1] }));
    // Selectors and values with quotes or markup are plain text here: the
    // window passes them as arguments, never as code.
    let mut odd = request();
    odd.fill.username = "input[name=\"u'\\\"\"]".into();
    odd.username = Some("o'brien\"</script>${x}".into());
    assert!(odd.validate().is_ok());
}

#[test]
fn a_reply_carries_only_well_formed_cookies() {
    let signed_in = |cookies: Vec<Cookie>| WindowReply::SignedIn {
        cookies: Cookies(cookies),
        fields_missing: false,
        password_worked: false,
    };
    assert!(signed_in(vec![cookie("a", "api.bank.test")]).validate().is_ok());
    assert!(signed_in(vec![cookie("a", "not a host")]).validate().is_err());
    let frame = encode_message(&signed_in(vec![cookie("a", ".bank.test")])).unwrap();
    assert!(frame.len() < MAX_REPLY_LEN);
    let ended = WindowReply::Ended { end: WindowEnd::TimedOut, fields_missing: true };
    let frame = encode_message(&ended).unwrap();
    assert_eq!(decode_message::<WindowReply>(&frame[HEADER_LEN..]).unwrap(), ended);
}

/// The largest reply the window can send fits the app's bound on it.
#[test]
fn the_largest_reply_fits_the_app_s_bound() {
    let fixed = cookie("a", "api.bank.test").size() - "value-of-a".len();
    let mut cookies: Vec<Cookie> = (0..MAX_COOKIES - 1)
        .map(|n| changed(cookie(&format!("{n:03}"), "api.bank.test"), |c| c.value = String::new()))
        .collect();
    let used: usize = cookies.iter().map(Cookie::size).sum();
    cookies.push(changed(cookie("a", "api.bank.test"), |c| c.value = "v".repeat(MAX_COOKIE_BYTES - used - fixed)));
    let reply = WindowReply::SignedIn {
        cookies: Cookies::for_hosts(cookies, &names(&["api.bank.test"])).unwrap(),
        fields_missing: true,
        password_worked: true,
    };
    assert!(encode_message(&reply).unwrap().len() <= MAX_REPLY_LEN);
}
