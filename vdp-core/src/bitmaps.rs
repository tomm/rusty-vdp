//! Bitmaps (`VDU 23, 27`), as agon-vdp's `vdu_sprites.h` and `sprites.h`
//! and vdp-gl's bitmap drawing.
//!
//! A bitmap is a view of a buffer's only block: it shares the block, so
//! changes made to the buffer's data in place (adjust, reverse, ...) show
//! the next time it is drawn. Clearing or replacing the buffer removes the
//! bitmap.

use crate::buffers::{ALL_BUFFERS, Block, BlockData};
use crate::draw::{PAINT_SET, Pen};
use crate::matrix;
use crate::text::Rect;
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, graphics_log, packed};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// Buffer ID of bitmap 0, for the 8-bit bitmap IDs of `VDU 23, 27, 0`
/// (agon-vdp's `BUFFERED_BITMAP_BASEID`).
pub const BITMAP_BASE_ID: u16 = 0xFA00;

/// How a bitmap's pixels are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// 4 bytes a pixel: red, green, blue, alpha; alpha 0 is transparent.
    Rgba8888,
    /// 1 byte a pixel, `0bAABBGGRR`; alpha 0 is transparent.
    Rgba2222,
    /// 1 bit a pixel, rows padded to whole bytes, most significant bit
    /// first: set bits are drawn in the colour, which was the graphics
    /// foreground when the bitmap was made.
    Mask(Rgb222),
    /// 1 byte a pixel, written to the screen as it is (a palette index in
    /// paletted modes, `0b..BBGGRR` otherwise), with no transparency or
    /// plotting mode. As vdp-gl, values too big for the mode are not
    /// masked in 16 and 2 colours (see `draw_bitmap`).
    Native,
}

impl Format {
    /// From the format byte of `VDU 23, 27, &21`: unknown ones are
    /// RGBA8888, as agon-vdp.
    fn from_byte(format: u8, mask_colour: Rgb222) -> Self {
        match format {
            1 => Format::Rgba2222,
            2 => Format::Mask(mask_colour),
            3 => Format::Native,
            _ => Format::Rgba8888,
        }
    }

    /// Bytes in a row `width` pixels wide.
    fn row_bytes(self, width: u16) -> usize {
        let w = usize::from(width);
        match self {
            Format::Rgba8888 => w * 4,
            Format::Rgba2222 | Format::Native => w,
            Format::Mask(_) => w.div_ceil(8),
        }
    }
}

/// A bitmap: its size, format and the block holding its pixels.
#[derive(Clone, Debug)]
pub struct Bitmap {
    pub width: u16,
    pub height: u16,
    pub format: Format,
    pub data: Block,
}

/// One pixel of a bitmap, as it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Transparent,
    Colour(Rgb222),
    /// A native pixel value.
    Raw(u8),
}

/// The colour of a FabGL packed `0b..BBGGRR` value.
fn from_bbggrr(v: u8) -> Rgb222 {
    Rgb222::from_levels(v & 3, (v >> 2) & 3, (v >> 4) & 3)
}

/// The pixel a native value `v` sets at `x` in 2 colours: vdp-gl's
/// `VGA2_SETPIXELINROW` takes bit `7 - x % 8` of `-v`, so only 0 and 1 (and
/// 255) do what they should.
fn native_mono(v: u8, x: i32) -> u8 {
    (0u8.wrapping_sub(v) >> (7 - (x & 7))) & 1
}

/// `colour` as an RGBA2222 byte, opaque (`0b11BBGGRR`).
fn to_rgba2222(colour: Rgb222) -> u8 {
    let (r, g, b) = colour.levels();
    0xc0 | (b << 4) | (g << 2) | r
}

impl Bitmap {
    /// Pixel `(x, y)` as RGBA2222 (vdp-gl's `getPixel2222`): native
    /// pixels are transparent black.
    fn pixel2222(&self, x: usize, y: usize) -> u8 {
        let row = y * self.format.row_bytes(self.width);
        let byte = |i: usize| self.data.get(row + i).unwrap_or(0);

        match self.format {
            Format::Rgba8888 => {
                let i = x * 4;
                (byte(i + 3) >> 6) << 6
                    | (byte(i + 2) >> 6) << 4
                    | (byte(i + 1) >> 6) << 2
                    | byte(i) >> 6
            }
            Format::Rgba2222 => byte(x),
            Format::Mask(colour) => {
                if (byte(x >> 3) >> (7 - (x & 7))) & 1 != 0 {
                    to_rgba2222(colour)
                } else {
                    0
                }
            }
            Format::Native => 0,
        }
    }

