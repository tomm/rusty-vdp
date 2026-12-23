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
//! Here, the layer's buffer is the map's cells in the window, drawn straight
//! from the tiles, which are kept made up as the screen's pixels. Only if a
//! tile in it changes is it rendered, as it was, to pixels.
//!
//! Only bank, map and layer 0's checks decide whether anything is drawn, as
//! in agon-vdp; where agon-vdp would read or write memory it does not own
//! (see PLATFORM-VDP-BUGS.md), nothing is drawn instead.
//!
//! The commands draw as `VDU 23, 27, 3` draws a bitmap: plotting mode set,
//! clipped to vdp-gl's clipping rectangle.

use crate::bitmaps::{Bitmap, BitmapPaint, Format, pixel_2222};
use crate::buffers::BlockData;
use crate::draw::PAINT_SET;
use crate::text::Rect;
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, graphics_log, packed};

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
/// Words in a tile, two to a row: pixel 0 in the lowest byte.
const TILE_WORDS: usize = TILE_BYTES / 4;
/// A tile that shows nothing.
const NO_TILE: &packed::TileRows = &[[0; 2]; 8];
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

/// `size` zero words, or `None` if there is not the memory.
fn try_zeroed(size: usize) -> Option<Box<[u32]>> {
    let mut v = Vec::new();
    v.try_reserve_exact(size).ok()?;
    v.resize(size, 0);

    Some(v.into_boxed_slice())
}

/// A tile bank.
#[derive(Debug)]
struct Bank {
    /// RGBA2222 pixels, [`TILE_WORDS`] to a tile.
    pixels: Box<[u32]>,
    /// The tiles made up for drawing on the screen: as many as have been
    /// drawn need be valid. Empty until any is.
    packed: Vec<packed::TileRows>,
    valid: Vec<bool>,
}

impl Bank {
    /// One of transparent tiles.
    fn new() -> Option<Self> {
        Some(Bank {
            pixels: try_zeroed(BANK_TILES * TILE_WORDS)?,
            packed: Vec::new(),
            valid: Vec::new(),
        })
    }

    /// Tile `id`'s pixels.
    fn tile(&self, id: u8) -> &[u32] {
        &self.pixels[usize::from(id) * TILE_WORDS..][..TILE_WORDS]
    }

    /// Set tile `id`'s pixels.
    fn load(&mut self, id: u8, pixels: &[u8; TILE_BYTES]) {
        let tile = &mut self.pixels[usize::from(id) * TILE_WORDS..][..TILE_WORDS];
        packed::write(tile, 8, 0, pixels);

        if let Some(valid) = self.valid.get_mut(usize::from(id)) {
            *valid = false;
        }
    }

    /// Make up tile `id` for drawing at `bpp` bits a pixel, if it is not.
    /// `false` if there is not the memory.
    #[inline]
    fn pack(&mut self, id: u8, bpp: u8, lut: &[u8; 64]) -> bool {
        self.valid.get(usize::from(id)) == Some(&true) || self.pack_now(id, bpp, lut)
    }

    #[cold]
    fn pack_now(&mut self, id: u8, bpp: u8, lut: &[u8; 64]) -> bool {
        if self.packed.is_empty() {
            if self.packed.try_reserve_exact(BANK_TILES).is_err()
                || self.valid.try_reserve_exact(BANK_TILES).is_err()
            {
                return false;
            }
            self.packed.resize(BANK_TILES, *NO_TILE);
            self.valid.resize(BANK_TILES, false);
        }

        let tile = self.tile(id);
        let made = packed::pack_tile(bpp, |x, y| {
            pixel_2222(lut, packed::pixel(tile, 8, y * 8 + x))
        });
        self.packed[usize::from(id)] = made;
        self.valid[usize::from(id)] = true;
        true
    }
}

/// A tile map cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tile {
    id: u8,
    attribute: u8,
}

impl Tile {
    /// The number of its tile bank.
    fn bank(self) -> usize {
        usize::from((self.attribute >> 2) & 3)
    }

