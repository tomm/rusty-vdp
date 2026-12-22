//! Mode 7: teletext, following agon-vdp's `agon_ttxt.h` (by Lennart
//! Benschop).
//!
//! The screen is 40x25 character cells of 16x19 pixels (16x20 on screens
//! 500 or more pixels tall), on a 640x480 16-colour mode. What is on it is
//! kept as the bytes written to each cell, and teletext control codes
//! (0x80-0x9F, or 0x00-0x1F through VDU 27) change how the cells after them
//! on the row are shown: colours, graphics, flashing, double height and so
//! on. Writing a cell redraws as much of the row (and the rows below) as
//! the codes make depend on it.
//!
//! [`Teletext`] keeps the page and works out what to draw, which it queues
//! as [`Op`]s for the VDP to draw.

use crate::font::{FONT_ASCENT, FONT_HEIGHT, FONT_WIDTH};
use crate::teletext_font::TTXT_FONT;
use crate::text::Rect;
use crate::video::{Rgb222, VideoMode};
use crate::{Hal, RustyVdp};

/// Character cells across and down the page.
pub const COLS: usize = 40;
pub const ROWS: usize = 25;
/// Character cell width in pixels.
pub const CHAR_WIDTH: u8 = 16;
/// The font's ascent (agon-vdp's teletext `FontInfo`).
pub const ASCENT: u8 = 12;

// State flags: how the next character is shown (`TTXT_STATE_FLAG_...`).
const FLAG_FLASH: u8 = 0x01;
const FLAG_CONCEAL: u8 = 0x02;
/// Double height is on.
const FLAG_HEIGHT: u8 = 0x04;
const FLAG_GRAPH: u8 = 0x08;
const FLAG_SEPARATE: u8 = 0x10;
const FLAG_HOLD: u8 = 0x20;
/// The row is the lower half of a double height row.
const FLAG_DHLOW: u8 = 0x40;

// Double height status of a row.
const DH_NONE: u8 = 0;
const DH_TOP: u8 = 1;
const DH_BOTTOM: u8 = 2;

// The teletext colours (agon-vdp's `COLOUR_...`).
const BLACK: Rgb222 = Rgb222::new(0x00);
const RED: Rgb222 = Rgb222::new(0x30);
const GREEN: Rgb222 = Rgb222::new(0x0C);
const YELLOW: Rgb222 = Rgb222::new(0x3C);
const BLUE: Rgb222 = Rgb222::new(0x03);
const MAGENTA: Rgb222 = Rgb222::new(0x33);
const CYAN: Rgb222 = Rgb222::new(0x0F);
const WHITE: Rgb222 = Rgb222::new(0x3F);

/// The foreground colour set by alphanumeric or graphics colour codes
/// 1-7 (`c & 7`).
const COLOURS: [Rgb222; 8] = [BLACK, RED, GREEN, YELLOW, BLUE, MAGENTA, CYAN, WHITE];

/// A teletext control code (agon-vdp's `IS_CONTROL`).
const fn is_control(c: u8) -> bool {
    c & 0x60 == 0
}

/// Which part of a glyph is drawn: all of it, or the top or bottom half
/// stretched to double height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    Normal,
    Top,
    Bottom,
}

/// Drawing for the VDP to do, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Draw glyph `c` (an index into the teletext font, see
    /// [`glyph_row`]) in cell `(col, row)`.
    Char {
        col: u8,
        row: u8,
        c: u8,
        half: Half,
        fg: Rgb222,
        bg: Rgb222,
    },
    /// Clear the whole screen to the current brush colour (FabGL's
    /// `Canvas::clear`).
    Clear,
    /// Scroll the scrolling region up a character row (FabGL's
    /// `Canvas::scroll`).
    ScrollUp,
}

