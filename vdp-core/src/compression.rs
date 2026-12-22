//! TurboVega-style compression, as agon-vdp's `compression.h`, for the
//! buffered compress and decompress commands (`&40`, `&41`).
//!
//! The window is 256 bytes and each code is 10 bits:
//!
//! - `00xxxxxxxx`: the byte `xxxxxxxx`;
//! - `01iiiiiiii`: the 4 bytes at window index `iiiiiiii`;
//! - `10iiiiiiii`: 8 bytes;
//! - `11iiiiiiii`: 16 bytes.
//!
//! Only bytes written as themselves enter the window. Compressed data starts
//! with an 8-byte header: `"Cmp"`, the type `'T'`, and the original size
//! (32 bits, little-endian).

const WINDOW_SIZE: usize = 256;
const STRING_SIZE: usize = 16;
/// `COMPRESSION_TYPE_TURBO`.
const TYPE_TURBO: u8 = b'T';
/// Size of the header.
pub const HEADER_SIZE: usize = 8;

/// Compressor state (`CompressionData`).
struct Compressor {
    window: [u8; WINDOW_SIZE],
    window_size: usize,
    window_write: usize,
    string: [u8; STRING_SIZE],
    string_size: usize,
    string_read: usize,
    string_write: usize,
    out_byte: u8,
    out_bits: u8,
    output: Vec<u8>,
}

impl Compressor {
    fn write_bit(&mut self, bit: bool) {
        self.out_byte = self.out_byte << 1 | u8::from(bit);
        self.out_bits += 1;
        if self.out_bits >= 8 {
            self.output.push(self.out_byte);
            self.out_byte = 0;
            self.out_bits = 0;
        }
    }

    fn write_byte(&mut self, byte: u8) {
        for bit in (0..8).rev() {
            self.write_bit(byte >> bit & 1 != 0);
        }
    }

    /// Whether the `len` bytes at the front of the string are in the window
    /// at `start`.
    fn matches(&self, start: usize, len: usize) -> bool {
        (0..len).all(|i| {
            self.window[(start + i) % WINDOW_SIZE]
                == self.string[(self.string_read + i) % STRING_SIZE]
        })
    }

    /// Find the front `len` bytes of the string in the window: write their
    /// code and drop them from the string.
    fn find(&mut self, len: usize, code: (bool, bool)) -> bool {
        if self.window_size < len {
            return false;
        }

        let Some(start) = (0..=self.window_size - len).find(|&s| self.matches(s, len)) else {
            return false;
        };

        self.write_bit(code.0);
        self.write_bit(code.1);
        self.write_byte(start as u8);

        self.string_size -= len;
        self.string_read = (self.string_read + len) % STRING_SIZE;

        true
    }

    fn compress(&mut self, byte: u8) {
        self.string[self.string_write] = byte;
        self.string_write = (self.string_write + 1) % STRING_SIZE;

        if self.string_size < STRING_SIZE {
            self.string_size += 1;
        } else {
            self.string_read = (self.string_read + 1) % STRING_SIZE;
        }

        if self.string_size < STRING_SIZE {
            return;
        }

        if self.find(16, (true, true)) || self.find(8, (true, false)) || self.find(4, (false, true))
        {
            return;
        }

        // Write the oldest byte as itself, and add it to the window.
        let old = self.string[self.string_read];
        self.string_read = (self.string_read + 1) % STRING_SIZE;
        self.write_bit(false);
        self.write_bit(false);
        self.write_byte(old);
        self.string_size -= 1;

        self.window[self.window_write] = old;
        self.window_write = (self.window_write + 1) % WINDOW_SIZE;
        if self.window_size < WINDOW_SIZE {
            self.window_size += 1;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        while self.string_size > 0 {
            self.write_bit(false);
            self.write_bit(false);
            self.write_byte(self.string[self.string_read]);
            self.string_size -= 1;
            self.string_read = (self.string_read + 1) % STRING_SIZE;
        }

        if self.out_bits > 0 {
            self.output.push(self.out_byte << (8 - self.out_bits));
        }

        self.output
    }
}

/// Compress the data of some blocks, with the header.
pub fn compress<'a>(blocks: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut c = Compressor {
        window: [0; WINDOW_SIZE],
        window_size: 0,
        window_write: 0,
        string: [0; STRING_SIZE],
        string_size: 0,
        string_read: 0,
        string_write: 0,
        out_byte: 0,
        out_bits: 0,
        output: Vec::new(),
    };

    // The header goes through the bit writer, which is byte-aligned here.
    for &b in b"Cmp" {
        c.write_byte(b);
    }
    c.write_byte(TYPE_TURBO);
    for _ in 0..4 {
        c.write_byte(0);
    }

    let mut size = 0u32;
    for block in blocks {
        size = size.wrapping_add(block.len() as u32);
        for &b in block {
            c.compress(b);
        }
    }

    let mut out = c.finish();
    out[4..8].copy_from_slice(&size.to_le_bytes());

    out
}