    /// Whether it is flipped: bit 0 in X, bit 1 in Y.
    fn flip(self) -> u8 {
        self.attribute & 3
    }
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
    /// The map tile at the layer's top left, and how many pixels of it are
    /// scrolled off the left and top (0-7).
    source_x: u8,
    source_y: u8,
    x_offset: u8,
    y_offset: u8,
}

/// Tile layer 0 as last rendered.
#[derive(Debug)]
struct LayerBuffer {
    /// The map's cells, row by row: one more each way than the layer has,
    /// for the parts scrolled in. Tile 0 where the map has none.
    cells: Vec<Tile>,
    /// Cells in a row.
    columns: usize,
    /// Where the layer's top left is in it, in pixels (0-7).
    x: usize,
    y: usize,
    /// The cells' RGBA2222 pixels, four to a word, if `rendered`.
    pixels: Box<[u32]>,
    rendered: bool,
}

impl LayerBuffer {
    /// One for a layer of `width` x `height` tiles, all transparent.
    fn new(width: u8, height: u8) -> Option<Self> {
        let columns = usize::from(width) + 1;
        let size = columns * (usize::from(height) + 1);

        let mut cells = Vec::new();
        cells.try_reserve_exact(size).ok()?;
        cells.resize(size, Tile::default());

        Some(LayerBuffer {
            cells,
            columns,
            x: 0,
            y: 0,
            pixels: try_zeroed(size * TILE_WORDS)?,
            rendered: false,
        })
    }

    /// The layer's size in pixels.
    fn size(&self) -> (usize, usize) {
        let rows = self.cells.len() / self.columns;
        ((self.columns - 1) * 8, (rows - 1) * 8)
    }

    /// Whether the cell at `column` of the top row leaves out its pixel row
    /// `y`. As agon-vdp: a tile flipped in X only, in the top row's first
    /// and last columns, starts at its row `x_offset` rather than `y_offset`
    /// (rows above `y_offset` would go before the buffer: they are left
    /// out).
    fn left_out(&self, column: usize, y: usize) -> bool {
        (column == 0 || column == self.columns - 1) && self.cells[column].flip() == 1 && y < self.x
    }

    /// Render the cells to `pixels`.
    fn render(&mut self, banks: &[Option<Bank>; 4]) {
        let stride = self.columns * 2;

        for (i, &cell) in self.cells.iter().enumerate() {
            let (ty, tx) = (i / self.columns, i % self.columns);
            let tile = match &banks[cell.bank()] {
                Some(bank) if cell.id != 0 => bank.tile(cell.id),
                _ => NO_TILE.as_flattened(),
            };

            for y in 0..8 {
                let from = if cell.flip() & 2 != 0 { 7 - y } else { y };
                let mut row = [tile[from * 2], tile[from * 2 + 1]];
                if cell.flip() & 1 != 0 {
                    row = [row[1].swap_bytes(), row[0].swap_bytes()];
                }
                if ty == 0 && self.left_out(tx, y) {
                    row = [0; 2];
                }

                let to = (ty * 8 + y) * stride + tx * 2;
                self.pixels[to..to + 2].copy_from_slice(&row);
            }
        }

        self.rendered = true;
    }
}

/// The tile engine's state. It is kept through mode changes, as agon-vdp's.
#[derive(Debug, Default)]
pub(crate) struct Layers {
    banks: [Option<Bank>; 4],
    /// What the banks' tiles are made up with: bits a pixel, and
    /// [`crate::palette::Palette::bitmap_pixels`].
    packed_for: Option<(u8, Box<[u8; 64]>)>,
    map: Option<TileMap>,
    layer: TileLayer,
    /// Set by the first `TILELAYER_INIT`, and never cleared (agon-vdp's
    /// `tileLayer0init`).
    layer_init: bool,
    /// The rendered layer; `None` once freed.
    layer_buffer: Option<LayerBuffer>,
}

