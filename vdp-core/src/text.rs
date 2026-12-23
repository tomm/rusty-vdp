//! Text output: the text cursor, text viewport, text colours and character
//! plotting, following agon-vdp's `Context` (`context/cursor.h`,
//! `context/graphics.h`, `context/viewport.h`).
//!
//! Cursor movement follows the cursor behaviour bits of VDU 23, 16: the
//! cursor can move right to left, bottom to top, or down columns rather
//! than along rows. Positions are worked out "normalised", as if moving
//! the usual way, as agon-vdp does. Character cells are the size of the
//! selected font (`VDU 23, 0, &95`).
//!
//! After VDU 5, text goes to the graphics cursor instead: cursor movement
//! acts on it and the graphics viewport (see `with_active_cursor`), it wraps
//! rather than scrolls, and characters are drawn without a background in
//! the graphics foreground colour and plotting mode.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use crate::draw::Pen;
use crate::font::{FONT_ASCENT, FONT_HEIGHT, FONT_WIDTH, Font};
use crate::packed::{Brush, GlyphPaint};
use crate::teletext::Teletext;
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, graphics_log, packed};

/// Cursor flash phase (agon-vdp's `CURSOR_PHASE`).
pub const CURSOR_PHASE: Duration = Duration::from_millis(640);
/// Fast cursor flash phase (agon-vdp's `CURSOR_FAST_PHASE`).
pub const CURSOR_FAST_PHASE: Duration = Duration::from_millis(320);

/// Paged mode (agon-vdp's `PagedMode`): off, on, and "temporarily on"
/// (`VDU 23, 0, &9A`) over each of those, until the VDP is next idle.
pub const PAGED_DISABLED: u8 = 0;
pub const PAGED_ENABLED: u8 = 1;
pub const PAGED_TEMP_DISABLED: u8 = 2;
pub const PAGED_TEMP_ENABLED: u8 = 3;

/// A rectangle of pixels, inclusive at both ends, like FabGL's `Rect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

impl Rect {
    pub const fn new(x1: i32, y1: i32, x2: i32, y2: i32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    pub const fn width(&self) -> i32 {
        self.x2 - self.x1 + 1
    }

    pub const fn height(&self) -> i32 {
        self.y2 - self.y1 + 1
    }

    /// The overlap of two rectangles, if any.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let r = Rect::new(
            self.x1.max(other.x1),
            self.y1.max(other.y1),
            self.x2.min(other.x2),
            self.y2.min(other.y2),
        );

        (r.x1 <= r.x2 && r.y1 <= r.y2).then_some(r)
    }
}

/// VDU 23, 16 cursor behaviour bits (agon-vdp's `CursorBehaviour`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorBehaviour(pub u8);

impl CursorBehaviour {
    pub fn scroll_protect(self) -> bool {
        self.0 & 0x01 != 0
    }

    /// The cursor moves right to left.
    pub fn invert_horizontal(self) -> bool {
        self.0 & 0x02 != 0
    }

    /// The cursor moves bottom to top.
    pub fn invert_vertical(self) -> bool {
        self.0 & 0x04 != 0
    }

    /// The cursor moves down (or up) columns, rather than along rows.
    pub fn flip_xy(self) -> bool {
        self.0 & 0x08 != 0
    }

    pub fn y_wrap(self) -> bool {
        self.0 & 0x10 != 0
    }

    pub fn x_hold(self) -> bool {
        self.0 & 0x20 != 0
    }

    /// With the graphics cursor: no wrapping or automatic newlines.
    pub fn gr_no_special_actions(self) -> bool {
        self.0 & 0x40 != 0
    }
}

/// The text side of agon-vdp's `Context`.
#[derive(Clone, Debug)]
pub struct TextContext {
    /// Text cursor: top left pixel of the current character cell.
    pub cursor: (i32, i32),
    /// Text viewport, in screen pixels.
    pub viewport: Rect,
    /// Graphics viewport, in screen pixels.
    pub graphics_viewport: Rect,
    /// vdp-gl's clipping rectangle as agon-vdp last set it: the text
    /// viewport after CLS or text, the graphics viewport after a PLOT,
    /// CLG or graphics-cursor text. Bitmaps drawn by `VDU 23, 27, 3` and
    /// screen captures are clipped to it.
    pub clip: Rect,
    /// Text foreground / background: logical colour and its colour.
    pub fg_index: u8,
    pub bg_index: u8,
    pub fg: Rgb222,
    pub bg: Rgb222,
    /// Graphics foreground / background: logical colour and its colour.
    pub gfg_index: u8,
    pub gbg_index: u8,
    pub gfg: Rgb222,
    pub gbg: Rgb222,
    pub behaviour: CursorBehaviour,
    /// VDU 5 has been sent: text goes to the graphics cursor.
    pub graphics_cursor: bool,
    /// The graphics viewport is the active one, for cursor movement and
    /// the mode packet: set by VDU 5, cleared by VDU 4 and VDU 26.
    pub graphics_viewport_active: bool,
    /// Fonts selected for the text and graphics cursors (`None` is the
    /// system font).
    pub text_font: Option<Font>,
    /// The system font's width, height and ascent: the Agon font's, or in
    /// mode 7 the teletext font's.
    pub system_font: (u8, u8, u8),
    pub graphics_font: Option<Font>,
    /// Text cursor appearance.
    pub cursor_enabled: bool,
    pub cursor_flashing: bool,
    pub cursor_flash_rate: Duration,
    pub cursor_v_start: u8,
    pub cursor_v_end: u8,
    pub cursor_h_start: u8,
    pub cursor_h_end: u8,
    /// Paged mode (`PAGED_...`), the lines left before output pauses, and
    /// the lines kept from the last page.
    pub paged_mode: u8,
    pub paged_mode_count: i8,
    pub paged_mode_context: u8,
    /// Frames to pause for at each newline while Ctrl is held.
    pub cursor_ctrl_pause_frames: u8,
}

