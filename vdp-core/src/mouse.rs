//! PS/2 mouse, as agon-vdp's mouse support (`agon_ps2.h`,
//! `vdu_sys_mouse`, the mouse VDP variables and packets) and the parts of
//! vdp-gl's `Mouse` it relies on: framing the mouse's packets, the
//! absolute position and acceleration.
//!
//! The mouse is optional: the HAL reports through
//! [`Hal::mouse_command`](crate::Hal::mouse_command) whether one answers.
//! Without one the cursor, position and VDP variables still work, as in
//! agon-vdp; only movement never comes. The cursor is drawn as the last
//! hardware sprite (agon-vdp 2.15 on), so in full colour in every mode.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::bitmaps::{Format, MouseCursor};
use crate::buffers::{Block, BlockData};
use crate::mouse_cursors::SYSTEM_CURSORS;
use crate::protocol::PACKET_MOUSE;
use crate::vdu_buffered::{CALLBACK_MOUSE, CALLBACK_SENDING_VDPP};
use crate::video::HwSprite;
use crate::{Hal, RustyVdp, debug_log};

pub const MOUSE_DEFAULT_CURSOR: u16 = 0;
pub const MOUSE_DEFAULT_SAMPLERATE: u8 = 60;
pub const MOUSE_DEFAULT_RESOLUTION: u8 = 2;
pub const MOUSE_DEFAULT_SCALING: u8 = 1;
pub const MOUSE_DEFAULT_ACCELERATION: u16 = 180;
pub const MOUSE_DEFAULT_WHEELACC: u32 = 60000;

/// Sample rates a PS/2 mouse accepts.
pub const SAMPLE_RATES: [u8; 7] = [10, 20, 40, 60, 80, 100, 200];

// `VDU 23, 0, &89` commands.
const MOUSE_ENABLE: u8 = 0;
const MOUSE_DISABLE: u8 = 1;
const MOUSE_RESET: u8 = 2;
const MOUSE_SET_CURSOR: u8 = 3;
const MOUSE_SET_POSITION: u8 = 4;
const MOUSE_SET_AREA: u8 = 5;
const MOUSE_SET_SAMPLERATE: u8 = 6;
const MOUSE_SET_RESOLUTION: u8 = 7;
const MOUSE_SET_SCALING: u8 = 8;
const MOUSE_SET_ACCELERATION: u8 = 9;
const MOUSE_SET_WHEELACC: u8 = 10;

// Mouse VDP variables.
pub(crate) const VDPVAR_MOUSE_CURSOR: u16 = 0x0240;
pub(crate) const VDPVAR_MOUSE_ENABLED: u16 = 0x0241;
pub(crate) const VDPVAR_MOUSE_XPOS: u16 = 0x0242;
pub(crate) const VDPVAR_MOUSE_YPOS: u16 = 0x0243;
pub(crate) const VDPVAR_MOUSE_BUTTONS: u16 = 0x0244;
pub(crate) const VDPVAR_MOUSE_WHEEL: u16 = 0x0245;
pub(crate) const VDPVAR_MOUSE_SAMPLERATE: u16 = 0x0246;
pub(crate) const VDPVAR_MOUSE_RESOLUTION: u16 = 0x0247;
pub(crate) const VDPVAR_MOUSE_SCALING: u16 = 0x0248;
pub(crate) const VDPVAR_MOUSE_ACCELERATION: u16 = 0x0249;
pub(crate) const VDPVAR_MOUSE_WHEELACC: u16 = 0x024A;
pub(crate) const VDPVAR_MOUSE_VISIBLE: u16 = 0x024B;
pub(crate) const VDPVAR_MOUSE_XPOS_OS: u16 = 0x0250;
pub(crate) const VDPVAR_MOUSE_YPOS_OS: u16 = 0x0251;
pub(crate) const VDPVAR_MOUSE_DELTAX: u16 = 0x0252;
pub(crate) const VDPVAR_MOUSE_DELTAY: u16 = 0x0253;
pub(crate) const VDPVAR_MOUSE_DELTAX_OS: u16 = 0x0254;
pub(crate) const VDPVAR_MOUSE_DELTAY_OS: u16 = 0x0255;

/// Movement since the last report, as the mouse counts it (Y up, as
/// PS/2), the wheel, and the buttons: bit 0 left, 1 right, 2 middle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseReport {
    pub dx: i16,
    pub dy: i16,
    pub dz: i8,
    pub buttons: u8,
}