    /// Pixel `(x, y)`, which must be inside the bitmap.
    fn pixel(&self, x: usize, y: usize) -> Source {
        let row = y * self.format.row_bytes(self.width);
        let byte = |i: usize| self.data.get(row + i).unwrap_or(0);

        match self.format {
            Format::Rgba8888 => {
                let i = x * 4;
                if byte(i + 3) == 0 {
                    Source::Transparent
                } else {
                    Source::Colour(Rgb222::from_levels(
                        byte(i) >> 6,
                        byte(i + 1) >> 6,
                        byte(i + 2) >> 6,
                    ))
                }
            }
            Format::Rgba2222 => {
                let v = byte(x);
                if v & 0xc0 == 0 {
                    Source::Transparent
                } else {
                    Source::Colour(from_bbggrr(v))
                }
            }
            Format::Mask(colour) => {
                if (byte(x >> 3) << (x & 7)) & 0x80 != 0 {
                    Source::Colour(colour)
                } else {
                    Source::Transparent
                }
            }
            Format::Native => Source::Raw(byte(x)),
        }
    }
}

/// The pixel to draw for an RGBA2222 one, `None` if it is transparent;
/// `lut` is [`crate::palette::Palette::bitmap_pixels`].
#[inline(always)]
pub(crate) fn pixel_2222(lut: &[u8; 64], v: u8) -> Option<u8> {
    (v & 0xc0 != 0).then(|| lut[usize::from(v & 0x3f)])
}

/// As [`pixel_2222`], for the four bytes of an RGBA8888 one.
#[inline(always)]
fn pixel_8888(lut: &[u8; 64], [r, g, b, a]: &[AtomicU8; 4]) -> Option<u8> {
    (a.load(Relaxed) != 0).then(|| {
        let (r, g, b) = (r.load(Relaxed), g.load(Relaxed), b.load(Relaxed));
        lut[usize::from(r >> 6 | (g >> 6) << 2 | (b >> 6) << 4)]
    })
}

impl Bitmap {
    /// Whether its pixels are colours: not a mask or native.
    pub(crate) fn has_colours(&self) -> bool {
        matches!(self.format, Format::Rgba2222 | Format::Rgba8888)
    }

    /// A colour bitmap made up as packed pixels, of the values `lut` gives
    /// ([`crate::palette::Palette::bitmap_pixels`]).
    pub(crate) fn packed_image(&self, bpp: u8, lut: &[u8; 64]) -> packed::Image {
        let (w, h) = (usize::from(self.width), usize::from(self.height));
        let pixels = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| match self.pixel(x, y) {
                Source::Colour(c) => {
                    let (r, g, b) = c.levels();
                    Some(lut[usize::from(b << 4 | g << 2 | r)])
                }
                _ => None,
            });

        packed::Image::new(bpp, w, pixels)
    }
}

/// A mouse cursor made from a bitmap (fabgl's `Cursor`): a copy of the
/// bitmap (sharing its data) and the hotspot.
#[derive(Clone, Debug)]
pub struct MouseCursor {
    pub bitmap: Bitmap,
    pub hotspot: (u16, u16),
}

/// How to draw a bitmap: a plotting mode and where to clip.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BitmapPaint {
    /// Plotting mode and clip; its colour is used for every pixel that is
    /// not transparent when `solid` is set (PLOT `&EB`, `&EF`).
    pub pen: Pen,
    pub solid: bool,
}

/// Draw a bitmap made up as `image` over `area`, all on the screen.
#[inline(never)]
pub(crate) fn draw_image<H: Hal>(hal: &mut H, image: &packed::Image, area: Rect) {
    let mut rows = image.rows();
    hal.video_packed_rows(area.y1 as u16..area.y2 as u16 + 1, |row| {
        if let Some(pixels) = rows.next() {
            packed::draw_image_row(row, area.x1 as usize, pixels);
        }
    });
}

impl<H: Hal> RustyVdp<H> {
    /// The bitmap with buffer ID `id`, if there is one.
    pub(crate) fn bitmap(&self, id: u16) -> Option<&Bitmap> {
        self.bitmaps.get(&id)
    }

