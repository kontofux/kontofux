#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the Kontofux Flatpak from this source tree and installs it into the
# user's Flatpak installation. See docs/building.md, "Flatpak".
#
# Steps:
#   0. While Cargo.toml takes the kontofux-fints library from the sibling
#      checkout ../kontofux-fints: check that the manifest names the
#      library's repository and a full commit id and,
#      if the sibling checkout exists, that it is at that commit (the
#      Flatpak builds the manifest's commit, Cargo.lock was resolved against
#      the sibling checkout). Once Cargo.toml takes it from its git
#      repository or crates.io, cargo-sources.json vendors it and the build
#      uses the manifest without its library source.
#   1. Regenerate cargo-sources.json from Cargo.lock with
#      flatpak-cargo-generator.py from flatpak-builder-tools at the commit
#      pinned below (fetched once into _flatpak/), or with the generator
#      given by --generator (--keep-sources: use the existing file). Only
#      Cargo.lock: the plugin workspaces (plugins/ and the plugin host's
#      test plugins) have lockfiles of their own and are never built in
#      the Flatpak, which installs plugins only as signed bundles.
#   2. Check that flatpak-builder and the runtime, SDK and SDK extensions
#      named in the manifest are installed; --install-missing-from installs
#      the missing ones without updating installed ones, the Rust SDK
#      extension at the commit pinned below (unless --install-deps-from is
#      given, which lets flatpak-builder install them and update installed
#      ones).
#   3. Build with flatpak-builder (build directory, cache and a local
#      repository all in _flatpak/) and install the app into the user
#      installation; optionally write a single-file bundle and run Flathub's
#      linter.
#
# --release VERSION builds a release bundle as the Flatpak repository's
# release contract requires (docs/releasing.md): branch stable, the bundle
# io.github.kontofux.Kontofux-VERSION-x86_64.flatpak with the repository's
# address and public key, nothing installed. It refuses to start unless the
# tree's version is VERSION, the project's plugin key is built in
# (release.py check --release), the public key build-aux/flatpak/kontofux.gpg
# exists and the FinTS product registration (fints-product-id, see
# docs/building.md) does, and checks the built metainfo's newest release.
#
# The script never starts Kontofux, so the app's data in
# ~/.var/app/io.github.kontofux.Kontofux is never read or written.
# Network access is needed to fetch flatpak-builder-tools and the sources
# (crates, checked against their checksums, and the kontofux-fints library
# at its pinned commit); the build itself runs offline.

set -euo pipefail

readonly APP_ID="io.github.kontofux.Kontofux"

# The flatpak-builder-tools commit whose flatpak-cargo-generator.py generates
# cargo-sources.json, so the same Cargo.lock always gives the same sources,
# locally and in CI (.github/workflows/ci.yml runs this script).
# MAINTAINER: raise it deliberately: review the changes in
# https://github.com/flatpak/flatpak-builder-tools/commits/master/cargo
# since the current pin, then enter the full 40-character commit id, e.g.
# the one printed by
#   git ls-remote https://github.com/flatpak/flatpak-builder-tools.git refs/heads/master
readonly FLATPAK_BUILDER_TOOLS_COMMIT="9d86d336a39b9af38b86f114b6ce5820fe260f91"
readonly FLATPAK_BUILDER_TOOLS_URL="https://github.com/flatpak/flatpak-builder-tools.git"

# The Rust SDK extension the manifest names, as --install-missing-from (CI)
# installs it: pinned to one commit of its branch for x86_64, so a new Rust
# release on Flathub can't change a build unnoticed. The branch is the
# freedesktop SDK version the GNOME SDK names (GNOME 50: 25.08); when the
# runtime moves to another one, the build stops until both are raised.
# MAINTAINER: raise it deliberately, to the "Commit:" that
#   flatpak remote-info flathub runtime/org.freedesktop.Sdk.Extension.rust-stable/x86_64/25.08
# prints (add --system or --user for the installation whose flathub remote
# to ask). Flathub keeps only recent commits of a branch: once this one is
# pruned, installing it fails and says so; pin the current one then.
readonly RUST_EXTENSION="org.freedesktop.Sdk.Extension.rust-stable"
readonly RUST_EXTENSION_ARCH="x86_64"
readonly RUST_EXTENSION_BRANCH="25.08"
readonly RUST_EXTENSION_COMMIT="09784a9989ae5a7fda6a2280033ca9aa32aac6907961da8b18be4590dd261507"

