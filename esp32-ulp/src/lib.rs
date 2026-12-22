//! ESP32 ULP FSM coprocessor code for rusty-vdp, built without the ESP32
//! toolchain so it can be tested on the host.
//!
//! - [`Asm`]: a small assembler for the classic ESP32 ULP FSM instruction
//!   set (the encodings of ESP-IDF's `ulp.h` macros), with labels.
//! - [`ps2`]: the PS/2 keyboard program the Agon HAL runs on the ULP, as
//!   agon-vdp does (through FabGL), and the mailbox it shares with the
//!   main CPUs in RTC slow memory.

#![forbid(unsafe_code)]

pub mod ps2;

use std::collections::HashMap;
use std::fmt;

/// Base of the peripheral registers `REG_RD` / `REG_WR` can reach
/// (`DR_REG_RTCCNTL_BASE`); RTC_IO and SENS follow it.
pub const RTC_PERIPH_BASE: u32 = 0x3FF4_8000;
const RTC_PERIPH_END: u32 = RTC_PERIPH_BASE + 0x1000;

/// A ULP general purpose register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum R {
    R0 = 0,
    R1 = 1,
    R2 = 2,
    R3 = 3,
}

/// `JUMPR` condition on R0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cond {
    /// R0 < threshold.
    Lt = 0,
    /// R0 >= threshold.
    Ge = 1,
}

/// `JUMPS` condition on the stage counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageCond {
    Lt = 0,
    Ge = 1,
    Le = 2,
}

/// ALU operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AluOp {
    Add = 0,
    Sub = 1,
    And = 2,
    Or = 3,
    Mov = 4,
    Lsh = 5,
    Rsh = 6,
}

/// Second ALU operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Reg(R),
    Imm(u16),
}

