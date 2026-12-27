/* native.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Running a plugin natively, for its tests: a [`Host`] answers what the
//! plugin host would. `kontofux-plugin-testkit`'s `FakeHost` is one; it
//! installs itself for the duration of a call ([`run_with`]).
//!
//! Only when not building for WebAssembly. A call to the host without one
//! installed panics: a plugin runs only under a host.

use std::cell::RefCell;

use crate::bindings::kontofux::plugin::host::{LogLevel, State, Step};
use crate::bindings::kontofux::plugin::http::{HttpError, Request, Response};
use crate::bindings::kontofux::plugin::prompts::{CodeChannel, Cookie, Link, LoginError, PromptError, SecretKind};
use crate::bindings::kontofux::plugin::types::Date;

/// What the plugin host does for a plugin: every import of the plugin
/// world.
pub trait Host {
    fn log(&mut self, level: LogLevel, message: &str);
    fn progress(&mut self, step: Step);
    fn load_state(&mut self) -> Option<State>;
    fn store_state(&mut self, state: State) -> Result<(), String>;
    fn consent_expires(&mut self, until: Date);
    fn today(&mut self) -> Date;
    fn cancelled(&mut self) -> bool;
    fn locale(&mut self) -> String;
    fn send(&mut self, request: Request) -> Result<Response, HttpError>;
    fn secret(&mut self, kind: SecretKind, message: Option<&str>) -> Result<String, PromptError>;
    fn secret_checked(&mut self, accepted: bool);
    fn code(&mut self, channel: CodeChannel, message: Option<&str>) -> Result<String, PromptError>;
    fn approval(&mut self, message: Option<&str>) -> Result<(), PromptError>;
    fn open_link(&mut self, link: Link) -> Result<(), PromptError>;
    fn interactive_login(&mut self, login_id: &str) -> Result<Vec<Cookie>, LoginError>;
}

thread_local! {
    static HOST: RefCell<Option<Box<dyn Host>>> = const { RefCell::new(None) };
}

/// Runs `call` with `host` answering the plugin's calls to the host on
/// this thread; gives `host` back with the result. Calls don't nest.
///
/// # Panics
///
/// If a host is installed already (a call inside a call).
pub fn run_with<R>(host: Box<dyn Host>, call: impl FnOnce() -> R) -> (R, Box<dyn Host>) {
    HOST.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(slot.is_none(), "a plugin call is already running on this thread");
        *slot = Some(host);
    });
    // Uninstalled even if the plugin panics.
    struct Uninstall;
    impl Drop for Uninstall {
        fn drop(&mut self) {
            HOST.with(|slot| slot.borrow_mut().take());
        }
    }
    let guard = Uninstall;
    let result = call();
    let host = HOST.with(|slot| slot.borrow_mut().take()).expect("the host stays installed during the call");
    drop(guard);
    (result, host)
}

pub(crate) fn with_host<R>(call: impl FnOnce(&mut dyn Host) -> R) -> R {
    HOST.with(|slot| {
        let mut slot = slot.borrow_mut();
        let host = slot.as_deref_mut().expect(
            "no plugin host: natively, a plugin runs only under a test host (kontofux-plugin-testkit's FakeHost)",
        );
        call(host)
    })
}
