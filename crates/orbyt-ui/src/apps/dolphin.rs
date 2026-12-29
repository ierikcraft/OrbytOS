use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{
    draw_app_icon_24, draw_finder_icon_18, draw_image_icon_18, draw_orp_icon_18, AppIconKind,
};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs::{self, DirEntry};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{net, persist, timer};

use crate::apps::{AppAction, AppContext};
use crate::i18n;
use crate::orp;
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

pub const DOWNLOADS_DIR: &str = "/Users/orbyt/Downloads";
pub const DOLPHIN_ORP_PATH: &str = "/Applications/dolphin.orp";
pub const LISTS_DIR: &str = "/Users/orbyt/.dolphin";
pub const LISTS_DB_PATH: &str = "/Users/orbyt/.dolphin/lists.db";

const MAX_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;
const MAX_LIST_BYTES: usize = 256 * 1024;
const MAX_LISTS: usize = 64;
const MAX_ENTRIES_PER_LIST: usize = 512;
const ROW_H: i32 = 32;

static DOLPHIN_INSTALLED: AtomicBool = AtomicBool::new(false);

pub fn is_installed() -> bool {
    DOLPHIN_INSTALLED.load(Ordering::Acquire)
}

pub fn set_installed(installed: bool) {
    DOLPHIN_INSTALLED.store(installed, Ordering::Release);
}

/// Packages Dolphin as `/Users/orbyt/Downloads/dolphin.orp` and installs `/Applications/dolphin.orp`,
/// unlocking Dolphin across Escritorio, Launchpad, Spotlight, and `open dolphin`.
/// Returns `(package_path, bytes_written, was_already_installed)`.
pub fn install_desktop_app() -> (&'static str, usize, bool) {
    let already = DOLPHIN_INSTALLED.load(Ordering::Acquire);
    let bytes = orp::build_dolphin_orp_bytes();
    let _ = fs::mkdir(DOWNLOADS_DIR);
    let _ = fs::write_file("/Users/orbyt/Downloads/dolphin.orp", &bytes);
    let _ = orp::install_orp_bytes(&bytes);
    DOLPHIN_INSTALLED.store(true, Ordering::Release);
    persist::mark_dirty();
    (DOLPHIN_ORP_PATH, bytes.len(), already)
}

pub struct DownloadResult {
    pub url: String,
    pub final_url: String,
    pub filename: String,
    pub path: String,
    pub bytes: usize,
    pub status_code: u16,
    pub content_type: String,
    pub elapsed_ms: u64,
}

pub fn strip_wrappers(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        if s.len() >= 2
            && ((s.starts_with('(') && s.ends_with(')'))
                || (s.starts_with('"') && s.ends_with('"'))
                || (s.starts_with('\'') && s.ends_with('\'')))
        {
            s = s[1..s.len() - 1].trim();
        } else {
            break;
        }
    }
    s
}

pub fn normalize_url(raw: &str) -> String {
    let s = strip_wrappers(raw);
    if s.is_empty() {
        return String::new();
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("https://").or_else(|| lower.strip_prefix("https://").map(|_| &s[8..])) {
        return format!("https://{}", rest);
    }
    if let Some(rest) = s.strip_prefix("http://").or_else(|| lower.strip_prefix("http://").map(|_| &s[7..])) {
        return format!("http://{}", rest);
    }
    format!("https://{}", s)
}

/// Validates that the URL contains a non-empty ASCII host before attempting DNS/TCP.
pub(crate) fn validate_url_host(url: &str) -> Result<(), String> {
    let after_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host_port = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(String::from("URL o host invalido"));
    }
    Ok(())
}

fn sanitize_filename(raw: &str) -> String {
    let mut out = String::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                let decoded = ((a << 4) | b) as u8;
                if decoded >= 0x20 && !matches!(decoded, b'/' | b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|') {
                    out.push(decoded as char);
                    i += 3;
                    continue;
                }
            }
        }
        let c = bytes[i] as char;
        if !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push(c);
        }
        i += 1;
    }
    let trimmed = out.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        String::from("descarga")
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn guess_ext(content_type: &str, body: &[u8]) -> &'static str {
    let ct = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if ct.contains("text/html") || ct.contains("xhtml") {
        return ".html";
    }
    if ct.contains("json") {
        return ".json";
    }
    if ct.contains("text/plain") {
        return ".txt";
    }
    if ct.contains("text/css") {
        return ".css";
    }
    if ct.contains("javascript") {
        return ".js";
    }
    if ct.contains("image/png") {
        return ".png";
    }
    if ct.contains("image/jpeg") || ct.contains("image/jpg") {
        return ".jpg";
    }
    if ct.contains("image/gif") {
        return ".gif";
    }
    if ct.contains("image/svg") {
        return ".svg";
    }
    if ct.contains("image/webp") {
        return ".webp";
    }
    if ct.contains("application/pdf") {
        return ".pdf";
    }
    if ct.contains("xml") {
        return ".xml";
    }
    if ct.contains("zip") {
        return ".zip";
    }
    if body.starts_with(b"ORBPKG1\n") {
        return ".orp";
    }
    if body.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ".png";
    }
    if body.starts_with(b"\xff\xd8\xff") {
        return ".jpg";
    }
    if body.starts_with(b"%PDF-") {
        return ".pdf";
    }
    let head = core::str::from_utf8(&body[..body.len().min(64)])
        .unwrap_or("")
        .trim_start()
        .to_ascii_lowercase();
    if head.starts_with("<!doctype html") || head.starts_with("<html") || head.starts_with("<head") {
        return ".html";
    }
    ""
}

pub fn infer_filename(final_url: &str, content_type: &str, body: &[u8]) -> String {
    let (host, path) = match net::parse_url(final_url) {
        Some((_, h, _, p)) => (h, p),
        None => (String::from("descarga"), String::from("/")),
    };
    let clean_path = path.split(['?', '#']).next().unwrap_or("");
    let last_seg = clean_path
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let ext = guess_ext(content_type, body);

    if !last_seg.is_empty() {
        let mut name = sanitize_filename(last_seg);
        if !name.contains('.') && !ext.is_empty() {
            name.push_str(ext);
        }
        return name;
    }

    let base = sanitize_filename(&host);
    let final_ext = if !ext.is_empty() { ext } else { ".bin" };
    format!("{}{}", base, final_ext)
}

pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        let tenths = (bytes * 10) / 1024;
        format!("{}.{} KB", tenths / 10, tenths % 10)
    } else {
        let tenths = (bytes * 10) / (1024 * 1024);
        format!("{}.{} MB", tenths / 10, tenths % 10)
    }
}

