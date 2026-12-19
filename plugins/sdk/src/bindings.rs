/* bindings.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The bindings wit-bindgen generates from the plugin world
//! (`plugin-api/wit/1.0/plugin.wit`). Plugins use them through the SDK's
//! modules; the types are [`crate::types`].
//!
//! Natively (not for `wasm32`) the generated imports can't be called: the
//! SDK sends every call to the test host instead ([`crate::native`]).

wit_bindgen::generate!({
    path: "../../plugin-api/wit/1.0",
    world: "plugin",
    pub_export_macro: true,
    export_macro_name: "__export_plugin_world",
    default_bindings_module: "::kontofux_plugin_sdk::bindings",
    runtime_path: "::kontofux_plugin_sdk::__private::wit_bindgen::rt",
    additional_derives: [PartialEq, Eq],
    additional_type_attributes: {
        "kontofux:plugin/types@1.0.0/date": [#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]],
        "kontofux:plugin/types@1.0.0/money": [#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]],
        "kontofux:plugin/prompts@1.0.0/cookie": [#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]],
    },
});
