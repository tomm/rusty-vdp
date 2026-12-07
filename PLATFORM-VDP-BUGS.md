# Platform VDP bugs

Where agon-vdp (2.16) behaves differently from its documentation. rusty-vdp
does what agon-vdp does, except where agon-vdp crashes or corrupts memory.

## Buffered commands (`VDU 23, 0, &A0`)

- **Conditions read from a buffer** (conditional call/jump, 6 and 8 to
  `&0C`): agon-vdp reads the buffer bytes into an `int32` that starts as
  -1, so a single byte `b` compares as `b - 256`. Only 255 reads as "no
  value" (as for a missing buffer). For example, a countdown loop that
  jumps back while a byte is non-zero runs one more time, until the byte
  wraps to 255. Reproduced; checked in the emulator.
- **Matrix inverse** (`&21` operation 1, and 3D/4x4 matrices in general):
  esp-dsp's `Mat::cofactor` packs the minor into rows the width of the
  original matrix less one. Only at the top level of `Mat::det` is that the
  minor's width, so the determinant of a 4x4 (or larger) matrix is wrong,
  and often 0, which makes the inverse all zeros. Reproduced; checked in
  the emulator for 3D (4x4) matrices.
- **`MatrixSize::sizeBytes`** is a `u8`, so a 16x16 matrix's size
  overflows. rusty-vdp uses the right size.
- **Zero lengths and divisors** (for example splitting into blocks of 0
  bytes) can crash agon-vdp. rusty-vdp skips the command.
- **Expand bitmap** (`&48`) can read and write past the end of its buffers
  with some widths and bit sizes. rusty-vdp stops at the end of the data.
- **Empty results**: copy, consolidate, copy-and-consolidate, transform
  data, decompress and expand fail to allocate a 0-byte buffer, so they
  leave the target buffer empty, not missing. Reproduced.
- **Nested calls**: each buffer call recurses on agon-vdp's stack, which
  overflows at about 14 nested calls and reboots the VDP. rusty-vdp runs
  calls without recursion, up to 256 deep, and logs and skips deeper calls.

## Graphics

- **Ellipses** (PLOT `&C0`, `&C8`): the third point is documented as
  "either the highest or lowest point of the ellipse", but agon-vdp always
  puts the top of the ellipse `shear` pixels right of the centre (where
  `shear` is how far the point is right of the centre). Given the lowest
  point, or the highest in screen pixel coordinates (`VDU 23, 0, &C0, 0`,
  y down), the ellipse is mirrored and does not pass through it.
  Checked in the emulator.
- **Line thickness** (`VDU 23, 23, n`): documented as `n` pixels, but an
  odd thickness draws one pixel thicker (3 as 4, 5 as 6), as the line's
  sides are each `n / 2` pixels out, rounded up. Thick dot-dash lines are
  drawn solid. Checked in the emulator.
- **Arcs, segments and sectors** (PLOT `&A0`, `&A8`, `&B0`): documented as
  drawn anticlockwise from the start point to the direction of the end
  point. vdp-gl decides by quadrant, taking each point's quadrant from the
  midpoint of the line to it, halved in whole pixels. So an end point just
  clockwise of the start (for example 1 pixel below the horizontal, 50
  pixels out) can count as being in the start's quadrant on the wrong side,
  and nothing is drawn rather than nearly a whole circle. An end in the
  same direction as the start draws a whole circle for some directions
  (0, 45, 90 and 225 degrees) and nothing or a single pixel for others. A
  start on the right (0 degrees) or bottom (270) axis leaves its own pixel
  out. Checked in the emulator.
- **Line and flood fills** (PLOT `&48`-`&8F`) put the graphics cursor at
  the end of the fill (or leave it), but agon-vdp converts that point back
  to the user's coordinates without taking the graphics origin off, so with
  an origin set the next relative plot starts from the wrong place (off by
  the origin). Checked in the emulator.
- **Copy and move** (PLOT `&B8`): a source rectangle partly off screen is
  cut to the screen without moving the destination, so the copy shifts.
  A move clears the source to the background colour outside the graphics
  viewport too. Checked in the emulator.
- **VDU 26 with the graphics cursor** (`VDU 5`): VDU 26 makes the text
  viewport the active one again but leaves text going to the graphics
  cursor. Until the next VDU 5, graphics-cursor text wraps and homes within
  the text viewport (the whole screen) while being clipped to the graphics
  viewport, and the mode packet gives the text viewport's size. Checked in
  the emulator.
