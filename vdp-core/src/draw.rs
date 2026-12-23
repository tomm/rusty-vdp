//! Rasterising: painting pixels and spans in the GCOL plotting modes,
//! clipped to a rectangle. Shapes are drawn as horizontal spans and single
//! pixels through [`RustyVdp::paint_span`].
//!
//! FabGL (which agon-vdp draws with) is GPL, so the shapes here are
//! written independently, and matched to agon-vdp's output in
//! flexe-agon-emulator (`make emu-graphics`).

use crate::packed::Rows as _;
use crate::text::Rect;
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, packed};

/// GCOL plotting modes (FabGL's `PaintMode`).
pub(crate) const PAINT_SET: u8 = 0;
pub(crate) const PAINT_OR: u8 = 1;
pub(crate) const PAINT_AND: u8 = 2;
pub(crate) const PAINT_XOR: u8 = 3;
pub(crate) const PAINT_INVERT: u8 = 4;
pub(crate) const PAINT_NOOP: u8 = 5;
pub(crate) const PAINT_AND_NOT: u8 = 6;
pub(crate) const PAINT_OR_NOT: u8 = 7;

/// FabGL's default dot-dash pattern.
const DEFAULT_PATTERN: [u8; 8] = [0xAA; 8];

/// How lines are drawn (`VDU 23, 6`, `VDU 23, 23`, `VDU 23, 0, &F2`), as
/// agon-vdp and FabGL keep it between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineStyle {
    /// Dot-dash pattern, bit 7 of byte 0 first.
    pattern: [u8; 8],
    /// How many bits of the pattern are used, 1-64; 0 draws every pixel.
    length: u8,
    /// The length agon-vdp keeps (0 kept as 8), set again on a mode change.
    mode_length: u8,
    /// The next bit of the pattern, carried on from line to line.
    pub offset: u8,
    /// Width in pixels.
    pub thickness: u8,
}

impl Default for LineStyle {
    fn default() -> Self {
        Self {
            pattern: DEFAULT_PATTERN,
            length: 8,
            mode_length: 8,
            offset: 0,
            thickness: 1,
        }
    }
}

impl LineStyle {
    /// `VDU 23, 6`: a new pattern, from its start.
    pub fn pattern(&self) -> [u8; 8] {
        self.pattern
    }

    /// The pattern length agon-vdp reports (0 as 8).
    pub fn pattern_length(&self) -> u8 {
        self.mode_length
    }

    pub fn set_pattern(&mut self, pattern: [u8; 8]) {
        self.pattern = pattern;
        self.offset = 0;
    }

    /// `VDU 23, 0, &F2, n`: use `n` bits of the pattern (at most 64). 0
    /// restores the default pattern from its start, but (as agon-vdp)
    /// leaves dot-dash lines solid until the next mode change, which uses
    /// 8 bits.
    pub fn set_pattern_length(&mut self, n: u8) {
        if n == 0 {
            self.pattern = DEFAULT_PATTERN;
            self.offset = 0;
        }

        self.length = n.min(64);
        self.mode_length = if n == 0 { 8 } else { n.min(64) };
    }

    /// After a mode change: the pattern starts again.
    pub fn reset(&mut self) {
        self.length = self.mode_length;
        self.offset = 0;
        self.thickness = 1;
    }

    /// Whether the pattern's next pixel is drawn; moves on.
    #[cfg(test)]
    fn next_dot(&mut self) -> bool {
        if self.length == 0 {
            return true;
        }

        let i = self.offset % self.length;
        self.offset = (i + 1) % self.length;
        self.pattern[usize::from(i / 8)] & (0x80 >> (i % 8)) != 0
    }
}

/// How to paint: a pixel value in a plotting mode, clipped to a rectangle
/// (already clipped to the screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pen {
    pub pixel: u8,
    pub paint: u8,
    /// All of a pixel value's bits: what invert XORs with.
    pub mask: u8,
    pub clip: Rect,
}

impl Pen {
    /// A pixel value after painting over `old`.
    pub(crate) fn apply(self, old: u8) -> u8 {
        let p = self.pixel;
        match self.paint {
            PAINT_OR => old | p,
            PAINT_AND => old & p,
            PAINT_XOR => old ^ p,
            PAINT_INVERT => old ^ self.mask,
            PAINT_NOOP => old,
            PAINT_AND_NOT => old & !p & self.mask,
            PAINT_OR_NOT => (old | !p) & self.mask,
            _ => p,
        }
    }

    /// The same for words of packed pixels, `bpp` bits each.
    #[inline]
    pub(crate) fn brush(self, bpp: u8) -> packed::Brush {
        let p = packed::replicate(bpp, self.pixel);
        let mask = packed::replicate(bpp, self.mask);

        let (clear, flip) = match self.paint {
            PAINT_OR => (p, p),
            PAINT_AND => (!p, 0),
            PAINT_XOR => (0, p),
            PAINT_INVERT => (0, mask),
            PAINT_NOOP => (0, 0),
            PAINT_AND_NOT => (p, 0),
            PAINT_OR_NOT => (!p & mask, !p & mask),
            _ => (!0, p),
        };

        packed::Brush { clear, flip }
    }
}

/// The screen, for painting a shape with one pen: what depends only on that
/// is worked out once ([`RustyVdp::canvas`]).
pub(crate) struct Canvas<'a, H: Hal + 'a> {
    screen: Screen<'a, H>,
    pen: Pen,
    brush: packed::Brush,
    /// Base 2 logarithm of the bits a pixel has.
    shift: u32,
}

/// The screen's pixels, as the HAL has them.
enum Screen<'a, H: Hal + 'a> {
    Packed(H::Rows<'a>),
    /// Without packed rows.
    Spans(&'a mut H),
    /// There is no screen.
    Off,
}

impl<H: Hal> Canvas<'_, H> {
    /// Paint pixels `x0..=x1` of row `y` that are in the pen's rectangle;
    /// none if `x0 > x1`.
    #[inline(always)]
    pub(crate) fn span(&mut self, y: i32, x0: i32, x1: i32) {
        let c = &self.pen.clip;
        if y < c.y1 || y > c.y2 {
            return;
        }

        let (x0, x1) = (x0.max(c.x1), x1.min(c.x2));
        if x0 > x1 {
            return;
        }

        if let Screen::Packed(rows) = &mut self.screen {
            packed::paint(
                rows.row(y as usize),
                self.shift,
                x0 as usize,
                x1 as usize,
                self.brush,
            );
        } else {
            self.unpacked(Rect::new(x0, y, x1, y));
        }
    }

    /// Paint pixel `(x, y)` if it is in the pen's rectangle.
    #[inline(always)]
    pub(crate) fn pixel(&mut self, x: i32, y: i32) {
        let c = &self.pen.clip;
        if y < c.y1 || y > c.y2 || x < c.x1 || x > c.x2 {
            return;
        }

        if let Screen::Packed(rows) = &mut self.screen {
            packed::paint_pixel(rows.row(y as usize), self.shift, x as usize, self.brush);
        } else {
            self.unpacked(Rect::new(x, y, x, y));
        }
    }

    /// Paint what is in the pen's rectangle of `r`.
    #[inline]
    pub(crate) fn rect(&mut self, r: Rect) {
        let Some(r) = r.intersect(&self.pen.clip) else {
            return;
        };

        if let Screen::Packed(rows) = &mut self.screen {
            let columns = packed::Columns::new(self.shift, r.x1 as usize, r.x2 as usize);
            let brush = self.brush;
            let ys = r.y1 as usize..r.y2 as usize + 1;

            if brush.clear == !0 {
                ys.for_each(|y| columns.fill(rows.row(y), brush.flip));
            } else {
                ys.for_each(|y| columns.change(rows.row(y), brush));
            }
        } else {
            self.unpacked(r);
        }
    }

    /// Paint a span of each row from `y` down, as [`Self::span`].
    #[inline(never)]
    fn spans(&mut self, y: i32, spans: &[Span]) {
        let c = self.pen.clip;
        let above = (c.y1 - y).clamp(0, spans.len() as i32);
        let y = y + above;
        let spans = &spans[above as usize..];
        let below = (c.y2 + 1 - y).clamp(0, spans.len() as i32);
        let spans = &spans[..below as usize];

        let Screen::Packed(rows) = &mut self.screen else {
            for (y, s) in (y..).zip(spans) {
                self.span(y, s.0, s.1);
            }
            return;
        };

        let (shift, brush) = (self.shift, self.brush);
        let columns = |&(x0, x1): &Span| {
            let (x0, x1) = (x0.max(c.x1), x1.min(c.x2));
            (x0 <= x1).then(|| packed::Columns::new(shift, x0 as usize, x1 as usize))
        };

        // A loop each, with less to keep in registers.
        let rows_and_spans = (y as usize..).zip(spans);
        if brush.clear == !0 {
            for (y, span) in rows_and_spans {
                if let Some(columns) = columns(span) {
                    columns.fill(rows.row(y), brush.flip);
                }
            }
        } else {
            for (y, span) in rows_and_spans {
                if let Some(columns) = columns(span) {
                    columns.change(rows.row(y), brush);
                }
            }
        }
    }

    /// Paint `r`, clipped, through the HAL's other methods.
    #[cold]
    #[inline(never)]
    fn unpacked(&mut self, r: Rect) {
        let Screen::Spans(hal) = &mut self.screen else {
            return;
        };

        let pen = self.pen;
        let (x, y) = (r.x1 as u16, r.y1 as u16);
        let (w, h) = (r.width() as u16, r.height() as u16);

        match pen.paint {
            PAINT_NOOP => {}
            PAINT_SET => hal.video_fill_rect(x, y, w, h, pen.pixel),
            PAINT_XOR => hal.video_xor_rect(x, y, w, h, pen.pixel),
            PAINT_INVERT => hal.video_xor_rect(x, y, w, h, pen.mask),
            _ => {
                let mut row = vec![0; usize::from(w)];
                for y in y..y + h {
                    hal.video_read_span(x, y, &mut row);
                    for p in &mut row {
                        *p = pen.apply(*p);
                    }

                    hal.video_write_span(x, y, &row);
                }
            }
        }
    }
}

/// The first and last pixel to paint of a row; none if they are the wrong way
/// round.
type Span = (i32, i32);

/// Spans of rows one below another, kept to be painted together: working out
/// a shape's rows and painting them are quicker as two small loops than as
/// one that has everything to keep track of.
pub(crate) struct Batch {
    /// The first span's row.
    y: i32,
    n: usize,
    spans: [Span; Self::SIZE],
}

impl Batch {
    const SIZE: usize = 32;

