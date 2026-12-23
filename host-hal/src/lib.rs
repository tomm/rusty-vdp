//! Host HAL for rusty-vdp: runs the VDP core as a normal program on the
//! development machine.
//!
//! - DBGSerial is a pair of channels: [`HostHALConnector::dbg_serial_rx`]
//!   for what the VDP sends (its debug log), and
//!   [`HostHALConnector::dbg_serial_tx`] for what it receives. Nothing is
//!   written to stdout or stderr.
//! - Everything else connects to the code that created the HAL through a
//!   [`HostHALConnector`], returned with the HAL when it is created
//!   ([`HostHAL::with_connector`]). VDPSerial is a pair of mpsc channels;
//!   video is a stream of complete RGB888 [`Frame`]s, sent at the current
//!   mode's refresh rate; the keyboard takes [`KeyEvent`]s (PS/2 set 2
//!   make codes) and reports the repeat rate and LEDs the VDP sets; a
//!   mouse is always connected: it takes [`MouseReport`]s and reports the
//!   [`MouseCommand`]s the VDP gives it; audio is pulled by the connector
//!   a buffer at a time ([`HostAudio`]).
//! - [`HostHALConnector::reset_vdp`] starts the VDP again as from
//!   power-on, as the Agon's reset button does, when it is run by
//!   [`serve`] or [`run`].

#![forbid(unsafe_code)]

mod audio;
mod debug;
mod video;

pub use audio::HostAudio;
pub use video::Frame;

use crossbeam_channel::{Receiver, Sender};
use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vdp_core::audio::AudioSource;
use vdp_core::keyboard::Input;
pub use vdp_core::keyboard::{KeyEvent, KeyboardState, Leds};
pub use vdp_core::mouse::{MouseCommand, MouseReport};
use vdp_core::video::{HwSprite, PaletteBand, Rgb222, VideoError, VideoFrame, VideoMode};
use vdp_core::{Hal, RustyVdp};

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
    /// VDP → DBGSerial: bytes the VDP sends on the debug serial port (its
    /// debug log). They queue until read; drop it to discard them.
    pub dbg_serial_rx: Receiver<u8>,
    /// Asks the VDP to reset.
    reset_tx: Sender<()>,
    /// Told when the VDP has taken a reset.
    reset_done_rx: Receiver<()>,
}

impl HostHALConnector {
    /// Reset the VDP to its state at power-on, as the Agon's reset
    /// button does: whatever it is doing is abandoned, and it boots again
    /// ([`RustyVdp::boot`]) and waits for MOS's handshake. Input the VDP
    /// has not read yet (VDPSerial, keys, mouse, DBGSerial) is discarded,
    /// and so is what the old VDP sent to MOS that is still unread in
    /// [`HostHALConnector::vdp_serial_rx`]: MOS is reset with it. What is
    /// sent once this returns true goes to the new VDP.
    ///
    /// The VDP must be run by [`serve`] or [`run`]. Returns false if it
    /// has not taken the reset within `timeout` (it is not running, or is
    /// busy without calling the HAL): the reset then happens when it
    /// next can.
    pub fn reset_vdp(&self, timeout: Duration) -> bool {
        // From a reset that timed out, taken since.
        while self.reset_done_rx.try_recv().is_ok() {}

        // A full channel already holds a reset request.
        let _ = self.reset_tx.try_send(());
        if self.reset_done_rx.recv_timeout(timeout).is_err() {
            return false;
        }

        while self.vdp_serial_rx.try_recv().is_ok() {}
        true
    }
}

/// The panic payload that unwinds the VDP's thread to [`serve`] on a
/// reset.
struct Reset;

/// Run the VDP as [`RustyVdp::serve`] does, starting it again from
/// power-on whenever it resets ([`HostHALConnector::reset_vdp`], or a
/// [`Hal::restart`] by the VDP itself). Any other panic carries on.
///
/// `vdp` must already be booted. Each reset boots it in screen mode
/// `mode`, or in [`STARTUP_MODE`](vdp_core::STARTUP_MODE) if `None`.
///
/// # Panics
///
/// If `mode` is not a screen mode agon-vdp has.
pub fn serve(mut vdp: RustyVdp<HostHAL>, mode: Option<u8>) -> ! {
    let mode = video_mode(mode);
    loop {
        let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| vdp.serve()));
        if !payload.is::<Reset>() {
            panic::resume_unwind(payload);
        }

        vdp = RustyVdp::with_hal(vdp.into_hal());
        boot(&mut vdp, mode);
    }
}

/// Boot the VDP, then [`serve`]: [`RustyVdp::run`] with resets. It boots,
/// and boots again on each reset, in screen mode `mode`, or in
/// [`STARTUP_MODE`](vdp_core::STARTUP_MODE) if `None`.
///
/// # Panics
///
/// If `mode` is not a screen mode agon-vdp has.
pub fn run(mut vdp: RustyVdp<HostHAL>, mode: Option<u8>) -> ! {
    boot(&mut vdp, video_mode(mode));
    serve(vdp, mode)
}

/// Screen mode `mode` (not a legacy one: the VDP boots without them).
fn video_mode(mode: Option<u8>) -> Option<VideoMode> {
    mode.map(|n| VideoMode::by_number(n, false).unwrap_or_else(|| panic!("no screen mode {n}")))
}

