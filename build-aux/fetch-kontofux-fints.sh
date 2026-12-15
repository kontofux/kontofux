#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks out the kontofux-fints library next to this repository
# (../kontofux-fints, where Cargo.toml expects it), at the git URL and commit
# the Flatpak manifest names: the revision Cargo.lock was resolved against.
# CI runs it after checking out Kontofux; locally, your own checkout of the
# library usually lives there already (docs/building.md). Never replaces an
# existing ../kontofux-fints. Does nothing once Cargo.toml takes the library
# from its git repository or crates.io: cargo fetches it then.

set -euo pipefail

die() {
    printf '%s: %s\n' "$(basename "$0")" "$*" >&2
    exit 1
}

cd "$(dirname "$(readlink -f "$0")")/.."
readonly target="../kontofux-fints"
readonly source_script="build-aux/flatpak/kontofux-fints-source.py"
python="${PYTHON:-python3}"
command -v "$python" >/dev/null || die "$python is needed (or set PYTHON)"

sibling=0
"$python" -I "$source_script" --sibling Cargo.toml || sibling=$?
case "$sibling" in
    0) ;;
    1)
        echo "Cargo.toml takes kontofux-fints from its repository or crates.io: nothing to check out."
        exit 0
        ;;
    *) die "could not read Cargo.toml" ;;
esac
[ -e "$target" ] && die "$target exists already; not touching it"
command -v git >/dev/null || die "git is needed"

# Without the CR that Python on Windows ends its line with.
source_line="$("$python" -I "$source_script" io.github.kontofux.Kontofux.json | tr -d '\r')"
read -r url commit <<<"$source_line"

echo "Fetching kontofux-fints $commit from $url …"
git init -q "$target"
# Byte for byte as committed, also where git is set up to convert line
# endings (core.autocrlf on Windows): the library's test data and embedded
# files are byte-exact.
git -C "$target" config core.autocrlf false
git -C "$target" fetch -q --depth 1 "$url" "$commit" || die "could not fetch commit $commit from $url"
git -C "$target" -c advice.detachedHead=false checkout -q FETCH_HEAD
[ "$(git -C "$target" rev-parse HEAD)" = "$commit" ] || die "the fetched library is not commit $commit"
