/* forward.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The window's forwarder: WebKit's network session needs an HTTP proxy
//! address, and natively the window has a network namespace of its own
//! with nothing but its loopback. The forwarder listens there and hands
//! each connection on, unread, to the checking proxy's Unix socket, which
//! the window's launcher serves outside that namespace.

use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use crate::duplex::{connections, relay};
use crate::proxy::MAX_TUNNELS;

/// Serves `listener` until it fails: each connection in a thread of its
/// own (started by this thread, so in its Landlock domain and seccomp
/// filter), passed to the proxy at `proxy`; at most [`MAX_TUNNELS`] at once.
pub fn serve(listener: TcpListener, proxy: PathBuf) {
    let open = Arc::new(AtomicUsize::new(0));
    for client in connections(&listener) {
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_TUNNELS {
            open.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (proxy, closed) = (proxy.clone(), Arc::clone(&open));
        let started = thread::Builder::new().name("sign-in-forward".into()).spawn(move || {
            match UnixStream::connect(&proxy) {
                Ok(upstream) => relay(client, upstream),
                Err(e) => log::warn!("sign-in window: can't reach its proxy: {e}"),
            }
            closed.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            open.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::os::unix::net::UnixListener;

    use super::*;

    #[test]
    fn a_connection_reaches_the_proxy_s_socket_unread() {
        let dir = std::env::temp_dir().join(format!("kontofux-forward-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("p");
        let _ = std::fs::remove_file(&socket);
        let proxy = UnixListener::bind(&socket).unwrap();
        thread::spawn(move || {
            let (mut stream, _) = proxy.accept().unwrap();
            let mut buffer = [0u8; 5];
            stream.read_exact(&mut buffer).unwrap();
            stream.write_all(&buffer).unwrap();
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let target = socket.clone();
        thread::spawn(move || serve(listener, target));

        let mut client = TcpStream::connect(address).unwrap();
        client.write_all(b"hello").unwrap();
        let mut echoed = [0u8; 5];
        client.read_exact(&mut echoed).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(&echoed, b"hello");
    }
}
