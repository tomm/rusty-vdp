//! Firmware updates into the other OTA app partition, for the firmware
//! updater (`VDU 23, 0, &A1`), with ESP-IDF's OTA API as agon-vdp.
//!
//! The partition table (`partitions.csv`) is agon-vdp's (Arduino-ESP32's
//! default): two 1.25MB app partitions, `app0` and `app1`, so either
//! firmware can update to the other.

use esp_idf_svc::sys;

/// An update being written: its handle, and the address of its
/// partition's (static) description.
pub struct Ota {
    update: Option<(sys::esp_ota_handle_t, usize)>,
}

fn check(err: sys::esp_err_t) -> Result<(), i32> {
    if err == sys::ESP_OK { Ok(()) } else { Err(err) }
}

impl Ota {
    pub fn new() -> Self {
        Self { update: None }
    }

    /// `esp_ota_begin` on the partition after the running one.
    pub fn begin(&mut self) -> Result<(), i32> {
        // An update left unfinished (a failed transfer) is dropped, as
        // its partition could not be begun again while open.
        if let Some((handle, _)) = self.update.take() {
            // SAFETY: a handle from esp_ota_begin, not yet ended.
            unsafe { sys::esp_ota_abort(handle) };
        }

        // SAFETY: plain ESP-IDF calls; the partition, if any, is static.
        unsafe {
            let partition = sys::esp_ota_get_next_update_partition(core::ptr::null());
            let mut handle = 0;
            check(sys::esp_ota_begin(
                partition,
                sys::OTA_SIZE_UNKNOWN as usize,
                &mut handle,
            ))?;
            self.update = Some((handle, partition as usize));
        }

        Ok(())
    }

    pub fn write(&mut self, data: &[u8]) -> Result<(), i32> {
        let Some((handle, _)) = self.update else {
            return Err(sys::ESP_ERR_INVALID_STATE);
        };

        // SAFETY: an open handle; the data is valid for its length.
        check(unsafe { sys::esp_ota_write(handle, data.as_ptr().cast(), data.len()) })
    }

    /// End the update (checking the image) and boot it next.
    pub fn activate(&mut self) -> Result<(), i32> {
        let Some((handle, partition)) = self.update.take() else {
            return Err(sys::ESP_ERR_INVALID_STATE);
        };

        // SAFETY: an open handle, ended once; the partition is static.
        unsafe {
            check(sys::esp_ota_end(handle))?;
            check(sys::esp_ota_set_boot_partition(
                partition as *const sys::esp_partition_t,
            ))
        }
    }

    /// Boot the partition after the running one next.
    pub fn switch(&mut self) -> Result<(), i32> {
        // SAFETY: plain ESP-IDF calls; partitions are static.
        unsafe {
            let running = sys::esp_ota_get_running_partition();
            let next = sys::esp_ota_get_next_update_partition(running);
            check(sys::esp_ota_set_boot_partition(next))
        }
    }
}
