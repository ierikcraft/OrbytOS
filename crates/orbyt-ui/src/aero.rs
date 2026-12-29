//! Local AI: RionSilicon Aero, a 4B language model that runs on this computer, and Kryon Mini,
//! a 14B one for those with more than 16 GB of RAM (only from the RionAI app).
//!
//! It is optional and comes apart from the system: Settings (or the Setup Assistant) turns it
//! on and downloads the model from Hugging Face in pieces, several at a time, going on where
//! it was left if it is cut. The pieces go to a corner of the disk of their own (see
//! `orbyt_kernel::modelvol`), and nothing is used until its SHA-256 matches.
//!
//! The engine is OrbytOS's own (`aero/aero.c`): the first question loads the model in memory,
//! and it goes away when it has not been used for a while or memory runs short. Questions are
//! answered on a thread, with the text so far in [`partial`], so the desktop never waits.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use orbyt_kernel::memory::{SpinLock, YieldMutex};
use orbyt_kernel::{fs, memory, modelvol, net, persist, serial_println, thread, timer};

use crate::i18n;
use crate::prefs;

pub const NAME: &str = "RionSilicon Aero";
pub const PAGE: &str = "huggingface.co/OpenRion/Aero";
pub const SIZE: u64 = 2_497_280_384;

/// A model that can be downloaded to this computer.
pub struct Spec {
    pub name: &'static str,
    pub short: &'static str,
    /// Parameters.
    pub params: &'static str,
    pub url: &'static str,
    pub sha256: [u8; 32],
    pub slot: modelvol::Slot,
    /// Memory the computer must have.
    min_ram: u64,
    /// Exists while a download started by the user is not finished.
    wanted: &'static str,
}

pub const AERO: usize = 0;
pub const KRYON: usize = 1;
const COUNT: usize = 2;

pub static SPECS: [Spec; COUNT] = [
    Spec {
        name: NAME,
        short: "Aero",
        params: "4B",
        url: "https://huggingface.co/OpenRion/Aero/resolve/main/RionSilicon_Aero_Q4_K_M.gguf",
        sha256: hex32(b"f6b12313d53b5b38b3e212bee97367aca9f506885b1c282c02c8f6845feb83dd"),
        slot: modelvol::Slot { index: 0, size: SIZE, after: 0 },
        min_ram: SIZE + (1400 << 20),
        wanted: "/Users/orbyt/.aero_get",
    },
    Spec {
        name: "RionSilicon Kryon Mini",
        short: "Kryon Mini",
        params: "14B",
        url: "https://huggingface.co/OpenRion/Kryon/resolve/main/RionSilicon_Kryon_Mini.gguf",
        sha256: hex32(b"3e1d779bbefa06db067b88d4ee8e67cf4a0d4d6b9ade0aa54b44ab0291491983"),
        slot: modelvol::Slot { index: 1, size: 15_698_534_496, after: SIZE },
        // The file alone takes 14.6 GiB: a 16 GB computer cannot hold it and go on working.
        min_ram: (16 << 30) + (64 << 20),
        wanted: "/Users/orbyt/.kryon_get",
    },
];

const fn hex32(s: &[u8; 64]) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        if c <= b'9' {
            c - b'0'
        } else {
            c - b'a' + 10
        }
    }
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(s[i * 2]) << 4 | digit(s[i * 2 + 1]);
        i += 1;
    }
    out
}

/// Turned on by the user (the file travels with the rest of the saved state).
const FLAG: &str = "/Users/orbyt/.aero_local";
const DOWNLOADERS: usize = 4;
/// Unloaded after this long without questions.
const IDLE_MS: u64 = 5 * 60_000;
/// Free memory the rest of the system keeps while the model is loaded.
const SPARE: usize = 700 << 20;

fn t(es: &'static str, en: &'static str, ca: &'static str) -> &'static str {
    i18n::tr(prefs::language(), es, en, ca)
}

// ───────────────────────────── state ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// Not looked at yet.
    Unknown,
    /// Not on the disk (or only a part of it: see `done`).
    Absent,
    Downloading,
    Checking,
    Ready,
}

#[derive(Clone)]
pub struct Status {
    pub stage: Stage,
    /// Bytes downloaded, or checked.
    pub done: u64,
    /// Bytes per second.
    pub speed: u64,
    pub error: String,
}

static STATUS: [SpinLock<Status>; COUNT] =
    [const { SpinLock::new(Status { stage: Stage::Unknown, done: 0, speed: 0, error: String::new() }) }; COUNT];
static GENERATION: AtomicU64 = AtomicU64::new(1);
static ON: AtomicBool = AtomicBool::new(false);
/// See [`Spec::wanted`].
static WANTED: [AtomicBool; COUNT] = [const { AtomicBool::new(false) }; COUNT];
/// The download thread is running.
static BUSY: [AtomicBool; COUNT] = [const { AtomicBool::new(false) }; COUNT];
static STOP: [AtomicBool; COUNT] = [const { AtomicBool::new(false) }; COUNT];

/// Changes whenever there is something new to draw.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

pub(crate) fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

fn update(model: usize, f: impl FnOnce(&mut Status)) {
    f(&mut STATUS[model].lock());
    changed();
}