    pub(crate) fn new() -> Self {
        Batch {
            y: 0,
            n: 0,
            spans: [(0, -1); Self::SIZE],
        }
    }

    /// Paint pixels `x0..=x1` of row `y`, now or later.
    #[inline(always)]
    pub(crate) fn push<H: Hal>(&mut self, canvas: &mut Canvas<'_, H>, y: i32, x0: i32, x1: i32) {
        if self.n >= Self::SIZE || y != self.y + self.n as i32 {
            self.finish(canvas);
            self.y = y;
        }

        self.spans[self.n] = (x0, x1);
        self.n += 1;
    }

    /// Paint those still to be: needed after the last.
    pub(crate) fn finish<H: Hal>(&mut self, canvas: &mut Canvas<'_, H>) {
        canvas.spans(self.y, &self.spans[..self.n]);
        self.n = 0;
    }
}

/// `(a * b + c) / d`, rounded down, and the remainder; `d` is positive.
fn mul_div(a: i32, b: i32, c: i32, d: i32) -> (i32, i32) {
    if let Some(n) = a.checked_mul(b).and_then(|n| n.checked_add(c)) {
        return (n.div_euclid(d), n.rem_euclid(d));
    }

    let (n, d) = (i64::from(a) * i64::from(b) + i64::from(c), i64::from(d));
    (n.div_euclid(d) as i32, n.rem_euclid(d) as i32)
}

/// A whole number that grows by a fraction at each step, rounded down.
#[derive(Clone, Copy, Debug, Default)]
struct Slope {
    value: i32,
    rem: i32,
    /// The step: whole, and in `den`ths (0 to `den - 1`).
    step: i32,
    step_rem: i32,
    den: i32,
}

impl Slope {
    /// `(k * num + add) / den`, to grow with `k`.
    fn new(k: i32, num: i32, add: i32, den: i32) -> Self {
        let (value, rem) = mul_div(k, num, add, den);

        Slope {
            value,
            rem,
            step: num.div_euclid(den),
            step_rem: num.rem_euclid(den),
            den,
        }
    }

    /// To `k + 1`.
    #[inline(always)]
    fn up(&mut self) {
        self.value += self.step;
        self.rem += self.step_rem;
        if self.rem >= self.den {
            self.rem -= self.den;
            self.value += 1;
        }
    }

    /// Back to `k - 1`.
    #[inline(always)]
    fn down(&mut self) {
        self.value -= self.step;
        self.rem -= self.step_rem;
        if self.rem < 0 {
            self.rem += self.den;
            self.value -= 1;
        }
    }
}

/// Visit the rows, from the top, that are in `top..=bottom`, of the line from
/// `a` to `b`: one pixel per step along the longer axis, the other axis
/// rounded to nearest, half-way toward `a` (as FabGL). `f(y, i0, i1, x,
/// step)`: the row has the line's points `i0..=i1`, the first at `x`, each
/// `step` (1 or -1) on from the last.
#[inline(always)]
fn line_rows(
    a: (i32, i32),
    b: (i32, i32),
    (top, bottom): (i32, i32),
    mut f: impl FnMut(i32, i32, i32, i32, i32),
) {
    let (width, rows) = ((b.0 - a.0).abs(), (b.1 - a.1).abs());
    let step = if b.0 < a.0 { -1 } else { 1 };
    let down = b.1 >= a.1;

    let (top, bottom) = (top.max(a.1.min(b.1)), bottom.min(a.1.max(b.1)));
    if top > bottom {
        return;
    }

    if rows == 0 {
        f(top, 0, width, a.0, step);
        return;
    }

    // Rows counted from `a`'s.
    let mut row = if down { top - a.1 } else { a.1 - top };

    if rows >= width {
        // A point to a row: i is (2 i width + rows - 1) / (2 rows) across.
        let mut across = Slope::new(row, 2 * width, rows - 1, 2 * rows);
        for y in top..=bottom {
            f(y, row, row, a.0 + step * across.value, step);
            if down {
                row += 1;
                across.up();
            } else {
                row -= 1;
                across.down();
            }
        }
        return;
    }

    // Point i is on row (2 i rows + width - 1) / (2 width), rounded down, so
    // row m begins at point (2 width m - width + 1) / (2 rows), rounded up;
    // but the first row at 0, and the last ends at `width`.
    let start = |m| Slope::new(m, 2 * width, 2 * rows - width, 2 * rows);
    let mut run = |y, from: i32, to: i32| {
        let from = from.max(0);
        f(y, from, to.min(width), a.0 + step * from, step);
    };

    if down {
        let mut next = start(row);
        for y in top..=bottom {
            let from = next.value;
            next.up();
            run(y, from, next.value - 1);
        }
    } else {
        let mut here = start(row + 1);
        for y in top..=bottom {
            let after = here.value;
            here.down();
            run(y, here.value, after - 1);
        }
    }
}

/// An edge of a polygon, `x` rounded up at each row.
#[derive(Clone, Copy, Debug, Default)]
struct Edge {
    /// Its rows: from below its top end to its bottom end.
    first: i32,
    last: i32,
    /// The x of its top end, and how far its other end is from there.
    x: i32,
    dx: i32,
    at: Slope,
}

impl Edge {
    /// The edge between `a` and `b`, unless it is horizontal.
    fn new(a: (i32, i32), b: (i32, i32)) -> Option<Self> {
        let (top, bottom) = if a.1 < b.1 { (a, b) } else { (b, a) };

        (top.1 != bottom.1).then(|| Edge {
            first: top.1 + 1,
            last: bottom.1,
            x: top.0,
            dx: bottom.0 - top.0,
            at: Slope::default(),
        })
    }

    /// Go to row `y`, one of its rows.
    fn start(&mut self, y: i32) {
        let den = self.last - self.first + 1;
        self.at = Slope::new(y - self.first + 1, self.dx, den - 1, den);
        self.at.value += self.x;
    }
}

/// `d / len * (thickness / 2)`, rounded to nearest, where `len` is the length
/// of `(dx, dy)`, and `d` is `dx`, `dy` or minus one of them.
fn thick_offset(d: i32, (dx, dy): (i32, i32), thickness: u8) -> i32 {
    // Rounded up to n if 2n - 1 <= m = |d| thickness / len.
    let square = |v: i32| u64::from(v.unsigned_abs()).pow(2);
    let (num, den) = (
        square(d) * u64::from(thickness).pow(2),
        square(dx) + square(dy),
    );
    let small = u32::try_from(num).ok().zip(u32::try_from(den).ok());
    let (m2, exact) = match small {
        Some((num, den)) => (num / den, num % den == 0),
        None => ((num / den) as u32, num % den == 0),
    };
    let m = m2.isqrt();

    if exact && m * m == m2 && m % 2 == 1 {
        // Half-way: as floating point has it, as agon-vdp.
        let len = f64::from(dx).hypot(f64::from(dy));
        return (f64::from(d) / len * (f64::from(thickness) / 2.0)).round() as i32;
    }

    d.signum() * m.div_ceil(2) as i32
}

/// A span's ends after omitting its first and/or last pixel, as FabGL.
fn omit_ends(mut p1: i32, mut p2: i32, omit_first: bool, omit_last: bool) -> (i32, i32) {
    if omit_first {
        p1 += if p2 > p1 { 1 } else { -1 };
    }

    if omit_last {
        p2 += if p2 > p1 { -1 } else { 1 };
    }

    (p1, p2)
}

/// A row of a quarter of an ellipse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EllipseRow {
    /// Its first and last pixels, counted from the centre.
    first: i32,
    last: i32,
    /// Whether the outline goes on to the next row: it ends on this one
    /// otherwise.
    left: bool,
}

