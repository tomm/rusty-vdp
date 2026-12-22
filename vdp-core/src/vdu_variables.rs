//! VDU variables, the BBC BASIC names for the VDP's state, seen as VDP
//! variables `&1000`-`&1FFF` (agon-vdp's `Context::readVariable` and
//! `setVariable`). Most can be set as well as read; setting one goes
//! through the same code as the VDU command that sets it.

use crate::paged::ProcessorState;
use crate::text::Rect;
use crate::vdu_buffered::TESTFLAG_AFFINE_TRANSFORM;
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, mouse};
use std::time::Instant;

/// Logical colour `n`'s physical colour (0-63).
const VDU_VAR_PALETTE: u16 = 0x200;
const VDU_VAR_PALETTE_END: u16 = 0x23F;
/// The bitmap character `n` is drawn with.
const VDU_VAR_CHARMAPPING: u16 = 0x300;
const VDU_VAR_CHARMAPPING_END: u16 = 0x3FF;
/// The mouse variables, from the cursor ID (`&0240`) on.
const VDU_VAR_MOUSE: u16 = 0x440;
const VDU_VAR_MOUSE_END: u16 = 0x44A;

impl<H: Hal> RustyVdp<H> {
    /// Frames shown since the VDP started (or the counter was set).
    pub(crate) fn frame_counter(&self) -> u32 {
        let frames = self.frame_epoch.elapsed().as_secs_f64() / self.frame_duration().as_secs_f64();
        self.frame_base.wrapping_add(frames as u32)
    }

    /// Count frames from `n` now (and in a new mode, at its rate).
    pub(crate) fn set_frame_counter(&mut self, n: u32) {
        self.frame_epoch = Instant::now();
        self.frame_base = n;
    }

    /// Frames still to wait for, if waiting (agon-vdp's `waitForFrames`).
    fn frames_to_wait(&self) -> u16 {
        match self.processor_state {
            ProcessorState::WaitingUntil(until) => {
                let left = until.saturating_duration_since(Instant::now());
                (left.as_secs_f64() / self.frame_duration().as_secs_f64()).ceil() as u16
            }
            _ => 0,
        }
    }