/// Why this computer cannot run Aero, if it cannot.
pub fn unsupported() -> Option<&'static str> {
    if !ffi::processor_ok() {
        return Some(t(
            "Este procesador no tiene AVX2, que hace falta para la IA local.",
            "This processor lacks AVX2, which local AI needs.",
            "Aquest processador no té AVX2, que cal per a la IA local.",
        ));
    }
    if (memory::raw_stats().heap_total_bytes as u64) < SPECS[AERO].min_ram {
        return Some(t(
            "Hacen falta al menos 4 GB de memoria RAM.",
            "At least 4 GB of RAM are needed.",
            "Calen com a mínim 4 GB de memòria RAM.",
        ));
    }
    if modelvol::check_room(SPECS[AERO].slot).is_err() {
        return Some(t(
            "No hay sitio para el modelo en este disco.",
            "There is no room for the model on this disk.",
            "No hi ha lloc per al model en aquest disc.",
        ));
    }
    None
}

/// Memory of this computer, in GB as it is sold.
pub fn ram_gb() -> u64 {
    (memory::raw_stats().heap_total_bytes as u64 + (600 << 20)) >> 30
}

/// Why this computer cannot run `model`, if it cannot.
pub fn unsupported_model(model: usize) -> Option<String> {
    if model == AERO {
        return unsupported().map(String::from);
    }
    let m = &SPECS[model];
    if !ffi::processor_ok() {
        return unsupported().map(String::from);
    }
    if (memory::raw_stats().heap_total_bytes as u64) < m.min_ram {
        let need = t("Necesita más de 16 GB de RAM", "Needs more than 16 GB of RAM", "Necessita més de 16 GB de RAM");
        let have = t("este equipo tiene", "this computer has", "aquest equip en té");
        return Some(format!("{} · {} {} GB", need, have, ram_gb()));
    }
    if modelvol::check_room(m.slot).is_err() {
        return Some(String::from(t(
            "No cabe en este disco: hacen falta 48 GB",
            "It does not fit on this disk: 48 GB are needed",
            "No hi cap en aquest disc: calen 48 GB",
        )));
    }
    None
}

/// How Aero is.
pub fn status() -> Status {
    status_of(AERO)
}

pub fn status_of(model: usize) -> Status {
    if STATUS[model].lock().stage == Stage::Unknown {
        let m = &SPECS[model];
        let found = if unsupported_model(model).is_none() { modelvol::find(m.slot, &m.sha256) } else { None };
        let mut s = STATUS[model].lock();
        if s.stage == Stage::Unknown {
            s.stage = match &found {
                Some(m) if m.verified => Stage::Ready,
                _ => Stage::Absent,
            };
            s.done = found.map_or(0, |m| m.bytes_done());
        }
    }
    STATUS[model].lock().clone()
}

pub fn enabled() -> bool {
    ON.load(Ordering::Acquire)
}

/// On, and the model is there: questions are answered here.
pub fn active() -> bool {
    enabled() && status().stage == Stage::Ready
}

pub fn set_enabled(on: bool) {
    ON.store(on, Ordering::Release);
    if on {
        let _ = fs::mkdir("/Users/orbyt");
        let _ = fs::write_file(FLAG, b"1");
    } else {
        let _ = fs::remove(FLAG);
        cancel_answer();
        pause_download();
        unload_soon();
    }
    persist::mark_dirty();
    changed();
}

/// Reads the switch once the user's files are there.
pub fn reload() {
    ON.store(fs::exists(FLAG), Ordering::Release);
    for (m, w) in SPECS.iter().zip(&WANTED) {
        w.store(fs::exists(m.wanted), Ordering::Release);
    }
}

/// From the desktop loop, every so often: goes on with an unfinished download after a restart
/// and frees the memory when it is time.
pub fn tick() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static RESUMED: AtomicBool = AtomicBool::new(false);
    static TRIED: [AtomicBool; COUNT] = [const { AtomicBool::new(false) }; COUNT];
    let now = timer::uptime_ms();
    if now < NEXT.load(Ordering::Relaxed) {
        return;
    }
    NEXT.store(now + 1000, Ordering::Relaxed);
    if enabled() && net::dhcp_acquired() && !RESUMED.swap(true, Ordering::AcqRel) {
        let s = status();
        if s.stage == Stage::Absent && s.done > 0 {
            start_download();
        }
    }
    for i in 0..COUNT {
        if !WANTED[i].load(Ordering::Acquire) || BUSY[i].load(Ordering::Acquire) {
            continue;
        }
        if status_of(i).stage == Stage::Ready {
            want(i, false);
        } else if net::dhcp_acquired() && !TRIED[i].swap(true, Ordering::AcqRel) {
            start_download_of(i);
        }
    }
    if any_loaded() && !ANSWERING.load(Ordering::Acquire) {
        let idle = now.saturating_sub(LAST_USE.load(Ordering::Relaxed));
        let short = memory::free_bytes() < (400 << 20) && idle > 5_000;
        if idle > IDLE_MS || short {
            unload_soon();
        }
    }
}

// ───────────────────────────── download ─────────────────────────────

fn want(model: usize, on: bool) {
    if WANTED[model].swap(on, Ordering::AcqRel) == on {
        return;
    }
    if on {
        let _ = fs::mkdir("/Users/orbyt");
        let _ = fs::write_file(SPECS[model].wanted, b"1");
    } else {
        let _ = fs::remove(SPECS[model].wanted);
    }
    persist::mark_dirty();
}

