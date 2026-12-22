//! Keys typed in terminal mode, as the terminal sends them (FabGL's
//! `keyboardReaderTask`, `ANSIDecodeVirtualKey`, `VT52DecodeVirtualKey` and
//! `TermDecodeVirtualKey`).

use super::{TermHost, Terminal};
use crate::keyboard::{KeyItem, vk};

impl Terminal {
    /// A key going down or up.
    pub(crate) fn key<H: TermHost>(&mut self, item: &KeyItem, host: &mut H) {
        // Held back by XOFF: nothing, not even the key's release.
        if self.recv_xoff {
            return;
        }

        if !item.down {
            self.last_pressed_key = vk::NONE;
            return;
        }

        if !self.key_autorepeat && self.last_pressed_key == item.vk {
            return;
        }

        self.last_pressed_key = item.vk;
        let ascii = item.ascii;
        if let Some(info) = self.term_info {
            match info.keys.iter().find(|(k, _)| *k == item.vk) {
                Some((_, s)) => host.send(s),
                None if ascii > 0 => host.send(&[ascii]),
                None => {}
            }
        } else if self.ansi_mode {
            self.ansi_key(item.vk, ascii, host);
        } else {
            self.vt52_key(item.vk, ascii, host);
        }
    }

    fn cursor_key<H: TermHost>(&self, c: u8, host: &mut H) {
        if self.cursor_keys_mode {
            self.send_ss3(host);
        } else {
            self.send_csi(host);
        }
        host.send(&[c]);
    }

    fn keypad_cursor_key<H: TermHost>(&self, app: u8, numeric: &[u8], host: &mut H) {
        if self.keypad_application {
            self.send_ss3(host);
            host.send(&[app]);
        } else {
            self.send_csi(host);
            host.send(numeric);
        }
    }

    fn csi_key<H: TermHost>(&self, s: &[u8], host: &mut H) {
        self.send_csi(host);
        host.send(s);
    }

    fn ansi_key<H: TermHost>(&self, key: u16, ascii: u8, host: &mut H) {
        use vk::*;

        match key {
            UP => self.cursor_key(b'A', host),
            DOWN => self.cursor_key(b'B', host),
            RIGHT => self.cursor_key(b'C', host),
            LEFT => self.cursor_key(b'D', host),
            KP_UP => self.keypad_cursor_key(b'x', b"A", host),
            KP_DOWN => self.keypad_cursor_key(b'r', b"B", host),
            KP_RIGHT => self.keypad_cursor_key(b'v', b"C", host),
            KP_LEFT => self.keypad_cursor_key(b't', b"D", host),
            PAGEUP => self.csi_key(b"5~", host),
            PAGEDOWN => self.csi_key(b"6~", host),
            INSERT => self.csi_key(b"2~", host),
            HOME => self.csi_key(b"1~", host),
            DELETE => self.csi_key(b"3~", host),
            END => self.csi_key(b"4~", host),
            KP_PAGEUP => self.keypad_cursor_key(b'y', b"5~", host),
            KP_PAGEDOWN => self.keypad_cursor_key(b's', b"6~", host),
            KP_INSERT => self.keypad_cursor_key(b'p', b"2~", host),
            KP_HOME => self.keypad_cursor_key(b'w', b"1~", host),
            KP_DELETE => self.keypad_cursor_key(b'n', b"3~", host),
            KP_END => self.keypad_cursor_key(b'q', b"4~", host),
            BACKSPACE => host.send(if self.backarrow_key_mode {
                b"\x08"
            } else {
                b"\x7F"
            }),
            k if (F1..F1 + 4).contains(&k) => {
                self.send_ss3(host);
                host.send(&[b'P' + (k - F1) as u8]);
            }
            k if (F1 + 4..F1 + 12).contains(&k) => {
                const CODES: [&[u8]; 8] = [
                    b"15~", b"17~", b"18~", b"19~", b"20~", b"21~", b"23~", b"24~",
                ];
                self.csi_key(CODES[usize::from(k - F1 - 4)], host);
            }
            _ => match ascii {
                b'\r' if self.new_line_mode => host.send(b"\r\n"),
                0 => {}
                c => host.send(&[c]),
            },
        }
    }

    fn vt52_key<H: TermHost>(&self, key: u16, ascii: u8, host: &mut H) {
        use vk::*;

        let keypad = |app: &'static [u8], numeric: &'static [u8]| {
            if self.keypad_application {
                app
            } else {
                numeric
            }
        };

        let s: &[u8] = match key {
            UP => b"\x1BA",
            DOWN => b"\x1BB",
            RIGHT => b"\x1BC",
            LEFT => b"\x1BD",
            KP_INSERT => keypad(b"\x1B?p", b"0"),
            KP_END => keypad(b"\x1B?q", b"1"),
            KP_DOWN => keypad(b"\x1B?r", b"2"),
            KP_PAGEDOWN => keypad(b"\x1B?s", b"3"),
            KP_LEFT => keypad(b"\x1B?t", b"4"),
            KP_CENTER => keypad(b"\x1B?u", b"5"),
            KP_RIGHT => keypad(b"\x1B?v", b"6"),
            KP_HOME => keypad(b"\x1B?w", b"7"),
            KP_UP => keypad(b"\x1B?x", b"8"),
            KP_PAGEUP => keypad(b"\x1B?y", b"9"),
            k if (KP_0..KP_0 + 10).contains(&k) => {
                const APP: [&[u8]; 10] = [
                    b"\x1B?p", b"\x1B?q", b"\x1B?r", b"\x1B?s", b"\x1B?t", b"\x1B?u", b"\x1B?v",
                    b"\x1B?w", b"\x1B?x", b"\x1B?y",
                ];
                if self.keypad_application {
                    APP[usize::from(k - KP_0)]
                } else {
                    host.send(&[b'0' + (k - KP_0) as u8]);
                    return;
                }
            }
            KP_PERIOD | KP_DELETE => keypad(b"\x1B?n", b"."),
            KP_ENTER => keypad(b"\x1B?M", b"\r"),
            _ => {
                if ascii > 0 {
                    host.send(&[ascii]);
                }
                return;
            }
        };

        host.send(s);
    }
}
