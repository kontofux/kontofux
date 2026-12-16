/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the Kontofux app needs from the operating system beyond Rust's
//! standard library, written once for every system: today the local date
//! and time ([`time`]; `std` knows no time zones).
//!
//! Each function has one implementation per system, chosen at compile time;
//! a system without one gets an answer that says so (`None`), never a
//! compile error. The crate derives no paths and keeps no state
//! (docs/architecture.md, "Crates" and "Portability").

// The C library's time zone conversion is the only `unsafe` code: allowed on
// the functions that call it (time.rs), each with its safety argument.
#![deny(unsafe_code)]

pub mod time;
