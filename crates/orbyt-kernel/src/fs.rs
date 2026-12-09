use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::memory::SpinLock;
use crate::timer;

static FS_GEN: AtomicU64 = AtomicU64::new(1);

pub fn generation() -> u64 {
    FS_GEN.load(Ordering::Acquire)
}

#[inline]
fn bump_gen() {
    FS_GEN.fetch_add(1, Ordering::Release);
}

#[derive(Clone)]
pub enum FsNode {
    Dir(BTreeMap<String, FsNode>),
    File {
        content: Vec<u8>,
        created_ticks: u64,
        modified_ticks: u64,
    },
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: usize,
}

#[derive(Clone, Debug)]
pub struct SearchMatch {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
}

static FS_ROOT: SpinLock<Option<FsNode>> = SpinLock::new(None);

pub fn normalize_path(cwd: &str, input: &str) -> String {
    let raw = if input.starts_with('/') {
        input.to_string()
    } else if input == "~" {
        String::from("/Users/orbyt")
    } else if let Some(rest) = input.strip_prefix("~/") {
        format!("/Users/orbyt/{}", rest)
    } else if cwd == "/" {
        format!("/{}", input)
    } else {
        format!("{}/{}", cwd, input)
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        String::from("/")
    } else {
        let mut out = String::new();
        for s in stack {
            out.push('/');
            out.push_str(s);
        }
        out
    }
}

fn split_parent(abs_path: &str) -> Option<(Vec<&str>, &str)> {
    let trimmed = abs_path.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = trimmed.split('/').collect();
    let leaf = parts.pop()?;
    Some((parts, leaf))
}

fn walk_dir_mut<'a>(root: &'a mut FsNode, comps: &[&str], create_dirs: bool) -> Option<&'a mut BTreeMap<String, FsNode>> {
    let mut cur = root;
    for &c in comps {
        let FsNode::Dir(map) = cur else {
            return None;
        };
        if create_dirs && !map.contains_key(c) {
            map.insert(String::from(c), FsNode::Dir(BTreeMap::new()));
        }
        cur = map.get_mut(c)?;
    }
    match cur {
        FsNode::Dir(map) => Some(map),
        _ => None,
    }
}

fn walk_node<'a>(root: &'a FsNode, abs_path: &str) -> Option<&'a FsNode> {
    let trimmed = abs_path.trim_matches('/');
    if trimmed.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for seg in trimmed.split('/') {
        let FsNode::Dir(map) = cur else {
            return None;
        };
        cur = map.get(seg)?;
    }
    Some(cur)
}

pub fn init() {
    let root = FsNode::Dir(BTreeMap::new());
    let mut guard = FS_ROOT.lock();
    *guard = Some(root);
    drop(guard);

    let _ = mkdir_system("/System/Kernel");
    let _ = mkdir("/Applications");
    let _ = mkdir("/Users/orbyt/Desktop");
    let _ = mkdir("/Users/orbyt/Documents");
    let _ = mkdir("/Users/orbyt/Downloads");
    let _ = mkdir("/Users/orbyt/Notes");
    let _ = mkdir("/Users/orbyt/Projects");
    let _ = mkdir(TRASH_DIR);

    let _ = write_system_file(
        "/System/Kernel/version.txt",
        b"OrbytOS 1.0 (Aether)\nArquitectura: x86_64 bare-metal UEFI\nKernel: orbyt-kernel 0.1.0 (#[no_std] Rust)\n",
    );
}

/// True when `abs_path` points to `/System` or anything inside `/System/`.
pub fn is_system_path(abs_path: &str) -> bool {
    let norm = normalize_path("/", abs_path);
    let lower = norm.to_ascii_lowercase();
    lower == "/system" || lower.starts_with("/system/")
}

const ERR_SYSTEM_READONLY: &str = "Sistema protegido: /System es de solo lectura";

