//! Platform-agnostic core of rusty-vdp, a Rust rewrite of agon-vdp.
//!
//! All hardware access goes through the [`Hal`] trait, so the same core runs
//! on a real ESP32 (`agon-hal` crate) or on the host machine (`host-hal`
//! crate):
//!
//! ```ignore
//! let vdp: RustyVdp<HostHAL> = RustyVdp::new();
//! ```
//!
//! Terminology, as in agon-vdp:
//! - **VDPSerial**: the serial link between the VDP and the eZ80 running MOS.
//! - **DBGSerial**: the ESP32's USB serial port, used for debug output
//!   and file transfer (hexload and YMODEM).

#![forbid(unsafe_code)]

mod arcs;
pub mod audio;
#[cfg(any(test, feature = "bench"))]
pub mod bench;
pub mod bitmaps;
pub mod buffers;
pub mod compression;
pub mod context;
pub mod copper;
mod crc;
pub mod debug_status;
mod draw;
mod echo;
mod events;
pub mod font;
pub mod graphics;
mod hexload;
mod input;
pub mod keyboard;
pub(crate) mod layers;
pub mod matrix;
pub mod mouse;
mod mouse_cursors;
pub mod packed;
mod paged;
pub mod palette;
pub mod protocol;
mod rtc;
pub mod sprites;
pub mod teletext;
mod teletext_font;
mod terminal;
pub mod text;
mod updater;
mod vdp_variables;
mod vdu;
mod vdu_audio;
mod vdu_buffered;
mod vdu_fonts;
mod vdu_terminal;
mod vdu_variables;
pub mod video;
mod ymodem;
mod zdi;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use audio::AudioSource;
use buffers::{ALL_BUFFERS, Block, BufferStream, Buffers};
use font::{AGON_FONT, Font, Glyph};
use graphics::GraphicsContext;
use keyboard::{Input, Keyboard, KeyboardState};
use mouse::MouseCommand;
use paged::ProcessorState;
use palette::Palette;
use protocol::{COMMS_TIMEOUT, PACKET_FLAG, PACKET_GP, PACKET_MODE, VDU_SYS};
use text::{CursorFlash, TextContext};
use vdu_buffered::{CALLBACK_SENDING_VDPP, CALLBACK_SENT_VDPP, CALLBACK_VSYNC};
use video::{HwSprite, PaletteBand, Rgb222, VideoError, VideoFrame, VideoMode};

pub use zdi::ZdiOp;

/// How long VDPSerial must be idle before the text cursor is shown again
/// after output (agon-vdp shows it once no bytes are pending).
const CURSOR_IDLE: Duration = Duration::from_millis(20);

/// In console mode, how often DBGSerial is looked at for keys while
/// waiting for input.
const CONSOLE_POLL: Duration = Duration::from_millis(10);

/// The mode set by [`RustyVdp::boot`]: mode 0, as agon-vdp.
pub const STARTUP_MODE: VideoMode = VideoMode::MODE_0;

/// ESP-IDF's `ESP_ERR_NOT_SUPPORTED`: what [`Hal`] methods a platform
/// cannot do report.
pub const ESP_ERR_NOT_SUPPORTED: i32 = 0x106;

/// Version reported by the VDP.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The line the VDP prints when it starts, before MOS is heard from.
pub fn boot_banner() -> String {
    format!("Agon Rusty VDP Version {VERSION}\n\r")
}

/// Hardware abstraction layer implemented by each platform.
pub trait Hal: Sized {
    /// What [`Hal::video_rows`] returns: [`packed::NoRows`] if nothing.
    type Rows<'a>: packed::Rows
    where
        Self: 'a;

    /// Acquire and initialise the platform hardware.
    ///
    /// Panics if the hardware cannot be initialised (e.g. called twice on a
    /// platform whose peripherals can only be taken once).
    fn new() -> Self;

    /// Write raw bytes to DBGSerial, the debug serial port.
    ///
    /// On the ESP32 this is the USB serial port (ESP32 UART0); on the host
    /// HAL it is stdout. Not to be confused with VDPSerial.
    fn dbg_serial_write(&mut self, data: &[u8]);

    /// Wait at most `timeout` for the next byte from DBGSerial (hexload and
    /// YMODEM transfers). `None` if nothing arrived in time. By default
    /// nothing is connected: wait the timeout, then `None`.
    fn dbg_serial_read(&mut self, timeout: Duration) -> Option<u8> {
        std::thread::sleep(timeout);
        None
    }

    /// Wait at most `timeout` for input: the next byte from VDPSerial, the
    /// link to the eZ80, the next key event from the keyboard or report
    /// from the mouse, whichever comes first. `None` if nothing arrived in
    /// time.
    fn read_input(&mut self, timeout: Duration) -> Option<Input>;

    /// Whether [`Hal::read_input`] would return a VDPSerial byte at once,
    /// already read from the link. `false` when not known.
    fn serial_ready(&self) -> bool {
        false
    }

    /// Take `N` bytes of VDPSerial that [`Hal::read_input`] would return at
    /// once; `None`, taking none, if there may not be as many.
    fn serial_take<const N: usize>(&mut self) -> Option<[u8; N]> {
        None
    }

    /// Take the bytes of VDPSerial that [`Hal::read_input`] would return at
    /// once, up to the first that `wanted` is false for (which is not taken),
    /// into `bytes`: how many there were.
    fn serial_take_while(&mut self, bytes: &mut [u8], wanted: impl Fn(u8) -> bool) -> usize {
        let _ = (bytes, wanted);
        0
    }

    /// Wait at most `timeout` for the next key event or mouse report
    /// (never [`Input::Serial`]), leaving VDPSerial input unread, so that
    /// (with flow control) MOS is held back while output is paused. `None`
    /// if nothing arrived in time.
    fn read_user_input(&mut self, timeout: Duration) -> Option<Input>;

    /// Whether [`Hal::read_input`] and [`Hal::read_user_input`] should end
    /// their timeouts promptly, even if that means polling: on while the
    /// VDP waits for a frame to start. Otherwise they may be late, by as
    /// much as a tick of the HAL's scheduler. Called often, so should be
    /// quick. The default does nothing, for HALs that are always prompt.
    fn set_precise_timeouts(&mut self, _on: bool) {}

    /// Copy VDPSerial bytes that have already arrived into `buf`, without
    /// waiting, and return how many: a fast path for bulk transfers, which
    /// fall back on [`Hal::read_input`] when this returns 0. Key events and
    /// mouse reports must not be lost meanwhile. By default, none.
    fn vdp_serial_read_ready(&mut self, _buf: &mut [u8]) -> usize {
        0
    }

    /// Set the keyboard's typematic repeat and LEDs. On a PS/2 keyboard
    /// these are the `F3` and `ED` commands.
    fn keyboard_set_state(&mut self, state: &KeyboardState);

    /// Ask something of the mouse (see [`MouseCommand`]): true if it was
    /// done, false if it failed or there is no mouse. A mouse is optional
    /// hardware: without one, this must answer false promptly. Movement
    /// is reported (as [`Input::Mouse`]) only between
    /// [`MouseCommand::Enable`] and [`MouseCommand::Disable`].
    fn mouse_command(&mut self, command: MouseCommand) -> bool;

    /// Write bytes to VDPSerial, blocking until they are queued for sending.
    fn vdp_serial_write(&mut self, data: &[u8]);

    /// Switch VDPSerial between half and full duplex (VDP variable
    /// `&0101`, agon-vdp's `setVDPProtocolDuplex`). Half duplex, the
    /// default from startup, uses RTS only: the VDP holds MOS back, but
    /// sends whenever it likes. Full duplex also obeys CTS (MOS's RTS):
    /// MOS can hold the VDP's sending back too. By default, nothing to do:
    /// a link without flow control in that direction.
    fn vdp_serial_set_full_duplex(&mut self, _on: bool) {}

    /// Whether the VDP was reset by software rather than powered on or reset
    /// along with the eZ80. agon-vdp only resets itself by software after
    /// being flashed, when MOS is already running, so the startup handshake
    /// is skipped.
    fn reset_by_software(&self) -> bool;

    /// How long ago the platform started. The real-time clock counts from
    /// then, as the ESP32's system time does. By default, no time: the
    /// clock starts with the VDP.
    fn uptime(&self) -> Duration {
        Duration::ZERO
    }

    /// The date and time to start the real-time clock at, as the time
    /// since 1970-01-01 00:00:00 in the time zone it is to show (the clock
    /// has none). By default none: the clock starts unset, as agon-vdp's,
    /// until MOS sets it.
    fn wall_clock(&self) -> Option<Duration> {
        None
    }

    /// Free PSRAM in bytes (VDP variables `&0210`-`&0211`). By default a
    /// nominal 4 MiB, the Agon's PSRAM, for platforms without it.
    fn free_psram(&self) -> u32 {
        4 * 1024 * 1024
    }

    /// Start (or switch) video output for `mode`: its modeline's timing, and
    /// a framebuffer (two if double buffered) of `h_visible` x `v_visible`
    /// pixels of `mode.info.colours` colours, cleared to pixel value 0.
    /// Scanout then runs continuously, independently of the core.
    ///
    /// Pixel values are [`Rgb222::bits`] in 64-colour modes, otherwise
    /// indices into the hardware palette ([`Hal::video_set_palette`]),
    /// black until set.
    fn video_set_mode(&mut self, mode: &VideoMode) -> Result<(), VideoError>;

    /// Set the hardware palette of a 2-, 4- or 16-colour mode: the colour
    /// of each pixel value. Takes effect on what is already on screen.
    fn video_set_palette(&mut self, palette: &[Rgb222]);

    /// As [`Hal::video_set_palette`], but with a palette for each band of
    /// rows (the copper), replacing any earlier palette or bands. `bands`
    /// is never empty.
    fn video_set_palette_bands(&mut self, bands: &[PaletteBand]);

    /// Set the hardware sprites, drawn in this order (the last on top) over
    /// every frame as it is sent, until set again. Empty for none. Works in
    /// every mode; [`Hal::video_set_mode`] removes them.
    fn video_set_hw_sprites(&mut self, sprites: &[HwSprite]);

    /// Show what has been drawn: in a double-buffered mode, swap the
    /// buffers at the start of the next frame, then continue drawing into
    /// the other one (with the old contents); otherwise wait for the next
    /// frame to start. A frame starts once all of the last one has been
    /// read from the framebuffer, as [`Hal::video_frame`]: on the Agon,
    /// while its last few rows are still being sent, before the vertical
    /// blank.
    fn video_swap_buffers(&mut self);

    /// Which frame the screen is on, and how long ago it started: the same
    /// moment [`Hal::video_swap_buffers`] waits for. Vsync callbacks, the
    /// frame counter and waits for frames go by it. `None` (the default)
    /// if the HAL does not know: frames are then timed from the mode's
    /// refresh rate.
    fn video_frame(&self) -> Option<VideoFrame> {
        None
    }

    /// Write `pixels` (pixel values) to the framebuffer being drawn into,
    /// starting at `(x, y)` and running right along row `y`. Pixels off
    /// screen are ignored.
    fn video_write_span(&mut self, x: u16, y: u16, pixels: &[u8]);

    /// Read pixel values from the framebuffer being drawn into, starting
    /// at `(x, y)` and running right along row `y`, into `pixels`. Pixels
    /// off screen are left as they are.
    fn video_read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]);

    /// Row `y` of the framebuffer being drawn into, for HALs that keep
    /// packed pixels ([`packed`]) in memory: bitmaps, sprites and tiles are
    /// then drawn straight into it, which is much quicker than through
    /// spans. A HAL returns either all rows on screen or none; `None` (the
    /// default) also if `y` is off screen.
    fn video_packed_row(&mut self, y: u16) -> Option<packed::Row<'_>> {
        let _ = y;
        None
    }

    /// All the rows of the framebuffer being drawn into and the bits a pixel
    /// has, to paint shapes on; `None` if the HAL has no packed rows.
    fn video_rows(&mut self) -> Option<(u8, Self::Rows<'_>)>;

    /// Call `f` with each of rows `rows` (all on screen) in turn, as
    /// [`Hal::video_packed_row`], for HALs that can find several more
    /// quickly than one by one. `false`, without calling it, if there are
    /// no packed rows.
    fn video_packed_rows(
        &mut self,
        rows: core::ops::Range<u16>,
        mut f: impl FnMut(packed::Row<'_>),
    ) -> bool {
        for y in rows {
            match self.video_packed_row(y) {
                Some(row) => f(row),
                None => return false,
            }
        }

        true
    }

    /// Fill a `w` x `h` rectangle at `(x, y)` with pixel value `pixel`.
    /// Pixels off screen are ignored.
    fn video_fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8);

    /// XOR every pixel value in a `w` x `h` rectangle at `(x, y)` with
    /// `pixel`. Pixels off screen are ignored. Doing it twice restores the
    /// original.
    fn video_xor_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8);

    /// Copy the `w` x `h` rectangle at `(src_x, src_y)` to `(dst_x, dst_y)`,
    /// as if through a temporary buffer, so the areas may overlap. Clipped
    /// with [`video::clip_copy`].
    fn video_copy_rect(&mut self, src_x: u16, src_y: u16, w: u16, h: u16, dst_x: u16, dst_y: u16);

    /// Move rows `src_y..src_y + h` of a screen `width` pixels wide to
    /// `dst_y..dst_y + h`, whole. The other rows from the lower band's
    /// start to the higher band's end are left unspecified, for the caller
    /// to fill: a HAL that scans out through row pointers can reorder them
    /// instead of copying pixels. Clipped as [`Hal::video_copy_rect`], which
    /// is the default.
    fn video_move_rows(&mut self, src_y: u16, h: u16, dst_y: u16, width: u16) {
        self.video_copy_rect(0, src_y, width, h, 0, dst_y);
    }

    /// Run a ZDI (Zilog Debug Interface) transfer with the eZ80, for
    /// console mode's debugger: `ops` in order, each [`ZdiOp::Read`]
    /// filling the next byte of `data` (which has one byte per read). On
    /// the Agon ZDI is bit-banged on GPIO26 (TCK) and GPIO27 (TDI), as
    /// agon-vdp does; it may run with interrupts off. By default nothing
    /// is connected: the data line floats high, so reads are `&FF`.
    fn zdi_transfer(&mut self, ops: &[ZdiOp], data: &mut [u8]) {
        let _ = ops;
        data.fill(0xFF);
    }

    /// Set GPIO `pin`'s mode, for terminal mode's `ESC _ D` (FabGL's
    /// `configureGPIO`: the pin's IO MUX to the GPIO function, then its
    /// direction). FabGL does this to any pin it is given, even those the
    /// VDP uses; pins that do not exist are ignored. By default there are
    /// none.
    fn gpio_configure(&mut self, pin: i32, mode: GpioMode) {
        let _ = (pin, mode);
    }

    /// Drive GPIO `pin` high or low (`ESC _ W`, `gpio_set_level`).
    fn gpio_write(&mut self, pin: i32, high: bool) {
        let _ = (pin, high);
    }

    /// GPIO `pin`'s level (`ESC _ R`, `gpio_get_level`): low for a pin
    /// that does not exist, or is not an input.
    fn gpio_read(&mut self, pin: i32) -> bool {
        let _ = pin;
        false
    }

    /// Set up ADC1 to read GPIO `pin` (`ESC _ A`, FabGL's): `bits` is the
    /// resolution, 9-12, and `attenuation` 0-3 (0, 2.5, 6 or 11dB). A pin
    /// with no ADC1 channel is channel 0's (GPIO36), as FabGL.
    fn adc_configure(&mut self, bits: i32, attenuation: i32, pin: i32) {
        let _ = (bits, attenuation, pin);
    }

    /// Read ADC1 at GPIO `pin` (`ESC _ C`, `adc1_get_raw`): -1 on an error.
    fn adc_read(&mut self, pin: i32) -> i32 {
        let _ = pin;
        -1
    }

    /// The debug status (`VDU 23, 0, &FD, 0`): memory and task figures,
    /// CPU time counted since the last call. `None`, by default, for none.
    fn debug_status(&mut self) -> Option<debug_status::DebugStatus> {
        None
    }

    /// Start writing a new firmware into the next OTA app partition (the
    /// one not running), for the firmware updater (`VDU 23, 0, &A1, 1`,
    /// agon-vdp's `esp_ota_begin`). Errors are ESP-IDF error codes. By
    /// default there is nowhere to write one: `ESP_ERR_NOT_SUPPORTED`.
    fn firmware_begin(&mut self) -> Result<(), i32> {
        Err(ESP_ERR_NOT_SUPPORTED)
    }

    /// Write the next part of the firmware begun by
    /// [`Hal::firmware_begin`].
    fn firmware_write(&mut self, data: &[u8]) -> Result<(), i32> {
        let _ = data;
        Err(ESP_ERR_NOT_SUPPORTED)
    }

    /// Finish the firmware written, and boot it from the next
    /// [`Hal::restart`].
    fn firmware_activate(&mut self) -> Result<(), i32> {
        Err(ESP_ERR_NOT_SUPPORTED)
    }

    /// Boot the other OTA app partition from the next [`Hal::restart`]
    /// (`VDU 23, 0, &A1, 2`).
    fn firmware_switch(&mut self) -> Result<(), i32> {
        Err(ESP_ERR_NOT_SUPPORTED)
    }

    /// Restart the VDP (`esp_restart`). By default it cannot: the VDP
    /// carries on.
    fn restart(&mut self) {}

    /// Called in loops that can run without calling the HAL otherwise
    /// (buffered commands jumping back), so a platform that can reset the
    /// VDP from outside (host-hal) gets a chance to do it there. By
    /// default nothing: the call is compiled away.
    #[inline(always)]
    fn poll_reset(&mut self) {}

    /// Start audio output, pulling samples from `source` with
    /// [`AudioSource::render`] as the output consumes them: unsigned 8-bit
    /// mono at [`AudioSource::sample_rate`], which can change between
    /// pulls. Time in the sound system only passes as samples are pulled.
    /// Called once, by [`RustyVdp::boot`].
    fn audio_start(&mut self, source: AudioSource);
}

/// A GPIO's mode (ESP-IDF's `gpio_mode_t`), for [`Hal::gpio_configure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpioMode {
    Disabled,
    Input,
    Output,
    OutputOpenDrain,
    InputOutputOpenDrain,
    InputOutput,
}

/// The VDP, generic over the platform HAL.
pub struct RustyVdp<H: Hal> {
    hal: H,
    /// Set once MOS has completed the general poll handshake.
    initialised: bool,
    /// Current screen mode (set in the HAL by [`RustyVdp::set_mode`]).
    mode: VideoMode,
    /// How long a frame of it lasts.
    frame_duration: Duration,
    /// Logical palette and colour to pixel value mapping.
    palette: Palette,
    copper: copper::Copper,
    /// `VDU 23, 0, &C1`: modes 0-3 are VDP 1.03's.
    legacy_modes: bool,
    /// Text cursor, viewports and colours.
    text: TextContext,
    /// Graphics coordinates, points and plotting modes.
    graphics: GraphicsContext,
    /// Bitmaps plotted more than once, made up for the screen.
    plotted: sprites::Images,
    /// The system font, including redefined characters.
    font: Box<[Glyph; 256]>,
    /// Fonts made from buffers (`VDU 23, 0, &95`), by buffer ID.
    fonts: HashMap<u16, Font>,
    /// The last [`Font::serial`] given out.
    font_serial: u32,
    /// Saved contexts and the other context stacks (`VDU 23, 0, &C8`).
    contexts: context::Contexts,
    /// Whether output is paused (paged mode, Ctrl held).
    processor_state: ProcessorState,
    /// When the last VDPSerial byte arrived, and whether the paged mode
    /// count has restarted since the VDP went idle.
    last_input: Instant,
    idle_reset_done: bool,
    /// Text cursor flash state.
    cursor_flash: CursorFlash,
    /// Cleared by VDU 21, set by VDU 6.
    commands_enabled: bool,
    /// VDU 2 / VDU 3: copy printed characters to DBGSerial.
    printer_on: bool,
    /// `VDU 23, 0, &FE`: VDU bytes are echoed to DBGSerial, and DBGSerial
    /// input is typed as keys.
    console_mode: bool,
    /// Console mode's ZDI debugger.
    zdi: zdi::Zdi,
    /// `VDU 23, 0, &A1, 0`: the firmware updater is unlocked.
    updater_unlocked: bool,
    /// VDU bytes from [`RustyVdp::write_vdu`] still to be processed.
    injected: input::Injected,
    /// Echo mode (VDP variable `&0110`).
    echo: echo::Echo,
    /// Keyboard decoding state.
    keyboard: Keyboard,
    /// Key events and mouse reports that arrived while reading a
    /// command's arguments.
    pending_input: VecDeque<Input>,
    /// The keycode of the last key to go down (agon-vdp's `_keycode`),
    /// repeated in the packet for its release.
    last_keycode: u8,
    /// `VDU 23, 0, &98`: whether control keys act on the VDP directly.
    control_keys: bool,
    /// Typematic repeat delay and rate in ms.
    kb_repeat: (u16, u16),
    /// The sound system, shared with the platform's audio output.
    audio: AudioSource,
    /// Data stored by `VDU 23, 0, &A0`.
    buffers: Buffers,
    /// Bitmaps made from buffers, by buffer ID.
    bitmaps: buffers::IdMap<bitmaps::Bitmap>,
    /// Sprites (`VDU 23, 27`).
    sprites: sprites::Sprites,
    /// The tile engine (`VDU 23, 0, &C2`).
    layers: layers::Layers,
    /// The mouse, its cursor and position.
    mouse: mouse::Mouse,
    /// The buffer being run as VDU commands (agon-vdp's stream processor
    /// `id`), or [`ALL_BUFFERS`] at the top level.
    buffer_id: u16,
    /// Reading the buffer being run: VDU commands come from here, not
    /// VDPSerial.
    input: Option<BufferStream>,
    /// The callers of the buffer calls running, one inside the other.
    call_stack: Vec<vdu_buffered::CallFrame>,
    /// Whether [`RustyVdp::run_calls`] is running buffers.
    running_calls: bool,
    /// How many callbacks are running, one inside the other.
    callback_depth: u8,
    /// Where VDP packets go.
    output: Output,
    /// Where "set output 0" sends them.
    original_output: Output,
    /// VDP variables set by `VDU 23, 0, &F8`.
    variables: buffers::IdMap<u16>,
    /// The real-time clock.
    rtc: rtc::Rtc,
    /// The frame (as [`VideoFrame::count`]) the vsync callbacks were last
    /// called for; `None` while there are none.
    vsync_frame: Option<u32>,
    /// Terminal mode (`VDU 23, 0, &FF`).
    terminal_state: vdu_terminal::TerminalState,
    /// The terminal, while enabled or suspended. Boxed: the firmware's
    /// main task, which holds the VDP, has a small stack.
    terminal: Option<Box<terminal::Terminal>>,
    /// When the terminal's cursor and blinking text are next due.
    terminal_next_blink: Instant,
    /// FabGL's drawing state, which in agon-vdp the terminal shares with
    /// VDU text (see `vdu_terminal.rs`).
    fabgl_canvas: terminal::FabCanvas,
    /// Mode 7's page, made the first time mode 7 is used. Boxed, as the
    /// terminal.
    teletext: Option<Box<teletext::Teletext>>,
    /// Mode 7 is on (agon-vdp's `ttxtMode`).
    ttxt_mode: bool,
    /// Packets to MOS waiting to be sent.
    events: Vec<events::Event>,
    /// The keyboard layout's MOS region number (agon-vdp's `kbRegion`).
    kb_region: u8,
    /// The frame counter (VDU variables `&20`-`&21`), less the current
    /// [`VideoFrame::count`].
    frame_offset: u32,
    /// For HALs without [`Hal::video_frame`]: frame `timed_frame` started
    /// at `timed_frame_start`.
    timed_frame: u32,
    timed_frame_start: Instant,
}

