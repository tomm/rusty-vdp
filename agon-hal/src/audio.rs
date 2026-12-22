//! Audio output: I2S0 DMA into the ESP32's built-in DAC on GPIO25, as
//! agon-vdp (vdp-gl's DAC sound generator).
//!
//! I2S0 runs in LCD mode, 16-bit mono, with vdp-gl's clock source and
//! dividers, so the sample rate is exactly agon-vdp's.
//! The DAC takes the high byte of each 16-bit sample. In each 32-bit DMA
//! word the two samples go out high half first: sample `i` of a buffer is
//! at `i ^ 1`.
//!
//! The DMA loops over a ring of [`BUFFERS`] buffers of [`SAMPLES`] samples.
//! When it finishes one, the I2S0 interrupt only notifies the audio task,
//! pinned to core 1 (away from the VDU loop on core 0), which pulls the
//! next samples from the core's sound system into that buffer. It has the
//! rest of the ring's playing time (about 23ms at 16384Hz) to do so. The
//! video interrupt, also on core 1, is at a higher level than the I2S0
//! interrupt, so it preempts both: audio absorbs the delay in that slack.
//! Time in the sound system so follows the DAC's clock.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering, compiler_fence};
use std::sync::Arc;
use std::thread;

use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::gpio::{Gpio25, Pin};
use esp_idf_svc::hal::i2s::I2S0;
use esp_idf_svc::hal::task;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::sys::{
    _frxt_setup_switch, BaseType_t, DR_REG_RTCIO_BASE, DR_REG_SENS_BASE, ESP_INTR_FLAG_LEVEL1,
    ESP_OK, TickType_t, eNotifyAction_eSetBits, esp_intr_alloc, intr_handle_t,
    periph_interrupt_t_ETS_I2S0_INTR_SOURCE, periph_module_enable,
    periph_module_t_PERIPH_I2S0_MODULE, rtc_gpio_init, rtc_gpio_mode_t_RTC_GPIO_MODE_DISABLED,
    rtc_gpio_pulldown_dis, rtc_gpio_pullup_dis, rtc_gpio_set_direction, tskTaskControlBlock,
    xTaskGenericNotifyFromISR,
};
use vdp_core::audio::{AudioSource, SILENCE};

use crate::i2s;
use crate::mem::CapsBuffer;

/// DMA buffers in the ring.
const BUFFERS: usize = 4;
/// Samples per DMA buffer.
const SAMPLES: usize = 128;
/// The clock vdp-gl computes I2S0's dividers for (`APB_CLK_FREQ`).
const APB_CLOCK_HZ: f64 = 80_000_000.0;
/// FreeRTOS priority of the audio task: above the main (VDU) task.
const TASK_PRIORITY: u8 = 15;
const TASK_STACK: usize = 6 * 1024;
/// How long the audio task waits for the DMA before saying so (ticks).
const STALL_TICKS: TickType_t = 1000;

/// The DAC: RTC IO pad register of DAC channel 1 (GPIO25) and SENS
/// registers (soc/esp32/register/soc/{rtc_io,sens}_reg.h).
const RTC_IO_PAD_DAC1: u32 = DR_REG_RTCIO_BASE + 0x84;
const PDAC1_DAC_XPD_FORCE: u32 = 1 << 10;
const PDAC1_XPD_DAC: u32 = 1 << 18;
const SENS_SAR_DAC_CTRL1: u32 = DR_REG_SENS_BASE + 0x98;
/// The DAC takes its data from I2S0 ...
const SENS_DAC_DIG_FORCE: u32 = 1 << 22;
/// ... latched on the inverted clock.
const SENS_DAC_CLK_INV: u32 = 1 << 25;
const SENS_SAR_MEAS_CTRL2: u32 = DR_REG_SENS_BASE + 0xa0;
/// ADC1 conversions drive the DAC: off.
const SENS_SAR1_DAC_XPD_FSM: u32 = 1 << 0;

