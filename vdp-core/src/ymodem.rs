//! YMODEM file transfer over DBGSerial (`VDU 23, 28, 1` receive and
//! `VDU 23, 28, 2` send), as agon-vdp's `ymodem.h`.
//!
//! The VDP speaks YMODEM-1K (CRC-16) on DBGSerial, and holds the files in
//! memory. MOS's side goes in keycode packets one byte at a time, and MOS
//! answers in VDPSerial bytes:
//!
//! - Receiving, once the batch is in, for each file: `1`, the name's
//!   length (4 bytes, little-endian), the name and the size (4 bytes);
//!   MOS answers `S1`. Then up to 1024 bytes at a time: `2`, the length
//!   and the data, answered `S2`. Then `3` and the CRC-32 of the file,
//!   answered `SV` if it matches; then `4`, closing it, answered `S4`.
//! - Sending, before the transfer, MOS sends for each file a non-zero
//!   4-byte value, the name's length, the name, the size, the data and
//!   its CRC-32; a 0 value ends the list.
//!
//! Both start by sending MOS a `C` and end with a `0`.

use std::time::{Duration, Instant};

use crate::crc::{Crc16, Crc32};
use crate::hexload::DBG_SERIAL_BAUD_RATE;
use crate::{Hal, RustyVdp};

const MAX_NAME_LENGTH: usize = 100;
const SEQ_INDEX: usize = 1;
const SEQ_COMP_INDEX: usize = 2;
const BLOCK_HEADER: usize = 3;
const BLOCK_TRAILER: usize = 2;
const BLOCK_OVERHEAD: usize = BLOCK_HEADER + BLOCK_TRAILER;
const BLOCKSIZE_128: usize = 128;
const BLOCKSIZE_1K: usize = 1024;
/// How much data goes to MOS in each package.
const MOS_BLOCK: usize = 1024;
const FILESIZE_DATA_LENGTH: usize = 16;
const MAX_FILES: usize = 128;

const SOH: u8 = 0x01;
const STX: u8 = 0x02;
const EOT: u8 = 0x04;
const ACK: u8 = 0x06;
const NAK: u8 = 0x15;
const CAN: u8 = 0x18;
/// Ask for blocks with CRC-16s.
const REQ_CRC: u8 = b'C';

/// How long to wait for each byte.
const TIMEOUT: Duration = Duration::from_millis(1200);
/// How long DBGSerial input is thrown away for, to start afresh.
const FLUSH_TIME: Duration = Duration::from_millis(200);
const MAX_ERRORS: usize = 32;
const MAX_RETRY: usize = 3;

/// The CRC-16 of YMODEM blocks (CCITT polynomial, starting at 0).
const BLOCK_CRC_POLY: u16 = 0x1021;

/// A file held in memory.
struct File {
    name: Vec<u8>,
    /// The size given in its header.
    size: usize,
    data: Vec<u8>,
}

/// The files of a session (agon-vdp's `MOS_YmodemSession`).
#[derive(Default)]
struct Session {
    files: Vec<File>,
}

impl Session {
    /// Make room for a file of `size` bytes; false if there are too many
    /// files or there is no memory for it.
    fn add_file(&mut self, name: &[u8], size: usize, free: u32) -> bool {
        if self.files.len() == MAX_FILES || size > free as usize {
            return false;
        }

        let mut data = Vec::new();
        if data.try_reserve_exact(size).is_err() {
            return false;
        }

        self.files.push(File {
            name: name.to_vec(),
            size,
            data,
        });

        true
    }

    /// Add received data to the last file, unless it would overrun it.
    fn add_data(&mut self, data: &[u8]) {
        if let Some(f) = self.files.last_mut()
            && f.data.len() + data.len() <= f.size
        {
            f.data.extend_from_slice(data);
        }
    }

    /// The size of the last file.
    fn last_size(&self) -> usize {
        self.files.last().map_or(0, |f| f.size)
    }
}

/// A block received from DBGSerial (agon-vdp's `ymodem_block_t`).
struct Block {
    /// Header byte, sequence number and its complement, data and CRC.
    data: Vec<u8>,
    /// How many bytes arrived: 0 if none in time.
    length: usize,
    block_type: u8,
    block_number: u8,
    file_size: usize,
    filename: Vec<u8>,
    /// Not all of the block arrived in time.
    timed_out: bool,
    /// An empty header block: no more files.
    end_of_batch: bool,
    crc_verified: bool,
    correct_block_number: bool,
}

