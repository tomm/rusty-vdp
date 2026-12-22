//! Buffered commands, `VDU 23, 0, &A0, id; command, ...`, as agon-vdp's
//! `vdu_buffered.h`: storing data in buffers, editing it, running VDU
//! commands stored in buffers, matrices and transforms, compression, and
//! calling buffers on events.
//!
//! A buffer ID of 65535 ([`ALL_BUFFERS`]) means all buffers to "clear",
//! and the buffer being run to the commands that resolve it.
//!
//! The per-command logs are audio logs (feature `log-audio`), as buffers
//! mostly hold samples.

use crate::buffers::{
    self, ALL_BUFFERS, Block, BlockData, BufferStream, MatrixSize, Offset, get_byte, read_bytes,
    set_byte, span,
};
use crate::compression::{self, Decompressor};
use crate::matrix::{self, Format};
use crate::{Hal, Output, RustyVdp, audio_log, debug_log};

const BUFFERED_WRITE: u8 = 0x00;
const BUFFERED_CALL: u8 = 0x01;
const BUFFERED_CLEAR: u8 = 0x02;
const BUFFERED_CREATE: u8 = 0x03;
const BUFFERED_SET_OUTPUT: u8 = 0x04;
const BUFFERED_ADJUST: u8 = 0x05;
const BUFFERED_COND_CALL: u8 = 0x06;
const BUFFERED_JUMP: u8 = 0x07;
const BUFFERED_COND_JUMP: u8 = 0x08;
const BUFFERED_OFFSET_JUMP: u8 = 0x09;
const BUFFERED_OFFSET_COND_JUMP: u8 = 0x0A;
const BUFFERED_OFFSET_CALL: u8 = 0x0B;
const BUFFERED_OFFSET_COND_CALL: u8 = 0x0C;
const BUFFERED_COPY: u8 = 0x0D;
const BUFFERED_CONSOLIDATE: u8 = 0x0E;
const BUFFERED_SPLIT: u8 = 0x0F;
const BUFFERED_SPLIT_INTO: u8 = 0x10;
const BUFFERED_SPLIT_FROM: u8 = 0x11;
const BUFFERED_SPLIT_BY: u8 = 0x12;
const BUFFERED_SPLIT_BY_INTO: u8 = 0x13;
const BUFFERED_SPLIT_BY_FROM: u8 = 0x14;
const BUFFERED_SPREAD_INTO: u8 = 0x15;
const BUFFERED_SPREAD_FROM: u8 = 0x16;
const BUFFERED_REVERSE_BLOCKS: u8 = 0x17;
const BUFFERED_REVERSE: u8 = 0x18;
const BUFFERED_COPY_REF: u8 = 0x19;
const BUFFERED_COPY_AND_CONSOLIDATE: u8 = 0x1A;
const BUFFERED_AFFINE_TRANSFORM: u8 = 0x20;
const BUFFERED_AFFINE_TRANSFORM_3D: u8 = 0x21;
const BUFFERED_MATRIX: u8 = 0x22;
const BUFFERED_TRANSFORM_BITMAP: u8 = 0x28;
const BUFFERED_TRANSFORM_DATA: u8 = 0x29;
const BUFFERED_READ_VARIABLE: u8 = 0x30;
const BUFFERED_COMPRESS: u8 = 0x40;
const BUFFERED_DECOMPRESS: u8 = 0x41;
const BUFFERED_EXPAND_BITMAP: u8 = 0x48;
const BUFFERED_ADD_CALLBACK: u8 = 0x50;
const BUFFERED_REMOVE_CALLBACK: u8 = 0x51;
const BUFFERED_DEBUG_INFO: u8 = 0x80;

/// Adjust operations, and the flags with them.
const ADJUST_NOT: u8 = 0;
const ADJUST_NEG: u8 = 1;
const ADJUST_SET: u8 = 2;
const ADJUST_ADD: u8 = 3;
const ADJUST_ADD_CARRY: u8 = 4;
const ADJUST_AND: u8 = 5;
const ADJUST_OR: u8 = 6;
const ADJUST_XOR: u8 = 7;
const ADJUST_OP_MASK: u8 = 0x0F;
const ADJUST_ADVANCED_OFFSETS: u8 = 0x10;
const ADJUST_BUFFER_VALUE: u8 = 0x20;
const ADJUST_MULTI_TARGET: u8 = 0x40;
const ADJUST_MULTI_OPERAND: u8 = 0x80;

/// Conditions, and the flags with them.
const COND_EXISTS: u8 = 0;
const COND_NOT_EXISTS: u8 = 1;
const COND_EQUAL: u8 = 2;
const COND_NOT_EQUAL: u8 = 3;
const COND_LESS: u8 = 4;
const COND_GREATER: u8 = 5;
const COND_LESS_EQUAL: u8 = 6;
const COND_GREATER_EQUAL: u8 = 7;
const COND_AND: u8 = 8;
const COND_OR: u8 = 9;
const COND_OP_MASK: u8 = 0x0F;
const COND_ADVANCED_OFFSETS: u8 = 0x10;
const COND_BUFFER_VALUE: u8 = 0x20;
const COND_VAR_VALUE: u8 = 0x40;
const COND_16BIT: u8 = 0x80;

/// Reverse options.
const REVERSE_16BIT: u8 = 0x01;
const REVERSE_32BIT: u8 = 0x02;
const REVERSE_SIZE: u8 = 0x03;
const REVERSE_CHUNKED: u8 = 0x04;
const REVERSE_BLOCK: u8 = 0x08;

/// Expand bitmap options.
const EXPAND_BITMAP_SIZE: u8 = 0x07;
const EXPAND_BITMAP_ALIGNED: u8 = 0x08;
const EXPAND_BITMAP_USEBUFFER: u8 = 0x10;

/// Affine transform operations, and the flags with them.
const AFFINE_IDENTITY: u8 = 0;
const AFFINE_INVERT: u8 = 1;
const AFFINE_ROTATE: u8 = 2;
const AFFINE_ROTATE_RAD: u8 = 3;
const AFFINE_MULTIPLY: u8 = 4;
const AFFINE_SCALE: u8 = 5;
const AFFINE_TRANSLATE: u8 = 6;
const AFFINE_TRANSLATE_OS_COORDS: u8 = 7;
const AFFINE_SHEAR: u8 = 8;
const AFFINE_SKEW: u8 = 9;
const AFFINE_SKEW_RAD: u8 = 10;
const AFFINE_TRANSFORM: u8 = 11;
const AFFINE_TRANSLATE_BITMAP: u8 = 12;
const AFFINE_OP_MASK: u8 = 0x0F;
const AFFINE_OP_ADVANCED_OFFSETS: u8 = 0x10;
const AFFINE_OP_BUFFER_VALUE: u8 = 0x20;
const AFFINE_OP_MULTI_FORMAT: u8 = 0x40;

/// Matrix operations, and the flags with them.
const MATRIX_SET: u8 = 0;
const MATRIX_SET_VALUE: u8 = 1;
const MATRIX_FILL: u8 = 2;
const MATRIX_DIAGONAL: u8 = 3;
const MATRIX_ADD: u8 = 4;
const MATRIX_SUBTRACT: u8 = 5;
const MATRIX_MULTIPLY: u8 = 6;
const MATRIX_SCALAR_MULTIPLY: u8 = 7;
const MATRIX_SUBMATRIX: u8 = 8;
const MATRIX_INSERT_ROW: u8 = 9;
const MATRIX_INSERT_COLUMN: u8 = 10;
const MATRIX_DELETE_ROW: u8 = 11;
const MATRIX_DELETE_COLUMN: u8 = 12;
const MATRIX_OP_MASK: u8 = 0x0F;
const MATRIX_OP_ADVANCED_OFFSETS: u8 = 0x10;
const MATRIX_OP_BUFFER_VALUE: u8 = 0x20;

/// Transform bitmap options.
const TRANSFORM_BITMAP_EXPLICIT_SIZE: u8 = 0x02;

/// Transform data options.
const TRANSFORM_DATA_HAS_SIZE: u8 = 0x01;
const TRANSFORM_DATA_HAS_OFFSET: u8 = 0x02;
const TRANSFORM_DATA_HAS_STRIDE: u8 = 0x04;
const TRANSFORM_DATA_HAS_LIMIT: u8 = 0x08;
const TRANSFORM_DATA_ADVANCED: u8 = 0x10;
const TRANSFORM_DATA_BUFFER_ARGS: u8 = 0x20;
const TRANSFORM_DATA_PER_BLOCK: u8 = 0x40;

/// Read variable options.
const READ_VAR_BIG_ENDIAN: u8 = 0x01;
const READ_VAR_ADVANCED_OFFSETS: u8 = 0x10;
const READ_VAR_USE_DEFAULT: u8 = 0x40;
const READ_VAR_16BIT: u8 = 0x80;

/// Events buffers can be called on (`CALLBACK_*`).
pub(crate) const CALLBACK_VSYNC: u16 = 0;
pub(crate) const CALLBACK_MODE_CHANGE: u16 = 1;
pub(crate) const CALLBACK_KEYBOARD: u16 = 2;
pub(crate) const CALLBACK_MOUSE: u16 = 3;
pub(crate) const CALLBACK_PALETTE: u16 = 4;
pub(crate) const CALLBACK_READPIXEL: u16 = 5;
/// Before a VDP packet is sent: OR'd with the packet code.
pub(crate) const CALLBACK_SENDING_VDPP: u16 = 0x0100;
/// After a VDP packet is sent: OR'd with the packet code.
pub(crate) const CALLBACK_SENT_VDPP: u16 = 0x0180;

/// How deep buffer calls can be nested (agon-vdp runs out of stack at
/// about 14).
const MAX_CALL_DEPTH: usize = 256;
/// How deep callbacks can be nested: a callback that sends a VDP packet
/// can call more. Each level uses the stack.
const MAX_CALLBACK_DEPTH: u8 = 4;

