//! Volume and frequency envelopes, as agon-vdp's `envelopes/`.
//!
//! Times are in ms since the note started. A note's `duration` is in ms,
//! -1 for indefinite. The arithmetic follows agon-vdp's, including its
//! integer widths, so levels match it exactly.

/// Arduino's `map()` with 32-bit `long`s, as on the ESP32: linear
/// interpolation, truncating towards zero; -1 for an empty input range.
fn map(x: i32, in_min: i32, in_max: i32, out_min: i32, out_max: i32) -> i32 {
    let run = in_max.wrapping_sub(in_min);
    if run == 0 {
        return -1;
    }

    let rise = out_max.wrapping_sub(out_min);
    x.wrapping_sub(in_min)
        .wrapping_mul(rise)
        .wrapping_div(run)
        .wrapping_add(out_min)
}

/// One step of a multi-phase volume envelope: ramp to `level` (relative to
/// the note's volume, 127 = 100%) over `duration` ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubPhase {
    pub level: u8,
    pub duration: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VolumeEnvelope {
    /// Attack to the note's volume, decay to `sustain` (relative, 127 =
    /// 100%), hold until the note's duration, then release to 0. Times in
    /// ms.
    Adsr {
        attack: u16,
        decay: u16,
        sustain: u8,
        release: u16,
    },
    Multiphase(Multiphase),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Multiphase {
    attack: Vec<SubPhase>,
    sustain: Vec<SubPhase>,
    release: Vec<SubPhase>,
    attack_ms: u32,
    sustain_ms: u32,
    release_ms: u32,
    attack_level: u8,
    sustain_level: u8,
    /// Whether the sustain phases loop (any has a duration), rather than
    /// being spread over the note's duration.
    sustain_loops: bool,
}

fn total_ms(phases: &[SubPhase]) -> u32 {
    phases.iter().map(|p| u32::from(p.duration)).sum()
}

impl Multiphase {
    pub fn new(attack: Vec<SubPhase>, sustain: Vec<SubPhase>, release: Vec<SubPhase>) -> Self {
        Self {
            attack_ms: total_ms(&attack),
            sustain_ms: total_ms(&sustain),
            release_ms: total_ms(&release),
            attack_level: attack.last().map_or(127, |p| p.level),
            sustain_level: sustain.last().map_or(127, |p| p.level),
            sustain_loops: sustain.iter().any(|p| p.duration > 0),
            attack,
            sustain,
            release,
        }
    }

    fn target(base: u8, level: u8) -> u8 {
        (u32::from(base) * u32::from(level) / 127) as u8
    }

    fn volume(&self, base: u8, elapsed: u32, duration: i32) -> u8 {
        let target = |level| Self::target(base, level);

        // Ramp through `phases` from `start`: the volume if `t` falls in
        // one of them, else `t` and the volume after them all.
        let ramp = |phases: &[SubPhase], mut t: u32, mut start: u8| -> Result<u8, (u32, u8)> {
            for p in phases {
                let d = u32::from(p.duration);
                if t < d {
                    let v = map(
                        t as i32,
                        0,
                        d as i32,
                        i32::from(start),
                        i32::from(target(p.level)),
                    );
                    return Ok(v as u8);
                }

                t -= d;
                start = target(p.level);
            }
            Err((t, start))
        };

        let mut t = elapsed;
        if t < self.attack_ms {
            // Always within one of the attack phases.
            return ramp(&self.attack, t, 0).unwrap_or_default();
        }

        let mut start = target(self.attack_level);
        t -= self.attack_ms;
        let mut pos = u64::from(self.attack_ms);
        let duration_u = u64::from(duration as u32);

        let sustain_volume = target(self.sustain_level);
        if self.sustain_loops {
            while pos < duration_u {
                if t > self.sustain_ms {
                    // Skip whole loops (agon-vdp subtracts one at a time).
                    let sd = u64::from(self.sustain_ms);
                    let to_fit = (u64::from(t) - sd).div_ceil(sd);
                    let to_end = (duration_u - pos).div_ceil(sd);
                    let n = to_fit.min(to_end);

                    t -= (n * sd) as u32;
                    pos += n * sd;
                    start = sustain_volume;
                } else {
                    match ramp(&self.sustain, t, start) {
                        Ok(v) => return v,
                        Err((rest, s)) => {
                            pos += u64::from(t - rest);
                            t = rest;
                            start = s;
                        }
                    }
                }
            }
        } else if u64::from(elapsed) < duration_u {
            // Sustain phases are spread evenly over the note's duration.
            let span = (duration as u32).wrapping_sub(self.attack_ms);
            let count = self.sustain.len() as u8;
            if count <= 1 {
                return map(
                    t as i32,
                    0,
                    span as i32,
                    i32::from(start),
                    i32::from(sustain_volume),
                ) as u8;
            }

            let each = span / u32::from(count);

            for p in &self.sustain {
                if t < each {
                    return map(
                        t as i32,
                        0,
                        each as i32,
                        i32::from(start),
                        i32::from(target(p.level)),
                    ) as u8;
                }

                t = t.wrapping_sub(each);
                start = target(p.level);
            }
            return start;
        } else {
            t = elapsed.wrapping_sub(duration as u32);
            start = sustain_volume;
        }

        ramp(&self.release, t, start).unwrap_or(0)
    }

    fn is_finished(&self, elapsed: u32, duration: i32) -> bool {
        if duration < 0 {
            return false;
        }

        let duration = duration as u32;

        // The note runs on to the end of a whole number of sustain loops.
        let mut min = self.attack_ms + self.sustain_ms;
        if self.sustain_ms != 0 && duration >= min + self.sustain_ms {
            min += (duration - min) / self.sustain_ms * self.sustain_ms;
        }

        elapsed >= duration.max(min).wrapping_add(self.release_ms)
    }
}

impl VolumeEnvelope {
    /// The volume at `elapsed` ms into a note of volume `base`.
    pub(crate) fn volume(&self, base: u8, elapsed: u32, duration: i32) -> u8 {
        match self {
            &VolumeEnvelope::Adsr {
                attack,
                decay,
                sustain,
                release,
            } => {
                let (attack, decay, release) =
                    (u32::from(attack), u32::from(decay), u32::from(release));
                let mut t = elapsed;

                if t < attack {
                    return (t.wrapping_mul(u32::from(base)) / attack) as u8;
                }

                t -= attack;
                let sustain_volume = (u32::from(base) * u32::from(sustain) / 127) as u8;
                if t < decay {
                    return map(
                        t as i32,
                        0,
                        decay as i32,
                        i32::from(base),
                        i32::from(sustain_volume),
                    ) as u8;
                }

                t -= decay;
                let hold = if duration < 0 {
                    elapsed as i32
                } else {
                    duration.wrapping_sub((attack + decay) as i32)
                }
                .max(0) as u32;
                if t < hold {
                    return sustain_volume;
                }

                t -= hold;
                if t < release {
                    return map(t as i32, 0, release as i32, i32::from(sustain_volume), 0) as u8;
                }

                0
            }
            VolumeEnvelope::Multiphase(m) => m.volume(base, elapsed, duration),
        }
    }

    /// Whether a note of `duration` has reached its release.
    pub(crate) fn is_releasing(&self, elapsed: u32, duration: i32) -> bool {
        if duration < 0 {
            return false;
        }

        let min = match self {
            VolumeEnvelope::Adsr { attack, decay, .. } => i32::from(*attack) + i32::from(*decay),
            VolumeEnvelope::Multiphase(m) => m.attack_ms as i32,
        };

        elapsed >= duration.max(min) as u32
    }

    /// Whether a note of `duration` has finished its release.
    pub(crate) fn is_finished(&self, elapsed: u32, duration: i32) -> bool {
        match self {
            VolumeEnvelope::Adsr {
                attack,
                decay,
                release,
                ..
            } => {
                if duration < 0 {
                    return false;
                }

                let min = i32::from(*attack) + i32::from(*decay);
                elapsed >= duration.max(min).wrapping_add(i32::from(*release)) as u32
            }
            VolumeEnvelope::Multiphase(m) => m.is_finished(elapsed, duration),
        }
    }

    /// The release time in ms.
    pub(crate) fn release_ms(&self) -> u32 {
        match self {
            VolumeEnvelope::Adsr { release, .. } => u32::from(*release),
            VolumeEnvelope::Multiphase(m) => m.release_ms,
        }
    }
}

/// One phase of a stepped frequency envelope: `steps` steps, each adjusting
/// the frequency by `adjustment` Hz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepPhase {
    pub adjustment: i16,
    pub steps: u16,
}

