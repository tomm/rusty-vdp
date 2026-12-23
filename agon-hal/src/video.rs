//! VGA output: 2-, 4-, 16- and 64-colour framebuffers.
//!
//! As vdp-gl's (FabGL's) VGA controllers: I2S1 runs in LCD mode, clocked by
//! the APLL at the pixel clock, and DMAs a circular list of descriptors to
//! eight GPIOs, one byte per pixel clock. Each byte is a pixel's signals:
//!
//! | bit | 0  | 1  | 2  | 3  | 4  | 5  | 6     | 7     |
//! |-----|----|----|----|----|----|----|-------|-------|
//! | sig | R0 | R1 | G0 | G1 | B0 | B1 | HSync | VSync |
//! | pin | 21 | 22 | 18 | 19 | 4  | 5  | 23    | 15    |
//!
//! In 8-bit LCD mode the I2S emits the bytes of each 32-bit word in the
//! order 2, 3, 0, 1: pixel `x` of a line goes in byte `x ^ 2`.
//!
//! Framebuffers hold packed pixel values (1, 2, 4 or 8 bits; pixel `x` of a
//! byte in its bits from the least significant end), in internal RAM, in
//! chunks of rows, since the largest framebuffers (192KB) are bigger than
//! any free block. The DMA reads a ring of [`LINE_BUFFERS`] line buffers;
//! an interrupt at the end of every [`HALF`] rows renders the next rows into
//! the half just shown, through lookup tables from packed pixels to
//! signals. So the hardware palette applies to what is already on screen,
//! and a double- or quad-scanned row is rendered once.
//!
//! The first rows of a frame are rendered at the end of the blanking, not
//! straight after the last rows of the frame before. So a frame begins, for
//! the VDU loop ([`Video::frame`], [`Video::swap_buffers`]), as soon as all
//! of the last one is in the line buffers, and it then has most of the
//! blanking to change any row, the first ones included.
//!
//! The interrupt runs on core 1, so this rendering runs alongside the VDU
//! loop (core 0) rather than preempting it; at level 3 it preempts audio,
//! also on core 1, whose interrupt is at level 1.
//!
//! The interrupt is an IRAM one (`ESP_INTR_FLAG_IRAM`), as vdp-gl's, so the
//! picture goes on while flash is written (firmware updates), when the
//! flash cache is off on both cores and other interrupts wait. So its code
//! is in IRAM, and all it reads is in internal RAM, never PSRAM, which the
//! cache being off makes unreadable too: [`InternalBox`] rather than `Box`.
//! Hardware sprites' pixels may be in PSRAM, so they are left out while
//! flash is written ([`Video::flash_op`]).
//!
//! The copper's palette bands each have their own lookup table, and
//! hardware sprites are drawn over each row's signals once it is rendered,
//! as vdp-gl's `decorateScanLinePixels`. Both are swapped in whole through
//! atomic pointers; the old ones are freed once the interrupt, running on
//! the other core, cannot be reading them.
//!
//! Scanout order matches vdp-gl, which flexe-agon-emulator relies on to
//! locate the picture: each line is visible area, front porch, sync, back
//! porch; each frame is visible lines, front porch, sync, back porch; every
//! line is sent `scan` times.

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering, compiler_fence};
use core::{ptr, slice};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::gpio::{Gpio4, Gpio5, Gpio15, Gpio18, Gpio19, Gpio21, Gpio22, Gpio23, Pin};
use esp_idf_svc::hal::i2s::I2S1;
use esp_idf_svc::sys::{
    ESP_INTR_FLAG_IRAM, ESP_INTR_FLAG_LEVEL3, ESP_OK, I2S1O_DATA_OUT0_IDX, esp_err_t,
    esp_intr_alloc, esp_intr_free, esp_ipc_call_blocking, esp_rom_gpio_connect_out_signal,
    esp_rom_gpio_pad_select_gpio, esp_timer_get_time, gpio_mode_t_GPIO_MODE_OUTPUT,
    gpio_set_direction, intr_handle_t, periph_interrupt_t_ETS_I2S1_INTR_SOURCE,
    periph_module_disable, periph_module_enable, periph_module_t_PERIPH_I2S1_MODULE,
};

use vdp_core::packed;
use vdp_core::video::{
    HwSprite, PaletteBand, Rgb222, VideoError, VideoFrame, VideoMode, bits_per_pixel, clip_copy,
    clip_rect,
};

use crate::i2s::DmaDescriptor;
use crate::mem::{CapsBuffer, InternalBox};

// ESP-IDF's APLL arbitration (esp_hw_support/include/clk_ctrl_os.h); not in
// esp-idf-sys's generated bindings.
unsafe extern "C" {
    fn periph_rtc_apll_acquire();
    fn periph_rtc_apll_release();
    fn periph_rtc_apll_freq_set(expt_freq_hz: u32, real_freq_hz: *mut u32) -> esp_err_t;
}

/// Bit positions of the signals within a pixel byte.
const RED_BIT: u8 = 0;
const GREEN_BIT: u8 = 2;
const BLUE_BIT: u8 = 4;
const HSYNC_BIT: u8 = 6;
const VSYNC_BIT: u8 = 7;

/// Line buffers the DMA cycles through; rendering is done half at a time.
/// Every mode's height is a multiple of this, so row `y` is always in line
/// buffer `y % LINE_BUFFERS`.
const LINE_BUFFERS: usize = 8;
const HALF: usize = LINE_BUFFERS / 2;
/// Bytes of framebuffer per allocation (at most: chunks are whole rows).
/// Small, so frame buffers fit in the gaps fragmented internal RAM leaves:
/// with 16 KB chunks, the largest modes (19, 20, 146) did not fit
/// (MEMORY-EFFICIENCY.md).
const CHUNK_BYTES: usize = 4 * 1024;
/// The APLL's highest frequency (a 500MHz VCO divided by 4). The pixel
/// clock is half the APLL's, so 1024x768's 65MHz becomes 62.5MHz, as
/// vdp-gl's `APLLCalcParams` also settles on.
const APLL_MAX_HZ: u32 = 125_000_000;

