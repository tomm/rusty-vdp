#!/usr/bin/env python3
"""Compare graphics between agon-vdp and rusty-vdp in flexe-agon-emulator.

For each scenario, MOS runs an autoexec.txt that sends VDU commands; the
final frames of both firmwares must match pixel for pixel. The "playmod"
scenarios send what HeathenUK's agon_mod tracker (playmod) draws, in the
same order.

usage: emu_graphics.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [SCENARIO ...]
"""
import os
import struct
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_modes import compare as compare_frames, run_autoexec  # noqa: E402
from emu_run import SETTLE, run_all, short_run  # noqa: E402


def packets(path):
    """The packets the VDP sent MOS, but general polls (which depend on
    timing)."""
    try:
        d = open(path, "rb").read()
    except OSError:
        return []
    out, i = [], 0
    while i + 1 < len(d):
        code, n = d[i], d[i + 1]
        if code & 0x80 == 0:
            i += 1
            continue
        if code != 0x80:
            out.append(d[i:i + 2 + n].hex())
        i += 2 + n
    return out


def compare(a, b):
    """Frames, and the packets sent to MOS."""
    result = compare_frames(f"{a}/final.ppm", f"{b}/final.ppm")
    pa, pb = packets(f"{a}/vdp-to-mos.bin"), packets(f"{b}/vdp-to-mos.bin")
    if pa != pb:
        first = next((i for i, (x, y) in enumerate(zip(pa, pb)) if x != y), min(len(pa), len(pb)))
        result += f", packets differ from #{first}: {pa[first:first + 3]} vs {pb[first:first + 3]}"
    return result


def w(n):
    """A 16-bit argument as VDU bytes."""
    return [n & 255, n >> 8 & 255]


def move(x, y):
    return [25, 4, *w(x), *w(y)]


def plot(k, x, y):
    return [25, k, *w(x), *w(y)]


def gcol(mode, colour):
    return [18, mode, colour]


def rect(x1, y1, x2, y2):
    """agon_mod's draw_rect: MOVE x1,y1: PLOT 101, x2,y2."""
    return move(x1, y1) + plot(101, x2, y2)


def gviewport(left, bottom, right, top):
    return [24, *w(left), *w(bottom), *w(right), *w(top)]


def tviewport(left, bottom, right, top):
    return [28, left, bottom, right, top]


def text(s):
    return list(s.encode())


def colour(c):
    return [17, c]


CURSOR_OFF = [23, 1, 0]
PIXEL_COORDS = [23, 0, 0xC0, 0]


