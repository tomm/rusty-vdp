//! PS/2 keyboard, on port 0 of the ULP's PS/2 program (see `ps2`), polled
//! by the main task.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::gpio::{Gpio32, Gpio33};

use crate::ps2::{Pace, Port, SendError};
use vdp_core::keyboard::{KeyEvent, KeyboardState, PS2_ACK, PS2_BAT_OK, Ps2Decoder};

/// How long the keyboard has to answer a command (PS/2: 20ms).
const REPLY_TIMEOUT: Duration = Duration::from_millis(25);
/// Power-on time before a keyboard will listen, and between reset
/// attempts (as agon-vdp, from NXP's M68HC08 keyboard reference design).
const POWER_ON_DELAY: Duration = Duration::from_millis(350);
const RESET_ATTEMPTS: usize = 3;
/// Basic assurance test after reset: up to 500-750ms on real keyboards.
const BAT_TIMEOUT: Duration = Duration::from_millis(1000);

const PS2_RESET: u8 = 0xFF;
const PS2_SET_LEDS: u8 = 0xED;
const PS2_SET_TYPEMATIC: u8 = 0xF3;

/// Set 2 scan codes of Caps Lock, Scroll Lock and left Ctrl.
const SCANCODE_CAPS_LOCK: u16 = 0x58;
const SCANCODE_SCROLL_LOCK: u16 = 0x7E;
const SCANCODE_LEFT_CTRL: u16 = 0x14;

/// The key as the `capslock_as_lctrl` and `scrlock_as_capslock` features
/// remap it: each by the key pressed, so with both, Scroll Lock is Caps
/// Lock and Caps Lock is left Ctrl.
fn remap_key(mut ev: KeyEvent) -> KeyEvent {
    ev.scancode = match ev.scancode {
        SCANCODE_CAPS_LOCK if cfg!(feature = "capslock_as_lctrl") => SCANCODE_LEFT_CTRL,
        SCANCODE_SCROLL_LOCK if cfg!(feature = "scrlock_as_capslock") => SCANCODE_CAPS_LOCK,
        other => other,
    };
    ev
}

/// Why a command to the keyboard failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandError {
    /// The byte could not be sent.
    Send(SendError),
    /// The byte was sent but the keyboard did not acknowledge it; what it
    /// replied instead, if anything.
    NoAck(Option<u8>),
    /// Reset acknowledged but the self test did not pass; its result.
    SelfTest(Option<u8>),
}

/// The keyboard driver.
pub struct Keyboard {
    /// The pins are the ULP's; held so nothing else takes them.
    _clk: Gpio33<'static>,
    _dat: Gpio32<'static>,
    port: Port,
    decoder: Ps2Decoder,
    events: VecDeque<KeyEvent>,
    /// Command replies (ACK, BAT result...) seen since the last command.
    replies: VecDeque<u8>,
    /// Frames lost to a full ring and not yet reported.
    unreported_overruns: u32,
    /// Whether a keyboard is thought to be plugged in: it answered its
    /// reset, or has since announced itself; cleared when one stops
    /// clocking in commands (unplugged).
    pub present: bool,
    /// The LEDs and typematic repeat last asked for, to give a keyboard
    /// plugged in later.
    state: Option<KeyboardState>,
    /// While resetting, the self test result is the reply awaited; at
    /// other times a keyboard sends one only when it powers up.
    resetting: bool,
    /// A keyboard was plugged in and has not yet been given `state`.
    plugged_in: bool,
}

impl Keyboard {
    /// Reset the keyboard on port 0 (the ULP must be running: see
    /// `ps2::start_ulp`). `log` receives a line on the result, for
    /// DBGSerial.
    pub fn new(clk: Gpio33<'static>, dat: Gpio32<'static>, mut log: impl FnMut(&str)) -> Self {
        let mut keyboard = Self {
            _clk: clk,
            _dat: dat,
            port: Port::new(0, Pace::Spin),
            decoder: Ps2Decoder::new(),
            events: VecDeque::new(),
            replies: VecDeque::new(),
            unreported_overruns: 0,
            present: false,
            state: None,
            resetting: false,
            plugged_in: false,
        };

        // As agon-vdp: give the keyboard time to power up, then try a few
        // times, reporting each failure.
        for attempt in 1..=RESET_ATTEMPTS {
            std::thread::sleep(POWER_ON_DELAY);
            match keyboard.reset() {
                Ok(()) => {
                    keyboard.present = true;
                    break;
                }
                Err(e) => {
                    let (clk, dat) = keyboard.port.line_levels();
                    log(&format!(
                        "PS/2 keyboard reset {attempt}/{RESET_ATTEMPTS} failed: {e:?} (CLK {}, DAT {}; \
                         {} bad frames; recent frames {:03x?})\r\n",
                        u8::from(clk),
                        u8::from(dat),
                        keyboard.port.bad_frames,
                        keyboard.port.recent_frames,
                    ));
                }
            }
        }

        log(if keyboard.present {
            "PS/2 keyboard OK\r\n"
        } else {
            "PS/2 keyboard not found\r\n"
        });

        keyboard
    }

