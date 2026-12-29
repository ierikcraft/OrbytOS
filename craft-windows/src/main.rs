//! Craft para Windows — el estudio de apps de OrbytOS, ahora en el PC.
//!
//! Se instala con `CraftSetup.exe` (ver `installer/`) como una app normal: menú Inicio, barra de tareas y
//! «Aplicaciones instaladas». Levanta un servidor local en 127.0.0.1:8089 y muestra la interfaz en su propia
//! ventana con WebView2 (`mod window`); si faltara WebView2, la abre en Edge en modo app. Los proyectos se guardan en
//! `%USERPROFILE%\CraftOrbytOS\Proyectos` y los paquetes `.orp` en `...\Paquetes`.
//! Esos paquetes se sirven en `http://10.0.2.2:8089/orp/<id>.orp`, la dirección con la
//! que la máquina virtual de OrbytOS ve al PC, así que se instalan desde Dolphin.
//! La IA es RionAI (o tu propia clave de OpenAI, Grok o Anthropic: ver `ai.rs`).
//!
//! OrbytAccount: «Iniciar sesión» abre `account.erikhub.com/?from=craftforwindows&state=…` en el navegador; al
//! aceptar vuelve a `http://127.0.0.1:8089/auth?name&id&email&rtk`, y Craft canjea ese token firmado de un solo
//! uso (`/api/apps?action=exchange`) por un token de app. Con él publica en Dolphin Store (mismo perfil de
//! desarrollador que en OrbytOS) y firma apps con KeySign.
//!
//! Seguridad del servidor local: la interfaz recibe un token aleatorio de esta sesión (`X-Craft-Token`) y toda
//! la API lo exige, junto con `Host: 127.0.0.1`, para que ninguna web abierta en el navegador pueda usarla.

