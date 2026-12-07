#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Where builds from a clean checkout get the kontofux-fints library.

Cargo.toml's [workspace.dependencies] is the one place that says where the
library comes from: the sibling checkout ../kontofux-fints (path
dependencies) for now, or its git repository or crates.io later. Only while
it is the sibling checkout do the Flatpak (build-aux/flatpak/build.sh) and
CI (build-aux/fetch-kontofux-fints.sh) need the manifest's git source with
dest "kontofux-fints", which pins the library's revision; otherwise Cargo.lock
pins it and flatpak-cargo-generator vendors it like any other crate.

Usage:
  kontofux-fints-source.py MANIFEST
      prints the manifest's git URL and commit of the library ("URL COMMIT"
      on one line); fails unless the commit is a full commit id
  kontofux-fints-source.py --sibling CARGO_TOML
      exits 0 if Cargo.toml takes the library from ../kontofux-fints, 1 if not
  kontofux-fints-source.py --without-library MANIFEST OUTPUT
      writes MANIFEST without the library's source to OUTPUT (a file in a
      directory one level below MANIFEST's: relative paths are adjusted)
"""

import json
import re
import sys
import tomllib
from pathlib import PurePosixPath

LIBRARY_DEST = "kontofux-fints"
LIBRARY_PREFIX = "kontofux-fints"
SIBLING = PurePosixPath("..") / LIBRARY_DEST


def is_library_source(source):
    return isinstance(source, dict) and source.get("dest") == LIBRARY_DEST


def library_source(manifest):
    """The manifest's source whose dest is the library's directory."""
    for module in manifest.get("modules", []):
        for source in module.get("sources", []):
            if is_library_source(source):
                return source
    return None


def uses_sibling(cargo_toml):
    """Whether any of the library's crates is a path dependency into
    ../kontofux-fints."""
    dependencies = cargo_toml.get("workspace", {}).get("dependencies", {})
    for name, spec in dependencies.items():
        if not name.startswith(LIBRARY_PREFIX) or not isinstance(spec, dict) or "path" not in spec:
            continue
        path = PurePosixPath(spec["path"])
        if path == SIBLING or SIBLING in path.parents:
            return True
    return False


def without_library(manifest):
    """The manifest without the library's source, its relative paths
    pointing one directory up."""
    up = lambda path: str(PurePosixPath("..") / path)  # noqa: E731
    for module in manifest.get("modules", []):
        sources = []
        for source in module.get("sources", []):
            if is_library_source(source):
                continue
            if isinstance(source, str):
                source = up(source)
            elif isinstance(source, dict) and "path" in source:
                source = dict(source, path=up(source["path"]))
            sources.append(source)
        module["sources"] = sources
    return manifest


def print_source(manifest_path):
    with open(manifest_path, encoding="utf-8") as f:
        manifest = json.load(f)
    source = library_source(manifest)
    if source is None or source.get("type") != "git":
        sys.exit(f"{manifest_path}: no git source with dest {LIBRARY_DEST!r}")
    url, commit = source.get("url", ""), source.get("commit", "")
    if not url.startswith("https://") or not re.fullmatch(r"[0-9a-f]{40}", commit):
        sys.exit(
            f"{manifest_path}: the kontofux-fints source needs an https git URL "
            f"and a full 40-character commit, not url {url!r}, commit {commit!r}: "
            "the library commit Cargo.lock was resolved against "
            "(docs/building.md, \"Flatpak\")"
        )
    print(url, commit)


def fail(message):
    print(f"{sys.argv[0]}: {message}", file=sys.stderr)
    sys.exit(2)


def main():
    try:
        run(sys.argv[1:])
    except (OSError, ValueError) as e:  # TOML and JSON errors are ValueErrors
        fail(e)


def run(args):
    usage = __doc__.split("Usage:")[1]
    if len(args) == 1 and not args[0].startswith("-"):
        print_source(args[0])
    elif len(args) == 2 and args[0] == "--sibling":
        with open(args[1], "rb") as f:
            sys.exit(0 if uses_sibling(tomllib.load(f)) else 1)
    elif len(args) == 3 and args[0] == "--without-library":
        with open(args[1], encoding="utf-8") as f:
            manifest = json.load(f)
        with open(args[2], "w", encoding="utf-8") as f:
            json.dump(without_library(manifest), f, indent=4)
            f.write("\n")
    else:
        fail(f"usage:{usage}")


if __name__ == "__main__":
    main()