/// I2S1's registers.
mod reg {
    pub use crate::i2s::*;

    const REGS: Regs = Regs::I2S1;

    /// # Safety
    /// Caller must own the I2S1 peripheral.
    pub unsafe fn write(offset: u32, value: u32) {
        unsafe { REGS.write(offset, value) }
    }

    /// # Safety
    /// Caller must own the I2S1 peripheral.
    pub unsafe fn read(offset: u32) -> u32 {
        unsafe { REGS.read(offset) }
    }

    /// # Safety
    /// Caller must own the I2S1 peripheral.
    pub unsafe fn set(offset: u32, bits: u32) {
        unsafe { REGS.set(offset, bits) }
    }

    /// # Safety
    /// Caller must own the I2S1 peripheral.
    pub unsafe fn clear(offset: u32, bits: u32) {
        unsafe { REGS.clear(offset, bits) }
    }

    /// # Safety
    /// Caller must own the I2S1 peripheral.
    pub unsafe fn pulse(offset: u32, bits: u32) {
        unsafe { REGS.pulse(offset, bits) }
    }
}

/// The pins and peripheral VGA output uses, owned while video exists.
pub struct VgaPins {
    pub i2s1: I2S1<'static>,
    pub red0: Gpio21<'static>,
    pub red1: Gpio22<'static>,
    pub green0: Gpio18<'static>,
    pub green1: Gpio19<'static>,
    pub blue0: Gpio4<'static>,
    pub blue1: Gpio5<'static>,
    pub hsync: Gpio23<'static>,
    pub vsync: Gpio15<'static>,
}

/// One framebuffer: packed pixel values, in chunks of whole rows, found
/// through a table of row pointers. The interrupt handler reads rows
/// through the same table, so moving whole rows ([`Frame::move_rows`]) is
/// a matter of reordering it.
struct Frame {
    /// Bytes per row.
    stride: usize,
    /// Words each row takes, to the next whole one.
    words: usize,
    /// Start of each row, a permutation of the rows in `_chunks`. Atomic so
    /// that the interrupt handler, reading it on the other core, only ever
    /// sees whole pointers to rows. Boxed: `Shared` points at it.
    rows: InternalBox<[AtomicPtr<u8>]>,
    /// The memory the rows are in: words, so that rows can be drawn into as
    /// words ([`Frame::words_mut`]).
    _chunks: Vec<CapsBuffer<u32>>,
}

impl Frame {
    fn new(stride: usize, height: usize) -> Option<Frame> {
        let words = stride.div_ceil(4);
        let rows_per_chunk = (CHUNK_BYTES / (4 * words)).clamp(1, height);
        let mut chunks = Vec::new();
        let mut rows = Vec::with_capacity(height);

        while rows.len() < height {
            let n = rows_per_chunk.min(height - rows.len());
            let mut chunk = CapsBuffer::<u32>::internal(n * words)?;
            let base = chunk.as_mut_ptr();

            // SAFETY: each row is within the chunk.
            rows.extend((0..n).map(|i| unsafe { base.add(i * words).cast() }));
            chunks.push(chunk);
        }

        Some(Frame {
            stride,
            words,
            rows: InternalBox::from_fn(height, |y| AtomicPtr::new(rows[y]))?,
            _chunks: chunks,
        })
    }

    /// Row `y` as words, little-endian.
    fn words(&self, y: usize) -> &[u32] {
        // SAFETY: every row pointer is to `words` words of `_chunks`.
        unsafe { slice::from_raw_parts(self.rows[y].load(Ordering::Relaxed).cast(), self.words) }
    }

    fn words_mut(&mut self, y: usize) -> &mut [u32] {
        // SAFETY: as words; and as row_mut.
        unsafe {
            slice::from_raw_parts_mut(self.rows[y].load(Ordering::Relaxed).cast(), self.words)
        }
    }

    fn row_mut(&mut self, y: usize) -> &mut [u8] {
        // SAFETY: every row pointer is to at least `stride` bytes of
        // `_chunks`; the rows are distinct, and `&mut self` excludes
        // other borrows of them (the interrupt handler only reads).
        unsafe { slice::from_raw_parts_mut(self.rows[y].load(Ordering::Relaxed), self.stride) }
    }

    /// Rows `a` and `b` (which differ), `a` to read and `b` to write.
    fn row_pair(&mut self, a: usize, b: usize) -> (&[u32], &mut [u32]) {
        assert_ne!(a, b);
        // SAFETY: as words_mut; rows a and b are distinct memory.
        unsafe {
            (
                slice::from_raw_parts(self.rows[a].load(Ordering::Relaxed).cast(), self.words),
                slice::from_raw_parts_mut(self.rows[b].load(Ordering::Relaxed).cast(), self.words),
            )
        }
    }

    /// Move rows `src..src + h` to `dst..dst + h` by rotating the row
    /// table's entries from the lower band's start to the higher band's
    /// end. The other rows in that span get rows the move covered, so
    /// their pixels are unspecified; rows outside it are unchanged.
    fn move_rows(&mut self, src: usize, h: usize, dst: usize) {
        packed::move_rows(
            &self.rows,
            |row| row.load(Ordering::Relaxed),
            |row, p| row.store(p, Ordering::Relaxed),
            src,
            h,
            dst,
        );
    }
}

/// The rows of the framebuffer being drawn into ([`Video::rows`]).
pub struct FrameRows<'a> {
    rows: &'a [AtomicPtr<u8>],
    words: usize,
    _frame: core::marker::PhantomData<&'a mut Frame>,
}

impl packed::Rows for FrameRows<'_> {
    #[inline(always)]
    fn row(&mut self, y: usize) -> &mut [u32] {
        let Some(row) = self.rows.get(y) else {
            return &mut [];
        };

        // SAFETY: as Frame::words_mut, which `_frame` borrows it like; one
        // row at a time, as this borrows `self`.
        unsafe { slice::from_raw_parts_mut(row.load(Ordering::Relaxed).cast(), self.words) }
    }
}

