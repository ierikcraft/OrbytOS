//! The time by itself: OrbytOS asks a time server once it is on a network, and keeps how far the
//! computer's own clock is from it. (Windows keeps local time in that clock, so on a computer with
//! both every page and program would see it hours ahead; it is never written, or Windows would go
//! wrong instead.) The time zone comes from the country, with its summer time, until it is changed
//! by hand. Linux and Windows programs are told the zone and the language too.

use crate::i18n::Language;
use crate::prefs;
use alloc::format;
use alloc::string::{String, ToString};
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use orbyt_kernel::{fs, net, rtc, serial_println, thread};

/// Seconds between the computer's clock and the real time, and whether the zone was set by hand.
const KEPT: &str = "/System/hora.conf";

/// There has been an exact time at some point: before, the zone is not touched (the clock may
/// have local time in it).
static KNOWN: AtomicBool = AtomicBool::new(false);
static BY_HAND: AtomicBool = AtomicBool::new(false);
static SAVED: AtomicI64 = AtomicI64::new(i64::MIN);

/// A country's zone: its name, hours from UTC, and the rule as POSIX writes it.
struct Zone {
    name: &'static str,
    hours: i8,
    summer: Summer,
    rule: &'static str,
}

enum Summer {
    No,
    /// From the last Sunday of March to the last of October, at 01:00 UTC.
    Europe,
    /// From the first Sunday of September after the 1st to the one of April, at 04:00/03:00 UTC.
    Chile,
}

fn zone_of(country: &str) -> Option<Zone> {
    let z = |name, hours, summer, rule| Some(Zone { name, hours, summer, rule });
    match country {
        "España" => z("Europe/Madrid", 1, Summer::Europe, "CET-1CEST,M3.5.0,M10.5.0/3"),
        "México" => z("America/Mexico_City", -6, Summer::No, "CST6"),
        "Argentina" => z("America/Argentina/Buenos_Aires", -3, Summer::No, "<-03>3"),
        "Colombia" => z("America/Bogota", -5, Summer::No, "<-05>5"),
        "Chile" => z("America/Santiago", -4, Summer::Chile, "<-04>4<-03>,M9.1.6/24,M4.1.6/24"),
        _ => None, // several zones: whoever uses it says which
    }
}

/// The first Sunday of a month from a day on, as Unix time (00:00 UTC).
fn sunday_from(year: u16, month: u8, day: u8) -> i64 {
    let t = rtc::datetime_to_unix(rtc::DateTime { year, month, day, weekday: 1, hour: 0, minute: 0, second: 0 });
    // 1 January 1970 was a Thursday.
    let weekday = (t.div_euclid(86_400) + 4).rem_euclid(7);
    t + (7 - weekday) % 7 * 86_400
}

impl Zone {
    fn hours_at(&self, t: i64) -> i8 {
        let y = rtc::unix_to_datetime(t).year;
        let summer = match self.summer {
            Summer::No => false,
            Summer::Europe => t >= sunday_from(y, 3, 25) + 3600 && t < sunday_from(y, 10, 25) + 3600,
            Summer::Chile => t < sunday_from(y, 4, 2) + 3 * 3600 || t >= sunday_from(y, 9, 2) + 4 * 3600,
        };
        self.hours + summer as i8
    }
}

fn now() -> i64 {
    rtc::datetime_to_unix(rtc::read_datetime())
}

/// The zone was changed by hand: it stays.
pub fn by_hand() {
    BY_HAND.store(true, Ordering::Relaxed);
    keep();
    tell();
}

/// The country changed: its zone goes with it.
pub fn country_changed() {
    BY_HAND.store(false, Ordering::Relaxed);
    keep();
    set_zone();
}

fn keep() {
    let delta = SAVED.load(Ordering::Relaxed);
    let text = format!(
        "{} {}\n",
        if delta == i64::MIN { String::from("-") } else { delta.to_string() },
        if BY_HAND.load(Ordering::Relaxed) { "mano" } else { "pais" }
    );
    let _ = fs::write_system_file(KEPT, text.as_bytes());
}

