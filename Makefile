# rusty-vdp build entry points.
#
#   make host        host build of the core + host HAL test program
#   make run-host    run the host VDP test program: plays MOS over the
#                    HostHALConnector's VDPSerial (DBGSerial -> stdout)
#   make test        host unit tests
#   make firmware    ESP32 app image (same format as agon-vdp's firmware.bin)
#   make flash       build the firmware and flash it to the Agon on PORT
#                    (default /dev/ttyUSB0): make flash PORT=/dev/ttyUSB1
#   make bench-probe flash firmware that runs vdpbench's tests on the VDP
#                    itself at start-up (no eZ80 or VDPSerial), and print
#                    the results (also in target/bench-probe.txt)
#   make monitor     show the Agon's DBGSerial output (Ctrl-C to quit)
#   make emu-test    boot the ESP32 firmware in flexe-agon-emulator for 25s,
#                    typing scripts/emu_keys.txt on its PS/2 keyboard at the
#                    MOS prompt; print what it wrote to DBGSerial (ESP32
#                    UART0), the VDPSerial traffic in each direction, and the
#                    scanout geometry; then check the screen text
#   make emu-compare type scripts/emu_keys.txt into agon-vdp's firmware too
#                    (flexe-agon-emulator/firmware/firmware.bin), and check
#                    both sent MOS the same keycode packets
#   make emu-modes   set every screen mode in both agon-vdp's and
#                    rusty-vdp's firmware under flexe-agon-emulator, draw in
#                    it from MOS (mode 7: teletext codes), and check the
#                    screens match pixel for pixel
#   make emu-graphics send PLOT, graphics viewport, origin and scrolling
#                    commands (including what agon_mod's playmod draws), and
#                    text in other directions, fonts, contexts, paged
#                    mode, hardware sprites, the copper and the tile engine, to both firmwares under the emulator; compare the
#                    screens
#   make emu-audio  play sounds from MOS in both firmwares under the
#                    emulator and compare the audio they send to the DAC
#   make emu-mouse   mouse commands from MOS, with the emulator's PS/2
#                    mouse moving as scripted (or none connected), in both
#                    firmwares; compare the packets sent to MOS and the
#                    screens, mouse cursor included
#   make emu-terminal terminal mode (VDU 23,0,&FF): sequences and typed keys,
#                    in both firmwares; compare the screens and everything
#                    sent to MOS (the terminal's replies and keys included)
#   make emu-layouts keys typed at the MOS prompt in each keyboard layout
#                    (VDU 23,0,&81), in both firmwares; compare the keycode
#                    packets sent to MOS and the screens
#   make ulp-test    run the PS/2 ULP program on the emulator's ULP
#                    interpreter against its PS/2 keyboard and mouse models
#
# The ESP32 build needs the Xtensa toolchain: `espup install -t esp32`,
# plus `cargo install ldproxy espflash`.

ESP_ENV     := . $(HOME)/export-esp.sh
ESP_ELF     := agon-hal/target/xtensa-esp32-espidf/release/rusty-vdp-agon
FIRMWARE    := agon-hal/target/firmware.bin
ESP_FLASH   := --chip esp32 --flash-size 4mb --flash-mode dio --flash-freq 80mhz
# agon-vdp's partition table: two OTA app partitions (app0 at 0x10000, app1),
# for the firmware updater. Flashing erases otadata, so app0 (what is flashed)
# boots even after an update has switched to app1.
PARTITIONS  := agon-hal/partitions.csv
PORT        ?= /dev/ttyUSB0
# agon-hal features, e.g. FEATURES="log-audio log-graphics" for their debug logs
FEATURES    ?=
# The mode the startup_mode feature starts up in.
export STARTUP_MODE
EMU         := flexe-agon-emulator
EMU_OUT     := target/emu-test
# Emulator runs last this many emulated seconds (AGON_FLEXE_SECONDS), however
# fast the host; the wall-clock timeout is only a safety net. The emu_*
# scripts (scripts/emu_run.py) instead stop each run once its script is done,
# and cache agon-vdp's runs in target/emu-cache (safe to delete); they run
# several emulators at once: EMU_JOBS=n overrides how many.
EMU_SECONDS := 25
EMU_WALL    := 160

.PHONY: host run-host test firmware flash bench-probe monitor emu-test ulp-test emu-compare emu-modes emu-graphics emu-audio emu-mouse emu-terminal emu-layouts emu-rtc

host:
	cargo build --release

run-host:
	cargo run --release --bin rusty-vdp-host

test:
	cargo test

firmware:
	cd agon-hal && $(ESP_ENV) && cargo build --release --features "$(FEATURES)"
	espflash save-image $(ESP_FLASH) $(ESP_ELF) $(FIRMWARE)

flash: firmware
	$(ESP_ENV) && espflash flash --port $(PORT) --baud 600000 $(ESP_FLASH) \
		--partition-table $(PARTITIONS) --erase-parts otadata $(ESP_ELF) < /dev/null

