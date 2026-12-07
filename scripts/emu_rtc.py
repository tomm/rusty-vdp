#!/usr/bin/env python3
"""Compare the real-time clock between agon-vdp and rusty-vdp in
flexe-agon-emulator.

For each scenario, MOS runs an autoexec.txt that sets the clock (VDU
23,0,&87,1, or the RTC's VDP variables) and reads it back (VDU 23,0,&87,0).
The time packets sent to MOS must match, but for the seconds, which may be a
little apart (the firmwares take different times to boot and run the
script). The scenarios set times well clear of a minute's end.

usage: emu_rtc.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [SCENARIO ...]
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_graphics import packets, w  # noqa: E402
from emu_run import run as emu_run, run_all, short_run  # noqa: E402

# How far apart the seconds read may be: more at boot, as the firmwares
# take different times to start.
SLACK = 3
BOOT_SLACK = 15


def set_time(year, month, day, hour, minute, second):
    """VDU 23,0,&87,1: the year as a byte offset from 1980."""
    return [23, 0, 0x87, 1, (year - 1980) & 255, month, day, hour, minute, second]


READ = [23, 0, 0x87, 0]


def setvar(var, value):
    """VDU 23,0,&F8: set a VDP variable."""
    return [23, 0, 0xF8, *w(var), *w(value)]


SCENARIOS = {
    # The clock from boot: agon-vdp reads it as 2036-01-01 (a system time
    # of 0, with ESP32Time's overflow flag overwritten by vdp-gl's ULP).
    "boot": lambda: READ,
    "set": lambda: [*set_time(2026, 12, 10, 13, 45, 0), *READ,
                    *set_time(2024, 2, 29, 23, 15, 10), *READ,
                    *set_time(1980, 1, 1, 0, 0, 5), *READ],
    # Out of range values carry over, as mktime does.
    "carry": lambda: [*set_time(2023, 2, 31, 10, 0, 0), *READ,
                      *set_time(2023, 12, 31, 24, 0, 0), *READ,
                      *set_time(2023, 0, 15, 0, 70, 0), *READ,
                      *set_time(2023, 13, 0, 0, 0, 0), *READ],
    # Years from 1970 to 2107 can be set; earlier ones are ignored.
    "years": lambda: [*set_time(2026, 6, 1, 12, 0, 0), *set_time(1969, 6, 1, 12, 0, 0), *READ,
                      *set_time(1970, 6, 1, 12, 0, 0), *READ,
                      *set_time(2035, 12, 31, 12, 0, 0), *READ,
                      *set_time(2036, 1, 1, 12, 0, 0), *READ,
                      *set_time(2050, 6, 15, 12, 0, 0), *READ,
                      *set_time(2100, 3, 1, 12, 0, 0), *READ,
                      *set_time(2107, 12, 31, 12, 0, 0), *READ],
    # The VDP variables, each set after the time.
    "vars": lambda: [*set_time(2026, 7, 20, 13, 45, 0), *setvar(0x203, 9), *READ,
                     *setvar(0x202, 3), *READ, *setvar(0x204, 30), *READ,
                     *setvar(0x205, 20), *READ, *setvar(0x201, 12), *READ,
                     *setvar(0x200, 2030), *READ, *setvar(0x206, 500),
                     *setvar(0x207, 1), *setvar(0x208, 100), *READ],
    # The year through a VDP variable, outside 1970-2107.
    "var-years": lambda: [*set_time(2026, 7, 20, 13, 45, 0), *setvar(0x201, 7),
                          *setvar(0x200, 1960), *READ, *setvar(0x201, 7), *setvar(0x200, 2040),
                          *READ, *setvar(0x201, 7), *setvar(0x200, 2200), *READ,
                          *setvar(0x201, 7), *setvar(0x200, 1901), *READ],
}


def decode(packet):
    """A time packet's fields, or None if it is not one."""
    b = bytes.fromhex(packet)
    if b[0] != 0x87 or len(b) != 8:
        return None
    bits = int.from_bytes(b[2:6], "little")
    return {"month": bits & 15, "day": bits >> 4 & 31, "weekday": bits >> 9 & 7,
            "yearday": bits >> 12 & 511, "hour": bits >> 21 & 31, "minute": bits >> 26,
            "second": b[6], "year": 1980 + b[7]}


def times(out):
    return [t for t in map(decode, packets(f"{out}/vdp-to-mos.bin")) if t]


def reads(scenario):
    """How many times the scenario reads the clock."""
    d = SCENARIOS[scenario]()
    return sum(d[i:i + 4] == READ for i in range(len(d)))


def compare(a, b, n, slack):
    """The time packets of runs `a` and `b`, at least `n` of them."""
    ta, tb = times(a), times(b)
    if len(ta) != len(tb) or len(ta) < n:
        return f"time packets: {len(ta)} vs {len(tb)}, {n} expected"
    for i, (x, y) in enumerate(zip(ta, tb)):
        if abs(x["second"] - y["second"]) > slack or \
                {**x, "second": 0} != {**y, "second": 0}:
            return f"time #{i} differs: {x} vs {y}"
    return "OK"


def autoexec(scenario):
    data = SCENARIOS[scenario]()
    return "\r\n".join("VDU " + " ".join(map(str, data[i:i + 40]))
                       for i in range(0, len(data), 40)) + "\r\n"


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    scenarios = sys.argv[4:] or list(SCENARIOS)
    agon = f"{emu}/firmware/firmware.bin"
    os.makedirs(out, exist_ok=True)

    def job(j):
        fw, name, s = j
        emu_run(emu, fw, f"{out}/{name}/{s}", {"autoexec.txt": autoexec(s)})

    run_all(job, [(fw, name, s) for s in scenarios
                  for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))])
    failed = 0
    for s in scenarios:
        a, b = f"{out}/agon-vdp/{s}", f"{out}/rusty-vdp/{s}"
        result = short_run(a) or short_run(b) or compare(a, b, reads(s), BOOT_SLACK if s == "boot" else SLACK)
        failed += result != "OK"
        print(f"{s:10} {result}")
        if os.environ.get("EMU_RTC_VERBOSE"):
            for x, y in zip(times(a), times(b)):
                print(f"    {x}\n    {y}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
