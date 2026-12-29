#!/usr/bin/env python3
"""Rebuild assets/fonts/lucide/lucide.ttf with the icons crates/ui/src/icon.rs lists.

Usage: scripts/icon-font.py <lucide-static package folder>

Get the folder with `npm pack lucide-static@1.81.0` (the version the phone's
lucide_icons_flutter ships) and unpack it. Needs fonttools.
"""
import json
import pathlib
import re
import sys

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables._g_l_y_f import Glyph

if len(sys.argv) != 2:
    sys.exit(__doc__)
root = pathlib.Path(__file__).resolve().parent.parent
pkg = pathlib.Path(sys.argv[1])
codepoints = json.loads((pkg / "font/codepoints.json").read_text())
listed = re.findall(
    r"^    (\w+) = '\\u\{([0-9a-f]+)\}', // (\S+)$",
    (root / "crates/ui/src/icon.rs").read_text(),
    re.M,
)
if not listed:
    sys.exit("no icons found in crates/ui/src/icon.rs")
for name, code, lucide in listed:
    if codepoints.get(lucide) != int(code, 16):
        sys.exit(f"{name}: Lucide's {lucide} is {codepoints.get(lucide, 0):x}, not {code}")
out = root / "assets/fonts/lucide/lucide.ttf"
font = TTFont(pkg / "font/lucide.ttf")
if "GSUB" in font:
    del font["GSUB"]  # ligatures by icon name: unused, and malformed
subsetter = subset.Subsetter()
# GPUI skips a font that has no "m" (it measures it).
subsetter.populate(unicodes=[ord("m")] + [int(code, 16) for _, code, _ in listed])
subsetter.subset(font)
# Lucide has no space. On Windows GPUI sizes a line's tab stops from it, and
# a zero-wide one makes DirectWrite refuse the whole line: no icon is drawn.
font["glyf"]["space"] = Glyph()
font["hmtx"]["space"] = (font["head"].unitsPerEm, 0)
# Lucide says every glyph starts at its left edge (a zero side bearing), so
# FreeType draws each one that much too far left.
for glyph, (advance, _) in font["hmtx"].metrics.items():
    font["hmtx"][glyph] = (advance, getattr(font["glyf"][glyph], "xMin", 0))
font["head"].flags &= ~2  # "every side bearing is zero"
for table in font["cmap"].tables:
    if table.isUnicode():
        table.cmap[ord(" ")] = "space"
font.save(out)
print(f"{len(listed)} icons, {out.stat().st_size} bytes")
