#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Removes build output no build has used for a while (docs/development.md,
"Disk space").

Usage:
  trim-build-dirs.py [--days DAYS] [--dry-run]

Cargo keeps the output of every combination of dependency versions, features,
compiler and settings it ever built, under names with a hash, and never
removes any. This removes what no build has used for DAYS days (3 unless
given): compiled crates, test programs and build scripts by when cargo last
looked at their fingerprint, incremental compilation caches by when the
compiler last wrote them. Of each incremental cache in use it removes all but
the newest session: the compiler keeps the one before, too, and never reads
it again. What is removed by mistake is only built again.

It looks at cargo's build directories in target/ (also in target directories
of other names inside it) and in _build/, where meson has them, and removes
nothing else there; target/ci-tools, where development tools may be
installed, is never touched.

While cargo or the compiler runs, for whatever project, it removes nothing
and ends with status 1; a build that starts meanwhile waits for it.
--dry-run only says what would be removed.
"""

import argparse
import fcntl
import os
import re
import shutil
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUILD_DIRS = [ROOT / "target", ROOT / "_build" / "src"]
KEPT = [ROOT / "target" / "ci-tools"]
BUILD_PROGRAMS = {"cargo", "cargo-clippy", "cargo-fmt", "clippy-driver", "rustc", "rustdoc"}

DAY = 24 * 60 * 60
# The hash cargo gives each thing it builds: `libserde-0123456789abcdef.rlib`.
UNIT_RE = re.compile(r"-([0-9a-f]{16})(?:\.|$)")


class Refused(Exception):
    """Why nothing is removed."""


def profile_dirs(top):
    """Cargo's build directories in `top`: target/debug, target/release, also
    target/<platform>/debug."""
    for depth in ("*", "*/*"):
        for marker in top.glob(f"{depth}/.fingerprint"):
            directory = marker.parent
            if marker.is_dir() and not any(directory.is_relative_to(kept) for kept in KEPT):
                yield directory


def running_build():
    """The name of a build program the user has running, if any."""
    for process in Path("/proc").glob("[0-9]*"):
        try:
            if process.stat().st_uid == os.getuid():
                name = (process / "comm").read_text().strip()
                if name in BUILD_PROGRAMS:
                    return name
        except OSError:  # It has ended.
            continue
    return None


def lock(directory):
    """Takes the lock cargo holds while it builds in `directory`."""
    file = open(directory / ".cargo-lock", "a", encoding="utf-8")
    try:
        fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        file.close()
        raise Refused(f"cargo is building in {directory}") from None
    return file


def newest(path, times):
    """The latest of the `times` of `path` and everything in it."""
    latest = times(path.lstat())
    if path.is_dir() and not path.is_symlink():
        for entry in path.iterdir():
            latest = max(latest, newest(entry, times))
    return latest


def last_read(status):
    """When a file was last read (to the day, with the usual mount option
    `relatime`) or written."""
    return max(status.st_atime, status.st_mtime)


def last_written(status):
    return status.st_mtime


def unused(directory, since):
    """What no build has used `since` (seconds of the epoch) in `directory`."""
    used = set()
    for unit in (directory / ".fingerprint").iterdir():
        match = UNIT_RE.search(unit.name)
        # Only its files: listing a directory, as here, counts as reading it.
        files = [file.lstat() for file in unit.iterdir()] if unit.is_dir() else []
        if match and any(last_read(status) >= since for status in files):
            used.add(match[1])
    for part in (".fingerprint", "build", "deps", "examples"):
        if (directory / part).is_dir():
            for path in (directory / part).iterdir():
                match = UNIT_RE.search(path.name)
                if match and match[1] not in used:
                    yield path
    if (directory / "incremental").is_dir():
        for cache in (directory / "incremental").iterdir():
            if newest(cache, last_written) < since:
                yield cache
            else:
                yield from old_sessions(cache)


def old_sessions(cache):
    """The sessions of an incremental `cache` before its newest complete one:
    `s-<time>-<number>-<hash>`, one that was never completed `…-working`, each
    with a lock file `s-<time>-<number>.lock`."""
    sessions = [path for path in cache.glob("s-*") if path.is_dir()]
    complete = [path for path in sessions if not path.name.endswith("-working")]
    if not complete:
        return
    current = max(complete, key=lambda path: path.lstat().st_mtime)
    yield from (path for path in sessions if path != current)
    yield from (path for path in cache.glob("s-*.lock") if not current.name.startswith(f"{path.stem}-"))


def disk_space(directory):
    """The bytes the files in `directory` take, each once however many names
    it has."""
    files = {}
    for parent, _, names in os.walk(directory):
        for name in names:
            status = os.lstat(os.path.join(parent, name))
            files[status.st_dev, status.st_ino] = status.st_blocks * 512
    return sum(files.values())


def trim(directory, since, dry_run):
    """Removes what [`unused`] finds and prints how much there was before."""
    if os.statvfs(directory).f_flag & os.ST_NOATIME:
        raise Refused(f"{directory} is mounted with noatime: nobody knows what was used when")
    with lock(directory):
        before = disk_space(directory)
        paths = list(unused(directory, since))
        name = directory.relative_to(ROOT)
        if dry_run:
            print(f"{name}: {before / 1e9:.1f} GB, would remove {len(paths)} files and directories")
            for path in paths:
                print(f"  {path.relative_to(directory)}")
            return
        for path in paths:
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path)
            else:
                path.unlink()
        print(f"{name}: {before / 1e9:.1f} GB -> {disk_space(directory) / 1e9:.1f} GB")


def main():
    parser = argparse.ArgumentParser(description="Removes build output no build has used for a while.")
    parser.add_argument("--days", type=float, default=3, help="how long it is kept after its last use (default: 3)")
    parser.add_argument("--dry-run", action="store_true", help="only say what would be removed")
    arguments = parser.parse_args()
    if not 1 <= arguments.days <= 3650:
        # File systems record the last use to the day only.
        parser.error("--days must be between 1 and 3650")
    if program := running_build():
        raise Refused(f"{program} is running")
    for top in BUILD_DIRS:
        for directory in profile_dirs(top):
            trim(directory, time.time() - arguments.days * DAY, arguments.dry_run)


if __name__ == "__main__":
    try:
        main()
    except (Refused, OSError) as error:
        print(f"trim-build-dirs: {error}; nothing more was removed", file=sys.stderr)
        sys.exit(1)
