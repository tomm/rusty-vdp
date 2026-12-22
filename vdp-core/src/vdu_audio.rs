//! Audio VDU commands, as agon-vdp's `vdu_audio.h`.
//!
//! Arguments are read before the synth is locked, so the audio output is
//! never held up waiting for VDPSerial.

use crate::audio::envelope::{FrequencyEnvelope, Multiphase, StepPhase, SubPhase, VolumeEnvelope};
use crate::audio::sample::Sample;
use crate::audio::{DEFAULT_SAMPLE_FREQUENCY, DEFAULT_SAMPLE_RATE, sample_buffer};
use crate::protocol::PACKET_AUDIO;
use crate::{Hal, RustyVdp, audio_log};

/// `AUDIO_CMD_*`: `VDU 23, 0, &85, channel, command, ...`.
const CMD_PLAY: u8 = 0;
const CMD_STATUS: u8 = 1;
const CMD_VOLUME: u8 = 2;
const CMD_FREQUENCY: u8 = 3;
const CMD_WAVEFORM: u8 = 4;
const CMD_SAMPLE: u8 = 5;
const CMD_ENV_VOLUME: u8 = 6;
const CMD_ENV_FREQUENCY: u8 = 7;
const CMD_ENABLE: u8 = 8;
const CMD_DISABLE: u8 = 9;
const CMD_RESET: u8 = 10;
const CMD_SEEK: u8 = 11;
const CMD_DURATION: u8 = 12;
const CMD_SAMPLERATE: u8 = 13;
const CMD_SET_PARAM: u8 = 14;

/// `AUDIO_SAMPLE_*`: `VDU 23, 0, &85, sample, 5, action, ...`. The
/// `BUFFER_` variants name the sample by buffer ID.
const SAMPLE_LOAD: u8 = 0;
const SAMPLE_CLEAR: u8 = 1;
const SAMPLE_FROM_BUFFER: u8 = 2;
const SAMPLE_SET_FREQUENCY: u8 = 3;
const SAMPLE_BUFFER_SET_FREQUENCY: u8 = 4;
const SAMPLE_SET_REPEAT_START: u8 = 5;
const SAMPLE_BUFFER_SET_REPEAT_START: u8 = 6;
const SAMPLE_SET_REPEAT_LENGTH: u8 = 7;
const SAMPLE_BUFFER_SET_REPEAT_LENGTH: u8 = 8;
const SAMPLE_DEBUG_INFO: u8 = 0x10;

/// `AUDIO_FORMAT_*`: sample data format for [`SAMPLE_FROM_BUFFER`].
const FORMAT_DATA_MASK: u8 = 7;
/// A sample rate follows.
const FORMAT_WITH_RATE: u8 = 8;
/// The sample's pitch follows the note's frequency.
const FORMAT_TUNEABLE: u8 = 16;

/// Volume envelope types.
const ENVELOPE_NONE: u8 = 0;
const ENVELOPE_ADSR: u8 = 1;
const ENVELOPE_MULTIPHASE_ADSR: u8 = 2;
/// Frequency envelope types.
const FREQUENCY_ENVELOPE_STEPPED: u8 = 1;
/// Stepped frequency envelope control bits.
const FREQUENCY_REPEATS: u8 = 0x01;
const FREQUENCY_CUMULATIVE: u8 = 0x02;
const FREQUENCY_RESTRICT: u8 = 0x04;

/// Bell (`VDU 7`): channel 0, volume 100, 750 Hz, 125 ms.
const BELL: (u8, u8, u16, u16) = (0, 100, 750, 125);

impl<H: Hal> RustyVdp<H> {
    /// `VDU 7`.
    pub(crate) fn bell(&mut self) {
        let (channel, volume, frequency, duration) = BELL;
        self.audio
            .lock()
            .play_note(channel, volume, frequency, duration);
    }

    /// `VDU 23, 0, &85, channel, command, ...`: every command but unknown
    /// ones replies with the channel's status.
    pub(crate) fn vdu_sys_audio(&mut self) {
        let Some(channel) = self.read_byte_t() else {
            return;
        };
        let Some(command) = self.read_byte_t() else {
            return;
        };

        if let Some(status) = self.audio_command(channel, command) {
            self.send_packet(PACKET_AUDIO, &[channel, status]);
        }
    }

