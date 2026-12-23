//! The VDU command stream from MOS, as agon-vdp's `vdu.h` and `vdu_sys.h`.
//!
//! Every command consumes the same argument bytes as in agon-vdp, so
//! commands that are not implemented yet are skipped without losing sync.
//! Commands with variable-length arguments that are not implemented
//! cannot be skipped reliably and are logged.

use crate::bitmaps::BITMAP_BASE_ID;
use crate::buffers::ALL_BUFFERS;
use crate::font::AGON_FONT;
use crate::keyboard::{Input, KeyEvent, KeyItem, KeyboardState, LayoutDef, Leds, agon_keycode};
use crate::protocol::*;
use crate::text::{PAGED_DISABLED, PAGED_ENABLED, TextContext};
use crate::vdp_variables::*;
use crate::vdu_buffered::{
    CALLBACK_KEYBOARD, CALLBACK_MODE_CHANGE, CALLBACK_PALETTE, CALLBACK_READPIXEL, CALLBACK_VSYNC,
};
use crate::video::{Rgb222, VideoError, VideoMode};
use crate::{Duration, Hal, RustyVdp, debug_log, graphics_log};

impl<H: Hal> RustyVdp<H> {
    /// Read a little-endian 16-bit argument.
    pub(crate) fn read_word_t(&mut self) -> Option<u16> {
        let lo = self.read_byte_t()?;
        let hi = self.read_byte_t()?;
        Some(u16::from_le_bytes([lo, hi]))
    }

    /// Read a little-endian 24-bit argument.
    pub(crate) fn read_24_t(&mut self) -> Option<u32> {
        let lo = self.read_word_t()?;
        let hi = self.read_byte_t()?;
        Some(u32::from(lo) | u32::from(hi) << 16)
    }

    /// Process one VDU byte from MOS.
    pub(crate) fn vdu(&mut self, c: u8) {
        self.vdu_peek(c, true);
    }

