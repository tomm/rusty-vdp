//! PS/2 on the ULP: the wire protocol in both directions on two ports (the
//! Agon's keyboard and mouse connectors), so the main CPUs only see whole
//! frames.
//!
//! Clock and data are open collector: the ULP pulls a line low by enabling
//! its RTC GPIO output (whose level is left at 0) and lets it float high by
//! disabling it. Lines are read through `RTC_GPIO_IN`.
//!
//! The ULP does one thing at a time, so while it receives a frame from, or
//! sends one to, a port it inhibits the other port (holds its clock low),
//! as FabGL does: a device inhibited before it has sent a whole frame sends
//! it again later (PS/2), so nothing is lost or garbled.
//!
//! Each port has a mailbox in RTC slow memory ([`mailbox`]), in 32-bit
//! words from its start (the CPU sees word `n` at `0x5000_0000 + 4 * n`;
//! the ULP uses the low 16 bits):
//!
//! | word | written by | meaning |
//! |---|---|---|
//! | `rx_head` | ULP | next free entry in the receive ring |
//! | `rx_tail` | CPU | next entry the CPU will read; the ring is full when `rx_head + 1 == rx_tail` |
//! | `rx_overrun` | ULP | count of frames dropped because the ring was full |
//! | `rx_ring`.. | ULP | received frames: bit 0 start, 1-8 data, 9 parity, 10 stop |
//! | `tx_frame` | CPU | frame to send: bits 0-7 data, 8 parity, 9 stop (see [`tx_frame`]) |
//! | `tx_req` | both | CPU sets 1 to send `tx_frame`; ULP clears it when done |
//! | `tx_status` | ULP | [`TX_OK`] or [`TX_FAILED`] (no clock from the device) |
//!
//! Received frames are passed on unchecked; [`rx_frame_byte`] validates
//! them. The CPU polls the rings, so no interrupt is needed. A device is
//! only held off while the other port is busy: a full ring drops the frame
//! and counts it in `rx_overrun`, so the CPU can tell bytes were lost.
//! The two mailboxes are separate, so each port can be driven by a
//! different thread.

use crate::{AluOp, Asm, Cond, Operand, R, StageCond};

/// Where the program is loaded, in words.
pub const PROGRAM_START: usize = 0;
/// First mailbox word; the program must end before it.
pub const MAILBOX_START: usize = 256;
/// Entries in each receive ring (a power of two); it holds one fewer.
pub const RX_RING_LEN: usize = 64;
/// Words of each port's mailbox.
const MAILBOX_WORDS: usize = 6 + RX_RING_LEN;
/// Ports: 0 is the Agon's keyboard connector, 1 its mouse connector.
pub const PORTS: usize = 2;
/// Words of RTC slow memory used, program and mailboxes.
pub const MEMORY_WORDS: usize = MAILBOX_START + PORTS * MAILBOX_WORDS;

pub const TX_OK: u16 = 1;
pub const TX_FAILED: u16 = 2;

/// Word addresses of a port's mailbox (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mailbox {
    pub tx_req: usize,
    pub tx_frame: usize,
    pub tx_status: usize,
    pub rx_head: usize,
    pub rx_tail: usize,
    pub rx_overrun: usize,
    pub rx_ring: usize,
}

/// The mailbox of `port` (0 or 1).
pub const fn mailbox(port: usize) -> Mailbox {
    let base = MAILBOX_START + port * MAILBOX_WORDS;
    Mailbox {
        tx_req: base,
        tx_frame: base + 1,
        tx_status: base + 2,
        rx_head: base + 3,
        rx_tail: base + 4,
        rx_overrun: base + 5,
        rx_ring: base + 6,
    }
}

/// RTC IO registers.
const RTC_GPIO_ENABLE_W1TS: u32 = 0x3FF4_8410;
const RTC_GPIO_ENABLE_W1TC: u32 = 0x3FF4_8414;
const RTC_GPIO_IN: u32 = 0x3FF4_8424;
/// RTC GPIO bits start at bit 14 of those registers.
const RTC_GPIO_SHIFT: u8 = 14;

