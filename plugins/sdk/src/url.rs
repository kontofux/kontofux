/* url.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The `https://` addresses a plugin requests, and the encodings of forms
//! and queries.
//!
//! Only what the plugin host accepts is an address here: `https://`, a host
//! name, at most the port 443, no user name. The host checks every request
//! again, against the hosts the plugin's manifest declares.

use std::fmt;

/// An `https://` address: its host and the path with the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    host: String,
    /// Starts with `/`; holds the query, never a fragment.
    target: String,
}

impl Url {
    /// `text` if it is an `https://` address of a host name (at most the
    /// port 443, no user name); a fragment is dropped.
    pub fn parse(text: &str) -> Option<Url> {
        let rest = text.strip_prefix("https://")?;
        let rest = rest.split('#').next().unwrap_or_default();
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, target) = rest.split_at(end);
        if authority.contains('@') {
            return None;
        }
        let host = match authority.rsplit_once(':') {
            Some((host, "443")) => host,
            Some(_) => return None,
            None => authority,
        };
        let name = |label: &str| {
            !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        };
        if host.is_empty() || host.len() > 253 || !host.split('.').all(name) {
            return None;
        }
        if !target.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        let target = if target.starts_with('/') { target.to_owned() } else { format!("/{target}") };
        Some(Url { host: host.to_owned(), target })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// The path, without the query.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("/")
    }

    pub fn query(&self) -> Option<&str> {
        self.target.split_once('?').map(|(_, query)| query)
    }

    /// The address `reference` names, read relative to this one (a
    /// redirect's `Location`): absolute (`https://…`), without the scheme
    /// (`//host/…`), an absolute path, a query, or a path relative to this
    /// one's directory. `None` if it isn't an `https://` address.
    pub fn join(&self, reference: &str) -> Option<Url> {
        let reference = reference.trim();
        if has_scheme(reference) {
            return Url::parse(reference);
        }
        if let Some(rest) = reference.strip_prefix("//") {
            return Url::parse(&format!("https://{rest}"));
        }
        let reference = reference.split('#').next().unwrap_or_default();
        let (path, query) = match reference.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (reference, None),
        };
        let path = if path.is_empty() {
            self.path().to_owned()
        } else if path.starts_with('/') {
            path.to_owned()
        } else {
            let directory = &self.path()[..=self.path().rfind('/').unwrap_or(0)];
            format!("{directory}{path}")
        };
        let mut target = remove_dot_segments(&path);
        match (query, reference.is_empty()) {
            (Some(query), _) => {
                target.push('?');
                target.push_str(query);
            }
            // An empty reference is this address itself.
            (None, true) => {
                if let Some(query) = self.query() {
                    target.push('?');
                    target.push_str(query);
                }
            }
            (None, false) => {}
        }
        Url::parse(&format!("https://{}{target}", self.host))
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "https://{}{}", self.host, self.target)
    }
}

/// Whether `reference` starts with a scheme (`https:`, `javascript:`, …).
fn has_scheme(reference: &str) -> bool {
    let end = reference.find([':', '/', '?', '#']).unwrap_or(reference.len());
    let scheme = &reference[..end];
    reference[end..].starts_with(':')
        && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

/// `path` without `.` and `..` segments (RFC 3986, 5.2.4).
fn remove_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    for (index, segment) in segments.iter().enumerate() {
        let last = index + 1 == segments.len();
        match *segment {
            "." => {
                if last {
                    out.push("");
                }
            }
            ".." => {
                out.pop();
                if last {
                    out.push("");
                }
            }
            segment => out.push(segment),
        }
    }
    format!("/{}", out.join("/"))
}

/// `text` percent-encoded for a query or form value: everything but
/// letters, digits and `-._~`.
pub fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A form's body (`application/x-www-form-urlencoded`), or a query.
pub fn form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(name, value)| format!("{}={}", encode_component(name), encode_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `base` with `fields` added as its query (after an existing one).
pub fn with_query(base: &str, fields: &[(&str, &str)]) -> String {
    if fields.is_empty() {
        return base.to_owned();
    }
    let separator = if base.contains('?') { '&' } else { '?' };
    format!("{base}{separator}{}", form(fields))
}

/// `text` percent-decoded (`+` as a space, as in forms); `None` if it
/// isn't valid UTF-8 or a `%` lacks its two hex digits.
pub fn decode_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = bytes.get(index + 1..index + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// The fields of a form or query, decoded; fields that don't decode are
/// left out.
pub fn parse_form(text: &str) -> Vec<(String, String)> {
    text.split('&')
        .filter(|field| !field.is_empty())
        .filter_map(|field| {
            let (name, value) = field.split_once('=').unwrap_or((field, ""));
            Some((decode_component(name)?, decode_component(value)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_addresses_of_host_names_parse() {
        let url = Url::parse("https://api.example.com/v1/accounts?page=2#top").unwrap();
        assert_eq!((url.host(), url.path(), url.query()), ("api.example.com", "/v1/accounts", Some("page=2")));
        assert_eq!(url.to_string(), "https://api.example.com/v1/accounts?page=2");
        assert_eq!(Url::parse("https://api.example.com").unwrap().to_string(), "https://api.example.com/");
        assert_eq!(Url::parse("https://api.example.com:443/x").unwrap().to_string(), "https://api.example.com/x");
        assert_eq!(Url::parse("https://api.example.com?a=b").unwrap().to_string(), "https://api.example.com/?a=b");
        for bad in [
            "http://api.example.com/",
            "https://api.example.com:8443/",
            "https://user@api.example.com/",
            "https:///path",
            "https://api..example.com/",
            "https://-api.example.com/",
            "https://api.example.com/ space",
            "https://[::1]/",
            "ftp://api.example.com/",
        ] {
            assert_eq!(Url::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_redirect_s_location_is_read_relative_to_the_request() {
        let base = Url::parse("https://login.example.com/de/start/page?x=1").unwrap();
        let join = |reference: &str| base.join(reference).map(|url| url.to_string());
        assert_eq!(join("https://api.example.com/home").as_deref(), Some("https://api.example.com/home"));
        assert_eq!(join("//api.example.com/home").as_deref(), Some("https://api.example.com/home"));
        assert_eq!(join("/overview?tab=2").as_deref(), Some("https://login.example.com/overview?tab=2"));
        assert_eq!(join("next").as_deref(), Some("https://login.example.com/de/start/next"));
        assert_eq!(join("../done").as_deref(), Some("https://login.example.com/de/done"));
        assert_eq!(join("./a/../b").as_deref(), Some("https://login.example.com/de/start/b"));
        assert_eq!(join("?y=2").as_deref(), Some("https://login.example.com/de/start/page?y=2"));
        assert_eq!(join("").as_deref(), Some("https://login.example.com/de/start/page?x=1"));
        assert_eq!(join("/../../x").as_deref(), Some("https://login.example.com/x"));
        assert_eq!(join("http://api.example.com/"), None);
        assert_eq!(join("javascript:alert(1)"), None);
        assert_eq!(
            join("/back?to=https://evil.example/").as_deref(),
            Some("https://login.example.com/back?to=https://evil.example/")
        );
    }

    #[test]
    fn forms_are_encoded_and_decoded() {
        assert_eq!(form(&[("user", "erika m"), ("q", "a&b=c/ä")]), "user=erika%20m&q=a%26b%3Dc%2F%C3%A4");
        assert_eq!(with_query("https://a.example/x", &[("p", "1")]), "https://a.example/x?p=1");
        assert_eq!(with_query("https://a.example/x?a=b", &[("p", "1")]), "https://a.example/x?a=b&p=1");
        assert_eq!(with_query("https://a.example/x", &[]), "https://a.example/x");
        assert_eq!(decode_component("a%20b+c%C3%A4"), Some("a b cä".into()));
        assert_eq!(decode_component("bad%2"), None);
        assert_eq!(decode_component("bad%zz"), None);
        assert_eq!(decode_component("%FF"), None);
        assert_eq!(
            parse_form("user=erika%20m&flag&q=a%26b"),
            [("user".into(), "erika m".into()), ("flag".into(), String::new()), ("q".into(), "a&b".into())]
        );
    }
}
