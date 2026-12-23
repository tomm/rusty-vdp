//! Terminal mode (`VDU 23, 0, &FF`): an ANSI/VT terminal for CP/M and the
//! like, as agon-vdp's, which is FabGL's `fabgl::Terminal` (vdp-gl
//! `src/terminal.cpp`). This is a port of that terminal: the same
//! sequences, the same screen layout and the same drawing, pixel for pixel.
//!
//! FabGL runs the terminal on tasks that block on their next input byte;
//! here the VDU loop feeds it a byte at a time ([`Terminal::write`]). The
//! bytes of a sequence are kept until it is complete, and parsed again from
//! its start each time one comes: parsing has no effect until a sequence is
//! all there, except for control characters inside it, which (as in FabGL)
//! take effect as they come, and are then dropped from it.
//!
//! FabGL's own sequences (`ESC _`) include graphics and sprites on its
//! canvas (`G`), sound (`S`), the mouse (`H`, `M`), GPIOs (`D`, `W`, `R`)
//! and ADC1 (`A`, `C`); the VDP does these for it ([`TermHost`]).
//!
//! Beyond agon-vdp (specification.md): 256 colours (`ESC[38;5;nm`,
//! `ESC[48;5;nm`) and true colour (`ESC[38;2;r;g;bm`, `ESC[48;2;r;g;bm`),
//! each shown as the closest Agon colour.

pub(crate) mod colours;
pub(crate) mod fonts;
pub(crate) mod keys;
pub(crate) mod terminfo;

use std::time::{Duration, Instant};

use crate::GpioMode;
use crate::buffers::Block;
use crate::keyboard::Leds;
use colours::Rgb;
use fonts::PRESET_FONTS;

/// What the terminal draws on, and talks to.
pub(crate) trait TermHost {
    /// The screen's size in pixels.
    fn screen_size(&self) -> (u16, u16);
    /// The pixel value that shows `colour` in the current mode (FabGL's
    /// `preparePixel`).
    fn pixel(&self, colour: Rgb) -> u8;
    fn write_span(&mut self, x: u16, y: u16, pixels: &[u8]);
    fn read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]);
    fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8);
    /// Pixels `a` of a rectangle on the screen become `b`, and the other way
    /// (FabGL's `swapFGBG`).
    fn swap_pixels(&mut self, x: u16, y: u16, w: u16, h: u16, a: u8, b: u8) {
        let mut row = vec![0u8; usize::from(w)];
        for y in y..y + h {
            self.read_span(x, y, &mut row);
            swap_values(&mut row, a, b);
            self.write_span(x, y, &row);
        }
    }
    /// Paint a glyph up to 8 pixels wide, all of it on the screen; `false`,
    /// drawing nothing, if the host can only draw spans.
    fn paint_cell(&mut self, _cell: &CellPaint) -> bool {
        false
    }
    /// Paint characters side by side; `false`, drawing nothing, if the host
    /// can only draw spans.
    fn paint_text(&mut self, _line: &TextPaint) -> bool {
        false
    }
    /// Take input from the eZ80 that has already arrived, up to the first byte
    /// that is not `printable`, into `text`: how many bytes there were.
    fn take_text(&mut self, _text: &mut [u8], _printable: impl Fn(u8) -> bool) -> usize {
        0
    }
    /// Whether more input from the eZ80 has already arrived.
    fn input_waiting(&self) -> bool {
        false
    }
    fn copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16);
    /// Move rows `sy..sy + h`, across the screen, to `dy..dy + h`; the
    /// other rows between them are left unspecified ([`crate::Hal::video_move_rows`]).
    fn move_rows(&mut self, sy: u16, h: u16, dy: u16) {
        let (w, _) = self.screen_size();
        self.copy_rect(0, sy, w, h, 0, dy);
    }
    /// Bytes to the eZ80 (VDPSerial), as they are.
    fn send(&mut self, data: &[u8]);
    fn bell(&mut self);
    fn leds(&self) -> Leds;
    fn set_leds(&mut self, leds: Leds);
    fn is_key_down(&mut self, vk: u16) -> bool;
    /// Font buffer `id`, if it is a fixed width font.
    fn font(&self, id: u16) -> Option<TermFont>;
    /// The drawing state, shared with the VDU processor.
    fn canvas(&mut self) -> &mut FabCanvas;
    /// Set the keyboard's code page (437 or 1252).
    fn set_codepage(&mut self, codepage: u16);
    /// Draw on the canvas (FabGL's `ESC _ G` sequences).
    fn draw(&mut self, cmd: Draw);
    /// The terminal's sprites (`ESC _ G SPRITE...`).
    fn sprite(&mut self, cmd: SpriteCmd);
    /// `ESC _ S`: a sound (FabGL's `Terminal::sound`).
    fn sound(&mut self, waveform: u8, frequency: u16, duration: u16, volume: u8);
    /// `ESC _ D`, `W`, `R`: GPIOs.
    fn gpio_configure(&mut self, pin: i32, mode: GpioMode);
    fn gpio_write(&mut self, pin: i32, high: bool);
    fn gpio_read(&mut self, pin: i32) -> bool;
    /// `ESC _ A`, `C`: ADC1.
    fn adc_configure(&mut self, bits: i32, attenuation: i32, pin: i32);
    fn adc_read(&mut self, pin: i32) -> i32;
    /// `ESC _ H`: show the mouse pointer (FabGL's reduced simple pointer),
    /// or hide it, if there is a mouse.
    fn show_mouse(&mut self, show: bool);
    /// `ESC _ M`: the mouse's position, wheel movement and buttons (bit 0
    /// left, 1 middle, 2 right).
    fn mouse_status(&mut self) -> (i32, i32, i32, u8);
}

/// Those of `pixels` that are `a` become `b`, and the other way.
pub(crate) fn swap_values(pixels: &mut [u8], a: u8, b: u8) {
    for p in pixels {
        if *p == a {
            *p = b;
        } else if *p == b {
            *p = a;
        }
    }
}

/// The terminal's sprites, which FabGL gives the display controller in
/// place of agon-vdp's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpriteCmd {
    /// `SPRITECOUNT`: `n` new sprites, none shown until one has a frame.
    Count(i32),
    /// `SPRITEDEF`: a frame for sprite `index`.
    Define {
        index: i32,
        width: i32,
        height: i32,
        format: SpriteFormat,
        data: Vec<u8>,
    },
    /// `SPRITESET`: show or hide sprite `index`, with `frame`, at `x, y`.
    Set {
        index: i32,
        visible: bool,
        frame: i32,
        x: i32,
        y: i32,
    },
}

/// A sprite frame's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpriteFormat {
    /// 1 bit a pixel, set ones in this colour.
    Mask(Rgb),
    Rgba2222,
    Rgba8888,
}

/// Drawing on FabGL's canvas, from `ESC _ G` sequences, in screen pixels.
/// It shares the canvas's state with the VDU processor ([`FabCanvas`]):
/// lines are drawn in the pen colour and the pen width (the VDU line
/// thickness), fills in the brush colour, both swapped by reverse video.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Draw {
    /// `Canvas::reset`, then `clear`: the canvas's state as at the start
    /// (pen white, brush black, pen width 1, no glyph options), then the
    /// screen filled with the brush.
    Clear,
    Pixel(i32, i32),
    /// From the first point to the second, both drawn.
    Line(i32, i32, i32, i32),
    /// Corners, in either order, both inside.
    Rect(i32, i32, i32, i32, bool),
    /// Centre, width, height, filled.
    Ellipse(i32, i32, i32, i32, bool),
    /// A closed polygon, filled.
    Path(Vec<(i32, i32)>, bool),
    PenWidth(i32),
}

/// What the eZ80 asked of the VDP, through user sequences
/// (`ESC _ # ... $`): agon-vdp's `onUserSequence`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TermEvent {
    /// `Q!`: end terminal mode.
    Quit,
    /// `S!`: suspend it.
    Suspend,
}

/// A font's glyph data.
#[derive(Clone, Debug)]
pub(crate) enum FontData {
    Preset(&'static [u8]),
    /// A font made from a buffer: its first block, read as drawn (FabGL
    /// does not copy fonts).
    Buffer(Block),
}

/// A fixed width font: 256 glyphs of `height` rows of `(width + 7) / 8`
/// bytes.
#[derive(Clone, Debug)]
pub(crate) struct TermFont {
    pub width: u8,
    pub height: u8,
    pub data: FontData,
    pub codepage: u16,
}

impl TermFont {
    fn row_bytes(&self) -> usize {
        usize::from(self.width).div_ceil(8)
    }

    /// Byte `i` of glyph `ch`'s data.
    fn byte(&self, ch: u8, i: usize) -> u8 {
        let n = usize::from(ch) * usize::from(self.height) * self.row_bytes() + i;
        match &self.data {
            FontData::Preset(d) => d.get(n).copied().unwrap_or(0),
            FontData::Buffer(b) => b.get(n).unwrap_or(0),
        }
    }

    /// FabGL's `getPresetFontInfo`: the first preset font giving at least
    /// `columns` x `rows` on a `width` x `height` screen, or the smallest.
    fn preset(width: u16, height: u16, columns: u16, rows: u16) -> TermFont {
        let f = PRESET_FONTS
            .iter()
            .find(|f| width / u16::from(f.width) >= columns && height / u16::from(f.height) >= rows)
            .unwrap_or(&PRESET_FONTS[PRESET_FONTS.len() - 1]);
        TermFont {
            width: f.width,
            height: f.height,
            data: FontData::Preset(f.data),
            codepage: 437,
        }
    }
}

/// FabGL's `GlyphOptions`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GlyphOptions {
    pub fill_background: bool,
    pub bold: bool,
    pub reduce_luminosity: bool,
    pub italic: bool,
    pub invert: bool,
    pub blank: bool,
    pub underline: bool,
    /// 0 normal, 1 double width, 2 double height top half, 3 bottom half.
    pub double_width: u8,
    /// FabGL's `userOpt1`.
    pub blink: bool,
    /// FabGL's `userOpt2`: not erased by DECSED and DECSEL.
    pub protected: bool,
}

/// A character on the screen (FabGL's glyph map item), in 32 bits as there,
/// since scrolling, erasing and the like go through thousands: from bit 0,
/// the character, its colours (2 bits a component, all that the screen
/// shows) and its options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cell(u32);

impl Cell {
    const FG: u32 = 8;
    const BG: u32 = 14;
    const BLANK: u32 = 1 << 25;
    const BLINK: u32 = 1 << 27;
    const PROTECTED: u32 = 1 << 28;
    const DOUBLE_WIDTH: u32 = 29;

    pub(crate) fn new(ch: u8, fg: Rgb, bg: Rgb, o: GlyphOptions) -> Self {
        let rgb222 = |c: Rgb| u32::from(c[0] >> 6 | c[1] >> 6 << 2 | c[2] >> 6 << 4);
        let options = u32::from(o.fill_background) << 20
            | u32::from(o.bold) << 21
            | u32::from(o.reduce_luminosity) << 22
            | u32::from(o.italic) << 23
            | u32::from(o.invert) << 24
            | u32::from(o.underline) << 26;

        Cell(u32::from(ch) | rgb222(fg) << Self::FG | rgb222(bg) << Self::BG | options)
            .with(Self::BLANK, o.blank)
            .with(Self::BLINK, o.blink)
            .with(Self::PROTECTED, o.protected)
            .with_double_width(o.double_width)
    }

    fn with(self, bit: u32, on: bool) -> Self {
        Cell(if on { self.0 | bit } else { self.0 & !bit })
    }

    fn with_char(self, ch: u8) -> Self {
        Cell(self.0 & !0xff | u32::from(ch))
    }

    #[cfg(test)]
    pub(crate) fn ch(self) -> u8 {
        self.0 as u8
    }

    pub(crate) fn double_width(self) -> u8 {
        (self.0 >> Self::DOUBLE_WIDTH) as u8 & 3
    }

    fn with_double_width(self, value: u8) -> Self {
        let field = 3 << Self::DOUBLE_WIDTH;
        Cell(self.0 & !field | u32::from(value & 3) << Self::DOUBLE_WIDTH)
    }

    #[cfg(test)]
    pub(crate) fn blank(self) -> bool {
        self.0 & Self::BLANK != 0
    }

    fn blink(self) -> bool {
        self.0 & Self::BLINK != 0
    }

    fn protected(self) -> bool {
        self.0 & Self::PROTECTED != 0
    }
}

/// The characters on a screen. Scrolling only changes which of `cells` each
/// row is.
#[derive(Clone, Debug)]
pub(crate) struct Map {
    cells: Vec<Cell>,
    /// Where each row is, in rows of `cells`.
    rows: Vec<u16>,
    columns: usize,
}