/// The RTC GPIO channel of an ESP32 GPIO, if it has one.
pub fn rtc_channel(gpio: u8) -> Option<u8> {
    const CHANNELS: [u8; 18] = [
        36, 37, 38, 39, 34, 35, 25, 26, 33, 32, 4, 0, 2, 15, 13, 12, 14, 27,
    ];
    CHANNELS.iter().position(|&g| g == gpio).map(|c| c as u8)
}

/// Iterations of a wait loop before giving up: about 3us each, so about
/// 0.75ms, far longer than a PS/2 clock phase (30-50us).
const EDGE_TIMEOUT: u8 = 250;
/// For the device to start clocking after a request to send: up to 15ms
/// by the PS/2 spec, so allow about 25ms: iterations of about 9us, a
/// [`START_POLL`] wait plus the loop's instructions. The clock must be
/// sampled far more often than its low phase (30-50us) is long, or the
/// first edge can be missed and every bit sent a clock late.
const START_TIMEOUT: u16 = 2700;
/// ULP cycles (8MHz) waited per iteration of the start-clock wait: 5us.
const START_POLL: u16 = 40;
/// ULP cycles (8MHz) waited after releasing an inhibited clock before
/// looking at it again, so its pull-up has raised it: 10us.
const RELEASE_SETTLE: u16 = 80;

/// The program, for ports with clock and data on `ports[n]` = `(clk_gpio,
/// dat_gpio)` (all RTC GPIOs). `None` if one is not an RTC GPIO.
pub fn program(ports: [(u8, u8); PORTS]) -> Option<Vec<u32>> {
    let mut pins = [(0, 0); PORTS];
    for (pin, &(clk, dat)) in pins.iter_mut().zip(&ports) {
        *pin = (
            RTC_GPIO_SHIFT + rtc_channel(clk)?,
            RTC_GPIO_SHIFT + rtc_channel(dat)?,
        );
    }

    let mut a = Asm::new();
    a.label("entry").movi(R::R3, 0); // R3 = 0: base for mailbox access.

    for &(clk, dat) in &pins {
        release(&mut a, clk);
        release(&mut a, dat);
    }

    // Idle: send if asked, else wait for a device to start a frame. Kept
    // short: it must notice a start bit within the clock's low phase.
    a.label("idle");
    for p in 0..PORTS {
        a.ld(R::R0, R::R3, mailbox(p).tx_req as u16)
            .jumpr(format!("go_tx{p}"), 1, Cond::Ge);
    }

    for (p, &(clk, _)) in pins.iter().enumerate() {
        read(&mut a, clk);
        a.jumpr(format!("go_rx{p}"), 1, Cond::Lt);
    }

    a.jump("idle");

    // Trampolines: the port code is beyond a relative jump's reach.
    for p in 0..PORTS {
        a.label(format!("go_tx{p}")).jump(format!("tx{p}"));
        a.label(format!("go_rx{p}")).jump(format!("rx{p}"));
    }

    for p in 0..PORTS {
        port_code(&mut a, p, pins[p], pins[1 - p].0);
    }

    let words = a.assemble().expect("PS/2 ULP program");
    assert!(words.len() <= MAILBOX_START, "PS/2 ULP program too long");
    Some(words)
}

fn pull_low(a: &mut Asm, bit: u8) {
    a.reg_wr(RTC_GPIO_ENABLE_W1TS, bit, bit, 1);
}

fn release(a: &mut Asm, bit: u8) {
    a.reg_wr(RTC_GPIO_ENABLE_W1TC, bit, bit, 1);
}

/// R0 = line level.
fn read(a: &mut Asm, bit: u8) {
    a.reg_rd(RTC_GPIO_IN, bit, bit);
}

/// Loop at `label` until the clock (`clk`) is at `level`, then go to
/// `next`; on timeout go to `fail`.
fn wait_clock(a: &mut Asm, clk: u8, label: &str, level: bool, next: &str, fail: &str) {
    a.stage_rst().label(label);
    read(a, clk);
    a.jumpr(next, 1, if level { Cond::Ge } else { Cond::Lt })
        .stage_inc(1)
        .jumps(fail, EDGE_TIMEOUT, StageCond::Ge)
        .jump(label);
}

