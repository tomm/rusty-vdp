//! Waveform generators.
//!
//! Each produces one signed sample per output sample, scaled by its
//! volume. The output matches agon-vdp's generators sample for sample
//! (written independently from their observable behaviour): a 19-bit phase
//! accumulator whose top 8 bits index one 256-step cycle, and the same
//! noise generators.

use std::sync::{Arc, LazyLock};

use super::sample::{Sample, SampleCursor};

/// One cycle of a sine wave in 256 steps, peak 127.
static SINE: LazyLock<[i8; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let angle = i as f64 * std::f64::consts::TAU / 256.0;
        (127.0 * angle.sin()).round() as i8
    })
});

/// Clock of the VIC-20's sound chip that VIC noise emulates, in Hz.
const VIC_CLOCK: u32 = 4_433_618;

/// Initial state of the VIC noise shift register.
const VIC_LFSR_INIT: u16 = 0x0202;

/// Initial state of the plain noise shift register.
const NOISE_LFSR_INIT: u16 = 0xFAB7;

/// A periodic waveform: square, triangle, sawtooth or sine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// High while the cycle position (0-255) is at most `duty`.
    Square {
        duty: u8,
    },
    Triangle,
    Sawtooth,
    Sine,
}

impl Shape {
    /// The level at `step` (0-255) of a cycle, -128..=127.
    fn level(self, step: u32) -> i32 {
        match self {
            Shape::Square { duty } => {
                if step <= u32::from(duty) {
                    127
                } else {
                    -127
                }
            }
            Shape::Triangle => {
                // Rises over the first half cycle and falls over the second,
                // each half in two quarter-cycle ramps of slope 2.
                let ramp = (step & 0x3F) as i32 * 2;
                let half = if step & 0x40 != 0 { ramp } else { ramp - 127 };
                if step & 0x80 != 0 { -half } else { half }
            }
            Shape::Sawtooth => step as i32 - 128,
            Shape::Sine => i32::from(SINE[step as usize & 0xFF]),
        }
    }
}

/// Phase accumulator state of a periodic waveform.
#[derive(Clone, Debug)]
struct Oscillator {
    shape: Shape,
    /// The frequency the phase step was computed for, in Hz.
    frequency: i32,
    /// Phase advance per sample, in 1/2048ths of a cycle step.
    step: u32,
    /// Phase, 19 bits: the cycle step (0-255) in the top 8.
    phase: u32,
    /// The last sample produced, which decays to 0 at frequency 0.
    last: i8,
}

impl Oscillator {
    fn set_frequency(&mut self, frequency: i32, rate: u32) {
        // Like agon-vdp, the step is only recomputed when the frequency
        // changes: a new output rate takes effect at the next new frequency.
        if self.frequency != frequency {
            self.frequency = frequency;
            self.step = ((frequency as u32).wrapping_mul(256) << 11) / rate.max(1);
        }
    }

    fn next(&mut self, volume: i8) -> i32 {
        if self.frequency == 0 {
            // Glide to silence rather than click.
            if self.last == 0 {
                self.phase = 0;
            } else {
                self.last -= self.last.signum();
            }
            return i32::from(self.last);
        }

        let sample = self.shape.level(self.phase >> 11) * i32::from(volume) / 127;
        self.last = sample as i8;
        self.phase = self.phase.wrapping_add(self.step) & 0x7FFFF;
        sample
    }
}

/// VIC-20 style noise: a shift register clocked at a rate set by the
/// frequency, oversampled from the VIC's clock and averaged.
#[derive(Clone, Debug)]
struct VicNoise {
    /// Clock divider: 0 (lowest pitch) to 126.
    frequency: u16,
    counter: u16,
    lfsr: u16,
    out: u16,
}

impl VicNoise {
    fn new() -> Self {
        Self {
            frequency: 0,
            counter: 0,
            lfsr: VIC_LFSR_INIT,
            out: 0,
        }
    }

    fn set_frequency(&mut self, frequency: i32) {
        if i32::from(self.frequency) != frequency {
            *self = Self::new();
            self.frequency = if frequency >= 127 {
                0
            } else {
                frequency as u16
            };
        }
    }

    fn next(&mut self, volume: i8, rate: u32) -> i32 {
        let ticks = (VIC_CLOCK / 8 / rate.max(1)) as i32;
        let mut sum = 0;
        for _ in 0..ticks {
            if self.counter >= 127 {
                self.counter = self.frequency;
                if self.lfsr & 1 != 0 {
                    self.out = (self.out << 1) | !(self.out >> 7);
                }

                let feedback =
                    (self.lfsr >> 2) ^ (self.lfsr >> 11) ^ (self.lfsr >> 13) ^ (self.lfsr >> 14);
                self.lfsr = (self.lfsr << 1) | (feedback & 1);
            } else {
                self.counter += 1;
            }
            sum += if self.out & 1 != 0 { 127 } else { -128 };
        }
        sum / ticks.max(1) * i32::from(volume) / 127
    }
}

