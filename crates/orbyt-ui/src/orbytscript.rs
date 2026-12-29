//! OrbytScript (`.orb`) lexer, parser, interpreter, and native reactive UI runtime.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicUsize, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon, draw_passkit_icon, AppIconKind};
use orbyt_gfx::png::{decode_png, encode_png_rgba, resize_rgba_nearest};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{io, memory, net, persist, rtc, timer, usb};

/// Sandboxed filesystem for apps (OrbytScript + JavaKit). Every file access of the app
/// runtime goes through here and is checked by **AppVault** (`crate::appvault`): each app
/// is locked inside its own container, `/System` and the system's hidden data are never
/// reachable, and other apps' data or the user's folders need the user's permission.
mod fs {
    use alloc::string::String;
    use alloc::vec::Vec;
    use crate::appvault::{self, Access};
    pub use orbyt_kernel::fs::{normalize_path, DirEntry};
    use orbyt_kernel::fs as kfs;

    fn guard(path: &str, access: Access) -> Result<(), &'static str> {
        let norm = normalize_path("/", path.trim());
        let low = norm.to_ascii_lowercase();
        if low == "/users/orbyt/.keysafe"
            || low.ends_with("/.keysafe")
            || low == "/users/orbyt/.keychain.vault"
            || low.ends_with("/.keychain.vault")
        {
            return Err(crate::appvault::MSG_SENSITIVE);
        }
        appvault::guard_current(path, access)
    }
    pub fn read_file(p: &str) -> Result<Vec<u8>, &'static str> {
        guard(p, Access::Read)?;
        kfs::read_file(p)
    }
    pub fn read_to_string(p: &str) -> Result<String, &'static str> {
        guard(p, Access::Read)?;
        kfs::read_to_string(p)
    }
    pub fn write_file(p: &str, data: &[u8]) -> Result<(), &'static str> {
        guard(p, Access::Write)?;
        kfs::write_file(p, data)
    }
    pub fn mkdir(p: &str) -> Result<(), &'static str> {
        guard(p, Access::Write)?;
        kfs::mkdir(p)
    }
    pub fn remove(p: &str) -> Result<(), &'static str> {
        guard(p, Access::Write)?;
        kfs::remove(p)
    }
    pub fn exists(p: &str) -> bool {
        guard(p, Access::Stat).is_ok() && kfs::exists(p)
    }
    pub fn is_dir(p: &str) -> bool {
        guard(p, Access::Stat).is_ok() && kfs::is_dir(p)
    }
    /// Lists a folder, hiding whatever the app is not allowed to even see.
    pub fn list_dir(p: &str) -> Result<Vec<DirEntry>, &'static str> {
        guard(p, Access::List)?;
        let base = normalize_path("/", p);
        let mut items = kfs::list_dir(p)?;
        items.retain(|e| {
            let full = if base == "/" { alloc::format!("/{}", e.name) } else { alloc::format!("{}/{}", base, e.name) };
            appvault::visible_to_current(&full)
        });
        Ok(items)
    }
}

use crate::account;
use crate::apps::settings::SettingsTab;
use crate::apps::{audiox, dolphin, AppAction, AppId};
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::javakit::{format_num as js_format_num, js_abs, js_round, JsEngine, JsVal};
use crate::orp::{self, AppInstallModal, InstallModalResult};
use crate::prefs;
use crate::orbytstyle::{self as ost, Align, Ancestor, Computed, ElemCtx, Env, Fill, StyleSheet};
use crate::theme::{Theme, ThemeMode};

const PERM_CONTROL: u8 = 1 << 0;
const PERM_CAMERA: u8 = 1 << 1;
const PERM_MICRO: u8 = 1 << 2;
const PERM_CONSOLE: u8 = 1 << 3;
const PERM_EDIT: u8 = 1 << 4;
const PERM_SAVE_ORP: u8 = 1 << 5;
const PERM_NOTIFY: u8 = 1 << 6;
const PERSIST_PERM_MASK: u8 = PERM_CONTROL | PERM_CAMERA | PERM_MICRO | PERM_CONSOLE | PERM_EDIT | PERM_NOTIFY;
const PERMS_PATH: &str = "/Users/orbyt/.app_perms.txt";
const APPDATA_ROOT: &str = "/Users/orbyt/.appdata";
/// MicroKit uses the sound card's microphone through the kernel's HDA driver.
fn mic_available() -> bool {
    orbyt_kernel::hda::mic_present()
}

/// 16 level bars around the current microphone level (a lively meter, not a spectrum).
fn mic_bars_for(level: i64) -> [i32; 16] {
    let t = (timer::uptime_ms() / 70) as i64;
    let mut bars = [8i32; 16];
    for (i, b) in bars.iter_mut().enumerate() {
        let wob = ((t + i as i64 * 7) % 9 - 4).abs();
        *b = (6 + level * (6 + wob) / 10).clamp(4, 100) as i32;
    }
    bars
}

/// Mono 16-bit PCM → WAV file bytes.
fn wav_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + data_len as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes()); // PCM
    v.extend_from_slice(&1u16.to_le_bytes()); // mono
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

static CAMERA_USERS: AtomicUsize = AtomicUsize::new(0);
static MIC_USERS: AtomicUsize = AtomicUsize::new(0);
static APP_PERMS: SpinLock<BTreeMap<String, u8>> = SpinLock::new(BTreeMap::new());
static PERMS_LOADED: SpinLock<bool> = SpinLock::new(false);

/// Returns true while at least one OrbytScript app holds CameraKit active.
pub fn camera_active() -> bool {
    CAMERA_USERS.load(Ordering::Acquire) > 0
}

/// Returns true while at least one OrbytScript app holds MicroKit active.
pub fn mic_active() -> bool {
    MIC_USERS.load(Ordering::Acquire) > 0
}

fn ensure_perms_loaded() {
    let mut loaded = PERMS_LOADED.lock();
    if *loaded {
        return;
    }
    *loaded = true;
    if let Ok(txt) = orbyt_kernel::fs::read_to_string(PERMS_PATH) {
        let mut g = APP_PERMS.lock();
        for line in txt.lines() {
            if let Some((id, m_s)) = line.split_once('=') {
                if let Ok(mask) = m_s.trim().parse::<u8>() {
                    let clean_id = orp::sanitize_id(id);
                    let cur = g.get(&clean_id).copied().unwrap_or(0);
                    g.insert(clean_id, cur | (mask & PERSIST_PERM_MASK));
                }
            }
        }
    }
}

fn has_perm(app_id: &str, bit: u8) -> bool {
    ensure_perms_loaded();
    let key = orp::sanitize_id(app_id);
    (APP_PERMS.lock().get(&key).copied().unwrap_or(0) & bit) != 0
}

fn grant_perm(app_id: &str, bit: u8) {
    ensure_perms_loaded();
    let key = orp::sanitize_id(app_id);
    let mut g = APP_PERMS.lock();
    let cur = g.get(&key).copied().unwrap_or(0);
    g.insert(key, cur | bit);
    let mut out = String::new();
    for (id, &mask) in g.iter() {
        let pm = mask & PERSIST_PERM_MASK;
        if pm != 0 {
            out.push_str(&format!("{}={}\n", id, pm));
        }
    }
    drop(g);
    let _ = orbyt_kernel::fs::mkdir("/Users/orbyt");
    if orbyt_kernel::fs::write_file(PERMS_PATH, out.as_bytes()).is_ok() {
        persist::mark_dirty();
    }
}

/// Resolución con la que se enciende la webcam para el visor compartido.
pub const CAMERA_PREVIEW_W: u16 = 640;
pub const CAMERA_PREVIEW_H: u16 = 480;

/// Pide la webcam real (driver USB/UVC del kernel) con un contador compartido entre
/// la app Cámara, CameraKit, Terminal y LookIn. La primera petición la enciende.
pub fn camera_acquire() -> Result<(), String> {
    let prev = CAMERA_USERS.fetch_add(1, Ordering::AcqRel);
    if prev == 0 || !usb::camera::is_streaming() {
        if let Err(e) = usb::camera::start(CAMERA_PREVIEW_W, CAMERA_PREVIEW_H) {
            CAMERA_USERS.fetch_sub(1, Ordering::AcqRel);
            return Err(camera_error_text(&e));
        }
    }
    Ok(())
}

/// Suelta la webcam; la última app que la suelta la apaga.
pub fn camera_release() {
    let prev = CAMERA_USERS.fetch_sub(1, Ordering::AcqRel);
    if prev <= 1 {
        CAMERA_USERS.store(0, Ordering::Release);
        usb::camera::stop();
    }
}

/// Mensaje claro para el usuario según el estado del hardware.
pub fn camera_error_text(detail: &str) -> String {
    match usb::camera::status() {
        usb::camera::Status::NoController | usb::camera::Status::NoCamera => String::from(NO_CAMERA_MSG),
        _ => format!("No se pudo encender la cámara: {}", detail),
    }
}

pub const NO_CAMERA_MSG: &str = "No se ha detectado ninguna cámara";

/// Terminal: encender/apagar la webcam compartida. Devuelve si quedó encendida.
pub fn terminal_camera_set(active: bool) -> bool {
    if active {
        camera_acquire().is_ok()
    } else {
        camera_release();
        false
    }
}

/// Manages Terminal-owned MicroKit acquisition/release.
pub fn terminal_micro_set(active: bool) -> bool {
    if active {
        MIC_USERS.fetch_add(1, Ordering::AcqRel);
        mic_available()
    } else {
        let prev = MIC_USERS.fetch_sub(1, Ordering::AcqRel);
        if prev == 0 {
            MIC_USERS.store(0, Ordering::Release);
        }
        false
    }
}

pub enum CamPoll {
    Frame(u32, u32, Vec<u8>),
    /// Encendida, esperando el siguiente frame.
    Warmup,
    /// No hay cámara (o se desconectó).
    Offline,
}

/// Devuelve el siguiente frame de la webcam (RGBA) más nuevo que `*seq`.
pub fn poll_camera_frame(seq: &mut u64) -> CamPoll {
    match usb::camera::frame_after(*seq) {
        Some((s, w, h, rgba)) => {
            *seq = s;
            CamPoll::Frame(w, h, rgba)
        }
        None => {
            if usb::camera::is_streaming() {
                CamPoll::Warmup
            } else {
                CamPoll::Offline
            }
        }
    }
}

/// Microphone level (0..=100) and meter bars, from the HDA driver.
pub fn poll_mic_level_from_bridge() -> Result<(i64, [i32; 16]), ()> {
    if !mic_available() {
        return Err(());
    }
    let lvl = orbyt_kernel::hda::mic_level() as i64;
    Ok((lvl, mic_bars_for(lvl)))
}

/// Hace una foto con la webcam real y la guarda como PNG en `dest`.
/// Devuelve `(ruta, bytes, true)`; error claro si no hay cámara.
pub fn capture_camera_png_to_path(dest: &str) -> Result<(String, usize, bool), String> {
    let norm = fs::normalize_path("/Users/orbyt", dest);
    if norm == "/System" || norm.starts_with("/System/") {
        return Err(String::from("Ruta /System protegida"));
    }
    let was_on = usb::camera::is_streaming();
    if !was_on {
        camera_acquire()?;
    }
    // Espera un frame recién llegado (hasta 3 s).
    let t0 = timer::uptime_ms();
    let base = usb::camera::frame_seq();
    let mut got = None;
    while timer::uptime_ms().saturating_sub(t0) < 3000 {
        if let Some((_, w, h, rgba)) = usb::camera::frame_after(if base > 0 { base - 1 } else { 0 }) {
            got = Some((w, h, rgba));
            break;
        }
        if !usb::camera::is_streaming() {
            break;
        }
        core::hint::spin_loop();
    }
    if !was_on {
        camera_release();
    }
    let (w, h, rgba) = got.ok_or_else(|| {
        if usb::camera::present() {
            String::from("la cámara no envió ninguna imagen")
        } else {
            String::from(NO_CAMERA_MSG)
        }
    })?;
    let png = encode_png_rgba(w, h, &rgba);
    if let Some(dir) = norm.rfind('/').map(|i| &norm[..i]) {
        if !dir.is_empty() {
            let _ = fs::mkdir(dir);
        }
    }
    fs::write_file(&norm, &png).map_err(|e| format!("{}", e))?;
    persist::mark_dirty();
    Ok((norm, png.len(), true))
}

/// Validates and resolves a path inside an app's isolated `SaveKit` directory.
pub fn resolve_savekit_path(app_id: &str, rel: &str) -> Result<(String, String, String), &'static str> {
    // AppVault: el contenedor lo crea el sistema (la app no puede tocar ~/.appdata).
    let dir = crate::appvault::ensure_container(app_id);

    let trimmed = rel.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("Ruta SaveKit invalida: no puede salir de la carpeta de la app");
    }
    let leaf = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if leaf.is_empty() {
        return Err("Nombre de archivo vacio en SaveKit");
    }
    let mut sub = dir.clone();
    let mut segs = trimmed.split('/').peekable();
    while let Some(seg) = segs.next() {
        if seg.is_empty() || seg == "." {
            continue;
        }
        sub.push('/');
        sub.push_str(seg);
        if segs.peek().is_some() {
            let _ = fs::mkdir(&sub);
        }
    }
    Ok((dir, sub, String::from(leaf)))
}

pub fn validate_edit_path(raw: &str) -> Result<String, &'static str> {
    let norm = fs::normalize_path("/Users/orbyt", raw.trim());
    if norm == "/System" || norm.starts_with("/System/") {
        return Err("EditKit: /System es de solo lectura");
    }
    if norm == "/Applications" || norm.starts_with("/Applications/") {
        return Err("EditKit: usa AppInstallKit para instalar apps en /Applications");
    }
    Ok(norm)
}

fn parse_color_hex(s: &str) -> Option<Color> {
    let t = s.trim().trim_start_matches('#');
    if t.len() == 6 {
        let r = u8::from_str_radix(&t[0..2], 16).ok()?;
        let g = u8::from_str_radix(&t[2..4], 16).ok()?;
        let b = u8::from_str_radix(&t[4..6], 16).ok()?;
        return Some(Color::rgb(r, g, b));
    }
    if t.len() == 3 {
        let r = u8::from_str_radix(&t[0..1], 16).ok()?;
        let g = u8::from_str_radix(&t[1..2], 16).ok()?;
        let b = u8::from_str_radix(&t[2..3], 16).ok()?;
        return Some(Color::rgb(r * 17, g * 17, b * 17));
    }
    None
}

// ───────────────────────────── Values ─────────────────────────────

#[derive(Clone, Debug)]
pub enum Val {
    Int(i64),
    Bool(bool),
    Str(String),
    List(Vec<Val>),
}

impl Val {
    fn as_bool(&self) -> bool {
        match self {
            Val::Bool(b) => *b,
            Val::Int(n) => *n != 0,
            Val::Str(s) => !s.is_empty(),
            Val::List(v) => !v.is_empty(),
        }
    }

    fn as_int(&self) -> i64 {
        match self {
            Val::Int(n) => *n,
            Val::Bool(b) => if *b { 1 } else { 0 },
            Val::Str(s) => s.trim().parse::<i64>().unwrap_or(0),
            Val::List(v) => v.len() as i64,
        }
    }

    fn as_string(&self) -> String {
        match self {
            Val::Int(n) => format!("{}", n),
            Val::Bool(b) => String::from(if *b { "true" } else { "false" }),
            Val::Str(s) => s.clone(),
            Val::List(v) => {
                let parts: Vec<String> = v.iter().map(|x| x.as_string()).collect();
                format!("[{}]", parts.join(", "))
            }
        }
    }
}

// ───────────────────────────── Lexer ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Int(i64),
    Str(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Dot,
    Assign,
    PlusAssign,
    MinusAssign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Bang,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eof,
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0usize;

    while i < b.len() {
        let ch = src[i..].chars().next().unwrap_or('\0');
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        // Line comment
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }

        // String literal
        if b[i] == b'"' {
            i += 1;
            let mut s = String::new();
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        b'n' => s.push('\n'),
                        b't' => s.push('\t'),
                        b'r' => s.push('\r'),
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        other => s.push(other as char),
                    }
                    i += 1;
                } else {
                    let c = src[i..].chars().next().unwrap_or('\0');
                    s.push(c);
                    i += c.len_utf8();
                }
            }
            if i >= b.len() {
                return Err(String::from("Cadena sin cerrar"));
            }
            i += 1;
            out.push(Tok::Str(s));
            continue;
        }

        // Two-char operators
        if i + 1 < b.len() {
            let pair = &b[i..i + 2];
            let two = match pair {
                b"==" => Some(Tok::Eq),
                b"!=" => Some(Tok::Ne),
                b"<=" => Some(Tok::Le),
                b">=" => Some(Tok::Ge),
                b"&&" => Some(Tok::And),
                b"||" => Some(Tok::Or),
                b"+=" => Some(Tok::PlusAssign),
                b"-=" => Some(Tok::MinusAssign),
                _ => None,
            };
            if let Some(t) = two {
                out.push(t);
                i += 2;
                continue;
            }
        }

        // Single-char tokens
        let one = match b[i] {
            b'{' => Some(Tok::LBrace),
            b'}' => Some(Tok::RBrace),
            b'(' => Some(Tok::LParen),
            b')' => Some(Tok::RParen),
            b'[' => Some(Tok::LBracket),
            b']' => Some(Tok::RBracket),
            b',' => Some(Tok::Comma),
            b'.' => Some(Tok::Dot),
            b'=' => Some(Tok::Assign),
            b'<' => Some(Tok::Lt),
            b'>' => Some(Tok::Gt),
            b'!' => Some(Tok::Bang),
            b'+' => Some(Tok::Plus),
            b'-' => Some(Tok::Minus),
            b'*' => Some(Tok::Star),
            b'/' => Some(Tok::Slash),
            b'%' => Some(Tok::Percent),
            _ => None,
        };
        if let Some(t) = one {
            out.push(t);
            i += 1;
            continue;
        }

        // Number
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let num = src[start..i].parse::<i64>().unwrap_or(0);
            out.push(Tok::Int(num));
            continue;
        }

        // Identifier / keyword
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < b.len() {
                let c = src[i..].chars().next().unwrap_or('\0');
                if c.is_alphanumeric() || c == '_' {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            out.push(Tok::Ident(String::from(&src[start..i])));
            continue;
        }

        return Err(format!("Caracter inesperado '{}' en OrbytScript", ch));
    }

    out.push(Tok::Eof);
    Ok(out)
}

// ───────────────────────────── AST ─────────────────────────────

