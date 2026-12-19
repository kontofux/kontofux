/* policy.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The sandbox policy of each kind of Kontofux process that restricts
//! itself, in one place (see `docs/threat-model.md` §6).
//!
//! A [`ProcessPolicy`] (one constant per process kind, e.g.
//! [`BANK_HELPER`]) holds what stays the same for every process of that
//! kind:
//!
//! - its resource limits, for [`harden_process`](crate::harden_process);
//! - the files it may read once restricted (writable is nothing but
//!   `/dev/null`, a fixed part of every [`landlock::Policy`] allow list);
//! - the TCP ports a process that reaches services connects to;
//! - its environment: what the launcher passes, what the process refuses
//!   to run with and the variable that turns Landlock and seccomp off.
//!
//! [`ProcessPolicy::restrictions`] adds what one process may reach
//! ([`Reach`]) and whether this system resolves host names only through a
//! Unix socket ([`name_resolution_needs_unix_sockets`]), and gives the
//! Landlock policy and the seccomp filter's socket families; the seccomp
//! deny list is the same for every kind ([`seccomp`]).
//! [`Restrictions::apply`] enforces them on the calling thread and what it
//! starts afterwards.
//!
//! The environment is applied by the process's launcher, which lives in the
//! app's portable crates (`kontofux-app` for the bank helper) and keeps its
//! own copy; a test of the GNOME app, which links both, keeps them equal.
//!
//! The sign-in window of website plugins can't use a deny-list seccomp
//! filter (WebKit starts processes). Natively it can't use file-system
//! Landlock either (WebKit's bubblewrap must set up namespaces):
//! [`login_window_landlock`] is its network-only, scoped policy, inside a
//! network namespace of its own, and bubblewrap around it
//! ([`crate::login_window`]) restricts its files. In the Flatpak (no
//! bubblewrap inside it) [`login_window_flatpak_landlock`] restricts its
//! files too. Its proxy, demo-page and forwarder threads and its launcher
//! take their own, stricter domains ([`login_proxy_restrictions`],
//! [`login_demo_restrictions`], [`login_forwarder_restrictions`],
//! [`login_launcher_restrictions`]).

mod name_service;

pub use name_service::name_resolution_needs_unix_sockets;

use crate::landlock::{self, LandlockStatus};
use crate::seccomp::{self, SeccompPolicy, SeccompStatus, Sockets};
use crate::{HardeningError, ResourceLimits};

/// What a restricted process that resolves host names, does TLS with the
/// system's trust store and loads glibc's name service modules may read,
/// where it exists: a file, or a directory and everything below it. Never
/// the user's files, `/proc`, `/sys`, `/dev`, temporary directories or
/// private keys (tested).
pub const SYSTEM_READABLE: &[&str] = &[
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

/// TCP ports of services on the internet: DNS over TCP (for large answers)
/// and HTTPS.
pub const HTTPS_AND_DNS: &[u16] = &[53, 443];

/// Environment variables that would replace the system's trusted
/// certificates (the platform verifier honours them).
pub const TRUST_STORE_OVERRIDES: &[&str] = &["SSL_CERT_FILE", "SSL_CERT_DIR"];

/// The variable that turns the bank helper's Landlock and seccomp off
/// (value `off`), for troubleshooting.
pub const BANK_HELPER_SANDBOX_SWITCH: &str = "KONTOFUX_BANK_HELPER_SANDBOX";

/// The bank helper (`kontofux-bank-helper`): parses data from banks and
/// files, runs TLS with the platform verifier and glibc's resolver.
///
/// Its limits are generous for what it does (frames of at most 64 MiB, a
/// backend state of at most 32 MiB; it writes no files), small enough that
/// a runaway helper can't exhaust the system. wasmtime ran under them
/// unchanged with its default memory reservations (virtual, `PROT_NONE`
/// until used, which `RLIMIT_DATA` doesn't count) and a guest memory limit
/// of its own: a plugin host can start from them.
pub const BANK_HELPER: ProcessPolicy = ProcessPolicy {
    limits: ResourceLimits { max_open_files: 1024, max_file_size: 256 << 20, max_data_size: 4 << 30 },
    readable: SYSTEM_READABLE,
    service_ports: HTTPS_AND_DNS,
    environment: Environment {
        // Its log filter and sandbox switch, locale and time zone. No
        // tokens, bus, agent or p11-kit server addresses, no paths, no
        // trust-store overrides, no variables that change the libraries'
        // behaviour (`SSLKEYLOGFILE`, `LD_*`, `TMPDIR`).
        passed: &["KONTOFUX_LOG", BANK_HELPER_SANDBOX_SWITCH, "LANG", "LANGUAGE", "TZ"],
        passed_prefixes: &["LC_"],
        refused: TRUST_STORE_OVERRIDES,
        sandbox_switch: Some(BANK_HELPER_SANDBOX_SWITCH),
    },
};

/// The variables through which dev mode gives the plugin host its loopback
/// test server (`host:port`) and the certificate authority (DER) it trusts
/// there. The app passes them only in dev mode, and the host honours them
/// only when started for dev mode.
pub const PLUGIN_TEST_SERVER_VARS: [&str; 2] = ["KONTOFUX_PLUGIN_TEST_SERVER", "KONTOFUX_PLUGIN_TEST_CA"];

/// The plugin host (`kontofux-plugin-host`): runs one plugin, a
/// WebAssembly component, and does its HTTPS requests to the hosts the
/// plugin declared (TLS with the platform verifier, glibc's resolver).
///
/// The same limits as the bank helper: wasmtime runs under them with its
/// default memory reservations and a guest memory limit of its own (spike
/// a, `docs/threat-model.md`). It reads what a resolving TLS client reads,
/// writes nothing, and reaches HTTPS and DNS only. It has no switch to turn
/// its sandbox off: it runs code nobody reviewed for this machine, so where
/// neither Landlock nor seccomp applies the app refuses to use it, as it
/// does for the bank helper.
pub const PLUGIN_HOST: ProcessPolicy = ProcessPolicy {
    limits: BANK_HELPER.limits,
    readable: SYSTEM_READABLE,
    service_ports: &[443, 53],
    environment: Environment {
        // Its log filter, locale and time zone; in dev mode its test
        // server.
        passed: &["KONTOFUX_LOG", "LANG", "LANGUAGE", "TZ", PLUGIN_TEST_SERVER_VARS[0], PLUGIN_TEST_SERVER_VARS[1]],
        passed_prefixes: &["LC_"],
        refused: TRUST_STORE_OVERRIDES,
        sandbox_switch: None,
    },
};

/// What every process of one kind may do once restricted (see the module
/// docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessPolicy {
    /// For [`harden_process`](crate::harden_process), which applies them
    /// first.
    pub limits: ResourceLimits,
    /// What may be read once restricted, where it exists (see
    /// [`landlock::Policy::allow_read`]).
    pub readable: &'static [&'static str],
    /// The TCP ports a process that reaches services
    /// ([`Reach::Services`]) may always connect to.
    pub service_ports: &'static [u16],
    pub environment: Environment,
}

/// The environment of a process kind. Variables are passed by the
/// process's launcher (no others: it starts the process with an empty
/// environment) and checked by the process itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Environment {
    /// Passed by name.
    pub passed: &'static [&'static str],
    /// Passed if their name starts with one of these (e.g. `LC_`).
    pub passed_prefixes: &'static [&'static str],
    /// Set, they make the process refuse to run (never passed).
    pub refused: &'static [&'static str],
    /// The variable whose value `off` turns Landlock and seccomp off, if
    /// the kind has one (it is passed too).
    pub sandbox_switch: Option<&'static str>,
}

impl Environment {
    /// Whether the launcher passes the variable `name`.
    pub fn passes(&self, name: &str) -> bool {
        !self.refused.contains(&name)
            && (self.passed.contains(&name) || self.passed_prefixes.iter().any(|prefix| name.starts_with(prefix)))
    }

    /// The first refused variable that is set (`is_set` looks one up), if
    /// any.
    pub fn refused_variable(&self, is_set: impl Fn(&str) -> bool) -> Option<&'static str> {
        self.refused.iter().copied().find(|name| is_set(name))
    }

    /// Whether the sandbox switch is set to `off` (`value` looks a
    /// variable up). Never for a kind without a switch.
    pub fn sandbox_turned_off(&self, value: impl Fn(&str) -> Option<String>) -> bool {
        self.sandbox_switch.and_then(value).is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
    }
}

/// Where one process may connect to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// Nowhere: no TCP port, no socket at all.
    Offline,
    /// Services: the kind's [`service_ports`](ProcessPolicy::service_ports)
    /// and these.
    Services(Vec<u16>),
    /// Only these ports (e.g. dev mode's demo bank on this machine).
    OnlyPorts(Vec<u16>),
}

impl ProcessPolicy {
    /// The Landlock policy and the seccomp filter of a process of this kind
    /// that reaches `reach`. Unix sockets are allowed only if
    /// `name_resolution_needs_unix_sockets` (what
    /// [`name_resolution_needs_unix_sockets`] says for this system), never
    /// offline.
    pub fn restrictions(&self, reach: &Reach, name_resolution_needs_unix_sockets: bool) -> Restrictions {
        let (ports, sockets): (Vec<u16>, Sockets) = match reach {
            Reach::Offline => return self.restricted_to(Vec::new(), Sockets::None),
            Reach::Services(named) => (self.service_ports.iter().chain(named).copied().collect(), Sockets::Ip),
            Reach::OnlyPorts(named) => (named.clone(), Sockets::Ip),
        };
        let sockets = if name_resolution_needs_unix_sockets { Sockets::IpAndUnix } else { sockets };
        self.restricted_to(ports, sockets)
    }

    fn restricted_to(&self, ports: Vec<u16>, sockets: Sockets) -> Restrictions {
        let landlock = self
            .readable
            .iter()
            .fold(landlock::Policy::new(), |policy, path| policy.allow_read(*path))
            .restrict_tcp(ports);
        Restrictions { landlock, sockets }
    }
}

/// Landlock and seccomp for one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restrictions {
    pub landlock: landlock::Policy,
    /// The socket families the seccomp filter allows.
    pub sockets: Sockets,
}

/// What [`Restrictions::apply`] enforced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub landlock: LandlockStatus,
    pub seccomp: SeccompStatus,
}

impl Restrictions {
    /// The seccomp filter's policy for the calling process.
    pub fn seccomp(&self) -> SeccompPolicy {
        SeccompPolicy::for_this_process().sockets(self.sockets)
    }

    /// Enforces Landlock, then seccomp, on the calling thread and the
    /// threads it starts afterwards (apply it before starting any). What
    /// the kernel can't enforce is skipped and reported; an error means a
    /// restriction failed half-way.
    pub fn apply(&self) -> Result<Applied, HardeningError> {
        let landlock = landlock::restrict_self(&self.landlock)?;
        let seccomp = seccomp::restrict_syscalls(&self.seccomp())?;
        Ok(Applied { landlock, seccomp })
    }

    /// [`Self::apply`] for a thread that serves a socket it was given,
    /// already listening: it may accept connections on it
    /// ([`SeccompPolicy::accepting`]), never bind or listen.
    pub fn apply_serving(&self) -> Result<Applied, HardeningError> {
        let landlock = landlock::restrict_self(&self.landlock)?;
        let seccomp = seccomp::restrict_syscalls(&self.seccomp().accepting())?;
        Ok(Applied { landlock, seccomp })
    }
}

/// Landlock of the sign-in window natively, which runs in a network
/// namespace of its own (only its loopback): TCP only to its forwarder's
/// port there, no TCP bind, signals and abstract Unix sockets scoped (ABI
/// 6), the file system left to the bubblewrap around it. WebKit's network
/// and web processes inherit it.
pub fn login_window_landlock(forwarder_port: u16) -> landlock::Policy {
    landlock::Policy::network_only().scoped().restrict_tcp([forwarder_port])
}

/// What the sign-in window may read in the Flatpak: the runtime and the
/// app (and run their programs: WebKit's processes), configuration,
/// devices' and processes' information, the host's fonts and icons
/// (`/run/host`), the device database (`/run/udev`, Mesa) and the
/// sandbox's description. Never the home directory, where the Flatpak keeps
/// Kontofux's data, nor the rest of `/run`: the runtime directory holds
/// Kontofux's decrypted copies of opened documents (`kontofux/documents`)
/// and the document portal's files. (Connecting to the display's and the
/// bus's sockets there needs no Landlock right.)
pub const LOGIN_WINDOW_FLATPAK_EXECUTABLE: &[&str] = &["/usr", "/app"];
/// See [`LOGIN_WINDOW_FLATPAK_EXECUTABLE`].
pub const LOGIN_WINDOW_FLATPAK_READABLE: &[&str] =
    &["/etc", "/sys", "/proc", "/run/host", "/run/udev", "/.flatpak-info"];
/// Writable in the Flatpak besides its private directory: shared memory
/// and the sandbox's own temporary directory.
pub const LOGIN_WINDOW_FLATPAK_WRITABLE: &[&str] = &["/dev/shm", "/tmp"];
/// Devices the window may use besides the GPU's.
pub const LOGIN_WINDOW_DEVICES: &[&str] = &["/dev/zero", "/dev/random", "/dev/urandom"];

/// Landlock of the sign-in window in the Flatpak, where it runs without
/// bubblewrap around it (WebKit's web processes are sandboxed by the
/// Flatpak portal, outside this process): [`login_window_landlock`]'s
/// network rules, and the file system restricted to
/// [`LOGIN_WINDOW_FLATPAK_EXECUTABLE`], [`LOGIN_WINDOW_FLATPAK_READABLE`],
/// [`LOGIN_WINDOW_FLATPAK_WRITABLE`], its `private` directory and the
/// `gpu`'s devices.
pub fn login_window_flatpak_landlock(
    forwarder_port: u16,
    private: &std::path::Path,
    gpu: &[std::path::PathBuf],
) -> landlock::Policy {
    let policy =
        LOGIN_WINDOW_FLATPAK_EXECUTABLE.iter().fold(landlock::Policy::new(), |policy, path| policy.allow_exec(*path));
    let policy = LOGIN_WINDOW_FLATPAK_READABLE.iter().fold(policy, |policy, path| policy.allow_read(*path));
    let policy = LOGIN_WINDOW_FLATPAK_WRITABLE.iter().fold(policy, |policy, path| policy.allow_write(*path));
    let policy = LOGIN_WINDOW_DEVICES.iter().fold(policy, |policy, path| policy.allow_device(*path));
    gpu.iter()
        .fold(policy.allow_write(private), |policy, device| policy.allow_device(device))
        .restrict_tcp([forwarder_port])
}

/// Landlock and seccomp of the sign-in window's forwarder thread, which
/// hands WebKit's connections from the window's loopback on to the proxy's
/// Unix socket: no file, no TCP connect or bind (its listener is bound
/// before), scoped; IP and Unix sockets, accepting on its listener.
pub fn login_forwarder_restrictions() -> Restrictions {
    Restrictions { landlock: landlock::Policy::new().restrict_tcp([]), sockets: Sockets::IpAndUnix }
}

/// Landlock and seccomp of the sign-in window's launcher (the process the
/// app starts, which runs the proxy) once the window runs: it only waits
/// for the window and the app; no file, no network, no socket.
pub fn login_launcher_restrictions() -> Restrictions {
    Restrictions { landlock: landlock::Policy::new().restrict_tcp([]), sockets: Sockets::None }
}

/// Landlock and seccomp of the sign-in window's proxy thread, its own
/// domain (applied in that thread, which the window starts before it
/// restricts itself): it reads only what a resolving client reads
/// ([`SYSTEM_READABLE`]), writes nothing, and connects only to `ports`
/// (HTTPS and DNS, [`HTTPS_AND_DNS`], or dev mode's loopback server); Unix
/// sockets only if this system resolves names through one.
pub fn login_proxy_restrictions(ports: &[u16], name_resolution_needs_unix_sockets: bool) -> Restrictions {
    let landlock = SYSTEM_READABLE
        .iter()
        .fold(landlock::Policy::new(), |policy, path| policy.allow_read(*path))
        .restrict_tcp(ports.iter().copied());
    let sockets = if name_resolution_needs_unix_sockets { Sockets::IpAndUnix } else { Sockets::Ip };
    Restrictions { landlock, sockets }
}

/// Landlock and seccomp of the sign-in window's demo-page thread (dev
/// mode): it only answers on the socket it was given; it reads and writes
/// no file, connects nowhere and creates no socket.
pub fn login_demo_restrictions() -> Restrictions {
    Restrictions { landlock: landlock::Policy::new().restrict_tcp([]), sockets: Sockets::None }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn allow_list_with(ports: &[u16]) -> landlock::Policy {
        SYSTEM_READABLE
            .iter()
            .fold(landlock::Policy::new(), |policy, path| policy.allow_read(*path))
            .restrict_tcp(ports.iter().copied())
    }

    #[test]
    fn services_get_https_dns_and_the_named_ports() {
        let services = BANK_HELPER.restrictions(&Reach::Services(vec![8443, 443]), false);
        assert_eq!(services, Restrictions { landlock: allow_list_with(&[53, 443, 8443]), sockets: Sockets::Ip });
        let with_unix = BANK_HELPER.restrictions(&Reach::Services(vec![]), true);
        assert_eq!(with_unix, Restrictions { landlock: allow_list_with(&[53, 443]), sockets: Sockets::IpAndUnix });
    }

    #[test]
    fn only_ports_get_only_their_own() {
        let only = BANK_HELPER.restrictions(&Reach::OnlyPorts(vec![3443]), false);
        assert_eq!(only, Restrictions { landlock: allow_list_with(&[3443]), sockets: Sockets::Ip });
        assert_eq!(BANK_HELPER.restrictions(&Reach::OnlyPorts(vec![3443]), true).sockets, Sockets::IpAndUnix);
        let none = BANK_HELPER.restrictions(&Reach::OnlyPorts(vec![]), false);
        assert_eq!(none.landlock, allow_list_with(&[]), "no port: no TCP");
    }

    #[test]
    fn offline_gets_no_port_and_no_socket() {
        for unix in [false, true] {
            let offline = BANK_HELPER.restrictions(&Reach::Offline, unix);
            assert_eq!(offline, Restrictions { landlock: allow_list_with(&[]), sockets: Sockets::None });
        }
    }

    #[test]
    fn the_seccomp_policy_is_for_this_process() {
        let restrictions = BANK_HELPER.restrictions(&Reach::Services(vec![]), false);
        assert_eq!(restrictions.seccomp(), SeccompPolicy::for_this_process().sockets(Sockets::Ip));
    }

    #[test]
    fn the_allow_list_holds_no_private_or_writable_tree() {
        for path in SYSTEM_READABLE {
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
    fn the_helper_gets_only_its_own_variables() {
        let environment = BANK_HELPER.environment;
        for passed in ["KONTOFUX_LOG", "KONTOFUX_BANK_HELPER_SANDBOX", "LANG", "LANGUAGE", "TZ", "LC_ALL", "LC_TIME"] {
            assert!(environment.passes(passed), "{passed}");
        }
        for kept in [
            "HOME",
            "PATH",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "P11_KIT_SERVER_ADDRESS",
            "SSH_AUTH_SOCK",
            "SSLKEYLOGFILE",
            "LD_PRELOAD",
            "TMPDIR",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "lang",
            "XLC_ALL",
            "LC",
            "LCALL",
            "LANG_",
        ] {
            assert!(!environment.passes(kept), "{kept}");
        }
    }

    #[test]
    fn refused_variables_are_never_passed() {
        let refusing =
            Environment { passed: &["SSL_CERT_FILE"], passed_prefixes: &["SSL_"], ..BANK_HELPER.environment };
        assert!(!refusing.passes("SSL_CERT_FILE") && !refusing.passes("SSL_CERT_DIR"));
        assert!(refusing.passes("SSL_OTHER"));
    }

    #[test]
    fn a_trust_store_override_is_found() {
        let environment = BANK_HELPER.environment;
        assert_eq!(environment.refused_variable(|_| false), None);
        assert_eq!(environment.refused_variable(|name| name == "SSL_CERT_DIR"), Some("SSL_CERT_DIR"));
        assert_eq!(environment.refused_variable(|name| name.starts_with("SSL_CERT_")), Some("SSL_CERT_FILE"));
    }

    #[test]
    fn only_off_turns_the_sandbox_off() {
        let environment = BANK_HELPER.environment;
        let with =
            |value: &'static str| move |name: &str| (name == BANK_HELPER_SANDBOX_SWITCH).then(|| value.to_owned());
        assert!(environment.sandbox_turned_off(with("off")));
        assert!(environment.sandbox_turned_off(with(" OFF ")));
        assert!(!environment.sandbox_turned_off(|_| None));
        assert!(!environment.sandbox_turned_off(with("0")));
        assert!(!environment.sandbox_turned_off(with("")));
        let without_switch = Environment { sandbox_switch: None, ..environment };
        assert!(!without_switch.sandbox_turned_off(|_| Some("off".to_owned())), "a kind without a switch");
    }

    #[test]
    fn the_plugin_host_reaches_https_and_dns_only_and_can_t_be_unsandboxed() {
        let online = PLUGIN_HOST.restrictions(&Reach::Services(vec![]), false);
        assert_eq!(online, Restrictions { landlock: allow_list_with(&[443, 53]), sockets: Sockets::Ip });
        let offline = PLUGIN_HOST.restrictions(&Reach::Offline, true);
        assert_eq!(offline, Restrictions { landlock: allow_list_with(&[]), sockets: Sockets::None });
        let environment = PLUGIN_HOST.environment;
        assert_eq!(environment.sandbox_switch, None);
        assert!(!environment.sandbox_turned_off(|_| Some("off".to_owned())));
        for passed in ["KONTOFUX_LOG", "LANG", "TZ", "LC_ALL", "KONTOFUX_PLUGIN_TEST_SERVER", "KONTOFUX_PLUGIN_TEST_CA"]
        {
            assert!(environment.passes(passed), "{passed}");
        }
        for kept in ["KONTOFUX_BANK_HELPER_SANDBOX", "HOME", "SSL_CERT_FILE", "HTTPS_PROXY", "https_proxy", "ALL_PROXY"]
        {
            assert!(!environment.passes(kept), "{kept}");
        }
        assert_eq!(environment.refused_variable(|name| name == "SSL_CERT_FILE"), Some("SSL_CERT_FILE"));
    }

    /// Applied as the host applies it: the user's files are out of reach,
    /// nothing can be written, and no Unix socket opens (whatever the
    /// system's name service would need).
    #[test]
    fn the_plugin_host_reads_no_user_file_writes_nothing_and_opens_no_unix_socket() {
        let dir = std::env::temp_dir().join(format!("kontofux-plugin-host-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let user_file = dir.join("user-file.txt");
        std::fs::write(&user_file, b"the user's data").unwrap();
        let contained = crate::tests::in_child(|| {
            let applied = PLUGIN_HOST.restrictions(&Reach::Services(vec![]), false).apply().unwrap();
            let enforced = matches!(applied.landlock, LandlockStatus::Enforced { .. })
                && matches!(applied.seccomp, SeccompStatus::Enforced);
            if !enforced {
                return !crate::tests_require_sandbox();
            }
            // SAFETY: socket only creates a descriptor (or fails); it is
            // never used, and the child exits right after.
            let unix_socket = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
            std::fs::read(&user_file).is_err()
                && std::fs::write(dir.join("written"), b"x").is_err()
                && unix_socket < 0
                && std::fs::metadata("/usr").is_ok()
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(contained, "the plugin host's policy leaves something open");
    }

    #[test]
    fn the_sign_in_window_reaches_only_its_proxy_and_the_proxy_only_its_ports() {
        assert_eq!(login_window_landlock(41_234), landlock::Policy::network_only().scoped().restrict_tcp([41_234]));
        assert_eq!(login_forwarder_restrictions().sockets, Sockets::IpAndUnix);
        assert_eq!(login_launcher_restrictions().sockets, Sockets::None);
        assert_eq!(login_launcher_restrictions().landlock, landlock::Policy::new().restrict_tcp([]));
        let proxy = login_proxy_restrictions(HTTPS_AND_DNS, false);
        assert_eq!(proxy.landlock, allow_list_with(&[53, 443]));
        assert_eq!(proxy.sockets, Sockets::Ip);
        assert_eq!(login_proxy_restrictions(&[4443], true).landlock, allow_list_with(&[4443]));
        assert_eq!(login_proxy_restrictions(&[4443], true).sockets, Sockets::IpAndUnix);
        let demo = login_demo_restrictions();
        assert_eq!(demo.landlock, landlock::Policy::new().restrict_tcp([]));
        assert_eq!(demo.sockets, Sockets::None);
    }

    /// In a thread of its own (as in the window), the proxy's domain lets
    /// it connect only to its ports and read no user file, and leaves the
    /// rest of the process alone.
    #[test]
    fn the_proxy_thread_s_domain_binds_only_that_thread() {
        let allowed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (allowed_port, other_addr) = (allowed.local_addr().unwrap().port(), other.local_addr().unwrap());
        let dir = std::env::temp_dir().join(format!("kontofux-proxy-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let user_file = dir.join("user-file.txt");
        std::fs::write(&user_file, b"the user's data").unwrap();
        let in_thread = {
            let user_file = user_file.clone();
            std::thread::spawn(move || {
                let applied = login_proxy_restrictions(&[allowed_port], false).apply().unwrap();
                let enforced = matches!(applied.landlock, LandlockStatus::Enforced { .. })
                    && matches!(applied.seccomp, SeccompStatus::Enforced);
                let to_allowed = std::net::TcpStream::connect(("127.0.0.1", allowed_port)).is_ok();
                let to_other = std::net::TcpStream::connect(other_addr).is_ok();
                (enforced, to_allowed, to_other, std::fs::read(&user_file).is_ok())
            })
            .join()
            .unwrap()
        };
        let outside = std::net::TcpStream::connect(other_addr).is_ok() && std::fs::read(&user_file).is_ok();
        let _ = std::fs::remove_dir_all(&dir);
        let (enforced, to_allowed, to_other, read_user_file) = in_thread;
        if !enforced {
            assert!(!crate::tests_require_sandbox(), "Landlock or seccomp isn't enforced here");
            return;
        }
        assert!(to_allowed, "its own port");
        assert!(!to_other, "another port");
        assert!(!read_user_file, "a user's file");
        assert!(outside, "the rest of the process is unrestricted");
    }
}