/// A sample played back at a pitch-adjusted rate, linearly interpolated.
#[derive(Clone, Debug)]
pub(crate) struct SamplePlayer {
    sample: Arc<Sample>,
    cursor: SampleCursor,
    /// Samples left until the repeat point.
    repeat_count: i32,
    /// The playback frequency in Hz (relative to the sample's base
    /// frequency, if it has one).
    frequency: i32,
    previous: i32,
    current: i32,
    /// Source samples to advance per output sample.
    advance: f64,
    /// Position between `previous` and `current`.
    fraction: f64,
}

impl SamplePlayer {
    pub(crate) fn new(sample: Arc<Sample>) -> Self {
        Self {
            sample,
            cursor: SampleCursor::default(),
            repeat_count: 0,
            frequency: 0,
            previous: 0,
            current: 0,
            advance: 1.0,
            fraction: 0.0,
        }
    }

    /// Source samples per output sample when played at `frequency`.
    fn advance_for(&self, frequency: u16, rate: u32) -> f64 {
        let base = self.sample.base_frequency();
        let pitch = if base > 0 {
            f64::from(frequency) / f64::from(base)
        } else {
            1.0
        };

        pitch * (f64::from(self.sample.rate) / f64::from(rate))
    }

    /// How long the whole sample plays at `frequency`, in ms.
    pub(crate) fn duration_ms(&self, frequency: u16, rate: u32) -> i32 {
        let ms = self.sample.len().wrapping_mul(1000) / rate.max(1);
        (f64::from(ms) / self.advance_for(frequency, rate)) as i32
    }

    pub(crate) fn seek(&mut self, position: u32) {
        self.repeat_count = self.sample.seek(position, &mut self.cursor);
        self.fraction = 0.0;
        self.previous = i32::from(self.sample.read(&mut self.cursor));
        self.current = i32::from(self.sample.read(&mut self.cursor));
    }

    fn next_source(&mut self) -> i32 {
        let value = self.sample.read(&mut self.cursor);
        self.repeat_count = self.repeat_count.wrapping_sub(1);
        if self.repeat_count == 0 {
            self.seek(self.sample.repeat_start() as u32);
        }

        i32::from(value)
    }

    fn next(&mut self, volume: i8) -> i32 {
        while self.fraction >= 1.0 {
            self.previous = self.current;
            // Reaching the repeat point re-seeks, which resets `fraction`
            // before it is decremented here, as in agon-vdp.
            self.current = self.next_source();
            self.fraction -= 1.0;
        }

        let blend = f64::from(self.current) * self.fraction
            + f64::from(self.previous) * (1.0 - self.fraction);
        self.fraction += self.advance;
        blend as i32 * i32::from(volume) / 127
    }
}

#[derive(Clone, Debug)]
enum Source {
    Periodic(Oscillator),
    /// Plain noise: a 16-bit Galois shift register, at any frequency.
    Noise(u16),
    VicNoise(VicNoise),
    Sample(SamplePlayer),
}

/// A channel's sound source: a waveform, its volume and whether it is
/// sounding.
#[derive(Clone, Debug)]
pub(crate) struct Waveform {
    pub(crate) enabled: bool,
    /// Volume, 0-127. Stored in 8 bits as agon-vdp does, so larger values
    /// (which envelopes can produce) wrap negative.
    pub(crate) volume: i8,
    /// The output sample rate.
    rate: u32,
    source: Source,
}

impl Waveform {
    fn with_source(source: Source) -> Self {
        Self {
            enabled: false,
            volume: 100,
            rate: 0,
            source,
        }
    }

    pub(crate) fn periodic(shape: Shape) -> Self {
        Self::with_source(Source::Periodic(Oscillator {
            shape,
            frequency: 0,
            step: 0,
            phase: 0,
            last: 0,
        }))
    }

    pub(crate) fn noise() -> Self {
        Self::with_source(Source::Noise(NOISE_LFSR_INIT))
    }

    pub(crate) fn vic_noise() -> Self {
        Self::with_source(Source::VicNoise(VicNoise::new()))
    }

    pub(crate) fn sample(sample: Arc<Sample>) -> Self {
        Self::with_source(Source::Sample(SamplePlayer::new(sample)))
    }

    pub(crate) fn set_volume(&mut self, volume: u8) {
        self.volume = volume as i8;
    }

    pub(crate) fn set_frequency(&mut self, frequency: u16) {
        let frequency = i32::from(frequency);
        match &mut self.source {
            Source::Periodic(o) => o.set_frequency(frequency, self.rate),
            Source::Noise(_) => {}
            Source::VicNoise(v) => v.set_frequency(frequency),
            Source::Sample(s) => {
                s.frequency = frequency;
                s.advance = s.advance_for(frequency as u16, self.rate);
            }
        }
    }

