//! Checks the frames a HostHAL VDP scans out through the connector.

use crossbeam_channel::{Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use host_hal::{Frame, HostHAL, HostHALConnector};
use vdp_core::video::{DEFAULT_PALETTE_64, VideoMode, test_pattern_pixel};
use vdp_core::{Hal, RustyVdp};

const TIMEOUT: Duration = Duration::from_secs(5);

fn new_vdp() -> (RustyVdp<HostHAL>, HostHALConnector) {
    let (hal, mos) = HostHAL::with_connector();
    (RustyVdp::with_hal(hal), mos)
}

/// A frame showing everything drawn so far: `rx` is drained of stale
/// frames, then one more is skipped, which may have been copied from the
/// framebuffer before the drawing and converted since.
fn fresh_frame(rx: &Receiver<Frame>) -> Frame {
    while rx.try_recv().is_ok() {}

    rx.recv_timeout(TIMEOUT).expect("frame");
    rx.recv_timeout(TIMEOUT).expect("frame")
}

/// Expected RGB888, computed per pixel straight from agon-vdp's tables.
fn expected_pixel(x: u16, y: u16) -> [u8; 3] {
    let c = DEFAULT_PALETTE_64[usize::from(test_pattern_pixel(320, 240, x, y))].bits();
    [(c >> 4 & 3) * 0x55, (c >> 2 & 3) * 0x55, (c & 3) * 0x55]
}

#[test]
fn no_frames_before_a_mode_is_set() {
    let (_vdp, mos) = new_vdp();
    thread::sleep(Duration::from_millis(100));
    assert_eq!(mos.frame_rx.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn boot_scans_out_banner_on_black_640x480() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();

    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!((frame.width, frame.height), (640, 480));
    assert_eq!(frame.rgb888.len(), 640 * 480 * 3);

    // The banner is white on the top text row; the rest is black.
    let (top, rest) = frame.rgb888.split_at(640 * 8 * 3);
    assert!(top.iter().all(|&b| b == 0 || b == 0xff));
    assert!(top.contains(&0xff));
    assert!(rest.iter().all(|&b| b == 0));
}

#[test]
fn test_pattern_scanned_out_exactly() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();
    vdp.set_mode(VideoMode::MODE_8).unwrap();
    vdp.draw_test_pattern();

    let frame = fresh_frame(&mos.frame_rx);
    for y in 0..240 {
        for x in 0..320 {
            assert_eq!(frame.pixel(x, y), expected_pixel(x, y), "pixel ({x}, {y})");
        }
    }

    // Spot checks against agon-vdp's colourLookup.
    assert_eq!(frame.pixel(0, 0), [0xff, 0xff, 0xff]); // border: white
    assert_eq!(frame.pixel(32 + 32, 24), [0xaa, 0, 0]); // logical 1: dark red
    assert_eq!(frame.pixel(32 + 32, 24 + 24), [0xff, 0, 0]); // logical 9: bright red
}

#[test]
fn frames_arrive_at_modeline_refresh_rate() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();
    let refresh = vdp.mode().modeline.refresh_hz();
    fresh_frame(&mos.frame_rx);

    let start = Instant::now();
    for _ in 0..30 {
        mos.frame_rx.recv_timeout(TIMEOUT).expect("frame");
    }

    let measured = 30.0 / start.elapsed().as_secs_f64();
    assert!(
        (measured - refresh).abs() < refresh * 0.1,
        "{measured:.1} frames/s, expected {refresh:.2}"
    );
}

#[test]
fn frame_carries_modeline_refresh_period() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();
    let frame = fresh_frame(&mos.frame_rx);

    // Mode 0 is 640x480@60Hz: 800 clocks x 525 lines at 25.175 MHz.
    assert_eq!(
        frame.frame_period_us,
        1e6 / (25_175_000.0 / (800.0 * 525.0))
    );

    vdp.set_mode(VideoMode::MODE_8).unwrap();
    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.frame_period_us, vdp.mode().modeline.frame_period_us());
}

#[test]
fn drawing_after_boot_is_visible() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();

    // Mode 0 is paletted: pixel value 12 is logical colour 12, blue.
    vdp.hal().video_fill_rect(10, 20, 1, 1, 12);

    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(10, 20), [0, 0, 0xff]);
    assert_eq!(frame.pixel(11, 20), [0, 0, 0]);
}

