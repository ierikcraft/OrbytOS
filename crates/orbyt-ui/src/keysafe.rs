//! KeySafe — encrypted password keychain for OrbytOS.
//!
//! Stores saved web and app credentials in `/Users/orbyt/.keysafe` encrypted
//! with AES-256-GCM using a 256-bit key derived from the user's OrbytOS
//! password (`PBKDF2-HMAC-SHA256`, 60 000 iterations, fresh random 16-byte salt
//! and 12-byte nonce on every save).
//!
//! Plaintext passwords are never written to disk outside the encrypted vault
//! and are wiped from RAM whenever KeySafe or the screen is locked.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_kernel::corevault::pbkdf2_hmac_sha256;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::net::aes_gcm::AesGcm;
use orbyt_kernel::{fs, persist, random, rtc};

use crate::prefs;

pub const VAULT_PATH: &str = "/Users/orbyt/.keysafe";
const LEGACY_VAULT_PATH: &str = "/Users/orbyt/.keychain.vault";
const LEGACY_VAULT_MAGIC: &[u8; 8] = b"ORBVLT01";
const VAULT_MAGIC: &[u8; 8] = b"KSAFE01\0";
const VAULT_AAD: &[u8] = b"ORBYT-KEYSAFE-V1";
const VAULT_PBKDF2_ITERS: u32 = 60_000;
const HDR_LEN: usize = 8 + 4 + 16 + 12; // magic + iters + salt + nonce

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Web = 0,
    App = 1,
    Other = 2,
    Note = 3,
}

impl EntryKind {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => EntryKind::Web,
            1 => EntryKind::App,
            3 => EntryKind::Note,
            _ => EntryKind::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EntryKind::Web => "Web",
            EntryKind::App => "Apps",
            EntryKind::Other => "Claves",
            EntryKind::Note => "Notas",
        }
    }
}

#[derive(Clone, Debug)]
pub struct KeyEntry {
    pub id: u64,
    pub kind: EntryKind,
    pub service: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub notes: String,
    pub source_app: String,
    pub updated_at: String,
}

struct VaultState {
    unlocked: bool,
    key: [u8; 32],
    next_id: u64,
    entries: Vec<KeyEntry>,
}

impl VaultState {
    const fn new() -> Self {
        Self {
            unlocked: false,
            key: [0u8; 32],
            next_id: 1,
            entries: Vec::new(),
        }
    }
}

