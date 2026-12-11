#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Makes the font Kontofux shows IBANs in (docs/development.md, "The IBAN font").

Usage:
  build.py [--archive FILE]          writes the font and its licence text
  build.py --check [--archive FILE]  checks that the committed ones are
                                     what this script makes

The font is Adwaita Mono Regular reduced to what an IBAN is made of, A-Z
and 0-9, plus a wide form of each: the same glyph with GAP more room on its
right. The OpenType feature ss01 (stylistic set 1) swaps a character for
its wide form; crates/kontofux-gnome/src/iban_text.rs turns it on for every
fourth character of an IBAN. So the blocks of an IBAN are apart without a
space in its text.

The source is the adwaita-fonts release pinned below, downloaded unless
--archive names a copy of it (checked against the same SHA-256). The output
depends on nothing else: no dates, no paths. Needs fontTools
(requirements.txt); building Kontofux itself needs neither this script nor
fontTools, the font is committed.

Adwaita Mono is under the SIL Open Font License 1.1 without a reserved font
name. The licence asks of a modified version that it stays under the same
licence and that every copy carries the copyright notices and the licence:
the notices are in the font's name table and, with the whole licence, in
the text file written (and installed) next to it. The font has a name of
its own, so it never stands in for an installed Adwaita Mono or the other
way round.
"""

import argparse
import copy
import hashlib
import io
import sys
import tarfile
import urllib.request
from pathlib import Path

from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.subset import Options, Subsetter
from fontTools.ttLib import TTFont

# To raise: take the checksum from the release's .sha256sum file there.
RELEASE = "50.0"
URL = f"https://download.gnome.org/sources/adwaita-fonts/50/adwaita-fonts-{RELEASE}.tar.xz"
SHA256 = "4c927fbfeec1c503801ba510c2c94e0054c82c522cf7ba0d3be5d4d41fcf5c86"
SOURCE_FONT = f"adwaita-fonts-{RELEASE}/mono/AdwaitaMono-Regular.ttf"
SOURCE_LICENCE = f"adwaita-fonts-{RELEASE}/LICENSE"

CHARACTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"

# iban_font.rs (FAMILY) names the font by this.
FAMILY = "Kontofux IBAN"
VERSION = "1.000"
COPYRIGHT = "Copyright (c) 2026, The Kontofux contributors"

# The gap after a block, in font units (1000 to the font size; a character
# is 600 wide): between half and two thirds of a character.
GAP = 340

# The line metrics, in font units: exactly those of Adwaita Sans, GNOME's
# interface font, so that a line of text is as tall with an IBAN as without.
# (Cantarell, the one before it, has 983 and 217: the same pixels at the
# usual sizes.) Adwaita Mono's own, 965 and 285, would make lines taller.
ASCENT = 969
DESCENT = 241

ROOT = Path(__file__).resolve().parent.parent.parent
FONTS = ROOT / "crates/kontofux-gnome/resources/fonts"
FONT_FILE = FONTS / "KontofuxIBAN-Regular.ttf"
LICENCE_FILE = FONTS / "KontofuxIBAN-LICENSE.txt"


def release_archive(path):
    """The pinned release's bytes, from `path` or the download server."""
    if path:
        data = path.read_bytes()
    else:
        with urllib.request.urlopen(URL, timeout=60) as response:
            data = response.read()
    digest = hashlib.sha256(data).hexdigest()
    if digest != SHA256:
        sys.exit(f"{path or URL}: SHA-256 {digest}, expected {SHA256}")
    return data


def member(archive, name):
    """The contents of the file `name` in the tar file `archive`."""
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:xz") as tar:
        return tar.extractfile(name).read()


def reduced(data):
    """The font of `data` with only CHARACTERS and the glyph for characters
    it lacks, without hinting instructions and layout features."""
    font = TTFont(io.BytesIO(data), recalcTimestamp=False)
    options = Options()
    options.hinting = False
    options.layout_features = []
    options.notdef_outline = True
    options.glyph_names = False
    options.drop_tables += ["DSIG", "GDEF", "GPOS", "GSUB", "gasp"]
    subsetter = Subsetter(options)
    subsetter.populate(text=CHARACTERS)
    subsetter.subset(font)
    return font


