# AGENTS

- Make sure ./specification.md is implemented as specified.
- Do not commit until asked
- Do not git branch until asked
- No arduino libs
- Run `cargo fmt` before `git commit`
- If you find a platform vdp bug (for example behaviour differs from documentation) implement the behaviour of platform vdp, but document the bug in PLATFORM-VDP-BUGS.md
- This software is build with constant reference to FabGL and agon-vdp sources, therefore it adopts the same license
  and copyright holders as FabGL+agon-vdp. See LICENSE
- Don't generate new files in ./docs unless asked to.
- Seek to avoid a test suite run time exceeding 15 minutes, to keep iteration cycles quick.
- Do increment the Cargo.toml workspace.package version -rev number, and `make firmware` before each commit.
- Agon-HAL can be tested on fab-agon-emulator: `fab-agon-emulator --vdp firmware.bin`
- Put a single blank line after a series of related lines of code, analogous to using paragraphs in a natural language, to aid readability.