    /// Process one VDU byte; without `use_peek` (agon-vdp's `vdu(c,
    /// false)`, for its own messages and control keys), later bytes are
    /// not looked at: text is not gathered, nor left then space taken as a
    /// backspace.
    pub(crate) fn vdu_peek(&mut self, c: u8, use_peek: bool) {
        // Console mode echoes every VDU byte (but not, as agon-vdp, the
        // arguments read, but for VDU 1's).
        if self.console_mode {
            self.hal.dbg_serial_write(&[c]);
        }

        if self.printer_on {
            match c {
                0x03 => self.printer_on = false,
                // Already echoed in console mode.
                0x08..=0x0D if !self.console_mode => self.hal.dbg_serial_write(&[c]),
                0x20.. if !self.commands_enabled && !self.console_mode => {
                    self.hal.dbg_serial_write(&[c])
                }
                _ => {}
            }
        }

        if !self.commands_enabled {
            // VDU 21 is in force: only VDU 1 and VDU 6 do anything.
            match c {
                0x01 => self.vdu_printer_char(),
                0x06 => self.commands_enabled = true,
                _ => {}
            }
            return;
        }

        match c {
            0x01 => self.vdu_printer_char(),
            0x02 => self.printer_on = true,
            0x03 => {}
            0x04 => {
                (
                    self.text.graphics_cursor,
                    self.text.graphics_viewport_active,
                ) = (false, false);

                // agon-vdp's setCharacterOverwrite.
                self.fabgl_canvas.glyph = crate::terminal::GlyphOptions {
                    fill_background: true,
                    ..Default::default()
                };

                self.send_mode_information();
            }
            0x05 => {
                (
                    self.text.graphics_cursor,
                    self.text.graphics_viewport_active,
                ) = (true, true);

                self.fabgl_canvas.glyph = crate::terminal::GlyphOptions::default();
                self.send_mode_information();
            }
            0x06 => {}
            0x07 => self.bell(),
            0x08 => {
                // For the graphics cursor, left then a space is taken as a
                // backspace, as MOS line editing sends.
                if self.text.graphics_cursor
                    && use_peek
                    && self.peek_byte_t(FAST_COMMS_TIMEOUT) == Some(0x20)
                {
                    self.with_active_cursor(Self::plot_backspace);
                } else {
                    self.with_active_cursor(Self::cursor_left);
                }
            }
            0x09 => self.with_active_cursor(Self::cursor_tab_right),
            0x0A => self.with_active_cursor(Self::cursor_newline),
            0x0B => self.with_active_cursor(Self::cursor_up),
            0x0C => self.cls(),
            0x0D => self.with_active_cursor(|v| v.text.cursor_cr()),
            0x0E => self.with_active_cursor(|v| v.text.set_paged_mode(PAGED_ENABLED)),
            0x0F => self.with_active_cursor(|v| v.text.set_paged_mode(PAGED_DISABLED)),
            0x10 => self.clg(),
            0x11 => {
                if let Some(colour) = self.read_byte_t() {
                    self.set_text_colour(colour);
                }
            }
            0x12 => {
                if let Some([mode, colour]) = self.take_args() {
                    self.set_graphics_colour(mode, colour);
                } else if let (Some(mode), Some(colour)) = (self.read_byte_t(), self.read_byte_t())
                {
                    self.set_graphics_colour(mode, colour);
                }
            }
            0x13 => self.vdu_palette(),
            0x14 => self.reset_colours(),
            0x15 => self.commands_enabled = false,
            0x16 => {
                if let Some(mode) = self.read_byte_t() {
                    self.vdu_mode(mode);
                }
            }
            0x17 => self.vdu_sys(),
            0x18 => {
                // Graphics viewport: left; bottom; right; top;
                if let Some(l) = self.read_word_t()
                    && let Some(b) = self.read_word_t()
                    && let Some(r) = self.read_word_t()
                    && let Some(t) = self.read_word_t()
                {
                    self.set_graphics_viewport(l as i16, b as i16, r as i16, t as i16);
                }

                self.send_mode_information();
            }
            0x19 => {
                if let Some([command, x0, x1, y0, y1]) = self.read_args()
                    && !self.ttxt_mode
                {
                    let (x, y) = ([x0, x1], [y0, y1]);
                    self.plot(i16::from_le_bytes(x), i16::from_le_bytes(y), command);
                }
            }
            0x1A => {
                if self.ttxt_mode
                    && let Some(page) = self.teletext.as_mut()
                {
                    page.set_window(0, 24, 39, 0);
                }

                self.reset_viewports();
                self.send_mode_information();
            }
            0x1B => {
                if let Some(b) = self.read_byte_t() {
                    self.vdu_print(b, use_peek);
                }
            }
            0x1C => {
                if let (Some(l), Some(b), Some(r), Some(t)) = (
                    self.read_byte_t(),
                    self.read_byte_t(),
                    self.read_byte_t(),
                    self.read_byte_t(),
                ) {
                    if self.ttxt_mode {
                        // The teletext window (for cls and scroll), cut at
                        // the edge of the page.
                        let (r, b) = (usize::from(r).min(39), usize::from(b).min(24));
                        let (l, t) = (usize::from(l), usize::from(t));
                        if r >= l
                            && b >= t
                            && let Some(page) = self.teletext.as_mut()
                        {
                            page.set_window(l, b, r, t);
                        }
                    }

                    let screen = self.screen_rect();
                    if self.text.set_viewport_chars(screen, l, b, r, t) {
                        graphics_log!(self, "vdu_textViewport: OK {},{},{},{}\n\r", l, t, r, b);
                    } else {
                        graphics_log!(
                            self,
                            "vdu_textViewport: Invalid Viewport {},{},{},{}\n\r",
                            l,
                            t,
                            r,
                            b
                        );
                    }
                }
                self.send_mode_information();
            }
            0x1D => {
                if let Some(x) = self.read_word_t()
                    && let Some(y) = self.read_word_t()
                {
                    self.graphics.set_origin(x as i16, y as i16);
                    graphics_log!(self, "vdu_origin: {},{}\n\r", x as i16, y as i16);
                }
            }
            0x1E => self.with_active_cursor(|v| v.text.cursor_home()),
            0x1F => {
                if let Some([x, y]) = self.read_args() {
                    self.with_active_cursor(|v| v.cursor_tab_xy(x, y));
                }
            }
            0x7F => self.with_active_cursor(Self::plot_backspace),
            0x20.. => self.vdu_print(c, use_peek),
            0x00 => {}
        }
    }

    /// VDU 1: the next character to the "printer" (and console) only.
    fn vdu_printer_char(&mut self) {
        if let Some(b) = self.read_byte_t()
            && (self.printer_on || self.console_mode)
        {
            self.hal.dbg_serial_write(&[b]);
        }
    }