/// The copper's bands: a lookup table for each distinct palette. Rows go
/// to bands as [`vdp_core::video::band_for_row`].
/// In internal RAM, as the interrupt handler reads them.
struct Bands {
    /// Each band's end row, and its table; at least one.
    bands: InternalBox<[(u16, usize)]>,
    tables: CapsBuffer<[u32; 512]>,
}

impl Bands {
    #[unsafe(link_section = ".iram1.video_table_for")]
    fn table_for(&self, y: usize) -> &[u32; 512] {
        let y = y as u16;

        let mut i = 0;
        while i < self.bands.len() - 1 && y >= self.bands[i].0 {
            i += 1;
        }

        &self.tables[self.bands[i].1]
    }
}

/// What the interrupt handler works from. Lives in an [`InternalBox`] whose
/// address is the handler's argument, from before the interrupt is
/// allocated until after it is freed.
struct Shared {
    width: usize,
    height: usize,
    /// Rows a frame lasts, with the blanking.
    total: usize,
    bpp: u8,
    scans: usize,
    descriptors: *const DmaDescriptor,
    lines: [*mut u32; LINE_BUFFERS],
    /// Row pointer tables of each framebuffer (the same twice if single
    /// buffered), owned by their [`Frame`]s.
    rows: [*const AtomicPtr<u8>; 2],
    /// The framebuffer on screen.
    shown: AtomicUsize,
    /// Switch `shown` at the start of the next frame.
    swap_pending: AtomicBool,
    /// Frames begun (in any mode), counted when nothing more of the one
    /// before is to be rendered: its last [`HALF`] rows are still to be
    /// sent, from the line buffers.
    frames: AtomicU32,
    /// When the last of them began: [`time_us`], set just after `frames`.
    frame_start: AtomicU32,
    /// [`packed::signal_table`] for the hardware palette.
    table: UnsafeCell<[u32; 512]>,
    /// Signal byte for a black pixel, with idle syncs.
    idle: u8,
    /// The copper's bands, used instead of `table` if not null. Owned (a
    /// leaked `InternalBox`).
    bands: AtomicPtr<Bands>,
    /// Hardware sprites, if not null. Owned (a leaked `Box`: it, and the
    /// sprites' pixels, may be in PSRAM).
    sprites: AtomicPtr<Vec<HwSprite>>,
    /// Flash is being written, so the cache, and PSRAM, may be off: leave
    /// `sprites` alone.
    flash_busy: AtomicBool,
    /// The interrupt handler is running: what it read from `bands` and
    /// `sprites` cannot be freed yet, and it may be reading sprites.
    in_isr: AtomicBool,
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the interrupt has been freed (see Video::stop); the
        // pointers are ours.
        unsafe {
            free_internal(self.bands.swap(ptr::null_mut(), Ordering::SeqCst));
            free(self.sprites.swap(ptr::null_mut(), Ordering::SeqCst));
        }
    }
}

/// Drop a value leaked from a `Box`, if any.
///
/// # Safety
/// `p` is null or from `Box::into_raw`, and not used again.
unsafe fn free<T>(p: *mut T) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}

/// Drop a value leaked from an [`InternalBox`], if any.
///
/// # Safety
/// `p` is null or from `InternalBox::into_raw`, and not used again.
unsafe fn free_internal<T>(p: *mut T) {
    if !p.is_null() {
        drop(unsafe { InternalBox::from_raw(p) });
    }
}

impl Shared {
    /// Render rows `rows` of the shown framebuffer into their line
    /// buffers, with the copper's palettes and the hardware sprites.
    ///
    /// # Safety
    /// The row and line pointers must be valid; rows `< height`. Called by
    /// the interrupt handler (with `in_isr` set), or before it starts.
    #[unsafe(link_section = ".iram1.video_render_rows")]
    unsafe fn render_rows(&self, rows: core::ops::Range<usize>) {
        // SAFETY: freed only once in_isr is clear after being swapped out.
        let bands = unsafe { self.bands.load(Ordering::SeqCst).as_ref() };

        // While flash is written, no sprites: they may be in PSRAM.
        let sprites = if self.flash_busy.load(Ordering::SeqCst) {
            None
        } else {
            unsafe { self.sprites.load(Ordering::SeqCst).as_ref() }
        };

        for y in rows {
            // SAFETY: see above; tables are plain words.
            let table = match bands {
                Some(b) => b.table_for(y),
                None => unsafe { &*self.table.get() },
            };

            unsafe { self.render_row(y, table) };

            if let Some(sprites) = sprites {
                // SAFETY: as render_row.
                unsafe { self.draw_sprites(y, sprites) };
            }
        }
    }

    /// Draw `sprites` over row `y`'s line buffer.
    ///
    /// # Safety
    /// As [`Shared::render_row`].
    #[unsafe(link_section = ".iram1.video_draw_sprites")]
    unsafe fn draw_sprites(&self, y: usize, sprites: &[HwSprite]) {
        // SAFETY: line buffers are `width` bytes.
        let line = unsafe {
            slice::from_raw_parts_mut(self.lines[y % LINE_BUFFERS].cast::<u8>(), self.width)
        };

        for s in sprites {
            let Some((x, first, n)) = s.span(y as u16, self.width as u16) else {
                continue;
            };

            for i in 0..n {
                if let Some(c) = s.pixel(first + i) {
                    let b = &mut line[(x + i) ^ 2];
                    if s.xor {
                        *b ^= signals(0, c);
                    } else {
                        *b = signals(self.idle, c);
                    }
                }
            }
        }
    }

    /// Render row `y` of the shown framebuffer into its line buffer
    /// through `table`.
    ///
    /// # Safety
    /// The row and line pointers must be valid; `y < height`.
    #[inline(always)]
    unsafe fn render_row(&self, y: usize, table: &[u32; 512]) {
        let shown = self.shown.load(Ordering::Relaxed);

        // SAFETY: rows are `stride` bytes and line buffers `width / 4`
        // words, alive while the interrupt is (see Scanout). The handler
        // reads a row while the main code may be drawing into it: at worst
        // a line shows a half-drawn row, as on any framebuffer.
        unsafe {
            let src = slice::from_raw_parts(
                (*self.rows[shown].add(y)).load(Ordering::Relaxed),
                packed::stride(self.width, self.bpp),
            );
            let dst = slice::from_raw_parts_mut(self.lines[y % LINE_BUFFERS], self.width / 4);
            packed::render(self.bpp, table, src, dst);
        }
    }

