//! Packed pixel rows, for HALs that keep framebuffers at 1, 2, 4 or 8 bits
//! per pixel (pixel `x` of a byte in its bits from the least significant
//! end), and that scan them out through I2S in 8-bit LCD mode, which sends
//! the bytes of each 32-bit word in the order 2, 3, 0, 1.

/// Pixels per byte.
pub const fn per_byte(bpp: u8) -> usize {
    8 / bpp as usize
}

/// Bytes in a row of `width` pixels.
pub const fn stride(width: usize, bpp: u8) -> usize {
    width * bpp as usize / 8
}

/// Pixel value `x` of a row.
#[inline]
pub fn get(row: &[u8], bpp: u8, x: usize) -> u8 {
    let bit = x * usize::from(bpp);
    (row[bit >> 3] >> (bit & 7)) & (0xff >> (8 - bpp))
}

/// Set pixel `x` of a row to `value` (excess high bits ignored).
#[inline]
pub fn put(row: &mut [u8], bpp: u8, x: usize, value: u8) {
    let bit = x * usize::from(bpp);
    let mask = (0xff >> (8 - bpp)) << (bit & 7);
    let b = &mut row[bit >> 3];
    *b = (*b & !mask) | ((value << (bit & 7)) & mask);
}

/// A row of a framebuffer kept as packed pixels, to draw into directly
/// ([`crate::Hal::video_packed_row`]), as little-endian words: pixel `x`
/// is at bit `x * bpp` of the row.
///
/// In words, as the ESP32 is much slower writing bytes: its PSRAM cache
/// workaround has the compiler put two memory barriers after each.
pub struct Row<'a> {
    pub bpp: u8,
    pub words: &'a mut [u32],
}

/// A word of pixels all `value`.
#[inline]
pub(crate) fn replicate(bpp: u8, value: u8) -> u32 {
    let v = u32::from(value);
    match bpp {
        1 => 0xffff_ffff * (v & 1),
        2 => 0x5555_5555 * (v & 3),
        4 => 0x1111_1111 * (v & 15),
        _ => 0x0101_0101 * v,
    }
}

/// Change the words of a row holding pixels `x0..x1`: `f(word, mask)` for
/// the first and last, whose bits in `mask` are those pixels', and `whole`
/// for all those between.
#[inline(always)]
fn change(
    words: &mut [u32],
    bpp: u8,
    x0: usize,
    x1: usize,
    f: impl Fn(u32, u32) -> u32,
    whole: impl Fn(&mut [u32]),
) {
    if x0 >= x1 {
        return;
    }

    let (bit0, bit1) = (x0 * usize::from(bpp), x1 * usize::from(bpp) - 1);
    let (left, right) = (!0u32 << (bit0 & 31), !0u32 >> (31 - (bit1 & 31)));

    match &mut words[bit0 >> 5..=bit1 >> 5] {
        [] => {}
        [w] => *w = f(*w, left & right),
        [a, middle @ .., b] => {
            *a = f(*a, left);
            whole(middle);
            *b = f(*b, right);
        }
    }
}

/// Set pixels `x0..x1` of a row to `value`.
#[inline]
pub fn fill(words: &mut [u32], bpp: u8, x0: usize, x1: usize, value: u8) {
    let r = replicate(bpp, value);
    change(
        words,
        bpp,
        x0,
        x1,
        |w, mask| (w & !mask) | (r & mask),
        |words| {
            // Eight at a time: most of the work of clearing the screen.
            let (eights, rest) = words.as_chunks_mut::<8>();
            eights.iter_mut().for_each(|w| *w = [r; 8]);
            rest.iter_mut().for_each(|w| *w = r);
        },
    );
}

/// XOR pixels `x0..x1` of a row with `value`.
#[inline]
pub fn xor(words: &mut [u32], bpp: u8, x0: usize, x1: usize, value: u8) {
    let r = replicate(bpp, value);
    change(
        words,
        bpp,
        x0,
        x1,
        |w, mask| w ^ (r & mask),
        |words| words.iter_mut().for_each(|w| *w ^= r),
    );
}

/// In pixels `x0..x1` of a row, those of value `a` become `b`, and the other
/// way.
pub fn swap(words: &mut [u32], bpp: u8, x0: usize, x1: usize, a: u8, b: u8) {
    let (ra, rb) = (replicate(bpp, a), replicate(bpp, b));
    let (both, all) = (ra ^ rb, replicate(bpp, 0xff));

    // What to flip in a word: the pixels that are either value, by the bits
    // the two differ in.
    let flips = move |w: u32| {
        let other = not_zero(bpp, w ^ ra) & not_zero(bpp, w ^ rb);
        !(other * u32::from(0xffu8 >> (8 - bpp))) & all & both
    };

    change(
        words,
        bpp,
        x0,
        x1,
        |w, mask| w ^ flips(w) & mask,
        |words| {
            // Most words are the same as the one before: background.
            let (mut last, mut flip) = (ra, both);
            for w in words {
                if *w != last {
                    last = *w;
                    flip = flips(last);
                }
                *w = last ^ flip;
            }
        },
    );
}

/// Pixel value `x` of a row.
#[inline]
pub fn pixel(words: &[u32], bpp: u8, x: usize) -> u8 {
    let bit = x * usize::from(bpp);
    (words[bit >> 5] >> (bit & 31)) as u8 & (0xff >> (8 - bpp))
}

/// The words of a row that hold pixels `x..x + w`.
#[inline]
pub fn words(bpp: u8, x: usize, w: usize) -> core::ops::Range<usize> {
    let bpp = usize::from(bpp);
    (x * bpp) >> 5..((x + w) * bpp).div_ceil(32)
}

/// Read pixels from `x` of a row into `out`, one a byte.
#[inline]
pub fn read(words: &[u32], bpp: u8, x: usize, out: &mut [u8]) {
    let per_word = 32 / usize::from(bpp);
    let max = 0xffu32 >> (8 - bpp);
    let (mut at, mut skip) = (x / per_word, x % per_word);

    let mut rest = out;
    while !rest.is_empty() {
        let n = (per_word - skip).min(rest.len());
        let (now, later) = rest.split_at_mut(n);

        let mut w = words[at] >> (skip * usize::from(bpp));
        for p in now {
            *p = (w & max) as u8;
            w = w.wrapping_shr(u32::from(bpp));
        }

        (at, skip, rest) = (at + 1, 0, later);
    }
}

/// Write `pixels`, one a byte (excess high bits ignored), to a row from
/// `x`.
#[inline]
pub fn write(words: &mut [u32], bpp: u8, x: usize, pixels: &[u8]) {
    draw(words, bpp, x, pixels, |&p| Some(p));
}

/// Write the pixel values `value` gives for each of `source` to a row from
/// `x`, leaving the row's own pixel where one is `None`.
#[inline(always)]
pub fn draw<T>(
    words: &mut [u32],
    bpp: u8,
    x: usize,
    source: &[T],
    value: impl Fn(&T) -> Option<u8>,
) {
    match bpp {
        1 => draw_n::<T, 1>(words, x, source, value),
        2 => draw_n::<T, 2>(words, x, source, value),
        4 => draw_n::<T, 4>(words, x, source, value),
        _ => draw_n::<T, 8>(words, x, source, value),
    }
}