/// Starts a download the user asked for (it goes on by itself after a restart).
pub fn get_model(model: usize) {
    want(model, true);
    start_download_of(model);
}

struct Source {
    model: usize,
    /// Where Hugging Face sent us: a signed address that lasts about an hour.
    url: YieldMutex<(String, u32)>,
    queue: SpinLock<Vec<usize>>,
    done: AtomicU64,
    failed: SpinLock<Option<String>>,
}

fn stopping(model: usize) -> bool {
    STOP[model].load(Ordering::Acquire)
}

/// Asks for the model's address again, unless another thread already did since `seen`.
fn resolve(src: &Source, seen: u32) -> Result<(String, u32), String> {
    let mut g = src.url.lock();
    if g.1 == seen {
        let r = net::http::http_get_with_headers(SPECS[src.model].url, "Range: bytes=0-15\r\n", 30_000, 64 * 1024)?;
        if r.status_code != 206 || r.body.len() != 16 {
            return Err(format!("Hugging Face respondió HTTP {}", r.status_code));
        }
        if &r.body[..4] != b"GGUF" {
            return Err(String::from("lo que hay en Hugging Face no es el modelo"));
        }
        *g = (r.final_url, seen + 1);
    }
    Ok(g.clone())
}

fn fetch_pieces(src: &Source, model: &modelvol::Model) {
    let slot = SPECS[src.model].slot;
    let stopping = || stopping(src.model);
    let mut seen = 0;
    let mut address = String::new();
    loop {
        if stopping() || src.failed.lock().is_some() {
            return;
        }
        let Some(i) = src.queue.lock().pop() else { return };
        let len = model.piece_len(i);
        let from = i as u64 * modelvol::PIECE as u64;
        let range = format!("Range: bytes={}-{}\r\n", from, from + len as u64 - 1);
        let mut error = String::new();
        let mut ok = false;
        for attempt in 0..7u32 {
            if stopping() || src.failed.lock().is_some() {
                return;
            }
            if attempt > 0 {
                let until = timer::uptime_ms() + (500u64 << attempt.min(5));
                while timer::uptime_ms() < until && !stopping() {
                    thread::sleep_ms(50);
                }
            }
            if address.is_empty() {
                match resolve(src, seen) {
                    Ok((u, n)) => (address, seen) = (u, n),
                    Err(e) => {
                        error = e;
                        continue;
                    }
                }
            }
            match net::http::http_get_with_headers(&address, &range, 60_000, len + 64 * 1024) {
                Ok(r) if r.status_code == 206 && r.body.len() == len => {
                    if stopping() {
                        return;
                    }
                    match modelvol::write_piece(slot, i, &r.body) {
                        Ok(()) => ok = true,
                        Err(e) => {
                            // The disk failed: trying again will not help.
                            *src.failed.lock() = Some(String::from(e));
                            return;
                        }
                    }
                    break;
                }
                Ok(r) => {
                    error = format!("HTTP {}", r.status_code);
                    // The address expired, or this server will not go on: ask for another.
                    address.clear();
                }
                Err(e) => {
                    error = e;
                    if attempt >= 2 {
                        address.clear();
                    }
                }
            }
        }
        if !ok {
            src.failed.lock().get_or_insert(error);
            return;
        }
        src.done.fetch_add(len as u64, Ordering::AcqRel);
    }
}

fn download(which: usize) -> Result<(), String> {
    let spec = &SPECS[which];
    let size = spec.slot.size;
    let stopping = || stopping(which);
    let model = modelvol::begin(spec.slot, &spec.sha256).map_err(String::from)?;
    if model.verified {
        return Ok(());
    }
    let mut missing = model.missing();
    missing.reverse(); // taken from the end
    let src = alloc::sync::Arc::new(Source {
        model: which,
        url: YieldMutex::new((String::new(), 0)),
        queue: SpinLock::new(missing),
        done: AtomicU64::new(model.bytes_done()),
        failed: SpinLock::new(None),
    });
    let start = src.done.load(Ordering::Acquire);
    if start < size {
        serial_println!("[AERO] descarga de {}: {} de {} MiB ya están", spec.short, start >> 20, size >> 20);
        let t0 = timer::uptime_ms();
        let mut ids = Vec::new();
        for _ in 0..DOWNLOADERS {
            let (s, m) = (src.clone(), model.clone());
            if let Ok(id) = thread::spawn("ia:descarga", move || fetch_pieces(&s, &m)) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            fetch_pieces(&src, &model);
        }
        // Speed over the last few seconds.
        let mut marks: Vec<(u64, u64)> = alloc::vec![(t0, start)];
        while ids.iter().any(|&id| thread::is_alive(id)) {
            thread::sleep_ms(500);
            let (now, done) = (timer::uptime_ms(), src.done.load(Ordering::Acquire));
            marks.push((now, done));
            if marks.len() > 20 {
                marks.remove(0);
            }
            let speed = (done - marks[0].1) * 1000 / (now - marks[0].0).max(1);
            update(which, |s| (s.done, s.speed) = (done, speed));
        }
        if stopping() {
            return Err(String::new());
        }
        if let Some(e) = src.failed.lock().take() {
            return Err(e);
        }
        serial_println!("[AERO] descarga terminada en {} s", (timer::uptime_ms() - t0) / 1000);
    }

    // Everything is here: is it what it should be?
    update(which, |s| (s.stage, s.done, s.speed) = (Stage::Checking, 0, 0));
    let t0 = timer::uptime_ms();
    let mut hash = ffi::Sha::new();
    let mut buf = alloc::vec![0u8; 8 << 20];
    let mut off = 0u64;
    while off < size {
        if stopping() {
            return Err(String::new());
        }
        let n = (size - off).min(buf.len() as u64) as usize;
        modelvol::read(spec.slot, off, &mut buf[..n]).map_err(String::from)?;
        hash.update(&buf[..n]);
        off += n as u64;
        update(which, |s| s.done = off);
    }
    if hash.finish() != spec.sha256 {
        let _ = modelvol::erase(spec.slot);
        return Err(String::from(t(
            "El modelo descargado está dañado: vuelve a descargarlo.",
            "The downloaded model is damaged: download it again.",
            "El model descarregat està malmès: torna'l a descarregar.",
        )));
    }
    modelvol::set_verified(spec.slot).map_err(String::from)?;
    serial_println!("[AERO] SHA-256 correcto ({} ms)", timer::uptime_ms() - t0);
    Ok(())
}

