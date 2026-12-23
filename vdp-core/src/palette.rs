//! Colours as agon-vdp handles them.
//!
//! - The logical palette (agon-vdp's `palette[]`): 64 entries, logical
//!   colour to [`Rgb222`]. Text and graphics colours are chosen through it
//!   (`VDU 17`, `VDU 18`) but kept as colours, as agon-vdp does.
//! - Drawing turns a colour into a pixel value: in 64-colour modes the
//!   colour itself; in 2-, 4- and 16-colour modes the index of the nearest
//!   hardware palette entry (FabGL's `RGB2PaletteIndex`).
//! - In those modes the hardware palette starts as the first `colours`
//!   logical entries, and `VDU 19` sets both, so it recolours what is
//!   already on screen. The copper (`VDU 23, 0, &C4`) can set a hardware
//!   entry alone, as vdp-gl's `setItemInPalette(0, ...)`: then the nearest
//!   colour lookup is not rebuilt until the next `VDU 19` or `VDU 20`.

use crate::video::{DEFAULT_PALETTE_64, Rgb222};

/// agon-vdp's default palettes (`agon_palette.h`): physical colours as
/// `0b00RRGGBB`, repeated to fill all 64 logical entries.
const DEFAULT_2: [u8; 2] = [0x00, 0x3F];
const DEFAULT_4: [u8; 4] = [0x00, 0x30, 0x3C, 0x3F];
const DEFAULT_16: [u8; 16] = [
    0x00, 0x20, 0x08, 0x28, 0x02, 0x22, 0x0A, 0x2A, //
    0x15, 0x30, 0x0C, 0x3C, 0x03, 0x33, 0x0F, 0x3F,
];

/// The palette state for one colour depth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    colours: u8,
    logical: [Rgb222; 64],
    /// The hardware palette (vdp-gl's `m_palette`), in paletted modes.
    hardware: [Rgb222; 16],
    /// [`Rgb222::bits`] to pixel value.
    to_pixel: [u8; 64],
    /// The same, by a bitmap's colour bits, `0b00BBGGRR`.
    bbggrr_to_pixel: [u8; 64],
}

impl Palette {
    /// The default palette for a mode with `colours` colours (2, 4, 16 or
    /// 64), as agon-vdp's `restorePalette`.
    pub fn new(colours: u8) -> Self {
        let mut p = Palette {
            colours,
            logical: [Rgb222::BLACK; 64],
            hardware: [Rgb222::BLACK; 16],
            to_pixel: [0; 64],
            bbggrr_to_pixel: [0; 64],
        };

        p.restore();
        p
    }

    /// Back to the default palette (`VDU 20`).
    pub fn restore(&mut self) {
        let defaults: &[u8] = match self.colours {
            2 => &DEFAULT_2,
            4 => &DEFAULT_4,
            16 => &DEFAULT_16,
            _ => {
                self.logical = DEFAULT_PALETTE_64;
                self.update_lookup();
                return;
            }
        };

        for (i, c) in self.logical.iter_mut().enumerate() {
            *c = Rgb222::new(defaults[i % defaults.len()]);
        }

        self.hardware.copy_from_slice(&self.logical[..16]);
        self.update_lookup();
    }

    /// Number of colours in the mode.
    pub fn colours(&self) -> u8 {
        self.colours
    }

    /// Whether pixels are palette indices (2, 4 or 16 colours).
    pub fn is_paletted(&self) -> bool {
        self.colours < 64
    }

    /// Logical colour `index`, wrapped to the mode's colours, as agon-vdp's
    /// `VDU 17`/`VDU 18` choose it.
    pub fn colour(&self, index: u8) -> Rgb222 {
        self.logical[usize::from(index % self.colours)]
    }

    /// Entry `index` (0-63) of the logical palette.
    pub fn entry(&self, index: u8) -> Rgb222 {
        self.logical[usize::from(index & 0x3f)]
    }

    /// The hardware palette: pixel value to colour. Empty for 64 colours.
    pub fn hardware(&self) -> &[Rgb222] {
        if self.is_paletted() {
            &self.hardware[..usize::from(self.colours)]
        } else {
            &[]
        }
    }

    /// Set hardware palette entry `index` (wrapped to the mode's colours)
    /// alone, leaving the logical palette and the nearest colour lookup.
    pub fn set_hardware(&mut self, index: u8, colour: Rgb222) {
        if self.is_paletted() {
            self.hardware[usize::from(index % self.colours)] = colour;
        }
    }

    /// `VDU 19, l, ...`: set logical colour `l` (wrapped to the mode's
    /// colours) to `colour`. Returns the logical colour set.
    pub fn set(&mut self, l: u8, colour: Rgb222) -> u8 {
        let l = l & (self.colours - 1);
        self.logical[usize::from(l)] = colour;

        if self.is_paletted() {
            self.hardware[usize::from(l)] = colour;
        }
        self.update_lookup();

        l
    }

    /// The pixel value that draws `colour`.
    pub fn pixel(&self, colour: Rgb222) -> u8 {
        self.to_pixel[usize::from(colour.bits())]
    }

    /// The pixel value that draws each colour, by its bits in bitmaps
    /// (`0b00BBGGRR`): kept made up, as every bitmap drawn needs it.
    pub(crate) fn bitmap_pixels(&self) -> &[u8; 64] {
        &self.bbggrr_to_pixel
    }

    /// The colour a pixel value shows.
    pub fn pixel_colour(&self, pixel: u8) -> Rgb222 {
        if self.is_paletted() {
            self.hardware[usize::from(pixel % self.colours)]
        } else {
            Rgb222::new(pixel)
        }
    }