def add_wide_forms(font):
    """Adds a wide form of every character, and the feature ss01 for them."""
    cmap = font.getBestCmap()
    normal = [cmap[ord(character)] for character in CHARACTERS]
    wide = [f"{name}.wide" for name in normal]
    glyphs = font["glyf"]
    for name, wide_name in zip(normal, wide, strict=True):
        glyph = glyphs[name]
        if glyph.isComposite():
            sys.exit(f"{name} is made of other glyphs: copying it needs care")
        glyphs[wide_name] = copy.deepcopy(glyph)
        advance, left_bearing = font["hmtx"][name]
        font["hmtx"][wide_name] = (advance + GAP, left_bearing)
    addOpenTypeFeaturesFromString(
        font,
        f"feature ss01 {{ sub [{' '.join(normal)}] by [{' '.join(wide)}]; }} ss01;",
        tables=["GSUB"],
    )


def set_metrics(font):
    """Sets the line metrics, in all three places programs read them from."""
    hhea, os2 = font["hhea"], font["OS/2"]
    hhea.ascent, hhea.descent, hhea.lineGap = ASCENT, -DESCENT, 0
    os2.sTypoAscender, os2.sTypoDescender, os2.sTypoLineGap = ASCENT, -DESCENT, 0
    os2.usWinAscent, os2.usWinDescent = ASCENT, DESCENT
    # With the wide forms the font isn't fixed-width any more.
    font["post"].isFixedPitch = 0
    os2.panose.bProportion = 0
    os2.recalcAvgCharWidth(font)


def set_names(font, notices):
    """Replaces the font's names by its own, with the copyright `notices`."""
    names = font["name"]
    names.names = []
    postscript = FAMILY.replace(" ", "")
    for name_id, text in {
        0: "\n".join(notices),
        1: FAMILY,
        2: "Regular",
        3: f"{VERSION};{postscript}-Regular",
        4: FAMILY,
        5: f"Version {VERSION}",
        6: f"{postscript}-Regular",
        10: f"The letters and digits of IBANs, for Kontofux: derived from Adwaita Mono Regular (adwaita-fonts {RELEASE}).",
        13: "This Font Software is licensed under the SIL Open Font License, Version 1.1.",
        14: "https://openfontlicense.org",
    }.items():
        names.setName(text, name_id, 3, 1, 0x409)
    font["head"].fontRevision = float(VERSION)


def build(archive):
    """The font's and its licence file's bytes, from the release."""
    licence = member(archive, SOURCE_LICENCE).decode("utf-8")
    upstream = licence.split("\n\n", 1)[0].splitlines()
    if not upstream or not all(line.startswith("Copyright (c) ") for line in upstream):
        sys.exit(f"{SOURCE_LICENCE} does not start with its copyright notices")
    font = reduced(member(archive, SOURCE_FONT))
    add_wide_forms(font)
    set_metrics(font)
    set_names(font, [COPYRIGHT, *upstream])
    output = io.BytesIO()
    font.save(output)
    return output.getvalue(), f"{COPYRIGHT}\n{licence}".encode("utf-8")


def main():
    parser = argparse.ArgumentParser(description="Makes the font Kontofux shows IBANs in.")
    parser.add_argument("--archive", type=Path, help="a copy of the release instead of downloading it")
    parser.add_argument("--check", action="store_true", help="compare with the committed files, write nothing")
    arguments = parser.parse_args()

    font, licence = build(release_archive(arguments.archive))
    for path, data in ((FONT_FILE, font), (LICENCE_FILE, licence)):
        if not arguments.check:
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(data)
            print(f"{path.relative_to(ROOT)}: {len(data)} bytes")
        elif not path.is_file() or path.read_bytes() != data:
            sys.exit(f"{path.relative_to(ROOT)} is not what this script makes")


if __name__ == "__main__":
    main()
