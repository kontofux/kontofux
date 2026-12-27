/* sign_in.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The sign-in window of website plugins (`kontofux-login-window`): what
//! the app tells it and what it answers, and the rules both ends apply to
//! addresses and cookies (docs/architecture.md §9, "The sign-in window").
//!
//! A website plugin signs in only through this window. The plugin names
//! one of its approved logins ([`crate::prompt::SignInPrompt`]); the app
//! takes everything else from the approved, signed manifest and the
//! connection — the addresses, the field selectors, the hosts, the user
//! name and (only if the user chose to remember it) the password — and
//! sends it to the window as one [`WindowRequest`] on the window's standard
//! input. The window answers once, with a [`WindowReply`] on its standard
//! output: the cookies of the declared `hosts` (never of `login_hosts`
//! only) once the top frame reached the `success` address, or why it
//! ended. The plugin gets only those cookies, never the password.
//!
//! Every function here is pure; the window and the app both apply them, so
//! a compromised window can't hand over more than the declared hosts'
//! cookies.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::plugin::{is_plugin_host_name, MAX_PLUGIN_HOSTS};
use crate::secret::Secret;
use crate::validate::{self, ensure, Validate, MAX_SECRET_LEN};

/// Most cookies the window hands over.
pub const MAX_COOKIES: usize = 256;
/// Most bytes of all cookies together (names, values, domains, paths).
pub const MAX_COOKIE_BYTES: usize = 64 << 10;
/// The longest a sign-in may take: the window ends it then.
pub const MAX_SIGN_IN_SECS: u32 = 15 * 60;
/// Longest address of a login, as in a manifest.
pub const MAX_URL_LEN: usize = 512;
/// Longest field selector of a login form, as in a manifest.
pub const MAX_SELECTOR_LEN: usize = 256;
/// Longest user name the window fills in.
pub const MAX_USERNAME_LEN: usize = 256;
/// Largest certificate authority of a test server (DER).
pub const MAX_TEST_CA_LEN: usize = 64 << 10;
/// Largest window reply frame the app reads: the cookies and a little.
pub const MAX_REPLY_LEN: usize = MAX_COOKIE_BYTES + (16 << 10);

/// The host of `url` if it is an `https://` address on port 443 (none
/// given, or `:443`) whose host is an exact host name
/// ([`is_plugin_host_name`]): no user name, no IP literal, no other port.
/// Path, query and fragment may follow; nothing is decoded, so a host
/// written in another case or percent-encoded is not one.
pub fn https_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    is_plugin_host_name(host).then_some(host)
}

/// Whether `url` is on one of the declared hosts (see [`https_host`]).
pub fn on_declared_host(url: &str, hosts: &[String], login_hosts: &[String]) -> bool {
    https_host(url).is_some_and(|host| hosts.iter().chain(login_hosts).any(|declared| declared == host))
}

/// Whether `url` is the page `prefix` names: it starts with `prefix` and
/// both are https addresses of the same host (so a prefix can never match
/// another host's address).
pub fn is_page(url: &str, prefix: &str) -> bool {
    match (https_host(url), https_host(prefix)) {
        (Some(host), Some(declared)) => host == declared && url.starts_with(prefix),
        _ => false,
    }
}

/// Whether a cookie of `domain` (as a cookie jar keeps it: a host for a
/// host-only cookie, `.` and a domain for a domain cookie) is sent to one
/// of `hosts`: the host itself, or a domain cookie of that host or of a
/// domain above it. A cookie only of a sign-in host (`login_hosts`) is not.
pub fn cookie_is_for(domain: &str, hosts: &[String]) -> bool {
    match domain.strip_prefix('.') {
        Some(parent) => {
            is_plugin_host_name(parent)
                && hosts
                    .iter()
                    .any(|host| host == parent || host.strip_suffix(parent).is_some_and(|start| start.ends_with('.')))
        }
        None => hosts.iter().any(|host| host == domain),
    }
}

/// A cookie of a signed-in session, for the plugin's later requests. Its
/// texts are wiped when dropped; `Debug` shows only its name and domain.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// A host (host-only cookie) or `.` and a domain (domain cookie).
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Seconds since 1970, if not a session cookie.
    pub expires: Option<i64>,
}

impl Cookie {
    /// Bytes it counts against [`MAX_COOKIE_BYTES`].
    pub fn size(&self) -> usize {
        self.name.len() + self.value.len() + self.domain.len() + self.path.len()
    }

    /// Whether its texts are what a cookie may hold: a name, a valid
    /// domain, a path starting with `/`, and no control characters.
    pub fn is_well_formed(&self) -> bool {
        let plain = |text: &str| !text.chars().any(char::is_control);
        let domain = self.domain.strip_prefix('.').unwrap_or(&self.domain);
        !self.name.is_empty()
            && plain(&self.name)
            && plain(&self.value)
            && is_plugin_host_name(domain)
            && self.path.starts_with('/')
            && plain(&self.path)
    }
}

impl Drop for Cookie {
    fn drop(&mut self) {
        self.name.zeroize();
        self.value.zeroize();
        self.domain.zeroize();
        self.path.zeroize();
    }
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie").field("name", &self.name).field("domain", &self.domain).finish_non_exhaustive()
    }
}

/// The cookies of a signed-in session: at most [`MAX_COOKIES`] and
/// [`MAX_COOKIE_BYTES`] in all, each [well formed](Cookie::is_well_formed).
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Cookies(Vec<Cookie>);

/// Why cookies weren't handed over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookiesTooLarge {
    TooMany,
    TooManyBytes,
}

impl Cookies {
    /// The cookies of `all` that are sent to one of `hosts`
    /// ([`cookie_is_for`]) and well formed; the others are dropped (and
    /// wiped). Too many, or too many bytes of them, is an error: a partial
    /// session would fail in confusing ways.
    pub fn for_hosts(all: Vec<Cookie>, hosts: &[String]) -> Result<Self, CookiesTooLarge> {
        let kept: Vec<Cookie> =
            all.into_iter().filter(|cookie| cookie.is_well_formed() && cookie_is_for(&cookie.domain, hosts)).collect();
        if kept.len() > MAX_COOKIES {
            return Err(CookiesTooLarge::TooMany);
        }
        if kept.iter().map(Cookie::size).sum::<usize>() > MAX_COOKIE_BYTES {
            return Err(CookiesTooLarge::TooManyBytes);
        }
        Ok(Cookies(kept))
    }

    /// Whether every cookie is sent to one of `hosts`.
    pub fn all_for(&self, hosts: &[String]) -> bool {
        self.0.iter().all(|cookie| cookie_is_for(&cookie.domain, hosts))
    }

    pub fn as_slice(&self) -> &[Cookie] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<Cookie> {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Validate for Cookies {
    fn validate(&self) -> validate::Result {
        ensure(self.0.len() <= MAX_COOKIES, "cookies", "too many")?;
        ensure(self.0.iter().map(Cookie::size).sum::<usize>() <= MAX_COOKIE_BYTES, "cookies", "too large")?;
        ensure(self.0.iter().all(Cookie::is_well_formed), "cookies", "not a valid cookie")
    }
}

/// Where the window's own proxy sends the declared hosts.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum WindowNetwork {
    /// The real hosts, at public addresses only: never in dev mode.
    Live,
    /// Dev mode's demo login page, which the window serves itself on
    /// loopback, for the demo website plugin.
    Demo,
    /// Dev mode's loopback test server (`KONTOFUX_PLUGIN_TEST_SERVER`):
    /// every declared host goes to `127.0.0.1:port`, trusted only with the
    /// certificate authority `ca` (DER).
    TestServer { port: u16, ca: Vec<u8> },
}

/// How the window fills in the login form: the page and the fields'
/// CSS selectors, from the approved manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fill {
    /// The address prefix of the page with the form.
    pub page: String,
    pub username: String,
    pub password: String,
}

/// The window's texts, worded and translated by the app.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowTexts {
    /// E.g. "Sign In to Amex Gold", naming the connection and plugin.
    pub title: String,
    /// The Cancel button.
    pub cancel: String,
    /// Shown when the window stopped a page outside the sign-in.
    pub blocked: String,
}

/// Everything the window gets (see the module documentation).
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowRequest {
    pub texts: WindowTexts,
    /// The page the window opens.
    pub start: String,
    /// The address prefix that means "signed in".
    pub success: String,
    pub fill: Fill,
    /// The hosts whose cookies the plugin gets.
    pub hosts: Vec<String>,
    /// The hosts the window may also show (sign-in pages, their scripts).
    pub login_hosts: Vec<String>,
    /// The user name to fill in, if any.
    pub username: Option<String>,
    /// The remembered password to fill in, if the user chose to remember
    /// it.
    pub password: Option<Secret>,
    pub network: WindowNetwork,
    /// When the window gives up, in seconds (at most
    /// [`MAX_SIGN_IN_SECS`]).
    pub timeout_secs: u32,
    /// Whether the window is shown. Always `true` from the app; only a
    /// debug build of the window accepts `false` (its own tests, which
    /// must not put windows on the developer's screen).
    pub shown: bool,
}

/// How a sign-in ended without being signed in.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum WindowEnd {
    /// The user cancelled or closed the window.
    Cancelled,
    /// Nobody finished the sign-in in time.
    TimedOut,
    /// A certificate error, or the page left the declared hosts.
    Refused,
    /// The window couldn't do its job here (no display, the web engine
    /// failed, too many cookies).
    Unavailable,
}

/// The window's one answer.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum WindowReply {
    SignedIn {
        /// The cookies of the declared hosts.
        cookies: Cookies,
        /// The form page loaded, but a declared field wasn't found: the
        /// site changed (the user signed in by hand).
        fields_missing: bool,
        /// The window filled in the request's password and the form page
        /// didn't load again after that: the site took that password (as
        /// far as the window can tell; it never reads what the user typed).
        password_worked: bool,
    },
    Ended {
        end: WindowEnd,
        fields_missing: bool,
    },
}

fn hosts(field: &'static str, hosts: &[String], min: usize) -> validate::Result {
    ensure((min..=MAX_PLUGIN_HOSTS).contains(&hosts.len()), field, "too few or too many")?;
    ensure(hosts.iter().all(|host| is_plugin_host_name(host)), field, "not a host name")?;
    ensure(hosts.iter().enumerate().all(|(index, host)| !hosts[..index].contains(host)), field, "repeated")
}

/// An address of a login: short, visible ASCII, no fragment or backslash,
/// on a declared host.
fn address(field: &'static str, url: &str, request: &WindowRequest) -> validate::Result {
    ensure(url.len() <= MAX_URL_LEN, field, "too long")?;
    ensure(url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\' && b != b'#'), field, "not a plain address")?;
    ensure(url.strip_prefix("https://").is_some_and(|rest| rest.contains('/')), field, "has no path")?;
    ensure(on_declared_host(url, &request.hosts, &request.login_hosts), field, "not on a declared host")
}

fn selector(field: &'static str, text: &str) -> validate::Result {
    ensure(!text.trim().is_empty(), field, "empty")?;
    validate::line_within(field, text, MAX_SELECTOR_LEN)
}

impl Validate for WindowRequest {
    fn validate(&self) -> validate::Result {
        for (field, text) in [
            ("window.title", &self.texts.title),
            ("window.cancel", &self.texts.cancel),
            ("window.blocked", &self.texts.blocked),
        ] {
            ensure(!text.is_empty(), field, "empty")?;
            validate::line(field, text)?;
        }
        hosts("window.hosts", &self.hosts, 1)?;
        hosts("window.login_hosts", &self.login_hosts, 0)?;
        ensure(self.login_hosts.iter().all(|host| !self.hosts.contains(host)), "window.login_hosts", "repeats a host")?;
        address("window.start", &self.start, self)?;
        address("window.success", &self.success, self)?;
        address("window.fill.page", &self.fill.page, self)?;
        selector("window.fill.username", &self.fill.username)?;
        selector("window.fill.password", &self.fill.password)?;
        if let Some(username) = &self.username {
            validate::line_within("window.username", username, MAX_USERNAME_LEN)?;
        }
        if let Some(password) = &self.password {
            ensure(!password.is_empty(), "window.password", "empty")?;
            validate::text("window.password", password.expose(), MAX_SECRET_LEN)?;
        }
        if let WindowNetwork::TestServer { port, ca } = &self.network {
            ensure(*port != 0, "window.network", "no port")?;
            ensure((1..=MAX_TEST_CA_LEN).contains(&ca.len()), "window.network", "no or too large a certificate")?;
        }
        ensure((1..=MAX_SIGN_IN_SECS).contains(&self.timeout_secs), "window.timeout", "out of range")
    }
}

impl Validate for WindowReply {
    fn validate(&self) -> validate::Result {
        match self {
            WindowReply::SignedIn { cookies, .. } => cookies.validate(),
            WindowReply::Ended { .. } => Ok(()),
        }
    }
}

impl crate::framing::Message for WindowRequest {
    const LARGE_VARIANTS: &'static [u32] = &[];
}

impl crate::framing::Message for WindowReply {
    const LARGE_VARIANTS: &'static [u32] = &[];
}

#[cfg(test)]
mod tests;