# Everything this script creates (besides cargo-sources.json) lives here; it
# is not committed and the manifest doesn't copy it into the build.
readonly OUT_DIR="_flatpak"
readonly BUILD_DIR="$OUT_DIR/build"
readonly STATE_DIR="$OUT_DIR/state"
readonly REPO_DIR="$OUT_DIR/repo"
readonly TOOLS_DIR="$OUT_DIR/flatpak-builder-tools"
readonly BUNDLE="$OUT_DIR/$APP_ID.flatpak"
readonly FLATHUB_REPO_FILE="https://dl.flathub.org/repo/flathub.flatpakrepo"

# The release contract of the Flatpak repository Kontofux is published in
# (https://github.com/kontofux/kontofux.github.io, README.md, "The release
# contract"): the branch, the architecture, the address of the OSTree
# repository the installed app updates from, and a byte-identical copy of
# that repository's public key, without which Flatpak would add the update
# remote with signature checks switched off.
readonly RELEASE_BRANCH="stable"
readonly RELEASE_ARCH="x86_64"
readonly RELEASE_REPO_URL="https://kontofux.github.io/flatpak/repo/"
readonly RELEASE_PUBLIC_KEY="build-aux/flatpak/kontofux.gpg"
# Read by the build (crates/kontofux-banking-fints/build.rs), never here:
# the script only checks that it is there.
readonly PRODUCT_ID_FILE="fints-product-id"

usage() {
    cat <<EOF
Usage: $0 [OPTION…]

Builds the Kontofux Flatpak and installs it into your user installation.

  --install-deps-from REMOTE  let flatpak-builder install the runtime, SDK and
                              SDK extensions from REMOTE (e.g. flathub) into
                              the installation used, and update installed
                              ones; REMOTE must be configured there (flatpak
                              remotes --user, or --system)
  --install-missing-from REMOTE
                              install only the missing runtime, SDK and SDK
                              extensions from REMOTE and update none, as in
                              CI, whose container has the SDK it was built
                              with and can't update it in place
  --no-install                only build and export to $REPO_DIR
  --system                    use the system installation instead of the
                              user's (runtimes, SDK, installing the app), as in
                              CI's container, which has the GNOME SDK there
  --disable-rofiles-fuse      build without rofiles-fuse (flatpak-builder's
                              option of the same name), for containers, which
                              can't mount FUSE file systems, as in CI;
                              flatpak-builder then copies its build cache
                              instead of hard-linking it
  --bundle                    also write the single-file bundle $BUNDLE
  --release VERSION           build the release bundle of VERSION (X.Y.Z) as
                              the Flatpak repository's release contract
                              requires: branch $RELEASE_BRANCH, the repository's
                              address and public key ($RELEASE_PUBLIC_KEY),
                              written to
                              $OUT_DIR/$APP_ID-VERSION-$RELEASE_ARCH.flatpak;
                              needs $PRODUCT_ID_FILE, installs nothing
  --lint                      also run Flathub's linter on the manifest and
                              the built repository (needs flatpak-builder-lint
                              or the org.flatpak.Builder Flatpak)
  --sources-only              only regenerate cargo-sources.json
  --keep-sources              build with the existing cargo-sources.json
                              instead of regenerating it (CI generates it in
                              a separate job, where the generator's Python
                              modules are available)
  --generator PATH            use this flatpak-cargo-generator.py instead of
                              the pinned one (default: \$FLATPAK_CARGO_GENERATOR)
  -h, --help                  show this help

Environment: PYTHON (default python3) runs the generator; it needs the Python
modules aiohttp and tomlkit (older generators: toml).
EOF
}