/// Where VDP packets go (agon-vdp's output stream).
#[derive(Clone, Debug)]
enum Output {
    /// To MOS, over VDPSerial.
    Serial,
    /// Nowhere.
    Discard,
    /// Into a buffer made by "create".
    Buffer(Block),
}

impl<H: Hal> RustyVdp<H> {
    /// Create a VDP, initialising the platform hardware.
    pub fn new() -> Self {
        Self::with_hal(H::new())
    }

    /// Create a VDP on an already initialised HAL.
    pub fn with_hal(hal: H) -> Self {
        let rtc = rtc::Rtc::new(hal.uptime(), hal.wall_clock());

        Self {
            hal,
            initialised: false,
            mode: STARTUP_MODE,
            frame_duration: paged::frame_duration(&STARTUP_MODE),
            palette: Palette::new(STARTUP_MODE.info.colours),
            copper: copper::Copper::default(),
            legacy_modes: false,
            text: TextContext::new(
                STARTUP_MODE.info.width,
                STARTUP_MODE.info.height,
                STARTUP_MODE.info.colours,
            ),
            graphics: GraphicsContext::new(STARTUP_MODE.info.width, STARTUP_MODE.info.height),
            plotted: sprites::Images::default(),
            font: Box::new(AGON_FONT),
            fonts: HashMap::new(),
            font_serial: 0,
            contexts: context::Contexts::default(),
            processor_state: ProcessorState::Active,
            last_input: Instant::now(),
            idle_reset_done: true,
            cursor_flash: CursorFlash::new(),
            commands_enabled: true,
            printer_on: false,
            console_mode: false,
            zdi: zdi::Zdi::default(),
            updater_unlocked: false,
            injected: input::Injected::default(),
            echo: echo::Echo::default(),
            keyboard: Keyboard::new(),
            pending_input: VecDeque::new(),
            last_keycode: 0,
            control_keys: true,
            kb_repeat: {
                let d = KeyboardState::default();
                (d.delay_ms, d.rate_ms)
            },
            audio: AudioSource::new(),
            buffers: Buffers::default(),
            bitmaps: Default::default(),
            sprites: sprites::Sprites::default(),
            layers: layers::Layers::default(),
            mouse: mouse::Mouse::default(),
            buffer_id: ALL_BUFFERS,
            input: None,
            call_stack: Vec::new(),
            running_calls: false,
            callback_depth: 0,
            output: Output::Serial,
            original_output: Output::Serial,
            variables: Default::default(),
            rtc,
            vsync_frame: None,
            terminal_state: vdu_terminal::TerminalState::Disabled,
            terminal: None,
            terminal_next_blink: Instant::now(),
            fabgl_canvas: terminal::FabCanvas::default(),
            teletext: None,
            ttxt_mode: false,
            events: Vec::new(),
            kb_region: 0,
            frame_offset: 0,
            timed_frame: 0,
            timed_frame_start: Instant::now(),
        }
    }

    /// The sound system's output, for the platform to pull samples from.
    pub fn audio_source(&self) -> AudioSource {
        self.audio.clone()
    }

    /// Take the VDP apart, leaving its HAL: to start a new VDP on it with
    /// [`RustyVdp::with_hal`], as from power-on.
    pub fn into_hal(self) -> H {
        self.hal
    }

    /// Access the underlying HAL.
    pub fn hal(&mut self) -> &mut H {
        &mut self.hal
    }

    /// Whether MOS has completed the general poll handshake.
    pub fn is_initialised(&self) -> bool {
        self.initialised
    }

    /// Write formatted text to DBGSerial.
    ///
    /// Usually called through the [`debug_log!`] macro.
    pub fn debug_log(&mut self, args: fmt::Arguments<'_>) {
        match args.as_str() {
            Some(s) => self.hal.dbg_serial_write(s.as_bytes()),
            None => self.hal.dbg_serial_write(args.to_string().as_bytes()),
        }
    }

    /// The current screen mode.
    pub fn mode(&self) -> &VideoMode {
        &self.mode
    }

    /// The text cursor, viewports and colours.
    pub fn text(&self) -> &TextContext {
        &self.text
    }

    /// Run the VDP: [`boot`](Self::boot), then [`serve`](Self::serve).
    pub fn run(&mut self) -> ! {
        self.boot();
        self.serve()
    }

    /// Start up: set the keyboard's repeat rate and LEDs, set
    /// [`STARTUP_MODE`], clear the screen and print the [`boot_banner`]
    /// (agon-vdp's `boot_screen`).
    pub fn boot(&mut self) {
        self.boot_in_mode(STARTUP_MODE);
    }

    /// [`RustyVdp::boot`], in `mode` instead of [`STARTUP_MODE`].
    pub fn boot_in_mode(&mut self, mode: VideoMode) {
        self.hal.audio_start(self.audio.clone());
        self.update_keyboard_state();

        if let Err(e) = self.set_mode(mode) {
            debug_log!(self, "boot: cannot set startup mode: {:?}\n\r", e);
        }

        let (w, h) = (self.mode.info.width, self.mode.info.height);
        self.reset_mouse_positioner(w, h);

        self.write_vdu(boot_banner().as_bytes());
    }

    /// Wait for MOS, then process VDPSerial forever.
    pub fn serve(&mut self) -> ! {
        self.wait_ez80();
        loop {
            self.process_next();
        }
    }

    /// Switch screen mode and clear the screen. The palette and text context
    /// are reset; in a double-buffered mode, both buffers are cleared.
    pub fn set_mode(&mut self, mode: VideoMode) -> Result<(), VideoError> {
        // What sprites saved belongs to the old screen.
        self.hide_sprites();
        self.free_spare_sprite_memory();
        self.hal.video_set_mode(&mode)?;

        self.restart_frame_timing();
        self.mode = mode;
        self.frame_duration = paged::frame_duration(&mode);

        // FabGL's paint state starts again (`resetPaintState`), then
        // agon-vdp's text overwrites.
        self.fabgl_canvas = terminal::FabCanvas::default();

        self.palette = Palette::new(mode.info.colours);
        self.start_teletext(&mode);
        self.reset_copper();
        self.update_hardware_palette();

        self.reset_all_contexts();
        self.reset_context();

        self.clear_screen();
        if mode.double_buffered {
            self.hal.video_swap_buffers();
            self.clear_screen();
        }

        self.resend_hw_sprites();
        Ok(())
    }

    /// The colour logical colour `index` shows (wrapped to the mode's
    /// colours).
    pub fn logical_colour(&self, index: u8) -> Rgb222 {
        self.palette.colour(index)
    }

    /// The palette.
    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    /// Fill a rectangle with logical colour `index`, clipped to the screen.
    pub fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, index: u8) {
        let (width, height) = (self.mode.info.width, self.mode.info.height);
        if let Some((x, y, w, h)) = video::clip_rect(width, height, x, y, w, h) {
            let pixel = self.palette.pixel(self.logical_colour(index));
            self.hide_sprites();
            self.hal.video_fill_rect(x, y, w, h, pixel);
        }
    }

    /// Clear the whole screen to logical colour 0.
    pub fn clear_screen(&mut self) {
        self.fill_rect(0, 0, self.mode.info.width, self.mode.info.height, 0);
    }

    /// Draw the test pattern (see [`video::test_pattern_pixel`]).
    pub fn draw_test_pattern(&mut self) {
        let (width, height) = (self.mode.info.width, self.mode.info.height);
        for (x, y, w, h, index) in video::test_pattern_rects(width, height) {
            self.fill_rect(x, y, w, h, index);
        }
    }

    /// Wait for MOS to complete the general poll handshake (`VDU 23, 0, &80,
    /// <byte>`, answered by a GP packet), then send it the screen mode
    /// information. Only `VDU 23` commands are acted on until then.
    pub fn wait_ez80(&mut self) {
        if self.hal.reset_by_software() {
            // Only happens after flashing, so MOS is already running.
            self.initialised = true;
        } else {
            while !self.initialised {
                // Keys typed meanwhile are kept until MOS is there.
                if self.read_serial(COMMS_TIMEOUT) == Some(VDU_SYS) {
                    self.vdu_sys();
                }
            }
        }

        self.send_mode_information();
    }

    /// Process the next VDU command from VDPSerial, if one arrives within
    /// [`COMMS_TIMEOUT`]; otherwise keep the text cursor flashing.
    ///
    /// The cursor is taken off the screen while commands are processed and
    /// put back once VDPSerial has been idle for a moment.
    #[inline(never)]
    pub fn process_next(&mut self) {
        // In terminal mode the terminal takes the input instead.
        if self.process_terminal() {
            return;
        }

        // Mouse and keyboard packets asked for by the last command.
        self.process_event_queue();

        // Keys typed on DBGSerial in console mode, as agon-vdp's
        // `handleKeyboardAndMouse`.
        if self.console_mode {
            while self.poll_console() {}
        }

        if !self.processor_active() {
            self.process_paused();
            return;
        }

        if let Some(input) = self.pending_input.pop_front() {
            self.handle_user_input(input);
            return;
        }

        // A byte peeked at (and so already read) comes first.
        if let Some(c) = self.injected.pop_front() {
            self.vdu_command(c);
            return;
        }

        let now = Instant::now();
        let mut timeout = COMMS_TIMEOUT;

        if let Some(t) = self.cursor_deadline(now) {
            timeout = timeout.min(t);
        }

        if self.cursor_flash.drawn.is_none() {
            timeout = timeout.min(CURSOR_IDLE);
        }

        let vsync = self.vsync_deadline();
        self.hal.set_precise_timeouts(vsync.is_some());
        if let Some(t) = vsync {
            timeout = timeout.min(t);
        }

        if self.console_mode {
            timeout = timeout.min(CONSOLE_POLL);
        }

        if let Some(t) = self.idle_deadline(now) {
            timeout = timeout.min(t);
        }

        // A suspended terminal's cursor goes on blinking.
        if let Some(t) = self.terminal_deadline(now) {
            timeout = timeout.min(t);
        }

        // A byte already read comes back at once: `now` will do for when
        // it arrived, and saves reading the clock again (about 2us).
        let ready = self.hal.serial_ready();
        match self.hal.read_input(timeout) {
            Some(Input::Serial(c)) => {
                self.last_input = if ready { now } else { Instant::now() };
                self.idle_reset_done = false;
                self.hide_cursor();
                self.vdu_command(c);
                self.process_event_queue();

                // Sprites come back once a frame while drawing goes on.
                self.show_sprites_after_frame();
            }
            Some(input @ (Input::Key(_) | Input::Mouse(_))) => self.handle_user_input(input),
            None => {
                // Output sent to a buffer at the top level goes back to MOS
                // once it is quiet.
                self.output = self.original_output.clone();

                let now = Instant::now();
                self.idle(now);
                self.show_sprites();
                self.update_cursor(now);
            }
        }
    }

    /// Call the vsync callbacks if a frame has started since the last
    /// call (once, however many have), and return how long until the next
    /// frame starts (`None` if there are no vsync callbacks).
    pub(crate) fn vsync_deadline(&mut self) -> Option<Duration> {
        if self.buffers.callbacks(CALLBACK_VSYNC).is_empty() {
            self.vsync_frame = None;
            return None;
        }

        let frame = self.current_frame().count;
        // A first callback waits for the next frame, as in agon-vdp.
        if self.vsync_frame.replace(frame).is_some_and(|f| f != frame) {
            self.call_callbacks(CALLBACK_VSYNC);
        }

        Some(self.time_to_frame(frame.wrapping_add(1)))
    }

    /// Read the next VDPSerial byte, waiting at most `timeout`. Key events
    /// arriving meanwhile are queued for [`RustyVdp::process_next`].
    fn read_serial(&mut self, timeout: Duration) -> Option<u8> {
        // Usually a byte is waiting, or nothing else comes first: no
        // need to read the clock (about 2us on the ESP32) for a deadline.
        // After a key or mouse event, the rest of the wait is timed from
        // then.
        match self.hal.read_input(timeout)? {
            Input::Serial(b) => return Some(b),
            input => self.pending_input.push_back(input),
        }

        if timeout.is_zero() {
            return None;
        }

        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.hal.read_input(left)? {
                Input::Serial(b) => return Some(b),
                input => self.pending_input.push_back(input),
            }

            if left.is_zero() {
                return None;
            }
        }
    }

    /// Feed VDU bytes through the command processor as if they came from
    /// MOS. Arguments missing from `data` are read from VDPSerial.
    pub fn write_vdu(&mut self, data: &[u8]) {
        self.hide_cursor();
        self.injected.push(data);
        while let Some(c) = self.injected.pop_front() {
            self.vdu_command(c);
        }

        self.process_event_queue();
        self.show_sprites();
    }

    /// Start a VDU command (from MOS or a buffer): the last one is echoed
    /// first.
    #[inline(never)]
    pub(crate) fn vdu_command(&mut self, c: u8) {
        self.flush_echo();
        self.push_echo(c);
        self.vdu(c);
    }

    /// Read a byte of a VDU command's arguments, with the usual timeout.
    /// While a buffer is run, they come from it, and there is no waiting.
    /// One that times out is echoed as `&FF`, as agon-vdp.
    fn read_byte_t(&mut self) -> Option<u8> {
        let b = self.read_arg_t();
        self.push_echo(b.unwrap_or(0xFF));
        b
    }

    /// The next `N` bytes of a VDU command's arguments, if they can all be
    /// taken at once: this is quicker than one by one. Otherwise `None`, and
    /// none are taken.
    #[inline]
    fn take_args<const N: usize>(&mut self) -> Option<[u8; N]> {
        if self.input.is_some() {
            return None;
        }

        let args = if self.injected.is_empty() {
            self.hal.serial_take()?
        } else {
            self.injected.take()?
        };

        self.push_echo_slice(&args);
        Some(args)
    }

    /// The next `N` bytes of a VDU command's arguments; `None` as soon as
    /// one times out.
    #[inline]
    fn read_args<const N: usize>(&mut self) -> Option<[u8; N]> {
        if let Some(args) = self.take_args() {
            return Some(args);
        }

        self.wait_for_args()
    }

    /// [`Self::read_args`], when they are not all there yet.
    #[inline(never)]
    fn wait_for_args<const N: usize>(&mut self) -> Option<[u8; N]> {
        let mut args = [0; N];
        for a in &mut args {
            *a = self.read_byte_t()?;
        }

        Some(args)
    }

    /// [`Self::read_byte_t`] without the echo.
    fn read_arg_t(&mut self) -> Option<u8> {
        if let Some(stream) = &mut self.input {
            return stream.read();
        }

        if let Some(b) = self.injected.pop_front() {
            return Some(b);
        }

        self.read_serial(COMMS_TIMEOUT)
    }

    /// Fill `buf` with VDU command arguments, as [`Self::read_byte_t`]
    /// would one at a time (each timeout retried once), taking whatever
    /// VDPSerial already holds in bulk. Returns how many bytes were left
    /// unread when it timed out (0 on success).
    pub(crate) fn read_bytes_t(&mut self, buf: &mut [u8]) -> usize {
        let mut filled = 0;
        while filled < buf.len() {
            if self.input.is_none() && self.injected.is_empty() {
                let n = self.hal.vdp_serial_read_ready(&mut buf[filled..]);
                if n > 0 {
                    filled += n;
                    continue;
                }
            }

            match self.read_arg_t().or_else(|| self.read_arg_t()) {
                Some(b) => {
                    buf[filled] = b;
                    filled += 1;
                }
                None => break,
            }
        }

        self.push_echo_slice(&buf[..filled]);
        buf.len() - filled
    }

    /// The next VDU byte, without taking it, waiting at most `timeout`
    /// for one from MOS.
    pub(crate) fn peek_byte_t(&mut self, timeout: Duration) -> Option<u8> {
        if let Some(stream) = &mut self.input {
            let here = stream.tell();
            let b = stream.read();
            stream.seek(here);
            return b;
        }

        if let Some(&b) = self.injected.front() {
            return Some(b);
        }

        let b = self.read_serial(timeout)?;
        self.injected.push_front(b);
        Some(b)
    }

    /// `VDU 23, 0, &80, <byte>`: echo `<byte>` back to MOS in a GP packet.
    fn send_general_poll(&mut self) {
        let Some(b) = self.read_byte_t() else {
            //debug_log!(self, "sendGeneralPoll: Timeout\n\r");
            return;
        };

        self.set_vdp_variable(vdp_variables::VDPVAR_GENERALPOLL_BYTE, u16::from(b));
        self.send_packet(PACKET_GP, &[b]);
        self.initialised = true;
    }

    /// Send the current screen mode information to MOS. The size in
    /// characters is that of the text viewport.
    pub fn send_mode_information(&mut self) {
        let mut info = self.mode.info;
        (info.cols, info.rows) = self.with_active_cursor(|v| v.text.viewport_chars());
        let packet = info.to_packet();
        self.send_packet(PACKET_MODE, &packet);
    }

    /// Send a packet to MOS (or where output has been sent): `[code | 0x80,
    /// len, data...]`. Buffers can be called before and after; VDP
    /// variable `&0103` suppresses the packet.
    fn send_packet(&mut self, code: u8, data: &[u8]) {
        self.call_callbacks(CALLBACK_SENDING_VDPP | u16::from(code));
        self.write_packet(code, data);
    }

    /// [`RustyVdp::send_packet`] once the "sending" callbacks have run.
    fn write_packet(&mut self, code: u8, data: &[u8]) {
        if self.is_vdp_variable_set(vdp_variables::VDPVAR_VDPP_SUPPRESSNEXT) {
            self.clear_vdp_variable(vdp_variables::VDPVAR_VDPP_SUPPRESSNEXT);
            debug_log!(self, "send_packet: Skipping packet 0x{:02X}\n\r", code);
            return;
        }

        let len = u8::try_from(data.len()).expect("VDP packet too long");
        let mut packet = Vec::with_capacity(2 + data.len());
        packet.push(code | PACKET_FLAG);
        packet.push(len);
        packet.extend_from_slice(data);

        match &self.output {
            Output::Serial => self.hal.vdp_serial_write(&packet),
            Output::Discard => {}
            Output::Buffer(block) => {
                for &b in &packet {
                    block.write(b);
                }
            }
        }

        self.call_callbacks(CALLBACK_SENT_VDPP | u16::from(code));
    }
}

impl<H: Hal> Default for RustyVdp<H> {
    fn default() -> Self {
        Self::new()
    }
}

/// Lets `write!` target DBGSerial directly.
impl<H: Hal> fmt::Write for RustyVdp<H> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.hal.dbg_serial_write(s.as_bytes());
        Ok(())
    }
}

/// `printf`-style logging to DBGSerial, like agon-vdp's
/// `debug_log()`.
///
/// ```ignore
/// debug_log!(vdp, "mode {} selected\r\n", mode);
/// ```
#[macro_export]
macro_rules! debug_log {
    ($vdp:expr, $($arg:tt)*) => {
        $vdp.debug_log(::core::format_args!($($arg)*))
    };
}

/// [`debug_log!`] for audio and buffer commands: only with the `log-audio`
/// feature, as they are logged on every command.
#[macro_export]
macro_rules! audio_log {
    ($vdp:expr, $($arg:tt)*) => {
        if cfg!(feature = "log-audio") {
            $crate::debug_log!($vdp, $($arg)*)
        }
    };
}