pub(crate) fn check_network_ready() -> Result<(), String> {
    if !prefs::is_network_allowed() {
        let lang = prefs::language();
        return Err(String::from(i18n::tr(
            lang,
            "Wi-Fi desactivado o Modo Avión activo (actívalo en Ajustes)",
            "Wi-Fi is off or Airplane Mode is active (enable it in Settings)",
            "Wi-Fi desactivat o Mode avió actiu (activa'l a Configuració)",
        )));
    }
    if !net::is_ready() {
        return Err(String::from("Interfaz de red e1000 no inicializada todavía"));
    }
    Ok(())
}

pub fn download_url(raw_url: &str, custom_name: Option<&str>) -> Result<DownloadResult, String> {
    check_network_ready()?;
    let url = normalize_url(raw_url);
    if url.is_empty() {
        return Err(String::from("Introduce una URL válida (http:// o https://)"));
    }
    validate_url_host(&url)?;

    let t0 = timer::uptime_ms();
    let resp = net::http_get(&url, 20_000, MAX_DOWNLOAD_BYTES)?;
    let elapsed_ms = timer::uptime_ms().saturating_sub(t0);

    if resp.status_code >= 400 {
        return Err(format!("HTTP {} al descargar {}", resp.status_code, resp.final_url));
    }

    let (save_path, filename) = match custom_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) if custom.starts_with('/') || custom.starts_with('~') => {
            let norm = fs::normalize_path("/", custom);
            let leaf = norm.rsplit('/').next().unwrap_or("descarga");
            let clean_leaf = sanitize_filename(leaf);
            (norm, clean_leaf)
        }
        Some(custom) => {
            let clean = sanitize_filename(custom);
            (format!("{}/{}", DOWNLOADS_DIR, clean), clean)
        }
        None => {
            let name = infer_filename(&resp.final_url, &resp.content_type, &resp.body);
            (format!("{}/{}", DOWNLOADS_DIR, name), name)
        }
    };

    let _ = fs::mkdir(DOWNLOADS_DIR);
    fs::write_file(&save_path, &resp.body).map_err(|e| String::from(e))?;

    crate::notifications::push_with_action(
        "dolphin_dl",
        "Dolphin",
        "Descarga completada",
        &format!("{} guardado en Descargas", filename),
        crate::notifications::NotifKind::Success,
        Some(crate::apps::AppId::Explorer),
        Some(String::from(DOWNLOADS_DIR)),
    );

    Ok(DownloadResult {
        url,
        final_url: resp.final_url,
        filename,
        path: save_path,
        bytes: resp.body.len(),
        status_code: resp.status_code,
        content_type: resp.content_type,
        elapsed_ms,
    })
}

pub fn probe_url(raw_url: &str) -> Result<(u16, String, String, usize, u64), String> {
    check_network_ready()?;
    let url = normalize_url(raw_url);
    if url.is_empty() {
        return Err(String::from("Introduce una URL válida"));
    }
    validate_url_host(&url)?;
    let t0 = timer::uptime_ms();
    let resp = net::http_get(&url, 15_000, 256 * 1024)?;
    let elapsed_ms = timer::uptime_ms().saturating_sub(t0);
    Ok((resp.status_code, resp.content_type, resp.final_url, resp.body.len(), elapsed_ms))
}

// ───────────────────────────── Dolphin Lists (.dl) ─────────────────────────────

#[derive(Clone, Debug)]
pub struct DolphinListEntry {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug)]
pub struct DolphinList {
    pub id: String,
    pub source: String,
    pub entries: Vec<DolphinListEntry>,
}

#[derive(Clone, Debug)]
pub struct ResolvedExternalApp {
    pub list_id: String,
    pub list_source: String,
    pub name: String,
    pub url: String,
}

pub struct ApplyListResult {
    pub list: DolphinList,
    pub updated: bool,
}

pub fn is_dl_source(raw: &str) -> bool {
    let clean = strip_wrappers(raw);
    let no_query = clean.split(['?', '#']).next().unwrap_or("");
    let bytes = no_query.as_bytes();
    let len = bytes.len();
    if len <= 3 || !bytes[len - 3..].eq_ignore_ascii_case(b".dl") {
        return false;
    }
    let prev = bytes[len - 4];
    prev != b'/' && prev != b'\\'
}

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .map(|c| if matches!(c, '\r' | '\n' | '\0') { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

fn is_valid_app_name(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > 64 {
        return false;
    }
    name.chars().all(|c| {
        !c.is_control()
            && !matches!(
                c,
                '<' | '>' | '{' | '}' | '[' | ']' | '/' | '\\' | ';' | ',' | '=' | '"' | '\'' | ':'
            )
    })
}

fn validate_entry_url(raw: &str) -> Result<String, String> {
    let mut s = raw.trim();
    if let Some(pos) = s.find(" #").or_else(|| s.find("\t#")) {
        s = s[..pos].trim();
    }
    let url = normalize_url(s);
    if url.is_empty() {
        return Err(String::from("URL vacía"));
    }
    validate_url_host(&url)?;
    let after_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(&url);
    let host_port = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    if !host.contains('.') && !host.eq_ignore_ascii_case("localhost") {
        return Err(String::from("Host inválido en URL"));
    }
    Ok(url)
}

pub fn parse_dolphin_list(text: &str) -> Result<Vec<DolphinListEntry>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let head: String = text
        .trim_start()
        .chars()
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    if head.starts_with("<!doctype")
        || head.starts_with("<html")
        || head.starts_with("<head")
        || head.starts_with("<?xml")
    {
        return Err(String::from(
            "El contenido recibido es HTML/XML, no una lista .dl válida",
        ));
    }

    let mut entries: Vec<DolphinListEntry> = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") || line.starts_with(';') {
            continue;
        }
        let Some((raw_name, raw_url)) = line.split_once(':') else {
            continue;
        };
        let name = raw_name.trim().trim_matches('"').trim_matches('\'').trim();
        if (name.eq_ignore_ascii_case("http") || name.eq_ignore_ascii_case("https"))
            && raw_url.trim_start().starts_with("//")
        {
            continue;
        }
        if !is_valid_app_name(name) {
            continue;
        }
        let Ok(url) = validate_entry_url(raw_url) else {
            continue;
        };
        if let Some(existing) = entries.iter_mut().find(|e| e.name.eq_ignore_ascii_case(name)) {
            existing.url = url;
        } else if entries.len() < MAX_ENTRIES_PER_LIST {
            entries.push(DolphinListEntry {
                name: String::from(name),
                url,
            });
        }
    }

    if entries.is_empty() {
        return Err(String::from(
            "La lista .dl no contiene entradas válidas (formato: nombre_de_la_app: url)",
        ));
    }
    Ok(entries)
}

