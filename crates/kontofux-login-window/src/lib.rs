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
//! - [`demo`]: dev mode's demo login page, served by the window itself;
//! - [`isolation`]: the window process's own namespaces and Landlock;
//! - [`forward`], [`duplex`]: handing its connections on to the proxy.

pub mod demo;
pub mod duplex;
pub mod fill;
pub mod forward;
pub mod isolation;
pub mod policy;
pub mod proxy;
#[cfg(test)]
mod test_request;

use base64ct::{Base64, Encoding};
use kontofux_banking::sign_in::WindowRequest;
use kontofux_banking::validate::{Validate, ValidationError};
use serde::{Deserialize, Serialize};

/// Longest demo page certificate (PEM) the launcher hands the window.
pub const MAX_CERTIFICATE_LEN: usize = 16 << 10;

/// What the launcher hands the window: the app's request, and in dev mode
/// the demo page's certificate the window pins.
#[derive(Debug, Serialize, Deserialize)]
pub struct WindowJob {
    pub request: WindowRequest,
    pub demo_certificate: Option<String>,
}

impl Validate for WindowJob {
    fn validate(&self) -> Result<(), ValidationError> {
        self.request.validate()?;
        match &self.demo_certificate {
            Some(pem) if pem.len() > MAX_CERTIFICATE_LEN => {
                Err(ValidationError { field: "job.demo_certificate", problem: "too long" })
            }
            _ => Ok(()),
        }
    }
}

impl kontofux_banking::framing::Message for WindowJob {
    const LARGE_VARIANTS: &'static [u32] = &[];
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
