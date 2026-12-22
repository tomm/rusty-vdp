//! Pausing output: paged mode (`VDU 14`, `VDU 15`, `VDU 23, 0, &9A`), and
//! holding Ctrl (with Shift) at a newline, as agon-vdp's
//! `VDUProcessorState` and `Context::checkPagedMode`.
//!
//! In paged mode, output pauses after a screenful of lines, until Shift is
//! pressed (or Escape). Holding Ctrl and Shift pauses at each newline while
//! they are held; holding Ctrl alone slows output, waiting a few frames at
//! each newline. While paused, VDPSerial is left unread, so flow control
//! holds MOS back; keys still go to MOS.

use std::time::{Duration, Instant};

use crate::keyboard::vk;
use crate::protocol::COMMS_TIMEOUT;
use crate::{Hal, RustyVdp};

/// What the VDU command processor is doing (agon-vdp's
/// `VDUProcessorState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessorState {
    /// Processing commands.
    Active,
    /// Waiting for frames to pass, until the given time.
    WaitingUntil(Instant),
    /// Paused in paged mode, until Shift or Escape is pressed.
    PagedModePaused,
    /// Paused while Ctrl and Shift are held.
    CtrlShiftPaused,
}

/// How many frames the VDP must be idle before the paged mode count starts
/// again (agon-vdp's idle frame count).
const IDLE_FRAMES: u32 = 3;

impl<H: Hal> RustyVdp<H> {
    pub(crate) fn processor_active(&self) -> bool {
        self.processor_state == ProcessorState::Active
    }

    /// How long a frame lasts in the current mode.
    pub(crate) fn frame_duration(&self) -> Duration {
        Duration::from_secs_f64(1.0 / self.mode.modeline.refresh_hz())
    }

    fn shift_pressed(&mut self) -> bool {
        self.keyboard.is_down(vk::LSHIFT) || self.keyboard.is_down(vk::RSHIFT)
    }

    fn ctrl_pressed(&mut self) -> bool {
        self.keyboard.is_down(vk::LCTRL) || self.keyboard.is_down(vk::RCTRL)
    }

    /// At a newline of the text cursor: count the line in paged mode, and
    /// pause if the page is full or Ctrl and Shift are held; wait a few
    /// frames if Ctrl alone is held. Run with the active cursor in place
    /// (see `with_active_cursor`).
    pub(crate) fn check_paged_mode(&mut self) {
        if self.text.graphics_cursor {
            return;
        }

        let t = &mut self.text;
        if t.paged_mode != crate::text::PAGED_DISABLED {
            t.paged_mode_count = t.paged_mode_count.wrapping_sub(1);
            if t.paged_mode_count <= 0 {
                self.set_processor_state(ProcessorState::PagedModePaused);
                return;
            }
        }

        if self.ctrl_pressed() {
            if self.shift_pressed() {
                self.set_processor_state(ProcessorState::CtrlShiftPaused);
            } else if self.text.cursor_ctrl_pause_frames > 0 {
                let frames = u32::from(self.text.cursor_ctrl_pause_frames);
                let until = Instant::now() + self.frame_duration() * frames;
                self.set_processor_state(ProcessorState::WaitingUntil(until));
            }
        }
    }

    /// Change state (agon-vdp's `setProcessorState`): pausing restarts
    /// the paged mode count, and resuming does the newline a character at
    /// the end of a line left waiting. Run with the active cursor in place.
    pub(crate) fn set_processor_state(&mut self, state: ProcessorState) {
        match self.processor_state {
            ProcessorState::Active => {
                self.processor_state = state;
                if matches!(
                    state,
                    ProcessorState::PagedModePaused | ProcessorState::CtrlShiftPaused
                ) {
                    self.text.reset_paged_mode_count();
                }
            }

            current if current != state => {
                self.processor_state = state;
                let t = &self.text;
                if state == ProcessorState::Active
                    && (!t.behaviour.scroll_protect() || !t.is_on_bottom_row())
                {
                    self.cursor_auto_newline();
                }
            }
            _ => {}
        }
    }

    /// While output is paused: handle keys (leaving VDPSerial unread) and
    /// keep the cursor flashing, until it is time to resume.
    pub(crate) fn process_paused(&mut self) {
        // Console mode's keys, as in `process_next`.
        while self.poll_console() {}

        if let Some(input) = self.pending_input.pop_front() {
            self.handle_user_input(input);
        } else {
            let now = Instant::now();
            let mut timeout = COMMS_TIMEOUT;
            if let Some(t) = self.cursor_deadline(now) {
                timeout = timeout.min(t);
            }
            if let Some(t) = self.vsync_deadline(now) {
                timeout = timeout.min(t);
            }

            if let ProcessorState::WaitingUntil(until) = self.processor_state {
                timeout = timeout.min(until.saturating_duration_since(now));
            }

            if self.console_mode {
                timeout = timeout.min(crate::CONSOLE_POLL);
            }

            if let Some(input) = self.hal.read_user_input(timeout) {
                self.handle_user_input(input);
            }
        }

        let now = Instant::now();
        let resume = match self.processor_state {
            ProcessorState::Active => return,
            ProcessorState::WaitingUntil(until) => now >= until,
            ProcessorState::PagedModePaused => self.shift_pressed(),
            ProcessorState::CtrlShiftPaused => !(self.shift_pressed() && self.ctrl_pressed()),
        };

        if resume {
            self.resume_output();
        } else if !matches!(self.processor_state, ProcessorState::WaitingUntil(_)) {
            // The cursor shows while paused.
            self.show_sprites();
            self.update_cursor(now);
        }
    }

    /// Go back to processing commands.
    pub(crate) fn resume_output(&mut self) {
        self.hide_cursor();
        self.with_active_cursor(|v| v.set_processor_state(ProcessorState::Active));
    }

    /// The VDP has had no input for a moment: temporary paged mode ends,
    /// and once it has been idle for a few frames, the paged mode count
    /// starts again (agon-vdp's `checkForVSYNC`).
    pub(crate) fn idle(&mut self, now: Instant) {
        self.text.clear_temp_paged_mode();

        if !self.idle_reset_done && now >= self.last_input + self.frame_duration() * IDLE_FRAMES {
            self.idle_reset_done = true;
            self.with_active_cursor(|v| v.text.reset_paged_mode_count());
        }
    }

    /// How long until [`RustyVdp::idle`] has the paged mode count to
    /// restart, if it has not yet.
    pub(crate) fn idle_deadline(&self, now: Instant) -> Option<Duration> {
        (!self.idle_reset_done).then(|| {
            (self.last_input + self.frame_duration() * IDLE_FRAMES).saturating_duration_since(now)
        })
    }
}
