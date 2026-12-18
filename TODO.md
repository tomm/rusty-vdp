# TODO

What agon-vdp (2.16) does that rusty-vdp does not yet, from a review of
its source, plus things still to check. Unimplemented commands consume
their arguments where the length is fixed, so the VDU stream stays in
sync; those with variable-length arguments (sprites/bitmaps, fonts, ...)
cannot be skipped reliably.

## Features
- [ ] Platform VDP allows keyboard hot plug. we should too

## Bugs
- [ ] Flicker on caged bird in `chuckie`, on hardware only

## Testing
- [ ] ymodem untested on hardware
- [ ] PS/2 mouse on a real Agon: not yet tried with a real mouse.
- [ ] hardware sprites testing on hardware
- [ ] Echo mode (VDP variable `&0110`) on hardware, with a MOS that uses
  it. Checked against agon-vdp in the emulator only.
- [ ] Terminal mode's FabGL sound, GPIO and ADC sequences (`ESC _ S`, `D`,
  `W`, `R`, `A`, `C`) on hardware: the emulator has nothing on the pins,
  and stock agon-vdp's terminal sound is silent there.
- [ ] Legacy mode 2 (320x200 at 75Hz) is not checked in the emulator,
  which has no geometry for it.
- [ ] `VDU 19` in paletted modes: rusty-vdp recolours existing pixels, as
  agon-docs describe; agon-vdp under flexe-agon-emulator does not. Check
  stock agon-vdp on a real Agon: `MODE 9: COLOUR 129: CLS:
  VDU 19,1,12,0,0,0` should turn the screen green.