    /// Forget all bitmaps, and select bitmap 0 (agon-vdp's
    /// `resetBitmaps` and `setCurrentBitmap(BUFFERED_BITMAP_BASEID)`).
    pub(crate) fn reset_bitmaps(&mut self) {
        self.bitmaps.clear();
        self.bitmaps_reset();
        self.sync_hw_sprites();

        self.graphics.char_bitmaps = [ALL_BUFFERS; 256];
        self.graphics.current_bitmap = BITMAP_BASE_ID;
    }

    /// `VDU 23, 0, &92, c, id;`: draw bitmap `id` for character `c`
    /// instead of its glyph; a bitmap that does not exist unmaps it.
    pub(crate) fn map_char_to_bitmap(&mut self, c: u8, id: u16) {
        let id = if self.bitmaps.contains_key(&id) {
            id
        } else {
            ALL_BUFFERS
        };

        self.graphics.char_bitmaps[usize::from(c)] = id;
    }

    /// Characters drawn as bitmap `id` go back to their glyphs.
    pub(crate) fn unmap_bitmap_from_chars(&mut self, id: u16) {
        for m in &mut self.graphics.char_bitmaps {
            if *m == id {
                *m = ALL_BUFFERS;
            }
        }
    }

    /// Draw character `c` at `(x, y)` as its bitmap, if it is mapped to
    /// one that exists: bottom-aligned in the character cell, with no
    /// background, in the text's plotting mode (set) or, for the graphics
    /// cursor, the graphics foreground's, clipped as text is. `false` if it
    /// is not mapped.
    pub(crate) fn draw_char_bitmap(&mut self, c: u8, x: i32, y: i32) -> bool {
        let id = self.graphics.char_bitmaps[usize::from(c)];
        if id == crate::buffers::ALL_BUFFERS {
            return false;
        }

        let Some(height) = self.bitmap(id).map(|b| i32::from(b.height)) else {
            return false;
        };

        let paint = if self.text.graphics_cursor {
            self.graphics.fg_paint
        } else {
            PAINT_SET
        };

        let pen = self.pen(Rgb222::BLACK, paint, self.text.clip);
        self.hide_sprites();
        let y = y + self.text.font_size().1 - height;
        self.draw_bitmap(id, x, y, BitmapPaint { pen, solid: false });
        true
    }

    /// `VDU 23, 27, &40, x, y`: make a mouse cursor from the current
    /// bitmap, with its hotspot at `x, y` (kept inside it). Its ID is the
    /// bitmap's buffer ID; one already made from it is replaced.
    pub(crate) fn make_mouse_cursor(&mut self, hot_x: u8, hot_y: u8) {
        let id = self.graphics.current_bitmap;
        let Some(bitmap) = self.bitmap(id).cloned() else {
            graphics_log!(
                self,
                "vdu_sys_sprites: create mouse cursor failed, bitmap {id} not found\n\r"
            );
            return;
        };

        let hotspot = (
            u16::from(hot_x).min(bitmap.width.saturating_sub(1)),
            u16::from(hot_y).min(bitmap.height.saturating_sub(1)),
        );

        self.mouse
            .cursors
            .insert(id, MouseCursor { bitmap, hotspot });

        self.sync_hw_sprites();
    }

    /// Remove bitmap `id`, and the frames of the sprites that used it
    /// (agon-vdp's `clearBitmap`).
    pub(crate) fn clear_bitmap(&mut self, id: u16) {
        if self.bitmaps.remove(&id).is_some() {
            self.bitmap_removed(id);
            self.sync_hw_sprites();
        }
    }

    /// `VDU 23, 27, &21, w; h; format`: make the current bitmap from its
    /// buffer, which must be one block of exactly the right length
    /// (agon-vdp's `createBitmapFromBuffer`).
    pub(crate) fn create_bitmap_from_buffer(
        &mut self,
        id: u16,
        format: u8,
        width: u16,
        height: u16,
    ) {
        self.clear_bitmap(id);
        self.unmap_bitmap_from_chars(id);

        let format = Format::from_byte(format, self.text.gfg);
        let block = match self.buffers.get(id) {
            Some([block]) => block.clone(),
            Some(_) => {
                graphics_log!(
                    self,
                    "vdu_sys_sprites: buffer {id} is not a singular buffer\n\r"
                );
                return;
            }
            None => {
                graphics_log!(self, "vdu_sys_sprites: buffer {id} not found\n\r");
                return;
            }
        };

        let expected = format.row_bytes(width) * usize::from(height);
        if block.len() != expected {
            graphics_log!(
                self,
                "vdu_sys_sprites: buffer {id} - stream length {} does not match expected length {expected}\n\r",
                block.len()
            );
            return;
        }

        let bitmap = Bitmap {
            width,
            height,
            format,
            data: block,
        };

        self.bitmaps.insert(id, bitmap);

        graphics_log!(
            self,
            "vdu_sys_sprites: bitmap created for bufferId {id}, ({width}x{height})\n\r"
        );
    }

