//! vdpbench (agon-tools/vdpbench.asm) without the eZ80: the same VDU
//! byte streams, from the same random sequence, fed straight into the
//! command processor and timed on the VDP itself. VDPSerial is left out,
//! so this measures drawing alone; vdpbench on an Agon measures both.
//!
//! Built with the `bench` feature, for HALs to run at start-up and report
//! on DBGSerial (agon-hal's `bench-probe`).

use std::time::{Duration, Instant};

use crate::{Hal, RustyVdp};

const SEED: u16 = 0xACE1;
const BITMAP_ID: u8 = 200;

const SEQ_MODE_INIT: &[u8] = &[23, 0, 0xC0, 0, 23, 1, 0];
const SEQ_PREP: &[u8] = &[
    4, 26, 17, 128, 18, 0, 128, 23, 0, 0xF2, 0, 23, 23, 1, 12, 16, 25, 4, 160, 0, 120, 0, 25, 4,
    160, 0, 120, 0,
];
const SEQ_BOTTOM: &[u8] = &[31, 0, 29];
const SEQ_SCROLL: &[u8] = &[23, 7, 1, 3, 1];
const SEQ_DOTTED: &[u8] = &[23, 6, 0xE4, 0xE4, 0xE4, 0xE4, 0xE4, 0xE4, 0xE4, 0xE4];
const SEQ_UNDOTTED: &[u8] = &[23, 0, 0xF2, 0];
const SEQ_THICK: &[u8] = &[23, 23, 4];
const SEQ_THIN: &[u8] = &[23, 23, 1];
const SEQ_SELECT_BITMAP: &[u8] = &[23, 27, 0, BITMAP_ID];
const SEQ_SPRITE_DEF: &[u8] = &[23, 27, 5, 23, 27, 6, BITMAP_ID, 23, 27, 11];
const SEQ_SPRITES_ON: &[u8] = &[23, 27, 7, 8, 23, 27, 15];
const SEQ_SPRITES_RESET: &[u8] = &[23, 27, 17];
const STR_CHARS: &[u8] = b"The quick brown fox jumps";
const STR_CRLF_LINE: &[u8] = b"\r\n0123456789ABCDEFGHIJKLMNOPQRSTUV";

/// The tests, in vdpbench's order and with its names.
pub const TESTS: [&str; 30] = [
    "Text: 16 chars at VDU 31",
    "Text: scroll + 32 chars",
    "Text: 8 chars VDU 5",
    "CLS",
    "CLG",
    "Scroll screen 1px",
    "Pixels",
    "Lines",
    "Dotted lines",
    "Lines 4px thick",
    "Filled triangles",
    "Filled rectangles",
    "Filled rectangles (EOR)",
    "Filled parallelograms",
    "Circles r<=64",
    "Filled circles r<=64",
    "Arcs r<=64",
    "Segments r<=64",
    "Sectors r<=64",
    "Ellipses <=64",
    "Filled ellipses <=64",
    "Rect copy <=64x64",
    "Rect move <=64x64",
    "Bitmap plot 16x16",
    "Fill path, 5 points",
    "Line fill 320px",
    "Flood fill whole screen",
    "Sprite move + update",
    "Tile layer scroll + draw",
    "Tile draw 8x8",
];

/// vdpbench's state: its random sequence and the variables its tests use.
struct Gen {
    seed: u16,
    mask: u8,
    gmode: u8,
    colour: u8,
    auto_colour: bool,
    phase: u8,
    row: u8,
    out: Vec<u8>,
}

impl Gen {
    /// `rand16`: a 16-bit xorshift (7, 9, 8).
    fn rand16(&mut self) -> u16 {
        let (h, l) = ((self.seed >> 8) as u8, self.seed as u8);
        let h1 = ((h & 1) << 7 | l >> 1) ^ h;
        let l1 = ((l & 1) << 7 | h1 >> 1) ^ l;
        let h2 = l1 ^ h1;
        self.seed = u16::from(h2) << 8 | u16::from(l1);
        self.seed
    }

    fn rand_x(&mut self) -> u16 {
        loop {
            let v = self.rand16() & 0x1ff;
            if v < 320 {
                return v;
            }
        }
    }

    fn rand_y(&mut self) -> u16 {
        loop {
            let v = self.rand16() & 0xff;
            if v < 240 {
                return v;
            }
        }
    }

    fn rand_xy(&mut self) -> (u16, u16) {
        let y = self.rand_y();
        (self.rand_x(), y)
    }

