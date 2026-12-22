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
pub fn get(row: &[u8], bpp: u8, x: usize) -> u8 {
    let shift = (x % per_byte(bpp)) * usize::from(bpp);
    (row[x / per_byte(bpp)] >> shift) & (0xff >> (8 - bpp))
}

/// Set pixel `x` of a row to `value` (excess high bits ignored).
pub fn put(row: &mut [u8], bpp: u8, x: usize, value: u8) {
    let shift = (x % per_byte(bpp)) * usize::from(bpp);
    let mask = (0xff >> (8 - bpp)) << shift;
    let b = &mut row[x / per_byte(bpp)];
    *b = (*b & !mask) | ((value << shift) & mask);
}

/// A byte of pixels all `value`.
fn replicate(bpp: u8, value: u8) -> u8 {
    match bpp {
        1 => 0xff * (value & 1),
        2 => 0x55 * (value & 3),
        4 => 0x11 * (value & 15),
        _ => value,
    }
}

/// Set pixels `x0..x1` of a row to `value`.
pub fn fill(row: &mut [u8], bpp: u8, x0: usize, x1: usize, value: u8) {
    let n = per_byte(bpp);
    let (a, b) = (x0.next_multiple_of(n), x1 / n * n);
    if a >= b {
        (x0..x1).for_each(|x| put(row, bpp, x, value));
        return;
    }

    (x0..a).for_each(|x| put(row, bpp, x, value));
    row[a / n..b / n].fill(replicate(bpp, value));
    (b..x1).for_each(|x| put(row, bpp, x, value));
}

/// XOR pixels `x0..x1` of a row with `value`.
pub fn xor(row: &mut [u8], bpp: u8, x0: usize, x1: usize, value: u8) {
    let n = per_byte(bpp);
    let (a, b) = (x0.next_multiple_of(n), x1 / n * n);
    if a >= b {
        (x0..x1).for_each(|x| put(row, bpp, x, get(row, bpp, x) ^ value));
        return;
    }

    (x0..a).for_each(|x| put(row, bpp, x, get(row, bpp, x) ^ value));
    let r = replicate(bpp, value);
    row[a / n..b / n].iter_mut().for_each(|p| *p ^= r);
    (b..x1).for_each(|x| put(row, bpp, x, get(row, bpp, x) ^ value));
}

/// Copy `w` pixels from `src` at `sx` to `dst` at `dx`.
pub fn copy(src: &[u8], sx: usize, dst: &mut [u8], dx: usize, w: usize, bpp: u8) {
    let n = per_byte(bpp);
    if sx % n != dx % n {
        copy_shifted(src, sx, dst, dx, w, bpp);
        return;
    }

    // Same position within bytes: whole bytes move as they are.
    let end = dx + w;
    let (a, b) = (dx.next_multiple_of(n).min(end), end / n * n);
    let s = |x: usize| x + sx - dx;

    for x in (dx..a).chain(b.max(a)..end) {
        put(dst, bpp, x, get(src, bpp, s(x)));
    }

    if a < b {
        dst[a / n..b / n].copy_from_slice(&src[s(a) / n..s(b) / n]);
    }
}

/// [`copy`] where the pixels sit at different places within their bytes:
/// a row is a little-endian stream of bits, pixel `x` at bit `x * bpp`, so
/// each whole byte of `dst` is two bytes of `src` shifted together.
fn copy_shifted(src: &[u8], sx: usize, dst: &mut [u8], dx: usize, w: usize, bpp: u8) {
    let n = per_byte(bpp);
    let end = dx + w;
    let (a, b) = (dx.next_multiple_of(n).min(end), end / n * n);
    let s = |x: usize| x + sx - dx;

    for x in (dx..a).chain(b.max(a)..end) {
        put(dst, bpp, x, get(src, bpp, s(x)));
    }

    if a < b {
        // The pixels a whole byte takes all lie within the copy, so both
        // source bytes do too (the shift is never 0 here).
        let bit = s(a) * usize::from(bpp);
        let (first, shift) = (bit / 8, (bit % 8) as u32);
        let from = &src[first..first + (b - a) / n + 1];

        for (d, pair) in dst[a / n..b / n].iter_mut().zip(from.windows(2)) {
            *d = pair[0] >> shift | pair[1] << (8 - shift);
        }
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
pub fn move_rows<T: Copy>(
    get: impl Fn(usize) -> T,
    mut set: impl FnMut(usize, T),
    src: usize,
    h: usize,
    dst: usize,
) {
    if dst > src {
        let d = dst - src;
        let covered: Vec<T> = (src + h..dst + h).map(&get).collect();

        for y in (src..src + h).rev() {
            set(y + d, get(y));
        }

        for (i, p) in covered.into_iter().enumerate() {
            set(src + i, p);
        }
    } else if src > dst {
        let d = src - dst;
        let covered: Vec<T> = (dst..src).map(&get).collect();

        for y in src..src + h {
            set(y - d, get(y));
        }

        for (i, p) in covered.into_iter().enumerate() {
            set(dst + h + i, p);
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

    #[test]
    fn copy_matches_pixel_by_pixel() {
        let width = 64;

        for bpp in [1, 2, 4, 8] {
            let src: Vec<u8> = (0..stride(width, bpp))
                .map(|i| (i * 89 + 37) as u8)
                .collect();
            let blank: Vec<u8> = (0..stride(width, bpp)).map(|i| (i * 13) as u8).collect();

            for sx in 0..20 {
                for dx in 0..20 {
                    for w in 0..=width - sx.max(dx) {
                        let mut want = blank.clone();
                        for i in 0..w {
                            put(&mut want, bpp, dx + i, get(&src, bpp, sx + i));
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
    fn fill_xor_and_copy_match_per_pixel() {
        for bpp in [1, 2, 4, 8] {
            let max = 0xffu8 >> (8 - bpp);
            let width = 40;
            let reference = |row: &[u8]| (0..width).map(|x| get(row, bpp, x)).collect::<Vec<_>>();

            for (x0, x1) in [(0, 40), (3, 37), (5, 6), (8, 16), (1, 9), (9, 9)] {
                let mut row = vec![0u8; stride(width, bpp)];
                fill(&mut row, bpp, x0, x1, max);
                let px = reference(&row);

                for (x, &p) in px.iter().enumerate() {
                    assert_eq!(p, if (x0..x1).contains(&x) { max } else { 0 });
                }

                xor(&mut row, bpp, 0, width, 1);
                for (x, (&p2, &p)) in reference(&row).iter().zip(&px).enumerate() {
                    assert_eq!(p2, p ^ 1, "{bpp} bpp xor at {x}");
                }
            }

            // Copies, aligned or not, of a pattern.
            let mut src = vec![0u8; stride(width, bpp)];
            for x in 0..width {
                put(&mut src, bpp, x, x as u8 & max);
            }

            for (sx, dx, w) in [(0, 0, 40), (8, 0, 32), (3, 11, 21), (1, 2, 5), (5, 13, 27)] {
                let mut dst = vec![0u8; stride(width, bpp)];
                copy(&src, sx, &mut dst, dx, w, bpp);

                for x in 0..width {
                    let want = if (dx..dx + w).contains(&x) {
                        (x - dx + sx) as u8 & max
                    } else {
                        0
                    };
                    assert_eq!(get(&dst, bpp, x), want, "{bpp} bpp copy {sx}->{dx} at {x}");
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

            move_rows(|y| cell[y].get(), |y, r| cell[y].set(r), src, h, dst);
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