    /// The first logical colour showing `colour`, or 0 (agon-vdp's
    /// `getPaletteIndex`).
    pub fn index_of(&self, colour: Rgb222) -> u8 {
        self.logical[..usize::from(self.colours)]
            .iter()
            .position(|&c| c == colour)
            .unwrap_or(0) as u8
    }

    /// Work out the pixel value for every colour.
    fn update_lookup(&mut self) {
        self.update_nearest();

        for (i, p) in self.bbggrr_to_pixel.iter_mut().enumerate() {
            let v = i as u8;
            let colour = Rgb222::from_levels(v & 3, (v >> 2) & 3, (v >> 4) & 3);
            *p = self.to_pixel[usize::from(colour.bits())];
        }
    }

    /// FabGL's `updateRGB2PaletteLUT`: for each colour, the hardware palette
    /// entry nearest in HSV, ties going to the higher index unless exact.
    fn update_nearest(&mut self) {
        if !self.is_paletted() {
            for (i, p) in self.to_pixel.iter_mut().enumerate() {
                *p = i as u8;
            }
            return;
        }

        let hardware: Vec<[f64; 3]> = self.hardware().iter().map(|&c| hsv(c)).collect();
        for (i, p) in self.to_pixel.iter_mut().enumerate() {
            let [h1, s1, v1] = hsv(Rgb222::new(i as u8));
            let mut best = (0, i32::MAX);

            for (idx, &[h2, s2, v2]) in hardware.iter().enumerate() {
                let (ah, as_, av) = (h1 - h2, s1 - s2, v1 - v2);
                // FabGL keeps the distance in an int: truncated.
                let dst = (ah * ah + as_ * as_ + av * av) as i32;
                if dst <= best.1 {
                    best = (idx, dst);
                    if dst == 0 {
                        break;
                    }
                }
            }
            *p = best.0 as u8;
        }
    }
}

/// FabGL's `rgb222_to_hsv`: hue in degrees, saturation and value in percent.
fn hsv(c: Rgb222) -> [f64; 3] {
    let (r, g, b) = c.levels();
    let (r, g, b) = (f64::from(r) / 3.0, f64::from(g) / 3.0, f64::from(b) / 3.0);

    let cmax = r.max(g).max(b);
    let cmin = r.min(g).min(b);
    let diff = cmax - cmin;

    let h = if cmax == cmin {
        0.0
    } else if cmax == r {
        (60.0 * ((g - b) / diff) + 360.0) % 360.0
    } else if cmax == g {
        (60.0 * ((b - r) / diff) + 120.0) % 360.0
    } else {
        (60.0 * ((r - g) / diff) + 240.0) % 360.0
    };

    let s = if cmax == 0.0 {
        0.0
    } else {
        diff / cmax * 100.0
    };

    [h, s, cmax * 100.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_repeat_to_64() {
        let p = Palette::new(4);
        assert_eq!(p.entry(1), Rgb222::new(0x30));
        assert_eq!(p.entry(5), Rgb222::new(0x30));
        assert_eq!(p.colour(7), Rgb222::new(0x3F)); // 7 % 4 = 3
        assert_eq!(p.hardware().len(), 4);

        assert!(Palette::new(64).hardware().is_empty());
    }

    #[test]
    fn pixels_in_64_colours_are_colours() {
        let p = Palette::new(64);
        for i in 0..64 {
            assert_eq!(p.pixel(Rgb222::new(i)), i);
        }
    }

    #[test]
    fn palette_colours_map_to_their_index() {
        for colours in [2, 4, 16] {
            let p = Palette::new(colours);
            for i in 0..colours {
                assert_eq!(p.pixel(p.colour(i)), i, "{colours} colours, index {i}");
            }
        }
    }

    #[test]
    fn nearest_colour() {
        // 2 colours: dark colours go black, bright ones white.
        let p = Palette::new(2);
        assert_eq!(p.pixel(Rgb222::new(0x01)), 0);
        assert_eq!(p.pixel(Rgb222::new(0x15)), 0); // dark grey
        assert_eq!(p.pixel(Rgb222::new(0x2A)), 1); // light grey

        // 4 colours (black, red, yellow, white): green is nearer yellow.
        let p = Palette::new(4);
        assert_eq!(p.pixel(Rgb222::new(0x0C)), 2);
        assert_eq!(p.pixel(Rgb222::new(0x20)), 1); // dark red
    }

    #[test]
    fn redefining_a_colour() {
        let mut p = Palette::new(16);
        assert_eq!(p.set(17, Rgb222::new(0x3F)), 1); // wraps to 1
        assert_eq!(p.colour(1), Rgb222::new(0x3F));
        assert_eq!(p.pixel_colour(1), Rgb222::new(0x3F));

        // White is now at 1 and 15: exact matches take the first.
        assert_eq!(p.pixel(Rgb222::new(0x3F)), 1);
        assert_eq!(p.index_of(Rgb222::new(0x3F)), 1);

        p.restore();
        assert_eq!(p.colour(1), Rgb222::new(0x20));
    }

    #[test]
    fn hardware_entry_alone() {
        let mut p = Palette::new(4);
        p.set_hardware(5, Rgb222::new(0x0C)); // wraps to 1
        assert_eq!(p.hardware()[1], Rgb222::new(0x0C));
        assert_eq!(p.pixel_colour(1), Rgb222::new(0x0C));

        // Logical colour and lookup are as they were.
        assert_eq!(p.colour(1), Rgb222::new(0x30));
        assert_eq!(p.pixel(Rgb222::new(0x30)), 1);

        // The next VDU 19 rebuilds the lookup from the hardware palette.
        p.set(2, Rgb222::new(0x3C));
        assert_eq!(p.pixel(Rgb222::new(0x0C)), 1);

        p.restore();
        assert_eq!(p.hardware()[1], Rgb222::new(0x30));
    }
}