impl Map {
    fn new(columns: i32, rows: i32, cell: Cell) -> Self {
        Map {
            cells: vec![cell; (columns * rows) as usize],
            rows: (0..rows as u16).collect(),
            columns: columns as usize,
        }
    }

    /// Row `y`, from 1.
    fn row(&self, y: i32) -> &[Cell] {
        let start = usize::from(self.rows[(y - 1) as usize]) * self.columns;
        &self.cells[start..start + self.columns]
    }

    fn row_mut(&mut self, y: i32) -> &mut [Cell] {
        let start = usize::from(self.rows[(y - 1) as usize]) * self.columns;
        &mut self.cells[start..start + self.columns]
    }

    fn fill(&mut self, cell: Cell) {
        self.cells.fill(cell);
    }

    /// Scroll rows `top` to `down` (from 1) up one: the last becomes `cell`s.
    /// With `down` above `top` (editing lines below the scrolling region),
    /// nothing moves.
    fn scroll_up(&mut self, top: i32, down: i32, cell: Cell) {
        if top < down {
            self.rows[top as usize - 1..down as usize].rotate_left(1);
        }
        self.row_mut(down).fill(cell);
    }

    /// The same down: the first becomes `cell`s.
    fn scroll_down(&mut self, top: i32, down: i32, cell: Cell) {
        if top < down {
            self.rows[top as usize - 1..down as usize].rotate_right(1);
        }
        self.row_mut(top).fill(cell);
    }
}

/// A saved cursor (DECSC): FabGL's `TerminalCursorState`.
#[derive(Clone, Debug)]
struct SavedCursor {
    x: i32,
    y: i32,
    tab_stops: Vec<bool>,
    past_last_col: bool,
    origin_mode: bool,
    opts: GlyphOptions,
    charset_index: usize,
    charsets: [u8; 4],
}

/// The other screen (`ESC[?47h`), while not shown.
#[derive(Clone, Debug)]
struct AltScreen {
    map: Map,
    x: i32,
    y: i32,
    top: i32,
    down: i32,
    cursor_blinking: bool,
}

const ESC: u8 = 0x1B;

/// FabGL's `hex2digit` of a lower-cased character: other characters give
/// whatever its sum makes of them.
fn hex_digit(c: u8) -> u8 {
    let c = c.to_ascii_lowercase();
    if c < b'a' {
        c.wrapping_sub(b'0')
    } else {
        c.wrapping_sub(b'a').wrapping_add(10)
    }
}

/// The upper case hex digit of `v`'s low 4 bits (FabGL's `digit2hex`).
fn hex(v: i32) -> u8 {
    b"0123456789ABCDEF"[(v & 15) as usize]
}

/// Where parsing a sequence stopped for want of input: bytes that can neither
/// complete it nor have any effect are only kept, not parsed. (It is parsed
/// from its start each time, so long ones would take a time that grows with
/// the square of their length.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// Any byte may matter.
    Byte,
    /// In a CSI's parameters: more of them don't.
    Params,
    /// In a number: more digits don't.
    Digits,
    /// In the name of an `ESC _ G` command: more letters don't, up to its
    /// greatest length.
    Name,
    /// In data that ends when the sequence is this long, or with an end code.
    Data(usize),
}

/// FabGL's sequences start `ESC _` and end with `$`.
const EXT_START: u8 = b'_';
const EXT_END: u8 = b'$';
const EXT_REPLY: u8 = b'$';
const EXT_USER: u8 = b'#';
const EXT_MAX_SUBCMD: usize = 16;
/// The most characters printed at once.
const MAX_TEXT: usize = 80;
/// Where an `ESC _ G` command's name starts.
const EXT_NAME_AT: usize = 3;
const MAX_CSI_PARAMS: usize = 12;
const MAX_DCS_CONTENT: usize = 12;
/// Device attributes: a VT420 (FabGL's `TERMID`).
const TERMID: &[u8] = b"?64;1;6;22c";
/// Cursor and text blink period (FABGLIB_DEFAULT_BLINK_PERIOD_MS).
pub(crate) const BLINK_PERIOD: Duration = Duration::from_millis(500);

/// FabGL's `DECGRAPH_TO_CP437`: the DEC special graphics character set
/// (line drawing), mapped to code page 437. Not implemented characters are
/// `?`. FabGL's table stops at 126; the rest read as 0.
fn dec_graphics(c: u8) -> u8 {
    const TABLE: [u8; 32] = [
        32, 4, 177, 63, 63, 63, 63, 248, 241, 63, 63, 217, 191, 218, 192, 197, 63, 63, 196, 63, 63,
        195, 180, 193, 194, 179, 243, 242, 227, 63, 156, 249,
    ];
    match c {
        0..=94 => c,
        95..=126 => TABLE[usize::from(c - 95)],
        _ => 0,
    }
}

fn is_ctrl(c: u8) -> bool {
    c <= 0x1F || c == 0x7F
}

/// FabGL's `Terminal` and its emulation state (`EmuState`).
pub(crate) struct Terminal {
    // Layout.
    pub columns: i32,
    pub rows: i32,
    max_columns: Option<i32>,
    max_rows: Option<i32>,
    pub font: TermFont,
    pub map: Map,
    alt: Option<AltScreen>,
    alt_active: bool,

    // Cursor.
    pub cursor_x: i32,
    pub cursor_y: i32,
    past_last_col: bool,
    pub cursor_enabled: bool,
    cursor_blinking: bool,
    cursor_style: i32,
    /// The cursor is drawn (FabGL's `m_cursorState`).
    cursor_drawn: bool,
    saved: Vec<SavedCursor>,

    // Modes.
    origin_mode: bool,
    wraparound: bool,
    insert_mode: bool,
    new_line_mode: bool,
    smooth_scroll: bool,
    pub keypad_application: bool,
    pub cursor_keys_mode: bool,
    pub key_autorepeat: bool,
    allow_132: bool,
    reverse_wraparound: bool,
    pub backarrow_key_mode: bool,
    pub ansi_mode: bool,
    vt52_graphics: bool,
    allow_fabgl: i32,
    charset_index: usize,
    charsets: [u8; 4],
    conformance_level: i32,
    pub ctrl_bits: u8,
    reverse_video: bool,
    tab_stops: Vec<bool>,
    scroll_top: i32,
    scroll_down: i32,
    /// The canvas's scrolling region, which the terminal scrolls, is the
    /// whole screen (after `ESC _ G CLEAR`), not the scrolling region's
    /// rows, until the terminal sets it again.
    canvas_region_screen: bool,

    // Colours and attributes.
    pub fg: Rgb,
    pub bg: Rgb,
    default_fg: Rgb,
    default_bg: Rgb,
    pub opts: GlyphOptions,

    // Blinking text.
    blinking_text_visible: bool,
    blinking_text_enabled: bool,
    next_blink: Instant,

    // Input.
    /// The bytes of the sequence being read.
    input: Vec<u8>,
    /// What the sequence needs before it is worth parsing again.
    wait: Wait,
    /// Parse them again for every byte, whatever `wait` says.
    #[cfg(test)]
    pub parse_every_byte: bool,
    pos: usize,
    /// FabGL's `m_extNextCode`: a byte read and put back.
    ext_next: Option<u8>,
    prev_cursor_enabled: bool,
    prev_blinking_text_enabled: bool,
    reset_requested: bool,
    /// `ESC _ Y`: no input taken until then.
    pub delay_until: Option<Instant>,
    /// What the eZ80 asked for while the last byte was taken.
    event: Option<TermEvent>,
    /// Input to take next (`insert_input`).
    inserted: Vec<u8>,

    // Keyboard.
    pub last_pressed_key: u16,
    /// XOFF received: keys are not sent.
    pub recv_xoff: bool,
    /// The code page of typed characters: the font's (FabGL sets the
    /// keyboard's to it).
    pub codepage: u16,

    // Emulated terminal type (terminfo.rs).
    pub(crate) term_info: Option<&'static terminfo::TermInfo>,
    conv: terminfo::Converter,
    write_fabgl_seq: bool,
    last_written: u8,
}

impl Terminal {
    /// Begin a terminal on the current screen (FabGL's `Terminal::begin`,
    /// then agon-vdp's `enableCursor(true)`): it is cleared.
    pub(crate) fn new<H: TermHost>(host: &mut H) -> Self {
        let mut t = Terminal {
            columns: 0,
            rows: 0,
            max_columns: None,
            max_rows: None,
            font: TermFont::preset(640, 480, 80, 25),
            map: Map::new(0, 0, Cell(0)),
            alt: None,
            alt_active: false,
            cursor_x: 1,
            cursor_y: 1,
            past_last_col: false,
            cursor_enabled: false,
            cursor_blinking: true,
            cursor_style: 0,
            cursor_drawn: false,
            saved: Vec::new(),
            origin_mode: false,
            wraparound: true,
            insert_mode: false,
            new_line_mode: false,
            smooth_scroll: false,
            keypad_application: false,
            cursor_keys_mode: false,
            key_autorepeat: true,
            allow_132: false,
            reverse_wraparound: false,
            backarrow_key_mode: false,
            ansi_mode: true,
            vt52_graphics: false,
            allow_fabgl: 1,
            charset_index: 0,
            charsets: [1; 4],
            conformance_level: 4,
            ctrl_bits: 7,
            reverse_video: false,
            tab_stops: Vec::new(),
            scroll_top: 1,
            scroll_down: 1,
            fg: colours::WHITE,
            bg: colours::BLACK,
            default_fg: colours::WHITE,
            default_bg: colours::BLACK,
            opts: GlyphOptions {
                fill_background: true,
                ..GlyphOptions::default()
            },
            blinking_text_visible: false,
            blinking_text_enabled: true,
            next_blink: Instant::now() + BLINK_PERIOD,
            input: Vec::new(),
            wait: Wait::Byte,
            #[cfg(test)]
            parse_every_byte: false,
            pos: 0,
            ext_next: None,
            prev_cursor_enabled: false,
            prev_blinking_text_enabled: false,
            reset_requested: false,
            delay_until: None,
            canvas_region_screen: false,
            event: None,
            inserted: Vec::new(),
            last_pressed_key: 0,
            recv_xoff: false,
            codepage: 437,
            term_info: None,
            conv: terminfo::Converter::default(),
            write_fabgl_seq: false,
            last_written: 0,
        };

        t.set_132_column_mode(false, host);
        t.reset(host);

        // FabGL's connectSerialPort: "just in case a reset occurred after an
        // XOFF".
        host.send(&[0x11]);
        t.enable_cursor(true, host);
        t
    }

    // ------------------------------------------------------------------
    // Input.

    /// Take a byte from the eZ80 (FabGL's `Terminal::write`): through the
    /// emulated terminal's translation, if any, into the input.
    pub(crate) fn write<H: TermHost>(&mut self, c: u8, host: &mut H) -> Option<TermEvent> {
        let translated = self.term_info.is_some() && !self.write_fabgl_seq;
        let passes = !translated || self.conv.passes(c);

        // Characters, and nothing that they could be part of.
        if passes && !is_ctrl(c) && self.input.is_empty() && !self.write_fabgl_seq {
            self.last_written = self.write_text(c, translated, host);
            return self.event.take();
        }

        if passes {
            self.feed(c, host);
        } else {
            let info = self.term_info.unwrap();
            for b in self.conv.translate(info, c, self.prev_cursor_enabled) {
                self.feed(b, host);
            }
        }

        // Inside a FabGL sequence (which may hold any byte) there is no
        // translation.
        if self.write_fabgl_seq {
            if c == EXT_END {
                self.write_fabgl_seq = false;
            }
        } else if self.allow_fabgl > 0 && self.last_written == ESC && c == EXT_START {
            self.write_fabgl_seq = true;
        }

        self.last_written = c;
        self.event.take()
    }

    /// Print character `c`, and those after it that have already arrived: the
    /// last of them. As [`Self::feed`] for each, but much quicker.
    fn write_text<H: TermHost>(&mut self, c: u8, translated: bool, host: &mut H) -> u8 {
        self.prev_cursor_enabled = self.enable_cursor(false, host);
        self.prev_blinking_text_enabled = self.enable_blinking_text(false);

        let mut text = [0; MAX_TEXT];
        text[0] = c;
        let more = host.take_text(&mut text[1..], |c| {
            !is_ctrl(c) && (!translated || terminfo::Converter::is_plain(c))
        });
        let text = &mut text[..=more];
        let last = text[more];

        if self.has_dec_graphics() {
            text.iter_mut().for_each(|c| *c = dec_graphics(*c));
        }

        let mut rest = &*text;
        while let Some(&c) = rest.first() {
            let mut n = self.set_text(rest, host);
            if n == 0 {
                self.set_char(c, host);
                n = 1;
            }
            rest = &rest[n..];
        }

        self.end_item(host);
        last
    }

