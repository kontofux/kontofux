/* egress.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A plugin's HTTPS requests (`http.send`), made by the host under the
//! plugin's grant.
//!
//! Every request is checked before anything leaves:
//!
//! - `https://` and a host the approval grants, exactly (no IP literal, no
//!   user info, no port but 443, no fragment), only visible ASCII;
//! - no header that frames or routes the request (Host, Content-Length,
//!   Connection, Transfer-Encoding, TE, Upgrade, Keep-Alive, Trailer,
//!   Expect, `Proxy-*`); names are tokens, values one line;
//! - bounded: the URL, the headers, the body, and per operation the number
//!   of requests and the bytes sent and received.
//!
//! The host name is resolved once per operation, by the host; every address
//! the answer holds must be public ([`is_public_address`]), else the
//! request is refused, and the connection goes to exactly those checked
//! addresses (the HTTP client's resolver only hands them out, it never asks
//! DNS itself), so a second, different answer (DNS rebinding) can't reach
//! anything. TLS: rustls with aws-lc-rs and the platform's verifier, the
//! name as SNI. Redirects are not followed (the plugin follows them, each
//! checked again); the response is at most [`Limits::max_response`].
//!
//! In dev mode and tests ([`Destination::TestServer`]) every granted name
//! goes to one loopback server whose certificate must come from a given
//! authority; [`Destination::Offline`] reaches nothing at all.
//!
//! A developer's runner (`kontofux-plugin-dev`) may put a [`Tap`] between
//! the checks and the network, to answer from recorded exchanges or to
//! record them. The plugin host itself never has one.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kontofux_sandbox::address::is_public_address;
use ureq::config::AutoHeaderValue;
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// The bounds of a plugin's HTTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Requests per operation.
    pub max_requests: u32,
    /// Bytes sent and received per operation (bodies).
    pub max_bytes: u64,
    /// One response body.
    pub max_response: u64,
    /// One request body.
    pub max_request_body: usize,
    /// One request, from connecting to the end of the response.
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_requests: 500,
            max_bytes: 128 << 20,
            max_response: 16 << 20,
            max_request_body: 16 << 20,
            timeout: Duration::from_secs(30),
        }
    }
}

/// The least time left in the operation for a request to be made.
const MIN_TIME_LEFT: Duration = Duration::from_secs(1);

/// The longest URL a plugin may send.
const MAX_URL_LEN: usize = 8 << 10;
/// The most headers of a request, and of a response handed back.
const MAX_HEADERS: usize = 100;
/// The longest header name, and value.
const MAX_HEADER_NAME_LEN: usize = 256;
const MAX_HEADER_VALUE_LEN: usize = 8 << 10;

/// Headers a plugin may not set (lowercase): they frame or route the
/// request, which only the host does.
const FORBIDDEN_HEADERS: &[&str] =
    &["host", "content-length", "connection", "transfer-encoding", "te", "upgrade", "keep-alive", "trailer", "expect"];

/// Where a plugin's requests go.
#[derive(Clone, PartialEq, Eq)]
pub enum Destination {
    /// The granted hosts on the internet, at public addresses only.
    Public,
    /// Dev mode and tests: every granted host is this loopback server,
    /// whose certificate must come from the authority `ca` (DER).
    TestServer { address: SocketAddr, ca: Vec<u8> },
    /// Nowhere: the operation needs no network.
    Offline,
}

impl fmt::Debug for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Destination::Public => f.write_str("Public"),
            Destination::TestServer { address, .. } => write!(f, "TestServer({address})"),
            Destination::Offline => f.write_str("Offline"),
        }
    }
}

/// Looks host names up. The system's resolver in the host
/// ([`SystemResolver`]); tests answer themselves.
pub trait Resolve {
    fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>>;
}

/// glibc's resolver (through the standard library).
#[derive(Debug, Default)]
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        Ok((host, 443).to_socket_addrs()?.map(|address| address.ip()).collect())
    }
}

/// Stands between a request's checks and the network, in the developer's
/// runner only (`kontofux-plugin-dev`): it replays recorded exchanges or
/// records the ones made. Only requests that passed every check reach it.
pub trait Tap: Send + Sync {
    /// The answer to `request` instead of the network's (replay), or
    /// `None` to send it. A replaying tap answers every request (an
    /// unknown one with a refusal), and goes with
    /// [`Destination::Offline`], so nothing it lets through goes out.
    fn answer(&self, request: &HttpRequest) -> Option<Result<HttpResponse, HttpError>>;
    /// What the network answered to `request` (recording).
    fn observe(&self, request: &HttpRequest, response: &Result<HttpResponse, HttpError>);
}

/// An HTTP method a plugin may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

/// A plugin's request, as it asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// What came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Why a request wasn't made or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// It breaks a rule; nothing was sent.
    Refused(String),
    Network(String),
    Tls(String),
    TimedOut,
    TooLarge,
    /// The operation's requests or bytes are used up.
    LimitReached,
    Cancelled,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::Refused(why) => write!(f, "refused: {why}"),
            HttpError::Network(why) => write!(f, "network: {why}"),
            HttpError::Tls(why) => write!(f, "TLS: {why}"),
            HttpError::TimedOut => f.write_str("timed out"),
            HttpError::TooLarge => f.write_str("response too large"),
            HttpError::LimitReached => f.write_str("the operation's requests are used up"),
            HttpError::Cancelled => f.write_str("cancelled"),
        }
    }
}

fn refused(why: impl Into<String>) -> HttpError {
    HttpError::Refused(why.into())
}

/// The checked parts of a request's URL.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
}

/// Checks `url` against the granted `hosts` (see the module docs).
fn check_url(url: &str, hosts: &[String]) -> Result<Target, HttpError> {
    if url.len() > MAX_URL_LEN {
        return Err(refused("the URL is too long"));
    }
    if !url.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(refused("the URL may hold only visible ASCII"));
    }
    if url.contains('#') {
        return Err(refused("the URL has a fragment"));
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(refused("only https:// URLs"));
    };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return Err(refused("the URL has user info"));
    }
    let host = match authority.rsplit_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err(refused("only port 443")),
        None => authority,
    };
    if !hosts.iter().any(|granted| granted == host) {
        return Err(refused(format!("{host:?} is not one of the plugin's hosts")));
    }
    Ok(Target { host: host.to_owned() })
}

/// Checks the plugin's headers (see the module docs).
fn check_headers(headers: &[(String, String)]) -> Result<(), HttpError> {
    if headers.len() > MAX_HEADERS {
        return Err(refused("too many headers"));
    }
    for (name, value) in headers {
        let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        if name.is_empty() || name.len() > MAX_HEADER_NAME_LEN || !name.bytes().all(token) {
            return Err(refused("a header name is not a token"));
        }
        let lower = name.to_ascii_lowercase();
        if FORBIDDEN_HEADERS.contains(&lower.as_str()) || lower.starts_with("proxy-") {
            return Err(refused(format!("the header {name} is the host's to set")));
        }
        if value.len() > MAX_HEADER_VALUE_LEN || !value.bytes().all(|b| b == b'\t' || (b' '..=b'~').contains(&b)) {
            return Err(refused(format!("the value of {name} is not one line of visible ASCII")));
        }
    }
    Ok(())
}

/// The most addresses of one name the HTTP client gets (its resolver's
/// own limit).
const MAX_RESOLVED: usize = 16;

/// The checked addresses of each host, shared with the HTTP client's
/// resolver, which hands out nothing else.
type Resolved = Arc<Mutex<HashMap<String, Vec<SocketAddr>>>>;

/// The HTTP client's resolver: only addresses the host checked.
#[derive(Debug)]
struct CheckedResolver {
    resolved: Resolved,
}

impl Resolver for CheckedResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = uri.host().and_then(|host| checked(&self.resolved, host)).ok_or(ureq::Error::HostNotFound)?;
        let mut out = self.empty();
        for address in addresses.into_iter().take(MAX_RESOLVED) {
            if out.try_push(address).is_err() {
                break;
            }
        }
        Ok(out)
    }
}

/// The checked addresses of `host`, if it has any.
fn checked(resolved: &Resolved, host: &str) -> Option<Vec<SocketAddr>> {
    let resolved = resolved.lock().unwrap_or_else(PoisonError::into_inner);
    resolved.get(host).filter(|addresses| !addresses.is_empty()).cloned()
}

/// A plugin's HTTP for one operation.
pub struct Egress {
    hosts: Vec<String>,
    destination: Destination,
    resolver: Box<dyn Resolve>,
    limits: Limits,
    resolved: Resolved,
    agent: Option<ureq::Agent>,
    /// Hosts refused in this operation, and why.
    unreachable: HashMap<String, HttpError>,
    requests: u32,
    bytes: u64,
    tap: Option<Arc<dyn Tap>>,
}

impl fmt::Debug for Egress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Egress")
            .field("hosts", &self.hosts)
            .field("destination", &self.destination)
            .field("requests", &self.requests)
            .field("tapped", &self.tap.is_some())
            .finish_non_exhaustive()
    }
}

impl Egress {
    /// The HTTP of a plugin granted `hosts`, going to `destination`.
    /// Refuses a test server that isn't on loopback.
    pub fn new(
        hosts: Vec<String>,
        destination: Destination,
        resolver: Box<dyn Resolve>,
        limits: Limits,
    ) -> Result<Self, String> {
        if let Destination::TestServer { address, .. } = &destination {
            if !address.ip().is_loopback() {
                return Err(format!("the test server {address} is not on this machine"));
            }
        }
        Ok(Self {
            hosts,
            destination,
            resolver,
            limits,
            resolved: Arc::default(),
            agent: None,
            unreachable: HashMap::new(),
            requests: 0,
            bytes: 0,
            tap: None,
        })
    }

    /// The same, with `tap` between the checks and the network (see
    /// [`Tap`]).
    #[must_use]
    pub fn with_tap(mut self, tap: Option<Arc<dyn Tap>>) -> Self {
        self.tap = tap;
        self
    }

    /// Requests made so far.
    pub fn requests(&self) -> u32 {
        self.requests
    }

    /// Makes `request` if it passes every check (see the module docs);
    /// `cancelled` is asked before anything is sent.
    pub fn send(
        &mut self,
        request: HttpRequest,
        cancelled: bool,
        time_left: Duration,
    ) -> Result<HttpResponse, HttpError> {
        if cancelled {
            return Err(HttpError::Cancelled);
        }
        // Every attempt counts, refused ones too: a plugin can't make the
        // host check (or resolve) without end.
        if self.requests >= self.limits.max_requests {
            return Err(HttpError::LimitReached);
        }
        self.requests += 1;
        // A request needs time left in the operation (it may take up to its
        // own timeout).
        if time_left < MIN_TIME_LEFT {
            return Err(HttpError::LimitReached);
        }
        let target = check_url(&request.url, &self.hosts)?;
        check_headers(&request.headers)?;
        let body_len = request.body.as_ref().map_or(0, Vec::len);
        if body_len > self.limits.max_request_body {
            return Err(refused("the request body is too large"));
        }
        let body_len = body_len as u64;
        if self.bytes.saturating_add(body_len) > self.limits.max_bytes {
            return Err(HttpError::LimitReached);
        }
        if let Some(answer) = self.tap.as_ref().and_then(|tap| tap.answer(&request)) {
            self.bytes += body_len;
            let left = self.limits.max_bytes - self.bytes;
            let answer = answer.and_then(|response| {
                if response.body.len() as u64 > left.min(self.limits.max_response) {
                    return Err(HttpError::TooLarge);
                }
                Ok(response)
            });
            if let Ok(response) = &answer {
                self.bytes = self.bytes.saturating_add(response.body.len() as u64);
            }
            return answer;
        }
        self.resolve(&target.host)?;
        self.bytes += body_len;
        let left = self.limits.max_bytes - self.bytes;
        let tap = self.tap.clone();
        let sent = tap.as_ref().map(|_| request.clone());
        let response = self.run(request, left.min(self.limits.max_response));
        if let (Some(tap), Some(sent)) = (tap, sent) {
            tap.observe(&sent, &response);
        }
        if let Ok(response) = &response {
            self.bytes = self.bytes.saturating_add(response.body.len() as u64);
            log::debug!("plugin request to {} answered {}", target.host, response.status);
        } else if let Err(error) = &response {
            log::debug!("plugin request to {} failed: {error}", target.host);
        }
        response
    }

    /// Resolves `host` once per operation and checks every address.
    fn resolve(&mut self, host: &str) -> Result<(), HttpError> {
        if let Some(refusal) = self.unreachable.get(host) {
            return Err(refusal.clone());
        }
        let result = self.lookup(host);
        // A refusal (a non-public address, no network for the operation)
        // stands for the rest of the operation; a failed lookup may work
        // the next time (each attempt counts against the requests anyway).
        if let Err(refusal @ HttpError::Refused(_)) = &result {
            self.unreachable.insert(host.to_owned(), refusal.clone());
        }
        result
    }

    fn lookup(&mut self, host: &str) -> Result<(), HttpError> {
        let mut resolved = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        if resolved.contains_key(host) {
            return Ok(());
        }
        let addresses = match &self.destination {
            Destination::Offline => return Err(refused("this operation may not reach the network")),
            Destination::TestServer { address, .. } => vec![*address],
            Destination::Public => {
                let found = self.resolver.resolve(host).map_err(|e| HttpError::Network(format!("{host}: {e}")))?;
                if found.is_empty() {
                    return Err(HttpError::Network(format!("{host} has no address")));
                }
                if let Some(private) = found.iter().find(|address| !is_public_address(**address)) {
                    log::warn!("plugin request refused: {host} resolves to the non-public address {private}");
                    return Err(refused(format!("{host} resolves to a non-public address")));
                }
                found.into_iter().map(|ip| SocketAddr::new(ip, 443)).collect()
            }
        };
        resolved.insert(host.to_owned(), addresses);
        Ok(())
    }

    fn agent(&mut self) -> Result<&ureq::Agent, HttpError> {
        if self.agent.is_none() {
            let roots = match &self.destination {
                Destination::TestServer { ca, .. } => {
                    RootCerts::new_with_certs(&[Certificate::from_der(ca).to_owned()])
                }
                Destination::Public | Destination::Offline => RootCerts::PlatformVerifier,
            };
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let tls = TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(roots)
                .unversioned_rustls_crypto_provider(provider)
                .build();
            let config = ureq::config::Config::builder()
                .https_only(true)
                .max_redirects(0)
                .http_status_as_error(false)
                .proxy(None)
                .user_agent(AutoHeaderValue::None)
                .accept(AutoHeaderValue::None)
                .accept_encoding(AutoHeaderValue::None)
                .max_idle_connections(0)
                .max_response_header_size(64 << 10)
                .timeout_global(Some(self.limits.timeout))
                .tls_config(tls)
                .build();
            let resolver = CheckedResolver { resolved: Arc::clone(&self.resolved) };
            self.agent = Some(ureq::Agent::with_parts(config, DefaultConnector::new(), resolver));
        }
        self.agent.as_ref().ok_or_else(|| HttpError::Network("no HTTP client".into()))
    }

    fn run(&mut self, request: HttpRequest, max_body: u64) -> Result<HttpResponse, HttpError> {
        let method = match request.method {
            Method::Get => ureq::http::Method::GET,
            Method::Head => ureq::http::Method::HEAD,
            Method::Post => ureq::http::Method::POST,
            Method::Put => ureq::http::Method::PUT,
            Method::Patch => ureq::http::Method::PATCH,
            Method::Delete => ureq::http::Method::DELETE,
        };
        let mut builder = ureq::http::Request::builder().method(method).uri(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let built = builder.body(request.body.unwrap_or_default()).map_err(|e| refused(e.to_string()))?;
        let mut response = self.agent()?.run(built).map_err(map_error)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .take(MAX_HEADERS)
            .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let body = response.body_mut().with_config().limit(max_body).read_to_vec().map_err(map_error)?;
        Ok(HttpResponse { status, headers, body })
    }
}

fn map_error(error: ureq::Error) -> HttpError {
    match error {
        ureq::Error::Timeout(_) => HttpError::TimedOut,
        ureq::Error::BodyExceedsLimit(_) => HttpError::TooLarge,
        ureq::Error::Tls(why) => HttpError::Tls(why.into()),
        ureq::Error::Rustls(e) => HttpError::Tls(e.to_string()),
        ureq::Error::HostNotFound => HttpError::Network("host not found".into()),
        ureq::Error::Io(e) => match e.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
            Some(tls) => HttpError::Tls(tls.to_string()),
            None => HttpError::Network(e.kind().to_string()),
        },
        ureq::Error::ConnectionFailed => HttpError::Network("connection failed".into()),
        ureq::Error::LargeResponseHeader(..) => HttpError::TooLarge,
        other => HttpError::Network(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        vec!["api.example.com".into(), "login.example.com".into()]
    }

    /// Answers every name with these addresses, counting the lookups.
    struct Answering(Vec<IpAddr>, Arc<Mutex<u32>>);

    impl Resolve for Answering {
        fn resolve(&self, _host: &str) -> io::Result<Vec<IpAddr>> {
            *self.1.lock().unwrap() += 1;
            Ok(self.0.clone())
        }
    }

    /// Answers first with `first`, then with `later`: DNS rebinding.
    struct Rebinding(Mutex<Vec<Vec<IpAddr>>>);

    impl Resolve for Rebinding {
        fn resolve(&self, _host: &str) -> io::Result<Vec<IpAddr>> {
            let mut answers = self.0.lock().unwrap();
            Ok(if answers.len() > 1 { answers.remove(0) } else { answers[0].clone() })
        }
    }

    fn get(url: &str) -> HttpRequest {
        HttpRequest { method: Method::Get, url: url.into(), headers: vec![], body: None }
    }

    fn egress(addresses: &[&str]) -> (Egress, Arc<Mutex<u32>>) {
        let count = Arc::new(Mutex::new(0));
        let addresses = addresses.iter().map(|a| a.parse().unwrap()).collect();
        let resolver = Box::new(Answering(addresses, Arc::clone(&count)));
        (Egress::new(hosts(), Destination::Public, resolver, Limits::default()).unwrap(), count)
    }

    #[test]
    fn urls_must_name_a_granted_host_over_https_on_443() {
        let ok = |url| check_url(url, &hosts()).map(|target| target.host);
        assert_eq!(ok("https://api.example.com/v1/accounts?x=1"), Ok("api.example.com".into()));
        assert_eq!(ok("https://api.example.com"), Ok("api.example.com".into()));
        assert_eq!(ok("https://api.example.com:443/x"), Ok("api.example.com".into()));
        assert_eq!(ok("https://login.example.com?a=b"), Ok("login.example.com".into()));
        for bad in [
            "http://api.example.com/",
            "https://evil.example.com/",
            "https://api.example.com.evil.com/",
            "https://API.example.com/",
            "https://api.example.com:8443/",
            "https://api.example.com:/",
            "https://user@api.example.com/",
            "https://api.example.com@evil.com/",
            "https://api.example.com/#frag",
            "https://api.example.com/ space",
            "https://api.example.com/\n",
            "https://api.example.com/ä",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://api.example.comx/",
            "ftp://api.example.com/",
            "https:/api.example.com/",
            "",
        ] {
            assert!(matches!(ok(bad), Err(HttpError::Refused(_))), "{bad:?}");
        }
        assert!(check_url(&format!("https://api.example.com/{}", "a".repeat(MAX_URL_LEN)), &hosts()).is_err());
    }

    #[test]
    fn framing_and_routing_headers_are_the_host_s() {
        let one = |name: &str, value: &str| check_headers(&[(name.to_owned(), value.to_owned())]);
        assert_eq!(one("Authorization", "Bearer abc"), Ok(()));
        assert_eq!(one("X-Api-Key", "a\tb c"), Ok(()));
        for name in [
            "Host",
            "host",
            "Content-Length",
            "CONNECTION",
            "Transfer-Encoding",
            "TE",
            "Upgrade",
            "Keep-Alive",
            "Trailer",
            "Expect",
            "Proxy-Authorization",
            "proxy-connection",
        ] {
            assert!(matches!(one(name, "x"), Err(HttpError::Refused(_))), "{name}");
        }
        for (name, value) in [("Bad Name", "x"), ("", "x"), ("X", "a\r\nInjected: 1"), ("X", "a\0"), ("X", "ä")] {
            assert!(matches!(one(name, value), Err(HttpError::Refused(_))), "{name:?}: {value:?}");
        }
        let many: Vec<_> = (0..=MAX_HEADERS).map(|i| (format!("X-{i}"), "v".to_owned())).collect();
        assert!(check_headers(&many).is_err());
    }

    /// Nothing is sent to a name that resolves to an address of this
    /// machine, the local network or a special range, even with public ones
    /// beside it.
    #[test]
    fn a_name_resolving_to_a_non_public_address_is_refused() {
        for addresses in [
            &["127.0.0.1"][..],
            &["10.0.0.7"],
            &["169.254.169.254"],
            &["::1"],
            &["fe80::1"],
            &["::ffff:192.168.0.1"],
            &["93.184.215.14", "192.168.1.1"],
            &["2a00:1450:4001:82a::200e", "fd00::1"],
        ] {
            let (mut egress, _) = egress(addresses);
            let result = egress.send(get("https://api.example.com/"), false, Duration::MAX);
            assert!(matches!(result, Err(HttpError::Refused(_))), "{addresses:?}: {result:?}");
        }
        let (mut egress, _) = egress(&[]);
        assert!(matches!(
            egress.send(get("https://api.example.com/"), false, Duration::MAX),
            Err(HttpError::Network(_))
        ));
    }

    /// A name is resolved once per operation: a later answer pointing
    /// elsewhere (DNS rebinding) is never asked for, so it can't reach
    /// anything.
    #[test]
    fn a_name_is_resolved_once_per_operation() {
        let (mut egress, count) = egress(&["127.0.0.1"]);
        for _ in 0..3 {
            assert!(egress.send(get("https://api.example.com/"), false, Duration::MAX).is_err());
        }
        // A refused answer is kept for the operation: asked once.
        assert_eq!(*count.lock().unwrap(), 1);
        assert_eq!(egress.requests(), 3, "refused attempts count");

        let first: IpAddr = "192.0.2.1".parse().unwrap(); // refused (documentation)
        let rebinding = Rebinding(Mutex::new(vec![vec![first], vec!["127.0.0.1".parse().unwrap()]]));
        let mut egress = Egress::new(hosts(), Destination::Public, Box::new(rebinding), Limits::default()).unwrap();
        assert!(matches!(
            egress.send(get("https://api.example.com/"), false, Duration::MAX),
            Err(HttpError::Refused(_))
        ));
        assert!(matches!(
            egress.send(get("https://api.example.com/"), false, Duration::MAX),
            Err(HttpError::Refused(_))
        ));

        // A checked answer is kept: the client's resolver hands out only it.
        let (mut checked, count) = egress_with_kept_answer();
        checked.resolve("api.example.com").unwrap();
        checked.resolve("api.example.com").unwrap();
        assert_eq!(*count.lock().unwrap(), 1);
        let kept = checked.resolved.lock().unwrap().get("api.example.com").cloned();
        assert_eq!(kept, Some(vec!["93.184.215.14:443".parse().unwrap()]));
    }

    /// Fails its first lookup, then answers.
    struct Flaky(Mutex<u32>);

    impl Resolve for Flaky {
        fn resolve(&self, _host: &str) -> io::Result<Vec<IpAddr>> {
            let mut calls = self.0.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                Err(io::Error::other("temporary failure in name resolution"))
            } else {
                Ok(vec!["93.184.215.14".parse().unwrap()])
            }
        }
    }

    #[test]
    fn a_failed_lookup_is_tried_again_and_a_refusal_is_not() {
        let mut flaky =
            Egress::new(hosts(), Destination::Public, Box::new(Flaky(Mutex::new(0))), Limits::default()).unwrap();
        assert!(matches!(flaky.resolve("api.example.com"), Err(HttpError::Network(_))));
        assert_eq!(flaky.resolve("api.example.com"), Ok(()), "the second lookup is made");
        let (mut refusing, count) = egress(&["10.0.0.1"]);
        assert!(matches!(refusing.resolve("api.example.com"), Err(HttpError::Refused(_))));
        assert!(matches!(refusing.resolve("api.example.com"), Err(HttpError::Refused(_))));
        assert_eq!(*count.lock().unwrap(), 1, "a refusal stands");
    }

    fn egress_with_kept_answer() -> (Egress, Arc<Mutex<u32>>) {
        egress(&["93.184.215.14"])
    }

    #[test]
    fn the_client_s_resolver_hands_out_only_checked_addresses() {
        let resolved: Resolved = Arc::default();
        resolved.lock().unwrap().insert("api.example.com".into(), vec!["93.184.215.14:443".parse().unwrap()]);
        resolved.lock().unwrap().insert("empty.example.com".into(), vec![]);
        assert_eq!(checked(&resolved, "api.example.com"), Some(vec!["93.184.215.14:443".parse().unwrap()]));
        assert_eq!(checked(&resolved, "other.example.com"), None);
        assert_eq!(checked(&resolved, "empty.example.com"), None);
    }

    #[test]
    fn offline_reaches_nothing_and_a_test_server_must_be_local() {
        let resolver = || Box::new(SystemResolver) as Box<dyn Resolve>;
        let mut offline = Egress::new(hosts(), Destination::Offline, resolver(), Limits::default()).unwrap();
        assert!(matches!(
            offline.send(get("https://api.example.com/"), false, Duration::MAX),
            Err(HttpError::Refused(_))
        ));
        let remote = Destination::TestServer { address: "93.184.215.14:443".parse().unwrap(), ca: vec![] };
        assert!(Egress::new(hosts(), remote, resolver(), Limits::default()).is_err());
        assert!(matches!(
            offline.send(get("https://api.example.com/"), true, Duration::MAX),
            Err(HttpError::Cancelled)
        ));
    }

    #[test]
    fn requests_and_bytes_are_bounded_per_operation() {
        let limits = Limits { max_requests: 0, ..Limits::default() };
        let mut egress = Egress::new(hosts(), Destination::Offline, Box::new(SystemResolver), limits).unwrap();
        assert_eq!(egress.send(get("https://api.example.com/"), false, Duration::MAX), Err(HttpError::LimitReached));
        // Refused attempts use up the operation's requests too.
        let limits = Limits { max_requests: 2, ..Limits::default() };
        let mut egress = Egress::new(hosts(), Destination::Offline, Box::new(SystemResolver), limits).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                egress.send(get("https://evil.example.com/"), false, Duration::MAX),
                Err(HttpError::Refused(_))
            ));
        }
        assert_eq!(egress.send(get("https://api.example.com/"), false, Duration::MAX), Err(HttpError::LimitReached));
        // No time left in the operation: nothing more is sent.
        let mut egress =
            Egress::new(hosts(), Destination::Offline, Box::new(SystemResolver), Limits::default()).unwrap();
        assert_eq!(egress.send(get("https://api.example.com/"), false, Duration::ZERO), Err(HttpError::LimitReached));
        let limits = Limits { max_bytes: 10, ..Limits::default() };
        let mut egress = Egress::new(hosts(), Destination::Offline, Box::new(SystemResolver), limits).unwrap();
        let big = HttpRequest { body: Some(vec![0; 11]), ..get("https://api.example.com/") };
        assert_eq!(egress.send(big, false, Duration::MAX), Err(HttpError::LimitReached));
        let limits = Limits { max_request_body: 4, ..Limits::default() };
        let mut egress = Egress::new(hosts(), Destination::Offline, Box::new(SystemResolver), limits).unwrap();
        let big = HttpRequest { body: Some(vec![0; 5]), ..get("https://api.example.com/") };
        assert!(matches!(egress.send(big, false, Duration::MAX), Err(HttpError::Refused(_))));
    }

    /// Answers every request with `body`, noting what reached it.
    struct Replaying {
        body: Vec<u8>,
        asked: Mutex<Vec<String>>,
        observed: Mutex<u32>,
    }

    impl Tap for Replaying {
        fn answer(&self, request: &HttpRequest) -> Option<Result<HttpResponse, HttpError>> {
            self.asked.lock().unwrap().push(request.url.clone());
            Some(Ok(HttpResponse { status: 200, headers: vec![], body: self.body.clone() }))
        }

        fn observe(&self, _request: &HttpRequest, _response: &Result<HttpResponse, HttpError>) {
            *self.observed.lock().unwrap() += 1;
        }
    }

    fn tapped(body: &[u8], limits: Limits) -> (Egress, Arc<Replaying>) {
        let tap = Arc::new(Replaying { body: body.to_vec(), asked: Mutex::default(), observed: Mutex::default() });
        let egress = Egress::new(hosts(), Destination::Offline, Box::new(SystemResolver), limits)
            .unwrap()
            .with_tap(Some(Arc::clone(&tap) as Arc<dyn Tap>));
        (egress, tap)
    }

    /// A replaying tap answers offline, without any lookup, but only what
    /// passed every check, and within the operation's bounds.
    #[test]
    fn a_tap_answers_only_checked_requests_within_the_bounds() {
        let (mut egress, tap) = tapped(b"recorded", Limits::default());
        let answered = egress.send(get("https://api.example.com/v1"), false, Duration::MAX).unwrap();
        assert_eq!(answered.body, b"recorded");
        for refused in [
            get("https://evil.example.com/"),
            get("http://api.example.com/"),
            HttpRequest {
                headers: vec![("Host".into(), "evil.example.com".into())],
                ..get("https://api.example.com/")
            },
        ] {
            assert!(matches!(egress.send(refused, false, Duration::MAX), Err(HttpError::Refused(_))));
        }
        assert_eq!(egress.send(get("https://api.example.com/"), true, Duration::MAX), Err(HttpError::Cancelled));
        assert_eq!(*tap.asked.lock().unwrap(), ["https://api.example.com/v1"], "only the checked request reached it");
        assert_eq!(*tap.observed.lock().unwrap(), 0, "nothing went to the network");
        assert_eq!(egress.requests(), 4);

        let (mut small, _) = tapped(&[0; 11], Limits { max_response: 10, ..Limits::default() });
        assert_eq!(small.send(get("https://api.example.com/"), false, Duration::MAX), Err(HttpError::TooLarge));
        let (mut counted, _) = tapped(&[0; 6], Limits { max_bytes: 10, ..Limits::default() });
        assert!(counted.send(get("https://api.example.com/"), false, Duration::MAX).is_ok());
        assert_eq!(counted.send(get("https://api.example.com/"), false, Duration::MAX), Err(HttpError::TooLarge));
        let (mut limited, _) = tapped(b"x", Limits { max_requests: 1, ..Limits::default() });
        assert!(limited.send(get("https://api.example.com/"), false, Duration::MAX).is_ok());
        assert_eq!(limited.send(get("https://api.example.com/"), false, Duration::MAX), Err(HttpError::LimitReached));
    }
}