pub fn start_download() {
    start_download_of(AERO);
}

/// Starts (or goes on with) a download, on threads of its own.
pub fn start_download_of(which: usize) {
    if status_of(which).stage == Stage::Ready || unsupported_model(which).is_some() || BUSY[which].swap(true, Ordering::AcqRel) {
        return;
    }
    STOP[which].store(false, Ordering::Release);
    update(which, |s| {
        s.stage = Stage::Downloading;
        s.speed = 0;
        s.error.clear();
    });
    let run = move || {
        let r = if prefs::is_network_allowed() && net::is_ready() {
            download(which)
        } else {
            Err(String::from(t("No hay conexión a Internet.", "There is no Internet connection.", "No hi ha connexió a Internet.")))
        };
        let done = modelvol::find(SPECS[which].slot, &SPECS[which].sha256).map_or(0, |m| m.bytes_done());
        if let Err(e) = &r {
            serial_println!("[AERO] descarga detenida: {}", if e.is_empty() { "por el usuario" } else { e.as_str() });
        }
        BUSY[which].store(false, Ordering::Release);
        update(which, |s| {
            s.stage = if r.is_ok() { Stage::Ready } else { Stage::Absent };
            s.speed = 0;
            s.done = done;
            s.error = r.err().unwrap_or_default();
        });
    };
    if thread::spawn("ia:modelo", run).is_err() {
        BUSY[which].store(false, Ordering::Release);
        update(which, |s| s.stage = Stage::Absent);
    }
}

/// Stops the download; what is already here stays for the next time.
pub fn pause_download() {
    pause_download_of(AERO);
}

pub fn pause_download_of(which: usize) {
    want(which, false);
    STOP[which].store(true, Ordering::Release);
}

pub fn delete_model() {
    delete_model_of(AERO);
}

/// Deletes a model from the disk (and from memory).
pub fn delete_model_of(which: usize) {
    pause_download_of(which);
    if loaded_model() == Some(which) || ANSWERING.load(Ordering::Acquire) && CURRENT.load(Ordering::Acquire) == which {
        cancel_answer();
    }
    let _ = thread::spawn("ia:borrar", move || {
        while BUSY[which].load(Ordering::Acquire) {
            thread::sleep_ms(20);
        }
        let mut g = ENGINE.lock();
        if g.as_ref().is_some_and(|e| e.model == which) {
            *g = None;
        }
        let r = modelvol::erase(SPECS[which].slot);
        update(which, |s| {
            *s = Status { stage: Stage::Absent, done: 0, speed: 0, error: r.err().map(String::from).unwrap_or_default() };
        });
    });
}

// ───────────────────────────── engine ─────────────────────────────

/// Memory from the top of the heap, away from what devices need.
struct High(*mut u8, usize);
unsafe impl Send for High {}

impl High {
    fn new(size: usize) -> Option<Self> {
        let p = memory::alloc_high(size, 4096);
        (!p.is_null()).then_some(Self(p, size))
    }
}

impl Drop for High {
    fn drop(&mut self) {
        unsafe { memory::free_high(self.0, self.1) };
    }
}

struct Engine {
    model: usize,
    handle: usize,
    context: usize,
    /// Tokens the engine has already read, in order: the next question only adds to them.
    read: Vec<i32>,
    _arena: High,
    _model: High,
}

static ENGINE: YieldMutex<Option<Engine>> = YieldMutex::new(None);
/// Which model is in memory (COUNT: none).
static LOADED: AtomicUsize = AtomicUsize::new(COUNT);
/// The model of the answer in progress, and who asked (see [`chat_as`]).
static CURRENT: AtomicUsize = AtomicUsize::new(AERO);
static OWNER: AtomicU64 = AtomicU64::new(0);
static ANSWERING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
static LAST_USE: AtomicU64 = AtomicU64::new(0);
/// While the model loads or reads the question: how far, in per cent (101: not doing it).
static LOADING: AtomicU32 = AtomicU32::new(101);
static READING: AtomicU32 = AtomicU32::new(101);
static PARTIAL: SpinLock<String> = SpinLock::new(String::new());

impl Drop for Engine {
    fn drop(&mut self) {
        LOADED.store(COUNT, Ordering::Release);
        serial_println!("[AERO] memoria liberada");
        changed();
    }
}

