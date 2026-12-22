//! Video modes, colours and the framebuffer test pattern.
//!
//! As agon-vdp: 64-colour modes are unpaletted, the framebuffer holding
//! [`Rgb222`] colours; 2-, 4- and 16-colour modes hold palette indices, so
//! redefining a colour (`VDU 19`) recolours what is on screen. See
//! [`crate::palette`].

use std::sync::Arc;
use std::time::Duration;

use crate::buffers::Block;
use crate::protocol::ModeInfo;

/// A colour in Agon's 2-bits-per-channel encoding, `0b00RRGGBB`: the index
/// into agon-vdp's `colourLookup` (e.g. `0x30` is bright red).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb222(u8);

impl Rgb222 {
    pub const BLACK: Rgb222 = Rgb222(0x00);
    pub const WHITE: Rgb222 = Rgb222(0x3f);

    /// From a `0b00RRGGBB` value; bits 6 and 7 are ignored.
    pub const fn new(rrggbb: u8) -> Self {
        Rgb222(rrggbb & 0x3f)
    }

    /// From 2-bit channel levels (0..=3; higher bits ignored).
    pub const fn from_levels(r: u8, g: u8, b: u8) -> Self {
        Rgb222(((r & 3) << 4) | ((g & 3) << 2) | (b & 3))
    }

    /// The `0b00RRGGBB` value.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// 2-bit channel levels `(r, g, b)`.
    pub const fn levels(self) -> (u8, u8, u8) {
        ((self.0 >> 4) & 3, (self.0 >> 2) & 3, self.0 & 3)
    }

    /// As 8-bit RGB, using FabGL's levels 0x00, 0x55, 0xAA, 0xFF.
    pub const fn to_rgb888(self) -> [u8; 3] {
        let (r, g, b) = self.levels();
        [r * 0x55, g * 0x55, b * 0x55]
    }
}

/// agon-vdp's default 64-colour palette (`defaultPalette40`): logical colour
/// to [`Rgb222`]. The first 16 match the 16-colour modes.
pub const DEFAULT_PALETTE_64: [Rgb222; 64] = {
    const RAW: [u8; 64] = [
        0x00, 0x20, 0x08, 0x28, 0x02, 0x22, 0x0A, 0x2A, //
        0x15, 0x30, 0x0C, 0x3C, 0x03, 0x33, 0x0F, 0x3F, //
        0x01, 0x04, 0x05, 0x06, 0x07, 0x09, 0x0B, 0x0D, //
        0x0E, 0x10, 0x11, 0x12, 0x13, 0x14, 0x16, 0x17, //
        0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F, //
        0x21, 0x23, 0x24, 0x25, 0x26, 0x27, 0x29, 0x2B, //
        0x2C, 0x2D, 0x2E, 0x2F, 0x31, 0x32, 0x34, 0x35, //
        0x36, 0x37, 0x38, 0x39, 0x3A, 0x3B, 0x3D, 0x3E, //
    ];

    let mut palette = [Rgb222::BLACK; 64];
    let mut i = 0;
    while i < 64 {
        palette[i] = Rgb222::new(RAW[i]);
        i += 1;
    }

    palette
};

/// The frame a screen is on (see [`Hal::video_frame`](crate::Hal::video_frame)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    /// Frames started so far. It carries on through mode changes, and
    /// wraps.
    pub count: u32,
    /// How long ago the last of them started.
    pub elapsed: Duration,
}

/// Video signal timing, as in a FabGL modeline.
///
/// Horizontal values are in pixel clocks, vertical values in lines (before
/// repeating each line `scan` times).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modeline {
    pub pixel_clock_hz: u32,
    pub h_visible: u16,
    pub h_front_porch: u16,
    pub h_sync: u16,
    pub h_back_porch: u16,
    pub v_visible: u16,
    pub v_front_porch: u16,
    pub v_sync: u16,
    pub v_back_porch: u16,
    /// Sync pulses are low (`-HSync`), otherwise high.
    pub h_sync_negative: bool,
    pub v_sync_negative: bool,
    /// Times each line is output: 1, 2 (`DoubleScan`) or 4 (`QuadScan`).
    pub scan: u8,
}

