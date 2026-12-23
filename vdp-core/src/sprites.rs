//! Sprites (`VDU 23, 27`, commands 4-21, `&26`, `&35`), as agon-vdp's
//! `sprites.h` and vdp-gl's software sprites.
//!
//! The first `active` sprites are drawn over everything else. Before
//! anything is drawn on the screen they are taken off it (each one's saved
//! background is put back) and they are drawn again, at their current
//! positions and frames, once drawing stops: when VDPSerial goes quiet, or
//! a frame after they were taken off if it does not. So moving a sprite or
//! changing its frame shows at the next refresh (command 15) or drawing.
//!
//! Terminal mode's sprites (FabGL's `ESC _ G SPRITE...`) are a list of
//! their own, with their own bitmaps. As in agon-vdp, where FabGL hands
//! them to the display controller in place of agon-vdp's, they are shown
//! instead of these from `SPRITECOUNT` until command 7 changes how many of
//! these are active, or the terminal ends.
//!
//! Hardware sprites (command 19, behind test flag 2) are not drawn into the
//! framebuffer: the HAL draws them over the picture as it is sent
//! ([`Hal::video_set_hw_sprites`]), so they move, change frame and show or
//! hide at once, with no refresh. As vdp-gl's, they show their bitmaps'
//! colours whatever the mode, and only RGBA8888 and RGBA2222 bitmaps; a
//! mono (mask) frame or a plotting mode other than 0 makes a sprite
//! software again.

use std::collections::HashMap;
use std::time::Instant;

use crate::bitmaps::{Bitmap, BitmapPaint, Format};
use crate::draw::{PAINT_SET, Pen};
use crate::text::Rect;
use crate::video::HwSprite;
use crate::{Hal, RustyVdp, graphics_log, packed};

/// Number of sprites (agon-vdp's `MAX_SPRITES`).
pub const MAX_SPRITES: usize = 256;

/// Test flag (VDP variable) allowing hardware sprites (agon-vdp's
/// `TESTFLAG_HW_SPRITES`).
pub(crate) const TESTFLAG_HW_SPRITES: u16 = 2;
/// VDP variable making sprites hardware when they are reset, with
/// [`TESTFLAG_HW_SPRITES`] (agon-vdp's `VDPVAR_AUTO_HW_SPRITES`).
pub(crate) const VDPVAR_AUTO_HW_SPRITES: u16 = 0x0400;
/// fabgl's `PaintMode::XOR`.
const PAINT_XOR: u8 = 3;

/// The screen under a sprite as it was drawn.
#[derive(Clone, Debug)]
struct Saved {
    area: Rect,
    /// A row at a time: the framebuffer's words that hold them
    /// ([`Hal::video_packed_row`]) or, if the HAL has none, as if it had 8
    /// bits a pixel.
    pixels: Vec<u32>,
}

/// Bitmaps made up as packed pixels, to show sprites quickly.
///
/// One is made up when it is shown for the second time running, so not for
/// animations that change frame every time; and forgotten once it is not
/// shown.
#[derive(Debug)]
pub(crate) struct Images {
    list: Vec<CachedImage>,
    /// Bytes the images take.
    size: usize,
    /// What they were made up with.
    lut: [u8; 64],
}

/// The most memory [`Images`] takes: it is likely to be internal RAM.
const MAX_IMAGE_BYTES: usize = 16 * 1024;

type Key = ((u32, u32), u16, u16, Format);

fn key(bitmap: &Bitmap) -> Key {
    let stamp = bitmap.data.stamp();
    (stamp, bitmap.width, bitmap.height, bitmap.format)
}

/// The most bitmaps kept made up for plotting.
const MAX_PLOTTED: usize = 8;

#[derive(Debug)]
struct CachedImage {
    /// Which bitmap: [`crate::buffers::BlockData::stamp`], and how its
    /// block is used.
    key: Key,
    /// `None` when it has been shown only once, or if there is no room.
    image: Option<packed::Image>,
    size: usize,
    /// Shown since the list was last cleared of those that are not.
    used: bool,
}

