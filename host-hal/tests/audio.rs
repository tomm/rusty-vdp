//! Pulling audio from a HostHAL VDP through the connector, with notes
//! played by "MOS" over VDPSerial.

use crossbeam_channel::Receiver;
use std::thread;
use std::time::Duration;

use host_hal::{HostAudio, HostHAL, HostHALConnector};
use vdp_core::RustyVdp;
use vdp_core::audio::{DEFAULT_SAMPLE_RATE, SILENCE, STATUS_ACTIVE, STATUS_PLAYING};

const TIMEOUT: Duration = Duration::from_secs(5);

/// A VDP that has completed the handshake with "MOS".
fn start_vdp() -> HostHALConnector {
    let (hal, mos) = HostHAL::with_connector();
    let vdp = RustyVdp::with_hal(hal);
    thread::spawn(move || host_hal::run(vdp, None));

    send(&mos, &[23, 0, 0x80, 1]);
    receive(&mos.vdp_serial_rx, 3 + 10); // GP and mode packets
    mos
}

fn send(mos: &HostHALConnector, bytes: &[u8]) {
    for &b in bytes {
        mos.vdp_serial_tx.send(b).unwrap();
    }
}

fn receive(rx: &Receiver<u8>, n: usize) -> Vec<u8> {
    (0..n)
        .map(|_| rx.recv_timeout(TIMEOUT).expect("VDP reply"))
        .collect()
}

/// `VDU 23, 0, &85, channel, 1`: the channel's status.
fn status(mos: &HostHALConnector, channel: u8) -> u8 {
    send(mos, &[23, 0, 0x85, channel, 1]);
    let reply = receive(&mos.vdp_serial_rx, 4);
    assert_eq!(reply[..3], [0x85, 2, channel]);
    reply[3]
}

/// Read `ms` of audio at the current sample rate.
fn read_ms(audio: &HostAudio, ms: u32) -> Vec<u8> {
    audio.read((ms * audio.sample_rate()).div_ceil(1000) as usize)
}

fn edges(samples: &[u8]) -> usize {
    samples.windows(2).filter(|w| w[0] != w[1]).count()
}

#[test]
fn silence_before_boot() {
    let (_hal, mos) = HostHAL::with_connector();
    let audio = mos.audio;
    assert_eq!(audio.sample_rate(), DEFAULT_SAMPLE_RATE);
    assert!(audio.read(1000).iter().all(|&s| s == SILENCE));
}

#[test]
fn bell_from_mos_plays_when_read() {
    let mos = start_vdp();
    send(&mos, &[7]);
    // The status reply shows the bell has been processed: due to start at
    // the next ms of audio read.
    assert_eq!(status(&mos, 0), STATUS_PLAYING);

    let bell = read_ms(&mos.audio, 125);
    // 750 Hz for 124 ms (it starts 1 ms in): 93 cycles, two edges each.
    assert!(
        (184..=188).contains(&edges(&bell)),
        "{} edges",
        edges(&bell)
    );

    assert_eq!(status(&mos, 0), STATUS_ACTIVE | STATUS_PLAYING);
    read_ms(&mos.audio, 2);
    assert_eq!(status(&mos, 0), 0);
    assert!(read_ms(&mos.audio, 50).iter().all(|&s| s == SILENCE));
}

#[test]
fn time_stands_still_when_nothing_reads() {
    let mos = start_vdp();

    // Channel 1: volume 64, 440 Hz, 10 ms.
    send(&mos, &[23, 0, 0x85, 1, 0, 64, 0xB8, 1, 10, 0]);
    assert_eq!(receive(&mos.vdp_serial_rx, 4), [0x85, 2, 1, 1]);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(status(&mos, 1), STATUS_PLAYING);

    // Reading in small pieces is the same as reading at once.
    for _ in 0..12 {
        mos.audio.read(16);
    }
    assert_eq!(status(&mos, 1), 0);
}

#[test]
fn sample_rate_set_by_mos() {
    let mos = start_vdp();
    send(&mos, &[23, 0, 0x85, 255, 13, 0x40, 0x1F]); // 8000 Hz
    assert_eq!(receive(&mos.vdp_serial_rx, 4), [0x85, 2, 255, 1]);
    assert_eq!(mos.audio.sample_rate(), 8000);

    // A 100 ms note lasts 800 samples (plus the 1 ms before it starts).
    send(&mos, &[23, 0, 0x85, 0, 0, 127, 0xF4, 1, 100, 0]);
    assert_eq!(receive(&mos.vdp_serial_rx, 4), [0x85, 2, 0, 1]);
    mos.audio.read(800);
    assert_eq!(status(&mos, 0), STATUS_ACTIVE | STATUS_PLAYING);

    mos.audio.read(8);
    assert_eq!(status(&mos, 0), 0);

    // 65535: back to the default.
    send(&mos, &[23, 0, 0x85, 255, 13, 0xFF, 0xFF]);
    receive(&mos.vdp_serial_rx, 4);
    assert_eq!(mos.audio.sample_rate(), DEFAULT_SAMPLE_RATE);
}