impl TextContext {
    /// The context after a mode change to a `width` x `height` screen of
    /// `colours` colours: white on black, as agon-vdp's `Context::reset`,
    /// whatever the palette.
    pub fn new(width: u16, height: u16, colours: u8) -> Self {
        let screen = Rect::new(0, 0, i32::from(width) - 1, i32::from(height) - 1);
        Self {
            cursor: (0, 0),
            viewport: screen,
            graphics_viewport: screen,
            clip: screen,
            fg_index: 15 % colours,
            bg_index: 0,
            fg: Rgb222::WHITE,
            bg: Rgb222::BLACK,
            gfg_index: 15 % colours,
            gbg_index: 0,
            gfg: Rgb222::WHITE,
            gbg: Rgb222::BLACK,
            behaviour: CursorBehaviour::default(),
            graphics_cursor: false,
            graphics_viewport_active: false,
            text_font: None,
            graphics_font: None,
            system_font: (FONT_WIDTH as u8, FONT_HEIGHT as u8, FONT_ASCENT),
            cursor_enabled: true,
            cursor_flashing: true,
            cursor_flash_rate: CURSOR_PHASE,
            cursor_v_start: 0,
            cursor_v_end: 255,
            cursor_h_start: 0,
            cursor_h_end: 255,
            paged_mode: PAGED_DISABLED,
            paged_mode_count: 0,
            paged_mode_context: 6,
            cursor_ctrl_pause_frames: 3,
        }
    }

    /// The font of the active cursor (`None` for the system font).
    pub fn font(&self) -> Option<&Font> {
        if self.graphics_cursor {
            self.graphics_font.as_ref()
        } else {
            self.text_font.as_ref()
        }
    }

    /// Select `font` for the active cursor.
    pub fn set_font(&mut self, font: Option<Font>) {
        if self.graphics_cursor {
            self.graphics_font = font;
        } else {
            self.text_font = font;
        }
    }

    /// The active cursor's character cell size. A font made 0 pixels wide
    /// or tall counts as 1, where agon-vdp divides by zero.
    pub fn font_size(&self) -> (i32, i32) {
        self.size_of(self.font())
    }

    /// The text cursor's character cell size.
    pub fn text_font_size(&self) -> (i32, i32) {
        self.size_of(self.text_font.as_ref())
    }

    fn size_of(&self, font: Option<&Font>) -> (i32, i32) {
        match font {
            Some(f) => (i32::from(f.width.max(1)), i32::from(f.height.max(1))),
            None => (i32::from(self.system_font.0), i32::from(self.system_font.1)),
        }
    }

    /// The active font's ascent.
    pub fn font_ascent(&self) -> i32 {
        self.font()
            .map_or(i32::from(self.system_font.2), |f| i32::from(f.ascent))
    }

    fn x_adjustment(&self) -> i32 {
        self.viewport.width() % self.font_size().0
    }

    fn y_adjustment(&self) -> i32 {
        self.viewport.height() % self.font_size().1
    }

    fn normalised_viewport_width(&self) -> i32 {
        if self.behaviour.flip_xy() {
            self.viewport.height() - self.y_adjustment()
        } else {
            self.viewport.width() - self.x_adjustment()
        }
    }

    fn normalised_viewport_height(&self) -> i32 {
        let (fw, fh) = self.font_size();
        let b = self.behaviour;
        if b.flip_xy() {
            let h = self.viewport.width() - self.x_adjustment();
            if b.invert_horizontal() {
                h
            } else {
                h - (fw - 1)
            }
        } else {
            let h = self.viewport.height() - self.y_adjustment();
            if b.invert_vertical() { h } else { h - (fh - 1) }
        }
    }

    /// The cursor's position in the viewport as if it moved left to right
    /// along rows, top to bottom.
    fn normalised_cursor(&self) -> (i32, i32) {
        let (b, v, (cx, cy)) = (self.behaviour, self.viewport, self.cursor);

        let x = if b.invert_horizontal() {
            v.x2 - cx
        } else {
            cx - v.x1
        };

        let y = if b.invert_vertical() {
            v.y2 - cy
        } else {
            cy - v.y1
        };

        if b.flip_xy() { (y, x) } else { (x, y) }
    }

    pub fn is_off_right(&self) -> bool {
        self.normalised_cursor().0 >= self.normalised_viewport_width()
    }

    pub fn is_off_left(&self) -> bool {
        self.normalised_cursor().0 < 0
    }

    pub fn is_off_top(&self) -> bool {
        self.normalised_cursor().1 < 0
    }

    pub fn is_off_bottom(&self) -> bool {
        self.normalised_cursor().1 >= self.normalised_viewport_height()
    }

    /// Whether a newline would put the cursor off the bottom.
    pub fn is_on_bottom_row(&self) -> bool {
        let (fw, fh) = self.font_size();
        let size = if self.behaviour.flip_xy() { fw } else { fh };
        self.normalised_cursor().1 >= self.normalised_viewport_height() - size
    }

    /// Viewport size in characters along and across the cursor's rows,
    /// as sent in the mode packet (agon-vdp's
    /// `getNormalisedViewportCharWidth` and `...Height`, as bytes).
    pub fn viewport_chars(&self) -> (u8, u8) {
        let (fw, fh) = self.font_size();
        let (w, h) = (self.viewport.width() / fw, self.viewport.height() / fh);
        if self.behaviour.flip_xy() {
            (h as u8, w as u8)
        } else {
            (w as u8, h as u8)
        }
    }

    /// Cursor position in characters relative to the viewport, normalised
    /// (agon-vdp's `getCursorTextPosition`, which divides by the font
    /// width and height even when rows run down the screen).
    pub fn cursor_chars(&self) -> (u8, u8) {
        let (x, y) = self.normalised_cursor();
        let (fw, fh) = self.font_size();
        ((x / fw) as u8, (y / fh) as u8)
    }

    /// Cursor appearance 0-3: steady, off, fast or slow flash (agon-vdp's
    /// `setCursorAppearance`).
    pub fn set_cursor_appearance(&mut self, appearance: u8) {
        match appearance {
            0 => self.cursor_flashing = false,
            1 => self.cursor_enabled = false,
            2 => {
                self.cursor_flash_rate = CURSOR_FAST_PHASE;
                self.cursor_flashing = true;
            }
            3 => {
                self.cursor_flash_rate = CURSOR_PHASE;
                self.cursor_flashing = true;
            }
            _ => {}
        }
    }

