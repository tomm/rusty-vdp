//! An audio channel: a waveform, the note playing on it and its
//! envelopes, as agon-vdp's `AudioChannel`.
//!
//! Commands set up a note (state [`State::Pending`]); [`Channel::tick`],
//! called every ms, starts it, runs its envelopes and ends it.

use super::envelope::{FrequencyEnvelope, VolumeEnvelope};
use super::waveform::{Shape, Waveform};
use super::{
    STATUS_ACTIVE, STATUS_HAS_FREQUENCY_ENVELOPE, STATUS_HAS_VOLUME_ENVELOPE, STATUS_INDEFINITE,
    STATUS_PLAYING, WAVE_SAMPLE, WAVE_SQUARE,
};

/// `AUDIO_PARAM_*`: waveform parameters for `VDU 23, 0, &85, ch, 14`.
const PARAM_DUTY_CYCLE: u8 = 0;
const PARAM_VOLUME: u8 = 2;
const PARAM_FREQUENCY: u8 = 3;
/// The value is 16 bits.
pub(crate) const PARAM_16BIT: u8 = 0x80;
const PARAM_MASK: u8 = 0x0F;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Idle,
    /// The note starts at the next tick.
    Pending,
    /// Playing with no envelope.
    Playing,
    /// Playing with envelopes, updated every tick.
    PlayLoop,
    Release,
}

#[derive(Debug)]
pub(crate) struct Channel {
    /// The note's volume, 0-127.
    volume: u8,
    /// The note's frequency, Hz.
    frequency: u16,
    /// The note's duration in ms; -1 indefinite.
    duration: i32,
    /// When the note started, in ms.
    start: u64,
    /// The `AUDIO_WAVE_*` type of `waveform` (sample numbers count as
    /// [`WAVE_SAMPLE`]).
    waveform_type: u8,
    state: State,
    pub(crate) waveform: Waveform,
    volume_envelope: Option<VolumeEnvelope>,
    frequency_envelope: Option<FrequencyEnvelope>,
}

impl Channel {
    /// A silent channel with a square wave, for output at `rate` Hz.
    pub(crate) fn new(rate: u32) -> Self {
        let mut waveform = Waveform::periodic(Shape::Square { duty: 127 });
        waveform.set_rate(rate);

        Self {
            volume: 64,
            frequency: 750,
            duration: -1,
            start: 0,
            waveform_type: WAVE_SQUARE,
            state: State::Idle,
            waveform,
            volume_envelope: None,
            frequency_envelope: None,
        }
    }

    pub(crate) fn go_idle(&mut self) {
        self.waveform.enabled = false;
        self.state = State::Idle;
    }

    /// Play a note at the next tick, unless one is playing (0). `duration`
    /// in ms: 65535 is indefinite; 0 plays a sample once through.
    pub(crate) fn play_note(&mut self, volume: u8, frequency: u16, duration: u16) -> u8 {
        if self.waveform_type == WAVE_SAMPLE && self.volume == 0 && self.state != State::Idle {
            self.go_idle();
        }

        if !matches!(self.state, State::Idle | State::Release) {
            return 0;
        }

        self.volume = volume;
        self.frequency = frequency;
        self.duration = if duration == 65535 {
            -1
        } else {
            i32::from(duration)
        };

        if self.duration == 0 && self.waveform_type == WAVE_SAMPLE {
            self.duration = self.waveform.sample_duration_ms(frequency);
            if let Some(env) = &self.volume_envelope {
                self.duration = self.duration.wrapping_sub(env.release_ms() as i32);
            }

            if self.duration < 0 {
                self.duration = 1;
            }
        }

        self.state = State::Pending;
        1
    }

    /// `AUDIO_STATUS_*` bits.
    pub(crate) fn status(&self) -> u8 {
        let mut status = 0;
        if self.waveform.enabled {
            status |= STATUS_ACTIVE;
            if self.duration == -1 {
                status |= STATUS_INDEFINITE;
            }
        }

        if matches!(
            self.state,
            State::Pending | State::Playing | State::PlayLoop
        ) {
            status |= STATUS_PLAYING;
        }

        if self.volume_envelope.is_some() {
            status |= STATUS_HAS_VOLUME_ENVELOPE;
        }

        if self.frequency_envelope.is_some() {
            status |= STATUS_HAS_FREQUENCY_ENVELOPE;
        }

        status
    }

    /// Replace the waveform (stopping any note), for output at `rate` Hz.
    pub(crate) fn set_waveform(&mut self, mut waveform: Waveform, waveform_type: u8, rate: u32) {
        self.go_idle();
        waveform.set_rate(rate);
        self.waveform = waveform;
        self.waveform_type = waveform_type;
    }