/// The peripheral and pin audio output uses.
pub struct AudioPins {
    pub i2s0: I2S0<'static>,
    pub dac: Gpio25<'static>,
}

/// Audio output, running on its own task once started.
pub struct Audio {
    pins: Option<AudioPins>,
    /// Buffers the DMA replayed because the task did not refill them in
    /// time, since last taken.
    underruns: Arc<AtomicU32>,
    /// Times the task waited [`STALL_TICKS`] with no buffer finishing.
    stalls: Arc<AtomicU32>,
}

/// What the interrupt handler works from. Leaked: the output runs for
/// good.
struct Shared {
    /// Address of the first DMA descriptor.
    descriptors: u32,
    /// The audio task, to notify.
    task: AtomicPtr<tskTaskControlBlock>,
}

/// I2S0 interrupt: a buffer has been sent; tell the audio task which.
///
/// In IRAM, as the video interrupt, so it never waits on the flash cache.
/// It calls only FreeRTOS's ISR functions, which are in IRAM too, directly:
/// esp-idf-hal's `notify_and_yield` wrapper is in flash.
#[unsafe(link_section = ".iram1.audio_isr")]
unsafe extern "C" fn isr(arg: *mut c_void) {
    use i2s::*;

    // SAFETY: arg is the leaked Shared; I2S0 is owned by the audio task,
    // which only touches the registers below before enabling this
    // interrupt or to change the clock.
    unsafe {
        let s = &*(arg as *const Shared);
        let status = Regs::I2S0.read(INT_ST);
        Regs::I2S0.write(INT_CLR, status);

        if status & OUT_EOF_INT == 0 {
            return;
        }

        let desc = Regs::I2S0.read(OUT_EOF_DES_ADDR);
        let index = desc.wrapping_sub(s.descriptors) / size_of::<DmaDescriptor>() as u32;
        let task = s.task.load(Ordering::Relaxed);
        if task.is_null() {
            return;
        }

        let mut woken: BaseType_t = 0;
        xTaskGenericNotifyFromISR(
            task,
            0,
            1 << (index & 31),
            eNotifyAction_eSetBits,
            ptr::null_mut(),
            &mut woken,
        );

        if woken != 0 {
            // portYIELD_FROM_ISR on Xtensa: switch to the audio task as
            // the interrupt returns.
            _frxt_setup_switch();
        }
    }
}

impl Audio {
    pub fn new(pins: AudioPins) -> Self {
        Self {
            pins: Some(pins),
            underruns: Arc::default(),
            stalls: Arc::default(),
        }
    }

    /// Start output, pulling from `source`. Only the first call does
    /// anything.
    pub fn start(&mut self, source: AudioSource) {
        let Some(pins) = self.pins.take() else {
            return;
        };

        let underruns = self.underruns.clone();
        let stalls = self.stalls.clone();
        let config = ThreadSpawnConfiguration {
            name: Some(c"audio"),
            stack_size: TASK_STACK,
            priority: TASK_PRIORITY,
            pin_to_core: Some(Core::Core1),
            ..Default::default()
        };

        config.set().expect("audio task configuration");
        thread::spawn(move || run(pins, source, &underruns, &stalls));

        // Threads spawned from here on go on core 0, as the pthread default
        // (sdkconfig.defaults): core 1 is for video and audio only.
        ThreadSpawnConfiguration {
            pin_to_core: Some(Core::Core0),
            ..Default::default()
        }
        .set()
        .expect("default task configuration");
    }

    /// Buffers replayed stale since the last call, and stalls: the task
    /// waiting a long time for the DMA.
    pub fn take_problems(&self) -> (u32, u32) {
        (
            self.underruns.swap(0, Ordering::Relaxed),
            self.stalls.swap(0, Ordering::Relaxed),
        )
    }
}