#![windows_subsystem = "windows"]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// 8089 (the OrbytOS VM and the OrbytAccount callback expect it). CRAFT_PORT changes it, only for testing a
/// build next to an installed Craft that is already running.
fn port() -> u16 {
    static P: OnceLock<u16> = OnceLock::new();
    *P.get_or_init(|| std::env::var("CRAFT_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(8089))
}
const UI_HTML: &str = include_str!("ui.html");
const BRIDGE: &str = "127.0.0.1:8088";
const ACCOUNT_HOST: &str = "https://account.erikhub.com";
const ACCOUNT_APP: &str = "craftforwindows";

const STARTER_MAIN: &str = r#"// Mi primera app de OrbytOS hecha en Craft para Windows
state count = 0
state nombre = ""
state nota = SaveKit.get("nota", "")

fn sumar(n) {
    count += n
}

ui {
    vstack(8) {
        title("Hola desde Windows")
        muted("Hecha con Craft para Windows")
        card("Contador ({count})") {
            progress(math.clamp(count * 10, 0, 100))
            hstack(6) {
                button("+1", "primary") { sumar(1) }
                button("Reset", "danger") { count = 0 }
            }
        }
        card("Saludo") {
            input(nombre, "Tu nombre")
            if len(nombre) > 0 {
                badge("Hola, {nombre}", "green")
            }
        }
        card("Nota privada") {
            textarea(nota, "Escribe algo...", 70)
            button("Guardar", "primary") {
                SaveKit.set("nota", nota)
                toast("Guardado")
            }
        }
    }
}
"#;

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn projects_dir() -> PathBuf {
    home().join("CraftOrbytOS").join("Proyectos")
}

fn packages_dir() -> PathBuf {
    home().join("CraftOrbytOS").join("Paquetes")
}

fn safe_name(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
        .collect();
    let s = s.trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        String::from("MiApp")
    } else {
        s.chars().take(48).collect()
    }
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else if ch == ' ' && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.is_empty() {
        String::from("mi_app")
    } else {
        out
    }
}

/// Relative paths inside a project; rejects anything that could escape it.
fn safe_rel(rel: &str) -> Option<String> {
    let rel = rel.replace('\\', "/");
    if rel.is_empty() || rel.starts_with('/') || rel.contains(':') {
        return None;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return None;
    }
    Some(rel)
}

// ───────────────────────────── .orp format ─────────────────────────────

struct Package {
    meta: BTreeMap<String, String>,
    files: BTreeMap<String, Vec<u8>>,
}

const META_KEYS: [&str; 9] = ["id", "name", "version", "author", "category", "description", "entry", "native", "icon"];

const KS_KEYS: [&str; 7] = ["ks_cert", "ks_account", "ks_issuer", "ks_fp", "ks_hash", "ks_sig", "ks_os"];

fn header_val(v: &str) -> String {
    v.replace(['\n', '\r'], " ")
}

/// Fills defaults and cleans the header values exactly as they will be written, so the KeySign hash computed
/// here is the same one OrbytOS computes after reading the package back.
fn normalize(p: &mut Package) {
    let defaults = [
        ("name", "Mi App"),
        ("version", "1.0.0"),
        ("author", "Developer"),
        ("category", "Utilidades"),
        ("description", "App creada con Craft para Windows"),
        ("entry", "main.orb"),
        ("icon", "assets/icon.png"),
    ];
    let id = sanitize_id(p.meta.get("id").map(|s| s.as_str()).unwrap_or("mi_app"));
    p.meta.insert("id".into(), id);
    for (k, d) in defaults {
        let v = p.meta.get(k).map(|s| header_val(s)).unwrap_or_default();
        p.meta.insert(k.into(), if v.trim().is_empty() { d.to_string() } else { v });
    }
    let native = p.meta.get("native").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    p.meta.insert("native".into(), if native { "true" } else { "false" }.into());
}

fn encode_pkg(p: &Package) -> Vec<u8> {
    let mut p2 = Package { meta: p.meta.clone(), files: BTreeMap::new() };
    normalize(&mut p2);
    let g = |k: &str| p2.meta.get(k).cloned().unwrap_or_default();
    let mut head = format!(
        "ORBPKG1\nid={}\nname={}\nversion={}\nauthor={}\ncategory={}\ndescription={}\nentry={}\nnative={}\nicon={}\n",
        g("id"),
        g("name"),
        g("version"),
        g("author"),
        g("category"),
        g("description"),
        g("entry"),
        g("native"),
        g("icon"),
    );
    for k in KS_KEYS {
        if let Some(v) = p.meta.get(k).map(|v| header_val(v)).filter(|v| !v.is_empty()) {
            head.push_str(&format!("{}={}\n", k, v));
        }
    }
    if p.meta.get("store_only").is_some_and(|v| v == "true") {
        head.push_str("store_only=true\n");
    }
    if let Some(v) = p.meta.get("store_app_id").map(|v| header_val(v)).filter(|v| !v.is_empty()) {
        head.push_str(&format!("store_app_id={}\n", v));
    }
    head.push_str(&format!("FILES={}\n", p.files.len()));
    let mut out = head.into_bytes();
    for (path, bytes) in &p.files {
        out.extend_from_slice(format!("FILE {} {}\n", path, bytes.len()).as_bytes());
        out.extend_from_slice(bytes);
        out.push(b'\n');
    }
    out
}

fn decode_pkg(data: &[u8]) -> Option<Package> {
    if !data.starts_with(b"ORBPKG1\n") {
        return None;
    }
    let mut pos = 8usize;
    let mut meta = BTreeMap::new();
    let mut files = BTreeMap::new();
    let line = |pos: &mut usize| -> Option<String> {
        let rel = data[*pos..].iter().position(|&b| b == b'\n')?;
        let l = String::from_utf8_lossy(&data[*pos..*pos + rel]).trim_end_matches('\r').to_string();
        *pos += rel + 1;
        Some(l)
    };
    while pos < data.len() {
        let l = line(&mut pos)?;
        if let Some(rest) = l.strip_prefix("FILE ") {
            let (path, len) = rest.rsplit_once(' ')?;
            let len: usize = len.parse().ok()?;
            if pos + len > data.len() {
                return None;
            }
            files.insert(path.to_string(), data[pos..pos + len].to_vec());
            pos += len;
            if pos < data.len() && data[pos] == b'\n' {
                pos += 1;
            }
        } else if let Some((k, v)) = l.split_once('=') {
            if k != "FILES" {
                meta.insert(k.to_string(), v.to_string());
            }
        }
    }
    Some(Package { meta, files })
}

// ───────────────────────────── projects ─────────────────────────────

fn read_meta(dir: &Path) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    if let Ok(t) = fs::read_to_string(dir.join("app.meta")) {
        for l in t.lines() {
            if let Some((k, v)) = l.split_once('=') {
                m.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    m
}

fn write_meta(dir: &Path, meta: &BTreeMap<String, String>) -> std::io::Result<()> {
    let mut s = String::new();
    for k in META_KEYS {
        if let Some(v) = meta.get(k) {
            s.push_str(&format!("{}={}\n", k, v.replace('\n', " ")));
        }
    }
    fs::write(dir.join("app.meta"), s)
}

fn collect(dir: &Path, rel: &str, out: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || (rel.is_empty() && name == "app.meta") {
            continue;
        }
        let r = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
        let p = e.path();
        if p.is_dir() {
            collect(&p, &r, out);
        } else if let Ok(b) = fs::read(&p) {
            out.insert(r, b);
        }
    }
}

fn load_project(name: &str) -> Option<Package> {
    let dir = projects_dir().join(safe_name(name));
    if !dir.is_dir() {
        return None;
    }
    let mut files = BTreeMap::new();
    collect(&dir, "", &mut files);
    Some(Package { meta: read_meta(&dir), files })
}

fn create_project(name: &str) -> std::io::Result<String> {
    let clean = safe_name(name);
    let dir = projects_dir().join(&clean);
    if dir.exists() {
        return Ok(clean);
    }
    fs::create_dir_all(dir.join("assets"))?;
    fs::write(dir.join("main.orb"), STARTER_MAIN)?;
    // The icon (256 × 256, smooth) is drawn by the UI the first time the project opens.
    let mut meta = BTreeMap::new();
    meta.insert("id".into(), sanitize_id(&clean));
    meta.insert("name".into(), clean.clone());
    meta.insert("version".into(), "1.0.0".into());
    meta.insert("author".into(), std::env::var("USERNAME").unwrap_or_else(|_| "Developer".into()));
    meta.insert("category".into(), "Utilidades".into());
    meta.insert("description".into(), "App creada con Craft para Windows".into());
    meta.insert("entry".into(), "main.orb".into());
    meta.insert("icon".into(), "assets/icon.png".into());
    write_meta(&dir, &meta)?;
    Ok(clean)
}

fn save_project(name: &str, pkg: &Package) -> std::io::Result<()> {
    let dir = projects_dir().join(safe_name(name));
    fs::create_dir_all(&dir)?;
    // Remove files that were deleted in the editor.
    let mut existing = BTreeMap::new();
    collect(&dir, "", &mut existing);
    for rel in existing.keys() {
        if !pkg.files.contains_key(rel) {
            let _ = fs::remove_file(dir.join(rel));
        }
    }
    for (rel, bytes) in &pkg.files {
        let Some(rel) = safe_rel(rel) else { continue };
        let p = dir.join(&rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(p, bytes)?;
    }
    let mut meta = read_meta(&dir);
    for (k, v) in &pkg.meta {
        meta.insert(k.clone(), v.clone());
    }
    write_meta(&dir, &meta)
}

fn list_projects() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(projects_dir())
        .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    v.sort_by_key(|s| s.to_lowercase());
    v
}

// ───────────────────────────── HTTP ─────────────────────────────

struct Req {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    /// Header names in lowercase.
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'+' {
            out.push(b' ');
        } else if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
            out.push(b'%');
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_req(s: &mut TcpStream) -> Option<Req> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end;
    loop {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            head_end = p + 4;
            break;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut it = first.split_whitespace();
    let method = it.next()?.to_string();
    let target = it.next()?.to_string();
    let mut clen = 0usize;
    let mut headers = BTreeMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if k == "content-length" {
                clen = v.trim().parse().unwrap_or(0);
            }
            headers.insert(k, v.trim().to_string());
        }
    }
    if clen > 64 * 1024 * 1024 {
        return None;
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < clen {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(clen);
    let (path, q) = target.split_once('?').unwrap_or((&target, ""));
    let mut query = BTreeMap::new();
    for kv in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        query.insert(pct_decode(k), pct_decode(v));
    }
    Some(Req { method, path: pct_decode(path), query, headers, body })
}

fn respond(s: &mut TcpStream, status: u16, ctype: &str, body: &[u8]) {
    respond_with(s, status, ctype, &[], body);
}

fn respond_with(s: &mut TcpStream, status: u16, ctype: &str, extra: &[(&str, String)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n",
        status,
        reason,
        ctype,
        body.len()
    );
    for (k, v) in extra {
        // Header values are ours, but never let one break the response.
        head.push_str(&format!("{}: {}\r\n", k, v.replace(['\r', '\n'], " ")));
    }
    head.push_str("\r\n");
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn text(s: &mut TcpStream, status: u16, t: &str) {
    respond(s, status, "text/plain; charset=utf-8", t.as_bytes());
}

// ───────────────────────────── RionAI (vinculación + API directa) ─────────────────────────────
//
// Vincular: Craft pide un código a rionai.xyz ("ghost-device-start", app=craft), abre
// https://www.rionai.xyz/craft?code=XXXX-XXXX en el navegador y pregunta cada pocos segundos
// ("ghost-device-poll"). Al pulsar Aceptar en la web, rionai.xyz devuelve UNA vez una clave rion_…
// que se guarda en %USERPROFILE%\CraftOrbytOS\.rionai_key. Con ella Craft llama a la API de RionAI
// directamente (HTTPS con el curl.exe de Windows), sin necesitar el puente de OrbytOS.

const RION_SITE: &str = "https://www.rionai.xyz";
const RION_MODEL: &str = "rionbolt-a8";
const RION_CRAFT_SYSTEM: &str = include_str!("rion_craft_prompt.txt");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// device_code of the link in progress (secret: never leaves this process).
static LINK_DEVICE_CODE: Mutex<Option<String>> = Mutex::new(None);

fn rion_key_path() -> PathBuf {
    home().join("CraftOrbytOS").join(".rionai_key")
}

fn valid_key(k: &str) -> bool {
    k.starts_with("rion_") && (37..=69).contains(&k.len()) && k[5..].chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Craft's own key; falls back to the host key the OrbytOS bridge uses (~/.rionai_key).
fn rion_key() -> Option<String> {
    for p in [rion_key_path(), home().join(".rionai_key")] {
        if let Ok(t) = fs::read_to_string(p) {
            let t = t.trim().to_string();
            if valid_key(&t) {
                return Some(t);
            }
        }
    }
    None
}

/// "linked" (Craft's own key), "host" (only the OrbytOS host key) or "unlinked".
fn rion_status() -> &'static str {
    let own = fs::read_to_string(rion_key_path()).map(|t| valid_key(t.trim())).unwrap_or(false);
    if own {
        "linked"
    } else if rion_key().is_some() {
        "host"
    } else {
        "unlinked"
    }
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Minimal JSON lookup: value of the first `"field"` (string, number or bool) in `json`.
fn json_field(json: &str, field: &str) -> Option<String> {
    let pat = format!("\"{}\"", field);
    let mut from = 0;
    while let Some(i) = json[from..].find(&pat) {
        let mut rest = json[from + i + pat.len()..].trim_start();
        from += i + pat.len();
        let Some(r) = rest.strip_prefix(':') else { continue };
        rest = r.trim_start();
        if let Some(r) = rest.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = r.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => return Some(out),
                    '\\' => match chars.next()? {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' | 'f' => {}
                        'u' => {
                            let h: String = chars.by_ref().take(4).collect();
                            let mut cp = u32::from_str_radix(&h, 16).ok()?;
                            if (0xD800..0xDC00).contains(&cp) {
                                let rest2: String = chars.clone().take(6).collect();
                                if let Some(lo) = rest2.strip_prefix("\\u").and_then(|x| u32::from_str_radix(x, 16).ok()) {
                                    for _ in 0..6 {
                                        chars.next();
                                    }
                                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF);
                                }
                            }
                            out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                        }
                        o => out.push(o),
                    },
                    c => out.push(c),
                }
            }
            return None;
        }
        let end = rest.find(|c: char| c == ',' || c == '}' || c == ']').unwrap_or(rest.len());
        return Some(rest[..end].trim().to_string());
    }
    None
}

