//! Fonts (`VDU 23, 0, &95`), as agon-vdp's `vdu_fonts.h` and
//! `agon_fonts.h`: fonts are made from buffers holding fixed width glyphs,
//! and selected, for the text or graphics cursor, by buffer ID (65535 for
//! the system font).

use crate::buffers::{ALL_BUFFERS, BlockData};
use crate::font::{
    FONT_ASCENT, FONT_FLAG_VARWIDTH, FONT_HEIGHT, FONT_POINT_SIZE, FONT_WIDTH, Font,
    system_font_bytes,
};
use crate::{Hal, RustyVdp, debug_log};

/// `VDU 23, 0, &95` commands.
const FONT_SELECT: u8 = 0;
const FONT_FROM_BUFFER: u8 = 1;
const FONT_SET_INFO: u8 = 2;
const FONT_SET_NAME: u8 = 3;
const FONT_CLEAR: u8 = 4;
const FONT_COPY_SYSTEM: u8 = 5;
const FONT_SELECT_BY_NAME: u8 = 0x10;
const FONT_DEBUG_INFO: u8 = 0x20;

/// Fields for `FONT_SET_INFO`.
const FONT_INFO_WIDTH: u8 = 0;
const FONT_INFO_HEIGHT: u8 = 1;
const FONT_INFO_ASCENT: u8 = 2;
const FONT_INFO_FLAGS: u8 = 3;
const FONT_INFO_CHARPTRS_BUFFER: u8 = 4;
const FONT_INFO_POINTSIZE: u8 = 5;
const FONT_INFO_INLEADING: u8 = 6;
const FONT_INFO_EXLEADING: u8 = 7;
const FONT_INFO_WEIGHT: u8 = 8;
const FONT_INFO_CHARSET: u8 = 9;
const FONT_INFO_CODEPAGE: u8 = 10;

