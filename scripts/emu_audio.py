#!/usr/bin/env python3
"""Compare audio between agon-vdp and rusty-vdp in flexe-agon-emulator.

For each scenario, MOS runs an autoexec.txt that plays sounds through
VDU 23, 0, &85 (and VDU 7); the emulator captures every sample the
firmware's I2S0 DMA sends to the DAC (audio.raw). The sound in the two
captures is aligned and compared.

MOS rings the bell (VDU 7) as it starts, just before autoexec.txt. So each
autoexec first pauses, by sending NUL bytes (which do nothing) for longer
than the bell lasts, and the first sound in each capture is skipped.

They cannot be identical byte for byte everywhere: agon-vdp's 1 ms audio
task runs on wall-clock time while its mixer fills 64-sample DMA buffers,
so its notes start, end and step their envelopes on 64-sample boundaries;
rusty-vdp steps every 16.384 samples exactly. So:

- exact: steady sounds must match sample for sample (allowing for the
  differing ends), and last as long within a buffer or so;
- envelope: sounds whose level changes over time must match in pitch and
  follow the same level curve, 5 ms window by window, within a tolerance
  plus what a step a buffer later would make at the curve's slope;
- levels: notes on several channels, started at slightly different times
  by each, must mix to the same set of levels.

usage: emu_audio.py EMU_DIR RUSTY_FIRMWARE OUT_DIR [SCENARIO ...]
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from emu_run import run as emu_run, run_all, short_run  # noqa: E402

SILENCE = 127
RATE = 16384
# Samples per comparison window: 5 ms.
WINDOW = 82
# Allowed difference in sound length, samples: agon-vdp's 64-sample
# buffers plus a 1 ms tick either way.
LENGTH_TOLERANCE = 64 + 2 * 17
# Allowed difference in a window's mean level (out of 127), on top of what
# a step one 64-sample buffer later would make at the curve's local slope.
LEVEL_TOLERANCE = 3
BUFFER = 64


def w(n):
    """A 16-bit argument as VDU bytes."""
    return f"{n & 255} {n >> 8 & 255}"


def w24(n):
    return f"{n & 255} {n >> 8 & 255} {n >> 16 & 255}"


def audio(channel, command, *args):
    return " ".join(["VDU 23 0 133", str(channel), str(command), *map(str, args)])


def play(channel, volume, frequency, duration):
    return audio(channel, 0, volume, w(frequency), w(duration))


def data_lines(prefix, data):
    """VDU lines sending `prefix` then `data`, short enough for MOS."""
    lines = [prefix]
    for i in range(0, len(data), 40):
        lines.append("VDU " + " ".join(str(b) for b in data[i:i + 40]))
    return lines


# A signed 8-bit sample: two cycles of a lopsided wave, 512 bytes.
SAMPLE = bytes((((i * 7) % 256) - 128 if i % 256 < 200 else 90) & 255 for i in range(512))
# An unsigned one for tuning: a 64-step ramp, 256 bytes.
RAMP = bytes((i % 64) * 4 for i in range(256))

SCENARIOS = {
    "bell": ("exact", ["VDU 7"]),
    "square": ("exact", [play(0, 100, 440, 500)]),
    "triangle": ("exact", [audio(1, 4, 1), play(1, 100, 440, 500)]),
    "sawtooth": ("exact", [audio(2, 4, 2), play(2, 127, 300, 500)]),
    "sine": ("exact", [audio(0, 4, 3), play(0, 120, 523, 500)]),
    "noise": ("exact", [audio(0, 4, 4), play(0, 100, 440, 300)]),
    "vicnoise": ("exact", [audio(0, 4, 5), play(0, 100, 100, 300)]),
    # Three notes started by three commands: how far apart they start
    # depends on when each lands relative to the 1 ms tick (and in
    # agon-vdp, its 64-sample buffers), so the mix cannot match sample for
    # sample. Square waves mix to a fixed set of levels whatever their
    # phases, which checks the mixer's scaling exactly.
    "chord": ("levels", [
        play(0, 100, 262, 400), play(1, 80, 330, 400), play(2, 60, 392, 400),
    ]),
    "duty-master": ("exact", [
        audio(255, 2, 60), audio(0, 14, 0, 64), play(0, 127, 440, 300),
    ]),
    "adsr": ("envelope", [
        audio(0, 6, 1, w(50), w(100), 64, w(200)), play(0, 127, 440, 500),
    ]),
    "multiphase": ("envelope", [
        audio(0, 6, 2, 2, 127, w(30), 64, w(50), 2, 100, w(40), 40, w(40), 1, 0, w(100)),
        play(0, 127, 300, 400),
    ]),
    "frequency-envelope": ("envelope", [
        audio(0, 7, 1, 2, 1, w(20), w(10), w(10), w(-10), w(10)),
        play(0, 100, 440, 600),
    ]),
    "sample": ("exact", [
        *data_lines(audio(255, 5, 0, w24(len(SAMPLE))), SAMPLE),
        audio(0, 4, 255), play(0, 127, 0, 0),
    ]),
    "tuned-sample": ("exact", [
        *data_lines("VDU 23 0 160 " + w(0x1234) + " 0 " + w(len(RAMP)), RAMP),
        audio(0, 5, 2, w(0x1234), 1 | 8 | 16, w(8000)),
        audio(0, 4, 8, w(0x1234)), play(0, 127, 1046, 300),
    ]),
    "sample-rate": ("exact", [audio(255, 13, w(8000)), play(0, 100, 440, 300)]),
}


# Sending these takes longer than MOS's startup bell (125 ms) lasts: about
# 18000 bytes at VDPSerial's 1152000 baud.
PAUSE = ["VDU " + " ".join(["0"] * 60)] * 300

# Silence, in samples, that separates the startup bell from the scenario.
GAP = 160


def autoexec(scenario):
    return "\r\n".join(PAUSE + SCENARIOS[scenario][1]) + "\r\n"


# Emulated seconds a run goes on after its commands: the longest sound is
# 600 ms.
SETTLE = 1.5


def run(emu, firmware, out, scenario):
    emu_run(emu, firmware, out, {"autoexec.txt": autoexec(scenario)}, settle=SETTLE)


def capture(out):
    """The sound in a capture after the startup bell (from the first to the
    last non-silent sample) and the capture's sample rate."""
    with open(f"{out}/audio.raw", "rb") as f:
        data = f.read()
    with open(f"{out}/stats.json") as f:
        rate = json.load(f).get("audio_rate", 0)
    sounding = [i for i, s in enumerate(data) if s != SILENCE]
    # The bell ends at the first long silence.
    after = next((b for a, b in zip(sounding, sounding[1:]) if b - a > GAP), None)
    if after is None:
        return b"", rate
    return data[after:sounding[-1] + 1], rate


