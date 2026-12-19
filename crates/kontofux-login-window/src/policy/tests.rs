/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::test_request::request;

#[test]
fn the_page_goes_only_to_declared_https_hosts_on_port_443() {
    let declared = Declared::of(&request());
    for (url, allowed) in [
        ("https://login.bank.test/signin", true),
        ("https://api.bank.test/overview?x=1#y", true),
        ("https://login.bank.test:443/", true),
        ("about:blank", true),
        ("about:srcdoc", true),
        ("http://login.bank.test/signin", false),
        ("https://login.bank.test:8443/", false),
        ("https://evil.test/", false),
        ("https://login.bank.test.evil.test/", false),
        ("https://evil.test@login.bank.test/", false),
        ("https://LOGIN.bank.test/", false),
        ("data:text/html,<h1>Sign in</h1>", false),
        ("blob:https://login.bank.test/1234", false),
        ("javascript:alert(1)", false),
        ("file:///etc/passwd", false),
        ("about:config", false),
        ("wss://api.bank.test/", false),
        ("", false),
    ] {
        assert_eq!(allows_navigation(&declared, url), allowed, "{url}");
    }
}

#[test]
fn the_form_is_filled_only_on_the_fill_page_of_a_declared_host() {
    let request = request();
    assert!(is_fill_page(&request, "https://login.bank.test/signin"));
    assert!(is_fill_page(&request, "https://login.bank.test/signin?lang=de"));
    assert!(!is_fill_page(&request, "https://login.bank.test/other"));
    assert!(!is_fill_page(&request, "http://login.bank.test/signin"));
    assert!(!is_fill_page(&request, "https://api.bank.test/signin"));
    assert!(!is_fill_page(&request, "https://login.bank.test:8443/signin"));
}

#[test]
fn signed_in_means_the_success_address_only() {
    let request = request();
    assert!(is_signed_in(&request, "https://api.bank.test/overview"));
    assert!(is_signed_in(&request, "https://api.bank.test/overview/accounts"));
    assert!(!is_signed_in(&request, "https://api.bank.test/"));
    assert!(!is_signed_in(&request, "https://login.bank.test/overview"));
    assert!(!is_signed_in(&request, "http://api.bank.test/overview"));
    assert!(!is_signed_in(&request, "https://evil.test/?https://api.bank.test/overview"));
}

#[test]
fn the_shown_address_leaves_out_query_and_fragment() {
    assert_eq!(shown_address("https://login.bank.test/signin?token=secret#x", 120), "https://login.bank.test/signin");
    assert_eq!(shown_address("https://login.bank.test/a\u{0007}b", 120), "https://login.bank.test/ab");
    assert_eq!(shown_address("https://login.bank.test/abcdef", 12), "https://log…");
}

#[test]
fn a_stopped_page_is_logged_by_its_host_or_scheme_only() {
    assert_eq!(stopped_host("https://evil.test/path?token=1"), "evil.test");
    assert_eq!(stopped_host("data:text/html,secret"), "(data address)");
    assert_eq!(stopped_host("weird scheme:x"), "(unknown address)");
}

#[test]
fn the_content_filter_blocks_everything_but_the_declared_hosts() {
    let filter = content_filter(&Declared::of(&request()));
    assert!(filter.starts_with(r#"[{"trigger":{"url-filter":".*"},"action":{"type":"block"}}"#), "{filter}");
    assert!(filter.contains(
        r#"{"trigger":{"url-filter":"^https://api\\.bank\\.test(:443)?/"},"action":{"type":"ignore-previous-rules"}}"#
    ));
    assert!(filter.contains(r#""^https://login\\.bank\\.test(:443)?/""#));
    assert!(filter.contains(r#""^data:""#) && filter.contains(r#""^blob:""#));
    assert!(!filter.contains("http://"));
    assert_eq!(filter.matches("ignore-previous-rules").count(), 5);
}