fn curl_exe() -> PathBuf {
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let p = sys.join("System32").join("curl.exe");
    if p.exists() {
        p
    } else {
        PathBuf::from("curl.exe")
    }
}

/// HTTPS POST of a JSON body with the Windows curl. Returns (HTTP status, body).
fn https_post_json(url: &str, body: &str, bearer: Option<&str>, timeout_s: u32) -> Result<(u16, String), String> {
    https_request("POST", url, Some(body.as_bytes()), bearer, timeout_s)
}

static CURL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Any HTTPS request with the Windows curl. A bearer token goes in a temporary curl config file (only
/// readable by this user), never on the command line. Returns (HTTP status, body).
fn https_request(method: &str, url: &str, body: Option<&[u8]>, bearer: Option<&str>, timeout_s: u32) -> Result<(u16, String), String> {
    let headers: Vec<String> = bearer.map(|k| format!("Authorization: Bearer {}", k)).into_iter().collect();
    https_send(method, url, body, &headers, timeout_s)
}

/// Like https_request, with any secret headers (API keys) passed through the temporary curl config file.
fn https_send(method: &str, url: &str, body: Option<&[u8]>, secret_headers: &[String], timeout_s: u32) -> Result<(u16, String), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = Command::new(curl_exe());
    cmd.args(["-s", "-S", "--max-time", &timeout_s.to_string(), "-X", method])
        .args(["-H", "Accept: application/json", "-H", "User-Agent: CraftOrbytOS/1.0"])
        .args(["-w", "\n%{http_code}"]);
    if body.is_some() {
        cmd.args(["-H", "Content-Type: application/json", "--data-binary", "@-"]);
    }
    let mut cfg_path = None;
    if !secret_headers.is_empty() {
        let n = CURL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = home().join("CraftOrbytOS").join(format!(".curl_{}_{}.cfg", std::process::id(), n));
        let cfg: String = secret_headers
            .iter()
            .map(|h| format!("header = \"{}\"\n", h.replace('\\', "\\\\").replace('"', "\\\"")))
            .collect();
        let _ = fs::create_dir_all(home().join("CraftOrbytOS"));
        fs::write(&p, cfg).map_err(|e| e.to_string())?;
        cmd.arg("-K").arg(&p);
        cfg_path = Some(p);
    }
    let host = url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or(url).to_string();
    cmd.arg(url)
        .stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let result = (|| {
        let mut child = cmd.spawn().map_err(|e| format!("No se pudo ejecutar curl.exe ({})", e))?;
        if let Some(b) = body {
            child.stdin.take().ok_or("curl sin stdin")?.write_all(b).map_err(|e| e.to_string())?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let txt = String::from_utf8_lossy(&out.stdout).to_string();
        let (resp, code) = txt.rsplit_once('\n').unwrap_or(("", txt.as_str()));
        let status: u16 = code.trim().parse().unwrap_or(0);
        if status == 0 {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("No se pudo conectar con {}. {}", host, err));
        }
        Ok((status, resp.to_string()))
    })();
    if let Some(p) = cfg_path {
        let _ = fs::remove_file(p);
    }
    result
}

