use alloc::format;
use alloc::string::String;
use orbyt_kernel::rtc::DateTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Es,
    En,
    Ca,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::Es, Language::En, Language::Ca];

    pub fn code(self) -> &'static str {
        match self {
            Language::Es => "ES",
            Language::En => "EN",
            Language::Ca => "CA",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Language::Es => "Español",
            Language::En => "English",
            Language::Ca => "Català",
        }
    }

    pub fn locale_region(self) -> &'static str {
        match self {
            Language::Es => "España / Latinoamérica",
            Language::En => "International / US & UK",
            Language::Ca => "Catalunya / Països Catalans",
        }
    }
}

#[inline]
pub fn tr(lang: Language, es: &'static str, en: &'static str, ca: &'static str) -> &'static str {
    match lang {
        Language::Es => es,
        Language::En => en,
        Language::Ca => ca,
    }
}

pub fn adjust_datetime(dt: DateTime, tz_offset_hours: i8) -> DateTime {
    if tz_offset_hours == 0 {
        return dt;
    }
    let ts = orbyt_kernel::rtc::datetime_to_unix(dt);
    orbyt_kernel::rtc::unix_to_datetime(ts + (tz_offset_hours as i64) * 3600)
}

/// Puts today's date on the Calendar icon (Dock, Launchpad, Spotlight…).
pub fn update_calendar_icon(lang: Language, tz_offset_hours: i8) {
    let dt = adjust_datetime(orbyt_kernel::rtc::read_datetime(), tz_offset_hours);
    orbyt_gfx::icons::set_calendar_date(dt.month, dt.day, lang as u8);
}

pub fn weekday_short(weekday: u8, lang: Language) -> &'static str {
    match (lang, weekday) {
        (Language::Es, 1) => "Dom",
        (Language::Es, 2) => "Lun",
        (Language::Es, 3) => "Mar",
        (Language::Es, 4) => "Mié",
        (Language::Es, 5) => "Jue",
        (Language::Es, 6) => "Vie",
        (Language::Es, 7) => "Sáb",
        (Language::En, 1) => "Sun",
        (Language::En, 2) => "Mon",
        (Language::En, 3) => "Tue",
        (Language::En, 4) => "Wed",
        (Language::En, 5) => "Thu",
        (Language::En, 6) => "Fri",
        (Language::En, 7) => "Sat",
        (Language::Ca, 1) => "Dg",
        (Language::Ca, 2) => "Dl",
        (Language::Ca, 3) => "Dt",
        (Language::Ca, 4) => "Dc",
        (Language::Ca, 5) => "Dj",
        (Language::Ca, 6) => "Dv",
        (Language::Ca, 7) => "Ds",
        _ => "---",
    }
}

pub fn month_short(month: u8, lang: Language) -> &'static str {
    match (lang, month) {
        (Language::Es, 1) => "Ene",
        (Language::Es, 2) => "Feb",
        (Language::Es, 3) => "Mar",
        (Language::Es, 4) => "Abr",
        (Language::Es, 5) => "May",
        (Language::Es, 6) => "Jun",
        (Language::Es, 7) => "Jul",
        (Language::Es, 8) => "Ago",
        (Language::Es, 9) => "Sep",
        (Language::Es, 10) => "Oct",
        (Language::Es, 11) => "Nov",
        (Language::Es, 12) => "Dic",
        (Language::En, 1) => "Jan",
        (Language::En, 2) => "Feb",
        (Language::En, 3) => "Mar",
        (Language::En, 4) => "Apr",
        (Language::En, 5) => "May",
        (Language::En, 6) => "Jun",
        (Language::En, 7) => "Jul",
        (Language::En, 8) => "Aug",
        (Language::En, 9) => "Sep",
        (Language::En, 10) => "Oct",
        (Language::En, 11) => "Nov",
        (Language::En, 12) => "Dec",
        (Language::Ca, 1) => "Gen",
        (Language::Ca, 2) => "Feb",
        (Language::Ca, 3) => "Mar",
        (Language::Ca, 4) => "Abr",
        (Language::Ca, 5) => "Mai",
        (Language::Ca, 6) => "Jun",
        (Language::Ca, 7) => "Jul",
        (Language::Ca, 8) => "Ago",
        (Language::Ca, 9) => "Set",
        (Language::Ca, 10) => "Oct",
        (Language::Ca, 11) => "Nov",
        (Language::Ca, 12) => "Des",
        _ => "---",
    }
}

