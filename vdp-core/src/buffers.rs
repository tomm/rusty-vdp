//! Buffers: blocks of data MOS stores in the VDP by ID (`VDU 23, 0, &A0`),
//! as agon-vdp's `buffers.h`, `buffer_stream.h` and
//! `multi_buffer_stream.h`.
//!
//! A block can be in several buffers at once (copy by reference), in a
//! buffer that is running (call and jump) and in a sample, and is changed in
//! place (adjust), so its bytes are atomics: [`Block`] is shared, not
//! copied.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};

/// Buffer ID that means "all buffers", "the current buffer" or "the end of
/// a list", and is never stored.
pub const ALL_BUFFERS: u16 = 65535;

/// The data of one block.
#[derive(Debug)]
pub struct BlockData {
    data: Box<[AtomicU8]>,
    /// For blocks made by "create" (3), which output can be sent to: where
    /// the next byte goes.
    write_pos: Option<AtomicU32>,
    /// A number no other block has had.
    id: u32,
    /// How many times it has been changed.
    changes: AtomicU32,
}

/// A shared block of buffer data.
pub type Block = Arc<BlockData>;

/// The next [`BlockData::id`].
fn next_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NEXT.fetch_add(1, Relaxed)
}

impl BlockData {
    /// A block holding `data`.
    pub fn new(data: Vec<u8>) -> Block {
        Arc::new(Self {
            data: data.into_iter().map(AtomicU8::new).collect(),
            write_pos: None,
            id: next_id(),
            changes: AtomicU32::new(0),
        })
    }

    /// A block of `size` zeros that output can be sent to.
    pub fn writable(size: usize) -> Block {
        Arc::new(Self {
            data: (0..size).map(|_| AtomicU8::new(0)).collect(),
            write_pos: Some(AtomicU32::new(0)),
            id: next_id(),
            changes: AtomicU32::new(0),
        })
    }

    /// As [`BlockData::writable`], or `None` if there is not the memory.
    pub fn try_writable(size: usize) -> Option<Block> {
        let mut data = Vec::new();
        data.try_reserve_exact(size).ok()?;
        data.extend((0..size).map(|_| AtomicU8::new(0)));

        Some(Arc::new(Self {
            data: data.into_boxed_slice(),
            write_pos: Some(AtomicU32::new(0)),
            id: next_id(),
            changes: AtomicU32::new(0),
        }))
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> Option<u8> {
        self.data.get(index).map(|b| b.load(Relaxed))
    }

    /// A stamp for what the block holds: another block's, or this one's
    /// once it has been changed, is different.
    pub(crate) fn stamp(&self) -> (u32, u32) {
        (self.id, self.changes.load(Relaxed))
    }

    /// Count a change. Blocks are only changed by the VDU loop, so this
    /// need not be one atomic step.
    #[inline]
    fn changed(&self) {
        let n = self.changes.load(Relaxed);
        self.changes.store(n.wrapping_add(1), Relaxed);
    }

    /// The bytes in `range`, if they are all in the block: to read, as
    /// changes made through this are not counted ([`BlockData::stamp`]).
    #[inline]
    pub(crate) fn slice(&self, range: core::ops::Range<usize>) -> Option<&[AtomicU8]> {
        self.data.get(range)
    }

    /// Set a byte. `false` if `index` is out of range.
    pub fn set(&self, index: usize, value: u8) -> bool {
        match self.data.get(index) {
            Some(b) => {
                b.store(value, Relaxed);
                self.changed();
                true
            }
            None => false,
        }
    }

    pub fn to_vec(&self) -> Vec<u8> {
        self.data.iter().map(|b| b.load(Relaxed)).collect()
    }

    /// Copy `data` in at `offset`; `false` (copying nothing) if it would
    /// not fit.
    pub fn write_at(&self, offset: usize, data: &[u8]) -> bool {
        let Some(to) = self.data.get(offset..offset + data.len()) else {
            return false;
        };

        for (d, &b) in to.iter().zip(data) {
            d.store(b, Relaxed);
        }
        self.changed();

        true
    }

    pub fn is_writable(&self) -> bool {
        self.write_pos.is_some()
    }

    /// Output a byte to a writable block: `false` once it is full.
    pub fn write(&self, value: u8) -> bool {
        let Some(pos) = &self.write_pos else {
            return false;
        };

        let p = pos.load(Relaxed) as usize;
        if p >= self.len() {
            return false;
        }

        self.data[p].store(value, Relaxed);
        self.changed();
        pos.store(p as u32 + 1, Relaxed);
        true
    }
}

/// A position in a buffer: a byte offset counted from the start of block
/// `block` (agon-vdp's `AdvancedOffset`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offset {
    pub offset: u32,
    pub block: usize,
}