def playmod_ui():
    """agon_mod's VERBOSE screen: its setup, then draw_sample_bars a few
    times, scrolling the volume graph."""
    v = [22, 4, *PIXEL_COORDS, 12, *CURSOR_OFF]
    v += tviewport(0, 29, 22, 1)
    v += text("Agon_MOD (v011)\r\n\r\nMod title:\r\nacidjazzed evening\r\n\r\nVol \r\n\r\n")
    v += text("01       02\r\n03       04\r\n05\r\n")
    # rect_drop_shadow(8,214,152,228,2,4,7,8)
    v += gcol(0, 8) + rect(12, 216, 156, 230) + gcol(0, 7) + rect(8, 214, 152, 228)
    v += tviewport(20, 2, 80, 1)
    v += colour(0) + colour(128 + 7) + text("## Frq Sa Vo Eff Frq Sa Vo Eff") + colour(128)
    v += tviewport(20, 29, 80, 2)
    v += [30]
    for row in range(3):
        v += colour(7) + text("--") + colour(9) + text(" --- -- -- ---") + colour(10)
        v += text(" --- -- -- ---\r\n")
    top = 52
    for frame, (volume, mean) in enumerate([(100, 20), (60, 40), (127, 5), (30, 60)]):
        v += [23, 0, 0xC3]
        v += gviewport(0, 239, 639, 0)
        v += gcol(0, 0) + rect(19, top + 8, 55, top + 8 + 6 * 4) + rect(89, top + 8, 160, top + 8 + 6 * 4)
        v += gcol(0, 7) + rect(25, 48, 154, 54) + gcol(0, 15) + rect(26, 49, 26 + volume, 53)
        for j, vol in enumerate([64, 32, 0], start=1):
            if vol:
                v += gcol(0, 9 + j) + rect(20, top + j * 8 + 6, 20 + vol // 4, top + j * 8 + 8)
                v += gcol(0, 10 + j) + rect(92, top + j * 8 + 6, 92 + vol // 8, top + j * 8 + 8)
        v += gviewport(8, 228, 152, 214)
        v += gcol(0, 7) + rect(0, 0, 1, 1)  # agon_mod's "scrolling bug" workaround
        v += [23, 7, 2, 1, 2]
        v += gcol(0, 14) + rect(148, 228, 152, 228 - mean // 4)
        v += gviewport(0, 239, 639, 0)
        v += tviewport(0, 26, 20, 25) + colour(15) + text(f" Page {frame + 1:03} of 052")
        v += tviewport(0, 30, 20, 29) + text(f" BPM: 125 Speed: 06")
        v += tviewport(20, 29, 80, 2) + [31, 0, 27]
    return v


def playmod_exit():
    """agon_mod's handle_exit after its UI: reset channels, clear assets,
    restore the mode, reset viewports, clear the screen."""
    v = playmod_ui()
    v += [23, 0, 0x85, 0, 10]
    v += [23, 27, 16] + colour(15) + text("\r\n") + [22, 0, 26, 12]
    return v + CURSOR_OFF + text("bye")


def logical():
    """PLOT in BBC BASIC logical coordinates, with an origin, viewport and
    the plotting modes, in a 64-colour mode."""
    v = [22, 8, *CURSOR_OFF]
    v += gcol(0, 9) + move(100, 100) + plot(101, 300, 250)  # absolute rectangle
    v += gcol(0, 10) + plot(97, 50, -40)                     # relative rectangle
    v += plot(69, 640, 512) + plot(65, 4, 4) + plot(65, 4, 4)  # points
    v += [29, *w(600), *w(300)]                              # origin
    v += gcol(0, 12) + move(0, 0) + plot(101, 200, 200)
    v += gcol(3, 63) + move(100, 100) + plot(101, 300, 300)  # XOR
    v += gcol(0, 128 + 20) + move(-50, -50) + plot(103, 10, 10)  # background colour
    v += move(150, -100) + plot(102, 250, 0)                 # logical inverse
    v += gcol(5, 9) + move(-600, -300) + plot(101, 1279, 1023)  # no-op
    v += [29, 0, 0, 0, 0]
    v += gviewport(800, 100, 1200, 400)
    v += gcol(0, 128 + 33) + [16]                            # CLG in the viewport
    v += gcol(0, 48) + move(700, 50) + plot(101, 1000, 300)   # clipped
    v += gviewport(0, 0, 2000, 100)                          # invalid: ignored
    v += move(1100, 350) + plot(101, 1279, 1023)
    v += [26] + gcol(0, 3) + move(0, 1000) + plot(101, 60, 1023)
    return v


def paletted():
    """The same plots and pixel coordinates in a 16-colour mode, and the
    graphics viewport scrolled in each direction."""
    v = [22, 1, *CURSOR_OFF, *PIXEL_COORDS]
    v += gcol(0, 1) + rect(10, 10, 100, 60) + gcol(0, 2) + rect(60, 40, 150, 90)
    v += gcol(4, 0) + rect(80, 20, 120, 80)                  # invert
    v += gcol(0, 3) + plot(69, 200, 200) + plot(69, 639, 479) + plot(69, 640, 480)
    v += gviewport(20, 80, 140, 20)
    for d in (0, 1, 2, 3):
        v += [23, 7, 2, d, 3]
    v += [23, 7, 2, 1, 0]                                    # a character width
    v += [23, 0, 0xC0, 1] + gcol(0, 2) + move(0, 0) + plot(101, 1279, 100)
    return v


def buf(id, cmd, *args):
    """VDU 23, 0, &A0, id; cmd, args (bytes)."""
    return [23, 0, 0xA0, *w(id), cmd, *args]


def bwrite(id, data):
    return buf(id, 0, *w(len(data)), *data)


def bprint(id):
    return [23, 0, 0x9B, *w(id)]


def label(s):
    return text("\r\n" + s + ":")


def buffers():
    """Buffered commands: calls, jumps, conditions, adjust, copies, splits,
    output to a buffer, compression, bitmap expansion, variables and
    callbacks. Results are printed as text (VDU 23, 0, &9B shows a buffer's
    bytes as characters)."""
    v = [22, 1, *CURSOR_OFF]
    v += bwrite(1, text("Hi")) + label("call") + buf(1, 1)
    # Conditions on a byte from a buffer: 0, then 5. Exists (0) and not
    # exists (1) take no operand.
    def cond(op, check, operand):
        return buf(1, 6, op, *w(check), *w(0), *(operand if op & 15 > 1 else []))
    v += bwrite(10, [0]) + label("cond0")
    for op in range(10):
        v += cond(op, 10, [0])
    v += buf(10, 2) + bwrite(10, [5]) + label("cond5")
    for op in range(10):
        v += cond(op, 10, [5])
    v += text("/")
    for op in range(10):
        v += cond(op, 10, [6])
    # 16-bit, and an operand from a buffer.
    v += bwrite(11, [5, 1, 5]) + label("cond16")
    for op in range(10):
        v += cond(0x80 | op, 11, w(0x105))
    v += text("/")
    for op in range(10):
        v += cond(0x20 | op, 10, [*w(11), *w(2)])
    # Adjust: each operation on "AAAA", then multi-target/operand forms.
    v += label("adjust")
    for op in range(8):
        v += bwrite(2, text("AAAA")) + buf(2, 5, op, *w(1), 3) + bprint(2) + buf(2, 2)
    v += bwrite(2, text("AAAA")) + buf(2, 5, 0x40 | 3, *w(1), *w(3), 2) + bprint(2) + buf(2, 2)
    v += bwrite(2, text("AAAA")) + buf(2, 5, 0xC0 | 7, *w(0), *w(4), 1, 2, 3, 4) + bprint(2) + buf(2, 2)
    v += bwrite(2, text("AAAA")) + buf(2, 5, 0x80 | 3, *w(0), *w(3), 1, 2, 3) + bprint(2) + buf(2, 2)
    v += bwrite(2, [250, 255, 0x40]) + buf(2, 5, 0x40 | 4, *w(0), *w(2), 10) + bprint(2) + buf(2, 2)
    v += bwrite(2, text("AB")) + bwrite(3, text("xy")) + buf(2, 5, 0x60 | 2, *w(0), *w(2), *w(3), *w(0))
    v += bprint(2)
    # A loop: print "x", count buffer 21 down, jump back while not zero.
    v += bwrite(21, [3]) + label("loop")
    body = text("x") + buf(21, 5, 3, *w(0), 255) + buf(20, 8, 3, *w(21), *w(0), 0)
    v += bwrite(20, body) + buf(20, 1)
    # Copy, consolidate, split, spread, reverse, copy by reference.
    v += label("copy") + bwrite(4, text("ab")) + bwrite(4, text("cde"))
    v += buf(5, 0x0D, *w(4), *w(1), *w(65535)) + bprint(5)
    v += buf(4, 0x0E) + bprint(4)
    v += buf(4, 0x10, *w(2), *w(6), *w(7), *w(65535)) + bprint(6) + text("/") + bprint(7)
    v += buf(4, 0x11, *w(1), *w(100)) + bprint(100) + bprint(104) + bprint(105)
    v += buf(4, 0x13, *w(1), *w(6), *w(7), *w(65535)) + text("/") + bprint(6) + text("/") + bprint(7)
    v += buf(4, 0x12, *w(2), *w(2)) + text("/") + bprint(4)
    v += bwrite(8, text("12345678")) + buf(8, 0x18, 1) + bprint(8)
    v += buf(8, 0x18, 4 | 2, *w(4)) + text("/") + bprint(8)
    v += buf(8, 0x0F, *w(3)) + buf(8, 0x17) + text("/") + bprint(8)
    v += buf(9, 0x19, *w(8), *w(1), *w(65535)) + buf(9, 5, 2, *w(0), ord("Z")) + text("/") + bprint(8)
    v += buf(12, 0x1A, *w(8), *w(1), *w(65535)) + text("/") + bprint(12)
    v += buf(8, 0x15, *w(13), *w(14), *w(65535)) + text("/") + bprint(13) + text("/") + bprint(14)
    # Output to a buffer: a cursor position packet, inside a call.
    v += label("out") + buf(30, 3, *w(8))
    v += bwrite(31, buf(30, 4) + [23, 0, 0x82] + buf(0, 4)) + buf(31, 1) + bprint(30)
    # Compression round trip, and the compressed bytes themselves.
    v += label("cmp") + bwrite(40, text("abcdabcdabcdabcdabcdabcdabcdabcd!"))
    v += buf(41, 0x40, *w(40)) + buf(42, 0x41, *w(41)) + bprint(42) + text("/") + bprint(41)
    # Expand 1 and 2 bit pixels, with a map from the stream and a buffer.
    v += label("expand") + bwrite(43, [0b10110100, 0b01101100])
    v += buf(44, 0x48, 1, *w(43), *text(".#")) + bprint(44)
    v += bwrite(45, text("0123")) + buf(44, 0x48, 2 | 8 | 0x10, *w(43), *w(3), *w(45)) + text("/") + bprint(44)
    # VDP variables.
    v += label("var") + [23, 0, 0xF8, *w(0x0F00), *w(0x4241)] + bwrite(46, text("....."))
    v += buf(46, 0x30, 0x80, *w(0), *w(0x0F00)) + buf(46, 0x30, 0x81, *w(2), *w(0x0F00))
    v += buf(46, 0x30, 0x40, *w(4), *w(0x0F01), ord("D")) + bprint(46)
    v += buf(1, 6, 0x40, *w(0x0F00)) + buf(1, 6, 0x41, *w(0x0F00)) + buf(1, 6, 0x42, *w(0x0F00), 0x41)
    v += [23, 0, 0xF9, *w(0x0F00)] + buf(1, 6, 0x40, *w(0x0F00)) + buf(1, 6, 0x41, *w(0x0F00))
    # Callbacks: on a palette change and a mode change.
    v += label("cb") + bwrite(47, text("P")) + buf(47, 0x50, *w(4)) + [19, 1, 2, 0, 0, 0]
    v += buf(47, 0x51, *w(4)) + [19, 1, 1, 0, 0, 0]
    return v


def buffers_matrix():
    """Matrices and transforms (test flag 1), shown as the bytes of the
    floats they store."""
    v = [22, 1, *CURSOR_OFF, 23, 0, 0xF8, *w(1), *w(1)]
    f = lambda x: list(struct.pack("<f", x))
    fx = lambda x: list(struct.pack("<h", x))  # 16-bit fixed, shift in format
    v += label("rot") + buf(50, 0x20, 2, 0, *f(30.0)) + bprint(50)
    v += label("scale") + buf(50, 0x20, 5, 0, *f(2.0), *f(3.0)) + bprint(50)
    v += label("tr") + buf(50, 0x20, 6, 0x80 | 0x40 | 4, *fx(16), *fx(-8)) + bprint(50)
    v += label("inv") + buf(50, 0x20, 1) + bprint(50)
    v += label("3d") + buf(51, 0x21, 2, 0, *f(10.0), *f(20.0), *f(30.0)) + bprint(51)
    v += label("inv3") + buf(51, 0x21, 1) + bprint(51)
    v += label("inv3s") + buf(58, 0x21, 5, 0, *f(2.0), *f(4.0), *f(8.0)) + buf(58, 0x21, 1) + bprint(58)
    v += label("mat") + buf(52, 0x22, 0, 2, 3, 0, *f(1), *f(2), *f(3), *f(4), *f(5), *f(6))
    v += buf(53, 0x22, 6, 3, 2, *w(52), *w(52)) + bprint(53)
    v += buf(54, 0x22, 10, 3, 3, *w(52), 1) + bprint(54)
    # Points (16-bit fixed, 4 fractional bits) through a scale-and-translate.
    v += label("data") + buf(55, 0x20, 5, 0, *f(2.0), *f(0.5))
    v += buf(55, 0x20, 6, 0, *f(1.0), *f(-1.0))
    v += bwrite(56, fx(16) + fx(32) + fx(-48) + fx(64))
    v += buf(57, 0x29, 0, 0xC4, *w(55), *w(56)) + bprint(57)
    return v


def buffers_deep(depth=8):
    """Buffer calls nested `depth` deep: each prints a character, calls the
    next and prints another."""
    v = [22, 1, *CURSOR_OFF]
    for i in range(depth):
        inner = buf(201 + i, 1) if i + 1 < depth else []
        v += bwrite(200 + i, text(chr(65 + i % 26)) + inner + text(chr(97 + i % 26)))
    return v + buf(200, 1) + text("!")


def gcol_modes(mode, colours):
    """Stripes of every colour, then bands across them in each GCOL plotting
    mode, of points and of rectangles."""
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12]
    for c in range(colours):
        v += gcol(0, c) + rect(c * 16, 0, c * 16 + 15, 479)
    y = 4
    for band_colour in (1, colours - 2, colours // 2 + 3):
        for m in range(8):
            v += gcol(m, band_colour % colours) + rect(0, y, 300, y + 8)
            for x in range(0, 300, 3):
                v += plot(69, x, y + 10)
            y += 14
    # Background colour plots (PLOT 71) in each mode, and logical inverse.
    for m in range(8):
        v += gcol(m, 128 + 2) + plot(4, 0, y) + plot(103, 300, y + 6)
        y += 9
    v += plot(4, 0, y) + plot(102, 300, y + 6)
    return v


def screen_read():
    """Characters read back by text and graphics position, pixels and
    colours: the replies to MOS are compared."""
    v = [22, 8, 12, *CURSOR_OFF] + text("Hello, World! {|}~") + colour(129) + colour(3)
    v += text("\r\nAB") + colour(128) + colour(15) + [31, 38, 29] + text("Z")
    # MOS echoes each autoexec line at the text cursor: keep it away.
    v += [31, 0, 12]
    for x, y in ((0, 0), (1, 0), (12, 0), (17, 0), (18, 0), (0, 1), (1, 1), (38, 29), (37, 29), (38, 28), (300, 0)):
        v += [23, 0, 0x83, *w(x), *w(y)]
    v += PIXEL_COORDS
    for x, y in ((0, 0), (9, 1), (8, 8), (3, 3), (-1, 0), (4, 9)):
        v += [23, 0, 0x93, *w(x), *w(y)]
    v += gcol(0, 2) + plot(69, 100, 100) + [19, 3, 2, 0, 0, 0]
    for x, y in ((100, 100), (101, 100), (1, 1), (0, 9), (319, 239), (320, 0), (-5, -5)):
        v += [23, 0, 0x84, *w(x), *w(y)]
    v += [23, 0, 0xC0, 1]
    for x, y in ((400, 400), (4, 1020), (1279, 0)):
        v += [23, 0, 0x84, *w(x), *w(y)]
    for c in (0, 3, 15, 63, 64, 128, 129, 130, 131, 132):
        v += [23, 0, 0x94, c]
    # Paletted: two logical colours showing the same colour.
    v += [22, 1, *CURSOR_OFF, 19, 2, 1, 0, 0, 0, 18, 0, 2, 25, 69, 0, 0, 0, 0]
    v += [23, 0, 0x84, 0, 0, 0, 0] + [23, 0, 0x84, 0, 0, 0, 4]
    return v


def fan(cx, cy, r, k, reverse=False, step=15):
    """Lines (PLOT k) from (cx, cy) to points around it, every `step`
    degrees, or from those points to it."""
    import math
    v = []
    for a in range(0, 360, step):
        x = cx + round(r * math.cos(math.radians(a)))
        y = cy + round(r * math.sin(math.radians(a)))
        if reverse:
            v += move(x, y) + plot(k, cx, cy)
        else:
            v += move(cx, cy) + plot(k, x, y)
    return v


def lines():
    """Lines in every direction, both ways round, in XOR so that pixels
    drawn twice show; with first and last points omitted; clipped."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(3, 15)
    v += fan(40, 40, 35, 5) + fan(120, 40, 35, 5, reverse=True)
    v += fan(200, 40, 35, 13) + fan(280, 40, 35, 37)
    v += fan(40, 120, 35, 45) + fan(120, 120, 35, 45, reverse=True)
    v += fan(200, 120, 6, 5, step=20) + fan(240, 120, 2, 5, step=45) + fan(280, 120, 1, 13, step=45)
    # Zero-length lines: each kind.
    for i, k in enumerate((5, 13, 37, 45)):
        v += move(300 + i * 3, 110) + plot(k, 300 + i * 3, 110)
    # Relative lines and background colour lines.
    v += move(10, 170) + plot(1, 30, 7) + plot(1, 10, -20) + gcol(0, 130) + plot(7, 50, 170)
    # Clipped to a graphics viewport (y up for VDU 24 in pixel coords too).
    v += [23, 0, 0xC0, 1] + gviewport(400, 100, 900, 300) + PIXEL_COORDS + gcol(3, 14)
    v += fan(160, 200, 70, 5, step=10)
    v += [23, 0, 0xC0, 1] + gviewport(0, 0, 1279, 1023) + PIXEL_COORDS
    return v


def dotted():
    """Dot-dash lines: the default pattern, set patterns and lengths, and
    the pattern carrying on from line to line."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(0, 15)
    y = 2
    for k in (21, 29, 53, 61):
        v += move(2, y) + plot(k, 150, y) + move(150, y + 2) + plot(k, 2, y + 2)
        y += 5
    v += fan(60, 80, 30, 21, step=20)
    v += [23, 6, 0xF0, 0x0F, 0xCC, 0x33, 0xAA, 0x55, 0xFF, 0x01]
    for length in (0, 1, 3, 7, 8, 13, 64, 65):
        v += [23, 0, 0xF2, length]
        v += move(2, y) + plot(21, 300, y) + move(2, y + 2) + plot(21, 30, y + 2) + plot(21, 60, y + 4)
        y += 7
    v += [23, 6, 0xF0, 0x0F, 0xCC, 0x33, 0xAA, 0x55, 0xFF, 0x01, 23, 0, 0xF2, 0]
    v += move(2, y) + plot(21, 300, y)
    v += fan(200, 180, 40, 61, step=10)
    return v


def lines_short(pre=()):
    """Lines of 0, 1 and 2 pixels, each kind, horizontal and vertical, each
    on its own."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12, *pre] + gcol(0, 15)
    y = 4
    for k in (5, 13, 37, 45, 21, 29, 53, 61):
        x = 20
        for dx, dy in ((0, 0), (1, 0), (-1, 0), (2, 0), (-2, 0), (0, 1), (0, -1), (0, 2), (0, -2), (1, 1), (2, 1)):
            v += move(x, y) + plot(k, x + dx, y + dy)
            x += 24
        y += 12
    return v


def dotted_probe():
    """Where dot-dash patterns start, their bit order, and what changing
    the pattern or its length does to the position in it."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(0, 15)
    rows = [
        [],
        [23, 6, 0x80, 0, 0, 0, 0, 0, 0, 0],
        [],
        [23, 6, 0x01, 0, 0, 0, 0, 0, 0, 0],
        [23, 0, 0xF2, 16],
        [],
        [23, 0, 0xF2, 0],
        [23, 6, 0x80, 0, 0, 0, 0, 0, 0, 0, 23, 0, 0xF2, 3],
        [23, 0, 0xF2, 64],
        [23, 6, 0xC0, 0, 0, 0, 0, 0, 0, 0x01],
        [23, 0, 0xF2, 65],
        [23, 0, 0xF2, 9],
        [23, 6, 0x81, 0x80, 0, 0, 0, 0, 0, 0],
    ]
    y = 30
    for pre in rows:
        v += pre + move(10, y) + plot(21, 140, y) + move(10, y + 2) + plot(21, 140, y + 2)
        y += 6
    return v


def dotted_mode():
    """The dot-dash pattern and length are kept over a mode change."""
    v = [23, 6, 0x81, 0x80, 0, 0, 0, 0, 0, 0, 23, 0, 0xF2, 9]
    v += [22, 8, *PIXEL_COORDS, *CURSOR_OFF] + gcol(0, 15)
    v += move(10, 30) + plot(21, 140, 30) + move(10, 32) + plot(21, 140, 32)
    v += [22, 8, *PIXEL_COORDS, *CURSOR_OFF] + gcol(0, 15)
    v += move(10, 34) + plot(21, 140, 34)
    return v


def thick(paint=3):
    """Thick lines (VDU 23, 23) in every direction, and short ones."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    for i, t in enumerate((2, 3, 4, 5, 8)):
        v += [23, 23, t]
        cx = 30 + i * 60
        v += fan(cx, 40, 25, 5, step=30)
        for j, (dx, dy) in enumerate(((0, 0), (1, 0), (0, 1), (1, 1), (3, 1), (6, 0))):
            v += move(cx - 20 + j * 8, 90) + plot(5, cx - 20 + j * 8 + dx, 90 + dy)
        v += move(cx - 20, 110) + plot(13, cx + 20, 110) + move(cx - 20, 120) + plot(37, cx + 20, 128)
        v += move(cx - 20, 140) + plot(21, cx + 20, 150)
    v += [23, 23, 0] + move(10, 200) + plot(5, 100, 210)
    v += [23, 23, 1] + move(10, 220) + plot(5, 100, 230)
    return v


def triangles(paint=3):
    """Filled triangles of many shapes and both windings, triangles that
    share edges (in XOR, pixels filled twice show), degenerate ones, and
    parallelograms."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    tris = [
        ((10, 10), (50, 15), (25, 50)), ((60, 50), (100, 10), (75, 30)),
        ((110, 10), (150, 10), (130, 40)), ((160, 40), (200, 40), (180, 10)),
        ((210, 10), (211, 50), (250, 30)), ((260, 10), (300, 11), (301, 12)),
        ((10, 60), (10, 60), (10, 60)), ((20, 60), (30, 60), (40, 60)),
        ((50, 60), (50, 80), (50, 70)), ((60, 60), (61, 61), (60, 62)),
        ((70, 60), (75, 60), (70, 65)), ((80, 60), (80, 65), (85, 65)),
    ]
    for (a, b, c) in tris:
        v += move(*a) + move(*b) + plot(85, *c)
    # A square made of two triangles, and a fan of triangles around a point.
    v += move(100, 60) + move(140, 60) + plot(85, 140, 100) + move(100, 60) + move(100, 100) + plot(85, 140, 100)
    import math
    pts = [(200 + round(30 * math.cos(math.radians(a))), 80 + round(30 * math.sin(math.radians(a)))) for a in range(0, 361, 40)]
    for p, q in zip(pts, pts[1:]):
        v += move(200, 80) + move(*p) + plot(85, *q)
    # Relative triangle plots and the background colour.
    v += move(10, 120) + plot(0, 20, 0) + plot(81, -10, 30) + gcol(0, 130) + move(40, 120) + move(60, 120) + plot(87, 50, 150)
    # Parallelograms.
    v += gcol(paint, 15)
    for (a, b, c) in (((100, 120), (150, 120), (160, 150)), ((180, 150), (200, 120), (240, 125)), ((250, 120), (260, 120), (260, 170))):
        v += move(*a) + move(*b) + plot(117, *c)
    # Clipped by a graphics viewport.
    v += [23, 0, 0xC0, 1] + gviewport(80, 40, 600, 200) + PIXEL_COORDS
    v += move(20, 170) + move(300, 230) + plot(85, 150, 140)
    return v


def paths():
    """Paths (PLOT &D8): run from buffers, so that where each ends does not
    depend on the timing between autoexec lines."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(3, 15)
    star = [(60, 10), (75, 60), (30, 25), (90, 25), (45, 60)]
    concave = [(110, 10), (170, 10), (140, 30), (170, 60), (110, 60)]
    cmds = [
        # A star (even-odd), ended by a text character.
        move(*star[0]) + move(*star[1]) + sum((plot(0xD9, *p) for p in star[2:]), []) + text("."),
        # A concave shape, ended by a move.
        move(*concave[0]) + move(*concave[1]) + sum((plot(0xD9, *p) for p in concave[2:]), []) + move(0, 0),
        # Relative points (&DD... are absolute, &D9 relative) mix; ended by
        # a line, which is drawn too.
        move(200, 10) + move(260, 10) + plot(0xD9, 0, 40) + plot(0xDD, 210, 60) + plot(0xD9, -5, -20) + plot(5, 300, 100),
        # Only one path point: with the two before, a triangle.
        move(10, 80) + move(60, 80) + plot(0xD9, 0, 40) + text("."),
        # A background colour path, ended by a move form of &D8.
        gcol(0, 130) + move(100, 80) + move(150, 90) + plot(0xDB, 0, 40) + plot(0xDB, -40, 0) + plot(0xDC, 0, 0),
        # Ended by a path command in another colour mode: two paths.
        gcol(3, 15) + move(200, 120) + move(250, 120) + plot(0xD9, 0, 40) + plot(0xDB, -40, 0) + plot(0xDB, 0, -30) + text("."),
    ]
    for i, c in enumerate(cmds):
        v += bwrite(300 + i, c) + buf(300 + i, 1)
    # From the autoexec: a path ended by a newline.
    v += move(10, 200) + move(60, 200) + plot(0xD9, 0, 30) + [13]
    return v


def circles(paint=3):
    """Circles (PLOT &90 outline, &98 filled) by radius, the radius
    point in different directions, in XOR so pixels drawn twice show."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    x, y = 6, 6
    for r in range(0, 17):
        if x + 2 * r + 4 > 318:
            x, y = 6, y + 36
        v += move(x + r, y + r) + plot(0x91, r, 0)
        v += move(x + r, y + r + 36 * 3) + plot(0x99, 0, r)
        x += 2 * r + 4
    # Radius points off the axes: the size is 2 * sqrt(dx^2 + dy^2).
    for i, (dx, dy) in enumerate(((3, 4), (5, 5), (7, 1), (-6, -8))):
        v += move(40 + i * 60, 220) + plot(0x91, dx, dy) + plot(0x99, 0, 0)
    return v


def ellipses(paint=3):
    """Ellipses (PLOT &C0 outline, &C8 filled): centre, a point giving the
    width, then the height and shear."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    sizes = [(1, 1), (2, 1), (1, 3), (5, 2), (8, 3), (3, 9), (12, 5), (20, 10), (6, 6), (15, 4)]
    for i, (a, b) in enumerate(sizes):
        cx = 20 + (i % 5) * 60
        cy = 20 + (i // 5) * 50
        v += move(cx, cy) + move(cx + a, cy) + plot(0xC5, cx, cy + b)
        v += move(cx, cy + 110) + move(cx + a, cy + 110) + plot(0xCD, cx, cy + 110 + b)
    # Sheared.
    for i, s in enumerate((3, -5, 10)):
        v += move(40 + i * 80, 210) + move(60 + i * 80, 210) + plot(0xC5, 40 + i * 80 + s, 220)
    return v


def ellipse_probe(paint=3):
    """Odd-sized circles (the radius point off the axes), zero-sized
    circles and ellipses, filled sheared ellipses, and ellipses whose
    third point is above the centre."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    for i, (dx, dy) in enumerate(((1, 1), (2, 1), (2, 2), (3, 3), (4, 1), (5, 3), (-2, -2), (0, 0))):
        x = 20 + i * 36
        v += move(x, 30) + plot(0x91, dx, dy) + move(x, 70) + plot(0x99, dx, dy)
    for i, (a, b, s) in enumerate(((0, 0, 0), (0, 5, 0), (6, 0, 0), (0, 5, 3), (6, 0, 4), (1, 0, 0), (0, 1, 0))):
        x = 20 + i * 40
        v += move(x, 110) + move(x + a, 110) + plot(0xC5, x + s, 110 + b)
        v += move(x, 140) + move(x + a, 140) + plot(0xCD, x + s, 140 + b)
    for i, (a, b, s) in enumerate(((15, 8, 6), (15, 8, -9), (10, 12, 20))):
        x = 30 + i * 80
        v += move(x, 180) + move(x + a, 180) + plot(0xCD, x + s, 180 + b)
        v += move(x + 40, 180) + move(x + 40 + a, 180) + plot(0xC5, x + 40 + s, 180 - b)
    return v


def big_circles(op):
    """Concentric circles (PLOT op + 1) of radii 17 to 119, and some
    clipped by the screen edge."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(3, 15)
    for r in range(17, 120, 3):
        v += move(120, 120) + plot(op + 1, r, 0)
    for r in (40, 77, 101):
        v += move(300, 20) + plot(op + 1, 0, r)
    return v


def thick_shapes():
    """Which other plots a line thickness (VDU 23, 23) affects."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(3, 15) + [23, 23, 4]
    v += move(40, 40) + plot(0x91, 20, 0) + move(100, 40) + plot(0x99, 15, 0)
    v += move(160, 40) + move(180, 40) + plot(0xC5, 165, 50)
    v += plot(69, 220, 40) + move(240, 30) + plot(101, 260, 50)
    v += move(20, 100) + move(60, 100) + plot(85, 40, 130)
    return v


def arc_grid(op, paint=3, r=12, ends=None):
    """Arcs, segments or sectors (PLOT op + 1): centre, start point, end
    point, for start and end angles every 45 degrees (and some others),
    one per 32 x 30 cell."""
    import math
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    angles = ends or [0, 45, 90, 135, 180, 225, 270, 315, 30, 100]
    i = 0
    for a in angles[:8]:
        for b in angles:
            cx, cy = 16 + (i % 10) * 32, 16 + (i // 10) * 30
            if cy > 230:
                break
            sx = cx + round(r * math.cos(math.radians(a)))
            sy = cy - round(r * math.sin(math.radians(a)))
            # The end point only gives a direction: put it further out.
            ex = cx + round(2 * r * math.cos(math.radians(b)))
            ey = cy - round(2 * r * math.sin(math.radians(b)))
            v += move(cx, cy) + move(sx, sy) + plot(op + 5, ex, ey)
            i += 1
    return v


def arc_sweep(op=0xA0, r=10, starts=range(0, 360, 15), deltas=(0, 1, -1)):
    """Arcs from each start angle to the same angle (and a degree either
    side, by the end point), one per 26 x 24 cell."""
    import math
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(0, 15)
    i = 0
    for a in starts:
        for d in deltas:
            cx, cy = 14 + (i % 12) * 26, 24 + (i // 12) * 24
            sx = cx + round(r * math.cos(math.radians(a)))
            sy = cy - round(r * math.sin(math.radians(a)))
            ex = cx + round(100 * math.cos(math.radians(a + d)))
            ey = cy - round(100 * math.sin(math.radians(a + d)))
            v += move(cx, cy) + move(sx, sy) + plot(op + 5, ex, ey)
            i += 1
    return v


def arc_probe(op, paint=3):
    """Arcs (PLOT op + 5) whose start point is off the axes, whose end
    point is near or on the centre, tiny radii, and clipped ones."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    cases = [
        ((30, 30), (37, 22), (20, 45)), ((90, 30), (90, 30), (100, 30)),
        ((150, 30), (151, 30), (150, 20)), ((210, 30), (212, 31), (205, 35)),
        ((270, 30), (282, 35), (270, 30)), ((30, 100), (55, 100), (55, 101)),
        ((100, 100), (125, 100), (125, 99)), ((170, 100), (190, 110), (190, 110)),
        ((250, 100), (280, 100), (-100, 101)), ((310, 200), (310, 150), (250, 250)),
        ((60, 180), (90, 170), (30, 170)), ((150, 180), (150, 210), (150, 150)),
    ]
    for c, s, e in cases:
        v += move(*c) + move(*s) + plot(op + 5, *e)
    return v


def fills(mode=8, paint=0, origin=None, logical=False, stage=99):
    """Line fills (PLOT &48-&7F) and flood fills (&80-&8F) in and around
    outlines, each followed by a line from the graphics cursor (to show
    where the fill left it); clipped by a viewport; with an origin."""
    coords = [23, 0, 0xC0, 1] if logical else PIXEL_COORDS
    v = [22, mode, *coords, *CURSOR_OFF, 12]
    if origin:
        v += [29, *w(origin[0]), *w(origin[1])]
    k = 4 if logical else 1
    def P(c, x, y):
        return plot(c, x * k, (239 - y) * k if logical else y)
    def M(x, y):
        return P(4, x, y)
    # Outlines: boxes and circles, in colour 1 (foreground) and 2.
    v += gcol(0, 1)
    for x0 in (10, 90, 170):
        v += M(x0, 10) + P(5, x0 + 60, 10) + P(5, x0 + 60, 60) + P(5, x0, 60) + P(5, x0, 10)
    v += M(40, 35) + P(0x91, 12 * k, 0) + gcol(0, 2) + M(120, 35) + P(0x91, 12 * k, 0)
    v += gcol(0, 1) + M(250, 35) + P(0x91, 30 * k, 0) + M(250, 35) + P(0x91, 10 * k, 0)
    if stage == 0:
        return v
    # Line fills, each then a line from where it left the cursor.
    v += gcol(paint, 3)
    for c, (x, y) in ((0x4D, (20, 20)), (0x5D, (20, 25)), (0x6D, (20, 30)), (0x7D, (12, 50)),
                      (0x4D, (40, 35)), (0x5D, (100, 40)), (0x6D, (100, 45)), (0x7D, (10, 55)),
                      (0x4D, (10, 58)), (0x6D, (150, 70)), (0x4F, (200, 20)), (0x4E, (180, 50))):
        v += P(c, x, y) + P(5, x + 3, y + 70)
    # Flood fills: inside a circle in a box, around it, an open area.
    if stage == 1:
        return v
    # (&8D floods up to the foreground colour, so each is bounded by it.)
    v += gcol(paint, 4) + P(0x85, 40, 35) + gcol(paint, 5) + P(0x85, 100, 20)
    v += gcol(paint, 2) + P(0x8D, 120, 35) + gcol(paint, 6) + P(0x85, 250, 10)
    v += gcol(paint, 1) + P(0x8D, 250, 35) + gcol(paint, 8) + P(0x85, 300, 200)
    # Clipped: a viewport over part of a box.
    v += [23, 0, 0xC0, 1] + gviewport(400, 600, 900, 800) + coords
    v += gcol(paint, 7) + P(0x85, 180, 20) + P(0x4D, 175, 40) + P(5, 175, 150)
    return v


def floods(mode=8, paint=0):
    """Flood fills (PLOT &85 over the background, &8D up to the
    foreground) of a box around a circle, a comb whose fill has to turn
    back on itself, and a circle crossed by another colour."""
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(0, 7)
    v += move(10, 10) + plot(5, 70, 10) + plot(5, 70, 60) + plot(5, 10, 60) + plot(5, 10, 10)
    v += move(40, 35) + plot(0x91, 12, 0)
    v += move(90, 10) + plot(5, 170, 10) + plot(5, 170, 80) + plot(5, 90, 80) + plot(5, 90, 10)
    for x in range(100, 170, 10):
        v += move(x, 10) + plot(5, x, 60) + move(x + 5, 80) + plot(5, x + 5, 30)
    v += gcol(0, 3) + move(220, 40) + plot(0x91, 25, 0) + gcol(0, 7) + move(200, 20) + plot(5, 240, 60)
    v += gcol(paint, 4) + plot(0x85, 15, 15) + gcol(paint, 5) + plot(0x85, 40, 35)
    v += gcol(paint, 2) + plot(0x85, 95, 15) + gcol(paint, 3) + plot(0x8D, 220, 40)
    v += gcol(paint, 6) + plot(0x85, 300, 200)
    return v


def copy_move(mode=8):
    """Copy and move rectangles (PLOT &B8-&BF): plain, overlapping in each
    direction, from partly off screen, and with a graphics viewport."""
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12]
    def pattern(x, y):
        out = []
        for i in range(4):
            out += gcol(0, 1 + i) + rect(x + i * 5, y, x + i * 5 + 4, y + 20)
        return out + gcol(0, 7) + move(x, y) + plot(5, x + 19, y + 20)
    for x, y in ((5, 5), (60, 5), (120, 5), (180, 5), (240, 5), (5, 60), (60, 60), (120, 60), (200, 60), (0, 120)):
        v += pattern(x, y)
    # Copy (&BD is a move, &BE/&BF copies; &B9 moves relative).
    v += move(5, 5) + move(24, 25) + plot(0xBE, 10, 100)
    v += move(60, 5) + move(79, 25) + plot(0xBD, 65, 28)        # overlap, down-right
    v += move(120, 5) + move(139, 25) + plot(0xBD, 115, 22)     # overlap, up-left
    v += move(180, 5) + move(199, 25) + plot(0xBD, 190, 25)     # overlap, right
    v += move(240, 5) + move(259, 25) + plot(0xBD, 240, 35)     # overlap, down
    v += move(-10, 120) + move(9, 140) + plot(0xBE, 30, 200)    # source off screen
    v += move(5, 60) + move(24, 80) + plot(0xB9, 10, 40)        # relative move
    # A graphics viewport: copies clipped to it; a move's clear is not.
    v += [23, 0, 0xC0, 1] + gviewport(240, 500, 760, 900) + PIXEL_COORDS
    v += move(60, 60) + move(79, 80) + plot(0xBD, 70, 120)
    v += move(120, 60) + move(139, 80) + plot(0xBE, 175, 150)
    v += move(200, 60) + move(219, 80) + plot(0xBD, 300, 230)
    return v


def viewports_from_points(logical=False):
    """VDU 23, 0, &9C-&9F: text and graphics viewports, origin and shifted
    origin from the last points; shown by clearing and drawing."""
    coords = [23, 0, 0xC0, 1] if logical else PIXEL_COORDS
    k = 4 if logical else 1
    def P(c, x, y):
        return plot(c, x * k, (239 - y) * k if logical else y)
    v = [22, 8, *coords, *CURSOR_OFF, 12]
    # &9D: graphics viewport 20,20 - 120,90 (points in either order).
    v += P(4, 120, 90) + P(4, 20, 20) + [23, 0, 0x9D] + gcol(0, 129) + [16]
    v += gcol(0, 2) + P(4, 0, 0) + P(5, 300, 200)
    # &9C: text viewport from 130,30 - 250,100; CLS in blue, then text.
    v += P(4, 130, 30) + P(4, 250, 100) + [23, 0, 0x9C] + colour(132) + [12] + text("Hello viewport")
    # &9E: origin at 60,150; then a rectangle 0,0 - 20,20 relative to it.
    v += [26] + P(4, 60, 150) + [23, 0, 0x9E] + gcol(0, 3) + P(4, 0, 0) + P(101, 20 * k, -20 * k if logical else 20)
    # &9F: shift the origin by 100,10 from there: viewports move too.
    v += P(4, 20, 20) + P(4, 60, 60) + [23, 0, 0x9D] + P(4, 30, 30) + P(4, 50, 50) + [23, 0, 0x9C]
    v += P(4, 100 * k // k, 10 if not logical else -10) + [23, 0, 0x9F]
    v += gcol(0, 133) + [16] + colour(134) + [12] + text("Shifted")
    v += gcol(0, 7) + P(4, 0, 0) + P(5, 200, 0)
    # Viewports that do not fit, or have no size, are ignored.
    v += P(4, 5, 5) + P(4, 5, 50) + [23, 0, 0x9D] + gcol(0, 129) + [16]
    return v


def graphics_text(logical=False):
    """VDU 5: text at the graphics cursor, in GCOL colours and modes, with
    wrapping in the graphics viewport, backspace, tabs and CLS."""
    coords = [23, 0, 0xC0, 1] if logical else PIXEL_COORDS
    k = 4 if logical else 1
    def P(c, x, y):
        return plot(c, x * k, (239 - y) * k if logical else y)
    v = [22, 8, *coords, *CURSOR_OFF, 12, 5]
    # CLS clears the text viewport and homes the graphics cursor in the
    # graphics viewport; VDU 26 then makes the text viewport active.
    v += gviewport(150 * k, (239 - 220) * k if logical else 220, 300 * k, (239 - 150) * k if logical else 150)
    v += [12] + text("home") + [26] + text("26") + [5]
    v += gcol(0, 129) + [16] + gcol(0, 2) + P(4, 4, 4) + text("Hello, graphics text")
    v += gcol(0, 3) + P(4, 10, 20) + text("OR") + gcol(1, 4) + text(" mode") + gcol(0, 7)
    # Overlapping text in each plotting mode over a bar.
    v += gcol(0, 5) + P(4, 10, 40) + P(101, 200, 50)
    for i, m in enumerate((0, 1, 2, 3, 4)):
        v += gcol(m, 6) + P(4, 12 + i * 40, 42) + text("Ab")
    # A graphics viewport: wraps at its right edge, then back to the top
    # at its bottom (no scrolling).
    v += gcol(0, 7) + gviewport(40 * k, (239 - 140) * k if logical else 140, 120 * k, (239 - 70) * k if logical else 70)
    v += gcol(0, 132) + [16] + gcol(0, 3)
    v += [30] + text("Wrapping text in a small graphics window, more than fills it.")
    # TAB, CR, LF, VT, VDU 9, backspace (8 then space), and VDU 127.
    v += [31, 2, 1] + text("T") + [13, 10] + text("cr") + [11, 9, 9] + text("up")
    v += text("XYZ") + [8, 32, 8, 32] + text("!") + [127, 127]
    v += [26, 5]
    # A relative PLOT still starts from the last point plotted.
    v += P(4, 160, 190) + text("ab") + gcol(0, 1) + plot(1, 30 * k, 0)
    # No special actions (VDU 23, 16): no wrap or newline.
    v += [23, 16, 0x40, 0] + P(4, 280, 200) + text("nowrap") + [23, 16, 0, 0]
    v += [4] + text("back")
    return v


def bitmaps(mode=8, logical=False):
    """Bitmaps (VDU 23, 27): RGBA8888 and solid from VDU 23, 27, 1 and 2;
    RGBA2222, mask and native from buffers; screen captures; drawn by
    VDU 23, 27, 3 and by PLOT &E8-&EF in each GCOL mode, clipped; and
    changed in place through their buffer."""
    k = 4 if logical else 1
    def P(c, x, y):
        return plot(c, x * k, (239 - y) * k if logical else y)
    def buf(i, data):
        return [23, 0, 0xA0, *w(i), 2] + [23, 0, 0xA0, *w(i), 0, *w(len(data))] + data
    v = [22, mode, *([23, 0, 0xC0, 1] if logical else PIXEL_COORDS), *CURSOR_OFF, 12]
    # Stripes of colours to draw over.
    for i in range(8):
        v += gcol(0, i) + P(4, i * 40, 0) + P(101, i * 40 + 39, 239)
    # Bitmap 0: 16x12 RGBA8888, a gradient with transparent diagonals.
    rgba = []
    for y in range(12):
        for x in range(16):
            rgba += [x * 16, y * 21, (x + y) * 9, 0 if (x + y) % 5 == 0 else 255]
    v += [23, 27, 0, 0, 23, 27, 1, *w(16), *w(12)] + rgba
    v += [23, 27, 3, *w(4), *w(4)] + [23, 27, 3, *w(310), *w(232)]
    # Bitmap 1: 10x6 of one colour.
    v += [23, 27, 0, 1, 23, 27, 2, *w(10), *w(6), 255, 128, 0, 255, 23, 27, 3, *w(24), *w(4)]
    # Buffer &100: 12x8 RGBA2222, transparent on the diagonal.
    v += buf(0x100, [(0xC0 if x != y else 0) | ((x * 5 + y * 3) & 0x3F) for y in range(8) for x in range(12)])
    v += [23, 27, 0x20, *w(0x100), 23, 27, 0x21, *w(12), *w(8), 1]
    # Buffer &101: 13x7 mask, made in colour 3 then drawn after GCOL 5.
    mask = []
    for y in range(7):
        bits = sum(1 << (12 - x) for x in range(13) if (x * y + x) % 3)
        mask += [bits >> 5 & 255, (bits << 3) & 255]
    v += buf(0x101, mask) + gcol(0, 3) + [23, 27, 0x20, *w(0x101), 23, 27, 0x21, *w(13), *w(7), 2] + gcol(0, 5)
    # Buffer &102: 8x8 native.
    v += buf(0x102, [0xC0 | ((x + y * 8) * 7 & 0x3F) for y in range(8) for x in range(8)])
    v += [23, 27, 0x20, *w(0x102), 23, 27, 0x21, *w(8), *w(8), 3]
    # PLOT each of them in each colour mode, over the stripes.
    for row, bid in enumerate((0xFA00, 0xFA01, 0x100, 0x101, 0x102)):
        v += [23, 27, 0x20, *w(bid)]
        y = 24 + row * 22
        for col, (g, c) in enumerate(((0, 0xED), (1, 0xED), (3, 0xED), (0, 0xEE), (0, 0xEF), (2, 0xED))):
            v += gcol(g, 6) + gcol(0, 130) + P(4, 4 + col * 50, y) + P(c, 4 + col * 50, y)
    v += gcol(0, 7)
    # A relative PLOT &E9, and mode 0 (&E8) which draws nothing.
    v += [23, 27, 0, 0] + P(4, 300, 140) + plot(0xE9, 2 * k, (-14 if logical else 14) * k // k) + P(0xE8, 280, 140)
    # Clipped by a graphics viewport.
    left, top, right, bottom = 250, 30, 290, 70
    v += gviewport(left * k, (239 - bottom) * k if logical else bottom, right * k, (239 - top) * k if logical else top)
    v += [23, 27, 0, 0] + P(0xED, 244, 26) + P(0xED, 284, 64) + [23, 27, 0x20, *w(0x101)] + P(0xED, 260, 50)
    # VDU 23, 27, 3 clips to the rectangle last used: here the text viewport.
    v += [26] + tviewport(30, 25, 36, 22) + text("Txt") + [23, 27, 0, 0, 23, 27, 3, *w(236), *w(170)] + [26]
    # Screen captures: 23, 27, 1, n, 0; 0; and 23, 27, &21, id; 0;.
    v += P(4, 4, 4) + P(4, 43, 19) + [23, 27, 1, *w(7), *w(0)] + [23, 27, 0, 7] + P(0xED, 200, 180)
    v += P(4, 20, 30) + P(4, 60, 45) + [23, 27, 0x21, *w(0x103), *w(0)] + [23, 27, 0x20, *w(0x103)] + P(0xED, 200, 205)
    # A capture cut at the right of the graphics viewport.
    v += gviewport(0, (239 - 100) * k if logical else 100, 120 * k, 0 if logical else 239)
    v += P(4, 100, 30) + P(4, 140, 50) + [23, 27, 1, *w(8), *w(0), 26, 23, 27, 0, 8] + P(0xED, 250, 205)
    # Changed in place (NOT the first bytes); cleared with its buffer.
    v += [23, 0, 0xA0, *w(0x100), 5, 0x40, *w(0), *w(6)]
    v += [23, 27, 0x20, *w(0x100)] + P(0xED, 140, 180)
    v += [23, 0, 0xA0, *w(0x102), 2, 23, 27, 0x20, *w(0x102)] + P(0xED, 160, 180)
    return v


def sprites(mode=8, cls=False, hw=False):
    """Sprites (VDU 23, 27, 4-21): frames, show/hide, moves with and
    without refresh, paint modes, mask frames, off-screen positions, drawing
    under them, and frames lost when a bitmap is replaced. With `hw`, test
    flag 2 is set and every sprite made hardware (19) as it is set up (the
    mask frame makes sprite 1 software again), and sprite 5 is an RGBA2222
    hardware sprite in XOR (the sprite shown while not active is then
    sprite 6: agon-vdp stops if it is active, see PLATFORM-VDP-BUGS.md)."""
    def spr(*cmds):
        """VDU 23, 27 commands, each a tuple of bytes."""
        return [b for c in cmds for b in (23, 27, *c)]
    def bmp(n, wd, ht, f):
        data = []
        for y in range(ht):
            for x in range(wd):
                data += f(x, y)
        return spr((0, n), (1, *w(wd), *w(ht), *data))
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12]
    hw_cmd = [(19,)] if hw else []
    if hw:
        v += [23, 0, 0xF8, *w(2), *w(1)]
    for i in range(8):
        v += gcol(0, i) + rect(i * 40, 0, i * 40 + 39, 239)
    v += bmp(0, 16, 16, lambda x, y: [255, x * 16, y * 16, 0 if (x - 8) ** 2 + (y - 8) ** 2 > 60 else 255])
    v += bmp(1, 12, 20, lambda x, y: [0, 255, (x + y) * 8, 255 if (x + y) % 3 else 0])
    v += bmp(2, 10, 10, lambda x, y: [x * 25, 0, 255, 255])
    v += [23, 0, 0xA0, *w(0x200), 2, 23, 0, 0xA0, *w(0x200), 0, *w(16)] + [0xF0, 0x0F] * 8
    v += gcol(0, 5) + spr((0x20, *w(0x200)), (0x21, *w(16), *w(8), 2))
    # Sprite 0: frames 0, 1, 2; sprite 1: the mask, in XOR; sprite 2:
    # bitmap 1, off the top left; sprite 3: a frame but not shown; sprite
    # 4: bitmap 0.
    v += spr((4, 0), (5,), *hw_cmd, (6, 0), (6, 1), (6, 2), (13, *w(20), *w(20)), (11,))
    v += spr((4, 1), (5,), *hw_cmd, (0x26, *w(0x200)), (18, 3), (13, *w(26), *w(30)), (11,))
    v += spr((4, 2), (5,), *hw_cmd, (6, 1), (13, *w(65530), *w(65532)), (11,))
    v += spr((4, 3), (5,), *hw_cmd, (6, 2), (13, *w(200), *w(200)))
    v += spr((4, 4), (5,), *hw_cmd, (6, 0), (13, *w(150), *w(100)), (11,))
    active = 5
    if hw:
        # Bitmap &201: 8x8 RGBA2222 (format 1), half transparent; sprite 5
        # in XOR (plotting mode 3, then made hardware).
        data = [0xC0 | (x * 8 + y) & 0x3F if (x + y) % 4 else 0 for y in range(8) for x in range(8)]
        v += [23, 0, 0xA0, *w(0x201), 2, 23, 0, 0xA0, *w(0x201), 0, *w(64), *data]
        v += spr((0x20, *w(0x201)), (0x21, *w(8), *w(8), 1))
        v += spr((4, 5), (5,), (0x26, *w(0x201)), (18, 3), (19,), (13, *w(36), *w(4)), (11,))
        active = 6
    v += spr((7, active))
    # Drawing goes under the sprites.
    v += gcol(0, 7) + move(0, 28) + plot(5, 319, 34)
    # Sprite 0: next frame, then frame 2 by number, moved by -4,+2, then
    # refreshed; sprite 4: moved with no refresh.
    v += spr((4, 0), (8,), (10, 2), (14, *w(65532), *w(2)), (15,))
    v += spr((4, 4), (13, *w(250), *w(150)))
    # Sprite 5 (6 with `hw`) is not active: showing it does nothing.
    v += spr((4, active), (5,), (6, 0), (13, *w(60), *w(60)), (11,), (15,))
    # Sprite 1 previous frame (it has one), refreshed.
    v += spr((4, 1), (9,), (15,))
    if cls:
        # Making bitmap 2 again takes it from sprites 0 and 3; CLS takes
        # all sprites off the screen.
        v += bmp(2, 6, 6, lambda x, y: [255, 255, 255, 255]) + spr((15,))
        v += gcol(0, 2) + move(100, 0) + plot(5, 100, 239)
        v += [12] + gcol(0, 4) + rect(0, 0, 100, 100) + spr((15,))
    else:
        # A move last, with no refresh or drawing after it.
        v += spr((4, 4), (13, *w(40), *w(150)))
    return v


def char_bitmaps(mode=8):
    """VDU 23, 0, &92: characters drawn as bitmaps, at the text and graphics
    cursors, bottom-aligned and without a background; unmapped when the
    bitmap is made again; VDU 23, 27, &40 consumes its arguments."""
    def bmp(n, wd, ht, f):
        data = []
        for y in range(ht):
            for x in range(wd):
                data += f(x, y)
        return [23, 27, 0, n, 23, 27, 1, *w(wd), *w(ht)] + data
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12]
    v += colour(129) + colour(3) + [12]
    v += bmp(0, 8, 12, lambda x, y: [255, x * 30, y * 20, 0 if x == y else 255])
    v += bmp(1, 6, 4, lambda x, y: [0, 255, 255, 255])
    v += [23, 0, 0x92, ord("A"), *w(0xFA00), 23, 0, 0x92, ord("B"), *w(0xFA01)]
    v += [23, 0, 0x92, ord("C"), *w(0xFA09)]   # no such bitmap: plain C
    v += [31, 2, 2] + text("ABCABC") + [23, 27, 0x40, 1, 2] + text("AB")
    # At the graphics cursor, in a GCOL mode.
    v += [5] + gcol(3, 2) + move(40, 60) + text("ABAB") + [4]
    # Remaking bitmap 1 unmaps B. agon-vdp draws in the background from
    # the bitmap's memory, so wait for it first (reading a pixel does).
    v += [23, 0, 0x84, *w(0), *w(0)]
    v += bmp(1, 6, 4, lambda x, y: [255, 255, 0, 255]) + [31, 2, 10] + text("ABC")
    # Text viewport clipping.
    v += [28, 10, 14, 12, 12, 31, 0, 1] + text("AAAAAA")
    return v


def affine(mode=8):
    """Affine transforms (test flag 1): bitmaps drawn through a transform
    (VDU 23, 0, &96) by PLOT &E8 and VDU 23, 27, 3, in paint modes and
    clipped; transform buffers that are not one; bitmaps made by
    transforming others (buffer command &28), with each option."""
    f = lambda x: list(struct.pack("<f", x))
    def bmp(n, wd, ht, fn):
        data = []
        for y in range(ht):
            for x in range(wd):
                data += fn(x, y)
        return [23, 27, 0, n, 23, 27, 1, *w(wd), *w(ht)] + data
    def draw(n, k, x, y):
        return [23, 27, 0, n] + plot(k, x, y)
    def use(t):
        return [23, 0, 0x96, 1, *w(t)]
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12, 23, 0, 0xF8, *w(1), *w(1)]
    for i in range(8):
        v += gcol(0, i) + rect(i * 40, 0, i * 40 + 39, 239)
    v += bmp(0, 20, 12, lambda x, y: [x * 12, y * 20, 255, 0 if x == y else 255])
    v += buf(0xFA01, 0, *w(6), *[0x0F, 0xF0, 0x3C, 0x3C, 0xFF, 0x81]) + gcol(0, 2)
    v += [23, 27, 0x20, *w(0xFA01), 23, 27, 0x21, *w(8), *w(6), 2] + gcol(0, 7)
    # 100: rotate 30 degrees and scale; 101: shear; 102: too short; 103:
    # no buffer.
    v += buf(100, 0x20, 2, 0, *f(30.0)) + buf(100, 0x20, 5, 0, *f(1.5), *f(1.25))
    v += buf(101, 0x20, 8, 0, *f(0.5), *f(0.25))
    v += buf(102, 0, *w(4), 1, 2, 3, 4)
    v += use(100) + draw(0, 0xED, 40, 20) + draw(1, 0xED, 120, 20)
    v += gcol(3, 5) + draw(0, 0xED, 200, 20) + gcol(0, 1) + draw(1, 0xEF, 260, 20)
    v += [23, 27, 0, 0, 23, 27, 3, *w(10), *w(150)]
    v += use(101) + draw(0, 0xED, 40, 90) + gcol(1, 6) + draw(1, 0xED, 120, 90)
    # Clipped by a graphics viewport.
    v += [24, *w(150), *w(80), *w(230), *w(130)] + draw(0, 0xED, 140, 70)
    v += draw(0, 0xED, 215, 115) + [26]
    # Bitmaps made by transforming: same size; resized; resized and moved;
    # a given size; from the mask; then drawn as they are.
    v += buf(0xFA02, 0x28, 0, *w(100), *w(0xFA00))
    v += buf(0xFA03, 0x28, 1, *w(100), *w(0xFA00))
    v += buf(0xFA04, 0x28, 5, *w(100), *w(0xFA00))
    v += buf(0xFA05, 0x28, 3, *w(101), *w(0xFA00), *w(30), *w(14))
    v += buf(0xFA06, 0x28, 5, *w(101), *w(0xFA01))
    v += use(65535) + gcol(0, 7)
    v += draw(2, 0xED, 10, 180) + draw(3, 0xED, 40, 180) + draw(4, 0xED, 80, 180)
    v += draw(5, 0xED, 130, 180) + draw(6, 0xED, 170, 180)
    v += draw(0, 0xED, 65532, 220)
    # Not a transform: drawn as it is, and forgotten; no buffer: as it is.
    v += use(103) + draw(0, 0xED, 200, 180) + use(102) + draw(0, 0xED, 230, 180)
    v += buf(102, 0x20, 0) + draw(0, 0xED, 260, 180)
    return v


def circle_rect_pixels(paint=3):
    """Circles in a 640x240 mode, which are drawn half as tall."""
    v = [22, 4, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    for i, (dx, dy) in enumerate(((5, 0), (0, 5), (3, 4), (8, 1), (1, 1), (10, 0), (0, 0))):
        x = 30 + i * 70
        v += move(x, 60) + plot(0x91, dx, dy) + move(x, 150) + plot(0x99, dx, dy)
    return v


def circle_grid(op, paint=0, start=0):
    """One circle (PLOT op + 1) of each radius from `start`, 32 pixels
    apart, centred in a 32 x 32 cell, rows of 10."""
    v = [22, 8, *PIXEL_COORDS, *CURSOR_OFF, 12] + gcol(paint, 15)
    for i in range(70):
        r = start + i
        if r > 15:
            break
        cx, cy = 16 + (i % 10) * 32, 16 + (i // 10) * 32 + 32
        v += move(cx, cy) + plot(op + 1, r, 0)
    return v


FOX = text("The quick brown fox jumps over the lazy dog. ")


def font_select(id, flags=0):
    return [23, 0, 0x95, 0, *w(id), flags]


def cursor_pos():
    return [23, 0, 0x82]


def mode_info():
    return [23, 0, 0x86]


def orientation(b, mode=8):
    """Text in the cursor directions of VDU 23, 16, b in a text viewport:
    wrapping, scrolling, cursor movement, TAB, relative moves and scrolls
    by direction. The cursor position and mode packets are compared."""
    v = [22, mode, *CURSOR_OFF] + tviewport(5, 20, 20, 8)
    v += colour(129) + [12] + colour(128) + [23, 16, b, 0] + mode_info()
    v += FOX * 3 + cursor_pos()
    v += [13, 10] + text("CRLF") + [8, 8, 9] + text("x") + [11] + text("up") + cursor_pos()
    v += [30] + text("home") + [31, 3, 2] + text("tab") + cursor_pos()
    v += [31, 200, 2] + text("bad") + [23, 0, 0x8C, 3, 250] + text("rel") + cursor_pos()
    for d in range(8):
        v += [23, 7, 0, d, 0] + text(str(d))
    v += [23, 7, 3, 4, 3] + [127, 127] + cursor_pos()
    v += [10] * 20 + text("end") + cursor_pos()
    v += FOX * 2 + [8] * 30 + text("back") + cursor_pos()
    return v + [23, 16, 0, 0, 31, 0, 0]


def system_font():
    """The Agon system font, from rusty-vdp's copy of it."""
    src = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../rusty-vdp/src/font.rs")
    data = []
    for line in open(src):
        line = line.strip()
        if line.startswith("[0x"):
            data += [int(x, 16) for x in line[1:line.index("]")].split(",")]
    assert len(data) == 256 * 8
    return data


def small_font():
    """A 6 x 10 font: the system font's glyphs, cut to 6 pixels, with a
    line above and below."""
    font, data = system_font(), []
    for c in range(256):
        data += [0xFC if c & 1 else 0]
        data += [b & 0xFC for b in font[c * 8:c * 8 + 8]]
        data += [0x84]
    return data


def fonts(mode=8):
    """Fonts: a copy of the system font, made taller and wider through its
    information (only characters whose glyphs are still inside the buffer:
    agon-vdp reads past it); a font from a buffer, selected with the baseline kept;
    fonts for the graphics cursor; reading characters back; clearing a
    font in use; and the mode packets after each change."""
    v = [22, mode, *CURSOR_OFF] + [23, 0, 0x95, 5, *w(100)] + font_select(100)
    v += text("Copy of system font\r\n") + mode_info()
    v += [23, 0, 0x95, 2, *w(100), 1, *w(16)] + text("Tall 16\r\n") + cursor_pos()
    v += [23, 0, 0x95, 2, *w(100), 0, *w(12)] + text("12=?\r\n") + cursor_pos()
    v += [23, 0, 0x95, 2, *w(100), 0, *w(8), 23, 0, 0x95, 2, *w(100), 1, *w(8)]
    v += bwrite(101, small_font()) + [23, 0, 0x95, 1, *w(101), 6, 10, 8, 0]
    v += text("Sys ") + font_select(101, 1) + text("small, baseline kept") + cursor_pos()
    v += [13, 10] + FOX * 2 + mode_info()
    v += [23, 0, 0x83, 1, 0, 1, 0, 23, 0, 0x83, 2, 0, 9, 0]
    v += tviewport(1, 20, 30, 15) + colour(129) + [12] + colour(128) + FOX + cursor_pos()
    v += [23, 0, 0x95, 4, *w(101)] + text(" cleared but in use") + font_select(101) + text("gone?")
    v += [26] + font_select(65535) + [31, 0, 23] + text("System again")
    v += [5] + gcol(0, 3) + move(400, 300) + font_select(100) + text("Gfx") + mode_info()
    v += [23, 0, 0x95, 2, *w(100), 1, *w(4)] + text("Squat") + [4] + text(" text")
    v += [23, 0, 0x93, *w(400), *w(300)]
    return v + [31, 0, 28]


def contexts(mode=8, with_mode=False):
    """Context stacks: save and restore, select new and old stacks,
    save-and-select, restore all, partial resets, and a mode change
    (which keeps the cursor behaviour)."""
    v = [22, mode, *CURSOR_OFF] + colour(1) + text("ctx0 red")
    v += [23, 0, 0xC8, 3] + colour(2) + tviewport(20, 10, 39, 2) + [23, 16, 2, 0] + text("saved green")
    v += [23, 0, 0xC8, 4] + text(" restored") + cursor_pos() + mode_info()
    v += [23, 0, 0xC8, 0, 1] + colour(3) + text(" in 1 yellow") + [23, 0, 0xC8, 3] + colour(5)
    v += [23, 0, 0xC8, 0, 0] + text(" back in 0") + [23, 0, 0xC8, 0, 1] + text(" 1 again")
    v += [23, 0, 0xC8, 4] + text(" 1 restored") + [23, 0, 0xC8, 5, 0] + text(" copy of 0")
    v += [23, 0, 0xC8, 3, 23, 0, 0xC8, 3] + colour(6) + [23, 0, 0xC8, 6] + text(" all restored")
    v += [23, 0, 0xC8, 1, 1, 23, 0, 0xC8, 0, 1] + text(" new 1") + [23, 0, 0xC8, 1, 1]
    v += [23, 0, 0xC8, 0, 0] + [10, 13] + colour(4) + gcol(0, 2) + [23, 16, 4, 0]
    for flags in (0x01, 0x04, 0x08, 0x10, 0x02):
        v += [23, 0, 0xC8, 2, flags] + text(f" r{flags}") + plot(69, 640, 512) + mode_info()
    v += [23, 0, 0x95, 5, *w(100)] + font_select(100) + [23, 0, 0x95, 2, *w(100), 1, *w(12)]
    v += text(" tall") + [23, 0, 0xC8, 2, 0x20] + text(" r32") + [23, 0, 0xC8, 2, 0]
    v += text(" r0") + [23, 0, 0xC8, 3, 23, 16, 8, 0] + text("down") + [23, 0, 0xC8, 4]
    if with_mode:
        v += [23, 0, 0xC8, 3, 23, 16, 8, 0, 22, mode, *CURSOR_OFF]
        v += text("After MODE") + cursor_pos() + [23, 0, 0xC8, 4] + text(" no stack")
    # Resetting the text cursor turned it back on: off, for a steady frame.
    return v + [23, 16, 0, 0, 31, 0, 25, *CURSOR_OFF]


def paged():
    """Paged mode: VDU 14, then MOS lists its help, which pauses after a
    page with no key pressed. The cursor, shown while paused, is steady."""
    return [22, 8, 23, 1, 2, 14, 12], "HELP ALL\r\n"


def copper(mode=9):
    """The copper (VDU 23, 0, &C4, with VDP variable &0310): stripes of
    every colour, then palettes 1-3 (copies of palette 0 with entries
    changed), a signal list of bands (with an empty band and a palette that
    does not exist), palette 2 deleted, and palette 0 changed through the
    copper."""
    copper = lambda *a: [23, 0, 0xC4, *a]
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12]
    n = {10: 4, 11: 2}.get(mode, 16)
    for i in range(n):
        x = i * 320 // n
        v += gcol(0, i) + rect(x, 0, x + 320 // n - 1, 239)
    v += [23, 0, 0xF8, *w(0x310), *w(1)]
    v += copper(0, *w(1)) + copper(2, *w(1), 0, 255, 255, 0) + copper(2, *w(1), 1, 0, 128, 255)
    v += copper(2, *w(2), 1, 255, 0, 255) + copper(2, *w(2), n + 2, 64, 64, 64)
    v += copper(0, *w(3)) + copper(2, *w(3), 0, 0, 0, 255)
    bands = [(30, 0), (40, 1), (20, 2), (0, 3), (50, 3), (25, 7), (30, 2)]
    data = [b for r, p in bands for b in (*w(r), *w(p))]
    v += [23, 0, 0xA0, *w(0x300), 2, 23, 0, 0xA0, *w(0x300), 0, *w(len(data)), *data]
    v += copper(3, *w(0x300))
    v += copper(1, *w(2)) + copper(2, *w(0), n - 1, 0, 255, 0)
    return v


def tiles(mode=8, size=2, map_size=0, scroll=(30, 29, 3, 5), corners=False, stage=99):
    """The tile engine (VDU 23, 0, &C2, with VDP variable &0300) over
    stripes: banks 0 and 1, tiles with transparent pixels drawn straight
    from a bank in each flip (and bank 3, which needs bank 2), then a map
    of tiles in every flip and bank, drawn through a layer scrolled by
    `scroll` (map x, y, then pixels), wrapping round the map's edges. With
    `corners`, tiles flipped in X at the layer's top left and top right,
    which agon-vdp starts at their row x offset; not with an x offset less
    than the y offset, where agon-vdp writes before the layer's buffer (see
    PLATFORM-VDP-BUGS.md)."""
    layers = lambda *a: [23, 0, 0xC2, *a]
    v = [22, mode, *PIXEL_COORDS, *CURSOR_OFF, 12]
    for i in range(8):
        v += gcol(0, i + 1) + rect(0, i * 30, 639, i * 30 + 14)
    v += [23, 0, 0xF8, *w(0x300), *w(1)]
    v += layers(0, 0, 0, 0, 0) + layers(0, 1, 0, 0, 0)
    for t in range(1, 6):
        # A diagonal gradient, its corner transparent and a dot at (1, 0).
        px = [0 if x + y < t else 0xC0 | (x * 8 + y * t * 3 + t * 5) & 0x3F for y in range(8) for x in range(8)]
        px[1] = 0xFF
        v += layers(1, 0, t, *px)
    v += layers(1, 1, 7, *[0xC0 | (0x30 if (x ^ y) & 2 else 0x03) for y in range(8) for x in range(8)])
    if stage < 1:
        return v
    # Straight from a bank: each flip, part off the screen's left and top,
    # tile 0, bank 3 (not drawn: bank 2 is not there; then drawn).
    for f in range(4):
        v += layers(6, 0, 2 + f, 0, 2 + f * 2, 25, 3, 0, f)
    v += layers(6, 0, 3, 0, 0, 0, 5, 4, 0) + layers(6, 0, 0, 0, 3, 3, 0, 0, 0)
    v += layers(0, 3, 0, 0, 0) + layers(1, 3, 1, *[0xC0 | i for i in range(64)])
    v += layers(6, 3, 1, 0, 14, 25, 0, 0, 0)
    v += layers(0, 2, 0, 0, 0) + layers(6, 3, 1, 0, 16, 25, 0, 0, 0)
    if stage < 2:
        return v
    v += layers(0x10, 0, map_size, 0, 0)
    mw, mh = [(32, 32), (32, 64), (32, 128), (64, 32), (64, 64), (64, 128), (128, 32), (128, 64), (128, 128)][map_size]
    cells = 0
    for y in range(mh):
        for x in range(mw):
            if (x * 7 + y * 3) % 5 == 0 or x in (0, mw - 1) or y in (0, mh - 1):
                if cells < 600:
                    t = 1 + (x + y) % 5
                    bank = 4 if (x + y) % 7 == 0 else 0
                    tile, attribute = (7, 4) if bank else (t, (x + 2 * y) % 4)
                    v += layers(0x11, 0, x, y, tile, attribute)
                    cells += 1
    if corners:
        x0, y0 = scroll[0], scroll[1]
        v += layers(0x11, 0, x0, y0, 2, 1) + layers(0x11, 0, (x0 + [80, 80, 40, 40][size]) % mw, y0, 3, 1)
    v += layers(0x18, 0, size, 0, 0) + layers(0x1A, 0, *scroll) + layers(0x1E, 0)
    return v


SCENARIOS = {
    "playmod-ui": playmod_ui,
    "playmod-exit": playmod_exit,
    "logical": logical,
    "paletted": paletted,
    "buffers": buffers,
    "buffers-matrix": buffers_matrix,
    "buffers-deep": buffers_deep,
    "gcol-64": lambda: gcol_modes(8, 64),
    "gcol-16": lambda: gcol_modes(0, 16),
    "gcol-4": lambda: gcol_modes(1, 4),
    "screen-read": screen_read,
    "lines": lines,
    "dotted": dotted,
    "lines-short": lines_short,
    "lines-short-solid": lambda: lines_short([23, 6, *[255] * 8]),
    "thick": thick,
    "thick-set": lambda: thick(0),
    "triangles": triangles,
    "triangles-set": lambda: triangles(0),
    "paths": paths,
    "circles": circles,
    "circles-set": lambda: circles(0),
    "ellipses": ellipses,
    "circle-grid": lambda: circle_grid(0x90),
    "circle-grid-xor": lambda: circle_grid(0x90, 3),
    "disc-grid": lambda: circle_grid(0x98),
    "disc-grid-xor": lambda: circle_grid(0x98, 3),
    "dotted-probe": dotted_probe,
    "dotted-mode": dotted_mode,
    "ellipse-probe": ellipse_probe,
    "ellipse-probe-set": lambda: ellipse_probe(0),
    "circle-rect-pixels": circle_rect_pixels,
    "big-circles": lambda: big_circles(0x90),
    "big-discs": lambda: big_circles(0x98),
    "thick-shapes": thick_shapes,
    "arcs": lambda: arc_grid(0xA0),
    "arcs-set": lambda: arc_grid(0xA0, 0),
    "segments": lambda: arc_grid(0xA8),
    "sectors": lambda: arc_grid(0xB0),
    "arc-probe": lambda: arc_probe(0xA0),
    "segment-probe": lambda: arc_probe(0xA8),
    "sector-probe": lambda: arc_probe(0xB0),
    "arc-sweep": arc_sweep,
    "fills": fills,
    "fills-4": lambda: fills(mode=1),
    "fills-origin": lambda: fills(origin=(7, 5)),
    "fills-logical": lambda: fills(logical=True),
    "floods": floods,
    "floods-xor": lambda: floods(paint=3),
    "floods-16": lambda: floods(mode=0),
    "copy-move": copy_move,
    "copy-move-4": lambda: copy_move(1),
    "viewports-from-points": viewports_from_points,
    "viewports-from-points-logical": lambda: viewports_from_points(True),
    "graphics-text": graphics_text,
    "graphics-text-logical": lambda: graphics_text(True),
    "bitmaps": bitmaps,
    "bitmaps-16": lambda: bitmaps(9),
    "bitmaps-4": lambda: bitmaps(10),
    "bitmaps-2": lambda: bitmaps(11),
    "bitmaps-logical": lambda: bitmaps(8, True),
    "sprites": sprites,
    "sprites-16": lambda: sprites(9),
    "sprites-cls": lambda: sprites(8, True),
    "hw-sprites": lambda: sprites(8, hw=True),
    "hw-sprites-16": lambda: sprites(9, hw=True),
    "hw-sprites-2": lambda: sprites(11, hw=True),
    "hw-sprites-cls": lambda: sprites(8, True, hw=True),
    "copper": copper,
    "copper-4": lambda: copper(10),
    "copper-2": lambda: copper(11),
    "copper-64": lambda: copper(8),
    "tiles-bank": lambda: tiles(stage=1),
    "tiles": tiles,
    "tiles-xoff": lambda: tiles(scroll=(30, 29, 6, 2), corners=True),
    "tiles-16": lambda: tiles(mode=0, size=0, map_size=4, scroll=(60, 50, 6, 2), corners=True),
    "tiles-25": lambda: tiles(mode=8, size=3, map_size=6, scroll=(100, 3, 7, 7), corners=True),
    "char-bitmaps": char_bitmaps,
    "char-bitmaps-4": lambda: char_bitmaps(10),
    "affine": affine,
    "affine-16": lambda: affine(9),
    "affine-2": lambda: affine(11),
    **{f"orient-{b}": (lambda b=b: orientation(b)) for b in (1, 2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 32)},
    "orient-14-16": lambda: orientation(14, 9),
    "fonts": fonts,
    "fonts-4": lambda: fonts(1),
    "contexts": contexts,
    "contexts-mode": lambda: contexts(with_mode=True),
    "paged": paged,
}


def autoexec(scenario):
    data, tail = SCENARIOS[scenario](), ""
    if isinstance(data, tuple):
        data, tail = data
    lines = ["VDU " + " ".join(map(str, data[i:i + 40])) for i in range(0, len(data), 40)]
    return "\r\n".join(lines) + "\r\n" + tail


# Scenarios the VDP never finishes, so they run for a fixed time (emu_run).
FIXED = {"paged"}


def settle(scenario):
    return None if scenario in FIXED else SETTLE


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    scenarios = sys.argv[4:] or list(SCENARIOS)
    agon = f"{emu}/firmware/firmware.bin"
    jobs = [(fw, name, s) for s in scenarios for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))]
    run_all(lambda j: run_autoexec(emu, j[0], f"{out}/{j[1]}/{j[2]}", autoexec(j[2]), settle(j[2])), jobs)
    failed = 0
    for s in scenarios:
        result = (short_run(f"{out}/agon-vdp/{s}", settle=settle(s))
                  or short_run(f"{out}/rusty-vdp/{s}", settle=settle(s))
                  or compare(f"{out}/agon-vdp/{s}", f"{out}/rusty-vdp/{s}"))
        failed += not result.endswith("OK")
        print(f"{s:14} {result}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
