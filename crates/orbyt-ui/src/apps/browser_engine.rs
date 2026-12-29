use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_kernel::{fs, io, memory, net, pci, persist, rtc, task, timer};

use crate::apps::AppContext;
use crate::i18n;
use crate::prefs;

pub const HISTORY_PATH: &str = "/Users/orbyt/.orbit_history.txt";

pub fn normalize_url(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("orbyt.os") || t.eq_ignore_ascii_case("about:home") {
        return String::from("orbyt://home");
    }
    if t.starts_with('/') {
        return format!("file://{}", t);
    }
    if t.contains("://") {
        if !t.starts_with("orbyt://") {
            if let Some(internal) = normalize_orb_domain(t) {
                return internal;
            }
        }
        return String::from(t);
    }
    if let Some(internal) = normalize_orb_domain(t) {
        return internal;
    }
    if t.contains('.') && !t.contains(' ') {
        return format!("https://{}", t);
    }
    format!("orbyt://search?q={}", t)
}

fn normalize_orb_domain(raw: &str) -> Option<String> {
    let rest = raw.split_once("://").map(|x| x.1).unwrap_or(raw);
    let end = rest.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
    let host = rest[..end].to_ascii_lowercase();
    if host.len() <= 4 || !host.ends_with(".orb") {
        return None;
    }
    Some(format!("orbyt://orb/{}{}", host, &rest[end..]))
}

pub fn requires_background_load(raw: &str) -> bool {
    let url = normalize_url(raw);
    url.starts_with("http://")
        || url.starts_with("https://")
        || url.starts_with("orbyt://search?q=")
        || url.starts_with("orbyt://orb/")
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                if semi > 1 && semi <= 12 {
                    let ent = &s[i + 1..i + semi];
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        if let Ok(code) = u32::from_str_radix(hex, 16) {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                                i += semi + 1;
                                continue;
                            }
                        }
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        if let Ok(code) = dec.parse::<u32>() {
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                                i += semi + 1;
                                continue;
                            }
                        }
                    }
                    let repl = match ent {
                        "amp" => Some("&"),
                        "lt" => Some("<"),
                        "gt" => Some(">"),
                        "quot" => Some("\""),
                        "apos" => Some("'"),
                        "nbsp" => Some(" "),
                        "bull" => Some("•"),
                        "ndash" => Some("–"),
                        "mdash" => Some("—"),
                        "rarr" => Some("→"),
                        "laquo" => Some("«"),
                        "raquo" => Some("»"),
                        "copy" => Some("©"),
                        "hellip" => Some("…"),
                        _ => None,
                    };
                    if let Some(r) = repl {
                        out.push_str(r);
                        i += semi + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    let mut clean = String::with_capacity(out.len());
    for ch in out.chars() {
        match ch {
            '\u{21B5}' | '\u{23CE}' => clean.push_str("Enter"),
            '\u{2318}' => clean.push_str("Cmd+"),
            '\u{21E7}' => clean.push_str("Shift+"),
            '\u{2325}' => clean.push_str("Alt+"),
            '\u{25B6}' | '\u{25BA}' => clean.push('>'),
            '\u{23F8}' => clean.push_str("||"),
            '\u{2713}' | '\u{2714}' => clean.push_str("OK"),
            '\u{2715}' | '\u{2716}' | '\u{274C}' => clean.push('x'),
            '\u{2190}' => clean.push_str("<-"),
            '\u{2192}' => clean.push_str("->"),
            '\u{2191}' => clean.push('^'),
            '\u{2193}' => clean.push('v'),
            '\u{2605}' | '\u{2728}' => clean.push('*'),
            _ => clean.push(ch),
        }
    }
    clean
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_lowercase();
    let needle = format!("{}=", name.to_lowercase());
    let mut search_from = 0usize;
    let pos = loop {
        let rel = lower[search_from..].find(&needle)?;
        let candidate = search_from + rel;
        let boundary_ok = candidate == 0 || lower.as_bytes()[candidate - 1].is_ascii_whitespace();
        if boundary_ok {
            break candidate;
        }
        search_from = candidate + 1;
    };
    let rest = attrs[pos + needle.len()..].trim_start();
    if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        Some(decode_entities(&after_q[..end]))
    } else if let Some(after_q) = rest.strip_prefix('\'') {
        let end = after_q.find('\'')?;
        Some(decode_entities(&after_q[..end]))
    } else {
        let end = rest.find(|c: char| c.is_ascii_whitespace()).unwrap_or(rest.len());
        Some(decode_entities(&rest[..end]))
    }
}

pub fn resolve_href(base_url: &str, href: &str) -> String {
    let h = href.trim();
    if h.is_empty() {
        return String::from(base_url);
    }
    if h.starts_with("http://")
        || h.starts_with("https://")
        || h.starts_with("orbyt://")
        || h.starts_with("file://")
        || h.starts_with("javascript:")
        || h.starts_with("mailto:")
        || h.starts_with("data:")
    {
        return String::from(h);
    }
    if h.starts_with("//") {
        if base_url.starts_with("https://") {
            return format!("https:{}", h);
        }
        if base_url.starts_with("http://") {
            return format!("http:{}", h);
        }
        return format!("https:{}", h);
    }
    if h.starts_with('#') {
        let base_no_frag = base_url.split('#').next().unwrap_or(base_url);
        return format!("{}{}", base_no_frag, h);
    }
    if h.starts_with('?') {
        let base_no_q = base_url
            .split('#')
            .next()
            .unwrap_or(base_url)
            .split('?')
            .next()
            .unwrap_or(base_url);
        return format!("{}{}", base_no_q, h);
    }

    let base_clean = base_url
        .split('#')
        .next()
        .unwrap_or(base_url)
        .split('?')
        .next()
        .unwrap_or(base_url);

    let Some(scheme_end) = base_clean.find("://") else {
        return String::from(h);
    };
    let after_scheme = scheme_end + 3;
    let is_file = base_clean[..after_scheme].eq_ignore_ascii_case("file://");
    let (origin, base_path) = if is_file {
        (&base_clean[..after_scheme], &base_clean[after_scheme..])
    } else {
        let origin_end = base_clean[after_scheme..]
            .find('/')
            .map(|p| after_scheme + p)
            .unwrap_or(base_clean.len());
        (&base_clean[..origin_end], &base_clean[origin_end..])
    };

    if h.starts_with('/') {
        return format!("{}{}", origin, h);
    }

    let split_idx = h
        .find('?')
        .into_iter()
        .chain(h.find('#'))
        .min()
        .unwrap_or(h.len());
    let rel_path = &h[..split_idx];
    let suffix = &h[split_idx..];

    let dir_path = if base_path.ends_with('/') {
        base_path
    } else if let Some(last_slash) = base_path.rfind('/') {
        &base_path[..=last_slash]
    } else {
        "/"
    };

    let mut segs: Vec<&str> = Vec::new();
    for seg in dir_path.split('/') {
        if !seg.is_empty() {
            segs.push(seg);
        }
    }
    for seg in rel_path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            segs.pop();
        } else {
            segs.push(seg);
        }
    }

    let mut resolved = String::from(origin);
    if segs.is_empty() {
        resolved.push('/');
    } else {
        for seg in &segs {
            resolved.push('/');
            resolved.push_str(seg);
        }
        if rel_path.ends_with('/') {
            resolved.push('/');
        }
    }
    resolved.push_str(suffix);
    resolved
}

pub fn fetch_text_resource(abs_url: &str) -> Option<String> {
    if let Some(p) = abs_url.strip_prefix("file://") {
        return fs::read_to_string(p).ok();
    }
    if abs_url.starts_with("http://") || abs_url.starts_with("https://") {
        if !prefs::is_network_allowed() || !net::is_ready() {
            return None;
        }
        if let Ok(resp) = net::http_get(abs_url, 4_500, 350_000) {
            if resp.status_code < 400 {
                return Some(String::from_utf8_lossy(&resp.body).into_owned());
            }
        }
    }
    None
}


/// Network/file resource loader for the web engine.
pub struct NetFetcher;

impl crate::web::Fetcher for NetFetcher {
    fn text(&self, url: &str) -> Option<String> {
        let pre = {
            let mut p = PREFETCHED.lock();
            p.iter().position(|(u, _)| u == url).map(|i| p.swap_remove(i).1)
        };
        match pre {
            Some(r) => r,
            None => fetch_text_big(url),
        }
    }
    fn prefetch(&self, urls: &[String]) {
        prefetch_texts(urls);
    }
    fn image(&self, url: &str) -> Option<crate::web::Img> {
        fetch_image_abs(url)
    }
}

/// In-memory cache of stylesheets and scripts (what makes revisiting a site or moving
/// between its pages fast). Honors `Cache-Control`; bounded in total size.
struct TextCacheEntry {
    url: String,
    text: String,
    expires_ms: u64,
    last_use: u64,
}
static TEXT_CACHE: orbyt_kernel::memory::SpinLock<Vec<TextCacheEntry>> = orbyt_kernel::memory::SpinLock::new(Vec::new());
const TEXT_CACHE_MAX_BYTES: usize = 24 * 1024 * 1024;
static mut TEXT_CACHE_CLOCK: u64 = 0;

fn text_cache_get(url: &str) -> Option<String> {
    let now = orbyt_kernel::timer::uptime_ms();
    let mut c = TEXT_CACHE.lock();
    let i = c.iter().position(|e| e.url == url)?;
    if c[i].expires_ms <= now {
        c.remove(i);
        return None;
    }
    // SAFETY: single-threaded UI; only touched under the cache lock.
    let tick = unsafe {
        TEXT_CACHE_CLOCK += 1;
        TEXT_CACHE_CLOCK
    };
    c[i].last_use = tick;
    Some(c[i].text.clone())
}

/// How long a response may be reused, from its headers (None = don't cache).
fn cache_lifetime_ms(headers: &[(String, String)], url: &str) -> Option<u64> {
    let cc = headers.iter().find(|(k, _)| k == "cache-control").map(|(_, v)| v.to_ascii_lowercase()).unwrap_or_default();
    if cc.contains("no-store") || cc.contains("no-cache") || cc.contains("private") && cc.contains("max-age=0") {
        return None;
    }
    let max_age = cc
        .split(',')
        .filter_map(|d| d.trim().strip_prefix("max-age=").or_else(|| d.trim().strip_prefix("s-maxage=")))
        .filter_map(|v| v.trim().parse::<u64>().ok())
        .max();
    match max_age {
        Some(0) => None,
        Some(s) => Some(s.min(3600) * 1000),
        // No explicit lifetime: fingerprinted assets (name-<hash>.css) are safe for a while.
        None if cc.contains("immutable") || url.rsplit('/').next().map(|f| f.matches(['-', '.']).count() >= 2).unwrap_or(false) => Some(600_000),
        None => None,
    }
}

fn text_cache_put(url: &str, headers: &[(String, String)], text: &str) {
    let Some(life) = cache_lifetime_ms(headers, url) else { return };
    if text.len() > TEXT_CACHE_MAX_BYTES / 4 {
        return;
    }
    let now = orbyt_kernel::timer::uptime_ms();
    let mut c = TEXT_CACHE.lock();
    c.retain(|e| e.url != url && e.expires_ms > now);
    let mut total: usize = c.iter().map(|e| e.text.len()).sum::<usize>() + text.len();
    while total > TEXT_CACHE_MAX_BYTES && !c.is_empty() {
        let lru = c.iter().enumerate().min_by_key(|(_, e)| e.last_use).map(|(i, _)| i).unwrap_or(0);
        total -= c[lru].text.len();
        c.remove(lru);
    }
    // SAFETY: as in `text_cache_get`.
    let tick = unsafe {
        TEXT_CACHE_CLOCK += 1;
        TEXT_CACHE_CLOCK
    };
    c.push(TextCacheEntry { url: String::from(url), text: String::from(text), expires_ms: now + life, last_use: tick });
}

/// Downloads running at once while a page's stylesheets and scripts are prefetched
/// (browsers use 6 per host; these are usually spread over a few hosts).
const PREFETCH_WORKERS: usize = 8;

/// Results of `prefetch_texts`, taken by `NetFetcher::text` (url, body or failure).
static PREFETCHED: orbyt_kernel::memory::SpinLock<Vec<(String, Option<String>)>> = orbyt_kernel::memory::SpinLock::new(Vec::new());

