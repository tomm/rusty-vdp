//! CRCs as agon-vdp computes them with the robtillaart/CRC library, for
//! hexload's line and file checks.

/// A 16-bit CRC, most significant bit first, starting at 0, without
/// reflection or a final XOR: robtillaart's `CRC16` given only a
/// polynomial.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Crc16 {
    poly: u16,
    crc: u16,
}

impl Crc16 {
    pub(crate) const fn new(poly: u16) -> Self {
        Self { poly, crc: 0 }
    }

    pub(crate) fn restart(&mut self) {
        self.crc = 0;
    }

    pub(crate) fn add(&mut self, b: u8) {
        self.crc ^= u16::from(b) << 8;

        for _ in 0..8 {
            self.crc = if self.crc & 0x8000 != 0 {
                (self.crc << 1) ^ self.poly
            } else {
                self.crc << 1
            };
        }
    }

    pub(crate) fn calc(&self) -> u16 {
        self.crc
    }
}

/// CRC-32 as zip computes it (ISO 3309): robtillaart's default `CRC32`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Crc32 {
    crc: u32,
}

impl Crc32 {
    pub(crate) const fn new() -> Self {
        Self { crc: 0xFFFF_FFFF }
    }

    pub(crate) fn add(&mut self, b: u8) {
        self.crc ^= u32::from(b);

        for _ in 0..8 {
            self.crc = if self.crc & 1 != 0 {
                (self.crc >> 1) ^ 0xEDB8_8320
            } else {
                self.crc >> 1
            };
        }
    }

    pub(crate) fn calc(&self) -> u32 {
        !self.crc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_values() {
        // The catalogue's check values: CRC-16/UMTS and CRC-32.
        let mut c16 = Crc16::new(0x8005);
        let mut c32 = Crc32::new();

        for &b in b"123456789" {
            c16.add(b);
            c32.add(b);
        }

        assert_eq!(c16.calc(), 0xFEE8);
        assert_eq!(c32.calc(), 0xCBF4_3926);

        c16.restart();
        assert_eq!(c16.calc(), 0);
    }
}
