//! VDP variables (`VDU 23, 0, &F8, id; value;` sets one, `&F9, id;`
//! clears it), as agon-vdp's `vdp_variables.h`: test flags, values
//! buffered commands can test and read, and views of the VDP's state that
//! can also be set.
//!
//! - `&0200`-`&02FF`, system values: the RTC (`rtc.rs`), free memory, the
//!   keyboard, the context stack, the mouse (`mouse.rs`) and the last key
//!   event, which the keycode packet to MOS is built from.
//! - `&0800`-`&0903`, the keymap: whether each virtual key is down, and
//!   its character.
//! - `&1000`-`&1FFF`, VDU variables (`vdu_variables.rs`).
//!
//! - `&0101`, full duplex: VDPSerial's flow control
//!   ([`crate::Hal::vdp_serial_set_full_duplex`]).
//!
//! - `&0110`, echo mode (`echo.rs`).
//!
//! Others are stored as set.

use crate::echo::VDPVAR_ECHO;
use crate::events::Event;
use crate::keyboard::{Leds, Modifiers, vk, vk_to_ascii};
use crate::mouse::{VDPVAR_MOUSE_CURSOR, VDPVAR_MOUSE_DELTAY_OS};
use crate::protocol::PACKET_KEYCODE;
use crate::vdu_buffered::CALLBACK_SENDING_VDPP;
use crate::{Hal, RustyVdp};

