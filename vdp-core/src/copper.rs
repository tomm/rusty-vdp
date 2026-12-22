//! The copper (`VDU 23, 0, &C4`, while VDP variable `&0310` is set), as
//! agon-vdp's `vdu_sys_copper` and vdp-gl's `VGAPalettedController`: extra
//! hardware palettes, by ID, and a signal list choosing the palette for each
//! band of rows down the screen. Only 2-, 4- and 16-colour modes have them;
//! a mode change deletes the palettes and resets the list.
//!
//! Palette 0 is the hardware palette `VDU 19` sets. A new palette starts as
//! a copy of it. The signal list holds, for each band, the palette it used
//! when the list was set (palette 0 if there was no such palette); if that
//! palette is deleted, the band goes back to palette 0.

use std::collections::HashMap;

use crate::buffers::ALL_BUFFERS;
use crate::video::{PaletteBand, Rgb222};
use crate::{Hal, RustyVdp, debug_log};

/// VDP variable that enables the copper commands (agon-vdp's
/// `VDPVAR_COPPER`).
pub(crate) const VDPVAR_COPPER: u16 = 0x0310;

/// `VDU 23, 0, &C4` commands.
const COPPER_CREATE_PALETTE: u8 = 0;
const COPPER_DELETE_PALETTE: u8 = 1;
const COPPER_SET_PALETTE_COLOUR: u8 = 2;
const COPPER_UPDATE_SIGNALLIST: u8 = 3;
const COPPER_RESET_SIGNALLIST: u8 = 4;

/// The copper's palettes and signal list.
#[derive(Debug)]
pub struct Copper {
    /// The palettes other than 0, by ID.
    palettes: HashMap<u16, Vec<Rgb222>>,
    /// The signal list: for each band, the row after its last (kept in 16
    /// bits, as vdp-gl does) and its palette. Never empty.
    list: Vec<(u16, u16)>,
}

impl Default for Copper {
    fn default() -> Self {
        Copper {
            palettes: HashMap::new(),
            list: vec![(0, 0)],
        }
    }
}

impl Copper {
    /// Whether there are no palettes but 0.
    pub fn palettes_is_empty(&self) -> bool {
        self.palettes.is_empty()
    }

    /// Delete palette `id` (not 0): bands showing it go back to palette 0.
    fn delete(&mut self, id: u16) {
        if self.palettes.remove(&id).is_some() {
            for band in &mut self.list {
                if band.1 == id {
                    band.1 = 0;
                }
            }
        }
    }

