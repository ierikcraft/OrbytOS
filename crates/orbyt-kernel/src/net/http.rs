use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::net::cookies;
use crate::net::proto;
use crate::net::tcp;
use crate::net::tls;

pub struct HttpResponse {
    pub status_code: u16,
    pub content_type: String,
    pub location: String,
    pub final_url: String,
    pub body: Vec<u8>,
    /// Every response header, names in lowercase (`set-cookie` may repeat).
    pub headers: Vec<(String, String)>,
    /// True if at least one redirect was followed.
    pub redirected: bool,
}

impl HttpResponse {
    /// First value of a header (name case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let n = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == n).map(|(_, v)| v.as_str())
    }
}

pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            let hi = (b >> 4) & 0x0F;
            let lo = b & 0x0F;
            out.push(hex_char(hi));
            out.push(hex_char(lo));
        }
    }
    out
}

fn hex_char(n: u8) -> char {
    if n < 10 {
        (b'0' + n) as char
    } else {
        (b'A' + (n - 10)) as char
    }
}

/// Parses `http://` or `https://` URLs into `(is_https, host, port, path)`.
pub fn parse_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = match authority.rfind(':') {
        Some(idx) => {
            let p: u16 = authority[idx + 1..].parse().ok()?;
            (&authority[..idx], p)
        }
        None => (authority, default_port),
    };
    if host.is_empty() {
        return None;
    }
    Some((is_https, String::from(host), port, String::from(path)))
}

fn find_header_end(raw: &[u8]) -> Option<(usize, usize)> {
    if raw.len() >= 4 {
        for i in 0..=raw.len() - 4 {
            if &raw[i..i + 4] == b"\r\n\r\n" {
                return Some((i, i + 4));
            }
        }
    }
    if raw.len() >= 2 {
        for i in 0..=raw.len() - 2 {
            if &raw[i..i + 2] == b"\n\n" {
                return Some((i, i + 2));
            }
        }
    }
    None
}

/// True once `raw` holds a whole HTTP/1.1 response (headers + the full body announced by
/// `Content-Length`, or the terminating chunk of a chunked body). Lets the transport stop
/// reading right away instead of waiting for the server to close the connection, which
/// used to add up to several seconds per resource.
pub(crate) fn response_complete(raw: &[u8]) -> bool {
    let Some((hdr_end, body_start)) = find_header_end(raw) else {
        return false;
    };
    let hdr = core::str::from_utf8(&raw[..hdr_end]).unwrap_or("");
    let mut lines = hdr.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(200);
    if (100..200).contains(&status) {
        // Interim response (100 Continue…): the real one follows.
        return response_complete(&raw[body_start..]);
    }
    if status == 204 || status == 304 {
        return true;
    }
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().ok();
            } else if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let body = &raw[body_start..];
    if chunked {
        return chunked_complete(body);
    }
    match content_length {
        Some(n) => body.len() >= n,
        None => false, // body ends when the server closes the connection
    }
}

/// Walks a chunked body; true when the final zero-size chunk and its CRLF have arrived.
fn chunked_complete(mut b: &[u8]) -> bool {
    loop {
        let Some(nl) = b.windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let size_txt = core::str::from_utf8(&b[..nl]).unwrap_or("");
        let size_txt = size_txt.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_txt, 16) else {
            return false;
        };
        b = &b[nl + 2..];
        if size == 0 {
            // Optional trailers, then an empty line.
            return b.windows(2).any(|w| w == b"\r\n");
        }
        if b.len() < size + 2 {
            return false;
        }
        b = &b[size + 2..];
    }
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut pos = 0usize;
    while pos < raw.len() {
        let line_end = raw[pos..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .map(|p| pos + p);
        let Some(le) = line_end else {
            break;
        };
        let line_str = core::str::from_utf8(&raw[pos..le]).unwrap_or("");
        let hex_part = line_str.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        pos = le + 2;
        if chunk_len == 0 {
            break;
        }
        let end = pos.saturating_add(chunk_len).min(raw.len());
        out.extend_from_slice(&raw[pos..end]);
        pos = end;
        if pos + 2 <= raw.len() && &raw[pos..pos + 2] == b"\r\n" {
            pos += 2;
        }
    }
    if out.is_empty() && !raw.is_empty() {
        raw.to_vec()
    } else {
        out
    }
}

fn user_agent_for(host: &str) -> &'static str {
    let lh = host.to_ascii_lowercase();
    if lh.contains("wikipedia.org") || lh.contains("wikimedia.org") {
        "OrbytOS-Orbit/1.0 (Bare-Metal OS Browser)"
    } else {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36"
    }
}

pub fn http_get(url: &str, timeout_ms: u64, max_bytes: usize) -> Result<HttpResponse, String> {
    http_request("GET", url, "", None, timeout_ms, max_bytes)
}

