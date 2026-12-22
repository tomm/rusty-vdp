//! Replays platform MOS's boot over VDPSerial and checks what is shown.
//!
//! `data/mos_platform_boot.bin` is everything MOS (firmware/mos_platform.bin
//! in flexe-agon-emulator) sent the ESP32 firmware during boot, and
//! `data/mos_platform_boot_replies.bin` everything the firmware replied,
//! both captured by `make emu-test`.

use std::thread;
use std::time::{Duration, Instant};

use host_hal::{HostHAL, HostHALConnector};
use vdp_core::{RustyVdp, boot_banner};

const MOS_BOOT: &[u8] = include_bytes!("data/mos_platform_boot.bin");
const MOS_BOOT_REPLIES: &[u8] = include_bytes!("data/mos_platform_boot_replies.bin");
const TIMEOUT: Duration = Duration::from_secs(5);

fn start_vdp() -> HostHALConnector {
    let (hal, mos) = HostHAL::with_connector();
    let vdp = RustyVdp::with_hal(hal);
    thread::spawn(move || host_hal::run(vdp, None));
    mos
}

#[test]
fn mos_boot_messages_are_shown() {
    let mos = start_vdp();
    for &b in MOS_BOOT {
        mos.vdp_serial_tx.send(b).unwrap();
    }

    // The same replies as the ESP32 firmware gave the real MOS.
    let replies: Vec<u8> = (0..MOS_BOOT_REPLIES.len())
        .map(|_| mos.vdp_serial_rx.recv_timeout(TIMEOUT).expect("VDP reply"))
        .collect();
    assert_eq!(replies, MOS_BOOT_REPLIES);

    let expected = [
        boot_banner().trim_end().to_string(),
        "Agon Platform MOS Version 3.0.2 Arthur".to_string(),
        String::new(),
        "/ *".to_string(),
    ];

    let deadline = Instant::now() + TIMEOUT;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        let frame = mos.frame_rx.recv_timeout(TIMEOUT).expect("frame");
        let mut rows = frame.text_rows([0, 0, 0]);

        // The cursor flashes after the prompt.
        if let Some(prompt) = rows[3].strip_suffix('#') {
            rows[3] = prompt.to_string();
        }

        if rows[..4] == expected && rows[4..].iter().all(|r| r.is_empty()) {
            return;
        }

        last = rows;
    }
    panic!("screen never showed the MOS boot messages; last frame:\n{last:#?}");
}

#[test]
fn cursor_flashes_after_prompt() {
    let mos = start_vdp();
    for &b in MOS_BOOT {
        mos.vdp_serial_tx.send(b).unwrap();
    }

    // The cell after "/ *", frame by frame: on, off, on again, each phase
    // lasting agon-vdp's CURSOR_PHASE (640ms).
    let mut changes = Vec::new();
    let mut state = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while changes.len() < 3 && Instant::now() < deadline {
        let frame = mos.frame_rx.recv_timeout(TIMEOUT).expect("frame");
        let on = match frame.text_rows([0, 0, 0])[3].as_str() {
            "/ *#" => true,
            "/ *" => false,
            _ => continue, // MOS output not all shown yet.
        };

        if state != Some(on) && (on || state.is_some()) {
            changes.push((on, Instant::now()));
        }

        state = Some(on);
    }
    let seen: Vec<bool> = changes.iter().map(|c| c.0).collect();
    assert_eq!(seen, [true, false, true]);

    for pair in changes.windows(2) {
        let phase = pair[1].1 - pair[0].1;
        assert!(
            (540..=740).contains(&phase.as_millis()),
            "phase {phase:?}, expected about 640ms"
        );
    }
}