    /// To the start of the row.
    pub fn cursor_cr(&mut self) {
        let (fw, fh) = self.font_size();
        let (b, v) = (self.behaviour, self.viewport);
        if b.flip_xy() {
            self.cursor.1 = if b.invert_vertical() {
                v.y2 + 1 - fh - self.y_adjustment()
            } else {
                v.y1
            };
        } else {
            self.cursor.0 = if b.invert_horizontal() {
                v.x2 + 1 - fw - self.x_adjustment()
            } else {
                v.x1
            };
        }
    }

    /// To the first row.
    fn cursor_top(&mut self) {
        let (fw, fh) = self.font_size();
        let (b, v) = (self.behaviour, self.viewport);
        if b.flip_xy() {
            self.cursor.0 = if b.invert_horizontal() {
                v.x2 + 1 - fw - self.x_adjustment()
            } else {
                v.x1
            };
        } else {
            self.cursor.1 = if b.invert_vertical() {
                v.y2 + 1 - fh - self.y_adjustment()
            } else {
                v.y1
            };
        }
    }

    /// To the end of the row.
    fn cursor_end_row(&mut self) {
        let (fw, fh) = self.font_size();
        let (b, v) = (self.behaviour, self.viewport);
        if b.flip_xy() {
            self.cursor.1 = if b.invert_vertical() {
                v.y1
            } else {
                v.y2 + 1 - fh - self.y_adjustment()
            };
        } else {
            self.cursor.0 = if b.invert_horizontal() {
                v.x1
            } else {
                v.x2 + 1 - fw - self.x_adjustment()
            };
        }
    }

    /// To the last row.
    fn cursor_end_col(&mut self) {
        let (fw, fh) = self.font_size();
        let (b, v) = (self.behaviour, self.viewport);
        if b.flip_xy() {
            self.cursor.0 = if b.invert_horizontal() {
                v.x1
            } else {
                v.x2 + 1 - fw - self.x_adjustment()
            };
        } else {
            self.cursor.1 = if b.invert_vertical() {
                v.y1
            } else {
                v.y2 + 1 - fh - self.y_adjustment()
            };
        }
    }

    pub fn cursor_home(&mut self) {
        self.cursor_cr();
        self.cursor_top();
    }

    /// Move a line up (`dir` -1) or down (1), along the cursor's columns.
    fn move_line(&mut self, dir: i32) {
        let (fw, fh) = self.font_size();
        let b = self.behaviour;
        if b.flip_xy() {
            self.cursor.0 += if b.invert_horizontal() { -fw } else { fw } * dir;
        } else {
            self.cursor.1 += if b.invert_vertical() { -fh } else { fh } * dir;
        }
    }

    /// Move a character back (`dir` -1) or forward (1) along the row.
    fn move_char(&mut self, dir: i32) {
        let (fw, fh) = self.font_size();
        let b = self.behaviour;
        if b.flip_xy() {
            self.cursor.1 += if b.invert_vertical() { -fh } else { fh } * dir;
        } else {
            self.cursor.0 += if b.invert_horizontal() { -fw } else { fw } * dir;
        }
    }

    /// TAB(x, y): ignored if the position is outside the viewport.
    pub fn cursor_tab(&mut self, x: u8, y: u8) {
        let (fw, fh) = self.font_size();
        let (b, v) = (self.behaviour, self.viewport);
        let (col, row) = if b.flip_xy() { (y, x) } else { (x, y) };
        let (col, row) = (i32::from(col), i32::from(row));

        let x_pos = if b.invert_horizontal() {
            v.x2 + 1 - (col + 1) * fw - self.x_adjustment()
        } else {
            v.x1 + col * fw
        };

        let y_pos = if b.invert_vertical() {
            v.y2 + 1 - (row + 1) * fh - self.y_adjustment()
        } else {
            v.y1 + row * fh
        };

        if v.x1 <= x_pos
            && x_pos < v.x2 - self.x_adjustment()
            && v.y1 <= y_pos
            && y_pos < v.y2 - self.y_adjustment()
        {
            self.cursor = (x_pos, y_pos);
        }
    }

    /// Set the text viewport from character coordinates (VDU 28), in
    /// cells of the active font. `false` if the viewport is invalid.
    pub fn set_viewport_chars(
        &mut self,
        screen: Rect,
        left: u8,
        bottom: u8,
        right: u8,
        top: u8,
    ) -> bool {
        let (fw, fh) = self.font_size();
        let r = Rect::new(
            i32::from(left) * fw,
            i32::from(top) * fh,
            (i32::from(right) + 1) * fw - 1,
            (i32::from(bottom) + 1) * fh - 1,
        );

        self.set_viewport(screen, r)
    }

    /// Set the text viewport to `r` in screen pixels, cut at the right
    /// and bottom of the screen; it must be more than a pixel wide and
    /// tall. `false` if it is invalid.
    pub fn set_viewport(&mut self, screen: Rect, mut r: Rect) -> bool {
        r.x2 = r.x2.min(screen.x2);
        r.y2 = r.y2.min(screen.y2);

        if r.x2 > r.x1 && r.y2 > r.y1 {
            self.viewport = r;
            self.ensure_cursor_in_viewport();
            true
        } else {
            false
        }
    }

    /// Home the cursor if it is outside the text viewport
    /// (`ensureCursorInViewport`).
    pub fn ensure_cursor_in_viewport(&mut self) {
        let (r, (cx, cy)) = (self.viewport, self.cursor);
        if cx < r.x1
            || cx > r.x2 - self.x_adjustment()
            || cy < r.y1
            || cy > r.y2 - self.y_adjustment()
        {
            self.cursor_home();
        }
    }