    fn rand_r(&mut self) -> u16 {
        (self.rand16() & 63) + 1
    }

    fn rand_col(&mut self) -> u8 {
        let v = self.mask & self.rand16() as u8;
        if v != 0 { v } else { self.mask }
    }

    fn rand_colour(&mut self) {
        self.colour = self.rand_col();
        let (c, g) = (self.colour, self.gmode);

        self.out.extend([17, c, 18, g, c]);
    }

    fn plot(&mut self, code: u8, x: u16, y: u16) {
        self.out.extend([25, code]);
        self.out.extend(x.to_le_bytes());
        self.out.extend(y.to_le_bytes());
    }

    fn plot_rand(&mut self, code: u8) {
        let (x, y) = self.rand_xy();
        self.plot(code, x, y);
    }

    fn fill_colours(&mut self) {
        let (fg, bg) = if self.phase == 0 {
            (self.mask, 0)
        } else {
            (0, self.mask)
        };

        self.out.extend([18, 0, fg, 18, 0, bg | 128]);
    }

    fn setup(&mut self, test: usize) {
        match test {
            1 => self.out.extend(SEQ_BOTTOM),
            2 => self.out.push(5),
            5 | 21 | 22 => {
                for _ in 0..32 {
                    self.rand_colour();
                    self.plot_rand(85);
                }
            }
            8 => self.out.extend(SEQ_DOTTED),
            9 => self.out.extend(SEQ_THICK),
            12 => self.gmode = 3,
            23 => self.out.extend(SEQ_SELECT_BITMAP),
            25 | 26 => {
                self.auto_colour = false;
                self.phase = 1;
                self.row = 239;
            }
            27 => {
                for n in 0..8 {
                    self.out.extend([23, 27, 4, n]);
                    self.out.extend(SEQ_SPRITE_DEF);
                }
                self.out.extend(SEQ_SPRITES_ON);
            }
            28 | 29 => self.auto_colour = false,
            _ => {}
        }
    }

    fn iteration(&mut self, test: usize) {
        match test {
            0 => {
                let x = self.rand16() as u8 & 15;
                let y = loop {
                    let r = self.rand16() as u8 & 31;
                    if r < 30 {
                        break r;
                    }
                };

                self.out.extend([31, x, y]);
                self.out.extend(&STR_CHARS[..16]);
            }
            1 => self.out.extend(STR_CRLF_LINE),
            2 => {
                let (x, y) = self.rand_xy();
                self.plot(4, x, y);
                self.out.extend(&STR_CHARS[..8]);
            }
            3 => {
                let c = self.rand_col() | 128;
                self.out.extend([17, c, 12]);
            }
            4 => {
                let c = self.rand_col() | 128;
                self.out.extend([18, 0, c, 16]);
            }
            5 => self.out.extend(SEQ_SCROLL),
            6 => self.plot_rand(69),
            7 | 9 => self.plot_rand(5),
            8 => self.plot_rand(21),
            10 => self.plot_rand(85),
            11 | 12 => self.plot_rand(101),
            13 => self.plot_rand(117),
            14 | 15 => {
                let code = if test == 14 { 0x91 } else { 0x99 };
                let (x, y) = self.rand_xy();
                self.plot(4, x, y);

                let r = self.rand_r();
                self.plot(code, r, 0);
            }
            16..=18 => {
                let code = [0xA5, 0xAD, 0xB5][test - 16];
                let (cx, cy) = self.rand_xy();
                let r = self.rand_r();
                self.plot(4, cx + r, cy);
                self.plot(4, cx, cy);
                self.plot_rand(code);
            }
            19 | 20 => {
                let code = if test == 19 { 0xC5 } else { 0xCD };
                let (cx, cy) = self.rand_xy();
                self.plot(4, cx, cy);
                let r1 = self.rand_r();
                self.plot(4, cx + r1, cy);
                let r2 = self.rand_r();
                self.plot(code, cx, cy + r2);
            }
            21 | 22 => {
                let code = if test == 21 { 0xBE } else { 0xBD };
                let (cx, cy) = self.rand_xy();
                self.plot(4, cx, cy);
                let x = cx + self.rand_r();
                let y = cy + self.rand_r();
                self.plot(4, x, y);
                self.plot_rand(code);
            }
            23 => self.plot_rand(0xED),
            24 => {
                let (x, y) = self.rand_xy();
                self.plot(4, x, y);
                for _ in 0..4 {
                    self.plot_rand(0xDD);
                }
            }
            25 => {
                self.row = self.row.wrapping_add(1);
                if self.row >= 240 {
                    self.phase ^= 1;
                    self.row = 0;
                }

                self.fill_colours();
                let x = self.rand_x();
                let row = u16::from(self.row);
                self.plot(77, x, row);
            }
            26 => {
                self.phase ^= 1;
                self.fill_colours();
                self.plot_rand(133);
            }
            27 => {
                let n = self.rand16() as u8 & 7;
                self.out.extend([23, 27, 4, n, 23, 27, 13]);

                let (x, y) = self.rand_xy();
                self.out.extend(x.to_le_bytes());
                self.out.extend(y.to_le_bytes());
                self.out.extend([23, 27, 15]);
            }
            28 => {
                self.out.extend([23, 0, 0xC2, 0x1A, 0]);
                let a = self.rand16();
                self.out.extend([a as u8 & 31, (a >> 8) as u8 & 31]);

                let b = self.rand16();
                self.out.extend([b as u8 & 7, (b >> 8) as u8 & 7]);

                self.out.extend([23, 0, 0xC2, 0x1E, 0]);
            }
            29 => {
                self.out.extend([23, 0, 0xC2, 6, 0]);
                let t = (self.rand16() as u8 & 3) + 1;
                self.out.extend([t, 0]);

                let x = (self.rand_x() >> 3) as u8;
                let y = (self.rand_y() >> 3) as u8;
                self.out.extend([x, y]);

                let r = self.rand16();
                let l = r as u8;
                self.out
                    .extend([l & 7, l.rotate_right(3) & 7, (r >> 8) as u8 & 3]);
            }
            _ => {}
        }
    }

