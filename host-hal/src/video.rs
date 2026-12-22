//! Host video: an in-memory framebuffer, and a scanout thread that sends
//! complete RGB888 frames at the mode's refresh rate, as a display would
//! scan out real hardware.

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use vdp_core::font::AGON_FONT;
use vdp_core::video::{
    HwSprite, PaletteBand, Rgb222, VideoFrame, VideoMode, band_for_row, clip_copy, clip_rect,
};

/// A complete frame as scanned out: `width` x `height` pixels, row-major,
/// 3 bytes (R, G, B) per pixel.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    /// The mode's refresh period, from its modeline, in microseconds:
    /// `1e6 / refresh rate` (about 16683.2 for 640x480@60Hz).
    pub frame_period_us: f64,
    pub rgb888: Vec<u8>,
}

impl Frame {
    /// The `[r, g, b]` of pixel `(x, y)`.
    pub fn pixel(&self, x: u16, y: u16) -> [u8; 3] {
        let i = (usize::from(y) * usize::from(self.width) + usize::from(x)) * 3;
        [self.rgb888[i], self.rgb888[i + 1], self.rgb888[i + 2]]
    }

    /// Read the text on the frame back, one string per 8x8 character row,
    /// by matching each cell against the Agon font. A pixel is ink if it
    /// differs from `paper`. A solid cell (the text cursor) reads as `#`,
    /// any other unrecognised cell as `?`. Trailing spaces are trimmed.
    pub fn text_rows(&self, paper: [u8; 3]) -> Vec<String> {
        (0..self.height / 8)
            .map(|row| {
                let line: String = (0..self.width / 8)
                    .map(|col| {
                        let mut cell = [0u8; 8];
                        for (py, bits) in (0u16..).zip(cell.iter_mut()) {
                            for px in 0..8 {
                                if self.pixel(col * 8 + px, row * 8 + py) != paper {
                                    *bits |= 0x80 >> px;
                                }
                            }
                        }

                        if cell == [0xff; 8] {
                            return '#';
                        }

                        (0x20u8..0x7f)
                            .find(|&c| AGON_FONT[usize::from(c)] == cell)
                            .map_or('?', char::from)
                    })
                    .collect();

                line.trim_end().to_string()
            })
            .collect()
    }
}

/// Frames that may queue up unreceived; further frames are dropped, like a
/// display that is not looking.
const FRAME_QUEUE: usize = 2;

/// How often the scanout thread checks for a mode while there is none.
const IDLE_POLL: Duration = Duration::from_millis(10);

/// The longest [`Video::swap_buffers`] waits for scanout to take a frame,
/// rather than hang if scanout has stopped. A frame takes at most 20ms.
const VBLANK_TIMEOUT: Duration = Duration::from_millis(100);

/// What the VDP and the scanout thread share.
struct Shared {
    screen: Mutex<Option<Screen>>,
    /// Notified each time scanout takes a frame: the vertical blank.
    vblank: Condvar,
}

/// The framebuffers of the current mode.
struct Screen {
    width: u16,
    height: u16,
    /// [`Frame::frame_period_us`].
    frame_period_us: f64,
    /// Pixel values: [`Rgb222::bits`], or hardware palette indices.
    /// Two buffers if double buffered.
    buffers: Vec<Vec<u8>>,
    /// The buffer drawn into; the other (if any) is shown.
    drawing: usize,
    /// Hardware palette; empty in 64-colour modes.
    palette: Vec<Rgb222>,
    /// The copper's bands of rows, as `(end row, palette)`, used instead
    /// of `palette` when there are any.
    bands: Vec<(u16, Vec<Rgb222>)>,
    /// Drawn over each frame as it is sent.
    hw_sprites: Vec<HwSprite>,
    /// Frames scanout has taken, in any mode.
    scans: u32,
    /// When it took the last of them (or this mode started).
    last_scan: Instant,
}

impl Screen {
    /// What is on screen, to convert once the lock is released: only the
    /// shown buffer, as the only one.
    fn snapshot(&self) -> Screen {
        Screen {
            width: self.width,
            height: self.height,
            frame_period_us: self.frame_period_us,
            buffers: vec![self.buffers[self.shown()].clone()],
            drawing: 0,
            palette: self.palette.clone(),
            bands: self.bands.clone(),
            hw_sprites: self.hw_sprites.clone(),
            scans: self.scans,
            last_scan: self.last_scan,
        }
    }

    fn shown(&self) -> usize {
        (self.drawing + 1) % self.buffers.len()
    }

    fn pixels(&mut self) -> &mut [u8] {
        &mut self.buffers[self.drawing]
    }
}