/// How [`Teletext::process_line`] goes through a row (agon-vdp's
/// `agon_ttxt_op_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineOp {
    /// Work out the state for the character at a column.
    Scan,
    /// A control code was written or overwritten: redraw from its column,
    /// and the rows below if double height changes.
    Update,
    /// Redraw the flashing characters.
    Flash,
    /// Redraw the whole row (but not those below).
    Repaint,
}

/// The teletext page and the state of drawing it (agon-vdp's `agon_ttxt`).
#[derive(Clone, Debug)]
pub struct Teletext {
    /// Character cell height: 19 or 20 pixels.
    height: u8,
    /// The bytes written to each cell (on the heap: the firmware's main
    /// task has a small stack).
    buf: Vec<u8>,
    /// Double height status of each row (`DH_...`).
    dh: [u8; ROWS],
    /// The cell last drawn to, so the next one along the row needs no
    /// scan (-1: none).
    last_row: i32,
    last_col: i32,
    /// The state the next character is shown in.
    flags: u8,
    fg: Rgb222,
    bg: Rgb222,
    half: Half,
    /// The text window, which only cls and scroll use.
    left: usize,
    bottom: usize,
    right: usize,
    top: usize,
    /// Flashing characters show in this phase.
    flash_phase: bool,
    /// Drawing to do.
    pub ops: Vec<Op>,
}

impl Teletext {
    /// A blank page, before [`init`](Self::init).
    pub fn new() -> Self {
        Self {
            height: 19,
            buf: vec![b' '; COLS * ROWS],
            dh: [DH_NONE; ROWS],
            last_row: -1,
            last_col: -1,
            flags: 0,
            fg: WHITE,
            bg: BLACK,
            half: Half::Normal,
            left: 0,
            bottom: ROWS - 1,
            right: COLS - 1,
            top: 0,
            flash_phase: false,
            ops: Vec::new(),
        }
    }

    /// Start teletext on a screen `screen_height` pixels tall: the full
    /// screen as the window, and a clear page. The flash phase is kept.
    pub fn init(&mut self, screen_height: u16) {
        self.height = if screen_height >= 500 { 20 } else { 19 };
        self.set_window(0, ROWS - 1, COLS - 1, 0);
        self.cls();
    }

    /// Character cell height in pixels.
    pub fn height(&self) -> u8 {
        self.height
    }

    /// The cell at pixel `(x, y)`, if on the page.
    fn cell(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        // As C, dividing rounds towards zero.
        let (cx, cy) = (x / i32::from(CHAR_WIDTH), y / i32::from(self.height));
        ((0..COLS as i32).contains(&cx) && (0..ROWS as i32).contains(&cy))
            .then_some((cx as usize, cy as usize))
    }

    /// The byte written to the cell at pixel `(x, y)`; 0 off the page.
    pub fn screen_char(&self, x: i32, y: i32) -> u8 {
        self.cell(x, y)
            .map_or(0, |(cx, cy)| self.buf[cy * COLS + cx])
    }

    /// Glyph index of displayable character `c` in the current state.
    fn translate(&self, c: u8) -> u8 {
        // ASCII to the teletext character set's code points. Done before
        // the top bit is dropped and graphics are picked, so `#` (and so
        // `_` and `` ` ``) are not the graphics they should be in graphics
        // mode (PLATFORM-VDP-BUGS.md).
        let c = match c {
            b'#' => b'_',
            b'_' => b'`',
            b'`' => b'#',
            c => c,
        } & 0x7f;

        if self.flags & FLAG_GRAPH != 0 && c & 0x20 != 0 {
            // Characters 0x20-0x3F and 0x60-0x7F are graphics.
            if self.flags & FLAG_SEPARATE != 0 {
                c + 128
            } else {
                c + 96
            }
        } else {
            c
        }
    }

    /// Show glyph `c` in a cell, in the current state.
    fn display(&mut self, col: usize, row: usize, c: u8) {
        let f = self.flags;
        let blank = f & FLAG_CONCEAL != 0
            || (f & FLAG_DHLOW != 0 && f & FLAG_HEIGHT == 0)
            || (f & FLAG_FLASH != 0 && !self.flash_phase);

        self.ops.push(Op::Char {
            col: col as u8,
            row: row as u8,
            c: if blank { b' ' } else { c },
            half: self.half,
            fg: self.fg,
            bg: self.bg,
        });
    }

