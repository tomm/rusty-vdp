#!/usr/bin/env python3
"""Compare keyboard layouts between agon-vdp and rusty-vdp in flexe-agon-emulator.

For each MOS region (VDU 23,0,&81,region: 0-17, and 18, which is UK), in
one run (`region-N`), keys are typed at the MOS prompt on the emulated PS/2
keyboard: every
single-byte scan code a layout gives a character, plain, with Shift, with
Caps Lock on, with AltGr and with Shift-AltGr; the layout's dead keys
(found in rusty-vdp's tables, generated from FabGL's) followed by the E
key, which they combine with. Numbers typed with left Alt and the keypad
are a scenario of their own (`altnum`). The emulator takes at most 1024
key events a run. Everything the VDP sent MOS (the keycode packets), and
the final frames (MOS's echo of the keys), must match.

Typing starts at 14s of emulated time, once both firmwares are at the
prompt; the runs are fixed length, as long as their typing takes. Runs of
agon-vdp are cached (emu_run.py), so only rusty-vdp's are run again until
a scenario changes.

usage: emu_keyboard_layouts.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [SCENARIO ...]
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_run import run as emu_run, run_all, short_run  # noqa: E402
from emu_terminal import autoexec, compare  # noqa: E402

# When typing starts (ms), and the time between key events.
START, STEP = 14000, 20

LSHIFT, LALT, CAPS = 0x12, 0x11, 0x58
ALTGR = 0xE011
E_KEY = 0x24

# Every single-byte scan code with a character in some layout: the main
# block, the ISO key (0x61) and the Japanese and Brazilian ones. Not
# Return, Escape, Tab or Backspace, which MOS's line editor acts on.
KEYS = [0x0E, 0x16, 0x1E, 0x26, 0x25, 0x2E, 0x36, 0x3D, 0x3E, 0x46, 0x45, 0x4E, 0x55, 0x6A,
        0x15, 0x1D, 0x24, 0x2D, 0x2C, 0x35, 0x3C, 0x43, 0x44, 0x4D, 0x54, 0x5B, 0x5D,
        0x1C, 0x1B, 0x23, 0x2B, 0x34, 0x33, 0x3B, 0x42, 0x4B, 0x4C, 0x52,
        0x61, 0x1A, 0x22, 0x21, 0x2A, 0x32, 0x31, 0x3A, 0x41, 0x49, 0x4A, 0x51,
        0x29, 0x13, 0x64, 0x67, 0x87]


def tap(*codes):
    return [e for c in codes for e in ((c, True), (c, False))]


def parse_layouts():
    """The layouts, from rusty-vdp's tables (generated from FabGL's):
    {static name: {inherited, scancodes, alternates, dead_keys}}, and the
    static name of each region's."""
    text = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "rusty-vdp",
                             "src", "keyboard", "layouts.rs")).read()
    layouts = {}
    for name, body in re.findall(r"pub static (\w+): LayoutDef = LayoutDef \{(.*?)\n\};", text, re.S):
        inh = re.search(r"inherited: (?:Some\(&(\w+)\)|None)", body).group(1)
        sc = re.search(r"\n    scancodes: &\[(.*?)\n    \],", body, re.S).group(1)
        alts = re.search(r"alternates: &\[(.*?)\n    \],", body, re.S).group(1)
        dead = re.search(r"dead_keys: &\[(.*?)\],", body).group(1)
        layouts[name] = {
            "inherited": inh,
            "scancodes": [(int(c, 16), int(v)) for c, v in re.findall(r"\((0x\w+), (\d+)", sc)],
            "alternates": [(int(r), c == "true", la == "true", ra == "true", sh == "true", int(v))
                           for r, c, la, ra, sh, v in re.findall(
                               r"req: (\d+) .*?ctrl: (\w+), lalt: (\w+), ralt: (\w+), "
                               r"shift: (\w+), vk: (\d+)", alts)],
            "dead_keys": [int(v) for v in re.findall(r"(\d+) /\*", dead)],
        }
    regions = re.findall(r"&(\w+),", re.search(r"pub static REGIONS.*?\];", text, re.S).group(0))
    return layouts, regions


LAYOUTS, REGION_LAYOUTS = parse_layouts()


