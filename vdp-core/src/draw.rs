//! Rasterising: painting pixels and spans in the GCOL plotting modes,
//! clipped to a rectangle. Shapes are drawn as horizontal spans and single
//! pixels through [`RustyVdp::paint_span`].
//!
//! FabGL (which agon-vdp draws with) is GPL, so the shapes here are
//! written independently, and matched to agon-vdp's output in
//! flexe-agon-emulator (`make emu-graphics`).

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

    /// Whether painting needs what is on screen.
    fn reads(self) -> bool {
        matches!(
            self.paint,
            PAINT_OR | PAINT_AND | PAINT_AND_NOT | PAINT_OR_NOT
        )
    }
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

/// The pixels of a line from `a` to `b`, in order: one per step along
/// the longer axis, the other axis rounded to nearest, half-way toward
/// `a` (as FabGL).
pub(crate) fn line_points(a: (i32, i32), b: (i32, i32)) -> LinePoints {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let x_major = dx.abs() >= dy.abs();
    let (major, minor) = if x_major { (dx, dy) } else { (dy, dx) };
    let steps = major.abs();

    LinePoints {
        p: a,
        left: steps + 1,
        x_major,
        major_step: major.signum(),
        minor_step: minor.signum(),
        // Step i is offset (2 i |minor| + steps - 1) / (2 steps) along the
        // minor axis, rounded down: kept as a remainder, without dividing.
        rem: steps - 1,
        inc: 2 * minor.abs(),
        den: 2 * steps,
    }
}

/// The points of [`line_points`].
pub(crate) struct LinePoints {
    p: (i32, i32),
    left: i32,
    x_major: bool,
    major_step: i32,
    minor_step: i32,
    rem: i32,
    inc: i32,
    den: i32,
}

impl Iterator for LinePoints {
    type Item = (i32, i32);

    #[inline]
    fn next(&mut self) -> Option<(i32, i32)> {
        if self.left == 0 {
            return None;
        }

        self.left -= 1;
        let p = self.p;

        // inc <= den, so the minor offset grows by at most one a step.
        self.rem += self.inc;
        let minor = if self.rem >= self.den {
            self.rem -= self.den;
            self.minor_step
        } else {
            0
        };

        if self.x_major {
            self.p = (p.0 + self.major_step, p.1 + minor);
        } else {
            self.p = (p.0 + minor, p.1 + self.major_step);
        }

        Some(p)
    }
}