    fn teardown(&mut self, test: usize) {
        match test {
            2 => self.out.push(4),
            8 => self.out.extend(SEQ_UNDOTTED),
            9 => self.out.extend(SEQ_THIN),
            27 => self.out.extend(SEQ_SPRITES_RESET),
            _ => {}
        }
    }
}

/// `upload_bitmap`: bitmap 200, 16x16 RGBA8888, a colour gradient.
fn upload_bitmap() -> Vec<u8> {
    let mut out = vec![23, 27, 0, BITMAP_ID, 23, 27, 1, 16, 0, 16, 0];
    for y in 0..16u8 {
        for x in 0..16u8 {
            out.extend([x << 4, y << 4, (x ^ y) << 4, 255]);
        }
    }

    out
}

/// `upload_tiles`: the tile engine on, bank 0 with tiles 1-4, a 32x32 map,
/// and a 40x30 layer.
fn upload_tiles() -> Vec<u8> {
    let mut out = vec![23, 0, 0xF8, 0, 3, 1, 0, 23, 0, 0xC2, 0, 0, 0, 0, 0];
    for tile in 1..5u8 {
        out.extend([23, 0, 0xC2, 1, 0, tile]);
        for e in 0..64u8 {
            out.push(if e & 0x12 == 0x12 {
                0
            } else {
                (tile.wrapping_mul(tile).wrapping_add(tile) & 0x3F) | 0xC0
            });
        }
    }

    out.extend([23, 0, 0xC2, 0x10, 0, 0, 0, 0]);
    for y in 0..32u8 {
        for x in 0..32u8 {
            out.extend([23, 0, 0xC2, 0x11, 0, x, y, (3 * x + y) % 5, (x ^ y) & 3]);
        }
    }

    out.extend([23, 0, 0xC2, 0x18, 0, 2, 0, 0]);
    out
}

/// Operations per second of each test, in each of `modes`.
pub struct Results {
    pub modes: Vec<u8>,
    /// `[mode][test]`.
    pub rates: Vec<[f64; 30]>,
}

impl Results {
    /// As vdpbench's results file.
    pub fn table(&self) -> String {
        let mut s = String::from("vdpbench (on the VDP, no VDPSerial)\n\n");
        s += &format!("{:30}", "");
        for m in &self.modes {
            s += &format!("{:>12}", format!("Mode {m}"));
        }
        s += "\n";

        for (t, name) in TESTS.iter().enumerate() {
            s += &format!("{name:30}");
            for r in &self.rates {
                s += &format!("{:>12.1}", r[t]);
            }
            s += "\n";
        }

        let gm = |v: &mut dyn Iterator<Item = f64>| {
            let (sum, n) = v.fold((0.0, 0), |(s, n), x| (s + x.max(0.01).ln(), n + 1));
            (sum / f64::from(n)).exp()
        };

        s += &format!("{:30}", "Mode score");
        for r in &self.rates {
            s += &format!("{:>12.1}", gm(&mut r.iter().copied()));
        }

        let all = gm(&mut self.rates.iter().flat_map(|r| r.iter().copied()));
        s += &format!("\n\nOverall score: {all:.1}\n");
        s
    }
}