    /// Set the lookup table from each pixel value's signal byte. Written
    /// while the handler may be reading it: a palette change can show half
    /// done for a line.
    fn set_signals(&self, signals: &[u8]) {
        let table = packed::signal_table(self.bpp, signals);
        // SAFETY: plain words, written whole; see above.
        unsafe { ptr::write_volatile(self.table.get(), table) };
    }

    /// Put `new` in `slot`, and return what was there once the interrupt
    /// handler cannot be reading it, for the caller to free.
    fn replace<T>(&self, slot: &AtomicPtr<T>, new: *mut T) -> *mut T {
        let old = slot.swap(new, Ordering::SeqCst);
        self.wait_isr();
        old
    }

    /// Wait for any run of the interrupt handler to finish. It sets
    /// `in_isr` before it loads anything else, so once that is seen clear,
    /// any run that started before this call has finished.
    fn wait_isr(&self) {
        while self.in_isr.load(Ordering::SeqCst) {
            core::hint::spin_loop();
        }
    }

    fn set_bands(&self, new: Option<InternalBox<Bands>>) {
        let old = self.replace(
            &self.bands,
            new.map_or(ptr::null_mut(), InternalBox::into_raw),
        );

        // SAFETY: from InternalBox::into_raw, and no longer reachable.
        unsafe { free_internal(old) };
    }

    /// Set the hardware sprites; none if `new` is empty.
    fn set_sprites(&self, new: &[HwSprite]) {
        // Boxed: an AtomicPtr needs a thin pointer.
        let new = if new.is_empty() {
            ptr::null_mut()
        } else {
            Box::into_raw(Box::new(new.to_vec()))
        };

        let old = self.replace(&self.sprites, new);
        // SAFETY: from Box::into_raw, and no longer reachable.
        unsafe { free(old) };
    }
}

/// The time in microseconds, wrapping every 71 minutes. Always inlined, as
/// the interrupt handler uses it: `esp_timer_get_time` is in IRAM
/// (`CONFIG_ESP_TIMER_IN_IRAM`, on by default).
#[inline(always)]
fn time_us() -> u32 {
    // SAFETY: esp_timer runs from startup; this only reads it.
    unsafe { esp_timer_get_time() as u32 }
}

/// I2S1 interrupt: a row [`raises_interrupt`] picks has been sent, so its
/// half of the line buffers is free: render the rows due in it next, which
/// are sent after the next [`HALF`] rows. At the end of the screen that is
/// the blanking, so a frame begins instead, and its first rows are rendered
/// when they are due.
#[unsafe(link_section = ".iram1.video_isr")]
unsafe extern "C" fn isr(arg: *mut c_void) {
    use reg::*;

    // SAFETY: arg is the Box<Shared> kept alive while the interrupt is
    // allocated; registers are ours (I2S1 is owned by the Video).
    unsafe {
        let s = &*(arg as *const Shared);
        let status = read(INT_ST);
        write(INT_CLR, status);

        if status & OUT_EOF_INT == 0 {
            return;
        }

        let desc = read(OUT_EOF_DES_ADDR) as usize;
        let index = (desc - s.descriptors as usize) / core::mem::size_of::<DmaDescriptor>();

        // Visible rows have two descriptors per scan, blank ones one.
        let visible = 2 * s.scans * s.height;
        let y = if index < visible {
            index / 2 / s.scans
        } else {
            s.height + (index - visible) / s.scans
        };

        let mut first = y + 1 + HALF;
        if first == s.height {
            if s.swap_pending.swap(false, Ordering::Acquire) {
                s.shown.fetch_xor(1, Ordering::Relaxed);
            }
            s.frames.fetch_add(1, Ordering::Release);
            s.frame_start.store(time_us(), Ordering::Release);
            return;
        }

        if first >= s.total {
            first -= s.total;
        }

        s.in_isr.store(true, Ordering::SeqCst);
        s.render_rows(first..first + HALF);
        s.in_isr.store(false, Ordering::SeqCst);
    }
}

/// Whether the end of row `y` raises the interrupt, in a mode of `height`
/// visible rows and `total` with the blanking: every [`HALF`] rows, in step
/// with the visible ones, but not in the blanking until the next frame's
/// first rows are due. More than [`HALF`] rows must be blank.
fn raises_interrupt(y: usize, height: usize, total: usize) -> bool {
    if y < height - 1 {
        (y + 1).is_multiple_of(HALF)
    } else {
        y + 1 == total - HALF || y + 1 == total
    }
}

/// The core the I2S1 interrupt runs on: away from the VDU loop (the main
/// task, core 0). Audio is on this core too, below [`ISR_LEVEL`].
const ISR_CORE: u32 = 1;

/// The I2S1 interrupt's level: 3, the highest a Rust handler can have, so
/// it preempts the audio (I2S0) interrupt at level 1, and the FreeRTOS
/// tick, on its core. Critical sections still mask it (they mask up to
/// level 3). It is allocated as an IRAM interrupt (see the module docs):
/// `esp_intr_alloc` refuses that if the handler is not in IRAM.
const ISR_LEVEL: u32 = ESP_INTR_FLAG_LEVEL3;

