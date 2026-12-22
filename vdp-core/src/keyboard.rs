//! Keyboard: PS/2 scan codes to the key events MOS receives.
//!
//! The HALs deliver [`KeyEvent`]s: PS/2 scan code set 2 make codes with
//! up/down, extended keys carrying the `E0` prefix in the high byte. The
//! Agon HAL frames them from the keyboard's byte stream with
//! [`Ps2Decoder`]; the host HAL gets them from its connector.
//!
//! [`Keyboard`] turns them into virtual keys and ASCII as agon-vdp does: it
//! is a port of FabGL's keyboard driver (`keyboard.cpp`, `codepages.cpp`),
//! with its layouts' tables generated from `kbdlayouts.cpp`
//! (`layouts.rs`). The virtual key numbers, the modifier byte and the
//! ASCII rules are part of the MOS protocol.

use std::cell::Cell;

/// A key going down or up: a PS/2 set 2 make code, `0xE0xx` for extended
/// keys. Pause, which has no make code, is [`KeyEvent::PAUSE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub scancode: u16,
    pub down: bool,
}

impl KeyEvent {
    /// Pause (as fab-agon-emulator: the set 2 sequence is `E1 14 77 E1 F0
    /// 14 F0 77`, sent on press only).
    pub const PAUSE: u16 = 0x62;

    pub const fn down(scancode: u16) -> Self {
        Self {
            scancode,
            down: true,
        }
    }

    pub const fn up(scancode: u16) -> Self {
        Self {
            scancode,
            down: false,
        }
    }
}

/// Input to the VDP: a byte from MOS over VDPSerial, a key event or a
/// mouse report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Serial(u8),
    Key(KeyEvent),
    Mouse(crate::mouse::MouseReport),
}

/// Keyboard lock LEDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Leds {
    pub num: bool,
    pub caps: bool,
    pub scroll: bool,
}

impl Leds {
    /// As MOS packs them (`VDU 23, 0, &88` and its reply): bit 0 scroll,
    /// bit 1 caps, bit 2 num lock.
    pub fn from_agon_bits(b: u8) -> Self {
        Self {
            scroll: b & 1 != 0,
            caps: b & 2 != 0,
            num: b & 4 != 0,
        }
    }

    pub fn agon_bits(self) -> u8 {
        u8::from(self.scroll) | u8::from(self.caps) << 1 | u8::from(self.num) << 2
    }

    /// The argument of the PS/2 "set LEDs" command (`ED`): bit 0 scroll,
    /// bit 1 num, bit 2 caps lock.
    pub fn ps2_bits(self) -> u8 {
        u8::from(self.scroll) | u8::from(self.num) << 1 | u8::from(self.caps) << 2
    }
}

/// What the keyboard itself should be doing: typematic repeat and LEDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardState {
    /// Delay before a held key repeats, in ms.
    pub delay_ms: u16,
    /// Time between repeats, in ms.
    pub rate_ms: u16,
    pub leds: Leds,
}

impl Default for KeyboardState {
    /// agon-vdp's defaults.
    fn default() -> Self {
        Self {
            delay_ms: 500,
            rate_ms: 100,
            leds: Leds::default(),
        }
    }
}

impl KeyboardState {
    /// The argument of the PS/2 "set typematic rate/delay" command (`F3`):
    /// bits 5-6 delay (250ms steps from 250ms), bits 0-4 the rate code
    /// whose period, `(8 + A) * 2^B / 240` s (A = bits 0-2, B = bits 3-4),
    /// is nearest to `rate_ms`.
    pub fn ps2_typematic(self) -> u8 {
        let delay = (self.delay_ms.clamp(250, 1000) / 250 - 1) as u8;

        let period_us = |c: u8| (8 + u32::from(c & 7)) * (1 << ((c >> 3) & 3)) * 1_000_000 / 240;
        let want = u32::from(self.rate_ms) * 1000;
        let rate = (0..32u8)
            .min_by_key(|&c| period_us(c).abs_diff(want))
            .unwrap_or(0);

        delay << 5 | rate
    }
}

/// PS/2 keyboard bytes that are replies, not scan codes.
pub const PS2_ACK: u8 = 0xFA;
pub const PS2_BAT_OK: u8 = 0xAA;
pub const PS2_ECHO: u8 = 0xEE;
pub const PS2_RESEND: u8 = 0xFE;

/// Frames a PS/2 set 2 byte stream into [`KeyEvent`]s.
#[derive(Clone, Debug, Default)]
pub struct Ps2Decoder {
    extended: bool,
    release: bool,
    /// Bytes of the Pause sequence still expected.
    pause_left: u8,
}

