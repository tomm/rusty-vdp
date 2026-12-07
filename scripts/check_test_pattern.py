#!/usr/bin/env python3
"""Check a PPM frame against rusty-vdp's video test pattern.

Usage: check_test_pattern.py FRAME.ppm

The expected image is computed here from agon-vdp's tables, independently of
the Rust code: the 64 logical colours (defaultPalette40) as an 8x8 grid of
32x24 blocks, centred, on logical colour 0, inside a 1-pixel border of
logical colour 15. Colour levels are FabGL's 0x00, 0x55, 0xAA, 0xFF.
"""

import sys

# agon-vdp agon_palette.h defaultPalette40: logical colour -> 0b00RRGGBB.
PALETTE_64 = [
    0x00, 0x20, 0x08, 0x28, 0x02, 0x22, 0x0A, 0x2A,
    0x15, 0x30, 0x0C, 0x3C, 0x03, 0x33, 0x0F, 0x3F,
    0x01, 0x04, 0x05, 0x06, 0x07, 0x09, 0x0B, 0x0D,
    0x0E, 0x10, 0x11, 0x12, 0x13, 0x14, 0x16, 0x17,
    0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F,
    0x21, 0x23, 0x24, 0x25, 0x26, 0x27, 0x29, 0x2B,
    0x2C, 0x2D, 0x2E, 0x2F, 0x31, 0x32, 0x34, 0x35,
    0x36, 0x37, 0x38, 0x39, 0x3A, 0x3B, 0x3D, 0x3E,
]
BLOCK_W, BLOCK_H, BORDER = 32, 24, 15


def logical(width, height, x, y):
    if x in (0, width - 1) or y in (0, height - 1):
        return BORDER
    gx = x - (width - 8 * BLOCK_W) // 2
    gy = y - (height - 8 * BLOCK_H) // 2
    if 0 <= gx < 8 * BLOCK_W and 0 <= gy < 8 * BLOCK_H:
        return (gy // BLOCK_H) * 8 + gx // BLOCK_W
    return 0


def rgb(c):
    return ((c >> 4) & 3) * 0x55, ((c >> 2) & 3) * 0x55, (c & 3) * 0x55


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


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    width, height, pixels = read_ppm(sys.argv[1])
    if (width, height) != (320, 240):
        sys.exit(f"FAIL: frame is {width}x{height}, expected 320x240")
    bad = []
    for y in range(height):
        for x in range(width):
            i = (y * width + x) * 3
            got = tuple(pixels[i:i + 3])
            want = rgb(PALETTE_64[logical(width, height, x, y)])
            if got != want:
                bad.append((x, y, got, want))
    if bad:
        for x, y, got, want in bad[:10]:
            print(f"pixel ({x}, {y}): got {got}, expected {want}")
        sys.exit(f"FAIL: {len(bad)} of {width * height} pixels differ")
    print(f"OK: {width}x{height} frame matches the test pattern")


if __name__ == "__main__":
    main()