/// Receiving from and sending to port `p`, whose clock and data are bits
/// `(clk, dat)` of the RTC GPIO registers; `other_clk` is the other
/// port's clock, held low meanwhile.
fn port_code(a: &mut Asm, p: usize, (clk, dat): (u8, u8), other_clk: u8) {
    use AluOp::*;
    use R::*;
    let mb = mailbox(p);
    let l = |name: &str| format!("{name}{p}");

    // Receive: the clock fell for the start bit. Sample data while the
    // clock is low, 11 bits, LSB (start bit) first into R1.
    a.label(l("rx"));
    pull_low(a, other_clk);
    a.movi(R1, 0).movi(R2, 0);

    a.label(l("rx_bit"));
    read(a, dat);
    a.alu(Lsh, R0, R0, Operand::Reg(R2))
        .alu(Or, R1, R1, Operand::Reg(R0))
        .alu(Add, R2, R2, Operand::Imm(1));

    wait_clock(a, clk, &l("rx_wait_high"), true, &l("rx_high"), &l("end"));

    a.label(l("rx_high"))
        .mov(R0, R2)
        .jumpr(l("rx_done"), 11, Cond::Ge);

    wait_clock(a, clk, &l("rx_wait_low"), false, &l("rx_bit"), &l("end"));

    // Append R1 to the ring, unless it is full.
    a.label(l("rx_done"))
        .ld(R0, R3, mb.rx_head as u16)
        .alu(Add, R0, R0, Operand::Imm(1))
        .alu(And, R2, R0, Operand::Imm(RX_RING_LEN as u16 - 1)) // R2 = next head
        .ld(R0, R3, mb.rx_tail as u16)
        .alu(Sub, R0, R0, Operand::Reg(R2))
        .jumpr(l("rx_overrun"), 1, Cond::Lt) // tail == next head: full
        .ld(R0, R3, mb.rx_head as u16)
        .st(R1, R0, mb.rx_ring as u16)
        .st(R2, R3, mb.rx_head as u16)
        .jump(l("end"));

    a.label(l("rx_overrun"))
        .ld(R0, R3, mb.rx_overrun as u16)
        .alu(Add, R0, R0, Operand::Imm(1))
        .st(R0, R3, mb.rx_overrun as u16)
        .jump(l("end"));

    // Send tx_frame: inhibit (clock low >100us), request (data low), then
    // the device clocks the bits in: set each while the clock is low.
    a.label(l("tx")).ld(R1, R3, mb.tx_frame as u16);
    pull_low(a, other_clk);
    pull_low(a, clk);
    a.wait(1000); // 125us
    pull_low(a, dat);
    a.wait(40);
    release(a, clk);

    // The clock rises slowly once released (on the Agon Light 2, through
    // its level shifters): wait until it is high, or that rise would be
    // taken for the device's first clock and every bit sent a clock early.
    wait_clock(
        a,
        clk,
        &l("tx_wait_release"),
        true,
        &l("tx_released"),
        &l("tx_fail"),
    );

    // Wait for the first clock, counting iterations in R2.
    a.label(l("tx_released"))
        .movi(R2, 0)
        .label(l("tx_wait_start"));
    read(a, clk);
    a.jumpr(l("tx_start"), 1, Cond::Lt)
        .wait(START_POLL)
        .alu(Add, R2, R2, Operand::Imm(1))
        .mov(R0, R2)
        .jumpr(l("tx_fail"), START_TIMEOUT, Cond::Ge)
        .jump(l("tx_wait_start"));

    a.label(l("tx_start")).movi(R2, 0); // R2: bit number from here

    a.label(l("tx_bit"))
        .alu(Rsh, R0, R1, Operand::Reg(R2))
        .alu(And, R0, R0, Operand::Imm(1))
        .jumpr(l("tx_one"), 1, Cond::Ge);

    pull_low(a, dat);
    a.jump(l("tx_next")).label(l("tx_one"));
    release(a, dat);

    a.label(l("tx_next")).alu(Add, R2, R2, Operand::Imm(1));
    wait_clock(
        a,
        clk,
        &l("tx_wait_high"),
        true,
        &l("tx_high"),
        &l("tx_fail"),
    );

    // Data bits, parity and stop (released) sent: then the device's ack.
    a.label(l("tx_high"))
        .mov(R0, R2)
        .jumpr(l("tx_ack"), 10, Cond::Ge);

    wait_clock(
        a,
        clk,
        &l("tx_wait_low"),
        false,
        &l("tx_bit"),
        &l("tx_fail"),
    );

    a.label(l("tx_ack"));
    wait_clock(
        a,
        clk,
        &l("tx_ack_low"),
        false,
        &l("tx_ack_seen"),
        &l("tx_fail"),
    );

    a.label(l("tx_ack_seen"));
    wait_clock(a, clk, &l("tx_ack_high"), true, &l("tx_ok"), &l("tx_fail"));

    a.label(l("tx_ok")).movi(R0, TX_OK).jump(l("tx_end"));

    a.label(l("tx_fail"));
    release(a, clk);
    release(a, dat);
    a.movi(R0, TX_FAILED);

    a.label(l("tx_end"))
        .st(R0, R3, mb.tx_status as u16)
        .movi(R0, 0)
        .st(R0, R3, mb.tx_req as u16);

    // Done with this port: let the other one talk again.
    a.label(l("end"));
    release(a, other_clk);
    a.wait(RELEASE_SETTLE).jump("idle");
}

