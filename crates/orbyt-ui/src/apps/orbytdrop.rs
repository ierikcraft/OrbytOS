//! OrbytDrop — share files between OrbytOS computers, AirDrop style, over PocketBase
//! (the same backend as OrbytAccount and Messages).
//!
//! - **Presence** (`drop_presence`): every visible computer publishes its OrbytAccount, device
//!   name and visibility every minute. "Cerca de ti" lists the ones seen in the last 3 minutes.
//!   In *Solo contactos* mode the record carries hashes (SHA-256) of the e-mails of your
//!   Messages contacts instead of the e-mails themselves, and only they see you.
//! - **Transfers** (`drop_transfers` + `drop_chunks`): the file goes up in base64 chunks;
//!   the receiver gets a notification and accepts or declines. Accepted files land in
//!   `~/Downloads`; the chunks are deleted from the server afterwards.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient, stroke_circle_subpixel};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, net, persist, random, thread, timer};

use crate::account;
use crate::apps::{AppAction, AppContext, AppId};
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::json::Json;
use crate::notifications::{self, NotifKind};
use crate::pocketbase::{self, json_escape, json_obj_raw, pb_filter_escape, COL_DROP_CHUNKS, COL_DROP_PRESENCE, COL_DROP_TRANSFERS};
use crate::prefs::{self, DropVisibility};
use crate::theme::{Theme, ThemeMode};
use crate::widgets::{self, ButtonStyle};

/// Raw bytes per chunk (base64 grows it to ~512 KiB per request).
const CHUNK_BYTES: usize = 384 * 1024;
pub const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;
const PRESENCE_WINDOW_MS: i64 = 180_000;
const PRESENCE_EVERY_MS: u64 = 60_000;
const BG_EVERY_MS: u64 = 25_000;
const OPEN_EVERY_MS: u64 = 8_000;

#[derive(Clone, Debug, Default)]
struct Peer {
    email: String,
    name: String,
    device: String,
    device_id: String,
}

#[derive(Clone, Debug, Default)]
struct Transfer {
    id: String,
    sender_email: String,
    sender_name: String,
    sender_device: String,
    recipient_email: String,
    file_name: String,
    size: u64,
    chunks: u32,
    status: String,
    created_label: String,
}

#[derive(Default)]
struct Shared {
    nearby: Vec<Peer>,
    incoming: Vec<Transfer>,
    outgoing: Vec<Transfer>,
    contacts: Vec<String>,
    status: String,
    status_ok: bool,
    /// (file name, chunks done, chunks total) of the running upload or download.
    progress: Option<(String, u32, u32)>,
    /// Where accepted transfers were saved: (transfer id, path).
    saved: Vec<(String, String)>,
    loaded_once: bool,
    gen: u64,
}

static SHARED: SpinLock<Option<Shared>> = SpinLock::new(None);
static REFRESHING: AtomicBool = AtomicBool::new(false);
static WORKING: AtomicBool = AtomicBool::new(false);
static LAST_BG_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PRESENCE_MS: AtomicU64 = AtomicU64::new(0);
static PRESENCE_CLEARED: AtomicBool = AtomicBool::new(false);
static NOTIFIED: SpinLock<Vec<String>> = SpinLock::new(Vec::new());
static PENDING_FILE: SpinLock<Option<String>> = SpinLock::new(None);

fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    let mut g = SHARED.lock();
    let s = g.get_or_insert_with(Shared::default);
    let r = f(s);
    s.gen = s.gen.wrapping_add(1);
    r
}

fn shared_gen() -> u64 {
    SHARED.lock().as_ref().map(|s| s.gen).unwrap_or(0)
}

fn set_status(msg: impl Into<String>, ok: bool) {
    let m = msg.into();
    with_shared(|s| {
        s.status = m;
        s.status_ok = ok;
    });
}

/// Explorer → "Enviar con OrbytDrop…": the file to preselect when the app opens.
pub fn set_pending_file(path: &str) {
    *PENDING_FILE.lock() = Some(String::from(path));
}

fn me() -> Option<(String, String)> {
    if !account::signed_in() {
        return None;
    }
    let p = account::profile()?;
    let email = p.email.trim().to_ascii_lowercase();
    if email.is_empty() {
        return None;
    }
    let name = if p.name.trim().is_empty() { p.first_name() } else { p.name.clone() };
    Some((email, name))
}

fn device_name() -> String {
    let n = prefs::snapshot().computer_name;
    if n.trim().is_empty() { String::from("OrbytOS") } else { n }
}

fn device_id() -> String {
    let (_, _, dev) = prefs::account_data();
    if !dev.is_empty() {
        return dev;
    }
    let h = random::sha256(device_name().as_bytes());
    hex(&h[..8])
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{:02x}", x));
    }
    s
}

fn email_hash(email: &str) -> String {
    let h = random::sha256(email.trim().to_ascii_lowercase().as_bytes());
    hex(&h[..8])
}

fn now_ms() -> i64 {
    crate::apps::backup::now_unix() * 1000 + (timer::uptime_ms() % 1000) as i64
}