/// I2S0 clock dividers for `rate` Hz: `(n, b, a, m)` giving
/// `APB / (n + b / a) / m`, chosen as vdp-gl chooses them: the smallest `m`
/// that brings `n` under 255, then the fraction `b / a` (`a` < 64) nearest
/// the remainder, the first found on a tie.
fn dividers(rate: u32) -> (u32, u32, u32, u32) {
    let ideal = APB_CLOCK_HZ / f64::from(rate.max(1));

    let mut m = 1;
    while ideal / f64::from(m) >= 255.0 {
        m += 1;
    }

    let target = ideal / f64::from(m);
    let n = target as u32;
    let fraction = target - f64::from(n);

    let (mut best_a, mut best_b, mut best_error) = (1, 0, 1.0);
    for a in 1..64u32 {
        let b0 = (fraction * f64::from(a)) as u32;
        for b in [b0, b0 + 1] {
            if b > 63 {
                continue;
            }
            let error = (f64::from(n) + f64::from(b) / f64::from(a) - target).abs();
            if error < best_error {
                (best_a, best_b, best_error) = (a, b, error);
            }
        }
    }

    (n, best_b, best_a, m)
}

/// Set I2S0's clock for `rate` Hz.
///
/// # Safety
/// Caller must own I2S0.
unsafe fn set_rate(rate: u32) {
    use i2s::*;

    let (n, b, a, m) = dividers(rate);
    unsafe {
        // CLKA_ENA clear: the default (PLL) clock source, as vdp-gl.
        Regs::I2S0.write(
            CLKM_CONF,
            (n << CLKM_DIV_NUM_S) | (b << CLKM_DIV_B_S) | (a << CLKM_DIV_A_S),
        );
        Regs::I2S0.write(
            SAMPLE_RATE_CONF,
            (16 << TX_BITS_MOD_S) | (m << TX_BCK_DIV_NUM_S),
        );
    }
}

/// Route GPIO25 to DAC channel 1, power it up and feed it from I2S0.
///
/// # Safety
/// Caller must own GPIO25 and I2S0.
unsafe fn enable_dac(pin: &Gpio25<'static>) {
    let gpio = i32::from(pin.pin());
    unsafe {
        rtc_gpio_init(gpio);
        rtc_gpio_set_direction(gpio, rtc_gpio_mode_t_RTC_GPIO_MODE_DISABLED);
        rtc_gpio_pullup_dis(gpio);
        rtc_gpio_pulldown_dis(gpio);

        let set = |reg: u32, bits: u32| {
            let p = reg as *mut u32;
            p.write_volatile(p.read_volatile() | bits);
        };

        let clear = |reg: u32, bits: u32| {
            let p = reg as *mut u32;
            p.write_volatile(p.read_volatile() & !bits);
        };

        set(RTC_IO_PAD_DAC1, PDAC1_DAC_XPD_FORCE | PDAC1_XPD_DAC);
        clear(SENS_SAR_MEAS_CTRL2, SENS_SAR1_DAC_XPD_FSM);
        set(SENS_SAR_DAC_CTRL1, SENS_DAC_DIG_FORCE | SENS_DAC_CLK_INV);
    }
}

/// Fill a DMA buffer from 8-bit samples.
fn fill(buffer: &mut [u16], samples: &[u8; SAMPLES]) {
    for (i, &s) in samples.iter().enumerate() {
        buffer[i ^ 1] = u16::from(s) << 8;
    }
}