- **Graphics-cursor text and relative PLOTs**: printing with `VDU 5`
  moves the graphics cursor, but the point that relative PLOTs start from
  stays where the last PLOT or MOVE put it (on the BBC Micro they follow
  the text). Checked in the emulator.
- **Native bitmaps** (`VDU 23, 27, &21` format 3): pixel values are not
  masked to the mode. In 16 colours a pixel at an odd x also ORs the
  value's top four bits into the pixel on its left (even outside the
  bitmap or the clip); in 2 colours the pixel is bit `7 - x mod 8` of the
  value negated, so only 0 and 1 draw as expected. Checked in the emulator.
- **`VDU 23, 27, 3`** (draw bitmap) is clipped to whichever rectangle was
  used last: the text viewport after text or CLS, the graphics viewport
  after a PLOT or CLG, or part of the source after a PLOT `&B8` move.
  Checked in the emulator.
- **Screen captures** (`VDU 23, 27, 1, n, 0; 0;` and `&21, id; 0;`) are cut
  at the right and bottom of that same rectangle; the rest of the bitmap
  is left transparent. Checked in the emulator.
- **Sprites and CLS**: CLS (and so MODE) deactivates all sprites, as
  `VDU 23, 27, 7, 0` would; they stay defined but must be activated again.
- **Sprites are visible from the start**: a sprite never cleared (by
  command 5, 16 or 17) is visible without command 11, as vdp-gl's `Sprite`
  starts visible.
- **Sprites keep losing frames**: agon-vdp's list of the sprites using a
  bitmap is only ever added to (its removals work on copies), so when a
  bitmap is remade or its buffer cleared, every sprite that ever used it
  loses all its frames, even if it has since been given others.
- **Replacing a frame of a sprite with none** (`VDU 23, 27, 21` or `&35`)
  reads through a null pointer in agon-vdp; rusty-vdp ignores it.
- **Clearing all buffers** (`VDU 23, 0, &A0, -1; 2`) removes all bitmaps but
  leaves sprites pointing at them (freed memory in agon-vdp); in rusty-vdp
  such frames draw nothing.
- **Bitmaps replaced while being drawn**: agon-vdp queues drawing with a
  pointer to the bitmap and draws it later, so remaking a bitmap straight
  after drawing it (for example as a mapped character, `VDU 23, 0, &92`)
  can draw parts of the new bitmap's data. A race, not copied: rusty-vdp
  draws at once. Seen in the emulator.
- **Transformed bitmaps lose a column and a row** (`VDU 23, 0, &96`): vdp-gl
  draws over the transformed bounds without their last column and row. The
  bounds already reach one past the bitmap, so unclipped this loses
  nothing, but where the clipping rectangle cuts them its last column or
  row is not drawn.
- **Transformed native bitmaps** draw nothing (vdp-gl has that case
  commented out).
- **Transform buffers keep their inverse**: the first time a buffer of one
  block is used as a transform (`&96` drawing, `&28`) its inverse is added
  to it as a second block, which buffer commands then see. A buffer that
  already had two or more blocks has its second block used as the inverse,
  whatever it holds.
- **Resized transformed bitmaps are a pixel too big** (`&28` with option 1):
  the size is the transformed bounds' far edge plus one, and the far edge is
  already one past the last pixel.
- **An invalid bitmap transform is dropped**: drawing with `VDU 23, 0, &96`
  naming a buffer that is not a transform draws untransformed and sets the
  transform back to none; a buffer that does not exist is kept.

## Echo mode (VDP variable `&0110`)

agon-docs list `&0110` as reserved for future use; agon-vdp implements it.

- **Timed-out arguments**: an argument byte that does not arrive in time
  is echoed as `&FF` (the -1 of the read, as a byte). rusty-vdp does the
  same.
- **Packet size** (VDP variable `&0102`): agon-vdp sends packets of up to
  that many bytes, but only the length's low byte, so above 255 the
  packets are corrupt. rusty-vdp sends at most 255 bytes a packet.
- **Echo callbacks**: a buffer called before each echo packet is sent
  (`VDU 23, 0, &A0, id; &50, &10A;`) runs while agon-vdp still holds the
  bytes being sent, and its first command sends them again, calling it
  again, until the stack overflows. rusty-vdp sends the bytes once; the
  callback's commands are echoed in later packets.