/// [`debug_log!`] for colour, viewport, origin and plotting commands: only
/// with the `log-graphics` feature, as they are logged on every command.
#[macro_export]
macro_rules! graphics_log {
    ($vdp:expr, $($arg:tt)*) => {
        if cfg!(feature = "log-graphics") {
            $crate::debug_log!($vdp, $($arg)*)
        }
    };
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::keyboard::KeyEvent;
    use std::collections::VecDeque;

    /// The other end of DBGSerial (a YMODEM sender or receiver, say).
    pub(crate) trait DbgPeer {
        /// The VDP wrote `data`: what the peer sends back.
        fn received(&mut self, data: &[u8]) -> Vec<u8>;

        /// The VDP is waiting for DBGSerial input, with none there and
        /// none to come from MOS: what the peer sends, unprompted.
        fn idle(&mut self) -> Vec<u8> {
            Vec::new()
        }
    }

    /// What answers the VDP's ZDI transfers (see `Hal::zdi_transfer`).
    pub(crate) type ZdiPeer = Box<dyn FnMut(&[ZdiOp], &mut [u8])>;

    /// Scripted HAL: VDPSerial input is queued up front; all output is
    /// captured in memory, including in-memory framebuffers.
    #[derive(Default)]
    pub(crate) struct TestHal {
        pub(crate) dbg_serial: Vec<u8>,
        /// What [`Hal::debug_status`] reports.
        pub(crate) debug_status: Option<crate::debug_status::DebugStatus>,
        /// DBGSerial input.
        pub(crate) dbg_rx: VecDeque<u8>,
        pub(crate) vdp_rx: VecDeque<u8>,
        /// VDPSerial input that arrives once DBGSerial is first read (MOS
        /// answering hexload).
        pub(crate) vdp_rx_later: VecDeque<u8>,
        /// What is on the other end of DBGSerial, if it answers.
        pub(crate) dbg_peer: Option<Box<dyn DbgPeer>>,
        /// What answers ZDI transfers, if anything.
        pub(crate) zdi_peer: Option<ZdiPeer>,
        /// Firmware updates: whether there is an OTA partition, what was
        /// written to it, an error for writes, whether it was activated.
        pub(crate) ota_supported: bool,
        pub(crate) ota_written: Vec<u8>,
        pub(crate) ota_write_error: Option<i32>,
        pub(crate) ota_activated: bool,
        pub(crate) ota_switches: usize,
        pub(crate) restarts: usize,
        /// Key events, delivered before any queued VDPSerial input.
        pub(crate) keys: VecDeque<KeyEvent>,
        /// Mouse reports, delivered after key events.
        mouse_reports: VecDeque<mouse::MouseReport>,
        /// Whether a mouse answers, and what it was asked.
        mouse_present: bool,
        mouse_commands: Vec<MouseCommand>,
        pub(crate) vdp_tx: Vec<u8>,
        /// Each switch of VDPSerial's duplex mode, in order.
        pub(crate) full_duplex: Vec<bool>,
        pub(crate) keyboard_states: Vec<KeyboardState>,
        software_reset: bool,
        mode: Option<VideoMode>,
        fb_width: u16,
        fb_height: u16,
        /// Two if double buffered.
        buffers: Vec<Framebuffer>,
        /// Offer no packed rows ([`Hal::video_packed_row`]), only spans.
        pub(crate) spans_only: bool,
        /// Whether `serial_take` gives the bytes in `vdp_rx`.
        pub(crate) buffered: bool,
        /// The buffer drawn into; the other one (if any) is shown.
        drawing: usize,
        /// Calls to `video_move_rows`.
        pub(crate) row_moves: usize,
        hw_palette: Vec<Rgb222>,
        /// The copper's bands, as `(end row, palette)`; empty when there is
        /// one palette.
        bands: Vec<(u16, Vec<Rgb222>)>,
        hw_sprites: Vec<HwSprite>,
        swaps: usize,
        /// The frame on screen; `None` to leave the VDP to time them.
        pub(crate) frame: Option<VideoFrame>,
        pub(crate) precise_timeouts: bool,
        /// Fail to set modes this wide, as if out of memory.
        refuse_width: Option<u16>,
        audio_started: bool,
    }

    /// A framebuffer of packed pixels, as agon-hal's.
    #[derive(Clone, Default)]
    struct Framebuffer {
        width: usize,
        bpp: u8,
        /// Words in a row.
        stride: usize,
        words: Vec<u32>,
    }

    impl Framebuffer {
        fn new(width: u16, height: u16, bpp: u8) -> Self {
            let width = usize::from(width);
            let stride = (width * usize::from(bpp)).div_ceil(32);

            Framebuffer {
                width,
                bpp,
                stride,
                words: vec![0; stride * usize::from(height)],
            }
        }

        fn row(&mut self, y: u16) -> packed::Row<'_> {
            packed::Row {
                bpp: self.bpp,
                words: &mut self.words[usize::from(y) * self.stride..][..self.stride],
            }
        }

        fn get(&self, x: usize, y: usize) -> u8 {
            packed::pixel(&self.words[y * self.stride..], self.bpp, x)
        }

        /// Every pixel value.
        fn pixels(&self) -> impl Iterator<Item = u8> {
            let height = self.words.len() / self.stride;
            (0..height).flat_map(move |y| (0..self.width).map(move |x| self.get(x, y)))
        }
    }

    impl TestHal {
        /// The colour of a pixel value.
        fn colour(&self, p: u8) -> Rgb222 {
            if self.hw_palette.is_empty() {
                Rgb222::new(p)
            } else {
                self.hw_palette
                    .get(usize::from(p))
                    .copied()
                    .unwrap_or(Rgb222::BLACK)
            }
        }

        fn shown(&self) -> usize {
            (self.drawing + 1) % self.buffers.len()
        }

        /// The colour of pixel `(x, y)` in the buffer being drawn.
        pub(crate) fn pixel(&self, x: u16, y: u16) -> Rgb222 {
            self.colour(self.buffers[self.drawing].get(x.into(), y.into()))
        }

        /// Colours of the buffer being drawn.
        fn framebuffer(&self) -> Vec<Rgb222> {
            self.buffers[self.drawing]
                .pixels()
                .map(|p| self.colour(p))
                .collect()
        }

        /// Colours of the buffer on screen.
        fn shown_framebuffer(&self) -> Vec<Rgb222> {
            self.buffers[self.shown()]
                .pixels()
                .map(|p| self.colour(p))
                .collect()
        }

        /// The words of the buffer being drawn: quicker to compare than
        /// its pixels.
        fn words(&self) -> &[u32] {
            &self.buffers[self.drawing].words
        }

        /// Row `y` of the buffer being drawn.
        fn row(&mut self, y: u16) -> packed::Row<'_> {
            self.buffers[self.drawing].row(y)
        }
    }

    /// The buffer being drawn.
    pub(crate) struct TestRows<'a>(&'a mut Framebuffer);

    impl packed::Rows for TestRows<'_> {
        fn row(&mut self, y: usize) -> &mut [u32] {
            let start = y * self.0.stride;
            self.0
                .words
                .get_mut(start..start + self.0.stride)
                .unwrap_or_default()
        }
    }

    impl Hal for TestHal {
        type Rows<'a> = TestRows<'a>;

        fn video_rows(&mut self) -> Option<(u8, TestRows<'_>)> {
            let buffer = &mut self.buffers[self.drawing];
            (!self.spans_only).then_some((buffer.bpp, TestRows(buffer)))
        }

        fn new() -> Self {
            Self::default()
        }

        fn debug_status(&mut self) -> Option<crate::debug_status::DebugStatus> {
            self.debug_status.clone()
        }

        fn dbg_serial_write(&mut self, data: &[u8]) {
            self.dbg_serial.extend_from_slice(data);
            if let Some(peer) = &mut self.dbg_peer {
                self.dbg_rx.extend(peer.received(data));
            }
        }

        fn dbg_serial_read(&mut self, timeout: Duration) -> Option<u8> {
            self.vdp_rx.append(&mut self.vdp_rx_later);
            if self.dbg_rx.is_empty()
                && self.vdp_rx.is_empty()
                && let Some(peer) = &mut self.dbg_peer
            {
                self.dbg_rx.extend(peer.idle());
            }

            let b = self.dbg_rx.pop_front();
            if b.is_none() {
                // Timed loops (flushing DBGSerial) need not spin.
                std::thread::sleep(timeout.min(Duration::from_millis(1)));
            }

            b
        }

        fn firmware_begin(&mut self) -> Result<(), i32> {
            if !self.ota_supported {
                return Err(ESP_ERR_NOT_SUPPORTED);
            }

            self.ota_written.clear();
            Ok(())
        }

        fn firmware_write(&mut self, data: &[u8]) -> Result<(), i32> {
            match self.ota_write_error {
                Some(e) => Err(e),
                None => {
                    self.ota_written.extend_from_slice(data);
                    Ok(())
                }
            }
        }

        fn firmware_activate(&mut self) -> Result<(), i32> {
            self.ota_activated = true;
            Ok(())
        }

        fn firmware_switch(&mut self) -> Result<(), i32> {
            self.ota_switches += 1;
            Ok(())
        }

        fn restart(&mut self) {
            self.restarts += 1;
        }

        fn zdi_transfer(&mut self, ops: &[ZdiOp], data: &mut [u8]) {
            match &mut self.zdi_peer {
                Some(peer) => peer(ops, data),
                None => data.fill(0xFF),
            }
        }

        fn read_input(&mut self, timeout: Duration) -> Option<Input> {
            self.read_user_input(timeout)
                .or_else(|| self.vdp_rx.pop_front().map(Input::Serial))
        }

        fn serial_ready(&self) -> bool {
            self.buffered && !self.vdp_rx.is_empty()
        }

        fn serial_take<const N: usize>(&mut self) -> Option<[u8; N]> {
            if !self.buffered || self.vdp_rx.len() < N {
                return None;
            }

            Some(std::array::from_fn(|_| self.vdp_rx.pop_front().unwrap()))
        }

        fn serial_take_while(&mut self, bytes: &mut [u8], wanted: impl Fn(u8) -> bool) -> usize {
            // In small pieces, as they arrive on the Agon.
            let most = if self.buffered {
                bytes.len().min(self.vdp_rx.len() % 61)
            } else {
                0
            };

            let mut n = 0;
            while n < most && wanted(self.vdp_rx[0]) {
                bytes[n] = self.vdp_rx.pop_front().unwrap();
                n += 1;
            }

            n
        }

        fn vdp_serial_read_ready(&mut self, buf: &mut [u8]) -> usize {
            let n = buf.len().min(self.vdp_rx.len());
            for (dst, src) in buf.iter_mut().zip(self.vdp_rx.drain(..n)) {
                *dst = src;
            }

            n
        }

        fn read_user_input(&mut self, _timeout: Duration) -> Option<Input> {
            self.keys
                .pop_front()
                .map(Input::Key)
                .or_else(|| self.mouse_reports.pop_front().map(Input::Mouse))
        }

        fn mouse_command(&mut self, command: MouseCommand) -> bool {
            self.mouse_commands.push(command);
            self.mouse_present
        }

        fn keyboard_set_state(&mut self, state: &KeyboardState) {
            self.keyboard_states.push(*state);
        }

        fn vdp_serial_write(&mut self, data: &[u8]) {
            self.vdp_tx.extend_from_slice(data);
        }

        fn vdp_serial_set_full_duplex(&mut self, on: bool) {
            self.full_duplex.push(on);
        }

        fn reset_by_software(&self) -> bool {
            self.software_reset
        }

        fn video_set_mode(&mut self, mode: &VideoMode) -> Result<(), VideoError> {
            if self.refuse_width == Some(mode.modeline.h_visible) {
                return Err(VideoError::OutOfMemory);
            }

            self.mode = Some(*mode);
            self.fb_width = mode.modeline.h_visible;
            self.fb_height = mode.modeline.v_visible;

            let bpp = video::bits_per_pixel(mode.info.colours);
            let count = if mode.double_buffered { 2 } else { 1 };
            self.buffers = vec![Framebuffer::new(self.fb_width, self.fb_height, bpp); count];
            self.drawing = 0;

            self.hw_palette = if mode.info.colours < 64 {
                vec![Rgb222::BLACK; usize::from(mode.info.colours)]
            } else {
                Vec::new()
            };

            self.bands.clear();
            self.hw_sprites.clear();
            Ok(())
        }

        fn video_set_palette(&mut self, palette: &[Rgb222]) {
            assert_eq!(palette.len(), self.hw_palette.len(), "palette size");
            self.hw_palette = palette.to_vec();
            self.bands.clear();
        }

        fn video_set_palette_bands(&mut self, bands: &[PaletteBand]) {
            assert!(!bands.is_empty());
            for b in bands {
                assert_eq!(b.palette.len(), self.hw_palette.len(), "palette size");
            }

            self.bands = bands
                .iter()
                .map(|b| (b.end_row, b.palette.to_vec()))
                .collect();
        }

        fn video_set_hw_sprites(&mut self, sprites: &[HwSprite]) {
            self.hw_sprites = sprites.to_vec();
        }

        fn video_swap_buffers(&mut self) {
            self.swaps += 1;
            self.drawing = self.shown();
        }

        fn video_frame(&self) -> Option<VideoFrame> {
            self.frame
        }

        fn set_precise_timeouts(&mut self, on: bool) {
            self.precise_timeouts = on;
        }

        fn video_write_span(&mut self, x: u16, y: u16, pixels: &[u8]) {
            assert!(
                pixels
                    .iter()
                    .all(|&p| self.hw_palette.is_empty() || usize::from(p) < self.hw_palette.len()),
                "pixel value out of range"
            );

            if y >= self.fb_height {
                return;
            }

            let n = pixels.len().min(self.fb_width.saturating_sub(x).into());
            let row = self.row(y);
            packed::write(row.words, row.bpp, x.into(), &pixels[..n]);
        }

        fn video_packed_row(&mut self, y: u16) -> Option<packed::Row<'_>> {
            (y < self.fb_height && !self.spans_only).then(|| self.row(y))
        }

        fn video_read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]) {
            if y >= self.fb_height {
                return;
            }

            let n = pixels.len().min(self.fb_width.saturating_sub(x).into());
            let row = self.row(y);
            packed::read(row.words, row.bpp, x.into(), &mut pixels[..n]);
        }

        fn video_fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
            // Tests check the core only ever asks for on-screen rectangles.
            assert!(
                x + w <= self.fb_width && y + h <= self.fb_height,
                "unclipped rect"
            );

            for row in y..y + h {
                self.video_write_span(x, row, &vec![pixel; usize::from(w)]);
            }
        }

        fn video_xor_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
            assert!(
                x + w <= self.fb_width && y + h <= self.fb_height,
                "unclipped rect"
            );

            for y in y..y + h {
                let row = self.row(y);
                packed::xor(row.words, row.bpp, x.into(), (x + w).into(), pixel);
            }
        }

        fn audio_start(&mut self, _source: AudioSource) {
            self.audio_started = true;
        }

        fn video_move_rows(&mut self, sy: u16, h: u16, dy: u16, width: u16) {
            assert!(
                width == self.fb_width && sy.max(dy) + h <= self.fb_height,
                "unclipped row move"
            );
            self.row_moves += 1;

            // As agon-hal: rotate the span, leaving the uncovered rows
            // holding what the move covered.
            let buffer = &mut self.buffers[self.drawing];
            let w = buffer.stride;
            let (lo, hi) = (sy.min(dy), sy.max(dy) + h);
            let span = &mut buffer.words[usize::from(lo) * w..usize::from(hi) * w];
            let d = usize::from(sy.abs_diff(dy)) * w;

            if dy > sy {
                span.rotate_right(d);
            } else {
                span.rotate_left(d);
            }
        }

        fn video_copy_rect(&mut self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
            assert!(
                sx.max(dx) + w <= self.fb_width && sy.max(dy) + h <= self.fb_height,
                "unclipped copy"
            );

            let copy: Vec<Vec<u8>> = (sy..sy + h)
                .map(|y| {
                    let mut line = vec![0; usize::from(w)];
                    self.video_read_span(sx, y, &mut line);
                    line
                })
                .collect();

            for (i, line) in copy.iter().enumerate() {
                self.video_write_span(dx, dy + i as u16, line);
            }
        }
    }

    /// The text on screen, one string per character row, read back by
    /// matching each 8x8 cell against the Agon font: a pixel is "ink" if it
    /// differs from `bg`. Unrecognised cells read as `?`, blank ones as
    /// space; trailing spaces are trimmed.
    fn screen_text(hal: &TestHal, bg: Rgb222) -> Vec<String> {
        (0..hal.fb_height / 8)
            .map(|row| {
                let line: String = (0..hal.fb_width / 8)
                    .map(|col| {
                        let mut cell = [0u8; 8];
                        for (py, bits) in cell.iter_mut().enumerate() {
                            for px in 0..8 {
                                if hal.pixel(col * 8 + px, row * 8 + py as u16) != bg {
                                    *bits |= 0x80 >> px;
                                }
                            }
                        }

                        (0x20u8..0x7f)
                            .find(|&c| font::AGON_FONT[usize::from(c)] == cell)
                            .map_or('?', char::from)
                    })
                    .collect();
                line.trim_end().to_string()
            })
            .collect()
    }

    /// A booted VDP switched to mode 8 (320x240, 40x30 characters, 64
    /// colours), which most tests are written for, with a clear screen.
    pub(crate) fn booted_vdp(input: &[u8]) -> RustyVdp<TestHal> {
        let mut vdp = vdp_with_input(input);
        vdp.boot();
        vdp.set_mode(VideoMode::MODE_8).unwrap();
        vdp.write_vdu(&[12]);
        vdp
    }

    pub(crate) fn text(vdp: &mut RustyVdp<TestHal>) -> Vec<String> {
        screen_text(vdp.hal(), Rgb222::BLACK)
    }

    fn vdp_with_input(input: &[u8]) -> RustyVdp<TestHal> {
        RustyVdp::with_hal(TestHal {
            vdp_rx: input.iter().copied().collect(),
            ..TestHal::default()
        })
    }

    /// Mode 8 information packet: 320x240, 40x30 characters, 64 colours.
    const MODE_8_PACKET: [u8; 10] = [0x86, 8, 64, 1, 240, 0, 40, 30, 64, 8];

    /// Startup (mode 0) information packet: 640x480, 80x60 characters, 16
    /// colours.
    const MODE_0_PACKET: [u8; 10] = [0x86, 8, 128, 2, 224, 1, 80, 60, 16, 0];

    #[test]
    fn debug_log_reaches_dbg_serial() {
        let mut vdp: RustyVdp<TestHal> = RustyVdp::new();
        debug_log!(vdp, "plain\r\n");
        debug_log!(vdp, "value={} hex={:02x}\r\n", 42, 255);
        assert_eq!(vdp.hal().dbg_serial, b"plain\r\nvalue=42 hex=ff\r\n");
    }

    #[test]
    fn fmt_write_reaches_dbg_serial() {
        use std::fmt::Write;
        let mut vdp: RustyVdp<TestHal> = RustyVdp::new();
        let n = 1;
        write!(vdp, "a-{n}").unwrap();
        assert_eq!(vdp.hal().dbg_serial, b"a-1");
    }

    #[test]
    fn handshake_answers_general_poll_then_sends_mode() {
        // Noise before the poll is ignored, as in agon-vdp's wait_eZ80.
        let mut vdp = vdp_with_input(&[65, 66, 23, 0, 0x80, 1]);
        vdp.wait_ez80();
        assert!(vdp.is_initialised());

        let mut expected = vec![0x80, 1, 1];
        expected.extend_from_slice(&MODE_0_PACKET);
        assert_eq!(vdp.hal().vdp_tx, expected);
    }

    #[test]
    fn handshake_echoes_poll_byte() {
        let mut vdp = vdp_with_input(&[23, 0, 0x80, 0x5a]);
        vdp.wait_ez80();
        assert_eq!(vdp.hal().vdp_tx[..3], [0x80, 1, 0x5a]);
    }

    #[test]
    fn handshake_skipped_after_software_reset() {
        let mut vdp = vdp_with_input(&[]);
        vdp.hal().software_reset = true;
        vdp.wait_ez80();
        assert!(vdp.is_initialised());
        assert_eq!(vdp.hal().vdp_tx, MODE_0_PACKET);
    }

    #[test]
    fn general_poll_answered_after_handshake() {
        let mut vdp = vdp_with_input(&[23, 0, 0x80, 1, 23, 0, 0x80, 7]);
        vdp.wait_ez80();
        vdp.hal().vdp_tx.clear();

        vdp.process_next();
        assert_eq!(vdp.hal().vdp_tx, [0x80, 1, 7]);
    }

    #[test]
    fn other_vdu_sys_commands_send_nothing() {
        let mut vdp = vdp_with_input(&[23, 1, 0, 23, 0, 0x0a, 5]);
        for _ in 0..4 {
            vdp.process_next();
        }

        assert!(vdp.hal().vdp_tx.is_empty());
        assert!(!vdp.is_initialised());
    }

    /// Bitmaps, sprites, tiles and floods are drawn straight into packed
    /// rows if the HAL has them, and through spans if not: to the same
    /// effect, sprite images made up in advance included.
    #[test]
    fn packed_rows_and_spans_draw_the_same() {
        let w = |n: i16| n.to_le_bytes();
        let at = |cmd: &[u8], x: i16, y: i16| [cmd, &w(x), &w(y)].concat();

        for mode in [8, 9, 10, 11] {
            // Two steps at a time, to compare as sprites come and go.
            let mut steps: Vec<Vec<u8>> = vec![vec![22, mode, 23, 0, 0xC0, 0]];

            // Stripes and boxes to draw over and flood round.
            let mut v = Vec::new();
            for i in 0..20i16 {
                v.extend([18, 0, (i * 3 + 1) as u8]);
                v.extend(at(&[25, 4], i * 17, i * 5));
                v.extend(at(&[25, 101], i * 13 + 40, i * 11 + 9));
            }
            steps.push(v);

            // Bitmaps 1 (RGBA8888, 13x11) and 2 (RGBA2222, 21x9), each
            // with transparent pixels.
            let mut v = vec![23, 27, 0, 1, 23, 27, 1, 13, 0, 11, 0];
            for i in 0..13 * 11u32 {
                let a = if i % 7 == 3 { 0 } else { 255 };
                v.extend([(i * 5) as u8, (i * 11) as u8, (i * 29) as u8, a]);
            }
            v.extend([23, 0, 0xA0, 2, 0xFA, 0, 189, 0]);
            v.extend((0..189u32).map(|i| if i % 11 < 3 { 5 } else { (i * 31) as u8 | 0x40 }));
            v.extend([23, 27, 0, 2, 23, 27, 0x21, 21, 0, 9, 0, 1]);
            for n in [1, 2] {
                v.extend([23, 27, 0, n]);
                for (x, y) in [
                    (3, 5),
                    (100, 50),
                    (-6, 100),
                    (311, 120),
                    (50, -4),
                    (77, 235),
                ] {
                    v.extend(at(&[23, 27, 3], x + i16::from(n), y));
                }
            }
            steps.push(v);

            // Sprites, overlapping, off the edges, one in XOR; moved a
            // pixel at a time, drawn under, and recoloured.
            let mut v = Vec::new();
            for n in 0..6 {
                v.extend([23, 27, 4, n, 23, 27, 5, 23, 27, 6, 1 + n % 2, 23, 27, 11]);
                v.extend([23, 27, 18, if n == 4 { 3 } else { 0 }]);
                v.extend(at(&[23, 27, 13], 60 * i16::from(n) + 7, 30));
            }
            v.extend([23, 27, 7, 6]);
            steps.push(v);
            for i in 0..9i16 {
                let mut v = vec![23, 27, 4, (i % 6) as u8];
                v.extend(at(&[23, 27, 13], 60 * i - 5, 28 + i));
                v.extend([23, 27, 4, 1]);
                v.extend(at(&[23, 27, 14], 1, 0));
                v.extend([23, 27, 15]);
                if i == 4 {
                    v.extend(at(&[25, 69], 63, 33));
                    v.extend([19, 1, 255, 0, 255, 0]);
                }
                if i == 6 {
                    // Reverse bitmap 1's bytes in place.
                    v.extend([23, 0, 0xA0, 1, 0xFA, 24, 0]);
                }
                steps.push(v);
            }
            steps.push(vec![23, 27, 17]);

            // Floods: over the background, over what that filled, and up to
            // a colour; then lines.
            for (k, fg, bg) in [(133, 5, 0), (133, 2, 5), (141, 7, 0)] {
                let colours = [18, 0, fg, 18, 0, bg | 128];
                steps.push([&colours[..], &at(&[25, k], 300, 10)].concat());
            }
            let mut v = vec![18, 0, 2, 18, 0, 7 | 128];
            for (k, x, y) in [(77, 300, 12), (93, 30, 30), (109, 200, 41), (125, 9, 57)] {
                v.extend(at(&[25, k], x, y));
            }
            steps.push(v);

            // Tiles, and a layer scrolled by pixels, in a viewport too.
            let mut v = vec![23, 0, 0xF8, 0, 3, 1, 0, 23, 0, 0xC2, 0, 0, 0, 0, 0];
            v.extend([23, 0, 0xC2, 1, 0, 1]);
            v.extend((0..64u8).map(|i| if i % 9 == 4 { 0 } else { i | 0xC0 }));
            v.extend([23, 0, 0xC2, 6, 0, 1, 0, 9, 9, 3, 2, 1]);
            v.extend([23, 0, 0xC2, 0x10, 0, 0, 0, 0, 23, 0, 0xC2, 0x18, 0, 2, 0, 0]);
            for i in 0..=255u8 {
                v.extend([23, 0, 0xC2, 0x11, 0, i % 32, i / 8, i % 2, i % 4]);
            }
            steps.push(v);
            for (ox, oy) in [(0, 0), (3, 5), (4, 0), (7, 7)] {
                steps.push(vec![
                    23, 0, 0xC2, 0x1A, 0, 30, 1, ox, oy, 23, 0, 0xC2, 0x1E, 0,
                ]);
            }
            let mut v = [&[24][..], &w(33), &w(200), &w(290), &w(17)].concat();
            v.extend([16, 23, 0, 0xC2, 0x1D, 0]);
            steps.push(v);

            let mut packed = booted_vdp(&[]);
            let mut spans = booted_vdp(&[]);
            spans.hal().spans_only = true;
            let mut last = Vec::new();

            for (i, step) in steps.iter().enumerate() {
                packed.write_vdu(step);
                spans.write_vdu(step);

                let screen = packed.hal().framebuffer();
                assert!(screen == spans.hal().framebuffer(), "mode {mode}, step {i}");
                assert!(screen != last, "mode {mode}, step {i} drew nothing");
                last = screen;
            }
        }
    }

    #[test]
    fn text_draws_the_same_together_and_one_by_one() {
        // Each mode by itself, so that they are done at the same time.
        std::thread::scope(|s| {
            for mode in [8, 9, 10, 11] {
                s.spawn(move || text_together_and_one_by_one(mode));
            }
        });
    }

    fn text_together_and_one_by_one(mode: u8) {
        let mut seed = 7u32;
        let mut random = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 12) % n
        };
        let mut viewport = |v: u8| -> Vec<u8> {
            let (x, y) = (random(20) as u16, random(15) as u16);
            let (r, b) = (x + 1 + random(290) as u16, y + 1 + random(220) as u16);
            if v == 28 {
                [28, x / 8, b / 8, r / 8, y / 8].map(|n| n as u8).to_vec()
            } else {
                let corners = [x, 239 - b, r, 239 - y].map(u16::to_le_bytes);
                [&[24][..], &corners.concat()].concat()
            }
        };
        let viewports: Vec<Vec<u8>> = (0..12).map(|i| viewport([28, 24][i % 2])).collect();

        let (mut together, mut single) = (booted_vdp(&[]), booted_vdp(&[]));
        let mut both = |bytes: &[u8]| both_write(&mut together, &mut single, bytes);

        both(&[22, mode, 23, 0, 0xC0, 0]);
        // A character shown as a bitmap, and one redefined.
        both(&[23, 27, 0, 3, 23, 27, 2, 8, 0, 8, 0, 255, 0, 170, 255]);
        both(&[23, 0, 0x92, b'q', 3, 0xFA]);
        both(&[23, b'z', 1, 2, 4, 8, 16, 32, 64, 255]);

        for i in 0..200 {
            let mut v = match i % 9 {
                0 => viewports[random(12) as usize].clone(),
                1 => vec![4 + random(2) as u8],
                2 => vec![
                    23,
                    16,
                    [0, 0, 1, 2, 4, 8, 16, 32, 64][random(9) as usize],
                    0,
                ],
                3 => vec![26],
                _ => vec![],
            };
            v.extend([17, random(64) as u8, 17, 128 + random(64) as u8]);
            v.extend([18, random(8) as u8, random(64) as u8]);
            if random(3) > 0 {
                v.extend([31, random(42) as u8, random(32) as u8]);
            }

            let (x, y) = (random(330) as i16, random(250) as i16);
            v.extend([25, 4]);
            v.extend([x.to_le_bytes(), y.to_le_bytes()].concat());
            both_write(&mut together, &mut single, &v);

            // Styles a suspended terminal may leave set.
            let glyph = terminal::GlyphOptions {
                bold: i % 10 == 3,
                italic: i % 10 == 5,
                underline: i % 10 == 7,
                ..Default::default()
            };
            together.fabgl_canvas.glyph = glyph;
            single.fabgl_canvas.glyph = glyph;

            let n = 1 + random(50);
            let text: Vec<u8> = (0..n)
                .map(|_| match random(20) {
                    0 => b'q',
                    1 => b'z',
                    2 => 0x80 + random(128) as u8,
                    _ => b' ' + random(95) as u8,
                })
                .collect();

            together.write_vdu(&text);
            for &c in &text {
                single.vdu_peek(c, false);
            }
            single.show_sprites();

            assert!(
                together.hal().words() == single.hal().words(),
                "mode {mode}, text {i}"
            );
            assert_eq!(together.text.cursor, single.text.cursor);
            assert_eq!(together.graphics.p1, single.graphics.p1);
        }
    }

    fn both_write(a: &mut RustyVdp<TestHal>, b: &mut RustyVdp<TestHal>, bytes: &[u8]) {
        a.write_vdu(bytes);
        b.write_vdu(bytes);
    }

    #[test]
    fn bitmaps_plotted_again_are_the_same() {
        let plot = |x: i16, y: i16| {
            let (x, y) = (x.to_le_bytes(), y.to_le_bytes());
            [25, 0xED, x[0], x[1], y[0], y[1]]
        };

        for mode in [8, 9, 10, 11] {
            let (mut cached, mut fresh) = (booted_vdp(&[]), booted_vdp(&[]));
            let mut setup = vec![22, mode, 23, 0, 0xC0, 0];
            for id in 0..11u8 {
                setup.extend([23, 27, 0, id, 23, 27, 1, 9 + id, 0, 8, 0]);
                for i in 0..(9 + u32::from(id)) * 8 {
                    let a = if i % 5 == 3 { 0 } else { 255 };
                    let n = i + u32::from(id);
                    setup.extend([(n * 5) as u8, (n * 11) as u8, (n * 29) as u8, a]);
                }
            }
            both_write(&mut cached, &mut fresh, &setup);

            for i in 0..300i16 {
                let id = (i / 3 * 7 % 11) as u8;
                let mut v = vec![23, 27, 0, id];
                v.extend(plot(i * 37 % 330 - 5, i * 53 % 250 - 5));
                if i % 50 == 20 {
                    // Other colours, and another picture.
                    v.extend([19, (i / 50) as u8 + 1, (i % 64) as u8]);
                    v.extend([0, 0, 0, 23, 0, 0xA0, id, 0xFA, 24, 0]);
                }

                fresh.plotted = Default::default();
                both_write(&mut cached, &mut fresh, &v);
                assert!(
                    cached.hal().words() == fresh.hal().words(),
                    "mode {mode}, plot {i}"
                );
            }
        }
    }

    #[test]
    fn boot_sets_mode_0_clears_and_prints_banner() {
        let mut vdp: RustyVdp<TestHal> = RustyVdp::new();
        vdp.hal().video_set_mode(&VideoMode::MODE_0).unwrap();
        vdp.hal().buffers[0].words.fill(0x0f0f_0f0f);
        vdp.boot();

        assert_eq!(vdp.hal().mode, Some(VideoMode::MODE_0));
        assert_eq!(vdp.mode().info.mode, 0);
        assert_eq!(vdp.hal().framebuffer().len(), 640 * 480);

        let text = text(&mut vdp);
        assert_eq!(text[0], boot_banner().trim_end());
        assert!(text[1..].iter().all(|l| l.is_empty()));

        // Below the banner, everything is black.
        assert!(
            vdp.hal().framebuffer()[640 * 8..]
                .iter()
                .all(|&p| p == Rgb222::BLACK)
        );

        assert_eq!(vdp.text().cursor, (0, 8));
    }

    #[test]
    fn characters_drawn_in_agon_font_and_text_colours() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(b"Hi");
        // 'H' = 0x66,0x66,0x66,0x7e,...: pixel (1,0) is ink, (0,0) paper.
        assert_eq!(vdp.hal().pixel(1, 0), Rgb222::WHITE);
        assert_eq!(vdp.hal().pixel(0, 0), Rgb222::BLACK);

        // Logical 1 (dark red) on logical 132 - 128 = 4 (dark blue).
        vdp.write_vdu(&[17, 1, 17, 132, 30, b'H']);
        assert_eq!(vdp.hal().pixel(1, 0), Rgb222::new(0x20));
        assert_eq!(vdp.hal().pixel(0, 0), Rgb222::new(0x02));
        assert_eq!(text(&mut vdp)[0], "?i");
        assert_eq!(
            screen_text(vdp.hal(), Rgb222::new(0x02))[0].chars().next(),
            Some('H')
        );

        // VDU 20 resets to white on black.
        vdp.write_vdu(&[20, 30, b'H']);
        assert_eq!(text(&mut vdp)[0], "Hi");
    }

    #[test]
    fn cls_fills_with_background_and_homes() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[31, 5, 5, 17, 129, 12]);

        assert!(
            vdp.hal()
                .framebuffer()
                .iter()
                .all(|&p| p == Rgb222::new(0x20))
        );

        assert_eq!(vdp.text().cursor, (0, 0));
    }

    #[test]
    fn cursor_movement() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[31, 10, 3]); // TAB(10, 3)
        assert_eq!(vdp.text().cursor, (80, 24));

        vdp.write_vdu(&[8, 8, 11, 9, 10, 10]);
        assert_eq!(vdp.text().cursor, (72, 32));

        vdp.write_vdu(&[13]);
        assert_eq!(vdp.text().cursor, (0, 32));

        vdp.write_vdu(&[8]); // Left from column 0: end of the line above.
        assert_eq!(vdp.text().cursor, (312, 24));

        vdp.write_vdu(&[9]); // Right off the end: start of the next line.
        assert_eq!(vdp.text().cursor, (0, 32));

        vdp.write_vdu(&[30]);
        assert_eq!(vdp.text().cursor, (0, 0));

        vdp.write_vdu(&[31, 40, 0]); // Off screen: ignored.
        assert_eq!(vdp.text().cursor, (0, 0));

        vdp.write_vdu(b"AB\x7fC");
        assert_eq!(text(&mut vdp)[0], "AC");
    }

    #[test]
    fn long_lines_wrap_and_bottom_line_scrolls() {
        let mut vdp = booted_vdp(&[]);
        let long: Vec<u8> = (0..45).map(|i| b'a' + (i % 26) as u8).collect();
        vdp.write_vdu(&long);

        let t = text(&mut vdp);
        assert_eq!(t[0], "abcdefghijklmnopqrstuvwxyzabcdefghijklmn");
        assert_eq!(t[1], "opqrs");

        vdp.write_vdu(&[12]);
        for i in 0..31u8 {
            vdp.write_vdu(format!("line {i}\n\r").as_bytes());
        }

        let t = text(&mut vdp);
        // 31 lines plus the newline after the last scrolled twice.
        assert_eq!(t[0], "line 2");
        assert_eq!(t[28], "line 30");
        assert_eq!(t[29], "");
        assert_eq!(vdp.text().cursor, (0, 29 * 8));
    }

    #[test]
    fn text_viewport_clips_scrolls_and_sizes_mode_packet() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[17, 130, 12, 20]); // Green screen, then white on black.

        // VDU 28, left 2, bottom 4, right 11, top 3: 10x2 characters.
        vdp.write_vdu(&[28, 2, 4, 11, 3]);
        assert_eq!(vdp.hal().vdp_tx, [0x86, 8, 64, 1, 240, 0, 10, 2, 64, 8]);

        vdp.write_vdu(b"0123456789ABCDEFGHIJ++");
        // Black paper inside the viewport; outside, solid green reads as `?`.
        let t = text(&mut vdp);
        let solid = "?".repeat(28);
        assert_eq!(t[3], format!("??ABCDEFGHIJ{solid}"));
        assert_eq!(t[4], format!("??++        {solid}"));
        assert_eq!(t[5], "?".repeat(40));

        // VDU 26 restores the full screen.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[26]);
        assert_eq!(vdp.hal().vdp_tx, MODE_8_PACKET);
    }

    #[test]
    fn cursor_flashes_when_idle_and_hides_for_output() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(b"A");
        assert_eq!(vdp.hal().pixel(8, 0), Rgb222::BLACK);

        vdp.process_next(); // Nothing to read: idle, so the cursor shows.
        assert_eq!(vdp.hal().pixel(8, 0), Rgb222::WHITE);
        assert_eq!(vdp.hal().pixel(15, 7), Rgb222::WHITE);

        // Half a flash later it is gone.
        vdp.cursor_flash.since -= text::CURSOR_PHASE;
        vdp.process_next();
        assert_eq!(vdp.hal().pixel(8, 0), Rgb222::BLACK);

        // Visible again, then output takes it off before drawing.
        vdp.cursor_flash.since -= text::CURSOR_PHASE;
        vdp.process_next();
        assert_eq!(vdp.hal().pixel(8, 0), Rgb222::WHITE);
        vdp.hal().vdp_rx.extend(b"B");
        vdp.process_next();
        assert_eq!(text(&mut vdp)[0], "AB");

        // VDU 23, 1, 0 turns it off.
        vdp.hal().vdp_rx.extend([23, 1, 0]);
        vdp.process_next();
        vdp.process_next();
        assert_eq!(text(&mut vdp)[0], "AB");
    }

    #[test]
    fn mode_and_cursor_position_requests() {
        let mut vdp = booted_vdp(&[23, 0, 0x86, 31, 3, 4, 23, 0, 0x82]);
        for _ in 0..3 {
            vdp.process_next();
        }

        let mut expected = MODE_8_PACKET.to_vec();
        expected.extend([0x82, 2, 3, 4]);
        assert_eq!(vdp.hal().vdp_tx, expected);
    }

    #[test]
    fn mos_startup_commands_are_consumed() {
        // As MOS sends after the handshake: VDP variable set, check key.
        let mut vdp = booted_vdp(&[23, 0, 0xf8, 1, 1, 1, 0, 23, 0, 0x99, 117, b'O', b'K']);
        while !vdp.hal().vdp_rx.is_empty() {
            vdp.process_next();
        }
        assert_eq!(text(&mut vdp)[0], "OK");

        // Check key (left shift) is answered with its state: up.
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, 0, 0, 117, 0]);
    }

    #[test]
    fn read_colour_replies_like_agon_vdp() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0x94, 128, 23, 0, 0x94, 1, 23, 0, 0x94, 200]);
        assert_eq!(
            vdp.hal().vdp_tx,
            [0x84, 4, 0xff, 0xff, 0xff, 15, 0x84, 4, 0xaa, 0, 0, 1]
        );
    }

    #[test]
    fn mode_change_resets_text_and_reports_mode() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[17, 1, b'x', 22, 8]);
        assert_eq!(vdp.hal().vdp_tx, MODE_8_PACKET);
        assert_eq!(vdp.text().cursor, (0, 0));
        assert_eq!(vdp.text().fg, Rgb222::WHITE);
        assert!(text(&mut vdp).iter().all(|l| l.is_empty()));

        // Modes that do not exist reset the current one.
        for mode in [31, 128] {
            vdp.hal().vdp_tx.clear();
            vdp.write_vdu(&[17, 1, b'x', 22, mode]);
            assert_eq!(vdp.hal().vdp_tx, MODE_8_PACKET);
            assert_eq!(vdp.text().fg, Rgb222::WHITE);
            assert!(text(&mut vdp).iter().all(|l| l.is_empty()));
        }
    }

    /// Mode 7, with a clear screen and the mode packet taken.
    fn teletext_vdp() -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[22, 7]);
        vdp.hal().vdp_tx.clear();

        vdp
    }

    /// Whether teletext cell `(col, row)` has any pixel of `colour`.
    fn cell_has(vdp: &mut RustyVdp<TestHal>, col: u16, row: u16, colour: Rgb222) -> bool {
        (0..19).any(|y| (0..16).any(|x| vdp.hal().pixel(col * 16 + x, row * 19 + y) == colour))
    }

    #[test]
    fn teletext_mode() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[22, 7]);
        // 640x480, 40x25 characters of 16x19, 16 colours.
        assert_eq!(vdp.hal().vdp_tx, [0x86, 8, 128, 2, 224, 1, 40, 25, 16, 7]);
        assert_eq!(vdp.text().font_size(), (16, 19));

        let red = Rgb222::new(0x30);
        let blue = Rgb222::new(0x03);

        // Red text, then blue graphics on a new (blue) background.
        vdp.write_vdu(b"\x81Hello\r\n\x94\x9d\xff");
        assert!(cell_has(&mut vdp, 1, 0, red));
        assert!(!cell_has(&mut vdp, 0, 0, red));
        assert!(cell_has(&mut vdp, 1, 1, blue));
        assert!(cell_has(&mut vdp, 2, 1, blue));
        assert_eq!(vdp.text().cursor, (3 * 16, 19));

        // Characters read back are the bytes written.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x83, 0, 0, 0, 0, 23, 0, 0x83, 1, 0, 0, 0]);
        assert_eq!(vdp.hal().vdp_tx, [0x83, 1, 0x81, 0x83, 1, b'H']);

        // Colours and plotting are ignored; CLS clears the page.
        vdp.write_vdu(&[17, 129, 18, 0, 1, 25, 0x65, 0, 0, 0, 0, 12]);
        assert_eq!(vdp.text().bg, Rgb222::BLACK);
        assert!(!cell_has(&mut vdp, 1, 0, red));
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x83, 1, 0, 0, 0]);
        assert_eq!(vdp.hal().vdp_tx, [0x83, 1, b' ']);

        // Fonts cannot be selected.
        vdp.write_vdu(&[23, 0, 0x95, 0, 0, 0, 0]);
        assert_eq!(vdp.text().font_size(), (16, 19));

        // Back to another mode.
        vdp.write_vdu(&[22, 8]);
        assert_eq!(vdp.text().font_size(), (8, 8));
        vdp.write_vdu(&[17, 1]);
        assert_eq!(vdp.text().fg_index, 1);
    }

    #[test]
    fn teletext_scrolls_and_windows() {
        let mut vdp = teletext_vdp();
        let green = Rgb222::new(0x0c);

        vdp.write_vdu(&[31, 0, 24, 0x82, b'A']);
        assert!(cell_has(&mut vdp, 1, 24, green));

        vdp.write_vdu(b"\r\n");
        assert!(cell_has(&mut vdp, 1, 23, green));
        assert!(!cell_has(&mut vdp, 1, 24, green));

        // A window: CLS clears only it, and the page outside it stays.
        vdp.write_vdu(&[31, 0, 0, 0x82, b'B', b'C', 28, 2, 5, 10, 0, 12]);
        assert!(cell_has(&mut vdp, 1, 0, green));
        assert!(!cell_has(&mut vdp, 2, 0, green));
        assert!(cell_has(&mut vdp, 1, 23, green));

        // Text in the window wraps within it.
        vdp.write_vdu(b"0123456789");
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x83, 2, 0, 1, 0]);
        assert_eq!(vdp.hal().vdp_tx, [0x83, 1, b'9']);

        // VDU 26 makes the window the whole page again.
        vdp.write_vdu(&[26, 12]);
        assert!(!cell_has(&mut vdp, 1, 0, green));
    }

    #[test]
    fn paletted_mode_draws_palette_indices() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[22, 1]); // 640x480, 4 colours
        assert_eq!(vdp.hal().vdp_tx, [0x86, 8, 128, 2, 224, 1, 80, 60, 4, 1]);

        let hal = vdp.hal();
        assert_eq!(hal.fb_width, 640);
        let expected: Vec<Rgb222> = [0x00, 0x30, 0x3C, 0x3F].map(Rgb222::new).to_vec();
        assert_eq!(hal.hw_palette, expected);

        // White on black: logical 15 % 4 = 3.
        vdp.write_vdu(b"H");
        assert_eq!(vdp.hal().buffers[0].get(1, 0), 3);
        assert_eq!(vdp.hal().pixel(1, 0), Rgb222::WHITE);

        // Colours wrap: 17, 5 is logical 1 (red), 17, 134 background 2.
        vdp.write_vdu(&[17, 5, 17, 134, b'H']);
        assert_eq!(vdp.text().fg_index, 1);
        assert_eq!(vdp.hal().buffers[0].get(8 + 1, 0), 1);
        assert_eq!(vdp.hal().buffers[0].get(8, 0), 2);

        // A colour not in the palette is drawn in the nearest one: green
        // (VDU 19 to it) on yellow.
        vdp.write_vdu(&[19, 1, 0x0C, 0, 0, 0]);
        assert_eq!(vdp.hal().hw_palette[1], Rgb222::new(0x0C));

        // Already-drawn pixels change colour; the text colour follows.
        assert_eq!(vdp.hal().pixel(9, 0), Rgb222::new(0x0C));
        assert_eq!(vdp.text().fg, Rgb222::new(0x0C));

        // VDU 20 restores the palette, recolouring the screen, and text
        // goes back to white on black (agon-vdp's resetGraphicsPainting).
        vdp.write_vdu(&[20]);
        assert_eq!(vdp.hal().pixel(9, 0), Rgb222::new(0x30));
        assert_eq!((vdp.text().fg_index, vdp.text().bg_index), (3, 0));
        assert_eq!(vdp.text().fg, Rgb222::WHITE);
        assert_eq!(vdp.text().bg, Rgb222::BLACK);
    }

    #[test]
    fn vdu_19_with_rgb_and_in_64_colours() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(b"H");

        // RGB form: logical 15 = (0x40, 0x80, 0xFF) -> levels 1, 2, 3.
        vdp.write_vdu(&[19, 15, 255, 0x40, 0x80, 0xFF]);
        assert_eq!(vdp.logical_colour(15), Rgb222::new(0x1B));
        assert_eq!(vdp.text().fg, Rgb222::new(0x1B));

        // 64 colours are unpaletted: what is on screen keeps its colour.
        assert_eq!(vdp.hal().pixel(1, 0), Rgb222::WHITE);
        vdp.write_vdu(&[30, b'H']);
        assert_eq!(vdp.hal().pixel(1, 0), Rgb222::new(0x1B));

        // Physical colours above 63 (other than 255) are ignored.
        vdp.write_vdu(&[19, 15, 64, 0, 0, 0]);
        assert_eq!(vdp.logical_colour(15), Rgb222::new(0x1B));

        // Logical colours wrap at 64; the 0x94 request reports the change.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[19, 64 + 2, 9, 0, 0, 0, 23, 0, 0x94, 2]);
        // (p is a physical colour: 9 is 0b00_00_10_01.)
        assert_eq!(vdp.hal().vdp_tx, [0x84, 4, 0x00, 0xaa, 0x55, 2]);
    }

    #[test]
    fn two_colour_mode_and_read_colour() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[22, 2]);
        assert_eq!(vdp.mode().info.colours, 2);
        vdp.hal().vdp_tx.clear();

        // Logical 7 wraps to 1, white.
        vdp.write_vdu(&[23, 0, 0x94, 7, 23, 0, 0x94, 128]);
        assert_eq!(
            vdp.hal().vdp_tx,
            [0x84, 4, 0xff, 0xff, 0xff, 7, 0x84, 4, 0xff, 0xff, 0xff, 1]
        );

        // VDU 19 in 2 colours wraps l to 0 or 1.
        vdp.write_vdu(&[19, 2, 0x30, 0, 0, 0, b'H']);
        assert_eq!(vdp.hal().hw_palette[0], Rgb222::new(0x30));
        assert_eq!(vdp.hal().pixel(0, 0), Rgb222::new(0x30));
    }

    #[test]
    fn double_buffered_mode() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[17, 129, 12]); // leave red behind in mode 8
        vdp.write_vdu(&[22, 136]); // 320x240, 64 colours, double buffered
        assert_eq!(vdp.hal().buffers.len(), 2);
        assert_eq!(vdp.mode().info.mode, 136);

        // Both buffers are clear.
        assert!(vdp.hal().framebuffer().iter().all(|&p| p == Rgb222::BLACK));
        assert!(
            vdp.hal()
                .shown_framebuffer()
                .iter()
                .all(|&p| p == Rgb222::BLACK)
        );

        // Drawing is not shown until the buffers are swapped.
        vdp.write_vdu(b"Hi");
        assert_eq!(text(&mut vdp)[0], "Hi");
        assert!(
            vdp.hal()
                .shown_framebuffer()
                .iter()
                .all(|&p| p == Rgb222::BLACK)
        );

        let swaps = vdp.hal().swaps;
        vdp.write_vdu(&[23, 0, 0xC3]);
        assert_eq!(vdp.hal().swaps, swaps + 1);
        assert_eq!(vdp.hal().shown_framebuffer()[1], Rgb222::WHITE);

        // In a single-buffered mode a swap is just a wait.
        vdp.write_vdu(&[22, 8, 23, 0, 0xC3]);
        assert_eq!(vdp.hal().buffers.len(), 1);

        // Mode 8 has a double-buffered version but mode 3 does not.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[22, 131]);
        assert_eq!(vdp.mode().info.mode, 8);
    }

    #[test]
    fn legacy_modes() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0xC1, 1, 22, 2]);
        assert_eq!(vdp.mode().info.colours, 64);
        assert_eq!((vdp.mode().info.width, vdp.mode().info.height), (320, 200));

        vdp.write_vdu(&[23, 0, 0xC1, 0, 22, 2]);
        assert_eq!(vdp.mode().info.colours, 2);
        assert_eq!(vdp.mode().info.width, 640);
    }

    #[test]
    fn mode_fallbacks() {
        // A mode the HAL cannot set reverts to the current one.
        let mut vdp = booted_vdp(&[]);
        vdp.hal().refuse_width = Some(1024);
        vdp.write_vdu(&[22, 18]);
        assert_eq!(vdp.mode().info.mode, 8);

        // If that fails too (or the current mode is refused), mode 1.
        vdp.hal().refuse_width = Some(320);
        vdp.write_vdu(&[22, 9]);
        assert_eq!(vdp.mode().info.mode, 1);
    }

    #[test]
    fn redefined_character_and_reset() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, b'A', 0xff, 0, 0, 0, 0, 0, 0, 0, b'A']);
        assert_eq!(vdp.hal().pixel(0, 0), Rgb222::WHITE);
        assert_eq!(vdp.hal().pixel(0, 1), Rgb222::BLACK);

        vdp.write_vdu(&[23, 0, 0x91, 30, b'A']);
        assert_eq!(text(&mut vdp)[0], "A");
    }

    /// A booted VDP in mode 8 (320x240), changed to by `VDU 22` so the
    /// mouse is in its middle, with or without a mouse; nothing sent yet.
    fn mouse_vdp(present: bool) -> RustyVdp<TestHal> {
        let mut vdp = RustyVdp::with_hal(TestHal {
            mouse_present: present,
            ..TestHal::default()
        });

        vdp.boot();
        vdp.write_vdu(&[22, 8]);
        vdp.hal().vdp_tx.clear();
        vdp.hal().mouse_commands.clear();
        vdp
    }

    /// A mouse packet: x; y; buttons, wheel, deltaX; deltaY;
    fn mouse_packet(x: u16, y: u16, buttons: u8, wheel: u8, dx: u16, dy: u16) -> Vec<u8> {
        let mut p = vec![0x89, 10];
        p.extend(x.to_le_bytes());
        p.extend(y.to_le_bytes());
        p.extend([buttons, wheel]);
        p.extend(dx.to_le_bytes());
        p.extend(dy.to_le_bytes());
        p
    }

    /// Where the mouse cursor's hardware sprite is, if shown.
    fn cursor_at(vdp: &mut RustyVdp<TestHal>) -> Option<(i16, i16, u16, u16)> {
        vdp.mouse.visible.then_some(())?;
        let s = vdp.hal().hw_sprites.last()?;
        Some((s.x, s.y, s.width, s.height))
    }

    #[test]
    fn mouse_enable_without_a_mouse_still_answers() {
        let mut vdp = mouse_vdp(false);
        vdp.write_vdu(&[23, 0, 0x89, 0]);
        assert_eq!(vdp.hal().mouse_commands, [MouseCommand::Enable]);
        assert!(!vdp.mouse.enabled && !vdp.mouse.visible);
        assert!(vdp.hal().hw_sprites.is_empty());

        // As agon-vdp: zero movement is reported in logical coordinates
        // as if it were a position, so Y is (239 - 0) * 1024 / 240.
        assert_eq!(vdp.hal().vdp_tx, mouse_packet(0, 0, 0, 0, 0, 1019));

        // Reports from nowhere are ignored while disabled.
        vdp.hal().vdp_tx.clear();
        vdp.hal().mouse_reports.push_back(mouse::MouseReport {
            dx: 5,
            ..Default::default()
        });
        vdp.process_next();
        assert!(vdp.hal().vdp_tx.is_empty());
    }

    #[test]
    fn mouse_movement_moves_the_cursor_and_tells_mos() {
        let mut vdp = mouse_vdp(true);
        vdp.write_vdu(&[23, 0, 0x89, 0]);
        assert!(vdp.mouse.enabled && vdp.mouse.visible);

        // The default cursor (11x11, hotspot 0,0) in the middle.
        assert_eq!(cursor_at(&mut vdp), Some((160, 120, 11, 11)));

        vdp.hal().vdp_tx.clear();
        vdp.hal().mouse_reports.push_back(mouse::MouseReport {
            dx: 4,
            dy: 2,
            dz: 0,
            buttons: 1,
        });
        vdp.process_next();
        assert_eq!(cursor_at(&mut vdp), Some((164, 118, 11, 11)));

        // In logical coordinates: x 164 * 4; y (239 - 118) * 1024 / 240;
        // movement 4 * 4 across and, as agon-vdp, (239 - 2) * 1024 / 240.
        assert_eq!(vdp.hal().vdp_tx, mouse_packet(656, 516, 1, 0, 16, 1011));
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_XPOS), Some(164));
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_YPOS), Some(118));
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_BUTTONS), Some(1));

        // Disabled: hidden, and the mouse stops reporting.
        vdp.write_vdu(&[23, 0, 0x89, 1]);
        assert_eq!(cursor_at(&mut vdp), None);
        assert_eq!(
            vdp.hal().mouse_commands.last(),
            Some(&MouseCommand::Disable)
        );
    }

    #[test]
    fn mouse_position_is_set_in_os_coordinates() {
        let mut vdp = mouse_vdp(false);

        // 640, 512 in logical coordinates is 160, 119 on screen.
        vdp.write_vdu(&[23, 0, 0x89, 4, 0x80, 2, 0, 2]);
        assert_eq!((vdp.mouse.x, vdp.mouse.y), (160, 119));
        assert_eq!(vdp.hal().vdp_tx, mouse_packet(640, 512, 0, 0, 0, 1019));

        // Kept on screen, and given back as where it went.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x89, 4, 0x00, 0x14, 0, 2]);
        assert_eq!(vdp.mouse.x, 319);
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_XPOS_OS), Some(1276));

        // Pixel coordinates through the VDP variables.
        vdp.write_vdu(&[23, 0, 0xF8, 0x42, 2, 10, 0, 23, 0, 0xF8, 0x43, 2, 20, 0]);
        assert_eq!((vdp.mouse.x, vdp.mouse.y), (10, 20));
    }

    #[test]
    fn mouse_cursors_from_bitmaps() {
        let mut vdp = mouse_vdp(true);
        vdp.write_vdu(&[23, 0, 0x89, 0]);

        // Bitmap 1: 2x2 RGBA8888, a cursor from it with its hotspot 1,1.
        let mut bitmap = vec![23, 27, 0, 1, 23, 27, 1, 2, 0, 2, 0];
        bitmap.extend([255; 16]);
        vdp.write_vdu(&bitmap);
        vdp.write_vdu(&[23, 27, 0x40, 1, 1]);
        vdp.write_vdu(&[23, 0, 0x89, 3, 0x01, 0xFA]);
        assert_eq!(vdp.mouse.cursor, 0xFA01);
        assert_eq!(cursor_at(&mut vdp), Some((159, 119, 2, 2)));
        assert!(vdp.hal().hw_sprites.last().unwrap().rgba8888);

        // A cursor that does not exist hides it, keeping the selection.
        vdp.write_vdu(&[23, 0, 0x89, 3, 0xFF, 0xFF]);
        assert_eq!((cursor_at(&mut vdp), vdp.mouse.cursor), (None, 0xFA01));
        vdp.write_vdu(&[23, 0, 0x89, 0]);
        assert_eq!(cursor_at(&mut vdp), Some((159, 119, 2, 2)));

        // Clearing its buffer goes back to the default cursor.
        vdp.write_vdu(&[23, 0, 0xA0, 0x01, 0xFA, 2]);
        assert_eq!(vdp.mouse.cursor, 0);
        assert_eq!(cursor_at(&mut vdp), Some((160, 120, 11, 11)));

        // System cursors 19-255 are accepted, as agon-vdp, but have no
        // picture.
        vdp.write_vdu(&[23, 0, 0x89, 3, 19, 0]);
        assert!(vdp.mouse.visible);
        assert_eq!(vdp.hal().hw_sprites.len(), 0);
    }

    #[test]
    fn mouse_settings() {
        let mut vdp = mouse_vdp(true);
        vdp.write_vdu(&[23, 0, 0x89, 6, 100, 23, 0, 0x89, 6, 55]);
        vdp.write_vdu(&[23, 0, 0x89, 7, 3, 23, 0, 0x89, 7, 9]);
        vdp.write_vdu(&[23, 0, 0x89, 8, 2, 23, 0, 0x89, 8, 3]);

        assert_eq!(
            vdp.hal().mouse_commands,
            [
                MouseCommand::SampleRate(100),
                MouseCommand::Resolution(3),
                // As agon-vdp: 1:1 whatever is asked, and it fails.
                MouseCommand::Scaling(1)
            ]
        );

        // A packet for each one done.
        assert_eq!(vdp.hal().vdp_tx.len(), 2 * 12);
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_SAMPLERATE), Some(100));
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_RESOLUTION), Some(3));
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_SCALING), Some(1));

        // Acceleration: no packet, and (as agon-vdp) its variable stays.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x89, 9, 0, 1, 23, 0, 0x89, 10, 0x10, 0x27, 0]);
        assert!(vdp.hal().vdp_tx.is_empty());
        assert_eq!(vdp.mouse.movement_acc, 256);
        assert_eq!(
            vdp.vdp_variable(mouse::VDPVAR_MOUSE_ACCELERATION),
            Some(180)
        );
        assert_eq!(vdp.vdp_variable(mouse::VDPVAR_MOUSE_WHEELACC), Some(10000));

        // Reset: back to the defaults, then the mouse itself.
        vdp.hal().mouse_commands.clear();
        vdp.write_vdu(&[23, 0, 0x89, 2]);
        assert_eq!(
            vdp.hal().mouse_commands,
            [
                MouseCommand::SampleRate(60),
                MouseCommand::Resolution(2),
                MouseCommand::Scaling(1),
                MouseCommand::Reset
            ]
        );
        assert_eq!(vdp.mouse.movement_acc, 180);

        // As agon-vdp: the cursor shows, but the mouse is not enabled.
        assert!(vdp.mouse.visible && !vdp.mouse.enabled);
    }

    #[test]
    fn mouse_mode_change_recentres_and_reports() {
        let mut vdp = mouse_vdp(true);
        vdp.write_vdu(&[23, 0, 0x89, 0]);
        vdp.hal().vdp_tx.clear();

        vdp.write_vdu(&[22, 0]);
        assert_eq!((vdp.mouse.x, vdp.mouse.y), (320, 240));
        assert_eq!(cursor_at(&mut vdp), Some((320, 240, 11, 11)));

        // The mode information, then (queued until the command is done,
        // as agon-vdp) the mouse packet.
        let tx = vdp.hal().vdp_tx.clone();
        assert_eq!(tx[..10], MODE_0_PACKET);
        assert_eq!(tx[10..12], [0x89, 10]);
    }

    /// Press and release scan codes in order; return the keycode packets.
    fn type_keys(vdp: &mut RustyVdp<TestHal>, events: &[KeyEvent]) -> Vec<[u8; 6]> {
        vdp.hal().vdp_tx.clear();
        vdp.hal().keys.extend(events);
        for _ in events {
            vdp.process_next();
        }

        vdp.hal()
            .vdp_tx
            .chunks(6)
            .map(|c| c.try_into().expect("6-byte keycode packets"))
            .collect()
    }

    #[test]
    fn keys_are_sent_to_mos_as_keycode_packets() {
        use keyboard::vk;

        let mut vdp = booted_vdp(&[]);
        let p = type_keys(
            &mut vdp,
            &[
                KeyEvent::down(0x1C),
                KeyEvent::up(0x1C),
                KeyEvent::down(0x12),
                KeyEvent::down(0x26),
                KeyEvent::up(0x26),
                KeyEvent::up(0x12),
            ],
        );

        let a = vk::lower(b'a') as u8;
        assert_eq!(p[0], [0x81, 4, b'a', 0, a, 1]);
        assert_eq!(p[1], [0x81, 4, b'a', 0, a, 0]);
        assert_eq!(p[2], [0x81, 4, 0, 0, vk::LSHIFT as u8, 1]);
        assert_eq!(p[3], [0x81, 4, 0xA3, 0b10, vk::POUND as u8, 1]); // UK shift-3
        assert_eq!(p[4], [0x81, 4, 0xA3, 0b10, vk::POUND as u8, 0]);
        assert_eq!(p[5], [0x81, 4, 0xA3, 0b10, vk::LSHIFT as u8, 0]);

        // Cursor keys and backspace use MOS's codes.
        let p = type_keys(&mut vdp, &[KeyEvent::down(0xE06B), KeyEvent::down(0x66)]);
        assert_eq!(p[0], [0x81, 4, 0x08, 0, vk::LEFT as u8, 1]);
        assert_eq!(p[1], [0x81, 4, 0x7F, 0, vk::BACKSPACE as u8, 1]);
    }

    #[test]
    fn keys_typed_mid_command_are_not_lost() {
        let mut vdp = booted_vdp(&[]);

        // TAB(5, 6) arrives with a key press between its bytes.
        vdp.hal().vdp_rx.extend([31, 5]);
        vdp.process_next(); // VDU 31: reads 5, then...
        assert_eq!(vdp.text().cursor, (0, 0)); // ...times out waiting for y.

        vdp.hal().vdp_rx.extend([31, 5, 6]);
        vdp.hal().keys.push_back(KeyEvent::down(0x29)); // arrives first
        vdp.hal().vdp_tx.clear();

        vdp.process_next(); // The key, sent at once.
        vdp.process_next(); // TAB
        assert_eq!(vdp.text().cursor, (40, 48));
        assert_eq!(
            vdp.hal().vdp_tx,
            [0x81, 4, b' ', 0, keyboard::vk::SPACE as u8, 1]
        );
    }

    #[test]
    fn lock_keys_update_keyboard_leds() {
        let mut vdp = booted_vdp(&[]);
        assert_eq!(vdp.hal().keyboard_states, [KeyboardState::default()]);

        type_keys(&mut vdp, &[KeyEvent::down(0x58), KeyEvent::up(0x58)]);
        let last = *vdp.hal().keyboard_states.last().unwrap();
        assert!(last.leds.caps && !last.leds.num);

        // Caps lock now shows in the modifiers.
        let p = type_keys(&mut vdp, &[KeyEvent::down(0x1C)]);
        assert_eq!(&p[0][2..4], [b'A', 0x10]);
    }

    #[test]
    fn keyboard_state_set_and_reported() {
        let mut vdp = booted_vdp(&[]);

        // VDU 23, 0, &88, 750; 33; num lock on
        vdp.write_vdu(&[23, 0, 0x88, 0xEE, 0x02, 33, 0, 4]);
        assert_eq!(vdp.hal().vdp_tx, [0x88, 5, 0xEE, 0x02, 33, 0, 4]);
        let s = *vdp.hal().keyboard_states.last().unwrap();
        assert_eq!((s.delay_ms, s.rate_ms, s.leds.num), (750, 33, true));

        // Out of range values are ignored, 255 keeps the LEDs.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x88, 0, 0, 0, 0, 255]);
        assert_eq!(vdp.hal().vdp_tx, [0x88, 5, 0xEE, 0x02, 33, 0, 4]);
    }

    #[test]
    fn control_keys_act_on_the_vdp() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(b"text");

        // Ctrl-L clears the screen, and MOS still gets the key.
        let p = type_keys(&mut vdp, &[KeyEvent::down(0x14), KeyEvent::down(0x4B)]);
        assert_eq!(p[1][2], 12);
        assert!(text(&mut vdp)[0].is_empty());

        // Not when control keys are off.
        vdp.write_vdu(&[23, 0, 0x98, 0]);
        vdp.write_vdu(b"text");
        type_keys(&mut vdp, &[KeyEvent::up(0x4B), KeyEvent::down(0x4B)]);
        assert_eq!(text(&mut vdp)[0], "text");
    }

    #[test]
    fn check_key_reports_its_state() {
        let mut vdp = booted_vdp(&[]);

        // MOS asks about left shift at startup: up.
        vdp.write_vdu(&[23, 0, 0x99, 117]);
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, 0, 0, 117, 0]);

        type_keys(&mut vdp, &[KeyEvent::down(0x12)]);
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x99, 117]);
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, 0, 0b10, 117, 1]);
    }

    #[test]
    fn keyboard_layout_selection() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0x81, 1]); // US
        let p = type_keys(&mut vdp, &[KeyEvent::down(0x12), KeyEvent::down(0x1E)]);
        assert_eq!(p[1][2], b'@');

        vdp.write_vdu(&[23, 0, 0x81, 0]); // UK
        let p = type_keys(&mut vdp, &[KeyEvent::up(0x1E), KeyEvent::down(0x1E)]);
        assert_eq!(p[1][2], b'"');
    }

    #[test]
    fn vdu_21_disables_output_until_vdu_6() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[21, b'X', 12, 6, b'Y']);
        assert_eq!(text(&mut vdp)[0], "Y");
    }

    #[test]
    fn test_pattern_matches_reference() {
        let mut vdp: RustyVdp<TestHal> = RustyVdp::new();
        vdp.boot();
        vdp.set_mode(VideoMode::MODE_8).unwrap();
        vdp.draw_test_pattern();

        for y in 0..240 {
            for x in 0..320 {
                let expected = video::DEFAULT_PALETTE_64
                    [usize::from(video::test_pattern_pixel(320, 240, x, y))];
                assert_eq!(vdp.hal().pixel(x, y), expected, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn fill_rect_is_clipped_and_uses_palette() {
        let mut vdp: RustyVdp<TestHal> = RustyVdp::new();
        vdp.boot();
        vdp.set_mode(VideoMode::MODE_8).unwrap();

        vdp.fill_rect(310, 235, 100, 100, 9); // logical 9 = bright red
        assert_eq!(vdp.hal().pixel(319, 239), Rgb222::new(0x30));
        assert_eq!(vdp.hal().pixel(309, 239), Rgb222::BLACK);

        vdp.fill_rect(320, 0, 10, 10, 9); // entirely off screen
    }

    /// The bytes of a little-endian word, for VDU streams.
    fn le(n: i16) -> [u8; 2] {
        n.to_le_bytes()
    }

    /// `VDU 25, command, x; y;`
    fn plot(command: u8, x: i16, y: i16) -> Vec<u8> {
        [&[25, command][..], &le(x), &le(y)].concat()
    }

    /// Mode 8 with screen coordinates (`VDU 23, 0, &C0, 0`).
    fn pixel_coords_vdp() -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0xc0, 0]);
        vdp
    }

    /// The pixels of row `y` from `x1` to `x2` that are not black.
    fn lit(vdp: &mut RustyVdp<TestHal>, y: u16, x1: u16, x2: u16) -> Vec<u16> {
        (x1..=x2)
            .filter(|&x| vdp.hal().pixel(x, y) != Rgb222::BLACK)
            .collect()
    }

    #[test]
    fn plot_rectangle_in_screen_coordinates() {
        let mut vdp = pixel_coords_vdp();
        vdp.write_vdu(&[18, 0, 9]); // GCOL 0, 9: red

        // MOVE 10,20: PLOT 101, 13,18 (corners in either order).
        vdp.write_vdu(&[plot(4, 10, 20), plot(101, 13, 18)].concat());

        let red = Rgb222::new(0x30);
        for y in 18..=20 {
            assert_eq!(lit(&mut vdp, y, 0, 30), [10, 11, 12, 13], "row {y}");
        }

        assert_eq!(vdp.hal().pixel(10, 18), red);
        assert!(lit(&mut vdp, 17, 0, 30).is_empty());
        assert!(lit(&mut vdp, 21, 0, 30).is_empty());

        // PLOT 69: a point.
        vdp.write_vdu(&plot(69, 100, 100));
        assert_eq!(lit(&mut vdp, 100, 90, 110), [100]);
    }

    #[test]
    fn plot_in_logical_coordinates() {
        // 320x240: logical x / 4, y / ~4.27 from the bottom.
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[plot(4, 0, 0), plot(101, 7, 7)].concat());
        assert_eq!(lit(&mut vdp, 239, 0, 10), [0, 1]);
        assert_eq!(lit(&mut vdp, 238, 0, 10), [0, 1]);
        assert!(lit(&mut vdp, 237, 0, 10).is_empty());

        // PLOT 0 moves relative to the last point (7,7); PLOT 97 is a
        // relative rectangle.
        vdp.write_vdu(&[plot(0, 393, 393), plot(97, 8, 8)].concat());
        let y = 239 - (408.0 / (1024.0 / 240.0)) as u16;
        assert_eq!(lit(&mut vdp, y, 0, 319), [100, 101, 102]);
    }

    #[test]
    fn graphics_viewport_clips_and_clg_and_scroll_use_it() {
        let mut vdp = pixel_coords_vdp();

        // VDU 24, 8; 30; 20; 10;: left 8, bottom 30, right 20, top 10.
        vdp.write_vdu(&[&[24][..], &le(8), &le(30), &le(20), &le(10)].concat());
        assert_eq!(vdp.text().graphics_viewport, text::Rect::new(8, 10, 20, 30));

        vdp.write_vdu(&[plot(4, 0, 0), plot(101, 100, 100)].concat());
        assert_eq!(lit(&mut vdp, 10, 0, 40), (8..=20).collect::<Vec<_>>());
        assert!(lit(&mut vdp, 9, 0, 40).is_empty());
        assert!(lit(&mut vdp, 31, 0, 40).is_empty());

        // VDU 23, 7, 2, 1, 2: scroll the graphics viewport left 2 pixels,
        // filling with the text background.
        vdp.write_vdu(&[23, 7, 2, 1, 2]);
        assert_eq!(lit(&mut vdp, 20, 0, 40), (8..=18).collect::<Vec<_>>());

        // CLG clears only the viewport.
        vdp.write_vdu(&[18, 0, 128 + 4, 16]);
        assert_eq!(vdp.hal().pixel(8, 20), vdp.logical_colour(4));
        assert_eq!(vdp.hal().pixel(7, 20), Rgb222::BLACK);

        // An invalid viewport is ignored; VDU 26 resets it.
        vdp.write_vdu(&[&[24][..], &le(0), &le(300), &le(10), &le(0)].concat());
        assert_eq!(vdp.text().graphics_viewport, text::Rect::new(8, 10, 20, 30));
        vdp.write_vdu(&[26]);
        assert_eq!(vdp.text().graphics_viewport, vdp.screen_rect());
    }

    /// Every pixel on screen, row by row.
    fn screen_pixels(vdp: &mut RustyVdp<TestHal>) -> Vec<Vec<Rgb222>> {
        let (w, h) = (vdp.hal().fb_width, vdp.hal().fb_height);
        (0..h)
            .map(|y| (0..w).map(|x| vdp.hal().pixel(x, y)).collect())
            .collect()
    }

    #[test]
    fn full_width_scrolls_move_rows_and_fill_what_they_uncover() {
        let mut vdp = pixel_coords_vdp();
        let (w, h) = (vdp.hal().fb_width, vdp.hal().fb_height);

        // A different pattern on every row, top and bottom rows included.
        for y in 0..h {
            vdp.write_vdu(&[18, 0, (y % 63 + 1) as u8]);
            vdp.write_vdu(&[plot(4, 0, y as i16), plot(5, (y * 7 % w) as i16, y as i16)].concat());
        }

        let black = vec![Rgb222::BLACK; usize::from(w)];
        let mut expected = screen_pixels(&mut vdp);

        // VDU 23, 7, 1, 3, 1: the screen up a pixel.
        vdp.write_vdu(&[23, 7, 1, 3, 1]);
        expected.remove(0);
        expected.push(black.clone());
        assert_eq!(screen_pixels(&mut vdp), expected);
        assert_eq!(vdp.hal().row_moves, 1);

        // VDU 23, 7, 1, 2, 8: down 8 pixels.
        vdp.write_vdu(&[23, 7, 1, 2, 8]);
        expected.truncate(usize::from(h) - 8);
        expected.splice(0..0, vec![black.clone(); 8]);
        assert_eq!(screen_pixels(&mut vdp), expected);
        assert_eq!(vdp.hal().row_moves, 2);

        // A text viewport across the screen, rows 2 to 5 (8x8 font): only
        // its rows move.
        vdp.write_vdu(&[28, 0, 5, (w / 8 - 1) as u8, 2]);
        vdp.write_vdu(&[23, 7, 0, 3, 3]);
        let band = expected[19..48].to_vec();
        expected.splice(16..45, band);
        expected[45..48].fill(black.clone());
        assert_eq!(screen_pixels(&mut vdp), expected);
        assert_eq!(vdp.hal().row_moves, 3);

        // Narrower than the screen: a copy, not a row move.
        vdp.write_vdu(&[28, 1, 5, 4, 2]);
        vdp.write_vdu(&[23, 7, 0, 2, 2]);
        for y in (18..48).rev() {
            let moved = expected[y - 2][8..40].to_vec();
            expected[y][8..40].copy_from_slice(&moved);
        }
        for row in &mut expected[16..18] {
            row[8..40].fill(Rgb222::BLACK);
        }
        assert_eq!(screen_pixels(&mut vdp), expected);
        assert_eq!(vdp.hal().row_moves, 3);
    }

    #[test]
    fn plotting_modes() {
        let mut vdp = pixel_coords_vdp();

        // GCOL 3 (XOR) twice over the same rectangle restores it.
        vdp.write_vdu(&[18, 3, 9]);
        let rect = [plot(4, 0, 0), plot(101, 3, 0)].concat();
        vdp.write_vdu(&rect);
        assert_eq!(lit(&mut vdp, 0, 0, 10), [0, 1, 2, 3]);
        vdp.write_vdu(&rect);
        assert!(lit(&mut vdp, 0, 0, 10).is_empty());

        // PLOT 103 (background colour, GCOL 0 on 128+): blue.
        vdp.write_vdu(&[18, 0, 128 + 12]);
        vdp.write_vdu(&[plot(4, 0, 0), plot(103, 1, 0)].concat());
        assert_eq!(vdp.hal().pixel(1, 0), vdp.logical_colour(12));

        // PLOT 102 (logical inverse) turns black white.
        vdp.write_vdu(&[plot(4, 5, 0), plot(102, 5, 0)].concat());
        assert_eq!(vdp.hal().pixel(5, 0), Rgb222::WHITE);
    }

    #[test]
    fn origin_moves_plots() {
        let mut vdp = pixel_coords_vdp();
        vdp.write_vdu(&[&[29][..], &le(50), &le(60)].concat());
        vdp.write_vdu(&plot(69, 1, 2));
        assert_eq!(lit(&mut vdp, 62, 0, 100), [51]);
    }

    #[test]
    fn circles_ellipses_and_thick_lines() {
        let mut vdp = pixel_coords_vdp();
        let v = |r: std::ops::RangeInclusive<u16>| r.collect::<Vec<_>>();

        // MOVE 50,50: PLOT &91, 2,0 (radius 2, relative): circle outline.
        vdp.write_vdu(&[plot(4, 50, 50), plot(0x91, 2, 0)].concat());
        assert_eq!(lit(&mut vdp, 48, 40, 60), [49, 50, 51]);
        assert_eq!(lit(&mut vdp, 50, 40, 60), [48, 52]);
        assert_eq!(lit(&mut vdp, 52, 40, 60), [49, 50, 51]);

        // PLOT &99: filled.
        vdp.write_vdu(&[plot(4, 80, 50), plot(0x99, 2, 0)].concat());
        assert_eq!(lit(&mut vdp, 48, 70, 90), v(79..=81));
        assert_eq!(lit(&mut vdp, 49, 70, 90), v(78..=82));

        // Ellipse: centre, a point level with the edge, the top.
        vdp.write_vdu(&[plot(4, 120, 50), plot(4, 125, 50), plot(0xC5, 120, 52)].concat());
        assert_eq!(lit(&mut vdp, 48, 110, 130), [119, 120, 121]);
        assert_eq!(lit(&mut vdp, 49, 110, 130), [116, 117, 118, 122, 123, 124]);
        assert_eq!(lit(&mut vdp, 50, 110, 130), [115, 125]);

        // VDU 23, 23, 3: a thickness of 3 draws 4 rows.
        vdp.write_vdu(&[&[23, 23, 3][..], &plot(4, 10, 100), &plot(5, 20, 100)].concat());
        for y in 98..=103 {
            let want = if (99..=102).contains(&y) {
                v(10..=19)
            } else {
                vec![]
            };
            assert_eq!(lit(&mut vdp, y, 0, 30), want, "row {y}");
        }
    }

    #[test]
    fn fills_and_copies() {
        let mut vdp = pixel_coords_vdp();
        let v = |r: std::ops::RangeInclusive<u16>| r.collect::<Vec<_>>();

        // A box outline from 10,10 to 20,20.
        let mut outline = plot(4, 10, 10);
        for (x, y) in [(20, 10), (20, 20), (10, 20), (10, 10)] {
            outline.extend(plot(5, x, y));
        }
        vdp.write_vdu(&outline);

        // PLOT &85: flood fill over the background, inside only.
        vdp.write_vdu(&[&[18, 0, 2][..], &plot(0x85, 15, 15)].concat());
        assert_eq!(lit(&mut vdp, 15, 0, 30), v(10..=20));
        assert_eq!(vdp.hal().pixel(15, 15), vdp.logical_colour(2));
        assert!(lit(&mut vdp, 25, 0, 30).is_empty());

        // PLOT &4D: line fill left and right over the background, from
        // 50,30; then the graphics cursor is at the right end.
        vdp.write_vdu(&[plot(4, 0, 30), plot(69, 40, 30), plot(69, 60, 30)].concat());
        vdp.write_vdu(&plot(0x4D, 50, 30));
        assert_eq!(lit(&mut vdp, 30, 0, 70), v(40..=60));
        assert_eq!(vdp.graphics.p1, (59, 30));

        // PLOT &BD: move the box's top left 3x3 to 100,100 (bottom left).
        vdp.write_vdu(&[plot(4, 10, 10), plot(4, 12, 12), plot(0xBD, 100, 102)].concat());
        assert_eq!(lit(&mut vdp, 100, 90, 110), [100, 101, 102]);
        assert_eq!(vdp.hal().pixel(101, 101), vdp.logical_colour(2));
        assert!(lit(&mut vdp, 11, 10, 12).is_empty());
        assert_eq!(lit(&mut vdp, 11, 13, 13), [13]);
    }

    #[test]
    fn graphics_cursor_text() {
        let mut vdp = pixel_coords_vdp();
        // VDU 5, then "A" at 100,50: drawn below and right of the point,
        // in the graphics colour, with no background.
        vdp.write_vdu(&[&[5, 18, 0, 2][..], &plot(4, 100, 50), b"AA"].concat());

        let fg = vdp.logical_colour(2);
        let a = |vdp: &mut RustyVdp<TestHal>, x0: u16| {
            (50..58)
                .flat_map(|y| (x0..x0 + 8).map(move |x| (x, y)))
                .filter(|&(x, y)| vdp.hal().pixel(x, y) == fg)
                .count()
        };

        assert!(a(&mut vdp, 100) > 10);
        assert_eq!(a(&mut vdp, 100), a(&mut vdp, 108));
        assert_eq!(vdp.graphics.p1, (116, 50));

        // A graphics viewport: text wraps within it.
        vdp.write_vdu(
            &[
                &[24, 200, 0, 200, 0, 215, 0, 100, 0][..],
                &plot(4, 200, 100),
                b"ABC",
            ]
            .concat(),
        );
        assert_eq!(vdp.graphics.p1, (208, 108));

        // VDU 8 then a space is a backspace: the cell is cleared.
        vdp.write_vdu(&[8, 32]);
        assert!((108..116).all(|y| lit(&mut vdp, y, 200, 215).is_empty()));
        assert!(!lit(&mut vdp, 101, 200, 215).is_empty());

        // VDU 4: the text cursor again.
        vdp.write_vdu(&[4]);
        assert!(!vdp.text.graphics_cursor);
    }

    #[test]
    fn bitmaps_drawn_and_captured() {
        let mut vdp = pixel_coords_vdp();
        let red = Rgb222::from_levels(3, 0, 0);

        // Bitmap 0: 2x1 RGBA8888, red then transparent.
        vdp.write_vdu(&[
            23, 27, 0, 0, 23, 27, 1, 2, 0, 1, 0, 255, 0, 0, 255, 0, 255, 0, 0,
        ]);
        vdp.write_vdu(&[23, 27, 3, 10, 0, 20, 0]);
        assert_eq!(vdp.hal().pixel(10, 20), red);
        assert_eq!(vdp.hal().pixel(11, 20), Rgb222::BLACK);

        // PLOT &ED at 30,40 (top left, in screen pixels).
        vdp.write_vdu(&plot(0xED, 30, 40));
        assert_eq!(vdp.hal().pixel(30, 40), red);

        // Capture 30,40 - 31,40 as bitmap 1 (RGBA2222), draw it at 50,50.
        vdp.write_vdu(&[plot(4, 30, 40), plot(4, 31, 40)].concat());
        vdp.write_vdu(&[23, 27, 1, 1, 0, 0, 0, 23, 27, 0, 1, 23, 27, 3, 50, 0, 50, 0]);
        assert_eq!(vdp.hal().pixel(50, 50), red);
        let data = vdp.buffers.get(0xFA01).unwrap()[0].to_vec();
        assert_eq!(data, [0xc3, 0xc0]);

        // A buffer of the wrong length makes no bitmap.
        vdp.write_vdu(&[23, 0, 0xa0, 0, 1, 0, 3, 0, 1, 2, 3]);
        vdp.write_vdu(&[23, 27, 0x20, 0, 1, 23, 27, 0x21, 2, 0, 1, 0, 1]);
        assert!(vdp.bitmap(0x100).is_none());

        // Clearing a buffer removes its bitmap.
        vdp.write_vdu(&[23, 0, 0xa0, 0x01, 0xfa, 2]);
        assert!(vdp.bitmap(0xFA01).is_none());
    }

    #[test]
    fn sprites_drawn_over_and_restored() {
        let mut vdp = pixel_coords_vdp();
        let red = Rgb222::from_levels(3, 0, 0);
        let blue = vdp.logical_colour(4);

        // A blue background, and bitmap 0: 2x2 red.
        vdp.write_vdu(&[18, 0, 132, 16]);
        vdp.write_vdu(&[23, 27, 0, 0, 23, 27, 2, 2, 0, 2, 0, 255, 0, 0, 255]);

        // Sprite 0 with that frame at 10,10, shown, 1 sprite active.
        vdp.write_vdu(&[
            23, 27, 4, 0, 23, 27, 5, 23, 27, 6, 0, 23, 27, 13, 10, 0, 10, 0,
        ]);
        vdp.write_vdu(&[23, 27, 11, 23, 27, 7, 1]);
        assert_eq!(vdp.hal().pixel(11, 11), red);

        // Drawing under it: the sprite stays on top.
        vdp.write_vdu(&[18, 0, 2, 25, 4, 0, 0, 10, 0, 25, 5, 100, 0, 10, 0]);
        assert_eq!(vdp.hal().pixel(10, 10), red);
        assert_eq!(vdp.hal().pixel(20, 10), vdp.logical_colour(2));

        // Moved and refreshed: the line comes back where it was.
        vdp.write_vdu(&[23, 27, 13, 50, 0, 50, 0, 23, 27, 15]);
        assert_eq!(vdp.hal().pixel(10, 10), vdp.logical_colour(2));
        assert_eq!(vdp.hal().pixel(11, 11), blue);
        assert_eq!(vdp.hal().pixel(50, 50), red);

        // Remaking bitmap 0 takes the frame away.
        vdp.write_vdu(&[23, 27, 2, 1, 0, 1, 0, 0, 0, 255, 255, 23, 27, 15]);
        assert_eq!(vdp.hal().pixel(50, 50), blue);
        assert!(vdp.sprites.list[0].frames.is_empty());
    }

    #[test]
    fn hardware_sprites() {
        let mut vdp = pixel_coords_vdp();
        let red = Rgb222::from_levels(3, 0, 0);
        let blue = vdp.logical_colour(4);

        vdp.write_vdu(&[18, 0, 132, 16]);
        vdp.write_vdu(&[23, 27, 0, 0, 23, 27, 2, 2, 0, 2, 0, 255, 0, 0, 255]);
        vdp.write_vdu(&[
            23, 27, 4, 0, 23, 27, 5, 23, 27, 6, 0, 23, 27, 13, 10, 0, 10, 0,
        ]);

        // Without test flag 2, command 19 does nothing.
        vdp.write_vdu(&[23, 27, 19, 23, 27, 11, 23, 27, 7, 1]);
        assert_eq!(vdp.hal().pixel(11, 11), red);
        assert!(vdp.hal().hw_sprites.is_empty());

        // With it, the sprite leaves the framebuffer for the HAL.
        vdp.write_vdu(&[23, 0, 0xF8, 2, 0, 1, 0, 23, 27, 19, 23, 27, 15]);
        assert_eq!(vdp.hal().pixel(11, 11), blue);
        let hw = &vdp.hal().hw_sprites;
        assert_eq!(hw.len(), 1);
        assert_eq!(
            (hw[0].x, hw[0].y, hw[0].width, hw[0].height),
            (10, 10, 2, 2)
        );
        assert!(hw[0].rgba8888 && !hw[0].xor);
        assert_eq!(hw[0].pixel(3), Some(red));

        // Moving it needs no refresh.
        vdp.write_vdu(&[23, 27, 13, 50, 0, 40, 0]);
        assert_eq!(
            (vdp.hal().hw_sprites[0].x, vdp.hal().hw_sprites[0].y),
            (50, 40)
        );

        // Hidden, it goes; shown, it is back.
        vdp.write_vdu(&[23, 27, 12]);
        assert!(vdp.hal().hw_sprites.is_empty());
        vdp.write_vdu(&[23, 27, 11]);
        assert_eq!(vdp.hal().hw_sprites.len(), 1);

        // A plotting mode makes it software again, drawn at the refresh.
        vdp.write_vdu(&[23, 27, 18, 3, 23, 27, 15]);
        assert!(vdp.hal().hw_sprites.is_empty());
        assert!(!vdp.sprites.list[0].hardware);
        assert_ne!(vdp.hal().pixel(51, 41), blue);

        // Hardware again, then software (20).
        vdp.write_vdu(&[23, 27, 18, 0, 23, 27, 19, 23, 27, 15]);
        assert_eq!(vdp.hal().hw_sprites.len(), 1);
        assert_eq!(vdp.hal().pixel(51, 41), blue);
        vdp.write_vdu(&[23, 27, 20, 23, 27, 15]);
        assert!(vdp.hal().hw_sprites.is_empty());
        assert_eq!(vdp.hal().pixel(51, 41), red);

        // VDP variable &0400: sprites are hardware after a reset.
        vdp.write_vdu(&[23, 0, 0xF8, 0, 4, 1, 0, 23, 27, 17]);
        assert!(vdp.sprites.list[0].hardware);
        vdp.write_vdu(&[23, 27, 4, 9, 23, 27, 6, 0, 23, 27, 11, 23, 27, 7, 10]);
        assert!(vdp.sprites.list[9].hardware);
        assert_eq!(vdp.hal().hw_sprites.len(), 1);

        vdp.write_vdu(&[22, 8]);
        // CLS (here in a mode change) takes all sprites off the screen.
        assert!(vdp.hal().hw_sprites.is_empty());
        vdp.write_vdu(&[23, 27, 7, 10]);
        assert_eq!(vdp.hal().hw_sprites.len(), 1);
    }

    #[test]
    fn copper() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[22, 1]); // 4 colours
        let red = Rgb222::from_levels(3, 0, 0);
        let green = Rgb222::from_levels(0, 3, 0);
        let default: Vec<Rgb222> = [0x00, 0x30, 0x3C, 0x3F].map(Rgb222::new).to_vec();

        // Enabled by VDP variable &0310.
        vdp.write_vdu(&[23, 0, 0xF8, 0x10, 0x03, 1, 0]);

        // Palette 1, entry 0 red: not shown until the signal list uses it.
        vdp.write_vdu(&[23, 0, 0xC4, 0, 1, 0, 23, 0, 0xC4, 2, 1, 0, 4, 255, 0, 0]);
        assert!(vdp.hal().bands.is_empty());
        assert_eq!(vdp.hal().hw_palette, default);

        // Buffer 5: 100 rows of palette 1, 50 of 0, then palette 2, which
        // does not exist (so 0).
        let mut v = vec![23, 0, 0xA0, 5, 0, 0, 12, 0];
        v.extend([100, 0, 1, 0, 50, 0, 0, 0, 0, 0, 2, 0]);
        vdp.write_vdu(&v);
        vdp.write_vdu(&[23, 0, 0xC4, 3, 5, 0]);

        let mut p1 = default.clone();
        p1[0] = red;
        assert_eq!(
            vdp.hal().bands,
            [
                (100, p1.clone()),
                (150, default.clone()),
                (150, default.clone())
            ]
        );

        // VDU 19 changes palette 0 only.
        vdp.write_vdu(&[19, 2, 2, 0, 0, 0]);
        let mut p0 = default.clone();
        p0[2] = Rgb222::new(0x02);
        assert_eq!(vdp.hal().bands[0].1, p1);
        assert_eq!(vdp.hal().bands[1].1, p0);

        // Palette 0 through the copper: the logical colour stays.
        vdp.write_vdu(&[23, 0, 0xC4, 2, 0, 0, 1, 0, 255, 0]);
        assert_eq!(vdp.hal().bands[1].1[1], green);
        assert_eq!(vdp.logical_colour(1), Rgb222::new(0x30));

        // Deleting palette 1 sends its band back to palette 0.
        vdp.write_vdu(&[23, 0, 0xC4, 1, 1, 0]);
        assert!(vdp.hal().bands.is_empty());
        assert_eq!(vdp.hal().hw_palette[1], green);

        // Reset the list, make palette 3 and show it everywhere.
        vdp.write_vdu(&[23, 0, 0xC4, 4, 23, 0, 0xC4, 2, 3, 0, 1, 0, 0, 255]);
        let v = [23, 0, 0xA0, 6, 0, 0, 4, 0, 0, 0, 3, 0];
        vdp.write_vdu(&v);
        vdp.write_vdu(&[23, 0, 0xC4, 3, 6, 0]);
        assert!(vdp.hal().bands.is_empty());
        assert_eq!(vdp.hal().hw_palette[1], Rgb222::from_levels(0, 0, 3));

        // A mode change resets it all.
        vdp.write_vdu(&[22, 1]);
        assert_eq!(vdp.hal().hw_palette, default);
        assert!(vdp.copper.palettes_is_empty());

        // In 64 colours, arguments are read but nothing is done.
        vdp.write_vdu(&[22, 8, 23, 0, 0xC4, 2, 1, 0, 4, 255, 0, 0, b'A']);
        assert!(vdp.copper.palettes_is_empty());
        assert_eq!(text(&mut vdp)[0], "A");

        // Disabled, nothing after the command is read.
        vdp.write_vdu(&[23, 0, 0xF9, 0x10, 0x03, 23, 0, 0xC4, b'B']);
        assert_eq!(text(&mut vdp)[0], "AB");
    }

    #[test]
    fn bitmaps_transformed() {
        let mut vdp = pixel_coords_vdp();
        let red = Rgb222::from_levels(3, 0, 0);
        let f = |x: f32| x.to_le_bytes();

        // Test flag 1; bitmap 0: 2x1, red then transparent.
        vdp.write_vdu(&[23, 0, 0xF8, 1, 0, 1, 0]);
        vdp.write_vdu(&[
            23, 27, 0, 0, 23, 27, 1, 2, 0, 1, 0, 255, 0, 0, 255, 0, 0, 0, 0,
        ]);

        // Buffer 9: scale by 3, 2. Drawn through it at 10, 10.
        let mut v = vec![23, 0, 0xA0, 9, 0, 0x20, 5, 0];
        v.extend(f(3.0));
        v.extend(f(2.0));
        vdp.write_vdu(&v);
        vdp.write_vdu(&[23, 0, 0x96, 1, 9, 0, 25, 0xED, 10, 0, 10, 0]);

        for (x, y) in [(10, 10), (12, 11)] {
            assert_eq!(vdp.hal().pixel(x, y), red);
        }
        assert_ne!(vdp.hal().pixel(13, 10), red);
        assert_ne!(vdp.hal().pixel(10, 12), red);

        // The inverse was added to the buffer.
        assert_eq!(vdp.buffers.get(9).map(<[_]>::len), Some(2));

        // Bitmap 1 made from bitmap 0 through it, resized: 7x3 RGBA2222.
        vdp.write_vdu(&[23, 0, 0xA0, 1, 0xFA, 0x28, 1, 9, 0, 0, 0xFA]);
        let b = vdp.bitmaps.get(&0xFA01).unwrap();
        assert_eq!(
            (b.width, b.height, b.format),
            (7, 3, bitmaps::Format::Rgba2222)
        );
        assert_eq!(b.data.get(2), Some(0xC3));
        assert_eq!(b.data.get(3), Some(0));
    }

    #[test]
    fn sprite_reset_clears_the_screen_and_is_consumed() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(b"Hi");

        // VDU 23, 27, 16 then a graphics colour, which must not be seen
        // as CLG (VDU 16).
        vdp.write_vdu(&[18, 0, 128 + 9, 23, 27, 16]);
        assert!(text(&mut vdp).iter().all(|l| l.trim().is_empty()));
        assert_eq!(vdp.hal().pixel(100, 100), Rgb222::BLACK);
        assert_eq!(vdp.text().cursor, (0, 0));
    }

    /// Render `ms` of audio at the default rate.
    fn render_ms(vdp: &RustyVdp<TestHal>, ms: u32) -> Vec<u8> {
        let mut out = vec![0; (ms * audio::DEFAULT_SAMPLE_RATE).div_ceil(1000) as usize];
        vdp.audio_source().render(&mut out);
        out
    }

    /// Whether any sample in `out` is not silence.
    fn audible(out: &[u8]) -> bool {
        out.iter().any(|&s| s != audio::SILENCE)
    }

    /// Take the bytes sent to MOS so far.
    fn sent(vdp: &mut RustyVdp<TestHal>) -> Vec<u8> {
        std::mem::take(&mut vdp.hal().vdp_tx)
    }

    #[test]
    fn boot_starts_audio_output() {
        let mut vdp = vdp_with_input(&[]);
        assert!(!vdp.hal().audio_started);
        vdp.boot();
        assert!(vdp.hal().audio_started);
    }

    #[test]
    fn bell_plays_750hz_for_125ms() {
        let mut vdp = vdp_with_input(&[]);
        vdp.write_vdu(&[7]);
        assert!(sent(&mut vdp).is_empty(), "no reply to VDU 7");

        let out = render_ms(&vdp, 120);
        // Volume 100 square wave, then master volume 100.
        let high = (127 * 100 / 127 * 100 / 127 + 127) as u8;
        assert_eq!(out.iter().copied().max(), Some(high));

        // 750 Hz: 90 cycles in 120 ms, two edges each.
        let edges = out.windows(2).filter(|w| w[0] != w[1]).count();
        assert!((178..=182).contains(&edges), "{edges} edges");

        // It started at 1 ms, so ends at 126 ms.
        assert!(audible(&render_ms(&vdp, 5)));
        render_ms(&vdp, 2);
        assert!(!audible(&render_ms(&vdp, 10)));
    }

    #[test]
    fn audio_commands_reply_with_status() {
        let mut vdp = vdp_with_input(&[]);
        // Play channel 1: volume 64, 440 Hz, 50 ms.
        vdp.write_vdu(&[23, 0, 0x85, 1, 0, 64, 0xB8, 1, 50, 0]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 1, 1]);

        // Busy: refused.
        vdp.write_vdu(&[23, 0, 0x85, 1, 0, 64, 0xB8, 1, 50, 0]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 1, 0]);

        render_ms(&vdp, 10);
        vdp.write_vdu(&[23, 0, 0x85, 1, 1]);
        assert_eq!(
            sent(&mut vdp),
            [0x85, 2, 1, audio::STATUS_ACTIVE | audio::STATUS_PLAYING]
        );

        render_ms(&vdp, 50);
        vdp.write_vdu(&[23, 0, 0x85, 1, 1]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 1, 0]);

        // Channel 5 is not enabled until asked for.
        vdp.write_vdu(&[23, 0, 0x85, 5, 1]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 5, 255]);
        vdp.write_vdu(&[23, 0, 0x85, 5, 8, 23, 0, 0x85, 5, 1]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 5, 1, 0x85, 2, 5, 0]);

        // Master volume.
        vdp.write_vdu(&[23, 0, 0x85, 255, 2, 255]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 255, 100]);

        // Unknown commands get no reply.
        vdp.write_vdu(&[23, 0, 0x85, 0, 99]);
        assert!(sent(&mut vdp).is_empty());
    }

    #[test]
    fn envelope_arguments_are_consumed() {
        let mut vdp = vdp_with_input(&[]);
        // ADSR on channel 0, then a multi-phase one, then a stepped
        // frequency envelope: each replies 1, leaving the stream in sync.
        vdp.write_vdu(&[23, 0, 0x85, 0, 6, 1, 10, 0, 20, 0, 64, 30, 0]);
        vdp.write_vdu(&[23, 0, 0x85, 0, 6, 2, 1, 127, 10, 0, 0, 1, 0, 20, 0]);
        vdp.write_vdu(&[23, 0, 0x85, 0, 7, 1, 1, 3, 10, 0, 0xF6, 0xFF, 5, 0]);

        vdp.write_vdu(&[23, 0, 0x85, 0, 1]);
        let status = audio::STATUS_HAS_VOLUME_ENVELOPE | audio::STATUS_HAS_FREQUENCY_ENVELOPE;
        assert_eq!(
            sent(&mut vdp),
            [
                0x85, 2, 0, 1, 0x85, 2, 0, 1, 0x85, 2, 0, 1, 0x85, 2, 0, status
            ]
        );
    }

    #[test]
    fn sample_loaded_from_vdu_plays() {
        let mut vdp = vdp_with_input(&[]);
        // Load sample -1 (channel byte 255): 4 bytes of signed data.
        vdp.write_vdu(&[23, 0, 0x85, 255, 5, 0, 4, 0, 0, 50, 50, 50, 50]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 255, 1]);
        assert!(vdp.buffers.get(0xFB00).is_some());

        // Waveform -1 on channel 0, then play it once through (duration 0).
        vdp.write_vdu(&[23, 0, 0x85, 0, 4, 255]);
        vdp.write_vdu(&[23, 0, 0x85, 0, 0, 127, 0, 0, 0, 0]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 0, 1, 0x85, 2, 0, 1]);
        let out = render_ms(&vdp, 2);
        assert_eq!(out[16], (50 * 100 / 127 + 127) as u8);

        // Clearing the buffer clears the sample.
        vdp.write_vdu(&[23, 0, 0xA0, 0x00, 0xFB, 2]);
        vdp.write_vdu(&[23, 0, 0x85, 1, 4, 255]);
        assert_eq!(sent(&mut vdp), [0x85, 2, 1, 0]);
    }

    #[test]
    fn sample_from_buffer_with_rate_and_tuning() {
        let mut vdp = vdp_with_input(&[]);
        // Two blocks written to buffer 0x1234, unsigned.
        vdp.write_vdu(&[23, 0, 0xA0, 0x34, 0x12, 0, 2, 0, 128, 255]);
        vdp.write_vdu(&[23, 0, 0xA0, 0x34, 0x12, 0, 1, 0, 0]);
        assert_eq!(vdp.buffers.get(0x1234).map(<[_]>::len), Some(2));

        // Format: unsigned | with rate (8000 Hz) | tuneable.
        vdp.write_vdu(&[23, 0, 0x85, 0, 5, 2, 0x34, 0x12, 1 | 8 | 16, 0x40, 0x1F]);
        // Missing buffer: 0.
        vdp.write_vdu(&[23, 0, 0x85, 0, 5, 2, 0x35, 0x12, 0]);
        // Base frequency by buffer ID.
        vdp.write_vdu(&[23, 0, 0x85, 0, 5, 4, 0x34, 0x12, 0x10, 0x01]);
        vdp.write_vdu(&[23, 0, 0x85, 0, 4, 8, 0x34, 0x12]);

        assert_eq!(
            sent(&mut vdp),
            [0x85, 2, 0, 1, 0x85, 2, 0, 0, 0x85, 2, 0, 1, 0x85, 2, 0, 1]
        );
    }

    /// `VDU 23, 0, &A0, id; command, args...`
    fn buf(id: u16, command: u8, args: &[u8]) -> Vec<u8> {
        let [lo, hi] = id.to_le_bytes();
        [&[23, 0, 0xA0, lo, hi, command][..], args].concat()
    }

    /// Write `data` to buffer `id`.
    fn bwrite(id: u16, data: &[u8]) -> Vec<u8> {
        let len = (data.len() as u16).to_le_bytes();
        buf(id, 0, &[&len[..], data].concat())
    }

    fn first_line(vdp: &mut RustyVdp<TestHal>) -> String {
        text(vdp)[0].trim_end().to_string()
    }

    #[test]
    fn buffered_calls_jumps_and_returns() {
        let mut vdp = booted_vdp(&[]);

        // A call returns; a jump does not; a jump to 65535 ends the buffer.
        vdp.write_vdu(&bwrite(2, b"B"));
        vdp.write_vdu(&bwrite(1, &[b"A", &buf(2, 1, &[])[..], b"C"].concat()));
        vdp.write_vdu(&buf(1, 1, &[]));
        vdp.write_vdu(b"D");

        vdp.write_vdu(&bwrite(4, b"y"));
        vdp.write_vdu(&bwrite(3, &[b"x", &buf(4, 7, &[])[..], b"never"].concat()));
        vdp.write_vdu(&buf(3, 1, &[]));

        vdp.write_vdu(&bwrite(5, &[b"p", &buf(65535, 7, &[])[..], b"q"].concat()));
        vdp.write_vdu(&buf(5, 1, &[]));

        // A call at an offset (24 bits).
        vdp.write_vdu(&bwrite(6, b"hello"));
        vdp.write_vdu(&buf(6, 0x0B, &[3, 0, 0]));

        assert_eq!(first_line(&mut vdp), "ABCDxyplo");
    }

    #[test]
    fn buffered_loop_with_conditional_jump() {
        let mut vdp = booted_vdp(&[]);

        // Print "x", count buffer 21 down, and jump back while it is not 0.
        // As agon-vdp, a byte b read from a buffer for a condition is
        // b - 256 (only 255 reads as no value), so the loop runs for 3, 2,
        // 1 and 0 and stops at 255.
        vdp.write_vdu(&bwrite(21, &[3]));

        let body = [
            &b"x"[..],
            &buf(21, 5, &[3, 0, 0, 255]),
            &buf(20, 8, &[3, 21, 0, 0, 0, 0]),
        ]
        .concat();

        vdp.write_vdu(&bwrite(20, &body));
        vdp.write_vdu(&buf(20, 1, &[]));
        assert_eq!(first_line(&mut vdp), "xxxx");

        // A condition on a VDP variable: set (even to 0), then cleared.
        vdp.write_vdu(&bwrite(1, b"V"));
        vdp.write_vdu(&[23, 0, 0xF8, 0, 0x0F, 0, 0]);
        vdp.write_vdu(&buf(1, 6, &[0x40, 0, 0x0F]));
        vdp.write_vdu(&buf(1, 6, &[0x42, 0, 0x0F, 0]));
        vdp.write_vdu(&[23, 0, 0xF9, 0, 0x0F]);
        vdp.write_vdu(&buf(1, 6, &[0x40, 0, 0x0F]));
        vdp.write_vdu(&buf(1, 6, &[0x41, 0, 0x0F]));
        assert_eq!(first_line(&mut vdp), "xxxxVVV");
    }

    #[test]
    fn output_to_a_buffer_and_packet_callbacks() {
        let mut vdp = booted_vdp(&[]);
        sent(&mut vdp);

        // A cursor position packet into buffer 30, from within a call.
        vdp.write_vdu(&buf(30, 3, &[6, 0]));
        let redirect = [&buf(30, 4, &[])[..], &[23, 0, 0x82], &buf(0, 4, &[])].concat();
        vdp.write_vdu(&bwrite(31, &redirect));
        vdp.write_vdu(&buf(31, 1, &[]));

        assert!(sent(&mut vdp).is_empty());
        let out = vdp.buffers.get(30).unwrap()[0].to_vec();
        assert_eq!(out, [0x82, 2, 0, 0, 0, 0]);

        // Buffer 32 runs after each cursor packet; the next packet is
        // suppressed by VDP variable &0103.
        vdp.write_vdu(&bwrite(32, b"S"));
        vdp.write_vdu(&buf(32, 0x50, &[0x82, 0x01]));
        vdp.write_vdu(&[23, 0, 0x82]);
        assert_eq!(sent(&mut vdp), [0x82, 2, 0, 0]);

        vdp.write_vdu(&[23, 0, 0xF8, 3, 1, 1, 0, 23, 0, 0x82]);
        assert!(sent(&mut vdp).is_empty());
        assert_eq!(first_line(&mut vdp), "S");
    }

    #[test]
    fn mode_and_palette_callbacks() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&bwrite(1, b"M"));
        vdp.write_vdu(&bwrite(2, b"P"));
        vdp.write_vdu(&buf(1, 0x50, &[1, 0]));
        vdp.write_vdu(&buf(2, 0x50, &[4, 0]));
        vdp.write_vdu(&buf(2, 0x50, &[0, 0]));

        vdp.write_vdu(&[22, 8, 19, 1, 2, 0, 0, 0, 20]);
        assert_eq!(first_line(&mut vdp), "MPP");

        // A mode change removes the vsync callbacks.
        assert!(vdp.buffers.callbacks(0).is_empty());

        // A callback to a buffer that has gone is removed when called.
        vdp.write_vdu(&buf(99, 0x50, &[4, 0]));
        vdp.write_vdu(&buf(2, 2, &[]));
        vdp.write_vdu(&[20]);
        assert!(vdp.buffers.callbacks(4).is_empty());
        vdp.write_vdu(&buf(2, 0x51, &[4, 0]));
    }

    #[test]
    fn adjust_with_carry_and_shared_blocks() {
        let mut vdp = booted_vdp(&[]);

        // Add 1 to each of 2 bytes with carry: the carry goes after them.
        vdp.write_vdu(&bwrite(40, &[0xFF, 0xFF, 7, 7]));
        vdp.write_vdu(&buf(40, 5, &[0x44, 0, 0, 2, 0, 1]));
        assert_eq!(vdp.buffers.get(40).unwrap()[0].to_vec(), [0, 1, 1, 7]);

        // A 24-bit little-endian add of buffer 41 into buffer 40: no carry
        // out of the top byte.
        vdp.write_vdu(&bwrite(41, &[1, 0xFF, 0, 0]));
        vdp.write_vdu(&buf(40, 5, &[0xE4, 0, 0, 3, 0, 41, 0, 0, 0]));
        assert_eq!(vdp.buffers.get(40).unwrap()[0].to_vec(), [1, 0, 2, 0]);

        // Blocks copied by reference are shared.
        vdp.write_vdu(&buf(42, 0x19, &[40, 0, 0xFF, 0xFF]));
        vdp.write_vdu(&buf(42, 5, &[2, 3, 0, 9]));
        assert_eq!(vdp.buffers.get(40).unwrap()[0].to_vec(), [1, 0, 2, 9]);

        // A VDP variable read into a buffer, big-endian.
        vdp.write_vdu(&[23, 0, 0xF8, 0, 0x0F, 0x34, 0x12]);
        vdp.write_vdu(&buf(40, 0x30, &[0x81, 0, 0, 0, 0x0F]));
        assert_eq!(vdp.buffers.get(42).unwrap()[0].to_vec(), [0x12, 0x34, 2, 9]);
    }

    #[test]
    fn buffer_calls_nested_too_deeply_are_skipped() {
        let mut vdp = booted_vdp(&[]);

        // Buffers 0-299 each print a letter, call the next and print again:
        // 256 can be nested.
        for i in 0..300u16 {
            let call = if i < 299 { buf(i + 1, 1, &[]) } else { vec![] };
            vdp.write_vdu(&bwrite(i, &[&[b'a'][..], &call, b"z"].concat()));
        }

        vdp.write_vdu(&buf(0, 1, &[]));
        let printed: String = text(&mut vdp).concat();
        assert_eq!(printed.matches('a').count(), 256);
        assert_eq!(printed.matches('z').count(), 256);
        assert!(vdp.call_stack.is_empty());
    }

    /// Run `process_next` until the VDP has read all its VDPSerial input,
    /// or `limit` times.
    fn process_all(vdp: &mut RustyVdp<TestHal>, limit: usize) {
        for _ in 0..limit {
            if vdp.hal().vdp_rx.is_empty() && vdp.injected.is_empty() {
                break;
            }

            vdp.process_next();
        }
    }

    fn lines(n: usize) -> Vec<u8> {
        (0..n)
            .flat_map(|i| format!("L{i}\r\n").into_bytes())
            .collect()
    }

    #[test]
    fn paged_mode_pauses_after_a_page_until_shift() {
        // Mode 8 has 30 rows: the 30th newline pauses, after moving down.
        let mut vdp = booted_vdp(&[]);
        vdp.hal().vdp_rx.extend([14]);
        vdp.hal().vdp_rx.extend(lines(40));
        process_all(&mut vdp, 10_000);
        assert_eq!(vdp.processor_state, ProcessorState::PagedModePaused);

        // The rest of the output waits, unread, for flow control to hold
        // MOS back.
        assert_eq!(vdp.hal().vdp_rx.len(), lines(40).len() - lines(30).len());

        let t = text(&mut vdp);
        assert_eq!(t[0], "L1");
        assert_eq!(t[28], "L29");

        // Shift resumes, for another page.
        vdp.hal().keys.push_back(KeyEvent::down(0x12));
        vdp.process_next();
        assert!(vdp.processor_active());
        process_all(&mut vdp, 10_000);
        assert!(vdp.hal().vdp_rx.is_empty());

        let t = text(&mut vdp);
        assert_eq!(t[0], "L11");
        assert_eq!(t[28], "L39");
    }

    #[test]
    fn escape_ends_a_paged_mode_pause_and_vdu_15_ends_paged_mode() {
        let mut vdp = booted_vdp(&[]);
        vdp.hal().vdp_rx.extend([14]);
        vdp.hal().vdp_rx.extend(lines(31));
        process_all(&mut vdp, 10_000);
        assert!(!vdp.processor_active());

        vdp.hal().keys.push_back(KeyEvent::down(0x76));
        vdp.process_next();
        assert!(vdp.processor_active());

        vdp.hal().vdp_rx.extend([15]);
        vdp.hal().vdp_rx.extend(lines(100));
        process_all(&mut vdp, 10_000);
        assert!(vdp.processor_active());
        assert!(vdp.hal().vdp_rx.is_empty());
    }

    #[test]
    fn temporary_paged_mode_ends_when_idle() {
        let mut vdp = booted_vdp(&[23, 0, 0x9A]);
        process_all(&mut vdp, 100);
        assert_eq!(vdp.text.paged_mode, text::PAGED_TEMP_DISABLED);

        vdp.process_next();
        assert_eq!(vdp.text.paged_mode, text::PAGED_DISABLED);
    }

    /// Put the screen on frame `count`, `ms` milliseconds into it.
    fn set_frame(vdp: &mut RustyVdp<TestHal>, count: u32, ms: u64) {
        vdp.hal().frame = Some(VideoFrame {
            count,
            elapsed: Duration::from_millis(ms),
        });
    }

    #[test]
    fn vsync_callbacks_follow_the_screen() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 1, 0]); // No cursor.
        assert_eq!(vdp.vsync_deadline(), None);

        // Called at the start of the next frame, not at once.
        set_frame(&mut vdp, u32::MAX, 4);
        vdp.write_vdu(&bwrite(1, b"V"));
        vdp.write_vdu(&buf(1, 0x50, &[0, 0]));
        let left = vdp.vsync_deadline().unwrap();
        assert_eq!(left, vdp.frame_duration() - Duration::from_millis(4));
        assert_eq!(first_line(&mut vdp), "");

        // The count wraps.
        set_frame(&mut vdp, 0, 0);
        assert_eq!(vdp.vsync_deadline(), Some(vdp.frame_duration()));
        vdp.vsync_deadline();
        assert_eq!(first_line(&mut vdp), "V");

        // Late: keep looking, but it is not here yet.
        set_frame(&mut vdp, 0, 30);
        let left = vdp.vsync_deadline().unwrap();
        assert!(!left.is_zero() && left < Duration::from_millis(1));
        assert_eq!(first_line(&mut vdp), "V");

        // Once for several frames missed.
        set_frame(&mut vdp, 3, 0);
        vdp.process_next();
        assert_eq!(first_line(&mut vdp), "VV");
        assert!(vdp.hal().precise_timeouts);

        vdp.write_vdu(&buf(1, 0x51, &[0, 0]));
        vdp.process_next();
        assert!(!vdp.hal().precise_timeouts);
    }

    #[test]
    fn waits_for_frames_follow_the_screen() {
        let mut vdp = booted_vdp(&[]);
        set_frame(&mut vdp, 100, 10);

        // The counter: set to 7, then two frames on.
        vdp.write_vdu(&[23, 0, 0xF8, 0x20, 0x10, 7, 0]);
        vdp.write_vdu(&[23, 0, 0xF8, 0x21, 0x10, 0, 0]);
        set_frame(&mut vdp, 102, 0);
        assert_eq!(vdp.vdp_variable(0x1020), Some(9));

        // Wait for 2 frames, leaving VDPSerial unread.
        vdp.write_vdu(&[23, 0, 0xF8, 0x23, 0x10, 2, 0]);
        vdp.hal().vdp_rx.extend(b"A");
        set_frame(&mut vdp, 103, 0);
        vdp.process_next();
        assert_eq!(vdp.vdp_variable(0x1023), Some(1));
        assert_eq!(first_line(&mut vdp), "");
        assert!(vdp.hal().precise_timeouts);

        set_frame(&mut vdp, 104, 0);
        process_all(&mut vdp, 100);
        assert_eq!(vdp.vdp_variable(0x1023), Some(0));
        assert_eq!(first_line(&mut vdp), "A");
        assert!(!vdp.hal().precise_timeouts);

        // The counter goes on through a mode change.
        vdp.write_vdu(&[22, 8]);
        assert_eq!(vdp.vdp_variable(0x1020), Some(11));
    }

    #[test]
    fn inverted_cursor_prints_right_to_left_and_bottom_to_top() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[23, 16, 6, 0, 30]);
        vdp.write_vdu(b"AB\r\nCD");

        let t = text(&mut vdp);
        assert_eq!(t[29], format!("{}BA", " ".repeat(38)));
        assert_eq!(t[28], format!("{}DC", " ".repeat(38)));

        // Directions down columns: the next character is below.
        vdp.write_vdu(&[23, 16, 8, 0, 12]);
        vdp.write_vdu(b"XY");
        let t = text(&mut vdp);
        assert_eq!((t[0].as_str(), t[1].as_str()), ("X", "Y"));

        // MOS is told the size along the cursor's rows.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x86]);
        assert_eq!(vdp.hal().vdp_tx[6..8], [30, 40]);
    }

    #[test]
    fn fonts_from_buffers_change_glyphs_and_cell_size() {
        let mut vdp = booted_vdp(&[]);

        // The system font, with 'A' drawn as 'B'.
        let mut data = font::system_font_bytes(&font::AGON_FONT);
        data.copy_within(8 * 66..8 * 67, 8 * 65);
        vdp.write_vdu(&bwrite(10, &data));
        vdp.write_vdu(&[23, 0, 0x95, 1, 10, 0, 8, 8, 7, 0]);
        vdp.write_vdu(&[23, 0, 0x95, 0, 10, 0, 0]);
        vdp.write_vdu(b"A");
        assert_eq!(text(&mut vdp)[0], "B");

        // Made 16 tall, the screen holds 15 rows of it.
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x95, 2, 10, 0, 1, 16, 0]);
        assert_eq!(vdp.hal().vdp_tx[2..10], [64, 1, 240, 0, 40, 15, 64, 8]);
        assert_eq!(vdp.text.font_size(), (8, 16));

        // Clearing the buffer drops the font, but the context keeps it.
        vdp.write_vdu(&buf(10, 2, &[]));
        assert!(vdp.fonts.is_empty());
        assert_eq!(vdp.text.font_size(), (8, 16));
        vdp.write_vdu(&[23, 0, 0x95, 0, 0xFF, 0xFF, 0]);
        assert_eq!(vdp.text.font_size(), (8, 8));

        // A copy of the system font has its redefined characters.
        vdp.write_vdu(&[23, 0x41, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18]);
        vdp.write_vdu(&[23, 0, 0x95, 5, 11, 0]);
        assert_eq!(vdp.fonts[&11].glyph(0x41), [0x18; 8]);
        assert_eq!(vdp.fonts[&11].point_size, 6);
    }

    #[test]
    fn contexts_save_restore_and_switch_stacks() {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[17, 1, 23, 0, 0xC8, 3, 17, 2]);
        assert_eq!(vdp.text.fg_index, 2);
        vdp.write_vdu(&[23, 0, 0xC8, 4]);
        assert_eq!(vdp.text.fg_index, 1);

        // A new stack starts as a copy; the old one is kept.
        vdp.write_vdu(&[23, 0, 0xC8, 0, 5, 17, 3]);
        assert_eq!(vdp.vdp_variable(0x0230), Some(5));
        vdp.write_vdu(&[23, 0, 0xC8, 0, 0]);
        assert_eq!(vdp.text.fg_index, 1);
        vdp.write_vdu(&[23, 0, 0xC8, 5, 5]);
        assert_eq!(vdp.text.fg_index, 3);
        vdp.write_vdu(&[23, 0, 0xC8, 6]);
        assert_eq!(vdp.text.fg_index, 1);

        // Palette changes reach saved contexts.
        vdp.write_vdu(&[23, 0, 0xC8, 3, 19, 1, 12, 0, 0, 0, 23, 0, 0xC8, 4]);
        assert_eq!(vdp.text.fg, Rgb222::new(12));

        // A mode change keeps only stack 0's top, and cursor behaviour.
        vdp.write_vdu(&[23, 0, 0xC8, 3, 23, 16, 2, 0, 22, 8]);
        assert_eq!(vdp.text.behaviour.0, 2);
        vdp.write_vdu(&[23, 0, 0xC8, 4, 23, 0, 0xC8, 0, 5]);
        assert_eq!(vdp.text.fg_index, 15);
    }

    // Terminal mode (`VDU 23, 0, &FF`).

    fn terminal_vdp(input: &[u8]) -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[23, 0, 0xFF]);
        process_all(&mut vdp, 100);
        vdp.hal().vdp_tx.clear();

        vdp.hal().vdp_rx.extend(input);
        process_all(&mut vdp, 10_000);
        vdp
    }

    fn term_char(vdp: &RustyVdp<TestHal>, x: i32, y: i32) -> u8 {
        vdp.terminal.as_ref().unwrap().cell(x, y).ch()
    }

    #[test]
    fn terminal_mode_takes_bytes_until_quit() {
        use vdu_terminal::TerminalState;

        let mut vdp = terminal_vdp(b"\x1b[2;3HAB\x07");
        assert_eq!(vdp.terminal_state, TerminalState::Enabled);

        // Mode 8, 320x240: the 4x6 font, 80x40.
        let t = vdp.terminal.as_ref().unwrap();
        assert_eq!((t.columns, t.rows), (80, 40));
        assert_eq!(term_char(&vdp, 3, 2), b'A');

        // VDU commands are not run, and nothing is sent.
        assert!(vdp.hal().vdp_tx.is_empty());

        vdp.hal().vdp_rx.extend(b"\x1b_#Q!$");
        process_all(&mut vdp, 1000);
        assert_eq!(vdp.terminal_state, TerminalState::Disabled);
        assert!(vdp.terminal.is_none());

        // The mode is set again: cleared, and MOS told.
        assert!(vdp.hal().vdp_tx.ends_with(&MODE_8_PACKET));

        vdp.hal().vdp_rx.extend(b"hi");
        process_all(&mut vdp, 1000);
        assert_eq!(text(&mut vdp)[0], "hi");
    }

    /// Terminal mode in `mode`, with the cursor off.
    fn terminal_in_mode(mode: u8) -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[22, mode, 23, 0, 0xFF]);
        process_all(&mut vdp, 100);
        vdp.hal().vdp_rx.extend(b"\x1b[?25l");
        process_all(&mut vdp, 100);
        vdp
    }

    #[test]
    fn terminal_text_is_the_same_painted_and_in_spans() {
        // Mode 0's font is 8x19, mode 3's 8x8, and modes 8 and 11's 4x6.
        for mode in [0, 1, 3, 8, 11] {
            let mut painted = terminal_in_mode(mode);
            let mut spans = terminal_in_mode(mode);
            spans.hal().spans_only = true;

            let mut check = |bytes: &[u8]| {
                for vdp in [&mut painted, &mut spans] {
                    vdp.hal().vdp_rx.extend(bytes);
                    process_all(vdp, 10_000);
                }

                let same = painted.hal().framebuffer() == spans.hal().framebuffer();
                assert!(same, "mode {mode}, {}", bytes.escape_ascii());
            };

            // Every mix of bold, faint, italic, underline, inverse and hidden.
            for styles in 0..64u32 {
                let on = [1, 2, 3, 4, 7, 8];
                let sgr: String = (0..6)
                    .filter(|i| styles >> i & 1 != 0)
                    .map(|i| format!(";{}", on[i]))
                    .collect();
                check(format!("\x1b[0;33;44{sgr}mAg#").as_bytes());
            }

            check(b"\x1b[m\x1b[1;75HThe last columns\x1b[99;78Hlast row");
            check(b"\x1b[5h\x1b[?5hreverse\x1b[1mbold\x1b[?5l\x1b[m");
            check(b"\x1b[3;3H\x1b[?25h\x1b[3 qcursor\x1b[5 q\x1b[?25l");

            // No background, after CLEAR.
            check(b"\x1b_GBRUSH0;0;255$\x1b_GFILLRECT0;0;90;90$\x1b_GCLEAR$");
            check(b"\x1b_GBRUSH255;0;0$\x1b_GFILLRECT0;0;90;90$\x1b[Hclear");
        }
    }

    /// `n` bytes or more of terminal sequences, some cut short, and noise.
    fn terminal_noise(seed: u32, n: usize) -> Vec<u8> {
        const ITEMS: [&[u8]; 58] = [
            b"The quick brown fox",
            b"\r\n",
            b"\n\n\n",
            b"\t\x08\x08",
            b"\x1b[31;42m",
            b"\x1b[1;4;95m",
            b"\x1b[0m",
            b"\x1b[38;5;200;48;2;10;200;90m",
            b"\x1b[5;10H",
            b"\x1b[99;99H",
            b"\x1b[H",
            b"\x1b[3A",
            b"\x1b[2\x08;5H",
            b"\x1b[4@",
            b"\x1b[3P",
            b"\x1b[2L",
            b"\x1b[2M",
            b"\x1b[5;12r",
            b"\x1b[12;5r",
            b"\x1b[r",
            b"\x1bM",
            b"\x1bD",
            b"\x1b[2S",
            b"\x1b[3T",
            b"\x1b[J",
            b"\x1b[1K",
            b"\x1b[?K",
            b"\x1b[1\"q",
            b"\x1b[0\"q",
            b"\x1b[?6h",
            b"\x1b[?6l",
            b"\x1b[?1049h",
            b"\x1b[?1049l",
            b"\x1b[?5h",
            b"\x1b[?5l",
            b"\x1b[4h",
            b"\x1b[4l",
            b"\x1b#3",
            b"\x1b#6",
            b"\x1b#5",
            b"\x1b#8",
            b"\x1b7",
            b"\x1b8",
            b"\x1b(0qqq\x1b(B",
            b"\x1b[6n",
            b"\x1b[4 q",
            b"\x1b[?2l\x1bY((\x1b<",
            b"\x1b_k\x01$",
            b"\x1b=((\x1bG4",
            b"\x1b_k\x00$",
            b"\x1b_e\x90\x00$",
            b"\x1b_f\x90\x00$",
            b"\x1b_F12;3$",
            b"\x1b_GPEN255;0;128$",
            b"\x1b_GLINE10;20;100;90$",
            b"\x1b_GFILLRECT15;5;60;200$",
            b"\x1b_GSCROLL-3;5$",
            b"\x1b_GSPRITEDEF0;4;4;8;00FF00FF11223344$",
        ];

        let mut state = seed;
        let mut random = |n: usize| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize % n
        };

        let mut out = Vec::new();
        while out.len() < n {
            let item = ITEMS[random(ITEMS.len())];
            match random(12) {
                0 => out.extend(&item[..random(item.len())]),
                1 => out.push(random(256) as u8),
                _ => out.extend(item),
            }
        }

        out
    }

    /// The screen and characters, once the cursor is off and all sequences
    /// done.
    fn terminal_state(vdp: &mut RustyVdp<TestHal>) -> (Vec<Rgb222>, Vec<u8>, String) {
        vdp.hal()
            .vdp_rx
            .extend(b"$$\x1b\\\x1b_k\x00$\x1b<\x1b[?25l");
        process_all(vdp, 1_000_000);

        let sent = std::mem::take(&mut vdp.hal().vdp_tx);
        let t = vdp.terminal.as_ref().unwrap();
        let map = (1..=t.rows)
            .flat_map(|y| (1..=t.columns).map(move |x| (x, y)))
            .map(|(x, y)| format!("{:?}", t.cell(x, y)))
            .collect();
        (vdp.hal().framebuffer(), sent, map)
    }

    #[test]
    fn terminal_takes_buffered_input_as_it_does_bytes() {
        std::thread::scope(|threads| {
            for first in 1..=4 {
                threads.spawn(move || compare_terminal_input((first..=60).step_by(4)));
            }
        });
    }

    fn compare_terminal_input(seeds: impl Iterator<Item = u32>) {
        for seed in seeds {
            let noise = terminal_noise(seed, 1500);
            let mode = [0, 3, 8, 11][seed as usize % 4];

            let results = [(true, false), (false, false), (false, true)].map(
                |(buffered, parse_every_byte)| {
                    let mut vdp = terminal_in_mode(mode);
                    vdp.hal().vdp_tx.clear();
                    vdp.hal().buffered = buffered;
                    vdp.terminal.as_mut().unwrap().parse_every_byte = parse_every_byte;

                    vdp.hal().vdp_rx.extend(&noise);
                    process_all(&mut vdp, 1_000_000);
                    terminal_state(&mut vdp)
                },
            );

            let [buffered, bytes, all_parsed] = &results;
            for (what, a, b) in [
                ("buffered", buffered, bytes),
                ("parsing", bytes, all_parsed),
            ] {
                assert!(a.0 == b.0, "seed {seed}, {what}: the screen");
                assert_eq!(a.1, b.1, "seed {seed}, {what}: what was sent");
                assert!(a.2 == b.2, "seed {seed}, {what}: the characters");
            }
        }
    }

    #[test]
    fn terminal_mode_suspends_and_resumes() {
        use vdu_terminal::TerminalState;

        let mut vdp = terminal_vdp(b"abc\x1b_#S!$hi");
        assert_eq!(vdp.terminal_state, TerminalState::Suspended);

        // VDU commands again, from the next byte.
        assert_eq!(text(&mut vdp)[0], "hi");

        // Keys still go to the terminal.
        vdp.hal().keys.push_back(KeyEvent::down(0x1C));
        vdp.process_next();
        assert_eq!(vdp.hal().vdp_tx, b"a");

        vdp.hal().vdp_rx.extend([23, 0, 0xFF]);
        vdp.hal().vdp_rx.extend(b"d");
        process_all(&mut vdp, 1000);
        assert_eq!(vdp.terminal_state, TerminalState::Enabled);
        assert_eq!(term_char(&vdp, 4, 1), b'd');
    }

    #[test]
    fn terminal_mode_sends_keys_as_bytes() {
        let mut vdp = terminal_vdp(b"");
        vdp.hal().keys.extend([
            KeyEvent::down(0x1C),
            KeyEvent::up(0x1C),
            KeyEvent::down(0xE075),
            KeyEvent::up(0xE075),
        ]);

        vdp.hal()
            .mouse_reports
            .push_back(mouse::MouseReport::default());
        for _ in 0..5 {
            vdp.process_next();
        }

        assert_eq!(vdp.hal().vdp_tx, b"a\x1b[A");
    }

    #[test]
    fn terminal_mode_replies_go_to_mos() {
        let vdp = &mut terminal_vdp(b"\x1b[3;7H\x1b[6n");
        assert_eq!(vdp.hal().vdp_tx, b"\x1b[3;7R");
    }

    #[test]
    fn keys_type_code_page_437_after_terminal_mode() {
        // As agon-vdp: FabGL leaves the keyboard's code page at its font's.
        let mut vdp = terminal_vdp(b"\x1b_#Q!$");
        vdp.hal().vdp_tx.clear();

        // Shift-3: £ on the UK layout.
        vdp.hal()
            .keys
            .extend([KeyEvent::down(0x12), KeyEvent::down(0x26)]);
        vdp.process_next();
        vdp.process_next();

        // The second packet (after Shift's): 0x81, 4, keycode, ...
        assert_eq!(vdp.hal().vdp_tx[6..9], [0x81, 4, 0x9C]);
    }

    #[test]
    fn ctrl_alt_f12_ends_terminal_mode() {
        let mut vdp = terminal_vdp(b"");
        vdp.hal().keys.extend([
            KeyEvent::down(0x14),
            KeyEvent::down(0x11),
            KeyEvent::down(0x07),
        ]);

        for _ in 0..3 {
            vdp.process_next();
        }
        assert!(vdp.terminal.is_none());

        // As agon-vdp, the terminal sends the F12 first.
        let mut expected = b"\x1b[24~".to_vec();
        expected.extend_from_slice(&MODE_8_PACKET);
        assert_eq!(vdp.hal().vdp_tx, expected);
    }
}
