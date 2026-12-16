# TODO

What agon-vdp (2.16) does that rusty-vdp does not yet, from a review of
its source, plus things still to check. Unimplemented commands consume
their arguments where the length is fixed, so the VDU stream stays in
sync; those with variable-length arguments (sprites/bitmaps, fonts, ...)
cannot be skipped reliably.

## Bugs
- [ ] Flicker on caged bird in `chuckie`, on hardware only
- [ ] Tile engine seems to wait on vblank on platform VDP, and runs insanely fast on rusty-vdp

## Testing
- [ ] [hexload](hexload.md) untested on hardware
- [ ] ymodem untested on hardware
- [ ] PS/2 mouse on a real Agon: not yet tried with a real mouse.
- [ ] copper and hardware sprites testing on hardware
- [ ] Firmware updater on hardware: an update from MOS each way between
  rusty-vdp and agon-vdp, and `VDU 23, 0, &A1, 2` back. rusty-vdp's image
  (about 1.05MB) must stay within the 1.25MB app partitions.
- [ ] Console mode on hardware, and the ZDI debugger with GPIO26/27 wired
  to the eZ80's ZDI. agon-vdp's GPIO writes may not reach those pins at
  all, as FabGL hands them to the ULP for the PS/2 mouse port (RTC IO
  mux); rusty-vdp takes them back from the ULP on the first transfer, and
  ignores the mouse from then on.
- [ ] Echo mode (VDP variable `&0110`) on hardware, with a MOS that uses
  it. Checked against agon-vdp in the emulator only.
- [ ] Terminal mode's FabGL sound, GPIO and ADC sequences (`ESC _ S`, `D`,
  `W`, `R`, `A`, `C`) on hardware: the emulator has nothing on the pins,
  and stock agon-vdp's terminal sound is silent there.
- [ ] Legacy mode 2 (320x200 at 75Hz) is not checked in the emulator,
  which has no geometry for it.
- [ ] Check the video interrupt keeps up on real hardware at the highest
  pixel rates (800x600, 1024x768), with VDPSerial and keyboard traffic.
- [ ] `VDU 19` in paletted modes: rusty-vdp recolours existing pixels, as
  agon-docs describe; agon-vdp under flexe-agon-emulator does not. Check
  stock agon-vdp on a real Agon: `MODE 9: COLOUR 129: CLS:
  VDU 19,1,12,0,0,0` should turn the screen green.

## Misc 
- [ ] Busy loops like RustyVdp::serve need to have a thread sleep call in the host-hal case.
  Add a hal method for thread busy loops, which is a no-op for agon-hal but a small wait
  on host-hal. The wait will be an argument to the method in microseconds.

## agon-vdp functionality