/// A modeline from FabGL's `"name" clock hvis hss hse htot vvis vss vse
/// vtot -HSync -VSync [DoubleScan|QuadScan]` numbers (all agon-vdp's
/// modelines have negative syncs).
const fn fabgl(clock_hz: u32, h: [u16; 4], v: [u16; 4], scan: u8) -> Modeline {
    Modeline {
        pixel_clock_hz: clock_hz,
        h_visible: h[0],
        h_front_porch: h[1] - h[0],
        h_sync: h[2] - h[1],
        h_back_porch: h[3] - h[2],
        v_visible: v[0],
        v_front_porch: v[1] - v[0],
        v_sync: v[2] - v[1],
        v_back_porch: v[3] - v[2],
        h_sync_negative: true,
        v_sync_negative: true,
        scan,
    }
}

impl Modeline {
    /// `"320x240@60Hz" 12.6 320 328 376 400 240 245 246 262 -HSync -VSync DoubleScan`
    pub const QVGA_320X240_60HZ: Modeline =
        fabgl(12_600_000, [320, 328, 376, 400], [240, 245, 246, 262], 2);
    /// `"320x200@70Hz" 12.5875 320 328 376 400 200 206 207 224 -HSync -VSync DoubleScan`
    pub const VGA_320X200_70HZ: Modeline =
        fabgl(12_587_500, [320, 328, 376, 400], [200, 206, 207, 224], 2);
    /// `"320x200@75Hz" 12.93 320 352 376 408 200 208 211 229 -HSync -VSync DoubleScan`
    pub const VGA_320X200_75HZ: Modeline =
        fabgl(12_930_000, [320, 352, 376, 408], [200, 208, 211, 229], 2);
    /// `"512x384@60Hz" 32.5 512 524 592 672 384 385 388 403 -HSync -VSync DoubleScan`
    pub const VGA_512X384_60HZ: Modeline =
        fabgl(32_500_000, [512, 524, 592, 672], [384, 385, 388, 403], 2);
    /// `"640x480@60Hz" 25.175 640 656 752 800 480 490 492 525 -HSync -VSync`
    pub const VGA_640X480_60HZ: Modeline =
        fabgl(25_175_000, [640, 656, 752, 800], [480, 490, 492, 525], 1);
    /// `"640x240@60Hz" 25.175 640 656 752 800 240 245 246 262 -HSync -VSync DoubleScan`
    pub const VGA_640X240_60HZ: Modeline =
        fabgl(25_175_000, [640, 656, 752, 800], [240, 245, 246, 262], 2);
    /// `"640x512@60Hz" 54 640 664 720 844 512 513 515 533 -HSync -VSync DoubleScan`
    pub const QSVGA_640X512_60HZ: Modeline =
        fabgl(54_000_000, [640, 664, 720, 844], [512, 513, 515, 533], 2);
    /// `"640x256@60Hz" 54 640 664 720 844 256 257 258 267 -HSync -VSync QuadScan`
    pub const QSVGA_640X256_60HZ: Modeline =
        fabgl(54_000_000, [640, 664, 720, 844], [256, 257, 258, 267], 4);
    /// `"800x600@60Hz" 40 800 840 968 1056 600 601 605 628 -HSync -VSync`
    pub const SVGA_800X600_60HZ: Modeline =
        fabgl(40_000_000, [800, 840, 968, 1056], [600, 601, 605, 628], 1);
    /// `"1024x768@60Hz" 65 1024 1048 1184 1344 768 771 777 806 -HSync -VSync`
    pub const SVGA_1024X768_60HZ: Modeline = fabgl(
        65_000_000,
        [1024, 1048, 1184, 1344],
        [768, 771, 777, 806],
        1,
    );

    /// Pixel clocks per line.
    pub const fn h_total(&self) -> u32 {
        (self.h_visible + self.h_front_porch + self.h_sync + self.h_back_porch) as u32
    }

    /// Lines per frame, before repeating for `scan`.
    pub const fn v_total(&self) -> u32 {
        (self.v_visible + self.v_front_porch + self.v_sync + self.v_back_porch) as u32
    }

    /// Lines actually output per frame.
    pub const fn scanlines(&self) -> u32 {
        self.v_total() * self.scan as u32
    }

    /// Frames per second.
    pub fn refresh_hz(&self) -> f64 {
        self.pixel_clock_hz as f64 / (self.h_total() as f64 * self.scanlines() as f64)
    }

    /// Time from the start of one frame to the next, in microseconds.
    pub fn frame_period_us(&self) -> f64 {
        1e6 / self.refresh_hz()
    }
}

