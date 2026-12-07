#!/usr/bin/env python3
"""Compare the mouse between agon-vdp and rusty-vdp in flexe-agon-emulator.

For each scenario, MOS runs an autoexec.txt of mouse commands (VDU 23,0,&89
and the mouse's VDP variables), with an emulated PS/2 mouse that moves as
the scenario's script says, or with none connected. The packets sent to MOS
(mouse packets above all) and the final frames, mouse cursor included, must
match.

Scripted movements start once both firmwares have run the autoexec (from
14s of emulated time), and are 0.6s apart, so no acceleration applies:
vdp-gl accelerates by the time between reports as they reach it, which
differs between the firmwares by a few milliseconds.

usage: emu_mouse.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [SCENARIO ...]
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_graphics import compare, w  # noqa: E402
from emu_run import SETTLE, run as emu_run, run_all, short_run  # noqa: E402

# Emulated seconds a run with a moving mouse lasts.
SECONDS = 24
# When scripted movement starts (ms), and the time between movements.
START, STEP = 14000, 600


def mouse(cmd, *args):
    return [23, 0, 0x89, cmd, *args]


def setvar(var, value):
    """VDU 23,0,&F8: set a VDP variable."""
    return [23, 0, 0xF8, *w(var), *w(value)]


def moves(*events):
    """A mouse script: (dx, dy, wheel, buttons) a step apart."""
    lines = ["# ms dx dy wheel buttons"]
    for i, (dx, dy, dz, b) in enumerate(events):
        lines.append(f"{START + i * STEP} {dx} {dy} {dz} {b}")
    return "\n".join(lines) + "\n"


# Around the screen, buttons down and up, the wheel both ways, and off
# every edge (agon-vdp keeps the mouse on screen).
WANDER = moves((10, 5, 0, 0), (0, 0, 0, 1), (-20, -30, 0, 1), (0, 0, 0, 0), (0, 0, 1, 2),
               (0, 0, -1, 4), (100, 100, 0, 0), (127, 127, 0, 0), (127, 127, 0, 0),
               (-127, -127, 0, 0), (-127, -127, 0, 0), (-127, -127, 0, 0), (-127, -127, 0, 0),
               (-127, -127, 0, 0), (30, 40, 0, 0))


def cursor_bitmap():
    """Bitmap 3, an 8x8 RGBA8888 diamond, as a mouse cursor with its
    hotspot in the middle."""
    px = []
    for y in range(8):
        for x in range(8):
            inside = abs(x - 3.5) + abs(y - 3.5) <= 4
            px += [255, 64 * (y % 4), 0, 255] if inside else [0, 0, 0, 0]
    return [23, 27, 0, 3, 23, 27, 1, *w(8), *w(8), *px, 23, 27, 0x40, 4, 4]


def background():
    """Something for the cursor to be over."""
    return [17, 129, 12, 17, 2, *map(ord, "Mouse test"), 18, 0, 3, 25, 4, *w(100), *w(100),
            25, 0x65, *w(900), *w(700)]


# name: (VDU bytes, mouse script or "connected" or None, fixed run)
SCENARIOS = {
    # No mouse connected: agon-vdp's commands fail (slowly), but it still
    # reports where the mouse is.
    "none": (lambda: [22, 8, *background(), *mouse(0), *mouse(4, *w(640), *w(512)),
                      *mouse(3, *w(5)), *mouse(6, 100), *mouse(7, 3), *mouse(8, 2),
                      *mouse(1), *mouse(5, *w(0), *w(0), *w(100), *w(100))], None, False),
    "none-reset": (lambda: [22, 8, *mouse(2), *mouse(4, *w(100), *w(200))], None, False),
    # A mouse doing nothing.
    "still": (lambda: [22, 8, *background(), *mouse(0), *mouse(3, *w(2)),
                       *mouse(4, *w(320), *w(800))], "connected", False),
    "settings": (lambda: [22, 8, *mouse(0), *mouse(6, 100), *mouse(6, 55), *mouse(7, 3),
                          *mouse(7, 4), *mouse(8, 2), *mouse(8, 0), *mouse(9, *w(256)),
                          *mouse(10, *w(10000), 0), *mouse(1)], "connected", False),
    # Moving, in OS coordinates, then pixels, then with an origin.
    "wander": (lambda: [22, 8, *background(), *mouse(0)], WANDER, True),
    "wander-pixels": (lambda: [22, 8, *background(), 23, 0, 0xC0, 0, *mouse(0),
                               *mouse(3, *w(11))], WANDER, True),
    "wander-origin": (lambda: [22, 8, *background(), 29, *w(200), *w(100), *mouse(0),
                               *mouse(3, *w(1))], WANDER, True),
    "wander-mode-1": (lambda: [22, 1, *background(), *mouse(0), *mouse(3, *w(18))], WANDER, True),
    # A cursor of one's own, then hidden and shown.
    "cursor": (lambda: [22, 8, *background(), *cursor_bitmap(), *mouse(0),
                        *mouse(3, *w(0xFA03))], WANDER, True),
    "cursor-hidden": (lambda: [22, 8, *background(), *cursor_bitmap(), *mouse(0),
                               *mouse(3, *w(0xFA03)), *mouse(3, *w(0x1234))], WANDER, True),
    # Set through the VDP variables: position, cursor, enabled.
    "variables": (lambda: [22, 8, *background(), *setvar(0x248, 1), *setvar(0x242, 50),
                           *setvar(0x243, 60), *setvar(0x241, 3)], "connected", False),
    # Reset with a mouse: as agon-vdp, it shows the cursor but leaves the
    # mouse disabled, so the movement goes nowhere.
    "reset": (lambda: [22, 8, *background(), *mouse(2)], WANDER, True),
    # A mode change while enabled moves the mouse to the middle.
    "mode-change": (lambda: [22, 8, *mouse(0), *mouse(4, *w(10), *w(10)), 22, 9],
                    "connected", False),
}


def autoexec(scenario):
    # Text cursor off (after any mode change): its flashing differs in
    # phase between the firmwares.
    data = [*SCENARIOS[scenario][0](), 23, 1, 0]
    return "\r\n".join("VDU " + " ".join(map(str, data[i:i + 40]))
                       for i in range(0, len(data), 40)) + "\r\n"


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    scenarios = sys.argv[4:] or list(SCENARIOS)
    agon = f"{emu}/firmware/firmware.bin"
    os.makedirs(out, exist_ok=True)
    scripts = {}
    for s in scenarios:
        script = SCENARIOS[s][1]
        if script and script != "connected":
            path = f"{out}/{s}.mouse"
            with open(path, "w") as f:
                f.write(script)
            script = path
        scripts[s] = script

    def settle(s):
        return None if SCENARIOS[s][2] else SETTLE

    def job(j):
        fw, name, s = j
        emu_run(emu, fw, f"{out}/{name}/{s}", {"autoexec.txt": autoexec(s)}, seconds=SECONDS,
                settle=settle(s), mouse=scripts[s])

    run_all(job, [(fw, name, s) for s in scenarios
                  for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))])
    failed = 0
    for s in scenarios:
        result = (short_run(f"{out}/agon-vdp/{s}", SECONDS, settle(s))
                  or short_run(f"{out}/rusty-vdp/{s}", SECONDS, settle(s))
                  or compare(f"{out}/agon-vdp/{s}", f"{out}/rusty-vdp/{s}"))
        failed += not result.endswith("OK")
        print(f"{s:14} {result}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