impl Offset {
    pub fn new(offset: u32) -> Self {
        Self { offset, block: 0 }
    }
}

/// Move `offset` on to the block holding at least `size` bytes from it,
/// and return how many bytes that block holds from there (0: the offset is
/// past the end). As agon-vdp's `getBufferSpan`, an offset whose block holds
/// fewer than `size` bytes from it moves to the start of the next block.
pub fn span(blocks: &[Block], offset: &mut Offset, size: u32) -> usize {
    while let Some(block) = blocks.get(offset.block) {
        let len = block.len() as u32;
        if offset.offset.saturating_add(size) <= len {
            return (len - offset.offset) as usize;
        }

        offset.offset = offset.offset.saturating_sub(len);
        offset.block += 1;
    }
    0
}

/// The byte at `offset`, moving past it if `iterate`.
pub fn get_byte(blocks: &[Block], offset: &mut Offset, iterate: bool) -> Option<u8> {
    if span(blocks, offset, 1) == 0 {
        return None;
    }

    let b = blocks[offset.block].get(offset.offset as usize);
    if iterate {
        offset.offset += 1;
    }

    b
}

/// Set the byte at `offset`, moving past it if `iterate`.
pub fn set_byte(blocks: &[Block], offset: &mut Offset, value: u8, iterate: bool) -> bool {
    if span(blocks, offset, 1) == 0 {
        return false;
    }

    blocks[offset.block].set(offset.offset as usize, value);
    if iterate {
        offset.offset += 1;
    }

    true
}

/// Read `n` bytes, which must be in one block, from `offset`, moving past
/// them if `iterate`.
pub fn read_bytes(blocks: &[Block], offset: &mut Offset, n: u32, iterate: bool) -> Option<Vec<u8>> {
    if span(blocks, offset, n) == 0 {
        return None;
    }

    let block = &blocks[offset.block];
    let start = offset.offset as usize;
    let bytes = (start..start + n as usize)
        .filter_map(|i| block.get(i))
        .collect();

    if iterate {
        offset.offset += n;
    }

    Some(bytes)
}

/// All the blocks' data in one block. A single block is returned as it is.
pub fn consolidate(blocks: &[Block]) -> Block {
    if let [block] = blocks {
        return block.clone();
    }

    BlockData::new(blocks.iter().flat_map(|b| b.to_vec()).collect())
}

/// Split the blocks' data into blocks of `length` bytes (the last may be
/// shorter). A length of 0 gives no blocks.
pub fn split(blocks: &[Block], length: u16) -> Vec<Block> {
    if length == 0 {
        return Vec::new();
    }

    let data: Vec<u8> = blocks.iter().flat_map(|b| b.to_vec()).collect();
    data.chunks(usize::from(length))
        .map(|c| BlockData::new(c.to_vec()))
        .collect()
}

/// The shape of a matrix stored in a buffer by the matrix commands
/// (agon-vdp's `MatrixSize`): up to 15 rows and columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatrixSize {
    pub rows: u8,
    pub columns: u8,
}

impl MatrixSize {
    pub fn new(rows: u8, columns: u8) -> Self {
        Self {
            rows: rows & 0x0F,
            columns: columns & 0x0F,
        }
    }

    pub fn square(n: u8) -> Self {
        Self::new(n, n)
    }

    /// Number of values.
    pub fn size(self) -> usize {
        usize::from(self.rows) * usize::from(self.columns)
    }

