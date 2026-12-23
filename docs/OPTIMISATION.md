# Optimisation: handover

What is left to do on drawing and command speed, and how to measure it.

## Where things stand

vdpbench on an Agon Light 2, 2026-12-23: overall **5865.0** for 2.16.0-rev8
(`agon-tools/vdpbench_results_rusty_rev8.txt`), against 1246.4 for agon-vdp
2.16.0 (`agon-tools/vdpbench_results_platformvdp2.16.0.txt`), patched not to
crash during vdpbench, and 2045.7 for rusty-vdp on 2026-12-11
(`agon-tools/vdpbench_results_rustyvdp.txt`). Every test beats agon-vdp in
every mode, by from 2.0x (dotted lines) to 21x (filled rectangles, EOR).

`make bench-probe`'s overall score is **9090** (2.16.0-rev8), from 4268 in
rev7 and 2475 in rev6.

Done so far, in order of effect:

- **Hot path in IRAM.** `agon-hal/ld-iram.py` is the linker: it renames
  the sections of the functions listed in `agon-hal/iram_hot.txt` to
  `.iram1.*`, which ESP-IDF's `sections.ld` places in IRAM, then runs
  ldproxy. Before this, speed swung by up to 2x from build to build,
  depending on how the 32 KB flash cache happened to hold the code.
  - Rust ignores `#[link_section]` on generic functions, and the hot path
    is all `RustyVdp<AgonHAL>`.
  - A linker script can't do it either: `INSERT` only works against ld's
    default script, which ESP-IDF replaces.
  - Each build writes what was moved to `agon-hal/target/iram-hot.txt`.
  - **About 8.6 KB of IRAM is left** (0x400a0000 less `_iram_end`).
    Whatever is left goes to the heap. Keep at least 8 KB free: anything
    more for IRAM now has to take the place of something else.
  - A line of `iram_hot.txt` starting with `!` leaves out functions other
    lines match: those seldom called, and those that run for milliseconds
    in small loops (floods, the tile layer), and those that only work out
    a shape's rows.
- **Warm code together in flash.** `ld-iram.py` also puts the functions
  listed in `agon-hal/flash_warm.txt` beside each other, so that they don't
  evict each other from the flash cache. The order matters: tiles drawn by
  themselves went from 10516 to 48942 ops/s with this alone, and back to
  31024 when a large function came between VDU 23 and what it calls.
- **Fewer clock reads.** `Instant::now()` costs about 1.9 us on the ESP32.
  - `read_serial` and `process_next` skip it when a byte is already
    buffered (`Hal::serial_ready`).
  - Hiding sprites records the time only when sprites are on screen.
- **LTO** at opt-level "s". Firmware is about 1,163 KB of the 1,280 KB app
  partition. opt-level 2 does not fit.
- **Drawing:**
  - lines step without division;
  - shapes work out their rows' ends and queue them (`Batch` in
    `draw.rs`), and one loop in IRAM (`Canvas::spans`) paints 32 rows at a
    time. Neither loop then needs more variables than there are registers;
  - polygon edges step from row to row in integers, and circles and thick
    lines need no floating point, except for exact ties in the latter;
  - sheared-ellipse row ends are worked out exactly in integers;
  - sheared ellipse outlines are painted row by row, without a list of
    points to sort;
  - colour bitmaps use a lookup table in PAINT_SET;
  - rectangle copy and move use the HAL's packed `video_copy_rect`, which
    shifts whole bytes when the pixels are not aligned.
- **Drawing in packed words.** `Hal::video_packed_row` and
  `video_packed_rows` lend the framebuffer's own rows, as 32-bit words
  (`vdp-core/src/packed.rs`), so nothing is unpacked to a byte per pixel
  and packed again.
  - 32 bits because of the PSRAM cache workaround: GCC and LLVM put `memw`
    instructions after every 8 and 16-bit store, and between a 32-bit
    store and a load that follows. So loops store whole words, and keep
    few enough variables that none are spilled to the stack. Copies load
    several words, then store them (`read_before_writing`), for one `memw`
    rather than one each. The words must be separate variables: an array
    is kept on the stack, which made bitmaps half as fast.
  - Glyphs are painted a column of words at a time (`paint_glyph`), and
    the characters after the first in a run of text skip the checks that
    can't have changed (`TextRun` in `text.rs`).
  - Flood fills test a word at a time for a run's end.
  - Sprites save and restore whole words. From the second time in a row
    that a sprite's bitmap is shown, it is drawn from a copy made up as
    the screen's pixels (`Images` in `sprites.rs`, 16 KB at most).
  - The tile layer is drawn straight from the map's cells and tiles made
    up as the screen's pixels. Its RGBA2222 buffer is rendered only if a
    tile it shows changes before it is drawn again.
- **Serial:** buffered VDPSerial bytes are handed over without polling the
  keyboard or mouse, and the arguments of VDU 18, 25 and 31 are taken all
  at once if they have arrived (`take_args`).
