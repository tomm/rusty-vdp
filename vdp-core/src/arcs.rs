//! Arcs, segments and sectors (PLOT `&A0`, `&A8`, `&B0`), as vdp-gl (the
//! FabGL fork agon-vdp draws with) draws them, so that they match agon-vdp
//! pixel for pixel, quirks included (`make emu-graphics`).
//!
//! All three are drawn anticlockwise (as seen on screen) from a start point,
//! which gives the radius, toward an end point, which gives only a
//! direction. The circle is Zingl's Bresenham circle. Which of its pixels
//! belong to the arc is decided per quadrant by comparing slopes with the
//! start and end lines, in whole numbers, rather than with angles. Segments
//! and sectors fill rows between the arc and the chord or radii, which are
//! walked as Bresenham lines.
//!
//! The functions here take screen pixels (y down) and call `paint` with what
//! to paint: pixels `(x, y)` for arcs, `(y, x1, x2)` row spans for fills. (Which
//! quadrant the start and end are in depends on halving their screen
//! coordinates, so the centre matters, not just the offsets from it.)

/// The quadrant of a point relative to the centre: 0 top right, then
/// anticlockwise (1 top left, 2 bottom left, 3 bottom right). Points on
/// the axes go to 0 (right and up), 1 (left) and 3 (down).
fn quadrant(x: i32, y: i32) -> u8 {
    match (x < 0, y > 0) {
        (true, true) => 2,
        (true, false) => 1,
        (false, false) => 0,
        (false, true) => 3,
    }
}

/// A line walked row by row with Bresenham's algorithm, keeping the
/// leftmost and rightmost pixel it has in the current row (vdp-gl's
/// `LineInfo`).
#[derive(Clone, Copy, Debug)]
struct Walk {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    dx: i32,
    dy: i32,
    sx: i32,
    sy: i32,
    err: i32,
    x: i32,
    y: i32,
    min_x: i32,
    max_x: i32,
    /// Whether the current row is one the line crosses.
    in_row: bool,
    quadrant: u8,
}

impl Walk {
    /// The line from `(x1, y1)` to `(x2, y2)`; its quadrant is that of
    /// its midpoint (halved toward zero) relative to `centre`.
    fn new(x1: i32, y1: i32, x2: i32, y2: i32, centre: (i32, i32)) -> Self {
        let mut w = Self {
            x1,
            y1,
            x2,
            y2,
            dx: 0,
            dy: 0,
            sx: 0,
            sy: 0,
            err: 0,
            x: 0,
            y: 0,
            min_x: 0,
            max_x: 0,
            in_row: false,
            quadrant: quadrant((x1 + x2) / 2 - centre.0, (y1 + y2) / 2 - centre.1),
        };

        w.restart();
        w
    }

    /// Back to the start of the line, on its first row.
    fn restart(&mut self) {
        (self.x, self.y) = (self.x1, self.y1);
        self.dx = (self.x2 - self.x1).abs();
        self.dy = (self.y2 - self.y1).abs();
        self.sx = if self.x1 < self.x2 { 1 } else { -1 };
        self.sy = if self.y1 <= self.y2 { 1 } else { -1 };
        self.err = self.dx - self.dy;
        self.new_row(self.y1);
    }

    /// Start row `y`.
    fn new_row(&mut self, y: i32) {
        (self.min_x, self.max_x) = (self.x, self.x);
        self.in_row = (self.y1..=self.y2).contains(&y);
    }

    /// The same line, running down the screen.
    fn downward(mut self) -> Self {
        if self.y1 > self.y2 {
            (self.x1, self.x2) = (self.x2, self.x1);
            (self.y1, self.y2) = (self.y2, self.y1);
        }

        self.restart();
        self
    }

    /// Its signed horizontal and vertical extent.
    fn delta(&self) -> (i32, i32) {
        (self.x2 - self.x1, self.y2 - self.y1)
    }

