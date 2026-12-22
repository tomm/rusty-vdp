//! The real-time clock (`VDU 23, 0, &87`, and VDP variables `&0200` to
//! `&0208`), as agon-vdp's, which is the ESP32's system time read and set
//! through the ESP32Time library (2.0.4). There is no battery: the system
//! time starts at 0 (1970) when the VDP starts, but agon-vdp reads that as
//! 2035-12-31 23:59:59, so a second later it is 2036-01-01 (a Saturday),
//! until MOS sets the time: see below.
//!
//! The time is UTC (agon-vdp sets no time zone). ESP32Time's quirks are
//! kept, so what is read back matches agon-vdp:
//! - Setting a time converts it as `mktime` does: values out of range
//!   carry over (the 31st of February is the 3rd of March, hour 24 is
//!   midnight the next day). Milliseconds restart at 0.
//! - The seconds since 1970 pass through a 32-bit `unsigned long`. Times
//!   after 2035 are stored 64 years earlier and moved back when read: the
//!   day of the week read is then 3 days out (64 years is not whole weeks).
//!   ESP32Time keeps whether it did that in RTC slow memory, which vdp-gl's
//!   PS/2 ULP program overwrites at startup: so agon-vdp starts as if a
//!   time after 2035 had been set (see PLATFORM-VDP-BUGS.md).
//! - The system time on the ESP32 is a 32-bit `time_t`.

use std::time::{Duration, Instant};

use crate::protocol::PACKET_RTC;
use crate::{Hal, RustyVdp};

/// 1-byte years are offset from this (FatFS's epoch).
pub(crate) const EPOCH_YEAR: i32 = 1980;

pub(crate) const VDPVAR_RTC_YEAR: u16 = 0x0200;
pub(crate) const VDPVAR_RTC_MONTH: u16 = 0x0201;
pub(crate) const VDPVAR_RTC_DAY: u16 = 0x0202;
pub(crate) const VDPVAR_RTC_HOUR: u16 = 0x0203;
pub(crate) const VDPVAR_RTC_MINUTE: u16 = 0x0204;
pub(crate) const VDPVAR_RTC_SECOND: u16 = 0x0205;
pub(crate) const VDPVAR_RTC_MILLIS: u16 = 0x0206;
pub(crate) const VDPVAR_RTC_WEEKDAY: u16 = 0x0207;
pub(crate) const VDPVAR_RTC_YEARDAY: u16 = 0x0208;

/// ESP32Time stores times after this (2035-12-31 23:59:59) less it...
const OVERFLOW_EPOCH: u32 = 2_082_758_399;
/// ...and adds this back when reading, then 64 years.
const OVERFLOW_ADD: i32 = 63_071_999;
const OVERFLOW_YEARS: i32 = 64;

/// A broken-down time, as C's `struct tm` (the year in full).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DateTime {
    pub year: i32,
    /// 0-11.
    pub month: i32,
    /// 1-31.
    pub day: i32,
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
    pub millis: i32,
    /// 0-6, Sunday is 0.
    pub weekday: i32,
    /// 0-365.
    pub yearday: i32,
}

/// The ESP32's system time, as ESP32Time sets and reads it.
pub(crate) struct Rtc {
    /// The system time (`tv_sec`) when last set...
    secs: i32,
    /// ...and when that was.
    set_at: Instant,
    /// ESP32Time's `overflow` flag: the time was set after 2035.
    overflow: bool,
}

impl Rtc {
    /// The clock as agon-vdp starts: a system time of 0 (read as
    /// 2035-12-31 23:59:59) `uptime` ago.
    ///
    /// With a `wall_clock` time (since 1970), the clock starts at that
    /// instead, as if it had been set to it.
    pub(crate) fn new(uptime: Duration, wall_clock: Option<Duration>) -> Self {
        let now = Instant::now();
        let mut rtc = Self {
            secs: 0,
            set_at: now.checked_sub(uptime).unwrap_or(now),
            overflow: true,
        };

        if let Some(t) = wall_clock {
            rtc.set_epoch(t.as_secs() as u32);
            let subsec = Duration::from_nanos(t.subsec_nanos().into());
            rtc.set_at = now.checked_sub(subsec).unwrap_or(now);
        }

        rtc
    }