fn open_in_browser(url: &str) {
    use std::os::windows::process::CommandExt;
    let _ = Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// Starts linking: asks for a code and opens rionai.xyz/craft?code=… in the default browser.
fn rion_link_start() -> Result<String, String> {
    let device = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC con Windows".into());
    let body = format!(
        "{{\"action\":\"ghost-device-start\",\"app\":\"craft\",\"device_name\":{}}}",
        json_escape(&device.chars().take(40).collect::<String>())
    );
    let (status, resp) = https_post_json(&format!("{}/api/auth", RION_SITE), &body, None, 20)?;
    let code = json_field(&resp, "user_code").unwrap_or_default();
    let dc = json_field(&resp, "device_code").unwrap_or_default();
    if status != 200 || code.is_empty() || dc.is_empty() {
        return Err(json_field(&resp, "error").unwrap_or_else(|| format!("rionai.xyz respondió HTTP {}", status)));
    }
    *LINK_DEVICE_CODE.lock().unwrap() = Some(dc);
    open_in_browser(&format!("{}/craft?code={}", RION_SITE, code));
    Ok(code)
}

/// One poll step: "pendiente", "aprobado", "rechazado", "caducado" or "none".
fn rion_link_poll() -> Result<String, String> {
    let Some(dc) = LINK_DEVICE_CODE.lock().unwrap().clone() else { return Ok("none".into()) };
    let body = format!("{{\"action\":\"ghost-device-poll\",\"device_code\":{}}}", json_escape(&dc));
    let (status, resp) = https_post_json(&format!("{}/api/auth", RION_SITE), &body, None, 20)?;
    let estado = json_field(&resp, "estado").unwrap_or_else(|| if status == 200 { "pendiente".into() } else { "error".into() });
    match estado.as_str() {
        "aprobado" => {
            *LINK_DEVICE_CODE.lock().unwrap() = None;
            let key = json_field(&resp, "api_key").unwrap_or_default();
            if !valid_key(&key) {
                return Err("rionai.xyz no devolvió una clave de API.".into());
            }
            let _ = fs::create_dir_all(home().join("CraftOrbytOS"));
            fs::write(rion_key_path(), &key).map_err(|e| e.to_string())?;
            Ok(estado)
        }
        "pendiente" => Ok(estado),
        "error" => Err(json_field(&resp, "error").unwrap_or_else(|| format!("HTTP {}", status))),
        _ => {
            *LINK_DEVICE_CODE.lock().unwrap() = None;
            Ok(estado)
        }
    }
}

/// Asks RionAI directly (with Craft's linked key) for OrbytScript code.
fn ask_rion_direct(key: &str, body: &[u8]) -> Result<String, String> {
    let req = String::from_utf8_lossy(body).to_string();
    let prompt = json_field(&req, "prompt").unwrap_or_default();
    let code = json_field(&req, "code").unwrap_or_default();
    let user_msg = if code.trim().is_empty() {
        prompt.trim().to_string()
    } else {
        let code: String = code.trim().chars().take(4500).collect();
        format!(
            "Petición del usuario: {}\n\nCódigo actual en main.orb (úsalos como contexto si pide modificarlo):\n```orb\n{}\n```",
            prompt.trim(),
            code
        )
    };
    let payload = format!(
        "{{\"model\":{},\"prompt\":{},\"history\":[],\"system\":{},\"max_tokens\":1400,\"stream\":false}}",
        json_escape(RION_MODEL),
        json_escape(&user_msg),
        json_escape(RION_CRAFT_SYSTEM)
    );
    let (status, resp) = https_post_json(&format!("{}/api/v1/rion", RION_SITE), &payload, Some(key), 60)?;
    if status == 401 || status == 403 {
        return Err("RionAI rechazó la clave (¿la revocaste?). Vuelve a vincular RionAI.".into());
    }
    match json_field(&resp, "reply") {
        Some(r) if status == 200 => Ok(r.trim().to_string()),
        _ => Err(format!("RionAI: {}", json_field(&resp, "message").unwrap_or_else(|| format!("HTTP {}", status)))),
    }
}

fn ask_rion(body: &[u8]) -> Result<String, String> {
    match rion_key() {
        Some(k) => ask_rion_direct(&k, body),
        None => ask_rion_bridge(body),
    }
}

/// Fallback without a linked key: forwards the prompt to the OrbytOS host bridge.
fn ask_rion_bridge(body: &[u8]) -> Result<String, String> {
    let mut c = TcpStream::connect_timeout(&BRIDGE.parse().unwrap(), Duration::from_millis(1500))
        .map_err(|_| String::from("NO_LINK: Vincula RionAI con el botón «Vincular RionAI» para usarlo en Craft."))?;
    c.set_read_timeout(Some(Duration::from_secs(90))).ok();
    let head = format!(
        "POST /rion/craft HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        BRIDGE,
        body.len()
    );
    c.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    c.write_all(body).map_err(|e| e.to_string())?;
    let mut resp = Vec::new();
    c.read_to_end(&mut resp).map_err(|e| e.to_string())?;
    let p = resp.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Respuesta vacía de RionAI")?;
    let status_line = String::from_utf8_lossy(&resp[..p]).lines().next().unwrap_or("").to_string();
    let txt = String::from_utf8_lossy(&resp[p + 4..]).to_string();
    if status_line.contains(" 200") {
        Ok(txt)
    } else if txt.contains("NO_KEY") {
        Err(String::from("NO_LINK: Vincula RionAI con el botón «Vincular RionAI» para usarlo en Craft."))
    } else {
        Err(txt)
    }
}

// ───────────────────────────── crypto (SHA-256, HMAC, azar del sistema) ─────────────────────────────

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
        0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
        0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(alg: *mut std::ffi::c_void, buf: *mut u8, len: u32, flags: u32) -> i32;
}

/// Cryptographically secure random bytes from Windows (BCRYPT_USE_SYSTEM_PREFERRED_RNG).
fn random_bytes(buf: &mut [u8]) -> bool {
    unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, 2) == 0 }
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if !random_bytes(&mut b) {
        // Never expected on Windows; fall back to a hash of time + pid so the program still starts.
        let seed = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
        b = sha256(seed.as_bytes())[..n.min(32)].to_vec();
    }
    hex(&b)
}

fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{:02X}", b));
        }
    }
    o
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Random token of this run of Craft: the UI gets it inside its HTML and sends it back on every API call.
fn session_token() -> &'static str {
    static T: OnceLock<String> = OnceLock::new();
    T.get_or_init(|| random_hex(24))
}

// ───────────────────────────── OrbytAccount ─────────────────────────────

#[derive(Clone)]
struct Account {
    token: String,
    id: String,
    name: String,
    email: String,
    exp: u64,
}

/// `state` of the sign-in in progress (secret: only this process and the signed token know it).
static LOGIN_STATE: Mutex<Option<(String, u64)>> = Mutex::new(None);

fn account_path() -> PathBuf {
    home().join("CraftOrbytOS").join(".orbytaccount")
}

fn load_account() -> Option<Account> {
    let t = fs::read_to_string(account_path()).ok()?;
    let mut m = BTreeMap::new();
    for l in t.lines() {
        if let Some((k, v)) = l.split_once('=') {
            m.insert(k.to_string(), v.to_string());
        }
    }
    let a = Account {
        token: m.get("token").cloned().unwrap_or_default(),
        id: m.get("id").cloned().unwrap_or_default(),
        name: m.get("name").cloned().unwrap_or_default(),
        email: m.get("email").cloned().unwrap_or_default(),
        exp: m.get("exp").and_then(|v| v.parse().ok()).unwrap_or(0),
    };
    if a.token.is_empty() || a.id.is_empty() || (a.exp != 0 && now_ms() > a.exp) {
        return None;
    }
    Some(a)
}

fn save_account(a: &Account) -> std::io::Result<()> {
    let _ = fs::create_dir_all(home().join("CraftOrbytOS"));
    let line = |v: &str| v.replace(['\r', '\n'], " ");
    fs::write(
        account_path(),
        format!("token={}\nid={}\nname={}\nemail={}\nexp={}\n", line(&a.token), line(&a.id), line(&a.name), line(&a.email), a.exp),
    )
}

/// Opens account.erikhub.com/?from=craftforwindows in the browser.
fn account_login_start() {
    let state = random_hex(24);
    *LOGIN_STATE.lock().unwrap() = Some((state.clone(), now_ms() + 15 * 60 * 1000));
    open_in_browser(&format!("{}/?from={}&state={}", ACCOUNT_HOST, ACCOUNT_APP, state));
}

