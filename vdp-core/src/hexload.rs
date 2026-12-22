//! Hexload (`VDU 23, 28`), as agon-vdp's `hexload.h`: Intel HEX records
//! arrive over DBGSerial and are passed on to MOS's hexload client in
//! keycode packets, which it writes to memory and acknowledges.
//!
//! The VDP prints its progress on screen. In the extended format (started
//! by an `&FF` record) each line ends in a CRC-16, which the VDP answers
//! over DBGSerial with its own: the sender resends the line if they
//! differ. At the end it sends the CRC-32 of all the data.

use std::num::Wrapping;
use std::time::Duration;

use crate::crc::{Crc16, Crc32};
use crate::keyboard::Input;
use crate::protocol::{COMMS_TIMEOUT, PACKET_KEYCODE};
use crate::{Hal, RustyVdp};

/// Where data goes without an address record (agon-vdp's
/// `DEF_LOAD_ADDRESS`): below is ROM.
const DEF_LOAD_ADDRESS: u32 = 0x04_0000;
const DEF_U_BYTE: u8 = (DEF_LOAD_ADDRESS >> 16) as u8;

/// How long to wait for each DBGSerial byte before reading it as 0
/// (agon-vdp's `OVERRUNTIMEOUT`).
const OVERRUN_TIMEOUT: Duration = Duration::from_millis(5);

/// DBGSerial's baud rate, as printed (agon-vdp's `SERIALBAUDRATE`).
pub(crate) const DBG_SERIAL_BAUD_RATE: u32 = 115_200;

/// The CRC-16 polynomial of each line in the extended format.
const LINE_CRC_POLY: u16 = 0x8005;

