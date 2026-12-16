//! Host HAL for rusty-vdp: runs the VDP core as a normal program on the
//! development machine.
//!
//! - DBGSerial is stdout, and [`HostHALConnector::dbg_serial_tx`] for
//!   what it receives.
//! - Everything else connects to the code that created the HAL through a
//!   [`HostHALConnector`], returned with the HAL when it is created
//!   ([`HostHAL::with_connector`]). VDPSerial is a pair of mpsc channels;
//!   video is a stream of complete RGB888 [`Frame`]s, sent at the current
//!   mode's refresh rate; the keyboard takes [`KeyEvent`]s (PS/2 set 2
//!   make codes) and reports the repeat rate and LEDs the VDP sets; a
//!   mouse is always connected: it takes [`MouseReport`]s and reports the
//!   [`MouseCommand`]s the VDP gives it; audio is pulled by the connector
//!   a buffer at a time ([`HostAudio`]).

#![forbid(unsafe_code)]

mod audio;
mod video;

pub use audio::HostAudio;
pub use video::Frame;

use std::collections::VecDeque;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusty_vdp::Hal;
use rusty_vdp::audio::AudioSource;
use rusty_vdp::keyboard::Input;
pub use rusty_vdp::keyboard::{KeyEvent, KeyboardState, Leds};
pub use rusty_vdp::mouse::{MouseCommand, MouseReport};
use rusty_vdp::video::{HwSprite, PaletteBand, Rgb222, VideoError, VideoMode};

/// The host side of a [`HostHAL`]: what the VDP's hardware is wired to.
///
/// Channels are named from the perspective of MOS (the eZ80 side).
#[non_exhaustive]
pub struct HostHALConnector {
    /// VDPSerial, MOS → VDP: bytes MOS sends to the VDP.
    pub vdp_serial_tx: Sender<u8>,
    /// VDPSerial, VDP → MOS: bytes the VDP sends to MOS.
    pub vdp_serial_rx: Receiver<u8>,
    /// Video output: one complete frame per refresh, once a mode is set.
    /// Frames are dropped while two are waiting unreceived.
    pub frame_rx: Receiver<Frame>,
    /// Keyboard → VDP: keys going down and up. Like a real PS/2 keyboard,
    /// whoever drives this sends repeated downs for a held key.
    pub key_tx: Sender<KeyEvent>,
    /// VDP → keyboard: the typematic repeat and LEDs the VDP wants.
    pub keyboard_rx: Receiver<KeyboardState>,
    /// Mouse → VDP: movement and buttons. Like a real PS/2 mouse, it only
    /// reports while the VDP has it enabled: reports are dropped meanwhile.
    pub mouse_tx: Sender<MouseReport>,
    /// VDP → mouse: what the VDP asked of it (all of which it does).
    pub mouse_rx: Receiver<MouseCommand>,
    /// Audio output: read samples from it to keep a playback buffer full.
    pub audio: HostAudio,
    /// DBGSerial → VDP: bytes received on the debug serial port (Intel
    /// HEX records for hexload). 
    pub dbg_serial_tx: Sender<u8>,
    /// VDP -> DBGSerial (USB)
    pub dbg_serial_rx: Receiver<u8>,
}

/// HAL running on the host operating system.
pub struct HostHAL {
    /// DBGSerial input (from USB to ESP32)
    dbg_serial_rx: Receiver<u8>,
    /// DBGSerial output (from ESP32 to USB)
    dbg_serial_tx: Sender<u8>,
    /// VDPSerial, keyboard and mouse input, merged in arrival order.
    input_rx: Receiver<Input>,
    /// VDPSerial bytes that arrived while only keys and the mouse were
    /// wanted ([`Hal::read_user_input`]), to be read first.
    held_serial: VecDeque<u8>,
    /// VDPSerial, from the VDP's side.
    vdp_serial_tx: Sender<u8>,
    keyboard_tx: Sender<KeyboardState>,
    mouse_tx: Sender<MouseCommand>,
    /// Whether the mouse reports movement.
    mouse_enabled: bool,
    video: video::Video,
    audio: HostAudio,
}

impl HostHAL {
    /// Create the HAL and its [`HostHALConnector`]: the other side of
    /// VDPSerial, video, keyboard and audio, typically moved into a thread
    /// (e.g. one running MOS).
    pub fn with_connector() -> (Self, HostHALConnector) {
        let (mos_tx, vdp_rx) = crossbeam_channel::unbounded();
        let (vdp_tx, mos_rx) = crossbeam_channel::unbounded();
        let (key_tx, key_rx) = crossbeam_channel::unbounded();
        let (keyboard_tx, keyboard_rx) = crossbeam_channel::unbounded();
        let (mouse_report_tx, mouse_report_rx) = crossbeam_channel::unbounded();
        let (mouse_tx, mouse_rx) = crossbeam_channel::unbounded();
        let (dbg_serial_usb_tx, dbg_serial_esp32_rx) = crossbeam_channel::unbounded();
        let (dbg_serial_esp32_tx, dbg_serial_usb_rx) = crossbeam_channel::unbounded();
        let (video, frame_rx) = video::Video::start();
        let audio = HostAudio::default();
        // One forwarder per source keeps the connector's plain channels
        // while letting the VDP wait on both at once. They end when the
        // connector's senders are dropped.
        let (input_tx, input_rx) = crossbeam_channel::unbounded();
        forward(vdp_rx, input_tx.clone(), Input::Serial);
        forward(key_rx, input_tx.clone(), Input::Key);
        forward(mouse_report_rx, input_tx, Input::Mouse);
        let connector = HostHALConnector {
            vdp_serial_tx: mos_tx,
            vdp_serial_rx: mos_rx,
            frame_rx,
            key_tx,
            keyboard_rx,
            mouse_tx: mouse_report_tx,
            mouse_rx,
            audio: audio.clone(),
            dbg_serial_tx: dbg_serial_usb_tx,
            dbg_serial_rx: dbg_serial_usb_rx,
        };
        let hal = Self {
            dbg_serial_rx: dbg_serial_esp32_rx,
            dbg_serial_tx: dbg_serial_esp32_tx,
            input_rx,
            held_serial: VecDeque::new(),
            vdp_serial_tx: vdp_tx,
            keyboard_tx,
            mouse_tx,
            mouse_enabled: false,
            video,
            audio,
        };
        (hal, connector)
    }
}

