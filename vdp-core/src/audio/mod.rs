//! The sound system: audio channels mixed to 8-bit mono output, as
//! agon-vdp's `agon_audio.h` with vdp-gl's sound generator.
//!
//! The [`Synth`] is shared between the VDU command stream, which plays
//! notes on its channels, and the platform's audio output, which pulls
//! mixed samples from it through an [`AudioSource`]. Time inside the synth
//! is counted in samples pulled: every 1 ms worth of samples it advances
//! each channel's note (starting it, running envelopes, ending it). When
//! nothing pulls, time stands still.

mod channel;
pub mod envelope;
pub mod sample;
mod waveform;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use channel::Channel;
pub(crate) use channel::PARAM_16BIT;
use envelope::{FrequencyEnvelope, VolumeEnvelope};
use sample::Sample;
use waveform::{Shape, Waveform};

/// Output sample rate at startup, in Hz.
pub const DEFAULT_SAMPLE_RATE: u32 = 16384;

/// Channels enabled at startup.
pub const DEFAULT_CHANNELS: usize = 3;

/// The most channels there can be.
pub const MAX_CHANNELS: usize = 32;

/// The output level of silence.
pub const SILENCE: u8 = 127;

/// Master volume at startup (0-127).
const DEFAULT_MASTER_VOLUME: i8 = 100;

/// `VDU 23, 0, &85, 255, ...` addresses the whole sound system.
pub const ALL_CHANNELS: u8 = 255;

/// Base frequency given to tuneable samples (C5).
pub const DEFAULT_SAMPLE_FREQUENCY: u16 = 523;

/// Buffer ID of sample number 0 (sample -1).
pub const SAMPLE_BASE_BUFFER: u16 = 0xFB00;

/// `AUDIO_WAVE_*`: waveforms for `VDU 23, 0, &85, ch, 4`. Negative values
/// play sample `-n - 1`.
pub const WAVE_SQUARE: u8 = 0;
pub const WAVE_TRIANGLE: u8 = 1;
pub const WAVE_SAWTOOTH: u8 = 2;
pub const WAVE_SINE: u8 = 3;
pub const WAVE_NOISE: u8 = 4;
pub const WAVE_VICNOISE: u8 = 5;
/// A sample, by buffer ID.
pub const WAVE_SAMPLE: u8 = 8;

/// `AUDIO_STATUS_*`: channel status bits.
pub const STATUS_ACTIVE: u8 = 0x01;
pub const STATUS_PLAYING: u8 = 0x02;
pub const STATUS_INDEFINITE: u8 = 0x04;
pub const STATUS_HAS_VOLUME_ENVELOPE: u8 = 0x08;
pub const STATUS_HAS_FREQUENCY_ENVELOPE: u8 = 0x10;

/// The buffer ID of sample number `n` (-1 is the first).
pub fn sample_buffer(n: i8) -> u16 {
    SAMPLE_BASE_BUFFER.wrapping_add((-i32::from(n) - 1) as u16)
}

/// The channels, samples and mixer. Command methods return the status
/// byte agon-vdp replies with.
#[derive(Debug)]
pub struct Synth {
    /// Output sample rate, Hz.
    rate: u32,
    /// Master volume, 0-127.
    master_volume: i8,
    channels: Vec<Option<Channel>>,
    /// Terminal mode's sounds (FabGL's `ESC _ S`), which FabGL plays on a
    /// sound generator of its own: a voice beside the channels.
    terminal_voice: Channel,
    /// Samples by buffer ID. `None` for a cleared sample, which agon-vdp
    /// keeps a (null) entry for.
    samples: HashMap<u16, Option<Arc<Sample>>>,
    /// Time in ms: samples rendered / rate.
    now: u64,
    /// Fraction of the current ms rendered, in 1/rate ms units x 1000.
    ms_fraction: u32,
}

impl Default for Synth {
    fn default() -> Self {
        Self::new()
    }
}

impl Synth {
    pub fn new() -> Self {
        let rate = DEFAULT_SAMPLE_RATE;
        let mut channels: Vec<Option<Channel>> = (0..MAX_CHANNELS).map(|_| None).collect();
        for c in channels.iter_mut().take(DEFAULT_CHANNELS) {
            *c = Some(Channel::new(rate));
        }

        Self {
            rate,
            master_volume: DEFAULT_MASTER_VOLUME,
            channels,
            terminal_voice: Channel::new(rate),
            samples: HashMap::new(),
            now: 0,
            ms_fraction: 0,
        }
    }