/// The audio task: set up I2S0 and the DAC, then refill buffers as the DMA
/// finishes them, forever.
fn run(pins: AudioPins, source: AudioSource, underruns: &AtomicU32, stalls: &AtomicU32) {
    use i2s::*;

    let mut buffers: Vec<CapsBuffer<u16>> = (0..BUFFERS)
        .map(|_| CapsBuffer::dma(SAMPLES).expect("audio DMA buffer"))
        .collect();
    let mut descriptors = CapsBuffer::<DmaDescriptor>::dma(BUFFERS).expect("audio descriptors");
    let silence = [SILENCE; SAMPLES];

    for (i, b) in buffers.iter_mut().enumerate() {
        fill(b, &silence);
        descriptors[i].set(b.as_ptr().cast(), SAMPLES * 2, true);
    }

    let base = descriptors.as_ptr() as u32;
    for i in 0..BUFFERS {
        descriptors[i].next = base + ((i + 1) % BUFFERS * size_of::<DmaDescriptor>()) as u32;
    }

    // The interrupt notifies this task; it is allocated here, so it runs on
    // this task's core too.
    let shared: &'static Shared = Box::leak(Box::new(Shared {
        descriptors: base,
        task: AtomicPtr::new(task::current().expect("audio task handle")),
    }));

    let mut rate = source.sample_rate();
    // SAFETY: this task owns I2S0 and GPIO25 (pins), and keeps the
    // descriptors and buffers for good.
    unsafe {
        periph_module_enable(periph_module_t_PERIPH_I2S0_MODULE);
        Regs::I2S0.pulse(CONF, TX_RESET);
        Regs::I2S0.pulse(LC_CONF, OUT_RST);
        Regs::I2S0.pulse(CONF, TX_FIFO_RESET);

        // Right channel data on both (GPIO25 is the right), 16-bit
        // single-channel FIFO.
        Regs::I2S0.write(CONF_CHAN, 3 << TX_CHAN_MOD_S);
        Regs::I2S0.write(
            FIFO_CONF,
            TX_FIFO_MOD_FORCE_EN | (1 << TX_FIFO_MOD_S) | DSCR_EN,
        );
        Regs::I2S0.clear(CONF, TX_START | TX_SLAVE_MOD | TX_SHORT_SYNC | TX_MSB_SHIFT);
        Regs::I2S0.set(CONF, TX_MONO | TX_MSB_RIGHT | TX_RIGHT_FIRST);
        Regs::I2S0.write(CONF2, LCD_EN);
        set_rate(rate);

        let mut intr: intr_handle_t = ptr::null_mut();
        let err = esp_intr_alloc(
            periph_interrupt_t_ETS_I2S0_INTR_SOURCE as i32,
            ESP_INTR_FLAG_LEVEL1 as i32,
            Some(isr),
            ptr::from_ref(shared).cast_mut().cast(),
            &mut intr,
        );
        assert_eq!(err, ESP_OK, "audio interrupt");

        Regs::I2S0.write(INT_CLR, 0xffff_ffff);
        Regs::I2S0.write(INT_ENA, OUT_EOF_INT);

        compiler_fence(Ordering::SeqCst);
        Regs::I2S0.write(OUT_LINK, (base & OUTLINK_ADDR_M) | OUTLINK_START);
        Regs::I2S0.set(CONF, TX_START);
        enable_dac(&pins.dac);
    }

    let mut samples = [SILENCE; SAMPLES];
    // The buffer the DMA finishes next.
    let mut next = 0;

    loop {
        let Some(done) = task::wait_notification(STALL_TICKS) else {
            stalls.fetch_add(1, Ordering::Relaxed);
            continue;
        };

        let done = done.get();
        // Every finished buffer is refilled; if all of them finished
        // since the last wake, the DMA has gone round again on stale data.
        if done.count_ones() as usize >= BUFFERS {
            underruns.fetch_add(1, Ordering::Relaxed);
        }

        // Refill in the order they play, from the one due to finish next.
        let mut i = next;
        for _ in 0..BUFFERS {
            if done & (1 << i) != 0 {
                source.render(&mut samples);
                fill(&mut buffers[i], &samples);
                next = (i + 1) % BUFFERS;
            }
            i = (i + 1) % BUFFERS;
        }

        compiler_fence(Ordering::SeqCst);

        let new_rate = source.sample_rate();
        if new_rate != rate {
            rate = new_rate;
            // SAFETY: this task owns I2S0.
            unsafe { set_rate(rate) };
        }
    }
}