/// Allocate the I2S1 interrupt with `shared` as its argument, on
/// [`ISR_CORE`]: `esp_intr_alloc` uses the calling core, so it is called
/// from that core's IPC task. (`esp_intr_free` handles freeing it from
/// another core itself.)
///
/// # Safety
/// `shared` must stay at its address until the interrupt is freed.
unsafe fn alloc_isr(shared: &Shared) -> Result<intr_handle_t, esp_err_t> {
    struct Alloc {
        arg: *mut c_void,
        intr: intr_handle_t,
        err: esp_err_t,
    }

    unsafe extern "C" fn alloc(p: *mut c_void) {
        // SAFETY: p is the Alloc below, borrowed until the call returns.
        let a = unsafe { &mut *p.cast::<Alloc>() };

        a.err = unsafe {
            esp_intr_alloc(
                periph_interrupt_t_ETS_I2S1_INTR_SOURCE as i32,
                (ISR_LEVEL | ESP_INTR_FLAG_IRAM) as i32,
                Some(isr),
                a.arg,
                &mut a.intr,
            )
        };
    }

    let mut a = Alloc {
        arg: ptr::from_ref(shared).cast_mut().cast(),
        intr: ptr::null_mut(),
        err: ESP_OK,
    };

    // SAFETY: esp_ipc_call_blocking returns once alloc has run.
    let err = unsafe { esp_ipc_call_blocking(ISR_CORE, Some(alloc), ptr::from_mut(&mut a).cast()) };

    match (err, a.err) {
        (ESP_OK, ESP_OK) => Ok(a.intr),
        (ESP_OK, e) | (e, _) => Err(e),
    }
}

/// Buffers and state of a running mode. Must outlive the DMA and the
/// interrupt reading them.
struct Scanout {
    width: u16,
    height: u16,
    bpp: u8,
    /// One framebuffer, or two if double buffered.
    frames: Vec<Frame>,
    /// The framebuffer being drawn into.
    drawing: usize,
    shared: InternalBox<Shared>,
    intr: intr_handle_t,
    /// Signal byte for a black pixel, with idle syncs.
    idle: u8,
    /// A copy of one row, for copy_rect.
    scratch: Vec<u32>,
    _lines: Vec<CapsBuffer<u32>>,
    _blank: CapsBuffer<u8>,
    _blank_vsync: CapsBuffer<u8>,
    _descriptors: CapsBuffer<DmaDescriptor>,
}

impl Scanout {
    fn frame(&mut self) -> &mut Frame {
        &mut self.frames[self.drawing]
    }
}

/// VGA output on I2S1.
pub struct Video {
    pins: VgaPins,
    scanout: Option<Scanout>,
    /// Frames begun when output last stopped, for the next mode to count
    /// on from.
    frames: u32,
}

impl Video {
    pub fn new(pins: VgaPins) -> Self {
        Video {
            pins,
            scanout: None,
            frames: 0,
        }
    }

    /// Stop any current output and start `mode`, cleared to pixel value 0;
    /// a paletted mode starts with a black palette.
    pub fn set_mode(&mut self, mode: &VideoMode) -> Result<(), VideoError> {
        self.stop();

        let m = &mode.modeline;
        let width = usize::from(m.h_visible);
        let height = usize::from(m.v_visible);
        let total = m.v_total() as usize;
        let line = m.h_total() as usize;
        let bpp = bits_per_pixel(mode.info.colours);

        // DMA lengths must be whole words (the x ^ 2 byte order needs it
        // too), rendering is in whole bytes of pixels, and rows map onto
        // the line buffers the same way every frame. The blanking must be
        // long enough for `raises_interrupt`.
        if !width.is_multiple_of(8)
            || !line.is_multiple_of(4)
            || line >= 4096
            || !height.is_multiple_of(LINE_BUFFERS)
            || total <= height + HALF
        {
            return Err(VideoError::Unsupported);
        }

        let stride = packed::stride(width, bpp);

        let hsync_active = !m.h_sync_negative;
        let vsync_active = !m.v_sync_negative;
        let sync_bits = |hsync: bool, vsync: bool| -> u8 {
            (u8::from(hsync == hsync_active) << HSYNC_BIT)
                | (u8::from(vsync == vsync_active) << VSYNC_BIT)
        };

        let idle = sync_bits(false, false);

        // Line buffers first: they need DMA-capable memory, the
        // framebuffers only internal.
        let mut lines = Vec::with_capacity(LINE_BUFFERS);
        for _ in 0..LINE_BUFFERS {
            lines.push(CapsBuffer::<u32>::dma(width / 4).ok_or(VideoError::OutOfMemory)?);
        }

        // Blank line: visible (black) | front porch | sync | back porch.
        let hsync_start = width + usize::from(m.h_front_porch);
        let hsync_end = hsync_start + usize::from(m.h_sync);
        let mut blank = CapsBuffer::<u8>::dma(line).ok_or(VideoError::OutOfMemory)?;
        let mut blank_vsync = CapsBuffer::<u8>::dma(line).ok_or(VideoError::OutOfMemory)?;

        for x in 0..line {
            let hsync = (hsync_start..hsync_end).contains(&x);
            blank[x ^ 2] = sync_bits(hsync, false);
            blank_vsync[x ^ 2] = sync_bits(hsync, true);
        }

        // Descriptors: visible lines are line buffer + blanking tail, other
        // lines one whole blank line. The end of a row's last scan may raise
        // the interrupt.
        let scans = usize::from(m.scan);
        let blank_lines = total - height;
        let count = scans * (2 * height + blank_lines);
        let mut descriptors =
            CapsBuffer::<DmaDescriptor>::dma(count).ok_or(VideoError::OutOfMemory)?;

        let v_sync_start = height + usize::from(m.v_front_porch);
        let v_sync_end = v_sync_start + usize::from(m.v_sync);
        let mut d = 0;

        for y in 0..total {
            for scan in 0..scans {
                let eof = scan == scans - 1 && raises_interrupt(y, height, total);
                if y < height {
                    let buf = lines[y % LINE_BUFFERS].as_ptr().cast::<u8>();
                    descriptors[d].set(buf, width, false);
                    descriptors[d + 1].set(blank[width..].as_ptr(), line - width, eof);
                    d += 2;
                } else {
                    let b = if (v_sync_start..v_sync_end).contains(&y) {
                        &blank_vsync
                    } else {
                        &blank
                    };
                    descriptors[d].set(b.as_ptr(), line, eof);
                    d += 1;
                }
            }
        }
        debug_assert_eq!(d, count);

        // Link into a loop.
        let base = descriptors.as_ptr() as u32;
        let size = core::mem::size_of::<DmaDescriptor>() as u32;
        for i in 0..count {
            descriptors[i].next = base + ((i + 1) % count) as u32 * size;
        }

        let mut frames = Vec::new();
        for _ in 0..if mode.double_buffered { 2 } else { 1 } {
            frames.push(Frame::new(stride, height).ok_or(VideoError::OutOfMemory)?);
        }

        // The tables are boxed, so stay put as the frames move.
        let rows0 = frames[0].rows.as_ptr();
        let rows1 = frames[frames.len() - 1].rows.as_ptr();

        let mut line_ptrs = [ptr::null_mut(); LINE_BUFFERS];
        for (p, l) in line_ptrs.iter_mut().zip(&mut lines) {
            *p = l.as_mut_ptr();
        }

        let shared = InternalBox::new(Shared {
            width,
            height,
            total,
            bpp,
            scans,
            descriptors: descriptors.as_ptr(),
            lines: line_ptrs,
            rows: [rows0, rows1],
            shown: AtomicUsize::new(0),
            swap_pending: AtomicBool::new(false),
            frames: AtomicU32::new(self.frames),
            frame_start: AtomicU32::new(time_us()),
            table: UnsafeCell::new([0; 512]),
            idle,
            bands: AtomicPtr::new(ptr::null_mut()),
            sprites: AtomicPtr::new(ptr::null_mut()),
            flash_busy: AtomicBool::new(false),
            in_isr: AtomicBool::new(false),
        })
        .ok_or(VideoError::OutOfMemory)?;

        // 64 colours are fixed; palettes start black until set.
        let sig: Vec<u8> = if bpp == 8 {
            (0..64).map(|v| signals(idle, Rgb222::new(v))).collect()
        } else {
            vec![idle; 1 << bpp]
        };

        shared.set_signals(&sig);

        // The first frame's first rows, before the DMA reaches them.
        // SAFETY: pointers set up above; LINE_BUFFERS <= height.
        unsafe { shared.render_rows(0..LINE_BUFFERS) };

        self.connect_pins();
        // SAFETY: we own I2S1 (self.pins.i2s1), and every buffer the
        // descriptors point to is kept in self.scanout until stop().
        unsafe { start_i2s(m.pixel_clock_hz, descriptors.as_ptr())? };

        // SAFETY: shared is boxed (fixed address) and outlives the
        // interrupt, freed in stop() before it is dropped.
        let intr = unsafe { alloc_isr(&shared) };
        let Ok(intr) = intr else {
            // SAFETY: started above.
            unsafe { stop_i2s() };
            return Err(VideoError::Unsupported);
        };

        // SAFETY: we own I2S1.
        unsafe {
            reg::write(reg::INT_CLR, 0xffff_ffff);
            reg::write(reg::INT_ENA, reg::OUT_EOF_INT);
        }

        self.scanout = Some(Scanout {
            width: m.h_visible,
            height: m.v_visible,
            bpp,
            frames,
            drawing: usize::from(mode.double_buffered),
            shared,
            intr,
            idle,
            scratch: vec![0; stride.div_ceil(4)],
            _lines: lines,
            _blank: blank,
            _blank_vsync: blank_vsync,
            _descriptors: descriptors,
        });
        Ok(())
    }

