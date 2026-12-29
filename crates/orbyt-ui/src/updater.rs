//! System updates: looks for a newer OrbytOS, downloads it and installs it.
//!
//! `tools/publish_update.py` publishes them. Two places are involved:
//!
//! - ErikCDN serves a small text file with JSON: the latest version, its hashes, a
//!   signature and the link to the download;
//! - the download itself (BOOTX64.EFI, gzip) is one file in OxtraCloud's Cloud Storage.
//!
//! Nothing is trusted because of where it came from: the JSON must carry a valid ECDSA
//! P-256 signature made with the private key that only the author has, and the download
//! must match the SHA-256 in it before it is even decompressed. The links are the only
//! part that is not signed, so they can be changed by hand if the file moves. Older or
//! equal builds are refused. Writing it to disk (and going back if the new system does
//! not start) is `orbyt_kernel::bootvol`'s job.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use orbyt_kernel::bootvol::{self, BootOutcome};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::net::ecc::Curve;
use orbyt_kernel::net::x509::{self, PublicKey};
use orbyt_kernel::{fs, net, persist, random, rtc, serial_println, thread, timer, version};

use crate::apps::AppId;
use crate::json::{self, Json};
use crate::notifications::{self, NotifKind};
use crate::prefs;

/// The JSON about the latest version (test builds can point to another server).
const LATEST_URL: &str = match option_env!("ORBYT_UPDATE_URL") {
    Some(u) => u,
    None => "https://cdn.erikhub.com/orbytos-update.txt",
};

/// Public half of the update key (uncompressed P-256 point). Its private half is in
/// `%USERPROFILE%\.orbytos\update-signing-key.pem` on the author's PC, never in the repo.
const UPDATE_KEY: &str = "04fd6d96511fbf51a9162de64f52af3d04f772de357b597cfeff3bc58578959a6c\
3ab9a81843277f08f0f3dee3a0da18ba69cefceb5d511007fe23bda3e943a618";

const MAGIC: &str = "ORBYTOS-UPDATE-2";
const MAX_PACKED: usize = 32 * 1024 * 1024;
/// The file is asked for in pieces, so a cut connection only repeats one of them.
const PART: usize = 1024 * 1024;

const FIRST_CHECK_MS: u64 = 60_000;
const CHECK_INTERVAL_MS: u64 = 6 * 3600 * 1000;
const RETRY_MS: u64 = 30 * 60 * 1000;
/// The desktop has to run this long before an update is considered good.
const CONFIRM_MS: u64 = 8_000;

/// Path (action_path) of the notifications that open Settings › Software update.
pub const NOTIF_PATH: &str = "update";
/// Remembers an update that did not start on this machine, so it is not announced again.
const FAILED_FILE: &str = "/Users/orbyt/.update_failed";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub build: u32,
    pub date: String,
    pub notes: Vec<String>,
    /// Download size.
    pub packed_size: usize,
    packed_sha256: String,
    size: usize,
    sha256: String,
    /// Where to download it from, in order of preference.
    urls: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Not checked yet.
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading(usize),
    Installing,
    /// Installed: used from the next start.
    Ready,
    Error(String),
}

#[derive(Clone)]
pub struct Status {
    pub stage: Stage,
    pub release: Option<Release>,
    /// Unix time of the last successful check (0 = never).
    pub checked_at: i64,
}

static STATUS: SpinLock<Status> = SpinLock::new(Status { stage: Stage::Idle, release: None, checked_at: 0 });
static BUSY: AtomicBool = AtomicBool::new(false);
static NEXT_CHECK_MS: AtomicU64 = AtomicU64::new(FIRST_CHECK_MS);
static NOTIFIED_BUILD: AtomicU32 = AtomicU32::new(0);
/// Build undone at this start (0 = none), until the desktop can tell the user.
static ROLLED_BACK: AtomicU32 = AtomicU32::new(0);
/// Changes with every visible change, so Settings knows when to redraw.
static GENERATION: AtomicU32 = AtomicU32::new(0);

pub fn status() -> Status {
    STATUS.lock().clone()
}

pub fn generation() -> u32 {
    GENERATION.load(Ordering::Acquire)
}

fn set(f: impl FnOnce(&mut Status)) {
    f(&mut STATUS.lock());
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

fn set_stage(stage: Stage) {
    set(|s| s.stage = stage);
}

/// False on OrbytOS Web (the website updates it) and when there is no OrbytOS disk.
pub fn supported() -> bool {
    bootvol::available()
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Acquire)
}

fn now_unix() -> i64 {
    rtc::datetime_to_unix(rtc::read_datetime())
}