/// The VDP's side of host video. Dropping it stops scanout.
pub(crate) struct Video {
    shared: Arc<Shared>,
}

impl Video {
    /// Start scanout, sending frames to the returned receiver.
    pub(crate) fn start() -> (Video, Receiver<Frame>) {
        let shared = Arc::new(Shared {
            screen: Mutex::new(None),
            vblank: Condvar::new(),
        });

        let (tx, rx) = bounded(FRAME_QUEUE);
        let weak = Arc::downgrade(&shared);
        thread::Builder::new()
            .name("host-hal scanout".into())
            .spawn(move || scanout(weak, tx))
            .expect("cannot start scanout thread");

        (Video { shared }, rx)
    }

    fn lock(&self) -> MutexGuard<'_, Option<Screen>> {
        // A panic elsewhere while holding the lock leaves pixels, which are
        // always valid, so carry on.
        self.shared.screen.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_mode(&self, mode: &VideoMode) {
        let modeline = &mode.modeline;
        let (width, height) = (modeline.h_visible, modeline.v_visible);
        let size = usize::from(width) * usize::from(height);
        let colours = mode.info.colours;

        let mut screen = self.lock();
        let scans = screen.as_ref().map_or(0, |s| s.scans);

        *screen = Some(Screen {
            width,
            height,
            frame_period_us: modeline.frame_period_us(),
            buffers: vec![vec![0; size]; if mode.double_buffered { 2 } else { 1 }],
            drawing: 0,
            palette: if colours < 64 {
                vec![Rgb222::BLACK; usize::from(colours)]
            } else {
                Vec::new()
            },
            bands: Vec::new(),
            hw_sprites: Vec::new(),
            scans,
            last_scan: Instant::now(),
        });
    }

    pub(crate) fn set_palette(&self, palette: &[Rgb222]) {
        if let Some(s) = self.lock().as_mut() {
            for (d, &c) in s.palette.iter_mut().zip(palette) {
                *d = c;
            }

            s.bands.clear();
        }
    }

    pub(crate) fn set_palette_bands(&self, bands: &[PaletteBand]) {
        if let Some(s) = self.lock().as_mut()
            && !s.palette.is_empty()
        {
            s.bands = bands
                .iter()
                .map(|b| (b.end_row, b.palette.to_vec()))
                .collect();
        }
    }

    pub(crate) fn set_hw_sprites(&self, sprites: &[HwSprite]) {
        if let Some(s) = self.lock().as_mut() {
            s.hw_sprites = sprites.to_vec();
        }
    }

    /// Swap buffers (if double buffered), then wait for the vertical
    /// blank: until scanout has taken its next frame, which shows the
    /// buffer just drawn. Platform VDP waits likewise in every mode, and
    /// programs rely on it for timing.
    pub(crate) fn swap_buffers(&self) {
        let mut guard = self.lock();
        let Some(s) = guard.as_mut() else { return };

        s.drawing = s.shown();
        let scans = s.scans;

        let _ = self
            .shared
            .vblank
            .wait_timeout_while(guard, VBLANK_TIMEOUT, |screen| {
                screen.as_ref().is_some_and(|s| s.scans == scans)
            });
    }

    /// The frame scanout has last taken, and how long ago; `None` before
    /// the first mode.
    pub(crate) fn frame(&self) -> Option<VideoFrame> {
        self.lock().as_ref().map(|s| VideoFrame {
            count: s.scans,
            elapsed: s.last_scan.elapsed(),
        })
    }

    pub(crate) fn write_span(&self, x: u16, y: u16, pixels: &[u8]) {
        if let Some(s) = self.lock().as_mut() {
            let len = u16::try_from(pixels.len()).unwrap_or(u16::MAX);
            if let Some((x, y, w, _)) = clip_rect(s.width, s.height, x, y, len, 1) {
                let start = usize::from(y) * usize::from(s.width) + usize::from(x);
                s.pixels()[start..start + usize::from(w)]
                    .copy_from_slice(&pixels[..usize::from(w)]);
            }
        }
    }

    pub(crate) fn read_span(&self, x: u16, y: u16, pixels: &mut [u8]) {
        if let Some(s) = self.lock().as_mut() {
            let len = u16::try_from(pixels.len()).unwrap_or(u16::MAX);
            if let Some((x, y, w, _)) = clip_rect(s.width, s.height, x, y, len, 1) {
                let start = usize::from(y) * usize::from(s.width) + usize::from(x);
                pixels[..usize::from(w)]
                    .copy_from_slice(&s.pixels()[start..start + usize::from(w)]);
            }
        }
    }

