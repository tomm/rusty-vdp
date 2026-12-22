//! Contexts (`VDU 23, 0, &C8`), as agon-vdp's `vdu_context.h`: the text
//! and graphics state ([`TextContext`] and [`GraphicsContext`]) can be
//! saved on a stack and restored, and there can be several stacks, by ID,
//! to switch between.
//!
//! The context in use (the top of the selected stack) lives in
//! [`RustyVdp`]'s `text` and `graphics`; [`Contexts`] holds the rest.
//! A mode change goes back to stack 0, with only its top context, and
//! resets that.

use std::collections::HashMap;

use crate::bitmaps::BITMAP_BASE_ID;
use crate::buffers::ALL_BUFFERS;
use crate::draw::PAINT_SET;
use crate::graphics::GraphicsContext;
use crate::text::{CURSOR_PHASE, CursorBehaviour, PAGED_DISABLED, TextContext};
use crate::video::Rgb222;
use crate::{Hal, RustyVdp, debug_log};

/// `VDU 23, 0, &C8` commands.
const CONTEXT_SELECT: u8 = 0;
const CONTEXT_DELETE: u8 = 1;
const CONTEXT_RESET: u8 = 2;
const CONTEXT_SAVE: u8 = 3;
const CONTEXT_RESTORE: u8 = 4;
const CONTEXT_SAVE_AND_SELECT: u8 = 5;
const CONTEXT_RESTORE_ALL: u8 = 6;
const CONTEXT_CLEAR_STACK: u8 = 7;
const CONTEXT_DEBUG: u8 = 0x80;

/// What `CONTEXT_RESET` resets; 0 resets everything, as a mode change.
const RESET_GPAINT: u8 = 0x01;
const RESET_GPOS: u8 = 0x02;
const RESET_TPAINT: u8 = 0x04;
const RESET_TCURSOR: u8 = 0x08;
const RESET_TBEHAVIOUR: u8 = 0x10;
const RESET_FONTS: u8 = 0x20;
const RESET_CHAR2BITMAP: u8 = 0x40;

/// One saved context.
#[derive(Clone, Debug)]
pub struct Context {
    pub text: TextContext,
    pub graphics: GraphicsContext,
}

impl Context {
    /// A copy, as agon-vdp's `Context` copy constructor: temporary paged
    /// mode and the path being drawn are not copied.
    fn copied(&self) -> Self {
        let mut graphics = self.graphics.clone();
        graphics.path.clear();
        graphics.last_plot = 0;

        Self {
            text: self.text.copied(),
            graphics,
        }
    }
}

/// The context stacks, but for the context in use.
#[derive(Debug, Default)]
pub struct Contexts {
    /// The selected stack.
    id: u8,
    /// The selected stack below the context in use, bottom first.
    below: Vec<Context>,
    /// The other stacks, bottom first.
    others: HashMap<u8, Vec<Context>>,
}

impl Contexts {
    /// The selected stack's ID.
    pub fn id(&self) -> u8 {
        self.id
    }

    fn exists(&self, id: u8) -> bool {
        id == self.id || self.others.contains_key(&id)
    }

    /// Every context but the one in use.
    pub fn saved_mut(&mut self) -> impl Iterator<Item = &mut Context> {
        self.below
            .iter_mut()
            .chain(self.others.values_mut().flatten())
    }
}

impl<H: Hal> RustyVdp<H> {
    /// The context in use.
    fn live_context(&self) -> Context {
        Context {
            text: self.text.clone(),
            graphics: self.graphics.clone(),
        }
    }

    /// Use `ctx` (agon-vdp's `Context::activate`).
    fn activate_context(&mut self, ctx: Context) {
        self.hide_cursor();
        self.text = ctx.text;
        self.graphics = ctx.graphics;
    }

    /// `VDU 23, 0, &C8, command, ...`.
    pub(crate) fn vdu_sys_context(&mut self) {
        let Some(command) = self.read_byte_t() else {
            return;
        };

        match command {
            CONTEXT_SELECT => {
                if let Some(id) = self.read_byte_t() {
                    self.select_context(id);
                    self.send_mode_information();
                }
            }
            CONTEXT_DELETE => {
                if let Some(id) = self.read_byte_t() {
                    if id != self.contexts.id && self.contexts.others.remove(&id).is_some() {
                        debug_log!(self, "vdu_sys_context: delete {}\n\r", id);
                    } else {
                        debug_log!(
                            self,
                            "vdu_sys_context: delete {} not found, or is active context\n\r",
                            id
                        );
                    }
                }
            }
            CONTEXT_RESET => {
                if let Some(flags) = self.read_byte_t()
                    && self.reset_context_parts(flags)
                {
                    self.send_mode_information();
                }
            }
            CONTEXT_SAVE => self.save_context(),
            CONTEXT_RESTORE => {
                if let Some(ctx) = self.contexts.below.pop() {
                    self.activate_context(ctx);
                }
                self.send_mode_information();
            }
            CONTEXT_SAVE_AND_SELECT => {
                if let Some(id) = self.read_byte_t() {
                    self.save_and_select_context(id);
                    self.send_mode_information();
                }
            }
            CONTEXT_RESTORE_ALL => {
                if !self.contexts.below.is_empty() {
                    let first = self.contexts.below.swap_remove(0);
                    self.contexts.below.clear();
                    self.activate_context(first);
                }
                self.send_mode_information();
            }
            CONTEXT_CLEAR_STACK => self.contexts.below.clear(),
            CONTEXT_DEBUG => {
                let c = &self.contexts;
                let (id, size, count) = (c.id, c.below.len() + 1, c.others.len() + 1);

                debug_log!(
                    self,
                    "vdu_sys_context: selected context stack ID {}\n\r",
                    id
                );
                debug_log!(self, "vdu_sys_context: current stack size {}\n\r", size);
                debug_log!(self, "vdu_sys_context: available contexts {}\n\r", count);
            }
            _ => {}
        }
    }

