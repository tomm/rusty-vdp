//! Emulated terminal types (FabGL's `terminfo.cpp`, `ESC _ k`): their
//! control codes are translated to the ANSI ones as they come, and keys
//! sent as they would send them. Tables generated from FabGL's, Copyright
//! (c) 2019-2022 Fabrizio Di Vittorio.

/// What a matched sequence becomes (FabGL's `ConvCtrl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ctrl {
    CarriageReturn,
    LineFeed,
    CursorLeft,
    CursorUp,
    CursorRight,
    EraseToEndOfScreen,
    EraseToEndOfLine,
    CursorHome,
    AttrNormal,
    AttrBlank,
    AttrBlink,
    AttrBlinkOff,
    AttrReverse,
    AttrReverseOff,
    AttrUnderline,
    AttrUnderlineOff,
    AttrReduce,
    AttrReduceOff,
    /// `ESC = row col` style: row and column at 2 and 3, plus 31.
    CursorPos,
    /// Column and row at 2 and 3, from 0.
    CursorPos2,
    InsertLine,
    InsertChar,
    DeleteLine,
    DeleteCharacter,
    CursorOn,
    CursorOff,
    SaveCursor,
    RestoreCursor,
    SetTabStop,
    ResetTabStop,
    ToggleCursorOnOff,
}

/// A sequence of the emulated terminal: `0xFF` matches any byte.
pub(crate) struct VideoConv {
    pub seq: &'static [u8],
    pub ctrls: &'static [Ctrl],
}

pub(crate) struct TermInfo {
    pub init: &'static [u8],
    pub video: &'static [VideoConv],
    pub keys: &'static [(u16, &'static [u8])],
}

use crate::keyboard::vk;
use Ctrl::*;

/// FabGL's `kbdConv_Generic`: WordStar keys.
static KBD_GENERIC: [(u16, &[u8]); 10] = [
    (vk::UP, b"\x05"),
    (vk::DOWN, b"\x18"),
    (vk::LEFT, b"\x13"),
    (vk::RIGHT, b"\x04"),
    (vk::HOME, b"\x11S"),
    (vk::END, b"\x11D"),
    (vk::PAGEUP, b"\x12"),
    (vk::PAGEDOWN, b"\x03"),
    (vk::BACKSPACE, b"\x08"),
    (vk::DELETE, b"\x07"),
];

