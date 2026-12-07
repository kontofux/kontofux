#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Installs cargo-deny's release binary (x86_64 Linux) into DIRECTORY after
# checking it against the SHA-256 pinned here, for CI's supply-chain checks
# (deny.toml). Raise the version on purpose: take the new release's
# checksum from its .sha256 file on
# https://github.com/EmbarkStudios/cargo-deny/releases and check that the
# configuration still parses (`cargo deny check`).
#
# Usage: build-aux/ci/install-cargo-deny.sh DIRECTORY

set -euo pipefail

readonly VERSION="0.22.3"
readonly SHA256="f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c"
readonly NAME="cargo-deny-$VERSION-x86_64-unknown-linux-musl"
readonly URL="https://github.com/EmbarkStudios/cargo-deny/releases/download/$VERSION/$NAME.tar.gz"

die() {
    printf '%s: %s\n' "$(basename "$0")" "$*" >&2
    exit 1
}

[ $# -eq 1 ] || die "usage: $0 DIRECTORY"
target="$1"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl --proto '=https' --tlsv1.2 -sSfL -o "$work/$NAME.tar.gz" "$URL" || die "could not download $URL"
printf '%s  %s\n' "$SHA256" "$work/$NAME.tar.gz" | sha256sum --check --quiet - || die "checksum mismatch for $NAME.tar.gz"
tar -xzf "$work/$NAME.tar.gz" -C "$work" "$NAME/cargo-deny"
mkdir -p "$target"
install -m 0755 "$work/$NAME/cargo-deny" "$target/cargo-deny"
"$target/cargo-deny" --version