/// `/auth?name&id&email&rtk`: exchanges the signed one-time token for an app token.
fn account_callback(q: &BTreeMap<String, String>) -> Result<Account, String> {
    if q.contains_key("error") {
        *LOGIN_STATE.lock().unwrap() = None;
        return Err("Has cancelado el inicio de sesión.".into());
    }
    let Some((state, exp)) = LOGIN_STATE.lock().unwrap().take() else {
        return Err("Este inicio de sesión no lo empezó Craft. Pulsa «Iniciar sesión» en Craft y vuelve a intentarlo.".into());
    };
    if now_ms() > exp {
        return Err("El inicio de sesión ha caducado. Vuelve a intentarlo desde Craft.".into());
    }
    let rtk = q.get("rtk").cloned().unwrap_or_default();
    if rtk.is_empty() {
        return Err("OrbytAccount no devolvió un inicio de sesión firmado (falta ?rtk). Hay que actualizar account.erikhub.com con la app «craftforwindows».".into());
    }
    let body = format!("{{\"app\":{},\"rtk\":{},\"state\":{}}}", json_escape(ACCOUNT_APP), json_escape(&rtk), json_escape(&state));
    let (status, resp) = https_post_json(&format!("{}/api/apps?action=exchange", ACCOUNT_HOST), &body, None, 20)?;
    let token = json_field(&resp, "token").unwrap_or_default();
    if status != 200 || token.is_empty() {
        return Err(json_field(&resp, "error").unwrap_or_else(|| format!("OrbytAccount respondió HTTP {}", status)));
    }
    let pick = |k: &str, alt: &str| json_field(&resp, k).filter(|v| !v.is_empty()).or_else(|| q.get(alt).cloned()).unwrap_or_default();
    let acc = Account {
        token,
        id: pick("ID", "id"),
        name: pick("Nombre", "name"),
        email: pick("Mail", "email").to_lowercase(),
        exp: json_field(&resp, "expiresIn").and_then(|v| v.parse::<u64>().ok()).map(|ms| now_ms() + ms).unwrap_or(0),
    };
    if acc.id.is_empty() {
        return Err("OrbytAccount no devolvió el identificador de la cuenta.".into());
    }
    save_account(&acc).map_err(|e| e.to_string())?;
    Ok(acc)
}

fn auth_page(ok: bool, msg: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html lang="es"><head><meta charset="utf-8"><title>Craft para Windows</title><meta name="color-scheme" content="light dark">
<style>body{{margin:0;min-height:100vh;display:grid;place-items:center;font:15px -apple-system,"Segoe UI",system-ui,sans-serif;background:Canvas;color:CanvasText}}
.c{{max-width:420px;text-align:center;padding:32px}}.i{{width:64px;height:64px;border-radius:18px;margin:0 auto 16px;display:grid;place-items:center;color:#fff;font-size:30px;background:{}}}
p{{opacity:.7}}</style></head><body><div class="c"><div class="i">{}</div><h2>{}</h2><p>{}</p></div></body></html>"#,
        if ok { "linear-gradient(160deg,#22c55e,#16a34a)" } else { "linear-gradient(160deg,#f87171,#dc2626)" },
        if ok { "✓" } else { "!" },
        if ok { "Sesión iniciada en Craft" } else { "No se pudo iniciar sesión" },
        msg.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    )
}

// ───────────────────────────── Dolphin Store (PocketBase vía account.erikhub.com) ─────────────────────────────

/// Forwards a Dolphin Store call to the account.erikhub.com gateway with this PC's OrbytAccount token.
fn store_proxy(method: &str, path: &str, body: &[u8]) -> Result<(u16, String), String> {
    let method = method.to_ascii_uppercase();
    if !["GET", "POST", "PATCH", "DELETE"].contains(&method.as_str()) {
        return Err("Método no permitido".into());
    }
    if !path.starts_with("/api/collections/store_") {
        return Err("Ruta no permitida".into());
    }
    let acc = load_account();
    if method != "GET" && acc.is_none() {
        return Ok((401, "{\"message\":\"Inicia sesión con tu OrbytAccount en Craft.\"}".into()));
    }
    let url = format!("{}/api/apps?action=pb&path={}", ACCOUNT_HOST, url_encode(path));
    let body = if body.is_empty() || method == "GET" || method == "DELETE" { None } else { Some(body) };
    let (status, resp) = https_request(&method, &url, body, acc.as_ref().map(|a| a.token.as_str()), 120)?;
    if status == 401 && acc.is_some() {
        // The app token expired or was revoked: sign out so the UI asks again.
        let _ = fs::remove_file(account_path());
    }
    Ok((status, resp))
}

// ───────────────────────────── KeySign (firma de apps) ─────────────────────────────
//
// Mismo esquema que OrbytOS (crates/orbyt-ui/src/keysign.rs): hash canónico del paquete y firma
// HMAC-SHA256 con una clave derivada de la clave de este PC y del id de tu OrbytAccount. El certificado es
// `orbyt-win-<id>` (distinto del de tu OrbytOS, que tiene otra clave de dispositivo) y no lleva huella, así
// OrbytOS comprueba la integridad, que la cuenta no esté bloqueada y si eres Craft Developer.

fn device_key() -> Result<[u8; 32], String> {
    let p = home().join("CraftOrbytOS").join(".keysign_device");
    if let Ok(b) = fs::read(&p) {
        if b.len() == 32 {
            let mut k = [0u8; 32];
            k.copy_from_slice(&b);
            return Ok(k);
        }
    }
    let mut k = [0u8; 32];
    if !random_bytes(&mut k) {
        return Err("No se pudo generar la clave de firma de este PC.".into());
    }
    let _ = fs::create_dir_all(home().join("CraftOrbytOS"));
    fs::write(&p, k).map_err(|e| e.to_string())?;
    Ok(k)
}

fn canonical_hash_hex(p: &Package) -> String {
    let push = |buf: &mut Vec<u8>, d: &[u8]| {
        buf.extend_from_slice(&(d.len() as u32).to_le_bytes());
        buf.extend_from_slice(d);
    };
    let g = |k: &str| p.meta.get(k).cloned().unwrap_or_default();
    let mut buf = Vec::with_capacity(512);
    buf.extend_from_slice(b"ORBPKG1_KS_CANON\n");
    push(&mut buf, sanitize_id(&g("id")).as_bytes());
    for k in ["name", "version", "author", "category", "description", "entry"] {
        push(&mut buf, g(k).as_bytes());
    }
    buf.push(if g("native") == "true" { 1 } else { 0 });
    push(&mut buf, g("icon").as_bytes());
    buf.extend_from_slice(&(p.files.len() as u32).to_le_bytes());
    for (path, bytes) in &p.files {
        push(&mut buf, path.as_bytes());
        push(&mut buf, bytes);
    }
    hex(&sha256(&buf))
}

/// Same rules as KeySign's `scan_package_for_malware` in OrbytOS.
fn scan_malware(p: &Package) -> Option<String> {
    if p.meta.get("native").is_some_and(|v| v == "true") {
        return Some("Binario nativo no oficial".into());
    }
    for (path, bytes) in &p.files {
        if path.ends_with(".png") || path.ends_with(".jpg") || path.ends_with(".webp") {
            continue;
        }
        let Ok(txt) = std::str::from_utf8(bytes) else { continue };
        let low = txt.to_ascii_lowercase();
        if low.contains("orbyt_malware_signature") || low.contains("keysign_malware_test") {
            return Some(format!("Firma de malware detectada en {}", path));
        }
        if low.contains("/.keysign/device.key") || low.contains("/.keysafe") || low.contains("erikaccount_session") {
            return Some(format!("Intento de robo de credenciales en {}", path));
        }
        if low.contains("rm -rf /") || low.contains("wipe_state") {
            return Some(format!("Modificación destructiva del sistema en {}", path));
        }
    }
    None
}

fn cert_id_for(account_id: &str) -> String {
    let mut out = String::new();
    for ch in account_id.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        }
        if out.len() >= 48 {
            break;
        }
    }
    format!("orbyt-win-{}", out.trim_matches(['_', '-']))
}

