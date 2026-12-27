/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener};
use std::time::Instant;

use super::*;

fn rules(route: Route) -> Rules {
    Rules { declared: vec!["api.bank.test".into(), "login.bank.test".into()], route }
}

#[test]
fn only_a_connect_with_a_host_name_is_read() {
    assert_eq!(
        parse_connect("CONNECT api.bank.test:443 HTTP/1.1\r\nHost: x\r\n\r\n"),
        Ok(("api.bank.test".into(), 443))
    );
    assert_eq!(parse_connect("CONNECT api.bank.test:443 HTTP/1.0\r\n\r\n"), Ok(("api.bank.test".into(), 443)));
    for (head, refusal) in [
        ("GET http://api.bank.test/ HTTP/1.1\r\n\r\n", Refusal::NotConnect),
        ("POST https://api.bank.test/ HTTP/1.1\r\n\r\n", Refusal::NotConnect),
        ("connect api.bank.test:443 HTTP/1.1\r\n\r\n", Refusal::NotConnect),
        ("CONNECT [::1]:443 HTTP/1.1\r\n\r\n", Refusal::Undeclared),
        ("CONNECT :443 HTTP/1.1\r\n\r\n", Refusal::Undeclared),
        ("CONNECT api.bank.test HTTP/1.1\r\n\r\n", Refusal::Malformed),
        ("CONNECT api.bank.test:99999 HTTP/1.1\r\n\r\n", Refusal::Malformed),
        ("CONNECT api.bank.test:443 HTTP/2\r\n\r\n", Refusal::Malformed),
        ("CONNECT  api.bank.test:443 HTTP/1.1\r\n\r\n", Refusal::Malformed),
        ("CONNECT api.bank.test:443 HTTP/1.1 extra\r\n\r\n", Refusal::Malformed),
        ("", Refusal::Malformed),
    ] {
        assert_eq!(parse_connect(head), Err(refusal), "{head:?}");
    }
}

#[test]
fn a_tunnel_goes_only_to_a_declared_host_on_port_443() {
    let public = rules(Route::Public);
    assert_eq!(target(&public, "api.bank.test", 443), Ok(Target::Resolve("api.bank.test".into())));
    assert_eq!(target(&public, "login.bank.test", 443), Ok(Target::Resolve("login.bank.test".into())));
    assert_eq!(target(&public, "api.bank.test", 80), Err(Refusal::Port));
    assert_eq!(target(&public, "api.bank.test", 8443), Err(Refusal::Port));
    for host in ["evil.test", "API.bank.test", "api.bank.test.", "bank.test", "127.0.0.1", "x.api.bank.test"] {
        assert_eq!(target(&public, host, 443), Err(Refusal::Undeclared), "{host}");
    }
    let loopback = SocketAddr::from(([127, 0, 0, 1], 4443));
    assert_eq!(target(&rules(Route::Loopback(loopback)), "api.bank.test", 443), Ok(Target::Fixed(loopback)));
    assert_eq!(target(&rules(Route::Loopback(loopback)), "evil.test", 443), Err(Refusal::Undeclared));
}

#[test]
fn a_name_must_resolve_to_public_addresses_only() {
    let at = |ip: IpAddr| SocketAddr::new(ip, 443);
    let public = at(IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14)));
    assert_eq!(public_addresses(vec![public]), Ok(vec![public]));
    assert_eq!(public_addresses(Vec::new()), Err(Refusal::Address));
    for private in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped()),
        IpAddr::V6("fe80::1".parse().unwrap()),
    ] {
        // Even beside a public one: the name is refused.
        assert_eq!(public_addresses(vec![public, at(private)]), Err(Refusal::Address), "{private}");
    }
}

/// A loopback server that answers every connection with what it got.
fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut reader = stream;
                let mut writer = reader.try_clone().unwrap();
                let _ = io::copy(&mut reader, &mut writer);
            });
        }
    });
    address
}

fn proxy(rules: Rules, resolver: Resolver) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || serve(listener, rules, resolver));
    address
}

/// Sends `head` (and `then`) to the proxy; its status line and, once
/// established, what came back through the tunnel.
fn ask(proxy: SocketAddr, head: &str, then: &[u8]) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(proxy).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut sent = head.as_bytes().to_vec();
    sent.extend_from_slice(then);
    stream.write_all(&sent).unwrap();
    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader.read_line(&mut status).unwrap();
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
        line.clear();
    }
    let mut echoed = vec![0u8; then.len()];
    if status.starts_with("HTTP/1.1 200") && !then.is_empty() {
        std::io::Read::read_exact(&mut reader, &mut echoed).unwrap();
    }
    (status.trim_end().to_owned(), echoed)
}