/// What the answer in progress says so far, if it is the system's assistant that asked.
pub fn partial() -> String {
    partial_of(0)
}

pub fn partial_of(owner: u64) -> String {
    if OWNER.load(Ordering::Acquire) == owner {
        PARTIAL.lock().clone()
    } else {
        String::new()
    }
}

/// What it is doing, for the chat's header.
pub fn activity() -> Option<String> {
    activity_of(0)
}

pub fn activity_of(owner: u64) -> Option<String> {
    if OWNER.load(Ordering::Acquire) != owner {
        return None;
    }
    let (l, r) = (LOADING.load(Ordering::Relaxed), READING.load(Ordering::Relaxed));
    if l <= 100 {
        let name = SPECS[CURRENT.load(Ordering::Acquire).min(COUNT - 1)].short;
        Some(format!("{} {}… {} %", t("Cargando", "Loading", "Carregant"), name, l))
    } else if r <= 100 {
        Some(format!("{} {} %", t("Leyendo…", "Reading…", "Llegint…"), r))
    } else {
        None
    }
}

fn any_loaded() -> bool {
    LOADED.load(Ordering::Acquire) != COUNT
}

/// The model in memory.
pub fn loaded_model() -> Option<usize> {
    Some(LOADED.load(Ordering::Acquire)).filter(|&m| m != COUNT)
}

/// Whether Aero is in memory.
pub fn loaded() -> bool {
    loaded_model() == Some(AERO)
}

/// Stops the answer in progress if it is `owner`'s.
pub fn cancel_of(owner: u64) {
    if OWNER.load(Ordering::Acquire) == owner {
        cancel_answer();
    }
}

pub fn cancel_answer() {
    CANCEL.store(true, Ordering::Release);
}

fn unload_soon() {
    static GOING: AtomicBool = AtomicBool::new(false);
    if !any_loaded() || GOING.swap(true, Ordering::AcqRel) {
        return;
    }
    let r = thread::spawn("ia:liberar", || {
        let mut g = ENGINE.lock();
        // Somebody may have asked something meanwhile.
        if !enabled() || timer::uptime_ms().saturating_sub(LAST_USE.load(Ordering::Relaxed)) > 4_000 {
            *g = None;
        }
        drop(g);
        GOING.store(false, Ordering::Release);
    });
    if r.is_err() {
        GOING.store(false, Ordering::Release);
    }
}

fn load(which: usize) -> Result<Engine, String> {
    let spec = &SPECS[which];
    let size = spec.slot.size as usize;
    let no_memory = || {
        String::from(t(
            "No hay memoria libre suficiente para la IA local. Cierra alguna app y vuelve a intentarlo.",
            "There is not enough free memory for local AI. Close some apps and try again.",
            "No hi ha prou memòria lliure per a la IA local. Tanca alguna app i torna-ho a provar.",
        ))
    };
    let free = memory::free_bytes();
    // About 150 MiB of memory per 1024 tokens of conversation.
    let context = if free > size + (640 << 20) + SPARE + (512 << 20) {
        4096
    } else if free > size + (330 << 20) + SPARE {
        2048
    } else if free > size + (180 << 20) + SPARE / 2 {
        1024
    } else {
        return Err(no_memory());
    };
    let t0 = timer::uptime_ms();
    LOADING.store(0, Ordering::Relaxed);
    changed();
    let model = High::new(size).ok_or_else(no_memory)?;
    let bytes = unsafe { core::slice::from_raw_parts_mut(model.0, size) };
    let mut off = 0;
    while off < bytes.len() {
        if CANCEL.load(Ordering::Acquire) {
            return Err(String::new());
        }
        let n = (bytes.len() - off).min(8 << 20);
        modelvol::read(spec.slot, off as u64, &mut bytes[off..off + n]).map_err(String::from)?;
        off += n;
        let pct = (off as u64 * 97 / size as u64) as u32;
        if LOADING.swap(pct, Ordering::Relaxed) != pct {
            changed();
        }
    }
    let t1 = timer::uptime_ms();
    let need = ffi::open(bytes, context, core::ptr::null_mut(), 0);
    if need <= 0 {
        return Err(format!("{}: error {}", spec.short, need));
    }
    let arena = High::new(need as usize).ok_or_else(no_memory)?;
    let handle = ffi::open(bytes, context, arena.0, arena.1);
    if (-16..=0).contains(&handle) {
        return Err(format!("{}: error {}", spec.short, handle));
    }
    LOADED.store(which, Ordering::Release);
    serial_println!(
        "[AERO] {} cargado: {} ms de disco, {} ms de preparación, contexto de {} tokens, {} MiB",
        spec.short,
        t1 - t0,
        timer::uptime_ms() - t1,
        context,
        (size + arena.1) >> 20
    );
    Ok(Engine { model: which, handle: handle as usize, context, read: Vec::new(), _arena: arena, _model: model })
}

/// Cores that may work on an answer: not the desktop's, nor the one that keeps a virtual
/// machine's timers.
fn cores() -> usize {
    let n = orbyt_kernel::smp::cpus_online();
    #[cfg(target_arch = "x86_64")]
    let reserved = 1 + orbyt_kernel::smp::timer_core().is_some() as usize;
    #[cfg(not(target_arch = "x86_64"))]
    let reserved = 1;
    n.saturating_sub(reserved).clamp(1, 12)
}