impl Layers {
    /// Set the layer's buffer to its window onto the map (agon-vdp's
    /// `vdu_sys_layers_tilelayer_update_layerbuffer`).
    fn update_buffer(&mut self) {
        let (Some(map), Some(buffer)) = (&self.map, &mut self.layer_buffer) else {
            return;
        };

        let l = self.layer;
        (buffer.x, buffer.y) = (usize::from(l.x_offset), usize::from(l.y_offset));
        buffer.rendered = false;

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

        for row in buffer.cells.chunks_exact_mut(buffer.columns) {
            for cell in row {
                // A column past the map's edge, possible only after the map
                // is made again smaller, is out of agon-vdp's bounds.
                *cell = map.get(sx, sy).unwrap_or_default();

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

    /// Before changing bank `bank` (only its tile `id`, if that is given):
    /// if the layer's buffer shows it, render that as it is.
    fn before_bank_change(&mut self, bank: u8, id: Option<u8>) {
        let Some(buffer) = &mut self.layer_buffer else {
            return;
        };

        let shows =
            |t: &Tile| t.id != 0 && t.bank() == usize::from(bank) && id.is_none_or(|id| id == t.id);
        if !buffer.rendered && buffer.cells.iter().any(shows) {
            buffer.render(&self.banks);
        }
    }

    /// Draw the layer's buffer at the screen's top left, in PAINT_SET,
    /// clipped to `clip` (which is on the screen); `lut` is
    /// [`crate::palette::Palette::bitmap_pixels`].
    fn draw_buffer<H: Hal>(&mut self, hal: &mut H, clip: Rect, lut: &[u8; 64]) {
        let bpp = hal.video_packed_row(0).map(|row| row.bpp);
        let packed = bpp.is_some_and(|bpp| self.pack_tiles(bpp, lut));

        let Some(buffer) = &mut self.layer_buffer else {
            return;
        };
        if !packed && !buffer.rendered {
            buffer.render(&self.banks);
        }

        let (width, height) = buffer.size();
        let x0 = clip.x1.max(0) as usize;
        let x1 = ((clip.x2 + 1).max(0) as usize).min(width);
        let y0 = clip.y1.max(0) as usize;
        let y1 = ((clip.y2 + 1).max(0) as usize).min(height);
        if x0 >= x1 {
            return;
        }

        if buffer.rendered {
            draw_pixels(hal, buffer, (x0, x1), y0..y1, lut);
            return;
        }

        // The tiles across the layer, and how each is flipped.
        let mut tiles = Vec::with_capacity(buffer.columns);
        let mut y = y0;

        while y < y1 {
            // As many rows as show the same tiles.
            let (ty, first) = ((y + buffer.y) / 8, (y + buffer.y) % 8);
            let last = if ty == 0 && first < buffer.x {
                buffer.x
            } else {
                8
            };
            let end = (y + last - first).min(y1);

            tiles.clear();
            let cells = &buffer.cells[ty * buffer.columns..][..buffer.columns];
            tiles.extend(cells.iter().enumerate().map(|(tx, cell)| {
                let tile = match &self.banks[cell.bank()] {
                    Some(bank) if cell.id != 0 && !(ty == 0 && buffer.left_out(tx, first)) => {
                        &bank.packed[usize::from(cell.id)]
                    }
                    _ => NO_TILE,
                };
                (tile, cell.flip())
            }));

            let mut tile_y = first;
            hal.video_packed_rows(y as u16..end as u16, |row| {
                packed::draw_tiles(row, (x0, x1), &tiles, tile_y, buffer.x);
                tile_y += 1;
            });

            y = end;
        }
    }

    /// Make up the tiles the layer's buffer shows, if it is to be drawn from
    /// them, for a screen of `bpp` bits a pixel. `false` if there is not the
    /// memory.
    fn pack_tiles(&mut self, bpp: u8, lut: &[u8; 64]) -> bool {
        if self.layer_buffer.as_ref().is_none_or(|b| b.rendered) {
            return true;
        }

        self.pack_for(bpp, lut);
        let Some(buffer) = &self.layer_buffer else {
            return true;
        };

        buffer.cells.iter().all(|cell| {
            let bank = self.banks[cell.bank()].as_mut();
            cell.id == 0 || bank.is_none_or(|bank| bank.pack(cell.id, bpp, lut))
        })
    }

    /// Forget the tiles made up for other pixels than those of `bpp` and
    /// `lut`.
    fn pack_for(&mut self, bpp: u8, lut: &[u8; 64]) {
        let current = self
            .packed_for
            .as_ref()
            .is_some_and(|(b, l)| *b == bpp && **l == *lut);
        if !current {
            self.packed_for = Some((bpp, Box::new(*lut)));
            for bank in self.banks.iter_mut().flatten() {
                bank.valid.fill(false);
            }
        }
    }
}

/// Draw pixels `x0..x1` of rows `rows` of a layer from its buffer's rendered
/// pixels: see [`Layers::draw_buffer`].
fn draw_pixels<H: Hal>(
    hal: &mut H,
    buffer: &LayerBuffer,
    (x0, x1): (usize, usize),
    rows: core::ops::Range<usize>,
    lut: &[u8; 64],
) {
    let mut source = vec![0; x1 - x0];

    for y in rows {
        let pixels = &buffer.pixels[(y + buffer.y) * buffer.columns * 2..];
        packed::read(pixels, 8, x0 + buffer.x, &mut source);

        if let Some(row) = hal.video_packed_row(y as u16) {
            packed::draw(row.words, row.bpp, x0, &source, |&v| pixel_2222(lut, v));
            continue;
        }

        let mut row = vec![0; x1 - x0];
        hal.video_read_span(x0 as u16, y as u16, &mut row);
        for (p, &v) in row.iter_mut().zip(&source) {
            *p = pixel_2222(lut, v).unwrap_or(*p);
        }
        hal.video_write_span(x0 as u16, y as u16, &row);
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

                self.layers.before_bank_change(bank, Some(id));
                if let Some(bank) = &mut self.layers.banks[usize::from(bank)] {
                    bank.load(id, &pixels);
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
                if let Some(bank) = self.read_byte_t() {
                    self.layers.before_bank_change(bank, None);
                    if let Some(b) = self.layers.banks.get_mut(usize::from(bank)) {
                        *b = None;
                    }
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
                    self.layers.update_buffer();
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
                    self.layers.update_buffer();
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

        self.layers.before_bank_change(bank, None);
        let Some(b) = self.layers.banks.get_mut(usize::from(bank)) else {
            return;
        };

        *b = None;
        *b = Bank::new();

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

        let x = i32::from(x) * 8 - i32::from(ox);
        let y = i32::from(y) * 8 - i32::from(oy);
        if self.draw_tile_packed((bank, id), (x, y), attribute & 3) {
            return;
        }

        let Some(bank) = &self.layers.banks[usize::from(bank)] else {
            return;
        };

        let mut src = [0; TILE_BYTES];
        packed::read(bank.tile(id), 8, 0, &mut src);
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

        self.layers.layer = TileLayer::default();

        self.layers.layer_buffer = None;
        self.layers.layer_buffer = LayerBuffer::new(width, height);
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
        if self.layers.layer_buffer.is_none() {
            graphics_log!(self, "tilelayer_draw: layer 0 freed\n\r");
            return;
        }

        self.hide_sprites();
        let clip = self.pen(Rgb222::BLACK, PAINT_SET, self.text.clip).clip;
        let lut = self.palette.bitmap_pixels();
        self.layers.draw_buffer(&mut self.hal, clip, lut);
    }

    /// Draw tile `id` of `bank`, flipped, at `(x, y)` in screen pixels, as
    /// made up for the screen. `false`, drawing nothing, if it is clipped at
    /// the sides, or there is no bank, no packed rows or no memory.
    fn draw_tile_packed(&mut self, (bank, id): (u8, u8), (x, y): (i32, i32), flip: u8) -> bool {
        let Some(clip) = self.text.clip.intersect(&self.screen_rect()) else {
            return true;
        };
        if x < clip.x1 || x + 7 > clip.x2 {
            return false;
        }

        let Some(bpp) = self.hal.video_packed_row(0).map(|row| row.bpp) else {
            return false;
        };

        let lut = self.palette.bitmap_pixels();
        self.layers.pack_for(bpp, lut);
        let made = self.layers.banks[usize::from(bank)]
            .as_mut()
            .is_some_and(|bank| bank.pack(id, bpp, lut));
        if !made {
            return false;
        }

        self.hide_sprites();
        let (y0, y1) = (y.max(clip.y1), (y + 7).min(clip.y2));
        let Some(bank) = &self.layers.banks[usize::from(bank)] else {
            return false;
        };
        if y0 > y1 {
            return true;
        }

        let tile = &bank.packed[usize::from(id)];
        let mut tile_y = (y0 - y) as usize;
        self.hal.video_packed_rows(y0 as u16..y1 as u16 + 1, |row| {
            packed::draw_tile_row(row, x as usize, tile, tile_y, flip);
            tile_y += 1;
        })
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

    /// The buffer is as it was last rendered, whatever is done to the map
    /// and the tiles after that.
    #[test]
    fn layer_buffer_keeps_what_was_rendered() {
        let vdp = &mut layer_drawn(0, 0, 0);
        let new_tile = [[1, 0, 1].as_slice(), &[0xC3; 64]].concat();

        let shown = |vdp: &mut RustyVdp<TestHal>, command: u8| {
            vdp.write_vdu(&[12]);
            vdp.write_vdu(&layers(&[command, 0]));
            vdp.hal().pixel(1, 1)
        };
        let old = tile_colour(1, 1).unwrap();
        let red = Rgb222::from_levels(3, 0, 0);

        // The map changes, then the tile.
        vdp.write_vdu(&layers(&[0x11, 0, 1, 1, 0, 0]));
        assert_eq!(shown(vdp, 0x1D), old);
        vdp.write_vdu(&layers(&[0x11, 0, 1, 1, 1, 0]));
        vdp.write_vdu(&layers(&new_tile));
        assert_eq!(shown(vdp, 0x1D), old);

        // Rendered again, with and without drawing.
        vdp.write_vdu(&layers(&[0x1C, 0]));
        assert_eq!(shown(vdp, 0x1D), red);
        assert_eq!(shown(vdp, 0x1E), red);

        // The bank is made again: its tiles are transparent.
        vdp.write_vdu(&layers(&[0, 0, 0, 0, 0]));
        assert_eq!(shown(vdp, 0x1D), red);
        assert_eq!(shown(vdp, 0x1E), Rgb222::BLACK);
    }

    /// The tiles are made up again for the mode's and palette's pixels: the
    /// layer shows the colours that a tile drawn by itself does.
    #[test]
    fn layer_follows_the_palette_and_mode() {
        let vdp = &mut layer_drawn(0, 0, 0);
        let mut seen = Vec::new();

        for mode in [9, 10, 11, 8, 11] {
            vdp.write_vdu(&[22, mode]);

            for colour in [9, 12, 10] {
                vdp.write_vdu(&[19, 1, colour, 0, 0, 0, 12]);
                vdp.write_vdu(&layers(&[0x1E, 0]));
                // The same tile, to the right of the layer's.
                vdp.write_vdu(&layers(&[6, 0, 1, 0, 1, 0, 0, 0, 0]));

                let mut row = |x: u16| -> Vec<Rgb222> {
                    (0..64).map(|i| vdp.hal().pixel(x + i % 8, i / 8)).collect()
                };
                let (layer, tile) = (row(0), row(8));
                assert_eq!(layer, tile, "mode {mode}, colour {colour}");
                seen.push(layer);
            }
        }

        // The palette did change what is shown in the paletted modes.
        assert_ne!(seen[0], seen[1]);
        assert_ne!(seen[6], seen[7]);
    }
}