- **Text grouping**: printable characters that have already arrived are
  taken with the first as one command, and echoed together, so where the
  packets split text depends on VDPSerial's timing. rusty-vdp gathers text
  the same way.

## Hexload (`VDU 23, 28`)

- **Other record types** (not 0, 1, 2, 4 or `&FF`) are skipped, but in the
  extended format they leave the checksum of the (unsent) package to MOS
  set, so the VDP always asks for the line again, and the transfer never
  ends. rusty-vdp does the same.
- **Unchecked checksums**: those of the end-of-file and extended-mode
  records are read but not checked. rusty-vdp does the same.

## Keyboard

- **Virtual keys past 255**: FabGL numbers its virtual keys up to 259, and
  keycode packets carry the low byte. So the Japanese keys katakana,
  hankaku and Shift-0 reach MOS as virtual keys 0, 1 and 2, and a
  character typed with Alt and the keypad (`VK_ASCII`) as 3 (`VK_1`'s
  number is 3; `VK_NONE`'s, 0). rusty-vdp does the same.
- **The US layout's full tables**: FabGL's US layout fills its whole table
  of scan codes, which has no end marker, so a scan code it lacks is looked
  for in the extended table that follows: the unprefixed codes `1F`, `27`
  and `2F` act as the Windows and menu keys, in every layout built on US.
  rusty-vdp does the same.
- **Belgian dead keys**: the Belgian layout fills its whole table of dead
  key combinations, so with a dead key pending, a key not in it makes
  FabGL read on past the layout, into whatever memory follows. rusty-vdp
  stops at the table's end.

## Mouse (`VDU 23, 0, &89`)

- **Scaling** (`VDU 23, 0, &89, 8`, and VDP variable `&024A`): FabGL sends
  PS/2's "set scaling 1:1" (`E6`), then the scaling (1 or 2) as a second
  command, which a mouse refuses. So the command always fails: the mouse is
  left at 1:1, no mouse packet is sent and the scaling stays 1. rusty-vdp
  does the same (with `MouseCommand::Scaling(1)`); a HAL could do 2:1
  (`E7`) if agon-vdp is fixed.
- **Acceleration** (`VDU 23, 0, &89, 9` and `10`): the new acceleration is
  used, but the functions report failure, so no mouse packet is sent; and
  VDP variable `&0249` keeps reading the old movement acceleration
  (`&024B`, the wheel's, does follow). rusty-vdp does the same.
- **Reset** (`VDU 23, 0, &89, 2`): documented as enabling the mouse; it
  shows the cursor but leaves the mouse disabled, so it reports nothing
  until enabled. rusty-vdp does the same.
- **System cursors 19-255** (`VDU 23, 0, &89, 3`): agon-vdp counts every ID
  below 256 as a system cursor, but has only 19, and reads past the end of
  its table for the rest. rusty-vdp treats them as shown but draws nothing.
- **Coordinates**: the position from MOS (`VDU 23, 0, &89, 4` and the OS
  coordinate variables) is converted ignoring the graphics origin, the
  position sent to MOS taking it into account. In logical coordinates, the
  movement sent to MOS is converted as if it were a position: its Y is
  flipped, so a mouse not moving reports (in a 240-line mode) a Y movement
  of 1019. rusty-vdp does the same.
- **No mouse connected**: each command to the mouse waits for it in vain
  (half a second or more each; three resets at startup make the VDP 2.5s
  slower to start). rusty-vdp gives up as soon as nothing clocks a byte in,
  and sets the mouse up in the background.
- **Lost bytes**: vdp-gl takes a mouse packet's bytes three (or four) at a
  time and only then checks the first has bit 3 set, dropping the packet if
  not. Once a byte is lost it stays out of step, dropping or misreading
  packets, until the mouse pauses for half a second. rusty-vdp drops just a
  first byte without bit 3, so it gets back in step at once.

## Real-time clock (`VDU 23, 0, &87`, VDP variables `&0200`-`&0208`)

agon-vdp keeps the time with the ESP32Time library (2.0.4), whose
workaround for times after 2035 misbehaves. rusty-vdp does the same. All
of this is checked in the emulator (`make emu-rtc`).

- **The clock starts in 2036, not 1970.** ESP32Time stores times after
  2035-12-31 23:59:59 less 2082758399 seconds, and keeps an `overflow` flag
  in RTC slow memory (`RTC_DATA_ATTR`, at `0x50000200`) to say it did so.
  vdp-gl's PS/2 driver loads its ULP program over that memory at startup,
  and the flag's byte is part of instruction 128, so the flag starts set.
  Until MOS sets the time, the system time (0 at power-on) is read as
  2035-12-31 23:59:59, so the clock reads 2036-01-01 a second after
  power-on. Setting the time writes the flag, so it also writes over a byte
  of the running ULP program.
- **Days of the week after 2035 are 3 days out**: a time after 2035 is read
  64 years earlier, then has 64 added to its year, and 64 years is not
  whole weeks. The day of the year is also a day out from March 2100
  (the date read 64 years earlier, 2036, is a leap year).
- **Times past 2106 wrap**: the seconds since 1970 pass through a 32-bit
  `unsigned long` (`VDU 23, 0, &87, 1` allows years up to 2107).
- **Setting a part of the time through a VDP variable moves the month
  back.** The other parts are passed back with the month as read (0-11)
  where ESP32Time wants 1-12. Setting the month (`&0201`) itself takes
  1-12, but reads back as 0-11. Setting the year (`&0200`) has no lower
  limit, unlike `VDU 23, 0, &87, 1`, which ignores years before 1970.
- **Out-of-range values are not rejected**: they carry over as C's `mktime`
  does (31 February is 3 March, hour 24 is midnight the next day).

## Terminal mode (`VDU 23, 0, &FF`)

agon-vdp's terminal is FabGL's. Found by comparing in the emulator
(`make emu-terminal`), and matched there; not yet checked on a real Agon.

- **Redrawing from the terminal's map draws nothing**: FabGL keeps a map of
  the characters on screen, and redraws parts of the screen from it
  (`Terminal::refresh`). In agon-vdp those redraws never reach the screen,
  in any mode. So `ESC # 8` (fill with E), switching to and from the
  alternate screen (`ESC [ ? 47 h`, `1047`, `1049`), changing a line to or
  from double width or height (`ESC # 3` to `6`), blinking text (`ESC [ 5
  m`), selective erases (`ESC [ ? J`, `ESC [ ? K`) and the cells FabGL's
  multi-line insert and delete (`ESC _ e`, `ESC _ f`) move change the map
  but not the screen. Text written afterwards is drawn normally. rusty-vdp
  does the same.
- **The terminal and the VDU processor share FabGL's drawing state**
  (colours, character style, reverse video), and each sets only what it
  changes:
  - After a suspend (`ESC _ # S ! $`), VDU text is drawn with the
    terminal's character style (bold, faint, italic, underline, inverse,
    hidden, double width) until `VDU 4`, `VDU 5` or a mode change.
  - After a resume (`VDU 23, 0, &FF`), terminal text is drawn in the
    colours the VDU processor last drew text in, until the terminal's own
    colours are set again (`ESC [ … m`, `ESC _ l`, `ESC _ m`). Erases,
    scrolling and the cursor use them too.
  - FabGL's `ESC _ G PEN` and `ESC _ G BRUSH` set those colours too.

  rusty-vdp does the same for text. It does not follow what the VDU
  processor's graphics commands do to the colours.
- **`ESC c` (reset) after reverse video** (`ESC [ ? 5 h`): FabGL resets its
  record of reverse video before turning it off, so it is not turned off:
  the screen is cleared in the foreground colour and text is drawn
  swapped, until `ESC [ ? 5 h` then `ESC [ ? 5 l`. rusty-vdp does the same.
- **The keyboard's code page stays 437**: FabGL sets the keyboard's code
  page to the terminal font's (437 for its own fonts), and agon-vdp never
  sets it back. So after terminal mode, £ and ¬ reach MOS as 0x9C and 0xAA,
  not 0xA3 and 0xAC, until the VDP restarts. rusty-vdp does the same.
- **Keys while suspended**: the terminal's keyboard task and the VDU
  processor both read the keyboard, so each key goes to one or the other:
  as terminal bytes or as a keycode packet. rusty-vdp sends them all as
  terminal bytes (the terminal is still running).
- **`ESC _ # F n $`** (load font buffer `n`): the number is cut to 16 bits
  (`F65537` loads font 1), and one with no digits loads font 65535.
  rusty-vdp does the same.
- **BEL**: FabGL plays its own 800Hz beep, with its own sound generator,
  alongside agon-vdp's audio system. rusty-vdp plays the VDU bell (`VDU 7`)
  instead.
- **DEC special graphics** (`ESC ( 0`): characters 127 and above are looked
  up past the end of FabGL's table. rusty-vdp shows nothing for them.
- **Emulated Osborne and Kaypro** (`ESC _ k 4 $`, `ESC _ k 5 $`): FabGL's
  table counts one more byte than some sequences have (Osborne's `ESC l`
  and `ESC m`, underline on and off; Kaypro's `ESC B 4`, `ESC C 4`,
  `ESC B 6` and `ESC C 6`, cursor on and off, save and restore), so they
  only work followed by a 0 byte, and otherwise pass through as they are.
  rusty-vdp does the same.
- **FabGL's sprites** (`ESC _ G SPRITECOUNT`, `SPRITEDEF`, `SPRITESET`):
  - `SPRITEDEF` with fewer hex digits than the frame needs leaves the rest
    of the frame as whatever was in memory. rusty-vdp makes it 0
    (transparent, or black).
  - `SPRITESET` does not check the frame number: one past the frames
    defined draws from past the end of the list. rusty-vdp draws nothing.
  - A negative sprite number passes FabGL's check (it only checks against
    the count) and writes before the start of the sprite list. rusty-vdp
    ignores it.
  - Quitting the terminal frees its sprites but leaves them with the
    display controller, which goes on drawing freed memory until the next
    `VDU 23, 27, 7` (activate sprites). rusty-vdp drops them.