    /// Print a character (also to the printer, if on; console mode has
    /// echoed it already).
    ///
    /// As agon-vdp, printable characters (and `VDU 27`'s) that have
    /// already arrived are taken with it as one command, up to 15 of them
    /// and no further than the end of the line: they are echoed together
    /// (`echo.rs`).
    fn vdu_print(&mut self, c: u8, use_peek: bool) {
        if self.printer_on && !self.console_mode {
            self.hal.dbg_serial_write(&[c]);
        }

        let mut limit = self.with_active_cursor(|v| {
            let columns = i32::from(v.text.viewport_chars().0);
            let remaining = columns - 1 - i32::from(v.text.cursor_chars().0);
            if remaining >= 0 { remaining } else { columns }
        });

        limit = if use_peek { limit.min(15) } else { 0 };
        self.with_active_cursor(|v| v.plot_char(c));

        // The first has set all that plotting one does besides drawing it,
        // so others beside it need only be drawn.
        let mut run = if limit > 0 { self.start_run() } else { None };

        while limit > 0 {
            let next = match self.peek_byte_t(Duration::ZERO) {
                Some(27) => {
                    self.read_byte_t();
                    if self.console_mode {
                        self.hal.dbg_serial_write(&[27]);
                    }
                    match self.read_byte_t() {
                        Some(b) => b,
                        None => break,
                    }
                }
                Some(b @ (0x20..=0x7E | 0x80..)) => {
                    self.read_byte_t();
                    b
                }
                _ => break,
            };

            limit -= 1;
            if self.printer_on || self.console_mode {
                self.hal.dbg_serial_write(&[next]);
            }

            if run.as_mut().is_some_and(|run| self.plot_in_run(next, run)) {
                continue;
            }

            if let Some(run) = run {
                self.end_run(run);
            }

            self.with_active_cursor(|v| v.plot_char(next));
            run = self.start_run();
        }

        if let Some(run) = run {
            self.end_run(run);
        }
    }

    /// VDU 19, l, p, r, g, b: set logical colour `l` to physical colour
    /// `p` (0-63), or to `r, g, b` if `p` is 255 (agon-vdp's
    /// `setLogicalPalette`). In 2-, 4- and 16-colour modes this recolours
    /// the screen.
    fn vdu_palette(&mut self) {
        let mut args = [0u8; 5];
        for a in &mut args {
            match self.read_byte_t() {
                Some(b) => *a = b,
                None => return,
            }
        }

        let [l, p, r, g, b] = args;
        let colour = match p {
            0..64 => Rgb222::new(p),
            255 => Rgb222::from_levels(r >> 6, g >> 6, b >> 6),
            _ => {
                graphics_log!(self, "vdu_palette: p={} not supported\n\r", p);
                return;
            }
        };

        graphics_log!(self, "vdu_palette: {},{},{},{},{}\n\r", l, p, r, g, b);

        let l = self.palette.set(l, colour);
        if self.palette.is_paletted() {
            self.update_hardware_palette();
        }

        self.update_colours(l, colour);
        self.set_last_colour(colour, l, 32768, 32768);

        self.call_callbacks(CALLBACK_PALETTE);
    }

    /// VDU 20: reset the palette and the graphics colours; text colours
    /// follow the palette (agon-vdp's `vdu_restorePalette`).
    fn reset_colours(&mut self) {
        // agon-vdp's restorePalette does nothing in mode 7.
        if !self.ttxt_mode {
            self.palette.restore();
            if self.palette.is_paletted() {
                self.update_hardware_palette();
            }
        }

        let colours = self.palette.colours();
        let t = &mut self.text;
        (t.fg_index, t.bg_index) = (15 % colours, 0);
        (t.gfg_index, t.gbg_index) = (15 % colours, 0);
        (t.gfg, t.gbg) = (Rgb222::WHITE, Rgb222::BLACK);

        for i in (0..colours).rev() {
            let c = self.palette.entry(i);
            self.update_colours(i, c);
        }

        // The last colour: none.
        for (id, v) in [
            (VDPVAR_LAST_COLOUR_RED, 0),
            (VDPVAR_LAST_COLOUR_GREEN, 0),
            (VDPVAR_LAST_COLOUR_BLUE, 0),
            (VDPVAR_LAST_COLOUR_LOGICAL, 255),
            (VDPVAR_LAST_COLOUR_PHYSICAL, 255),
            (VDPVAR_LAST_COLOUR_X, 32768),
            (VDPVAR_LAST_COLOUR_Y, 32768),
        ] {
            self.set_vdp_variable(id, v);
        }

        self.call_callbacks(CALLBACK_PALETTE);
    }