    /// `VDU 23, 27, 1, w; h; data`: receive `w` x `h` RGBA8888 pixels into
    /// the current bitmap's buffer, replacing it, and make the bitmap.
    pub(crate) fn receive_bitmap(&mut self, id: u16, width: u16, height: u16) {
        self.buffer_clear(id);
        let length = 4 * u32::from(width) * u32::from(height);
        if self.buffer_write(id, length) != 0 {
            return;
        }

        self.create_bitmap_from_buffer(id, 0, width, height);
    }

    /// `VDU 23, 27, 2, w; h; r, g, b, a`: make the current bitmap `w` x
    /// `h` pixels of one RGBA8888 colour.
    pub(crate) fn create_solid_bitmap(
        &mut self,
        id: u16,
        width: u16,
        height: u16,
        colour: [u8; 4],
    ) {
        self.buffer_clear(id);
        let pixels = usize::from(width) * usize::from(height);
        let Some(block) = self.create_buffer_block(id, pixels * 4) else {
            return;
        };

        for i in 0..pixels {
            block.write_at(i * 4, &colour);
        }

        self.create_bitmap_from_buffer(id, 0, width, height);
    }

    /// A new writable block of `size` zeros as buffer `id`, which must not
    /// exist (agon-vdp's `bufferCreate`). `None` if it does, if `id` is
    /// 65535 or if there is not the memory.
    fn create_buffer_block(&mut self, id: u16, size: usize) -> Option<Block> {
        if id == ALL_BUFFERS || self.buffers.contains(id) {
            graphics_log!(self, "bufferCreate: buffer {id} reserved or exists\n\r");
            return None;
        }

        let Some(block) = BlockData::try_writable(size) else {
            graphics_log!(self, "bufferCreate: failed to create buffer {id}\n\r");
            return None;
        };

        self.buffers.push(id, block.clone());

        Some(block)
    }

    /// `VDU 23, 27, 1, n, 0; 0;` or `VDU 23, 27, &21, id; 0;`: copy the
    /// screen between the last two points into an RGBA2222 bitmap
    /// (agon-vdp's `createBitmapFromScreen`). As vdp-gl, the copy is cut
    /// at the right and bottom of the current clipping rectangle, leaving
    /// the rest of the bitmap transparent.
    pub(crate) fn create_bitmap_from_screen(&mut self, id: u16) {
        self.buffer_clear(id);
        let r = self.points_rect();
        let (w, h) = (r.width(), r.height());
        if w <= 0 || h <= 0 {
            graphics_log!(self, "vdu_sys_sprites: bitmap {id} - zero size\n\r");
            return;
        }

        let Some(block) = self.create_buffer_block(id, (w * h) as usize) else {
            return;
        };

        self.create_bitmap_from_buffer(id, 1, w as u16, h as u16);

        let clip = self.text.clip;
        let (x2, y2) = ((r.x1 + w - 1).min(clip.x2), (r.y1 + h - 1).min(clip.y2));
        if x2 < r.x1 {
            return;
        }

        let mut row = vec![0u8; (x2 - r.x1 + 1) as usize];
        for y in r.y1..=y2 {
            self.hal.video_read_span(r.x1 as u16, y as u16, &mut row);
            let out: Vec<u8> = row
                .iter()
                .map(|&p| to_rgba2222(self.palette.pixel_colour(p)))
                .collect();
            block.write_at(((y - r.y1) * w) as usize, &out);
        }
    }

    /// Draw bitmap `id` with its top left at `(x, y)` in screen pixels
    /// (vdp-gl's `absDrawBitmap`).
    pub(crate) fn draw_bitmap(&mut self, id: u16, x: i32, y: i32, paint: BitmapPaint) {
        let Some(bitmap) = self.bitmap(id).cloned() else {
            graphics_log!(self, "drawBitmap: bitmap {id} not found\n\r");
            return;
        };

        self.draw_bitmap_data(&bitmap, x, y, paint);
    }

