//! Graphics: coordinates, the graphics origin and viewport, and PLOT,
//! following agon-vdp's `Context` (`context/viewport.h`,
//! `context/graphics.h`).
//!
//! Coordinates are BBC BASIC logical ones (1280 x 1024, y up) unless
//! `VDU 23, 0, &C0, 0` selects screen pixels (y down). As in agon-vdp,
//! points are 16-bit and scaled with doubles truncated toward zero.
//!
//! PLOT draws through [`crate::draw`], in all eight GCOL plotting modes.

use crate::draw::{Batch, LineStyle, PAINT_INVERT, PAINT_SET, Pen};
use crate::protocol::FAST_COMMS_TIMEOUT;
use crate::text::Rect;
use crate::{Hal, RustyVdp, debug_log, graphics_log};

/// Logical screen size (agon-vdp's `LOGICAL_SCRW`, `LOGICAL_SCRH`).
pub const LOGICAL_WIDTH: f64 = 1280.0;
pub const LOGICAL_HEIGHT: f64 = 1024.0;

/// A point, 16-bit like FabGL's `Point`.
pub type Point = (i16, i16);

/// A double truncated to a 16-bit coordinate, as C++'s conversion to
/// `int` then `int16_t`.
fn coord(v: f64) -> i16 {
    v as i32 as i16
}

/// Graphics state that is not text (agon-vdp's `Context` points, origin,
/// coordinate system and plotting modes).
#[derive(Clone, Debug)]
pub struct GraphicsContext {
    /// Logical (BBC BASIC) coordinates, rather than screen pixels.
    pub logical_coords: bool,
    /// Screen size the scaling is for.
    width: i16,
    height: i16,
    scale_x: f64,
    scale_y: f64,
    /// The origin in screen pixels, and as it was given.
    pub origin: Point,
    pub u_origin: Point,
    /// The last three points visited, in screen pixels, newest first.
    pub p1: Point,
    pub p2: Point,
    pub p3: Point,
    /// The last point as given (unscaled, relative to the origin).
    pub up1: Point,
    /// The last move, in screen pixels.
    pub rp1: Point,
    /// GCOL plotting modes for foreground and background colours.
    pub fg_paint: u8,
    pub bg_paint: u8,
    pub last_plot: u8,
    /// How lines are drawn.
    pub line: LineStyle,
    /// The corners of the path being drawn (PLOT `&D8`), in screen pixels.
    pub path: Vec<(i32, i32)>,
    /// Buffer ID of the bitmap selected by `VDU 23, 27, 0` or `&20`; kept
    /// over mode changes.
    pub current_bitmap: u16,
    /// Bitmap buffer ID drawn for each character instead of its glyph
    /// (`VDU 23, 0, &92`), or 65535.
    pub char_bitmaps: [u16; 256],
    /// Buffer holding the affine transform bitmaps are drawn with
    /// (`VDU 23, 0, &96`), or 65535.
    pub bitmap_transform: u16,
}

impl GraphicsContext {
    /// Logical coordinates, origin at the bottom left, all points there.
    pub fn new(width: u16, height: u16) -> Self {
        let mut g = Self {
            logical_coords: true,
            width: 0,
            height: 0,
            scale_x: 1.0,
            scale_y: 1.0,
            origin: (0, 0),
            u_origin: (0, 0),
            p1: (0, 0),
            p2: (0, 0),
            p3: (0, 0),
            up1: (0, 0),
            rp1: (0, 0),
            fg_paint: PAINT_SET,
            bg_paint: PAINT_SET,
            last_plot: 0,
            line: LineStyle::default(),
            path: Vec::new(),
            current_bitmap: crate::bitmaps::BITMAP_BASE_ID,
            char_bitmaps: [crate::buffers::ALL_BUFFERS; 256],
            bitmap_transform: crate::buffers::ALL_BUFFERS,
        };

        g.reset(width, height);
        g
    }

    /// After a mode change (agon-vdp's `Context::reset`): the coordinate
    /// system is kept, the origin and points return to 0,0 and plotting
    /// modes to set.
    pub fn reset(&mut self, width: u16, height: u16) {
        self.width = width as i16;
        self.height = height as i16;
        self.scale_x = LOGICAL_WIDTH / f64::from(width);
        self.scale_y = LOGICAL_HEIGHT / f64::from(height);

        // Where agon-vdp's mode change leaves it: logical coordinates put
        // the origin on the bottom row.
        self.origin = (
            0,
            if self.logical_coords {
                self.height - 1
            } else {
                0
            },
        );

        self.u_origin = (0, 0);
        (self.fg_paint, self.bg_paint) = (PAINT_SET, PAINT_SET);
        self.line.reset();
        self.set_origin(0, 0);

        for _ in 0..3 {
            self.push_point(0, 0);
        }
    }