impl Default for Images {
    fn default() -> Self {
        Images {
            list: Vec::new(),
            size: 0,
            lut: [0; 64],
        }
    }
}

impl Images {
    /// `bitmap` (which must have colours) made up, if it is worth it.
    fn get(&mut self, bitmap: &Bitmap, bpp: u8) -> Option<&packed::Image> {
        let key = key(bitmap);

        let Some(i) = self.list.iter().position(|c| c.key == key) else {
            self.list.push(CachedImage {
                key,
                image: None,
                size: 0,
                used: true,
            });
            return None;
        };

        let c = &mut self.list[i];
        c.used = true;

        if c.image.is_none() {
            let (w, h) = (usize::from(bitmap.width), usize::from(bitmap.height));
            let size = packed::Image::size(bpp, w, h);
            if self.size + size <= MAX_IMAGE_BYTES {
                c.image = Some(bitmap.packed_image(bpp, &self.lut));
                c.size = size;
                self.size += size;
            }
        }

        c.image.as_ref()
    }

    /// `bitmap` made up, for plotting: it is kept until others have been
    /// plotted.
    pub(crate) fn plotted(
        &mut self,
        bitmap: &Bitmap,
        bpp: u8,
        lut: &[u8; 64],
    ) -> Option<&packed::Image> {
        self.start(lut);
        if self.list.len() >= MAX_PLOTTED && !self.list.iter().any(|c| c.key == key(bitmap)) {
            *self = Images {
                lut: *lut,
                ..Images::default()
            };
        }

        self.get(bitmap, bpp)
    }

    /// Before sprites are shown: images made up with other colours are no
    /// use.
    fn start(&mut self, lut: &[u8; 64]) {
        if self.lut != *lut {
            *self = Images {
                lut: *lut,
                ..Images::default()
            };
        }
    }

    /// After sprites are shown: forget what none of them were.
    fn end(&mut self) {
        if self.list.is_empty() {
            return;
        }

        self.list.retain_mut(|c| std::mem::take(&mut c.used));
        self.size = self.list.iter().map(|c| c.size).sum();
    }
}

/// One sprite (vdp-gl's `Sprite`).
#[derive(Clone, Debug)]
pub struct Sprite {
    /// Top left, in screen pixels.
    pub x: i16,
    pub y: i16,
    /// Bitmap buffer IDs.
    pub frames: Vec<u16>,
    /// Index into `frames`; can be -1 after "previous frame" with no
    /// frames, as in vdp-gl.
    pub current_frame: i16,
    pub visible: bool,
    /// GCOL plotting mode it is drawn with (command 18).
    pub paint: u8,
    /// Drawn by the HAL as the picture is sent (command 19).
    pub hardware: bool,
    saved: Option<Saved>,
}

impl Default for Sprite {
    /// As vdp-gl's constructor: note that a new sprite is visible.
    fn default() -> Self {
        Sprite {
            x: 0,
            y: 0,
            frames: Vec::new(),
            current_frame: 0,
            visible: true,
            paint: 0,
            hardware: false,
            saved: None,
        }
    }
}

impl Sprite {
    /// The bitmap ID of the frame shown.
    pub fn frame(&self) -> Option<u16> {
        usize::try_from(self.current_frame)
            .ok()
            .and_then(|i| self.frames.get(i).copied())
    }

    /// agon-vdp's `clearSpriteFrames`.
    fn clear_frames(&mut self) {
        self.visible = false;
        self.current_frame = 0;
        self.frames.clear();
    }
}

/// One of terminal mode's sprites (FabGL's `Sprite`, as its terminal makes
/// them).
#[derive(Clone, Debug)]
pub(crate) struct TermSprite {
    pub x: i16,
    pub y: i16,
    pub frames: Vec<Bitmap>,
    pub current_frame: i32,
    pub visible: bool,
    saved: Option<Saved>,
}

impl Default for TermSprite {
    fn default() -> Self {
        TermSprite {
            x: 0,
            y: 0,
            frames: Vec::new(),
            current_frame: 0,
            visible: true,
            saved: None,
        }
    }
}

