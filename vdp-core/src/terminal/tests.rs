use super::*;
use crate::keyboard::{KeyItem, Modifiers, vk};

/// A screen of RGB222 pixels (packed as `Rgb222`: r, g, b from bit 0).
struct Host {
    w: u16,
    h: u16,
    px: Vec<u8>,
    sent: Vec<u8>,
    bells: usize,
    leds: Leds,
    fonts: Vec<(u16, TermFont)>,
    canvas: FabCanvas,
    codepage: u16,
    draws: Vec<Draw>,
    sprites: Vec<SpriteCmd>,
    calls: Vec<String>,
}

impl Host {
    fn new(w: u16, h: u16) -> Self {
        Host {
            w,
            h,
            px: vec![0xFF; usize::from(w) * usize::from(h)],
            sent: Vec::new(),
            bells: 0,
            leds: Leds::default(),
            fonts: Vec::new(),
            canvas: FabCanvas::default(),
            codepage: 1252,
            draws: Vec::new(),
            sprites: Vec::new(),
            calls: Vec::new(),
        }
    }

    fn at(&self, x: i32, y: i32) -> u8 {
        self.px[y as usize * usize::from(self.w) + x as usize]
    }
}

impl TermHost for Host {
    fn screen_size(&self) -> (u16, u16) {
        (self.w, self.h)
    }

    fn pixel(&self, c: Rgb) -> u8 {
        (c[0] >> 6) | (c[1] >> 6) << 2 | (c[2] >> 6) << 4
    }

    fn write_span(&mut self, x: u16, y: u16, p: &[u8]) {
        let i = usize::from(y) * usize::from(self.w) + usize::from(x);
        self.px[i..i + p.len()].copy_from_slice(p);
    }

    fn read_span(&mut self, x: u16, y: u16, p: &mut [u8]) {
        let i = usize::from(y) * usize::from(self.w) + usize::from(x);
        p.copy_from_slice(&self.px[i..i + p.len()]);
    }

    fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        for yy in y..y + h {
            let i = usize::from(yy) * usize::from(self.w) + usize::from(x);
            self.px[i..i + usize::from(w)].fill(pixel);
        }
    }

    fn copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
        let mut rows = Vec::new();
        for yy in 0..h {
            let mut r = vec![0; usize::from(w)];
            self.read_span(sx, sy + yy, &mut r);
            rows.push(r);
        }

        for (yy, r) in rows.iter().enumerate() {
            self.write_span(dx, dy + yy as u16, r);
        }
    }

    fn send(&mut self, data: &[u8]) {
        self.sent.extend_from_slice(data);
    }

    fn bell(&mut self) {
        self.bells += 1;
    }

    fn leds(&self) -> Leds {
        self.leds
    }

    fn set_leds(&mut self, leds: Leds) {
        self.leds = leds;
    }

    fn is_key_down(&mut self, key: u16) -> bool {
        key == vk::F1
    }

    fn canvas(&mut self) -> &mut FabCanvas {
        &mut self.canvas
    }

    fn set_codepage(&mut self, codepage: u16) {
        self.codepage = codepage;
    }

    fn draw(&mut self, cmd: Draw) {
        self.draws.push(cmd);
    }

    fn sprite(&mut self, cmd: SpriteCmd) {
        self.sprites.push(cmd);
    }

    fn sound(&mut self, waveform: u8, frequency: u16, duration: u16, volume: u8) {
        self.calls.push(format!(
            "sound {} {frequency} {duration} {volume}",
            waveform as char
        ));
    }

    fn gpio_configure(&mut self, pin: i32, mode: GpioMode) {
        self.calls.push(format!("gpio {pin} {mode:?}"));
    }

    fn gpio_write(&mut self, pin: i32, high: bool) {
        self.calls.push(format!("write {pin} {high}"));
    }

    fn gpio_read(&mut self, pin: i32) -> bool {
        pin == 4
    }

    fn adc_configure(&mut self, bits: i32, attenuation: i32, pin: i32) {
        self.calls.push(format!("adc {bits} {attenuation} {pin}"));
    }

    fn adc_read(&mut self, pin: i32) -> i32 {
        if pin == 36 { 0x0A0 } else { -1 }
    }

    fn show_mouse(&mut self, show: bool) {
        self.calls.push(format!("mouse {show}"));
    }

    fn mouse_status(&mut self) -> (i32, i32, i32, u8) {
        (0x13F, 0xEF, -1, 5)
    }

    fn font(&self, id: u16) -> Option<TermFont> {
        self.fonts
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, f)| f.clone())
    }
}