    /// Scale a point from the current coordinate system to screen pixels,
    /// without the origin.
    pub(crate) fn scale(&self, x: i16, y: i16) -> Point {
        if self.logical_coords {
            (
                coord(f64::from(x) / self.scale_x),
                coord(-f64::from(y) / self.scale_y),
            )
        } else {
            (x, y)
        }
    }

    /// Scale screen pixels back to the current coordinate system.
    fn inv_scale(&self, p: Point) -> Point {
        if self.logical_coords {
            (
                coord(f64::from(p.0) * self.scale_x),
                coord(-f64::from(p.1) * self.scale_y),
            )
        } else {
            p
        }
    }

    /// A point in the current coordinate system, in screen pixels.
    pub fn to_screen(&self, x: i16, y: i16) -> Point {
        let p = self.scale(x, y);

        (
            self.origin.0.wrapping_add(p.0),
            self.origin.1.wrapping_add(p.1),
        )
    }

    /// A point in screen pixels, in the current coordinate system
    /// (agon-vdp's `toCurrentCoordinates`). Unlike [`Self::to_screen`]
    /// it leaves out the origin, as agon-vdp does.
    pub fn to_current(&self, x: i16, y: i16) -> Point {
        if self.logical_coords {
            (
                coord(f64::from(x) * self.scale_x),
                coord(f64::from(i32::from(self.height) - 1 - i32::from(y)) * self.scale_y),
            )
        } else {
            (x, y)
        }
    }

    /// VDU 29: set the graphics origin.
    pub fn set_origin(&mut self, x: i16, y: i16) {
        let mut new = self.scale(x, y);
        if self.logical_coords {
            new.1 = (self.height - 1).wrapping_add(new.1);
        }

        let delta = self.inv_scale((
            new.0.wrapping_sub(self.origin.0),
            new.1.wrapping_sub(self.origin.1),
        ));

        self.up1 = (
            self.up1.0.wrapping_sub(delta.0),
            self.up1.1.wrapping_sub(delta.1),
        );

        self.u_origin = (x, y);
        self.origin = new;
    }

    /// VDU 23, 0, &C0: logical coordinates on or off.
    pub fn set_logical_coords(&mut self, on: bool) {
        if on == self.logical_coords {
            return;
        }

        self.origin.1 = self.height - self.origin.1 - 1;
        self.logical_coords = on;

        let (sx, sy) = (self.scale_x, self.scale_y);
        let (ux, uy) = (f64::from(self.up1.0), f64::from(self.up1.1));

        if on {
            self.up1 = (coord(ux * sx), coord(LOGICAL_HEIGHT - uy * sy));
            self.u_origin = (
                coord(f64::from(self.origin.0) * sx),
                coord(LOGICAL_HEIGHT - f64::from(self.origin.1) * sy),
            );
        } else {
            self.up1 = (coord(ux / sx), coord(f64::from(self.height) - uy / sy));
            self.u_origin = self.origin;
        }
    }

    /// Visit a point given in screen pixels.
    fn push_screen_point(&mut self, p: Point) {
        self.rp1 = (p.0.wrapping_sub(self.p1.0), p.1.wrapping_sub(self.p1.1));
        self.p3 = self.p2;
        self.p2 = self.p1;
        self.p1 = p;
    }

    /// Visit a point in the current coordinate system.
    pub fn push_point(&mut self, x: i16, y: i16) {
        self.up1 = (x, y);
        self.push_screen_point(self.to_screen(x, y));
    }

    /// Visit screen point `p` as agon-vdp does after a fill: converted to
    /// the current coordinate system without taking the origin off
    /// (`toCurrentCoordinates`), then visited, which adds the origin. So
    /// with an origin set, the point visited is off by it.
    pub fn push_screen_point_back(&mut self, p: Point) {
        let c = if self.logical_coords {
            (
                coord(f64::from(p.0) * self.scale_x),
                coord(f64::from(self.height - 1 - p.1) * self.scale_y),
            )
        } else {
            p
        };

        self.push_point(c.0, c.1);
    }

