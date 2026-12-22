//! Echo mode (VDP variable `&0110`), as agon-vdp's `VDUStreamProcessor`
//! `pushEcho`/`flushEcho`: the VDU bytes MOS sends are echoed back to it
//! in echo packets, for redirection and spooling.
//!
//! - Each command's bytes are kept as they are read, and sent when the
//!   next command starts, in packets of at most VDP variable `&0102`
//!   bytes (16 if it is 0 or unset).
//! - `VDU 23, 0, ...` (VDP control), `VDU 23, 27, ...` (sprites and
//!   bitmaps) and `VDU 23, 28, ...` (hexload and ymodem) are not echoed:
//!   their bytes read so far are dropped, and the rest are not kept.
//! - Setting `&0110` non-zero turns echo on. Setting it to 0, or clearing
//!   it, turns it off and sends an echo end packet carrying the low byte
//!   of the value it had, if that was not 0.
//! - Commands run from buffers are echoed too, as agon-vdp runs them on
//!   the same stream processor: each sends the command before it.
//! - As agon-vdp, an argument that times out is echoed as `&FF`.

use crate::protocol::{PACKET_ECHO, PACKET_ECHO_END};
use crate::vdu_buffered::CALLBACK_SENDING_VDPP;
use crate::{Hal, RustyVdp};

/// Echo back received data: non-zero on, 0 or cleared off.
pub(crate) const VDPVAR_ECHO: u16 = 0x0110;
/// MOS's buffer size for VDP packets: the most bytes in an echo packet.
const VDPVAR_VDPP_BUFFERSIZE: u16 = 0x0102;
/// Echo packet size when [`VDPVAR_VDPP_BUFFERSIZE`] is 0 or unset.
const DEFAULT_PACKET_SIZE: usize = 16;

#[derive(Default)]
pub(crate) struct Echo {
    /// Echo mode is on.
    enabled: bool,
    /// Bytes read are kept (until the command is found not to be echoed).
    buffering: bool,
    /// The current command's bytes.
    buffer: Vec<u8>,
}

impl<H: Hal> RustyVdp<H> {
    /// Keep a byte of the current command, read from MOS.
    pub(crate) fn push_echo(&mut self, b: u8) {
        if self.echo.buffering {
            self.echo.buffer.push(b);
        }
    }

    /// [`Self::push_echo`] for several bytes.
    pub(crate) fn push_echo_slice(&mut self, bytes: &[u8]) {
        if self.echo.buffering {
            self.echo.buffer.extend_from_slice(bytes);
        }
    }

    /// Don't echo the current command.
    pub(crate) fn clear_echo(&mut self) {
        self.echo.buffering = false;
        self.echo.buffer.clear();
    }

    /// Send the last command's bytes, before the next is read.
    pub(crate) fn flush_echo(&mut self) {
        self.echo.buffering = self.echo.enabled;
        if !self.echo.enabled || self.echo.buffer.is_empty() {
            return;
        }

        // agon-vdp sends packets of up to 65535 bytes with the length's
        // low byte only; rusty-vdp keeps to 255 (PLATFORM-VDP-BUGS.md).
        let size = match self.vdp_variable(VDPVAR_VDPP_BUFFERSIZE).unwrap_or(0) {
            0 => DEFAULT_PACKET_SIZE,
            n => usize::from(n).min(255),
        };

        let buffer = std::mem::take(&mut self.echo.buffer);
        for chunk in buffer.chunks(size) {
            self.call_callbacks(CALLBACK_SENDING_VDPP | u16::from(PACKET_ECHO));
            self.write_packet(PACKET_ECHO, chunk);
        }
    }