    /// VDU variable `var`'s value; `None` if there is no such variable.
    pub(crate) fn vdu_variable(&self, var: u16) -> Option<u16> {
        let colours = u16::from(self.palette.colours());

        if (VDU_VAR_PALETTE..=VDU_VAR_PALETTE_END).contains(&var) {
            let l = (var - VDU_VAR_PALETTE) & (colours - 1);
            return Some(self.palette.entry(l as u8).bits().into());
        }

        if (VDU_VAR_CHARMAPPING..=VDU_VAR_CHARMAPPING_END).contains(&var) {
            let id = self.graphics.char_bitmaps[usize::from(var - VDU_VAR_CHARMAPPING)];
            return (id != 65535).then_some(id);
        }

        let t = &self.text;
        let g = &self.graphics;
        let (fw, fh) = t.font_size();
        let (w, h) = (
            i32::from(self.mode.info.width),
            i32::from(self.mode.info.height),
        );

        let (tv, gv) = (t.viewport, t.graphics_viewport);
        let font_size = |f: Option<&crate::font::Font>| f.map_or((8, 8), |f| (f.width, f.height));
        let (gfw, gfh) = font_size(t.graphics_font.as_ref());
        let (tfw, tfh) = font_size(t.text_font.as_ref());

        let v: i32 = match var {
            1 => w / fw - 1,
            2 => h / fh - 1,
            3 => (colours - 1).into(),
            11 => w - 1,
            12 => h - 1,
            13 => 1 + i32::from(self.mode.double_buffered),
            0x17 => g.line.thickness.into(),
            0x18 => t.cursor.0 / fw,
            0x19 => t.cursor.1 / fh,
            0x20 => return Some(self.frame_counter() as u16),
            0x21 => return Some((self.frame_counter() >> 16) as u16),
            0x22 => t.cursor_ctrl_pause_frames.into(),
            0x23 => self.frames_to_wait().into(),
            0x55 => self.mode.info.mode.into(),
            0x56 => self.legacy_modes.into(),
            0x57 => g.logical_coords.into(),
            0x58 => t.paged_mode.into(),
            0x59 => t.paged_mode_context.into(),
            0x66 => t.behaviour.0.into(),
            0x67 => t.cursor_enabled.into(),
            0x68 => t.cursor_h_start.into(),
            0x69 => t.cursor_h_end.into(),
            0x6A => t.cursor_v_start.into(),
            0x6B => t.cursor_v_end.into(),
            0x70 => t.graphics_cursor.into(),
            0x80 => gv.x1,
            0x81 => gv.y2,
            0x82 => gv.x2,
            0x83 => gv.y1,
            0x84 => tv.x1 / fw,
            0x85 => tv.y2 / fh,
            0x86 => tv.x2 / fw,
            0x87 => tv.y1 / fh,
            0x88 => g.u_origin.0.into(),
            0x89 => g.u_origin.1.into(),
            0x8A => g.up1.0.into(),
            0x8B => g.up1.1.into(),
            0x8C => g.p3.0.into(),
            0x8D => g.p3.1.into(),
            0x8E => g.p2.0.into(),
            0x8F => g.p2.1.into(),
            0x90 | 0x92 => g.p1.0.into(),
            0x91 | 0x93 => g.p1.1.into(),
            0x97 => g.fg_paint.into(),
            0x98 => g.bg_paint.into(),
            0x99 => t.gfg_index.into(),
            0x9A => t.gbg_index.into(),
            0x9B => t.fg_index.into(),
            0x9C => t.bg_index.into(),
            0xA1 => 23,
            0xA2 | 0xA4 => gfw.into(),
            0xA3 | 0xA5 => gfh.into(),
            0xA7 | 0xA9 => tfw.into(),
            0xA8 | 0xAA => tfh.into(),
            0xF2 => g.line.pattern_length().into(),
            0xF3..=0xF6 => {
                let p = g.line.pattern();
                let i = usize::from(var - 0xF3) * 2;
                return Some(u16::from_le_bytes([p[i], p[i + 1]]));
            }
            0x100 => t.viewport_chars().0.into(),
            0x101 => i32::from(t.viewport_chars().1) - 1,
            0x118 => t.cursor_chars().0.into(),
            0x119 => t.cursor_chars().1.into(),
            0x11A => t.cursor.0,
            0x11B => t.cursor.1,
            0x400 => g.current_bitmap.into(),
            0x401 => self.bitmaps.len() as i32,
            0x402 => g.bitmap_transform.into(),
            0x410 => self.sprites.current.into(),
            0x411 => self.sprites.active.into(),
            VDU_VAR_MOUSE..=VDU_VAR_MOUSE_END => {
                return self.vdp_variable(var - VDU_VAR_MOUSE + mouse::VDPVAR_MOUSE_CURSOR);
            }
            _ => return None,
        };

        // As agon-vdp, negative values as 16 bits.
        Some(v as u16)
    }

