//! Matrices and number formats for the buffered matrix and transform
//! commands (`VDU 23, 0, &A0, id; &20`-`&29`), as agon-vdp's use of
//! esp-dsp and its `types.h` conversions.
//!
//! Matrices are row-major `f32`s, stored in buffers as little-endian bytes.

/// `FLOAT_FORMAT_*`: how a number argument is encoded.
const FORMAT_SHIFT_MASK: u8 = 0x1F;
const FORMAT_SHIFT_TOPBIT: u8 = 0x10;
const FORMAT_FLAGS: u8 = 0xE0;
const FORMAT_FIXED: u8 = 0x40;
const FORMAT_16BIT: u8 = 0x80;

/// A decoded number format byte (agon-vdp's `extractFormatInfo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    /// Fixed point, otherwise floating point.
    pub fixed: bool,
    /// 16 bits (a half-precision float, or `i16`), otherwise 32.
    pub is_16bit: bool,
    /// Fixed point: the binary point is this many bits left of bit 0.
    /// Negative only for 16-bit values.
    pub shift: i8,
}

impl Format {
    pub fn new(format: u8) -> Self {
        let fixed = format & FORMAT_FIXED != 0;
        let is_16bit = format & FORMAT_16BIT != 0;
        let mut shift = format & FORMAT_SHIFT_MASK;
        if is_16bit && shift & FORMAT_SHIFT_TOPBIT != 0 {
            shift |= FORMAT_FLAGS;
        }

        Self {
            fixed,
            is_16bit,
            shift: shift as i8,
        }
    }

    /// Bytes per value.
    pub fn bytes(self) -> u32 {
        if self.is_16bit { 2 } else { 4 }
    }

    /// The fixed-point scale. As agon-vdp, a shift of 31 overflows to
    /// `-1 / 2^31`.
    fn scale(self) -> f32 {
        if self.shift < 0 {
            (1i32 << -i32::from(self.shift)) as f32
        } else {
            1.0 / 1i32.wrapping_shl(self.shift as u32) as f32
        }
    }

    /// A raw (little-endian, zero-extended) value as a float
    /// (`convertValueToFloat`).
    pub fn to_float(self, raw: u32) -> f32 {
        if self.fixed {
            let v = if self.is_16bit {
                f32::from(raw as u16 as i16)
            } else {
                raw as i32 as f32
            };
            v * self.scale()
        } else if self.is_16bit {
            f16_to_f32(raw as u16)
        } else {
            f32::from_bits(raw)
        }
    }

    /// A float as a raw value (`convertFloatToValue`). Fixed-point values
    /// out of range wrap.
    pub fn from_float(self, value: f32) -> u32 {
        if self.fixed {
            let v = value / self.scale();
            if self.is_16bit {
                u32::from(v as i32 as u16)
            } else if v >= 0.0 {
                v as u32
            } else {
                v as i32 as u32
            }
        } else if self.is_16bit {
            u32::from(f32_to_f16(value))
        } else {
            value.to_bits()
        }
    }
}

/// A half-precision float as single precision, as agon-vdp's
/// `float16ToFloat32`.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let mut exponent = u32::from((h >> 10) & 0x1F);
    let mut fraction = u32::from(h & 0x3FF);
    if exponent == 0 {
        if fraction == 0 {
            return f32::from_bits(sign);
        }

        // Subnormal.
        while fraction & 0x400 == 0 {
            fraction <<= 1;
            exponent = exponent.wrapping_sub(1);
        }

        exponent = exponent.wrapping_add(1);
        fraction &= 0x3FF;
    } else if exponent == 31 {
        return if fraction == 0 {
            if sign == 0 {
                f32::INFINITY
            } else {
                f32::NEG_INFINITY
            }
        } else {
            f32::NAN
        };
    }

    let exponent = exponent.wrapping_add(127 - 15) << 23;
    f32::from_bits(sign | exponent | fraction << 13)
}

