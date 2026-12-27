/* scrub/tests.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

use kontofux_plugin_sdk::http::Method;

use super::*;

/// A made-up German IBAN with valid check digits (the standard example).
const IBAN: &str = "DE89370400440532013000";
/// A card number with a valid check digit (a well-known test number).
const CARD: &str = "4111111111111111";

fn recording(secrets: &[&str], values: &[&str]) -> Scrubber {
    let secrets: Vec<String> = secrets.iter().map(|s| (*s).to_owned()).collect();
    let values: Vec<String> = values.iter().map(|s| (*s).to_owned()).collect();
    Scrubber::for_recording(literal_secrets(&secrets), &values, &["x-session-key".into()])
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect()
}

#[test]
fn secrets_are_replaced_as_they_are_and_encoded() {
    let scrubber = recording(&["hunter2 pass!"], &[]);
    assert_eq!(scrubber.text("pw=hunter2 pass! end"), format!("pw={SECRET} end"));
    assert_eq!(scrubber.text("pw=hunter2%20pass%21"), format!("pw={SECRET}"));
    assert_eq!(scrubber.text("pw=hunter2%20pass%21".to_lowercase().as_str()), format!("pw={SECRET}"));
    assert_eq!(scrubber.text("pw=hunter2+pass%21"), format!("pw={SECRET}"));
    // Too short to replace safely.
    assert_eq!(recording(&["abc"], &[]).text("abc abc"), "abc abc");
}

#[test]
fn settings_and_given_texts_are_replaced_in_any_case() {
    let scrubber = recording(&[], &["Erika Mustermann", "erika.m", "x"]);
    assert_eq!(scrubber.text("Owner: ERIKA MUSTERMANN, user erika.m"), format!("Owner: {SCRUBBED}, user {SCRUBBED}"));
    assert_eq!(scrubber.text("name=Erika%20Mustermann"), format!("name={SCRUBBED}"));
    assert_eq!(scrubber.text("x marks"), "x marks", "short values stay");
}

#[test]
fn credential_headers_keep_only_their_structure() {
    let scrubber = recording(&[], &[]);
    let scrubbed = scrubber.headers(&headers(&[
        ("Authorization", "Bearer eyJhbGciOi.payload.sig"),
        ("Cookie", "session=abc123; lang=de"),
        ("Set-Cookie", "session=abc123; Path=/; Secure; HttpOnly"),
        ("X-Api-Key", "k-123456"),
        ("X-Session-Key", "given by name"),
        ("Accept", "application/json"),
    ]));
    assert_eq!(
        scrubbed,
        headers(&[
            ("Authorization", &format!("Bearer {SCRUBBED}")),
            ("Cookie", &format!("session={SCRUBBED}; lang={SCRUBBED}")),
            ("Set-Cookie", &format!("session={SCRUBBED}; Path=/; Secure; HttpOnly")),
            ("X-Api-Key", SCRUBBED),
            ("X-Session-Key", SCRUBBED),
            ("Accept", "application/json"),
        ])
    );
}

#[test]
fn secret_fields_of_forms_queries_json_and_html_are_replaced() {
    let scrubber = recording(&[], &[]);
    assert_eq!(
        scrubber.url("https://api.example.com/login?user=demo&Password=x1&access_token=t&page=2"),
        format!("https://api.example.com/login?user=demo&Password={SCRUBBED}&access_token={SCRUBBED}&page=2")
    );
    let form = headers(&[("Content-Type", "application/x-www-form-urlencoded")]);
    assert_eq!(
        scrubber.body(&form, b"user=demo&pin=12345&tan=999"),
        format!("user=demo&pin={SCRUBBED}&tan={SCRUBBED}").into_bytes()
    );
    let json =
        br#"{"user": "demo", "auth": {"refresh_token": "r-1", "expires": 3600}, "list": [{"token": 42}], "pin": null}"#;
    let scrubbed: serde_json::Value = serde_json::from_slice(&scrubber.body(&[], json)).unwrap();
    assert_eq!(scrubbed["auth"]["refresh_token"], SCRUBBED);
    assert_eq!(scrubbed["auth"]["expires"], 3600);
    assert_eq!(scrubbed["list"][0]["token"], 0, "a number stays one");
    assert_eq!(scrubbed["user"], "demo");
    assert!(scrubbed["pin"].is_null());
    let untouched = br#"{ "user": "demo" }"#;
    assert_eq!(scrubber.body(&[], untouched), untouched.to_vec(), "JSON without secret keys keeps its form");
    let html = r#"<form><input type="hidden" name="csrf_token" value="abc"><input name='user' value='demo'>
        <meta name="csrf-token" content="xyz"><input value="v" name="authenticity_token"></form>"#;
    let scrubbed =
        String::from_utf8(scrubber.body(&headers(&[("content-type", "text/html")]), html.as_bytes())).unwrap();
    assert!(scrubbed.contains(&format!(r#"name="csrf_token" value="{SCRUBBED}""#)), "{scrubbed}");
    assert!(scrubbed.contains("value='demo'"), "{scrubbed}");
    assert!(scrubbed.contains(&format!(r#"content="{SCRUBBED}""#)), "{scrubbed}");
    assert!(scrubbed.contains(&format!(r#"value="{SCRUBBED}" name="authenticity_token""#)), "{scrubbed}");
}

#[test]
fn ibans_become_made_up_ones_consistently() {
    let scrubber = recording(&[], &[]);
    let text = format!("from {IBAN} to DE89 3704 0044 0532 0130 00 and GB82WEST12345698765432, again {IBAN}.");
    let scrubbed = scrubber.text(&text);
    assert!(!scrubbed.contains(IBAN) && !scrubbed.contains("3704 0044") && !scrubbed.contains("WEST"), "{scrubbed}");
    let words: Vec<&str> = scrubbed.split([' ', ',', '.']).collect();
    let first = words[1];
    assert!(is_made_up_iban(first) && first.starts_with("DE") && first.len() == IBAN.len(), "{scrubbed}");
    assert!(scrubbed.ends_with(&format!("again {first}.")), "the same IBAN, the same replacement: {scrubbed}");
    let grouped: String = words[3..9].concat();
    assert_eq!(grouped, first, "grouped as it was: {scrubbed}");
    let british = words[10];
    assert!(is_made_up_iban(british) && british.starts_with("GB") && british != first, "{scrubbed}");
    assert_eq!(scrubber.text(&scrubbed), scrubbed, "made-up IBANs stay");
    let wrong = "DE89370400440532013001";
    assert_eq!(scrubber.text(wrong), wrong, "no IBAN by its check digits");
    assert_eq!(scrubber.text(&format!("X{IBAN}")), format!("X{IBAN}"), "part of a longer word");
}

#[test]
fn card_numbers_become_made_up_ones_with_their_separators() {
    let scrubber = recording(&[], &[]);
    let scrubbed =
        scrubber.text(&format!("card {CARD} or 4111-1111-1111-1111 or 5500 0000 0000 0004; id 4111111111111112"));
    let first = scrubbed.split(' ').nth(1).unwrap().to_owned();
    assert!(
        first.starts_with("00000000")
            && first.len() == 16
            && luhn_valid(&first.bytes().map(|b| b - b'0').collect::<Vec<_>>()),
        "{scrubbed}"
    );
    let dashed: String =
        first.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("-");
    assert!(scrubbed.contains(&format!(" or {dashed} or ")), "the same number, dashes kept: {scrubbed}");
    assert!(!scrubbed.contains("5500"), "{scrubbed}");
    assert!(scrubbed.ends_with("id 4111111111111112"), "no card number by its check digit: {scrubbed}");
    assert_eq!(scrubber.text(&scrubbed), scrubbed);
}

#[test]
fn the_last_digits_of_masked_cards_become_made_up_ones() {
    let scrubber = recording(&[], &[]);
    let scrubbed = scrubber.text("XXXX XXXX XXXX 1234, **** 1234, •••• 5678, XXXX-XXXX-XXXX-5678x");
    assert_eq!(scrubbed, "XXXX XXXX XXXX 0001, **** 0001, •••• 0002, XXXX-XXXX-XXXX-5678x");
    assert_eq!(scrubber.text(&scrubbed), scrubbed);
}

/// A recorded exchange and the same request made again in a replay (other
/// secrets, other settings, the made-up IBAN it read from the recorded
/// answer) come out the same.
#[test]
fn a_replayed_request_takes_the_recorded_form() {
    let live = RecordedRequest {
        method: Method::Post,
        url: format!("https://api.example.com/accounts/{IBAN}/login?user=erika.m&otp=123456"),
        headers: headers(&[("Content-Type", "application/x-www-form-urlencoded"), ("Cookie", "s=1")]),
        body: Some(b"user=erika.m&password=real%20secret!&remember=1".to_vec()),
    };
    let recorder = Scrubber::for_recording(literal_secrets(&["real secret!".into()]), &["erika.m".into()], &[]);
    let recorded = recorder.request(&live);
    assert!(
        !recorded.url.contains(IBAN) && !recorded.url.contains("erika") && !recorded.url.contains("123456"),
        "{}",
        recorded.url
    );
    let made_up = recorder.text(IBAN);
    let replayed = RecordedRequest {
        url: format!("https://api.example.com/accounts/{made_up}/login?user=demo&otp=000000"),
        body: Some(b"user=demo&password=fake%20one&remember=1".to_vec()),
        ..live
    };
    let normalised =
        Scrubber::for_replay(literal_secrets(&["fake one".into()]), &["demo".into()], &[]).request(&replayed);
    assert_eq!((normalised.url, normalised.body), (recorded.url, recorded.body));
}

fn exchange(url: &str, body: &str) -> Exchange {
    Exchange {
        request: RecordedRequest { method: Method::Get, url: url.into(), headers: vec![], body: None },
        response: RecordedResponse {
            status: 200,
            headers: headers(&[("content-type", "text/plain")]),
            body: body.as_bytes().to_vec(),
        },
    }
}

#[test]
fn the_review_finds_what_still_looks_personal() {
    let findings = review(
        &[
            exchange(
                "https://api.example.com/x",
                "mail erika@mail.de, call +49 30 1234567 or 030/1234567, ref 1234567890",
            ),
            exchange("https://api.example.com/y", "DE89370400440532013001 and XXXX XXXX XXXX 9876 by Erika Mustermann"),
        ],
        &["Erika Mustermann".into()],
    );
    let kinds: Vec<(usize, Kind)> = findings.iter().map(|f| (f.exchange, f.kind.clone())).collect();
    assert_eq!(
        kinds,
        [
            (0, Kind::Email),
            (0, Kind::Phone),
            (0, Kind::Phone),
            (0, Kind::LongNumber),
            (1, Kind::Iban),
            (1, Kind::CardNumber),
            (1, Kind::Seen),
        ],
        "{findings:#?}"
    );
    assert!(findings[0].excerpt.contains("erika@mail.de"));
    assert!(findings[0].to_string().starts_with("exchange 1, response body: e-mail address:"));
}

#[test]
fn the_review_lets_made_up_data_pass() {
    let scrubber = recording(&[], &[]);
    let original = exchange(
        "https://api.example.com/accounts",
        &format!("{IBAN}, {CARD}, XXXX XXXX XXXX 1234, help@example.com, amount 12345, on 2026-12-19"),
    );
    let scrubbed = scrubber.exchange(&original);
    assert_eq!(review(&[scrubbed], &[]), []);
    let binary =
        Exchange { response: RecordedResponse { body: vec![0xff, 0xfe], ..original.response.clone() }, ..original };
    assert_eq!(review(&[binary], &[]).iter().map(|f| f.kind.clone()).collect::<Vec<_>>(), [Kind::NotText]);
}

/// Every way the review found a token's name to be written: camel case,
/// snake case, prefixed, as a header.
#[test]
fn names_with_a_secret_part_are_scrubbed_in_any_spelling() {
    let scrubber = recording(&[], &[]);
    let keys = [
        "accessToken",
        "refreshToken",
        "sessionToken",
        "authToken",
        "idToken",
        "jwt",
        "bearer",
        "secret_key",
        "private_key",
        "Password",
        "user_passwd",
        "X-CSRF",
        "apiKey",
        "clientCredentials",
        "pin",
        "key",
    ];
    for key in keys {
        let json = format!(r#"{{"{key}": "v-1", "user": "demo", "amount": "12.00"}}"#);
        let scrubbed: serde_json::Value = serde_json::from_slice(&scrubber.body(&[], json.as_bytes())).unwrap();
        assert_eq!(scrubbed[key], SCRUBBED, "JSON key {key}");
        assert_eq!((scrubbed["user"].as_str(), scrubbed["amount"].as_str()), (Some("demo"), Some("12.00")), "{key}");
        let query = scrubber.url(&format!("https://api.example.com/x?{key}=v-1&page=2"));
        assert_eq!(query, format!("https://api.example.com/x?{key}={SCRUBBED}&page=2"), "query {key}");
        let form = headers(&[("Content-Type", "application/x-www-form-urlencoded")]);
        assert_eq!(
            scrubber.body(&form, format!("{key}=v-1&currency=EUR").as_bytes()),
            format!("{key}={SCRUBBED}&currency=EUR").into_bytes(),
            "form {key}"
        );
    }
    // Short names only as the whole name.
    let kept = scrubber.url("https://api.example.com/x?shipping=1&keyboard=de&tank=2");
    assert_eq!(kept, "https://api.example.com/x?shipping=1&keyboard=de&tank=2");
    // An object named like a secret keeps its form; its secrets go.
    let nested: serde_json::Value = serde_json::from_slice(
        &scrubber.body(&[], br#"{"session": {"expires": 3600, "id": "s-1", "token": "t"}, "authenticated": true}"#),
    )
    .unwrap();
    assert_eq!(
        (nested["session"]["expires"].as_i64(), nested["session"]["token"].as_str()),
        (Some(3600), Some(SCRUBBED))
    );
    assert_eq!(nested["authenticated"], true);
}

#[test]
fn headers_with_a_secret_part_are_scrubbed() {
    let scrubber = recording(&[], &[]);
    for name in
        ["X-Session-Token", "X-Access-Token", "X-Amz-Security-Token", "x_auth_key", "X-Client-Secret", "Session-Id"]
    {
        let scrubbed = scrubber.headers(&headers(&[(name, "v-123456"), ("Accept", "text/html")]));
        assert_eq!(scrubbed, headers(&[(name, SCRUBBED), ("Accept", "text/html")]), "{name}");
    }
}

#[test]
fn tokens_in_redirects_and_addresses_are_scrubbed() {
    let scrubber = recording(&[], &[]);
    let scrubbed = scrubber.headers(&headers(&[
        ("Location", "https://app.example.com/callback?code_verifier=x&state=ok#access_token=abc&token_type=bearer"),
        ("Content-Location", "/next?session_id=9"),
    ]));
    assert_eq!(
        scrubbed[0].1,
        format!(
            "https://app.example.com/callback?code_verifier=x&state=ok#access_token={SCRUBBED}&token_type={SCRUBBED}"
        )
    );
    assert_eq!(scrubbed[1].1, format!("/next?session_id={SCRUBBED}"));
    let json =
        br#"{"next": "https://api.example.com/page?cursor=2&sessionToken=abc", "name": "https://example.com/?a=b"}"#;
    let scrubbed: serde_json::Value = serde_json::from_slice(&scrubber.body(&[], json)).unwrap();
    assert_eq!(scrubbed["next"], format!("https://api.example.com/page?cursor=2&sessionToken={SCRUBBED}"));
    assert_eq!(scrubbed["name"], "https://example.com/?a=b");
}

#[test]
fn tokens_shaped_like_a_jwt_are_scrubbed_everywhere() {
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJlLXZhbHVl";
    for scrubber in [recording(&[], &[]), Scrubber::for_replay(literal_secrets(&[]), &[], &[])] {
        assert_eq!(scrubber.text(&format!("a {jwt} b")), format!("a {SCRUBBED} b"));
        assert_eq!(scrubber.text(&format!("x{jwt}")), format!("x{jwt}"), "part of a longer word");
        assert_eq!(scrubber.text("eyJ alone"), "eyJ alone");
    }
}

#[test]
fn the_review_finds_tokens() {
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJlLXZhbHVl";
    let kinds = |body: &str| -> Vec<Kind> {
        review(&[exchange("https://api.example.com/x", body)], &[]).into_iter().map(|f| f.kind).collect()
    };
    assert_eq!(kinds(&format!("the token {jwt} here")), [Kind::Token]);
    assert_eq!(kinds("key Zx81Kq0pLm2Wv7Rt4Yb9Nc3d"), [Kind::Token]);
    assert_eq!(kinds("hash 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b"), [Kind::Token]);
    assert_eq!(kinds("ids 123e4567-e89b-12d3-a456-426614174000"), [Kind::Token]);
    // Words, dates, made-up IBANs and placeholders are no tokens.
    assert_eq!(kinds("counterparty_name_of_the_payment 2026-12-19T10:00:00Z DE09000000000000000001 [scrubbed]"), []);
    assert_eq!(kinds("acc-1 page_2 tx-42 made-up-token"), []);
    // Repeating, and mostly zeros (made up), however varied the rest.
    assert_eq!(kinds("filler AAAAAAAAAAAAAAAAAAAAAAAAAAAAA1 end"), []);
    assert_eq!(kinds("ids 0A0B0C0D0E0F0G0H0I0J0K0L0M0N0P0Q0R0S0T"), []);
    assert_eq!(kinds("ids 1A2B3C4D5E6F7G8H9I1J2K3L4M5N6P7Q8R9S1T"), [Kind::Token], "the same, not made up");
}

/// Scrubbing keeps a JSON value's type, so a replayed plugin still reads
/// it; under names that are secret only by `auth` or `session`, dates and
/// times stay.
#[test]
fn json_values_keep_their_type() {
    let scrubber = recording(&[], &[]);
    let json = br#"{"sessionExpires": "2026-12-19T10:00:00Z", "authDate": "2026-12-19", "sessionId": "s-77",
        "sessionTimeout": 900, "authenticated": true, "tokenExpires": "2026-12-19T10:00:00Z", "authCount": 0,
        "session_started": "2026-12-19 10:00:00.5+01:00", "authNote": "2026-12-19 later"}"#;
    let scrubbed: serde_json::Value = serde_json::from_slice(&scrubber.body(&[], json)).unwrap();
    assert_eq!(scrubbed["sessionExpires"], "2026-12-19T10:00:00Z");
    assert_eq!(scrubbed["authDate"], "2026-12-19");
    assert_eq!(scrubbed["session_started"], "2026-12-19 10:00:00.5+01:00");
    assert_eq!(scrubbed["sessionId"], SCRUBBED);
    assert_eq!(scrubbed["authNote"], SCRUBBED, "not a date as a whole");
    assert_eq!(scrubbed["sessionTimeout"], 0);
    assert_eq!(scrubbed["authenticated"], true);
    assert_eq!(scrubbed["tokenExpires"], SCRUBBED, "a token's name keeps no text, a date neither");
    for (text, date) in [
        ("2026-12-19", true),
        ("2026-12-19T23:59", true),
        ("2026-12-19t10:00:00.123456-0530", true),
        ("2026-13-19", false),
        ("2026-12-19T24:00", false),
        ("2026-12-19T10:00:00.", false),
        ("2026-12-19T10:00+0", false),
        ("20261219", false),
    ] {
        assert_eq!(is_iso_date_time(text), date, "{text}");
    }
}

#[test]
fn names_ending_in_key_are_secret() {
    let scrubber = recording(&[], &[]);
    for name in ["Ocp-Apim-Subscription-Key", "client_key", "appKey", "currencykey"] {
        let headers = scrubber.headers(&headers(&[(name, "v-1")]));
        assert_eq!(headers[0].1, SCRUBBED, "{name}");
        assert!(scrubber.url(&format!("https://api.example.com/?{name}=v")).ends_with(&format!("{name}={SCRUBBED}")));
    }
    assert_eq!(
        scrubber.url("https://api.example.com/?keyboard=de&keys=3"),
        "https://api.example.com/?keyboard=de&keys=3"
    );
}

/// An OAuth code is scrubbed where it travels, not where `code` names a
/// currency or an error.
#[test]
fn a_code_is_secret_in_queries_forms_and_redirects_only() {
    let scrubber = recording(&[], &[]);
    assert_eq!(
        scrubber.url("https://app.example.com/cb?code=abc&state=1"),
        format!("https://app.example.com/cb?code={SCRUBBED}&state=1")
    );
    let location = scrubber.headers(&headers(&[("Location", "https://app.example.com/cb#code=abc")]));
    assert_eq!(location[0].1, format!("https://app.example.com/cb#code={SCRUBBED}"));
    let form = headers(&[("Content-Type", "application/x-www-form-urlencoded")]);
    assert_eq!(scrubber.body(&form, b"grant_type=x&code=abc"), format!("grant_type=x&code={SCRUBBED}").into_bytes());
    let json = br#"{"currency": {"code": "EUR"}, "error": {"code": 42}}"#;
    assert_eq!(scrubber.body(&[], json), json.to_vec(), "JSON's codes stay");
}

/// An `<input>` is a form field: `code` is secret there, as in a form;
/// a `<meta>` named `code` isn't.
#[test]
fn an_input_named_code_is_scrubbed_like_a_form_field() {
    let scrubber = recording(&[], &[]);
    let html = headers(&[("content-type", "text/html")]);
    let page = r#"<input name="code" value="123456"><meta name="code" content="page-code">"#;
    let scrubbed = String::from_utf8(scrubber.body(&html, page.as_bytes())).unwrap();
    assert_eq!(scrubbed, format!(r#"<input name="code" value="{SCRUBBED}"><meta name="code" content="page-code">"#));
}

#[test]
fn unquoted_attributes_and_multipart_fields_are_scrubbed() {
    let scrubber = recording(&[], &[]);
    let html = headers(&[("content-type", "text/html")]);
    let page = "<input type=hidden name=csrf_token value=abc123><input name=user value=demo/><meta name=csrf-token content=xyz><input name=token value=t-1/>";
    let scrubbed = String::from_utf8(scrubber.body(&html, page.as_bytes())).unwrap();
    assert_eq!(
        scrubbed,
        format!(
            "<input type=hidden name=csrf_token value={SCRUBBED}><input name=user value=demo/><meta name=csrf-token content={SCRUBBED}><input name=token value={SCRUBBED}/>"
        )
    );
    let multipart = headers(&[("Content-Type", "multipart/form-data; boundary=\"XyZ\"")]);
    let body = "--XyZ\r\nContent-Disposition: form-data; name=\"user\"\r\n\r\ndemo\r\n--XyZ\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nhunter2!\r\n--XyZ\r\nContent-Disposition: form-data; name=code\r\n\r\nabc\r\n--XyZ--\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nan epilogue, no field\r\n";
    let scrubbed = String::from_utf8(scrubber.body(&multipart, body.as_bytes())).unwrap();
    assert_eq!(
        scrubbed,
        format!("--XyZ\r\nContent-Disposition: form-data; name=\"user\"\r\n\r\ndemo\r\n--XyZ\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{SCRUBBED}\r\n--XyZ\r\nContent-Disposition: form-data; name=code\r\n\r\n{SCRUBBED}\r\n--XyZ--\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nan epilogue, no field\r\n")
    );
}

/// The names a recording scrubbed besides the default ones scrub a replay
/// too.
#[test]
fn a_replay_scrubs_the_recording_s_extra_names() {
    let request = RecordedRequest {
        method: Method::Get,
        url: "https://api.example.com/x?tenant=a-1&page=2".into(),
        headers: vec![],
        body: None,
    };
    let recorded = Scrubber::for_recording(literal_secrets(&[]), &[], &["Tenant".into()]).request(&request);
    assert_eq!(recorded.url, format!("https://api.example.com/x?tenant={SCRUBBED}&page=2"));
    let replayed = RecordedRequest { url: "https://api.example.com/x?tenant=b-2&page=2".into(), ..request };
    let normalised = Scrubber::for_replay(literal_secrets(&[]), &[], &["tenant".into()]).request(&replayed);
    assert_eq!(normalised.url, recorded.url);
    let without = Scrubber::for_replay(literal_secrets(&[]), &[], &[]).request(&replayed);
    assert_ne!(without.url, recorded.url);
}
