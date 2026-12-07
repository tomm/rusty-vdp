//! Capability-based memory allocation.
//!
//! PSRAM is integrated into `malloc()` (`CONFIG_SPIRAM_USE_MALLOC`), so
//! ordinary Rust heap allocations (`Box`, `Vec`, ...) may be placed in PSRAM:
//! small ones prefer internal DRAM, large ones PSRAM. That is the right
//! default for VDP data, but some buffers must be in internal RAM, notably
//! anything the I2S/SPI DMA engines read or write: on the ESP32, DMA can only
//! access internal DRAM, never PSRAM (or IRAM). [`CapsBuffer`] allocates
//! from an explicitly chosen region.

use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::{fmt, mem, slice};

use esp_idf_svc::sys::{
    MALLOC_CAP_8BIT, MALLOC_CAP_DMA, MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM,
    heap_caps_aligned_calloc, heap_caps_free, heap_caps_get_free_size,
    heap_caps_get_largest_free_block,
};

/// Where an allocation is placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemRegion {
    /// DMA-capable internal DRAM.
    Dma,
    /// Internal DRAM (byte-addressable), not necessarily DMA-capable.
    Internal,
    /// External PSRAM.
    Psram,
}

impl MemRegion {
    /// The `heap_caps` capability flags for this region.
    pub const fn caps(self) -> u32 {
        match self {
            MemRegion::Dma => MALLOC_CAP_DMA | MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT,
            MemRegion::Internal => MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT,
            MemRegion::Psram => MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT,
        }
    }

    /// Bytes currently free in this region.
    pub fn free_bytes(self) -> usize {
        unsafe { heap_caps_get_free_size(self.caps()) }
    }

    /// Largest single block that could currently be allocated in this region.
    pub fn largest_free_block(self) -> usize {
        unsafe { heap_caps_get_largest_free_block(self.caps()) }
    }

    /// The region `ptr` points into, if it is heap/static data memory.
    ///
    /// All internal DRAM on the ESP32 is DMA-capable, so internal data
    /// addresses report [`MemRegion::Dma`].
    pub fn of<T: ?Sized>(ptr: *const T) -> Option<MemRegion> {
        // ESP32 data address map (soc/esp32/include/soc/soc.h).
        const EXTRAM_DATA: core::ops::Range<usize> = 0x3F80_0000..0x3FC0_0000;
        const DMA_CAPABLE: core::ops::Range<usize> = 0x3FFA_E000..0x4000_0000;
        let addr = ptr as *const u8 as usize;
        if EXTRAM_DATA.contains(&addr) {
            Some(MemRegion::Psram)
        } else if DMA_CAPABLE.contains(&addr) {
            Some(MemRegion::Dma)
        } else {
            None
        }
    }
}

/// Element types for which all-zero bytes is a valid value, so a
/// [`CapsBuffer`] of them can be created zero-filled.
///
/// # Safety
/// The all-zero bit pattern must be a valid `Self`.
pub unsafe trait Zeroable: Copy {}

macro_rules! zeroable {
    ($($t:ty),*) => { $(unsafe impl Zeroable for $t {})* };
}
zeroable!(u8, u16, u32, u64, i8, i16, i32, i64, usize, isize);
unsafe impl<T: Zeroable, const N: usize> Zeroable for [T; N] {}

/// A fixed-length, zero-initialised buffer allocated with specific
/// `heap_caps` capabilities. Dereferences to `[T]`.
pub struct CapsBuffer<T: Zeroable> {
    ptr: NonNull<T>,
    len: usize,
    _owns: PhantomData<T>,
}

// SAFETY: CapsBuffer uniquely owns its allocation, like Box<[T]>.
unsafe impl<T: Zeroable + Send> Send for CapsBuffer<T> {}
unsafe impl<T: Zeroable + Sync> Sync for CapsBuffer<T> {}

impl<T: Zeroable> CapsBuffer<T> {
    /// `len` elements of DMA-capable internal DRAM, 32-bit aligned.
    pub fn dma(len: usize) -> Option<Self> {
        Self::in_region(len, MemRegion::Dma)
    }

    /// `len` elements of internal DRAM.
    pub fn internal(len: usize) -> Option<Self> {
        Self::in_region(len, MemRegion::Internal)
    }

    /// `len` elements of PSRAM.
    pub fn psram(len: usize) -> Option<Self> {
        Self::in_region(len, MemRegion::Psram)
    }

    /// `len` elements from `region`. `None` if there is not enough memory.
    pub fn in_region(len: usize, region: MemRegion) -> Option<Self> {
        Self::with_caps(len, region.caps())
    }

    /// `len` elements from memory with the raw `MALLOC_CAP_*` flags `caps`.
    /// `None` if there is not enough memory.
    ///
    /// The memory must be byte-addressable (include `MALLOC_CAP_8BIT`):
    /// it is accessed through ordinary Rust slices.
    pub fn with_caps(len: usize, caps: u32) -> Option<Self> {
        assert!(
            caps & MALLOC_CAP_8BIT != 0,
            "CapsBuffer memory must be byte-addressable (MALLOC_CAP_8BIT)"
        );
        if len == 0 || mem::size_of::<T>() == 0 {
            return Some(Self {
                ptr: NonNull::dangling(),
                len,
                _owns: PhantomData,
            });
        }
        // Word alignment at least: ESP32 DMA descriptors need it.
        let align = mem::align_of::<T>().max(4);
        // SAFETY: plain C allocation; calloc checks len * size overflow.
        let raw = unsafe { heap_caps_aligned_calloc(align, len, mem::size_of::<T>(), caps) };
        NonNull::new(raw.cast::<T>()).map(|ptr| Self {
            ptr,
            len,
            _owns: PhantomData,
        })
    }

    /// Size of the buffer in bytes.
    pub fn size_bytes(&self) -> usize {
        self.len * mem::size_of::<T>()
    }
}

impl<T: Zeroable> Deref for CapsBuffer<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: ptr is valid for len zero-initialised (valid) Ts.
        unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Zeroable> DerefMut for CapsBuffer<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as above, and we own the allocation uniquely.
        unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Zeroable> Drop for CapsBuffer<T> {
    fn drop(&mut self) {
        if self.len != 0 && mem::size_of::<T>() != 0 {
            // SAFETY: allocated by heap_caps_aligned_calloc, freed once.
            unsafe { heap_caps_free(self.ptr.as_ptr().cast()) };
        }
    }
}

impl<T: Zeroable + fmt::Debug> fmt::Debug for CapsBuffer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapsBuffer")
            .field("ptr", &self.ptr)
            .field("len", &self.len)
            .finish()
    }
}
