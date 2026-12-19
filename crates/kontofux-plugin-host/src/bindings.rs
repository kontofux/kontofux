/* bindings.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bindings wasmtime generates from the WIT: the plugin world
//! (`plugin-api/wit`) and the host's WASI subset (`wit/`). Every import may
//! trap, so the host can end a call that breaks the rules.

/// The plugin's world, `kontofux:plugin@0.1.0`.
pub mod plugin {
    wasmtime::component::bindgen!({
        path: "../../plugin-api/wit",
        world: "plugin",
        imports: { default: trappable },
    });
}

/// The WASI interfaces the host provides (see [`crate::wasi`]).
pub mod wasi {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "wasi-subset",
        imports: { default: trappable },
        with: {
            "wasi:io/error.error": crate::wasi::IoError,
            "wasi:io/poll.pollable": crate::wasi::Pollable,
            "wasi:io/streams.input-stream": crate::wasi::InputStream,
            "wasi:io/streams.output-stream": crate::wasi::OutputStream,
            "wasi:cli/terminal-input.terminal-input": crate::wasi::TerminalInput,
            "wasi:cli/terminal-output.terminal-output": crate::wasi::TerminalOutput,
        },
    });
}
