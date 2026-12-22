//! Capability-based memory allocation.
//!
//! PSRAM is integrated into `malloc()` (`CONFIG_SPIRAM_USE_MALLOC`), so
//! ordinary Rust heap allocations (`Box`, `Vec`, ...) may be placed in PSRAM:
//! small ones prefer internal DRAM, large ones PSRAM. That is the right
//! default for VDP data, but some buffers must be in internal RAM, notably
//! anything the I2S/SPI DMA engines read or write: on the ESP32, DMA can only
//! access internal DRAM, never PSRAM (or IRAM). [`CapsBuffer`] allocates
//! from an explicitly chosen region.

use core::alloc::Layout;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::{fmt, mem, ptr, slice};

use esp_idf_svc::sys::{
    MALLOC_CAP_8BIT, MALLOC_CAP_DMA, MALLOC_CAP_INTERNAL, MALLOC_CAP_SPIRAM,
    heap_caps_aligned_calloc, heap_caps_free, heap_caps_get_free_size,
    heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size, heap_caps_get_total_size,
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

    /// The fewest bytes free in this region since boot.
    pub fn min_free_bytes(self) -> usize {
        unsafe { heap_caps_get_minimum_free_size(self.caps()) }
    }

    /// Bytes in this region's heaps, free or not.
    pub fn total_bytes(self) -> usize {
        unsafe { heap_caps_get_total_size(self.caps()) }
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

/// A `Box` in internal DRAM. For what an IRAM interrupt handler reads
/// (`ESP_INTR_FLAG_IRAM`): it runs while flash operations have the cache
/// off, when PSRAM cannot be read either, and a plain `Box` may be in
/// PSRAM (above `CONFIG_SPIRAM_MALLOC_ALWAYSINTERNAL` bytes, or whenever
/// internal RAM runs short).
pub struct InternalBox<T: ?Sized> {
    ptr: NonNull<T>,
    _owns: PhantomData<T>,
}

// SAFETY: InternalBox uniquely owns its value, like Box<T>.
unsafe impl<T: ?Sized + Send> Send for InternalBox<T> {}
unsafe impl<T: ?Sized + Sync> Sync for InternalBox<T> {}

/// Internal DRAM for `layout`, uninitialised; dangling (but aligned) if
/// it is zero-sized. `None` if there is not enough.
fn alloc_internal(layout: Layout) -> Option<NonNull<u8>> {
    if layout.size() == 0 {
        // An aligned address, never dereferenced.
        return NonNull::new(ptr::without_provenance_mut(layout.align()));
    }

    // SAFETY: plain C allocation, of a power-of-two alignment.
    let raw = unsafe {
        heap_caps_aligned_calloc(
            layout.align().max(4),
            1,
            layout.size(),
            MemRegion::Internal.caps(),
        )
    };

    NonNull::new(raw.cast())
}

impl<T> InternalBox<T> {
    /// `value`, moved into internal DRAM. `None` if there is not enough.
    pub fn new(value: T) -> Option<Self> {
        let ptr = alloc_internal(Layout::new::<T>())?.cast::<T>();
        // SAFETY: freshly allocated for a T.
        unsafe { ptr.as_ptr().write(value) };

        Some(Self {
            ptr,
            _owns: PhantomData,
        })
    }
}

impl<T> InternalBox<[T]> {
    /// `[f(0), f(1), ..., f(len - 1)]` in internal DRAM. `None` if there
    /// is not enough. (If `f` panics, the allocation leaks.)
    pub fn from_fn(len: usize, mut f: impl FnMut(usize) -> T) -> Option<Self> {
        let ptr = alloc_internal(Layout::array::<T>(len).ok()?)?.cast::<T>();
        for i in 0..len {
            // SAFETY: element i of the allocation, written once.
            unsafe { ptr.as_ptr().add(i).write(f(i)) };
        }

        Some(Self {
            ptr: NonNull::slice_from_raw_parts(ptr, len),
            _owns: PhantomData,
        })
    }
}

impl<T: ?Sized> InternalBox<T> {
    /// Leak the box, for [`InternalBox::from_raw`] to take back.
    pub fn into_raw(b: Self) -> *mut T {
        let p = b.ptr.as_ptr();
        mem::forget(b);
        p
    }

    /// # Safety
    /// `p` came from [`InternalBox::into_raw`], and is taken back once.
    pub unsafe fn from_raw(p: *mut T) -> Self {
        Self {
            // SAFETY: into_raw's pointers are not null.
            ptr: unsafe { NonNull::new_unchecked(p) },
            _owns: PhantomData,
        }
    }
}

impl<T: ?Sized> Deref for InternalBox<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: ptr is to an initialised T we own.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for InternalBox<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above, and we own it uniquely.
        unsafe { self.ptr.as_mut() }
    }
}

impl<T: ?Sized> Drop for InternalBox<T> {
    fn drop(&mut self) {
        // SAFETY: an initialised T we own, dropped once; then its memory,
        // from heap_caps_aligned_calloc unless zero-sized, freed once.
        unsafe {
            let size = mem::size_of_val(self.ptr.as_ref());
            ptr::drop_in_place(self.ptr.as_ptr());

            if size != 0 {
                heap_caps_free(self.ptr.as_ptr().cast());
            }
        }
    }
}