/// A stepped frequency envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrequencyEnvelope {
    phases: Vec<StepPhase>,
    /// ms per step.
    step_ms: u16,
    total_steps: u32,
    total_adjustment: u32,
    total_ms: u32,
    /// Loop back to the start after the last phase.
    pub repeats: bool,
    /// Each loop continues from where the last ended.
    pub cumulative: bool,
    /// Silence (frequency 0) outside 0-65535 Hz.
    pub restrict: bool,
}

impl FrequencyEnvelope {
    pub fn new(
        phases: Vec<StepPhase>,
        step_ms: u16,
        repeats: bool,
        cumulative: bool,
        restrict: bool,
    ) -> Self {
        let mut total_steps = 0u32;
        let mut total_ms = 0u32;
        let mut total_adjustment = 0u32;

        for p in &phases {
            total_steps = total_steps.wrapping_add(u32::from(p.steps));
            total_ms = total_ms.wrapping_add(u32::from(p.steps) * u32::from(step_ms));
            total_adjustment = total_adjustment
                .wrapping_add((i32::from(p.steps) * i32::from(p.adjustment)) as u32);
        }

        Self {
            phases,
            step_ms,
            total_steps,
            total_adjustment,
            total_ms,
            repeats,
            cumulative,
            restrict,
        }
    }