fn write_file_inner(abs_path: &str, data: &[u8]) -> Result<(), &'static str> {
    let norm = normalize_path("/", abs_path);
    let Some((parents, name)) = split_parent(&norm) else {
        return Err("Ruta de archivo invalida");
    };
    let mut guard = FS_ROOT.lock();
    let root = guard.as_mut().ok_or("OrbytFS no montado")?;
    let dir = walk_dir_mut(root, &parents, true).ok_or("No se pudo crear ruta padre")?;
    let now = timer::ticks();
    let created = match dir.get(name) {
        Some(FsNode::Dir(_)) => return Err("Existe un directorio con ese nombre"),
        Some(FsNode::File { created_ticks, .. }) => *created_ticks,
        None => now,
    };
    dir.insert(
        String::from(name),
        FsNode::File {
            content: data.to_vec(),
            created_ticks: created,
            modified_ticks: now,
        },
    );
    drop(guard);
    bump_gen();
    Ok(())
}

fn mkdir_inner(abs_path: &str) -> Result<(), &'static str> {
    let norm = normalize_path("/", abs_path);
    let trimmed = norm.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(());
    }
    let comps: Vec<&str> = trimmed.split('/').collect();
    let mut guard = FS_ROOT.lock();
    let root = guard.as_mut().ok_or("OrbytFS no montado")?;
    let _ = walk_dir_mut(root, &comps, true).ok_or("Ruta contiene un archivo")?;
    drop(guard);
    bump_gen();
    Ok(())
}

/// Internal OS/kernel writer allowed to populate read-only metadata inside `/System`.
pub fn write_system_file(abs_path: &str, data: &[u8]) -> Result<(), &'static str> {
    write_file_inner(abs_path, data)
}

/// Internal OS/kernel directory creator allowed inside `/System`.
pub fn mkdir_system(abs_path: &str) -> Result<(), &'static str> {
    mkdir_inner(abs_path)
}

pub fn write_file(abs_path: &str, data: &[u8]) -> Result<(), &'static str> {
    if is_system_path(abs_path) {
        return Err(ERR_SYSTEM_READONLY);
    }
    write_file_inner(abs_path, data)
}

pub fn mkdir(abs_path: &str) -> Result<(), &'static str> {
    if is_system_path(abs_path) {
        return Err(ERR_SYSTEM_READONLY);
    }
    mkdir_inner(abs_path)
}

pub fn remove(abs_path: &str) -> Result<(), &'static str> {
    let norm = normalize_path("/", abs_path);
    if is_system_path(&norm) {
        return Err(ERR_SYSTEM_READONLY);
    }
    let Some((parents, name)) = split_parent(&norm) else {
        return Err("No se puede eliminar la raiz");
    };
    let mut guard = FS_ROOT.lock();
    let root = guard.as_mut().ok_or("OrbytFS no montado")?;
    let dir = walk_dir_mut(root, &parents, false).ok_or("Ruta no encontrada")?;
    if dir.remove(name).is_none() {
        return Err("Archivo o carpeta no existe");
    }
    drop(guard);
    bump_gen();
    Ok(())
}

/// Move/rename a file or directory. Fails if `dst` exists or `dst` is inside `src`.
pub fn rename(src: &str, dst: &str) -> Result<(), &'static str> {
    let src_n = normalize_path("/", src);
    let dst_n = normalize_path("/", dst);
    if is_system_path(&src_n) || is_system_path(&dst_n) {
        return Err(ERR_SYSTEM_READONLY);
    }
    if src_n == dst_n {
        return Ok(());
    }
    if dst_n.starts_with(&src_n) && dst_n.as_bytes().get(src_n.len()) == Some(&b'/') {
        return Err("No se puede mover una carpeta dentro de si misma");
    }
    let Some((sp, sname)) = split_parent(&src_n) else {
        return Err("No se puede mover la raiz");
    };
    let Some((dp, dname)) = split_parent(&dst_n) else {
        return Err("Destino invalido");
    };
    let mut guard = FS_ROOT.lock();
    let root = guard.as_mut().ok_or("OrbytFS no montado")?;
    {
        let ddir = walk_dir_mut(root, &dp, true).ok_or("No se pudo crear ruta destino")?;
        if ddir.contains_key(dname) {
            return Err("El destino ya existe");
        }
    }
    let node = {
        let sdir = walk_dir_mut(root, &sp, false).ok_or("Ruta no encontrada")?;
        sdir.remove(sname).ok_or("Archivo o carpeta no existe")?
    };
    let ddir = walk_dir_mut(root, &dp, true).ok_or("No se pudo crear ruta destino")?;
    ddir.insert(String::from(dname), node);
    drop(guard);
    bump_gen();
    Ok(())
}

