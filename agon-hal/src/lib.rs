//! Agon HAL for rusty-vdp, built on ESP-IDF with Rust std.

pub mod audio;
mod debug;
mod gpio;
mod i2s;
pub mod keyboard;
pub mod mem;
pub mod mouse;
mod ota;
pub mod ps2;
pub mod video;
mod zdi;

use std::time::{Duration, Instant};

use esp_idf_svc::hal::delay::TickType;
use esp_idf_svc::hal::gpio::AnyIOPin;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset::ResetReason;
use esp_idf_svc::hal::uart::UartDriver;
use esp_idf_svc::hal::uart::config::{Config, FlowControl};
use esp_idf_svc::hal::units::Hertz;

use vdp_core::audio::AudioSource;
use vdp_core::keyboard::{Input, KeyboardState};
use vdp_core::mouse::MouseCommand;
use vdp_core::video::{HwSprite, PaletteBand, Rgb222, VideoError, VideoFrame, VideoMode};
use vdp_core::{Hal, ZdiOp};

/// DBGSerial baud rate (agon-vdp's `SERIALBAUDRATE`).
pub const DBG_SERIAL_BAUD_RATE: u32 = 115_200;

/// VDPSerial baud rate (agon-vdp's `UART_BR`).
pub const VDP_SERIAL_BAUD_RATE: u32 = 1_152_000;

/// VDPSerial receive buffer size in bytes (agon-vdp's `UART_RX_SIZE`).
pub const VDP_SERIAL_RX_BUFFER: usize = 256;

/// VDPSerial RX FIFO level at which RTS is deasserted (agon-vdp passes 64
/// to `setHwFlowCtrlMode`).
pub const VDP_SERIAL_RTS_THRESHOLD: u8 = 64;

/// VDPSerial RX timeout interrupt, in symbol times. agon-vdp's
/// HardwareSerial uses 2; ESP-IDF's default is 10. The FIFO-full interrupt
/// (120 bytes) is above the RTS threshold, so in a bulk transfer the FIFO
/// stops at about 64 bytes and only this timeout drains it: at 10 symbols
/// the link sits idle ~87us every 64 bytes.
const VDP_SERIAL_RX_TIMEOUT: u8 = 2;

/// Bytes moved from the UART driver into our buffer per read.
const VDP_SERIAL_READ_CHUNK: usize = 64;

/// While waiting for input, how often the keyboard is polled: one
/// FreeRTOS tick, the shortest a UART read can wait. A PS/2 key event
/// takes about 1-3ms to arrive anyway.
const KEYBOARD_POLL: Duration = Duration::from_millis(10);

/// HAL for the Agon's ESP32 VDP.
pub struct AgonHAL {
    /// DBGSerial: the USB serial port, ESP32 UART0 on GPIO1 (TX) / GPIO3 (RX).
    dbg_serial: UartDriver<'static>,
    /// VDPSerial: the link to the eZ80, ESP32 UART2 on GPIO2 (TX) /
    /// GPIO34 (RX), with RTS on GPIO13 (eZ80 CTS) and CTS on GPIO14 (eZ80 RTS).
    vdp_serial: UartDriver<'static>,
    /// Bytes read from VDPSerial but not yet consumed.
    vdp_rx: [u8; VDP_SERIAL_READ_CHUNK],
    vdp_rx_pos: usize,
    vdp_rx_len: usize,
    /// [`Hal::set_precise_timeouts`] is on.
    precise_timeouts: bool,
    /// VGA output on I2S1.
    video: video::Video,
    /// PS/2 keyboard, through the ULP.
    keyboard: keyboard::Keyboard,
    /// PS/2 mouse, if one is connected, on its own thread.
    mouse: mouse::Mouse,
    /// ZDI to the eZ80, on the mouse port's pins once used.
    zdi: zdi::Zdi,
    /// Firmware updates.
    ota: ota::Ota,
    /// Audio output: I2S0 into the DAC on GPIO25.
    audio: audio::Audio,
    /// Task run times at the last debug status.
    debug: debug::DebugCounters,
}

impl Hal for AgonHAL {
    type Rows<'a> = crate::video::FrameRows<'a>;

    #[inline]
    fn video_rows(&mut self) -> Option<(u8, Self::Rows<'_>)> {
        self.video.rows()
    }

