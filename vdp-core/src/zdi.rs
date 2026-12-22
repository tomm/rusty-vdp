//! Console mode (`VDU 23, 0, &FE, n`) and its ZDI debugger, as agon-vdp's
//! `getKeyboardKey` and `zdi.h` (by Mario Smit, S0urceror).
//!
//! In console mode every VDU byte is echoed to DBGSerial, and bytes
//! arriving on DBGSerial are typed as keys (ASCII only: no virtual key,
//! modifiers or key up). Ctrl-Z (`&1A`) on DBGSerial instead enters the
//! ZDI debugger: a line-based monitor on DBGSerial that drives the eZ80's
//! Zilog Debug Interface (break, step, registers, memory, breakpoints).
//! `h` lists its commands; `q` or Escape leaves it.
//!
//! ZDI is bit-banged by the platform ([`Hal::zdi_transfer`]); this module
//! builds the transfers, as `zdi.h`'s low-level functions do, and runs
//! the monitor.

use std::time::Duration;

use crate::keyboard::{KeyItem, vk};
use crate::protocol::PACKET_KEYCODE;
use crate::{Hal, RustyVdp};

/// One step of a ZDI transfer, as `zdi.h`'s bit-level functions. ZDI has
/// two lines: TCK (the clock, driven by the VDP) and TDI (data, both
/// ways). The VDP drives TDI to write a bit and lets it go to read one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZdiOp {
    /// `zdi_start`: TDI high and driven, TCK high (TCK is not made an
    /// output here), then TDI low: the start condition.
    Start,
    /// `zdi_write_bit` for each of the low `bits` bits of `value`, most
    /// significant first: TCK low, TDI to the bit (driven), TCK high.
    Write { value: u8, bits: u8 },
    /// `zdi_read` (8 `zdi_read_bit`s, most significant first): TCK low,
    /// TDI let go and read, TCK high. The byte goes into the next free
    /// place of the transfer's data.
    Read,
    /// Wait this many microseconds.
    DelayUs(u8),
    /// TCK high and driven (`zdi_enter`'s).
    ClockHigh,
}

/// The debugger's line buffer size (agon-vdp's `szLine`).
const LINE_SIZE: usize = 80;
/// Bytes per Intel HEX record in memory dumps (`LINE_LENGTH`).
const LINE_LENGTH: u16 = 0x20;
/// Bytes per block of a binary memory dump.
const CHUNK_SIZE: u8 = 30;
/// How long to wait for each DBGSerial reply in a binary memory dump
/// before looking again (agon-vdp waits forever).
const REPLY_POLL: Duration = Duration::from_millis(100);

// The ZDI read/write bit.
const ZDI_READ: bool = true;
const ZDI_WRITE: bool = false;

// Separators between bytes.
const ZDI_CMD_CONTINUE: bool = false;
const ZDI_CMD_DONE: bool = true;

// ZDI write registers.
const ZDI_ADDR0_L: u8 = 0x00;
const ZDI_BRK_CTL: u8 = 0x10;
const ZDI_MASTER_CTL: u8 = 0x11;
const ZDI_WR_DATA_L: u8 = 0x13;
const ZDI_RW_CTL: u8 = 0x16;
const ZDI_IS2: u8 = 0x23;
const ZDI_IS1: u8 = 0x24;
const ZDI_IS0: u8 = 0x25;
const ZDI_WR_MEM: u8 = 0x30;

// ZDI read registers.
const ZDI_ID_L: u8 = 0x00;
const ZDI_ID_REV: u8 = 0x02;
const ZDI_STAT: u8 = 0x03;
const ZDI_RD_L: u8 = 0x10;
const ZDI_RD_MEM: u8 = 0x20;

// eZ80 I/O registers set by `i`.
const TMR0_CTL: u8 = 0x80;
const TMR1_CTL: u8 = 0x83;
const TMR2_CTL: u8 = 0x86;
const TMR3_CTL: u8 = 0x89;
const TMR4_CTL: u8 = 0x8C;
const TMR5_CTL: u8 = 0x8F;
const PB_DDR: u8 = 0x9B;
const PB_ALT1: u8 = 0x9C;
const PB_ALT2: u8 = 0x9D;
const PC_DDR: u8 = 0x9F;
const PC_ALT1: u8 = 0xA0;
const PC_ALT2: u8 = 0xA1;
const PD_DDR: u8 = 0xA3;
const PD_ALT1: u8 = 0xA4;
const PD_ALT2: u8 = 0xA5;
const CS0_LBR: u8 = 0xA8;
const CS0_UBR: u8 = 0xA9;
const CS0_CTL: u8 = 0xAA;
const CS1_CTL: u8 = 0xAD;
const CS2_CTL: u8 = 0xB0;
const CS3_CTL: u8 = 0xB3;
const RAM_CTL: u8 = 0xB4;
const RAM_ADDR_U: u8 = 0xB5;
const SPI_CTL: u8 = 0xBA;
const UART0_IER: u8 = 0xC1;
const I2C_CTL: u8 = 0xCB;
const UART1_IER: u8 = 0xD1;
const RTC_CTRL: u8 = 0xED;
const CS0_BMC: u8 = 0xF0;
const FLASH_ADDR_U: u8 = 0xF7;
const FLASH_CTRL: u8 = 0xF8;
const FLASH_IRQ: u8 = 0xFB;

/// What `ZDI_RW_CTL` reads or writes (`rw_control_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Rw {
    Af = 0,
    Bc = 1,
    De = 2,
    Hl = 3,
    Ix = 4,
    Iy = 5,
    Sp = 6,
    Pc = 7,
    SetAdl = 8,
    ResetAdl = 9,
}

/// What a register report is for (`debug_state_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Break,
    Step,
    RegOnly,
}

/// The debugger's state, kept (as agon-vdp's globals) from one visit to
/// the next.
#[derive(Debug)]
pub(crate) struct Zdi {
    /// What was last written to `ZDI_BRK_CTL`: bit 7 break next, bits 3-6
    /// breakpoints 1-4 on, bit 0 single step.
    debug_flags: u8,
    /// In the debugger (`zdi_mode_flag`).
    active: bool,
    /// The upper address byte of Intel HEX records.
    upper_address: u8,
    line: [u8; LINE_SIZE],
    /// Characters in `line`. As agon-vdp, backspace on an empty line
    /// takes it below 0 (to 255).
    charcnt: u8,
    /// An Intel HEX record is being typed: it is not echoed.
    ihexmode: bool,
    /// Whether the eZ80 was stopped when Intel HEX records started coming.
    cpu_was_at_breakpoint: bool,
}

impl Default for Zdi {
    fn default() -> Self {
        Self {
            debug_flags: 0,
            active: false,
            upper_address: 0,
            line: [0; LINE_SIZE],
            charcnt: 0,
            ihexmode: false,
            cpu_was_at_breakpoint: false,
        }
    }
}

impl Zdi {
    /// The line from `start` to its end (a NUL, or the end of the buffer),
    /// as C string functions see it.
    fn text(&self, start: usize) -> &[u8] {
        let rest = self.line.get(start..).unwrap_or(&[]);
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        &rest[..end]
    }

    /// `strncpy` of `len` characters from `start`: up to a NUL.
    fn field(&self, start: usize, len: usize) -> &[u8] {
        let t = self.text(start);
        &t[..len.min(t.len())]
    }
}