    /// The output sample rate, Hz.
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Time in ms, as counted by samples rendered.
    pub fn now_ms(&self) -> u64 {
        self.now
    }

    fn channel(&mut self, channel: u8) -> Option<&mut Channel> {
        self.channels.get_mut(usize::from(channel))?.as_mut()
    }

    pub fn channel_enabled(&self, channel: u8) -> bool {
        matches!(self.channels.get(usize::from(channel)), Some(Some(_)))
    }

    /// Render `out.len()` samples: unsigned 8-bit, [`SILENCE`] = 127.
    pub fn render(&mut self, out: &mut [u8]) {
        for o in out {
            self.ms_fraction += 1000;
            while self.ms_fraction >= self.rate {
                self.ms_fraction -= self.rate;
                self.now += 1;
                let now = self.now;
                for c in self.channels.iter_mut().flatten() {
                    c.tick(now);
                }
                self.terminal_voice.tick(now);
            }

            *o = self.mix();
        }
    }

    /// The next output sample: the sum of the sounding channels, scaled
    /// down if their volumes add up to more than 127, then by the master
    /// volume.
    fn mix(&mut self) -> u8 {
        let mut sum = 0i32;
        let mut total_volume = 0i32;

        let voices = self.channels.iter_mut().flatten();
        for w in voices
            .chain([&mut self.terminal_voice])
            .map(|c| &mut c.waveform)
        {
            if w.enabled {
                sum += w.next();
                total_volume += i32::from(w.volume);
            }
        }

        let scale = if total_volume != 0 {
            (127 * 127 / total_volume).min(127)
        } else {
            127
        };

        let sample = sum * scale / 127 * i32::from(self.master_volume) / 127;
        (sample + 127) as u8
    }

    /// Play a note. 1 if queued, 0 if the channel is busy; 1 for a
    /// channel that does not exist, as agon-vdp.
    pub fn play_note(&mut self, channel: u8, volume: u8, frequency: u16, duration: u16) -> u8 {
        match self.channel(channel) {
            Some(c) => c.play_note(volume, frequency, duration),
            None => 1,
        }
    }

    /// `AUDIO_STATUS_*` bits; 255 for a channel that does not exist.
    pub fn status(&mut self, channel: u8) -> u8 {
        self.channel(channel).map_or(255, |c| c.status())
    }

    /// Set a channel's volume, or for [`ALL_CHANNELS`] the master volume.
    /// 255 reads the volume. Returns the volume (255: no such channel).
    pub fn set_volume(&mut self, channel: u8, volume: u8) -> u8 {
        if channel == ALL_CHANNELS {
            if volume != 255 {
                self.master_volume = volume.min(127) as i8;
            }
            return self.master_volume as u8;
        }

        let now = self.now;
        self.channel(channel)
            .map_or(255, |c| c.set_volume(volume, now))
    }

    pub fn set_frequency(&mut self, channel: u8, frequency: u16) -> u8 {
        self.channel(channel)
            .map_or(0, |c| c.set_frequency(frequency))
    }

    /// Set a channel's waveform: `WAVE_*`, or a negative sample number.
    /// `sample_id` is the buffer ID for [`WAVE_SAMPLE`]. 0 if the
    /// waveform or sample does not exist.
    pub fn set_waveform(&mut self, channel: u8, waveform: i8, sample_id: u16) -> u8 {
        if !self.channel_enabled(channel) {
            return 0;
        }

        let sample = |synth: &Self, id| {
            synth
                .samples
                .get(&id)
                .cloned()
                .flatten()
                .map(Waveform::sample)
        };

        let (waveform, waveform_type) = match waveform {
            0 => (
                Some(Waveform::periodic(Shape::Square { duty: 127 })),
                WAVE_SQUARE,
            ),
            1 => (Some(Waveform::periodic(Shape::Triangle)), WAVE_TRIANGLE),
            2 => (Some(Waveform::periodic(Shape::Sawtooth)), WAVE_SAWTOOTH),
            3 => (Some(Waveform::periodic(Shape::Sine)), WAVE_SINE),
            4 => (Some(Waveform::noise()), WAVE_NOISE),
            5 => (Some(Waveform::vic_noise()), WAVE_VICNOISE),
            8 => (sample(self, sample_id), WAVE_SAMPLE),
            n if n < 0 => (sample(self, sample_buffer(n)), WAVE_SAMPLE),
            _ => (None, 0),
        };

        let Some(waveform) = waveform else {
            return 0;
        };

        let rate = self.rate;
        if let Some(c) = self.channel(channel) {
            c.set_waveform(waveform, waveform_type, rate);
        }

        1
    }