/// All sprites and their state.
#[derive(Debug)]
pub struct Sprites {
    /// Sprites 0 to `list.len() - 1`: the rest have not been used yet. The
    /// list grows as they are, as 256 sprites at once would take internal
    /// RAM on the ESP32 that the largest modes need.
    pub list: Vec<Sprite>,
    /// Whether a sprite not used yet is visible: true until all sprites
    /// are reset.
    fresh_visible: bool,
    /// Whether a sprite not used yet is hardware: as the last reset made
    /// them.
    fresh_hardware: bool,
    /// The hardware sprites last sent to the HAL.
    hw_sent: Vec<HwSprite>,
    /// The sprite commands act on.
    pub current: u8,
    /// How many sprites, from 0, are on the screen (command 7).
    pub active: u8,
    /// Taken off the screen for drawing.
    hidden: bool,
    /// Since when, if there were sprites on the screen to take off. With
    /// none there is nothing to keep off for a frame, and reading the
    /// clock (about 2us on the ESP32) for every command drawn is not free.
    hidden_at: Option<Instant>,
    /// For each bitmap, the sprites that have used it as a frame. As in
    /// agon-vdp, nothing is taken off this list until the bitmap goes, when
    /// all of them lose their frames.
    users: HashMap<u16, Vec<u8>>,
    /// The buffers of what was under the sprites taken off the screen, to
    /// use again when they are next shown: the last on top, so that each
    /// sprite gets its own back. None are kept past that.
    spare: Vec<Vec<u32>>,
    images: Images,
    /// Terminal mode's sprites.
    pub(crate) terminal: Vec<TermSprite>,
    /// The terminal's sprites are shown, not these.
    pub(crate) terminal_shown: bool,
}

impl Default for Sprites {
    fn default() -> Self {
        Sprites {
            list: Vec::new(),
            fresh_visible: true,
            fresh_hardware: false,
            hw_sent: Vec::new(),
            current: 0,
            active: 0,
            hidden: false,
            hidden_at: None,
            users: HashMap::new(),
            spare: Vec::new(),
            images: Images::default(),
            terminal: Vec::new(),
            terminal_shown: false,
        }
    }
}

/// The screen rows of `area`, which is on the screen.
fn area_rows(area: Rect) -> core::ops::Range<u16> {
    area.y1 as u16..area.y2 as u16 + 1
}

impl<H: Hal> RustyVdp<H> {
    fn sprite_mut(&mut self) -> &mut Sprite {
        let i = usize::from(self.sprites.current);
        let (visible, hardware) = (self.sprites.fresh_visible, self.sprites.fresh_hardware);

        if self.sprites.list.len() <= i {
            self.sprites.list.resize(
                i + 1,
                Sprite {
                    visible,
                    hardware,
                    ..Sprite::default()
                },
            );
        }

        &mut self.sprites.list[i]
    }

    /// How many sprites are both active and used (none while the
    /// terminal's are shown).
    fn active_count(&self) -> usize {
        if self.sprites.terminal_shown {
            return 0;
        }

        usize::from(self.sprites.active).min(self.sprites.list.len())
    }

    /// Put back what was under a sprite. Sprites come off in the opposite
    /// order to that they were drawn in, with nothing else drawn since, so
    /// whole words can go back, though they may hold pixels beside it too.
    fn restore(&mut self, Saved { area, pixels }: Saved) {
        let (x, w) = (area.x1 as usize, area.width() as usize);
        let stride = pixels.len() / area.height() as usize;

        let mut from = pixels.chunks_exact(stride);
        let packed = self.hal.video_packed_rows(area_rows(area), |row| {
            if let Some(from) = from.next() {
                packed::copy_words(&mut row.words[packed::words(row.bpp, x, w)], from);
            }
        });

        if !packed {
            for (from, y) in pixels.chunks_exact(stride).zip(area.y1..) {
                let mut row = vec![0; w];
                packed::read(from, 8, 0, &mut row);
                self.hal.video_write_span(x as u16, y as u16, &row);
            }
        }

        self.sprites.spare.push(pixels);
    }