    /// Draw `bitmap` with its top left at `(x, y)` in screen pixels, as
    /// [`RustyVdp::draw_bitmap`].
    pub(crate) fn draw_bitmap_data(&mut self, bitmap: &Bitmap, x: i32, y: i32, paint: BitmapPaint) {
        let pen = paint.pen;
        let area = Rect::new(
            x,
            y,
            x + i32::from(bitmap.width) - 1,
            y + i32::from(bitmap.height) - 1,
        );
        let Some(vis) = area.intersect(&pen.clip) else {
            return;
        };

        // Plain plotting of colour bitmaps: each opaque pixel becomes the
        // pixel value for its colour (Pen::apply in PAINT_SET).
        let plain = pen.paint == PAINT_SET && !paint.solid && bitmap.has_colours();
        if plain
            && vis == area
            && let Some(bpp) = self.hal.video_packed_row(0).map(|r| r.bpp)
            && let Some(image) = self
                .plotted
                .plotted(bitmap, bpp, self.palette.bitmap_pixels())
        {
            draw_image(&mut self.hal, image, vis);
            return;
        }

        if plain && self.draw_bitmap_packed(bitmap, x, y, vis) {
            return;
        }

        let colours = self.palette.colours();
        let native = bitmap.format == Format::Native;

        // A native pixel at an odd x in 16 colours can change the pixel on
        // its left, which may be outside the bitmap or the clip.
        let start = if native && colours == 16 {
            vis.x1 & !1
        } else {
            vis.x1
        };
        let skip = (vis.x1 - start) as usize;
        let mut row = vec![0u8; (vis.x2 - start + 1) as usize];

        let colour_lut = plain.then(|| *self.palette.bitmap_pixels());
        let row_bytes = bitmap.format.row_bytes(bitmap.width);

        for dy in vis.y1..=vis.y2 {
            let (sx, sy) = ((vis.x1 - x) as usize, (dy - y) as usize);

            if let Some(lut) = &colour_lut {
                self.bitmap_row_set(
                    bitmap,
                    sy * row_bytes,
                    sx,
                    lut,
                    &mut row,
                    dy as u16,
                    start as u16,
                );
                self.hal.video_write_span(start as u16, dy as u16, &row);
                continue;
            }

            self.hal.video_read_span(start as u16, dy as u16, &mut row);
            for i in 0..row.len() - skip {
                let screen_x = vis.x1 + i as i32;
                match bitmap.pixel(sx + i, sy) {
                    Source::Transparent => {}
                    Source::Raw(v) => {
                        let j = skip + i;
                        match colours {
                            16 => {
                                row[j] = v & 0x0f;
                                if screen_x & 1 == 1 {
                                    row[j - 1] |= v >> 4;
                                }
                            }
                            2 => row[j] = native_mono(v, screen_x),
                            4 => row[j] = v & 3,
                            _ => row[j] = self.palette.pixel(from_bbggrr(v)),
                        }
                    }
                    Source::Colour(c) => {
                        let p = &mut row[skip + i];
                        *p = self.paint_colour(c, paint, *p);
                    }
                }
            }

            self.hal.video_write_span(start as u16, dy as u16, &row);
        }
    }

    /// Draw the part `vis` (on screen) of a colour bitmap at `(x, y)`
    /// straight into the framebuffer, in PAINT_SET. `false`, having drawn
    /// nothing, if the HAL has no packed rows, or the block is too short.
    fn draw_bitmap_packed(&mut self, bitmap: &Bitmap, x: i32, y: i32, vis: Rect) -> bool {
        let row_bytes = bitmap.format.row_bytes(bitmap.width);
        let pixel_bytes = bitmap.format.row_bytes(1);
        let (sx, sy) = ((vis.x1 - x) as usize, (vis.y1 - y) as usize);
        let (w, h) = (vis.width() as usize, vis.height() as usize);

        let Some(data) = bitmap.data.slice(sy * row_bytes..(sy + h) * row_bytes) else {
            return false;
        };

        let lut = self.palette.bitmap_pixels();
        let mut rows = data.chunks_exact(row_bytes);
        let at = vis.x1 as usize;

        self.hal
            .video_packed_rows(vis.y1 as u16..vis.y2 as u16 + 1, |row| {
                let Some(src) = rows.next() else { return };
                let src = &src[sx * pixel_bytes..(sx + w) * pixel_bytes];

                if pixel_bytes == 1 {
                    packed::draw(row.words, row.bpp, at, src, |b| {
                        pixel_2222(lut, b.load(Relaxed))
                    });
                } else {
                    let (src, _) = src.as_chunks::<4>();
                    packed::draw(row.words, row.bpp, at, src, |p| pixel_8888(lut, p));
                }
            })
    }

