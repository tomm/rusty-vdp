//! Packets to MOS waiting to be sent: agon-vdp's event queue. Mouse and
//! keyboard packets are queued when their VDP variables change (by the
//! keyboard and mouse, or `VDU 23, 0, &F8`) and built from those variables
//! when sent, so callbacks run meanwhile can change what MOS is told.

use crate::{Hal, RustyVdp};

/// A packet waiting to be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Mouse,
    Keyboard,
}

impl<H: Hal> RustyVdp<H> {
    /// Queue `event`, unless it is already queued (agon-vdp's
    /// `pushUnique`).
    pub(crate) fn queue_event(&mut self, event: Event) {
        if !self.events.contains(&event) {
            self.events.push(event);
        }
    }

    /// Send the queued packets, in order. Each stays queued while it is
    /// sent, so callbacks that set its variables do not queue it again.
    pub(crate) fn process_event_queue(&mut self) {
        while let Some(&event) = self.events.first() {
            match event {
                Event::Mouse => self.send_mouse_packet(),
                Event::Keyboard => self.send_keyboard_packet(),
            }

            self.events.remove(0);
        }
    }
}