    /// Save what is under `area` (clipped to the screen), if anything.
    fn save(&mut self, area: Rect) -> Option<Saved> {
        let area = area.intersect(&self.screen_rect())?;
        let (x, w) = (area.x1 as usize, area.width() as usize);

        let mut pixels = self.sprites.spare.pop().unwrap_or_default();
        let bpp = self.hal.video_packed_row(0).map(|row| row.bpp);
        let columns = packed::words(bpp.unwrap_or(8), x, w);
        let stride = columns.len();
        pixels.resize(stride * area.height() as usize, 0);

        let mut to = pixels.chunks_exact_mut(stride);
        let packed = self.hal.video_packed_rows(area_rows(area), |row| {
            if let Some(to) = to.next() {
                packed::copy_words(to, &row.words[columns.clone()]);
            }
        });

        if !packed {
            pixels.clear();
        }
        if !packed {
            for y in area.y1..=area.y2 {
                let mut row = vec![0; w];
                self.hal.video_read_span(x as u16, y as u16, &mut row);

                let at = pixels.len();
                pixels.resize(at + packed::words(8, 0, w).len(), 0);
                packed::write(&mut pixels[at..], 8, 0, &row);
            }
        }

        Some(Saved { area, pixels })
    }

    /// Draw `bitmap` for a sprite at `(x, y)`: quickly if it can be, which
    /// is if it is all on the screen, in its own colours.
    fn draw_sprite(&mut self, bitmap: &Bitmap, (x, y): (i32, i32), area: Rect, pen: Pen) {
        if pen.paint == PAINT_SET
            && bitmap.has_colours()
            && area.intersect(&pen.clip) == Some(area)
            && let Some(bpp) = self.hal.video_packed_row(0).map(|r| r.bpp)
            && let Some(image) = self.sprites.images.get(bitmap, bpp)
        {
            crate::bitmaps::draw_image(&mut self.hal, image, area);
            return;
        }

        self.draw_bitmap_data(bitmap, x, y, BitmapPaint { pen, solid: false });
    }

    /// Take the active sprites off the screen, putting back what was under
    /// them, last first (vdp-gl's `hideSprites`). Called before drawing.
    pub(crate) fn hide_sprites(&mut self) {
        if self.sprites.hidden {
            return;
        }

        self.sprites.hidden = true;
        let on_screen = self.active_count() > 0
            || (self.sprites.terminal_shown && !self.sprites.terminal.is_empty());
        self.sprites.hidden_at = on_screen.then(Instant::now);

        for i in (0..self.active_count()).rev() {
            if let Some(saved) = self.sprites.list[i].saved.take() {
                self.restore(saved);
            }
        }

        for i in (0..self.sprites.terminal.len()).rev() {
            if let Some(saved) = self.sprites.terminal[i].saved.take() {
                self.restore(saved);
            }
        }
    }

    /// Draw the active sprites that are visible and have a frame, first
    /// first, saving what is under them (vdp-gl's `showSprites`).
    pub(crate) fn show_sprites(&mut self) {
        if !std::mem::take(&mut self.sprites.hidden) {
            return;
        }

        self.sprites.hidden_at = None;
        let screen = self.screen_rect();

        // Double-buffered modes draw sprites without saving what is under
        // them: programs redraw everything each frame.
        let save = !self.mode.double_buffered;

        // This is done around every command that draws: with no sprites, it
        // must cost next to nothing.
        if self.active_count() > 0 || self.sprites.terminal_shown {
            self.sprites.images.start(self.palette.bitmap_pixels());
        }

        // The last sprite's bitmap: sprites often share one.
        let mut last: Option<(u16, Bitmap)> = None;

        for i in 0..self.active_count() {
            let s = &self.sprites.list[i];
            let Some(id) = s.frame().filter(|_| s.visible && !s.hardware) else {
                continue;
            };

            let (x, y, paint) = (i32::from(s.x), i32::from(s.y), s.paint);

            if last.as_ref().is_none_or(|(l, _)| *l != id) {
                last = self.bitmap(id).map(|b| (id, b.clone()));
            }
            let Some((_, bitmap)) = &last else {
                continue;
            };

            let area = Rect::new(
                x,
                y,
                x + i32::from(bitmap.width) - 1,
                y + i32::from(bitmap.height) - 1,
            );

            if area.intersect(&screen).is_none() {
                continue;
            }

            if save {
                self.sprites.list[i].saved = self.save(area);
            }

            let pen: Pen = self.pen(crate::video::Rgb222::BLACK, paint, screen);
            self.draw_sprite(bitmap, (x, y), area, pen);
        }

        if self.sprites.terminal_shown {
            self.show_terminal_sprites(save);
        }

        self.sprites.spare.clear();
        self.sprites.images.end();
    }