/// C's `strtoul` on a 32-bit `unsigned long`: leading white space, a sign,
/// then digits (an optional `0x` in base 16). Returns the value and how
/// many bytes were used (0 if there were no digits).
fn strtoul(s: &[u8], base: u32) -> (u32, usize) {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r') {
        i += 1;
    }

    let mut negative = false;
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        negative = s[i] == b'-';
        i += 1;
    }

    let digit = |b: u8| char::from(b).to_digit(base);
    if base == 16
        && s.get(i) == Some(&b'0')
        && matches!(s.get(i + 1), Some(b'x' | b'X'))
        && s.get(i + 2).is_some_and(|&b| digit(b).is_some())
    {
        i += 2;
    }

    let start = i;
    let mut value: u32 = 0;
    let mut overflow = false;
    while let Some(d) = s.get(i).and_then(|&b| digit(b)) {
        match value.checked_mul(base).and_then(|v| v.checked_add(d)) {
            Some(v) => value = v,
            None => overflow = true,
        }
        i += 1;
    }

    if i == start {
        return (0, 0);
    }

    if overflow {
        value = u32::MAX;
    } else if negative {
        value = value.wrapping_neg();
    }

    (value, i)
}

/// The register-address byte: 7 bits of register, then the read bit.
fn register(regnr: u8, read: bool) -> ZdiOp {
    ZdiOp::Write {
        value: (regnr << 1) | u8::from(read),
        bits: 8,
    }
}

fn separator(done: bool) -> ZdiOp {
    ZdiOp::Write {
        value: u8::from(done),
        bits: 1,
    }
}

fn byte(value: u8) -> ZdiOp {
    ZdiOp::Write { value, bits: 8 }
}

