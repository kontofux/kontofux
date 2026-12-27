/* logging.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backend's bank traces stay off unless the user names them.

use kontofux_banking::log_forward::LogFilter;
use log::Level;

#[test]
fn bank_traces_are_off_unless_named() {
    let trace = kontofux_banking_fints::access::TRACE_TARGET;
    let (default, _) = LogFilter::from_spec(None);
    assert!(!default.enabled(trace, Level::Debug));
    assert!(default.enabled("kontofux_bank_helper", Level::Info));
    let (verbose, _) = LogFilter::from_spec(Some("trace"));
    assert!(!verbose.enabled(trace, Level::Debug), "a bare level never turns them on");

    let (named, _) = LogFilter::from_spec(Some("bank_trace=debug"));
    assert!(named.enabled(trace, Level::Debug));
}