/// A screen mode: what MOS is told, and how the hardware produces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoMode {
    pub info: ModeInfo,
    pub modeline: Modeline,
    /// Drawing goes to a back buffer, shown by `VDU 23, 0, &C3`.
    pub double_buffered: bool,
}

/// Bits per pixel for a number of colours (2, 4, 16 or 64).
pub const fn bits_per_pixel(colours: u8) -> u8 {
    match colours {
        2 => 1,
        4 => 2,
        16 => 4,
        _ => 8,
    }
}

impl VideoMode {
    const fn new(mode: u8, colours: u8, modeline: Modeline, double_buffered: bool) -> VideoMode {
        VideoMode {
            info: ModeInfo {
                width: modeline.h_visible,
                height: modeline.v_visible,
                cols: (modeline.h_visible / 8) as u8,
                rows: (modeline.v_visible / 8) as u8,
                colours,
                mode,
            },
            modeline,
            double_buffered,
        }
    }

    /// Mode 0: 640x480, 16 colours, 60Hz: agon-vdp's startup mode.
    pub const MODE_0: VideoMode = VideoMode::new(0, 16, Modeline::VGA_640X480_60HZ, false);

    /// Mode 8: 320x240, 64 colours, 60Hz (VGA "Mode X").
    pub const MODE_8: VideoMode = VideoMode::new(8, 64, Modeline::QVGA_320X240_60HZ, false);

    /// Mode `mode` as agon-vdp's `changeMode` defines it; `legacy` selects
    /// the VDP 1.03 versions of modes 0-3 (`VDU 23, 0, &C1, 1`). Modes 128
    /// and up are the double-buffered versions of `mode - 128`, where
    /// agon-vdp has one. `None` for modes it does not have. Mode 7 is
    /// teletext (see [`VideoMode::is_teletext`]).
    pub fn by_number(mode: u8, legacy: bool) -> Option<VideoMode> {
        use Modeline as M;

        let (colours, modeline) = match (mode & 0x7f, legacy && mode < 128) {
            (0, true) => (2, M::SVGA_1024X768_60HZ),
            (0, false) => (16, M::VGA_640X480_60HZ),
            (1, true) => (16, M::VGA_512X384_60HZ),
            (1, false) => (4, M::VGA_640X480_60HZ),
            (2, true) => (64, M::VGA_320X200_75HZ),
            (2, false) => (2, M::VGA_640X480_60HZ),
            (3, true) => (16, M::VGA_640X480_60HZ),
            (3, false) => (64, M::VGA_640X240_60HZ),
            (4, _) => (16, M::VGA_640X240_60HZ),
            (5, _) => (4, M::VGA_640X240_60HZ),
            (6, _) => (2, M::VGA_640X240_60HZ),
            (7, _) => (16, M::VGA_640X480_60HZ),
            (8, _) => (64, M::QVGA_320X240_60HZ),
            (9, _) => (16, M::QVGA_320X240_60HZ),
            (10, _) => (4, M::QVGA_320X240_60HZ),
            (11, _) => (2, M::QVGA_320X240_60HZ),
            (12, _) => (64, M::VGA_320X200_70HZ),
            (13, _) => (16, M::VGA_320X200_70HZ),
            (14, _) => (4, M::VGA_320X200_70HZ),
            (15, _) => (2, M::VGA_320X200_70HZ),
            (16, _) => (4, M::SVGA_800X600_60HZ),
            (17, _) => (2, M::SVGA_800X600_60HZ),
            (18, _) => (2, M::SVGA_1024X768_60HZ),
            (19, _) => (4, M::SVGA_1024X768_60HZ),
            (20, _) => (64, M::VGA_512X384_60HZ),
            (21, _) => (16, M::VGA_512X384_60HZ),
            (22, _) => (4, M::VGA_512X384_60HZ),
            (23, _) => (2, M::VGA_512X384_60HZ),
            (24, _) => (16, M::QSVGA_640X512_60HZ),
            (25, _) => (4, M::QSVGA_640X512_60HZ),
            (26, _) => (2, M::QSVGA_640X512_60HZ),
            (27, _) => (64, M::QSVGA_640X256_60HZ),
            (28, _) => (16, M::QSVGA_640X256_60HZ),
            (29, _) => (4, M::QSVGA_640X256_60HZ),
            (30, _) => (2, M::QSVGA_640X256_60HZ),
            _ => return None,
        };

        let double_buffered = mode >= 128;
        // agon-vdp's double-buffered modes (129-158, not legacy): those that
        // fit in memory twice over.
        if double_buffered
            && !matches!(
                mode - 128,
                1 | 2 | 4 | 5 | 6 | 8..=15 | 17 | 18 | 21 | 22 | 23 | 25 | 26 | 28 | 29 | 30
            )
        {
            return None;
        }

        Some(VideoMode::new(mode, colours, modeline, double_buffered))
    }

