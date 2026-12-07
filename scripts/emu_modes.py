#!/usr/bin/env python3
"""Compare screen modes between agon-vdp and rusty-vdp in flexe-agon-emulator.

For each mode, MOS runs an autoexec.txt that sets the mode and draws with
the text colours; the final frames of both firmwares must match pixel for
pixel.

usage: emu_modes.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [MODE ...]
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_run import SETTLE, run as emu_run, run_all, short_run  # noqa: E402

DEFAULT_MODES = list(range(31)) + [129, 136, 139, 146]


def text(s):
    return " ".join(str(ord(c)) for c in s)


# Mode 7: teletext control codes (no flashing: its phase depends on when
# the frame is taken), windows and scrolling.
TELETEXT = [
    "VDU 22 7",
    "VDU 23 1 0",
    # Colours, a code changed in the middle of a row, and the UK set.
    "VDU 31 0 1 129 " + text("Red ") + " 130 " + text("green ") + " 135 " + text("#_`[\\]^{|}~"),
    "VDU 31 4 1 131",
    # Double height, with its lower row, and with nothing below.
    "VDU 31 0 2 141 131 " + text("Double height"),
    "VDU 31 0 3 141 131 " + text("Double height"),
    "VDU 31 0 5 141 " + text("nothing below"),
    # Graphics: contiguous, separated, blast-through capitals, # _ `.
    "VDU 31 0 8 145 255 35 47 112 154 255 35 47 112 153 65 66 247 95 96",
    # New background, black background, hold graphics, conceal.
    "VDU 31 0 9 132 157 135 " + text("blue bg") + " 156 " + text("black bg"),
    "VDU 31 0 10 146 255 158 129 32 147 236 159 32 " + text("x") + " 152 " + text("hidden") + " 134 " + text("shown"),
    # A window: cleared, filled past its bottom (scrolling it), scrolled
    # left; then a backspace.
    "VDU 28 20 15 30 11 12",
    "VDU 130 " + text("ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
    "VDU " + text("abcdefghijklmnopqrstuvwxyz0123456789"),
    "VDU 23 7 0 1 0 127",
    # The whole page scrolled right, then up three rows (the double height
    # rows reach the top).
    "VDU 26 23 7 0 0 0",
    "VDU 31 0 24 10 10 10",
]


def autoexec(mode):
    if mode == 7:
        return "\r\n".join(TELETEXT) + "\r\n"
    colours = [
        # Mode, cursor off, red on dark blue (in 2 colours, 1 on 0).
        f"VDU 22 {mode}",
        "VDU 23 1 0",
        "VDU 17 1 17 132 12",
        # Some text, then every logical colour 0-15 as a block.
        "VDU 31 2 2 72 101 108 108 111",
        "VDU 31 2 4 " + " ".join(f"17 {128 + c} 32 32" for c in range(16)),
        # Logical 1 background, then white on black again.
        "VDU 17 129 31 2 6 87 111 114 108 100",
        "VDU 17 128 17 15",
        # No VDU 19: in the emulator, agon-vdp's paletted modes do not
        # recolour existing pixels when a palette entry changes (they keep
        # their colour, remapped to the nearest in the new palette), which
        # contradicts its documentation; rusty-vdp recolours them.
    ]
    if mode >= 128:
        colours.append("VDU 23 0 195")  # show the back buffer
    return "\r\n".join(colours) + "\r\n"


def run(emu, firmware, out, mode):
    run_autoexec(emu, firmware, out, autoexec(mode))


def run_autoexec(emu, firmware, out, text, settle=SETTLE):
    """Boot `firmware` in the emulator with `text` as MOS's autoexec.txt
    (see emu_run); the final frame is left in `out`/final.ppm."""
    emu_run(emu, firmware, out, {"autoexec.txt": text}, settle=settle)


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    parts = data.split(maxsplit=4)
    w, h = int(parts[1]), int(parts[2])
    return w, h, parts[4][: w * h * 3]


def compare(a, b):
    """The final frames `a` and `b`: "WxH OK" if they match."""
    try:
        wa, ha, pa = read_ppm(a)
        wb, hb, pb = read_ppm(b)
    except (OSError, IndexError, ValueError) as e:
        return f"no frame ({e})"
    if (wa, ha) != (wb, hb):
        return f"size {wa}x{ha} vs {wb}x{hb}"
    diff = sum(1 for i in range(0, len(pa), 3) if pa[i:i + 3] != pb[i:i + 3])
    return f"{wa}x{ha} " + ("OK" if diff == 0 else f"{diff} pixels differ")


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    modes = [int(m) for m in sys.argv[4:]] or DEFAULT_MODES
    agon = f"{emu}/firmware/firmware.bin"
    jobs = [(fw, name, m) for m in modes for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))]
    run_all(lambda j: run(emu, j[0], f"{out}/{j[1]}/{j[2]}", j[2]), jobs)
    failed = 0
    for m in modes:
        result = (short_run(f"{out}/agon-vdp/{m}") or short_run(f"{out}/rusty-vdp/{m}")
                  or compare(f"{out}/agon-vdp/{m}/final.ppm", f"{out}/rusty-vdp/{m}/final.ppm"))
        failed += not result.endswith("OK")
        print(f"mode {m:3}: {result}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