impl Ps2Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one byte from the keyboard; a complete key event, if any.
    pub fn feed(&mut self, b: u8) -> Option<KeyEvent> {
        if self.pause_left > 0 {
            self.pause_left -= 1;
            return (self.pause_left == 0).then_some(KeyEvent::down(KeyEvent::PAUSE));
        }

        match b {
            0xE0 => self.extended = true,
            0xF0 => self.release = true,
            0xE1 => self.pause_left = 7,
            // Replies and errors.
            0x00 | 0xFF | PS2_ACK | PS2_BAT_OK | PS2_ECHO | PS2_RESEND | 0xFC => {}
            code => {
                let scancode = if self.extended {
                    0xE000 | u16::from(code)
                } else {
                    u16::from(code)
                };

                let down = !self.release;
                self.extended = false;
                self.release = false;

                return Some(KeyEvent { scancode, down });
            }
        }
        None
    }
}

/// Virtual key codes, as MOS receives them (FabGL's `VirtualKey`).
#[allow(missing_docs)]
pub mod vk {
    pub const NONE: u16 = 0;
    pub const SPACE: u16 = 1;
    pub const N0: u16 = 2; // VK_0 .. VK_9 = 2 .. 11
    pub const KP_0: u16 = 12; // VK_KP_0 .. VK_KP_9 = 12 .. 21
    pub const LOWER_A: u16 = 22; // VK_a .. VK_z = 22 .. 47
    pub const UPPER_A: u16 = 48; // VK_A .. VK_Z = 48 .. 73
    pub const GRAVEACCENT: u16 = 74;
    pub const QUOTE: u16 = 76;
    pub const QUOTEDBL: u16 = 77;
    pub const EQUALS: u16 = 78;
    pub const MINUS: u16 = 79;
    pub const KP_MINUS: u16 = 80;
    pub const PLUS: u16 = 81;
    pub const KP_PLUS: u16 = 82;
    pub const KP_MULTIPLY: u16 = 83;
    pub const ASTERISK: u16 = 84;
    pub const BACKSLASH: u16 = 85;
    pub const KP_DIVIDE: u16 = 86;
    pub const SLASH: u16 = 87;
    pub const KP_PERIOD: u16 = 88;
    pub const PERIOD: u16 = 89;
    pub const COLON: u16 = 90;
    pub const COMMA: u16 = 91;
    pub const SEMICOLON: u16 = 92;
    pub const AMPERSAND: u16 = 93;
    pub const VERTICALBAR: u16 = 94;
    pub const HASH: u16 = 95;
    pub const AT: u16 = 96;
    pub const CARET: u16 = 97;
    pub const DOLLAR: u16 = 98;
    pub const POUND: u16 = 99;
    pub const PERCENT: u16 = 101;
    pub const EXCLAIM: u16 = 102;
    pub const QUESTION: u16 = 103;
    pub const LEFTBRACE: u16 = 104;
    pub const RIGHTBRACE: u16 = 105;
    pub const LEFTBRACKET: u16 = 106;
    pub const RIGHTBRACKET: u16 = 107;
    pub const LEFTPAREN: u16 = 108;
    pub const RIGHTPAREN: u16 = 109;
    pub const LESS: u16 = 110;
    pub const GREATER: u16 = 111;
    pub const UNDERSCORE: u16 = 112;
    pub const TILDE: u16 = 115;
    pub const NEGATION: u16 = 116;
    pub const LSHIFT: u16 = 117;
    pub const RSHIFT: u16 = 118;
    pub const LALT: u16 = 119;
    pub const RALT: u16 = 120;
    pub const LCTRL: u16 = 121;
    pub const RCTRL: u16 = 122;
    pub const LGUI: u16 = 123;
    pub const RGUI: u16 = 124;
    pub const ESCAPE: u16 = 125;
    pub const PRINTSCREEN: u16 = 126;
    pub const INSERT: u16 = 128;
    pub const KP_INSERT: u16 = 129;
    pub const DELETE: u16 = 130;
    pub const KP_DELETE: u16 = 131;
    pub const BACKSPACE: u16 = 132;
    pub const HOME: u16 = 133;
    pub const KP_HOME: u16 = 134;
    pub const END: u16 = 135;
    pub const KP_END: u16 = 136;
    pub const PAUSE: u16 = 137;
    pub const BREAK: u16 = 138;
    pub const SCROLLLOCK: u16 = 139;
    pub const NUMLOCK: u16 = 140;
    pub const CAPSLOCK: u16 = 141;
    pub const TAB: u16 = 142;
    pub const RETURN: u16 = 143;
    pub const KP_ENTER: u16 = 144;
    pub const APPLICATION: u16 = 145;
    pub const PAGEUP: u16 = 146;
    pub const KP_PAGEUP: u16 = 147;
    pub const PAGEDOWN: u16 = 148;
    pub const KP_PAGEDOWN: u16 = 149;
    pub const UP: u16 = 150;
    pub const KP_UP: u16 = 151;
    pub const DOWN: u16 = 152;
    pub const KP_DOWN: u16 = 153;
    pub const LEFT: u16 = 154;
    pub const KP_LEFT: u16 = 155;
    pub const RIGHT: u16 = 156;
    pub const KP_RIGHT: u16 = 157;
    pub const KP_CENTER: u16 = 158;
    pub const F1: u16 = 159; // VK_F1 .. VK_F12 = 159 .. 170