    /// Bytes put before the rest of the input (FabGL's
    /// `insertToInputQueue`): an emulated terminal's set-up string. Taken
    /// once the sequence being read is done.
    fn insert_input(&mut self, s: &[u8]) {
        self.inserted.extend_from_slice(s);
    }

    /// One byte into the input: FabGL's `consumeInputQueue`, run again
    /// until the item it started is complete.
    fn feed<H: TermHost>(&mut self, c: u8, host: &mut H) {
        if self.input.is_empty() {
            // The cursor and blinking text are off while an item is read.
            self.prev_cursor_enabled = self.enable_cursor(false, host);
            self.prev_blinking_text_enabled = self.enable_blinking_text(false);

            // Most items are a character.
            if !is_ctrl(c) {
                self.print(c, host);
                self.end_item(host);
                return;
            }
        }

        self.input.push(c);
        if !self.worth_parsing(c) {
            return;
        }

        self.pos = 0;
        self.wait = Wait::Byte;
        if self.consume_item(host).is_none() {
            return;
        }

        self.input.clear();
        self.wait = Wait::Byte;
        self.end_item(host);
    }

    /// Whether the input, which `c` has just joined, may be a whole sequence,
    /// or `c` have an effect inside it.
    fn worth_parsing(&self, c: u8) -> bool {
        #[cfg(test)]
        if self.parse_every_byte {
            return true;
        }

        match self.wait {
            Wait::Byte => true,
            Wait::Params => !matches!(c, b'0'..=b'9' | b';' | b'?'),
            Wait::Digits => !c.is_ascii_digit(),
            Wait::Name => {
                !c.is_ascii_alphabetic() || self.input.len() >= EXT_NAME_AT + EXT_MAX_SUBCMD - 1
            }
            Wait::Data(length) => c == EXT_END || self.input.len() >= length,
        }
    }

    /// The item read has been dealt with.
    fn end_item<H: TermHost>(&mut self, host: &mut H) {
        self.enable_blinking_text(self.prev_blinking_text_enabled);
        self.enable_cursor(self.prev_cursor_enabled, host);

        if self.reset_requested {
            self.reset(host);
        }

        for b in std::mem::take(&mut self.inserted) {
            self.feed(b, host);
        }
    }

    /// A character that is not a control code.
    fn print<H: TermHost>(&mut self, c: u8, host: &mut H) {
        let c = if self.has_dec_graphics() {
            dec_graphics(c)
        } else {
            c
        };
        self.set_char(c, host);
    }

    /// Whether characters are DEC's graphics.
    fn has_dec_graphics(&self) -> bool {
        self.charsets[self.charset_index] == 0 || (!self.ansi_mode && self.vt52_graphics)
    }

    /// The next byte of the item (FabGL's `getNextCode`); `None` if it has
    /// not come yet. With `ctrl`, control characters take effect here and
    /// are skipped.
    fn next<H: TermHost>(&mut self, ctrl: bool, host: &mut H) -> Option<u8> {
        loop {
            let c = *self.input.get(self.pos)?;
            if ctrl && is_ctrl(c) {
                self.input.remove(self.pos);
                self.exec_ctrl(c, host);
            } else {
                self.pos += 1;
                return Some(c);
            }
        }
    }