/// Signs `p` (already normalized) with KeySign. Returns the certificate id.
fn keysign_sign(p: &mut Package, acc: &Account) -> Result<String, String> {
    for k in KS_KEYS {
        p.meta.remove(k);
    }
    if let Some(reason) = scan_malware(p) {
        return Err(format!("KeySign ha bloqueado la firma: {}", reason));
    }
    // Respect a KeySign ban of the account (best effort: offline still signs).
    let cert_id = cert_id_for(&acc.id);
    let url = format!("{}/api/apps?action=keysign-verify&certId={}&userId={}", ACCOUNT_HOST, url_encode(&cert_id), url_encode(&acc.id));
    if let Ok((200, resp)) = https_request("GET", &url, None, None, 12) {
        let blocked = json_field(&resp, "blocked").is_some_and(|v| v == "true") || json_field(&resp, "keysignBlocked").is_some_and(|v| v == "true");
        if blocked {
            return Err(format!(
                "KeySign: tu OrbytAccount está bloqueada ({})",
                json_field(&resp, "blockedReason").filter(|r| !r.is_empty()).unwrap_or_else(|| "malware".into())
            ));
        }
    }
    let dk = device_key()?;
    let secret = hmac_sha256(&dk, format!("ORBYT-KS-ACC-V1:{}", acc.id.trim()).as_bytes());
    let hash = canonical_hash_hex(p);
    let id = sanitize_id(p.meta.get("id").map(|s| s.as_str()).unwrap_or(""));
    let sig = hex(&hmac_sha256(&secret, format!("ORBYT-KS-SIG-V1:{}:{}", id, hash).as_bytes()));
    let who = if acc.name.trim().is_empty() { acc.email.trim() } else { acc.name.trim() };
    p.meta.insert("ks_cert".into(), cert_id.clone());
    p.meta.insert("ks_account".into(), acc.id.clone());
    p.meta.insert("ks_issuer".into(), format!("OrbytAccount ({}) · Craft para Windows", who.replace('|', "/")));
    p.meta.insert("ks_hash".into(), hash);
    p.meta.insert("ks_sig".into(), sig);
    p.meta.insert("ks_os".into(), "OrbytOS".into());
    Ok(cert_id)
}

/// Builds the final `.orp` (optionally for Dolphin Store and/or signed) and writes it to Paquetes.
/// Returns (bytes, path, cert_id, AppCheck note).
fn make_package(mut pkg: Package, sign: bool, store: bool, author: Option<&str>) -> Result<(Vec<u8>, PathBuf, String, String), String> {
    if let Some(a) = author.filter(|a| !a.trim().is_empty()) {
        pkg.meta.insert("author".into(), a.trim().to_string());
    }
    normalize(&mut pkg);
    for k in ["store_only", "store_app_id"] {
        pkg.meta.remove(k);
    }
    for k in KS_KEYS {
        pkg.meta.remove(k);
    }
    let id = pkg.meta.get("id").cloned().unwrap_or_default();
    if store {
        pkg.meta.insert("store_only".into(), "true".into());
        pkg.meta.insert("store_app_id".into(), id.clone());
    }
    let check = scan_malware(&pkg).unwrap_or_default();
    let mut cert = String::new();
    if sign {
        let acc = load_account().ok_or("Inicia sesión con tu OrbytAccount (pestaña Store) para firmar con KeySign.")?;
        cert = keysign_sign(&mut pkg, &acc)?;
    }
    let bytes = encode_pkg(&pkg);
    let _ = fs::create_dir_all(packages_dir());
    let out = packages_dir().join(format!("{}.orp", id));
    fs::write(&out, &bytes).map_err(|e| e.to_string())?;
    Ok((bytes, out, cert, check))
}

fn local_host(req: &Req) -> bool {
    let h = req.headers.get("host").map(|h| h.to_ascii_lowercase()).unwrap_or_default();
    h == format!("127.0.0.1:{}", port()) || h == format!("localhost:{}", port())
}