    /// Go through row `row`'s control codes up to column `col` (all of
    /// them unless scanning), drawing as `op` says (agon-vdp's
    /// `process_line`). If the row's double height status changes, the
    /// row below is gone through too, from its start.
    fn process_line(&mut self, mut row: usize, mut col: usize, op: LineOp) {
        let mut redraw = op == LineOp::Repaint;
        loop {
            let max_col = if op == LineOp::Scan { col } else { COLS };
            self.half = Half::Normal;
            self.flags = if self.dh[row] == DH_BOTTOM {
                FLAG_DHLOW
            } else {
                0
            };

            let old_dh = self.dh[row];
            if op == LineOp::Update && self.dh[row] == DH_TOP {
                // A control code changed: work out the double height of
                // this row and the next again.
                self.dh[row] = DH_NONE;
                if row < ROWS - 1 {
                    self.dh[row + 1] = DH_NONE;
                }
            }

            self.bg = BLACK;
            self.fg = WHITE;

            let mut held = 0u8;
            for i in 0..max_col {
                let c = self.buf[row * COLS + i];
                if op == LineOp::Update && i == col {
                    redraw = true;
                }

                if !is_control(c) {
                    let t = self.translate(c);
                    held = if t >= 128 { t } else { 0 };
                    if redraw {
                        self.display(i, row, t);
                    }
                    continue;
                }

                // Codes that act on their own cell.
                match c & 0x7f {
                    0x09 => {
                        self.flags &= !FLAG_FLASH;
                        if op == LineOp::Flash {
                            redraw = false;
                        }
                    }
                    0x0C => {
                        self.flags &= !FLAG_HEIGHT;
                        held = 0;
                        self.half = Half::Normal;
                    }
                    0x0D => {
                        self.flags |= FLAG_HEIGHT;
                        held = 0;
                        self.half = match self.dh[row] {
                            DH_NONE => {
                                self.dh[row] = DH_TOP;
                                if row < ROWS - 1 {
                                    self.dh[row + 1] = DH_BOTTOM;
                                }
                                Half::Top
                            }
                            DH_TOP => Half::Top,
                            _ => Half::Bottom,
                        };
                    }
                    0x18 => self.flags |= FLAG_CONCEAL,
                    0x1C => self.bg = BLACK,
                    0x1D => self.bg = self.fg,
                    0x1E => self.flags |= FLAG_HOLD,
                    _ => {}
                }

                if redraw {
                    let shown = if held != 0 && self.flags & FLAG_HOLD != 0 {
                        held
                    } else {
                        b' '
                    };
                    self.display(i, row, shown);
                }

                // Codes that act from the next cell.
                match c & 0x7f {
                    code @ 0x01..=0x07 => {
                        self.fg = COLOURS[usize::from(code)];
                        held = 0;
                        self.flags &= !(FLAG_GRAPH | FLAG_CONCEAL);
                    }
                    0x08 => {
                        self.flags |= FLAG_FLASH;
                        if op == LineOp::Flash {
                            redraw = true;
                        }
                    }
                    code @ 0x11..=0x17 => {
                        self.fg = COLOURS[usize::from(code & 7)];
                        self.flags |= FLAG_GRAPH;
                        self.flags &= !FLAG_CONCEAL;
                    }
                    0x19 => self.flags &= !FLAG_SEPARATE,
                    0x1A => self.flags |= FLAG_SEPARATE,
                    0x1F => self.flags &= !FLAG_HOLD,
                    _ => {}
                }
            }

            row += 1;
            col = 0;
            // agon-vdp goes on past the last row, reading past the end of
            // the page (PLATFORM-VDP-BUGS.md).
            if old_dh == self.dh[row - 1] || row >= ROWS {
                break;
            }
        }
    }