    fn consume_item<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        let c = self.next(false, host)?;
        if c == ESC {
            self.consume_esc(host)
        } else {
            self.exec_ctrl(c, host);
            Some(())
        }
    }

    fn exec_ctrl<H: TermHost>(&mut self, c: u8, host: &mut H) {
        match c {
            // BS: left, not wrapping (unless reverse wraparound).
            0x08 => {
                if self.cursor_x > 1 {
                    self.set_cursor_pos(self.cursor_x - 1, self.cursor_y);
                } else if self.reverse_wraparound {
                    let mut y = self.cursor_y - 1;
                    if y == 0 {
                        y = self.rows;
                    }
                    self.set_cursor_pos(self.columns, y);
                }
            }
            0x09 => self.next_tab_stop(),
            0x0A => {
                if !self.past_last_col {
                    if self.new_line_mode {
                        self.set_cursor_pos(1, self.cursor_y);
                    }
                    if self.move_down() {
                        self.scroll_up(host);
                    }
                }
            }
            0x0B | 0x0C => {
                if self.move_down() {
                    self.scroll_up(host);
                }
            }
            0x0D => self.set_cursor_pos(1, self.cursor_y),
            0x0E => self.charset_index = 1,
            0x0F => self.charset_index = 0,
            // BEL: the VDU bell (FabGL plays its own sound).
            0x07 => host.bell(),
            // Flow control (agon-vdp connects the terminal to VDPSerial with
            // FabGL's automatic XON/XOFF): XOFF stops keys being sent, XON
            // starts them again.
            0x13 => self.recv_xoff = true,
            0x11 => self.recv_xoff = false,
            _ => {}
        }
    }

    fn consume_esc<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        if !self.ansi_mode {
            return self.consume_esc_vt52(host);
        }

        let c = self.next(true, host)?;
        match c {
            b'[' => return self.consume_csi(host),
            b']' => return self.consume_osc(host),
            EXT_START if self.allow_fabgl > 0 => return self.consume_fabgl(host),
            b'P' => return self.consume_dcs(host),
            b'#' => {
                let d = self.next(true, host)?;
                match d {
                    b'3' => self.set_line_double_width(self.cursor_y, 2, host),
                    b'4' => self.set_line_double_width(self.cursor_y, 3, host),
                    b'5' => self.set_line_double_width(self.cursor_y, 0, host),
                    b'6' => self.set_line_double_width(self.cursor_y, 1, host),
                    b'8' => self.erase(1, 1, self.columns, self.rows, b'E', false, false, host),
                    _ => {}
                }
            }
            b'(' | b')' | b'*' | b'+' => {
                let set = self.next(true, host)?;
                self.charsets[usize::from(c - b'(')] = u8::from(!matches!(set, b'0' | b'2'));
            }
            b' ' => match self.next(true, host)? {
                b'F' => self.ctrl_bits = 7,
                b'G' if self.conformance_level >= 2 && self.ansi_mode => self.ctrl_bits = 8,
                _ => {}
            },
            b'c' => self.reset_requested = true,
            b'D' => {
                if self.move_down() {
                    self.scroll_up(host);
                }
            }
            b'E' => {
                self.set_cursor_pos(1, self.cursor_y);
                if self.move_down() {
                    self.scroll_up(host);
                }
            }
            b'H' => self.set_tab_stop(self.cursor_x, true),
            b'M' => {
                if self.move_up() {
                    self.scroll_down(host);
                }
            }
            b'Z' => {
                self.send_csi(host);
                host.send(TERMID);
            }
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(host),
            b'=' => self.keypad_application = true,
            b'>' => self.keypad_application = false,
            _ => {}
        }

        Some(())
    }

    /// CSI parameters and the character after them (FabGL's
    /// `consumeParamsAndGetCode`): up to 12, 0 when not given.
    fn params<H: TermHost>(
        &mut self,
        host: &mut H,
    ) -> Option<([i32; MAX_CSI_PARAMS], usize, bool, u8)> {
        let mut params = [0i32; MAX_CSI_PARAMS];
        let mut count = 1;
        let mut p = 0;
        let mut question = false;
        loop {
            let Some(c) = self.next(true, host) else {
                self.wait = Wait::Params;
                return None;
            };
            if c == b'?' {
                question = true;
                continue;
            }

            if !c.is_ascii_digit() && c != b';' {
                return Some((params, count, question, c));
            }

            if p < MAX_CSI_PARAMS - 1 {
                if c == b';' {
                    p += 1;
                    params[p] = 0;
                    count += 1;
                } else {
                    params[p] = params[p].wrapping_mul(10).wrapping_add(i32::from(c - b'0'));
                }
            }
        }
    }

    fn consume_csi<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        let (params, count, question, c) = self.params(host)?;
        let p0 = params[0];
        let n = p0.max(1);

        if question && (c == b'h' || c == b'l') {
            self.dec_private_mode(p0, c == b'h', host);
            return Some(());
        }

        match c {
            b' ' => {
                if self.next(true, host)? == b'q' {
                    // DECSCUSR: cursor style.
                    self.cursor_style = p0;
                    self.cursor_blinking = p0 == 0 || p0 & 1 != 0;
                }
            }
            b'"' => match self.next(true, host)? {
                // DECSCL: conformance level.
                b'p' => {
                    self.conformance_level = p0 - 60;
                    self.ctrl_bits = if p0 == 61 || (count == 2 && params[1] == 1) {
                        7
                    } else {
                        8
                    };
                }
                // DECSCA: protected characters.
                b'q' => self.opts.protected = p0 == 1,
                _ => {}
            },
            b'H' | b'f' => {
                let y = self.absolute_row(p0);
                self.set_cursor_pos(params[1], y);
            }
            b'g' => match p0 {
                0 => self.set_tab_stop(self.cursor_x, false),
                3 => self.set_tab_stop(0, false),
                _ => {}
            },
            b'C' => self.set_cursor_pos(self.cursor_x + n, self.cursor_y),
            b'P' => self.delete_at(self.cursor_x, self.cursor_y, n, host),
            b'A' => {
                let y = self.absolute_row(self.cursor_y - n);
                self.set_cursor_pos(self.cursor_x, y);
            }
            b'J' => {
                let (x, y, cols, rows) = (self.cursor_x, self.cursor_y, self.columns, self.rows);
                match p0 {
                    0 => {
                        self.erase(x, y, cols, y, b' ', false, question, host);
                        self.erase(1, y + 1, cols, rows, b' ', false, question, host);
                    }
                    1 => {
                        self.erase(1, 1, cols, y - 1, b' ', false, question, host);
                        self.erase(1, y, x, y, b' ', false, question, host);
                    }
                    2 => self.erase(1, 1, cols, rows, b' ', false, question, host),
                    _ => {}
                }
            }
            b'K' => {
                let (x, y, cols) = (self.cursor_x, self.cursor_y, self.columns);
                match p0 {
                    0 => self.erase(x, y, cols, y, b' ', true, question, host),
                    1 => self.erase(1, y, x, y, b' ', true, question, host),
                    2 => self.erase(1, y, cols, y, b' ', true, question, host),
                    _ => {}
                }
            }
            b'X' => {
                let (x, y) = (self.cursor_x, self.cursor_y);
                let x2 = self.columns.min(x + n - 1);
                self.erase(x, y, x2, y, b' ', true, false, host);
            }
            b'r' => {
                let down = if params[1] < 1 { self.rows } else { params[1] };
                self.set_scrolling_region(p0.max(1), down, true);
            }
            b'd' => self.set_cursor_pos(self.cursor_x, p0),
            b'G' => self.set_cursor_pos(p0, self.cursor_y),
            b'S' => {
                for _ in 0..n {
                    self.scroll_up(host);
                }
            }
            b'T' => {
                for _ in 0..n {
                    self.scroll_down(host);
                }
            }
            b'D' => {
                let x = self.cursor_x - n;
                if self.reverse_wraparound && x < 1 {
                    let x = -x;
                    let mut y = self.cursor_y - x / self.columns - 1;
                    if y < 1 {
                        y += self.rows;
                    }
                    self.set_cursor_pos(self.columns - x % self.columns, y);
                } else {
                    self.set_cursor_pos(x.max(1), self.cursor_y);
                }
            }
            b'B' => {
                let y = self.absolute_row(self.cursor_y + n);
                self.set_cursor_pos(self.cursor_x, y);
            }
            b'm' => {
                self.sgr(&params[..count], host);
                host.canvas().glyph = self.opts;
            }
            b'L' => {
                for _ in 0..n {
                    self.scroll_down_at(self.cursor_y, host);
                }
            }
            b'M' => {
                for _ in 0..n {
                    self.scroll_up_at(self.cursor_y, host);
                }
            }
            b'h' | b'l' => match p0 {
                4 => self.insert_mode = c == b'h',
                20 => self.new_line_mode = c == b'h',
                _ => {}
            },
            b'@' => self.insert_at(self.cursor_x, self.cursor_y, n, host),
            b'c' => {
                if p0 == 0 {
                    self.send_csi(host);
                    host.send(TERMID);
                }
            }
            // DECLL: keyboard LEDs.
            b'q' => {
                for &p in &params[..count.max(1)] {
                    let mut leds = host.leds();
                    match p {
                        0 => {
                            leds.num = false;
                            leds.caps = false;
                            leds.scroll = false;
                        }
                        1 => leds.num = true,
                        2 => leds.caps = true,
                        3 => leds.scroll = true,
                        21 => leds.num = false,
                        22 => leds.caps = false,
                        23 => leds.scroll = false,
                        _ => {}
                    }
                    host.set_leds(leds);
                }
            }
            b'n' => match p0 {
                5 => {
                    self.send_csi(host);
                    host.send(b"0n");
                }
                6 => {
                    let row = if self.origin_mode {
                        self.cursor_y - self.scroll_top + 1
                    } else {
                        self.cursor_y
                    };
                    self.send_csi(host);
                    host.send(format!("{};{}R", row, self.cursor_x).as_bytes());
                }
                _ => {}
            },
            _ => {}
        }

        Some(())
    }

    /// DECSET and DECRST (`ESC [ ? n h` and `l`).
    fn dec_private_mode<H: TermHost>(&mut self, mode: i32, set: bool, host: &mut H) {
        match mode {
            1 => self.cursor_keys_mode = set,
            2 => self.ansi_mode = set,
            3 => {
                if self.allow_132 {
                    self.set_132_column_mode(set, host);
                    self.set_cursor_pos(1, 1);
                }
            }
            4 => self.smooth_scroll = set,
            5 => self.set_reverse_video(set, host),
            6 => {
                self.origin_mode = set;
                if set {
                    self.set_cursor_pos(self.cursor_x, self.scroll_top);
                }
            }
            7 => self.wraparound = set,
            8 => self.key_autorepeat = set,
            12 => self.cursor_blinking = set,
            // Taken into account once the sequence is done.
            25 => self.prev_cursor_enabled = set,
            40 => self.allow_132 = set,
            45 => self.reverse_wraparound = set,
            47 | 1047 => self.use_alternate_screen(set, host),
            // FabGL's DECBKM is 67, not 77.
            67 => self.backarrow_key_mode = set,
            1048 => {
                if set {
                    self.save_cursor();
                } else {
                    self.restore_cursor(host);
                }
            }
            1049 => {
                if set {
                    self.save_cursor();
                    self.use_alternate_screen(true, host);
                } else {
                    self.use_alternate_screen(false, host);
                    self.restore_cursor(host);
                }
            }
            7999 => self.enable_fabgl_sequences(set),
            _ => {}
        }
    }

    /// SGR (`ESC [ ... m`).
    fn sgr<H: TermHost>(&mut self, params: &[i32], host: &mut H) {
        let mut i = 0;
        while i < params.len() {
            match params[i] {
                0 => {
                    let o = &mut self.opts;
                    o.bold = false;
                    o.reduce_luminosity = false;
                    o.italic = false;
                    o.underline = false;
                    o.blink = false;
                    o.blank = false;
                    o.invert = false;
                    self.set_bg(self.default_bg, host);
                    self.set_fg(self.default_fg, host);
                }
                1 => self.opts.bold = true,
                2 => self.opts.reduce_luminosity = true,
                3 => self.opts.italic = true,
                4 => self.opts.underline = true,
                5 => self.opts.blink = true,
                7 => self.opts.invert = true,
                8 => self.opts.blank = true,
                10 => self.charset_index = 0,
                22 => {
                    self.opts.bold = false;
                    self.opts.reduce_luminosity = false;
                }
                23 => self.opts.italic = false,
                24 => self.opts.underline = false,
                25 => self.opts.blink = false,
                27 => self.opts.invert = false,
                28 => self.opts.blank = false,
                p @ 30..=37 => self.set_fg(colours::CLASSIC[(p - 30) as usize], host),
                39 => self.set_fg(self.default_fg, host),
                p @ 40..=47 => self.set_bg(colours::CLASSIC[(p - 40) as usize], host),
                49 => self.set_bg(self.default_bg, host),
                p @ 90..=97 => self.set_fg(colours::CLASSIC[(p - 90 + 8) as usize], host),
                p @ 100..=107 => self.set_bg(colours::CLASSIC[(p - 100 + 8) as usize], host),
                // Beyond agon-vdp: 256 colours and true colour. Each is
                // taken whole; one cut short ends the SGR.
                p @ (38 | 48) => {
                    let colour = match params.get(i + 1) {
                        Some(5) => {
                            let n = params.get(i + 2);
                            i += 2;
                            n.map(|&n| colours::xterm(n.clamp(0, 255) as u8))
                        }
                        Some(2) => {
                            let rgb = params.get(i + 2..i + 5);
                            i += 4;
                            rgb.map(|c| {
                                let v = |n: i32| n.clamp(0, 255) as u8;
                                colours::true_colour(v(c[0]), v(c[1]), v(c[2]))
                            })
                        }
                        _ => None,
                    };
                    let Some(colour) = colour else {
                        return;
                    };
                    if p == 38 {
                        self.set_fg(colour, host);
                    } else {
                        self.set_bg(colour, host);
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn consume_dcs<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        let (_, _, _, c) = self.params(host)?;
        let mut content = vec![c];

        loop {
            let c = self.next(false, host)?;
            if c == ESC {
                if self.next(false, host)? == b'\\' {
                    break;
                }
                return Some(());
            } else if content.len() == MAX_DCS_CONTENT {
                return Some(());
            }
            content.push(c);
        }

        // DECRQSS for DECSCL: DCS 1 $ r 6 level ; bits " p ST.
        if self.conformance_level >= 3 && content == b"$q\"p" {
            self.send_dcs(host);
            host.send(b"1$r6");
            host.send(&[b'0'.wrapping_add(self.conformance_level as u8), b';']);
            host.send(if self.ctrl_bits == 7 { b"1" } else { b"0" });
            host.send(b"\"p\x1B\\");
        }

        Some(())
    }

    fn consume_osc<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        let mut prev = 0;
        loop {
            let c = self.next(false, host)?;
            if c == 0x07 || (c == b'\\' && prev == ESC) {
                return Some(());
            }
            prev = c;
        }
    }

    fn consume_esc_vt52<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        let c = self.next(false, host)?;
        match c {
            EXT_START if self.allow_fabgl > 0 => return self.consume_fabgl(host),
            b'<' => {
                self.ansi_mode = true;
                self.conformance_level = 1;
            }
            b'A' => self.set_cursor_pos(self.cursor_x, self.cursor_y - 1),
            b'B' => self.set_cursor_pos(self.cursor_x, self.cursor_y + 1),
            b'C' => self.set_cursor_pos(self.cursor_x + 1, self.cursor_y),
            b'D' => self.set_cursor_pos(self.cursor_x - 1, self.cursor_y),
            b'H' => self.set_cursor_pos(1, 1),
            b'I' => {
                if self.move_up() {
                    self.scroll_down(host);
                }
            }
            b'J' => {
                let (x, y, cols, rows) = (self.cursor_x, self.cursor_y, self.columns, self.rows);
                self.erase(x, y, cols, y, b' ', false, false, host);
                self.erase(1, y + 1, cols, rows, b' ', false, false, host);
            }
            b'K' => {
                let (x, y, cols) = (self.cursor_x, self.cursor_y, self.columns);
                self.erase(x, y, cols, y, b' ', true, false, host);
            }
            b'Y' => {
                let row = i32::from(self.next(false, host)?) - 31;
                let col = i32::from(self.next(false, host)?) - 31;
                self.set_cursor_pos(col, row);
            }
            b'Z' => host.send(b"\x1B/Z"),
            b'=' => self.keypad_application = true,
            b'>' => self.keypad_application = false,
            b'F' => self.vt52_graphics = true,
            b'G' => self.vt52_graphics = false,
            _ => {}
        }

        Some(())
    }

    /// A byte of a FabGL sequence (FabGL's `extGetByteParam`).
    fn ext_byte<H: TermHost>(&mut self, host: &mut H) -> Option<u8> {
        match self.ext_next.take() {
            Some(c) => Some(c),
            None => self.next(false, host),
        }
    }

    /// A number, optionally signed (FabGL's `extGetIntParam`); the byte
    /// after it is put back.
    fn ext_int<H: TermHost>(&mut self, host: &mut H) -> Option<i32> {
        let mut sign = 0;
        let mut val: i32 = 0;
        loop {
            let Some(c) = self.ext_byte(host) else {
                self.wait = Wait::Digits;
                return None;
            };
            if !c.is_ascii_digit() {
                if sign == 0 {
                    match c {
                        b'-' => {
                            sign = -1;
                            continue;
                        }
                        b'+' | b' ' => {
                            sign = 1;
                            continue;
                        }
                        _ => {}
                    }
                }
                self.ext_next = Some(c);
                break;
            } else if sign == 0 {
                sign = 1;
            }

            val = val.wrapping_mul(10).wrapping_add(i32::from(c - b'0'));
        }

        Some(val * sign)
    }

    /// FabGL's own sequences: `ESC _ command ... $`.
    fn consume_fabgl<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        self.ext_next = None;
        let c = self.ext_byte(host)?;
        match c {
            b'B' => {
                self.ext_byte(host)?;
                let (cols, rows) = (self.columns, self.rows);
                self.erase(1, 1, cols, rows, b' ', false, false, host);
            }
            b'E' => {
                self.prev_cursor_enabled = self.ext_byte(host)? == b'1';
                self.ext_byte(host)?;
            }
            b'b' => {
                self.ext_byte(host)?;
                host.send(&[EXT_REPLY, self.cursor_x as u8]);
            }
            b'c' => {
                self.ext_byte(host)?;
                host.send(&[EXT_REPLY, self.cursor_y as u8]);
            }
            b'a' => {
                self.ext_byte(host)?;
                host.send(&[EXT_REPLY, self.cursor_x as u8, self.cursor_y as u8]);
            }
            b'd' => {
                let col = self.ext_byte(host)?;
                let row = self.ext_byte(host)?;
                self.ext_byte(host)?;

                let y = self.absolute_row(i32::from(row));
                self.set_cursor_pos(i32::from(col), y);
            }
            b'F' => {
                let col = self.ext_int(host)? as u8;
                self.ext_byte(host)?;
                let row = self.ext_int(host)? as u8;
                self.ext_byte(host)?;

                let y = self.absolute_row(i32::from(row));
                self.set_cursor_pos(i32::from(col), y);
            }
            b'e' => {
                let n = self.ext_word(host)?;
                let scrolled = self.multiline_insert_char(n, host);
                host.send(&[EXT_REPLY, u8::from(scrolled)]);
            }
            b'f' => {
                let n = self.ext_word(host)?;
                self.multiline_delete_char(n, host);
            }
            b'g' => {
                let n = self.ext_word(host)?;
                self.move_cursor(-n);
            }
            b'h' => {
                let n = self.ext_word(host)?;
                self.move_cursor(n);
            }
            b'i' => {
                let ch = self.ext_byte(host)?;
                self.ext_byte(host)?;
                let scrolled = self.set_char(ch, host);
                host.send(&[EXT_REPLY, u8::from(scrolled)]);
            }
            b'K' => {
                let vk = self.ext_byte(host)?;
                self.ext_byte(host)?;
                let down = host.is_key_down(vk.into());
                host.send(&[EXT_REPLY, if down { b'1' } else { b'0' }]);
            }
            b'j' => {
                self.ext_byte(host)?;
                self.enable_fabgl_sequences(false);
            }
            b'k' => {
                let kind = self.ext_byte(host)?;
                self.ext_byte(host)?;
                self.set_terminal_type(kind);
            }
            b'l' => {
                let colour = self.ext_byte(host)?;
                self.ext_byte(host)?;
                if let Some(&c) = colours::CLASSIC.get(usize::from(colour)) {
                    self.set_fg(c, host);
                }
            }
            b'm' => {
                let colour = self.ext_byte(host)?;
                self.ext_byte(host)?;
                if let Some(&c) = colours::CLASSIC.get(usize::from(colour)) {
                    self.set_bg(c, host);
                }
            }
            b'n' => {
                let style = self.ext_byte(host)?;
                let on = self.ext_byte(host)? != 0;
                self.ext_byte(host)?;

                let o = &mut self.opts;
                match style {
                    0 => o.bold = on,
                    1 => o.reduce_luminosity = on,
                    2 => o.italic = on,
                    3 => o.underline = on,
                    4 => o.blink = on,
                    5 => o.blank = on,
                    6 => o.invert = on,
                    _ => {}
                }

                host.canvas().glyph = self.opts;
            }
            b'Y' => {
                let ms = self.ext_int(host)?;
                self.ext_byte(host)?;
                self.delay_until = Some(Instant::now() + Duration::from_millis(ms.max(0) as u64));
                host.send(&[EXT_REPLY]);
            }
            EXT_USER => {
                let mut seq = Vec::new();
                while seq.len() < EXT_MAX_SUBCMD {
                    let c = self.ext_byte(host)?;
                    if c == EXT_END {
                        break;
                    }
                    seq.push(c);
                }

                self.user_sequence(&seq, host);
            }
            b'D' => {
                let mode = match self.ext_byte(host)? {
                    b'I' => GpioMode::Input,
                    b'O' => GpioMode::Output,
                    b'D' => GpioMode::OutputOpenDrain,
                    b'E' => GpioMode::InputOutputOpenDrain,
                    b'X' => GpioMode::InputOutput,
                    _ => GpioMode::Disabled,
                };

                let pin = self.ext_int(host)?;
                self.ext_byte(host)?;
                host.gpio_configure(pin, mode);
            }
            b'W' => {
                let level = self.ext_byte(host)?;
                let pin = self.ext_int(host)?;
                self.ext_byte(host)?;
                host.gpio_write(pin, matches!(level, 1 | b'1' | b'H'));
            }
            b'R' => {
                let pin = self.ext_int(host)?;
                self.ext_byte(host)?;
                let level = if host.gpio_read(pin) { b'1' } else { b'0' };
                host.send(&[EXT_REPLY, level]);
            }
            b'A' => {
                let bits = self.ext_int(host)?;
                self.ext_byte(host)?;
                let attenuation = self.ext_int(host)?;
                self.ext_byte(host)?;
                let pin = self.ext_int(host)?;
                self.ext_byte(host)?;

                host.adc_configure(bits, attenuation, pin);
            }
            b'C' => {
                let pin = self.ext_int(host)?;
                self.ext_byte(host)?;
                let v = host.adc_read(pin);
                host.send(&[EXT_REPLY, hex(v >> 8), hex(v >> 4), hex(v)]);
            }
            b'S' => {
                let waveform = self.ext_byte(host)?;
                self.ext_byte(host)?;
                let frequency = self.ext_int(host)? as u16;
                self.ext_byte(host)?;
                let duration = self.ext_int(host)? as u16;
                self.ext_byte(host)?;
                let volume = (self.ext_int(host)? & 0x7f) as u8;
                self.ext_byte(host)?;

                host.sound(waveform, frequency, duration, volume);
            }
            b'H' => {
                let show = self.ext_byte(host)? == b'1';
                self.ext_byte(host)?;
                host.show_mouse(show);
            }
            b'M' => {
                self.ext_byte(host)?;
                let (x, y, wheel, buttons) = host.mouse_status();
                host.send(&[
                    EXT_REPLY,
                    hex(x >> 8),
                    hex(x >> 4),
                    hex(x),
                    b';',
                    hex(y >> 8),
                    hex(y >> 4),
                    hex(y),
                    b';',
                    hex(wheel),
                    b';',
                    hex(i32::from(buttons)),
                ]);
            }
            b'G' => self.consume_fabgl_graphics(host)?,
            _ => {}
        }

        Some(())
    }

    /// FabGL's `consumeFabGLGraphicsSeq`: drawing on the canvas. An
    /// unknown command takes nothing more. FabGL's points, rectangles and
    /// sizes are 16-bit, so coordinates are cut to 16 bits.
    fn consume_fabgl_graphics<H: TermHost>(&mut self, host: &mut H) -> Option<()> {
        // extGetCmdParam: up to 15 letters.
        let mut cmd = Vec::new();
        while cmd.len() < EXT_MAX_SUBCMD - 1 {
            let Some(c) = self.ext_byte(host) else {
                self.wait = Wait::Name;
                return None;
            };
            if !c.is_ascii_alphabetic() {
                self.ext_next = Some(c);
                break;
            }
            cmd.push(c);
        }

        // `n` numbers, each followed by a separator (or the end code), as
        // 16-bit coordinates.
        let mut coords = |n: usize, t: &mut Self| -> Option<Vec<i32>> {
            (0..n)
                .map(|_| {
                    let v = t.ext_int(host)?;
                    t.ext_byte(host)?;
                    Some(i32::from(v as i16))
                })
                .collect()
        };

        match &cmd[..] {
            b"CLEAR" => {
                self.ext_byte(host)?;
                host.draw(Draw::Clear);
                self.canvas_region_screen = true;
            }
            // These only set the canvas's colours, which the terminal's
            // text is then drawn in (until its own colours are set again).
            b"BRUSH" | b"PEN" => {
                let mut rgb = [0u8; 3];
                for (i, c) in rgb.iter_mut().enumerate() {
                    // FabGL's RGB888(int, int, int) keeps the low byte.
                    *c = self.ext_int(host)? as u8;
                    if i < 2 {
                        self.ext_byte(host)?;
                    }
                }
                self.ext_byte(host)?;

                if cmd == b"PEN" {
                    host.canvas().pen = rgb;
                } else {
                    host.canvas().brush = rgb;
                }
            }
            b"PIXEL" => {
                let p = coords(2, self)?;
                host.draw(Draw::Pixel(p[0], p[1]));
            }
            b"SCROLL" => {
                let p = coords(2, self)?;
                self.canvas_scroll(p[0], p[1], host);
            }
            b"PENW" => {
                let w = self.ext_int(host)?;
                self.ext_byte(host)?;
                host.draw(Draw::PenWidth(w));
            }
            b"SPRITECOUNT" => {
                let n = self.ext_int(host)?;
                self.ext_byte(host)?;
                host.sprite(SpriteCmd::Count(n));
            }
            b"LINE" => {
                let p = coords(4, self)?;
                host.draw(Draw::Line(p[0], p[1], p[2], p[3]));
            }
            b"RECT" | b"FILLRECT" => {
                let p = coords(4, self)?;
                host.draw(Draw::Rect(p[0], p[1], p[2], p[3], cmd[0] == b'F'));
            }
            b"ELLIPSE" | b"FILLELLIPSE" => {
                let p = coords(4, self)?;
                host.draw(Draw::Ellipse(p[0], p[1], p[2], p[3], cmd[0] == b'F'));
            }
            b"PATH" | b"FILLPATH" => {
                // Up to 32 points; the end code after a y ends them.
                let mut points = Vec::new();
                while points.len() < 32 {
                    let x = self.ext_int(host)? as i16;
                    self.ext_byte(host)?;
                    let y = self.ext_int(host)? as i16;
                    points.push((i32::from(x), i32::from(y)));
                    if self.ext_byte(host)? == EXT_END {
                        break;
                    }
                }

                host.draw(Draw::Path(points, cmd[0] == b'F'));
            }
            b"SPRITEDEF" => {
                let index = self.ext_int(host)?;
                self.ext_byte(host)?;
                let width = self.ext_int(host)?;
                self.ext_byte(host)?;
                let height = self.ext_int(host)?;
                self.ext_byte(host)?;
                let format = self.ext_byte(host)?;
                self.ext_byte(host)?;

                let (format, bytes) = match format {
                    b'M' => {
                        let mut rgb = [0u8; 3];
                        for c in &mut rgb {
                            *c = self.ext_int(host)? as u8;
                            self.ext_byte(host)?;
                        }

                        let row = width.wrapping_add(7) / 8;
                        (Some(SpriteFormat::Mask(rgb)), row.wrapping_mul(height))
                    }
                    b'2' => (Some(SpriteFormat::Rgba2222), width.wrapping_mul(height)),
                    b'8' => (
                        Some(SpriteFormat::Rgba8888),
                        width.wrapping_mul(height).wrapping_mul(4),
                    ),
                    _ => (None, 0),
                };

                // Two hex digits a byte (FabGL's hex2digit, for any
                // character), until the end code; one more byte is read,
                // for it.
                let bytes = bytes.max(0) as usize;
                self.wait = Wait::Data(self.pos.saturating_add((bytes + 1).saturating_mul(2)));

                let mut data = Vec::new();
                for _ in 0..=bytes {
                    let hi = self.ext_byte(host)?;
                    if hi == EXT_END {
                        break;
                    }
                    let lo = self.ext_byte(host)?;
                    if lo == EXT_END {
                        data.push(hex_digit(hi) << 4);
                        break;
                    }
                    data.push(hex_digit(hi) << 4 | hex_digit(lo));
                }

                if let Some(format) = format {
                    data.resize(bytes, 0);
                    host.sprite(SpriteCmd::Define {
                        index,
                        width,
                        height,
                        format,
                        data,
                    });
                }
            }
            b"SPRITESET" => {
                let index = self.ext_int(host)?;
                self.ext_byte(host)?;
                let visible = self.ext_byte(host)? == b'V';
                self.ext_byte(host)?;
                let frame = self.ext_int(host)?;
                self.ext_byte(host)?;
                let x = self.ext_int(host)?;
                self.ext_byte(host)?;
                let y = self.ext_int(host)?;
                self.ext_byte(host)?;

                host.sprite(SpriteCmd::Set {
                    index,
                    visible,
                    frame,
                    x,
                    y,
                });
            }
            _ => {}
        }

        Some(())
    }

    /// FabGL's `Canvas::scroll`: the canvas's scrolling region down by
    /// `dy` pixels (up if negative), then right by `dx` (left if negative).
    fn canvas_scroll<H: TermHost>(&self, dx: i32, dy: i32, host: &mut H) {
        if dy != 0 {
            self.vscroll(dy, host);
        }
        if dx != 0 {
            let (x1, y1, x2, y2) = self.canvas_region(host);
            self.hscroll(x1, y1, x2, y2, dx, host);
        }
    }

    /// A 16-bit argument, low byte first, then the end code.
    fn ext_word<H: TermHost>(&mut self, host: &mut H) -> Option<i32> {
        let lo = self.ext_byte(host)?;
        let hi = self.ext_byte(host)?;
        self.ext_byte(host)?;
        Some(i32::from(u16::from_le_bytes([lo, hi])))
    }

    /// agon-vdp's `onUserSequence`.
    fn user_sequence<H: TermHost>(&mut self, seq: &[u8], host: &mut H) {
        match seq {
            b"Q!" => self.event = Some(TermEvent::Quit),
            b"S!" => self.event = Some(TermEvent::Suspend),
            [b'F', id @ ..] => {
                // agon-vdp's textToWord: up to 6 decimal digits, or -1 if
                // there are none; its font map's key is 16 bits, so the
                // number is cut to them (PLATFORM-VDP-BUGS.md).
                let id = if id.first().is_some_and(u8::is_ascii_digit) {
                    id.iter()
                        .take(6)
                        .take_while(|c| c.is_ascii_digit())
                        .fold(0u32, |n, &c| n * 10 + u32::from(c - b'0'))
                } else {
                    u32::MAX
                };

                if let Some(font) = host.font(id as u16) {
                    self.load_font(font, host);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn send_csi<H: TermHost>(&self, host: &mut H) {
        host.send(if self.ctrl_bits == 7 {
            b"\x1B["
        } else {
            b"\x9B"
        });
    }

    fn send_dcs<H: TermHost>(&self, host: &mut H) {
        host.send(if self.ctrl_bits == 7 {
            b"\x1BP"
        } else {
            b"\x90"
        });
    }

    pub(crate) fn send_ss3<H: TermHost>(&self, host: &mut H) {
        host.send(if self.ctrl_bits == 7 {
            b"\x1BO"
        } else {
            b"\x8F"
        });
    }

    fn enable_fabgl_sequences(&mut self, on: bool) {
        self.allow_fabgl = (self.allow_fabgl + if on { 1 } else { -1 }).max(0);
    }

    /// FabGL's `int_setTerminalType`: 0 ANSI/VT, then the emulated ones.
    /// An unknown type changes nothing.
    fn set_terminal_type(&mut self, kind: u8) {
        let Ok(info) = terminfo::by_type(kind) else {
            return;
        };

        self.ansi_mode = true;
        self.conformance_level = 4;
        self.term_info = info;

        if let Some(info) = info {
            self.insert_input(info.init);
        }
    }

    // ------------------------------------------------------------------
    // Layout and state.

    /// FabGL's `reset` (also `ESC c`).
    fn reset<H: TermHost>(&mut self, host: &mut H) {
        self.reset_requested = false;
        self.origin_mode = false;
        self.wraparound = true;
        self.insert_mode = false;
        self.new_line_mode = false;
        self.smooth_scroll = false;
        self.keypad_application = false;
        self.cursor_keys_mode = false;
        self.key_autorepeat = true;
        self.cursor_blinking = true;
        self.cursor_style = 0;
        self.allow_132 = false;
        self.reverse_wraparound = false;
        self.backarrow_key_mode = false;
        self.ansi_mode = true;
        self.vt52_graphics = false;
        self.allow_fabgl = 1;
        self.charset_index = 0;
        self.charsets = [1; 4];
        self.last_pressed_key = 0;
        self.blinking_text_visible = false;
        self.blinking_text_enabled = true;
        self.cursor_drawn = false;
        self.conv = terminfo::Converter::default();

        self.set_scrolling_region(1, self.rows, true);
        self.reset_tab_stops();

        self.opts = GlyphOptions {
            fill_background: true,
            ..GlyphOptions::default()
        };
        host.canvas().glyph = self.opts;

        // As FabGL: its paint options are reset first, so its
        // `reverseVideo(false)` then finds nothing to change, and the
        // canvas stays swapped (PLATFORM-VDP-BUGS.md).
        self.reverse_video = false;
        self.set_bg(self.default_bg, host);
        self.set_fg(self.default_fg, host);

        self.saved.clear();
        self.clear(host);
    }

    /// FabGL's `set132ColumnMode`: the font for 80 (or 132) columns and
    /// 25 rows.
    fn set_132_column_mode<H: TermHost>(&mut self, on: bool, host: &mut H) {
        let (w, h) = host.screen_size();
        if on {
            self.max_columns = Some(132);
            self.max_rows = Some(25);
        }

        let font = TermFont::preset(w, h, if on { 132 } else { 80 }, 25);
        self.load_font(font, host);
    }

    /// FabGL's `loadFont`: the layout follows the font, and the screen is
    /// cleared.
    fn load_font<H: TermHost>(&mut self, font: TermFont, host: &mut H) {
        let (w, h) = host.screen_size();

        // FabGL's CodePages::get: 437 unless it knows the font's.
        self.codepage = if font.codepage == 1252 { 1252 } else { 437 };
        host.set_codepage(self.codepage);

        self.columns = i32::from(w) / i32::from(font.width.max(1));
        self.rows = i32::from(h) / i32::from(font.height.max(1));
        self.font = font;

        if let Some(m) = self.max_columns
            && m < self.columns
        {
            self.columns = m;
        }
        if let Some(m) = self.max_rows
            && m < self.rows
        {
            self.rows = m;
        }

        self.columns = self.columns.max(1);
        self.rows = self.rows.max(1);

        self.tab_stops = vec![false; self.columns as usize];
        self.reset_tab_stops();

        self.map = Map::new(self.columns, self.rows, self.blank_cell());
        self.alt = None;
        self.alt_active = false;

        self.set_scrolling_region(1, self.rows, true);
        self.clear(host);
    }

    fn blank_cell(&self) -> Cell {
        Cell::new(b' ', self.fg, self.bg, self.opts)
    }

    /// FabGL's `int_clear`: the whole screen in the background colour.
    fn clear<H: TermHost>(&mut self, host: &mut H) {
        let (w, h) = host.screen_size();
        let brush = Self::actual_brush(host);
        let p = host.pixel(brush);
        host.fill_rect(0, 0, w, h, p);

        let blank = self.blank_cell();
        self.map.fill(blank);
    }

    fn reset_tab_stops(&mut self) {
        for (i, t) in self.tab_stops.iter_mut().enumerate() {
            *t = i > 0 && i % 8 == 0;
        }
    }

    /// Column 0 clears them all.
    fn set_tab_stop(&mut self, column: i32, set: bool) {
        if column == 0 {
            self.tab_stops.fill(false);
        } else if let Some(t) = self.tab_stops.get_mut((column - 1) as usize) {
            *t = set;
        }
    }

    fn next_tab_stop(&mut self) {
        let mut columns = self.columns;
        if self.cell(1, self.cursor_y).double_width() != 0 {
            columns /= 2;
        }

        let mut x = self.cursor_x;
        while x < columns {
            x += 1;
            if self.tab_stops[(x - 1) as usize] {
                break;
            }
        }

        self.set_cursor_pos(x, self.cursor_y);
    }

    pub(crate) fn cell(&self, x: i32, y: i32) -> Cell {
        self.map.row(y)[(x - 1) as usize]
    }

    fn set_cell(&mut self, x: i32, y: i32, cell: Cell) {
        self.map.row_mut(y)[(x - 1) as usize] = cell;
    }

    fn set_cursor_pos(&mut self, x: i32, y: i32) {
        self.cursor_x = x.clamp(1, self.columns);
        self.cursor_y = y.clamp(1, self.rows);
        self.past_last_col = false;
    }

    fn absolute_row(&self, y: i32) -> i32 {
        if self.origin_mode {
            // Not `clamp`, which would panic: the top may be below the
            // bottom.
            let y = y + self.scroll_top - 1;
            if y < self.scroll_top {
                self.scroll_top
            } else {
                y.min(self.scroll_down)
            }
        } else {
            y
        }
    }

    /// True if a scroll down is needed instead.
    fn move_up(&mut self) -> bool {
        if self.cursor_y == self.scroll_top {
            return true;
        }

        self.set_cursor_pos(self.cursor_x, self.cursor_y - 1);
        false
    }

    /// True if a scroll up is needed instead.
    fn move_down(&mut self) -> bool {
        if self.cursor_y == self.scroll_down || self.cursor_y == self.rows {
            return true;
        }

        self.set_cursor_pos(self.cursor_x, self.cursor_y + 1);
        false
    }

    /// Left or right, wrapping lines, within the scrolling region (FabGL's
    /// `move`).
    fn move_cursor(&mut self, offset: i32) {
        let pos = self.cursor_x - 1 + (self.cursor_y - 1) * self.columns + offset;
        let (mut x, mut y) = (pos % self.columns + 1, pos / self.columns + 1);

        if y < self.scroll_top {
            x = 1;
            y = self.scroll_top;
        }
        if y > self.scroll_down {
            x = self.columns;
            y = self.scroll_down;
        }

        self.set_cursor_pos(x, y);
    }

    fn set_scrolling_region(&mut self, top: i32, down: i32, reset_cursor: bool) {
        self.scroll_top = top.clamp(1, self.rows);
        self.scroll_down = down.clamp(1, self.rows);
        self.canvas_region_screen = false;

        if reset_cursor {
            let y = if self.origin_mode { self.scroll_top } else { 1 };
            self.set_cursor_pos(1, y);
        }
    }

    fn save_cursor(&mut self) {
        self.saved.push(SavedCursor {
            x: self.cursor_x,
            y: self.cursor_y,
            tab_stops: self.tab_stops.clone(),
            past_last_col: self.past_last_col,
            origin_mode: self.origin_mode,
            opts: self.opts,
            charset_index: self.charset_index,
            charsets: self.charsets,
        });
    }

    fn restore_cursor<H: TermHost>(&mut self, host: &mut H) {
        if let Some(s) = self.saved.pop() {
            self.cursor_x = s.x;
            self.cursor_y = s.y;
            self.past_last_col = s.past_last_col;
            self.origin_mode = s.origin_mode;
            if s.tab_stops.len() == self.tab_stops.len() {
                self.tab_stops = s.tab_stops;
            }
            self.opts = s.opts;
            host.canvas().glyph = self.opts;
            self.charset_index = s.charset_index;
            self.charsets = s.charsets;
        }
    }

    fn use_alternate_screen<H: TermHost>(&mut self, on: bool, host: &mut H) {
        if self.alt_active == on {
            return;
        }

        self.alt_active = on;
        let blank = self.blank_cell();
        let (columns, rows) = (self.columns, self.rows);
        let alt = self.alt.get_or_insert_with(|| AltScreen {
            map: Map::new(columns, rows, blank),
            x: 1,
            y: 1,
            top: 1,
            down: rows,
            cursor_blinking: true,
        });

        std::mem::swap(&mut alt.map, &mut self.map);
        std::mem::swap(&mut alt.x, &mut self.cursor_x);
        std::mem::swap(&mut alt.y, &mut self.cursor_y);
        std::mem::swap(&mut alt.top, &mut self.scroll_top);
        std::mem::swap(&mut alt.down, &mut self.scroll_down);
        std::mem::swap(&mut alt.cursor_blinking, &mut self.cursor_blinking);

        self.set_scrolling_region(self.scroll_top, self.scroll_down, false);
        self.past_last_col = false;
        self.refresh_all(host);
    }

    fn set_line_double_width<H: TermHost>(&mut self, row: i32, value: u8, host: &mut H) {
        for cell in self.map.row_mut(row) {
            *cell = cell.with_double_width(value);
        }

        self.refresh(1, row, self.columns, row, host);
    }

    fn char_width_at(&self, row: i32) -> i32 {
        let w = i32::from(self.font.width);
        if self.cell(1, row).double_width() != 0 {
            w * 2
        } else {
            w
        }
    }

    fn columns_at(&self, row: i32) -> i32 {
        if self.cell(1, row).double_width() != 0 {
            self.columns / 2
        } else {
            self.columns
        }
    }

    // ------------------------------------------------------------------
    // Characters and editing.

    /// Print what fits on the cursor's line of `text` (not empty): how many
    /// characters. As [`Self::set_char`] for each, or 0, doing nothing but
    /// wrap, if it has to be that.
    fn set_text<H: TermHost>(&mut self, text: &[u8], host: &mut H) -> usize {
        self.wrap(host);

        let (x, y) = (self.cursor_x, self.cursor_y);
        let font = &self.font;
        let canvas = *host.canvas();
        let o = canvas.glyph;
        let (sw, sh) = host.screen_size();
        let (sw, sh) = (i32::from(sw), i32::from(sh));

        if self.insert_mode
            || self.cell(x, y).double_width() != self.opts.double_width
            || !(4..=8).contains(&font.width)
            || o.italic
            || o.double_width != 0
            || !o.fill_background
            || self.columns * i32::from(font.width) > sw
            || y * i32::from(font.height) > sh
        {
            return 0;
        }

        let n = text.len().min((self.columns - x + 1) as usize);
        let text = &text[..n];
        let (pen, brush) = glyph_colours(o, canvas.pen, canvas.brush, canvas.swap);
        let line = TextPaint {
            x: ((x - 1) * i32::from(font.width)) as u16,
            y: ((y - 1) * i32::from(font.height)) as u16,
            text,
            font,
            blank: o.blank,
            underline: o.underline,
            pen: host.pixel(pen),
            brush: host.pixel(brush),
            bold: (o.bold && !o.blank).then(|| host.pixel(bold_colour(pen))),
        };
        if !host.paint_text(&line) {
            return 0;
        }

        // A line's cells all have its double width.
        let cell = self.blank_cell();
        let start = (x - 1) as usize;
        let cells = &mut self.map.row_mut(y)[start..start + n];
        for (to, &c) in cells.iter_mut().zip(text) {
            *to = cell.with_char(c);
        }

        if self.opts.blink {
            self.prev_blinking_text_enabled = true;
        }

        self.set_cursor_pos(x + n as i32, y);
        self.past_last_col = x + n as i32 > self.columns;
        n
    }

    /// Before a character: to the next line if the last one was in the last
    /// column. Whether that scrolled.
    fn wrap<H: TermHost>(&mut self, host: &mut H) -> bool {
        if !self.past_last_col || !self.wraparound {
            return false;
        }

        self.set_cursor_pos(1, self.cursor_y);
        let scrolls = self.move_down();
        if scrolls {
            self.scroll_up(host);
        }
        scrolls
    }

    /// FabGL's `makeGlyphItem` and `setChar`: `c` at the cursor, which
    /// moves on. True if the screen scrolled.
    fn set_char<H: TermHost>(&mut self, c: u8, host: &mut H) -> bool {
        let scrolled = self.wrap(host);

        if self.insert_mode {
            self.insert_at(self.cursor_x, self.cursor_y, 1, host);
        }

        let mut opts = self.opts;
        opts.double_width = self.cell(self.cursor_x, self.cursor_y).double_width();
        let cell = Cell::new(c, self.fg, self.bg, opts);
        self.set_cell(self.cursor_x, self.cursor_y, cell);

        // FabGL sets the canvas's options only if the line's double width
        // makes them differ from the current ones, and draws with whatever
        // else the canvas has (which the VDU processor may have changed).
        let differ = opts != self.opts;
        if differ {
            host.canvas().glyph = opts;
        }

        let fw = i32::from(self.font.width) * if opts.double_width != 0 { 2 } else { 1 };
        let x = (self.cursor_x - 1) * fw;
        let y = (self.cursor_y - 1) * i32::from(self.font.height);
        self.draw_glyph(x, y, c, host);
        if differ {
            host.canvas().glyph = self.opts;
        }

        if self.opts.blink {
            self.prev_blinking_text_enabled = true;
        }

        if self.cursor_x == self.columns {
            self.past_last_col = true;
        } else {
            self.set_cursor_pos(self.cursor_x + 1, self.cursor_y);
        }
        scrolled
    }

    fn insert_at<H: TermHost>(&mut self, column: i32, row: i32, count: i32, host: &mut H) {
        let count = count.min(self.columns);
        let cw = self.char_width_at(row);
        let fh = i32::from(self.font.height);
        let x2 = cw * self.columns_at(row) - 1;

        self.hscroll(
            (column - 1) * cw,
            (row - 1) * fh,
            x2,
            row * fh - 1,
            count * cw,
            host,
        );

        // FabGL sets the canvas's scrolling region to the row for this,
        // then back to the terminal's.
        self.canvas_region_screen = false;

        let cols = self.columns as usize;
        let blank = self.blank_cell();
        let row_cells = self.map.row_mut(row);
        let (column, count) = (column.max(1) as usize, count.max(0) as usize);
        let mut i = cols as isize - 1;
        while i >= (column + count) as isize - 1 {
            row_cells[i as usize] = row_cells[i as usize - count];
            i -= 1;
        }

        let blank = blank.with_double_width(row_cells[0].double_width());
        // FabGL writes on past the end of the row, into the next.
        for c in row_cells.iter_mut().skip(column - 1).take(count) {
            *c = blank;
        }
    }

    fn delete_at<H: TermHost>(&mut self, column: i32, row: i32, count: i32, host: &mut H) {
        let count = count.min(self.columns - column + 1);
        let cw = self.char_width_at(row);
        let fh = i32::from(self.font.height);
        let x2 = cw * self.columns_at(row) - 1;

        self.hscroll(
            (column - 1) * cw,
            (row - 1) * fh,
            x2,
            row * fh - 1,
            -count * cw,
            host,
        );

        // FabGL sets the canvas's scrolling region to the row for this,
        // then back to the terminal's.
        self.canvas_region_screen = false;

        let cols = self.columns as usize;
        let blank = self.blank_cell();
        let row_cells = self.map.row_mut(row);
        let (column, count) = (column as usize, count.max(0) as usize);
        let to_move = cols.saturating_sub(column + count - 1);
        for i in 0..to_move {
            row_cells[column - 1 + i] = row_cells[column - 1 + i + count];
        }

        let blank = blank.with_double_width(row_cells[0].double_width());
        for c in row_cells.iter_mut().skip(cols - count) {
            *c = blank;
        }
    }

    /// FabGL's `multilineInsertChar`: true if the screen scrolled.
    fn multiline_insert_char<H: TermHost>(&mut self, mut to_move: i32, host: &mut H) -> bool {
        let mut scrolled = false;
        let (mut col, mut row) = (self.cursor_x, self.cursor_y);
        if self.past_last_col {
            row += 1;
            col = 1;
        }

        // FabGL starts from an empty map item: character 0 in black on
        // black.
        let mut last_col_item =
            Cell::new(0, colours::BLACK, colours::BLACK, GlyphOptions::default());

        while to_move > 0 {
            if row > self.rows {
                break;
            }

            let last = self.cell(self.columns, row);
            self.insert_at(col, row, 1, host);
            if row > self.cursor_y {
                self.set_cell(1, row, last_col_item);
                self.refresh(1, row, 1, row, host);
            }

            last_col_item = last;
            to_move -= self.columns - col;
            col = 1;

            if to_move > 0 && row == self.scroll_down {
                scrolled = true;
                self.scroll_up(host);
                self.set_cursor_pos(self.cursor_x, self.cursor_y - 1);
            } else {
                row += 1;
            }
        }

        scrolled
    }

    /// FabGL's `multilineDeleteChar`.
    fn multiline_delete_char<H: TermHost>(&mut self, mut to_move: i32, host: &mut H) {
        let (mut col, mut row) = (self.cursor_x, self.cursor_y);
        if self.past_last_col {
            row += 1;
            col = 1;
        }

        if to_move == 0 && row <= self.rows {
            self.delete_at(col, row, 1, host);
        }

        while to_move > 0 && row <= self.rows {
            self.delete_at(col, row, 1, host);
            to_move -= self.columns - col;
            if to_move > 0 && row < self.rows {
                // The first character of the next row comes up.
                let next = self.cell(1, row + 1);
                self.set_cell(self.columns, row, next);
                self.refresh(self.columns, row, self.columns, row, host);
            }

            col = 1;
            row += 1;
        }
    }

    /// FabGL's `erase`: cursor coordinates; `keep_double` keeps lines'
    /// double width; `selective` spares protected characters.
    #[allow(clippy::too_many_arguments)]
    fn erase<H: TermHost>(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        c: u8,
        keep_double: bool,
        selective: bool,
        host: &mut H,
    ) {
        let x1 = (x1 - 1).clamp(0, self.columns - 1);
        let y1 = (y1 - 1).clamp(0, self.rows - 1);
        let x2 = (x2 - 1).clamp(0, self.columns - 1);
        let y2 = (y2 - 1).clamp(0, self.rows - 1);

        if c == b' ' && !selective {
            // As FabGL, at the width of the cursor's line's characters.
            let cw = self.char_width_at(self.cursor_y);
            let fh = i32::from(self.font.height);
            self.fill(x1 * cw, y1 * fh, (x2 + 1) * cw - 1, (y2 + 1) * fh - 1, host);
        }

        let opts = GlyphOptions {
            fill_background: true,
            ..GlyphOptions::default()
        };
        let blank = Cell::new(c, self.fg, self.bg, opts);

        for y in y1..=y2 {
            let cells = &mut self.map.row_mut(y + 1)[x1 as usize..=x2.max(x1 - 1) as usize];
            if !selective && !keep_double {
                cells.fill(blank);
                continue;
            }

            for cell in cells.iter_mut().filter(|c| !selective || !c.protected()) {
                *cell = if keep_double {
                    blank.with_double_width(cell.double_width())
                } else {
                    blank
                };
            }
        }

        if c != b' ' || selective {
            self.refresh(x1 + 1, y1 + 1, x2 + 1, y2 + 1, host);
        }
    }

    fn scroll_up<H: TermHost>(&mut self, host: &mut H) {
        let saved_down = self.scroll_down;

        // At the bottom row it always scrolls, even below the region.
        if self.cursor_y == self.rows {
            self.scroll_down = self.rows;
        }

        let fh = i32::from(self.font.height);
        self.vscroll(-fh, host);

        let blank = self.blank_cell();
        self.map.scroll_up(self.scroll_top, self.scroll_down, blank);

        self.scroll_down = saved_down;
    }

    fn scroll_down<H: TermHost>(&mut self, host: &mut H) {
        let fh = i32::from(self.font.height);
        self.vscroll(fh, host);

        let blank = self.blank_cell();
        self.map
            .scroll_down(self.scroll_top, self.scroll_down, blank);
    }

    fn scroll_up_at<H: TermHost>(&mut self, row: i32, host: &mut H) {
        let top = self.scroll_top;
        self.set_scrolling_region(row, self.scroll_down, false);
        self.scroll_up(host);
        self.set_scrolling_region(top, self.scroll_down, false);
    }

    fn scroll_down_at<H: TermHost>(&mut self, row: i32, host: &mut H) {
        let top = self.scroll_top;
        self.set_scrolling_region(row, self.scroll_down, false);
        self.scroll_down(host);
        self.set_scrolling_region(top, self.scroll_down, false);
    }

    // ------------------------------------------------------------------
    // Cursor and blinking.

    /// FabGL's `int_enableCursor`: the previous setting. As there, the
    /// cursor is not drawn while more input is waiting, which would only take
    /// it off again: it comes back after the last of it, or when it next
    /// blinks.
    fn enable_cursor<H: TermHost>(&mut self, on: bool, host: &mut H) -> bool {
        let prev = self.cursor_enabled;
        if self.cursor_enabled != on {
            self.cursor_enabled = on;
            let draw = if on {
                // Nothing waiting is read while suspended or delayed.
                !host.input_waiting()
                    || self.event == Some(TermEvent::Suspend)
                    || self.delay_until.is_some()
            } else {
                self.cursor_drawn
            };

            if draw {
                self.blink_cursor(host);
            }
        }

        prev
    }

    fn enable_blinking_text(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.blinking_text_enabled, on)
    }

    /// FabGL's `blinkCursor`: the cursor drawn or taken away, by swapping
    /// the colours in its cell (or the bottom two rows, or the left two
    /// columns).
    fn blink_cursor<H: TermHost>(&mut self, host: &mut H) {
        self.cursor_drawn = !self.cursor_drawn;
        let (fw, fh) = (i32::from(self.font.width), i32::from(self.font.height));
        let x = (self.cursor_x - 1) * fw;
        let y = (self.cursor_y - 1) * fh;

        match self.cursor_style {
            0..=2 => self.swap_rect(x, y, x + fw - 1, y + fh - 1, host),
            3..=4 => self.swap_rect(x, y + fh - 2, x + fw - 1, y + fh - 1, host),
            5..=6 => self.swap_rect(x, y, x + 1, y + fh - 1, host),
            _ => {}
        }
    }

    /// FabGL's `blinkText`.
    fn blink_text<H: TermHost>(&mut self, host: &mut H) {
        self.blinking_text_visible = !self.blinking_text_visible;
        let mut any = false;
        for y in 1..=self.rows {
            for x in 1..=self.columns {
                let cell = self.cell(x, y);
                if cell.blink() {
                    let cell = cell.with(Cell::BLANK, !self.blinking_text_visible);
                    self.set_cell(x, y, cell);
                    self.refresh(x, y, x, y, host);
                    any = true;
                }
            }
        }

        if !any {
            self.blinking_text_enabled = false;
        }
    }

    /// The blink timer (FabGL's `blinkTimerFunc`, every 500ms): call when
    /// due; returns when it is next due. Nothing blinks while a sequence
    /// is being read (FabGL's terminal is busy then).
    pub(crate) fn tick<H: TermHost>(&mut self, now: Instant, host: &mut H) -> Instant {
        while now >= self.next_blink {
            self.next_blink += BLINK_PERIOD;
            if self.next_blink <= now {
                self.next_blink = now + BLINK_PERIOD;
            }

            if self.input.is_empty() {
                if self.cursor_enabled && self.cursor_blinking {
                    self.blink_cursor(host);
                }
                if self.blinking_text_enabled {
                    self.blink_text(host);
                }
            }
        }

        self.next_blink
    }

    // ------------------------------------------------------------------
    // Drawing (FabGL's canvas and display controller).

    /// The colour fills use: the canvas's brush, or its pen when swapped
    /// (FabGL's `getActualBrushColor`).
    fn actual_brush<H: TermHost>(host: &mut H) -> Rgb {
        let c = host.canvas();
        if c.swap { c.pen } else { c.brush }
    }

    /// DECSCNM: reverse video, which swaps the colours on the whole screen.
    fn set_reverse_video<H: TermHost>(&mut self, on: bool, host: &mut H) {
        if self.reverse_video != on {
            self.reverse_video = on;
            host.canvas().swap = on;
            let (w, h) = host.screen_size();
            self.swap_rect(0, 0, i32::from(w) - 1, i32::from(h) - 1, host);
        }
    }

    fn set_fg<H: TermHost>(&mut self, c: Rgb, host: &mut H) {
        self.fg = c;
        host.canvas().pen = c;
    }

    fn set_bg<H: TermHost>(&mut self, c: Rgb, host: &mut H) {
        self.bg = c;
        host.canvas().brush = c;
    }

    /// Fill a rectangle (inclusive) with the actual brush colour.
    fn fill<H: TermHost>(&self, x1: i32, y1: i32, x2: i32, y2: i32, host: &mut H) {
        let (w, h) = host.screen_size();
        let x1 = x1.clamp(0, i32::from(w) - 1);
        let y1 = y1.clamp(0, i32::from(h) - 1);
        let x2 = x2.min(i32::from(w) - 1);
        let y2 = y2.min(i32::from(h) - 1);
        if x2 < x1 || y2 < y1 {
            return;
        }

        let brush = Self::actual_brush(host);
        let p = host.pixel(brush);
        host.fill_rect(
            x1 as u16,
            y1 as u16,
            (x2 - x1 + 1) as u16,
            (y2 - y1 + 1) as u16,
            p,
        );
    }

    /// FabGL's `swapFGBG`: in a rectangle (inclusive), pixels of the
    /// canvas's pen colour become its brush's, and the other way.
    fn swap_rect<H: TermHost>(&self, x1: i32, y1: i32, x2: i32, y2: i32, host: &mut H) {
        let (w, h) = host.screen_size();
        let x1 = x1.clamp(0, i32::from(w) - 1);
        let y1 = y1.clamp(0, i32::from(h) - 1);
        let x2 = x2.clamp(0, i32::from(w) - 1);
        let y2 = y2.clamp(0, i32::from(h) - 1);

        let c = *host.canvas();
        let pen = host.pixel(c.pen);
        let brush = host.pixel(c.brush);

        if x2 >= x1 && y2 >= y1 {
            let (w, h) = ((x2 - x1 + 1) as u16, (y2 - y1 + 1) as u16);
            host.swap_pixels(x1 as u16, y1 as u16, w, h, pen, brush);
        }
    }

    /// The canvas's scrolling region (inclusive): the scrolling region's
    /// rows, across the screen, or the whole screen after `ESC _ G CLEAR`.
    fn canvas_region<H: TermHost>(&self, host: &mut H) -> (i32, i32, i32, i32) {
        let (w, h) = host.screen_size();
        let (w, h) = (i32::from(w), i32::from(h));

        if self.canvas_region_screen {
            return (0, 0, w - 1, h - 1);
        }

        let fh = i32::from(self.font.height);
        (
            0,
            (self.scroll_top - 1) * fh,
            w - 1,
            self.scroll_down * fh - 1,
        )
    }

    /// Scroll the canvas's scrolling region by `dy` pixels (negative up),
    /// filling with the actual brush colour (FabGL's `vScroll`).
    fn vscroll<H: TermHost>(&self, dy: i32, host: &mut H) {
        let (_, h) = host.screen_size();
        let (x1, y1, x2, y2) = self.canvas_region(host);
        let y2 = y2.min(i32::from(h) - 1);
        let height = y2 - y1 + 1;
        let width = x2 - x1 + 1;
        if height <= 0 || width <= 0 || dy == 0 {
            return;
        }

        let n = dy.abs().min(height);
        if n < height {
            let (from, to) = if dy < 0 { (y1 + n, y1) } else { (y1, y1 + n) };
            // The region is across the screen; the rows the move leaves
            // unspecified are the strip filled below.
            host.move_rows(from as u16, (height - n) as u16, to as u16);
        }

        let fill_y = if dy < 0 { y2 - n + 1 } else { y1 };
        self.fill(x1, fill_y, x2, fill_y + n - 1, host);
    }

    /// Scroll the rectangle (inclusive) by `dx` pixels (negative left),
    /// filling with the actual brush colour (FabGL's `hScroll`).
    fn hscroll<H: TermHost>(&self, x1: i32, y1: i32, x2: i32, y2: i32, dx: i32, host: &mut H) {
        let (w, h) = host.screen_size();
        let x2 = x2.min(i32::from(w) - 1);
        let y2 = y2.min(i32::from(h) - 1);
        let width = x2 - x1 + 1;
        if width <= 0 || y2 < y1 || dx == 0 {
            return;
        }

        let n = dx.abs().min(width);
        let rows = (y2 - y1 + 1) as u16;
        if n < width {
            let (from, to) = if dx < 0 { (x1 + n, x1) } else { (x1, x1 + n) };
            host.copy_rect(
                from as u16,
                y1 as u16,
                (width - n) as u16,
                rows,
                to as u16,
                y1 as u16,
            );
        }

        let fill_x = if dx < 0 { x2 - n + 1 } else { x1 };
        self.fill(fill_x, y1, fill_x + n - 1, y2, host);
    }

    /// FabGL's `refresh`: draw cells (1-based, inclusive) again from the
    /// map. In agon-vdp it draws nothing (PLATFORM-VDP-BUGS.md): screens
    /// redrawn from the map (the alternate screen, DECALN, double width
    /// lines, blinking text and the like) stay as they were.
    fn refresh<H: TermHost>(&self, _x1: i32, _y1: i32, _x2: i32, _y2: i32, _host: &mut H) {}

    fn refresh_all<H: TermHost>(&self, host: &mut H) {
        self.refresh(1, 1, self.columns, self.rows, host);
    }

    /// Draw character `ch` at `x, y` with the canvas's options and colours
    /// (FabGL's `Canvas::drawGlyph`).
    fn draw_glyph<H: TermHost>(&self, x: i32, y: i32, ch: u8, host: &mut H) {
        let c = *host.canvas();
        let (sw, sh) = host.screen_size();
        let font = &self.font;

        draw_glyph(
            host,
            &GlyphDraw {
                x,
                y,
                width: font.width,
                height: font.height,
                opts: c.glyph,
                pen: c.pen,
                brush: c.brush,
                swap: c.swap,
                clip: (0, 0, i32::from(sw) - 1, i32::from(sh) - 1),
            },
            |i| font.byte(ch, i),
        );
    }
}

/// FabGL's display controller state that drawing uses (its `PaintState`).
/// agon-vdp's terminal and VDU processor share it, as they share FabGL's
/// display controller, and each sets only what it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FabCanvas {
    pub pen: Rgb,
    pub brush: Rgb,
    pub glyph: GlyphOptions,
    /// FabGL's `PaintOptions::swapFGBG`.
    pub swap: bool,
}

impl Default for FabCanvas {
    fn default() -> Self {
        FabCanvas {
            pen: [255, 255, 255],
            brush: colours::BLACK,
            glyph: GlyphOptions {
                fill_background: true,
                ..GlyphOptions::default()
            },
            swap: false,
        }
    }
}

impl GlyphOptions {
    /// Whether these draw a glyph other than plainly (agon-vdp's VDU text
    /// draws with them when the terminal leaves them set).
    pub(crate) fn styled(&self) -> bool {
        self.bold
            || self.reduce_luminosity
            || self.italic
            || self.invert
            || self.blank
            || self.underline
            || self.double_width != 0
    }
}

/// A glyph to draw: `width` x `height` at `x, y`, clipped to `clip`
/// (inclusive).
pub(crate) struct GlyphDraw {
    pub x: i32,
    pub y: i32,
    pub width: u8,
    pub height: u8,
    pub opts: GlyphOptions,
    pub pen: Rgb,
    pub brush: Rgb,
    pub swap: bool,
    pub clip: (i32, i32, i32, i32),
}

/// A glyph as [`TermHost::paint_cell`] paints it: at most 8 pixels wide.
pub(crate) struct CellPaint<'a> {
    pub x: u16,
    pub y: u16,
    pub width: u8,
    /// Its rows, the leftmost pixel in the highest bit, and none set past its
    /// width.
    pub rows: &'a [u8],
    /// The pixel values of its set pixels, of the others (left as they are if
    /// `None`), and of each just right of a set one, in bold.
    pub pen: u8,
    pub brush: Option<u8>,
    pub bold: Option<u8>,
}

/// Characters side by side as [`TermHost::paint_text`] paints them, all of
/// them on the screen, with a font 4 to 8 pixels wide.
pub(crate) struct TextPaint<'a> {
    pub x: u16,
    pub y: u16,
    pub text: &'a [u8],
    pub font: &'a TermFont,
    pub blank: bool,
    pub underline: bool,
    /// Pixel values, as [`CellPaint`]'s.
    pub pen: u8,
    pub brush: u8,
    pub bold: Option<u8>,
}

