# rusty-vdp

A Rust rewrite of [Agon Platform VDP](https://github.com/AgonPlatform/agon-vdp), the
firmware for the ESP32 that does video, sound, keyboard and mouse on the
Agon.

It is a work in progress: see [TODO.md](TODO.md) for what is not done yet.

## Features
- All Platform MOS 2.16.0 Features.
- Extension: 256 and true colour terminal escape sequences (resolving to nearest Agon colours).
- Extension: `VDU 23 0 253 0` prints VDP debug info to screen and USB serial.

## Flashing a pre-compiled firmware.bin

`firmware.bin` installs the same way as Agon Platform VDP's. Either:

- on the Agon: copy it to the SD card and run the
  [agon-flash](https://github.com/envenomator/agon-flash) utility's
  `flash vdp firmware.bin`; or
- from a computer, over the Agon's USB port, with
  [espflash](https://github.com/esp-rs/espflash), write it to the first
  app partition:

  ```sh
  espflash write-bin --port /dev/ttyUSB0 0x10000 firmware.bin
  ```

  If the VDP has ever been updated from MOS (`VDU 23, 0, &A1`), the
  other app partition may be the one that boots: erase `otadata` too, so
  the first boots again:

  ```sh
  espflash erase-region --port /dev/ttyUSB0 0xe000 0x2000
  ```

  This keeps the bootloader and partition table already on the Agon.

## Building the firmware

These steps are for Linux, with `git`, `python3` and `make` installed.

1. Install Rust from <https://rustup.rs>.

2. Install the ESP32 Rust toolchain and the tools it needs:

   ```sh
   cargo install espup ldproxy espflash
   espup install -t esp32
   ```

   `espup` writes `~/export-esp.sh`, which sets up the toolchain's
   environment. The Makefile sources it for you.

3. Build:

   ```sh
   make firmware
   ```

   (`make flash`, below, also builds, so you can skip straight to it.)

   The first build downloads ESP-IDF into `agon-hal/.embuild` (about 4.5 GB)
   and takes a while. Later builds are quick.

The build produces two files:

- `agon-hal/target/xtensa-esp32-espidf/release/rusty-vdp-agon`: the
  program, which `espflash` can flash directly;
- `agon-hal/target/firmware.bin`: an app image in the same format as
  Agon Platform VDP's `firmware.bin`.

## Flashing the Agon

Connect the Agon's USB port to your computer and run:

```sh
make flash
```

This builds the firmware if needed, then flashes it. When flashing
completes, the Agon restarts with rusty-vdp.

The Agon is expected on `/dev/ttyUSB0`. If it shows up on a different
port, give the port to `make`:

```sh
make flash PORT=/dev/ttyUSB1
```

To watch its debug output (DBGSerial), run `make monitor` (with the same
`PORT=...` if needed). Press Ctrl-C to stop.

Audio, buffer and graphics commands are not logged by default: programs
send them so often that logging them would slow the VDP down. `log-audio`
logs audio and buffer commands, `log-graphics` graphics commands. To log them, build
with `FEATURES`, for example:

```sh
make flash FEATURES="log-audio log-graphics"
```

`startup_mode` starts the VDP in the mode `STARTUP_MODE` gives instead
of mode 0. `capslock_as_lctrl` makes Caps Lock another left Ctrl, and
`scrlock_as_capslock` makes Scroll Lock Caps Lock, its LED showing caps
lock:

```sh
make flash FEATURES="startup_mode capslock_as_lctrl scrlock_as_capslock" STARTUP_MODE=3
```

To return to Agon Platform VDP, flash its firmware the way you normally would.

`make flash` writes partition table (`agon-hal/partitions.csv` identical to
Agon Platform VDP's partition table:
two app partitions, `app0` and `app1`), and puts rusty-vdp in `app0`. So,
as with Platform VDP, MOS's VDP updater (`VDU 23, 0, &A1`) can also install
a new firmware, rusty-vdp's `firmware.bin` or Platform VDP, into the other
app partition and boot it.

## Running on your computer (host-hal)

The VDP itself is in the platform-independent `rusty-vdp` crate. It reaches
the hardware only through a HAL trait, which has two implementations:

- `agon-hal`, the ESP32 firmware above;
- `host-hal`, which runs the same VDP as an ordinary program on your
  computer. Framebuffers, audio and the serial link to MOS are in-memory
  channels, and DBGSerial goes to stdout.

`host-hal` is how the core is tested without an Agon. It needs only
ordinary Rust:

```sh
make test      # unit and integration tests
make run-host  # plays a recorded MOS boot through the VDP and checks the result
```

## Comparing with Platform VDP in an emulator

The `make emu-*` targets run both rusty-vdp and Platform VDP firmware in
flexe-agon-emulator, and check that they produce the same screens, sound,
keyboard and mouse data, and terminal mode replies. They expect the emulator in `./flexe-agon-emulator`. The
comments at the top of the [Makefile](Makefile) describe each target.

## Repository layout

| Directory | Contents |
|---|---|
| `rusty-vdp` | The VDP core: VDU commands, text, graphics, audio, keyboard, mouse, terminal mode |
| `agon-hal` | The ESP32 HAL and firmware: VGA output, audio DAC, serial, PS/2 |
| `host-hal` | The host HAL and its test program |
| `esp32-ulp` | The ESP32 ULP program that runs the PS/2 keyboard and mouse ports |
| `scripts` | The emulator comparisons |