/// What the core asks of the mouse ([`Hal::mouse_command`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseCommand {
    /// Start reporting movement. True if there is a mouse to do so.
    Enable,
    /// Stop reporting movement.
    Disable,
    /// Reset the mouse and set it up again, as at power on, keeping
    /// whether it reports movement. True if a mouse answered.
    Reset,
    /// Samples a second, one of [`SAMPLE_RATES`].
    SampleRate(u8),
    /// 0-3: 1, 2, 4 or 8 counts per mm.
    Resolution(u8),
    /// 1 for 1:1, 2 for 2:1.
    Scaling(u8),
}

/// Frames the bytes of a PS/2 mouse's movement packets into
/// [`MouseReport`]s: 3 bytes, or 4 for a mouse with a wheel (an
/// IntelliMouse, ID 3), as vdp-gl's mouse task. A packet that takes more
/// than [`MouseDecoder::PACKET_GAP`] is started again; a first byte
/// without its always-set bit 3 is dropped, to get back in step.
#[derive(Clone, Debug)]
pub struct MouseDecoder {
    packet_len: usize,
    bytes: [u8; 4],
    len: usize,
    last: Option<Instant>,
}

impl MouseDecoder {
    /// Longest gap between a packet's bytes (vdp-gl's
    /// `MAX_TIME_BETWEEN_DATA_US`).
    pub const PACKET_GAP: Duration = Duration::from_millis(500);

    pub fn new(wheel: bool) -> Self {
        Self {
            packet_len: if wheel { 4 } else { 3 },
            bytes: [0; 4],
            len: 0,
            last: None,
        }
    }

    /// Forget a packet partly received (after a lost byte).
    pub fn restart(&mut self) {
        self.len = 0;
    }

    /// Take the next byte, received at `now`; the report, once a packet
    /// is complete.
    pub fn feed(&mut self, byte: u8, now: Instant) -> Option<MouseReport> {
        if self.len > 0
            && self
                .last
                .is_some_and(|t| now.duration_since(t) > Self::PACKET_GAP)
        {
            self.len = 0;
        }

        self.last = Some(now);
        if self.len == 0 && byte & 0x08 == 0 {
            return None;
        }

        self.bytes[self.len] = byte;
        self.len += 1;
        if self.len < self.packet_len {
            return None;
        }

        self.len = 0;
        let b = self.bytes;

        // 9-bit movement, the sign bits in the first byte.
        let axis = |v: u8, sign: u8| {
            if b[0] & sign != 0 {
                (0xFF00 | u16::from(v)) as i16
            } else {
                i16::from(v)
            }
        };

        Some(MouseReport {
            dx: axis(b[1], 0x10),
            dy: axis(b[2], 0x20),
            dz: if self.packet_len == 4 { b[3] as i8 } else { 0 },
            buttons: b[0] & 7,
        })
    }
}

/// vdp-gl's `isqrt`: the integer square root, rounded down.
fn isqrt(x: i32) -> i32 {
    if x < 1 {
        return 0;
    }

    let mut r = f64::from(x).sqrt() as i32;
    while r * r > x {
        r -= 1;
    }

    while (r + 1) * (r + 1) <= x {
        r += 1;
    }

    r
}

/// vdp-gl's acceleration of `distance` (counts) moved in `dt_us`: the
/// distance moved at `v + acc * v * v` for velocity `v`.
fn accelerate(distance: i32, dt_us: i32, acc: i32) -> i32 {
    let vel = distance as f32 / dt_us as f32;
    let new_vel = vel + acc as f32 * vel * vel;

    (new_vel * dt_us as f32) as i32
}

/// The mouse's state: agon-vdp's mouse globals and vdp-gl's `Mouse`
/// status.
#[derive(Debug)]
pub(crate) struct Mouse {
    /// Movement is reported (`VDU 23, 0, &89, 0`).
    pub enabled: bool,
    /// The cursor is shown.
    pub visible: bool,
    /// The selected cursor: 0-255 are system cursors (FabGL's 19, from 0),
    /// others are made from bitmaps.
    pub cursor: u16,
    pub sample_rate: u8,
    pub resolution: u8,
    pub scaling: u8,
    /// What VDP variable `&0249` reads: agon-vdp never updates it.
    pub acceleration_var: u16,
    /// vdp-gl's acceleration factors.
    pub movement_acc: i32,
    pub wheel_acc: i32,
    /// The screen the position is kept in, and the position.
    pub area: (u16, u16),
    pub x: i16,
    pub y: i16,
    pub wheel: i8,
    pub buttons: u8,
    /// When the last movement was applied, for acceleration.
    pub last_move: Option<Instant>,
    /// Cursors made from bitmaps (`VDU 23, 27, &40`), by buffer ID.
    pub cursors: HashMap<u16, MouseCursor>,
    /// The system cursors' pixels, made when first shown.
    system_blocks: Vec<Option<Block>>,
    /// Terminal mode's pointer (`ESC _ H 1`) is up: FabGL's absolute
    /// positioner moves it as the mouse moves.
    pub terminal_pointer: bool,
    /// The terminal turned the mouse on, for its pointer, so turns it off
    /// when it quits.
    pub terminal_enabled: bool,
}

