/* sandbox.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The helper's sandbox (see `docs/threat-model.md`).
//!
//! The helper parses data from the bank and from files and runs TLS, so it
//! is the process most likely to be taken over. Its policy is
//! [`BANK_HELPER`] in `kontofux-sandbox`; before it reads the first request
//! it
//!
//! 1. starts its own session and becomes non-dumpable with no new
//!    privileges, no core dumps and the policy's resource limits
//!    ([`kontofux_sandbox::harden_process`]);
//! 2. restricts the file system with Landlock to an allow list: it may read
//!    only the system's libraries ([`SYSTEM_READABLE`]: `/usr`, `/lib*`,
//!    the Flatpak's `/app`, the dynamic linker's cache), the resolver
//!    configuration and the trust stores, and write nothing but
//!    `/dev/null`. The backend keeps its state in the app's database, never
//!    on disk; the user's files, the app's data, temporary directories and
//!    devices stay out of reach. With Landlock ABI 4 TCP may only connect to
//!    443, 53 and the ports the app names (a bank server URL's explicit
//!    port), in dev mode only to the demo bank's port, offline to none, and
//!    bind to none;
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
//!
//! [`SYSTEM_READABLE`]: kontofux_sandbox::policy::SYSTEM_READABLE
//! [`TRUST_STORE_OVERRIDES`]: kontofux_sandbox::policy::TRUST_STORE_OVERRIDES

use kontofux_banking::sandbox::{LandlockReport, Protection, SandboxReport, SeccompReport, UnixSocketNeed};
use kontofux_sandbox::landlock::LandlockStatus;
use kontofux_sandbox::policy::{self, Reach, BANK_HELPER};
use kontofux_sandbox::seccomp::SeccompStatus;
use kontofux_sandbox::HardeningError;

/// What on this system needs Unix sockets inside a helper with `reach`
/// (see the module docs); empty if it can do without, and always offline.
/// Call it before [`restrict`]: it reads configuration.
pub fn unix_socket_needs(reach: &Reach) -> Vec<UnixSocketNeed> {
    if *reach == Reach::Offline || !policy::name_resolution_needs_unix_sockets() {
        return Vec::new();
    }
    vec![UnixSocketNeed::NameResolution]
}

/// Landlock and seccomp (steps 2 and 3) for `reach`; returns what applied,
/// for the app. Unavailable kernel features are logged and skipped; an
/// error means a restriction failed half-way, which is fatal.
pub fn restrict(reach: &Reach, unix_sockets_for: Vec<UnixSocketNeed>) -> Result<SandboxReport, HardeningError> {
    let applied = BANK_HELPER.restrictions(reach, !unix_sockets_for.is_empty()).apply()?;
    let landlock = match applied.landlock {
        LandlockStatus::Enforced { abi, network, scoped } => Some(LandlockReport { abi, network, scoped }),
        LandlockStatus::Unavailable(reason) => {
            log::warn!("sandbox: no file system restriction: {reason}");
            None
        }
    };
    if !unix_sockets_for.is_empty() {
        log::info!("sandbox: Unix sockets stay allowed, this system needs them for {unix_sockets_for:?}");
    }
    let seccomp = match applied.seccomp {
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
    use std::fs;
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    use kontofux_banking_fints::{Connector, HttpsConnector};
    use kontofux_sandbox::landlock::Policy;
    use kontofux_sandbox::policy::SYSTEM_READABLE;
    use kontofux_sandbox::seccomp::{SeccompPolicy, Sockets};

    use super::*;

    /// The read allow list as the helper had it in 0.0.7, written out.
    const READABLE_0_0_7: [&str; 21] = [
        "/usr",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/app",
        "/etc/ld.so.cache",
        "/etc/resolv.conf",
        "/etc/hosts",
        "/etc/nsswitch.conf",
        "/etc/gai.conf",
        "/etc/host.conf",
        "/etc/services",
        "/run/systemd/resolve",
        "/etc/ssl/certs",
        "/etc/ssl/cert.pem",
        "/etc/ssl/ca-bundle.pem",
        "/etc/pki/tls/certs",
        "/etc/pki/tls/cacert.pem",
        "/etc/pki/ca-trust/extracted",
        "/etc/ca-certificates",
    ];

    /// The helper's effective policy is the one of 0.0.7, written out here:
    /// what it may read (nothing writable but `/dev/null`, a fixed part of
    /// every Landlock policy), its TCP ports and socket families for each
    /// reach, with and without Unix sockets for name resolution, its
    /// resource limits and the variables it refuses or obeys. Moving the
    /// policy into `kontofux-sandbox` changed none of it.
    #[test]
    fn the_effective_policy_is_the_one_of_0_0_7() {
        let landlock = |ports: &[u16]| {
            READABLE_0_0_7
                .iter()
                .fold(Policy::new(), |policy, path| policy.allow_read(*path))
                .restrict_tcp(ports.to_vec())
        };
        let seccomp = |sockets| SeccompPolicy::for_this_process().sockets(sockets);
        let cases: [(Reach, &[u16], Sockets, Sockets); 6] = [
            (Reach::Offline, &[], Sockets::None, Sockets::None),
            (Reach::Services(vec![]), &[53, 443], Sockets::Ip, Sockets::IpAndUnix),
            (Reach::Services(vec![8443, 443, 8443]), &[53, 443, 8443], Sockets::Ip, Sockets::IpAndUnix),
            (Reach::Services(vec![53]), &[53, 443], Sockets::Ip, Sockets::IpAndUnix),
            (Reach::OnlyPorts(vec![3443]), &[3443], Sockets::Ip, Sockets::IpAndUnix),
            (Reach::OnlyPorts(vec![]), &[], Sockets::Ip, Sockets::IpAndUnix),
        ];
        for (reach, ports, without_unix, with_unix) in cases {
            for (unix, sockets) in [(false, without_unix), (true, with_unix)] {
                let restrictions = BANK_HELPER.restrictions(&reach, unix);
                assert_eq!(restrictions.landlock, landlock(ports), "{reach:?}");
                assert_eq!(restrictions.seccomp(), seccomp(sockets), "{reach:?}, Unix sockets {unix}");
            }
        }
        assert!(unix_socket_needs(&Reach::Offline).is_empty());
        assert_eq!(
            BANK_HELPER.limits,
            kontofux_sandbox::ResourceLimits { max_open_files: 1024, max_file_size: 256 << 20, max_data_size: 4 << 30 }
        );
        assert_eq!(BANK_HELPER.environment.refused, ["SSL_CERT_FILE", "SSL_CERT_DIR"]);
        assert_eq!(BANK_HELPER.environment.sandbox_switch, Some("KONTOFUX_BANK_HELPER_SANDBOX"));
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
            let reach = Reach::Services(vec![]);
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
                if let Some(home) = home.filter(|home| !SYSTEM_READABLE.iter().any(|path| home.starts_with(path))) {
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
