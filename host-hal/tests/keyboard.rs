//! Typing on a HostHAL VDP's keyboard: keycode packets reach MOS over
//! VDPSerial, and the VDP drives the keyboard's LEDs and repeat rate.

use crossbeam_channel::Receiver;
use std::thread;
use std::time::Duration;

use host_hal::{HostHAL, HostHALConnector, KeyEvent, KeyboardState, Leds};
use vdp_core::RustyVdp;
use vdp_core::keyboard::vk;

const TIMEOUT: Duration = Duration::from_secs(5);

/// A VDP that has completed the handshake with "MOS".
fn start_vdp() -> HostHALConnector {
    let (hal, mos) = HostHAL::with_connector();
    let vdp = RustyVdp::with_hal(hal);
    thread::spawn(move || host_hal::run(vdp, None));
    for b in [23, 0, 0x80, 1] {
        mos.vdp_serial_tx.send(b).unwrap();
    }

    receive(&mos.vdp_serial_rx, 3 + 10); // GP and mode packets
    mos
}

fn receive(rx: &Receiver<u8>, n: usize) -> Vec<u8> {
    (0..n)
        .map(|_| rx.recv_timeout(TIMEOUT).expect("VDP reply"))
        .collect()
}

#[test]
fn typed_keys_reach_mos() {
    let mos = start_vdp();

    // "Hi" with left shift for the H, then return.
    for ev in [
        KeyEvent::down(0x12),
        KeyEvent::down(0x33),
        KeyEvent::up(0x33),
        KeyEvent::up(0x12),
        KeyEvent::down(0x43),
        KeyEvent::up(0x43),
        KeyEvent::down(0x5A),
        KeyEvent::up(0x5A),
    ] {
        mos.key_tx.send(ev).unwrap();
    }

    let packets = receive(&mos.vdp_serial_rx, 8 * 6);
    let downs: Vec<(u8, u16)> = packets
        .chunks(6)
        .inspect(|p| assert_eq!(p[..2], [0x81, 4]))
        .filter(|p| p[5] == 1)
        .map(|p| (p[2], u16::from(p[4])))
        .collect();

    assert_eq!(
        downs,
        [
            (0, vk::LSHIFT),
            (b'H', vk::upper(b'H')),
            (b'i', vk::lower(b'i')),
            (0x0D, vk::RETURN)
        ]
    );
}

#[test]
fn keys_and_vdu_output_interleave() {
    let mos = start_vdp();

    // A key arrives while MOS is mid-way through a command.
    mos.vdp_serial_tx.send(31).unwrap(); // TAB(...
    mos.vdp_serial_tx.send(2).unwrap();
    mos.key_tx.send(KeyEvent::down(0x1C)).unwrap();
    mos.vdp_serial_tx.send(3).unwrap(); // ...2, 3)
    assert_eq!(
        receive(&mos.vdp_serial_rx, 6),
        [0x81, 4, b'a', 0, vk::lower(b'a') as u8, 1]
    );

    // And the VDP still answers MOS: cursor position request.
    for b in [23, 0, 0x82] {
        mos.vdp_serial_tx.send(b).unwrap();
    }
    assert_eq!(receive(&mos.vdp_serial_rx, 4), [0x82, 2, 2, 3]);
}

#[test]
fn vdp_sets_keyboard_leds_and_repeat() {
    let mos = start_vdp();

    // At boot: agon-vdp's defaults.
    assert_eq!(
        mos.keyboard_rx.recv_timeout(TIMEOUT),
        Ok(KeyboardState::default())
    );

    // Caps lock toggles on release.
    mos.key_tx.send(KeyEvent::down(0x58)).unwrap();
    mos.key_tx.send(KeyEvent::up(0x58)).unwrap();
    let s = mos.keyboard_rx.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(
        s.leds,
        Leds {
            caps: true,
            ..Leds::default()
        }
    );

    // MOS sets the repeat: VDU 23, 0, &88, 250; 50; 255 (LEDs unchanged).
    for b in [23, 0, 0x88, 250, 0, 50, 0, 255] {
        mos.vdp_serial_tx.send(b).unwrap();
    }
    let s = mos.keyboard_rx.recv_timeout(TIMEOUT).unwrap();
    assert_eq!((s.delay_ms, s.rate_ms, s.leds.caps), (250, 50, true));

    // The VDP's reply follows the two caps lock key packets.
    let replies = receive(&mos.vdp_serial_rx, 2 * 6 + 7);
    assert_eq!(replies[12..], [0x88, 5, 250, 0, 50, 0, 0b010]);
}