impl<H: Hal> RustyVdp<H> {
    /// Microseconds per call of the layers under the pixel plot, in the
    /// current mode: for telling slow code from slow fetching of it.
    pub fn bench_layers(&mut self) -> String {
        let n = 20_000u32;
        let mut out = String::new();
        let pen = self.pen(
            crate::video::Rgb222::WHITE,
            crate::draw::PAINT_SET,
            self.screen_rect(),
        );

        let mut time = |name: &str, f: &mut dyn FnMut(&mut Self, u32)| {
            let t = Instant::now();
            for i in 0..n {
                f(self, i);
            }
            let us = t.elapsed().as_secs_f64() * 1e6 / f64::from(n);
            out += &format!("  {name}: {us:.2}us\n");
        };

        time("hal fill 1x1", &mut |v, i| {
            v.hal
                .video_fill_rect((i % 320) as u16, (i % 240) as u16, 1, 1, 1)
        });
        time("paint_pixel", &mut |v, i| {
            v.paint_pixel((i % 320) as i32, (i % 240) as i32, pen)
        });
        time("write_vdu PLOT 69", &mut |v, i| {
            let (x, y) = ((i % 320) as u16, (i % 240) as u16);
            let [x0, x1] = x.to_le_bytes();
            let [y0, y1] = y.to_le_bytes();
            v.write_vdu(&[25, 69, x0, x1, y0, y1, 0]);
        });
        time("write_vdu VDU 0", &mut |v, _| v.write_vdu(&[0]));
        time("write_vdu PLOT 4 (move)", &mut |v, i| {
            let [x0, x1] = ((i % 320) as u16).to_le_bytes();
            let [y0, y1] = ((i % 240) as u16).to_le_bytes();
            v.write_vdu(&[25, 4, x0, x1, y0, y1, 0]);
        });
        time("plot 69", &mut |v, i| {
            v.plot((i % 320) as i16, (i % 240) as i16, 69)
        });
        time("plot 4", &mut |v, i| {
            v.plot((i % 320) as i16, (i % 240) as i16, 4)
        });
        time("vdu_command 0", &mut |v, _| v.vdu_command(0));
        time("hide+show sprites", &mut |v, _| {
            v.hide_sprites();
            v.show_sprites();
        });

        let mut g = Gen {
            seed: SEED,
            mask: 1,
            gmode: 0,
            colour: 0,
            auto_colour: false,
            phase: 0,
            row: 0,
            out: Vec::with_capacity(256),
        };

        time("Pixels iteration", &mut |v, _| {
            g.out.clear();
            g.iteration(6);
            g.out.push(0);
            v.write_vdu(&g.out);
        });
        time("VDU 17,c,18,0,c", &mut |v, i| {
            let c = (i % 63 + 1) as u8;
            v.write_vdu(&[17, c, 18, 0, c, 0]);
        });
        time("VDU 17,c", &mut |v, i| {
            v.write_vdu(&[17, (i % 63 + 1) as u8, 0])
        });
        time("VDU 18,0,c", &mut |v, i| {
            v.write_vdu(&[18, 0, (i % 63 + 1) as u8, 0])
        });

        let start = Instant::now();
        time("Pixels iteration + elapsed", &mut |v, _| {
            g.out.clear();
            g.iteration(6);
            g.out.push(0);
            v.write_vdu(&g.out);
            core::hint::black_box(start.elapsed());
        });
        time("Instant::now", &mut |_, _| {
            core::hint::black_box(Instant::now());
        });

        out
    }