    /// Write `c` to the cell at pixel `(x, y)` and draw it (agon-vdp's
    /// `draw_char`). Off the page, nothing happens.
    pub fn draw_char(&mut self, x: i32, y: i32, c: u8) {
        let Some((cx, cy)) = self.cell(x, y) else {
            return;
        };

        let i = cy * COLS + cx;
        let old = self.buf[i];
        self.buf[i] = c;

        if is_control(c) || is_control(old) || (cx < COLS - 1 && is_control(self.buf[i + 1])) {
            // A control code added or removed: redraw from here on.
            self.process_line(cy, cx, LineOp::Update);
            self.last_row = -1;
            return;
        }

        if cx as i32 != self.last_col + 1 || cy as i32 != self.last_row {
            // Not just along from the last character: work out the state.
            // (agon-vdp only notes the cell scanned to, so every other
            // character along a row scans again.)
            self.process_line(cy, cx, LineOp::Scan);
            self.last_col = cx as i32;
            self.last_row = cy as i32;
        }

        let t = self.translate(c);
        self.display(cx, cy, t);
    }

    /// Scroll the window a cell in direction `(x, y)`: one of them is 0,
    /// the other 1 or -1 (agon-vdp's `scroll`).
    pub fn scroll(&mut self, x: i32, y: i32) {
        let (l, r, t, b) = (self.left, self.right, self.top, self.bottom);
        if l == 0 && r == COLS - 1 && t == 0 && b == ROWS - 1 && y < 0 {
            // The whole page up: scroll the screen.
            self.buf.copy_within(COLS.., 0);
            self.buf[(ROWS - 1) * COLS..].fill(b' ');
            self.last_row -= 1;

            self.dh.copy_within(1.., 0);
            self.dh[ROWS - 1] = if self.dh[ROWS - 2] == DH_TOP {
                DH_BOTTOM
            } else {
                DH_NONE
            };
            self.ops.push(Op::ScrollUp);

            if self.dh[0] == DH_BOTTOM {
                // The top row was the bottom half of a double height row.
                self.dh[0] = DH_TOP;
                self.process_line(0, 0, LineOp::Update);
                self.last_row = -1;
            }
            return;
        }

        let w = r + 1 - l;
        if y < 0 {
            for row in t..b {
                let from = (row + 1) * COLS + l;
                self.buf.copy_within(from..from + w, row * COLS + l);
            }
            self.buf[b * COLS + l..b * COLS + l + w].fill(b' ');
        } else if y > 0 {
            for row in (t + 1..=b).rev() {
                let from = (row - 1) * COLS + l;
                self.buf.copy_within(from..from + w, row * COLS + l);
            }
            self.buf[t * COLS + l..t * COLS + l + w].fill(b' ');
        } else if x < 0 {
            for row in t..=b {
                let s = row * COLS;
                self.buf.copy_within(s + l + 1..s + r + 1, s + l);
                self.buf[s + r] = b' ';
            }
        } else {
            for row in t..=b {
                let s = row * COLS;
                self.buf.copy_within(s + l..s + r, s + l + 1);
                self.buf[s + l] = b' ';
            }
        }

        self.repaint();
    }

    /// Work out double height again, and redraw every row.
    fn repaint(&mut self) {
        self.dh = [DH_NONE; ROWS];
        for row in 0..ROWS {
            self.process_line(row, COLS, LineOp::Repaint);
        }
    }

    /// Clear the window (agon-vdp's `cls`).
    pub fn cls(&mut self) {
        self.last_row = -1;
        self.last_col = -1;

        let (l, r, t, b) = (self.left, self.right, self.top, self.bottom);
        if l == 0 && r == COLS - 1 && t == 0 && b == ROWS - 1 {
            self.buf.fill(b' ');
            self.dh = [DH_NONE; ROWS];
            self.ops.push(Op::Clear);
        } else {
            for row in t..=b {
                self.buf[row * COLS + l..=row * COLS + r].fill(b' ');
            }
            self.repaint();
        }
    }

