/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The sign-in window of website plugins (docs/architecture.md §9, "The
//! sign-in window"; docs/threat-model.md): what it decides without GTK,
//! so it is tested without a display. The window itself (`src/main.rs`,
//! `src/window.rs`) only shows WebKit and asks these.
//!
//! - [`policy`]: where the page may go, the content filter, the fill page
//!   and the success address;
//! - [`fill`]: the one fixed function that fills in the form, and its
//!   arguments;
//! - [`proxy`]: the checking CONNECT proxy WebKit must use;
//! - [`demo`]: dev mode's demo login page, served by the window itself.

pub mod demo;
pub mod fill;
pub mod policy;
pub mod proxy;
#[cfg(test)]
mod test_request;

use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use base64ct::{Base64, Encoding};

/// The connections of `listener`, one after the other: passing ones
/// (an aborted handshake) are skipped, other failures retried a few times
/// with a pause, then given up, so a listener that can't accept (refused
/// by a filter, out of descriptors for good) never spins.
pub fn connections(listener: &TcpListener) -> impl Iterator<Item = TcpStream> + '_ {
    const MAX_FAILURES: u32 = 50;
    let mut failures = 0;
    std::iter::from_fn(move || loop {
        match listener.accept() {
            Ok((stream, _)) => {
                failures = 0;
                return Some(stream);
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::Interrupted) => {}
            Err(e) => {
                failures += 1;
                if failures >= MAX_FAILURES {
                    log::error!("sign-in window: can't accept connections any more: {e}");
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    })
}

/// `der` in PEM, under `label` (e.g. `CERTIFICATE`).
pub fn pem(label: &str, der: &[u8]) -> String {
    let encoded = Base64::encode_string(der);
    let mut text = format!("-----BEGIN {label}-----\n");
    for line in encoded.as_bytes().chunks(64) {
        text.push_str(std::str::from_utf8(line).unwrap_or_default());
        text.push('\n');
    }
    text.push_str(&format!("-----END {label}-----\n"));
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn pem_wraps_base64_in_lines_of_64() {
        let text = super::pem("CERTIFICATE", &[0u8; 60]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.first(), Some(&"-----BEGIN CERTIFICATE-----"));
        assert_eq!(lines.last(), Some(&"-----END CERTIFICATE-----"));
        assert_eq!(lines[1].len(), 64);
        assert_eq!(lines[2], "A".repeat(16));
    }
}