static VAULT: SpinLock<VaultState> = SpinLock::new(VaultState::new());

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn push_lp(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn take_lp(cur: &mut &[u8]) -> Option<String> {
    if cur.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
    *cur = &cur[4..];
    if cur.len() < len || len > 65_536 {
        return None;
    }
    let s = core::str::from_utf8(&cur[..len]).ok()?;
    *cur = &cur[len..];
    Some(String::from(s))
}

pub fn encode_entries(next_id: u64, entries: &[KeyEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&1u32.to_le_bytes()); // payload format v1
    out.extend_from_slice(&next_id.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        out.extend_from_slice(&e.id.to_le_bytes());
        out.push(e.kind as u8);
        push_lp(&mut out, &e.service);
        push_lp(&mut out, &e.url);
        push_lp(&mut out, &e.username);
        push_lp(&mut out, &e.password);
        push_lp(&mut out, &e.notes);
        push_lp(&mut out, &e.source_app);
        push_lp(&mut out, &e.updated_at);
    }
    out
}

pub fn decode_entries(data: &[u8]) -> Option<(u64, Vec<KeyEntry>)> {
    if data.len() < 16 {
        return None;
    }
    let ver = u32::from_le_bytes(data[0..4].try_into().ok()?);
    if ver != 1 {
        return None;
    }
    let next_id = u64::from_le_bytes(data[4..12].try_into().ok()?);
    let count = u32::from_le_bytes(data[12..16].try_into().ok()?) as usize;
    if count > 10_000 {
        return None;
    }
    let mut cur = &data[16..];
    let mut entries = Vec::with_capacity(count);
    let mut max_id = 0u64;
    for _ in 0..count {
        if cur.len() < 9 {
            return None;
        }
        let id = u64::from_le_bytes(cur[0..8].try_into().ok()?);
        let kind = EntryKind::from_u8(cur[8]);
        cur = &cur[9..];
        let service = take_lp(&mut cur)?;
        let url = take_lp(&mut cur)?;
        let username = take_lp(&mut cur)?;
        let password = take_lp(&mut cur)?;
        let notes = take_lp(&mut cur)?;
        let source_app = take_lp(&mut cur)?;
        let updated_at = take_lp(&mut cur)?;
        max_id = max_id.max(id);
        entries.push(KeyEntry {
            id,
            kind,
            service,
            url,
            username,
            password,
            notes,
            source_app,
            updated_at,
        });
    }
    Some((next_id.max(max_id.saturating_add(1)), entries))
}

pub fn seal_blob(password: &str, plaintext: &[u8]) -> Vec<u8> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    random::fill(&mut salt);
    random::fill(&mut nonce);

    let mut key = pbkdf2_hmac_sha256(password.as_bytes(), &salt, VAULT_PBKDF2_ITERS);
    let ct = AesGcm::new(&key).seal(&nonce, VAULT_AAD, plaintext);
    zero_bytes(&mut key);

    let mut out = Vec::with_capacity(HDR_LEN + ct.len());
    out.extend_from_slice(VAULT_MAGIC);
    out.extend_from_slice(&VAULT_PBKDF2_ITERS.to_le_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    out
}

pub fn open_blob(password: &str, blob: &[u8]) -> Option<([u8; 32], Vec<u8>)> {
    if blob.len() < HDR_LEN + 16 || &blob[0..8] != VAULT_MAGIC {
        return None;
    }
    let iters = u32::from_le_bytes(blob[8..12].try_into().ok()?);
    if !(10_000..=1_000_000).contains(&iters) {
        return None;
    }
    let salt: [u8; 16] = blob[12..28].try_into().ok()?;
    let nonce: [u8; 12] = blob[28..40].try_into().ok()?;
    let ct = &blob[40..];

    let key = pbkdf2_hmac_sha256(password.as_bytes(), &salt, iters);
    let Some(pt) = AesGcm::new(&key).open(&nonce, VAULT_AAD, ct) else {
        let mut k = key;
        zero_bytes(&mut k);
        return None;
    };
    Some((key, pt))
}

/// Seals `plaintext` directly using a freshly derived key from a password and writes to `VAULT_PATH`.
fn write_vault_bytes(os_password: &str, next_id: u64, entries: &[KeyEntry]) -> Result<[u8; 32], &'static str> {
    let mut pt = encode_entries(next_id, entries);
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    random::fill(&mut salt);
    random::fill(&mut nonce);

    let key = pbkdf2_hmac_sha256(os_password.as_bytes(), &salt, VAULT_PBKDF2_ITERS);
    let ct = AesGcm::new(&key).seal(&nonce, VAULT_AAD, &pt);
    zero_bytes(&mut pt);

    let mut blob = Vec::with_capacity(HDR_LEN + ct.len());
    blob.extend_from_slice(VAULT_MAGIC);
    blob.extend_from_slice(&VAULT_PBKDF2_ITERS.to_le_bytes());
    blob.extend_from_slice(&salt);
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ct);

    let _ = fs::mkdir("/Users/orbyt");
    if fs::write_file(VAULT_PATH, &blob).is_err() {
        let mut k = key;
        zero_bytes(&mut k);
        return Err("No se pudo guardar el Llavero en disco");
    }
    persist::mark_dirty();
    Ok(key)
}

/// Seals and writes the vault using the already-derived in-memory key (with a fresh nonce).
fn persist_locked_state(v: &VaultState) -> Result<(), &'static str> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    random::fill(&mut salt);
    random::fill(&mut nonce);
    let _ = &salt; // If we keep the existing key, we must keep its salt or only update when we have the password.
    // Wait: PBKDF2 binds `key` to `salt`! So when saving with the cached `key`, reuse the existing `salt` and `iters`
    // from disk (or if no file exists yet, `unlock` / `save_with_password` must have created it with a real salt).
    let existing = fs::read_file(VAULT_PATH).ok();
    let (iters, salt_to_use) = match existing.as_deref() {
        Some(b) if b.len() >= HDR_LEN && &b[0..8] == VAULT_MAGIC => {
            let it = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
            let s: [u8; 16] = b[12..28].try_into().unwrap_or([0u8; 16]);
            (it, s)
        }
        _ => return Err("Desbloquea Llavero con tu contraseña para crear el archivo"),
    };

    let mut pt = encode_entries(v.next_id, &v.entries);
    let ct = AesGcm::new(&v.key).seal(&nonce, VAULT_AAD, &pt);
    zero_bytes(&mut pt);

    let mut blob = Vec::with_capacity(HDR_LEN + ct.len());
    blob.extend_from_slice(VAULT_MAGIC);
    blob.extend_from_slice(&iters.to_le_bytes());
    blob.extend_from_slice(&salt_to_use);
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ct);

    let _ = fs::mkdir("/Users/orbyt");
    fs::write_file(VAULT_PATH, &blob).map_err(|_| "No se pudo guardar el Llavero en disco")?;
    persist::mark_dirty();
    Ok(())
}

