use crate::io::{inb, outb};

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

pub fn read_datetime() -> DateTime {
    unsafe {
        for _ in 0..10_000 {
            if !is_updating() {
                break;
            }
            core::hint::spin_loop();
        }

        let mut sec = cmos_read(0x00);
        let mut min = cmos_read(0x02);
        let mut hour = cmos_read(0x04);
        let weekday = cmos_read(0x06);
        let mut day = cmos_read(0x07);
        let mut month = cmos_read(0x08);
        let mut year = cmos_read(0x09);
        let reg_b = cmos_read(0x0B);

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
