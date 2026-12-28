/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The app's side of online banking: what to ask the bank helper for,
//! planned from the database, and how the answers are applied to it.
//!
//! [`kontofux_banking`] is what app and helper share (protocol, backend
//! interface, client session); this crate adds what only the app does with
//! the user's [`kontofux_core::Database`]:
//!
//! - balance and transaction sync, and a depot's holdings and movements
//!   ([`sync`]), with the reference account a depot gets by default
//!   ([`mod@reference`]),
//! - payments and their orders ([`payments`]), reconciled with the
//!   orders the backend keeps track of ([`orders`]),
//! - electronic statements ([`statements`]) and their file names
//!   ([`statement_names`]),
//! - statement files the backend parses ([`import`]),
//! - the lists of the orders banks hold ([`held_orders`]), and whether
//!   instant transfers sent before arrived ([`instant_orders`]),
//! - logins and their backend states ([`login_states`]), and what a
//!   finished request changes ([`finished`]),
//! - what the bank offers each account ([`services`]),
//! - a login PIN the user lets Kontofux remember ([`remembered_pin`]).
//!
//! The bank helper never links this crate (nor `kontofux-core`): it has no
//! use for the database, its keys or the stored PINs (see
//! docs/architecture.md, "Crates").

#![forbid(unsafe_code)]

pub mod finished;
pub mod held_orders;
pub mod import;
pub mod instant_orders;
pub mod login_states;
pub mod orders;
pub mod payments;
pub mod reference;
pub mod remembered_pin;
pub mod services;
pub mod statement_names;
pub mod statements;
pub mod sync;
