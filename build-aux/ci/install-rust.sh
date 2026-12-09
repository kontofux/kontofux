#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs Rust with rustup for CI's Debian containers: rustup-init of the
# version pinned here (x86_64 Linux), checked against its SHA-256, instead of
# whatever https://sh.rustup.rs serves that day. The toolchain is the
# RUST_TOOLCHAIN the workflows pin; rustup checks its downloads against the
# release's manifest. Raise the version on purpose: the current one is the
# `version` of https://static.rust-lang.org/rustup/release-stable.toml, its
# checksum the contents of
#   https://static.rust-lang.org/rustup/archive/<version>/x86_64-unknown-linux-gnu/rustup-init.sha256
#
# Usage: build-aux/ci/install-rust.sh TOOLCHAIN [COMPONENT,…]
# Adds ~/.cargo/bin to $GITHUB_PATH when run in GitHub Actions.

set -euo pipefail

readonly VERSION="1.29.3"
readonly SHA256="b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55"
readonly URL="https://static.rust-lang.org/rustup/archive/$VERSION/x86_64-unknown-linux-gnu/rustup-init"

die() {
    printf '%s: %s\n' "$(basename "$0")" "$*" >&2
    exit 1
}

[ $# -ge 1 ] && [ $# -le 2 ] || die "usage: $0 TOOLCHAIN [COMPONENT,…]"
toolchain="$1"
components=()
[ $# -eq 2 ] && components=(--component "$2")
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --proto '=https' --tlsv1.2 -sSfL -o "$work/rustup-init" "$URL" || die "could not download $URL"
printf '%s  %s\n' "$SHA256" "$work/rustup-init" | sha256sum --check --quiet - || die "checksum mismatch for rustup-init $VERSION"
chmod 0755 "$work/rustup-init"
"$work/rustup-init" -y --no-modify-path --profile minimal --default-toolchain "$toolchain" "${components[@]}"
if [ -n "${GITHUB_PATH:-}" ]; then
    echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
fi
"$HOME/.cargo/bin/rustc" --version
