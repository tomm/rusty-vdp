# Specification

This is a rust rewrite of agon-vdp, using rust esp-idf bindings and rust std.

The new vdp (called rusty-vdp) will have a hardware abstraction layer, so 
that the platform-agnostic core can be compiled to use either a real AgonHAL
(on the Agon's ESP32) or a HostHAL (running on the host architecture as a normal rust program).

Use the flex-agon-emulator to test the resulting real esp32 firmware.bin against
the canonical original agon-vdp firmware.bin.

Terminology (as in the original agon-vdp):
- VDPSerial: the serial link between the VDP (esp32) and the eZ80 running MOS.
- DBGSerial: the esp32's USB serial port, used for debug output.

Codebase rules:
- unsafe code is permitted in AgonHAL, but forbidden in rusty-vdp and HostHAL.

## ESP32 cores
- Core 0 is for UART0 ISR, the vdu stream processor, and application-layer threads like Terminal mode
- Core 1 is exclusively for the video ISR, video buffer refill thread, audio ISR and audio generator thread.
  Video ISR must be highest priority.

## Deviations from agon-vdp functionality
- With HostHAL, the real-time clock starts at the host's time (UTC), so it is right without MOS
  setting it (`Hal::wall_clock`). On the Agon it starts unset, as agon-vdp's (2036-01-01).
- Terminal mode supports 256 colours (\e[38;5;Nm for foreground and \e48;5;Nm for background, where N is 0–255),
  with the colours being mapped to the closest agon colour in the current mode.
- Terminal mode supports true colour, again mapped to agon colours.
  - As implemented: N = 0–15 are the 16 ANSI colours (the same as `\e[30m`–`\e[37m`
    and `\e[90m`–`\e[97m`); 16–231 are xterm's 6×6×6 cube (levels 0, 95, 135, 175,
    215, 255); 232–255 are xterm's greys (8 + 10×i). Colours other than the 16 are
    moved to the nearest Agon level (0, 85, 170, 255) per channel, then shown as the
    16 are (the closest colour of the mode). `\e48;5;Nm` is read as `\e[48;5;Nm`.
    A 38 or 48 missing its values ends the SGR.
- `VDU 23, 0, &FD, n` (not in agon-vdp, whose `VDU 23, 0` commands leave `&FA`–`&FD` unused) is for
  debugging. With `n` = 0 it prints the debug status on screen and on DBGSerial: the uptime, memory
  use (with MaxBlk, the largest block that could be allocated), and each task with its core,
  priority, least free stack, state and share of a core's time since the last debug status
  (`Hal::debug_status`). On the Agon that is the ESP32's DRAM, IRAM and PSRAM heaps and
  FreeRTOS's tasks; on the host, the process's memory and threads, from Linux's `/proc`. Other `n`
  do nothing, kept for more debug commands.