/// The rows of [`ellipse_quadrant`], from row `ry` down.
fn ellipse_rows(rx: i32, ry: i32) -> Vec<EllipseRow> {
    let mut rows = Vec::with_capacity(ry.clamp(0, 1 << 15) as usize + 1);
    let mut first = 0;
    let mut end = None;

    ellipse_quadrant(rx, ry, |x, _, left| {
        first = end.map_or(x, |_| first);
        end = Some(x);

        if left {
            rows.push(EllipseRow {
                first,
                last: x,
                left,
            });
            end = None;
        }
    });

    if let Some(last) = end {
        rows.push(EllipseRow {
            first,
            last,
            left: false,
        });
    }

    rows
}

/// The quarter of an ellipse with radii `rx`, `ry` where `x` and `y` are
/// not negative, from `(0, ry)` towards `(rx, 0)`, by McIlroy's algorithm
/// ("Getting raster ellipses right", 1992), as FabGL draws ellipses: each
/// point, and whether the step after it moves `y` (down a row). Its sums
/// are 32-bit, and wrap, as FabGL's, so huge ellipses come out the same.
#[inline(always)]
fn ellipse_quadrant(rx: i32, ry: i32, mut f: impl FnMut(i32, i32, bool)) {
    let (a2, b2) = (rx.wrapping_mul(rx), ry.wrapping_mul(ry));

    // How far inside the ellipse a point must be to step in x alone, in
    // y alone, or (at the top) in x.
    let in_x = -(a2 / 4 + rx % 2 + b2);
    let in_y = -(b2 / 4 + ry % 2 + a2);
    let top = -(b2 / 4 + ry % 2);

    let (mut x, mut y) = (0, ry);
    // t tracks b2 * x^2 + a2 * y^2 - a2 * b2, with its steps.
    let mut t = a2.wrapping_neg().wrapping_mul(y);
    let mut dxt = 0i32;
    let mut dyt = (-2i32).wrapping_mul(a2).wrapping_mul(y);

    while y >= 0 && x <= rx {
        let step_x = |x: &mut i32, t: &mut i32, dxt: &mut i32| {
            *x += 1;
            *dxt = dxt.wrapping_add(b2.wrapping_mul(2));
            *t = t.wrapping_add(*dxt);
        };

        if t.wrapping_add(b2.wrapping_mul(x)) <= in_x || t.wrapping_add(a2.wrapping_mul(y)) <= top {
            f(x, y, false);
            step_x(&mut x, &mut t, &mut dxt);
            continue;
        }

        f(x, y, true);
        if t.wrapping_sub(a2.wrapping_mul(y)) <= in_y {
            step_x(&mut x, &mut t, &mut dxt);
        }

        y -= 1;
        dyt = dyt.wrapping_add(a2.wrapping_mul(2));
        t = t.wrapping_add(dyt);
    }
}

/// Where row `dy` (from the centre) of a sheared ellipse with radii `a`,
/// `b` (`b` not 0) and shear `shear` starts and ends, as
/// [`RustyVdp::draw_sheared_ellipse`] rounds them: `floor(c -/+ half + 0.5)`,
/// where `c = -shear * dy / b` and `half = a * sqrt(1 - dy^2 / b^2)`.
///
/// Times 2b these are `(P -/+ s) / 2b` with `P = b - 2 shear dy` and `s =
/// sqrt(4 a^2 (b^2 - dy^2))`, which are worked out exactly in integers
/// for the sizes of ellipse that fit (the ESP32 has no double-precision
/// FPU). Neither is ever exactly a whole number, so rounding in floating
/// point never lands on the other side: both ways give the same ends.
fn sheared_row_ends(a: i32, b: i32, shear: i32, dy: i32) -> (i32, i32) {
    const LIMIT: i32 = 1 << 13;
    // Most ellipses fit in 32 bits, which the ESP32 can divide.
    if (0..=LIMIT).contains(&a)
        && (1..=LIMIT).contains(&b)
        && (-LIMIT..=LIMIT).contains(&shear)
        && dy.abs() <= b
        && a * b < 1 << 15
    {
        let m4 = 4 * (a * a) as u32 * (b * b - dy * dy) as u32;
        let s_floor = m4.isqrt();
        let s_ceil = s_floor + u32::from(s_floor * s_floor != m4);
        let (p, q) = (b - 2 * shear * dy, 2 * b);

        return (
            (p - s_ceil as i32).div_euclid(q),
            (p + s_floor as i32).div_euclid(q),
        );
    }

    if (0..=LIMIT).contains(&a)
        && (1..=LIMIT).contains(&b)
        && (-LIMIT..=LIMIT).contains(&shear)
        && dy.abs() <= b
    {
        let (a, b, shear, dy) = (i64::from(a), i64::from(b), i64::from(shear), i64::from(dy));
        let m4 = (4 * a * a * (b * b - dy * dy)) as u64;
        let s_floor = m4.isqrt();
        let s_ceil = s_floor + u64::from(s_floor * s_floor != m4);
        let (p, q) = (b - 2 * shear * dy, 2 * b);

        return (
            (p - s_ceil as i64).div_euclid(q) as i32,
            (p + s_floor as i64).div_euclid(q) as i32,
        );
    }

    let (dy, b) = (f64::from(dy), f64::from(b));
    let half = f64::from(a) * (1.0 - dy * dy / (b * b)).max(0.0).sqrt();
    let c = -f64::from(shear) * dy / b;

    (
        (c - half + 0.5).floor() as i32,
        (c + half + 0.5).floor() as i32,
    )
}

/// Rows of the screen, as packed pixels, for fills to look along: the
/// framebuffer's own, if the HAL has them ([`Hal::video_packed_row`]), or
/// a copy.
struct Rows {
    /// The HAL has them.
    direct: bool,
    /// The row copied, if any, and its pixels at 8 bits each.
    y: Option<i32>,
    copy: Vec<u32>,
    /// Which pixels to fill: those that are `pixel` or (`until`) those that
    /// are not.
    pixel: u8,
    until: bool,
}

impl Rows {
    fn new<H: Hal>(vdp: &mut RustyVdp<H>, pixel: u8, until: bool) -> Self {
        Rows {
            direct: vdp.hal.video_packed_row(0).is_some(),
            y: None,
            copy: Vec::new(),
            pixel,
            until,
        }
    }

    /// Row `y`, which must be on screen: its bits per pixel, and words.
    fn row<'a, H: Hal>(&'a mut self, vdp: &'a mut RustyVdp<H>, y: i32) -> (u8, &'a [u32]) {
        if self.direct {
            let row = vdp.hal.video_packed_row(y as u16);
            return row.map_or((8, &[]), |row| (row.bpp, row.words));
        }

        if self.y != Some(y) {
            let mut pixels = vec![0; vdp.screen_rect().width() as usize];
            vdp.hal.video_read_span(0, y as u16, &mut pixels);

            self.copy.resize(packed::words(8, 0, pixels.len()).len(), 0);
            packed::write(&mut self.copy, 8, 0, &pixels);
            self.y = Some(y);
        }

        (8, &self.copy)
    }

    /// Row `y` has been painted: copy it again when next asked.
    fn forget(&mut self, y: i32) {
        if self.y == Some(y) {
            self.y = None;
        }
    }

    /// Whether the pixel at `(x, y)` is to be filled.
    fn fills<H: Hal>(&mut self, vdp: &mut RustyVdp<H>, x: i32, y: i32) -> bool {
        let (pixel, until) = (self.pixel, self.until);
        let (bpp, words) = self.row(vdp, y);
        (packed::pixel(words, bpp, x as usize) == pixel) != until
    }

    /// The first `x` from `x` to `end` on row `y` that is not to be filled
    /// (or, if not `filled`, is), or `end + 1`.
    fn right<H: Hal>(
        &mut self,
        vdp: &mut RustyVdp<H>,
        (x, y): (i32, i32),
        end: i32,
        filled: bool,
    ) -> i32 {
        if x > end {
            return x;
        }

        let (pixel, same) = (self.pixel, filled != self.until);
        let (bpp, words) = self.row(vdp, y);
        packed::scan_right(words, bpp, x as usize, end as usize, pixel, same) as i32
    }

    /// The last `x` of the run to be filled going left from `x` on row
    /// `y`, which is taken to be filled itself, to `end` at most.
    fn left<H: Hal>(&mut self, vdp: &mut RustyVdp<H>, (x, y): (i32, i32), end: i32) -> i32 {
        if x <= end {
            return x;
        }

        let (pixel, same) = (self.pixel, !self.until);
        let (bpp, words) = self.row(vdp, y);
        packed::scan_left(words, bpp, x as usize, end as usize, pixel, same) as i32
    }
}