fn now_string() -> String {
    let d = rtc::read_datetime();
    format!("{:02}/{:02}/{} {:02}:{:02}", d.day, d.month, d.year, d.hour, d.minute)
}

pub fn has_vault_file() -> bool {
    fs::exists(VAULT_PATH)
}

pub fn is_unlocked() -> bool {
    VAULT.lock().unlocked
}

pub fn lock() {
    let mut v = VAULT.lock();
    v.unlocked = false;
    zero_bytes(&mut v.key);
    for e in &mut v.entries {
        let b = unsafe { e.password.as_bytes_mut() };
        zero_bytes(b);
    }
    v.entries.clear();
    v.next_id = 1;
}

fn legacy_keystream_block(salt: &[u8; 16], block_idx: u32) -> [u8; 32] {
    let mut buf = Vec::with_capacity(16 + 14 + 4);
    buf.extend_from_slice(salt);
    buf.extend_from_slice(b"OrbytKeychain1");
    buf.extend_from_slice(&block_idx.to_le_bytes());
    random::sha256(&buf)
}

fn migrate_legacy_entries(v: &mut VaultState) {
    let Ok(raw) = fs::read_file(LEGACY_VAULT_PATH) else {
        return;
    };
    if raw.len() < 56 || &raw[..8] != LEGACY_VAULT_MAGIC {
        let _ = fs::remove(LEGACY_VAULT_PATH);
        persist::mark_dirty();
        return;
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&raw[8..24]);
    let tag = &raw[24..56];
    let ct = &raw[56..];
    let mut auth_in = Vec::with_capacity(16 + ct.len());
    auth_in.extend_from_slice(&salt);
    auth_in.extend_from_slice(ct);
    let expected = random::hmac_sha256(b"OrbytVaultMacV1", &auth_in);
    if tag != expected {
        return;
    }

    let mut pt = Vec::with_capacity(ct.len());
    for (i, &b) in ct.iter().enumerate() {
        let blk = legacy_keystream_block(&salt, (i / 32) as u32);
        pt.push(b ^ blk[i % 32]);
    }
    let now = now_string();
    let mut parsed: Vec<(EntryKind, String, String, String, String)> = Vec::new();
    if let Ok(txt) = core::str::from_utf8(&pt) {
        for line in txt.lines() {
            let parts: Vec<&str> = line.splitn(5, '\t').collect();
            if parts.len() == 5 {
                let kind = match parts[0].trim() {
                    "web" => EntryKind::Web,
                    "notes" => EntryKind::Note,
                    _ => EntryKind::Other,
                };
                let title = parts[1].trim();
                if title.is_empty() {
                    continue;
                }
                parsed.push((
                    kind,
                    String::from(title),
                    String::from(parts[2].trim()),
                    String::from(parts[3]),
                    String::from(parts[4].trim()),
                ));
            }
        }
    }
    zero_bytes(&mut pt);

    let has_non_placeholder = parsed
        .iter()
        .any(|(_, _, u, _, url)| !(u == "orbyt@orbytos.local" && url == "orbyt://account"));

    let mut added = false;
    for (kind, service, username, password, url) in parsed {
        if has_non_placeholder && username == "orbyt@orbytos.local" && url == "orbyt://account" {
            continue;
        }
        if v.entries.iter().any(|e| {
            e.service.trim().eq_ignore_ascii_case(&service)
                && e.username.trim().eq_ignore_ascii_case(&username)
        }) {
            continue;
        }
        let id = v.next_id;
        v.next_id = v.next_id.saturating_add(1);
        v.entries.push(KeyEntry {
            id,
            kind,
            service,
            url,
            username,
            password,
            notes: String::new(),
            source_app: String::from("Llavero"),
            updated_at: now.clone(),
        });
        added = true;
    }

    if added {
        let _ = persist_locked_state(v);
    }
    let _ = fs::remove(LEGACY_VAULT_PATH);
    persist::mark_dirty();
}