// ───────────────────────────── Papelera ─────────────────────────────

pub const TRASH_DIR: &str = "/Users/orbyt/.Trash";

/// Trash entry name -> original absolute path (for "Restaurar").
static TRASH_ORIGINS: SpinLock<BTreeMap<String, String>> = SpinLock::new(BTreeMap::new());

/// True if `abs_path` is the trash folder or something inside it.
pub fn is_in_trash(abs_path: &str) -> bool {
    let n = normalize_path("/", abs_path);
    n == TRASH_DIR || n.starts_with("/Users/orbyt/.Trash/")
}

fn unique_trash_name(name: &str) -> String {
    let first = format!("{}/{}", TRASH_DIR, name);
    if !exists(&first) {
        return String::from(name);
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let mut n = 2u32;
    loop {
        let cand = format!("{} {}{}", stem, n, ext);
        if !exists(&format!("{}/{}", TRASH_DIR, cand)) {
            return cand;
        }
        n += 1;
    }
}

/// Move a file/folder to the trash. Returns the name it got inside the trash.
pub fn move_to_trash(abs_path: &str) -> Result<String, &'static str> {
    let norm = normalize_path("/", abs_path);
    if is_system_path(&norm) {
        return Err(ERR_SYSTEM_READONLY);
    }
    if norm == "/" || norm == "/Users" || norm == "/Users/orbyt" {
        return Err("Elemento protegido del sistema");
    }
    if is_in_trash(&norm) {
        return Err("Ya esta en la Papelera");
    }
    if !exists(&norm) {
        return Err("Archivo o carpeta no existe");
    }
    let _ = mkdir(TRASH_DIR);
    let name = split_parent(&norm).map(|(_, n)| n).unwrap_or("item");
    let tname = unique_trash_name(name);
    rename(&norm, &format!("{}/{}", TRASH_DIR, tname))?;
    TRASH_ORIGINS.lock().insert(tname.clone(), norm);
    bump_gen();
    Ok(tname)
}

/// Original location of a trashed entry, if known.
pub fn trash_origin(trash_name: &str) -> Option<String> {
    TRASH_ORIGINS.lock().get(trash_name).cloned()
}

/// Restore a trashed entry to its original location. Returns the restored path.
pub fn restore_from_trash(trash_name: &str) -> Result<String, &'static str> {
    let src = format!("{}/{}", TRASH_DIR, trash_name);
    if !exists(&src) {
        return Err("No esta en la Papelera");
    }
    let orig = trash_origin(trash_name)
        .unwrap_or_else(|| format!("/Users/orbyt/Desktop/{}", trash_name));
    let mut dst = orig.clone();
    if exists(&dst) {
        let mut n = 2u32;
        loop {
            let cand = format!("{} {}", orig, n);
            if !exists(&cand) {
                dst = cand;
                break;
            }
            n += 1;
        }
    }
    rename(&src, &dst)?;
    TRASH_ORIGINS.lock().remove(trash_name);
    bump_gen();
    Ok(dst)
}

/// Permanently delete a single trashed entry.
pub fn delete_from_trash(trash_name: &str) -> Result<(), &'static str> {
    remove(&format!("{}/{}", TRASH_DIR, trash_name))?;
    TRASH_ORIGINS.lock().remove(trash_name);
    bump_gen();
    Ok(())
}

/// Permanently delete everything in the trash. Returns how many items were removed.
pub fn empty_trash() -> usize {
    let items = list_dir(TRASH_DIR).unwrap_or_default();
    let mut n = 0;
    for it in items.iter() {
        if remove(&format!("{}/{}", TRASH_DIR, it.name)).is_ok() {
            n += 1;
        }
    }
    TRASH_ORIGINS.lock().clear();
    bump_gen();
    n
}

/// Number of top-level items currently in the trash.
pub fn trash_count() -> usize {
    list_dir(TRASH_DIR).map(|v| v.len()).unwrap_or(0)
}

pub fn exists(abs_path: &str) -> bool {
    let norm = normalize_path("/", abs_path);
    let guard = FS_ROOT.lock();
    let Some(root) = guard.as_ref() else {
        return false;
    };
    walk_node(root, &norm).is_some()
}