fn load() {
    let text = fs::read_to_string(KEPT).unwrap_or_default();
    let mut parts = text.split_whitespace();
    if let Some(delta) = parts.next().and_then(|d| d.parse::<i64>().ok()) {
        SAVED.store(delta, Ordering::Relaxed);
        KNOWN.store(true, Ordering::Relaxed);
        if rtc::unix_offset() == 0 {
            rtc::set_unix_offset(delta);
        }
    }
    BY_HAND.store(parts.next() == Some("mano"), Ordering::Relaxed);
}

/// Sets the zone of the country, as it is today.
fn set_zone() {
    if KNOWN.load(Ordering::Relaxed) && !BY_HAND.load(Ordering::Relaxed) {
        if let Some(z) = zone_of(&prefs::country()) {
            prefs::set_tz(z.hours_at(now()));
        }
    }
    tell();
}

/// Tells programs the zone and the language.
fn tell() {
    let p = prefs::snapshot();
    let lang = match p.lang {
        Language::Es => "es_ES.UTF-8",
        Language::Ca => "ca_ES.UTF-8",
        Language::En => "en_US.UTF-8",
    };
    let (name, rule) = match zone_of(&p.country).filter(|z| z.hours_at(now()) == p.tz_offset_hours) {
        Some(z) => (String::from(z.name), String::from(z.rule)),
        None => {
            // POSIX counts the other way round.
            let h = p.tz_offset_hours;
            (format!("Etc/GMT{:+}", -h).replace("+0", ""), format!("<{:+03}>{}", h, -h))
        }
    };
    soli::set_locale(lang, &name, &rule);
}

fn sync() -> bool {
    match net::ntp::sync("pool.ntp.org", 3500) {
        Ok(_) => {
            let delta = rtc::unix_offset();
            let before = SAVED.load(Ordering::Relaxed);
            KNOWN.store(true, Ordering::Relaxed);
            // The disk is not written for a clock that only drifts.
            if before == i64::MIN || (before - delta).abs() > 2 {
                SAVED.store(delta, Ordering::Relaxed);
                keep();
            }
            serial_println!("[HORA] el reloj del equipo se corrige {} s", delta);
            true
        }
        Err(e) => {
            serial_println!("[HORA] {}", e);
            false
        }
    }
}

/// Called all the time by the desktop.
pub fn tick(up: u64) {
    static NEXT: AtomicU64 = AtomicU64::new(3_000);
    static SYNC: AtomicU64 = AtomicU64::new(0);
    static TRIES: AtomicU64 = AtomicU64::new(0);
    static LOADED: AtomicBool = AtomicBool::new(false);
    static BUSY: AtomicBool = AtomicBool::new(false);
    if up < NEXT.load(Ordering::Relaxed) || BUSY.swap(true, Ordering::Relaxed) {
        return;
    }
    NEXT.store(up + 5_000, Ordering::Relaxed);
    let started = thread::spawn("sys:hora", move || {
        if !LOADED.swap(true, Ordering::Relaxed) {
            load();
            // The answer from the Internet may take seconds: a program opened before it speaks the
            // right language all the same.
            set_zone();
        }
        if up >= SYNC.load(Ordering::Relaxed) && net::is_ready() {
            // Again after six hours; with no answer, less and less often.
            let wait = if sync() {
                TRIES.store(0, Ordering::Relaxed);
                6 * 3_600_000
            } else {
                (10_000u64 << TRIES.fetch_add(1, Ordering::Relaxed).min(8)).min(1_800_000)
            };
            SYNC.store(up + wait, Ordering::Relaxed);
        }
        set_zone();
        BUSY.store(false, Ordering::Relaxed);
    });
    if started.is_err() {
        BUSY.store(false, Ordering::Relaxed);
    }
}