/// A single-precision float as half precision, as agon-vdp's
/// `float32ToFloat16`, which does not round or handle overflow.
pub fn f32_to_f16(value: f32) -> u16 {
    let f = value.to_bits();
    let sign = (f >> 31) << 15;
    let mut exponent = (f >> 23) & 0xFF;
    let mut fraction = f & 0x7F_FFFF;
    if exponent == 0 {
        if fraction == 0 {
            return sign as u16;
        }

        while fraction & 0x40_0000 == 0 {
            fraction <<= 1;
            exponent = exponent.wrapping_sub(1);
        }

        exponent = exponent.wrapping_add(1);
        fraction &= 0x7F_FFFF;
    } else if exponent == 0xFF {
        return if fraction == 0 {
            (sign | 0x7C00) as u16
        } else {
            (sign | 0x7C00 | fraction >> 13) as u16
        };
    }

    let exponent = exponent.wrapping_sub(127).wrapping_add(15) << 10;
    (sign | exponent | fraction >> 13) as u16
}

/// `a` (`m` x `n`) times `b` (`n` x `k`): `m` x `k`, as esp-dsp's
/// `dspm_mult_f32`, which sums the products into +0.0.
pub fn multiply(a: &[f32], b: &[f32], m: usize, n: usize, k: usize) -> Vec<f32> {
    let mut c = vec![0.0; m * k];
    for i in 0..m {
        for j in 0..k {
            c[i * k + j] = (0..n).fold(0.0, |sum, s| sum + a[i * n + s] * b[s * k + j]);
        }
    }

    c
}

/// A 3x3 matrix times `(x, y, 1)`: the first two results, as esp-dsp's
/// `dspm_mult_3x3x1_f32` on the ESP32, which sums into +0.0 with
/// multiply-adds (`madd.s`) in order.
pub fn transform_point(m: &[f32], x: f32, y: f32) -> (f32, f32) {
    let row = |i: usize| ((0.0 + m[i] * x) + m[i + 1] * y) + m[i + 2] * 1.0;
    (row(0), row(3))
}

/// An `n` x `n` identity matrix.
pub fn identity(n: usize) -> Vec<f32> {
    let mut m = vec![0.0; n * n];
    for i in 0..n {
        m[i * n + i] = 1.0;
    }

    m
}

/// A square matrix as esp-dsp's `dspm::Mat`, for its inverse.
struct Mat {
    n: usize,
    data: Vec<f32>,
}

impl Mat {
    fn zeros(n: usize) -> Self {
        Self {
            n,
            data: vec![0.0; n * n],
        }
    }

    fn at(&self, r: usize, c: usize) -> f32 {
        self.data[r * self.n + c]
    }

    /// `Mat::cofactor`: an `n` x `n` matrix holding, from its top left,
    /// the elements of the top-left `n` x `n` part of this one that are not
    /// in row `row` or column `col`. As esp-dsp, they fill rows of this
    /// matrix's size less one, which is only the minor's size at the top
    /// level of [`Self::det`]: so determinants of 4x4 matrices (and up)
    /// are not what they should be.
    fn cofactor(&self, row: usize, col: usize, n: usize) -> Mat {
        let mut result = Mat::zeros(n);
        let (mut i, mut j) = (0, 0);

        for r in 0..n {
            for c in 0..n {
                if r != row && c != col {
                    if let Some(v) = result.data.get_mut(i * n + j) {
                        *v = self.at(r, c);
                    }
                    j += 1;
                    if j == self.n - 1 {
                        j = 0;
                        i += 1;
                    }
                }
            }
        }
        result
    }

    /// `Mat::det`: the determinant of the top-left `n` x `n` part, by
    /// cofactor expansion along the first row.
    fn det(&self, n: usize) -> f32 {
        if n == 1 {
            return self.at(0, 0);
        }

        let mut d = 0.0;
        let mut sign = 1.0;
        for f in 0..n {
            d += self.at(0, f) * self.cofactor(0, f, n).det(n - 1) * sign;
            sign = -sign;
        }

        d
    }
}

