//! Terminal mode in the VDU loop (agon-vdp's `startTerminal`,
//! `stopTerminal`, `suspendTerminal` and `processTerminal`, in
//! `video.ino`). The terminal itself is in `terminal/`.

use std::time::{Duration, Instant};

use crate::bitmaps::{Bitmap, Format};
use crate::buffers::BlockData;
use crate::draw::PAINT_SET;
use crate::keyboard::{KeyItem, Leds, vk};
use crate::packed::{self, Brush, GlyphPaint, Rows, TextColours};
use crate::protocol::COMMS_TIMEOUT;
use crate::terminal::{
    CellPaint, Draw, FabCanvas, FontData, GlyphOptions, SpriteCmd, SpriteFormat, TermEvent,
    TermFont, TermHost, Terminal, TextPaint, colours::Rgb, swap_values,
};
use crate::text::Rect;
use crate::video::Rgb222;
use crate::{GpioMode, Hal, Input, RustyVdp};

impl<H: Hal> RustyVdp<H> {
    /// The terminal is gone: its pointer is hidden, and the mouse turned
    /// off again if the terminal turned it on.
    fn terminal_mouse_end(&mut self) {
        if std::mem::take(&mut self.mouse.terminal_pointer) {
            self.hide_mouse_cursor();
        }

        if std::mem::take(&mut self.mouse.terminal_enabled) {
            self.disable_mouse();
        }
    }
}

/// FabGL's `CursorPointerSimpleReduced`, the pointer `ESC _ H` shows.
const MOUSE_POINTER_SIMPLE_REDUCED: u16 = 1;

/// Where the terminal is (agon-vdp's `TerminalState`, without the states
/// it passes through on the way between these).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TerminalState {
    /// Bytes are VDU commands.
    #[default]
    Disabled,
    /// Bytes go to the terminal: no VDU commands, and no packets.
    Enabled,
    /// `ESC _ # S! $`: bytes are VDU commands again, but the terminal is
    /// still there, and keys still go to it.
    Suspended,
}

impl<H: Hal> TermHost for RustyVdp<H> {
    fn screen_size(&self) -> (u16, u16) {
        (self.mode.info.width, self.mode.info.height)
    }

    fn pixel(&self, c: Rgb) -> u8 {
        // FabGL's RGB888 to RGB222: the top two bits of each.
        self.palette
            .pixel(Rgb222::from_levels(c[0] >> 6, c[1] >> 6, c[2] >> 6))
    }

    fn write_span(&mut self, x: u16, y: u16, pixels: &[u8]) {
        self.hal.video_write_span(x, y, pixels);
    }