    /// Visit a point relative to the last one.
    pub fn push_point_relative(&mut self, x: i16, y: i16) {
        self.push_point(self.up1.0.wrapping_add(x), self.up1.1.wrapping_add(y));
    }
}

/// The square root of `n`, rounded down.
fn isqrt(n: u64) -> i32 {
    // The ESP32 is much quicker with 32 bits.
    u32::try_from(n).map_or_else(|_| n.isqrt() as i32, |n| n.isqrt() as i32)
}

impl<H: Hal> RustyVdp<H> {
    /// The pen for PLOT colour mode `mode & 3`: 1 foreground, 2 logical
    /// inverse, 3 background (0, a move, as 1), clipped to the graphics
    /// viewport.
    pub(crate) fn plot_pen(&self, mode: u8) -> Pen {
        let g = &self.graphics;
        let (colour, paint) = match mode & 0x03 {
            2 => (self.text.gfg, PAINT_INVERT),
            3 => (self.text.gbg, g.bg_paint),
            _ => (self.text.gfg, g.fg_paint),
        };

        self.pen(colour, paint, self.text.graphics_viewport)
    }

    /// VDU 25, command, x; y;: PLOT (agon-vdp's `Context::plot`).
    pub(crate) fn plot(&mut self, x: i16, y: i16, command: u8) {
        let mode = command & 0x07;
        let operation = command & 0xf8;

        let g = &mut self.graphics;
        if mode < 4 {
            g.push_point_relative(x, y);
        } else {
            g.push_point(x, y);
        }

        let last = g.last_plot;
        if last & 0xf8 == 0xd8 && last & 0xfb != command & 0xfb {
            // A path being drawn ends when a different command comes.
            self.fill_path(last & 0x03);
        }

        // Every PLOT clips to the graphics viewport from now on.
        self.text.clip = self.text.graphics_viewport;

        let mut pending = false;
        if mode & 0x03 != 0 {
            pending = self.plot_operation(operation, mode);
        }

        self.graphics.last_plot = command;
        if pending && self.peek_byte_t(FAST_COMMS_TIMEOUT) != Some(0x19) {
            // A path ends unless another PLOT follows straight away.
            self.fill_path(command & 0x03);
        }
    }

    /// Draw PLOT `operation` in colour mode `mode`. `true` for a path
    /// point, which waits for more.
    fn plot_operation(&mut self, operation: u8, mode: u8) -> bool {
        let g = &self.graphics;
        let point = |p: Point| (i32::from(p.0), i32::from(p.1));
        let (p1, p2, p3) = (point(g.p1), point(g.p2), point(g.p3));
        let pen = self.plot_pen(mode);

        match operation {
            0x00..=0x38 => {
                let omit_first = operation & 0x20 != 0;
                let omit_last = operation & 0x08 != 0;
                let dotted = operation & 0x10 != 0;
                self.draw_line(p2, p1, omit_first, omit_last, dotted, pen);
            }
            0x40 => self.paint_pixel(p1.0, p1.1, pen),
            0x50 => self.fill_polygon(&[p3, p2, p1], pen),
            0x60 => self.paint_rect(Rect::new(p2.0, p2.1, p1.0, p1.1), pen),
            0x70 => {
                let p4 = (p1.0 + p3.0 - p2.0, p1.1 + p3.1 - p2.1);
                self.fill_polygon(&[p3, p2, p1, p4], pen);
            }
            0x48 | 0x58 | 0x68 | 0x78 => {
                // Fill along the row: &48 left and right over the
                // background colour, &58 right up to it, &68 left and right
                // up to the foreground colour, &78 right over it.
                let (colour, until, left) = match operation {
                    0x48 => (self.text.gbg, false, true),
                    0x58 => (self.text.gbg, true, false),
                    0x68 => (self.text.gfg, true, true),
                    _ => (self.text.gfg, false, false),
                };

                let pixel = self.palette.pixel(colour);
                let end = self.fill_row_scan(p1, pixel, until, left, pen);
                let end = (end.0 as i16, end.1 as i16);
                self.graphics.push_screen_point_back(end);
            }
            0x80 | 0x88 => {
                // Flood fill: &80 over the background colour, &88 up to the
                // foreground colour.
                let (colour, until) = if operation == 0x80 {
                    (self.text.gbg, false)
                } else {
                    (self.text.gfg, true)
                };

                let pixel = self.palette.pixel(colour);
                self.flood_fill(p1, pixel, until, pen);
                let p = self.graphics.p1;
                self.graphics.push_screen_point_back(p);
            }
            0x90 | 0x98 => {
                // The radius is the last move; in modes over twice as wide
                // as tall, pixels are twice as tall as wide.
                let square = |v: i16| u64::from(v.unsigned_abs()).pow(2);
                let tall = g.width > 2 * g.height;
                let r2 = square(g.rp1.0) + square(g.rp1.1) * if tall { 4 } else { 1 };
                // Whole numbers of pixels: twice the square root, and once.
                let size = isqrt(4 * r2);
                let h = if tall { isqrt(r2) } else { size };

                self.draw_circle(p2.0, p2.1, size, h, operation == 0x98, pen);
            }
            0xa0 => {
                // Centre, start (giving the radius), end (a direction).
                let mut canvas = self.canvas(pen);
                crate::arcs::arc(p3, p2, p1, |x, y| canvas.pixel(x, y));
            }
            0xa8 | 0xb0 => {
                let mut canvas = self.canvas(pen);
                let mut batch = Batch::new();
                let paint = |y, x1: i32, x2: i32| {
                    batch.push(&mut canvas, y, x1.min(x2), x1.max(x2));
                };

                if operation == 0xa8 {
                    crate::arcs::segment(p3, p2, p1, paint);
                } else {
                    crate::arcs::sector(p3, p2, p1, paint);
                }
                batch.finish(&mut canvas);
            }
            0xb8 => {
                let (clip, bg) = (self.text.graphics_viewport, self.text.gbg);
                self.copy_move((p1, p2, p3), mode, clip, bg);
            }
            0xe8 => self.plot_bitmap(mode),
            0xc0 | 0xc8 => {
                // Centre, a point level with the edge, and the top.
                let (a, b) = ((p2.0 - p3.0).abs(), (p1.1 - p3.1).abs());
                let shear = p1.0 - p3.0;
                self.draw_sheared_ellipse(p3, a, b, shear, operation == 0xc8, pen);
            }
            0xd8 => {
                let g = &mut self.graphics;
                if g.path.is_empty() {
                    g.path.extend([p3, p2]);
                }

                g.path.push(p1);
                return true;
            }
            0xd0 | 0xe0 | 0xf0 | 0xf8 => {}
            _ => debug_log!(
                self,
                "vdu_plot: operation &{:02X} not implemented\n\r",
                operation
            ),
        }
        false
    }