impl TextPaint<'_> {
    /// Row `r` of character `c`, as [`CellPaint`]'s rows.
    #[inline(always)]
    pub(crate) fn glyph_row(&self, c: u8, r: usize) -> u8 {
        let all = !0 << (8 - self.font.width);
        if self.blank {
            0
        } else if self.underline && r + 1 == usize::from(self.font.height) {
            all
        } else {
            self.font.byte(c, r) & all
        }
    }
}

/// The tallest glyph [`paint_glyph`] takes: more than FabGL's fonts.
const MAX_PAINTED_ROWS: usize = 24;

/// Draw a glyph as [`draw_glyph`], but through [`TermHost::paint_cell`];
/// `false`, drawing nothing, if it can't be: if it is wide, tall, italic, in
/// double width, or not all inside the clipping rectangle.
fn paint_glyph<H: TermHost>(host: &mut H, g: &GlyphDraw, byte: &impl Fn(usize) -> u8) -> bool {
    let o = g.opts;
    let (clip_x1, clip_y1, clip_x2, clip_y2) = g.clip;
    let height = usize::from(g.height);

    if !(1..=8).contains(&g.width)
        || height > MAX_PAINTED_ROWS
        || o.italic
        || o.double_width != 0
        || o.blank && !o.fill_background
        || g.x < clip_x1
        || g.y < clip_y1
        || g.x + i32::from(g.width) - 1 > clip_x2
        || g.y + i32::from(g.height) - 1 > clip_y2
    {
        return false;
    }

    let all = !0 << (8 - g.width);
    let mut rows = [0; MAX_PAINTED_ROWS];
    let rows = &mut rows[..height];

    if !o.blank {
        for (i, row) in rows.iter_mut().enumerate() {
            *row = byte(i) & all;
        }

        if o.underline
            && let Some(row) = rows.last_mut()
        {
            *row = all;
        }
    }

    let (pen, brush) = g.colours();
    let cell = CellPaint {
        x: g.x as u16,
        y: g.y as u16,
        width: g.width,
        rows,
        pen: host.pixel(pen),
        brush: o.fill_background.then(|| host.pixel(brush)),
        bold: o.bold.then(|| host.pixel(bold_colour(pen))),
    };
    host.paint_cell(&cell)
}