    fn read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]) {
        self.hal.video_read_span(x, y, pixels);
    }

    fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        self.hal.video_fill_rect(x, y, w, h, pixel);
    }

    fn copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
        self.hal.video_copy_rect(sx, sy, w, h, dx, dy);
    }

    fn move_rows(&mut self, sy: u16, h: u16, dy: u16) {
        let w = self.mode.info.width;
        self.hal.video_move_rows(sy, h, dy, w);
    }

    fn swap_pixels(&mut self, x: u16, y: u16, w: u16, h: u16, a: u8, b: u8) {
        let (x0, x1) = (usize::from(x), usize::from(x) + usize::from(w));

        if let Some((bpp, mut rows)) = self.hal.video_rows() {
            for y in y..y + h {
                packed::swap(rows.row(y.into()), bpp, x0, x1, a, b);
            }
            return;
        }

        let mut row = vec![0; usize::from(w)];
        for y in y..y + h {
            self.hal.video_read_span(x, y, &mut row);
            swap_values(&mut row, a, b);
            self.hal.video_write_span(x, y, &row);
        }
    }

    fn paint_cell(&mut self, cell: &CellPaint) -> bool {
        let Some((bpp, mut rows)) = self.hal.video_rows() else {
            return false;
        };

        let shift = bpp.trailing_zeros();
        let (x, y) = (usize::from(cell.x), usize::from(cell.y));
        let pen = packed::replicate(bpp, cell.pen);
        let nothing = Brush { clear: 0, flip: 0 };
        let solid = |flip| Brush { clear: !0, flip };

        let paint = match cell.brush {
            Some(brush) => {
                let brush = packed::replicate(bpp, brush);
                GlyphPaint {
                    cell: solid(brush),
                    set: Brush {
                        clear: 0,
                        flip: brush ^ pen,
                    },
                }
            }
            None => GlyphPaint {
                cell: nothing,
                set: solid(pen),
            },
        };

        // Eight rows of 8 pixels at a time, then any others one by one.
        let all = !0 << (8 - cell.width);
        let (eights, rest) = if cell.width == 8 {
            cell.rows.as_chunks::<8>()
        } else {
            (&[][..], cell.rows)
        };

        for (i, glyph) in eights.iter().enumerate() {
            packed::paint_glyph(&mut rows, shift, (x, y + i * 8), glyph, paint);
        }
        for (i, &bits) in rest.iter().enumerate() {
            let words = rows.row(y + eights.len() * 8 + i);
            packed::paint_cell_row(words, shift, x, all, bits, paint);
        }

        if let Some(bold) = cell.bold {
            let paint = GlyphPaint {
                cell: nothing,
                set: solid(packed::replicate(bpp, bold)),
            };

            for (i, &bits) in cell.rows.iter().enumerate() {
                let right = bits >> 1 & !bits & all;
                packed::paint_cell_row(rows.row(y + i), shift, x, all, right, paint);
            }
        }

        true
    }

    fn paint_text(&mut self, line: &TextPaint) -> bool {
        let Some((bpp, mut rows)) = self.hal.video_rows() else {
            return false;
        };

        let value = |pixel| packed::replicate(bpp, pixel);
        packed::paint_text(
            &mut rows,
            bpp.trailing_zeros(),
            (line.x.into(), line.y.into()),
            (line.font.width.into(), line.font.height.into()),
            line.text,
            |c, r| line.glyph_row(c, r),
            TextColours {
                pen: value(line.pen),
                brush: value(line.brush),
                bold: line.bold.map(value),
            },
        );
        true
    }

    fn take_text(&mut self, text: &mut [u8], printable: impl Fn(u8) -> bool) -> usize {
        if self.injected.is_empty() {
            self.hal.serial_take_while(text, printable)
        } else {
            self.injected.take_while(text, printable)
        }
    }

    fn input_waiting(&self) -> bool {
        self.hal.serial_ready() || !self.injected.is_empty()
    }

    fn send(&mut self, data: &[u8]) {
        self.hal.vdp_serial_write(data);
    }

    fn bell(&mut self) {
        RustyVdp::bell(self);
    }

    fn leds(&self) -> Leds {
        self.keyboard.leds()
    }

    fn set_leds(&mut self, leds: Leds) {
        if leds != self.keyboard.leds() {
            self.keyboard.set_leds(leds);
            self.update_keyboard_state();
        }
    }

    fn is_key_down(&mut self, key: u16) -> bool {
        self.keyboard.is_down(key)
    }

    fn canvas(&mut self) -> &mut FabCanvas {
        &mut self.fabgl_canvas
    }

    fn set_codepage(&mut self, codepage: u16) {
        self.keyboard.codepage = codepage;
    }

    /// FabGL's canvas drawing, in the normal plotting mode, on the whole
    /// screen: the paint state FabGL's terminal set when it started. (VDU
    /// graphics while it is suspended can leave another in agon-vdp:
    /// PLATFORM-VDP-BUGS.md.)
    fn draw(&mut self, cmd: Draw) {
        let screen = self.screen_rect();
        let c = self.fabgl_canvas;

        let (pen, brush) = if c.swap {
            (c.brush, c.pen)
        } else {
            (c.pen, c.brush)
        };

        let rgb222 = |c: Rgb| Rgb222::from_levels(c[0] >> 6, c[1] >> 6, c[2] >> 6);
        let pen = self.pen(rgb222(pen), PAINT_SET, screen);
        let brush = self.pen(rgb222(brush), PAINT_SET, screen);
        let line = |v: &mut Self, a, b| v.draw_line(a, b, false, false, false, pen);

        match cmd {
            Draw::Clear => {
                self.fabgl_canvas = FabCanvas {
                    pen: [255, 255, 255],
                    brush: [0, 0, 0],
                    glyph: GlyphOptions::default(),
                    swap: false,
                };
                self.graphics.line.thickness = 1;

                let black = self.pen(Rgb222::BLACK, PAINT_SET, screen);
                self.paint_rect(screen, black);
            }
            Draw::Pixel(x, y) => self.paint_pixel(x, y, pen),
            Draw::Line(x1, y1, x2, y2) => line(self, (x1, y1), (x2, y2)),
            Draw::Rect(x1, y1, x2, y2, true) => self.paint_rect(Rect::new(x1, y1, x2, y2), brush),
            Draw::Rect(x1, y1, x2, y2, false) => {
                let (x1, x2) = (x1.min(x2), x1.max(x2));
                let (y1, y2) = (y1.min(y2), y1.max(y2));

                line(self, (x1 + 1, y1), (x2, y1));
                line(self, (x2, y1 + 1), (x2, y2));
                line(self, (x2 - 1, y2), (x1, y2));
                line(self, (x1, y2 - 1), (x1, y1));
            }
            Draw::Ellipse(x, y, w, h, fill) => {
                self.draw_circle(x, y, w, h, fill, if fill { brush } else { pen });
            }
            Draw::Path(points, true) => self.fill_polygon(&points, brush),
            Draw::Path(points, false) => {
                for (i, &a) in points.iter().enumerate() {
                    line(self, a, points[(i + 1) % points.len()]);
                }
            }
            Draw::PenWidth(w) => self.graphics.line.thickness = w.clamp(1, 255) as u8,
        }
    }

    /// The terminal's sprites (FabGL's, given to the display controller in
    /// place of agon-vdp's). A sprite index below 0 (which FabGL takes, and
    /// writes outside its sprites) is ignored.
    fn sprite(&mut self, cmd: SpriteCmd) {
        match cmd {
            SpriteCmd::Count(n) => self.terminal_sprite_count(n),
            SpriteCmd::Define {
                index,
                width,
                height,
                format,
                data,
            } => {
                let (Ok(width), Ok(height)) = (u16::try_from(width), u16::try_from(height)) else {
                    return;
                };

                let format = match format {
                    SpriteFormat::Mask(c) => {
                        Format::Mask(Rgb222::from_levels(c[0] >> 6, c[1] >> 6, c[2] >> 6))
                    }
                    SpriteFormat::Rgba2222 => Format::Rgba2222,
                    SpriteFormat::Rgba8888 => Format::Rgba8888,
                };

                let bitmap = Bitmap {
                    width,
                    height,
                    format,
                    data: BlockData::new(data),
                };

                self.hide_sprites();
                let Some(s) = self.terminal_sprite(index) else {
                    return;
                };

                s.frames.push(bitmap);
                self.sprites.terminal_shown = true;
                self.show_sprites();
                self.sync_hw_sprites();
            }
            SpriteCmd::Set {
                index,
                visible,
                frame,
                x,
                y,
            } => {
                self.hide_sprites();

                if let Some(s) = self.terminal_sprite(index) {
                    s.visible = visible;
                    s.current_frame = frame;
                    // FabGL's sprite positions are 16-bit.
                    (s.x, s.y) = (x as i16, y as i16);
                }

                self.show_sprites();
            }
        }
    }

    /// FabGL plays it on a sound generator of its own, alongside agon-vdp's
    /// audio: here, on the synth's terminal voice.
    fn sound(&mut self, waveform: u8, frequency: u16, duration: u16, volume: u8) {
        self.audio
            .lock()
            .play_terminal_sound(waveform, frequency, duration, volume);
    }

    fn gpio_configure(&mut self, pin: i32, mode: GpioMode) {
        self.hal.gpio_configure(pin, mode);
    }

    fn gpio_write(&mut self, pin: i32, high: bool) {
        self.hal.gpio_write(pin, high);
    }

    fn gpio_read(&mut self, pin: i32) -> bool {
        self.hal.gpio_read(pin)
    }

    fn adc_configure(&mut self, bits: i32, attenuation: i32, pin: i32) {
        self.hal.adc_configure(bits, attenuation, pin);
    }

    fn adc_read(&mut self, pin: i32) -> i32 {
        self.hal.adc_read(pin)
    }

    /// FabGL's `ESC _ H`: with a mouse, the absolute positioner set up on
    /// the screen (the pointer in the middle if its size changed) and FabGL's
    /// reduced simple pointer shown; or the positioner stopped and the
    /// pointer hidden. Without one, nothing. The mouse is turned on for it
    /// if MOS has not.
    fn show_mouse(&mut self, show: bool) {
        if !self.mouse.enabled {
            if !self.hal.mouse_command(crate::mouse::MouseCommand::Enable) {
                return;
            }
            self.mouse.enabled = true;
            self.mouse.terminal_enabled = true;
        }

        self.mouse.terminal_pointer = show;
        if show {
            let (w, h) = self.screen_size();
            self.reset_mouse_positioner(w, h);
            self.mouse.cursor = MOUSE_POINTER_SIMPLE_REDUCED;
            self.show_mouse_cursor();
        } else {
            self.hide_mouse_cursor();
        }
    }

    fn mouse_status(&mut self) -> (i32, i32, i32, u8) {
        let m = &self.mouse;

        // PS/2's buttons are left, right, middle; FabGL's reply has left,
        // middle, right.
        let b = m.buttons;
        let buttons = (b & 1) | (b >> 1 & 2) | (b << 1 & 4);

        (i32::from(m.x), i32::from(m.y), i32::from(m.wheel), buttons)
    }

    /// agon-vdp loads a font made from a buffer only if it is fixed width.
    fn font(&self, id: u16) -> Option<TermFont> {
        let f = self.fonts.get(&id).filter(|f| f.chptr.is_none())?;
        Some(TermFont {
            width: f.width,
            height: f.height,
            data: FontData::Buffer(f.data.clone()),
            codepage: f.codepage,
        })
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &FF`: start terminal mode on the current screen, or
    /// resume it.
    pub(crate) fn start_terminal(&mut self) {
        match self.terminal_state {
            TerminalState::Disabled => {
                self.hide_cursor();
                self.hide_sprites();
                self.terminal = Some(Box::new(Terminal::new(self)));
                self.terminal_state = TerminalState::Enabled;
                self.terminal_next_blink = Instant::now() + crate::terminal::BLINK_PERIOD;
            }
            TerminalState::Suspended => {
                self.hide_cursor();
                self.terminal_state = TerminalState::Enabled;
            }
            TerminalState::Enabled => {}
        }
    }

    /// `Q!`, Ctrl+Alt+F12: back to VDU commands, setting the mode again
    /// (which clears the screen and tells MOS).
    fn stop_terminal(&mut self) {
        if self.terminal_state == TerminalState::Disabled {
            return;
        }

        self.terminal = None;
        self.terminal_state = TerminalState::Disabled;

        self.terminal_sprites_end();
        self.terminal_mouse_end();

        let mode = self.mode.info.mode;
        self.vdu_mode(mode);
    }

    fn terminal_event(&mut self, ev: Option<TermEvent>) {
        match ev {
            Some(TermEvent::Quit) => self.stop_terminal(),
            Some(TermEvent::Suspend) if self.terminal_state == TerminalState::Enabled => {
                self.terminal_state = TerminalState::Suspended;
            }
            _ => {}
        }
    }

    /// Run `f` on the terminal, taken out of `self` meanwhile.
    fn with_terminal<R>(&mut self, f: impl FnOnce(&mut Terminal, &mut Self) -> R) -> Option<R> {
        let mut t = self.terminal.take()?;
        let r = f(&mut t, self);

        // A quit in `f` has already dropped it.
        if self.terminal_state != TerminalState::Disabled {
            self.terminal = Some(t);
        }

        Some(r)
    }

    /// A byte from the eZ80 for the terminal, and those after it that have
    /// already arrived (a buffer of the HAL's at most): what is done around
    /// them would take longer than most of them do.
    fn terminal_write(&mut self, c: u8) {
        self.hide_sprites();

        let ev = self.with_terminal(|t, v| {
            let mut c = c;
            loop {
                let ev = t.write(c, v);
                if ev.is_some() || t.delay_until.is_some() || !v.injected.is_empty() {
                    return ev;
                }

                [c] = v.hal.serial_take()?;
            }
        });

        if let Some(ev) = ev {
            self.terminal_event(ev);
        }

        self.show_sprites_after_frame();
    }

    /// A decoded key, in terminal mode or suspended: FabGL's keyboard
    /// reader. True if the terminal took it.
    pub(crate) fn terminal_key(&mut self, item: &KeyItem) -> bool {
        if self.terminal_state == TerminalState::Disabled {
            return false;
        }

        // agon-vdp's emergency exit: Ctrl + Alt + F12, which the terminal
        // still sends on.
        let m = item.modifiers;
        let quit = item.vk == vk::F1 + 11 && m.ctrl && (m.lalt || m.ralt);
        self.with_terminal(|t, v| t.key(item, v));

        if quit {
            self.stop_terminal();
        }

        true
    }

    /// The terminal's blink timer, which runs while it exists (suspended
    /// too, as FabGL's). How long until it is next due.
    fn terminal_tick(&mut self, now: Instant) -> Duration {
        if now >= self.terminal_next_blink {
            let next = self.with_terminal(|t, v| t.tick(now, v));
            if let Some(next) = next {
                self.terminal_next_blink = next;
            }
        }

        self.terminal_next_blink.saturating_duration_since(now)
    }

    /// While the terminal exists, the blink timer runs alongside the VDU
    /// processor (`process_next` calls this when suspended).
    pub(crate) fn terminal_deadline(&mut self, now: Instant) -> Option<Duration> {
        (self.terminal_state != TerminalState::Disabled).then(|| self.terminal_tick(now))
    }

    /// One step of the VDP loop with the terminal on (in place of
    /// `process_next`'s VDU processing): true if it was on.
    pub(crate) fn process_terminal(&mut self) -> bool {
        if self.terminal_state != TerminalState::Enabled {
            return false;
        }

        if let Some(input) = self.pending_input.pop_front() {
            self.terminal_input(input);
            return true;
        }

        if let Some(c) = self.injected.pop_front() {
            self.terminal_write(c);
            return true;
        }

        // Vsync callbacks are held off, so nothing waits for a frame.
        self.hal.set_precise_timeouts(false);

        let now = Instant::now();
        let mut timeout = COMMS_TIMEOUT.min(self.terminal_tick(now));

        // `ESC _ Y`: a delay, in which only keys are read.
        let delayed = self
            .terminal
            .as_ref()
            .and_then(|t| t.delay_until)
            .filter(|&t| t > now);

        let input = match delayed {
            Some(until) => {
                timeout = timeout.min(until - now);
                self.hal.read_user_input(timeout)
            }
            None => {
                if let Some(t) = self.terminal.as_mut() {
                    t.delay_until = None;
                }
                self.hal.read_input(timeout)
            }
        };

        match input {
            Some(input) => self.terminal_input(input),
            None => {
                self.show_sprites();
            }
        }

        true
    }

    fn terminal_input(&mut self, input: Input) {
        match input {
            Input::Serial(c) => self.terminal_write(c),
            Input::Key(ev) => self.handle_key(ev),
            // agon-vdp's mouse handling stops, but FabGL's absolute
            // positioner goes on moving the position and the pointer.
            Input::Mouse(report) => {
                if self.mouse.terminal_pointer {
                    self.mouse.buttons = report.buttons & 7;
                    self.mouse.apply_movement(&report, Instant::now());
                    self.sync_hw_sprites();
                }
            }
        }
    }
}
