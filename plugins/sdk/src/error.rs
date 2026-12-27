/* error.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! A plugin's errors: Kontofux words each kind for the user; `other` is a
//! detail for the plugin's own log only (at most 1 KiB, one line, no
//! secrets).

use crate::bindings::kontofux::plugin::http::HttpError;
use crate::types::PluginError;

impl From<HttpError> for PluginError {
    /// A failed request as the plugin's error: the network's failures as
    /// `network`, a cancelled one as `cancelled`; a refusal (the request
    /// broke a rule of the host) or the operation's requests used up as
    /// `other`.
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Network(_) | HttpError::Tls(_) | HttpError::TimedOut => PluginError::Network,
            HttpError::Cancelled => PluginError::Cancelled,
            HttpError::Refused(why) => PluginError::Other(format!("the request was refused: {why}")),
            HttpError::TooLarge => PluginError::Other("a response was too large".into()),
            HttpError::LimitReached => PluginError::Other("the operation's requests are used up".into()),
        }
    }
}
