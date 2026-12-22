//! Audio samples: 8-bit sample data held in buffer blocks, as agon-vdp's
//! `AudioSample`.

use std::sync::atomic::{AtomicI32, AtomicU16, Ordering};

use crate::buffers::Block;

/// `AUDIO_FORMAT_8BIT_UNSIGNED`: samples are 0-255, 128 = silence. Any
/// other format value is signed.
pub const FORMAT_UNSIGNED: u8 = 1;

/// A sample. Its data is fixed; its tuning and repeat points can be changed
/// while it plays, so they are atomics shared with the players.
#[derive(Debug)]
pub struct Sample {
    /// The data, in the blocks of the buffer it was made from.
    blocks: Vec<Block>,
    format: u8,
    /// The rate the sample was recorded at, in Hz.
    pub(crate) rate: u32,
    base_frequency: AtomicU16,
    repeat_start: AtomicI32,
    /// -1: repeat to the end.
    repeat_length: AtomicI32,
}

/// A read position within a [`Sample`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SampleCursor {
    block: usize,
    index: usize,
}

impl Sample {
    pub(crate) fn new(blocks: Vec<Block>, format: u8, rate: u32, base_frequency: u16) -> Self {
        Self {
            blocks,
            format,
            rate,
            base_frequency: AtomicU16::new(base_frequency),
            repeat_start: AtomicI32::new(0),
            repeat_length: AtomicI32::new(-1),
        }
    }

    /// Length in samples.
    pub(crate) fn len(&self) -> u32 {
        self.blocks
            .iter()
            .map(|b| b.len() as u32)
            .fold(0, u32::wrapping_add)
    }

    pub(crate) fn base_frequency(&self) -> u16 {
        self.base_frequency.load(Ordering::Relaxed)
    }

    pub(crate) fn set_base_frequency(&self, frequency: u16) {
        self.base_frequency.store(frequency, Ordering::Relaxed);
    }

    pub(crate) fn repeat_start(&self) -> i32 {
        self.repeat_start.load(Ordering::Relaxed)
    }

    pub(crate) fn set_repeat_start(&self, start: i32) {
        self.repeat_start.store(start, Ordering::Relaxed);
    }

    pub(crate) fn set_repeat_length(&self, length: i32) {
        self.repeat_length.store(length, Ordering::Relaxed);
    }

    /// Read the sample at `cursor` (0 past the end) and advance it.
    pub(crate) fn read(&self, cursor: &mut SampleCursor) -> i8 {
        let Some(block) = self.blocks.get(cursor.block) else {
            return 0;
        };

        let value = block.get(cursor.index).unwrap_or(0);
        cursor.index += 1;
        if cursor.index >= block.len() {
            cursor.index = 0;
            cursor.block += 1;
        }

        if self.format == FORMAT_UNSIGNED {
            value.wrapping_sub(128) as i8
        } else {
            value as i8
        }
    }

    /// Move `cursor` to `position`; returns how many samples to play from
    /// there before jumping back to the repeat start (0: never).
    pub(crate) fn seek(&self, position: u32, cursor: &mut SampleCursor) -> i32 {
        let length = self.repeat_length.load(Ordering::Relaxed);
        let count = if length < 0 {
            self.len().wrapping_sub(position) as i32
        } else if length > 0 {
            self.repeat_start()
                .wrapping_add(length)
                .wrapping_sub(position as i32)
        } else {
            0
        };

        let mut index = position as usize;
        let mut block = 0;
        while block < self.blocks.len() && index >= self.blocks[block].len() {
            index -= self.blocks[block].len();
            block += 1;
        }

        *cursor = SampleCursor { block, index };
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffers::BlockData;

    fn blocks(data: &[&[u8]]) -> Vec<Block> {
        data.iter().map(|b| BlockData::new(b.to_vec())).collect()
    }

    #[test]
    fn reads_across_blocks_then_zero() {
        let s = Sample::new(blocks(&[&[1, 2], &[3]]), 0, 16384, 0);
        let mut c = SampleCursor::default();
        let read: Vec<i8> = (0..5).map(|_| s.read(&mut c)).collect();
        assert_eq!(read, [1, 2, 3, 0, 0]);
    }

    #[test]
    fn unsigned_samples_are_centred() {
        let s = Sample::new(blocks(&[&[0, 128, 255]]), FORMAT_UNSIGNED, 16384, 0);
        let mut c = SampleCursor::default();
        let read: Vec<i8> = (0..3).map(|_| s.read(&mut c)).collect();
        assert_eq!(read, [-128, 0, 127]);
    }

    #[test]
    fn seek_finds_block_and_repeat_count() {
        let s = Sample::new(blocks(&[&[1, 2], &[3, 4, 5]]), 0, 16384, 0);
        let mut c = SampleCursor::default();
        assert_eq!(s.seek(3, &mut c), 2);
        assert_eq!(s.read(&mut c), 4);

        s.set_repeat_start(1);
        s.set_repeat_length(2);
        assert_eq!(s.seek(1, &mut c), 2);

        s.set_repeat_length(0);
        assert_eq!(s.seek(1, &mut c), 0);
    }
}
