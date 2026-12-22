//! PS/2 mouse, on port 1 of the ULP's PS/2 program (see `ps2`).
//!
//! A mouse is optional, and finding one takes a while (agon-vdp tries to
//! reset it three times, half a second apart, before the VDP is ready). So
//! the mouse has its own thread, on core 0 like everything but video and
//! audio, that sets it up in the background and then polls its ring: the
//! VDP is ready as soon as without a mouse, and never waits for one unless
//! asked to do something with it. The thread only ever waits by sleeping,
//! so it never holds up the main task, though it is a priority above it so
//! that the mouse's bytes are taken promptly.
//!
//! Mouse setup follows the PS/2 standard and FabGL's `Mouse::reset`: reset
//! (FF: ACK, self test passed AA, ID 00), the IntelliMouse knock (sample
//! rates 200, 100, 80, then the ID: 3 for a mouse with a wheel, whose
//! packets are 4 bytes), then sample rate 60. Unlike FabGL, data reporting
//! (F4) is only on while the VDP has the mouse enabled.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::gpio::{Gpio26, Gpio27};
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;

use crate::ps2::{Pace, Port, SendError};
use vdp_core::mouse::{MouseCommand, MouseDecoder, MouseReport};

const PS2_ACK: u8 = 0xFA;
const PS2_RESEND: u8 = 0xFE;
const PS2_BAT_OK: u8 = 0xAA;
const PS2_RESET: u8 = 0xFF;
const PS2_SET_SAMPLE_RATE: u8 = 0xF3;
const PS2_GET_ID: u8 = 0xF2;
const PS2_ENABLE_REPORTING: u8 = 0xF4;
const PS2_DISABLE_REPORTING: u8 = 0xF5;
const PS2_SET_RESOLUTION: u8 = 0xE8;
const PS2_SCALING_1_1: u8 = 0xE6;
const PS2_SCALING_2_1: u8 = 0xE7;
/// The ID of a mouse with a wheel (IntelliMouse).
const ID_WHEEL: u8 = 3;

/// Before the first reset: a mouse's own power-on self test takes up to
/// 500-750ms (it sends AA 00 when done, which the reset makes moot). The
/// thread starts after the keyboard's reset, which waits as long first.
const POWER_ON_DELAY: Duration = Duration::from_millis(350);
/// As FabGL: three resets, half a second apart, then 200ms for the mouse
/// to settle.
const RESET_ATTEMPTS: usize = 3;
const RESET_RETRY_DELAY: Duration = Duration::from_millis(500);
const RESET_SETTLE: Duration = Duration::from_millis(200);
/// For a reply to a command (PS/2: 25ms; generous, as the thread only
/// looks every 10ms).
const REPLY_TIMEOUT: Duration = Duration::from_millis(100);
/// For the self test after a reset (FabGL: 500ms; some mice take 750ms).
const BAT_TIMEOUT: Duration = Duration::from_millis(1000);
/// How often the ring is polled while nothing else is happening.
const POLL: Duration = Duration::from_millis(10);
/// The longest the main task waits for a command: setting the mouse up
/// may still be going on (three resets, about 2s without a mouse).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// Reports kept for the main task.
const REPORT_QUEUE: usize = 32;

/// FreeRTOS priority of the mouse thread: just above the main task (1).
const TASK_PRIORITY: u8 = 2;
const TASK_STACK: usize = 4 * 1024;

type Request = (MouseCommand, SyncSender<bool>);

/// The main task's side of the mouse thread.
pub struct Mouse {
    /// The pins are the ULP's; held so nothing else takes them.
    _clk: Gpio26<'static>,
    _dat: Gpio27<'static>,
    requests: Sender<Request>,
    reports: Receiver<MouseReport>,
    /// Lines for DBGSerial, which the main task owns.
    log: Receiver<String>,
    /// Reports dropped because the main task did not take them in time.
    dropped: Arc<AtomicU32>,
}

