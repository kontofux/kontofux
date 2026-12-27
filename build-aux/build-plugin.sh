#!/bin/sh
# Builds one in-tree plugin and packs it unsigned (meson option `plugins`,
# plugins/meson.build):
#
#   build-plugin.sh <cargo> <source root> <build root> <plugin> <output> <debug|release> [<cargo options>...]
#
# The plugin (plugins/<plugin>) is built for wasm32-wasip2 in its own
# workspace; the plugin developer's runner, built with the cargo options
# (as the app is: in <build root>/src/<debug|release>), packs it with its
# manifest into <output>, which it replaces.
set -eu

if [ "$#" -lt 6 ]; then
    echo "usage: $0 <cargo> <source root> <build root> <plugin> <output> <debug|release> [<cargo options>...]" >&2
    exit 2
fi
cargo=$1
source_root=$2
build_root=$3
plugin=$4
output=$5
profile=$6
shift 6
case "$profile" in
    debug | release) ;;
    *)
        echo "build-plugin.sh: the profile is debug or release, not $profile" >&2
        exit 2
        ;;
esac

case "$plugin" in
    *[!a-z0-9-]* | '' | -*)
        echo "build-plugin.sh: not a plugin directory name: $plugin" >&2
        exit 2
        ;;
esac
crate="kontofux-plugin-$plugin"
wasm_name=$(printf '%s' "$crate" | tr '-' '_')
plugin_target="$build_root/plugins"

# The runner, as the app is built (manifest path, target directory,
# --locked, --release).
"$cargo" build -p kontofux-plugin-dev "$@"
runner="$build_root/src/$profile/kontofux-plugin-dev"

"$cargo" build --release --locked --target wasm32-wasip2 \
    --manifest-path "$source_root/plugins/Cargo.toml" \
    --target-dir "$plugin_target" -p "$crate"

rm -f -- "$output"
"$runner" pack "$source_root/plugins/$plugin/manifest.toml" \
    "$plugin_target/wasm32-wasip2/release/$wasm_name.wasm" \
    --output "$output" --unsigned
