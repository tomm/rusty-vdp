#!/usr/bin/env python3
"""Read the text on a PPM frame and compare it with expected lines.

Usage: check_screen_text.py FRAME.ppm EXPECTED.txt [agon_fonts.h]

The frame is cut into 8x8 character cells and each is matched against the
Agon system font, parsed here from agon-vdp's video/agon_fonts.h, so the
check is independent of rusty-vdp's own font table. A pixel is ink if it is
not black (the default text background). A solid cell reads as '#': the text
cursor, which flashes, so one at the end of a row is reported but not
compared. Trailing spaces are ignored. EXPECTED.txt holds one line per text
row, from the top; rows past its end must be blank.
"""

import re
import sys

DEFAULT_FONT = "agon-vdp/video/agon_fonts.h"


def read_ppm(path):
    data = open(path, "rb").read()
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            pos = data.index(b"\n", pos)
            continue
        end = pos
        while not data[end:end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    if fields[0] != b"P6" or fields[3] != b"255":
        sys.exit(f"{path}: not an 8-bit P6 PPM")
    width, height = int(fields[1]), int(fields[2])
    return width, height, data[pos + 1:]


def load_font(path):
    text = open(path, encoding="utf-8", errors="replace").read()
    body = text[text.index("FONT_AGON_BITMAP[] = {"):]
    body = body[body.index("{") + 1:body.index("};")]
    rows = []
    for line in body.splitlines():
        code = line.split("//")[0]
        vals = [int(v, 16) for v in re.findall(r"0x([0-9A-Fa-f]{2})", code)]
        if vals:
            rows.append(tuple(vals))
    assert len(rows) == 256 and all(len(r) == 8 for r in rows), path
    return {glyph: chr(c) for c, glyph in reversed(list(enumerate(rows)))
            if 0x20 <= c < 0x7f}


def screen_text(width, height, pixels, glyphs):
    lines = []
    for row in range(height // 8):
        chars = []
        for col in range(width // 8):
            cell = []
            for py in range(8):
                bits = 0
                for px in range(8):
                    i = ((row * 8 + py) * width + col * 8 + px) * 3
                    if pixels[i:i + 3] != b"\0\0\0":
                        bits |= 0x80 >> px
                cell.append(bits)
            cell = tuple(cell)
            chars.append("#" if cell == (0xff,) * 8 else glyphs.get(cell, "?"))
        lines.append("".join(chars).rstrip())
    return lines


def main():
    if len(sys.argv) not in (3, 4):
        sys.exit(__doc__)
    width, height, pixels = read_ppm(sys.argv[1])
    glyphs = load_font(sys.argv[3] if len(sys.argv) == 4 else DEFAULT_FONT)
    got = screen_text(width, height, pixels, glyphs)
    want = open(sys.argv[2], encoding="ascii").read().splitlines()
    want += [""] * (len(got) - len(want))
    print("--- screen text ---")
    for line in got:
        print(f"|{line}")
    for n, line in enumerate(got):
        if line.endswith("#"):
            print(f"cursor at column {len(line) - 1}, row {n}")
            got[n] = line[:-1].rstrip()
    bad = [(n, g, w) for n, (g, w) in enumerate(zip(got, want)) if g != w.rstrip()]
    for n, g, w in bad:
        print(f"row {n}: got {g!r}, expected {w.rstrip()!r}")
    if bad:
        sys.exit(f"FAIL: {len(bad)} text rows differ")
    print("OK: screen text matches")


if __name__ == "__main__":
    main()