    pub(crate) fn fill_rect(&self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        if let Some(s) = self.lock().as_mut()
            && let Some((x, y, w, h)) = clip_rect(s.width, s.height, x, y, w, h)
        {
            for row in y..y + h {
                let start = usize::from(row) * usize::from(s.width) + usize::from(x);
                s.pixels()[start..start + usize::from(w)].fill(pixel);
            }
        }
    }

    pub(crate) fn xor_rect(&self, x: u16, y: u16, w: u16, h: u16, pixel: u8) {
        if let Some(s) = self.lock().as_mut()
            && let Some((x, y, w, h)) = clip_rect(s.width, s.height, x, y, w, h)
        {
            for row in y..y + h {
                let start = usize::from(row) * usize::from(s.width) + usize::from(x);
                for p in &mut s.pixels()[start..start + usize::from(w)] {
                    *p ^= pixel;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn copy_rect(&self, sx: u16, sy: u16, w: u16, h: u16, dx: u16, dy: u16) {
        let mut guard = self.lock();
        let Some(s) = guard.as_mut() else { return };
        let Some((sx, sy, w, h, dx, dy)) = clip_copy(s.width, s.height, sx, sy, w, h, dx, dy)
        else {
            return;
        };

        let stride = usize::from(s.width);
        let w = usize::from(w);

        // Copy rows in the order that never overwrites unread source rows.
        let rows: Box<dyn Iterator<Item = u16>> = if dy > sy {
            Box::new((0..h).rev())
        } else {
            Box::new(0..h)
        };

        for r in rows {
            let src = usize::from(sy + r) * stride + usize::from(sx);
            let dst = usize::from(dy + r) * stride + usize::from(dx);
            s.pixels().copy_within(src..src + w, dst);
        }
    }
}

/// Scanout thread: once per frame period, convert the framebuffer to RGB888
/// and send it. Ends when the [`Video`] is dropped or the receiver is gone.
fn scanout(shared: Weak<Shared>, tx: Sender<Frame>) {
    let mut next = Instant::now();
    loop {
        let Some(shared) = shared.upgrade() else {
            return;
        };

        // Only copy under the lock: converting takes longer, more than a
        // frame period in an unoptimised build, and holding the lock that
        // long starves the VDP of its framebuffer.
        let shown = shared
            .screen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(|s| {
                s.scans = s.scans.wrapping_add(1);
                s.last_scan = Instant::now();
                s.snapshot()
            });

        shared.vblank.notify_all();
        drop(shared);

        let period = shown.as_ref().map_or(IDLE_POLL, |s| {
            Duration::from_secs_f64(s.frame_period_us / 1e6)
        });

        if let Some(s) = shown {
            match tx.try_send(to_frame(&s)) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => return,
            }
        }

        // Fixed-rate schedule; if we fall behind, restart from now.
        next += period;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

fn to_frame(screen: &Screen) -> Frame {
    let pixels = &screen.buffers[screen.shown()];
    let bands: Vec<PaletteBand> = screen
        .bands
        .iter()
        .map(|(end_row, palette)| PaletteBand {
            end_row: *end_row,
            palette,
        })
        .collect();

    let mut rgb888 = Vec::with_capacity(pixels.len() * 3);
    let mut row = vec![Rgb222::BLACK; usize::from(screen.width)];

    for (y, line) in (0..screen.height).zip(pixels.chunks(usize::from(screen.width))) {
        let palette = if bands.is_empty() {
            &screen.palette[..]
        } else {
            bands[band_for_row(&bands, y)].palette
        };

        for (c, &p) in row.iter_mut().zip(line) {
            *c = if palette.is_empty() {
                Rgb222::new(p)
            } else {
                palette
                    .get(usize::from(p))
                    .copied()
                    .unwrap_or(Rgb222::BLACK)
            };
        }

        for sprite in &screen.hw_sprites {
            draw_hw_sprite_row(sprite, y, &mut row);
        }

        for c in &row {
            rgb888.extend_from_slice(&c.to_rgb888());
        }
    }

    Frame {
        width: screen.width,
        height: screen.height,
        frame_period_us: screen.frame_period_us,
        rgb888,
    }
}

/// Draw row `y` of the screen's part of a hardware sprite over `row`.
fn draw_hw_sprite_row(sprite: &HwSprite, y: u16, row: &mut [Rgb222]) {
    let width = u16::try_from(row.len()).unwrap_or(u16::MAX);
    let Some((x, first, n)) = sprite.span(y, width) else {
        return;
    };

    for (i, c) in row[x..x + n].iter_mut().enumerate() {
        if let Some(p) = sprite.pixel(first + i) {
            *c = if sprite.xor {
                Rgb222::new(c.bits() ^ p.bits())
            } else {
                p
            };
        }
    }
}
