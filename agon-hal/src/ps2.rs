//! The Agon's PS/2 ports, through the ULP coprocessor as agon-vdp (FabGL)
//! does: port 0 is the keyboard connector, port 1 the mouse connector.
//!
//! The ULP runs esp32-ulp's PS/2 program: it handles the wire protocol on
//! both ports and leaves whole frames in a ring for each in RTC slow
//! memory, which [`Port`] polls. See `esp32_ulp::ps2` for the mailboxes.
//! Each port's mailbox is separate, so the keyboard (on the main task) and
//! the mouse (on its own thread) are driven independently.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::sys;

use esp32_ulp::ps2::{self, Mailbox};

/// Clock and data GPIOs of the keyboard (port 0) and mouse (port 1)
/// connectors, as FabGL's `KeyboardPort0_MousePort1`.
pub const PINS: [(u8, u8); ps2::PORTS] = [(33, 32), (26, 27)];

/// RTC slow memory, where the ULP's program and data live.
const RTC_SLOW_MEM: usize = 0x5000_0000;
/// SENS_SAR_START_FORCE_REG: the ULP's entry point and start bits.
const SENS_SAR_START_FORCE_REG: usize = 0x3FF4_882C;
const SENS_ULP_CP_FORCE_START_TOP: u32 = 1 << 8;
const SENS_ULP_CP_START_TOP: u32 = 1 << 9;
const SENS_PC_INIT_SHIFT: u32 = 11;
const SENS_PC_INIT_MASK: u32 = 0x7FF << SENS_PC_INIT_SHIFT;
/// RTC_GPIO_IN: line levels, RTC GPIO n at bit 14 + n.
const RTC_GPIO_IN: usize = 0x3FF4_8424;

/// How long the ULP may take to send a byte, device clocking included:
/// it gives up itself after 25ms without a clock.
const SEND_TIMEOUT: Duration = Duration::from_millis(50);

/// Read word `n` of RTC slow memory.
fn rtc_read(n: usize) -> u32 {
    debug_assert!(n < ps2::MEMORY_WORDS);
    // SAFETY: RTC slow memory is always mapped; words below
    // ps2::MEMORY_WORDS are reserved for the ULP
    // (CONFIG_ULP_COPROC_RESERVE_MEM), so nothing else uses them.
    unsafe { core::ptr::read_volatile((RTC_SLOW_MEM + 4 * n) as *const u32) }
}

/// Write word `n` of RTC slow memory.
fn rtc_write(n: usize, value: u32) {
    debug_assert!(n < ps2::MEMORY_WORDS);
    // SAFETY: as rtc_read.
    unsafe { core::ptr::write_volatile((RTC_SLOW_MEM + 4 * n) as *mut u32, value) }
}

fn sens_start_force(update: impl FnOnce(u32) -> u32) {
    let reg = SENS_SAR_START_FORCE_REG as *mut u32;
    // SAFETY: a peripheral register, always mapped; only this driver
    // touches the ULP's start bits.
    unsafe { core::ptr::write_volatile(reg, update(core::ptr::read_volatile(reg))) }
}

/// Set up both ports' pins and start the ULP program. Called once, before
/// any [`Port`] is used; the pins must be the caller's.
pub fn start_ulp() {
    let program = ps2::program(PINS).expect("PS/2 pins are RTC GPIOs");

    for gpio in PINS.iter().flat_map(|&(clk, dat)| [clk, dat]) {
        let pin = sys::gpio_num_t::from(gpio);

        // Open collector, driven by the ULP: output level 0, pulled low
        // by enabling the output and released by disabling it. The pull-up
        // keeps an empty connector's lines high.
        // SAFETY: plain ESP-IDF driver calls on pins the HAL owns.
        unsafe {
            sys::rtc_gpio_init(pin);
            sys::rtc_gpio_set_direction(pin, sys::rtc_gpio_mode_t_RTC_GPIO_MODE_INPUT_ONLY);
            sys::rtc_gpio_set_level(pin, 0);
            sys::rtc_gpio_pullup_en(pin);
            sys::rtc_gpio_pulldown_dis(pin);
        }
    }

    // Stop a ULP left running by a software reset, then load.
    sens_start_force(|r| r & !SENS_ULP_CP_START_TOP);
    for n in 0..ps2::MEMORY_WORDS {
        rtc_write(n, 0);
    }
    for (n, &word) in program.iter().enumerate() {
        rtc_write(ps2::PROGRAM_START + n, word);
    }

    let entry = (ps2::PROGRAM_START as u32) << SENS_PC_INIT_SHIFT;
    sens_start_force(|r| (r & !SENS_PC_INIT_MASK) | entry | SENS_ULP_CP_FORCE_START_TOP);
    sens_start_force(|r| r | SENS_ULP_CP_START_TOP);
}

