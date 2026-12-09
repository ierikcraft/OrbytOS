//! Craft para Windows — el estudio de apps de OrbytOS, ahora en el PC.
//!
//! Un único .exe sin dependencias: levanta un servidor local en 127.0.0.1:8089 y abre la
//! interfaz en una ventana propia (Edge en modo app). Los proyectos se guardan en
//! `%USERPROFILE%\CraftOrbytOS\Proyectos` y los paquetes `.orp` en `...\Paquetes`.
//! Esos paquetes se sirven en `http://10.0.2.2:8089/orp/<id>.orp`, la dirección con la
//! que la máquina virtual de OrbytOS ve al PC, así que se instalan desde Dolphin.
//! La IA es RionAI, a través del puente de OrbytOS (`tools/web_bridge.py`, puerto 8088).

#![windows_subsystem = "windows"]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

const PORT: u16 = 8089;
const UI_HTML: &str = include_str!("ui.html");
const BRIDGE: &str = "127.0.0.1:8088";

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

fn encode_pkg(p: &Package) -> Vec<u8> {
    let g = |k: &str, d: &str| p.meta.get(k).cloned().unwrap_or_else(|| d.to_string()).replace('\n', " ");
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "ORBPKG1\nid={}\nname={}\nversion={}\nauthor={}\ncategory={}\ndescription={}\nentry={}\nnative={}\nicon={}\nFILES={}\n",
            sanitize_id(&g("id", "mi_app")),
            g("name", "Mi App"),
            g("version", "1.0.0"),
            g("author", "Developer"),
            g("category", "Utilidades"),
            g("description", "App creada con Craft para Windows"),
            g("entry", "main.orb"),
            g("native", "false"),
            g("icon", "assets/icon.png"),
            p.files.len()
        )
        .as_bytes(),
    );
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

fn default_icon_png() -> Vec<u8> {
    // 16x16 blue gradient squircle-ish icon with a white star, encoded as a PNG.
    let mut rgba = vec![0u8; 16 * 16 * 4];
    for y in 0..16usize {
        for x in 0..16usize {
            let o = (y * 16 + x) * 4;
            let corner = (x == 0 || x == 15) && (y == 0 || y == 15);
            if corner {
                continue;
            }
            let star = (x == 8 && (4..=11).contains(&y)) || (y == 8 && (4..=11).contains(&x)) || ((x == 6 || x == 10) && (y == 6 || y == 10));
            let c = if star {
                [255, 255, 255, 255]
            } else {
                [((37 * (15 - y) + 14 * y) / 15) as u8, ((99 * (15 - y) + 165 * y) / 15) as u8, ((235 * (15 - y) + 233 * y) / 15) as u8, 255]
            };
            rgba[o..o + 4].copy_from_slice(&c);
        }
    }
    encode_png(16, 16, &rgba)
}

fn create_project(name: &str) -> std::io::Result<String> {
    let clean = safe_name(name);
    let dir = projects_dir().join(&clean);
    if dir.exists() {
        return Ok(clean);
    }
    fs::create_dir_all(dir.join("assets"))?;
    fs::write(dir.join("main.orb"), STARTER_MAIN)?;
    fs::write(dir.join("assets").join("icon.png"), default_icon_png())?;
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

// ───────────────────────────── PNG (stored deflate) ─────────────────────────────

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..h as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * w as usize * 4..(y + 1) * w as usize * 4]);
    }
    let mut z = vec![0x78, 0x01];
    for (i, chunk) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(if last { 1 } else { 0 });
        let n = chunk.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(chunk);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |ty: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = ty.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

// ───────────────────────────── HTTP ─────────────────────────────

struct Req {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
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
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                clen = v.trim().parse().unwrap_or(0);
            }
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
    Some(Req { method, path: pct_decode(path), query, body })
}

fn respond(s: &mut TcpStream, status: u16, ctype: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        reason,
        ctype,
        body.len()
    );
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

