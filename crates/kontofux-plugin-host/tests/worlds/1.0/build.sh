#!/bin/sh
# build.sh
#
# Copyright 2026 Niklas Hoffmann
#
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the plugin interface 1.0's compatibility plugin into plugin.wasm,
# next to this script. Never replaces one that exists: the committed
# plugin.wasm stands for the plugins built for 1.0 and stays as it is once
# Kontofux 0.0.8 is released (tests/worlds/README.md). Needs Rust 1.95 or
# newer with the wasm32-wasip2 target, and wit-bindgen (fetched by cargo
# the first time). The paths of this checkout, cargo's and Rust's sources
# and the home directory are replaced in the plugin, so it names nobody's
# directories.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repository=$(cd "$here/../../../../.." && pwd)
output="$here/plugin.wasm"
if [ -e "$output" ]; then
    echo "$output exists: a released world's plugin is never rebuilt" >&2
    exit 1
fi
target="$repository/target/tmp/plugin-world-1.0"
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rust_sources="$(rustc --print sysroot)/lib/rustlib/src/rust"

# The last matching prefix wins: the home directory first, the exact ones after it.
unset CARGO_ENCODED_RUSTFLAGS
RUSTFLAGS="--remap-path-prefix=$HOME=/home --remap-path-prefix=$rust_sources=/rust \
--remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$repository=/kontofux" \
    cargo build --release --locked --target wasm32-wasip2 \
    --manifest-path "$here/Cargo.toml" --target-dir "$target"

built="$target/wasm32-wasip2/release/kontofux_plugin_world_1_0.wasm"
# Written under another name first, then moved: never a half-written one.
cp "$built" "$output.new"
mv -n "$output.new" "$output"
if [ -e "$output.new" ]; then
    rm -f "$output.new"
    echo "$output appeared meanwhile; left it as it is" >&2
    exit 1
fi
echo "wrote $output"