/// At start-up, before the saved state is loaded.
pub fn on_boot() {
    if let BootOutcome::RolledBack(build) = bootvol::check_boot() {
        ROLLED_BACK.store(build, Ordering::Release);
    }
    if option_env!("ORBYT_UPDATE_CRASH").is_some() {
        panic!("compilación de prueba: esta actualización falla a propósito");
    }
}

// ───────────────────────────── the latest version ─────────────────────────────

fn unhex(s: &str) -> Option<Vec<u8>> {
    let b = s.trim().as_bytes();
    if b.is_empty() || b.len() % 2 != 0 {
        return None;
    }
    b.chunks(2)
        .map(|c| Some(((c[0] as char).to_digit(16)? * 16 + (c[1] as char).to_digit(16)?) as u8))
        .collect()
}

fn sha256_hex(data: &[u8]) -> String {
    crate::keysign::hex_encode(&random::sha256(data))
}

/// What the signature covers. `signed_text` in `publish_update.py` must match it.
fn signed_text(r: &Release) -> String {
    let mut t = format!(
        "{}\nversion={}\nbuild={}\ndate={}\npacked_size={}\npacked_sha256={}\nsize={}\nsha256={}\n",
        MAGIC, r.version, r.build, r.date, r.packed_size, r.packed_sha256, r.size, r.sha256
    );
    for n in &r.notes {
        t.push_str(&format!("note={}\n", n));
    }
    t
}