    /// The frequency at `elapsed` ms into a note of frequency `base`.
    pub(crate) fn frequency(&self, base: u16, elapsed: u32) -> u16 {
        // agon-vdp divides by zero here (an empty envelope or zero step
        // length): leave the frequency alone instead.
        if self.step_ms == 0 || self.total_steps == 0 || self.total_ms == 0 {
            return base;
        }

        let mut step = (elapsed / u32::from(self.step_ms)) % self.total_steps;
        let loops = elapsed / self.total_ms;
        if !self.repeats && loops > 0 {
            return u32::from(base).wrapping_add(self.total_adjustment) as u16;
        }

        let mut frequency = i32::from(base);
        if self.cumulative {
            frequency = frequency.wrapping_add(loops.wrapping_mul(self.total_adjustment) as i32);
        }

        for p in &self.phases {
            if step < u32::from(p.steps) {
                frequency = frequency.wrapping_add(step as i32 * i32::from(p.adjustment));
                break;
            }
            frequency = frequency.wrapping_add(i32::from(p.steps) * i32::from(p.adjustment));
            step -= u32::from(p.steps);
        }

        if self.restrict && !(0..=65535).contains(&frequency) {
            return 0;
        }

        frequency as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADSR: VolumeEnvelope = VolumeEnvelope::Adsr {
        attack: 10,
        decay: 20,
        sustain: 64,
        release: 40,
    };

    #[test]
    fn adsr_levels() {
        // Volume 100 for 100 ms: sustain at 100 * 64 / 127 = 50.
        let v = |t| ADSR.volume(100, t, 100);
        assert_eq!([v(0), v(5), v(10), v(20), v(30)], [0, 50, 100, 75, 50]);
        assert_eq!([v(99), v(100), v(120), v(140)], [50, 50, 25, 0]);

        assert!(!ADSR.is_releasing(99, 100));
        assert!(ADSR.is_releasing(100, 100));
        assert!(!ADSR.is_finished(139, 100));
        assert!(ADSR.is_finished(140, 100));

        // Shorter than attack + decay: plays them out first.
        assert!(!ADSR.is_releasing(29, 5));
        assert!(ADSR.is_finished(70, 5));

        // Indefinite: sustains forever.
        assert_eq!(ADSR.volume(100, 100_000, -1), 50);
        assert!(!ADSR.is_finished(100_000, -1));
    }

    #[test]
    fn multiphase_looping_sustain() {
        let p = |level, duration| SubPhase { level, duration };
        let env = VolumeEnvelope::Multiphase(Multiphase::new(
            vec![p(127, 10)],
            vec![p(64, 10), p(127, 10)],
            vec![p(0, 20)],
        ));
        let v = |t| env.volume(127, t, 100);
        assert_eq!(
            [v(0), v(5), v(10), v(15), v(20), v(25)],
            [0, 63, 127, 96, 64, 95]
        );

        // Sustain loops every 20 ms; at t=45 it is 5 ms into a loop again.
        assert_eq!(v(45), v(25));

        // Release (20 ms) follows the note's 100 ms.
        assert!(!env.is_finished(119, 100));
        assert!(env.is_finished(120, 100));
    }

    #[test]
    fn stepped_frequency() {
        let phases = vec![
            StepPhase {
                adjustment: 10,
                steps: 2,
            },
            StepPhase {
                adjustment: -5,
                steps: 2,
            },
        ];

        let env = FrequencyEnvelope::new(phases.clone(), 100, false, false, false);
        let f = |t| env.frequency(1000, t);
        assert_eq!(
            [f(0), f(100), f(200), f(300), f(400)],
            [1000, 1010, 1020, 1015, 1010]
        );

        let looping = FrequencyEnvelope::new(phases.clone(), 100, true, false, false);
        assert_eq!(looping.frequency(1000, 500), 1010);

        let cumulative = FrequencyEnvelope::new(phases, 100, true, true, false);
        assert_eq!(cumulative.frequency(1000, 500), 1020);
    }

    #[test]
    fn empty_frequency_envelope_leaves_frequency() {
        let env = FrequencyEnvelope::new(vec![], 0, true, false, false);
        assert_eq!(env.frequency(440, 1000), 440);
    }
}