fn derive_list_id(source: &str) -> String {
    let no_query = source.split(['?', '#']).next().unwrap_or(source);
    let last = no_query
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let stem = if last.len() > 3 && last.as_bytes()[last.len() - 3..].eq_ignore_ascii_case(b".dl") {
        &last[..last.len() - 3]
    } else {
        last
    };

    let sanitize_id_part = |raw: &str| -> String {
        let mut out = String::new();
        for ch in raw.trim().to_ascii_lowercase().chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                out.push(ch);
            } else if ch == ' ' && !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            if out.len() >= 32 {
                break;
            }
        }
        out.trim_matches(['_', '-']).to_string()
    };

    let clean = sanitize_id_part(stem);
    if !clean.is_empty() {
        return clean;
    }
    if let Some((_, host, _, _)) = net::parse_url(source) {
        let host_clean = sanitize_id_part(&host.replace('.', "-"));
        if !host_clean.is_empty() {
            return host_clean;
        }
    }
    String::from("lista")
}

fn unique_list_id(base: &str, existing: &[DolphinList]) -> String {
    if !existing.iter().any(|l| l.id.eq_ignore_ascii_case(base)) {
        return String::from(base);
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{}-{}", base, n);
        if !existing.iter().any(|l| l.id.eq_ignore_ascii_case(&cand)) {
            return cand;
        }
        n += 1;
    }
}

pub fn load_external_lists() -> Vec<DolphinList> {
    let Ok(text) = fs::read_to_string(LISTS_DB_PATH) else {
        return Vec::new();
    };
    let mut lists: Vec<DolphinList> = Vec::new();
    let mut current: Option<DolphinList> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "DOLPHIN_LISTS_V1" {
            continue;
        }
        if line == "[LIST]" {
            current = Some(DolphinList {
                id: String::new(),
                source: String::new(),
                entries: Vec::new(),
            });
            continue;
        }
        if line == "[END]" {
            if let Some(mut list) = current.take() {
                if !list.source.is_empty() && !list.entries.is_empty() {
                    if list.id.is_empty() {
                        list.id = unique_list_id(&derive_list_id(&list.source), &lists);
                    }
                    if lists.len() < MAX_LISTS {
                        lists.push(list);
                    }
                }
            }
            continue;
        }
        let Some(ref mut list) = current else {
            continue;
        };
        if let Some(id) = line.strip_prefix("id=") {
            list.id = sanitize_single_line(id);
        } else if let Some(src) = line.strip_prefix("source=") {
            list.source = sanitize_single_line(src);
        } else if let Some(ent) = line.strip_prefix("entry=") {
            if let Some((raw_name, raw_url)) = ent.split_once(':') {
                let name = sanitize_single_line(raw_name);
                let url = sanitize_single_line(raw_url);
                if is_valid_app_name(&name) && !url.is_empty() && list.entries.len() < MAX_ENTRIES_PER_LIST {
                    list.entries.push(DolphinListEntry { name, url });
                }
            }
        }
    }
    lists
}

fn save_external_lists(lists: &[DolphinList]) -> Result<(), String> {
    let mut out = String::from("DOLPHIN_LISTS_V1\n");
    for list in lists {
        out.push_str("[LIST]\n");
        out.push_str(&format!("id={}\n", sanitize_single_line(&list.id)));
        out.push_str(&format!("source={}\n", sanitize_single_line(&list.source)));
        for e in &list.entries {
            out.push_str(&format!(
                "entry={}: {}\n",
                sanitize_single_line(&e.name),
                sanitize_single_line(&e.url)
            ));
        }
        out.push_str("[END]\n");
    }
    let _ = fs::mkdir(LISTS_DIR);
    fs::write_file(LISTS_DB_PATH, out.as_bytes()).map_err(String::from)?;
    persist::mark_dirty();
    Ok(())
}

fn fetch_dl_text(raw_source: &str, cwd: Option<&str>) -> Result<(String, String), String> {
    let clean = strip_wrappers(raw_source);
    if clean.is_empty() {
        return Err(String::from("Indica la URL o ruta de una lista .dl"));
    }

    let base_cwd = cwd.unwrap_or("/Users/orbyt");
    let explicit_local = clean.starts_with("file://")
        || clean.starts_with('/')
        || clean.starts_with("~/")
        || clean.starts_with("./")
        || clean.starts_with("../");

    if explicit_local {
        let local_part = clean.strip_prefix("file://").unwrap_or(clean);
        let norm = fs::normalize_path(base_cwd, local_part);
        if !is_dl_source(&norm) {
            return Err(String::from(
                "Formato inválido: el archivo de lista debe terminar en .dl (Dolphin List)",
            ));
        }
        let text = fs::read_to_string(&norm).map_err(|e| format!("{}: {}", norm, e))?;
        return Ok((norm, text));
    }

    if !clean.contains("://") {
        let norm = fs::normalize_path(base_cwd, clean);
        if fs::exists(&norm) && !fs::is_dir(&norm) {
            if !is_dl_source(&norm) {
                return Err(String::from(
                    "Formato inválido: el archivo de lista debe terminar en .dl (Dolphin List)",
                ));
            }
            let text = fs::read_to_string(&norm).map_err(|e| format!("{}: {}", norm, e))?;
            return Ok((norm, text));
        }
    }

    let url = normalize_url(clean);
    if url.is_empty() {
        return Err(String::from("Introduce una URL válida para la lista .dl"));
    }
    validate_url_host(&url)?;
    if !is_dl_source(&url) {
        return Err(String::from(
            "Formato inválido: la lista debe ser un archivo .dl (Dolphin List), ej: https://ejemplo.com/apps.dl",
        ));
    }

    check_network_ready()?;
    let resp = net::http_get(&url, 15_000, MAX_LIST_BYTES)?;
    if resp.status_code >= 400 {
        return Err(format!("HTTP {} al descargar {}", resp.status_code, resp.final_url));
    }
    if resp.content_type.to_ascii_lowercase().contains("text/html") {
        return Err(String::from("El servidor devolvió HTML en lugar de una lista .dl"));
    }
    let text = String::from_utf8(resp.body)
        .map_err(|_| String::from("El archivo .dl no es texto UTF-8 válido"))?;
    Ok((url, text))
}

