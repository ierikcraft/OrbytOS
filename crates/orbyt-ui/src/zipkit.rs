//! ZipKit: comprimir y extraer archivos `.zip` de OrbytFS.
//!
//! Las funciones `compress`/`extract` trabajan en el hilo que las llama, así que una app dentro
//! de AppVault sólo llega a donde le deja su sandbox. Explorer y Compresor usan
//! `start_compress`/`start_extract`, que lo hacen en segundo plano y avisan al terminar.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::{fs, memory, persist, rtc, thread};

use crate::apps::AppId;
use crate::i18n::tr;
use crate::notifications::{self, NotifKind};
use crate::prefs;
use crate::zip::{self, ZipEntry, ZipIndex, ZipTime, ZipWriter, CANCELLED};

pub fn is_zip_filename(name: &str) -> bool {
    name.trim().to_ascii_lowercase().ends_with(".zip")
}

pub fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

pub fn parent_dir(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((dir, _)) => dir,
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

/// `dir/name`, or `dir/name 2`, `dir/name 3`… (before the extension) when it is taken.
fn unique_path(dir: &str, name: &str, is_dir: bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(p) if p > 0 && !is_dir => name.split_at(p),
        _ => (name, ""),
    };
    let first = join(dir, name);
    if !fs::exists(&first) {
        return first;
    }
    (2..).map(|n| join(dir, &format!("{} {}{}", stem, n, ext))).find(|p| !fs::exists(p)).unwrap_or(first)
}

fn check_memory(need: u64) -> Result<(), String> {
    let free = memory::stats().heap_free_bytes as u64;
    if need > free / 10 * 9 {
        return Err(format!(
            "No hay memoria suficiente: hacen falta {} MB y quedan {} MB",
            need.div_ceil(1 << 20),
            free >> 20
        ));
    }
    Ok(())
}

/// Receives (bytes done, total bytes); returning `false` cancels.
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64) -> bool;

// ───────────────────────────── Comprimir ─────────────────────────────

/// (path on disk, name inside the ZIP, size; `None` for folders)
type Item = (String, String, Option<usize>);

fn collect(path: String, name: String, out: &mut Vec<Item>) -> Result<(), String> {
    if !fs::is_dir(&path) {
        let size = fs::file_size(&path).ok_or_else(|| format!("No se encuentra «{}»", name))?;
        out.push((path, name, Some(size)));
        return Ok(());
    }
    let children = fs::list_dir(&path)?;
    out.push((path.clone(), name.clone(), None));
    for c in children {
        collect(join(&path, &c.name), format!("{}/{}", name, c.name), out)?;
    }
    Ok(())
}

/// Writes `dest` with everything in `paths` (files and whole folders). Returns how many files.
pub fn compress(paths: &[String], dest: &str, progress: Progress) -> Result<usize, String> {
    let dest = fs::normalize_path("/", dest);
    let mut items = Vec::new();
    for p in paths {
        let p = fs::normalize_path("/", p);
        if p == "/" {
            return Err(String::from("No se puede comprimir el disco entero"));
        }
        let mut name = String::from(base_name(&p));
        let mut n = 2;
        while items.iter().any(|i: &Item| i.1 == name) {
            name = format!("{} {}", n, base_name(&p));
            n += 1;
        }
        collect(p, name, &mut items)?;
    }
    items.retain(|i| i.0 != dest);
    if items.is_empty() {
        return Err(String::from("No hay nada que comprimir"));
    }
    let total: u64 = items.iter().filter_map(|i| i.2).map(|s| s as u64).sum();
    let largest = items.iter().filter_map(|i| i.2).max().unwrap_or(0) as u64;
    check_memory(total + largest * 2)?;

    let t = rtc::read_datetime();
    let mut w = ZipWriter::new(ZipTime {
        year: t.year as u16,
        month: t.month as u8,
        day: t.day as u8,
        hour: t.hour as u8,
        minute: t.minute as u8,
        second: t.second as u8,
    });
    let mut done = 0;
    let mut files = 0;
    for (path, name, size) in &items {
        if size.is_none() {
            w.add_dir(name)?;
            continue;
        }
        if !progress(done, total) {
            return Err(String::from(CANCELLED));
        }
        let data = fs::try_read_file(path)?;
        w.add_file(name, &data, &mut |n| progress(done + n as u64, total))?;
        done += data.len() as u64;
        files += 1;
    }
    fs::write_file_shared(&dest, Arc::new(w.finish()))?;
    persist::mark_dirty();
    Ok(files)
}

// ───────────────────────────── Extraer ─────────────────────────────

pub fn open(path: &str) -> Result<ZipIndex, String> {
    Ok(zip::read_index(&fs::try_read_file(path)?)?)
}

