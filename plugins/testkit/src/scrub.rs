/* scrub.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! What recorded exchanges may not keep, taken out, and a review of what
//! still looks personal.
//!
//! A [`Scrubber`] for recording (`kontofux-plugin-dev --record`) replaces
//!
//! - every secret of the run (passwords, credential bundles, one-time
//!   codes, the sign-in window's cookies), as the given [`SecretPass`]
//!   finds them, with [`SECRET`];
//! - the values of the login's settings (the user name) and the texts
//!   given to scrub (names, places; at least [`MIN_VALUE_LEN`] bytes each),
//!   also percent-encoded and in any ASCII case, with [`SCRUBBED`];
//! - the values of the headers that carry credentials (`Authorization`,
//!   `Cookie`, `Set-Cookie`, … [`SECRET_HEADERS`]) and of the form fields,
//!   multipart fields, query parameters, JSON keys and HTML inputs named
//!   like a secret ([`SECRET_NAME_PARTS`] anywhere in the name, a name
//!   ending in `key`, [`DEFAULT_SECRET_FIELDS`] as the whole name, `code` in
//!   queries, fragments, forms and redirects, and the given names), with
//!   [`SCRUBBED`] (in JSON keeping the value's type: a number becomes 0, a
//!   boolean stays, a date or time stays under a name secret only by
//!   [`BROAD_NAME_PARTS`]), also in the addresses of redirects (`Location`)
//!   and in JSON strings that are addresses (query and fragment);
//! - tokens shaped like a JSON Web Token (`eyJ….….…`), with [`SCRUBBED`];
//! - IBANs (by their check digits) and card numbers (by theirs), also the
//!   last four digits of masked card numbers, with made-up ones that keep
//!   their length: the same original always becomes the same replacement,
//!   so the exchanges still fit together. Made-up IBANs and card numbers
//!   are recognisable: all zeros but the last digits.
//!
//! Replaying, the same rules but the IBAN and card ones bring the requests
//! a plugin makes into the form of the recorded ones
//! ([`Scrubber::for_replay`]): its secrets and settings are other ones
//! then, and what it read from the recorded responses was replaced
//! already.
//!
//! The rules are a best effort. [`review`] lists what still looks
//! personal; a person reads every fixture before it is committed
//! (docs/plugins.md, "Fixtures").

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;

use crate::fixture::{Exchange, RecordedRequest, RecordedResponse};

/// What a secret is replaced with (the plugin host's log uses the same).
pub const SECRET: &str = "[redacted]";
/// What a personal value or a credential header is replaced with.
pub const SCRUBBED: &str = "[scrubbed]";
/// Texts to scrub shorter than this are not replaced: replacing every
/// occurrence of a short string would mangle the rest.
pub const MIN_VALUE_LEN: usize = 4;

/// Headers whose values are credentials (besides those whose names have
/// a part of [`SECRET_NAME_PARTS`]).
pub const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-csrf-token",
    "x-xsrf-token",
];

/// Parts of a name (of a form field, query parameter, JSON key, HTML input
/// or header) that make its value a secret, wherever they are in it: the
/// name is compared in lowercase, without `_`, `-`, `.` and spaces, so
/// `accessToken`, `X-Session-Token` and `private_key` all match. Over-
/// scrubbing costs only a look at the fixture; a token left in costs more.
pub const SECRET_NAME_PARTS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "passwort",
    "session",
    "auth",
    "apikey",
    "privatekey",
    "csrf",
    "xsrf",
    "cookie",
    "bearer",
    "jwt",
    "credential",
    "signature",
];

/// Short names whose values are secrets only as the whole name (as a part
/// they would match too much: `pin` in `shipping`).
pub const DEFAULT_SECRET_FIELDS: &[&str] = &["pin", "tan", "otp", "pass", "pwd", "key", "sid", "sig"];

/// `name` as names are compared: lowercase, without `_`, `-`, `.` and
/// spaces.
pub fn normalised_name(name: &str) -> String {
    name.chars().filter(|c| !matches!(c, '_' | '-' | '.' | ' ')).flat_map(char::to_lowercase).collect()
}

/// The parts of [`SECRET_NAME_PARTS`] that also name what isn't secret
/// (`authenticated`, `sessionExpires`): under them a date or time is kept
/// (but a token or other text never).
pub const BROAD_NAME_PARTS: &[&str] = &["auth", "session"];

/// How much a value's name says it is a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Secrecy {
    No,
    /// Only by a part of [`BROAD_NAME_PARTS`].
    Broad,
    Strict,
}

/// How secret a value named `name` is, by the default rules and the given
/// names `extra` (normalised; each matches as a part too). `in_form`: in a
/// query, a fragment or a form, where `code` is an OAuth code (in JSON it
/// is mostly a currency's or an error's).
fn secrecy(name: &str, extra: &[String], in_form: bool) -> Secrecy {
    let name = normalised_name(name);
    if name.is_empty() {
        return Secrecy::No;
    }
    let strict = DEFAULT_SECRET_FIELDS.contains(&name.as_str())
        || name.ends_with("key")
        || (in_form && name == "code")
        || SECRET_NAME_PARTS.iter().filter(|part| !BROAD_NAME_PARTS.contains(part)).any(|part| name.contains(part))
        || extra.iter().any(|part| !part.is_empty() && name.contains(part.as_str()));
    if strict {
        Secrecy::Strict
    } else if BROAD_NAME_PARTS.iter().any(|part| name.contains(part)) {
        Secrecy::Broad
    } else {
        Secrecy::No
    }
}

/// Whether `text` is entirely an ISO 8601 date (`2026-12-19`) or date and
/// time (`2026-12-19T10:00:00.123+01:00`, `…Z`).
fn is_iso_date_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits =
        |range: std::ops::Range<usize>| bytes.get(range).is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    let number = |range: std::ops::Range<usize>| text.get(range).and_then(|part| part.parse::<u32>().ok());
    let date = digits(0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(8..10)
        && number(5..7).is_some_and(|month| (1..=12).contains(&month))
        && number(8..10).is_some_and(|day| (1..=31).contains(&day));
    if !date {
        return false;
    }
    let rest = &bytes[10..];
    if rest.is_empty() {
        return true;
    }
    if !matches!(rest[0], b'T' | b't' | b' ') {
        return false;
    }
    let time = &text[11..];
    let t = time.as_bytes();
    let pair = |at: usize, max: u32| {
        t.get(at..at + 2).is_some_and(|p| p.iter().all(u8::is_ascii_digit))
            && time[at..at + 2].parse::<u32>().is_ok_and(|value| value <= max)
    };
    if !(pair(0, 23) && t.get(2) == Some(&b':') && pair(3, 59)) {
        return false;
    }
    let mut at = 5;
    if t.get(at) == Some(&b':') {
        if !pair(at + 1, 60) {
            return false;
        }
        at += 3;
        if t.get(at) == Some(&b'.') {
            let fraction = t[at + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
            if fraction == 0 {
                return false;
            }
            at += 1 + fraction;
        }
    }
    match &t[at..] {
        [] | [b'Z' | b'z'] => true,
        [b'+' | b'-', zone @ ..] => {
            let zone = std::str::from_utf8(zone).unwrap_or_default();
            let (hours, minutes) =
                zone.split_once(':').unwrap_or((zone.get(..2).unwrap_or(""), zone.get(2..).unwrap_or("")));
            hours.len() == 2
                && minutes.len() == 2
                && hours.parse::<u32>().is_ok_and(|h| h <= 23)
                && minutes.parse::<u32>().is_ok_and(|m| m <= 59)
        }
        _ => false,
    }
}

/// Headers whose value is an address (a redirect's), scrubbed like a
/// request's.
const ADDRESS_HEADERS: &[&str] = &["location", "content-location", "refresh"];

/// Replaces the run's secrets in a text (all the forms it knows).
pub type SecretPass = Box<dyn Fn(&str) -> String>;

/// A [`SecretPass`] for `secrets`: as they are, percent-encoded (either
/// case) and form-encoded. Secrets shorter than [`MIN_VALUE_LEN`] are left.
pub fn literal_secrets(secrets: &[String]) -> SecretPass {
    let mut needles: Vec<String> =
        secrets.iter().flat_map(|secret| encodings(secret)).filter(|n| n.len() >= MIN_VALUE_LEN).collect();
    needles.sort_by_key(|needle| std::cmp::Reverse(needle.len()));
    needles.dedup();
    Box::new(move |text| needles.iter().fold(text.to_owned(), |text, needle| text.replace(needle.as_str(), SECRET)))
}

/// `value` as it is, percent-encoded in upper and lower case, and
/// form-encoded (a space as `+`).
fn encodings(value: &str) -> Vec<String> {
    let percent = |upper: bool, plus: bool| {
        value
            .bytes()
            .map(|byte| match byte {
                b' ' if plus => "+".to_owned(),
                b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => char::from(b).to_string(),
                b if upper => format!("%{b:02X}"),
                b => format!("%{b:02x}"),
            })
            .collect::<String>()
    };
    let mut forms = vec![value.to_owned(), percent(true, false), percent(false, false), percent(true, true)];
    forms.dedup();
    forms
}

/// A form field's name decoded (as it is, if it doesn't decode).
fn decoded(name: &str) -> String {
    kontofux_plugin_sdk::url::decode_component(name).unwrap_or_else(|| name.to_owned())
}

/// Replaces `needle` in `text` in any ASCII case.
fn replace_ignoring_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let lower = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find(&needle) {
        let start = at + found;
        out.push_str(&text[at..start]);
        out.push_str(with);
        at = start + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

/// The made-up IBANs and card numbers of one recording.
#[derive(Debug, Default)]
struct Personal {
    ibans: HashMap<String, String>,
    cards: HashMap<String, String>,
    last_digits: HashMap<String, String>,
}

/// Takes out of exchanges what they may not keep (see the module docs).
pub struct Scrubber {
    secrets: SecretPass,
    values: Vec<String>,
    fields: Vec<String>,
    /// Recording: IBANs and card numbers too.
    personal: Option<RefCell<Personal>>,
}

impl fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scrubber")
            .field("values", &self.values.len())
            .field("fields", &self.fields)
            .field("recording", &self.personal.is_some())
            .finish_non_exhaustive()
    }
}

fn long_enough(values: &[String]) -> Vec<String> {
    let mut values: Vec<String> =
        values.iter().map(|v| v.trim().to_owned()).filter(|v| v.len() >= MIN_VALUE_LEN).collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();
    values
}

impl Scrubber {
    /// For recording: `secrets`, the personal `values` (the settings' and
    /// those given), and the fields `extra_fields` besides the default
    /// ones.
    pub fn for_recording(secrets: SecretPass, values: &[String], extra_fields: &[String]) -> Self {
        let fields = extra_fields.iter().map(|f| normalised_name(f)).filter(|f| !f.is_empty()).collect();
        Self { secrets, values: long_enough(values), fields, personal: Some(RefCell::default()) }
    }

    /// For bringing a replayed run's requests into the recorded form: its
    /// `secrets` and its settings' `values`.
    /// `extra_fields`: the names the recording scrubbed besides the default
    /// ones (`scrub.toml` of the fixtures, [`crate::fixture::Replay`]).
    pub fn for_replay(secrets: SecretPass, values: &[String], extra_fields: &[String]) -> Self {
        let fields = extra_fields.iter().map(|f| normalised_name(f)).filter(|f| !f.is_empty()).collect();
        Self { secrets, values: long_enough(values), fields, personal: None }
    }

    /// `text` with the secrets, values, IBANs and card numbers replaced.
    pub fn text(&self, text: &str) -> String {
        let mut text = replace_jwts(&(self.secrets)(text));
        for value in &self.values {
            for form in encodings(value) {
                text = replace_ignoring_case(&text, &form, SCRUBBED);
            }
        }
        if let Some(personal) = &self.personal {
            let mut personal = personal.borrow_mut();
            text = replace_ibans(&text, &mut personal.ibans);
            text = replace_cards(&text, &mut personal.cards);
            text = replace_masked_cards(&text, &mut personal.last_digits);
        }
        text
    }

    fn is_secret_field(&self, name: &str) -> bool {
        self.secrecy(name, false) != Secrecy::No
    }

    fn secrecy(&self, name: &str, in_form: bool) -> Secrecy {
        secrecy(name, &self.fields, in_form)
    }

    /// A form or query with the values of secret fields replaced.
    fn form(&self, form: &str) -> String {
        form.split('&')
            .map(|field| match field.split_once('=') {
                Some((name, _)) if self.secrecy(&decoded(name), true) != Secrecy::No => format!("{name}={SCRUBBED}"),
                _ => field.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    /// An address with its query's and fragment's secret fields replaced.
    pub fn url(&self, url: &str) -> String {
        self.address_fields(&self.text(url))
    }

    /// The secret fields of an address's query and fragment (`#access_token=…`)
    /// replaced.
    fn address_fields(&self, url: &str) -> String {
        let (rest, fragment) = match url.split_once('#') {
            Some((rest, fragment)) => (rest, Some(fragment)),
            None => (url, None),
        };
        let mut out = match rest.split_once('?') {
            Some((base, query)) => format!("{base}?{}", self.form(query)),
            None => rest.to_owned(),
        };
        if let Some(fragment) = fragment {
            out.push('#');
            out.push_str(&self.form(fragment));
        }
        out
    }

    pub fn headers(&self, headers: &[(String, String)]) -> Vec<(String, String)> {
        headers
            .iter()
            .map(|(name, value)| {
                let lower = name.to_ascii_lowercase();
                let value = if SECRET_HEADERS.contains(&lower.as_str()) || self.is_secret_field(&lower) {
                    scrub_credential_header(&lower, value)
                } else if ADDRESS_HEADERS.contains(&lower.as_str()) {
                    self.url(value)
                } else {
                    self.text(value)
                };
                (name.clone(), value)
            })
            .collect()
    }

    /// A body (sent with `headers`): text replaced as [`Self::text`] says,
    /// then the secret fields of a form, a JSON document or an HTML page. A
    /// body that isn't UTF-8 stays as it is ([`review`] says so).
    pub fn body(&self, headers: &[(String, String)], body: &[u8]) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(body) else { return body.to_vec() };
        let text = self.text(text);
        let content_type = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.to_ascii_lowercase())
            .unwrap_or_default();
        let trimmed = text.trim_start();
        let scrubbed = if content_type.contains("x-www-form-urlencoded") {
            self.form(&text)
        } else if let Some(boundary) = multipart_boundary(&content_type_of(headers)) {
            self.multipart(&text, &boundary)
        } else if content_type.contains("json") || trimmed.starts_with('{') || trimmed.starts_with('[') {
            self.json(&text).unwrap_or(text)
        } else if content_type.contains("html") || trimmed.starts_with('<') {
            self.html(&text)
        } else {
            text
        };
        scrubbed.into_bytes()
    }

    /// A JSON document with the values of secret keys replaced; `None` if
    /// it isn't JSON or has no such key (it then stays as it was).
    fn json(&self, text: &str) -> Option<String> {
        let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
        let mut changed = false;
        self.json_value(&mut value, &mut changed);
        changed.then(|| value.to_string())
    }

    fn json_value(&self, value: &mut serde_json::Value, changed: &mut bool) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, entry) in map.iter_mut() {
                    // Scrubbed keeping its type, so a replayed plugin still
                    // reads it: a number becomes 0, a boolean and null stay;
                    // of an object or list what is inside is scrubbed.
                    let secrecy = self.secrecy(key, false);
                    match entry {
                        _ if secrecy == Secrecy::No => self.json_value(entry, changed),
                        serde_json::Value::Number(number) => {
                            if number.as_i64() != Some(0) {
                                *entry = serde_json::Value::from(0);
                                *changed = true;
                            }
                        }
                        serde_json::Value::Bool(_) | serde_json::Value::Null => {}
                        serde_json::Value::String(text) if secrecy == Secrecy::Broad && is_iso_date_time(text) => {}
                        serde_json::Value::String(_) => {
                            *entry = serde_json::Value::String(SCRUBBED.to_owned());
                            *changed = true;
                        }
                        serde_json::Value::Object(_) | serde_json::Value::Array(_) => self.json_value(entry, changed),
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|item| self.json_value(item, changed)),
            // An address (a redirect, the next page): its secret fields.
            serde_json::Value::String(text) if text.starts_with("https://") || text.starts_with("http://") => {
                let scrubbed = self.address_fields(text);
                if scrubbed != *text {
                    *text = scrubbed;
                    *changed = true;
                }
            }
            _ => {}
        }
    }

    /// An HTML page with the `value` of secret `<input>`s and the `content`
    /// of secret `<meta>`s (a CSRF token) replaced.
    fn html(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('<') {
            out.push_str(&rest[..start]);
            let tag_end = rest[start..].find('>').map_or(rest.len(), |end| start + end + 1);
            out.push_str(&self.tag(&rest[start..tag_end]));
            rest = &rest[tag_end..];
        }
        out.push_str(rest);
        out
    }

    /// A `multipart/form-data` body with the values of its secret fields
    /// (by each part's `name=`) replaced.
    fn multipart(&self, text: &str, boundary: &str) -> String {
        let delimiter = format!("--{boundary}");
        let parts: Vec<&str> = text.split(delimiter.as_str()).collect();
        let scrubbed: Vec<String> = parts
            .iter()
            .enumerate()
            .map(|(index, part)| {
                // Before the first delimiter and after the last ("--") is
                // no field.
                if index == 0 || part.starts_with("--") {
                    return (*part).to_owned();
                }
                let Some(blank) = part.find("\r\n\r\n").map(|at| at + 4).or_else(|| part.find("\n\n").map(|at| at + 2))
                else {
                    return (*part).to_owned();
                };
                let head = &part[..blank];
                let named = head
                    .lines()
                    .find(|line| line.to_ascii_lowercase().starts_with("content-disposition:"))
                    .and_then(|line| {
                        attribute(&format!(" {}", line.replace(';', " ")), "name").map(|(_, name)| name.to_owned())
                    });
                if !named.is_some_and(|name| self.secrecy(&name, true) != Secrecy::No) {
                    return (*part).to_owned();
                }
                let value = &part[blank..];
                let ending = if value.ends_with("\r\n") {
                    "\r\n"
                } else if value.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                format!("{head}{SCRUBBED}{ending}")
            })
            .collect();
        scrubbed.join(delimiter.as_str())
    }

    fn tag(&self, tag: &str) -> String {
        let lower = tag.to_ascii_lowercase();
        let target = if lower.starts_with("<input") {
            "value"
        } else if lower.starts_with("<meta") {
            "content"
        } else {
            return tag.to_owned();
        };
        // An `<input>` is a form's field: named like a form's secret (`code`
        // too).
        let in_form = target == "value";
        let named = attribute(tag, "name").is_some_and(|(_, name)| self.secrecy(name, in_form) != Secrecy::No);
        match (named, attribute(tag, target)) {
            (true, Some((range, _))) => format!("{}{SCRUBBED}{}", &tag[..range.start], &tag[range.end..]),
            _ => tag.to_owned(),
        }
    }

    pub fn request(&self, request: &RecordedRequest) -> RecordedRequest {
        RecordedRequest {
            method: request.method,
            url: self.url(&request.url),
            headers: self.headers(&request.headers),
            body: request.body.as_ref().map(|body| self.body(&request.headers, body)),
        }
    }

    pub fn response(&self, response: &RecordedResponse) -> RecordedResponse {
        RecordedResponse {
            status: response.status,
            headers: self.headers(&response.headers),
            body: self.body(&response.headers, &response.body),
        }
    }

    pub fn exchange(&self, exchange: &Exchange) -> Exchange {
        Exchange { request: self.request(&exchange.request), response: self.response(&exchange.response) }
    }
}

/// The value of the attribute `name` in `tag` (quoted with `"` or `'`, or
/// unquoted up to white space or `>`), and where it is.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<(std::ops::Range<usize>, &'a str)> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        let before_ok = at > 0 && lower.as_bytes()[at - 1].is_ascii_whitespace();
        let after = lower[from..].trim_start();
        if !before_ok || !after.starts_with('=') {
            continue;
        }
        let value_start = tag.len() - after.len() + 1;
        let rest = &tag[value_start..];
        let skipped = rest.len() - rest.trim_start().len();
        let start = value_start + skipped;
        let (start, end) = match tag[start..].chars().next()? {
            quote @ ('"' | '\'') => (start + 1, start + 1 + tag[start + 1..].find(quote)?),
            _ => {
                let len = tag[start..].find(|c: char| c.is_ascii_whitespace() || c == '>').unwrap_or(tag.len() - start);
                // `value=x/>`: the slash closes the tag.
                let len = if tag[start..start + len].ends_with('/') && tag[start + len..].starts_with('>') {
                    len - 1
                } else {
                    len
                };
                (start, start + len)
            }
        };
        return Some((start..end, &tag[start..end]));
    }
    None
}

/// The `Content-Type` of `headers`, in lowercase but for its boundary.
fn content_type_of(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

/// The boundary of a `multipart/form-data` content type.
fn multipart_boundary(content_type: &str) -> Option<String> {
    if !content_type.to_ascii_lowercase().starts_with("multipart/form-data") {
        return None;
    }
    let boundary = content_type.split(';').find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        key.trim().eq_ignore_ascii_case("boundary").then(|| value.trim().trim_matches('"').to_owned())
    })?;
    (!boundary.is_empty()).then_some(boundary)
}

/// A credential header's value with its secret parts replaced: an
/// authorization's credentials (its scheme kept), every cookie's value
/// (names and attributes kept), anything else whole.
fn scrub_credential_header(name: &str, value: &str) -> String {
    match name {
        "authorization" | "proxy-authorization" => match value.split_once(' ') {
            Some((scheme, _)) => format!("{scheme} {SCRUBBED}"),
            None => SCRUBBED.to_owned(),
        },
        "cookie" => value
            .split(';')
            .map(|pair| match pair.split_once('=') {
                Some((cookie, _)) => format!("{}={SCRUBBED}", cookie.trim()),
                None => SCRUBBED.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("; "),
        "set-cookie" => {
            let (pair, attributes) = value.split_once(';').unwrap_or((value, ""));
            let cookie =
                pair.split_once('=').map_or(SCRUBBED.to_owned(), |(cookie, _)| format!("{}={SCRUBBED}", cookie.trim()));
            if attributes.is_empty() {
                cookie
            } else {
                format!("{cookie};{attributes}")
            }
        }
        _ => SCRUBBED.to_owned(),
    }
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// A JSON Web Token's shape at the start of `text` (`eyJ…`, three
/// base64url parts joined by dots, the last may be empty): its length.
pub(crate) fn jwt_at(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if !text.starts_with("eyJ") {
        return None;
    }
    let mut index = 0;
    for part in 0..3 {
        let start = index;
        while index < bytes.len() && is_token_char(bytes[index]) {
            index += 1;
        }
        if part < 2 && (index == start || bytes.get(index) != Some(&b'.')) {
            return None;
        }
        if part < 2 {
            index += 1;
        }
    }
    (index >= 20).then_some(index)
}

/// `text` with every token shaped like a JSON Web Token replaced.
fn replace_jwts(text: &str) -> String {
    if !text.contains("eyJ") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let (mut at, mut copied) = (0, 0);
    while let Some(found) = text[at..].find("eyJ") {
        let start = at + found;
        let bounded = start == 0 || !is_token_char(text.as_bytes()[start - 1]);
        match jwt_at(&text[start..]).filter(|_| bounded) {
            Some(len) => {
                out.push_str(&text[copied..start]);
                out.push_str(SCRUBBED);
                at = start + len;
                copied = at;
            }
            None => at = start + 3,
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Bits per character of `run`'s characters (Shannon entropy).
fn entropy(run: &[u8]) -> f64 {
    let mut counts = [0u32; 256];
    for byte in run {
        counts[usize::from(*byte)] += 1;
    }
    let len = run.len() as f64;
    counts.iter().filter(|count| **count > 0).map(|count| f64::from(*count) / len).map(|p| -p * p.log2()).sum()
}

/// The longest token-like run (letters, digits, `_`, `-`) that is taken
/// for a key or a session token: at least this long, of both letters and
/// digits, varied enough, and not mostly zeros (made-up numbers).
const MIN_TOKEN_LEN: usize = 20;
const MIN_TOKEN_ENTROPY: f64 = 3.0;

pub(crate) fn looks_like_token(run: &[u8]) -> bool {
    run.len() >= MIN_TOKEN_LEN
        && run.iter().any(u8::is_ascii_alphabetic)
        && run.iter().any(u8::is_ascii_digit)
        && run.iter().filter(|b| **b == b'0').count() * 2 < run.len()
        && entropy(run) >= MIN_TOKEN_ENTROPY
}

fn mod97(text: &str) -> Option<u32> {
    let mut rest = 0u32;
    for c in text.chars() {
        let value = c.to_digit(36)?;
        rest = if value >= 10 { (rest * 100 + value) % 97 } else { (rest * 10 + value) % 97 };
    }
    Some(rest)
}

/// Whether `compact` (no spaces) is an IBAN by its check digits.
pub(crate) fn is_iban(compact: &str) -> bool {
    let bytes = compact.as_bytes();
    (15..=34).contains(&bytes.len())
        && bytes[..2].iter().all(u8::is_ascii_uppercase)
        && bytes[2..4].iter().all(u8::is_ascii_digit)
        && bytes[4..].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && mod97(&format!("{}{}", &compact[4..], &compact[..4])) == Some(1)
}

/// Whether `compact` is one of the made-up IBANs: all zeros but at most
/// the last four digits of its account part.
pub(crate) fn is_made_up_iban(compact: &str) -> bool {
    is_iban(compact) && {
        let account = &compact[4..];
        let split = account.len().saturating_sub(4);
        account[..split].bytes().all(|b| b == b'0') && account[split..].bytes().all(|b| b.is_ascii_digit())
    }
}

/// The `number`th made-up IBAN of `country`, `len` characters long.
fn made_up_iban(country: &str, len: usize, number: usize) -> String {
    let account = format!("{:0>width$}", number, width = len - 4);
    let rest = mod97(&format!("{account}{country}00")).unwrap_or(0);
    format!("{country}{:02}{account}", 98 - rest)
}

/// An IBAN candidate at the start of `text`: its compact form, and how
/// many bytes it spans (it may be grouped by single spaces, in fours).
pub(crate) fn iban_at(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.len() < 15 || !bytes[..2].iter().all(u8::is_ascii_uppercase) || !bytes[2..4].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let mut compact = String::new();
    let mut index = 0;
    while index < bytes.len() && compact.len() < 34 {
        let b = bytes[index];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            compact.push(char::from(b));
            index += 1;
        } else if b == b' '
            && compact.len().is_multiple_of(4)
            && bytes.get(index + 1).is_some_and(|next| next.is_ascii_uppercase() || next.is_ascii_digit())
        {
            index += 1;
        } else {
            break;
        }
    }
    if bytes.get(index).is_some_and(u8::is_ascii_alphanumeric) {
        return None;
    }
    (compact.len() >= 15).then_some((compact, index))
}

fn boundary_before(text: &str, at: usize) -> bool {
    at == 0 || !text.as_bytes()[at - 1].is_ascii_alphanumeric()
}

fn replace_ibans(text: &str, made_up: &mut HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut copied = 0;
    while at < text.len() {
        if text.is_char_boundary(at) && boundary_before(text, at) {
            if let Some((compact, span)) = iban_at(&text[at..]) {
                if is_iban(&compact) && !is_made_up_iban(&compact) {
                    let next = made_up.len() + 1;
                    let replacement = made_up
                        .entry(compact.clone())
                        .or_insert_with(|| made_up_iban(&compact[..2], compact.len(), next))
                        .clone();
                    let grouped = text[at..at + span].contains(' ');
                    out.push_str(&text[copied..at]);
                    if grouped {
                        let groups: Vec<String> = replacement
                            .as_bytes()
                            .chunks(4)
                            .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                            .collect();
                        out.push_str(&groups.join(" "));
                    } else {
                        out.push_str(&replacement);
                    }
                    at += span;
                    copied = at;
                    continue;
                }
            }
        }
        at += 1;
    }
    out.push_str(&text[copied..]);
    out
}

fn luhn_valid(digits: &[u8]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(index, digit)| {
            let value = u32::from(*digit);
            if index % 2 == 1 {
                let doubled = value * 2;
                if doubled > 9 {
                    doubled - 9
                } else {
                    doubled
                }
            } else {
                value
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// The `number`th made-up card number of `len` digits: zeros, the number,
/// and a check digit.
fn made_up_card(len: usize, number: usize) -> Vec<u8> {
    let body = format!("{:0>width$}", number, width = len - 1);
    let mut digits: Vec<u8> = body.bytes().map(|b| b - b'0').collect();
    let check = (0..10).find(|check| {
        let mut candidate = digits.clone();
        candidate.push(*check);
        luhn_valid(&candidate)
    });
    digits.push(check.unwrap_or(0));
    digits
}

/// A run of digits at the start of `text`, single spaces or dashes allowed
/// between them: the digits and the bytes it spans.
pub(crate) fn digit_run(text: &str) -> (Vec<u8>, usize) {
    let bytes = text.as_bytes();
    let mut digits = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let b = bytes[index];
        if b.is_ascii_digit() {
            digits.push(b - b'0');
            index += 1;
        } else if (b == b' ' || b == b'-') && !digits.is_empty() && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
        {
            index += 1;
        } else {
            break;
        }
    }
    (digits, index)
}

fn replace_cards(text: &str, made_up: &mut HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut at, mut copied) = (0, 0);
    while at < text.len() {
        let starts = text.as_bytes()[at].is_ascii_digit() && boundary_before(text, at);
        if starts {
            let (digits, span) = digit_run(&text[at..]);
            let after_ok = !text.as_bytes().get(at + span).is_some_and(u8::is_ascii_alphanumeric);
            let made_up_already = digits.iter().take(8).all(|d| *d == 0);
            if (13..=19).contains(&digits.len()) && after_ok && luhn_valid(&digits) && !made_up_already {
                let key: String = digits.iter().map(|d| char::from(b'0' + d)).collect();
                let next = made_up.len() + 1;
                let replacement = made_up
                    .entry(key)
                    .or_insert_with(|| made_up_card(digits.len(), next).iter().map(|d| char::from(b'0' + d)).collect())
                    .clone();
                // The separators stay where they were.
                let mut replacement = replacement.chars();
                out.push_str(&text[copied..at]);
                for c in text[at..at + span].chars() {
                    out.push(if c.is_ascii_digit() { replacement.next().unwrap_or('0') } else { c });
                }
                at += span;
                copied = at;
                continue;
            }
            at += span.max(1);
            continue;
        }
        at += 1;
    }
    out.push_str(&text[copied..]);
    out
}

fn is_mask(c: char) -> bool {
    matches!(c, 'X' | 'x' | '*' | '•')
}

/// The last four digits after a masked card number (`XXXX XXXX XXXX 1234`,
/// `**** 1234`, `•••• 1234`): where they are, if `text` has them at `at`.
pub(crate) fn masked_card_at(text: &str, at: usize) -> Option<std::ops::Range<usize>> {
    let rest = &text[at..];
    let mut masks = 0;
    let mut end = 0;
    for (offset, c) in rest.char_indices() {
        if is_mask(c) {
            masks += 1;
        } else if !(c == ' ' || c == '-') {
            end = offset;
            break;
        }
        end = offset + c.len_utf8();
    }
    if masks < 4 {
        return None;
    }
    let digits = &rest[end..];
    let count = digits.bytes().take_while(u8::is_ascii_digit).count();
    let next_ok = !digits.as_bytes().get(count).is_some_and(u8::is_ascii_alphanumeric);
    (count == 4 && next_ok).then(|| at + end..at + end + 4)
}

fn replace_masked_cards(text: &str, made_up: &mut HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut at, mut copied) = (0, 0);
    while at < text.len() {
        if text.is_char_boundary(at) && boundary_before(text, at) {
            if let Some(digits) = masked_card_at(text, at) {
                let original = &text[digits.clone()];
                if !original.starts_with("000") {
                    let next = made_up.len() + 1;
                    let replacement =
                        made_up.entry(original.to_owned()).or_insert_with(|| format!("{next:04}")).clone();
                    out.push_str(&text[copied..digits.start]);
                    out.push_str(&replacement);
                    copied = digits.end;
                }
                at = digits.end;
                continue;
            }
        }
        at += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// What [`review`] found that still looks personal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Iban,
    CardNumber,
    LongNumber,
    Email,
    Phone,
    /// A key or token: a JSON Web Token's shape, or a long, varied run
    /// of letters and digits.
    Token,
    /// A name or text seen in the run (an account's owner, a
    /// counterparty, a setting).
    Seen,
    /// A body that isn't text, so nothing could be checked in it.
    NotText,
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Iban => "IBAN",
            Kind::CardNumber => "card number",
            Kind::LongNumber => "long number",
            Kind::Email => "e-mail address",
            Kind::Phone => "phone number",
            Kind::Seen => "seen in the run",
            Kind::NotText => "not text, not checked",
            Kind::Token => "token or key",
        })
    }
}

/// One thing that still looks personal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The exchange's index.
    pub exchange: usize,
    /// Where in it: `url`, `request header <name>`, `request body`, ….
    pub part: String,
    pub kind: Kind,
    /// The text around it, as one line.
    pub excerpt: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "exchange {}, {}: {}: {}", self.exchange + 1, self.part, self.kind, self.excerpt)
    }
}

fn excerpt(text: &str, range: std::ops::Range<usize>) -> String {
    let mut start = range.start.saturating_sub(16);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (range.end + 16).min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    text[start..end].chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Domains reserved for examples and tests (RFC 2606): addresses there
/// are made up.
fn is_example_domain(domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    ["example.com", "example.org", "example.net"].iter().any(|d| domain == *d || domain.ends_with(&format!(".{d}")))
        || [".example", ".test", ".invalid", ".localhost"].iter().any(|tld| domain.ends_with(tld))
}

fn email_at(text: &str, at: usize) -> Option<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    if bytes[at] != b'@' {
        return None;
    }
    let local = |b: u8| b.is_ascii_alphanumeric() || b"._%+-".contains(&b);
    let domain = |b: u8| b.is_ascii_alphanumeric() || b".-".contains(&b);
    let start = (0..at).rev().take_while(|i| local(bytes[*i])).last()?;
    let end = (at + 1..bytes.len()).take_while(|i| domain(bytes[*i])).last()? + 1;
    let host = text[at + 1..end].trim_end_matches('.');
    (host.contains('.') && !is_example_domain(host)).then_some(start..at + 1 + host.len())
}

fn phone_at(text: &str, at: usize) -> Option<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let plus = bytes[at] == b'+';
    let first = if plus { at + 1 } else { at };
    if !bytes.get(first).is_some_and(u8::is_ascii_digit)
        || (!plus && bytes[first] != b'0')
        || !boundary_before(text, at)
    {
        return None;
    }
    let (mut digits, mut separators, mut index) = (0, 0, first);
    while index < bytes.len() {
        match bytes[index] {
            b'0'..=b'9' => digits += 1,
            b' ' | b'-' | b'/' | b'(' | b')'
                if bytes.get(index + 1).is_some_and(|b| b.is_ascii_digit() || *b == b'(') =>
            {
                separators += 1
            }
            _ => break,
        }
        index += 1;
    }
    let plausible = (8..=15).contains(&digits) && (plus || (separators > 0 && digits >= 9));
    plausible.then_some(at..index)
}

/// What in `text` still looks personal, besides what `seen` names.
fn review_text(text: &str, seen: &[String]) -> Vec<(Kind, String)> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if !text.is_char_boundary(at) {
            at += 1;
            continue;
        }
        if boundary_before(text, at) {
            if let Some((compact, span)) = iban_at(&text[at..]) {
                if !is_made_up_iban(&compact) {
                    found.push((Kind::Iban, excerpt(text, at..at + span)));
                }
                at += span;
                continue;
            }
            if let Some(range) = masked_card_at(text, at) {
                if !text[range.clone()].starts_with("000") {
                    found.push((Kind::CardNumber, excerpt(text, at..range.end)));
                }
                at = range.end;
                continue;
            }
        }
        if is_token_char(bytes[at]) && (at == 0 || !is_token_char(bytes[at - 1])) {
            if let Some(len) = jwt_at(&text[at..]) {
                found.push((Kind::Token, excerpt(text, at..at + len)));
                at += len;
                continue;
            }
            let run = bytes[at..].iter().take_while(|b| is_token_char(**b)).count();
            // A run of digits only is a number (below).
            if run >= MIN_TOKEN_LEN && bytes[at..at + run].iter().any(u8::is_ascii_alphabetic) {
                if looks_like_token(&bytes[at..at + run]) {
                    found.push((Kind::Token, excerpt(text, at..at + run)));
                }
                at += run;
                continue;
            }
        }
        if let Some(range) = email_at(text, at) {
            found.push((Kind::Email, excerpt(text, range)));
        } else if let Some(range) = phone_at(text, at) {
            found.push((Kind::Phone, excerpt(text, range.clone())));
            at = range.end;
            continue;
        }
        let digit_starts = bytes[at].is_ascii_digit() && (at == 0 || !bytes[at - 1].is_ascii_alphanumeric());
        if digit_starts {
            let run = bytes[at..].iter().take_while(|b| b.is_ascii_digit()).count();
            let made_up = bytes[at..at + run].iter().take(8).all(|b| *b == b'0');
            if run >= 9 && !made_up {
                found.push((Kind::LongNumber, excerpt(text, at..at + run)));
            }
            at += run;
            continue;
        }
        at += 1;
    }
    let lower = text.to_ascii_lowercase();
    for name in seen.iter().map(|name| name.trim()).filter(|name| name.len() >= MIN_VALUE_LEN) {
        if let Some(position) = lower.find(&name.to_ascii_lowercase()) {
            found.push((Kind::Seen, excerpt(text, position..position + name.len())));
        }
    }
    found
}

/// What in `exchanges` still looks personal: IBANs and masked card
/// numbers that aren't made up, long numbers, keys and tokens (a JSON Web
/// Token's shape, long varied runs of letters and digits), e-mail
/// addresses (but at the example domains), phone numbers, the texts `seen`
/// in the run, and bodies that couldn't be checked.
pub fn review(exchanges: &[Exchange], seen: &[String]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (index, exchange) in exchanges.iter().enumerate() {
        let mut parts: Vec<(String, Option<String>)> = vec![("url".into(), Some(exchange.request.url.clone()))];
        for (name, value) in &exchange.request.headers {
            parts.push((format!("request header {name}"), Some(value.clone())));
        }
        if let Some(body) = &exchange.request.body {
            parts.push(("request body".into(), String::from_utf8(body.clone()).ok()));
        }
        for (name, value) in &exchange.response.headers {
            parts.push((format!("response header {name}"), Some(value.clone())));
        }
        parts.push(("response body".into(), String::from_utf8(exchange.response.body.clone()).ok()));
        for (part, text) in parts {
            match text {
                Some(text) => {
                    for (kind, excerpt) in review_text(&text, seen) {
                        findings.push(Finding { exchange: index, part: part.clone(), kind, excerpt });
                    }
                }
                None => findings.push(Finding { exchange: index, part, kind: Kind::NotText, excerpt: String::new() }),
            }
        }
    }
    findings
}

#[cfg(test)]
mod tests;
