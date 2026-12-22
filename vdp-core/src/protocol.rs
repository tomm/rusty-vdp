//! VDPSerial protocol constants (agon-vdp's `agon.h`).

use std::time::Duration;

/// Timeout for reading the rest of a VDU command (`COMMS_TIMEOUT`).
pub const COMMS_TIMEOUT: Duration = Duration::from_millis(200);

/// Timeout for peeking at the next byte (`FAST_COMMS_TIMEOUT`).
pub const FAST_COMMS_TIMEOUT: Duration = Duration::from_millis(10);

/// VDU 23: system commands (`VDU 23, mode, ...`).
pub const VDU_SYS: u8 = 23;

/// `VDU 23, 0, ...`: video system control.
pub const VDU_SYS_VIDEO: u8 = 0x00;

/// `VDU 23, 0, &80, <byte>`: general poll; the VDP echoes `<byte>` back in a
/// [`PACKET_GP`] packet. MOS uses this to detect the VDP at startup.
pub const VDP_GP: u8 = 0x80;

/// `VDU 23, 0, n` VDP commands (agon-vdp's `VDP_*`).
pub const VDP_CURSOR_VSTART: u8 = 0x0A;
pub const VDP_CURSOR_VEND: u8 = 0x0B;
pub const VDP_KEYCODE: u8 = 0x81;
pub const VDP_CURSOR: u8 = 0x82;
pub const VDP_SCRCHAR: u8 = 0x83;
pub const VDP_SCRPIXEL: u8 = 0x84;
pub const VDP_AUDIO: u8 = 0x85;
pub const VDP_MODE: u8 = 0x86;
pub const VDP_RTC: u8 = 0x87;
pub const VDP_KEYSTATE: u8 = 0x88;
pub const VDP_MOUSE: u8 = 0x89;
pub const VDP_CURSOR_HSTART: u8 = 0x8A;
pub const VDP_CURSOR_HEND: u8 = 0x8B;
pub const VDP_CURSOR_MOVE: u8 = 0x8C;
pub const VDP_UDG: u8 = 0x90;
pub const VDP_UDG_RESET: u8 = 0x91;
pub const VDP_MAP_CHAR_TO_BITMAP: u8 = 0x92;
pub const VDP_SCRCHAR_GRAPHICS: u8 = 0x93;
pub const VDP_READ_COLOUR: u8 = 0x94;
pub const VDP_FONT: u8 = 0x95;
pub const VDP_AFFINE_TRANSFORM: u8 = 0x96;
pub const VDP_CONTROLKEYS: u8 = 0x98;
pub const VDP_CHECKKEY: u8 = 0x99;
pub const VDP_TEMP_PAGED_MODE: u8 = 0x9A;
pub const VDP_BUFFER_PRINT: u8 = 0x9B;
pub const VDP_TEXT_VIEWPORT: u8 = 0x9C;
pub const VDP_GRAPHICS_VIEWPORT: u8 = 0x9D;
pub const VDP_GRAPHICS_ORIGIN: u8 = 0x9E;
pub const VDP_SHIFT_ORIGIN: u8 = 0x9F;
pub const VDP_BUFFERED: u8 = 0xA0;
pub const VDP_UPDATER: u8 = 0xA1;
pub const VDP_LOGICALCOORDS: u8 = 0xC0;
pub const VDP_LEGACYMODES: u8 = 0xC1;
pub const VDP_LAYERS: u8 = 0xC2;
pub const VDP_SWITCHBUFFER: u8 = 0xC3;
pub const VDP_COPPER: u8 = 0xC4;
pub const VDP_CONTEXT: u8 = 0xC8;
pub const VDP_FLUSH_DRAWING_QUEUE: u8 = 0xCA;
pub const VDP_PATTERN_LENGTH: u8 = 0xF2;
pub const VDP_VDPVAR_SET: u8 = 0xF8;
pub const VDP_VDPVAR_CLEAR: u8 = 0xF9;
/// The debug status: a rusty-vdp extension, not in agon-vdp.
pub const VDP_DEBUG: u8 = 0xFD;
pub const VDP_CONSOLEMODE: u8 = 0xFE;
pub const VDP_TERMINALMODE: u8 = 0xFF;

/// Packets sent to MOS are `[code | PACKET_FLAG, len, data...]`.
pub const PACKET_FLAG: u8 = 0x80;

/// General poll response.
pub const PACKET_GP: u8 = 0x00;

/// Key event: `[keycode, modifiers, vk, down]`.
pub const PACKET_KEYCODE: u8 = 0x01;

/// Text cursor position.
pub const PACKET_CURSOR: u8 = 0x02;

/// Pixel / colour read back.
pub const PACKET_SCRPIXEL: u8 = 0x04;

/// Character read from the screen, in reply to `VDU 23, 0, &83` or `&93`.
pub const PACKET_SCRCHAR: u8 = 0x03;

/// Audio command reply: `[channel, status]`.
pub const PACKET_AUDIO: u8 = 0x05;

/// Screen mode information.
pub const PACKET_MODE: u8 = 0x06;

/// The time from the real-time clock (`VDU 23, 0, &87, 0`).
pub const PACKET_RTC: u8 = 0x07;

/// Keyboard repeat rate and LED status.
pub const PACKET_KEYSTATE: u8 = 0x08;

/// Mouse position, buttons, wheel and movement.
pub const PACKET_MOUSE: u8 = 0x09;

/// VDU bytes echoed back to MOS (echo mode, VDP variable `&0110`).
pub const PACKET_ECHO: u8 = 0x0A;

/// Echo mode has ended: the low byte of VDP variable `&0110`.
pub const PACKET_ECHO_END: u8 = 0x0B;

/// Screen mode information sent to MOS in a [`PACKET_MODE`] packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeInfo {
    /// Canvas width in pixels.
    pub width: u16,
    /// Canvas height in pixels.
    pub height: u16,
    /// Viewport width in characters.
    pub cols: u8,
    /// Viewport height in characters.
    pub rows: u8,
    /// Number of colours.
    pub colours: u8,
    /// Video mode number.
    pub mode: u8,
}

impl ModeInfo {
    /// The [`PACKET_MODE`] payload.
    pub fn to_packet(self) -> [u8; 8] {
        let [wl, wh] = self.width.to_le_bytes();
        let [hl, hh] = self.height.to_le_bytes();

        [
            wl,
            wh,
            hl,
            hh,
            self.cols,
            self.rows,
            self.colours,
            self.mode,
        ]
    }
}