    /// Mode 7: text goes to a teletext page (`teletext.rs`).
    pub fn is_teletext(&self) -> bool {
        self.info.mode == 7
    }
}

/// A band of screen rows with its own hardware palette: the copper's
/// signal list (`VDU 23, 0, &C4`), as vdp-gl's `PaletteListItem`. Bands
/// follow one another down the screen: a row shows in the first band whose
/// `end_row` is past it, or in the last band if none is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteBand<'a> {
    /// The row after the band's last.
    pub end_row: u16,
    /// Pixel value to colour, as for [`crate::Hal::video_set_palette`].
    pub palette: &'a [Rgb222],
}

/// The band row `y` shows in (an index into `bands`), as vdp-gl's
/// `getSignalsForScanline`. `bands` must not be empty.
pub fn band_for_row(bands: &[PaletteBand], y: u16) -> usize {
    bands
        .iter()
        .position(|b| y < b.end_row)
        .unwrap_or(bands.len() - 1)
}

/// A hardware sprite (`VDU 23, 27, 19`): a bitmap drawn over the picture as
/// it is sent to the screen, as vdp-gl's `rawDrawSpriteScanline`, leaving
/// the framebuffer alone. Its pixels are colours, whatever the mode: in a
/// paletted mode they are not limited to the palette.
#[derive(Clone, Debug)]
pub struct HwSprite {
    /// Top left, in screen pixels.
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// Pixels are RGBA8888 (4 bytes, opaque if alpha is not 0), otherwise
    /// RGBA2222 (`0bAABBGGRR`, opaque if alpha is not 0).
    pub rgba8888: bool,
    /// Opaque pixels are XORed onto the colour under them rather than
    /// replacing it (RGBA2222 only).
    pub xor: bool,
    /// The bitmap's data, row by row; missing bytes are transparent.
    pub data: Block,
}

impl PartialEq for HwSprite {
    fn eq(&self, o: &Self) -> bool {
        (
            self.x,
            self.y,
            self.width,
            self.height,
            self.rgba8888,
            self.xor,
        ) == (o.x, o.y, o.width, o.height, o.rgba8888, o.xor)
            && Arc::ptr_eq(&self.data, &o.data)
    }
}

impl HwSprite {
    /// The colour of pixel `i` (counted row by row), if it is opaque.
    #[inline]
    pub fn pixel(&self, i: usize) -> Option<Rgb222> {
        if self.rgba8888 {
            let a = self.data.get(i * 4 + 3)?;
            if a == 0 {
                return None;
            }

            let c = |k| self.data.get(i * 4 + k).map(|v| v >> 6);
            Some(Rgb222::from_levels(c(0)?, c(1)?, c(2)?))
        } else {
            let v = self.data.get(i)?;
            (v & 0xc0 != 0).then(|| Rgb222::from_levels(v & 3, (v >> 2) & 3, (v >> 4) & 3))
        }
    }

    /// The part of row `y` of a `screen_width`-wide screen the sprite
    /// covers: `(first screen x, first pixel index, pixel count)`. Always
    /// inlined, so that it is compiled into its caller (on the ESP32, the
    /// video interrupt handler in IRAM).
    #[inline(always)]
    pub fn span(&self, y: u16, screen_width: u16) -> Option<(usize, usize, usize)> {
        let row = i32::from(y) - i32::from(self.y);
        if row < 0 || row >= i32::from(self.height) {
            return None;
        }

        let x0 = i32::from(self.x).max(0);
        let x1 = (i32::from(self.x) + i32::from(self.width)).min(i32::from(screen_width));
        if x1 <= x0 {
            return None;
        }

        let first = row as usize * usize::from(self.width) + (x0 - i32::from(self.x)) as usize;
        Some((x0 as usize, first, (x1 - x0) as usize))
    }
}

/// Why a mode could not be set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoError {
    /// The HAL cannot produce this mode.
    Unsupported,
    /// Not enough (suitable) memory for the framebuffer.
    OutOfMemory,
}