static VIDEO_ADM3A: [VideoConv; 25] = [
    VideoConv {
        seq: b"\x08",
        ctrls: &[CursorLeft],
    },
    VideoConv {
        seq: b"\x0b",
        ctrls: &[CursorUp],
    },
    VideoConv {
        seq: b"\x0c",
        ctrls: &[CursorRight],
    },
    VideoConv {
        seq: b"\x17",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x18",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"\x1a",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1e",
        ctrls: &[CursorHome],
    },
    VideoConv {
        seq: b"\x1bG0",
        ctrls: &[AttrNormal],
    },
    VideoConv {
        seq: b"\x1bG1",
        ctrls: &[AttrBlank],
    },
    VideoConv {
        seq: b"\x1bG2",
        ctrls: &[AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG4",
        ctrls: &[AttrReverse],
    },
    VideoConv {
        seq: b"\x1bG6",
        ctrls: &[AttrReverse, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG8",
        ctrls: &[AttrUnderline],
    },
    VideoConv {
        seq: b"\x1bG:",
        ctrls: &[AttrUnderline, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG<",
        ctrls: &[AttrUnderline, AttrReverse],
    },
    VideoConv {
        seq: b"\x1bG>",
        ctrls: &[AttrUnderline, AttrReverse, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG@",
        ctrls: &[AttrReduce],
    },
    VideoConv {
        seq: b"\x1bGB",
        ctrls: &[AttrReduce, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bGD",
        ctrls: &[AttrReduce, AttrReverse],
    },
    VideoConv {
        seq: b"\x1bGF",
        ctrls: &[AttrReduce, AttrReverse, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bGH",
        ctrls: &[AttrReduce, AttrUnderline],
    },
    VideoConv {
        seq: b"\x1bGJ",
        ctrls: &[AttrReduce, AttrUnderline, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bGL",
        ctrls: &[AttrReduce, AttrUnderline, AttrReverse],
    },
    VideoConv {
        seq: b"\x1bGN",
        ctrls: &[AttrReduce, AttrUnderline, AttrReverse, AttrBlink],
    },
    VideoConv {
        seq: b"\x1b=\xff\xff",
        ctrls: &[CursorPos],
    },
];

static VIDEO_ADM31: [VideoConv; 23] = [
    VideoConv {
        seq: b"\x08",
        ctrls: &[CursorLeft],
    },
    VideoConv {
        seq: b"\x0b",
        ctrls: &[CursorUp],
    },
    VideoConv {
        seq: b"\x0c",
        ctrls: &[CursorRight],
    },
    VideoConv {
        seq: b"\x1a",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1e",
        ctrls: &[CursorHome],
    },
    VideoConv {
        seq: b"\x1f",
        ctrls: &[CarriageReturn, LineFeed],
    },
    VideoConv {
        seq: b"\x1b=\xff\xff",
        ctrls: &[CursorPos],
    },
    VideoConv {
        seq: b"\x1bG4",
        ctrls: &[AttrReverse],
    },
    VideoConv {
        seq: b"\x1bG3",
        ctrls: &[AttrUnderline],
    },
    VideoConv {
        seq: b"\x1bG2",
        ctrls: &[AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG0",
        ctrls: &[AttrNormal],
    },
    VideoConv {
        seq: b"\x1b)",
        ctrls: &[AttrReduce],
    },
    VideoConv {
        seq: b"\x1b(",
        ctrls: &[AttrReduceOff],
    },
    VideoConv {
        seq: b"\x1bE",
        ctrls: &[InsertLine],
    },
    VideoConv {
        seq: b"\x1bQ",
        ctrls: &[InsertChar],
    },
    VideoConv {
        seq: b"\x1bR",
        ctrls: &[DeleteLine],
    },
    VideoConv {
        seq: b"\x1bW",
        ctrls: &[DeleteCharacter],
    },
    VideoConv {
        seq: b"\x1bT",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"\x1bt",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"\x1bY",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1by",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1b*",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1b:",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
];

static VIDEO_HAZELTINE1500: [VideoConv; 13] = [
    VideoConv {
        seq: b"~\x0b",
        ctrls: &[LineFeed],
    },
    VideoConv {
        seq: b"~\x0c",
        ctrls: &[CursorUp],
    },
    VideoConv {
        seq: b"\x10",
        ctrls: &[CursorRight],
    },
    VideoConv {
        seq: b"~\x0f",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"~\x11\xff\xff",
        ctrls: &[CursorPos2],
    },
    VideoConv {
        seq: b"~\x12",
        ctrls: &[CursorHome],
    },
    VideoConv {
        seq: b"~\x13",
        ctrls: &[DeleteLine],
    },
    VideoConv {
        seq: b"~\x18",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"~\x17",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"~\x1c",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"~\x1a",
        ctrls: &[InsertLine],
    },
    VideoConv {
        seq: b"~\x19",
        ctrls: &[AttrReduce],
    },
    VideoConv {
        seq: b"~\x1f",
        ctrls: &[AttrReduceOff],
    },
];

static VIDEO_OSBORNE: [VideoConv; 15] = [
    VideoConv {
        seq: b"\x08",
        ctrls: &[CursorLeft],
    },
    VideoConv {
        seq: b"\x0b",
        ctrls: &[CursorUp],
    },
    VideoConv {
        seq: b"\x0c",
        ctrls: &[CursorRight],
    },
    VideoConv {
        seq: b"\x1a",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1e",
        ctrls: &[CursorHome],
    },
    VideoConv {
        seq: b"\x1b)",
        ctrls: &[AttrReduce],
    },
    VideoConv {
        seq: b"\x1b(",
        ctrls: &[AttrReduceOff],
    },
    VideoConv {
        seq: b"\x1bE",
        ctrls: &[InsertLine],
    },
    VideoConv {
        seq: b"\x1bl\x00",
        ctrls: &[AttrUnderline],
    },
    VideoConv {
        seq: b"\x1bm\x00",
        ctrls: &[AttrUnderlineOff],
    },
    VideoConv {
        seq: b"\x1bQ",
        ctrls: &[InsertChar],
    },
    VideoConv {
        seq: b"\x1bR",
        ctrls: &[DeleteLine],
    },
    VideoConv {
        seq: b"\x1bT",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"\x1bW",
        ctrls: &[DeleteCharacter],
    },
    VideoConv {
        seq: b"\x1b=\xff\xff",
        ctrls: &[CursorPos],
    },
];

static VIDEO_KAYPRO: [VideoConv; 22] = [
    VideoConv {
        seq: b"\x08",
        ctrls: &[CursorLeft],
    },
    VideoConv {
        seq: b"\x0c",
        ctrls: &[CursorRight],
    },
    VideoConv {
        seq: b"\x0b",
        ctrls: &[CursorUp],
    },
    VideoConv {
        seq: b"\x17",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x18",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"\x1a",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1e",
        ctrls: &[CursorHome],
    },
    VideoConv {
        seq: b"\x1bE",
        ctrls: &[InsertLine],
    },
    VideoConv {
        seq: b"\x1bR",
        ctrls: &[DeleteLine],
    },
    VideoConv {
        seq: b"\x1b=\xff\xff",
        ctrls: &[CursorPos],
    },
    VideoConv {
        seq: b"\x1bB0",
        ctrls: &[AttrReverse],
    },
    VideoConv {
        seq: b"\x1bC0",
        ctrls: &[AttrReverseOff],
    },
    VideoConv {
        seq: b"\x1bB1",
        ctrls: &[AttrReduce],
    },
    VideoConv {
        seq: b"\x1bC1",
        ctrls: &[AttrReduceOff],
    },
    VideoConv {
        seq: b"\x1bB2",
        ctrls: &[AttrBlink],
    },
    VideoConv {
        seq: b"\x1bC2",
        ctrls: &[AttrBlinkOff],
    },
    VideoConv {
        seq: b"\x1bB3",
        ctrls: &[AttrUnderline],
    },
    VideoConv {
        seq: b"\x1bC3",
        ctrls: &[AttrUnderlineOff],
    },
    VideoConv {
        seq: b"\x1bB4\x00",
        ctrls: &[CursorOn],
    },
    VideoConv {
        seq: b"\x1bC4\x00",
        ctrls: &[CursorOff],
    },
    VideoConv {
        seq: b"\x1bB6\x00",
        ctrls: &[SaveCursor],
    },
    VideoConv {
        seq: b"\x1bC6\x00",
        ctrls: &[RestoreCursor],
    },
];

static VIDEO_VT52: [VideoConv; 0] = [];

static VIDEO_ANSILEGACY: [VideoConv; 0] = [];

static VIDEO_ADDS25: [VideoConv; 28] = [
    VideoConv {
        seq: b"\x01",
        ctrls: &[CursorHome],
    },
    VideoConv {
        seq: b"\x07",
        ctrls: &[CursorRight],
    },
    VideoConv {
        seq: b"\x08",
        ctrls: &[CursorLeft],
    },
    VideoConv {
        seq: b"\x0c",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x15",
        ctrls: &[CursorLeft],
    },
    VideoConv {
        seq: b"\x1a",
        ctrls: &[CursorUp],
    },
    VideoConv {
        seq: b"\x1bY\xff\xff",
        ctrls: &[CursorPos],
    },
    VideoConv {
        seq: b"\x1bG0",
        ctrls: &[
            AttrReverseOff,
            AttrUnderlineOff,
            AttrBlinkOff,
            AttrReduceOff,
        ],
    },
    VideoConv {
        seq: b"\x1bG1",
        ctrls: &[AttrBlank],
    },
    VideoConv {
        seq: b"\x1bG2",
        ctrls: &[AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG4",
        ctrls: &[AttrReverse],
    },
    VideoConv {
        seq: b"\x1bG6",
        ctrls: &[AttrReverse, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG8",
        ctrls: &[AttrUnderline],
    },
    VideoConv {
        seq: b"\x1bG:",
        ctrls: &[AttrUnderline, AttrBlink],
    },
    VideoConv {
        seq: b"\x1bG<",
        ctrls: &[AttrUnderline, AttrReverse],
    },
    VideoConv {
        seq: b"\x1bG>",
        ctrls: &[AttrUnderline, AttrReverse, AttrBlink],
    },
    VideoConv {
        seq: b"\x1b)",
        ctrls: &[AttrReduce],
    },
    VideoConv {
        seq: b"\x1b(",
        ctrls: &[AttrReduceOff],
    },
    VideoConv {
        seq: b"\x1bE",
        ctrls: &[InsertLine],
    },
    VideoConv {
        seq: b"\x1bQ",
        ctrls: &[InsertChar],
    },
    VideoConv {
        seq: b"\x1bR",
        ctrls: &[DeleteLine],
    },
    VideoConv {
        seq: b"\x1bW",
        ctrls: &[DeleteCharacter],
    },
    VideoConv {
        seq: b"\x1bK",
        ctrls: &[EraseToEndOfLine],
    },
    VideoConv {
        seq: b"\x1bk",
        ctrls: &[EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1b*",
        ctrls: &[CursorHome, EraseToEndOfScreen],
    },
    VideoConv {
        seq: b"\x1b.",
        ctrls: &[ToggleCursorOnOff],
    },
    VideoConv {
        seq: b"\x1b1",
        ctrls: &[SetTabStop],
    },
    VideoConv {
        seq: b"\x1b2",
        ctrls: &[ResetTabStop],
    },
];

static TERM_ADM3A: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_ADM3A,
    keys: &KBD_GENERIC,
};

static TERM_ADM31: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_ADM31,
    keys: &KBD_GENERIC,
};

static TERM_HAZELTINE1500: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_HAZELTINE1500,
    keys: &KBD_GENERIC,
};

static TERM_OSBORNE: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_OSBORNE,
    keys: &KBD_GENERIC,
};

static TERM_KAYPRO: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_KAYPRO,
    keys: &KBD_GENERIC,
};

static TERM_VT52: TermInfo = TermInfo {
    init: b"\x1b[?2l",
    video: &VIDEO_VT52,
    keys: &KBD_GENERIC,
};

static TERM_ANSILEGACY: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_ANSILEGACY,
    keys: &KBD_GENERIC,
};

static TERM_ADDS25: TermInfo = TermInfo {
    init: b"",
    video: &VIDEO_ADDS25,
    keys: &KBD_GENERIC,
};

/// The emulated terminal type `kind` (FabGL's `TermType`): `None` for
/// FabGL's own ANSI/VT (0). Unknown types are `Err`.
pub(crate) fn by_type(kind: u8) -> Result<Option<&'static TermInfo>, ()> {
    Ok(Some(match kind {
        0 => return Ok(None),
        1 => &TERM_ADM3A,
        2 => &TERM_ADM31,
        3 => &TERM_HAZELTINE1500,
        4 => &TERM_OSBORNE,
        5 => &TERM_KAYPRO,
        6 => &TERM_VT52,
        7 => &TERM_ANSILEGACY,
        8 => &TERM_ADDS25,
        _ => return Err(()),
    }))
}

/// FabGL's `strncmp`: up to `n` bytes, or a NUL in both.
fn strncmp_eq(a: &[u8], b: &[u8], n: usize) -> bool {
    for i in 0..n {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return false;
        }
        if x == 0 {
            return true;
        }
    }
    true
}

/// FabGL's `convHandleTranslation`: the sequence matched so far.
#[derive(Clone, Debug, Default)]
pub(crate) struct Converter {
    matched: Vec<u8>,
    item: Option<usize>,
}

impl Converter {
    /// Whether byte `c` is just a character, not (part of) a sequence.
    pub(crate) fn passes(&self, c: u8) -> bool {
        self.matched.is_empty() && Self::is_plain(c)
    }

    /// Whether `c`, outside a sequence, is just a character.
    pub(crate) fn is_plain(c: u8) -> bool {
        c >= 32 && c != 0x7F && c != b'~'
    }

    /// Take byte `c` from the eZ80: what goes on to the terminal (nothing
    /// while a sequence may be matching). `cursor_on` is the cursor's
    /// setting, for `ToggleCursorOnOff`.
    pub(crate) fn translate(&mut self, info: &TermInfo, c: u8, cursor_on: bool) -> Vec<u8> {
        if self.passes(c) {
            return vec![c];
        }

        let count = self.matched.len();
        self.matched.push(c);

        let start = self.item.unwrap_or(0);
        for i in start..info.video.len() {
            let item = &info.video[i];
            if Some(i) != self.item {
                // Another candidate: longer, and the same so far.
                let cur = self.item.map(|j| info.video[j].seq).unwrap_or(&[]);
                if count == 0 || (item.seq.len() > count && strncmp_eq(item.seq, cur, count)) {
                    self.item = Some(i);
                } else {
                    continue;
                }
            }

            let want = item.seq.get(count).copied().unwrap_or(0);
            if want == 0xFF || want == c {
                if item.seq.len() == count + 1 {
                    let mut out = Vec::new();
                    for &ctrl in item.ctrls {
                        out.extend_from_slice(&self.ctrl(ctrl, cursor_on));
                    }
                    self.matched.clear();
                    self.item = None;
                    return out;
                }
                return Vec::new();
            }
        }

        // No match: what came, as it came.
        self.item = None;
        std::mem::take(&mut self.matched)
    }

    /// FabGL's `convSendCtrl`.
    fn ctrl(&self, ctrl: Ctrl, cursor_on: bool) -> Vec<u8> {
        let s: &[u8] = match ctrl {
            CarriageReturn => b"\r",
            LineFeed => b"\n",
            CursorLeft => b"\x1b[D",
            CursorUp => b"\x1b[A",
            CursorRight => b"\x1b[C",
            EraseToEndOfScreen => b"\x1b[J",
            EraseToEndOfLine => b"\x1b[K",
            CursorHome => b"\x1b[H",
            AttrNormal => b"\x1b[0m",
            AttrBlank => b"\x1b[8m",
            AttrBlink => b"\x1b[5m",
            AttrBlinkOff => b"\x1b[25m",
            AttrReverse => b"\x1b[7m",
            AttrReverseOff => b"\x1b[27m",
            AttrUnderline => b"\x1b[4m",
            AttrUnderlineOff => b"\x1b[24m",
            AttrReduce => b"\x1b[2m",
            AttrReduceOff => b"\x1b[22m",
            InsertLine => b"\x1b[L",
            InsertChar => b"\x1b[@",
            DeleteLine => b"\x1b[M",
            DeleteCharacter => b"\x1b[P",
            CursorOn => b"\x1b[?25h",
            CursorOff => b"\x1b[?25l",
            SaveCursor => b"\x1b[?1048h",
            RestoreCursor => b"\x1b[?1048l",
            SetTabStop => b"\x1bH",
            ResetTabStop => b"\x1b[0g",
            ToggleCursorOnOff => {
                if cursor_on {
                    b"\x1b[?25l"
                } else {
                    b"\x1b[?25h"
                }
            }
            CursorPos | CursorPos2 => {
                let m = |i: usize| i32::from(self.matched.get(i).copied().unwrap_or(0));
                let (y, x) = if ctrl == CursorPos {
                    (m(2) - 31, m(3) - 31)
                } else {
                    (m(3) + 1, m(2) + 1)
                };
                return format!("\x1b[{y};{x}H").into_bytes();
            }
        };

        s.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(info: &TermInfo, input: &[u8]) -> Vec<u8> {
        let mut c = Converter::default();
        input
            .iter()
            .flat_map(|&b| c.translate(info, b, true))
            .collect()
    }

    #[test]
    fn adm3a() {
        assert_eq!(run(&TERM_ADM3A, b"a\x1a"), b"a\x1b[H\x1b[J");
        assert_eq!(run(&TERM_ADM3A, b"\x1b=%(x"), b"\x1b[6;9Hx");

        // Not a sequence: passed on.
        assert_eq!(run(&TERM_ADM3A, b"\x1bQx"), b"\x1bQx");
        assert_eq!(run(&TERM_ADM3A, b"\r\n"), b"\r\n");
    }

    #[test]
    fn osborne_underline_needs_a_nul() {
        // FabGL's table counts three bytes for `ESC l` (PLATFORM-VDP-BUGS.md).
        assert_eq!(run(&TERM_OSBORNE, b"\x1blx"), b"\x1blx");
        assert_eq!(run(&TERM_OSBORNE, b"\x1bl\x00x"), b"\x1b[4mx");
    }
}
