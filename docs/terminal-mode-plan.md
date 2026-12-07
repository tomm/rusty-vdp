# Plan: terminal mode (`VDU 23, 0, &FF`)

**Status: implemented** (all phases), in `rusty-vdp/src/terminal/` and
`rusty-vdp/src/vdu_terminal.rs`, and matched against agon-vdp in the
emulator (`make emu-terminal`). Where the result differs from this plan:

- The modules are `terminal/mod.rs` (state, parser, screen and drawing,
  as FabGL keeps them together), `keys.rs`, `colours.rs`, `terminfo.rs`
  (generated from FabGL's tables) and `fonts.rs`; `vdu_terminal.rs` has
  the VDP's side: the state machine and input routing.
- The parser keeps the bytes of the sequence being read, and parses it
  again from its start as each byte comes, so it follows FabGL's
  blocking code line by line.
- agon-vdp turned out to send XON when the terminal starts, and to stop
  keys after an XOFF from the eZ80 (FabGL's software flow control), which
  rusty-vdp does too; and to share FabGL's drawing state between the
  terminal and VDU text, with visible effects (PLATFORM-VDP-BUGS.md).
- FabGL's left-out sequences have their parameters read exactly as FabGL
  reads them, rather than read to their end code.
- The terminal has its own blink timer (500ms), not the VDU cursor's.

Terminal mode makes the VDP a plain serial terminal for CP/M and similar
software. In it, bytes from the eZ80 are drawn as an ANSI/VT terminal, and
keys go back as plain characters and escape sequences instead of keycode
packets. agon-vdp hands all of this to FabGL's `fabgl::Terminal`
(vdp-gl `src/terminal.cpp`, about 5,700 lines), so FabGL's terminal is the
reference, much as vdp-gl's canvas is for graphics.

## How agon-vdp does it (to match)

From `video.ino` (`startTerminal`, `stopTerminal`, `suspendTerminal`,
`processTerminal`) and `vdu_sys.h`:

- **States**: Disabled, Enabling, Enabled, Suspending, Suspended,
  Resuming, Disabling. `processLoop` calls `processTerminal()` before each
  `processNext()`, and skips `processNext()` while the terminal is on.
- **`VDU 23, 0, &FF`**: starts the terminal, or resumes a suspended one.
  On start, a new `Terminal` is begun on the current video mode, connected
  to VDPSerial, with the cursor on.
- **Enabled**: one byte at a time from VDPSerial goes to `Terminal::write`.
  It is one byte at a time so that nothing after a "suspend" is lost. No
  VDU processing happens and no packets are sent: no keycode, mouse or
  vsync packets.
- **User sequences**, `ESC _ # … $`:
  - `Q!` quits;
  - `S!` suspends;
  - `F<n>` loads font buffer `n`, if it is a font made from a buffer.
- **Ctrl+Alt+F12**: an emergency exit.
- **Quit**: the terminal is deactivated, then `vdu_mode(videoMode)` sets the
  mode it was started in again. That clears the screen and sends the mode
  packet.
- **Suspend**: bytes go to the VDU processor again. The FabGL terminal
  stays active, so its keyboard task still turns keys into terminal
  sequences. The docs say "keyboard handling is unchanged". In fact
  `processNext`'s own keyboard handling competes with the terminal's task
  for the same key queue, which is a race (a platform bug; see below).
- **Terminal set-up** (`Terminal::begin`, `reset`, `loadFont`):
  - Font: the first fixed-width FabGL font from 8x19, 8x16, 8x14, 8x8, 8x9,
    6x8, 5x7, 4x6 that gives at least 80x25. The terminal then fills the
    screen: columns = width / font width, rows = height / font height.
    - 640x480: 8x19, 80x25 (5 lines spare at the bottom).
    - 800x600: 100x31.
    - 320x240: 4x6, 80x40.
    - 512x384: 6x8, 85x48.
    - 640x240: 8x8, 80x30.
  - Colours: white on black.
  - Starting state: VT400 conformance level, wraparound on, ANSI mode, FabGL
    sequences allowed, cursor blinking every 500ms.
- **Colours**: FabGL's 16 `Color`s: SGR 30-37, 40-47, 90-97 and 100-107, and
  39/49 for the defaults. The video controller turns them into the mode's
  colours. There is no 38/48: `ESC[38;5;Nm` is read as "38" (ignored),
  then "5" (blink on), then N as a code of its own.
- **BEL**: FabGL plays an 800Hz square wave for 250ms through its own
  `SoundGenerator`.
- **Threads**: FabGL runs two tasks, a chars consumer and a keyboard reader
  (unpinned, priority 5), plus a blink timer.

## The deviations: 256 colours and true colour (specification.md)

`ESC[38;5;Nm` sets the foreground and `ESC[48;5;Nm` the background, for N
from 0 to 255; `ESC[38;2;r;g;bm` and `ESC[48;2;r;g;bm` set them from 8-bit
RGB. Each colour is mapped to the closest Agon colour in the current mode.
The spec writes the 256-colour background as `\e48;5;Nm`, missing the `[`;
it is read as `ESC[48;5;Nm`.

- **N = 0-15**: the 16 ANSI colours, the same as SGR 30-37 and 90-97, so
  they look exactly like the classic codes.
- **N = 16-231**: the xterm 6x6x6 colour cube, with levels 0, 95, 135, 175,
  215 and 255.
- **N = 232-255**: greys, 8 + 10·i.
- **Closest colour**: in the 64-colour modes, the nearest RGB222 colour. In
  paletted modes, the nearest of the current palette's entries. Use
  `Palette::pixel`, which drawing already uses for colours.
- **True colour**: r, g and b straight to the nearest colour, as above.
- **Malformed sequences**: each is taken whole. A `38;5` or `38;2` missing
  its values ends the SGR, and no parameters after it are read as codes of
  their own.
- Record it in PLATFORM-VDP-BUGS.md's sense of "where we differ on purpose".
  The spec already lists it under deviations, so the remaining step is to
  document the exact colour cube used.

## Design in rusty-vdp

### Where it runs

The spec lets terminal mode be a thread on core 0. I recommend running it
in the VDU loop instead: `process_next` dispatches on the terminal state.

- It keeps the core single-threaded and HAL-generic, with no shared state
  between threads.
- It is still on core 0, as the spec requires.
- Suspend takes effect at exactly the right byte, which is why agon-vdp
  feeds the terminal one byte at a time.
- The terminal needs nothing a thread would give it: every input
  (VDPSerial, keys, the blink timer) already reaches `process_next`.

### Modules

All in `rusty-vdp`, with no unsafe code:

| Module | Contents |
|---|---|
| `terminal/mod.rs` | State machine, `VDU 23,0,&FF`, routing input in `process_next`, quit and suspend |
| `terminal/parser.rs` | Byte-level parser: C0 controls, ESC, CSI with parameters, DCS, OSC, VT52, FabGL `ESC _` sequences. A state machine fed one byte at a time; FabGL instead blocks its task on the next byte, so this is a rewrite of its logic, not a translation. |
| `terminal/screen.rs` | Glyph map (character + attributes per cell), cursor, scrolling region, tab stops, saved cursor stack, alternate screen, line attributes (double width and height) |
| `terminal/render.rs` | Drawing cells through the HAL (`video_write_span`, `video_fill_rect`), scrolling with `video_copy_rect`, the cursor, blinking text |
| `terminal/keys.rs` | Keys to bytes: ANSI (cursor and keypad modes), VT52, and the emulated terminals' key tables |
| `terminal/colours.rs` | 16 FabGL colours and the 256-colour table, mapped to the mode |
| `terminal/terminfo.rs` | The emulated terminal types (ADM-3A, ADM-31, Hazeltine 1500, Osborne, Kaypro, VT52, ANSI legacy, ADDS25): FabGL's `terminfo.cpp` tables, which translate their sequences to ANSI |
| `terminal_fonts.rs` | The 8 preset fixed-width fonts, generated from vdp-gl `fonts/*.h`, as `mouse_cursors.rs` was from `cursors.h`. FabGL licence, as the rest. |

### Input routing (in `process_next`)

- **Enabled**:
  - A VDPSerial byte goes to the terminal parser.
  - A key event is decoded with the current layout. `handle_key` keeps its
    modifiers and LED logic, but sends nothing to MOS; the key is encoded by
    `keys.rs` and written raw with `vdp_serial_write`, not as a packet.
  - Ctrl+Alt+F12 quits.
  - Mouse reports are dropped, as agon-vdp does.
  - `send_mouse_event`, vsync callbacks and other packets are held off.
- **Suspended**: VDU processing as normal, but keys are still encoded as
  terminal bytes (decision 1).
- **Cursor and blinking text**: the existing flash timing in `text.rs`
  drives both, every 500ms.
- **Replies the terminal sends**: device status reports (`ESC[6n` and
  others), device attributes, and the FabGL queries such as get cursor
  position and is-key-down. They are written raw to VDPSerial.

### Quitting

Drop the terminal state, then `vdu_mode(mode at start)`, as agon-vdp does.
Save and restore nothing else. agon-vdp keeps no VDU text state across the
terminal; the mode change resets it.

## Phases

Each phase ends with unit tests in the core (a `TestHal` and screen-text
helpers, as now) and an emulator comparison, and is usable on its own.

1. **Skeleton and VT100 core**: enough for CP/M with an ANSI or VT100
   setup.
   - State machine; `&FF`; `Q!` and `S!`; Ctrl+Alt+F12; quit restores the
     mode.
   - Font choice and size; the glyph map; clear on start.
   - Printable characters with wraparound, including the "past last column"
     state.
   - C0 controls: BS, HT, LF, VT, FF, CR, BEL (the VDU bell),
     XON/XOFF ignored as with agon-vdp's flow control off.
   - ESC: IND, NEL, RI, HTS, DECSC and DECRC, RIS, `ESC c`.
   - CSI:
     - cursor moves A-H, `f`, `d`, `G`, `` ` ``;
     - ED and EL;
     - IL, DL, ICH, DCH, ECH;
     - DECSTBM; SU and SD;
     - TBC;
     - DSR 5/6 and DA replies;
     - modes `4` (insert) and `20` (newline);
     - DEC private modes 1 (cursor keys), 6 (origin), 7 (wraparound),
       25 (cursor on/off).
   - SGR: attributes (bold, faint, italic, underline, blink, inverse,
     hidden) and the 16 colours. Include the 256-colour and true-colour
     sequences here: they sit in the same function and need almost nothing
     else.
   - Keys: printable characters, Ctrl codes, Enter, Backspace/Delete, Tab,
     Esc, cursor keys (normal and application modes), Home/End/PgUp/PgDn/
     Insert/Delete, F1-F12.
   - Cursor drawing and blinking.
2. **The rest of FabGL's VT and ANSI support**:
   - character sets G0-G3 with SI/SO and DEC special graphics (line
     drawing);
   - double-width and double-height lines (DECDWL, DECDHL);
   - 132-column mode (DECCOLM);
   - the alternate screen (`?47`, `?1047`, `?1049`);
   - cursor styles (DECSCUSR);
   - DECSCA (characters erase cannot remove) and DECSED/DECSEL;
   - reverse wraparound, auto-repeat and backarrow modes;
   - the keypad application mode; OSC and DCS (read and ignored as FabGL
     does);
   - VT52 mode (`?2`) and its keys;
   - smooth scroll (`?4`), which FabGL implements, as a setting at least.
3. **Emulated terminal types**, set with FabGL's set-terminal-type
   sequence:
   - port `terminfo.cpp`'s translation tables and key tables;
   - CP/M software is often set up for ADM-3A or Kaypro, so this phase
     makes a real difference.
4. **FabGL's own sequences** (`ESC _ … $`); graphics, sprites, sound,
   mouse, GPIO and ADC came later (decision 4):
   - clear; cursor on and off;
   - get and set the cursor position; insert and delete; set a character;
   - is a key down; turn FabGL sequences off;
   - set the terminal type; foreground and background colours; character
     style; delay;
   - user sequences, including `F<n>` for agon fonts made from buffers;
   - graphics and sprites on the canvas (`G`), sound (`S`), the mouse
     pointer (`H`, `M`), GPIOs (`D`, `W`, `R`) and ADC1 (`A`, `C`).
5. **Documentation and clean-up**:
   - TODO.md, PLATFORM-VDP-BUGS.md, and the terminal row of
     docs/esp32-cores.md;
   - the 256-colour and true-colour mapping written up in
     specification.md's deviations section.

## Testing

- **Unit tests (core)**: feed bytes, then check the screen text, cell
  colours and attributes, cursor position, and the bytes written to
  VDPSerial (key encodings, DSR and DA replies). One test per sequence
  family. The 256-colour mapping gets tests against hand-worked values in
  the 64-, 16-, 4- and 2-colour modes.
- **Emulator comparison**: a new `scripts/emu_terminal.py` and
  `make emu-terminal`.
  - The autoexec sends `VDU 23,0,255`, then the scenario's escape
    sequences as raw bytes with MOS's `VDU` command. MOS's echo of each line goes into the terminal too, the
    same for both firmwares.
  - At the end, `ESC _#S!$` suspends the terminal, so the usual done poll
    works, or the run quits with `ESC _#Q!$`. Hide the cursor first so that
    blink phase can't make the frames differ.
  - Scenarios:
    - every mode's terminal size and font;
    - cursor moves and wrapping;
    - erasing; scrolling regions; insert and delete;
    - SGR attributes and colours;
    - charsets and line drawing; double size;
    - VT52;
    - each emulated terminal type;
    - FabGL's cursor and query sequences;
    - quit, suspend and resume, Ctrl+Alt+F12.
  - Keys: fixed runs with `AGON_FLEXE_KEYS`, comparing the raw
    VDP→MOS bytes (a new comparison, as these are not packets).
  - 256 colours and true colour: agon-vdp has nothing to compare with.
    - For N < 16, compare against agon-vdp drawing the same text with
      `ESC[3Xm`.
    - For N ≥ 16, check the pixels in the script against the expected
      nearest colours.
- **No CP/M**: the terminal is tested by sending known escape sequences
  directly, as above, not by booting CP/M (slow to run and to build). The
  sequences CP/M programs use are covered by the scenarios: the VT100 core,
  the emulated terminal types (ADM-3A, Kaypro and the rest) and their key
  encodings.

## Decisions

1. **Keys while suspended** are sent as terminal bytes, as the docs say
   ("keyboard handling is unchanged"), not as keycode packets.
2. **BEL** rings the VDU bell (as `VDU 7`), not FabGL's 800Hz square wave.
3. **True colour**: `ESC[38;2;r;g;b m` and `ESC[48;2;r;g;b m` are accepted
   too (specification.md), each mapped to the closest Agon colour in the
   mode, as the 256 colours are.
4. **FabGL's graphics, sprite, sound, mouse and GPIO/ADC sequences** were
   left out at first (read to their end code and ignored); they are in
   now. Graphics draw with the terminal's pen and brush; sprites are kept
   apart from the VDU's; sound plays on a voice beside the audio
   channels; GPIO and ADC go through the HAL (`Hal::gpio_*`, `adc_*`).

## Platform VDP bugs already seen (to record as they are confirmed)

- **Keys while suspended**: the VDU processor's keyboard handling and the
  suspended terminal's task race for the same key queue.
- **Sound for BEL**: FabGL's terminal makes its own `SoundGenerator`, which
  fights the VDP's audio for the DAC. To be checked in the emulator;
  rusty-vdp rings the VDU bell instead.
- **Unused rows**: in 640x480 the terminal is 80x25 in an 8x19 font, so the
  bottom 5 pixel rows are never written. Not a bug, but worth a note when
  frames are compared.
