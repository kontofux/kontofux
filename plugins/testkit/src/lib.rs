/* lib.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Test Kontofux plugins natively, without WebAssembly.
//!
//! A [`FakeHost`] runs a plugin's calls in the test's process with what
//! the plugin host would give it: the login's settings and state, prompts
//! answered from a script ([`Answer`]), HTTP answered from recorded
//! exchanges ([`fixture`]), and the plugin host's rules and limits (granted
//! hosts only, forbidden headers, 500 requests per operation, the prompt
//! limits, who may ask for which secret). What the plugin host would refuse
//! or cut is noted ([`FakeHost::violations`]), as is what the plugin's
//! answers break (two accounts with one reference, transactions not asked
//! for, invalid dates or currencies):
//!
//! ```no_run
//! # struct Example;
//! # impl kontofux_plugin_sdk::Plugin for Example {
//! #     fn describe() -> kontofux_plugin_sdk::types::Capabilities { unimplemented!() }
//! #     fn setup(_: &kontofux_plugin_sdk::Login) -> Result<(), kontofux_plugin_sdk::types::PluginError> { Ok(()) }
//! #     fn refresh_accounts(_: &kontofux_plugin_sdk::Login) -> Result<Vec<kontofux_plugin_sdk::types::Account>, kontofux_plugin_sdk::types::PluginError> { Ok(vec![]) }
//! #     fn fetch(_: &kontofux_plugin_sdk::Login, _: &[kontofux_plugin_sdk::types::AccountRequest]) -> kontofux_plugin_sdk::FetchResult { Ok(vec![]) }
//! # }
//! use kontofux_plugin_testkit::{Answer, FakeHost, Grant, Replay};
//!
//! let host = FakeHost::new(Grant::aggregator(&["api.example.com"]))
//!     .setting("user", "demo")
//!     .answer(Answer::Text("made-up API key".into()))
//!     .replay(Replay::from_dir("tests/fixtures").unwrap());
//! assert_eq!(host.setup::<Example>(), Ok(()));
//! let accounts = host.refresh_accounts::<Example>().unwrap();
//! assert!(host.violations().is_empty(), "{:?}", host.violations());
//! assert!(host.unused_exchanges().is_empty());
//! ```
//!
//! Fixtures are made up wherever possible; recorded ones are scrubbed
//! ([`scrub`]) and reviewed by a person before they are committed
//! (docs/plugins.md, "Fixtures").
//!
//! Native only: built for WebAssembly, the crate is empty.

#![cfg(not(target_arch = "wasm32"))]

mod checks;
#[cfg(test)]
mod extras_examples;
mod fake;
pub mod fixture;
pub mod scrub;

pub use checks::url as check_url;
pub use fake::{Answer, Asked, Credentials, FakeHost, Grant};
pub use fixture::{Exchange, RecordedRequest, RecordedResponse, Replay};
/// The HTTP methods fixtures name.
pub use kontofux_plugin_sdk::http::Method;
