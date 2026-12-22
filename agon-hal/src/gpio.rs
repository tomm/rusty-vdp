//! GPIOs and ADC1 for terminal mode's FabGL sequences (`ESC _ D`, `W`, `R`,
//! `A`, `C`), with the ESP-IDF calls FabGL makes. As FabGL, any pin given
//! is taken, even one the VDP uses (VGA, PS/2, the UART to the eZ80):
//! only pins the ESP32 does not have are refused.

use esp_idf_svc::sys;

use vdp_core::GpioMode;

/// Whether the ESP32 has GPIO `pin`.
fn exists(pin: i32) -> bool {
    (0..64).contains(&pin) && sys::SOC_GPIO_VALID_GPIO_MASK >> pin & 1 != 0
}

/// FabGL's `configureGPIO`: the pin's IO MUX to GPIO, then its direction.
pub fn configure(pin: i32, mode: GpioMode) {
    if !exists(pin) {
        return;
    }

    let mode = match mode {
        GpioMode::Disabled => sys::gpio_mode_t_GPIO_MODE_DISABLE,
        GpioMode::Input => sys::gpio_mode_t_GPIO_MODE_INPUT,
        GpioMode::Output => sys::gpio_mode_t_GPIO_MODE_OUTPUT,
        GpioMode::OutputOpenDrain => sys::gpio_mode_t_GPIO_MODE_OUTPUT_OD,
        GpioMode::InputOutputOpenDrain => sys::gpio_mode_t_GPIO_MODE_INPUT_OUTPUT_OD,
        GpioMode::InputOutput => sys::gpio_mode_t_GPIO_MODE_INPUT_OUTPUT,
    };

    // SAFETY: plain ESP-IDF calls on a pin that exists.
    unsafe {
        sys::esp_rom_gpio_pad_select_gpio(pin as u32);
        sys::gpio_set_direction(pin, mode);
    }
}

pub fn write(pin: i32, high: bool) {
    if exists(pin) {
        // SAFETY: a plain ESP-IDF call on a pin that exists.
        unsafe { sys::gpio_set_level(pin, u32::from(high)) };
    }
}

pub fn read(pin: i32) -> bool {
    // SAFETY: a plain ESP-IDF call on a pin that exists.
    exists(pin) && unsafe { sys::gpio_get_level(pin) } != 0
}

/// FabGL's `ADC1_GPIO2Channel`: GPIO36-39 are channels 0-3, GPIO32-35
/// channels 4-7; any other pin is channel 0.
fn adc1_channel(pin: i32) -> sys::adc1_channel_t {
    match pin {
        36..=39 => (pin - 36) as sys::adc1_channel_t,
        32..=35 => (pin - 28) as sys::adc1_channel_t,
        _ => 0,
    }
}

/// FabGL passes `bits - 9` as the width, ESP-IDF 4's numbering; ESP-IDF 5
/// numbers widths by their bits. Anything else is refused, as ESP-IDF
/// does.
pub fn adc_configure(bits: i32, attenuation: i32, pin: i32) {
    let channel = adc1_channel(pin);
    // SAFETY: plain ESP-IDF calls; they check their arguments.
    unsafe {
        if (9..=12).contains(&bits) {
            sys::adc1_config_width(bits as sys::adc_bits_width_t);
        }

        if (0..=3).contains(&attenuation) {
            sys::adc1_config_channel_atten(channel, attenuation as sys::adc_atten_t);
        }
    }
}

pub fn adc_read(pin: i32) -> i32 {
    // SAFETY: a plain ESP-IDF call; it checks its argument.
    unsafe { sys::adc1_get_raw(adc1_channel(pin)) }
}