pub fn add_or_update_external_list(raw_source: &str, cwd: Option<&str>) -> Result<ApplyListResult, String> {
    let (canonical_source, text) = fetch_dl_text(raw_source, cwd)?;
    let entries = parse_dolphin_list(&text)?;
    let mut lists = load_external_lists();

    if let Some(existing) = lists
        .iter_mut()
        .find(|l| l.source.eq_ignore_ascii_case(&canonical_source))
    {
        existing.entries = entries;
        let result_list = existing.clone();
        save_external_lists(&lists)?;
        return Ok(ApplyListResult {
            list: result_list,
            updated: true,
        });
    }

    if lists.len() >= MAX_LISTS {
        return Err(format!(
            "Límite de {} listas externas alcanzado; elimina una con 'dolphin - list rm <id>'",
            MAX_LISTS
        ));
    }

    let id = unique_list_id(&derive_list_id(&canonical_source), &lists);
    let new_list = DolphinList {
        id,
        source: canonical_source,
        entries,
    };
    lists.push(new_list.clone());
    save_external_lists(&lists)?;
    Ok(ApplyListResult {
        list: new_list,
        updated: false,
    })
}

fn find_list_index(lists: &[DolphinList], selector: &str) -> Option<usize> {
    let clean = strip_wrappers(selector);
    if clean.is_empty() {
        return None;
    }
    if let Ok(one_based) = clean.parse::<usize>() {
        if one_based >= 1 && one_based <= lists.len() {
            return Some(one_based - 1);
        }
    }
    if let Some(idx) = lists.iter().position(|l| l.id.eq_ignore_ascii_case(clean)) {
        return Some(idx);
    }
    let norm = normalize_url(clean);
    lists.iter().position(|l| {
        l.source.eq_ignore_ascii_case(clean)
            || (!norm.is_empty() && l.source.eq_ignore_ascii_case(&norm))
    })
}

pub fn remove_external_list(selector: &str) -> Result<DolphinList, String> {
    let mut lists = load_external_lists();
    if lists.is_empty() {
        return Err(String::from("No hay ninguna lista externa aplicada"));
    }
    let idx = find_list_index(&lists, selector)
        .ok_or_else(|| format!("Lista '{}' no encontrada (usa 'dolphin - list' para ver IDs)", selector))?;
    let removed = lists.remove(idx);
    save_external_lists(&lists)?;
    Ok(removed)
}

pub fn refresh_external_lists(selector: Option<&str>) -> Result<Vec<(String, Result<usize, String>)>, String> {
    let mut lists = load_external_lists();
    if lists.is_empty() {
        return Err(String::from("No hay ninguna lista externa aplicada"));
    }
    let indices: Vec<usize> = match selector {
        Some(sel) => {
            let idx = find_list_index(&lists, sel)
                .ok_or_else(|| format!("Lista '{}' no encontrada", sel))?;
            alloc::vec![idx]
        }
        None => (0..lists.len()).collect(),
    };

    let mut changed = false;
    let mut results = Vec::with_capacity(indices.len());
    for idx in indices {
        let id = lists[idx].id.clone();
        let src = lists[idx].source.clone();
        match fetch_dl_text(&src, None).and_then(|(_, text)| parse_dolphin_list(&text)) {
            Ok(entries) => {
                let count = entries.len();
                lists[idx].entries = entries;
                changed = true;
                results.push((id, Ok(count)));
            }
            Err(e) => results.push((id, Err(e))),
        }
    }

    if changed {
        save_external_lists(&lists)?;
    }
    Ok(results)
}

pub fn resolve_external_app(query: &str) -> Option<ResolvedExternalApp> {
    let clean = strip_wrappers(query);
    if clean.is_empty() || clean.contains("://") {
        return None;
    }
    let q_lower = clean.to_ascii_lowercase();
    let q_stem = q_lower
        .strip_suffix(".orp")
        .or_else(|| q_lower.strip_suffix(".orbytpackage"))
        .unwrap_or(&q_lower);

    let lists = load_external_lists();
    for list in &lists {
        for entry in &list.entries {
            if entry.name.eq_ignore_ascii_case(clean) {
                return Some(ResolvedExternalApp {
                    list_id: list.id.clone(),
                    list_source: list.source.clone(),
                    name: entry.name.clone(),
                    url: entry.url.clone(),
                });
            }
        }
    }
    for list in &lists {
        for entry in &list.entries {
            let e_lower = entry.name.to_ascii_lowercase();
            let e_stem = e_lower
                .strip_suffix(".orp")
                .or_else(|| e_lower.strip_suffix(".orbytpackage"))
                .unwrap_or(&e_lower);
            if e_stem == q_stem {
                return Some(ResolvedExternalApp {
                    list_id: list.id.clone(),
                    list_source: list.source.clone(),
                    name: entry.name.clone(),
                    url: entry.url.clone(),
                });
            }
        }
    }
    None
}

pub fn is_orp_file_or_magic(filename: &str, path: &str) -> bool {
    orp::is_orp_filename(filename)
        || fs::read_file(path)
            .map(|b| b.starts_with(b"ORBPKG1\n"))
            .unwrap_or(false)
}

/// Botón de la zona de apps: instalar del catálogo oficial o reinstalar una app desinstalada.
#[derive(Clone)]
enum ChipKind {
    /// Ya instalada: solo informa.
    Installed,
    /// No instalada: (id, nombre) para instalarla o recuperarla.
    Install(String, String),
}

struct Chip {
    rect: Rect,
    label: String,
    kind: ChipKind,
}

/// Zona de apps bajo la barra de estado: chips + textos de cabecera de cada fila.
struct ChipArea {
    chips: Vec<Chip>,
    /// (x, y, texto, atenuado)
    labels: Vec<(i32, i32, String, bool)>,
    height: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Idle,
    Ok,
    Err,
}

struct DolphinLayout {
    pad: i32,
    open_dir_btn: Rect,
    card: Rect,
    url_box: Rect,
    dl_btn: Rect,
    name_box: Rect,
    status_bar: Rect,
    refresh_btn: Rect,
    list_box: Rect,
    max_rows: usize,
}

pub struct DolphinApp {
    url_input: String,
    name_input: String,
    focus_field: u8, // 0 = URL, 1 = optional filename
    status_msg: String,
    status_kind: StatusKind,
    files: Vec<DirEntry>,
    scroll: usize,
}