impl Default for Mouse {
    fn default() -> Self {
        Self {
            enabled: false,
            visible: false,
            cursor: MOUSE_DEFAULT_CURSOR,
            sample_rate: MOUSE_DEFAULT_SAMPLERATE,
            resolution: MOUSE_DEFAULT_RESOLUTION,
            scaling: MOUSE_DEFAULT_SCALING,
            acceleration_var: MOUSE_DEFAULT_ACCELERATION,
            movement_acc: i32::from(MOUSE_DEFAULT_ACCELERATION),
            wheel_acc: MOUSE_DEFAULT_WHEELACC as i32,
            area: (0, 0),
            x: 0,
            y: 0,
            wheel: 0,
            buttons: 0,
            last_move: None,
            cursors: HashMap::new(),
            system_blocks: vec![None; SYSTEM_CURSORS.len()],
            terminal_pointer: false,
            terminal_enabled: false,
        }
    }
}

impl Mouse {
    /// Whether `id` is a system cursor (agon-vdp's `isSystemMouseCursor`:
    /// all of `CursorName`'s `uint8_t` range, though FabGL has 19).
    fn is_system_cursor(id: u16) -> bool {
        id <= 255
    }

    /// Whether cursor `id` exists.
    fn cursor_exists(&self, id: u16) -> bool {
        Self::is_system_cursor(id) || self.cursors.contains_key(&id)
    }

    /// vdp-gl's `updateAbsolutePosition`: move by `r`, accelerated if the
    /// last move was less than half a second ago, kept on screen.
    pub fn apply_movement(&mut self, r: &MouseReport, now: Instant) {
        let (mut dx, mut dy, mut dz) = (i32::from(r.dx), i32::from(r.dy), i32::from(r.dz));
        let dt = self.last_move.map(|t| now.duration_since(t).as_micros());
        if let Some(dt) = dt.filter(|&dt| dt < 500_000) {
            let dt = dt as i32;
            if dx != 0 || dy != 0 {
                let distance = isqrt(dx * dx + dy * dy);
                let moved = accelerate(distance, dt, self.movement_acc);
                dx = dx * moved / distance;
                dy = dy * moved / distance;
            }

            if dz != 0 {
                let moved = accelerate(dz.abs(), dt, self.wheel_acc);
                dz = dz * moved / dz.abs();
            }
        }

        let (w, h) = (i32::from(self.area.0), i32::from(self.area.1));
        self.x = (i32::from(self.x) + dx).clamp(0, (w - 1).max(0)) as i16;
        self.y = (i32::from(self.y) - dy).clamp(0, (h - 1).max(0)) as i16;

        self.wheel = dz as i8;
        self.last_move = Some(now);
    }