    fn new() -> Self {
        // Required once so that patches to the ESP-IDF runtime are linked in.
        esp_idf_svc::sys::link_patches();

        let peripherals = Peripherals::take().expect("ESP32 peripherals already taken");
        let pins = peripherals.pins;

        // The UART drivers allocate their interrupts on the calling core:
        // this is the main task, pinned to core 0 (sdkconfig.defaults), so
        // they stay away from video and audio on core 1.
        let dbg_serial = UartDriver::new(
            peripherals.uart0,
            pins.gpio1,
            pins.gpio3,
            Option::<AnyIOPin>::None,
            Option::<AnyIOPin>::None,
            &Config::new().baudrate(Hertz(DBG_SERIAL_BAUD_RATE)),
        )
        .expect("failed to initialise DBGSerial (UART0)");

        // As agon-vdp's setupVDPProtocol(): 8N1, both flow control pins
        // assigned, but starting half-duplex: only RTS is used, to stop the
        // eZ80 overrunning us.
        let mut vdp_config = Config::new()
            .baudrate(Hertz(VDP_SERIAL_BAUD_RATE))
            .flow_control(FlowControl::RTS)
            .flow_control_rts_threshold(VDP_SERIAL_RTS_THRESHOLD)
            .rx_fifo_size(VDP_SERIAL_RX_BUFFER);
        vdp_config.event_config.receive_timeout = Some(VDP_SERIAL_RX_TIMEOUT);

        let vdp_serial = UartDriver::new(
            peripherals.uart2,
            pins.gpio2,
            pins.gpio34,
            Some(pins.gpio14),
            Some(pins.gpio13),
            &vdp_config,
        )
        .expect("failed to initialise VDPSerial (UART2)");

        let video = video::Video::new(video::VgaPins {
            i2s1: peripherals.i2s1,
            red0: pins.gpio21,
            red1: pins.gpio22,
            green0: pins.gpio18,
            green1: pins.gpio19,
            blue0: pins.gpio4,
            blue1: pins.gpio5,
            hsync: pins.gpio23,
            vsync: pins.gpio15,
        });

        let audio = audio::Audio::new(audio::AudioPins {
            i2s0: peripherals.i2s0,
            dac: pins.gpio25,
        });

        // Both PS/2 ports. The keyboard first: while the ULP sends to one
        // port it holds the other's clock low, so a mouse reset would hold
        // up the keyboard's replies (by 25ms a byte without a mouse) and
        // fail its reset. Then the mouse, set up in the background, so a
        // missing one does not hold up the VDP.
        ps2::start_ulp();
        let keyboard = keyboard::Keyboard::new(pins.gpio33, pins.gpio32, |msg| {
            write_all(&dbg_serial, msg.as_bytes());
        });
        let mouse = mouse::Mouse::start(pins.gpio26, pins.gpio27);

        Self {
            keyboard,
            mouse,
            zdi: zdi::Zdi::default(),
            ota: ota::Ota::new(),
            audio,
            debug: debug::DebugCounters::default(),
            dbg_serial,
            vdp_serial,
            video,
            vdp_rx: [0; VDP_SERIAL_READ_CHUNK],
            vdp_rx_pos: 0,
            vdp_rx_len: 0,
            precise_timeouts: false,
        }
    }

    fn dbg_serial_write(&mut self, data: &[u8]) {
        // Best-effort, like agon-vdp: blocks until queued.
        write_all(&self.dbg_serial, data);
    }