    pub const SYSREQ: u16 = 127;
    pub const ASCII: u16 = 259; // From Alt and keypad digits.
    /// The number of virtual keys.
    pub const LAST: u16 = 260;

    pub const fn digit(d: u8) -> u16 {
        N0 + d as u16
    }
    pub const fn lower(c: u8) -> u16 {
        LOWER_A + (c - b'a') as u16
    }
    pub const fn upper(c: u8) -> u16 {
        UPPER_A + (c - b'A') as u16
    }
    pub const fn f(n: u8) -> u16 {
        F1 + n as u16 - 1
    }
}

// Generated: scripts/gen_keyboard_layouts.py.
#[rustfmt::skip]
mod layouts;

/// A keyboard layout (FabGL's `KeyboardLayout`). Each list is as far as
/// FabGL reads it.
#[derive(Debug)]
pub struct LayoutDef {
    pub name: &'static str,
    pub desc: &'static str,
    /// Looked in when this layout has no entry.
    pub inherited: Option<&'static LayoutDef>,
    /// Scan code to virtual key.
    pub scancodes: &'static [(u8, u16)],
    /// Extended (`E0`) scan code to virtual key.
    pub ex_scancodes: &'static [(u8, u16)],
    /// Keys typed with other keys and modifiers.
    pub alternates: &'static [AltKey],
    /// Keys that change the next key typed.
    pub dead_keys: &'static [u16],
    /// What a dead key followed by a key types.
    pub dead_key_vks: &'static [DeadKey],
}

/// `vk` is typed by `req` with exactly these modifiers held (FabGL's
/// `AltVirtualKeyDef`).
#[derive(Debug)]
pub struct AltKey {
    pub req: u16,
    pub ctrl: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub shift: bool,
    pub vk: u16,
}

/// `vk` is typed by `req` after dead key `dead` (FabGL's
/// `DeadKeyVirtualKeyDef`).
#[derive(Debug)]
pub struct DeadKey {
    pub dead: u16,
    pub req: u16,
    pub vk: u16,
}

impl LayoutDef {
    /// agon-vdp's `setKeyboardLayout`: the layout for a MOS region number,
    /// UK for any it does not know.
    pub fn from_region(region: u8) -> &'static LayoutDef {
        layouts::REGIONS
            .get(usize::from(region))
            .copied()
            .unwrap_or(&layouts::UK)
    }
}

impl PartialEq for LayoutDef {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self, other)
    }
}

/// Modifier and lock state, as packed in keycode packets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
    pub scroll_lock: bool,
    pub gui: bool,
}

impl Modifiers {
    /// agon-vdp's `packKeyboardModifiers`.
    pub fn bits(self) -> u8 {
        u8::from(self.ctrl)
            | u8::from(self.shift) << 1
            | u8::from(self.lalt) << 2
            | u8::from(self.ralt) << 3
            | u8::from(self.caps_lock) << 4
            | u8::from(self.num_lock) << 5
            | u8::from(self.scroll_lock) << 6
            | u8::from(self.gui) << 7
    }
}

/// A decoded key event (FabGL's `VirtualKeyItem`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyItem {
    /// The virtual key; MOS is sent its low byte.
    pub vk: u16,
    pub down: bool,
    /// ASCII (code page 1252), 0 if none.
    pub ascii: u8,
    /// Modifiers as they were before this event.
    pub modifiers: Modifiers,
    /// The PS/2 set 2 bytes the key sent, ended by a 0 if fewer than 8
    /// (vdp-gl's `VirtualKeyItem::scancode`). Bytes after the 0 are those
    /// of an earlier, longer scan code, as vdp-gl reuses the item; keys
    /// not from the keyboard start with 0.
    pub scancode: [u8; 8],
}