/// Fetches `urls` on up to `PREFETCH_WORKERS` kernel threads and waits for them all (or
/// a deadline), leaving the results in `PREFETCHED`. Cached and non-HTTP URLs are skipped.
fn prefetch_texts(urls: &[String]) {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use orbyt_kernel::memory::SpinLock;
    if !prefs::is_network_allowed() || !net::is_ready() {
        return;
    }
    let mut todo: Vec<String> = urls
        .iter()
        .filter(|u| (u.starts_with("http://") || u.starts_with("https://")) && !text_cache_has(u))
        .cloned()
        .collect();
    PREFETCHED.lock().clear();
    if todo.len() < 2 {
        return;
    }
    todo.reverse(); // workers pop from the end: keep document order
    let total = todo.len();
    let queue = Arc::new(SpinLock::new(todo));
    let done = Arc::new(AtomicUsize::new(0));
    let mut started = 0;
    for _ in 0..PREFETCH_WORKERS.min(total) {
        let (q, d) = (queue.clone(), done.clone());
        let ok = orbyt_kernel::thread::spawn("orbit-precarga", move || loop {
            let next = q.lock().pop();
            let Some(u) = next else { break };
            let r = fetch_text_net(&u);
            PREFETCHED.lock().push((u, r));
            d.fetch_add(1, Ordering::AcqRel);
        });
        if ok.is_ok() {
            started += 1;
        }
    }
    if started == 0 {
        return;
    }
    let deadline = timer::uptime_ms() + 15_000;
    while done.load(Ordering::Acquire) < total && timer::uptime_ms() < deadline {
        orbyt_kernel::thread::sleep_ms(2);
    }
}

fn text_cache_has(url: &str) -> bool {
    let now = timer::uptime_ms();
    TEXT_CACHE.lock().iter().any(|e| e.url == url && e.expires_ms > now)
}

fn fetch_text_big(abs_url: &str) -> Option<String> {
    if let Some(p) = abs_url.strip_prefix("file://") {
        return fs::read_to_string(p).ok();
    }
    if abs_url.starts_with("http://") || abs_url.starts_with("https://") {
        if !prefs::is_network_allowed() || !net::is_ready() {
            return None;
        }
        if let Some(t) = text_cache_get(abs_url) {
            return Some(t);
        }
        return fetch_text_net(abs_url);
    }
    None
}

/// Network part of `fetch_text_big` (no cache lookup; stores cacheable answers).
fn fetch_text_net(abs_url: &str) -> Option<String> {
    {
        // One retry: a dropped TLS connection should not leave the page unstyled.
        for attempt in 0..2 {
            // App bundles reach several MB (github.com's landing-pages.js is 2.5 MB); a cut
            // script is a SyntaxError, so the cap matches Page::new's 8 MB script limit.
            // External styles and scripts are fetched serially while constructing a page.
            // Keep each attempt short so one slow host cannot stall the whole navigation.
            match net::http_get(abs_url, 5_000, 9_000_000) {
                Ok(resp) if resp.status_code < 400 => {
                    let text = String::from_utf8_lossy(&resp.body).into_owned();
                    text_cache_put(abs_url, &resp.headers, &text);
                    return Some(text);
                }
                Ok(resp) if resp.status_code < 500 => {
                    orbyt_kernel::serial_println!("[WEB] {} -> HTTP {}", abs_url, resp.status_code);
                    return None;
                }
                Ok(resp) => orbyt_kernel::serial_println!("[WEB] {} -> HTTP {} (intento {})", abs_url, resp.status_code, attempt + 1),
                Err(e) => orbyt_kernel::serial_println!("[WEB] {} -> error {} (intento {})", abs_url, e, attempt + 1),
            }
        }
    }
    None
}

/// Largest side an image keeps after decoding: bigger photos are downscaled so one hero
/// image can't take tens of MB of RAM (4000×3000 RGBA = 48 MB).
const IMG_MAX_SIDE: u32 = 1600;

/// Loads an image (absolute URL) as RGBA. Downloaded and decoded inside OrbytOS
/// (PNG, JPEG, GIF, BMP, WebP and SVG): no host helper involved.
pub fn fetch_image_abs(abs: &str) -> Option<crate::web::Img> {
    let bytes = if let Some(p) = abs.strip_prefix("file://") {
        fs::read_file(p).ok()?
    } else {
        if !net::is_ready() || !prefs::is_network_allowed() {
            return None;
        }
        if !(abs.starts_with("http://") || abs.starts_with("https://")) {
            return None;
        }
        // Only formats decoded here (no AVIF/JPEG XL): servers that negotiate then send
        // one we can show.
        let accept = "Accept: image/webp,image/png,image/jpeg,image/gif,image/svg+xml;q=0.9,*/*;q=0.5\r\n";
        let resp = match net::http_get_with_headers(abs, accept, 5_000, 12_000_000) {
            Ok(r) => r,
            Err(e) => {
                orbyt_kernel::serial_println!("[IMG] {} -> {}", abs, e);
                return None;
            }
        };
        if resp.status_code >= 400 {
            orbyt_kernel::serial_println!("[IMG] {} -> HTTP {}", abs, resp.status_code);
            return None;
        }
        resp.body
    };
    decode_web_image(abs, &bytes)
}

/// Decodes downloaded image bytes (raster or SVG) to RGBA, capped at `IMG_MAX_SIDE`.
pub fn decode_web_image(src: &str, bytes: &[u8]) -> Option<crate::web::Img> {
    let head = &bytes[..bytes.len().min(512)];
    let looks_svg = head.windows(4).any(|w| w == b"<svg") || (head.starts_with(b"<?xml") && bytes.windows(4).take(4096).any(|w| w == b"<svg"));
    if looks_svg {
        let doc = crate::web::svg::SvgDoc::parse(&String::from_utf8_lossy(bytes))?;
        let (nw, nh) = (doc.w.max(1.0), doc.h.max(1.0));
        let k = (1024.0 / nw).min(1024.0 / nh).min(1.0);
        let (w, h) = (((nw * k + 0.5) as u32).max(1), ((nh * k + 0.5) as u32).max(1));
        let rgba = doc.render(w, h, orbyt_gfx::Color::BLACK);
        return Some(crate::web::Img { w, h, rgba });
    }
    let img = match orbyt_gfx::image::decode_image(bytes) {
        Ok(i) => i,
        Err(e) => {
            let short: String = src.chars().take(100).collect();
            orbyt_kernel::serial_println!("[IMG] {} -> {} ({} bytes)", short, e, bytes.len());
            return None;
        }
    };
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return None;
    }
    if w > IMG_MAX_SIDE || h > IMG_MAX_SIDE {
        let k = (IMG_MAX_SIDE as f32 / w as f32).min(IMG_MAX_SIDE as f32 / h as f32);
        let (dw, dh) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
        let rgba = orbyt_gfx::image::resize_rgba_area(&img.rgba, w, h, dw, dh);
        return Some(crate::web::Img { w: dw, h: dh, rgba });
    }
    Some(crate::web::Img { w, h, rgba: img.rgba })
}

pub type HtmlDoc = crate::web::Page;

fn parse_html(url: &str, html: &str) -> HtmlDoc {
    crate::web::Page::new(url, html, Some(&NetFetcher))
}

fn parse_html_opts(url: &str, html: &str, _fetch_images: bool) -> HtmlDoc {
    parse_html(url, html)
}

pub fn load_url(raw_input: &str, ctx: &AppContext) -> HtmlDoc {
    load_url_ex(raw_input, ctx, None, None)
}

/// Loads a page, optionally as the result of a form POST and with the page that led here
/// (sent as `Referer`, which many login flows check).
pub fn load_url_ex(raw_input: &str, ctx: &AppContext, post: Option<&crate::web::FormSubmission>, referer: Option<&str>) -> HtmlDoc {
    let url = normalize_url(raw_input);
    if let Some(p) = post {
        if url.starts_with("http://") || url.starts_with("https://") {
            return load_web_direct_ex(&url, Some(p), referer);
        }
    }

    if let Some(q) = url.strip_prefix("orbyt://search?q=") {
        return build_search_page(&url, q);
    }
    if let Some(domain_path) = url.strip_prefix("orbyt://orb/") {
        return load_orb_domain(domain_path);
    }
    if let Some(path) = url.strip_prefix("file://") {
        return build_file_page(&url, path);
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return load_web_direct_ex(&url, None, referer);
    }

    match url.as_str() {
        "orbyt://home" => parse_html(&url, &build_home_html(ctx.theme_mode == crate::theme::ThemeMode::Dark)),
        "orbyt://hardware" => build_hardware_page(&url, ctx),
        "orbyt://history" => build_history_page(&url, false),
        "orbyt://history?clear=1" => build_history_page("orbyt://history", true),
        "orbyt://javakit" => parse_html(&url, JAVAKIT_HTML),
        "orbyt://quickjs" => parse_html(&url, QUICKJS_HTML),
        _ => parse_html(
            &url,
            &format!(
                "<title>Página no encontrada</title><h1>404 — Dirección desconocida</h1><p>No existe la ruta interna <code>{}</code> en Orbit.</p><p><button href=\"orbyt://home\">Volver a Inicio</button></p>",
                url
            ),
        ),
    }
}

fn load_orb_domain(domain_path: &str) -> HtmlDoc {
    let end = domain_path.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(domain_path.len());
    let domain = domain_path[..end].to_ascii_lowercase();
    let suffix = &domain_path[end..];
    let display_url = if suffix.is_empty() {
        format!("https://{}/", domain)
    } else {
        format!("https://{}{}", domain, suffix)
    };
    if domain == "register.orb" {
        return register_orb_domain(&display_url, suffix);
    }
    if domain != "orbitsearch.orb" {
        if let Some(target) = registered_orb_target(&domain) {
            let target_url = if suffix.is_empty() || suffix == "/" {
                target.clone()
            } else {
                resolve_href(&target, suffix.trim_start_matches('/'))
            };
            let mut page = load_web_direct_ex(&target_url, None, Some(&display_url));
            page.url = display_url.clone();
            page.base = format!("https://{}/", domain);
            return page;
        }
        let html = format!(
            "<title>Dominio .orb reservado</title><h1>Dominio .orb reservado</h1><p><b>{}</b> pertenece al espacio interno de Orbit, pero aún no está registrado.</p><p><a href=\"https://orbitsearch.orb\">Abrir OrbitSearch</a></p>",
            escape_html(&domain)
        );
        return parse_html(&display_url, &html);
    }
    let path = if suffix.starts_with('/') { suffix.split(['?', '#']).next().unwrap_or("/") } else { "/" };
    if path == "/search" || path == "/" {
        if let Some(qs) = suffix.split_once('?').map(|x| x.1) {
            for pair in qs.split('&') {
                if let Some(value) = pair.strip_prefix("q=") {
                    let query = url_decode_str(value);
                    if !query.trim().is_empty() {
                        return build_orbitsearch_results(&display_url, &query);
                    }
                }
            }
        }
    }
    if path == "/" {
        build_orbitsearch_home(&display_url)
    } else {
        parse_html(&display_url, "<title>No encontrado · OrbitSearch</title><h1>Ruta no encontrada</h1><p><a href='https://orbitsearch.orb'>Ir a OrbitSearch</a></p>")
    }
}

fn orb_registry_path() -> String {
    format!("{}/.orb_domains", fs::home_dir())
}

fn orb_registry_records() -> Vec<(String, String, String)> {
    let Ok(data) = fs::read_to_string(&orb_registry_path()) else { return Vec::new() };
    data.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '|');
            let domain = fields.next()?;
            let owner_or_target = fields.next()?;
            match fields.next() {
                Some(target) => Some((String::from(domain), String::from(owner_or_target), String::from(target))),
                // Legacy records stay registered, but have no owner and do not count for anyone.
                None => Some((String::from(domain), String::new(), String::from(owner_or_target))),
            }
        })
        .collect()
}

fn registered_orb_target(domain: &str) -> Option<String> {
    orb_registry_records().into_iter().find(|r| r.0 == domain).map(|r| r.2)
}

fn orb_domain_count(owner: &str) -> usize {
    orb_registry_records().iter().filter(|r| r.1 == owner).count()
}