pub fn is_dir(abs_path: &str) -> bool {
    let norm = normalize_path("/", abs_path);
    let guard = FS_ROOT.lock();
    let Some(root) = guard.as_ref() else {
        return false;
    };
    matches!(walk_node(root, &norm), Some(FsNode::Dir(_)))
}

pub fn read_file(abs_path: &str) -> Result<Vec<u8>, &'static str> {
    let norm = normalize_path("/", abs_path);
    let guard = FS_ROOT.lock();
    let root = guard.as_ref().ok_or("OrbytFS no montado")?;
    match walk_node(root, &norm) {
        Some(FsNode::File { content, .. }) => Ok(content.clone()),
        Some(FsNode::Dir(_)) => Err("Es un directorio"),
        None => Err("Archivo no encontrado"),
    }
}

pub fn read_to_string(abs_path: &str) -> Result<String, &'static str> {
    let bytes = read_file(abs_path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn list_dir(abs_path: &str) -> Result<Vec<DirEntry>, &'static str> {
    let norm = normalize_path("/", abs_path);
    let guard = FS_ROOT.lock();
    let root = guard.as_ref().ok_or("OrbytFS no montado")?;
    let Some(FsNode::Dir(map)) = walk_node(root, &norm) else {
        return Err("No es un directorio valido");
    };
    let mut out = Vec::new();
    for (name, node) in map.iter() {
        match node {
            FsNode::Dir(_) => out.push(DirEntry {
                name: name.clone(),
                is_dir: true,
                size: 0,
            }),
            FsNode::File { content, .. } => out.push(DirEntry {
                name: name.clone(),
                is_dir: false,
                size: content.len(),
            }),
        }
    }
    // Directories first, then files alphabetically
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

pub fn search(query: &str, max_results: usize) -> Vec<SearchMatch> {
    let q = query.to_lowercase();
    let guard = FS_ROOT.lock();
    let Some(root) = guard.as_ref() else {
        return Vec::new();
    };
    let mut results = Vec::new();
    fn visit(node: &FsNode, cur_path: &str, name: &str, q: &str, out: &mut Vec<SearchMatch>, max: usize) {
        if out.len() >= max {
            return;
        }
        match node {
            FsNode::Dir(map) => {
                if !cur_path.is_empty() && name.to_lowercase().contains(q) {
                    out.push(SearchMatch {
                        path: String::from(cur_path),
                        name: String::from(name),
                        is_dir: true,
                    });
                }
                for (child_name, child_node) in map.iter() {
                    if child_name.starts_with('.') {
                        continue; // hidden entries (e.g. .Trash) are not searchable
                    }
                    let child_path = if cur_path == "/" || cur_path.is_empty() {
                        format!("/{}", child_name)
                    } else {
                        format!("{}/{}", cur_path, child_name)
                    };
                    visit(child_node, &child_path, child_name, q, out, max);
                }
            }
            FsNode::File { .. } => {
                if name.to_lowercase().contains(q) || cur_path.to_lowercase().contains(q) {
                    out.push(SearchMatch {
                        path: String::from(cur_path),
                        name: String::from(name),
                        is_dir: false,
                    });
                }
            }
        }
    }
    visit(root, "", "", &q, &mut results, max_results);
    results
}

pub fn tree_lines(abs_path: &str) -> Result<Vec<String>, &'static str> {
    let norm = normalize_path("/", abs_path);
    let guard = FS_ROOT.lock();
    let root = guard.as_ref().ok_or("OrbytFS no montado")?;
    let start = walk_node(root, &norm).ok_or("Ruta no encontrada")?;
    let mut lines = Vec::new();
    lines.push(norm.clone());

    fn rec(node: &FsNode, prefix: &str, lines: &mut Vec<String>) {
        let FsNode::Dir(map) = node else { return };
        let count = map.len();
        for (i, (name, child)) in map.iter().enumerate() {
            let last = i + 1 == count;
            let branch = if last { "└── " } else { "├── " };
            match child {
                FsNode::Dir(_) => {
                    lines.push(format!("{}{}{}/", prefix, branch, name));
                    let next_prefix = format!("{}{}", prefix, if last { "    " } else { "│   " });
                    rec(child, &next_prefix, lines);
                }
                FsNode::File { content, .. } => {
                    lines.push(format!("{}{}{} ({} B)", prefix, branch, name, content.len()));
                }
            }
        }
    }
    rec(start, "", &mut lines);
    Ok(lines)
}

