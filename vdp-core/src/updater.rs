//! The firmware updater (`VDU 23, 0, &A1, command, ...`), as agon-vdp's
//! `updater.h`: MOS sends a new VDP firmware over VDPSerial, which goes
//! into the other OTA app partition ([`Hal::firmware_begin`] and on) and
//! is booted.
//!
//! - `VDU 23, 0, &A1, 0, "unlock"`: unlock the updater (until restart).
//! - `VDU 23, 0, &A1, 1, size; size_u, data..., checksum`: receive `size`
//!   bytes (24 bits) of firmware, then a byte making the sum of the data
//!   and itself 0; if all is well, boot it.
//! - `VDU 23, 0, &A1, 2`: boot the other app partition.
//!
//! Progress and errors are printed on screen, as agon-vdp's `printFmt`.

use std::time::{Duration, Instant};

use crate::{Hal, RustyVdp};

/// The code that unlocks the updater.
const UNLOCK_CODE: &[u8; 6] = b"unlock";
/// Firmware is read and written in blocks of this size, a dot for each.
const BLOCK_SIZE: usize = 1024;
/// The wait at each step of the "Rebooting in 3...2...1..." countdown.
const COUNTDOWN_STEP: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_secs(1)
};

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &A1, command, ...`.
    pub(crate) fn vdu_sys_updater(&mut self) {
        match self.read_byte_t() {
            Some(0) => self.updater_unlock(),
            Some(1) => self.receive_firmware(),
            Some(2) => self.switch_firmware(),
            _ => {}
        }
    }

    /// Read and drop `len` bytes of arguments, 64 at a time, stopping at a
    /// timeout (agon-vdp's `discardBytes`).
    pub(crate) fn discard_bytes(&mut self, len: u32) {
        let mut remaining = len as usize;
        let mut buf = [0u8; 64];

        while remaining > 0 {
            let n = remaining.min(buf.len());
            if self.read_bytes_t(&mut buf[..n]) != 0 {
                return;
            }

            remaining -= n;
        }
    }

    fn updater_unlock(&mut self) {
        let mut code = [0u8; UNLOCK_CODE.len()];
        if self.read_bytes_t(&mut code) != 0 {
            self.print_vdu("Read unlock code failed!\n\r");
        } else if &code == UNLOCK_CODE {
            self.print_vdu("Updater unlocked!\n\r");
            self.updater_unlocked = true;
        }
    }

    /// Back to the default text colours, after a failed update
    /// (agon-vdp's `resetTextPainting`, which shows its text cursor again).
    fn firmware_failed(&mut self) {
        self.reset_text_painting();
    }

    fn receive_firmware(&mut self) {
        let mut size = [0u8; 3];
        if self.read_bytes_t(&mut size) != 0 {
            self.print_vdu("Read size failed!\n\r");
            return;
        }

        let update_size = u32::from_le_bytes([size[0], size[1], size[2], 0]);

        if !self.updater_unlocked {
            self.print_vdu("Updater is locked, bytes will be discarded!\n\r");
            self.discard_bytes(update_size + 1);
            return;
        }

        self.print_vdu(&format!("Received update size: {update_size} bytes\n\r"));
        self.print_vdu("Receiving VDP firmware update");
        let start = Instant::now();

        // As agon-vdp, which finds hardware sprites can crash it meanwhile:
        // no mouse cursor, text cursor or sprites.
        self.hide_mouse_cursor();
        self.hide_cursor();
        self.activate_sprites(0);

        if let Err(err) = self.hal.firmware_begin() {
            self.print_vdu(&format!("esp_ota_begin failed, error={err}\n\r"));
            self.discard_bytes(update_size + 1);
            self.firmware_failed();
            return;
        }

        let mut remaining = update_size;
        let mut code = 0u8;
        let mut buffer = vec![0u8; BLOCK_SIZE];
        while remaining > 0 {
            let block = &mut buffer[..BLOCK_SIZE.min(remaining as usize)];
            if self.read_bytes_t(block) != 0 {
                self.print_vdu(&format!("\n\rRead buffer failed at byte {remaining}!\n\r"));
                self.firmware_failed();
                return;
            }

            code = block.iter().fold(code, |a, &b| a.wrapping_add(b));
            self.print_vdu(".");
            remaining -= block.len() as u32;

            if let Err(err) = self.hal.firmware_write(block) {
                // As agon-vdp: `'r`, not `\r`.
                self.print_vdu(&format!("\n\resp_ota_write failed, error={err}\n'r"));
                self.discard_bytes(remaining + 1);
                self.firmware_failed();
                return;
            }
        }

        self.print_vdu("\n\r");
        let ms = start.elapsed().as_millis() as u32;
        self.print_vdu(&format!("Upload done in {ms} ms\n\r"));

        // agon-vdp divides by 0 (and crashes) in under a millisecond.
        let kbits = (update_size / ms.max(1)).wrapping_mul(8);
        self.print_vdu(&format!("Bandwidth: {kbits} kbit/s\n\r"));

        let Some(complement) = self.read_byte_t() else {
            self.print_vdu("Checksum not received!\n\r");
            self.firmware_failed();
            return;
        };

        self.print_vdu(&format!("checksum_complement: 0x{complement:02x}\n\r"));
        if code.wrapping_add(complement) != 0 {
            self.print_vdu("checksum error!\n\r");
            self.firmware_failed();
            return;
        }

        self.print_vdu("checksum ok!\n\r");
        if let Err(err) = self.hal.firmware_activate() {
            self.print_vdu(&format!(
                "esp_ota_set_boot_partition failed! err=0x{err:02x}\n\r"
            ));
            self.firmware_failed();
            return;
        }

        self.print_vdu("Rebooting in ");
        for i in (1..=3).rev() {
            self.print_vdu(&format!("{i}..."));
            std::thread::sleep(COUNTDOWN_STEP);
        }

        self.print_vdu("0!\n\r");
        self.hal.restart();
    }

    fn switch_firmware(&mut self) {
        if !self.updater_unlocked {
            self.print_vdu("Updater is locked!\n\r");
            return;
        }

        if let Err(err) = self.hal.firmware_switch() {
            self.print_vdu(&format!(
                "esp_ota_set_boot_partition failed! err=0x{err:x}\n\r"
            ));
        }

        self.print_vdu("restart!\n\r");
        self.hal.restart();
    }
}