    /// The system time: seconds since 1970 (a 32-bit `time_t`) and
    /// milliseconds.
    fn system_time(&self) -> (i32, i32) {
        let elapsed = self.set_at.elapsed();
        let secs = self.secs.wrapping_add(elapsed.as_secs() as i32);

        (secs, elapsed.subsec_millis() as i32)
    }

    /// ESP32Time's `getTimeStruct`, plus `getMillis`.
    pub(crate) fn now(&self) -> DateTime {
        let (secs, millis) = self.system_time();

        let mut t = if self.overflow {
            let mut t = from_secs(secs.wrapping_add(OVERFLOW_ADD).into());
            t.year += OVERFLOW_YEARS;
            t
        } else {
            from_secs(secs.into())
        };

        t.millis = millis;
        t
    }

    /// ESP32Time's `setTime(sc, mn, hr, dy, mt, yr)`: `mt` is 1-12.
    pub(crate) fn set(&mut self, sc: i32, mn: i32, hr: i32, dy: i32, mt: i32, yr: i32) {
        // mktime into a 32-bit time_t, then an unsigned long.
        self.set_epoch(mktime(yr, mt - 1, dy, hr, mn, sc) as u32);
    }

    /// ESP32Time's `setTime(epoch)`: seconds since 1970.
    fn set_epoch(&mut self, epoch: u32) {
        self.overflow = epoch > OVERFLOW_EPOCH;

        let secs = if self.overflow {
            epoch - OVERFLOW_EPOCH
        } else {
            epoch
        };

        self.secs = secs as i32;
        self.set_at = Instant::now();
    }
}

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar
/// (`month` 1-12).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);

    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;

    era * 146_097 + doe - 719_468
}

/// The date (year, month 1-12, day) of a day since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);

    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);

    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// C's `mktime` in UTC (`month` 0-11): out-of-range values carry over.
/// The result is truncated to a 32-bit `time_t`, as on the ESP32.
fn mktime(year: i32, month: i32, day: i32, hour: i32, minute: i32, second: i32) -> i32 {
    let (year, month) = (i64::from(year), i64::from(month));

    let days = days_from_civil(year + month.div_euclid(12), month.rem_euclid(12) + 1, 1)
        + i64::from(day)
        - 1;

    let secs = days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
    secs as i32
}

/// C's `gmtime` (`localtime` with no time zone).
fn from_secs(secs: i64) -> DateTime {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);

    DateTime {
        year: year as i32,
        month: month as i32 - 1,
        day: day as i32,
        hour: (rem / 3_600) as i32,
        minute: (rem / 60 % 60) as i32,
        second: (rem % 60) as i32,
        millis: 0,
        // 1970-01-01 was a Thursday.
        weekday: (days + 4).rem_euclid(7) as i32,
        yearday: (days - days_from_civil(year, 1, 1)) as i32,
    }
}

impl<H: Hal> RustyVdp<H> {
    /// `VDU 23, 0, &87, mode, [args]`: 0 sends the time to MOS, 1 sets it
    /// from `year - 1980` (signed), month (1-12), day, hour, minute and
    /// second. Years before 1970 are ignored.
    pub(crate) fn vdu_sys_rtc(&mut self) {
        match self.read_byte_t() {
            Some(0) => self.send_time(),
            Some(1) => {
                let mut b = [0i32; 6];
                for v in &mut b {
                    let Some(x) = self.read_byte_t() else { return };
                    *v = x.into();
                }

                let [yr, mo, da, ho, mi, se] = b;
                let yr = EPOCH_YEAR + i32::from(yr as u8 as i8);

                if yr >= 1970 {
                    self.rtc.set(se, mi, ho, da, mo, yr);
                }
            }
            _ => {}
        }
    }

