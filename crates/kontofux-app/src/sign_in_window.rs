/* sign_in_window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A website plugin's sign-in, the same in every app: what the sign-in
//! window is told (`kontofux_banking::sign_in::WindowRequest`) and what
//! its answer means for the plugin, decided from the approved, signed
//! manifest and the connection, never from the plugin (docs/architecture.md
//! §9, "The sign-in window"). The bank service's driver runs it; a shell
//! only says how the window's process starts
//! ([`crate::bank_service::BankShell::sign_in_window`]).
//!
//! - **What it opens**: the login the plugin named, if its approval
//!   declares it; its start page, success address, form fields and hosts
//!   from the approved bundle's manifest (checked to be the approval's).
//! - **What it fills in**: the connection's user name (its setting of kind
//!   "user name") and, only if the user chose to remember it, the password
//!   (`kontofux_banking_app::remembered_pin::SignInPassword`).
//! - **Where it may go**: natively the real hosts; in dev mode never: the
//!   demo plugins' demo page the window serves itself, or the loopback test
//!   server (`KONTOFUX_PLUGIN_TEST_SERVER`, trusting only
//!   `KONTOFUX_PLUGIN_TEST_CA`), or nothing.
//! - **What the plugin gets**: the cookies of its declared hosts only
//!   (checked here again), or why the sign-in ended.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use kontofux_banking::sign_in::{
    Cookies, Fill, WindowEnd, WindowNetwork, WindowReply, WindowRequest, WindowTexts, MAX_SIGN_IN_SECS, MAX_TEST_CA_LEN,
};
use kontofux_banking::{Answer, Secret, SignInAnswer, Validate};
use kontofux_core::plugin::{PluginId, PluginSettings};
use kontofux_core::PluginPermissions;

use crate::i18n::gettext;
use crate::plugins::gate::{declared_login, is_demo, TEST_SERVER_ENV_VARS};
use crate::plugins::manifest::{Manifest, SettingKind};

/// Whose certificates the window trusts: what the shell starts it with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInTrust {
    /// The system's (also for the demo page, whose certificate the window
    /// pins itself).
    System,
    /// Only the test server's certificate authority (dev mode).
    TestServer,
}

/// How the shell's sign-in window is started: the program, its arguments
/// and its whole environment (natively bubblewrap around the window, see
/// `kontofux_sandbox::login_window`), the private directory the shell
/// made for it, which is removed once the window is gone, and what else of
/// the shell's lives exactly as long as the window.
#[derive(Debug)]
pub struct SignInCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
    pub private_dir: Option<PathBuf>,
    pub companion: Option<Companion>,
}

/// Something the shell started for one sign-in window (natively the
/// accessibility bus's filtering proxy), dropped (and so stopped) once the
/// window is gone or couldn't start.
pub struct Companion {
    _held: Box<dyn std::any::Any>,
}

impl Companion {
    pub fn new(companion: impl std::any::Any) -> Self {
        Companion { _held: Box::new(companion) }
    }
}

impl std::fmt::Debug for Companion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Companion")
    }
}

/// Dev mode's loopback test server, as the app's environment names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestServer {
    /// `127.0.0.1:<port>`.
    pub address: String,
    /// The certificate authority it is trusted with (DER).
    pub ca: Vec<u8>,
}

/// Why no sign-in window opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoWindow {
    /// Dev mode reaches no real website: only a demo plugin's demo page, or
    /// the test server.
    DevModeHasNoWebsite,
    /// A demo plugin outside dev mode.
    DemoOutsideDevMode,
    /// The test server isn't `127.0.0.1` with a port, or its certificate
    /// authority is unusable.
    BadTestServer,
    /// The login isn't the approval's, or its manifest doesn't fit it.
    NotDeclared,
}

/// Where the window's proxy sends the declared hosts for `plugin`, and
/// what it trusts there: see the module documentation.
pub fn network(
    plugin: &PluginId,
    dev_mode: bool,
    test_server: Option<TestServer>,
) -> Result<(WindowNetwork, SignInTrust), NoWindow> {
    match (dev_mode, is_demo(plugin)) {
        (false, true) => Err(NoWindow::DemoOutsideDevMode),
        (false, false) => Ok((WindowNetwork::Live, SignInTrust::System)),
        (true, true) => Ok((WindowNetwork::Demo, SignInTrust::System)),
        (true, false) => {
            let server = test_server.ok_or(NoWindow::DevModeHasNoWebsite)?;
            let address: SocketAddr = server.address.parse().map_err(|_| NoWindow::BadTestServer)?;
            let loopback = address.ip() == std::net::Ipv4Addr::LOCALHOST && address.port() != 0;
            if !loopback || server.ca.is_empty() || server.ca.len() > MAX_TEST_CA_LEN {
                return Err(NoWindow::BadTestServer);
            }
            Ok((WindowNetwork::TestServer { port: address.port(), ca: server.ca }, SignInTrust::TestServer))
        }
    }
}

/// Dev mode's test server from the app's environment `var` (the CA read
/// from its file by `read`, at most [`MAX_TEST_CA_LEN`] bytes); `None`
/// without one. Never consulted outside dev mode.
pub fn test_server(
    var: impl Fn(&str) -> Option<String>,
    read: impl FnOnce(&str) -> Option<Vec<u8>>,
) -> Option<TestServer> {
    let [address, ca] = TEST_SERVER_ENV_VARS;
    let (address, ca) = (var(address)?, var(ca)?);
    Some(TestServer { address, ca: read(&ca)? })
}

/// What the shell found out about screen reading as a sign-in window
/// starts ([`crate::bank_service::BankShell::screen_reading`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenReading {
    /// Inside the Flatpak, whose own filtered accessibility channel
    /// ([`FLATPAK_ACCESSIBILITY_CHANNEL`]) its applications have anyway.
    Flatpak,
    /// On the desktop itself.
    Desktop {
        /// The desktop's screen reader is on; `false` where the shell can't
        /// tell.
        screen_reader_on: bool,
        /// The accessibility bus's D-Bus address as the app has it, looked
        /// up only while the screen reader is on.
        bus_address: Option<String>,
        /// The session bus's sockets ([`session_bus_sockets`]): never the
        /// window's accessibility bus.
        session_buses: Vec<PathBuf>,
    },
}

impl Default for ScreenReading {
    /// On the desktop, the screen reader off.
    fn default() -> Self {
        ScreenReading::Desktop { screen_reader_on: false, bus_address: None, session_buses: Vec::new() }
    }
}

/// The Flatpak's accessibility channel: its proxy of the desktop's
/// accessibility bus, filtered so that an application can only publish
/// its own accessible contents (register with the registry and answer
/// screen readers), never call or watch other applications.
pub const FLATPAK_ACCESSIBILITY_CHANNEL: &str = "/run/flatpak/at-spi-bus";

/// How the sign-in window reaches screen readers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessibilityChannel {
    /// The desktop's accessibility bus at this socket, which the window
    /// never gets itself: only the socket of a filtering proxy the shell
    /// starts toward it, with the Flatpak's rules
    /// (`kontofux_sandbox::login_window::ACCESSIBILITY_PROXY_RULES`).
    ThroughProxy(PathBuf),
    /// An already filtered channel at this socket (the Flatpak's), given
    /// as it is.
    Filtered(PathBuf),
}

/// The longest path a Unix socket address holds (`sun_path` less its
/// terminating NUL).
const MAX_SOCKET_PATH: usize = 107;

/// How the sign-in window reaches screen readers (whether they can also read
/// the website's page through it isn't checked yet); `None`: not at all. In
/// the Flatpak always its filtered channel. On the desktop only while the screen reader is on, and only
/// through a filtering proxy toward a Unix socket the bus's address names
/// by path (the first such entry; nothing but a `guid` beside the path),
/// absolute, without `.` or `..`, short enough, and not the session bus's.
/// Anything else (abstract sockets, which the proxy's sandbox can't reach,
/// other transports, a malformed address): none. Whether a path is a
/// socket at all the shell checks before using it.
pub fn accessibility_channel(reading: &ScreenReading) -> Option<AccessibilityChannel> {
    match reading {
        ScreenReading::Flatpak => Some(AccessibilityChannel::Filtered(PathBuf::from(FLATPAK_ACCESSIBILITY_CHANNEL))),
        ScreenReading::Desktop { screen_reader_on: false, .. } => None,
        ScreenReading::Desktop { screen_reader_on: true, bus_address, session_buses } => {
            let bus = socket_paths(bus_address.as_deref()?).into_iter().next()?;
            (!session_buses.contains(&bus)).then_some(AccessibilityChannel::ThroughProxy(bus))
        }
    }
}

/// The session bus's sockets, which the window's accessibility bus must
/// never be: those its `address` (`DBUS_SESSION_BUS_ADDRESS`) names by
/// path and, always (also for `unix:runtime=yes`, an unreadable address or
/// none), `bus` in the user's `runtime_dir`, where it usually is. The shell
/// compares them as files too (the same socket under another path).
///
/// The address is read leniently, unlike the accessibility bus's: this list
/// refuses, so an entry [`unix_socket_path`] doesn't accept, but a D-Bus
/// library might, belongs into it.
pub fn session_bus_sockets(address: Option<&str>, runtime_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut sockets: Vec<PathBuf> = address.map(|address| mentioned_paths(address).collect()).unwrap_or_default();
    sockets.extend(runtime_dir.map(|dir| dir.join("bus")));
    sockets
}

/// The sockets by path an address list names, in order.
fn socket_paths(addresses: &str) -> Vec<PathBuf> {
    addresses.split(';').filter_map(unix_socket_path).collect()
}

/// Every absolute path a Unix entry of an address list mentions, whatever
/// else the entry says and however its path is written.
fn mentioned_paths(addresses: &str) -> impl Iterator<Item = PathBuf> + '_ {
    let entries = addresses.split(';').filter_map(|entry| entry.trim().strip_prefix("unix:"));
    let values = entries.flat_map(|entry| entry.split(',')).filter_map(|pair| pair.split_once('='));
    values
        .filter(|(key, _)| key.trim() == "path")
        .map(|(_, value)| unescape_leniently(value.trim()))
        .filter(|path| path.starts_with('/'))
        .map(PathBuf::from)
}

/// The path of one D-Bus server address `unix:path=…[,guid=…]`.
fn unix_socket_path(address: &str) -> Option<PathBuf> {
    let mut path = None;
    for pair in address.strip_prefix("unix:")?.split(',') {
        match pair.split_once('=')? {
            ("path", value) if path.is_none() => path = Some(unescape_address_value(value)?),
            ("guid", _) => {}
            _ => return None,
        }
    }
    let path = path?;
    let plain = path.strip_prefix('/')?.split('/').all(|part| part != "." && part != "..");
    (plain && path.len() <= MAX_SOCKET_PATH && !path.contains('\0')).then(|| PathBuf::from(path))
}

/// A D-Bus address value with its `%XX` escapes undone; `None` if it holds
/// a byte that must be escaped, a broken escape or isn't UTF-8.
fn unescape_address_value(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let hex = after.get(..2).filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            rest = &after[2..];
        } else if byte.is_ascii_alphanumeric() || b"-_/.*".contains(&byte) {
            bytes.push(byte);
            rest = after;
        } else {
            return None;
        }
    }
    String::from_utf8(bytes).ok()
}

/// A D-Bus address value with its valid `%XX` escapes undone; everything
/// else stays as it is.
fn unescape_leniently(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let digit = |at: usize| after.get(at).and_then(|&hex| char::from(hex).to_digit(16));
        match (byte, digit(0), digit(1)) {
            (b'%', Some(high), Some(low)) => {
                bytes.push((high * 16 + low) as u8);
                rest = &after[2..];
            }
            _ => {
                bytes.push(byte);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The window's texts: the connection's name (or, while it is set up,
/// none) and the plugin's.
pub fn texts(connection: Option<&str>, plugin_name: &str) -> WindowTexts {
    let line = |text: String| kontofux_banking::display::line(&text, kontofux_banking::display::MAX_LINE);
    let title = match connection.map(str::trim).filter(|name| !name.is_empty()) {
        Some(connection) => fill_in(
            &gettext("Sign In to “{connection}” (Plugin “{plugin}”)"),
            &[("{connection}", connection), ("{plugin}", plugin_name)],
        ),
        None => fill_in(&gettext("Sign In (Plugin “{plugin}”)"), &[("{plugin}", plugin_name)]),
    };
    WindowTexts {
        title: line(title),
        cancel: gettext("_Cancel"),
        blocked: gettext("Kontofux stopped a page outside this sign-in."),
    }
}

/// `template` with its placeholders replaced by `values`, in one pass: a
/// value that itself holds a placeholder's name stays as it is.
fn fill_in(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    loop {
        let next = values.iter().filter_map(|(name, value)| rest.find(name).map(|at| (at, *name, *value))).min();
        let Some((at, name, value)) = next else { break };
        filled.push_str(&rest[..at]);
        filled.push_str(value);
        rest = &rest[at + name.len()..];
    }
    filled.push_str(rest);
    filled
}

/// What a sign-in is made from: the approval the operation runs under,
/// the approved bundle's manifest and the connection's settings.
pub struct SignInSource<'a> {
    pub permissions: &'a PluginPermissions,
    pub manifest: &'a Manifest,
    pub settings: &'a PluginSettings,
}

/// The connection's user name: its setting the manifest declares as the
/// user name.
fn username(source: &SignInSource<'_>) -> Option<String> {
    let field = source.manifest.settings.iter().find(|field| field.kind == SettingKind::UserName)?;
    source.settings.get(&field.key).map(str::to_owned)
}

/// The window's request for the login `login_id` of `source`, filling in
/// `password` if given; refused if the approval doesn't declare that login
/// or the manifest's login isn't the approval's.
pub fn window_request(
    source: &SignInSource<'_>,
    login_id: &str,
    password: Option<Secret>,
    network: WindowNetwork,
    texts: WindowTexts,
) -> Result<WindowRequest, NoWindow> {
    let login = declared_login(source.permissions, login_id).ok_or(NoWindow::NotDeclared)?;
    let manifest = &source.manifest.permissions;
    let index = manifest.logins.iter().position(|known| known == login).ok_or(NoWindow::NotDeclared)?;
    let fill = source.manifest.fills.get(index).ok_or(NoWindow::NotDeclared)?;
    if manifest.hosts != source.permissions.hosts || manifest.login_hosts != source.permissions.login_hosts {
        return Err(NoWindow::NotDeclared);
    }
    let request = WindowRequest {
        texts,
        start: login.start.clone(),
        success: login.success.clone(),
        fill: Fill { page: fill.page.clone(), username: fill.username.clone(), password: fill.password.clone() },
        hosts: source.permissions.hosts.clone(),
        login_hosts: source.permissions.login_hosts.clone(),
        username: username(source),
        password,
        network,
        timeout_secs: MAX_SIGN_IN_SECS,
        shown: true,
    };
    request.validate().map_err(|_| NoWindow::NotDeclared)?;
    Ok(request)
}

/// What became of a sign-in, for the plugin and the app.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The answer to the plugin's prompt.
    pub answer: Answer,
    /// The website's "signed in" page was reached.
    pub signed_in: bool,
    /// ... with the password the window filled in, as far as it can tell
    /// (the form page didn't load again after it was filled in).
    pub password_worked: bool,
    /// The form page lacked a declared field: the plugin is out of date.
    pub page_changed: bool,
}

/// The plugin's answer to the window's `reply` (`None`: the window ended
/// without one); only cookies of `hosts` reach it.
pub fn outcome(reply: Option<WindowReply>, hosts: &[String]) -> Outcome {
    let ended = |answer, page_changed| Outcome { answer, signed_in: false, password_worked: false, page_changed };
    match reply {
        None => ended(Answer::SignIn(SignInAnswer::Unavailable), false),
        Some(WindowReply::SignedIn { cookies, fields_missing, password_worked }) => {
            match Cookies::for_hosts(cookies.into_vec(), hosts) {
                Ok(cookies) => Outcome {
                    answer: Answer::SignIn(SignInAnswer::SignedIn(cookies)),
                    signed_in: true,
                    password_worked,
                    page_changed: fields_missing,
                },
                Err(_) => ended(Answer::SignIn(SignInAnswer::Unavailable), fields_missing),
            }
        }
        Some(WindowReply::Ended { end: WindowEnd::Cancelled, fields_missing }) => ended(Answer::Cancel, fields_missing),
        Some(WindowReply::Ended { fields_missing: true, .. }) => ended(Answer::SignIn(SignInAnswer::PageChanged), true),
        Some(WindowReply::Ended { end, .. }) => ended(
            Answer::SignIn(match end {
                WindowEnd::TimedOut => SignInAnswer::TimedOut,
                WindowEnd::Refused => SignInAnswer::Refused,
                WindowEnd::Cancelled | WindowEnd::Unavailable => SignInAnswer::Unavailable,
            }),
            false,
        ),
    }
}

/// What the app tells the user once an operation is over in which the
/// sign-in page of `plugin` lacked a declared field: the heading and the
/// text.
pub fn page_changed_texts(plugin: &str) -> (String, String) {
    (
        gettext("Sign-In Page Changed"),
        gettext("The website of the plugin “{plugin}” has changed: Kontofux couldn’t fill in your sign-in details, and the plugin may not read the website correctly any more. Update the plugin, or import a file from the website meanwhile.")
        .replace("{plugin}", plugin),
    )
}

#[cfg(test)]
mod tests;