fn term() -> (Terminal, Host) {
    let mut h = Host::new(640, 480);
    let t = Terminal::new(&mut h);

    // FabGL's XON, at the start.
    assert_eq!(h.sent, [0x11]);
    h.sent.clear();
    (t, h)
}

fn write(t: &mut Terminal, h: &mut Host, s: &[u8]) -> Vec<TermEvent> {
    s.iter().filter_map(|&c| t.write(c, h)).collect()
}

/// Row `y` (1-based) of the map, trailing spaces trimmed.
fn line(t: &Terminal, y: i32) -> String {
    let s: String = (1..=t.columns)
        .map(|x| char::from(t.cell(x, y).ch()))
        .collect();
    s.trim_end().to_string()
}

fn pos(t: &Terminal) -> (i32, i32) {
    (t.cursor_x, t.cursor_y)
}

#[test]
fn layout_follows_the_screen() {
    let (t, h) = term();
    assert_eq!((t.columns, t.rows), (80, 25));
    assert_eq!((t.font.width, t.font.height), (8, 19));

    // Cleared to black, cursor on at the top left.
    assert!(t.cursor_enabled);
    assert_eq!(pos(&t), (1, 1));
    assert_eq!(h.at(639, 479), 0);

    for (w, hh, cols, rows) in [
        (320, 240, 80, 40),
        (512, 384, 85, 48),
        (800, 600, 100, 31),
        (640, 240, 80, 30),
    ] {
        let mut h = Host::new(w, hh);
        let t = Terminal::new(&mut h);
        assert_eq!((t.columns, t.rows), (cols, rows), "{w}x{hh}");
    }
}

#[test]
fn text_wraps_and_scrolls() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"Hello\r\nworld");
    assert_eq!(line(&t, 1), "Hello");
    assert_eq!(line(&t, 2), "world");
    assert_eq!(pos(&t), (6, 2));

    // The 80th character leaves the cursor in the last column; the 81st
    // wraps.
    write(&mut t, &mut h, b"\r");
    write(&mut t, &mut h, &[b'x'; 80]);
    assert_eq!(pos(&t), (80, 2));
    write(&mut t, &mut h, b"y");
    assert_eq!(pos(&t), (2, 3));
    assert_eq!(line(&t, 3), "y");

    // A line feed at the bottom scrolls.
    write(&mut t, &mut h, b"\x1b[25;1Hbottom\n");
    assert_eq!(line(&t, 24), "bottom");
    assert_eq!(line(&t, 1), "x".repeat(80));
}

#[test]
fn glyphs_are_drawn() {
    let (mut t, mut h) = term();
    // Cursor off, so it does not change the pixels.
    write(&mut t, &mut h, b"\x1b[?25l\x1b[31;44mA");

    let red = h.pixel(colours::CLASSIC[1]);
    let blue = h.pixel(colours::CLASSIC[4]);
    let cell: Vec<u8> = (0..19)
        .flat_map(|y| (0..8).map(move |x| (x, y)))
        .map(|(x, y)| h.at(x, y))
        .collect();

    assert!(cell.contains(&red));
    assert!(cell.contains(&blue));
    assert!(cell.iter().all(|&p| p == red || p == blue));

    // The next cell is untouched background.
    assert_eq!(h.at(8, 0), 0);
}

#[test]
fn cursor_movement_and_erase() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[5;10H");
    assert_eq!(pos(&t), (10, 5));

    write(&mut t, &mut h, b"\x1b[2A\x1b[3C");
    assert_eq!(pos(&t), (13, 3));

    write(&mut t, &mut h, b"\x1b[B\x1b[20D");
    assert_eq!(pos(&t), (1, 4));

    write(&mut t, &mut h, b"\x1b[99;99f");
    assert_eq!(pos(&t), (80, 25));

    write(&mut t, &mut h, b"\x1b[H0123456789\x1b[5G\x1b[K");
    assert_eq!(line(&t, 1), "0123");

    write(&mut t, &mut h, b"\x1b[1K");
    assert_eq!(line(&t, 1), "");

    write(&mut t, &mut h, b"\x1b[3;1Habc\x1b[2J");
    assert_eq!(line(&t, 3), "");
}