    /// The character drawn at `(x, y)` in screen pixels, matched against
    /// the active font: pixels not in the text background colour are ink.
    /// Characters 32-255 are tried before 0-31; 0 if none matches. As
    /// agon-vdp's `getScreenChar`, the last column and row of characters
    /// are never read (and give 0).
    fn screen_char_at(&mut self, x: i32, y: i32) -> u8 {
        let (fw, fh) = self.text.font_size();
        let s = self.screen_rect();
        if x >= s.width() - fw || y >= s.height() - fh {
            return 0;
        }

        if let Some(t) = self.teletext() {
            // The byte written there, control codes included.
            return t.screen_char(x, y);
        }

        let bg = self.text.bg;
        let row_bytes = (fw as usize).div_ceil(8);
        let mut cell = vec![0u8; row_bytes * fh as usize];

        for dy in 0..fh {
            for dx in 0..fw {
                // Off screen (negative coordinates) reads as pixel value 0.
                let p = self.read_pixel(x + dx, y + dy).unwrap_or(0);
                if self.palette.pixel_colour(p) != bg {
                    let i = dy as usize * row_bytes + dx as usize / 8;
                    cell[i] |= 0x80 >> (dx % 8);
                }
            }
        }

        (32..=255 + 31)
            .map(|i| (i & 0xff) as u8)
            .find(|&c| match self.text.font() {
                Some(f) => f.screen_glyph(c) == cell,
                None => AGON_FONT[usize::from(c)][..] == cell[..],
            })
            .unwrap_or(0)
    }

    /// Send MOS a character read from the screen.
    fn send_screen_char(&mut self, c: u8) {
        self.set_vdp_variable(VDPVAR_LAST_CHARACTER_READ, c.into());
        self.send_packet(PACKET_SCRCHAR, &[c]);
    }

    /// VDU 23, 0, &84, x; y;: send MOS the colour of the pixel at graphics
    /// position `(x, y)`, as RGB888 and the first logical colour showing it.
    /// Off screen is black.
    fn send_screen_pixel(&mut self, x: u16, y: u16) {
        let (sx, sy) = self.graphics.to_screen(x as i16, y as i16);
        let colour = match self.read_pixel(sx.into(), sy.into()) {
            Some(p) => self.palette.pixel_colour(p),
            None => Rgb222::BLACK,
        };

        let index = self.palette.index_of(colour);
        self.set_last_colour(colour, index, x, y);
        self.call_callbacks(CALLBACK_READPIXEL);
        self.send_last_colour();
    }