/// [`sheared_row_ends`] row after row, for ellipses that are not too large:
/// each end is found from the one before without a division or a square
/// root.
///
/// The right end is the last `x` where `u = 2 b x - p`, with `p = b - 2 shear
/// dy`, is at most the square root of `m4 = 4 a^2 (b^2 - dy^2)`; the left
/// the last where `-u` is at least that.
struct ShearedEnds {
    dy: i32,
    m4: i32,
    /// `2 b`, `2 shear` and `4 a^2`.
    q: i32,
    turn: i32,
    a4: i32,
    /// `x` and `-u` for the left end, `x` and `u` for the right.
    left: (i32, i32),
    right: (i32, i32),
}

impl ShearedEnds {
    /// Starting at row `dy`; `None` if it could take more than 32 bits.
    fn new(a: i32, b: i32, shear: i32, dy: i32) -> Option<Self> {
        const LIMIT: i32 = 1 << 10;
        if !(0..LIMIT).contains(&a) || !(1..LIMIT).contains(&b) || a * b >= 1 << 14 {
            return None;
        }
        if shear.abs() >= LIMIT || dy.abs() > b {
            return None;
        }

        let (q, p) = (2 * b, b - 2 * shear * dy);
        let (left, right) = sheared_row_ends(a, b, shear, dy);

        Some(ShearedEnds {
            dy,
            m4: 4 * a * a * (b * b - dy * dy),
            q,
            turn: 2 * shear,
            a4: 4 * a * a,
            left: (left, p - q * left),
            right: (right, q * right - p),
        })
    }

    /// The ends of the next row down.
    #[inline(always)]
    fn below(&mut self) -> (i32, i32) {
        self.m4 -= self.a4 * (2 * self.dy + 1);
        self.dy += 1;

        let (q, m4) = (self.q, self.m4);
        // The square is less than 2^31: see `new`.
        let left_of = |u: i32| u >= 0 && u * u >= m4;
        let (mut x, mut u) = self.left;
        u -= self.turn;
        while left_of(u - q) {
            (x, u) = (x + 1, u - q);
        }
        while !left_of(u) {
            (x, u) = (x - 1, u + q);
        }
        self.left = (x, u);

        let within = |u: i32| u <= 0 || u * u <= m4;
        let (mut x, mut u) = self.right;
        u += self.turn;
        while within(u + q) {
            (x, u) = (x + 1, u + q);
        }
        while !within(u) {
            (x, u) = (x - 1, u - q);
        }
        self.right = (x, u);

        (self.left.0, self.right.0)
    }
}

/// Visit the rows of a sheared ellipse ([`RustyVdp::draw_sheared_ellipse`])
/// that are in `rows` (from its centre): `f(dy, left, right)`, with the
/// first and last pixel of the row's left and of its right side. Each side
/// is its end, and what it draws towards the ends on the rows above and
/// below; they may overlap.
fn sheared_rows(
    (a, b, shear): (i32, i32, i32),
    rows: core::ops::RangeInclusive<i32>,
    fill: bool,
    mut f: impl FnMut(i32, (i32, i32), (i32, i32)),
) {
    let (first, last) = ((*rows.start()).max(-b), (*rows.end()).min(b));
    if first > last {
        return;
    }

    // Row `dy`'s side, whose end is `end`, drawn towards `next`, that of a
    // neighbour: half the pixels between, the odd one going to the inner
    // row of the two.
    let extend = |side: &mut (i32, i32), end: i32, next: i32, inner: bool| {
        let gap = (next - end).abs();
        let n = if inner { gap / 2 } else { (gap - 1).max(0) / 2 };
        if next < end {
            side.0 = side.0.min(end - n);
        } else {
            side.1 = side.1.max(end + n);
        }
    };

    let mut above = (first > -b).then(|| sheared_row_ends(a, b, shear, first - 1));
    let mut here = sheared_row_ends(a, b, shear, first);
    let mut next = ShearedEnds::new(a, b, shear, first);

    for dy in first..=last {
        let below = (dy < b).then(|| match &mut next {
            Some(next) => next.below(),
            None => sheared_row_ends(a, b, shear, dy + 1),
        });
        let (mut left, mut right) = ((here.0, here.0), (here.1, here.1));

        // An outline leaves out the pixels between rows 0 and 1.
        if let Some(e) = above.filter(|_| fill || dy != 1) {
            extend(&mut left, here.0, e.0, dy <= 0);
            extend(&mut right, here.1, e.1, dy <= 0);
        }
        if let Some(e) = below.filter(|_| fill || dy != 0) {
            extend(&mut left, here.0, e.0, dy >= 0);
            extend(&mut right, here.1, e.1, dy >= 0);
        }

        f(dy, left, right);

        let Some(next) = below else { break };
        above = Some(here);
        here = next;
    }
}

impl<H: Hal> RustyVdp<H> {
    /// A pen for `colour` in plotting mode `paint`, clipped to `clip`.
    pub(crate) fn pen(&self, colour: Rgb222, paint: u8, clip: Rect) -> Pen {
        let mask = if self.palette.is_paletted() {
            self.palette.colours() - 1
        } else {
            0x3f
        };

        Pen {
            pixel: self.palette.pixel(colour),
            paint: paint & 7,
            mask,
            clip: clip
                .intersect(&self.screen_rect())
                .unwrap_or(Rect::new(0, 0, -1, -1)),
        }
    }

    /// The screen, to paint a shape on with `pen`. Sprites are hidden.
    #[inline]
    pub(crate) fn canvas(&mut self, pen: Pen) -> Canvas<'_, H> {
        self.hide_sprites();

        if self.hal.video_packed_row(0).is_none() {
            return Canvas {
                screen: Screen::Spans(&mut self.hal),
                pen,
                brush: pen.brush(8),
                shift: 3,
            };
        }

        let (bpp, screen) = match self.hal.video_rows() {
            Some((bpp, rows)) => (bpp, Screen::Packed(rows)),
            None => (8, Screen::Off),
        };