/// One turn of a conversation.
pub struct Turn<'a> {
    pub user: bool,
    pub text: &'a str,
}

impl Engine {
    /// Where the assistant starts talking. The model comes from one that thinks aloud first:
    /// an empty thought tells it to answer right away (without it, the first words are noise).
    fn assistant(&self, out: &mut Vec<i32>) {
        out.push(ffi::info(self.handle, 0));
        ffi::tokenize(self.handle, "assistant\n", out);
        let (think, unthink) = (ffi::info(self.handle, 5), ffi::info(self.handle, 6));
        if think >= 0 && unthink >= 0 {
            out.push(think);
            ffi::tokenize(self.handle, "\n\n", out);
            out.push(unthink);
            ffi::tokenize(self.handle, "\n\n", out);
        }
    }

    fn block(&self, out: &mut Vec<i32>, role: &str, text: &str) {
        if role == "assistant" {
            self.assistant(out);
            ffi::tokenize(self.handle, text.trim(), out);
        } else {
            out.push(ffi::info(self.handle, 0));
            ffi::tokenize(self.handle, &format!("{}\n{}", role, text.trim()), out);
        }
        out.push(ffi::info(self.handle, 1));
        ffi::tokenize(self.handle, "\n", out);
    }

    /// The conversation in the model's format, without the oldest turns if it is too long.
    fn prompt(&self, system: &str, turns: &[Turn], room: usize) -> Vec<i32> {
        let mut first = 0;
        loop {
            let mut v = Vec::new();
            self.block(&mut v, "system", system);
            if turns.is_empty() {
                return v; // only getting ready
            }
            for turn in &turns[first..] {
                self.block(&mut v, if turn.user { "user" } else { "assistant" }, turn.text);
            }
            self.assistant(&mut v);
            if v.len() <= room {
                return v;
            }
            if first + 1 < turns.len() {
                first += 1;
            } else {
                // A single question that long: its end is what matters most.
                v.drain(..v.len() - room);
                return v;
            }
        }
    }

    fn answer(&mut self, system: &str, turns: &[Turn], max_tokens: usize) -> Result<String, String> {
        let t0 = timer::uptime_ms();
        let max_tokens = max_tokens.min(self.context / 3);
        let prompt = self.prompt(system, turns, self.context - max_tokens - 4);
        let known = self.read.iter().zip(&prompt).take_while(|(a, b)| a == b).count().min(prompt.len() - 1);
        self.read.truncate(known);

        // The team: this thread and one more per core.
        let seen = ffi::team(self.handle, 1);
        let mut helpers = Vec::new();
        for i in 1..cores() {
            let h = self.handle;
            match thread::spawn("ia:aero", move || ffi::worker(h, i, seen)) {
                Ok(id) => helpers.push(id),
                Err(_) => break,
            }
        }
        ffi::team(self.handle, helpers.len() + 1);
        let r = self.run(&prompt, max_tokens, t0, helpers.len() + 1);
        // They use the engine's memory: nobody goes on before they are gone.
        ffi::stop(self.handle);
        for id in helpers {
            thread::join(id);
        }
        r
    }

    fn run(&mut self, prompt: &[i32], max_tokens: usize, t0: u64, threads: usize) -> Result<String, String> {
        let cancelled = || CANCEL.load(Ordering::Acquire);
        let start = self.read.len();
        let new = prompt.len() - start;
        while self.read.len() < prompt.len() {
            READING.store(((self.read.len() - start) * 100 / new) as u32, Ordering::Relaxed);
            changed();
            if cancelled() {
                READING.store(101, Ordering::Relaxed);
                return Ok(String::new());
            }
            let from = self.read.len();
            let part = &prompt[from..(from + 16).min(prompt.len())];
            let e = ffi::eval(self.handle, part, from, from + part.len() == prompt.len());
            if e != 0 {
                READING.store(101, Ordering::Relaxed);
                self.read.clear();
                return Err(format!("{}: error {}", SPECS[self.model].short, e));
            }
            self.read.extend_from_slice(part);
        }
        READING.store(101, Ordering::Relaxed);
        let t1 = timer::uptime_ms();

        let (end, eot) = (ffi::info(self.handle, 1), ffi::info(self.handle, 2));
        let mut raw: Vec<u8> = Vec::new();
        let mut count = 0;
        while count < max_tokens && !cancelled() {
            // What it said last gets a bit less likely; the question does not.
            let recent = &self.read[prompt.len().max(self.read.len().saturating_sub(64))..];
            if count == 0 {
                ffi::ban(self.handle, end); // it always says something
            }
            let id = ffi::sample(self.handle, recent, if count == 0 { orbyt_kernel::io::rdtsc() | 1 } else { 0 });
            if id == end || id == eot {
                break;
            }
            ffi::piece(self.handle, id, &mut raw);
            count += 1;
            // A letter may be split between two tokens.
            let good = match core::str::from_utf8(&raw) {
                Ok(s) => s.len(),
                Err(e) => e.valid_up_to(),
            };
            *PARTIAL.lock() = String::from_utf8_lossy(&raw[..good]).into_owned();
            changed();
            let e = ffi::eval(self.handle, &[id], self.read.len(), true);
            if e != 0 {
                break;
            }
            self.read.push(id);
        }
        let t2 = timer::uptime_ms();
        serial_println!(
            "[AERO] {} tokens leídos en {} ms (+{} ya leídos), {} escritos en {} ms ({}.{} por segundo, {} núcleos)",
            new,
            t1 - t0,
            start,
            count,
            t2 - t1,
            count as u64 * 1000 / (t2 - t1).max(1),
            count as u64 * 10_000 / (t2 - t1).max(1) % 10,
            threads
        );
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }
}

