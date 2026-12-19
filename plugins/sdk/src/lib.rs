/* lib.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Write plugins for [Kontofux](https://github.com/kontofux/kontofux).
//!
//! A plugin reads accounts, balances and transactions of one login, from a
//! website or an account-information service, for Kontofux to keep. It is a
//! WebAssembly component of the world `kontofux:plugin@1.0.0`
//! (`plugin-api/wit/1.0/plugin.wit`; its manifest says [`API`]), built for
//! `wasm32-wasip2`, and runs in
//! Kontofux's plugin host, which gives it nothing but this interface: HTTPS
//! to the hosts its manifest declares ([`http`]), questions to the user in
//! fixed kinds ([`prompt`]), its login's state ([`state`]), a log that is
//! off unless the user turns it on ([`log`]), and today's date and the
//! user's language ([`host`]). No files, no sockets, no environment.
//!
//! A plugin implements [`Plugin`] and exports it:
//!
//! ```no_run
//! use kontofux_plugin_sdk::prelude::*;
//!
//! struct Example;
//!
//! impl Plugin for Example {
//!     fn describe() -> Capabilities {
//!         Capabilities {
//!             kind: PluginKind::Aggregator,
//!             account_types: vec![AccountType::Checking],
//!             pending: false,
//!             history_days: Some(90),
//!         }
//!     }
//!
//!     fn setup(login: &Login) -> Result<(), PluginError> {
//!         let _user = login.required("user")?;
//!         Ok(())
//!     }
//!
//!     fn refresh_accounts(_login: &Login) -> Result<Vec<Account>, PluginError> {
//!         Ok(vec![])
//!     }
//!
//!     fn fetch(_login: &Login, accounts: &[AccountRequest]) -> FetchResult {
//!         Ok(accounts.iter().map(|_| Err(PluginError::NotFound)).collect())
//!     }
//! }
//!
//! kontofux_plugin_sdk::export_plugin!(Example);
//! ```
//!
//! Natively (not for `wasm32`), the same code runs under a test host
//! instead: `kontofux-plugin-testkit`'s `FakeHost` answers its requests
//! from recorded exchanges and its prompts from a script, so a plugin is
//! tested with `cargo test`, without WebAssembly ([`native`]).
//!
//! A plugin built with this SDK keeps working with every later Kontofux:
//! the world it is built for never changes, and a later one only adds
//! (docs/plugins.md, "Compatibility").

// The bindings name this crate by its path, as the plugin crates that
// expand `export_plugin!` do.
extern crate self as kontofux_plugin_sdk;

pub mod bindings;
mod cookies;
mod error;
pub mod extras;
pub mod host;
pub mod http;
pub mod log;
mod money;
#[cfg(not(target_arch = "wasm32"))]
pub mod native;
pub mod prompt;
pub mod state;
mod sys;
pub mod url;

pub use cookies::CookieJar;
pub use money::{minor_digits, Separators};

/// The plugin interface this SDK builds plugins for, as a plugin's manifest
/// names it (`api`): the world `kontofux:plugin@1.0.0`. Every later
/// Kontofux runs such plugins (docs/plugins.md, "Compatibility").
pub const API: &str = "1.0";

/// The values plugin and host exchange (the WIT interface `types`).
pub mod types {
    pub use crate::bindings::kontofux::plugin::types::*;
}

/// What most plugins use.
pub mod prelude {
    pub use crate::types::{
        Account, AccountData, AccountRequest, AccountType, Balance, BookingStatus, Capabilities, Date, DateRange,
        Money, PluginError, PluginKind, Setting, Transaction,
    };
    pub use crate::{FetchResult, Login, Plugin};
}

use types::{Account, AccountData, AccountRequest, Capabilities, PluginError, Setting};

/// What [`Plugin::fetch`] returns: one result per requested account, in
/// order; only a failure of all of them fails the whole call.
pub type FetchResult = Result<Vec<Result<AccountData, PluginError>>, PluginError>;

/// A plugin. Each call runs in a fresh instance: nothing survives from one
/// call to the next but what the plugin stores with [`state::store`].
pub trait Plugin {
    /// What it can do; must agree with its manifest. Reaches nothing.
    fn describe() -> Capabilities;
    /// Sets up the login with its settings: signs in once to check them,
    /// and stores the login's first state.
    fn setup(login: &Login) -> Result<(), PluginError>;
    /// The login's accounts. Each account's `reference` is the plugin's
    /// own: stable across syncs and unique within the login (at most 256
    /// bytes).
    fn refresh_accounts(login: &Login) -> Result<Vec<Account>, PluginError>;
    /// Balances and transactions of `accounts`, one result per account, in
    /// order. A plugin that can't read everything of a range says so
    /// (`incomplete`); it never passes partial data off as complete.
    fn fetch(login: &Login, accounts: &[AccountRequest]) -> FetchResult;
}

/// A login's settings, as the user entered them (never a secret).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Login {
    settings: Vec<Setting>,
}

impl Login {
    pub fn new(settings: Vec<Setting>) -> Self {
        Self { settings }
    }

    /// The setting `key`, if the login has it.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.settings.iter().find(|setting| setting.key == key).map(|setting| setting.value.as_str())
    }

    /// The setting `key`, which must be there and not empty.
    pub fn required(&self, key: &str) -> Result<&str, PluginError> {
        self.setting(key)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| PluginError::Other(format!("the setting {key} is missing")))
    }

    pub fn settings(&self) -> &[Setting] {
        &self.settings
    }
}

/// Exports `$plugin` (a type implementing [`Plugin`]) as the plugin's
/// component. Once per plugin crate, whose `crate-type` is `cdylib`.
/// Expands to nothing when not building for WebAssembly, so the crate's
/// native tests build too.
// rustfmt can't read wit-bindgen's `with_types_in` and indents the line
// wrongly.
#[rustfmt::skip]
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            struct Export;

            impl $crate::bindings::exports::kontofux::plugin::reader::Guest for Export {
                fn describe() -> $crate::types::Capabilities {
                    $crate::__private::describe::<$plugin>()
                }

                fn setup(
                    settings: ::std::vec::Vec<$crate::types::Setting>,
                ) -> ::core::result::Result<(), $crate::types::PluginError> {
                    $crate::__private::setup::<$plugin>(settings)
                }

                fn refresh_accounts(
                    settings: ::std::vec::Vec<$crate::types::Setting>,
                ) -> ::core::result::Result<::std::vec::Vec<$crate::types::Account>, $crate::types::PluginError>
                {
                    $crate::__private::refresh_accounts::<$plugin>(settings)
                }

                fn fetch(
                    settings: ::std::vec::Vec<$crate::types::Setting>,
                    accounts: ::std::vec::Vec<$crate::types::AccountRequest>,
                ) -> $crate::FetchResult {
                    $crate::__private::fetch::<$plugin>(settings, accounts)
                }
            }

            $crate::bindings::__export_plugin_world!(Export with_types_in $crate::bindings);
        };
    };
}

/// For `export_plugin!` and the test kit: the calls into a plugin, the
/// same for the component and for native tests.
#[doc(hidden)]
pub mod __private {
    pub use wit_bindgen;

    use super::*;

    pub fn describe<P: Plugin>() -> Capabilities {
        P::describe()
    }

    pub fn setup<P: Plugin>(settings: Vec<Setting>) -> Result<(), PluginError> {
        P::setup(&Login::new(settings))
    }

    pub fn refresh_accounts<P: Plugin>(settings: Vec<Setting>) -> Result<Vec<Account>, PluginError> {
        P::refresh_accounts(&Login::new(settings))
    }

    pub fn fetch<P: Plugin>(settings: Vec<Setting>, accounts: Vec<AccountRequest>) -> FetchResult {
        P::fetch(&Login::new(settings), &accounts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_is_the_world_the_bindings_come_from() {
        let world = include_str!("../../../plugin-api/wit/1.0/plugin.wit");
        assert!(world.contains(&format!("\npackage kontofux:plugin@{API}.0;\n")));
    }

    #[test]
    fn a_login_s_settings_are_found_by_key() {
        let login = Login::new(vec![
            Setting { key: "user".into(), value: "demo".into() },
            Setting { key: "empty".into(), value: "  ".into() },
        ]);
        assert_eq!(login.setting("user"), Some("demo"));
        assert_eq!(login.required("user"), Ok("demo"));
        assert_eq!(login.setting("none"), None);
        assert!(matches!(login.required("empty"), Err(PluginError::Other(_))));
        assert!(matches!(login.required("none"), Err(PluginError::Other(_))));
    }
}
