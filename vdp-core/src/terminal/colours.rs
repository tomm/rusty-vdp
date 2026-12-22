//! Terminal colours, as RGB888: FabGL's 16 (`Color`), and, beyond agon-vdp
//! (specification.md), xterm's 256 and true colour.
//!
//! FabGL turns a colour into a pixel by keeping the top two bits of each
//! channel (`RGB888toPackedRGB222`), then, in paletted modes, through the
//! palette's nearest-colour table. The 16 colours go that way, so they look
//! as in agon-vdp. The others are first moved to the nearest of the Agon's
//! four levels per channel (0, 85, 170, 255), which that conversion then
//! keeps: so each is shown as the closest Agon colour.

/// An RGB888 colour.
pub(crate) type Rgb = [u8; 3];

/// FabGL's `COLOR2RGB888`: the 16 colours of SGR 30-37 and 90-97.
pub(crate) const CLASSIC: [Rgb; 16] = [
    [0, 0, 0],       // Black
    [128, 0, 0],     // Red
    [0, 128, 0],     // Green
    [128, 128, 0],   // Yellow
    [0, 0, 128],     // Blue
    [128, 0, 128],   // Magenta
    [0, 128, 128],   // Cyan
    [128, 128, 128], // White
    [64, 64, 64],    // BrightBlack
    [255, 0, 0],     // BrightRed
    [0, 255, 0],     // BrightGreen
    [255, 255, 0],   // BrightYellow
    [0, 0, 255],     // BrightBlue
    [255, 0, 255],   // BrightMagenta
    [0, 255, 255],   // BrightCyan
    [255, 255, 255], // BrightWhite
];

pub(crate) const BLACK: Rgb = CLASSIC[0];
pub(crate) const WHITE: Rgb = CLASSIC[7];

/// The nearest of the Agon's levels (0, 85, 170, 255) to `v`.
fn nearest_level(v: u8) -> u8 {
    ((u16::from(v) + 42) / 85 * 85) as u8
}

/// True colour `ESC[38;2;r;g;bm`: the closest Agon colour.
pub(crate) fn true_colour(r: u8, g: u8, b: u8) -> Rgb {
    [nearest_level(r), nearest_level(g), nearest_level(b)]
}

/// xterm's colour `n` (`ESC[38;5;nm`): 0-15 the 16 colours (exactly as
/// SGR 30-37 and 90-97), 16-231 a 6x6x6 cube, 232-255 greys; the closest
/// Agon colour.
pub(crate) fn xterm(n: u8) -> Rgb {
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match n {
        0..=15 => CLASSIC[usize::from(n)],
        16..=231 => {
            let i = usize::from(n - 16);
            true_colour(CUBE[i / 36], CUBE[i / 6 % 6], CUBE[i % 6])
        }
        _ => {
            let v = 8 + 10 * (n - 232);
            true_colour(v, v, v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xterm_colours() {
        assert_eq!(xterm(1), [128, 0, 0]);
        assert_eq!(xterm(9), [255, 0, 0]);

        // Cube: 16 black, 196 red (5,0,0), 21 blue, 231 white.
        assert_eq!(xterm(16), [0, 0, 0]);
        assert_eq!(xterm(196), [255, 0, 0]);
        assert_eq!(xterm(21), [0, 0, 255]);
        assert_eq!(xterm(231), [255, 255, 255]);

        // 95 is nearer 85; 135 nearer 170; 175 nearer 170; 215 nearer 255.
        assert_eq!(xterm(16 + 36 + 12 + 3), [85, 170, 170]);
        assert_eq!(xterm(16 + 3 * 36 + 4 * 6), [170, 255, 0]);

        // Greys: 8 and 238 go to 0 and 255; 128 to 170.
        assert_eq!(xterm(232), [0, 0, 0]);
        assert_eq!(xterm(255), [255, 255, 255]);
        assert_eq!(xterm(244), [170, 170, 170]);
    }

    #[test]
    fn true_colour_is_nearest() {
        assert_eq!(true_colour(192, 42, 43), [170, 0, 85]);
        assert_eq!(true_colour(213, 212, 127), [255, 170, 85]);
    }
}