    /// The area the text cursor sprite covers on `screen`: the text
    /// font's cell, cut to the cursor's start and end rows and columns,
    /// with the cell kept on screen. `None` if the cursor has no area.
    pub fn cursor_shape(&self, screen: Rect) -> Option<Rect> {
        let (fw, fh) = self.text_font_size();
        let w = i32::from(self.cursor_h_end).min(fw) - i32::from(self.cursor_h_start);
        let h = i32::from(self.cursor_v_end).min(fh) - i32::from(self.cursor_v_start);
        if w <= 0 || h <= 0 {
            return None;
        }

        let x = self.cursor.0.max(0).min(screen.x2 - (fw - 1)) + i32::from(self.cursor_h_start);
        let y = self.cursor.1.max(0).min(screen.y2 - (fh - 1)) + i32::from(self.cursor_v_start);
        Some(Rect::new(x, y, x + w - 1, y + h - 1))
    }

    /// Scroll direction 0-7 as a unit vector (agon-vdp's `scrollRegion`):
    /// right, left, down, up, then positive and negative X and Y in the
    /// cursor's directions.
    pub fn scroll_vector(&self, direction: u8) -> Option<(i32, i32)> {
        let b = self.behaviour;
        let (h, v) = (
            if b.invert_horizontal() { -1 } else { 1 },
            if b.invert_vertical() { -1 } else { 1 },
        );

        match direction {
            0 => Some((1, 0)),
            1 => Some((-1, 0)),
            2 => Some((0, 1)),
            3 => Some((0, -1)),
            4 | 5 => {
                let s = if direction == 4 { 1 } else { -1 };
                Some(if b.flip_xy() { (0, v * s) } else { (h * s, 0) })
            }
            6 | 7 => {
                let s = if direction == 6 { 1 } else { -1 };
                Some(if b.flip_xy() { (h * s, 0) } else { (0, v * s) })
            }
            _ => None,
        }
    }

    /// Paged mode: lines to go before pausing (agon-vdp's
    /// `resetPagedModeCount`, kept in a signed byte).
    pub fn reset_paged_mode_count(&mut self) {
        let rows = i32::from(self.viewport_chars().1);
        let y = i32::from(self.cursor_chars().1);
        let context = i32::from(self.paged_mode_context);
        self.paged_mode_count = (rows - y).max(rows - context) as i8;
    }

    /// `VDU 14`, `VDU 15` (agon-vdp's `setPagedMode`).
    pub fn set_paged_mode(&mut self, mode: u8) {
        if mode > PAGED_TEMP_ENABLED {
            return;
        }

        self.paged_mode = mode;
        self.reset_paged_mode_count();
    }

    /// `VDU 23, 0, &9A`: paged mode until the VDP is next idle.
    pub fn set_temp_paged_mode(&mut self) {
        match self.paged_mode {
            PAGED_DISABLED => self.paged_mode = PAGED_TEMP_DISABLED,
            PAGED_ENABLED => self.paged_mode = PAGED_TEMP_ENABLED,
            _ => {}
        }
    }

    /// Back to the paged mode before `VDU 23, 0, &9A`.
    pub fn clear_temp_paged_mode(&mut self) {
        match self.paged_mode {
            PAGED_TEMP_DISABLED => self.paged_mode = PAGED_DISABLED,
            PAGED_TEMP_ENABLED => self.paged_mode = PAGED_ENABLED,
            _ => {}
        }
    }

    /// Logical colour `logical` now shows `colour`: update the text and
    /// graphics colours using it (agon-vdp's `updateColours`).
    pub fn update_colours(&mut self, logical: u8, colour: Rgb222) {
        if self.fg_index == logical {
            self.fg = colour;
        }
        if self.bg_index == logical {
            self.bg = colour;
        }
        if self.gfg_index == logical {
            self.gfg = colour;
        }
        if self.gbg_index == logical {
            self.gbg = colour;
        }
    }

    /// A copy for a context stack (agon-vdp's copy constructor), which
    /// drops temporary paged mode.
    pub fn copied(&self) -> Self {
        let mut c = self.clone();
        c.paged_mode &= 1;
        c
    }
}

/// What the text cursor's flash is doing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CursorFlash {
    /// Visible half of the flash cycle.
    pub phase_on: bool,
    /// Start of the current half cycle.
    pub since: Instant,
    /// The cursor as XORed onto the screen (area and pixel value), to be
    /// XORed off again.
    pub drawn: Option<(Rect, u8)>,
}

impl CursorFlash {
    pub fn new() -> Self {
        Self {
            phase_on: true,
            since: Instant::now(),
            drawn: None,
        }
    }
}

/// Characters being plotted one beside another ([`RustyVdp::start_run`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextRun {
    /// Where the next goes, and the last place one can.
    x: i32,
    y: i32,
    end: i32,
    paint: GlyphPaint,
}

impl<H: Hal> RustyVdp<H> {
    /// The screen as a [`Rect`].
    pub(crate) fn screen_rect(&self) -> Rect {
        Rect::new(
            0,
            0,
            i32::from(self.mode.info.width) - 1,
            i32::from(self.mode.info.height) - 1,
        )
    }

    /// Fill `r`, clipped to `clip` and the screen, with `colour`.
    pub(crate) fn fill_clipped(&mut self, r: Rect, clip: Rect, colour: Rgb222) {
        if let Some(clip) = clip.intersect(&self.screen_rect()) {
            let pen = self.pen(colour, crate::draw::PAINT_SET, clip);
            self.paint_rect(r, pen);
        }
    }