/// Two's complement of the sum (`zdi_checksum_memory`).
fn checksum(memory: &[u8]) -> u8 {
    let sum = memory.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    (!sum).wrapping_add(1)
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &FE, n`: console mode on (`n` not 0) or off.
    pub(crate) fn set_console_mode(&mut self, on: bool) {
        self.console_mode = on;
    }

    /// In console mode, take the next byte from DBGSerial, if one is
    /// there: a key, or the debugger's (agon-vdp's `getKeyboardKey`).
    /// True if it was typed as a key, as there may be more.
    pub(crate) fn poll_console(&mut self) -> bool {
        if !self.console_mode {
            return false;
        }

        let Some(b) = self.hal.dbg_serial_read(Duration::ZERO) else {
            return false;
        };

        if self.zdi.active {
            self.zdi_process_cmd(b);
            return false;
        }

        if b == 0x1A {
            self.zdi_enter();
            return false;
        }

        self.key_item(KeyItem {
            vk: vk::NONE,
            down: true,
            ascii: b,
            modifiers: Default::default(),
            scancode: [0; 8],
        });

        true
    }

    /// Text for DBGSerial (`hal_hostpc_printf`).
    fn zdi_print(&mut self, s: &str) {
        // As printf's %c then a C string: a NUL ends it.
        let bytes = s.as_bytes();
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        self.hal.dbg_serial_write(&bytes[..end]);
    }

    // Medium-level register reads and writes.

    fn zdi_read_register(&mut self, regnr: u8) -> u8 {
        use ZdiOp::*;

        let mut value = [0];
        let ops = [
            Start,
            register(regnr, ZDI_READ),
            separator(true),
            Read,
            separator(false),
            DelayUs(3),
        ];

        self.hal.zdi_transfer(&ops, &mut value);
        value[0]
    }

    fn zdi_write_register(&mut self, regnr: u8, value: u8) {
        use ZdiOp::*;

        let ops = [
            Start,
            register(regnr, ZDI_WRITE),
            separator(true),
            byte(value),
            separator(true),
            DelayUs(3),
        ];

        self.hal.zdi_transfer(&ops, &mut []);
    }

    /// Read registers from `regnr` on (the memory, from the PC, for
    /// `ZDI_RD_MEM`).
    fn zdi_read_registers(&mut self, regnr: u8, values: &mut [u8]) {
        use ZdiOp::*;

        let mut ops = vec![Start, register(regnr, ZDI_READ)];
        for _ in 0..values.len() {
            ops.extend([separator(ZDI_CMD_CONTINUE), DelayUs(3), Read]);
        }

        ops.extend([separator(ZDI_CMD_DONE), DelayUs(3)]);
        self.hal.zdi_transfer(&ops, values);
    }

    /// Write registers from `regnr` on (the memory, from the PC, for
    /// `ZDI_WR_MEM`).
    fn zdi_write_registers(&mut self, regnr: u8, values: &[u8]) {
        use ZdiOp::*;

        let mut ops = vec![Start, register(regnr, ZDI_WRITE)];
        for &v in values {
            ops.extend([separator(ZDI_CMD_CONTINUE), DelayUs(3), byte(v)]);
        }

        ops.extend([separator(ZDI_CMD_DONE), DelayUs(3)]);
        self.hal.zdi_transfer(&ops, &mut []);
    }

    // High-level debugging, register and memory functions.

    fn zdi_get_productid(&mut self) -> u16 {
        let mut pids = [0; 2];
        self.zdi_read_registers(ZDI_ID_L, &mut pids);
        u16::from_le_bytes(pids)
    }

    fn zdi_get_cpu_status(&mut self) -> u8 {
        self.zdi_read_register(ZDI_STAT)
    }

    fn zdi_read_cpu(&mut self, rw: Rw) -> u32 {
        self.zdi_write_register(ZDI_RW_CTL, rw as u8);
        if matches!(rw, Rw::SetAdl | Rw::ResetAdl) {
            return 0;
        }

        let mut values = [0; 3];
        self.zdi_read_registers(ZDI_RD_L, &mut values);
        u32::from_le_bytes([values[0], values[1], values[2], 0])
    }

    fn zdi_write_cpu(&mut self, rw: Rw, value: u32) {
        let [l, h, u, _] = value.to_le_bytes();
        self.zdi_write_registers(ZDI_WR_DATA_L, &[l, h, u]);
        // The high bit makes it a write.
        self.zdi_write_register(ZDI_RW_CTL, rw as u8 | 0x80);
    }

    fn zdi_read_memory(&mut self, address: u32, memory: &mut [u8]) {
        self.zdi_write_cpu(Rw::Pc, address);
        self.zdi_read_registers(ZDI_RD_MEM, memory);
    }

    fn zdi_write_memory(&mut self, address: u32, memory: &[u8]) {
        self.zdi_write_cpu(Rw::Pc, address);
        self.zdi_write_registers(ZDI_WR_MEM, memory);
    }

    fn zdi_print_debug_status(&mut self) {
        let f = self.zdi.debug_flags;
        let c = |bit: u8, ch: char| if f & bit != 0 { ch } else { '.' };
        let s = format!(
            "\r\n(break control: {}{}{}{}{}{})",
            c(0x80, 'N'),
            c(0x08, '1'),
            c(0x10, '2'),
            c(0x20, '3'),
            c(0x40, '4'),
            c(0x01, 'S')
        );

        self.zdi_print(&s);
    }

    fn zdi_debug_break(&mut self) {
        self.zdi.debug_flags |= 0x80;
        self.zdi_write_register(ZDI_BRK_CTL, self.zdi.debug_flags);
        self.zdi_print_debug_status();
    }

    fn zdi_debug_continue(&mut self) {
        self.zdi.debug_flags &= 0x7F;
        self.zdi_write_register(ZDI_BRK_CTL, self.zdi.debug_flags);
        self.zdi_print_debug_status();
    }

    fn zdi_debug_step(&mut self) {
        // Single step, keeping the breakpoints, and break next.
        self.zdi.debug_flags |= 0x81;
        self.zdi_write_register(ZDI_BRK_CTL, self.zdi.debug_flags);
        self.zdi_print_debug_status();

        self.zdi.debug_flags &= 0xFE;
        self.zdi_write_register(ZDI_BRK_CTL, self.zdi.debug_flags);
        self.zdi_print_debug_status();
    }

    /// Whether the eZ80 is stopped (in ZDI mode).
    fn zdi_debug_breakpoint_reached(&mut self) -> bool {
        self.zdi_get_cpu_status() & 0x80 != 0
    }

    /// The enable bit of breakpoint `index` (0-3) in `ZDI_BRK_CTL`. As
    /// agon-vdp's byte-sized `0b00001000 << index`: 0 past bit 7.
    fn breakpoint_bit(index: u8) -> u8 {
        0x08u32.checked_shl(u32::from(index)).unwrap_or(0) as u8
    }

    fn zdi_debug_breakpoint_enable(&mut self, index: u8, address: u32) {
        let [l, h, u, _] = address.to_le_bytes();
        self.zdi_write_registers(ZDI_ADDR0_L.wrapping_add(index.wrapping_mul(4)), &[l, h, u]);

        self.zdi.debug_flags |= Self::breakpoint_bit(index);
        self.zdi_write_register(ZDI_BRK_CTL, self.zdi.debug_flags);
        self.zdi_print_debug_status();
    }

    fn zdi_debug_breakpoint_disable(&mut self, index: u8) {
        self.zdi.debug_flags &= !Self::breakpoint_bit(index);
        self.zdi_write_register(ZDI_BRK_CTL, self.zdi.debug_flags);
        self.zdi_print_debug_status();
    }

    /// The first breakpoint not on (0-3), or 255 if all are.
    fn zdi_available_break_point(&self) -> u8 {
        (0..4)
            .find(|&i| self.zdi.debug_flags & (0x08 << i) == 0)
            .unwrap_or(0xFF)
    }

    fn zdi_reset(&mut self) {
        self.zdi_write_register(ZDI_MASTER_CTL, 0x80);
    }

    /// Ctrl-Z in console mode: into the debugger, if an eZ80 answers.
    fn zdi_enter(&mut self) {
        self.zdi.ihexmode = false;
        self.zdi.line = [0; LINE_SIZE];
        self.zdi.charcnt = 0;
        self.zdi.upper_address = 0;

        // As agon-vdp, this is read before TCK is driven.
        if self.zdi_debug_breakpoint_reached() {
            self.zdi.debug_flags |= 0x80;
        }

        self.zdi.active = true;
        self.hal.zdi_transfer(&[ZdiOp::ClockHigh], &mut []);

        let pid = self.zdi_get_productid();
        let rev = self.zdi_read_register(ZDI_ID_REV);

        // As agon-vdp: `&&`, so either matching is enough.
        if pid != 0x0007 && rev != 0xAA {
            self.zdi.active = false;
            let s = format!("\r\n(invalid EZ80 response, check ZDI connection: {pid:X}.{rev:X})");
            self.zdi_print(&s);
            self.zdi_print("\r\n*");
            return;
        }

        self.zdi_print(&format!("\r\nZDI mode EZ80: {pid:X}.{rev:X}\r\n#"));
    }

    fn zdi_exit(&mut self) {
        if self.zdi_available_break_point() > 0 {
            self.zdi_print("\r\n(exiting, breakpoint active)");
        }

        if self.zdi_debug_breakpoint_reached() {
            self.zdi_print("\r\n(exiting, break active)");
        } else {
            self.zdi_print("\r\n(exiting)");
        }

        self.zdi.active = false;
        self.zdi_print("\r\n*");
    }

    /// Run `ld a,r` and read A (destroys A and the PC).
    fn zdi_cpu_instruction_ld_r(&mut self) -> u8 {
        self.zdi_write_registers(ZDI_IS1, &[0x5F, 0xED]);
        self.zdi_read_cpu(Rw::Af) as u8
    }

    /// Run `ld a,i` and read A (destroys A and the PC).
    fn zdi_cpu_instruction_ld_i(&mut self) -> u8 {
        self.zdi_write_registers(ZDI_IS1, &[0x57, 0xED]);
        self.zdi_read_cpu(Rw::Af) as u8
    }

    /// Run `ld a,value` then `out (regnr),a`.
    fn zdi_cpu_instruction_out(&mut self, regnr: u8, value: u8) {
        self.zdi_write_registers(ZDI_IS1, &[value, 0x3E]);
        self.zdi_write_registers(ZDI_IS2, &[regnr, 0xD3]);
    }

    fn zdi_cpu_instruction_di(&mut self) {
        self.zdi_write_register(ZDI_IS0, 0xF3);
    }

    // The debugger's commands.

    /// Show the registers (stopping the eZ80 to read them), and for a
    /// break or step the bytes at the PC.
    fn zdi_cmd_report(&mut self, state: Report) {
        let status = self.zdi_get_cpu_status();
        let running = status & 0x80 == 0;
        if running {
            self.zdi_debug_break();
        }

        self.zdi_read_cpu(Rw::SetAdl);
        let pc = self.zdi_read_cpu(Rw::Pc);
        let af = self.zdi_read_cpu(Rw::Af);
        let f = (af >> 8) & 0xFF;
        let mbase = (af >> 16) & 0xFF;

        let bc = self.zdi_read_cpu(Rw::Bc);
        let de = self.zdi_read_cpu(Rw::De);
        let hl = self.zdi_read_cpu(Rw::Hl);
        let ix = self.zdi_read_cpu(Rw::Ix);
        let iy = self.zdi_read_cpu(Rw::Iy);
        let spl = self.zdi_read_cpu(Rw::Sp);

        self.zdi_read_cpu(Rw::ResetAdl);
        let sps = self.zdi_read_cpu(Rw::Sp) as u16;
        if status & 0x10 != 0 {
            self.zdi_read_cpu(Rw::SetAdl);
        }

        // Reading R and I destroys A and the PC: put them back.
        let r = self.zdi_cpu_instruction_ld_r();
        let i = self.zdi_cpu_instruction_ld_i();
        self.zdi_write_cpu(Rw::Af, af);
        self.zdi_write_cpu(Rw::Pc, pc);

        if running {
            self.zdi_debug_continue();
        }

        self.zdi_print(&format!(
            "\r\nA={:02X} BC={bc:06X} DE={de:06X} HL={hl:06X} IX={ix:06X} IY={iy:06X} SPL={spl:06X}",
            af & 0xFF
        ));

        let fl = |bit: u32, set: char, clear: char| if f & bit != 0 { set } else { clear };
        let st = |bit: u8, set: char| if status & bit != 0 { set } else { '.' };
        self.zdi_print(&format!(
            "\r\nF={f:02X} {}{}{}{}{}{}   STAT={}{}{}{}{} PC={pc:06X} MBASE={mbase:02X}  I={i:02X} R={r:02X} SPS={sps:04X}",
            fl(0x80, 'P', 'N'),
            fl(0x40, 'Z', '.'),
            fl(0x10, 'H', '.'),
            fl(0x04, 'P', 'V'),
            fl(0x02, 'A', 'S'),
            fl(0x01, 'C', '.'),
            st(0x80, 'Z'),
            st(0x20, 'H'),
            st(0x10, 'A'),
            st(0x08, 'M'),
            // As agon-vdp: the same bit as M.
            st(0x08, 'I'),
        ));

        if matches!(state, Report::Break | Report::Step) {
            let mut mem = [0; 8];
            self.zdi_read_memory(pc, &mut mem);

            let mut s = format!("\r\n{pc:06X}");
            for b in mem {
                s += &format!(" {b:02X}");
            }

            self.zdi_print(&s);
            self.zdi_write_cpu(Rw::Pc, pc);
        }

        let prompt = match state {
            Report::Break => "break",
            Report::Step => "step",
            Report::RegOnly => "registers",
        };

        self.zdi_print(&format!("\r\n({prompt})\r\n#"));
    }

    /// Print `memory`, read from `start`, as Intel HEX records, with an
    /// extended address record first if the upper address byte changes.
    fn zdi_bin_to_intel_hex(&mut self, memory: &[u8], start: u32, last: bool) {
        let size = memory.len() as u16;
        let mut checksum: u8 = 0;
        let mut s = String::new();
        let line_len = if size >= LINE_LENGTH {
            LINE_LENGTH
        } else {
            size
        };

        for (i, &b) in memory.iter().enumerate() {
            let i = i as u16;
            if i.is_multiple_of(line_len) {
                let new_upper_address = (start >> 16) as u8;
                if new_upper_address != self.zdi.upper_address {
                    self.zdi.upper_address = new_upper_address;
                    checksum = !(0x06u8.wrapping_add(new_upper_address));
                    // As agon-vdp, printed as an int: `100` for &FA.
                    s += &format!(
                        ":0200000400{new_upper_address:02X}{:02X}\r\n",
                        u32::from(checksum) + 1
                    );
                    checksum = 0;
                }

                let pc = i.wrapping_add(start as u16);
                s += &format!(":{line_len:02X}{pc:04X}00");
                checksum = checksum
                    .wrapping_add(line_len as u8)
                    .wrapping_add((pc >> 8) as u8)
                    .wrapping_add(pc as u8);
            }

            checksum = checksum.wrapping_add(b);
            s += &format!("{b:02X}");
            if i % line_len == line_len - 1 {
                s += &format!("{:02X}\r\n", (!checksum).wrapping_add(1));
                checksum = 0;
            }
        }

        if last {
            s += ":00000001FF\r\n#";
        }

        self.zdi_print(&s);
    }

    /// Act on an Intel HEX record typed (`zdi_intel_hex_to_bin`): data is
    /// written to memory, the extended address records start a file
    /// (stopping the eZ80) and the end of file record ends it.
    fn zdi_intel_hex_to_bin(&mut self) {
        let hex = |s: &[u8]| strtoul(s, 16).0;
        let charcnt = usize::from(self.zdi.charcnt);
        let len = hex(self.zdi.field(1, 2)) as u8;
        let address = hex(self.zdi.field(3, 4)) as u16;
        let record_type = hex(self.zdi.field(7, 2)) as u8;
        let expected = hex(self.zdi.field(charcnt - 2, 2)) as u8;

        let mut check = len
            .wrapping_add((address >> 8) as u8)
            .wrapping_add(address as u8)
            .wrapping_add(record_type);

        if record_type == 0 {
            let pc = self.zdi_read_cpu(Rw::Pc);
            let address = (u32::from(self.zdi.upper_address) << 16) + u32::from(address);
            let memory: Vec<u8> = (0..usize::from(len))
                .map(|i| hex(self.zdi.field(9 + i * 2, 2)) as u8)
                .collect();

            for &b in &memory {
                check = check.wrapping_add(b);
            }

            if (!check).wrapping_add(1) != expected {
                self.zdi_print("!");
            } else {
                self.zdi_print(".");
                self.zdi_write_memory(address, &memory);
            }
            self.zdi_write_cpu(Rw::Pc, pc);
        }

        if record_type == 1 {
            if !self.zdi.cpu_was_at_breakpoint {
                self.zdi_debug_continue();
            }
            self.zdi_print("\r\n#");
        }

        if record_type == 4 || record_type == 2 {
            self.zdi.cpu_was_at_breakpoint = self.zdi_debug_breakpoint_reached();
            if !self.zdi.cpu_was_at_breakpoint {
                self.zdi_debug_break();
            }

            self.zdi.upper_address = hex(self.zdi.field(9, 4)) as u8;
        }
    }

    fn zdi_cmd_help(&mut self) {
        for line in [
            "h                              - help ",
            "a / z                          - cpu      - switch to ADL or Z80 mode",
            "i                              - cpu      - bring EZ80 to an initialized state",
            "j address                      - cpu      - jump to address",
            "R                              - cpu      - reset EZ80",
            "b                              - debug    - break immediate",
            "b address                      - debug    - set breakpoint",
            "d nr                           - debug    - unset breakpoint",
            "c                              - debug    - continue the program",
            "r                              - debug    - show registers and status",
            "s                              - debug    - step",
            "w [address]                    - debug    - wait until breakpoint or we reach address",
            "x address [size]               - examine  - memory from address, intelhex format",
            "X address size                 - examine  - memory from address, binary format",
            ":0123456789ABCD                - write    - memory, intelhex format",
            "e command                      - terminal - sends command to EZ80 to be executed",
        ] {
            self.zdi_print(&format!("\r\n{line}"));
        }
        self.zdi_print("\r\n#");
    }

    fn zdi_cmd_mode(&mut self, adl: bool) {
        self.zdi_debug_break();
        self.zdi_read_cpu(if adl { Rw::SetAdl } else { Rw::ResetAdl });
        self.zdi_cmd_report(Report::Break);
    }

    /// `b`: break now; `b address [n]`: set breakpoint `n` (1-4), or the
    /// first free one.
    fn zdi_cmd_set_breakpoint(&mut self) {
        if self.zdi.charcnt == 1 {
            self.zdi_debug_break();
            self.zdi_cmd_report(Report::Break);
            return;
        }

        let text = self.zdi.text(1);
        let (address, used) = strtoul(text, 16);
        let rest = &text[used..];
        let bp = if rest.is_empty() {
            self.zdi_available_break_point()
        } else {
            (strtoul(rest, 16).0 as u8).wrapping_sub(1)
        };

        if bp != 0xFF {
            self.zdi_debug_breakpoint_enable(bp, address);
            let n = u32::from(bp) + 1;
            self.zdi_print(&format!("\r\n(bp{n} set to 0x{address:06X})\r\n#"));
        } else {
            self.zdi_print("\r\n(error, not more than 4 hw breakpoints)\r\n#");
        }
    }

    fn zdi_cmd_continue(&mut self) {
        if self.zdi_debug_breakpoint_reached() {
            self.zdi_debug_continue();
            if self.zdi_available_break_point() > 0 {
                self.zdi_print("\r\n(continue, breakpoint active)\r\n#");
            } else {
                self.zdi_print("\r\n(continue)\r\n#");
            }
        } else {
            self.zdi_print("\r\n#");
        }
    }

    fn zdi_cmd_delete_breakpoint(&mut self) {
        if self.zdi.charcnt > 1 {
            let bp = (strtoul(self.zdi.text(1), 10).0 as u8).wrapping_sub(1);
            if bp < 4 {
                self.zdi_debug_breakpoint_disable(bp);
                self.zdi_print(&format!("\r\n(bp{} disabled)\r\n#", bp + 1));
            } else {
                self.zdi_print("\r\n(error, not more than 4 hw breakpoints)\r\n#");
            }
        } else {
            self.zdi_print("\r\n(error, specify breakpoint)\r\n#");
        }
    }

    /// Type `text` to MOS, as keys (`ez80_serial_write`).
    fn zdi_ez80_serial_write(&mut self, text: &[u8]) {
        for &keycode in text {
            self.write_packet(PACKET_KEYCODE, &[keycode, 0, 0, 1]);
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    /// `e command`: type the command to MOS, letting the eZ80 run
    /// meanwhile if it was stopped.
    fn zdi_cmd_execute_ez80(&mut self) {
        if self.zdi.charcnt > 2 {
            let already_breaked = self.zdi_debug_breakpoint_reached();
            if already_breaked {
                self.zdi_debug_continue();
            }

            let command = self.zdi.text(2).to_vec();
            self.zdi_ez80_serial_write(&command);
            self.zdi_ez80_serial_write(b"\r\n");

            if already_breaked {
                self.zdi_debug_break();
            }

            self.zdi_print("\r\n(command send to MOS)\r\n#");
        }
    }

    fn zdi_cmd_jump(&mut self) {
        if self.zdi.charcnt > 2 {
            let address = strtoul(self.zdi.text(2), 16).0;
            let already_breaked = self.zdi_debug_breakpoint_reached();
            if !already_breaked {
                self.zdi_debug_break();
            }

            self.zdi_write_cpu(Rw::Pc, address);
            if !already_breaked {
                self.zdi_print(&format!("\r\n(jumping to 0x{address:06X})\r\n#"));
                self.zdi_debug_continue();
            } else {
                self.zdi_print(&format!("\r\n(PC set to 0x{address:06X})\r\n#"));
            }
        } else {
            self.zdi_print("\r\n(error, no jump address)\r\n#");
        }
    }

    /// The address and size after the command letter and a space.
    fn zdi_address_and_size(&self) -> (u32, Option<u32>) {
        let text = self.zdi.text(2);
        let (address, used) = strtoul(text, 16);
        let rest = &text[used..];
        (address, (!rest.is_empty()).then(|| strtoul(rest, 16).0))
    }

    /// `X address [size]`: memory in binary blocks of 30 bytes: the count,
    /// 30 bytes (padded with 0), the checksum. The host answers each with
    /// `+` for the next, Escape to stop; anything else has it sent again.
    fn zdi_cmd_examine_binary(&mut self) {
        if self.zdi.charcnt <= 2 {
            self.zdi_print("\r\n(error, no start address)\r\n#");
            return;
        }

        let already_breaked = self.zdi_debug_breakpoint_reached();
        if !already_breaked {
            self.zdi_debug_break();
        }

        let pc = self.zdi_read_cpu(Rw::Pc);
        let (mut address, size) = self.zdi_address_and_size();
        let mut size = size.unwrap_or(u32::from(LINE_LENGTH));
        let total_size = size;

        while size > 0 {
            let chunksize = size.min(u32::from(CHUNK_SIZE)) as u8;
            let mut mem = [0u8; CHUNK_SIZE as usize];
            self.zdi_read_memory(address, &mut mem[..usize::from(chunksize)]);

            self.hal.dbg_serial_write(&[chunksize]);
            self.hal.dbg_serial_write(&mem);
            let sum = checksum(&mem[..usize::from(chunksize)]);
            self.hal.dbg_serial_write(&[sum]);

            let ch = loop {
                if let Some(b) = self.hal.dbg_serial_read(REPLY_POLL) {
                    break b;
                }
            };

            match ch {
                b'+' => {
                    size -= u32::from(chunksize);
                    address = address.wrapping_add(u32::from(chunksize));
                }
                b'-' => self.zdi_print("\r\n(error, resending)\r\n#"),
                0x1B => {
                    self.zdi_print("\r\n(error, host escapes)\r\n#");
                    break;
                }
                _ => {}
            }
        }

        self.zdi_write_cpu(Rw::Pc, pc);
        if !already_breaked {
            self.zdi_debug_continue();
        }

        self.zdi_print(&format!("\r\n({total_size} bytes transferred)\r\n#"));
    }

    /// `x address [size]`: memory as Intel HEX records.
    fn zdi_cmd_examine_intelhex(&mut self) {
        if self.zdi.charcnt <= 2 {
            self.zdi_print("\r\n(error, no start address)\r\n#");
            return;
        }

        self.zdi_print("\r\n");
        let already_breaked = self.zdi_debug_breakpoint_reached();
        if !already_breaked {
            self.zdi_debug_break();
        }

        let pc = self.zdi_read_cpu(Rw::Pc);
        let (mut address, size) = self.zdi_address_and_size();
        let mut size = size.map_or(LINE_LENGTH, |s| s as u16);

        while size > 0 {
            let chunk = size.min(LINE_LENGTH);
            let mut mem = vec![0; usize::from(chunk)];
            let last = size <= chunk;

            self.zdi_read_memory(address, &mut mem);
            self.zdi_bin_to_intel_hex(&mem, address, last);
            address = address.wrapping_add(u32::from(chunk));
            size -= chunk;
        }

        self.zdi_write_cpu(Rw::Pc, pc);
        if !already_breaked {
            self.zdi_debug_continue();
        }
    }

    fn zdi_cmd_step(&mut self) {
        if self.zdi_debug_breakpoint_reached() {
            self.zdi_debug_step();
            self.zdi_cmd_report(Report::Step);
        } else {
            self.zdi_print("\r\n#");
        }
    }

    fn zdi_cmd_store_intelhex(&mut self) {
        if self.zdi.charcnt >= 1 + 2 + 4 + 2 + 2 {
            self.zdi_intel_hex_to_bin();
        } else {
            self.zdi_print("\r\n(wrong Intel Hex format)\r\n#");
        }
    }

    /// `i`: stop the eZ80 and set it up as after a reset, ready to run
    /// from 0.
    fn zdi_cmd_initialize_ez80(&mut self) {
        self.zdi_debug_break();
        self.zdi_read_cpu(Rw::SetAdl);
        self.zdi_cpu_instruction_di();

        for (regnr, value) in [
            // GPIO.
            (PB_DDR, 0xFF),
            (PC_DDR, 0xFF),
            (PD_DDR, 0xFF),
            (PB_ALT1, 0x00),
            (PC_ALT1, 0x00),
            (PD_ALT1, 0x00),
            (PB_ALT2, 0x00),
            (PC_ALT2, 0x00),
            (PD_ALT2, 0x00),
            // Timers.
            (TMR0_CTL, 0x00),
            (TMR1_CTL, 0x00),
            (TMR2_CTL, 0x00),
            (TMR3_CTL, 0x00),
            (TMR4_CTL, 0x00),
            (TMR5_CTL, 0x00),
            // UART interrupts.
            (UART0_IER, 0x00),
            (UART1_IER, 0x00),
            // I2C, flash, SPI, RTC.
            (I2C_CTL, 0x00),
            (FLASH_IRQ, 0x00),
            (SPI_CTL, 0x04),
            (RTC_CTRL, 0x00),
            // Internal flash: enabled, 1 wait state.
            (FLASH_ADDR_U, 0x00),
            (FLASH_CTRL, 0b0010_1000),
            // Internal RAM chip select range.
            (RAM_ADDR_U, 0xBC),
            (RAM_CTL, 0b1000_0000),
            // External RAM on CS0: &040000-&0BFFFF, 1 wait state, eZ80
            // mode; CS1-3 off.
            (CS0_LBR, 0x04),
            (CS0_UBR, 0x0B),
            (CS0_BMC, 0b0000_0001),
            (CS0_CTL, 0b0000_1000),
            (CS1_CTL, 0x00),
            (CS2_CTL, 0x00),
            (CS3_CTL, 0x00),
        ] {
            self.zdi_cpu_instruction_out(regnr, value);
        }

        self.zdi_write_cpu(Rw::Sp, 0x0B_FFFF);
        self.zdi_write_cpu(Rw::Pc, 0x00_0000);
        self.zdi_cmd_report(Report::Break);
    }

    fn zdi_process_line(&mut self) {
        match self.zdi.line[0] {
            b'h' => self.zdi_cmd_help(),
            b'a' => self.zdi_cmd_mode(true),
            b'b' => self.zdi_cmd_set_breakpoint(),
            b'c' => self.zdi_cmd_continue(),
            b'd' => self.zdi_cmd_delete_breakpoint(),
            b'e' => self.zdi_cmd_execute_ez80(),
            b'j' => self.zdi_cmd_jump(),
            b'X' => self.zdi_cmd_examine_binary(),
            b'x' => self.zdi_cmd_examine_intelhex(),
            b'r' => self.zdi_cmd_report(Report::RegOnly),
            b'R' => self.zdi_reset(),
            b's' | 0 => self.zdi_cmd_step(),
            b':' => self.zdi_cmd_store_intelhex(),
            b'z' => self.zdi_cmd_mode(false),
            b'i' => self.zdi_cmd_initialize_ez80(),
            _ => self.zdi_print("\r\n(unknown command)\r\n#"),
        }
    }

    /// A byte from DBGSerial in the debugger: line editing, then the line
    /// is run on Return.
    fn zdi_process_cmd(&mut self, key: u8) {
        match key {
            0x08 => {
                self.hal.dbg_serial_write(&[key, b' ', key]);
                // As agon-vdp, on an empty line this goes to 255 (and
                // agon-vdp writes past the end of its buffer).
                self.zdi.charcnt = self.zdi.charcnt.wrapping_sub(1);
                if let Some(c) = self.zdi.line.get_mut(usize::from(self.zdi.charcnt)) {
                    *c = 0;
                }
            }
            b'q' | 0x1B => self.zdi_exit(),
            b'\r' => {
                self.zdi_process_line();
                self.zdi.line = [0; LINE_SIZE];
                self.zdi.charcnt = 0;
                self.zdi.ihexmode = false;
            }
            b'\n' => {}
            _ => {
                if key == b':' {
                    self.zdi.ihexmode = true;
                }

                // As printf's %c into a C string: NUL is not sent.
                if !self.zdi.ihexmode && key != 0 {
                    self.hal.dbg_serial_write(&[key]);
                }

                if usize::from(self.zdi.charcnt) < LINE_SIZE {
                    self.zdi.line[usize::from(self.zdi.charcnt)] = key;
                    self.zdi.charcnt += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestHal, booted_vdp};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    /// An eZ80 at the other end of ZDI: enough of one for the debugger.
    #[derive(Default)]
    struct Ez80 {
        /// AF, BC, DE, HL, IX, IY, SP, PC (`Rw` order); SP is SPL.
        cpu: [u32; 8],
        sps: u32,
        adl: bool,
        brk_ctl: u8,
        /// Breakpoint address registers (`ZDI_ADDR0_L` on).
        bp_regs: [u8; 16],
        wr_data: [u8; 3],
        rd: [u8; 3],
        /// Instruction store, IS4 to IS0.
        is: [u8; 5],
        /// Instructions run, IS0 first.
        executed: Vec<Vec<u8>>,
        memory: HashMap<u32, u8>,
        resets: u32,
        transfers: usize,
    }

    impl Ez80 {
        fn stopped(&self) -> bool {
            self.brk_ctl & 0x80 != 0
        }

        fn read(&mut self, reg: u8) -> u8 {
            match reg {
                0x00 => 0x07,
                0x01 => 0x00,
                0x02 => 0xAA,
                0x03 => u8::from(self.stopped()) << 7 | u8::from(self.adl) << 4,
                0x10..=0x12 => self.rd[usize::from(reg - 0x10)],
                0x20 => {
                    let pc = self.cpu[Rw::Pc as usize];
                    self.cpu[Rw::Pc as usize] = pc + 1;
                    self.memory.get(&pc).copied().unwrap_or(0)
                }
                _ => 0,
            }
        }

        fn write(&mut self, reg: u8, v: u8) {
            match reg {
                0x00..=0x0F => self.bp_regs[usize::from(reg)] = v,
                0x10 => self.brk_ctl = v,
                0x11 => self.resets += 1,
                0x13..=0x15 => self.wr_data[usize::from(reg - 0x13)] = v,
                0x16 => {
                    let r = usize::from(v & 0x7F);
                    let data =
                        u32::from_le_bytes([self.wr_data[0], self.wr_data[1], self.wr_data[2], 0]);

                    match (v & 0x80 != 0, r) {
                        (_, 8) => self.adl = true,
                        (_, 9) => self.adl = false,
                        (true, 6) if !self.adl => self.sps = data,
                        (true, _) => self.cpu[r] = data,
                        (false, 6) if !self.adl => {
                            self.rd = self.sps.to_le_bytes()[..3].try_into().unwrap()
                        }
                        (false, _) => self.rd = self.cpu[r].to_le_bytes()[..3].try_into().unwrap(),
                    }
                }
                0x21..=0x25 => {
                    self.is[usize::from(reg - 0x21)] = v;
                    if reg == 0x25 {
                        let ins: Vec<u8> = self.is.iter().rev().copied().collect();
                        let af = &mut self.cpu[Rw::Af as usize];
                        match (ins[0], ins[1]) {
                            (0xED, 0x5F) => *af = (*af & !0xFF) | 0x52,
                            (0xED, 0x57) => *af = (*af & !0xFF) | 0x49,
                            _ => {}
                        }

                        // Running an instruction moves the PC on.
                        self.cpu[Rw::Pc as usize] += 2;
                        self.executed.push(ins);
                    }
                }
                0x30 => {
                    let pc = self.cpu[Rw::Pc as usize];
                    self.memory.insert(pc, v);
                    self.cpu[Rw::Pc as usize] = pc + 1;
                }
                _ => {}
            }
        }

        /// One transfer: the register byte, then bytes to or from
        /// successive registers.
        fn transfer(&mut self, ops: &[ZdiOp], data: &mut [u8]) {
            self.transfers += 1;
            let mut reg = None;
            let mut reads = data.iter_mut();

            for op in ops {
                match *op {
                    ZdiOp::Start => reg = None,
                    ZdiOp::Write { value, bits: 8 } => match reg {
                        None => reg = Some(((value >> 1), value & 1 != 0)),
                        Some((r, false)) => {
                            self.write(r, value);
                            if r != 0x30 {
                                reg = Some((r + 1, false));
                            }
                        }
                        Some((_, true)) => panic!("write while reading"),
                    },
                    ZdiOp::Read => {
                        let Some((r, true)) = reg else {
                            panic!("read while writing")
                        };
                        *reads.next().expect("data for each read") = self.read(r);
                        if r != 0x20 {
                            reg = Some((r + 1, true));
                        }
                    }
                    _ => {}
                }
            }

            assert!(reads.next().is_none(), "data has a byte per read");
        }
    }

    /// A booted VDP in console mode, an eZ80 on ZDI if `ez80`.
    fn console_vdp(ez80: Option<Rc<RefCell<Ez80>>>) -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);
        if let Some(ez80) = ez80 {
            vdp.hal().zdi_peer = Some(Box::new(move |ops, data| {
                ez80.borrow_mut().transfer(ops, data)
            }));
        }

        vdp.write_vdu(&[23, 0, 0xFE, 1]);
        let hal = vdp.hal();
        hal.dbg_serial.clear();
        hal.vdp_tx.clear();

        vdp
    }

    /// Type `keys` on DBGSerial and process them.
    fn type_keys(vdp: &mut RustyVdp<TestHal>, keys: &[u8]) -> String {
        vdp.hal().dbg_serial.clear();
        vdp.hal().dbg_rx.extend(keys);

        while !vdp.hal().dbg_rx.is_empty() {
            vdp.process_next();
        }

        String::from_utf8_lossy(&vdp.hal().dbg_serial).into_owned()
    }

    fn ez80() -> Rc<RefCell<Ez80>> {
        Rc::new(RefCell::new(Ez80::default()))
    }

    #[test]
    fn strtoul_as_c() {
        assert_eq!(strtoul(b" 1234 5", 16), (0x1234, 5));
        assert_eq!(strtoul(b"0x1F", 16), (0x1F, 4));
        assert_eq!(strtoul(b"0xg", 16), (0, 1));
        assert_eq!(strtoul(b"-1", 10), (u32::MAX, 2));
        assert_eq!(strtoul(b"zz", 16), (0, 0));
        assert_eq!(strtoul(b"", 16), (0, 0));
        assert_eq!(strtoul(b"123456789", 16), (u32::MAX, 9));
    }

    #[test]
    fn console_mode_echoes_vdu_bytes() {
        let mut vdp = booted_vdp(&[]);
        vdp.hal().dbg_serial.clear();
        vdp.write_vdu(b"x");
        assert!(vdp.hal().dbg_serial.is_empty(), "not echoed when off");

        vdp.write_vdu(&[23, 0, 0xFE, 1]);
        // It was off when the command started.
        assert!(vdp.hal().dbg_serial.is_empty());

        // VDU 1's character is echoed; other arguments are not.
        vdp.write_vdu(&[b'H', b'i', 13, 10, 17, 2, 1, b'p']);
        assert_eq!(vdp.hal().dbg_serial, b"Hi\r\n\x11\x01p");

        // The printer adds nothing to it.
        vdp.hal().dbg_serial.clear();
        vdp.write_vdu(&[2, b'A', 13, 3]);
        assert_eq!(vdp.hal().dbg_serial, b"\x02A\r\x03");

        vdp.hal().dbg_serial.clear();
        vdp.write_vdu(&[23, 0, 0xFE, 0]);
        assert_eq!(vdp.hal().dbg_serial, [23]);

        vdp.hal().dbg_serial.clear();
        vdp.write_vdu(b"B");
        assert_eq!(vdp.hal().dbg_serial, b"");
    }

    #[test]
    fn printer_copies_text_and_line_control() {
        let mut vdp = booted_vdp(&[]);
        vdp.hal().dbg_serial.clear();
        vdp.write_vdu(&[2, b'A', 8, 13, 10, 17, 1, 1, b'p', 21, b'Z', 6, 3, b'n']);
        assert_eq!(vdp.hal().dbg_serial, b"A\x08\r\npZ");
    }

    #[test]
    fn console_input_is_typed_as_keys() {
        let mut vdp = console_vdp(None);
        type_keys(&mut vdp, b"a\r");
        assert_eq!(
            vdp.hal().vdp_tx,
            [0x81, 4, b'a', 0, 0, 1, 0x81, 4, b'\r', 0, 0, 1]
        );

        // Not when console mode is off.
        vdp.write_vdu(&[23, 0, 0xFE, 0]);
        vdp.hal().vdp_tx.clear();
        vdp.hal().dbg_rx.extend(b"b");
        vdp.process_next();
        assert!(vdp.hal().vdp_tx.is_empty());
        assert_eq!(vdp.hal().dbg_rx.len(), 1);
    }

    #[test]
    fn no_ez80_on_zdi() {
        let mut vdp = console_vdp(None);
        let out = type_keys(&mut vdp, b"\x1a");
        assert_eq!(
            out,
            "\r\n(invalid EZ80 response, check ZDI connection: FFFF.FF)\r\n*"
        );

        // Back to typing keys.
        type_keys(&mut vdp, b"r");
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, b'r', 0, 0, 1]);
    }

    #[test]
    fn enter_help_and_leave() {
        let cpu = ez80();
        let mut vdp = console_vdp(Some(cpu.clone()));
        assert_eq!(type_keys(&mut vdp, b"\x1a"), "\r\nZDI mode EZ80: 7.AA\r\n#");

        let help = type_keys(&mut vdp, b"h\r");
        assert!(help.starts_with("h\r\nh                              - help "));
        assert!(help.ends_with("sends command to EZ80 to be executed\r\n#"));
        assert_eq!(type_keys(&mut vdp, b"?\r"), "?\r\n(unknown command)\r\n#");

        // Backspace.
        assert_eq!(type_keys(&mut vdp, b"y\x08h\r").len(), help.len() + 4);
        assert_eq!(type_keys(&mut vdp, b"q"), "\r\n(exiting)\r\n*");

        // Keys go to MOS again; nothing went while in the debugger.
        assert!(vdp.hal().vdp_tx.is_empty());
        type_keys(&mut vdp, b"q");
        assert_eq!(vdp.hal().vdp_tx, [0x81, 4, b'q', 0, 0, 1]);
    }

    #[test]
    fn registers_report() {
        let cpu = ez80();
        {
            let mut c = cpu.borrow_mut();
            c.cpu = [
                0x12_C1_42, 0x0B_0C_0D, 0x0D_0E_0F, 0x01_02_03, 0x0A_BC_DE, 0x0F_ED_CB, 0x0B_FF_F0,
                0x04_00_10,
            ];
            c.sps = 0xFFFE;
            c.adl = true;
            c.memory
                .extend((0..8).map(|i| (0x04_0010 + i, i as u8 + 0xA0)));
        }

        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");

        let out = type_keys(&mut vdp, b"r\r");
        assert_eq!(
            out,
            "r\r\n(break control: N.....)\r\n(break control: ......)\
             \r\nA=42 BC=0B0C0D DE=0D0E0F HL=010203 IX=0ABCDE IY=0FEDCB SPL=0BFFF0\
             \r\nF=C1 PZ.VSC   STAT=..A.. PC=040010 MBASE=12  I=49 R=52 SPS=FFFE\
             \r\n(registers)\r\n#"
        );

        // A and the PC are put back; the eZ80 runs again.
        let c = cpu.borrow();
        assert_eq!(c.cpu[Rw::Af as usize], 0x12_C1_42);
        assert_eq!(c.cpu[Rw::Pc as usize], 0x04_0010);
        assert!(!c.stopped() && c.adl);
        drop(c);

        // Stopped: the bytes at the PC as well.
        let out = type_keys(&mut vdp, b"b\r");
        assert!(
            out.ends_with("STAT=Z.A.. PC=040010 MBASE=12  I=49 R=52 SPS=FFFE\r\n040010 A0 A1 A2 A3 A4 A5 A6 A7\r\n(break)\r\n#"),
            "{out}"
        );
        assert!(cpu.borrow().stopped());

        let out = type_keys(&mut vdp, b"c\r");
        assert_eq!(out, "c\r\n(break control: ......)\r\n(continue)\r\n#");
        assert_eq!(type_keys(&mut vdp, b"c\r"), "c\r\n#");
    }

    #[test]
    fn breakpoints() {
        let cpu = ez80();
        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");

        let out = type_keys(&mut vdp, b"b 4abcd\r");
        assert_eq!(
            out,
            "b 4abcd\r\n(break control: .1....)\r\n(bp1 set to 0x04ABCD)\r\n#"
        );

        let out = type_keys(&mut vdp, b"b 123 3\r");
        assert_eq!(
            out,
            "b 123 3\r\n(break control: .1.3..)\r\n(bp3 set to 0x000123)\r\n#"
        );

        assert_eq!(
            cpu.borrow().bp_regs[..12],
            [0xCD, 0xAB, 4, 0, 0, 0, 0, 0, 0x23, 1, 0, 0]
        );
        assert_eq!(cpu.borrow().brk_ctl, 0x28);

        let out = type_keys(&mut vdp, b"d 1\r");
        assert_eq!(out, "d 1\r\n(break control: ...3..)\r\n(bp1 disabled)\r\n#");

        assert_eq!(
            type_keys(&mut vdp, b"d 5\r"),
            "d 5\r\n(error, not more than 4 hw breakpoints)\r\n#"
        );
        assert_eq!(
            type_keys(&mut vdp, b"d\r"),
            "d\r\n(error, specify breakpoint)\r\n#"
        );

        assert_eq!(type_keys(&mut vdp, b"q"), "\r\n(exiting)\r\n*");

        // bp 3 is set, bp 1 free: agon-vdp only tells of bp 1.
        type_keys(&mut vdp, b"\x1ab 1\r");
        assert_eq!(
            type_keys(&mut vdp, b"q"),
            "\r\n(exiting, breakpoint active)\r\n(exiting)\r\n*"
        );
    }

    #[test]
    fn examine_memory_as_intel_hex() {
        let cpu = ez80();
        cpu.borrow_mut()
            .memory
            .extend((0..0x22).map(|i| (0x04_FFF0 + i, i as u8)));
        cpu.borrow_mut().cpu[Rw::Pc as usize] = 0x1234;

        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");

        let out = type_keys(&mut vdp, b"x 4fff0 22\r");
        assert_eq!(
            out,
            "x 4fff0 22\r\n\r\n(break control: N.....)\
             :020000040004F6\r\n\
             :20FFF000000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F01\r\n\
             :020000040005F5\r\n\
             :020010002021AD\r\n\
             :00000001FF\r\n#\
             \r\n(break control: ......)"
        );

        assert_eq!(cpu.borrow().cpu[Rw::Pc as usize], 0x1234);
        assert!(!cpu.borrow().stopped());

        assert_eq!(
            type_keys(&mut vdp, b"x\r"),
            "x\r\n(error, no start address)\r\n#"
        );
    }

    #[test]
    fn examine_memory_in_binary() {
        let cpu = ez80();
        cpu.borrow_mut()
            .memory
            .extend((0..40).map(|i| (0x100 + i, i as u8 + 1)));

        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");
        vdp.hal().dbg_serial.clear();

        // Each block is answered: resend the first, then take both.
        vdp.hal().dbg_rx.extend(b"X 100 28\r?++");
        vdp.process_next();
        while !vdp.hal().dbg_rx.is_empty() {
            vdp.process_next();
        }

        let out = vdp.hal().dbg_serial.clone();
        let first: Vec<u8> = (1..=30).collect();
        let mut block1 = vec![30];
        block1.extend(&first);
        block1.push(checksum(&first));

        let second: Vec<u8> = (31..=40).collect();
        let mut block2 = vec![10];
        block2.extend(&second);
        block2.extend([0; 20]);
        block2.push(checksum(&second));

        let mut expected = b"X 100 28\r\n(break control: N.....)".to_vec();
        expected.extend(&block1);
        expected.extend(&block1);
        expected.extend(&block2);
        expected.extend(b"\r\n(break control: ......)\r\n(40 bytes transferred)\r\n#");

        assert_eq!(
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&expected)
        );
    }

    #[test]
    fn store_intel_hex() {
        let cpu = ez80();
        cpu.borrow_mut().cpu[Rw::Pc as usize] = 0x55;
        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");

        let out = type_keys(
            &mut vdp,
            b":020000040004F6\r:0400100001020304E2\r:0400200001020304FF\r:00000001FF\r",
        );

        // Not echoed; a dot for each good record, a ! for a bad one.
        assert_eq!(
            out,
            "\r\n(break control: N.....).!\r\n(break control: ......)\r\n#"
        );

        let c = cpu.borrow();
        let stored: Vec<u8> = (0x04_0010..0x04_0014).map(|a| c.memory[&a]).collect();
        assert_eq!(stored, [1, 2, 3, 4]);
        assert!(!c.memory.contains_key(&0x04_0020));
        assert_eq!(c.cpu[Rw::Pc as usize], 0x55);
        drop(c);

        assert_eq!(
            type_keys(&mut vdp, b":0011\r"),
            "\r\n(wrong Intel Hex format)\r\n#"
        );
    }

    #[test]
    fn jump_step_and_execute() {
        let cpu = ez80();
        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");

        let out = type_keys(&mut vdp, b"j 40000\r");
        assert_eq!(
            out,
            "j 40000\r\n(break control: N.....)\r\n(jumping to 0x040000)\r\n#\r\n(break control: ......)"
        );
        assert_eq!(cpu.borrow().cpu[Rw::Pc as usize], 0x04_0000);

        // Not stopped: nothing to step.
        assert_eq!(type_keys(&mut vdp, b"s\r"), "s\r\n#");

        type_keys(&mut vdp, b"b\r");
        let out = type_keys(&mut vdp, b"\r");
        assert!(
            out.starts_with("\r\n(break control: N....S)\r\n(break control: N.....)\r\nA="),
            "{out}"
        );
        assert!(out.ends_with("\r\n(step)\r\n#"), "{out}");

        assert_eq!(
            type_keys(&mut vdp, b"j 0\r"),
            "j 0\r\n(PC set to 0x000000)\r\n#"
        );

        // A command for MOS, typed while the eZ80 runs.
        let out = type_keys(&mut vdp, b"e cat\r");
        assert_eq!(
            out,
            "e cat\r\n(break control: ......)\r\n(break control: N.....)\r\n(command send to MOS)\r\n#"
        );

        let keys: Vec<u8> = vdp.hal().vdp_tx.chunks(6).map(|p| p[2]).collect();
        assert_eq!(keys, b"cat\r\n");
        assert_eq!(vdp.hal().vdp_tx[..6], [0x81, 4, b'c', 0, 0, 1]);

        assert_eq!(type_keys(&mut vdp, b"R\r"), "R");
        assert_eq!(cpu.borrow().resets, 1);
    }

    #[test]
    fn initialize_ez80() {
        let cpu = ez80();
        let mut vdp = console_vdp(Some(cpu.clone()));
        type_keys(&mut vdp, b"\x1a");

        let out = type_keys(&mut vdp, b"i\r");
        assert!(out.ends_with("(break)\r\n#"), "{out}");

        let c = cpu.borrow();
        assert_eq!(c.cpu[Rw::Sp as usize], 0x0B_FFFF);

        // `di`, then the `ld a,n`s of the 32 `out`s (whose own
        // instructions never reach IS0: see PLATFORM-VDP-BUGS.md), then
        // the report's `ld a,r` and `ld a,i`.
        assert_eq!(c.executed.len(), 1 + 32 + 2);
        assert_eq!(c.executed[0][0], 0xF3);
        assert_eq!(c.executed[1][..2], [0x3E, 0xFF]);
    }
}