    /// Carry out an audio command. `None`: no reply (timed out reading
    /// arguments, or unknown).
    fn audio_command(&mut self, channel: u8, command: u8) -> Option<u8> {
        let status = match command {
            CMD_PLAY => {
                let volume = self.read_byte_t()?;
                let frequency = self.read_word_t()?;
                let duration = self.read_word_t()?;

                audio_log!(
                    self,
                    "audio: play {channel},{volume},{frequency},{duration}\n\r"
                );

                self.audio
                    .lock()
                    .play_note(channel, volume, frequency, duration)
            }
            CMD_STATUS => self.audio.lock().status(channel),
            CMD_VOLUME => {
                let volume = self.read_byte_t()?;
                self.audio.lock().set_volume(channel, volume)
            }
            CMD_FREQUENCY => {
                let frequency = self.read_word_t()?;
                self.audio.lock().set_frequency(channel, frequency)
            }
            CMD_WAVEFORM => {
                let waveform = self.read_byte_t()?;
                let sample_id = if waveform == crate::audio::WAVE_SAMPLE {
                    self.read_word_t()?
                } else {
                    0
                };

                audio_log!(
                    self,
                    "audio: channel {channel} waveform {}\n\r",
                    waveform as i8
                );

                self.audio
                    .lock()
                    .set_waveform(channel, waveform as i8, sample_id)
            }
            CMD_SAMPLE => {
                let action = self.read_byte_t()?;
                return self.sample_command(channel, action);
            }
            CMD_ENV_VOLUME => {
                let kind = self.read_byte_t()?;
                self.volume_envelope(channel, kind)
            }
            CMD_ENV_FREQUENCY => {
                let kind = self.read_byte_t()?;
                self.frequency_envelope(channel, kind)
            }
            CMD_ENABLE => self.audio.lock().enable(channel),
            CMD_DISABLE => self.audio.lock().disable(channel),
            CMD_RESET => self.audio.lock().reset(channel),
            CMD_SEEK => {
                let position = self.read_24_t()?;
                self.audio.lock().seek(channel, position)
            }
            CMD_DURATION => {
                let duration = self.read_24_t()?;
                self.audio.lock().set_duration(channel, duration as u16)
            }
            CMD_SAMPLERATE => {
                let rate = self.read_word_t()?;
                audio_log!(self, "audio: channel {channel} sample rate {rate}\n\r");
                self.audio.lock().set_sample_rate(channel, rate)
            }
            CMD_SET_PARAM => {
                let parameter = self.read_byte_t()?;
                let value = if parameter & crate::audio::PARAM_16BIT != 0 {
                    self.read_word_t()?
                } else {
                    u16::from(self.read_byte_t()?)
                };

                self.audio.lock().set_parameter(channel, parameter, value)
            }
            _ => {
                audio_log!(self, "vdu_sys_audio: unknown command {command}\n\r");
                return None;
            }
        };

        Some(status)
    }

    /// `VDU 23, 0, &85, sample, 5, action, ...`: `sample` is a negative
    /// sample number; the `BUFFER_` actions give a buffer ID instead.
    fn sample_command(&mut self, channel: u8, action: u8) -> Option<u8> {
        let sample = sample_buffer(channel as i8);

        let status = match action {
            SAMPLE_LOAD => {
                let length = self.read_24_t()?;
                audio_log!(self, "audio: load sample {sample:#06x}, {length} bytes\n\r");
                self.buffer_clear(sample);
                if self.buffer_write(sample, length) != 0 {
                    0
                } else {
                    self.sample_from_buffer(sample, 0, DEFAULT_SAMPLE_RATE as u16)
                }
            }
            SAMPLE_CLEAR => self.audio.lock().clear_sample(sample),
            SAMPLE_FROM_BUFFER => {
                let buffer = self.read_word_t()?;
                let format = self.read_byte_t()?;
                let rate = if format & FORMAT_WITH_RATE != 0 {
                    self.read_word_t()?
                } else {
                    DEFAULT_SAMPLE_RATE as u16
                };

                self.sample_from_buffer(buffer, format, rate)
            }
            SAMPLE_SET_FREQUENCY => {
                let frequency = self.read_word_t()?;
                self.audio.lock().set_sample_frequency(sample, frequency)
            }
            SAMPLE_BUFFER_SET_FREQUENCY => {
                let buffer = self.read_word_t()?;
                let frequency = self.read_word_t()?;
                self.audio.lock().set_sample_frequency(buffer, frequency)
            }
            SAMPLE_SET_REPEAT_START => {
                let start = self.read_24_t()?;
                self.audio.lock().set_sample_repeat_start(sample, start)
            }
            SAMPLE_BUFFER_SET_REPEAT_START => {
                let buffer = self.read_word_t()?;
                let start = self.read_24_t()?;
                self.audio.lock().set_sample_repeat_start(buffer, start)
            }
            SAMPLE_SET_REPEAT_LENGTH => {
                let length = self.read_24_t()?;
                self.audio.lock().set_sample_repeat_length(sample, length)
            }
            SAMPLE_BUFFER_SET_REPEAT_LENGTH => {
                let buffer = self.read_word_t()?;
                let length = self.read_24_t()?;
                self.audio.lock().set_sample_repeat_length(buffer, length)
            }
            SAMPLE_DEBUG_INFO => {
                let buffer = self.read_word_t()?;
                let info = self.audio.lock().sample_info(buffer);
                audio_log!(self, "Sample info: {buffer}\n\r{info}");
                return None;
            }
            _ => {
                audio_log!(self, "vdu_sys_audio: unknown sample action {action}\n\r");
                0
            }
        };

        Some(status)
    }