    /// Terminal mode's `ESC _ S`: play a note on the terminal's voice, in
    /// place of any it is playing. `waveform` is FabGL's: `'0'` sine, `'1'`
    /// square, `'2'` triangle, `'3'` sawtooth, `'4'` noise, `'5'` VIC noise
    /// (others play nothing). A duration of 0 plays until the next.
    pub fn play_terminal_sound(&mut self, waveform: u8, frequency: u16, duration: u16, volume: u8) {
        let (waveform, waveform_type) = match waveform {
            b'0' => (Waveform::periodic(Shape::Sine), WAVE_SINE),
            b'1' => (Waveform::periodic(Shape::Square { duty: 127 }), WAVE_SQUARE),
            b'2' => (Waveform::periodic(Shape::Triangle), WAVE_TRIANGLE),
            b'3' => (Waveform::periodic(Shape::Sawtooth), WAVE_SAWTOOTH),
            b'4' => (Waveform::noise(), WAVE_NOISE),
            b'5' => (Waveform::vic_noise(), WAVE_VICNOISE),
            _ => return,
        };

        let rate = self.rate;
        let voice = &mut self.terminal_voice;
        voice.set_waveform(waveform, waveform_type, rate);

        let duration = if duration == 0 { 65535 } else { duration };
        voice.play_note(volume & 0x7f, frequency, duration);
    }

    pub fn seek(&mut self, channel: u8, position: u32) -> u8 {
        self.channel(channel).map_or(0, |c| c.seek(position))
    }

    /// Set a note's duration in ms (65535 as given: agon-vdp passes the
    /// 24-bit argument through 16 bits, so it is never indefinite).
    pub fn set_duration(&mut self, channel: u8, duration: u16) -> u8 {
        self.channel(channel)
            .map_or(0, |c| c.set_duration(i32::from(duration)))
    }

    /// Set the output rate ([`ALL_CHANNELS`]; 65535 for the default), which
    /// also resets the master volume, or a channel's waveform rate.
    pub fn set_sample_rate(&mut self, channel: u8, rate: u16) -> u8 {
        if channel == ALL_CHANNELS {
            let rate = if rate == 65535 {
                DEFAULT_SAMPLE_RATE
            } else {
                u32::from(rate)
            };

            // agon-vdp cannot run at 0 Hz either (it divides by the rate).
            if rate == 0 {
                return 1;
            }

            self.rate = rate;
            self.ms_fraction = 0;
            self.master_volume = DEFAULT_MASTER_VOLUME;
            for c in self.channels.iter_mut().flatten() {
                c.set_rate(rate);
            }
            self.terminal_voice.set_rate(rate);

            return 1;
        }

        // A waveform rate of 0 would hang sample playback.
        if rate == 0 {
            return 0;
        }

        self.channel(channel).map_or(0, |c| {
            c.set_rate(u32::from(rate));
            1
        })
    }

    pub fn enable(&mut self, channel: u8) -> u8 {
        let rate = self.rate;
        match self.channels.get_mut(usize::from(channel)) {
            Some(c) => {
                c.get_or_insert_with(|| Channel::new(rate));
                1
            }
            None => 0,
        }
    }

    /// Silence a channel. (agon-vdp keeps the channel.)
    pub fn disable(&mut self, channel: u8) -> u8 {
        self.channel(channel).map_or(0, |c| {
            c.go_idle();
            1
        })
    }

    /// Silence a channel, keeping its waveform and envelopes, as agon-vdp.
    pub fn reset(&mut self, channel: u8) -> u8 {
        if self.disable(channel) == 0 {
            return 0;
        }

        self.enable(channel)
    }

    pub fn set_volume_envelope(&mut self, channel: u8, envelope: Option<VolumeEnvelope>) -> u8 {
        self.channel(channel)
            .map_or(0, |c| c.set_volume_envelope(envelope))
    }

    pub fn set_frequency_envelope(
        &mut self,
        channel: u8,
        envelope: Option<FrequencyEnvelope>,
    ) -> u8 {
        self.channel(channel)
            .map_or(0, |c| c.set_frequency_envelope(envelope))
    }