/// `FONT_SELECT` flag: move the cursor so text keeps its baseline.
const FONT_SELECTFLAG_ADJUSTBASE: u8 = 0x01;

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &95, command, ...`.
    pub(crate) fn vdu_sys_font(&mut self) {
        let Some(command) = self.read_byte_t() else {
            return;
        };

        match command {
            FONT_SELECT => {
                if let Some(id) = self.read_word_t()
                    && let Some(flags) = self.read_byte_t()
                {
                    self.change_font(id, flags);
                    self.send_mode_information();
                }
            }
            FONT_FROM_BUFFER => {
                if let Some(id) = self.read_word_t()
                    && let Some(width) = self.read_byte_t()
                    && let Some(height) = self.read_byte_t()
                    && let Some(ascent) = self.read_byte_t()
                    && let Some(flags) = self.read_byte_t()
                {
                    self.create_font_from_buffer(id, width, height, ascent, flags);
                }
            }
            FONT_SET_INFO => {
                if let Some(id) = self.read_word_t()
                    && let Some(field) = self.read_byte_t()
                    && let Some(value) = self.read_word_t()
                {
                    self.set_font_info(id, field, value);
                    self.send_mode_information();
                }
            }
            FONT_SET_NAME => {
                // As agon-vdp: only the buffer ID is read; the name that
                // follows is left to be printed.
                if self.read_word_t().is_some() {
                    debug_log!(self, "fontSetName: not yet implemented\n\r");
                }
            }
            FONT_CLEAR => {
                if let Some(id) = self.read_word_t() {
                    if id == ALL_BUFFERS {
                        self.fonts.clear();
                    } else {
                        self.fonts.remove(&id);
                    }

                    self.send_mode_information();
                }
            }
            FONT_COPY_SYSTEM => {
                if let Some(id) = self.read_word_t() {
                    self.copy_system_font(id);
                }
            }
            FONT_SELECT_BY_NAME => {
                // As agon-vdp: nothing more is read.
                debug_log!(self, "fontSelectByName: not yet implemented\n\r");
            }
            FONT_DEBUG_INFO => {
                if let Some(id) = self.read_word_t() {
                    self.font_debug_info(id);
                }
            }
            _ => {}
        }
    }

    /// Select font `id` (65535: the system font) for the active cursor
    /// (agon-vdp's `Context::changeFont`). With
    /// [`FONT_SELECTFLAG_ADJUSTBASE`], the cursor moves so text keeps its
    /// baseline (and, right to left, its right edge).
    fn change_font(&mut self, id: u16, flags: u8) {
        if self.ttxt_mode {
            debug_log!(
                self,
                "changeFont: teletext mode does not support font changes\n\r"
            );
            return;
        }

        let new = if id == ALL_BUFFERS {
            None
        } else {
            match self.fonts.get(&id) {
                Some(f) => Some(f.clone()),
                None => {
                    debug_log!(self, "changeFont: font {} not found\n\r", id);
                    return;
                }
            }
        };

        let metrics = |f: Option<&Font>| match f {
            Some(f) => (i32::from(f.width), i32::from(f.height), i32::from(f.ascent)),
            None => (
                i32::from(FONT_WIDTH),
                i32::from(FONT_HEIGHT),
                i32::from(FONT_ASCENT),
            ),
        };

        if new
            .as_ref()
            .is_some_and(|f| f.flags & FONT_FLAG_VARWIDTH != 0)
        {
            debug_log!(
                self,
                "changeFont: variable width fonts not supported - yet\n\r"
            );
            return;
        }

        let (nw, nh, na) = metrics(new.as_ref());
        self.with_active_cursor(|v| {
            if flags & FONT_SELECTFLAG_ADJUSTBASE != 0 {
                let (ow, oh, oa) = metrics(v.text.font());
                let b = v.text.behaviour;
                let (mut x, mut y) = (0, 0);

                if b.flip_xy() {
                    if b.invert_horizontal() {
                        y = oh - nh;
                    }
                    if b.invert_vertical() {
                        x = ow - nw;
                    }
                } else {
                    y = oa - na;
                    if b.invert_horizontal() {
                        x = ow - nw;
                    }
                }

                // agon-vdp keeps the adjustment in signed bytes.
                v.cursor_relative_move(x as i8, y as i8);
            }

            v.text.set_font(new);
        });
    }

    /// Make font `id` from buffer `id`, which must be a single block of
    /// 256 glyphs of `width` x `height` (agon-vdp's `createFontFromBuffer`).
    fn create_font_from_buffer(
        &mut self,
        id: u16,
        width: u8,
        height: u8,
        ascent: u8,
        flags: u8,
    ) -> Option<&mut Font> {
        let Some(blocks) = self.buffers.get(id).filter(|_| id != ALL_BUFFERS) else {
            debug_log!(self, "createFontFromBuffer: buffer {} not found\n\r", id);
            return None;
        };

        let [block] = blocks else {
            debug_log!(
                self,
                "createFontFromBuffer: buffer {} is not a singular buffer and cannot be used for a font source\n\r",
                id
            );
            return None;
        };
        let block = block.clone();

        if flags & FONT_FLAG_VARWIDTH != 0 {
            debug_log!(
                self,
                "createFontFromBuffer: variable width fonts not yet supported\n\r"
            );
            return None;
        }

        let size = usize::from(width).div_ceil(8) * usize::from(height) * 256;
        if block.len() != size {
            debug_log!(
                self,
                "createFontFromBuffer: buffer {} is not the correct size for a fixed width font\n\r",
                id
            );
            return None;
        }

        self.font_serial += 1;
        let font = Font::new(self.font_serial, block, width, height, ascent, flags);
        self.fonts.insert(id, font);
        self.fonts.get_mut(&id)
    }

    /// Change a field of font `id` (agon-vdp's `setFontInfo`). Contexts
    /// using the font see the change.
    fn set_font_info(&mut self, id: u16, field: u8, value: u16) {
        if !self.fonts.contains_key(&id) {
            debug_log!(self, "setFontInfo: font {} not found\n\r", id);
            return;
        }

        let chptr = if field == FONT_INFO_CHARPTRS_BUFFER {
            match self.buffers.get(value) {
                Some([block]) => Some(block.clone()),
                Some(_) => {
                    debug_log!(
                        self,
                        "setFontInfo: buffer {} is not a singular buffer and cannot be used for a font character pointer source\n\r",
                        value
                    );
                    return;
                }
                None => {
                    debug_log!(
                        self,
                        "setFontInfo: buffer {} for character pointers not found\n\r",
                        value
                    );
                    return;
                }
            }
        } else {
            None
        };

        let byte = value as u8;
        let update = |f: &mut Font| match field {
            FONT_INFO_WIDTH => f.width = byte,
            FONT_INFO_HEIGHT => f.height = byte,
            FONT_INFO_ASCENT => f.ascent = byte,
            FONT_INFO_FLAGS => f.flags = byte,
            FONT_INFO_CHARPTRS_BUFFER => f.chptr = chptr.clone(),
            FONT_INFO_POINTSIZE => f.point_size = byte,
            FONT_INFO_INLEADING => f.inleading = byte,
            FONT_INFO_EXLEADING => f.exleading = byte,
            FONT_INFO_WEIGHT => f.weight = value,
            FONT_INFO_CHARSET => f.charset = value,
            FONT_INFO_CODEPAGE => f.codepage = value,
            _ => {}
        };

        let font = self.fonts.get_mut(&id).expect("checked above");
        update(font);

        let serial = font.serial;
        self.for_each_font_in_use(serial, update);
    }

    /// Run `f` on every context's copy of the font made as `serial`.
    fn for_each_font_in_use(&mut self, serial: u32, f: impl Fn(&mut Font)) {
        let texts =
            std::iter::once(&mut self.text).chain(self.contexts.saved_mut().map(|c| &mut c.text));

        for t in texts {
            for font in [&mut t.text_font, &mut t.graphics_font]
                .into_iter()
                .flatten()
            {
                if font.serial == serial {
                    f(font);
                }
            }
        }
    }

    /// `FONT_COPY_SYSTEM`: replace buffer `id` with the system font, as it
    /// is now (with redefined characters), and make it font `id`.
    fn copy_system_font(&mut self, id: u16) {
        self.buffer_clear(id);
        if id == ALL_BUFFERS {
            debug_log!(self, "fontCopySystem: failed to create buffer {}\n\r", id);
            return;
        }

        let data = system_font_bytes(&self.font);
        let block = BlockData::writable(data.len());
        block.write_at(0, &data);
        self.buffers.push(id, block);

        let (w, h) = (FONT_WIDTH as u8, FONT_HEIGHT as u8);
        match self.create_font_from_buffer(id, w, h, FONT_ASCENT, 0) {
            Some(font) => font.point_size = FONT_POINT_SIZE,
            None => {
                debug_log!(self, "fontCopySystem: failed to create font {}\n\r", id);
                return;
            }
        }

        self.send_mode_information();
    }

    fn font_debug_info(&mut self, id: u16) {
        let Some(f) = self.fonts.get(&id).cloned() else {
            debug_log!(self, "fontDebugInfo: font {} not found\n\r", id);
            return;
        };

        debug_log!(
            self,
            "Font {}: {}x{}, ascent {}, flags {}, point size {}, inleading {}, exleading {}, weight {}, charset {}, codepage {}\n\r",
            id,
            f.width,
            f.height,
            f.ascent,
            f.flags,
            f.point_size,
            f.inleading,
            f.exleading,
            f.weight,
            f.charset,
            f.codepage
        );
    }
}
