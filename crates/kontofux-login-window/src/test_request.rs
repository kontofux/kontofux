/* test_request.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A request for the unit tests.

use kontofux_banking::secret::Secret;
use kontofux_banking::sign_in::{Fill, WindowNetwork, WindowRequest, WindowTexts, MAX_SIGN_IN_SECS};

pub fn request() -> WindowRequest {
    WindowRequest {
        texts: WindowTexts { title: "Sign In".into(), cancel: "_Cancel".into(), blocked: "Stopped.".into() },
        start: "https://login.bank.test/signin".into(),
        success: "https://api.bank.test/overview".into(),
        fill: Fill {
            page: "https://login.bank.test/signin".into(),
            username: "#user".into(),
            password: "#pass".into(),
        },
        hosts: vec!["api.bank.test".into()],
        login_hosts: vec!["login.bank.test".into()],
        username: Some("erika".into()),
        password: Some(Secret::new("pass word".into())),
        network: WindowNetwork::Live,
        timeout_secs: MAX_SIGN_IN_SECS,
        shown: true,
    }
}