fn num(j: &Json, k: &str) -> f64 {
    match j.get(k) {
        Some(Json::Num(n)) => *n,
        Some(Json::Str(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn parse_transfer(j: &Json) -> Transfer {
    Transfer {
        id: j.text_of("id"),
        sender_email: j.text_of("sender_email"),
        sender_name: j.text_of("sender_name"),
        sender_device: j.text_of("sender_device"),
        recipient_email: j.text_of("recipient_email"),
        file_name: j.text_of("file_name"),
        size: num(j, "size_bytes") as u64,
        chunks: num(j, "chunks") as u32,
        status: j.text_of("status"),
        created_label: j.text_of("created_label"),
    }
}

fn network_ready() -> bool {
    prefs::is_network_allowed() && net::is_ready() && !pocketbase::in_backoff()
}

/// May `sender` send to us with the current visibility?
fn accepts_from(sender: &str, my_email: &str, contacts: &[String]) -> bool {
    match prefs::a11y().drop_visibility {
        DropVisibility::Off => false,
        DropVisibility::Everyone => true,
        DropVisibility::Contacts => sender == my_email || contacts.iter().any(|c| c == sender),
    }
}

// ───────────────────────────── Network work (threads) ─────────────────────────────

fn load_contacts(my_email: &str) -> Vec<String> {
    let f = format!("user_a_email='{0}' || user_b_email='{0}'", pb_filter_escape(my_email));
    let items = pocketbase::list_records_ex(
        pocketbase::COL_CHATS,
        Some(&f),
        None,
        100,
        1,
        Some("user_a_email,user_b_email"),
        pocketbase::BG_TIMEOUT_MS,
    )
    .unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for c in items {
        for k in ["user_a_email", "user_b_email"] {
            let e = c.text_of(k).trim().to_ascii_lowercase();
            if !e.is_empty() && e != my_email && !out.contains(&e) {
                out.push(e);
            }
        }
    }
    out
}

fn publish_presence(my_email: &str, my_name: &str, contacts: &[String]) -> Result<(), String> {
    let vis = prefs::a11y().drop_visibility;
    let dev = device_id();
    let filter = format!("account_email='{}' && device_id='{}'", pb_filter_escape(my_email), pb_filter_escape(&dev));
    let existing = pocketbase::list_records_ex(COL_DROP_PRESENCE, Some(&filter), None, 5, 1, Some("id"), pocketbase::BG_TIMEOUT_MS)?;
    if vis == DropVisibility::Off {
        for r in existing {
            let _ = pocketbase::delete_record(COL_DROP_PRESENCE, &r.text_of("id"));
        }
        PRESENCE_CLEARED.store(true, Ordering::Release);
        return Ok(());
    }
    PRESENCE_CLEARED.store(false, Ordering::Release);
    let allow: Vec<String> = contacts.iter().map(|c| email_hash(c)).collect();
    let body = json_obj_raw(&[
        ("account_email", json_escape(my_email)),
        ("name", json_escape(my_name)),
        ("device_name", json_escape(&device_name())),
        ("device_id", json_escape(&dev)),
        ("visibility", json_escape(if vis == DropVisibility::Everyone { "everyone" } else { "contacts" })),
        ("allow_hashes", json_escape(&allow.join(","))),
        ("last_seen_ms", format!("{}", now_ms())),
    ]);
    match existing.first() {
        Some(r) => pocketbase::update_record(COL_DROP_PRESENCE, &r.text_of("id"), &body).map(|_| ()),
        None => pocketbase::create_record(COL_DROP_PRESENCE, &body).map(|_| ()),
    }
}

fn load_nearby(my_email: &str) -> Vec<Peer> {
    let since = now_ms() - PRESENCE_WINDOW_MS;
    let f = format!("last_seen_ms > {}", since);
    let items = pocketbase::list_records_ex(COL_DROP_PRESENCE, Some(&f), Some("-last_seen_ms"), 60, 1, None, pocketbase::BG_TIMEOUT_MS)
        .unwrap_or_default();
    let my_dev = device_id();
    let my_hash = email_hash(my_email);
    let mut out: Vec<Peer> = Vec::new();
    for j in items {
        let p = Peer {
            email: j.text_of("account_email").trim().to_ascii_lowercase(),
            name: j.text_of("name"),
            device: j.text_of("device_name"),
            device_id: j.text_of("device_id"),
        };
        if p.email.is_empty() || p.device_id == my_dev {
            continue;
        }
        let vis = j.text_of("visibility");
        let allowed = vis == "everyone"
            || p.email == my_email
            || (vis == "contacts" && j.text_of("allow_hashes").split(',').any(|h| h == my_hash));
        if allowed && !out.iter().any(|o| o.device_id == p.device_id) {
            out.push(p);
        }
    }
    out
}

fn load_transfers(field: &str, my_email: &str) -> Vec<Transfer> {
    let f = format!("{}='{}'", field, pb_filter_escape(my_email));
    pocketbase::list_records_ex(COL_DROP_TRANSFERS, Some(&f), Some("-created"), 30, 1, None, pocketbase::BG_TIMEOUT_MS)
        .unwrap_or_default()
        .iter()
        .map(parse_transfer)
        .collect()
}

/// Presence + nearby + transfers, then notifications for new incoming files.
fn refresh_all(with_nearby: bool) {
    let Some((my_email, my_name)) = me() else {
        REFRESHING.store(false, Ordering::Release);
        return;
    };
    let contacts = load_contacts(&my_email);
    let now = timer::uptime_ms();
    let vis = prefs::a11y().drop_visibility;
    let presence_due = now.saturating_sub(LAST_PRESENCE_MS.load(Ordering::Acquire)) >= PRESENCE_EVERY_MS
        || LAST_PRESENCE_MS.load(Ordering::Acquire) == 0;
    if (vis != DropVisibility::Off && presence_due) || (vis == DropVisibility::Off && !PRESENCE_CLEARED.load(Ordering::Acquire)) {
        if publish_presence(&my_email, &my_name, &contacts).is_err() {
            pocketbase::note_network_failure(30_000);
        }
        LAST_PRESENCE_MS.store(now.max(1), Ordering::Release);
    }
    let nearby = if with_nearby { Some(load_nearby(&my_email)) } else { None };
    let incoming: Vec<Transfer> = load_transfers("recipient_email", &my_email)
        .into_iter()
        .filter(|t| t.status != "uploading" && (t.status != "pending" || accepts_from(&t.sender_email, &my_email, &contacts)))
        .collect();
    let outgoing = load_transfers("sender_email", &my_email);

    // Notify each new pending file once.
    {
        let mut seen = NOTIFIED.lock();
        for t in incoming.iter().filter(|t| t.status == "pending") {
            if seen.iter().any(|s| s == &t.id) {
                continue;
            }
            seen.push(t.id.clone());
            let who = if t.sender_name.is_empty() { t.sender_email.clone() } else { t.sender_name.clone() };
            notifications::push_with_action(
                "orbytdrop",
                "OrbytDrop",
                &format!("{} quiere compartir un archivo", who),
                &format!("{} · {} · desde {}", t.file_name, crate::apps::backup::human_size(t.size), t.sender_device),
                NotifKind::Info,
                Some(AppId::OrbytDrop),
                None,
            );
        }
    }
    with_shared(|s| {
        if let Some(n) = nearby {
            s.nearby = n;
        }
        s.incoming = incoming;
        s.outgoing = outgoing;
        s.contacts = contacts;
        s.loaded_once = true;
    });
    REFRESHING.store(false, Ordering::Release);
}

fn spawn_refresh(with_nearby: bool) {
    if REFRESHING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    if thread::spawn("drop-sync", move || refresh_all(with_nearby)).is_err() {
        REFRESHING.store(false, Ordering::Release);
    }
}

/// Heartbeat from the desktop: keeps presence alive and notifies incoming files even with
/// the app closed.
pub fn background_poll() {
    if me().is_none() || !network_ready() {
        return;
    }
    let now = timer::uptime_ms();
    let last = LAST_BG_MS.load(Ordering::Acquire);
    if last == 0 {
        LAST_BG_MS.store(now.max(1), Ordering::Release);
        return;
    }
    if now.saturating_sub(last) < BG_EVERY_MS {
        return;
    }
    LAST_BG_MS.store(now, Ordering::Release);
    spawn_refresh(false);
}

fn upload(path: String, to_email: String) {
    let done = |msg: String, ok: bool| {
        with_shared(|s| {
            s.progress = None;
            s.status = msg;
            s.status_ok = ok;
        });
        WORKING.store(false, Ordering::Release);
    };
    let Some((my_email, my_name)) = me() else {
        return done(String::from("Inicia sesión con tu OrbytAccount."), false);
    };
    let data = match fs::read_file(&path) {
        Ok(d) => d,
        Err(e) => return done(format!("No se pudo leer el archivo: {}", e), false),
    };
    if data.len() > MAX_FILE_BYTES {
        return done(format!("El archivo supera el máximo de {}.", crate::apps::backup::human_size(MAX_FILE_BYTES as u64)), false);
    }
    let name = String::from(path.rsplit('/').next().unwrap_or("archivo"));
    let chunks = data.len().div_ceil(CHUNK_BYTES).max(1) as u32;
    let body = json_obj_raw(&[
        ("sender_email", json_escape(&my_email)),
        ("sender_name", json_escape(&my_name)),
        ("sender_device", json_escape(&device_name())),
        ("recipient_email", json_escape(&to_email)),
        ("file_name", json_escape(&name)),
        ("size_bytes", format!("{}", data.len())),
        ("chunks", format!("{}", chunks)),
        ("status", json_escape("uploading")),
        ("created_label", json_escape(&pocketbase::now_label())),
    ]);
    let rec = match pocketbase::create_record(COL_DROP_TRANSFERS, &body) {
        Ok(r) => r,
        Err(e) => return done(e, false),
    };
    let tid = rec.text_of("id");
    for i in 0..chunks {
        with_shared(|s| s.progress = Some((name.clone(), i, chunks)));
        let a = i as usize * CHUNK_BYTES;
        let b = (a + CHUNK_BYTES).min(data.len());
        let cb = json_obj_raw(&[
            ("transfer_id", json_escape(&tid)),
            ("idx", format!("{}", i)),
            ("data_b64", json_escape(&pocketbase::base64_encode(&data[a..b]))),
        ]);
        if let Err(e) = pocketbase::create_record(COL_DROP_CHUNKS, &cb) {
            let _ = pocketbase::update_record(COL_DROP_TRANSFERS, &tid, &json_obj_raw(&[("status", json_escape("failed"))]));
            return done(format!("Error al enviar: {}", e), false);
        }
    }
    let _ = pocketbase::update_record(COL_DROP_TRANSFERS, &tid, &json_obj_raw(&[("status", json_escape("pending"))]));
    done(format!("«{}» enviado. Esperando a que lo acepten…", name), true);
    REFRESHING.store(false, Ordering::Release);
    spawn_refresh(false);
}

fn delete_chunks(tid: &str) {
    let f = format!("transfer_id='{}'", pb_filter_escape(tid));
    for _ in 0..20 {
        let ids = pocketbase::list_records_ex(COL_DROP_CHUNKS, Some(&f), None, 50, 1, Some("id"), pocketbase::BG_TIMEOUT_MS)
            .unwrap_or_default();
        if ids.is_empty() {
            break;
        }
        for r in ids {
            let _ = pocketbase::delete_record(COL_DROP_CHUNKS, &r.text_of("id"));
        }
    }
}

fn unique_download_path(name: &str) -> String {
    let dir = format!("{}/Downloads", fs::home_dir());
    let _ = fs::mkdir(&dir);
    let clean: String = name.chars().filter(|c| *c != '/' && !c.is_control()).collect();
    let clean = if clean.trim().is_empty() { String::from("archivo") } else { clean };
    let mut p = format!("{}/{}", dir, clean);
    let (stem, ext) = match clean.rfind('.') {
        Some(i) if i > 0 => (String::from(&clean[..i]), String::from(&clean[i..])),
        _ => (clean.clone(), String::new()),
    };
    let mut n = 2;
    while fs::exists(&p) {
        p = format!("{}/{} ({}){}", dir, stem, n, ext);
        n += 1;
    }
    p
}

fn download(t: Transfer) {
    let done = |msg: String, ok: bool| {
        with_shared(|s| {
            s.progress = None;
            s.status = msg;
            s.status_ok = ok;
        });
        WORKING.store(false, Ordering::Release);
    };
    let mut out: Vec<u8> = Vec::with_capacity(t.size as usize);
    let f_base = format!("transfer_id='{}'", pb_filter_escape(&t.id));
    for i in 0..t.chunks.max(1) {
        with_shared(|s| s.progress = Some((t.file_name.clone(), i, t.chunks.max(1))));
        let f = format!("{} && idx={}", f_base, i);
        let items = match pocketbase::list_records_ex(COL_DROP_CHUNKS, Some(&f), None, 1, 1, Some("data_b64"), 20_000) {
            Ok(v) => v,
            Err(e) => return done(format!("Error al recibir: {}", e), false),
        };
        let Some(c) = items.first() else {
            return done(String::from("Faltan partes del archivo en el servidor."), false);
        };
        out.extend_from_slice(&pocketbase::base64_decode(&c.text_of("data_b64")));
    }
    if out.len() as u64 != t.size {
        return done(String::from("El archivo recibido está incompleto."), false);
    }
    let path = unique_download_path(&t.file_name);
    if let Err(e) = fs::write_file(&path, &out) {
        return done(format!("No se pudo guardar: {}", e), false);
    }
    persist::mark_dirty();
    let _ = pocketbase::update_record(COL_DROP_TRANSFERS, &t.id, &json_obj_raw(&[("status", json_escape("accepted"))]));
    delete_chunks(&t.id);
    with_shared(|s| s.saved.push((t.id.clone(), path.clone())));
    notifications::push_with_action(
        "orbytdrop",
        "OrbytDrop",
        "Archivo recibido",
        &format!("Guardado en {}", path),
        NotifKind::Success,
        Some(AppId::Explorer),
        Some(format!("{}/Downloads", fs::home_dir())),
    );
    done(format!("«{}» guardado en Descargas.", t.file_name), true);
    spawn_refresh(false);
}

fn decline(t: Transfer) {
    let _ = pocketbase::update_record(COL_DROP_TRANSFERS, &t.id, &json_obj_raw(&[("status", json_escape("declined"))]));
    delete_chunks(&t.id);
    set_status(format!("Has rechazado «{}».", t.file_name), true);
    WORKING.store(false, Ordering::Release);
    spawn_refresh(false);
}

fn cancel(t: Transfer) {
    delete_chunks(&t.id);
    let _ = pocketbase::delete_record(COL_DROP_TRANSFERS, &t.id);
    set_status(format!("Envío de «{}» cancelado.", t.file_name), true);
    WORKING.store(false, Ordering::Release);
    spawn_refresh(false);
}

fn run_job(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    if WORKING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        set_status("Espera a que termine la transferencia en curso.", false);
        return false;
    }
    if thread::spawn(name, f).is_err() {
        WORKING.store(false, Ordering::Release);
        set_status("No se pudo iniciar la transferencia.", false);
        return false;
    }
    true
}

// ───────────────────────────── App ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Visibility(u8),
    Peer(usize),
    PickFile,
    ClearFile,
    EmailField,
    Send,
    TabIn,
    TabOut,
    Accept(usize),
    Decline(usize),
    Reveal(usize),
    Cancel(usize),
    SignIn,
    Refresh,
}

pub struct OrbytDropApp {
    file: Option<(String, u64)>,
    target: Option<usize>,
    email: String,
    email_focus: bool,
    tab_out: bool,
    picker: Option<FilePickerModal>,
    last_open_ms: u64,
    seen_gen: u64,
    hits: RefCell<Vec<(Rect, Hit)>>,
    list_scroll: i32,
}

impl OrbytDropApp {
    pub fn new() -> Self {
        let mut a = Self {
            file: None,
            target: None,
            email: String::new(),
            email_focus: false,
            tab_out: false,
            picker: None,
            last_open_ms: 0,
            seen_gen: 0,
            hits: RefCell::new(Vec::new()),
            list_scroll: 0,
        };
        a.take_pending_file();
        a
    }

    fn take_pending_file(&mut self) {
        if let Some(p) = PENDING_FILE.lock().take() {
            let size = fs::file_size(&p).unwrap_or(0) as u64;
            self.file = Some((p, size));
        }
    }

    pub fn tick(&mut self) -> bool {
        self.take_pending_file();
        let now = timer::uptime_ms();
        if me().is_some() && network_ready() && now.saturating_sub(self.last_open_ms) >= OPEN_EVERY_MS {
            self.last_open_ms = now;
            spawn_refresh(true);
        }
        let g = shared_gen();
        let changed = g != self.seen_gen;
        self.seen_gen = g;
        changed || WORKING.load(Ordering::Acquire)
    }

    fn send(&mut self) {
        let Some((path, _)) = self.file.clone() else {
            set_status("Elige primero un archivo.", false);
            return;
        };
        let to = if let Some(i) = self.target {
            match with_shared(|s| s.nearby.get(i).cloned()) {
                Some(p) => p.email,
                None => {
                    set_status("Ese dispositivo ya no está cerca.", false);
                    return;
                }
            }
        } else {
            let e = self.email.trim().to_ascii_lowercase();
            if !e.contains('@') {
                set_status("Toca un dispositivo cercano o escribe un correo de OrbytAccount.", false);
                return;
            }
            e
        };
        if !network_ready() {
            set_status("Sin conexión a Internet.", false);
            return;
        }
        if run_job("drop-send", move || upload(path, to)) {
            set_status("Enviando…", true);
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        let dark = theme.mode == ThemeMode::Dark;
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);
        let (nearby, incoming, outgoing, status, status_ok, progress, saved, loaded) = {
            let g = SHARED.lock();
            match g.as_ref() {
                Some(s) => (
                    s.nearby.clone(),
                    s.incoming.clone(),
                    s.outgoing.clone(),
                    s.status.clone(),
                    s.status_ok,
                    s.progress.clone(),
                    s.saved.clone(),
                    s.loaded_once,
                ),
                None => (Vec::new(), Vec::new(), Vec::new(), String::new(), true, None, Vec::new(), false),
            }
        };

        let left_w = (rect.w * 56 / 100).max(380);
        let left = Rect::new(rect.x, rect.y, left_w, rect.h);
        let right = Rect::new(rect.x + left_w, rect.y, rect.w - left_w, rect.h);

        // ── Left: radar ─────────────────────────────────────
        fill_rounded_rect_vgradient(
            canvas, left.x, left.y, left.w, left.h, 0,
            if dark { Color::rgb(16, 30, 56) } else { Color::rgb(222, 238, 255) },
            if dark { Color::rgb(20, 22, 30) } else { Color::rgb(246, 248, 252) },
        );
        draw_text(canvas, left.x + 20, left.y + 16, "OrbytDrop", FontStyle::Ui14Bold, theme.text_primary);
        let me_ = me();
        if me_.is_none() {
            draw_text_clipped(canvas, left.x + 20, left.y + 40, left.w - 40, "Inicia sesión con tu OrbytAccount para usar OrbytDrop.", FontStyle::Ui12, theme.text_secondary);
            let b = Rect::new(left.x + 20, left.y + 66, 190, 30);
            widgets::draw_button(canvas, b, "Abrir OrbytAccount", ButtonStyle::Primary, false, theme);
            hits.push((b, Hit::SignIn));
        } else {
            draw_text(canvas, left.x + 20, left.y + 38, "Puedo recibir de:", FontStyle::Ui12, theme.text_secondary);
            let seg = Rect::new(left.x + 130, left.y + 34, (left.w - 150).min(290), 24);
            let vis = prefs::a11y().drop_visibility;
            let idx = match vis {
                DropVisibility::Off => 0,
                DropVisibility::Contacts => 1,
                DropVisibility::Everyone => 2,
            };
            widgets::draw_segmented(canvas, seg, &["Nadie", "Contactos", "Todos"], idx, theme);
            let third = seg.w / 3;
            for i in 0..3 {
                hits.push((Rect::new(seg.x + i * third, seg.y, third, seg.h), Hit::Visibility(i as u8)));
            }
        }

        let cx = left.x + left.w / 2;
        let cy = left.y + 74 + (left.h - 74 - 150) / 2;
        let rmax = ((left.h - 74 - 170) / 2).min(left.w / 2 - 40).max(60);
        let pulse = ((timer::uptime_ms() / 30) % 60) as i32;
        for k in 1..=3 {
            let r = rmax * k / 3;
            stroke_circle_subpixel(canvas, cx * 16, cy * 16, r * 16, 16, theme.accent.with_alpha(70 - k as u8 * 15));
        }
        let pr = rmax * pulse / 60;
        stroke_circle_subpixel(canvas, cx * 16, cy * 16, pr.max(1) * 16, 20, theme.accent.with_alpha((120 - pulse * 2).max(0) as u8));
        // Me in the centre
        fill_circle_aa(canvas, cx, cy, 24, theme.accent);
        if !account::draw_photo(canvas, cx, cy, 22) {
            let ini = me_.as_ref().and_then(|(_, n)| n.chars().next()).unwrap_or('?').to_uppercase().next().unwrap_or('?');
            let mut b = [0u8; 4];
            let s = ini.encode_utf8(&mut b);
            let w = measure_text(s, FontStyle::Ui14Bold).0;
            draw_text(canvas, cx - w / 2, cy - 9, s, FontStyle::Ui14Bold, Color::WHITE);
        }
        let my_dev = device_name();
        let w = measure_text(&my_dev, FontStyle::Ui12).0;
        draw_text(canvas, cx - w / 2, cy + 28, &my_dev, FontStyle::Ui12, theme.text_secondary);

        if me_.is_some() {
            if nearby.is_empty() {
                let msg = if loaded { "Buscando dispositivos cercanos…" } else { "Conectando…" };
                let mw = measure_text(msg, FontStyle::Ui12).0;
                draw_text(canvas, cx - mw / 2, cy + rmax + 10, msg, FontStyle::Ui12, theme.text_muted);
            }
            let n = nearby.len().max(1) as i32;
            for (i, p) in nearby.iter().enumerate().take(10) {
                // Spread peers around the outer ring.
                let ang = (i as i32 * 3600 / n + 450) % 3600; // tenths of a degree
                let (s, c) = sin_cos_deg10(ang);
                let px = cx + (rmax * 2 / 3 + 12) * c / 1000;
                let py = cy + (rmax * 2 / 3 + 12) * s / 1000;
                let sel = self.target == Some(i);
                let col = avatar_color(&p.email);
                if sel {
                    fill_circle_aa(canvas, px, py, 27, theme.accent);
                }
                fill_circle_aa(canvas, px, py, 23, col);
                let ini = p.name.chars().next().unwrap_or('?').to_uppercase().next().unwrap_or('?');
                let mut b = [0u8; 4];
                let st = ini.encode_utf8(&mut b);
                let iw = measure_text(st, FontStyle::Ui14Bold).0;
                draw_text(canvas, px - iw / 2, py - 9, st, FontStyle::Ui14Bold, Color::WHITE);
                let label = if p.name.is_empty() { p.email.clone() } else { p.name.clone() };
                let lw = measure_text(&label, FontStyle::Ui12).0.min(130);
                draw_text_clipped(canvas, px - lw / 2, py + 27, 130, &label, FontStyle::Ui12, theme.text_primary);
                let dw = measure_text(&p.device, FontStyle::Ui12).0.min(130);
                draw_text_clipped(canvas, px - dw / 2, py + 43, 130, &p.device, FontStyle::Ui12, theme.text_muted);
                hits.push((Rect::new(px - 30, py - 30, 60, 76), Hit::Peer(i)));
            }
        }

        // Bottom of left: file + destination + send
        let by = left.bottom() - 132;
        widgets::draw_card(canvas, Rect::new(left.x + 16, by, left.w - 32, 116), 12, theme);
        match &self.file {
            Some((p, size)) => {
                orbyt_gfx::emoji::draw(canvas, left.x + 28, by + 12, 22, '📋');
                let name = p.rsplit('/').next().unwrap_or(p);
                draw_text_clipped(canvas, left.x + 58, by + 12, left.w - 200, name, FontStyle::Ui14, theme.text_primary);
                draw_text(canvas, left.x + 58, by + 30, &crate::apps::backup::human_size(*size), FontStyle::Ui12, theme.text_muted);
                let cb = Rect::new(left.right() - 120, by + 12, 88, 26);
                widgets::draw_button(canvas, cb, "Cambiar…", ButtonStyle::Secondary, false, theme);
                hits.push((cb, Hit::PickFile));
                let xb = Rect::new(cb.x - 34, by + 12, 26, 26);
                widgets::draw_button(canvas, xb, "×", ButtonStyle::Ghost, false, theme);
                hits.push((xb, Hit::ClearFile));
            }
            None => {
                let b = Rect::new(left.x + 28, by + 12, 170, 30);
                widgets::draw_button(canvas, b, "Elegir archivo…", ButtonStyle::Secondary, false, theme);
                hits.push((b, Hit::PickFile));
                draw_text(canvas, b.right() + 10, by + 19, "o «Enviar con OrbytDrop» en Explorer", FontStyle::Ui12, theme.text_muted);
            }
        }
        let er = Rect::new(left.x + 28, by + 60, left.w - 176, 30);
        let target_label = self.target.and_then(|i| nearby.get(i)).map(|p| {
            format!("Para: {} ({})", if p.name.is_empty() { &p.email } else { &p.name }, p.device)
        });
        match target_label {
            Some(t) => {
                fill_rounded_rect(canvas, er.x, er.y, er.w, er.h, 8, theme.accent.with_alpha(40));
                draw_text_clipped(canvas, er.x + 10, er.y + 8, er.w - 20, &t, FontStyle::Ui12, theme.text_primary);
                hits.push((er, Hit::EmailField));
            }
            None => {
                widgets::draw_input(canvas, er, &self.email, "…o correo de OrbytAccount", self.email_focus, ctx.cursor_blink_on, false, theme);
                hits.push((er, Hit::EmailField));
            }
        }
        let sb = Rect::new(left.right() - 140, by + 60, 108, 30);
        let busy = WORKING.load(Ordering::Acquire);
        widgets::draw_button(canvas, sb, if busy { "…" } else { "Enviar" }, ButtonStyle::Primary, false, theme);
        hits.push((sb, Hit::Send));
        if let Some((name, d, t)) = &progress {
            let pb = Rect::new(left.x + 28, by + 98, left.w - 56, 6);
            fill_rounded_rect(canvas, pb.x, pb.y, pb.w, pb.h, 3, theme.divider);
            let fw = (pb.w * (*d as i32 + 1) / (*t as i32).max(1)).clamp(6, (pb.w).max(6));
            fill_rounded_rect(canvas, pb.x, pb.y, fw, pb.h, 3, theme.accent);
            let _ = name;
        } else if !status.is_empty() {
            draw_text_clipped(canvas, left.x + 28, by + 95, left.w - 56, &status, FontStyle::Ui12, if status_ok { theme.success } else { theme.danger });
        }

        // ── Right: transfers ─────────────────────────────────
        canvas.fill_rect(right.x, right.y, 1, right.h, theme.divider);
        let tabs = Rect::new(right.x + 16, right.y + 14, right.w - 64, 26);
        let pending = incoming.iter().filter(|t| t.status == "pending").count();
        let in_lbl = if pending > 0 { format!("Recibidos ({})", pending) } else { String::from("Recibidos") };
        widgets::draw_segmented(canvas, tabs, &[in_lbl.as_str(), "Enviados"], if self.tab_out { 1 } else { 0 }, theme);
        hits.push((Rect::new(tabs.x, tabs.y, tabs.w / 2, tabs.h), Hit::TabIn));
        hits.push((Rect::new(tabs.x + tabs.w / 2, tabs.y, tabs.w / 2, tabs.h), Hit::TabOut));
        let rf = Rect::new(right.right() - 42, right.y + 14, 28, 26);
        orbyt_gfx::emoji::draw(canvas, rf.x + 5, rf.y + 4, 18, '🔄');
        hits.push((rf, Hit::Refresh));

        let list: &Vec<Transfer> = if self.tab_out { &outgoing } else { &incoming };
        let mut y = right.y + 52 - self.list_scroll;
        canvas.push_clip(Rect::new(right.x, right.y + 48, right.w, right.h - 48));
        if list.is_empty() {
            let msg = if self.tab_out { "No has enviado nada todavía." } else { "Aquí aparecerán los archivos que te envíen." };
            draw_text_clipped(canvas, right.x + 18, y + 8, right.w - 36, msg, FontStyle::Ui12, theme.text_muted);
        }
        for (i, t) in list.iter().enumerate() {
            let row = Rect::new(right.x + 12, y, right.w - 24, 74);
            widgets::draw_card(canvas, row, 10, theme);
            orbyt_gfx::emoji::draw(canvas, row.x + 10, row.y + 10, 24, file_emoji(&t.file_name));
            draw_text_clipped(canvas, row.x + 42, row.y + 8, row.w - 52, &t.file_name, FontStyle::Ui14, theme.text_primary);
            let who = if self.tab_out {
                format!("Para {}", t.recipient_email)
            } else {
                format!("De {} · {}", if t.sender_name.is_empty() { &t.sender_email } else { &t.sender_name }, t.sender_device)
            };
            draw_text_clipped(canvas, row.x + 42, row.y + 27, row.w - 52, &who, FontStyle::Ui12, theme.text_secondary);
            let (st, col) = match t.status.as_str() {
                "pending" => ("Pendiente", theme.warning),
                "accepted" => ("Aceptado", theme.success),
                "declined" => ("Rechazado", theme.danger),
                "uploading" => ("Subiendo…", theme.accent),
                _ => ("Error", theme.danger),
            };
            let meta = format!("{} · {}", crate::apps::backup::human_size(t.size), t.created_label);
            draw_text_clipped(canvas, row.x + 42, row.y + 46, row.w - 200, &meta, FontStyle::Ui12, theme.text_muted);
            if !self.tab_out && t.status == "pending" {
                let ab = Rect::new(row.right() - 174, row.y + 40, 80, 26);
                widgets::draw_button(canvas, ab, "Aceptar", ButtonStyle::Primary, false, theme);
                hits.push((ab, Hit::Accept(i)));
                let db = Rect::new(row.right() - 88, row.y + 40, 78, 26);
                widgets::draw_button(canvas, db, "Rechazar", ButtonStyle::Secondary, false, theme);
                hits.push((db, Hit::Decline(i)));
            } else if !self.tab_out && saved.iter().any(|(id, _)| id == &t.id) {
                let ob = Rect::new(row.right() - 120, row.y + 40, 110, 26);
                widgets::draw_button(canvas, ob, "Mostrar", ButtonStyle::Secondary, false, theme);
                hits.push((ob, Hit::Reveal(i)));
            } else if self.tab_out && t.status == "pending" {
                let cb = Rect::new(row.right() - 100, row.y + 40, 90, 26);
                widgets::draw_button(canvas, cb, "Cancelar", ButtonStyle::Secondary, false, theme);
                hits.push((cb, Hit::Cancel(i)));
            } else {
                let w = widgets::draw_pill_badge(canvas, row.right() - 100, row.y + 44, st, col);
                let _ = w;
            }
            y += 82;
        }
        canvas.pop_clip();

        drop(hits);
        if let Some(p) = &self.picker {
            p.render(canvas, rect, theme);
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some(mut p) = self.picker.take() {
            match p.on_mouse_down(rect, mx, my) {
                PickerResult::Open => self.picker = Some(p),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.choose_file(&path),
            }
            return AppAction::None;
        }
        let hit = self.hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|(_, h)| *h);
        self.email_focus = false;
        let Some(hit) = hit else {
            return AppAction::None;
        };
        let (incoming, outgoing, saved) = {
            let g = SHARED.lock();
            g.as_ref()
                .map(|s| (s.incoming.clone(), s.outgoing.clone(), s.saved.clone()))
                .unwrap_or_default()
        };
        match hit {
            Hit::Visibility(i) => {
                prefs::update_a11y(|a| {
                    a.drop_visibility = match i {
                        0 => DropVisibility::Off,
                        2 => DropVisibility::Everyone,
                        _ => DropVisibility::Contacts,
                    }
                });
                LAST_PRESENCE_MS.store(0, Ordering::Release);
                spawn_refresh(true);
            }
            Hit::Peer(i) => {
                self.target = if self.target == Some(i) { None } else { Some(i) };
            }
            Hit::PickFile => {
                self.picker = Some(FilePickerModal::new("Archivo para OrbytDrop", &fs::home_dir(), ""));
            }
            Hit::ClearFile => self.file = None,
            Hit::EmailField => {
                self.target = None;
                self.email_focus = true;
            }
            Hit::Send => self.send(),
            Hit::TabIn => {
                self.tab_out = false;
                self.list_scroll = 0;
            }
            Hit::TabOut => {
                self.tab_out = true;
                self.list_scroll = 0;
            }
            Hit::Accept(i) => {
                if let Some(t) = incoming.get(i).cloned() {
                    run_job("drop-recv", move || download(t));
                }
            }
            Hit::Decline(i) => {
                if let Some(t) = incoming.get(i).cloned() {
                    run_job("drop-decline", move || decline(t));
                }
            }
            Hit::Cancel(i) => {
                if let Some(t) = outgoing.get(i).cloned() {
                    run_job("drop-cancel", move || cancel(t));
                }
            }
            Hit::Reveal(i) => {
                if let Some(t) = incoming.get(i) {
                    if let Some((_, path)) = saved.iter().find(|(id, _)| id == &t.id) {
                        if orbyt_gfx::image::is_image_filename(path) {
                            return AppAction::OpenImageFile(path.clone());
                        }
                        return AppAction::OpenExplorerDir(format!("{}/Downloads", fs::home_dir()));
                    }
                }
            }
            Hit::SignIn => return AppAction::OpenSettingsTab(crate::apps::settings::SettingsTab::Account),
            Hit::Refresh => {
                pocketbase::reset_backoff();
                self.last_open_ms = 0;
            }
        }
        AppAction::None
    }

    fn choose_file(&mut self, path: &str) {
        let size = fs::file_size(path).unwrap_or(0) as u64;
        if size as usize > MAX_FILE_BYTES {
            set_status(format!("El máximo por archivo es {}.", crate::apps::backup::human_size(MAX_FILE_BYTES as u64)), false);
            return;
        }
        self.file = Some((String::from(path), size));
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if let Some(mut p) = self.picker.take() {
            match p.on_key(Rect::new(0, 0, 0, 0), key) {
                PickerResult::Open => self.picker = Some(p),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.choose_file(&path),
            }
            return AppAction::None;
        }
        if !key.pressed || !self.email_focus {
            return AppAction::None;
        }
        match key.code {
            KeyCode::Enter => self.send(),
            KeyCode::Backspace => {
                self.email.pop();
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.email.len() < 96 => self.email.push(c),
            _ => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if let Some(p) = self.picker.as_mut() {
            p.on_scroll(delta);
            return;
        }
        self.list_scroll = (self.list_scroll + delta * 40).clamp(0, (30 * 82).max(0));
    }
}

fn file_emoji(name: &str) -> char {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => '🖼',
        "mp3" | "wav" | "ogg" | "flac" => '🎧',
        "avi" | "mp4" | "mkv" | "mov" => '🎬',
        "zip" | "orp" | "gz" | "tar" => '📦',
        "txt" | "md" | "orb" => '📝',
        "pdf" => '📕',
        _ => '📋',
    }
}

fn avatar_color(email: &str) -> Color {
    let h = random::sha256(email.as_bytes());
    const PALETTE: [Color; 6] = [
        Color::rgb(10, 132, 255),
        Color::rgb(48, 209, 88),
        Color::rgb(255, 159, 10),
        Color::rgb(191, 90, 242),
        Color::rgb(255, 69, 58),
        Color::rgb(100, 210, 255),
    ];
    PALETTE[h[0] as usize % PALETTE.len()]
}

/// (sin, cos) ×1000 of an angle in tenths of a degree (no floating point).
fn sin_cos_deg10(a: i32) -> (i32, i32) {
    // Bhaskara I's approximation, good to ~0.2 %.
    fn sin_deg(d: i32) -> i32 {
        let d = d.rem_euclid(360);
        let (d, sign) = if d > 180 { (d - 180, -1) } else { (d, 1) };
        sign * (4000 * d * (180 - d)) / (40500 - d * (180 - d))
    }
    let d = a / 10;
    (sin_deg(d), sin_deg(d + 90))
}