    /// Stop output, if running, and free its buffers.
    pub fn stop(&mut self) {
        if let Some(s) = self.scanout.take() {
            // SAFETY: we own I2S1; the interrupt and output were started by
            // set_mode, and are stopped before the buffers go. esp_intr_free
            // runs on the interrupt's core (via IPC), so a handler run there
            // has finished when it returns.
            unsafe {
                reg::write(reg::INT_ENA, 0);
                esp_intr_free(s.intr);
                stop_i2s();
            }

            self.frames = s.shared.frames.load(Ordering::Acquire);
            drop(s);
        }
    }

    /// Set the colour of each pixel value.
    pub fn set_palette(&mut self, palette: &[Rgb222]) {
        if let Some(s) = self.scanout.as_mut()
            && !palette.is_empty()
        {
            let sig: Vec<u8> = palette.iter().map(|&c| signals(s.idle, c)).collect();
            s.shared.set_signals(&sig);
            s.shared.set_bands(None);
        }
    }

    /// Set a palette for each band of rows (the copper).
    pub fn set_palette_bands(&mut self, bands: &[PaletteBand]) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        if bands.is_empty() || s.bpp == 8 {
            return;
        }

        // One table for each distinct palette.
        let mut palettes: Vec<&[Rgb222]> = Vec::new();
        let mut list: Vec<(u16, usize)> = Vec::with_capacity(bands.len());

        for b in bands {
            let i = palettes
                .iter()
                .position(|&p| p == b.palette)
                .unwrap_or_else(|| {
                    palettes.push(b.palette);
                    palettes.len() - 1
                });
            list.push((b.end_row, i));
        }

        // In internal RAM, for the interrupt handler; left as they were if
        // there is not enough.
        let Some(mut tables) = CapsBuffer::<[u32; 512]>::internal(palettes.len()) else {
            return;
        };

        for (t, p) in tables.iter_mut().zip(&palettes) {
            let sig: Vec<u8> = p.iter().map(|&c| signals(s.idle, c)).collect();
            *t = packed::signal_table(s.bpp, &sig);
        }

        let Some(new) = InternalBox::from_fn(list.len(), |i| list[i])
            .and_then(|bands| InternalBox::new(Bands { bands, tables }))
        else {
            return;
        };

