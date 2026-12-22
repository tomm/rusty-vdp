//! ZDI (Zilog Debug Interface) to the eZ80, for console mode's debugger,
//! bit-banged as agon-vdp's `zdi.h`: TCK on GPIO26, TDI on GPIO27, the
//! mouse connector's clock and data. Edges follow as fast as the GPIO
//! registers can be written, with no delays between them, as agon-vdp.
//!
//! The pins are the ULP's PS/2 mouse port until the first transfer, which
//! takes them for good: back to digital GPIOs, pulled up, not driven. From
//! then on the mouse is ignored (see `AgonHAL`): the ULP would read ZDI's
//! clocking as mouse frames.

use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::interrupt;
use esp_idf_svc::sys;

use vdp_core::ZdiOp;

const TCK: u32 = 26;
const TDI: u32 = 27;

// ESP32 GPIO registers (GPIOs 0-31).
const GPIO_OUT_W1TS: usize = 0x3FF4_4008;
const GPIO_OUT_W1TC: usize = 0x3FF4_400C;
const GPIO_ENABLE_W1TS: usize = 0x3FF4_4024;
const GPIO_ENABLE_W1TC: usize = 0x3FF4_4028;
const GPIO_IN: usize = 0x3FF4_403C;

#[inline(always)]
fn set(reg: usize, pin: u32) {
    // SAFETY: a write-1-to-set/clear GPIO register, always mapped; only
    // the bit of a pin this driver owns is written.
    unsafe { core::ptr::write_volatile(reg as *mut u32, 1 << pin) }
}

#[inline(always)]
fn high(pin: u32) {
    set(GPIO_OUT_W1TS, pin);
}

#[inline(always)]
fn low(pin: u32) {
    set(GPIO_OUT_W1TC, pin);
}

#[inline(always)]
fn drive(pin: u32) {
    set(GPIO_ENABLE_W1TS, pin);
}

#[inline(always)]
fn release(pin: u32) {
    set(GPIO_ENABLE_W1TC, pin);
}

#[inline(always)]
fn read(pin: u32) -> bool {
    // SAFETY: a read-only GPIO register, always mapped.
    unsafe { core::ptr::read_volatile(GPIO_IN as *const u32) >> pin & 1 != 0 }
}

/// `zdi_write_bit`: TCK low, TDI to the bit, TCK high (the eZ80 reads it).
#[inline(always)]
fn write_bit(bit: bool) {
    low(TCK);
    if bit {
        high(TDI);
    } else {
        low(TDI);
    }

    drive(TDI);
    high(TCK);
}

/// `zdi_read_bit`: TCK low (the eZ80 puts the bit out), read, TCK high.
#[inline(always)]
fn read_bit() -> bool {
    low(TCK);
    release(TDI);
    let bit = read(TDI);
    high(TCK);
    bit
}

/// The ZDI pins, once taken from the mouse port.
#[derive(Default)]
pub struct Zdi {
    claimed: bool,
}

impl Zdi {
    /// Whether ZDI has taken the mouse port's pins.
    pub fn claimed(&self) -> bool {
        self.claimed
    }

    /// Take GPIO26 and GPIO27 from the ULP: digital GPIOs, input and
    /// (when enabled) output, pulled up, not driven.
    fn claim(&mut self) {
        for pin in [TCK, TDI] {
            let gpio = pin as sys::gpio_num_t;
            // SAFETY: plain ESP-IDF driver calls on pins the HAL owns
            // (held by the mouse driver, which no longer uses them).
            unsafe {
                sys::rtc_gpio_deinit(gpio);
                sys::gpio_set_direction(gpio, sys::gpio_mode_t_GPIO_MODE_INPUT_OUTPUT);
                sys::gpio_set_pull_mode(gpio, sys::gpio_pull_mode_t_GPIO_PULLUP_ONLY);
            }

            release(pin);
        }
        self.claimed = true;
    }

    /// Run `ops`, with interrupts off on this core (agon-vdp's
    /// `noInterrupts`), each read filling the next byte of `data`.
    pub fn transfer(&mut self, ops: &[ZdiOp], data: &mut [u8]) {
        if !self.claimed {
            self.claim();
        }

        interrupt::free(|| {
            let mut reads = data.iter_mut();

            for &op in ops {
                match op {
                    ZdiOp::Start => {
                        high(TDI);
                        drive(TDI);
                        high(TCK);
                        low(TDI);
                    }
                    ZdiOp::Write { value, bits } => {
                        for i in (0..bits).rev() {
                            write_bit(value >> i & 1 != 0);
                        }
                    }
                    ZdiOp::Read => {
                        let mut value = 0u8;
                        for _ in 0..8 {
                            value = value << 1 | u8::from(read_bit());
                        }

                        if let Some(d) = reads.next() {
                            *d = value;
                        }
                    }
                    ZdiOp::DelayUs(us) => Ets::delay_us(u32::from(us)),
                    ZdiOp::ClockHigh => {
                        high(TCK);
                        drive(TCK);
                    }
                }
            }
        });
    }
}