const RECORD_DATA: u8 = 0;
const RECORD_EOF: u8 = 1;
/// Extended segment address.
const RECORD_SEGMENT: u8 = 2;
/// Extended linear address.
const RECORD_LINEAR: u8 = 4;
const RECORD_EXTENDED_MODE: u8 = 0xFF;

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 28 [, n]`: hexload when no `n` follows; `n` = 1 and 2
    /// are YMODEM receive and send.
    pub(crate) fn vdu_sys_hexload(&mut self) {
        match self.read_byte_t() {
            None => self.hexload(),
            Some(1) => self.ymodem_receive(),
            Some(2) => self.ymodem_send(),
            Some(_) => {}
        }
    }

    /// Receive Intel HEX records from DBGSerial until the end-of-file
    /// record, or Escape is pressed.
    pub(crate) fn hexload(&mut self) {
        self.hide_cursor();
        Hexload {
            vdp: self,
            aborted: false,
            line_crc: Crc16::new(LINE_CRC_POLY),
        }
        .run();
    }

    /// A byte from MOS, waiting as long as it takes (agon-vdp's
    /// `readByte_b`). Key events arriving meanwhile are queued.
    pub(crate) fn read_byte_b(&mut self) -> u8 {
        // Under test, MOS never answering is a failure, not a hang.
        #[cfg(test)]
        let mut tries = 0;

        loop {
            #[cfg(test)]
            {
                tries += 1;
                assert!(tries < 100, "MOS never answered");
            }

            if let Some(b) = self.read_serial(COMMS_TIMEOUT) {
                return b;
            }
        }
    }

    /// Send `b` to MOS in a keycode packet, then, if `wait_ack`, wait for
    /// MOS to answer with a byte.
    pub(crate) fn send_keycode_byte(&mut self, b: u8, wait_ack: bool) {
        self.send_packet(PACKET_KEYCODE, &[b, 0]);
        if wait_ack {
            self.read_byte_b();
        }
    }

    /// Print `s` on screen, as agon-vdp's `printFmt`.
    pub(crate) fn print_vdu(&mut self, s: &str) {
        self.print_vdu_bytes(s.as_bytes());
    }

    /// Print `bytes` on screen, as VDU characters (and commands).
    pub(crate) fn print_vdu_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.vdu_peek(b, false);
        }
    }

    /// Take the next key event (or mouse report, ignored) waiting, if
    /// any: whether it was Escape going down. Keys are consumed, as
    /// agon-vdp's hexload takes them from the keyboard's queue.
    pub(crate) fn escape_pressed(&mut self) -> bool {
        let input = match self.pending_input.pop_front() {
            Some(input) => Some(input),
            None => self.hal.read_user_input(Duration::ZERO),
        };

        let Some(Input::Key(ev)) = input else {
            return false;
        };

        self.keyboard
            .decode(ev)
            .iter()
            .any(|item| item.down && item.ascii == 0x1B)
    }
}

/// One hexload session.
struct Hexload<'a, H: Hal> {
    vdp: &'a mut RustyVdp<H>,
    /// Escape was pressed.
    aborted: bool,
    /// The CRC of the line so far, of the characters received.
    line_crc: Crc16,
}

impl<H: Hal> Hexload<'_, H> {
    fn run(&mut self) {
        let mut segment_address: u32 = 0;
        let mut u = DEF_U_BYTE;
        let mut error_count = Wrapping(0u16);
        let mut done = false;
        let mut print_default_address = true;
        let mut segment_mode = false;
        let mut no_start_record = false;
        let mut rom_area = false;
        let mut crc32 = Crc32::new();
        let mut crc32_tmp = Crc32::new();
        let mut crc32_target = 0;
        let mut extended_format = false;
        let mut retransmit = false;

        self.print(&format!(
            "Receiving Intel HEX records - VDP:{DBG_SERIAL_BAUD_RATE} 8N1\r\n\r\n"
        ));

        while !done {
            self.line_crc.restart();
            self.consume_hex_marker();
            self.line_crc.add(b':');
            if self.aborted {
                self.print("\r\nAborted\r\n");
                self.vdp.send_keycode_byte(0, true); // Release the caller.
                return;
            }

            let byte_count = self.byte(true);
            let mut h = self.byte(true);
            let mut l = self.byte(true);
            let record_type = self.byte(true);

            let mut line_sum =
                Wrapping(byte_count) + Wrapping(h) + Wrapping(l) + Wrapping(record_type);
            if segment_mode {
                let address = segment_address.wrapping_add(u32::from(h) << 8 | u32::from(l));
                [u, h, l] = [(address >> 16) as u8, (address >> 8) as u8, address as u8];
            }

            // What MOS's checksum is to cancel out, for a data record.
            let mut ez80_sum =
                Wrapping(1u8) + Wrapping(u) + Wrapping(h) + Wrapping(l) + Wrapping(byte_count);

            match record_type {
                RECORD_DATA => {
                    if print_default_address {
                        self.print(&format!("\r\nAddress 0x{DEF_U_BYTE:02x}0000 (default)\r\n"));
                        print_default_address = false;
                        no_start_record = true;
                    }

                    // Start of a data package, its full address and length.
                    for b in [1, u, h, l, byte_count] {
                        self.vdp.send_keycode_byte(b, true);
                    }

                    for _ in 0..byte_count {
                        let data = self.byte(true);
                        crc32_tmp.add(data);
                        self.vdp.send_keycode_byte(data, false);
                        line_sum += Wrapping(data);
                        ez80_sum += Wrapping(data);
                    }

                    // MOS answers with the two's complement of the sum of
                    // what it received, and the line ends in its own.
                    ez80_sum += Wrapping(self.vdp.read_byte_b());
                    line_sum += Wrapping(self.byte(true));

                    if line_sum.0 != 0 || ez80_sum.0 != 0 {
                        error_count += Wrapping(1);
                    }

                    if u >= DEF_U_BYTE {
                        self.echo_checksum(line_sum.0, ez80_sum.0, retransmit);
                    } else {
                        self.print("!");
                    }
                }

                RECORD_SEGMENT => {
                    print_default_address = false;
                    segment_mode = true;
                    let hi = self.byte(true);
                    let lo = self.byte(true);
                    let checksum = self.byte(true);

                    line_sum += Wrapping(hi);
                    line_sum += Wrapping(lo);
                    line_sum += Wrapping(checksum);

                    segment_address = (u32::from(hi) << 8 | u32::from(lo)) << 4;
                    if line_sum.0 != 0 {
                        error_count += Wrapping(1);
                    }

                    // Only this line's checksum: nothing went to MOS.
                    self.echo_checksum(line_sum.0, 0, retransmit);

                    if no_start_record {
                        self.print(&format!("\r\nSegment address 0x{segment_address:06X}"));
                        segment_address += DEF_LOAD_ADDRESS;
                        self.print(&format!(" - effective 0x{segment_address:06X}\r\n"));
                    } else {
                        self.print(&format!("\r\nAddress 0x{segment_address:06X}\r\n"));
                    }

                    if segment_address < DEF_LOAD_ADDRESS {
                        self.print("ERROR: Address in ROM area\r\n");
                        rom_area = true;
                    }

                    ez80_sum.0 = 0;
                }
                RECORD_EOF => {
                    self.byte(true);
                    self.vdp.send_keycode_byte(0, true); // End of transmission.
                    done = true;
                    ez80_sum.0 = 0;
                }

                RECORD_LINEAR => {
                    // Only the U byte, for the following data records:
                    // the top byte of the 32-bit address is ignored.
                    print_default_address = false;
                    segment_mode = false;
                    line_sum += Wrapping(self.byte(true));
                    u = self.byte(true);
                    line_sum += Wrapping(u);
                    line_sum += Wrapping(self.byte(true));

                    if line_sum.0 != 0 {
                        error_count += Wrapping(1);
                    }

                    self.echo_checksum(line_sum.0, 0, retransmit);
                    if u >= DEF_U_BYTE {
                        self.print(&format!("\r\nAddress 0x{u:02X}0000\r\n"));
                    } else {
                        self.print(&format!("\r\nERROR: Address 0x{u:02X}0000 in ROM area\r\n"));
                        rom_area = true;
                    }

                    ez80_sum.0 = 0;
                }
                RECORD_EXTENDED_MODE => {
                    ez80_sum.0 = 0;
                    self.byte(true);

                    if self.byte(true) == 0 {
                        extended_format = true;
                        crc32_target = self.uint32(true);
                        self.byte(true);
                        self.print("Extended mode\r\n");
                    }
                }

                // Other (non-I32HEX) records are skipped.
                _ => {}
            }

            if extended_format {
                let received_crc = self.uint16(false);
                if ez80_sum.0 != 0 {
                    // Even when the CRCs match, MOS may have had a
                    // single-bit error: make the sender resend the line.
                    retransmit = true;
                    crc32_tmp = crc32;
                    self.line_crc.add(1);
                } else if received_crc == self.line_crc.calc() {
                    retransmit = false;
                    crc32 = crc32_tmp;
                } else {
                    retransmit = true;
                    crc32_tmp = crc32;
                }

                let crc = self.line_crc.calc();
                self.vdp.hal.dbg_serial_write(&crc.to_le_bytes());
            }
        }

        if extended_format {
            let crc = crc32.calc();
            self.vdp.hal.dbg_serial_write(&crc.to_le_bytes());
            if crc == crc32_target {
                self.print(&format!("\r\n\r\nCRC32 OK (0x{crc:08X})\r\n"));
            } else {
                self.print("\r\n\r\nCRC32 ERROR");
            }
        } else {
            self.print("\r\n\r\nOK\r\n");
            if error_count.0 != 0 {
                self.print(&format!("\r\n{} error(s)\r\n", error_count.0));
            }
        }

        if rom_area {
            self.print("\r\nHEX data overlapping ROM area, transfer unsuccessful\r\nERROR\r\n");
        }

        self.print("VDP done\r\n");
    }

    fn print(&mut self, s: &str) {
        self.vdp.print_vdu(s);
    }

    /// Show how a line went: `R` if it was resent, `*` if MOS's checksum
    /// was wrong, then `X` if the line's checksum was wrong, else `.`.
    fn echo_checksum(&mut self, line_sum: u8, ez80_sum: u8, retransmit: bool) {
        if retransmit {
            self.print("R");
        }

        if ez80_sum != 0 {
            self.print("*");
        }

        self.print(if line_sum != 0 { "X" } else { "." });
    }

    /// A byte from DBGSerial, or 0 if none arrives in time or Escape is
    /// pressed (agon-vdp's `serialRx_t`).
    fn rx(&mut self) -> u8 {
        if self.vdp.escape_pressed() {
            self.aborted = true;
            return 0;
        }

        self.vdp.hal.dbg_serial_read(OVERRUN_TIMEOUT).unwrap_or(0)
    }

    /// Skip to the `:` starting the next record, or until aborted.
    fn consume_hex_marker(&mut self) {
        while self.rx() != b':' {
            if self.aborted {
                return;
            }
        }
    }

    /// A hex digit, added to the line's CRC if `add_crc`. Anything else
    /// gives a wrong value, for the checksum to catch.
    fn nibble(&mut self, add_crc: bool) -> u8 {
        let input = self.rx().to_ascii_uppercase();
        if add_crc {
            self.line_crc.add(input);
        }

        if input.is_ascii_digit() {
            input - b'0'
        } else {
            input.wrapping_sub(b'A').wrapping_add(10)
        }
    }

    /// A byte as two hex digits.
    fn byte(&mut self, add_crc: bool) -> u8 {
        let hi = self.nibble(add_crc) << 4;
        hi | self.nibble(add_crc)
    }

    /// Big-endian, as two bytes.
    fn uint16(&mut self, add_crc: bool) -> u16 {
        let hi = self.byte(add_crc);
        u16::from_be_bytes([hi, self.byte(add_crc)])
    }

    /// Big-endian, as two 16-bit values.
    fn uint32(&mut self, add_crc: bool) -> u32 {
        let hi = self.uint16(add_crc);
        u32::from(hi) << 16 | u32::from(self.uint16(add_crc))
    }
}

#[cfg(test)]
mod tests {
    use crate::RustyVdp;
    use crate::crc::{Crc16, Crc32};
    use crate::keyboard::KeyEvent;
    use crate::tests::{TestHal, booted_vdp, text};

    /// A booted VDP with `hex` waiting on DBGSerial and MOS's answers
    /// (`acks`) to come once hexload starts reading it.
    fn vdp_with_hex(hex: &str, acks: &[u8]) -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);

        let hal = vdp.hal();
        hal.vdp_tx.clear();
        hal.dbg_serial.clear();
        hal.dbg_rx.extend(hex.bytes());
        hal.vdp_rx_later.extend(acks);

        vdp
    }

    /// The keycode packets sent to MOS: the byte in each.
    fn sent(vdp: &mut RustyVdp<TestHal>) -> Vec<u8> {
        let tx = &vdp.hal().vdp_tx;
        assert!(tx.len().is_multiple_of(4), "{tx:?}");

        tx.chunks(4)
            .map(|p| {
                assert_eq!((p[0], p[1], p[3]), (0x81, 2, 0), "{tx:?}");
                p[2]
            })
            .collect()
    }

    fn screen(vdp: &mut RustyVdp<TestHal>) -> String {
        text(vdp).join("\n")
    }

    /// `line` with the CRC-16 of the extended format appended.
    fn with_crc(line: &str) -> String {
        let mut crc = Crc16::new(0x8005);
        line.bytes().for_each(|b| crc.add(b));
        format!("{line}{:04X}\r\n", crc.calc())
    }

    /// MOS's checksum of a data package.
    fn ez80_checksum(bytes: &[u8]) -> u8 {
        bytes
            .iter()
            .fold(0u8, |a, &b| a.wrapping_add(b))
            .wrapping_neg()
    }

    #[test]
    fn data_records_go_to_mos_at_the_default_address() {
        let ack = ez80_checksum(&[1, 4, 0, 0, 4, 1, 2, 3, 4]);
        let mut vdp = vdp_with_hex(
            "junk:0400000001020304F2\r\n:00000001FF\r\n",
            &[0, 0, 0, 0, 0, ack, 0],
        );
        vdp.write_vdu(&[23, 28]);
        assert_eq!(sent(&mut vdp), [1, 4, 0, 0, 4, 1, 2, 3, 4, 0]);

        let screen = screen(&mut vdp);
        assert!(screen.contains("Address 0x040000 (default)"), "{screen}");
        assert!(screen.contains("\n.\n"), "{screen}");
        assert!(screen.contains("OK\nVDP done"), "{screen}");

        assert!(vdp.hal().vdp_rx.is_empty());
        // Without the extended format, nothing goes back over DBGSerial.
        assert!(vdp.hal().dbg_serial.is_empty());
    }

    #[test]
    fn checksum_errors_are_shown_and_counted() {
        // A wrong line checksum, and MOS answering wrongly.
        let mut vdp = vdp_with_hex(
            ":0100000001FF\r\n:00000001FF\r\n",
            &[0, 0, 0, 0, 0, 0x55, 0],
        );
        vdp.write_vdu(&[23, 28]);

        let screen = screen(&mut vdp);
        assert!(screen.contains("*X"), "{screen}");
        assert!(screen.contains("1 error(s)"), "{screen}");
    }

    #[test]
    fn linear_and_segment_addresses() {
        // Linear address &05xxxx, then segment &5000 (address &50000 + l).
        let a1 = ez80_checksum(&[1, 5, 0x12, 0x34, 1, 0xAA]);
        let a2 = ez80_checksum(&[1, 5, 0x00, 0x10, 1, 0xBB]);
        let hex = ":020000040005F5\n:01123400AA0F\n:020000025000AC\n:01001000BB34\n:00000001FF\n";
        let mut vdp = vdp_with_hex(hex, &[0, 0, 0, 0, 0, a1, 0, 0, 0, 0, 0, a2, 0]);
        vdp.write_vdu(&[23, 28]);

        assert_eq!(
            sent(&mut vdp),
            [1, 5, 0x12, 0x34, 1, 0xAA, 1, 5, 0x00, 0x10, 1, 0xBB, 0]
        );

        let screen = screen(&mut vdp);
        assert!(screen.contains("Address 0x050000"), "{screen}");
        assert!(screen.contains("Address 0x050000\n.."), "{screen}");
        assert!(!screen.contains("error"), "{screen}");
    }

    #[test]
    fn rom_addresses_are_refused() {
        let hex = ":020000040003F7\n:00000001FF\n";
        let mut vdp = vdp_with_hex(hex, &[0]);
        vdp.write_vdu(&[23, 28]);

        let screen = screen(&mut vdp);
        assert!(
            screen.contains("ERROR: Address 0x030000 in ROM"),
            "{screen}"
        );
        assert!(screen.contains("overlapping ROM area"), "{screen}");
    }

    #[test]
    fn extended_format_answers_crcs_and_retransmits() {
        let mut crc32 = Crc32::new();
        [1, 2].iter().for_each(|&b| crc32.add(b));
        let crc32 = crc32.calc();

        let ext = format!(":000000FF0000{crc32:08X}00");
        let data = ":020000000102FB";
        let mut hex = with_crc(&ext);

        // The data line arrives with a bad CRC, so is sent again.
        hex += &format!("{data}0000\r\n");
        hex += &with_crc(data);
        hex += &with_crc(":00000001FF");

        let ack = ez80_checksum(&[1, 4, 0, 0, 2, 1, 2]);
        let mut acks = vec![0, 0, 0, 0, 0, ack];
        acks.extend_from_within(..);
        acks.push(0);

        let mut vdp = vdp_with_hex(&hex, &acks);
        vdp.write_vdu(&[23, 28]);

        // The VDP's CRC of each line, then the CRC-32 of the data.
        let line_crc = |line: &str| {
            let mut c = Crc16::new(0x8005);
            line.bytes().for_each(|b| c.add(b));
            c.calc().to_le_bytes()
        };
        let mut expected = Vec::new();
        expected.extend(line_crc(&ext));
        expected.extend(line_crc(data));
        expected.extend(line_crc(data));
        expected.extend(line_crc(":00000001FF"));
        expected.extend(crc32.to_le_bytes());
        assert_eq!(vdp.hal().dbg_serial, expected);

        let screen = screen(&mut vdp);
        assert!(screen.contains("Extended mode"), "{screen}");
        assert!(screen.contains(".R."), "{screen}");
        assert!(
            screen.contains(&format!("CRC32 OK (0x{crc32:08X})")),
            "{screen}"
        );
    }

    #[test]
    fn other_subcommands_do_nothing() {
        let mut vdp = booted_vdp(&[]);
        vdp.hal().vdp_tx.clear();

        vdp.write_vdu(&[23, 28, 3, 23, 28, 0]);
        assert!(vdp.hal().vdp_tx.is_empty());
    }

    #[test]
    fn escape_aborts_and_releases_mos() {
        let mut vdp = booted_vdp(&[]);
        let hal = vdp.hal();
        hal.vdp_tx.clear();

        hal.keys.push_back(KeyEvent::down(0x76));
        hal.vdp_rx.push_back(0);

        vdp.hexload();
        assert_eq!(sent(&mut vdp), [0]);
        assert!(screen(&mut vdp).contains("Aborted"));
    }
}
