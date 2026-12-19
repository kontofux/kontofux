/* http.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! HTTPS through the host: only to the hosts the manifest declares, on
//! port 443, to public addresses. The host does the TLS; it sets the
//! framing headers itself (Host, Content-Length, Connection,
//! Transfer-Encoding and the like are refused) and follows no redirect.
//!
//! [`send`] sends one request as it is. A [`Client`] keeps a session: it
//! sends its cookies back ([`CookieJar`]), adds default headers, and
//! follows redirects, each checked by the host again.
//!
//! Bounds per operation: 500 requests, 128 MiB; a response at most
//! 16 MiB; 30 s per request.

pub use crate::bindings::kontofux::plugin::http::{Header, HttpError, Method, Request, Response};
use crate::bindings::kontofux::plugin::prompts::Cookie;
use crate::cookies::CookieJar;
use crate::sys;
use crate::types::PluginError;
use crate::url::{self, Url};

/// Sends `request` as it is.
pub fn send(request: &Request) -> Result<Response, HttpError> {
    sys::send(request)
}

impl Request {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Request { method, url: url.into(), headers: Vec::new(), body: None }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::Get, url)
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self::new(Method::Post, url)
    }

    /// Adds the header `name: value`.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push(Header { name: name.to_owned(), value: value.to_owned() });
        self
    }

    #[must_use]
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// `fields` as the body, a form (`application/x-www-form-urlencoded`).
    #[must_use]
    pub fn form(self, fields: &[(&str, &str)]) -> Self {
        self.header("Content-Type", "application/x-www-form-urlencoded").body(url::form(fields))
    }

    /// `value` as the body, JSON.
    #[cfg(feature = "json")]
    pub fn json<T: serde::Serialize>(self, value: &T) -> Result<Self, PluginError> {
        let body = serde_json::to_vec(value).map_err(|e| PluginError::Other(format!("can't write JSON: {e}")))?;
        Ok(self.header("Content-Type", "application/json").body(body))
    }

    /// The value of the header `name` (in any case), if it has one.
    pub fn header_value(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|header| header.name.eq_ignore_ascii_case(name)).map(|header| header.value.as_str())
    }
}

impl Response {
    /// The value of the first header `name` (in any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|header| header.name.eq_ignore_ascii_case(name)).map(|header| header.value.as_str())
    }

    /// The values of every header `name` (e.g. `Set-Cookie`).
    pub fn headers_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str())
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// A redirect with a `Location`.
    pub fn is_redirect(&self) -> bool {
        matches!(self.status, 301 | 302 | 303 | 307 | 308) && self.header("location").is_some()
    }

    /// The body as text (UTF-8).
    pub fn text(&self) -> Result<&str, PluginError> {
        std::str::from_utf8(&self.body).map_err(|_| PluginError::Other("the response is not UTF-8 text".into()))
    }

    /// The body read as JSON.
    #[cfg(feature = "json")]
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, PluginError> {
        serde_json::from_slice(&self.body).map_err(|e| PluginError::Other(format!("unexpected JSON: {e}")))
    }

    /// The response if it succeeded (2xx), else the error its status
    /// means: 429 rate limited (with `Retry-After` in seconds), 5xx the
    /// service unavailable, any other an `other` error naming the status.
    pub fn check_status(self) -> Result<Self, PluginError> {
        match self.status {
            200..=299 => Ok(self),
            429 => {
                Err(PluginError::RateLimited(self.header("retry-after").and_then(|after| after.trim().parse().ok())))
            }
            500..=599 => Err(PluginError::ServiceUnavailable),
            status => Err(PluginError::Other(format!("the service answered HTTP {status}"))),
        }
    }
}

/// A session with a website or service: cookies, default headers and
/// redirects.
#[derive(Debug, Clone)]
pub struct Client {
    jar: CookieJar,
    headers: Vec<Header>,
    max_redirects: u8,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

/// Seconds since 1970, for cookies' expiry.
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

impl Client {
    /// A client without cookies that follows up to 5 redirects.
    pub fn new() -> Self {
        Self { jar: CookieJar::new(), headers: Vec::new(), max_redirects: 5 }
    }

    /// A client with the sign-in window's cookies
    /// ([`crate::prompt::interactive_login`]) or those kept in the state.
    pub fn with_cookies(cookies: Vec<Cookie>) -> Self {
        Self { jar: CookieJar::from_cookies(cookies), ..Self::new() }
    }

    /// Sends `name: value` with every request that doesn't set it itself.
    #[must_use]
    pub fn default_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push(Header { name: name.to_owned(), value: value.to_owned() });
        self
    }

    /// Follows at most `max` redirects (0: none, the redirect is the
    /// answer).
    #[must_use]
    pub fn max_redirects(mut self, max: u8) -> Self {
        self.max_redirects = max;
        self
    }

    pub fn cookies(&self) -> &CookieJar {
        &self.jar
    }

    pub fn cookies_mut(&mut self) -> &mut CookieJar {
        &mut self.jar
    }

    pub fn get(&mut self, url: &str) -> Result<Response, HttpError> {
        self.send(Request::get(url))
    }

    pub fn post_form(&mut self, url: &str, fields: &[(&str, &str)]) -> Result<Response, HttpError> {
        self.send(Request::post(url).form(fields))
    }

    #[cfg(feature = "json")]
    pub fn post_json<T: serde::Serialize>(&mut self, url: &str, value: &T) -> Result<Response, PluginError> {
        Ok(self.send(Request::post(url).json(value)?)?)
    }

    /// Sends `request` with the session's cookies and default headers,
    /// keeps the cookies the answers set, and follows redirects: a 303 (and
    /// a 301 or 302 to a POST) as a GET without body, a 307 or 308 as it
    /// was. A redirect to another host loses the `Authorization` header.
    pub fn send(&mut self, mut request: Request) -> Result<Response, HttpError> {
        let mut redirects = 0;
        loop {
            let Some(target) = Url::parse(&request.url) else {
                return Err(HttpError::Refused("not an https:// address of a host name".into()));
            };
            let mut sent = request.clone();
            for header in &self.headers {
                if sent.header_value(&header.name).is_none() {
                    sent.headers.push(header.clone());
                }
            }
            if sent.header_value("cookie").is_none() {
                if let Some(cookies) = self.jar.header(&target, now()) {
                    sent.headers.push(Header { name: "Cookie".into(), value: cookies });
                }
            }
            let response = send(&sent)?;
            for set_cookie in response.headers_named("set-cookie") {
                self.jar.store(&target, set_cookie, now());
            }
            if !response.is_redirect() || redirects >= self.max_redirects {
                return Ok(response);
            }
            let location = response.header("location").unwrap_or_default();
            let Some(next) = target.join(location) else {
                return Err(HttpError::Refused("a redirect to an address that isn't https://".into()));
            };
            redirects += 1;
            let as_get =
                response.status == 303 || (matches!(response.status, 301 | 302) && request.method == Method::Post);
            if as_get {
                request.method = Method::Get;
                request.body = None;
                request.headers.retain(|header| !header.name.eq_ignore_ascii_case("content-type"));
            }
            if next.host() != target.host() {
                request.headers.retain(|header| !header.name.eq_ignore_ascii_case("authorization"));
            }
            request.headers.retain(|header| !header.name.eq_ignore_ascii_case("cookie"));
            request.url = next.to_string();
        }
    }
}
