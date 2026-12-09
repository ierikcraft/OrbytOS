//! Browser cookie jar (RFC 6265 subset) shared by every HTTP request of the system.
//!
//! - `Set-Cookie` headers are stored automatically by `http_request` (redirects included).
//! - A matching `Cookie:` header is added automatically to every request.
//! - Domain / host-only, Path, Secure, HttpOnly, Expires / Max-Age and SameSite are honoured.
//! - Persistent cookies (with an expiry) are saved to `/Users/orbyt/.orbit/cookies`, a folder
//!   apps are not allowed to read (see the OrbytScript sandbox), so sessions survive reboots.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::memory::SpinLock;

pub const JAR_DIR: &str = "/Users/orbyt/.orbit";
pub const JAR_PATH: &str = "/Users/orbyt/.orbit/cookies";
const MAX_COOKIES: usize = 600;
const MAX_PER_DOMAIN: usize = 80;
const MAX_COOKIE_BYTES: usize = 4096;

#[derive(Clone, Debug)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    /// Lowercase, without a leading dot.
    pub domain: String,
    /// True when the cookie had no Domain attribute: only sent to exactly `domain`.
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix seconds; `None` = session cookie (forgotten on reboot).
    pub expires: Option<i64>,
    pub same_site: String,
}

struct Jar {
    cookies: Vec<Cookie>,
    loaded: bool,
}

static JAR: SpinLock<Jar> = SpinLock::new(Jar { cookies: Vec::new(), loaded: false });

// ───────────────────────── time ─────────────────────────

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Current Unix time (seconds) from the RTC.
pub fn now() -> i64 {
    let dt = crate::rtc::read_datetime();
    days_from_civil(dt.year as i64, dt.month as i64, dt.day as i64) * 86400
        + dt.hour as i64 * 3600
        + dt.minute as i64 * 60
        + dt.second as i64
}

/// Parses an HTTP date ("Wed, 21 Oct 2026 07:28:00 GMT", also "21-Oct-26" variants).
fn parse_http_date(s: &str) -> Option<i64> {
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut hms = None;
    for tok in s.split(|c: char| c == ' ' || c == ',' || c == '-').filter(|t| !t.is_empty()) {
        let tl = tok.to_ascii_lowercase();
        if tok.contains(':') {
            let p: Vec<i64> = tok.split(':').filter_map(|x| x.parse().ok()).collect();
            if p.len() == 3 {
                hms = Some((p[0], p[1], p[2]));
            }
            continue;
        }
        const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
        if let Some(i) = MONTHS.iter().position(|m| tl.starts_with(m)) {
            month = Some(i as i64 + 1);
            continue;
        }
        if let Ok(n) = tok.parse::<i64>() {
            if day.is_none() && n >= 1 && n <= 31 && tok.len() <= 2 {
                day = Some(n);
            } else if year.is_none() {
                year = Some(if n < 70 { 2000 + n } else if n < 100 { 1900 + n } else { n });
            }
        }
    }
    let (h, mi, se) = hms.unwrap_or((0, 0, 0));
    Some(days_from_civil(year?, month?, day?) * 86400 + h * 3600 + mi * 60 + se)
}

// ───────────────────────── matching ─────────────────────────

fn domain_match(host: &str, c: &Cookie) -> bool {
    if c.host_only {
        return host == c.domain;
    }
    host == c.domain || (host.ends_with(&c.domain) && host.as_bytes().get(host.len() - c.domain.len() - 1) == Some(&b'.'))
}

fn path_match(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        return cookie_path.ends_with('/') || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn default_path(req_path: &str) -> String {
    let p = req_path.split('?').next().unwrap_or("/");
    if !p.starts_with('/') {
        return String::from("/");
    }
    match p.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(i) => String::from(&p[..i]),
    }
}

/// Very small public-suffix guard: refuse Domain=com / co.uk style values.
fn is_public_suffix(d: &str) -> bool {
    let parts: Vec<&str> = d.split('.').collect();
    if parts.len() < 2 {
        return true;
    }
    if parts.len() == 2 {
        const SECOND_LEVEL: [&str; 10] = ["co.uk", "com.es", "com.ar", "com.br", "com.mx", "co.jp", "com.au", "org.uk", "github.io", "co.in"];
        return SECOND_LEVEL.contains(&d);
    }
    false
}