    /// Fill the path being drawn, if it has 3 points or more, in colour
    /// mode `mode`, and start a new one.
    fn fill_path(&mut self, mode: u8) {
        let path = std::mem::take(&mut self.graphics.path);
        if path.len() >= 3 {
            let pen = self.plot_pen(mode);
            self.fill_polygon(&path, pen);
        }
    }

    /// VDU 24, left; bottom; right; top;: set the graphics viewport.
    pub(crate) fn set_graphics_viewport(&mut self, left: i16, bottom: i16, right: i16, top: i16) {
        let (x1, y1) = self.graphics.to_screen(left, top);
        let (x2, y2) = self.graphics.to_screen(right, bottom);

        let (w, h) = (
            i16::try_from(self.mode.info.width).unwrap_or(i16::MAX),
            i16::try_from(self.mode.info.height).unwrap_or(i16::MAX),
        );

        if x1 >= 0 && x2 < w && y1 >= 0 && y2 < h && x2 >= x1 && y2 >= y1 {
            self.text.graphics_viewport = Rect::new(x1.into(), y1.into(), x2.into(), y2.into());
            graphics_log!(
                self,
                "vdu_graphicsViewport: OK {},{},{},{}\n\r",
                left,
                top,
                right,
                bottom
            );
        } else {
            graphics_log!(
                self,
                "vdu_graphicsViewport: Invalid Viewport {},{},{},{}\n\r",
                left,
                top,
                right,
                bottom
            );
        }
    }

    /// The rectangle with corners at the last two points, cut to the
    /// screen (agon-vdp's `getGraphicsRect`). As FabGL's intersection, it
    /// may be inside out if they do not overlap.
    pub(crate) fn points_rect(&self) -> Rect {
        let (p1, p2) = (self.graphics.p1, self.graphics.p2);
        let r = Rect::new(
            p1.0.min(p2.0).into(),
            p1.1.min(p2.1).into(),
            p1.0.max(p2.0).into(),
            p1.1.max(p2.1).into(),
        );

        overlap(r, self.screen_rect())
    }