#[cfg(test)]
mod tests {
    use crate::RustyVdp;
    use crate::tests::{TestHal, booted_vdp, text};

    const UNLOCK: &[u8] = b"\x17\x00\xa1\x00unlock";

    /// `VDU 23, 0, &A1, 1` with `data` and the checksum `complement`.
    fn update(data: &[u8], complement: u8) -> Vec<u8> {
        let size = (data.len() as u32).to_le_bytes();
        let mut v = vec![23, 0, 0xA1, 1, size[0], size[1], size[2]];
        v.extend(data);
        v.push(complement);
        v
    }

    /// The firmware's checksum byte: the data's sum and it make 0.
    fn complement(data: &[u8]) -> u8 {
        data.iter()
            .fold(0u8, |a, &b| a.wrapping_add(b))
            .wrapping_neg()
    }

    fn firmware() -> Vec<u8> {
        (0..2500u32).map(|i| (i * 7 % 251) as u8).collect()
    }

    /// A booted VDP in mode 0 (80 columns), with OTA partitions or not.
    fn vdp(ota: bool) -> RustyVdp<TestHal> {
        let mut vdp = booted_vdp(&[]);
        vdp.write_vdu(&[22, 0]);
        vdp.hal().ota_supported = ota;
        vdp
    }

    /// Run `input` from MOS; the screen's text.
    fn feed(vdp: &mut RustyVdp<TestHal>, input: &[u8]) -> String {
        vdp.hal().vdp_rx.extend(input);
        while !vdp.hal().vdp_rx.is_empty() {
            vdp.process_next();
        }

        text(vdp).join("\n").trim_end().to_string()
    }