/// The character `key` types with `m` held, in code page `codepage` (437,
/// or 1252): FabGL's `virtualKeyToASCII`. 0 if none.
pub fn vk_to_ascii(key: u16, m: Modifiers, codepage: u16) -> u8 {
    use vk::*;
    let letter = |k: u16| {
        if (LOWER_A..LOWER_A + 26).contains(&k) {
            Some((k - LOWER_A) as u8)
        } else if (UPPER_A..UPPER_A + 26).contains(&k) {
            Some((k - UPPER_A) as u8)
        } else {
            None
        }
    };

    if m.ctrl {
        return match key {
            SPACE => 0x00,
            BACKSPACE | DELETE | KP_DELETE => 0x7F,
            RETURN | KP_ENTER => 0x0A,
            ESCAPE | LEFTBRACKET => 0x1B,
            k if k == digit(2) => 0x00,
            k if k == digit(6) => 0x1E,
            MINUS | QUESTION => 0x1F,
            BACKSLASH => 0x1C,
            RIGHTBRACKET => 0x1D,
            TILDE => 0x1E,
            k => letter(k).map_or(0, |i| i + 1),
        };
    }

    match key {
        BACKSPACE => 0x08,
        RETURN | KP_ENTER => 0x0D,
        TAB if !m.shift => 0x09,
        ESCAPE => 0x1B,
        SCROLLLOCK => {
            if m.scroll_lock {
                0x13
            } else {
                0x11
            }
        }
        k if (N0..N0 + 10).contains(&k) => b'0' + (k - N0) as u8,
        k if (KP_0..KP_0 + 10).contains(&k) => b'0' + (k - KP_0) as u8,
        k if (LOWER_A..LOWER_A + 26).contains(&k) => b'a' + (k - LOWER_A) as u8,
        k if (UPPER_A..UPPER_A + 26).contains(&k) => b'A' + (k - UPPER_A) as u8,
        SPACE => b' ',
        QUOTE => b'\'',
        QUOTEDBL => b'"',
        EQUALS => b'=',
        MINUS | KP_MINUS => b'-',
        PLUS | KP_PLUS => b'+',
        KP_MULTIPLY | ASTERISK => b'*',
        KP_DIVIDE | SLASH => b'/',
        KP_PERIOD | PERIOD => b'.',
        COLON => b':',
        COMMA => b',',
        SEMICOLON => b';',
        AMPERSAND => b'&',
        VERTICALBAR => b'|',
        HASH => b'#',
        AT => b'@',
        CARET => b'^',
        DOLLAR => b'$',
        GRAVEACCENT => b'`',
        PERCENT => b'%',
        EXCLAIM => b'!',
        LEFTBRACE => b'{',
        RIGHTBRACE => b'}',
        LEFTPAREN => b'(',
        RIGHTPAREN => b')',
        LESS => b'<',
        GREATER => b'>',
        UNDERSCORE => b'_',
        BACKSLASH => b'\\',
        QUESTION => b'?',
        LEFTBRACKET => b'[',
        RIGHTBRACKET => b']',
        TILDE => b'~',
        // The rest from the code page's table.
        k => {
            let table = if codepage == 1252 {
                layouts::CP1252
            } else {
                layouts::CP437
            };
            table.iter().find(|&&(v, _)| v == k).map_or(0, |&(_, c)| c)
        }
    }
}

/// Keyboard state: layout, modifiers, locks and which keys are down
/// (FabGL's `Keyboard`).
#[derive(Clone, Debug)]
pub struct Keyboard {
    pub layout: &'static LayoutDef,
    pub modifiers: Modifiers,
    /// Which virtual keys are down, as last reported (FabGL's `m_VKMap`).
    /// Cells, as asking about Pause releases it.
    down: [Cell<bool>; vk::LAST as usize],
    /// The dead key typed last, if any (`m_lastDeadKey`).
    last_dead_key: u16,
    /// The number typed so far with left Alt and the keypad (FabGL's
    /// `ALTNUMValue`), 0 if none.
    alt_num: u8,
    /// The code page of the characters keys type: 1252, or 437 once
    /// terminal mode has loaded a font of that code page (FabGL sets the
    /// keyboard's to the terminal font's, and agon-vdp never sets it back:
    /// PLATFORM-VDP-BUGS.md).
    pub codepage: u16,
    /// The scan code bytes of the last key event (see
    /// [`KeyItem::scancode`]).
    scancode: [u8; 8],
}

impl Default for Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Keyboard {
    pub fn new() -> Self {
        Self {
            layout: LayoutDef::from_region(0),
            modifiers: Modifiers::default(),
            down: std::array::from_fn(|_| Cell::new(false)),
            last_dead_key: vk::NONE,
            alt_num: 0,
            codepage: 1252,
            scancode: [0; 8],
        }
    }

    /// FabGL's `isVKDown`. Pause never goes up (it has no break code), so
    /// it reads as up once it has been asked about.
    pub fn is_down(&self, key: u16) -> bool {
        let Some(down) = self.down.get(usize::from(key)) else {
            return false;
        };

        let r = down.get();
        if key == vk::PAUSE {
            down.set(false);
        }

        r
    }

    pub fn leds(&self) -> Leds {
        Leds {
            num: self.modifiers.num_lock,
            caps: self.modifiers.caps_lock,
            scroll: self.modifiers.scroll_lock,
        }
    }

    pub fn set_leds(&mut self, leds: Leds) {
        self.modifiers.num_lock = leds.num;
        self.modifiers.caps_lock = leds.caps;
        self.modifiers.scroll_lock = leds.scroll;
    }