    /// The glyph of character `c` in the active font: rows of
    /// `(width + 7) / 8` bytes, most significant bit leftmost.
    pub(crate) fn glyph(&self, c: u8) -> Cow<'_, [u8]> {
        match self.text.font() {
            Some(f) => Cow::Owned(f.glyph(c)),
            None => Cow::Borrowed(&self.font[usize::from(c)][..]),
        }
    }

    /// Draw a glyph 8 pixels wide, `rows`, at `(x, y)`, clipped to `clip`
    /// (which is on the screen), as `paint` gives for the bits a pixel
    /// has. `false`, drawing nothing, if it is clipped at the sides, or the
    /// HAL has no packed rows.
    fn draw_glyph_packed(
        &mut self,
        (x, y): (i32, i32),
        rows: &[u8],
        clip: Rect,
        paint: impl FnOnce(u8) -> GlyphPaint,
    ) -> bool {
        if x < clip.x1 || x + 7 > clip.x2 {
            return false;
        }

        let Some(bpp) = self.hal.video_packed_row(0).map(|row| row.bpp) else {
            return false;
        };

        let (y0, y1) = (y.max(clip.y1), (y + rows.len() as i32 - 1).min(clip.y2));
        if y0 > y1 {
            return true;
        }

        let (paint, shift) = (paint(bpp), bpp.trailing_zeros());
        let mut rows = rows[(y0 - y) as usize..].iter();

        self.hal.video_packed_rows(y0 as u16..y1 as u16 + 1, |row| {
            if let Some(&bits) = rows.next() {
                packed::paint_glyph_row(row.words, shift, x as usize, bits, paint);
            }
        })
    }

    /// How characters are painted at the text cursor, given the bits a pixel
    /// has.
    fn opaque_paint(&self) -> impl FnOnce(u8) -> GlyphPaint + use<H> {
        let fg = self.palette.pixel(self.text.fg);
        let bg = self.palette.pixel(self.text.bg);

        move |bpp| {
            let bg = packed::replicate(bpp, bg);
            let set = Brush {
                clear: 0,
                flip: packed::replicate(bpp, fg) ^ bg,
            };
            let cell = Brush {
                clear: !0,
                flip: bg,
            };

            GlyphPaint { cell, set }
        }
    }

    /// The same at the graphics cursor, where only set pixels are, and the
    /// pen for them.
    fn transparent_paint(&self) -> (Pen, impl FnOnce(u8) -> GlyphPaint + use<H>) {
        let (colour, paint) = (self.text.gfg, self.graphics.fg_paint);
        let pen = self.pen(colour, paint, self.text.graphics_viewport);

        let paint = move |bpp| GlyphPaint {
            cell: Brush { clear: 0, flip: 0 },
            set: pen.brush(bpp),
        };
        (pen, paint)
    }

    /// Draw `glyph` (of the active font) at `(x, y)` in the text colours,
    /// clipped to the text viewport.
    pub(crate) fn draw_glyph(&mut self, x: i32, y: i32, glyph: &[u8]) {
        self.hide_sprites();
        let (fw, fh) = self.text.font_size();

        // Options a suspended terminal left in FabGL's state, which
        // agon-vdp draws text with (PLATFORM-VDP-BUGS.md).
        let canvas = self.fabgl_canvas;
        if canvas.glyph.styled() {
            let Some(clip) = self.text.viewport.intersect(&self.screen_rect()) else {
                return;
            };

            let g = crate::terminal::GlyphDraw {
                x,
                y,
                width: fw as u8,
                height: fh as u8,
                opts: canvas.glyph,
                pen: canvas.pen,
                brush: canvas.brush,
                swap: canvas.swap,
                clip: (clip.x1, clip.y1, clip.x2, clip.y2),
            };

            crate::terminal::draw_glyph(self, &g, |i| glyph.get(i).copied().unwrap_or(0));
            return;
        }

        if fw == 8
            && let Some(clip) = self.text.viewport.intersect(&self.screen_rect())
            && self.draw_glyph_packed(
                (x, y),
                &glyph[..glyph.len().min(fh as usize)],
                clip,
                self.opaque_paint(),
            )
        {
            return;
        }

        let row_bytes = (fw as usize).div_ceil(8);
        let cell = Rect::new(x, y, x + fw - 1, y + fh - 1);

        let Some(vis) = cell
            .intersect(&self.text.viewport)
            .and_then(|r| r.intersect(&self.screen_rect()))
        else {
            return;
        };

        let (fg, bg) = (
            self.palette.pixel(self.text.fg),
            self.palette.pixel(self.text.bg),
        );
        let mut span = [0u8; 256];
        let n = vis.width() as usize;

        for py in vis.y1..=vis.y2 {
            let row = &glyph[(py - y) as usize * row_bytes..];
            for (i, p) in span[..n].iter_mut().enumerate() {
                let col = (vis.x1 - x) as usize + i;
                *p = if row[col / 8] & (0x80 >> (col % 8)) != 0 {
                    fg
                } else {
                    bg
                };
            }

            self.hal
                .video_write_span(vis.x1 as u16, py as u16, &span[..n]);
        }
    }

    /// Scroll `region` by `(dx, dy)` pixels, filling the uncovered strip
    /// with the text background (FabGL's `Canvas::scroll`).
    #[inline(never)]
    pub(crate) fn scroll_region(&mut self, region: Rect, dx: i32, dy: i32) {
        self.hide_sprites();
        let Some(r) = region.intersect(&self.screen_rect()) else {
            return;
        };

        let bg = self.text.bg;
        let (w, h) = (r.width(), r.height());

        if dx.abs() >= w || dy.abs() >= h {
            self.fill_clipped(r, r, bg);
            return;
        }

        let (sx, dxp) = if dx >= 0 {
            (r.x1, r.x1 + dx)
        } else {
            (r.x1 - dx, r.x1)
        };
        let (sy, dyp) = if dy >= 0 {
            (r.y1, r.y1 + dy)
        } else {
            (r.y1 - dy, r.y1)
        };

        let (cw, ch) = (w - dx.abs(), h - dy.abs());
        let screen_w = self.mode.info.width;
        if dx == 0 && w == i32::from(screen_w) {
            // Whole rows: the HAL may just reorder them. The rows that
            // leaves unspecified are the strip filled below.
            self.hal
                .video_move_rows(sy as u16, ch as u16, dyp as u16, screen_w);
        } else {
            self.hal.video_copy_rect(
                sx as u16, sy as u16, cw as u16, ch as u16, dxp as u16, dyp as u16,
            );
        }

        if dy > 0 {
            self.fill_clipped(Rect::new(r.x1, r.y1, r.x2, r.y1 + dy - 1), r, bg);
        } else if dy < 0 {
            self.fill_clipped(Rect::new(r.x1, r.y2 + dy + 1, r.x2, r.y2), r, bg);
        }

        if dx > 0 {
            self.fill_clipped(Rect::new(r.x1, r.y1, r.x1 + dx - 1, r.y2), r, bg);
        } else if dx < 0 {
            self.fill_clipped(Rect::new(r.x2 + dx + 1, r.y1, r.x2, r.y2), r, bg);
        }
    }

    /// Run `f` with the active cursor and viewport (agon-vdp's
    /// `activeCursor` and `activeViewport`) in `text.cursor` and
    /// `text.viewport`. After VDU 5 that is the graphics cursor (`p1`, the
    /// top left of the next character) and the graphics viewport; they are
    /// swapped in for `f` and back out afterwards. As in agon-vdp, moving
    /// the graphics cursor this way leaves the point that relative PLOTs
    /// start from (`up1`) alone, and after VDU 26 the text viewport is the
    /// active one again, even for the graphics cursor.
    pub(crate) fn with_active_cursor<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let t = &mut self.text;
        let (cursor, viewport) = (t.graphics_cursor, t.graphics_viewport_active);
        let saved = (t.cursor, t.viewport);

        if cursor {
            let p1 = self.graphics.p1;
            t.cursor = (p1.0.into(), p1.1.into());
        }

        if viewport {
            t.viewport = t.graphics_viewport;
        }

        let r = f(self);

        let t = &mut self.text;
        if cursor {
            self.graphics.p1 = (t.cursor.0 as i16, t.cursor.1 as i16);
            t.cursor = saved.0;
        }
        if viewport {
            t.viewport = saved.1;
        }

        r
    }

    /// Scroll `region` in direction 0-7 (see [`TextContext::scroll_vector`])
    /// by `movement` pixels, or by a character of the active font if 0
    /// (agon-vdp's `scrollRegion`).
    pub(crate) fn scroll_region_dir(&mut self, region: Rect, direction: u8, movement: i32) {
        let Some((dx, dy)) = self.text.scroll_vector(direction) else {
            return;
        };

        if self.ttxt_mode {
            // The teletext window scrolls a character, whatever the region
            // and movement.
            if (dx, dy) != (0, 0) {
                let bg = self.text.bg;
                self.with_teletext(bg, region, |t| t.scroll(dx, dy));
            }
            return;
        }

        let (fw, fh) = self.text.font_size();
        let m = match movement {
            0 if dx != 0 => fw,
            0 => fh,
            m => m,
        };

        self.scroll_region(region, dx * m, dy * m);
    }

    /// If the cursor has left the viewport, scroll (moving it back in) or
    /// wrap it to the opposite edge. `true` if it wrapped.
    fn cursor_scroll_or_wrap(&mut self) -> bool {
        let t = &self.text;
        let (off_left, off_right) = (t.is_off_left(), t.is_off_right());
        let (off_top, off_bottom) = (t.is_off_top(), t.is_off_bottom());

        if !(off_left || off_right || off_top || off_bottom) {
            return false;
        }

        if !t.graphics_cursor && !t.behaviour.y_wrap() {
            let viewport = t.viewport;
            if off_top {
                // Positive Y: the text moves down a line.
                self.scroll_region_dir(viewport, 6, 0);
                while self.text.is_off_top() {
                    self.text.move_line(1);
                }
                return false;
            }

            if off_bottom {
                self.scroll_region_dir(viewport, 7, 0);
                while self.text.is_off_bottom() {
                    self.text.move_line(-1);
                }
                return false;
            }
        }

        let t = &mut self.text;
        if t.graphics_cursor && t.behaviour.gr_no_special_actions() {
            return false;
        }

        if off_left {
            t.cursor_end_row();
        }
        if off_right {
            t.cursor_cr();
        }
        if off_top {
            t.cursor_end_col();
        }
        if off_bottom {
            t.cursor_top();
        }
        true
    }

    /// VDU 11.
    pub(crate) fn cursor_up(&mut self) {
        self.text.move_line(-1);
        self.cursor_scroll_or_wrap();
    }

    /// VDU 10 (without the paged mode check).
    pub(crate) fn cursor_down(&mut self) {
        self.text.move_line(1);
        self.cursor_scroll_or_wrap();
    }

    /// VDU 10: paged mode may pause output first.
    pub(crate) fn cursor_newline(&mut self) {
        self.check_paged_mode();
        self.cursor_down();
    }

    /// VDU 8.
    pub(crate) fn cursor_left(&mut self) {
        self.text.move_char(-1);
        if self.cursor_scroll_or_wrap() {
            self.cursor_up();
        }
    }

    /// Move right one character. Auto-newline is the caller's job.
    pub(crate) fn cursor_right(&mut self) {
        self.text.move_char(1);
    }

    /// Newline if the cursor is off the right. `true` if it moved.
    pub(crate) fn cursor_auto_newline(&mut self) -> bool {
        let t = &self.text;
        if t.is_off_right() && !(t.graphics_cursor && t.behaviour.gr_no_special_actions()) {
            self.text.cursor_cr();
            self.cursor_down();
            true
        } else {
            false
        }
    }

    /// VDU 9.
    pub(crate) fn cursor_tab_right(&mut self) {
        self.cursor_auto_newline();
        self.cursor_right();
        if self.cursor_auto_newline() {
            self.check_paged_mode();
        }
    }

    /// VDU 23, 0, &8C: move the cursor by a number of pixels, whatever
    /// its directions.
    pub(crate) fn cursor_relative_move(&mut self, dx: i8, dy: i8) {
        self.text.cursor.0 += i32::from(dx);
        self.text.cursor.1 += i32::from(dy);
        if self.text.graphics_cursor || !self.text.behaviour.scroll_protect() {
            if self.text.is_off_right() {
                if self.cursor_auto_newline() {
                    self.check_paged_mode();
                }
            } else {
                self.cursor_scroll_or_wrap();
            }
        }
    }

    /// VDU 31: TAB(x, y), which also restarts the paged mode count.
    pub(crate) fn cursor_tab_xy(&mut self, x: u8, y: u8) {
        self.text.cursor_tab(x, y);
        self.text.reset_paged_mode_count();
    }

    /// Plot a character at the text cursor and advance it (agon-vdp's
    /// `plotString`, one character at a time).
    pub(crate) fn plot_char(&mut self, c: u8) {
        if self.text.is_off_right() {
            self.cursor_auto_newline();
        }

        let (x, y) = self.text.cursor;
        if self.ttxt_mode {
            // To the teletext page, at either cursor; the clipping
            // rectangle and colours are left alone.
            let (bg, viewport) = (self.text.bg, self.text.viewport);
            self.with_teletext(bg, viewport, |t| t.draw_char(x, y, c));
        } else {
            self.draw_char_at_cursor(c, x, y);
        }

        if !self.text.behaviour.x_hold() {
            self.cursor_right();
            if self.text.is_off_right() {
                self.check_paged_mode();
            }
        }

        // While paused, the newline waits until output resumes.
        if self.processor_active()
            && (!self.text.behaviour.scroll_protect() || !self.text.is_on_bottom_row())
        {
            self.cursor_auto_newline();
        }
    }

    /// If characters after one just plotted can be plotted by only drawing
    /// them, where they go: they are in the system font, without the styles a
    /// suspended terminal may leave set, on a row that needs no clipping, and
    /// the cursor moves left to right.
    pub(crate) fn start_run(&mut self) -> Option<TextRun> {
        let t = &self.text;
        if self.ttxt_mode
            || t.behaviour != CursorBehaviour::default()
            || t.font().is_some()
            || t.font_size() != (8, 8)
            || self.fabgl_canvas.glyph.styled()
        {
            return None;
        }

        let ((x, y), viewport) = self.with_active_cursor(|v| (v.text.cursor, v.text.viewport));
        let t = &self.text;
        let clip = if t.graphics_cursor {
            t.graphics_viewport
        } else {
            t.viewport
        };
        let clip = clip.intersect(&self.screen_rect())?;

        // The one after the last must fit too, or plotting that has more to
        // do.
        let end = viewport.x2.min(clip.x2) - 15;
        if x < clip.x1.max(viewport.x1) || x > end || y < clip.y1 || y + 7 > clip.y2 {
            return None;
        }

        let bpp = self.hal.video_packed_row(0)?.bpp;
        let paint = if t.graphics_cursor {
            self.transparent_paint().1(bpp)
        } else {
            self.opaque_paint()(bpp)
        };

        self.hide_sprites();
        Some(TextRun { x, y, end, paint })
    }

    /// Plot the next character of a run, unless plotting it takes more than
    /// drawing it.
    #[inline]
    pub(crate) fn plot_in_run(&mut self, c: u8, run: &mut TextRun) -> bool {
        let c = usize::from(c);
        if run.x > run.end || self.graphics.char_bitmaps[c] != crate::buffers::ALL_BUFFERS {
            return false;
        }

        let Some((bpp, mut rows)) = self.hal.video_rows() else {
            return false;
        };

        let at = (run.x as usize, run.y as usize);
        packed::paint_glyph(
            &mut rows,
            bpp.trailing_zeros(),
            at,
            &self.font[c],
            run.paint,
        );

        run.x += 8;
        true
    }

    /// Put the cursor after the characters of a run.
    pub(crate) fn end_run(&mut self, run: TextRun) {
        self.with_active_cursor(|v| v.text.cursor.0 = run.x);
    }

    /// Draw character `c` at `(x, y)` for the active cursor.
    fn draw_char_at_cursor(&mut self, c: u8, x: i32, y: i32) {
        self.text.clip = if self.text.graphics_cursor {
            self.text.graphics_viewport
        } else {
            self.text.viewport
        };

        // agon-vdp's plotString: the colours (and plain paint options) of
        // the cursor's text, in FabGL's state.
        let c888 = |c: crate::video::Rgb222| c.to_rgb888();
        if self.text.graphics_cursor {
            self.fabgl_canvas.pen = c888(self.text.gfg);
        } else {
            self.fabgl_canvas.pen = c888(self.text.fg);
            self.fabgl_canvas.brush = c888(self.text.bg);
        }

        self.fabgl_canvas.swap = false;

        if self.draw_char_bitmap(c, x, y) {
            // Drawn as a bitmap (VDU 23, 0, &92).
        } else {
            let draw = if self.text.graphics_cursor {
                Self::draw_glyph_transparent
            } else {
                Self::draw_glyph
            };

            if self.text.font().is_none() {
                let glyph = self.font[usize::from(c)];
                draw(self, x, y, &glyph);
            } else {
                let glyph = self.glyph(c).into_owned();
                draw(self, x, y, &glyph);
            }
        }
    }

    /// Draw `glyph` at `(x, y)` for the graphics cursor: only its set
    /// pixels, in the graphics foreground colour and plotting mode,
    /// clipped to the graphics viewport.
    fn draw_glyph_transparent(&mut self, x: i32, y: i32, glyph: &[u8]) {
        let (pen, paint) = self.transparent_paint();
        let (fw, fh) = self.text.font_size();
        self.hide_sprites();

        if fw == 8
            && self.draw_glyph_packed(
                (x, y),
                &glyph[..glyph.len().min(fh as usize)],
                pen.clip,
                paint,
            )
        {
            return;
        }

        let row_bytes = (fw as usize).div_ceil(8);
        let set = |row: &[u8], col: i32| row[col as usize / 8] & (0x80 >> (col % 8)) != 0;

        for r in 0..fh {
            let row = &glyph[r as usize * row_bytes..];
            let py = y + r;
            let mut col = 0;
            while col < fw {
                if !set(row, col) {
                    col += 1;
                    continue;
                }

                let start = col;
                while col < fw && set(row, col) {
                    col += 1;
                }

                self.paint_span(py, x + start, x + col - 1, pen);
            }
        }
    }

    /// VDU 127 (or, for the graphics cursor, VDU 8 then a space): move
    /// left and blank the cell, in the text background, or for the
    /// graphics cursor the graphics background in the foreground plotting
    /// mode, clipped to the graphics viewport.
    pub(crate) fn plot_backspace(&mut self) {
        self.cursor_left();

        let (x, y) = self.text.cursor;
        if self.ttxt_mode {
            let (bg, viewport) = (self.text.bg, self.text.viewport);
            self.with_teletext(bg, viewport, |t| t.draw_char(x, y, b' '));
            return;
        }

        let (fw, fh) = self.text.font_size();
        let cell = Rect::new(x, y, x + fw - 1, y + fh - 1);

        let t = &self.text;
        if t.graphics_cursor {
            let pen = self.pen(t.gbg, self.graphics.fg_paint, t.graphics_viewport);
            self.paint_rect(cell, pen);
        } else {
            let (viewport, bg) = (t.viewport, t.bg);
            self.fill_clipped(cell, viewport, bg);
        }
    }

    /// VDU 12: clear the text viewport to the text background and home
    /// the active cursor (after VDU 5, the graphics cursor goes to the top
    /// left of the graphics viewport). The paged mode count restarts.
    pub fn cls(&mut self) {
        // agon-vdp takes all sprites off the screen for good.
        self.activate_sprites(0);

        let (viewport, bg) = (self.text.viewport, self.text.bg);
        self.text.clip = viewport;

        if self.ttxt_mode {
            // The teletext window, which VDU 28 set as the text viewport.
            self.with_teletext(bg, viewport, Teletext::cls);
        } else {
            self.fill_clipped(viewport, viewport, bg);
        }

        self.fabgl_canvas.brush = bg.to_rgb888();
        self.fabgl_canvas.swap = false;

        self.with_active_cursor(|v| {
            v.text.cursor_home();
            let mode = v.text.paged_mode;
            v.text.set_paged_mode(mode);
        });
    }

    /// VDU 16: clear the graphics viewport to the graphics background.
    pub(crate) fn clg(&mut self) {
        let (viewport, bg) = (self.text.graphics_viewport, self.text.gbg);
        self.text.clip = viewport;

        if self.ttxt_mode {
            // agon-vdp clears the teletext window, as CLS.
            self.with_teletext(bg, viewport, Teletext::cls);
        } else {
            self.fill_clipped(viewport, viewport, bg);
        }

        // The graphics cursor goes to 0,0, as on the BBC Micro.
        self.graphics.push_point(0, 0);
    }

    /// VDU 17: set the text foreground (0-63) or background (128-191)
    /// colour.
    pub(crate) fn set_text_colour(&mut self, colour: u8) {
        if self.ttxt_mode {
            return;
        }

        let index = colour % self.palette.colours();
        let c = self.logical_colour(index);

        match colour {
            0..64 => {
                self.text.fg_index = index;
                self.text.fg = c;
                graphics_log!(self, "vdu_colour: tfg {} = {:02X}\n\r", colour, c.bits());
            }
            128..192 => {
                self.text.bg_index = index;
                self.text.bg = c;
                graphics_log!(self, "vdu_colour: tbg {} = {:02X}\n\r", colour, c.bits());
            }
            _ => graphics_log!(self, "vdu_colour: invalid colour {}\n\r", colour),
        }
    }

    /// VDU 18: set the graphics foreground or background colour, and the
    /// plotting mode used with it.
    pub(crate) fn set_graphics_colour(&mut self, mode: u8, colour: u8) {
        if mode > 7 || self.ttxt_mode {
            return;
        }

        let index = colour % self.palette.colours();
        let c = self.logical_colour(index);

        match colour {
            0..64 => (self.text.gfg_index, self.text.gfg) = (index, c),
            128..192 => (self.text.gbg_index, self.text.gbg) = (index, c),
            _ => graphics_log!(self, "vdu_gcol: invalid colour {}\n\r", colour),
        }

        if colour < 128 {
            self.graphics.fg_paint = mode;
        } else {
            self.graphics.bg_paint = mode;
        }
    }

    /// Logical colour `logical` now shows `colour`: update the text and
    /// graphics colours using it (agon-vdp's `updateColours`).
    pub(crate) fn update_colours(&mut self, logical: u8, colour: Rgb222) {
        self.text.update_colours(logical, colour);
        for ctx in self.contexts.saved_mut() {
            ctx.text.update_colours(logical, colour);
        }
    }

    /// Remove the cursor from the screen, if it is drawn.
    pub(crate) fn hide_cursor(&mut self) {
        if let Some((r, colour)) = self.cursor_flash.drawn.take() {
            self.xor_clipped(r, colour);
        }
    }

    /// Draw or remove the cursor to match its flash state at `now`.
    pub(crate) fn update_cursor(&mut self, now: Instant) {
        let t = &self.text;
        if t.cursor_flashing && now.duration_since(self.cursor_flash.since) >= t.cursor_flash_rate {
            self.cursor_flash.phase_on = !self.cursor_flash.phase_on;
            self.cursor_flash.since = now;
            if self.ttxt_mode {
                // Teletext flashes in time with the cursor.
                self.hide_cursor();
                let (bg, viewport) = (self.text.bg, self.text.viewport);
                self.with_teletext(bg, viewport, Teletext::flash);
            }
        }

        let t = &self.text;
        let visible = t.cursor_enabled
            && !t.graphics_cursor
            && (self.cursor_flash.phase_on || !t.cursor_flashing);

        // XOR turns background pixels into foreground ones and back.
        let xor = self.palette.pixel(t.fg) ^ self.palette.pixel(t.bg);
        let want = if visible {
            t.cursor_shape(self.screen_rect()).map(|r| (r, xor))
        } else {
            None
        };

        if want != self.cursor_flash.drawn {
            self.hide_cursor();
            if let Some((r, colour)) = want {
                self.xor_clipped(r, colour);
                self.cursor_flash.drawn = want;
            }
        }
    }

    /// When the cursor next needs updating, as a timeout from `now`.
    pub(crate) fn cursor_deadline(&self, now: Instant) -> Option<Duration> {
        let t = &self.text;
        // In mode 7, flashing text goes on with the cursor off.
        if !t.cursor_flashing || !(t.cursor_enabled || self.ttxt_mode) {
            return None;
        }

        Some((self.cursor_flash.since + t.cursor_flash_rate).saturating_duration_since(now))
    }

    fn xor_clipped(&mut self, r: Rect, pixel: u8) {
        if let Some(r) = r.intersect(&self.screen_rect()) {
            self.hal.video_xor_rect(
                r.x1 as u16,
                r.y1 as u16,
                r.width() as u16,
                r.height() as u16,
                pixel,
            );
        }
    }
}