/// [`draw`] at `BPP` bits a pixel.
#[inline(always)]
fn draw_n<T, const BPP: usize>(
    words: &mut [u32],
    x: usize,
    source: &[T],
    value: impl Fn(&T) -> Option<u8>,
) {
    let per_word = 32 / BPP;
    let mut skip = x & (per_word - 1);
    let mut rest = source;

    for w in &mut words[(x * BPP) >> 5..] {
        let n = (per_word - skip).min(rest.len());
        let (now, later) = rest.split_at(n);

        // Pixels come in at the top of the word, moving down those before.
        let (mut v, mut mask) = (0u32, 0u32);
        for p in now {
            (v, mask) = (v >> BPP, mask >> BPP);
            if let Some(p) = value(p) {
                v |= u32::from(p) << (32 - BPP);
                mask |= !0 << (32 - BPP);
            }
        }

        let down = 32 - (skip + n) * BPP;
        if n > 0 {
            merge(w, v >> down, mask >> down);
        }

        (skip, rest) = (0, later);
        if rest.is_empty() {
            break;
        }
    }
}

/// Set the bits of `w` in `mask` to those of `value`, which has no others.
#[inline(always)]
pub(crate) fn merge(w: &mut u32, value: u32, mask: u32) {
    if mask == !0 {
        *w = value;
    } else if mask != 0 {
        *w = *w & !mask | value;
    }
}

/// A bit, its lowest, for each pixel of `w` that is not 0.
#[inline]
fn not_zero(bpp: u8, w: u32) -> u32 {
    match bpp {
        1 => w,
        2 => (w | w >> 1) & 0x5555_5555,
        4 => {
            let w = w | w >> 2;
            (w | w >> 1) & 0x1111_1111
        }
        _ => {
            let w = w | w >> 4;
            let w = w | w >> 2;
            (w | w >> 1) & 0x0101_0101
        }
    }
}

/// The first pixel from `x` to `end` of a row that is not `value` (or, if
/// `same` is not set, that is), or `end + 1`.
pub fn scan_right(words: &[u32], bpp: u8, x: usize, end: usize, value: u8, same: bool) -> usize {
    if x > end {
        return x;
    }

    let bits = usize::from(bpp);
    let (pattern, flip) = (
        replicate(bpp, value),
        if same { 0 } else { replicate(bpp, 1) },
    );

    let first = (x * bits) >> 5;
    let mut mask = !0u32 << ((x * bits) & 31);

    for (i, w) in words[first..=(end * bits) >> 5].iter().enumerate() {
        let stop = (not_zero(bpp, w ^ pattern) ^ flip) & mask;
        if stop != 0 {
            let bit = (first + i) * 32 + stop.trailing_zeros() as usize;
            return (bit / bits).min(end + 1);
        }

        mask = !0;
    }

    end + 1
}

/// The leftmost pixel of the run of pixels that are `value` (or, if `same`
/// is not set, are not) going left from the one before `x`, no further than
/// `end`; `x` if there are none.
pub fn scan_left(words: &[u32], bpp: u8, x: usize, end: usize, value: u8, same: bool) -> usize {
    if x <= end {
        return x;
    }

    let bits = usize::from(bpp);
    let (pattern, flip) = (
        replicate(bpp, value),
        if same { 0 } else { replicate(bpp, 1) },
    );

    let (first, last) = ((end * bits) >> 5, x * bits - 1);
    let mut mask = !0u32 >> (31 - (last & 31));

    for (i, w) in words[first..=last >> 5].iter().enumerate().rev() {
        let stop = (not_zero(bpp, w ^ pattern) ^ flip) & mask;
        if stop != 0 {
            let bit = (first + i) * 32 + 31 - stop.leading_zeros() as usize;
            return (bit / bits + 1).max(end);
        }

        mask = !0;
    }

    end
}

/// An image made up as packed pixels, to draw quickly again and again.
#[derive(Clone, Debug)]
pub struct Image {
    /// Words across.
    stride: usize,
    /// Row by row: pixels from bit 0, and a mask of the bits of those that
    /// are not transparent.
    data: Vec<[u32; 2]>,
}

impl Image {
    /// How many bytes one of `width` x `height` pixels takes.
    pub fn size(bpp: u8, width: usize, height: usize) -> usize {
        words(bpp, 0, width).len() * height * 8
    }

    /// One of rows of `width` pixels, `None` where they are transparent.
    pub fn new(bpp: u8, width: usize, pixels: impl Iterator<Item = Option<u8>>) -> Self {
        let stride = words(bpp, 0, width).len();
        let mut data: Vec<[u32; 2]> = Vec::new();

        for (i, p) in pixels.enumerate() {
            let bit = i % width * usize::from(bpp);
            if bit == 0 {
                data.resize(data.len() + stride, [0; 2]);
            }

            if let Some(p) = p {
                let at = data.len() - stride + (bit >> 5);
                let max = 0xffu32 >> (8 - bpp);
                data[at][0] |= (u32::from(p) & max) << (bit & 31);
                data[at][1] |= max << (bit & 31);
            }
        }

        Self { stride, data }
    }

    /// Its rows, for [`draw_image_row`].
    pub fn rows(&self) -> impl Iterator<Item = &[[u32; 2]]> {
        self.data.chunks_exact(self.stride.max(1))
    }
}

/// Draw a row of an [`Image`] at `x`, all of it on the row.
#[inline]
pub fn draw_image_row(row: Row<'_>, x: usize, image: &[[u32; 2]]) {
    let bit = x * usize::from(row.bpp);
    let words = &mut row.words[bit >> 5..];
    let up = (bit & 31) as u32;

    // Each word takes the top of one of the image's and the bottom of the
    // next (none of the first, if `up` is 0).
    let both = |last: u32, now: u32| now << up | last >> 1 >> (31 - up);
    let (mut last, mut last_mask) = (0, 0);

    let n = words.len().min(image.len());
    let (twos, rest) = words[..n].as_chunks_mut::<2>();
    let (image_twos, image_rest) = image[..n].as_chunks::<2>();

    for (to, &[[a, a_mask], [b, b_mask]]) in twos.iter_mut().zip(image_twos) {
        let a_new = to[0] & !both(last_mask, a_mask) | both(last, a);
        let b_new = to[1] & !both(a_mask, b_mask) | both(a, b);
        read_before_writing();
        to[0] = a_new;
        to[1] = b_new;
        (last, last_mask) = (b, b_mask);
    }

    for (w, &[a, a_mask]) in rest.iter_mut().zip(image_rest) {
        merge(w, both(last, a), both(last_mask, a_mask));
        (last, last_mask) = (a, a_mask);
    }

    if up != 0
        && let Some(w) = words.get_mut(image.len())
    {
        merge(w, both(last, 0), both(last_mask, 0));
    }
}

/// What painting does to a word of pixels: `w` becomes `w & !clear ^ flip`,
/// in the bits that are painted. Every plotting mode is one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Brush {
    pub clear: u32,
    pub flip: u32,
}

impl Brush {
    /// `w` painted, only the bits in `mask`.
    #[inline(always)]
    fn apply(self, w: u32, mask: u32) -> u32 {
        w & !(self.clear & mask) ^ (self.flip & mask)
    }
}

/// The rows of a framebuffer, for painting shapes on it: found once for a
/// shape, then its rows cost little each ([`crate::Hal::video_rows`]).
pub trait Rows {
    /// The words of row `y`: none if it is off screen.
    fn row(&mut self, y: usize) -> &mut [u32];
}

/// For HALs without packed rows.
pub struct NoRows;