    /// Its length, rounded down.
    fn length(&self) -> i32 {
        let sq = i64::from(self.dx) * i64::from(self.dx) + i64::from(self.dy) * i64::from(self.dy);
        sq.isqrt() as i32
    }

    /// The line from its start in the same direction until it is at least
    /// `distance` long, by Bresenham steps.
    fn walk_distance(&self, distance: i32) -> Self {
        let d2 = i64::from(distance) * i64::from(distance);
        let (mut x, mut y, mut err) = (0i32, 0i32, self.err);

        while i64::from(x) * i64::from(x) + i64::from(y) * i64::from(y) < d2 {
            let e2 = 2 * err;
            if e2 >= -self.dy {
                err -= self.dy;
                x += self.sx;
            }

            if e2 <= self.dx {
                err += self.dx;
                y += self.sy;
            }
        }

        let centre = (self.x1, self.y1);
        Self::new(self.x1, self.y1, self.x1 + x, self.y1 + y, centre)
    }

    /// Walk (a downward line) through row `row`, widening this row's
    /// extent. A step onto the next row starts its extent afresh.
    fn walk_to(&mut self, row: i32) {
        if self.sy < 0 || !self.in_row || self.y > row {
            return;
        }

        (self.min_x, self.max_x) = (self.min_x.min(self.x), self.max_x.max(self.x));
        while self.y <= row {
            (self.min_x, self.max_x) = (self.min_x.min(self.x), self.max_x.max(self.x));
            if (self.x, self.y) == (self.x2, self.y2) {
                break;
            }

            let e2 = 2 * self.err;
            if e2 >= -self.dy {
                self.err -= self.dy;
                self.x += self.sx;
            }

            if e2 <= self.dx {
                self.err += self.dx;
                self.y += 1;
                if self.y <= row {
                    (self.min_x, self.max_x) = (self.x, self.x);
                }
            }
        }
    }
}

/// How much of one quadrant of the circle the arc covers.
#[derive(Clone, Copy, Debug)]
struct Quadrant {
    has_start: bool,
    has_end: bool,
    /// All of it.
    all: bool,
    /// None of the arc.
    no_arc: bool,
    /// Nothing at all of a segment, whose chord may cross the quadrant.
    nothing: bool,
    /// Quadrants 0 and 2 (counting on past 3 from the start's).
    even: bool,
    /// The start line is nearer horizontal than the end line.
    start_flatter: bool,
}

impl Quadrant {
    /// Quadrant `n` for an arc from `start` to `end`; `chord`, for a
    /// segment, is the quadrant of the chord's midpoint.
    fn new(n: u8, start: &Walk, end: &Walk, chord: Option<u8>) -> Self {
        let start_flatter =
            i64::from(start.dy) * i64::from(end.dx) < i64::from(start.dx) * i64::from(end.dy);

        let sq = start.quadrant;
        let has_start = sq == n;
        let has_end = end.quadrant == n;

        // Count quadrants on from the start's, anticlockwise.
        let mut eq = if end.quadrant < sq {
            end.quadrant + 4
        } else {
            end.quadrant
        };

        if (start_flatter ^ (sq & 1 == 0)) && sq == eq {
            eq += 4;
        }

        let m = if n < sq { n + 4 } else { n };
        let no_arc = m < sq || m > eq;

        Self {
            has_start,
            has_end,
            all: m > sq && m < eq,
            no_arc,
            nothing: no_arc && !(chord == Some(n) || has_start || has_end),
            even: m & 1 == 0,
            start_flatter,
        }
    }