#[test]
fn insert_and_delete() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"abcdef\x1b[3G\x1b[2@");
    assert_eq!(line(&t, 1), "ab  cdef");

    write(&mut t, &mut h, b"\x1b[3P");
    assert_eq!(line(&t, 1), "abdef");

    write(&mut t, &mut h, b"\x1b[2X");
    assert_eq!(line(&t, 1), "ab  f");

    write(&mut t, &mut h, b"\r\n2\r\n3\x1b[2;1H\x1b[L");
    assert_eq!(
        (line(&t, 2), line(&t, 3), line(&t, 4)),
        ("".into(), "2".into(), "3".into())
    );

    write(&mut t, &mut h, b"\x1b[M");
    assert_eq!(line(&t, 2), "2");

    // Insert mode.
    write(&mut t, &mut h, b"\x1b[1;1H\x1b[4hXY\x1b[4l");
    assert_eq!(line(&t, 1), "XYab  f");
}

#[test]
fn scrolling_region() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"1\r\n2\r\n3\r\n4\x1b[2;3r");
    assert_eq!(pos(&t), (1, 1));

    write(&mut t, &mut h, b"\x1b[3;1H\n");
    assert_eq!(
        (line(&t, 1), line(&t, 2), line(&t, 3), line(&t, 4)),
        ("1".into(), "3".into(), "".into(), "4".into())
    );

    // Reverse index at the top of the region.
    write(&mut t, &mut h, b"\x1b[2;1H\x1bM");
    assert_eq!((line(&t, 2), line(&t, 3)), ("".into(), "3".into()));
}

#[test]
fn tabs() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\t");
    assert_eq!(pos(&t), (9, 1));

    write(&mut t, &mut h, b"\x1b[3G\x1bH\r\t");
    assert_eq!(pos(&t), (3, 1));

    write(&mut t, &mut h, b"\x1b[3g\r\t");
    assert_eq!(pos(&t), (80, 1));
}

#[test]
fn replies() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[5;10H\x1b[6n");
    assert_eq!(h.sent, b"\x1b[5;10R");
    h.sent.clear();

    write(&mut t, &mut h, b"\x1b[5n\x1b[c\x1bZ");
    assert_eq!(h.sent, b"\x1b[0n\x1b[?64;1;6;22c\x1b[?64;1;6;22c");
    h.sent.clear();

    // DECRQSS for the conformance level.
    write(&mut t, &mut h, b"\x1bP$q\"p\x1b\\");
    assert_eq!(h.sent, b"\x1bP1$r64;1\"p\x1b\\");
    h.sent.clear();

    // 8-bit controls.
    write(&mut t, &mut h, b"\x1b G\x1b[5n");
    assert_eq!(h.sent, b"\x9b0n");
}

#[test]
fn control_characters_inside_sequences() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"ab\x1b[\r5;5H");
    assert_eq!(pos(&t), (5, 5));

    write(&mut t, &mut h, b"\x1b[\x07H");
    assert_eq!(h.bells, 1);
    assert_eq!(pos(&t), (1, 1));
}

#[test]
fn sgr_attributes_and_colours() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[1;3;4;5;7;8m");
    let o = t.opts;
    assert!(o.bold && o.italic && o.underline && o.blink && o.invert && o.blank);

    write(&mut t, &mut h, b"\x1b[0;93;104m");
    assert_eq!(
        t.opts,
        GlyphOptions {
            fill_background: true,
            ..GlyphOptions::default()
        }
    );
    assert_eq!((t.fg, t.bg), (colours::CLASSIC[11], colours::CLASSIC[12]));

    write(&mut t, &mut h, b"\x1b[39;49m");
    assert_eq!((t.fg, t.bg), (colours::WHITE, colours::BLACK));
}

