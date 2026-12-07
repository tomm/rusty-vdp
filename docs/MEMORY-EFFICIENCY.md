# ESP32 internal RAM: findings and proposals

Findings from an investigation on 2026-12-08, after the largest modes (19,
20, 146) failed with `vdu_mode: Error OutOfMemory` when a ~13 KB sprite table
was added (fixed by growing the sprite list on demand).

## Findings

### WiFi, Bluetooth and networking cost nothing

- `CONFIG_ESP_WIFI_ENABLED=y` and `CONFIG_LWIP_ENABLE=y` are set in the
  generated sdkconfig, but the firmware references none of it: the ELF has no
  `esp_wifi`, `lwip`, `netif`, `btdm` or `esp_bt` symbols. Unreferenced
  components are not linked and never initialised, so they use no RAM.
- `CONFIG_BT_ENABLED` is already off, so no Bluetooth controller memory is
  reserved.
- Static internal RAM in total is small: `.dram0.data` 11,975 bytes,
  `.dram0.bss` 2,536 bytes. Nothing large is worth moving.

Disabling WiFi or lwIP in `sdkconfig.defaults` would only shorten the build.

### Internal heap at boot (from the IDF boot log)

| Region | Size | Notes |
|---|---|---|
| `3FFAE6E0` DRAM | 6 KiB | |
| `3FFB38B0` DRAM | 177 KiB | after `.data`/`.bss` |
| `3FFE0440` D/IRAM | 14 KiB | |
| `3FFE4350` D/IRAM | 111 KiB | |
| `4008F8A0` IRAM | 65 KiB | 32-bit access only; almost unused |

`SPIRAM_MALLOC_RESERVE_INTERNAL` keeps 32 KiB of this from ordinary
`malloc`. Allocations that ask for internal or DMA memory can still use it.

### The limit is fragmentation, not total free memory

A temporary probe in the HAL's `video_set_mode` measured internal RAM after
the old mode is stopped:

| Moment | Internal free | Largest block |
|---|---|---|
| Before mode 0 (boot) | 278,475 | 147,456 |
| Mode 0 → mode 19 | 278,319 | 98,304 |

Mode 19 (1024x768, 4 colours) needs about 226 KB of internal RAM:

- frame buffer: 196,608 bytes, in 16 KB chunks (`CHUNK_BYTES`);
- DMA descriptors: about 19 KB in **one** contiguous DMA block;
- line buffers: 8 x 1 KB; blank lines: 2 x 1,344 bytes.

There is about 50 KB more free than that, yet a 13 KB allocation was enough
to break the mode. The 6 KiB and 14 KiB regions, and every gap under 16 KB,
cannot hold a 16 KB chunk. The descriptor list needs a 19 KB contiguous
block. So the free memory that is usable shrinks much faster than total free
memory.

### `SPIRAM_MALLOC_ALWAYSINTERNAL` (measured)

rusty-vdp uses 16384, so ordinary allocations below 16 KB go to internal RAM.
Arduino-ESP32, and so agon-vdp, uses 4096 (and `RESERVE_INTERNAL=0`).

| `ALWAYSINTERNAL` | Free at mode 19 | Largest block |
|---|---|---|
| 16384 | 278,319 | 98,304 |
| 4096 | 283,703 | 98,304 |

Gain: about 5.4 KB, with no change to the largest block. Cost: Rust
allocations between 4 and 16 KB move to the slower PSRAM.

### How vdp-gl uses IRAM

vdp-gl allocates its 32-bit-only data with
`MALLOC_CAP_32BIT | MALLOC_CAP_INTERNAL`:
`m_viewPort`, `m_viewPortVisible` and `m_viewPortMemoryPool`
(`vgabasecontroller.cpp`), and `m_lines` (`vgapalettedcontroller.cpp`).
ESP-IDF serves such requests from the IRAM heap first (IRAM's highest
priority caps include `MALLOC_CAP_32BIT`; DRAM's do not). That keeps them out
of DRAM.

rusty-vdp keeps the equivalent data in DRAM, inside or beside the boxed
`Shared` in `agon-hal/src/video.rs`:

- `rows: [Box<[*const u8]>; 2]`: row pointers per frame buffer, built twice
  even in single-buffered modes. 768 x 4 bytes = 3 KB each in mode 19, so
  6 KB.
- `table: UnsafeCell<[u32; 512]>`: the palette signal lookup table, 2 KB.

The interrupt handler reads both only as 32-bit words.

## Proposals

In order of expected gain.

### 1. Smaller frame buffer chunks (done, 2026-12-10)

Allocate frame buffers in smaller chunks, for example a few rows or one row
each, instead of 16 KB. They could then use the 6 KiB and 14 KiB regions and
the gaps left by other allocations: about 20 KB or more of internal RAM that
today cannot hold a frame buffer. Scan-out already goes through per-row
pointers, so the interrupt handler does not change. Cost: more allocation
headers (a few bytes each) and more row pointers to keep.

Done after modes 19, 20 and 146 broke again (from commit `e97c23f`, text
contexts and fonts). Measured when setting mode 19 then: 271,767 bytes of
internal RAM free, but in blocks of 76, 64, 42, 34, 18, 14 and 12.5 KB,
the boot's 136 KB block split by two small allocations (about 650 and 100
bytes) made while mode 0 was on. With headers, a 64 KB block holds only
three 16 KB chunks, and the descriptors take a third of the 76 KB block, so
only about 10 of the 12 chunks fitted. `CHUNK_BYTES` is now 4 KB: the same
free memory holds about 54 chunks, against the 48 mode 19 needs.

### 2. 32-bit data in IRAM, as vdp-gl

- Allocate the row pointer arrays and the palette lookup table with
  `MALLOC_CAP_32BIT | MALLOC_CAP_INTERNAL` (a `CapsBuffer` with those caps).
  That moves about 8 KB from DRAM to the nearly unused IRAM heap.
- Build the row pointers once when single-buffered: a further 3 KB in
  mode 19 (or 3 KB less to move).
- `Shared` itself stays in DRAM: it has byte-sized fields (`bpp`,
  `AtomicBool`).
- IRAM must only be accessed 32 bits at a time: a byte access raises
  `LoadStoreError`. Write the lookup table word by word with volatile stores,
  not with `write_volatile` of the whole array, which may lower to a
  byte-wise `memcpy`.
- IRAM is internal SRAM, so the interrupt handler reads it at full speed.

### 3. `CONFIG_SPIRAM_MALLOC_ALWAYSINTERNAL=4096` (optional)

About 5.4 KB more internal RAM, measured, matching agon-vdp's setting.
Weigh this against slower PSRAM access for 4-16 KB allocations on hot
paths.

### Not proposed

- Disabling WiFi, lwIP or Bluetooth: nothing to free (see above).
- `SPIRAM_MALLOC_RESERVE_INTERNAL=0`: the frame buffers and DMA buffers ask
  for internal memory explicitly, so they can already use the 32 KiB
  reserve. It mainly protects internal RAM from ordinary `malloc`.
- IRAM for the frame buffer itself: the I2S DMA can only read DRAM, and
  drawing writes single bytes.

## Checking

`make emu-modes` shows a mode that could not be set as a size mismatch.
The cause is in `target/emu-modes/rusty-vdp/<mode>/esp32-uart0.log`
(`vdu_mode: Error OutOfMemory`). Heap figures can be logged through
DBGSerial: `MemRegion::Internal.free_bytes()` and `.largest_free_block()`
from `agon-hal/src/mem.rs`. Do not use `println!`: UART0 belongs to the HAL,
and `println!` aborts.
