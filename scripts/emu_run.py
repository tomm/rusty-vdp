"""Running firmware in flexe-agon-emulator for the emu_* comparison scripts.

How long a run lasts is measured in emulated ESP32 time, never wall-clock
time: the emulator never runs the ESP32 faster than real time, but falls
behind it on a slow or busy host, and a wall-clock limit would then cut runs
short. The wall-clock timeout is only a safety net.

By default a run ends when its script is done: the autoexec ends with a
general poll (VDU 23,0,&80,DONE_BYTE), and the emulator stops `settle`
emulated seconds after the firmware answers it (AGON_FLEXE_DONE). The VDP
processes the VDU stream in order, so by then it has processed every
command before the poll; `settle` covers what follows (MOS's prompt, frames
drawn later, sound still playing). This is several times shorter than a
fixed run, and leaves the same final state. A script the VDP never finishes
(one that waits for a key, say) must ask for a fixed run (`settle=None`),
which lasts `seconds`.

Runs of agon-vdp's firmware are cached (see `cache_key`): it never changes,
so each scenario is only run once until the emulator, MOS or the scenario
changes.
"""
import hashlib
import json
import os
import shutil
import subprocess
from concurrent.futures import ThreadPoolExecutor

# Emulated seconds a fixed run lasts, and the most any run may last.
SECONDS = 25
# Emulated seconds after the done poll is answered, by default.
SETTLE = 0.5
# The done poll's byte.
DONE_BYTE = 0xA5
# ESP32 CPU clock, Hz.
CPU_HZ = 240_000_000
# Bump to drop every cached run.
CACHE_VERSION = 1


def workers():
    """Emulators to run at once: each keeps a core busy (its ESP32 thread)
    and more besides, so half the hardware threads, or EMU_JOBS."""
    jobs = os.environ.get("EMU_JOBS")
    if jobs:
        return max(1, int(jobs))
    return max(1, (os.cpu_count() or 2) // 2)


def run_all(fn, jobs):
    """Call `fn` on each job, [`workers`] at a time."""
    with ThreadPoolExecutor(max_workers=workers()) as pool:
        list(pool.map(fn, jobs))


def _hash_file(h, path):
    with open(path, "rb") as f:
        h.update(hashlib.sha256(f.read()).digest())


def cache_key(emu, firmware, sd_files, seconds, settle, keys, mouse):
    """A hash of everything a run depends on: the firmware, the emulator
    (frontend and VDP backend), MOS, the SD card files and the run's
    settings."""
    h = hashlib.sha256(f"v{CACHE_VERSION} {seconds} {settle} {DONE_BYTE} {mouse}".encode())
    scripts = tuple(p for p in (keys, mouse) if p and p != "connected")
    for path in (firmware, f"{emu}/build/flexe-agon-emulator", f"{emu}/build/flexe-vdp.so",
                 f"{emu}/firmware/mos_platform.bin") + scripts:
        _hash_file(h, path)
    for name in sorted(sd_files):
        h.update(f"\0{name}\0{sd_files[name]}".encode())
    return h.hexdigest()


def _cached(emu, firmware):
    """Whether runs of `firmware` are cached: agon-vdp's, the reference."""
    reference = f"{emu}/firmware/firmware.bin"
    return os.path.exists(reference) and os.path.samefile(firmware, reference)


def run(emu, firmware, out, sd_files, seconds=SECONDS, settle=SETTLE, keys=None, mouse=None):
    """Boot `firmware` in the emulator with `sd_files` ({name: text}) on its
    SD card, until its autoexec.txt is done and `settle` more emulated
    seconds have passed, or for `seconds` if `settle` is None; artifacts go
    to `out`. `keys` is a script of key presses; `mouse` connects a mouse:
    "connected", or a script of its movements (AGON_FLEXE_MOUSE)."""
    sd_files = dict(sd_files)
    if settle is not None:
        text = sd_files.get("autoexec.txt", "")
        if text and not text.endswith("\r\n"):
            text += "\r\n"
        sd_files["autoexec.txt"] = text + f"VDU 23 0 128 {DONE_BYTE}\r\n"
    cache = None
    if _cached(emu, firmware):
        key = cache_key(emu, firmware, sd_files, seconds, settle, keys, mouse)
        cache = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target",
                             "emu-cache", key)
        if os.path.exists(f"{cache}/stats.json"):
            shutil.rmtree(out, ignore_errors=True)
            shutil.copytree(cache, out)
            return
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(f"{out}/sd")
    for name, text in sd_files.items():
        with open(f"{out}/sd/{name}", "w", newline="") as f:
            f.write(text)
    env = dict(os.environ, SDL_VIDEODRIVER="dummy", SDL_AUDIODRIVER="dummy",
               AGON_FLEXE_ARTIFACTS=os.path.abspath(out),
               AGON_FLEXE_FIRMWARE=os.path.abspath(firmware),
               AGON_FLEXE_SECONDS=str(seconds))
    env.pop("AGON_FLEXE_DONE", None)
    env.pop("AGON_FLEXE_KEYS", None)
    env.pop("AGON_FLEXE_MOUSE", None)
    if settle is not None:
        env["AGON_FLEXE_DONE"] = f"{DONE_BYTE}:{settle}"
    if keys:
        env["AGON_FLEXE_KEYS"] = os.path.abspath(keys)
    if mouse:
        env["AGON_FLEXE_MOUSE"] = mouse if mouse == "connected" else os.path.abspath(mouse)
    # Safety net only: a host at an eighth of real time still finishes
    # (agon-vdp, with several emulators at once, runs at about a sixth).
    wall = seconds * 8 + 60
    with open(f"{out}/emulator.log", "wb") as log:
        subprocess.run(["timeout", str(wall), "./build/flexe-agon-emulator", "--verbose",
                        "--vdp", f"{emu}/build/flexe-vdp.so", "--mos", "firmware/mos_platform.bin",
                        "--sdcard", os.path.abspath(f"{out}/sd"), "--renderer", "sw"],
                       cwd=emu, env=env, stdout=log, stderr=subprocess.STDOUT)
    # Only complete runs are kept.
    if cache and short_run(out, seconds, settle) is None:
        tmp = f"{cache}.tmp{os.getpid()}"
        shutil.rmtree(tmp, ignore_errors=True)
        shutil.copytree(out, tmp)
        os.replace(tmp, cache)


def short_run(out, seconds=SECONDS, settle=SETTLE):
    """Why the run in `out` did not complete, or None if it did: until its
    script was done, or for `seconds` if `settle` is None."""
    try:
        with open(f"{out}/stats.json") as f:
            stats = json.load(f)
    except (OSError, ValueError) as e:
        return f"emulator wrote no stats ({e})"
    stopped, cycles = stats.get("stopped"), stats.get("cycles", 0)
    if settle is not None and stopped == "seconds":
        return (f"script not done after {seconds} emulated seconds (the VDP never "
                f"answered the done poll: stuck, or waiting for input?)")
    if (settle is not None and stopped != "done") or (settle is None and cycles < seconds * CPU_HZ):
        return (f"emulator too slow: {cycles / CPU_HZ:.1f} emulated seconds "
                f"before the wall-clock timeout (try fewer EMU_JOBS)")
    return None


if __name__ == "__main__":
    # usage: emu_run.py OUT_DIR [SECONDS]: fail if that fixed run was short.
    import sys
    seconds = int(sys.argv[2]) if len(sys.argv) > 2 else SECONDS
    problem = short_run(sys.argv[1], seconds, None)
    if problem:
        sys.exit(f"{sys.argv[1]}: {problem}")