    /// Whether circle pixel `(x, y)`, in this quadrant, is on the arc.
    fn contains(&self, start: &Walk, end: &Walk, x: i32, y: i32) -> bool {
        if self.all {
            return true;
        }

        if self.no_arc {
            return false;
        }

        // Which side of a line, by its slope: `None` on it. 64-bit
        // multiplies are slow on the ESP32, and seldom needed.
        let (x, y) = (x.unsigned_abs(), y.unsigned_abs());
        let side = |w: &Walk| {
            let (dx, dy) = (w.dx as u32, w.dy as u32);
            if (x | y | dx | dy) < 1 << 16 {
                (dy * x).cmp(&(dx * y))
            } else {
                (u64::from(dy) * u64::from(x)).cmp(&(u64::from(dx) * u64::from(y)))
            }
        };

        // On the arc's side of the start line, and of the end line.
        let after_start = |w: &Walk| {
            let side = side(w);
            if self.even {
                side.is_le()
            } else {
                side.is_ge()
            }
        };

        let before_end = |w: &Walk| {
            let side = side(w);
            if self.even {
                side.is_ge()
            } else {
                side.is_le()
            }
        };

        match (self.has_start, self.has_end) {
            (true, true) => {
                let (s, e) = (after_start(start), before_end(end));
                if self.start_flatter ^ self.even {
                    s || e
                } else {
                    s && e
                }
            }
            (true, false) => after_start(start),
            (false, true) => before_end(end),
            (false, false) => false,
        }
    }
}

/// The start and end lines from the centre, and the radius.
fn lines(c: (i32, i32), start: (i32, i32), end: (i32, i32)) -> (Walk, Walk, i32) {
    let s = Walk::new(c.0, c.1, start.0, start.1, c);
    let e = Walk::new(c.0, c.1, end.0, end.1, c);
    let r = s.length();
    (s, e, r)
}

/// Visit the pixels of a Zingl circle of radius `r`, by quadrant: `f(q,
/// x, y)` for each pixel `(x, y)` of quadrant `q`.
#[inline(always)]
fn circle(r: i32, mut f: impl FnMut(usize, i32, i32)) {
    let (mut x, mut y, mut err) = (-r, 0, 2 - 2 * r);
    loop {
        f(0, y, x);
        f(1, x, -y);
        f(2, -y, -x);
        f(3, -x, y);

        let e = err;
        if e <= y {
            y += 1;
            err += y * 2 + 1;
        }

        if e > x || err > y {
            x += 1;
            err += x * 2 + 1;
        }

        if x >= 0 {
            break;
        }
    }
}

/// Paint the pixels of the arc about `c` from `start` toward `end`.
#[inline]
pub(crate) fn arc(
    c: (i32, i32),
    start: (i32, i32),
    end: (i32, i32),
    mut paint: impl FnMut(i32, i32),
) {
    let (s, e, r) = lines(c, start, end);
    let quads: [Quadrant; 4] = std::array::from_fn(|n| Quadrant::new(n as u8, &s, &e, None));

    circle(r, |q, x, y| {
        if quads[q].contains(&s, &e, x, y) {
            paint(c.0 + x, c.1 + y);
        }
    });
}

/// A fill built row by row as [`circle_rows`] walks a circle.
trait RowFill {
    /// Circle pixel `(x, y)` of quadrant `q`.
    fn pixel(&mut self, q: usize, x: i32, y: i32);
    /// After the pixels of a step on row `y`.
    fn step(&mut self, y: i32);
    /// Row `y` is done (in the upper half, or the lower).
    fn finish(&mut self, y: i32, upper: bool);
}