/// HTTPS POST of a JSON body with the Windows curl. The key (if any) goes in a temporary curl
/// config file, never on the command line. Returns (HTTP status, body).
fn https_post_json(url: &str, body: &str, bearer: Option<&str>, timeout_s: u32) -> Result<(u16, String), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = Command::new(curl_exe());
    cmd.args(["-s", "-S", "--max-time", &timeout_s.to_string(), "-X", "POST"])
        .args(["-H", "Content-Type: application/json", "-H", "User-Agent: CraftOrbytOS/1.0"])
        .args(["--data-binary", "@-", "-w", "\n%{http_code}"]);
    let mut cfg_path = None;
    if let Some(k) = bearer {
        let p = home().join("CraftOrbytOS").join(format!(".curl_{}.cfg", std::process::id()));
        fs::write(&p, format!("header = \"Authorization: Bearer {}\"\n", k)).map_err(|e| e.to_string())?;
        cmd.arg("-K").arg(&p);
        cfg_path = Some(p);
    }
    cmd.arg(url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(CREATE_NO_WINDOW);
    let result = (|| {
        let mut child = cmd.spawn().map_err(|e| format!("No se pudo ejecutar curl.exe ({})", e))?;
        child.stdin.take().ok_or("curl sin stdin")?.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let txt = String::from_utf8_lossy(&out.stdout).to_string();
        let (resp, code) = txt.rsplit_once('\n').unwrap_or(("", txt.as_str()));
        let status: u16 = code.trim().parse().unwrap_or(0);
        if status == 0 {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("No se pudo conectar con rionai.xyz. {}", err));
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

fn handle(mut s: TcpStream) {
    s.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let Some(req) = read_req(&mut s) else { return };
    let p = req.query.get("p").cloned().unwrap_or_default();
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => respond(&mut s, 200, "text/html; charset=utf-8", UI_HTML.as_bytes()),
        ("GET", "/api/list") => text(&mut s, 200, &list_projects().join("\n")),
        ("GET", "/api/load") => match load_project(&p) {
            Some(pkg) => respond(&mut s, 200, "application/octet-stream", &encode_pkg(&pkg)),
            None => text(&mut s, 404, "Proyecto no encontrado"),
        },
        ("POST", "/api/new") => match create_project(&p) {
            Ok(n) => text(&mut s, 200, &n),
            Err(e) => text(&mut s, 400, &e.to_string()),
        },
        ("POST", "/api/save") => match decode_pkg(&req.body) {
            Some(pkg) => match save_project(&p, &pkg) {
                Ok(()) => text(&mut s, 200, "ok"),
                Err(e) => text(&mut s, 400, &e.to_string()),
            },
            None => text(&mut s, 400, "Paquete inválido"),
        },
        ("POST", "/api/build") => {
            let Some(pkg) = decode_pkg(&req.body) else {
                return text(&mut s, 400, "Paquete inválido");
            };
            let _ = save_project(&p, &pkg);
            let id = sanitize_id(pkg.meta.get("id").map(|s| s.as_str()).unwrap_or("mi_app"));
            let bytes = encode_pkg(&pkg);
            let _ = fs::create_dir_all(packages_dir());
            let out = packages_dir().join(format!("{}.orp", id));
            match fs::write(&out, &bytes) {
                Ok(()) => text(&mut s, 200, &format!("{}\n{}\n{}", id, bytes.len(), out.display())),
                Err(e) => text(&mut s, 400, &e.to_string()),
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
        ("POST", "/api/quit") => {
            text(&mut s, 200, "bye");
            std::process::exit(0);
        }
        ("GET", path) if path.starts_with("/orp/") => {
            let file = sanitize_id(path.trim_start_matches("/orp/").trim_end_matches(".orp"));
            match fs::read(packages_dir().join(format!("{}.orp", file))) {
                Ok(b) => respond(&mut s, 200, "application/octet-stream", &b),
                Err(_) => text(&mut s, 404, "Paquete no encontrado"),
            }
        }
        _ => text(&mut s, 404, "No encontrado"),
    }
}

fn open_window() {
    let url = format!("http://127.0.0.1:{}/", PORT);
    // Edge in app mode looks like a native window (no tabs or address bar).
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
    let _ = Command::new("cmd").args(["/C", "start", "", &url]).spawn();
}

fn main() {
    let _ = fs::create_dir_all(projects_dir());
    let _ = fs::create_dir_all(packages_dir());
    if list_projects().is_empty() {
        let _ = create_project("MiPrimeraApp");
    }
    let listener = match TcpListener::bind(("127.0.0.1", PORT)) {
        Ok(l) => l,
        Err(_) => {
            // Already running: just bring up another window.
            open_window();
            return;
        }
    };
    open_window();
    for s in listener.incoming().flatten() {
        std::thread::spawn(move || handle(s));
    }
}