die() {
    printf '%s: %s\n' "$(basename "$0")" "$*" >&2
    exit 1
}

generator="${FLATPAK_CARGO_GENERATOR:-}"
python="${PYTHON:-python3}"
deps_remote=""
missing_remote=""
installation=--user
rofiles_fuse=true
install=true
bundle=false
lint=false
sources_only=false
keep_sources=false
release_version=""
while [ $# -gt 0 ]; do
    case "$1" in
        --generator)
            [ $# -ge 2 ] || die "--generator needs a path"
            generator="$2"
            shift 2
            ;;
        --install-deps-from)
            [ $# -ge 2 ] || die "--install-deps-from needs a remote name"
            deps_remote="$2"
            shift 2
            ;;
        --install-missing-from)
            [ $# -ge 2 ] || die "--install-missing-from needs a remote name"
            missing_remote="$2"
            shift 2
            ;;
        --no-install)
            install=false
            shift
            ;;
        --system)
            installation=--system
            shift
            ;;
        --disable-rofiles-fuse)
            rofiles_fuse=false
            shift
            ;;
        --bundle)
            bundle=true
            shift
            ;;
        --release)
            [ $# -ge 2 ] || die "--release needs a version"
            release_version="$2"
            shift 2
            ;;
        --lint)
            lint=true
            shift
            ;;
        --sources-only)
            sources_only=true
            shift
            ;;
        --keep-sources)
            keep_sources=true
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            printf '%s: unknown option: %s\n' "$(basename "$0")" "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

# Work from the repository root (two levels above this script), where the
# manifest, Cargo.lock and cargo-sources.json live.
cd "$(dirname "$(readlink -f "$0")")/../.."
readonly manifest="$APP_ID.json"
[ -f "$manifest" ] || die "$manifest not found in $(pwd)"
[ -f Cargo.lock ] || die "Cargo.lock not found in $(pwd)"

# --- prerequisites -----------------------------------------------------------
# All checked before anything is downloaded or built.
command -v "$python" >/dev/null || die "$python is needed (or set PYTHON)"
[ -z "$deps_remote" ] || [ -z "$missing_remote" ] \
    || die "--install-deps-from and --install-missing-from exclude each other"
if [ -n "$release_version" ]; then
    $sources_only && die "--release and --sources-only exclude each other"
    [[ "$release_version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] \
        || die "--release: $release_version is no version X.Y.Z (numbers without leading zeros)"
    "$python" -I build-aux/release.py check --release --tag "v$release_version" >/dev/null \
        || die "--release: the tree is not release $release_version (see above)"
    [ -s "$RELEASE_PUBLIC_KEY" ] \
        || die "--release: $RELEASE_PUBLIC_KEY is missing; a release bundle needs the Flatpak repository's public key (docs/releasing.md)"
    [ -s "$PRODUCT_ID_FILE" ] \
        || die "--release: $PRODUCT_ID_FILE is missing or empty; a release must have the FinTS product registration (docs/building.md)"
    install=false
    bundle=true
fi
if $keep_sources; then
    $sources_only && die "--keep-sources and --sources-only exclude each other"
    [ -f cargo-sources.json ] || die "--keep-sources: cargo-sources.json not found (generate it with --sources-only)"
else
    # -I: don't import modules from the current directory or the user site.
    "$python" -I -c 'import aiohttp' 2>/dev/null \
        || die "the Python module aiohttp is missing (Debian/Ubuntu: sudo apt install python3-aiohttp; Fedora: python3-aiohttp; Arch: python-aiohttp)"
    "$python" -I -c 'import tomlkit' 2>/dev/null || "$python" -I -c 'import toml' 2>/dev/null \
        || die "the Python module tomlkit is missing (Debian/Ubuntu: sudo apt install python3-tomlkit; Fedora: python3-tomlkit; Arch: python-tomlkit)"
    if [ -n "$generator" ]; then
        [ -f "$generator" ] || die "flatpak-cargo-generator.py not found: $generator"
    else
        [[ "$FLATPAK_BUILDER_TOOLS_COMMIT" =~ ^[0-9a-f]{40}$ ]] \
            || die "FLATPAK_BUILDER_TOOLS_COMMIT must be a full 40-character commit id"
        command -v git >/dev/null || die "git is needed to fetch flatpak-builder-tools"
    fi
fi

# Where the library comes from is Cargo.toml's to say (one place): the
# sibling checkout needs the manifest's library source, a git repository or
# crates.io doesn't (cargo-sources.json vendors it), and the build then uses
# the manifest without that source.
sibling=0
"$python" -I build-aux/flatpak/kontofux-fints-source.py --sibling Cargo.toml || sibling=$?
case "$sibling" in
    0) library_is_sibling=true ;;
    1) library_is_sibling=false ;;
    *) die "could not read Cargo.toml" ;;