/// Reads the JSON and checks its signature.
fn parse_manifest(raw: &[u8]) -> Result<Release, String> {
    let bad = || String::from("La información de la actualización está dañada.");
    let text = core::str::from_utf8(raw).map_err(|_| bad())?;
    let j = json::parse(text.trim_start_matches('\u{feff}').trim()).ok_or_else(bad)?;
    if j.str_of("format") != Some(MAGIC) {
        return Err(String::from("Esta actualización necesita una versión más nueva del actualizador."));
    }
    let num = |k: &str| j.text_of(k).parse::<usize>().unwrap_or(0);
    let test_server = option_env!("ORBYT_UPDATE_URL").is_some();
    let r = Release {
        version: j.text_of("version"),
        build: j.text_of("build").parse().unwrap_or(0),
        date: j.text_of("date"),
        notes: j
            .get("notes")
            .map(Json::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(|n| if let Json::Str(s) = n { Some(s.clone()) } else { None })
            .collect(),
        packed_size: num("packed_size"),
        packed_sha256: j.text_of("packed_sha256"),
        size: num("size"),
        sha256: j.text_of("sha256"),
        urls: ["url", "mirror"]
            .iter()
            .filter_map(|k| j.str_of(k))
            .map(|u| String::from(u.trim()))
            .filter(|u| u.starts_with("https://") || (test_server && u.starts_with("http://")))
            .filter(|u| u.bytes().all(|c| c.is_ascii_graphic()))
            .collect(),
    };
    // A line break inside a field could make one signed text mean two things.
    let one_line = |s: &String| !s.chars().any(|c| c.is_control());
    if ![&r.version, &r.date, &r.packed_sha256, &r.sha256].into_iter().chain(&r.notes).all(one_line) {
        return Err(bad());
    }
    let sig = j.str_of("sig").and_then(unhex).ok_or_else(bad)?;
    let point = unhex(UPDATE_KEY).ok_or_else(bad)?;
    if !x509::verify_signature(&PublicKey::Ec { curve: Curve::P256, point }, 0x0403, signed_text(&r).as_bytes(), &sig) {
        return Err(String::from("La firma de la actualización no es válida: no se instalará."));
    }
    if r.version.is_empty()
        || r.build == 0
        || r.urls.is_empty()
        || !(1..=MAX_PACKED).contains(&r.packed_size)
        || r.packed_sha256.len() != 64
        || r.sha256.len() != 64
    {
        return Err(bad());
    }
    Ok(r)
}

fn check_network() -> Result<(), String> {
    if !prefs::is_network_allowed() || !net::is_ready() {
        return Err(String::from("No hay conexión a Internet."));
    }
    Ok(())
}

/// Asks ErikCDN for the latest version. `Ok(None)`: this one is the latest.
fn fetch_latest() -> Result<Option<Release>, String> {
    check_network()?;
    // The query avoids caches on the way.
    let url = format!("{}?t={}", LATEST_URL, now_unix() / 60);
    let r = net::http_get(&url, 20_000, 256 * 1024)?;
    if r.status_code == 404 {
        return Ok(None); // nothing published yet
    }
    if r.status_code != 200 {
        return Err(format!("El servidor de actualizaciones respondió {}.", r.status_code));
    }
    let rel = parse_manifest(&r.body)?;
    Ok((rel.build > version::BUILD).then_some(rel))
}

fn do_check() -> Result<bool, String> {
    let found = fetch_latest()?;
    let any = found.is_some();
    set(|s| {
        s.stage = if any { Stage::Available } else { Stage::UpToDate };
        s.release = found;
        s.checked_at = now_unix();
    });
    Ok(any)
}

// ───────────────────────────── download and install ─────────────────────────────

/// Bytes `from..` of the download: one piece, or all the rest if the server doesn't do pieces.
fn fetch_part(rel: &Release, from: usize) -> Result<Vec<u8>, String> {
    let want = (rel.packed_size - from).min(PART);
    let range = format!("Range: bytes={}-{}\r\n", from, from + want - 1);
    let mut last = String::new();
    for attempt in 0..6usize {
        if attempt > 0 {
            thread::sleep_ms(1_000 * attempt as u64);
        }
        check_network()?;
        let url = &rel.urls[attempt % rel.urls.len()];
        let mut r = net::http_get_with_headers(url, &range, 60_000, want + 64 * 1024);
        if matches!(&r, Ok(x) if x.status_code == 200) && want < rel.packed_size {
            r = net::http_get(url, 600_000, rel.packed_size + 64 * 1024);
        }
        match r {
            Ok(r) if r.status_code == 206 && r.body.len() == want => return Ok(r.body),
            Ok(mut r) if r.status_code == 200 && r.body.len() == rel.packed_size => {
                return Ok(r.body.split_off(from))
            }
            Ok(r) if !matches!(r.status_code, 200 | 206) => last = format!("el servidor respondió {}", r.status_code),
            Ok(_) => last = String::from("la descarga se cortó"),
            Err(e) => last = e,
        }
    }
    Err(format!("No se pudo descargar la actualización: {}.", last))
}

fn do_install(rel: &Release) -> Result<(), String> {
    set_stage(Stage::Downloading(0));
    let mut packed: Vec<u8> = Vec::with_capacity(rel.packed_size);
    while packed.len() < rel.packed_size {
        packed.extend_from_slice(&fetch_part(rel, packed.len())?);
        set_stage(Stage::Downloading(packed.len()));
    }
    set_stage(Stage::Installing);
    if !sha256_hex(&packed).eq_ignore_ascii_case(&rel.packed_sha256) {
        return Err(String::from("La descarga está dañada. Vuelve a intentarlo."));
    }
    let mut efi = Vec::new();
    for m in orbyt_gfx::png::gunzip_members(&packed)? {
        if efi.is_empty() {
            efi = m;
        } else {
            efi.extend_from_slice(&m);
        }
    }
    drop(packed);
    if efi.len() != rel.size || !sha256_hex(&efi).eq_ignore_ascii_case(&rel.sha256) {
        return Err(String::from("La descarga está dañada. Vuelve a intentarlo."));
    }
    bootvol::install(&efi, rel.build).map_err(|e| format!("No se pudo instalar: {}.", e))
}

/// Runs `f` on a thread of its own; one operation at a time.
fn background(f: impl FnOnce() + Send + 'static) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = thread::spawn("actualizador", move || {
        f();
        BUSY.store(false, Ordering::Release);
        GENERATION.fetch_add(1, Ordering::AcqRel);
    });
    if started.is_err() {
        BUSY.store(false, Ordering::Release);
        set_stage(Stage::Error(String::from("No hay memoria suficiente.")));
    }
}

/// "Buscar actualizaciones".
pub fn check_now() {
    if !supported() || matches!(status().stage, Stage::Ready) {
        return;
    }
    background(|| {
        set_stage(Stage::Checking);
        NEXT_CHECK_MS.store(timer::uptime_ms() + CHECK_INTERVAL_MS, Ordering::Release);
        if let Err(e) = do_check() {
            set_stage(Stage::Error(e));
        }
    });
}

/// "Descargar e instalar".
pub fn install_now() {
    let Some(rel) = status().release else { return check_now() };
    if !supported() || matches!(status().stage, Stage::Ready) {
        return;
    }
    background(move || match do_install(&rel) {
        Ok(()) => {
            set_stage(Stage::Ready);
            notifications::push_with_action(
                "system",
                "Actualización de software",
                &format!("OrbytOS {} está listo", rel.version),
                "Reinicia cuando quieras para empezar a usarlo.",
                NotifKind::Success,
                Some(AppId::Settings),
                Some(String::from(NOTIF_PATH)),
            );
        }
        Err(e) => {
            serial_println!("[UPDATE] {}", e);
            set_stage(Stage::Error(e));
        }
    });
}

