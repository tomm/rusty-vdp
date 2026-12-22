//! Resetting the VDP through the connector, as the Agon's reset button
//! does: it starts again as from power-on, whatever it was doing.

use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use host_hal::{HostHAL, HostHALConnector};
use vdp_core::{RustyVdp, boot_banner};

const TIMEOUT: Duration = Duration::from_secs(5);

/// The general poll, and the VDP's answer to it with mode 0's information.
const GENERAL_POLL: [u8; 4] = [23, 0, 0x80, 1];
const GP_REPLY: [u8; 13] = [0x80, 1, 1, 0x86, 8, 128, 2, 224, 1, 80, 60, 16, 0];

fn start_vdp() -> HostHALConnector {
    start_vdp_in(None)
}

fn start_vdp_in(mode: Option<u8>) -> HostHALConnector {
    let (hal, mos) = HostHAL::with_connector();
    let vdp = RustyVdp::with_hal(hal);
    thread::spawn(move || host_hal::run(vdp, mode));
    mos
}

fn send(mos: &HostHALConnector, data: &[u8]) {
    for &b in data {
        mos.vdp_serial_tx.send(b).unwrap();
    }
}

fn receive(rx: &Receiver<u8>, n: usize) -> Vec<u8> {
    (0..n)
        .map(|_| rx.recv_timeout(TIMEOUT).expect("VDP reply"))
        .collect()
}

/// Nothing more from the VDP.
fn assert_quiet(mos: &HostHALConnector) {
    assert_eq!(
        mos.vdp_serial_rx.recv_timeout(Duration::from_millis(300)),
        Err(RecvTimeoutError::Timeout)
    );
}

fn handshake(mos: &HostHALConnector) {
    send(mos, &GENERAL_POLL);
    assert_eq!(receive(&mos.vdp_serial_rx, GP_REPLY.len()), GP_REPLY);
}

/// Wait for a frame whose text starts with `rows`, the rest blank.
fn wait_for_screen(mos: &HostHALConnector, rows: &[&str]) {
    let deadline = Instant::now() + TIMEOUT;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        let frame = mos.frame_rx.recv_timeout(TIMEOUT).expect("frame");
        let mut text = frame.text_rows([0, 0, 0]);

        // The cursor may be showing.
        for row in &mut text {
            if let Some(r) = row.strip_suffix('#') {
                *row = r.to_string();
            }
        }

        if text.len() >= rows.len()
            && text[..rows.len()] == *rows
            && text[rows.len()..].iter().all(|r| r.is_empty())
        {
            return;
        }

        last = text;
    }

    panic!("screen never showed {rows:?}; last frame:\n{last:#?}");
}

/// Reset, which must be taken promptly.
fn reset(mos: &HostHALConnector) {
    let start = Instant::now();
    assert!(mos.reset_vdp(TIMEOUT), "reset not taken");
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn reset_starts_again_from_power_on() {
    let mos = start_vdp();
    let banner = boot_banner();
    let banner = banner.trim_end();
    handshake(&mos);

    // Mode 1, with text, then back to a fresh mode 0's screen (the
    // handshake's mode information) on reset.
    send(&mos, &[22, 1]);
    send(&mos, b"Hello");
    wait_for_screen(&mos, &["Hello"]);

    reset(&mos);
    wait_for_screen(&mos, &[banner]);

    // MOS's handshake again, answered with mode 0's information.
    handshake(&mos);
    assert_quiet(&mos);
}

#[test]
fn reset_boots_again_in_the_mode_run_was_given() {
    // The general poll's answer with mode 8's information: 320x240,
    // 40x30 characters, 64 colours.
    const GP_REPLY_MODE_8: [u8; 13] = [0x80, 1, 1, 0x86, 8, 64, 1, 240, 0, 40, 30, 64, 8];
    let mos = start_vdp_in(Some(8));

    send(&mos, &GENERAL_POLL);
    assert_eq!(receive(&mos.vdp_serial_rx, 13), GP_REPLY_MODE_8);

    // In another mode when reset, and booted in mode 8 again.
    send(&mos, &[22, 1]);
    reset(&mos);
    send(&mos, &GENERAL_POLL);
    assert_eq!(receive(&mos.vdp_serial_rx, 13), GP_REPLY_MODE_8);
    assert_quiet(&mos);
}

#[test]
fn reset_abandons_a_command_half_read() {
    let mos = start_vdp();
    handshake(&mos);

    // VDU 17 waits for its colour.
    send(&mos, &[17]);
    reset(&mos);

    // The new VDP does not take the poll as VDU 17's colour.
    handshake(&mos);
    assert_quiet(&mos);
}

#[test]
fn reset_stops_a_buffer_jumping_back_forever() {
    let mos = start_vdp();
    handshake(&mos);

    // Buffer 1: jump to buffer 1, itself; then call it.
    let jump = [23, 0, 0xA0, 1, 0, 7];
    send(&mos, &[23, 0, 0xA0, 1, 0, 0, jump.len() as u8, 0]);
    send(&mos, &jump);
    send(&mos, &[23, 0, 0xA0, 1, 0, 1]);

    // Stuck: a poll is not answered.
    send(&mos, &[23, 0, 0x80, 7]);
    assert_quiet(&mos);

    reset(&mos);
    handshake(&mos);
    assert_quiet(&mos);
}

#[test]
fn input_sent_before_the_reset_is_discarded() {
    let mos = start_vdp();
    handshake(&mos);

    // Busy in a buffer jumping back forever, so nothing more is read.
    let jump = [23, 0, 0xA0, 1, 0, 7];
    send(&mos, &[23, 0, 0xA0, 1, 0, 0, jump.len() as u8, 0]);
    send(&mos, &jump);
    send(&mos, &[23, 0, 0xA0, 1, 0, 1]);
    thread::sleep(Duration::from_millis(100));

    // The start of a command, that would swallow the poll below.
    send(&mos, &[23, 0]);
    thread::sleep(Duration::from_millis(100));

    reset(&mos);
    handshake(&mos);
    assert_quiet(&mos);
}

#[test]
fn reset_without_a_running_vdp_times_out() {
    let (_hal, mos) = HostHAL::with_connector();
    let start = Instant::now();
    assert!(!mos.reset_vdp(Duration::from_millis(100)));
    assert!(start.elapsed() >= Duration::from_millis(100));
}