/// Like [`http_get`], with extra request headers. Each header must end in `\r\n`
/// (for example `"X-Rion-Key: rion_...\r\n"`); values must not contain CR or LF.
pub fn http_get_with_headers(
    url: &str,
    extra_headers: &str,
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<HttpResponse, String> {
    http_request("GET", url, extra_headers, None, timeout_ms, max_bytes)
}

pub fn http_request(
    method: &str,
    url: &str,
    extra_headers: &str,
    body: Option<&[u8]>,
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<HttpResponse, String> {
    http_request_ex(method, url, extra_headers, body, None, timeout_ms, max_bytes)
}

/// Resolves a redirect `Location` against the URL that returned it.
fn resolve_location(base: &str, loc: &str) -> String {
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return String::from(loc);
    }
    let Some((is_https, host, port, path)) = parse_url(base) else { return String::from(loc) };
    let scheme = if is_https { "https" } else { "http" };
    if let Some(rest) = loc.strip_prefix("//") {
        return format!("{}://{}", scheme, rest);
    }
    let def = if is_https { 443 } else { 80 };
    let auth = if port == def { host } else { format!("{}:{}", host, port) };
    if loc.starts_with('/') {
        return format!("{}://{}{}", scheme, auth, loc);
    }
    let path_only = path.split(['?', '#']).next().unwrap_or("/");
    if loc.starts_with('?') {
        return format!("{}://{}{}{}", scheme, auth, path_only, loc);
    }
    let dir = match path_only.rfind('/') {
        Some(i) => &path_only[..=i],
        None => "/",
    };
    // Collapse ./ and ../ segments.
    let joined = format!("{}{}", dir, loc);
    let (p, q) = match joined.find(['?', '#']) {
        Some(i) => (&joined[..i], &joined[i..]),
        None => (joined.as_str(), ""),
    };
    let mut segs: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
        }
    }
    let mut out = segs.join("/");
    if !out.starts_with('/') {
        out.insert(0, '/');
    }
    format!("{}://{}{}{}", scheme, auth, out, q)
}

