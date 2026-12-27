/* prompt.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Questions to the user, in fixed kinds Kontofux words, translates and
//! titles itself, naming the connection from its own data. A plugin may add
//! one plain line of its own (`message`, at most 512 bytes; longer is cut,
//! line breaks and invisible characters are removed), shown below
//! Kontofux's text as a message from the plugin.
//!
//! Per operation at most 3 secrets, 5 codes, 3 approvals, 3 links and 1
//! sign-in window, 12 prompts in all; beyond that a prompt fails with
//! [`PromptError::LimitReached`].

pub use crate::bindings::kontofux::plugin::prompts::{CodeChannel, Cookie, Link, LoginError, PromptError, SecretKind};
use crate::sys;

/// The connection's secret, of the kind the manifest declares
/// (`credentials`). Only an aggregator plugin gets one: a website's
/// password goes only to the sign-in window ([`interactive_login`]).
/// Answered from the stored secret if the user had it remembered (once per
/// operation), else asked. Tell the host whether it worked:
/// [`secret_checked`].
pub fn secret(kind: SecretKind, message: Option<&str>) -> Result<String, PromptError> {
    sys::secret(kind, message)
}

/// Whether the provider accepted the secret last handed out: a rejected
/// one is no longer remembered.
pub fn secret_checked(accepted: bool) {
    sys::secret_checked(accepted)
}

/// A one-time code the provider sent through `channel`.
pub fn code(channel: CodeChannel, message: Option<&str>) -> Result<String, PromptError> {
    sys::code(channel, message)
}

/// Asks the user to approve in the provider's app; returns once they say
/// they did (check with the provider whether they really did).
pub fn approval(message: Option<&str>) -> Result<(), PromptError> {
    sys::approval(message)
}

/// Offers to open one of the manifest's `links` in the browser.
pub fn open_link(link: Link) -> Result<(), PromptError> {
    sys::open_link(link)
}

/// The sign-in window for the manifest's login `login_id`: Kontofux shows
/// the login page, fills in the user name (and the remembered password),
/// the user signs in; the answer is the cookies of the manifest's `hosts`.
/// The only way a website plugin signs in. At most once per operation.
/// Give the cookies to a [`crate::http::Client`] with
/// [`crate::http::Client::with_cookies`].
pub fn interactive_login(login_id: &str) -> Result<Vec<Cookie>, LoginError> {
    sys::interactive_login(login_id)
}