fn no_resolver(_: &str) -> io::Result<Vec<SocketAddr>> {
    panic!("nothing is resolved here")
}

#[test]
fn the_proxy_tunnels_a_declared_host_with_what_followed_the_head() {
    let proxy = proxy(rules(Route::Loopback(echo_server())), no_resolver);
    let (status, echoed) =
        ask(proxy, "CONNECT api.bank.test:443 HTTP/1.1\r\nHost: api.bank.test:443\r\n\r\n", b"hello tls");
    assert_eq!(status, "HTTP/1.1 200 Connection Established");
    assert_eq!(echoed, b"hello tls");
}

#[test]
fn the_proxy_refuses_other_hosts_ports_and_methods() {
    let proxy = proxy(rules(Route::Loopback(echo_server())), no_resolver);
    for head in [
        "CONNECT evil.test:443 HTTP/1.1\r\n\r\n",
        "CONNECT api.bank.test:80 HTTP/1.1\r\n\r\n",
        "CONNECT 127.0.0.1:443 HTTP/1.1\r\n\r\n",
        "GET http://api.bank.test/ HTTP/1.1\r\nHost: api.bank.test\r\n\r\n",
        "CONNECT api.bank.test:443 HTTP/1.1\r\nHost: evil.test\r\nX: ",
    ] {
        let mut stream = TcpStream::connect(proxy).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        if !head.ends_with("\r\n\r\n") {
            let _ = stream.shutdown(Shutdown::Write);
        }
        let mut answer = String::new();
        let _ = std::io::Read::read_to_string(&mut stream, &mut answer);
        assert!(answer.starts_with("HTTP/1.1 403"), "{head:?}: {answer:?}");
    }
}

#[test]
fn a_head_too_long_is_refused() {
    let proxy = proxy(rules(Route::Loopback(echo_server())), no_resolver);
    let head = format!("CONNECT api.bank.test:443 HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD_LEN));
    let mut stream = TcpStream::connect(proxy).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let _ = stream.write_all(head.as_bytes());
    let mut answer = Vec::new();
    // Refused and closed (with the rest unread, maybe a reset): no tunnel.
    let ended = std::io::Read::read_to_end(&mut stream, &mut answer)
        .map_or_else(|e| e.kind() == io::ErrorKind::ConnectionReset, |_| answer.starts_with(b"HTTP/1.1 403"));
    assert!(ended, "{:?}", String::from_utf8_lossy(&answer));
}

fn resolves_to_loopback(_: &str) -> io::Result<Vec<SocketAddr>> {
    Ok(vec![SocketAddr::from(([127, 0, 0, 1], 443))])
}

/// A declared name that resolves to this machine is never connected to.
#[test]
fn a_declared_host_at_a_local_address_is_refused() {
    let proxy = proxy(rules(Route::Public), resolves_to_loopback);
    let (status, _) = ask(proxy, "CONNECT api.bank.test:443 HTTP/1.1\r\n\r\n", b"");
    assert!(status.starts_with("HTTP/1.1 403"), "{status}");
}

/// A head that trickles in is cut off after [`HEAD_TIMEOUT`] in all, not
/// per read: a slow client can't hold a tunnel slot.
#[test]
fn a_slow_head_is_cut_off_in_time() {
    let proxy = proxy(rules(Route::Loopback(echo_server())), no_resolver);
    let mut stream = TcpStream::connect(proxy).unwrap();
    let started = Instant::now();
    let writer = stream.try_clone().unwrap();
    thread::spawn(move || {
        let mut writer = writer;
        for byte in b"CONNECT api.bank.test:443 HTTP/1.1\r\n".iter().cycle() {
            if writer.write_all(&[*byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
    stream.set_read_timeout(Some(HEAD_TIMEOUT * 3)).unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    assert!(answer.starts_with(b"HTTP/1.1 403"), "{:?}", String::from_utf8_lossy(&answer));
    assert!(started.elapsed() < HEAD_TIMEOUT + Duration::from_secs(3), "{:?}", started.elapsed());
}
