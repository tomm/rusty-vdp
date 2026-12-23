#!/usr/bin/env python3
"""Linker wrapper: moves the functions listed in iram_hot.txt into IRAM,
then links with ldproxy.

Rust ignores #[link_section] on generic functions, and the hot path is
all RustyVdp<AgonHAL>, so the sections are renamed in Rust's object files
instead: `.text.NAME` becomes `.iram1.NAME` and its literal pool
`.literal.NAME` becomes `.iram1.NAME.literal`. ESP-IDF's sections.ld puts
`.iram1.*` in IRAM. (A linker script with INSERT cannot do it: INSERT
works only against ld's default script, and ESP-IDF replaces that.) What
was moved, and its size, goes in target/iram-hot.txt.
"""

import fnmatch
import os
import shutil
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def sections(path):
    """(name, size) of each section of a 32-bit little-endian ELF file."""
    with open(path, "rb") as f:
        data = f.read()
    if data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        return []
    shoff = struct.unpack_from("<I", data, 0x20)[0]
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x2E)

    def header(i):
        return struct.unpack_from("<IIIIIIIIII", data, shoff + i * shentsize)

    strtab = header(shstrndx)[4]
    out = []
    for i in range(shnum):
        h = header(i)
        end = data.index(b"\0", strtab + h[0])
        out.append((data[strtab + h[0] : end].decode(), h[5]))
    return out


def main():
    args = sys.argv[1:]
    globs, excluded = [], []
    with open(os.path.join(HERE, "iram_hot.txt")) as f:
        for line in f:
            line = line.strip()
            if line.startswith("!"):
                excluded.append(line[1:])
            elif line and not line.startswith("#"):
                globs.append(line)
    linker = None
    if "--ldproxy-linker" in args:
        linker = args[args.index("--ldproxy-linker") + 1]
    objcopy = None
    if linker and linker.endswith("gcc"):
        objcopy = linker[: -len("gcc")] + "objcopy"
    report = []
    for arg in args:
        if not (arg.endswith(".o") and os.path.isfile(arg)):
            continue
        renames = []
        for name, size in sections(arg):
            for prefix, new in ((".text.", "{}"), (".literal.", "{}.literal")):
                if name.startswith(prefix):
                    sym = name[len(prefix) :]
                    matches = lambda globs: any(fnmatch.fnmatchcase(sym, g) for g in globs)
                    if matches(globs) and not matches(excluded):
                        renames.append((name, ".iram1." + new.format(sym)))
                        report.append((size, name))
        if renames:
            if objcopy is None:
                sys.exit("ld-iram.py: no objcopy beside the linker")
            cmd = [objcopy]
            for old, new in renames:
                cmd += ["--rename-section", f"{old}={new}"]
            subprocess.run(cmd + [arg], check=True)
    target = os.path.join(HERE, "target")
    if os.path.isdir(target):
        with open(os.path.join(target, "iram-hot.txt"), "w") as f:
            f.write(f"{sum(s for s, _ in report)} bytes before --gc-sections\n")
            for size, name in sorted(report, reverse=True):
                f.write(f"{size:7} {name}\n")
    ldproxy = shutil.which("ldproxy")
    if ldproxy is None:
        sys.exit("ld-iram.py: ldproxy not found")
    os.execv(ldproxy, [ldproxy] + args)


main()