    /// Decode a key event into the key events it makes (FabGL's
    /// `SCodeToVKConverterTask`): none, one, or (left Alt released after
    /// typing a number on the keypad) Alt going up then the character
    /// going down and up, as [`vk::ASCII`].
    pub fn decode(&mut self, ev: KeyEvent) -> Vec<KeyItem> {
        let mut out = Vec::new();
        let Some(mut item) = self.virtual_key(ev) else {
            return out;
        };

        let is_alt = matches!(item.vk, vk::LALT | vk::RALT);
        if !is_alt && self.modifiers.lalt {
            // Left Alt is down: a keypad digit adds to the number.
            match keypad_digit(item.vk) {
                Some(n) => {
                    if item.down {
                        self.alt_num = self.alt_num.wrapping_mul(10).wrapping_add(n);
                    }
                }
                None => {
                    self.alt_num = 0;
                    self.post(item, &mut out);
                }
            }
        } else if self.alt_num > 0 && is_alt && !item.down {
            self.post(item, &mut out);
            item.vk = vk::ASCII;
            item.ascii = self.alt_num;
            self.scancode[0] = 0;
            item.scancode = self.scancode;
            item.down = true;
            self.post(item, &mut out);
            item.down = false;
            self.post(item, &mut out);
            self.alt_num = 0;
        } else {
            self.post(item, &mut out);
        }
        out
    }

    /// FabGL's `injectVirtualKey`: note the key's state, and pass it on.
    fn post(&mut self, item: KeyItem, out: &mut Vec<KeyItem>) {
        self.down[usize::from(item.vk)].set(item.down);
        out.push(item);
    }

    /// FabGL's `blockingGetVirtualKey`, from the scan code on: the virtual
    /// key, with the modifiers as they were before it. `None` if it has
    /// none (or is a dead key).
    fn virtual_key(&mut self, ev: KeyEvent) -> Option<KeyItem> {
        self.record_scancode(ev);
        let before = self.modifiers;

        let mut key = if ev.scancode == KeyEvent::PAUSE {
            vk::PAUSE
        } else if ev.scancode & 0xFF00 == 0xE000 {
            self.scancode_to_vk(ev.scancode as u8, true, self.layout)
        } else if ev.scancode <= 0xFF {
            self.scancode_to_vk(ev.scancode as u8, false, self.layout)
        } else {
            vk::NONE
        };

        if key != vk::NONE {
            // Caps lock inverts letters.
            if self.modifiers.caps_lock {
                if (vk::LOWER_A..vk::LOWER_A + 26).contains(&key) {
                    key = key - vk::LOWER_A + vk::UPPER_A;
                } else if (vk::UPPER_A..vk::UPPER_A + 26).contains(&key) {
                    key = key - vk::UPPER_A + vk::LOWER_A;
                }
            }

            key = self.alternate_vk(key, ev.down, self.layout);
            let mods = &mut self.modifiers;
            match key {
                vk::LCTRL | vk::RCTRL => mods.ctrl = ev.down,
                vk::LALT => mods.lalt = ev.down,
                vk::RALT => mods.ralt = ev.down,
                vk::LSHIFT | vk::RSHIFT => mods.shift = ev.down,
                vk::LGUI | vk::RGUI => mods.gui = ev.down,
                vk::CAPSLOCK if !ev.down => mods.caps_lock = !mods.caps_lock,
                vk::NUMLOCK if !ev.down => mods.num_lock = !mods.num_lock,
                vk::SCROLLLOCK if !ev.down => mods.scroll_lock = !mods.scroll_lock,
                _ => {}
            }
        }

        // Dead keys (only the layout's own, not those it inherits).
        if self.layout.dead_keys.contains(&key) {
            self.last_dead_key = key;
            key = vk::NONE;
        }

        if key != self.last_dead_key && key != vk::NONE {
            if let Some(d) = self
                .layout
                .dead_key_vks
                .iter()
                .find(|d| d.req == key && d.dead == self.last_dead_key)
            {
                key = d.vk;
                if !ev.down {
                    self.last_dead_key = vk::NONE;
                }
            }

            if !ev.down
                && key != self.last_dead_key
                && !matches!(key, vk::RSHIFT | vk::LSHIFT | vk::RALT)
            {
                self.last_dead_key = vk::NONE;
            }
        }

        if key == vk::NONE {
            return None;
        }

        Some(KeyItem {
            vk: key,
            down: ev.down,
            ascii: vk_to_ascii(key, before, self.codepage),
            modifiers: before,
            scancode: self.scancode,
        })
    }

    /// Note the bytes `ev` came as, over those of the last event.
    fn record_scancode(&mut self, ev: KeyEvent) {
        let [hi, lo] = ev.scancode.to_be_bytes();

        let bytes: &[u8] = match (ev.scancode, hi, ev.down) {
            (KeyEvent::PAUSE, _, _) => &[0xE1, 0x14, 0x77, 0xE1, 0xF0, 0x14, 0xF0, 0x77],
            (_, 0xE0, true) => &[0xE0, lo],
            (_, 0xE0, false) => &[0xE0, 0xF0, lo],
            (_, _, true) => &[lo],
            (_, _, false) => &[0xF0, lo],
        };

        self.scancode[..bytes.len()].copy_from_slice(bytes);
        if bytes.len() < self.scancode.len() {
            self.scancode[bytes.len()] = 0;
        }
    }

