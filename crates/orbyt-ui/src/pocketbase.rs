//! Cliente REST compartido para el catálogo de Dolphin Store, Craft y Messages (`no_std` + `alloc`).
//!
//! Usado por:
//! - **Dolphin Store**: catálogo comunitario (`store_apps`), reseñas (`store_reviews`) y
//!   perfiles de desarrollador (`store_developers`).
//! - **Craft Studio**: registro de cuenta desarrollador, publicación y actualización de apps.
//! - **Messages**: directorio de OrbytAccount (`orbyt_accounts`), conversaciones (`messages_chats`)
//!   y mensajes/adjuntos (`messages_items`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use orbyt_kernel::{net, rtc, timer};

use crate::account;
use crate::json::{self, Json};
use crate::prefs;

const USER_AGENT: &str = "OrbytOS/1.0";
const SESSION_COOKIE: &str = "erikaccount_session";
const TIMEOUT_MS: u64 = 12_000;
pub const BG_TIMEOUT_MS: u64 = 6_000;
const MAX_RESP_BYTES: usize = 8 * 1024 * 1024;

static PB_BACKOFF_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

pub fn in_backoff() -> bool {
    let until = PB_BACKOFF_UNTIL_MS.load(Ordering::Acquire);
    until != 0 && timer::uptime_ms() < until
}

pub fn note_network_failure(backoff_ms: u64) {
    PB_BACKOFF_UNTIL_MS.store(timer::uptime_ms().saturating_add(backoff_ms), Ordering::Release);
}

pub fn reset_backoff() {
    PB_BACKOFF_UNTIL_MS.store(0, Ordering::Release);
}

pub const COL_ACCOUNTS: &str = "orbyt_accounts";
pub const COL_DEVELOPERS: &str = "store_developers";
pub const COL_APPS: &str = "store_apps";
pub const COL_REVIEWS: &str = "store_reviews";
pub const COL_CHATS: &str = "messages_chats";
pub const COL_MESSAGES: &str = "messages_items";
pub const COL_DROP_PRESENCE: &str = "drop_presence";
pub const COL_DROP_TRANSFERS: &str = "drop_transfers";
pub const COL_DROP_CHUNKS: &str = "drop_chunks";

#[derive(Clone, Debug, Default)]
pub struct OrbytDirectoryUser {
    pub record_id: String,
    pub account_id: String,
    pub email: String,
    pub name: String,
}

pub fn base_url() -> String {
    let raw = prefs::pocketbase_url();
    let mut u = raw.trim().trim_end_matches('/');
    if let Some(rest) = u.strip_suffix("/_") {
        u = rest.trim_end_matches('/');
    }
    String::from(u)
}

pub fn check_network() -> Result<(), String> {
    if !prefs::is_network_allowed() {
        return Err(String::from("La red está desactivada (Wi-Fi apagado o modo avión)."));
    }
    if !net::is_ready() {
        return Err(String::from("La interfaz de red no está lista todavía."));
    }
    Ok(())
}

pub fn now_label() -> String {
    let p = prefs::snapshot();
    let d = crate::i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
    format!("{:02}/{:02}/{} {:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute)
}

pub fn now_hhmm() -> String {
    let p = prefs::snapshot();
    let d = crate::i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
    format!("{:02}:{:02}", d.hour % 24, d.minute % 60)
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::new();
    json::push_str(&mut out, s);
    out
}

/// Builds a JSON object from `(key, already_encoded_json_value)` pairs.
pub fn json_obj_raw(fields: &[(&str, String)]) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json::push_str(&mut out, k);
        out.push(':');
        out.push_str(v);
    }
    out.push('}');
    out
}