#[test]
fn colours_256_and_true_colour() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[38;5;196;48;5;21m");
    assert_eq!((t.fg, t.bg), ([255, 0, 0], [0, 0, 255]));

    write(&mut t, &mut h, b"\x1b[38;5;1m");
    assert_eq!(t.fg, colours::CLASSIC[1]);

    write(&mut t, &mut h, b"\x1b[38;2;0;200;100;48;2;250;250;250;1m");
    assert_eq!((t.fg, t.bg), ([0, 170, 85], [255, 255, 255]));
    assert!(t.opts.bold);

    // Cut short: the rest is not read as codes of their own.
    write(&mut t, &mut h, b"\x1b[0;38;5m");
    assert_eq!(t.fg, colours::WHITE);
    assert!(!t.opts.blink);

    write(&mut t, &mut h, b"\x1b[38;2;1;5m");
    assert_eq!(t.fg, colours::WHITE);
    assert!(!t.opts.blink);

    // Drawn in the nearest colour.
    write(&mut t, &mut h, b"\x1b[?25l\x1b[H\x1b[48;5;46m ");
    assert_eq!(h.at(0, 0), h.pixel([0, 255, 0]));
}

#[test]
fn dec_graphics_and_charsets() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b(0lqk\x1b(Bq\x0eq\x1b)0\x0eq\x0fq");
    assert_eq!(
        (1..=7).map(|x| t.cell(x, 1).ch()).collect::<Vec<_>>(),
        [218, 196, 191, b'q', b'q', 196, b'q']
    );
}

#[test]
fn save_restore_and_alternate_screen() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"main\x1b[3;4H\x1b7\x1b[H\x1b8");
    assert_eq!(pos(&t), (4, 3));

    // The other screen has its own cursor, at first at the top left.
    write(&mut t, &mut h, b"\x1b[?1049halt");
    assert_eq!(line(&t, 1), "alt");

    write(&mut t, &mut h, b"\x1b[?1049l");
    assert_eq!(line(&t, 1), "main");
    assert_eq!(pos(&t), (4, 3));
}

#[test]
fn origin_mode() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[5;10r\x1b[?6h");
    assert_eq!(pos(&t), (1, 5));

    write(&mut t, &mut h, b"\x1b[2;3H");
    assert_eq!(pos(&t), (3, 6));

    write(&mut t, &mut h, b"\x1b[20;1H");
    assert_eq!(pos(&t), (1, 10));

    write(&mut t, &mut h, b"\x1b[6n");
    assert_eq!(h.sent, b"\x1b[6;1R");
}

#[test]
fn vt52_mode() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[?2l\x1bY%(x\x1bA\x1bZ");
    assert_eq!(t.cell(9, 6).ch(), b'x');
    assert_eq!(pos(&t), (10, 5));
    assert_eq!(h.sent, b"\x1b/Z");

    write(&mut t, &mut h, b"\x1b<");
    assert!(t.ansi_mode);
}

#[test]
fn reset_clears() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[31mabc\x1bc");
    assert_eq!(line(&t, 1), "");
    assert_eq!(t.fg, colours::WHITE);
    assert_eq!(pos(&t), (1, 1));
}

#[test]
fn user_sequences() {
    let (mut t, mut h) = term();
    assert_eq!(write(&mut t, &mut h, b"\x1b_#S!$"), [TermEvent::Suspend]);
    assert_eq!(write(&mut t, &mut h, b"\x1b_#Q!$"), [TermEvent::Quit]);
    assert_eq!(write(&mut t, &mut h, b"\x1b_#X$x"), []);
    assert_eq!(line(&t, 1), "x");

    // A fixed width font from a buffer.
    h.fonts.push((
        12,
        TermFont {
            width: 16,
            height: 16,
            data: FontData::Preset(&[]),
            codepage: 1252,
        },
    ));

    write(&mut t, &mut h, b"\x1b_#F12$");
    assert_eq!((t.columns, t.rows, t.codepage), (40, 30, 1252));
    assert_eq!(h.codepage, 1252);

    write(&mut t, &mut h, b"\x1b_#F99$");
    assert_eq!(t.columns, 40);

    // As agon-vdp: the number is cut to 16 bits, and none is 65535.
    let f = |w| TermFont {
        width: w,
        height: 16,
        data: FontData::Preset(&[]),
        codepage: 437,
    };

    h.fonts.push((1, f(10)));
    h.fonts.push((65535, f(20)));
    write(&mut t, &mut h, b"\x1b_#F65537$");
    assert_eq!((t.columns, h.codepage), (64, 437));

    write(&mut t, &mut h, b"\x1b_#Fx$");
    assert_eq!(t.columns, 32);
}

#[test]
fn fabgl_sequences() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b_d\x05\x03$\x1b_a$\x1b_b$\x1b_c$");
    assert_eq!(h.sent, b"$\x05\x03$\x05$\x03");
    h.sent.clear();

    write(&mut t, &mut h, b"\x1b_F12;4$");
    assert_eq!(pos(&t), (12, 4));
    write(&mut t, &mut h, b"\x1b_iZ$");
    assert_eq!(t.cell(12, 4).ch(), b'Z');
    assert_eq!(h.sent, b"$\x00");
    h.sent.clear();

    write(
        &mut t,
        &mut h,
        &[
            0x1b,
            b'_',
            b'K',
            vk::F1 as u8,
            b'$',
            0x1b,
            b'_',
            b'K',
            vk::F1 as u8 + 1,
            b'$',
        ],
    );
    assert_eq!(h.sent, b"$1$0");

    write(&mut t, &mut h, b"\x1b_l\x09$\x1b_m\x01$\x1b_n\x00\x01$");
    assert_eq!((t.fg, t.bg), (colours::CLASSIC[9], colours::CLASSIC[1]));
    assert!(t.opts.bold);

    write(&mut t, &mut h, b"\x1b_E0$");
    assert!(!t.cursor_enabled);

    // Left out ones are read to their end.
    write(&mut t, &mut h, b"\x1b_GPEN 1;2;3$\x1b[1;1Hq");
    assert_eq!(t.cell(1, 1).ch(), b'q');

    write(&mut t, &mut h, b"\x1b_B$");
    assert_eq!(line(&t, 4), "");

    // Off: then ESC _ is just ESC _.
    write(&mut t, &mut h, b"\x1b_j$\x1b_a$");
    assert_eq!(t.allow_fabgl, 0);
}

#[test]
fn emulated_adm3a() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"junk\x1b_k\x01$\x1a");
    assert_eq!(line(&t, 1), "");

    write(&mut t, &mut h, b"\x1b=%(x\x08\x08y");
    assert_eq!(t.cell(9, 6).ch(), b'x');
    assert_eq!(t.cell(8, 6).ch(), b'y');

    // Keys: WordStar.
    t.key(&key(vk::UP, 0), &mut h);
    assert_eq!(h.sent, b"\x05");
}