    /// Set VDU variable `var` (ignored if it is read only or not one).
    pub(crate) fn set_vdu_variable(&mut self, var: u16, value: u16) {
        if (VDU_VAR_PALETTE..=VDU_VAR_PALETTE_END).contains(&var) {
            // As agon-vdp: no palette callback, and the last colour
            // variables are left alone.
            if value < 64 {
                let colour = Rgb222::new(value as u8);
                let l = self.palette.set((var - VDU_VAR_PALETTE) as u8, colour);
                if self.palette.is_paletted() {
                    self.update_hardware_palette();
                }
                self.update_colours(l, colour);
            }
            return;
        }

        if (VDU_VAR_CHARMAPPING..=VDU_VAR_CHARMAPPING_END).contains(&var) {
            self.map_char_to_bitmap((var - VDU_VAR_CHARMAPPING) as u8, value);
            return;
        }

        // Text windows from the variables, in characters.
        let text_window =
            |v: &Self| [0x84, 0x85, 0x86, 0x87].map(|var| v.vdu_variable(var).unwrap_or(0));
        let graphics_window = |v: &Self| {
            [0x80, 0x81, 0x82, 0x83].map(|var| i32::from(v.vdu_variable(var).unwrap_or(0)))
        };

        match var {
            0x17 => self.graphics.line.thickness = value as u8,
            0x18 | 0x19 | 0x11A | 0x11B => {
                let (fw, fh) = self.text.font_size();
                let c = &mut self.text.cursor;
                match var {
                    0x18 => c.0 = i32::from(value) * fw,
                    0x19 => c.1 = i32::from(value) * fh,
                    0x11A => c.0 = value.into(),
                    _ => c.1 = value.into(),
                }

                self.text.ensure_cursor_in_viewport();
            }
            0x20 => {
                let n = self.frame_counter();
                self.set_frame_counter(n & 0xFFFF_0000 | u32::from(value));
            }
            0x21 => {
                let n = self.frame_counter();
                self.set_frame_counter(n & 0xFFFF | u32::from(value) << 16);
            }
            0x22 => self.text.cursor_ctrl_pause_frames = value as u8,
            0x23 => {
                // A byte, as agon-vdp's `setWaitForFrames`.
                let frames = u32::from(value as u8);
                let state = if frames == 0 {
                    ProcessorState::Active
                } else {
                    ProcessorState::WaitingUntil(Instant::now() + self.frame_duration() * frames)
                };

                self.set_processor_state(state);
            }
            0x56 => self.legacy_modes = value != 0,
            0x57 => self.graphics.set_logical_coords(value != 0),
            0x58 => self.text.set_paged_mode(value as u8),
            0x59 => self.text.paged_mode_context = value as u8,
            0x66 => self.text.behaviour.0 = value as u8,
            0x67 => {
                let t = &mut self.text;
                t.cursor_enabled = value != 0;
                match value {
                    2 => t.cursor_flashing = false,
                    3 => t.cursor_flashing = true,
                    _ => {}
                }
            }
            0x68 => self.text.cursor_h_start = value as u8,
            0x69 => self.text.cursor_h_end = value as u8,
            0x6A => self.text.cursor_v_start = value as u8 & 0x1F,
            0x6B => self.text.cursor_v_end = value as u8,
            0x6C => self.text.set_cursor_appearance(value as u8 & 3),
            0x80..=0x83 => {
                // As agon-vdp: left, bottom, right, top taken as the
                // corners (x1, y1) and (x2, y2), so the window is valid
                // only if no taller than a pixel, and then upside down
                // (PLATFORM-VDP-BUGS.md).
                let mut r = graphics_window(self);
                r[usize::from(var - 0x80)] = value.into();
                let [x1, y1, x2, y2] = r;
                let screen = self.screen_rect();

                if x1 >= 0 && y1 >= 0 && x2 <= screen.x2 && y2 <= screen.y2 && x2 >= x1 && y2 >= y1
                {
                    self.text.graphics_viewport = Rect::new(x1, y1, x2, y2);
                }
            }
            0x84..=0x87 => {
                let mut r = text_window(self);
                r[usize::from(var - 0x84)] = value;
                let [l, b, rt, t] = r.map(|v| v as u8);
                let screen = self.screen_rect();

                self.text.set_viewport_chars(screen, l, b, rt, t);
            }
            0x88 => {
                let y = self.graphics.u_origin.1;
                self.graphics.set_origin(value as i16, y);
            }
            0x89 => {
                let x = self.graphics.u_origin.0;
                self.graphics.set_origin(x, value as i16);
            }
            0x8A | 0x8B => {
                let g = &mut self.graphics;
                if var == 0x8A {
                    g.up1.0 = value as i16;
                } else {
                    g.up1.1 = value as i16;
                }

                g.p1 = g.to_screen(g.up1.0, g.up1.1);
            }
            0x8C => self.graphics.p3.0 = value as i16,
            0x8D => self.graphics.p3.1 = value as i16,
            0x8E => self.graphics.p2.0 = value as i16,
            0x8F => self.graphics.p2.1 = value as i16,
            0x90..=0x93 => {
                let g = &mut self.graphics;
                if var & 1 == 0 {
                    g.p1.0 = value as i16;
                    g.up1.0 = g.to_current(g.p1.0, g.p1.1).0;
                } else {
                    g.p1.1 = value as i16;
                    g.up1.1 = g.to_current(g.p1.0, g.p1.1).1;
                }
            }
            0x97 if value <= 7 => self.graphics.fg_paint = value as u8,
            0x98 if value <= 7 => self.graphics.bg_paint = value as u8,
            0x99 => self.set_graphics_colour(self.graphics.fg_paint, value as u8 & 63),
            0x9A => self.set_graphics_colour(self.graphics.bg_paint, (value as u8 & 63) + 128),
            0x9B => self.set_text_colour(value as u8 & 63),
            0x9C => self.set_text_colour((value as u8 & 63) + 128),
            0xF2 => self.graphics.line.set_pattern_length(value as u8),
            0xF3..=0xF6 => {
                let mut p = self.graphics.line.pattern();
                let i = usize::from(var - 0xF3) * 2;
                p[i..i + 2].copy_from_slice(&value.to_le_bytes());
                self.graphics.line.set_pattern(p);
            }
            0x118 | 0x119 => {
                let (x, y) = self.text.cursor_chars();
                let (x, y) = if var == 0x118 {
                    (value as u8, y)
                } else {
                    (x, value as u8)
                };

                self.text.cursor_tab(x, y);
            }
            0x400 => self.graphics.current_bitmap = value,
            0x402 if self.is_vdp_variable_set(TESTFLAG_AFFINE_TRANSFORM) => {
                self.graphics.bitmap_transform = value;
            }
            0x410 => self.sprites.current = value as u8,
            VDU_VAR_MOUSE..=VDU_VAR_MOUSE_END => {
                self.set_vdp_variable(var - VDU_VAR_MOUSE + mouse::VDPVAR_MOUSE_CURSOR, value);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::RustyVdp;
    use crate::tests::{TestHal, booted_vdp};

    fn set(vdp: &mut RustyVdp<TestHal>, var: u16, value: u16) {
        let ([il, ih], [vl, vh]) = ((0x1000 | var).to_le_bytes(), value.to_le_bytes());
        vdp.write_vdu(&[23, 0, 0xF8, il, ih, vl, vh]);
    }

    fn get(vdp: &RustyVdp<TestHal>, var: u16) -> Option<u16> {
        vdp.vdp_variable(0x1000 | var)
    }

    #[test]
    fn mode_variables() {
        let vdp = booted_vdp(&[]);
        assert_eq!(get(&vdp, 1), Some(39));
        assert_eq!(get(&vdp, 2), Some(29));
        assert_eq!(get(&vdp, 3), Some(63));
        assert_eq!(get(&vdp, 11), Some(319));
        assert_eq!(get(&vdp, 12), Some(239));
        assert_eq!(get(&vdp, 13), Some(1));
        assert_eq!(get(&vdp, 0x55), Some(8));
        assert_eq!(get(&vdp, 0xA1), Some(23));
        assert_eq!(get(&vdp, 0xA7), Some(8));
        assert_eq!(get(&vdp, 0x100), Some(40));
        assert_eq!(get(&vdp, 0x101), Some(29));
        assert_eq!(get(&vdp, 4), None);

        // No character is mapped to a bitmap.
        assert_eq!(get(&vdp, 0x341), None);
    }

    #[test]
    fn cursor_and_windows() {
        let mut vdp = booted_vdp(&[]);
        set(&mut vdp, 0x18, 5);
        set(&mut vdp, 0x19, 2);
        assert_eq!(vdp.text().cursor, (40, 16));
        assert_eq!((get(&vdp, 0x11A), get(&vdp, 0x11B)), (Some(40), Some(16)));

        // Off the screen: home.
        set(&mut vdp, 0x18, 50);
        assert_eq!(vdp.text().cursor, (0, 0));

        // Text window: left, bottom, right, top in characters.
        set(&mut vdp, 0x84, 2);
        set(&mut vdp, 0x87, 3);
        set(&mut vdp, 0x86, 20);
        set(&mut vdp, 0x85, 10);
        assert_eq!(
            [0x84, 0x85, 0x86, 0x87].map(|v| get(&vdp, v).unwrap()),
            [2, 10, 20, 3]
        );
        assert_eq!(vdp.text().viewport, crate::text::Rect::new(16, 24, 167, 87));

        // TAB within it.
        set(&mut vdp, 0x118, 4);
        set(&mut vdp, 0x119, 1);
        assert_eq!(vdp.text().cursor, (48, 32));

        // As agon-vdp, the graphics window cannot be set this way unless
        // it is one pixel tall.
        set(&mut vdp, 0x80, 10);
        assert_eq!(get(&vdp, 0x80), Some(0));
    }

    #[test]
    fn colours_and_graphics() {
        let mut vdp = booted_vdp(&[]);
        set(&mut vdp, 0x9B, 3);
        set(&mut vdp, 0x9C, 4);
        assert_eq!((vdp.text().fg_index, vdp.text().bg_index), (3, 4));

        set(&mut vdp, 0x97, 3);
        set(&mut vdp, 0x99, 5);
        assert_eq!((get(&vdp, 0x97), get(&vdp, 0x99)), (Some(3), Some(5)));

        // Palette: no "last colour" from this.
        set(&mut vdp, 0x201, 0x0C);
        assert_eq!(get(&vdp, 0x201), Some(0x0C));
        assert_eq!(
            vdp.vdp_variable(crate::vdp_variables::VDPVAR_LAST_COLOUR_LOGICAL),
            None
        );

        // Logical coordinates (1280x1024 here).
        vdp.write_vdu(&[25, 4, 100, 0, 50, 0]);
        assert_eq!((get(&vdp, 0x8A), get(&vdp, 0x8B)), (Some(100), Some(50)));
        assert_eq!((get(&vdp, 0x90), get(&vdp, 0x91)), (Some(25), Some(228)));

        set(&mut vdp, 0x8A, 200);
        assert_eq!(get(&vdp, 0x90), Some(50));

        set(&mut vdp, 0x90, 100);
        assert_eq!(get(&vdp, 0x8A), Some(400));

        set(&mut vdp, 0x17, 3);
        assert_eq!(get(&vdp, 0x17), Some(3));

        set(&mut vdp, 0xF3, 0xAA55);
        assert_eq!(get(&vdp, 0xF3), Some(0xAA55));

        set(&mut vdp, 0xF2, 0);
        assert_eq!((get(&vdp, 0xF2), get(&vdp, 0xF3)), (Some(8), Some(0xAAAA)));
    }

    #[test]
    fn frames() {
        let mut vdp = booted_vdp(&[]);
        set(&mut vdp, 0x21, 3);
        set(&mut vdp, 0x20, 7);
        assert!(get(&vdp, 0x21) == Some(3));
        assert!(get(&vdp, 0x20).unwrap() >= 7);

        set(&mut vdp, 0x23, 10);
        assert!((9..=10).contains(&get(&vdp, 0x23).unwrap()));

        set(&mut vdp, 0x23, 0);
        assert_eq!(get(&vdp, 0x23), Some(0));
    }
}