fn split_url(url: &str) -> Option<(bool, String, String)> {
    let (https, host, _port, path) = super::http::parse_url(url)?;
    Some((https, host.to_ascii_lowercase(), path))
}

// ───────────────────────── storage ─────────────────────────

fn ensure_loaded(jar: &mut Jar) {
    if jar.loaded {
        return;
    }
    jar.loaded = true;
    let Ok(txt) = crate::fs::read_to_string(JAR_PATH) else { return };
    let t = now();
    for line in txt.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 9 {
            continue;
        }
        let expires = f[6].parse::<i64>().ok();
        if expires.map(|e| e <= t).unwrap_or(true) {
            continue;
        }
        jar.cookies.push(Cookie {
            domain: String::from(f[0]),
            host_only: f[1] == "1",
            path: String::from(f[2]),
            secure: f[3] == "1",
            http_only: f[4] == "1",
            same_site: String::from(f[5]),
            expires,
            name: String::from(f[7]),
            value: String::from(f[8]),
        });
    }
}

fn save(jar: &Jar) {
    let mut out = String::new();
    for c in jar.cookies.iter().filter(|c| c.expires.is_some()) {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            c.domain,
            c.host_only as u8,
            c.path,
            c.secure as u8,
            c.http_only as u8,
            c.same_site,
            c.expires.unwrap_or(0),
            c.name.replace(['\t', '\n'], ""),
            c.value.replace(['\t', '\n'], "")
        ));
    }
    let _ = crate::fs::mkdir(JAR_DIR);
    if crate::fs::write_file(JAR_PATH, out.as_bytes()).is_ok() {
        crate::persist::mark_dirty();
    }
}

fn insert(jar: &mut Jar, c: Cookie) -> bool {
    let persistent_before = jar.cookies.iter().any(|o| o.name == c.name && o.domain == c.domain && o.path == c.path && o.expires.is_some());
    jar.cookies.retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
    let expired = c.expires.map(|e| e <= now()).unwrap_or(false);
    let persistent = c.expires.is_some() && !expired;
    if !expired {
        jar.cookies.push(c.clone());
        // Size limits: drop the oldest of that domain, then the oldest overall.
        let same: Vec<usize> = jar.cookies.iter().enumerate().filter(|(_, o)| o.domain == c.domain).map(|(i, _)| i).collect();
        if same.len() > MAX_PER_DOMAIN {
            jar.cookies.remove(same[0]);
        }
        if jar.cookies.len() > MAX_COOKIES {
            jar.cookies.remove(0);
        }
    }
    persistent || persistent_before
}

/// Parses one `Set-Cookie` header received from `url` and stores it.
/// `from_script`: set through `document.cookie` (HttpOnly not allowed).
pub fn store(url: &str, header: &str, from_script: bool) {
    let Some((https, host, path)) = split_url(url) else { return };
    if header.len() > MAX_COOKIE_BYTES {
        return;
    }
    let mut parts = header.split(';');
    let first = parts.next().unwrap_or("").trim();
    let (name, value) = match first.split_once('=') {
        Some((n, v)) => (n.trim(), v.trim()),
        None => ("", first),
    };
    if name.is_empty() && value.is_empty() {
        return;
    }
    let mut c = Cookie {
        name: String::from(name),
        value: String::from(value.trim_matches('"')),
        domain: host.clone(),
        host_only: true,
        path: default_path(&path),
        secure: false,
        http_only: false,
        expires: None,
        same_site: String::from("lax"),
    };
    let mut max_age: Option<i64> = None;
    for attr in parts {
        let attr = attr.trim();
        let (k, v) = match attr.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
            None => (attr.to_ascii_lowercase(), ""),
        };
        match k.as_str() {
            "domain" => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                if d.is_empty() {
                    continue;
                }
                // Must domain-match the request host, and not be a public suffix.
                if !(host == d || host.ends_with(&format!(".{}", d))) || is_public_suffix(&d) {
                    return;
                }
                c.domain = d;
                c.host_only = false;
            }
            "path" if v.starts_with('/') => c.path = String::from(v),
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            "samesite" => c.same_site = v.to_ascii_lowercase(),
            "max-age" => max_age = v.parse::<i64>().ok(),
            "expires" => {
                if c.expires.is_none() {
                    c.expires = parse_http_date(v);
                }
            }
            _ => {}
        }
    }
    if let Some(ma) = max_age {
        c.expires = Some(if ma <= 0 { 0 } else { now() + ma });
    }
    if from_script && c.http_only {
        return;
    }
    if c.secure && !https {
        return;
    }
    // Cookie prefixes.
    if c.name.starts_with("__Secure-") && !c.secure {
        return;
    }
    if c.name.starts_with("__Host-") && (!c.secure || !c.host_only || c.path != "/") {
        return;
    }
    let mut jar = JAR.lock();
    ensure_loaded(&mut jar);
    if from_script {
        // A script can't overwrite an HttpOnly cookie.
        if jar.cookies.iter().any(|o| o.name == c.name && o.domain == c.domain && o.path == c.path && o.http_only) {
            return;
        }
    }
    if insert(&mut jar, c) {
        save(&jar);
    }
}