impl Mouse {
    /// Start the mouse thread (the ULP must be running: see
    /// `ps2::start_ulp`). Returns at once.
    pub fn start(clk: Gpio26<'static>, dat: Gpio27<'static>) -> Self {
        let (request_tx, request_rx) = mpsc::channel();
        let (report_tx, report_rx) = mpsc::sync_channel(REPORT_QUEUE);
        let (log_tx, log_rx) = mpsc::channel();
        let dropped = Arc::new(AtomicU32::new(0));

        let config = ThreadSpawnConfiguration {
            name: Some(c"ps2mouse"),
            stack_size: TASK_STACK,
            priority: TASK_PRIORITY,
            pin_to_core: Some(Core::Core0),
            ..Default::default()
        };
        config.set().expect("mouse task configuration");

        let thread_dropped = dropped.clone();
        thread::spawn(move || {
            let mut device = Device {
                port: Port::new(1, Pace::Sleep),
                log: log_tx,
                reports: report_tx,
                dropped: thread_dropped,
                decoder: MouseDecoder::new(false),
                present: false,
                wheel: false,
                reporting: false,
                plugged: None,
                pending: VecDeque::new(),
            };
            device.run(request_rx);
        });

        ThreadSpawnConfiguration {
            pin_to_core: Some(Core::Core0),
            ..Default::default()
        }
        .set()
        .expect("default task configuration");

        Self {
            _clk: clk,
            _dat: dat,
            requests: request_tx,
            reports: report_rx,
            log: log_rx,
            dropped,
        }
    }

    /// Ask the mouse thread to do `command`, and wait for it to.
    pub fn command(&mut self, command: MouseCommand) -> bool {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self.requests.send((command, reply_tx)).is_err() {
            return false;
        }

        reply_rx.recv_timeout(COMMAND_TIMEOUT).unwrap_or(false)
    }

    /// The next movement report, if one has come.
    pub fn next_report(&mut self) -> Option<MouseReport> {
        self.reports.try_recv().ok()
    }

    /// A line the mouse thread has for DBGSerial, if any.
    pub fn next_log(&mut self) -> Option<String> {
        self.log.try_recv().ok()
    }

    /// Reports dropped since the last call.
    pub fn take_dropped(&self) -> u32 {
        self.dropped.swap(0, Ordering::Relaxed)
    }
}

/// Why a command to the mouse failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandError {
    Send(SendError),
    /// Sent, but not acknowledged; what came instead, if anything.
    NoAck(Option<u8>),
    /// The self test after a reset did not pass; its result.
    SelfTest(Option<u8>),
}

/// The mouse thread's state.
struct Device {
    port: Port,
    log: Sender<String>,
    reports: SyncSender<MouseReport>,
    dropped: Arc<AtomicU32>,
    decoder: MouseDecoder,
    /// A mouse answered its last reset.
    present: bool,
    /// It has a wheel (4-byte packets).
    wheel: bool,
    /// The VDP has the mouse enabled: data reporting is on.
    reporting: bool,
    /// While not reporting, AA has come: a mouse just plugged in passed its
    /// self test, if 00 (its ID) follows.
    plugged: Option<Instant>,
    /// Bytes taken from the ring and not yet looked at.
    pending: VecDeque<u8>,
}

impl Device {
    fn log(&self, line: String) {
        let _ = self.log.send(line);
    }

    fn run(&mut self, requests: Receiver<Request>) {
        thread::sleep(POWER_ON_DELAY);
        self.present = self.reset();

        self.log(if self.present {
            format!(
                "PS/2 mouse OK{}\r\n",
                if self.wheel { ", with wheel" } else { "" }
            )
        } else {
            "PS/2 mouse not found\r\n".into()
        });

        loop {
            match requests.recv_timeout(POLL) {
                Ok((command, reply)) => {
                    let ok = self.command(command);
                    let _ = reply.send(ok);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }

            self.poll();
        }
    }

    /// Take what the mouse has sent: movement while reporting; otherwise
    /// only a mouse being plugged in is looked for.
    fn poll(&mut self) {
        self.fill();
        let now = Instant::now();

        while let Some(b) = self.pending.pop_front() {
            if self.reporting {
                if let Some(report) = self.decoder.feed(b, now) {
                    match self.reports.try_send(report) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            self.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(TrySendError::Disconnected(_)) => {}
                    }
                }
            } else if b == PS2_BAT_OK {
                self.plugged = Some(now);
            } else if b == 0x00 && self.plugged.is_some_and(|t| now - t < REPLY_TIMEOUT * 2) {
                self.plugged = None;
                self.present = self.setup().is_ok();
                if self.present {
                    self.log("PS/2 mouse plugged in\r\n".into());
                }
            } else {
                self.plugged = None;
            }
        }
    }

    /// Take bytes from the ring. Any lost to a full ring breaks a packet.
    fn fill(&mut self) {
        let pending = &mut self.pending;
        if self.port.poll(|b| pending.push_back(b)) > 0 {
            self.decoder.restart();
        }
    }