pub fn pb_filter_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("\\'");
        } else if ch == '\\' {
            out.push_str("\\\\");
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

/// Encodes arbitrary bytes into standard Base64 (RFC 4648).
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0usize;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    match data.len() - i {
        1 => {
            let n = (data[i] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

pub fn base64_decode(s: &str) -> Vec<u8> {
    crate::javakit::base64_decode(s)
}

fn is_gateway_url(base: &str) -> bool {
    base.contains("action=pb") || base.ends_with("/api/pb")
}

fn build_request_url(base: &str, path_and_query: &str) -> String {
    if is_gateway_url(base) {
        let sep = if base.contains('?') { '&' } else { '?' };
        format!("{}{}path={}", base, sep, net::url_encode(path_and_query))
    } else {
        format!("{}{}", base, path_and_query)
    }
}

fn pb_error_msg(status: u16, body: &[u8]) -> String {
    if let Ok(txt) = core::str::from_utf8(body) {
        if let Some(j) = json::parse(txt) {
            if let Some(m) = j.str_of("message").or_else(|| j.str_of("error")) {
                if !m.is_empty() {
                    return format!("Error ({}): {}", status, m);
                }
            }
        }
    }
    if status == 0 {
        String::from("Sin respuesta del servidor")
    } else {
        format!("Error HTTP {} del servidor", status)
    }
}

fn request_json(method: &str, path_and_query: &str, body: Option<&str>) -> Result<Json, String> {
    request_json_timeout(method, path_and_query, body, TIMEOUT_MS)
}

fn send_http_pb(
    method: &str,
    base: &str,
    path_and_query: &str,
    body: Option<&str>,
    timeout_ms: u64,
    include_session: bool,
) -> Result<net::HttpResponse, String> {
    let url = build_request_url(base, path_and_query);
    let mut headers = format!("User-Agent: {}\r\nAccept: application/json\r\n", USER_AGENT);
    if include_session {
        let (token, _, _) = prefs::account_data();
        if !token.is_empty() {
            headers.push_str(&format!("Cookie: {}={}\r\n", SESSION_COOKIE, token));
        }
    }
    if body.is_some() {
        headers.push_str("Content-Type: application/json\r\n");
    }
    net::http_request(
        method,
        &url,
        &headers,
        body.map(|b| b.as_bytes()),
        timeout_ms,
        MAX_RESP_BYTES,
    )
    .map_err(|e| format!("No se pudo conectar con el servidor: {}", e))
}

fn request_json_timeout(
    method: &str,
    path_and_query: &str,
    body: Option<&str>,
    timeout_ms: u64,
) -> Result<Json, String> {
    check_network()?;
    let base = base_url();
    let gw = is_gateway_url(&base);
    let include_session = gw || base.contains("erikhub.com");
    let resp = send_http_pb(method, &base, path_and_query, body, timeout_ms, include_session)?;

    if resp.status_code >= 400 {
        return Err(pb_error_msg(resp.status_code, &resp.body));
    }
    reset_backoff();
    if resp.body.is_empty() {
        return Ok(Json::Null);
    }
    let text = core::str::from_utf8(&resp.body)
        .map_err(|_| String::from("Respuesta del servidor no válida"))?;
    json::parse(text).ok_or_else(|| String::from("Respuesta del servidor no válida"))
}

pub fn health_check() -> Result<(), String> {
    let j = request_json("GET", "/api/health", None)?;
    let code = j.text_of("code");
    if code == "200" || j.str_of("message").is_some() {
        Ok(())
    } else {
        Err(String::from("El servidor respondió de forma inesperada"))
    }
}

pub fn list_records(
    collection: &str,
    filter: Option<&str>,
    sort: Option<&str>,
    per_page: usize,
) -> Result<Vec<Json>, String> {
    list_records_timeout(collection, filter, sort, per_page, TIMEOUT_MS)
}

pub fn list_records_timeout(
    collection: &str,
    filter: Option<&str>,
    sort: Option<&str>,
    per_page: usize,
    timeout_ms: u64,
) -> Result<Vec<Json>, String> {
    let mut qs = format!("perPage={}", per_page.clamp(1, 200));
    if let Some(f) = filter.filter(|s| !s.trim().is_empty()) {
        qs.push_str("&filter=");
        qs.push_str(&net::url_encode(f));
    }
    if let Some(s) = sort.filter(|s| !s.trim().is_empty()) {
        qs.push_str("&sort=");
        qs.push_str(&net::url_encode(s));
    }
    let path = format!("/api/collections/{}/records?{}", collection, qs);
    let j = request_json_timeout("GET", &path, None, timeout_ms)?;
    Ok(j.get("items").map(|a| a.as_array().to_vec()).unwrap_or_default())
}

/// Like `list_records_timeout`, with a page number and an optional `fields` list (so big
/// text fields such as base64 payloads are not downloaded when only metadata is needed).
pub fn list_records_ex(
    collection: &str,
    filter: Option<&str>,
    sort: Option<&str>,
    per_page: usize,
    page: usize,
    fields: Option<&str>,
    timeout_ms: u64,
) -> Result<Vec<Json>, String> {
    let mut qs = format!("perPage={}&page={}&skipTotal=1", per_page.clamp(1, 200), page.max(1));
    if let Some(f) = filter.filter(|s| !s.trim().is_empty()) {
        qs.push_str("&filter=");
        qs.push_str(&net::url_encode(f));
    }
    if let Some(s) = sort.filter(|s| !s.trim().is_empty()) {
        qs.push_str("&sort=");
        qs.push_str(&net::url_encode(s));
    }
    if let Some(f) = fields.filter(|s| !s.trim().is_empty()) {
        qs.push_str("&fields=");
        qs.push_str(&net::url_encode(f));
    }
    let path = format!("/api/collections/{}/records?{}", collection, qs);
    let j = request_json_timeout("GET", &path, None, timeout_ms)?;
    Ok(j.get("items").map(|a| a.as_array().to_vec()).unwrap_or_default())
}

pub fn get_record(collection: &str, id: &str) -> Result<Json, String> {
    let path = format!("/api/collections/{}/records/{}", collection, id);
    request_json("GET", &path, None)
}

pub fn create_record(collection: &str, json_body: &str) -> Result<Json, String> {
    let path = format!("/api/collections/{}/records", collection);
    request_json("POST", &path, Some(json_body))
}

pub fn update_record(collection: &str, id: &str, json_body: &str) -> Result<Json, String> {
    let path = format!("/api/collections/{}/records/{}", collection, id);
    request_json("PATCH", &path, Some(json_body))
}

pub fn delete_record(collection: &str, id: &str) -> Result<(), String> {
    let path = format!("/api/collections/{}/records/{}", collection, id);
    let _ = request_json("DELETE", &path, None)?;
    Ok(())
}

// ───────────────────────────── Directorio OrbytAccount ─────────────────────────────

fn parse_directory_user(j: &Json) -> OrbytDirectoryUser {
    OrbytDirectoryUser {
        record_id: j.text_of("id"),
        account_id: j.text_of("account_id"),
        email: j.text_of("email").trim().to_ascii_lowercase(),
        name: j.text_of("name"),
    }
}

/// Registra o actualiza la OrbytAccount actual en el directorio de cuentas
/// para que otros usuarios puedan localizarla por correo desde Messages.
pub fn sync_current_account() -> Result<OrbytDirectoryUser, String> {
    if !account::signed_in() {
        return Err(String::from("Inicia sesión con tu OrbytAccount primero."));
    }
    let prof = account::profile()
        .ok_or_else(|| String::from("Perfil de OrbytAccount no disponible."))?;
    let email = prof.email.trim().to_ascii_lowercase();
    if email.is_empty() {
        return Err(String::from("La cuenta OrbytAccount no tiene correo."));
    }
    let display_name = if prof.name.trim().is_empty() {
        prof.first_name()
    } else {
        prof.name.clone()
    };

    let filter = format!("email='{}'", pb_filter_escape(&email));
    let existing = list_records(COL_ACCOUNTS, Some(&filter), None, 1)?;
    let body = json_obj_raw(&[
        ("account_id", json_escape(&prof.id)),
        ("email", json_escape(&email)),
        ("name", json_escape(&display_name)),
        ("last_seen", json_escape(&now_label())),
    ]);
    let rec = if let Some(first) = existing.first() {
        let rid = first.text_of("id");
        if rid.is_empty() {
            create_record(COL_ACCOUNTS, &body)?
        } else {
            match update_record(COL_ACCOUNTS, &rid, &body) {
                Ok(r) => r,
                Err(_) => create_record(COL_ACCOUNTS, &body)?,
            }
        }
    } else {
        create_record(COL_ACCOUNTS, &body)?
    };
    Ok(parse_directory_user(&rec))
}

/// Comprueba si un correo tiene una OrbytAccount asociada en el directorio.
pub fn lookup_orbyt_account_by_email(email: &str) -> Result<Option<OrbytDirectoryUser>, String> {
    let clean = email.trim().to_ascii_lowercase();
    if clean.is_empty() || !clean.contains('@') {
        return Err(String::from("Introduce un correo electrónico válido."));
    }
    let filter = format!("email='{}'", pb_filter_escape(&clean));
    let items = list_records(COL_ACCOUNTS, Some(&filter), None, 1)?;
    Ok(items.first().map(parse_directory_user))
}