impl DolphinApp {
    pub fn new() -> Self {
        let mut app = Self {
            url_input: String::new(),
            name_input: String::new(),
            focus_field: 0,
            status_msg: String::from("Listo para descargar en /Users/orbyt/Downloads (HTTPS TLS 1.3)"),
            status_kind: StatusKind::Idle,
            files: Vec::new(),
            scroll: 0,
        };
        app.refresh();
        app
    }

    pub fn refresh(&mut self) {
        let entries = fs::list_dir(DOWNLOADS_DIR).unwrap_or_default();
        self.files = entries.into_iter().filter(|e| !e.is_dir).collect();
        if self.scroll >= self.files.len() && !self.files.is_empty() {
            self.scroll = self.files.len().saturating_sub(1);
        } else if self.files.is_empty() {
            self.scroll = 0;
        }
    }

    /// Calcula los chips de "Apps": todas las que se pueden desinstalar, instaladas o no
    /// (con salto de línea si no caben).
    fn chip_area(rect: Rect) -> ChipArea {
        let base = Self::layout(rect, 0);
        let sb = base.status_bar;
        let x0 = sb.x + 92;
        let max_r = sb.right();
        let mut chips = Vec::new();
        let mut labels = Vec::new();
        let mut y = sb.bottom() + 8;

        labels.push((sb.x + 2, y + 4, String::from("Apps:"), false));
        let mut px = x0;
        for (id, name, installed) in crate::uninstall::catalog() {
            let label = if installed { format!("{} (instalada)", name) } else { format!("+ {}", name) };
            let pw = measure_text(&label, FontStyle::Ui12).0 + 16;
            if px + pw > max_r && px > x0 {
                px = x0;
                y += 28;
            }
            let kind = if installed { ChipKind::Installed } else { ChipKind::Install(id, name) };
            chips.push(Chip { rect: Rect::new(px, y, pw, 22), label, kind });
            px += pw + 6;
        }
        let height = y + 22 - (sb.bottom() + 8);
        ChipArea { chips, labels, height }
    }

    fn reinstall_app(&mut self, id: &str, name: &str) {
        match crate::uninstall::reinstall(id) {
            Ok(_) => {
                self.status_kind = StatusKind::Ok;
                self.status_msg = format!("{} instalada: ya está en el Launchpad", name);
            }
            Err(e) => {
                self.status_kind = StatusKind::Err;
                self.status_msg = format!("Error instalando: {}", e);
            }
        }
    }

    fn layout(rect: Rect, chips_h: i32) -> DolphinLayout {
        let pad = 16;
        let iw = (rect.w - pad * 2).max(240);
        let open_dir_btn = Rect::new(rect.right() - pad - 126, rect.y + 14, 126, 28);
        let card = Rect::new(rect.x + pad, rect.y + 52, iw, 88);
        let dl_btn_w = 104;
        let dl_btn = Rect::new(card.right() - 12 - dl_btn_w, card.y + 10, dl_btn_w, 30);
        let url_box = Rect::new(card.x + 12, card.y + 10, (dl_btn.x - (card.x + 12) - 8).max(80), 30);
        let name_x = card.x + 114;
        let name_box = Rect::new(name_x, card.y + 49, (card.right() - 12 - name_x).max(80), 28);
        let status_bar = Rect::new(rect.x + pad, card.bottom() + 10, iw, 28);
        // Zona de chips (instalar / reinstalar apps) entre la barra de estado y la lista.
        let hdr_y = status_bar.bottom() + 8 + chips_h.max(22) + 10;
        let refresh_btn = Rect::new(rect.right() - pad - 82, hdr_y - 3, 82, 22);
        let list_y = hdr_y + 24;
        let list_h = (rect.bottom() - pad - list_y).max(64);
        let list_box = Rect::new(rect.x + pad, list_y, iw, list_h);
        let max_rows = ((list_box.h - 8) / ROW_H).max(1) as usize;
        DolphinLayout {
            pad,
            open_dir_btn,
            card,
            url_box,
            dl_btn,
            name_box,
            status_bar,
            refresh_btn,
            list_box,
            max_rows,
        }
    }