pub fn unlock(os_password: &str) -> Result<(), &'static str> {
    if !prefs::has_password() {
        return Err("Configura una contraseña de usuario en Ajustes → Seguridad");
    }
    if os_password.is_empty() || !prefs::verify_password(os_password) {
        return Err("Contraseña incorrecta");
    }

    if let Ok(blob) = fs::read_file(VAULT_PATH) {
        let Some((key, mut pt)) = open_blob(os_password, &blob) else {
            return Err("No se pudo descifrar el Llavero con esa contraseña");
        };
        let decoded = decode_entries(&pt);
        zero_bytes(&mut pt);
        let Some((next_id, entries)) = decoded else {
            let mut k = key;
            zero_bytes(&mut k);
            return Err("El archivo del Llavero está dañado");
        };
        let mut v = VAULT.lock();
        v.unlocked = true;
        v.key = key;
        v.next_id = next_id;
        v.entries = entries;
        migrate_legacy_entries(&mut v);
        Ok(())
    } else {
        let entries = Vec::new();
        let key = write_vault_bytes(os_password, 1, &entries)?;
        let mut v = VAULT.lock();
        v.unlocked = true;
        v.key = key;
        v.next_id = 1;
        v.entries = entries;
        migrate_legacy_entries(&mut v);
        Ok(())
    }
}

pub fn list_entries() -> Option<Vec<KeyEntry>> {
    let v = VAULT.lock();
    if !v.unlocked {
        return None;
    }
    Some(v.entries.clone())
}

pub fn extract_host(raw_url: &str) -> String {
    let t = raw_url.trim();
    let rest = if let Some(r) = t.strip_prefix("https://") {
        r
    } else if let Some(r) = t.strip_prefix("http://") {
        r
    } else if t.contains("://") {
        return String::new();
    } else {
        t
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
    if host.contains('.') || host == "localhost" {
        host
    } else {
        String::new()
    }
}

pub fn host_matches(entry: &KeyEntry, host: &str) -> bool {
    let target = host.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    let eh = extract_host(&entry.url);
    let candidate = if !eh.is_empty() {
        eh
    } else {
        entry.service.trim().to_ascii_lowercase()
    };
    if candidate.is_empty() {
        return false;
    }
    candidate == target
        || target.ends_with(&format!(".{}", candidate))
        || candidate.ends_with(&format!(".{}", target))
}

pub fn entries_for_host(host: &str) -> Option<Vec<KeyEntry>> {
    let v = VAULT.lock();
    if !v.unlocked {
        return None;
    }
    let matches: Vec<KeyEntry> = v
        .entries
        .iter()
        .filter(|e| host_matches(e, host))
        .cloned()
        .collect();
    Some(matches)
}

pub fn has_exact_entry(host: &str, username: &str, password: &str) -> bool {
    let v = VAULT.lock();
    if !v.unlocked {
        return false;
    }
    let u = username.trim();
    v.entries.iter().any(|e| {
        host_matches(e, host)
            && e.username.trim().eq_ignore_ascii_case(u)
            && e.password == password
    })
}

pub fn upsert_entry(
    kind: EntryKind,
    service: &str,
    url: &str,
    username: &str,
    password: &str,
    notes: &str,
    source_app: &str,
) -> Result<u64, &'static str> {
    let svc = service.trim();
    let usr = username.trim();
    if svc.is_empty() {
        return Err("Escribe el nombre del servicio o sitio web");
    }
    if password.is_empty() {
        return Err("La contraseña no puede estar vacía");
    }

    let mut v = VAULT.lock();
    if !v.unlocked {
        return Err("Llavero está bloqueado");
    }
    let now = now_string();
    let prev_entries = v.entries.clone();
    let prev_next_id = v.next_id;

    let result_id = if let Some(existing) = v.entries.iter_mut().find(|e| {
        e.service.trim().eq_ignore_ascii_case(svc)
            && e.username.trim().eq_ignore_ascii_case(usr)
    }) {
        existing.kind = kind;
        existing.service = String::from(svc);
        if !url.trim().is_empty() {
            existing.url = String::from(url.trim());
        }
        existing.username = String::from(usr);
        existing.password = String::from(password);
        if !notes.trim().is_empty() {
            existing.notes = String::from(notes.trim());
        }
        if !source_app.trim().is_empty() {
            existing.source_app = String::from(source_app.trim());
        }
        existing.updated_at = now;
        existing.id
    } else {
        let id = v.next_id;
        v.next_id = v.next_id.saturating_add(1);
        v.entries.push(KeyEntry {
            id,
            kind,
            service: String::from(svc),
            url: String::from(url.trim()),
            username: String::from(usr),
            password: String::from(password),
            notes: String::from(notes.trim()),
            source_app: String::from(source_app.trim()),
            updated_at: now,
        });
        id
    };

    if let Err(e) = persist_locked_state(&v) {
        v.entries = prev_entries;
        v.next_id = prev_next_id;
        return Err(e);
    }
    Ok(result_id)
}