/// Walk a circle of radius `r` row by row as vdp-gl's fills do: the upper
/// half (quadrants 0 and 1) from the top down, unless `skip_top`, then the
/// lower half (2 and 3) from the middle down, unless `skip_bottom`.
fn circle_rows(r: i32, skip_top: bool, skip_bottom: bool, fill: &mut impl RowFill) {
    if !skip_top {
        let (mut x, mut y, mut err) = (0, -r, 2 - 2 * r);
        loop {
            fill.pixel(0, x, y);
            fill.pixel(1, -x, y);
            fill.step(y);

            let e = err;
            if e <= x {
                x += 1;
                err += x * 2 + 1;
            }

            if e > y || err > x {
                fill.finish(y, true);
                y += 1;
                err += y * 2 + 1;
            }

            if y >= 0 {
                break;
            }
        }
    }

    if skip_bottom {
        return;
    }

    let (mut x, mut y, mut err) = (-r, 0, 2 - 2 * r);
    loop {
        fill.pixel(2, x, y);
        fill.pixel(3, -x, y);
        fill.step(y);

        let e = err;
        if e <= y {
            fill.finish(y, false);
            y += 1;
            err += y * 2 + 1;
        }

        if e > x || err > y {
            x += 1;
            err += x * 2 + 1;
        }

        if x >= 0 {
            break;
        }
    }

    fill.finish(y, false);
}

/// A segment being filled: each row from its leftmost to rightmost arc
/// pixel, widened to the chord where the chord crosses it.
struct Segment<F> {
    centre: (i32, i32),
    start: Walk,
    end: Walk,
    quads: [Quadrant; 4],
    chord: Walk,
    extent: (i32, i32),
    paint: F,
}

impl<F: FnMut(i32, i32, i32)> RowFill for Segment<F> {
    fn pixel(&mut self, q: usize, x: i32, y: i32) {
        if self.quads[q].contains(&self.start, &self.end, x, y) {
            self.extent = (self.extent.0.min(x), self.extent.1.max(x));
        }
    }

    fn step(&mut self, y: i32) {
        self.chord.walk_to(y);
    }

    fn finish(&mut self, y: i32, _upper: bool) {
        let (lo, hi) = self.extent;
        if lo <= hi {
            let c = &self.chord;
            let (lo, hi) = if c.in_row {
                (lo.min(c.min_x), hi.max(c.max_x))
            } else {
                (lo, hi)
            };

            let (cx, cy) = self.centre;
            (self.paint)(cy + y, cx + lo, cx + hi);
        }

        self.extent = (i32::MAX, i32::MIN);
        self.chord.new_row(y + 1);
    }
}

/// Paint the rows of the segment about `c` cut off by the chord from `start`
/// toward `end`.
#[inline]
pub(crate) fn segment(
    c: (i32, i32),
    start: (i32, i32),
    end: (i32, i32),
    paint: impl FnMut(i32, i32, i32),
) {
    let (s, e, r) = lines(c, start, end);
    // The chord ends where the end line reaches the circle.
    let e_at = e.walk_distance(r);
    let ((sx, sy), (ex, ey)) = (s.delta(), e_at.delta());

    let mut chord = Walk::new(sx, sy, ex, ey, (0, 0)).downward();
    chord.new_row(-r);
    let chord_q = quadrant((sx + ex) / 2, (sy + ey) / 2);
    let quads = std::array::from_fn(|n| Quadrant::new(n as u8, &s, &e_at, Some(chord_q)));

    let mut fill = Segment {
        centre: c,
        start: s,
        end: e,
        quads,
        chord,
        extent: (i32::MAX, i32::MIN),
        paint,
    };

    let skip_top = quads[0].nothing && quads[1].nothing;
    let skip_bottom = quads[2].nothing && quads[3].nothing;
    circle_rows(r, skip_top, skip_bottom, &mut fill);
}

/// The ends of a row's spans.
#[derive(Default)]
struct Ends {
    x: [i32; 4],
    len: usize,
}

impl Ends {
    fn push(&mut self, x: i32) {
        self.x[self.len & 3] = x;
        self.len += 1;
    }
}

/// A sector being filled: each row between the circle's edges and the two
/// radii, as one span or two.
struct Sector<F> {
    centre: (i32, i32),
    start: Walk,
    end: Walk,
    quads: [Quadrant; 4],
    /// The radii, walked down the screen.
    start_line: Walk,
    end_line: Walk,
    start_leftmost: bool,
    /// Leftmost and rightmost edge pixels left and right of the centre.
    left: (i32, i32),
    right: (i32, i32),
    shown_left: bool,
    shown_right: bool,
    shown_start: bool,
    shown_end: bool,
    /// Which half the last row was in.
    upper: bool,
    paint: F,
}