#[derive(Clone, Debug)]
enum Expr {
    Int(i64),
    Bool(bool),
    Str(String),
    Ident(String),
    List(Vec<Expr>),
    Neg(alloc::boxed::Box<Expr>),
    Not(alloc::boxed::Box<Expr>),
    Bin(BinOp, alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
    Call(String, Vec<Expr>),
    ModCall(String, String, Vec<Expr>),
    Index(alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
}

#[derive(Clone, Copy, Debug)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Debug)]
enum Stmt {
    Let(String, Expr),
    Assign(String, Expr),
    PlusAssign(String, Expr),
    MinusAssign(String, Expr),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    For(String, Expr, Vec<Stmt>),
    Return(Option<Expr>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
struct FnDef {
    params: Vec<String>,
    body: Vec<Stmt>,
}

#[derive(Clone, Debug)]
enum UiNode {
    VStack { gap: i32, children: Vec<UiNode> },
    HStack { gap: i32, children: Vec<UiNode> },
    Grid { cols: i32, gap: i32, children: Vec<UiNode> },
    Card { title: Option<Expr>, children: Vec<UiNode> },
    Scroll { children: Vec<UiNode> },
    Title(Expr),
    Text(Expr),
    Muted(Expr),
    Badge { label: Expr, tone: Option<Expr> },
    Stat { label: Expr, value: Expr },
    ColorBox { color: Expr, height: Option<i32> },
    Divider,
    Spacer(i32),
    Button { label: Expr, style: Option<Expr>, body: Vec<Stmt> },
    ListItem { title: Expr, subtitle: Option<Expr>, body: Vec<Stmt> },
    Input { var_name: String, placeholder: Expr },
    TextArea { var_name: String, placeholder: Expr, height: Option<i32> },
    Tabs { var_name: String, options: Vec<Expr> },
    Toggle { var_name: String, label: Expr },
    Progress(Expr),
    Slider { var_name: String, min: i64, max: i64 },
    CameraView(Option<i32>),
    MicMeter,
    Image { path: Expr, size: Option<i32> },
    If { cond: Expr, then_nodes: Vec<UiNode>, else_nodes: Vec<UiNode> },
    For { var_name: String, iter: Expr, body: Vec<UiNode> },
    /// OrbytStyle: `.clase`, `.class(expr)` and `.style("prop: valor")` modifiers on a widget.
    Styled { classes: Vec<ClassSpec>, inline: Vec<Expr>, node: alloc::boxed::Box<UiNode> },
}

#[derive(Clone, Debug)]
enum ClassSpec {
    Static(String),
    Dynamic(Expr),
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    /// Style modifiers collected for the widget being parsed (one frame per nesting level).
    mods: Vec<(Vec<ClassSpec>, Vec<Expr>)>,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, wanted: Tok) -> Result<(), String> {
        let got = self.next();
        if got == wanted {
            Ok(())
        } else {
            Err(format!("Se esperaba {:?}, encontrado {:?}", wanted, got))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.next() {
            Tok::Ident(s) => Ok(s),
            other => Err(format!("Se esperaba identificador, encontrado {:?}", other)),
        }
    }

    fn parse_program(
        &mut self,
        imports: &mut Vec<String>,
        states: &mut Vec<(String, Expr)>,
        fns: &mut BTreeMap<String, FnDef>,
        ui_nodes: &mut Vec<UiNode>,
    ) -> Result<(), String> {
        while *self.peek() != Tok::Eof {
            match self.peek().clone() {
                Tok::Ident(kw) if kw == "import" => {
                    self.next();
                    match self.next() {
                        Tok::Str(p) => imports.push(p),
                        other => return Err(format!("Se esperaba ruta tras import, encontrado {:?}", other)),
                    }
                }
                Tok::Ident(kw) if kw == "state" => {
                    self.next();
                    let name = self.expect_ident()?;
                    self.expect(Tok::Assign)?;
                    let val = self.parse_expr()?;
                    states.push((name, val));
                }
                Tok::Ident(kw) if kw == "fn" => {
                    self.next();
                    let name = self.expect_ident()?;
                    self.expect(Tok::LParen)?;
                    let mut params = Vec::new();
                    while *self.peek() != Tok::RParen {
                        params.push(self.expect_ident()?);
                        if *self.peek() == Tok::Comma {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect(Tok::RParen)?;
                    let body = self.parse_block()?;
                    fns.insert(name, FnDef { params, body });
                }
                Tok::Ident(kw) if kw == "ui" => {
                    self.next();
                    self.expect(Tok::LBrace)?;
                    while *self.peek() != Tok::RBrace && *self.peek() != Tok::Eof {
                        ui_nodes.push(self.parse_ui_node()?);
                    }
                    self.expect(Tok::RBrace)?;
                }
                other => return Err(format!("Token inesperado en nivel superior: {:?}", other)),
            }
        }
        Ok(())
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect(Tok::LBrace)?;
        let mut stmts = Vec::new();
        while *self.peek() != Tok::RBrace && *self.peek() != Tok::Eof {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(Tok::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        match self.peek().clone() {
            Tok::Ident(kw) if kw == "let" => {
                self.next();
                let name = self.expect_ident()?;
                self.expect(Tok::Assign)?;
                let e = self.parse_expr()?;
                Ok(Stmt::Let(name, e))
            }
            Tok::Ident(kw) if kw == "if" => {
                self.next();
                let cond = self.parse_expr()?;
                let then_b = self.parse_block()?;
                let else_b = if matches!(self.peek(), Tok::Ident(e) if e == "else") {
                    self.next();
                    if matches!(self.peek(), Tok::Ident(i) if i == "if") {
                        vec![self.parse_stmt()?]
                    } else {
                        self.parse_block()?
                    }
                } else {
                    Vec::new()
                };
                Ok(Stmt::If(cond, then_b, else_b))
            }
            Tok::Ident(kw) if kw == "while" => {
                self.next();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While(cond, body))
            }
            Tok::Ident(kw) if kw == "for" => {
                self.next();
                let var = self.expect_ident()?;
                match self.next() {
                    Tok::Ident(in_kw) if in_kw == "in" => {}
                    other => return Err(format!("Se esperaba 'in' tras variable for, encontrado {:?}", other)),
                }
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::For(var, iter, body))
            }
            Tok::Ident(kw) if kw == "return" => {
                self.next();
                let e = if matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                Ok(Stmt::Return(e))
            }
            Tok::Ident(name) => {
                if self.pos + 1 < self.toks.len() {
                    match self.toks[self.pos + 1] {
                        Tok::Assign => {
                            self.next();
                            self.next();
                            return Ok(Stmt::Assign(name, self.parse_expr()?));
                        }
                        Tok::PlusAssign => {
                            self.next();
                            self.next();
                            return Ok(Stmt::PlusAssign(name, self.parse_expr()?));
                        }
                        Tok::MinusAssign => {
                            self.next();
                            self.next();
                            return Ok(Stmt::MinusAssign(name, self.parse_expr()?));
                        }
                        _ => {}
                    }
                }
                Ok(Stmt::Expr(self.parse_expr()?))
            }
            _ => Ok(Stmt::Expr(self.parse_expr()?)),
        }
    }

    fn parse_ui_block(&mut self) -> Result<Vec<UiNode>, String> {
        self.expect(Tok::LBrace)?;
        let mut nodes = Vec::new();
        while *self.peek() != Tok::RBrace && *self.peek() != Tok::Eof {
            nodes.push(self.parse_ui_node()?);
        }
        self.expect(Tok::RBrace)?;
        Ok(nodes)
    }

    fn parse_ui_args(&mut self) -> Result<Vec<Expr>, String> {
        let mut args = Vec::new();
        if *self.peek() == Tok::LParen {
            self.next();
            while *self.peek() != Tok::RParen {
                args.push(self.parse_expr()?);
                if *self.peek() == Tok::Comma {
                    self.next();
                } else {
                    break;
                }
            }
            self.expect(Tok::RParen)?;
        }
        self.parse_mods()?;
        Ok(args)
    }

    /// `.clase`, `.class(expr)`, `.style(expr)` after a widget's arguments.
    fn parse_mods(&mut self) -> Result<(), String> {
        while *self.peek() == Tok::Dot && matches!(self.toks.get(self.pos + 1), Some(Tok::Ident(_))) {
            self.next();
            let name = self.expect_ident()?;
            let call = *self.peek() == Tok::LParen && (name == "class" || name == "style");
            if call {
                self.next();
                let e = self.parse_expr()?;
                self.expect(Tok::RParen)?;
                if let Some(frame) = self.mods.last_mut() {
                    if name == "class" {
                        frame.0.push(ClassSpec::Dynamic(e));
                    } else {
                        frame.1.push(e);
                    }
                }
            } else if let Some(frame) = self.mods.last_mut() {
                frame.0.push(ClassSpec::Static(name));
            }
        }
        Ok(())
    }

    fn parse_ui_node(&mut self) -> Result<UiNode, String> {
        self.mods.push((Vec::new(), Vec::new()));
        let res = self.parse_ui_node_inner();
        let res = match res {
            Ok(n) => self.parse_mods().map(|_| n),
            Err(e) => Err(e),
        };
        let (classes, inline) = self.mods.pop().unwrap_or_default();
        let node = res?;
        if classes.is_empty() && inline.is_empty() {
            Ok(node)
        } else {
            Ok(UiNode::Styled { classes, inline, node: alloc::boxed::Box::new(node) })
        }
    }

    fn parse_ui_node_inner(&mut self) -> Result<UiNode, String> {
        let name = self.expect_ident()?;
        match name.as_str() {
            "vstack" => {
                let args = self.parse_ui_args()?;
                let gap = match args.first() {
                    Some(Expr::Int(n)) => *n as i32,
                    _ => 8,
                };
                let children = self.parse_ui_block()?;
                Ok(UiNode::VStack { gap, children })
            }
            "hstack" => {
                let args = self.parse_ui_args()?;
                let gap = match args.first() {
                    Some(Expr::Int(n)) => *n as i32,
                    _ => 8,
                };
                let children = self.parse_ui_block()?;
                Ok(UiNode::HStack { gap, children })
            }
            "grid" => {
                let args = self.parse_ui_args()?;
                let cols = match args.first() {
                    Some(Expr::Int(n)) => (*n as i32).clamp(1, 6),
                    _ => 2,
                };
                let gap = match args.get(1) {
                    Some(Expr::Int(n)) => (*n as i32).clamp(0, 32),
                    _ => 8,
                };
                let children = self.parse_ui_block()?;
                Ok(UiNode::Grid { cols, gap, children })
            }
            "stat" => {
                let mut args = self.parse_ui_args()?;
                if args.len() < 2 {
                    return Err(String::from("stat() requiere etiqueta y valor"));
                }
                let label = args.remove(0);
                let value = args.remove(0);
                Ok(UiNode::Stat { label, value })
            }
            "color_box" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("color_box() requiere un color HEX"));
                }
                let color = args.remove(0);
                let height = match args.first() {
                    Some(Expr::Int(n)) => Some(*n as i32),
                    _ => None,
                };
                Ok(UiNode::ColorBox { color, height })
            }
            "list_item" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("list_item() requiere titulo"));
                }
                let title = args.remove(0);
                let subtitle = if args.is_empty() { None } else { Some(args.remove(0)) };
                let body = if *self.peek() == Tok::LBrace {
                    self.parse_block()?
                } else {
                    Vec::new()
                };
                Ok(UiNode::ListItem { title, subtitle, body })
            }
            "textarea" => {
                self.expect(Tok::LParen)?;
                let var_name = self.expect_ident()?;
                let mut placeholder = Expr::Str(String::new());
                let mut height = None;
                if *self.peek() == Tok::Comma {
                    self.next();
                    placeholder = self.parse_expr()?;
                    if *self.peek() == Tok::Comma {
                        self.next();
                        if let Expr::Int(n) = self.parse_expr()? {
                            height = Some(n as i32);
                        }
                    }
                }
                self.expect(Tok::RParen)?;
                Ok(UiNode::TextArea { var_name, placeholder, height })
            }
            "tabs" => {
                self.expect(Tok::LParen)?;
                let var_name = self.expect_ident()?;
                let mut options = Vec::new();
                while *self.peek() == Tok::Comma {
                    self.next();
                    let ex = self.parse_expr()?;
                    if let Expr::List(items) = ex {
                        options.extend(items);
                    } else {
                        options.push(ex);
                    }
                }
                self.expect(Tok::RParen)?;
                Ok(UiNode::Tabs { var_name, options })
            }
            "card" => {
                let mut args = self.parse_ui_args()?;
                let title = if args.is_empty() { None } else { Some(args.remove(0)) };
                let children = self.parse_ui_block()?;
                Ok(UiNode::Card { title, children })
            }
            "scroll" => {
                let _ = self.parse_ui_args()?;
                let children = self.parse_ui_block()?;
                Ok(UiNode::Scroll { children })
            }
            "title" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("title() requiere 1 argumento"));
                }
                Ok(UiNode::Title(args.remove(0)))
            }
            "text" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("text() requiere 1 argumento"));
                }
                Ok(UiNode::Text(args.remove(0)))
            }
            "muted" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("muted() requiere 1 argumento"));
                }
                Ok(UiNode::Muted(args.remove(0)))
            }
            "badge" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("badge() requiere al menos 1 argumento"));
                }
                let label = args.remove(0);
                let tone = if args.is_empty() { None } else { Some(args.remove(0)) };
                Ok(UiNode::Badge { label, tone })
            }
            "divider" => {
                let _ = self.parse_ui_args()?;
                Ok(UiNode::Divider)
            }
            "spacer" => {
                let args = self.parse_ui_args()?;
                let px = match args.first() {
                    Some(Expr::Int(n)) => *n as i32,
                    _ => 8,
                };
                Ok(UiNode::Spacer(px))
            }
            "button" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("button() requiere etiqueta"));
                }
                let label = args.remove(0);
                let style = if args.is_empty() { None } else { Some(args.remove(0)) };
                let body = self.parse_block()?;
                Ok(UiNode::Button { label, style, body })
            }
            "input" => {
                self.expect(Tok::LParen)?;
                let var_name = self.expect_ident()?;
                let placeholder = if *self.peek() == Tok::Comma {
                    self.next();
                    self.parse_expr()?
                } else {
                    Expr::Str(String::new())
                };
                self.expect(Tok::RParen)?;
                Ok(UiNode::Input { var_name, placeholder })
            }
            "toggle" => {
                self.expect(Tok::LParen)?;
                let var_name = self.expect_ident()?;
                self.expect(Tok::Comma)?;
                let label = self.parse_expr()?;
                self.expect(Tok::RParen)?;
                Ok(UiNode::Toggle { var_name, label })
            }
            "progress" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("progress() requiere un valor"));
                }
                Ok(UiNode::Progress(args.remove(0)))
            }
            "slider" => {
                self.expect(Tok::LParen)?;
                let var_name = self.expect_ident()?;
                let mut min = 0i64;
                let mut max = 100i64;
                if *self.peek() == Tok::Comma {
                    self.next();
                    min = match self.parse_expr()? {
                        Expr::Int(n) => n,
                        Expr::Neg(inner) => match *inner {
                            Expr::Int(n) => -n,
                            _ => 0,
                        },
                        _ => 0,
                    };
                    if *self.peek() == Tok::Comma {
                        self.next();
                        max = match self.parse_expr()? {
                            Expr::Int(n) => n,
                            Expr::Neg(inner) => match *inner {
                                Expr::Int(n) => -n,
                                _ => 100,
                            },
                            _ => 100,
                        };
                    }
                }
                self.expect(Tok::RParen)?;
                Ok(UiNode::Slider {
                    var_name,
                    min,
                    max: max.max(min + 1),
                })
            }
            "camera_view" => {
                let args = self.parse_ui_args()?;
                let h = match args.first() {
                    Some(Expr::Int(n)) => Some(*n as i32),
                    _ => None,
                };
                Ok(UiNode::CameraView(h))
            }
            "mic_meter" => {
                let _ = self.parse_ui_args()?;
                Ok(UiNode::MicMeter)
            }
            "image" => {
                let mut args = self.parse_ui_args()?;
                if args.is_empty() {
                    return Err(String::from("image() requiere ruta PNG"));
                }
                let path = args.remove(0);
                let size = match args.first() {
                    Some(Expr::Int(n)) => Some(*n as i32),
                    _ => None,
                };
                Ok(UiNode::Image { path, size })
            }
            "if" => {
                let cond = self.parse_expr()?;
                let then_nodes = self.parse_ui_block()?;
                let else_nodes = if matches!(self.peek(), Tok::Ident(e) if e == "else") {
                    self.next();
                    if matches!(self.peek(), Tok::Ident(i) if i == "if") {
                        vec![self.parse_ui_node()?]
                    } else {
                        self.parse_ui_block()?
                    }
                } else {
                    Vec::new()
                };
                Ok(UiNode::If { cond, then_nodes, else_nodes })
            }
            "for" => {
                let var_name = self.expect_ident()?;
                match self.next() {
                    Tok::Ident(kw) if kw == "in" => {}
                    other => return Err(format!("Se esperaba 'in', encontrado {:?}", other)),
                }
                let iter = self.parse_expr()?;
                let body = self.parse_ui_block()?;
                Ok(UiNode::For { var_name, iter, body })
            }
            other => Err(format!("Widget UI desconocido: '{}'", other)),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while *self.peek() == Tok::Or {
            self.next();
            let rhs = self.parse_and()?;
            lhs = Expr::Bin(BinOp::Or, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_eq()?;
        while *self.peek() == Tok::And {
            self.next();
            let rhs = self.parse_eq()?;
            lhs = Expr::Bin(BinOp::And, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_cmp()?;
        loop {
            let op = match self.peek() {
                Tok::Eq => BinOp::Eq,
                Tok::Ne => BinOp::Ne,
                _ => break,
            };
            self.next();
            let rhs = self.parse_cmp()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                _ => break,
            };
            self.next();
            let rhs = self.parse_add()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if *self.peek() == Tok::Minus {
            self.next();
            return Ok(Expr::Neg(alloc::boxed::Box::new(self.parse_unary()?)));
        }
        if *self.peek() == Tok::Bang {
            self.next();
            return Ok(Expr::Not(alloc::boxed::Box::new(self.parse_unary()?)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_primary()?;
        while *self.peek() == Tok::LBracket {
            self.next();
            let idx = self.parse_expr()?;
            self.expect(Tok::RBracket)?;
            e = Expr::Index(alloc::boxed::Box::new(e), alloc::boxed::Box::new(idx));
        }
        Ok(e)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Tok::Int(n) => Ok(Expr::Int(n)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::LParen => {
                let e = self.parse_expr()?;
                self.expect(Tok::RParen)?;
                Ok(e)
            }
            Tok::LBracket => {
                let mut items = Vec::new();
                while *self.peek() != Tok::RBracket && *self.peek() != Tok::Eof {
                    items.push(self.parse_expr()?);
                    if *self.peek() == Tok::Comma {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect(Tok::RBracket)?;
                Ok(Expr::List(items))
            }
            Tok::Ident(s) => {
                if s == "true" {
                    return Ok(Expr::Bool(true));
                }
                if s == "false" {
                    return Ok(Expr::Bool(false));
                }
                if *self.peek() == Tok::Dot {
                    self.next();
                    let method = self.expect_ident()?;
                    self.expect(Tok::LParen)?;
                    let mut args = Vec::new();
                    while *self.peek() != Tok::RParen {
                        args.push(self.parse_expr()?);
                        if *self.peek() == Tok::Comma {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect(Tok::RParen)?;
                    return Ok(Expr::ModCall(s, method, args));
                }
                if *self.peek() == Tok::LParen {
                    self.next();
                    let mut args = Vec::new();
                    while *self.peek() != Tok::RParen {
                        args.push(self.parse_expr()?);
                        if *self.peek() == Tok::Comma {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect(Tok::RParen)?;
                    return Ok(Expr::Call(s, args));
                }
                Ok(Expr::Ident(s))
            }
            other => Err(format!("Expresion inesperada: {:?}", other)),
        }
    }
}

// ───────────────────────────── Runtime ─────────────────────────────

#[derive(Clone)]
enum HitAction {
    Button(usize),
    Input(String),
    TextArea(String),
    TabSelect { var: String, value: String },
    Toggle(String),
    Slider { var: String, min: i64, max: i64 },
    PermAllow,
    PermDeny,
}

#[derive(Clone)]
enum PendingKitCall {
    StartCamera,
    CaptureCamera(String),
    StartMicro,
    RecordMicro(String),
    VolUp(i64),
    VolDown(i64),
    SetVol(i64),
    Mute(bool),
    ToggleMute,
    BrightUp(i64),
    BrightDown(i64),
    SetBright(i64),
    LockScreen,
    SetTheme(ThemeMode),
    ToggleWifi,
    ToggleBt,
    ConsoleRun(String),
    EditWrite { path: String, content: String, append: bool },
    EditReplace { path: String, old: String, new: String },
    EditMkdir(String),
    EditDelete(String),
    SaveKitWrite { name: String, content: String, append: bool },
    Notify { title: String, body: String, kind: String },
}

#[derive(Clone)]
struct PendingPermission {
    perm_bit: u8,
    kit_badge: String,
    title: String,
    desc: String,
    deferred: Option<PendingKitCall>,
}

struct AccountSheet {
    target_var: String,
    reason: String,
    share_email: bool,
    /// No hay OrbytAccount en el sistema: la hoja solo ofrece abrir Ajustes.
    unavailable: bool,
}

struct PassAuthState {
    target_var: String,
    reason: String,
    input: String,
    error: Option<String>,
    no_password: bool,
}

struct KeyChainSheet {
    target_var: String,
    service: String,
    username: String,
    password: String,
    notes: String,
    no_password: bool,
    needs_unlock: bool,
    os_pass_input: String,
    error: Option<String>,
}

struct HitTarget {
    rect: Rect,
    action: HitAction,
}

enum StmtFlow {
    None,
    Return(Val),
}

#[derive(Clone, Copy, Debug)]
pub struct AppWindowInfo {
    pub open: bool,
    pub visible: bool,
    pub minimized: bool,
    pub focused: bool,
    pub maximized: bool,
    pub width: i32,
    pub height: i32,
}

impl Default for AppWindowInfo {
    fn default() -> Self {
        Self {
            open: true,
            visible: true,
            minimized: false,
            focused: true,
            maximized: false,
            width: 0,
            height: 0,
        }
    }
}

pub struct OrbytRuntime {
    app_id: String,
    app_name: String,
    state: BTreeMap<String, Val>,
    fns: BTreeMap<String, FnDef>,
    ui_nodes: Vec<UiNode>,
    button_bodies: RefCell<Vec<Vec<Stmt>>>,
    hits: RefCell<Vec<HitTarget>>,
    focused_input: Option<String>,
    focused_multiline: bool,
    scroll_y: i32,
    max_scroll: Cell<i32>,
    last_screen: Cell<(i32, i32)>,
    last_rect: Cell<Rect>,
    cur_theme: Cell<ThemeMode>,
    images: BTreeMap<String, (u32, u32, Vec<u8>)>,
    logs: Vec<String>,
    error: Option<String>,
    cam_held: bool,
    mic_held: bool,
    cam_frame: Option<(u32, u32, Vec<u8>)>,
    cam_last_poll_ms: u64,
    cam_backoff_until_ms: u64,
    cam_bridge_live: bool,
    cam_seq: u64,
    cam_error: Option<String>,
    mic_level: i64,
    mic_bars: [i32; 16],
    mic_last_poll_ms: u64,
    mic_backoff_until_ms: u64,
    mic_bridge_live: bool,
    pending_perm: Option<PendingPermission>,
    pass_modal: Option<PassAuthState>,
    pass_authed: bool,
    account_sheet: Option<AccountSheet>,
    keychain_sheet: Option<KeyChainSheet>,
    file_picker: Option<(String, FilePickerModal)>,
    app_install_modal: Option<AppInstallModal>,
    pending_action: Option<AppAction>,
    last_picked: String,
    zip_error: String,
    last_dl_err: String,
    last_dl_status: i64,
    last_net_headers: Vec<(String, String)>,
    last_net_url: String,
    edit_last_path: String,
    edit_last_err: String,
    savekit_last_err: String,
    last_install_status: String,
    last_installed_app: String,
    last_notif_id: i64,
    toast_msg: Option<(String, u64)>,
    console_cwd: String,
    last_cmd_out: String,
    js: JsEngine,
    project_files: BTreeMap<String, Vec<u8>>,
    last_js_res: String,
    last_js_err: String,
    rng_seed: u64,
    window_info: Cell<AppWindowInfo>,
    minimized_count: Cell<i64>,
    focus_count: Cell<i64>,
    // ─── OrbytStyle ───
    sheet: StyleSheet,
    sheet_path: String,
    /// `.orst` files imported from `.orb` (`import "tema.orst"`).
    style_imports: Vec<String>,
    style_imports_pending: RefCell<Vec<String>>,
    style_overrides: BTreeMap<String, String>,
    anc: Vec<Ancestor>,
    anc_st: Vec<Computed>,
    /// Classes / inline style waiting for the next element (set by `UiNode::Styled`).
    cur_mods: (Vec<String>, Option<String>),
    child_pos: (usize, usize),
    /// >0 while measuring (nothing is drawn, no hit targets are kept).
    dry: u32,
    elem_seq: usize,
    prev_rects: Vec<Rect>,
    cur_rects: Vec<Rect>,
    bg_cache: RefCell<BTreeMap<String, (i32, i32, Vec<u8>)>>,
}

impl Drop for OrbytRuntime {
    fn drop(&mut self) {
        self.stop_camera();
        self.stop_micro();
    }
}

impl OrbytRuntime {
    pub fn empty() -> Self {
        Self {
            app_id: String::from("app"),
            app_name: String::from("Orbyt App"),
            state: BTreeMap::new(),
            fns: BTreeMap::new(),
            ui_nodes: Vec::new(),
            button_bodies: RefCell::new(Vec::new()),
            hits: RefCell::new(Vec::new()),
            focused_input: None,
            focused_multiline: false,
            scroll_y: 0,
            max_scroll: Cell::new(0),
            last_screen: Cell::new((1280, 800)),
            last_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            cur_theme: Cell::new(ThemeMode::Dark),
            images: BTreeMap::new(),
            logs: Vec::new(),
            error: None,
            cam_held: false,
            mic_held: false,
            cam_frame: None,
            cam_last_poll_ms: 0,
            cam_backoff_until_ms: 0,
            cam_bridge_live: false,
            cam_seq: 0,
            cam_error: None,
            mic_level: 0,
            mic_bars: [8; 16],
            mic_last_poll_ms: 0,
            mic_backoff_until_ms: 0,
            mic_bridge_live: false,
            pending_perm: None,
            pass_modal: None,
            pass_authed: false,
            account_sheet: None,
            keychain_sheet: None,
            file_picker: None,
            app_install_modal: None,
            pending_action: None,
            last_picked: String::new(),
            zip_error: String::new(),
            last_dl_err: String::new(),
            last_dl_status: 0,
            last_net_headers: Vec::new(),
            last_net_url: String::new(),
            edit_last_path: String::new(),
            edit_last_err: String::new(),
            savekit_last_err: String::new(),
            last_install_status: String::new(),
            last_installed_app: String::new(),
            last_notif_id: 0,
            toast_msg: None,
            console_cwd: String::from("/Users/orbyt"),
            last_cmd_out: String::new(),
            js: JsEngine::new(),
            project_files: BTreeMap::new(),
            last_js_res: String::new(),
            last_js_err: String::new(),
            rng_seed: 0x9E37_79B9_7F4A_7C15 ^ timer::uptime_ms().max(1),
            window_info: Cell::new(AppWindowInfo::default()),
            minimized_count: Cell::new(0),
            focus_count: Cell::new(0),
            sheet: StyleSheet::default(),
            sheet_path: String::new(),
            style_imports: Vec::new(),
            style_imports_pending: RefCell::new(Vec::new()),
            style_overrides: BTreeMap::new(),
            anc: Vec::new(),
            anc_st: Vec::new(),
            cur_mods: (Vec::new(), None),
            child_pos: (0, 1),
            dry: 0,
            elem_seq: 0,
            prev_rects: Vec::new(),
            cur_rects: Vec::new(),
            bg_cache: RefCell::new(BTreeMap::new()),
        }
    }

    pub fn set_app_id(&mut self, id: &str, name: &str) {
        self.app_id = String::from(id);
        self.app_name = String::from(name);
    }

    pub fn set_window_info(&self, info: AppWindowInfo) {
        let prev = self.window_info.get();
        if !prev.minimized && info.minimized {
            self.minimized_count.set(self.minimized_count.get() + 1);
        }
        if !prev.focused && info.focused {
            self.focus_count.set(self.focus_count.get() + 1);
        }
        self.window_info.set(info);
    }

    pub fn take_action(&mut self) -> AppAction {
        self.pending_action.take().unwrap_or(AppAction::None)
    }

    fn start_camera(&mut self) {
        if !self.cam_held {
            self.cam_backoff_until_ms = 0;
            self.cam_last_poll_ms = 0;
            self.cam_seq = 0;
            match camera_acquire() {
                Ok(()) => {
                    self.cam_held = true;
                    self.cam_bridge_live = true;
                    self.cam_error = None;
                    let name = usb::camera::name().unwrap_or_else(|| String::from("webcam USB"));
                    self.push_log(format!("CameraKit: cámara conectada ({})", name));
                }
                Err(e) => {
                    self.cam_bridge_live = false;
                    self.push_log(format!("CameraKit: {}", e));
                    self.cam_error = Some(e);
                }
            }
        }
    }

    fn stop_camera(&mut self) {
        if self.cam_held {
            self.cam_held = false;
            self.cam_frame = None;
            self.cam_bridge_live = false;
            camera_release();
        }
    }

    fn start_micro(&mut self) {
        if !self.mic_held {
            self.mic_held = true;
            let prev = MIC_USERS.fetch_add(1, Ordering::AcqRel);
            self.mic_backoff_until_ms = 0;
            self.mic_last_poll_ms = 0;
            if prev == 0 {
                if mic_available() {
                    self.mic_bridge_live = true;
                    self.push_log(String::from("MicroKit: micrófono real conectado"));
                } else {
                    self.mic_bridge_live = false;
                    self.push_log(String::from("MicroKit: no se ha detectado ningún micrófono"));
                }
            } else {
                self.mic_bridge_live = mic_available();
            }
        }
    }

    fn stop_micro(&mut self) {
        if self.mic_held {
            self.mic_held = false;
            self.mic_level = 0;
            self.mic_bars = [8; 16];
            self.mic_bridge_live = false;
            let prev = MIC_USERS.fetch_sub(1, Ordering::AcqRel);
            if prev == 0 {
                MIC_USERS.store(0, Ordering::Release);
            }
        }
    }

    /// Recoge el frame más reciente de la webcam (driver UVC del kernel).
    fn poll_camera_frame(&mut self, _want_w: u32, _want_h: u32) {
        if !self.cam_held {
            return;
        }
        let mut seq = self.cam_seq;
        match poll_camera_frame(&mut seq) {
            CamPoll::Frame(w, h, rgba) => {
                self.cam_seq = seq;
                self.cam_frame = Some((w, h, rgba));
                self.cam_bridge_live = true;
            }
            CamPoll::Warmup => self.cam_bridge_live = true,
            CamPoll::Offline => {
                self.cam_bridge_live = false;
                self.cam_frame = None;
            }
        }
    }

    fn poll_mic_level(&mut self) {
        if !self.mic_held {
            return;
        }
        let now = timer::uptime_ms();
        if now.saturating_sub(self.mic_last_poll_ms) < 80 {
            return;
        }
        self.mic_last_poll_ms = now;
        match poll_mic_level_from_bridge() {
            Ok((lvl, bars)) => {
                self.mic_level = lvl;
                self.mic_bars = bars;
                self.mic_bridge_live = true;
            }
            Err(()) => self.mic_bridge_live = false,
        }
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng_seed ^ timer::uptime_ms().wrapping_mul(0x517cc1b727220a95);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_seed = x.max(1);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn run_pending_call(&mut self, call: PendingKitCall) -> Val {
        match call {
            PendingKitCall::StartCamera => {
                self.start_camera();
                Val::Bool(true)
            }
            PendingKitCall::CaptureCamera(dest) => {
                self.start_camera();
                match capture_camera_png_to_path(&dest) {
                    Ok((norm, _sz, is_real)) => {
                        if let Ok(bytes) = fs::read_file(&norm) {
                            if let Ok(dec) = decode_png(&bytes) {
                                self.images.insert(norm.clone(), (dec.width, dec.height, dec.rgba));
                            }
                        }
                        self.state.insert(String::from("last_capture"), Val::Str(norm.clone()));
                        self.push_log(if is_real {
                            format!("CameraKit: foto real guardada en {}", norm)
                        } else {
                            format!("CameraKit: foto guardada en {}", norm)
                        });
                        Val::Str(norm)
                    }
                    Err(e) => {
                        self.push_log(format!("CameraKit: error ({})", e));
                        Val::Str(String::new())
                    }
                }
            }
            PendingKitCall::StartMicro => {
                self.start_micro();
                Val::Bool(true)
            }
            PendingKitCall::RecordMicro(dest) => {
                self.start_micro();
                let norm = fs::normalize_path("/", &dest);
                if !mic_available() || !orbyt_kernel::hda::mic_start() {
                    self.push_log(String::from("MicroKit: no se ha detectado ningún micrófono"));
                    return Val::Str(String::new());
                }
                timer::sleep_ms(1200);
                let samples = orbyt_kernel::hda::mic_stop();
                let wav = wav_bytes(&samples, orbyt_kernel::hda::RATE);
                if fs::write_file(&norm, &wav).is_ok() {
                    persist::mark_dirty();
                    self.push_log(format!("MicroKit: audio real grabado en {} ({} bytes)", norm, wav.len()));
                    Val::Str(norm)
                } else {
                    Val::Str(String::new())
                }
            }
            PendingKitCall::VolUp(step) => {
                let v = prefs::snapshot().volume.saturating_add(step.clamp(1, 100) as u8).min(100);
                prefs::set_volume(v);
                Val::Int(v as i64)
            }
            PendingKitCall::VolDown(step) => {
                let v = prefs::snapshot().volume.saturating_sub(step.clamp(1, 100) as u8);
                prefs::set_volume(v);
                Val::Int(v as i64)
            }
            PendingKitCall::SetVol(v) => {
                let cl = v.clamp(0, 100) as u8;
                prefs::set_volume(cl);
                Val::Int(cl as i64)
            }
            PendingKitCall::Mute(want_muted) => {
                if prefs::snapshot().muted != want_muted {
                    prefs::toggle_mute();
                }
                Val::Bool(prefs::snapshot().muted)
            }
            PendingKitCall::ToggleMute => {
                prefs::toggle_mute();
                Val::Bool(prefs::snapshot().muted)
            }
            PendingKitCall::BrightUp(step) => {
                let b = prefs::snapshot().brightness.saturating_add(step.clamp(1, 100) as u8).min(100);
                prefs::set_brightness(b);
                Val::Int(b as i64)
            }
            PendingKitCall::BrightDown(step) => {
                let b = prefs::snapshot().brightness.saturating_sub(step.clamp(1, 100) as u8).max(10);
                prefs::set_brightness(b);
                Val::Int(b as i64)
            }
            PendingKitCall::SetBright(b) => {
                let cl = b.clamp(10, 100) as u8;
                prefs::set_brightness(cl);
                Val::Int(cl as i64)
            }
            PendingKitCall::LockScreen => {
                self.pending_action = Some(AppAction::LockScreen);
                Val::Bool(true)
            }
            PendingKitCall::SetTheme(tm) => {
                self.pending_action = Some(AppAction::SetTheme(tm));
                Val::Bool(true)
            }
            PendingKitCall::ToggleWifi => {
                prefs::toggle_wifi();
                Val::Bool(prefs::snapshot().wifi_enabled)
            }
            PendingKitCall::ToggleBt => {
                prefs::toggle_bluetooth();
                Val::Bool(prefs::snapshot().bt_enabled)
            }
            PendingKitCall::ConsoleRun(cmd) => {
                // AppVault: la consola de una app arranca en su contenedor y el kernel
                // filtra cada acceso a archivos de sus comandos (ls, cat, rm, cp…).
                if self.console_cwd.is_empty() {
                    self.console_cwd = crate::appvault::ensure_container(&self.app_id);
                }
                let out = {
                    let _app = crate::appvault::enter(&self.app_id);
                    let _sandbox = crate::appvault::enter_kernel_sandbox();
                    crate::apps::terminal::run_command_capture(&mut self.console_cwd, &cmd)
                };
                self.last_cmd_out = out.clone();
                self.state
                    .insert(String::from("console_out"), Val::Str(out.clone()));
                let preview: String = out
                    .lines()
                    .next()
                    .unwrap_or("(sin salida)")
                    .chars()
                    .take(44)
                    .collect();
                self.push_log(format!("ConsoleKit: $ {} -> {}", cmd, preview));
                Val::Str(out)
            }
            PendingKitCall::EditWrite { path, content, append } => {
                Val::Bool(self.exec_edit_write(&path, &content, append))
            }
            PendingKitCall::EditReplace { path, old, new } => {
                let cur = match fs::read_to_string(&path) {
                    Ok(s) => s,
                    Err(e) => {
                        self.edit_last_err = format!("EditKit: no se pudo leer '{}' ({})", path, e);
                        self.push_log(self.edit_last_err.clone());
                        return Val::Bool(false);
                    }
                };
                let updated = cur.replace(&old, &new);
                Val::Bool(self.exec_edit_write(&path, &updated, false))
            }
            PendingKitCall::EditMkdir(path) => {
                Self::ensure_parent_dirs(&format!("{}/_", path));
                if fs::is_dir(&path) || fs::mkdir(&path).is_ok() {
                    self.edit_last_path = path.clone();
                    self.edit_last_err.clear();
                    persist::mark_dirty();
                    self.push_log(format!("EditKit: carpeta '{}'", path));
                    Val::Bool(true)
                } else {
                    self.edit_last_err = format!("EditKit: no se pudo crear carpeta '{}'", path);
                    self.push_log(self.edit_last_err.clone());
                    Val::Bool(false)
                }
            }
            PendingKitCall::EditDelete(path) => {
                if fs::remove(&path).is_ok() {
                    self.edit_last_path = path.clone();
                    self.edit_last_err.clear();
                    persist::mark_dirty();
                    self.push_log(format!("EditKit: eliminado '{}'", path));
                    Val::Bool(true)
                } else {
                    self.edit_last_err = format!("EditKit: no se pudo eliminar '{}'", path);
                    self.push_log(self.edit_last_err.clone());
                    Val::Bool(false)
                }
            }
            PendingKitCall::SaveKitWrite { name, content, append } => {
                match resolve_savekit_path(&self.app_id, &name) {
                    Ok((_, full, _)) => Val::Bool(self.exec_savekit_write(&full, &content, append)),
                    Err(e) => {
                        self.savekit_last_err = String::from(e);
                        self.push_log(self.savekit_last_err.clone());
                        Val::Bool(false)
                    }
                }
            }
            PendingKitCall::Notify { title, body, kind } => {
                let nkind = crate::notifications::NotifKind::from_str(&kind);
                let id = crate::notifications::push(&self.app_id, &self.app_name, &title, &body, nkind);
                self.last_notif_id = id as i64;
                self.push_log(format!("NotificationKit: \"{}\"", title));
                Val::Int(id as i64)
            }
        }
    }

    pub fn ensure_parent_dirs(norm_path: &str) {
        let trimmed = norm_path.trim_matches('/');
        let mut parts: Vec<&str> = trimmed.split('/').collect();
        if parts.len() <= 1 {
            return;
        }
        parts.pop();
        let mut cur = String::new();
        for seg in parts {
            if seg.is_empty() {
                continue;
            }
            cur.push('/');
            cur.push_str(seg);
            if !fs::is_dir(&cur) {
                let _ = fs::mkdir(&cur);
            }
        }
    }

    fn exec_edit_write(&mut self, norm: &str, content: &str, append: bool) -> bool {
        Self::ensure_parent_dirs(norm);
        let data = if append {
            let mut prev = fs::read_to_string(norm).unwrap_or_default();
            prev.push_str(content);
            prev
        } else {
            String::from(content)
        };
        if fs::write_file(norm, data.as_bytes()).is_ok() {
            self.edit_last_path = String::from(norm);
            self.edit_last_err.clear();
            persist::mark_dirty();
            self.push_log(format!("EditKit: guardado {} ({} B)", norm, data.len()));
            true
        } else {
            self.edit_last_err = format!("EditKit: error escribiendo '{}'", norm);
            self.push_log(self.edit_last_err.clone());
            false
        }
    }

    fn exec_savekit_write(&mut self, norm: &str, content: &str, append: bool) -> bool {
        let data = if append {
            let mut prev = fs::read_to_string(norm).unwrap_or_default();
            prev.push_str(content);
            prev
        } else {
            String::from(content)
        };
        if fs::write_file(norm, data.as_bytes()).is_ok() {
            self.savekit_last_err.clear();
            persist::mark_dirty();
            self.push_log(format!("SaveKit: guardado {} ({} B)", norm, data.len()));
            true
        } else {
            self.savekit_last_err = format!("SaveKit: error guardando '{}'", norm);
            self.push_log(self.savekit_last_err.clone());
            false
        }
    }

    fn open_app_install_modal(&mut self, source: &str) -> bool {
        match orp::fetch_orp_package(source) {
            Ok((pkg, bytes)) => {
                self.last_install_status = String::from("pending");
                self.push_log(format!("AppInstallKit: solicitando instalar {}", pkg.name));
                self.app_install_modal = Some(AppInstallModal::new(pkg, bytes, String::from(source)));
                true
            }
            Err(e) => {
                self.last_install_status = format!("error: {}", e);
                self.push_log(format!("AppInstallKit: {}", e));
                false
            }
        }
    }

    fn finish_install_modal(&mut self, res: InstallModalResult) {
        match res {
            InstallModalResult::Installed { name, path, is_dolphin } => {
                self.last_install_status = String::from("installed");
                self.last_installed_app = name.clone();
                self.state.insert(String::from("last_installed"), Val::Str(name.clone()));
                self.push_log(format!("AppInstallKit: '{}' instalado en {}", name, path));
                if is_dolphin {
                    self.pending_action = Some(AppAction::InstallDolphin);
                }
            }
            InstallModalResult::Cancelled => {
                self.last_install_status = String::from("cancelled");
                self.push_log(String::from("AppInstallKit: instalacion cancelada"));
            }
            InstallModalResult::Error(e) => {
                self.last_install_status = format!("error: {}", e);
                self.push_log(format!("AppInstallKit error: {}", e));
            }
            InstallModalResult::Open => {}
        }
    }

    fn check_or_prompt(
        &mut self,
        bit: u8,
        badge: &str,
        title: &str,
        desc: &str,
        call: PendingKitCall,
    ) -> Option<Val> {
        if has_perm(&self.app_id, bit) {
            Some(self.run_pending_call(call))
        } else {
            if self.pending_perm.is_none() {
                self.pending_perm = Some(PendingPermission {
                    perm_bit: bit,
                    kit_badge: String::from(badge),
                    title: String::from(title),
                    desc: format!("'{}' {}", self.app_name, desc),
                    deferred: Some(call),
                });
            }
            None
        }
    }

    fn open_file_picker(&mut self, target_var: String, filter: String) {
        let start_dir = if fs::exists("/Users/orbyt") {
            "/Users/orbyt"
        } else {
            "/"
        };
        self.file_picker = Some((
            target_var,
            FilePickerModal::new("FileKit — Seleccionar archivo", start_dir, &filter),
        ));
    }

    fn open_pass_modal(&mut self, target_var: String, reason: String) {
        self.state.insert(target_var.clone(), Val::Bool(false));
        self.pass_modal = Some(PassAuthState {
            target_var,
            reason,
            input: String::new(),
            error: None,
            no_password: !prefs::has_password(),
        });
    }

    fn verify_pass_modal(&mut self) {
        let Some(mut modal) = self.pass_modal.take() else { return };
        if modal.no_password || !prefs::has_password() {
            modal.no_password = true;
            self.pass_authed = false;
            self.state.insert(modal.target_var.clone(), Val::Bool(false));
            return;
        }
        if prefs::verify_password(&modal.input) {
            let var = modal.target_var;
            self.pass_authed = true;
            self.state.insert(var, Val::Bool(true));
            self.push_log(String::from("PassKit: usuario autenticado"));
        } else {
            modal.input.clear();
            modal.error = Some(String::from("Contraseña incorrecta"));
            self.pass_modal = Some(modal);
        }
    }

    // ─── AccountKit: hoja "Continuar con OrbytAccount" ───

    fn open_account_sheet(&mut self, target_var: String, reason: String) {
        self.state.insert(target_var.clone(), Val::Bool(false));
        self.account_sheet = Some(AccountSheet {
            target_var,
            reason,
            share_email: true,
            unavailable: !account::signed_in(),
        });
    }

    fn finish_account_sheet(&mut self, accepted: bool) {
        let Some(sheet) = self.account_sheet.take() else { return };
        if accepted && !sheet.unavailable && account::signed_in() {
            account::add_grant(&self.app_id, &self.app_name, sheet.share_email);
            self.state.insert(sheet.target_var, Val::Bool(true));
            let who = account::profile().map(|p| p.first_name()).unwrap_or_default();
            self.push_log(format!("AccountKit: sesión iniciada como {}", who));
        } else {
            self.state.insert(sheet.target_var, Val::Bool(false));
            self.push_log(String::from("AccountKit: cancelado"));
        }
    }

    /// (hoja, interruptor de correo, cancelar, continuar)
    fn account_sheet_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
        let mw = (rect.w - 24).clamp(260, 400);
        let mh = 300;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + ((rect.h - mh) / 2).max(8);
        let modal = Rect::new(mx, my, mw, mh);
        let switch_r = Rect::new(mx + mw - 62, my + 196, 44, 24);
        let by = my + mh - 46;
        let btn_w = (mw - 42) / 2;
        let cancel_r = Rect::new(mx + 16, by, btn_w, 32);
        let ok_r = Rect::new(cancel_r.right() + 10, by, btn_w, 32);
        (modal, switch_r, cancel_r, ok_r)
    }

    fn render_account_sheet(&self, canvas: &mut Canvas, rect: Rect, sheet: &AccountSheet, theme: &Theme) {
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 175));
        let (m, switch_r, cancel_r, ok_r) = Self::account_sheet_rects(rect);
        let blue = Color::rgb(0, 113, 227);
        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 14, 20, 130);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 14, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 14, theme.divider);

        // Cabecera: icono de la app → icono de OrbytAccount
        let cx = m.x + m.w / 2;
        let app_ini = self.app_name.chars().next().unwrap_or('A').to_ascii_uppercase();
        fill_rounded_rect(canvas, cx - 58, m.y + 18, 44, 44, 11, theme.accent);
        let mut b = [0u8; 4];
        let s = app_ini.encode_utf8(&mut b);
        let sw = measure_text(s, FontStyle::Ui14Bold).0;
        draw_text(canvas, cx - 36 - sw / 2, m.y + 32, s, FontStyle::Ui14Bold, Color::WHITE);
        for i in 0..3 {
            fill_circle_aa(canvas, cx - 6 + i * 6, m.y + 40, 2, theme.text_muted);
        }
        fill_circle_aa(canvas, cx + 36, m.y + 40, 22, blue);
        fill_circle_aa(canvas, cx + 36, m.y + 34, 7, Color::WHITE);
        fill_rounded_rect(canvas, cx + 24, m.y + 43, 24, 11, 6, Color::WHITE);

        let badge = "AccountKit";
        let bw = measure_text(badge, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, cx - bw / 2, m.y + 70, bw, 18, 5, blue.with_alpha(40));
        draw_text(canvas, cx - bw / 2 + 7, m.y + 72, badge, FontStyle::Ui12, blue);

        let title = format!("Continuar en {} con OrbytAccount", self.app_name);
        let tw = measure_text(&title, FontStyle::Ui14Bold).0.min(m.w - 28);
        draw_text_clipped(canvas, cx - tw / 2, m.y + 96, m.w - 28, &title, FontStyle::Ui14Bold, theme.text_primary);
        let rw = measure_text(&sheet.reason, FontStyle::Ui12).0.min(m.w - 28);
        draw_text_clipped(canvas, cx - rw / 2, m.y + 116, m.w - 28, &sheet.reason, FontStyle::Ui12, theme.text_secondary);

        let card = Rect::new(m.x + 16, m.y + 142, m.w - 32, 86);
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.divider);

        if sheet.unavailable {
            draw_text_clipped(canvas, card.x + 12, card.y + 14, card.w - 24, "No hay ninguna OrbytAccount en este ordenador.", FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, card.x + 12, card.y + 34, card.w - 24, "Inicia sesión en Ajustes → OrbytAccount y", FontStyle::Ui12, theme.text_muted);
            draw_text_clipped(canvas, card.x + 12, card.y + 52, card.w - 24, "vuelve a intentarlo.", FontStyle::Ui12, theme.text_muted);
        } else {
            let p = account::profile().unwrap_or_default();
            if !account::draw_photo(canvas, card.x + 26, card.y + 24, 15) {
                fill_circle_aa(canvas, card.x + 26, card.y + 24, 15, theme.accent);
                let mut b2 = [0u8; 4];
                let ini = p.initial().encode_utf8(&mut b2);
                let iw = measure_text(ini, FontStyle::Ui14Bold).0;
                draw_text(canvas, card.x + 26 - iw / 2, card.y + 16, ini, FontStyle::Ui14Bold, Color::WHITE);
            }
            draw_text_clipped(canvas, card.x + 50, card.y + 8, card.w - 60, &p.name, FontStyle::Ui14Bold, theme.text_primary);
            let mail = if sheet.share_email { p.email.clone() } else { String::from("Correo oculto para esta app") };
            draw_text_clipped(canvas, card.x + 50, card.y + 26, card.w - 60, &mail, FontStyle::Ui12, theme.text_secondary);
            canvas.fill_rect(card.x + 12, card.y + 46, card.w - 24, 1, theme.divider);
            draw_text_clipped(canvas, card.x + 12, card.y + 58, card.w - 80, "Compartir mi correo", FontStyle::Ui12, theme.text_primary);
            let on = sheet.share_email;
            let track = if on { Color::rgb(48, 209, 88) } else { theme.divider };
            fill_rounded_rect(canvas, switch_r.x, switch_r.y, switch_r.w, switch_r.h, 12, track);
            let kx = if on { switch_r.right() - 12 } else { switch_r.x + 12 };
            fill_circle_aa(canvas, kx, switch_r.y + 12, 10, Color::WHITE);
        }
        let note = "La app recibe tu nombre y un ID privado solo para ella.";
        let nw = measure_text(note, FontStyle::Ui12).0.min(m.w - 28);
        draw_text_clipped(canvas, cx - nw / 2, m.y + 236, m.w - 28, note, FontStyle::Ui12, theme.text_muted);

        fill_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 8, theme.surface_elevated);
        stroke_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 8, theme.divider);
        let cl = if sheet.unavailable { "Cerrar" } else { "Cancelar" };
        let cw = measure_text(cl, FontStyle::Ui12).0;
        draw_text(canvas, cancel_r.x + (cancel_r.w - cw) / 2, cancel_r.y + 9, cl, FontStyle::Ui12, theme.text_primary);
        fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 8, blue);
        let ol = if sheet.unavailable {
            String::from("Abrir Ajustes")
        } else {
            format!("Continuar como {}", account::profile().map(|p| p.first_name()).unwrap_or_default())
        };
        let ow = measure_text(&ol, FontStyle::Ui12).0.min(ok_r.w - 10);
        draw_text_clipped(canvas, ok_r.x + (ok_r.w - ow) / 2, ok_r.y + 9, ok_r.w - 10, &ol, FontStyle::Ui12, Color::WHITE);
    }

    fn account_sheet_click(&mut self, mx: i32, my: i32) {
        let Some(sheet) = self.account_sheet.as_mut() else { return };
        let (m, switch_r, cancel_r, ok_r) = Self::account_sheet_rects(self.last_rect.get());
        if !sheet.unavailable && switch_r.contains(mx, my) {
            sheet.share_email = !sheet.share_email;
            return;
        }
        if ok_r.contains(mx, my) {
            if sheet.unavailable {
                self.finish_account_sheet(false);
                self.pending_action = Some(AppAction::OpenSettingsTab(SettingsTab::Account));
            } else {
                self.finish_account_sheet(true);
            }
            return;
        }
        if cancel_r.contains(mx, my) || !m.contains(mx, my) {
            self.finish_account_sheet(false);
        }
    }

    // ─── KeyChainKit: guardar contraseña en KeySafe (solo escritura) ───

    fn zero_string(s: &mut String) {
        // SAFETY: overwriting UTF-8 buffer bytes with 0x00 leaves valid ASCII NULs,
        // and we immediately clear the String length afterward.
        unsafe {
            for b in s.as_bytes_mut() {
                core::ptr::write_volatile(b, 0);
            }
        }
        s.clear();
    }

    fn open_keychain_sheet(
        &mut self,
        target_var: String,
        service: String,
        username: String,
        password: String,
        notes: String,
    ) {
        self.state.insert(target_var.clone(), Val::Bool(false));
        let svc = if service.trim().is_empty() {
            self.app_name.clone()
        } else {
            service
        };
        let no_password = !prefs::has_password();
        let needs_unlock = !no_password && !crate::keysafe::is_unlocked();
        self.keychain_sheet = Some(KeyChainSheet {
            target_var,
            service: svc,
            username,
            password,
            notes,
            no_password,
            needs_unlock,
            os_pass_input: String::new(),
            error: None,
        });
    }

    fn finish_keychain_sheet(&mut self, accepted: bool) {
        let Some(mut sheet) = self.keychain_sheet.take() else { return };
        if !accepted || sheet.no_password {
            let tv = core::mem::take(&mut sheet.target_var);
            Self::zero_string(&mut sheet.password);
            Self::zero_string(&mut sheet.os_pass_input);
            self.state.insert(tv, Val::Bool(false));
            self.push_log(String::from("KeyChainKit: guardado cancelado"));
            return;
        }
        let res = if crate::keysafe::is_unlocked() {
            crate::keysafe::upsert_entry(
                crate::keysafe::EntryKind::App,
                &sheet.service,
                "",
                &sheet.username,
                &sheet.password,
                &sheet.notes,
                &self.app_id,
            )
        } else {
            if sheet.os_pass_input.is_empty() {
                sheet.error = Some(String::from("Introduce tu contraseña de OrbytOS"));
                sheet.needs_unlock = true;
                self.keychain_sheet = Some(sheet);
                return;
            }
            crate::keysafe::save_with_password(
                &sheet.os_pass_input,
                crate::keysafe::EntryKind::App,
                &sheet.service,
                "",
                &sheet.username,
                &sheet.password,
                &sheet.notes,
                &self.app_id,
            )
        };
        match res {
            Ok(_) => {
                let tv = core::mem::take(&mut sheet.target_var);
                let svc = sheet.service.clone();
                Self::zero_string(&mut sheet.password);
                Self::zero_string(&mut sheet.os_pass_input);
                self.state.insert(tv, Val::Bool(true));
                self.push_log(format!("KeyChainKit: contraseña guardada para {}", svc));
                crate::notifications::push_with_action(
                    "keychainkit",
                    "KeyChainKit",
                    "Contraseña guardada en Llavero",
                    &format!("{} se cifró con tu clave de OrbytOS.", svc),
                    crate::notifications::NotifKind::Success,
                    Some(AppId::Vault),
                    None,
                );
            }
            Err(e) => {
                Self::zero_string(&mut sheet.os_pass_input);
                sheet.needs_unlock = true;
                sheet.error = Some(String::from(e));
                self.keychain_sheet = Some(sheet);
            }
        }
    }

    /// (hoja, input_pass_opt, cancelar, guardar)
    fn keychain_sheet_rects(rect: Rect, sheet: &KeyChainSheet) -> (Rect, Option<Rect>, Rect, Rect) {
        let mw = (rect.w - 24).clamp(260, 408);
        let mh = if sheet.no_password {
            242
        } else if sheet.needs_unlock {
            336
        } else {
            286
        };
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + ((rect.h - mh) / 2).max(8);
        let modal = Rect::new(mx, my, mw, mh);
        let pass_r = if !sheet.no_password && sheet.needs_unlock {
            Some(Rect::new(mx + 16, my + mh - 102, mw - 32, 30))
        } else {
            None
        };
        let by = my + mh - 46;
        let btn_w = (mw - 42) / 2;
        let cancel_r = Rect::new(mx + 16, by, btn_w, 32);
        let ok_r = Rect::new(cancel_r.right() + 10, by, btn_w, 32);
        (modal, pass_r, cancel_r, ok_r)
    }

    fn render_keychain_sheet(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        sheet: &KeyChainSheet,
        theme: &Theme,
        blink_on: bool,
    ) {
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 175));
        let (m, pass_r, cancel_r, ok_r) = Self::keychain_sheet_rects(rect, sheet);
        let accent = if sheet.no_password {
            Color::rgb(245, 158, 11)
        } else {
            Color::rgb(16, 185, 129)
        };
        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 14, 20, 130);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 14, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 14, accent.with_alpha(180));

        let cx = m.x + m.w / 2;
        draw_app_icon(canvas, cx - 24, m.y + 12, AppIconKind::Vault);

        let badge = "KeyChainKit";
        let bw = measure_text(badge, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, cx - bw / 2, m.y + 64, bw, 18, 5, accent.with_alpha(40));
        draw_text(canvas, cx - bw / 2 + 7, m.y + 66, badge, FontStyle::Ui12, accent);

        let title = if sheet.no_password {
            String::from("Configura una contraseña en OrbytOS")
        } else {
            format!("{} quiere guardar en Llavero", self.app_name)
        };
        let tw = measure_text(&title, FontStyle::Ui14Bold).0.min(m.w - 28);
        draw_text_clipped(canvas, cx - tw / 2, m.y + 90, m.w - 28, &title, FontStyle::Ui14Bold, theme.text_primary);

        let card = Rect::new(m.x + 16, m.y + 116, m.w - 32, 78);
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.surface_elevated);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 10, theme.divider);

        if sheet.no_password {
            draw_text_clipped(
                canvas,
                card.x + 12,
                card.y + 14,
                card.w - 24,
                "Llavero cifra las claves con tu contraseña.",
                FontStyle::Ui12,
                theme.text_primary,
            );
            draw_text_clipped(
                canvas,
                card.x + 12,
                card.y + 34,
                card.w - 24,
                "Crea una contraseña en Ajustes -> Seguridad",
                FontStyle::Ui12,
                theme.text_muted,
            );
            draw_text_clipped(
                canvas,
                card.x + 12,
                card.y + 52,
                card.w - 24,
                "antes de guardar contraseñas.",
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else {
            draw_text(canvas, card.x + 12, card.y + 10, "Servicio", FontStyle::Ui12, theme.text_muted);
            draw_text_clipped(canvas, card.x + 92, card.y + 10, card.w - 104, &sheet.service, FontStyle::Ui14Bold, theme.text_primary);
            draw_text(canvas, card.x + 12, card.y + 32, "Usuario", FontStyle::Ui12, theme.text_muted);
            let u = if sheet.username.is_empty() { "(sin usuario)" } else { sheet.username.as_str() };
            draw_text_clipped(canvas, card.x + 92, card.y + 32, card.w - 104, u, FontStyle::Ui12, theme.text_primary);
            draw_text(canvas, card.x + 12, card.y + 54, "Clave", FontStyle::Ui12, theme.text_muted);
            let dots = "•".repeat(sheet.password.chars().count().clamp(6, 16));
            draw_text_clipped(canvas, card.x + 92, card.y + 54, card.w - 104, &dots, FontStyle::Mono14, theme.text_secondary);
        }

        if let Some(pr) = pass_r {
            draw_text_clipped(
                canvas,
                m.x + 16,
                pr.y - 18,
                m.w - 32,
                "Contraseña de OrbytOS para desbloquear Llavero:",
                FontStyle::Ui12,
                theme.text_secondary,
            );
            fill_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, 7, accent);
            if sheet.os_pass_input.is_empty() {
                draw_text_clipped(canvas, pr.x + 10, pr.y + 8, pr.w - 20, "Contraseña del sistema...", FontStyle::Ui12, theme.text_muted);
                if blink_on {
                    canvas.fill_rect(pr.x + 10, pr.y + 7, 2, 16, accent);
                }
            } else {
                let dots = "•".repeat(sheet.os_pass_input.chars().count());
                draw_text_clipped(canvas, pr.x + 10, pr.y + 8, pr.w - 24, &dots, FontStyle::Ui12, theme.text_primary);
                if blink_on {
                    let dw_s = measure_text(&dots, FontStyle::Ui12).0.min(pr.w - 24);
                    canvas.fill_rect(pr.x + 11 + dw_s, pr.y + 7, 2, 16, accent);
                }
            }
            if let Some(ref err) = sheet.error {
                draw_text_clipped(canvas, m.x + 16, pr.bottom() + 4, m.w - 32, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
            }
        } else if !sheet.no_password {
            let note = "La app no puede ver ni leer claves guardadas en Llavero.";
            let nw = measure_text(note, FontStyle::Ui12).0.min(m.w - 28);
            draw_text_clipped(canvas, cx - nw / 2, m.y + 204, m.w - 28, note, FontStyle::Ui12, theme.text_muted);
        }

        fill_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 8, theme.surface_elevated);
        stroke_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 8, theme.divider);
        let cl = if sheet.no_password { "Cerrar" } else { "Cancelar" };
        let cw = measure_text(cl, FontStyle::Ui12).0;
        draw_text(canvas, cancel_r.x + (cancel_r.w - cw) / 2, cancel_r.y + 9, cl, FontStyle::Ui12, theme.text_primary);

        fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 8, accent);
        let ol = if sheet.no_password { "Abrir Ajustes" } else { "Guardar en Llavero" };
        let ow = measure_text(ol, FontStyle::Ui12).0.min(ok_r.w - 10);
        draw_text_clipped(canvas, ok_r.x + (ok_r.w - ow) / 2, ok_r.y + 9, ok_r.w - 10, ol, FontStyle::Ui12, Color::WHITE);
    }

    fn keychain_sheet_click(&mut self, mx: i32, my: i32) {
        let Some(ref sheet) = self.keychain_sheet else { return };
        let (m, _pass_r, cancel_r, ok_r) = Self::keychain_sheet_rects(self.last_rect.get(), sheet);
        let no_password = sheet.no_password;
        if ok_r.contains(mx, my) {
            if no_password {
                self.finish_keychain_sheet(false);
                self.pending_action = Some(AppAction::OpenSettingsTab(SettingsTab::Security));
            } else {
                self.finish_keychain_sheet(true);
            }
            return;
        }
        if cancel_r.contains(mx, my) || !m.contains(mx, my) {
            self.finish_keychain_sheet(false);
        }
    }

    /// Keeps the reason of a failed ZipKit call for `ZipKit.error()`.
    fn zip_result<T>(&mut self, r: Result<T, String>) -> Option<T> {
        match r {
            Ok(v) => {
                self.zip_error.clear();
                Some(v)
            }
            Err(e) => {
                self.zip_error = e;
                None
            }
        }
    }

    fn finish_file_pick(&mut self, target_var: String, full: String) {
        // AppVault: lo que el usuario elige en el selector queda accesible para la app.
        crate::appvault::grant_picked_file(&self.app_id, &full);
        self.last_picked = full.clone();
        self.state.insert(target_var, Val::Str(full.clone()));
        if full.to_ascii_lowercase().ends_with(".png") {
            if let Ok(bytes) = fs::read_file(&full) {
                if let Ok(dec) = decode_png(&bytes) {
                    self.images.insert(full.clone(), (dec.width, dec.height, dec.rgba));
                }
            }
        }
        self.push_log(format!("FileKit: {}", full));
    }

    fn js_to_val(v: JsVal) -> Val {
        match v {
            JsVal::Undefined | JsVal::Null => Val::Str(String::new()),
            JsVal::Bool(b) => Val::Bool(b),
            JsVal::Num(n) => {
                if n.is_finite()
                    && js_abs(n) <= 9_007_199_254_740_991.0
                    && js_abs(n - js_round(n)) < 1e-9
                {
                    Val::Int(js_round(n) as i64)
                } else {
                    Val::Str(js_format_num(n))
                }
            }
            JsVal::Str(s) => Val::Str(s),
            JsVal::Array(arr) => {
                let items = arr.borrow().iter().cloned().map(Self::js_to_val).collect();
                Val::List(items)
            }
            other => Val::Str(other.to_js_string()),
        }
    }

    fn val_to_js(v: &Val) -> JsVal {
        match v {
            Val::Int(n) => JsVal::Num(*n as f64),
            Val::Bool(b) => JsVal::Bool(*b),
            Val::Str(s) => JsVal::Str(s.clone()),
            Val::List(items) => {
                let arr = items.iter().map(Self::val_to_js).collect();
                JsVal::Array(alloc::rc::Rc::new(RefCell::new(arr)))
            }
        }
    }

    fn finish_js_result(&mut self, prev_logs: usize, res: Result<JsVal, String>) -> Val {
        let new_logs = self.js.logs().len();
        for i in prev_logs..new_logs {
            let line = self.js.logs()[i].clone();
            self.push_log(format!("[JS] {}", line));
        }
        match res {
            Ok(v) => {
                self.last_js_err.clear();
                self.last_js_res = v.to_js_string();
                Self::js_to_val(v)
            }
            Err(e) => {
                self.last_js_err = e.clone();
                self.push_log(format!("[JavaKit] {}", e));
                Val::Str(String::new())
            }
        }
    }

    fn run_js_source(&mut self, code: &str) -> Val {
        let prev = self.js.logs().len();
        let res = self.js.eval(code);
        self.finish_js_result(prev, res)
    }

    pub fn load_files(&mut self, files: &BTreeMap<String, Vec<u8>>, entry: &str) {
        let _vault = crate::appvault::enter(&self.app_id);
        self.stop_camera();
        self.stop_micro();
        self.cam_frame = None;
        self.cam_last_poll_ms = 0;
        self.cam_backoff_until_ms = 0;
        self.cam_bridge_live = false;
        self.mic_level = 0;
        self.mic_bars = [8; 16];
        self.mic_last_poll_ms = 0;
        self.mic_backoff_until_ms = 0;
        self.mic_bridge_live = false;
        self.state.clear();
        self.fns.clear();
        self.ui_nodes.clear();
        self.button_bodies.borrow_mut().clear();
        self.hits.borrow_mut().clear();
        self.focused_input = None;
        self.focused_multiline = false;
        self.scroll_y = 0;
        self.pending_perm = None;
        self.pass_modal = None;
        self.pass_authed = false;
        self.account_sheet = None;
        self.keychain_sheet = None;
        self.file_picker = None;
        self.app_install_modal = None;
        self.pending_action = None;
        self.toast_msg = None;
        self.edit_last_path.clear();
        self.edit_last_err.clear();
        self.savekit_last_err.clear();
        self.last_install_status.clear();
        self.last_installed_app.clear();
        self.images.clear();
        self.logs.clear();
        self.error = None;
        self.js.reset();
        self.project_files = files.clone();
        self.last_js_res.clear();
        self.last_js_err.clear();
        self.minimized_count.set(0);
        self.focus_count.set(0);

        // Pre-decode any .png assets inside the package
        for (path, bytes) in files {
            if path.to_ascii_lowercase().ends_with(".png") {
                if let Ok(dec) = decode_png(bytes) {
                    self.images.insert(path.clone(), (dec.width, dec.height, dec.rgba));
                }
            }
        }

        let mut loaded = Vec::new();
        let mut states_init = Vec::new();
        let mut fns = BTreeMap::new();
        let mut ui_nodes = Vec::new();

        self.style_imports_pending.borrow_mut().clear();
        if let Err(e) = self.load_module(files, entry, &mut loaded, &mut states_init, &mut fns, &mut ui_nodes) {
            self.error = Some(e);
            return;
        }

        self.fns = fns;
        self.ui_nodes = ui_nodes;
        self.style_overrides.clear();
        self.bg_cache.borrow_mut().clear();
        self.prev_rects.clear();
        let wanted = core::mem::take(&mut *self.style_imports_pending.borrow_mut());
        self.style_imports = wanted.clone();
        self.load_styles(files, &wanted);

        let mut budget = 5000usize;
        let mut locals = BTreeMap::new();
        for (name, expr) in states_init {
            match self.eval(&expr, &locals, &mut budget) {
                Ok(v) => {
                    self.state.insert(name, v);
                }
                Err(e) => {
                    self.error = Some(e);
                    break;
                }
            }
            let _ = &mut locals;
        }
    }

    fn load_module(
        &self,
        files: &BTreeMap<String, Vec<u8>>,
        path: &str,
        visited: &mut Vec<String>,
        states: &mut Vec<(String, Expr)>,
        fns: &mut BTreeMap<String, FnDef>,
        ui_nodes: &mut Vec<UiNode>,
    ) -> Result<(), String> {
        if visited.iter().any(|p| p == path) {
            return Ok(());
        }
        visited.push(String::from(path));

        let raw = files
            .get(path)
            .ok_or_else(|| format!("Archivo .orb no encontrado: {}", path))?;
        let src = core::str::from_utf8(raw).map_err(|_| format!("UTF-8 invalido en {}", path))?;
        let toks = tokenize(src)?;
        let mut parser = Parser { toks, pos: 0, mods: Vec::new() };
        let mut imports = Vec::new();
        let mut local_ui = Vec::new();
        parser.parse_program(&mut imports, states, fns, &mut local_ui)?;

        for imp in imports {
            if imp.to_ascii_lowercase().ends_with(".orst") {
                self.style_imports_pending.borrow_mut().push(imp);
                continue;
            }
            self.load_module(files, &imp, visited, states, fns, ui_nodes)?;
        }
        if !local_ui.is_empty() {
            *ui_nodes = local_ui;
        }
        Ok(())
    }

    /// Loads the app's OrbytStyle sheets: the `.orst` imported from `.orb`, else `style.orst`,
    /// else every `.orst` in the package. No sheet → default OrbytOS look.
    fn load_styles(&mut self, files: &BTreeMap<String, Vec<u8>>, wanted: &[String]) {
        let mut list: Vec<String> = wanted.to_vec();
        if list.is_empty() {
            if files.contains_key("style.orst") {
                list.push(String::from("style.orst"));
            } else {
                list = files.keys().filter(|k| k.to_ascii_lowercase().ends_with(".orst")).cloned().collect();
            }
        }
        self.sheet = StyleSheet::default();
        self.sheet_path = list.first().cloned().unwrap_or_default();
        let mut done: Vec<String> = Vec::new();
        let mut queue = list;
        while let Some(path) = queue.first().cloned() {
            queue.remove(0);
            if done.iter().any(|d| d == &path) || done.len() > 32 {
                continue;
            }
            done.push(path.clone());
            let Some(bytes) = files.get(&path).or_else(|| files.get(path.trim_start_matches("./"))) else {
                self.push_log(format!("OrbytStyle: no se encuentra {}", path));
                continue;
            };
            let src = String::from_utf8_lossy(bytes).into_owned();
            let mut imports = Vec::new();
            self.sheet.parse_into(&src, &mut imports);
            queue.extend(imports);
        }
        let warns = core::mem::take(&mut self.sheet.warnings);
        for w in warns {
            self.push_log(w);
        }
        if !done.is_empty() {
            self.push_log(format!("OrbytStyle: {} cargado", done.join(", ")));
        }
    }

    pub fn last_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn console_logs(&self) -> &[String] {
        &self.logs
    }

    fn push_log(&mut self, msg: String) {
        if self.logs.len() >= 64 {
            self.logs.remove(0);
        }
        self.logs.push(msg);
    }

    fn get_var(&self, name: &str, locals: &BTreeMap<String, Val>) -> Val {
        if let Some(v) = locals.get(name) {
            v.clone()
        } else if let Some(v) = self.state.get(name) {
            v.clone()
        } else {
            Val::Int(0)
        }
    }

    fn set_var(&mut self, name: &str, val: Val, locals: &mut BTreeMap<String, Val>) {
        if locals.contains_key(name) {
            locals.insert(String::from(name), val);
        } else {
            self.state.insert(String::from(name), val);
        }
    }

    fn interpolate(&mut self, template: &str, locals: &BTreeMap<String, Val>, budget: &mut usize) -> String {
        let mut out = String::new();
        let bytes = template.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'{' {
                if let Some(rel_end) = template[i + 1..].find('}') {
                    let expr_str = template[i + 1..i + 1 + rel_end].trim();
                    if !expr_str.is_empty() {
                        if let Ok(toks) = tokenize(expr_str) {
                            let mut p = Parser { toks, pos: 0, mods: Vec::new() };
                            if let Ok(e) = p.parse_expr() {
                                if let Ok(v) = self.eval(&e, locals, budget) {
                                    out.push_str(&v.as_string());
                                    i += rel_end + 2;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            let ch = template[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn eval(&mut self, expr: &Expr, locals: &BTreeMap<String, Val>, budget: &mut usize) -> Result<Val, String> {
        if *budget == 0 {
            return Err(String::from("Limite de pasos excedido (bucle infinito)"));
        }
        *budget -= 1;

        match expr {
            Expr::Int(n) => Ok(Val::Int(*n)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => {
                if s.contains('{') {
                    Ok(Val::Str(self.interpolate(s, locals, budget)))
                } else {
                    Ok(Val::Str(s.clone()))
                }
            }
            Expr::Ident(name) => Ok(self.get_var(name, locals)),
            Expr::List(items) => {
                let mut v = Vec::with_capacity(items.len());
                for it in items {
                    v.push(self.eval(it, locals, budget)?);
                }
                Ok(Val::List(v))
            }
            Expr::Neg(e) => Ok(Val::Int(-self.eval(e, locals, budget)?.as_int())),
            Expr::Not(e) => Ok(Val::Bool(!self.eval(e, locals, budget)?.as_bool())),
            Expr::Index(arr_e, idx_e) => {
                let arr = self.eval(arr_e, locals, budget)?;
                let idx = self.eval(idx_e, locals, budget)?.as_int();
                match arr {
                    Val::List(v) => {
                        if idx >= 0 && (idx as usize) < v.len() {
                            Ok(v[idx as usize].clone())
                        } else {
                            Ok(Val::Int(0))
                        }
                    }
                    Val::Str(s) => {
                        if idx >= 0 {
                            Ok(s.chars()
                                .nth(idx as usize)
                                .map(|c| Val::Str(c.to_string()))
                                .unwrap_or_else(|| Val::Str(String::new())))
                        } else {
                            Ok(Val::Str(String::new()))
                        }
                    }
                    _ => Ok(Val::Int(0)),
                }
            }
            Expr::Bin(op, lhs_e, rhs_e) => match op {
                BinOp::And => {
                    let l = self.eval(lhs_e, locals, budget)?;
                    if !l.as_bool() {
                        Ok(Val::Bool(false))
                    } else {
                        Ok(Val::Bool(self.eval(rhs_e, locals, budget)?.as_bool()))
                    }
                }
                BinOp::Or => {
                    let l = self.eval(lhs_e, locals, budget)?;
                    if l.as_bool() {
                        Ok(Val::Bool(true))
                    } else {
                        Ok(Val::Bool(self.eval(rhs_e, locals, budget)?.as_bool()))
                    }
                }
                _ => {
                    let l = self.eval(lhs_e, locals, budget)?;
                    let r = self.eval(rhs_e, locals, budget)?;
                    Ok(match op {
                        BinOp::Add => match (l, r) {
                            (Val::Str(a), b) => Val::Str(format!("{}{}", a, b.as_string())),
                            (a, Val::Str(b)) => Val::Str(format!("{}{}", a.as_string(), b)),
                            (Val::Int(a), Val::Int(b)) => Val::Int(a.saturating_add(b)),
                            (a, b) => Val::Int(a.as_int().saturating_add(b.as_int())),
                        },
                        BinOp::Sub => Val::Int(l.as_int().saturating_sub(r.as_int())),
                        BinOp::Mul => Val::Int(l.as_int().saturating_mul(r.as_int())),
                        BinOp::Div => {
                            let d = r.as_int();
                            Val::Int(if d == 0 { 0 } else { l.as_int() / d })
                        }
                        BinOp::Mod => {
                            let d = r.as_int();
                            Val::Int(if d == 0 { 0 } else { l.as_int() % d })
                        }
                        BinOp::Eq => match (l, r) {
                            (Val::Str(a), Val::Str(b)) => Val::Bool(a == b),
                            (Val::Bool(a), Val::Bool(b)) => Val::Bool(a == b),
                            (a, b) => Val::Bool(a.as_int() == b.as_int()),
                        },
                        BinOp::Ne => match (l, r) {
                            (Val::Str(a), Val::Str(b)) => Val::Bool(a != b),
                            (Val::Bool(a), Val::Bool(b)) => Val::Bool(a != b),
                            (a, b) => Val::Bool(a.as_int() != b.as_int()),
                        },
                        BinOp::Lt => Val::Bool(l.as_int() < r.as_int()),
                        BinOp::Le => Val::Bool(l.as_int() <= r.as_int()),
                        BinOp::Gt => Val::Bool(l.as_int() > r.as_int()),
                        BinOp::Ge => Val::Bool(l.as_int() >= r.as_int()),
                        BinOp::And | BinOp::Or => unreachable!(),
                    })
                }
            },
            Expr::Call(name, args) => {
                // Handle state-mutating list calls cleanly when target is an identifier
                if name == "push" && args.len() == 2 {
                    let val = self.eval(&args[1], locals, budget)?;
                    if let Expr::Ident(target) = &args[0] {
                        let mut cur = match self.get_var(target, locals) {
                            Val::List(v) => v,
                            _ => Vec::new(),
                        };
                        cur.push(val);
                        self.state.insert(target.clone(), Val::List(cur.clone()));
                        return Ok(Val::Int(cur.len() as i64));
                    }
                }
                if name == "pop" && args.len() == 1 {
                    if let Expr::Ident(target) = &args[0] {
                        let mut cur = match self.get_var(target, locals) {
                            Val::List(v) => v,
                            _ => Vec::new(),
                        };
                        let popped = cur.pop().unwrap_or(Val::Int(0));
                        self.state.insert(target.clone(), Val::List(cur));
                        return Ok(popped);
                    }
                }
                if name == "clear" && args.len() == 1 {
                    if let Expr::Ident(target) = &args[0] {
                        self.state.insert(target.clone(), Val::List(Vec::new()));
                        return Ok(Val::Int(0));
                    }
                }
                if name == "remove_at" && args.len() == 2 {
                    let idx = self.eval(&args[1], locals, budget)?.as_int();
                    if let Expr::Ident(target) = &args[0] {
                        let mut cur = match self.get_var(target, locals) {
                            Val::List(v) => v,
                            _ => Vec::new(),
                        };
                        if idx >= 0 && (idx as usize) < cur.len() {
                            cur.remove(idx as usize);
                        }
                        self.state.insert(target.clone(), Val::List(cur));
                        return Ok(Val::Int(0));
                    }
                }

                let mut evals = Vec::with_capacity(args.len());
                for a in args {
                    evals.push(self.eval(a, locals, budget)?);
                }

                match name.as_str() {
                    "len" => Ok(match evals.first() {
                        Some(Val::Str(s)) => Val::Int(s.chars().count() as i64),
                        Some(Val::List(v)) => Val::Int(v.len() as i64),
                        _ => Val::Int(0),
                    }),
                    "str" => Ok(Val::Str(evals.first().map(|v| v.as_string()).unwrap_or_default())),
                    "int" => Ok(Val::Int(evals.first().map(|v| v.as_int()).unwrap_or(0))),
                    "contains" => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let n = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(h.contains(&n)))
                    }
                    "upper" => Ok(Val::Str(
                        evals.first().map(|v| v.as_string().to_uppercase()).unwrap_or_default(),
                    )),
                    "lower" => Ok(Val::Str(
                        evals.first().map(|v| v.as_string().to_lowercase()).unwrap_or_default(),
                    )),
                    "trim" => Ok(Val::Str(
                        evals.first().map(|v| String::from(v.as_string().trim())).unwrap_or_default(),
                    )),
                    "log" => {
                        let msg = evals.iter().map(|v| v.as_string()).collect::<Vec<_>>().join(" ");
                        self.push_log(msg);
                        Ok(Val::Int(0))
                    }
                    "toast" => {
                        let msg = evals.iter().map(|v| v.as_string()).collect::<Vec<_>>().join(" ");
                        if !msg.is_empty() {
                            self.toast_msg = Some((msg.clone(), timer::uptime_ms()));
                            self.push_log(msg);
                        }
                        Ok(Val::Int(0))
                    }
                    _ => {
                        if let Some(f) = self.fns.get(name).cloned() {
                            let mut fn_locals = BTreeMap::new();
                            for (i, p) in f.params.iter().enumerate() {
                                fn_locals.insert(p.clone(), evals.get(i).cloned().unwrap_or(Val::Int(0)));
                            }
                            match self.exec_block(&f.body, &mut fn_locals, budget)? {
                                StmtFlow::Return(v) => Ok(v),
                                StmtFlow::None => Ok(Val::Int(0)),
                            }
                        } else {
                            Err(format!("Funcion desconocida: {}()", name))
                        }
                    }
                }
            }
            Expr::ModCall(module, method, args) => {
                // Handle state-variable arguments (identifiers or string names) before full evaluation
                if module == "FileKit" && matches!(method.as_str(), "pick" | "pick_image") {
                    let target_var = match args.first() {
                        Some(Expr::Ident(v)) => v.clone(),
                        Some(e) => self.eval(e, locals, budget)?.as_string(),
                        None => String::from("selected_file"),
                    };
                    let filter = if method == "pick_image" {
                        String::from(".png")
                    } else if let Some(f_expr) = args.get(1) {
                        self.eval(f_expr, locals, budget)?.as_string()
                    } else {
                        String::new()
                    };
                    self.open_file_picker(target_var, filter);
                    return Ok(Val::Bool(true));
                }
                if module == "AccountKit" && matches!(method.as_str(), "signin" | "sign_in" | "login" | "auth" | "continue") {
                    let target_var = match args.first() {
                        Some(Expr::Ident(v)) => v.clone(),
                        Some(e) => self.eval(e, locals, budget)?.as_string(),
                        None => String::from("account_ok"),
                    };
                    // Si la app ya tenía permiso con esta cuenta, entra sin preguntar (como iOS).
                    if account::signed_in() && account::grant_for(&self.app_id).is_some() {
                        self.state.insert(target_var, Val::Bool(true));
                        return Ok(Val::Bool(true));
                    }
                    let reason = if let Some(r_expr) = args.get(1) {
                        self.eval(r_expr, locals, budget)?.as_string()
                    } else {
                        String::from("Crea tu cuenta en la app con un clic.")
                    };
                    self.open_account_sheet(target_var, reason);
                    return Ok(Val::Bool(false));
                }
                if module == "PassKit" && matches!(method.as_str(), "auth" | "verify") {
                    let target_var = match args.first() {
                        Some(Expr::Ident(v)) => v.clone(),
                        Some(e) => self.eval(e, locals, budget)?.as_string(),
                        None => String::from("pass_ok"),
                    };
                    let reason = if let Some(r_expr) = args.get(1) {
                        self.eval(r_expr, locals, budget)?.as_string()
                    } else {
                        String::from("autenticar al usuario")
                    };
                    self.open_pass_modal(target_var, reason);
                    return Ok(Val::Bool(false));
                }
                if module == "KeyChainKit" && matches!(method.as_str(), "save" | "request_save" | "store" | "prompt") {
                    if args.len() < 3 {
                        return Err(String::from("KeyChainKit.save requiere (estado, [servicio,] usuario, contraseña)"));
                    }
                    let target_var = match args.first() {
                        Some(Expr::Ident(v)) => v.clone(),
                        Some(e) => self.eval(e, locals, budget)?.as_string(),
                        None => String::from("keychain_saved"),
                    };
                    let (service, username, password, notes) = if args.len() >= 4 {
                        let s = self.eval(&args[1], locals, budget)?.as_string();
                        let u = self.eval(&args[2], locals, budget)?.as_string();
                        let p = self.eval(&args[3], locals, budget)?.as_string();
                        let n = if let Some(ne) = args.get(4) {
                            self.eval(ne, locals, budget)?.as_string()
                        } else {
                            String::new()
                        };
                        (s, u, p, n)
                    } else {
                        let u = self.eval(&args[1], locals, budget)?.as_string();
                        let p = self.eval(&args[2], locals, budget)?.as_string();
                        (self.app_name.clone(), u, p, String::new())
                    };
                    if password.is_empty() {
                        self.state.insert(target_var, Val::Bool(false));
                        self.push_log(String::from("KeyChainKit: la contraseña está vacía"));
                        return Ok(Val::Bool(false));
                    }
                    self.open_keychain_sheet(target_var, service, username, password, notes);
                    return Ok(Val::Bool(false));
                }
                if module == "KeyChainKit" && method != "available" {
                    return Err(String::from(
                        "KeyChainKit: por seguridad las apps no pueden ver ni leer contraseñas guardadas",
                    ));
                }
                if module == "list" && args.first().is_some_and(|a| matches!(a, Expr::Ident(_))) {
                    if let Some(Expr::Ident(target)) = args.first() {
                        match method.as_str() {
                            "push" if args.len() >= 2 => {
                                let val = self.eval(&args[1], locals, budget)?;
                                let mut cur = match self.get_var(target, locals) {
                                    Val::List(v) => v,
                                    _ => Vec::new(),
                                };
                                cur.push(val);
                                let len = cur.len() as i64;
                                self.state.insert(target.clone(), Val::List(cur));
                                return Ok(Val::Int(len));
                            }
                            "pop" => {
                                let mut cur = match self.get_var(target, locals) {
                                    Val::List(v) => v,
                                    _ => Vec::new(),
                                };
                                let popped = cur.pop().unwrap_or(Val::Int(0));
                                self.state.insert(target.clone(), Val::List(cur));
                                return Ok(popped);
                            }
                            "remove" if args.len() >= 2 => {
                                let arg_v = self.eval(&args[1], locals, budget)?;
                                let mut cur = match self.get_var(target, locals) {
                                    Val::List(v) => v,
                                    _ => Vec::new(),
                                };
                                match arg_v {
                                    Val::Int(idx) if idx >= 0 && (idx as usize) < cur.len() => {
                                        cur.remove(idx as usize);
                                    }
                                    other => {
                                        let needle = other.as_string();
                                        if let Some(pos) = cur.iter().position(|x| x.as_string() == needle) {
                                            cur.remove(pos);
                                        }
                                    }
                                }
                                let len = cur.len() as i64;
                                self.state.insert(target.clone(), Val::List(cur));
                                return Ok(Val::Int(len));
                            }
                            "clear" => {
                                self.state.insert(target.clone(), Val::List(Vec::new()));
                                return Ok(Val::Int(0));
                            }
                            _ => {}
                        }
                    }
                }

                let mut evals = Vec::with_capacity(args.len());
                for a in args {
                    evals.push(self.eval(a, locals, budget)?);
                }
                let p = prefs::snapshot();
                let _vault = crate::appvault::enter(&self.app_id);

                let kit_res = match (module.as_str(), method.as_str()) {
                    // ─── AppVault (bóveda / sandbox de la app) ───
                    ("AppVault", "container") | ("AppVault", "dir") | ("AppVault", "home") => {
                        Ok(Val::Str(crate::appvault::ensure_container(&self.app_id)))
                    }
                    ("AppVault", "allowed") | ("AppVault", "can_read") | ("AppVault", "can_write") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let norm = fs::normalize_path("/Users/orbyt", &path);
                        let acc = if method == "can_write" { crate::appvault::Access::Write } else { crate::appvault::Access::Read };
                        Ok(Val::Bool(matches!(crate::appvault::check(&self.app_id, &norm, acc), crate::appvault::Verdict::Allow)))
                    }
                    ("AppVault", "request") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let mode = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let write = matches!(mode.as_str(), "rw" | "write" | "w" | "readwrite");
                        let norm = fs::normalize_path("/Users/orbyt", &path);
                        let acc = if write { crate::appvault::Access::Write } else { crate::appvault::Access::Read };
                        match crate::appvault::check(&self.app_id, &norm, acc) {
                            crate::appvault::Verdict::Allow => Ok(Val::Bool(true)),
                            crate::appvault::Verdict::Deny(m) => {
                                self.push_log(String::from(m));
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("AppVault", "revoke") => Ok(Val::Bool(false)),
                    ("AppVault", "grants") => Ok(Val::List(Vec::new())),
                    ("AppVault", "info") => Ok(Val::Str(crate::appvault::summary(&self.app_id))),

                    // ─── StyleKit (OrbytStyle en tiempo de ejecución) ───
                    ("StyleKit", "set") | ("StyleKit", "var") => {
                        let k = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let v = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let k = String::from(k.trim().trim_start_matches('$').trim_start_matches("--"));
                        if !k.is_empty() {
                            self.style_overrides.insert(k, v);
                        }
                        Ok(Val::Bool(true))
                    }
                    ("StyleKit", "get") => {
                        let k = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let k = k.trim().trim_start_matches('$');
                        Ok(Val::Str(self.style_overrides.get(k).or_else(|| self.sheet.vars.get(k)).cloned().unwrap_or_default()))
                    }
                    ("StyleKit", "use") | ("StyleKit", "load") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        if !self.project_files.contains_key(&path) {
                            return Ok(Val::Bool(false));
                        }
                        let files = self.project_files.clone();
                        self.load_styles(&files, &[path]);
                        self.bg_cache.borrow_mut().clear();
                        Ok(Val::Bool(true))
                    }
                    ("StyleKit", "add") | ("StyleKit", "css") => {
                        let src = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let mut imp = Vec::new();
                        self.sheet.parse_into(&src, &mut imp);
                        Ok(Val::Bool(true))
                    }
                    ("StyleKit", "reset") => {
                        self.style_overrides.clear();
                        let files = self.project_files.clone();
                        let wanted = self.style_imports.clone();
                        self.load_styles(&files, &wanted);
                        Ok(Val::Bool(true))
                    }
                    ("StyleKit", "none") | ("StyleKit", "default") => {
                        self.sheet = StyleSheet::default();
                        self.sheet_path.clear();
                        Ok(Val::Bool(true))
                    }
                    ("StyleKit", "active") | ("StyleKit", "current") => Ok(Val::Str(self.sheet_path.clone())),
                    ("StyleKit", "list") => Ok(Val::List(
                        self.project_files.keys().filter(|k| k.to_ascii_lowercase().ends_with(".orst")).map(|k| Val::Str(k.clone())).collect(),
                    )),
                    // ─── Math ───
                    ("math", "abs") => Ok(Val::Int(evals.first().map(|v| v.as_int().abs()).unwrap_or(0))),
                    ("math", "min") => {
                        let a = evals.first().map(|v| v.as_int()).unwrap_or(0);
                        let b = evals.get(1).map(|v| v.as_int()).unwrap_or(0);
                        Ok(Val::Int(a.min(b)))
                    }
                    ("math", "max") => {
                        let a = evals.first().map(|v| v.as_int()).unwrap_or(0);
                        let b = evals.get(1).map(|v| v.as_int()).unwrap_or(0);
                        Ok(Val::Int(a.max(b)))
                    }
                    ("math", "clamp") => {
                        let x = evals.first().map(|v| v.as_int()).unwrap_or(0);
                        let lo = evals.get(1).map(|v| v.as_int()).unwrap_or(0);
                        let hi = evals.get(2).map(|v| v.as_int()).unwrap_or(100);
                        Ok(Val::Int(x.clamp(lo, hi.max(lo))))
                    }
                    ("math", "sqrt") => {
                        let n = evals.first().map(|v| v.as_int().max(0)).unwrap_or(0) as u64;
                        let mut r = 0u64;
                        let mut bit = 1u64 << 62;
                        let mut rem = n;
                        while bit > rem {
                            bit >>= 2;
                        }
                        while bit != 0 {
                            if rem >= r + bit {
                                rem -= r + bit;
                                r = (r >> 1) + bit;
                            } else {
                                r >>= 1;
                            }
                            bit >>= 2;
                        }
                        Ok(Val::Int(r as i64))
                    }
                    ("math", "pow") => {
                        let b = evals.first().map(|v| v.as_int()).unwrap_or(0);
                        let e = evals.get(1).map(|v| v.as_int().clamp(0, 62)).unwrap_or(0) as u32;
                        Ok(Val::Int(b.saturating_pow(e)))
                    }
                    ("math", "mod") => {
                        let a = evals.first().map(|v| v.as_int()).unwrap_or(0);
                        let b = evals.get(1).map(|v| v.as_int()).unwrap_or(1);
                        Ok(Val::Int(if b == 0 { 0 } else { a.rem_euclid(b) }))
                    }
                    ("math", "rand") => {
                        let lo = evals.first().map(|v| v.as_int()).unwrap_or(0);
                        let hi = evals.get(1).map(|v| v.as_int()).unwrap_or(100);
                        let (a, b) = if hi >= lo { (lo, hi) } else { (hi, lo) };
                        let span = (b - a + 1).max(1) as u64;
                        let r = a + (self.next_rand() % span) as i64;
                        Ok(Val::Int(r))
                    }

                    // ─── String & List helpers ───
                    ("str", "upper") => Ok(Val::Str(evals.first().map(|v| v.as_string().to_uppercase()).unwrap_or_default())),
                    ("str", "lower") => Ok(Val::Str(evals.first().map(|v| v.as_string().to_lowercase()).unwrap_or_default())),
                    ("str", "trim") => Ok(Val::Str(evals.first().map(|v| String::from(v.as_string().trim())).unwrap_or_default())),
                    ("str", "len") => Ok(Val::Int(evals.first().map(|v| v.as_string().chars().count() as i64).unwrap_or(0))),
                    ("str", "contains") => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let n = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(h.contains(&n)))
                    }
                    ("str", "starts_with") => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let n = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(h.starts_with(&n)))
                    }
                    ("str", "ends_with") => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let n = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(h.ends_with(&n)))
                    }
                    ("str", "replace") => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let from = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let to = evals.get(2).map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Str(h.replace(&from, &to)))
                    }
                    ("str", "split") => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let sep = evals.get(1).map(|v| v.as_string()).unwrap_or_else(|| String::from(" "));
                        let parts = if sep.is_empty() {
                            h.chars().map(|c| Val::Str(c.to_string())).collect()
                        } else {
                            h.split(&sep).map(|s| Val::Str(String::from(s))).collect()
                        };
                        Ok(Val::List(parts))
                    }
                    ("str", "substr") | ("str", "slice") => {
                        let h = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let start = evals.get(1).map(|v| v.as_int().max(0) as usize).unwrap_or(0);
                        let len = evals.get(2).map(|v| v.as_int().max(0) as usize).unwrap_or(usize::MAX);
                        let sub: String = h.chars().skip(start).take(len).collect();
                        Ok(Val::Str(sub))
                    }
                    ("list", "len") => Ok(Val::Int(match evals.first() {
                        Some(Val::List(v)) => v.len() as i64,
                        _ => 0,
                    })),
                    ("list", "join") => {
                        let sep = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let s = match evals.first() {
                            Some(Val::List(v)) => v.iter().map(|x| x.as_string()).collect::<Vec<_>>().join(&sep),
                            _ => String::new(),
                        };
                        Ok(Val::Str(s))
                    }
                    ("list", "contains") => {
                        let target = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let ok = match evals.first() {
                            Some(Val::List(v)) => v.iter().any(|x| x.as_string() == target),
                            _ => false,
                        };
                        Ok(Val::Bool(ok))
                    }
                    ("list", "get") => {
                        let idx = evals.get(1).map(|v| v.as_int()).unwrap_or(0);
                        let val = match evals.first() {
                            Some(Val::List(v)) if idx >= 0 && (idx as usize) < v.len() => v[idx as usize].clone(),
                            _ => Val::Int(0),
                        };
                        Ok(val)
                    }

                    // ─── Legacy sys.* / fs.* ───
                    ("sys", "time") => {
                        let dt = rtc::read_datetime();
                        Ok(Val::Str(format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)))
                    }
                    ("sys", "uptime") => Ok(Val::Int((timer::uptime_ms() / 1000) as i64)),
                    ("sys", "user") => Ok(Val::Str(if p.user_name.is_empty() { String::from("orbyt") } else { p.user_name })),
                    ("sys", "lang") => Ok(Val::Str(String::from(p.lang.code()))),
                    ("fs", "read") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Str(fs::read_to_string(&path).unwrap_or_default()))
                    }
                    ("fs", "write") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let txt = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let ok = fs::write_file(&path, txt.as_bytes()).is_ok();
                        if ok { persist::mark_dirty(); }
                        Ok(Val::Bool(ok))
                    }
                    ("fs", "exists") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(fs::exists(&path)))
                    }
                    ("fs", "list") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let items = fs::list_dir(&path)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|d| Val::Str(d.name))
                            .collect();
                        Ok(Val::List(items))
                    }

                    // ─── FileKit ───
                    ("FileKit", "selected") => Ok(Val::Str(self.last_picked.clone())),
                    ("FileKit", "read") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Str(fs::read_to_string(&path).unwrap_or_default()))
                    }
                    ("FileKit", "write") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let txt = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let norm = fs::normalize_path("/", &path);
                        let ok = fs::write_file(&norm, txt.as_bytes()).is_ok();
                        if ok { persist::mark_dirty(); }
                        Ok(Val::Bool(ok))
                    }
                    ("FileKit", "append") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let extra = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let norm = fs::normalize_path("/", &path);
                        let mut cur = fs::read_to_string(&norm).unwrap_or_default();
                        cur.push_str(&extra);
                        let ok = fs::write_file(&norm, cur.as_bytes()).is_ok();
                        if ok { persist::mark_dirty(); }
                        Ok(Val::Bool(ok))
                    }
                    ("FileKit", "exists") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(fs::exists(&fs::normalize_path("/", &path))))
                    }
                    ("FileKit", "delete") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let ok = fs::remove(&fs::normalize_path("/", &path)).is_ok();
                        if ok { persist::mark_dirty(); }
                        Ok(Val::Bool(ok))
                    }
                    ("FileKit", "list") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_else(|| String::from("/Users/orbyt"));
                        let items = fs::list_dir(&fs::normalize_path("/", &path))
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|d| !d.name.starts_with('.'))
                            .map(|d| Val::Str(d.name))
                            .collect();
                        Ok(Val::List(items))
                    }
                    ("FileKit", "name") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Str(String::from(path.rsplit('/').next().unwrap_or(&path))))
                    }
                    ("FileKit", "size") => {
                        let path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Int(fs::read_file(&fs::normalize_path("/", &path)).map(|b| b.len() as i64).unwrap_or(0)))
                    }

                    // ─── SystemKit ───
                    ("SystemKit", "os") => Ok(Val::Str(orbyt_kernel::version::full_name())),
                    ("SystemKit", "cpu") => Ok(Val::Str(String::from(io::cpu_info().brand_str()))),
                    ("SystemKit", "cores") => Ok(Val::Int(io::cpu_info().logical_cores as i64)),
                    ("SystemKit", "ram_total") => Ok(Val::Int((memory::stats().total_ram_bytes / (1024 * 1024)) as i64)),
                    ("SystemKit", "ram_used") | ("SystemKit", "heap_used") => {
                        Ok(Val::Int((memory::stats().heap_used_bytes / (1024 * 1024)).max(1) as i64))
                    }
                    ("SystemKit", "heap_total") => Ok(Val::Int((memory::stats().heap_total_bytes / (1024 * 1024)) as i64)),
                    ("SystemKit", "uptime") => Ok(Val::Int((timer::uptime_ms() / 1000) as i64)),
                    ("SystemKit", "time") => {
                        let dt = rtc::read_datetime();
                        Ok(Val::Str(format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)))
                    }
                    ("SystemKit", "date") => {
                        let dt = rtc::read_datetime();
                        Ok(Val::Str(format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day)))
                    }
                    ("SystemKit", "user") => Ok(Val::Str(if p.user_name.is_empty() { String::from("orbyt") } else { p.user_name })),
                    ("SystemKit", "hostname") => Ok(Val::Str(if p.computer_name.is_empty() { String::from("OrbytOS") } else { p.computer_name })),
                    ("SystemKit", "lang") => Ok(Val::Str(String::from(p.lang.code()))),
                    ("SystemKit", "theme") => Ok(Val::Str(String::from(match self.cur_theme.get() {
                        ThemeMode::Dark => "dark",
                        ThemeMode::Light => "light",
                    }))),
                    ("SystemKit", "wifi") => Ok(Val::Bool(!p.airplane_mode && p.wifi_enabled && orbyt_kernel::net::wifi::link_up())),
                    ("SystemKit", "bluetooth") => Ok(Val::Bool(p.bt_enabled)),
                    ("SystemKit", "volume") => Ok(Val::Int(p.volume as i64)),
                    ("SystemKit", "muted") => Ok(Val::Bool(p.muted)),
                    ("SystemKit", "brightness") => Ok(Val::Int(p.brightness as i64)),
                    ("SystemKit", "screen_w") => Ok(Val::Int(self.last_screen.get().0 as i64)),
                    ("SystemKit", "screen_h") => Ok(Val::Int(self.last_screen.get().1 as i64)),

                    // ─── ControlKit (1 permiso inicial cubre todas las acciones) ───
                    ("ControlKit", "allowed") => Ok(Val::Bool(has_perm(&self.app_id, PERM_CONTROL))),
                    ("ControlKit", "request") => {
                        if has_perm(&self.app_id, PERM_CONTROL) {
                            Ok(Val::Bool(true))
                        } else {
                            if self.pending_perm.is_none() {
                                self.pending_perm = Some(PendingPermission {
                                    perm_bit: PERM_CONTROL,
                                    kit_badge: String::from("ControlKit"),
                                    title: String::from("Permiso de Control del Sistema"),
                                    desc: format!("'{}' solicita permiso para ajustar volumen, brillo y controles del sistema.", self.app_name),
                                    deferred: None,
                                });
                            }
                            Ok(Val::Bool(false))
                        }
                    }
                    ("ControlKit", "volume_up") => {
                        let step = evals.first().map(|v| v.as_int()).unwrap_or(10);
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere ajustar el volumen y controles del sistema.", PendingKitCall::VolUp(step)).unwrap_or(Val::Int(p.volume as i64)))
                    }
                    ("ControlKit", "volume_down") => {
                        let step = evals.first().map(|v| v.as_int()).unwrap_or(10);
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere ajustar el volumen y controles del sistema.", PendingKitCall::VolDown(step)).unwrap_or(Val::Int(p.volume as i64)))
                    }
                    ("ControlKit", "set_volume") => {
                        let v = evals.first().map(|x| x.as_int()).unwrap_or(50);
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere fijar el volumen del sistema.", PendingKitCall::SetVol(v)).unwrap_or(Val::Int(p.volume as i64)))
                    }
                    ("ControlKit", "mute") => {
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere silenciar el audio del sistema.", PendingKitCall::Mute(true)).unwrap_or(Val::Bool(p.muted)))
                    }
                    ("ControlKit", "unmute") => {
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere reactivar el audio del sistema.", PendingKitCall::Mute(false)).unwrap_or(Val::Bool(p.muted)))
                    }
                    ("ControlKit", "toggle_mute") => {
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere silenciar o activar el sonido.", PendingKitCall::ToggleMute).unwrap_or(Val::Bool(p.muted)))
                    }
                    ("ControlKit", "brightness_up") => {
                        let step = evals.first().map(|v| v.as_int()).unwrap_or(10);
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere subir el brillo de pantalla.", PendingKitCall::BrightUp(step)).unwrap_or(Val::Int(p.brightness as i64)))
                    }
                    ("ControlKit", "brightness_down") => {
                        let step = evals.first().map(|v| v.as_int()).unwrap_or(10);
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere bajar el brillo de pantalla.", PendingKitCall::BrightDown(step)).unwrap_or(Val::Int(p.brightness as i64)))
                    }
                    ("ControlKit", "set_brightness") => {
                        let b = evals.first().map(|x| x.as_int()).unwrap_or(80);
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere ajustar el brillo.", PendingKitCall::SetBright(b)).unwrap_or(Val::Int(p.brightness as i64)))
                    }
                    ("ControlKit", "lock") => {
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere bloquear la pantalla.", PendingKitCall::LockScreen).unwrap_or(Val::Bool(false)))
                    }
                    ("ControlKit", "set_theme") => {
                        let s = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let tm = if s.eq_ignore_ascii_case("light") || s.eq_ignore_ascii_case("claro") {
                            ThemeMode::Light
                        } else {
                            ThemeMode::Dark
                        };
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere cambiar el tema visual.", PendingKitCall::SetTheme(tm)).unwrap_or(Val::Bool(false)))
                    }
                    ("ControlKit", "toggle_wifi") => {
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere activar o desactivar el Wi-Fi.", PendingKitCall::ToggleWifi).unwrap_or(Val::Bool(p.wifi_enabled)))
                    }
                    ("ControlKit", "toggle_bluetooth") => {
                        Ok(self.check_or_prompt(PERM_CONTROL, "ControlKit", "Permiso de Control del Sistema", "quiere activar o desactivar Bluetooth.", PendingKitCall::ToggleBt).unwrap_or(Val::Bool(p.bt_enabled)))
                    }

                    // ─── NotificationKit ───
                    ("NotificationKit", "allowed") => Ok(Val::Bool(has_perm(&self.app_id, PERM_NOTIFY))),
                    ("NotificationKit", "request") => {
                        if has_perm(&self.app_id, PERM_NOTIFY) {
                            Ok(Val::Bool(true))
                        } else {
                            if self.pending_perm.is_none() {
                                self.pending_perm = Some(PendingPermission {
                                    perm_bit: PERM_NOTIFY,
                                    kit_badge: String::from("NotificationKit"),
                                    title: String::from("Permiso de Notificaciones"),
                                    desc: format!("'{}' quiere enviarte notificaciones en el escritorio.", self.app_name),
                                    deferred: None,
                                });
                            }
                            Ok(Val::Bool(false))
                        }
                    }
                    ("NotificationKit", "send") | ("NotificationKit", "notify") => {
                        let title = evals.first().map(|v| v.as_string()).unwrap_or_else(|| String::from("Notificación"));
                        let body = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let kind = evals.get(2).map(|v| v.as_string()).unwrap_or_else(|| String::from("info"));
                        Ok(self
                            .check_or_prompt(
                                PERM_NOTIFY,
                                "NotificationKit",
                                "Permiso de Notificaciones",
                                "quiere enviarte notificaciones en el escritorio.",
                                PendingKitCall::Notify { title, body, kind },
                            )
                            .unwrap_or(Val::Int(0)))
                    }
                    ("NotificationKit", "count") => Ok(Val::Int(crate::notifications::count() as i64)),
                    ("NotificationKit", "unread") => Ok(Val::Int(crate::notifications::unread_count() as i64)),
                    ("NotificationKit", "dnd") => Ok(Val::Bool(crate::notifications::is_dnd())),
                    ("NotificationKit", "last_id") => Ok(Val::Int(self.last_notif_id)),
                    ("NotificationKit", "clear") => {
                        crate::notifications::clear_for_app(&self.app_id);
                        Ok(Val::Bool(true))
                    }

                    // ─── EmojiKit ───
                    // Selector de emojis del sistema: el emoji elegido se escribe en el campo
                    // con foco de la app y además queda disponible en EmojiKit.picked().
                    ("EmojiKit", "open") | ("EmojiKit", "picker") | ("EmojiKit", "show") => {
                        crate::emojikit::open(&self.app_id);
                        Ok(Val::Bool(true))
                    }
                    ("EmojiKit", "close") => {
                        crate::emojikit::close();
                        Ok(Val::Bool(true))
                    }
                    ("EmojiKit", "is_open") => Ok(Val::Bool(crate::emojikit::is_open())),
                    ("EmojiKit", "picked") => Ok(Val::Str(
                        crate::emojikit::take_pick(&self.app_id).map(String::from).unwrap_or_default(),
                    )),
                    ("EmojiKit", "search") => {
                        let q = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let max = evals.get(1).map(|v| v.as_int()).unwrap_or(40).clamp(1, 400) as usize;
                        Ok(Val::List(
                            orbyt_gfx::emoji::search(&q, max)
                                .into_iter()
                                .filter_map(orbyt_gfx::emoji::entry)
                                .map(|(c, _, _)| Val::Str(String::from(c)))
                                .collect(),
                        ))
                    }
                    ("EmojiKit", "categories") => Ok(Val::List(
                        orbyt_gfx::emoji::categories().iter().map(|c| Val::Str(String::from(*c))).collect(),
                    )),
                    ("EmojiKit", "list") => {
                        let want = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let cat = orbyt_gfx::emoji::categories()
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(want.trim()));
                        Ok(Val::List(
                            (0..orbyt_gfx::emoji::count())
                                .filter_map(orbyt_gfx::emoji::entry)
                                .filter(|e| cat.map(|c| e.1 as usize == c).unwrap_or(true))
                                .map(|(c, _, _)| Val::Str(String::from(c)))
                                .collect(),
                        ))
                    }
                    ("EmojiKit", "name") => {
                        let e = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let name = e
                            .chars()
                            .find_map(orbyt_gfx::emoji::index_of)
                            .and_then(orbyt_gfx::emoji::entry)
                            .map(|(_, _, n)| String::from(n))
                            .unwrap_or_default();
                        Ok(Val::Str(name))
                    }
                    ("EmojiKit", "is_emoji") => {
                        let e = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(e.chars().any(orbyt_gfx::emoji::is_emoji)))
                    }
                    ("EmojiKit", "recent") => Ok(Val::List(
                        crate::emojikit::recent().into_iter().map(|c| Val::Str(String::from(c))).collect(),
                    )),
                    ("EmojiKit", "random") => {
                        let n = orbyt_gfx::emoji::count().max(1);
                        let i = (orbyt_kernel::random::u32() as usize) % n;
                        Ok(Val::Str(
                            orbyt_gfx::emoji::entry(i).map(|(c, _, _)| String::from(c)).unwrap_or_default(),
                        ))
                    }
                    ("EmojiKit", "count") => Ok(Val::Int(orbyt_gfx::emoji::count() as i64)),

                    // ─── ZipKit ───
                    // Trabaja en el hilo de la app: AppVault limita qué archivos puede tocar.
                    ("ZipKit", "create") | ("ZipKit", "compress") => {
                        let dest = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let paths: Vec<String> = match evals.get(1) {
                            Some(Val::List(l)) => l.iter().map(|v| v.as_string()).collect(),
                            Some(v) => alloc::vec![v.as_string()],
                            None => Vec::new(),
                        };
                        let r = crate::zipkit::compress(&paths, &dest, &mut |_, _| true);
                        Ok(Val::Bool(self.zip_result(r).is_some()))
                    }
                    ("ZipKit", "extract") => {
                        let zip = fs::normalize_path("/", &evals.first().map(|v| v.as_string()).unwrap_or_default());
                        let dir = match evals.get(1) {
                            Some(v) => v.as_string(),
                            None => String::from(crate::zipkit::parent_dir(&zip)),
                        };
                        let target = crate::zipkit::Target::Into { dir, overwrite: true };
                        let r = crate::zipkit::extract(&zip, "", &[], target, &mut |_, _| true)
                            .and_then(|r| if r.failed == 0 { Ok(r.files) } else { Err(r.first_error) });
                        Ok(Val::Bool(self.zip_result(r).is_some()))
                    }
                    ("ZipKit", "list") => {
                        let zip = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let ix = self.zip_result(crate::zipkit::open(&zip));
                        Ok(Val::List(
                            ix.map(|ix| ix.entries.into_iter().filter(|e| !e.is_dir).map(|e| Val::Str(e.name)).collect())
                                .unwrap_or_default(),
                        ))
                    }
                    ("ZipKit", "read") => {
                        let zip = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let name = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let data = self.zip_result(crate::zipkit::read(&zip, &name)).unwrap_or_default();
                        Ok(Val::Str(String::from_utf8_lossy(&data).into_owned()))
                    }
                    ("ZipKit", "error") => Ok(Val::Str(self.zip_error.clone())),

                    // ─── CameraKit ───
                    // CameraKit depende de la app Cámara: sin ella, todas las llamadas fallan.
                    ("CameraKit", "available") => Ok(Val::Bool(orp::camera_installed())),
                    ("CameraKit", _) if !orp::camera_installed() => {
                        if self.cam_held {
                            self.stop_camera();
                        }
                        Err(String::from(orp::CAMERAKIT_NO_CAMERA))
                    }
                    ("CameraKit", "allowed") => Ok(Val::Bool(has_perm(&self.app_id, PERM_CAMERA))),
                    ("CameraKit", "active") => Ok(Val::Bool(self.cam_held)),
                    ("CameraKit", "request") => {
                        if has_perm(&self.app_id, PERM_CAMERA) {
                            Ok(Val::Bool(true))
                        } else {
                            if self.pending_perm.is_none() {
                                self.pending_perm = Some(PendingPermission {
                                    perm_bit: PERM_CAMERA,
                                    kit_badge: String::from("CameraKit"),
                                    title: String::from("Permiso de Cámara"),
                                    desc: format!("'{}' solicita acceso a la cámara. Se encenderá el indicador verde superior.", self.app_name),
                                    deferred: None,
                                });
                            }
                            Ok(Val::Bool(false))
                        }
                    }
                    ("CameraKit", "start") => {
                        Ok(self.check_or_prompt(PERM_CAMERA, "CameraKit", "Permiso de Cámara", "solicita encender la cámara (luz verde arriba a la derecha).", PendingKitCall::StartCamera).unwrap_or(Val::Bool(false)))
                    }
                    ("CameraKit", "stop") => {
                        self.stop_camera();
                        Ok(Val::Bool(false))
                    }
                    ("CameraKit", "capture") => {
                        let dest = evals.first().map(|v| v.as_string()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| String::from("/Users/orbyt/Downloads/cam_foto.png"));
                        Ok(self.check_or_prompt(PERM_CAMERA, "CameraKit", "Permiso de Cámara", "quiere capturar una foto con la cámara.", PendingKitCall::CaptureCamera(dest)).unwrap_or(Val::Str(String::new())))
                    }

                    // ─── MicroKit ───
                    ("MicroKit", "allowed") => Ok(Val::Bool(has_perm(&self.app_id, PERM_MICRO))),
                    ("MicroKit", "active") => Ok(Val::Bool(self.mic_held)),
                    ("MicroKit", "request") => {
                        if has_perm(&self.app_id, PERM_MICRO) {
                            Ok(Val::Bool(true))
                        } else {
                            if self.pending_perm.is_none() {
                                self.pending_perm = Some(PendingPermission {
                                    perm_bit: PERM_MICRO,
                                    kit_badge: String::from("MicroKit"),
                                    title: String::from("Permiso de Micrófono"),
                                    desc: format!("'{}' solicita acceso al micrófono. Se encenderá el indicador verde superior.", self.app_name),
                                    deferred: None,
                                });
                            }
                            Ok(Val::Bool(false))
                        }
                    }
                    ("MicroKit", "start") => {
                        Ok(self.check_or_prompt(PERM_MICRO, "MicroKit", "Permiso de Micrófono", "solicita activar el micrófono (luz verde arriba a la derecha).", PendingKitCall::StartMicro).unwrap_or(Val::Bool(false)))
                    }
                    ("MicroKit", "stop") => {
                        self.stop_micro();
                        Ok(Val::Bool(false))
                    }
                    ("MicroKit", "level") => {
                        if !self.mic_held {
                            Ok(Val::Int(0))
                        } else {
                            self.poll_mic_level();
                            if self.mic_bridge_live {
                                Ok(Val::Int(self.mic_level))
                            } else {
                                Ok(Val::Int(0))
                            }
                        }
                    }
                    ("MicroKit", "record") => {
                        let dest = evals.first().map(|v| v.as_string()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| String::from("/Users/orbyt/Downloads/audio_grabacion.wav"));
                        Ok(self.check_or_prompt(PERM_MICRO, "MicroKit", "Permiso de Micrófono", "quiere grabar una muestra de audio.", PendingKitCall::RecordMicro(dest)).unwrap_or(Val::Str(String::new())))
                    }

                    // ─── AccountKit (OrbytAccount) ───
                    ("AccountKit", "available") => Ok(Val::Bool(account::signed_in())),
                    ("AccountKit", "signed_in") | ("AccountKit", "authorized") => {
                        Ok(Val::Bool(account::signed_in() && account::grant_for(&self.app_id).is_some()))
                    }
                    ("AccountKit", "id") | ("AccountKit", "user_id") => {
                        let ok = account::signed_in() && account::grant_for(&self.app_id).is_some();
                        Ok(Val::Str(if ok { account::app_scoped_id(&self.app_id) } else { String::new() }))
                    }
                    ("AccountKit", "name") | ("AccountKit", "first_name") | ("AccountKit", "email") | ("AccountKit", "initial") | ("AccountKit", "since") => {
                        let grant = if account::signed_in() { account::grant_for(&self.app_id) } else { None };
                        let prof = account::profile();
                        let v = match (grant, prof) {
                            (Some(g), Some(p)) => match method.as_str() {
                                "name" => p.name,
                                "first_name" => p.first_name(),
                                "email" => if g.share_email { p.email } else { String::new() },
                                "initial" => String::from(p.initial()),
                                _ => g.since,
                            },
                            _ => String::new(),
                        };
                        Ok(Val::Str(v))
                    }
                    ("AccountKit", "signout") | ("AccountKit", "sign_out") | ("AccountKit", "logout") => {
                        account::revoke_grant(&self.app_id);
                        self.push_log(String::from("AccountKit: sesión cerrada en esta app"));
                        Ok(Val::Bool(true))
                    }

                    // ─── PassKit ───
                    ("PassKit", "has_password") => Ok(Val::Bool(prefs::has_password())),
                    ("PassKit", "authenticated") => Ok(Val::Bool(self.pass_authed)),
                    ("PassKit", "lock") => {
                        self.pass_authed = false;
                        Ok(Val::Bool(true))
                    }

                    // ─── KeyChainKit (solo escritura; las apps nunca leen claves) ───
                    ("KeyChainKit", "available") => Ok(Val::Bool(prefs::has_password())),
                    ("KeyChainKit", _) => Err(String::from(
                        "KeyChainKit: por seguridad las apps no pueden ver ni leer contraseñas guardadas",
                    )),

                    // ─── ConsoleKit ───
                    ("ConsoleKit", "allowed") => Ok(Val::Bool(has_perm(&self.app_id, PERM_CONSOLE))),
                    ("ConsoleKit", "request") => {
                        if has_perm(&self.app_id, PERM_CONSOLE) {
                            Ok(Val::Bool(true))
                        } else {
                            if self.pending_perm.is_none() {
                                self.pending_perm = Some(PendingPermission {
                                    perm_bit: PERM_CONSOLE,
                                    kit_badge: String::from("ConsoleKit"),
                                    title: String::from("Permiso de Consola"),
                                    desc: format!(
                                        "'{}' solicita permiso para ejecutar comandos en la consola.",
                                        self.app_name
                                    ),
                                    deferred: None,
                                });
                            }
                            Ok(Val::Bool(false))
                        }
                    }
                    ("ConsoleKit", "run") | ("ConsoleKit", "exec") => {
                        let cmd = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(self
                            .check_or_prompt(
                                PERM_CONSOLE,
                                "ConsoleKit",
                                "Permiso de Consola",
                                "solicita permiso para ejecutar comandos en la consola.",
                                PendingKitCall::ConsoleRun(cmd),
                            )
                            .unwrap_or_else(|| Val::Str(String::new())))
                    }
                    ("ConsoleKit", "last_output") => Ok(Val::Str(self.last_cmd_out.clone())),
                    ("ConsoleKit", "cwd") => Ok(Val::Str(self.console_cwd.clone())),
                    ("ConsoleKit", "clear") => {
                        self.last_cmd_out.clear();
                        Ok(Val::Bool(true))
                    }

                    // ─── JavaKit ───
                    ("JavaKit", "eval") | ("JavaKit", "run") => {
                        let code = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(self.run_js_source(&code))
                    }
                    ("JavaKit", "run_file") => {
                        let raw_path = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let clean = raw_path.trim().trim_start_matches("./");
                        let bytes_opt = self
                            .project_files
                            .get(clean)
                            .or_else(|| self.project_files.get(clean.trim_start_matches('/')))
                            .cloned();
                        if let Some(bytes) = bytes_opt {
                            let code = String::from_utf8_lossy(&bytes).into_owned();
                            Ok(self.run_js_source(&code))
                        } else {
                            let norm = fs::normalize_path("/", &raw_path);
                            if let Ok(code) = fs::read_to_string(&norm) {
                                Ok(self.run_js_source(&code))
                            } else {
                                self.last_js_err = format!("JavaKit: archivo no encontrado '{}'", raw_path);
                                self.push_log(self.last_js_err.clone());
                                Ok(Val::Str(String::new()))
                            }
                        }
                    }
                    ("JavaKit", "call") => {
                        let fn_name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let js_args: Vec<JsVal> = evals.iter().skip(1).map(Self::val_to_js).collect();
                        let prev = self.js.logs().len();
                        let res = self.js.call_fn(&fn_name, js_args);
                        Ok(self.finish_js_result(prev, res))
                    }
                    ("JavaKit", "has") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(self.js.has_global(&name)))
                    }
                    ("JavaKit", "get") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Self::js_to_val(self.js.get_global(&name)))
                    }
                    ("JavaKit", "set") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let val = evals.get(1).map(Self::val_to_js).unwrap_or(JsVal::Undefined);
                        self.js.set_global(&name, val);
                        Ok(Val::Bool(true))
                    }
                    ("JavaKit", "logs") => Ok(Val::Str(self.js.logs().join("\n"))),
                    ("JavaKit", "last_log") => {
                        Ok(Val::Str(self.js.logs().last().cloned().unwrap_or_default()))
                    }
                    ("JavaKit", "last_result") => Ok(Val::Str(self.last_js_res.clone())),
                    ("JavaKit", "last_error") => Ok(Val::Str(self.last_js_err.clone())),
                    ("JavaKit", "reset") => {
                        self.js.reset();
                        self.last_js_res.clear();
                        self.last_js_err.clear();
                        Ok(Val::Bool(true))
                    }

                    // ─── DolphinKit ───
                    ("DolphinKit", "downloads_dir") => Ok(Val::Str(String::from(dolphin::DOWNLOADS_DIR))),
                    ("DolphinKit", "last_error") => Ok(Val::Str(self.last_dl_err.clone())),
                    ("DolphinKit", "last_status") => Ok(Val::Int(self.last_dl_status)),
                    ("DolphinKit", "probe") => {
                        let target = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        match dolphin::probe_url(&target) {
                            Ok((code, _, _, _, _)) => {
                                self.last_dl_status = code as i64;
                                self.last_dl_err.clear();
                                Ok(Val::Int(code as i64))
                            }
                            Err(e) => {
                                self.last_dl_status = 0;
                                self.last_dl_err = e;
                                Ok(Val::Int(0))
                            }
                        }
                    }
                    ("DolphinKit", "download") => {
                        let target = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let custom = evals.get(1).map(|v| v.as_string()).filter(|s| !s.trim().is_empty());
                        if let Some((pkg, bytes)) = orp::build_official_orp(&target) {
                            let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
                            let dl_path = format!("{}/{}.orp", dolphin::DOWNLOADS_DIR, pkg.id);
                            let _ = fs::write_file(&dl_path, &bytes);
                            let _ = orp::install_orp_bytes(&bytes);
                            persist::mark_dirty();
                            self.last_dl_status = 200;
                            self.last_dl_err.clear();
                            self.push_log(format!("DolphinKit: {}.orp instalado ({})", pkg.id, dl_path));
                            return Ok(Val::Str(dl_path));
                        }
                        let resolved_target = dolphin::resolve_external_app(&target)
                            .map(|ext| ext.url)
                            .unwrap_or(target);
                        match dolphin::download_url(&resolved_target, custom.as_deref()) {
                            Ok(res) => {
                                self.last_dl_status = res.status_code as i64;
                                self.last_dl_err.clear();
                                if dolphin::is_orp_file_or_magic(&res.filename, &res.path) {
                                    let _ = orp::install_orp_file(&res.path);
                                }
                                persist::mark_dirty();
                                if res.path.to_ascii_lowercase().ends_with(".png") {
                                    if let Ok(bytes) = fs::read_file(&res.path) {
                                        if let Ok(dec) = decode_png(&bytes) {
                                            self.images.insert(res.path.clone(), (dec.width, dec.height, dec.rgba));
                                        }
                                    }
                                }
                                self.push_log(format!("DolphinKit: {} ({} B)", res.path, res.bytes));
                                Ok(Val::Str(res.path))
                            }
                            Err(e) => {
                                self.last_dl_status = 0;
                                self.last_dl_err = e.clone();
                                self.push_log(format!("DolphinKit error: {}", e));
                                Ok(Val::Str(String::new()))
                            }
                        }
                    }
                    ("DolphinKit", "fetch") => {
                        let target = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let url = dolphin::normalize_url(&target);
                        if !prefs::is_network_allowed() || url.is_empty() {
                            self.last_dl_status = 0;
                            self.last_dl_err = String::from("Red desactivada o URL invalida");
                            return Ok(Val::Str(String::new()));
                        }
                        match net::http_get(&url, 12_000, 512 * 1024) {
                            Ok(resp) => {
                                self.last_dl_status = resp.status_code as i64;
                                self.last_dl_err.clear();
                                Ok(Val::Str(String::from_utf8_lossy(&resp.body).into_owned()))
                            }
                            Err(e) => {
                                self.last_dl_status = 0;
                                self.last_dl_err = e;
                                Ok(Val::Str(String::new()))
                            }
                        }
                    }

                    // ─── EditKit (direct file creation & editing; one-time persistent permission) ───
                    ("EditKit", "allowed") => Ok(Val::Bool(has_perm(&self.app_id, PERM_EDIT))),
                    ("EditKit", "request") => {
                        if has_perm(&self.app_id, PERM_EDIT) {
                            Ok(Val::Bool(true))
                        } else {
                            if self.pending_perm.is_none() {
                                self.pending_perm = Some(PendingPermission {
                                    perm_bit: PERM_EDIT,
                                    kit_badge: String::from("EditKit"),
                                    title: String::from("Permiso de edición de archivos"),
                                    desc: format!(
                                        "'{}' quiere permiso para crear y editar archivos directamente (una sola vez).",
                                        self.app_name
                                    ),
                                    deferred: None,
                                });
                            }
                            Ok(Val::Bool(false))
                        }
                    }
                    ("EditKit", "write") | ("EditKit", "save") | ("EditKit", "create") | ("EditKit", "append") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let content = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let append = method == "append";
                        match validate_edit_path(&raw) {
                            Ok(norm) => Ok(self
                                .check_or_prompt(
                                    PERM_EDIT,
                                    "EditKit",
                                    "Permiso de edición de archivos",
                                    "quiere permiso para crear y editar archivos directamente (una sola vez).",
                                    PendingKitCall::EditWrite {
                                        path: norm,
                                        content,
                                        append,
                                    },
                                )
                                .unwrap_or(Val::Bool(false))),
                            Err(e) => {
                                self.edit_last_err = String::from(e);
                                self.push_log(self.edit_last_err.clone());
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("EditKit", "replace") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let old = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let new = evals.get(2).map(|v| v.as_string()).unwrap_or_default();
                        match validate_edit_path(&raw) {
                            Ok(norm) => Ok(self
                                .check_or_prompt(
                                    PERM_EDIT,
                                    "EditKit",
                                    "Permiso de edición de archivos",
                                    "quiere permiso para crear y editar archivos directamente (una sola vez).",
                                    PendingKitCall::EditReplace {
                                        path: norm,
                                        old,
                                        new,
                                    },
                                )
                                .unwrap_or(Val::Bool(false))),
                            Err(e) => {
                                self.edit_last_err = String::from(e);
                                self.push_log(self.edit_last_err.clone());
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("EditKit", "mkdir") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        match validate_edit_path(&raw) {
                            Ok(norm) => Ok(self
                                .check_or_prompt(
                                    PERM_EDIT,
                                    "EditKit",
                                    "Permiso de edición de archivos",
                                    "quiere permiso para crear y editar archivos directamente (una sola vez).",
                                    PendingKitCall::EditMkdir(norm),
                                )
                                .unwrap_or(Val::Bool(false))),
                            Err(e) => {
                                self.edit_last_err = String::from(e);
                                self.push_log(self.edit_last_err.clone());
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("EditKit", "delete") | ("EditKit", "remove") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        match validate_edit_path(&raw) {
                            Ok(norm) => {
                                if norm == "/" || norm == "/Users" || norm == "/Users/orbyt" {
                                    self.edit_last_err = String::from("EditKit: carpeta protegida");
                                    self.push_log(self.edit_last_err.clone());
                                    return Ok(Val::Bool(false));
                                }
                                Ok(self
                                    .check_or_prompt(
                                        PERM_EDIT,
                                        "EditKit",
                                        "Permiso de edición de archivos",
                                        "quiere permiso para crear y editar archivos directamente (una sola vez).",
                                        PendingKitCall::EditDelete(norm),
                                    )
                                    .unwrap_or(Val::Bool(false)))
                            }
                            Err(e) => {
                                self.edit_last_err = String::from(e);
                                self.push_log(self.edit_last_err.clone());
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("EditKit", "read") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let norm = fs::normalize_path("/Users/orbyt", &raw);
                        Ok(Val::Str(fs::read_to_string(&norm).unwrap_or_default()))
                    }
                    ("EditKit", "exists") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let norm = fs::normalize_path("/Users/orbyt", &raw);
                        Ok(Val::Bool(fs::exists(&norm)))
                    }
                    ("EditKit", "list") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let norm = fs::normalize_path("/Users/orbyt", if raw.trim().is_empty() { "/Users/orbyt" } else { raw.trim() });
                        let items = fs::list_dir(&norm)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|e| !e.name.starts_with('.'))
                            .map(|e| Val::Str(e.name))
                            .collect();
                        Ok(Val::List(items))
                    }
                    ("EditKit", "last_path") => Ok(Val::Str(self.edit_last_path.clone())),
                    ("EditKit", "last_error") => Ok(Val::Str(self.edit_last_err.clone())),

                    // ─── SaveKit (isolated per-app storage; no perms except .orp files) ───
                    ("SaveKit", "dir") => Ok(Val::Str(crate::appvault::ensure_container(&self.app_id))),
                    ("SaveKit", "save") | ("SaveKit", "write") | ("SaveKit", "append") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let content = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let append = method == "append";
                        match resolve_savekit_path(&self.app_id, &name) {
                            Ok((_, full, leaf)) => {
                                if orp::is_orp_filename(&leaf) {
                                    if self.pending_perm.is_none() {
                                        self.pending_perm = Some(PendingPermission {
                                            perm_bit: PERM_SAVE_ORP,
                                            kit_badge: String::from("SaveKit"),
                                            title: String::from("Permiso para archivo .orp"),
                                            desc: format!(
                                                "'{}' quiere guardar el paquete '{}' en su carpeta privada.",
                                                self.app_name, leaf
                                            ),
                                            deferred: Some(PendingKitCall::SaveKitWrite {
                                                name,
                                                content,
                                                append,
                                            }),
                                        });
                                    }
                                    Ok(Val::Bool(false))
                                } else {
                                    Ok(Val::Bool(self.exec_savekit_write(&full, &content, append)))
                                }
                            }
                            Err(e) => {
                                self.savekit_last_err = String::from(e);
                                self.push_log(self.savekit_last_err.clone());
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("SaveKit", "load") | ("SaveKit", "read") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        match resolve_savekit_path(&self.app_id, &name) {
                            Ok((_, full, _)) => Ok(Val::Str(fs::read_to_string(&full).unwrap_or_default())),
                            Err(e) => {
                                self.savekit_last_err = String::from(e);
                                Ok(Val::Str(String::new()))
                            }
                        }
                    }
                    ("SaveKit", "set") => {
                        let raw_key = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let val = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let safe_key: String = raw_key
                            .chars()
                            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                            .collect();
                        let rel = format!("kv_{}.txt", if safe_key.is_empty() { "default" } else { &safe_key });
                        match resolve_savekit_path(&self.app_id, &rel) {
                            Ok((_, full, _)) => Ok(Val::Bool(self.exec_savekit_write(&full, &val, false))),
                            Err(_) => Ok(Val::Bool(false)),
                        }
                    }
                    ("SaveKit", "get") => {
                        let raw_key = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let def_v = evals.get(1).map(|v| v.as_string()).unwrap_or_default();
                        let safe_key: String = raw_key
                            .chars()
                            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                            .collect();
                        let rel = format!("kv_{}.txt", if safe_key.is_empty() { "default" } else { &safe_key });
                        match resolve_savekit_path(&self.app_id, &rel) {
                            Ok((_, full, _)) => Ok(Val::Str(fs::read_to_string(&full).unwrap_or(def_v))),
                            Err(_) => Ok(Val::Str(def_v)),
                        }
                    }
                    ("SaveKit", "exists") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        match resolve_savekit_path(&self.app_id, &name) {
                            Ok((_, full, _)) => Ok(Val::Bool(fs::exists(&full))),
                            Err(_) => Ok(Val::Bool(false)),
                        }
                    }
                    ("SaveKit", "delete") | ("SaveKit", "remove") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        match resolve_savekit_path(&self.app_id, &name) {
                            Ok((_, full, _)) => {
                                let ok = fs::remove(&full).is_ok();
                                if ok {
                                    persist::mark_dirty();
                                }
                                Ok(Val::Bool(ok))
                            }
                            Err(_) => Ok(Val::Bool(false)),
                        }
                    }
                    ("SaveKit", "list") => {
                        let clean_app = orp::sanitize_id(&self.app_id);
                        let dir = format!("{}/{}", APPDATA_ROOT, clean_app);
                        let items = fs::list_dir(&dir)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|e| !e.name.starts_with('.'))
                            .map(|e| Val::Str(e.name))
                            .collect();
                        Ok(Val::List(items))
                    }
                    ("SaveKit", "clear") => {
                        let clean_app = orp::sanitize_id(&self.app_id);
                        let dir = format!("{}/{}", APPDATA_ROOT, clean_app);
                        let mut removed = 0i64;
                        for ent in fs::list_dir(&dir).unwrap_or_default() {
                            if !ent.is_dir {
                                let p = format!("{}/{}", dir, ent.name);
                                if fs::remove(&p).is_ok() {
                                    removed += 1;
                                }
                            }
                        }
                        if removed > 0 {
                            persist::mark_dirty();
                        }
                        Ok(Val::Int(removed))
                    }
                    ("SaveKit", "last_error") => Ok(Val::Str(self.savekit_last_err.clone())),

                    // ─── AppInstallKit ───
                    ("AppInstallKit", "install") | ("AppInstallKit", "request") => {
                        let source = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(self.open_app_install_modal(&source)))
                    }
                    ("AppInstallKit", "installed") => {
                        let id = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Bool(orp::find_by_id(&id).is_some()))
                    }
                    ("AppInstallKit", "list") => {
                        let ids = orp::installed_apps()
                            .into_iter()
                            .map(|a| Val::Str(a.id))
                            .collect();
                        Ok(Val::List(ids))
                    }
                    ("AppInstallKit", "last_status") => Ok(Val::Str(self.last_install_status.clone())),
                    ("AppInstallKit", "last_app") => Ok(Val::Str(self.last_installed_app.clone())),

                    // ─── LiquidKit ───
                    ("LiquidKit", "available") | ("LiquidKit", "glass") => Ok(Val::Bool(crate::liquidkit::glass_allowed())),
                    ("LiquidKit", "motion") => Ok(Val::Bool(crate::liquidkit::motion_allowed())),
                    ("LiquidKit", "animating") => Ok(Val::Bool(crate::liquidkit::animating_here())),
                    ("LiquidKit", "version") => Ok(Val::Str(String::from("1.0"))),

                    // ─── ClipboardKit ───
                    ("ClipboardKit", "copy") | ("ClipboardKit", "set") => {
                        let s = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        crate::clipboard::set_text(&s);
                        Ok(Val::Bool(true))
                    }
                    ("ClipboardKit", "paste") | ("ClipboardKit", "get") => {
                        Ok(Val::Str(crate::clipboard::get_text()))
                    }
                    ("ClipboardKit", "has") => Ok(Val::Bool(crate::clipboard::has_text())),

                    // ─── NetKit ───
                    // NetKit.get(url [, cabeceras])
                    // NetKit.post(url, cuerpo [, cabeceras])            (texto plano por defecto)
                    // NetKit.put / patch (url, cuerpo [, cabeceras])
                    // NetKit.delete / head / options (url [, cabeceras])
                    // NetKit.request(metodo, url [, cuerpo [, cabeceras]])  cualquier método
                    // NetKit.json(metodo, url [, cuerpo [, cabeceras]])     cuerpo JSON
                    // cabeceras: "Nombre: valor" (varias separadas por saltos de línea) o lista.
                    // Tras la petición: status(), headers(), header(nombre), error(), final_url().
                    ("NetKit", m @ ("get" | "post" | "put" | "patch" | "delete" | "head" | "options" | "request" | "json")) => {
                        let arg = |i: usize| evals.get(i);
                        let (method, rest) = match m {
                            "request" | "json" => (arg(0).map(|v| v.as_string()).unwrap_or_default(), 1),
                            other => (other.to_ascii_uppercase(), 0),
                        };
                        let url_arg = arg(rest).map(|v| v.as_string()).unwrap_or_default();
                        let with_body = matches!(m, "post" | "put" | "patch" | "request" | "json");
                        let body = if with_body { arg(rest + 1).map(|v| v.as_string()) } else { None };
                        let hdr_val = if with_body { arg(rest + 2) } else { arg(rest + 1) };
                        let mut hdrs = netkit_headers(hdr_val);
                        let has_ct = hdrs.iter().any(|h| h.to_ascii_lowercase().starts_with("content-type:"));
                        if body.is_some() && !has_ct {
                            hdrs.push(String::from(if m == "json" {
                                "Content-Type: application/json; charset=utf-8"
                            } else if m == "request" {
                                "Content-Type: application/octet-stream"
                            } else {
                                "Content-Type: text/plain; charset=utf-8"
                            }));
                        }
                        self.last_net_headers.clear();
                        self.last_net_url.clear();
                        let method = method.trim().to_ascii_uppercase();
                        if method.is_empty() || method.len() > 24 || !method.bytes().all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_') {
                            self.last_dl_status = 0;
                            self.last_dl_err = format!("Método HTTP no válido: {}", method);
                            return Ok(Val::Str(String::new()));
                        }
                        let url = dolphin::normalize_url(&url_arg);
                        if !prefs::is_network_allowed() || !net::is_ready() || url.is_empty() {
                            self.last_dl_status = 0;
                            self.last_dl_err = String::from("Red desactivada o URL invalida");
                            return Ok(Val::Str(String::new()));
                        }
                        let mut extra = String::new();
                        for h in &hdrs {
                            extra.push_str(h);
                            extra.push_str("\r\n");
                        }
                        match net::http::http_request(&method, &url, &extra, body.as_deref().map(|b| b.as_bytes()), 15_000, 1024 * 1024) {
                            Ok(resp) => {
                                self.last_dl_status = resp.status_code as i64;
                                self.last_dl_err.clear();
                                self.last_net_url = resp.final_url.clone();
                                self.last_net_headers = resp.headers.clone();
                                Ok(Val::Str(String::from_utf8_lossy(&resp.body).into_owned()))
                            }
                            Err(e) => {
                                self.last_dl_status = 0;
                                self.last_dl_err = e;
                                Ok(Val::Str(String::new()))
                            }
                        }
                    }
                    ("NetKit", "status") => Ok(Val::Int(self.last_dl_status)),
                    ("NetKit", "error") => Ok(Val::Str(self.last_dl_err.clone())),
                    ("NetKit", "final_url") => Ok(Val::Str(self.last_net_url.clone())),
                    ("NetKit", "headers") => Ok(Val::List(
                        self.last_net_headers.iter().map(|(k, v)| Val::Str(format!("{}: {}", k, v))).collect(),
                    )),
                    ("NetKit", "header") => {
                        let name = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Str(
                            self.last_net_headers
                                .iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case(name.trim()))
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default(),
                        ))
                    }

                    // ─── RionKit ───
                    ("RionKit", "ask") => {
                        let prompt = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        Ok(Val::Str(crate::rion::ask(0x5249_4F4E_u64, &prompt)))
                    }
                    ("RionKit", "linked") => Ok(Val::Bool(crate::rion::is_linked())),

                    // ─── AudioxKit (playback inside app OR open in Audiox player) ───
                    ("AudioxKit", "play") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            audiox::toggle_play();
                            return Ok(Val::Bool(audiox::is_playing()));
                        }
                        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                            match audiox::play_url(trimmed) {
                                Ok(t) => {
                                    self.push_log(format!("AudioxKit: stream {}", t));
                                    return Ok(Val::Bool(true));
                                }
                                Err(e) => {
                                    self.push_log(format!("AudioxKit error: {}", e));
                                    return Ok(Val::Bool(false));
                                }
                            }
                        }
                        let clean_proj = trimmed.trim_start_matches("./").trim_start_matches('/');
                        if let Some(bytes) = self.project_files.get(clean_proj).cloned() {
                            match audiox::play_bytes(clean_proj, clean_proj, &bytes) {
                                Ok(t) => {
                                    self.push_log(format!("AudioxKit: {}", t));
                                    return Ok(Val::Bool(true));
                                }
                                Err(e) => {
                                    self.push_log(format!("AudioxKit error: {}", e));
                                    return Ok(Val::Bool(false));
                                }
                            }
                        }
                        let norm = fs::normalize_path("/Users/orbyt", trimmed);
                        match audiox::play_file(&norm) {
                            Ok(t) => {
                                self.push_log(format!("AudioxKit: reproduciendo {}", t));
                                Ok(Val::Bool(true))
                            }
                            Err(e) => {
                                self.push_log(format!("AudioxKit error: {}", e));
                                Ok(Val::Bool(false))
                            }
                        }
                    }
                    ("AudioxKit", "open") => {
                        let raw = evals.first().map(|v| v.as_string()).unwrap_or_default();
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            self.pending_action = Some(AppAction::OpenApp(AppId::Audiox));
                            return Ok(Val::Bool(true));
                        }
                        let clean_proj = trimmed.trim_start_matches("./").trim_start_matches('/');
                        let target_path = if let Some(bytes) = self.project_files.get(clean_proj).cloned() {
                            let leaf = clean_proj.rsplit('/').next().unwrap_or("audio.mp3");
                            match resolve_savekit_path(&self.app_id, leaf) {
                                Ok((_, full, _)) => {
                                    let _ = fs::write_file(&full, &bytes);
                                    persist::mark_dirty();
                                    full
                                }
                                Err(_) => fs::normalize_path("/Users/orbyt", trimmed),
                            }
                        } else {
                            fs::normalize_path("/Users/orbyt", trimmed)
                        };
                        self.pending_action = Some(AppAction::OpenAudioFile(target_path.clone()));
                        self.push_log(format!("AudioxKit: abriendo en Audiox {}", target_path));
                        Ok(Val::Bool(true))
                    }
                    ("AudioxKit", "open_player") => {
                        self.pending_action = Some(AppAction::OpenApp(AppId::Audiox));
                        Ok(Val::Bool(true))
                    }
                    ("AudioxKit", "pause") => {
                        audiox::pause();
                        Ok(Val::Bool(true))
                    }
                    ("AudioxKit", "resume") => {
                        audiox::resume();
                        Ok(Val::Bool(true))
                    }
                    ("AudioxKit", "toggle") => {
                        audiox::toggle_play();
                        Ok(Val::Bool(audiox::is_playing()))
                    }
                    ("AudioxKit", "stop") => {
                        audiox::stop();
                        Ok(Val::Bool(true))
                    }
                    ("AudioxKit", "seek") => {
                        let ms = evals.first().map(|v| v.as_int().max(0) as u64).unwrap_or(0);
                        audiox::seek_ms(ms);
                        Ok(Val::Bool(true))
                    }
                    ("AudioxKit", "set_volume") => {
                        let v = evals.first().map(|v| v.as_int().clamp(0, 100) as u8).unwrap_or(80);
                        audiox::set_volume(v);
                        Ok(Val::Int(v as i64))
                    }
                    ("AudioxKit", "volume") => Ok(Val::Int(audiox::snapshot().volume as i64)),
                    ("AudioxKit", "set_loop") => {
                        let b = evals.first().map(|v| v.as_bool()).unwrap_or(false);
                        audiox::set_loop(b);
                        Ok(Val::Bool(b))
                    }
                    ("AudioxKit", "looping") => Ok(Val::Bool(audiox::snapshot().looping)),
                    ("AudioxKit", "tone") | ("AudioxKit", "beep") => {
                        let freq = evals.first().map(|v| v.as_int().clamp(120, 4000) as u32).unwrap_or(880);
                        let ms = evals.get(1).map(|v| v.as_int().clamp(40, 1800) as u64).unwrap_or(160);
                        let ok = audiox::play_tone(freq, ms);
                        self.push_log(format!("AudioxKit: tono {}Hz ({}ms)", freq, ms));
                        Ok(Val::Bool(ok))
                    }
                    ("AudioxKit", "playing") => Ok(Val::Bool(audiox::is_playing())),
                    ("AudioxKit", "paused") => Ok(Val::Bool(audiox::snapshot().paused)),
                    ("AudioxKit", "position") => Ok(Val::Int(audiox::snapshot().pos_ms as i64)),
                    ("AudioxKit", "duration") => Ok(Val::Int(audiox::snapshot().dur_ms as i64)),
                    ("AudioxKit", "track") => Ok(Val::Str(audiox::snapshot().title)),
                    ("AudioxKit", "path") => Ok(Val::Str(audiox::snapshot().path)),
                    ("AudioxKit", "last_error") => Ok(Val::Str(audiox::snapshot().last_error)),

                    // ─── AppInfoKit (window visibility, minimization & active user focus) ───
                    ("AppInfoKit", "minimized") | ("AppInfoKit", "is_minimized") => {
                        Ok(Val::Bool(self.window_info.get().minimized))
                    }
                    ("AppInfoKit", "open") | ("AppInfoKit", "is_open") => {
                        Ok(Val::Bool(self.window_info.get().open))
                    }
                    ("AppInfoKit", "visible") | ("AppInfoKit", "is_visible") => {
                        Ok(Val::Bool(self.window_info.get().visible))
                    }
                    ("AppInfoKit", "focused")
                    | ("AppInfoKit", "is_focused")
                    | ("AppInfoKit", "active")
                    | ("AppInfoKit", "is_active")
                    | ("AppInfoKit", "in_app") => Ok(Val::Bool(self.window_info.get().focused)),
                    ("AppInfoKit", "maximized") | ("AppInfoKit", "is_maximized") => {
                        Ok(Val::Bool(self.window_info.get().maximized))
                    }
                    ("AppInfoKit", "state") => {
                        let i = self.window_info.get();
                        let s = if i.minimized {
                            "minimizada"
                        } else if i.focused {
                            "activa"
                        } else {
                            "abierta"
                        };
                        Ok(Val::Str(String::from(s)))
                    }
                    ("AppInfoKit", "id") => Ok(Val::Str(self.app_id.clone())),
                    ("AppInfoKit", "name") => Ok(Val::Str(self.app_name.clone())),
                    ("AppInfoKit", "width") => Ok(Val::Int(self.window_info.get().width as i64)),
                    ("AppInfoKit", "height") => Ok(Val::Int(self.window_info.get().height as i64)),
                    ("AppInfoKit", "minimized_count") => Ok(Val::Int(self.minimized_count.get())),
                    ("AppInfoKit", "focus_count") => Ok(Val::Int(self.focus_count.get())),

                    _ => Err(format!("Llamada desconocida {}.{}", module, method)),
                };
                drop(_vault);
                kit_res
            }
        }
    }

    fn exec_block(
        &mut self,
        stmts: &[Stmt],
        locals: &mut BTreeMap<String, Val>,
        budget: &mut usize,
    ) -> Result<StmtFlow, String> {
        for s in stmts {
            match self.exec_stmt(s, locals, budget)? {
                StmtFlow::None => {}
                ret @ StmtFlow::Return(_) => return Ok(ret),
            }
        }
        Ok(StmtFlow::None)
    }

    fn exec_stmt(
        &mut self,
        stmt: &Stmt,
        locals: &mut BTreeMap<String, Val>,
        budget: &mut usize,
    ) -> Result<StmtFlow, String> {
        if *budget == 0 {
            return Err(String::from("Limite de ejecucion alcanzado"));
        }
        *budget -= 1;

        match stmt {
            Stmt::Let(name, e) => {
                let v = self.eval(e, locals, budget)?;
                locals.insert(name.clone(), v);
            }
            Stmt::Assign(name, e) => {
                let v = self.eval(e, locals, budget)?;
                self.set_var(name, v, locals);
            }
            Stmt::PlusAssign(name, e) => {
                let rhs = self.eval(e, locals, budget)?;
                let cur = self.get_var(name, locals);
                let next = match (cur, rhs) {
                    (Val::Str(a), b) => Val::Str(format!("{}{}", a, b.as_string())),
                    (a, b) => Val::Int(a.as_int().saturating_add(b.as_int())),
                };
                self.set_var(name, next, locals);
            }
            Stmt::MinusAssign(name, e) => {
                let rhs = self.eval(e, locals, budget)?;
                let cur = self.get_var(name, locals);
                self.set_var(name, Val::Int(cur.as_int().saturating_sub(rhs.as_int())), locals);
            }
            Stmt::If(cond, tb, eb) => {
                if self.eval(cond, locals, budget)?.as_bool() {
                    return self.exec_block(tb, locals, budget);
                } else {
                    return self.exec_block(eb, locals, budget);
                }
            }
            Stmt::While(cond, body) => {
                while self.eval(cond, locals, budget)?.as_bool() {
                    match self.exec_block(body, locals, budget)? {
                        StmtFlow::None => {}
                        ret @ StmtFlow::Return(_) => return Ok(ret),
                    }
                }
            }
            Stmt::For(var, iter_e, body) => {
                let items = match self.eval(iter_e, locals, budget)? {
                    Val::List(v) => v,
                    _ => Vec::new(),
                };
                for item in items {
                    locals.insert(var.clone(), item);
                    match self.exec_block(body, locals, budget)? {
                        StmtFlow::None => {}
                        ret @ StmtFlow::Return(_) => return Ok(ret),
                    }
                }
            }
            Stmt::Return(e) => {
                let v = match e {
                    Some(ex) => self.eval(ex, locals, budget)?,
                    None => Val::Int(0),
                };
                return Ok(StmtFlow::Return(v));
            }
            Stmt::Expr(e) => {
                let _ = self.eval(e, locals, budget)?;
            }
        }
        Ok(StmtFlow::None)
    }

    // ───────────────────────────── UI Renderer ─────────────────────────────

    pub fn render(&mut self, canvas: &mut Canvas, rect: Rect, theme: &Theme, blink_on: bool) {
        let _vault = crate::appvault::enter(&self.app_id);
        self.hits.borrow_mut().clear();
        self.button_bodies.borrow_mut().clear();
        self.last_screen.set((canvas.width as i32, canvas.height as i32));
        self.last_rect.set(rect);
        self.cur_theme.set(theme.mode);

        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        if let Some(err) = &self.error {
            fill_rounded_rect(
                canvas,
                rect.x + 12,
                rect.y + 12,
                (rect.w - 24).max(40),
                56,
                8,
                Color::rgba(220, 38, 38, 40),
            );
            stroke_rounded_rect(
                canvas,
                rect.x + 12,
                rect.y + 12,
                (rect.w - 24).max(40),
                56,
                8,
                Color::rgb(248, 113, 113),
            );
            draw_text(canvas, rect.x + 24, rect.y + 22, "Error en OrbytScript", FontStyle::Ui14Bold, Color::rgb(248, 113, 113));
            draw_text_clipped(canvas, rect.x + 24, rect.y + 42, rect.w - 48, err, FontStyle::Ui12, theme.text_primary);
            return;
        }

        let nodes = self.ui_nodes.clone();
        let locals = BTreeMap::new();
        let mut budget = 6000usize;

        // OrbytStyle: new frame
        self.prev_rects = core::mem::take(&mut self.cur_rects);
        self.elem_seq = 0;
        self.anc.clear();
        self.anc_st.clear();
        self.dry = 0;
        self.cur_mods = (Vec::new(), None);
        self.child_pos = (0, 1);
        let (app_st, app_cls) = self.style_elem("app", Vec::new(), 0, theme);
        if !app_st.map.is_empty() {
            let bg = app_st.fill("background", Fill::Solid(theme.window_bg), theme);
            if !matches!(bg, Fill::Solid(c) if c == theme.window_bg) {
                canvas.push_clip(rect);
                match &bg {
                    Fill::Image(p, m) => {
                        let (p, m) = (p.clone(), m.clone());
                        self.draw_bg_image(canvas, rect, &p, &m);
                    }
                    f => ost::fill_box(canvas, rect.x, rect.y, rect.w, rect.h, 0, f),
                }
                if let Some(img) = app_st.get("background-image") {
                    if let Some(Fill::Image(p, m)) = ost::parse_fill(img, theme, &app_st) {
                        let mode = app_st.get("background-size").map(String::from).unwrap_or(m);
                        self.draw_bg_image(canvas, rect, &p, &mode);
                    }
                }
                canvas.pop_clip();
            }
        }

        canvas.push_clip(rect);
        let (pt, pr, pb, pl) = app_st.pad((14, 14, 14, 14));
        let gap = app_st.int("gap", 8);
        let mut inner_w = (rect.w - pl - pr).max(60);
        let mut ix = rect.x + pl;
        if let Some(mw) = app_st.len_of("max-width", inner_w) {
            if mw < inner_w {
                ix += (inner_w - mw) / 2;
                inner_w = mw;
            }
        }
        let mut cy = rect.y + pt - self.scroll_y;
        let start_y = cy;
        self.push_anc("app", &app_cls, 0, &app_st);
        let n = nodes.len();
        for (i, node) in nodes.iter().enumerate() {
            self.child_pos = (i, n);
            let used = self.render_node(canvas, ix, cy, inner_w, node, &locals, theme, blink_on, &mut budget);
            if used > 0 {
                cy += used + gap;
            }
        }
        self.pop_anc();

        let total_h = (cy - start_y) + pt + pb;
        self.max_scroll.set((total_h - rect.h).max(0));

        if let Some((msg, ts)) = self.toast_msg.clone() {
            if timer::uptime_ms().saturating_sub(ts) < 3500 {
                let tw = (measure_text(&msg, FontStyle::Ui12).0 + 28).clamp(80, (rect.w - 24).max(80));
                let tx = rect.x + (rect.w - tw) / 2;
                let ty = rect.bottom() - 40;
                draw_soft_shadow(canvas, tx, ty, tw, 28, 14, 10, 90);
                fill_rounded_rect(canvas, tx, ty, tw, 28, 14, Color::rgba(20, 24, 34, 232));
                stroke_rounded_rect(canvas, tx, ty, tw, 28, 14, theme.accent);
                draw_text_clipped(canvas, tx + 14, ty + 6, tw - 28, &msg, FontStyle::Ui12, Color::WHITE);
            } else {
                self.toast_msg = None;
            }
        }

        if let Some((_, ref fp)) = self.file_picker {
            self.hits.borrow_mut().clear();
            fp.render(canvas, rect, theme);
        } else if let Some(ref pass) = self.pass_modal {
            self.hits.borrow_mut().clear();
            self.render_pass_modal(canvas, rect, pass, theme, blink_on);
        } else if let Some(ref sheet) = self.account_sheet {
            self.hits.borrow_mut().clear();
            self.render_account_sheet(canvas, rect, sheet, theme);
        } else if let Some(ref ks) = self.keychain_sheet {
            self.hits.borrow_mut().clear();
            self.render_keychain_sheet(canvas, rect, ks, theme, blink_on);
        } else if let Some(ref inst) = self.app_install_modal {
            self.hits.borrow_mut().clear();
            inst.render(canvas, rect, theme);
        } else if let Some(perm) = self.pending_perm.clone() {
            self.hits.borrow_mut().clear();
            self.render_permission_modal(canvas, rect, &perm, theme);
        }

        canvas.pop_clip();
    }

    fn render_permission_modal(&self, canvas: &mut Canvas, rect: Rect, perm: &PendingPermission, theme: &Theme) {
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 165));
        let mw = (rect.w - 28).clamp(210, 350);
        let mh = 166;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + (rect.h - mh) / 2;
        fill_rounded_rect(canvas, mx, my, mw, mh, 12, theme.window_bg);
        stroke_rounded_rect(canvas, mx, my, mw, mh, 12, theme.accent);

        // Badge + title
        let bw = measure_text(&perm.kit_badge, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, mx + 14, my + 14, bw, 20, 6, theme.accent.with_alpha(48));
        draw_text(canvas, mx + 21, my + 17, &perm.kit_badge, FontStyle::Ui12, theme.accent);

        draw_text_clipped(canvas, mx + 14, my + 42, mw - 28, &perm.title, FontStyle::Ui14Bold, theme.text_primary);
        // Wrap description over up to 2 lines cleanly
        let line_w = (mw - 28).max(40);
        let words: Vec<&str> = perm.desc.split_whitespace().collect();
        let mut l1 = String::new();
        let mut l2 = String::new();
        for w_s in words {
            let cand = if l1.is_empty() { String::from(w_s) } else { format!("{} {}", l1, w_s) };
            if l2.is_empty() && measure_text(&cand, FontStyle::Ui12).0 <= line_w {
                l1 = cand;
            } else {
                if !l2.is_empty() {
                    l2.push(' ');
                }
                l2.push_str(w_s);
            }
        }
        draw_text_clipped(canvas, mx + 14, my + 68, line_w, &l1, FontStyle::Ui12, theme.text_secondary);
        if !l2.is_empty() {
            draw_text_clipped(canvas, mx + 14, my + 86, line_w, &l2, FontStyle::Ui12, theme.text_secondary);
        }

        let btn_w = (mw - 38) / 2;
        let by = my + mh - 42;
        let deny_r = Rect::new(mx + 14, by, btn_w, 28);
        let allow_r = Rect::new(deny_r.right() + 10, by, btn_w, 28);

        fill_rounded_rect(canvas, deny_r.x, deny_r.y, deny_r.w, deny_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, deny_r.x, deny_r.y, deny_r.w, deny_r.h, 7, theme.divider);
        let dw = measure_text("Denegar", FontStyle::Ui12).0;
        draw_text(canvas, deny_r.x + (deny_r.w - dw) / 2, deny_r.y + 7, "Denegar", FontStyle::Ui12, theme.text_primary);

        fill_rounded_rect(canvas, allow_r.x, allow_r.y, allow_r.w, allow_r.h, 7, theme.accent);
        let aw = measure_text("Permitir", FontStyle::Ui12).0;
        draw_text(canvas, allow_r.x + (allow_r.w - aw) / 2, allow_r.y + 7, "Permitir", FontStyle::Ui12, Color::WHITE);

        let mut hits = self.hits.borrow_mut();
        hits.push(HitTarget { rect: deny_r, action: HitAction::PermDeny });
        hits.push(HitTarget { rect: allow_r, action: HitAction::PermAllow });
    }

    fn pass_modal_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
        let mw = (rect.w - 20).clamp(236, 388);
        let mh = 204;
        let mx = rect.x + (rect.w - mw) / 2;
        let my = rect.y + (rect.h - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);
        let input_r = Rect::new(mx + 16, my + 102, mw - 32, 30);
        let btn_w = (mw - 42) / 2;
        let by = my + mh - 42;
        let cancel_r = Rect::new(mx + 16, by, btn_w, 28);
        let ok_r = Rect::new(cancel_r.right() + 10, by, btn_w, 28);
        (modal, input_r, cancel_r, ok_r)
    }

    fn render_pass_modal(&self, canvas: &mut Canvas, rect: Rect, modal: &PassAuthState, theme: &Theme, blink_on: bool) {
        canvas.fill_rect_alpha(rect.x, rect.y, rect.w, rect.h, Color::rgba(4, 6, 12, 175));
        let (m, input_r, cancel_r, ok_r) = Self::pass_modal_rects(rect);
        let border_col = if modal.no_password {
            Color::rgb(245, 158, 11)
        } else {
            theme.accent
        };

        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 125);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        // Subtle tinted header banner
        fill_rounded_rect(canvas, m.x + 1, m.y + 1, m.w - 2, 82, 12, border_col.with_alpha(26));
        canvas.fill_rect(m.x + 1, m.y + 83, m.w - 2, 1, theme.divider);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, border_col.with_alpha(190));

        // Crisp 48x48 padlock + golden key medallion
        draw_passkit_icon(canvas, m.x + 16, m.y + 18, 48, modal.no_password);

        let tx = m.x + 76;
        let tw = (m.right() - tx - 14).max(70);
        let badge_txt = if modal.no_password { "PassKit • Aviso" } else { "PassKit" };
        let bw = measure_text(badge_txt, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, tx, m.y + 15, bw, 18, 5, border_col.with_alpha(45));
        draw_text(canvas, tx + 7, m.y + 17, badge_txt, FontStyle::Ui12, border_col);

        if modal.no_password {
            draw_text_clipped(canvas, tx, m.y + 38, tw, "Sin contraseña configurada", FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, tx, m.y + 59, tw, "Autenticación bloqueada", FontStyle::Ui12, theme.text_secondary);

            let info_r = Rect::new(m.x + 16, m.y + 96, m.w - 32, 46);
            fill_rounded_rect(canvas, info_r.x, info_r.y, info_r.w, info_r.h, 8, Color::rgba(245, 158, 11, 22));
            stroke_rounded_rect(canvas, info_r.x, info_r.y, info_r.w, info_r.h, 8, Color::rgba(245, 158, 11, 80));
            draw_text_clipped(canvas, info_r.x + 10, info_r.y + 8, info_r.w - 20, "Configura una contraseña en Ajustes → Seguridad", FontStyle::Ui12, theme.text_primary);
            draw_text_clipped(canvas, info_r.x + 10, info_r.y + 25, info_r.w - 20, "para usar PassKit en las aplicaciones.", FontStyle::Ui12, theme.text_muted);

            let close_r = Rect::new(m.x + 16, cancel_r.y, m.w - 32, 28);
            fill_rounded_rect(canvas, close_r.x, close_r.y, close_r.w, close_r.h, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, close_r.x, close_r.y, close_r.w, close_r.h, 7, theme.divider);
            let cw = measure_text("Cerrar", FontStyle::Ui12).0;
            draw_text(canvas, close_r.x + (close_r.w - cw) / 2, close_r.y + 7, "Cerrar", FontStyle::Ui12, theme.text_primary);
        } else {
            draw_text_clipped(canvas, tx, m.y + 38, tw, "Autenticación de usuario", FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(
                canvas,
                tx,
                m.y + 59,
                tw,
                &format!("{}: {}", self.app_name, modal.reason),
                FontStyle::Ui12,
                theme.text_secondary,
            );
            fill_rounded_rect(canvas, input_r.x, input_r.y, input_r.w, input_r.h, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, input_r.x, input_r.y, input_r.w, input_r.h, 7, theme.accent);
            if modal.input.is_empty() {
                draw_text_clipped(canvas, input_r.x + 10, input_r.y + 8, input_r.w - 20, "Introduce tu contraseña...", FontStyle::Ui12, theme.text_muted);
                if blink_on {
                    canvas.fill_rect(input_r.x + 10, input_r.y + 7, 2, 16, theme.accent);
                }
            } else {
                let dots = "•".repeat(modal.input.chars().count());
                draw_text_clipped(canvas, input_r.x + 10, input_r.y + 8, input_r.w - 24, &dots, FontStyle::Ui12, theme.text_primary);
                if blink_on {
                    let dw_s = measure_text(&dots, FontStyle::Ui12).0.min(input_r.w - 24);
                    canvas.fill_rect(input_r.x + 11 + dw_s, input_r.y + 7, 2, 16, theme.accent);
                }
            }
            if let Some(ref err) = modal.error {
                draw_text_clipped(canvas, m.x + 16, input_r.bottom() + 6, m.w - 32, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
            }

            fill_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.divider);
            let cw = measure_text("Cancelar", FontStyle::Ui12).0;
            draw_text(canvas, cancel_r.x + (cancel_r.w - cw) / 2, cancel_r.y + 7, "Cancelar", FontStyle::Ui12, theme.text_primary);

            fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 7, theme.accent);
            let ow = measure_text("Autenticar", FontStyle::Ui12).0;
            draw_text(canvas, ok_r.x + (ok_r.w - ow) / 2, ok_r.y + 7, "Autenticar", FontStyle::Ui12, Color::WHITE);
        }
    }

    fn bind_locals_to_body(locals: &BTreeMap<String, Val>, body: &[Stmt]) -> Vec<Stmt> {
        let mut resolved_body = body.to_vec();
        if !locals.is_empty() {
            let mut prefix = Vec::new();
            for (k, v) in locals {
                let lit = match v {
                    Val::Int(n) => Expr::Int(*n),
                    Val::Bool(b) => Expr::Bool(*b),
                    Val::Str(st) => Expr::Str(st.clone()),
                    Val::List(_) => continue,
                };
                prefix.push(Stmt::Let(k.clone(), lit));
            }
            prefix.extend(resolved_body);
            resolved_body = prefix;
        }
        resolved_body
    }

    // ───────────────────────────── OrbytStyle helpers ─────────────────────────────

    fn style_elem(&mut self, kind: &str, extra: Vec<String>, states: u32, theme: &Theme) -> (Computed, Vec<String>) {
        let (mut classes, inline) = core::mem::take(&mut self.cur_mods);
        classes.extend(extra.into_iter().filter(|s| !s.is_empty()));
        let empty = Computed::default();
        let parent = self.anc_st.last().unwrap_or(&empty);
        let env = Env {
            dark: theme.mode == ThemeMode::Dark,
            width: self.last_rect.get().w,
            overrides: &self.style_overrides,
        };
        let el = ElemCtx { kind, classes: &classes, states, index: self.child_pos.0, count: self.child_pos.1 };
        let st = self.sheet.compute(&el, &self.anc, parent, &env, inline.as_deref());
        (st, classes)
    }

    fn push_anc(&mut self, kind: &str, classes: &[String], states: u32, st: &Computed) {
        self.anc.push(Ancestor { kind: String::from(kind), classes: classes.to_vec(), states });
        self.anc_st.push(st.clone());
    }

    fn pop_anc(&mut self) {
        self.anc.pop();
        self.anc_st.pop();
    }

    fn begin_dry(&mut self, canvas: &mut Canvas) -> (usize, usize) {
        self.dry += 1;
        canvas.push_clip(Rect::new(-30000, -30000, 0, 0));
        (self.hits.borrow().len(), self.button_bodies.borrow().len())
    }

    fn end_dry(&mut self, canvas: &mut Canvas, saved: (usize, usize)) {
        canvas.pop_clip();
        self.dry = self.dry.saturating_sub(1);
        self.hits.borrow_mut().truncate(saved.0);
        self.button_bodies.borrow_mut().truncate(saved.1);
    }

    /// x of a content-sized box (`content_w`) inside `w`, following `align` (when no explicit width).
    fn place(x: i32, w: i32, content_w: i32, st: &Computed) -> i32 {
        if st.has("width") {
            return x;
        }
        match st.align("align", Align::Left) {
            Align::Center => x + ((w - content_w) / 2).max(0),
            Align::Right => x + (w - content_w).max(0),
            _ => x,
        }
    }

    /// Draws shadow, background (color / gradient / image), borders and outline of a box.
    fn draw_box(&mut self, canvas: &mut Canvas, r: Rect, st: &Computed, theme: &Theme, def_fill: Fill, def_border: Option<Color>, def_radius: i32) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let radius = st.radius(def_radius).min(r.w / 2).min(r.h / 2).max(0);
        let sh = st.shadow(theme);
        if let Some(s) = &sh {
            ost::shadow_box(canvas, r.x, r.y, r.w, r.h, radius, s);
        }
        let fill = st.fill("background", def_fill, theme);
        // LiquidKit: `material: glass` (frosted Liquid Glass panel, tinted by
        // `background` if given) or `material: clear` (clear glass lens).
        let material = st.get("material").map(|m| m.trim().to_ascii_lowercase());
        if let Some(m) = material.as_deref().filter(|m| matches!(*m, "glass" | "liquid-glass" | "liquid" | "clear")) {
            let tint = match (&fill, st.get("background").is_some()) {
                (Fill::Solid(c), true) => Some(*c),
                _ => None,
            };
            match (m, tint) {
                ("clear", t) => {
                    let dark = theme.mode == crate::theme::ThemeMode::Dark;
                    let d = if dark { Color::rgba(40, 42, 52, 110) } else { Color::rgba(255, 255, 255, 100) };
                    crate::liquidkit::tinted(canvas, r, radius, t.unwrap_or(d));
                }
                (_, Some(c)) => crate::liquidkit::tinted(canvas, r, radius, c),
                (_, None) => crate::liquidkit::panel(canvas, r, radius, theme),
            }
        } else {
        match &fill {
            Fill::Image(p, m) => {
                let (p, m) = (p.clone(), m.clone());
                self.draw_bg_image(canvas, r, &p, &m);
            }
            f => ost::fill_box(canvas, r.x, r.y, r.w, r.h, radius, f),
        }
        }
        if let Some(img) = st.get("background-image") {
            if let Some(Fill::Image(p, m)) = ost::parse_fill(img, theme, st) {
                let mode = st.get("background-size").map(String::from).unwrap_or(m);
                self.draw_bg_image(canvas, r, &p, &mode);
            } else if let Some(f) = ost::parse_fill(img, theme, st) {
                ost::fill_box(canvas, r.x, r.y, r.w, r.h, radius, &f);
            }
        }
        if let Some(s) = &sh {
            ost::inset_shadow_box(canvas, r.x, r.y, r.w, r.h, radius, s);
        }
        let bc = match def_border {
            Some(d) => Some(st.color("border-color", d, theme)),
            None => st.color_opt("border-color", theme),
        };
        let has_border_color = def_border.is_some() || st.has("border-color");
        let bw = st.int("border-width", if has_border_color { 1 } else { 0 });
        if let Some(c) = bc {
            if bw > 0 {
                ost::stroke_box(canvas, r.x, r.y, r.w, r.h, radius, bw, c);
            }
        }
        for side in ["top", "right", "bottom", "left"] {
            let wk = format!("border-{}-width", side);
            let ck = format!("border-{}-color", side);
            if !st.has(&wk) && !st.has(&ck) {
                continue;
            }
            let sw = st.int(&wk, 1);
            let sc = st.color(&ck, st.line(theme), theme);
            match side {
                "top" => canvas.fill_rect(r.x, r.y, r.w, sw, sc),
                "bottom" => canvas.fill_rect(r.x, r.bottom() - sw, r.w, sw, sc),
                "left" => canvas.fill_rect(r.x, r.y, sw, r.h, sc),
                _ => canvas.fill_rect(r.right() - sw, r.y, sw, r.h, sc),
            }
        }
        let ow = st.int("outline-width", if st.has("outline-color") { 2 } else { 0 });
        if ow > 0 {
            let off = st.int("outline-offset", 2);
            let oc = st.color("outline-color", st.accent(theme), theme);
            ost::stroke_box(canvas, r.x - off - ow, r.y - off - ow, r.w + (off + ow) * 2, r.h + (off + ow) * 2, radius + off + ow, ow, oc);
        }
    }

    /// Background image (PNG from the package or the filesystem): cover, contain, stretch, tile, center.
    fn draw_bg_image(&mut self, canvas: &mut Canvas, r: Rect, path: &str, mode: &str) {
        if self.dry > 0 || r.w <= 0 || r.h <= 0 {
            return;
        }
        if !self.images.contains_key(path) {
            let Some(dec) = fs::read_file(path).ok().and_then(|b| decode_png(&b).ok()) else { return };
            self.images.insert(String::from(path), (dec.width, dec.height, dec.rgba));
        }
        let Some((iw, ih, _)) = self.images.get(path).map(|(a, b, _)| (*a as i32, *b as i32, ())) else { return };
        if iw <= 0 || ih <= 0 {
            return;
        }
        let mode = mode.trim().to_ascii_lowercase();
        let (tw, th) = match mode.as_str() {
            "stretch" | "fill" | "100%" => (r.w, r.h),
            "contain" | "fit" => {
                if r.w * ih > r.h * iw {
                    (iw * r.h / ih, r.h)
                } else {
                    (r.w, ih * r.w / iw)
                }
            }
            "center" | "none" | "repeat" | "tile" => (iw, ih),
            _ => {
                if r.w * ih > r.h * iw {
                    (r.w, ih * r.w / iw)
                } else {
                    (iw * r.h / ih, r.h)
                }
            }
        };
        let (tw, th) = (tw.clamp(1, 2048), th.clamp(1, 2048));
        let key = format!("{}|{}x{}", path, tw, th);
        if !self.bg_cache.borrow().contains_key(&key) {
            let (sw, sh, rgba) = self.images.get(path).cloned().unwrap();
            let scaled = if (sw as i32, sh as i32) == (tw, th) { rgba } else { orbyt_gfx::image::resize_rgba_bilinear(&rgba, sw, sh, tw as u32, th as u32) };
            let mut cache = self.bg_cache.borrow_mut();
            if cache.len() > 24 {
                cache.clear();
            }
            cache.insert(key.clone(), (tw, th, scaled));
        }
        let cache = self.bg_cache.borrow();
        let Some((tw, th, px)) = cache.get(&key) else { return };
        canvas.push_clip(r);
        if matches!(mode.as_str(), "repeat" | "tile") {
            let mut yy = r.y;
            while yy < r.bottom() {
                let mut xx = r.x;
                while xx < r.right() {
                    canvas.blit_rgba(xx, yy, *tw, *th, px);
                    xx += *tw;
                }
                yy += *th;
            }
        } else {
            canvas.blit_rgba(r.x + (r.w - tw) / 2, r.y + (r.h - th) / 2, *tw, *th, px);
        }
        canvas.pop_clip();
    }

    /// Kind name, implicit classes and states of a widget (for selectors).
    fn node_meta(&mut self, node: &UiNode, locals: &BTreeMap<String, Val>, budget: &mut usize) -> (&'static str, Vec<String>, u32) {
        let mut ev = |me: &mut Self, e: &Option<Expr>| -> String {
            e.as_ref().and_then(|ex| me.eval(ex, locals, budget).ok()).map(|v| v.as_string()).unwrap_or_default()
        };
        match node {
            UiNode::VStack { .. } => ("vstack", Vec::new(), 0),
            UiNode::HStack { .. } => ("hstack", Vec::new(), 0),
            UiNode::Grid { .. } => ("grid", Vec::new(), 0),
            UiNode::Card { .. } => ("card", Vec::new(), 0),
            UiNode::Scroll { .. } => ("scroll", Vec::new(), 0),
            UiNode::Title(_) => ("title", Vec::new(), 0),
            UiNode::Text(_) => ("text", Vec::new(), 0),
            UiNode::Muted(_) => ("muted", Vec::new(), 0),
            UiNode::Badge { tone, .. } => {
                let t = ev(self, tone);
                ("badge", alloc::vec![t], 0)
            }
            UiNode::Stat { .. } => ("stat", Vec::new(), 0),
            UiNode::ColorBox { .. } => ("color_box", Vec::new(), 0),
            UiNode::Divider => ("divider", Vec::new(), 0),
            UiNode::Spacer(_) => ("spacer", Vec::new(), 0),
            UiNode::Button { style, .. } => {
                let t = ev(self, style);
                ("button", alloc::vec![t], 0)
            }
            UiNode::ListItem { subtitle, .. } => ("list_item", Vec::new(), if subtitle.is_some() { 0 } else { ost::ST_EMPTY }),
            UiNode::Input { var_name, .. } | UiNode::TextArea { var_name, .. } => {
                let multi = matches!(node, UiNode::TextArea { .. });
                let mut st = 0;
                if self.focused_input.as_deref() == Some(var_name.as_str()) && self.focused_multiline == multi {
                    st |= ost::ST_FOCUS;
                }
                if self.get_var(var_name, locals).as_string().is_empty() {
                    st |= ost::ST_EMPTY;
                }
                (if multi { "textarea" } else { "input" }, Vec::new(), st)
            }
            UiNode::Tabs { .. } => ("tabs", Vec::new(), 0),
            UiNode::Toggle { var_name, .. } => ("toggle", Vec::new(), if self.get_var(var_name, locals).as_bool() { ost::ST_ON } else { 0 }),
            UiNode::Progress(_) => ("progress", Vec::new(), 0),
            UiNode::Slider { .. } => ("slider", Vec::new(), 0),
            UiNode::CameraView(_) => ("camera_view", Vec::new(), if self.cam_held { ost::ST_ON } else { 0 }),
            UiNode::MicMeter => ("mic_meter", Vec::new(), if self.mic_held { ost::ST_ON } else { 0 }),
            UiNode::Image { .. } => ("image", Vec::new(), 0),
            UiNode::If { .. } | UiNode::For { .. } | UiNode::Styled { .. } => ("block", Vec::new(), 0),
        }
    }

    /// Stacks `children` vertically with `gap` (no gap around empty children).
    #[allow(clippy::too_many_arguments)]
    fn render_children(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        y: i32,
        w: i32,
        children: &[UiNode],
        gap: i32,
        locals: &BTreeMap<String, Val>,
        theme: &Theme,
        blink_on: bool,
        budget: &mut usize,
    ) -> i32 {
        let n = children.len();
        let mut cy = y;
        let mut first = true;
        for (i, ch) in children.iter().enumerate() {
            self.child_pos = (i, n);
            let ny = if first { cy } else { cy + gap };
            let h = self.render_node(canvas, x, ny, w, ch, locals, theme, blink_on, budget);
            if h > 0 {
                cy = ny + h;
                first = false;
            }
        }
        (cy - y).max(0)
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_children(
        &mut self,
        canvas: &mut Canvas,
        w: i32,
        children: &[UiNode],
        gap: i32,
        locals: &BTreeMap<String, Val>,
        theme: &Theme,
        budget: &mut usize,
    ) -> i32 {
        let saved = self.begin_dry(canvas);
        let pos = self.child_pos;
        let h = self.render_children(canvas, 0, 0, w, children, gap, locals, theme, false, budget);
        self.child_pos = pos;
        self.end_dry(canvas, saved);
        h
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_node(&mut self, canvas: &mut Canvas, w: i32, node: &UiNode, locals: &BTreeMap<String, Val>, theme: &Theme, budget: &mut usize) -> i32 {
        let saved = self.begin_dry(canvas);
        let h = self.render_node(canvas, 0, 0, w, node, locals, theme, false, budget);
        self.end_dry(canvas, saved);
        h
    }

    /// Text widget (title/text/muted) with wrapping, padding, box and alignment.
    #[allow(clippy::too_many_arguments)]
    fn text_elem(&mut self, canvas: &mut Canvas, x: i32, y: i32, w: i32, raw: &str, st: &Computed, theme: &Theme, def_font: FontStyle, color: Color, def_h: i32) -> i32 {
        let s = st.decorate(raw);
        let font = st.font(def_font);
        let (pt, pr, pb, pl) = st.pad((0, 0, 0, 0));
        let spacing = st.int("letter-spacing", 0);
        let lh = st.int("line-height", font.line_height());
        let inline = st.is("display", "inline") || st.is("display", "inline-block") || st.is("display", "pill");
        let inner_w = (w - pl - pr).max(4);
        let lines: Vec<String> = if st.wraps() {
            ost::wrap_lines(&s, font, spacing, inner_w, st.int("max-lines", 40).max(1) as usize)
        } else {
            alloc::vec![s]
        };
        let content_h = if lines.len() <= 1 {
            if font == def_font && !st.has("line-height") {
                def_h
            } else {
                lh + 2
            }
        } else {
            lines.len() as i32 * lh + 2
        };
        let bh = st.len_of("height", 0).unwrap_or(content_h + pt + pb);
        let text_w = lines.iter().map(|l| ost::text_width(l, font, spacing)).max().unwrap_or(0);
        let (bx, bw) = if inline {
            let bw = (text_w + pl + pr).min(w);
            (Self::place(x, w, bw, st), bw)
        } else {
            (x, w)
        };
        if st.has_box() {
            self.draw_box(canvas, Rect::new(bx, y, bw, bh), st, theme, Fill::None, None, 0);
        }
        let used = bh - pt - pb;
        let vy = match st.get("vertical-align").map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("middle") | Some("center") => (used - content_h) / 2,
            Some("bottom") => used - content_h,
            _ => 0,
        };
        let def_align = Align::Left;
        for (i, l) in lines.iter().enumerate() {
            ost::draw_line(canvas, bx + pl, y + pt + vy + i as i32 * lh, (bw - pl - pr).max(4), l, font, color, st, theme, def_align);
        }
        bh
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        y: i32,
        w: i32,
        node: &UiNode,
        locals: &BTreeMap<String, Val>,
        theme: &Theme,
        blink_on: bool,
        budget: &mut usize,
    ) -> i32 {
        match node {
            UiNode::Styled { classes, inline, node: inner } => {
                let mut cls = Vec::new();
                for c in classes {
                    match c {
                        ClassSpec::Static(s) => cls.push(s.clone()),
                        ClassSpec::Dynamic(e) => {
                            let v = self.eval(e, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                            for p in v.split_whitespace() {
                                cls.push(String::from(p));
                            }
                        }
                    }
                }
                let mut inl = String::new();
                for e in inline {
                    let v = self.eval(e, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                    inl.push_str(&v);
                    inl.push(';');
                }
                self.cur_mods = (cls, if inl.is_empty() { None } else { Some(inl) });
                return self.render_node(canvas, x, y, w, inner, locals, theme, blink_on, budget);
            }
            UiNode::If { cond, then_nodes, else_nodes } => {
                self.cur_mods = (Vec::new(), None);
                let take_then = self.eval(cond, locals, budget).map(|v| v.as_bool()).unwrap_or(false);
                let branch = if take_then { then_nodes } else { else_nodes };
                let pos = self.child_pos;
                let h = self.render_children(canvas, x, y, w, branch, 8, locals, theme, blink_on, budget);
                self.child_pos = pos;
                return h;
            }
            UiNode::For { var_name, iter, body } => {
                self.cur_mods = (Vec::new(), None);
                let items = match self.eval(iter, locals, budget) {
                    Ok(Val::List(v)) => v,
                    _ => Vec::new(),
                };
                let n = items.len().min(64);
                let mut sub_locals = locals.clone();
                let mut cy = y;
                for (idx, item) in items.into_iter().take(64).enumerate() {
                    sub_locals.insert(var_name.clone(), item);
                    for ch in body {
                        self.child_pos = (idx, n);
                        let ny = if cy > y { cy + 6 } else { cy };
                        let h = self.render_node(canvas, x, ny, w, ch, &sub_locals, theme, blink_on, budget);
                        if h > 0 {
                            cy = ny + h;
                        }
                    }
                }
                return (cy - y).max(0);
            }
            _ => {}
        }

        let (kind, extra, mut states) = self.node_meta(node, locals, budget);
        // :hover / :active use the element's rectangle from the previous frame.
        let seq = if self.dry == 0 {
            let s = self.elem_seq;
            self.elem_seq += 1;
            Some(s)
        } else {
            None
        };
        if let Some(s) = seq {
            if self.sheet.uses_hover && self.window_info.get().focused {
                if let Some(r) = self.prev_rects.get(s) {
                    let (mx, my) = orbyt_kernel::ps2::current_mouse_pos();
                    if r.contains(mx, my) {
                        states |= ost::ST_HOVER;
                        if orbyt_kernel::ps2::mouse_left_down() {
                            states |= ost::ST_ACTIVE;
                        }
                    }
                }
            }
        }
        let (st, classes) = self.style_elem(kind, extra, states, theme);
        if st.hidden() {
            return 0;
        }
        let (mt, mr, mb, ml) = st.margin();
        let avail = (w - ml - mr).max(8);
        let mut bw = st.len_of("width", avail).unwrap_or(avail);
        if let Some(m) = st.len_of("max-width", avail) {
            bw = bw.min(m);
        }
        if let Some(m) = st.len_of("min-width", avail) {
            bw = bw.max(m);
        }
        let bw = bw.clamp(4, avail.max(4));
        let bx = x + ml
            + match st.align("align", Align::Left) {
                Align::Center => (avail - bw) / 2,
                Align::Right => avail - bw,
                _ => 0,
            };
        let invisible = st.invisible();
        let saved = if invisible { Some(self.begin_dry(canvas)) } else { None };
        let mut h = self.render_elem(canvas, bx, y + mt, bw, node, &st, kind, &classes, states, locals, theme, blink_on, budget);
        if let Some(m) = st.len_of("min-height", 0) {
            h = h.max(m);
        }
        if let Some(sv) = saved {
            self.end_dry(canvas, sv);
        }
        if let Some(s) = seq {
            if self.cur_rects.len() <= s {
                self.cur_rects.resize(s + 1, Rect::new(0, 0, 0, 0));
            }
            self.cur_rects[s] = Rect::new(bx, y + mt, bw, h);
        }
        if h == 0 && mt == 0 && mb == 0 {
            0
        } else {
            h + mt + mb
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_elem(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        y: i32,
        w: i32,
        node: &UiNode,
        st: &Computed,
        kind: &str,
        classes: &[String],
        states: u32,
        locals: &BTreeMap<String, Val>,
        theme: &Theme,
        blink_on: bool,
        budget: &mut usize,
    ) -> i32 {
        match node {
            UiNode::Spacer(px) => st.int("height", *px),
            UiNode::Divider => {
                let t = st.int("thickness", 1).max(0);
                let sp = st.int("spacing", 3);
                let fill = st.fill("background", Fill::Solid(st.line(theme)), theme);
                let dw = st.len_of("length", w).unwrap_or(w).min(w);
                ost::fill_box(canvas, Self::place(x, w, dw, st), y + sp, dw, t, st.radius(0), &fill);
                sp * 2 + t
            }
            UiNode::Title(e) => {
                let s = self.eval(e, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                let c = st.fg(theme);
                self.text_elem(canvas, x, y, w, &s, st, theme, FontStyle::Ui14Bold, c, 22)
            }
            UiNode::Text(e) => {
                let s = self.eval(e, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                let c = st.fg(theme);
                self.text_elem(canvas, x, y, w, &s, st, theme, FontStyle::Ui14, c, 20)
            }
            UiNode::Muted(e) => {
                let s = self.eval(e, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                let c = st.own_fg(st.muted(theme), theme);
                self.text_elem(canvas, x, y, w, &s, st, theme, FontStyle::Ui12, c, 18)
            }
            UiNode::Badge { label, tone } => {
                let s = st.decorate(&self.eval(label, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let t = tone
                    .as_ref()
                    .and_then(|ex| self.eval(ex, locals, budget).ok())
                    .map(|v| v.as_string())
                    .unwrap_or_default();
                let base = match t.as_str() {
                    "green" | "ok" => st.raw("success-color", Color::rgb(34, 197, 94), theme),
                    "red" | "danger" => st.raw("danger-color", Color::rgb(239, 68, 68), theme),
                    "amber" | "warn" => st.raw("warning-color", Color::rgb(245, 158, 11), theme),
                    _ => st.accent(theme),
                };
                let font = st.font(FontStyle::Ui12);
                let fg = st.own_fg(base, theme);
                let h = st.int("height", 22);
                let (_, pr, _, pl) = st.pad((0, 9, 0, 9));
                let spacing = st.int("letter-spacing", 0);
                let cw = (ost::text_width(&s, font, spacing) + pl + pr).min(w);
                let bw = if st.has("width") { w } else { cw };
                let bx = Self::place(x, w, bw, st);
                self.draw_box(canvas, Rect::new(bx, y, bw, h), st, theme, Fill::Solid(base.with_alpha(45)), Some(base), 11);
                ost::draw_line(canvas, bx + pl, y + (h - font.line_height()) / 2 + 2, (bw - pl - pr).max(4), &s, font, fg, st, theme, Align::Left);
                h + 2
            }
            UiNode::Progress(e) => {
                let pct = self.eval(e, locals, budget).map(|v| v.as_int()).unwrap_or(0).clamp(0, 100) as i32;
                let h = st.int("height", 10);
                let r = Rect::new(x, y + 3, w, h);
                self.draw_box(canvas, r, st, theme, Fill::Solid(st.surface(theme)), Some(st.line(theme)), h / 2);
                let fw = (w * pct) / 100;
                if fw > 0 {
                    let fill = st.fill("fill", Fill::Solid(st.accent(theme)), theme);
                    let rad = st.radius(h / 2);
                    ost::fill_box(canvas, r.x, r.y, fw.max(8).min(w), h, rad, &fill);
                }
                if st.is("show-value", "true") {
                    let vs = format!("{}%", pct);
                    let c = st.fg(theme);
                    ost::draw_line(canvas, r.x, r.y + (h - 17) / 2, r.w, &vs, FontStyle::Ui12, c, st, theme, Align::Center);
                }
                h + 6
            }
            UiNode::Button { label, style, body } => {
                let s = st.decorate(&self.eval(label, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let variant = style
                    .as_ref()
                    .and_then(|ex| self.eval(ex, locals, budget).ok())
                    .map(|v| v.as_string())
                    .unwrap_or_default();
                let (dbg, dborder) = match variant.as_str() {
                    "primary" => (st.accent(theme), None),
                    "danger" => (st.raw("danger-color", Color::rgb(220, 38, 38), theme), None),
                    _ => (st.surface(theme), Some(st.line(theme))),
                };
                let fg = if st.own.contains("color") {
                    st.color("color", Color::WHITE, theme)
                } else if variant == "primary" || variant == "danger" {
                    st.fade(Color::WHITE)
                } else {
                    st.fg(theme)
                };
                let font = st.font(FontStyle::Ui14);
                let spacing = st.int("letter-spacing", 0);
                let h = st.int("height", 30);
                let (pt, pr, pb, pl) = st.pad((0, 14, 0, 14));
                let tw = ost::text_width(&s, font, spacing);
                let bw = if st.has("width") {
                    w
                } else if st.is("display", "block") {
                    w
                } else if st.own.iter().any(|k| k.starts_with("padding")) {
                    (tw + pl + pr).min(w)
                } else if w <= 260 {
                    w.max(60)
                } else {
                    (tw + 28).min(w).max(110)
                };
                let r = Rect::new(Self::place(x, w, bw, st), y, bw, h);
                self.draw_box(canvas, r, st, theme, Fill::Solid(dbg), dborder, 7);
                let (tl, tr) = if st.own.iter().any(|k| k.starts_with("padding")) { (pl, pr) } else { (6, 6) };
                let lh = font.line_height();
                let ty = r.y + pt + (h - pt - pb - lh) / 2 + 2;
                ost::draw_line(canvas, r.x + tl, ty, (r.w - tl - tr).max(4), &s, font, fg, st, theme, Align::Center);

                if self.dry == 0 {
                    let resolved_body = Self::bind_locals_to_body(locals, body);
                    let idx = self.button_bodies.borrow().len();
                    self.button_bodies.borrow_mut().push(resolved_body);
                    self.hits.borrow_mut().push(HitTarget { rect: r, action: HitAction::Button(idx) });
                }
                h
            }
            UiNode::Input { var_name, placeholder } => {
                let ph = st.decorate(&self.eval(placeholder, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let val = self.get_var(var_name, locals).as_string();
                let focused = states & ost::ST_FOCUS != 0;
                let h = st.int("height", 30);
                let r = Rect::new(x, y, w, h);
                let def_border = if focused { st.accent(theme) } else { st.line(theme) };
                self.draw_box(canvas, r, st, theme, Fill::Solid(st.surface(theme)), Some(def_border), 7);
                let font = st.font(FontStyle::Ui14);
                let (_, pr, _, pl) = st.pad((0, 12, 0, 10));
                let shown_val = if st.is("type", "password") { "•".repeat(val.chars().count()) } else { val.clone() };
                let empty = val.is_empty() && !focused;
                let shown = if empty { &ph } else { &shown_val };
                let col = if empty { st.color("placeholder-color", st.muted(theme), theme) } else { st.fg(theme) };
                let lh = font.line_height();
                ost::draw_line(canvas, r.x + pl, r.y + (h - lh) / 2 + 2, (r.w - pl - pr).max(4), shown, font, col, st, theme, Align::Left);
                if focused && blink_on {
                    let cw = ost::text_width(&shown_val, font, st.int("letter-spacing", 0)).min(r.w - pl - 14);
                    let ch = (lh - 2).max(8);
                    canvas.fill_rect(r.x + pl + 1 + cw, r.y + (h - ch) / 2, 2, ch, st.color("caret-color", st.accent(theme), theme));
                }
                if self.dry == 0 {
                    self.hits.borrow_mut().push(HitTarget { rect: r, action: HitAction::Input(var_name.clone()) });
                }
                h
            }
            UiNode::Toggle { var_name, label } => {
                let lbl = st.decorate(&self.eval(label, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let on = states & ost::ST_ON != 0;
                let h = st.int("height", 28);
                let r = Rect::new(x, y, w, h);
                if st.has_box() {
                    self.draw_box(canvas, r, st, theme, Fill::None, None, 8);
                }
                let (_, pr, _, pl) = st.pad((0, 2, 0, 0));
                let sw_w = st.int("switch-width", 46);
                let sw_h = st.int("switch-height", 24);
                let font = st.font(FontStyle::Ui14);
                let fg = st.fg(theme);
                ost::draw_line(canvas, x + pl, y + (h - font.line_height()) / 2 + 1, (w - pl - sw_w - 12).max(4), &lbl, font, fg, st, theme, Align::Left);
                let sw = Rect::new(x + w - sw_w - pr, y + (h - sw_h) / 2, sw_w, sw_h);
                let track = if on {
                    st.fill("on-color", Fill::Solid(st.accent(theme)), theme)
                } else {
                    st.fill("track-color", Fill::Solid(st.line(theme)), theme)
                };
                let srad = st.int("switch-radius", sw_h / 2);
                ost::fill_box(canvas, sw.x, sw.y, sw.w, sw.h, srad, &track);
                let kr = st.int("knob-size", sw_h / 2 - 3).max(2);
                let kx = if on { sw.right() - sw_h / 2 } else { sw.x + sw_h / 2 };
                let kc = st.color("knob-color", Color::WHITE, theme);
                if srad < sw_h / 2 - 1 {
                    fill_rounded_rect(canvas, kx - kr, sw.y + sw_h / 2 - kr, kr * 2, kr * 2, (srad - 3).max(0), kc);
                } else {
                    fill_circle_aa(canvas, kx, sw.y + sw_h / 2, kr, kc);
                }
                if self.dry == 0 {
                    self.hits.borrow_mut().push(HitTarget { rect: r, action: HitAction::Toggle(var_name.clone()) });
                }
                h
            }
            UiNode::Slider { var_name, min, max } => {
                let cur = self.get_var(var_name, locals).as_int().clamp(*min, (*max).max(*min));
                let h = st.int("height", 24);
                let th_ = st.int("track-height", 6);
                let show_val = !st.is("show-value", "false");
                let tw = if show_val { (w - 46).max(30) } else { w };
                let track = Rect::new(x, y + (h - th_) / 2, tw, th_);
                let trad = st.radius(th_ / 2);
                let tfill = st.fill("track-color", Fill::Solid(st.surface(theme)), theme);
                ost::fill_box(canvas, track.x, track.y, track.w, track.h, trad, &tfill);
                if st.has("border-color") {
                    ost::stroke_box(canvas, track.x, track.y, track.w, track.h, trad, 1, st.color("border-color", st.line(theme), theme));
                }
                let span = (*max - *min).max(1);
                let filled = (((cur - *min) * track.w as i64) / span) as i32;
                if filled > 0 {
                    let f = st.fill("fill", Fill::Solid(st.accent(theme)), theme);
                    ost::fill_box(canvas, track.x, track.y, filled, track.h, trad, &f);
                }
                let kr = st.int("thumb-size", 7);
                let kx = (track.x + filled).clamp(track.x + kr - 1, (track.right() - kr + 1).max(track.x + kr - 1));
                let kc = st.color("thumb-color", Color::WHITE, theme);
                if let Some(sh) = st.shadow(theme) {
                    ost::shadow_box(canvas, kx - kr, track.y + th_ / 2 - kr, kr * 2, kr * 2, kr, &sh);
                }
                if st.is("thumb-shape", "square") {
                    fill_rounded_rect(canvas, kx - kr, track.y + th_ / 2 - kr, kr * 2, kr * 2, 2, kc);
                } else {
                    fill_circle_aa(canvas, kx, track.y + th_ / 2, kr, kc);
                }
                if show_val {
                    let vs = st.decorate(&format!("{}", cur));
                    let c = st.own_fg(st.secondary(theme), theme);
                    draw_text(canvas, track.right() + 8, y + (h - 17) / 2 + 1, &vs, FontStyle::Ui12, c);
                }
                if self.dry == 0 {
                    self.hits.borrow_mut().push(HitTarget {
                        rect: track,
                        action: HitAction::Slider { var: var_name.clone(), min: *min, max: *max },
                    });
                }
                h
            }
            UiNode::CameraView(h_opt) => {
                let vh = st.int("height", h_opt.unwrap_or(112)).clamp(48, 720);
                let vr = Rect::new(x, y, w, vh);
                let rad = st.radius(9);
                let mut border_col = st.line(theme);
                if self.cam_held {
                    let max_w = (vr.w - 4).max(16) as u32;
                    let max_h = (vr.h - 4).max(16) as u32;
                    if self.dry == 0 {
                        self.poll_camera_frame(max_w, max_h);
                    }
                    if let Some((fw, fh, ref rgba)) = self.cam_frame {
                        fill_rounded_rect(canvas, vr.x, vr.y, vr.w, vr.h, rad, st.color("background", Color::rgb(10, 14, 22), theme));
                        let (bw, bh) = if max_w * fh > max_h * fw {
                            ((max_h * fw / fh.max(1)).max(16), max_h)
                        } else {
                            (max_w, (max_w * fh / fw.max(1)).max(16))
                        };
                        let bx = vr.x + (vr.w - bw as i32) / 2;
                        let by = vr.y + (vr.h - bh as i32) / 2;
                        if self.dry == 0 {
                            if (bw, bh) == (fw, fh) {
                                canvas.blit_rgba(bx, by, bw as i32, bh as i32, rgba);
                            } else {
                                let scaled = orbyt_gfx::image::resize_rgba_bilinear(rgba, fw, fh, bw, bh);
                                canvas.blit_rgba(bx, by, bw as i32, bh as i32, &scaled);
                            }
                        }
                        if !st.is("show-label", "false") {
                            fill_rounded_rect(canvas, vr.x + 8, vr.y + 8, 72, 18, 9, Color::rgba(0, 0, 0, 145));
                            fill_circle_aa(canvas, vr.x + 17, vr.y + 17, 4, Color::rgb(34, 197, 94));
                            draw_text(canvas, vr.x + 25, vr.y + 9, "CAM", FontStyle::Ui12, Color::rgb(134, 239, 172));
                        }
                        border_col = Color::rgb(34, 197, 94);
                    } else if self.cam_bridge_live {
                        fill_rounded_rect(canvas, vr.x, vr.y, vr.w, vr.h, rad, Color::rgb(14, 18, 28));
                        fill_rounded_rect(canvas, vr.x + 8, vr.y + 8, 62, 18, 9, Color::rgba(0, 0, 0, 130));
                        fill_circle_aa(canvas, vr.x + 17, vr.y + 17, 4, Color::rgb(34, 197, 94));
                        draw_text(canvas, vr.x + 25, vr.y + 9, "CAM", FontStyle::Ui12, Color::rgb(134, 239, 172));
                        draw_text_clipped(canvas, vr.x + 12, vr.y + vr.h / 2 + 4, (vr.w - 24).max(20), "Conectando con la cámara...", FontStyle::Ui12, theme.text_secondary);
                        border_col = Color::rgb(34, 197, 94);
                    } else {
                        fill_rounded_rect(canvas, vr.x, vr.y, vr.w, vr.h, rad, Color::rgb(14, 18, 28));
                        fill_rounded_rect(canvas, vr.x + 8, vr.y + 8, 92, 18, 9, Color::rgba(0, 0, 0, 130));
                        fill_circle_aa(canvas, vr.x + 17, vr.y + 17, 4, Color::rgb(245, 158, 11));
                        draw_text(canvas, vr.x + 25, vr.y + 9, "SIN CÁMARA", FontStyle::Ui12, Color::rgb(253, 230, 138));
                        draw_text_clipped(canvas, vr.x + 12, vr.y + vr.h / 2 + 6, (vr.w - 24).max(20), NO_CAMERA_MSG, FontStyle::Ui12, Color::rgb(253, 230, 138));
                        border_col = Color::rgb(245, 158, 11);
                    }
                } else if self.cam_error.is_some() {
                    fill_rounded_rect(canvas, vr.x, vr.y, vr.w, vr.h, rad, Color::rgb(14, 18, 28));
                    fill_rounded_rect(canvas, vr.x + 8, vr.y + 8, 92, 18, 9, Color::rgba(0, 0, 0, 130));
                    fill_circle_aa(canvas, vr.x + 17, vr.y + 17, 4, Color::rgb(245, 158, 11));
                    draw_text(canvas, vr.x + 25, vr.y + 9, "SIN CÁMARA", FontStyle::Ui12, Color::rgb(253, 230, 138));
                    let msg = self.cam_error.as_deref().unwrap_or(NO_CAMERA_MSG);
                    draw_text_clipped(canvas, vr.x + 12, vr.y + vr.h / 2 + 6, (vr.w - 24).max(20), msg, FontStyle::Ui12, Color::rgb(253, 230, 138));
                    border_col = Color::rgb(245, 158, 11);
                } else {
                    let bg = st.fill("background", Fill::Solid(st.surface(theme)), theme);
                    ost::fill_box(canvas, vr.x, vr.y, vr.w, vr.h, rad, &bg);
                    fill_circle_aa(canvas, vr.x + vr.w / 2, vr.y + vr.h / 2 - 8, 16, Color::rgba(120, 130, 150, 50));
                    let msg = st.decorate("Cámara apagada (CameraKit)");
                    let c = st.own_fg(st.muted(theme), theme);
                    ost::draw_line(canvas, vr.x + 12, vr.y + vr.h / 2 + 14, vr.w - 24, &msg, FontStyle::Ui12, c, st, theme, Align::Left);
                }
                let bw = st.int("border-width", 1);
                ost::stroke_box(canvas, vr.x, vr.y, vr.w, vr.h, rad, bw, st.color("border-color", border_col, theme));
                vh
            }
            UiNode::MicMeter => {
                if self.mic_held && self.dry == 0 {
                    self.poll_mic_level();
                }
                let h = st.int("height", 32);
                let mr = Rect::new(x, y, w, h);
                let rad = st.radius(7);
                let bg = st.fill("background", Fill::Solid(st.surface(theme)), theme);
                ost::fill_box(canvas, mr.x, mr.y, mr.w, mr.h, rad, &bg);
                if self.mic_held && !self.mic_bridge_live {
                    stroke_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, rad, Color::rgb(245, 158, 11));
                    draw_text_clipped(canvas, mr.x + 10, mr.y + (h - 14) / 2, (mr.w - 20).max(20), "Micrófono sin puente (tools\\start_orbytos.ps1)", FontStyle::Ui12, Color::rgb(253, 230, 138));
                } else {
                    let bc = if self.mic_held { Color::rgb(34, 197, 94) } else { st.line(theme) };
                    stroke_rounded_rect(canvas, mr.x, mr.y, mr.w, mr.h, rad, st.color("border-color", bc, theme));
                    let bars = st.int("bars", 16).clamp(4, 64);
                    let gapb = st.int("bar-gap", 3);
                    let bw = ((mr.w - 20 - (bars - 1) * gapb) / bars).max(2);
                    let low = st.raw("bar-color", Color::rgb(34, 197, 94), theme);
                    let mid = st.raw("bar-mid-color", Color::rgb(245, 158, 11), theme);
                    let high = st.raw("bar-high-color", Color::rgb(239, 68, 68), theme);
                    for i in 0..bars {
                        let bx = mr.x + 10 + i * (bw + gapb);
                        let pct = if self.mic_held { self.mic_bars[(i as usize * 16 / bars as usize).min(15)] } else { 8 };
                        let bh = (pct * (h - 12) / 100).max(3);
                        let col = if !self.mic_held {
                            st.line(theme)
                        } else if pct > 80 {
                            high
                        } else if pct > 60 {
                            mid
                        } else {
                            low
                        };
                        fill_rounded_rect(canvas, bx, mr.bottom() - 6 - bh, bw, bh, st.int("bar-radius", 2), st.fade(col));
                    }
                }
                h
            }
            UiNode::Image { path, size } => {
                let p = self.eval(path, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                let target_h = st.int("height", size.unwrap_or(64)).clamp(8, 1024);
                // Borrow the decoded image (no per-frame copy of big photos); only files that
                // aren't in the package cache are read from disk.
                let from_disk;
                let cached: Option<(u32, u32, &[u8])> = match self.images.get(&p) {
                    Some((a, b, c)) => Some((*a, *b, c.as_slice())),
                    None => {
                        from_disk = fs::read_file(&p).ok().and_then(|bytes| decode_png(&bytes).ok());
                        from_disk.as_ref().map(|d| (d.width, d.height, d.rgba.as_slice()))
                    }
                };
                // Keep the image's proportions: `size`/height sets the height, width follows,
                // and the whole image shrinks if it doesn't fit the available width.
                let (dw, dh) = match &cached {
                    Some((iw, ih, _)) if *iw > 0 && *ih > 0 => {
                        let mut dh = target_h;
                        let mut dw = ((dh as i64 * *iw as i64 + *ih as i64 / 2) / *ih as i64).max(1) as i32;
                        if dw > w.max(8) {
                            dh = ((dh as i64 * w.max(8) as i64) / dw as i64).max(1) as i32;
                            dw = w.max(8);
                        }
                        (dw, dh)
                    }
                    _ => (target_h, target_h),
                };
                let ix = Self::place(x, w, dw, st);
                if let Some(sh) = st.shadow(theme) {
                    ost::shadow_box(canvas, ix, y, dw, dh, st.radius(0), &sh);
                }
                if let Some((iw, ih, rgba)) = cached {
                    if self.dry == 0 {
                        let crisp = st.is("image-rendering", "pixelated") || st.is("image-rendering", "crisp") || st.is("image-rendering", "nearest");
                        if iw == dw as u32 && ih == dh as u32 {
                            canvas.blit_rgba(ix, y, dw, dh, rgba);
                        } else {
                            // Scaled copies are cached (smooth resizing is too slow to redo every frame).
                            let mut sum = 0u32;
                            let step = (rgba.len() / 61).max(4) & !3;
                            let mut i = 0;
                            while i + 3 < rgba.len() {
                                sum = sum.wrapping_mul(31).wrapping_add(u32::from_le_bytes([rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]));
                                i += step;
                            }
                            let key = format!("img|{}|{}x{}|{}x{}|{}|{}", p, iw, ih, dw, dh, crisp as u8, sum);
                            if !self.bg_cache.borrow().contains_key(&key) {
                                let scaled = if crisp {
                                    resize_rgba_nearest(rgba, iw, ih, dw as u32, dh as u32)
                                } else {
                                    orbyt_gfx::image::resize_rgba_smart(rgba, iw, ih, dw as u32, dh as u32)
                                };
                                let mut cache = self.bg_cache.borrow_mut();
                                if cache.len() > 48 {
                                    cache.clear();
                                }
                                cache.insert(key.clone(), (dw, dh, scaled));
                            }
                            let cache = self.bg_cache.borrow();
                            if let Some((_, _, px)) = cache.get(&key) {
                                canvas.blit_rgba(ix, y, dw, dh, px);
                            }
                        }
                    }
                } else {
                    fill_rounded_rect(canvas, ix, y, dw, dh, 8, st.surface(theme));
                    stroke_rounded_rect(canvas, ix, y, dw, dh, 8, st.line(theme));
                    draw_text_clipped(canvas, ix + 6, y + dh / 2 - 7, dw - 12, "PNG?", FontStyle::Ui12, st.muted(theme));
                }
                if st.has("border-color") || st.has("border-width") {
                    let bwid = st.int("border-width", 1);
                    ost::stroke_box(canvas, ix, y, dw, dh, st.radius(0), bwid, st.color("border-color", st.line(theme), theme));
                }
                dh
            }
            UiNode::Tabs { var_name, options } => {
                let n = options.len().max(1) as i32;
                let h = st.int("height", 32);
                let r = Rect::new(x, y, w, h);
                self.draw_box(canvas, r, st, theme, Fill::Solid(st.surface(theme)), Some(st.line(theme)), 8);
                let cur = self.get_var(var_name, locals).as_string();
                let inset = st.int("tab-inset", 3);
                let tw = ((r.w - inset * 2) / n).max(32);
                let font = st.font(FontStyle::Ui12);
                let trad = st.int("tab-radius", 6);
                let underline = st.is("tab-style", "underline") || st.is("tab-style", "line");
                for (i, opt_e) in options.iter().enumerate() {
                    let opt_s = self.eval(opt_e, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                    let tx = r.x + inset + i as i32 * tw;
                    let tr = Rect::new(tx, r.y + inset, (tw - 2).max(24), (h - inset * 2).max(12));
                    let active = opt_s == cur || (cur.is_empty() && i == 0);
                    if active {
                        let af = st.fill("active-background", Fill::Solid(st.accent(theme)), theme);
                        if underline {
                            let ac = match &af {
                                Fill::Solid(c) => *c,
                                _ => st.accent(theme),
                            };
                            canvas.fill_rect(tr.x + 6, tr.bottom() - 2, tr.w - 12, 2, ac);
                        } else if let Fill::Solid(c) = &af {
                            // LiquidKit: the active tab slides between options as glass.
                            if self.dry == 0 {
                                let group = alloc::format!("os.tabs:{}", var_name);
                                crate::liquidkit::select(canvas, &group, crate::liquidkit::id_of(&opt_s), tr, trad, *c);
                            }
                        } else {
                            ost::fill_box(canvas, tr.x, tr.y, tr.w, tr.h, trad, &af);
                        }
                    }
                    let fg = if active {
                        if underline {
                            st.color("active-color", st.accent(theme), theme)
                        } else {
                            st.color("active-color", Color::WHITE, theme)
                        }
                    } else {
                        st.color("tab-color", st.secondary(theme), theme)
                    };
                    let label = st.transform(&opt_s);
                    ost::draw_line(canvas, tr.x + 4, tr.y + (tr.h - font.line_height()) / 2 + 2, (tr.w - 8).max(16), &label, font, fg, st, theme, Align::Center);
                    if self.dry == 0 {
                        self.hits.borrow_mut().push(HitTarget { rect: tr, action: HitAction::TabSelect { var: var_name.clone(), value: opt_s } });
                    }
                }
                h
            }
            UiNode::TextArea { var_name, placeholder, height } => {
                let th_ = st.int("height", height.unwrap_or(84)).clamp(32, 600);
                let ph = st.decorate(&self.eval(placeholder, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let val = self.get_var(var_name, locals).as_string();
                let focused = states & ost::ST_FOCUS != 0;
                let r = Rect::new(x, y, w, th_);
                let def_border = if focused { st.accent(theme) } else { st.line(theme) };
                self.draw_box(canvas, r, st, theme, Fill::Solid(st.surface(theme)), Some(def_border), 8);
                let (pt, pr, _, pl) = st.pad((7, 10, 7, 10));
                let font = st.font(FontStyle::Ui12);
                let lh = st.int("line-height", 16);
                let text_w = (r.w - pl - pr).max(20);
                let max_lines = ((th_ - 12) / lh.max(8)).max(1) as usize;
                if val.is_empty() && !focused {
                    let c = st.color("placeholder-color", st.muted(theme), theme);
                    ost::draw_line(canvas, r.x + pl, r.y + pt + 1, text_w, &ph, font, c, st, theme, Align::Left);
                } else {
                    let mut lines: Vec<&str> = val.split('\n').collect();
                    if lines.is_empty() {
                        lines.push("");
                    }
                    let start = lines.len().saturating_sub(max_lines);
                    let vis = &lines[start..];
                    let fg = st.fg(theme);
                    for (li, line) in vis.iter().enumerate() {
                        let ly = r.y + pt + li as i32 * lh;
                        ost::draw_line(canvas, r.x + pl, ly, text_w, line, font, fg, st, theme, Align::Left);
                    }
                    if focused && blink_on {
                        let last = vis.last().copied().unwrap_or("");
                        let ly = r.y + pt + (vis.len().saturating_sub(1) as i32) * lh;
                        let cw = measure_text(last, font).0.min(text_w);
                        canvas.fill_rect(r.x + pl + 1 + cw, ly + 1, 2, (lh - 2).max(6), st.color("caret-color", st.accent(theme), theme));
                    }
                }
                if self.dry == 0 {
                    self.hits.borrow_mut().push(HitTarget { rect: r, action: HitAction::TextArea(var_name.clone()) });
                }
                th_
            }
            UiNode::ColorBox { color, height } => {
                let s = self.eval(color, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                let bh = st.int("height", height.unwrap_or(36)).clamp(4, 600);
                let col = parse_color_hex(&s).or_else(|| ost::parse_color(&s, theme, st)).unwrap_or(st.accent(theme));
                self.draw_box(canvas, Rect::new(x, y, w, bh), st, theme, Fill::Solid(col), Some(st.line(theme)), 8);
                bh
            }
            UiNode::Stat { label, value } => {
                let lbl = st.decorate(&self.eval(label, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let val = self.eval(value, locals, budget).map(|v| v.as_string()).unwrap_or_default();
                let vfont = st.sub_font("value", FontStyle::Ui14Bold);
                let lfont = st.sub_font("label", FontStyle::Ui12);
                let (pt, pr, pb, pl) = st.pad((9, 11, 7, 11));
                let label_h = lfont.line_height() + 1;
                let h = st.int("height", pt + label_h + vfont.line_height() + pb);
                let r = Rect::new(x, y, w, h);
                self.draw_box(canvas, r, st, theme, Fill::Solid(st.surface(theme)), Some(st.line(theme)), 9);
                let tw = (w - pl - pr).max(20);
                let lc = st.color("label-color", st.muted(theme), theme);
                let vc = st.color("value-color", theme.text_primary, theme);
                let vc = if st.has("value-color") { vc } else { st.fg(theme) };
                ost::draw_line(canvas, x + pl, y + pt, tw, &lbl, lfont, lc, st, theme, Align::Left);
                let mut vs = Computed::default();
                if let Some(a) = st.get("text-align") {
                    vs.map.insert(String::from("text-align"), String::from(a));
                }
                ost::draw_line(canvas, x + pl, y + pt + label_h, tw, &val, vfont, vc, &vs, theme, Align::Left);
                h
            }
            UiNode::ListItem { title, subtitle, body } => {
                let t = st.decorate(&self.eval(title, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let sub = subtitle
                    .as_ref()
                    .and_then(|ex| self.eval(ex, locals, budget).ok())
                    .map(|v| v.as_string())
                    .unwrap_or_default();
                let tfont = st.font(if sub.is_empty() { FontStyle::Ui14 } else { FontStyle::Ui14Bold });
                let sfont = st.sub_font("subtitle", FontStyle::Ui12);
                let (pt, _, pb, pl) = st.pad((if sub.is_empty() { 9 } else { 6 }, 0, 5, 12));
                let def_h = if sub.is_empty() {
                    if tfont == FontStyle::Ui14 { 34 } else { pt + tfont.line_height() + pb }
                } else if tfont == FontStyle::Ui14Bold && sfont == FontStyle::Ui12 {
                    46
                } else {
                    pt + tfont.line_height() - 2 + sfont.line_height() + pb
                };
                let rh = st.int("height", def_h);
                let r = Rect::new(x, y, w, rh);
                self.draw_box(canvas, r, st, theme, Fill::Solid(st.surface(theme)), Some(st.line(theme)), 8);
                let chevron = st.get("chevron").map(|v| String::from(v.trim().trim_matches(|c| c == '"' || c == '\''))).unwrap_or_else(|| String::from(">"));
                let show_chev = !(chevron.is_empty() || chevron == "none");
                let tw = (r.w - pl - if show_chev { 22 } else { 12 }).max(20);
                let fg = st.fg(theme);
                if sub.is_empty() {
                    ost::draw_line(canvas, r.x + pl, r.y + (rh - tfont.line_height()) / 2 + 2, tw, &t, tfont, fg, st, theme, Align::Left);
                } else {
                    ost::draw_line(canvas, r.x + pl, r.y + pt, tw, &t, tfont, fg, st, theme, Align::Left);
                    let sc = st.color("subtitle-color", st.muted(theme), theme);
                    ost::draw_line(canvas, r.x + pl, r.y + pt + tfont.line_height() - 2, tw, &sub, sfont, sc, st, theme, Align::Left);
                }
                if show_chev {
                    let cc = st.color("chevron-color", st.muted(theme), theme);
                    draw_text(canvas, r.right() - 18, r.y + (rh - 14) / 2, &chevron, FontStyle::Ui12, cc);
                }
                if self.dry == 0 {
                    let resolved_body = Self::bind_locals_to_body(locals, body);
                    let idx = self.button_bodies.borrow().len();
                    self.button_bodies.borrow_mut().push(resolved_body);
                    self.hits.borrow_mut().push(HitTarget { rect: r, action: HitAction::Button(idx) });
                }
                rh
            }
            UiNode::Scroll { children } => {
                let gap = st.int("gap", 8);
                self.render_stack(canvas, x, y, w, children, gap, st, kind, classes, states, None, locals, theme, blink_on, budget)
            }
            UiNode::VStack { gap, children } => {
                let gap = st.int("gap", *gap);
                self.render_stack(canvas, x, y, w, children, gap, st, kind, classes, states, None, locals, theme, blink_on, budget)
            }
            UiNode::Card { title, children } => {
                let t = title.as_ref().map(|te| self.eval(te, locals, budget).map(|v| v.as_string()).unwrap_or_default());
                let gap = st.int("gap", 8);
                self.render_stack(canvas, x, y, w, children, gap, st, kind, classes, states, Some(t), locals, theme, blink_on, budget)
            }
            UiNode::HStack { gap, children } => {
                let gap = st.int("gap", *gap);
                let (pt, pr, pb, pl) = st.pad((0, 0, 0, 0));
                self.push_anc(kind, classes, states, st);
                let ix = x + pl;
                let iw = (w - pl - pr).max(8);
                let n = children.len().max(1) as i32;
                // column widths: equal, or `weights: 1 2 1`
                let weights: Vec<i32> = st
                    .get("weights")
                    .map(|v| v.split(|c: char| c.is_whitespace() || c == ',').filter_map(|p| p.trim().parse::<i32>().ok()).map(|n| n.max(1)).collect())
                    .unwrap_or_default();
                let avail = iw - gap * (n - 1);
                let mut cols: Vec<(i32, i32)> = Vec::new();
                if weights.len() == children.len() && !weights.is_empty() {
                    let sum: i32 = weights.iter().sum();
                    let mut cx = ix;
                    for (i, wgt) in weights.iter().enumerate() {
                        let cw = if i + 1 == weights.len() { ix + iw - cx } else { (avail * wgt / sum).max(20) };
                        cols.push((cx, cw));
                        cx += cw + gap;
                    }
                } else {
                    let cw = (avail / n).max(30);
                    for i in 0..children.len() as i32 {
                        cols.push((ix + i * (cw + gap), cw));
                    }
                }
                let valign = st.align("align-items", Align::Left);
                let need_measure = st.has_box() || matches!(valign, Align::Center | Align::Right);
                let mut heights: Vec<i32> = Vec::new();
                if need_measure {
                    for (i, ch) in children.iter().enumerate() {
                        self.child_pos = (i, children.len());
                        heights.push(self.measure_node(canvas, cols[i].1, ch, locals, theme, budget));
                    }
                }
                let row_h = heights.iter().copied().max().unwrap_or(0);
                let total = st.len_of("height", 0).unwrap_or(row_h + pt + pb);
                if st.has_box() {
                    self.draw_box(canvas, Rect::new(x, y, w, total), st, theme, Fill::None, None, 0);
                }
                let mut max_h = 0;
                for (i, ch) in children.iter().enumerate() {
                    self.child_pos = (i, children.len());
                    let off = match (valign, heights.get(i)) {
                        (Align::Center, Some(hh)) => (row_h - hh) / 2,
                        (Align::Right, Some(hh)) => row_h - hh,
                        _ => 0,
                    };
                    let h = self.render_node(canvas, cols[i].0, y + pt + off, cols[i].1, ch, locals, theme, blink_on, budget);
                    max_h = max_h.max(h + off);
                }
                self.pop_anc();
                if st.has_box() || st.has("height") {
                    total
                } else {
                    max_h + pt + pb
                }
            }
            UiNode::Grid { cols, gap, children } => {
                let cols = st.int("columns", *cols).clamp(1, 12);
                let gap = st.int("gap", *gap);
                let row_gap = st.int("row-gap", gap);
                let (pt, pr, pb, pl) = st.pad((0, 0, 0, 0));
                self.push_anc(kind, classes, states, st);
                let ix = x + pl;
                let iw = (w - pl - pr).max(8);
                let cw = ((iw - gap * (cols - 1)) / cols).max(24);
                let n = children.len();
                let deco = st.has_box();
                let mut row_hs: Vec<i32> = Vec::new();
                if deco {
                    for (ri, chunk) in children.chunks(cols as usize).enumerate() {
                        let mut rh = 0;
                        for (ci, ch) in chunk.iter().enumerate() {
                            self.child_pos = (ri * cols as usize + ci, n);
                            rh = rh.max(self.measure_node(canvas, cw, ch, locals, theme, budget));
                        }
                        row_hs.push(rh);
                    }
                    let content: i32 = row_hs.iter().sum::<i32>() + row_gap * (row_hs.len() as i32 - 1).max(0);
                    let total = st.len_of("height", 0).unwrap_or(content + pt + pb);
                    self.draw_box(canvas, Rect::new(x, y, w, total), st, theme, Fill::None, None, 0);
                }
                let mut cy = y + pt;
                for (ri, chunk) in children.chunks(cols as usize).enumerate() {
                    let mut row_h = 0i32;
                    for (ci, ch) in chunk.iter().enumerate() {
                        self.child_pos = (ri * cols as usize + ci, n);
                        let cx = ix + ci as i32 * (cw + gap);
                        let h = self.render_node(canvas, cx, cy, cw, ch, locals, theme, blink_on, budget);
                        row_h = row_h.max(h);
                    }
                    cy += row_h + row_gap;
                }
                self.pop_anc();
                if children.is_empty() {
                    pt + pb
                } else {
                    (cy - y - row_gap).max(0) + pb
                }
            }
            UiNode::If { .. } | UiNode::For { .. } | UiNode::Styled { .. } => 0,
        }
    }

    /// vstack / scroll / card: optional box, title, padding, fixed height with clipping, justify.
    #[allow(clippy::too_many_arguments)]
    fn render_stack(
        &mut self,
        canvas: &mut Canvas,
        x: i32,
        y: i32,
        w: i32,
        children: &[UiNode],
        gap: i32,
        st: &Computed,
        kind: &str,
        classes: &[String],
        states: u32,
        title: Option<Option<String>>,
        locals: &BTreeMap<String, Val>,
        theme: &Theme,
        blink_on: bool,
        budget: &mut usize,
    ) -> i32 {
        let is_card = title.is_some();
        let (pt, pr, pb, pl) = st.pad(if is_card { (12, 12, 12, 12) } else { (0, 0, 0, 0) });
        let ix = x + pl;
        let iw = (w - pl - pr).max(8);
        let title = title.flatten();
        let tfont = st.sub_font("title", FontStyle::Ui14Bold);
        let title_h = if title.is_some() { if tfont == FontStyle::Ui14Bold { 22 } else { tfont.line_height() + 4 } } else { 0 };
        self.push_anc(kind, classes, states, st);
        let deco = is_card || st.has_box();
        let fixed_h = st.len_of("height", 0);
        let justify = st.align("justify-content", Align::Left);
        let needs_measure = deco || fixed_h.is_some() || st.has("min-height");
        let content_h = if needs_measure { self.measure_children(canvas, iw, children, gap, locals, theme, budget) } else { 0 };
        let mut total = fixed_h.unwrap_or(pt + title_h + content_h + pb);
        if let Some(m) = st.len_of("min-height", 0) {
            total = total.max(m);
        }
        if deco {
            let def_fill = if is_card {
                if st.has("surface-color") {
                    Fill::Solid(st.surface(theme))
                } else {
                    Fill::Solid(theme.surface_elevated.with_alpha(175))
                }
            } else {
                Fill::None
            };
            let def_border = if is_card { Some(st.line(theme)) } else { None };
            self.draw_box(canvas, Rect::new(x, y, w, total), st, theme, def_fill, def_border, if is_card { 9 } else { 0 });
        }
        if let Some(t) = &title {
            let t = st.transform(t);
            let mut ts = Computed::default();
            for k in ["text-align", "letter-spacing", "text-shadow", "text-decoration"] {
                if let Some(v) = st.get(&alloc::format!("title-{}", k)) {
                    ts.map.insert(String::from(k), String::from(v));
                }
            }
            let tc = st.color("title-color", theme.text_primary, theme);
            let tc = if st.has("title-color") { tc } else { st.fg(theme) };
            ost::draw_line(canvas, ix, y + pt - 2, iw, &t, tfont, tc, &ts, theme, Align::Left);
            if st.has("title-divider") || st.is("title-separator", "true") {
                canvas.fill_rect(ix, y + pt + title_h - 5, iw, 1, st.color("title-divider", st.line(theme), theme));
            }
        }
        let mut cy = y + pt + title_h;
        if needs_measure {
            let free = total - pt - pb - title_h - content_h;
            cy += match justify {
                Align::Center => free / 2,
                Align::Right => free,
                _ => 0,
            }
            .max(0);
        }
        let clip = fixed_h.is_some() || st.is("overflow", "hidden");
        if clip {
            canvas.push_clip(Rect::new(x, y, w, total));
        }
        let used = self.render_children(canvas, ix, cy, iw, children, gap, locals, theme, blink_on, budget);
        if clip {
            canvas.pop_clip();
        }
        self.pop_anc();
        if needs_measure {
            total
        } else {
            pt + title_h + used + pb
        }
    }

    pub fn on_mouse_down(&mut self, mx: i32, my: i32) {
        let _vault = crate::appvault::enter(&self.app_id);
        if let Some((target_var, mut fp)) = self.file_picker.take() {
            match fp.on_mouse_down(self.last_rect.get(), mx, my) {
                PickerResult::Open => {
                    self.file_picker = Some((target_var, fp));
                }
                PickerResult::Cancelled => {
                    self.push_log(String::from("FileKit: cancelado"));
                }
                PickerResult::Selected(full) => {
                    self.finish_file_pick(target_var, full);
                }
            }
            return;
        }
        if self.account_sheet.is_some() {
            self.account_sheet_click(mx, my);
            return;
        }
        if self.keychain_sheet.is_some() {
            self.keychain_sheet_click(mx, my);
            return;
        }
        if let Some(modal) = self.pass_modal.take() {
            let (m, _input_r, cancel_r, ok_r) = Self::pass_modal_rects(self.last_rect.get());
            if modal.no_password {
                self.pass_authed = false;
                self.state.insert(modal.target_var, Val::Bool(false));
                return;
            }
            if !m.contains(mx, my) || cancel_r.contains(mx, my) {
                self.pass_authed = false;
                self.state.insert(modal.target_var, Val::Bool(false));
                self.push_log(String::from("PassKit: cancelado"));
                return;
            }
            if ok_r.contains(mx, my) {
                self.pass_modal = Some(modal);
                self.verify_pass_modal();
                return;
            }
            self.pass_modal = Some(modal);
            return;
        }
        if let Some(inst) = self.app_install_modal.take() {
            let res = inst.on_mouse_down(self.last_rect.get(), mx, my);
            if matches!(res, InstallModalResult::Open) {
                self.app_install_modal = Some(inst);
            } else {
                self.finish_install_modal(res);
            }
            return;
        }
        let mut clicked_input = false;
        let targets: Vec<(Rect, HitAction)> = self
            .hits
            .borrow()
            .iter()
            .map(|h| (h.rect, h.action.clone()))
            .collect();

        for (r, act) in targets.into_iter().rev() {
            if r.contains(mx, my) {
                match act {
                    HitAction::Button(idx) => {
                        let body_opt = self.button_bodies.borrow().get(idx).cloned();
                        if let Some(body) = body_opt {
                            let mut locals = BTreeMap::new();
                            let mut budget = 5000usize;
                            if let Err(e) = self.exec_block(&body, &mut locals, &mut budget) {
                                self.error = Some(e);
                            }
                        }
                        return;
                    }
                    HitAction::Input(var) => {
                        self.focused_input = Some(var);
                        self.focused_multiline = false;
                        clicked_input = true;
                        break;
                    }
                    HitAction::TextArea(var) => {
                        self.focused_input = Some(var);
                        self.focused_multiline = true;
                        clicked_input = true;
                        break;
                    }
                    HitAction::TabSelect { var, value } => {
                        self.state.insert(var, Val::Str(value));
                        return;
                    }
                    HitAction::Toggle(var) => {
                        let cur = self.state.get(&var).map(|v| v.as_bool()).unwrap_or(false);
                        self.state.insert(var, Val::Bool(!cur));
                        return;
                    }
                    HitAction::Slider { var, min, max } => {
                        let rel = (mx - r.x).clamp(0, (r.w).max(0)) as i64;
                        let val = min + (rel * (max - min)) / (r.w.max(1) as i64);
                        self.state.insert(var, Val::Int(val.clamp(min, (max).max(min))));
                        return;
                    }
                    HitAction::PermAllow => {
                        if let Some(perm) = self.pending_perm.take() {
                            if perm.perm_bit != PERM_SAVE_ORP {
                                grant_perm(&self.app_id, perm.perm_bit);
                            }
                            self.push_log(format!("Permiso concedido: {}", perm.kit_badge));
                            if let Some(call) = perm.deferred {
                                self.run_pending_call(call);
                            }
                        }
                        return;
                    }
                    HitAction::PermDeny => {
                        if let Some(perm) = self.pending_perm.take() {
                            self.push_log(format!("Permiso denegado: {}", perm.kit_badge));
                        }
                        return;
                    }
                }
            }
        }
        if !clicked_input {
            self.focused_input = None;
            self.focused_multiline = false;
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        let _vault = crate::appvault::enter(&self.app_id);
        if !key.pressed {
            return;
        }
        if let Some((target_var, mut fp)) = self.file_picker.take() {
            match fp.on_key(self.last_rect.get(), key) {
                PickerResult::Open => {
                    self.file_picker = Some((target_var, fp));
                }
                PickerResult::Cancelled => {
                    self.push_log(String::from("FileKit: cancelado"));
                }
                PickerResult::Selected(full) => {
                    self.finish_file_pick(target_var, full);
                }
            }
            return;
        }
        if self.account_sheet.is_some() {
            match key.code {
                KeyCode::Escape => self.finish_account_sheet(false),
                KeyCode::Enter => {
                    if self.account_sheet.as_ref().is_some_and(|s| s.unavailable) {
                        self.finish_account_sheet(false);
                        self.pending_action = Some(AppAction::OpenSettingsTab(SettingsTab::Account));
                    } else {
                        self.finish_account_sheet(true);
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(mut ks) = self.keychain_sheet.take() {
            match key.code {
                KeyCode::Escape => {
                    self.keychain_sheet = Some(ks);
                    self.finish_keychain_sheet(false);
                }
                KeyCode::Enter => {
                    let no_pw = ks.no_password;
                    self.keychain_sheet = Some(ks);
                    if no_pw {
                        self.finish_keychain_sheet(false);
                        self.pending_action = Some(AppAction::OpenSettingsTab(SettingsTab::Security));
                    } else {
                        self.finish_keychain_sheet(true);
                    }
                }
                KeyCode::Backspace if !ks.no_password && ks.needs_unlock => {
                    ks.os_pass_input.pop();
                    ks.error = None;
                    self.keychain_sheet = Some(ks);
                }
                KeyCode::Char(c) if !ks.no_password && ks.needs_unlock && !key.ctrl && !key.alt && !c.is_control() && ks.os_pass_input.len() < 48 => {
                    ks.os_pass_input.push(c);
                    ks.error = None;
                    self.keychain_sheet = Some(ks);
                }
                _ => {
                    self.keychain_sheet = Some(ks);
                }
            }
            return;
        }
        if let Some(mut modal) = self.pass_modal.take() {
            match key.code {
                KeyCode::Escape => {
                    self.pass_authed = false;
                    self.state.insert(modal.target_var, Val::Bool(false));
                    self.push_log(String::from("PassKit: cancelado"));
                }
                KeyCode::Enter => {
                    self.pass_modal = Some(modal);
                    self.verify_pass_modal();
                }
                KeyCode::Backspace if !modal.no_password => {
                    modal.input.pop();
                    modal.error = None;
                    self.pass_modal = Some(modal);
                }
                KeyCode::Char(c) if !modal.no_password && !key.ctrl && !key.alt && !c.is_control() && modal.input.len() < 40 => {
                    modal.input.push(c);
                    modal.error = None;
                    self.pass_modal = Some(modal);
                }
                _ => {
                    self.pass_modal = Some(modal);
                }
            }
            return;
        }
        if let Some(inst) = self.app_install_modal.take() {
            let res = inst.on_key(key);
            if matches!(res, InstallModalResult::Open) {
                self.app_install_modal = Some(inst);
            } else {
                self.finish_install_modal(res);
            }
            return;
        }
        let Some(var) = self.focused_input.clone() else {
            return;
        };
        let mut s = self.state.get(&var).map(|v| v.as_string()).unwrap_or_default();
        let max_len = if self.focused_multiline { 512 } else { 96 };
        if key.ctrl {
            if matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
                crate::clipboard::set_text(&s);
            } else if matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
                for ch in crate::clipboard::get_text().chars() {
                    if s.len() >= max_len {
                        break;
                    }
                    if ch == '\n' && self.focused_multiline {
                        s.push('\n');
                    } else if !ch.is_control() {
                        s.push(ch);
                    }
                }
                self.state.insert(var, Val::Str(s));
            }
            return;
        }
        match key.code {
            KeyCode::Backspace => {
                s.pop();
                self.state.insert(var, Val::Str(s));
            }
            KeyCode::Enter if self.focused_multiline && s.len() < max_len => {
                s.push('\n');
                self.state.insert(var, Val::Str(s));
            }
            KeyCode::Char(c) if !key.alt && !c.is_control() && s.len() < max_len => {
                s.push(c);
                self.state.insert(var, Val::Str(s));
            }
            _ => {}
        }
    }

    pub fn on_scroll(&mut self, delta: i32) {
        let _vault = crate::appvault::enter(&self.app_id);
        if self.pass_modal.is_some() || self.app_install_modal.is_some() || self.account_sheet.is_some() {
            return;
        }
        if let Some((_, ref mut fp)) = self.file_picker {
            fp.on_scroll(delta);
            return;
        }
        self.scroll_y = (self.scroll_y + delta * 36).clamp(0, (self.max_scroll.get()).max(0));
    }
}

/// Cabeceras de NetKit: texto "Nombre: valor" (una por línea) o lista de textos.
/// Quita las que gestiona la propia pila HTTP y cualquier salto de línea (sin inyección).
fn netkit_headers(v: Option<&Val>) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    match v {
        Some(Val::List(items)) => raw.extend(items.iter().map(|x| x.as_string())),
        Some(other) => raw.extend(other.as_string().split('\n').map(String::from)),
        None => {}
    }
    raw.into_iter()
        .filter_map(|line| {
            let line: String = line.chars().filter(|c| *c != '\r' && *c != '\n').collect();
            let (k, val) = line.split_once(':')?;
            let k = k.trim();
            if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return None;
            }
            let lk = k.to_ascii_lowercase();
            if matches!(lk.as_str(), "host" | "content-length" | "connection" | "transfer-encoding") {
                return None;
            }
            Some(format!("{}: {}", k, val.trim()))
        })
        .collect()
}