    pub(crate) fn set_rate(&mut self, rate: u32) {
        self.rate = rate;
        if let Source::Sample(s) = &mut self.source {
            s.advance = s.advance_for(s.frequency as u16, rate);
        }
    }

    /// Set a square wave's duty cycle. `false` for other waveforms.
    pub(crate) fn set_duty(&mut self, duty: u8) -> bool {
        match &mut self.source {
            Source::Periodic(Oscillator {
                shape: Shape::Square { duty: d },
                ..
            }) => {
                *d = duty;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn sample_player(&mut self) -> Option<&mut SamplePlayer> {
        match &mut self.source {
            Source::Sample(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn sample_duration_ms(&self, frequency: u16) -> i32 {
        match &self.source {
            Source::Sample(s) => s.duration_ms(frequency, self.rate),
            _ => 0,
        }
    }

    /// The next output sample, about -128..=127 at volume 127.
    pub(crate) fn next(&mut self) -> i32 {
        let volume = self.volume;
        match &mut self.source {
            Source::Periodic(o) => o.next(volume),
            Source::Noise(lfsr) => {
                *lfsr = (*lfsr >> 1) ^ if *lfsr & 1 != 0 { 0xB400 } else { 0 };
                (127 - i32::from(*lfsr >> 8)) * i32::from(volume) / 127
            }
            Source::VicNoise(v) => v.next(volume, self.rate),
            Source::Sample(s) => s.next(volume),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(shape: Shape, frequency: u16, volume: u8) -> Waveform {
        let mut w = Waveform::periodic(shape);
        w.set_rate(16384);
        w.set_frequency(frequency);
        w.set_volume(volume);
        w.enabled = true;
        w
    }

    fn take(w: &mut Waveform, n: usize) -> Vec<i32> {
        (0..n).map(|_| w.next()).collect()
    }

    #[test]
    fn sine_table_peaks_and_crosses_zero() {
        assert_eq!(SINE[0], 0);
        assert_eq!(SINE[1], 3);
        assert_eq!(SINE[5], 16);
        assert_eq!(SINE[64], 127);
        assert_eq!(SINE[128], 0);
        assert_eq!(SINE[192], -127);
        assert_eq!(SINE[255], -3);
    }

    #[test]
    fn square_at_a_sixty_fourth_of_the_rate_has_a_period_of_64() {
        // 256 Hz at 16384 Hz: four cycle steps per sample.
        let mut w = playing(Shape::Square { duty: 127 }, 256, 127);
        let s = take(&mut w, 128);

        assert_eq!(&s[..32], &[127; 32]);
        assert_eq!(&s[32..64], &[-127; 32]);
        assert_eq!(&s[64..], &s[..64]);
    }

    #[test]
    fn square_duty_cycle() {
        let mut w = playing(Shape::Square { duty: 63 }, 256, 127);
        let s = take(&mut w, 64);
        assert_eq!(s.iter().filter(|&&v| v == 127).count(), 16);
    }

    #[test]
    fn volume_scales_amplitude() {
        let mut w = playing(Shape::Square { duty: 127 }, 256, 64);
        assert_eq!(w.next(), 127 * 64 / 127);
    }

    #[test]
    fn sawtooth_and_triangle_ramps() {
        let mut saw = playing(Shape::Sawtooth, 64, 127); // one step per sample
        assert_eq!(take(&mut saw, 3), [-128, -127, -126]);

        let mut tri = playing(Shape::Triangle, 64, 127);
        let t = take(&mut tri, 256);
        assert_eq!((t[0], t[63], t[64], t[127]), (-127, -1, 0, 126));
        assert_eq!((t[128], t[191], t[192], t[255]), (127, 1, 0, -126));
    }

    #[test]
    fn stopping_glides_to_silence() {
        let mut w = playing(Shape::Square { duty: 127 }, 256, 3);
        assert_eq!(w.next(), 3);
        w.set_frequency(0);
        assert_eq!(take(&mut w, 4), [2, 1, 0, 0]);
    }

    #[test]
    fn noise_is_a_galois_lfsr() {
        let mut w = Waveform::noise();
        w.set_rate(16384);
        w.set_volume(127);

        // 0xFAB7 shifts right with taps 0xB400 on a 1 bit out.
        let next = (0xFAB7u16 >> 1) ^ 0xB400;
        assert_eq!(w.next(), 127 - i32::from(next >> 8));
    }

    #[test]
    fn vic_noise_is_bounded_and_varies() {
        let mut w = Waveform::vic_noise();
        w.set_rate(16384);
        w.set_frequency(120);
        w.set_volume(127);
        let s = take(&mut w, 2000);

        assert!(s.iter().all(|v| (-128..=127).contains(v)));
        assert!(s.iter().any(|&v| v != s[0]));
    }
}