    pub fn set_parameter(&mut self, channel: u8, parameter: u8, value: u16) -> u8 {
        let now = self.now;
        self.channel(channel)
            .map_or(0, |c| c.set_parameter(parameter, value, now))
    }

    /// Store a sample under a buffer ID.
    pub fn insert_sample(&mut self, id: u16, sample: Sample) {
        self.samples.insert(id, Some(Arc::new(sample)));
    }

    pub fn has_sample(&self, id: u16) -> bool {
        matches!(self.samples.get(&id), Some(Some(_)))
    }

    /// Clear a sample (channels playing it carry on). 0 if it existed, 1
    /// if not, as agon-vdp.
    pub fn clear_sample(&mut self, id: u16) -> u8 {
        match self.samples.get_mut(&id) {
            Some(s) => {
                *s = None;
                0
            }
            None => 1,
        }
    }

    pub fn reset_samples(&mut self) {
        self.samples.clear();
    }

    /// Change a sample's settings. 0 if there is no such sample.
    fn with_sample(&self, id: u16, f: impl FnOnce(&Sample)) -> u8 {
        match self.samples.get(&id) {
            Some(Some(s)) => {
                f(s);
                1
            }
            _ => 0,
        }
    }

    pub fn set_sample_frequency(&mut self, id: u16, frequency: u16) -> u8 {
        self.with_sample(id, |s| s.set_base_frequency(frequency))
    }

    pub fn set_sample_repeat_start(&mut self, id: u16, start: u32) -> u8 {
        self.with_sample(id, |s| s.set_repeat_start(start as i32))
    }

    /// 0xFFFFFF repeats to the end.
    pub fn set_sample_repeat_length(&mut self, id: u16, length: u32) -> u8 {
        let length = if length == 0xFF_FFFF {
            -1
        } else {
            length as i32
        };

        self.with_sample(id, |s| s.set_repeat_length(length))
    }

    /// A description of a sample for `VDU 23, 0, &85, ch, 5, &10`.
    pub fn sample_info(&self, id: u16) -> String {
        match self.samples.get(&id) {
            Some(Some(s)) => format!(
                "  samples count: {}\n\r  size: {}\n\r  sample rate: {}\n\r  base frequency: {}\n\r",
                self.samples.len(),
                s.len(),
                s.rate,
                s.base_frequency()
            ),
            _ => format!(
                "  samples count: {}\n\r  sample is null\n\r",
                self.samples.len()
            ),
        }
    }
}

/// A shareable handle on the [`Synth`]: the platform's audio output pulls
/// samples through it.
#[derive(Clone, Debug, Default)]
pub struct AudioSource(Arc<Mutex<Synth>>);

impl AudioSource {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lock the synth.
    pub fn lock(&self) -> MutexGuard<'_, Synth> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Render the next `out.len()` samples (advancing time by as much):
    /// unsigned 8-bit mono at [`AudioSource::sample_rate`], 127 = silence.
    pub fn render(&self, out: &mut [u8]) {
        self.lock().render(out);
    }

    /// The output sample rate, Hz.
    pub fn sample_rate(&self) -> u32 {
        self.lock().sample_rate()
    }
}

#[cfg(test)]
mod tests {
    use super::envelope::StepPhase;
    use super::sample::FORMAT_UNSIGNED;
    use super::*;

    /// ms of output at the default rate, rounded up.
    fn samples_for_ms(ms: u32) -> usize {
        (ms * DEFAULT_SAMPLE_RATE).div_ceil(1000) as usize
    }

    fn render(synth: &mut Synth, n: usize) -> Vec<u8> {
        let mut out = vec![0; n];
        synth.render(&mut out);
        out
    }

    #[test]
    fn silent_at_startup() {
        let mut synth = Synth::new();
        assert!(render(&mut synth, 1000).iter().all(|&s| s == SILENCE));
        assert_eq!(synth.status(0), 0);
        assert_eq!(synth.status(3), 255);
    }

    #[test]
    fn time_advances_with_samples_rendered() {
        let mut synth = Synth::new();
        render(&mut synth, 16384);
        assert_eq!(synth.now_ms(), 1000);

        // Not a whole number of samples per ms: 16.384.
        render(&mut synth, 16);
        assert_eq!(synth.now_ms(), 1000);
        render(&mut synth, 1);
        assert_eq!(synth.now_ms(), 1001);
    }

