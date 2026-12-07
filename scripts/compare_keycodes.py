"""Compare the keycode packets two VDPs sent MOS.

usage: compare_keycodes.py EXPECTED_VDP_TO_MOS.bin GOT_VDP_TO_MOS.bin

Each file is a VDPSerial VDP -> MOS capture (flexe-agon-emulator's
vdp-to-mos.bin); keycode packets are 0x81, 4, keycode, modifiers, vk, down.
"""
import sys


def keycode_packets(path):
    data = open(path, "rb").read()
    packets, i = [], 0
    while i + 1 < len(data):
        if data[i] & 0x80:
            n = data[i + 1]
            if data[i] == 0x81:
                packets.append(tuple(data[i + 2:i + 2 + n]))
            i += 2 + n
        else:
            i += 1
    return packets


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    want, got = (keycode_packets(p) for p in sys.argv[1:])
    print("keycode, modifiers, vk, down")
    for n in range(max(len(want), len(got))):
        w = want[n] if n < len(want) else None
        g = got[n] if n < len(got) else None
        print(f"{'  ' if w == g else '! '}{w} {g}")
    if want != got or not want:
        sys.exit("FAIL: keycode packets differ")
    print(f"OK: {len(got)} keycode packets match")


if __name__ == "__main__":
    main()