        Canvas {
            screen,
            pen,
            brush: pen.brush(bpp),
            shift: bpp.trailing_zeros(),
        }
    }

    /// Paint pixels `x0..=x1` (either order) of row `y`.
    pub(crate) fn paint_span(&mut self, y: i32, x0: i32, x1: i32, pen: Pen) {
        self.canvas(pen).span(y, x0.min(x1), x0.max(x1));
    }

    pub(crate) fn paint_pixel(&mut self, x: i32, y: i32, pen: Pen) {
        self.canvas(pen).pixel(x, y);
    }

    /// Paint rectangle `r` (in either corner order).
    pub(crate) fn paint_rect(&mut self, r: Rect, pen: Pen) {
        self.canvas(pen).rect(Rect::new(
            r.x1.min(r.x2),
            r.y1.min(r.y2),
            r.x1.max(r.x2),
            r.y1.max(r.y2),
        ));
    }

    /// Draw a line from `a` to `b`, without its first or last pixel if
    /// asked (see the comment below), dot-dashed if `dotted`.
    pub(crate) fn draw_line(
        &mut self,
        a: (i32, i32),
        b: (i32, i32),
        omit_first: bool,
        omit_last: bool,
        dotted: bool,
        pen: Pen,
    ) {
        let thickness = self.graphics.line.thickness;
        if thickness > 1 {
            // Thick lines are solid, and keep their end points.
            self.draw_thick_line(a, b, thickness, pen);
            return;
        }

        if dotted {
            self.draw_dotted_line(a, b, omit_first, omit_last, pen);
            return;
        }

        // As agon-vdp (FabGL), solid horizontal and vertical lines are
        // spans whose ends move one pixel inward for each point omitted,
        // first the start, then the end, toward the other (a zero-length
        // line is horizontal, and grows). A solid sloping line omitting its
        // first point is not drawn at all; one omitting only its last point
        // draws it.
        let (a, b) = if a.1 == b.1 {
            let (x1, x2) = omit_ends(a.0, b.0, omit_first, omit_last);
            ((x1, a.1), (x2, b.1))
        } else if a.0 == b.0 {
            let (y1, y2) = omit_ends(a.1, b.1, omit_first, omit_last);
            ((a.0, y1), (b.0, y2))
        } else if omit_first {
            return;
        } else {
            (a, b)
        };

        let rows = (pen.clip.y1, pen.clip.y2);
        let (mut canvas, mut batch) = (self.canvas(pen), Batch::new());
        line_rows(a, b, rows, |y, i0, i1, x, step| {
            let end = x + step * (i1 - i0);
            batch.push(&mut canvas, y, x.min(end), x.max(end));
        });
        batch.finish(&mut canvas);
    }

    /// Draw the pixels of a line that the dot-dash pattern has set. Points
    /// omitted are skipped, and use no bits of the pattern.
    fn draw_dotted_line(
        &mut self,
        a: (i32, i32),
        b: (i32, i32),
        omit_first: bool,
        omit_last: bool,
        pen: Pen,
    ) {
        let steps = (b.0 - a.0).abs().max((b.1 - a.1).abs());
        let first = i32::from(omit_first || (omit_last && steps == 0));
        let last = steps - i32::from(omit_last && steps > 0);
        if first > last {
            return;
        }

        let line = &mut self.graphics.line;
        let pattern = u64::from_be_bytes(line.pattern);
        // With no length every pixel is drawn: as one bit, set.
        let (pattern, length) = match line.length {
            0 => (!0, 1),
            n => (pattern, i32::from(n)),
        };

        // The bit that the line's point 0 has, or would.
        let start = i32::from(line.offset) % length - first + length;
        if line.length != 0 {
            line.offset = ((start + last + 1) % length) as u8;
        }

        let rows = (pen.clip.y1, pen.clip.y2);
        let mut canvas = self.canvas(pen);
        line_rows(a, b, rows, |y, i0, i1, x, step| {
            let (from, to) = (i0.max(first), i1.min(last));
            let mut x = x + step * (from - i0);
            let mut bit = (start + from) % length;

            for _ in from..=to {
                if pattern << bit >> 63 != 0 {
                    canvas.pixel(x, y);
                }

                x += step;
                bit += 1;
                if bit == length {
                    bit = 0;
                }
            }
        });
    }

    /// Fill the polygon with corners `points` (in order), as FabGL: row
    /// `y` is filled where it crosses an edge running over `ymin < y <=
    /// ymax`, between pairs of crossings (even-odd), from the pixel at or
    /// right of the first crossing to the one left of the second.
    pub(crate) fn fill_polygon(&mut self, points: &[(i32, i32)], pen: Pen) {
        if points.len() < 3 {
            return;
        }

        // Few points, as nearly all shapes have, need no allocation.
        let mut few = [Edge::default(); 4];
        let mut many = Vec::new();
        let ends = points.iter().zip(points.iter().cycle().skip(1));
        let all = ends.filter_map(|(&a, &b)| Edge::new(a, b));

        let edges: &mut [Edge] = if points.len() <= few.len() {
            let mut n = 0;
            for edge in all {
                few[n] = edge;
                n += 1;
            }
            &mut few[..n]
        } else {
            many.extend(all);
            &mut many
        };

        let Some(top) = edges.iter().map(|e| e.first).min() else {
            return;
        };
        let (top, bottom) = (top.max(pen.clip.y1), pen.clip.y2);

        let mut canvas = self.canvas(pen);
        let (mut few, mut many) = ([0; 8], Vec::new());
        let crossings: &mut [i32] = if edges.len() <= few.len() {
            &mut few
        } else {
            many.resize(edges.len(), 0);
            &mut many
        };
        let mut spans = [(0, -1); Batch::SIZE];
        let mut y = top;

        while y <= bottom {
            // The edges on this row, moved to the front, and the last row
            // that has the same ones.
            let (mut n, mut last) = (0, bottom);
            for i in 0..edges.len() {
                let e = &mut edges[i];
                if e.first > y {
                    last = last.min(e.first - 1);
                } else if e.last >= y {
                    last = last.min(e.last);
                    if y == e.first || y == top {
                        e.start(y);
                    }

                    edges.swap(n, i);
                    n += 1;
                }
            }

            if let [a, b] = &mut edges[..n] {
                let mut from = y;
                while from <= last {
                    let n = (last - from + 1).min(Batch::SIZE as i32);
                    let spans = &mut spans[..n as usize];

                    // An edge at a time: there is little to keep track of.
                    let mut at = a.at;
                    for span in spans.iter_mut() {
                        span.0 = at.value;
                        at.up();
                    }
                    a.at = at;

                    let mut at = b.at;
                    for span in spans.iter_mut() {
                        let (x, other) = (at.value, span.0);
                        *span = (x.min(other), x.max(other) - 1);
                        at.up();
                    }
                    b.at = at;

                    canvas.spans(from, spans);
                    from += n;
                }
            } else if n > 0 {
                for y in y..=last {
                    // In order: they mostly are, from the row before.
                    for (i, e) in edges[..n].iter_mut().enumerate() {
                        let x = e.at.value;
                        e.at.up();

                        let mut to = i;
                        while to > 0 && crossings[to - 1] > x {
                            crossings[to] = crossings[to - 1];
                            to -= 1;
                        }
                        crossings[to] = x;
                    }

                    let (pairs, _) = crossings[..n].as_chunks::<2>();
                    for &[x0, x1] in pairs {
                        canvas.span(y, x0, x1 - 1);
                    }
                }
            }

            y = last + 1;
        }
    }

    /// Draw a thick line from `a` to `b`: the quadrilateral on either side
    /// of it, half the thickness out (rounded to whole pixels as an offset,
    /// so odd thicknesses come out one wider), filled. Zero-length thick
    /// lines draw nothing.
    fn draw_thick_line(&mut self, a: (i32, i32), b: (i32, i32), thickness: u8, pen: Pen) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        if (dx, dy) == (0, 0) {
            return;
        }

        let (ox, oy) = (
            thick_offset(-dy, (dx, dy), thickness),
            thick_offset(dx, (dx, dy), thickness),
        );

        self.fill_polygon(
            &[
                (a.0 + ox, a.1 + oy),
                (b.0 + ox, b.1 + oy),
                (b.0 - ox, b.1 - oy),
                (a.0 - ox, a.1 - oy),
            ],
            pen,
        );
    }

    /// Draw a circle (an axis-aligned ellipse) `w` x `h` pixels about
    /// `(cx, cy)`, as FabGL's `drawEllipse`/`fillEllipse`, with radii
    /// `w / 2`, `h / 2` ([`ellipse_quadrant`]). An outline plots all four
    /// mirror images of each point, so in XOR the points on the axes
    /// cancel. A fill paints a row, once, as each step leaves it, as wide as
    /// the quadrant is there; one with no height is a row 2 pixels wider
    /// than its width (so a zero-sized one is 2 pixels).
    pub(crate) fn draw_circle(&mut self, cx: i32, cy: i32, w: i32, h: i32, fill: bool, pen: Pen) {
        let (rx, ry) = (w / 2, h / 2);
        let rows = ellipse_rows(rx, ry);
        let mut canvas = self.canvas(pen);

        // The rows go from `ry` down to 0 or more: the top half as it comes,
        // then the bottom half backwards.
        let up = |i: usize| ry - i as i32;
        let mut batch = Batch::new();

        if !fill {
            // Its left side, then its right.
            for side in [-1, 1] {
                let mut paint = |y, row: &EllipseRow| {
                    let (a, b) = (cx + side * row.first, cx + side * row.last);
                    batch.push(&mut canvas, y, a.min(b), a.max(b));
                };

                for (i, row) in rows.iter().enumerate() {
                    paint(cy - up(i), row);
                }
                for (i, row) in rows.iter().enumerate().rev() {
                    paint(cy + up(i), row);
                }
            }

            batch.finish(&mut canvas);
            return;
        }

        let filled = |&(_, row): &(usize, &EllipseRow)| row.left;
        for (i, row) in rows.iter().enumerate().filter(filled) {
            batch.push(&mut canvas, cy - up(i), cx - row.last, cx + row.last);
        }
        for (i, row) in rows.iter().enumerate().rev().filter(filled) {
            if up(i) != 0 {
                batch.push(&mut canvas, cy + up(i), cx - row.last, cx + row.last);
            }
        }
        batch.finish(&mut canvas);

        if ry == 0 {
            canvas.span(cy, cx - rx, cx + rx + 1);
        }
    }

    /// Draw a sheared ellipse about `(cx, cy)` with horizontal radius `a`,
    /// vertical radius `b`, its top `shear` pixels right of the centre and
    /// its bottom as far left (agon-vdp's PLOT `&C0`, `&C8`).
    ///
    /// Each row's ends are where the ellipse crosses it, rounded; where a
    /// row's end is more than a pixel from the next row's, the pixels
    /// between are drawn, the half nearer it on the row nearer the centre
    /// row. An outline (whose pixels are each drawn once) leaves out those
    /// between the centre row and the one below. A fill paints each row
    /// between its outermost pixels. With no height it is a line.
    pub(crate) fn draw_sheared_ellipse(
        &mut self,
        (cx, cy): (i32, i32),
        a: i32,
        b: i32,
        shear: i32,
        fill: bool,
        pen: Pen,
    ) {
        if b == 0 {
            self.paint_span(cy, cx - a, cx + a, pen);
            return;
        }

        // Only the rows that show.
        let rows = pen.clip.y1 - cy..=pen.clip.y2 - cy;
        let mut canvas = self.canvas(pen);
        let (mut lefts, mut rights) = (Batch::new(), Batch::new());
        sheared_rows((a, b, shear), rows, fill, |dy, left, right| {
            let y = cy + dy;
            let (first, last) = (left.0.min(right.0), left.1.max(right.1));

            // The sides run into each other, or the row is filled: paint
            // each pixel once.
            if fill || (left.1 + 1 >= right.0 && right.1 + 1 >= left.0) {
                lefts.push(&mut canvas, y, cx + first, cx + last);
            } else {
                lefts.push(&mut canvas, y, cx + left.0, cx + left.1);
                rights.push(&mut canvas, y, cx + right.0, cx + right.1);
            }
        });

        lefts.finish(&mut canvas);
        rights.finish(&mut canvas);
    }

    /// Fill along row `y` from `x` (clipped to the pen's rectangle): right,
    /// and left if `left`, over pixels that are `pixel` or (`until`) up to
    /// one that is. A span of one pixel is not drawn. Returns where the
    /// graphics cursor goes: the right end, or just past where the scan
    /// stopped (as vdp-gl, after Acorn).
    pub(crate) fn fill_row_scan(
        &mut self,
        (x, y): (i32, i32),
        pixel: u8,
        until: bool,
        left: bool,
        pen: Pen,
    ) -> (i32, i32) {
        let clip = pen.clip;
        if y < clip.y1 || y > clip.y2 {
            return (x, y);
        }

        self.hide_sprites();
        let mut rows = Rows::new(self, pixel, until);

        let start = x.clamp(clip.x1, clip.x2);
        let x2 = rows.right(self, (start, y), clip.x2, true) - 1;
        let x1 = if left {
            rows.left(self, (start, y), clip.x1)
        } else {
            start
        };

        if x1 < x2 {
            self.paint_span(y, x1, x2, pen);
            (x2, y)
        } else {
            (if left { x2 + 1 } else { x2 }, y)
        }
    }

    /// Flood fill from `(x, y)` over pixels that are `pixel` or (`until`)
    /// are not, within the pen's rectangle: vdp-gl's scanline span fill,
    /// so that non-set plotting modes come out the same.
    pub(crate) fn flood_fill(&mut self, (x, y): (i32, i32), pixel: u8, until: bool, pen: Pen) {
        let clip = pen.clip;
        if x < clip.x1 || x > clip.x2 || y < clip.y1 || y > clip.y2 || pen.paint == PAINT_NOOP {
            return;
        }

        self.hide_sprites();
        let mut rows = Rows::new(self, pixel, until);
        if !rows.fills(self, x, y) {
            return;
        }

        let left = rows.left(self, (x, y), clip.x1);
        let right = rows.right(self, (x, y), clip.x2, true) - 1;

        self.paint_span(y, left, right, pen);
        rows.forget(y);

        // Rows to scan: x range, row, the direction it was reached in,
        // and whether to keep within the range on the left or right.
        struct Span {
            x1: i32,
            x2: i32,
            y: i32,
            dy: i32,
            bound_left: bool,
            bound_right: bool,
        }

        let span = |x1, x2, y, dy| Span {
            x1,
            x2,
            y,
            dy,
            bound_left: false,
            bound_right: false,
        };

        let mut stack = vec![span(left, right, y + 1, 1), span(left, right, y - 1, -1)];

        // A cap, for plotting modes that leave pixels fillable.
        let max = (clip.width() as i64) * (clip.height() as i64) + 1;
        let mut iterations = 0i64;

        while let Some(s) = stack.pop() {
            iterations += 1;
            if iterations > max {
                break;
            }

            let y = s.y;
            if y < clip.y1 || y > clip.y2 {
                continue;
            }

            let ext_left = if s.bound_left { s.x1 } else { clip.x1 };
            let ext_right = if s.bound_right { s.x2 } else { clip.x2 };

            let mut span_left = s.x1;
            if rows.fills(self, s.x1, y) {
                span_left = rows.left(self, (s.x1, y), ext_left);
            }

            let mut cursor = s.x1;
            let mut first = true;
            while cursor <= s.x2 {
                cursor = rows.right(self, (cursor, y), ext_right, true);

                if cursor > span_left {
                    let span_right = cursor - 1;
                    self.paint_span(y, span_left, span_right, pen);
                    rows.forget(y);
                    stack.push(span(span_left, span_right, y + s.dy, s.dy));

                    if span_right > s.x2 {
                        // Overhanging right: back the way it came.
                        stack.push(Span {
                            bound_left: true,
                            ..span(s.x2 + 1, span_right, y - s.dy, -s.dy)
                        });
                    }

                    if first && span_left < s.x1 {
                        stack.push(Span {
                            bound_right: true,
                            ..span(span_left, s.x1 - 1, y - s.dy, -s.dy)
                        });
                    }
                }

                cursor += 1;
                if cursor <= s.x2 {
                    cursor = rows.right(self, (cursor, y), s.x2, false);
                }

                span_left = cursor;
                first = false;
            }
        }
    }

    /// PLOT `&B8`: copy (or, for `mode` 1 and 5, move) the rectangle with
    /// corners `p2` and `p3`, inclusive, so that its bottom left corner is
    /// at `p1`; as agon-vdp. The source is cut to the screen without moving
    /// the destination, which is clipped to `clip` (the graphics viewport).
    /// A move then clears the source to `bg`, except where the destination
    /// covers it; agon-vdp clips those clears only to the screen.
    pub(crate) fn copy_move(
        &mut self,
        (p1, p2, p3): ((i32, i32), (i32, i32), (i32, i32)),
        mode: u8,
        clip: Rect,
        bg: Rgb222,
    ) {
        let (w, h) = ((p3.0 - p2.0).abs(), (p3.1 - p2.1).abs());
        let (sx, sy) = (p3.0.min(p2.0), p3.1.min(p2.1));
        let (dx, dy) = (p1.0, p1.1 - h);
        let source = Rect::new(sx, sy, sx + w, sy + h);
        let screen = self.screen_rect();
        self.hide_sprites();

        if let Some(src) = source.intersect(&screen) {
            // The part of the source on screen lands at (dx, dy); of that,
            // what is in the clip and on screen is copied (the HAL copies
            // overlapping rectangles as if it read all first).
            let dest = Rect::new(dx, dy, dx + src.width() - 1, dy + src.height() - 1);
            if let Some(d) = dest.intersect(&clip).and_then(|d| d.intersect(&screen)) {
                self.hal.video_copy_rect(
                    (src.x1 + d.x1 - dx) as u16,
                    (src.y1 + d.y1 - dy) as u16,
                    d.width() as u16,
                    d.height() as u16,
                    d.x1 as u16,
                    d.y1 as u16,
                );
            }
        }

        if mode != 1 && mode != 5 {
            return;
        }

        let clear = |vdp: &Self, clip: Rect| vdp.pen(bg, PAINT_SET, clip);
        let dest = Rect::new(dx, dy, dx + w, dy + h);
        let Some(i) = source.intersect(&dest) else {
            let pen = clear(self, clip);
            self.paint_rect(source, pen);
            return;
        };

        let (s, mut parts) = (source, Vec::with_capacity(4));
        if i.x1 > s.x1 {
            parts.push(Rect::new(s.x1, s.y1, i.x1 - 1, s.y2));
        }
        if i.x2 < s.x2 {
            parts.push(Rect::new(i.x2 + 1, s.y1, s.x2, s.y2));
        }
        if i.y1 > s.y1 {
            parts.push(Rect::new(s.x1, s.y1, s.x2, i.y1 - 1));
        }
        if i.y2 < s.y2 {
            parts.push(Rect::new(s.x1, i.y2 + 1, s.x2, s.y2));
        }

        for part in parts {
            let pen = clear(self, part);
            self.paint_rect(source, pen);

            // agon-vdp leaves the clipping rectangle at the last part.
            self.text.clip = part;
        }
    }

    /// The pixel value at `(x, y)`, if it is on screen.
    pub(crate) fn read_pixel(&mut self, x: i32, y: i32) -> Option<u8> {
        let s = self.screen_rect();
        if x < s.x1 || x > s.x2 || y < s.y1 || y > s.y2 {
            return None;
        }

        let mut p = [0];
        self.hal.video_read_span(x as u16, y as u16, &mut p);
        Some(p[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestHal, booted_vdp};

    /// Every point of a line, dividing at each step.
    fn line_points_reference(a: (i32, i32), b: (i32, i32)) -> Vec<(i32, i32)> {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let steps = dx.abs().max(dy.abs());

        let minor = |i: i32, d: i32| {
            if steps == 0 {
                return 0;
            }
            let n = 2 * i64::from(i) * i64::from(d.abs()) + i64::from(steps) - 1;
            (n / (2 * i64::from(steps))) as i32 * d.signum()
        };

        (0..=steps)
            .map(|i| {
                if dx.abs() >= dy.abs() {
                    (a.0 + i * dx.signum(), a.1 + minor(i, dy))
                } else {
                    (a.0 + minor(i, dx), a.1 + i * dy.signum())
                }
            })
            .collect()
    }

    const CLIP: Rect = Rect {
        x1: 20,
        y1: 30,
        x2: 290,
        y2: 200,
    };

    /// What `points` paint in XOR on the screen, clipped to [`CLIP`].
    fn xored(points: impl IntoIterator<Item = (i32, i32)>) -> Vec<bool> {
        let mut screen = vec![false; 320 * 240];
        for (x, y) in points {
            if (CLIP.x1..=CLIP.x2).contains(&x) && (CLIP.y1..=CLIP.y2).contains(&y) {
                screen[(y * 320 + x) as usize] ^= true;
            }
        }
        screen
    }

    /// Check what `draw` draws, in XOR so that each pixel counts as often as
    /// it is painted, against `points`.
    fn check(
        vdp: &mut RustyVdp<TestHal>,
        what: &str,
        points: impl IntoIterator<Item = (i32, i32)>,
        draw: impl Fn(&mut RustyVdp<TestHal>, Pen),
    ) {
        let pen = Pen {
            pixel: 0x3f,
            paint: PAINT_XOR,
            mask: 0x3f,
            clip: CLIP,
        };

        draw(vdp, pen);
        let mut got = Vec::with_capacity(320 * 240);
        for y in 0..240 {
            let row = vdp.hal.video_packed_row(y).unwrap();
            got.extend((0..320).map(|x| packed::pixel(row.words, row.bpp, x) != 0));
        }

        let want = xored(points);
        let wrong = (0..want.len()).find(|&i| want[i] != got[i]);
        assert_eq!(wrong.map(|i| (i % 320, i / 320)), None, "{what}");

        // The screen is clear again for the next.
        draw(vdp, pen);
    }

    /// Points on and off the screen.
    fn some_points(n: usize) -> impl Iterator<Item = (i32, i32)> {
        let mut seed = 12345u32;
        core::iter::repeat_with(move || {
            let mut next = |range: u32| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 12) % range
            };
            (next(420) as i32 - 50, next(340) as i32 - 50)
        })
        .take(n)
    }

    #[test]
    fn line_rows_match_every_point() {
        let mut lines = vec![((5, 5), (5, 5))];
        for dx in -40..=40 {
            for dy in -40..=40 {
                lines.push(((7, -3), (7 + dx, -3 + dy)));
            }
        }
        lines.push(((-30000, 20000), (30000, -20000)));
        lines.push(((0, 0), (1, 32000)));
        lines.push(((32767, -32768), (-32768, 32767)));

        for (a, b) in lines {
            for (top, bottom) in [(-40000, 40000), (-9, 4), (2, 2)] {
                let mut got = Vec::new();
                let mut count = 0;
                let mut last = top - 1;
                line_rows(a, b, (top, bottom), |y, i0, i1, x, step| {
                    assert!(y > last && i0 <= i1);
                    last = y;
                    for i in i0..=i1 {
                        got.push((i, (x + step * (i - i0), y)));
                    }
                    count += 1;
                });
                got.sort_unstable();

                let want: Vec<_> = (0..)
                    .zip(line_points_reference(a, b))
                    .filter(|(_, p)| (top..=bottom).contains(&p.1))
                    .collect();
                assert!(got == want, "{a:?} -> {b:?}, rows {top}..={bottom}");
            }
        }
    }

    #[test]
    fn lines_match_their_points() {
        let vdp = &mut booted_vdp(&[]);
        let ends: Vec<_> = some_points(800).collect();

        for (n, ends) in ends.chunks_exact(2).enumerate() {
            let (a, mut b) = (ends[0], ends[1]);
            match n % 8 {
                0 => b.0 = a.0,
                1 => b.1 = a.1,
                2 => b = a,
                _ => {}
            }

            let (omit_first, omit_last) = (n & 16 != 0, n & 32 != 0);
            let mut style = LineStyle::default();
            style.set_pattern([0xA7, 0x31, 0xFF, 0x00, 0x5A, 0x93, 0x0F, 0xE1]);
            style.set_pattern_length([1, 5, 8, 13, 64, 33][n % 6]);
            if n % 11 == 0 {
                // Solid.
                style.set_pattern_length(0);
            }
            style.offset = (n % 64) as u8;

            let mut after = style;
            let points: Vec<_> = line_points_reference(a, b)
                .into_iter()
                .filter(|&p| {
                    let skip = (p == a && omit_first) || (p == b && omit_last);
                    !skip && after.next_dot()
                })
                .collect();

            let what = format!("{a:?} -> {b:?}, {style:?}, omit {omit_first} {omit_last}");
            check(vdp, &what, points, |v, pen| {
                v.graphics.line = style;
                v.draw_line(a, b, omit_first, omit_last, true, pen);
            });

            let steps = (a.0 - b.0).abs().max((a.1 - b.1).abs());
            let drawn = steps + 1 > i32::from(omit_first) + i32::from(omit_last) || steps > 0;
            if drawn && !(steps == 0 && (omit_first || omit_last)) {
                assert_eq!(vdp.graphics.line.offset, after.offset, "{what}");
            }

            vdp.graphics.line = LineStyle::default();
            check(vdp, &what, line_points_reference(a, b), |v, pen| {
                v.draw_line(a, b, false, false, false, pen);
            });
        }
    }

    /// The rows of a filled polygon, dividing for every edge on every row.
    fn polygon_reference(points: &[(i32, i32)]) -> Vec<(i32, i32)> {
        let mut pixels = Vec::new();
        for y in CLIP.y1..=CLIP.y2 {
            let mut crossings = Vec::new();
            for (i, &(x0, y0)) in points.iter().enumerate() {
                let (x1, y1) = points[(i + 1) % points.len()];
                if y0 == y1 || y <= y0.min(y1) || y > y0.max(y1) {
                    continue;
                }

                // ceil(x0 + (x1 - x0) * (y - y0) / (y1 - y0)).
                let (num, den) = (i64::from(x1 - x0) * i64::from(y - y0), i64::from(y1 - y0));
                let (num, den) = if den < 0 { (-num, -den) } else { (num, den) };
                crossings
                    .push(x0 + num.div_euclid(den) as i32 + i32::from(num.rem_euclid(den) != 0));
            }

            crossings.sort_unstable();
            for pair in crossings.chunks(2) {
                pixels.extend((pair[0].max(-9)..pair[1].min(400)).map(|x| (x, y)));
            }
        }
        pixels
    }

    #[test]
    fn polygons_match_dividing_at_every_row() {
        let vdp = &mut booted_vdp(&[]);

        for n in [3, 4, 5, 8] {
            let points: Vec<_> = some_points(n * 150).collect();
            for (i, points) in points.chunks_exact(n).enumerate() {
                let mut points = points.to_vec();
                match i % 5 {
                    0 => points[1].1 = points[0].1,
                    1 => points[2] = points[0],
                    2 => points[0] = (points[0].0 * 90, points[0].1 * 80),
                    _ => {}
                }

                check(
                    vdp,
                    &format!("{points:?}"),
                    polygon_reference(&points),
                    |v, pen| v.fill_polygon(&points, pen),
                );
            }
        }
    }

    #[test]
    fn thick_line_offsets_match_floating_point() {
        for dx in -90..=90 {
            for dy in (-90..=90).chain([-3000, 20001]) {
                if (dx, dy) == (0, 0) {
                    continue;
                }

                let len = f64::from(dx).hypot(f64::from(dy));
                for thickness in [2, 3, 4, 5, 10, 13, 255] {
                    let half = f64::from(thickness) / 2.0;
                    for d in [-dy, dx] {
                        assert_eq!(
                            thick_offset(d, (dx, dy), thickness),
                            (f64::from(d) / len * half).round() as i32,
                            "{d} of {dx}, {dy}, {thickness}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn circles_match_every_point() {
        let vdp = &mut booted_vdp(&[]);
        let sizes = (0..70).map(|w| (w, w)).chain([
            (9, 4),
            (4, 9),
            (1, 30),
            (30, 1),
            (0, 7),
            (7, 0),
            (200, 90),
            (500, 300),
            (301, 77),
        ]);

        for (w, h) in sizes {
            let (cx, cy) = (150, 100);
            let (rx, ry) = (w / 2, h / 2);
            let mut quadrant = Vec::new();
            ellipse_quadrant(rx, ry, |x, y, left| quadrant.push((x, y, left)));

            let outline = [(-1, -1), (-1, 1), (1, -1), (1, 1)]
                .into_iter()
                .flat_map(|(sx, sy)| quadrant.iter().map(move |p| (cx + sx * p.0, cy + sy * p.1)));
            check(vdp, &format!("outline {w} x {h}"), outline, |v, pen| {
                v.draw_circle(cx, cy, w, h, false, pen);
            });

            let mut fill = Vec::new();
            for &(x, y, _) in quadrant.iter().filter(|p| p.2) {
                fill.extend((cx - x..=cx + x).map(|x| (x, cy - y)));
                if y != 0 {
                    fill.extend((cx - x..=cx + x).map(|x| (x, cy + y)));
                }
            }
            if ry == 0 {
                fill.extend((cx - rx..=cx + rx + 1).map(|x| (x, cy)));
            }
            check(vdp, &format!("filled {w} x {h}"), fill, |v, pen| {
                v.draw_circle(cx, cy, w, h, true, pen);
            });
        }
    }

    #[test]
    fn brushes_match_pens() {
        for bpp in [1u8, 2, 4, 8] {
            let mask = if bpp == 8 { 0x3f } else { (1u8 << bpp) - 1 };
            for paint in 0..8 {
                for pixel in 0..=mask {
                    let pen = Pen {
                        pixel,
                        paint,
                        mask,
                        clip: CLIP,
                    };
                    let brush = pen.brush(bpp);

                    for old in 0..=mask {
                        let mut words = vec![0; 2 * usize::from(bpp)];
                        packed::fill(&mut words, bpp, 0, 64, old);

                        for (x0, x1) in [(3, 3), (1, 30), (31, 32), (0, 63), (5, 61)] {
                            let mut words = words.clone();
                            let shift = bpp.trailing_zeros();
                            packed::paint(&mut words, shift, x0, x1, brush);

                            for x in 0..64 {
                                let painted = (x0..=x1).contains(&x);
                                let want = if painted { pen.apply(old) } else { old };
                                assert_eq!(
                                    packed::pixel(&words, bpp, x),
                                    want,
                                    "{pen:?} at {bpp} bpp over {old}: {x} of {x0}..={x1}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sheared_ends_step_to_the_next_row() {
        let mut cases = 0;
        for a in (0..=66).step_by(3).chain([160, 1023]) {
            for b in (1..=66).step_by(5).chain([102, 409, 1023]) {
                for shear in (-70..=70).step_by(7).chain([-1023, 319, 1023]) {
                    let Some(mut ends) = ShearedEnds::new(a, b, shear, -b) else {
                        continue;
                    };
                    for dy in -b + 1..=b {
                        assert_eq!(
                            ends.below(),
                            sheared_row_ends(a, b, shear, dy),
                            "a {a} b {b} shear {shear} dy {dy}"
                        );
                        cases += 1;
                    }
                }
            }
        }

        assert!(cases > 100_000);
    }

    #[test]
    fn sheared_row_ends_match_floating_point() {
        let float = |a: i32, b: i32, shear: i32, dy: i32| {
            let (dy, b) = (f64::from(dy), f64::from(b));
            let half = f64::from(a) * (1.0 - dy * dy / (b * b)).max(0.0).sqrt();
            let c = -f64::from(shear) * dy / b;
            (
                (c - half + 0.5).floor() as i32,
                (c + half + 0.5).floor() as i32,
            )
        };

        let mut cases = 0;
        for a in (0..=70).chain([255, 640, 1279, 8191]) {
            for b in (1..=70).chain([255, 480, 1023, 8192]) {
                for shear in (-70..=70).step_by(7).chain([-1000, 999]) {
                    for dy in (-b..=b).step_by((b as usize / 40).max(1)) {
                        assert_eq!(
                            sheared_row_ends(a, b, shear, dy),
                            float(a, b, shear, dy),
                            "a {a} b {b} shear {shear} dy {dy}"
                        );
                        cases += 1;
                    }
                }
            }
        }

        assert!(cases > 1_000_000);
    }

    /// The rows of a sheared ellipse, from every pixel of its outline (or
    /// what a fill's rows must reach): `(dy, xs)`, `xs` in order.
    fn sheared_rows_reference(a: i32, b: i32, shear: i32, fill: bool) -> Vec<(i32, Vec<i32>)> {
        let ends = |dy| sheared_row_ends(a, b, shear, dy);
        let mut points = Vec::new();

        for dy in -b..=b {
            let (l, r) = ends(dy);
            points.extend([(dy, l), (dy, r)]);
        }

        for dy in (-b..b).filter(|&dy| fill || dy != 0) {
            let (inner, outer) = if dy < 0 { (dy + 1, dy) } else { (dy, dy + 1) };
            let (i, o) = (ends(inner), ends(outer));
            for (ei, eo) in [(i.0, o.0), (i.1, o.1)] {
                let gap = (eo - ei).abs();
                for n in 1..gap {
                    let y = if n <= gap / 2 { inner } else { outer };
                    points.push((y, ei + (eo - ei).signum() * n));
                }
            }
        }

        points.sort_unstable();
        points.dedup();

        (-b..=b)
            .map(|dy| {
                let xs: Vec<i32> = points.iter().filter(|p| p.0 == dy).map(|p| p.1).collect();
                if fill {
                    (dy, (xs[0]..=xs[xs.len() - 1]).collect())
                } else {
                    (dy, xs)
                }
            })
            .collect()
    }

    #[test]
    fn sheared_rows_match_every_outline_point() {
        for a in [0, 1, 2, 3, 7, 20, 33, 64] {
            for b in [1, 2, 3, 4, 9, 20, 41] {
                for shear in [0, 1, -1, 2, 5, -13, 40, -64, 150] {
                    for fill in [false, true] {
                        let mut got = Vec::new();
                        sheared_rows((a, b, shear), -1000..=1000, fill, |dy, l, r| {
                            let mut xs: Vec<i32> = if fill {
                                (l.0.min(r.0)..=l.1.max(r.1)).collect()
                            } else {
                                (l.0..=l.1).chain(r.0..=r.1).collect()
                            };
                            xs.sort_unstable();
                            xs.dedup();
                            got.push((dy, xs));
                        });

                        let want = sheared_rows_reference(a, b, shear, fill);
                        assert_eq!(got, want, "a {a} b {b} shear {shear} fill {fill}");

                        // Cut short, the rows left are the same.
                        let mut part = Vec::new();
                        sheared_rows((a, b, shear), -2..=1, fill, |dy, l, r| {
                            part.push((dy, l, r))
                        });
                        let mut all = Vec::new();
                        sheared_rows((a, b, shear), -b..=b, fill, |dy, l, r| all.push((dy, l, r)));
                        all.retain(|r| (-2..=1).contains(&r.0));
                        assert_eq!(part, all);
                    }
                }
            }
        }
    }

    #[test]
    fn ellipse_quadrants() {
        let points = |rx, ry| -> Vec<(i32, i32)> {
            let mut points = Vec::new();
            ellipse_quadrant(rx, ry, |x, y, _| points.push((x, y)));
            points
        };

        // As agon-vdp: radius 4 has a corner where the regions meet, 5
        // steps diagonally.
        assert_eq!(
            points(4, 4),
            [(0, 4), (1, 4), (2, 3), (3, 3), (3, 2), (4, 1), (4, 0)]
        );

        assert_eq!(
            points(5, 5),
            [
                (0, 5),
                (1, 5),
                (2, 5),
                (3, 4),
                (4, 3),
                (5, 2),
                (5, 1),
                (5, 0)
            ]
        );

        // An odd width: (3, 1) is on it (checked in the emulator).
        assert!(points(3, 2).contains(&(3, 1)));
        assert_eq!(points(0, 0), [(0, 0)]);
        assert_eq!(points(1, 1), [(0, 1), (1, 0)]);
    }

    #[test]
    fn plotting_modes() {
        let pen = |paint| Pen {
            pixel: 0b0110,
            paint,
            mask: 0x0f,
            clip: Rect::new(0, 0, 0, 0),
        };

        let old = 0b1010;
        assert_eq!(pen(PAINT_SET).apply(old), 0b0110);
        assert_eq!(pen(PAINT_OR).apply(old), 0b1110);
        assert_eq!(pen(PAINT_AND).apply(old), 0b0010);
        assert_eq!(pen(PAINT_XOR).apply(old), 0b1100);
        assert_eq!(pen(PAINT_INVERT).apply(old), 0b0101);
        assert_eq!(pen(PAINT_NOOP).apply(old), 0b1010);
        assert_eq!(pen(PAINT_AND_NOT).apply(old), 0b1000);
        assert_eq!(pen(PAINT_OR_NOT).apply(old), 0b1011);
    }
}