    /// Set the volume (0-127; 255 just reads it). On a silent channel a
    /// non-zero volume starts an indefinite note; on a playing one, 0 ends
    /// it. Returns the volume.
    pub(crate) fn set_volume(&mut self, volume: u8, now: u64) -> u8 {
        if volume == 255 {
            return self.volume;
        }

        let volume = volume.min(127);
        match self.state {
            State::Idle => {
                if volume > 0 {
                    self.volume = volume;
                    self.duration = -1;
                    self.state = State::Pending;
                }
            }
            State::PlayLoop => {
                if volume == 0 {
                    // End the note now; with an envelope, release from here.
                    self.duration = now.wrapping_sub(self.start) as i32;
                    if self.volume_envelope.is_none() {
                        self.volume = 0;
                    }
                } else {
                    self.volume = volume;
                }
            }
            State::Pending => self.volume = volume,
            State::Release => {
                self.volume = volume;
                if self.volume_envelope.is_none() {
                    self.waveform.set_volume(volume);
                }
            }
            State::Playing => {
                self.volume = volume;
                self.waveform.set_volume(volume);
                if volume == 0 && self.waveform_type != WAVE_SAMPLE {
                    self.go_idle();
                }
            }
        }

        self.volume
    }

    pub(crate) fn set_frequency(&mut self, frequency: u16) -> u8 {
        self.frequency = frequency;
        if self.state != State::Pending {
            self.waveform.set_frequency(frequency);
        }

        1
    }

    /// Set the duration in ms (-1 indefinite). Starts a note on a silent
    /// channel; ends a note playing without envelopes.
    pub(crate) fn set_duration(&mut self, duration: i32) -> u8 {
        self.duration = if duration == 0xFF_FFFF { -1 } else { duration };
        match self.state {
            State::Idle => self.state = State::Pending,
            State::Playing => self.go_idle(),
            _ => {}
        }

        1
    }

    pub(crate) fn set_volume_envelope(&mut self, envelope: Option<VolumeEnvelope>) -> u8 {
        self.volume_envelope = envelope;
        1
    }

    pub(crate) fn set_frequency_envelope(&mut self, envelope: Option<FrequencyEnvelope>) -> u8 {
        self.frequency_envelope = envelope;
        1
    }

    pub(crate) fn set_rate(&mut self, rate: u32) {
        self.waveform.set_rate(rate);
    }

    fn set_duty(&mut self, duty: u8) -> u8 {
        u8::from(self.waveform_type == WAVE_SQUARE && self.waveform.set_duty(duty))
    }

    /// `VDU 23, 0, &85, ch, 14`: set a waveform parameter.
    pub(crate) fn set_parameter(&mut self, parameter: u8, value: u16, now: u64) -> u8 {
        match parameter & PARAM_MASK {
            PARAM_DUTY_CYCLE => self.set_duty(value as u8),
            PARAM_VOLUME => self.set_volume(value as u8, now),
            PARAM_FREQUENCY => {
                let value = if parameter & PARAM_16BIT != 0 {
                    value
                } else {
                    self.frequency & 0xFF00 | value & 0x00FF
                };

                self.set_frequency(value)
            }
            _ => 0,
        }
    }

    /// Seek a sample to `position`. 0 if the waveform is not a sample.
    pub(crate) fn seek(&mut self, position: u32) -> u8 {
        if self.waveform_type != WAVE_SAMPLE {
            return 0;
        }

        if let Some(player) = self.waveform.sample_player() {
            player.seek(position);
        }

        1
    }

    fn envelope_volume(&self, elapsed: u32) -> u8 {
        match &self.volume_envelope {
            Some(env) => env.volume(self.volume, elapsed, self.duration),
            None => self.volume,
        }
    }

    fn envelope_frequency(&self, elapsed: u32) -> u16 {
        match &self.frequency_envelope {
            Some(env) => env.frequency(self.frequency, elapsed),
            None => self.frequency,
        }
    }

    fn is_releasing(&self, elapsed: u32) -> bool {
        match &self.volume_envelope {
            Some(env) => env.is_releasing(elapsed, self.duration),
            None => self.duration != -1 && elapsed >= self.duration as u32,
        }
    }

    fn is_finished(&self, elapsed: u32) -> bool {
        match &self.volume_envelope {
            Some(env) => env.is_finished(elapsed, self.duration),
            None => self.duration != -1 && elapsed >= self.duration as u32,
        }
    }

    /// Apply the envelopes `elapsed` ms into the note.
    fn apply_envelopes(&mut self, elapsed: u32) {
        if self.volume_envelope.is_some() {
            self.waveform.set_volume(self.envelope_volume(elapsed));
        }

        if self.frequency_envelope.is_some() {
            self.waveform
                .set_frequency(self.envelope_frequency(elapsed));
        }
    }

    /// Advance the note to `now` (ms): called once every ms.
    pub(crate) fn tick(&mut self, now: u64) {
        let elapsed = now.wrapping_sub(self.start) as u32;

        match self.state {
            State::Idle => {}
            State::Pending => {
                self.start = now;
                self.waveform.set_volume(self.envelope_volume(0));
                self.seek(0);
                self.waveform.set_frequency(self.envelope_frequency(0));
                self.waveform.enabled = true;
                self.state = if self.volume_envelope.is_some() || self.frequency_envelope.is_some()
                {
                    State::PlayLoop
                } else {
                    State::Playing
                };
            }
            State::Playing => {
                if self.duration >= 0 && elapsed >= self.duration as u32 {
                    self.go_idle();
                }
            }
            State::PlayLoop => {
                if self.is_releasing(elapsed) {
                    self.state = State::Release;
                }

                self.apply_envelopes(elapsed);
            }
            State::Release => {
                self.apply_envelopes(elapsed);

                if self.is_finished(elapsed) {
                    self.go_idle();
                }
            }
        }
    }
}