fn account_owner_id() -> Option<String> {
    if !crate::account::signed_in() { return None }
    let profile = crate::account::profile()?;
    let clean: String = profile.id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(96).collect();
    if clean.is_empty() { None } else { Some(clean) }
}

fn reserved_orb_label(label: &str) -> bool {
    matches!(label,
        "orbyt" | "orbytos" | "download" | "website" | "original" | "shop" | "support" |
        "account" | "orbit" | "orbitsearch" | "register" | "system" | "admin" | "official" |
        "service" | "services" | "api" | "auth" | "login" | "mail" | "help" | "status" |
        "docs" | "cdn" | "store" | "update" | "updates" | "assets" | "static" | "cloud"
    )
}

fn register_orb_domain(page_url: &str, suffix: &str) -> HtmlDoc {
    let mut requested_name = String::new();
    let mut target = String::new();
    if let Some(query) = suffix.split_once('?').map(|x| x.1) {
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("name=") {
                requested_name = url_decode_str(value);
            } else if let Some(value) = pair.strip_prefix("target=") {
                target = url_decode_str(value);
            }
        }
    }

    let signed_owner = account_owner_id();
    let current_count = signed_owner.as_deref().map(orb_domain_count).unwrap_or(0);
    let mut message = String::new();
    let mut registered = None;
    if !requested_name.is_empty() || !target.is_empty() {
        let raw_name = requested_name.trim().to_ascii_lowercase();
        let label = raw_name.strip_suffix(".orb").unwrap_or(&raw_name);
        let valid_label = !label.is_empty()
            && label.len() <= 40
            && label.as_bytes()[0].is_ascii_alphanumeric()
            && label.as_bytes().last().map(|b| b.is_ascii_alphanumeric()).unwrap_or(false)
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let domain = format!("{}.orb", label);
        let target_url = if target.trim().contains("://") {
            String::from(target.trim())
        } else if target.trim().contains('.') && !target.trim().contains(' ') {
            format!("https://{}", target.trim())
        } else {
            String::new()
        };
        let destination_ok = target_url.starts_with("http://") || target_url.starts_with("https://");
        let forbidden_target = normalize_orb_domain(&target_url).is_some();
        if signed_owner.is_none() {
            message = String::from("Para registrar dominios, inicia sesión en tu OrbytAccount desde Ajustes → OrbytAccount y vuelve a register.orb.");
        } else if current_count >= 5 {
            message = String::from("Tu cuenta ya tiene cinco dominios .orb registrados, el máximo permitido por persona.");
        } else if !valid_label || reserved_orb_label(label) {
            message = String::from("Ese nombre no se puede registrar. Usa letras, números o guiones y evita los nombres reservados de Orbit.");
        } else if !destination_ok || forbidden_target {
            message = String::from("Escribe una dirección web HTTP o HTTPS válida; los dominios .orb no pueden apuntar a otros .orb.");
        } else if registered_orb_target(&domain).is_some() {
            message = format!("El dominio {} ya está registrado. El registro es gratuito y el nombre no se puede duplicar.", escape_html(&domain));
        } else {
            let path = orb_registry_path();
            let mut data = fs::read_to_string(&path).unwrap_or_default();
            let owner = signed_owner.as_deref().unwrap_or("");
            data.push_str(&format!("{}|{}|{}\n", domain, owner, target_url));
            match fs::write_file(&path, data.as_bytes()) {
                Ok(()) => {
                    persist::mark_dirty();
                    registered = Some(domain.clone());
                    message = format!("¡Listo! {} ya abre {}. Llevas {} de 5 dominios registrados; solo funcionan dentro de Orbit.", domain, target_url, current_count + 1);
                }
                Err(_) => message = String::from("No se pudo guardar el dominio. Comprueba que el almacenamiento del sistema esté disponible."),
            }
        }
    }

    let link = registered.as_ref().map(|d| format!("<p><a class='open' href='https://{}'>Abrir {}</a></p>", escape_html(d), escape_html(d))).unwrap_or_default();
    let account_status = if signed_owner.is_some() {
        let name = crate::account::profile().map(|p| p.first_name()).unwrap_or_else(|| String::from("cuenta"));
        format!("<p class='msg'>Sesión: {} · Dominios registrados: {}/5</p>", escape_html(&name), current_count)
    } else {
        String::from("<p class='msg'>Inicia sesión con OrbytAccount desde Ajustes → OrbytAccount para registrar. Se permiten hasta cinco dominios por cuenta.</p>")
    };
    let form = if signed_owner.is_some() && current_count < 5 {
        format!("<form action='https://register.orb/register' method='get'><label for='name'>Nombre del dominio</label><input id='name' name='name' placeholder='tal o tal.orb' value='{}' required><label for='target'>Enlace de destino</label><input id='target' name='target' placeholder='https://ejemplo.com' value='{}' required><button type='submit'>Registrar gratis</button></form>", escape_html(&requested_name), escape_html(&target))
    } else { String::new() };
    let html = format!(
        "<html><head><title>Registrar dominio .orb</title><style>body{{font-family:Arial,sans-serif;background:#10131a;color:#eef2f8;margin:0;padding:40px}}main{{max-width:620px;margin:8vh auto;background:#1c2230;padding:30px;border-radius:18px}}h1{{margin-top:0}}p{{color:#aeb8c9;line-height:1.5}}label{{display:block;margin:18px 0 6px}}input{{box-sizing:border-box;width:100%;padding:12px;border-radius:9px;border:1px solid #49556a;background:#111722;color:white;font-size:15px}}button,.open{{display:inline-block;margin-top:18px;padding:11px 18px;border:0;border-radius:9px;background:#438af5;color:white;text-decoration:none;font-size:15px}}.msg{{padding:12px;background:#283348;border-radius:9px}}</style></head><body><main><h1>Registrar un dominio .orb</h1><p>Elige un nombre gratis y asócialo a una web. El registro solo existe dentro de Orbit; la dirección .orb se verá en la barra del navegador.</p>{account_status}{form}{message}{link}<p><a href='https://orbitsearch.orb'>Volver a OrbitSearch</a></p></main></body></html>",
        account_status = account_status,
        form = form,
        message = if message.is_empty() { String::new() } else { format!("<p class='msg'>{}</p>", escape_html(&message)) },
        link = link,
    );
    parse_html(page_url, &html)
}

fn build_orbitsearch_home(url: &str) -> HtmlDoc {
    let html = "<html><head><title>OrbitSearch</title><style>\
body{font-family:Arial,sans-serif;background:#10131a;color:#eef2f8;margin:0} \
.home{height:82vh;display:flex;flex-direction:column;align-items:center;justify-content:center} \
.logo{font-size:54px;font-weight:650;letter-spacing:-2px;margin-bottom:26px;color:#f5f7fb} \
.logo b{color:#65a8ff}.box{width:min(600px,82vw);display:flex;border:1px solid #444d5e;border-radius:28px;padding:6px 8px 6px 20px;background:#1c2230;box-shadow:0 6px 25px rgba(0,0,0,.24)} \
.box input{flex:1;border:0;outline:0;font-size:16px;padding:9px;background:transparent;color:#fff} \
.box button{border:0;background:#438af5;color:#fff;border-radius:20px;padding:8px 18px;font-size:14px} \
.hint{color:#a7b0c0;font-size:13px;margin-top:18px}</style></head><body><main class='home'><div class='logo'>Orbit<b>Search</b></div><form class='box' action='https://orbitsearch.orb/search' method='get'><input name='q' aria-label='Buscar con OrbitSearch' autofocus><button type='submit'>Buscar</button></form><p class='hint'>Búsqueda web de Orbit · dominio interno .orb</p></main></body></html>";
    parse_html(url, html)
}

fn build_history_page(url: &str, clear: bool) -> HtmlDoc {
    if clear {
        let _ = fs::write_file(HISTORY_PATH, b"");
        persist::mark_dirty();
    }
    let raw = fs::read_to_string(HISTORY_PATH).unwrap_or_default();
    let entries: Vec<(&str, &str)> = raw
        .lines()
        .filter_map(|line| {
            let t = line.trim();
            if t.is_empty() {
                return None;
            }
            let (u, title) = t.split_once('|').unwrap_or((t, t));
            if u.is_empty() { None } else { Some((u, title)) }
        })
        .collect();
    let mut items = String::new();
    for &(u, title) in entries.iter().rev() {
        let eu = escape_html(u);
        let et = escape_html(if title.trim().is_empty() { u } else { title });
        items.push_str(&format!(
            "<li><a href=\"{}\">{}</a> <span class=\"muted\">— {}</span></li>",
            eu, et, eu
        ));
    }
    let body = if items.is_empty() {
        String::from("<p>El historial de navegación está vacío.</p>")
    } else {
        format!("<ul>{}</ul>", items)
    };
    let html = format!(
        "<style>body{{font-family:sans-serif;padding:24px;max-width:760px;margin:0 auto}} .muted{{color:#888;font-size:12px}} li{{margin:6px 0}}</style>\
         <title>Historial de Orbit</title><h1>Historial de navegación</h1>{}\
         <p><button href=\"orbyt://history?clear=1\">Borrar historial</button> <a href=\"orbyt://home\">Volver a Inicio</a></p>",
        body
    );
    parse_html(url, &html)
}

fn build_hardware_page(url: &str, ctx: &AppContext) -> HtmlDoc {
    let cpu = io::cpu_info();
    let mem = memory::stats();
    let dt = rtc::read_datetime();
    let devs = pci::devices();
    let procs = task::list_processes();
    let up_s = timer::uptime_ms() / 1000;

    let mut pci_lines = String::new();
    for d in &devs {
        pci_lines.push_str(&format!(
            "{:02x}:{:02x}.{}  [{:04x}:{:04x}]  {} — {}\n",
            d.bus, d.slot, d.func, d.vendor_id, d.device_id, d.vendor_name(), d.class_name()
        ));
    }

    let html = format!(
        "<title>Hardware en Vivo — Orbit</title>\
        <h1>Monitor de Hardware en Tiempo Real</h1>\
        <p>Datos leidos directamente desde <b>orbyt-kernel</b> ({} {:02} {} {:04} {:02}:{:02}:{:02}, uptime {} s).</p>\
        <div class=\"card\">\
          <h2>Procesador &amp; Memoria</h2>\
          <ul>\
            <li><b>CPU:</b> {} ({} hilos)</li>\
            <li><b>RAM Física Total:</b> {} MiB</li>\
            <li><b>Heap Kernel:</b> {} KB usados de {} MiB</li>\
            <li><b>Pantalla GOP:</b> {}×{} px (32bpp)</li>\
            <li><b>Procesos activos:</b> {}</li>\
          </ul>\
        </div>\
        <div class=\"card\">\
          <h2>Dispositivos PCI ({})</h2>\
          <pre>{}</pre>\
        </div>\
        <p><button href=\"orbyt://home\">Volver a Inicio</button></p>",
        dt.weekday_es(),
        dt.day,
        dt.month_es(),
        dt.year,
        dt.hour,
        dt.minute,
        dt.second,
        up_s,
        cpu.brand_str(),
        cpu.logical_cores,
        mem.total_ram_bytes / (1024 * 1024),
        mem.heap_used_bytes / 1024,
        mem.heap_total_bytes / (1024 * 1024),
        ctx.fb_width,
        ctx.fb_height,
        procs.len(),
        devs.len(),
        pci_lines
    );
    parse_html(url, &html)
}

fn build_search_page(url: &str, query: &str) -> HtmlDoc {
    // Todas las búsquedas de texto usan el mismo motor web que orbitsearch.orb.
    build_orbitsearch_results(url, &url_decode_str(query))
}