    /// vdp-gl's `updateSignalList` from `(rows, palette ID)` pairs: with
    /// none, only the first band is kept.
    fn set_list(&mut self, pairs: &[(u16, u16)]) {
        if pairs.is_empty() {
            self.list.truncate(1);
            return;
        }

        let mut row = 0u32;
        self.list = pairs
            .iter()
            .map(|&(rows, id)| {
                row += u32::from(rows);
                let id = if self.palettes.contains_key(&id) {
                    id
                } else {
                    0
                };
                (row as u16, id)
            })
            .collect();
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &C4, command, ...`, once VDP variable `&0310` is set.
    pub(crate) fn vdu_sys_copper(&mut self) {
        let Some(command) = self.read_byte_t() else {
            return;
        };

        // As agon-vdp, the arguments are read in every mode, but only
        // paletted modes act on them.
        let paletted = self.palette.is_paletted();

        match command {
            COPPER_CREATE_PALETTE => {
                if let Some(id) = self.read_word_t()
                    && paletted
                {
                    self.create_copper_palette(id);
                }
            }
            COPPER_DELETE_PALETTE => {
                if let Some(id) = self.read_word_t()
                    && paletted
                {
                    match id {
                        0 => {}
                        // vdp-gl deletes every palette while walking the
                        // map it erases from: here they all go.
                        ALL_BUFFERS => {
                            let ids: Vec<u16> = self.copper.palettes.keys().copied().collect();
                            for id in ids {
                                self.copper.delete(id);
                            }
                        }
                        _ => self.copper.delete(id),
                    }

                    self.update_hardware_palette();
                }
            }
            COPPER_SET_PALETTE_COLOUR => {
                let Some(id) = self.read_word_t() else {
                    return;
                };

                let mut args = [0u8; 4];
                for a in &mut args {
                    let Some(b) = self.read_byte_t() else {
                        return;
                    };
                    *a = b;
                }

                if paletted {
                    let [index, r, g, b] = args;
                    let colour = Rgb222::from_levels(r >> 6, g >> 6, b >> 6);
                    self.set_copper_palette_colour(id, index, colour);
                }
            }
            COPPER_UPDATE_SIGNALLIST => {
                if let Some(id) = self.read_word_t() {
                    self.update_signal_list(id, paletted);
                }
            }
            COPPER_RESET_SIGNALLIST => {
                if paletted {
                    self.copper.set_list(&[(0, 0)]);
                    self.update_hardware_palette();
                }
            }
            _ => {}
        }
    }

    /// Make palette `id` a copy of palette 0, whether or not it exists
    /// (vdp-gl's `createPalette`).
    fn create_copper_palette(&mut self, id: u16) {
        if id != 0 {
            let copy = self.palette.hardware().to_vec();
            self.copper.palettes.insert(id, copy);
            self.update_hardware_palette();
        }
    }

    /// Set entry `index` (wrapped to the mode's colours) of palette `id`,
    /// creating it if need be (vdp-gl's `setItemInPalette`).
    fn set_copper_palette_colour(&mut self, id: u16, index: u8, colour: Rgb222) {
        if id == 0 {
            self.palette.set_hardware(index, colour);
        } else {
            let copy = self.palette.hardware().to_vec();
            let p = self.copper.palettes.entry(id).or_insert(copy);
            let n = p.len();
            p[usize::from(index) % n] = colour;
        }

        self.update_hardware_palette();
    }

    /// `COPPER_UPDATE_SIGNALLIST`: the signal list from the first block of
    /// buffer `id`, as 16-bit `(rows, palette ID)` pairs.
    fn update_signal_list(&mut self, id: u16, paletted: bool) {
        let Some(blocks) = self.buffers.get(id) else {
            debug_log!(self, "vdu_sys_copper: buffer {} not found\n\r", id);
            return;
        };

        // agon-vdp reads a block that is not there if the buffer is empty.
        let Some(block) = blocks.first() else {
            return;
        };

        let pairs: Vec<(u16, u16)> = block
            .to_vec()
            .chunks_exact(4)
            .map(|c| {
                (
                    u16::from_le_bytes([c[0], c[1]]),
                    u16::from_le_bytes([c[2], c[3]]),
                )
            })
            .collect();

        if paletted {
            self.copper.set_list(&pairs);
            self.update_hardware_palette();
        }
    }

    /// Send the hardware palette, with the copper's bands if they use
    /// palettes other than 0, to the HAL.
    pub(crate) fn update_hardware_palette(&mut self) {
        let hw = self.palette.hardware();
        let palette = |id: u16| match id {
            0 => hw,
            _ => self.copper.palettes.get(&id).map_or(hw, Vec::as_slice),
        };

        let list = &self.copper.list;
        if list.iter().all(|b| b.1 == list[0].1) {
            self.hal.video_set_palette(palette(list[0].1));
        } else {
            let bands: Vec<PaletteBand> = list
                .iter()
                .map(|&(end_row, id)| PaletteBand {
                    end_row,
                    palette: palette(id),
                })
                .collect();
            self.hal.video_set_palette_bands(&bands);
        }
    }

    /// After a mode change: no palettes but 0, and the default list.
    pub(crate) fn reset_copper(&mut self) {
        self.copper = Copper::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_list_rows_accumulate() {
        let mut c = Copper::default();
        c.palettes.insert(1, vec![Rgb222::BLACK; 2]);
        c.set_list(&[(10, 1), (20, 7), (5, 1)]);
        // Palette 7 does not exist: palette 0.
        assert_eq!(c.list, [(10, 1), (30, 0), (35, 1)]);

        c.set_list(&[]);
        assert_eq!(c.list, [(10, 1)]);

        c.set_list(&[(10, 1), (20, 1)]);
        c.delete(1);
        assert_eq!(c.list, [(10, 0), (30, 0)]);
    }
}