    /// One row of a colour bitmap (`row.len()` pixels from `sx`, its bytes
    /// from `offset`) plotted over the screen's pixels in `row`, as
    /// [`RustyVdp::draw_bitmap_data`] does in PAINT_SET: `lut` gives each
    /// colour's pixel value; transparent pixels leave the screen's. The
    /// screen is read only if the row has any.
    #[allow(clippy::too_many_arguments)]
    fn bitmap_row_set(
        &mut self,
        bitmap: &Bitmap,
        offset: usize,
        sx: usize,
        lut: &[u8; 64],
        row: &mut [u8],
        y: u16,
        x: u16,
    ) {
        let data = &bitmap.data;
        let byte = |i: usize| data.get(i).unwrap_or(0);

        match bitmap.format {
            Format::Rgba2222 => {
                let base = offset + sx;
                if (0..row.len()).any(|i| byte(base + i) & 0xc0 == 0) {
                    self.hal.video_read_span(x, y, row);
                }

                for (i, p) in row.iter_mut().enumerate() {
                    let v = byte(base + i);
                    if v & 0xc0 != 0 {
                        *p = lut[usize::from(v & 0x3f)];
                    }
                }
            }
            _ => {
                let base = offset + sx * 4;
                if (0..row.len()).any(|i| byte(base + 4 * i + 3) == 0) {
                    self.hal.video_read_span(x, y, row);
                }

                for (i, p) in row.iter_mut().enumerate() {
                    let o = base + 4 * i;
                    if byte(o + 3) != 0 {
                        let bits = byte(o) >> 6 | (byte(o + 1) >> 6) << 2 | (byte(o + 2) >> 6) << 4;
                        *p = lut[usize::from(bits)];
                    }
                }
            }
        }
    }

    /// A screen pixel `p` with a bitmap pixel of colour `c` drawn on it.
    fn paint_colour(&self, c: Rgb222, paint: BitmapPaint, p: u8) -> u8 {
        let pixel = if paint.solid {
            paint.pen.pixel
        } else {
            self.palette.pixel(c)
        };

        Pen { pixel, ..paint.pen }.apply(p)
    }

    /// Draw bitmap `id` through an affine transform (`fwd`, and its inverse
    /// `inv`), with its top left at `(x, y)` (vdp-gl's
    /// `drawBitmapWithTransform`). Each screen pixel in the transformed
    /// bitmap's bounds (clipped) takes the bitmap pixel the inverse maps it
    /// to. As vdp-gl: native bitmaps draw nothing, and the bounds' last
    /// column and row are left out, so a clip cuts one pixel short.
    fn draw_bitmap_transformed(
        &mut self,
        id: u16,
        (x, y): (i32, i32),
        paint: BitmapPaint,
        fwd: &[f32],
        inv: &[f32],
    ) {
        let Some(bitmap) = self.bitmap(id).cloned() else {
            return;
        };

        let (w, h) = (f32::from(bitmap.width), f32::from(bitmap.height));

        let (mut x1, mut y1, mut x2, mut y2) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for (cx, cy) in [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)] {
            let (tx, ty) = matrix::transform_point(fwd, cx, cy);
            let (tx, ty) = (tx as i32, ty as i32);
            (x1, y1, x2, y2) = (x1.min(tx), y1.min(ty), x2.max(tx), y2.max(ty));
        }

        let clip = paint.pen.clip;
        let x1 = x1.saturating_add(x).max(clip.x1);
        let y1 = y1.saturating_add(y).max(clip.y1);
        let x2 = x2.saturating_add(x).min(clip.x2);
        let y2 = y2.saturating_add(y).min(clip.y2);

        if x2 <= x1 || y2 <= y1 || bitmap.format == Format::Native {
            return;
        }