/// Why sending a byte failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// The ULP never took the request: it is not running.
    UlpNotRunning,
    /// The device did not clock the byte in: none is connected, or it is
    /// not listening.
    NoClock,
}

/// How a [`Port`] waits for the ULP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Spin in short steps: quick, for the main task.
    Spin,
    /// Sleep a FreeRTOS tick at a time, never busy: for a thread that must
    /// not hold up others.
    Sleep,
}

impl Pace {
    pub fn pause(self) {
        match self {
            Pace::Spin => Ets::delay_us(100),
            // ESP-IDF busy-waits sleeps shorter than a tick (10ms).
            Pace::Sleep => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// One port: reads its ring, sends bytes.
pub struct Port {
    mailbox: Mailbox,
    clk: u8,
    dat: u8,
    pace: Pace,
    /// Next ring entry to read.
    tail: usize,
    /// Frames dropped for bad start, stop or parity bits.
    pub bad_frames: u32,
    /// The last few raw frames, good or bad, for diagnosing failures.
    pub recent_frames: VecDeque<u16>,
    /// The ULP's count of frames dropped because the ring was full, as
    /// last seen.
    overruns: u16,
}

impl Port {
    /// Port `n` (0 keyboard, 1 mouse), once the ULP is started.
    pub fn new(n: usize, pace: Pace) -> Self {
        let mailbox = ps2::mailbox(n);
        Self {
            mailbox,
            clk: PINS[n].0,
            dat: PINS[n].1,
            pace,
            tail: rtc_read(mailbox.rx_tail) as usize & (ps2::RX_RING_LEN - 1),
            bad_frames: 0,
            recent_frames: VecDeque::new(),
            overruns: rtc_read(mailbox.rx_overrun) as u16,
        }
    }

    /// Take the frames received, passing each good byte to `byte`. Returns
    /// how many frames the ULP dropped since the last call because the
    /// ring was full: when not 0, bytes after those passed are lost.
    pub fn poll(&mut self, mut byte: impl FnMut(u8)) -> u32 {
        let mb = self.mailbox;
        let head = rtc_read(mb.rx_head) as usize & (ps2::RX_RING_LEN - 1);

        if self.tail != head {
            while self.tail != head {
                let frame = rtc_read(mb.rx_ring + self.tail) as u16;
                self.tail = (self.tail + 1) % ps2::RX_RING_LEN;

                if self.recent_frames.len() == 8 {
                    self.recent_frames.pop_front();
                }
                self.recent_frames.push_back(frame);

                match ps2::rx_frame_byte(frame) {
                    Some(b) => byte(b),
                    None => self.bad_frames += 1,
                }
            }

            // Free the entries for the ULP.
            rtc_write(mb.rx_tail, self.tail as u32);
        }

        let overruns = rtc_read(mb.rx_overrun) as u16;
        let lost = overruns.wrapping_sub(self.overruns);
        self.overruns = overruns;
        u32::from(lost)
    }

    /// Send `byte` to the device. The reply comes through [`Port::poll`].
    pub fn send(&mut self, byte: u8) -> Result<(), SendError> {
        let mb = self.mailbox;
        rtc_write(mb.tx_status, 0);
        rtc_write(mb.tx_frame, u32::from(ps2::tx_frame(byte)));
        rtc_write(mb.tx_req, 1);

        let deadline = Instant::now() + SEND_TIMEOUT;
        while rtc_read(mb.tx_req) & 0xFFFF != 0 {
            if Instant::now() >= deadline {
                rtc_write(mb.tx_req, 0);
                return Err(SendError::UlpNotRunning);
            }

            self.pace.pause();
        }

        if rtc_read(mb.tx_status) & 0xFFFF != u32::from(ps2::TX_OK) {
            return Err(SendError::NoClock);
        }

        Ok(())
    }

    /// CLK and DAT levels as the main CPU reads them.
    pub fn line_levels(&self) -> (bool, bool) {
        // SAFETY: a read-only peripheral register, always mapped.
        let r = unsafe { core::ptr::read_volatile(RTC_GPIO_IN as *const u32) };
        let bit = |gpio| r >> (14 + u32::from(ps2::rtc_channel(gpio).unwrap_or(0))) & 1 != 0;
        (bit(self.clk), bit(self.dat))
    }

    pub fn pace(&self) -> Pace {
        self.pace
    }
}