/// Clip a rectangle to a `width` x `height` screen. `None` if nothing is
/// left; otherwise `(x, y, w, h)` lying entirely on screen.
pub fn clip_rect(
    width: u16,
    height: u16,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
) -> Option<(u16, u16, u16, u16)> {
    if x >= width || y >= height || w == 0 || h == 0 {
        return None;
    }

    Some((x, y, w.min(width - x), h.min(height - y)))
}

/// Clip a rectangle copy on a `width` x `height` screen so both source and
/// destination lie on screen. `None` if nothing is left; otherwise
/// `(src_x, src_y, w, h, dst_x, dst_y)`.
#[allow(clippy::too_many_arguments)]
pub fn clip_copy(
    width: u16,
    height: u16,
    src_x: u16,
    src_y: u16,
    w: u16,
    h: u16,
    dst_x: u16,
    dst_y: u16,
) -> Option<(u16, u16, u16, u16, u16, u16)> {
    if src_x.max(dst_x) >= width || src_y.max(dst_y) >= height || w == 0 || h == 0 {
        return None;
    }

    let w = w.min(width - src_x).min(width - dst_x);
    let h = h.min(height - src_y).min(height - dst_y);

    Some((src_x, src_y, w, h, dst_x, dst_y))
}

/// Test pattern geometry: the 64 logical colours in an 8x8 grid of blocks,
/// centred, on black, inside a 1-pixel border of logical colour 15 (white).
const PATTERN_BLOCK_W: u16 = 32;
const PATTERN_BLOCK_H: u16 = 24;
const PATTERN_BORDER: u8 = 15;

fn pattern_origin(width: u16, height: u16) -> (u16, u16) {
    (
        (width - 8 * PATTERN_BLOCK_W) / 2,
        (height - 8 * PATTERN_BLOCK_H) / 2,
    )
}

/// The test pattern's logical colour at `(x, y)` on a `width` x `height`
/// screen: a per-pixel reference for checking what was drawn.
pub fn test_pattern_pixel(width: u16, height: u16, x: u16, y: u16) -> u8 {
    if x == 0 || y == 0 || x == width - 1 || y == height - 1 {
        return PATTERN_BORDER;
    }

    let (ox, oy) = pattern_origin(width, height);
    let (gx, gy) = (x.wrapping_sub(ox), y.wrapping_sub(oy));
    if gx < 8 * PATTERN_BLOCK_W && gy < 8 * PATTERN_BLOCK_H {
        ((gy / PATTERN_BLOCK_H) * 8 + gx / PATTERN_BLOCK_W) as u8
    } else {
        0
    }
}