/// The state of a buffer call's caller, restored when the called buffer
/// ends.
#[derive(Debug)]
pub(crate) struct CallFrame {
    buffer_id: u16,
    input: Option<BufferStream>,
    /// The caller's output and original output (not for a buffer calling
    /// itself, as agon-vdp).
    outputs: Option<(Output, Output)>,
}

/// VDP variable (test flag) that enables the matrix and transform commands.
pub(crate) const TESTFLAG_AFFINE_TRANSFORM: u16 = 1;

/// One step of an adjustment of a byte: agon-vdp's `AdjustSingle`. Add
/// with carry treats bytes as little-endian; operations 8-15 leave the
/// target alone.
fn adjust_byte(op: u8, target: u8, operand: u8, carry: &mut bool) -> u8 {
    match op {
        ADJUST_NOT => !target,
        ADJUST_NEG => target.wrapping_neg(),
        ADJUST_SET => operand,
        ADJUST_ADD => target.wrapping_add(operand),
        ADJUST_ADD_CARRY => {
            let sum = u16::from(target) + u16::from(operand) + u16::from(*carry);
            *carry = sum > 0xFF;
            sum as u8
        }
        ADJUST_AND => target & operand,
        ADJUST_OR => target | operand,
        ADJUST_XOR => target ^ operand,
        _ => target,
    }
}

/// Read 1 or 2 bytes of a buffer (from one block) as agon-vdp's conditions
/// do: into an `int32_t` that was -1, so the bytes above them stay set.
/// -1 if they cannot be read.
fn condition_value(blocks: Option<&[Block]>, mut offset: Offset, n: u32) -> i32 {
    let Some(bytes) = blocks.and_then(|b| read_bytes(b, &mut offset, n, false)) else {
        return -1;
    };

    let mut v = u32::MAX.to_le_bytes();
    v[..bytes.len()].copy_from_slice(&bytes);
    i32::from_le_bytes(v)
}

/// Reverse the `size`-byte values in `data`, as agon-vdp's `reverseValues`.
fn reverse_values(data: &mut [u8], size: usize) {
    let Some(end) = data.len().checked_sub(size) else {
        return;
    };

    if size == 1 {
        data.reverse();
        return;
    }

    for i in 0..=end / (size * 2) {
        let source = i * size;
        let target = end - source;
        for j in 0..size {
            data.swap(source + j, target + j);
        }
    }
}