    pub fn is_empty(self) -> bool {
        self.rows == 0 && self.columns == 0
    }
}

/// Things by 16-bit ID, such as buffers. (The standard library's own hash,
/// made to withstand attacks, takes the ESP32 microseconds.)
pub(crate) type IdMap<T> = HashMap<u16, T, std::hash::BuildHasherDefault<IdHasher>>;

/// Spreads the bits of an ID, all [`IdMap`] needs.
#[derive(Default)]
pub(crate) struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u16(b.into());
        }
    }

    #[inline]
    fn write_u16(&mut self, id: u16) {
        self.0 = (self.0 ^ u64::from(id)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// The buffers, each a list of blocks in the order they were written; the
/// matrices they hold; and the buffers called on events.
#[derive(Debug, Default)]
pub struct Buffers {
    map: IdMap<Vec<Block>>,
    matrices: HashMap<u16, MatrixSize>,
    callbacks: IdMap<BTreeSet<u16>>,
}

impl Buffers {
    pub fn get(&self, id: u16) -> Option<&[Block]> {
        self.map.get(&id).map(Vec::as_slice)
    }

    pub fn contains(&self, id: u16) -> bool {
        self.map.contains_key(&id)
    }

    /// Number of buffers.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get_mut(&mut self, id: u16) -> Option<&mut Vec<Block>> {
        self.map.get_mut(&id)
    }

    /// A buffer's blocks, creating it (empty) if need be.
    pub fn entry(&mut self, id: u16) -> &mut Vec<Block> {
        self.map.entry(id).or_default()
    }

    /// Append a block to a buffer, creating it if need be.
    pub fn push(&mut self, id: u16, block: Block) {
        self.entry(id).push(block);
    }

    /// Replace a buffer's blocks.
    pub fn set(&mut self, id: u16, blocks: Vec<Block>) {
        self.map.insert(id, blocks);
    }

    /// Remove a buffer and its matrix shape. `false` if it did not exist.
    pub fn remove(&mut self, id: u16) -> bool {
        self.matrices.remove(&id);
        self.map.remove(&id).is_some()
    }

    /// Remove all buffers and matrix shapes. Callbacks stay.
    pub fn clear(&mut self) {
        self.map.clear();
        self.matrices.clear();
    }

    pub fn matrix_size(&self, id: u16) -> MatrixSize {
        self.matrices.get(&id).copied().unwrap_or_default()
    }

    pub fn set_matrix_size(&mut self, id: u16, size: MatrixSize) {
        self.matrices.insert(id, size);
    }

    /// Call buffer `id` on event `kind`.
    pub fn add_callback(&mut self, id: u16, kind: u16) {
        self.callbacks.entry(kind).or_default().insert(id);
    }

    /// Stop calling buffer `id` on event `kind`. [`ALL_BUFFERS`] as `id`
    /// removes all of the event's callbacks, and as `kind`, the buffer's
    /// callbacks on all events.
    pub fn remove_callback(&mut self, id: u16, kind: u16) {
        if kind == ALL_BUFFERS {
            let kinds: Vec<u16> = self.callbacks.keys().copied().collect();
            for k in kinds {
                self.remove_callback(id, k);
            }
        } else if id == ALL_BUFFERS {
            self.callbacks.remove(&kind);
        } else if let Some(ids) = self.callbacks.get_mut(&kind) {
            ids.remove(&id);
        }
    }

    /// The buffers to call on event `kind`.
    pub fn callbacks(&self, kind: u16) -> Vec<u16> {
        self.callbacks
            .get(&kind)
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default()
    }
}

/// Reading a buffer as a VDU command stream (agon-vdp's
/// `MultiBufferStream`). It holds its own references to the blocks, so it
/// carries on if the buffer is changed or cleared while it runs.
#[derive(Clone, Debug)]
pub struct BufferStream {
    blocks: Vec<Block>,
    block: usize,
    pos: usize,
}

impl BufferStream {
    pub fn new(blocks: Vec<Block>) -> Self {
        Self {
            blocks,
            block: 0,
            pos: 0,
        }
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Skip blocks that have been read to the end.
    fn normalise(&mut self) {
        while self
            .blocks
            .get(self.block)
            .is_some_and(|b| self.pos >= b.len())
        {
            self.block += 1;
            self.pos = 0;
        }
    }

    /// Whether there is more to read.
    pub fn available(&mut self) -> bool {
        self.normalise();
        self.block < self.blocks.len()
    }

    pub fn read(&mut self) -> Option<u8> {
        self.normalise();
        let b = self.blocks.get(self.block)?.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    /// The current position.
    pub fn tell(&mut self) -> Offset {
        self.normalise();
        Offset {
            offset: self.pos as u32,
            block: self.block,
        }
    }

    /// Move to `offset`; past the end if it is beyond the data.
    pub fn seek(&mut self, offset: Offset) {
        let mut position = offset.offset as usize;
        for i in offset.block..self.blocks.len() {
            let len = self.blocks[i].len();
            if position < len {
                self.block = i;
                self.pos = position;
                return;
            }
            position -= len;
        }

        self.block = self.blocks.len();
        self.pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(data: &[&[u8]]) -> Vec<Block> {
        data.iter().map(|b| BlockData::new(b.to_vec())).collect()
    }

    #[test]
    fn span_moves_to_the_block_holding_the_offset() {
        let b = blocks(&[&[1, 2, 3], &[4, 5], &[6]]);
        let mut o = Offset::new(4);
        assert_eq!(span(&b, &mut o, 1), 1);
        assert_eq!(
            o,
            Offset {
                offset: 1,
                block: 1
            }
        );

        // Two bytes from offset 2 do not fit in block 0: the next block.
        let mut o = Offset::new(2);
        assert_eq!(span(&b, &mut o, 2), 2);
        assert_eq!(
            o,
            Offset {
                offset: 0,
                block: 1
            }
        );

        let mut o = Offset::new(6);
        assert_eq!(span(&b, &mut o, 1), 0);
    }

    #[test]
    fn stream_reads_seeks_and_tells_across_blocks() {
        let mut s = BufferStream::new(blocks(&[&[1, 2], &[], &[3]]));
        assert_eq!(s.read(), Some(1));
        assert_eq!(s.read(), Some(2));

        assert_eq!(
            s.tell(),
            Offset {
                offset: 0,
                block: 2
            }
        );

        assert_eq!(s.read(), Some(3));
        assert!(!s.available());
        assert_eq!(s.read(), None);

        s.seek(Offset::new(1));
        assert_eq!(s.read(), Some(2));

        s.seek(Offset {
            offset: 5,
            block: 0,
        });
        assert!(!s.available());
    }

    #[test]
    fn writable_block_takes_output_until_full() {
        let b = BlockData::writable(2);
        assert!(b.write(7) && b.write(8) && !b.write(9));
        assert_eq!(b.to_vec(), [7, 8]);
        assert!(!BlockData::new(vec![0]).write(1));
    }

    #[test]
    fn split_and_consolidate() {
        let b = blocks(&[&[1, 2, 3], &[4, 5]]);
        let parts: Vec<Vec<u8>> = split(&b, 2).iter().map(|b| b.to_vec()).collect();
        assert_eq!(parts, [vec![1, 2], vec![3, 4], vec![5]]);

        assert_eq!(consolidate(&b).to_vec(), [1, 2, 3, 4, 5]);
        assert!(Arc::ptr_eq(&consolidate(&b[..1]), &b[0]));
    }

    #[test]
    fn callbacks_added_and_removed() {
        let mut bufs = Buffers::default();
        bufs.add_callback(1, 0);
        bufs.add_callback(2, 0);
        bufs.add_callback(1, 4);
        assert_eq!(bufs.callbacks(0), [1, 2]);

        bufs.remove_callback(1, ALL_BUFFERS);
        assert_eq!(bufs.callbacks(0), [2]);
        assert!(bufs.callbacks(4).is_empty());

        bufs.remove_callback(ALL_BUFFERS, 0);
        assert!(bufs.callbacks(0).is_empty());
    }
}