impl Hal for HostHAL {
    /// A HAL with nothing connected: the connector is dropped, so VDPSerial
    /// reads time out and writes are discarded, like an unplugged cable.
    fn new() -> Self {
        Self::with_connector().0
    }

    /// DBGSerial goes to stdout.
    fn dbg_serial_write(&mut self, data: &[u8]) {
        for byte in data {
            self.dbg_serial_tx.send(*byte).unwrap();
        }
    }

    fn dbg_serial_read(&mut self, timeout: Duration) -> Option<u8> {
        match self.dbg_serial_rx.recv_timeout(timeout) {
            Ok(b) => Some(b),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(timeout);
                None
            }
        }
    }

    fn read_input(&mut self, timeout: Duration) -> Option<Input> {
        if let Some(b) = self.held_serial.pop_front() {
            return Some(Input::Serial(b));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.input_rx.recv_timeout(left) {
                Ok(Input::Mouse(_)) if !self.mouse_enabled => {}
                Ok(input) => return Some(input),
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => {
                    thread::sleep(left);
                    return None;
                }
            }
        }
    }

    fn read_user_input(&mut self, timeout: Duration) -> Option<Input> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.input_rx.recv_timeout(left) {
                Ok(Input::Serial(b)) => self.held_serial.push_back(b),
                Ok(Input::Mouse(_)) if !self.mouse_enabled => {}
                Ok(input) => return Some(input),
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => {
                    thread::sleep(left);
                    return None;
                }
            }
        }
    }

    fn mouse_command(&mut self, command: MouseCommand) -> bool {
        match command {
            MouseCommand::Enable => self.mouse_enabled = true,
            MouseCommand::Disable => self.mouse_enabled = false,
            _ => {}
        }
        let _ = self.mouse_tx.send(command);
        true
    }

    fn vdp_serial_write(&mut self, data: &[u8]) {
        for &b in data {
            // Discarded if nobody is listening on the MOS side.
            let _ = self.vdp_serial_tx.send(b);
        }
    }

    fn keyboard_set_state(&mut self, state: &KeyboardState) {
        // Discarded if nobody is listening.
        let _ = self.keyboard_tx.send(*state);
    }

    /// A host VDP always starts fresh, so MOS must handshake.
    fn reset_by_software(&self) -> bool {
        false
    }

    /// The host's time (UTC), so the clock is right without MOS setting it
    /// (specification.md, "Deviations from agon-vdp functionality").
    fn wall_clock(&self) -> Option<Duration> {
        SystemTime::now().duration_since(UNIX_EPOCH).ok()
    }

    /// Any mode is accepted: only the visible size and refresh rate matter
    /// on the host.
    fn video_set_mode(&mut self, mode: &VideoMode) -> Result<(), VideoError> {
        self.video.set_mode(mode);
        Ok(())
    }

    fn audio_start(&mut self, source: AudioSource) {
        self.audio.start(source);
    }

    fn video_set_palette(&mut self, palette: &[Rgb222]) {
        self.video.set_palette(palette);
    }

    fn video_set_palette_bands(&mut self, bands: &[PaletteBand]) {
        self.video.set_palette_bands(bands);
    }

    fn video_set_hw_sprites(&mut self, sprites: &[HwSprite]) {
        self.video.set_hw_sprites(sprites);
    }

    fn video_swap_buffers(&mut self) {
        self.video.swap_buffers();
    }

    fn video_write_span(&mut self, x: u16, y: u16, pixels: &[u8]) {
        self.video.write_span(x, y, pixels);
    }

    fn video_read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]) {
        self.video.read_span(x, y, pixels);
    }

    fn video_fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        self.video.fill_rect(x, y, w, h, pixel);
    }

    fn video_xor_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        self.video.xor_rect(x, y, w, h, pixel);
    }

    fn video_copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
        self.video.copy_rect(sx, sy, w, h, dx, dy);
    }
}

/// Forward everything from `rx` to `tx`, wrapped by `wrap`, until either
/// side hangs up.
fn forward<T: Send + 'static>(rx: Receiver<T>, tx: Sender<Input>, wrap: fn(T) -> Input) {
    thread::Builder::new()
        .name("host-hal input".into())
        .spawn(move || {
            for x in rx {
                if tx.send(wrap(x)).is_err() {
                    break;
                }
            }
        })
        .expect("cannot start input thread");
}
