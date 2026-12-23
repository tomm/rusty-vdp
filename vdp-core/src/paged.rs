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
use crate::video::{VideoFrame, VideoMode};
use crate::{Hal, RustyVdp};

/// What the VDU command processor is doing (agon-vdp's
/// `VDUProcessorState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessorState {
    /// Processing commands.
    Active,
    /// Waiting for frames to pass, until the given one starts (as
    /// [`VideoFrame::count`]).
    WaitingForFrame(u32),
    /// Paused in paged mode, until Shift or Escape is pressed.
    PagedModePaused,
    /// Paused while Ctrl and Shift are held.
    CtrlShiftPaused,
}

/// How many frames the VDP must be idle before the paged mode count starts
/// again (agon-vdp's idle frame count).
const IDLE_FRAMES: u32 = 3;

/// How often to look for a frame that is due but has not started: the
/// screen's real refresh rate is not quite the mode's nominal one.
const FRAME_POLL: Duration = Duration::from_micros(20);

/// How many frames after frame `now` frame `count` starts, 0 if it has.
/// Counts wrap, so one far enough ahead is one that has passed.
pub(crate) fn frames_left(now: u32, count: u32) -> u32 {
    (count.wrapping_sub(now) as i32).max(0) as u32
}

/// How long a frame of `mode` lasts. (This takes the ESP32 a while, without
/// double-precision hardware.)
pub(crate) fn frame_duration(mode: &VideoMode) -> Duration {
    Duration::from_secs_f64(1.0 / mode.modeline.refresh_hz())
}

impl<H: Hal> RustyVdp<H> {
    pub(crate) fn processor_active(&self) -> bool {
        self.processor_state == ProcessorState::Active
    }

    /// How long a frame lasts in the current mode.
    pub(crate) fn frame_duration(&self) -> Duration {
        self.frame_duration
    }

    /// The frame the screen is on: the HAL's, or timed from the mode's
    /// refresh rate if it does not know.
    pub(crate) fn current_frame(&self) -> VideoFrame {
        self.hal.video_frame().unwrap_or_else(|| {
            let period = self.frame_duration().as_nanos();
            let elapsed = self.timed_frame_start.elapsed().as_nanos();

            VideoFrame {
                count: self.timed_frame.wrapping_add((elapsed / period) as u32),
                elapsed: Duration::from_nanos((elapsed % period) as u64),
            }
        })
    }

    /// How long until frame `count` starts, zero if it has. Never zero if
    /// it has not, even if it is late.
    pub(crate) fn time_to_frame(&self, count: u32) -> Duration {
        let now = self.current_frame();
        let frames = frames_left(now.count, count);
        if frames == 0 {
            return Duration::ZERO;
        }

        (self.frame_duration() * frames)
            .saturating_sub(now.elapsed)
            .max(FRAME_POLL)
    }

    /// The state of waiting for `frames` more frames to start: none if 0.
    pub(crate) fn wait_for_frames(&self, frames: u8) -> ProcessorState {
        if frames == 0 {
            return ProcessorState::Active;
        }

        let count = self.current_frame().count;
        ProcessorState::WaitingForFrame(count.wrapping_add(frames.into()))
    }

    /// Before a mode change: frames so far, if timed here, were at the old
    /// mode's rate.
    pub(crate) fn restart_frame_timing(&mut self) {
        self.timed_frame = self.current_frame().count;
        self.timed_frame_start = Instant::now();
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
                let state = self.wait_for_frames(self.text.cursor_ctrl_pause_frames);
                self.set_processor_state(state);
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

            let mut frame = self.vsync_deadline();
            if let ProcessorState::WaitingForFrame(count) = self.processor_state {
                let t = self.time_to_frame(count);
                frame = Some(frame.map_or(t, |f| f.min(t)));
            }

            self.hal.set_precise_timeouts(frame.is_some());
            if let Some(t) = frame {
                timeout = timeout.min(t);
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
            ProcessorState::WaitingForFrame(count) => {
                frames_left(self.current_frame().count, count) == 0
            }
            ProcessorState::PagedModePaused => self.shift_pressed(),
            ProcessorState::CtrlShiftPaused => !(self.shift_pressed() && self.ctrl_pressed()),
        };

        if resume {
            self.resume_output();
        } else if !matches!(self.processor_state, ProcessorState::WaitingForFrame(_)) {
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
