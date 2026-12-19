/* proxy.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The window's checking proxy: WebKit's network session sends every
//! request through it (a custom proxy, no exceptions), and the window's
//! Landlock domain lets WebKit's processes connect nowhere else.
//!
//! It runs in threads of its own, in a Landlock domain and seccomp filter
//! of its own (`kontofux_sandbox::policy::login_proxy_restrictions`). It
//! allows only `CONNECT <declared host>:443` (a TLS tunnel; plain HTTP,
//! other methods, ports and hosts are refused), resolves the name itself
//! and connects only if every address it got is a public one
//! (`kontofux_sandbox::address::is_public_address`). In dev mode it sends
//! every declared host to one loopback address instead (the demo page or
//! the test server) and resolves nothing. It never sees inside the tunnel.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use kontofux_sandbox::address::is_public_address;

/// Longest request head the proxy reads.
pub const MAX_HEAD_LEN: usize = 8 << 10;
/// Most tunnels open at once (a page opens a few per host).
pub const MAX_TUNNELS: usize = 64;
/// How long a client may take to send its request head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a connection to a host may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a tunnel may stay silent in one direction.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Where the declared hosts are reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// At their own public addresses, resolved by the proxy.
    Public,
    /// All at this loopback address (dev mode).
    Loopback(SocketAddr),
}

/// What the proxy allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// The hosts a tunnel may go to (the request's hosts and login hosts).
    pub declared: Vec<String>,
    pub route: Route,
}

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not a request head the proxy reads.
    Malformed,
    /// Not `CONNECT` (plain HTTP through the proxy, say).
    NotConnect,
    /// A host that isn't declared (or an IP literal).
    Undeclared,
    /// A port other than 443.
    Port,
    /// The name resolved to no address, or to one that isn't public.
    Address,
    /// Too many tunnels are open.
    Busy,
}

/// Where a tunnel goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// This declared host, at the public addresses it resolves to.
    Resolve(String),
    /// This loopback address (dev mode).
    Fixed(SocketAddr),
}

/// The host and port of a request head `head` (its first line), if it is
/// `CONNECT <host>:<port> HTTP/1.x` with a host name (no IP literal).
pub fn parse_connect(head: &str) -> Result<(String, u16), Refusal> {
    let line = head.split("\r\n").next().ok_or(Refusal::Malformed)?;
    let mut parts = line.split(' ');
    let (method, authority, version) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(method), Some(authority), Some(version), None) => (method, authority, version),
        _ => return Err(Refusal::Malformed),
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(Refusal::Malformed);
    }
    if method != "CONNECT" {
        return Err(Refusal::NotConnect);
    }
    let (host, port) = authority.rsplit_once(':').ok_or(Refusal::Malformed)?;
    let port: u16 = port.parse().map_err(|_| Refusal::Malformed)?;
    if host.is_empty() || host.starts_with('[') {
        return Err(Refusal::Undeclared);
    }
    Ok((host.to_owned(), port))
}

/// Where the tunnel to `host:port` goes under `rules`: only to a declared
/// host, exactly as declared, on port 443.
pub fn target(rules: &Rules, host: &str, port: u16) -> Result<Target, Refusal> {
    if !rules.declared.iter().any(|declared| declared == host) {
        return Err(Refusal::Undeclared);
    }
    if port != 443 {
        return Err(Refusal::Port);
    }
    Ok(match rules.route {
        Route::Public => Target::Resolve(host.to_owned()),
        Route::Loopback(address) => Target::Fixed(address),
    })
}

/// The addresses a resolved name may be connected to: all of them, if
/// every one is public; none (refused) if even one isn't, or if there are
/// none. A name that also resolves to a local address is someone's attempt
/// to reach this machine or its network.
pub fn public_addresses(resolved: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, Refusal> {
    if resolved.is_empty() || !resolved.iter().all(|address| is_public_address(address.ip())) {
        return Err(Refusal::Address);
    }
    Ok(resolved)
}

/// Reads a request head (up to the blank line) and whatever followed it in
/// the same reads, which belongs to the tunnel.
fn read_head(stream: &mut impl Read) -> Result<(String, Vec<u8>), Refusal> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).map_err(|_| Refusal::Malformed)?;
        if read == 0 {
            return Err(Refusal::Malformed);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            if end + 4 > MAX_HEAD_LEN {
                return Err(Refusal::Malformed);
            }
            let rest = buffer.split_off(end + 4);
            let head = String::from_utf8(buffer).map_err(|_| Refusal::Malformed)?;
            return Ok((head, rest));
        }
        if buffer.len() > MAX_HEAD_LEN {
            return Err(Refusal::Malformed);
        }
    }
}

/// How the proxy resolves a name (glibc's resolver in the window; a fake
/// in tests).
pub type Resolver = fn(&str) -> io::Result<Vec<SocketAddr>>;

/// glibc's resolver, for `host` on port 443.
pub fn resolve(host: &str) -> io::Result<Vec<SocketAddr>> {
    Ok((host, 443).to_socket_addrs()?.collect())
}

const REFUSED: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const BUSY: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const UNREACHABLE: &[u8] = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";

/// Serves `listener` until it fails: each connection in a thread of its
/// own (started by this thread, so in its Landlock domain and seccomp
/// filter), at most [`MAX_TUNNELS`] at once.
pub fn serve(listener: TcpListener, rules: Rules, resolver: Resolver) {
    let rules = Arc::new(rules);
    let open = Arc::new(AtomicUsize::new(0));
    for mut client in crate::connections(&listener) {
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_TUNNELS {
            open.fetch_sub(1, Ordering::SeqCst);
            log::info!("sign-in proxy: refused a connection, {:?}", Refusal::Busy);
            let _ = client.write_all(BUSY);
            continue;
        }
        let (rules, closed) = (Arc::clone(&rules), Arc::clone(&open));
        let started = thread::Builder::new().name("sign-in-tunnel".into()).spawn(move || {
            tunnel(client, &rules, resolver);
            closed.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            open.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// One client connection: its request, checked, then the tunnel.
fn tunnel(mut client: TcpStream, rules: &Rules, resolver: Resolver) {
    let _ = client.set_read_timeout(Some(HEAD_TIMEOUT));
    let checked = read_head(&mut client).and_then(|(head, rest)| {
        let (host, port) = parse_connect(&head)?;
        let target = target(rules, &host, port).inspect_err(|refusal| {
            log::info!("sign-in proxy: refused {host}:{port} ({refusal:?})");
        })?;
        Ok((host, target, rest))
    });
    let (host, target, rest) = match checked {
        Ok(checked) => checked,
        Err(refusal) => {
            log::debug!("sign-in proxy: refused a request ({refusal:?})");
            let _ = client.write_all(REFUSED);
            return;
        }
    };
    let addresses = match &target {
        Target::Fixed(address) => Ok(vec![*address]),
        Target::Resolve(host) => resolver(host).map_err(|_| Refusal::Address).and_then(public_addresses),
    };
    let addresses = match addresses {
        Ok(addresses) => addresses,
        Err(refusal) => {
            log::info!("sign-in proxy: refused {host} ({refusal:?})");
            let _ = client.write_all(REFUSED);
            return;
        }
    };
    let Some(mut upstream) =
        addresses.iter().find_map(|address| TcpStream::connect_timeout(address, CONNECT_TIMEOUT).ok())
    else {
        log::info!("sign-in proxy: can't reach {host}");
        let _ = client.write_all(UNREACHABLE);
        return;
    };
    log::debug!("sign-in proxy: tunnel to {host}");
    if client.write_all(ESTABLISHED).is_err() || (!rest.is_empty() && upstream.write_all(&rest).is_err()) {
        return;
    }
    relay(client, upstream);
}

/// Copies both directions until either ends or stays silent too long.
fn relay(client: TcpStream, upstream: TcpStream) {
    for stream in [&client, &upstream] {
        let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
    }
    let (Ok(mut client_reader), Ok(mut upstream_writer)) = (client.try_clone(), upstream.try_clone()) else { return };
    let outgoing = thread::Builder::new().name("sign-in-tunnel-out".into()).spawn(move || {
        let _ = io::copy(&mut client_reader, &mut upstream_writer);
        let _ = upstream_writer.shutdown(Shutdown::Write);
    });
    let (mut upstream_reader, mut client_writer) = (upstream, client);
    let _ = io::copy(&mut upstream_reader, &mut client_writer);
    let _ = client_writer.shutdown(Shutdown::Both);
    let _ = upstream_reader.shutdown(Shutdown::Both);
    if let Ok(outgoing) = outgoing {
        let _ = outgoing.join();
    }
}

#[cfg(test)]
mod tests;