#[test]
fn paletted_mode_scans_out_through_the_palette() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();

    // Mode 9: 320x240, 16 colours. Red on blue, then recolour red.
    vdp.write_vdu(&[22, 9, 17, 9, 17, 132, 12, b'H']);
    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!((frame.width, frame.height), (320, 240));
    assert_eq!(frame.pixel(1, 0), [0xff, 0, 0]); // ink: bright red
    assert_eq!(frame.pixel(0, 0), [0, 0, 0xaa]); // paper: dark blue

    vdp.write_vdu(&[19, 9, 255, 0xff, 0xff, 0]);
    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(1, 0), [0xff, 0xff, 0]);
    assert_eq!(frame.pixel(0, 0), [0, 0, 0xaa]);
}

#[test]
fn double_buffered_mode_shows_drawing_after_a_swap() {
    let (mut vdp, mos) = new_vdp();
    vdp.boot();

    vdp.write_vdu(&[22, 139, 17, 129, 12]); // 2 colours, white paper
    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(5, 5), [0, 0, 0]);

    vdp.write_vdu(&[23, 0, 0xC3]);
    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(5, 5), [0xff, 0xff, 0xff]);
}

/// Platform VDP's switchBuffer waits for VSYNC in every mode, and programs
/// (such as the tile engine demos) rely on it for timing.
#[test]
fn swap_waits_for_vblank_in_single_and_double_buffered_modes() {
    for mode in [8u8, 136] {
        let (mut vdp, mos) = new_vdp();
        vdp.boot();
        vdp.write_vdu(&[22, mode]);
        fresh_frame(&mos.frame_rx);

        let frames = 30;
        let start = Instant::now();
        for _ in 0..frames {
            vdp.write_vdu(&[23, 0, 0xC3]);
            while mos.frame_rx.try_recv().is_ok() {}
        }

        let elapsed = start.elapsed();
        // 60Hz: 30 frames take about 500ms.
        assert!(
            elapsed >= Duration::from_millis(400) && elapsed < Duration::from_millis(1500),
            "mode {mode}: {frames} swaps took {elapsed:?}"
        );
    }
}

#[test]
fn palette_bands_and_hardware_sprites_scanned_out() {
    use vdp_core::buffers::BlockData;
    use vdp_core::video::{HwSprite, PaletteBand, Rgb222};

    let (mut hal, mos) = HostHAL::with_connector();

    // 320x240, 4 colours: all pixel value 1.
    hal.video_set_mode(&VideoMode::by_number(10, false).unwrap())
        .unwrap();
    hal.video_fill_rect(0, 0, 320, 240, 1);

    let red = Rgb222::from_levels(3, 0, 0);
    let green = Rgb222::from_levels(0, 3, 0);
    let p0 = [Rgb222::BLACK, red, Rgb222::BLACK, Rgb222::BLACK];
    let p1 = [Rgb222::BLACK, green, Rgb222::BLACK, Rgb222::BLACK];

    // Rows 0-9 red, 10-19 green, then red (the last band) to the bottom.
    let bands = [
        PaletteBand {
            end_row: 10,
            palette: &p0,
        },
        PaletteBand {
            end_row: 20,
            palette: &p1,
        },
        PaletteBand {
            end_row: 20,
            palette: &p0,
        },
    ];

    hal.video_set_palette_bands(&bands);
    // A 2x1 RGBA2222 sprite at (-1, 30), blue then transparent, and a 1x1
    // one XORing white onto (5, 30).
    let blue = BlockData::new(vec![0xF0, 0x00]);
    let white = BlockData::new(vec![0xFF]);
    let sprite = |x, data, xor| HwSprite {
        x,
        y: 30,
        width: if xor { 1 } else { 2 },
        height: 1,
        rgba8888: false,
        xor,
        data,
    };
    hal.video_set_hw_sprites(&[sprite(-1, blue, false), sprite(5, white, true)]);

    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(0, 9), [0xff, 0, 0]);
    assert_eq!(frame.pixel(0, 10), [0, 0xff, 0]);
    assert_eq!(frame.pixel(0, 25), [0xff, 0, 0]);

    // The sprite's second pixel is on screen, and transparent.
    assert_eq!(frame.pixel(0, 30), [0xff, 0, 0]);
    assert_eq!(frame.pixel(5, 30), [0, 0xff, 0xff]);

    // A single palette takes the bands away; a mode change the sprites.
    hal.video_set_palette(&p1);
    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(0, 0), [0, 0xff, 0]);
    assert_eq!(frame.pixel(5, 30), [0xff, 0, 0xff]);

    hal.video_set_mode(&VideoMode::by_number(10, false).unwrap())
        .unwrap();
    hal.video_set_palette(&p1);

    let frame = fresh_frame(&mos.frame_rx);
    assert_eq!(frame.pixel(5, 30), [0, 0, 0]);
}