# Flash firmware that runs vdpbench's tests on the VDP at start-up
# (rusty-vdp's bench.rs), and print the results from DBGSerial; also saved to
# target/bench-probe.txt. The firmware then boots as usual.
bench-probe:
	$(MAKE) flash FEATURES="$(FEATURES) bench-probe"
	python3 -I scripts/bench_probe.py $(PORT) target/bench-probe.txt

monitor:
	$(ESP_ENV) && espflash monitor --port $(PORT)

emu-test: firmware
	rm -rf $(EMU_OUT) && mkdir -p $(EMU_OUT)/sd
	cd $(EMU) && SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy \
		AGON_FLEXE_ARTIFACTS=$(abspath $(EMU_OUT)) \
		AGON_FLEXE_FIRMWARE=$(abspath $(FIRMWARE)) \
		AGON_FLEXE_KEYS=$(abspath scripts/emu_keys.txt) AGON_FLEXE_SECONDS=$(EMU_SECONDS) \
		timeout $(EMU_WALL) ./build/flexe-agon-emulator --verbose --vdp $$PWD/build/flexe-vdp.so \
		--mos firmware/mos_platform.bin --sdcard $(abspath $(EMU_OUT))/sd \
		--renderer sw > $(abspath $(EMU_OUT))/emulator.log 2>&1 || true
	python3 -I scripts/emu_run.py $(EMU_OUT) $(EMU_SECONDS)
	@echo "--- DBGSerial (ESP32 UART0) ---"
	@cat $(EMU_OUT)/esp32-uart0.log
	@echo "--- VDPSerial MOS -> VDP ---"
	@od -A d -t u1 $(EMU_OUT)/mos-to-vdp.bin | head -20
	@echo "--- VDPSerial VDP -> MOS ---"
	@od -A d -t u1 $(EMU_OUT)/vdp-to-mos.bin | head -20
	@echo "--- Video ---"
	@grep -a "firmware mode" $(EMU_OUT)/emulator.log || echo "emulator selected no video mode"
	@echo "--- Keyboard ---"
	@grep -a "PS/2" $(EMU_OUT)/esp32-uart0.log
	python3 -I scripts/check_screen_text.py $(EMU_OUT)/final.ppm scripts/mos_keyboard_screen.txt

ULP_HARNESS := target/ulp-ps2-harness

ulp-test:
	mkdir -p target
	cd $(EMU) && cc -std=c17 -O2 -Wall -Wextra -Iadapter -Ibuild/flexe-source/src \
		$(abspath scripts/ulp_ps2_harness.c) adapter/ulp.c adapter/ps2.c \
		build/flexe-core/libxtensa-emu-lib.a -o $(abspath $(ULP_HARNESS)) \
		-lssl -lcrypto -lz -lm -lpthread
	cargo run -q -p esp32-ulp --example ps2_program | $(ULP_HARNESS)

AGON_OUT := target/emu-agon-vdp

emu-compare: emu-test
	rm -rf $(AGON_OUT) && mkdir -p $(AGON_OUT)/sd
	cd $(EMU) && SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy \
		AGON_FLEXE_ARTIFACTS=$(abspath $(AGON_OUT)) \
		AGON_FLEXE_FIRMWARE=$$PWD/firmware/firmware.bin \
		AGON_FLEXE_KEYS=$(abspath scripts/emu_keys.txt) AGON_FLEXE_SECONDS=$(EMU_SECONDS) \
		timeout $(EMU_WALL) ./build/flexe-agon-emulator --verbose --vdp $$PWD/build/flexe-vdp.so \
		--mos firmware/mos_platform.bin --sdcard $(abspath $(AGON_OUT))/sd \
		--renderer sw > $(abspath $(AGON_OUT))/emulator.log 2>&1 || true
	python3 -I scripts/emu_run.py $(AGON_OUT) $(EMU_SECONDS)
	python3 -I scripts/compare_keycodes.py $(AGON_OUT)/vdp-to-mos.bin $(EMU_OUT)/vdp-to-mos.bin

emu-modes: firmware
	python3 -I scripts/emu_modes.py $(EMU) $(FIRMWARE) target/emu-modes

emu-graphics: firmware
	python3 -I scripts/emu_graphics.py $(EMU) $(FIRMWARE) target/emu-graphics

emu-audio: firmware
	python3 -I scripts/emu_audio.py $(EMU) $(FIRMWARE) target/emu-audio

emu-mouse: firmware
	python3 -I scripts/emu_mouse.py $(EMU) $(FIRMWARE) target/emu-mouse

emu-terminal: firmware
	python3 -I scripts/emu_terminal.py $(EMU) $(FIRMWARE) target/emu-terminal

emu-rtc: firmware
	python3 -I scripts/emu_rtc.py $(EMU) $(FIRMWARE) target/emu-rtc

emu-layouts: firmware
	python3 -I scripts/emu_keyboard_layouts.py $(EMU) $(FIRMWARE) target/emu-layouts