    /// Change the flash phase, redrawing the rows with flashing text
    /// (agon-vdp's `flash`, done as the text cursor flashes).
    pub fn flash(&mut self) {
        self.flash_phase = !self.flash_phase;

        let mut updated = false;
        for row in 0..ROWS {
            if self.buf[row * COLS..(row + 1) * COLS]
                .iter()
                .any(|&c| c & 0x7f == 0x08)
            {
                self.process_line(row, COLS, LineOp::Flash);
                updated = true;
            }
        }

        if updated && self.last_row >= 0 {
            // Back to the state for the next character written.
            let (row, col) = (self.last_row as usize, self.last_col.max(0) as usize);
            self.process_line(row, col, LineOp::Scan);
        }
    }

    /// Set the window, in cells, that cls and scroll act on.
    pub fn set_window(&mut self, left: usize, bottom: usize, right: usize, top: usize) {
        (self.left, self.bottom, self.right, self.top) = (left, bottom, right, top);
    }
}

impl Default for Teletext {
    fn default() -> Self {
        Self::new()
    }
}

/// Row `row` of glyph `c` (from [`Op::Char`]) in a font `height` rows
/// tall, as drawn for `half`: 16 pixels, most significant bit leftmost.
pub fn glyph_row(height: u8, c: u8, half: Half, row: u8) -> u16 {
    if c < 32 {
        // Never drawn: agon-vdp leaves these glyphs unset.
        return 0;
    }

    let src = match half {
        Half::Normal => row,
        Half::Top => row / 2,
        Half::Bottom if height == 20 => 10 + row / 2,
        Half::Bottom => 9 + row.div_ceil(2),
    };

    normal_row(height, c, src)
}

/// Row `row` of glyph `c` at normal height (agon-vdp's `m_font_data_norm`).
fn normal_row(height: u8, c: u8, row: u8) -> u16 {
    if c >= 128 {
        return graphics_row(height, c, row);
    }

    // The UK teletext character set where it differs from ASCII.
    let src = match c {
        b'#' => 163,  // Pound sign.
        b'[' => 143,  // Left arrow.
        b'\\' => 189, // 1/2.
        b']' => 144,  // Right arrow.
        b'^' => 141,  // Up arrow.
        b'_' => b'#', // Hash.
        b'`' => 151,  // Em dash.
        b'{' => 188,  // 1/4.
        b'|' => 157,  // Double vertical bar.
        b'}' => 190,  // 3/4.
        b'~' => 247,  // Division.
        127 => 129,   // Block.
        c => c,
    };

    // Stored with the left 8 pixels in the low byte.
    TTXT_FONT[usize::from(src)][usize::from(row)].swap_bytes()
}

/// Row `row` of block graphics glyph `c` (128-255): 128-159 and 192-223
/// contiguous, 160-191 and 224-255 separated, each of six blocks in two
/// columns and three bands, bit 0 the top left and bit 5 the bottom right
/// (agon-vdp's `set_graph_char`).
fn graphics_row(height: u8, c: u8, row: u8) -> u16 {
    let pattern = (c & 0x1f) | if c >= 192 { 0x20 } else { 0 };
    let contiguous = c & 0x20 == 0;
    let bands: [u8; 3] = if height == 19 { [6, 7, 6] } else { [7, 6, 7] };

    let (mut band, mut start) = (0, 0);
    while band < 2 && row >= start + bands[band] {
        start += bands[band];
        band += 1;
    }

    // Separated blocks leave the first and last rows of their band clear,
    // and a pixel each side.
    let inner = row != start && row != start + bands[band] - 1;

    let byte = |dot: u8| match (dot & 1 != 0, contiguous, inner) {
        (true, true, _) => 0xffu16,
        (true, false, true) => 0x7e,
        _ => 0,
    };

    byte(pattern >> (2 * band)) << 8 | byte(pattern >> (2 * band + 1))
}