    /// The hardware sprite showing the cursor, if it is visible and can be
    /// drawn: cursors from bitmaps must be RGBA8888 or RGBA2222, and of
    /// the system cursors only FabGL's 19 exist.
    fn sprite(&mut self) -> Option<HwSprite> {
        if !self.visible {
            return None;
        }

        let (hotspot, width, height, rgba8888, data) = if Self::is_system_cursor(self.cursor) {
            let i = usize::from(self.cursor);
            let c = SYSTEM_CURSORS.get(i)?;
            let block = self.system_blocks[i]
                .get_or_insert_with(|| BlockData::new(c.pixels.to_vec()))
                .clone();
            (c.hotspot, c.width, c.height, false, block)
        } else {
            let c = self.cursors.get(&self.cursor)?;
            let rgba8888 = match c.bitmap.format {
                Format::Rgba8888 => true,
                Format::Rgba2222 => false,
                _ => return None,
            };
            let b = &c.bitmap;
            (c.hotspot, b.width, b.height, rgba8888, b.data.clone())
        };

        Some(HwSprite {
            x: self.x.wrapping_sub(hotspot.0 as i16),
            y: self.y.wrapping_sub(hotspot.1 as i16),
            width,
            height,
            rgba8888,
            xor: false,
            data,
        })
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &89, command, [<args>]`.
    pub(crate) fn vdu_sys_mouse(&mut self) {
        let Some(command) = self.read_byte_t() else {
            return;
        };

        match command {
            MOUSE_ENABLE => {
                let ok = self.enable_mouse();
                debug_log!(
                    self,
                    "vdu_sys_mouse: mouse {}\n\r",
                    if ok { "enabled" } else { "enable failed" }
                );

                // A mouse packet with no movement says it is done.
                self.clear_mouse_deltas();
            }
            MOUSE_DISABLE => {
                self.disable_mouse();
                debug_log!(self, "vdu_sys_mouse: mouse disabled\n\r");
                self.clear_mouse_deltas();
            }
            MOUSE_RESET => {
                debug_log!(self, "vdu_sys_mouse: reset mouse\n\r");
                if self.reset_mouse() {
                    self.show_mouse_cursor();
                }
                self.clear_mouse_deltas();
            }
            MOUSE_SET_CURSOR => {
                let Some(cursor) = self.read_word_t() else {
                    return;
                };

                if self.mouse.enabled {
                    self.set_mouse_cursor(cursor);
                }
                self.clear_mouse_deltas();
            }
            MOUSE_SET_POSITION => {
                let (Some(x), Some(y)) = (self.read_word_t(), self.read_word_t()) else {
                    return;
                };

                self.set_vdp_variable(VDPVAR_MOUSE_XPOS_OS, x);
                self.set_vdp_variable(VDPVAR_MOUSE_YPOS_OS, y);

                self.clear_mouse_deltas();
            }
            MOUSE_SET_AREA => {
                for _ in 0..4 {
                    if self.read_word_t().is_none() {
                        return;
                    }
                }

                // As agon-vdp, which does not implement it.
                debug_log!(self, "vdu_sys_mouse: set area not supported\n\r");
            }
            MOUSE_SET_SAMPLERATE => {
                if let Some(rate) = self.read_byte_t()
                    && self.set_mouse_sample_rate(rate)
                {
                    self.clear_mouse_deltas();
                }
            }
            MOUSE_SET_RESOLUTION => {
                if let Some(resolution) = self.read_byte_t()
                    && self.set_mouse_resolution(resolution as i8)
                {
                    self.clear_mouse_deltas();
                }
            }
            MOUSE_SET_SCALING => {
                if let Some(scaling) = self.read_byte_t()
                    && self.set_mouse_scaling(scaling)
                {
                    self.clear_mouse_deltas();
                }
            }
            MOUSE_SET_ACCELERATION => {
                if let Some(acceleration) = self.read_word_t() {
                    self.set_mouse_acceleration(acceleration);
                }
            }
            MOUSE_SET_WHEELACC => {
                if let Some(acceleration) = self.read_24_t() {
                    self.set_mouse_wheel_acceleration(acceleration);
                }
            }
            _ => {}
        }
    }

    /// Zero the movement VDP variables, which sends MOS a mouse packet.
    fn clear_mouse_deltas(&mut self) {
        self.set_vdp_variable(VDPVAR_MOUSE_DELTAX, 0);
        self.set_vdp_variable(VDPVAR_MOUSE_DELTAY, 0);
    }

    /// agon-vdp's `enableMouse`: report movement and show the cursor, if
    /// there is a mouse.
    pub(crate) fn enable_mouse(&mut self) -> bool {
        if self.mouse.enabled {
            if !self.mouse.visible {
                self.show_mouse_cursor();
            }
            return true;
        }

        self.mouse.enabled = self.hal.mouse_command(MouseCommand::Enable);
        if self.mouse.enabled {
            self.show_mouse_cursor();
        } else {
            self.hide_mouse_cursor();
        }

        self.mouse.enabled
    }

    /// agon-vdp's `disableMouse`.
    pub(crate) fn disable_mouse(&mut self) {
        self.hide_mouse_cursor();
        if self.mouse.enabled {
            self.hal.mouse_command(MouseCommand::Disable);
            self.mouse.enabled = false;
        }
    }

    /// agon-vdp's `resetMouse`: default settings, then reset the mouse.
    /// Whether it answered. Reporting stays as it was.
    fn reset_mouse(&mut self) -> bool {
        self.set_mouse_sample_rate(0);
        self.set_mouse_resolution(-1);
        self.set_mouse_scaling(0);
        self.set_mouse_acceleration(0);
        self.set_mouse_wheel_acceleration(0);
        self.hal.mouse_command(MouseCommand::Reset)
    }

    /// Sample rate, 0 for the default; false if invalid or the mouse did
    /// not take it.
    pub(crate) fn set_mouse_sample_rate(&mut self, rate: u8) -> bool {
        let rate = if rate == 0 {
            MOUSE_DEFAULT_SAMPLERATE
        } else {
            rate
        };

        if !SAMPLE_RATES.contains(&rate) {
            debug_log!(self, "vdu_sys_mouse: invalid sample rate {}\n\r", rate);
            return false;
        }

        let ok = self.hal.mouse_command(MouseCommand::SampleRate(rate));
        if ok {
            self.mouse.sample_rate = rate;
        }

        ok
    }

    /// Resolution 0-3, -1 for the default.
    pub(crate) fn set_mouse_resolution(&mut self, resolution: i8) -> bool {
        let resolution = if resolution == -1 {
            MOUSE_DEFAULT_RESOLUTION as i8
        } else {
            resolution
        };

        if !(0..=3).contains(&resolution) {
            debug_log!(
                self,
                "setMouseResolution: invalid resolution {}\n\r",
                resolution
            );
            return false;
        }

        let resolution = resolution as u8;
        let ok = self.hal.mouse_command(MouseCommand::Resolution(resolution));

        if ok {
            self.mouse.resolution = resolution;
        }

        ok
    }

    /// Scaling 1 (1:1) or 2 (2:1), 0 for the default.
    pub(crate) fn set_mouse_scaling(&mut self, scaling: u8) -> bool {
        let scaling = if scaling == 0 {
            MOUSE_DEFAULT_SCALING
        } else {
            scaling
        };

        if scaling > 2 {
            debug_log!(self, "setMouseScaling: invalid scaling {}\n\r", scaling);
            return false;
        }

        // As agon-vdp: FabGL sends PS/2's set scaling 1:1 (E6), then the
        // scaling as if it were a command, which the mouse refuses. So the
        // mouse is left at 1:1 and the command fails (PLATFORM-VDP-BUGS.md).
        self.hal.mouse_command(MouseCommand::Scaling(1));
        false
    }

    /// Movement acceleration, 0 for the default. As agon-vdp, VDP variable
    /// `&0249` does not follow it, and no packet is sent.
    pub(crate) fn set_mouse_acceleration(&mut self, acceleration: u16) {
        let acceleration = if acceleration == 0 {
            MOUSE_DEFAULT_ACCELERATION
        } else {
            acceleration
        };

        self.mouse.movement_acc = i32::from(acceleration);
    }

    /// Wheel acceleration, 0 for the default. No packet is sent.
    pub(crate) fn set_mouse_wheel_acceleration(&mut self, acceleration: u32) {
        let acceleration = if acceleration == 0 {
            MOUSE_DEFAULT_WHEELACC
        } else {
            acceleration
        };

        self.mouse.wheel_acc = acceleration as i32;
    }

    /// agon-vdp's `showMouseCursor`: show the selected cursor, or hide it
    /// if it does not exist.
    pub(crate) fn show_mouse_cursor(&mut self) {
        if self.mouse.cursor_exists(self.mouse.cursor) {
            self.mouse.visible = true;
            self.sync_hw_sprites();
        } else {
            self.hide_mouse_cursor();
        }
    }

    pub(crate) fn hide_mouse_cursor(&mut self) {
        self.mouse.visible = false;
        self.sync_hw_sprites();
    }

    /// agon-vdp's `setMouseCursor`: select and show cursor `id`, or if it
    /// does not exist hide the cursor, keeping the one selected (65535
    /// hides it this way).
    pub(crate) fn set_mouse_cursor(&mut self, id: u16) {
        if self.mouse.visible && id == self.mouse.cursor {
            return;
        }

        if self.mouse.cursor_exists(id) {
            self.mouse.cursor = id;
            self.show_mouse_cursor();
        } else {
            self.hide_mouse_cursor();
        }
    }

    /// Cursor `id`, made from a bitmap, is gone (agon-vdp's
    /// `clearMouseCursor`): the default cursor replaces it if selected.
    pub(crate) fn clear_mouse_cursor(&mut self, id: u16) {
        if id == self.mouse.cursor {
            self.mouse.cursor = MOUSE_DEFAULT_CURSOR;
            if self.mouse.visible {
                self.show_mouse_cursor();
            }
        }

        if self.mouse.cursors.remove(&id).is_some() {
            self.sync_hw_sprites();
        }
    }

    /// All cursors made from bitmaps are gone (agon-vdp's
    /// `resetMouseCursors`).
    pub(crate) fn reset_mouse_cursors(&mut self) {
        if !Mouse::is_system_cursor(self.mouse.cursor) {
            self.mouse.cursor = MOUSE_DEFAULT_CURSOR;
            if self.mouse.visible {
                self.show_mouse_cursor();
            }
        }

        self.mouse.cursors.clear();
        self.sync_hw_sprites();
    }

    /// The cursor's hardware sprite, drawn over all others.
    pub(crate) fn mouse_cursor_sprite(&mut self) -> Option<HwSprite> {
        self.mouse.sprite()
    }

    /// agon-vdp's `setMousePos`: put the mouse at `(x, y)`, kept on
    /// screen; where it is now.
    fn set_mouse_pos(&mut self, x: u16, y: u16) -> (i16, i16) {
        let (w, h) = self.mouse.area;
        self.mouse.x = x.min(w.saturating_sub(1)) as i16;
        self.mouse.y = y.min(h.saturating_sub(1)) as i16;
        self.sync_hw_sprites();

        (self.mouse.x, self.mouse.y)
    }

    /// After a mode change (agon-vdp's `resetMousePositioner`): a screen of
    /// another size puts the mouse in its middle; buttons and wheel are
    /// cleared.
    pub(crate) fn reset_mouse_positioner(&mut self, width: u16, height: u16) {
        let m = &mut self.mouse;
        if m.area != (width, height) {
            m.area = (width, height);
            m.x = (width >> 1) as i16;
            m.y = (height >> 1) as i16;
        }

        m.wheel = 0;
        m.buttons = 0;

        self.sync_hw_sprites();
    }

    /// The mouse part of agon-vdp's `vdu_mode`, before its mode change
    /// callbacks.
    pub(crate) fn mouse_mode_changed(&mut self) {
        if self.mouse.visible {
            self.show_mouse_cursor();
        }

        let (w, h) = (self.mode.info.width, self.mode.info.height);
        self.reset_mouse_positioner(w, h);

        if self.mouse.visible {
            self.update_mouse_vars(None);
        }
    }

    /// The mouse moved or a button changed (agon-vdp's `mouseMoved` and
    /// what `handleKeyboardAndMouse` does with it): update the position,
    /// the VDP variables, call the mouse callbacks and tell MOS.
    pub(crate) fn handle_mouse_report(&mut self, report: MouseReport) {
        if !self.mouse.enabled {
            return;
        }

        self.mouse.buttons = report.buttons & 7;
        self.mouse.apply_movement(&report, Instant::now());

        self.update_mouse_vars(Some((report.dx, report.dy)));
        self.call_callbacks(CALLBACK_MOUSE);
        self.process_event_queue();
    }

    /// agon-vdp's `updateMouseVars`: the position, buttons, wheel and the
    /// movement (`None` for none) into the VDP variables.
    fn update_mouse_vars(&mut self, delta: Option<(i16, i16)>) {
        let m = &self.mouse;
        let (x, y, buttons, wheel) = (m.x, m.y, m.buttons, m.wheel);

        self.set_vdp_variable(VDPVAR_MOUSE_XPOS, x as u16);
        self.set_vdp_variable(VDPVAR_MOUSE_YPOS, y as u16);
        self.set_vdp_variable(VDPVAR_MOUSE_BUTTONS, u16::from(buttons));
        self.set_vdp_variable(VDPVAR_MOUSE_WHEEL, i16::from(wheel) as u16);

        let (dx, dy) = delta.unwrap_or((0, 0));
        self.set_vdp_variable(VDPVAR_MOUSE_DELTAX, dx as u16);
        self.set_vdp_variable(VDPVAR_MOUSE_DELTAY, dy as u16);
    }

    /// Send MOS the mouse packet: `x; y; buttons, wheel,
    /// deltaX; deltaY;` in the current coordinates, from the VDP
    /// variables after the "sending" callbacks have run.
    pub(crate) fn send_mouse_packet(&mut self) {
        self.call_callbacks(CALLBACK_SENDING_VDPP | u16::from(PACKET_MOUSE));

        let var = |v: &Self, id| v.vdp_variable(id).unwrap_or(0);
        let [xl, xh] = var(self, VDPVAR_MOUSE_XPOS_OS).to_le_bytes();
        let [yl, yh] = var(self, VDPVAR_MOUSE_YPOS_OS).to_le_bytes();
        let buttons = var(self, VDPVAR_MOUSE_BUTTONS) as u8;
        let wheel = var(self, VDPVAR_MOUSE_WHEEL) as u8;

        let [dxl, dxh] = var(self, VDPVAR_MOUSE_DELTAX_OS).to_le_bytes();
        let [dyl, dyh] = var(self, VDPVAR_MOUSE_DELTAY_OS).to_le_bytes();
        let packet = [xl, xh, yl, yh, buttons, wheel, dxl, dxh, dyl, dyh];

        self.write_packet(PACKET_MOUSE, &packet);
    }

    /// Setting a mouse VDP variable (agon-vdp's `setVDPVariable`): what to
    /// store, if anything.
    pub(crate) fn set_mouse_variable(&mut self, id: u16, value: u16) -> Option<u16> {
        let var = |v: &Self, id| v.vdp_variable(id).unwrap_or(0);

        match id {
            VDPVAR_MOUSE_CURSOR => {
                self.set_mouse_cursor(value);
                None
            }
            VDPVAR_MOUSE_ENABLED => {
                if value != 0 {
                    self.enable_mouse();
                    self.queue_event(crate::events::Event::Mouse);
                } else {
                    self.disable_mouse();
                }
                None
            }
            VDPVAR_MOUSE_XPOS | VDPVAR_MOUSE_YPOS => {
                let (x, y) = if id == VDPVAR_MOUSE_XPOS {
                    (value, var(self, VDPVAR_MOUSE_YPOS))
                } else {
                    (var(self, VDPVAR_MOUSE_XPOS), value)
                };

                let (x, y) = self.set_mouse_pos(x, y);
                let os = self.graphics.to_current(x, y);
                self.queue_event(crate::events::Event::Mouse);

                if id == VDPVAR_MOUSE_XPOS {
                    self.variables.insert(VDPVAR_MOUSE_XPOS_OS, os.0 as u16);
                    Some(x as u16)
                } else {
                    self.variables.insert(VDPVAR_MOUSE_YPOS_OS, os.1 as u16);
                    Some(y as u16)
                }
            }
            VDPVAR_MOUSE_BUTTONS | VDPVAR_MOUSE_WHEEL => {
                self.queue_event(crate::events::Event::Mouse);
                Some(value)
            }
            VDPVAR_MOUSE_SAMPLERATE => {
                self.set_mouse_sample_rate(value as u8);
                None
            }
            VDPVAR_MOUSE_RESOLUTION => {
                self.set_mouse_resolution(value as i8);
                None
            }
            VDPVAR_MOUSE_SCALING => {
                self.set_mouse_scaling(value as u8);
                None
            }
            VDPVAR_MOUSE_ACCELERATION => {
                self.set_mouse_acceleration(value);
                None
            }
            VDPVAR_MOUSE_WHEELACC => {
                self.set_mouse_wheel_acceleration(u32::from(value));
                None
            }
            VDPVAR_MOUSE_VISIBLE => {
                if value != 0 {
                    self.show_mouse_cursor();
                } else {
                    self.hide_mouse_cursor();
                }
                None
            }
            VDPVAR_MOUSE_XPOS_OS | VDPVAR_MOUSE_YPOS_OS => {
                let x_axis = id == VDPVAR_MOUSE_XPOS_OS;
                let (ox, oy) = if x_axis {
                    (value, var(self, VDPVAR_MOUSE_YPOS_OS))
                } else {
                    (var(self, VDPVAR_MOUSE_XPOS_OS), value)
                };

                let screen = self.graphics.to_screen(ox as i16, oy as i16);
                let (x, y) = self.set_mouse_pos(screen.0 as u16, screen.1 as u16);
                self.queue_event(crate::events::Event::Mouse);

                // A position kept on screen is given back in OS coordinates.
                let now = self.graphics.to_current(x, y);
                if x_axis {
                    self.variables.insert(VDPVAR_MOUSE_XPOS, x as u16);
                    Some(if screen.0 != x { now.0 as u16 } else { value })
                } else {
                    self.variables.insert(VDPVAR_MOUSE_YPOS, y as u16);
                    Some(if screen.1 != y { now.1 as u16 } else { value })
                }
            }
            VDPVAR_MOUSE_DELTAX => {
                let os = self
                    .graphics
                    .to_current(value as i16, var(self, VDPVAR_MOUSE_DELTAY) as i16);

                self.variables.insert(VDPVAR_MOUSE_DELTAX_OS, os.0 as u16);
                self.queue_event(crate::events::Event::Mouse);

                Some(value)
            }
            VDPVAR_MOUSE_DELTAY => {
                let os = self
                    .graphics
                    .to_current(var(self, VDPVAR_MOUSE_DELTAX) as i16, value as i16);

                self.variables.insert(VDPVAR_MOUSE_DELTAY_OS, os.1 as u16);
                self.queue_event(crate::events::Event::Mouse);

                Some(value)
            }
            VDPVAR_MOUSE_DELTAX_OS => {
                let screen = self
                    .graphics
                    .to_screen(value as i16, var(self, VDPVAR_MOUSE_DELTAY_OS) as i16);

                self.variables.insert(VDPVAR_MOUSE_DELTAX, screen.0 as u16);
                self.queue_event(crate::events::Event::Mouse);

                Some(value)
            }
            VDPVAR_MOUSE_DELTAY_OS => {
                let screen = self
                    .graphics
                    .to_screen(var(self, VDPVAR_MOUSE_DELTAX_OS) as i16, value as i16);

                self.variables.insert(VDPVAR_MOUSE_DELTAY, screen.1 as u16);
                self.queue_event(crate::events::Event::Mouse);

                Some(value)
            }
            _ => Some(value),
        }
    }

    /// Clearing a mouse VDP variable: true if that is all there is to it.
    pub(crate) fn clear_mouse_variable(&mut self, id: u16) -> bool {
        match id {
            VDPVAR_MOUSE_CURSOR => {
                self.set_mouse_cursor(MOUSE_DEFAULT_CURSOR);
                self.hide_mouse_cursor();
            }
            VDPVAR_MOUSE_ENABLED => self.disable_mouse(),
            VDPVAR_MOUSE_VISIBLE => self.hide_mouse_cursor(),
            _ => return false,
        }
        true
    }

    /// The mouse VDP variables that are not stored but read from the mouse.
    pub(crate) fn mouse_variable(&self, id: u16) -> Option<u16> {
        let m = &self.mouse;
        Some(match id {
            VDPVAR_MOUSE_CURSOR => m.cursor,
            VDPVAR_MOUSE_ENABLED => u16::from(m.enabled),
            VDPVAR_MOUSE_SAMPLERATE => u16::from(m.sample_rate),
            VDPVAR_MOUSE_RESOLUTION => u16::from(m.resolution),
            VDPVAR_MOUSE_SCALING => u16::from(m.scaling),
            VDPVAR_MOUSE_ACCELERATION => m.acceleration_var,
            VDPVAR_MOUSE_WHEELACC => m.wheel_acc as u16,
            VDPVAR_MOUSE_VISIBLE => u16::from(m.visible),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isqrt_rounds_down() {
        for x in 0..20_000 {
            let r = isqrt(x);
            assert!(r * r <= x && (r + 1) * (r + 1) > x, "{x}");
        }

        assert_eq!(isqrt(-5), 0);
    }

    #[test]
    fn decoder_frames_packets() {
        let t = Instant::now();
        let mut d = MouseDecoder::new(false);

        assert_eq!(d.feed(0x09, t), None);
        assert_eq!(d.feed(5, t), None);

        assert_eq!(
            d.feed(0xFD, t),
            Some(MouseReport {
                dx: 5,
                dy: 253,
                dz: 0,
                buttons: 1
            })
        );

        // Sign bits: -3 across, -2 up, right button.
        let r = [0x3A, 0xFD, 0xFE].map(|b| d.feed(b, t));
        assert_eq!(
            r[2],
            Some(MouseReport {
                dx: -3,
                dy: -2,
                dz: 0,
                buttons: 2
            })
        );

        // A wheel mouse: the fourth byte.
        let mut d = MouseDecoder::new(true);
        let r = [0x08, 0, 0, 0xFF].map(|b| d.feed(b, t));
        assert_eq!(r[3].map(|r| r.dz), Some(-1));
    }

    #[test]
    fn decoder_gets_back_in_step() {
        let t = Instant::now();
        let mut d = MouseDecoder::new(false);

        // Bytes from the middle of a packet are dropped until one that can
        // start a packet.
        assert_eq!(d.feed(0x05, t), None);
        assert_eq!(d.feed(0x00, t), None);
        assert!([0x08, 1, 2].map(|b| d.feed(b, t))[2].is_some());

        // A packet left unfinished for too long starts again.
        assert_eq!(d.feed(0x08, t), None);
        assert_eq!(d.feed(0x01, t), None);

        let later = t + Duration::from_millis(600);
        assert_eq!(d.feed(0x09, later), None);
        assert_eq!(d.feed(0x07, later), None);
        assert_eq!(d.feed(0x00, later).map(|r| (r.dx, r.buttons)), Some((7, 1)));
    }

    #[test]
    fn movement_and_acceleration() {
        let t = Instant::now();
        let mut m = Mouse {
            area: (640, 480),
            x: 320,
            y: 240,
            ..Mouse::default()
        };

        let r = |dx, dy, dz| MouseReport {
            dx,
            dy,
            dz,
            buttons: 0,
        };

        // The first move, and any after half a second, are not accelerated.
        m.apply_movement(&r(10, 5, 0), t);
        assert_eq!((m.x, m.y), (330, 235));
        m.apply_movement(&r(10, 0, 0), t + Duration::from_millis(600));
        assert_eq!((m.x, m.y), (340, 235));

        // 20 counts in 10ms: v = 0.002 counts/us; v + 180 v^2 = 0.00272,
        // so 27 counts.
        m.apply_movement(&r(20, 0, 0), t + Duration::from_millis(610));
        assert_eq!(m.x, 367);

        // Wheel: 1 in 10ms: v = 0.0001; v + 60000 v^2 = 0.0007, so 7
        // exactly, but in single precision (as vdp-gl) just under: 6.
        m.apply_movement(&r(0, 0, 1), t + Duration::from_millis(620));
        assert_eq!(m.wheel, 6);

        // Kept on screen.
        m.apply_movement(&r(-500, -500, 0), t + Duration::from_secs(2));
        assert_eq!((m.x, m.y), (0, 479));
    }
}