    /// Send the time to MOS: agon-vdp's `vdp_time_t`, bit fields packed
    /// from the bottom of a little-endian word (month 0-11 in 4 bits, day
    /// in 5, day of the week in 3, day of the year in 9, hour in 5, minute
    /// in 6), then the second and the year less 1980.
    fn send_time(&mut self) {
        let t = self.rtc.now();

        let bits = (t.month as u32 & 0xF)
            | (t.day as u32 & 0x1F) << 4
            | (t.weekday as u32 & 0x7) << 9
            | (t.yearday as u32 & 0x1FF) << 12
            | (t.hour as u32 & 0x1F) << 21
            | (t.minute as u32 & 0x3F) << 26;

        let mut packet = [0u8; 6];
        packet[..4].copy_from_slice(&bits.to_le_bytes());
        packet[4] = t.second as u8;
        packet[5] = (t.year - EPOCH_YEAR) as u8;

        self.send_packet(PACKET_RTC, &packet);
    }

    /// An RTC VDP variable, if `id` is one.
    pub(crate) fn rtc_variable(&self, id: u16) -> Option<u16> {
        if !(VDPVAR_RTC_YEAR..=VDPVAR_RTC_YEARDAY).contains(&id) {
            return None;
        }

        let t = self.rtc.now();
        let v = match id {
            VDPVAR_RTC_YEAR => t.year,
            VDPVAR_RTC_MONTH => t.month,
            VDPVAR_RTC_DAY => t.day,
            VDPVAR_RTC_HOUR => t.hour,
            VDPVAR_RTC_MINUTE => t.minute,
            VDPVAR_RTC_SECOND => t.second,
            VDPVAR_RTC_MILLIS => t.millis,
            VDPVAR_RTC_WEEKDAY => t.weekday,
            _ => t.yearday,
        };

        Some(v as u16)
    }

    /// Set an RTC VDP variable; false if `id` is not one. As agon-vdp,
    /// the other parts of the time are passed back with the month as read
    /// (0-11) where 1-12 is wanted, so setting anything but the month moves
    /// it back a month (see PLATFORM-VDP-BUGS.md). Milliseconds, the day of
    /// the week and the day of the year cannot be set.
    pub(crate) fn set_rtc_variable(&mut self, id: u16, value: u16) -> bool {
        if !(VDPVAR_RTC_YEAR..=VDPVAR_RTC_YEARDAY).contains(&id) {
            return false;
        }

        let t = self.rtc.now();
        let v = i32::from(value);
        let (sc, mn, hr, dy, mt, yr) = (t.second, t.minute, t.hour, t.day, t.month, t.year);

        match id {
            VDPVAR_RTC_YEAR => self.rtc.set(sc, mn, hr, dy, mt, v),
            VDPVAR_RTC_MONTH => self.rtc.set(sc, mn, hr, dy, v, yr),
            VDPVAR_RTC_DAY => self.rtc.set(sc, mn, hr, v, mt, yr),
            VDPVAR_RTC_HOUR => self.rtc.set(sc, mn, v, dy, mt, yr),
            VDPVAR_RTC_MINUTE => self.rtc.set(sc, v, hr, dy, mt, yr),
            VDPVAR_RTC_SECOND => self.rtc.set(v, mn, hr, dy, mt, yr),
            _ => {}
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(rtc: &mut Rtc, y: i32, mo: i32, d: i32, h: i32, mi: i32, s: i32) -> DateTime {
        rtc.set(s, mi, h, d, mo, y);
        rtc.now()
    }

    fn ymd(t: DateTime) -> (i32, i32, i32, i32, i32, i32, i32, i32) {
        (
            t.year, t.month, t.day, t.hour, t.minute, t.second, t.weekday, t.yearday,
        )
    }

    #[test]
    fn starts_at_2036() {
        let t = Rtc::new(Duration::ZERO, None).now();
        assert_eq!(ymd(t), (2035, 11, 31, 23, 59, 59, 5, 364));
    }

    #[test]
    fn starts_at_the_wall_clock() {
        // 2026-12-10 13:45:30.25, and 2050-06-15 12:00:00.
        let rtc = Rtc::new(
            Duration::ZERO,
            Some(Duration::from_millis(1_796_910_330_250)),
        );
        let t = rtc.now();

        assert_eq!(ymd(t), (2026, 11, 10, 13, 45, 30, 4, 343));
        assert!((250..300).contains(&t.millis));

        let t = Rtc::new(Duration::ZERO, Some(Duration::from_secs(2_538_907_200))).now();
        assert_eq!((t.year, t.month, t.day, t.hour), (2050, 5, 15, 12));
    }

    #[test]
    fn set_and_read() {
        let mut rtc = Rtc::new(Duration::ZERO, None);

        // Thursday 10 December 2026.
        let t = set(&mut rtc, 2026, 12, 10, 13, 45, 30);
        assert_eq!(ymd(t), (2026, 11, 10, 13, 45, 30, 4, 343));

        // Leap day.
        let t = set(&mut rtc, 2024, 2, 29, 0, 0, 0);
        assert_eq!(ymd(t), (2024, 1, 29, 0, 0, 0, 4, 59));
    }

    #[test]
    fn mktime_carries_over() {
        let mut rtc = Rtc::new(Duration::ZERO, None);

        let t = set(&mut rtc, 2023, 2, 31, 0, 0, 0);
        assert_eq!((t.month, t.day), (2, 3));

        let t = set(&mut rtc, 2023, 12, 31, 24, 0, 0);
        assert_eq!((t.year, t.month, t.day, t.hour), (2024, 0, 1, 0));

        let t = set(&mut rtc, 2023, 0, 15, 0, 0, 0);
        assert_eq!((t.year, t.month, t.day), (2022, 11, 15));
    }

    #[test]
    fn after_2035() {
        let mut rtc = Rtc::new(Duration::ZERO, None);

        let t = set(&mut rtc, 2050, 6, 15, 12, 0, 0);
        assert!(rtc.overflow);

        // The date reads back; the weekday is 3 days out (it was a
        // Wednesday).
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.yearday),
            (2050, 5, 15, 12, 165)
        );
        assert_eq!(t.weekday, (3 + 7 - 3) % 7);

        let t = set(&mut rtc, 2035, 12, 31, 23, 59, 59);
        assert!(!rtc.overflow);
        assert_eq!(ymd(t), (2035, 11, 31, 23, 59, 59, 1, 364));
    }