    /// Do what the VDP asks.
    fn command(&mut self, command: MouseCommand) -> bool {
        if command == MouseCommand::Reset {
            self.present = self.reset();
            return self.present;
        }

        if !self.present {
            return false;
        }

        let result = match command {
            MouseCommand::Enable => self.send(PS2_ENABLE_REPORTING).map(|()| {
                self.decoder.restart();
                self.reporting = true;
            }),
            MouseCommand::Disable => {
                self.reporting = false;
                self.send(PS2_DISABLE_REPORTING)
            }
            MouseCommand::SampleRate(rate) => self.send_arg(PS2_SET_SAMPLE_RATE, rate),
            MouseCommand::Resolution(r) => self.send_arg(PS2_SET_RESOLUTION, r),
            MouseCommand::Scaling(s) => self.send(if s == 2 {
                PS2_SCALING_2_1
            } else {
                PS2_SCALING_1_1
            }),
            MouseCommand::Reset => unreachable!(),
        };

        if let Err(e) = result {
            self.log(format!("PS/2 mouse: {command:?} failed: {e:?}\r\n"));
        }

        result.is_ok()
    }

    /// Reset the mouse (FabGL tries three times, half a second apart) and
    /// set it up. Data reporting is left as the VDP wants it.
    fn reset(&mut self) -> bool {
        for attempt in 1..=RESET_ATTEMPTS {
            if attempt > 1 {
                thread::sleep(RESET_RETRY_DELAY);
            }

            match self.reset_once() {
                Ok(()) => {
                    thread::sleep(RESET_SETTLE);
                    if let Err(e) = self.setup() {
                        self.log(format!("PS/2 mouse setup failed: {e:?}\r\n"));
                        return false;
                    }
                    return true;
                }
                // Nothing clocked the byte in: nothing is connected, so
                // trying again is pointless (FabGL does, for 1.5s). A mouse
                // plugged in later says so itself (see `poll`).
                Err(CommandError::Send(SendError::NoClock)) => return false,
                Err(e) => {
                    let (clk, dat) = self.port.line_levels();
                    self.log(format!(
                        "PS/2 mouse reset {attempt}/{RESET_ATTEMPTS} failed: {e:?} (CLK {}, DAT {}; \
                         {} bad frames; recent frames {:03x?})\r\n",
                        u8::from(clk),
                        u8::from(dat),
                        self.port.bad_frames,
                        self.port.recent_frames,
                    ));
                }
            }
        }
        false
    }

    fn reset_once(&mut self) -> Result<(), CommandError> {
        self.send(PS2_RESET)?;
        match self.reply(BAT_TIMEOUT) {
            Some(PS2_BAT_OK) => {}
            other => return Err(CommandError::SelfTest(other)),
        }

        // Its ID (0) follows.
        self.reply(REPLY_TIMEOUT);
        Ok(())
    }

    /// After a reset (or a mouse plugged in): find out if it has a wheel,
    /// set the sample rate, and data reporting as the VDP wants it.
    fn setup(&mut self) -> Result<(), CommandError> {
        self.send_arg(PS2_SET_SAMPLE_RATE, 200)?;
        self.send_arg(PS2_SET_SAMPLE_RATE, 100)?;
        self.send_arg(PS2_SET_SAMPLE_RATE, 80)?;

        self.send(PS2_GET_ID)?;
        self.wheel = self.reply(REPLY_TIMEOUT) == Some(ID_WHEEL);
        self.decoder = MouseDecoder::new(self.wheel);

        self.send_arg(PS2_SET_SAMPLE_RATE, 60)?;
        if self.reporting {
            self.send(PS2_ENABLE_REPORTING)?;
        }

        Ok(())
    }

    /// Send a command and its argument.
    fn send_arg(&mut self, command: u8, arg: u8) -> Result<(), CommandError> {
        self.send(command)?;
        self.send(arg)
    }

    /// Send a byte and wait for the mouse to acknowledge it, sending it
    /// again once if asked to (PS/2's resend). Movement already received
    /// is passed on first; a command makes the mouse drop any it has not
    /// sent, so a packet cut short is forgotten.
    fn send(&mut self, byte: u8) -> Result<(), CommandError> {
        self.poll();
        self.decoder.restart();

        let mut reply = None;
        for _ in 0..2 {
            self.port.send(byte).map_err(CommandError::Send)?;
            reply = self.reply(REPLY_TIMEOUT);
            if reply != Some(PS2_RESEND) {
                break;
            }
        }

        match reply {
            Some(PS2_ACK) => Ok(()),
            other => Err(CommandError::NoAck(other)),
        }
    }

    /// The next byte from the mouse, waiting up to `timeout`.
    fn reply(&mut self, timeout: Duration) -> Option<u8> {
        let deadline = Instant::now() + timeout;
        loop {
            self.fill();
            if let Some(b) = self.pending.pop_front() {
                return Some(b);
            }

            if Instant::now() >= deadline {
                return None;
            }

            self.port.pace().pause();
        }
    }
}