    /// Draw the terminal's visible sprites with a frame, as FabGL (in the
    /// normal plotting mode).
    fn show_terminal_sprites(&mut self, save: bool) {
        let screen = self.screen_rect();
        let pen: Pen = self.pen(crate::video::Rgb222::BLACK, 0, screen);

        for i in 0..self.sprites.terminal.len() {
            let s = &self.sprites.terminal[i];
            // FabGL does not check the frame: rusty-vdp draws nothing for
            // one out of range (PLATFORM-VDP-BUGS.md).
            let frame = usize::try_from(s.current_frame)
                .ok()
                .and_then(|f| s.frames.get(f));
            let Some(bitmap) = frame.filter(|_| s.visible).cloned() else {
                continue;
            };

            let (x, y) = (i32::from(s.x), i32::from(s.y));
            if save {
                let area = Rect::new(
                    x,
                    y,
                    x + i32::from(bitmap.width) - 1,
                    y + i32::from(bitmap.height) - 1,
                );
                self.sprites.terminal[i].saved = self.save(area);
            }

            let paint = BitmapPaint { pen, solid: false };
            self.draw_bitmap_data(&bitmap, x, y, paint);
        }
    }

    /// `SPRITECOUNT`: `n` new terminal sprites, shown in place of these
    /// (none until they have frames).
    pub(crate) fn terminal_sprite_count(&mut self, n: i32) {
        self.hide_sprites();
        self.sprites.terminal = vec![TermSprite::default(); n.max(0) as usize];
        self.sprites.terminal_shown = true;

        self.sync_hw_sprites();
    }

    /// The terminal's sprite `index`, if it has one (FabGL checks only
    /// that it is below the count).
    pub(crate) fn terminal_sprite(&mut self, index: i32) -> Option<&mut TermSprite> {
        self.sprites.terminal.get_mut(usize::try_from(index).ok()?)
    }

    /// The terminal has ended: these are shown again.
    pub(crate) fn terminal_sprites_end(&mut self) {
        self.hide_sprites();
        self.sprites.terminal.clear();
        self.sprites.terminal_shown = false;

        self.sync_hw_sprites();
    }

    /// Draw the sprites again if they were taken off the screen at least a
    /// frame ago (at once if there were none on it then).
    #[inline]
    pub(crate) fn show_sprites_after_frame(&mut self) {
        let s = &self.sprites;
        // A frame's duration takes a while to work out, and this is done
        // after every command.
        if s.hidden
            && s.hidden_at
                .is_none_or(|t| t.elapsed() >= self.frame_duration())
        {
            self.show_sprites();
        }
    }

    /// Give back the memory kept to show the sprites again, before a mode
    /// change, which may need it.
    pub(crate) fn free_spare_sprite_memory(&mut self) {
        self.sprites.spare = Vec::new();
        self.sprites.images = Images::default();
        self.plotted = Images::default();
    }

    /// Command 15, and others that redraw them at once.
    pub(crate) fn refresh_sprites(&mut self) {
        if self.sprites.active > 0 {
            self.hide_sprites();
            self.show_sprites();
        }
    }