/// The next target of a split or spread (agon-vdp's `updateTarget`):
/// with `iterate`, the next buffer ID up from the one target, stopping at
/// 65534; otherwise the next ID in the list, round and round. Returns
/// whether to go on iterating (which clears each target before use).
fn next_target(targets: &mut [u16], index: &mut usize, iterate: bool) -> bool {
    if iterate {
        let id = &mut targets[*index];
        if *id >= 65534 {
            return false;
        }
        *id += 1;
        true
    } else {
        *index = (*index + 1) % targets.len();
        false
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &A0, id; command, ...`
    pub(crate) fn vdu_sys_buffered(&mut self) {
        let Some(id) = self.read_word_t() else { return };
        let Some(command) = self.read_byte_t() else {
            return;
        };

        match command {
            BUFFERED_WRITE => {
                if let Some(length) = self.read_word_t() {
                    self.buffer_write(id, u32::from(length));
                }
            }
            BUFFERED_CALL => self.buffer_call(id, Offset::default()),
            BUFFERED_CLEAR => self.buffer_clear(id),
            BUFFERED_CREATE => {
                if let Some(size) = self.read_word_t() {
                    self.buffer_create(id, usize::from(size));
                }
            }
            BUFFERED_SET_OUTPUT => self.set_output(id),
            BUFFERED_ADJUST => self.buffer_adjust(id),
            BUFFERED_COND_CALL => {
                if self.buffer_conditional() {
                    self.buffer_call(id, Offset::default());
                }
            }
            BUFFERED_JUMP => self.buffer_jump(id, jump_offset(id)),
            BUFFERED_COND_JUMP => {
                if self.buffer_conditional() {
                    self.buffer_jump(id, jump_offset(id));
                }
            }
            BUFFERED_OFFSET_JUMP => {
                if let Some(offset) = self.read_offset(true) {
                    self.buffer_jump(id, offset);
                }
            }
            BUFFERED_OFFSET_COND_JUMP => {
                if let Some(offset) = self.read_offset(true)
                    && self.buffer_conditional()
                {
                    self.buffer_jump(id, offset);
                }
            }
            BUFFERED_OFFSET_CALL => {
                if let Some(offset) = self.read_offset(true) {
                    self.buffer_call(id, offset);
                }
            }
            BUFFERED_OFFSET_COND_CALL => {
                if let Some(offset) = self.read_offset(true)
                    && self.buffer_conditional()
                {
                    self.buffer_call(id, offset);
                }
            }
            BUFFERED_COPY => {
                if let Some(sources) = self.read_buffer_ids("source") {
                    self.buffer_copy(id, &sources);
                }
            }
            BUFFERED_CONSOLIDATE => self.buffer_consolidate(id),
            BUFFERED_SPLIT => {
                if let Some(length) = self.read_word_t() {
                    self.buffer_split_into(id, length, &mut [id], false);
                }
            }
            BUFFERED_SPLIT_INTO => {
                if let Some(length) = self.read_word_t()
                    && let Some(mut targets) = self.read_buffer_ids("target")
                {
                    self.buffer_split_into(id, length, &mut targets, false);
                }
            }
            BUFFERED_SPLIT_FROM => {
                if let Some(length) = self.read_word_t()
                    && let Some(start) = self.read_word_t()
                    && start != ALL_BUFFERS
                {
                    self.buffer_split_into(id, length, &mut [start], true);
                }
            }
            BUFFERED_SPLIT_BY => {
                if let Some(width) = self.read_word_t()
                    && let Some(chunks) = self.read_word_t()
                {
                    self.buffer_split_by_into(id, width, chunks, &mut [id], false);
                }
            }
            BUFFERED_SPLIT_BY_INTO => {
                if let Some(width) = self.read_word_t()
                    && let Some(mut targets) = self.read_buffer_ids("target")
                {
                    let chunks = targets.len() as u16;
                    self.buffer_split_by_into(id, width, chunks, &mut targets, false);
                }
            }
            BUFFERED_SPLIT_BY_FROM => {
                if let Some(width) = self.read_word_t()
                    && let Some(chunks) = self.read_word_t()
                    && let Some(start) = self.read_word_t()
                    && start != ALL_BUFFERS
                {
                    self.buffer_split_by_into(id, width, chunks, &mut [start], true);
                }
            }
            BUFFERED_SPREAD_INTO => {
                if let Some(mut targets) = self.read_buffer_ids("target") {
                    self.buffer_spread_into(id, &mut targets, false);
                }
            }
            BUFFERED_SPREAD_FROM => {
                if let Some(start) = self.read_word_t()
                    && start != ALL_BUFFERS
                {
                    self.buffer_spread_into(id, &mut [start], true);
                }
            }
            BUFFERED_REVERSE_BLOCKS => {
                if let Some(blocks) = self.buffers.get_mut(id) {
                    blocks.reverse();
                }
            }
            BUFFERED_REVERSE => {
                if let Some(options) = self.read_byte_t() {
                    self.buffer_reverse(id, options);
                }
            }
            BUFFERED_COPY_REF => {
                if let Some(sources) = self.read_buffer_ids("source") {
                    self.buffer_copy_ref(id, &sources);
                }
            }
            BUFFERED_COPY_AND_CONSOLIDATE => {
                if let Some(sources) = self.read_buffer_ids("source") {
                    self.buffer_copy_and_consolidate(id, &sources);
                }
            }
            BUFFERED_AFFINE_TRANSFORM | BUFFERED_AFFINE_TRANSFORM_3D
                if self.is_vdp_variable_set(TESTFLAG_AFFINE_TRANSFORM) =>
            {
                if let Some(op) = self.read_byte_t() {
                    self.buffer_affine_transform(id, op, command == BUFFERED_AFFINE_TRANSFORM_3D);
                }
            }
            BUFFERED_MATRIX if self.is_vdp_variable_set(TESTFLAG_AFFINE_TRANSFORM) => {
                if let Some(op) = self.read_byte_t()
                    && let Some(rows) = self.read_byte_t()
                    && let Some(columns) = self.read_byte_t()
                {
                    self.buffer_matrix(id, op, MatrixSize::new(rows, columns));
                }
            }
            BUFFERED_TRANSFORM_BITMAP if self.is_vdp_variable_set(TESTFLAG_AFFINE_TRANSFORM) => {
                self.buffer_transform_bitmap(id);
            }
            BUFFERED_TRANSFORM_DATA if self.is_vdp_variable_set(TESTFLAG_AFFINE_TRANSFORM) => {
                let options = self.read_byte_t();
                let format = self.read_byte_t();
                let transform = self.read_word_t();
                let source = self.read_word_t();

                if let (Some(options), Some(format), Some(transform), Some(source)) =
                    (options, format, transform, source)
                {
                    self.buffer_transform_data(id, options, format, transform, source);
                }
            }
            BUFFERED_AFFINE_TRANSFORM
            | BUFFERED_AFFINE_TRANSFORM_3D
            | BUFFERED_MATRIX
            | BUFFERED_TRANSFORM_BITMAP
            | BUFFERED_TRANSFORM_DATA => {}
            BUFFERED_READ_VARIABLE => self.buffer_read_variable(id),
            BUFFERED_COMPRESS => {
                if let Some(source) = self.read_word_t() {
                    self.buffer_compress(id, source);
                }
            }
            BUFFERED_DECOMPRESS => {
                if let Some(source) = self.read_word_t() {
                    self.buffer_decompress(id, source);
                }
            }
            BUFFERED_EXPAND_BITMAP => {
                if let Some(options) = self.read_byte_t()
                    && let Some(source) = self.read_word_t()
                {
                    self.buffer_expand_bitmap(id, options, source);
                }
            }
            BUFFERED_ADD_CALLBACK => {
                if let Some(kind) = self.read_word_t() {
                    self.buffers.add_callback(id, kind);
                }
            }
            BUFFERED_REMOVE_CALLBACK => {
                if let Some(kind) = self.read_word_t() {
                    self.buffers.remove_callback(id, kind);
                }
            }
            BUFFERED_DEBUG_INFO => self.buffer_debug_info(id),
            _ => audio_log!(
                self,
                "vdu_sys_buffered: unknown command {command}, buffer {id}\n\r"
            ),
        }
    }

    /// A buffer ID of 65535 means the buffer being run; `None` if none is.
    fn resolve(&self, id: u16) -> Option<u16> {
        if id != ALL_BUFFERS {
            Some(id)
        } else if self.buffer_id != ALL_BUFFERS {
            Some(self.buffer_id)
        } else {
            None
        }
    }

    /// Read an offset: 16 bits, or with `advanced`, 24 bits, the top bit
    /// of which says a 16-bit block index follows.
    fn read_offset(&mut self, advanced: bool) -> Option<Offset> {
        if !advanced {
            return Some(Offset::new(u32::from(self.read_word_t()?)));
        }

        let offset = self.read_24_t()?;
        if offset & 0x80_0000 == 0 {
            return Some(Offset::new(offset));
        }

        Some(Offset {
            offset: offset & 0x7F_FFFF,
            block: usize::from(self.read_word_t()?),
        })
    }

    /// Read buffer IDs up to 65535. `None` on timeout, or if there are
    /// none.
    fn read_buffer_ids(&mut self, what: &str) -> Option<Vec<u16>> {
        let mut ids = Vec::new();
        loop {
            match self.read_word_t()? {
                ALL_BUFFERS => break,
                id => ids.push(id),
            }
        }

        if ids.is_empty() {
            audio_log!(self, "vdu_sys_buffered: no {what} buffer IDs\n\r");
            return None;
        }

        Some(ids)
    }

    /// `0`: read `length` bytes into a new block of buffer `id`. Returns
    /// the number of bytes not read (on timeout, when nothing is stored).
    pub(crate) fn buffer_write(&mut self, id: u16, length: u32) -> u32 {
        let mut data = Vec::new();
        if data.try_reserve_exact(length as usize).is_err() {
            // agon-vdp then reads nothing; skip the data to stay in sync.
            audio_log!(self, "bufferWrite: out of memory for {length} bytes\n\r");
            for remaining in (1..=length).rev() {
                if self.read_byte_t().or_else(|| self.read_byte_t()).is_none() {
                    return remaining;
                }
            }
            return length;
        }

        // A timeout gets one retry, as agon-vdp's readIntoBuffer.
        data.resize(length as usize, 0);
        let remaining = self.read_bytes_t(&mut data);
        if remaining > 0 {
            audio_log!(
                self,
                "bufferWrite: timed out writing buffer {id} ({remaining} bytes remaining)\n\r"
            );
            return remaining as u32;
        }

        if id == ALL_BUFFERS {
            audio_log!(self, "bufferWrite: ignoring buffer 65535\n\r");
            return 0;
        }

        self.buffers.push(id, BlockData::new(data));
        0
    }

    /// Run buffer `id` from `offset` as VDU commands, then carry on from
    /// here (`1`, `&0B`).
    ///
    /// Calls do not nest on the stack, which is small on the ESP32: a call
    /// is the last thing a command does, so it pushes the caller's state
    /// onto [`Self::call_stack`](RustyVdp) and switches to the buffer, and
    /// [`Self::run_calls`] runs buffers, returning to the caller at each
    /// buffer's end.
    pub(crate) fn buffer_call(&mut self, call_id: u16, offset: Offset) {
        if self.push_call(call_id, offset) && !self.running_calls {
            self.run_calls();
        }
    }

    /// Start a call (see [`Self::buffer_call`]). `true` if one was pushed.
    fn push_call(&mut self, call_id: u16, offset: Offset) -> bool {
        let Some(id) = self.resolve(call_id) else {
            audio_log!(self, "bufferCall: no buffer ID\n\r");
            return false;
        };

        if self.call_stack.len() >= MAX_CALL_DEPTH {
            debug_log!(self, "bufferCall: calls nested too deeply\n\r");
            return false;
        }

        if let Some(stream) = &mut self.input {
            if !stream.available() {
                // Nothing to return to: a tail call is a jump.
                self.buffer_jump(id, offset);
                return false;
            }
            if id == self.buffer_id {
                // Calling ourselves: run from the offset, then come back.
                let back = stream.clone();
                stream.seek(offset);
                self.call_stack.push(CallFrame {
                    buffer_id: id,
                    input: Some(back),
                    outputs: None,
                });
                return true;
            }
        }

        let Some(blocks) = self.buffers.get(id) else {
            audio_log!(self, "bufferCall: buffer {id} not found\n\r");
            self.buffers.remove_callback(id, ALL_BUFFERS);
            return false;
        };

        let mut stream = BufferStream::new(blocks.to_vec());
        stream.seek(offset);

        // "Set output 0" in the called buffer means the caller's output.
        let output = self.output.clone();
        let original_output = std::mem::replace(&mut self.original_output, output.clone());
        self.call_stack.push(CallFrame {
            buffer_id: std::mem::replace(&mut self.buffer_id, id),
            input: self.input.replace(stream),
            outputs: Some((output, original_output)),
        });

        true
    }

    /// Run buffers until the call last pushed returns.
    fn run_calls(&mut self) {
        let Some(base) = self.call_stack.len().checked_sub(1) else {
            return;
        };

        let running = std::mem::replace(&mut self.running_calls, true);
        loop {
            self.hal.poll_reset();
            if let Some(c) = self.input.as_mut().and_then(BufferStream::read) {
                self.vdu_command(c);
                continue;
            }

            // The buffer has ended: return to its caller.
            let Some(frame) = self.call_stack.pop() else {
                break;
            };

            self.buffer_id = frame.buffer_id;
            self.input = frame.input;
            if let Some((output, original_output)) = frame.outputs {
                self.output = output;
                self.original_output = original_output;
            }

            if self.call_stack.len() <= base {
                break;
            }
        }

        self.running_calls = running;
    }

    /// Run buffer `id` from `offset` in place of the buffer being run
    /// (`7`, `9`). At the top level, a jump is a call. Buffer 65535, or the
    /// buffer being run, moves within it: [`jump_offset`] goes to its end.
    fn buffer_jump(&mut self, id: u16, offset: Offset) {
        if self.buffer_id == ALL_BUFFERS {
            self.buffer_call(id, offset);
            return;
        }

        if id == ALL_BUFFERS || id == self.buffer_id {
            if let Some(stream) = &mut self.input {
                stream.seek(offset);
            }
            return;
        }

        let Some(blocks) = self.buffers.get(id) else {
            audio_log!(self, "bufferJump: buffer {id} not found\n\r");
            self.buffers.remove_callback(id, ALL_BUFFERS);
            return;
        };

        let mut stream = BufferStream::new(blocks.to_vec());
        stream.seek(offset);
        self.buffer_id = id;
        self.input = Some(stream);
    }

    /// Call the buffers registered for event `kind`. Each runs to its end
    /// before the event carries on, so these do nest on the stack, up to
    /// [`MAX_CALLBACK_DEPTH`].
    pub(crate) fn call_callbacks(&mut self, kind: u16) {
        for id in self.buffers.callbacks(kind) {
            if self.callback_depth >= MAX_CALLBACK_DEPTH {
                debug_log!(self, "bufferCallCallbacks: callbacks nested too deeply\n\r");
                return;
            }

            if self.push_call(id, Offset::default()) {
                self.callback_depth += 1;
                self.run_calls();
                self.callback_depth -= 1;
            }
        }
    }

    /// Stop using buffer `id`'s data elsewhere: the bitmap, font, sample
    /// and mouse cursor made from it. Contexts using the font keep it.
    fn buffer_remove_users(&mut self, id: u16) {
        self.audio.lock().clear_sample(id);
        self.unmap_bitmap_from_chars(id);
        self.clear_bitmap(id);
        self.fonts.remove(&id);
        self.clear_mouse_cursor(id);
    }

    /// `2`: remove buffer `id`, and the sample made from it;
    /// [`ALL_BUFFERS`] removes all buffers and samples.
    pub(crate) fn buffer_clear(&mut self, id: u16) {
        if id == ALL_BUFFERS {
            self.buffers.clear();
            self.audio.lock().reset_samples();
            self.reset_mouse_cursors();
            self.reset_bitmaps();
            self.fonts.clear();
            return;
        }

        if !self.buffers.contains(id) {
            audio_log!(self, "bufferClear: buffer {id} not found\n\r");
            return;
        }

        self.buffer_remove_users(id);
        self.buffers.remove(id);
    }

    /// `3`: create buffer `id` as one block of `size` zeros, which output
    /// can be sent to. Not if it exists already.
    fn buffer_create(&mut self, id: u16, size: usize) {
        if id == ALL_BUFFERS || self.buffers.contains(id) {
            audio_log!(self, "bufferCreate: buffer {id} reserved or exists\n\r");
            return;
        }

        self.buffers.push(id, BlockData::writable(size));
    }

    /// `4`: send VDP packets to buffer `id`, which must have been made by
    /// "create"; 0 sends them where they went before (MOS), and 65535
    /// nowhere.
    fn set_output(&mut self, id: u16) {
        match id {
            ALL_BUFFERS => self.output = Output::Discard,
            0 => self.output = self.original_output.clone(),
            _ => match self.buffers.get(id).and_then(<[Block]>::first) {
                Some(block) if block.is_writable() => self.output = Output::Buffer(block.clone()),
                Some(_) => audio_log!(self, "setOutputStream: buffer {id} is not writable\n\r"),
                None => audio_log!(self, "setOutputStream: buffer {id} not found\n\r"),
            },
        }
    }

    /// `5, operation, offset; [count;] [operand]`: change bytes of a
    /// buffer. The operation's flags give 24-bit offsets, an operand from a
    /// buffer, several target bytes and several operands. With add with
    /// carry, the carry is stored after the last target byte.
    fn buffer_adjust(&mut self, adjust_id: u16) {
        let Some(command) = self.read_byte_t() else {
            return;
        };

        let advanced = command & ADJUST_ADVANCED_OFFSETS != 0;
        let buffer_value = command & ADJUST_BUFFER_VALUE != 0;
        let multi_target = command & ADJUST_MULTI_TARGET != 0;
        let multi_operand = command & ADJUST_MULTI_OPERAND != 0;
        let op = command & ADJUST_OP_MASK;
        let has_operand = op > ADJUST_NEG;

        let Some(mut offset) = self.read_offset(advanced) else {
            return;
        };

        let mut count = 1;
        if multi_target || multi_operand {
            let Some(c) = (if advanced {
                self.read_24_t()
            } else {
                self.read_word_t().map(u32::from)
            }) else {
                return;
            };
            count = c;
        }

        // Operands from a buffer.
        let mut operands: Option<(Vec<Block>, Offset)> = None;
        if buffer_value && has_operand {
            let operand_id = self.read_word_t();
            let Some(operand_offset) = self.read_offset(advanced) else {
                return;
            };

            let Some(operand_id) = operand_id.and_then(|id| self.resolve(id)) else {
                audio_log!(self, "bufferAdjust: no operand buffer ID\n\r");
                return;
            };

            let Some(blocks) = self.buffers.get(operand_id) else {
                audio_log!(self, "bufferAdjust: buffer {operand_id} not found\n\r");
                return;
            };

            operands = Some((blocks.to_vec(), operand_offset));
        }

        let Some(id) = self.resolve(adjust_id) else {
            audio_log!(self, "bufferAdjust: no target buffer ID\n\r");
            return;
        };

        let Some(target) = self.buffers.get(id).map(<[Block]>::to_vec) else {
            audio_log!(self, "bufferAdjust: buffer {id} not found\n\r");
            return;
        };

        let mut carry = false;
        let mut operand = 0;
        if has_operand && !multi_operand {
            let value = match &mut operands {
                Some((blocks, o)) => get_byte(blocks, o, false),
                None => self.read_byte_t(),
            };

            let Some(value) = value else {
                audio_log!(self, "bufferAdjust: invalid operand value\n\r");
                return;
            };
            operand = value;
        }

        // The next of several operands.
        let mut next_operand = |vdp: &mut Self| -> Option<u8> {
            match &mut operands {
                Some((blocks, o)) => get_byte(blocks, o, true),
                None => vdp.read_byte_t(),
            }
        };

        if !multi_target {
            if span(&target, &mut offset, 1) == 0 {
                audio_log!(self, "bufferAdjust: invalid target offset\n\r");
                return;
            }

            let block = &target[offset.block];
            let i = offset.offset as usize;
            let mut value = block.get(i).unwrap_or(0);
            if !has_operand || !multi_operand {
                value = adjust_byte(op, value, operand, &mut carry);
            } else {
                for _ in 0..count {
                    let Some(operand) = next_operand(self) else {
                        audio_log!(self, "bufferAdjust: operand overflow or timeout\n\r");
                        return;
                    };
                    value = adjust_byte(op, value, operand, &mut carry);
                }
            }

            block.set(i, value);
            offset.offset += 1;
        } else {
            for _ in 0..count {
                if span(&target, &mut offset, 1) == 0 {
                    audio_log!(self, "bufferAdjust: target buffer overflow\n\r");
                    return;
                }

                let operand = if has_operand && multi_operand {
                    let Some(v) = next_operand(self) else {
                        audio_log!(self, "bufferAdjust: operand overflow or timeout\n\r");
                        return;
                    };
                    v
                } else {
                    operand
                };

                let block = &target[offset.block];
                let i = offset.offset as usize;
                let value = block.get(i).unwrap_or(0);
                block.set(i, adjust_byte(op, value, operand, &mut carry));
                offset.offset += 1;
            }
        }

        if op == ADJUST_ADD_CARRY && !set_byte(&target, &mut offset, u8::from(carry), false) {
            audio_log!(self, "bufferAdjust: no room for the carry\n\r");
        }
    }

    /// Read a condition, `operation, bufferId; offset; [operand]`, and
    /// test it (for the conditional calls and jumps). The operation's flags
    /// give 24-bit offsets, an operand from a buffer, a VDP variable to
    /// test in place of the buffer (with no offset), and 16-bit values.
    fn buffer_conditional(&mut self) -> bool {
        let Some(command) = self.read_byte_t() else {
            return false;
        };

        let advanced = command & COND_ADVANCED_OFFSETS != 0;
        let buffer_value = command & COND_BUFFER_VALUE != 0;
        let variable = command & COND_VAR_VALUE != 0;
        let is_16bit = command & COND_16BIT != 0;
        let op = command & COND_OP_MASK;
        let has_operand = op > COND_NOT_EXISTS;
        let n = if is_16bit { 2 } else { 1 };

        let check_id = self
            .read_word_t()
            .and_then(|id| if variable { Some(id) } else { self.resolve(id) });
        let offset = if variable {
            Some(Offset::default())
        } else {
            self.read_offset(advanced)
        };

        let (mut operand_id, mut operand_offset) = (None, Some(Offset::default()));
        if buffer_value && has_operand {
            operand_id = self.read_word_t().and_then(|id| self.resolve(id));
            operand_offset = self.read_offset(advanced);
        }

        let (Some(check_id), Some(offset), Some(operand_offset)) =
            (check_id, offset, operand_offset)
        else {
            audio_log!(self, "bufferConditional: invalid command\n\r");
            return false;
        };

        let source = if variable {
            match self.vdp_variable(check_id) {
                Some(v) if is_16bit => i32::from(v),
                Some(v) => i32::from(v & 0xFF),
                None => -1,
            }
        } else {
            condition_value(self.buffers.get(check_id), offset, n)
        };

        let operand = if !has_operand {
            0
        } else if buffer_value {
            condition_value(
                operand_id.and_then(|id| self.buffers.get(id)),
                operand_offset,
                n,
            )
        } else if is_16bit {
            self.read_word_t().map_or(-1, i32::from)
        } else {
            self.read_byte_t().map_or(-1, i32::from)
        };

        if variable && op <= COND_NOT_EXISTS {
            // Whether the variable is set, not whether it is zero.
            return (source == -1) == (op == COND_NOT_EXISTS);
        }

        if source == -1 || operand == -1 {
            return false;
        }

        match op {
            COND_EXISTS => source != 0,
            COND_NOT_EXISTS => source == 0,
            COND_EQUAL => source == operand,
            COND_NOT_EQUAL => source != operand,
            COND_LESS => source < operand,
            COND_GREATER => source > operand,
            COND_LESS_EQUAL => source <= operand,
            COND_GREATER_EQUAL => source >= operand,
            COND_AND => source != 0 && operand != 0,
            COND_OR => source != 0 || operand != 0,
            _ => false,
        }
    }

    /// `&0D`: replace buffer `id` with copies of the blocks of `sources`.
    fn buffer_copy(&mut self, id: u16, sources: &[u16]) {
        if id == ALL_BUFFERS {
            return;
        }

        let mut blocks = Vec::new();
        for &source in sources {
            match self.buffers.get(source) {
                Some(b) => {
                    for block in b {
                        if block.is_empty() {
                            // agon-vdp cannot allocate an empty block.
                            audio_log!(self, "bufferCopy: failed to create buffer\n\r");
                            return;
                        }
                        blocks.push(BlockData::new(block.to_vec()));
                    }
                }
                None => audio_log!(self, "bufferCopy: buffer {source} not found\n\r"),
            }
        }

        self.buffer_remove_users(id);
        self.buffers.set(id, blocks);
    }

    /// `&0E`: join buffer `id`'s blocks into one.
    fn buffer_consolidate(&mut self, id: u16) {
        let Some(blocks) = self.buffers.get(id) else {
            audio_log!(self, "bufferConsolidate: buffer {id} not found\n\r");
            return;
        };

        if blocks.len() == 1 {
            return;
        }

        let Some(block) = consolidated(blocks) else {
            audio_log!(self, "bufferConsolidate: failed to create buffer\n\r");
            return;
        };

        self.buffer_remove_users(id);
        self.buffers.set(id, vec![block]);
    }

    fn clear_targets(&mut self, targets: &[u16]) {
        for &t in targets {
            self.buffer_clear(t);
        }
    }

    /// `&0F`-`&11`: split buffer `id` into blocks of `length` bytes, given
    /// to `targets` in turn (or, with `iterate`, to buffers from
    /// `targets[0]` up). Targets are cleared first.
    fn buffer_split_into(&mut self, id: u16, length: u16, targets: &mut [u16], iterate: bool) {
        let Some(blocks) = self.buffers.get(id) else {
            audio_log!(self, "bufferSplitInto: buffer {id} not found\n\r");
            return;
        };

        let Some(whole) = consolidated(blocks) else {
            return;
        };

        if !iterate {
            self.clear_targets(targets);
        }

        let chunks = buffers::split(&[whole], length);
        if chunks.is_empty() {
            audio_log!(self, "bufferSplitInto: failed to split buffer\n\r");
            return;
        }

        let (mut index, mut iterate) = (0, iterate);
        for chunk in chunks {
            let target = targets[index];
            if iterate {
                self.buffer_clear(target);
            }

            self.buffers.push(target, chunk);
            iterate = next_target(targets, &mut index, iterate);
        }
    }

    /// `&12`-`&14`: split buffer `id` into `chunk_count` buffers by taking
    /// `width` bytes for each in turn (columns), to `targets` as
    /// [`Self::buffer_split_into`].
    fn buffer_split_by_into(
        &mut self,
        id: u16,
        width: u16,
        chunk_count: u16,
        targets: &mut [u16],
        iterate: bool,
    ) {
        let Some(blocks) = self.buffers.get(id) else {
            audio_log!(self, "bufferSplitByInto: buffer {id} not found\n\r");
            return;
        };

        let Some(whole) = consolidated(blocks) else {
            return;
        };

        if !iterate {
            self.clear_targets(targets);
        }

        let raw = buffers::split(&[whole], width);
        if raw.is_empty() || chunk_count == 0 {
            audio_log!(self, "bufferSplitByInto: failed to split buffer\n\r");
            return;
        }

        let mut chunks = vec![Vec::new(); usize::from(chunk_count)];
        for (i, chunk) in raw.into_iter().enumerate() {
            chunks[i % usize::from(chunk_count)].push(chunk);
        }

        let (mut index, mut iterate) = (0, iterate);
        for stream in chunks {
            let target = targets[index];
            if iterate {
                self.buffer_clear(target);
            }

            let Some(chunk) = consolidated(&stream) else {
                audio_log!(self, "bufferSplitByInto: failed to create buffer\n\r");
                return;
            };

            self.buffers.push(target, chunk);
            iterate = next_target(targets, &mut index, iterate);
        }
    }

    /// `&15`, `&16`: give buffer `id`'s blocks to `targets` in turn, as
    /// [`Self::buffer_split_into`]. The source keeps them unless it is a
    /// target.
    fn buffer_spread_into(&mut self, id: u16, targets: &mut [u16], iterate: bool) {
        let Some(blocks) = self.buffers.get_mut(id) else {
            audio_log!(self, "bufferSpreadInto: buffer {id} not found\n\r");
            return;
        };

        let blocks = std::mem::take(blocks);
        if !iterate {
            self.clear_targets(targets);
        }

        let (mut index, mut iterate) = (0, iterate);
        for block in &blocks {
            let target = targets[index];
            if iterate {
                self.buffer_clear(target);
            }

            self.buffers.push(target, block.clone());
            iterate = next_target(targets, &mut index, iterate);
        }

        if let Some(source) = self.buffers.get_mut(id)
            && source.is_empty()
        {
            *source = blocks;
        }
    }

    /// `&18, options, [size;] [chunk;]`: reverse the order of the values
    /// (of 1, 2, 4 or `size` bytes) in each block of buffer `id`, or in
    /// each `chunk` of them; optionally the blocks' order too.
    fn buffer_reverse(&mut self, id: u16, options: u8) {
        let Some(blocks) = self.buffers.get(id).map(<[Block]>::to_vec) else {
            audio_log!(self, "bufferReverse: buffer {id} not found\n\r");
            return;
        };

        let value_size = if options & REVERSE_SIZE == REVERSE_SIZE {
            let Some(size) = self.read_word_t() else {
                return;
            };
            usize::from(size)
        } else if options & REVERSE_32BIT != 0 {
            4
        } else if options & REVERSE_16BIT != 0 {
            2
        } else {
            1
        };

        let mut chunk = 0;
        if options & REVERSE_CHUNKED != 0 {
            let Some(c) = self.read_word_t() else { return };
            chunk = usize::from(c);
        }

        let fits = |len: usize| {
            value_size != 0 && len % value_size == 0 && (chunk == 0 || len % chunk == 0)
        };
        if !blocks.iter().all(|b| fits(b.len())) {
            audio_log!(
                self,
                "bufferReverse: buffer {id} has a block not a multiple of value/chunk size\n\r"
            );
            return;
        }

        for block in &blocks {
            let mut data = block.to_vec();
            if chunk == 0 {
                reverse_values(&mut data, value_size);
            } else {
                for c in data.chunks_mut(chunk) {
                    reverse_values(c, value_size);
                }
            }

            block.write_at(0, &data);
        }

        if options & REVERSE_BLOCK != 0
            && let Some(blocks) = self.buffers.get_mut(id)
        {
            blocks.reverse();
        }
    }

    /// `&19`: replace buffer `id` with the blocks of `sources`, shared, not
    /// copied. `id` itself is skipped.
    fn buffer_copy_ref(&mut self, id: u16, sources: &[u16]) {
        if id == ALL_BUFFERS {
            return;
        }

        self.buffer_clear(id);
        let mut blocks = Vec::new();
        for &source in sources.iter().filter(|&&s| s != id) {
            match self.buffers.get(source) {
                Some(b) => blocks.extend_from_slice(b),
                None => audio_log!(self, "bufferCopyRef: buffer {source} not found\n\r"),
            }
        }

        self.buffers.set(id, blocks);
    }

    /// `&1A`: replace buffer `id` with one block holding the data of
    /// `sources` (skipping `id`), reusing its block if that is one of the
    /// right size.
    fn buffer_copy_and_consolidate(&mut self, id: u16, sources: &[u16]) {
        if id == ALL_BUFFERS {
            return;
        }

        let sources: Vec<u16> = sources.iter().copied().filter(|&s| s != id).collect();
        let length: usize = sources
            .iter()
            .filter_map(|&s| self.buffers.get(s))
            .flatten()
            .map(|b| b.len())
            .sum();
        let reuse = matches!(self.buffers.get(id), Some([b]) if b.len() == length);
        if !reuse {
            self.buffer_remove_users(id);
            if length == 0 {
                // agon-vdp cannot allocate an empty block.
                self.buffers.set(id, Vec::new());
                audio_log!(
                    self,
                    "bufferCopyAndConsolidate: failed to create buffer {id}\n\r"
                );
                return;
            }

            self.buffers.set(id, vec![BlockData::new(vec![0; length])]);
        }

        let target = self.buffers.get(id).map(|b| b[0].clone());
        let Some(target) = target else { return };

        let mut at = 0;
        for &source in &sources {
            match self.buffers.get(source) {
                Some(blocks) => {
                    for block in blocks {
                        target.write_at(at, &block.to_vec());
                        at += block.len();
                    }
                }
                None => audio_log!(
                    self,
                    "bufferCopyAndConsolidate: buffer {source} not found\n\r"
                ),
            }
        }
    }

    /// Read `count` number arguments, each a format byte (the first only,
    /// unless `multi_format`) and the value, or with `from_buffer` a buffer
    /// ID and offset to read the value from (agon-vdp's
    /// `readFloatArguments`). `None` on timeout or if a value cannot be
    /// read; as agon-vdp, an infinite value counts as one that cannot.
    fn read_float_arguments(
        &mut self,
        count: usize,
        from_buffer: bool,
        advanced: bool,
        multi_format: bool,
    ) -> Option<Vec<f32>> {
        let mut format = Format::default();
        let mut source: Option<(u16, Offset)> = None;
        let mut values = Vec::with_capacity(count);

        for i in 0..count {
            if i == 0 || multi_format {
                format = Format::new(self.read_byte_t()?);
                if from_buffer {
                    let id = self.read_word_t()?;
                    source = Some((id, self.read_offset(advanced)?));
                }
            }

            let raw = match &mut source {
                Some((id, offset)) => {
                    let bytes = read_bytes(self.buffers.get(*id)?, offset, format.bytes(), true)?;
                    le_value(&bytes)
                }
                None => {
                    let mut raw = 0;
                    for i in 0..format.bytes() {
                        raw |= u32::from(self.read_byte_t()?) << (8 * i);
                    }
                    raw
                }
            };

            let value = format.to_float(raw);
            if value == f32::INFINITY {
                return None;
            }

            values.push(value);
        }

        Some(values)
    }

    /// The matrix in buffer `id`, in a matrix of `size` that starts as
    /// `matrix`. If the buffer's matrix is another size, its top-left part
    /// is copied, unless `exact`.
    fn get_matrix(
        &self,
        id: u16,
        size: MatrixSize,
        mut matrix: Vec<f32>,
        exact: bool,
    ) -> Option<Vec<f32>> {
        let source = self.buffers.matrix_size(id);
        let blocks = self.buffers.get(id)?;

        if source.size() == 0 {
            return None;
        }

        if source == size {
            let bytes = read_bytes(
                blocks,
                &mut Offset::default(),
                size.size() as u32 * 4,
                false,
            )?;
            return Some(matrix::from_bytes(&bytes));
        }

        if exact {
            return None;
        }

        let rows = source.rows.min(size.rows);
        let columns = source.columns.min(size.columns);

        for i in 0..usize::from(rows) {
            let mut offset = Offset::new(i as u32 * u32::from(source.columns) * 4);
            for j in 0..usize::from(columns) {
                let bytes = read_bytes(blocks, &mut offset, 4, true)?;
                matrix[i * usize::from(size.columns) + j] = matrix::from_bytes(&bytes)[0];
            }
        }

        Some(matrix)
    }

    /// Replace buffer `id` with `matrix`, of `size`.
    fn store_matrix(&mut self, id: u16, matrix: &[f32], size: MatrixSize) {
        if size.size() == 0 {
            audio_log!(self, "buffer matrix: failed to create buffer {id}\n\r");
            return;
        }

        self.buffer_clear(id);
        self.buffers
            .push(id, BlockData::new(matrix::to_bytes(matrix)));
        self.buffers.set_matrix_size(id, size);
    }

    /// `&20`, `&21, operation, <args>`: make a 2D (3x3) or 3D (4x4) affine
    /// transform in buffer `id`. Most operations combine with the transform
    /// already there; identity, invert, multiply and transform replace it.
    fn buffer_affine_transform(&mut self, id: u16, command: u8, is_3d: bool) {
        let op = command & AFFINE_OP_MASK;
        let advanced = command & AFFINE_OP_ADVANCED_OFFSETS != 0;
        let from_buffer = command & AFFINE_OP_BUFFER_VALUE != 0;
        let multi_format = command & AFFINE_OP_MULTI_FORMAT != 0;

        let dimensions = if is_3d { 3 } else { 2 };
        let n = dimensions + 1;
        let size = MatrixSize::square(n as u8);

        let mut transform = matrix::identity(n);
        let mut replace = false;

        let args = |vdp: &mut Self, count: usize| {
            vdp.read_float_arguments(count, from_buffer, advanced, multi_format)
        };

        match op {
            AFFINE_IDENTITY => replace = true,
            AFFINE_INVERT => {
                let Some(m) = self.get_matrix(id, size, transform.clone(), true) else {
                    audio_log!(
                        self,
                        "bufferAffineTransform: no matrix in buffer {id} to invert\n\r"
                    );
                    return;
                };

                transform = matrix::inverse(&m, n);
                replace = true;
            }
            AFFINE_ROTATE | AFFINE_ROTATE_RAD => {
                let conversion = if op == AFFINE_ROTATE {
                    std::f32::consts::PI / 180.0
                } else {
                    1.0
                };

                if !is_3d {
                    let Some(a) = args(self, 1) else { return };
                    let (sin, cos) = (a[0] * conversion).sin_cos();

                    transform[0] = cos;
                    transform[1] = sin;
                    transform[3] = -sin;
                    transform[4] = cos;
                } else {
                    let Some(a) = args(self, 3) else { return };
                    let (sin_x, cos_x) = (a[0] * conversion).sin_cos();
                    let (sin_y, cos_y) = (a[1] * conversion).sin_cos();
                    let (sin_z, cos_z) = (a[2] * conversion).sin_cos();

                    transform[0] = cos_y * cos_z;
                    transform[1] = cos_y * sin_z;
                    transform[2] = -sin_y;
                    transform[4] = sin_x * sin_y * cos_z - cos_x * sin_z;
                    transform[5] = sin_x * sin_y * sin_z + cos_x * cos_z;
                    transform[6] = sin_x * cos_y;
                    transform[8] = cos_x * sin_y * cos_z + sin_x * sin_z;
                    transform[9] = cos_x * sin_y * sin_z - sin_x * cos_z;
                    transform[10] = cos_x * cos_y;
                }
            }
            AFFINE_MULTIPLY => {
                let scalar = args(self, 1);
                let existing = self.get_matrix(id, size, transform.clone(), true);
                let (Some(scalar), Some(existing)) = (scalar, existing) else {
                    audio_log!(
                        self,
                        "bufferAffineTransform: no scalar, or matrix in buffer {id}\n\r"
                    );
                    return;
                };

                transform = existing;
                // All but the last row.
                for v in &mut transform[..n * n - n] {
                    *v *= scalar[0];
                }

                replace = true;
            }
            AFFINE_SCALE => {
                let Some(a) = args(self, dimensions) else {
                    return;
                };

                for (i, s) in a.into_iter().enumerate() {
                    transform[i * n + i] = s;
                }
            }
            AFFINE_TRANSLATE => {
                let Some(a) = args(self, dimensions) else {
                    return;
                };

                for (i, t) in a.into_iter().enumerate() {
                    transform[i * n + dimensions] = t;
                }
            }
            AFFINE_TRANSLATE_OS_COORDS => {
                let Some(a) = args(self, dimensions) else {
                    return;
                };

                let (x, y) = self.graphics.scale(a[0] as i32 as i16, a[1] as i32 as i16);
                transform[dimensions] = f32::from(x);
                transform[n + dimensions] = f32::from(y);

                if is_3d {
                    // Z is not scaled.
                    transform[n * dimensions - 1] = a[2];
                }
            }
            AFFINE_SHEAR => {
                let Some(a) = args(self, dimensions) else {
                    return;
                };

                for (i, s) in a.into_iter().enumerate() {
                    transform[i * n + (dimensions - 1 - i)] = s;
                }
            }
            AFFINE_SKEW | AFFINE_SKEW_RAD => {
                let conversion = if op == AFFINE_SKEW {
                    std::f32::consts::PI / 180.0
                } else {
                    1.0
                };

                let Some(a) = args(self, dimensions) else {
                    return;
                };

                for (i, s) in a.into_iter().enumerate() {
                    transform[i * n + (dimensions - 1 - i)] = (conversion * s).tan();
                }
            }
            AFFINE_TRANSFORM => {
                // All but the last row, which stays as the identity's.
                let Some(a) = args(self, n * n - n) else {
                    return;
                };

                transform[..a.len()].copy_from_slice(&a);
            }
            AFFINE_TRANSLATE_BITMAP => {
                // By multiples of a bitmap's width and height.
                let Some(bitmap) = self.read_word_t() else {
                    return;
                };
                let Some(a) = args(self, 2) else {
                    return;
                };
                let Some(b) = self.bitmap(bitmap) else {
                    audio_log!(self, "bufferAffineTransform: bitmap {bitmap} not found\n\r");
                    return;
                };

                transform[dimensions] = a[0] * f32::from(b.width);
                transform[dimensions + n] = a[1] * f32::from(b.height);
            }
            _ => {
                audio_log!(self, "bufferAffineTransform: unknown operation {op}\n\r");
                return;
            }
        }

        if !replace && let Some(existing) = self.get_matrix(id, size, vec![0.0; n * n], true) {
            transform = matrix::multiply(&transform, &existing, n, n, n);
        }

        self.store_matrix(id, &transform, size);
    }

    /// `&22, operation, rows, columns, <args>`: make a matrix of any size
    /// (up to 15x15) in buffer `id`, from values or other matrices. Source
    /// matrices of another size are cut down or padded with zeros.
    fn buffer_matrix(&mut self, id: u16, command: u8, size: MatrixSize) {
        let op = command & MATRIX_OP_MASK;
        let advanced = command & MATRIX_OP_ADVANCED_OFFSETS != 0;
        let from_buffer = command & MATRIX_OP_BUFFER_VALUE != 0;
        let (rows, columns) = (usize::from(size.rows), usize::from(size.columns));

        let zeros = vec![0.0; size.size()];
        let mut matrix = zeros.clone();

        let args = |vdp: &mut Self, count: usize| {
            vdp.read_float_arguments(count, from_buffer, advanced, false)
        };

        match op {
            MATRIX_SET => {
                let Some(a) = args(self, size.size()) else {
                    return;
                };

                matrix = a;
            }
            MATRIX_SET_VALUE => {
                let Some(source) = self.read_word_t() else {
                    return;
                };

                let row = self.read_byte_t();
                let column = self.read_byte_t();
                let (Some(row), Some(column)) = (row, column) else {
                    return;
                };

                let (row, column) = (usize::from(row), usize::from(column));
                if row >= rows || column >= columns {
                    return;
                }

                let Some(m) = self.get_matrix(source, size, zeros, true) else {
                    audio_log!(
                        self,
                        "bufferMatrixManipulate: no matrix in buffer {source}\n\r"
                    );
                    return;
                };
                matrix = m;

                let Some(a) = args(self, 1) else { return };
                matrix[row * columns + column] = a[0];
            }
            MATRIX_FILL => {
                let Some(a) = args(self, 1) else { return };
                matrix.fill(a[0]);
            }
            MATRIX_DIAGONAL => {
                let Some(a) = args(self, rows.min(columns)) else {
                    return;
                };

                for (i, v) in a.into_iter().enumerate() {
                    matrix[i * columns + i] = v;
                }
            }
            MATRIX_ADD | MATRIX_SUBTRACT => {
                let Some(id1) = self.read_word_t() else {
                    return;
                };
                let Some(id2) = self.read_word_t() else {
                    return;
                };

                let a = self.get_matrix(id1, size, zeros.clone(), false);
                let b = self.get_matrix(id2, size, zeros, false);
                let (Some(a), Some(b)) = (a, b) else {
                    audio_log!(
                        self,
                        "bufferMatrixManipulate: no matrix in buffer {id1} or {id2}\n\r"
                    );
                    return;
                };

                let sign = if op == MATRIX_ADD { 1.0 } else { -1.0 };
                matrix = a.iter().zip(&b).map(|(a, b)| a + sign * b).collect();
            }
            MATRIX_MULTIPLY => {
                let Some(id1) = self.read_word_t() else {
                    return;
                };
                let Some(id2) = self.read_word_t() else {
                    return;
                };

                let (s1, s2) = (self.buffers.matrix_size(id1), self.buffers.matrix_size(id2));
                if s1.is_empty() || s2.is_empty() {
                    audio_log!(
                        self,
                        "bufferMatrixManipulate: no matrix in buffer {id1} or {id2}\n\r"
                    );
                    return;
                }

                // Multiply square matrices big enough for all three.
                let d = [
                    size.rows,
                    size.columns,
                    s1.rows,
                    s1.columns,
                    s2.rows,
                    s2.columns,
                ]
                .into_iter()
                .max()
                .unwrap_or(0);
                let square = MatrixSize::square(d);
                let d = usize::from(d);

                let a = self.get_matrix(id1, square, vec![0.0; d * d], false);
                let b = self.get_matrix(id2, square, vec![0.0; d * d], false);
                let (Some(a), Some(b)) = (a, b) else {
                    audio_log!(
                        self,
                        "bufferMatrixManipulate: no matrix in buffer {id1} or {id2}\n\r"
                    );
                    return;
                };

                let product = matrix::multiply(&a, &b, d, d, d);
                for r in 0..rows {
                    for c in 0..columns {
                        matrix[r * columns + c] = product[r * d + c];
                    }
                }
            }
            MATRIX_SCALAR_MULTIPLY => {
                let Some(source) = self.read_word_t() else {
                    return;
                };
                let Some(a) = args(self, 1) else { return };
                let Some(m) = self.get_matrix(source, size, zeros, false) else {
                    audio_log!(
                        self,
                        "bufferMatrixManipulate: no matrix in buffer {source}\n\r"
                    );
                    return;
                };

                matrix = m.into_iter().map(|v| v * a[0]).collect();
            }
            MATRIX_SUBMATRIX => {
                let Some(source) = self.read_word_t() else {
                    return;
                };
                let Some(row) = self.read_byte_t() else {
                    return;
                };
                let Some(column) = self.read_byte_t() else {
                    return;
                };
                let Some((s, m)) = self.whole_matrix(source) else {
                    return;
                };

                let (row, column) = (usize::from(row), usize::from(column));
                let (s_rows, s_columns) = (usize::from(s.rows), usize::from(s.columns));

                for i in 0..rows {
                    for j in 0..columns {
                        if i + row < s_rows && j + column < s_columns {
                            matrix[i * columns + j] = m[(i + row) * s_columns + j + column];
                        }
                    }
                }
            }
            MATRIX_INSERT_ROW | MATRIX_INSERT_COLUMN | MATRIX_DELETE_ROW | MATRIX_DELETE_COLUMN => {
                let row_op = matches!(op, MATRIX_INSERT_ROW | MATRIX_DELETE_ROW);
                let insert = matches!(op, MATRIX_INSERT_ROW | MATRIX_INSERT_COLUMN);
                let Some(source) = self.read_word_t() else {
                    return;
                };
                let Some(index) = self.read_byte_t() else {
                    return;
                };
                let Some((s, m)) = self.whole_matrix(source) else {
                    return;
                };

                let index = usize::from(index);
                let step: isize = if insert { -1 } else { 1 };

                for i in 0..rows {
                    for j in 0..columns {
                        if insert && (if row_op { i == index } else { j == index }) {
                            continue;
                        }

                        let mut source_row = i as isize;
                        let mut source_column = j as isize;

                        if row_op && i >= index {
                            source_row += step;
                        }
                        if !row_op && j >= index {
                            source_column += step;
                        }

                        if source_row < 0
                            || source_row >= isize::from(s.rows)
                            || source_column < 0
                            || source_column >= isize::from(s.columns)
                        {
                            continue;
                        }

                        matrix[i * columns + j] = m
                            [source_row as usize * usize::from(s.columns) + source_column as usize];
                    }
                }
            }
            // Other operations make a matrix of zeros, as agon-vdp.
            _ => {}
        }

        self.store_matrix(id, &matrix, size);
    }

    /// Buffer `id`'s matrix, at its own size.
    fn whole_matrix(&mut self, id: u16) -> Option<(MatrixSize, Vec<f32>)> {
        let size = self.buffers.matrix_size(id);
        let m = if size.is_empty() {
            None
        } else {
            self.get_matrix(id, size, vec![0.0; size.size()], false)
        };

        if m.is_none() {
            audio_log!(self, "bufferMatrixManipulate: no matrix in buffer {id}\n\r");
        }

        Some((size, m?))
    }

    /// `&28, options, transformBufferId; bitmapId; [width; height;]`: make
    /// bitmap `id` by transforming another.
    fn buffer_transform_bitmap(&mut self, id: u16) {
        let options = self.read_byte_t();
        let transform = self.read_word_t();
        let bitmap = self.read_word_t();
        let (Some(options), Some(transform), Some(bitmap)) = (options, transform, bitmap) else {
            return;
        };

        let size = if options & TRANSFORM_BITMAP_EXPLICIT_SIZE != 0 {
            let (Some(w), Some(h)) = (self.read_word_t(), self.read_word_t()) else {
                return;
            };
            Some((w, h))
        } else {
            None
        };

        self.transform_bitmap(id, options, transform, bitmap, size);
    }

    /// Read an optional argument of `transform data`: 8 or 16 bits, from
    /// the stream or, with `from_buffer`, a buffer ID and offset to read it
    /// from.
    fn transform_data_arg(
        &mut self,
        from_buffer: bool,
        advanced: bool,
        is_16bit: bool,
    ) -> Option<u32> {
        let n = if is_16bit { 2 } else { 1 };
        if from_buffer {
            let id = self.read_word_t()?;
            let mut offset = self.read_offset(advanced)?;
            let bytes = read_bytes(self.buffers.get(id)?, &mut offset, n, false)?;
            Some(le_value(&bytes))
        } else if is_16bit {
            self.read_word_t().map(u32::from)
        } else {
            self.read_byte_t().map(u32::from)
        }
    }

    /// `&29, options, format, transformBufferId; sourceBufferId; [args]`:
    /// replace buffer `id` with a copy of the source buffer with sets of
    /// numbers (in `format`) multiplied by a matrix. The options give the
    /// size of each set (default: one less than the matrix's rows; a
    /// missing value counts as 1), an offset to start at, a stride between
    /// sets, a limit on how many sets, and whether to start again in each
    /// block.
    fn buffer_transform_data(
        &mut self,
        id: u16,
        options: u8,
        format: u8,
        transform_id: u16,
        source_id: u16,
    ) {
        let has_size = options & TRANSFORM_DATA_HAS_SIZE != 0;
        let advanced = options & TRANSFORM_DATA_ADVANCED != 0;
        let from_buffer = options & TRANSFORM_DATA_BUFFER_ARGS != 0;
        let per_block = options & TRANSFORM_DATA_PER_BLOCK != 0;

        let mut data_size = 0;
        if has_size {
            let Some(v) = self.transform_data_arg(from_buffer, advanced, false) else {
                return;
            };
            data_size = v as usize;
        }

        let mut start = Offset::default();
        if options & TRANSFORM_DATA_HAS_OFFSET != 0 {
            if from_buffer {
                let Some(arg_id) = self.read_word_t() else {
                    return;
                };
                let Some(mut at) = self.read_offset(advanced) else {
                    return;
                };
                let Some(blocks) = self.buffers.get(arg_id).map(<[Block]>::to_vec) else {
                    return;
                };

                if advanced {
                    let Some(b) = read_bytes(&blocks, &mut at, 3, true) else {
                        return;
                    };

                    start.offset = le_value(&b);
                    if start.offset & 0x80_0000 != 0 {
                        let Some(b) = read_bytes(&blocks, &mut at, 2, false) else {
                            return;
                        };
                        start.block = le_value(&b) as usize;
                        start.offset &= 0x7F_FFFF;
                    }
                } else {
                    let Some(b) = read_bytes(&blocks, &mut at, 2, false) else {
                        return;
                    };
                    start.offset = le_value(&b);
                }
            } else {
                let Some(o) = self.read_offset(advanced) else {
                    return;
                };
                start = o;
            }
        }

        let mut stride = 0;
        if options & TRANSFORM_DATA_HAS_STRIDE != 0 {
            let Some(v) = self.transform_data_arg(from_buffer, advanced, true) else {
                return;
            };
            stride = v;
        }

        let mut limit = 0;
        if options & TRANSFORM_DATA_HAS_LIMIT != 0 {
            let Some(v) = self.transform_data_arg(from_buffer, advanced, true) else {
                return;
            };
            limit = v;
        }

        if limit == 0 {
            limit = u32::MAX;
        }

        let Some(source) = self.buffers.get(source_id).map(<[Block]>::to_vec) else {
            audio_log!(
                self,
                "bufferTransformData: buffer {source_id} not found\n\r"
            );
            return;
        };

        let size = self.buffers.matrix_size(transform_id);
        if size.is_empty() {
            audio_log!(
                self,
                "bufferTransformData: matrix {transform_id} not found\n\r"
            );
            return;
        }

        let (rows, columns) = (usize::from(size.rows), usize::from(size.columns));
        if data_size == 0 {
            data_size = rows - usize::from(!has_size);
        }

        if data_size > rows {
            audio_log!(
                self,
                "bufferTransformData: data size {data_size} exceeds matrix rows {rows}\n\r"
            );
            return;
        }

        let transform = match self.buffers.get(transform_id) {
            Some([first, ..]) if first.len() == size.size() * 4 => {
                matrix::from_bytes(&first.to_vec())
            }
            _ => {
                audio_log!(
                    self,
                    "bufferTransformData: matrix {transform_id} not found\n\r"
                );
                return;
            }
        };

        let format = Format::new(format);
        let bytes = format.bytes();
        if stride == 0 {
            stride = bytes * data_size as u32;
        }

        // Values missing from a set count as 1.
        let mut values = vec![1.0f32; rows.max(columns)];
        let mut streams: Vec<Block> = Vec::new();
        let mut at = start;
        let mut left = limit;

        for block in &source {
            if block.is_empty() {
                // agon-vdp cannot allocate an empty block.
                audio_log!(self, "bufferTransformData: failed to create buffer\n\r");
                return;
            }

            let copy = BlockData::new(block.to_vec());
            streams.push(copy.clone());

            if per_block && left != limit {
                left = limit;
                at.offset = start.offset;
            }

            while left > 0 && span(&streams, &mut at, bytes * data_size as u32) != 0 {
                left -= 1;

                let mut from = at;
                for value in values.iter_mut().take(data_size) {
                    let raw =
                        read_bytes(&streams, &mut from, bytes, true).map_or(0, |b| le_value(&b));
                    *value = format.to_float(raw);
                }

                let out = matrix::multiply(&transform, &values[..columns], rows, columns, 1);
                for (i, &v) in out.iter().take(data_size).enumerate() {
                    let raw = format.from_float(v).to_le_bytes();
                    copy.write_at(
                        at.offset as usize + i * bytes as usize,
                        &raw[..bytes as usize],
                    );
                }

                at.offset += stride;
            }
        }

        self.buffer_remove_users(id);
        self.buffers.set(id, streams);
    }

    /// `&30, options, offset; variableId; [default]`: write a VDP
    /// variable's value (8 or 16 bits, little- or big-endian) into buffer
    /// `id`, or a default if it is not set and one is given.
    fn buffer_read_variable(&mut self, id: u16) {
        let Some(options) = self.read_byte_t() else {
            return;
        };

        let big_endian = options & READ_VAR_BIG_ENDIAN != 0;
        let advanced = options & READ_VAR_ADVANCED_OFFSETS != 0;
        let use_default = options & READ_VAR_USE_DEFAULT != 0;
        let is_16bit = options & READ_VAR_16BIT != 0;

        let Some(mut offset) = self.read_offset(advanced) else {
            return;
        };
        let Some(variable) = self.read_word_t() else {
            return;
        };

        let mut default = None;
        if use_default {
            let value = if is_16bit {
                self.read_word_t()
            } else {
                self.read_byte_t().map(u16::from)
            };

            let Some(value) = value else { return };
            default = Some(value);
        }

        let n = if is_16bit { 2 } else { 1 };
        let Some(blocks) = self.buffers.get(id).map(<[Block]>::to_vec) else {
            audio_log!(self, "bufferReadVariable: buffer {id} not found\n\r");
            return;
        };

        if span(&blocks, &mut offset, n) == 0 {
            audio_log!(self, "bufferReadVariable: offset out of range\n\r");
            return;
        }

        let value = match self.vdp_variable(variable) {
            Some(v) if big_endian => v.swap_bytes(),
            Some(v) => v,
            None => match default {
                Some(d) => d,
                None => {
                    audio_log!(self, "bufferReadVariable: variable {variable} not set\n\r");
                    return;
                }
            },
        };

        let block = &blocks[offset.block];
        let [lo, hi] = value.to_le_bytes();
        block.set(offset.offset as usize, lo);

        if is_16bit {
            block.set(offset.offset as usize + 1, hi);
        }
    }

    /// `&40, sourceBufferId;`: replace buffer `id` with the compressed data
    /// of the source.
    fn buffer_compress(&mut self, id: u16, source: u16) {
        let Some(blocks) = self.buffers.get(source) else {
            audio_log!(self, "bufferCompress: buffer {source} not found\n\r");
            return;
        };

        let data: Vec<Vec<u8>> = blocks.iter().map(|b| b.to_vec()).collect();
        let compressed = compression::compress(data.iter().map(Vec::as_slice));

        self.buffer_clear(id);
        self.buffers.push(id, BlockData::new(compressed));
    }

    /// `&41, sourceBufferId;`: replace buffer `id` with the decompressed
    /// data of the source, which must start with a compression header.
    fn buffer_decompress(&mut self, id: u16, source: u16) {
        let Some(blocks) = self.buffers.get(source).map(<[Block]>::to_vec) else {
            audio_log!(self, "bufferDecompress: buffer {source} not found\n\r");
            return;
        };

        let Some(first) = blocks.first() else { return };
        let header: Vec<u8> = (0..compression::HEADER_SIZE)
            .filter_map(|i| first.get(i))
            .collect();

        let Some(size) = compression::original_size(&header) else {
            audio_log!(self, "bufferDecompress: header is invalid\n\r");
            return;
        };

        if size == 0 {
            // agon-vdp cannot allocate an empty block.
            audio_log!(self, "bufferDecompress: failed to create buffer {id}\n\r");
            return;
        }

        let mut d = Decompressor::new(size);
        let mut skip = compression::HEADER_SIZE;
        for block in &blocks {
            for &b in &block.to_vec()[skip..] {
                d.decompress(b);
            }

            skip = 0;
        }

        if d.len() != size as usize {
            audio_log!(
                self,
                "bufferDecompress: decompressed {} bytes, not {size}\n\r",
                d.len()
            );
        }

        self.buffer_clear(id);
        self.buffers.push(id, BlockData::new(d.finish()));
    }

    /// `&48, options, sourceBufferId; [width;] [mapBufferId; | map...]`:
    /// replace buffer `id` with the source's pixels of 1-8 bits expanded to
    /// a byte each, through a map of values (from a buffer or the stream).
    /// With a width, each row of pixels starts on a new byte.
    fn buffer_expand_bitmap(&mut self, id: u16, options: u8, source: u16) {
        let Some(blocks) = self.buffers.get(source).map(<[Block]>::to_vec) else {
            audio_log!(
                self,
                "bufferExpandBitmap: source buffer {source} not found\n\r"
            );
            return;
        };

        let pixel_size = match options & EXPAND_BITMAP_SIZE {
            0 => 8,
            n => usize::from(n),
        };

        let aligned = options & EXPAND_BITMAP_ALIGNED != 0;
        let mut width = 0usize;
        if aligned {
            // A width of 0 (agon-vdp divides by it) or 32768 up (it reads it
            // as negative) cannot be used.
            match self.read_word_t() {
                Some(w @ 1..0x8000) => width = usize::from(w),
                _ => {
                    audio_log!(self, "bufferExpandBitmap: invalid width\n\r");
                    return;
                }
            }
        }

        let values = 1usize << pixel_size;
        let map = if options & EXPAND_BITMAP_USEBUFFER != 0 {
            let Some(map_id) = self.read_word_t() else {
                return;
            };

            match self.buffers.get(map_id) {
                Some([block]) if block.len() >= values => block.to_vec(),
                _ => {
                    audio_log!(self, "bufferExpandBitmap: map buffer {map_id} unusable\n\r");
                    return;
                }
            }
        } else {
            let mut map = Vec::with_capacity(values);
            for _ in 0..values {
                let Some(b) = self.read_byte_t().or_else(|| self.read_byte_t()) else {
                    audio_log!(self, "bufferExpandBitmap: failed to read map values\n\r");
                    return;
                };
                map.push(b);
            }

            map
        };

        let source_size: usize = blocks.iter().map(|b| b.len()).sum();
        let output_size = if aligned {
            let byte_width = (pixel_size * width).div_ceil(8);
            source_size / byte_width * width
        } else {
            source_size * 8 / pixel_size
        };

        if output_size == 0 {
            // agon-vdp cannot allocate an empty block.
            audio_log!(self, "bufferExpandBitmap: failed to create buffer {id}\n\r");
            return;
        }

        let mut out = Vec::with_capacity(output_size);
        let (mut bit, mut pixel, mut count) = (0, 0usize, 0);

        'blocks: for block in &blocks {
            for value in block.to_vec() {
                for i in 0..8 {
                    pixel = pixel << 1 | usize::from(value >> (7 - i) & 1);
                    bit += 1;
                    if bit < pixel_size {
                        continue;
                    }

                    if out.len() == output_size {
                        // A partial row at the end: agon-vdp overruns.
                        break 'blocks;
                    }

                    out.push(map[pixel]);
                    (bit, pixel) = (0, 0);

                    if aligned {
                        count += 1;
                        if count == width {
                            // The next row starts on the next byte.
                            count = 0;
                            break;
                        }
                    }
                }
            }
        }

        out.resize(output_size, 0);
        self.buffer_clear(id);
        self.buffers.push(id, BlockData::new(out));
    }

    /// `&80`: log buffer `id`'s matrix, or its first block's bytes. As
    /// agon-vdp, this creates the buffer (empty) if it does not exist.
    fn buffer_debug_info(&mut self, id: u16) {
        let count = self.buffers.entry(id).len();
        debug_log!(
            self,
            "vdu_sys_buffered: buffer {id}, {count} streams stored\n\r"
        );

        if count == 0 {
            return;
        }

        let size = self.buffers.matrix_size(id);
        if size.size() != 0
            && let Some(m) = self.get_matrix(id, size, vec![0.0; size.size()], false)
        {
            debug_log!(
                self,
                "buffer contains a {} x {} matrix with contents:\n\r",
                size.rows,
                size.columns
            );

            for row in m.chunks(usize::from(size.columns)) {
                let line: String = row.iter().map(|v| format!(" {v:.6}")).collect();
                debug_log!(self, "{line}\n\r");
            }

            return;
        }

        let bytes = self
            .buffers
            .get(id)
            .map(|b| b[0].to_vec())
            .unwrap_or_default();

        let line: String = bytes.iter().map(|b| format!("{b:02X} ")).collect();
        debug_log!(self, "{line}\n\r");
    }

    /// `VDU 23, 0, &9B, bufferId;`: print a buffer's bytes as characters
    /// (not VDU commands).
    pub(crate) fn print_buffer(&mut self, id: u16) {
        let Some(blocks) = self.buffers.get(id).map(<[Block]>::to_vec) else {
            audio_log!(self, "vdp_bufferPrint: buffer {id} not found\n\r");
            return;
        };

        for block in &blocks {
            for c in block.to_vec() {
                self.with_active_cursor(|v| v.plot_char(c));
            }
        }
    }
}

/// The offset an offset-less jump goes to: buffer 65535 means the end of
/// the buffer being run.
fn jump_offset(id: u16) -> Offset {
    Offset {
        offset: 0,
        block: if id == ALL_BUFFERS { usize::MAX } else { 0 },
    }
}

/// The blocks joined into one, as agon-vdp's `consolidateBuffers`, which
/// cannot make an empty block.
fn consolidated(blocks: &[Block]) -> Option<Block> {
    let block = buffers::consolidate(blocks);
    (blocks.len() == 1 || !block.is_empty()).then_some(block)
}

/// Up to 4 little-endian bytes as a number.
fn le_value(bytes: &[u8]) -> u32 {
    bytes.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b))
}
