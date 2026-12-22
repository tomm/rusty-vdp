//! I2S registers (soc/esp32/register/soc/i2s_reg.h) and DMA descriptors,
//! shared by video (I2S1) and audio (I2S0).

use esp_idf_svc::sys::DR_REG_I2S_BASE;

use crate::mem::Zeroable;

pub const CONF: u32 = 0x0008;
pub const INT_ST: u32 = 0x0010;
pub const INT_ENA: u32 = 0x0014;
pub const INT_CLR: u32 = 0x0018;
pub const OUT_EOF_DES_ADDR: u32 = 0x0038;
pub const TIMING: u32 = 0x001c;
pub const FIFO_CONF: u32 = 0x0020;
pub const CONF_CHAN: u32 = 0x002c;
pub const OUT_LINK: u32 = 0x0030;
pub const LC_CONF: u32 = 0x0060;
pub const CONF1: u32 = 0x00a0;
pub const CONF2: u32 = 0x00a8;
pub const CLKM_CONF: u32 = 0x00ac;
pub const SAMPLE_RATE_CONF: u32 = 0x00b0;

// INT_*
pub const OUT_EOF_INT: u32 = 1 << 12;

// CONF
pub const TX_RESET: u32 = 1 << 0;
pub const TX_FIFO_RESET: u32 = 1 << 2;
pub const TX_START: u32 = 1 << 4;
pub const TX_SLAVE_MOD: u32 = 1 << 6;
pub const TX_RIGHT_FIRST: u32 = 1 << 8;
pub const TX_MSB_SHIFT: u32 = 1 << 10;
pub const TX_SHORT_SYNC: u32 = 1 << 12;
pub const TX_MONO: u32 = 1 << 14;
pub const TX_MSB_RIGHT: u32 = 1 << 16;

// LC_CONF
pub const OUT_RST: u32 = 1 << 1;
pub const AHBM_FIFO_RST: u32 = 1 << 2;
pub const AHBM_RST: u32 = 1 << 3;
pub const OUTDSCR_BURST_EN: u32 = 1 << 9;
pub const OUT_DATA_BURST_EN: u32 = 1 << 11;

// CONF2
pub const LCD_TX_WRX2_EN: u32 = 1 << 1;
pub const LCD_EN: u32 = 1 << 5;

// SAMPLE_RATE_CONF
pub const TX_BCK_DIV_NUM_S: u32 = 0;
pub const TX_BITS_MOD_S: u32 = 12;

// FIFO_CONF
pub const TX_DATA_NUM_S: u32 = 6;
pub const DSCR_EN: u32 = 1 << 12;
pub const TX_FIFO_MOD_S: u32 = 13;
pub const TX_FIFO_MOD_FORCE_EN: u32 = 1 << 19;

// CONF1
pub const TX_PCM_BYPASS: u32 = 1 << 3;

// CONF_CHAN
pub const TX_CHAN_MOD_S: u32 = 0;

// OUT_LINK
pub const OUTLINK_ADDR_M: u32 = 0xFFFFF;
pub const OUTLINK_STOP: u32 = 1 << 28;
pub const OUTLINK_START: u32 = 1 << 29;

// CLKM_CONF
pub const CLKM_DIV_NUM_S: u32 = 0;
pub const CLKM_DIV_B_S: u32 = 8;
pub const CLKM_DIV_A_S: u32 = 14;
pub const CLKA_ENA: u32 = 1 << 21;

/// One I2S port's registers.
#[derive(Clone, Copy)]
pub struct Regs(u32);

impl Regs {
    /// `REG_I2S_BASE(0)`.
    pub const I2S0: Regs = Regs(DR_REG_I2S_BASE);
    /// `REG_I2S_BASE(1)`.
    pub const I2S1: Regs = Regs(DR_REG_I2S_BASE + 0x1E000);

    fn addr(self, offset: u32) -> *mut u32 {
        (self.0 + offset) as *mut u32
    }

    /// # Safety
    /// Caller must own the peripheral.
    pub unsafe fn write(self, offset: u32, value: u32) {
        unsafe { self.addr(offset).write_volatile(value) }
    }

    /// # Safety
    /// Caller must own the peripheral.
    pub unsafe fn read(self, offset: u32) -> u32 {
        unsafe { self.addr(offset).read_volatile() }
    }

    /// # Safety
    /// Caller must own the peripheral.
    pub unsafe fn set(self, offset: u32, bits: u32) {
        unsafe { self.write(offset, self.read(offset) | bits) }
    }

    /// # Safety
    /// Caller must own the peripheral.
    pub unsafe fn clear(self, offset: u32, bits: u32) {
        unsafe { self.write(offset, self.read(offset) & !bits) }
    }

    /// Pulse reset `bits` high then low.
    ///
    /// # Safety
    /// Caller must own the peripheral.
    pub unsafe fn pulse(self, offset: u32, bits: u32) {
        unsafe {
            self.set(offset, bits);
            self.clear(offset, bits);
        }
    }
}

/// An ESP32 DMA descriptor (`lldesc_t`, esp_rom_lldesc.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DmaDescriptor {
    /// size:12, length:12, offset:5, sosf:1, eof:1, owner:1 (from the LSB).
    pub flags: u32,
    /// Buffer address.
    pub buf: u32,
    /// Next descriptor's address.
    pub next: u32,
}

// SAFETY: all-zero is a valid descriptor (plain integers).
unsafe impl Zeroable for DmaDescriptor {}

impl DmaDescriptor {
    const OWNER_DMA: u32 = 1 << 31;
    const EOF: u32 = 1 << 30;

    /// Point at `len` bytes at `buf`; `eof` raises the I2S `OUT_EOF`
    /// interrupt when they have been sent.
    pub fn set(&mut self, buf: *const u8, len: usize, eof: bool) {
        debug_assert!(len < 4096 && len.is_multiple_of(4));
        let len = len as u32;
        self.flags = Self::OWNER_DMA | if eof { Self::EOF } else { 0 } | (len << 12) | len;
        self.buf = buf as u32;
    }
}