- **`ESC _ G PENWIDTH`** sets the line thickness the VDU processor's lines
  use too (they share FabGL's canvas). rusty-vdp does the same, but keeps
  it to 1-255.
- **`ESC _ S` (sound)**: FabGL plays it on a sound generator of its own,
  alongside agon-vdp's. In the emulator stock agon-vdp's makes no sound at
  all (FabGL's generator does not get the DAC). rusty-vdp plays it, on a
  voice of the sound system's own beside its channels. Not yet heard on a
  real Agon.
- **`ESC _ H` (mouse pointer)**: FabGL uses the mouse directly, whether or
  not MOS has turned it on (`VDU 23, 0, &89, 0`). rusty-vdp turns the
  mouse on for it if need be, and off again, with the pointer hidden, when
  the terminal quits.
- **`ESC _ D`, `W` (GPIOs)** take any pin they are given, the VDP's own
  too (VGA, PS/2, the UART to the eZ80, audio), which stop working. As
  FabGL, rusty-vdp only refuses pins the ESP32 does not have.

## Text

- **Fonts changed past their data** (`VDU 23, 0, &95, 2`): making a font
  taller or wider through its information does not check its buffer is
  big enough, so the glyphs of later characters are read from past the
  end of the buffer (whatever memory follows). rusty-vdp reads zeros there.
  Seen in the emulator.
- **Fonts 0 pixels wide or tall** (`VDU 23, 0, &95, 2`, width or height 0):
  agon-vdp divides by the font size when moving the cursor. rusty-vdp
  counts a 0 size as 1.
- **Font names** (`VDU 23, 0, &95, 3` and `&10`): documented as taking a
  zero-terminated name, but agon-vdp reads only the buffer ID (for 3) or
  nothing (for `&10`), so the name is then printed as text. rusty-vdp does
  the same.
- **Cursor position with columns of text** (`VDU 23, 16` with flip XY):
  the text position sent to MOS (`VDU 23, 0, &82`) divides the position
  along a column by the font width and across by the height, rather than
  the other way round. Only fonts that are not square are affected.
- **Context reset of graphics painting** (`VDU 23, 0, &C8, 2, 1`) sets the
  text foreground and background to logical colours 15 and 0, but leaves
  the colours they show.

## Tile engine (`VDU 23, 0, &C2`, VDP variable `&0300`)

- **Flipped in X, in the layer's top row**: a tile flipped in X only
  (attribute bits 0-1 = 1) in the first or last column of the layer's top
  row starts at its row `xOffset` rather than `yOffset`. With `xOffset`
  greater than `yOffset`, its rows from `yOffset` up to `xOffset` are left
  out (transparent). Reproduced; checked in the emulator. With `xOffset`
  less than `yOffset`, agon-vdp writes those rows before the start of the
  layer's buffer, corrupting the heap (in the emulator, tile map cells
  were overwritten, so those tiles were not drawn). rusty-vdp leaves the
  rows out.
- **Loading a tile into a bank that is not there** (`1`): agon-vdp returns
  without reading the 64 pixel bytes, which are then processed as VDU
  commands. Reproduced.
- **Drawing from bank 3** (`6`): agon-vdp checks that bank 2 exists, not
  bank 3, so a tile is drawn from bank 3 only if bank 2 is there too.
  Reproduced (with bank 3 missing as well, agon-vdp reads from a null
  pointer; rusty-vdp draws nothing).
- **Tiles from a bank that is not there**: a layer only checks that bank 0
  exists. A map tile from a bank that does not exist, or was freed, reads
  from a null or freed pointer. rusty-vdp draws nothing for it.
- **Freeing the layer** (`&1F`): agon-vdp frees its buffer but still counts
  it as made, so later updates and draws use the freed memory. rusty-vdp
  draws nothing until the layer is made again.
- **Scrolling past a smaller map**: the scroll position is checked against
  the map when it is set. If the map is then made again smaller, agon-vdp
  starts each row after the first at the old column, reading past the
  map's edge. rusty-vdp counts those tiles as empty.
- The commands draw with whatever plotting mode vdp-gl's canvas was last
  left with; rusty-vdp always draws them with plotting mode set, as
  `VDU 23, 27, 3`.

## Teletext (mode 7)

- **`#`, `_` and `` ` `` in graphics mode**: agon-vdp turns ASCII `#`,
  `_` and `` ` `` into the teletext character set's code points (`_`,
  `` ` `` and `#`) before picking block graphics, so after a graphics
  colour code `#` shows the hash glyph (as `_`, 0x5F, is not a graphics
  character), `_` the graphic for 0x60 and `` ` `` the graphic for 0x23,
  where a teletext decoder shows the graphics for 0x23, 0x5F (a
  blast-through character, `#`) and 0x60. rusty-vdp does the same.