fn build_file_page(url: &str, path: &str) -> HtmlDoc {
    let norm = fs::normalize_path("/", path);
    if fs::is_dir(&norm) {
        let entries = fs::list_dir(&norm).unwrap_or_default();
        let mut list = String::new();
        if norm != "/" {
            let parent = fs::normalize_path(&norm, "..");
            list.push_str(&format!(
                "<li><a href=\"file://{}\"><b>.. (Subir)</b></a></li>",
                parent
            ));
        }
        for e in entries {
            let child = if norm == "/" {
                format!("/{}", e.name)
            } else {
                format!("{}/{}", norm, e.name)
            };
            if e.is_dir {
                list.push_str(&format!(
                    "<li><a href=\"file://{}\"><b>{}/</b></a> — Carpeta</li>",
                    child, e.name
                ));
            } else {
                list.push_str(&format!(
                    "<li><a href=\"file://{}\">{}</a> — {} B</li>",
                    child, e.name, e.size
                ));
            }
        }
        let html = format!(
            "<title>Indice de {}</title><h1>Directorio: <code>{}</code></h1><ul>{}</ul><p><a href=\"orbyt://home\">Inicio</a></p>",
            norm, norm, list
        );
        return parse_html(url, &html);
    }

    if orbyt_gfx::image::is_image_filename(&norm) {
        let fname = norm.rsplit('/').next().unwrap_or(&norm);
        return match fs::read_file(&norm) {
            Ok(bytes) => match orbyt_gfx::png::decode_png(&bytes) {
                Ok(img) => {
                    let max_w = 560u32;
                    let max_h = 340u32;
                    let (dw, dh, rgba) = if img.width > max_w || img.height > max_h {
                        let scale_w = (img.width as f32) / (max_w as f32);
                        let scale_h = (img.height as f32) / (max_h as f32);
                        let scale = if scale_w > scale_h { scale_w } else { scale_h };
                        let nw = ((img.width as f32 / scale) as u32).max(1);
                        let nh = ((img.height as f32 / scale) as u32).max(1);
                        (nw, nh, orbyt_gfx::image::resize_rgba_smart(&img.rgba, img.width, img.height, nw, nh))
                    } else if img.width <= 32 && img.height <= 32 {
                        let nw = img.width * 4;
                        let nh = img.height * 4;
                        (nw, nh, orbyt_gfx::png::resize_rgba_nearest(&img.rgba, img.width, img.height, nw, nh))
                    } else {
                        (img.width, img.height, img.rgba)
                    };
                    let src = format!("file://{}", norm);
                    let html = format!(
                        "<title>{} ({}x{})</title><h1>{} — {}×{} px</h1><p>Archivo PNG local: <code>{}</code></p><hr><img src=\"{}\" width=\"{}\" height=\"{}\" alt=\"{}\">",
                        fname, img.width, img.height, fname, img.width, img.height, norm, src, dw, dh, fname
                    );
                    let mut page = parse_html(url, &html);
                    page.images.insert(src, crate::web::Img { w: dw, h: dh, rgba });
                    page
                }
                Err(e) => parse_html(
                    url,
                    &format!(
                        "<title>{}</title><h1>No se pudo decodificar PNG</h1><p>{}: {}</p>",
                        fname, norm, e
                    ),
                ),
            },
            Err(err) => parse_html(
                url,
                &format!(
                    "<title>Error de archivo</title><h1>No se pudo abrir {}</h1><p>{}</p>",
                    norm, err
                ),
            ),
        };
    }

    match fs::read_to_string(&norm) {
        Ok(content) => {
            if norm.ends_with(".html") || norm.ends_with(".htm") {
                parse_html(url, &content)
            } else {
                let escaped = content
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let html = format!(
                    "<title>{}</title><h1>{}</h1><p>Ruta en OrbytFS: <code>{}</code></p><pre>{}</pre><p><a href=\"orbyt://home\">Inicio</a></p>",
                    norm.rsplit('/').next().unwrap_or(&norm),
                    norm.rsplit('/').next().unwrap_or(&norm),
                    norm,
                    escaped
                );
                parse_html(url, &html)
            }
        }
        Err(err) => parse_html(
            url,
            &format!(
                "<title>Error de archivo</title><h1>No se pudo abrir {}</h1><p>{}</p><p><button href=\"orbyt://home\">Volver a Inicio</button></p>",
                norm, err
            ),
        ),
    }
}

fn extract_json_str(haystack: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\":\"", key);
    let pos = haystack.find(&pat)? + pat.len();
    let rest = &haystack[pos..];
    let bytes = rest.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() && out.len() < 1200 {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let nxt = bytes[i + 1];
            match nxt {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push(' '),
                b'r' | b't' => out.push(' '),
                _ => {}
            }
            i += 2;
            continue;
        }
        if b == b'"' {
            break;
        }
        let ch = rest[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    Some(out)
}

