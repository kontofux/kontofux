#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The release version and its statements (docs/releasing.md).

Usage:
  release.py check [--tag TAG]
      checks that every statement of the version agrees and prints it:
      Cargo.toml's [workspace.package] version, meson.build's project
      version, the newest release of the metainfo and a non-empty section of
      CHANGELOG.md; with --tag also that TAG is vX.Y.Z of that version
  release.py notes VERSION
      prints CHANGELOG.md's section of VERSION without its heading (the
      release notes)
  release.py metainfo-version FILE
      prints the newest release X.Y.Z of an AppStream metainfo file (the
      built one, or the source apps/gnome/data/*.metainfo.xml.in)

Paths are relative to the repository root (the directory above this
script). Exit status 1 and a message on stderr if anything disagrees.
"""

import re
import sys
import tomllib
import xml.etree.ElementTree as ElementTree
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
METAINFO = Path("apps/gnome/data/io.github.kontofux.Kontofux.metainfo.xml.in")

# X.Y.Z without leading zeros or suffix, as the Flatpak repository's release
# contract requires of the tag.
VERSION_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
MESON_VERSION_RE = re.compile(r"^\s*version:\s*'([^']*)'", re.MULTILINE)
# The end of a section: the next heading of the same or a higher level, or
# the link reference definitions at the end of the file.
SECTION_END_RE = re.compile(r"^(#{1,2} |\[[^\]]+\]: )")


class ReleaseError(Exception):
    """A statement of the version is missing or disagrees."""


def parse_version(text):
    """The version as a tuple of numbers; ReleaseError unless it is X.Y.Z."""
    match = VERSION_RE.match(text)
    if not match:
        raise ReleaseError(f"{text!r} is no version X.Y.Z (numbers without leading zeros)")
    return tuple(int(part) for part in match.groups())


def cargo_version(text):
    """Cargo.toml's [workspace.package] version."""
    try:
        version = tomllib.loads(text)["workspace"]["package"]["version"]
    except (tomllib.TOMLDecodeError, KeyError, TypeError) as error:
        raise ReleaseError(f"Cargo.toml has no [workspace.package] version: {error}") from error
    if not isinstance(version, str):
        raise ReleaseError("Cargo.toml's [workspace.package] version is no string")
    return version


def meson_version(text):
    """meson.build's project version (the first `version:` line)."""
    match = MESON_VERSION_RE.search(text)
    if not match:
        raise ReleaseError("meson.build has no project version")
    return match.group(1)


def newest_release(metainfo):
    """The newest release X.Y.Z of a metainfo document (its bytes)."""
    try:
        root = ElementTree.fromstring(metainfo)
    except ElementTree.ParseError as error:
        raise ReleaseError(f"the metainfo is not valid XML: {error}") from error
    versions = []
    for release in root.iterfind("./releases/release"):
        version = release.get("version", "")
        if VERSION_RE.match(version):
            versions.append(version)
    if not versions:
        raise ReleaseError("the metainfo names no release X.Y.Z")
    return max(versions, key=parse_version)


def changelog_notes(text, version):
    """The body of CHANGELOG.md's `## [VERSION]` section, without blank
    lines at its start and end; ReleaseError if it is missing or empty."""
    heading = f"## [{version}]"
    lines = text.splitlines()
    starts = [i for i, line in enumerate(lines) if line == heading or line.startswith(heading + " ")]
    if len(starts) != 1:
        raise ReleaseError(f"CHANGELOG.md has {len(starts)} sections {heading}, expected one")
    body = []
    for line in lines[starts[0] + 1 :]:
        if SECTION_END_RE.match(line):
            break
        body.append(line)
    notes = "\n".join(body).strip("\n")
    if not notes.strip():
        raise ReleaseError(f"CHANGELOG.md's section {heading} is empty")
    return notes + "\n"


def check(root, tag=None):
    """Checks the statements of the version in the tree at `root` (and the
    tag, if given) and returns the version."""
    version = cargo_version((root / "Cargo.toml").read_text(encoding="utf-8"))
    parse_version(version)
    statements = {
        "meson.build": meson_version((root / "meson.build").read_text(encoding="utf-8")),
        "the metainfo's newest release": newest_release((root / METAINFO).read_bytes()),
    }
    for where, stated in statements.items():
        if stated != version:
            raise ReleaseError(f"{where} says {stated}, Cargo.toml {version}")
    changelog_notes((root / "CHANGELOG.md").read_text(encoding="utf-8"), version)
    if tag is not None and tag != f"v{version}":
        raise ReleaseError(f"the tag {tag} is not v{version}, the version of the tree")
    return version


def main(argv):
    try:
        match argv:
            case ["check"]:
                print(check(ROOT))
            case ["check", "--tag", tag]:
                print(check(ROOT, tag))
            case ["notes", version]:
                parse_version(version)
                sys.stdout.write(changelog_notes((ROOT / "CHANGELOG.md").read_text(encoding="utf-8"), version))
            case ["metainfo-version", path]:
                print(newest_release(Path(path).read_bytes()))
            case _:
                print(__doc__.strip(), file=sys.stderr)
                return 2
    except (ReleaseError, OSError, UnicodeDecodeError) as error:
        print(f"release.py: error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
