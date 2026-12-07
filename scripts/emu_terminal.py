#!/usr/bin/env python3
"""Compare terminal mode between agon-vdp and rusty-vdp in flexe-agon-emulator.

Each scenario's autoexec.txt starts terminal mode (VDU 23,0,&FF), sends
terminal sequences, then hides the terminal's cursor and suspends it
(ESC _ # S! $), so the done poll after it is answered by the VDU processor
and the run can end. The final frames, and everything the VDP sent MOS (the
terminal's replies, which are raw bytes, as well as packets), must match.

The key scenarios type on the emulated PS/2 keyboard while the terminal is
on, from 14s of emulated time, once both firmwares have run the autoexec;
they are fixed runs, as nothing answers the done poll in terminal mode.
Keys are not typed while suspended: agon-vdp then races the VDU processor
and the terminal for them (PLATFORM-VDP-BUGS.md).

Not here, as agon-vdp does not have them (specification.md): 256 colours
and true colour, which the core's unit tests check.

usage: emu_terminal.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [SCENARIO ...]
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_graphics import compare_frames  # noqa: E402
from emu_run import SETTLE, run as emu_run, run_all, short_run  # noqa: E402

# Emulated seconds a fixed run (with keys) lasts.
SECONDS = 22
# When typing starts (ms), and the time between key events.
START, STEP = 14000, 50

TERMINAL = [23, 0, 0xFF]


def esc(s):
    """Bytes of `s`, with `^` for ESC."""
    return [27 if c == "^" else ord(c) for c in s]


def suspend():
    return esc("^[?25l^_#S!$")


def lines(n):
    return esc("".join(f"Line {i}\r\n" for i in range(n)))


SCENARIOS = {
    # Text, wrapping and scrolling, in mode 0's 8x19 font (80x25).
    "text": [22, 0, *TERMINAL, *lines(30), *esc("x" * 85 + "\r\n\tTab\tstops\x08\x08!"),
             *suspend()],
    # The same in mode 8's 4x6 font (80x40), and in mode 1 (8x19, 4 colours).
    "text-mode-8": [22, 8, *TERMINAL, *lines(45), *esc("^[31mred ^[42mon green"), *suspend()],
    "text-mode-1": [22, 1, *TERMINAL, *lines(5), *esc("^[34mblue ^[43mon yellow ^[97mwhite"),
                    *suspend()],
    "cursor": [22, 0, *TERMINAL, *lines(12), *esc(
        "^[3;10HA^[2BB^[3CC^[5DD^[AE^[20;70H^[KF^[10;5H^[1KG"
        "^[5;1H0123456789^[5;3H^[2P^[2@^[3X^[7;1H^[2L^[9;1H^[M"
        "^[12;20H^[J^[1;1H^[3G^[4hIN^[4l"), *suspend()],
    "scroll-region": [22, 0, *TERMINAL, *lines(20), *esc(
        "^[5;10r^[10;1H\n\nscrolled^[5;1H^MRI^[2S^[T^[r^[25;1H\nend"), *suspend()],
    "sgr": [22, 0, *TERMINAL, *esc(
        "^[1mbold^[0m ^[2mfaint^[0m ^[3mitalic^[0m ^[4munder^[0m ^[7minverse^[0m "
        "^[8mhidden^[0m ^[1;3;4mall^[0m\r\n"
        + "".join(f"^[{30 + i}m^[{47 - i}mC{i}" for i in range(8)) + "^[0m\r\n"
        + "".join(f"^[{90 + i}m^[{107 - i}mB{i}" for i in range(8)) + "^[39;49m\r\n"
        "^[1;31mbold red^[22m^[2;32mfaint green^[0m^[7;33minv^[27mnot"), *suspend()],
    "graphics": [22, 0, *TERMINAL, *esc(
        "^(0lqqqk\r\nx   x\r\nmqqqj^(B ascii\r\n"
        "^)0\x0eabcdefghijklmnopqrstuvwxyz{|}~\x0f\r\n"
        "^#6wide\r\n^#3tall\r\n^#4tall\r\n^#5normal\r\n^[4;1H^[1;3mdw"), *suspend()],
    "screen-alignment": [22, 0, *TERMINAL, *esc("^#8"), *suspend()],
    "vt52": [22, 0, *TERMINAL, *esc("^[?2l^Y%(vt52^A^D^Dup^H^J^K^Y((^Fqqq^G^<^[5;1Hansi"),
             *suspend()],
    "adm3a": [22, 0, *TERMINAL, *lines(5), *esc("^_k\x01$\x1aadm^=%(xy\x08\x08z\x0b\x0cw"
                                                "^G4rev^G0^G8und^G0"), *suspend()],
    "kaypro": [22, 0, *TERMINAL, *lines(5), *esc("^_k\x05$^=$$kay^R^Etx"), *suspend()],
    "alt-screen": [22, 0, *TERMINAL, *esc("main^[?1049halt^[?1049l back"), *suspend()],
    "alt-screen-kept": [22, 0, *TERMINAL, *esc("main^[?47halt"), *suspend()],
    "reverse-video": [22, 0, *TERMINAL, *esc("^[31mreverse ^[?5h video"), *suspend()],
    "save-restore": [22, 0, *TERMINAL, *esc("^[5;5H^[1m^7^[H^[0mtop^8saved^[?1048hx"
                                            "^[10;10H^[?1048ly"), *suspend()],
    "fabgl": [22, 0, *TERMINAL, *esc(
        "^_d\x05\x03$at^_F20;8$here^_l\x09$^_m\x01$col^_n\x00\x01$bold"
        "^_GPEN1;2;3$^_SVOL1$^_F1;12$^_iQ$^_e\x03\x00$^_h\x02\x00$x"), *suspend()],
    # FabGL's graphics (ESC _ G), drawn on the terminal's canvas.
    "fabgl-draw": [22, 0, *TERMINAL, *esc(
        "^_GPEN255;0;0$^_GLINE10;10;200;50$^_GBRUSH0;0;255$^_GFILLRECT20;60;120;120$"
        "^_GPEN0;255;0$^_GRECT130;60;230;120$^_GPENW3$^_GLINE10;150;300;200$"
        "^_GRECT320;150;400;200$^_GPENW1$^_GELLIPSE400;100;80;40$^_GFILLELLIPSE500;100;60;60$"
        "^_GPEN255;255;0$^_GPIXEL300;300$^_GPIXEL302;300$^_GELLIPSE600;300;7;5$"
        "^_GFILLRECT630;470;600;440$text"), *suspend()],
    "fabgl-paths": [22, 0, *TERMINAL, *esc(
        "^_GPEN255;0;255$^_GPATH10;250;100;250;50;320$^_GBRUSH0;255;255$"
        "^_GFILLPATH200;250;300;250;250;320$^_GFILLPATH400;250;500;300;400;350;500;250$"
        "^_GPATH20;400$^_GPATH40;400;80;440$text"), *suspend()],
    "fabgl-scroll": [22, 0, *TERMINAL, *lines(10), *esc(
        "^_GBRUSH0;0;255$^_GSCROLL0;-20$^_GSCROLL30;0$^_GSCROLL-10;5$^[5;20r^_GSCROLL0;8$"
        "^[r^[12;1Htext"), *suspend()],
    "fabgl-clear": [22, 0, *TERMINAL, *lines(3), *esc(
        "^_GPEN0;0;255$^_GBRUSH128;0;0$^_GCLEAR$text^[31mred^[0m^[44mblue^[5;1H"
        "^_GLINE0;100;100;100$"), *suspend()],
    "fabgl-mode-1": [22, 1, *TERMINAL, *esc(
        "^_GPEN255;0;0$^_GBRUSH0;255;0$^_GFILLRECT10;10;100;100$^_GLINE0;0;300;200$"
        "^_GFILLELLIPSE200;100;50;30$text"), *suspend()],
    # FabGL's sprites (ESC _ G SPRITE...): mask, RGBA2222 and RGBA8888
    # frames, moved, hidden and with a second frame.
    "fabgl-sprites": [22, 0, *TERMINAL, *lines(8), *esc(
        "^_GSPRITECOUNT4$^_GSPRITEDEF0;8;8;M;255;255;0;FF818181818181FF$"
        "^_GSPRITEDEF1;4;4;2;" + "C3F0" * 4 + "00CC" * 4 + "$"
        "^_GSPRITEDEF2;2;2;8;FF0000FF00FF00FF0000FFFFFFFFFF00$"
        "^_GSPRITEDEF0;8;8;M;0;255;255;183C7EFFFF7E3C18$"
        "^_GSPRITESET0;V;0;100;100$^_GSPRITESET1;V;0;200;100$^_GSPRITESET2;V;0;300;100$"
        "^_GSPRITESET0;V;1;110;30$^_GSPRITESET3;V;0;5;5$^_GSPRITESET1;H;0;0;0$"
        "^_GSPRITESET2;V;0;636;478$^[5;1Hover"), *suspend()],
    # VDU sprites, then the terminal's in their place.
    "fabgl-sprites-vdu": [22, 0, 23, 27, 0, 0, 23, 27, 1, 4, 0, 4, 0, *([0xFF, 0, 0, 0xFF] * 16),
                          23, 27, 4, 0, 23, 27, 5, 23, 27, 6, 0, 23, 27, 7, 1,
                          23, 27, 4, 0, 23, 27, 13, 50, 0, 50, 0, 23, 27, 11, 23, 27, 15,
                          *TERMINAL, *esc("^_GSPRITECOUNT1$^_GSPRITEDEF0;2;2;2;CCCCCCCC$"
                                          "^_GSPRITESET0;V;0;20;20$text"), *suspend()],
    # GPIOs, ADC1 and a sound: only the replies can be compared (the
    # emulator has nothing on the pins).
    "fabgl-io": [22, 0, *TERMINAL, *esc(
        "^_DI4$^_R4$^_DO2$^_W12$^_DX2$^_R2$^_A12;3;36$^_C36$^_C34$^_S1;440;100;64$io"),
        *suspend()],
    # Replies: raw bytes to MOS.
    "replies": [22, 0, *TERMINAL, *esc(
        "^[3;7H^[6n^[5n^[c^Z^_a$^_b$^_c$^[?6h^[2;10r^[6n^[?6l^[r"
        "^P$q\"p^\\^[61\"p^P$q\"p^\\^[64;1\"p^[5n"), *suspend()],
    # A suspended terminal, VDU commands, then the terminal again.
    "suspend-resume": [22, 0, *TERMINAL, *esc("first"), *suspend(),
                       *esc("VDU text\r\n"), 17, 2, *esc("in VDU colour"), *TERMINAL,
                       *esc("^[2;1Hsecond"), *suspend()],
    "quit": [22, 1, *TERMINAL, *esc("gone^_#Q!$"), *esc("after")],
    # 132 columns (allowed first), then 80 again.
    "deccolm": [22, 0, *TERMINAL, *lines(3), *esc("^[?3hnot allowed^[?40h^[?3hwide^[2;1H"),
                *esc("x" * 140), *suspend()],
    "deccolm-back": [22, 0, *TERMINAL, *esc("^[?40h^[?3hwide^[?3lnarrow"), *suspend()],
    # DECSCA'd characters survive DECSED and DECSEL, not ED.
    "selective-erase": [22, 0, *TERMINAL, *esc(
        "ab^[1\"qPROT^[0\"qcd\r\n^[1\"qP2^[0\"qxy^[1;3H^[?K^[2;1H^[?2J^[3;1Hz"), *suspend()],
    "erase-protected": [22, 0, *TERMINAL, *esc("ab^[1\"qPROT^[0\"qcd^[2K"), *suspend()],
    # A font made from a buffer: the system font copied (8x8, so 80x60).
    "font": [22, 0, 23, 0, 0x95, 5, 7, 0, 23, 0, 0x95, 1, 7, 0, 8, 8, 8, 0, *TERMINAL,
             *esc("before^_#F7$after\r\n" + "".join(f"{i} " for i in range(70))), *suspend()],
    "font-missing": [22, 0, *TERMINAL, *esc("before^_#F9$^_#Fx$after"), *suspend()],
    "hazeltine": [22, 0, *TERMINAL, *lines(5), *esc("^_k\x03$~\x11\x05\x03hz~\x0f~\x12home~x"),
                  *suspend()],
    "osborne": [22, 0, *TERMINAL, *lines(3), *esc("^_k\x04$^lund^m^l\x00und^m\x00not^=%(pos"),
                *suspend()],
    "insert-delete-lines": [22, 0, *TERMINAL, *lines(24), *esc(
        "^[5;1H^[3L^[10;1H^[2M^[3;20r^[19;1H^[5L^[r^[1;1H^[P^[@^[10@"), *suspend()],
    "wrap-off": [22, 0, *TERMINAL, *esc("^[?7l" + "y" * 90 + "^[?7h^[2;1H" + "z" * 90), *suspend()],
    "newline-mode": [22, 0, *TERMINAL, *esc("^[20habc\ndef^[20l\nghi"), *suspend()],
    "attributes-blank": [22, 0, *TERMINAL, *esc("^[8mhidden^[28m shown ^[4;8munder^[0m"), *suspend()],
    "reset": [22, 0, *TERMINAL, *esc("^[31m^[?5hgone^c^[?25lafter"), *esc("^_#S!$")],
}

# Keys: name: (VDU bytes, [(scancode, down)]).
LSHIFT, LCTRL, LALT = 0x12, 0x14, 0x11


def tap(*codes):
    return [e for c in codes for e in ((c, True), (c, False))]


def typed(s):
    """Lower case letters, digits, space and Return."""
    codes = {"a": 0x1C, "b": 0x32, "c": 0x21, "d": 0x23, "e": 0x24, "1": 0x16, "2": 0x1E,
             " ": 0x29, "\r": 0x5A}
    return tap(*(codes[c] for c in s))


ARROWS = tap(0xE075, 0xE072, 0xE074, 0xE06B)
EDITING = tap(0xE06C, 0xE069, 0xE07D, 0xE07A, 0xE070, 0xE071)
FKEYS = tap(0x05, 0x06, 0x04, 0x0C, 0x03, 0x0B, 0x83, 0x0A, 0x01, 0x09, 0x78, 0x07)
KEYPAD = tap(0x77, 0x6C, 0x75, 0x7D, 0x6B, 0x73, 0x74, 0x69, 0x72, 0x7A, 0x70, 0x71, 0xE05A)

KEY_SCENARIOS = {
    "keys": ([22, 0, *TERMINAL, *esc("^[?25lkeys")],
             typed("abc 12\r") + ARROWS + EDITING + FKEYS + tap(0x66, 0x0D, 0x76)
             + [(LSHIFT, True)] + typed("ab") + [(LSHIFT, False)]
             + [(LCTRL, True)] + typed("c") + [(LCTRL, False)]),
    # Application cursor keys, keypad application mode, newline mode,
    # backarrow; then num lock off, for the keypad's cursor keys.
    "keys-modes": ([22, 0, *TERMINAL, *esc("^[?25l^[?1h^=^[20h^[?67h")],
                   ARROWS + EDITING + typed("\r") + tap(0x66) + KEYPAD + tap(0x77) + KEYPAD),
    "keys-vt52": ([22, 0, *TERMINAL, *esc("^[?25l^[?2l^=")], ARROWS + KEYPAD + tap(0x77) + KEYPAD),
    "keys-adm3a": ([22, 0, *TERMINAL, *esc("^[?25l^_k\x01$")], ARROWS + EDITING + typed("ab")),
    "keys-no-repeat": ([22, 0, *TERMINAL, *esc("^[?25l^[?8l")],
                       [(0x1C, True)] * 3 + [(0x1C, False)] + [(0x1C, True)] * 2
                       + [(0x1C, False)]),
    # XOFF from the eZ80 holds keys back; XON lets them go again.
    "keys-xoff": ([22, 0, *TERMINAL, *esc("^[?25l\x13")], typed("ab")),
    "keys-xon": ([22, 0, *TERMINAL, *esc("^[?25l\x13\x11")], typed("ab")),
    # The emergency exit, then keys to MOS again. The cursor flashes at the
    # prompt after it, in a different phase in each firmware, so only what
    # was sent to MOS is compared.
    "ctrl-alt-f12": ([22, 1, *TERMINAL, *esc("^[?25lterm")],
                     [(LCTRL, True), (LALT, True), (0x07, True), (0x07, False), (LALT, False),
                      (LCTRL, False)] + typed("ab")
                     # £ (shifted 3, UK): code page 437's, as FabGL left it.
                     + [(LSHIFT, True), (0x26, True), (0x26, False), (LSHIFT, False)]),
}


# Mouse: name: (VDU bytes, [(ms, dx, dy, wheel, buttons)]). The moves come
# while the terminal waits (FabGL's delay), and are far enough apart not to
# be accelerated.
MOUSE_SCENARIOS = {
    "fabgl-mouse": ([22, 0, *TERMINAL, *esc("^[?25l^_H1$^_Y12000$^_M$moved")],
                    [(9500, 30, 20, 0, 0), (10100, -5, -40, 1, 0), (10700, 0, 0, 0, 5)]),
    "fabgl-mouse-hide": ([22, 0, *TERMINAL, *esc("^[?25l^_H1$^_Y12000$^_H0$^_M$hidden")],
                         [(9500, 30, 20, 0, 0)]),
}


def mouse_script(events):
    return "".join(f"{ms} {dx} {dy} {dz} {b}\n" for ms, dx, dy, dz, b in events)


def to_mos(path):
    """What the VDP sent MOS: packets (but general polls, which depend on
    timing) and the raw bytes between them (the terminal's)."""
    try:
        d = open(path, "rb").read()
    except OSError:
        return []
    out, raw, i = [], b"", 0
    while i < len(d):
        if d[i] & 0x80 and i + 1 < len(d):
            if raw:
                out.append("raw " + raw.hex())
                raw = b""
            if d[i] != 0x80:
                out.append(d[i:i + 2 + d[i + 1]].hex())
            i += 2 + d[i + 1]
        else:
            raw += d[i:i + 1]
            i += 1
    if raw:
        out.append("raw " + raw.hex())
    return out


def compare(a, b, frames=True):
    result = compare_frames(f"{a}/final.ppm", f"{b}/final.ppm") if frames else "OK"
    pa, pb = to_mos(f"{a}/vdp-to-mos.bin"), to_mos(f"{b}/vdp-to-mos.bin")
    if pa != pb:
        first = next((i for i, (x, y) in enumerate(zip(pa, pb)) if x != y), min(len(pa), len(pb)))
        result += f", sent to MOS differs from #{first}: {pa[first:first + 3]} vs {pb[first:first + 3]}"
    return result


def autoexec(data):
    return "\r\n".join("VDU " + " ".join(map(str, data[i:i + 40]))
                       for i in range(0, len(data), 40)) + "\r\n"


def key_script(events):
    lines = ["# ms code d/u"]
    for i, (code, down) in enumerate(events):
        lines.append(f"{START + i * STEP} {code:x} {'d' if down else 'u'}")
    return "\n".join(lines) + "\n"


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    names = sys.argv[4:] or [*SCENARIOS, *KEY_SCENARIOS, *MOUSE_SCENARIOS]
    agon = f"{emu}/firmware/firmware.bin"
    os.makedirs(out, exist_ok=True)
    for n in names:
        if n in KEY_SCENARIOS:
            assert START + len(KEY_SCENARIOS[n][1]) * STEP < SECONDS * 1000 - 1000, n
            with open(f"{out}/{n}.keys", "w") as f:
                f.write(key_script(KEY_SCENARIOS[n][1]))
        if n in MOUSE_SCENARIOS:
            with open(f"{out}/{n}.mouse", "w") as f:
                f.write(mouse_script(MOUSE_SCENARIOS[n][1]))

    def job(j):
        fw, name, n = j
        if n in KEY_SCENARIOS:
            emu_run(emu, fw, f"{out}/{name}/{n}",
                    {"autoexec.txt": autoexec(KEY_SCENARIOS[n][0])}, seconds=SECONDS,
                    settle=None, keys=f"{out}/{n}.keys")
        elif n in MOUSE_SCENARIOS:
            emu_run(emu, fw, f"{out}/{name}/{n}",
                    {"autoexec.txt": autoexec(MOUSE_SCENARIOS[n][0])}, seconds=SECONDS,
                    settle=None, mouse=f"{out}/{n}.mouse")
        else:
            # The VDU cursor off, once back at the VDU processor.
            emu_run(emu, fw, f"{out}/{name}/{n}",
                    {"autoexec.txt": autoexec([*SCENARIOS[n], 23, 1, 0])}, seconds=SECONDS)

    run_all(job, [(fw, name, n) for n in names
                  for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))])
    failed = 0
    for n in names:
        settle = None if n in KEY_SCENARIOS or n in MOUSE_SCENARIOS else SETTLE
        result = (short_run(f"{out}/agon-vdp/{n}", SECONDS, settle)
                  or short_run(f"{out}/rusty-vdp/{n}", SECONDS, settle)
                  or compare(f"{out}/agon-vdp/{n}", f"{out}/rusty-vdp/{n}",
                             frames=n != "ctrl-alt-f12"))
        failed += not result.endswith("OK")
        print(f"{n:18} {result}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
