//! Audio output: the connector pulls samples from the VDP's sound system.

use std::sync::{Arc, Mutex};

use rusty_vdp::audio::{AudioSource, DEFAULT_SAMPLE_RATE, SILENCE};

/// The connector's end of the VDP's audio output.
///
/// Whoever plays the audio keeps its buffer full by asking for samples as
/// it needs them: [`HostAudio::read`] renders them on the spot. Time in
/// the VDP's sound system passes only as samples are read, so a note lasts
/// as many samples as its duration at the sample rate, however fast they
/// are read; when nothing reads, notes do not end.
///
/// Samples are unsigned 8-bit mono, 127 = silence, at
/// [`HostAudio::sample_rate`]. MOS can change the rate
/// (`VDU 23, 0, &85, 255, 13, rate;`), so check it after each read.
#[derive(Clone, Debug, Default)]
pub struct HostAudio {
    /// Set when the VDP boots.
    source: Arc<Mutex<Option<AudioSource>>>,
}

impl HostAudio {
    pub(crate) fn start(&self, source: AudioSource) {
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    fn source(&self) -> Option<AudioSource> {
        self.source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fill `buf` with the next `buf.len()` samples. Silence until the VDP
    /// has booted.
    pub fn read_into(&self, buf: &mut [u8]) {
        match self.source() {
            Some(source) => source.render(buf),
            None => buf.fill(SILENCE),
        }
    }

    /// The next `len` samples.
    pub fn read(&self, len: usize) -> Vec<u8> {
        let mut buf = vec![SILENCE; len];
        self.read_into(&mut buf);
        buf
    }

    /// The rate of the samples the next read returns, in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.source()
            .map_or(DEFAULT_SAMPLE_RATE, |s| s.sample_rate())
    }
}