/// Answers a conversation with Aero, for the system's assistant. It takes a while: call it from
/// a thread. An empty answer means it was cancelled.
pub fn chat(system: &str, turns: &[Turn], max_tokens: usize) -> Result<String, String> {
    if !active() {
        return Err(String::from(t("La IA local no está activada.", "Local AI is not on.", "La IA local no està activada.")));
    }
    chat_as(0, AERO, system, turns, max_tokens, &|| false)
}

/// The same with any model that is ready. `owner` tells apart whose answer [`partial_of`] and
/// the rest talk about; `dropped` says whether it still matters once its turn comes.
pub fn chat_as(owner: u64, model: usize, system: &str, turns: &[Turn], max_tokens: usize, dropped: &dyn Fn() -> bool) -> Result<String, String> {
    if status_of(model).stage != Stage::Ready {
        return Err(format!("{} {}", SPECS[model].name, t("no está descargado.", "is not downloaded.", "no està baixat.")));
    }
    let mut g = ENGINE.lock();
    if dropped() {
        return Ok(String::new());
    }
    PARTIAL.lock().clear();
    CURRENT.store(model, Ordering::Release);
    OWNER.store(owner, Ordering::Release);
    CANCEL.store(false, Ordering::Release);
    ANSWERING.store(true, Ordering::Release);
    let r = (|| {
        if g.as_ref().is_some_and(|e| e.model != model) {
            *g = None; // only one fits at a time
        }
        if g.is_none() {
            let e = load(model);
            LOADING.store(101, Ordering::Relaxed);
            changed();
            match e {
                Ok(e) => *g = Some(e),
                Err(e) if e.is_empty() => return Ok(e),
                Err(e) => return Err(e),
            }
        }
        g.as_mut().map_or(Ok(String::new()), |e| e.answer(system, turns, max_tokens))
    })();
    LAST_USE.store(timer::uptime_ms(), Ordering::Relaxed);
    ANSWERING.store(false, Ordering::Release);
    PARTIAL.lock().clear();
    drop(g);
    changed();
    r
}

/// Loads the model and has it read `system`, so the first answer comes sooner.
pub fn warm_up(system: String) {
    if !active() || any_loaded() || ANSWERING.load(Ordering::Acquire) {
        return;
    }
    let _ = thread::spawn("ia:preparar", move || {
        if let Err(e) = chat(&system, &[], 0) {
            serial_println!("[AERO] no se ha podido preparar: {}", e);
        }
    });
}

/// Test builds (ORBYT_AERO_SELFTEST): downloads the model and asks something, to the serial log.
pub fn selftest() {
    let _ = thread::spawn("test:aero", || {
        thread::sleep_ms(4000);
        if let Some(e) = unsupported() {
            serial_println!("[AEROTEST] no compatible: {}", e);
            return;
        }
        set_enabled(true);
        start_download();
        let mut last = 0;
        loop {
            thread::sleep_ms(1000);
            let s = status();
            if s.stage == Stage::Ready {
                break;
            }
            if s.stage == Stage::Absent {
                serial_println!("[AEROTEST] fallo: {}", s.error);
                return;
            }
            if timer::uptime_ms() > last + 5000 {
                last = timer::uptime_ms();
                serial_println!("[AEROTEST] {:?} {} MiB, {} KiB/s", s.stage, s.done >> 20, s.speed >> 10);
            }
        }
        for q in ["Hola, ¿quién eres?", "¿Cuál es la capital de Francia?", "Abre la calculadora"] {
            serial_println!("[AEROTEST] > {}", q);
            serial_println!("[AEROTEST] {}", crate::rion::ask(0xAE20, q));
        }
        serial_println!("[AEROTEST] fin");
    });
}

// ───────────────────────────── the C engine ─────────────────────────────

#[cfg(target_arch = "x86_64")]
mod ffi {
    use alloc::vec::Vec;
    use orbyt_kernel::io::cpuid;

    extern "C" {
        fn aero_open(gguf: *const u8, size: u64, n_ctx: i64, arena: *mut u8, arena_size: u64) -> i64;
        fn aero_eval(a: usize, tokens: *const i32, n: i64, pos: i64, want_logits: i64) -> i64;
        fn aero_worker(a: usize, me: i64, seen: i64);
        fn aero_team(a: usize, threads: i64) -> i64;
        fn aero_stop(a: usize);
        fn aero_sample(a: usize, temp: i64, top_k: i64, top_p: i64, penalty: i64, recent: *const i32, n: i64, seed: u64) -> i64;
        fn aero_tokenize(a: usize, text: *const u8, n: i64, out: *mut i32, max: i64) -> i64;
        fn aero_piece(a: usize, id: i64, out: *mut u8, max: i64) -> i64;
        fn aero_ban(a: usize, id: i64);
        fn aero_info(a: usize, what: i64) -> i64;
        fn aero_sha256(h: *mut u32, p: *const u8, blocks: u64, hw: i64);
    }

    #[no_mangle]
    extern "C" fn orbyt_aero_yield() {
        orbyt_kernel::thread::yield_now();
    }

