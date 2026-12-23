#!/usr/bin/env python3
"""Linker wrapper: moves the functions listed in iram_hot.txt into IRAM, and
puts those in flash_warm.txt together in flash, then links with ldproxy.

Rust ignores #[link_section] on generic functions, and the hot path is
all RustyVdp<AgonHAL>, so the sections are renamed in Rust's object files
instead: `.text.NAME` becomes `.iram1.NAME` and its literal pool
`.literal.NAME` becomes `.iram1.NAME.literal`. ESP-IDF's sections.ld puts
`.iram1.*` in IRAM. (A linker script with INSERT cannot do it: INSERT
works only against ld's default script, and ESP-IDF replaces that.) What
was moved, and its size, goes in target/iram-hot.txt.

Those that stay in flash become `.flash_warm.N.NAME`, where N is their line
in the list, and a copy of sections.ld puts these before other code, by N.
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


def read_globs(name):
    """The globs in a list, and those to leave out."""
    globs, excluded = [], []
    with open(os.path.join(HERE, name)) as f:
        for line in f:
            line = line.strip()
            if line.startswith("!"):
                excluded.append(line[1:])
            elif line and not line.startswith("#"):
                globs.append(line)
    return globs, excluded


def warm_script(args, count):
    """Replace sections.ld in `args` with a copy that has the warm sections."""
    at = [i for i, a in enumerate(args) if a.removeprefix("-T") == "sections.ld"]
    dirs = [a[2:] for a in args if a.startswith("-L") and len(a) > 2]
    dirs += [b for a, b in zip(args, args[1:]) if a in ("-L", "--ldproxy-cwd")]
    dirs += [os.path.join(d, "esp-idf/esp_system/ld") for d in dirs]
    found = [p for d in dirs if os.path.isfile(p := os.path.join(d, "sections.ld"))]
    if not at or not found:
        sys.exit("ld-iram.py: sections.ld not found")
    with open(found[0]) as f:
        script = f.read()

    head, start, rest = script.partition("    _text_start = ABSOLUTE(.);\n")
    if not start:
        sys.exit("ld-iram.py: no _text_start in sections.ld")
    warm = "    . = ALIGN(32);\n"
    for n in range(count):
        name = f".flash_warm.{n:03}"
        warm += f"    *({name}.literal.* {name}.text.*)\n"
    path = os.path.join(HERE, "target", "sections.ld")
    with open(path, "w") as f:
        f.write(head + start + warm + rest)

    for i in at:
        args[i] = args[i].replace("sections.ld", path)


def main():
    args = sys.argv[1:]
    globs, excluded = read_globs("iram_hot.txt")
    warm_globs, _ = read_globs("flash_warm.txt")
    linker = None
    if "--ldproxy-linker" in args:
        linker = args[args.index("--ldproxy-linker") + 1]
    objcopy = None
    if linker and linker.endswith("gcc"):
        objcopy = linker[: -len("gcc")] + "objcopy"
    report, warm_report = [], []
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
                        continue
                    warm = [i for i, g in enumerate(warm_globs) if fnmatch.fnmatchcase(sym, g)]
                    if warm:
                        renames.append((name, f".flash_warm.{warm[0]:03}{prefix}{sym}"))
                        warm_report.append((warm[0], size, name))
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
            f.write(f"\n{sum(s for _, s, _ in warm_report)} bytes together in flash\n")
            for _, size, name in sorted(warm_report):
                f.write(f"{size:7} {name}\n")
        # Rust links build scripts' probes with this too, without ESP-IDF.
        if warm_report:
            warm_script(args, len(warm_globs))
    ldproxy = shutil.which("ldproxy")
    if ldproxy is None:
        sys.exit("ld-iram.py: ldproxy not found")
    os.execv(ldproxy, [ldproxy] + args)


main()