    /// Command 7: put sprites 0 to `n - 1` on the screen (agon-vdp's
    /// `activateSprites`); 0 takes them all off. Nothing happens if `n`
    /// sprites are active already.
    pub(crate) fn activate_sprites(&mut self, n: u8) {
        if self.sprites.active == n {
            return;
        }

        self.hide_sprites();
        // agon-vdp gives these to the display controller again.
        self.sprites.terminal_shown = false;
        self.sprites.active = n;
        self.show_sprites();

        self.sync_hw_sprites();
    }

    /// Command 17, and part of 16: hide, clear and deactivate all sprites,
    /// and select sprite 0 (agon-vdp's `resetSprites`).
    pub(crate) fn reset_sprites(&mut self) {
        if self.sprites.active > 0 {
            for s in &mut self.sprites.list {
                s.visible = false;
            }
            self.refresh_sprites();
        }

        let hardware = self.is_vdp_variable_set(TESTFLAG_HW_SPRITES)
            && self.is_vdp_variable_set(VDPVAR_AUTO_HW_SPRITES);

        for s in &mut self.sprites.list {
            s.hardware = hardware;
            s.clear_frames();
        }

        self.sprites.fresh_visible = false;
        self.sprites.fresh_hardware = hardware;
        self.activate_sprites(0);

        self.sprites.current = 0;
    }

    /// Bitmap `id` has gone: the sprites that used it lose their frames
    /// (agon-vdp's `clearBitmap`).
    pub(crate) fn bitmap_removed(&mut self, id: u16) {
        if let Some(users) = self.sprites.users.remove(&id) {
            for u in users {
                if let Some(s) = self.sprites.list.get_mut(usize::from(u)) {
                    s.clear_frames();
                }
            }
        }
    }

    /// All bitmaps have gone (agon-vdp's `resetBitmaps`): forget who used
    /// them, without touching the sprites.
    pub(crate) fn bitmaps_reset(&mut self) {
        self.sprites.users.clear();
    }

    /// Whether a sprite can show bitmap `id`: it exists and is not native.
    /// A mono bitmap makes the current sprite software.
    fn frame_bitmap(&mut self, id: u16) -> bool {
        match self.bitmap(id).map(|b| b.format) {
            None => {
                graphics_log!(self, "addSpriteFrame: bitmap {id} not found\n\r");
                false
            }
            Some(Format::Native) => {
                graphics_log!(self, "addSpriteFrame: bitmap {id} is in native format\n\r");
                false
            }
            Some(Format::Mask(_)) => {
                self.sprite_mut().hardware = false;
                true
            }
            Some(_) => true,
        }
    }

    /// Commands 6 and `&26`: add bitmap `id` as a frame of the current
    /// sprite.
    pub(crate) fn add_sprite_frame(&mut self, id: u16) {
        if !self.frame_bitmap(id) {
            return;
        }

        let current = self.sprites.current;
        self.sprites.users.entry(id).or_default().push(current);
        self.sprite_mut().frames.push(id);
    }

    /// Commands 21 and `&35`: show bitmap `id` as the current frame
    /// instead. agon-vdp crashes if the sprite has no frames; here nothing
    /// happens.
    pub(crate) fn replace_sprite_frame(&mut self, id: u16) {
        if !self.frame_bitmap(id) {
            return;
        }

        let current = self.sprites.current;
        let s = self.sprite_mut();
        let Some(slot) = usize::try_from(s.current_frame)
            .ok()
            .and_then(|i| s.frames.get_mut(i))
        else {
            return;
        };

        *slot = id;
        self.sprites.users.entry(id).or_default().push(current);
    }

    /// Send the hardware sprites to the HAL, if they have changed: the
    /// active ones that are visible and have an RGBA8888 or RGBA2222 frame
    /// (vdp-gl's `drawSpriteScanLine`).
    pub(crate) fn sync_hw_sprites(&mut self) {
        let mut list = Vec::new();

        for s in &self.sprites.list[..self.active_count()] {
            if !(s.hardware && s.visible) {
                continue;
            }

            let Some(b) = s.frame().and_then(|id| self.bitmap(id)) else {
                continue;
            };

            let rgba8888 = match b.format {
                Format::Rgba8888 => true,
                Format::Rgba2222 => false,
                _ => continue,
            };

            list.push(HwSprite {
                x: s.x,
                y: s.y,
                width: b.width,
                height: b.height,
                rgba8888,
                xor: !rgba8888 && s.paint == PAINT_XOR,
                data: b.data.clone(),
            });
        }

        // The mouse cursor, over everything.
        list.extend(self.mouse_cursor_sprite());

        if list != self.sprites.hw_sent {
            self.hal.video_set_hw_sprites(&list);
            self.sprites.hw_sent = list;
        }
    }

