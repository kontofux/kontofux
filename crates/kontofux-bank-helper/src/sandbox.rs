/* sandbox.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The helper's sandbox (see `docs/threat-model.md`).
//!
//! The helper parses data from the bank and from files and runs TLS, so it
//! is the process most likely to be taken over. Before it reads the first
//! request it
//!
//! 1. starts its own session and becomes non-dumpable with no new
//!    privileges, no core dumps and resource limits
//!    ([`kontofux_sandbox::harden_process`]);
//! 2. restricts the file system with Landlock to an allow list: it may read
//!    only the system's libraries ([`READABLE`]: `/usr`, `/lib*`, the
//!    Flatpak's `/app`, the dynamic linker's cache), the resolver
//!    configuration and the trust stores, and write nothing but `/dev/null`.
//!    The backend keeps its state in the app's database, never on disk;
//!    the user's files, the app's data, temporary directories and devices
//!    stay out of reach. With Landlock ABI 4 TCP may only connect to 443, 53
//!    and the ports the app names (a bank server URL's explicit port), in
//!    dev mode only to the demo bank's port, offline to none, and bind to
//!    none;
//! 3. refuses dangerous system calls and arguments with seccomp
//!    ([`kontofux_sandbox::seccomp`]): starting programs and processes,
//!    other processes, path-based attribute changes, and sockets beyond what
//!    the request needs: none offline, else IP and route netlink (Unix
//!    sockets only where this system resolves host names through one
//!    alone, see below).
//!
//! Steps 2 and 3 degrade gracefully on kernels without Landlock or
//! seccomp; what applied is reported to the app
//! ([`SandboxReport`], sent in `Ready`), which tells the user when
//! protection is reduced and refuses to run operations when neither
//! applies. Setting `KONTOFUX_BANK_HELPER_SANDBOX=off` in the app's
//! environment skips them on purpose (for troubleshooting a system where
//! the helper needs something unusual); step 1 always applies.
//!
//! # What the helper needs once restricted
//!
//! - **Files** (read): name service modules loaded on demand (`/usr`,
//!   `/lib*`, `/etc/ld.so.cache`), the trust store the platform verifier
//!   reads (`/etc/ssl/certs`, `/etc/ssl/cert.pem`, `/etc/ssl/ca-bundle.pem`,
//!   the certificates below `/etc/pki`, `/etc/ca-certificates` or `/usr`), `/etc/nsswitch.conf`,
//!   `/etc/resolv.conf` (possibly a link into `/run/systemd/resolve`),
//!   `/etc/hosts`, `/etc/host.conf`, `/etc/gai.conf`, `/etc/services`;
//!   `/dev/urandom` where `getrandom` is missing. Written: nothing but
//!   `/dev/null`. A trust-store override in the environment
//!   ([`TRUST_STORE_OVERRIDES`]) makes the helper refuse to run: no other
//!   certificates than the system's may be trusted.
//! - **Network** (requests that talk to the bank): TCP to the bank (443, or
//!   the server URL's port) and DNS over TCP (53, for large answers); UDP to
//!   the name servers (Landlock doesn't restrict UDP); a route netlink
//!   socket (`getaddrinfo`'s check which address families are configured).
//!   Offline requests ([`Reach::Offline`]) need no socket at all.
//! - **Unix sockets**: only to resolve host names on a system whose
//!   `hosts:` line has no reachable `dns` entry (e.g. only nss-resolve),
//!   which [`unix_socket_needs`] detects before the restriction. glibc's
//!   own DNS client needs no socket; with `resolve [!UNAVAIL=return] dns`
//!   (or nscd) a refused socket makes glibc fall back to DNS through
//!   `/etc/resolv.conf`. Certificates come from files, never from a p11-kit
//!   server.
//! - **Processes**: threads only (the service's reader thread); nothing
//!   starts programs.
//! - **Descriptors**: the three protocol and log pipes, set up before.

use std::fs;
use std::io::Read;
use std::path::Path;

use kontofux_banking::sandbox::{LandlockReport, Protection, SandboxReport, SeccompReport, UnixSocketNeed};
use kontofux_sandbox::landlock::{self, LandlockStatus, Policy};
use kontofux_sandbox::seccomp::{self, SeccompPolicy, SeccompStatus, Sockets};
use kontofux_sandbox::HardeningError;

/// Environment variable that turns off Landlock and seccomp.
pub const SANDBOX_ENV_VAR: &str = "KONTOFUX_BANK_HELPER_SANDBOX";

/// Environment variables that would replace the system's trusted
/// certificates (the platform verifier honours them). The app never passes
/// them; a helper that finds one refuses to run.
pub const TRUST_STORE_OVERRIDES: [&str; 2] = ["SSL_CERT_FILE", "SSL_CERT_DIR"];

/// What the helper may read once restricted, where it exists: a file, or a
/// directory and everything below it.
pub const READABLE: &[&str] = &[
    // Libraries (the Flatpak's own in /app) for the name service modules
    // glibc loads on demand, and the dynamic linker's cache to find them.
    // Also the trust stores below /usr (/usr/share/ca-certificates,
    // /usr/share/pki).
    "/usr",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/app",
    "/etc/ld.so.cache",
    // Name resolution.
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/gai.conf",
    "/etc/host.conf",
    "/etc/services",
    "/run/systemd/resolve",
    // Trust stores: what the platform verifier's probe reads on Linux
    // (openssl-probe; `/etc/ssl/certs` may link into `/etc/ca-certificates`),
    // never the private keys beside them.
    "/etc/ssl/certs",
    "/etc/ssl/cert.pem",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/certs",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted",
    "/etc/ca-certificates",
];

/// TCP ports an operation with a bank may connect to: HTTPS (FinTS
/// PIN/TAN) and DNS over TCP.
const DEFAULT_CONNECT_PORTS: [u16; 2] = [53, 443];

/// Bound for reading configuration files.
const MAX_CONFIG_LEN: u64 = 64 * 1024;

/// Whether the environment asks for Landlock and seccomp to be skipped.
pub fn disabled_by(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// The first trust-store override set in the environment (`lookup` reads a
/// variable), if any.
pub fn trust_store_override(lookup: impl Fn(&str) -> bool) -> Option<&'static str> {
    TRUST_STORE_OVERRIDES.into_iter().find(|name| lookup(name))
}

/// Where the helper may connect to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// Nowhere: the request never talks to the bank, or dev mode's offline
    /// demo backend runs. No TCP port, no socket.
    Offline,
    /// Banks: [`DEFAULT_CONNECT_PORTS`] and the ports the app names.
    Banks(Vec<u16>),
    /// Dev mode's demo bank on this machine: only the ports the app names.
    DemoBank(Vec<u16>),
}

/// The Landlock policy of the helper: [`READABLE`] may be read, nothing
/// written, TCP only to the ports of `reach`.
pub fn policy(reach: &Reach) -> Policy {
    let ports: Vec<u16> = match reach {
        Reach::Offline => Vec::new(),
        Reach::Banks(named) => DEFAULT_CONNECT_PORTS.iter().chain(named).copied().collect(),
        Reach::DemoBank(named) => named.clone(),
    };
    READABLE.iter().fold(Policy::new(), |policy, path| policy.allow_read(*path)).restrict_tcp(ports)
}

/// The sockets the helper may create for `reach`, given what this system
/// needs Unix sockets for.
fn sockets(reach: &Reach, unix_sockets_for: &[UnixSocketNeed]) -> Sockets {
    match reach {
        Reach::Offline => Sockets::None,
        Reach::Banks(_) | Reach::DemoBank(_) if unix_sockets_for.is_empty() => Sockets::Ip,
        Reach::Banks(_) | Reach::DemoBank(_) => Sockets::IpAndUnix,
    }
}

/// The process-wide hardening (step 1). Failing it is fatal.
pub fn harden_process() -> Result<(), HardeningError> {
    kontofux_sandbox::harden_process(kontofux_sandbox::HELPER_LIMITS)
}

/// What on this system needs Unix sockets inside a helper with `reach`
/// (see the module docs); empty if it can do without, and always offline.
/// Call it before [`restrict`]: it reads configuration.
pub fn unix_socket_needs(reach: &Reach) -> Vec<UnixSocketNeed> {
    if *reach == Reach::Offline
        || dns_reachable_without_unix_sockets(read_config(Path::new("/etc/nsswitch.conf")).as_deref())
    {
        return Vec::new();
    }
    vec![UnixSocketNeed::NameResolution]
}

/// Whether a host name lookup reaches glibc's `dns` module when every
/// module that needs a Unix socket reports itself unavailable, following
/// the `hosts:` line of `nsswitch.conf` (`None`: no such file).
fn dns_reachable_without_unix_sockets(nsswitch_conf: Option<&str>) -> bool {
    // glibc's built-in default for a missing file or line.
    const DEFAULT: &str = "dns [!UNAVAIL=return] files";
    let line = nsswitch_conf
        .into_iter()
        .flat_map(str::lines)
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .find_map(|line| line.strip_prefix("hosts:"))
        .unwrap_or(DEFAULT);
    for service in nss_services(line) {
        // What a module answers for a bank's host name without sockets.
        let status = match service.name.as_str() {
            "dns" => return true,
            "files" | "myhostname" => "notfound",
            _ => "unavail",
        };
        if service.actions.iter().any(|action| action.returns_on(status)) {
            return false;
        }
    }
    false
}

/// A service of an `nsswitch.conf` line.
#[derive(Debug, PartialEq, Eq)]
struct NssService {
    name: String,
    actions: Vec<NssAction>,
}

/// `[!STATUS=action]`, lowercase.
#[derive(Debug, PartialEq, Eq)]
struct NssAction {
    negated: bool,
    status: String,
    action: String,
}

impl NssAction {
    /// Whether the lookup stops when the service answers `status`.
    fn returns_on(&self, status: &str) -> bool {
        (self.status == status) != self.negated && self.action == "return"
    }
}

/// The services of an `nsswitch.conf` line with their actions.
fn nss_services(line: &str) -> Vec<NssService> {
    let mut services: Vec<NssService> = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix('[') {
            let (actions, after) = inner.split_once(']').unwrap_or((inner, ""));
            let parsed = compact_actions(actions)
                .split_whitespace()
                .filter_map(|item| {
                    let (status, action) = item.split_once('=')?;
                    let (negated, status) = match status.strip_prefix('!') {
                        Some(status) => (true, status),
                        None => (false, status),
                    };
                    Some(NssAction {
                        negated,
                        status: status.to_ascii_lowercase(),
                        action: action.to_ascii_lowercase(),
                    })
                })
                .collect::<Vec<_>>();
            if let Some(service) = services.last_mut() {
                service.actions.extend(parsed);
            }
            rest = after.trim_start();
        } else {
            let end = rest.find(|c: char| c.is_whitespace() || c == '[').unwrap_or(rest.len());
            services.push(NssService { name: rest[..end].to_owned(), actions: Vec::new() });
            rest = rest[end..].trim_start();
        }
    }
    services
}

/// The actions of a bracket with the optional spaces around `=` and after
/// `!` removed, so that each action is one word: `!STATUS=action`.
fn compact_actions(actions: &str) -> String {
    let mut compact = String::with_capacity(actions.len());
    let mut space = false;
    for c in actions.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        let joined = c == '=' || compact.ends_with('=') || compact.ends_with('!');
        if space && !joined && !compact.is_empty() {
            compact.push(' ');
        }
        space = false;
        compact.push(c);
    }
    compact
}

/// A configuration file's text, at most [`MAX_CONFIG_LEN`] bytes of it.
fn read_config(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(MAX_CONFIG_LEN).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Landlock and seccomp (steps 2 and 3) for `reach`; returns what applied,
/// for the app. Unavailable kernel features are logged and skipped; an
/// error means a restriction failed half-way, which is fatal.
pub fn restrict(reach: &Reach, unix_sockets_for: Vec<UnixSocketNeed>) -> Result<SandboxReport, HardeningError> {
    let landlock = match landlock::restrict_self(&policy(reach))? {
        LandlockStatus::Enforced { abi, network, scoped } => Some(LandlockReport { abi, network, scoped }),
        LandlockStatus::Unavailable(reason) => {
            log::warn!("sandbox: no file system restriction: {reason}");
            None
        }
    };
    if !unix_sockets_for.is_empty() {
        log::info!("sandbox: Unix sockets stay allowed, this system needs them for {unix_sockets_for:?}");
    }
    let seccomp_policy = SeccompPolicy::for_this_process().sockets(sockets(reach, &unix_sockets_for));
    let seccomp = match seccomp::restrict_syscalls(&seccomp_policy)? {
        SeccompStatus::Enforced => Some(SeccompReport { unix_sockets_for }),
        SeccompStatus::UnsupportedArchitecture => {
            log::warn!("sandbox: no seccomp filter for this architecture");
            None
        }
        SeccompStatus::Unavailable => {
            log::warn!("sandbox: the kernel can't install a seccomp filter");
            None
        }
    };
    let report = SandboxReport::Applied { landlock, seccomp };
    match report.protection() {
        Protection::Full => log::debug!("sandbox: {report}"),
        _ => log::warn!("sandbox: reduced protection: {report}"),
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    use kontofux_banking_fints::{Connector, HttpsConnector};

    use super::*;

    #[test]
    fn only_off_disables_the_sandbox() {
        assert!(disabled_by(Some("off")));
        assert!(disabled_by(Some(" OFF ")));
        assert!(!disabled_by(None));
        assert!(!disabled_by(Some("0")));
        assert!(!disabled_by(Some("")));
    }

    #[test]
    fn a_trust_store_override_is_found() {
        assert_eq!(trust_store_override(|_| false), None);
        assert_eq!(trust_store_override(|name| name == "SSL_CERT_DIR"), Some("SSL_CERT_DIR"));
        assert_eq!(trust_store_override(|name| name.starts_with("SSL_CERT_")), Some("SSL_CERT_FILE"));
    }

    /// The allow list with the given TCP ports.
    fn allow_list_with(ports: &[u16]) -> Policy {
        READABLE.iter().fold(Policy::new(), |policy, path| policy.allow_read(*path)).restrict_tcp(ports.iter().copied())
    }

    #[test]
    fn banks_get_https_dns_and_the_named_ports() {
        assert_eq!(policy(&Reach::Banks(vec![8443, 443])), allow_list_with(&[53, 443, 8443]));
        assert_eq!(sockets(&Reach::Banks(vec![]), &[]), Sockets::Ip);
        assert_eq!(sockets(&Reach::Banks(vec![]), &[UnixSocketNeed::NameResolution]), Sockets::IpAndUnix);
    }

    #[test]
    fn the_demo_bank_gets_only_its_own_port() {
        assert_eq!(policy(&Reach::DemoBank(vec![3443])), allow_list_with(&[3443]));
        assert_eq!(sockets(&Reach::DemoBank(vec![3443]), &[]), Sockets::Ip);
    }

    #[test]
    fn offline_gets_no_port_and_no_socket() {
        assert_eq!(policy(&Reach::Offline), allow_list_with(&[]));
        assert_eq!(sockets(&Reach::Offline, &[UnixSocketNeed::NameResolution]), Sockets::None);
        assert!(unix_socket_needs(&Reach::Offline).is_empty());
    }

    #[test]
    fn the_allow_list_holds_no_private_or_writable_tree() {
        for path in READABLE {
            assert!(Path::new(path).is_absolute() && *path != "/", "{path}");
            let privates = [
                "/home",
                "/root",
                "/tmp",
                "/var",
                "/run/user",
                "/dev",
                "/proc",
                "/sys",
                "/etc/passwd",
                "/etc/ssl/private",
                "/etc/pki/tls/private",
            ];
            for private in privates {
                assert!(!Path::new(private).starts_with(path), "{path} contains {private}");
                assert!(!Path::new(path).starts_with(private), "{path} is inside {private}");
            }
        }
    }

    #[test]
    fn dns_must_stay_reachable_without_unix_sockets() {
        let reachable =
            |hosts: &str| dns_reachable_without_unix_sockets(Some(&format!("passwd: files\nhosts: {hosts}\n")));
        // Debian, Ubuntu, Fedora, Arch and the GNOME runtime defaults.
        assert!(reachable("files mdns4_minimal [NOTFOUND=return] dns"));
        assert!(reachable("files myhostname mdns4_minimal [NOTFOUND=return] mymachines dns"));
        assert!(reachable("files myhostname resolve [!UNAVAIL=return] dns"));
        assert!(reachable("mymachines resolve [!UNAVAIL=return] files myhostname dns"));
        assert!(reachable("sss files dns"));
        assert!(reachable("\tfiles\tresolve [ !UNAVAIL = return ]\tdns # comment"));
        // Without a usable fallback.
        assert!(!reachable("files myhostname resolve [!UNAVAIL=return]"));
        assert!(!reachable("resolve [UNAVAIL=return] dns"));
        assert!(!reachable("files [NOTFOUND=return] dns"));
        assert!(!reachable("files"));
        assert!(!reachable(""));
        // glibc's defaults: no file, no hosts line, a commented-out line.
        assert!(dns_reachable_without_unix_sockets(None));
        assert!(dns_reachable_without_unix_sockets(Some("passwd: files\n")));
        assert!(dns_reachable_without_unix_sockets(Some("#hosts: resolve\n")));
    }

    #[test]
    fn nss_actions_are_parsed_in_every_spelling() {
        let action =
            |negated, status: &str, action: &str| NssAction { negated, status: status.into(), action: action.into() };
        let parsed = nss_services("resolve [!UNAVAIL=return NOTFOUND = continue] dns");
        assert_eq!(
            parsed,
            [
                NssService {
                    name: "resolve".into(),
                    actions: vec![action(true, "unavail", "return"), action(false, "notfound", "continue")]
                },
                NssService { name: "dns".into(), actions: vec![] },
            ]
        );
        assert_eq!(nss_services("[NOTFOUND=return] dns").len(), 1, "an action without a service is ignored");
        assert_eq!(nss_services("files [NOTFOUND=return").len(), 1, "an unclosed bracket ends the line");
        assert_eq!(nss_services("resolve [! UNAVAIL =return]")[0].actions, [action(true, "unavail", "return")]);
    }

    /// A private temporary directory, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let mut random = [0u8; 8];
            // SAFETY: fills the buffer with random bytes.
            assert_eq!(unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) }, 8);
            let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let path = std::env::temp_dir().join(format!("kontofux-helper-sandbox-{label}-{name}"));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Whether the system's trust store loads, as the platform verifier
    /// reads it when the helper builds its HTTPS transport (nothing is
    /// sent).
    fn trust_store_loads() -> bool {
        HttpsConnector::Banks.connect("https://bank.invalid/").is_ok()
    }

    /// Asserts that the report is what the sandbox tests require.
    fn check_required(report: &SandboxReport) {
        if kontofux_sandbox::tests_require_sandbox() {
            let SandboxReport::Applied { landlock: Some(_), seccomp: Some(seccomp) } = report else {
                panic!("the sandbox is required but only {report} applied")
            };
            assert!(seccomp.unix_sockets_for.is_empty());
        } else if report.protection() != Protection::Full {
            eprintln!("containment only partly tested: {report}");
        }
    }

    /// The helper's actual policy and restriction for a request that talks
    /// to a bank, applied to a thread: what a taken-over helper could still
    /// do, and that what it needs still works.
    #[test]
    fn the_sandbox_contains_the_helper_and_lets_it_reach_banks() {
        let private = TempDir::new("private");
        fs::write(private.0.join("secret"), b"key").unwrap();
        let socket_path = private.0.join("bus");
        let _listener = UnixListener::bind(&socket_path).unwrap();
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let tcp_port = tcp.local_addr().unwrap().port();
        let system_trust_store = trust_store_loads();
        let private_path = private.0.clone();

        let report = std::thread::spawn(move || {
            let reach = Reach::Banks(vec![]);
            let report = restrict(&reach, vec![]).unwrap();
            let SandboxReport::Applied { landlock, seccomp } = &report else { panic!("{report:?}") };
            // What it needs.
            let localhost = ("localhost", 443).to_socket_addrs().map(|addresses| addresses.count());
            assert!(localhost.unwrap() > 0, "localhost resolves");
            assert_eq!(trust_store_loads(), system_trust_store, "the trust store loads as unrestricted");
            assert!(fs::read_dir("/usr").is_ok());
            fs::OpenOptions::new().write(true).open("/dev/null").unwrap().write_all(b"x").unwrap();
            if let Some(landlock) = landlock {
                let error = |result: std::io::Result<()>| result.unwrap_err().raw_os_error();
                // Nothing outside the allow list is readable...
                assert_eq!(error(fs::read(private_path.join("secret")).map(drop)), Some(libc::EACCES));
                for outside in ["/etc/passwd", "/proc/self/environ", "/"] {
                    assert_eq!(error(fs::File::open(outside).map(drop)), Some(libc::EACCES), "{outside}");
                }
                assert_eq!(error(fs::read_dir("/dev").map(drop)), Some(libc::EACCES));
                // ... and nothing is writable.
                assert_eq!(error(fs::write(private_path.join("new"), b"x")), Some(libc::EACCES));
                let home = std::env::var_os("HOME").map(PathBuf::from);
                if let Some(home) = home.filter(|home| !READABLE.iter().any(|path| home.starts_with(path))) {
                    assert_eq!(error(fs::read_dir(home).map(drop)), Some(libc::EACCES), "the home directory");
                }
                if landlock.network {
                    let connect = TcpStream::connect((Ipv4Addr::LOCALHOST, tcp_port));
                    assert_eq!(connect.unwrap_err().raw_os_error(), Some(libc::EACCES));
                }
            }
            if seccomp.is_some() {
                let connect = UnixStream::connect(&socket_path);
                assert_eq!(connect.unwrap_err().raw_os_error(), Some(libc::EAFNOSUPPORT));
                // SAFETY: a child (only if the filter failed) leaves at once.
                let pid = unsafe { libc::fork() };
                if pid == 0 {
                    // SAFETY: ends the child without running anything else.
                    unsafe { libc::_exit(0) };
                }
                assert_eq!(pid, -1, "fork is refused");
                assert!(std::process::Command::new("/bin/true").status().is_err());
            }
            report
        })
        .join()
        .unwrap();

        check_required(&report);
        assert!(!private.0.join("new").exists());
    }

    /// An offline helper can't create any socket: no bank, no name server,
    /// no local service.
    #[test]
    fn an_offline_helper_has_no_network() {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let tcp_port = tcp.local_addr().unwrap().port();

        let report = std::thread::spawn(move || {
            let report = restrict(&Reach::Offline, unix_socket_needs(&Reach::Offline)).unwrap();
            let SandboxReport::Applied { landlock, seccomp } = &report else { panic!("{report:?}") };
            let connect = TcpStream::connect((Ipv4Addr::LOCALHOST, tcp_port)).map(drop);
            if seccomp.is_some() {
                assert_eq!(connect.unwrap_err().raw_os_error(), Some(libc::EAFNOSUPPORT), "socket() is refused");
                let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map(drop);
                assert_eq!(udp.unwrap_err().raw_os_error(), Some(libc::EAFNOSUPPORT));
            } else if landlock.is_some_and(|landlock| landlock.network) {
                assert_eq!(connect.unwrap_err().raw_os_error(), Some(libc::EACCES), "no TCP port");
            }
            report
        })
        .join()
        .unwrap();

        check_required(&report);
    }
}