#[test]
fn emulated_vt52_sets_vt52_mode() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b_k\x06$\x1bY%(x");
    assert!(!t.ansi_mode);
    assert_eq!(t.cell(9, 6).ch(), b'x');
}

#[test]
fn double_width_lines() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b#6ab\x1b[?25l");
    assert_eq!(t.cell(1, 1).double_width(), 1);

    // The second character is at 16 pixels.
    let lit = |h: &Host, x0: i32| (0..19).any(|y| (x0..x0 + 16).any(|x| h.at(x, y) != 0));
    assert!(lit(&h, 0) && lit(&h, 16));
    assert!(!lit(&h, 32));
}

#[test]
fn cursor_blinks() {
    let (mut t, mut h) = term();
    let white = h.pixel(colours::WHITE);

    // Drawn now (a block in the foreground colour), then blinks.
    assert_eq!(h.at(0, 0), white);

    let next = t.tick(t.next_blink, &mut h);
    assert_eq!(h.at(0, 0), 0);
    t.tick(next, &mut h);
    assert_eq!(h.at(0, 0), white);

    // Not blinking: steady.
    write(&mut t, &mut h, b"\x1b[?12l");
    let next = t.next_blink;
    t.tick(next, &mut h);
    assert_eq!(h.at(0, 0), white);
}