    /// FabGL's `scancodeToVK`: the layout's key for a scan code, else its
    /// inherited layout's; keypad keys are digits with num lock on and
    /// shift up.
    fn scancode_to_vk(&self, code: u8, extended: bool, layout: &LayoutDef) -> u16 {
        let table = if extended {
            layout.ex_scancodes
        } else {
            layout.scancodes
        };

        let mut key = table
            .iter()
            .find(|&&(c, _)| c == code)
            .map_or(vk::NONE, |&(_, v)| v);

        if key == vk::NONE
            && let Some(inherited) = layout.inherited
        {
            key = self.scancode_to_vk(code, extended, inherited);
        }

        if self.modifiers.num_lock && !self.modifiers.shift {
            key = match key {
                vk::KP_DELETE => vk::KP_PERIOD,
                vk::KP_INSERT => vk::KP_0,
                vk::KP_END => vk::KP_0 + 1,
                vk::KP_DOWN => vk::KP_0 + 2,
                vk::KP_PAGEDOWN => vk::KP_0 + 3,
                vk::KP_LEFT => vk::KP_0 + 4,
                vk::KP_CENTER => vk::KP_0 + 5,
                vk::KP_RIGHT => vk::KP_0 + 6,
                vk::KP_HOME => vk::KP_0 + 7,
                vk::KP_UP => vk::KP_0 + 8,
                vk::KP_PAGEUP => vk::KP_0 + 9,
                k => k,
            };
        }

        key
    }

    /// FabGL's `VKtoAlternateVK`: the key typed by `key` with the
    /// modifiers held.
    fn alternate_vk(&mut self, key: u16, down: bool, layout: &LayoutDef) -> u16 {
        let mut r = vk::NONE;

        // A key going up that went down as itself.
        if !down && self.is_down(key) {
            r = key;
        }

        // Going up after the modifier that made it another key did: that
        // key, if down.
        if r == vk::NONE {
            for a in layout.alternates {
                if a.req == key && self.is_down(a.vk) {
                    r = a.vk;
                    break;
                }
            }
        }

        if r == vk::NONE {
            let m = self.modifiers;
            if let Some(a) = layout.alternates.iter().find(|a| {
                a.req == key
                    && a.ctrl == m.ctrl
                    && a.lalt == m.lalt
                    && a.ralt == m.ralt
                    && a.shift == m.shift
            }) {
                r = a.vk;
            }
        }

        if r == vk::NONE
            && let Some(inherited) = layout.inherited
        {
            r = self.alternate_vk(key, down, inherited);
        }

        if r == vk::NONE { key } else { r }
    }

    /// A key event for `key` as if typed now (`VDU 23, 0, &99`; FabGL's
    /// `injectVirtualKey`).
    pub fn inject(&mut self, key: u16, down: bool) -> KeyItem {
        self.down[usize::from(key)].set(down);
        KeyItem {
            vk: key,
            down,
            ascii: vk_to_ascii(key, self.modifiers, self.codepage),
            modifiers: self.modifiers,
            // Not from the keyboard (vdp-gl leaves the rest unset).
            scancode: [0; 8],
        }
    }
}

/// FabGL's `convKeypadVKToNum`: the digit of a keypad key, either way num
/// lock is.
fn keypad_digit(key: u16) -> Option<u8> {
    Some(match key {
        k if (vk::KP_0..vk::KP_0 + 10).contains(&k) => (k - vk::KP_0) as u8,
        vk::KP_INSERT => 0,
        vk::KP_END => 1,
        vk::KP_DOWN => 2,
        vk::KP_PAGEDOWN => 3,
        vk::KP_LEFT => 4,
        vk::KP_CENTER => 5,
        vk::KP_RIGHT => 6,
        vk::KP_HOME => 7,
        vk::KP_UP => 8,
        vk::KP_PAGEUP => 9,
        _ => return None,
    })
}