/// Contents of one file of the ZIP.
pub fn read(path: &str, name: &str) -> Result<Vec<u8>, String> {
    let data = fs::try_read_file(path)?;
    let ix = zip::read_index(&data)?;
    let e = ix.entries.iter().find(|e| !e.is_dir && e.name == name).ok_or("Ese archivo no está en el ZIP")?;
    check_memory(e.size)?;
    Ok(zip::read_entry(&data, e)?)
}

/// Metadata macOS adds to its ZIPs; useless anywhere else.
pub fn is_junk(name: &str) -> bool {
    name == "__MACOSX" || name.starts_with("__MACOSX/") || base_name(name) == ".DS_Store"
}

fn is_inside(name: &str, dir: &str) -> bool {
    dir.is_empty() || name.strip_prefix(dir).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

pub enum Target {
    /// A new item inside the folder, never touching what is already there: the ZIP's only
    /// top-level item, or a folder named after the ZIP when it has several.
    NewItem(String),
    /// Straight into the folder. Existing files are kept unless `overwrite`.
    Into { dir: String, overwrite: bool },
}

pub struct Extracted {
    /// What was created (`NewItem`) or the destination folder (`Into`).
    pub path: String,
    pub files: usize,
    /// Files left alone because they already existed.
    pub kept: usize,
    /// Files that could not be extracted, with the reason of the first one.
    pub failed: usize,
    pub first_error: String,
}

/// Extracts the ZIP. `only`: paths inside the ZIP to extract, all of them children of the
/// same folder `base` (both empty = everything).
pub fn extract(zip_path: &str, base: &str, only: &[String], target: Target, progress: Progress) -> Result<Extracted, String> {
    let data = fs::try_read_file(zip_path)?;
    let ix = zip::read_index(&data)?;
    let strip = if base.is_empty() { 0 } else { base.len() + 1 };
    let picked: Vec<&ZipEntry> = ix
        .entries
        .iter()
        .filter(|e| !is_junk(&e.name) && e.name.len() > strip && is_inside(&e.name, base))
        .filter(|e| only.is_empty() || only.iter().any(|o| is_inside(&e.name, o)))
        .collect();
    if picked.is_empty() {
        return Err(String::from("El ZIP está vacío"));
    }
    let total = picked.iter().try_fold(0u64, |a, e| a.checked_add(e.size)).ok_or("El ZIP está dañado")?;
    check_memory(total)?;

    // Each entry goes to root + its path (minus the only top-level folder when renamed).
    let top = |e: &ZipEntry| String::from(e.name[strip..].split('/').next().unwrap_or(""));
    let first = top(picked[0]);
    let single = picked.iter().all(|e| top(e) == first);
    let single_file = single && picked.len() == 1 && !picked[0].is_dir && !picked[0].name[strip..].contains('/');
    let (root, cut, overwrite, fresh) = match target {
        Target::NewItem(dir) if single => (unique_path(&dir, &first, !single_file), strip + first.len(), false, true),
        Target::NewItem(dir) => {
            let name = base_name(zip_path);
            let stem = if is_zip_filename(name) { &name[..name.len() - 4] } else { name };
            let stem = if stem.trim().is_empty() { "Archivo" } else { stem };
            (unique_path(&dir, stem, true), strip, false, true)
        }
        Target::Into { dir, overwrite } => (fs::normalize_path("/", &dir), strip, overwrite, false),
    };

    let mut r = Extracted { path: root.clone(), files: 0, kept: 0, failed: 0, first_error: String::new() };
    if !single_file || !fresh {
        fs::mkdir(&root)?;
    }
    let mut done = 0;
    for e in picked {
        if !progress(done, total) {
            if fresh && fs::exists(&root) {
                let _ = fs::remove(&root);
            }
            return Err(String::from(CANCELLED));
        }
        let rest = e.name[cut..].trim_start_matches('/');
        let path = if rest.is_empty() { root.clone() } else { join(&root, rest) };
        let result = if e.is_dir {
            fs::mkdir(&path)
        } else if !overwrite && !fresh && fs::exists(&path) {
            r.kept += 1;
            Ok(())
        } else {
            zip::read_entry(&data, e)
                .and_then(|v| fs::write_file_shared(&path, Arc::new(v)))
                .map(|_| r.files += 1)
        };
        if let Err(m) = result {
            r.failed += 1;
            if r.first_error.is_empty() {
                r.first_error = format!("«{}»: {}", base_name(&e.name), m);
            }
        }
        done += e.size;
    }
    if r.files == 0 && r.failed > 0 {
        if fresh && fs::exists(&root) {
            let _ = fs::remove(&root);
        }
        return Err(r.first_error);
    }
    persist::mark_dirty();
    Ok(r)
}

// ───────────────────────────── Segundo plano ─────────────────────────────

/// One job at a time; `PERMILLE` and `CANCEL` belong to it.
static BUSY: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);
static PERMILLE: AtomicU32 = AtomicU32::new(0);
static LABEL: SpinLock<String> = SpinLock::new(String::new());
/// Result of the last job for the Compresor window: (ok, message).
static LAST: SpinLock<Option<(bool, String)>> = SpinLock::new(None);