/// The UI's token, in the `X-Craft-Token` header (or `?t=` for navigator.sendBeacon, which can't set headers).
fn ui_authorized(req: &Req) -> bool {
    let t = req.headers.get("x-craft-token").or_else(|| req.query.get("t")).map(|s| s.as_str()).unwrap_or("");
    let want = session_token();
    t.len() == want.len() && t.bytes().zip(want.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

fn handle(mut s: TcpStream) {
    s.set_read_timeout(Some(Duration::from_secs(60))).ok();
    let Some(req) = read_req(&mut s) else { return };
    let p = req.query.get("p").cloned().unwrap_or_default();

    // Packages are served to the OrbytOS VM (Host: 10.0.2.2:8089), so this route needs no token.
    if req.method == "GET" && req.path.starts_with("/orp/") {
        let file = sanitize_id(req.path.trim_start_matches("/orp/").trim_end_matches(".orp"));
        return match fs::read(packages_dir().join(format!("{}.orp", file))) {
            Ok(b) => respond(&mut s, 200, "application/octet-stream", &b),
            Err(_) => text(&mut s, 404, "Paquete no encontrado"),
        };
    }
    // Everything else only from this PC's own pages (blocks DNS rebinding)…
    if !local_host(&req) {
        return text(&mut s, 403, "Solo desde este PC");
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            let page = UI_HTML.replace("__CRAFT_TOKEN__", session_token());
            return respond_with(&mut s, 200, "text/html; charset=utf-8", &[("Referrer-Policy", "no-referrer".into())], page.as_bytes());
        }
        ("GET", "/auth") => {
            let page = match account_callback(&req.query) {
                Ok(a) => auth_page(true, &format!("Hola, {}. Ya puedes volver a Craft para publicar y firmar tus apps.", if a.name.is_empty() { &a.email } else { &a.name })),
                Err(e) => auth_page(false, &e),
            };
            return respond_with(&mut s, 200, "text/html; charset=utf-8", &[("Referrer-Policy", "no-referrer".into())], page.as_bytes());
        }
        _ => {}
    }
    // …and the API only with this run's token (no other web page can read it).
    if !ui_authorized(&req) {
        return text(&mut s, 403, "Token de Craft no válido");
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/list") => text(&mut s, 200, &list_projects().join("\n")),
        ("GET", "/api/load") => match load_project(&p) {
            Some(pkg) => respond(&mut s, 200, "application/octet-stream", &encode_pkg(&pkg)),
            None => text(&mut s, 404, "Proyecto no encontrado"),
        },
        ("POST", "/api/new") => match create_project(&p) {
            Ok(n) => text(&mut s, 200, &n),
            Err(e) => text(&mut s, 400, &e.to_string()),
        },
        ("POST", "/api/rename") => {
            let to = safe_name(req.query.get("to").map(|s| s.as_str()).unwrap_or(""));
            let (from_dir, to_dir) = (projects_dir().join(safe_name(&p)), projects_dir().join(&to));
            if !from_dir.is_dir() {
                text(&mut s, 404, "Proyecto no encontrado")
            } else if to_dir.exists() {
                text(&mut s, 400, "Ya existe un proyecto con ese nombre")
            } else {
                match fs::rename(&from_dir, &to_dir) {
                    Ok(()) => text(&mut s, 200, &to),
                    Err(e) => text(&mut s, 400, &e.to_string()),
                }
            }
        }
        ("POST", "/api/save") => match decode_pkg(&req.body) {
            Some(pkg) => match save_project(&p, &pkg) {
                Ok(()) => text(&mut s, 200, "ok"),
                Err(e) => text(&mut s, 400, &e.to_string()),
            },
            None => text(&mut s, 400, "Paquete inválido"),
        },
        // Builds the .orp (sign=1: KeySign, store=1: only installable from Dolphin Store).
        ("POST", "/api/package") | ("POST", "/api/build") => {
            let Some(pkg) = decode_pkg(&req.body) else {
                return text(&mut s, 400, "Paquete inválido");
            };
            let _ = save_project(&p, &pkg);
            let flag = |k: &str| req.query.get(k).is_some_and(|v| v == "1");
            match make_package(pkg, flag("sign"), flag("store"), req.query.get("author").map(|s| s.as_str())) {
                Ok((bytes, path, cert, check)) => respond_with(
                    &mut s,
                    200,
                    "application/octet-stream",
                    &[("X-Orp-Path", url_encode(&path.display().to_string())), ("X-Orp-Cert", cert), ("X-Orp-Check", url_encode(&check))],
                    &bytes,
                ),
                Err(e) => text(&mut s, 400, &e),
            }
        }
        ("GET", "/api/account") => match load_account() {
            Some(a) => text(&mut s, 200, &format!("signed\n{}\n{}\n{}\n{}", a.id, a.name, a.email, cert_id_for(&a.id))),
            None => text(&mut s, 200, if LOGIN_STATE.lock().unwrap().is_some() { "pending" } else { "none" }),
        },
        ("POST", "/api/account/login") => {
            account_login_start();
            text(&mut s, 200, "pending")
        }
        ("POST", "/api/account/cancel") => {
            *LOGIN_STATE.lock().unwrap() = None;
            text(&mut s, 200, "none")
        }
        ("POST", "/api/account/logout") => {
            *LOGIN_STATE.lock().unwrap() = None;
            let _ = fs::remove_file(account_path());
            text(&mut s, 200, "none")
        }
        ("POST", "/api/store") => {
            let m = req.query.get("m").cloned().unwrap_or_else(|| "GET".into());
            let path = req.query.get("path").cloned().unwrap_or_default();
            match store_proxy(&m, &path, &req.body) {
                Ok((st, body)) => respond(&mut s, st, "application/json; charset=utf-8", body.as_bytes()),
                Err(e) => respond(&mut s, 502, "application/json; charset=utf-8", format!("{{\"message\":{}}}", json_escape(&e)).as_bytes()),
            }
        }
        ("POST", "/api/rion") => match ask_rion(&req.body) {
            Ok(t) => text(&mut s, 200, &t),
            Err(e) => text(&mut s, 502, &e),
        },
        ("GET", "/api/rion/status") => text(&mut s, 200, rion_status()),
        ("POST", "/api/rion/link") => match rion_link_start() {
            Ok(code) => text(&mut s, 200, &code),
            Err(e) => text(&mut s, 502, &e),
        },
        ("GET", "/api/rion/poll") => match rion_link_poll() {
            Ok(st) => text(&mut s, 200, &st),
            Err(e) => text(&mut s, 502, &e),
        },
        ("GET", "/api/ai/config") => respond(&mut s, 200, "application/json; charset=utf-8", ai::config_json().as_bytes()),
        ("POST", "/api/ai/config") => match ai::set_config(&req.body) {
            Ok(j) => respond(&mut s, 200, "application/json; charset=utf-8", j.as_bytes()),
            Err(e) => text(&mut s, 400, &e),
        },
        ("POST", "/api/ai/key") => match ai::set_key(&req.body) {
            Ok(models) => text(&mut s, 200, &models),
            Err(e) => text(&mut s, 400, &e),
        },
        ("GET", "/api/ai/models") => match ai::models(req.query.get("p").map(|s| s.as_str()).unwrap_or("")) {
            Ok(models) => text(&mut s, 200, &models),
            Err(e) => text(&mut s, 502, &e),
        },
        ("POST", "/api/ai/ask") => match ai::ask(&req.body) {
            Ok(t) => text(&mut s, 200, &t),
            Err(e) => text(&mut s, 502, &e),
        },
        ("POST", "/api/rion/unlink") => {
            *LINK_DEVICE_CODE.lock().unwrap() = None;
            let _ = fs::remove_file(rion_key_path());
            text(&mut s, 200, rion_status())
        }
        ("POST", "/api/reveal") => {
            let dir = if req.query.get("what").map(|s| s.as_str()) == Some("pkg") { packages_dir() } else { projects_dir().join(safe_name(&p)) };
            let _ = fs::create_dir_all(&dir);
            let _ = Command::new("explorer").arg(dir).spawn();
            text(&mut s, 200, "ok");
        }
        ("POST", "/api/open-url") => {
            // Only the store / account pages, never an arbitrary address.
            let url = req.query.get("u").cloned().unwrap_or_default();
            const ALLOWED: [&str; 5] = [
                "https://account.erikhub.com/",
                "https://store.erikhub.com/",
                "https://platform.openai.com/api-keys",
                "https://console.x.ai",
                "https://platform.claude.com/settings/keys",
            ];
            if ALLOWED.iter().any(|a| url == a.trim_end_matches('/') || url.starts_with(a)) {
                open_in_browser(&url);
            }
            text(&mut s, 200, "ok");
        }
        ("POST", "/api/quit") => {
            text(&mut s, 200, "bye");
            std::process::exit(0);
        }
        _ => text(&mut s, 404, "No encontrado"),
    }
}

mod ai;

const APP_TITLE: &str = "Craft para OrbytOS";

/// Datos locales de la app (no los proyectos): la caché de WebView2 y el tamaño de la ventana.
fn local_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(home).join("CraftOrbytOS")
}

/// Sin WebView2 (raro en Windows 10/11): Edge en modo app, o el navegador, como hacía la versión portable.
fn open_browser_window() {
    let url = format!("http://127.0.0.1:{}/", port());
    let edge = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    for e in edge {
        if Path::new(e).exists() {
            let profile = home().join("CraftOrbytOS").join(".ventana");
            if Command::new(e)
                .arg(format!("--app={}", url))
                .arg("--window-size=1320,860")
                .arg(format!("--user-data-dir={}", profile.display()))
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }
    open_in_browser(&url);
}

#[link(name = "user32")]
extern "system" {
    fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn IsIconic(hwnd: isize) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
}

/// Craft ya está abierto: trae su ventana al frente en vez de abrir otra.
fn focus_existing_window() -> bool {
    let title: Vec<u16> = APP_TITLE.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd == 0 {
            return false;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, 9); // SW_RESTORE
        }
        SetForegroundWindow(hwnd);
    }
    true
}

