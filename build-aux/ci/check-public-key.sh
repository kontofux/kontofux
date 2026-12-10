#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks the Flatpak repository's public key that release bundles carry
# (build-aux/flatpak/kontofux.gpg, docs/releasing.md): exactly one OpenPGP
# public key in binary form (gpg --export, as kontofux.github.io's
# flatpak/kontofux.gpg, of which it must be a byte-identical copy), neither
# expired nor revoked, and no secret key material. Prints its primary
# fingerprint.
#
#   build-aux/ci/check-public-key.sh [--required] FILE
#
# Without --required a missing FILE is fine (CI, before the key is added);
# with it (the release workflow) it is an error. The key is read with an
# empty temporary GnuPG home, so no keyring of the user is touched.

set -euo pipefail

die() {
    printf '%s: error: %s\n' "${0##*/}" "$*" >&2
    exit 1
}

required=false
if [ "${1:-}" = --required ]; then
    required=true
    shift
fi
[ $# -eq 1 ] || die "usage: $0 [--required] FILE"
file="$1"

if [ ! -e "$file" ]; then
    $required && die "$file is missing: a release bundle needs the Flatpak repository's public key (docs/releasing.md, \"The signing key\")"
    echo "$file doesn't exist yet: nothing to check."
    exit 0
fi
[ -f "$file" ] && [ -s "$file" ] || die "$file is not a non-empty regular file"
command -v gpg >/dev/null || die "gpg is needed"

# An ASCII-armoured key starts with "-----BEGIN PGP"; the contract wants
# the binary export, byte for byte.
if [ "$(head -c 5 -- "$file")" = "-----" ]; then
    die "$file is ASCII-armoured; it must be the binary key (gpg --export), a byte-identical copy of kontofux.github.io's flatpak/kontofux.gpg"
fi

home="$(mktemp -d)"
cleanup() {
    gpgconf --homedir "$home" --kill all 2>/dev/null || true
    gpgconf --homedir "$home" --remove-socketdir 2>/dev/null || true
    rm -rf -- "$home"
}
trap cleanup EXIT

gpg_() {
    gpg --homedir "$home" --batch --no-tty --no-greeting "$@"
}

# Every packet, so secret key packets are found even where --show-keys
# would list the key as a public one.
packets="$(gpg_ --list-packets -- "$file" 2>/dev/null)" || die "$file is not an OpenPGP key"
if grep -Eq '^:secret (sub )?key packet:' <<<"$packets"; then
    die "$file contains SECRET key material: never commit it; export only the public key (gpg --export)"
fi
grep -Eq '^:public key packet:' <<<"$packets" || die "$file has no public key"

keys="$(gpg_ --with-colons --show-keys -- "$file" 2>/dev/null)" || die "$file is not an OpenPGP key"
grep -Eq '^(sec|ssb):' <<<"$keys" && die "$file contains SECRET key material: never commit it"
primary_count="$(grep -c '^pub:' <<<"$keys" || true)"
[ "$primary_count" -eq 1 ] || die "$file holds $primary_count public keys, expected exactly one"
validity="$(awk -F: '$1 == "pub" { print $2; exit }' <<<"$keys")"
case "$validity" in
    e) die "$file: the key has expired" ;;
    r) die "$file: the key is revoked" ;;
esac
fingerprint="$(awk -F: '$1 == "pub" { want = 1; next } want && $1 == "fpr" { print $10; exit }' <<<"$keys")"
[ -n "$fingerprint" ] || die "$file: could not read the key's fingerprint"
echo "$file: one public key, primary fingerprint $fingerprint, no secret key material."