        s.shared.set_bands(Some(new));
    }

    /// Set the hardware sprites drawn over the picture.
    pub fn set_hw_sprites(&mut self, sprites: &[HwSprite]) {
        if let Some(s) = self.scanout.as_mut() {
            s.shared.set_sprites(sprites);
        }
    }

    /// Run `f`, which writes flash, with the interrupt handler kept off
    /// what may be in PSRAM (hardware sprites), which flash operations make
    /// unreadable (see the module docs). Sprites are not drawn meanwhile.
    pub fn flash_op<R>(&self, f: impl FnOnce() -> R) -> R {
        let Some(s) = self.scanout.as_ref() else {
            return f();
        };

        // The handler sets in_isr, then reads flash_busy: once in_isr is
        // seen clear after this store, no run is reading sprites, and
        // later runs see flash_busy.
        s.shared.flash_busy.store(true, Ordering::SeqCst);
        s.shared.wait_isr();
        let r = f();
        s.shared.flash_busy.store(false, Ordering::SeqCst);
        r
    }

    /// The frame on screen, and how long ago it began (see
    /// [`Shared::frames`]).
    pub fn frame(&self) -> VideoFrame {
        let Some(s) = self.scanout.as_ref().map(|s| &s.shared) else {
            return VideoFrame {
                count: self.frames,
                elapsed: Duration::ZERO,
            };
        };

        // If a frame begins meanwhile, read both again. The handler sets
        // the count first, so the start is at worst the last frame's: this
        // frame then seems overdue, not one that has just begun.
        loop {
            let count = s.frames.load(Ordering::Acquire);
            let start = s.frame_start.load(Ordering::Acquire);
            if s.frames.load(Ordering::Acquire) == count {
                return VideoFrame {
                    count,
                    elapsed: Duration::from_micros(time_us().wrapping_sub(start).into()),
                };
            }
        }
    }

    /// Show the buffer drawn into (if double buffered) at the next frame,
    /// and wait for it to begin.
    pub fn swap_buffers(&mut self) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let double = s.frames.len() == 2;
        if double {
            s.shared.swap_pending.store(true, Ordering::Release);
        }

        let frame = s.shared.frames.load(Ordering::Acquire);
        let start = Instant::now();

        // A frame takes at most 20ms; give up if the interrupt is not
        // running rather than hang.
        while s.shared.frames.load(Ordering::Acquire) == frame
            && start.elapsed() < Duration::from_millis(100)
        {
            core::hint::spin_loop();
        }

        if double {
            s.drawing = 1 - s.shared.shown.load(Ordering::Relaxed);
        }
    }

    pub fn write_span(&mut self, x: u16, y: u16, pixels: &[u8]) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let len = u16::try_from(pixels.len()).unwrap_or(u16::MAX);

        if let Some((x, y, w, _)) = clip_rect(s.width, s.height, x, y, len, 1) {
            let bpp = s.bpp;
            let (x, w) = (usize::from(x), usize::from(w));

            if bpp == 8 {
                s.frame().row_mut(usize::from(y))[x..x + w].copy_from_slice(&pixels[..w]);
            } else {
                packed::write(s.frame().words_mut(usize::from(y)), bpp, x, &pixels[..w]);
            }
        }
    }

    pub fn read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let len = u16::try_from(pixels.len()).unwrap_or(u16::MAX);

        if let Some((x, y, w, _)) = clip_rect(s.width, s.height, x, y, len, 1) {
            let bpp = s.bpp;
            let (x, w) = (usize::from(x), usize::from(w));

            if bpp == 8 {
                pixels[..w].copy_from_slice(&s.frame().row_mut(usize::from(y))[x..x + w]);
            } else {
                packed::read(s.frame().words(usize::from(y)), bpp, x, &mut pixels[..w]);
            }
        }
    }

    /// Row `y` of the framebuffer being drawn into, if it is on screen.
    #[inline]
    pub fn packed_row(&mut self, y: u16) -> Option<packed::Row<'_>> {
        let s = self.scanout.as_mut()?;
        if y >= s.height {
            return None;
        }

        Some(packed::Row {
            bpp: s.bpp,
            words: s.frames[s.drawing].words_mut(usize::from(y)),
        })
    }

    /// The rows of the framebuffer being drawn into, and the bits a pixel
    /// has.
    #[inline]
    pub fn rows(&mut self) -> Option<(u8, FrameRows<'_>)> {
        let s = self.scanout.as_mut()?;
        let bpp = s.bpp;
        let frame = s.frame();

        Some((
            bpp,
            FrameRows {
                rows: &frame.rows,
                words: frame.words,
                _frame: core::marker::PhantomData,
            },
        ))
    }

    /// Call `f` with each of `rows` of the framebuffer being drawn into;
    /// `false` if they are not all on screen.
    #[inline]
    pub fn packed_rows(
        &mut self,
        rows: core::ops::Range<u16>,
        mut f: impl FnMut(packed::Row<'_>),
    ) -> bool {
        let Some(s) = self.scanout.as_mut() else {
            return false;
        };

        let bpp = s.bpp;
        let frame = s.frame();
        let words = frame.words;
        let Some(rows) = frame.rows.get(usize::from(rows.start)..usize::from(rows.end)) else {
            return false;
        };

        for row in rows {
            // SAFETY: as Frame::words_mut; one row at a time.
            let words =
                unsafe { slice::from_raw_parts_mut(row.load(Ordering::Relaxed).cast(), words) };
            f(packed::Row { bpp, words });
        }

        true
    }

    pub fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let Some((x, y, w, h)) = clip_rect(s.width, s.height, x, y, w, h) else {
            return;
        };

        let bpp = s.bpp;
        let (x0, x1) = (usize::from(x), usize::from(x + w));

        for row in usize::from(y)..usize::from(y + h) {
            packed::fill(s.frame().words_mut(row), bpp, x0, x1, pixel);
        }
    }

    pub fn xor_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let Some((x, y, w, h)) = clip_rect(s.width, s.height, x, y, w, h) else {
            return;
        };

        let bpp = s.bpp;
        let (x0, x1) = (usize::from(x), usize::from(x + w));

        for row in usize::from(y)..usize::from(y + h) {
            packed::xor(s.frame().words_mut(row), bpp, x0, x1, pixel);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let Some((sx, sy, w, h, dx, dy)) = clip_copy(s.width, s.height, sx, sy, w, h, dx, dy)
        else {
            return;
        };

        let bpp = s.bpp;
        let (sx, dx, w) = (usize::from(sx), usize::from(dx), usize::from(w));

        if sy == dy {
            // Each row onto itself: through scratch, the source's words only.
            let source = packed::words(bpp, sx, w);
            let mut scratch = core::mem::take(&mut s.scratch);

            for y in usize::from(sy)..usize::from(sy + h) {
                let row = s.frame().words_mut(y);
                scratch[source.clone()].copy_from_slice(&row[source.clone()]);
                packed::copy(&scratch, sx, row, dx, w, bpp);
            }

            s.scratch = scratch;
            return;
        }

        // Between distinct rows, copying away from the direction of travel.
        let (sy, dy) = (usize::from(sy), usize::from(dy));
        let frame = s.frame();

        let mut copy = |r: usize| {
            let (src, dst) = frame.row_pair(sy + r, dy + r);
            packed::copy(src, sx, dst, dx, w, bpp);
        };

        if dy > sy {
            (0..usize::from(h)).rev().for_each(&mut copy);
        } else {
            (0..usize::from(h)).for_each(&mut copy);
        }
    }

    /// Move rows `sy..sy + h`, whole, to `dy..dy + h` by reordering row
    /// pointers; the other rows between them are left unspecified (see
    /// [`Frame::move_rows`]). Clipped as [`Video::copy_rect`].
    pub fn move_rows(&mut self, sy: u16, h: u16, dy: u16) {
        let Some(s) = self.scanout.as_mut() else {
            return;
        };

        let Some((_, sy, _, h, _, dy)) = clip_copy(s.width, s.height, 0, sy, s.width, h, 0, dy)
        else {
            return;
        };

        s.frame()
            .move_rows(usize::from(sy), usize::from(h), usize::from(dy));
    }

    /// Route the pins to I2S1's parallel data outputs.
    fn connect_pins(&self) {
        let p = &self.pins;
        let pins = [
            (p.red0.pin(), RED_BIT),
            (p.red1.pin(), RED_BIT + 1),
            (p.green0.pin(), GREEN_BIT),
            (p.green1.pin(), GREEN_BIT + 1),
            (p.blue0.pin(), BLUE_BIT),
            (p.blue1.pin(), BLUE_BIT + 1),
            (p.hsync.pin(), HSYNC_BIT),
            (p.vsync.pin(), VSYNC_BIT),
        ];

        for (pin, bit) in pins {
            // SAFETY: we own these pins (self.pins).
            unsafe {
                esp_rom_gpio_pad_select_gpio(pin as u32);
                gpio_set_direction(pin as _, gpio_mode_t_GPIO_MODE_OUTPUT);
                esp_rom_gpio_connect_out_signal(
                    pin as u32,
                    I2S1O_DATA_OUT0_IDX + u32::from(bit),
                    false,
                    false,
                );
            }
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The signal byte showing `colour`, with sync bits `idle`.
#[unsafe(link_section = ".iram1.video_signals")]
fn signals(idle: u8, colour: Rgb222) -> u8 {
    let (r, g, b) = colour.levels();
    idle | (r << RED_BIT) | (g << GREEN_BIT) | (b << BLUE_BIT)
}

/// Configure I2S1 as vdp-gl's `GPIOStream::play()` does, and start DMA from
/// `descriptors`.
///
/// # Safety
/// Caller must own I2S1, and keep the descriptor list and every buffer it
/// references alive and unmoved until [`stop_i2s`].
unsafe fn start_i2s(
    pixel_clock_hz: u32,
    descriptors: *const DmaDescriptor,
) -> Result<(), VideoError> {
    use reg::*;

    // Make descriptor and buffer writes visible before the DMA reads them.
    compiler_fence(Ordering::SeqCst);

    unsafe {
        periph_module_enable(periph_module_t_PERIPH_I2S1_MODULE);

        pulse(CONF, TX_RESET);
        pulse(LC_CONF, OUT_RST);
        pulse(CONF, TX_FIFO_RESET);

        // LCD mode, 8-bit parallel.
        write(CONF2, LCD_EN | LCD_TX_WRX2_EN);
        write(SAMPLE_RATE_CONF, 8 << TX_BITS_MOD_S);

        // Clock: APLL at twice the pixel clock (at most APLL_MAX_HZ),
        // divided by 2.
        periph_rtc_apll_acquire();
        let mut real_hz = 0;
        let apll_hz = pixel_clock_hz.saturating_mul(2).min(APLL_MAX_HZ);
        if periph_rtc_apll_freq_set(apll_hz, &mut real_hz) != ESP_OK {
            periph_rtc_apll_release();
            periph_module_disable(periph_module_t_PERIPH_I2S1_MODULE);
            return Err(VideoError::Unsupported);
        }

        write(
            CLKM_CONF,
            (2 << CLKM_DIV_NUM_S) | (0 << CLKM_DIV_B_S) | (1 << CLKM_DIV_A_S) | CLKA_ENA,
        );
        set(SAMPLE_RATE_CONF, 1 << TX_BCK_DIV_NUM_S);

        write(
            FIFO_CONF,
            TX_FIFO_MOD_FORCE_EN | (1 << TX_FIFO_MOD_S) | (32 << TX_DATA_NUM_S) | DSCR_EN,
        );
        write(CONF1, TX_PCM_BYPASS);
        write(CONF_CHAN, 1 << TX_CHAN_MOD_S);
        set(CONF, TX_RIGHT_FIRST);
        write(TIMING, 0);

        pulse(LC_CONF, AHBM_RST | AHBM_FIFO_RST);

        write(LC_CONF, OUT_DATA_BURST_EN | OUTDSCR_BURST_EN);
        write(OUT_LINK, descriptors as u32 & OUTLINK_ADDR_M);
        set(OUT_LINK, OUTLINK_START);
        set(CONF, TX_START);
    }
    Ok(())
}

/// Stop I2S1 output and release its clock.
///
/// # Safety
/// Caller must own I2S1, which [`start_i2s`] started.
unsafe fn stop_i2s() {
    use reg::*;

    unsafe {
        clear(CONF, TX_START);
        set(OUT_LINK, OUTLINK_STOP);
        periph_module_disable(periph_module_t_PERIPH_I2S1_MODULE);
        periph_rtc_apll_release();
    }

    compiler_fence(Ordering::SeqCst);
}