/// Assembly errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UnknownLabel(String),
    DuplicateLabel(String),
    /// A relative jump to this label is out of range (±127 words).
    OutOfRange(String),
    /// A register outside the RTC peripherals.
    BadRegister(u32),
    /// A field value too large for its encoding.
    BadField(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

enum Slot {
    Word(u32),
    /// Unconditional absolute jump.
    Jump(String),
    JumpR(String, u16, Cond),
    JumpS(String, u8, StageCond),
}

/// Assembler: call instruction methods in order, then [`Asm::assemble`].
/// Addresses and offsets are in 32-bit words, as the ULP sees them.
#[derive(Default)]
pub struct Asm {
    slots: Vec<Slot>,
    labels: HashMap<String, usize>,
    errors: Vec<Error>,
}

const OP_REG_WR: u32 = 1;
const OP_REG_RD: u32 = 2;
const OP_WAIT: u32 = 4;
const OP_ST: u32 = 6;
const OP_ALU: u32 = 7;
const OP_BRANCH: u32 = 8;
const OP_WAKE: u32 = 9;
const OP_HALT: u32 = 11;
const OP_LD: u32 = 13;

const SUB_ST: u32 = 4;
const SUB_ALU_REG: u32 = 0;
const SUB_ALU_IMM: u32 = 1;
const SUB_ALU_STAGE: u32 = 2;
const SUB_JUMP: u32 = 0;
const SUB_JUMPR: u32 = 1;
const SUB_JUMPS: u32 = 2;

impl Asm {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current position, in words.
    pub fn here(&self) -> usize {
        self.slots.len()
    }

    /// Define a label at the current position.
    pub fn label(&mut self, name: impl Into<String>) -> &mut Self {
        let name = name.into();
        if self.labels.insert(name.clone(), self.slots.len()).is_some() {
            self.errors.push(Error::DuplicateLabel(name));
        }

        self
    }

    fn word(&mut self, w: u32) -> &mut Self {
        self.slots.push(Slot::Word(w));
        self
    }

    fn periph_field(&mut self, addr: u32) -> u32 {
        if !(RTC_PERIPH_BASE..RTC_PERIPH_END).contains(&addr) || addr % 4 != 0 {
            self.errors.push(Error::BadRegister(addr));
            return 0;
        }

        (addr - RTC_PERIPH_BASE) / 4
    }

    fn check(&mut self, ok: bool, field: &'static str) {
        if !ok {
            self.errors.push(Error::BadField(field));
        }
    }

    /// `REG_WR`: write `data` to bits `low..=high` of the register at
    /// `addr` (an absolute RTC peripheral address).
    pub fn reg_wr(&mut self, addr: u32, low: u8, high: u8, data: u8) -> &mut Self {
        let a = self.periph_field(addr);
        self.check(low <= high && high < 32, "reg_wr bits");
        self.word(
            OP_REG_WR << 28
                | u32::from(high) << 23
                | u32::from(low) << 18
                | u32::from(data) << 10
                | a,
        )
    }

    /// `REG_RD`: R0 = bits `low..=high` of the register at `addr`.
    pub fn reg_rd(&mut self, addr: u32, low: u8, high: u8) -> &mut Self {
        let a = self.periph_field(addr);
        self.check(low <= high && high < 32 && high - low < 16, "reg_rd bits");
        self.word(OP_REG_RD << 28 | u32::from(high) << 23 | u32::from(low) << 18 | a)
    }

    /// `WAIT`: idle for `cycles` 8MHz cycles.
    pub fn wait(&mut self, cycles: u16) -> &mut Self {
        self.word(OP_WAIT << 28 | u32::from(cycles))
    }

    /// `ST`: store `data` (low 16 bits) at word `addr + offset`.
    pub fn st(&mut self, data: R, addr: R, offset: u16) -> &mut Self {
        self.check(offset < 2048, "st offset");
        self.word(
            OP_ST << 28 | SUB_ST << 25 | u32::from(offset) << 10 | (addr as u32) << 2 | data as u32,
        )
    }

    /// `LD`: `dst` = low 16 bits of word `addr + offset`.
    pub fn ld(&mut self, dst: R, addr: R, offset: u16) -> &mut Self {
        self.check(offset < 2048, "ld offset");
        self.word(OP_LD << 28 | u32::from(offset) << 10 | (addr as u32) << 2 | dst as u32)
    }

    /// ALU: `d = s op operand` (for `Mov`, `d = operand`).
    pub fn alu(&mut self, op: AluOp, d: R, s: R, operand: Operand) -> &mut Self {
        let w = match operand {
            Operand::Reg(t) => {
                OP_ALU << 28 | SUB_ALU_REG << 25 | (op as u32) << 21 | (t as u32) << 4
            }
            Operand::Imm(imm) => {
                OP_ALU << 28 | SUB_ALU_IMM << 25 | (op as u32) << 21 | u32::from(imm) << 4
            }
        };

        self.word(w | (s as u32) << 2 | d as u32)
    }

    /// `MOVE d, imm`.
    pub fn movi(&mut self, d: R, imm: u16) -> &mut Self {
        self.alu(AluOp::Mov, d, R::R0, Operand::Imm(imm))
    }

    /// `MOVE d, s`.
    pub fn mov(&mut self, d: R, s: R) -> &mut Self {
        self.alu(AluOp::Mov, d, s, Operand::Reg(s))
    }

    /// `STAGE_RST`.
    pub fn stage_rst(&mut self) -> &mut Self {
        self.word(OP_ALU << 28 | SUB_ALU_STAGE << 25 | 2 << 21)
    }

    /// `STAGE_INC n`.
    pub fn stage_inc(&mut self, n: u8) -> &mut Self {
        self.word(OP_ALU << 28 | SUB_ALU_STAGE << 25 | u32::from(n) << 4)
    }

    /// `JUMP label` (unconditional, absolute).
    pub fn jump(&mut self, label: impl Into<String>) -> &mut Self {
        self.slots.push(Slot::Jump(label.into()));
        self
    }

    /// `JUMPR label, threshold, cond`: relative jump on R0.
    pub fn jumpr(&mut self, label: impl Into<String>, threshold: u16, cond: Cond) -> &mut Self {
        self.slots.push(Slot::JumpR(label.into(), threshold, cond));
        self
    }

    /// `JUMPS label, threshold, cond`: relative jump on the stage counter.
    pub fn jumps(&mut self, label: impl Into<String>, threshold: u8, cond: StageCond) -> &mut Self {
        self.slots.push(Slot::JumpS(label.into(), threshold, cond));
        self
    }

    /// `WAKE`: signal the main CPUs (RTC interrupt).
    pub fn wake(&mut self) -> &mut Self {
        self.word(OP_WAKE << 28 | 1)
    }

    /// `HALT`.
    pub fn halt(&mut self) -> &mut Self {
        self.word(OP_HALT << 28)
    }

    /// Resolve labels and encode the program, to be loaded at word 0.
    pub fn assemble(&self) -> Result<Vec<u32>, Error> {
        if let Some(e) = self.errors.first() {
            return Err(e.clone());
        }

        let target = |l: &str| {
            self.labels
                .get(l)
                .copied()
                .ok_or_else(|| Error::UnknownLabel(l.into()))
        };

        let relative = |pc: usize, l: &str| -> Result<u32, Error> {
            let off = target(l)? as i64 - pc as i64;
            if off.abs() > 127 {
                return Err(Error::OutOfRange(l.into()));
            }

            Ok(u32::from(off < 0) << 24 | (off.unsigned_abs() as u32) << 17)
        };

        self.slots
            .iter()
            .enumerate()
            .map(|(pc, slot)| {
                Ok(match slot {
                    Slot::Word(w) => *w,
                    Slot::Jump(l) => {
                        let t = target(l)?;
                        if t >= 2048 {
                            return Err(Error::OutOfRange(l.clone()));
                        }

                        OP_BRANCH << 28 | SUB_JUMP << 25 | (t as u32) << 2
                    }
                    Slot::JumpR(l, thr, cond) => {
                        OP_BRANCH << 28
                            | SUB_JUMPR << 25
                            | relative(pc, l)?
                            | (*cond as u32) << 16
                            | u32::from(*thr)
                    }
                    Slot::JumpS(l, thr, cond) => {
                        OP_BRANCH << 28
                            | SUB_JUMPS << 25
                            | relative(pc, l)?
                            | (*cond as u32) << 15
                            | u32::from(*thr)
                    }
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodings checked against flexe-agon-emulator's ULP test vectors
    /// (tests/ulp_ps2.c), which follow ESP-IDF's ulp.h.
    #[test]
    fn encodings_match_reference_vectors() {
        let mut a = Asm::new();
        a.movi(R::R0, 65535)
            .alu(AluOp::Add, R::R0, R::R0, Operand::Imm(1))
            .alu(AluOp::And, R::R0, R::R0, Operand::Imm(15))
            .movi(R::R1, 0x1234)
            .st(R::R1, R::R0, 512)
            .ld(R::R2, R::R0, 512)
            .jumpr("skip", 1, Cond::Lt)
            .halt()
            .label("skip")
            .wake();

        assert_eq!(
            a.assemble().unwrap(),
            [
                0x728f_fff0,
                0x7200_0010,
                0x7240_00f0,
                0x7281_2341,
                0x6808_0001,
                0xd008_0002,
                0x8204_0001,
                0xb000_0000,
                0x9000_0001,
            ]
        );
    }

    #[test]
    fn register_access_and_jumps() {
        let mut a = Asm::new();
        a.label("top")
            // REG_WR RTC_GPIO_ENABLE_W1TS, bit 22 = 1
            .reg_wr(0x3FF4_8410, 22, 22, 1)
            // REG_RD RTC_GPIO_IN, bit 23
            .reg_rd(0x3FF4_8424, 23, 23)
            .jumps("top", 250, StageCond::Ge)
            .jump("top");
        let w = a.assemble().unwrap();

        assert_eq!(w[0], 1 << 28 | 22 << 23 | 22 << 18 | 1 << 10 | 0x104);
        assert_eq!(w[1], 2 << 28 | 23 << 23 | 23 << 18 | 0x109);
        // Backwards by 2: sign bit set.
        assert_eq!(w[2], 8 << 28 | 2 << 25 | 1 << 24 | 2 << 17 | 1 << 15 | 250);
        assert_eq!(w[3], 8 << 28);
    }

    #[test]
    fn errors() {
        let mut a = Asm::new();
        a.jump("nowhere");
        assert_eq!(a.assemble(), Err(Error::UnknownLabel("nowhere".into())));

        let mut a = Asm::new();
        a.reg_rd(0x3FF4_4000, 0, 0);
        assert_eq!(a.assemble(), Err(Error::BadRegister(0x3FF4_4000)));

        let mut a = Asm::new();
        a.label("far");
        for _ in 0..200 {
            a.wait(1);
        }
        a.jumpr("far", 0, Cond::Ge);
        assert_eq!(a.assemble(), Err(Error::OutOfRange("far".into())));
    }
}
