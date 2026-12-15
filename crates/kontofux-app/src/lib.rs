/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The Kontofux application without a user interface toolkit: what every
//! Kontofux app shows and decides, whatever draws it. The GNOME app
//! (`apps/gnome`) is a shell over it: widgets, drawing and the desktop's
//! services stay there, the texts, view models, rules and the session's
//! logic live here, written once and tested without a display
//! (docs/architecture.md, "Crates").
//!
//! User-visible texts are translated through [`i18n`], with the translator
//! the app installs at start-up.

#![forbid(unsafe_code)]

pub mod dates;
pub mod i18n;
pub mod saver;

/// The application version: the workspace's in Cargo.toml, which every
/// crate inherits (the bank helper's too).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