fn odd_parity(b: u8) -> bool {
    b.count_ones() % 2 == 0
}

/// The `tx_frame` word for sending `byte`.
pub fn tx_frame(byte: u8) -> u16 {
    u16::from(byte) | u16::from(odd_parity(byte)) << 8 | 1 << 9
}

/// The byte in a received frame, if its start, stop and parity bits are
/// right.
pub fn rx_frame_byte(frame: u16) -> Option<u8> {
    let byte = (frame >> 1) as u8;
    let ok = frame & 1 == 0 && frame & 1 << 10 != 0 && (frame >> 9 & 1 != 0) == odd_parity(byte);
    ok.then_some(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Agon's connectors: keyboard clock GPIO33, data GPIO32; mouse
    /// clock GPIO26, data GPIO27.
    const AGON: [(u8, u8); 2] = [(33, 32), (26, 27)];

    #[test]
    fn program_fits_and_uses_agon_pins() {
        let p = program(AGON).unwrap();
        assert!(p.len() < MAILBOX_START);

        assert_eq!(rtc_channel(33), Some(8));
        assert_eq!(rtc_channel(32), Some(9));
        assert_eq!(rtc_channel(26), Some(7));
        assert_eq!(rtc_channel(27), Some(17));
        assert_eq!(program([(21, 32), (26, 27)]), None);
    }

    #[test]
    fn mailboxes_are_separate_and_reserved() {
        let (a, b) = (mailbox(0), mailbox(1));
        assert_eq!(a.tx_req, MAILBOX_START);
        assert!(a.rx_ring + RX_RING_LEN <= b.tx_req);
        assert_eq!(b.rx_ring + RX_RING_LEN, MEMORY_WORDS);

        // CONFIG_ULP_COPROC_RESERVE_MEM in agon-hal's sdkconfig.defaults.
        assert!(MEMORY_WORDS * 4 <= 2048);
    }

    #[test]
    fn frames() {
        // Odd parity: the parity bit makes the count of ones odd.
        assert_eq!(tx_frame(0x1C), 0x1C | 1 << 9); // 3 ones: parity 0
        assert_eq!(tx_frame(0xED), 0xED | 1 << 8 | 1 << 9); // 6 ones: parity 1

        let rx = |b: u8, parity: bool| u16::from(b) << 1 | u16::from(parity) << 9 | 1 << 10;

        assert_eq!(rx_frame_byte(rx(0x1C, false)), Some(0x1C));
        assert_eq!(rx_frame_byte(rx(0x1C, true)), None);
        assert_eq!(rx_frame_byte(rx(0xFA, true)), Some(0xFA));

        assert_eq!(rx_frame_byte(rx(0x1C, false) | 1), None); // bad start
        assert_eq!(rx_frame_byte(rx(0x1C, false) & !(1 << 10)), None); // bad stop
    }
}