esac

if ! $sources_only && $library_is_sibling; then
    # The library the Flatpak builds: the manifest's commit, which must be
    # the one Cargo.lock was resolved against.
    library_source="$("$python" -I build-aux/flatpak/kontofux-fints-source.py "$manifest")" || exit 1
    read -r _ library_commit <<<"$library_source"
    if [ -d ../kontofux-fints/.git ] && command -v git >/dev/null; then
        sibling_commit="$(git -C ../kontofux-fints rev-parse -q --verify HEAD 2>/dev/null || true)"
        [ "$sibling_commit" = "$library_commit" ] || {
            echo "warning: ../kontofux-fints is at ${sibling_commit:-an unknown commit}, the manifest builds $library_commit;"
            echo "         if the library's dependencies differ between them, the offline build fails (Cargo.lock)."
        } >&2
    fi
fi

if ! $sources_only; then
    command -v flatpak >/dev/null || die "flatpak is not installed"
    if [ -n "$release_version" ]; then
        [ "$(flatpak --default-arch)" = "$RELEASE_ARCH" ] \
            || die "--release builds the $RELEASE_ARCH bundle, on an $RELEASE_ARCH machine"
    fi
    if command -v flatpak-builder >/dev/null; then
        builder=(flatpak-builder)
    elif flatpak info org.flatpak.Builder >/dev/null 2>&1; then
        builder=(flatpak run org.flatpak.Builder)
    else
        die "flatpak-builder is not installed (Debian/Ubuntu: sudo apt install flatpak-builder; or: flatpak install flathub org.flatpak.Builder)"
    fi
    if $lint; then
        if command -v flatpak-builder-lint >/dev/null; then
            linter=(flatpak-builder-lint)
        elif flatpak info org.flatpak.Builder >/dev/null 2>&1; then
            linter=(flatpak run --command=flatpak-builder-lint org.flatpak.Builder)
        else
            die "--lint needs flatpak-builder-lint: flatpak install flathub org.flatpak.Builder"
        fi
    fi
fi

mkdir -p "$OUT_DIR"

# --- 1. cargo-sources.json ---------------------------------------------------
# Fetches exactly the pinned commit into TOOLS_DIR, or reuses a checkout of
# it without any modified, added or ignored file.
pinned_checkout_is_clean() {
    local status
    [ -d "$TOOLS_DIR/.git" ] || return 1
    [ "$(git -C "$TOOLS_DIR" rev-parse -q --verify HEAD 2>/dev/null)" = "$FLATPAK_BUILDER_TOOLS_COMMIT" ] || return 1
    status="$(git -C "$TOOLS_DIR" status --porcelain --untracked-files=all --ignored 2>/dev/null)" || return 1
    [ -z "$status" ]
}

