/* sys.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Every call to the host, in one place: the component's imports when
//! built for WebAssembly, the installed test host otherwise
//! ([`crate::native`]).

#[cfg(target_arch = "wasm32")]
mod imp {
    pub use crate::bindings::kontofux::plugin::host::{
        cancelled, consent_expires, load_state, locale, log, progress, store_state, today,
    };
    pub use crate::bindings::kontofux::plugin::http::send;
    pub use crate::bindings::kontofux::plugin::prompts::{
        approval, code, interactive_login, open_link, secret, secret_checked,
    };
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use crate::bindings::kontofux::plugin::host::{LogLevel, State, Step};
    use crate::bindings::kontofux::plugin::http::{HttpError, Request, Response};
    use crate::bindings::kontofux::plugin::prompts::{CodeChannel, Cookie, Link, LoginError, PromptError, SecretKind};
    use crate::bindings::kontofux::plugin::types::Date;
    use crate::native::with_host;

    pub fn log(level: LogLevel, message: &str) {
        with_host(|host| host.log(level, message))
    }
    pub fn progress(step: Step) {
        with_host(|host| host.progress(step))
    }
    pub fn load_state() -> Option<State> {
        with_host(|host| host.load_state())
    }
    pub fn store_state(state: &State) -> Result<(), String> {
        with_host(|host| host.store_state(state.clone()))
    }
    pub fn consent_expires(until: Date) {
        with_host(|host| host.consent_expires(until))
    }
    pub fn today() -> Date {
        with_host(|host| host.today())
    }
    pub fn cancelled() -> bool {
        with_host(|host| host.cancelled())
    }
    pub fn locale() -> String {
        with_host(|host| host.locale())
    }
    pub fn send(request: &Request) -> Result<Response, HttpError> {
        with_host(|host| host.send(request.clone()))
    }
    pub fn secret(kind: SecretKind, message: Option<&str>) -> Result<String, PromptError> {
        with_host(|host| host.secret(kind, message))
    }
    pub fn secret_checked(accepted: bool) {
        with_host(|host| host.secret_checked(accepted))
    }
    pub fn code(channel: CodeChannel, message: Option<&str>) -> Result<String, PromptError> {
        with_host(|host| host.code(channel, message))
    }
    pub fn approval(message: Option<&str>) -> Result<(), PromptError> {
        with_host(|host| host.approval(message))
    }
    pub fn open_link(link: Link) -> Result<(), PromptError> {
        with_host(|host| host.open_link(link))
    }
    pub fn interactive_login(login_id: &str) -> Result<Vec<Cookie>, LoginError> {
        with_host(|host| host.interactive_login(login_id))
    }
}

pub(crate) use imp::*;