    fn tail_slice_to_fit<'a>(text: &'a str, style: FontStyle, max_w: i32) -> &'a str {
        if measure_text(text, style).0 <= max_w {
            return text;
        }
        for (idx, _) in text.char_indices() {
            let sub = &text[idx..];
            if measure_text(sub, style).0 <= max_w {
                return sub;
            }
        }
        ""
    }

    fn install_official(&mut self, name: &str) {
        if let Some((pkg, bytes)) = orp::build_official_orp(name) {
            let _ = fs::mkdir(DOWNLOADS_DIR);
            let dl_path = format!("{}/{}.orp", DOWNLOADS_DIR, pkg.id);
            let _ = fs::write_file(&dl_path, &bytes);
            match orp::install_orp_bytes(&bytes) {
                Ok((inst_path, _, _)) => {
                    persist::mark_dirty();
                    crate::notifications::push_with_action(
                        "dolphin_dl",
                        "Dolphin",
                        "App instalada",
                        &format!("{} instalada en /Applications", pkg.name),
                        crate::notifications::NotifKind::Success,
                        None,
                        None,
                    );
                    self.status_kind = StatusKind::Ok;
                    self.status_msg = format!(
                        "Instalado {} ({}) en {}",
                        pkg.name,
                        format_size(bytes.len()),
                        inst_path
                    );
                    self.refresh();
                }
                Err(e) => {
                    self.status_kind = StatusKind::Err;
                    self.status_msg = format!("Error instalando .orp: {}", e);
                }
            }
        }
    }

    /// Starts a download as if the user typed `url` and pressed Descargar.
    pub fn start_download(&mut self, url: &str) {
        self.url_input = String::from(url.trim());
        self.name_input.clear();
        let _ = self.trigger_download();
        self.refresh();
    }

    fn install_ks_from_input(&mut self, source: &str) -> AppAction {
        match crate::keysign::install_ks_source(source, Some(DOWNLOADS_DIR)) {
            Ok(res) => {
                let verb = if res.updated { "actualizada" } else { "instalada" };
                self.status_kind = StatusKind::Ok;
                self.status_msg = format!(
                    "KeySign: lista '{}' {} ({} cert, {} programas)",
                    res.list.name,
                    verb,
                    res.list.certs.len(),
                    res.list.programs.len()
                );
                crate::notifications::push_with_action(
                    "keysign_ks",
                    "KeySign",
                    "Certificados .ks instalados",
                    &self.status_msg,
                    crate::notifications::NotifKind::Success,
                    Some(crate::apps::AppId::Settings),
                    None,
                );
                self.name_input.clear();
                self.refresh();
            }
            Err(e) => {
                self.status_kind = StatusKind::Err;
                self.status_msg = format!("KeySign: {}", e);
            }
        }
        AppAction::None
    }

    fn trigger_download(&mut self) -> AppAction {
        let raw_url = self.url_input.trim().to_string();
        if raw_url.is_empty() {
            self.status_kind = StatusKind::Err;
            self.status_msg = String::from("Introduce una URL, app oficial, lista .dl o certificados .ks");
            return AppAction::None;
        }
        if crate::keysign::is_ks_source(&raw_url) {
            return self.install_ks_from_input(&raw_url);
        }
        if orp::build_official_orp(&raw_url).is_some() {
            self.install_official(&raw_url);
            self.name_input.clear();
            return AppAction::None;
        }
        let effective_url = resolve_external_app(&raw_url)
            .map(|e| e.url)
            .unwrap_or_else(|| raw_url.clone());
        let custom = if self.name_input.trim().is_empty() {
            None
        } else {
            Some(self.name_input.trim().to_string())
        };
        match download_url(&effective_url, custom.as_deref()) {
            Ok(res) => {
                self.status_kind = StatusKind::Ok;
                if crate::keysign::is_ks_source(&res.filename) || crate::keysign::is_ks_source(&res.path) {
                    return self.install_ks_from_input(&res.path);
                } else if is_orp_file_or_magic(&res.filename, &res.path) {
                    if let Ok((pkg, ks_status)) = crate::keysign::verify_orp_file_online(&res.path) {
                        if ks_status.is_blocked() {
                            self.status_kind = StatusKind::Err;
                            self.status_msg = format!(
                                "BLOQUEADO por KeySign (Malware): '{}'",
                                pkg.name
                            );
                            self.name_input.clear();
                            self.refresh();
                            return AppAction::OpenOrpFile(res.path);
                        }
                    }
                    match crate::appcheck::inspect_orp_file(&res.path) {
                        Ok((_, report)) if report.verdict == crate::appcheck::Verdict::Trusted => {
                            match orp::install_orp_file(&res.path) {
                                Ok((inst, pkg, _)) => {
                                    persist::mark_dirty();
                                    self.status_msg = format!(
                                        "AppCheck + KeySign ({}) • {} v{} instalado en {}",
                                        report.signature.short_label(),
                                        pkg.name,
                                        pkg.version,
                                        inst
                                    );
                                }
                                Err(e) => {
                                    self.status_kind = StatusKind::Err;
                                    self.status_msg = format!(
                                        "Guardado {} ({}) • Error .orp: {}",
                                        res.filename,
                                        format_size(res.bytes),
                                        e
                                    );
                                }
                            }
                        }
                        Ok((_, report)) => {
                            self.status_kind = StatusKind::Err;
                            self.status_msg = format!(
                                "AppCheck [{}] ({}, riesgo {}/100) — revisión requerida",
                                report.verdict.short_label(),
                                report.signature.short_label(),
                                report.malware_score
                            );
                            self.name_input.clear();
                            self.refresh();
                            return AppAction::OpenOrpFile(res.path);
                        }
                        Err(e) => {
                            self.status_kind = StatusKind::Err;
                            self.status_msg = format!(
                                "Guardado {} ({}) • Error .orp: {}",
                                res.filename,
                                format_size(res.bytes),
                                e
                            );
                        }
                    }
                } else {
                    self.status_msg = format!(
                        "Guardado {} ({}) • HTTP {} • {} ms",
                        res.filename,
                        format_size(res.bytes),
                        res.status_code,
                        res.elapsed_ms
                    );
                }
                self.name_input.clear();
                self.refresh();
            }
            Err(e) => {
                self.status_kind = StatusKind::Err;
                self.status_msg = format!("Error: {}", e);
            }
        }
        AppAction::None
    }

    fn open_file_action(name: &str) -> AppAction {
        let full = format!("{}/{}", DOWNLOADS_DIR, name);
        let lower = name.to_ascii_lowercase();
        if crate::keysign::is_ks_source(&lower) {
            AppAction::OpenKsFile(full)
        } else if orp::is_orp_filename(&lower) {
            AppAction::OpenOrpFile(full)
        } else if orbyt_gfx::image::is_image_filename(&lower) {
            AppAction::OpenImageFile(full)
        } else if crate::apps::pdfer::is_pdf_filename(&lower) {
            AppAction::OpenPdfFile(full)
        } else if crate::zipkit::is_zip_filename(&lower) {
            AppAction::OpenZipFile(full)
        } else if crate::apps::audiox::is_audio_filename(&lower) {
            AppAction::OpenAudioFile(full)
        } else if lower.ends_with(".html") || lower.ends_with(".htm") {
            AppAction::OpenUrl(format!("file://{}", full))
        } else {
            AppAction::OpenNoteFile(full)
        }
    }

    fn render_input_field(
        &self,
        canvas: &mut Canvas,
        box_r: Rect,
        value: &str,
        placeholder: &str,
        focused: bool,
        theme: &Theme,
        ctx: &AppContext,
    ) {
        let fill = if theme.mode == ThemeMode::Dark {
            Color::rgb(26, 28, 35)
        } else {
            Color::rgb(252, 253, 255)
        };
        let border = if focused { theme.accent } else { theme.divider };
        fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 7, fill);
        stroke_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 7, border);

        let text_x = box_r.x + 10;
        let text_y = box_r.y + (box_r.h - 14) / 2;
        let avail_w = (box_r.w - 20).max(20);

        if value.is_empty() {
            draw_text_clipped(canvas, text_x, text_y, avail_w, placeholder, FontStyle::Ui12, theme.text_muted);
            if focused && ctx.cursor_blink_on {
                canvas.fill_rect(text_x, box_r.y + 6, 2, box_r.h - 12, theme.accent);
            }
        } else {
            let shown = Self::tail_slice_to_fit(value, FontStyle::Ui12, avail_w - 4);
            draw_text(canvas, text_x, text_y, shown, FontStyle::Ui12, theme.text_primary);
            if focused && ctx.cursor_blink_on {
                let tw = measure_text(shown, FontStyle::Ui12).0;
                canvas.fill_rect(text_x + tw + 1, box_r.y + 6, 2, box_r.h - 12, theme.accent);
            }
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);
        let area = Self::chip_area(rect);
        let lay = Self::layout(rect, area.height);

        // Header bar
        draw_app_icon_24(canvas, rect.x + lay.pad, rect.y + 16, AppIconKind::Dolphin);
        draw_text(canvas, rect.x + lay.pad + 32, rect.y + 11, "Dolphin", FontStyle::Ui14Bold, theme.text_primary);
        let ks_count = crate::keysign::load_ks_lists().len();
        let sub = if ks_count > 0 {
            format!("/Users/orbyt/Downloads • KeySign: {} listas .ks", ks_count)
        } else {
            String::from("/Users/orbyt/Downloads • .orp / .dl / .ks")
        };
        draw_text_clipped(
            canvas,
            rect.x + lay.pad + 32,
            rect.y + 29,
            (lay.open_dir_btn.x - (rect.x + lay.pad + 40)).max(80),
            &sub,
            FontStyle::Ui12,
            theme.text_muted,
        );

        fill_rounded_rect(
            canvas,
            lay.open_dir_btn.x,
            lay.open_dir_btn.y,
            lay.open_dir_btn.w,
            lay.open_dir_btn.h,
            7,
            theme.surface_elevated,
        );
        stroke_rounded_rect(
            canvas,
            lay.open_dir_btn.x,
            lay.open_dir_btn.y,
            lay.open_dir_btn.w,
            lay.open_dir_btn.h,
            7,
            theme.divider,
        );
        draw_text(
            canvas,
            lay.open_dir_btn.x + 14,
            lay.open_dir_btn.y + 7,
            "Abrir Descargas",
            FontStyle::Ui12,
            theme.text_primary,
        );

        // Download form card
        fill_rounded_rect(canvas, lay.card.x, lay.card.y, lay.card.w, lay.card.h, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, lay.card.x, lay.card.y, lay.card.w, lay.card.h, 10, theme.divider);

        self.render_input_field(
            canvas,
            lay.url_box,
            &self.url_input,
            "URL, app oficial, lista .dl o certificados .ks",
            self.focus_field == 0,
            theme,
            ctx,
        );

        fill_rounded_rect(canvas, lay.dl_btn.x, lay.dl_btn.y, lay.dl_btn.w, lay.dl_btn.h, 7, theme.accent);
        let (dl_w, _) = measure_text("Descargar", FontStyle::Ui14Bold);
        draw_text(
            canvas,
            lay.dl_btn.x + (lay.dl_btn.w - dl_w) / 2,
            lay.dl_btn.y + 6,
            "Descargar",
            FontStyle::Ui14Bold,
            Color::WHITE,
        );

        draw_text(
            canvas,
            lay.card.x + 12,
            lay.name_box.y + 6,
            "Guardar como:",
            FontStyle::Ui12,
            theme.text_secondary,
        );
        self.render_input_field(
            canvas,
            lay.name_box,
            &self.name_input,
            "Automático (nombre según URL)",
            self.focus_field == 1,
            theme,
            ctx,
        );

        // Status banner
        let (st_bg, st_border, st_fg) = match self.status_kind {
            StatusKind::Idle => (theme.surface_elevated, theme.divider, theme.text_secondary),
            StatusKind::Ok => (Color::rgba(34, 197, 94, 34), Color::rgba(34, 197, 94, 110), Color::rgb(74, 222, 128)),
            StatusKind::Err => (Color::rgba(239, 68, 68, 34), Color::rgba(239, 68, 68, 110), Color::rgb(248, 113, 113)),
        };
        fill_rounded_rect(canvas, lay.status_bar.x, lay.status_bar.y, lay.status_bar.w, lay.status_bar.h, 7, st_bg);
        stroke_rounded_rect(
            canvas,
            lay.status_bar.x,
            lay.status_bar.y,
            lay.status_bar.w,
            lay.status_bar.h,
            7,
            st_border,
        );
        draw_text_clipped(
            canvas,
            lay.status_bar.x + 10,
            lay.status_bar.y + 7,
            lay.status_bar.w - 20,
            &self.status_msg,
            FontStyle::Ui12,
            st_fg,
        );

        // Apps: catálogo oficial .orp + apps desinstaladas para reinstalar
        for (lx, ly, text, muted) in &area.labels {
            let col = if *muted { theme.text_muted } else { theme.text_secondary };
            draw_text_clipped(canvas, *lx, *ly, lay.status_bar.right() - *lx, text, FontStyle::Ui12, col);
        }
        for chip in &area.chips {
            let pr = chip.rect;
            let col = match chip.kind {
                ChipKind::Installed => theme.text_muted,
                ChipKind::Install(..) => Color::rgb(74, 222, 128),
            };
            fill_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, 6, theme.surface_elevated);
            stroke_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, 6, col.with_alpha(120));
            draw_text(canvas, pr.x + 8, pr.y + 4, &chip.label, FontStyle::Ui12, col);
        }

        // Downloads list header
        let hdr_title = format!("Descargas ({} archivos)", self.files.len());
        draw_text(canvas, lay.list_box.x + 2, lay.list_box.y - 22, &hdr_title, FontStyle::Ui12, theme.text_secondary);

        fill_rounded_rect(
            canvas,
            lay.refresh_btn.x,
            lay.refresh_btn.y,
            lay.refresh_btn.w,
            lay.refresh_btn.h,
            6,
            theme.surface_elevated,
        );
        stroke_rounded_rect(
            canvas,
            lay.refresh_btn.x,
            lay.refresh_btn.y,
            lay.refresh_btn.w,
            lay.refresh_btn.h,
            6,
            theme.divider,
        );
        draw_text(
            canvas,
            lay.refresh_btn.x + 12,
            lay.refresh_btn.y + 4,
            "Actualizar",
            FontStyle::Ui12,
            theme.text_primary,
        );

        // Downloads list container
        fill_rounded_rect(canvas, lay.list_box.x, lay.list_box.y, lay.list_box.w, lay.list_box.h, 9, theme.surface_elevated);
        stroke_rounded_rect(canvas, lay.list_box.x, lay.list_box.y, lay.list_box.w, lay.list_box.h, 9, theme.divider);

        if self.files.is_empty() {
            let empty = "No hay archivos descargados en /Users/orbyt/Downloads";
            let (ew, _) = measure_text(empty, FontStyle::Ui12);
            draw_text(
                canvas,
                lay.list_box.x + (lay.list_box.w - ew) / 2,
                lay.list_box.y + lay.list_box.h / 2 - 7,
                empty,
                FontStyle::Ui12,
                theme.text_muted,
            );
            return;
        }

        let start = self.scroll.min(self.files.len().saturating_sub(1));
        for row_i in 0..lay.max_rows {
            let idx = start + row_i;
            if idx >= self.files.len() {
                break;
            }
            let ent = &self.files[idx];
            let ry = lay.list_box.y + 4 + row_i as i32 * ROW_H;
            if row_i > 0 {
                canvas.fill_rect(lay.list_box.x + 10, ry, lay.list_box.w - 20, 1, theme.divider);
            }

            let lower = ent.name.to_ascii_lowercase();
            if orp::is_orp_filename(&lower) {
                draw_orp_icon_18(canvas, lay.list_box.x + 10, ry + 7);
            } else if orbyt_gfx::image::is_image_filename(&lower) {
                draw_image_icon_18(canvas, lay.list_box.x + 10, ry + 7);
            } else {
                let is_code = lower.ends_with(".html")
                    || lower.ends_with(".htm")
                    || lower.ends_with(".json")
                    || lower.ends_with(".css")
                    || lower.ends_with(".js")
                    || lower.ends_with(".rs")
                    || lower.ends_with(".orb");
                draw_finder_icon_18(canvas, lay.list_box.x + 10, ry + 7, false, is_code);
            }

            let del_btn = Rect::new(lay.list_box.right() - 64, ry + 5, 54, 22);
            let open_btn = Rect::new(del_btn.x - 58, ry + 5, 52, 22);
            let size_str = format_size(ent.size);
            let (sz_w, _) = measure_text(&size_str, FontStyle::Ui12);
            let name_max_w = (open_btn.x - sz_w - 18 - (lay.list_box.x + 34)).max(40);

            draw_text_clipped(
                canvas,
                lay.list_box.x + 34,
                ry + 8,
                name_max_w,
                &ent.name,
                FontStyle::Ui12,
                theme.text_primary,
            );
            draw_text(
                canvas,
                open_btn.x - sz_w - 10,
                ry + 8,
                &size_str,
                FontStyle::Ui12,
                theme.text_muted,
            );

            let btn_bg = if theme.mode == ThemeMode::Dark {
                Color::rgb(52, 56, 68)
            } else {
                Color::rgb(228, 232, 240)
            };
            fill_rounded_rect(canvas, open_btn.x, open_btn.y, open_btn.w, open_btn.h, 5, btn_bg);
            draw_text(canvas, open_btn.x + 11, open_btn.y + 4, "Abrir", FontStyle::Ui12, theme.text_primary);

            fill_rounded_rect(canvas, del_btn.x, del_btn.y, del_btn.w, del_btn.h, 5, Color::rgba(239, 68, 68, 36));
            draw_text(canvas, del_btn.x + 9, del_btn.y + 4, "Borrar", FontStyle::Ui12, Color::rgb(248, 113, 113));
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let area = Self::chip_area(rect);
        let lay = Self::layout(rect, area.height);

        if lay.open_dir_btn.contains(mx, my) {
            return AppAction::OpenExplorerDir(String::from(DOWNLOADS_DIR));
        }
        if lay.url_box.contains(mx, my) {
            self.focus_field = 0;
            return AppAction::None;
        }
        if lay.name_box.contains(mx, my) {
            self.focus_field = 1;
            return AppAction::None;
        }
        if lay.dl_btn.contains(mx, my) {
            return self.trigger_download();
        }
        if lay.refresh_btn.contains(mx, my) {
            self.refresh();
            return AppAction::None;
        }

        for chip in area.chips {
            if chip.rect.contains(mx, my) {
                match chip.kind {
                    ChipKind::Installed => {
                        self.status_kind = StatusKind::Idle;
                        self.status_msg = String::from("Ya está instalada. Para quitarla, arrastra su icono a la Papelera del Dock");
                    }
                    ChipKind::Install(id, name) => self.reinstall_app(&id, &name),
                }
                return AppAction::None;
            }
        }

        if lay.list_box.contains(mx, my) {
            let start = self.scroll.min(self.files.len().saturating_sub(1));
            for row_i in 0..lay.max_rows {
                let idx = start + row_i;
                if idx >= self.files.len() {
                    break;
                }
                let ry = lay.list_box.y + 4 + row_i as i32 * ROW_H;
                let del_btn = Rect::new(lay.list_box.right() - 64, ry + 5, 54, 22);
                let open_btn = Rect::new(del_btn.x - 58, ry + 5, 52, 22);
                if del_btn.contains(mx, my) {
                    let full = format!("{}/{}", DOWNLOADS_DIR, self.files[idx].name);
                    let _ = fs::remove(&full);
                    self.status_kind = StatusKind::Idle;
                    self.status_msg = format!("Eliminado {}", self.files[idx].name);
                    self.refresh();
                    return AppAction::None;
                }
                if open_btn.contains(mx, my) {
                    let name = self.files[idx].name.clone();
                    if name.eq_ignore_ascii_case("dolphin.orp") {
                        self.status_kind = StatusKind::Ok;
                        self.status_msg = String::from("Dolphin v1.0.0 (.orp) ya está instalado");
                        return AppAction::None;
                    }
                    return Self::open_file_action(&name);
                }
            }
        }

        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }

        match key.code {
            KeyCode::Tab => {
                self.focus_field = 1 - self.focus_field;
            }
            KeyCode::Enter => {
                return self.trigger_download();
            }
            KeyCode::Backspace => {
                if self.focus_field == 0 {
                    self.url_input.pop();
                } else {
                    self.name_input.pop();
                }
            }
            KeyCode::Up => {
                if self.scroll > 0 {
                    self.scroll -= 1;
                }
            }
            KeyCode::Down => {
                if self.scroll + 1 < self.files.len() {
                    self.scroll += 1;
                }
            }
            KeyCode::Char(c) if key.ctrl && matches!(c, 'u' | 'U' | 'a' | 'A') => {
                if self.focus_field == 0 {
                    self.url_input.clear();
                } else {
                    self.name_input.clear();
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                if self.focus_field == 0 {
                    if self.url_input.len() < 240 {
                        self.url_input.push(c);
                    }
                } else if self.name_input.len() < 64 {
                    self.name_input.push(c);
                }
            }
            _ => {}
        }

        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let max_s = self.files.len().saturating_sub(1);
        if delta > 0 {
            self.scroll = (self.scroll + delta as usize).min(max_s);
        } else if delta < 0 {
            self.scroll = self.scroll.saturating_sub((-delta) as usize);
        }
    }
}