mod window {
    use super::*;
    use std::time::Instant;
    use tao::dpi::{LogicalSize, PhysicalPosition};
    use tao::event::{Event, StartCause, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
    use tao::window::{Icon, Theme, WindowBuilder};
    use wry::{PageLoadEvent, WebContext, WebViewBuilder};

    enum Ev {
        Loaded,
        Close,
    }

    struct Geometry {
        w: f64,
        h: f64,
        x: Option<i32>,
        y: Option<i32>,
        max: bool,
    }

    fn geometry_file() -> PathBuf {
        local_data_dir().join("ventana.txt")
    }

    fn load_geometry() -> Geometry {
        let mut g = Geometry { w: 1320.0, h: 860.0, x: None, y: None, max: false };
        if let Ok(t) = fs::read_to_string(geometry_file()) {
            let f: Vec<&str> = t.split_whitespace().collect();
            if f.len() >= 5 {
                g.w = f[0].parse().unwrap_or(g.w).clamp(900.0, 8000.0);
                g.h = f[1].parse().unwrap_or(g.h).clamp(600.0, 8000.0);
                g.x = f[2].parse().ok();
                g.y = f[3].parse().ok();
                g.max = f[4] == "1";
            }
        }
        g
    }

    fn save_geometry(w: &tao::window::Window) {
        let max = w.is_maximized();
        let size = w.inner_size().to_logical::<f64>(w.scale_factor());
        let pos = w.outer_position().unwrap_or(PhysicalPosition::new(0, 0));
        let _ = fs::create_dir_all(local_data_dir());
        let _ = fs::write(geometry_file(), format!("{} {} {} {} {}", size.width.round(), size.height.round(), pos.x, pos.y, max as u8));
    }

    /// The base address the window may show; anything else opens in the default browser.
    fn is_local(url: &str) -> bool {
        url.starts_with(&format!("http://127.0.0.1:{}/", port())) || url.starts_with("about:") || url.starts_with("data:") || url.starts_with("blob:")
    }

    fn open_outside(url: &str) {
        if url.starts_with("https://") || url.starts_with("http://") {
            open_in_browser(url);
        }
    }

    /// Opens Craft's own window (WebView2) and runs it until it is closed. Err if WebView2 is missing.
    pub fn run() -> Result<(), String> {
        let event_loop = EventLoopBuilder::<Ev>::with_user_event().build();
        let g = load_geometry();
        let icon = Icon::from_resource(1, None).ok();
        let mut wb = WindowBuilder::new()
            .with_title(APP_TITLE)
            .with_inner_size(LogicalSize::new(g.w, g.h))
            .with_min_inner_size(LogicalSize::new(900.0, 600.0))
            .with_maximized(g.max)
            .with_visible(false)
            .with_window_icon(icon.clone())
            .with_taskbar_icon(icon);
        if let (Some(x), Some(y)) = (g.x, g.y) {
            // Only if that point is still on some monitor (a screen may have been unplugged).
            let on_screen = event_loop.available_monitors().any(|m| {
                let (p, s) = (m.position(), m.size());
                x + 40 >= p.x && y >= p.y && x + 40 < p.x + s.width as i32 && y < p.y + s.height as i32 - 40
            });
            if on_screen {
                wb = wb.with_position(PhysicalPosition::new(x, y));
            }
        }
        let window = wb.build(&event_loop).map_err(|e| e.to_string())?;
        let dark = window.theme() == Theme::Dark;
        let bg = if dark { (0x1e, 0x1e, 0x20, 255) } else { (0xf5, 0xf5, 0xf7, 255) };

        let mut ctx = WebContext::new(Some(local_data_dir().join("WebView2")));
        let p_load = event_loop.create_proxy();
        let p_ipc = event_loop.create_proxy();
        let webview = WebViewBuilder::with_web_context(&mut ctx)
            .with_url(format!("http://127.0.0.1:{}/", port()))
            .with_background_color(bg)
            .with_devtools(cfg!(debug_assertions))
            .with_navigation_handler(|url| {
                if is_local(&url) {
                    return true;
                }
                open_outside(&url);
                false
            })
            .with_new_window_req_handler(|url| {
                open_outside(&url);
                false
            })
            .with_on_page_load_handler(move |ev, _| {
                if matches!(ev, PageLoadEvent::Finished) {
                    let _ = p_load.send_event(Ev::Loaded);
                }
            })
            .with_ipc_handler(move |req| {
                if req.body() == "close" {
                    let _ = p_ipc.send_event(Ev::Close);
                }
            })
            .build(&window)
            .map_err(|e| e.to_string())?;

        // Shown after the first paint (no white flash); at most 4 s later in any case.
        let mut show_at = Some(Instant::now() + Duration::from_secs(4));
        let mut close_at: Option<Instant> = None;
        event_loop.run(move |event, _, flow| {
            let _ = (&webview, &ctx);
            *flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(Ev::Loaded) => {
                    if show_at.take().is_some() {
                        window.set_visible(true);
                        window.set_focus();
                    }
                }
                Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                    if close_at.is_none() {
                        save_geometry(&window);
                        // The page saves unsaved changes and answers "close"; give it up to 3 s.
                        let _ = webview.evaluate_script("window.craftBeforeClose ? craftBeforeClose() : window.ipc.postMessage('close')");
                        close_at = Some(Instant::now() + Duration::from_secs(3));
                    }
                }
                Event::UserEvent(Ev::Close) => *flow = ControlFlow::Exit,
                Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                    if close_at.map_or(false, |t| Instant::now() >= t) {
                        *flow = ControlFlow::Exit;
                        return;
                    }
                    if show_at.map_or(false, |t| Instant::now() >= t) {
                        show_at = None;
                        window.set_visible(true);
                    }
                }
                _ => {}
            }
            if *flow != ControlFlow::Exit {
                if let Some(t) = close_at.or(show_at) {
                    *flow = ControlFlow::WaitUntil(t);
                }
            }
        })
    }
}

fn main() {
    let _ = fs::create_dir_all(projects_dir());
    let _ = fs::create_dir_all(packages_dir());
    if list_projects().is_empty() {
        let _ = create_project("MiPrimeraApp");
    }
    let listener = match TcpListener::bind(("127.0.0.1", port())) {
        Ok(l) => l,
        Err(_) => {
            // Already running: bring its window to the front.
            if !focus_existing_window() {
                open_browser_window();
            }
            return;
        }
    };
    let serve = move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || handle(s));
        }
    };
    // CRAFT_NO_WINDOW=1: only the local server (for testing in another browser).
    if std::env::var_os("CRAFT_NO_WINDOW").is_some() {
        serve();
        return;
    }
    std::thread::spawn(serve);
    if window::run().is_err() {
        // No WebView2 runtime: fall back to Edge / the browser and keep serving.
        open_browser_window();
        loop {
            std::thread::park();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_hmac_vectors() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(&[b'a'; 1000])), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
        // RFC 4231, test case 2
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn signed_package_round_trips() {
        let mut meta = BTreeMap::new();
        meta.insert("id".to_string(), "Mi App!".to_string());
        meta.insert("name".to_string(), "Mi\nApp".to_string());
        let mut files = BTreeMap::new();
        files.insert("main.orb".to_string(), b"ui { title(\"hola\") }".to_vec());
        let mut p = Package { meta, files };
        normalize(&mut p);
        let hash = canonical_hash_hex(&p);
        p.meta.insert("ks_hash".into(), hash.clone());
        p.meta.insert("ks_cert".into(), cert_id_for("ABC123"));
        p.meta.insert("store_only".into(), "true".into());
        let bytes = encode_pkg(&p);
        let back = decode_pkg(&bytes).unwrap();
        assert_eq!(back.meta.get("id").unwrap(), "mi_app");
        assert_eq!(back.meta.get("name").unwrap(), "Mi App");
        assert_eq!(back.meta.get("store_only").unwrap(), "true");
        assert_eq!(back.meta.get("ks_cert").unwrap(), "orbyt-win-abc123");
        assert_eq!(canonical_hash_hex(&back), hash);
    }
}
