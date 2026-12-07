# Optimisation: handover

What is left to do on drawing and command speed, and how to measure it.

## Where things stand

vdpbench on an Agon Light 2 (`agon-tools/vdpbench_results_rustyvdp.txt`):
overall **2045.7**, against 1068.1 for agon-vdp 2.16.0
(`agon-tools/vdpbench_results_platformvdp2.16.0.txt`). Most tests now beat
agon-vdp. The exceptions are listed under "Outstanding" below.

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
  - **About 12 KB of IRAM is left** (`_iram_end` is about 0x4009d100; the
    region ends at 0x400a0000). Whatever is left goes to the heap.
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
  - fills read whole rows;
  - colour bitmaps use a lookup table in PAINT_SET;
  - rectangle copy and move use the HAL's packed `video_copy_rect`, which
    shifts whole bytes when the pixels are not aligned.
- **Serial:** buffered VDPSerial bytes are handed over without polling the
  keyboard or mouse.
- **Scrolling:** full-width scrolls rotate the row pointers.

## Measuring

- `make bench-probe` flashes firmware that replays vdpbench's VDU streams
  straight into the command processor and prints the rates over DBGSerial
  (saved to `target/bench-probe.txt`). It takes about 5 minutes,
  including a ~4 minute LTO build, and needs nobody at the Agon.
  - It also prints micro-timings of the layers under a PLOT
    (`RustyVdp::bench_layers` in `rusty-vdp/src/bench.rs`). Add more there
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

1. **Sprites in 8 bpp** (707 against agon-vdp's 3246) and the **tile
   layer in 8 bpp** (23 against 94). In 1 bpp we are level or ahead, so
   the cost is something agon-vdp avoids at 8 bpp. Look at:
   - `show_sprites` and `hide_sprites` (`rusty-vdp/src/sprites.rs`):
     save and restore go through `video_read_span` and `video_write_span`
     a row at a time, allocating a `Vec` per sprite on every show;
   - `draw_bitmap_data`'s per-row `read_span` and `write_span`;
   - a whole-byte fast path in agon-hal for 8 bpp spans (`packed::get`
     and `put` per pixel today).

   **Constraint:** keep sprite behaviour exactly as agon-vdp: drawn into
   the framebuffer and saved and restored around drawing, not overlaid at
   scan-out.
2. **Flood fill** (21 / 26 against 52 / 65). `RowCache` already reads a
   row at a time, but `fills` still tests one pixel per call and each
   span is painted separately. Scan the cached row in a tight loop for
   the run's end, and keep vdp-gl's span-stack order: the emu-graphics
   flood cases check it.
3. **Ellipse outlines** (1014 / 996 against 1395 / 1447; filled ellipses
   already win). `draw_sheared_ellipse` collects every outline point into
   a `Vec`, sorts it and removes duplicates before `paint_points`. Walk
   the rows in order instead, with the row ends from `sheared_row_ends`,
   painting each row's left and right runs between neighbouring rows'
   ends. Keep the f64 fallback for large or odd sizes, and the
   `sheared_row_ends_match_floating_point` test.
4. **Argument parsing**, about 0.45 us per byte (`write_vdu PLOT 4
   (move)` 4.6 us against `plot 4` 0.9 us). Each byte goes through
   `read_byte_t`, `read_arg_t`, `VecDeque::pop_front` and `push_echo`.
   A bulk read of fixed-size arguments, as `read_args` does for buffers,
   would help every command.
5. **Clock reads that remain.** `process_next` still reads the clock once
   per command for its deadlines. `Instant::now` goes through std, then
   newlib's `clock_gettime` (in flash), then `esp_timer`. A HAL clock
   reading `esp_timer_get_time` directly, or skipping the deadlines while
   bytes are buffered, would save about 1.5 us per command. Vsync
   callbacks must still run, so `vsync_deadline` can't simply be skipped.
6. **Text glyphs.** Text is ahead of agon-vdp but is the next largest
   per-command cost. `draw_glyph` and `plot_char` (`rusty-vdp/src/text.rs`)
   expand bits one pixel at a time. A lookup table from a glyph byte to
   packed pixels would write whole bytes when the glyph is byte-aligned.
7. **IRAM budget.** About 12 KB is free. Candidates, if probes show
   misses: `with_active_cursor` closures (text), `draw_glyph`, `arcs`,
   `fill_row_scan` and the sprites module. Check `target/iram-hot.txt`
   after renaming any function listed in `iram_hot.txt`: a glob that
   matches nothing fails silently, and the function goes back to flash.
8. **opt-level.** With the hot path in IRAM, opt-level 2 or 3 for
   rusty-vdp alone may now be worth trying, but the firmware was too
   large at opt-level 2. Per-function `#[optimize(speed)]` isn't stable;
   an alternative is to move more code out of the image.
