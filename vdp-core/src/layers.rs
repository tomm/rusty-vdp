//! The tile engine (`VDU 23, 0, &C2`), as agon-vdp's `vdu_layers.h`: read
//! only while VDP variable `&0300` (`TESTFLAG_TILE_ENGINE`) is set.
//!
//! - Tile banks 0-3: 256 tiles each, 8x8 pixels of RGBA2222 (`0bAABBGGRR`,
//!   alpha 0 transparent).
//! - Tile map 0: 32, 64 or 128 tiles each way, a tile ID and attribute per
//!   cell. Attribute bits 0-1 flip the tile (bit 0 in X, bit 1 in Y), bits
//!   2-3 are its tile bank. Tile 0 is never drawn.
//! - Tile layer 0: a screen-sized window (80x60, 80x30, 40x30 or 40x25
//!   tiles) onto the map, scrolled by whole tiles (wrapping round the map)
//!   and 0-7 pixels more. Drawing renders the window into the layer's
//!   buffer, then draws the buffer at the screen's top left.
//!
//! Only bank, map and layer 0's checks decide whether anything is drawn, as
//! in agon-vdp; where agon-vdp would read or write memory it does not own
//! (see PLATFORM-VDP-BUGS.md), nothing is drawn instead.
//!
//! The commands draw as `VDU 23, 27, 3` draws a bitmap: plotting mode set,
//! clipped to vdp-gl's clipping rectangle.

use crate::bitmaps::{Bitmap, BitmapPaint, Format};
use crate::buffers::{Block, BlockData};
use crate::draw::PAINT_SET;
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, graphics_log};

/// VDP variable that enables the tile engine commands.
pub(crate) const TESTFLAG_TILE_ENGINE: u16 = 0x0300;

const TILEBANK_INIT: u8 = 0x00;
const TILEBANK_LOAD: u8 = 0x01;
const TILEBANK_DRAW: u8 = 0x06;
const TILEBANK_FREE: u8 = 0x07;
const TILEMAP_INIT: u8 = 0x10;
const TILEMAP_SET_TILE: u8 = 0x11;
const TILEMAP_FREE: u8 = 0x17;
const TILELAYER_INIT: u8 = 0x18;
const TILELAYER_SET_SCROLL: u8 = 0x1A;
const TILELAYER_UPDATE_LAYERBUFFER: u8 = 0x1C;
const TILELAYER_DRAW_LAYERBUFFER: u8 = 0x1D;
const TILELAYER_DRAW: u8 = 0x1E;
const TILELAYER_FREE: u8 = 0x1F;

/// Bytes in a tile: 8x8 pixels, one byte each.
const TILE_BYTES: usize = 64;
/// Tiles in a bank.
const BANK_TILES: usize = 256;

/// Map sizes (`TILEMAP_INIT`'s size byte), width by height in tiles.
const MAP_SIZES: [(u8, u8); 9] = [
    (32, 32),
    (32, 64),
    (32, 128),
    (64, 32),
    (64, 64),
    (64, 128),
    (128, 32),
    (128, 64),
    (128, 128),
];

/// Layer sizes (`TILELAYER_INIT`'s size byte), width by height in tiles.
const LAYER_SIZES: [(u8, u8); 4] = [(80, 60), (80, 30), (40, 30), (40, 25)];

/// `size` zero bytes, or `None` if there is not the memory.
fn try_zeroed(size: usize) -> Option<Box<[u8]>> {
    let mut v = Vec::new();
    v.try_reserve_exact(size).ok()?;
    v.resize(size, 0);

    Some(v.into_boxed_slice())
}

/// A tile map cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tile {
    id: u8,
    attribute: u8,
}

/// Tile map 0.
#[derive(Debug)]
struct TileMap {
    width: u8,
    height: u8,
    /// Column by column (agon-vdp's `tileMap0[x][y]`).
    tiles: Vec<Tile>,
}

impl TileMap {
    /// The tile at `(x, y)`, if it is in the map.
    fn get(&self, x: u8, y: u8) -> Option<Tile> {
        if x >= self.width || y >= self.height {
            return None;
        }

        Some(self.tiles[usize::from(x) * usize::from(self.height) + usize::from(y)])
    }
}