pub fn weekday_long(weekday: u8, lang: Language) -> &'static str {
    match (lang, weekday) {
        (Language::Es, 1) => "Domingo",
        (Language::Es, 2) => "Lunes",
        (Language::Es, 3) => "Martes",
        (Language::Es, 4) => "Miércoles",
        (Language::Es, 5) => "Jueves",
        (Language::Es, 6) => "Viernes",
        (Language::Es, 7) => "Sábado",
        (Language::En, 1) => "Sunday",
        (Language::En, 2) => "Monday",
        (Language::En, 3) => "Tuesday",
        (Language::En, 4) => "Wednesday",
        (Language::En, 5) => "Thursday",
        (Language::En, 6) => "Friday",
        (Language::En, 7) => "Saturday",
        (Language::Ca, 1) => "Diumenge",
        (Language::Ca, 2) => "Dilluns",
        (Language::Ca, 3) => "Dimarts",
        (Language::Ca, 4) => "Dimecres",
        (Language::Ca, 5) => "Dijous",
        (Language::Ca, 6) => "Divendres",
        (Language::Ca, 7) => "Dissabte",
        _ => "---",
    }
}

pub fn month_long(month: u8, lang: Language) -> &'static str {
    match (lang, month) {
        (Language::Es, 1) => "enero",
        (Language::Es, 2) => "febrero",
        (Language::Es, 3) => "marzo",
        (Language::Es, 4) => "abril",
        (Language::Es, 5) => "mayo",
        (Language::Es, 6) => "junio",
        (Language::Es, 7) => "julio",
        (Language::Es, 8) => "agosto",
        (Language::Es, 9) => "septiembre",
        (Language::Es, 10) => "octubre",
        (Language::Es, 11) => "noviembre",
        (Language::Es, 12) => "diciembre",
        (Language::En, 1) => "January",
        (Language::En, 2) => "February",
        (Language::En, 3) => "March",
        (Language::En, 4) => "April",
        (Language::En, 5) => "May",
        (Language::En, 6) => "June",
        (Language::En, 7) => "July",
        (Language::En, 8) => "August",
        (Language::En, 9) => "September",
        (Language::En, 10) => "October",
        (Language::En, 11) => "November",
        (Language::En, 12) => "December",
        (Language::Ca, 1) => "gener",
        (Language::Ca, 2) => "febrer",
        (Language::Ca, 3) => "març",
        (Language::Ca, 4) => "abril",
        (Language::Ca, 5) => "maig",
        (Language::Ca, 6) => "juny",
        (Language::Ca, 7) => "juliol",
        (Language::Ca, 8) => "agost",
        (Language::Ca, 9) => "setembre",
        (Language::Ca, 10) => "octubre",
        (Language::Ca, 11) => "novembre",
        (Language::Ca, 12) => "desembre",
        _ => "---",
    }
}

pub fn format_time(hour24: u8, minute: u8, clock_24h: bool) -> String {
    if clock_24h {
        format!("{:02}:{:02}", hour24 % 24, minute % 60)
    } else {
        let suffix = if hour24 >= 12 { "PM" } else { "AM" };
        let h12 = match hour24 % 12 {
            0 => 12,
            h => h,
        };
        format!("{}:{:02} {}", h12, minute % 60, suffix)
    }
}

pub fn format_clock(dt: DateTime, lang: Language, clock_24h: bool, tz_offset_hours: i8) -> String {
    let adj = adjust_datetime(dt, tz_offset_hours);
    let mut time_s = format_time(adj.hour, adj.minute, clock_24h);
    // Ajustes → Fecha y hora: segundos y fecha en la barra de menús.
    let extra = crate::prefs::a11y();
    if extra.show_seconds {
        let secs = format!(":{:02}", adj.second % 60);
        match time_s.find(' ') {
            Some(sp) => time_s.insert_str(sp, &secs),
            None => time_s.push_str(&secs),
        }
    }
    if !extra.show_date {
        return time_s;
    }
    format!(
        "{} {} {}  {}",
        weekday_short(adj.weekday, lang),
        adj.day,
        month_short(adj.month, lang),
        time_s
    )
}

pub fn format_lock_date(dt: DateTime, lang: Language, clock_24h: bool, tz_offset_hours: i8) -> (String, String) {
    let adj = adjust_datetime(dt, tz_offset_hours);
    let time_s = format_time(adj.hour, adj.minute, clock_24h);
    let date_s = match lang {
        Language::Es => format!(
            "{} {} de {} de {}",
            weekday_long(adj.weekday, lang),
            adj.day,
            month_long(adj.month, lang),
            adj.year
        ),
        Language::En => format!(
            "{}, {} {}, {}",
            weekday_long(adj.weekday, lang),
            month_long(adj.month, lang),
            adj.day,
            adj.year
        ),
        Language::Ca => {
            let prep = if matches!(adj.month, 4 | 8 | 10) { "d'" } else { "de " };
            format!(
                "{}, {} {}{} de {}",
                weekday_long(adj.weekday, lang),
                adj.day,
                prep,
                month_long(adj.month, lang),
                adj.year
            )
        }
    };
    (time_s, date_s)
}