/// Full duplex VDPSerial: set non-zero, MOS's RTS holds the VDP's
/// sending back too; set zero or cleared, half duplex again.
const VDPVAR_FULL_DUPLEX: u16 = 0x0101;
/// Suppress the next VDP packet (then clear this).
pub(crate) const VDPVAR_VDPP_SUPPRESSNEXT: u16 = 0x0103;
/// Free PSRAM in bytes, low and high 16 bits (read only).
const VDPVAR_FREEPSRAM_LOW: u16 = 0x0210;
const VDPVAR_FREEPSRAM_HIGH: u16 = 0x0211;
/// Number of buffers (read only).
const VDPVAR_BUFFERS_USED: u16 = 0x0212;
/// Keyboard layout (MOS region), control keys on, repeat delay and rate.
const VDPVAR_KEYBOARD_LAYOUT: u16 = 0x0220;
const VDPVAR_KEYBOARD_CTRL_KEYS: u16 = 0x0221;
const VDPVAR_KEYBOARD_REP_DELAY: u16 = 0x0222;
const VDPVAR_KEYBOARD_REP_RATE: u16 = 0x0223;
/// Keyboard LEDs: all (bit 0 scroll, 1 caps, 2 num lock), then each.
const VDPVAR_KEYBOARD_LED: u16 = 0x0224;
const VDPVAR_KEYBOARD_LED_NUM: u16 = 0x0225;
const VDPVAR_KEYBOARD_LED_CAPS: u16 = 0x0226;
const VDPVAR_KEYBOARD_LED_SCROLL: u16 = 0x0227;
/// The selected context stack: reading gives its ID, setting selects one.
const VDPVAR_CONTEXT_ID: u16 = 0x0230;
/// The last key event: keycode (ASCII in the high byte), virtual key,
/// down, modifiers (packed, then each of the 8 bits on its own) and the
/// scan code bytes, two to a variable.
pub(crate) const VDPVAR_KEYEVENT_KEYCODE: u16 = 0x0260;
pub(crate) const VDPVAR_KEYEVENT_VK: u16 = 0x0261;
pub(crate) const VDPVAR_KEYEVENT_DOWN: u16 = 0x0262;
pub(crate) const VDPVAR_KEYEVENT_MODIFIERS: u16 = 0x0263;
const VDPVAR_KEYEVENT_CTRL: u16 = 0x0264;
const VDPVAR_KEYEVENT_GUI: u16 = 0x026B;
pub(crate) const VDPVAR_KEYEVENT_SCANCODE1: u16 = 0x026C;
/// Last general poll byte.
pub(crate) const VDPVAR_GENERALPOLL_BYTE: u16 = 0x0280;
/// Last character read from the screen (`VDU 23, 0, &83`, `&93`).
pub(crate) const VDPVAR_LAST_CHARACTER_READ: u16 = 0x0500;
/// Last colour read (`VDU 23, 0, &84`, `&94`) or set (`VDU 19`, `VDU 20`):
/// RGB888 components, logical colour, RGB222 value, and where (32768 if
/// not read from the screen).
pub(crate) const VDPVAR_LAST_COLOUR_RED: u16 = 0x0510;
pub(crate) const VDPVAR_LAST_COLOUR_GREEN: u16 = 0x0511;
pub(crate) const VDPVAR_LAST_COLOUR_BLUE: u16 = 0x0512;
pub(crate) const VDPVAR_LAST_COLOUR_LOGICAL: u16 = 0x0513;
pub(crate) const VDPVAR_LAST_COLOUR_PHYSICAL: u16 = 0x0514;
pub(crate) const VDPVAR_LAST_COLOUR_X: u16 = 0x0515;
pub(crate) const VDPVAR_LAST_COLOUR_Y: u16 = 0x0516;
/// The keymap: one variable for each virtual key.
const VDPVAR_KEYMAP_START: u16 = 0x0800;
const VDPVAR_KEYMAP_END: u16 = VDPVAR_KEYMAP_START + vk::LAST - 1;
/// VDU variables: `id & 0x0FFF` is the VDU variable.
const VDPVAR_VDU_VARIABLES_START: u16 = 0x1000;
const VDPVAR_VDU_VARIABLES_END: u16 = 0x1FFF;
const VDPVAR_VDU_VARIABLES_MASK: u16 = 0x0FFF;

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &F8`.
    pub(crate) fn set_vdp_variable(&mut self, id: u16, value: u16) {
        if (VDPVAR_VDU_VARIABLES_START..=VDPVAR_VDU_VARIABLES_END).contains(&id) {
            self.set_vdu_variable(id & VDPVAR_VDU_VARIABLES_MASK, value);
            return;
        }

        if self.set_rtc_variable(id, value) {
            return;
        }

        let leds = self.keyboard.leds();
        match id {
            VDPVAR_FREEPSRAM_LOW | VDPVAR_FREEPSRAM_HIGH | VDPVAR_BUFFERS_USED => return,
            VDPVAR_KEYBOARD_LAYOUT => {
                self.set_keyboard_layout(value as u8);
                return;
            }
            VDPVAR_KEYBOARD_CTRL_KEYS => {
                self.control_keys = value != 0;
                return;
            }
            VDPVAR_KEYBOARD_REP_DELAY => {
                self.set_keyboard_repeat_and_leds(value, self.kb_repeat.1, 255);
                return;
            }
            VDPVAR_KEYBOARD_REP_RATE => {
                self.set_keyboard_repeat_and_leds(self.kb_repeat.0, value, 255);
                return;
            }
            VDPVAR_KEYBOARD_LED..=VDPVAR_KEYBOARD_LED_SCROLL => {
                let on = value & 1 != 0;
                let leds = match id {
                    VDPVAR_KEYBOARD_LED => Leds::from_agon_bits(value as u8),
                    VDPVAR_KEYBOARD_LED_NUM => Leds { num: on, ..leds },
                    VDPVAR_KEYBOARD_LED_CAPS => Leds { caps: on, ..leds },
                    _ => Leds { scroll: on, ..leds },
                };

                self.keyboard.set_leds(leds);
                self.update_keyboard_state();
                return;
            }
            VDPVAR_CONTEXT_ID => {
                self.select_context(value as u8);
                self.send_mode_information();
                return;
            }
            VDPVAR_MOUSE_CURSOR..=VDPVAR_MOUSE_DELTAY_OS => {
                if let Some(value) = self.set_mouse_variable(id, value) {
                    self.variables.insert(id, value);
                }
                return;
            }
            VDPVAR_KEYEVENT_MODIFIERS => {
                // Each modifier's own variable follows.
                for bit in 0..8 {
                    let on = u16::from(value & (1 << bit) != 0);
                    self.variables.insert(VDPVAR_KEYEVENT_CTRL + bit, on);
                }
            }
            VDPVAR_KEYEVENT_CTRL..=VDPVAR_KEYEVENT_GUI => {
                // And the packed modifiers follow each.
                let bit = 1 << (id - VDPVAR_KEYEVENT_CTRL);
                let m = self.variables.entry(VDPVAR_KEYEVENT_MODIFIERS).or_insert(0);

                if value == 0 {
                    *m &= !bit;
                } else {
                    *m |= bit;
                }
                self.queue_event(Event::Keyboard);
            }
            VDPVAR_KEYEVENT_VK | VDPVAR_KEYEVENT_DOWN => self.queue_event(Event::Keyboard),
            VDPVAR_FULL_DUPLEX => self.hal.vdp_serial_set_full_duplex(value != 0),
            VDPVAR_ECHO => self.set_echo(value != 0),
            VDPVAR_KEYMAP_START..=VDPVAR_KEYMAP_END => return,
            _ => {}
        }

        self.variables.insert(id, value);
    }

    /// `VDU 23, 0, &F9`.
    pub(crate) fn clear_vdp_variable(&mut self, id: u16) {
        if (VDPVAR_KEYEVENT_MODIFIERS..=VDPVAR_KEYEVENT_GUI).contains(&id) {
            // Modifiers read as up.
            self.set_vdp_variable(id, 0);
            return;
        }

        if id == VDPVAR_FULL_DUPLEX {
            self.hal.vdp_serial_set_full_duplex(false);
        }

        if id == VDPVAR_ECHO {
            self.set_echo(false);
        }

        if !self.clear_mouse_variable(id) {
            self.variables.remove(&id);
        }
    }

    /// A VDP variable's value, if it is set.
    pub(crate) fn vdp_variable(&self, id: u16) -> Option<u16> {
        if (VDPVAR_VDU_VARIABLES_START..=VDPVAR_VDU_VARIABLES_END).contains(&id) {
            return self.vdu_variable(id & VDPVAR_VDU_VARIABLES_MASK);
        }

        if let Some(v) = self.rtc_variable(id) {
            return Some(v);
        }

        if let Some(&v) = self.variables.get(&id) {
            return Some(v);
        }

        let leds = self.keyboard.leds();
        let free_psram = || self.hal.free_psram();

        Some(match id {
            VDPVAR_FREEPSRAM_LOW => free_psram() as u16,
            VDPVAR_FREEPSRAM_HIGH => (free_psram() >> 16) as u16,
            VDPVAR_BUFFERS_USED => self.buffers.len() as u16,
            VDPVAR_KEYBOARD_LAYOUT => self.kb_region.into(),
            VDPVAR_KEYBOARD_CTRL_KEYS => self.control_keys.into(),
            VDPVAR_KEYBOARD_REP_DELAY => self.kb_repeat.0,
            VDPVAR_KEYBOARD_REP_RATE => self.kb_repeat.1,
            VDPVAR_KEYBOARD_LED => leds.agon_bits().into(),
            VDPVAR_KEYBOARD_LED_NUM => leds.num.into(),
            VDPVAR_KEYBOARD_LED_CAPS => leds.caps.into(),
            VDPVAR_KEYBOARD_LED_SCROLL => leds.scroll.into(),
            VDPVAR_CONTEXT_ID => self.contexts.id().into(),
            VDPVAR_KEYMAP_START..=VDPVAR_KEYMAP_END => {
                // Down in the low byte; the character the key types with
                // no Ctrl, Shift or Scroll Lock (code page 1252) in the high.
                let key = id - VDPVAR_KEYMAP_START;
                let down = u16::from(self.keyboard.is_down(key));
                let ascii = vk_to_ascii(key, Modifiers::default(), 1252);
                down | u16::from(ascii) << 8
            }
            _ => return self.mouse_variable(id),
        })
    }

    pub(crate) fn is_vdp_variable_set(&self, id: u16) -> bool {
        self.vdp_variable(id).is_some()
    }

    /// The last key event into its VDP variables (agon-vdp's
    /// `handleKeyboardAndMouse`): queues a keycode packet.
    pub(crate) fn set_key_event_variables(&mut self, keycode: u8, item: &crate::keyboard::KeyItem) {
        let ascii = u16::from(item.ascii) << 8;
        self.set_vdp_variable(VDPVAR_KEYEVENT_KEYCODE, u16::from(keycode) | ascii);
        self.set_vdp_variable(VDPVAR_KEYEVENT_VK, item.vk);
        self.set_vdp_variable(VDPVAR_KEYEVENT_DOWN, item.down.into());
        self.set_vdp_variable(VDPVAR_KEYEVENT_MODIFIERS, item.modifiers.bits().into());

        for (i, &pair) in item.scancode.as_chunks::<2>().0.iter().enumerate() {
            let v = u16::from_le_bytes(pair);
            self.set_vdp_variable(VDPVAR_KEYEVENT_SCANCODE1 + i as u16, v);
        }
    }

    /// Send MOS the keycode packet: `keycode, modifiers, vk, down`, from
    /// the key event variables after the "sending" callbacks have run.
    pub(crate) fn send_keyboard_packet(&mut self) {
        self.call_callbacks(CALLBACK_SENDING_VDPP | u16::from(PACKET_KEYCODE));

        let var = |v: &Self, id| v.vdp_variable(id).unwrap_or(0) as u8;
        let packet = [
            var(self, VDPVAR_KEYEVENT_KEYCODE),
            var(self, VDPVAR_KEYEVENT_MODIFIERS),
            var(self, VDPVAR_KEYEVENT_VK),
            var(self, VDPVAR_KEYEVENT_DOWN),
        ];

        self.write_packet(PACKET_KEYCODE, &packet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::KeyEvent;
    use crate::tests::booted_vdp;

    fn set(vdp: &mut RustyVdp<crate::tests::TestHal>, id: u16, value: u16) {
        let ([il, ih], [vl, vh]) = (id.to_le_bytes(), value.to_le_bytes());
        vdp.write_vdu(&[23, 0, 0xF8, il, ih, vl, vh]);
    }

    fn key(vdp: &mut RustyVdp<crate::tests::TestHal>, ev: KeyEvent) {
        vdp.hal().keys.push_back(ev);
        vdp.process_next();
    }

    #[test]
    fn full_duplex_switches_flow_control() {
        let mut vdp = booted_vdp(&[]);
        set(&mut vdp, VDPVAR_FULL_DUPLEX, 1);
        assert_eq!(vdp.vdp_variable(VDPVAR_FULL_DUPLEX), Some(1));

        set(&mut vdp, VDPVAR_FULL_DUPLEX, 0);
        assert_eq!(vdp.vdp_variable(VDPVAR_FULL_DUPLEX), Some(0));

        set(&mut vdp, VDPVAR_FULL_DUPLEX, 0x100);
        let [il, ih] = VDPVAR_FULL_DUPLEX.to_le_bytes();
        vdp.write_vdu(&[23, 0, 0xF9, il, ih]);
        assert_eq!(vdp.vdp_variable(VDPVAR_FULL_DUPLEX), None);
        assert_eq!(vdp.hal().full_duplex, [true, false, true, false]);
    }

    #[test]
    fn key_events_and_keymap() {
        let mut vdp = booted_vdp(&[]);
        let a = vk::lower(b'a');

        key(&mut vdp, KeyEvent::down(0x1C));
        let ascii = u16::from(b'a');

        assert_eq!(
            vdp.vdp_variable(VDPVAR_KEYEVENT_KEYCODE),
            Some(ascii | ascii << 8)
        );
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_VK), Some(a));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_DOWN), Some(1));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_SCANCODE1), Some(0x001C));
        assert_eq!(
            vdp.vdp_variable(VDPVAR_KEYMAP_START + a),
            Some(1 | ascii << 8)
        );

        key(&mut vdp, KeyEvent::up(0x1C));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_DOWN), Some(0));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_SCANCODE1), Some(0x1CF0));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_SCANCODE1 + 1), Some(0));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYMAP_START + a), Some(ascii << 8));

        // An extended key; the bytes of a longer earlier code stay.
        key(&mut vdp, KeyEvent::up(0xE06B));
        key(&mut vdp, KeyEvent::down(0x1C));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_SCANCODE1), Some(0x001C));
        assert_eq!(
            vdp.vdp_variable(VDPVAR_KEYEVENT_SCANCODE1 + 1),
            Some(0x006B)
        );

        // Keymap entries cannot be set.
        set(&mut vdp, VDPVAR_KEYMAP_START + a, 0);
        assert_eq!(
            vdp.vdp_variable(VDPVAR_KEYMAP_START + a),
            Some(1 | ascii << 8)
        );
    }

    #[test]
    fn setting_key_event_variables_sends_a_keycode_packet() {
        let mut vdp = booted_vdp(&[]);
        set(&mut vdp, VDPVAR_KEYEVENT_KEYCODE, u16::from(b'x'));
        assert!(vdp.hal().vdp_tx.is_empty());

        set(&mut vdp, VDPVAR_KEYEVENT_MODIFIERS, 0b10);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_CTRL + 1), Some(1));
        set(&mut vdp, VDPVAR_KEYEVENT_VK, 0x1234);
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, b'x', 0b10, 0x34, 0]);
        vdp.hal().vdp_tx.clear();

        // Each modifier on its own: the packed ones follow.
        set(&mut vdp, VDPVAR_KEYEVENT_CTRL, 1);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_MODIFIERS), Some(0b11));
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, b'x', 0b11, 0x34, 0]);

        vdp.write_vdu(&[23, 0, 0xF9, 0x63, 2]);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_MODIFIERS), Some(0));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYEVENT_CTRL + 1), Some(0));
    }

    #[test]
    fn system_variables() {
        let mut vdp = booted_vdp(&[]);
        assert_eq!(vdp.vdp_variable(VDPVAR_FREEPSRAM_LOW), Some(0));
        assert_eq!(vdp.vdp_variable(VDPVAR_FREEPSRAM_HIGH), Some(64));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_LAYOUT), Some(0));

        set(&mut vdp, VDPVAR_KEYBOARD_LAYOUT, 2);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_LAYOUT), Some(2));
        set(&mut vdp, VDPVAR_KEYBOARD_LAYOUT, 200);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_LAYOUT), Some(0));

        set(&mut vdp, VDPVAR_KEYBOARD_CTRL_KEYS, 0);
        assert!(!vdp.control_keys);

        set(&mut vdp, VDPVAR_KEYBOARD_REP_DELAY, 750);
        set(&mut vdp, VDPVAR_KEYBOARD_REP_RATE, 2);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_REP_DELAY), Some(750));
        assert_eq!(
            vdp.vdp_variable(VDPVAR_KEYBOARD_REP_RATE),
            Some(vdp.kb_repeat.1)
        );

        set(&mut vdp, VDPVAR_KEYBOARD_LED_CAPS, 1);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_LED), Some(0b010));
        set(&mut vdp, VDPVAR_KEYBOARD_LED, 0b101);
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_LED_NUM), Some(1));
        assert_eq!(vdp.vdp_variable(VDPVAR_KEYBOARD_LED_CAPS), Some(0));
        assert!(vdp.hal().keyboard_states.last().unwrap().leds.scroll);
    }

    #[test]
    fn palette_commands_set_the_last_colour() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[19, 3, 0x30, 0, 0, 0]);
        let last = |vdp: &RustyVdp<_>| {
            (VDPVAR_LAST_COLOUR_RED..=VDPVAR_LAST_COLOUR_Y)
                .map(|id| vdp.vdp_variable(id).unwrap())
                .collect::<Vec<_>>()
        };

        assert_eq!(last(&vdp), [255, 0, 0, 3, 0x30, 32768, 32768]);

        vdp.write_vdu(&[20]);
        assert_eq!(last(&vdp), [0, 0, 0, 255, 255, 32768, 32768]);
    }
}