    fn dbg_serial_read(&mut self, timeout: Duration) -> Option<u8> {
        // The read returns as soon as a byte is there. A wait of n ticks
        // ends at the nth tick interrupt, so the first may be any time up
        // to a tick (10ms) away: wait a tick at a time until the timeout
        // has passed. Hexload waits 5ms a byte, which as one tick could
        // end before the next byte's 87us, reading it as missing.
        let mut b = [0];
        let deadline = Instant::now() + timeout;
        loop {
            let ticks = if timeout.is_zero() { 0 } else { 1 };
            if let Ok(1) = self.dbg_serial.read(&mut b, ticks) {
                return Some(b[0]);
            }

            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    fn debug_status(&mut self) -> Option<vdp_core::debug_status::DebugStatus> {
        Some(self.debug.status())
    }

    fn serial_ready(&self) -> bool {
        self.vdp_rx_pos < self.vdp_rx_len
    }

    #[inline]
    fn serial_take<const N: usize>(&mut self) -> Option<[u8; N]> {
        // Traced bytes are printed one by one.
        if cfg!(feature = "trace-vdpserial") {
            return None;
        }

        let held = self.vdp_rx.get(self.vdp_rx_pos..self.vdp_rx_len)?;
        let bytes = *held.first_chunk()?;
        self.vdp_rx_pos += N;
        Some(bytes)
    }

    fn serial_take_while(&mut self, bytes: &mut [u8], wanted: impl Fn(u8) -> bool) -> usize {
        // Traced bytes are printed one by one.
        if cfg!(feature = "trace-vdpserial") {
            return 0;
        }

        let held = &self.vdp_rx[self.vdp_rx_pos..self.vdp_rx_len];
        let mut n = 0;
        for (to, &from) in bytes.iter_mut().zip(held) {
            if !wanted(from) {
                break;
            }
            *to = from;
            n += 1;
        }

        self.vdp_rx_pos += n;
        n
    }

    fn read_input(&mut self, timeout: Duration) -> Option<Input> {
        // Bytes already taken from the UART come straight back: checking
        // the keyboard, mouse and problem counters costs ~30us, which per
        // byte was most of the time small commands took (vdpbench). They
        // are checked whenever the buffer is refilled (at most every
        // VDP_SERIAL_READ_CHUNK bytes) and while waiting.
        if self.vdp_rx_pos < self.vdp_rx_len {
            let b = self.vdp_rx[self.vdp_rx_pos];
            self.vdp_rx_pos += 1;
            if cfg!(feature = "trace-vdpserial") {
                write_all(&self.dbg_serial, format!("<{b:02x} ").as_bytes());
            }
            return Some(Input::Serial(b));
        }

        let deadline = Instant::now() + timeout;

        loop {
            let ev = self.keyboard.next_event();
            self.log_problems();

            if let Some(ev) = ev {
                return Some(Input::Key(ev));
            }

            if let Some(report) = self.next_mouse_report() {
                return Some(Input::Mouse(report));
            }

            let left = deadline.saturating_duration_since(Instant::now());
            let wait = if self.precise_timeouts && left < KEYBOARD_POLL {
                Duration::ZERO
            } else {
                left.min(KEYBOARD_POLL)
            };

            if let Some(b) = self.vdp_serial_read(wait) {
                if cfg!(feature = "trace-vdpserial") {
                    write_all(&self.dbg_serial, format!("<{b:02x} ").as_bytes());
                }
                return Some(Input::Serial(b));
            }

            if left.is_zero() {
                return None;
            }
        }
    }

    /// VDPSerial is left alone, so its RX FIFO fills and RTS holds MOS.
    fn read_user_input(&mut self, timeout: Duration) -> Option<Input> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(ev) = self.keyboard.next_event() {
                return Some(Input::Key(ev));
            }

            if let Some(report) = self.next_mouse_report() {
                return Some(Input::Mouse(report));
            }

            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }

            if !self.precise_timeouts {
                std::thread::sleep(left.min(KEYBOARD_POLL));
            } else if left >= KEYBOARD_POLL {
                // Until the next tick; `sleep` can take one more.
                // SAFETY: called from a task, outside critical sections.
                unsafe { esp_idf_svc::sys::vTaskDelay(1) };
            }
        }
    }

    /// A wait for a UART or a sleep ends at a FreeRTOS tick, so up to
    /// [`KEYBOARD_POLL`] late: when precise, the last part of a timeout is
    /// spent polling.
    fn set_precise_timeouts(&mut self, on: bool) {
        self.precise_timeouts = on;
    }

    fn mouse_command(&mut self, command: MouseCommand) -> bool {
        if self.zdi.claimed() {
            return false;
        }

        let ok = self.mouse.command(command);
        self.log_problems();
        ok
    }

    fn keyboard_set_state(&mut self, state: &KeyboardState) {
        if let Err(e) = self.keyboard.set_state(state) {
            let msg = format!("PS/2 keyboard: set state failed: {e:?}\r\n");
            write_all(&self.dbg_serial, msg.as_bytes());
        }
    }

    fn vdp_serial_read_ready(&mut self, buf: &mut [u8]) -> usize {
        // Nothing else looks at the keyboard during a bulk transfer: move
        // its frames out of the ULP's ring so none are dropped.
        self.keyboard.poll();
        let held = (self.vdp_rx_len - self.vdp_rx_pos).min(buf.len());
        buf[..held].copy_from_slice(&self.vdp_rx[self.vdp_rx_pos..self.vdp_rx_pos + held]);
        self.vdp_rx_pos += held;

        let rest = &mut buf[held..];
        let available = self
            .vdp_serial
            .remaining_read()
            .unwrap_or(0)
            .min(rest.len());
        let n = if available > 0 {
            self.vdp_serial.read(&mut rest[..available], 0).unwrap_or(0)
        } else {
            0
        };

        if cfg!(feature = "trace-vdpserial") {
            let hex: String = buf[..held + n]
                .iter()
                .map(|b| format!("<{b:02x} "))
                .collect();
            write_all(&self.dbg_serial, hex.as_bytes());
        }

        held + n
    }

    fn vdp_serial_write(&mut self, data: &[u8]) {
        if cfg!(feature = "trace-vdpserial") {
            let hex: String = data.iter().map(|b| format!(">{b:02x} ")).collect();
            write_all(&self.dbg_serial, hex.as_bytes());
        }

        write_all(&self.vdp_serial, data);
    }

    /// As agon-vdp's `setVDPProtocolDuplex`: RTS only, or CTS as well,
    /// keeping the RTS threshold.
    fn vdp_serial_set_full_duplex(&mut self, on: bool) {
        let mode = if on {
            FlowControl::CTSRTS
        } else {
            FlowControl::RTS
        };

        // SAFETY: the port is ours, its driver installed in `new`; this
        // only rewrites its flow control register bits.
        let err = unsafe {
            esp_idf_svc::sys::uart_set_hw_flow_ctrl(
                self.vdp_serial.port(),
                mode.into(),
                VDP_SERIAL_RTS_THRESHOLD,
            )
        };

        if err != esp_idf_svc::sys::ESP_OK {
            write_all(
                &self.dbg_serial,
                format!("VDPSerial flow control failed: {err}\r\n").as_bytes(),
            );
        }
    }

    // These write flash, which stops the cache (and PSRAM): the video
    // interrupt is kept off what may be in PSRAM meanwhile.

    fn firmware_begin(&mut self) -> Result<(), i32> {
        let ota = &mut self.ota;
        self.video.flash_op(|| ota.begin())
    }

    fn firmware_write(&mut self, data: &[u8]) -> Result<(), i32> {
        let ota = &mut self.ota;
        self.video.flash_op(|| ota.write(data))
    }

    fn firmware_activate(&mut self) -> Result<(), i32> {
        let ota = &mut self.ota;
        self.video.flash_op(|| ota.activate())
    }

    fn firmware_switch(&mut self) -> Result<(), i32> {
        let ota = &mut self.ota;
        self.video.flash_op(|| ota.switch())
    }

    fn restart(&mut self) {
        // SAFETY: a plain ESP-IDF call; it does not return.
        unsafe { esp_idf_svc::sys::esp_restart() }
    }

    fn zdi_transfer(&mut self, ops: &[ZdiOp], data: &mut [u8]) {
        self.zdi.transfer(ops, data);
    }

    fn gpio_configure(&mut self, pin: i32, mode: vdp_core::GpioMode) {
        gpio::configure(pin, mode);
    }

    fn gpio_write(&mut self, pin: i32, high: bool) {
        gpio::write(pin, high);
    }

    fn gpio_read(&mut self, pin: i32) -> bool {
        gpio::read(pin)
    }

    fn adc_configure(&mut self, bits: i32, attenuation: i32, pin: i32) {
        gpio::adc_configure(bits, attenuation, pin);
    }

    fn adc_read(&mut self, pin: i32) -> i32 {
        gpio::adc_read(pin)
    }

    fn reset_by_software(&self) -> bool {
        ResetReason::get() == ResetReason::Software
    }

    fn uptime(&self) -> Duration {
        // SAFETY: esp_timer is running from startup; this only reads it.
        let us = unsafe { esp_idf_svc::sys::esp_timer_get_time() };
        Duration::from_micros(us.max(0) as u64)
    }

    fn free_psram(&self) -> u32 {
        crate::mem::MemRegion::Psram.free_bytes() as u32
    }

    fn audio_start(&mut self, source: AudioSource) {
        self.audio.start(source);
    }

    fn video_set_mode(&mut self, mode: &VideoMode) -> Result<(), VideoError> {
        self.video.set_mode(mode)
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

    fn video_frame(&self) -> Option<VideoFrame> {
        Some(self.video.frame())
    }

    fn video_write_span(&mut self, x: u16, y: u16, pixels: &[u8]) {
        self.video.write_span(x, y, pixels);
    }

    fn video_read_span(&mut self, x: u16, y: u16, pixels: &mut [u8]) {
        self.video.read_span(x, y, pixels);
    }

    #[inline]
    fn video_packed_row(&mut self, y: u16) -> Option<vdp_core::packed::Row<'_>> {
        self.video.packed_row(y)
    }

    #[inline]
    fn video_packed_rows(
        &mut self,
        rows: core::ops::Range<u16>,
        f: impl FnMut(vdp_core::packed::Row<'_>),
    ) -> bool {
        self.video.packed_rows(rows, f)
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

    fn video_move_rows(&mut self, src_y: u16, h: u16, dst_y: u16, _width: u16) {
        self.video.move_rows(src_y, h, dst_y);
    }
}

impl AgonHAL {
    /// The mouse's next report, unless ZDI has its pins: then what the
    /// ULP makes of ZDI's clocking is thrown away.
    fn next_mouse_report(&mut self) -> Option<vdp_core::mouse::MouseReport> {
        let report = self.mouse.next_report();
        if self.zdi.claimed() { None } else { report }
    }

    /// One byte from VDPSerial, waiting at most `timeout`.
    fn vdp_serial_read(&mut self, timeout: Duration) -> Option<u8> {
        if self.vdp_rx_pos == self.vdp_rx_len {
            // uart_read_bytes waits until the whole request is filled or the
            // timeout expires, so take only what is already there, or else
            // wait for a single byte.
            let available = self.vdp_serial.remaining_read().unwrap_or(0);
            let (want, ticks) = if available > 0 {
                (available.min(VDP_SERIAL_READ_CHUNK), 0)
            } else {
                (1, TickType::from(timeout).ticks())
            };

            let n = self
                .vdp_serial
                .read(&mut self.vdp_rx[..want], ticks)
                .unwrap_or(0);
            if n == 0 {
                return None;
            }

            self.vdp_rx_pos = 0;
            self.vdp_rx_len = n;
        }

        let b = self.vdp_rx[self.vdp_rx_pos];
        self.vdp_rx_pos += 1;
        Some(b)
    }
}

/// Write all of `data` to a UART, blocking until queued; gives up on error.
fn write_all(uart: &UartDriver<'_>, data: &[u8]) {
    let mut rest = data;
    while !rest.is_empty() {
        match uart.write(rest) {
            Ok(n) => rest = &rest[n..],
            Err(_) => break,
        }
    }
}

impl AgonHAL {
    /// Report on DBGSerial what has gone wrong in the background.
    fn log_problems(&mut self) {
        let dbg_serial = &self.dbg_serial;
        self.keyboard
            .check_plugged_in(|msg| write_all(dbg_serial, msg.as_bytes()));

        let lost = self.keyboard.take_overruns();
        if lost > 0 {
            let msg = format!("PS/2 keyboard: {lost} bytes lost, VDP too busy to read them\r\n");
            write_all(&self.dbg_serial, msg.as_bytes());
        }

        let dropped = self.mouse.take_dropped();
        if dropped > 0 {
            let msg = format!("PS/2 mouse: {dropped} reports lost, VDP too busy to read them\r\n");
            write_all(&self.dbg_serial, msg.as_bytes());
        }

        while let Some(line) = self.mouse.next_log() {
            write_all(&self.dbg_serial, line.as_bytes());
        }

        let (underruns, stalls) = self.audio.take_problems();
        if underruns > 0 || stalls > 0 {
            let msg =
                format!("audio: {underruns} buffers late, {stalls} stalls waiting for I2S0\r\n");
            write_all(&self.dbg_serial, msg.as_bytes());
        }
    }
}