/// Tile layer 0's window onto the map.
#[derive(Clone, Copy, Debug, Default)]
struct TileLayer {
    width: u8,
    height: u8,
    /// The map tile at the layer's top left, and how many pixels of it are
    /// scrolled off the left and top (0-7).
    source_x: u8,
    source_y: u8,
    x_offset: u8,
    y_offset: u8,
}

/// The tile engine's state. It is kept through mode changes, as agon-vdp's.
#[derive(Debug, Default)]
pub(crate) struct Layers {
    banks: [Option<Box<[u8]>>; 4],
    map: Option<TileMap>,
    layer: TileLayer,
    /// Set by the first `TILELAYER_INIT`, and never cleared (agon-vdp's
    /// `tileLayer0init`).
    layer_init: bool,
    /// The rendered layer, `width * 8` by `height * 8` pixels of RGBA2222;
    /// `None` once freed.
    layer_buffer: Option<Block>,
}

impl Layers {
    /// Render the layer's window onto the map into its buffer (agon-vdp's
    /// `vdu_sys_layers_tilelayer_update_layerbuffer`).
    fn render(&self) {
        let (Some(map), Some(buffer)) = (&self.map, &self.layer_buffer) else {
            return;
        };

        let l = self.layer;
        let (w, h) = (i32::from(l.width), i32::from(l.height));
        let (pw, ph) = (w * 8, h * 8);

        for i in 0..buffer.len() {
            buffer.set(i, 0);
        }

        let (ox, oy) = (i32::from(l.x_offset), i32::from(l.y_offset));
        let mut sx = if l.source_x < map.width {
            l.source_x
        } else {
            0
        };
        let mut sy = if l.source_y < map.height {
            l.source_y
        } else {
            0
        };

        // One more row and column than the layer, for the parts scrolled in.
        for ty in 0..=h {
            for tx in 0..=w {
                // A column past the map's edge, possible only after the map
                // is made again smaller, is out of agon-vdp's bounds.
                if let Some(tile) = map.get(sx, sy)
                    && tile.id != 0
                    && let Some(bank) = &self.banks[usize::from((tile.attribute >> 2) & 3)]
                {
                    let flip = tile.attribute & 3;
                    let src = &bank[usize::from(tile.id) * TILE_BYTES..][..TILE_BYTES];

                    // As agon-vdp: a tile flipped in X only, in the top row's
                    // first and last columns, starts at its row `x_offset`
                    // rather than `y_offset` (rows above `y_offset` would go
                    // before the buffer: they are left out).
                    let first_row = if ty == 0 && flip == 1 && (tx == 0 || tx == w) {
                        ox.max(oy)
                    } else {
                        0
                    };

                    for py in first_row..8 {
                        let dy = ty * 8 - oy + py;
                        if !(0..ph).contains(&dy) {
                            continue;
                        }

                        let src_y = if flip & 2 != 0 { 7 - py } else { py } as usize;
                        for px in 0..8 {
                            let dx = tx * 8 - ox + px;
                            if !(0..pw).contains(&dx) {
                                continue;
                            }

                            let src_x = if flip & 1 != 0 { 7 - px } else { px } as usize;
                            buffer.set((dy * pw + dx) as usize, src[src_y * 8 + src_x]);
                        }
                    }
                }
                sx = sx.wrapping_add(1);
                if sx == map.width {
                    sx = 0;
                }
            }

            // As agon-vdp, each row after the first starts at the column
            // set, even if that is past the map's edge.
            sx = l.source_x;
            sy += 1;
            if sy == map.height {
                sy = 0;
            }
        }
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &C2, command, <args>`: the tile engine (agon-vdp's
    /// `vdu_sys_layers`). Unknown commands read nothing more.
    pub(crate) fn vdu_sys_layers(&mut self) {
        let Some(cmd) = self.read_byte_t() else {
            return;
        };

        match cmd {
            // bank, bit depth (0: 64 colours, the only one), 2 reserved
            TILEBANK_INIT => {
                let mut a = [0; 4];
                if self.read_bytes_t(&mut a) == 0 {
                    self.tilebank_init(a[0], a[1]);
                }
            }

            // bank, tile, 64 pixels
            TILEBANK_LOAD => {
                let (Some(bank), Some(id)) = (self.read_byte_t(), self.read_byte_t()) else {
                    return;
                };

                // As agon-vdp, the pixels are not read if the bank does not
                // exist: they are VDU commands.
                if !self
                    .layers
                    .banks
                    .get(usize::from(bank))
                    .is_some_and(Option::is_some)
                {
                    graphics_log!(self, "tilebank_load: bank {bank} not initialised\n\r");
                    return;
                }

                let mut pixels = [0; TILE_BYTES];
                if self.read_bytes_t(&mut pixels) != 0 {
                    return;
                }

                if let Some(data) = &mut self.layers.banks[usize::from(bank)] {
                    let at = usize::from(id) * TILE_BYTES;
                    data[at..at + TILE_BYTES].copy_from_slice(&pixels);
                }
            }
            // bank, tile, palette, x, y (in tiles), x offset, y offset,
            // attribute
            TILEBANK_DRAW => {
                let mut a = [0; 8];
                if self.read_bytes_t(&mut a) == 0 {
                    let [bank, id, _palette, x, y, ox, oy, attribute] = a;
                    self.tilebank_draw(bank, id, (x, y), (ox, oy), attribute);
                }
            }

            TILEBANK_FREE => {
                if let Some(bank) = self.read_byte_t()
                    && let Some(b) = self.layers.banks.get_mut(usize::from(bank))
                {
                    *b = None;
                }
            }

            // map, size, 2 reserved
            TILEMAP_INIT => {
                let mut a = [0; 4];
                if self.read_bytes_t(&mut a) == 0 {
                    self.tilemap_init(a[0], a[1]);
                }
            }

            // map, x, y, tile, attribute
            TILEMAP_SET_TILE => {
                let mut a = [0; 5];
                if self.read_bytes_t(&mut a) == 0
                    && a[0] == 0
                    && let Some(map) = &mut self.layers.map
                    && a[1] < map.width
                    && a[2] < map.height
                {
                    let i = usize::from(a[1]) * usize::from(map.height) + usize::from(a[2]);
                    map.tiles[i] = Tile {
                        id: a[3],
                        attribute: a[4],
                    };
                }
            }

            TILEMAP_FREE => {
                if self.read_byte_t() == Some(0) {
                    self.layers.map = None;
                }
            }

            // layer, size, tile size (8x8, the only one), 1 reserved
            TILELAYER_INIT => {
                let mut a = [0; 4];
                if self.read_bytes_t(&mut a) == 0 {
                    self.tilelayer_init(a[0], a[1]);
                }
            }

            // layer, x, y (the map tile at the top left), x offset, y offset
            TILELAYER_SET_SCROLL => {
                let mut a = [0; 5];
                if self.read_bytes_t(&mut a) == 0 {
                    self.tilelayer_set_scroll(a[0], a[1], a[2], a[3], a[4]);
                }
            }

            TILELAYER_UPDATE_LAYERBUFFER => {
                if let Some(layer) = self.read_byte_t()
                    && self.layer_ready(layer)
                {
                    self.layers.render();
                }
            }

            TILELAYER_DRAW_LAYERBUFFER => {
                if let Some(layer) = self.read_byte_t()
                    && self.layer_ready(layer)
                {
                    self.draw_layer();
                }
            }

            TILELAYER_DRAW => {
                if let Some(layer) = self.read_byte_t()
                    && self.layer_ready(layer)
                {
                    self.layers.render();
                    self.draw_layer();
                }
            }

            TILELAYER_FREE => {
                if self.read_byte_t() == Some(0) {
                    self.layers.layer_buffer = None;
                }
            }
            _ => graphics_log!(self, "vdu_sys_layers: command {cmd} not implemented\n\r"),
        }
    }

    /// Make bank `bank` again, all zeros (transparent).
    fn tilebank_init(&mut self, bank: u8, bit_depth: u8) {
        if bit_depth != 0 {
            return;
        }

        let Some(b) = self.layers.banks.get_mut(usize::from(bank)) else {
            return;
        };

        *b = None;
        *b = try_zeroed(BANK_TILES * TILE_BYTES);

        if b.is_none() {
            graphics_log!(self, "tilebank_init: out of memory\n\r");
        }
    }

    /// Draw tile `id` of bank `bank` (flipped by `attribute` bits 0-1) at
    /// tile position `(x, y)`, less `(ox, oy)` pixels.
    fn tilebank_draw(
        &mut self,
        bank: u8,
        id: u8,
        (x, y): (u8, u8),
        (ox, oy): (u8, u8),
        attribute: u8,
    ) {
        if id == 0 || bank > 3 {
            return;
        }

        // As agon-vdp, bank 3 is drawn only if bank 2 exists.
        let checked = if bank == 3 { 2 } else { bank };
        if self.layers.banks[usize::from(checked)].is_none() {
            return;
        }

        let Some(data) = &self.layers.banks[usize::from(bank)] else {
            return;
        };

        let src = &data[usize::from(id) * TILE_BYTES..][..TILE_BYTES];
        let mut tile = vec![0; TILE_BYTES];
        for (i, p) in tile.iter_mut().enumerate() {
            let (mut px, mut py) = (i % 8, i / 8);
            if attribute & 1 != 0 {
                px = 7 - px;
            }
            if attribute & 2 != 0 {
                py = 7 - py;
            }
            *p = src[py * 8 + px];
        }

        let bitmap = Bitmap {
            width: 8,
            height: 8,
            format: Format::Rgba2222,
            data: BlockData::new(tile),
        };

        let x = i32::from(x) * 8 - i32::from(ox);
        let y = i32::from(y) * 8 - i32::from(oy);

        self.draw_tile_bitmap(&bitmap, x, y);
    }

    /// Make map 0 again, `size` one of [`MAP_SIZES`], all tile 0. As
    /// agon-vdp, the old map is freed even if the size is not valid.
    fn tilemap_init(&mut self, map: u8, size: u8) {
        if map != 0 {
            return;
        }

        self.layers.map = None;
        let Some(&(width, height)) = MAP_SIZES.get(usize::from(size)) else {
            return;
        };

        let cells = usize::from(width) * usize::from(height);
        let mut tiles = Vec::new();
        if tiles.try_reserve_exact(cells).is_err() {
            graphics_log!(self, "tilemap_init: out of memory\n\r");
            return;
        }

        tiles.resize(cells, Tile::default());
        self.layers.map = Some(TileMap {
            width,
            height,
            tiles,
        });
    }

    /// Make layer 0 again, `size` one of [`LAYER_SIZES`], scrolled to the
    /// map's top left, with its buffer clear.
    fn tilelayer_init(&mut self, layer: u8, size: u8) {
        let Some(&(width, height)) = LAYER_SIZES.get(usize::from(size)) else {
            return;
        };

        if layer != 0 {
            return;
        }

        self.layers.layer = TileLayer {
            width,
            height,
            ..TileLayer::default()
        };

        self.layers.layer_buffer = None;
        let pixels = usize::from(width) * 8 * usize::from(height) * 8;
        self.layers.layer_buffer = BlockData::try_writable(pixels);
        if self.layers.layer_buffer.is_none() {
            graphics_log!(self, "tilelayer_init: out of memory\n\r");
        }

        self.layers.layer_init = true;
    }

    /// Scroll layer 0: map tile `(x, y)` at its top left (0 if outside the
    /// map), `(ox, oy)` pixels of it off the left and top (0 if over 7).
    fn tilelayer_set_scroll(&mut self, layer: u8, x: u8, y: u8, ox: u8, oy: u8) {
        if layer != 0 || !self.layers.layer_init {
            return;
        }

        let Some(map) = &self.layers.map else { return };
        let l = &mut self.layers.layer;
        l.source_x = if x < map.width { x } else { 0 };
        l.source_y = if y < map.height { y } else { 0 };
        l.x_offset = if ox > 7 { 0 } else { ox };
        l.y_offset = if oy > 7 { 0 } else { oy };
    }

    /// Whether layer `layer` can be rendered and drawn: layer 0, made, with
    /// map 0 and tile bank 0.
    fn layer_ready(&self, layer: u8) -> bool {
        let l = &self.layers;
        layer == 0 && l.layer_init && l.map.is_some() && l.banks[0].is_some()
    }

    /// Draw layer 0's buffer at the screen's top left.
    fn draw_layer(&mut self) {
        let Some(data) = self.layers.layer_buffer.clone() else {
            graphics_log!(self, "tilelayer_draw: layer 0 freed\n\r");
            return;
        };

        let bitmap = Bitmap {
            width: u16::from(self.layers.layer.width) * 8,
            height: u16::from(self.layers.layer.height) * 8,
            format: Format::Rgba2222,
            data,
        };

        self.draw_tile_bitmap(&bitmap, 0, 0);
    }

    /// Draw a tile engine bitmap at `(x, y)` in screen pixels.
    fn draw_tile_bitmap(&mut self, bitmap: &Bitmap, x: i32, y: i32) {
        self.hide_sprites();
        let pen = self.pen(Rgb222::BLACK, PAINT_SET, self.text.clip);
        let paint = BitmapPaint { pen, solid: false };
        self.draw_bitmap_data(bitmap, x, y, paint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestHal, booted_vdp};

    fn layers(args: &[u8]) -> Vec<u8> {
        [&[23, 0, 0xC2][..], args].concat()
    }

    /// A VDP in mode 8 with the tile engine on, bank 0 made, and tile 1 of
    /// it loaded: pixel `(x, y)` is RGBA2222 `0xC0 | y * 8 + x` (opaque),
    /// but for `(0, 0)`, transparent.
    fn vdp_with_tile() -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0xF8, 0x00, 0x03, 1, 0]);
        vdp.write_vdu(&layers(&[0, 0, 0, 0, 0]));

        let pixels: Vec<u8> = (0..64).map(|i| if i == 0 { 0 } else { 0xC0 | i }).collect();
        vdp.write_vdu(&layers(&[[1, 0, 1].as_slice(), &pixels].concat()));
        vdp
    }

    /// The colour RGBA2222 tile pixel `(x, y)` of [`vdp_with_tile`]'s tile
    /// 1 shows as, or `None` for the transparent one.
    fn tile_colour(x: usize, y: usize) -> Option<Rgb222> {
        let v = (y * 8 + x) as u8;
        (v != 0).then(|| Rgb222::from_levels(v & 3, (v >> 2) & 3, (v >> 4) & 3))
    }

    #[test]
    fn disabled_without_the_test_flag() {
        let mut vdp = booted_vdp(&[]);

        // Bank init's arguments are text.
        vdp.write_vdu(&layers(&[0, b'A', b'B', b'C', b'D']));
        assert!(vdp.layers.banks[0].is_none());
        assert!(crate::tests::text(&mut vdp)[0].starts_with("ABCD"));
    }

    #[test]
    fn load_into_missing_bank_leaves_pixels_as_vdu() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0xF8, 0x00, 0x03, 1, 0]);

        vdp.write_vdu(&layers(&[1, 1, 5, b'H', b'i']));
        assert!(crate::tests::text(&mut vdp)[0].starts_with("Hi"));
    }

    #[test]
    fn draw_a_tile_flipped() {
        let mut vdp = vdp_with_tile();
        // Tile 1 at tile (2, 3) less (1, 2) pixels, flipped in X and Y.
        vdp.write_vdu(&layers(&[6, 0, 1, 0, 2, 3, 1, 2, 3]));
        for y in 0..8 {
            for x in 0..8 {
                let want = tile_colour(7 - x, 7 - y).unwrap_or(Rgb222::BLACK);
                assert_eq!(
                    vdp.hal().pixel(15 + x as u16, 22 + y as u16),
                    want,
                    "{x},{y}"
                );
            }
        }

        assert_eq!(vdp.hal().pixel(14, 22), Rgb222::BLACK);
        // Tile 0 is never drawn; bank 3 needs bank 2.
        vdp.write_vdu(&layers(&[0, 3, 0, 0, 0]));
        let pixels: Vec<u8> = vec![0xFF; 64];
        vdp.write_vdu(&layers(&[[1, 3, 1].as_slice(), &pixels].concat()));
        vdp.write_vdu(&layers(&[6, 3, 1, 0, 0, 0, 0, 0, 0]));
        assert_eq!(vdp.hal().pixel(1, 1), Rgb222::BLACK);

        vdp.write_vdu(&layers(&[0, 2, 0, 0, 0]));
        vdp.write_vdu(&layers(&[6, 3, 1, 0, 0, 0, 0, 0, 0]));
        assert_eq!(vdp.hal().pixel(1, 1), Rgb222::WHITE);
    }

    /// Map 32x32 with tile 1 at map (1, 1) flipped by `flip`, and a 40x30
    /// layer scrolled to map (1, 1) less `(ox, oy)`, drawn.
    fn layer_drawn(flip: u8, ox: u8, oy: u8) -> RustyVdp<TestHal> {
        let mut vdp = vdp_with_tile();
        vdp.write_vdu(&layers(&[0x10, 0, 0, 0, 0]));
        vdp.write_vdu(&layers(&[0x11, 0, 1, 1, 1, flip]));
        vdp.write_vdu(&layers(&[0x18, 0, 2, 0, 0]));
        vdp.write_vdu(&layers(&[0x1A, 0, 1, 1, ox, oy]));
        vdp.write_vdu(&layers(&[0x1E, 0]));
        vdp
    }

    #[test]
    fn layer_scrolls_and_clips() {
        let vdp = &mut layer_drawn(0, 3, 2);
        for y in 0..6 {
            for x in 0..5 {
                let want = tile_colour(x + 3, y + 2).unwrap_or(Rgb222::BLACK);
                assert_eq!(vdp.hal().pixel(x as u16, y as u16), want, "{x},{y}");
            }
        }

        assert_eq!(vdp.hal().pixel(5, 0), Rgb222::BLACK);
        assert_eq!(vdp.hal().pixel(0, 6), Rgb222::BLACK);
    }

    #[test]
    fn layer_wraps_round_the_map() {
        let mut vdp = vdp_with_tile();
        vdp.write_vdu(&layers(&[0x10, 0, 0, 0, 0]));
        vdp.write_vdu(&layers(&[0x11, 0, 0, 0, 1, 0]));
        vdp.write_vdu(&layers(&[0x18, 0, 2, 0, 0]));

        // Map column 0 comes again 32 tiles to the right of map column 20.
        vdp.write_vdu(&layers(&[0x1A, 0, 20, 0, 0, 0]));
        vdp.write_vdu(&layers(&[0x1E, 0]));

        assert_eq!(vdp.hal().pixel(12 * 8 + 1, 1), tile_colour(1, 1).unwrap());
    }

    #[test]
    fn flip_x_top_left_starts_at_row_x_offset() {
        // Flipped in X: rows 2 and 3 (from y offset 2 up to x offset 4) are
        // left out.
        let vdp = &mut layer_drawn(1, 4, 2);

        for y in 0..6 {
            for x in 0..4 {
                let want = if y + 2 < 4 {
                    Rgb222::BLACK
                } else {
                    tile_colour(7 - (x + 4), y + 2).unwrap_or(Rgb222::BLACK)
                };
                assert_eq!(vdp.hal().pixel(x as u16, y as u16), want, "{x},{y}");
            }
        }

        // Flipped in X and Y: all there.
        let vdp = &mut layer_drawn(3, 4, 2);
        assert_eq!(vdp.hal().pixel(0, 0), tile_colour(3, 5).unwrap());
    }

    #[test]
    fn layer_needs_bank_0_and_map() {
        let mut vdp = layer_drawn(0, 0, 0);
        vdp.write_vdu(&[12]);

        vdp.write_vdu(&layers(&[0x07, 0]));
        vdp.write_vdu(&layers(&[0x1E, 0]));

        assert_eq!(vdp.hal().pixel(1, 1), Rgb222::BLACK);
    }
}