- **Double height on the last row**: a double height code on row 24
  changes that row's double height status, so agon-vdp goes on to the
  "row below", reading past the end of its page and status arrays and
  drawing a row at y = 475 (cut off at the screen's bottom). rusty-vdp
  stops at row 24.
- **CLG** clears the teletext window, as CLS does, and in the graphics
  background colour. rusty-vdp does the same.

## VDP variables (`VDU 23, 0, &F8`)

- **Graphics window VDU variables** (`&1080`-`&1083`): agon-vdp passes the
  window's bottom and top (`&81`, `&83`) to `setGraphicsViewport` as its
  top and bottom corners, so setting any of the four is refused unless the
  new "bottom" is at or above the "top" on screen, and then the window's
  top and bottom rows are swapped over. In practice the window cannot be
  set this way. rusty-vdp does the same.
- **Text window size** (`&1100`, `&1101`): the width is the number of
  columns, the height one less than the number of rows. rusty-vdp does the
  same.
- **Font sizes** (`&10A2`-`&10AA`): the system font always reads as 8 by 8,
  even in mode 7, whose characters are 16 by 19 or 20 pixels. rusty-vdp
  does the same.
- **Scan code bytes** (`&026C`-`&026F`): vdp-gl fills only as many bytes of
  the key event's scan code as the key sent, then a 0, in an item reused
  from key to key, so after a short code the bytes past the 0 are those of
  an earlier longer one (and keys typed with Alt and the keypad, or
  injected by `VDU 23, 0, &98`, have a 0 first and whatever was there
  after). rusty-vdp keeps the earlier bytes the same way; an injected key
  reads as all zeros.

## Video

- **Copper on palette 0** (`VDU 23, 0, &C4, 2` with palette 0): changes the
  hardware palette but not the logical palette, and the nearest-colour
  lookup for drawing is not rebuilt until the next `VDU 19` or `VDU 20`.
  rusty-vdp does the same.
- **Deleting all copper palettes** (`VDU 23, 0, &C4, 1, &FFFF`): vdp-gl
  erases from its palette map while walking it, which is undefined
  behaviour in C++. rusty-vdp deletes them all.
- **Signal list from an empty buffer** (`VDU 23, 0, &C4, 3`): agon-vdp reads
  the first block of a buffer that has none. rusty-vdp ignores the command.
- **Showing a sprite that got its frame after activation** (Graphics,
  sprites): in the emulator, agon-vdp's video stops (no more frames, no more
  drawing) when, with sprites 0-5 active (`VDU 23, 27, 7, 6`), sprite 5 is
  given its first frame and shown, in the `sprites` scenario of
  `scripts/emu_graphics.py` (as `hw-sprites` was first written). A smaller
  case (two sprites) does not stop. The cause is not established; rusty-vdp
  draws the sprite.