/// `Cookie:` header value for a request to `url` ("" if none).
/// `include_http_only`: true for HTTP requests, false for `document.cookie`.
pub fn header_for(url: &str, include_http_only: bool) -> String {
    let Some((https, host, path)) = split_url(url) else { return String::new() };
    let path = String::from(path.split('?').next().unwrap_or("/"));
    let mut jar = JAR.lock();
    ensure_loaded(&mut jar);
    let t = now();
    let before = jar.cookies.len();
    jar.cookies.retain(|c| c.expires.map(|e| e > t).unwrap_or(true));
    let changed = jar.cookies.len() != before;
    let mut sel: Vec<&Cookie> = jar
        .cookies
        .iter()
        .filter(|c| domain_match(&host, c) && path_match(&path, &c.path) && (!c.secure || https) && (include_http_only || !c.http_only))
        .collect();
    // Longer paths first (RFC 6265 §5.4).
    sel.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
    let out = sel
        .iter()
        .map(|c| if c.name.is_empty() { c.value.clone() } else { format!("{}={}", c.name, c.value) })
        .collect::<Vec<_>>()
        .join("; ");
    if changed {
        save(&jar);
    }
    out
}

/// `document.cookie` getter for a page.
pub fn document_cookie(url: &str) -> String {
    header_for(url, false)
}

/// `document.cookie = "..."` setter for a page.
pub fn set_document_cookie(url: &str, s: &str) {
    store(url, s, true)
}

/// Number of cookies and distinct sites stored.
pub fn stats() -> (usize, usize) {
    let mut jar = JAR.lock();
    ensure_loaded(&mut jar);
    let mut doms: Vec<&str> = jar.cookies.iter().map(|c| c.domain.as_str()).collect();
    doms.sort_unstable();
    doms.dedup();
    (jar.cookies.len(), doms.len())
}

/// Deletes every cookie (or only those of `domain` and its subdomains).
pub fn clear(domain: Option<&str>) {
    let mut jar = JAR.lock();
    ensure_loaded(&mut jar);
    match domain {
        Some(d) => {
            let d = d.trim_start_matches('.').to_ascii_lowercase();
            jar.cookies.retain(|c| !(c.domain == d || c.domain.ends_with(&format!(".{}", d))));
        }
        None => jar.cookies.clear(),
    }
    save(&jar);
}

/// Origin ("https://host[:port]") of a URL, for `Origin:` headers.
pub fn origin_of(url: &str) -> Option<String> {
    let (https, host, port, _) = super::http::parse_url(url)?;
    let def = if https { 443 } else { 80 };
    Some(if port == def {
        format!("{}://{}", if https { "https" } else { "http" }, host.to_ascii_lowercase())
    } else {
        format!("{}://{}:{}", if https { "https" } else { "http" }, host.to_ascii_lowercase(), port)
    })
}

/// Registrable-ish site of a host (last two labels), used for SameSite decisions.
pub fn site_of(url: &str) -> String {
    let host = split_url(url).map(|s| s.1).unwrap_or_default();
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() <= 2 {
        return host.to_string();
    }
    labels[labels.len() - 2..].join(".")
}