#[test]
fn blinking_text() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[?25l\x1b[5mX");

    let lit = |h: &Host| (0..19).any(|y| (0..8).any(|x| h.at(x, y) != 0));
    assert!(lit(&h));

    // As FabGL: shown on the first tick, hidden on the second; but only in
    // the map, as agon-vdp never draws it again (PLATFORM-VDP-BUGS.md).
    let next = t.tick(t.next_blink, &mut h);
    assert!(!t.cell(1, 1).blank());
    t.tick(next, &mut h);
    assert!(t.cell(1, 1).blank());
    assert!(lit(&h));
}

#[test]
fn redraws_from_the_map_draw_nothing() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[?25lAB\x1b#8");
    assert_eq!(t.cell(5, 5).ch(), b'E');

    let lit =
        |h: &Host, x0: i32, y0: i32| (y0..y0 + 19).any(|y| (x0..x0 + 8).any(|x| h.at(x, y) != 0));
    assert!(lit(&h, 0, 0));
    assert!(!lit(&h, 32, 38));
}

#[test]
fn reset_leaves_the_canvas_swapped() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[?5h\x1bc");
    assert!(!t.reverse_video);
    assert!(h.canvas.swap);

    // Cleared in the foreground colour.
    assert_eq!(h.at(100, 100), h.pixel(colours::WHITE));
}

#[test]
fn draws_with_the_shared_canvas() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[?25l");

    // As if the VDU processor drew in green meanwhile.
    h.canvas.pen = [0, 170, 0];
    write(&mut t, &mut h, b"A");
    let green = h.pixel([0, 170, 0]);
    assert!((0..19).any(|y| (0..8).any(|x| h.at(x, y) == green)));

    // Until the terminal's own colour is set again.
    write(&mut t, &mut h, b"\x1b[37mB");
    assert!(!(0..19).any(|y| (8..16).any(|x| h.at(x, y) == green)));
}

fn key(k: u16, ascii: u8) -> KeyItem {
    KeyItem {
        vk: k,
        down: true,
        ascii,
        modifiers: Modifiers::default(),
        scancode: [0; 8],
    }
}

#[test]
fn keys() {
    let (mut t, mut h) = term();
    let mut sent = |t: &mut Terminal, k: KeyItem| {
        h.sent.clear();
        t.key(&k, &mut h);
        t.key(&KeyItem { down: false, ..k }, &mut h);
        h.sent.clone()
    };

    assert_eq!(sent(&mut t, key(vk::UP, 0)), b"\x1b[A");
    assert_eq!(sent(&mut t, key(vk::PAGEDOWN, 0)), b"\x1b[6~");
    assert_eq!(sent(&mut t, key(vk::F1 + 1, 0)), b"\x1bOQ");
    assert_eq!(sent(&mut t, key(vk::F1 + 4, 0)), b"\x1b[15~");
    assert_eq!(sent(&mut t, key(vk::F1 + 11, 0)), b"\x1b[24~");
    assert_eq!(sent(&mut t, key(vk::BACKSPACE, 8)), b"\x7f");
    assert_eq!(sent(&mut t, key(vk::RETURN, 13)), b"\r");
    assert_eq!(sent(&mut t, key(vk::KP_HOME, 0)), b"\x1b[1~");

    // Application modes, newline mode, backarrow.
    t.cursor_keys_mode = true;
    t.keypad_application = true;
    t.new_line_mode = true;
    t.backarrow_key_mode = true;

    assert_eq!(sent(&mut t, key(vk::LEFT, 0)), b"\x1bOD");
    assert_eq!(sent(&mut t, key(vk::KP_HOME, 0)), b"\x1bOw");
    assert_eq!(sent(&mut t, key(vk::RETURN, 13)), b"\r\n");
    assert_eq!(sent(&mut t, key(vk::BACKSPACE, 8)), b"\x08");

    // VT52.
    t.ansi_mode = false;
    assert_eq!(sent(&mut t, key(vk::UP, 0)), b"\x1bA");
    assert_eq!(sent(&mut t, key(vk::KP_0 + 3, b'3')), b"\x1b?s");
}

#[test]
fn autorepeat_off() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[?8l");

    t.key(&key(vk::N0 + 1, b'1'), &mut h);
    t.key(&key(vk::N0 + 1, b'1'), &mut h);
    assert_eq!(h.sent, b"1");
}

#[test]
fn keyboard_leds() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[1;3q");
    assert_eq!(
        h.leds,
        Leds {
            num: true,
            caps: false,
            scroll: true
        }
    );

    write(&mut t, &mut h, b"\x1b[21q");
    assert!(!h.leds.num);
}

#[test]
fn fabgl_graphics_sequences() {
    let (mut t, mut h) = term();
    write(
        &mut t,
        &mut h,
        b"\x1b_GLINE1;2;3;-4$\x1b_GFILLRECT5;6;7;8$\x1b_GRECT1;1;2;2$\x1b_GPIXEL70000;9$\
          \x1b_GELLIPSE10;20;30;40$\x1b_GFILLELLIPSE1;2;3;4$\x1b_GPATH1;2;3;4;5;6$\
          \x1b_GFILLPATH1;2$\x1b_GPENW3$\x1b_GCLEAR$",
    );

    assert_eq!(
        h.draws,
        [
            Draw::Line(1, 2, 3, -4),
            Draw::Rect(5, 6, 7, 8, true),
            Draw::Rect(1, 1, 2, 2, false),
            // Cut to 16 bits.
            Draw::Pixel(70000 - 65536, 9),
            Draw::Ellipse(10, 20, 30, 40, false),
            Draw::Ellipse(1, 2, 3, 4, true),
            Draw::Path(vec![(1, 2), (3, 4), (5, 6)], false),
            Draw::Path(vec![(1, 2)], true),
            Draw::PenWidth(3),
            Draw::Clear,
        ]
    );
}

#[test]
fn fabgl_scroll_uses_the_canvas_scrolling_region() {
    let (mut t, mut h) = term();
    // 8x19 font: row 1 is pixels 0-18.
    write(&mut t, &mut h, b"A\x1b_GSCROLL0;19$");

    // The A moved down a row; row 1 is the brush colour.
    let a_top = (0..19).any(|y| (0..8).any(|x| h.at(x, 19 + y) != h.at(0, 0)));
    assert!(a_top, "A scrolled down");

    // After CLEAR, the whole screen scrolls: the bottom row moves up into
    // the last pixel rows below the terminal's 25 rows.
    write(&mut t, &mut h, b"\x1b_GCLEAR$");
    assert!(t.canvas_region_screen);

    write(&mut t, &mut h, b"\x1b[r");
    assert!(!t.canvas_region_screen);
}

#[test]
fn fabgl_sprite_sequences() {
    let (mut t, mut h) = term();
    write(
        &mut t,
        &mut h,
        b"\x1b_GSPRITECOUNT2$\x1b_GSPRITEDEF0;4;2;M;255;0;0;F09A$\
          \x1b_GSPRITEDEF1;2;1;2;C3$\x1b_GSPRITESET1;V;0;-5;7$",
    );

    assert_eq!(
        h.sprites,
        [
            SpriteCmd::Count(2),
            SpriteCmd::Define {
                index: 0,
                width: 4,
                height: 2,
                format: SpriteFormat::Mask([255, 0, 0]),
                data: vec![0xF0, 0x9A],
            },
            // Short data is padded.
            SpriteCmd::Define {
                index: 1,
                width: 2,
                height: 1,
                format: SpriteFormat::Rgba2222,
                data: vec![0xC3, 0],
            },
            SpriteCmd::Set {
                index: 1,
                visible: true,
                frame: 0,
                x: -5,
                y: 7,
            },
        ]
    );

    // The text after them is drawn: nothing was left over.
    assert_eq!(t.cursor_x, 1);
}

#[test]
fn fabgl_sound_gpio_adc_and_mouse() {
    let (mut t, mut h) = term();
    write(
        &mut t,
        &mut h,
        b"\x1b_S2;440;70000;200$\x1b_DO12$\x1b_DZ5$\x1b_WH12$\x1b_W\x0113$\x1b_W012$\
          \x1b_R4$\x1b_R5$\x1b_A12;3;36$\x1b_C36$\x1b_C1$\x1b_H1$\x1b_H0$\x1b_M$",
    );

    assert_eq!(
        h.calls,
        [
            // Frequency and duration are 16-bit, volume 7.
            "sound 2 440 4464 72",
            "gpio 12 Output",
            "gpio 5 Disabled",
            "write 12 true",
            "write 13 true",
            "write 12 false",
            "adc 12 3 36",
            "mouse true",
            "mouse false",
        ]
    );
    assert_eq!(h.sent, b"$1$0$0A0$FFF$13F;0EF;F;5");
}

#[test]
fn inserting_lines_below_the_scrolling_region() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[1;10r\x1b[20;1Hx\x1b[L\x1b[M");
    assert_eq!(pos(&t), (2, 20));

    write(&mut t, &mut h, b"\x1b[20;10r\x1b[10;1H\n\x1b[20;1H\x1bM");
    write(&mut t, &mut h, b"\x1b[11;10r\x1b[10;1H\n\x1b[11;1H\x1bM");
}

#[test]
fn origin_mode_in_a_scrolling_region_upside_down() {
    let (mut t, mut h) = term();
    write(&mut t, &mut h, b"\x1b[12;5r\x1b[?6h\x1b[3;4Hx");
    assert_eq!(pos(&t), (5, 5));
}
