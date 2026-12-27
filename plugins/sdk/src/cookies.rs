/* cookies.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! A cookie jar for a website plugin's session (RFC 6265, the parts a
//! session needs): cookies from `Set-Cookie` and from the sign-in window,
//! sent back to the hosts and paths they belong to until they expire.
//!
//! The plugin host lets a plugin reach only its declared hosts, so the jar
//! doesn't consult a public suffix list: a cookie for a domain is taken if
//! the request's host lies in it.

use crate::bindings::kontofux::plugin::prompts::Cookie;
use crate::url::Url;

/// The most cookies a jar keeps; beyond, the oldest go.
const MAX_COOKIES: usize = 200;
/// The longest name and value of one cookie together.
const MAX_COOKIE_LEN: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stored {
    cookie: Cookie,
    /// Only for exactly its host, not for the domain below it.
    host_only: bool,
}

/// A website session's cookies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CookieJar {
    /// Oldest first.
    cookies: Vec<Stored>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// A jar with `cookies` (from the sign-in window, or kept in the
    /// login's state). A `domain` starting with `.` is for the whole
    /// domain, else only for that host.
    pub fn from_cookies(cookies: Vec<Cookie>) -> Self {
        let mut jar = Self::new();
        for mut cookie in cookies {
            let host_only = !cookie.domain.starts_with('.');
            cookie.domain = cookie.domain.trim_start_matches('.').to_ascii_lowercase();
            if !cookie.name.is_empty()
                && !cookie.domain.is_empty()
                && cookie.name.len() + cookie.value.len() <= MAX_COOKIE_LEN
            {
                jar.put(Stored { cookie, host_only });
            }
        }
        jar
    }

    /// The cookies, as [`Self::from_cookies`] takes them back.
    pub fn cookies(&self) -> Vec<Cookie> {
        self.cookies
            .iter()
            .map(|stored| {
                let mut cookie = stored.cookie.clone();
                if !stored.host_only {
                    cookie.domain = format!(".{}", cookie.domain);
                }
                cookie
            })
            .collect()
    }

    /// The value of the cookie `name`, if the jar has one.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.cookies.iter().rev().find(|stored| stored.cookie.name == name).map(|stored| stored.cookie.value.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Takes the cookie a response to `url` set (`header`, one
    /// `Set-Cookie` value); `now` in seconds since 1970. A cookie for a
    /// domain `url`'s host isn't in is ignored; one that expired removes
    /// the jar's cookie of that name.
    pub fn store(&mut self, url: &Url, header: &str, now: i64) {
        let Some(stored) = parse_set_cookie(url, header, now) else { return };
        if stored.cookie.expires.is_some_and(|expires| expires <= now) {
            self.cookies.retain(|kept| !same(kept, &stored));
            return;
        }
        self.put(stored);
    }

    fn put(&mut self, stored: Stored) {
        self.cookies.retain(|kept| !same(kept, &stored));
        self.cookies.push(stored);
        if self.cookies.len() > MAX_COOKIES {
            self.cookies.remove(0);
        }
    }

    /// The `Cookie` header for a request to `url` at `now`, if any cookie
    /// is for it: longer paths first.
    pub fn header(&self, url: &Url, now: i64) -> Option<String> {
        let mut matching: Vec<&Stored> = self
            .cookies
            .iter()
            .filter(|stored| stored.cookie.expires.is_none_or(|expires| expires > now))
            .filter(|stored| domain_matches(url.host(), &stored.cookie.domain, stored.host_only))
            .filter(|stored| path_matches(url.path(), &stored.cookie.path))
            .collect();
        if matching.is_empty() {
            return None;
        }
        // Stable: of the same path length, the older first.
        matching.sort_by_key(|stored| std::cmp::Reverse(stored.cookie.path.len()));
        Some(
            matching
                .iter()
                .map(|stored| format!("{}={}", stored.cookie.name, stored.cookie.value))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// Removes the cookies expired at `now`.
    pub fn remove_expired(&mut self, now: i64) {
        self.cookies.retain(|stored| stored.cookie.expires.is_none_or(|expires| expires > now));
    }
}

fn same(a: &Stored, b: &Stored) -> bool {
    a.cookie.name == b.cookie.name && a.cookie.domain == b.cookie.domain && a.cookie.path == b.cookie.path
}

fn domain_matches(host: &str, domain: &str, host_only: bool) -> bool {
    let host = host.to_ascii_lowercase();
    if host_only {
        return host == domain;
    }
    host == domain || host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

fn path_matches(path: &str, cookie_path: &str) -> bool {
    path == cookie_path
        || (path.starts_with(cookie_path) && (cookie_path.ends_with('/') || path[cookie_path.len()..].starts_with('/')))
}

/// The default path of a cookie set by a response to `path`: its
/// directory.
fn default_path(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(end) => path[..end].to_owned(),
    }
}

fn parse_set_cookie(url: &Url, header: &str, now: i64) -> Option<Stored> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
    if name.is_empty() || name.len() + value.len() > MAX_COOKIE_LEN || name.contains(['\r', '\n']) {
        return None;
    }
    let (mut domain, mut path, mut secure, mut http_only) = (None, None, false, false);
    let (mut max_age, mut expires) = (None, None);
    for attribute in parts {
        let (key, argument) = attribute.split_once('=').unwrap_or((attribute, ""));
        let argument = argument.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "domain" if !argument.is_empty() => domain = Some(argument.trim_start_matches('.').to_ascii_lowercase()),
            "path" if argument.starts_with('/') => path = Some(argument.to_owned()),
            "secure" => secure = true,
            "httponly" => http_only = true,
            "max-age" => {
                max_age =
                    argument
                        .parse::<i64>()
                        .ok()
                        .map(|seconds| if seconds <= 0 { i64::MIN } else { now.saturating_add(seconds) })
            }
            "expires" => expires = parse_http_date(argument),
            _ => {}
        }
    }
    let host_only = domain.is_none();
    let domain = match domain {
        Some(domain) if domain_matches(url.host(), &domain, false) => domain,
        Some(_) => return None,
        None => url.host().to_ascii_lowercase(),
    };
    Some(Stored {
        cookie: Cookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain,
            path: path.unwrap_or_else(|| default_path(url.path())),
            secure,
            http_only,
            expires: max_age.or(expires),
        },
        host_only,
    })
}

/// Seconds since 1970 of an HTTP date: `Sun, 06 Nov 1994 08:49:37 GMT`,
/// also with dashes between day, month and year (as many servers send it).
pub(crate) fn parse_http_date(text: &str) -> Option<i64> {
    let text = text.split_once(',').map_or(text, |(_, rest)| rest).trim();
    let mut fields = text.split([' ', '-']).filter(|field| !field.is_empty());
    let day: i64 = fields.next()?.parse().ok()?;
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
        .iter()
        .position(|name| fields.clone().next().is_some_and(|field| field.to_ascii_lowercase().starts_with(name)))?;
    fields.next();
    let mut year: i64 = fields.next()?.parse().ok()?;
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    let mut time = fields.next()?.split(':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = crate::money::days_from_civil(year, month as u32 + 1, day as u32);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    const NOW: i64 = 1_766_000_000;

    #[test]
    fn a_cookie_goes_back_to_its_host_and_path() {
        let mut jar = CookieJar::new();
        jar.store(&url("https://login.example.com/de/start"), "session=abc; Path=/; Secure; HttpOnly", NOW);
        jar.store(&url("https://login.example.com/de/start"), "lang=de", NOW);
        assert_eq!(jar.header(&url("https://login.example.com/de/x"), NOW).as_deref(), Some("lang=de; session=abc"));
        assert_eq!(jar.header(&url("https://login.example.com/other"), NOW).as_deref(), Some("session=abc"));
        assert_eq!(jar.header(&url("https://api.example.com/"), NOW), None, "host-only");
        assert_eq!(jar.header(&url("https://login.example.com/dex"), NOW).as_deref(), Some("session=abc"));
        assert_eq!(jar.get("session"), Some("abc"));
    }

    #[test]
    fn a_domain_cookie_reaches_the_domain_s_hosts_only() {
        let mut jar = CookieJar::new();
        jar.store(&url("https://login.example.com/"), "id=1; Domain=.example.com; Path=/", NOW);
        jar.store(&url("https://login.example.com/"), "evil=1; Domain=other.com", NOW);
        jar.store(&url("https://login.example.com/"), "sibling=1; Domain=api.example.com", NOW);
        assert_eq!(jar.header(&url("https://api.example.com/x"), NOW).as_deref(), Some("id=1"));
        assert_eq!(jar.header(&url("https://example.com/x"), NOW).as_deref(), Some("id=1"));
        assert_eq!(jar.header(&url("https://badexample.com/x"), NOW), None);
        assert_eq!(jar.cookies().len(), 1, "cookies for domains the host isn't in are ignored");
    }

    #[test]
    fn cookies_expire_and_are_replaced() {
        let mut jar = CookieJar::new();
        let page = url("https://login.example.com/");
        jar.store(&page, "a=1; Max-Age=60", NOW);
        jar.store(&page, "b=1; Expires=Wed, 21 Oct 2015 07:28:00 GMT", NOW);
        jar.store(&page, "c=old", NOW);
        jar.store(&page, "c=new", NOW);
        assert_eq!(jar.header(&page, NOW).as_deref(), Some("a=1; c=new"));
        assert_eq!(jar.header(&page, NOW + 61).as_deref(), Some("c=new"));
        jar.store(&page, "c=; Max-Age=0", NOW);
        assert_eq!(jar.header(&page, NOW).as_deref(), Some("a=1"));
        jar.remove_expired(NOW + 61);
        assert!(jar.is_empty());
    }

    #[test]
    fn the_sign_in_window_s_cookies_round_trip() {
        let cookie = |name: &str, domain: &str| Cookie {
            name: name.into(),
            value: "v".into(),
            domain: domain.into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            expires: None,
        };
        let jar = CookieJar::from_cookies(vec![cookie("host", "login.example.com"), cookie("domain", ".example.com")]);
        assert_eq!(jar.header(&url("https://login.example.com/"), NOW).as_deref(), Some("host=v; domain=v"));
        assert_eq!(jar.header(&url("https://api.example.com/"), NOW).as_deref(), Some("domain=v"));
        assert_eq!(CookieJar::from_cookies(jar.cookies()), jar);
    }

    #[test]
    fn http_dates_are_read() {
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("tomorrow"), None);
        assert_eq!(parse_http_date("Sun, 32 Nov 1994 08:49:37 GMT"), None);
    }

    #[test]
    fn malformed_cookies_are_ignored() {
        let mut jar = CookieJar::new();
        let page = url("https://login.example.com/");
        for bad in ["novalue", "=x", &format!("big={}", "x".repeat(MAX_COOKIE_LEN))] {
            jar.store(&page, bad, NOW);
        }
        assert!(jar.is_empty());
        for index in 0..MAX_COOKIES + 5 {
            jar.store(&page, &format!("c{index}=1"), NOW);
        }
        assert_eq!(jar.cookies().len(), MAX_COOKIES);
        assert_eq!(jar.get("c0"), None, "the oldest went");
    }
}
