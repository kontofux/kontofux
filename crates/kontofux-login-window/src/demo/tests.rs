/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::test_request::request;

fn pages() -> Pages {
    Pages::of(&request()).unwrap()
}

#[test]
fn the_form_is_on_the_start_and_fill_pages() {
    let pages = pages();
    let form = respond(&pages, "GET", "login.bank.test", "/signin?lang=en", "s");
    assert_eq!(form.status, "200 OK");
    assert!(
        form.body.contains("id=\"username\"")
            && form.body.contains("id=\"password\" name=\"password\" type=\"password\"")
    );
    assert!(form.body.contains("action=\"/kontofux-demo-sign-in\""));
    assert_eq!(respond(&pages, "GET", "api.bank.test", "/signin", "s").status, "404 Not Found");
}

#[test]
fn any_post_signs_in_and_the_success_page_sets_the_session() {
    let pages = pages();
    let posted = respond(&pages, "POST", "login.bank.test", POST_PATH, "s");
    assert_eq!(posted.status, "303 See Other");
    assert_eq!(posted.headers, [("Location", "https://api.bank.test/overview".to_owned())]);
    let signed_in = respond(&pages, "GET", "api.bank.test", "/overview", "abc");
    assert_eq!(signed_in.status, "200 OK");
    let cookie = signed_in.headers.iter().find(|(name, _)| *name == "Set-Cookie").unwrap();
    assert_eq!(cookie.1, "demo_session=abc; Path=/; Secure; HttpOnly; SameSite=Lax");
    assert_eq!(respond(&pages, "GET", "evil.test", "/overview", "s").status, "404 Not Found");
    assert_eq!(respond(&pages, "POST", "api.bank.test", POST_PATH, "s").status, "404 Not Found");
}

#[test]
fn the_demo_server_binds_loopback_with_a_certificate_for_the_declared_hosts() {
    let server = DemoServer::bind(&request()).unwrap();
    assert!(server.port().unwrap() > 0);
    assert!(server.listener.local_addr().unwrap().ip().is_loopback());
    assert!(server.certificate.starts_with("-----BEGIN CERTIFICATE-----\n"));
}