    #[test]
    fn reads_with_vdp_variables() {
        let mut vdp = crate::tests::booted_vdp(&[]);

        // VDU 23, 0, &87, 1: 2026-12-10 13:45:30.
        vdp.write_vdu(&[23, 0, 0x87, 1, 46, 12, 10, 13, 45, 30]);

        let vars: Vec<_> = (VDPVAR_RTC_YEAR..=VDPVAR_RTC_YEARDAY)
            .filter(|&id| id != VDPVAR_RTC_MILLIS)
            .map(|id| vdp.vdp_variable(id).unwrap())
            .collect();
        assert_eq!(vars, [2026, 11, 10, 13, 45, 30, 4, 343]);

        // Setting the hour moves the month back (agon-vdp's bug).
        vdp.write_vdu(&[23, 0, 0xF8, 3, 2, 9, 0]);
        assert_eq!(vdp.vdp_variable(VDPVAR_RTC_HOUR), Some(9));
        assert_eq!(vdp.vdp_variable(VDPVAR_RTC_MONTH), Some(10));

        // Setting the month takes 1-12.
        vdp.write_vdu(&[23, 0, 0xF8, 1, 2, 12, 0]);
        assert_eq!(vdp.vdp_variable(VDPVAR_RTC_MONTH), Some(11));

        // Years before 1970 are ignored: -11 is 1969.
        vdp.write_vdu(&[23, 0, 0x87, 1, 245, 1, 1, 0, 0, 0]);
        assert_eq!(vdp.vdp_variable(VDPVAR_RTC_YEAR), Some(2026));
    }

    #[test]
    fn sends_the_time() {
        let mut vdp = crate::tests::booted_vdp(&[]);
        vdp.write_vdu(&[23, 0, 0x87, 1, 46, 12, 10, 13, 45, 30]);
        vdp.hal().vdp_tx.clear();
        vdp.write_vdu(&[23, 0, 0x87, 0]);

        let bits: u32 = 11 | 10 << 4 | 4 << 9 | 343 << 12 | 13 << 21 | 45 << 26;
        let b = bits.to_le_bytes();
        assert_eq!(vdp.hal().vdp_tx, [0x87, 6, b[0], b[1], b[2], b[3], 30, 46]);
    }
}