impl<F: FnMut(i32, i32, i32)> RowFill for Sector<F> {
    fn pixel(&mut self, q: usize, x: i32, y: i32) {
        if self.quads[q].contains(&self.start, &self.end, x, y) {
            let side = if q == 0 || q == 3 {
                &mut self.right
            } else {
                &mut self.left
            };

            *side = (side.0.min(x), side.1.max(x));
        }
    }

    fn step(&mut self, y: i32) {
        self.start_line.walk_to(y);
        self.end_line.walk_to(y);
    }

    fn finish(&mut self, y: i32, upper: bool) {
        if self.upper && !upper {
            // The lower half tracks the edges it has shown afresh.
            (self.shown_left, self.shown_right) = (false, false);
        }

        self.upper = upper;

        let (sl, el) = (self.start_line, self.end_line);
        let (left, right) = (self.left, self.right);

        let has_left = left.0 <= 0;
        let has_right = right.1 >= 0;
        let mut px = Ends::default();

        if has_left || has_right || sl.in_row || el.in_row {
            if has_left {
                px.push(left.0);
            }

            let (mut has_start, mut has_end) = (sl.in_row, el.in_row);
            self.shown_left |= has_left;
            self.shown_right |= has_right;
            let leftmost = self.start_leftmost;

            // Radii can reach a pixel past the circle: keep them inside.
            if upper {
                if has_start && !self.shown_start {
                    has_start = if sl.x < 0 { has_left } else { has_right };
                }
                if has_end && !self.shown_end {
                    has_end = if el.x < 0 { has_left } else { has_right };
                }
            } else {
                if self.shown_left && !has_left {
                    if has_end && el.x < 0 && (!has_right || !leftmost) {
                        has_end = false;
                    }
                    if has_start && sl.x < 0 && (!has_right || leftmost) {
                        has_start = false;
                    }
                }
                if self.shown_right && !has_right {
                    if has_end && leftmost && el.x > 0 {
                        has_end = false;
                    }
                    if has_start && !leftmost && sl.x > 0 {
                        has_start = false;
                    }
                }
            }

            self.shown_start |= has_start;
            self.shown_end |= has_end;
            let right_or = |line: &Walk| if has_right { right.1 } else { line.max_x };

            match (has_start, has_end) {
                (true, true) => {
                    let (first, second) = if leftmost { (sl, el) } else { (el, sl) };
                    if has_left && has_right && (leftmost ^ !upper) {
                        // Two spans: to the first radius, from the second.
                        px.push(first.max_x);
                        px.push(second.min_x.min(right.0));
                        px.push(right.1);
                    } else {
                        if !has_left {
                            px.push(first.min_x);
                        }

                        px.push(right_or(&second));
                    }
                }
                (true, false) | (false, true) => {
                    let line = if has_start { sl } else { el };

                    if !has_left {
                        px.push(line.min_x);
                    }
                    px.push(right_or(&line));
                }
                (false, false) => {
                    if has_right {
                        if !has_left {
                            px.push(right.0);
                        }

                        px.push(right.1);
                    }
                }
            }

            if px.len % 2 == 1 {
                let last = px.x[px.len - 1];
                px.push(if has_left { left.1 } else { last });
            }

            let (cx, cy) = self.centre;
            if px.len == 4 && px.x[1] == px.x[2] {
                (self.paint)(cy + y, cx + px.x[0], cx + px.x[3]);
            } else if px.len >= 2 {
                (self.paint)(cy + y, cx + px.x[0], cx + px.x[1]);
                if px.len == 4 {
                    (self.paint)(cy + y, cx + px.x[2], cx + px.x[3]);
                }
            }
        }

        self.left = (i32::MAX, i32::MIN);
        self.right = (i32::MAX, i32::MIN);
        self.start_line.new_row(y + 1);
        self.end_line.new_row(y + 1);
    }
}

