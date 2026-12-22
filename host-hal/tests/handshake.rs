//! Plays MOS against a HostHAL VDP over the connector's VDPSerial
//! channels.

use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use host_hal::{HostHAL, HostHALConnector};
use vdp_core::{Hal, RustyVdp};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Start a booted VDP thread; return MOS's side of it.
fn start_vdp() -> HostHALConnector {
    let (hal, mos) = HostHAL::with_connector();
    let vdp = RustyVdp::with_hal(hal);
    thread::spawn(move || host_hal::run(vdp, None));
    mos
}

fn receive(rx: &Receiver<u8>, n: usize) -> Vec<u8> {
    (0..n)
        .map(|_| rx.recv_timeout(TIMEOUT).expect("VDP reply"))
        .collect()
}

#[test]
fn general_poll_handshake_over_vdp_serial() {
    let mos = start_vdp();

    // Noise before the poll is ignored.
    for b in [65, 66, 23, 0, 0x80, 1] {
        mos.vdp_serial_tx.send(b).unwrap();
    }

    // GP packet echoing 1, then mode 0 information.
    assert_eq!(receive(&mos.vdp_serial_rx, 3), [0x80, 1, 1]);
    assert_eq!(
        receive(&mos.vdp_serial_rx, 10),
        [0x86, 8, 128, 2, 224, 1, 80, 60, 16, 0]
    );

    // Later polls are answered too.
    for b in [23, 0, 0x80, 0x42] {
        mos.vdp_serial_tx.send(b).unwrap();
    }
    assert_eq!(receive(&mos.vdp_serial_rx, 3), [0x80, 1, 0x42]);

    // Nothing else is sent.
    assert_eq!(
        mos.vdp_serial_rx.recv_timeout(Duration::from_millis(300)),
        Err(RecvTimeoutError::Timeout)
    );
}

#[test]
fn unconnected_vdp_serial_times_out() {
    let mut hal = HostHAL::new();
    hal.vdp_serial_write(&[1, 2, 3]); // discarded, must not panic
    assert_eq!(hal.read_input(Duration::from_millis(20)), None);
}
