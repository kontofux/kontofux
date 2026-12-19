/* lib.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The open-banking.io plugin: balances and transactions of the bank
//! accounts a user connected at [open-banking.io](https://open-banking.io),
//! with the user's own access (their `credentials.json`: an API key and the
//! private key their data is encrypted to). Kontofux offers only this
//! client; the service and its terms are between the user and
//! open-banking.io.
//!
//! What it does per operation, all through the plugin host's HTTPS to
//! `open-banking.io` only:
//!
//! - setup: reads the accounts once, to check the credentials;
//! - accounts: lists the accounts of every bank connection there;
//! - fetch: asks the service to sync the requested accounts with their
//!   banks (once; a refusal is reported, never retried), then reads their
//!   balances and transactions.
//!
//! The service keeps amounts, names, IBANs and texts only encrypted to the
//! user's key: they are decrypted here with open-banking-io 3.0.0's own
//! code ([`envelope`], [`models`], [`error`], copied unchanged into
//! `src/upstream/`, MIT); the plugin writes no cryptography of its own.
//!
//! The consent the user gave a bank at open-banking.io is created and
//! renewed only in their web app: the plugin says when one ends soon
//! (`consent-expires`, from 14 days before) and fails the accounts whose
//! consent ended with `consent-expired`, and Kontofux offers the manifest's
//! `renew` page.

// open-banking-io 3.0.0's modules, unchanged (src/upstream/README.md): at
// the crate's root, as they name each other there. Its wire types this
// plugin doesn't read stay unused; its formatting is its own.
#[allow(dead_code, unreachable_pub, clippy::all, clippy::pedantic)]
#[path = "upstream/envelope.rs"]
#[rustfmt::skip]
pub mod envelope;
#[allow(dead_code, unreachable_pub, clippy::all, clippy::pedantic)]
#[path = "upstream/error.rs"]
#[rustfmt::skip]
pub mod error;
#[allow(dead_code, unreachable_pub, clippy::all, clippy::pedantic)]
#[path = "upstream/models.rs"]
#[rustfmt::skip]
pub mod models;

mod api;
mod consent;
pub mod credentials;
mod identity;
pub mod mapping;
mod plugin;
mod wire;

pub use plugin::OpenBankingIo;

kontofux_plugin_sdk::export_plugin!(OpenBankingIo);