    /// Microseconds a byte of some of termbench's text takes in terminal mode,
    /// in `mode`: VDPSerial brings one each 8.7 us.
    pub fn bench_terminal(&mut self, mode: u8) -> String {
        const LINE: &[u8] = b"\r\nThe quick brown fox jumps over the lazy dog. \
            0123456789 ABCDEFGHIJKLMNOPQRSTUV";
        const TESTS: [(&str, &[u8]); 9] = [
            ("wrapping", LINE.split_at(2).1),
            ("lines, scrolling", LINE),
            (
                "bold",
                b"\x1b[1m\rThe quick brown fox jumps over the lazy dog.\x1b[m",
            ),
            (
                "8 colours",
                b"\r\x1b[31;42mab\x1b[32;43mab\x1b[33;44mab\x1b[34;45mab",
            ),
            ("single characters", b"a\x08b\x08"),
            ("CUP", b"\x1b[12;40H"),
            ("SGR", b"\x1b[31;42m"),
            ("double width", b"\x1b[2;1H\x1b#6Double width"),
            ("reverse video", b"\x1b[?5h\x1b[?5l"),
        ];

        let run = |v: &mut Self, bytes: &[u8]| {
            v.injected.push(bytes);
            while !v.injected.is_empty() {
                v.process_terminal();
            }
        };

        self.write_vdu(&[22, mode, 23, 0, 0xFF]);
        let info = &self.mode.info;
        let mut out = format!(
            "  ({}x{}, {} colours)\n",
            info.width, info.height, info.colours
        );

        for (name, bytes) in TESTS {
            run(self, b"\x1b[m\x1b[2J\x1b[H");

            // About as many as the HAL reads at once.
            let stream = bytes.repeat(6400 / bytes.len());
            let start = Instant::now();
            for bytes in stream.chunks(64) {
                run(self, bytes);
            }

            let us = start.elapsed().as_secs_f64() * 1e6 / stream.len() as f64;
            out += &format!("  {name}: {us:.2}us\n");
        }

        run(self, b"\x1b_#Q!$");
        out
    }

    /// Run vdpbench's tests in each of `modes`, each for `per_test`.
    pub fn bench(&mut self, modes: &[u8], per_test: Duration) -> Results {
        self.write_vdu(&upload_bitmap());
        self.write_vdu(&upload_tiles());

        let mut rates = Vec::new();
        for &mode in modes {
            self.write_vdu(&[22, mode]);
            self.write_vdu(SEQ_MODE_INIT);
            let mask = self.mode.info.colours.wrapping_sub(1);
            let mut r = [0.0; 30];
            for (test, rate) in r.iter_mut().enumerate() {
                *rate = self.bench_test(test, mask, per_test);
            }
            rates.push(r);
        }

        Results {
            modes: modes.to_vec(),
            rates,
        }
    }

    fn bench_test(&mut self, test: usize, mask: u8, per_test: Duration) -> f64 {
        let mut g = Gen {
            seed: SEED,
            mask,
            gmode: 0,
            colour: 0,
            auto_colour: true,
            phase: 0,
            row: 0,
            out: Vec::with_capacity(256),
        };

        // prepare
        g.out.extend(SEQ_PREP);
        g.out.extend([17, mask, 18, 0, mask]);
        g.setup(test);
        self.write_vdu(&g.out);

        let start = Instant::now();
        let mut count = 0u32;
        loop {
            g.out.clear();
            if g.auto_colour && count.is_multiple_of(16) {
                g.rand_colour();
            }

            g.iteration(test);

            // On an Agon the next operation's bytes follow at once; here
            // nothing would, and commands that look ahead (a path point,
            // waiting to see if the path goes on) would wait out their
            // timeout. VDU 0 does nothing, and ends the wait.
            g.out.push(0);
            self.write_vdu(&g.out);

            count += 1;
            if start.elapsed() >= per_test {
                break;
            }
        }

        let rate = f64::from(count) / start.elapsed().as_secs_f64();
        g.out.clear();
        g.teardown(test);
        self.write_vdu(&g.out);

        rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::booted_vdp;

    #[test]
    fn rand16_matches_the_z80_routine() {
        // First values from SEED, worked through the Z80 code by hand.
        let mut g = Gen {
            seed: SEED,
            mask: 1,
            gmode: 0,
            colour: 0,
            auto_colour: true,
            phase: 0,
            row: 0,
            out: Vec::new(),
        };

        // h=AC l=E1: h1 = (0<<7 | E1>>1) ^ AC = 70 ^ AC = DC;
        // l1 = (1<<7 | DC>>1) ^ E1 = EE ^ E1 = 0F; h2 = 0F ^ DC = D3.
        assert_eq!(g.rand16(), 0xD30F);
    }

    #[test]
    fn every_test_runs_in_every_mode() {
        let mut vdp = booted_vdp(&[]);
        let r = vdp.bench(&[11, 8], Duration::from_millis(1));

        assert!(r.rates.iter().all(|m| m.iter().all(|&x| x > 0.0)));
        assert!(r.table().contains("Overall score"));

        // Back to VDU commands after it.
        assert!(vdp.bench_terminal(6).contains("640x240, 2 colours"));
        assert!(vdp.bench_terminal(3).contains("640x240, 64 colours"));
        assert!(vdp.terminal.is_none());
    }
}