fetch_pinned_generator() {
    if pinned_checkout_is_clean; then
        return
    fi
    echo "Fetching flatpak-builder-tools $FLATPAK_BUILDER_TOOLS_COMMIT …"
    rm -rf "$TOOLS_DIR"
    git init -q "$TOOLS_DIR"
    git -C "$TOOLS_DIR" fetch -q --depth 1 "$FLATPAK_BUILDER_TOOLS_URL" "$FLATPAK_BUILDER_TOOLS_COMMIT" \
        || die "could not fetch flatpak-builder-tools commit $FLATPAK_BUILDER_TOOLS_COMMIT"
    git -C "$TOOLS_DIR" -c advice.detachedHead=false checkout -q FETCH_HEAD
    [ "$(git -C "$TOOLS_DIR" rev-parse HEAD)" = "$FLATPAK_BUILDER_TOOLS_COMMIT" ] \
        || die "fetched flatpak-builder-tools is not commit $FLATPAK_BUILDER_TOOLS_COMMIT"
}

if ! $keep_sources; then
    if [ -z "$generator" ]; then
        fetch_pinned_generator
        generator="$TOOLS_DIR/cargo/flatpak-cargo-generator.py"
        [ -f "$generator" ] || die "$generator not found in the pinned flatpak-builder-tools"
    fi
    echo "Generating cargo-sources.json from Cargo.lock …"
    # Written to OUT_DIR first, so a failed run leaves the previous
    # cargo-sources.json untouched instead of a partial one.
    "$python" -I "$generator" Cargo.lock -o "$OUT_DIR/cargo-sources.json.new"
    mv -f "$OUT_DIR/cargo-sources.json.new" cargo-sources.json
fi

if $sources_only; then
    exit 0
fi