impl Rows for NoRows {
    fn row(&mut self, _y: usize) -> &mut [u32] {
        &mut []
    }
}

/// Some neighbouring pixels of a row, as the words they are in: worked out
/// once for all the rows of a rectangle.
#[derive(Clone, Copy, Debug)]
pub struct Columns {
    first: usize,
    /// How many words, less one.
    more: usize,
    /// The bits that are theirs in the first word, and in the last.
    left: u32,
    right: u32,
}

impl Columns {
    /// Pixels `x0..=x1` (`x0 <= x1`), at `1 << shift` bits a pixel.
    #[inline(always)]
    pub fn new(shift: u32, x0: usize, x1: usize) -> Self {
        let (bit0, bit1) = (x0 << shift, ((x1 + 1) << shift) - 1);
        let first = bit0 >> 5;

        Columns {
            first,
            more: (bit1 >> 5) - first,
            left: !0 << (bit0 & 31),
            right: !0 >> (31 - (bit1 & 31)),
        }
    }

    /// Paint them in a row.
    #[inline(always)]
    pub fn paint(&self, words: &mut [u32], brush: Brush) {
        if brush.clear == !0 {
            self.fill(words, brush.flip);
        } else {
            self.change(words, brush);
        }
    }

    /// Set them in a row to those of `value`.
    #[inline(always)]
    pub fn fill(&self, words: &mut [u32], value: u32) {
        let brush = Brush {
            clear: !0,
            flip: value,
        };

        if let Some(middle) = self.paint_ends(words, brush) {
            let (eights, rest) = middle.as_chunks_mut::<8>();
            eights.iter_mut().for_each(|w| *w = [value; 8]);
            rest.iter_mut().for_each(|w| *w = value);
        }
    }

    /// Paint them in a row with a brush that keeps some of what is there.
    #[inline(always)]
    pub fn change(&self, words: &mut [u32], brush: Brush) {
        let (keep, flip) = (!brush.clear, brush.flip);

        if let Some(middle) = self.paint_ends(words, brush) {
            let (fours, rest) = middle.as_chunks_mut::<4>();
            for w in fours {
                let [a, b, c, d] = *w;
                let (a, b) = (a & keep ^ flip, b & keep ^ flip);
                let (c, d) = (c & keep ^ flip, d & keep ^ flip);
                read_before_writing();
                *w = [a, b, c, d];
            }
            rest.iter_mut().for_each(|w| *w = *w & keep ^ flip);
        }
    }

    /// Paint the first word and the last, and return those between.
    #[inline(always)]
    fn paint_ends<'a>(&self, words: &'a mut [u32], brush: Brush) -> Option<&'a mut [u32]> {
        let words = words.get_mut(self.first..)?;
        if self.more == 0 {
            let w = words.first_mut()?;
            *w = brush.apply(*w, self.left & self.right);
            return None;
        }

        let [a, middle @ .., b] = words.get_mut(..=self.more)? else {
            return None;
        };

        let new_a = brush.apply(*a, self.left);
        let new_b = brush.apply(*b, self.right);
        read_before_writing();
        *a = new_a;
        *b = new_b;
        Some(middle)
    }
}