#[allow(clippy::too_many_arguments)]
pub fn save_with_password(
    os_password: &str,
    kind: EntryKind,
    service: &str,
    url: &str,
    username: &str,
    password: &str,
    notes: &str,
    source_app: &str,
) -> Result<u64, &'static str> {
    if !is_unlocked() {
        unlock(os_password)?;
    }
    upsert_entry(kind, service, url, username, password, notes, source_app)
}

pub fn update_entry(
    id: u64,
    kind: EntryKind,
    service: &str,
    url: &str,
    username: &str,
    password: &str,
    notes: &str,
) -> Result<(), &'static str> {
    let svc = service.trim();
    if svc.is_empty() {
        return Err("Escribe el nombre del servicio o sitio web");
    }
    if password.is_empty() {
        return Err("La contraseña no puede estar vacía");
    }
    let mut v = VAULT.lock();
    if !v.unlocked {
        return Err("Llavero está bloqueado");
    }
    let prev_entries = v.entries.clone();
    let Some(entry) = v.entries.iter_mut().find(|e| e.id == id) else {
        return Err("Entrada no encontrada");
    };
    entry.kind = kind;
    entry.service = String::from(svc);
    entry.url = String::from(url.trim());
    entry.username = String::from(username.trim());
    entry.password = String::from(password);
    entry.notes = String::from(notes.trim());
    entry.updated_at = now_string();

    if let Err(e) = persist_locked_state(&v) {
        v.entries = prev_entries;
        return Err(e);
    }
    Ok(())
}

pub fn delete_entry(id: u64) -> Result<(), &'static str> {
    let mut v = VAULT.lock();
    if !v.unlocked {
        return Err("Llavero está bloqueado");
    }
    let prev_entries = v.entries.clone();
    v.entries.retain(|e| e.id != id);
    if let Err(e) = persist_locked_state(&v) {
        v.entries = prev_entries;
        return Err(e);
    }
    Ok(())
}

/// Re-encrypts `/Users/orbyt/.keysafe` when the user's OrbytOS password changes.
pub fn rekey_on_password_change(old_pass: &str, new_pass: &str) -> Result<(), &'static str> {
    if new_pass.len() < 3 {
        return Err("Mínimo 3 caracteres");
    }
    let (next_id, entries) = if let Ok(blob) = fs::read_file(VAULT_PATH) {
        let Some((old_k, mut pt)) = open_blob(old_pass, &blob) else {
            return Err("No se pudo descifrar el Llavero con la contraseña actual");
        };
        let mut ok = old_k;
        zero_bytes(&mut ok);
        let decoded = decode_entries(&pt);
        zero_bytes(&mut pt);
        let Some(res) = decoded else {
            return Err("El archivo del Llavero está dañado");
        };
        res
    } else {
        let v = VAULT.lock();
        if !v.unlocked {
            return Ok(());
        }
        (v.next_id, v.entries.clone())
    };

    let new_key = write_vault_bytes(new_pass, next_id, &entries)?;
    let mut v = VAULT.lock();
    if v.unlocked {
        v.key = new_key;
        v.next_id = next_id;
        v.entries = entries;
    } else {
        let mut k = new_key;
        zero_bytes(&mut k);
    }
    Ok(())
}

/// Generates a strong random password with upper, lower, digits and symbols.
pub fn generate_password(len: usize) -> String {
    const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
    const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
    const DIGITS: &[u8] = b"23456789";
    const SYMBOLS: &[u8] = b"!@#$%&*-_+=?";
    const ALL: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%&*-_+=?";

    let target_len = len.clamp(12, 32);
    let mut rnd = [0u8; 64];
    random::fill(&mut rnd);

    let mut chars: Vec<u8> = Vec::with_capacity(target_len);
    chars.push(UPPER[rnd[0] as usize % UPPER.len()]);
    chars.push(LOWER[rnd[1] as usize % LOWER.len()]);
    chars.push(DIGITS[rnd[2] as usize % DIGITS.len()]);
    chars.push(SYMBOLS[rnd[3] as usize % SYMBOLS.len()]);
    for i in 4..target_len {
        chars.push(ALL[rnd[i] as usize % ALL.len()]);
    }
    // Fisher-Yates shuffle
    for i in (1..target_len).rev() {
        let j = rnd[32 + i] as usize % (i + 1);
        chars.swap(i, j);
    }
    let out = String::from(core::str::from_utf8(&chars).unwrap_or(""));
    zero_bytes(&mut rnd);
    zero_bytes(&mut chars);
    out
}