impl GlyphDraw {
    /// The colours of its set pixels and of the others.
    fn colours(&self) -> (Rgb, Rgb) {
        glyph_colours(self.opts, self.pen, self.brush, self.swap)
    }
}

/// The colours of a glyph's set pixels and of the others.
fn glyph_colours(opts: GlyphOptions, mut pen: Rgb, mut brush: Rgb, swap: bool) -> (Rgb, Rgb) {
    if opts.invert ^ swap {
        std::mem::swap(&mut pen, &mut brush);
    }

    if opts.reduce_luminosity {
        pen = pen.map(|c| c.min(128));
    }

    (pen, brush)
}

/// The colour bold text's extra pixels are in.
fn bold_colour(pen: Rgb) -> Rgb {
    pen.map(|c| c / 2 + 1)
}

/// FabGL's `genericDrawGlyph_full` (which gives the same pixels as its
/// `_light` version, where that is used). `byte(i)` is byte `i` of the
/// glyph's data: rows of `(width + 7) / 8` bytes.
pub(crate) fn draw_glyph<H: TermHost>(host: &mut H, g: &GlyphDraw, byte: impl Fn(usize) -> u8) {
    let (x, y) = (g.x, g.y);
    let (clip_x1, clip_y1, clip_x2, clip_y2) = g.clip;
    if x > clip_x2 || y > clip_y2 || paint_glyph(host, g, &byte) {
        return;
    }

    let (width, height) = (i32::from(g.width), i32::from(g.height));
    let row_bytes = usize::from(g.width).div_ceil(8);
    let o = g.opts;

    // Double height halves: each glyph row twice.
    let src_row = |r: i32| -> i32 {
        match o.double_width {
            2 => r >> 1,
            3 => (height >> 1) + (r >> 1),
            _ => r,
        }
    };

    let mut skew = 0;
    let (skew_h1, skew_h2) = (height / 3, height / 3 * 2);
    if o.italic {
        skew = 2;
    }

    let mut x_count = width;
    if x + x_count + skew > clip_x2 + 1 {
        x_count = clip_x2 + 1 - x - skew;
    }
    let y_count = height.min(clip_y2 + 1 - y);

    let (pen, brush) = g.colours();
    let pen_p = host.pixel(pen);
    let brush_p = host.pixel(brush);
    let bold_p = host.pixel(bold_colour(pen));

    // The span of the row drawn: up to two pixels' skew and double width.
    let span_w = ((width * if o.double_width != 0 { 2 } else { 1 }) + skew)
        .min(clip_x2 + 1 - x)
        .max(0);
    let mut row = vec![0u8; span_w as usize];
    for r in 0..y_count {
        let dest_y = y + r;
        if dest_y < clip_y1 || row.is_empty() {
            if o.italic && (r == skew_h1 || r == skew_h2) {
                skew -= 1;
            }
            continue;
        }

        host.read_span(x as u16, dest_y as u16, &mut row);
        let set = |ax: i32, p: u8, row: &mut Vec<u8>| {
            if ax >= clip_x1
                && let Some(px) = row.get_mut((ax - x) as usize)
            {
                *px = p;
            }
        };

        let mut prev_set = false;
        if o.underline && r == height - 1 {
            let mut ax = x + skew;
            for _ in 0..x_count.max(0) {
                if ax > clip_x2 {
                    break;
                }

                let p = if o.blank { brush_p } else { pen_p };
                set(ax, p, &mut row);
                if o.double_width != 0 {
                    ax += 1;
                    if ax > clip_x2 {
                        break;
                    }
                    set(ax, p, &mut row);
                }

                ax += 1;
            }
        } else {
            let sr = src_row(r) as usize;
            let mut ax = x + skew;
            for gx in 0..x_count.max(0) {
                if ax > clip_x2 {
                    break;
                }

                let gx = gx as usize;
                let bits = byte(sr * row_bytes + (gx >> 3));

                if (bits << (gx & 7)) & 0x80 != 0 && !o.blank {
                    set(ax, pen_p, &mut row);
                    prev_set = true;
                } else if o.bold && prev_set {
                    set(ax, bold_p, &mut row);
                    prev_set = false;
                } else if o.fill_background {
                    set(ax, brush_p, &mut row);
                    prev_set = false;
                } else {
                    prev_set = false;
                }

                if o.double_width != 0 {
                    ax += 1;
                    if ax > clip_x2 {
                        break;
                    }
                    if o.fill_background {
                        set(ax, if prev_set { pen_p } else { brush_p }, &mut row);
                    } else if prev_set {
                        set(ax, pen_p, &mut row);
                    }
                }

                ax += 1;
            }
        }

        host.write_span(x as u16, dest_y as u16, &row);
        if o.italic && (r == skew_h1 || r == skew_h2) {
            skew -= 1;
        }
    }
}
#[cfg(test)]
mod tests;