    #[test]
    fn note_plays_for_its_duration() {
        let mut synth = Synth::new();
        // 256 Hz square at volume 127, for 100 ms.
        assert_eq!(synth.play_note(0, 127, 256, 100), 1);
        assert_eq!(synth.status(0), STATUS_PLAYING);

        // Busy until it ends.
        assert_eq!(synth.play_note(0, 127, 256, 100), 0);

        let out = render(&mut synth, samples_for_ms(50));
        assert_eq!(synth.status(0), STATUS_ACTIVE | STATUS_PLAYING);

        // Starts at the first ms tick, with the 17th sample. One channel
        // at volume 127: full scale, then master volume 100.
        let start = 16;
        assert!(out[..start].iter().all(|&s| s == SILENCE));

        let high = (127 * 100 / 127 + 127) as u8;
        let low = (-127 * 100 / 127 + 127) as u8;
        assert_eq!(&out[start..start + 32], &[high; 32]);
        assert_eq!(&out[start + 32..start + 64], &[low; 32]);

        render(&mut synth, samples_for_ms(51));
        assert_eq!(synth.status(0), 0);
        assert!(render(&mut synth, 100).iter().all(|&s| s == SILENCE));
        assert_eq!(synth.play_note(0, 127, 256, 100), 1);
    }

    #[test]
    fn no_time_passes_without_rendering() {
        let mut synth = Synth::new();
        synth.play_note(0, 127, 440, 1);
        assert_eq!(synth.status(0), STATUS_PLAYING);
        assert_eq!(synth.play_note(0, 127, 440, 1), 0);
    }

    #[test]
    fn indefinite_note_until_volume_zero() {
        let mut synth = Synth::new();
        synth.play_note(1, 64, 440, 65535);
        render(&mut synth, 1000);

        assert_eq!(
            synth.status(1),
            STATUS_ACTIVE | STATUS_PLAYING | STATUS_INDEFINITE
        );

        assert_eq!(synth.set_volume(1, 0), 0);
        assert_eq!(synth.status(1), 0);
    }

    #[test]
    fn terminal_sounds_play_beside_the_channels() {
        let mut synth = Synth::new();
        synth.play_terminal_sound(b'1', 440, 100, 64);
        let rate = synth.sample_rate() as usize;
        let out = render(&mut synth, rate / 5);
        let sounding = |s: &[u8]| s.iter().any(|&v| v != SILENCE);
        assert!(sounding(&out[..rate / 20]));
        assert!(!sounding(&out[rate * 3 / 20..]));

        // An unknown waveform plays nothing.
        synth.play_terminal_sound(b'9', 440, 100, 64);
        assert!(!sounding(&render(&mut synth, rate / 20)));
    }

    #[test]
    fn mixer_scales_by_total_volume() {
        let mut synth = Synth::new();
        synth.set_volume(ALL_CHANNELS, 127);

        // Two square waves in phase at volume 127 each: the sum (254) is
        // scaled by 127 * 127 / 254 = 63, giving 126.
        synth.play_note(0, 127, 256, 65535);
        synth.play_note(1, 127, 256, 65535);
        let out = render(&mut synth, 20);
        assert_eq!(out[19], 127 + 126);
    }

    #[test]
    fn master_volume() {
        let mut synth = Synth::new();
        assert_eq!(synth.set_volume(ALL_CHANNELS, 255), 100);
        assert_eq!(synth.set_volume(ALL_CHANNELS, 200), 127);
        assert_eq!(synth.set_volume(ALL_CHANNELS, 0), 0);

        synth.play_note(0, 127, 256, 65535);
        assert!(render(&mut synth, 100).iter().all(|&s| s == SILENCE));
    }

    #[test]
    fn channels_can_be_enabled_up_to_32() {
        let mut synth = Synth::new();
        assert_eq!(synth.enable(31), 1);
        assert_eq!(synth.status(31), 0);
        assert_eq!(synth.enable(32), 0);
        assert_eq!(synth.disable(32), 0);
    }