def align(a, b, span=160):
    """The shift of `b` against `a` (within +-span) that best lines them up
    over their start."""
    n = min(len(a), len(b), 4000)
    best = None
    for shift in range(-span, span + 1):
        pairs = [(a[i], b[i + shift]) for i in range(n) if 0 <= i + shift < len(b)]
        if len(pairs) < n // 2:
            continue
        cost = sum(abs(x - y) for x, y in pairs) / len(pairs)
        if best is None or cost < best[0]:
            best = (cost, shift)
    return best[1] if best else 0


def levels(sound):
    """Mean distance from silence of each window."""
    return [sum(abs(s - SILENCE) for s in sound[i:i + WINDOW]) / len(sound[i:i + WINDOW])
            for i in range(0, len(sound), WINDOW)]


def compare(kind, agon, rusty):
    (a, rate_a), (r, rate_r) = agon, rusty
    if not a or not r:
        return False, f"no sound (agon-vdp {len(a)}, rusty-vdp {len(r)} samples)"
    notes = [f"{len(a)} vs {len(r)} samples"]
    # Notes started by separate commands can each be off by as much.
    tolerance = LENGTH_TOLERANCE * (3 if kind == "levels" else 1)
    ok = abs(len(a) - len(r)) <= tolerance
    if rate_a != rate_r:
        notes.append(f"rate {rate_a} vs {rate_r}")
        ok = False
    shift = align(a, r)
    pairs = [(a[i], r[i + shift]) for i in range(len(a)) if 0 <= i + shift < len(r)]
    if kind == "exact":
        # The ends may differ by up to a buffer: compare all but the last.
        body = pairs[:max(0, len(pairs) - LENGTH_TOLERANCE)]
        same = sum(x == y for x, y in body)
        notes.append(f"{same}/{len(body)} identical")
        ok &= bool(body) and same == len(body)
    elif kind == "levels":
        # All channels sound away from the ends.
        trim = 600
        va, vr = set(a[trim:-trim]), set(r[trim:-trim])
        notes.append(f"{len(va)} levels" if va == vr else f"levels {sorted(va)} vs {sorted(vr)}")
        ok &= va == vr
    else:
        la = levels(bytes(x for x, _ in pairs))
        lr = levels(bytes(y for _, y in pairs))
        # agon-vdp may apply an envelope step a buffer later: allow what
        # that lag makes at the local slope (per window, either side).
        def excess(i):
            near = la[max(0, i - 1):i + 2]
            slope = max(abs(p - q) for p, q in zip(near, near[1:])) if len(near) > 1 else 0
            return abs(la[i] - lr[i]) - slope * BUFFER / WINDOW
        worst = max(excess(i) for i in range(min(len(la), len(lr))))
        crossings = [sum((s[i] > SILENCE) != (s[i + 1] > SILENCE) for i in range(len(s) - 1))
                     for s in (bytes(x for x, _ in pairs), bytes(y for _, y in pairs))]
        notes.append(f"level {worst:+.1f} past a buffer's lag, crossings {crossings[0]} vs {crossings[1]}")
        ok &= worst <= LEVEL_TOLERANCE and abs(crossings[0] - crossings[1]) <= max(4, crossings[0] // 50)
    if shift:
        notes.append(f"shift {shift}")
    return ok, ", ".join(notes)


def main():
    emu, rusty, out = (os.path.abspath(a) for a in sys.argv[1:4])
    scenarios = sys.argv[4:] or list(SCENARIOS)
    agon = f"{emu}/firmware/firmware.bin"
    jobs = [(fw, name, s) for s in scenarios for fw, name in ((agon, "agon-vdp"), (rusty, "rusty-vdp"))]
    run_all(lambda j: run(emu, j[0], f"{out}/{j[2]}/{j[1]}", j[2]), jobs)
    failed = 0
    for s in scenarios:
        kind = SCENARIOS[s][0]
        short = (short_run(f"{out}/{s}/agon-vdp", settle=SETTLE)
                 or short_run(f"{out}/{s}/rusty-vdp", settle=SETTLE))
        if short:
            failed += 1
            print(f"{s:20} {kind:9} NOT RUN: {short}")
            continue
        try:
            ok, detail = compare(kind, capture(f"{out}/{s}/agon-vdp"), capture(f"{out}/{s}/rusty-vdp"))
        except (OSError, ValueError) as e:
            ok, detail = False, f"no capture ({e})"
        failed += not ok
        print(f"{s:20} {kind:9} {'OK' if ok else 'DIFFERENT'}: {detail}")
    print(f"{len(scenarios) - failed}/{len(scenarios)} scenarios match")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
