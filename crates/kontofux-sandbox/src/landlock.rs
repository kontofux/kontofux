/* landlock.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! File system and network restriction with Landlock (Linux 5.13+, used
//! from ABI 2, Linux 5.19).
//!
//! A [`Policy`] made with [`Policy::new`] is an allow list: only the
//! [readable](Policy::allow_read) trees and files may be read, and nothing
//! may be written, created, removed or executed, except `/dev/null` (read
//! and write) and `/dev/urandom` (read). Everything else is denied: the
//! user's files, other devices (terminals, shared memory, input or security
//! tokens, GPUs, KVM), temporary directories.
//!
//! With [`Policy::restrict_tcp`] and ABI 4 (Linux 6.7) TCP sockets may
//! connect only to the given ports and bind to none. A
//! [network-only](Policy::network_only) policy restricts TCP alone and
//! leaves the file system to another layer (a process that must set up
//! namespaces itself, which a Landlock domain handling file access may not).
//!
//! Besides files, an enforced Landlock domain keeps the process from
//! tracing (`ptrace`, `/proc/<pid>/mem`, `process_vm_readv`) any process
//! outside it, and with ABI 6 (Linux 6.12) an allow-list policy also keeps
//! it from signalling them or connecting to their abstract Unix sockets.
//!
//! What Landlock doesn't restrict: `stat`/`access` on paths, changing
//! directories, `chmod`/`chown`/extended attributes/timestamps on paths,
//! `truncate` before ABI 3, connecting to pathname Unix sockets, UDP, and
//! files opened before the restriction. The helper's seccomp filter covers
//! the path-based calls and the socket families; no Landlock ABI up to 6
//! (the newest `<linux/landlock.h>` known here) has a right for connecting
//! to pathname Unix sockets.
//!
//! The kernel interface is used directly (`landlock_create_ruleset`,
//! `landlock_add_rule`, `landlock_restrict_self`); the structures below
//! mirror `<linux/landlock.h>`.

use std::ffi::CString;
use std::fmt;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::{set_no_new_privs, HardeningError};

// Access rights (`LANDLOCK_ACCESS_FS_*`) and the ABI that introduced them.
const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_CHAR: u64 = 1 << 6;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const MAKE_FIFO: u64 = 1 << 10;
const MAKE_BLOCK: u64 = 1 << 11;
const MAKE_SYM: u64 = 1 << 12;
/// ABI 2.
const REFER: u64 = 1 << 13;
/// ABI 3.
const TRUNCATE: u64 = 1 << 14;
/// ABI 5.
const IOCTL_DEV: u64 = 1 << 15;

/// Rights that apply to a file (not a directory) in a rule.
const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
/// For the readable trees: reading files and listing directories. Not
/// executing: Landlock's execute right covers `execve` only, loading a
/// library (`dlopen`, e.g. a name service module) needs just reading.
const READ_RIGHTS: u64 = READ_FILE | READ_DIR;
/// The devices any process may use, with no ioctls beyond the ones Landlock
/// always allows: `/dev/null` to discard output, `/dev/urandom` as the
/// fallback where `getrandom` is unavailable.
const DEVICES: &[(&str, u64)] = &[("/dev/null", READ_FILE | WRITE_FILE), ("/dev/urandom", READ_FILE)];

// `LANDLOCK_ACCESS_NET_*` (ABI 4).
const NET_BIND_TCP: u64 = 1 << 0;
const NET_CONNECT_TCP: u64 = 1 << 1;
const ALL_V1: u64 = EXECUTE
    | WRITE_FILE
    | READ_FILE
    | READ_DIR
    | REMOVE_DIR
    | REMOVE_FILE
    | MAKE_CHAR
    | MAKE_DIR
    | MAKE_REG
    | MAKE_SOCK
    | MAKE_FIFO
    | MAKE_BLOCK
    | MAKE_SYM;

// `LANDLOCK_SCOPE_*` (ABI 6).
const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
const SCOPE_SIGNAL: u64 = 1 << 1;

const CREATE_RULESET_VERSION: libc::c_uint = 1 << 0;
const RULE_PATH_BENEATH: libc::c_int = 1;
const RULE_NET_PORT: libc::c_int = 2;

/// The oldest ABI with network rules.
const NET_ABI: u32 = 4;
/// The oldest ABI with scoping (signals, abstract Unix sockets).
const SCOPE_ABI: u32 = 6;

/// The oldest ABI used: ABI 1 refuses every rename or link into another
/// directory, which software reasonably expects to work in its own data
/// directory.
pub const MIN_ABI: u32 = 2;

/// `struct landlock_ruleset_attr`. The kernel accepts a larger struct than
/// it knows as long as the unknown fields are zero.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

/// `struct landlock_path_beneath_attr` (packed in the kernel header).
#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// `struct landlock_net_port_attr` (packed in the kernel header).
#[repr(C, packed)]
struct NetPortAttr {
    allowed_access: u64,
    port: u64,
}

/// What the policy allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// `Some`: only these paths are readable, nothing is writable (see the
    /// module docs); `None`: the file system isn't restricted.
    readable: Option<Vec<PathBuf>>,
    /// More rights than reading below these paths (only with `readable`).
    extra: Vec<(PathBuf, Extra)>,
    /// `Some`: TCP may only connect to these ports.
    tcp_connect: Option<Vec<u16>>,
    /// Whether signals and abstract Unix sockets are scoped where the
    /// kernel can (ABI 6).
    scoped: bool,
}

/// What a path of [`Policy::allow_exec`], [`Policy::allow_write`] or
/// [`Policy::allow_device`] may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extra {
    /// Read, and run its programs.
    Execute,
    /// Everything: read, write, create, remove (not run).
    Write,
    /// A device (or a directory of them): read, write and its ioctls.
    Device,
}

impl Default for Policy {
    fn default() -> Self {
        Self::new()
    }
}

impl Policy {
    /// Nothing readable or writable but `/dev/null` and `/dev/urandom`
    /// (see the module docs), the network unrestricted, signals and
    /// abstract Unix sockets scoped.
    pub fn new() -> Self {
        Self { readable: Some(Vec::new()), extra: Vec::new(), tcp_connect: None, scoped: true }
    }

    /// The file system unrestricted, and nothing else restricted until
    /// [`Self::restrict_tcp`] is called: for a process that can only work
    /// inside a domain that handles no file access (it sets up namespaces,
    /// e.g. with bubblewrap, which such a domain refuses), so another layer
    /// restricts its files. Not scoped either: nothing has shown yet that
    /// such a process works with scoped abstract Unix sockets and signals.
    pub fn network_only() -> Self {
        Self { readable: None, extra: Vec::new(), tcp_connect: None, scoped: false }
    }

    /// Signals and abstract Unix sockets scoped as well (ABI 6): the
    /// process can't signal, or connect to the abstract sockets of,
    /// processes outside its domain.
    pub fn scoped(mut self) -> Self {
        self.scoped = true;
        self
    }

    /// Read access to `path` (as [`Self::allow_read`]) and running the
    /// programs below it. Nothing for a network-only policy.
    pub fn allow_exec(self, path: impl Into<PathBuf>) -> Self {
        self.with_extra(path.into(), Extra::Execute)
    }

    /// Every file system right below `path` (reading, writing, creating,
    /// removing; not running programs): a private directory. Nothing for a
    /// network-only policy.
    pub fn allow_write(self, path: impl Into<PathBuf>) -> Self {
        self.with_extra(path.into(), Extra::Write)
    }

    /// Using the device `path` (or the devices below a directory): reading,
    /// writing and its ioctls (a GPU). Nothing for a network-only policy.
    pub fn allow_device(self, path: impl Into<PathBuf>) -> Self {
        self.with_extra(path.into(), Extra::Device)
    }

    fn with_extra(mut self, path: PathBuf, extra: Extra) -> Self {
        if self.readable.is_some() {
            self.extra.push((path, extra));
        }
        self
    }

    /// Read access to `path`: a file, or a directory and everything below
    /// it. A path that isn't absolute or doesn't exist is ignored; a symlink
    /// is resolved when the policy is enforced, and its target becomes
    /// readable. A [network-only](Self::network_only) policy already lets
    /// every path be read (and written): nothing changes.
    pub fn allow_read(mut self, path: impl Into<PathBuf>) -> Self {
        if let Some(readable) = &mut self.readable {
            readable.push(path.into());
        }
        self
    }

    /// TCP sockets may connect only to `ports` and bind to none (Landlock
    /// ABI 4; on older kernels the network stays unrestricted and the
    /// status says so). No ports: no TCP at all. Calling it again adds
    /// ports.
    pub fn restrict_tcp(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
        let allowed = self.tcp_connect.get_or_insert_with(Vec::new);
        allowed.extend(ports);
        allowed.sort_unstable();
        allowed.dedup();
        self
    }
}

/// The outcome of [`restrict_self`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandlockStatus {
    /// The calling thread (and what it starts) is restricted.
    Enforced {
        /// The kernel's Landlock ABI version.
        abi: u32,
        /// Whether TCP is restricted as the policy asked (ABI 4); `false`
        /// also if the policy didn't ask.
        network: bool,
        /// Whether signals and abstract Unix sockets are scoped (ABI 6).
        scoped: bool,
    },
    /// The kernel can't enforce it; nothing changed.
    Unavailable(Unavailable),
}

/// Why Landlock isn't used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The kernel has no Landlock (older than 5.13, or built without it).
    NotInKernel,
    /// Landlock is built in but not enabled (`lsm=` boot parameter).
    Disabled,
    /// The system call is blocked, e.g. by a container's seccomp policy.
    Blocked,
    /// The kernel's ABI is older than [`MIN_ABI`].
    TooOld(u32),
    /// The kernel's ABI (here) can enforce nothing the policy asks for: a
    /// [network-only](Policy::network_only) policy before ABI 4.
    NothingToEnforce(u32),
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unavailable::NotInKernel => f.write_str("the kernel has no Landlock support"),
            Unavailable::Disabled => f.write_str("Landlock is disabled in this kernel's configuration"),
            Unavailable::Blocked => f.write_str("Landlock's system calls are blocked here"),
            Unavailable::TooOld(abi) => write!(f, "the kernel's Landlock ABI {abi} is older than {MIN_ABI}"),
            Unavailable::NothingToEnforce(abi) => {
                write!(f, "the kernel's Landlock ABI {abi} can enforce none of the policy's restrictions")
            }
        }
    }
}

/// The kernel's Landlock ABI version.
pub fn abi_version() -> Result<u32, Unavailable> {
    // SAFETY: the version query takes no attribute (NULL, size 0).
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    if result >= 0 {
        return Ok(u32::try_from(result).unwrap_or(0));
    }
    Err(match io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOSYS) => Unavailable::NotInKernel,
        Some(libc::EOPNOTSUPP) => Unavailable::Disabled,
        _ => Unavailable::Blocked,
    })
}

/// The file system rights an ABI version knows.
fn handled_rights(abi: u32) -> u64 {
    let mut rights = ALL_V1;
    if abi >= 2 {
        rights |= REFER;
    }
    if abi >= 3 {
        rights |= TRUNCATE;
    }
    if abi >= 5 {
        rights |= IOCTL_DEV;
    }
    rights
}

/// What [`restrict_self`] asks a kernel of one ABI version for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ruleset {
    attr: RulesetAttr,
    /// Path rules with the rights to grant, already limited to the handled
    /// ones.
    paths: Vec<(PathBuf, u64)>,
    /// Ports TCP may connect to.
    ports: Vec<u16>,
}

/// The ruleset for `policy` on a kernel with Landlock ABI `abi`; `None` if
/// that ABI can enforce nothing of it.
fn plan(policy: &Policy, abi: u32) -> Option<Ruleset> {
    let handled = if policy.readable.is_some() { handled_rights(abi) } else { 0 };
    let tcp_ports = policy.tcp_connect.as_deref().filter(|_| abi >= NET_ABI);
    let attr = RulesetAttr {
        handled_access_fs: handled,
        handled_access_net: if tcp_ports.is_some() { NET_BIND_TCP | NET_CONNECT_TCP } else { 0 },
        scoped: if policy.scoped && abi >= SCOPE_ABI { SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL } else { 0 },
    };
    if attr == (RulesetAttr { handled_access_fs: 0, handled_access_net: 0, scoped: 0 }) {
        return None;
    }
    let paths = rules(policy).into_iter().map(|(path, rights)| (path, rights & handled)).collect();
    Some(Ruleset { attr, paths, ports: tcp_ports.unwrap_or_default().to_vec() })
}

/// Restricts the calling thread (and threads and processes it starts
/// afterwards) to `policy`. Sets `PR_SET_NO_NEW_PRIVS` first. On kernels
/// without a usable Landlock nothing changes and the status says why.
pub fn restrict_self(policy: &Policy) -> Result<LandlockStatus, HardeningError> {
    let abi = match abi_version() {
        Ok(abi) if abi >= MIN_ABI => abi,
        Ok(abi) => return Ok(LandlockStatus::Unavailable(Unavailable::TooOld(abi))),
        Err(reason) => return Ok(LandlockStatus::Unavailable(reason)),
    };
    let Some(Ruleset { attr, paths, ports }) = plan(policy, abi) else {
        return Ok(LandlockStatus::Unavailable(Unavailable::NothingToEnforce(abi)));
    };
    // SAFETY: `attr` is a valid ruleset attribute of the given size.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttr,
            std::mem::size_of_val(&attr),
            0 as libc::c_uint,
        )
    };
    if fd < 0 {
        return blocked_or("create a Landlock ruleset");
    }
    // SAFETY: a fresh descriptor owned by nobody else.
    let ruleset = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };

    for (path, rights) in paths {
        add_rule(&ruleset, &path, rights)?;
    }
    for port in ports {
        add_port_rule(&ruleset, port)?;
    }

    set_no_new_privs()?;
    // SAFETY: a valid ruleset descriptor, no flags.
    let result = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0 as libc::c_uint) };
    if result < 0 {
        return blocked_or("enforce the Landlock ruleset");
    }
    Ok(LandlockStatus::Enforced { abi, network: attr.handled_access_net != 0, scoped: attr.scoped != 0 })
}

/// After a failed Landlock call: [`Unavailable::Blocked`] if a security
/// policy (e.g. a container's or Flatpak's seccomp filter) refused the
/// call, an error otherwise.
fn blocked_or(step: &'static str) -> Result<LandlockStatus, HardeningError> {
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EPERM | libc::ENOSYS | libc::EOPNOTSUPP) => Ok(LandlockStatus::Unavailable(Unavailable::Blocked)),
        _ => Err(HardeningError { step, error }),
    }
}

/// Grants `rights` below `path` (only the file rights if it isn't a
/// directory). A path that doesn't exist or can't be opened is skipped: it
/// then simply stays inaccessible.
fn add_rule(ruleset: &OwnedFd, path: &Path, rights: u64) -> Result<(), HardeningError> {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else { return Ok(()) };
    // SAFETY: a valid NUL-terminated path; O_PATH opens without reading.
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if fd < 0 {
        log::debug!("Landlock: skipping {}: {}", path.display(), io::Error::last_os_error());
        return Ok(());
    }
    // SAFETY: a fresh descriptor owned by nobody else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // The type of what was opened, not of what the path names by now.
    // SAFETY: an all-zero stat is a valid value to be filled in.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor (fstat works on O_PATH ones) and buffer.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } < 0 {
        return Err(HardeningError { step: "inspect a Landlock rule's path", error: io::Error::last_os_error() });
    }
    let is_dir = stat.st_mode & libc::S_IFMT == libc::S_IFDIR;
    let allowed_access = if is_dir { rights } else { rights & FILE_RIGHTS };
    if allowed_access == 0 {
        return Ok(());
    }
    let attr = PathBeneathAttr { allowed_access, parent_fd: fd.as_raw_fd() };
    // SAFETY: valid ruleset and rule attribute; the kernel copies `attr`.
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_PATH_BENEATH,
            &attr as *const PathBeneathAttr,
            0 as libc::c_uint,
        )
    };
    if result < 0 {
        return Err(HardeningError { step: "add a Landlock rule", error: io::Error::last_os_error() });
    }
    Ok(())
}

/// Lets TCP sockets connect to `port`.
fn add_port_rule(ruleset: &OwnedFd, port: u16) -> Result<(), HardeningError> {
    let attr = NetPortAttr { allowed_access: NET_CONNECT_TCP, port: u64::from(port) };
    // SAFETY: valid ruleset and rule attribute; the kernel copies `attr`.
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_NET_PORT,
            &attr as *const NetPortAttr,
            0 as libc::c_uint,
        )
    };
    if result < 0 {
        return Err(HardeningError { step: "add a Landlock port rule", error: io::Error::last_os_error() });
    }
    Ok(())
}

/// The rules for `policy`: read rights for the readable paths, and the
/// devices; none if the file system isn't restricted.
fn rules(policy: &Policy) -> Vec<(PathBuf, u64)> {
    let Some(readable) = &policy.readable else { return Vec::new() };
    let readable = readable.iter().filter(|path| path.is_absolute()).map(|path| (path.clone(), READ_RIGHTS));
    let extra = policy.extra.iter().filter(|(path, _)| path.is_absolute()).map(|(path, extra)| {
        let rights = match extra {
            Extra::Execute => READ_RIGHTS | EXECUTE,
            Extra::Write => ALL_V1 & !EXECUTE | REFER | TRUNCATE,
            Extra::Device => READ_FILE | WRITE_FILE | READ_DIR | IOCTL_DEV,
        };
        (path.clone(), rights)
    });
    readable.chain(extra).chain(DEVICES.iter().map(|&(device, rights)| (PathBuf::from(device), rights))).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read, Write};
    use std::os::unix::fs::DirBuilderExt;
    use std::thread;

    use super::*;

    /// A private temporary directory, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let mut random = [0u8; 8];
            // SAFETY: fills the buffer with random bytes.
            let filled = unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) };
            assert_eq!(filled, 8);
            let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let path = std::env::temp_dir().join(format!("kontofux-sandbox-{label}-{name}"));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Whether a restriction applied by a test may be checked: skips with
    /// a note where the kernel can't (unless the sandbox is required).
    fn enforced(status: &LandlockStatus) -> bool {
        match status {
            LandlockStatus::Enforced { .. } => true,
            LandlockStatus::Unavailable(reason) => {
                assert!(!crate::tests_require_sandbox(), "Landlock is required but {reason}");
                eprintln!("Landlock not tested: {reason}");
                false
            }
        }
    }

    #[test]
    fn rights_follow_the_abi() {
        assert_eq!(handled_rights(1), (1 << 13) - 1);
        assert_eq!(handled_rights(2), ALL_V1 | REFER);
        assert_eq!(handled_rights(4), ALL_V1 | REFER | TRUNCATE);
        assert_eq!(handled_rights(6), ALL_V1 | REFER | TRUNCATE | IOCTL_DEV);
        assert_eq!(std::mem::size_of::<PathBeneathAttr>(), 12);
        assert_eq!(std::mem::size_of::<NetPortAttr>(), 16);
        assert_eq!(std::mem::size_of::<RulesetAttr>(), 24);
        // Read only: nothing a granted path allows changes or runs anything.
        let granted = DEVICES.iter().fold(READ_RIGHTS, |all, &(_, rights)| all | rights);
        assert_eq!(granted, READ_FILE | READ_DIR | WRITE_FILE);
    }

    #[test]
    fn tcp_ports_accumulate_once_each() {
        let policy = Policy::new().restrict_tcp([443, 53]).restrict_tcp([443, 8443]);
        assert_eq!(policy.tcp_connect, Some(vec![53, 443, 8443]));
        let network_only = Policy::network_only().restrict_tcp([443]).restrict_tcp([53]);
        assert_eq!(network_only.tcp_connect, Some(vec![53, 443]));
        assert_eq!(Policy::new().tcp_connect, None);
        assert_eq!(Policy::new().restrict_tcp([]).tcp_connect, Some(vec![]), "no TCP at all");
    }

    /// A ruleset attribute: handled file and network rights, scopes.
    fn attr(handled_access_fs: u64, handled_access_net: u64, scoped: u64) -> RulesetAttr {
        RulesetAttr { handled_access_fs, handled_access_net, scoped }
    }

    #[test]
    fn an_allow_list_handles_every_file_right_tcp_from_abi_4_and_scopes_from_abi_6() {
        let policy = Policy::new().allow_read("/usr").restrict_tcp([443, 53]);
        let paths = |handled: u64| {
            vec![
                (PathBuf::from("/usr"), READ_RIGHTS & handled),
                (PathBuf::from("/dev/null"), (READ_FILE | WRITE_FILE) & handled),
                (PathBuf::from("/dev/urandom"), READ_FILE & handled),
            ]
        };
        let net = NET_BIND_TCP | NET_CONNECT_TCP;
        let scopes = SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL;
        for (abi, expected_attr, ports) in [
            (2, attr(handled_rights(2), 0, 0), vec![]),
            (3, attr(handled_rights(3), 0, 0), vec![]),
            (4, attr(handled_rights(4), net, 0), vec![53, 443]),
            (5, attr(handled_rights(5), net, 0), vec![53, 443]),
            (6, attr(handled_rights(6), net, scopes), vec![53, 443]),
            (7, attr(handled_rights(7), net, scopes), vec![53, 443]),
        ] {
            let expected = Ruleset { attr: expected_attr, paths: paths(expected_attr.handled_access_fs), ports };
            assert_eq!(plan(&policy, abi), Some(expected), "ABI {abi}");
        }
        // Without TCP rules the network isn't handled at all.
        let files_only = plan(&Policy::new(), 6).unwrap();
        assert_eq!((files_only.attr, files_only.ports), (attr(handled_rights(6), 0, scopes), vec![]));
        // No ports: TCP handled, nothing allowed.
        let no_tcp = plan(&Policy::new().restrict_tcp([]), 4).unwrap();
        assert_eq!((no_tcp.attr.handled_access_net, no_tcp.ports), (net, vec![]));
    }

    #[test]
    fn a_network_only_policy_handles_tcp_alone() {
        let policy = Policy::network_only().restrict_tcp([8443]);
        for abi in [2, 3] {
            assert_eq!(plan(&policy, abi), None, "ABI {abi} has no network rules");
        }
        for abi in [4, 5, 6, 7] {
            let expected =
                Ruleset { attr: attr(0, NET_BIND_TCP | NET_CONNECT_TCP, 0), paths: vec![], ports: vec![8443] };
            assert_eq!(plan(&policy, abi), Some(expected), "ABI {abi}");
        }
        assert_eq!(plan(&Policy::network_only(), 6), None, "nothing asked for");
        assert_eq!(Policy::network_only().allow_read("/usr"), Policy::network_only(), "already readable");
        assert_ne!(Policy::network_only(), Policy::new());
        assert_eq!(Policy::default(), Policy::new());
    }

    #[test]
    fn a_scoped_network_only_policy_scopes_from_abi_6() {
        let policy = Policy::network_only().scoped().restrict_tcp([8443]);
        let net = NET_BIND_TCP | NET_CONNECT_TCP;
        assert_eq!(plan(&policy, 5).unwrap().attr, attr(0, net, 0));
        assert_eq!(plan(&policy, 6).unwrap().attr, attr(0, net, SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL));
        assert!(plan(&policy, 6).unwrap().paths.is_empty(), "the file system stays unhandled");
        assert_eq!(Policy::network_only().allow_write("/tmp"), Policy::network_only(), "nothing to add");
    }

    #[test]
    fn programs_private_directories_and_devices_get_their_own_rights() {
        let policy = Policy::new().allow_exec("/app").allow_write("/run/private").allow_device("/dev/dri");
        let rules = rules(&policy);
        let rights = |path: &str| rules.iter().find(|(rule, _)| rule == Path::new(path)).map(|(_, rights)| *rights);
        assert_eq!(rights("/app"), Some(READ_RIGHTS | EXECUTE));
        let write = rights("/run/private").unwrap();
        assert!(write & WRITE_FILE != 0 && write & MAKE_REG != 0 && write & REMOVE_FILE != 0 && write & MAKE_SOCK != 0);
        assert_eq!(write & EXECUTE, 0, "nothing written there runs");
        assert_eq!(rights("/dev/dri"), Some(READ_FILE | WRITE_FILE | READ_DIR | IOCTL_DEV));
    }

    #[test]
    fn only_absolute_paths_and_the_devices_become_rules() {
        let policy = Policy::new().allow_read("/usr").allow_read("relative").allow_read("/etc/hosts");
        assert_eq!(
            rules(&policy),
            [
                (PathBuf::from("/usr"), READ_RIGHTS),
                (PathBuf::from("/etc/hosts"), READ_RIGHTS),
                (PathBuf::from("/dev/null"), READ_FILE | WRITE_FILE),
                (PathBuf::from("/dev/urandom"), READ_FILE),
            ]
        );
    }

    #[test]
    fn only_the_allowed_paths_are_readable_and_nothing_is_writable() {
        let allowed = TempDir::new("allowed");
        let elsewhere = TempDir::new("elsewhere");
        fs::create_dir(allowed.0.join("dir")).unwrap();
        fs::write(allowed.0.join("dir/file"), b"data").unwrap();
        fs::write(elsewhere.0.join("secret"), b"key").unwrap();
        fs::write(elsewhere.0.join("single"), b"one").unwrap();
        // A link inside an allowed tree leads nowhere it doesn't allow.
        std::os::unix::fs::symlink(elsewhere.0.join("secret"), allowed.0.join("dir/link")).unwrap();
        // An allowed link makes its target readable.
        std::os::unix::fs::symlink(elsewhere.0.join("single"), allowed.0.join("single-link")).unwrap();
        let policy = Policy::new()
            .allow_read(allowed.0.join("dir"))
            .allow_read(allowed.0.join("single-link"))
            .allow_read(allowed.0.join("missing"));
        let (allowed_path, elsewhere_path) = (allowed.0.clone(), elsewhere.0.clone());

        // Landlock applies to the calling thread only: restrict a fresh one.
        let checked = thread::spawn(move || {
            let status = restrict_self(&policy).unwrap();
            if !enforced(&status) {
                return false;
            }
            let LandlockStatus::Enforced { abi, network, scoped } = status else { unreachable!() };
            assert!(!network, "no TCP rules asked for");
            assert_eq!(scoped, abi >= SCOPE_ABI);
            let denied = |result: io::Result<()>| {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            };
            assert_eq!(fs::read(allowed_path.join("dir/file")).unwrap(), b"data");
            assert!(fs::read_dir(allowed_path.join("dir")).is_ok());
            assert_eq!(fs::read(elsewhere_path.join("single")).unwrap(), b"one");
            denied(fs::read(allowed_path.join("dir/link")).map(drop));
            denied(fs::read(elsewhere_path.join("secret")).map(drop));
            assert!(elsewhere_path.join("secret").exists(), "stat isn't restricted");
            denied(fs::read_dir(&allowed_path).map(drop));
            denied(fs::read_dir("/usr").map(drop));
            // Nothing is writable, not even in the readable tree.
            denied(fs::write(allowed_path.join("dir/new"), b"x"));
            denied(fs::OpenOptions::new().append(true).open(allowed_path.join("dir/file")).map(drop));
            denied(fs::create_dir(allowed_path.join("dir/sub")));
            denied(fs::remove_file(allowed_path.join("dir/file")));
            denied(fs::write(elsewhere_path.join("new"), b"x"));
            // Of /dev only null (read and write) and urandom (read).
            fs::OpenOptions::new().write(true).open("/dev/null").unwrap().write_all(b"x").unwrap();
            let mut random = [0u8; 8];
            fs::File::open("/dev/urandom").unwrap().read_exact(&mut random).unwrap();
            denied(fs::OpenOptions::new().write(true).open("/dev/urandom").map(drop));
            denied(fs::File::open("/dev/zero").map(drop));
            denied(fs::read_dir("/dev").map(drop));
            if Path::new("/dev/tty").exists() {
                denied(fs::OpenOptions::new().read(true).write(true).open("/dev/tty").map(drop));
            }
            true
        })
        .join()
        .unwrap();

        // The test thread itself was never restricted.
        fs::write(elsewhere.0.join("new"), b"x").unwrap();
        if checked {
            assert!(!allowed.0.join("dir/new").exists() && !allowed.0.join("dir/sub").exists());
            assert!(allowed.0.join("dir/file").exists());
        }
    }

    /// A network-only domain restricts TCP alone: files stay readable and
    /// writable, and nothing is scoped.
    #[test]
    fn a_network_only_thread_keeps_its_files_and_reaches_only_its_port() {
        use std::net::{Ipv4Addr, TcpListener, TcpStream};

        let dir = TempDir::new("network-only");
        let allowed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (allowed_port, other_port) = (allowed.local_addr().unwrap().port(), other.local_addr().unwrap().port());
        let policy = Policy::network_only().restrict_tcp([allowed_port]);
        let path = dir.0.join("file");

        let result = thread::spawn(move || {
            let status = restrict_self(&policy).unwrap();
            let written = fs::write(&path, b"data").and_then(|()| fs::read(&path));
            let connect = |port| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map(drop);
            let bind = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map(drop);
            (status, written.unwrap(), fs::read_dir("/usr").is_ok(), connect(allowed_port), connect(other_port), bind)
        })
        .join()
        .unwrap();
        let (status, written, usr_listed, to_allowed, to_other, bind) = result;
        assert_eq!(written, b"data");
        assert!(usr_listed);
        to_allowed.expect("the allowed port is reachable");
        match abi_version() {
            Ok(abi) if (MIN_ABI..NET_ABI).contains(&abi) => {
                assert_eq!(status, LandlockStatus::Unavailable(Unavailable::NothingToEnforce(abi)));
                return;
            }
            _ if !enforced(&status) => return,
            _ => {}
        }
        let LandlockStatus::Enforced { network, scoped, .. } = status else { unreachable!() };
        assert!(network && !scoped, "{status:?}");
        assert_eq!(to_other.unwrap_err().raw_os_error(), Some(libc::EACCES));
        assert_eq!(bind.unwrap_err().raw_os_error(), Some(libc::EACCES));
    }

    #[test]
    fn tcp_connects_only_to_allowed_ports() {
        use std::net::{Ipv4Addr, TcpListener, TcpStream};

        let allowed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (allowed_port, other_port) = (allowed.local_addr().unwrap().port(), other.local_addr().unwrap().port());
        let policy = Policy::new().restrict_tcp([allowed_port]);

        let result = thread::spawn(move || {
            let status = restrict_self(&policy).unwrap();
            let connect = |port| TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map(drop);
            let bind = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map(drop);
            (status, connect(allowed_port), connect(other_port), bind)
        })
        .join()
        .unwrap();
        let (status, to_allowed, to_other, bind) = result;
        if !enforced(&status) {
            return;
        }
        to_allowed.expect("the allowed port is reachable");
        let LandlockStatus::Enforced { abi, network, .. } = status else { unreachable!() };
        if abi < NET_ABI {
            // The network stays unrestricted, and the status says so.
            assert!(!network);
            assert!(to_other.is_ok() && bind.is_ok());
            return;
        }
        assert!(network);
        assert_eq!(to_other.unwrap_err().raw_os_error(), Some(libc::EACCES));
        assert_eq!(bind.unwrap_err().raw_os_error(), Some(libc::EACCES));
    }
}