/// The original size from a compression header, if `header` is one.
pub fn original_size(header: &[u8]) -> Option<u32> {
    match header {
        [b'C', b'm', b'p', TYPE_TURBO, a, b, c, d, ..] => {
            Some(u32::from_le_bytes([*a, *b, *c, *d]))
        }
        _ => None,
    }
}

/// Decompressor state (`DecompressionData`).
pub struct Decompressor {
    window: [u8; WINDOW_SIZE],
    window_size: usize,
    window_write: usize,
    code: u16,
    code_bits: u8,
    output: Vec<u8>,
    size: usize,
}

impl Decompressor {
    /// A decompressor for data of `size` bytes.
    pub fn new(size: u32) -> Self {
        Self {
            window: [0; WINDOW_SIZE],
            window_size: 0,
            window_write: 0,
            code: 0,
            code_bits: 0,
            output: Vec::new(),
            size: size as usize,
        }
    }

    /// Output a byte; `false` if the output is already full.
    fn write(&mut self, byte: u8) -> bool {
        if self.output.len() >= self.size {
            return false;
        }

        self.output.push(byte);
        true
    }

    /// Decompress a byte of compressed data (no header).
    pub fn decompress(&mut self, byte: u8) {
        for bit in (0..8).rev() {
            self.code = self.code << 1 | u16::from(byte >> bit & 1);
            self.code_bits += 1;
            if self.code_bits < 10 {
                continue;
            }

            let command = self.code >> 8 & 3;
            let value = self.code as u8;
            self.code = 0;
            self.code_bits = 0;

            let len = match command {
                0 => {
                    self.window[self.window_write] = value;
                    self.window_write = (self.window_write + 1) % WINDOW_SIZE;
                    if self.window_size < WINDOW_SIZE {
                        self.window_size += 1;
                    }
                    self.write(value);
                    continue;
                }
                1 => 4,
                2 => 8,
                _ => 16,
            };

            for i in 0..len {
                let b = self.window[(usize::from(value) + i) % WINDOW_SIZE];
                if !self.write(b) {
                    // Overflow: as agon-vdp, the rest of this byte is lost.
                    return;
                }
            }
        }
    }

    /// The decompressed data, zero-padded to the original size.
    pub fn finish(mut self) -> Vec<u8> {
        self.output.resize(self.size, 0);
        self.output
    }

    /// Bytes decompressed so far.
    pub fn len(&self) -> usize {
        self.output.len()
    }

    pub fn is_empty(&self) -> bool {
        self.output.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(data: &[u8]) -> Vec<u8> {
        let c = compress([data]);
        let size = original_size(&c).unwrap();
        assert_eq!(size as usize, data.len());

        let mut d = Decompressor::new(size);
        for &b in &c[HEADER_SIZE..] {
            d.decompress(b);
        }

        assert_eq!(d.len(), data.len());
        d.finish()
    }

    #[test]
    fn repetitive_data_shrinks_and_round_trips() {
        let data: Vec<u8> = (0..2000).map(|i| (i % 37) as u8).collect();
        let c = compress([&data[..]]);
        assert!(c.len() < data.len() / 2, "{} bytes", c.len());
        assert_eq!(round_trip(&data), data);
    }

    #[test]
    fn short_and_random_data_round_trip() {
        assert_eq!(round_trip(b"abc"), b"abc");
        assert_eq!(round_trip(b""), b"");

        let mut x = 12345u32;
        let data: Vec<u8> = (0..1000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (x >> 16) as u8
            })
            .collect();

        assert_eq!(round_trip(&data), data);
    }

    #[test]
    fn header() {
        let c = compress([&b"hello"[..], &b"!"[..]]);
        assert_eq!(&c[..8], b"CmpT\x06\0\0\0");
        assert_eq!(original_size(b"CmpX\0\0\0\0"), None);
    }
}