- **Scrolling:** full-width scrolls rotate the row pointers.
- **Terminal mode** (`vdp-core/src/terminal/`, `vdu_terminal.rs`).
  termbench's overall score is **1446.5**
  (`agon-tools/termbench_results_rusty_rev10.txt`), from 266.3 in rev8
  (`agon-tools/termbench_results_rusty_rev8.txt`) and 175.5 for agon-vdp
  (`agon-tools/termbench_results_platformvdp2.16.0.txt`). Short sequences now
  nearly fill the serial link (115,200 bytes a second); plain text uses 60
  to 70% of it, and double width lines 17%. That was before text was printed
  a line at a time: `make bench-probe` now has it taking 4 to 7.4 us a byte,
  when the link brings one each 8.7 us.
  - The cursor is not drawn while more input is waiting, as in FabGL: it
    was taken off and put back for every character.
  - Glyphs up to 8 pixels wide are painted as packed words
    (`TermHost::paint_cell`). Italic, double width and clipped ones still
    go through spans.
  - Characters that have already arrived are printed together
    (`Terminal::write_text`), as much as fits on the line at a time.
    `packed::paint_text` makes up each row of the line in whole words, so
    never reads the screen.
  - A character on the map is 32 bits, not 17 bytes, and scrolling rotates
    the map's rows.
  - A sequence is parsed from its start each time it may be complete, but
    no longer for bytes that can't matter yet (`Wait`).
  - Bytes that have already arrived are taken together, hiding sprites and
    reading the clock once for them all.
  - Reverse video and the cursor swap pixels a word at a time
    (`packed::swap`).

## Measuring

- `make bench-probe` flashes firmware that replays vdpbench's VDU streams
  straight into the command processor and prints the rates over DBGSerial
  (saved to `target/bench-probe.txt`). It takes about 5 minutes,
  including a ~4 minute LTO build, and needs nobody at the Agon.
  - Last, it times terminal mode, per byte (`RustyVdp::bench_terminal`).
    Mode 3 runs out of internal RAM there, but not in normal use.
  - With `PROBE_QUICK=1` in the environment it runs vdpbench's tests for only
    5 ms each, for when just the timings after them matter.
  - Where its own code falls in flash affects the results: moving nothing
    else took "Tile draw 8x8" from 26000 to 39000. So check a change in one
    test with vdpbench before believing it.
  - It also prints micro-timings of the layers under a PLOT
    (`RustyVdp::bench_layers` in `vdp-core/src/bench.rs`). Add more there
    to split a cost before guessing at it.
  - It does not go through VDPSerial, so per-byte serial costs only show
    up in a real vdpbench run.
- After the probe, reflash normal firmware (`make flash`): the probe runs
  for about 90 s at every power-on.
- Use real vdpbench runs sparingly, at the end of a batch of work: they
  take long and need someone at the Agon.
- To check fidelity, run `make emu-graphics` and `make emu-modes`, which
  compare pixels with agon-vdp 2.16. `make emu-terminal` has two known
  mismatches (`deccolm-back`, `insert-delete-lines`) that predate this
  work.

## Outstanding

Rough order of value. Figures are vdpbench, ops/s, mode 11 / mode 8.

1. **VDPSerial is now the limit** for about 12 of the 30 tests: text at VDU
   31 and VDU 5, scrolling, pixels, filled rectangles and circles, arcs,
   rectangle copy and move, bitmaps, line fill and single tiles run at
   nearly the same speed in every mode, well below `make bench-probe`. The
   link carries 115,200 bytes/s, so 15,555 pixels/s is 7.4 bytes' time
   each. Drawing these faster won't change vdpbench. Look instead at flood
   fills, the tile layer, sprites, CLS in modes 9 and 8, and shapes.

   Slower in rev8 than in rev7: copying and moving rectangles in mode 8 (23
   and 15%), where rev7 used memcpy; sprites in modes 11 to 9 (4 to 10%);
   and flood fills in mode 8 (5%).

   **Constraint:** keep sprite behaviour exactly as agon-vdp: drawn into
   the framebuffer and saved and restored around drawing, not overlaid at
   scan-out.
2. **Argument parsing** for commands other than VDU 18, 25 and 31 still goes
   a byte at a time through `read_byte_t`. `take_args` would help them too.
3. **Clock reads that remain.** `process_next` still reads the clock once
   per command for its deadlines. `Instant::now` goes through std, then
   newlib's `clock_gettime` (in flash), then `esp_timer`. A HAL clock
   reading `esp_timer_get_time` directly, or skipping the deadlines while
   bytes are buffered, would save about 1.5 us per command. Vsync
   callbacks must still run, so `vsync_deadline` can't simply be skipped.
4. **Rectangle copy in mode 8**: `packed::copy` when source and destination
   are aligned. Loading and storing in larger batches there was tried, and
   was no faster.
5. **Layout.** Code that runs from flash still varies by 10% or more from
   build to build, so compare the tests a change can't affect before
   believing a difference. Check `target/iram-hot.txt` after renaming any
   function listed in `iram_hot.txt` or `flash_warm.txt`: a glob that
   matches nothing fails silently.
6. **opt-level.** With the hot path in IRAM, opt-level 2 or 3 for
   rusty-vdp alone may now be worth trying, but the firmware was too
   large at opt-level 2. Per-function `#[optimize(speed)]` isn't stable;
   an alternative is to move more code out of the image.