/// The quarter of an ellipse with radii `rx`, `ry` where `x` and `y` are
/// not negative, from `(0, ry)` towards `(rx, 0)`, by McIlroy's algorithm
/// ("Getting raster ellipses right", 1992), as FabGL draws ellipses: each
/// point, and whether the step after it moves `y` (down a row). Its sums
/// are 32-bit, and wrap, as FabGL's, so huge ellipses come out the same.
fn ellipse_quadrant(rx: i32, ry: i32) -> Vec<(i32, i32, bool)> {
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
    let mut points = Vec::new();

    while y >= 0 && x <= rx {
        let step_x = |x: &mut i32, t: &mut i32, dxt: &mut i32| {
            *x += 1;
            *dxt = dxt.wrapping_add(b2.wrapping_mul(2));
            *t = t.wrapping_add(*dxt);
        };

        if t.wrapping_add(b2.wrapping_mul(x)) <= in_x || t.wrapping_add(a2.wrapping_mul(y)) <= top {
            points.push((x, y, false));
            step_x(&mut x, &mut t, &mut dxt);
            continue;
        }

        points.push((x, y, true));
        if t.wrapping_sub(a2.wrapping_mul(y)) <= in_y {
            step_x(&mut x, &mut t, &mut dxt);
        }

        y -= 1;
        dyt = dyt.wrapping_add(a2.wrapping_mul(2));
        t = t.wrapping_add(dyt);
    }

    points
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

    let ends = |dy: i32| (dy.abs() <= b).then(|| sheared_row_ends(a, b, shear, dy));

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

    let mut above = ends(first - 1);
    let mut here = sheared_row_ends(a, b, shear, first);

    for dy in first..=last {
        let below = ends(dy + 1);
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

    /// Paint pixels `x0..=x1` (either order) of row `y`.
    pub(crate) fn paint_span(&mut self, y: i32, x0: i32, x1: i32, pen: Pen) {
        let c = pen.clip;
        if y < c.y1 || y > c.y2 || pen.paint == PAINT_NOOP {
            return;
        }

        let (x0, x1) = (x0.min(x1).max(c.x1), x0.max(x1).min(c.x2));
        if x0 > x1 {
            return;
        }

        let (x, y, w) = (x0 as u16, y as u16, (x1 - x0 + 1) as u16);
        self.hide_sprites();

        match pen.paint {
            PAINT_SET => self.hal.video_fill_rect(x, y, w, 1, pen.pixel),
            PAINT_XOR => self.hal.video_xor_rect(x, y, w, 1, pen.pixel),
            PAINT_INVERT => self.hal.video_xor_rect(x, y, w, 1, pen.mask),
            _ => {
                let mut row = vec![0; usize::from(w)];
                self.hal.video_read_span(x, y, &mut row);
                for p in &mut row {
                    *p = pen.apply(*p);
                }

                self.hal.video_write_span(x, y, &row);
            }
        }
    }

    /// Paint one pixel.
    pub(crate) fn paint_pixel(&mut self, x: i32, y: i32, pen: Pen) {
        self.paint_span(y, x, x, pen);
    }

    /// Paint each of `points`, as many times as it comes: runs of
    /// horizontal neighbours on a row go as one span. Each pixel is still
    /// painted once per occurrence, so the result is the same as painting
    /// them one by one, in any plotting mode.
    pub(crate) fn paint_points(&mut self, points: impl IntoIterator<Item = (i32, i32)>, pen: Pen) {
        let mut run: Option<(i32, i32, i32, i32)> = None; // y, first x, last x, step
        for (x, y) in points {
            if let Some((ry, x0, x1, step)) = run {
                let d = x - x1;
                if ry == y && (d == 1 || d == -1) && (step == 0 || step == d) {
                    run = Some((ry, x0, x, d));
                    continue;
                }
                self.paint_span(ry, x0, x1, pen);
            }

            run = Some((y, x, x, 0));
        }

        if let Some((y, x0, x1, _)) = run {
            self.paint_span(y, x0, x1, pen);
        }
    }

    /// Paint rectangle `r` (in either corner order).
    pub(crate) fn paint_rect(&mut self, r: Rect, pen: Pen) {
        self.hide_sprites();

        let r = Rect::new(
            r.x1.min(r.x2),
            r.y1.min(r.y2),
            r.x1.max(r.x2),
            r.y1.max(r.y2),
        );

        let Some(r) = r.intersect(&pen.clip) else {
            return;
        };

        if pen.reads() {
            for y in r.y1..=r.y2 {
                self.paint_span(y, r.x1, r.x2, pen);
            }
            return;
        }

        let (x, y, w, h) = (
            r.x1 as u16,
            r.y1 as u16,
            r.width() as u16,
            r.height() as u16,
        );

        match pen.paint {
            PAINT_SET => self.hal.video_fill_rect(x, y, w, h, pen.pixel),
            PAINT_XOR => self.hal.video_xor_rect(x, y, w, h, pen.pixel),
            PAINT_INVERT => self.hal.video_xor_rect(x, y, w, h, pen.mask),
            _ => {}
        }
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
            // Omitted points are skipped, and use no bits of the pattern.
            let mut line = self.graphics.line;
            let dots = line_points(a, b).filter(|&(x, y)| {
                let skip = ((x, y) == a && omit_first) || ((x, y) == b && omit_last);
                !skip && line.next_dot()
            });

            self.paint_points(dots, pen);
            self.graphics.line = line;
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

        self.paint_points(line_points(a, b), pen);
    }

    /// Fill the polygon with corners `points` (in order), as FabGL: row
    /// `y` is filled where it crosses an edge running over `ymin < y <=
    /// ymax`, between pairs of crossings (even-odd), from the pixel at or
    /// right of the first crossing to the one left of the second.
    pub(crate) fn fill_polygon(&mut self, points: &[(i32, i32)], pen: Pen) {
        if points.len() < 3 {
            return;
        }

        let ys = points.iter().map(|p| p.1);
        let (top, bottom) = (ys.clone().min().unwrap_or(0), ys.max().unwrap_or(0));
        let (top, bottom) = (top.max(pen.clip.y1 - 1), bottom.min(pen.clip.y2));

        let mut crossings: Vec<i32> = Vec::new();
        for y in top + 1..=bottom {
            crossings.clear();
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
            for pair in crossings.chunks_exact(2) {
                if pair[1] > pair[0] {
                    self.paint_span(y, pair[0], pair[1] - 1, pen);
                }
            }
        }
    }

    /// Fill each row `y` of `rows` from `l` to `r`, once.
    fn paint_rows(&mut self, rows: &[(i32, i32, i32)], pen: Pen) {
        for &(y, l, r) in rows {
            self.paint_span(y, l, r, pen);
        }
    }

    /// Draw a thick line from `a` to `b`: the quadrilateral on either side
    /// of it, half the thickness out (rounded to whole pixels as an offset,
    /// so odd thicknesses come out one wider), filled. Zero-length thick
    /// lines draw nothing.
    fn draw_thick_line(&mut self, a: (i32, i32), b: (i32, i32), thickness: u8, pen: Pen) {
        let (dx, dy) = (f64::from(b.0 - a.0), f64::from(b.1 - a.1));
        let len = dx.hypot(dy);
        if len == 0.0 {
            return;
        }

        let half = f64::from(thickness) / 2.0;
        let (ox, oy) = (
            (-dy / len * half).round() as i32,
            (dx / len * half).round() as i32,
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
        let quadrant = ellipse_quadrant(rx, ry);

        if !fill {
            // A mirror image at a time, so that runs along rows go as spans.
            for (sx, sy) in [(-1, -1), (-1, 1), (1, -1), (1, 1)] {
                let points = quadrant.iter().map(|&(x, y, _)| (cx + sx * x, cy + sy * y));
                self.paint_points(points, pen);
            }
            return;
        }

        let spans: Vec<_> = quadrant
            .iter()
            .filter(|p| p.2)
            .flat_map(|&(x, y, _)| {
                let below = (y != 0).then_some((cy + y, cx - x, cx + x));
                [Some((cy - y, cx - x, cx + x)), below]
            })
            .flatten()
            .collect();

        self.paint_rows(&spans, pen);

        if ry == 0 {
            self.paint_span(cy, cx - rx, cx + rx + 1, pen);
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
        sheared_rows((a, b, shear), rows, fill, |dy, left, right| {
            let y = cy + dy;
            let (first, last) = (left.0.min(right.0), left.1.max(right.1));

            // The sides run into each other, or the row is filled: paint
            // each pixel once.
            if fill || (left.1 + 1 >= right.0 && right.1 + 1 >= left.0) {
                self.paint_span(y, cx + first, cx + last, pen);
            } else {
                self.paint_span(y, cx + left.0, cx + left.1, pen);
                self.paint_span(y, cx + right.0, cx + right.1, pen);
            }
        });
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

    /// The original `line_points`, dividing at every step.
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

    #[test]
    fn line_points_match_the_dividing_version() {
        let mut lines = vec![((0, 0), (0, 0)), ((5, 5), (5, 5))];
        for dx in -40..=40 {
            for dy in -40..=40 {
                lines.push(((7, -3), (7 + dx, -3 + dy)));
            }
        }

        lines.push(((-30000, 20000), (30000, -20000)));
        lines.push(((0, 0), (1, 32000)));

        for (a, b) in lines {
            assert_eq!(
                line_points(a, b).collect::<Vec<_>>(),
                line_points_reference(a, b),
                "{a:?} -> {b:?}"
            );
        }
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
            ellipse_quadrant(rx, ry)
                .iter()
                .map(|p| (p.0, p.1))
                .collect()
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