    /// Take received frames from the ULP's ring.
    pub fn poll(&mut self) {
        let (decoder, events, replies) = (&mut self.decoder, &mut self.events, &mut self.replies);
        let (resetting, plugged_in) = (self.resetting, &mut self.plugged_in);

        let lost = self.port.poll(|byte| {
            if let Some(ev) = decoder.feed(byte) {
                events.push_back(remap_key(ev));
            } else if byte == PS2_BAT_OK && !resetting {
                // A keyboard powering up passes its self test and says so
                // unasked: one has just been plugged in. It starts in scan
                // code set 2 with its own defaults, so it works at once,
                // but needs telling the LEDs and repeat.
                *plugged_in = true;
            } else if matches!(byte, PS2_ACK | PS2_BAT_OK | 0xFC | 0xFE) {
                replies.push_back(byte);
            }
        });

        // Frames were dropped after the ones just read: a scan code may have
        // lost its prefix or end, so start the next one afresh.
        if lost > 0 {
            self.unreported_overruns += lost;
            self.decoder = Ps2Decoder::new();
        }
    }

    /// If a keyboard has been plugged in since the last call, give it the
    /// LEDs and repeat last asked for. `log` receives a line on it, for
    /// DBGSerial.
    pub fn check_plugged_in(&mut self, mut log: impl FnMut(&str)) {
        if !std::mem::take(&mut self.plugged_in) {
            return;
        }

        self.present = true;
        log("PS/2 keyboard plugged in\r\n");

        if let Some(state) = self.state
            && let Err(e) = self.set_state(&state)
        {
            log(&format!("PS/2 keyboard: set state failed: {e:?}\r\n"));
        }
    }

    /// Frames lost because the CPU did not read the ring in time, since
    /// the last call.
    pub fn take_overruns(&mut self) -> u32 {
        std::mem::take(&mut self.unreported_overruns)
    }

    /// The next key event, if any has arrived.
    pub fn next_event(&mut self) -> Option<KeyEvent> {
        if self.events.is_empty() {
            self.poll();
        }
        self.events.pop_front()
    }

    /// Wait up to `timeout` for a command reply.
    fn reply(&mut self, timeout: Duration) -> Option<u8> {
        let deadline = Instant::now() + timeout;
        loop {
            self.poll();
            if let Some(b) = self.replies.pop_front() {
                return Some(b);
            }

            if Instant::now() >= deadline {
                return None;
            }

            self.port.pace().pause();
        }
    }

    /// Send a byte to the keyboard and wait for its acknowledgement.
    fn command(&mut self, byte: u8) -> Result<(), CommandError> {
        self.poll();
        self.replies.clear();
        self.port.send(byte).map_err(CommandError::Send)?;

        match self.reply(REPLY_TIMEOUT) {
            Some(PS2_ACK) => Ok(()),
            other => Err(CommandError::NoAck(other)),
        }
    }

    /// Reset the keyboard and wait for it to pass its self test.
    fn reset(&mut self) -> Result<(), CommandError> {
        self.resetting = true;
        let result = self
            .command(PS2_RESET)
            .and_then(|()| match self.reply(BAT_TIMEOUT) {
                Some(PS2_BAT_OK) => Ok(()),
                other => Err(CommandError::SelfTest(other)),
            });
        self.resetting = false;

        // A keyboard that powered up during the reset is set up by it.
        self.plugged_in = false;

        result
    }

    /// Set the LEDs and typematic repeat, remembering them for a keyboard
    /// plugged in later. Without a keyboard nothing is sent.
    pub fn set_state(&mut self, state: &KeyboardState) -> Result<(), CommandError> {
        self.state = Some(*state);
        if !self.present {
            return Ok(());
        }

        let result = self.send_state(state);
        // No clock: the keyboard has been unplugged. Stop sending to it
        // (each byte would wait out the ULP's timeout) until one is
        // plugged in again.
        if result == Err(CommandError::Send(SendError::NoClock)) {
            self.present = false;
        }

        result
    }

    fn send_state(&mut self, state: &KeyboardState) -> Result<(), CommandError> {
        // The LEDs follow the keys: caps lock on Scroll Lock's, and none on
        // a Caps Lock that is Ctrl.
        let mut leds = state.leds;
        if cfg!(feature = "scrlock_as_capslock") {
            leds.scroll = leds.caps;
        }

        if cfg!(feature = "capslock_as_lctrl") {
            leds.caps = false;
        }

        self.command(PS2_SET_LEDS)?;
        self.command(leds.ps2_bits())?;
        self.command(PS2_SET_TYPEMATIC)?;
        self.command(state.ps2_typematic())
    }
}