/// (what it is doing, progress 0..=1000) of the job under way.
pub fn job() -> Option<(String, u32)> {
    BUSY.load(Ordering::Acquire).then(|| (LABEL.lock().clone(), PERMILLE.load(Ordering::Relaxed)))
}

pub fn cancel_job() {
    CANCEL.store(true, Ordering::Release);
}

pub fn last_result() -> Option<(bool, String)> {
    LAST.lock().clone()
}

pub fn clear_last_result() {
    *LAST.lock() = None;
}

fn report(done: u64, total: u64) -> bool {
    PERMILLE.store((done.min(total) * 1000 / total.max(1)) as u32, Ordering::Relaxed);
    !CANCEL.load(Ordering::Acquire)
}

fn notify(title: &str, body: &str, kind: NotifKind, folder: Option<String>) {
    let app = if folder.is_some() { AppId::Explorer } else { AppId::Zipper };
    notifications::push_with_action("zipper", AppId::Zipper.title_for(prefs::language()), title, body, kind, Some(app), folder);
}

/// Runs `work` on its own thread. It returns (title, message, folder to show, all went well).
fn start(
    label: String,
    fail_title: &'static str,
    work: impl FnOnce() -> Result<(&'static str, String, String, bool), String> + Send + 'static,
) {
    let lang = prefs::language();
    if BUSY.swap(true, Ordering::AcqRel) {
        notify(
            tr(lang, "Compresor está ocupado", "Archiver is busy", "El Compressor està ocupat"),
            tr(lang, "Espera a que termine el trabajo actual.", "Wait for the current job to finish.", "Espera que acabi la feina actual."),
            NotifKind::Warning,
            None,
        );
        return;
    }
    CANCEL.store(false, Ordering::Release);
    PERMILLE.store(0, Ordering::Relaxed);
    *LABEL.lock() = label;
    clear_last_result();
    let spawned = thread::spawn("zipkit", move || {
        let result = work();
        match result {
            Ok((title, msg, folder, clean)) => {
                *LAST.lock() = Some((clean, msg.clone()));
                notify(title, &msg, if clean { NotifKind::Success } else { NotifKind::Warning }, Some(folder));
            }
            Err(e) => {
                *LAST.lock() = Some((false, e.clone()));
                if e != CANCELLED {
                    notify(fail_title, &e, NotifKind::Error, None);
                }
            }
        }
        BUSY.store(false, Ordering::Release);
    });
    if let Err(e) = spawned {
        BUSY.store(false, Ordering::Release);
        notify(fail_title, e, NotifKind::Error, None);
    }
}

/// Compresses files or folders into a new ZIP next to the first one.
pub fn start_compress(paths: Vec<String>) {
    let Some(first) = paths.first() else { return };
    let lang = prefs::language();
    let name = String::from(base_name(first));
    let is_dir = fs::is_dir(first);
    let stem = match name.rfind('.') {
        Some(p) if p > 0 && !is_dir => &name[..p],
        _ => name.as_str(),
    };
    let stem = if paths.len() > 1 { tr(lang, "Archivo", "Archive", "Arxiu") } else { stem };
    // /System is read-only: leave the ZIP on the desktop.
    let dir = if fs::is_system_path(first) { "/Users/orbyt/Desktop" } else { parent_dir(first) };
    let dest = unique_path(dir, &format!("{}.zip", stem), false);
    let label = format!("{} «{}»…", tr(lang, "Comprimiendo", "Compressing", "Comprimint"), base_name(&dest));
    start(label, tr(lang, "No se pudo comprimir", "Could not compress", "No s'ha pogut comprimir"), move || {
        let files = compress(&paths, &dest, &mut report)?;
        let size = crate::apps::backup::human_size(fs::file_size(&dest).unwrap_or(0) as u64);
        let msg = format!("{} · {} · {}", base_name(&dest), i18n_files(files), size);
        Ok((tr(lang, "ZIP creado", "ZIP created", "ZIP creat"), msg, String::from(parent_dir(&dest)), true))
    });
}

pub fn i18n_files(n: usize) -> String {
    let lang = prefs::language();
    let word = if n == 1 { tr(lang, "archivo", "file", "fitxer") } else { tr(lang, "archivos", "files", "fitxers") };
    format!("{} {}", n, word)
}

/// Extracts next to the ZIP without overwriting anything. See [`extract`] for `base`/`only`.
pub fn start_extract(zip_path: String, base: String, only: Vec<String>) {
    let lang = prefs::language();
    let label = format!("{} «{}»…", tr(lang, "Extrayendo", "Extracting", "Extraient"), base_name(&zip_path));
    start(label, tr(lang, "No se pudo extraer", "Could not extract", "No s'ha pogut extreure"), move || {
        let dir = if fs::is_system_path(&zip_path) { "/Users/orbyt/Desktop" } else { parent_dir(&zip_path) };
        let r = extract(&zip_path, &base, &only, Target::NewItem(String::from(dir)), &mut report)?;
        let mut msg = format!("{} · {}", base_name(&r.path), i18n_files(r.files));
        if r.failed > 0 {
            msg.push_str(&format!(
                " · {} {} ({})",
                r.failed,
                tr(lang, "con error", "failed", "amb error"),
                r.first_error
            ));
        }
        let folder = if fs::is_dir(&r.path) { r.path } else { String::from(parent_dir(&r.path)) };
        Ok((tr(lang, "ZIP extraído", "ZIP extracted", "ZIP extret"), msg, folder, r.failed == 0))
    });
}

// ───────────────────────────── Autoprueba ─────────────────────────────

/// Only with `ORBYT_ZIP_SELFTEST=1` at build time: a full round trip on OrbytFS.
pub fn selftest() {
    let dir = "/Users/orbyt/Documents/zipdemo";
    let text = "OrbytOS comprime y extrae. ".repeat(4000);
    let noise: Vec<u8> = (0..90_000).map(|_| orbyt_kernel::random::u32() as u8).collect();
    let _ = fs::write_file(&format!("{}/léeme.txt", dir), text.as_bytes());
    let _ = fs::write_file(&format!("{}/sub/ruido.bin", dir), &noise);
    let _ = fs::write_file(&format!("{}/sub/vacio.txt", dir), b"");
    let _ = fs::mkdir(&format!("{}/carpeta vacía", dir));
    let zip = format!("{}.zip", dir);
    let ok = |b: bool| if b { "OK" } else { "FALLO" };

    let n = compress(&[String::from(dir)], &zip, &mut |_, _| true);
    orbyt_kernel::serial_println!("[ZIPTEST] comprimir: {} {:?} {:?} bytes", ok(n == Ok(3)), n, fs::file_size(&zip));
    let docs = || Target::NewItem(String::from("/Users/orbyt/Documents"));
    let r = extract(&zip, "", &[], docs(), &mut |_, _| true).map(|r| (r.path, r.files, r.failed));
    let out = "/Users/orbyt/Documents/zipdemo 2";
    let same = fs::read_file(&format!("{}/léeme.txt", out)).is_ok_and(|v| v == text.as_bytes())
        && fs::read_file(&format!("{}/sub/ruido.bin", out)).is_ok_and(|v| v == noise)
        && fs::file_size(&format!("{}/sub/vacio.txt", out)) == Some(0)
        && fs::is_dir(&format!("{}/carpeta vacía", out));
    orbyt_kernel::serial_println!("[ZIPTEST] extraer: {} {:?}", ok(same), r);
    let one = [String::from("zipdemo/sub/ruido.bin")];
    let r = extract(&zip, "zipdemo/sub", &one, docs(), &mut |_, _| true).map(|r| r.path);
    let same = fs::read_file("/Users/orbyt/Documents/ruido.bin").is_ok_and(|v| v == noise);
    orbyt_kernel::serial_println!("[ZIPTEST] extraer uno: {} {:?}", ok(same), r);
    let r = extract(&zip, "", &[], docs(), &mut |d, _| d == 0).map(|r| r.path);
    let clean = !fs::exists("/Users/orbyt/Documents/zipdemo 3");
    orbyt_kernel::serial_println!("[ZIPTEST] cancelar: {} {:?}", ok(clean && r.is_err()), r);
    let _ = fs::write_file("/Users/orbyt/Documents/roto.zip", b"esto no es un zip");
    let r = extract("/Users/orbyt/Documents/roto.zip", "", &[], docs(), &mut |_, _| true).map(|r| r.path);
    orbyt_kernel::serial_println!("[ZIPTEST] roto: {} {:?}", ok(r.is_err()), r);
    // Segundo plano, como desde Explorer (deja también la notificación en pantalla).
    start_compress(alloc::vec![format!("{}/sub", dir)]);
}
