/* fixture.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Recorded HTTP exchanges: a plugin's fixtures, one TOML file each,
//! written by `kontofux-plugin-dev --record` (scrubbed, [`crate::scrub`]) or
//! by hand (preferred: made-up data), and replayed by the [`FakeHost`]
//! and `kontofux-plugin-dev --replay`.
//!
//! ```toml
//! # Free comments.
//! [request]
//! method = "GET"
//! url = "https://api.example.com/v1/accounts"
//! headers = [["accept", "application/json"]]   # optional; not matched
//! # body = "…" or body_base64 = "…"            # optional; matched
//!
//! [response]
//! status = 200
//! headers = [["content-type", "application/json"]]
//! body = '''
//! {"accounts": []}
//! '''
//! ```
//!
//! A request is answered by the first exchange not used yet whose method,
//! address and body are the request's ([`Replay::answer`]); each exchange
//! answers once. Headers aren't compared: cookies and tokens differ from
//! run to run.
//!
//! [`FakeHost`]: crate::FakeHost

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use base64ct::{Base64, Encoding};
use kontofux_plugin_sdk::http::Method;
use serde::{Deserialize, Serialize};

/// The most exchanges a directory may hold.
pub const MAX_EXCHANGES: usize = 1000;
/// The longest fixture file, in bytes.
pub const MAX_FILE_LEN: u64 = 24 << 20;

/// A request as it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// A response as it came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// One request and its response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub request: RecordedRequest,
    pub response: RecordedResponse,
}

/// Why fixtures couldn't be read or written.
#[derive(Debug)]
pub enum FixtureError {
    Io(PathBuf, std::io::Error),
    /// A file that isn't a fixture, and why.
    Invalid(PathBuf, String),
    TooMany,
}

impl fmt::Display for FixtureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FixtureError::Io(path, error) => write!(f, "{}: {error}", path.display()),
            FixtureError::Invalid(path, why) => write!(f, "{}: {why}", path.display()),
            FixtureError::TooMany => write!(f, "more than {MAX_EXCHANGES} fixtures"),
        }
    }
}

impl std::error::Error for FixtureError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    request: FileRequest,
    response: FileResponse,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRequest {
    method: String,
    url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<[String; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_base64: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileResponse {
    status: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<[String; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_base64: Option<String>,
}

/// A method's name in a fixture.
pub fn method_name(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Head => "HEAD",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Patch => "PATCH",
        Method::Delete => "DELETE",
    }
}

fn method(name: &str) -> Option<Method> {
    [Method::Get, Method::Head, Method::Post, Method::Put, Method::Patch, Method::Delete]
        .into_iter()
        .find(|method| method_name(*method) == name)
}

fn body_from(text: Option<String>, base64: Option<String>) -> Result<Option<Vec<u8>>, String> {
    match (text, base64) {
        (Some(_), Some(_)) => Err("both body and body_base64".into()),
        (Some(text), None) => Ok(Some(text.into_bytes())),
        (None, Some(encoded)) => {
            let compact: String = encoded.split_whitespace().collect();
            Base64::decode_vec(&compact).map(Some).map_err(|_| "body_base64 is not base64".into())
        }
        (None, None) => Ok(None),
    }
}

fn body_to(body: &[u8]) -> (Option<String>, Option<String>) {
    match std::str::from_utf8(body) {
        Ok(text) => (Some(text.to_owned()), None),
        Err(_) => (None, Some(Base64::encode_string(body))),
    }
}

fn pairs(headers: Vec<[String; 2]>) -> Vec<(String, String)> {
    headers.into_iter().map(|[name, value]| (name, value)).collect()
}

fn arrays(headers: &[(String, String)]) -> Vec<[String; 2]> {
    headers.iter().map(|(name, value)| [name.clone(), value.clone()]).collect()
}

/// The exchange a fixture file's `text` describes.
pub fn parse(text: &str) -> Result<Exchange, String> {
    let file: File = toml::from_str(text).map_err(|e| e.message().to_owned())?;
    let request = file.request;
    let method = method(&request.method).ok_or_else(|| format!("unknown method {:?}", request.method))?;
    let request = RecordedRequest {
        method,
        url: request.url,
        headers: pairs(request.headers),
        body: body_from(request.body, request.body_base64)?,
    };
    let response = file.response;
    let response = RecordedResponse {
        status: response.status,
        headers: pairs(response.headers),
        body: body_from(response.body, response.body_base64)?.unwrap_or_default(),
    };
    Ok(Exchange { request, response })
}

/// `exchange` as a fixture file's text.
pub fn to_text(exchange: &Exchange) -> String {
    let (body, body_base64) = match &exchange.request.body {
        Some(body) => body_to(body),
        None => (None, None),
    };
    let request = FileRequest {
        method: method_name(exchange.request.method).to_owned(),
        url: exchange.request.url.clone(),
        headers: arrays(&exchange.request.headers),
        body,
        body_base64,
    };
    let (body, body_base64) = body_to(&exchange.response.body);
    let response = FileResponse {
        status: exchange.response.status,
        headers: arrays(&exchange.response.headers),
        body: body.filter(|text| !text.is_empty()),
        body_base64,
    };
    toml::to_string(&File { request, response }).expect("a fixture is plain TOML")
}

/// The exchanges in `dir`: its regular `*.toml` files but
/// [`SCRUB_SETTINGS`], in the order of their names (symbolic links are not
/// followed).
pub fn read_dir(dir: &Path) -> Result<Vec<Exchange>, FixtureError> {
    let entries = fs::read_dir(dir).map_err(|e| FixtureError::Io(dir.to_owned(), e))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| FixtureError::Io(dir.to_owned(), e))?;
        let path = entry.path();
        let regular = entry.file_type().map_err(|e| FixtureError::Io(path.clone(), e))?.is_file();
        let settings = path.file_name().is_some_and(|name| name == SCRUB_SETTINGS);
        if regular && !settings && path.extension().is_some_and(|extension| extension == "toml") {
            paths.push(path);
            if paths.len() > MAX_EXCHANGES {
                return Err(FixtureError::TooMany);
            }
        }
    }
    paths.sort();
    paths.into_iter().map(|path| read_file(&path)).collect()
}

fn read_file(path: &Path) -> Result<Exchange, FixtureError> {
    let file = fs::File::open(path).map_err(|e| FixtureError::Io(path.to_owned(), e))?;
    let mut text = String::new();
    file.take(MAX_FILE_LEN + 1).read_to_string(&mut text).map_err(|e| FixtureError::Io(path.to_owned(), e))?;
    if text.len() as u64 > MAX_FILE_LEN {
        return Err(FixtureError::Invalid(path.to_owned(), "too large".into()));
    }
    parse(&text).map_err(|why| FixtureError::Invalid(path.to_owned(), why))
}

/// A file name for the `index`th exchange: its number, method and host.
pub fn file_name(index: usize, exchange: &Exchange) -> String {
    let host = exchange.request.url.strip_prefix("https://").unwrap_or_default();
    let host: String = host
        .chars()
        .take_while(|c| !matches!(c, '/' | '?' | ':'))
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        .take(64)
        .collect();
    let method = method_name(exchange.request.method).to_ascii_lowercase();
    format!("{:03}-{method}-{host}.toml", index + 1)
}

/// Writes `exchanges` into `dir` (which must exist), one new file each;
/// never replaces a file. Readable by the owner only: until someone has
/// reviewed them, recorded fixtures may still hold something personal.
pub fn write_dir(dir: &Path, exchanges: &[Exchange]) -> Result<Vec<PathBuf>, FixtureError> {
    let mut written = Vec::with_capacity(exchanges.len());
    for (index, exchange) in exchanges.iter().enumerate() {
        let path = dir.join(file_name(index, exchange));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path).map_err(|e| FixtureError::Io(path.clone(), e))?;
        std::io::Write::write_all(&mut file, to_text(exchange).as_bytes())
            .map_err(|e| FixtureError::Io(path.clone(), e))?;
        written.push(path);
    }
    Ok(written)
}

/// Answers requests from recorded exchanges (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct Replay {
    exchanges: Vec<Exchange>,
    used: Vec<bool>,
    /// The names the recording scrubbed besides the default ones.
    secret_fields: Vec<String>,
}

/// The file of a fixture directory that says how its exchanges were
/// scrubbed: `secret_fields = ["…"]`, the names given to
/// `kontofux-plugin-dev --record --secret-field`, so a replay brings its
/// requests into the same form.
pub const SCRUB_SETTINGS: &str = "scrub.toml";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrubSettings {
    #[serde(default)]
    pub secret_fields: Vec<String>,
}

/// The scrub settings of the fixture directory `dir` (none if it has no
/// [`SCRUB_SETTINGS`]).
pub fn read_scrub_settings(dir: &Path) -> Result<ScrubSettings, FixtureError> {
    let path = dir.join(SCRUB_SETTINGS);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ScrubSettings::default()),
        Err(e) => return Err(FixtureError::Io(path, e)),
        Ok(metadata) if !metadata.is_file() => return Err(FixtureError::Invalid(path, "not a regular file".into())),
        Ok(_) => {}
    }
    let mut text = String::new();
    fs::File::open(&path)
        .and_then(|file| file.take(64 << 10).read_to_string(&mut text))
        .map_err(|e| FixtureError::Io(path.clone(), e))?;
    toml::from_str(&text).map_err(|e| FixtureError::Invalid(path, e.message().to_owned()))
}

/// Writes `settings` into the fixture directory `dir`, never replacing a
/// file.
pub fn write_scrub_settings(dir: &Path, settings: &ScrubSettings) -> Result<PathBuf, FixtureError> {
    let path = dir.join(SCRUB_SETTINGS);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let text = toml::to_string(settings).expect("plain TOML");
    let mut file = options.open(&path).map_err(|e| FixtureError::Io(path.clone(), e))?;
    std::io::Write::write_all(&mut file, text.as_bytes()).map_err(|e| FixtureError::Io(path.clone(), e))?;
    Ok(path)
}

impl Replay {
    pub fn new(exchanges: Vec<Exchange>) -> Self {
        let used = vec![false; exchanges.len()];
        Self { exchanges, used, secret_fields: Vec::new() }
    }

    /// The same, the recording having scrubbed also the fields named
    /// `secret_fields`.
    #[must_use]
    pub fn with_secret_fields(mut self, secret_fields: Vec<String>) -> Self {
        self.secret_fields = secret_fields;
        self
    }

    /// The names the recording scrubbed besides the default ones.
    pub fn secret_fields(&self) -> &[String] {
        &self.secret_fields
    }

    /// The exchanges of the fixture directory `dir` ([`read_dir`]).
    /// With the directory's [`SCRUB_SETTINGS`].
    pub fn from_dir(dir: impl AsRef<Path>) -> Result<Self, FixtureError> {
        let dir = dir.as_ref();
        let settings = read_scrub_settings(dir)?;
        Ok(Self::new(read_dir(dir)?).with_secret_fields(settings.secret_fields))
    }

    /// The response of the first unused exchange whose method, address
    /// and body are `request`'s (no body and an empty one are the same),
    /// marking it used; `None` if there is none.
    pub fn answer(&mut self, request: &RecordedRequest) -> Option<RecordedResponse> {
        let body = |body: &Option<Vec<u8>>| body.as_deref().unwrap_or_default().to_vec();
        let wanted = body(&request.body);
        let index = self.exchanges.iter().enumerate().position(|(index, exchange)| {
            !self.used[index]
                && exchange.request.method == request.method
                && exchange.request.url == request.url
                && body(&exchange.request.body) == wanted
        })?;
        self.used[index] = true;
        Some(self.exchanges[index].response.clone())
    }

    /// The exchanges no request used, as `METHOD url`.
    pub fn unused(&self) -> Vec<String> {
        self.exchanges
            .iter()
            .zip(&self.used)
            .filter(|(_, used)| !**used)
            .map(|(exchange, _)| format!("{} {}", method_name(exchange.request.method), exchange.request.url))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(method: Method, url: &str, body: Option<&[u8]>, answer: &str) -> Exchange {
        Exchange {
            request: RecordedRequest {
                method,
                url: url.into(),
                headers: vec![("accept".into(), "application/json".into())],
                body: body.map(<[u8]>::to_vec),
            },
            response: RecordedResponse {
                status: 200,
                headers: vec![("content-type".into(), "text/plain".into())],
                body: answer.as_bytes().to_vec(),
            },
        }
    }

    fn request(method: Method, url: &str, body: Option<&[u8]>) -> RecordedRequest {
        RecordedRequest {
            method,
            url: url.into(),
            headers: vec![("x-other".into(), "differs".into())],
            body: body.map(<[u8]>::to_vec),
        }
    }

    fn body(response: Option<RecordedResponse>) -> Option<String> {
        response.map(|response| String::from_utf8(response.body).unwrap())
    }

    #[test]
    fn a_request_gets_the_first_unused_exchange_of_its_method_address_and_body() {
        let url = "https://api.example.com/v1/status";
        let mut replay = Replay::new(vec![
            exchange(Method::Get, url, None, "first"),
            exchange(Method::Get, url, None, "second"),
            exchange(Method::Post, url, Some(b"a=1"), "posted 1"),
            exchange(Method::Post, url, Some(b"a=2"), "posted 2"),
        ]);
        assert_eq!(body(replay.answer(&request(Method::Post, url, Some(b"a=2")))).as_deref(), Some("posted 2"));
        assert_eq!(body(replay.answer(&request(Method::Get, url, None))).as_deref(), Some("first"));
        assert_eq!(body(replay.answer(&request(Method::Get, url, Some(b"")))).as_deref(), Some("second"));
        assert_eq!(replay.answer(&request(Method::Get, url, None)), None, "each exchange answers once");
        assert_eq!(replay.answer(&request(Method::Post, url, Some(b"a=3"))), None, "another body");
        assert_eq!(replay.answer(&request(Method::Put, url, Some(b"a=1"))), None, "another method");
        assert_eq!(replay.answer(&request(Method::Post, &format!("{url}?x"), Some(b"a=1"))), None, "another address");
        assert_eq!(replay.unused(), [format!("POST {url}")]);
        assert_eq!(body(replay.answer(&request(Method::Post, url, Some(b"a=1")))).as_deref(), Some("posted 1"));
        assert!(replay.unused().is_empty());
    }

    #[test]
    fn fixtures_round_trip_through_their_text() {
        let text_body =
            exchange(Method::Post, "https://api.example.com/login", Some(b"user=demo\nnext line"), "{\"ok\": true}\n");
        let mut binary = exchange(Method::Get, "https://api.example.com/statement.pdf", None, "");
        binary.response.body = vec![0x25, 0x50, 0xff, 0x00, 0x10];
        for exchange in [text_body, binary] {
            assert_eq!(parse(&to_text(&exchange)), Ok(exchange));
        }
    }

    #[test]
    fn a_hand_written_fixture_is_read() {
        let text = r#"
            # A made-up account list.
            [request]
            method = "GET"
            url = "https://api.example.com/v1/accounts"

            [response]
            status = 200
            headers = [["content-type", "application/json"]]
            body = '''
            {"accounts": []}
            '''
        "#;
        let exchange = parse(text).unwrap();
        assert_eq!(exchange.request.method, Method::Get);
        assert_eq!(exchange.request.body, None);
        assert!(String::from_utf8(exchange.response.body).unwrap().contains("\"accounts\""));
        for bad in [
            text.replace("GET", "BREW"),
            text.replace("status = 200", "status = 200\nextra = 1"),
            text.replace("body = '''", "body_base64 = \"!!\"\nbody = '''"),
            "[request]\nmethod = \"GET\"\n".to_owned(),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_directory_is_read_in_name_order_and_written_without_replacing() {
        let dir = std::env::temp_dir().join(format!("kontofux-testkit-fixtures-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let exchanges = vec![
            exchange(Method::Get, "https://api.example.com/a", None, "a"),
            exchange(Method::Post, "https://login.example.com:443/b?x=1", Some(b"b"), "b"),
        ];
        let written = write_dir(&dir, &exchanges).unwrap();
        let names: Vec<_> =
            written.iter().map(|path| path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["001-get-api.example.com.toml", "002-post-login.example.com.toml"]);
        fs::write(dir.join("notes.txt"), "not a fixture").unwrap();
        assert_eq!(read_dir(&dir).unwrap(), exchanges);
        assert!(matches!(write_dir(&dir, &exchanges), Err(FixtureError::Io(..))), "never replaces a file");
        assert_eq!(read_scrub_settings(&dir).unwrap(), ScrubSettings::default());
        let settings = ScrubSettings { secret_fields: vec!["x-tenant".into()] };
        write_scrub_settings(&dir, &settings).unwrap();
        assert!(write_scrub_settings(&dir, &settings).is_err(), "never replaces it");
        let replay = Replay::from_dir(&dir).unwrap();
        assert_eq!(replay.secret_fields(), ["x-tenant"]);
        assert_eq!(read_dir(&dir).unwrap(), exchanges, "the settings are no exchange");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&written[0]).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