/// Paint the rows of the sector about `c` between the radii to `start` and
/// toward `end`, each with one span or two.
#[inline]
pub(crate) fn sector(
    c: (i32, i32),
    start: (i32, i32),
    end: (i32, i32),
    paint: impl FnMut(i32, i32, i32),
) {
    let (s, e, r) = lines(c, start, end);
    let quads = std::array::from_fn(|n| Quadrant::new(n as u8, &s, &e, None));

    let ((sx, sy), (ex, ey)) = (s.delta(), e.walk_distance(r).delta());
    let start_leftmost = sx < ex;

    let skip_top = quads[0].nothing && quads[1].nothing;
    let skip_bottom = quads[2].nothing && quads[3].nothing;
    let first_row = if skip_top { 0 } else { -r };

    let radius = |x2, y2| {
        let mut w = Walk::new(0, 0, x2, y2, (0, 0)).downward();
        w.new_row(first_row);
        w
    };

    let mut fill = Sector {
        centre: c,
        start: s,
        end: e,
        quads,
        start_line: radius(sx, sy),
        end_line: radius(ex, ey),
        start_leftmost,
        left: (i32::MAX, i32::MIN),
        right: (i32::MAX, i32::MIN),
        shown_left: false,
        shown_right: false,
        shown_start: false,
        shown_end: false,
        upper: true,
        paint,
    };

    circle_rows(r, skip_top, skip_bottom, &mut fill);

    if skip_bottom {
        // One more row, the middle one.
        (fill.shown_left, fill.shown_right) = (false, false);
        fill.finish(0, true);
    }
}

#[cfg(test)]
mod tests {

    type Point = (i32, i32);

    fn arc(c: Point, start: Point, end: Point) -> Vec<Point> {
        let mut pixels = Vec::new();
        super::arc(c, start, end, |x, y| pixels.push((x, y)));
        pixels
    }

    /// The rows [`super::segment`] or [`super::sector`] paints.
    macro_rules! rows {
        ($name:ident) => {
            fn $name(c: Point, start: Point, end: Point) -> Vec<(i32, i32, i32)> {
                let mut rows = Vec::new();
                super::$name(c, start, end, |y, x1, x2| rows.push((y, x1, x2)));
                rows
            }
        };
    }

    rows!(segment);
    rows!(sector);

    #[test]
    fn quarter_arc() {
        // From the right anticlockwise to the top: as agon-vdp, a start on
        // the horizontal axis leaves its own pixel out, the end keeps its.
        let px = arc((50, 50), (62, 50), (50, 26));
        assert!(px.contains(&(50, 38)));
        assert!(!px.contains(&(62, 50)));
        assert!(px.iter().all(|&(x, y)| x >= 50 && y <= 50));

        // A full turn less a little is most of the circle; but an end
        // whose halved midpoint is still on the axis is in the start's
        // quadrant, on the wrong side: nothing.
        assert_eq!(arc((50, 50), (62, 50), (100, 52)).len(), 67);
        assert!(arc((50, 50), (62, 50), (100, 51)).is_empty());
    }

    #[test]
    fn sector_and_segment_of_a_quarter() {
        let c = (50, 50);
        let sector = sector(c, (62, 50), (50, 26));

        // The sector reaches the centre; the segment stops at the chord.
        assert!(sector.iter().any(|&(y, x1, _)| y == 50 && x1 == 50));
        let segment = segment(c, (62, 50), (50, 26));
        assert!(
            segment
                .iter()
                .all(|&(y, x1, x2)| y <= 50 && x2 >= x1 && x1 + (y - 50) >= 50 - 12)
        );
        assert!(segment.iter().all(|&(y, _, x2)| x2 - 50 + 50 - y >= 12));
    }
}
