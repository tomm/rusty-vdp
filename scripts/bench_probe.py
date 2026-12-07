#!/usr/bin/env python3
"""Read the bench-probe firmware's results from DBGSerial (make bench-probe).

Waits for the table between BENCH-BEGIN and BENCH-END, prints it, and saves
it to the file given. DTR and RTS are held low so opening the port does not
reset the ESP32 again.
"""
import sys
import time

import serial

port, out = sys.argv[1], sys.argv[2]
s = serial.Serial()
s.port, s.baudrate, s.timeout = port, 115200, 1
s.dtr = s.rts = False
s.open()
s.dtr = s.rts = False
buf = b""
deadline = time.time() + 300
while time.time() < deadline:
    buf += s.read(4096)
    if b"BENCH-END" in buf:
        break
text = buf.decode("latin1")
if "BENCH-END" not in text:
    sys.exit("bench_probe: no results within 300s:\n" + text[-2000:])
table = text.split("BENCH-BEGIN", 1)[1].split("BENCH-END", 1)[0].replace("\r", "").strip("\n")
print(table)
with open(out, "w") as f:
    f.write(table + "\n")
