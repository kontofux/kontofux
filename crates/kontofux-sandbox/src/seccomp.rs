/* seccomp.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A seccomp filter refusing system calls, and system call arguments, the
//! bank helper never needs.
//!
//! Mostly a deny list, not an allow list: the helper runs C code (aws-lc's
//! cryptography, glibc's resolver and the name service modules the system
//! configures) whose exact system calls vary between versions and
//! distributions, and an allow list missing one would break online banking
//! in ways no test here can see. The refused calls are the ones an attacker
//! who took over the helper would want next and that none of this code
//! uses:
//!
//! - starting programs and processes: `execve`, `execveat`, `fork`,
//!   `vfork`, `clone` unless it starts a thread (`CLONE_THREAD`, which
//!   can't be combined with new namespaces), and `clone3`, whose flags a
//!   filter can't read; it answers `ENOSYS`, so glibc falls back to `clone`;
//! - other processes: `ptrace`, `process_vm_*`, `process_madvise`,
//!   `process_mrelease`, `kcmp`, `pidfd_getfd`, `pidfd_send_signal`,
//!   `tkill`, and signals (`kill`, `tgkill`, `rt_sigqueueinfo`,
//!   `rt_tgsigqueueinfo`, `pidfd_open`) and resource limits (`prlimit64`)
//!   for any process but the helper itself, and making a descriptor signal
//!   another process (`fcntl` `F_SETOWN`/`F_SETOWN_EX`, `ioctl`
//!   `FIOSETOWN`/`SIOCSPGRP`);
//! - kernel interfaces with a history of exploitable bugs: BPF, perf,
//!   io_uring, userfaultfd, keyrings, `memfd_secret`, SysV IPC and POSIX
//!   message queues (other programs' objects of the same user), socket
//!   families other than IP and route netlink, `personality` changes
//!   (e.g. switching off address space randomisation);
//! - kernel code, namespaces, mounts and system administration;
//! - what Landlock doesn't cover on paths: `truncate` (Landlock only from
//!   ABI 3), `chmod`, `chown`, extended attributes and timestamps
//!   (`utimensat` with a path). The descriptor-based variants (`ftruncate`,
//!   `fchmod`, `fchown`, `futimens`) stay: they need a descriptor that
//!   Landlock already checked;
//! - listening for connections (`listen`, `accept`); a thread that serves
//!   on a socket it was given before (the sign-in window's proxy) may
//!   accept connections ([`SeccompPolicy::accepting`]), never listen;
//! - injecting input into a terminal (`ioctl` `TIOCSTI`, `TIOCLINUX`).
//!
//! # Sockets
//!
//! The policy decides which sockets `socket()` may create ([`Sockets`]);
//! every other family fails with `EAFNOSUPPORT`:
//!
//! - [`Sockets::None`]: none at all, for work that never talks to the
//!   network (the helper's offline requests);
//! - [`Sockets::Ip`]: `AF_INET`/`AF_INET6` (the bank, DNS) and `AF_NETLINK`
//!   of the `NETLINK_ROUTE` protocol only (glibc's `getaddrinfo` asks it for
//!   the interface addresses);
//! - [`Sockets::IpAndUnix`]: `AF_UNIX` as well. A pathname Unix socket
//!   reaches the session bus, the systemd user manager or key agents, and
//!   neither Landlock (up to ABI 6) nor seccomp can tell one socket path
//!   from another, so this is only for systems that resolve host names
//!   through a socket alone (nss-resolve without the `dns` fallback; the
//!   bank helper decides that before it restricts itself, see its `sandbox`
//!   module). Name service modules treat `EAFNOSUPPORT` like a daemon that
//!   isn't running: nscd and nss-resolve (`resolve [!UNAVAIL=return] dns`)
//!   then fall back to glibc's own DNS client.
//!
//! `socketpair()` stays allowed for stream and seqpacket sockets, which stay
//! connected to each other; a datagram socket of a pair could send to any
//! datagram socket on the system.
//!
//! # Arguments
//!
//! Arguments are compared in their low 32 bits where the kernel reads an
//! `int` (it ignores the high bits; a filter comparing all 64 bits could be
//! bypassed through them), in all 64 bits for `utimensat`'s path pointer.
//! The offsets assume a little-endian architecture.
//!
//! Refused calls fail with `EPERM` (sockets: `EAFNOSUPPORT`, `clone3`:
//! `ENOSYS`); calls of another architecture's ABI (32-bit `int 0x80`, x32)
//! are refused entirely, so the rules can't be bypassed through them.

use std::io;

use crate::{set_no_new_privs, HardeningError};

/// `AUDIT_ARCH_*` of the architecture this is built for (`<linux/audit.h>`).
#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xC000_00B7;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const _: () = assert!(cfg!(target_endian = "little"), "the argument offsets assume little endian");

/// x32 system calls on x86_64 have this bit set in their number.
#[cfg(target_arch = "x86_64")]
const X32_SYSCALL_BIT: u32 = 0x4000_0000;

/// System calls added after the `libc` crate's tables for every
/// architecture: since Linux 5.x new calls have the same number on all
/// architectures. On older kernels the numbers are unassigned, and
/// refusing them changes nothing.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod unified {
    /// `fchmodat2` (Linux 6.6).
    pub const SYS_FCHMODAT2: libc::c_long = 452;
    /// `setxattrat` (Linux 6.13).
    pub const SYS_SETXATTRAT: libc::c_long = 463;
    /// `removexattrat` (Linux 6.13).
    pub const SYS_REMOVEXATTRAT: libc::c_long = 466;
}

/// `ioctl` requests that inject input into a terminal (`<asm-generic/ioctls.h>`).
const TIOCSTI: u32 = 0x5412;
const TIOCLINUX: u32 = 0x541C;
/// `fcntl` command setting a descriptor's owner with a thread or process
/// group (`<asm-generic/fcntl.h>`; not in the `libc` crate).
const F_SETOWN_EX: u32 = 15;
/// `ioctl` requests that make a descriptor signal a process of the
/// caller's choice (`<asm-generic/sockios.h>`).
const FIOSETOWN: u32 = 0x8901;
const SIOCSPGRP: u32 = 0x8902;
/// `personality(0xffffffff)` only queries the current persona.
const PERSONALITY_QUERY: u32 = 0xffff_ffff;

/// The system calls refused outright with `EPERM`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const DENIED: &[libc::c_long] = &[
    // Starting other programs and processes.
    libc::SYS_execve,
    libc::SYS_execveat,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_fork,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_vfork,
    // Other processes.
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_process_madvise,
    libc::SYS_process_mrelease,
    libc::SYS_kcmp,
    libc::SYS_pidfd_getfd,
    // A /proc/<pid> directory is a pidfd as well.
    libc::SYS_pidfd_send_signal,
    libc::SYS_tkill,
    // Kernel attack surface.
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_lookup_dcookie,
    libc::SYS_fanotify_init,
    libc::SYS_open_by_handle_at,
    libc::SYS_name_to_handle_at,
    libc::SYS_memfd_secret,
    libc::SYS_seccomp,
    // Other programs' IPC objects.
    libc::SYS_shmget,
    libc::SYS_shmat,
    libc::SYS_shmctl,
    libc::SYS_msgget,
    libc::SYS_msgctl,
    libc::SYS_semget,
    libc::SYS_semctl,
    libc::SYS_mq_open,
    libc::SYS_mq_unlink,
    // Kernel code.
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    // Namespaces and mounts.
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_chroot,
    libc::SYS_open_tree,
    libc::SYS_move_mount,
    libc::SYS_fsopen,
    libc::SYS_fsconfig,
    libc::SYS_fsmount,
    libc::SYS_fspick,
    libc::SYS_mount_setattr,
    // File attributes by path, which Landlock doesn't restrict.
    libc::SYS_truncate,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chmod,
    libc::SYS_fchmodat,
    unified::SYS_FCHMODAT2,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_chown,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_lchown,
    libc::SYS_fchownat,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    unified::SYS_SETXATTRAT,
    unified::SYS_REMOVEXATTRAT,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_utime,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_utimes,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_futimesat,
    // Servers.
    libc::SYS_listen,
    libc::SYS_accept,
    libc::SYS_accept4,
    // System administration.
    libc::SYS_reboot,
    libc::SYS_swapon,
    libc::SYS_swapoff,
    libc::SYS_acct,
    libc::SYS_quotactl,
    libc::SYS_quotactl_fd,
    libc::SYS_syslog,
    libc::SYS_settimeofday,
    libc::SYS_clock_settime,
    libc::SYS_clock_adjtime,
    libc::SYS_adjtimex,
    libc::SYS_vhangup,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_iopl,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_ioperm,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_modify_ldt,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_uselib,
    #[cfg(target_arch = "x86_64")]
    libc::SYS__sysctl,
];

/// Which sockets `socket()` may create (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sockets {
    /// None at all: for work that never uses the network.
    None,
    /// IP (`AF_INET`, `AF_INET6`) and route netlink.
    Ip,
    /// IP, route netlink and Unix (`AF_UNIX`).
    IpAndUnix,
}

/// What the filter allows besides its fixed rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeccompPolicy {
    /// The process's id: signals and resource limits only for it.
    pid: u32,
    sockets: Sockets,
    /// `accept` and `accept4` are allowed (`listen` never is).
    accepts: bool,
}

impl SeccompPolicy {
    /// For the calling process: signals only to itself, no sockets.
    pub fn for_this_process() -> Self {
        // SAFETY: getpid can't fail.
        let pid = unsafe { libc::getpid() };
        Self { pid: pid.unsigned_abs(), sockets: Sockets::None, accepts: false }
    }

    /// Which sockets may be created.
    pub fn sockets(self, sockets: Sockets) -> Self {
        Self { sockets, ..self }
    }

    /// Connections may be accepted on a socket that already listens (it
    /// was bound and set listening before the filter): for a thread that
    /// serves only that socket. Binding and listening stay refused.
    pub fn accepting(self) -> Self {
        Self { accepts: true, ..self }
    }
}

/// The outcome of [`restrict_syscalls`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeccompStatus {
    /// The filter is installed for the calling thread (and what it starts).
    Enforced,
    /// This architecture has no filter here (only x86_64 and aarch64).
    UnsupportedArchitecture,
    /// The kernel can't install filters (no seccomp, or blocked).
    Unavailable,
}

/// Installs the filter for `policy` for the calling thread and the threads
/// it starts afterwards. Sets `PR_SET_NO_NEW_PRIVS` first.
pub fn restrict_syscalls(policy: &SeccompPolicy) -> Result<SeccompStatus, HardeningError> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        set_no_new_privs()?;
        let error = match install(&filter(policy)) {
            Ok(()) => return Ok(SeccompStatus::Enforced),
            Err(error) => error,
        };
        match error.raw_os_error() {
            // A policy forbids filters, or no seccomp in the kernel.
            Some(libc::ENOSYS | libc::EPERM) => Ok(SeccompStatus::Unavailable),
            // Either the kernel has no filter mode, or the program is
            // malformed: a trivial program tells which. Installing it
            // changes nothing (it allows everything).
            Some(libc::EINVAL) => match install(&[statement(BPF_RET_K, libc::SECCOMP_RET_ALLOW)]) {
                Ok(()) => Err(HardeningError { step: "install the seccomp filter (rejected as malformed)", error }),
                Err(_) => Ok(SeccompStatus::Unavailable),
            },
            _ => Err(HardeningError { step: "install the seccomp filter", error }),
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = policy;
        Ok(SeccompStatus::UnsupportedArchitecture)
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn install(program: &[libc::sock_filter]) -> io::Result<()> {
    let fprog = libc::sock_fprog {
        len: u16::try_from(program.len()).expect("the filter is short"),
        // The kernel only reads the program.
        filter: program.as_ptr().cast_mut(),
    };
    // SAFETY: `fprog` points to `program`, which lives until the call
    // returns; the kernel copies the filter.
    let result =
        unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &fprog as *const libc::sock_fprog) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

const BPF_LD_W_ABS: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
const BPF_JEQ_K: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
const BPF_JSET_K: u32 = libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K;
#[cfg(target_arch = "x86_64")]
const BPF_JGE_K: u32 = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
const BPF_RET_K: u32 = libc::BPF_RET | libc::BPF_K;

// Offsets in `struct seccomp_data`: nr, arch, instruction pointer, then
// six 64-bit arguments.
const NR: u32 = 0;
const ARCH: u32 = 4;
const ARGS: u32 = 16;

fn statement(code: u32, k: u32) -> libc::sock_filter {
    libc::sock_filter { code: code as u16, jt: 0, jf: 0, k }
}

fn jump(code: u32, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter { code: code as u16, jt, jf, k }
}

fn refuse(errno: i32) -> libc::sock_filter {
    statement(BPF_RET_K, libc::SECCOMP_RET_ERRNO | errno as u32)
}

/// Where a comparison in a rule continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    /// The next operation of the rule (after the last one: refuse).
    Next,
    Allow,
    Refuse,
}

/// One step of an argument rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// Loads the low or the high 32 bits of `args[index]`.
    Load { index: u32, high: bool },
    /// Compares the loaded word with `k`.
    Equal { k: u32, then: To, otherwise: To },
    /// Tests whether the loaded word has any bit of `k` set.
    AnyBit { k: u32, then: To, otherwise: To },
}

fn low(index: u32) -> Op {
    Op::Load { index, high: false }
}

/// How the filter treats one system call.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rule {
    /// Always fails with `errno`.
    Refuse { nr: libc::c_long, errno: i32 },
    /// Decided by `ops`; refused calls fail with `errno`.
    ByArgs { nr: libc::c_long, ops: Vec<Op>, errno: i32 },
}

impl Rule {
    fn nr(&self) -> libc::c_long {
        match self {
            Rule::Refuse { nr, .. } | Rule::ByArgs { nr, .. } => *nr,
        }
    }

    /// The rule's instructions, run with the system call number loaded;
    /// every path ends in a return.
    fn body(&self) -> Vec<libc::sock_filter> {
        match self {
            Rule::Refuse { errno, .. } => vec![refuse(*errno)],
            Rule::ByArgs { ops, errno, .. } => {
                // The operations, then the refusal, then the permission.
                let (refuse_at, allow_at) = (ops.len(), ops.len() + 1);
                let offset = |from: usize, to: To| {
                    let target = match to {
                        To::Next => from + 1,
                        To::Refuse => refuse_at,
                        To::Allow => allow_at,
                    };
                    u8::try_from(target - (from + 1)).expect("a rule is short")
                };
                let mut body: Vec<libc::sock_filter> = ops
                    .iter()
                    .enumerate()
                    .map(|(at, op)| match *op {
                        Op::Load { index, high } => {
                            statement(BPF_LD_W_ABS, ARGS + 8 * index + if high { 4 } else { 0 })
                        }
                        Op::Equal { k, then, otherwise } => jump(BPF_JEQ_K, k, offset(at, then), offset(at, otherwise)),
                        Op::AnyBit { k, then, otherwise } => {
                            jump(BPF_JSET_K, k, offset(at, then), offset(at, otherwise))
                        }
                    })
                    .collect();
                body.push(refuse(*errno));
                body.push(statement(BPF_RET_K, libc::SECCOMP_RET_ALLOW));
                body
            }
        }
    }
}

/// Allows the call only if the low word of `args[0]` is one of `values`.
fn first_arg_in(nr: libc::c_long, values: &[u32]) -> Rule {
    let mut ops = vec![low(0)];
    ops.extend(values.iter().map(|&k| Op::Equal { k, then: To::Allow, otherwise: To::Next }));
    Rule::ByArgs { nr, ops, errno: libc::EPERM }
}

/// The rule for `socket()`: the families `sockets` allows.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn socket_rule(sockets: Sockets) -> Rule {
    let errno = libc::EAFNOSUPPORT;
    let unix = match sockets {
        Sockets::None => return Rule::Refuse { nr: libc::SYS_socket, errno },
        Sockets::Ip => false,
        Sockets::IpAndUnix => true,
    };
    let mut ops = vec![
        low(0),
        Op::Equal { k: libc::AF_INET as u32, then: To::Allow, otherwise: To::Next },
        Op::Equal { k: libc::AF_INET6 as u32, then: To::Allow, otherwise: To::Next },
    ];
    if unix {
        ops.push(Op::Equal { k: libc::AF_UNIX as u32, then: To::Allow, otherwise: To::Next });
    }
    ops.extend([
        Op::Equal { k: libc::AF_NETLINK as u32, then: To::Next, otherwise: To::Refuse },
        low(2),
        Op::Equal { k: libc::NETLINK_ROUTE as u32, then: To::Allow, otherwise: To::Refuse },
    ]);
    Rule::ByArgs { nr: libc::SYS_socket, ops, errno }
}

/// Every rule of the filter for `policy`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn rules(policy: &SeccompPolicy) -> Vec<Rule> {
    let accepting = |nr: libc::c_long| policy.accepts && (nr == libc::SYS_accept || nr == libc::SYS_accept4);
    let mut rules: Vec<Rule> =
        DENIED.iter().filter(|&&nr| !accepting(nr)).map(|&nr| Rule::Refuse { nr, errno: libc::EPERM }).collect();
    rules.push(Rule::Refuse { nr: libc::SYS_clone3, errno: libc::ENOSYS });

    rules.push(socket_rule(policy.sockets));
    // A datagram socket of a pair can still `sendto` any pathname (or, before
    // Landlock ABI 6, abstract) datagram socket; stream and seqpacket ones
    // stay connected to their peer.
    let mut pair_types = Vec::new();
    for kind in [libc::SOCK_STREAM, libc::SOCK_SEQPACKET] {
        for flags in [0, libc::SOCK_CLOEXEC, libc::SOCK_NONBLOCK, libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK] {
            pair_types.push((kind | flags) as u32);
        }
    }
    let mut socketpair = vec![low(1)];
    socketpair.extend(pair_types.iter().map(|&k| Op::Equal { k, then: To::Allow, otherwise: To::Next }));
    rules.push(Rule::ByArgs { nr: libc::SYS_socketpair, ops: socketpair, errno: libc::EPERM });

    rules.push(Rule::ByArgs {
        nr: libc::SYS_clone,
        ops: vec![low(0), Op::AnyBit { k: libc::CLONE_THREAD as u32, then: To::Allow, otherwise: To::Refuse }],
        errno: libc::EPERM,
    });
    for nr in
        [libc::SYS_kill, libc::SYS_tgkill, libc::SYS_rt_sigqueueinfo, libc::SYS_rt_tgsigqueueinfo, libc::SYS_pidfd_open]
    {
        rules.push(first_arg_in(nr, &[policy.pid]));
    }
    // glibc's getrlimit/setrlimit pass 0 for "this process".
    rules.push(first_arg_in(libc::SYS_prlimit64, &[0, policy.pid]));
    rules.push(first_arg_in(libc::SYS_personality, &[PERSONALITY_QUERY]));
    // A descriptor's owner receives SIGIO (or any signal, `F_SETSIG`) on
    // I/O: any process of the user, past the signal rules above.
    rules.push(Rule::ByArgs {
        nr: libc::SYS_fcntl,
        ops: vec![
            low(1),
            Op::Equal { k: libc::F_SETOWN as u32, then: To::Refuse, otherwise: To::Next },
            Op::Equal { k: F_SETOWN_EX, then: To::Refuse, otherwise: To::Allow },
        ],
        errno: libc::EPERM,
    });
    rules.push(Rule::ByArgs {
        nr: libc::SYS_ioctl,
        ops: vec![
            low(1),
            Op::Equal { k: TIOCSTI, then: To::Refuse, otherwise: To::Next },
            Op::Equal { k: TIOCLINUX, then: To::Refuse, otherwise: To::Next },
            Op::Equal { k: FIOSETOWN, then: To::Refuse, otherwise: To::Next },
            Op::Equal { k: SIOCSPGRP, then: To::Refuse, otherwise: To::Allow },
        ],
        errno: libc::EPERM,
    });
    // `futimens` is `utimensat` with a NULL path; a path in any half of
    // the pointer is refused.
    rules.push(Rule::ByArgs {
        nr: libc::SYS_utimensat,
        ops: vec![
            low(1),
            Op::Equal { k: 0, then: To::Next, otherwise: To::Refuse },
            Op::Load { index: 1, high: true },
            Op::Equal { k: 0, then: To::Allow, otherwise: To::Refuse },
        ],
        errno: libc::EPERM,
    });
    rules
}

/// The BPF program: check the architecture, then each rule in turn: a rule
/// whose system call number doesn't match is skipped, a matching one
/// decides. Everything else is allowed.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn filter(policy: &SeccompPolicy) -> Vec<libc::sock_filter> {
    let mut program = vec![
        statement(BPF_LD_W_ABS, ARCH),
        // Native architecture: skip the refusal.
        jump(BPF_JEQ_K, AUDIT_ARCH, 1, 0),
        refuse(libc::EPERM),
        statement(BPF_LD_W_ABS, NR),
    ];
    #[cfg(target_arch = "x86_64")]
    program.extend([jump(BPF_JGE_K, X32_SYSCALL_BIT, 0, 1), refuse(libc::EPERM)]);
    for rule in rules(policy) {
        let body = rule.body();
        let skip = u8::try_from(body.len()).expect("a rule is short");
        // Equal: run the rule; otherwise skip it (the number stays loaded).
        program.push(jump(BPF_JEQ_K, rule.nr() as u32, 0, skip));
        program.extend(body);
    }
    program.push(statement(BPF_RET_K, libc::SECCOMP_RET_ALLOW));
    program
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use std::os::fd::AsRawFd;
    use std::thread;

    use super::*;

    const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
    const EPERM: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    const EAFNOSUPPORT: u32 = libc::SECCOMP_RET_ERRNO | libc::EAFNOSUPPORT as u32;

    const ALL_SOCKETS: [Sockets; 3] = [Sockets::None, Sockets::Ip, Sockets::IpAndUnix];

    fn policy(sockets: Sockets) -> SeccompPolicy {
        SeccompPolicy { pid: 4242, sockets, accepts: false }
    }

    /// Runs `program` like the kernel would on a call `nr` with `args`
    /// (`struct seccomp_data`, little endian) and returns its verdict.
    /// Panics on anything malformed: an unknown instruction, a jump out of
    /// the program, a backwards jump, falling off the end.
    fn run_with_arch(program: &[libc::sock_filter], arch: u32, nr: libc::c_long, args: [u64; 6]) -> u32 {
        let mut data = Vec::with_capacity(64);
        data.extend_from_slice(&(nr as i32).to_le_bytes());
        data.extend_from_slice(&arch.to_le_bytes());
        data.extend_from_slice(&0u64.to_le_bytes());
        for arg in args {
            data.extend_from_slice(&arg.to_le_bytes());
        }
        let word = |offset: u32| {
            let offset = offset as usize;
            u32::from_le_bytes(data[offset..offset + 4].try_into().expect("an aligned word inside seccomp_data"))
        };
        let (mut a, mut pc) = (0u32, 0usize);
        loop {
            let instruction = program.get(pc).expect("the program ends in a return");
            let (code, k) = (u32::from(instruction.code), instruction.k);
            let taken = match code {
                BPF_LD_W_ABS => {
                    a = word(k);
                    pc += 1;
                    continue;
                }
                BPF_RET_K => return k,
                BPF_JEQ_K => a == k,
                BPF_JSET_K => a & k != 0,
                #[cfg(target_arch = "x86_64")]
                BPF_JGE_K => a >= k,
                other => panic!("unexpected instruction {other:#x}"),
            };
            pc += 1 + usize::from(if taken { instruction.jt } else { instruction.jf });
        }
    }

    fn run(program: &[libc::sock_filter], nr: libc::c_long, args: [u64; 6]) -> u32 {
        run_with_arch(program, AUDIT_ARCH, nr, args)
    }

    fn args(first: &[u64]) -> [u64; 6] {
        let mut all = [0; 6];
        all[..first.len()].copy_from_slice(first);
        all
    }

    /// Whether a filter installed by a test may be checked: skips with a
    /// note where the kernel can't (unless the sandbox is required).
    fn enforced(status: SeccompStatus) -> bool {
        if status == SeccompStatus::Enforced {
            return true;
        }
        assert!(!crate::tests_require_sandbox(), "seccomp is required but {status:?}");
        eprintln!("seccomp not tested: {status:?}");
        false
    }

    /// The `errno` of the last failed call.
    fn errno() -> Option<i32> {
        io::Error::last_os_error().raw_os_error()
    }

    /// A system call's result, with its `errno` only if it failed: after a
    /// call that succeeds, `errno` still holds whatever an earlier call left
    /// there.
    fn outcome(result: libc::c_long) -> (libc::c_long, Option<i32>) {
        (result, if result < 0 { errno() } else { None })
    }

    #[test]
    fn the_program_is_well_formed() {
        for sockets in ALL_SOCKETS {
            let program = filter(&policy(sockets));
            assert!(program.len() < 4096);
            assert_eq!(program.last().unwrap().k, ALLOW);
            // Every jump lands inside the program.
            for (at, instruction) in program.iter().enumerate() {
                if u32::from(instruction.code) & 0x07 == libc::BPF_JMP {
                    let furthest = at + 1 + usize::from(instruction.jt.max(instruction.jf));
                    assert!(furthest < program.len(), "jump at {at} leaves the program");
                }
            }
        }
        let mut numbers: Vec<_> = rules(&policy(Sockets::IpAndUnix)).iter().map(Rule::nr).collect();
        let count = numbers.len();
        numbers.sort_unstable();
        numbers.dedup();
        assert_eq!(numbers.len(), count, "a system call has two rules");
    }

    #[test]
    fn the_new_system_calls_have_their_unified_numbers() {
        #[cfg(target_arch = "x86_64")]
        assert_eq!(unified::SYS_FCHMODAT2, libc::SYS_fchmodat2);
        // The unified numbering starts at 424 (pidfd_send_signal).
        assert_eq!(libc::SYS_pidfd_send_signal, 424);
        assert_eq!(libc::SYS_memfd_secret, 447);
    }

    #[test]
    fn foreign_and_denied_calls_are_refused_and_others_allowed() {
        let program = filter(&policy(Sockets::Ip));
        for &nr in DENIED {
            assert_eq!(run(&program, nr, args(&[])), EPERM, "system call {nr}");
        }
        for nr in [libc::SYS_read, libc::SYS_openat, libc::SYS_connect, libc::SYS_getpid] {
            assert_eq!(run(&program, nr, args(&[1, 2, 3])), ALLOW, "system call {nr}");
        }
        assert_eq!(run_with_arch(&program, 0x4000_0003, libc::SYS_read, args(&[])), EPERM, "i386");
        #[cfg(target_arch = "x86_64")]
        assert_eq!(run(&program, 0x4000_0000 | libc::SYS_read, args(&[])), EPERM, "x32");
        assert_eq!(run(&program, libc::SYS_clone3, args(&[])), libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32);
    }

    /// Only a serving thread accepts connections; none binds or listens.
    #[test]
    fn accepting_allows_accept_and_nothing_else() {
        let refusing = filter(&policy(Sockets::Ip));
        let accepting = filter(&policy(Sockets::Ip).accepting());
        for nr in [libc::SYS_accept, libc::SYS_accept4] {
            assert_eq!(run(&refusing, nr, args(&[3])), EPERM, "system call {nr}");
            assert_eq!(run(&accepting, nr, args(&[3])), ALLOW, "system call {nr}");
        }
        assert_eq!(run(&accepting, libc::SYS_listen, args(&[3, 16])), EPERM);
        for &nr in DENIED.iter().filter(|&&nr| nr != libc::SYS_accept && nr != libc::SYS_accept4) {
            assert_eq!(run(&accepting, nr, args(&[])), EPERM, "system call {nr}");
        }
    }

    #[test]
    fn sockets_are_limited_to_ip_route_netlink_and_unix_on_request() {
        let socket = |sockets, family: i32, protocol: i32| {
            run(&filter(&policy(sockets)), libc::SYS_socket, args(&[family as u64, 1, protocol as u64]))
        };
        for sockets in [Sockets::Ip, Sockets::IpAndUnix] {
            assert_eq!(socket(sockets, libc::AF_INET, 0), ALLOW);
            assert_eq!(socket(sockets, libc::AF_INET6, 0), ALLOW);
            assert_eq!(socket(sockets, libc::AF_NETLINK, libc::NETLINK_ROUTE), ALLOW);
            assert_eq!(socket(sockets, libc::AF_NETLINK, libc::NETLINK_KOBJECT_UEVENT), EAFNOSUPPORT);
            assert_eq!(socket(sockets, libc::AF_PACKET, 0), EAFNOSUPPORT);
            assert_eq!(socket(sockets, libc::AF_ALG, 0), EAFNOSUPPORT);
            assert_eq!(socket(sockets, libc::AF_VSOCK, 0), EAFNOSUPPORT);
        }
        assert_eq!(socket(Sockets::Ip, libc::AF_UNIX, 0), EAFNOSUPPORT);
        assert_eq!(socket(Sockets::IpAndUnix, libc::AF_UNIX, 0), ALLOW);
        // The kernel reads the family as an int: high bits don't matter.
        let program = filter(&policy(Sockets::Ip));
        let unix_with_high_bits = (1u64 << 32) | libc::AF_UNIX as u64;
        assert_eq!(run(&program, libc::SYS_socket, args(&[unix_with_high_bits])), EAFNOSUPPORT);
        let inet_with_high_bits = (7u64 << 32) | libc::AF_INET as u64;
        assert_eq!(run(&program, libc::SYS_socket, args(&[inet_with_high_bits])), ALLOW);
    }

    #[test]
    fn offline_no_socket_can_be_created() {
        let program = filter(&policy(Sockets::None));
        for family in [libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK, libc::AF_UNIX, libc::AF_PACKET] {
            assert_eq!(
                run(&program, libc::SYS_socket, args(&[family as u64, 1, libc::NETLINK_ROUTE as u64])),
                EAFNOSUPPORT,
                "family {family}"
            );
        }
        let pair = run(&program, libc::SYS_socketpair, args(&[libc::AF_UNIX as u64, libc::SOCK_STREAM as u64]));
        assert_eq!(pair, ALLOW, "a connected pair reaches nobody else");
    }

    #[test]
    fn socket_pairs_are_connected_streams_only() {
        let program = filter(&policy(Sockets::Ip));
        let pair = |kind: i32| run(&program, libc::SYS_socketpair, args(&[libc::AF_UNIX as u64, kind as u64, 0]));
        assert_eq!(pair(libc::SOCK_STREAM), ALLOW);
        assert_eq!(pair(libc::SOCK_STREAM | libc::SOCK_CLOEXEC), ALLOW);
        assert_eq!(pair(libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK), ALLOW);
        assert_eq!(pair(libc::SOCK_DGRAM), EPERM);
        assert_eq!(pair(libc::SOCK_DGRAM | libc::SOCK_CLOEXEC), EPERM);
        assert_eq!(pair(libc::SOCK_RAW), EPERM);
        // The kernel reads the type as an int: high bits don't matter.
        let stream_with_high_bits = (1u64 << 32) | libc::SOCK_STREAM as u64;
        assert_eq!(run(&program, libc::SYS_socketpair, args(&[1, stream_with_high_bits])), ALLOW);
        let dgram_with_high_bits = (1u64 << 32) | libc::SOCK_DGRAM as u64;
        assert_eq!(run(&program, libc::SYS_socketpair, args(&[1, dgram_with_high_bits])), EPERM);
    }

    #[test]
    fn clone_only_starts_threads() {
        let program = filter(&policy(Sockets::Ip));
        let clone = |flags: i32| run(&program, libc::SYS_clone, args(&[flags as u64]));
        let thread = libc::CLONE_VM
            | libc::CLONE_FS
            | libc::CLONE_FILES
            | libc::CLONE_SIGHAND
            | libc::CLONE_THREAD
            | libc::CLONE_SYSVSEM
            | libc::CLONE_SETTLS
            | libc::CLONE_PARENT_SETTID
            | libc::CLONE_CHILD_CLEARTID;
        assert_eq!(clone(thread), ALLOW);
        assert_eq!(clone(libc::SIGCHLD), EPERM, "fork");
        assert_eq!(clone(libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD), EPERM, "posix_spawn");
        assert_eq!(clone(libc::CLONE_NEWUSER | libc::CLONE_NEWNET), EPERM);
        // CLONE_THREAD only in the high word is no thread.
        let high_only = (libc::CLONE_THREAD as u64) << 32;
        assert_eq!(run(&program, libc::SYS_clone, args(&[high_only])), EPERM);
    }

    #[test]
    fn signals_and_limits_only_reach_the_process_itself() {
        let program = filter(&policy(Sockets::Ip));
        let own = 4242u64;
        for nr in [
            libc::SYS_kill,
            libc::SYS_tgkill,
            libc::SYS_rt_sigqueueinfo,
            libc::SYS_rt_tgsigqueueinfo,
            libc::SYS_pidfd_open,
        ] {
            assert_eq!(run(&program, nr, args(&[own, 9])), ALLOW, "system call {nr}");
            assert_eq!(run(&program, nr, args(&[own + 1, 9])), EPERM, "system call {nr}");
            assert_eq!(run(&program, nr, args(&[0, 9])), EPERM, "process group, system call {nr}");
            assert_eq!(run(&program, nr, args(&[u64::MAX, 9])), EPERM, "-1, system call {nr}");
            // The kernel reads a pid_t: only the low word counts.
            assert_eq!(run(&program, nr, args(&[(1 << 32) | own, 9])), ALLOW, "system call {nr}");
        }
        assert_eq!(run(&program, libc::SYS_prlimit64, args(&[0])), ALLOW);
        assert_eq!(run(&program, libc::SYS_prlimit64, args(&[own])), ALLOW);
        assert_eq!(run(&program, libc::SYS_prlimit64, args(&[1])), EPERM);
        assert_eq!(
            run(&filter(&SeccompPolicy { pid: 7, sockets: Sockets::Ip, accepts: false }), libc::SYS_kill, args(&[7])),
            ALLOW
        );
    }

    #[test]
    fn personality_can_only_be_queried() {
        let program = filter(&policy(Sockets::Ip));
        assert_eq!(run(&program, libc::SYS_personality, args(&[0xffff_ffff])), ALLOW);
        assert_eq!(run(&program, libc::SYS_personality, args(&[0])), EPERM);
        assert_eq!(run(&program, libc::SYS_personality, args(&[0x0040000])), EPERM, "ADDR_NO_RANDOMIZE");
    }

    #[test]
    fn terminal_input_injection_is_refused() {
        let program = filter(&policy(Sockets::Ip));
        let ioctl = |request: u64| run(&program, libc::SYS_ioctl, args(&[3, request]));
        assert_eq!(ioctl(u64::from(TIOCSTI)), EPERM);
        assert_eq!(ioctl(u64::from(TIOCLINUX)), EPERM);
        // The kernel reads the request as an unsigned int.
        assert_eq!(ioctl((1 << 32) | u64::from(TIOCSTI)), EPERM);
        assert_eq!(ioctl(u64::from(TIOCSTI) << 32), ALLOW);
        assert_eq!(ioctl(libc::FIONREAD), ALLOW);
        assert_eq!(ioctl(libc::FIOCLEX), ALLOW);
    }

    #[test]
    fn descriptors_cant_be_made_to_signal_other_processes() {
        let program = filter(&policy(Sockets::Ip));
        let fcntl = |command: i32| run(&program, libc::SYS_fcntl, args(&[3, command as u64, 4243]));
        assert_eq!(fcntl(libc::F_SETOWN), EPERM);
        assert_eq!(fcntl(F_SETOWN_EX as i32), EPERM);
        assert_eq!(fcntl(libc::F_GETFL), ALLOW);
        assert_eq!(fcntl(libc::F_SETFD), ALLOW);
        assert_eq!(fcntl(libc::F_GETOWN), ALLOW);
        let ioctl = |request: u32| run(&program, libc::SYS_ioctl, args(&[3, u64::from(request)]));
        assert_eq!(ioctl(FIOSETOWN), EPERM);
        assert_eq!(ioctl(SIOCSPGRP), EPERM);
    }

    #[test]
    fn timestamps_can_only_be_set_through_a_descriptor() {
        let program = filter(&policy(Sockets::Ip));
        assert_eq!(run(&program, libc::SYS_utimensat, args(&[3, 0, 0x1000, 0])), ALLOW, "futimens");
        assert_eq!(run(&program, libc::SYS_utimensat, args(&[3, 0x5555_0000_1000, 0, 0])), EPERM);
        assert_eq!(run(&program, libc::SYS_utimensat, args(&[3, 0x1000, 0, 0])), EPERM, "low word");
        assert_eq!(run(&program, libc::SYS_utimensat, args(&[3, 0x7fff_0000_0000, 0, 0])), EPERM, "high word");
    }

    /// Reads one byte of our own memory with `process_vm_readv`.
    fn process_vm_readv_result() -> (libc::c_long, Option<i32>) {
        let source = [42u8];
        let mut target = [0u8];
        let local = libc::iovec { iov_base: target.as_mut_ptr().cast(), iov_len: 1 };
        let remote = libc::iovec { iov_base: source.as_ptr() as *mut libc::c_void, iov_len: 1 };
        // SAFETY: both iovecs describe valid one-byte buffers of this
        // process.
        let result = unsafe {
            // Every argument at the width the kernel reads (unsigned long
            // for counts and flags): variadic integers aren't widened.
            let one: libc::c_ulong = 1;
            let flags: libc::c_ulong = 0;
            libc::syscall(libc::SYS_process_vm_readv, libc::getpid(), &local, one, &remote, one, flags)
        };
        outcome(result)
    }

    #[test]
    fn denied_calls_fail_and_others_work() {
        assert_eq!(process_vm_readv_result(), (1, None), "allowed before the filter");
        let (status, denied, getpid_works) = thread::spawn(|| {
            let status = restrict_syscalls(&SeccompPolicy::for_this_process()).unwrap();
            // SAFETY: getpid can't fail.
            let getpid_works = unsafe { libc::syscall(libc::SYS_getpid) } > 0;
            (status, process_vm_readv_result(), getpid_works)
        })
        .join()
        .unwrap();
        if enforced(status) {
            assert_eq!(denied, (-1, Some(libc::EPERM)));
        }
        assert!(getpid_works);
        // Only that thread was filtered.
        assert_eq!(process_vm_readv_result(), (1, None));
    }

    /// Creates a socket; the result and errno.
    fn socket(family: i32) -> (bool, Option<i32>) {
        // SAFETY: plain socket creation; the descriptor is closed again.
        let fd = unsafe { libc::socket(family, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        let (_, error) = outcome(fd.into());
        if fd >= 0 {
            // SAFETY: our own fresh descriptor.
            unsafe { libc::close(fd) };
        }
        (fd >= 0, error)
    }

    #[test]
    fn a_filtered_thread_creates_the_allowed_sockets_only() {
        for sockets in ALL_SOCKETS {
            let (status, inet, unix) = thread::spawn(move || {
                let policy = SeccompPolicy::for_this_process().sockets(sockets);
                let status = restrict_syscalls(&policy).unwrap();
                (status, socket(libc::AF_INET), socket(libc::AF_UNIX))
            })
            .join()
            .unwrap();
            if enforced(status) {
                let refused = (false, Some(libc::EAFNOSUPPORT));
                match sockets {
                    Sockets::None => assert_eq!((inet, unix), (refused, refused)),
                    Sockets::Ip => assert_eq!((inet.0, unix), (true, refused)),
                    Sockets::IpAndUnix => assert!(inet.0 && unix.0),
                }
            }
        }
        assert!(socket(libc::AF_UNIX).0, "only the filtered threads are restricted");
    }

    /// A serving thread accepts on the socket it was given; one that isn't
    /// serving can't.
    #[test]
    fn a_serving_thread_accepts_connections() {
        let accepted = |policy: SeccompPolicy| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let status = restrict_syscalls(&policy).unwrap();
                (status, listener.accept().map(|_| ()).map_err(|e| e.raw_os_error()))
            });
            let client = std::net::TcpStream::connect(address);
            let (status, accepted) = server.join().unwrap();
            drop(client);
            (status, accepted)
        };
        let (status, serving) = accepted(SeccompPolicy::for_this_process().sockets(Sockets::Ip).accepting());
        let (_, refused) = accepted(SeccompPolicy::for_this_process().sockets(Sockets::Ip));
        if enforced(status) {
            assert_eq!(serving, Ok(()));
            assert_eq!(refused, Err(Some(libc::EPERM)));
        }
    }

    #[test]
    fn a_filtered_thread_starts_threads_but_no_processes() {
        let (status, thread_ran, forked, spawned) = thread::spawn(|| {
            let status = restrict_syscalls(&SeccompPolicy::for_this_process()).unwrap();
            let thread_ran = thread::spawn(|| 7).join().ok() == Some(7);
            // SAFETY: a child (only if the filter isn't there) leaves at
            // once with _exit and is reaped below.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                // SAFETY: ends the child without running anything else.
                unsafe { libc::_exit(0) };
            }
            let forked = (pid >= 0, errno());
            if pid > 0 {
                // SAFETY: reaps our own child.
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
            }
            (status, thread_ran, forked, std::process::Command::new("/bin/true").status())
        })
        .join()
        .unwrap();
        assert!(thread_ran);
        if enforced(status) {
            assert_eq!(forked, (false, Some(libc::EPERM)));
            // The child process can't even be created; Rust reports the
            // spawn error.
            assert_eq!(spawned.unwrap_err().raw_os_error(), Some(libc::EPERM));
        }
    }

    #[test]
    fn a_filtered_thread_signals_only_its_own_process() {
        // SAFETY: getppid can't fail.
        let parent = unsafe { libc::getppid() };
        let result = thread::spawn(move || {
            let status = restrict_syscalls(&SeccompPolicy::for_this_process()).unwrap();
            // Signal 0 only checks whether the signal could be sent.
            // SAFETY: as above, nothing is delivered.
            let own = unsafe { libc::kill(libc::getpid(), 0) };
            // SAFETY: as above.
            let other = outcome(unsafe { libc::kill(parent, 0) }.into());
            let mut pipe = [0; 2];
            // SAFETY: a valid array for two descriptors.
            assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
            // SAFETY: our own fresh pipe; nothing is ever written to it.
            let owned = outcome(unsafe { libc::fcntl(pipe[0], libc::F_SETOWN, parent) }.into());
            for fd in pipe {
                // SAFETY: our own descriptors, closed once.
                unsafe { libc::close(fd) };
            }
            (status, own, other, owned)
        })
        .join()
        .unwrap();
        let (status, own, other, owned) = result;
        assert_eq!(own, 0);
        if enforced(status) {
            assert_eq!(other, (-1, Some(libc::EPERM)));
            assert_eq!(owned, (-1, Some(libc::EPERM)), "F_SETOWN to another process");
        }
    }

    #[test]
    fn a_filtered_thread_changes_files_only_through_descriptors() {
        let path = std::env::temp_dir().join(format!("kontofux-seccomp-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let (status, truncated, chmodded, file_truncated, file_chmodded, tty_injected) = {
            let path = path.clone();
            thread::spawn(move || {
                use std::os::unix::fs::PermissionsExt;
                let status = restrict_syscalls(&SeccompPolicy::for_this_process()).unwrap();
                let error = |result: io::Result<()>| result.err().and_then(|e| e.raw_os_error());
                let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
                // SAFETY: a valid path.
                let truncated = outcome(unsafe { libc::truncate(c_path.as_ptr(), 0) }.into());
                let chmodded = error(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)));
                let file_truncated = file.set_len(1).is_ok();
                let file_chmodded = file.set_permissions(std::fs::Permissions::from_mode(0o600)).is_ok();
                let byte = 0u8;
                // SAFETY: TIOCSTI reads one byte; on a non-terminal it fails.
                let injected = outcome(unsafe { libc::ioctl(file.as_raw_fd(), libc::TIOCSTI, &byte) }.into());
                (status, truncated, chmodded, file_truncated, file_chmodded, injected)
            })
            .join()
            .unwrap()
        };
        let _ = std::fs::remove_file(&path);
        assert!(file_truncated && file_chmodded, "descriptor-based changes work");
        if enforced(status) {
            assert_eq!(truncated, (-1, Some(libc::EPERM)));
            assert_eq!(chmodded, Some(libc::EPERM));
            assert_eq!(tty_injected, (-1, Some(libc::EPERM)), "not ENOTTY: refused before the kernel looks");
        }
    }
}