/// The inverse of an `n` x `n` matrix, as esp-dsp's `Mat::inverse`: its
/// adjugate over its determinant, or zeros if the determinant is 0.
pub fn inverse(m: &[f32], n: usize) -> Vec<f32> {
    let m = Mat {
        n,
        data: m.to_vec(),
    };

    let det = m.det(n);
    let mut out = vec![0.0; n * n];
    if det == 0.0 {
        return out;
    }

    for i in 0..n {
        for j in 0..n {
            // The adjugate is the transposed cofactor matrix.
            let adj = if n == 1 {
                1.0
            } else {
                let sign = if (i + j) % 2 == 0 { 1.0 } else { -1.0 };
                sign * m.cofactor(i, j, n).det(n - 1)
            };
            out[j * n + i] = adj / det;
        }
    }
    out
}

/// Matrix values as little-endian bytes.
pub fn to_bytes(m: &[f32]) -> Vec<u8> {
    m.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Little-endian bytes as matrix values.
pub fn from_bytes(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_round_trip() {
        for v in [0.0, 1.0, -2.5, 0.000_061_035_156, 65504.0] {
            assert_eq!(f16_to_f32(f32_to_f16(v)), v, "{v}");
        }

        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
        assert!(f16_to_f32(0x7E00).is_nan());
        assert_eq!(f16_to_f32(0xFC00), f32::NEG_INFINITY);
    }

    #[test]
    fn fixed_point_formats() {
        // 32-bit, binary point 8 bits in.
        let f = Format::new(FORMAT_FIXED | 8);
        assert_eq!(f.to_float(0x180), 1.5);
        assert_eq!(f.to_float((-512i32) as u32), -2.0);
        assert_eq!(f.from_float(-2.0), (-512i32) as u32);

        // 16-bit with a negative shift: whole numbers times 4.
        let f = Format::new(FORMAT_FIXED | FORMAT_16BIT | 0x1E);
        assert_eq!(f.shift, -2);
        assert_eq!(f.to_float(3), 12.0);
        assert_eq!(f.from_float(-12.0), 0xFFFD);

        // Floats ignore the shift.
        assert_eq!(Format::new(5).to_float(2.0f32.to_bits()), 2.0);
        assert_eq!(Format::new(FORMAT_16BIT).from_float(-2.0), 0xC000);
    }

    #[test]
    fn transform_points() {
        // Scale by 2 and 3, then move by 10, -4.
        let m = [2.0, 0.0, 10.0, 0.0, 3.0, -4.0, 0.0, 0.0, 1.0];
        assert_eq!(transform_point(&m, 1.5, 2.0), (13.0, 2.0));

        // Sums start from +0.0, so a zero result is never -0.0.
        let z = transform_point(&[-1.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 1.0], 0.0, 0.0);
        assert!(z.0.is_sign_positive() && z.1.is_sign_positive());
    }

    #[test]
    fn multiply_and_invert() {
        let a = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]; // 2x3
        let b = [7.0, 8.0, 9.0, 10.0, 11.0, 12.0]; // 3x2
        assert_eq!(multiply(&a, &b, 2, 3, 2), [58.0, 64.0, 139.0, 154.0]);

        let m = [2.0, 0.0, 1.0, 0.0, 4.0, 0.0, 0.0, 0.0, 1.0];
        let inv = inverse(&m, 3);
        assert_eq!(multiply(&m, &inv, 3, 3, 3), identity(3));
        assert_eq!(inverse(&[1.0, 2.0, 2.0, 4.0], 2), [0.0; 4]);

        // esp-dsp's 4x4 determinants come out 0 here, so no inverse.
        let d = [
            2.0, 0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 8.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        assert_eq!(inverse(&d, 4), [0.0; 16]);
    }
}
