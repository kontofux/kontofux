/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Kontofux's plugin host: runs one plugin, a WebAssembly component of a
//! released world of the plugin interface (`kontofux:plugin@1.0.0`,
//! `plugin-api/wit/1.0/plugin.wit`; [`world`]), as a banking backend behind
//! the bank service protocol.
//!
//! The app starts the host (`kontofux-plugin-host`, from libexecdir) for
//! one operation of a plugin connection, only after its plugin gate let
//! it (`kontofux_app::plugins::gate`), and sends it the approved plugin
//! right after the handshake. The plugin can do nothing but what the host
//! gives it ([`runtime`]): no files, no sockets, no environment; HTTPS only
//! through the host to the hosts its approval grants, at public addresses
//! ([`egress`]); prompts only in fixed kinds, bounded per operation
//! (`imports`); its log dropped unless the user names it, and redacted
//! ([`redact`]). The host itself is sandboxed like the bank helper
//! (`kontofux_sandbox::policy::PLUGIN_HOST`) before it reads anything.
//!
//! The library is for the host binary, its tests, and a plugin developer's
//! runner (`kontofux-plugin-dev`); see docs/architecture.md, "Plugins", and
//! docs/threat-model.md.

pub mod adapter;
pub mod bindings;
pub mod clock;
pub mod egress;
pub mod extras;
mod imports;
pub mod redact;
pub mod runtime;
pub mod state;
pub mod wasi;
pub mod world;

pub use adapter::PluginBackend;
pub use runtime::{HostConfig, PluginRuntime, RuntimeLimits};