impl<H: Hal> RustyVdp<H> {
    /// Start mode 7's page, kept from the last time it was on (as
    /// agon-vdp's single `ttxt_instance`), or turn teletext off for other
    /// modes. The screen is cleared by the mode change.
    #[inline(never)]
    pub(crate) fn start_teletext(&mut self, mode: &VideoMode) {
        self.ttxt_mode = mode.is_teletext();
        if self.ttxt_mode {
            let t = self.teletext.get_or_insert_with(Box::default);
            t.init(mode.info.height);
            t.ops.clear();
        }
    }

    /// The teletext page, in mode 7.
    pub(crate) fn teletext(&self) -> Option<&Teletext> {
        self.teletext.as_deref().filter(|_| self.ttxt_mode)
    }

    /// The system font's width, height and ascent in the current mode.
    pub(crate) fn system_font(&self) -> (u8, u8, u8) {
        match self.teletext() {
            Some(t) => (CHAR_WIDTH, t.height(), ASCENT),
            None => (FONT_WIDTH as u8, FONT_HEIGHT as u8, FONT_ASCENT),
        }
    }

    /// In mode 7, run `f` on the page and draw what it asks for: clearing
    /// the screen fills it with `brush`, and scrolling moves `region`.
    /// Characters are clipped to FabGL's clipping rectangle (`text.clip`),
    /// as agon-vdp draws them through the canvas.
    pub(crate) fn with_teletext(
        &mut self,
        brush: Rgb222,
        region: Rect,
        f: impl FnOnce(&mut Teletext),
    ) {
        if !self.ttxt_mode {
            return;
        }

        let Some(t) = self.teletext.as_mut() else {
            return;
        };

        f(t);
        let height = t.height();
        let mut ops = std::mem::take(&mut t.ops);
        for op in &ops {
            match *op {
                Op::Char {
                    col,
                    row,
                    c,
                    half,
                    fg,
                    bg,
                } => {
                    self.draw_teletext_char(height, col, row, c, half, fg, bg);
                }
                Op::Clear => {
                    let screen = self.screen_rect();
                    self.fill_clipped(screen, screen, brush);
                    self.fabgl_canvas.brush = brush.to_rgb888();
                }
                Op::ScrollUp => self.scroll_region(region, 0, -i32::from(height)),
            }
        }

        ops.clear();
        if let Some(t) = self.teletext.as_mut() {
            t.ops = ops;
        }
    }

