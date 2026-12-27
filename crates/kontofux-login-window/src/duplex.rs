/* duplex.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Two-way byte streams (TCP and Unix) and copying between them, for the
//! proxy and the window's forwarder.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::thread;
use std::time::Duration;

/// How long a connection may stay silent in one direction.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// A connected stream socket.
pub trait Duplex: Read + Write + Send + Sized + 'static {
    fn duplicate(&self) -> io::Result<Self>;
    fn close(&self, how: Shutdown);
    fn set_read_limit(&self, timeout: Option<Duration>) -> io::Result<()>;
}

impl Duplex for TcpStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn close(&self, how: Shutdown) {
        let _ = self.shutdown(how);
    }

    fn set_read_limit(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(timeout)
    }
}

impl Duplex for UnixStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }

    fn close(&self, how: Shutdown) {
        let _ = self.shutdown(how);
    }

    fn set_read_limit(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(timeout)
    }
}

/// A listening socket.
pub trait Accept {
    type Stream: Duplex;
    fn accept_one(&self) -> io::Result<Self::Stream>;
}

impl Accept for TcpListener {
    type Stream = TcpStream;

    fn accept_one(&self) -> io::Result<TcpStream> {
        self.accept().map(|(stream, _)| stream)
    }
}

impl Accept for UnixListener {
    type Stream = UnixStream;

    fn accept_one(&self) -> io::Result<UnixStream> {
        self.accept().map(|(stream, _)| stream)
    }
}

/// The connections of `listener`, one after the other: passing failures
/// (an aborted handshake) are skipped, others retried a few times with a
/// pause, then given up, so a listener that can't accept (refused by a
/// filter, out of descriptors for good) never spins.
pub fn connections<L: Accept>(listener: &L) -> impl Iterator<Item = L::Stream> + '_ {
    const MAX_FAILURES: u32 = 50;
    let mut failures = 0;
    std::iter::from_fn(move || loop {
        match listener.accept_one() {
            Ok(stream) => {
                failures = 0;
                return Some(stream);
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted) => {}
            Err(e) => {
                failures += 1;
                if failures >= MAX_FAILURES {
                    log::error!("sign-in window: can't accept connections any more: {e}");
                    return None;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    })
}

/// Copies both directions between `a` and `b` until either ends or stays
/// silent for [`IDLE_TIMEOUT`].
pub fn relay<A: Duplex, B: Duplex>(a: A, b: B) {
    let _ = a.set_read_limit(Some(IDLE_TIMEOUT));
    let _ = b.set_read_limit(Some(IDLE_TIMEOUT));
    let (Ok(mut a_reader), Ok(mut b_writer)) = (a.duplicate(), b.duplicate()) else { return };
    let outgoing = thread::Builder::new().name("sign-in-relay".into()).spawn(move || {
        let _ = io::copy(&mut a_reader, &mut b_writer);
        b_writer.close(Shutdown::Write);
    });
    let (mut b_reader, mut a_writer) = (b, a);
    let _ = io::copy(&mut b_reader, &mut a_writer);
    a_writer.close(Shutdown::Both);
    b_reader.close(Shutdown::Both);
    if let Ok(outgoing) = outgoing {
        let _ = outgoing.join();
    }
}