impl Block {
    fn new() -> Self {
        Self {
            data: vec![0; 1 + BLOCKSIZE_1K + BLOCK_OVERHEAD],
            length: 0,
            block_type: 0,
            block_number: 0,
            file_size: 0,
            filename: Vec::new(),
            timed_out: false,
            end_of_batch: false,
            crc_verified: false,
            correct_block_number: false,
        }
    }

    fn is_end_of_batch(&self) -> bool {
        self.length > BLOCK_HEADER && self.block_number == 0 && self.data[BLOCK_HEADER] == 0
    }

    /// The name and size in a header block: the name runs to a NUL (at
    /// most 100 bytes), the size from the next byte to a space (at most
    /// 16 bytes), read as C's `strtol` does.
    fn parse_header(&mut self) {
        let start = BLOCK_HEADER;
        let name_len = self.data[start..start + MAX_NAME_LENGTH]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(MAX_NAME_LENGTH);
        self.filename = self.data[start..start + name_len].to_vec();

        // The size follows the name's NUL (agon-vdp looks for it past
        // the end of the block, if it must).
        let after_name = start + name_len;
        let nul = after_name
            + self.data[after_name..]
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(self.data.len() - after_name);

        let digits: Vec<u8> = self
            .data
            .get(nul + 1..)
            .unwrap_or_default()
            .iter()
            .take(FILESIZE_DATA_LENGTH)
            .take_while(|&&b| b != b' ')
            .take_while(|&&b| b != 0)
            .copied()
            .collect();

        self.file_size = parse_c_long(&digits) as u32 as usize;
    }
}