    /// The HAL has forgotten the hardware sprites (a mode change): send
    /// them again.
    pub(crate) fn resend_hw_sprites(&mut self) {
        self.sprites.hw_sent.clear();
        self.hal.video_set_hw_sprites(&[]);
        self.sync_hw_sprites();
    }

    /// `VDU 23, 27, 4-21` acting on sprites: `cmd` and its arguments.
    pub(crate) fn sprite_command(&mut self, cmd: u8) {
        match cmd {
            4 => {
                if let Some(n) = self.read_byte_t() {
                    self.sprites.current = n;
                }
            }
            5 => self.sprite_mut().clear_frames(),
            6 => {
                if let Some(n) = self.read_byte_t() {
                    self.add_sprite_frame(crate::bitmaps::BITMAP_BASE_ID + u16::from(n));
                }
            }
            7 => {
                if let Some(n) = self.read_byte_t() {
                    self.activate_sprites(n);
                }
            }
            8 => {
                let s = self.sprite_mut();
                let last = s.frames.len() as i16 - 1;
                s.current_frame = if s.current_frame < last {
                    s.current_frame + 1
                } else {
                    0
                };
            }
            9 => {
                let s = self.sprite_mut();
                s.current_frame = if s.current_frame != 0 {
                    s.current_frame - 1
                } else {
                    s.frames.len() as i16 - 1
                };
            }
            10 => {
                if let Some(n) = self.read_byte_t() {
                    let s = self.sprite_mut();
                    if usize::from(n) < s.frames.len() {
                        s.current_frame = i16::from(n);
                    }
                }
            }
            11 => self.sprite_mut().visible = true,
            12 => self.sprite_mut().visible = false,
            13 | 14 => {
                let (Some(x), Some(y)) = (self.read_word_t(), self.read_word_t()) else {
                    return;
                };

                let (x, y) = (x as i16, y as i16);
                let s = self.sprite_mut();
                if cmd == 13 {
                    (s.x, s.y) = (x, y);
                } else {
                    (s.x, s.y) = (s.x.wrapping_add(x), s.y.wrapping_add(y));
                }
            }
            15 => self.refresh_sprites(),
            17 => self.reset_sprites(),
            18 => {
                if let Some(mode) = self.read_byte_t()
                    && mode <= 7
                {
                    let s = self.sprite_mut();
                    s.paint = mode;
                    if mode > 0 {
                        s.hardware = false;
                    }
                }
            }
            19 => {
                if self.is_vdp_variable_set(TESTFLAG_HW_SPRITES) {
                    self.sprite_mut().hardware = true;
                }
            }
            20 => self.sprite_mut().hardware = false,
            21 => {
                if let Some(n) = self.read_byte_t() {
                    self.replace_sprite_frame(crate::bitmaps::BITMAP_BASE_ID + u16::from(n));
                }
            }
            0x26 | 0x35 => {
                if let Some(id) = self.read_word_t() {
                    if cmd == 0x26 {
                        self.add_sprite_frame(id);
                    } else {
                        self.replace_sprite_frame(id);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        let mut s = Sprite::default();

        assert!(s.visible);
        assert_eq!(s.frame(), None);

        s.frames = vec![5, 6];
        s.current_frame = 1;
        assert_eq!(s.frame(), Some(6));

        s.current_frame = -1;
        assert_eq!(s.frame(), None);

        s.clear_frames();
        assert!(!s.visible && s.frames.is_empty() && s.current_frame == 0);
    }
}