    #[test]
    fn waveforms_and_samples_are_selectable() {
        let mut synth = Synth::new();
        for w in 0..=5 {
            assert_eq!(synth.set_waveform(0, w, 0), 1, "waveform {w}");
        }

        assert_eq!(synth.set_waveform(0, 6, 0), 0);
        assert_eq!(synth.set_waveform(0, -1, 0), 0); // no sample yet

        synth.insert_sample(
            sample_buffer(-1),
            Sample::new(vec![crate::buffers::BlockData::new(vec![1])], 0, 16384, 0),
        );
        assert_eq!(synth.set_waveform(0, -1, 0), 1);
        assert_eq!(synth.set_waveform(0, 8, 0xFB00), 1);

        assert_eq!(synth.clear_sample(0xFB00), 0);
        assert_eq!(synth.clear_sample(0xFB00), 0);
        assert_eq!(synth.clear_sample(0xFB01), 1);
        assert_eq!(synth.set_waveform(0, 8, 0xFB00), 0);
    }

    #[test]
    fn sample_plays_through_once_with_duration_zero() {
        let mut synth = Synth::new();
        synth.set_volume(ALL_CHANNELS, 127);

        // 164 samples at 16384 Hz: 10 ms.
        let data: Vec<u8> = (0..164).map(|i| if i < 82 { 228 } else { 28 }).collect();
        let id = sample_buffer(-1);
        synth.insert_sample(
            id,
            Sample::new(
                vec![crate::buffers::BlockData::new(data.to_vec())],
                FORMAT_UNSIGNED,
                16384,
                0,
            ),
        );

        assert_eq!(synth.set_waveform(0, -1, 0), 1);
        synth.play_note(0, 127, 0, 0);

        let out = render(&mut synth, samples_for_ms(5));
        // Starts at the first tick with the first sample: 228 - 128 = 100.
        assert_eq!(out[16], 127 + 100);

        render(&mut synth, samples_for_ms(10));
        assert_eq!(synth.status(0), 0);
    }

    #[test]
    fn adsr_envelope_shapes_volume() {
        let mut synth = Synth::new();
        synth.set_volume(ALL_CHANNELS, 127);

        let env = VolumeEnvelope::Adsr {
            attack: 10,
            decay: 0,
            sustain: 127,
            release: 10,
        };
        synth.set_volume_envelope(0, Some(env));
        synth.play_note(0, 127, 256, 20);

        let peak = |out: &[u8]| out.iter().map(|&s| s.abs_diff(127)).max().unwrap();

        let attack = render(&mut synth, samples_for_ms(2));
        assert!(peak(&attack) < 30, "attack starts quietly");

        let sustain = render(&mut synth, samples_for_ms(15));
        assert_eq!(peak(&sustain), 127);

        assert_eq!(
            synth.status(0) & STATUS_HAS_VOLUME_ENVELOPE,
            STATUS_HAS_VOLUME_ENVELOPE
        );

        render(&mut synth, samples_for_ms(10));
        assert_eq!(
            synth.status(0) & (STATUS_ACTIVE | STATUS_PLAYING),
            STATUS_ACTIVE
        );

        render(&mut synth, samples_for_ms(5));
        assert_eq!(synth.status(0) & STATUS_ACTIVE, 0);
    }

    #[test]
    fn frequency_envelope_changes_pitch() {
        let mut synth = Synth::new();
        let env = FrequencyEnvelope::new(
            vec![StepPhase {
                adjustment: 256,
                steps: 1,
            }],
            10,
            false,
            false,
            false,
        );

        synth.set_frequency_envelope(0, Some(env));
        synth.play_note(0, 127, 256, 65535);

        // After 10 ms the frequency is 512 Hz: a period of 32 samples.
        render(&mut synth, samples_for_ms(20));
        let out = render(&mut synth, 65);
        let edges = out.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(edges, 4);
    }

    #[test]
    fn sample_rate_change_resets_master_volume() {
        let mut synth = Synth::new();
        synth.set_volume(ALL_CHANNELS, 50);
        assert_eq!(synth.set_sample_rate(ALL_CHANNELS, 8000), 1);
        assert_eq!(synth.sample_rate(), 8000);
        assert_eq!(synth.set_volume(ALL_CHANNELS, 255), 100);
        assert_eq!(synth.set_sample_rate(ALL_CHANNELS, 65535), 1);
        assert_eq!(synth.sample_rate(), DEFAULT_SAMPLE_RATE);
    }

    #[test]
    fn sample_numbers_map_to_buffers() {
        assert_eq!(sample_buffer(-1), 0xFB00);
        assert_eq!(sample_buffer(-128), 0xFB7F);
        assert_eq!(sample_buffer(0), 0xFAFF);
    }
}