    /// Set the last-colour-read VDP variables.
    fn set_last_colour(&mut self, colour: Rgb222, index: u8, x: u16, y: u16) {
        let [r, g, b] = colour.to_rgb888();
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_RED, r.into());
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_GREEN, g.into());
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_BLUE, b.into());
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_LOGICAL, index.into());
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_PHYSICAL, colour.bits().into());
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_X, x);
        self.set_vdp_variable(VDPVAR_LAST_COLOUR_Y, y);
    }

    /// Send MOS the last colour read (agon-vdp's `sendScrPixelPacket`),
    /// from the VDP variables, which callbacks may have changed.
    fn send_last_colour(&mut self) {
        let v = |vdp: &Self, id| vdp.vdp_variable(id).unwrap_or(0) as u8;
        let packet = [
            v(self, VDPVAR_LAST_COLOUR_RED),
            v(self, VDPVAR_LAST_COLOUR_GREEN),
            v(self, VDPVAR_LAST_COLOUR_BLUE),
            v(self, VDPVAR_LAST_COLOUR_LOGICAL),
        ];

        self.send_packet(PACKET_SCRPIXEL, &packet);
    }

    /// VDU 23, 0, &94: send MOS logical colour `colour` (0-63), or the
    /// current text (128 fg, 129 bg) or graphics (130, 131) colour, as RGB888
    /// and logical index. Other values get no reply, as in agon-vdp.
    fn send_colour(&mut self, colour: u8) {
        let (rgb, index) = match colour {
            0..64 => (self.logical_colour(colour), colour),
            128..=131 => {
                let t = &self.text;
                let rgb = [t.fg, t.bg, t.gfg, t.gbg][usize::from(colour - 128)];
                // The first logical colour showing it (getPaletteIndex).
                (rgb, self.palette.index_of(rgb))
            }
            _ => return,
        };

        self.set_last_colour(rgb, index, 32768, 32768);
        self.send_last_colour();
    }

    /// VDU 22: change mode, as agon-vdp's `vdu_mode`. If the mode does not
    /// exist or cannot be set, the current mode is set again (resetting
    /// it), and failing that mode 1.
    pub(crate) fn vdu_mode(&mut self, mode: u8) {
        debug_log!(self, "vdu_mode: {}\n\r", mode);
        self.cls();
        self.buffers.remove_callback(ALL_BUFFERS, CALLBACK_VSYNC);

        let result = match VideoMode::by_number(mode, self.legacy_modes) {
            Some(m) => self.set_mode(m),
            None => Err(VideoError::Unsupported),
        };

        if let Err(e) = result {
            debug_log!(
                self,
                "vdu_mode: Error {:?} changing to mode {}\n\r",
                e,
                mode
            );

            let current = self.mode;
            if let Err(e) = self.set_mode(current) {
                debug_log!(
                    self,
                    "vdu_mode: Error {:?} changing back to mode {}\n\r",
                    e,
                    current.info.mode
                );
                if let Some(m) = VideoMode::by_number(1, false) {
                    let _ = self.set_mode(m);
                }
            }
        }

        self.mouse_mode_changed();
        self.call_callbacks(CALLBACK_MODE_CHANGE);
        self.send_mode_information();
    }

    /// Reset the context for the current mode (agon-vdp's
    /// `Context::reset`): cursor behaviour, the paged mode settings and
    /// character-to-bitmap mappings are kept.
    pub(crate) fn reset_context(&mut self) {
        let i = self.mode.info;
        let old = &self.text;
        let (behaviour, page_context, pause_frames) = (
            old.behaviour,
            old.paged_mode_context,
            old.cursor_ctrl_pause_frames,
        );

        self.text = TextContext::new(i.width, i.height, i.colours);
        self.text.system_font = self.system_font();
        self.text.behaviour = behaviour;
        self.text.paged_mode_context = page_context;
        self.text.cursor_ctrl_pause_frames = pause_frames;

        self.graphics.reset(i.width, i.height);
        self.cursor_flash.drawn = None;
    }

    /// `VDU 23, mode, ...`
    pub(crate) fn vdu_sys(&mut self) {
        let Some(mode) = self.read_byte_t() else {
            return;
        };

        match mode {
            VDU_SYS_VIDEO => self.vdu_sys_video(),
            0x01 => {
                if let Some(b) = self.read_byte_t() {
                    let t = &mut self.text;
                    t.cursor_enabled = b != 0;
                    match b {
                        2 => t.cursor_flashing = false,
                        3 => t.cursor_flashing = true,
                        _ => {}
                    }
                }
            }
            0x06 => {
                let mut pattern = [0; 8];
                for b in &mut pattern {
                    let Some(v) = self.read_byte_t() else { return };
                    *b = v;
                }

                self.graphics.line.set_pattern(pattern);
            }
            0x07 => {
                if let (Some(extent), Some(direction), Some(movement)) =
                    (self.read_byte_t(), self.read_byte_t(), self.read_byte_t())
                {
                    self.vdu_sys_scroll(extent, direction, movement);
                }
            }
            0x10 => {
                if let (Some(setting), Some(mask)) = (self.read_byte_t(), self.read_byte_t()) {
                    let b = &mut self.text.behaviour;
                    b.0 = (b.0 & mask) ^ setting;
                    self.send_mode_information();
                }
            }
            0x17 => {
                if let Some(b) = self.read_byte_t() {
                    self.graphics.line.thickness = b;
                }
            }
            0x1B => {
                // Bitmap and sprite commands are not echoed.
                self.clear_echo();
                self.vdu_sys_sprites();
                self.sync_hw_sprites();
            }
            0x1C => {
                // Nor are hexload and ymodem.
                self.clear_echo();
                self.vdu_sys_hexload();
            }
            0x02..0x20 => {}
            c => {
                // Redefine character c.
                let mut glyph = [0; 8];
                for row in &mut glyph {
                    let Some(b) = self.read_byte_t() else { return };
                    *row = b;
                }

                self.font[usize::from(c)] = glyph;
            }
        }
    }

    /// `VDU 23, 27, command, ...`: bitmaps and sprites. None exist yet, so
    /// only the resets are acted on; other commands are logged, and their
    /// arguments are not consumed.
    fn vdu_sys_sprites(&mut self) {
        let Some(cmd) = self.read_byte_t() else {
            return;
        };

        match cmd {
            // Select bitmap n (buffer &FA00 + n).
            0 => {
                if let Some(n) = self.read_byte_t() {
                    self.graphics.current_bitmap = BITMAP_BASE_ID + u16::from(n);
                }
            }
            // Bitmap from RGBA8888 data, or w; 0; captures bitmap w from
            // the screen.
            1 => {
                let (Some(w), Some(h)) = (self.read_word_t(), self.read_word_t()) else {
                    return;
                };

                if h == 0 {
                    if w <= 255 {
                        self.create_bitmap_from_screen(w + BITMAP_BASE_ID);
                    } else {
                        graphics_log!(self, "vdu_sys_sprites: zero size bitmap\n\r");
                    }
                    return;
                }

                let id = self.graphics.current_bitmap;
                self.receive_bitmap(id, w, h);
            }
            // Bitmap of one colour.
            2 => {
                let (Some(w), Some(h)) = (self.read_word_t(), self.read_word_t()) else {
                    return;
                };

                let mut colour = [0u8; 4];
                for c in &mut colour {
                    let Some(b) = self.read_byte_t() else { return };
                    *c = b;
                }

                let id = self.graphics.current_bitmap;
                self.create_solid_bitmap(id, w, h, colour);
            }
            // Draw the current bitmap at x, y in screen pixels.
            3 => {
                if let (Some(x), Some(y)) = (self.read_word_t(), self.read_word_t()) {
                    self.draw_current_bitmap_at(x, y);
                }
            }
            // Select bitmap by buffer ID.
            0x20 => {
                if let Some(id) = self.read_word_t() {
                    self.graphics.current_bitmap = id;
                }
            }
            // Bitmap from a buffer, in a format; or id; 0; from the screen.
            0x21 => {
                let (Some(w), Some(h)) = (self.read_word_t(), self.read_word_t()) else {
                    return;
                };

                if h == 0 {
                    self.create_bitmap_from_screen(w);
                } else if let Some(format) = self.read_byte_t() {
                    let id = self.graphics.current_bitmap;
                    self.create_bitmap_from_buffer(id, format, w, h);
                }
            }
            // Reset bitmaps, sprites and mouse cursors, and clear the
            // screen.
            4..=15 | 17..=21 | 0x26 | 0x35 => self.sprite_command(cmd),
            0x40 => {
                if let (Some(x), Some(y)) = (self.read_byte_t(), self.read_byte_t()) {
                    self.make_mouse_cursor(x, y);
                }
            }
            16 => {
                self.reset_mouse_cursors();
                self.reset_sprites();
                self.reset_bitmaps();
                self.cls();
                graphics_log!(self, "vdu_sys_sprites: reset\n\r");
            }
            _ => debug_log!(self, "vdu_sys_sprites: command {} not implemented\n\r", cmd),
        }
    }

    /// VDU 23, 7: scroll the text viewport (0), screen (1), graphics
    /// viewport (2) or active viewport (3), in direction 0-7, by
    /// `movement` pixels or (0) a character.
    fn vdu_sys_scroll(&mut self, extent: u8, direction: u8, movement: u8) {
        let t = &self.text;
        let region = match extent {
            0 => t.viewport,
            1 => self.screen_rect(),
            2 => t.graphics_viewport,
            3 if t.graphics_viewport_active => t.graphics_viewport,
            3 => t.viewport,
            _ => return,
        };

        self.scroll_region_dir(region, direction, movement.into());
    }

    /// `VDU 23, 0, command, ...`: VDP control.
    fn vdu_sys_video(&mut self) {
        let cmd = self.read_byte_t();

        // VDP control commands are not echoed.
        self.clear_echo();
        let Some(cmd) = cmd else {
            return;
        };

        match cmd {
            VDP_CURSOR_VSTART => {
                if let Some(b) = self.read_byte_t() {
                    self.text.cursor_v_start = b & 0x1f;
                    self.text.set_cursor_appearance((b & 0x60) >> 5);
                }
            }
            VDP_CURSOR_VEND => {
                if let Some(b) = self.read_byte_t() {
                    self.text.cursor_v_end = b;
                }
            }
            VDP_GP => self.send_general_poll(),
            VDP_KEYCODE => {
                if let Some(region) = self.read_byte_t() {
                    self.set_keyboard_layout(region);
                }
            }
            VDP_CURSOR => {
                let (x, y) = self.with_active_cursor(|v| v.text.cursor_chars());
                self.send_packet(PACKET_CURSOR, &[x, y]);
            }
            VDP_SCRCHAR | VDP_SCRPIXEL | VDP_SCRCHAR_GRAPHICS => {
                let Some(x) = self.read_word_t() else { return };
                let Some(y) = self.read_word_t() else { return };

                match cmd {
                    VDP_SCRCHAR => {
                        // agon-vdp takes the text position as bytes.
                        let (fw, fh) = self.text.font_size();
                        let (x, y) = (i32::from(x as u8) * fw, i32::from(y as u8) * fh);
                        let c = self.screen_char_at(x, y);
                        self.send_screen_char(c);
                    }
                    VDP_SCRCHAR_GRAPHICS => {
                        let (x, y) = self.graphics.to_screen(x as i16, y as i16);
                        let c = self.screen_char_at(x.into(), y.into());
                        self.send_screen_char(c);
                    }
                    _ => self.send_screen_pixel(x, y),
                }
            }
            VDP_AUDIO => self.vdu_sys_audio(),
            VDP_MOUSE => self.vdu_sys_mouse(),
            VDP_BUFFERED => self.vdu_sys_buffered(),
            VDP_MODE => self.send_mode_information(),
            VDP_RTC => self.vdu_sys_rtc(),
            VDP_KEYSTATE => {
                if let Some(delay) = self.read_word_t()
                    && let Some(rate) = self.read_word_t()
                    && let Some(leds) = self.read_byte_t()
                {
                    self.set_keyboard_repeat_and_leds(delay, rate, leds);
                    let (delay, rate) = self.kb_repeat;

                    debug_log!(
                        self,
                        "vdu_sys_video: keystate: delay={}, rate={}, led={}\n\r",
                        delay,
                        rate,
                        leds
                    );

                    self.send_keyboard_state();
                }
            }
            VDP_CURSOR_HSTART => {
                if let Some(b) = self.read_byte_t() {
                    self.text.cursor_h_start = b;
                }
            }
            VDP_CURSOR_HEND => {
                if let Some(b) = self.read_byte_t() {
                    self.text.cursor_h_end = b;
                }
            }
            VDP_CURSOR_MOVE => {
                if let (Some(x), Some(y)) = (self.read_byte_t(), self.read_byte_t()) {
                    self.with_active_cursor(|v| v.cursor_relative_move(x as i8, y as i8));
                }
            }
            VDP_UDG => {
                if let Some(c) = self.read_byte_t() {
                    let mut glyph = [0; 8];
                    for row in &mut glyph {
                        let Some(b) = self.read_byte_t() else { return };
                        *row = b;
                    }

                    self.font[usize::from(c)] = glyph;
                }
            }
            VDP_UDG_RESET => *self.font = AGON_FONT,
            VDP_MAP_CHAR_TO_BITMAP => {
                if let (Some(c), Some(id)) = (self.read_byte_t(), self.read_word_t()) {
                    self.map_char_to_bitmap(c, id);
                }
            }
            VDP_AFFINE_TRANSFORM => {
                // Read only with test flag 1 set (TESTFLAG_AFFINE_TRANSFORM).
                if self.is_vdp_variable_set(1)
                    && let (Some(flags), Some(id)) = (self.read_byte_t(), self.read_word_t())
                    && flags & 1 != 0
                {
                    self.graphics.bitmap_transform = id;
                }
            }
            VDP_READ_COLOUR => {
                if let Some(colour) = self.read_byte_t() {
                    self.send_colour(colour);
                }
            }
            VDP_CONTROLKEYS => {
                if let Some(b) = self.read_byte_t() {
                    self.control_keys = b != 0;
                }
            }
            VDP_CHECKKEY => {
                if let Some(key) = self.read_byte_t() {
                    let down = self.keyboard.is_down(key.into());
                    let item = self.keyboard.inject(key.into(), down);

                    self.key_item(item);
                }
            }
            VDP_LEGACYMODES => {
                if let Some(b) = self.read_byte_t() {
                    self.legacy_modes = b != 0;
                }
            }
            // As agon-vdp: nothing more is read unless it is enabled.
            VDP_LAYERS => {
                if self.is_vdp_variable_set(crate::layers::TESTFLAG_TILE_ENGINE) {
                    self.vdu_sys_layers();
                }
            }
            VDP_SWITCHBUFFER => self.hal.video_swap_buffers(),
            VDP_UPDATER => self.vdu_sys_updater(),
            VDP_LOGICALCOORDS => {
                if let Some(b) = self.read_byte_t() {
                    self.graphics.set_logical_coords(b != 0);
                }
            }
            VDP_PATTERN_LENGTH => {
                if let Some(b) = self.read_byte_t() {
                    self.graphics.line.set_pattern_length(b);
                }
            }
            VDP_DEBUG => self.vdu_sys_debug(),
            VDP_CONSOLEMODE => {
                // As agon-vdp, a timeout (-1) turns it on.
                let b = self.read_byte_t();
                self.set_console_mode(b != Some(0));
            }
            VDP_BUFFER_PRINT => {
                if let Some(id) = self.read_word_t() {
                    self.print_buffer(id);
                }
            }
            VDP_VDPVAR_SET => {
                if let Some(id) = self.read_word_t()
                    && let Some(value) = self.read_word_t()
                {
                    self.set_vdp_variable(id, value);
                }
            }
            VDP_VDPVAR_CLEAR => {
                if let Some(id) = self.read_word_t() {
                    self.clear_vdp_variable(id);
                }
            }
            VDP_TEXT_VIEWPORT if self.ttxt_mode => {
                debug_log!(self, "vdp_textViewport: Not supported in teletext mode\n\r");
            }
            VDP_TEXT_VIEWPORT => self.text_viewport_from_points(),
            VDP_GRAPHICS_VIEWPORT => self.graphics_viewport_from_points(),
            VDP_GRAPHICS_ORIGIN => self.origin_from_point(),
            VDP_SHIFT_ORIGIN => self.shift_origin(),
            VDP_TEMP_PAGED_MODE => self.text.set_temp_paged_mode(),
            VDP_FONT => self.vdu_sys_font(),
            VDP_CONTEXT => self.vdu_sys_context(),
            // As agon-vdp: nothing more is read unless it is enabled.
            VDP_COPPER => {
                if self.is_vdp_variable_set(crate::copper::VDPVAR_COPPER) {
                    self.vdu_sys_copper();
                }
            }
            VDP_TERMINALMODE => self.start_terminal(),
            VDP_FLUSH_DRAWING_QUEUE => {}
            _ => debug_log!(self, "vdu_sys_video: &{:02X} not implemented\n\r", cmd),
        }
    }
}

