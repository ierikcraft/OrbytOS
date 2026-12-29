//! Version of this OrbytOS build. `tools/publish_update.py` rewrites `VERSION` and
//! `RELEASE_BUILD` when it publishes an update; don't change `RELEASE_BUILD` by hand.

use alloc::format;
use alloc::string::String;

pub const VERSION: &str = "1.0.0";
/// Goes up by one with every published update. OrbytOS only installs a higher number.
const RELEASE_BUILD: u32 = 1;
pub const CODENAME: &str = "Aether";

/// Build number (test builds can pass another one in ORBYT_TEST_BUILD).
pub const BUILD: u32 = match option_env!("ORBYT_TEST_BUILD") {
    Some(s) => parse_u32(s),
    None => RELEASE_BUILD,
};

const fn parse_u32(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut n = 0u32;
    let mut i = 0;
    while i < b.len() {
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    n
}

/// "OrbytOS 1.0.0 (Aether)"
pub fn full_name() -> String {
    format!("OrbytOS {} ({})", VERSION, CODENAME)
}