/// Keep the compiler from moving reads of memory after this, or writes
/// before: going back and forth between them is slow on the ESP32, where it
/// has to put a `MEMW` between a write and a read (for the PSRAM cache).
///
/// What has been read should be in separate variables: an array, being
/// memory, is written to the stack and read back.
#[inline(always)]
fn read_before_writing() {
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// Copy `from` to `to`, as far as they go: for a few words, for which
/// `copy_from_slice` takes longer to get going.
#[inline(always)]
pub fn copy_words(to: &mut [u32], from: &[u32]) {
    let n = to.len().min(from.len());
    let (fours, rest) = to[..n].as_chunks_mut::<4>();
    let (from_fours, from_rest) = from[..n].as_chunks::<4>();

    for (to, from) in fours.iter_mut().zip(from_fours) {
        let [a, b, c, d] = *from;
        read_before_writing();
        *to = [a, b, c, d];
    }

    for (to, from) in rest.iter_mut().zip(from_rest) {
        *to = *from;
    }
}

/// Paint pixels `x0..=x1` (`x0 <= x1`) of a row with `brush`, at `1 <<
/// shift` bits a pixel.
#[inline(always)]
pub fn paint(words: &mut [u32], shift: u32, x0: usize, x1: usize, brush: Brush) {
    Columns::new(shift, x0, x1).paint(words, brush);
}

/// Paint pixel `x` of a row with `brush`, at `1 << shift` bits a pixel.
#[inline(always)]
pub fn paint_pixel(words: &mut [u32], shift: u32, x: usize, brush: Brush) {
    let bit = x << shift;
    if let Some(w) = words.get_mut(bit >> 5) {
        *w = brush.apply(*w, ((1 << (1 << shift)) - 1) << (bit & 31));
    }
}

/// Paint up to 32 bits of a row from bit `bit`: each `w & !clear ^ flip`.
#[inline(always)]
fn paint_bits(words: &mut [u32], bit: usize, clear: u32, flip: u32) {
    let (first, shift) = (bit >> 5, bit as u32 & 31);

    let mut change = |i: usize, clear: u32, flip: u32| {
        if let Some(w) = words.get_mut(i) {
            *w = if clear == !0 {
                flip
            } else {
                *w & !clear ^ flip
            };
        }
    };

    change(first, clear << shift, flip << shift);

    // What does not fit goes to the next word.
    let (clear, flip) = (clear >> 1 >> (31 - shift), flip >> 1 >> (31 - shift));
    if clear | flip != 0 {
        change(first + 1, clear, flip);
    }
}

/// For each 4 bits of a glyph's row (the leftmost pixel in the highest), all
/// the bits of the pixels set, at `bpp` bits a pixel.
const fn glyph_masks(bpp: usize) -> [u32; 16] {
    let mut table = [0; 16];
    let mut i = 0;

    while i < 16 {
        let mut x = 0;
        while x < 4 {
            if i & (8 >> x) != 0 {
                table[i] |= ((1 << bpp) - 1) << (x * bpp);
            }
            x += 1;
        }
        i += 1;
    }

    table
}

static GLYPH_MASKS: [[u32; 16]; 4] = [
    glyph_masks(1),
    glyph_masks(2),
    glyph_masks(4),
    glyph_masks(8),
];

/// How to paint a glyph 8 pixels wide: its cell with `cell` (or not at all,
/// if that does nothing), and at the same time its set pixels with `set`.
#[derive(Clone, Copy, Debug)]
pub struct GlyphPaint {
    pub cell: Brush,
    pub set: Brush,
}

/// Paint the 8 pixels of a glyph's row `bits` (the leftmost in the highest)
/// from pixel `x`.
#[inline(always)]
pub fn paint_glyph_row(words: &mut [u32], shift: u32, x: usize, bits: u8, paint: GlyphPaint) {
    paint_cell_row(words, shift, x, 0xff, bits, paint);
}

/// The same for a cell that is only the pixels set in `cell`.
#[inline(always)]
pub fn paint_cell_row(
    words: &mut [u32],
    shift: u32,
    x: usize,
    cell: u8,
    bits: u8,
    paint: GlyphPaint,
) {
    let masks = &GLYPH_MASKS[shift as usize & 3];
    let halves = |bits: u8| (masks[usize::from(bits >> 4)], masks[usize::from(bits & 15)]);
    let ((left, right), (all_left, all_right)) = (halves(bits), halves(cell));
    let bit = x << shift;

    let mut half = |bit: usize, mask: u32, all: u32| {
        let clear = all & paint.cell.clear | mask & paint.set.clear;
        let flip = all & paint.cell.flip ^ mask & paint.set.flip;
        if clear | flip != 0 {
            paint_bits(words, bit, clear, flip);
        }
    };

    if shift == 3 {
        half(bit, left, all_left);
        half(bit + 32, right, all_right);
    } else {
        let bits = 4 << shift;
        half(bit, left | right << bits, all_left | all_right << bits);
    }
}

/// Paint a glyph 8 pixels wide, `glyph`, at `(x, y)`, all of it on the
/// screen: as [`paint_glyph_row`] for each row, but a column of words at a
/// time, with little to work out for each.
#[inline(never)]
pub fn paint_glyph(
    rows: &mut impl Rows,
    shift: u32,
    (x, y): (usize, usize),
    glyph: &[u8; 8],
    paint: GlyphPaint,
) {
    let masks = &GLYPH_MASKS[shift as usize & 3];
    let half = 4 << shift;

    // At 8 bits a pixel, the left 4 pixels and the right 4 take a word each.
    for right in [false, true] {
        if right && shift < 3 {
            break;
        }

        let all = if shift == 3 {
            !0
        } else {
            !0 >> (32 - 2 * half)
        };
        let mask = |bits: u8| {
            let (left, low) = (masks[usize::from(bits >> 4)], masks[usize::from(bits & 15)]);
            match (shift, right) {
                (3, false) => left,
                (3, true) => low,
                _ => left | low << half,
            }
        };

        let bit = (x << shift) + if right { 32 } else { 0 };
        let (word, up) = (bit >> 5, bit as u32 & 31);

        paint_column(rows, word, y, glyph, paint, all << up, |bits| {
            mask(bits) << up
        });

        // What does not fit is in the next word.
        let down = 31 - up;
        if all >> 1 >> down != 0 {
            paint_column(rows, word + 1, y, glyph, paint, all >> 1 >> down, |bits| {
                mask(bits) >> 1 >> down
            });
        }
    }
}

/// The colours of [`paint_text`], as words of pixels: of glyphs' set pixels,
/// of the others, and of those just right of a set one, in bold.
#[derive(Clone, Copy, Debug)]
pub struct TextColours {
    pub pen: u32,
    pub brush: u32,
    pub bold: Option<u32>,
}

/// Paint the cells of a line of text from `(x, y)`, all of it on the screen:
/// `width` (4 to 8) by `height` pixels each. `glyph` gives each character's
/// pixels in each of the rows, the leftmost in the highest bit and none past
/// `width`.
///
/// A row at a time and in whole words, for which the screen need not be read.
pub fn paint_text(
    rows: &mut impl Rows,
    shift: u32,
    at: (usize, usize),
    size: (usize, usize),
    text: &[u8],
    glyph: impl Fn(u8, usize) -> u8,
    colours: TextColours,
) {
    let TextColours { pen, brush, bold } = colours;
    let flip = pen ^ brush;
    let plain = |bits: u32| brush ^ bits & flip;

    match bold {
        None => paint_text_rows::<false>(rows, shift, at, size, text, glyph, |w, _| plain(w)),
        Some(bold) => {
            let flip = bold ^ brush;
            let value = |w, right| plain(w) ^ right & flip;
            paint_text_rows::<true>(rows, shift, at, size, text, glyph, value);
        }
    }
}

/// [`paint_text`], with the pixels that `value` gives for a word: from the
/// bits that are set pixels, and those just right of one if `BOLD`.
#[inline(never)]
fn paint_text_rows<const BOLD: bool>(
    rows: &mut impl Rows,
    shift: u32,
    (x, y): (usize, usize),
    (width, height): (usize, usize),
    text: &[u8],
    glyph: impl Fn(u8, usize) -> u8,
    value: impl Fn(u32, u32) -> u32,
) {
    let masks = &GLYPH_MASKS[shift as usize & 3];
    let half = 4 << shift;
    let bits = (width as u32) << shift;
    let all = !0u8 << (8 - width);
    let start = x << shift;

    for r in 0..height {
        let mut words = rows.row(y + r).iter_mut().skip(start >> 5);

        // The word being made up: its bits that are set pixels and right of
        // one, how many are made up, and those to keep of what is on the
        // screen.
        let (mut set, mut right) = (0, 0);
        let mut filled = start as u32 & 31;
        let mut keep = (1 << filled) - 1;

        let mut add = |mask: u32, bold: u32, n: u32| {
            set |= mask << filled;
            if BOLD {
                right |= bold << filled;
            }

            filled += n;
            if filled < 32 {
                return;
            }

            if let Some(w) = words.next() {
                let value = value(set, right);
                *w = if keep == 0 {
                    value
                } else {
                    *w & keep | value & !keep
                };
            }

            keep = 0;
            filled -= 32;
            let rest = |mask: u32| if filled == 0 { 0 } else { mask >> (n - filled) };
            set = rest(mask);
            if BOLD {
                right = rest(bold);
            }
        };

        for &c in text {
            let row = glyph(c, r);
            let halves = |row: u8| (masks[usize::from(row >> 4)], masks[usize::from(row & 15)]);
            let (left, low) = halves(row);
            let (bold_left, bold_low) = if BOLD {
                halves(row >> 1 & !row & all)
            } else {
                (0, 0)
            };

            if shift == 3 {
                add(left, bold_left, 32);
                add(low, bold_low, bits - 32);
            } else {
                add(left | low << half, bold_left | bold_low << half, bits);
            }
        }

        if filled != 0
            && let Some(w) = words.next()
        {
            let keep = keep | !0 << filled;
            *w = *w & keep | value(set, right) & !keep;
        }
    }
}

/// Paint what is in word `word` of each row of a glyph: its cell is the bits
/// in `all`, and its set pixels those of `mask`.
#[inline(always)]
fn paint_column(
    rows: &mut impl Rows,
    word: usize,
    y: usize,
    glyph: &[u8; 8],
    paint: GlyphPaint,
    all: u32,
    mask: impl Fn(u8) -> u32,
) {
    let GlyphPaint { cell, set } = paint;
    let (keep, cell_flip) = (!(cell.clear & all), cell.flip & all);

    for (y, &bits) in (y..).zip(glyph) {
        let mask = mask(bits);
        if let Some(w) = rows.row(y).get_mut(word) {
            let flip = cell_flip ^ mask & set.flip;
            *w = if keep == 0 {
                flip
            } else {
                *w & keep & !(mask & set.clear) ^ flip
            };
        }
    }
}

/// Paint row `y` of a tile made by [`pack_tile`], flipped (bit 0 in X, bit 1
/// in Y), from pixel `x` of a row.
pub fn draw_tile_row(row: Row<'_>, x: usize, tile: &TileRows, y: usize, flip: u8) {
    let [mut a, mut b] = tile[if flip & 2 != 0 { 7 - y } else { y } & 7];
    let bit = x * usize::from(row.bpp);

    if row.bpp == 8 {
        if flip & 1 != 0 {
            (a, b) = (b.swap_bytes(), a.swap_bytes());
        }

        for (bit, v) in [(bit, a), (bit + 32, b)] {
            let opaque = v & 0x8080_8080;
            let clear = (opaque << 1).wrapping_sub(opaque >> 7);
            paint_bits(row.words, bit, clear, v & 0x7f7f_7f7f);
        }
        return;
    }

    if flip & 1 != 0 {
        let reverse = match row.bpp {
            1 => reverse::<1>,
            2 => reverse::<2>,
            _ => reverse::<4>,
        };
        (a, b) = (reverse(a), reverse(b));
    }
    paint_bits(row.words, bit, b, a);
}

/// The rows of an 8x8 tile as [`draw_tiles`] draws them, made by
/// [`pack_tile`]. At 8 bits a pixel, a row is its pixel values, with the top
/// bit set in those that are not transparent (0). At fewer, its 8 pixels are
/// at the bottom of a word, and the second word is their mask.
pub type TileRows = [[u32; 2]; 8];

/// Make up a tile at `bpp` bits a pixel. `pixel(x, y)` is a pixel's value, or
/// `None` where it is transparent.
pub fn pack_tile(bpp: u8, pixel: impl Fn(usize, usize) -> Option<u8>) -> TileRows {
    let bits = usize::from(bpp);

    core::array::from_fn(|y| {
        let mut row = [0; 2];

        for x in 0..8 {
            let Some(value) = pixel(x, y) else { continue };

            if bpp == 8 {
                row[x / 4] |= u32::from(value | 0x80) << (x % 4 * 8);
            } else {
                row[0] |= u32::from(value) << (x * bits);
                row[1] |= ((1 << bits) - 1) << (x * bits);
            }
        }

        row
    })
}

/// Draw pixels `x0..x1` of a row from row `y` of `tiles`, side by side, each
/// with whether it is flipped (bit 0 in X, bit 1 in Y). Pixel 0 of the row is
/// pixel `skip` (0-7) of the first tile.
pub fn draw_tiles(
    row: Row<'_>,
    (x0, x1): (usize, usize),
    tiles: &[(&TileRows, u8)],
    y: usize,
    skip: usize,
) {
    if x0 >= x1 {
        return;
    }

    let bpp = usize::from(row.bpp);
    let draw = match bpp {
        1 => draw_tile_words::<1>,
        2 => draw_tile_words::<2>,
        4 => draw_tile_words::<4>,
        _ => draw_tile_words_8,
    };

    // Start where a tile (but for `skip`) and a word both do.
    let start = x0 & !((32 / bpp).max(8) - 1);
    let words = &mut row.words[start * bpp / 32..(x1 * bpp).div_ceil(32)];
    let tiles = &tiles[start / 8..];

    if start == x0 && (x1 * bpp).is_multiple_of(32) {
        draw(words, tiles, y, skip);
        return;
    }

    // Some of the words' pixels are not to be drawn.
    let mut drawn = words.to_vec();
    draw(&mut drawn, tiles, y, skip);

    let (first, last) = ((x0 - start) * bpp, (x1 - start) * bpp);
    for (i, (w, &drawn)) in words.iter_mut().zip(&drawn).enumerate() {
        let mut mask = !0;
        if i * 32 < first {
            mask = u32::MAX.checked_shl((first - i * 32) as u32).unwrap_or(0);
        }
        if last < (i + 1) * 32 {
            mask &= !0 >> ((i + 1) * 32 - last);
        }
        merge(w, drawn & mask, mask);
    }
}

/// The 32 bits of `high:low` from bit `shift` (0-31) up.
#[inline(always)]
fn funnel(low: u32, high: u32, shift: usize) -> u32 {
    low >> shift | high << 1 << (31 - shift)
}

/// [`draw_tiles`] for whole words, at `BPP` (1, 2 or 4) bits a pixel. Not
/// inlined, so that its loop has the registers to itself.
#[inline(never)]
fn draw_tile_words<const BPP: usize>(
    words: &mut [u32],
    tiles: &[(&TileRows, u8)],
    y: usize,
    skip: usize,
) {
    let shift = skip * BPP;
    let mut tiles = tiles.iter();

    // The next word's worth of tiles, and their mask.
    let mut next = || {
        let (mut value, mut mask) = (0, 0);

        for i in 0..4 / BPP {
            let Some(&(tile, flip)) = tiles.next() else {
                break;
            };

            let [mut v, mut m] = tile[if flip & 2 != 0 { 7 - y } else { y } & 7];
            if m == 0 {
                continue;
            }

            if flip & 1 != 0 {
                v = reverse::<BPP>(v);
                m = reverse::<BPP>(m);
            }

            value |= v << (i * 8 * BPP);
            mask |= m << (i * 8 * BPP);
        }

        (value, mask)
    };

    let mut last = next();
    for w in words {
        let (value, mask) = next();
        merge(w, funnel(last.0, value, shift), funnel(last.1, mask, shift));
        last = (value, mask);
    }
}

/// `row`, 8 pixels of `BPP` (1, 2 or 4) bits, the other way round.
#[inline(always)]
fn reverse<const BPP: usize>(row: u32) -> u32 {
    let mut r = match BPP {
        4 => row.swap_bytes(),
        2 => row >> 8 | (row & 0xff) << 8,
        _ => row,
    };

    r = r >> 4 & 0x0f0f_0f0f | (r & 0x0f0f_0f0f) << 4;
    if BPP <= 2 {
        r = r >> 2 & 0x3333 | (r & 0x3333) << 2;
    }
    if BPP == 1 {
        r = r >> 1 & 0x55 | (r & 0x55) << 1;
    }
    r
}

/// [`draw_tile_words`] at 8 bits a pixel, a tile being two words wide.
#[inline(never)]
fn draw_tile_words_8(words: &mut [u32], tiles: &[(&TileRows, u8)], y: usize, skip: usize) {
    let shift = skip % 4 * 8;

    let row = |&(tile, flip): &(&TileRows, u8)| {
        let [a, b] = tile[if flip & 2 != 0 { 7 - y } else { y } & 7];
        if flip & 1 != 0 {
            [b.swap_bytes(), a.swap_bytes()]
        } else {
            [a, b]
        }
    };
    let draw = |w: &mut u32, four: u32| {
        let opaque = four & 0x8080_8080;

        if opaque == 0x8080_8080 {
            *w = four ^ opaque;
        } else if opaque != 0 {
            // Spread over each byte.
            let mask = (opaque << 1).wrapping_sub(opaque >> 7);
            *w = *w & !mask | four ^ opaque;
        }
    };

    let Some((first, tiles)) = tiles.split_first() else {
        return;
    };
    let [first, mut last] = row(first);

    let words = if skip < 4 {
        let Some((w, words)) = words.split_first_mut() else {
            return;
        };
        draw(w, funnel(first, last, shift));
        words
    } else {
        words
    };

    for (pair, tile) in words.chunks_mut(2).zip(tiles) {
        let [a, b] = row(tile);
        draw(&mut pair[0], funnel(last, a, shift));
        if let Some(w) = pair.get_mut(1) {
            draw(w, funnel(a, b, shift));
        }
        last = b;
    }
}

/// Copy `w` pixels from `src` at `sx` to `dst` at `dx`.
pub fn copy(src: &[u32], sx: usize, dst: &mut [u32], dx: usize, w: usize, bpp: u8) {
    if w == 0 {
        return;
    }

    let shift = bpp.trailing_zeros();
    let to = Columns::new(shift, dx, dx + w - 1);

    // A row is a stream of bits: each word of `dst` is two words of `src`
    // shifted together, from `skip` words further on.
    let from = (sx as isize - dx as isize) << shift;
    let (skip, down) = (from >> 5, from as u32 & 31);
    let word = |i: usize| {
        let i = i.checked_add_signed(skip);
        i.and_then(|i| src.get(i)).copied().unwrap_or(0)
    };
    let both = |a: u32, b: u32| a >> down | b << 1 << (31 - down);
    let made = |i: usize| both(word(i), word(i + 1));

    let (first, last) = (to.first, to.first + to.more);
    if first == last {
        merge(
            &mut dst[first],
            made(first) & to.left & to.right,
            to.left & to.right,
        );
        return;
    }

    merge(&mut dst[first], made(first) & to.left, to.left);
    merge(&mut dst[last], made(last) & to.right, to.right);

    let middle = &mut dst[first + 1..last];
    if middle.is_empty() {
        return;
    }

    let from = &src[(first + 1).wrapping_add_signed(skip)..];
    if down == 0 {
        middle.copy_from_slice(&from[..middle.len()]);
        return;
    }

    let mut before = from[0];
    let (fours, rest) = middle.as_chunks_mut::<4>();
    let (from, from_rest) = from[1..].split_at(4 * fours.len());

    for (to, from) in fours.iter_mut().zip(from.as_chunks::<4>().0) {
        let [a, b, c, d] = *from;
        let (w, x) = (both(before, a), both(a, b));
        let (y, z) = (both(b, c), both(c, d));
        read_before_writing();
        *to = [w, x, y, z];
        before = d;
    }

    for (to, &a) in rest.iter_mut().zip(from_rest) {
        *to = both(before, a);
        before = a;
    }
}

/// Lookup table for [`render`]: from packed pixels to I2S words of signal
/// bytes, given the signal byte of each pixel value (`signals[v]`, wrapped
/// to its length).
pub fn signal_table(bpp: u8, signals: &[u8]) -> [u32; 512] {
    let s = |v: usize| u32::from(signals[v % signals.len()]);

    // A word of four pixels' signals, in I2S order.
    let word = |p: [u32; 4]| p[2] | p[3] << 8 | p[0] << 16 | p[1] << 24;

    let mut t = [0u32; 512];
    match bpp {
        8 => (0..64).for_each(|v| t[v] = s(v)),
        // Two pixels' signals, for half a word.
        4 => (0..256).for_each(|b| t[b] = s(b & 15) | s(b >> 4) << 8),
        2 => (0..256).for_each(|b| t[b] = word([0, 1, 2, 3].map(|k| s(b >> (2 * k) & 3)))),
        _ => (0..256).for_each(|b| {
            t[2 * b] = word([0, 1, 2, 3].map(|k| s(b >> k & 1)));
            t[2 * b + 1] = word([4, 5, 6, 7].map(|k| s(b >> k & 1)));
        }),
    }

    t
}

/// Render a packed row into I2S words of signals (`dst`: one word per four
/// pixels) through a [`signal_table`]. Always inlined, so that it is
/// compiled into its caller (on the ESP32, the video interrupt handler in
/// IRAM).
#[inline(always)]
pub fn render(bpp: u8, table: &[u32; 512], src: &[u8], dst: &mut [u32]) {
    match bpp {
        8 => {
            for (d, p) in dst.iter_mut().zip(src.chunks_exact(4)) {
                let t = |i: usize| table[usize::from(p[i] & 0x3f)];
                *d = t(2) | t(3) << 8 | t(0) << 16 | t(1) << 24;
            }
        }
        4 => {
            for (d, p) in dst.iter_mut().zip(src.chunks_exact(2)) {
                *d = table[usize::from(p[1])] | table[usize::from(p[0])] << 16;
            }
        }
        2 => {
            for (d, &b) in dst.iter_mut().zip(src) {
                *d = table[usize::from(b)];
            }
        }
        _ => {
            for (d, &b) in dst.chunks_exact_mut(2).zip(src) {
                d[0] = table[2 * usize::from(b)];
                d[1] = table[2 * usize::from(b) + 1];
            }
        }
    }
}

/// Move rows `src..src + h` of a table of row pointers to `dst..dst + h`,
/// for HALs that scan out through such a table: the entries from the lower
/// band's start to the higher band's end are rotated, so the other rows in
/// that span get the rows the move covered. Entries are read with `get` and
/// written one at a time with `set`, never as a block, so a reader on
/// another core only ever sees whole entries (at worst some rows twice,
/// for a moment).
pub fn move_rows<R, T: Copy>(
    rows: &[R],
    get: impl Fn(&R) -> T,
    set: impl Fn(&R, T),
    src: usize,
    h: usize,
    dst: usize,
) {
    let d = src.abs_diff(dst);
    let span = &rows[src.min(dst)..src.max(dst) + h];
    let Some(first) = span.first().filter(|_| d != 0 && h != 0) else {
        return;
    };

    // Nearly always a text line or less.
    let (mut few, mut many) = ([get(first); 16], Vec::new());
    let covered = if d <= few.len() {
        &mut few[..d]
    } else {
        many.resize(d, get(first));
        &mut many
    };

    let mut keep = |rows: &[R]| {
        for (to, row) in covered.iter_mut().zip(rows) {
            *to = get(row);
        }
    };

    if dst > src {
        keep(&span[h..]);
        for (to, from) in span[d..].iter().zip(&span[..h]).rev() {
            set(to, get(from));
        }
        for (to, &row) in span.iter().zip(&*covered) {
            set(to, row);
        }
    } else {
        keep(span);
        for (to, from) in span.iter().zip(&span[d..]) {
            set(to, get(from));
        }
        for (to, &row) in span[h..].iter().zip(&*covered) {
            set(to, row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signal bytes in the order sent, from rendered words.
    fn sent(words: &[u32]) -> Vec<u8> {
        words
            .iter()
            .flat_map(|w| {
                let b = w.to_le_bytes();
                [b[2], b[3], b[0], b[1]]
            })
            .collect()
    }

    /// A row of words from its bytes, and back.
    fn to_words(row: &[u8]) -> Vec<u32> {
        let word = |b: &[u8]| (0..4).fold(0, |w, i| w | u32::from(b[i]) << (8 * i));
        row.chunks_exact(4).map(word).collect()
    }

    fn to_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// A row of 96 pixels, of every value.
    fn some_row(bpp: u8) -> Vec<u8> {
        (0..stride(96, bpp)).map(|i| (i * 89 + 37) as u8).collect()
    }

    const DEPTHS: [u8; 4] = [1, 2, 4, 8];

    /// Whether, and with what, pixel `i` of a test image is drawn: runs,
    /// and single pixels, are transparent. Some values are too big for the
    /// depth.
    fn source(i: usize) -> Option<u8> {
        (i % 5 != 2 && !(9..20).contains(&i)).then_some((i * 73 + 5) as u8)
    }

    /// `row` with `pixels` put at `x` one by one.
    fn drawn(row: &[u8], bpp: u8, x: usize, pixels: impl Iterator<Item = Option<u8>>) -> Vec<u8> {
        let mut row = row.to_vec();
        for (i, p) in pixels.enumerate() {
            if let Some(p) = p {
                put(&mut row, bpp, x + i, p);
            }
        }
        row
    }

    #[test]
    fn read_write_and_draw_match_pixel_by_pixel() {
        for bpp in DEPTHS {
            let blank = some_row(bpp);

            for x in 0..35 {
                for w in 0..=60 {
                    let mut out = vec![0; w];
                    read(&to_words(&blank), bpp, x, &mut out);
                    let want: Vec<u8> = (x..x + w).map(|x| get(&blank, bpp, x)).collect();
                    assert_eq!(out, want, "{bpp} bpp read x {x} w {w}");

                    let pixels: Vec<u8> = (0..w).map(|i| (i * 73 + 5) as u8).collect();
                    let mut got = to_words(&blank);
                    write(&mut got, bpp, x, &pixels);
                    let want = drawn(&blank, bpp, x, pixels.iter().map(|&p| Some(p)));
                    assert_eq!(to_bytes(&got), want, "{bpp} bpp write x {x} w {w}");

                    let all: Vec<usize> = (0..w).collect();
                    let want = drawn(&blank, bpp, x, (0..w).map(source));
                    let mut got = to_words(&blank);
                    draw(&mut got, bpp, x, &all, |&i| source(i));
                    assert_eq!(to_bytes(&got), want, "{bpp} bpp draw x {x} w {w}");

                    let r = words(bpp, x, w);
                    assert!((x..x + w).all(|x| r.contains(&(x * usize::from(bpp) / 32))));
                    assert!(r.len() <= (w * usize::from(bpp)).div_ceil(32) + 1);

                    // As an image, of two rows.
                    if w > 0 {
                        let image = Image::new(bpp, w, (0..2 * w).map(|i| source(i % (w + 3))));
                        assert_eq!(Image::size(bpp, w, 2), image.data.len() * 8);
                        assert_eq!(image.rows().count(), 2);

                        for (y, pixels) in image.rows().enumerate() {
                            let mut got = to_words(&blank);
                            let row = Row {
                                bpp,
                                words: &mut got,
                            };
                            draw_image_row(row, x, pixels);
                            let want = drawn(
                                &blank,
                                bpp,
                                x,
                                (y * w..(y + 1) * w).map(|i| source(i % (w + 3))),
                            );
                            assert_eq!(to_bytes(&got), want, "{bpp} bpp image x {x} w {w}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn draw_tiles_matches_pixel_by_pixel() {
        for bpp in [1u8, 2, 4, 8] {
            let top = if bpp == 8 { 0x3f } else { (1u8 << bpp) - 1 };

            // Tile `t`'s pixels: one all opaque, one all transparent.
            let pixel = |t: usize, x: usize, y: usize| {
                let v = (t * 37 + x * 11 + y * 23 + x * y) as u8;
                (t == 1 || t != 2 && v % 3 != 0).then_some(v / 3 & top)
            };
            let packed: Vec<TileRows> = (0..5)
                .map(|t| pack_tile(bpp, |x, y| pixel(t, x, y)))
                .collect();

            // 9 tiles, for 8 on the row.
            let which: Vec<(usize, u8)> = (0..9).map(|i| (i * 3 % 5, (i * 7 % 4) as u8)).collect();
            let tiles: Vec<(&TileRows, u8)> =
                which.iter().map(|&(t, flip)| (&packed[t], flip)).collect();

            let mut before = vec![0u32; 64 * usize::from(bpp) / 32];
            let pixels: Vec<u8> = (0..64).map(|x| (x * 5 + 3) as u8 & top).collect();
            write(&mut before, bpp, 0, &pixels);

            for y in 0..8 {
                for skip in 0..8 {
                    for x0 in 0..64 {
                        for x1 in x0..=64 {
                            let mut words = before.clone();
                            let row = Row {
                                bpp,
                                words: &mut words,
                            };
                            draw_tiles(row, (x0, x1), &tiles, y, skip);

                            let want: Vec<u8> = (0..64)
                                .map(|x| {
                                    let (t, flip) = which[(x + skip) / 8];
                                    let (mut tx, mut ty) = ((x + skip) % 8, y);
                                    if flip & 1 != 0 {
                                        tx = 7 - tx;
                                    }
                                    if flip & 2 != 0 {
                                        ty = 7 - ty;
                                    }

                                    let new = (x0..x1).contains(&x).then(|| pixel(t, tx, ty));
                                    new.flatten().unwrap_or(pixels[x])
                                })
                                .collect();
                            let mut got = vec![0; 64];
                            read(&words, bpp, 0, &mut got);
                            assert_eq!(got, want, "{bpp} bpp, row {y}, skip {skip}, {x0}..{x1}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fill_and_xor_match_pixel_by_pixel() {
        for bpp in DEPTHS {
            let blank = some_row(bpp);

            for x0 in 0..=96 {
                for x1 in 0..=96 {
                    let value = (x0 * 7 + x1) as u8;
                    let (mut filled, mut xored) = (blank.clone(), blank.clone());
                    for x in x0..x1 {
                        put(&mut filled, bpp, x, value);
                        let p = get(&xored, bpp, x);
                        put(&mut xored, bpp, x, p ^ value);
                    }

                    let mut got = to_words(&blank);
                    fill(&mut got, bpp, x0, x1, value);
                    assert_eq!(to_bytes(&got), filled, "{bpp} bpp fill {x0}..{x1}");

                    let mut got = to_words(&blank);
                    xor(&mut got, bpp, x0, x1, value);
                    assert_eq!(to_bytes(&got), xored, "{bpp} bpp xor {x0}..{x1}");
                }
            }
        }
    }

    #[test]
    fn scans_match_pixel_by_pixel() {
        for bpp in DEPTHS {
            let max = 0xffu8 >> (8 - bpp);

            // Long runs of `value`, with others between that differ from it
            // in one bit.
            for value in [0, 1, max] {
                let pixels: Vec<u8> = (0..96u8)
                    .map(|x| match x {
                        3 | 4 | 33 | 70..=90 => value ^ (1 << (x % bpp)),
                        _ => value,
                    })
                    .collect();
                let mut row = vec![0; stride(96, bpp)];
                for (x, &p) in pixels.iter().enumerate() {
                    put(&mut row, bpp, x, p);
                }
                let row = to_words(&row);

                for same in [true, false] {
                    let runs = |x: usize| (pixels[x] == value) == same;

                    for a in 0..96 {
                        for b in 0..96 {
                            let want = (a..=b).find(|&x| !runs(x)).unwrap_or(a.max(b + 1));
                            let got = scan_right(&row, bpp, a, b, value, same);
                            assert_eq!(got, want, "{bpp} bpp right {a} to {b} {same}");

                            let stop = (b..a).rev().find(|&x| !runs(x));
                            let want = stop.map_or(a.min(b), |x| x + 1);
                            let want = if a <= b { a } else { want };
                            let got = scan_left(&row, bpp, a, b, value, same);
                            assert_eq!(got, want, "{bpp} bpp left {a} to {b} {same}");
                        }
                    }
                }
            }
        }
    }

    #[derive(Clone, PartialEq)]
    struct Screen(Vec<Vec<u32>>);

    impl Rows for Screen {
        fn row(&mut self, y: usize) -> &mut [u32] {
            self.0.get_mut(y).map_or(&mut [], |row| row)
        }
    }

    #[test]
    fn glyphs_match_their_rows() {
        let brush = |clear: u32, flip: u32| Brush { clear, flip };
        let glyph = [0x81, 0x7e, 0x00, 0xff, 0x35, 0xc4, 0x1f, 0xf0];

        for bpp in [1u8, 2, 4, 8] {
            let r = |v| replicate(bpp, v);
            for (cell, set) in [
                (brush(!0, r(1)), brush(0, r(1) ^ r(0))),
                (brush(!0, r(2)), brush(0, r(2) ^ r(3))),
                (brush(0, 0), brush(!0, r(1))),
                (brush(0, 0), brush(0, r(3))),
                (brush(0, 0), brush(r(2), r(2))),
            ] {
                let paint = GlyphPaint { cell, set };
                for x in 0..40 {
                    let blank: Vec<Vec<u32>> = (0..10u32)
                        .map(|y| {
                            (0..12)
                                .map(|i| (y * 12 + i).wrapping_mul(0x9e37_79b9))
                                .collect()
                        })
                        .collect();
                    let (mut want, mut got) = (Screen(blank.clone()), Screen(blank));
                    let shift = bpp.trailing_zeros();

                    for (y, &bits) in (1..).zip(&glyph) {
                        paint_glyph_row(want.row(y), shift, x, bits, paint);
                    }
                    paint_glyph(&mut got, shift, (x, 1), &glyph, paint);
                    assert_eq!(got.0, want.0, "{bpp} bpp, x {x}, {paint:?}");
                }
            }
        }
    }

    #[test]
    fn copy_matches_pixel_by_pixel() {
        let width = 64;

        for bpp in [1, 2, 4, 8] {
            let words = stride(width, bpp).div_ceil(4) as u32;
            let src: Vec<u32> = (0..words)
                .map(|i| (i + 37).wrapping_mul(0x9e37_79b9))
                .collect();
            let blank: Vec<u32> = (0..words)
                .map(|i| (i + 5).wrapping_mul(0x85eb_ca6b))
                .collect();
            let bits = u32::from(bpp);
            let at = |x: usize| (x * usize::from(bpp) / 32, x as u32 * bits % 32);
            let mask = !0u32 >> (32 - bits);

            for sx in 0..20 {
                for dx in 0..20 {
                    for w in 0..=width - sx.max(dx) {
                        let mut want = blank.clone();
                        for i in 0..w {
                            let ((s, sb), (d, db)) = (at(sx + i), at(dx + i));
                            let v = src[s] >> sb & mask;
                            want[d] = want[d] & !(mask << db) | v << db;
                        }

                        let mut got = blank.clone();
                        copy(&src, sx, &mut got, dx, w, bpp);

                        assert_eq!(got, want, "{bpp} bpp sx {sx} dx {dx} w {w}");
                    }
                }
            }
        }
    }

    #[test]
    fn render_sends_each_pixels_signal_in_order() {
        // Signal byte for pixel value v: 0x40 | v (sync bit set).
        let signals: Vec<u8> = (0..64).map(|v| 0x40 | v).collect();

        for bpp in [1, 2, 4, 8] {
            let width = 32;
            let values: Vec<u8> = (0..width)
                .map(|x| (x * 7 % 64) as u8 & (0xff >> (8 - bpp)))
                .collect();

            let mut row = vec![0u8; stride(width, bpp)];
            for (x, &v) in values.iter().enumerate() {
                put(&mut row, bpp, x, v);
            }

            for (x, &v) in values.iter().enumerate() {
                assert_eq!(get(&row, bpp, x), v);
            }

            let table = signal_table(bpp, &signals[..1 << bpp.min(6)]);
            let mut out = vec![0u32; width / 4];
            render(bpp, &table, &row, &mut out);

            let expected: Vec<u8> = values.iter().map(|&v| 0x40 | v).collect();
            assert_eq!(sent(&out), expected, "{bpp} bpp");
        }
    }

    #[test]
    fn text_matches_glyph_by_glyph() {
        let glyph = |c: u8, r: usize| (c ^ r as u8).wrapping_mul(0x9d);

        for shift in 0..4 {
            let bpp = 1 << shift;
            let (pen, brush) = (replicate(bpp, 0x5a), replicate(bpp, 0xe7));
            let paint = GlyphPaint {
                cell: Brush {
                    clear: !0,
                    flip: brush,
                },
                set: Brush {
                    clear: 0,
                    flip: pen ^ brush,
                },
            };

            let bold = replicate(bpp, 0x33);
            let bold_paint = GlyphPaint {
                cell: Brush { clear: 0, flip: 0 },
                set: Brush {
                    clear: !0,
                    flip: bold,
                },
            };

            for width in 4..=8 {
                let all = !0 << (8 - width);

                for x in 0..34 {
                    for n in 1..=22u8 {
                        let (n, bold) = (n.div_ceil(2), (n & 1 != 0).then_some(bold));
                        let row =
                            |y: u32| (0..32).map(move |i| (y * 32 + i).wrapping_mul(0x9e37_79b9));
                        let mut want = Screen((1..6).map(|y| row(y).collect()).collect());
                        let mut got = want.clone();
                        let text: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();

                        for (i, &c) in text.iter().enumerate() {
                            for r in 0..3 {
                                let (x, bits) = (x + i * width, glyph(c, r) & all);
                                paint_cell_row(want.row(r + 1), shift, x, all, bits, paint);

                                let right = bits >> 1 & !bits & all;
                                if bold.is_some() {
                                    let row = want.row(r + 1);
                                    paint_cell_row(row, shift, x, all, right, bold_paint);
                                }
                            }
                        }

                        let glyph = |c, r| glyph(c, r) & all;
                        let size = (width, 3);
                        let colours = TextColours { pen, brush, bold };
                        paint_text(&mut got, shift, (x, 1), size, &text, glyph, colours);
                        assert!(got == want, "{bpp} bits, width {width}, x {x}, {n} long");
                    }
                }
            }
        }
    }

    #[test]
    fn swap_changes_only_two_values() {
        for bpp in [1u8, 2, 4, 8] {
            let top = 0xff >> (8 - bpp);
            let before: Vec<u32> = (1..=8u32).map(|i| i.wrapping_mul(0x9e37_79b9)).collect();
            let pixels = 256 / usize::from(bpp);

            for (a, b) in [(0, top), (top, 0), (1, 0), (1, 1), (top / 3, top / 2)] {
                for (x0, x1) in [(0, pixels), (3, 5), (5, pixels - 3), (7, 7)] {
                    let mut words = before.clone();
                    swap(&mut words, bpp, x0, x1, a, b);

                    for x in 0..pixels {
                        let was = pixel(&before, bpp, x);
                        let want = match was {
                            _ if !(x0..x1).contains(&x) => was,
                            v if v == a => b,
                            v if v == b => a,
                            v => v,
                        };
                        assert_eq!(pixel(&words, bpp, x), want, "{bpp} bits, {a}-{b}, x {x}");
                    }
                }
            }
        }
    }

    #[test]
    fn move_rows_rotates_the_span() {
        for (src, h, dst) in [
            (0, 9, 1),
            (1, 9, 0),
            (2, 3, 6),
            (6, 3, 2),
            (0, 4, 4),
            (3, 5, 3),
        ] {
            let mut rows: Vec<usize> = (0..12).collect();
            let cell: Vec<core::cell::Cell<usize>> = rows.iter().map(|&r| r.into()).collect();

            move_rows(&cell, |c| c.get(), |c, r| c.set(r), src, h, dst);
            let got: Vec<usize> = cell.iter().map(|c| c.get()).collect();
            let (lo, hi) = (src.min(dst), src.max(dst) + h);

            if dst > src {
                rows[lo..hi].rotate_right(dst - src);
            } else {
                rows[lo..hi].rotate_left(src - dst);
            }

            assert_eq!(got, rows, "{src}+{h} -> {dst}");
        }
    }
}