/// [`RustyVdp::boot_in_mode`] `mode`, or [`RustyVdp::boot`] if `None`.
fn boot(vdp: &mut RustyVdp<HostHAL>, mode: Option<VideoMode>) {
    match mode {
        Some(mode) => vdp.boot_in_mode(mode),
        None => vdp.boot(),
    }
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
    /// Thread CPU times at the last debug status.
    debug: debug::DebugCounters,
    /// Reset requests from the connector. The HAL holds a sender too, so
    /// it never disconnects.
    reset_rx: Receiver<()>,
    _reset_tx: Sender<()>,
    reset_done_tx: Sender<()>,
}

/// What waiting on a channel or a reset request gave.
enum Wait<T> {
    Got(T),
    Timeout,
    Reset,
}

/// Wait at most `timeout` for something from `rx`, or a reset request.
/// Once `rx` is disconnected, only a reset request can come.
fn wait<T>(rx: &Receiver<T>, reset_rx: &Receiver<()>, timeout: Duration) -> Wait<T> {
    crossbeam_channel::select! {
        recv(rx) -> m => match m {
            Ok(x) => Wait::Got(x),
            Err(_) => match reset_rx.recv_timeout(timeout) {
                Ok(()) => Wait::Reset,
                Err(_) => Wait::Timeout,
            },
        },
        recv(reset_rx) -> _ => Wait::Reset,
        default(timeout) => Wait::Timeout,
    }
}

impl HostHAL {
    /// Reset, if the connector has asked to.
    fn check_reset(&mut self) {
        if self.reset_rx.try_recv().is_ok() {
            self.reset();
        }
    }

    /// Discard the input not read yet and the HAL's own state, and unwind
    /// the VDP's thread to [`serve`], which starts a new VDP on this HAL.
    /// The video and audio threads carry on: booting sets them up again.
    fn reset(&mut self) -> ! {
        self.held_serial.clear();
        while self.input_rx.try_recv().is_ok() {}
        while self.dbg_serial_rx.try_recv().is_ok() {}
        while self.reset_rx.try_recv().is_ok() {}

        self.mouse_enabled = false;
        self.debug = debug::DebugCounters::default();

        let _ = self.reset_done_tx.try_send(());
        // Not `panic!`: no panic message, the hook is not run.
        panic::resume_unwind(Box::new(Reset))
    }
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
        let (reset_tx, reset_rx) = crossbeam_channel::bounded(1);
        let (reset_done_tx, reset_done_rx) = crossbeam_channel::bounded(1);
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
            reset_tx: reset_tx.clone(),
            reset_done_rx,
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
            debug: debug::DebugCounters::default(),
            reset_rx,
            _reset_tx: reset_tx,
            reset_done_tx,
        };

        (hal, connector)
    }
}

impl Hal for HostHAL {
    type Rows<'a> = vdp_core::packed::NoRows;

    fn video_rows(&mut self) -> Option<(u8, Self::Rows<'_>)> {
        None
    }

    /// A HAL with nothing connected: the connector is dropped, so VDPSerial
    /// reads time out and writes are discarded, like an unplugged cable.
    fn new() -> Self {
        Self::with_connector().0
    }

    fn debug_status(&mut self) -> Option<vdp_core::debug_status::DebugStatus> {
        Some(self.debug.status())
    }

    /// DBGSerial goes to [`HostHALConnector::dbg_serial_rx`]; with no one
    /// listening it is discarded, like an unplugged cable.
    fn dbg_serial_write(&mut self, data: &[u8]) {
        for byte in data {
            if self.dbg_serial_tx.send(*byte).is_err() {
                return;
            }
        }
    }

    fn dbg_serial_read(&mut self, timeout: Duration) -> Option<u8> {
        match wait(&self.dbg_serial_rx, &self.reset_rx, timeout) {
            Wait::Got(b) => Some(b),
            Wait::Timeout => None,
            Wait::Reset => self.reset(),
        }
    }

    fn read_input(&mut self, timeout: Duration) -> Option<Input> {
        self.check_reset();
        if let Some(b) = self.held_serial.pop_front() {
            return Some(Input::Serial(b));
        }

        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match wait(&self.input_rx, &self.reset_rx, left) {
                Wait::Got(Input::Mouse(_)) if !self.mouse_enabled => {}
                Wait::Got(input) => return Some(input),
                Wait::Timeout => return None,
                Wait::Reset => self.reset(),
            }
        }
    }

    fn read_user_input(&mut self, timeout: Duration) -> Option<Input> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match wait(&self.input_rx, &self.reset_rx, left) {
                Wait::Got(Input::Serial(b)) => self.held_serial.push_back(b),
                Wait::Got(Input::Mouse(_)) if !self.mouse_enabled => {}
                Wait::Got(input) => return Some(input),
                Wait::Timeout => return None,
                Wait::Reset => self.reset(),
            }
        }
    }

    /// Restart the VDP as from power-on, as [`HostHALConnector::reset_vdp`]
    /// does (when it is run by [`serve`]).
    fn restart(&mut self) {
        self.reset();
    }

    fn poll_reset(&mut self) {
        self.check_reset();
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
        self.check_reset();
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
        self.check_reset();
        self.video.swap_buffers();
    }

    fn video_frame(&self) -> Option<VideoFrame> {
        self.video.frame()
    }

    fn video_write_span(&mut self, x: u16, y: u16, pixels: &[u8]) {
        self.check_reset();
        self.video.write_span(x, y, pixels);
    }

    fn video_read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]) {
        self.video.read_span(x, y, pixels);
    }

    fn video_fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        self.check_reset();
        self.video.fill_rect(x, y, w, h, pixel);
    }

    fn video_xor_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        self.check_reset();
        self.video.xor_rect(x, y, w, h, pixel);
    }

    fn video_copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
        self.check_reset();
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