/// Rectangles `(x, y, w, h, logical colour)` that draw the test pattern, in
/// order.
pub(crate) fn test_pattern_rects(width: u16, height: u16) -> Vec<(u16, u16, u16, u16, u8)> {
    let mut rects = vec![
        (0, 0, width, height, PATTERN_BORDER),
        (1, 1, width - 2, height - 2, 0),
    ];

    let (ox, oy) = pattern_origin(width, height);
    for i in 0..64u16 {
        let (col, row) = (i % 8, i / 8);
        rects.push((
            ox + col * PATTERN_BLOCK_W,
            oy + row * PATTERN_BLOCK_H,
            PATTERN_BLOCK_W,
            PATTERN_BLOCK_H,
            i as u8,
        ));
    }

    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb222_matches_agon_colour_lookup() {
        assert_eq!(Rgb222::new(0x30).to_rgb888(), [0xff, 0, 0]);
        assert_eq!(Rgb222::new(0x15).to_rgb888(), [0x55, 0x55, 0x55]);
        assert_eq!(Rgb222::new(0x06).to_rgb888(), [0x00, 0x55, 0xaa]);
        assert_eq!(Rgb222::from_levels(1, 2, 3).bits(), 0x1b);
    }

    #[test]
    fn default_palette_is_a_permutation_of_all_colours() {
        let mut seen = [false; 64];
        for c in DEFAULT_PALETTE_64 {
            seen[c.bits() as usize] = true;
        }

        assert!(seen.iter().all(|&s| s));
        assert_eq!(DEFAULT_PALETTE_64[1], Rgb222::new(0x20)); // dark red
        assert_eq!(DEFAULT_PALETTE_64[15], Rgb222::WHITE);
    }

    #[test]
    fn qvga_modeline_matches_fabgl() {
        let m = Modeline::QVGA_320X240_60HZ;
        assert_eq!(m.h_visible + m.h_front_porch, 328);
        assert_eq!(m.h_visible + m.h_front_porch + m.h_sync, 376);
        assert_eq!(m.h_total(), 400);
        assert_eq!(m.v_visible + m.v_front_porch, 245);
        assert_eq!(m.v_visible + m.v_front_porch + m.v_sync, 246);
        assert_eq!(m.v_total(), 262);
        assert_eq!(m.scanlines(), 524);
        assert!((m.refresh_hz() - 60.11).abs() < 0.01);

        // 400 clocks x 524 lines at 12.6 MHz.
        assert!((m.frame_period_us() - 400.0 * 524.0 / 12.6).abs() < 1e-9);
    }

    #[test]
    fn fractional_mhz_pixel_clock_kept() {
        // FabGL's "320x200@70Hz" clock is 12.5875 MHz.
        assert_eq!(Modeline::VGA_320X200_70HZ.pixel_clock_hz, 12_587_500);
    }

    #[test]
    fn mode_table_matches_agon_vdp() {
        let m = |n, legacy| VideoMode::by_number(n, legacy).map(|m| m.info.to_packet());

        // width, height, cols, rows, colours, mode
        assert_eq!(m(0, false), Some([128, 2, 224, 1, 80, 60, 16, 0]));
        assert_eq!(m(0, true), Some([0, 4, 0, 3, 128, 96, 2, 0]));
        assert_eq!(m(3, false), Some([128, 2, 240, 0, 80, 30, 64, 3]));
        assert_eq!(m(19, false), Some([0, 4, 0, 3, 128, 96, 4, 19]));
        assert_eq!(m(27, false), Some([128, 2, 0, 1, 80, 32, 64, 27]));

        // The packet MOS gets has the size in teletext characters (40x25).
        assert_eq!(m(7, false), Some([128, 2, 224, 1, 80, 60, 16, 7]));
        assert!(VideoMode::by_number(7, false).unwrap().is_teletext());
        assert_eq!(m(31, false), None);

        // Double-buffered versions, where agon-vdp has them.
        assert_eq!(m(129, true), Some([128, 2, 224, 1, 80, 60, 4, 129]));
        assert!(VideoMode::by_number(136, false).unwrap().double_buffered);
        assert_eq!(m(128, false), None);
        assert_eq!(m(147, false), None);

        let supported = (0..=255)
            .filter(|&n| VideoMode::by_number(n, false).is_some())
            .count();
        assert_eq!(supported, 31 + 23);

        // QuadScan: 640x256 is 1068 lines a frame.
        assert_eq!(Modeline::QSVGA_640X256_60HZ.scanlines(), 1068);
        for n in 0..=255 {
            if let Some(m) = VideoMode::by_number(n, false) {
                assert!((55.0..76.0).contains(&m.modeline.refresh_hz()), "mode {n}");
            }
        }
    }

    #[test]
    fn mode_8_packet() {
        assert_eq!(
            VideoMode::MODE_8.info.to_packet(),
            [64, 1, 240, 0, 40, 30, 64, 8]
        );
    }

    #[test]
    fn clip() {
        assert_eq!(
            clip_rect(320, 240, 300, 230, 50, 50),
            Some((300, 230, 20, 10))
        );
        assert_eq!(clip_rect(320, 240, 320, 0, 1, 1), None);
        assert_eq!(clip_rect(320, 240, 0, 0, 0, 5), None);
    }

    #[test]
    fn test_pattern_reference() {
        assert_eq!(test_pattern_pixel(320, 240, 0, 100), 15);
        assert_eq!(test_pattern_pixel(320, 240, 319, 239), 15);
        assert_eq!(test_pattern_pixel(320, 240, 1, 1), 0);
        assert_eq!(test_pattern_pixel(320, 240, 32, 24), 0);
        assert_eq!(test_pattern_pixel(320, 240, 32 + 31, 24 + 23), 0);
        assert_eq!(test_pattern_pixel(320, 240, 32 + 32, 24), 1);
        assert_eq!(
            test_pattern_pixel(320, 240, 32 + 7 * 32 + 31, 24 + 7 * 24 + 23),
            63
        );
        assert_eq!(test_pattern_pixel(320, 240, 32 + 8 * 32, 120), 0);
    }
}