## YMODEM (`VDU 23, 28, 1` and `2`)

- **Repeated blocks**: receiving, a block sent again because its ACK was
  lost (the previous block number) is answered with a NAK, not an ACK, so
  the sender repeats it until it gives up. rusty-vdp does the same.
- **No memory for a file** from MOS (sending): agon-vdp ignores the
  failure and reads the file's data into the previous file's buffer (or
  none), past its end. rusty-vdp reads and drops the data, and reports
  the CRC32 error agon-vdp would then give.
- **File names from MOS over 100 bytes** overrun agon-vdp's buffer.
  rusty-vdp takes the whole name (and sends the first 100 bytes of it, as
  agon-vdp does).
- **The final header block**: receiving, a header block with a name not
  starting with a NUL is a file, even if it is all padding (`&1A`), so
  only senders that end the batch with a zeroed block work. rusty-vdp does
  the same.

## Console mode (`VDU 23, 0, &FE`) and its ZDI debugger

- **A timeout turns console mode on**: agon-vdp reads `n` as an `int`
  that is -1 on a timeout, and any non-zero value turns it on. rusty-vdp
  does the same.
- **Escaped characters** (`VDU 27, c`): agon-vdp echoes `c` in console
  mode only when it is gathered with the printable characters before it
  (`vdu_print` peeking ahead), which depends on timing. rusty-vdp does not
  gather characters, so `c` is not echoed (as agon-vdp's `VDU 27` itself).
- **ZDI connection check**: `zdi_enter` tests `pid != 7 && rev != &AA`, so
  a device answering either one right is taken for an eZ80. rusty-vdp does
  the same.
- **Break status on entry**: `zdi_enter` reads the eZ80's status before it
  drives TCK, so on the first entry the read is not clocked (on a line
  pulled up it reads `&FF`, which sets the "break next" bit of its
  breakpoint flags, written out by the next breakpoint command). rusty-vdp
  does the same.
- **`i` (initialise the eZ80)**: `zdi_cpu_instruction_out` writes `out
  (n),a` to `ZDI_IS2` and `ZDI_IS1`, one register too high, so it never
  reaches `ZDI_IS0` and never runs: only each `ld a,n` does, and none of
  the I/O registers are set. rusty-vdp does the same.
- **Report status**: the `I` of `STAT=` shows the same bit (3) as `M`.
  rusty-vdp does the same.
- **Backspace on an empty line** takes the character count below 0 (to
  255): agon-vdp writes past the end of its line buffer, and nothing typed
  is kept until Return. rusty-vdp does the same, but writes nothing.
- **Extended address records** in memory dumps (`x`) print the checksum
  plus 1 as an `int`, so upper address `&FA` gives `100`, not `00`.
  rusty-vdp does the same.
- **Breakpoint numbers above 4** (`b address n`): agon-vdp writes the
  address to ZDI registers past the breakpoint registers, and shifts the
  enable bit out of its flags. rusty-vdp does the same, without the
  undefined shifts (no bit is set).
- **Long Intel HEX records** (`:` with a length past the line typed) read
  past agon-vdp's 80-byte line buffer. rusty-vdp reads zeros there.

## Firmware updater (`VDU 23, 0, &A1`)

- **Bandwidth of a quick update**: agon-vdp divides the size by the
  milliseconds taken, so an update done within a millisecond (an empty
  one) divides by 0 and crashes. rusty-vdp counts it as 1ms.
- **`esp_ota_write` failure message** ends `\n'r`, not `\n\r`. rusty-vdp
  prints the same.
- **Failed updates are left open**: agon-vdp never ends or aborts the
  OTA update, so after a failed transfer the next `esp_ota_begin` on the
  same partition may fail until the VDP restarts. rusty-vdp aborts the
  unfinished update first, and ends a finished one (checking the image)
  before setting it to boot.