fn find_meta_tag_content(html: &str, needle: &str) -> Option<String> {
    let pos = html.find(needle)?;
    let tag_start = html[..pos].rfind('<')?;
    let tag_end = html[pos..].find('>')? + pos;
    extract_attr(&html[tag_start..=tag_end], "content")
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const YT_CSS: &str = r#"
<style>
body { background: #0f0f0f; color: #f1f1f1; }
.yt-header { display: flex; justify-content: space-between; background: #0f0f0f; padding: 8px 10px; border: 1px solid #272727; border-radius: 12px; margin-bottom: 10px; }
.yt-brand { display: flex; gap: 6px; }
.yt-logo { background: #ff0000; color: #ffffff; border-radius: 6px; padding: 4px 10px; font-weight: bold; }
.yt-wordmark { font-weight: bold; font-size: 16px; color: #ffffff; margin: 0; }
.yt-cc { font-size: 10px; color: #aaaaaa; margin: 0; }
.yt-form { display: flex; gap: 6px; }
.yt-search-inp { background: #121212; color: #f1f1f1; border: 1px solid #303030; border-radius: 14px; width: 220px; padding: 5px 10px; }
.yt-search-btn { background: #272727; color: #f1f1f1; border: 1px solid #383838; border-radius: 14px; }
.yt-chips { display: flex; gap: 6px; margin-bottom: 10px; }
.yt-chip { background: #272727; color: #f1f1f1; border-radius: 8px; padding: 4px 10px; font-size: 12px; }
.yt-chip-active { background: #f1f1f1; color: #0f0f0f; border-radius: 8px; padding: 4px 10px; font-size: 12px; font-weight: bold; }
.yt-grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; }
.yt-card { background: #181818; border: 1px solid #272727; border-radius: 10px; padding: 8px; }
.yt-card img { display: block; width: 100%; height: auto; border-radius: 8px; margin-bottom: 6px; }
.yt-thumb { background: #1c222d; border: 1px solid #303030; border-radius: 8px; padding: 14px 8px 6px 8px; margin-bottom: 6px; }
.yt-play-row { display: flex; justify-content: center; }
.yt-play-dot { background: #ff0000; color: #ffffff; border-radius: 8px; padding: 3px 14px; font-weight: bold; }
.yt-dur-row { display: flex; justify-content: flex-end; margin-top: 6px; }
.yt-dur-tag { background: #0a0a0a; color: #ffffff; border-radius: 4px; padding: 1px 6px; font-size: 11px; margin: 0; }
.yt-vtitle { font-weight: bold; font-size: 13px; color: #f1f1f1; margin-bottom: 3px; }
.yt-chan-name { font-weight: bold; font-size: 14px; color: #f1f1f1; margin: 0; }
.yt-vmeta { color: #aaaaaa; font-size: 12px; margin: 0; }
.yt-player { background: #000000; border: 1px solid #272727; border-radius: 12px; padding: 16px 14px; margin-bottom: 8px; text-align: center; }
.yt-progress { background: #ff0000; height: 4px; border-radius: 2px; margin-bottom: 10px; }
.yt-actions { display: flex; justify-content: space-between; gap: 8px; margin-bottom: 10px; }
.yt-action-row { display: flex; gap: 6px; }
.yt-sub-btn { background: #ff0000; color: #ffffff; border-radius: 14px; font-weight: bold; }
.yt-pill-btn { background: #272727; color: #f1f1f1; border: 1px solid #383838; border-radius: 14px; }
.yt-desc { background: #181818; border: 1px solid #272727; border-radius: 10px; padding: 12px; }
</style>
"#;

const YT_HEADER_SCRIPT: &str = r#"
<script>
function ytSearch() {
  const qEl = document.getElementById("yt-q");
  const q = qEl ? qEl.value.trim() : "";
  if (q.length > 0) {
    location.href = "https://www.youtube.com/results?search_query=" + encodeURIComponent(q);
  }
}
</script>
"#;

fn yt_header_html(query_val: &str) -> String {
    format!(
        "<div class=\"yt-header\">\
          <div class=\"yt-brand\">\
            <button class=\"yt-logo\" href=\"https://www.youtube.com\">&gt;</button>\
            <p class=\"yt-wordmark\" href=\"https://www.youtube.com\">YouTube</p>\
            <p class=\"yt-cc\">ES</p>\
          </div>\
          <form class=\"yt-form\" onsubmit=\"ytSearch()\">\
            <input id=\"yt-q\" class=\"yt-search-inp\" name=\"search_query\" placeholder=\"Buscar en YouTube...\" value=\"{}\">\
            <button class=\"yt-search-btn\" onclick=\"ytSearch()\">Buscar</button>\
          </form>\
        </div>",
        escape_html(query_val)
    )
}

fn build_yt_card(vid: &str, title: &str, channel: &str, views: &str, dur: &str, bridge_ok: bool) -> String {
    let vurl = format!("https://www.youtube.com/watch?v={}", escape_html(vid));
    let thumb = if bridge_ok {
        format!(
            "<img style=\"border-radius: 8px;\" src=\"https://i.ytimg.com/vi/{}/hqdefault.jpg\" alt=\"{}\">",
            escape_html(vid),
            escape_html(title)
        )
    } else {
        let d_lbl = if dur.is_empty() { "HD" } else { dur };
        let tint = match vid.as_bytes().first().copied().unwrap_or(b'a') % 5 {
            0 => "#1b2230",
            1 => "#241b2c",
            2 => "#172623",
            3 => "#271d1a",
            _ => "#1b252e",
        };
        format!(
            "<div class=\"yt-thumb\" style=\"background: {};\">\
              <div class=\"yt-play-row\"><button class=\"yt-play-dot\" href=\"{}\">&gt;</button></div>\
              <div class=\"yt-dur-row\"><p class=\"yt-dur-tag\">{}</p></div>\
            </div>",
            tint,
            vurl,
            escape_html(d_lbl)
        )
    };
    let mut meta = String::from(channel);
    if !views.is_empty() {
        meta.push_str(" • ");
        meta.push_str(views);
    }
    if !dur.is_empty() {
        meta.push_str(" • ");
        meta.push_str(dur);
    }
    format!(
        "<div class=\"yt-card\" href=\"{}\">\
          {}\
          <p class=\"yt-vtitle\">{}</p>\
          <p class=\"yt-vmeta\">{}</p>\
        </div>",
        vurl,
        thumb,
        escape_html(title),
        escape_html(&meta)
    )
}

fn build_youtube_html(final_url: &str, html: &str, bridge_ok: bool) -> String {
    if final_url.contains("/watch") || final_url.contains("youtu.be/") {
        let vd_slice = html
            .find("\"videoDetails\"")
            .map(|p| &html[p..(p + 14_000).min(html.len())])
            .unwrap_or(html);

        let title = extract_json_str(vd_slice, "title")
            .or_else(|| find_meta_tag_content(html, "og:title"))
            .unwrap_or_else(|| String::from("Vídeo de YouTube"));
        let author = extract_json_str(vd_slice, "author")
            .unwrap_or_else(|| String::from("Canal Oficial"));
        let views = extract_json_str(vd_slice, "viewCount")
            .unwrap_or_else(|| String::from("1.4M vistas"));
        let url_vid = final_url
            .split("v=")
            .nth(1)
            .map(|s| s.split('&').next().unwrap_or(s))
            .filter(|s| !s.is_empty());
        let vid_id = extract_json_str(vd_slice, "videoId")
            .or_else(|| url_vid.map(String::from))
            .unwrap_or_else(|| String::from("aqz-KE-bpKQ"));
        let desc = extract_json_str(vd_slice, "shortDescription")
            .or_else(|| find_meta_tag_content(html, "og:description"))
            .unwrap_or_else(|| String::from("Cargado por Orbit TLS 1.3 con renderizado CSS/HTML5 y JavaKit en OrbytOS."));

        let poster_attr = if bridge_ok && !vid_id.is_empty() {
            format!(" poster=\"https://i.ytimg.com/vi/{}/hqdefault.jpg\"", escape_html(&vid_id))
        } else {
            String::new()
        };
        let thumb_html = format!(
            "<video id=\"yt-video\" controls{} src=\"https://www.youtube.com/watch?v={}\" style=\"width:100%; height:300px; display:block; background:#000; border-radius:12px;\"></video>",
            poster_attr,
            escape_html(&vid_id)
        );

        return format!(
            "<title>{} — YouTube</title>\
            {}\
            {}\
            <div class=\"yt-player\" id=\"yt-player\" style=\"padding:0; background:#000; border-radius:12px; overflow:hidden;\">\
              {}\
            </div>\
            <p class=\"yt-vmeta\" id=\"yt-player-status\" style=\"margin:6px 0 8px 0;\">Vista previa · OrbytOS aún no puede reproducir vídeos de YouTube</p>\
            <h1 style=\"font-size: 20px; margin-bottom: 6px;\">{}</h1>\
            <div class=\"yt-actions\">\
              <div class=\"yt-action-row\">\
                <p class=\"yt-chan-name\">{}</p>\
                <button id=\"yt-sub\" class=\"yt-sub-btn\" onclick=\"toggleSub()\">Suscribirse</button>\
              </div>\
              <div class=\"yt-action-row\">\
                <button id=\"yt-play-btn\" class=\"yt-pill-btn\" onclick=\"ytPlay()\">Pausar</button>\
                <button id=\"yt-like-btn\" class=\"yt-pill-btn\" onclick=\"toggleLike()\">Me gusta (128)</button>\
                <button class=\"yt-pill-btn\" onclick=\"ytShare()\">Compartir</button>\
                <button class=\"yt-pill-btn\" onclick=\"toggleDesc()\">Descripción</button>\
              </div>\
            </div>\
            <div id=\"yt-desc-box\" class=\"yt-desc\">\
              <p class=\"yt-vmeta\"><b>{} visualizaciones</b> • Canal: <b>{}</b></p>\
              <p>{}</p>\
              <p><a href=\"https://www.youtube.com\">Volver a portada YouTube</a></p>\
            </div>\
            {}\
            <script>\
            let playing = true;\
            let liked = false;\
            let likes = 128;\
            let subbed = false;\
            let descOpen = true;\
            function ytPlay() {{\
              playing = !playing;\
              const vid = document.getElementById(\"yt-video\");\
              if (vid) {{ if (playing) vid.play(); else vid.pause(); }}\
              const btn = document.getElementById(\"yt-play-btn\");\
              const st = document.getElementById(\"yt-player-status\");\
              if (btn) btn.textContent = playing ? \"Pausar\" : \"Reproducir\";\
              if (st) st.textContent = playing ? \"Reproduciendo stream HD • <video>\" : \"Vídeo en pausa\";\
              console.log(playing ? \"YouTube play\" : \"YouTube pause\");\
            }}\
            function togglePlay() {{ ytPlay(); }}\
            function toggleLike() {{\
              liked = !liked;\
              likes += liked ? 1 : -1;\
              const b = document.getElementById(\"yt-like-btn\");\
              if (b) {{\
                b.textContent = (liked ? \"Te gusta (\" : \"Me gusta (\") + likes + \")\";\
                b.style.backgroundColor = liked ? \"#3ea6ff\" : \"#272727\";\
                b.style.color = liked ? \"#0f0f0f\" : \"#f1f1f1\";\
              }}\
            }}\
            function toggleSub() {{\
              subbed = !subbed;\
              const s = document.getElementById(\"yt-sub\");\
              if (s) {{\
                s.textContent = subbed ? \"Suscrito\" : \"Suscribirse\";\
                s.style.backgroundColor = subbed ? \"#272727\" : \"#ff0000\";\
              }}\
            }}\
            function toggleDesc() {{\
              descOpen = !descOpen;\
              const d = document.getElementById(\"yt-desc-box\");\
              if (d) d.style.display = descOpen ? \"block\" : \"none\";\
            }}\
            function ytShare() {{\
              alert(\"Enlace copiado: \" + location.href);\
            }}\
            </script>",
            escape_html(&title),
            YT_CSS,
            yt_header_html(""),
            thumb_html,
            escape_html(&title),
            escape_html(&author),
            escape_html(&views),
            escape_html(&author),
            escape_html(&desc),
            YT_HEADER_SCRIPT
        );
    }

    // Home / feed / search listings
    let query_val = final_url
        .split("search_query=")
        .nth(1)
        .map(|s| {
            s.split('&')
                .next()
                .unwrap_or("")
                .replace('+', " ")
                .replace("%20", " ")
        })
        .unwrap_or_default();

    let search_area = html
        .find("ytInitialData")
        .map(|p| &html[p..])
        .unwrap_or(html);
    let mut cards_html = String::new();
    let mut seen: Vec<String> = Vec::new();
    let mut pos = 0usize;

    while pos < search_area.len() {
        let rem = &search_area[pos..];
        let next_pos = rem
            .find("videoRenderer\"")
            .into_iter()
            .chain(rem.find("VideoRenderer\""))
            .min();
        let Some(rel) = next_pos else {
            break;
        };
        let start = pos + rel;
        let window = &search_area[start..(start + 2600).min(search_area.len())];
        if let Some(vid) = extract_json_str(window, "videoId") {
            if !vid.is_empty() && !seen.contains(&vid) {
                let title = window
                    .find("\"title\"")
                    .and_then(|tp| extract_json_str(&window[tp..], "text").or_else(|| extract_json_str(&window[tp..], "simpleText")))
                    .unwrap_or_else(|| vid.clone());
                let channel = window
                    .find("\"ownerText\"")
                    .or_else(|| window.find("\"longBylineText\""))
                    .or_else(|| window.find("\"shortBylineText\""))
                    .and_then(|cp| extract_json_str(&window[cp..], "text"))
                    .unwrap_or_else(|| String::from("YouTube"));
                let views = window
                    .find("\"shortViewCountText\"")
                    .or_else(|| window.find("\"viewCountText\""))
                    .and_then(|vp| extract_json_str(&window[vp..], "simpleText").or_else(|| extract_json_str(&window[vp..], "text")))
                    .unwrap_or_default();
                let dur = window
                    .find("\"lengthText\"")
                    .and_then(|dp| extract_json_str(&window[dp..], "simpleText"))
                    .unwrap_or_default();
                cards_html.push_str(&build_yt_card(&vid, &title, &channel, &views, &dur, bridge_ok));
                seen.push(vid);
                if seen.len() >= 24 {
                    break;
                }
            }
        }
        pos = start + 14;
    }

    if cards_html.is_empty() {
        cards_html.push_str(
            "<p class=\"yt-vmeta\">YouTube no ha devuelto vídeos para esta página.              <a href=\"https://www.youtube.com\">Recargar</a> o usa el buscador.</p>",
        );
    }

    let q_low = query_val.to_ascii_lowercase();
    let chip_cls = |key: &str| -> &'static str {
        if key.is_empty() {
            if q_low.is_empty() { "yt-chip-active" } else { "yt-chip" }
        } else if q_low.contains(key) {
            "yt-chip-active"
        } else {
            "yt-chip"
        }
    };

    format!(
        "<title>{}YouTube — Orbit</title>\
        {}\
        {}\
        <div class=\"yt-chips\">\
          <button class=\"{}\" href=\"https://www.youtube.com\">Todos</button>\
          <button class=\"{}\" href=\"https://www.youtube.com/results?search_query=musica\">Música</button>\
          <button class=\"{}\" href=\"https://www.youtube.com/results?search_query=videojuegos\">Videojuegos</button>\
          <button class=\"{}\" href=\"https://www.youtube.com/results?search_query=rust+programming\">Programación</button>\
          <button class=\"{}\" href=\"https://www.youtube.com/results?search_query=noticias\">Noticias</button>\
          <button class=\"{}\" href=\"https://www.youtube.com/results?search_query=en+directo\">En directo</button>\
        </div>\
        <div class=\"yt-grid\">{}</div>\
        {}\
        <p class=\"yt-vmeta\" style=\"margin-top: 10px;\">Conectado por Orbit HTTPS TLS 1.3 • CSS Grid + JavaKit</p>",
        if query_val.is_empty() { String::new() } else { format!("{} - ", escape_html(&query_val)) },
        YT_CSS,
        yt_header_html(&query_val),
        chip_cls(""),
        chip_cls("musica"),
        chip_cls("videojuegos"),
        chip_cls("rust"),
        chip_cls("noticias"),
        chip_cls("directo"),
        cards_html,
        YT_HEADER_SCRIPT
    )
}

fn narrow_wikipedia_html(html: &str) -> String {
    let mut title_html = String::from("<title>Wikipedia</title>");
    if let (Some(ts), Some(te)) = (html.find("<title"), html.find("</title>")) {
        if te > ts {
            title_html = format!("{}</title>", &html[ts..te]);
        }
    }
    // Keep the stylesheet links of the original <head> so the page looks like Wikipedia.
    if let (Some(hs), Some(he)) = (html.find("<head"), html.find("</head>")) {
        if he > hs {
            let head = &html[hs..he];
            let mut links = String::new();
            let mut rest = head;
            while let Some(p) = rest.find("<link") {
                let tail = &rest[p..];
                let end = tail.find('>').map(|e| e + 1).unwrap_or(tail.len());
                let tag = &tail[..end];
                if tag.contains("stylesheet") {
                    links.push_str(tag);
                }
                rest = &tail[end..];
            }
            title_html.push_str(&links);
        }
    }
    let mut h1_html = String::new();
    if let Some(hs) = html.find("<h1") {
        if let Some(he_rel) = html[hs..].find("</h1>") {
            h1_html = format!("{}</h1>", &html[hs..hs + he_rel]);
        }
    }
    if let Some(marker) = html.find("id=\"mw-content-text\"") {
        let start = html[..marker].rfind('<').unwrap_or(marker);
        let mut end = (start + 120_000).min(html.len());
        while end > start && !html.is_char_boundary(end) {
            end -= 1;
        }
        return format!("<html><head>{}</head><body><div style=\"padding:16px 28px;max-width:1100px;margin:0 auto\">{}{}</div></body></html>", title_html, h1_html, &html[start..end]);
    }
    String::from(html)
}

const YT_HOME_TOPICS: &[&str] = &[
    "música novedades", "tendencias hoy", "noticias de hoy", "videojuegos", "ciencia", "tecnología",
    "fútbol mejores jugadas", "recetas fáciles", "humor", "documentales", "viajes", "programación",
    "tráiler película", "podcast", "deportes", "animales", "motor coches", "arte y dibujo",
    "espacio astronomía", "minecraft", "historia", "música en directo", "cortometraje animación", "DIY bricolaje",
];

/// True for the YouTube start page (no search, video, channel or shorts path).
fn is_youtube_home(lower_url: &str) -> bool {
    let rest = lower_url.split("://").nth(1).unwrap_or(lower_url);
    let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    let path = path.split(|c| c == '?' || c == '#').next().unwrap_or("/");
    rest.contains("youtube.com") && (path == "/" || path.is_empty() || path == "/feed/trending" || path == "/feed/explore")
}

fn url_decode_str(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strips tags and decodes the handful of entities DuckDuckGo's HTML uses.
fn html_text(fragment: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in fragment.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&quot;", "\"").replace("&#x27;", "'").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").trim().into()
}

/// OrbitSearch results fetched from DuckDuckGo's no-JS web search endpoint.
fn build_orbitsearch_results(url: &str, query: &str) -> HtmlDoc {
    if !prefs::is_network_allowed() || !net::is_ready() {
        return build_offline_page(url, None);
    }
    let mut items: Vec<(String, String, String)> = Vec::new();
    // Resultados web de DuckDuckGo. No sustituirlos por resultados de una sola enciclopedia.
    let ddg = format!("https://html.duckduckgo.com/html/?q={}", net::url_encode(query.trim()));
    if let Ok(resp) = net::http_get(&ddg, 15_000, 900_000) {
        let body = String::from_utf8_lossy(&resp.body);
        for chunk in body.split("<a").skip(1) {
            if items.len() >= 12 {
                break;
            }
            let Some(open_end) = chunk.find('>') else { continue };
            let opening = &chunk[..open_end];
            if !opening.to_ascii_lowercase().contains("result__a") { continue; }
            let Some(h0) = opening.to_ascii_lowercase().find("href=\"") else { continue };
            let after_href = &opening[h0 + 6..];
            let Some(h1) = after_href.find('"') else { continue };
            let raw_href = after_href[..h1].replace("&amp;", "&");
            let link = if let Some(p) = raw_href.find("uddg=") {
                let enc = &raw_href[p + 5..];
                url_decode_str(enc.split('&').next().unwrap_or(enc))
            } else if raw_href.starts_with("//") {
                format!("https:{}", raw_href)
            } else {
                raw_href.clone()
            };
            if link.contains("duckduckgo.com/y.js") || !link.starts_with("http") {
                continue; // anuncios
            }
            let title = chunk[open_end + 1..].find("</a>").map(|t1| html_text(&chunk[open_end + 1..open_end + 1 + t1])).unwrap_or_default();
            let lower_chunk = chunk.to_ascii_lowercase();
            let snippet = lower_chunk.find("result__snippet").and_then(|s0| {
                let t = &chunk[s0..];
                let t = &t[t.find('>')? + 1..];
                t.find('<').map(|e| html_text(&t[..e]))
            }).unwrap_or_default();
            if !title.is_empty() {
                items.push((title, link, snippet));
            }
        }
    }
    let mut res = String::new();
    for (title, link, snippet) in &items {
        let host = link.split_once("://").map(|x| x.1).unwrap_or(link).split('/').next().unwrap_or("");
        let crumbs = link.split_once("://").map(|x| x.1).unwrap_or(link).trim_end_matches('/').replace('/', " › ");
        res.push_str(&format!(
            "<div class=\"g\"><div class=\"gsite\"><span class=\"gfav\">{}</span><div><div class=\"gname\">{}</div><div class=\"gcrumb\">{}</div></div></div><a class=\"gtitle\" href=\"{}\">{}</a><p class=\"gsnip\">{}</p></div>",
            escape_html(&host.trim_start_matches("www.").chars().next().unwrap_or('•').to_uppercase().collect::<String>()),
            escape_html(host.trim_start_matches("www.")),
            escape_html(&crumbs.chars().take(70).collect::<String>()),
            escape_html(link),
            escape_html(title),
            escape_html(snippet)
        ));
    }
    if res.is_empty() {
        res = format!("<p class=\"gsnip\">No se han encontrado resultados para <b>{}</b>.</p>", escape_html(query));
    }
    let html = format!(
        "<html><head><title>{q} - OrbitSearch</title><style>\
body{{font-family:Arial,sans-serif;background:#fff;color:#202124;margin:0}}\
.top{{display:flex;align-items:center;gap:22px;padding:18px 24px 12px 24px;border-bottom:1px solid #ebebeb}}\
.logo{{font-size:26px;font-weight:bold;letter-spacing:-1px}}\
.box{{flex:1;max-width:640px;display:flex;border:1px solid #dfe1e5;border-radius:24px;padding:4px 6px 4px 18px;box-shadow:0 1px 6px rgba(32,33,36,.18)}}\
.box input{{flex:1;border:none;font-size:16px;padding:8px 0;background:transparent}}\
.box button{{border:none;background:#1a73e8;color:#fff;border-radius:18px;padding:6px 16px;font-size:14px}}\
.tabs{{display:flex;gap:24px;padding:10px 0 0 180px;font-size:14px;color:#5f6368;border-bottom:1px solid #ebebeb}}\
.tabs span{{padding-bottom:10px}} .tabs .on{{color:#1a73e8;border-bottom:3px solid #1a73e8}}\
.res{{padding:14px 0 40px 180px;max-width:650px}}\
.stats{{color:#70757a;font-size:14px;margin:0 0 18px 0}}\
.g{{margin:0 0 28px 0}}\
.gsite{{display:flex;align-items:center;gap:10px;margin-bottom:4px}}\
.gfav{{width:26px;height:26px;border-radius:13px;background:#f1f3f4;color:#5f6368;display:flex;align-items:center;justify-content:center;font-size:13px;font-weight:bold}}\
.gname{{font-size:14px;color:#202124}} .gcrumb{{font-size:12px;color:#4d5156}}\
.gtitle{{font-size:20px;color:#1a0dab;text-decoration:none;display:block;margin:2px 0 4px 0}}\
.gsnip{{font-size:14px;line-height:1.58;color:#4d5156;margin:0}}\
</style></head><body>\
<div class=\"top\"><span class=\"logo\">OrbitSearch</span>\
<form class=\"box\" action=\"https://orbitsearch.orb/search\" method=\"get\"><input name=\"q\" value=\"{q}\"><button type=\"submit\">Buscar</button></form></div>\
<div class=\"tabs\"><span class=\"on\">Todo</span><span>Imágenes</span><span>Vídeos</span><span>Noticias</span></div>\
<div class=\"res\"><p class=\"stats\">Aproximadamente {n} resultados</p>{res}</div></body></html>",
        q = escape_html(query),
        n = items.len(),
        res = res
    );
    parse_html(url, &html)
}

#[allow(dead_code)]
fn load_web_direct(url: &str) -> HtmlDoc {
    load_web_direct_ex(url, None, None)
}

fn load_web_direct_ex(url: &str, post: Option<&crate::web::FormSubmission>, referer: Option<&str>) -> HtmlDoc {
    if !prefs::is_network_allowed() {
        let msg = i18n::tr(
            prefs::language(),
            "Wi-Fi desactivado o Modo Avión activo. Actívalo en Ajustes o en el Centro de Control.",
            "Wi-Fi is turned off or Airplane Mode is enabled. Turn it on in Settings or Control Center.",
            "El Wi-Fi està desactivat o el Mode avió està actiu. Activa'l a Configuració o al Centre de Control.",
        );
        return build_offline_page(url, Some(msg));
    }
    if !net::is_ready() {
        return build_offline_page(url, Some("Adaptador Intel e1000 no detectado"));
    }
    let referer = referer.filter(|r| r.starts_with("http://") || r.starts_with("https://"));
    let result = match post {
        Some(p) => {
            let ct = p.content_type.replace(['\r', '\n'], "");
            let headers = format!("Content-Type: {}\r\nAccept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n", ct);
            net::http_request_ex(&p.method, url, &headers, Some(p.body.as_deref().unwrap_or("").as_bytes()), referer, 18_000, 2_000_000)
        }
        None => net::http_request_ex("GET", url, "", None, referer, 18_000, 2_000_000),
    };
    match result {
        Ok(resp) => {
            let final_url = resp.final_url.clone();
            // Images (thumbnails, posters) are fetched and decoded natively now.
            let bridge_ok = true;
            let body_text = String::from_utf8_lossy(&resp.body);
            let lower_url = final_url.to_lowercase();

            if lower_url.contains("youtube.com") || lower_url.contains("youtu.be") {
                // YouTube's home has no videos without a signed-in session (it only says
                // "try searching"), so fill it with real, varying results for a random topic.
                if is_youtube_home(&lower_url) {
                    let topic = YT_HOME_TOPICS[(orbyt_kernel::timer::ticks().wrapping_mul(2654435761) >> 7) as usize % YT_HOME_TOPICS.len()];
                    let search = format!("https://www.youtube.com/results?search_query={}", net::url_encode(topic));
                    if let Ok(r) = net::http_get(&search, 18_000, 2_500_000) {
                        let feed = String::from_utf8_lossy(&r.body);
                        let yt_html = build_youtube_html(&final_url, &feed, bridge_ok).replacen(
                            "<div class=\"yt-grid\">",
                            &format!("<p class=\"yt-vmeta\" style=\"margin: 4px 0 10px 0;\">Recomendados ahora · {}</p><div class=\"yt-grid\">", escape_html(topic)),
                            1,
                        );
                        return parse_html_opts(&final_url, &yt_html, bridge_ok);
                    }
                }
                let yt_html = build_youtube_html(&final_url, &body_text, bridge_ok);
                return parse_html_opts(&final_url, &yt_html, bridge_ok);
            }
            if lower_url.contains("wikipedia.org") {
                let wiki_html = narrow_wikipedia_html(&body_text);
                return parse_html_opts(&final_url, &wiki_html, bridge_ok);
            }
            if resp.content_type.to_lowercase().contains("html")
                || body_text.trim_start().starts_with('<')
            {
                parse_html_opts(&final_url, &body_text, bridge_ok)
            } else {
                let esc = escape_html(&body_text);
                let html = format!(
                    "<title>{}</title><h1>Respuesta HTTP {}</h1><pre>{}</pre><p><a href=\"orbyt://home\">Inicio</a></p>",
                    escape_html(&final_url), resp.status_code, esc
                );
                parse_html(&final_url, &html)
            }
        }
        Err(err) => {
            if url.to_lowercase().contains("youtube.com") {
                let yt_html = build_youtube_html(url, "", false);
                return parse_html(url, &yt_html);
            }
            let mut page = build_offline_page(url, Some(&err));
            page.trust_unverified = url.starts_with("https://");
            page
        }
    }
}

fn build_offline_page(url: &str, err_msg: Option<&str>) -> HtmlDoc {
    let devs = pci::devices();
    let nic = devs
        .iter()
        .find(|d| d.class_code == 0x02)
        .map(|d| format!("{} ({:04x}:{:04x})", d.vendor_name(), d.vendor_id, d.device_id))
        .unwrap_or_else(|| String::from("Ningún adaptador detectado"));

    let (tx, rx, _, _) = net::e1000::stats();
    let mac = net::format_mac(net::e1000::mac_addr());
    let ip_s = net::format_ip(net::guest_ip());
    let detail = err_msg.unwrap_or("Error de red");

    let html = format!(
        "<title>Sin conexión — Orbit</title>\
        <h1>No se pudo cargar la página</h1>\
        <p>Error al abrir <code>{}</code>: <b>{}</b></p>\
        <div class=\"card\">\
          <h2>Estado de la red bare-metal (e1000 + TCP/IP + TLS 1.3)</h2>\
          <ul>\
            <li><b>Controlador PCI:</b> {}</li>\
            <li><b>MAC:</b> {} &bull; <b>IPv4:</b> {} &bull; <b>TX/RX:</b> {}/{} paquetes</li>\
          </ul>\
        </div>\
        <p><button href=\"orbyt://chromium?{}\">Probar en Chromium</button> <button href=\"orbyt://home\">Ir a Inicio</button></p>\
        <p>Orbit todavía no carga todas las páginas: de momento te recomendamos Chromium.</p>\
        <p><a href=\"https://example.com\">Probar https://example.com</a> &bull; <a href=\"orbyt://hardware\">Ver Hardware</a></p>",
        escape_html(url),
        escape_html(detail),
        nic,
        mac,
        ip_s,
        tx,
        rx,
        escape_html(url)
    );
    parse_html(url, &html)
}

fn build_home_html(dark: bool) -> String {
    let dt = orbyt_kernel::rtc::read_datetime();
    let greet = match dt.hour {
        6..=13 => "Buenos días",
        14..=20 => "Buenas tardes",
        _ => "Buenas noches",
    };
    const DAYS: [&str; 7] = ["Domingo", "Lunes", "Martes", "Miércoles", "Jueves", "Viernes", "Sábado"];
    const MONTHS: [&str; 12] = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];
    let wd = DAYS[(dt.weekday.max(1) as usize - 1).min(6)];
    let mo = MONTHS[(dt.month.max(1) as usize - 1).min(11)];
    let date = format!("{}, {} de {}", wd, dt.day, mo);
    let vars: [(&str, &str); 9] = if dark {
        [("BG", "#1c1c1e"), ("FG", "#f2f2f7"), ("MUTED", "#98989d"), ("CARD", "#2c2c2e"), ("BD", "#3a3a3c"), ("ACCENT", "#0a84ff"), ("SH", "0.35"), ("GREET", greet), ("DATE", "")]
    } else {
        [("BG", "#f5f5f7"), ("FG", "#1d1d1f"), ("MUTED", "#6e6e73"), ("CARD", "#ffffff"), ("BD", "#e5e5ea"), ("ACCENT", "#007aff"), ("SH", "0.06"), ("GREET", greet), ("DATE", "")]
    };
    let mut html = String::from(include_str!("home.html"));
    let lang = crate::prefs::language();
    use crate::i18n::tr;
    for (k, v) in [
        ("%RECO_T%", tr(lang, "De momento, te recomendamos Chromium", "For now, we recommend Chromium", "De moment, et recomanem Chromium")),
        ("%RECO_S%", tr(lang, "Orbit todavía está en desarrollo y no carga bien todas las páginas. Con Chromium funcionan casi todas.", "Orbit is still being developed and does not load every page well. Most of them work in Chromium.", "Orbit encara està en desenvolupament i no carrega bé totes les pàgines. Amb Chromium funcionen gairebé totes.")),
        ("%RECO_B%", tr(lang, "Abrir Chromium", "Open Chromium", "Obre Chromium")),
    ] {
        html = html.replace(k, v);
    }
    for (k, v) in vars.iter() {
        let val = if *k == "DATE" { date.as_str() } else { *v };
        html = html.replace(&format!("%{}%", k), val);
    }
    html
}

/// Test page for the JavaScript engine: modern syntax (classes, async/await, modules…).
const QUICKJS_HTML: &str = r##"
<title>Prueba de JavaScript moderno — Orbit</title>
<style>
.qj-ok { background: #dcfce7; color: #166534; padding: 2px 10px; border-radius: 999px; font-weight: 600; }
.qj-bad { background: #fee2e2; color: #991b1b; padding: 2px 10px; border-radius: 999px; font-weight: 600; }
.qj-list { list-style: none; padding: 0; }
.qj-list li { padding: 6px 10px; margin-bottom: 4px; border-radius: 6px; background: rgba(99, 102, 241, 0.08); font-family: monospace; }
</style>
<h1>JavaScript moderno en Orbit</h1>
<p>Motor web: <b>OrbitEngine</b> (propio de OrbytOS). Motor JavaScript: <b id="engine">desconocido</b></p>
<p id="qjs-status"><span class="qj-bad">El script moderno no se ha ejecutado</span> (con JavaKit es lo esperado).</p>
<ul id="qjs-list" class="qj-list"></ul>
<p id="qjs-async">async/await: esperando…</p>
<p id="qjs-module">Módulo ES: no ejecutado</p>
<button id="qjs-btn">Contar clics (clase con campo privado)</button> <span id="qjs-count">0</span>
<script>
document.getElementById('engine').textContent = /QuickJS/.test(navigator.userAgent) ? 'QuickJS' : 'JavaKit';
</script>
<script>
class Counter {
  #n = 0;
  static created = 0;
  static { Counter.created = 0; }
  constructor(label) { this.label = label; Counter.created++; }
  inc() { return ++this.#n; }
  get value() { return this.#n; }
}
class NamedCounter extends Counter {
  toString() { return `${this.label}: ${this.value}`; }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function* fib() { let [a, b] = [0, 1]; for (;;) { yield a; [a, b] = [b, a + b]; } }
const checks = [];
const check = (name, fn) => { try { checks.push([name, fn() === true]); } catch (e) { checks.push([name + ' (' + e.message + ')', false]); } };
check('clases + herencia + campo privado', () => { const c = new NamedCounter('x'); c.inc(); c.inc(); return String(c) === 'x: 2'; });
check('desestructuración y spread', () => { const { a, ...rest } = { a: 1, b: 2, c: 3 }; return a === 1 && Object.keys(rest).join() === 'b,c' && Math.max(...[3, 9, 4]) === 9; });
check('?. y ??', () => { const o = { p: null }; return o.p?.q === undefined && (o.p ?? 'def') === 'def'; });
check('generadores', () => { const it = fib(); const v = []; for (let i = 0; i < 8; i++) v.push(it.next().value); return v.join() === '0,1,1,2,3,5,8,13'; });
check('Map / Set', () => new Map([[1, 'a']]).get(1) === 'a' && new Set([1, 1, 2]).size === 2);
check('BigInt', () => (2n ** 64n).toString() === '18446744073709551616');
check('regex con grupos con nombre', () => /(?<y>\d{4})-(?<m>\d{2})/.exec('2026-12').groups.m === '12');
check('Array.at / flatMap / Object.fromEntries', () => [1, 2, 3].at(-1) === 3 && [[1], [2]].flatMap((x) => x).length === 2 && Object.fromEntries([['k', 1]]).k === 1);
check('Math (Rust libm)', () => Math.abs(Math.sin(Math.PI / 2) - 1) < 1e-9 && Math.abs(Math.pow(2, 0.5) - Math.SQRT2) < 1e-9);
check('JSON', () => JSON.parse(JSON.stringify({ a: [1, { b: 'ñ' }] })).a[1].b === 'ñ');
check('URL / URLSearchParams', () => new URL('../x?q=1#h', 'https://a.b/c/d/e').href === 'https://a.b/c/x?q=1#h' && new URLSearchParams('a=1&b=2').get('b') === '2');
const list = document.getElementById('qjs-list');
for (const [name, ok] of checks) {
  const li = document.createElement('li');
  li.textContent = (ok ? '[OK] ' : '[FALLO] ') + name;
  list.appendChild(li);
}
const passed = checks.filter(([, ok]) => ok).length;
document.getElementById('qjs-status').innerHTML = passed === checks.length
  ? `<span class="qj-ok">Correcto: ${passed}/${checks.length} pruebas</span> de sintaxis moderna`
  : `<span class="qj-bad">${passed}/${checks.length} pruebas</span>`;
console.log(`[prueba] ${passed}/${checks.length} correctas`);
(async () => {
  const t0 = performance.now();
  await sleep(50);
  const results = await Promise.all([1, 2, 3].map(async (x) => { await null; return x * 10; }));
  document.getElementById('qjs-async').textContent = `async/await: correcto (${results.join(', ')}) tras ${Math.round(performance.now() - t0)} ms`;
  console.log('[prueba] async/await correcto');
})();
const counter = new Counter('clics');
document.getElementById('qjs-btn').addEventListener('click', () => {
  document.getElementById('qjs-count').textContent = String(counter.inc());
});
</script>
<script type="module">
const mod = { ok: true };
export const answer = 42;
document.getElementById('qjs-module').textContent = `Módulo ES: correcto (answer = ${answer}, import.meta.url = ${import.meta.url})`;
</script>
"##;

const JAVAKIT_HTML: &str = r##"
<title>JavaKit Lab — Orbit</title>
<style>
.jk-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(320px, 1fr)); gap: 14px; }
.jk-row { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
.jk-badge { display: inline-block; padding: 2px 10px; border-radius: 999px; font-weight: 600; font-size: 13px; }
.jk-ok { background: #dcfce7; color: #166534; }
.jk-bad { background: #fee2e2; color: #991b1b; }
.jk-clock { font-size: 34px; font-weight: 700; letter-spacing: 1px; font-variant-numeric: tabular-nums; }
.jk-track { height: 12px; border-radius: 6px; background: #e5e7eb; overflow: hidden; }
.jk-bar { height: 12px; width: 0%; border-radius: 6px; background: linear-gradient(90deg, #6366f1, #ec4899); }
.jk-todo { list-style: none; padding: 0; margin: 8px 0 0 0; }
.jk-todo li { display: flex; justify-content: space-between; align-items: center; padding: 6px 10px; margin-bottom: 4px; border-radius: 6px; background: rgba(99, 102, 241, 0.08); }
.jk-todo li.done span { text-decoration: line-through; opacity: 0.55; }
.jk-key { display: inline-block; min-width: 40px; padding: 6px 10px; border-radius: 6px; border: 1px solid #94a3b8; box-shadow: 0 2px 0 #94a3b8; font-family: monospace; text-align: center; }
.jk-orb { width: 46px; height: 46px; border-radius: 50%; background: radial-gradient(circle at 30% 30%, #fde68a, #f97316); box-shadow: 0 4px 12px rgba(249, 115, 22, 0.45); }
.jk-fail { color: #b91c1c; font-family: monospace; font-size: 12px; }
</style>
<h1>JavaKit Lab</h1>
<p id="status">Cargando JavaScript…</p>
<div class="jk-grid">
  <div class="card">
    <h2>Autotest del motor</h2>
    <p><span id="test-badge" class="jk-badge">…</span> <span id="test-summary"></span></p>
    <div id="test-fails"></div>
    <button id="btn-retest">Repetir pruebas</button>
  </div>
  <div class="card">
    <h2>Reloj en vivo (setInterval + Date)</h2>
    <div id="clock" class="jk-clock">--:--:--</div>
    <p id="date-long"></p>
  </div>
  <div class="card">
    <h2>Animación (requestAnimationFrame)</h2>
    <div class="jk-track"><div id="bar" class="jk-bar"></div></div>
    <p class="jk-row"><button id="btn-anim">Animar</button> <span id="anim-info">0%</span></p>
    <div id="orb" class="jk-orb"></div>
  </div>
  <div class="card">
    <h2>Lista de tareas (DOM dinámico)</h2>
    <div class="jk-row">
      <input id="todo-input" placeholder="Nueva tarea y Enter">
      <button id="todo-add">Añadir</button>
    </div>
    <ul id="todo-list" class="jk-todo"></ul>
    <p id="todo-count"></p>
  </div>
  <div class="card">
    <h2>Teclado (keydown en document)</h2>
    <p>Última tecla: <span id="last-key" class="jk-key">—</span></p>
    <p id="key-info">Pulsa una tecla con la página enfocada.</p>
  </div>
  <div class="card">
    <h2>Clases, async/await y fetch</h2>
    <p id="class-out"></p>
    <p id="async-out">Esperando…</p>
    <button id="btn-fetch">fetch("https://example.com")</button>
    <p id="fetch-out"></p>
  </div>
</div>
<pre id="code-log">Listo.</pre>
<script>
const $ = (sel, root = document) => root.querySelector(sel);

// ── autotest ──
function runTests() {
  const results = [];
  const t = (name, fn, want) => {
    let got;
    try { got = fn(); } catch (e) { got = "throw " + e; }
    const ok = JSON.stringify(got) === JSON.stringify(want);
    results.push({ name, ok, got });
  };
  t("destructuring", () => { const { a, b: [c, ...d] = [] } = { a: 1, b: [2, 3, 4] }; return [a, c, d]; }, [1, 2, [3, 4]]);
  t("spread/rest", () => ((...xs) => Math.max(...xs, 0))(...[3, 9]), 9);
  t("default params", () => ((x, y = x * 2) => x + y)(2), 6);
  t("object spread", () => ({ ...{ a: 1 }, b: 2 }), { a: 1, b: 2 });
  t("clases + herencia", () => { class A { constructor(x) { this.x = x; } get d() { return this.x * 2; } } class B extends A { get d() { return super.d + 1; } } return new B(5).d; }, 11);
  t("métodos estáticos", () => { class C { static make() { return new C(); } } return C.make() instanceof C; }, true);
  t("closures let", () => { const f = []; for (let i = 0; i < 3; i++) f.push(() => i); return f.map(g => g()); }, [0, 1, 2]);
  t("regex + grupos", () => "2026-12-07".replace(/(\d+)-(\d+)-(\d+)/, "$3/$2/$1"), "07/12/2026");
  t("regex con nombre", () => "v=42".match(/v=(?<n>\d+)/).groups.n, "42");
  t("replace con función", () => "hola mundo".replace(/\b\w/g, c => c.toUpperCase()), "Hola Mundo");
  t("Map/Set", () => { const m = new Map([["a", 1]]); m.set("b", 2); return [m.size, [...new Set([1, 1, 2])]]; }, [2, [1, 2]]);
  t("JSON", () => JSON.parse(JSON.stringify({ x: [1, { y: "z" }] })).x[1].y, "z");
  t("operadores bit", () => [5 & 3, 5 | 3, ~5, 1 << 3, -8 >> 1, 2 ** 8], [1, 7, -6, 8, -4, 256]);
  t("??= ||= &&=", () => { let a = null, b = 0, c = 1; a ??= 1; b ||= 2; c &&= 3; return [a, b, c]; }, [1, 2, 3]);
  t("optional chaining", () => [({ a: { b: 1 } })?.a?.b, null?.x], [1, undefined]);
  t("getters/setters", () => { const o = { v: 1, get d() { return this.v * 2; }, set d(x) { this.v = x; } }; o.d = 5; return o.d; }, 10);
  t("Array moderno", () => [[3, 1, 2].toSorted(), [1, [2, [3]]].flat(2), [1, 2, 3].findLast(x => x < 3), [1, 2, 3].at(-1)], [[1, 2, 3], [1, 2, 3], 2, 3]);
  t("String moderno", () => ["abc".padStart(5, "-"), "a-b".replaceAll("-", "+"), "xyz".at(-1)], ["--abc", "a+b", "z"]);
  t("Number", () => [(3.14159).toFixed(2), (255).toString(16), Number.isInteger(4)], ["3.14", "ff", true]);
  t("Math", () => [Math.round(Math.sin(Math.PI / 2)), Math.hypot(3, 4), Math.trunc(-2.5)], [1, 5, -2]);
  t("Date", () => { const d = new Date(2024, 1, 29); return [d.getDate(), d.getMonth(), d.getDay()]; }, [29, 1, 4]);
  t("Object.*", () => [Object.entries({ a: 1 }), Object.fromEntries([["b", 2]])], [[["a", 1]], { b: 2 }]);
  t("bind/call/apply", () => { function f(p) { return this.v + p; } return [f.call({ v: 1 }, 1), f.apply({ v: 2 }, [2]), f.bind({ v: 3 })(3)]; }, [2, 4, 6]);
  t("tagged templates", () => ((s, ...v) => s.join("|") + v.join(","))`a${1}b${2}`, "a|b|1,2");
  t("try/catch Error", () => { try { throw new TypeError("x"); } catch (e) { return [e.name, e.message, e instanceof TypeError]; } }, ["TypeError", "x", true]);
  t("for-in / for-of", () => { const r = []; for (const k in { a: 1, b: 2 }) r.push(k); for (const [k, v] of new Map([["c", 3]])) r.push(k + v); return r; }, ["a", "b", "c3"]);
  t("DOM create/append", () => { const d = document.createElement("div"); d.className = "x y"; d.dataset.k = "v"; const s = document.createElement("span"); s.textContent = "hi"; d.append(s, " !"); return [d.children.length, d.getAttribute("data-k"), d.classList.contains("y"), d.textContent]; }, [1, "v", true, "hi !"]);
  t("querySelector", () => [!!$("#clock"), document.querySelectorAll(".card").length >= 6, $(".jk-track").firstElementChild.id], [true, true, "bar"]);
  t("closest/matches", () => [$("#bar").closest(".card") !== null, $("#bar").matches(".jk-bar")], [true, true]);
  t("eventos custom", () => { let got = 0; const d = document.createElement("div"); d.addEventListener("ping", e => got = e.detail); d.dispatchEvent(new CustomEvent("ping", { detail: 7 })); return got; }, 7);
  t("URL/URLSearchParams", () => [new URL("https://a.com/p?x=1").searchParams.get("x"), new URLSearchParams({ q: "a b" }).toString()], ["1", "q=a%20b"]);
  const okN = results.filter(r => r.ok).length;
  const badge = $("#test-badge");
  badge.textContent = okN === results.length ? "✓ todo OK" : "✗ " + (results.length - okN) + " fallos";
  badge.className = "jk-badge " + (okN === results.length ? "jk-ok" : "jk-bad");
  $("#test-summary").textContent = `${okN}/${results.length} pruebas superadas`;
  $("#test-fails").innerHTML = results.filter(r => !r.ok).map(r => `<div class="jk-fail">✗ ${r.name}: ${JSON.stringify(r.got)}</div>`).join("");
  console.log(`Autotest JavaKit: ${okN}/${results.length}`);
  return okN;
}
$("#btn-retest").addEventListener("click", runTests);

// ── live clock ──
const fmt2 = n => String(n).padStart(2, "0");
function tickClock() {
  const d = new Date();
  $("#clock").textContent = `${fmt2(d.getHours())}:${fmt2(d.getMinutes())}:${fmt2(d.getSeconds())}`;
  $("#date-long").textContent = d.toLocaleDateString("es-ES", { weekday: "long", day: "numeric", month: "long", year: "numeric" });
}
tickClock();
setInterval(tickClock, 1000);

// ── animation ──
let animStart = null;
function frame(ts) {
  if (animStart === null) animStart = ts;
  const p = Math.min(1, (ts - animStart) / 1500);
  const eased = 1 - Math.pow(1 - p, 3);
  $("#bar").style.width = (eased * 100).toFixed(1) + "%";
  $("#orb").style.transform = `translateX(${Math.round(eased * 220)}px) rotate(${Math.round(eased * 360)}deg)`;
  $("#anim-info").textContent = Math.round(eased * 100) + "%";
  if (p < 1) requestAnimationFrame(frame);
}
$("#btn-anim").addEventListener("click", () => { animStart = null; requestAnimationFrame(frame); });

// ── todo list ──
const todos = [];
function renderTodos() {
  const list = $("#todo-list");
  list.replaceChildren();
  todos.forEach((t, i) => {
    const li = document.createElement("li");
    if (t.done) li.classList.add("done");
    const span = document.createElement("span");
    span.textContent = t.text;
    const btn = document.createElement("button");
    btn.textContent = t.done ? "↺" : "✓";
    btn.addEventListener("click", () => { t.done = !t.done; renderTodos(); });
    const del = document.createElement("button");
    del.textContent = "✕";
    del.addEventListener("click", () => { todos.splice(i, 1); renderTodos(); });
    const actions = document.createElement("span");
    actions.append(btn, " ", del);
    li.append(span, actions);
    list.appendChild(li);
  });
  const left = todos.filter(t => !t.done).length;
  $("#todo-count").textContent = todos.length ? `${left} pendiente${left === 1 ? "" : "s"} de ${todos.length}` : "Sin tareas todavía.";
}
function addTodo() {
  const input = $("#todo-input");
  const text = input.value.trim();
  if (!text) return;
  todos.push({ text, done: false });
  input.value = "";
  renderTodos();
}
$("#todo-add").addEventListener("click", addTodo);
$("#todo-input").addEventListener("keydown", e => { if (e.key === "Enter") { e.preventDefault(); addTodo(); } });
["Probar JavaKit", "Leer la documentación"].forEach(text => todos.push({ text, done: false }));
renderTodos();

// ── keyboard ──
document.addEventListener("keydown", e => {
  if (e.target && e.target.tagName === "INPUT") return;
  $("#last-key").textContent = e.key === " " ? "Espacio" : e.key;
  $("#key-info").textContent = `code=${e.code} keyCode=${e.keyCode}${e.ctrlKey ? " +Ctrl" : ""}${e.shiftKey ? " +Shift" : ""}`;
});

// ── classes, async, fetch ──
class Shape { constructor(name) { this.name = name; } area() { return 0; } toString() { return `${this.name} (área ${this.area().toFixed(2)})`; } }
class Circle extends Shape { #r; constructor(r) { super("círculo"); this.#r = r; } area() { return Math.PI * this.#r ** 2; } }
class Rect extends Shape { constructor(w, h) { super("rectángulo"); Object.assign(this, { w, h }); } area() { return this.w * this.h; } }
$("#class-out").textContent = [new Circle(1.5), new Rect(2, 3)].map(String).join(" · ");
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const t0 = performance.now();
  await sleep(400);
  const results = await Promise.all([1, 2, 3].map(async n => n * n));
  $("#async-out").textContent = `await completado tras ${Math.round(performance.now() - t0)} ms → cuadrados ${results.join(", ")}`;
})();
$("#btn-fetch").addEventListener("click", async () => {
  $("#fetch-out").textContent = "Descargando…";
  try {
    const r = await fetch("https://example.com");
    const html = await r.text();
    const title = (html.match(/<title>([^<]*)<\/title>/i) || [])[1] || "(sin título)";
    $("#fetch-out").textContent = `HTTP ${r.status} · ${html.length} bytes · título: ${title}`;
  } catch (e) {
    $("#fetch-out").textContent = "Error de red: " + e.message;
  }
});

const passed = runTests();
$("#status").textContent = `JavaKit activo: ES2023 (clases, destructuring, async/await, regex, Map/Set), DOM dinámico, eventos y temporizadores.`;
$("#code-log").textContent = JSON.stringify({ motor: "JavaKit", pruebas: passed, userAgent: navigator.userAgent.slice(0, 40) + "…" }, null, 2);
</script>
"##;


/// Image downloads/decodes running at once per tab (each on its own kernel thread).
pub const IMAGE_WORKERS: usize = 6;

/// Benchmark build only (`ORBYT_WEB_BENCH=1` at compile time): loads real sites with no UI
/// and logs how long each phase takes, cold and then warm (`[BENCH]` lines).
pub fn web_bench() {
    use alloc::sync::Arc;
    use orbyt_kernel::memory::SpinLock;
    let urls = [
        "https://news.ycombinator.com/",
        "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        "https://www.iana.org/help/example-domains",
        "https://github.com/",
        "https://www.bbc.com/news",
    ];
    let mut canvas = orbyt_gfx::Canvas::new(1280, 800, orbyt_gfx::PixelFormat::Bgrx);
    // position: sticky — a header that must stay on screen and clickable after scrolling.
    {
        let html = "<!doctype html><style>body{margin:0;background:#fff} header{position:sticky;top:0;height:50px;background:#c00} .s{height:3000px}</style><header id=h>H</header><div class=s>x</div>";
        let page = crate::web::Page::new("about:sticky", html, None);
        let _ = page.paint(&mut canvas, orbyt_gfx::Rect::new(0, 0, 1280, 800), 1000.0, false);
        let px = canvas.pixels[10 * 1280 + 10] & 0x00FF_FFFF;
        let hit = page.hit(1280.0, 800.0, 10.0, 10.0, 1000.0);
        let header = page.dom.find_by_id("h");
        orbyt_kernel::serial_println!(
            "[BENCH] sticky: pixel arriba {:06x} ({}), clic -> {:?} (cabecera {:?}) => {}",
            px,
            if px != 0xFFFFFF { "pintada" } else { "vacía" },
            hit,
            header,
            if px != 0xFFFFFF && matches!((hit, header), (Some(n), Some(h)) if page.ancestors(n).contains(&h)) { "OK" } else { "FALLO" }
        );
    }
    let mut grand = 0u64;
    for round in 0..2 {
        let mut round_total = 0u64;
        for url in urls {
            let t0 = timer::uptime_ms();
            let mut page = load_web_direct_ex(url, None, None);
            let t1 = timer::uptime_ms();
            let _ = page.layout(1280.0, 800.0);
            let t2 = timer::uptime_ms();
            let _ = page.paint(&mut canvas, orbyt_gfx::Rect::new(0, 0, 1280, 800), 0.0, false);
            let t3 = timer::uptime_ms();
            // Images the way the browser loads them: IMAGE_WORKERS at a time.
            let mut pending: Vec<(String, Arc<SpinLock<Option<Option<crate::web::Img>>>>)> = Vec::new();
            let mut n_img = 0usize;
            loop {
                while pending.len() < IMAGE_WORKERS {
                    let Some(u) = page.take_image_request() else { break };
                    let r = Arc::new(SpinLock::new(None));
                    let (wr, wu) = (r.clone(), u.clone());
                    if orbyt_kernel::thread::spawn("bench-img", move || {
                        let img = fetch_image_abs(&wu);
                        *wr.lock() = Some(img);
                    })
                    .is_err()
                    {
                        page.finish_image_request(u, None);
                        continue;
                    }
                    pending.push((u, r));
                }
                if pending.is_empty() {
                    break;
                }
                let mut i = 0;
                while i < pending.len() {
                    let done = pending[i].1.lock().take();
                    if let Some(img) = done {
                        let (u, _) = pending.remove(i);
                        n_img += 1;
                        page.finish_image_request(u, img);
                    } else {
                        i += 1;
                    }
                }
                if timer::uptime_ms() - t3 > 60_000 {
                    break;
                }
                orbyt_kernel::thread::yield_now();
            }
            let t4 = timer::uptime_ms();
            let _ = page.layout(1280.0, 800.0);
            let _ = page.paint(&mut canvas, orbyt_gfx::Rect::new(0, 0, 1280, 800), 0.0, false);
            let t5 = timer::uptime_ms();
            round_total += t5 - t0;
            orbyt_kernel::serial_println!(
                "[BENCH] r{} {} | carga {} ms | layout {} ms | pintado {} ms | {} imagenes {} ms | relayout {} ms | TOTAL {} ms",
                round, url, t1 - t0, t2 - t1, t3 - t2, n_img, t4 - t3, t5 - t4, t5 - t0
            );
        }
        orbyt_kernel::serial_println!("[BENCH] ronda {} total {} ms", round, round_total);
        grand += round_total;
    }
    orbyt_kernel::serial_println!("[BENCH] fin, total {} ms", grand);
}