    fn run(input: &[u8], ota: bool) -> (RustyVdp<TestHal>, String) {
        let mut vdp = vdp(ota);
        let screen = feed(&mut vdp, input);
        (vdp, screen)
    }

    #[test]
    fn locked_updates_are_discarded() {
        let data = firmware();
        let mut input = update(&data, complement(&data));
        input.extend(b"\x17\x00\xa1\x02Z");

        let (mut vdp, screen) = run(&input, true);

        assert_eq!(
            screen,
            "Updater is locked, bytes will be discarded!\nUpdater is locked!\nZ"
        );

        assert!(vdp.hal().ota_written.is_empty());
        assert_eq!(vdp.hal().restarts, 0);
    }

    #[test]
    fn unlock_needs_the_code() {
        let (_, screen) = run(b"\x17\x00\xa1\x00unlocx\x17\x00\xa1\x02", true);
        assert_eq!(screen, "Updater is locked!");

        let (mut vdp, screen) = run(&[UNLOCK, b"\x17\x00\xa1\x02"].concat(), true);
        assert_eq!(screen, "Updater unlocked!\nrestart!");
        assert_eq!((vdp.hal().ota_switches, vdp.hal().restarts), (1, 1));
    }

    #[test]
    fn update_is_written_and_booted() {
        let data = firmware();
        let input = [UNLOCK, &update(&data, complement(&data))].concat();
        let (mut vdp, screen) = run(&input, true);
        let lines: Vec<&str> = screen.lines().collect();

        assert_eq!(
            lines[..3],
            [
                "Updater unlocked!",
                "Received update size: 2500 bytes",
                "Receiving VDP firmware update..."
            ]
        );

        assert!(lines[3].starts_with("Upload done in "), "{screen}");
        assert!(lines[4].starts_with("Bandwidth: "), "{screen}");

        assert_eq!(
            lines[5..],
            [
                format!("checksum_complement: 0x{:02x}", complement(&data)).as_str(),
                "checksum ok!",
                "Rebooting in 3...2...1...0!"
            ]
        );

        let hal = vdp.hal();
        assert_eq!(hal.ota_written, data);
        assert!(hal.ota_activated);
        assert_eq!(hal.restarts, 1);
    }

    #[test]
    fn bad_checksum_is_not_booted() {
        let data = firmware();
        let input = [UNLOCK, &update(&data, complement(&data) ^ 1)].concat();
        let (mut vdp, screen) = run(&input, true);

        assert!(screen.ends_with("\nchecksum error!"), "{screen}");
        assert!(!vdp.hal().ota_activated);
        assert_eq!(vdp.hal().restarts, 0);
    }

    #[test]
    fn no_ota_partition() {
        let data = firmware();
        let mut input = [UNLOCK, &update(&data, 0)].concat();
        input.push(b'Z');

        let (_, screen) = run(&input, false);
        assert_eq!(
            screen,
            "Updater unlocked!\nReceived update size: 2500 bytes\n\
             Receiving VDP firmware updateesp_ota_begin failed, error=262\nZ"
        );
    }

    #[test]
    fn write_error_discards_the_rest() {
        let data = firmware();
        let mut input = [UNLOCK, &update(&data, 0)].concat();
        input.push(b'Z');

        let mut vdp = vdp(true);
        vdp.hal().ota_write_error = Some(-1);
        let screen = feed(&mut vdp, &input);

        assert!(
            // A line feed without a carriage return, then `'r`.
            screen.ends_with(&format!(
                "update.\nesp_ota_write failed, error=-1\n{}'rZ",
                " ".repeat(30)
            )),
            "{screen}"
        );
    }

    #[test]
    fn short_firmware() {
        let data = firmware();
        let mut input = [UNLOCK, &update(&data, 0)].concat();
        input.truncate(input.len() - 1000);
        let (mut vdp, screen) = run(&input, true);

        assert!(
            screen.ends_with("update.\nRead buffer failed at byte 1476!"),
            "{screen}"
        );
        assert!(!vdp.hal().ota_activated);
    }
}