/// Build of an update that did not start on this machine (0 = none).
pub fn failed_build() -> u32 {
    fs::read_file(FAILED_FILE)
        .ok()
        .and_then(|b| core::str::from_utf8(&b).ok().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0)
}

/// Called now and then by the desktop.
pub fn background_tick() {
    if !supported() {
        return;
    }
    let now = timer::uptime_ms();
    if bootvol::on_trial() {
        static DESKTOP_SINCE: AtomicU64 = AtomicU64::new(0);
        let since = DESKTOP_SINCE.load(Ordering::Acquire);
        if since == 0 {
            DESKTOP_SINCE.store(now.max(1), Ordering::Release);
        } else if now - since >= CONFIRM_MS {
            bootvol::confirm();
            if !bootvol::on_trial() {
                notifications::push(
                    "system",
                    "Actualización de software",
                    &format!("OrbytOS se ha actualizado a la versión {}", version::VERSION),
                    "Tus archivos y ajustes siguen como estaban.",
                    NotifKind::Success,
                );
            } else {
                DESKTOP_SINCE.store(now.max(1), Ordering::Release);
            }
        }
        return;
    }
    let undone = ROLLED_BACK.swap(0, Ordering::AcqRel);
    if undone != 0 {
        let _ = fs::write_file(FAILED_FILE, format!("{}", undone).as_bytes());
        persist::mark_dirty();
        notifications::push_with_action(
            "system",
            "Actualización de software",
            "La actualización no pudo arrancar",
            "OrbytOS ha vuelto a la versión anterior. No has perdido nada.",
            NotifKind::Error,
            Some(AppId::Settings),
            Some(String::from(NOTIF_PATH)),
        );
    }
    if now < NEXT_CHECK_MS.load(Ordering::Acquire)
        || busy()
        || !prefs::a11y().update_check
        || matches!(status().stage, Stage::Ready)
        || check_network().is_err()
    {
        return;
    }
    NEXT_CHECK_MS.store(now + CHECK_INTERVAL_MS, Ordering::Release);
    background(|| match do_check() {
        Ok(true) => {
            let Some(rel) = status().release else { return };
            if rel.build == failed_build() || NOTIFIED_BUILD.swap(rel.build, Ordering::AcqRel) == rel.build {
                return;
            }
            notifications::push_with_action(
                "system",
                "Actualización de software",
                &format!("Hay una versión nueva: OrbytOS {}", rel.version),
                "Pulsa aquí para ver las novedades e instalarla.",
                NotifKind::Info,
                Some(AppId::Settings),
                Some(String::from(NOTIF_PATH)),
            );
        }
        Ok(false) => {}
        Err(e) => {
            // Nobody asked for this check: only the log hears about it.
            serial_println!("[UPDATE] Comprobación automática: {}", e);
            NEXT_CHECK_MS.store(timer::uptime_ms() + RETRY_MS, Ordering::Release);
        }
    });
}

/// Test builds only (ORBYT_UPDATE_SELFTEST=1): checks, installs and restarts by itself.
pub fn selftest() {
    let _ = thread::spawn("test-update", || {
        serial_println!("[UPTEST] compilación {} disponible={}", version::BUILD, supported());
        thread::sleep_ms(14_000);
        // A release altered in transit must be refused.
        if let Ok(r) = net::http_get(LATEST_URL, 20_000, 256 * 1024) {
            let mut bad = r.body.clone();
            if let Some(b) = bad.iter_mut().find(|b| **b == b'1') {
                *b = b'2';
            }
            serial_println!("[UPTEST] original={:?}", parse_manifest(&r.body).map(|r| r.build));
            serial_println!("[UPTEST] alterado={:?}", parse_manifest(&bad).map(|r| r.build));
        }
        check_now();
        while busy() {
            thread::sleep_ms(100);
        }
        serial_println!("[UPTEST] tras comprobar: {:?}", status().stage);
        thread::sleep_ms(5_000);
        if status().stage == Stage::Available && failed_build() != status().release.map_or(0, |r| r.build) {
            let t = timer::uptime_ms();
            install_now();
            while busy() {
                thread::sleep_ms(100);
            }
            serial_println!("[UPTEST] tras instalar: {:?} en {} ms", status().stage, timer::uptime_ms() - t);
            thread::sleep_ms(6_000);
            if status().stage == Stage::Ready {
                persist::request_save_now();
                thread::sleep_ms(3_000);
                orbyt_kernel::power::reboot();
            }
        }
        serial_println!("[UPTEST] fin");
    });
}