    /// Select stack `id`, made as a copy of the selected one if it does
    /// not exist (agon-vdp's `selectContext`).
    pub(crate) fn select_context(&mut self, id: u8) {
        let current = self.contexts.id;
        if id == current {
            return;
        }

        let mut stack = std::mem::take(&mut self.contexts.below);
        stack.push(self.live_context());

        match self.contexts.others.remove(&id) {
            Some(mut new) => {
                self.contexts.others.insert(current, stack);
                let top = new.pop().expect("context stacks are never empty");
                self.contexts.below = new;
                self.activate_context(top);
            }
            None => {
                let mut new: Vec<Context> = stack.iter().map(Context::copied).collect();
                self.contexts.others.insert(current, stack);
                let top = new.pop().expect("context stacks are never empty");
                self.contexts.below = new;
                self.text = top.text;
                self.graphics = top.graphics;
            }
        }

        self.contexts.id = id;
    }

    /// Push a copy of the context in use, and go on with the copy.
    fn save_context(&mut self) {
        let copy = self.live_context().copied();
        self.contexts.below.push(self.live_context());

        self.text = copy.text;
        self.graphics = copy.graphics;
    }

    /// Push the context in use, and go on with a copy of the top of stack
    /// `id`, or of the context in use if there is no such stack.
    fn save_and_select_context(&mut self, id: u8) {
        if !self.contexts.exists(id) {
            debug_log!(self, "saveAndSelectContext: context {} not found\n\r", id);
            self.save_context();
            return;
        }

        let top = if id == self.contexts.id {
            self.live_context()
        } else {
            self.contexts.others[&id]
                .last()
                .expect("context stacks are never empty")
                .clone()
        };

        self.contexts.below.push(self.live_context());
        self.activate_context(top.copied());
    }

    /// After a mode change: back to stack 0, with only its top context
    /// (agon-vdp's `resetAllContexts`, but for the final reset).
    pub(crate) fn reset_all_contexts(&mut self) {
        self.select_context(0);
        self.contexts.below.clear();
        self.contexts.others.clear();
    }

    /// `CONTEXT_RESET`: reset the parts of the context in use that `flags`
    /// pick (0 for all, as a mode change). `true` if MOS needs new mode
    /// information.
    fn reset_context_parts(&mut self, flags: u8) -> bool {
        if flags == 0 {
            self.reset_context();
            return true;
        }

        let colours = self.palette.colours();
        let screen = self.screen_rect();
        let (t, g) = (&mut self.text, &mut self.graphics);

        if flags & RESET_GPAINT != 0 {
            // agon-vdp's resetGraphicsPainting sets the text colours' logical
            // colours too, but leaves their colours.
            (t.gbg_index, t.bg_index) = (0, 0);
            (t.gfg_index, t.fg_index) = (15 % colours, 15 % colours);
            (t.gfg, t.gbg) = (Rgb222::WHITE, Rgb222::BLACK);
            (g.fg_paint, g.bg_paint) = (PAINT_SET, PAINT_SET);

            // resetGraphicsOptions.
            g.line.thickness = 1;
            g.current_bitmap = BITMAP_BASE_ID;
            g.line.set_pattern_length(0);
            g.bitmap_transform = ALL_BUFFERS;
        }

        if flags & RESET_GPOS != 0 {
            g.set_logical_coords(true);
            g.set_origin(0, 0);
            for _ in 0..3 {
                g.push_point(0, 0);
            }

            t.graphics_viewport = screen;
        }

        if flags & RESET_FONTS != 0 {
            (t.text_font, t.graphics_font) = (None, None);
        }

        if flags & RESET_TBEHAVIOUR != 0 {
            t.behaviour = CursorBehaviour::default();
        }

        // After the rest of `t`: it touches nothing else.
        if flags & RESET_TPAINT != 0 {
            self.reset_text_painting();
        }

        if flags & RESET_TCURSOR != 0 {
            self.reset_text_cursor();
        }

        if flags & RESET_CHAR2BITMAP != 0 {
            self.graphics.char_bitmaps = [ALL_BUFFERS; 256];
        }

        flags & (RESET_FONTS | RESET_TBEHAVIOUR | RESET_TCURSOR) != 0
    }

    /// The text colours back to white on black (agon-vdp's
    /// `resetTextPainting`).
    pub(crate) fn reset_text_painting(&mut self) {
        let colours = self.palette.colours();
        let t = &mut self.text;
        (t.fg_index, t.bg_index) = (15 % colours, 0);
        (t.fg, t.bg) = (Rgb222::WHITE, Rgb222::BLACK);
    }

    /// The text cursor's appearance, the text viewport, the text cursor
    /// made active and homed, and paged mode off (agon-vdp's
    /// `resetTextCursor`). Cursor behaviour is kept.
    pub(crate) fn reset_text_cursor(&mut self) {
        let screen = self.screen_rect();
        let t = &mut self.text;
        t.cursor_enabled = true;
        t.cursor_flashing = true;
        t.cursor_flash_rate = CURSOR_PHASE;

        (t.cursor_v_start, t.cursor_v_end) = (0, 255);
        (t.cursor_h_start, t.cursor_h_end) = (0, 255);

        t.viewport = screen;
        t.graphics_cursor = false;
        t.graphics_viewport_active = false;

        t.cursor_home();
        t.set_paged_mode(PAGED_DISABLED);
    }
}
