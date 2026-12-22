//! rusty-vdp test program running on the host.
//!
//! Boots the VDP (mode 0) and runs it on a thread. Then, through the
//! [`HostHALConnector`], plays MOS: the startup handshake, then the rest of
//! platform MOS's boot output as recorded from the real MOS in
//! flexe-agon-emulator. Checks the replies, reads the text back off the
//! scanned-out frames, and times the frame rate. DBGSerial is not read.
//! Exits successfully if all is as agon-vdp would do it.

#![forbid(unsafe_code)]

use crossbeam_channel::Receiver;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use host_hal::{HostHAL, HostHALConnector};
use vdp_core::{RustyVdp, VERSION, boot_banner, debug_log};

/// Everything platform MOS sent the VDP while booting, and what the VDP
/// replied (captured by `make emu-test`).
const MOS_BOOT: &[u8] = include_bytes!("../../tests/data/mos_platform_boot.bin");
const MOS_BOOT_REPLIES: &[u8] = include_bytes!("../../tests/data/mos_platform_boot_replies.bin");

/// The handshake at the start of [`MOS_BOOT`]: VDU 23, 0, &80, 1.
const GENERAL_POLL: [u8; 4] = [23, 0, 0x80, 1];

/// How long MOS waits for each byte from the VDP.
const MOS_TIMEOUT: Duration = Duration::from_secs(2);

/// Frames to time to measure the refresh rate.
const TIMED_FRAMES: u32 = 30;

fn main() -> ExitCode {
    let (hal, mos) = HostHAL::with_connector();
    let mut vdp = RustyVdp::with_hal(hal);

    debug_log!(vdp, "rusty-vdp {} (host HAL)\r\n", VERSION);
    debug_log!(vdp, "DBGSerial OK\r\n");

    vdp.boot();
    let refresh_hz = vdp.mode().modeline.refresh_hz();
    thread::spawn(move || host_hal::serve(vdp, None));

    let mut ok = true;

    // MOS: the general poll handshake.
    assert_eq!(MOS_BOOT[..4], GENERAL_POLL);
    send(&mos, &GENERAL_POLL);

    let gp = receive(&mos.vdp_serial_rx, 3);
    let mode = receive(&mos.vdp_serial_rx, 10);
    println!("MOS: received GP {gp:?}, mode {mode:?}");

    if gp == [0x80, 1, 1] && mode == [0x86, 8, 128, 2, 224, 1, 80, 60, 16, 0] {
        println!("MOS: handshake OK");
    } else {
        println!("MOS: handshake FAILED");
        ok = false;
    }

    // MOS: the rest of its boot.
    send(&mos, &MOS_BOOT[4..]);
    let replies = receive(&mos.vdp_serial_rx, MOS_BOOT_REPLIES.len() - 13);

    if replies == MOS_BOOT_REPLIES[13..] {
        println!("MOS: boot replies OK");
    } else {
        println!("MOS: boot replies {replies:?} FAILED");
        ok = false;
    }

    // Video: the banner and MOS's boot messages must be on screen.
    let expected = [
        boot_banner().trim_end().to_string(),
        "Agon Platform MOS Version 3.0.2 Arthur".to_string(),
        String::new(),
        "/ *".to_string(),
    ];

    let mut shown = None;
    for _ in 0..30 {
        let Ok(frame) = mos.frame_rx.recv_timeout(MOS_TIMEOUT) else {
            break;
        };

        let rows = frame.text_rows([0, 0, 0]);
        let prompt = rows[3].strip_suffix('#').unwrap_or(&rows[3]);

        if rows[..3] == expected[..3] && prompt == expected[3] {
            shown = Some(rows);
            break;
        }
    }

    match shown {
        Some(rows) => {
            println!("video: screen text OK:");
            for row in rows.iter().take(5) {
                println!("  |{row}");
            }
        }
        None => {
            println!("video: MOS boot messages not shown FAILED");
            ok = false;
        }
    }

    // And frames keep coming at the modeline's refresh rate.
    let start = Instant::now();
    for _ in 0..TIMED_FRAMES {
        if mos.frame_rx.recv_timeout(MOS_TIMEOUT).is_err() {
            println!("video: frames stopped FAILED");
            return ExitCode::FAILURE;
        }
    }
    let measured = f64::from(TIMED_FRAMES) / start.elapsed().as_secs_f64();
    println!("video: {measured:.1} frames/s (modeline {refresh_hz:.2}Hz)");

    if (measured - refresh_hz).abs() > refresh_hz * 0.1 {
        println!("video: frame rate FAILED");
        ok = false;
    }

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Send bytes to the VDP over VDPSerial.
fn send(mos: &HostHALConnector, data: &[u8]) {
    for &b in data {
        mos.vdp_serial_tx.send(b).expect("VDP thread has gone");
    }
}

/// Receive up to `n` bytes from the VDP, stopping early on timeout.
fn receive(rx: &Receiver<u8>, n: usize) -> Vec<u8> {
    (0..n)
        .map_while(|_| rx.recv_timeout(MOS_TIMEOUT).ok())
        .collect()
}