    /// AVX2, FMA and F16C, and a kernel that keeps the AVX registers of each thread.
    pub fn processor_ok() -> bool {
        const FMA_F16C: u32 = 1 << 12 | 1 << 29;
        orbyt_kernel::io::avx_on()
            && cpuid(1, 0).ecx & FMA_F16C == FMA_F16C
            && cpuid(0, 0).eax >= 7
            && cpuid(7, 0).ebx & (1 << 5) != 0
    }

    pub fn open(model: &[u8], context: usize, arena: *mut u8, arena_size: usize) -> i64 {
        unsafe { aero_open(model.as_ptr(), model.len() as u64, context as i64, arena, arena_size as u64) }
    }

    pub fn eval(a: usize, tokens: &[i32], pos: usize, logits: bool) -> i64 {
        unsafe { aero_eval(a, tokens.as_ptr(), tokens.len() as i64, pos as i64, logits as i64) }
    }

    pub fn worker(a: usize, me: usize, seen: i64) {
        unsafe { aero_worker(a, me as i64, seen) }
    }

    pub fn team(a: usize, threads: usize) -> i64 {
        unsafe { aero_team(a, threads as i64) }
    }

    pub fn stop(a: usize) {
        unsafe { aero_stop(a) }
    }

    pub fn ban(a: usize, id: i32) {
        unsafe { aero_ban(a, id as i64) }
    }

    /// The settings its author gives it: temperature 0.6, top-k 20, top-p 0.9; but the first
    /// word (`seed` is not 0) is always the most likely one.
    pub fn sample(a: usize, recent: &[i32], seed: u64) -> i32 {
        unsafe { aero_sample(a, if seed != 0 { 0 } else { 600 }, 20, 900, 1050, recent.as_ptr(), recent.len() as i64, seed) as i32 }
    }

    pub fn tokenize(a: usize, text: &str, out: &mut Vec<i32>) {
        // Never more tokens than bytes.
        let at = out.len();
        out.resize(at + text.len(), 0);
        let n = unsafe { aero_tokenize(a, text.as_ptr(), text.len() as i64, out[at..].as_mut_ptr(), text.len() as i64) };
        out.truncate(at + n.max(0) as usize);
    }

    pub fn piece(a: usize, id: i32, out: &mut Vec<u8>) {
        let mut b = [0u8; 512];
        let n = unsafe { aero_piece(a, id as i64, b.as_mut_ptr(), b.len() as i64) };
        out.extend_from_slice(&b[..n.max(0) as usize]);
    }

    pub fn info(a: usize, what: i64) -> i32 {
        unsafe { aero_info(a, what) as i32 }
    }

    /// SHA-256 of something that comes in parts (all but the last, multiples of 64 bytes).
    pub struct Sha {
        h: [u32; 8],
        total: u64,
        tail: Vec<u8>,
        hw: bool,
    }

    impl Sha {
        pub fn new() -> Self {
            Self {
                h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
                total: 0,
                tail: Vec::new(),
                hw: cpuid(7, 0).ebx & (1 << 29) != 0,
            }
        }

        pub fn update(&mut self, data: &[u8]) {
            debug_assert!(self.tail.is_empty());
            self.total += data.len() as u64;
            let whole = data.len() / 64;
            unsafe { aero_sha256(self.h.as_mut_ptr(), data.as_ptr(), whole as u64, self.hw as i64) };
            self.tail.extend_from_slice(&data[whole * 64..]);
        }

        pub fn finish(mut self) -> [u8; 32] {
            let mut end = core::mem::take(&mut self.tail);
            end.push(0x80);
            while end.len() % 64 != 56 {
                end.push(0);
            }
            end.extend_from_slice(&(self.total * 8).to_be_bytes());
            unsafe { aero_sha256(self.h.as_mut_ptr(), end.as_ptr(), (end.len() / 64) as u64, self.hw as i64) };
            let mut out = [0u8; 32];
            for (o, h) in out.chunks_mut(4).zip(self.h) {
                o.copy_from_slice(&h.to_be_bytes());
            }
            out
        }
    }
}

/// OrbytOS Web: a page does not get the memory this needs.
#[cfg(not(target_arch = "x86_64"))]
mod ffi {
    use alloc::vec::Vec;

    pub fn processor_ok() -> bool {
        false
    }
    pub fn open(_: &[u8], _: usize, _: *mut u8, _: usize) -> i64 {
        -2
    }
    pub fn eval(_: usize, _: &[i32], _: usize, _: bool) -> i64 {
        -2
    }
    pub fn worker(_: usize, _: usize, _: i64) {}
    pub fn team(_: usize, _: usize) -> i64 {
        0
    }
    pub fn stop(_: usize) {}
    pub fn ban(_: usize, _: i32) {}
    pub fn sample(_: usize, _: &[i32], _: u64) -> i32 {
        0
    }
    pub fn tokenize(_: usize, _: &str, _: &mut Vec<i32>) {}
    pub fn piece(_: usize, _: i32, _: &mut Vec<u8>) {}
    pub fn info(_: usize, _: i64) -> i32 {
        0
    }
    pub struct Sha;
    impl Sha {
        pub fn new() -> Self {
            Self
        }
        pub fn update(&mut self, _: &[u8]) {}
        pub fn finish(self) -> [u8; 32] {
            [0; 32]
        }
    }
}
