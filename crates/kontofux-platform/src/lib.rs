/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the Kontofux app needs from the operating system beyond Rust's
//! standard library, written once for every system: the local date and
//! time ([`time`]; `std` knows no time zones), private copies of opened
//! documents ([`documents`]), starting the bank helper ([`helper`]), the
//! free space on a disk ([`disk`]) and opening only regular files
//! ([`files`]).
//!
//! Each function has one implementation per system, chosen at compile time;
//! a system without one gets an answer that says so (`None`, an
//! "unsupported" error), never a compile error. The crate derives no paths and keeps no state
//! (docs/architecture.md, "Crates" and "Portability").

// System calls the standard library doesn't offer are the only `unsafe`
// code: allowed on the functions that make them (time.rs, documents.rs,
// disk.rs, helper/unix.rs, and tests), each with its safety argument.
#![deny(unsafe_code)]

pub mod disk;
pub mod documents;
pub mod files;
pub mod helper;
pub mod time;