/// Keyboard handling (agon-vdp's `agon_ps2.h` and `handleKeyboardAndMouse`).
impl<H: Hal> RustyVdp<H> {
    /// A key event or mouse report.
    pub(crate) fn handle_user_input(&mut self, input: Input) {
        match input {
            Input::Key(ev) => self.handle_key(ev),
            Input::Mouse(report) => self.handle_mouse_report(report),
            // Not from a HAL keeping to its contract; process it anyway.
            Input::Serial(b) => self.injected.push_back(b),
        }
    }

    /// Decode a key event and pass it on to MOS.
    pub(crate) fn handle_key(&mut self, ev: KeyEvent) {
        let leds = self.keyboard.leds();
        for item in self.keyboard.decode(ev) {
            if !self.terminal_key(&item) {
                self.key_item(item);
            }
        }

        if self.keyboard.leds() != leds {
            self.update_keyboard_state();
        }
    }

    /// Act on a decoded key (agon-vdp's `handleKeyboardAndMouse`): into
    /// the key event VDP variables, then the keyboard callbacks, which may
    /// change them; control keys; then a keycode packet to MOS made from
    /// them: `[keycode, modifiers, vk, down]`.
    pub(crate) fn key_item(&mut self, item: KeyItem) {
        if item.down {
            self.last_keycode = agon_keycode(&item);
        }

        self.set_key_event_variables(self.last_keycode, &item);
        self.call_callbacks(CALLBACK_KEYBOARD);

        let var = |v: &Self, id| v.vdp_variable(id).unwrap_or(0);
        let down = var(self, VDPVAR_KEYEVENT_DOWN) != 0;
        let ascii = (var(self, VDPVAR_KEYEVENT_KEYCODE) >> 8) as u8;

        if self.control_keys && down {
            match ascii {
                // Printer on/off, VDU enable, bell, CLS, paged mode on/off.
                2 | 3 | 6 | 7 | 12 | 14 | 15 => {
                    self.hide_cursor();
                    self.vdu_peek(ascii, false);
                }
                // Ctrl-P toggles the "printer", as R.T. Russell's BASIC.
                16 => self.printer_on = !self.printer_on,
                _ => {}
            }
        }

        // Escape ends a paged mode pause.
        if down
            && ascii == 27
            && self.processor_state == crate::paged::ProcessorState::PagedModePaused
        {
            self.resume_output();
        }

        self.process_event_queue();
    }