    /// Turn echo mode on or off, from VDP variable [`VDPVAR_ECHO`] (before
    /// it takes its new value).
    pub(crate) fn set_echo(&mut self, enabled: bool) {
        self.flush_echo();
        self.echo.enabled = enabled;
        if enabled {
            return;
        }

        self.call_callbacks(CALLBACK_SENDING_VDPP | u16::from(PACKET_ECHO_END));
        let handle = self.vdp_variable(VDPVAR_ECHO).unwrap_or(0);
        if handle != 0 {
            self.write_packet(PACKET_ECHO_END, &[handle as u8]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::PACKET_FLAG;
    use crate::tests::{TestHal, booted_vdp};

    /// Send bytes from MOS and process them all, then return what was
    /// sent back.
    fn send(vdp: &mut RustyVdp<TestHal>, bytes: &[u8]) -> Vec<u8> {
        vdp.hal().vdp_tx.clear();
        vdp.hal().vdp_rx.extend(bytes);

        while !vdp.hal().vdp_rx.is_empty() {
            vdp.process_next();
        }

        std::mem::take(&mut vdp.hal().vdp_tx)
    }

    fn set_var(id: u16, value: u16) -> Vec<u8> {
        let ([il, ih], [vl, vh]) = (id.to_le_bytes(), value.to_le_bytes());
        vec![23, 0, 0xF8, il, ih, vl, vh]
    }

    fn echo_packet(data: &[u8]) -> Vec<u8> {
        let mut p = vec![PACKET_ECHO | PACKET_FLAG, data.len() as u8];
        p.extend_from_slice(data);
        p
    }

    #[test]
    fn echoes_each_command_when_the_next_starts() {
        let mut vdp = booted_vdp(&[]);
        assert!(send(&mut vdp, &set_var(VDPVAR_ECHO, 0x42)).is_empty());

        // Text, then a colour: each sent once the next command starts.
        assert!(send(&mut vdp, b"A").is_empty());
        assert_eq!(send(&mut vdp, &[17, 1]), echo_packet(b"A"));
        assert_eq!(send(&mut vdp, &[12]), echo_packet(&[17, 1]));

        // VDU 23, 0 is not echoed, and turning echo off ends it.
        let off = send(&mut vdp, &set_var(VDPVAR_ECHO, 0));
        let mut want = echo_packet(&[12]);
        want.extend([PACKET_ECHO_END | PACKET_FLAG, 1, 0x42]);
        assert_eq!(off, want);

        assert!(send(&mut vdp, b"B").is_empty());
        assert!(send(&mut vdp, b"C").is_empty());
    }

    #[test]
    fn packets_hold_at_most_the_buffer_size() {
        let mut vdp = booted_vdp(&[]);
        send(&mut vdp, &set_var(VDPVAR_VDPP_BUFFERSIZE, 4));
        send(&mut vdp, &set_var(VDPVAR_ECHO, 1));

        // VDU 25, 4, x; y;: 6 bytes in packets of 4 and 2.
        send(&mut vdp, &[25, 4, 1, 0, 2, 0]);
        let mut want = echo_packet(&[25, 4, 1, 0]);
        want.extend(echo_packet(&[2, 0]));
        assert_eq!(send(&mut vdp, &[7]), want);
    }

    #[test]
    fn sprites_and_vdp_control_are_not_echoed() {
        let mut vdp = booted_vdp(&[]);
        send(&mut vdp, &set_var(VDPVAR_ECHO, 1));

        // VDU 23, 27, 0, 0: select bitmap 0.
        send(&mut vdp, &[23, 27, 0, 0]);

        // VDU 23, 1, 0: cursor off, which is echoed.
        assert!(send(&mut vdp, &[23, 1, 0]).is_empty());
        assert_eq!(send(&mut vdp, &[7]), echo_packet(&[23, 1, 0]));

        // A general poll's own packet, and no echo.
        let poll = send(&mut vdp, &[23, 0, 0x80, 5]);
        assert_eq!(
            poll,
            echo_packet(&[7])
                .into_iter()
                .chain([0x80, 1, 5])
                .collect::<Vec<_>>()
        );

        assert!(send(&mut vdp, &[7]).is_empty());
    }

    #[test]
    fn clearing_the_variable_ends_echo() {
        let mut vdp = booted_vdp(&[]);
        send(&mut vdp, &set_var(VDPVAR_ECHO, 0x1234));
        send(&mut vdp, b"x");

        let [il, ih] = VDPVAR_ECHO.to_le_bytes();
        let mut want = echo_packet(b"x");
        want.extend([PACKET_ECHO_END | PACKET_FLAG, 1, 0x34]);

        assert_eq!(send(&mut vdp, &[23, 0, 0xF9, il, ih]), want);
        assert_eq!(vdp.vdp_variable(VDPVAR_ECHO), None);
        assert!(send(&mut vdp, b"yz").is_empty());
    }

    #[test]
    fn commands_run_from_buffers_are_echoed() {
        let mut vdp = booted_vdp(&[]);
        send(&mut vdp, &set_var(VDPVAR_ECHO, 1));

        // Write "HI" to buffer 1, then call it.
        send(&mut vdp, &[23, 0, 0xA0, 1, 0, 0, 2, 0, b'H', b'I']);
        assert!(send(&mut vdp, &[23, 0, 0xA0, 1, 0, 1]).is_empty());
        assert_eq!(send(&mut vdp, &[7]), echo_packet(b"HI"));
    }

    #[test]
    fn text_is_echoed_as_agon_vdp_gathers_it() {
        let mut vdp = booted_vdp(&[]);
        send(&mut vdp, &set_var(VDPVAR_ECHO, 1));

        // Up to 16 characters at once, as they have all arrived.
        let first = send(&mut vdp, b"ABCDEFGHIJKLMNOPQRS");
        assert_eq!(first, echo_packet(b"ABCDEFGHIJKLMNOP"));

        let window = send(&mut vdp, &[28, 0, 10, 4, 0]);
        assert!(window.starts_with(&echo_packet(b"QRS")));

        // No further than the end of a line, of 5 here; VDU 27's character
        // goes with them.
        let want = [
            echo_packet(&[28, 0, 10, 4, 0]),
            echo_packet(b"ab\x1b\x01cd"),
        ]
        .concat();

        assert_eq!(send(&mut vdp, b"ab\x1b\x01cdefg"), want);
        assert_eq!(send(&mut vdp, &[7]), echo_packet(b"efg"));
    }
}