/// Full HTTP(S) request used by the browser:
/// - sends and stores cookies through the system cookie jar (`net::cookies`), also across redirects;
/// - follows up to 10 redirects (301/302/303 turn a POST into a GET, 307/308 keep method and body);
/// - `referer`: page that made the request → `Referer` header, and `Origin` for non-GET requests;
/// - returns every response header (`headers`) and whether it was redirected.
pub fn http_request_ex(
    method: &str,
    url: &str,
    extra_headers: &str,
    body: Option<&[u8]>,
    referer: Option<&str>,
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<HttpResponse, String> {
    let mut current_url = String::from(url);
    let mut method = String::from(if method.is_empty() { "GET" } else { method });
    let mut body: Option<Vec<u8>> = body.map(|b| b.to_vec());
    let mut extra = String::from(extra_headers);
    let mut redirected = false;
    let caller_cookie = extra_headers.to_ascii_lowercase().contains("cookie:");
    for _redirect in 0..10 {
        let Some((is_https, host, port, path)) = parse_url(&current_url) else {
            return Err(format!("URL no válida: {}", current_url));
        };

        #[cfg(not(target_arch = "wasm32"))]
        let dst_ip = proto::dns_resolve(&host).map_err(|e| String::from(e))?;
        let default_port = if is_https { 443 } else { 80 };
        let host_hdr = if port == default_port {
            host.clone()
        } else {
            format!("{}:{}", host, port)
        };
        let lower_extra = extra.to_ascii_lowercase();
        // The caller may send its own User-Agent (OrbytAccount identifies itself as OrbytOS).
        let ua_hdr = if lower_extra.contains("user-agent:") {
            String::new()
        } else {
            format!("User-Agent: {}\r\n", user_agent_for(&host))
        };

        // Cookies from the jar (plus YouTube's consent cookie so it doesn't show the wall).
        let mut cookie_hdr = String::new();
        if !caller_cookie {
            let mut jar = cookies::header_for(&current_url, true);
            if host.to_ascii_lowercase().ends_with("youtube.com") && !jar.contains("SOCS=") {
                if !jar.is_empty() {
                    jar.push_str("; ");
                }
                jar.push_str("SOCS=CAI");
            }
            if !jar.is_empty() {
                cookie_hdr = format!("Cookie: {}\r\n", jar);
            }
        }
        let mut ref_hdr = String::new();
        if let Some(r) = referer.filter(|r| r.starts_with("http")) {
            let r = r.split('#').next().unwrap_or(r);
            if !lower_extra.contains("referer:") && !(r.starts_with("https://") && !is_https) {
                ref_hdr.push_str(&format!("Referer: {}\r\n", r));
            }
            if !matches!(method.as_str(), "GET" | "HEAD") && !lower_extra.contains("origin:") {
                if let Some(o) = cookies::origin_of(r) {
                    ref_hdr.push_str(&format!("Origin: {}\r\n", o));
                }
            }
        } else if !matches!(method.as_str(), "GET" | "HEAD") && !lower_extra.contains("origin:") {
            if let Some(o) = cookies::origin_of(&current_url) {
                ref_hdr.push_str(&format!("Origin: {}\r\n", o));
            }
        }
        let has_ct = lower_extra.contains("content-type:");
        let body_hdr = match &body {
            Some(b) => {
                if has_ct {
                    format!("Content-Length: {}\r\n", b.len())
                } else {
                    format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len())
                }
            }
            None if matches!(method.as_str(), "POST" | "PUT" | "PATCH") => String::from("Content-Length: 0\r\n"),
            None => String::new(),
        };
        let accept = if lower_extra.contains("accept:") {
            ""
        } else {
            "Accept: text/html,application/xhtml+xml,application/json,*/*;q=0.8\r\n"
        };
        // Reuse HTTPS connections for idempotent requests (a page loads many resources from
        // the same servers); anything that changes state gets its own connection.
        // (HEAD answers carry a Content-Length but no body: close so the read ends.)
        let keep_alive = is_https && method == "GET";
        let hdr_str = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\n{}{}{}{}{}{}Accept-Language: es-ES,es;q=0.9,en;q=0.8\r\nAccept-Encoding: identity\r\nConnection: {}\r\n\r\n",
            method, path, host_hdr, ua_hdr, cookie_hdr, ref_hdr, extra, body_hdr, accept,
            if keep_alive { "keep-alive" } else { "close" }
        );
        let mut req_bytes = hdr_str.into_bytes();
        if let Some(b) = &body {
            req_bytes.extend_from_slice(b);
        }

        let t0 = crate::timer::uptime_ms();
        // OrbytOS Web: the cloud PC's network (the OreoCloud proxy) does DNS, TCP and TLS.
        #[cfg(target_arch = "wasm32")]
        let raw = crate::web::http_raw(is_https, &host, port, &req_bytes, timeout_ms, max_bytes);
        #[cfg(not(target_arch = "wasm32"))]
        let raw = if is_https {
            tls::tls_request_ka(dst_ip, port, &host, &req_bytes, timeout_ms, max_bytes, keep_alive)
        } else {
            tcp::tcp_request(dst_ip, port, &req_bytes, timeout_ms, max_bytes)
        };
        let ms = crate::timer::uptime_ms().saturating_sub(t0);
        let short: String = current_url.chars().take(90).collect();
        match &raw {
            Ok(r) => crate::serial_println!("[NET] {} {} -> {} bytes en {} ms", method, short, r.len(), ms),
            Err(e) => crate::serial_println!("[NET] {} {} -> error '{}' en {} ms", method, short, e, ms),
        }
        let raw = raw.map_err(|e| String::from(e))?;

        let Some((hdr_end, body_start)) = find_header_end(&raw) else {
            return Ok(HttpResponse {
                status_code: 200,
                content_type: String::from("application/octet-stream"),
                location: String::new(),
                final_url: current_url,
                body: raw,
                headers: Vec::new(),
                redirected,
            });
        };

        let hdr_text = core::str::from_utf8(&raw[..hdr_end]).unwrap_or("");
        let mut lines = hdr_text.lines();
        let status_line = lines.next().unwrap_or("HTTP/1.1 200 OK");
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(200);

        let mut content_type = String::new();
        let mut location = String::new();
        let mut chunked = false;
        let mut headers: Vec<(String, String)> = Vec::new();

        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim();
                let vl = v.trim();
                headers.push((kl.to_ascii_lowercase(), String::from(vl)));
                if kl.eq_ignore_ascii_case("content-type") {
                    content_type = String::from(vl);
                } else if kl.eq_ignore_ascii_case("location") {
                    location = String::from(vl);
                } else if kl.eq_ignore_ascii_case("set-cookie") {
                    cookies::store(&current_url, vl, false);
                } else if kl.eq_ignore_ascii_case("transfer-encoding")
                    && vl.to_ascii_lowercase().contains("chunked")
                {
                    chunked = true;
                }
            }
        }

        if matches!(status_code, 301 | 302 | 303 | 307 | 308) && !location.is_empty() {
            let next = resolve_location(&current_url, &location);
            if status_code == 303 || (matches!(status_code, 301 | 302) && method != "GET" && method != "HEAD") {
                method = String::from("GET");
                body = None;
                // Drop body headers from the caller for the GET that follows.
                extra = extra
                    .split("\r\n")
                    .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("content-type:"))
                    .map(|l| format!("{}\r\n", l))
                    .collect();
            }
            current_url = next;
            redirected = true;
            continue;
        }

        let body_raw = &raw[body_start..];
        let body = if chunked {
            decode_chunked(body_raw)
        } else {
            body_raw.to_vec()
        };

        return Ok(HttpResponse {
            status_code,
            content_type,
            location,
            final_url: current_url,
            body,
            headers,
            redirected,
        });
    }

    Err(String::from("Demasiadas redirecciones HTTP/HTTPS"))
}