    /// `VDU 23, 0, &81, region`: select the keyboard layout.
    pub(crate) fn set_keyboard_layout(&mut self, region: u8) {
        self.keyboard.layout = LayoutDef::from_region(region);

        // Regions it does not know are UK, region 0.
        self.kb_region = if core::ptr::eq(self.keyboard.layout, LayoutDef::from_region(0)) {
            0
        } else {
            region
        };
    }

    /// `VDU 23, 0, &88`: as agon-vdp's `setKeyboardState`. Out-of-range
    /// delay or rate are ignored; LEDs 255 leaves them alone.
    pub(crate) fn set_keyboard_repeat_and_leds(&mut self, delay: u16, rate: u16, leds: u8) {
        if (250..=1000).contains(&delay) {
            self.kb_repeat.0 = delay / 250 * 250;
        }

        if (33..=500).contains(&rate) {
            self.kb_repeat.1 = rate;
        }

        if leds != 255 {
            self.keyboard.set_leds(Leds::from_agon_bits(leds));
        }

        self.update_keyboard_state();
    }

    /// Send MOS the keyboard repeat delay and rate and the LED state.
    fn send_keyboard_state(&mut self) {
        let [dl, dh] = self.kb_repeat.0.to_le_bytes();
        let [rl, rh] = self.kb_repeat.1.to_le_bytes();
        let leds = self.keyboard.leds().agon_bits();
        self.send_packet(PACKET_KEYSTATE, &[dl, dh, rl, rh, leds]);
    }

    /// Tell the keyboard its repeat rate and LEDs.
    pub(crate) fn update_keyboard_state(&mut self) {
        let state = KeyboardState {
            delay_ms: self.kb_repeat.0,
            rate_ms: self.kb_repeat.1,
            leds: self.keyboard.leds(),
        };

        self.hal.keyboard_set_state(&state);
    }
}