def is_dead(name, code, shift, altgr):
    """Whether `code` with these modifiers is one of the layout's dead keys
    (FabGL's lookup, but not what depends on other keys held)."""
    def chain(n):
        while n:
            yield LAYOUTS[n]
            n = LAYOUTS[n]["inherited"]
    vk = next((v for lay in chain(name) for c, v in lay["scancodes"] if c == code), 0)
    vk = next((v for lay in chain(name) for r, c, la, ra, sh, v in lay["alternates"]
               if r == vk and not c and not la and ra == altgr and sh == shift), vk)
    return vk != 0 and vk in LAYOUTS[name]["dead_keys"]


def typed(name, code, shift=False, altgr=False):
    """`code` tapped (with AltGr held, if `altgr`; Shift is held around a
    whole pass), then, if it is a dead key, the E key, which it combines
    with."""
    events = tap(code)
    if altgr:
        events = [(ALTGR, True)] + events + [(ALTGR, False)]
    if is_dead(name, code, shift, altgr):
        events += tap(E_KEY)
    return events


def alt_number(digits):
    """A number typed on the keypad (num lock off) with left Alt held."""
    pad = {"0": 0x70, "1": 0x69, "2": 0x72, "3": 0x7A, "4": 0x6B, "5": 0x73, "6": 0x74,
           "7": 0x6C, "8": 0x75, "9": 0x7D}
    return [(LALT, True)] + tap(*(pad[d] for d in digits)) + [(LALT, False)]


def region(r):
    """Every key, plain, with Shift, with Caps Lock on, with AltGr and with
    Shift-AltGr; under the emulator's 1024 key events."""
    name = REGION_LAYOUTS[r] if r < len(REGION_LAYOUTS) else "UK"
    shifted = lambda altgr: ([(LSHIFT, True)]
                             + [e for k in KEYS for e in typed(name, k, True, altgr)]
                             + [(LSHIFT, False)])
    return ([e for k in KEYS for e in typed(name, k)]
            + shifted(False)
            # Shift let go before the key.
            + [(LSHIFT, True), (0x16, True), (LSHIFT, False), (0x16, False)]
            + tap(CAPS) + [e for k in KEYS for e in typed(name, k)] + tap(CAPS)
            + [e for k in KEYS for e in typed(name, k, altgr=True)]
            + shifted(True))


def alt_numbers():
    # 'A', 233, 300 (which wraps to 44), and Alt with another key.
    return (alt_number("65") + alt_number("233") + alt_number("300")
            + [(LALT, True)] + tap(0x69, 0x1C) + [(LALT, False)])


REGIONS = range(19)
SCENARIOS = {f"region-{r}": (r, region(r)) for r in REGIONS}
# The character's down and up packets are sent together, and MOS's line
# editor sometimes misses it then (on either VDP): its screen is not
# compared, only the packets.
SCENARIOS["altnum"] = (0, alt_numbers())


def key_script(events):
    lines = ["# ms code d/u"]
    for i, (code, down) in enumerate(events):
        lines.append(f"{START + i * STEP} {code:x} {'d' if down else 'u'}")
    return "\n".join(lines) + "\n"


def seconds(events):
    """How long a run typing `events` lasts (emulated s): the typing and 2s."""
    return -(-(START + len(events) * STEP) // 1000) + 2


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    names = sys.argv[4:] or list(SCENARIOS)
    agon = f"{emu}/firmware/firmware.bin"
    os.makedirs(out, exist_ok=True)
    for n in names:
        events = SCENARIOS[n][1]
        # flexe-agon-emulator's limit (AGON_FLEXE_KEYS).
        assert len(events) <= 1024, (n, len(events))
        with open(f"{out}/{n}.keys", "w") as f:
            f.write(key_script(events))

    def job(j):
        fw, name, n = j
        # The layout, the screen cleared (of the VDPs' banners, which
        # differ) and the VDU cursor off.
        emu_run(emu, fw, f"{out}/{name}/{n}",
                {"autoexec.txt": autoexec([23, 0, 0x81, SCENARIOS[n][0], 12, 23, 1, 0])},
                seconds=seconds(SCENARIOS[n][1]), settle=None, keys=f"{out}/{n}.keys")

    run_all(job, [(fw, name, n) for n in names
                  for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))])
    failed = 0
    for n in names:
        s = seconds(SCENARIOS[n][1])
        result = (short_run(f"{out}/agon-vdp/{n}", s, None)
                  or short_run(f"{out}/rusty-vdp/{n}", s, None)
                  or compare(f"{out}/agon-vdp/{n}", f"{out}/rusty-vdp/{n}",
                             frames=n != "altnum"))
        failed += not result.endswith("OK")
        print(f"{n:10} {result}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
