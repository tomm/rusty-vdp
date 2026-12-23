# Optimisation: handover

What is left to do on drawing and command speed, and how to measure it.

## Where things stand

vdpbench on an Agon Light 2 (`agon-tools/vdpbench_results_rustyvdp.txt`):
overall **2045.7**, against 1068.1 for agon-vdp 2.16.0
(`agon-tools/vdpbench_results_platformvdp2.16.0.txt`). Most tests now beat
agon-vdp. The five that did not (ellipse outlines, flood fill, sprites, the
tile layer, and 16x16 bitmaps in modes 9 and 10) have been worked on since,
and measured with `make bench-probe` but not with vdpbench: the results
file predates that. See "Drawing in packed words" below.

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
  - **About 10 KB of IRAM is left** (`_iram_end` is about 0x4009d7f0; the
    region ends at 0x400a0000). Whatever is left goes to the heap. Keep at
    least 8 KB free.
  - A line of `iram_hot.txt` starting with `!` leaves out functions other
    lines match: those seldom called, and those that run for milliseconds
    in small loops (floods, the tile layer).
- **Fewer clock reads.** `Instant::now()` costs about 1.9 us on the ESP32.
  - `read_serial` and `process_next` skip it when a byte is already
    buffered (`Hal::serial_ready`).
  - Hiding sprites records the time only when sprites are on screen.
- **LTO** at opt-level "s". Firmware is about 1,163 KB of the 1,280 KB app
  partition. opt-level 2 does not fit.
- **Drawing:**
  - lines step without division;
  - lines and outlines are painted as spans (`paint_points`);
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
    few enough variables that none are spilled to the stack.
  - Flood fills test a word at a time for a run's end.
  - Sprites save and restore whole words. From the second time in a row
    that a sprite's bitmap is shown, it is drawn from a copy made up as
    the screen's pixels (`Images` in `sprites.rs`, 16 KB at most).
  - The tile layer is drawn straight from the map's cells and tiles made
    up as the screen's pixels. Its RGBA2222 buffer is rendered only if a
    tile it shows changes before it is drawn again.
- **Serial:** buffered VDPSerial bytes are handed over without polling the
  keyboard or mouse.
- **Scrolling:** full-width scrolls rotate the row pointers.

## Measuring

- `make bench-probe` flashes firmware that replays vdpbench's VDU streams
  straight into the command processor and prints the rates over DBGSerial
  (saved to `target/bench-probe.txt`). It takes about 5 minutes,
  including a ~4 minute LTO build, and needs nobody at the Agon.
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

1. **Run vdpbench** for the work on drawing in packed words. In
   `make bench-probe` the overall score went from 2475 (rev6) to 4268
   (rev7); sprites from 771 to 3818 ops/s in mode 8, and the tile layer
   from 23 to 193. The probe leaves out VDPSerial, so it can't be compared
   directly with agon-vdp's vdpbench figures: sprites (agon-vdp: 3246) are
   too close to call.

   Slower in rev7 than in rev6: CLS and CLG in modes 9 and 8 (9 to 14%),
   and scrolling by 1 pixel (5 to 11%). Scrolling had already dropped from
   28907 to 19314 ops/s between the probe of 2026-12-11 and rev6.

   **Constraint:** keep sprite behaviour exactly as agon-vdp: drawn into
   the framebuffer and saved and restored around drawing, not overlaid at
   scan-out.
2. **Argument parsing**, about 0.45 us per byte (`write_vdu PLOT 4
   (move)` 4.6 us against `plot 4` 0.9 us). Each byte goes through
   `read_byte_t`, `read_arg_t`, `VecDeque::pop_front` and `push_echo`.
   A bulk read of fixed-size arguments, as `read_args` does for buffers,
   would help every command.
3. **Clock reads that remain.** `process_next` still reads the clock once
   per command for its deadlines. `Instant::now` goes through std, then
   newlib's `clock_gettime` (in flash), then `esp_timer`. A HAL clock
   reading `esp_timer_get_time` directly, or skipping the deadlines while
   bytes are buffered, would save about 1.5 us per command. Vsync
   callbacks must still run, so `vsync_deadline` can't simply be skipped.
4. **Text glyphs.** Text is ahead of agon-vdp but is the next largest
   per-command cost. `draw_glyph` and `plot_char` (`vdp-core/src/text.rs`)
   expand bits one pixel at a time. A lookup table from a glyph byte to
   packed pixels would write whole bytes when the glyph is byte-aligned.
5. **IRAM budget.** About 10 KB is free, 8 KB of it to be kept.
   Candidates, if probes show misses: `with_active_cursor` closures
   (text), `draw_glyph`, `arcs` and `fill_row_scan`. Check
   `target/iram-hot.txt` after renaming any function listed in
   `iram_hot.txt`: a glob that matches nothing fails silently, and the
   function goes back to flash.
6. **opt-level.** With the hot path in IRAM, opt-level 2 or 3 for
   rusty-vdp alone may now be worth trying, but the firmware was too
   large at opt-level 2. Per-function `#[optimize(speed)]` isn't stable;
   an alternative is to move more code out of the image.