/// `strtol(s, NULL, 10)` with a 32-bit `long`, as on the ESP32.
fn parse_c_long(s: &[u8]) -> i32 {
    let mut rest = s.iter().skip_while(|b| b.is_ascii_whitespace()).peekable();
    let negative = match rest.peek() {
        Some(b'-') => {
            rest.next();
            true
        }
        Some(b'+') => {
            rest.next();
            false
        }
        _ => false,
    };

    let mut value: i64 = 0;
    for &b in rest.take_while(|b| b.is_ascii_digit()) {
        value = (value * 10 + i64::from(b - b'0')).min(1 << 32);
    }

    let value = if negative { -value } else { value };
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The CRC-16 of a block's data.
fn block_crc(data: &[u8]) -> u16 {
    let mut crc = Crc16::new(BLOCK_CRC_POLY);
    data.iter().for_each(|&b| crc.add(b));
    crc.calc()
}

/// A header block's data: the name (at most 100 bytes), a NUL, the size
/// in decimal, a space and the mode, `0600`.
fn make_block0(filename: &[u8], filesize: u32) -> [u8; BLOCKSIZE_128] {
    let mut buf = [0; BLOCKSIZE_128];
    let name = &filename[..filename.len().min(MAX_NAME_LENGTH)];
    let header = [name, b"\0", filesize.to_string().as_bytes(), b" 0600"].concat();
    buf[..header.len()].copy_from_slice(&header);
    buf
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 28, 1`: receive a batch of files over DBGSerial, then pass
    /// them on to MOS.
    pub(crate) fn ymodem_receive(&mut self) {
        let mut session = Session::default();
        let mut aborted = false;
        let mut done = false;
        let mut receiving_data = false;
        let mut errors = 0;
        let mut timeout_counter = 0;
        let mut offset = 0;
        let mut block_number: u8 = 0;
        let mut cancel_counter = 0;
        let mut block = Block::new();

        self.hide_cursor();
        self.send_keycode_byte(REQ_CRC, false);
        self.dbg_flush();
        self.print_vdu(&format!(
            "Receiving data - VDP:{DBG_SERIAL_BAUD_RATE} 8N1 (YMODEM-1K)\r\n\r\n"
        ));
        self.hal.dbg_serial_write(&[REQ_CRC]);

        while !done && !aborted {
            self.get_block(&mut block, block_number, &mut aborted);
            if block.length == 0 {
                if block_number != 0 && {
                    timeout_counter += 1;
                    timeout_counter > MAX_RETRY
                } {
                    self.print_vdu("\r\nTimeout\r\n");
                    aborted = true;
                } else {
                    self.hal.dbg_serial_write(&[REQ_CRC]);
                }
                continue;
            }

            timeout_counter = 0;
            if block.block_type != CAN {
                cancel_counter = 0;
            }

            match block.block_type {
                SOH | STX => {
                    // An empty header block, perhaps cut short: the end.
                    if !receiving_data && block.end_of_batch {
                        done = true;
                        self.hal.dbg_serial_write(&[ACK]);
                    } else if block.timed_out {
                        errors += 1;
                    } else if block.crc_verified && block.correct_block_number {
                        self.hal.dbg_serial_write(&[ACK]);
                        if !receiving_data && block.block_number == 0 {
                            // A header block: a new file.
                            let free = self.hal.free_psram();
                            if !session.add_file(&block.filename, block.file_size, free) {
                                self.print_vdu("\r\nError allocating memory\r\n");
                                aborted = true;
                            }

                            self.wipe_line();
                            self.print_vdu(&format!("{} - ", session.files.len()));
                            self.print_vdu_bytes(&block.filename.clone());
                            self.print_vdu("\r\n");
                            self.hal.dbg_serial_write(&[REQ_CRC]);
                            receiving_data = true;
                            offset = 0;
                        } else {
                            // A data block, padded past the end of the file.
                            let len = block.length - BLOCK_OVERHEAD;
                            offset += len;

                            let size = session.last_size();
                            let write_len = if offset > size {
                                let excess = offset - size;
                                offset = size;
                                len - excess
                            } else {
                                len
                            };

                            session.add_data(&block.data[BLOCK_HEADER..BLOCK_HEADER + write_len]);
                            self.print_vdu(&format!("\r{offset}/{size}"));
                        }

                        block_number = block_number.wrapping_add(1);
                    } else {
                        self.hal.dbg_serial_write(&[NAK]);
                    }
                }
                EOT => {
                    self.hal.dbg_serial_write(&[ACK]);
                    receiving_data = false;
                    block_number = 0;
                    offset = 0;
                    self.hal.dbg_serial_write(&[REQ_CRC]);
                }
                CAN => {
                    cancel_counter += 1;
                    if cancel_counter > 1 {
                        self.print_vdu("\r\nRemote abort\r\n");
                        aborted = true;
                    }
                }
                _ => errors += 1,
            }

            if errors > MAX_ERRORS {
                self.print_vdu("\r\nMax errors\r\n");
                aborted = true;
            }
        }

        if aborted {
            self.hal.dbg_serial_write(&[CAN, CAN]);
        }

        self.write_files(&mut session);
        self.ymodem_close("\r\nDone\r\n");
        self.dbg_flush();
    }

    /// `VDU 23, 28, 2`: take files from MOS, then send them as a batch
    /// over DBGSerial.
    pub(crate) fn ymodem_send(&mut self) {
        let mut session = Session::default();
        let mut rx = 0;

        self.hide_cursor();
        self.dbg_flush();
        self.send_keycode_byte(REQ_CRC, false);

        if !self.read_files(&mut session) {
            self.ymodem_close("File Error\r\n");
            return;
        }

        self.print_vdu(&format!(
            "Waiting for receiver - VDP:{DBG_SERIAL_BAUD_RATE} 8N1 (YMODEM-1K)"
        ));

        loop {
            if self.dbg_read_byte(&mut rx, Duration::from_millis(100)) && rx == REQ_CRC {
                break;
            }
            if self.escape_pressed() {
                self.ymodem_close("\r\nAborted\r\n");
                return;
            }
        }

        self.print_vdu("\r\nSending data\r\n\r\n");

        for (index, file) in session.files.iter().enumerate() {
            self.wipe_line();
            self.print_vdu(&format!("{} - ", index + 1));
            self.print_vdu_bytes(&file.name);
            self.print_vdu("\r\n");

            // The receiver asks for each header after the first.
            if index > 0 && !self.wait_for(REQ_CRC) {
                self.ymodem_close("\r\nMax retries\r\n");
                return;
            }

            let block0 = make_block0(&file.name, file.size as u32);
            let mut sent = false;
            for _ in 0..MAX_RETRY {
                self.send_block(SOH, 0, &block0, BLOCKSIZE_128);
                if self.dbg_read_byte(&mut rx, TIMEOUT) {
                    if rx == ACK {
                        sent = true;
                        break;
                    }
                    if rx == CAN {
                        self.ymodem_close("\r\nReceiver aborts\r\n");
                        return;
                    }
                }
            }
            if !sent || !self.wait_for(REQ_CRC) {
                self.ymodem_close("\r\nMax retries\r\n");
                return;
            }

            // As many 1K blocks as possible, then the rest in 128-byte
            // blocks, as older receivers such as rz expect.
            let filesize = file.size;
            let mut offset = 0;
            let mut block_number: u8 = 1;
            while offset < filesize {
                let (header, block_size) = if filesize - offset >= BLOCKSIZE_1K {
                    (STX, BLOCKSIZE_1K)
                } else {
                    (SOH, BLOCKSIZE_128)
                };
                let chunk = (filesize - offset).min(block_size);

                let mut acked = false;
                for _ in 0..MAX_RETRY {
                    self.send_block(
                        header,
                        block_number,
                        &file.data[offset..offset + chunk],
                        block_size,
                    );
                    if self.dbg_read_byte(&mut rx, TIMEOUT) {
                        if rx == ACK {
                            acked = true;
                            break;
                        }
                        if rx == CAN {
                            self.ymodem_close("Receiver aborts\r\n");
                            return;
                        }
                    }
                }

                if !acked {
                    self.ymodem_close("\r\nMax retries\r\n");
                    return;
                }

                offset += chunk;
                block_number = block_number.wrapping_add(1);
                self.print_vdu(&format!("\r{offset}/{filesize}"));
            }

            let mut acked = false;
            for _ in 0..MAX_RETRY {
                self.hal.dbg_serial_write(&[EOT]);
                if self.dbg_read_byte(&mut rx, TIMEOUT) && rx == ACK {
                    acked = true;
                    break;
                }
            }
            if !acked {
                self.ymodem_close("\r\nMax retries\r\n");
                return;
            }
        }

        // An empty header block ends the batch.
        if !self.wait_for(REQ_CRC) {
            self.ymodem_close("\r\nMax retries\r\n");
            return;
        }

        let block0 = [0; BLOCKSIZE_128];
        for _ in 0..MAX_RETRY {
            self.send_block(SOH, 0, &block0, BLOCKSIZE_128);
            if self.dbg_read_byte(&mut rx, TIMEOUT) && rx == ACK {
                break;
            }
        }

        self.wipe_line();
        self.ymodem_close("\r\nDone\r\n");
    }

    /// Print `message`, and tell MOS the session is over.
    fn ymodem_close(&mut self, message: &str) {
        self.print_vdu(message);
        self.send_keycode_byte(0, false);
    }

    /// Blank the start of the line (where progress is shown).
    fn wipe_line(&mut self) {
        self.print_vdu("\r                                \r");
    }

    /// A byte from DBGSerial into `c`, waiting at most `timeout`: false
    /// if none came. (`c` keeps its value then, as in agon-vdp.)
    fn dbg_read_byte(&mut self, c: &mut u8, timeout: Duration) -> bool {
        match self.hal.dbg_serial_read(timeout) {
            Some(b) => {
                *c = b;
                true
            }
            None => false,
        }
    }

    /// Wait for `byte`, reading at most [`MAX_RETRY`] bytes (or timeouts).
    fn wait_for(&mut self, byte: u8) -> bool {
        let mut rx = 0;
        (0..MAX_RETRY).any(|_| self.dbg_read_byte(&mut rx, TIMEOUT) && rx == byte)
    }

    /// Throw away DBGSerial input for [`FLUSH_TIME`].
    fn dbg_flush(&mut self) {
        let deadline = Instant::now() + FLUSH_TIME;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }

            self.hal.dbg_serial_read(left);
        }
    }

    /// Send a block of `data` padded with Ctrl-Z to `block_size` bytes.
    fn send_block(&mut self, header: u8, block_number: u8, data: &[u8], block_size: usize) {
        let mut padded = vec![0x1A; block_size];
        let len = data.len().min(block_size);
        padded[..len].copy_from_slice(&data[..len]);

        let crc = block_crc(&padded);
        let mut block = Vec::with_capacity(block_size + BLOCK_OVERHEAD);
        block.extend_from_slice(&[header, block_number, 255 - block_number]);
        block.extend_from_slice(&padded);
        block.extend_from_slice(&crc.to_be_bytes());

        self.hal.dbg_serial_write(&block);
    }

    /// Receive a block (agon-vdp's `get_block`), expecting `block_number`.
    /// Escape sets `aborted`, with nothing received.
    fn get_block(&mut self, block: &mut Block, block_number: u8, aborted: &mut bool) {
        block.length = 0;
        block.timed_out = false;
        block.crc_verified = false;
        block.correct_block_number = false;
        block.block_number = 0;
        block.end_of_batch = false;

        if self.escape_pressed() {
            *aborted = true;
            return;
        }

        let mut input = 0;
        if !self.dbg_read_byte(&mut input, TIMEOUT) {
            block.timed_out = true;
            return;
        }

        block.length = 1;
        block.block_type = input;

        let block_size = match input {
            SOH => BLOCKSIZE_128,
            STX => BLOCKSIZE_1K,
            _ => return,
        };

        block.data[0] = input;
        for i in 1..block_size + BLOCK_OVERHEAD {
            if !self.dbg_read_byte(&mut input, TIMEOUT) {
                block.timed_out = true;
                block.end_of_batch = block.is_end_of_batch();
                return;
            }

            block.data[i] = input;
            block.length += 1;
        }

        block.crc_verified =
            block_crc(&block.data[BLOCK_HEADER..BLOCK_HEADER + block_size + BLOCK_TRAILER]) == 0;
        block.block_number = block.data[SEQ_INDEX];
        block.correct_block_number = block.block_number == block_number
            && block.data[SEQ_COMP_INDEX] == 255 - block.block_number;

        block.parse_header();
        block.end_of_batch = block.is_end_of_batch();
    }

    /// Four bytes from MOS, little-endian.
    fn read_mos_u32(&mut self) -> u32 {
        let mut bytes = [0; 4];
        for b in &mut bytes {
            *b = self.read_byte_b();
        }

        u32::from_le_bytes(bytes)
    }

    /// Send `value` to MOS, little-endian, without waiting.
    fn send_mos_u32(&mut self, value: u32) {
        for b in value.to_le_bytes() {
            self.send_keycode_byte(b, false);
        }
    }

    /// Wait for MOS to answer `S` then `expected`: false if the byte
    /// after the `S` is something else.
    fn mos_status(&mut self, expected: u8) -> bool {
        while self.read_byte_b() != b'S' {}
        self.read_byte_b() == expected
    }

    /// Take the files to send from MOS (agon-vdp's `readFiles`).
    fn read_files(&mut self, session: &mut Session) -> bool {
        self.print_vdu("Reading file(s)...");
        while self.read_mos_u32() != 0 {
            let name_len = self.read_mos_u32() as usize;
            let name: Vec<u8> = (0..name_len).map(|_| self.read_byte_b()).collect();
            let size = self.read_mos_u32() as usize;

            let base = name.rsplit(|&b| b == b'/').next().unwrap_or(&[]);
            let free = self.hal.free_psram();
            let added = session.add_file(base, size, free);

            let mut crc = Crc32::new();
            for _ in 0..size {
                let b = self.read_byte_b();
                crc.add(b);
                if added {
                    session.add_data(&[b]);
                }
            }

            let expected = self.read_mos_u32();
            // agon-vdp goes on without room for the file, and checks the
            // CRC of what it then holds, which fails: so does rusty-vdp.
            if !added || crc.calc() != expected {
                self.print_vdu("\r\nCRC32 error - ");
                self.print_vdu_bytes(&name);
                self.print_vdu("\r\n");
                return false;
            }
        }

        self.print_vdu("\r\n");
        true
    }

    /// Pass the received files on to MOS (agon-vdp's `writeFiles`). A
    /// last file not received in full is dropped.
    fn write_files(&mut self, session: &mut Session) -> bool {
        if session.files.last().is_some_and(|f| f.data.len() != f.size) {
            session.files.pop();
        }

        let count = session.files.len();
        if count == 0 {
            return false;
        }

        self.wipe_line();
        let label = if count == 1 {
            "Writing file".to_string()
        } else {
            format!("Writing {count} files")
        };

        self.print_vdu(&format!("\n{label} - "));

        let total: usize = session.files.iter().map(|f| f.size).sum();
        let mut progress = 0;
        for f in &session.files {
            self.send_keycode_byte(1, false);
            self.send_mos_u32(f.name.len() as u32);
            for &b in &f.name {
                self.send_keycode_byte(b, false);
            }

            self.send_mos_u32(f.size as u32);
            if !self.mos_status(b'1') {
                self.print_vdu("\r\nError writing '");
                self.print_vdu_bytes(&f.name);
                self.print_vdu("'\r\n");
                return false;
            }

            for chunk in f.data.chunks(MOS_BLOCK) {
                self.send_keycode_byte(2, false);
                self.send_mos_u32(chunk.len() as u32);
                for &b in chunk {
                    self.send_keycode_byte(b, false);
                }

                if !self.mos_status(b'2') {
                    self.print_vdu("\r\nError writing data to '");
                    self.print_vdu_bytes(&f.name);
                    self.print_vdu("'\r\n");
                    return false;
                }

                progress += chunk.len();
                let percent = progress as f32 / total as f32 * 100.0;
                self.print_vdu(&format!("\r{label} - {percent:3.0}%"));
            }

            let mut crc = Crc32::new();
            f.data.iter().for_each(|&b| crc.add(b));

            self.send_keycode_byte(3, false);
            self.send_mos_u32(crc.calc());
            if !self.mos_status(b'V') {
                self.print_vdu("\r\nCRC32 error - ");
                self.print_vdu_bytes(&f.name);
                self.print_vdu("\r\n");
                return false;
            }

            self.send_keycode_byte(4, false);
            while self.read_byte_b() != b'S' {}
            while self.read_byte_b() != b'4' {}
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::KeyEvent;
    use crate::tests::{DbgPeer, TestHal, booted_vdp, text};
    use std::cell::RefCell;
    use std::rc::Rc;

    type Files = Vec<(Vec<u8>, Vec<u8>)>;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = Crc32::new();
        data.iter().for_each(|&b| crc.add(b));
        crc.calc()
    }

    /// A block as a sender makes it, with `data` padded to `size`.
    fn block(number: u8, data: &[u8], size: usize) -> Vec<u8> {
        let mut padded = data.to_vec();
        padded.resize(size, 0x1A);

        let header = if size == BLOCKSIZE_1K { STX } else { SOH };
        let crc = block_crc(&padded);

        [
            &[header, number, 255 - number][..],
            &padded,
            &crc.to_be_bytes(),
        ]
        .concat()
    }

    #[derive(PartialEq)]
    enum SenderState {
        Start,
        HeaderSent,
        WaitData,
        DataSent,
        EotSent,
        FinalSent,
    }

    /// A YMODEM sender, as `sz --ymodem`.
    struct Sender {
        files: Files,
        file: usize,
        offset: usize,
        /// The number and data length of the block being sent.
        number: u8,
        len: usize,
        state: SenderState,
        /// Corrupt the first data block once.
        corrupt: bool,
        /// Answer the first request with a cancel.
        cancel: bool,
    }

    impl Sender {
        fn new(files: Files) -> Self {
            Self {
                files,
                file: 0,
                offset: 0,
                number: 1,
                len: 0,
                state: SenderState::Start,
                corrupt: false,
                cancel: false,
            }
        }

        /// The block at `offset`, numbered `number`, or EOT at the end.
        fn data_block(&mut self) -> Vec<u8> {
            let data = &self.files[self.file].1;
            let rest = data.len() - self.offset;
            if rest == 0 {
                self.state = SenderState::EotSent;
                return vec![EOT];
            }

            let size = if rest > BLOCKSIZE_128 {
                BLOCKSIZE_1K
            } else {
                BLOCKSIZE_128
            };

            self.len = rest.min(size);
            let mut b = block(
                self.number,
                &data[self.offset..self.offset + self.len],
                size,
            );

            self.state = SenderState::DataSent;
            if self.corrupt {
                self.corrupt = false;
                b[10] ^= 0xFF;
            }

            b
        }
    }

    impl DbgPeer for Sender {
        fn received(&mut self, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            for &b in data {
                match (&self.state, b) {
                    (SenderState::Start, REQ_CRC) if self.cancel => {
                        self.cancel = false;
                        out.extend([CAN, CAN]);
                    }
                    (SenderState::Start, REQ_CRC) => {
                        if self.file == self.files.len() {
                            out.extend(block(0, &[0; BLOCKSIZE_128], BLOCKSIZE_128));
                            self.state = SenderState::FinalSent;
                        } else {
                            let (name, data) = &self.files[self.file];
                            let header = make_block0(name, data.len() as u32);
                            out.extend(block(0, &header, BLOCKSIZE_128));
                            self.state = SenderState::HeaderSent;
                        }
                    }
                    (SenderState::HeaderSent, ACK) => self.state = SenderState::WaitData,
                    (SenderState::WaitData, REQ_CRC) => {
                        (self.offset, self.number) = (0, 1);
                        out.extend(self.data_block());
                    }
                    (SenderState::DataSent, ACK) => {
                        self.offset += self.len;
                        self.number = self.number.wrapping_add(1);
                        out.extend(self.data_block());
                    }
                    (SenderState::DataSent, NAK) => out.extend(self.data_block()),
                    (SenderState::EotSent, ACK) => {
                        self.file += 1;
                        self.state = SenderState::Start;
                    }
                    _ => {}
                }
            }

            out
        }
    }

    /// A YMODEM receiver, as `rz --ymodem`.
    #[derive(Default)]
    struct Receiver {
        started: bool,
        /// The files received, and the size from the header of the last.
        files: Rc<RefCell<Files>>,
        size: usize,
        /// NAK the first data block once.
        nak: bool,
        done: bool,
    }

    impl DbgPeer for Receiver {
        fn idle(&mut self) -> Vec<u8> {
            if self.started {
                return Vec::new();
            }

            self.started = true;
            vec![REQ_CRC]
        }

        fn received(&mut self, data: &[u8]) -> Vec<u8> {
            match data[0] {
                EOT => {
                    let size = self.size;
                    self.files.borrow_mut().last_mut().unwrap().1.truncate(size);
                    vec![ACK, REQ_CRC]
                }
                SOH | STX => {
                    let size = if data[0] == STX {
                        BLOCKSIZE_1K
                    } else {
                        BLOCKSIZE_128
                    };

                    assert_eq!(data.len(), size + BLOCK_OVERHEAD);
                    assert_eq!(block_crc(&data[3..]), 0);
                    assert_eq!(data[1], 255 - data[2]);

                    let payload = &data[3..3 + size];
                    let mut files = self.files.borrow_mut();
                    if data[1] == 0 && files.last().is_none_or(|f| f.1.len() >= self.size) {
                        if payload[0] == 0 {
                            self.done = true;
                            return vec![ACK];
                        }

                        let name_len = payload.iter().position(|&b| b == 0).unwrap();
                        let rest = &payload[name_len + 1..];
                        let size_len = rest.iter().position(|&b| b == b' ').unwrap();

                        self.size = std::str::from_utf8(&rest[..size_len])
                            .unwrap()
                            .parse()
                            .unwrap();

                        files.push((payload[..name_len].to_vec(), Vec::new()));
                        return vec![ACK, REQ_CRC];
                    }

                    if self.nak {
                        self.nak = false;
                        return vec![NAK];
                    }

                    files.last_mut().unwrap().1.extend_from_slice(payload);
                    vec![ACK]
                }
                _ => Vec::new(),
            }
        }
    }

    /// What MOS was sent, one keycode packet's byte each.
    fn sent_to_mos(vdp: &mut RustyVdp<TestHal>) -> Vec<u8> {
        let tx = &vdp.hal().vdp_tx;
        assert!(tx.len().is_multiple_of(4), "{tx:?}");

        tx.chunks(4)
            .map(|p| {
                assert_eq!((p[0], p[1], p[3]), (0x81, 2, 0));
                p[2]
            })
            .collect()
    }

    /// What MOS's side of a receive is sent, and answers, for `files`.
    fn mos_receive(files: &Files) -> (Vec<u8>, Vec<u8>) {
        let mut sent = vec![REQ_CRC];
        let mut answers = Vec::new();

        for (name, data) in files {
            sent.push(1);
            sent.extend((name.len() as u32).to_le_bytes());
            sent.extend(name);
            sent.extend((data.len() as u32).to_le_bytes());
            answers.extend(b"S1");

            for chunk in data.chunks(MOS_BLOCK) {
                sent.push(2);
                sent.extend((chunk.len() as u32).to_le_bytes());
                sent.extend(chunk);
                answers.extend(b"S2");
            }

            sent.push(3);
            sent.extend(crc32(data).to_le_bytes());
            sent.push(4);
            answers.extend(b"SVS4");
        }

        sent.push(0);
        (sent, answers)
    }

    /// What MOS sends for a send of `files`.
    fn mos_send(files: &Files) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in files {
            out.extend(1u32.to_le_bytes());
            out.extend((name.len() as u32).to_le_bytes());
            out.extend(name);
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(data);
            out.extend(crc32(data).to_le_bytes());
        }

        out.extend(0u32.to_le_bytes());
        out
    }

    fn vdp_with_peer(peer: impl DbgPeer + 'static) -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);
        let hal = vdp.hal();
        hal.vdp_tx.clear();
        hal.dbg_serial.clear();
        hal.dbg_peer = Some(Box::new(peer));

        vdp
    }

    fn screen(vdp: &mut RustyVdp<TestHal>) -> String {
        text(vdp).join("\n")
    }

    fn test_files() -> Files {
        let big: Vec<u8> = (0..2500u32).map(|i| (i * 7) as u8).collect();
        vec![
            (b"big.bin".to_vec(), big),
            (b"empty".to_vec(), Vec::new()),
            (b"small.txt".to_vec(), b"Hello, Agon\n".to_vec()),
        ]
    }

    #[test]
    fn receive_passes_a_batch_to_mos() {
        let files = test_files();
        let mut sender = Sender::new(files.clone());
        sender.corrupt = true;
        let mut vdp = vdp_with_peer(sender);

        let (expected, answers) = mos_receive(&files);
        vdp.hal().vdp_rx_later.extend(answers);

        vdp.write_vdu(&[23, 28, 1]);
        assert_eq!(sent_to_mos(&mut vdp), expected);

        // A NAK for the corrupted block, and no cancel.
        let dbg = &vdp.hal().dbg_serial;
        assert_eq!(dbg.iter().filter(|&&b| b == NAK).count(), 1);
        assert!(!dbg.contains(&CAN));

        let screen = screen(&mut vdp);
        assert!(screen.contains("1 - big.bin"), "{screen}");
        assert!(screen.contains("3 - small.txt"), "{screen}");
        assert!(screen.contains("Writing 3 files - 100%"), "{screen}");
        assert!(screen.contains("Done"), "{screen}");
    }

    #[test]
    fn receive_cancelled_by_sender() {
        let mut sender = Sender::new(test_files());
        sender.cancel = true;
        let mut vdp = vdp_with_peer(sender);

        vdp.write_vdu(&[23, 28, 1]);
        assert_eq!(sent_to_mos(&mut vdp), [REQ_CRC, 0]);
        assert!(vdp.hal().dbg_serial.ends_with(&[CAN, CAN]));

        let screen = screen(&mut vdp);
        assert!(screen.contains("Remote abort"), "{screen}");
    }

    #[test]
    fn receive_aborted_by_escape() {
        let mut vdp = vdp_with_peer(Sender::new(Vec::new()));

        // The sender says nothing more: no files.
        vdp.hal().dbg_peer = None;
        vdp.hal().keys.push_back(KeyEvent::down(0x76));

        vdp.write_vdu(&[23, 28, 1]);
        assert_eq!(sent_to_mos(&mut vdp), [REQ_CRC, 0]);
        assert_eq!(vdp.hal().dbg_serial, [REQ_CRC, REQ_CRC, CAN, CAN]);
    }

    #[test]
    fn send_passes_files_from_mos() {
        let files = test_files();
        let received = Rc::new(RefCell::new(Files::new()));
        let receiver = Receiver {
            nak: true,
            files: received.clone(),
            ..Receiver::default()
        };

        let mut vdp = vdp_with_peer(receiver);
        vdp.hal().vdp_rx.extend([23, 28, 2]);
        vdp.hal().vdp_rx.extend(mos_send(&files));
        vdp.process_next();

        assert_eq!(sent_to_mos(&mut vdp), [REQ_CRC, 0]);
        assert_eq!(*received.borrow(), files);

        let screen = screen(&mut vdp);
        assert!(screen.contains("Sending data"), "{screen}");
        assert!(screen.contains("2 - empty"), "{screen}");
        assert!(screen.contains("Done"), "{screen}");
    }

    #[test]
    fn send_refuses_files_with_a_bad_crc() {
        let mut vdp = vdp_with_peer(Receiver::default());
        let mut input = mos_send(&vec![(b"f".to_vec(), b"abc".to_vec())]);
        input[13] ^= 1; // The CRC.

        vdp.hal().vdp_rx.extend([23, 28, 2].iter().chain(&input));
        vdp.process_next();

        assert_eq!(sent_to_mos(&mut vdp), [REQ_CRC, 0]);
        assert!(vdp.hal().dbg_serial.is_empty());

        let screen = screen(&mut vdp);
        assert!(screen.contains("CRC32 error - f"), "{screen}");
        assert!(screen.contains("File Error"), "{screen}");
    }

    #[test]
    fn header_sizes_read_as_strtol() {
        assert_eq!(parse_c_long(b"1234"), 1234);
        assert_eq!(parse_c_long(b"  +12x"), 12);
        assert_eq!(parse_c_long(b"-5"), -5);
        assert_eq!(parse_c_long(b"x"), 0);
        assert_eq!(parse_c_long(b"99999999999"), i32::MAX);
        assert_eq!(make_block0(b"a", 10)[..10], *b"a\x0010 0600\0");
    }
}