    /// Draw teletext glyph `c` in cell `(col, row)`, with the background.
    #[allow(clippy::too_many_arguments)]
    fn draw_teletext_char(
        &mut self,
        height: u8,
        col: u8,
        row: u8,
        c: u8,
        half: Half,
        fg: Rgb222,
        bg: Rgb222,
    ) {
        self.hide_sprites();

        // agon-vdp leaves the canvas's pen and brush in these colours.
        self.fabgl_canvas.pen = fg.to_rgb888();
        self.fabgl_canvas.brush = bg.to_rgb888();

        let (w, h) = (i32::from(CHAR_WIDTH), i32::from(height));
        let (x, y) = (i32::from(col) * w, i32::from(row) * h);
        let cell = Rect::new(x, y, x + w - 1, y + h - 1);

        let Some(vis) = cell
            .intersect(&self.text.clip)
            .and_then(|r| r.intersect(&self.screen_rect()))
        else {
            return;
        };

        let (fg, bg) = (self.palette.pixel(fg), self.palette.pixel(bg));
        let mut span = [0u8; CHAR_WIDTH as usize];
        let n = vis.width() as usize;

        for py in vis.y1..=vis.y2 {
            let bits = glyph_row(height, c, half, (py - y) as u8);
            for (i, p) in span[..n].iter_mut().enumerate() {
                let px = (vis.x1 - x) as usize + i;
                *p = if bits & (0x8000 >> px) != 0 { fg } else { bg };
            }

            self.hal
                .video_write_span(vis.x1 as u16, py as u16, &span[..n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(t: &Teletext, c: u8, half: Half) -> Vec<u16> {
        (0..t.height())
            .map(|r| glyph_row(t.height(), c, half, r))
            .collect()
    }

    fn page() -> Teletext {
        let mut t = Teletext::new();
        t.init(480);
        t.ops.clear();
        t
    }

    /// Write `s` along row `row` from column `col`, as text output does.
    fn write(t: &mut Teletext, col: usize, row: usize, s: &[u8]) {
        for (i, &c) in s.iter().enumerate() {
            t.draw_char(((col + i) * 16) as i32, (row * 19) as i32, c);
        }
    }

    /// The last drawing of each cell, as `(glyph, half, fg, bg)`.
    fn drawn(t: &Teletext) -> std::collections::HashMap<(u8, u8), (u8, Half, Rgb222, Rgb222)> {
        let mut m = std::collections::HashMap::new();
        for op in &t.ops {
            if let Op::Char {
                col,
                row,
                c,
                half,
                fg,
                bg,
            } = *op
            {
                m.insert((col, row), (c, half, fg, bg));
            }
        }

        m
    }

    #[test]
    fn characters_map_to_the_uk_set() {
        let t = page();
        // ASCII # shows the hash glyph, stored in place of _.
        assert_eq!(t.translate(b'#'), b'_');
        assert_eq!(glyph(&t, b'_', Half::Normal)[5], 0x3ffc);

        let a: Vec<u16> = TTXT_FONT[65][..19].iter().map(|w| w.swap_bytes()).collect();
        assert_eq!(glyph(&t, b'A', Half::Normal), a);
    }

    #[test]
    fn graphics_glyphs() {
        // Pattern 1 (top left) contiguous: rows 0-5 of the left half.
        let g: Vec<u16> = (0..19)
            .map(|r| glyph_row(19, 128 + 1, Half::Normal, r))
            .collect();
        assert_eq!(&g[..6], &[0xff00; 6]);
        assert!(g[6..].iter().all(|&r| r == 0));

        // Separated: the band's first and last rows clear, 0x7e between.
        let g: Vec<u16> = (0..19)
            .map(|r| glyph_row(19, 160 + 1, Half::Normal, r))
            .collect();
        assert_eq!(g[0], 0);
        assert_eq!(&g[1..5], &[0x7e00; 4]);
        assert_eq!(g[5], 0);

        // Pattern 32+i: bottom right.
        let g: Vec<u16> = (0..19)
            .map(|r| glyph_row(19, 192, Half::Normal, r))
            .collect();
        assert!(g[..13].iter().all(|&r| r == 0));
        assert_eq!(&g[13..], &[0x00ff; 6]);

        // 20 rows: bands of 7, 6, 7.
        assert_eq!(glyph_row(20, 128 + 4, Half::Normal, 7), 0xff00);
        assert_eq!(glyph_row(20, 128 + 4, Half::Normal, 6), 0);
    }

    #[test]
    fn double_height_halves() {
        assert_eq!(
            glyph_row(19, b'A', Half::Top, 3),
            glyph_row(19, b'A', Half::Normal, 1)
        );
        assert_eq!(
            glyph_row(19, b'A', Half::Bottom, 0),
            glyph_row(19, b'A', Half::Normal, 9)
        );
        assert_eq!(
            glyph_row(19, b'A', Half::Bottom, 1),
            glyph_row(19, b'A', Half::Normal, 10)
        );
        assert_eq!(
            glyph_row(19, b'A', Half::Bottom, 18),
            glyph_row(19, b'A', Half::Normal, 18)
        );
        assert_eq!(
            glyph_row(20, b'A', Half::Bottom, 19),
            glyph_row(20, b'A', Half::Normal, 19)
        );
    }

    #[test]
    fn colour_codes_act_from_the_next_cell() {
        let mut t = page();
        write(&mut t, 0, 0, b"\x81AB");
        let d = drawn(&t);
        assert_eq!(d[&(0, 0)], (b' ', Half::Normal, WHITE, BLACK));
        assert_eq!(d[&(1, 0)], (b'A', Half::Normal, RED, BLACK));
        assert_eq!(d[&(2, 0)], (b'B', Half::Normal, RED, BLACK));

        // Inserting a code before redraws the rest of the row.
        t.ops.clear();
        t.draw_char(0, 0, 0x82);
        let d = drawn(&t);
        assert_eq!(d[&(1, 0)].2, GREEN);
        assert_eq!(d[&(39, 0)], (b' ', Half::Normal, GREEN, BLACK));
    }

    #[test]
    fn new_background_and_graphics() {
        let mut t = page();
        // Blue graphics, new background (in this cell), then white text.
        write(&mut t, 0, 1, b"\x94\x9d\x87a");
        let d = drawn(&t);
        assert_eq!(d[&(1, 1)].3, BLUE);
        assert_eq!(d[&(3, 1)], (b'a', Half::Normal, WHITE, BLUE));

        let mut t = page();
        write(&mut t, 0, 0, b"\x91a\x9a!");
        let d = drawn(&t);
        assert_eq!(d[&(1, 0)].0, b'a' + 96);
        assert_eq!(d[&(3, 0)].0, b'!' + 128);
        assert_eq!(t.screen_char(16, 0), b'a');
    }

    #[test]
    fn double_height_rows() {
        let mut t = page();
        write(&mut t, 0, 3, b"\x8dHi");
        write(&mut t, 0, 4, b"\x8dHi");
        let d = drawn(&t);
        assert_eq!(d[&(1, 3)].1, Half::Top);
        assert_eq!(d[&(1, 4)].1, Half::Bottom);

        // A row below a double height row shows nothing without the code.
        let mut t = page();
        write(&mut t, 0, 3, b"\x8dHi");
        write(&mut t, 0, 4, b"Hi");
        let d = drawn(&t);
        assert_eq!(d[&(0, 4)].0, b' ');
    }

    #[test]
    fn flashing_text() {
        let mut t = page();
        write(&mut t, 0, 0, b"\x88X\x89Y");

        // Phase starts off: flashing text hidden.
        assert_eq!(drawn(&t)[&(1, 0)].0, b' ');

        t.ops.clear();
        t.flash();
        let d = drawn(&t);
        assert_eq!(d[&(1, 0)].0, b'X');
        assert!(!d.contains_key(&(3, 0)));
    }

    #[test]
    fn scroll_and_cls_in_a_window() {
        let mut t = page();
        write(&mut t, 0, 0, b"top");
        write(&mut t, 0, 1, b"next");

        t.scroll(0, -1);
        assert_eq!(t.ops.last(), Some(&Op::ScrollUp));
        assert_eq!(t.screen_char(0, 0), b'n');
        assert_eq!(t.screen_char(0, 19), b' ');

        t.set_window(1, 2, 2, 0);
        t.ops.clear();
        t.cls();
        assert_eq!(t.screen_char(0, 0), b'n');
        assert_eq!(t.screen_char(16, 0), b' ');
        assert_eq!(t.ops.len(), COLS * ROWS);

        t.scroll(1, 0);
        assert_eq!(t.screen_char(32, 0), b' ');
        assert_eq!(t.screen_char(48, 0), b't');
    }

    #[test]
    fn off_page() {
        let mut t = page();
        t.draw_char(640, 0, b'x');
        t.draw_char(0, 25 * 19, b'x');
        assert!(t.ops.is_empty());
        assert_eq!(t.screen_char(-20, 0), 0);

        // As in C, -5 / 16 is 0.
        assert_eq!(t.screen_char(-5, 0), b' ');
    }
}