    /// Make a sample from a buffer's data. 0 if there is no such buffer.
    fn sample_from_buffer(&mut self, buffer: u16, format: u8, rate: u16) -> u8 {
        let Some(blocks) = self.buffers.get(buffer) else {
            audio_log!(self, "vdu_sys_audio: buffer {buffer} not found\n\r");
            return 0;
        };

        let rate = if format & FORMAT_WITH_RATE != 0 {
            u32::from(rate)
        } else {
            DEFAULT_SAMPLE_RATE
        };

        let base = if format & FORMAT_TUNEABLE != 0 {
            DEFAULT_SAMPLE_FREQUENCY
        } else {
            0
        };

        let sample = Sample::new(blocks.to_vec(), format & FORMAT_DATA_MASK, rate, base);
        let mut synth = self.audio.lock();
        synth.clear_sample(buffer);
        synth.insert_sample(buffer, sample);
        1
    }

    /// `VDU 23, 0, &85, channel, 6, type, ...`. As agon-vdp, a channel
    /// that does not exist or an unknown type reads no arguments, and a
    /// timeout part way through still replies (0).
    fn volume_envelope(&mut self, channel: u8, kind: u8) -> u8 {
        if !self.audio.lock().channel_enabled(channel) {
            return 0;
        }

        let envelope = match kind {
            ENVELOPE_NONE => None,
            ENVELOPE_ADSR => {
                let read = |vdp: &mut Self| -> Option<VolumeEnvelope> {
                    Some(VolumeEnvelope::Adsr {
                        attack: vdp.read_word_t()?,
                        decay: vdp.read_word_t()?,
                        sustain: vdp.read_byte_t()?,
                        release: vdp.read_word_t()?,
                    })
                };

                let Some(env) = read(self) else { return 0 };
                Some(env)
            }
            ENVELOPE_MULTIPHASE_ADSR => {
                let phases = |vdp: &mut Self| -> Option<Vec<SubPhase>> {
                    let count = vdp.read_byte_t()?;
                    (0..count)
                        .map(|_| {
                            Some(SubPhase {
                                level: vdp.read_byte_t()?,
                                duration: vdp.read_word_t()?,
                            })
                        })
                        .collect()
                };

                let Some(attack) = phases(self) else { return 0 };
                let Some(sustain) = phases(self) else {
                    return 0;
                };
                let Some(release) = phases(self) else {
                    return 0;
                };

                Some(VolumeEnvelope::Multiphase(Multiphase::new(
                    attack, sustain, release,
                )))
            }
            _ => return 0,
        };

        self.audio.lock().set_volume_envelope(channel, envelope)
    }

    /// `VDU 23, 0, &85, channel, 7, type, ...`, as [`Self::volume_envelope`].
    fn frequency_envelope(&mut self, channel: u8, kind: u8) -> u8 {
        if !self.audio.lock().channel_enabled(channel) {
            return 0;
        }

        let envelope = match kind {
            ENVELOPE_NONE => None,
            FREQUENCY_ENVELOPE_STEPPED => {
                let read = |vdp: &mut Self| -> Option<FrequencyEnvelope> {
                    let count = vdp.read_byte_t()?;
                    let control = vdp.read_byte_t()?;
                    let step_ms = vdp.read_word_t()?;

                    let phases = (0..count)
                        .map(|_| {
                            Some(StepPhase {
                                adjustment: vdp.read_word_t()? as i16,
                                steps: vdp.read_word_t()?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()?;

                    Some(FrequencyEnvelope::new(
                        phases,
                        step_ms,
                        control & FREQUENCY_REPEATS != 0,
                        control & FREQUENCY_CUMULATIVE != 0,
                        control & FREQUENCY_RESTRICT != 0,
                    ))
                };

                let Some(env) = read(self) else { return 0 };
                Some(env)
            }
            _ => return 0,
        };

        self.audio.lock().set_frequency_envelope(channel, envelope)
    }
}