/// The keycode byte agon-vdp sends for a key going down: cursor keys,
/// tab and backspace as MOS's control codes, otherwise the ASCII.
pub fn agon_keycode(item: &KeyItem) -> u8 {
    match item.vk {
        vk::LEFT => 0x08,
        vk::TAB => 0x09,
        vk::RIGHT => 0x15,
        vk::DOWN => 0x0A,
        vk::UP => 0x0B,
        vk::BACKSPACE => 0x7F,
        _ => item.ascii,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(d: &mut Ps2Decoder, bytes: &[u8]) -> Vec<KeyEvent> {
        bytes.iter().filter_map(|&b| d.feed(b)).collect()
    }

    #[test]
    fn decoder_frames_set_2() {
        let mut d = Ps2Decoder::new();
        assert_eq!(
            feed_all(&mut d, &[0x1C, 0xF0, 0x1C, 0xE0, 0x6B, 0xE0, 0xF0, 0x6B]),
            [
                KeyEvent::down(0x1C),
                KeyEvent::up(0x1C),
                KeyEvent::down(0xE06B),
                KeyEvent::up(0xE06B)
            ]
        );

        // Replies are dropped; Pause is one event.
        assert_eq!(
            feed_all(
                &mut d,
                &[
                    0xFA, 0xAA, 0xE1, 0x14, 0x77, 0xE1, 0xF0, 0x14, 0xF0, 0x77, 0x29
                ]
            ),
            [KeyEvent::down(KeyEvent::PAUSE), KeyEvent::down(0x29)]
        );
    }

    fn type_keys(kb: &mut Keyboard, events: &[KeyEvent]) -> Vec<(u16, u8, bool)> {
        events
            .iter()
            .flat_map(|&e| kb.decode(e))
            .map(|i| (i.vk, i.ascii, i.down))
            .collect()
    }

    #[test]
    fn letters_shift_and_caps_lock() {
        let mut kb = Keyboard::new();
        let a = 0x1C;
        let shift = 0x12;
        let caps = 0x58;

        assert_eq!(
            type_keys(&mut kb, &[KeyEvent::down(a), KeyEvent::up(a)]),
            [
                (vk::lower(b'a'), b'a', true),
                (vk::lower(b'a'), b'a', false)
            ]
        );

        let r = type_keys(
            &mut kb,
            &[
                KeyEvent::down(shift),
                KeyEvent::down(a),
                KeyEvent::up(shift),
                KeyEvent::up(a),
            ],
        );

        // Releasing 'A' after shift still reports 'A'.
        assert_eq!(r[1], (vk::upper(b'A'), b'A', true));
        assert_eq!(r[3].0, vk::upper(b'A'));

        type_keys(&mut kb, &[KeyEvent::down(caps), KeyEvent::up(caps)]);
        assert!(kb.modifiers.caps_lock);

        assert_eq!(
            kb.leds(),
            Leds {
                caps: true,
                ..Leds::default()
            }
        );

        assert_eq!(type_keys(&mut kb, &[KeyEvent::down(a)])[0].1, b'A');
        kb.decode(KeyEvent::up(a));

        let r = type_keys(&mut kb, &[KeyEvent::down(shift), KeyEvent::down(a)]);
        assert_eq!(r[1].1, b'a');
    }

    #[test]
    fn uk_and_us_symbols() {
        let mut kb = Keyboard::new();
        let shift = KeyEvent::down(0x12);
        let typed = |kb: &mut Keyboard, code| {
            let r = kb.decode(KeyEvent::down(code)).remove(0);
            kb.decode(KeyEvent::up(code));
            r.ascii
        };

        kb.decode(shift);
        assert_eq!(typed(&mut kb, 0x1E), b'"'); // UK shift-2
        assert_eq!(typed(&mut kb, 0x26), 0xA3); // UK shift-3: pound
        assert_eq!(typed(&mut kb, 0x52), b'@'); // UK shift-'
        assert_eq!(typed(&mut kb, 0x5D), b'~');
        assert_eq!(typed(&mut kb, 0x61), b'|');
        assert_eq!(typed(&mut kb, 0x16), b'!');

        kb.decode(KeyEvent::up(0x12));
        assert_eq!(typed(&mut kb, 0x5D), b'#');
        assert_eq!(typed(&mut kb, 0x61), b'\\');

        kb.layout = LayoutDef::from_region(1);
        kb.decode(shift);

        assert_eq!(typed(&mut kb, 0x1E), b'@');
        assert_eq!(typed(&mut kb, 0x26), b'#');
        assert_eq!(typed(&mut kb, 0x5D), b'|');
    }

    #[test]
    fn control_keys_and_specials() {
        let mut kb = Keyboard::new();
        kb.decode(KeyEvent::down(0x14)); // left ctrl
        let c = kb.decode(KeyEvent::down(0x21)).remove(0);
        assert_eq!((c.ascii, c.modifiers.ctrl), (3, true));

        kb.decode(KeyEvent::up(0x21));
        kb.decode(KeyEvent::up(0x14));

        let esc = kb.decode(KeyEvent::down(0x76)).remove(0);
        assert_eq!((esc.vk, esc.ascii), (vk::ESCAPE, 0x1B));

        let left = kb.decode(KeyEvent::down(0xE06B)).remove(0);
        assert_eq!(
            (left.vk, left.ascii, agon_keycode(&left)),
            (vk::LEFT, 0, 0x08)
        );

        let bs = kb.decode(KeyEvent::down(0x66)).remove(0);
        assert_eq!((bs.ascii, agon_keycode(&bs)), (0x08, 0x7F));

        let ret = kb.decode(KeyEvent::down(0x5A)).remove(0);
        assert_eq!(ret.ascii, 0x0D);

        // The fake shift around some extended keys has no key.
        assert!(kb.decode(KeyEvent::down(0xE012)).is_empty());
    }

    #[test]
    fn modifiers_report_state_before_the_event() {
        let mut kb = Keyboard::new();
        let s = kb.decode(KeyEvent::down(0x12)).remove(0);
        assert_eq!((s.vk, s.modifiers.bits()), (vk::LSHIFT, 0));

        let a = kb.decode(KeyEvent::down(0x1C)).remove(0);
        assert_eq!(a.modifiers.bits(), 0b10);
    }

    #[test]
    fn num_lock_keypad() {
        let mut kb = Keyboard::new();
        assert_eq!(kb.decode(KeyEvent::down(0x69)).remove(0).vk, vk::KP_END);
        kb.decode(KeyEvent::up(0x69));

        kb.decode(KeyEvent::down(0x77));
        kb.decode(KeyEvent::up(0x77));

        let one = kb.decode(KeyEvent::down(0x69)).remove(0);
        assert_eq!((one.vk, one.ascii), (vk::KP_0 + 1, b'1'));

        assert_eq!(kb.leds().ps2_bits(), 0b010);
        assert_eq!(kb.leds().agon_bits(), 0b100);
    }

    /// The characters typing `events` makes (keys going down).
    fn chars(kb: &mut Keyboard, events: &[KeyEvent]) -> Vec<u8> {
        events
            .iter()
            .flat_map(|&e| kb.decode(e))
            .filter(|i| i.down && i.ascii != 0)
            .map(|i| i.ascii)
            .collect()
    }

    fn tap(code: u16) -> [KeyEvent; 2] {
        [KeyEvent::down(code), KeyEvent::up(code)]
    }

    #[test]
    fn regions_select_agon_vdps_layouts() {
        assert_eq!(LayoutDef::from_region(0).name, "UK");
        assert_eq!(LayoutDef::from_region(1).name, "US");
        assert_eq!(LayoutDef::from_region(2).name, "DE");
        assert_eq!(LayoutDef::from_region(17).name, "dvorak");
        // Any other: UK.
        assert_eq!(LayoutDef::from_region(18).name, "UK");
        assert_eq!(LayoutDef::from_region(255).name, "UK");
    }

    #[test]
    fn german_layout_altgr_and_dead_keys() {
        let mut kb = Keyboard::new();
        kb.layout = LayoutDef::from_region(2);

        // Y and Z swapped.
        let mut ev = vec![];
        ev.extend(tap(0x35));
        ev.extend(tap(0x1A));

        // AltGr-Q: @.
        ev.extend([KeyEvent::down(0xE011)]);
        ev.extend(tap(0x15));
        ev.extend([KeyEvent::up(0xE011)]);

        // ^ (dead) then E: ê; then ^ then space: ^.
        ev.extend(tap(0x0E));
        ev.extend(tap(0x24));
        ev.extend(tap(0x0E));
        ev.extend(tap(0x29));
        assert_eq!(chars(&mut kb, &ev), [b'z', b'y', b'@', 0xEA, b'^']);

        // The same in code page 437.
        kb.codepage = 437;
        let mut ev = vec![];
        ev.extend(tap(0x0E));
        ev.extend(tap(0x24));

        assert_eq!(chars(&mut kb, &ev), [0x88]);
    }

    #[test]
    fn alt_and_keypad_type_a_character() {
        let mut kb = Keyboard::new();

        let mut items = kb.decode(KeyEvent::down(0x11));
        // 6 and 5 on the keypad (num lock off): no keys of their own.
        for c in [0x74, 0x73] {
            items.extend(kb.decode(KeyEvent::down(c)));
            items.extend(kb.decode(KeyEvent::up(c)));
        }
        assert_eq!(items.len(), 1);

        let items = kb.decode(KeyEvent::up(0x11));
        let got: Vec<_> = items.iter().map(|i| (i.vk, i.down, i.ascii)).collect();

        assert_eq!(
            got,
            [
                (vk::LALT, false, 0),
                (vk::ASCII, true, b'A'),
                (vk::ASCII, false, b'A')
            ]
        );
    }

    #[test]
    fn japanese_keys_past_255() {
        let mut kb = Keyboard::new();
        kb.layout = LayoutDef::from_region(8);
        assert_eq!(kb.decode(KeyEvent::down(0x13))[0].vk, 256);

        assert_eq!(chars(&mut kb, &tap(0x6A)), []); // Yen: not in 1252.
    }

    #[test]
    fn typematic_encoding() {
        assert_eq!(KeyboardState::default().ps2_typematic(), 0x20 | 0x0C); // 500ms, 100ms
        let fast = KeyboardState {
            delay_ms: 250,
            rate_ms: 33,
            ..Default::default()
        };
        assert_eq!(fast.ps2_typematic(), 0x00);

        let slow = KeyboardState {
            delay_ms: 1000,
            rate_ms: 500,
            ..Default::default()
        };
        assert_eq!(slow.ps2_typematic(), 0x60 | 0x1F);
    }
}