pub type SnapshotEntry = (String, bool, Vec<u8>);

fn collect_tree(node: &FsNode, cur_path: &str, out: &mut Vec<SnapshotEntry>) {
    let FsNode::Dir(map) = node else { return };
    for (name, child) in map.iter() {
        let p = format!("{}/{}", cur_path, name);
        match child {
            FsNode::Dir(_) => {
                out.push((p.clone(), true, Vec::new()));
                collect_tree(child, &p, out);
            }
            FsNode::File { content, .. } => {
                out.push((p, false, content.clone()));
            }
        }
    }
}

/// Snapshot `/Users/orbyt`, `/Applications`, and Trash origin paths for disk persistence.
pub fn snapshot_user_tree() -> (Vec<SnapshotEntry>, Vec<(String, String)>) {
    let mut entries = Vec::new();
    {
        let guard = FS_ROOT.lock();
        if let Some(root) = guard.as_ref() {
            if let Some(user_dir) = walk_node(root, "/Users/orbyt") {
                collect_tree(user_dir, "/Users/orbyt", &mut entries);
            }
            if let Some(apps_dir) = walk_node(root, "/Applications") {
                collect_tree(apps_dir, "/Applications", &mut entries);
            }
        }
    }
    let origins = TRASH_ORIGINS
        .lock()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (entries, origins)
}

/// Restore saved `/Users/orbyt`, `/Applications`, and Trash origin paths from disk.
pub fn restore_user_tree(entries: &[SnapshotEntry], origins: &[(String, String)]) {
    {
        let mut guard = FS_ROOT.lock();
        if let Some(root) = guard.as_mut() {
            if let Some(dir) = walk_dir_mut(root, &["Users", "orbyt"], true) {
                dir.clear();
            }
            if let Some(dir) = walk_dir_mut(root, &["Applications"], true) {
                dir.clear();
            }
        }
    }

    let _ = mkdir("/Applications");
    let _ = mkdir("/Users/orbyt/Desktop");
    let _ = mkdir("/Users/orbyt/Documents");
    let _ = mkdir("/Users/orbyt/Downloads");
    let _ = mkdir("/Users/orbyt/Notes");
    let _ = mkdir("/Users/orbyt/Projects");
    let _ = mkdir(TRASH_DIR);

    for (path, is_dir, data) in entries {
        if !(path.starts_with("/Users/orbyt/") || path.starts_with("/Applications/")) {
            continue;
        }
        if *is_dir {
            let _ = mkdir(path);
        } else {
            let _ = write_file(path, data);
        }
    }

    let mut tlock = TRASH_ORIGINS.lock();
    tlock.clear();
    for (k, v) in origins {
        tlock.insert(k.clone(), v.clone());
    }
    drop(tlock);
    bump_gen();
}

// ───────────────────────────── Volúmenes (máquinas virtuales Oreo) ─────────────────────────────

/// A complete, independent OrbytFS: its own tree plus its own Trash bookkeeping.
///
/// The running system owns the mounted volume. An Oreo virtual machine owns another one and
/// swaps it in with [`swap_volume`] only while its own code runs, so its apps, files and
/// photos never mix with the host's (or with other VMs').
pub struct FsVolume {
    root: Option<FsNode>,
    trash: BTreeMap<String, String>,
}

impl FsVolume {
    pub const fn empty() -> Self {
        Self {
            root: None,
            trash: BTreeMap::new(),
        }
    }

    /// A freshly formatted volume with the stock OrbytOS layout (as on first boot).
    pub fn fresh() -> Self {
        let mut vol = Self::empty();
        swap_volume(&mut vol);
        init();
        swap_volume(&mut vol);
        vol
    }
}

/// Exchanges the mounted volume with `vol`. Calling it again with the same `vol` restores
/// the previous one. Does not bump [`generation`]: no file changed, only which disk is mounted.
pub fn swap_volume(vol: &mut FsVolume) {
    core::mem::swap(&mut *FS_ROOT.lock(), &mut vol.root);
    core::mem::swap(&mut *TRASH_ORIGINS.lock(), &mut vol.trash);
}