        let mut row = vec![0u8; (x2 - x1) as usize];
        for sy in y1..y2 {
            self.hal.video_read_span(x1 as u16, sy as u16, &mut row);
            for (p, sx) in row.iter_mut().zip(x1..) {
                let (bx, by) = matrix::transform_point(inv, (sx - x) as f32, (sy - y) as f32);
                if !(0.0..w).contains(&bx) || !(0.0..h).contains(&by) {
                    continue;
                }

                if let Source::Colour(c) = bitmap.pixel(bx as usize, by as usize) {
                    *p = self.paint_colour(c, paint, *p);
                }
            }

            self.hal.video_write_span(x1 as u16, sy as u16, &row);
        }
    }

    /// Buffer `id`'s transform and its inverse (agon-vdp's
    /// `checkTransformBuffer`): 3x3 matrices in its first two blocks. A
    /// buffer of one block gets its inverse worked out and added as a
    /// second. `None` if they are not there.
    pub(crate) fn transform_buffer(&mut self, id: u16) -> Option<(Vec<f32>, Vec<f32>)> {
        const SIZE: usize = 9 * 4;
        let blocks = self.buffers.get(id)?;
        if blocks.len() == 1 {
            if blocks[0].len() < SIZE {
                return None;
            }

            let m = matrix::from_bytes(&blocks[0].to_vec()[..SIZE]);
            let inv = matrix::inverse(&m, 3);
            self.buffers
                .push(id, BlockData::new(matrix::to_bytes(&inv)));
        }

        let blocks = self.buffers.get(id)?;
        if blocks.len() < 2 || blocks[0].len() < SIZE || blocks[1].len() < SIZE {
            return None;
        }

        let m = |b: &Block| matrix::from_bytes(&b.to_vec()[..SIZE]);
        Some((m(&blocks[0]), m(&blocks[1])))
    }

    /// Draw the current bitmap at `(x, y)` (agon-vdp's
    /// `Context::drawBitmap`), through the bitmap transform if there is one
    /// (`VDU 23, 0, &96`). A transform buffer without a transform is
    /// forgotten.
    fn draw_current_bitmap(&mut self, x: i32, y: i32, paint: BitmapPaint) {
        let id = self.graphics.current_bitmap;
        self.hide_sprites();

        let t = self.graphics.bitmap_transform;
        if t != ALL_BUFFERS && self.buffers.contains(t) {
            if let Some((fwd, inv)) = self.transform_buffer(t) {
                self.draw_bitmap_transformed(id, (x, y), paint, &fwd, &inv);
                return;
            }

            graphics_log!(self, "drawBitmap: transform buffer {t} is invalid\n\r");
            self.graphics.bitmap_transform = ALL_BUFFERS;
        }

        self.draw_bitmap(id, x, y, paint);
    }

    /// `&28`: make bitmap `id` (RGBA2222) by transforming bitmap `source`
    /// with the transform in buffer `transform` (agon-vdp's
    /// `bufferTransformBitmap`). Options: 1 resize to the transformed
    /// bounds, 2 a given size, 4 move the bounds' top left to 0, 0.
    pub(crate) fn transform_bitmap(
        &mut self,
        id: u16,
        options: u8,
        transform: u16,
        source: u16,
        size: Option<(u16, u16)>,
    ) {
        let resize = options & 1 != 0;
        let translate = options & 4 != 0;

        let Some(bitmap) = self.bitmap(source).cloned() else {
            graphics_log!(self, "bufferTransformBitmap: bitmap {source} not found\n\r");
            return;
        };

        if !self.buffers.contains(transform) {
            return;
        }

        let Some((fwd, inv)) = self.transform_buffer(transform) else {
            graphics_log!(
                self,
                "bufferTransformBitmap: buffer {transform} not a 2d transform matrix\n\r"
            );
            return;
        };

        let (sw, sh) = (f32::from(bitmap.width), f32::from(bitmap.height));
        let (mut width, mut height) = match size {
            Some((w, h)) => (i32::from(w), i32::from(h)),
            None => (i32::from(bitmap.width), i32::from(bitmap.height)),
        };

        let (mut dx, mut dy) = (0, 0);
        if resize || translate {
            let (mut x1, mut y1, mut x2, mut y2) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for (cx, cy) in [(0.0, 0.0), (sw, 0.0), (sw, sh), (0.0, sh)] {
                let (tx, ty) = matrix::transform_point(&fwd, cx, cy);
                let (tx, ty) = (tx as i32, ty as i32);
                (x1, y1, x2, y2) = (x1.min(tx), y1.min(ty), x2.max(tx), y2.max(ty));
            }

            if resize && size.is_none() {
                width = x2
                    .saturating_sub(if translate { x1 } else { 0 })
                    .saturating_add(1);
                height = y2
                    .saturating_sub(if translate { y1 } else { 0 })
                    .saturating_add(1);
            }

            if translate {
                (dx, dy) = (x1, y1);
            }
        }

        let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
            graphics_log!(
                self,
                "bufferTransformBitmap: failed to create buffer {id}\n\r"
            );
            return;
        };

        let Some(block) = BlockData::try_writable(usize::from(w) * usize::from(h)) else {
            graphics_log!(
                self,
                "bufferTransformBitmap: failed to create buffer {id}\n\r"
            );
            return;
        };

        let mut data = Vec::with_capacity(usize::from(w) * usize::from(h));
        for y in 0..height {
            for x in 0..width {
                let (bx, by) =
                    matrix::transform_point(&inv, x as f32 + dx as f32, y as f32 + dy as f32);
                let inside = (0.0..sw).contains(&bx) && (0.0..sh).contains(&by);

                data.push(if inside {
                    bitmap.pixel2222(bx as usize, by as usize)
                } else {
                    0
                });
            }
        }

        block.write_at(0, &data);

        self.buffer_clear(id);
        self.buffers.push(id, block);
        self.create_bitmap_from_buffer(id, 1, w, h);
    }

    /// PLOT `&E8`-`&EF`: draw the current bitmap at the last point, its
    /// bottom left there in logical coordinates or its top left in screen
    /// pixels (agon-vdp's `plotBitmap`). Modes 1 and 5 draw it in the
    /// foreground plotting mode, 2 and 6 invert, and 3 and 7 draw every
    /// pixel that is not transparent in the background colour and mode.
    pub(crate) fn plot_bitmap(&mut self, mode: u8) {
        let id = self.graphics.current_bitmap;
        let Some(height) = self.bitmap(id).map(|b| i32::from(b.height)) else {
            graphics_log!(self, "drawBitmap: bitmap {id} not found\n\r");
            return;
        };

        let (x, y) = (i32::from(self.graphics.p1.0), i32::from(self.graphics.p1.1));
        let y = if self.graphics.logical_coords {
            y + 1 - height
        } else {
            y
        };

        let paint = BitmapPaint {
            pen: self.plot_pen(mode),
            solid: mode & 3 == 3,
        };

        self.draw_current_bitmap(x, y, paint);
    }

    /// `VDU 23, 27, 3, x; y;`: draw the current bitmap with its top left
    /// at `(x, y)` in screen pixels (not moved by the origin), as it is,
    /// clipped to the current clipping rectangle.
    pub(crate) fn draw_current_bitmap_at(&mut self, x: u16, y: u16) {
        let pen = self.pen(Rgb222::BLACK, PAINT_SET, self.text.clip);
        let paint = BitmapPaint { pen, solid: false };
        self.draw_current_bitmap(x.into(), y.into(), paint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_lengths() {
        assert_eq!(Format::Rgba8888.row_bytes(3), 12);
        assert_eq!(Format::Rgba2222.row_bytes(3), 3);
        assert_eq!(Format::Native.row_bytes(3), 3);
        assert_eq!(Format::Mask(Rgb222::WHITE).row_bytes(9), 2);
    }

    #[test]
    fn packed_colours() {
        // 0bAABBGGRR: red is the low bits.
        assert_eq!(from_bbggrr(0b11_00_00_11), Rgb222::from_levels(3, 0, 0));
        assert_eq!(from_bbggrr(0b00_11_01_00), Rgb222::from_levels(0, 1, 3));

        let c = Rgb222::from_levels(1, 2, 3);
        assert_eq!(from_bbggrr(to_rgba2222(c)), c);
        assert_eq!(to_rgba2222(c) & 0xc0, 0xc0);
    }

    #[test]
    fn pixels() {
        let bitmap = |format, data: Vec<u8>| Bitmap {
            width: 2,
            height: 1,
            format,
            data: BlockData::new(data),
        };

        let b = bitmap(Format::Rgba8888, vec![255, 0, 0, 255, 0, 255, 0, 0]);
        assert_eq!(b.pixel(0, 0), Source::Colour(Rgb222::from_levels(3, 0, 0)));
        assert_eq!(b.pixel(1, 0), Source::Transparent);

        let b = bitmap(Format::Mask(Rgb222::WHITE), vec![0b0100_0000]);
        assert_eq!(b.pixel(0, 0), Source::Transparent);
        assert_eq!(b.pixel(1, 0), Source::Colour(Rgb222::WHITE));

        let b = bitmap(Format::Native, vec![7, 0]);
        assert_eq!(b.pixel(0, 0), Source::Raw(7));
    }

    #[test]
    fn native_mono_pixels() {
        assert!((0..8).all(|x| native_mono(0, x) == 0 && native_mono(1, x) == 1));
        // -2 is 0b1111_1110: the last pixel of each byte is 0.
        assert_eq!(native_mono(2, 6), 1);
        assert_eq!(native_mono(2, 7), 0);
    }
}
