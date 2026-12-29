use core::sync::atomic::{AtomicI64, Ordering};

use crate::io::{inb, outb};

static UNIX_OFFSET: AtomicI64 = AtomicI64::new(0);

pub fn set_unix_offset(delta_secs: i64) {
    UNIX_OFFSET.store(delta_secs, Ordering::Release);
}

pub fn unix_offset() -> i64 {
    UNIX_OFFSET.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    pub fn weekday_es(&self) -> &'static str {
        match self.weekday {
            1 => "Dom",
            2 => "Lun",
            3 => "Mar",
            4 => "Mié",
            5 => "Jue",
            6 => "Vie",
            7 => "Sáb",
            _ => "Día",
        }
    }

    pub fn month_es(&self) -> &'static str {
        match self.month {
            1 => "Ene",
            2 => "Feb",
            3 => "Mar",
            4 => "Abr",
            5 => "May",
            6 => "Jun",
            7 => "Jul",
            8 => "Ago",
            9 => "Sep",
            10 => "Oct",
            11 => "Nov",
            12 => "Dic",
            _ => "---",
        }
    }
}

unsafe fn cmos_read(reg: u8) -> u8 {
    outb(0x70, reg | 0x80); // Keep NMI masked while reading
    inb(0x71)
}

unsafe fn is_updating() -> bool {
    (cmos_read(0x0A) & 0x80) != 0
}

#[inline]
fn bcd_to_bin(val: u8) -> u8 {
    (val & 0x0F) + ((val >> 4) * 10)
}

/// Reads the raw hardware CMOS RTC date and time without NTP/software offset.
#[cfg(target_arch = "wasm32")]
pub fn read_raw_datetime() -> DateTime {
    unix_to_datetime(crate::web::local_unix_secs())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn read_raw_datetime() -> DateTime {
    // The desktop asks for the time on every loop; each CMOS read is a dozen
    // slow port accesses (VM exits). Reuse a reading for 200 ms, advanced by
    // the uptime clock.
    use core::sync::atomic::AtomicU64;
    static CACHE_MS: AtomicU64 = AtomicU64::new(u64::MAX);
    static CACHE_UNIX: AtomicI64 = AtomicI64::new(0);
    let now_ms = crate::timer::uptime_ms();
    let at = CACHE_MS.load(Ordering::Acquire);
    if at != u64::MAX && now_ms >= at && now_ms - at < 200 {
        let base = CACHE_UNIX.load(Ordering::Acquire);
        // Only the seconds part may have moved on; recompute from the base.
        return unix_to_datetime(base + ((now_ms - at) / 1000) as i64);
    }
    let dt = read_cmos_datetime();
    CACHE_UNIX.store(datetime_to_unix(dt), Ordering::Release);
    CACHE_MS.store(now_ms, Ordering::Release);
    dt
}

#[cfg(not(target_arch = "wasm32"))]
fn read_cmos_datetime() -> DateTime {
    unsafe {
        // The index/data port pair is shared by every CPU and thread: without a
        // lock (interrupts off) another reader can switch the index between our
        // write and read, giving garbage dates (seen as TLS "certificate expired"
        // and clock jumps). Read twice until both reads agree, so a read that
        // straddles an RTC update is never used.
        static CMOS_LOCK: crate::memory::SpinLock<()> = crate::memory::SpinLock::new(());
        let regs = {
            let _g = CMOS_LOCK.lock();
            let read = || -> [u8; 8] {
                [
                    cmos_read(0x00),
                    cmos_read(0x02),
                    cmos_read(0x04),
                    cmos_read(0x06),
                    cmos_read(0x07),
                    cmos_read(0x08),
                    cmos_read(0x09),
                    cmos_read(0x0B),
                ]
            };
            let mut last = [0xFFu8; 8];
            let mut out = [0u8; 8];
            for _ in 0..64 {
                for _ in 0..4_000 {
                    if !is_updating() {
                        break;
                    }
                    core::hint::spin_loop();
                }
                out = read();
                if out == last {
                    break;
                }
                last = out;
            }
            out
        };
        let [mut sec, mut min, mut hour, weekday, mut day, mut month, mut year, reg_b] = regs;

        let is_binary = (reg_b & 0x04) != 0;
        let is_24h = (reg_b & 0x02) != 0;

        if !is_binary {
            sec = bcd_to_bin(sec);
            min = bcd_to_bin(min);
            let pm = (hour & 0x80) != 0;
            hour = bcd_to_bin(hour & 0x7F);
            if !is_24h && pm && hour < 12 {
                hour += 12;
            } else if !is_24h && !pm && hour == 12 {
                hour = 0;
            }
            day = bcd_to_bin(day);
            month = bcd_to_bin(month);
            year = bcd_to_bin(year);
        } else if !is_24h {
            let pm = (hour & 0x80) != 0;
            hour &= 0x7F;
            if pm && hour < 12 {
                hour += 12;
            } else if !pm && hour == 12 {
                hour = 0;
            }
        }

        let full_year = 2000 + year as u16;
        let m_clamped = month.clamp(1, 12);
        let d_clamped = day.clamp(1, 31);
        let computed_weekday = sakamoto_weekday(full_year, m_clamped, d_clamped);
        let _ = weekday;

        DateTime {
            year: full_year,
            month: m_clamped,
            day: d_clamped,
            weekday: computed_weekday,
            hour: hour % 24,
            minute: min % 60,
            second: sec % 60,
        }
    }
}

/// Reads the current system date and time (CMOS RTC + active NTP/software offset).
pub fn read_datetime() -> DateTime {
    let raw = read_raw_datetime();
    let off = UNIX_OFFSET.load(Ordering::Acquire);
    if off == 0 {
        raw
    } else {
        unix_to_datetime(datetime_to_unix(raw).saturating_add(off))
    }
}

/// Converts a Gregorian `DateTime` into Unix seconds since 1970-01-01 00:00:00 UTC.
pub fn datetime_to_unix(dt: DateTime) -> i64 {
    let mut y = dt.year as i64;
    let m = dt.month.clamp(1, 12) as i64;
    let d = dt.day.clamp(1, 31) as i64;
    if m <= 2 {
        y -= 1;
    }
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + (dt.hour as i64) * 3600 + (dt.minute as i64) * 60 + (dt.second as i64)
}

/// Converts Unix seconds since 1970-01-01 00:00:00 UTC into a Gregorian `DateTime`.
pub fn unix_to_datetime(ts: i64) -> DateTime {
    let days = ts.div_euclid(86_400);
    let rem = ts.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y0 = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (mp + if mp < 10 { 3 } else { -9 }) as u8;
    let y = (y0 + if m <= 2 { 1 } else { 0 }).clamp(0, 9999) as u16;
    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    let second = (rem % 60) as u8;
    DateTime {
        year: y,
        month: m,
        day: d,
        weekday: sakamoto_weekday(y, m, d),
        hour,
        minute,
        second,
    }
}

/// Returns 1 (Sunday) .. 7 (Saturday) from a Gregorian date.
fn sakamoto_weekday(year: u16, month: u8, day: u8) -> u8 {
    const T: [u16; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    if month < 3 {
        y = y.saturating_sub(1);
    }
    let idx = (month as usize).saturating_sub(1).min(11);
    let dow = (y + y / 4 - y / 100 + y / 400 + T[idx] + day as u16) % 7;
    (dow as u8) + 1
}