    /// VDU 23, 0, &9C: set the text viewport to the rectangle between the
    /// last two points, then send MOS the mode information.
    pub(crate) fn text_viewport_from_points(&mut self) {
        let (screen, r) = (self.screen_rect(), self.points_rect());
        if !self.text.set_viewport(screen, r) {
            graphics_log!(self, "vdp_textViewport: Invalid Viewport\n\r");
        }

        self.send_mode_information();
    }

    /// VDU 23, 0, &9D: set the graphics viewport to the rectangle between
    /// the last two points. Only one with no width or height is refused.
    pub(crate) fn graphics_viewport_from_points(&mut self) {
        let r = self.points_rect();
        if r.width() == 0 || r.height() == 0 {
            graphics_log!(self, "vdp_graphicsViewport: Invalid Viewport\n\r");
        } else {
            self.text.graphics_viewport = r;
        }
    }

    /// VDU 23, 0, &9E: put the graphics origin at the last point, which
    /// becomes 0,0.
    pub(crate) fn origin_from_point(&mut self) {
        let g = &mut self.graphics;
        (g.origin, g.u_origin, g.up1) = (g.p1, g.up1, (0, 0));
    }

    /// VDU 23, 0, &9F: as `&9E`, and move the text and graphics viewports
    /// and the text cursor by as much as the origin moves, cutting the
    /// viewports to the screen. (agon-vdp would also take a text viewport
    /// moved wholly off screen; rusty-vdp keeps the old one then.)
    pub(crate) fn shift_origin(&mut self) {
        let g = &self.graphics;
        let (dx, dy) = (
            i32::from(g.p1.0) - i32::from(g.origin.0),
            i32::from(g.p1.1) - i32::from(g.origin.1),
        );
        let screen = self.screen_rect();

        let shift = |r: Rect| {
            overlap(
                Rect::new(r.x1 + dx, r.y1 + dy, r.x2 + dx, r.y2 + dy),
                screen,
            )
        };

        let text = shift(self.text.viewport);
        if text.x1 <= text.x2 && text.y1 <= text.y2 {
            self.text.viewport = text;
        }

        self.text.graphics_viewport = shift(self.text.graphics_viewport);
        self.origin_from_point();
        self.text.cursor = (self.text.cursor.0 + dx, self.text.cursor.1 + dy);
        self.text.ensure_cursor_in_viewport();
    }

    /// VDU 26: reset the text and graphics viewports, home the text
    /// cursor, and move the origin and graphics cursor to 0,0.
    pub(crate) fn reset_viewports(&mut self) {
        let screen = self.screen_rect();
        self.text.viewport = screen;
        self.text.graphics_viewport = screen;

        // agon-vdp makes the text viewport the active one, even after
        // VDU 5, and homes the active cursor in it.
        self.text.graphics_viewport_active = false;
        self.text.clip = screen;
        self.with_active_cursor(|v| v.text.cursor_home());

        self.graphics.set_origin(0, 0);
        self.graphics.push_point(0, 0);

        graphics_log!(self, "vdu_resetViewport\n\r");
    }
}

/// The overlap of two rectangles, as FabGL's `Rect::intersection`: inside
/// out (x1 > x2 or y1 > y2) if there is none.
fn overlap(a: Rect, b: Rect) -> Rect {
    Rect::new(
        a.x1.max(b.x1),
        a.y1.max(b.y1),
        a.x2.min(b.x2),
        a.y2.min(b.y2),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_coordinates_scale_and_flip() {
        let g = GraphicsContext::new(640, 240);
        assert_eq!(g.to_screen(0, 0), (0, 239));
        assert_eq!(g.to_screen(1279, 1023), (639, 0));
        assert_eq!(g.to_screen(640, 512), (320, 119));
    }

    #[test]
    fn screen_coordinates_are_pixels() {
        let mut g = GraphicsContext::new(640, 240);
        g.set_logical_coords(false);
        assert_eq!(g.origin, (0, 0));
        assert_eq!(g.to_screen(10, 20), (10, 20));

        g.set_logical_coords(true);
        assert_eq!(g.origin, (0, 239));
    }

    #[test]
    fn origin_moves_points_and_relative_moves_follow() {
        let mut g = GraphicsContext::new(640, 480);
        g.set_logical_coords(false);
        g.set_origin(100, 50);
        assert_eq!(g.to_screen(0, 0), (100, 50));

        g.push_point(10, 10);
        g.push_point_relative(5, -5);
        assert_eq!((g.p2, g.p1), ((110, 60), (115, 55)));
        assert_eq!(g.rp1, (5, -5));
    }
}