# --- 2. runtimes -------------------------------------------------------------
# runtime, SDK and SDK extensions as "name//branch" lines, read from the
# manifest. The extensions' branch is the freedesktop SDK version the GNOME
# SDK is based on (GNOME 50: 25.08), read from the installed SDK.
mapfile -t refs < <("$python" -I - "$manifest" <<'EOF'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as f:
    m = json.load(f)
print(f"{m['runtime']}//{m['runtime-version']}")
print(f"{m['sdk']}//{m['runtime-version']}")
for extension in m.get("sdk-extensions", []):
    print(extension)
EOF
)
[ ${#refs[@]} -ge 2 ] || die "could not read the runtime and SDK from $manifest"
sdk_ref="${refs[1]}"

# Prints the SDK extensions' branch, which the installed SDK names; nothing
# while the SDK isn't installed.
extension_branch() {
    local metadata
    metadata="$(flatpak info --show-metadata "$sdk_ref" 2>/dev/null)" || return 0
    printf '%s\n' "$metadata" | awk '
        /^\[/ { section = $0 }
        section == "[Extension org.freedesktop.Sdk.Extension]" && /^version *=/ { sub(/^version *= */, ""); print; exit }
    '
}

# Sets missing to the refs not installed; an extension stays without a branch
# while the SDK that names its branch is missing.
find_missing() {
    local extension_branch ref
    extension_branch="$(extension_branch)"
    missing=()
    for ref in "${refs[@]}"; do
        case "$ref" in
            *//*) ;;
            *)
                if [ -z "$extension_branch" ]; then
                    missing+=("$ref")
                    continue
                fi
                ref="$ref//$extension_branch"
                ;;
        esac
        flatpak info "$ref" >/dev/null 2>&1 || missing+=("$ref")
    done
}

# Whether the Rust SDK extension is pinned on this machine: the commit is
# x86_64's.
rust_extension_pinned() {
    [ "$(flatpak --default-arch)" = "$RUST_EXTENSION_ARCH" ]
}

# Refuses to install the Rust SDK extension ref $1 unless the pinned commit
# can be: of another branch (the SDK has moved on, and the pin with it
# must), or no longer on $missing_remote (pruned). Checked before anything
# is downloaded.
check_rust_extension_pin() {
    local branch="${1##*//}"
    [ "$branch" = "$RUST_EXTENSION_BRANCH" ] \
        || die "the SDK needs $RUST_EXTENSION//$branch, but the commit pinned in $0 is of branch $RUST_EXTENSION_BRANCH: raise RUST_EXTENSION_BRANCH and RUST_EXTENSION_COMMIT (see their comment)"
    flatpak "$installation" remote-info "--commit=$RUST_EXTENSION_COMMIT" "$missing_remote" "$1" >/dev/null \
        || die "$missing_remote no longer has commit $RUST_EXTENSION_COMMIT of $1 (Flathub keeps only recent commits): pin the current one, see RUST_EXTENSION_COMMIT in $0"
}

# Moves the Rust SDK extension ref $1, just installed from $missing_remote,
# to the pinned commit, and checks that it is there.
pin_rust_extension() {
    local ref="$1" commit
    echo "Pinning $ref to commit $RUST_EXTENSION_COMMIT …"
    flatpak "$installation" update -y --noninteractive --no-deps "--commit=$RUST_EXTENSION_COMMIT" "$ref" \
        || die "could not install commit $RUST_EXTENSION_COMMIT of $ref from $missing_remote"
    commit="$(flatpak "$installation" info --show-commit "$ref")" || die "could not read the commit of $ref"
    [ "$commit" = "$RUST_EXTENSION_COMMIT" ] \
        || die "$ref is at commit $commit, not the pinned $RUST_EXTENSION_COMMIT"
}

if [ -z "$deps_remote" ]; then
    [[ "$RUST_EXTENSION_COMMIT" =~ ^[0-9a-f]{64}$ ]] \
        || die "RUST_EXTENSION_COMMIT must be a full 64-character commit id"
    find_missing
    # `flatpak install` of refs that aren't installed never updates installed
    # ones (--no-deps: not even a runtime an extension might need), unlike
    # flatpak-builder's --install-deps-from. Two rounds: the extensions'
    # branch is known only once the SDK is installed.
    for _ in 1 2; do
        [ -n "$missing_remote" ] && [ ${#missing[@]} -gt 0 ] || break
        installable=()
        pin=""
        for ref in "${missing[@]}"; do
            [[ "$ref" == *//* ]] || continue
            installable+=("$ref")
            if [[ "$ref" == "$RUST_EXTENSION//"* ]]; then
                if rust_extension_pinned; then
                    check_rust_extension_pin "$ref"
                    pin="$ref"
                else
                    echo "note: the pinned $RUST_EXTENSION commit is $RUST_EXTENSION_ARCH's; installing the branch's newest" >&2
                fi
            fi
        done
        [ ${#installable[@]} -gt 0 ] || break
        echo "Installing from $missing_remote: ${installable[*]}"
        flatpak "$installation" install -y --noninteractive --no-deps "$missing_remote" "${installable[@]}" \
            || die "could not install ${installable[*]} from $missing_remote"
        [ -z "$pin" ] || pin_rust_extension "$pin"
        find_missing
    done
    if [ ${#missing[@]} -gt 0 ]; then
        {
            echo "Missing Flatpak runtimes/extensions:"
            printf '  %s\n' "${missing[@]}"
            echo "Install them, e.g.:  flatpak install flathub ${missing[*]}"
            echo "(an extension without a branch needs the GNOME SDK first; its branch is the SDK's freedesktop version)"
            echo "or run this script with --install-missing-from flathub."
        } >&2
        exit 1
    fi
    # An extension installed before (a local build) may be at another
    # commit: the build then differs from CI's, which is worth knowing.
    for ref in "${refs[@]}"; do
        [[ "$ref" == "$RUST_EXTENSION" ]] && rust_extension_pinned || continue
        rust_ref="$ref//$(extension_branch)"
        installed_commit="$(flatpak info --show-commit "$rust_ref" 2>/dev/null || true)"
        [ "$installed_commit" = "$RUST_EXTENSION_COMMIT" ] \
            || echo "note: $rust_ref is at commit ${installed_commit:-?}, CI builds with the pinned $RUST_EXTENSION_COMMIT" >&2
    done
fi

# --- 3. build, install, bundle, lint -----------------------------------------
# --force-clean only empties the build directory: downloads come from the
# cache in STATE_DIR.
# --sandbox: no build-args, as on Flathub.
args=("$installation" --sandbox --force-clean "--state-dir=$STATE_DIR" "--repo=$REPO_DIR")
# rofiles-fuse (a FUSE mount that keeps the build from changing the files
# hard-linked into flatpak-builder's cache) is the default; without it
# flatpak-builder copies them, which works where FUSE can't be mounted.
$rofiles_fuse || args+=(--disable-rofiles-fuse)
$install && args+=(--install)
[ -z "$release_version" ] || args+=("--default-branch=$RELEASE_BRANCH")
[ -n "$deps_remote" ] && args+=("--install-deps-from=$deps_remote")
build_manifest="$manifest"
if ! $library_is_sibling; then
    build_manifest="$OUT_DIR/$APP_ID.json"
    "$python" -I build-aux/flatpak/kontofux-fints-source.py --without-library "$manifest" "$build_manifest" \
        || die "could not write $build_manifest"
fi
echo "Building $APP_ID …"
"${builder[@]}" "${args[@]}" "$BUILD_DIR" "$build_manifest"

bundle_file="$BUNDLE"
if [ -n "$release_version" ]; then
    # The version users see is the built metainfo's newest release.
    built_version="$("$python" -I build-aux/release.py metainfo-version "$BUILD_DIR/files/share/metainfo/$APP_ID.metainfo.xml")" \
        || die "could not read the built metainfo's newest release"
    [ "$built_version" = "$release_version" ] \
        || die "the built metainfo's newest release is $built_version, not $release_version"
    # flatpak-builder never gives the repository it creates a collection ID,
    # but an older _flatpak/repo of a local build might have one.
    if grep -q '^collection-id' "$REPO_DIR/config"; then
        die "$REPO_DIR has a collection ID; the Flatpak repository has none: rm -rf $REPO_DIR and build again"
    fi
    bundle_file="$OUT_DIR/$APP_ID-$release_version-$RELEASE_ARCH.flatpak"
    echo "Writing the release bundle $bundle_file …"
    flatpak build-bundle "--runtime-repo=$FLATHUB_REPO_FILE" "--repo-url=$RELEASE_REPO_URL" \
        "--gpg-keys=$RELEASE_PUBLIC_KEY" "$REPO_DIR" "$bundle_file" "$APP_ID" "$RELEASE_BRANCH"
elif $bundle; then
    echo "Writing $BUNDLE …"
    flatpak build-bundle "--runtime-repo=$FLATHUB_REPO_FILE" "$REPO_DIR" "$BUNDLE" "$APP_ID"
fi

lint_failed=false
if $lint; then
    echo "Linting the manifest …"
    "${linter[@]}" manifest "$manifest" || lint_failed=true
    echo "Linting the repository …"
    "${linter[@]}" repo "$REPO_DIR" || lint_failed=true
fi

echo
if $install; then
    cat <<EOF
Installed $APP_ID into the ${installation#--} installation. Start it with
  flatpak run $APP_ID --dev    (separate demo data, safe for trying things out)
  flatpak run $APP_ID          (your real data in ~/.var/app/$APP_ID)
EOF
else
    echo "Built $APP_ID into $REPO_DIR (not installed)."
fi
if $bundle; then
    echo "Bundle: $bundle_file  (install elsewhere with: flatpak install --user $bundle_file)"
fi
if $lint_failed; then
    die "the linter reported problems (see above)"
fi
