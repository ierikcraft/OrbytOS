//! KeySign: certificates bound to OrbytAccount, Craft Developer verification,
//! `.ks` certificate lists, malware account blocking, and independent developer prompt.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::random::{fill, hmac_sha256, sha256};
use orbyt_kernel::{fs, net, persist, timer};

use crate::account::{self, RemoteCertStatus};
use crate::apps::dolphin;
use crate::orp::{self, OrpPackage, OFFICIAL_CATALOG};
use crate::prefs;
use crate::theme::Theme;

pub const KEYSIGN_DIR: &str = "/Users/orbyt/.keysign";
pub const KS_LISTS_DB: &str = "/Users/orbyt/.keysign/lists.db";
pub const SIGNED_DB: &str = "/Users/orbyt/.keysign/signed.db";
pub const DEVICE_KEY_PATH: &str = "/Users/orbyt/.keysign/device.key";
pub const BLOCKED_DB: &str = "/Users/orbyt/.keysign/blocked.db";
pub const ACCEPTED_DB: &str = "/Users/orbyt/.keysign/accepted.db";
pub const CERTS_CACHE_DB: &str = "/Users/orbyt/.keysign/certs_cache.db";

pub const OFFICIAL_CERT_ID: &str = "orbyt-official";
pub const OFFICIAL_ISSUER: &str = "OrbytOS Official Authority";

const MAX_KS_BYTES: usize = 256 * 1024;
const MAX_KS_LISTS: usize = 64;
const MAX_CERTS_PER_LIST: usize = 64;
const MAX_PROGRAMS_PER_LIST: usize = 512;
const MAX_LOCAL_SIGNED: usize = 512;
const MAX_BLOCKED: usize = 512;
const MAX_ACCEPTED: usize = 512;
const MAX_CERTS_CACHE: usize = 512;
const REMOTE_CACHE_TTL_MS: u64 = 30_000;

static REMOTE_MEM_CACHE: SpinLock<Vec<(String, u64, RemoteCertStatus)>> = SpinLock::new(Vec::new());

// ───────────────────────────── Crypto & Hashing ─────────────────────────────

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn is_valid_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn official_fingerprint() -> String {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(b"ORBYT-KS-OFFICIAL-FP-V1:");
    buf.extend_from_slice(OFFICIAL_CERT_ID.as_bytes());
    hex_encode(&sha256(&buf))
}

fn push_len_bytes(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
}

pub fn canonical_package_hash(pkg: &OrpPackage) -> [u8; 32] {
    let mut buf = Vec::with_capacity(512);
    buf.extend_from_slice(b"ORBPKG1_KS_CANON\n");
    push_len_bytes(&mut buf, orp::sanitize_id(&pkg.id).as_bytes());
    push_len_bytes(&mut buf, pkg.name.as_bytes());
    push_len_bytes(&mut buf, pkg.version.as_bytes());
    push_len_bytes(&mut buf, pkg.author.as_bytes());
    push_len_bytes(&mut buf, pkg.category.as_bytes());
    push_len_bytes(&mut buf, pkg.description.as_bytes());
    push_len_bytes(&mut buf, pkg.entry.as_bytes());
    buf.push(if pkg.native { 1 } else { 0 });
    push_len_bytes(&mut buf, pkg.icon_png.as_bytes());
    buf.extend_from_slice(&(pkg.files.len() as u32).to_le_bytes());
    for (path, bytes) in &pkg.files {
        push_len_bytes(&mut buf, path.as_bytes());
        push_len_bytes(&mut buf, bytes);
    }
    sha256(&buf)
}

pub fn canonical_package_hash_hex(pkg: &OrpPackage) -> String {
    hex_encode(&canonical_package_hash(pkg))
}

fn compute_signature(key: &[u8], pkg_id: &str, hash_hex: &str) -> String {
    let msg = format!("ORBYT-KS-SIG-V1:{}:{}", orp::sanitize_id(pkg_id), hash_hex);
    hex_encode(&hmac_sha256(key, msg.as_bytes()))
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ───────────────────────────── OrbytAccount Cert ─────────────────────────────

struct AccountCert {
    account_id: String,
    cert_id: String,
    issuer: String,
    fingerprint: String,
    craft_dev: String,
    blocked: bool,
    secret: [u8; 32],
}

pub fn account_cert_id(user_id: &str) -> String {
    let clean = sanitize_id_part(user_id);
    if clean.is_empty() {
        String::from("orbyt-acc-unknown")
    } else {
        format!("orbyt-acc-{}", clean)
    }
}

fn account_id_from_cert<'a>(cert_id: &'a str) -> Option<&'a str> {
    cert_id.strip_prefix("orbyt-acc-").filter(|s| !s.is_empty())
}

fn read_device_master_key() -> Option<[u8; 32]> {
    let bytes = fs::read_file(DEVICE_KEY_PATH).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Some(out)
}

fn ensure_device_master_key() -> Result<[u8; 32], String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: una app en AppVault no puede acceder a la clave de firma de OrbytOS",
        ));
    }
    if let Some(existing) = read_device_master_key() {
        return Ok(existing);
    }
    let mut secret = [0u8; 32];
    fill(&mut secret);
    let _ = fs::mkdir(KEYSIGN_DIR);
    fs::write_file(DEVICE_KEY_PATH, &secret).map_err(String::from)?;
    persist::mark_dirty();
    Ok(secret)
}

fn derive_account_cert(device_key: &[u8; 32], p: &account::Profile) -> AccountCert {
    let msg = format!("ORBYT-KS-ACC-V1:{}", p.id.trim());
    let secret = hmac_sha256(device_key, msg.as_bytes());
    let mut fp_buf = Vec::with_capacity(24 + 32);
    fp_buf.extend_from_slice(b"ORBYT-KS-ACC-FP-V1:");
    fp_buf.extend_from_slice(&secret);
    let fingerprint = hex_encode(&sha256(&fp_buf));
    let cert_id = account_cert_id(&p.id);
    let name = if p.name.trim().is_empty() {
        p.email.trim()
    } else {
        p.name.trim()
    };
    let issuer = if name.is_empty() {
        format!("OrbytAccount ({})", p.id)
    } else {
        format!("OrbytAccount ({})", sanitize_field(name))
    };
    let blocked = p.keysign_blocked || is_cert_blocked(&cert_id, &p.id).is_some();
    AccountCert {
        account_id: p.id.clone(),
        cert_id,
        issuer,
        fingerprint,
        craft_dev: p.craft_dev.clone(),
        blocked,
        secret,
    }
}

fn read_account_cert_readonly() -> Option<AccountCert> {
    if !account::signed_in() {
        return None;
    }
    let p = account::profile()?;
    if p.id.trim().is_empty() {
        return None;
    }
    let dk = read_device_master_key()?;
    Some(derive_account_cert(&dk, &p))
}

fn ensure_account_cert() -> Result<AccountCert, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: se requiere OrbytOS fuera de AppVault para firmar un programa",
        ));
    }
    if !account::signed_in() {
        return Err(String::from(
            "KeySign: inicia sesión en tu OrbytAccount (Ajustes → OrbytAccount) para firmar programas",
        ));
    }
    let p = account::profile().ok_or_else(|| {
        String::from("KeySign: inicia sesión en tu OrbytAccount para firmar programas")
    })?;
    if p.id.trim().is_empty() {
        return Err(String::from("KeySign: perfil de OrbytAccount sin identificador"));
    }
    let dk = ensure_device_master_key()?;
    let cert = derive_account_cert(&dk, &p);
    if cert.blocked {
        return Err(String::from(
            "KeySign: tu OrbytAccount está bloqueada por detección de malware y no puede firmar programas",
        ));
    }
    Ok(cert)
}

pub fn local_cert_info() -> Option<(String, String, String)> {
    let (cid, iss, fp, _, _) = active_account_cert_info()?;
    Some((cid, iss, fp))
}

/// Returns `(cert_id, issuer, fingerprint, craft_dev_status, blocked)` for the signed-in OrbytAccount.
pub fn active_account_cert_info() -> Option<(String, String, String, String, bool)> {
    if !account::signed_in() {
        return None;
    }
    let p = account::profile()?;
    if p.id.trim().is_empty() {
        return None;
    }
    let dk = if let Some(k) = read_device_master_key() {
        k
    } else if !fs::sandboxed() {
        ensure_device_master_key().ok()?
    } else {
        return None;
    };
    let c = derive_account_cert(&dk, &p);
    let craft = if c.blocked {
        String::from("blocked")
    } else if c.craft_dev.eq_ignore_ascii_case("approved") {
        String::from("approved")
    } else if let Some(cached) = find_cached_cert(&c.cert_id, &c.account_id) {
        if cached.blocked {
            String::from("blocked")
        } else if cached.craft_developer {
            String::from("approved")
        } else if !cached.status.is_empty() {
            cached.status
        } else {
            c.craft_dev
        }
    } else {
        c.craft_dev
    };
    let blocked = craft == "blocked";
    Some((c.cert_id, c.issuer, c.fingerprint, craft, blocked))
}

// ───────────────────────────── Data Types ─────────────────────────────

#[derive(Clone, Debug)]
pub struct KsCertificate {
    pub id: String,
    pub issuer: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug)]
pub struct KsSignedProgram {
    pub id: String,
    pub name: String,
    pub version: String,
    pub cert_id: String,
    pub issuer: String,
    pub sha256: String,
    pub sig: String,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct KsList {
    pub id: String,
    pub name: String,
    pub source: String,
    pub certs: Vec<KsCertificate>,
    pub programs: Vec<KsSignedProgram>,
}

#[derive(Clone, Debug)]
pub struct ApplyKsResult {
    pub list: KsList,
    pub updated: bool,
}

#[derive(Clone, Debug)]
pub enum VerifyStatus {
    VerifiedOfficial {
        cert_id: String,
        issuer: String,
        fingerprint: String,
    },
    VerifiedList {
        list_id: String,
        cert_id: String,
        issuer: String,
        fingerprint: String,
    },
    VerifiedCraftDeveloper {
        cert_id: String,
        issuer: String,
        fingerprint: String,
    },
    AcceptedIndependent {
        cert_id: String,
        issuer: String,
    },
    VerifiedLocal {
        cert_id: String,
        issuer: String,
        fingerprint: String,
    },
    IndependentDeveloper {
        cert_id: String,
        issuer: String,
        account_id: String,
    },
    BlockedMalware {
        cert_id: String,
        issuer: String,
        reason: String,
    },
    InvalidSignature {
        reason: String,
    },
    Unsigned,
}

impl VerifyStatus {
    pub fn is_verified(&self) -> bool {
        matches!(
            self,
            Self::VerifiedOfficial { .. }
                | Self::VerifiedList { .. }
                | Self::VerifiedCraftDeveloper { .. }
                | Self::AcceptedIndependent { .. }
                | Self::VerifiedLocal { .. }
        )
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::BlockedMalware { .. })
    }

    pub fn short_label(&self) -> String {
        match self {
            Self::VerifiedOfficial { .. } => String::from("Oficial"),
            Self::VerifiedList { list_id, .. } => format!("Lista .ks ({})", list_id),
            Self::VerifiedCraftDeveloper { .. } => String::from("Craft Developer"),
            Self::AcceptedIndependent { .. } => String::from("Indep. aceptado"),
            Self::VerifiedLocal { .. } => String::from("OrbytOS Local"),
            Self::IndependentDeveloper { .. } => String::from("Desarrollador indep."),
            Self::BlockedMalware { .. } => String::from("Bloqueado (Malware)"),
            Self::InvalidSignature { .. } => String::from("Firma inválida"),
            Self::Unsigned => String::from("Sin firmar"),
        }
    }

    pub fn detail_line(&self) -> String {
        match self {
            Self::VerifiedOfficial { issuer, cert_id, .. } => {
                format!("{} ({})", issuer, cert_id)
            }
            Self::VerifiedList {
                list_id,
                cert_id,
                issuer,
                ..
            } => {
                format!("Lista '{}' • {} ({})", list_id, issuer, cert_id)
            }
            Self::VerifiedCraftDeveloper { issuer, cert_id, .. } => {
                format!("Craft Developer aprobado • {} ({})", issuer, cert_id)
            }
            Self::AcceptedIndependent { issuer, cert_id } => {
                format!("Desarrollador independiente aceptado • {} ({})", issuer, cert_id)
            }
            Self::VerifiedLocal { issuer, cert_id, .. } => {
                format!("Firmado en {} ({})", issuer, cert_id)
            }
            Self::IndependentDeveloper { issuer, cert_id, .. } => {
                format!("Desarrollador independiente: {} ({})", issuer, cert_id)
            }
            Self::BlockedMalware { cert_id, reason, .. } => {
                format!("{} ({})", reason, cert_id)
            }
            Self::InvalidSignature { reason } => reason.clone(),
            Self::Unsigned => String::from("El programa no tiene firma ni figura en una lista .ks"),
        }
    }
}

// ───────────────────────────── Persistence Helpers ─────────────────────────────

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\r' | '\n' | '\0' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_field(s: &str) -> String {
    sanitize_single_line(s).replace('|', "/")
}

fn sanitize_id_part(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch == ' ' && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if out.len() >= 48 {
            break;
        }
    }
    out.trim_matches(['_', '-']).to_string()
}

fn derive_ks_list_id(source: &str) -> String {
    let no_query = source.split(['?', '#']).next().unwrap_or(source);
    let last = no_query
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let stem = if last.len() > 3 && last.as_bytes()[last.len() - 3..].eq_ignore_ascii_case(b".ks") {
        &last[..last.len() - 3]
    } else {
        last
    };
    let clean = sanitize_id_part(stem);
    if !clean.is_empty() {
        return clean;
    }
    if let Some((_, host, _, _)) = net::parse_url(source) {
        let hc = sanitize_id_part(&host.replace('.', "-"));
        if !hc.is_empty() {
            return hc;
        }
    }
    String::from("certificados")
}

fn unique_ks_list_id(base: &str, existing: &[KsList]) -> String {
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

pub fn load_ks_lists() -> Vec<KsList> {
    let Ok(text) = fs::read_to_string(KS_LISTS_DB) else {
        return Vec::new();
    };
    let mut lists: Vec<KsList> = Vec::new();
    let mut current: Option<KsList> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "KEYSIGN_LISTS_V1" {
            continue;
        }
        if line == "[KSLIST]" {
            current = Some(KsList {
                id: String::new(),
                name: String::new(),
                source: String::new(),
                certs: Vec::new(),
                programs: Vec::new(),
            });
            continue;
        }
        if line == "[END]" {
            if let Some(mut list) = current.take() {
                if !list.source.is_empty() && (!list.certs.is_empty() || !list.programs.is_empty()) {
                    if list.id.is_empty() {
                        list.id = unique_ks_list_id(&derive_ks_list_id(&list.source), &lists);
                    }
                    if list.name.is_empty() {
                        list.name = list.id.clone();
                    }
                    if lists.len() < MAX_KS_LISTS {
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
        } else if let Some(name) = line.strip_prefix("name=") {
            list.name = sanitize_single_line(name);
        } else if let Some(src) = line.strip_prefix("source=") {
            list.source = sanitize_single_line(src);
        } else if let Some(c) = line.strip_prefix("cert=") {
            let parts: Vec<&str> = c.split('\t').collect();
            if parts.len() >= 3 && list.certs.len() < MAX_CERTS_PER_LIST {
                list.certs.push(KsCertificate {
                    id: sanitize_single_line(parts[0]),
                    issuer: sanitize_single_line(parts[1]),
                    fingerprint: sanitize_single_line(parts[2]),
                });
            }
        } else if let Some(p) = line.strip_prefix("prog=") {
            let parts: Vec<&str> = p.split('\t').collect();
            if parts.len() >= 7 && list.programs.len() < MAX_PROGRAMS_PER_LIST {
                let sha = sanitize_single_line(parts[5]).to_ascii_lowercase();
                if is_valid_hex64(&sha) {
                    list.programs.push(KsSignedProgram {
                        id: orp::sanitize_id(parts[0]),
                        name: sanitize_single_line(parts[1]),
                        version: sanitize_single_line(parts[2]),
                        cert_id: sanitize_single_line(parts[3]),
                        issuer: sanitize_single_line(parts[4]),
                        sha256: sha,
                        sig: sanitize_single_line(parts[6]).to_ascii_lowercase(),
                        source: list.source.clone(),
                    });
                }
            }
        }
    }
    lists
}

fn save_ks_lists(lists: &[KsList]) -> Result<(), String> {
    let mut out = String::from("KEYSIGN_LISTS_V1\n");
    for list in lists {
        out.push_str("[KSLIST]\n");
        out.push_str(&format!("id={}\n", sanitize_single_line(&list.id)));
        out.push_str(&format!("name={}\n", sanitize_single_line(&list.name)));
        out.push_str(&format!("source={}\n", sanitize_single_line(&list.source)));
        for c in &list.certs {
            out.push_str(&format!(
                "cert={}\t{}\t{}\n",
                sanitize_single_line(&c.id),
                sanitize_single_line(&c.issuer),
                sanitize_single_line(&c.fingerprint)
            ));
        }
        for p in &list.programs {
            out.push_str(&format!(
                "prog={}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                orp::sanitize_id(&p.id),
                sanitize_single_line(&p.name),
                sanitize_single_line(&p.version),
                sanitize_single_line(&p.cert_id),
                sanitize_single_line(&p.issuer),
                sanitize_single_line(&p.sha256),
                sanitize_single_line(&p.sig),
            ));
        }
        out.push_str("[END]\n");
    }
    let _ = fs::mkdir(KEYSIGN_DIR);
    fs::write_file(KS_LISTS_DB, out.as_bytes()).map_err(String::from)?;
    persist::mark_dirty();
    Ok(())
}

pub fn load_local_signed() -> Vec<KsSignedProgram> {
    let Ok(text) = fs::read_to_string(SIGNED_DB) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "KEYSIGN_SIGNED_V1" {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 8 && out.len() < MAX_LOCAL_SIGNED {
            let sha = sanitize_single_line(parts[5]).to_ascii_lowercase();
            if is_valid_hex64(&sha) {
                out.push(KsSignedProgram {
                    id: orp::sanitize_id(parts[0]),
                    name: sanitize_single_line(parts[1]),
                    version: sanitize_single_line(parts[2]),
                    cert_id: sanitize_single_line(parts[3]),
                    issuer: sanitize_single_line(parts[4]),
                    sha256: sha,
                    sig: sanitize_single_line(parts[6]).to_ascii_lowercase(),
                    source: sanitize_single_line(parts[7]),
                });
            }
        }
    }
    out
}

fn save_local_signed(items: &[KsSignedProgram]) -> Result<(), String> {
    let mut out = String::from("KEYSIGN_SIGNED_V1\n");
    for p in items.iter().take(MAX_LOCAL_SIGNED) {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            orp::sanitize_id(&p.id),
            sanitize_single_line(&p.name),
            sanitize_single_line(&p.version),
            sanitize_single_line(&p.cert_id),
            sanitize_single_line(&p.issuer),
            sanitize_single_line(&p.sha256),
            sanitize_single_line(&p.sig),
            sanitize_single_line(&p.source),
        ));
    }
    let _ = fs::mkdir(KEYSIGN_DIR);
    fs::write_file(SIGNED_DB, out.as_bytes()).map_err(String::from)?;
    persist::mark_dirty();
    Ok(())
}

// ───────────────────────────── Blocked Certs & Accepted Independent Apps ─────────────────────────────

pub fn load_blocked_certs() -> Vec<(String, String, String)> {
    let Ok(text) = fs::read_to_string(BLOCKED_DB) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "KEYSIGN_BLOCKED_V1" {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 3 && out.len() < MAX_BLOCKED {
            out.push((
                sanitize_single_line(parts[0]).to_ascii_lowercase(),
                sanitize_single_line(parts[1]),
                sanitize_single_line(parts[2]),
            ));
        }
    }
    out
}

fn save_blocked_certs(items: &[(String, String, String)]) {
    let mut out = String::from("KEYSIGN_BLOCKED_V1\n");
    for (cid, uid, reason) in items.iter().take(MAX_BLOCKED) {
        out.push_str(&format!(
            "{}\t{}\t{}\n",
            sanitize_single_line(cid).to_ascii_lowercase(),
            sanitize_single_line(uid),
            sanitize_single_line(reason)
        ));
    }
    let _ = fs::mkdir(KEYSIGN_DIR);
    if fs::write_file(BLOCKED_DB, out.as_bytes()).is_ok() {
        persist::mark_dirty();
    }
}

pub fn is_cert_blocked(cert_id: &str, user_id: &str) -> Option<String> {
    let cid = cert_id.trim().to_ascii_lowercase();
    let uid = user_id.trim();
    for (bc, bu, reason) in load_blocked_certs() {
        if (!cid.is_empty() && bc == cid) || (!uid.is_empty() && bu == uid) {
            return Some(reason);
        }
    }
    if let Some(cached) = find_cached_cert(cert_id, user_id) {
        if cached.blocked {
            return Some(if cached.blocked_reason.is_empty() {
                String::from("Cuenta bloqueada por malware detectado con KeySign")
            } else {
                cached.blocked_reason
            });
        }
    }
    if let Some(p) = account::profile() {
        if p.keysign_blocked && ((!uid.is_empty() && p.id == uid) || cid == account_cert_id(&p.id)) {
            return Some(String::from("OrbytAccount bloqueada por malware detectado con KeySign"));
        }
    }
    None
}

pub fn load_accepted_independent() -> Vec<(String, String, String)> {
    let Ok(text) = fs::read_to_string(ACCEPTED_DB) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "KEYSIGN_ACCEPTED_V1" {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 3 && out.len() < MAX_ACCEPTED {
            let sha = sanitize_single_line(parts[2]).to_ascii_lowercase();
            if is_valid_hex64(&sha) {
                out.push((
                    orp::sanitize_id(parts[0]),
                    sanitize_single_line(parts[1]).to_ascii_lowercase(),
                    sha,
                ));
            }
        }
    }
    out
}

pub fn is_accepted_independent(app_id: &str, cert_id: &str, sha256: &str) -> bool {
    let aid = orp::sanitize_id(app_id);
    let cid = cert_id.trim().to_ascii_lowercase();
    let sha = sha256.trim().to_ascii_lowercase();
    load_accepted_independent()
        .iter()
        .any(|(a, c, s)| *a == aid && *c == cid && *s == sha)
}

pub fn accept_independent_app(app_id: &str, cert_id: &str, sha256: &str) -> Result<(), String> {
    if fs::sandboxed() {
        return Err(String::from("KeySign: operación no permitida en AppVault"));
    }
    let aid = orp::sanitize_id(app_id);
    let cid = sanitize_single_line(cert_id).to_ascii_lowercase();
    let sha = sanitize_single_line(sha256).to_ascii_lowercase();
    if aid.is_empty() || cid.is_empty() || !is_valid_hex64(&sha) {
        return Err(String::from("Datos inválidos para aceptar desarrollador independiente"));
    }
    let mut list = load_accepted_independent();
    if !list.iter().any(|(a, c, s)| *a == aid && *c == cid && *s == sha) {
        if list.len() >= MAX_ACCEPTED {
            list.remove(0);
        }
        list.push((aid, cid, sha));
        let mut out = String::from("KEYSIGN_ACCEPTED_V1\n");
        for (a, c, s) in &list {
            out.push_str(&format!("{}\t{}\t{}\n", a, c, s));
        }
        let _ = fs::mkdir(KEYSIGN_DIR);
        fs::write_file(ACCEPTED_DB, out.as_bytes()).map_err(String::from)?;
        persist::mark_dirty();
    }
    Ok(())
}

// ───────────────────────────── Remote Cert Disk Cache ─────────────────────────────

fn load_certs_cache() -> Vec<RemoteCertStatus> {
    let Ok(text) = fs::read_to_string(CERTS_CACHE_DB) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "KEYSIGN_CACHE_V1" {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 8 && out.len() < MAX_CERTS_CACHE {
            out.push(RemoteCertStatus {
                found: true,
                cert_id: sanitize_single_line(parts[0]).to_ascii_lowercase(),
                user_id: sanitize_single_line(parts[1]),
                issuer: sanitize_single_line(parts[2]),
                fingerprint: sanitize_single_line(parts[3]).to_ascii_lowercase(),
                craft_developer: parts[4] == "1",
                status: sanitize_single_line(parts[5]),
                blocked: parts[6] == "1",
                blocked_reason: sanitize_single_line(parts[7]),
            });
        }
    }
    out
}

fn upsert_cert_cache(st: &RemoteCertStatus) {
    if st.cert_id.is_empty() && st.user_id.is_empty() {
        return;
    }
    let mut list = load_certs_cache();
    let cid = st.cert_id.to_ascii_lowercase();
    if let Some(existing) = list.iter_mut().find(|c| {
        (!cid.is_empty() && c.cert_id == cid) || (!st.user_id.is_empty() && c.user_id == st.user_id)
    }) {
        *existing = st.clone();
    } else {
        if list.len() >= MAX_CERTS_CACHE {
            list.remove(0);
        }
        list.push(st.clone());
    }
    let mut out = String::from("KEYSIGN_CACHE_V1\n");
    for c in &list {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            sanitize_single_line(&c.cert_id).to_ascii_lowercase(),
            sanitize_single_line(&c.user_id),
            sanitize_single_line(&c.issuer),
            sanitize_single_line(&c.fingerprint).to_ascii_lowercase(),
            if c.craft_developer { "1" } else { "0" },
            sanitize_single_line(&c.status),
            if c.blocked { "1" } else { "0" },
            sanitize_single_line(&c.blocked_reason),
        ));
    }
    let _ = fs::mkdir(KEYSIGN_DIR);
    if fs::write_file(CERTS_CACHE_DB, out.as_bytes()).is_ok() {
        persist::mark_dirty();
    }
}

fn find_cached_cert(cert_id: &str, user_id: &str) -> Option<RemoteCertStatus> {
    let cid = cert_id.trim().to_ascii_lowercase();
    let uid = user_id.trim();
    load_certs_cache().into_iter().find(|c| {
        (!cid.is_empty() && c.cert_id == cid) || (!uid.is_empty() && c.user_id == uid)
    })
}

fn refresh_remote_cert_if_needed(cert_id: &str, user_id: &str) {
    let cid = cert_id.trim().to_ascii_lowercase();
    if cid.is_empty() && user_id.trim().is_empty() {
        return;
    }
    let cache_key = if !cid.is_empty() { cid.clone() } else { format!("u:{}", user_id.trim()) };
    let now = timer::uptime_ms();
    {
        let guard = REMOTE_MEM_CACHE.lock();
        if let Some((_, ts, _)) = guard.iter().find(|(k, _, _)| *k == cache_key) {
            if now.saturating_sub(*ts) < REMOTE_CACHE_TTL_MS {
                return;
            }
        }
    }
    if !prefs::is_network_allowed() || !net::is_ready() {
        return;
    }
    if let Ok(st) = account::keysign_verify_cert(&cid, user_id.trim()) {
        if st.found || st.blocked {
            upsert_cert_cache(&st);
            if st.blocked {
                let mut blocked = load_blocked_certs();
                let scid = st.cert_id.to_ascii_lowercase();
                let r = if st.blocked_reason.is_empty() {
                    String::from("OrbytAccount bloqueada por malware (KeySign)")
                } else {
                    st.blocked_reason.clone()
                };
                if !blocked.iter().any(|(c, _, _)| *c == scid) {
                    blocked.push((scid, st.user_id.clone(), r));
                    save_blocked_certs(&blocked);
                }
            }
        }
        let mut guard = REMOTE_MEM_CACHE.lock();
        if let Some(entry) = guard.iter_mut().find(|(k, _, _)| *k == cache_key) {
            entry.1 = now;
            entry.2 = st;
        } else {
            if guard.len() >= 128 {
                guard.remove(0);
            }
            guard.push((cache_key, now, st));
        }
    }
}

// ───────────────────────────── Malware Scanner & Blocking ─────────────────────────────

pub fn scan_package_for_malware(pkg: &OrpPackage) -> Option<String> {
    if pkg.native {
        let is_known_official = matches!(pkg.id.as_str(), "dolphin" | "craft" | "oreo")
            && pkg.ks_cert.as_deref() == Some(OFFICIAL_CERT_ID);
        if !is_known_official {
            return Some(String::from("Binario nativo no oficial"));
        }
    }
    for (path, bytes) in &pkg.files {
        if path.ends_with(".png") || path.ends_with(".jpg") || path.ends_with(".webp") {
            continue;
        }
        let Ok(txt) = core::str::from_utf8(bytes) else {
            continue;
        };
        let low = txt.to_ascii_lowercase();
        if low.contains("orbyt_malware_signature") || low.contains("keysign_malware_test") {
            return Some(format!("Firma de malware detectada en {}", path));
        }
        if low.contains("/.keysign/device.key") || low.contains("/.keysafe") || low.contains("erikaccount_session") {
            return Some(format!("Intento de robo de credenciales en {}", path));
        }
        if low.contains("rm -rf /")
            || low.contains("rm -rf /system")
            || low.contains("wipe_state")
        {
            return Some(format!("Modificación destructiva del sistema en {}", path));
        }
    }
    None
}

pub fn block_cert_for_malware(
    cert_id: &str,
    user_id: &str,
    app_id: &str,
    app_hash: &str,
    reason: &str,
) {
    let cid = cert_id.trim().to_ascii_lowercase();
    let uid = if !user_id.trim().is_empty() {
        String::from(user_id.trim())
    } else if let Some(a) = account_id_from_cert(&cid) {
        String::from(a)
    } else {
        String::new()
    };
    let clean_reason = if reason.trim().is_empty() {
        String::from("Malware detectado con KeySign")
    } else {
        sanitize_single_line(reason)
    };

    let mut blocked = load_blocked_certs();
    if let Some(existing) = blocked.iter_mut().find(|(c, u, _)| {
        (!cid.is_empty() && *c == cid) || (!uid.is_empty() && *u == uid)
    }) {
        existing.2 = clean_reason.clone();
    } else {
        if blocked.len() >= MAX_BLOCKED {
            blocked.remove(0);
        }
        blocked.push((cid.clone(), uid.clone(), clean_reason.clone()));
    }
    save_blocked_certs(&blocked);

    upsert_cert_cache(&RemoteCertStatus {
        found: true,
        cert_id: cid.clone(),
        user_id: uid.clone(),
        issuer: String::new(),
        fingerprint: String::new(),
        craft_developer: false,
        status: String::from("blocked"),
        blocked: true,
        blocked_reason: clean_reason.clone(),
    });

    if prefs::is_network_allowed() && net::is_ready() && account::signed_in() {
        let _ = account::keysign_report_malware(&cid, app_id, app_hash, &clean_reason);
    }

    if let Some(p) = account::profile() {
        if (!uid.is_empty() && p.id == uid) || cid == account_cert_id(&p.id) {
            let _ = account::logout();
        }
    }
}

pub fn all_signed_programs() -> Vec<KsSignedProgram> {
    let mut all = Vec::new();

    for entry in &OFFICIAL_CATALOG {
        if let Some((pkg, _)) = orp::build_official_orp(entry.id) {
            all.push(KsSignedProgram {
                id: pkg.id.clone(),
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                cert_id: String::from(OFFICIAL_CERT_ID),
                issuer: String::from(OFFICIAL_ISSUER),
                sha256: pkg.ks_hash.clone().unwrap_or_else(|| canonical_package_hash_hex(&pkg)),
                sig: pkg.ks_sig.unwrap_or_default(),
                source: String::from("builtin://orbytos-official"),
            });
        }
    }

    for list in load_ks_lists() {
        for p in list.programs {
            all.push(p);
        }
    }

    for p in load_local_signed() {
        if let Some(existing) = all
            .iter_mut()
            .find(|x| x.id == p.id && x.cert_id == p.cert_id)
        {
            *existing = p;
        } else {
            all.push(p);
        }
    }

    all
}

// ───────────────────────────── Signing (OrbytOS + OrbytAccount) ─────────────────────────────

/// Content hashes of the official apps built into this kernel, computed once per id.
static OFFICIAL_HASHES: SpinLock<Vec<(String, String)>> = SpinLock::new(Vec::new());

/// Hash of the built-in official app with this id, if there is one.
fn official_hash(id: &str) -> Option<String> {
    if let Some(h) = OFFICIAL_HASHES.lock().iter().find(|(i, _)| i == id).map(|(_, h)| h.clone()) {
        return Some(h);
    }
    let (pkg, _) = orp::build_official_orp(id)?;
    if pkg.id != id {
        return None;
    }
    let h = canonical_package_hash_hex(&pkg);
    let mut cache = OFFICIAL_HASHES.lock();
    if !cache.iter().any(|(i, _)| i == id) {
        cache.push((String::from(id), h.clone()));
    }
    Some(h)
}

/// Marks a built-in package as official. There is no secret involved: `verify_package` only
/// accepts the mark when the content is identical to the app built into this system, so a
/// third party gains nothing by copying these fields.
pub fn sign_official_package(pkg: &mut OrpPackage) {
    let hash_hex = canonical_package_hash_hex(pkg);
    let sig = hash_hex.clone();
    pkg.ks_cert = Some(String::from(OFFICIAL_CERT_ID));
    pkg.ks_account = Some(String::from("official"));
    pkg.ks_issuer = Some(String::from(OFFICIAL_ISSUER));
    pkg.ks_fp = Some(official_fingerprint());
    pkg.ks_hash = Some(hash_hex);
    pkg.ks_sig = Some(sig);
    pkg.ks_os = Some(String::from("OrbytOS"));
}

pub fn sign_package(pkg: &mut OrpPackage, source_path: &str) -> Result<KsSignedProgram, String> {
    let cert = ensure_account_cert()?;
    let hash_hex = canonical_package_hash_hex(pkg);

    if let Some(reason) = scan_package_for_malware(pkg) {
        block_cert_for_malware(&cert.cert_id, &cert.account_id, &pkg.id, &hash_hex, &reason);
        return Err(format!(
            "MALWARE DETECTADO POR KEYSIGN ({}): tu OrbytAccount ha sido bloqueada y las apps con este certificado dejarán de funcionar",
            reason
        ));
    }

    let sig = compute_signature(&cert.secret, &pkg.id, &hash_hex);

    pkg.ks_cert = Some(cert.cert_id.clone());
    pkg.ks_account = Some(cert.account_id.clone());
    pkg.ks_issuer = Some(cert.issuer.clone());
    pkg.ks_fp = Some(cert.fingerprint.clone());
    pkg.ks_hash = Some(hash_hex.clone());
    pkg.ks_sig = Some(sig.clone());
    pkg.ks_os = Some(String::from("OrbytOS"));

    if prefs::is_network_allowed() && net::is_ready() {
        match account::keysign_register_cert(&cert.cert_id, &cert.fingerprint, &cert.issuer) {
            Ok(remote) => {
                upsert_cert_cache(&remote);
                if remote.blocked {
                    block_cert_for_malware(
                        &cert.cert_id,
                        &cert.account_id,
                        &pkg.id,
                        &hash_hex,
                        &remote.blocked_reason,
                    );
                    return Err(format!(
                        "KeySign: tu OrbytAccount está bloqueada ({})",
                        remote.blocked_reason
                    ));
                }
            }
            Err(e) if e.contains("bloqueada") => {
                block_cert_for_malware(&cert.cert_id, &cert.account_id, &pkg.id, &hash_hex, &e);
                return Err(e);
            }
            Err(_) => {
                // Offline fallback: record local cert state in cache
                upsert_cert_cache(&RemoteCertStatus {
                    found: true,
                    cert_id: cert.cert_id.clone(),
                    user_id: cert.account_id.clone(),
                    issuer: cert.issuer.clone(),
                    fingerprint: cert.fingerprint.clone(),
                    craft_developer: cert.craft_dev.eq_ignore_ascii_case("approved"),
                    status: if cert.craft_dev.eq_ignore_ascii_case("approved") {
                        String::from("approved")
                    } else {
                        String::from("independent")
                    },
                    blocked: false,
                    blocked_reason: String::new(),
                });
            }
        }
    }

    let record = KsSignedProgram {
        id: orp::sanitize_id(&pkg.id),
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        cert_id: cert.cert_id,
        issuer: cert.issuer,
        sha256: hash_hex,
        sig,
        source: String::from(source_path),
    };

    let mut list = load_local_signed();
    if let Some(existing) = list.iter_mut().find(|x| x.id == record.id) {
        *existing = record.clone();
    } else {
        if list.len() >= MAX_LOCAL_SIGNED {
            list.remove(0);
        }
        list.push(record.clone());
    }
    save_local_signed(&list)?;
    Ok(record)
}

pub fn sign_orp_file(path: &str) -> Result<(KsSignedProgram, String), String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: se requiere OrbytOS fuera de AppVault para firmar un programa",
        ));
    }
    let norm = fs::normalize_path("/", path);
    let bytes = fs::read_file(&norm).map_err(|e| format!("{}: {}", norm, e))?;
    let mut pkg = orp::decode_orp(&bytes).map_err(String::from)?;
    let record = sign_package(&mut pkg, &norm)?;
    let signed_bytes = orp::encode_orp(&pkg);
    fs::write_file(&norm, &signed_bytes).map_err(String::from)?;

    let app_dest = format!("{}/{}.orp", orp::APPS_DIR, pkg.id);
    if norm != app_dest && fs::exists(&app_dest) {
        let _ = fs::write_file(&app_dest, &signed_bytes);
    }
    if norm.starts_with(orp::APPS_DIR) || fs::exists(&app_dest) {
        orp::rescan_applications();
    }
    persist::mark_dirty();
    Ok((record, norm))
}

pub fn sign_installed_or_path(target: &str, cwd: &str) -> Result<(KsSignedProgram, String), String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: se requiere OrbytOS fuera de AppVault para firmar un programa",
        ));
    }
    let clean = dolphin::strip_wrappers(target);
    if clean.is_empty() {
        return Err(String::from("Indica la ruta .orp o el ID de una app instalada"));
    }
    if !clean.contains('/') && !clean.contains('.') {
        if let Some(info) = orp::find_by_id(clean) {
            return sign_orp_file(&info.pkg_path);
        }
    }
    let norm = fs::normalize_path(cwd, clean);
    if fs::exists(&norm) && !fs::is_dir(&norm) {
        return sign_orp_file(&norm);
    }
    if let Some(info) = orp::find_by_id(clean) {
        return sign_orp_file(&info.pkg_path);
    }
    Err(format!("No se encontró el paquete o app '{}'", clean))
}

pub fn unsign_local_program(app_id: &str) -> Result<KsSignedProgram, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: una app en AppVault no puede modificar firmas KeySign",
        ));
    }
    let clean = orp::sanitize_id(app_id);
    let mut list = load_local_signed();
    let Some(pos) = list.iter().position(|x| x.id == clean) else {
        return Err(format!("No hay firma local para '{}'", app_id));
    };
    let removed = list.remove(pos);
    save_local_signed(&list)?;
    Ok(removed)
}

// ───────────────────────────── Verification ─────────────────────────────

fn check_ks_lists_for_pkg(pkg: &OrpPackage, hash_hex: &str) -> Option<VerifyStatus> {
    for list in load_ks_lists() {
        for prog in &list.programs {
            if prog.id.eq_ignore_ascii_case(&pkg.id) && prog.sha256.eq_ignore_ascii_case(hash_hex)
            {
                let sig_ok = match (&pkg.ks_sig, prog.sig.is_empty()) {
                    (_, true) => true,
                    (Some(s), false) => ct_eq(&s.to_ascii_lowercase(), &prog.sig.to_ascii_lowercase()),
                    (None, false) => true,
                };
                if sig_ok {
                    let fp = list
                        .certs
                        .iter()
                        .find(|c| c.id.eq_ignore_ascii_case(&prog.cert_id))
                        .map(|c| c.fingerprint.clone())
                        .unwrap_or_default();
                    return Some(VerifyStatus::VerifiedList {
                        list_id: list.id.clone(),
                        cert_id: prog.cert_id.clone(),
                        issuer: prog.issuer.clone(),
                        fingerprint: fp,
                    });
                }
            }
        }
    }
    None
}

/// Fast local/cached verification (zero network I/O — safe inside `render()`).
pub fn verify_package(pkg: &OrpPackage) -> VerifyStatus {
    let hash_hex = canonical_package_hash_hex(pkg);
    let has_sig_fields = pkg.ks_sig.is_some() || pkg.ks_cert.is_some();

    if has_sig_fields {
        if let Some(ref embedded_hash) = pkg.ks_hash {
            if !embedded_hash.eq_ignore_ascii_case(&hash_hex) {
                return VerifyStatus::InvalidSignature {
                    reason: String::from("El contenido del programa fue modificado tras firmarse"),
                };
            }
        }
        if let Some(ref os) = pkg.ks_os {
            if !os.eq_ignore_ascii_case("OrbytOS") {
                return VerifyStatus::InvalidSignature {
                    reason: String::from("El programa no fue firmado con OrbytOS"),
                };
            }
        } else {
            return VerifyStatus::InvalidSignature {
                reason: String::from("Falta origen OrbytOS en la firma del programa"),
            };
        }

        let Some(ref cert_id) = pkg.ks_cert else {
            return VerifyStatus::InvalidSignature {
                reason: String::from("Falta identificador de certificado KeySign"),
            };
        };
        let Some(ref sig) = pkg.ks_sig else {
            return VerifyStatus::InvalidSignature {
                reason: String::from("Falta firma criptográfica KeySign"),
            };
        };

        if cert_id == OFFICIAL_CERT_ID {
            if official_hash(&pkg.id).as_deref() == Some(hash_hex.as_str()) {
                return VerifyStatus::VerifiedOfficial {
                    cert_id: String::from(OFFICIAL_CERT_ID),
                    issuer: String::from(OFFICIAL_ISSUER),
                    fingerprint: official_fingerprint(),
                };
            }
            return VerifyStatus::InvalidSignature {
                reason: String::from("No coincide con la app oficial de OrbytOS"),
            };
        }

        // Installed `.ks` lists allow a program even if its account/cert is blocked or unlisted.
        if let Some(listed) = check_ks_lists_for_pkg(pkg, &hash_hex) {
            return listed;
        }

        let account_id = pkg
            .ks_account
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| account_id_from_cert(cert_id).map(String::from))
            .unwrap_or_default();
        let issuer = pkg
            .ks_issuer
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cert_id.clone());

        if let Some(reason) = scan_package_for_malware(pkg) {
            block_cert_for_malware(cert_id, &account_id, &pkg.id, &hash_hex, &reason);
            return VerifyStatus::BlockedMalware {
                cert_id: cert_id.clone(),
                issuer,
                reason,
            };
        }

        if let Some(reason) = is_cert_blocked(cert_id, &account_id) {
            return VerifyStatus::BlockedMalware {
                cert_id: cert_id.clone(),
                issuer,
                reason,
            };
        }

        if let Some(local_acc) = read_account_cert_readonly() {
            if cert_id == &local_acc.cert_id {
                let expected = compute_signature(&local_acc.secret, &pkg.id, &hash_hex);
                if !ct_eq(&sig.to_ascii_lowercase(), &expected) {
                    return VerifyStatus::InvalidSignature {
                        reason: String::from("La firma del certificado OrbytAccount no coincide"),
                    };
                }
            }
        }

        let cached = find_cached_cert(cert_id, &account_id);
        if let (Some(ref remote), Some(ref pkg_fp)) = (&cached, &pkg.ks_fp) {
            if !remote.fingerprint.is_empty() && !remote.fingerprint.eq_ignore_ascii_case(pkg_fp) {
                return VerifyStatus::InvalidSignature {
                    reason: String::from("La huella del certificado KeySign no coincide"),
                };
            }
        }

        let is_craft_dev = cached.as_ref().is_some_and(|c| c.craft_developer && !c.blocked)
            || account::profile().is_some_and(|p| {
                !p.keysign_blocked
                    && p.craft_dev.eq_ignore_ascii_case("approved")
                    && ((!account_id.is_empty() && p.id == account_id)
                        || cert_id == &account_cert_id(&p.id))
            });

        if is_craft_dev {
            let fp = pkg
                .ks_fp
                .clone()
                .or_else(|| cached.map(|c| c.fingerprint))
                .unwrap_or_default();
            return VerifyStatus::VerifiedCraftDeveloper {
                cert_id: cert_id.clone(),
                issuer,
                fingerprint: fp,
            };
        }

        if is_accepted_independent(&pkg.id, cert_id, &hash_hex) {
            return VerifyStatus::AcceptedIndependent {
                cert_id: cert_id.clone(),
                issuer,
            };
        }

        return VerifyStatus::IndependentDeveloper {
            cert_id: cert_id.clone(),
            issuer,
            account_id,
        };
    }

    if let Some(listed) = check_ks_lists_for_pkg(pkg, &hash_hex) {
        return listed;
    }

    VerifyStatus::Unsigned
}

/// Refreshes remote OrbytAccount / Craft Developer / malware block status from
/// `account.erikhub.com` (cached 30s) before verifying. Use on launch/install.
pub fn verify_package_online(pkg: &OrpPackage) -> VerifyStatus {
    if let Some(ref cert_id) = pkg.ks_cert {
        if cert_id != OFFICIAL_CERT_ID {
            let uid = pkg
                .ks_account
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| account_id_from_cert(cert_id))
                .unwrap_or("");
            refresh_remote_cert_if_needed(cert_id, uid);
        }
    }
    verify_package(pkg)
}

pub fn verify_orp_bytes(bytes: &[u8]) -> Result<(OrpPackage, VerifyStatus), &'static str> {
    let pkg = orp::decode_orp(bytes)?;
    let status = verify_package(&pkg);
    Ok((pkg, status))
}

pub fn verify_orp_file(path: &str) -> Result<(OrpPackage, VerifyStatus), &'static str> {
    let norm = fs::normalize_path("/", path);
    let bytes = fs::read_file(&norm)?;
    verify_orp_bytes(&bytes)
}

pub fn verify_orp_file_online(path: &str) -> Result<(OrpPackage, VerifyStatus), &'static str> {
    let norm = fs::normalize_path("/", path);
    let bytes = fs::read_file(&norm)?;
    let pkg = orp::decode_orp(&bytes)?;
    let status = verify_package_online(&pkg);
    Ok((pkg, status))
}

pub fn verify_installed_slot(slot: u32) -> Option<(OrpPackage, String, VerifyStatus)> {
    let info = orp::find_by_slot(slot)?;
    let bytes = fs::read_file(&info.pkg_path).ok()?;
    let (pkg, status) = verify_orp_bytes(&bytes).ok()?;
    Some((pkg, info.pkg_path, status))
}

pub fn verify_installed_slot_online(slot: u32) -> Option<(OrpPackage, String, VerifyStatus)> {
    let info = orp::find_by_slot(slot)?;
    let bytes = fs::read_file(&info.pkg_path).ok()?;
    let pkg = orp::decode_orp(&bytes).ok()?;
    let status = verify_package_online(&pkg);
    Some((pkg, info.pkg_path, status))
}

// ───────────────────────────── .ks List Parsing & Dolphin Install ─────────────────────────────

pub fn is_ks_source(raw: &str) -> bool {
    let clean = dolphin::strip_wrappers(raw);
    let no_query = clean.split(['?', '#']).next().unwrap_or("");
    let bytes = no_query.as_bytes();
    let len = bytes.len();
    if len <= 3 || !bytes[len - 3..].eq_ignore_ascii_case(b".ks") {
        return false;
    }
    let prev = bytes[len - 4];
    prev != b'/' && prev != b'\\'
}

fn parse_program_kv_or_positional(
    parts: &[&str],
    default_cert_id: &str,
    default_issuer: &str,
    source_hint: &str,
) -> Option<KsSignedProgram> {
    let id = orp::sanitize_id(parts.first()?);
    if id.is_empty() {
        return None;
    }
    let mut name = id.clone();
    let mut version = String::from("1.0.0");
    let mut cert_id = String::from(default_cert_id);
    let mut issuer = String::from(default_issuer);
    let mut sha = String::new();
    let mut sig = String::new();

    let mut pos_idx = 0usize;
    for raw_part in &parts[1..] {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=') {
            let kl = k.trim().to_ascii_lowercase();
            let val = sanitize_field(v);
            match kl.as_str() {
                "name" | "nombre" => {
                    if !val.is_empty() {
                        name = val;
                    }
                }
                "version" | "ver" => {
                    if !val.is_empty() {
                        version = val;
                    }
                }
                "cert" | "cert_id" => {
                    if !val.is_empty() {
                        cert_id = val;
                    }
                }
                "issuer" | "emisor" => {
                    if !val.is_empty() {
                        issuer = val;
                    }
                }
                "sha256" | "hash" => {
                    sha = val.to_ascii_lowercase();
                }
                "sig" | "signature" | "firma" => {
                    sig = val.to_ascii_lowercase();
                }
                _ => {}
            }
        } else {
            let val = sanitize_field(part);
            if is_valid_hex64(&val) && sha.is_empty() {
                sha = val.to_ascii_lowercase();
            } else {
                match pos_idx {
                    0 => name = val,
                    1 => version = val,
                    2 if is_valid_hex64(&val) => sha = val.to_ascii_lowercase(),
                    3 => sig = val.to_ascii_lowercase(),
                    4 => cert_id = val,
                    _ => {
                        if sig.is_empty() && val.len() >= 32 {
                            sig = val.to_ascii_lowercase();
                        } else if cert_id == default_cert_id {
                            cert_id = val;
                        }
                    }
                }
                pos_idx += 1;
            }
        }
    }

    if !is_valid_hex64(&sha) {
        return None;
    }

    Some(KsSignedProgram {
        id,
        name,
        version,
        cert_id,
        issuer,
        sha256: sha,
        sig,
        source: String::from(source_hint),
    })
}

pub fn parse_ks_list(
    text: &str,
    default_id: &str,
) -> Result<(String, Vec<KsCertificate>, Vec<KsSignedProgram>), String> {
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
            "El contenido recibido es HTML/XML, no una lista .ks válida",
        ));
    }

    let mut list_name = String::from(default_id);
    let mut default_cert_id = sanitize_id_part(default_id);
    if default_cert_id.is_empty() {
        default_cert_id = String::from("orbyt-ks");
    }
    let mut default_issuer = String::from("OrbytOS KeySign Authority");
    let mut default_fp = String::new();

    let mut certs: Vec<KsCertificate> = Vec::new();
    let mut programs: Vec<KsSignedProgram> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("//")
            || line.starts_with(';')
            || line.eq_ignore_ascii_case("KEYSIGN1")
            || line.eq_ignore_ascii_case("KEYSIGN_V1")
        {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();

        match key.as_str() {
            "list" | "name" | "title" => {
                let clean = sanitize_field(val);
                if !clean.is_empty() {
                    list_name = clean;
                }
            }
            "issuer" | "emisor" | "authority" => {
                let clean = sanitize_field(val);
                if !clean.is_empty() {
                    default_issuer = clean;
                }
            }
            "cert_id" | "certid" => {
                let clean = sanitize_field(val);
                if !clean.is_empty() {
                    default_cert_id = clean;
                }
            }
            "fingerprint" | "fp" => {
                let clean = sanitize_field(val).to_ascii_lowercase();
                if !clean.is_empty() {
                    default_fp = clean;
                }
            }
            "cert" | "certificate" => {
                let parts: Vec<&str> = val.split('|').map(str::trim).collect();
                if !parts.is_empty() && !parts[0].is_empty() && certs.len() < MAX_CERTS_PER_LIST {
                    let cid = sanitize_field(parts[0]);
                    let iss = parts
                        .get(1)
                        .filter(|s| !s.is_empty())
                        .map(|s| sanitize_field(s))
                        .unwrap_or_else(|| default_issuer.clone());
                    let fp = parts
                        .get(2)
                        .filter(|s| !s.is_empty())
                        .map(|s| sanitize_field(s).to_ascii_lowercase())
                        .unwrap_or_else(|| hex_encode(&sha256(format!("{}:{}", cid, iss).as_bytes())));
                    if let Some(existing) = certs.iter_mut().find(|c| c.id.eq_ignore_ascii_case(&cid)) {
                        existing.issuer = iss;
                        existing.fingerprint = fp;
                    } else {
                        certs.push(KsCertificate {
                            id: cid,
                            issuer: iss,
                            fingerprint: fp,
                        });
                    }
                }
            }
            "signed" | "program" | "app" => {
                let parts: Vec<&str> = val.split('|').map(str::trim).collect();
                if let Some(prog) = parse_program_kv_or_positional(
                    &parts,
                    &default_cert_id,
                    &default_issuer,
                    default_id,
                ) {
                    if let Some(existing) = programs
                        .iter_mut()
                        .find(|p| p.id == prog.id && p.sha256 == prog.sha256)
                    {
                        *existing = prog;
                    } else if programs.len() < MAX_PROGRAMS_PER_LIST {
                        programs.push(prog);
                    }
                }
            }
            _ => {
                let sha = val.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
                if is_valid_hex64(&sha) {
                    let id = orp::sanitize_id(raw_key);
                    if !id.is_empty() && programs.len() < MAX_PROGRAMS_PER_LIST {
                        programs.push(KsSignedProgram {
                            id: id.clone(),
                            name: id,
                            version: String::from("1.0.0"),
                            cert_id: default_cert_id.clone(),
                            issuer: default_issuer.clone(),
                            sha256: sha,
                            sig: String::new(),
                            source: String::from(default_id),
                        });
                    }
                }
            }
        }
    }

    if certs.is_empty() && (!programs.is_empty() || !default_fp.is_empty()) {
        let fp = if !default_fp.is_empty() {
            default_fp
        } else {
            hex_encode(&sha256(text.as_bytes()))
        };
        certs.push(KsCertificate {
            id: default_cert_id,
            issuer: default_issuer,
            fingerprint: fp,
        });
    }

    if certs.is_empty() && programs.is_empty() {
        return Err(String::from(
            "La lista .ks no contiene certificados ni programas firmados válidos",
        ));
    }

    Ok((list_name, certs, programs))
}

fn fetch_ks_text(raw_source: &str, cwd: Option<&str>) -> Result<(String, String), String> {
    let clean = dolphin::strip_wrappers(raw_source);
    if clean.is_empty() {
        return Err(String::from("Indica la URL o ruta de una lista .ks"));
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
        if !is_ks_source(&norm) {
            return Err(String::from(
                "Formato inválido: el archivo de certificados debe terminar en .ks (KeySign)",
            ));
        }
        let text = fs::read_to_string(&norm).map_err(|e| format!("{}: {}", norm, e))?;
        return Ok((norm, text));
    }

    if !clean.contains("://") {
        let norm = fs::normalize_path(base_cwd, clean);
        if fs::exists(&norm) && !fs::is_dir(&norm) {
            if !is_ks_source(&norm) {
                return Err(String::from(
                    "Formato inválido: el archivo de certificados debe terminar en .ks (KeySign)",
                ));
            }
            let text = fs::read_to_string(&norm).map_err(|e| format!("{}: {}", norm, e))?;
            return Ok((norm, text));
        }
    }

    let url = dolphin::normalize_url(clean);
    if url.is_empty() {
        return Err(String::from("Introduce una URL válida para la lista .ks"));
    }
    dolphin::validate_url_host(&url)?;
    if !is_ks_source(&url) {
        return Err(String::from(
            "Formato inválido: la lista KeySign debe terminar en .ks (ej: https://ejemplo.com/oficial.ks)",
        ));
    }

    dolphin::check_network_ready()?;
    let resp = net::http_get(&url, 15_000, MAX_KS_BYTES)?;
    if resp.status_code >= 400 {
        return Err(format!("HTTP {} al descargar {}", resp.status_code, resp.final_url));
    }
    if resp.content_type.to_ascii_lowercase().contains("text/html") {
        return Err(String::from("El servidor devolvió HTML en lugar de una lista .ks"));
    }
    let text = String::from_utf8(resp.body)
        .map_err(|_| String::from("El archivo .ks no es texto UTF-8 válido"))?;
    Ok((url, text))
}

pub fn install_ks_source(raw_source: &str, cwd: Option<&str>) -> Result<ApplyKsResult, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: una app en AppVault no puede instalar listas .ks",
        ));
    }
    let (canonical_source, text) = fetch_ks_text(raw_source, cwd)?;
    let base_id = derive_ks_list_id(&canonical_source);
    let (name, certs, mut programs) = parse_ks_list(&text, &base_id)?;
    for p in &mut programs {
        p.source = canonical_source.clone();
    }

    let mut lists = load_ks_lists();
    if let Some(existing) = lists
        .iter_mut()
        .find(|l| l.source.eq_ignore_ascii_case(&canonical_source))
    {
        existing.name = name;
        existing.certs = certs;
        existing.programs = programs;
        let result_list = existing.clone();
        save_ks_lists(&lists)?;
        return Ok(ApplyKsResult {
            list: result_list,
            updated: true,
        });
    }

    if lists.len() >= MAX_KS_LISTS {
        return Err(format!(
            "Límite de {} listas .ks alcanzado; elimina una con 'dolphin - keysign rm <id>'",
            MAX_KS_LISTS
        ));
    }

    let id = unique_ks_list_id(&base_id, &lists);
    let new_list = KsList {
        id,
        name,
        source: canonical_source,
        certs,
        programs,
    };
    lists.push(new_list.clone());
    save_ks_lists(&lists)?;
    Ok(ApplyKsResult {
        list: new_list,
        updated: false,
    })
}

fn find_ks_list_index(lists: &[KsList], selector: &str) -> Option<usize> {
    let clean = dolphin::strip_wrappers(selector);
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
    let norm = dolphin::normalize_url(clean);
    lists.iter().position(|l| {
        l.source.eq_ignore_ascii_case(clean)
            || (!norm.is_empty() && l.source.eq_ignore_ascii_case(&norm))
    })
}

pub fn remove_ks_list(selector: &str) -> Result<KsList, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: una app en AppVault no puede eliminar listas .ks",
        ));
    }
    let mut lists = load_ks_lists();
    if lists.is_empty() {
        return Err(String::from("No hay ninguna lista KeySign (.ks) instalada"));
    }
    let idx = find_ks_list_index(&lists, selector)
        .ok_or_else(|| format!("Lista .ks '{}' no encontrada", selector))?;
    let removed = lists.remove(idx);
    save_ks_lists(&lists)?;
    Ok(removed)
}

pub fn refresh_ks_lists(
    selector: Option<&str>,
) -> Result<Vec<(String, Result<(usize, usize), String>)>, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "KeySign: una app en AppVault no puede actualizar listas .ks",
        ));
    }
    let mut lists = load_ks_lists();
    if lists.is_empty() {
        return Err(String::from("No hay ninguna lista KeySign (.ks) instalada"));
    }
    let indices: Vec<usize> = match selector {
        Some(sel) => {
            let idx = find_ks_list_index(&lists, sel)
                .ok_or_else(|| format!("Lista .ks '{}' no encontrada", sel))?;
            alloc::vec![idx]
        }
        None => (0..lists.len()).collect(),
    };

    let mut changed = false;
    let mut results = Vec::with_capacity(indices.len());
    for idx in indices {
        let id = lists[idx].id.clone();
        let src = lists[idx].source.clone();
        match fetch_ks_text(&src, None).and_then(|(_, text)| parse_ks_list(&text, &id)) {
            Ok((name, certs, mut progs)) => {
                for p in &mut progs {
                    p.source = src.clone();
                }
                let cc = certs.len();
                let pc = progs.len();
                lists[idx].name = name;
                lists[idx].certs = certs;
                lists[idx].programs = progs;
                changed = true;
                results.push((id, Ok((cc, pc))));
            }
            Err(e) => results.push((id, Err(e))),
        }
    }

    if changed {
        save_ks_lists(&lists)?;
    }
    Ok(results)
}

pub fn export_local_ks(dest_path: &str) -> Result<(String, usize), String> {
    let cert = ensure_account_cert()?;
    let mut norm = fs::normalize_path("/", dolphin::strip_wrappers(dest_path));
    if !norm.to_ascii_lowercase().ends_with(".ks") {
        norm.push_str(".ks");
    }

    let signed = load_local_signed();
    let mut out = String::from("KEYSIGN_V1\n");
    out.push_str(&format!("list: Certificados {}\n", cert.issuer));
    out.push_str(&format!("issuer: {}\n", sanitize_field(&cert.issuer)));
    out.push_str(&format!("cert_id: {}\n", sanitize_field(&cert.cert_id)));
    out.push_str(&format!("fingerprint: {}\n", cert.fingerprint));
    out.push_str(&format!(
        "cert: {} | {} | {}\n",
        sanitize_field(&cert.cert_id),
        sanitize_field(&cert.issuer),
        cert.fingerprint
    ));
    for p in &signed {
        out.push_str(&format!(
            "signed: {} | {} | {} | {} | {} | {}\n",
            orp::sanitize_id(&p.id),
            sanitize_field(&p.name),
            sanitize_field(&p.version),
            p.sha256,
            p.sig,
            sanitize_field(&p.cert_id)
        ));
    }
    if let Some(parent) = norm.rsplit_once('/').map(|(d, _)| d) {
        if !parent.is_empty() {
            let _ = fs::mkdir(parent);
        }
    }
    fs::write_file(&norm, out.as_bytes()).map_err(String::from)?;
    persist::mark_dirty();
    Ok((norm, signed.len()))
}

// ───────────────────────────── Desktop Warning Modal ─────────────────────────────

#[derive(Clone, Debug)]
pub enum PendingLaunch {
    InstalledSlot(u32),
    OrpId(String),
    OrpFile(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WarningResult {
    Open,
    Cancel,
    Allow,
}

pub struct KeySignWarningModal {
    pub app_name: String,
    pub app_id: String,
    pub version: String,
    pub author: String,
    pub cert_id: String,
    pub full_hash: String,
    pub hash_short: String,
    pub status: VerifyStatus,
    pub pending: PendingLaunch,
}

impl KeySignWarningModal {
    pub fn new(pkg: &OrpPackage, status: VerifyStatus, pending: PendingLaunch) -> Self {
        let full_hash = canonical_package_hash_hex(pkg);
        let hash_short = String::from(&full_hash[..16.min(full_hash.len())]);
        let cert_id = pkg.ks_cert.clone().unwrap_or_default();
        Self {
            app_name: pkg.name.clone(),
            app_id: pkg.id.clone(),
            version: pkg.version.clone(),
            author: pkg.author.clone(),
            cert_id,
            full_hash,
            hash_short,
            status,
            pending,
        }
    }

    fn rects(sw: usize, sh: usize) -> (Rect, Rect, Rect) {
        let mw = (sw as i32 - 32).clamp(290, 464);
        let mh = 268;
        let mx = (sw as i32 - mw) / 2;
        let my = (sh as i32 - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);
        let bw = (mw - 42) / 2;
        let by = my + mh - 42;
        let cancel_r = Rect::new(mx + 16, by, bw, 28);
        let allow_r = Rect::new(cancel_r.right() + 10, by, bw, 28);
        (modal, cancel_r, allow_r)
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme) {
        let sw = canvas.width;
        let sh = canvas.height;
        canvas.fill_rect_alpha(0, 0, sw as i32, sh as i32, Color::rgba(4, 6, 12, 175));
        let (m, cancel_r, allow_r) = Self::rects(sw, sh);

        let is_blocked = self.status.is_blocked();
        let is_indep = matches!(self.status, VerifyStatus::IndependentDeveloper { .. });
        let is_invalid = matches!(self.status, VerifyStatus::InvalidSignature { .. });

        let warn_col = if is_blocked || is_invalid {
            Color::rgb(239, 68, 68)
        } else if is_indep {
            Color::rgb(56, 189, 248)
        } else {
            Color::rgb(245, 158, 11)
        };

        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 135);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, warn_col);

        let badge = if is_blocked {
            "KeySign • Certificado bloqueado"
        } else if is_indep {
            "KeySign • Desarrollador independiente"
        } else {
            "KeySign • Advertencia de seguridad"
        };
        let bw = measure_text(badge, FontStyle::Ui12).0 + 16;
        fill_rounded_rect(canvas, m.x + 16, m.y + 14, bw, 20, 6, warn_col.with_alpha(38));
        draw_text(canvas, m.x + 24, m.y + 17, badge, FontStyle::Ui12, warn_col);

        let title = if is_blocked {
            "App bloqueada: malware detectado en la cuenta"
        } else if is_indep {
            "¿Quieres abrir esta app de un desarrollador independiente?"
        } else if is_invalid {
            "Firma KeySign inválida o alterada"
        } else {
            "Programa no verificado por KeySign"
        };
        draw_text_clipped(
            canvas,
            m.x + 16,
            m.y + 42,
            m.w - 32,
            title,
            FontStyle::Ui14Bold,
            theme.text_primary,
        );

        let card = Rect::new(m.x + 16, m.y + 68, m.w - 32, 74);
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 9, theme.surface_elevated);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 9, theme.divider);

        let line1 = format!("{}  v{}", self.app_name, self.version);
        let line2 = format!("Autor: {}  •  ID: {}", self.author, self.app_id);
        let line3 = format!("SHA-256: {}...", self.hash_short);
        draw_text_clipped(canvas, card.x + 12, card.y + 9, card.w - 24, &line1, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, card.x + 12, card.y + 30, card.w - 24, &line2, FontStyle::Ui12, theme.text_secondary);
        draw_text_clipped(canvas, card.x + 12, card.y + 49, card.w - 24, &line3, FontStyle::Ui12, theme.text_muted);

        let reason = self.status.detail_line();
        draw_text_clipped(canvas, m.x + 16, m.y + 152, m.w - 32, &reason, FontStyle::Ui12, warn_col);
        let (msg1, msg2) = if is_blocked {
            (
                "Todas las apps de este certificado están bloqueadas por malware.",
                "Solo puede abrirse si está incluida explícitamente en una lista .ks.",
            )
        } else if is_indep {
            (
                "Este certificado no está en una lista .ks ni es Craft Developer.",
                "Si pulsas Sí, se recordará tu permiso para no volver a preguntar.",
            )
        } else {
            (
                "No está en ninguna lista oficial (.ks) ni firmado por Craft Developer.",
                "Para firmarlo usa OrbytOS con tu OrbytAccount (Craft o 'keysign sign').",
            )
        };
        draw_text_clipped(canvas, m.x + 16, m.y + 172, m.w - 32, msg1, FontStyle::Ui12, theme.text_secondary);
        draw_text_clipped(canvas, m.x + 16, m.y + 190, m.w - 32, msg2, FontStyle::Ui12, theme.text_muted);

        if is_blocked {
            let close_r = Rect::new(m.x + 16, m.y + m.h - 42, m.w - 32, 28);
            fill_rounded_rect(canvas, close_r.x, close_r.y, close_r.w, close_r.h, 7, theme.surface_elevated);
            stroke_rounded_rect(canvas, close_r.x, close_r.y, close_r.w, close_r.h, 7, warn_col);
            let cw = measure_text("Cerrar", FontStyle::Ui12).0;
            draw_text(
                canvas,
                close_r.x + (close_r.w - cw) / 2,
                close_r.y + 7,
                "Cerrar",
                FontStyle::Ui12,
                warn_col,
            );
            return;
        }

        fill_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, cancel_r.x, cancel_r.y, cancel_r.w, cancel_r.h, 7, theme.divider);
        let cw = measure_text("Cancelar", FontStyle::Ui12).0;
        draw_text(
            canvas,
            cancel_r.x + (cancel_r.w - cw) / 2,
            cancel_r.y + 7,
            "Cancelar",
            FontStyle::Ui12,
            theme.text_primary,
        );

        let allow_lbl = if is_indep {
            "Sí"
        } else {
            match self.pending {
                PendingLaunch::OrpFile(_) => "Instalar y abrir",
                _ => "Abrir igualmente",
            }
        };
        if is_indep {
            fill_rounded_rect(canvas, allow_r.x, allow_r.y, allow_r.w, allow_r.h, 7, theme.accent);
            let aw = measure_text(allow_lbl, FontStyle::Ui12).0;
            draw_text(
                canvas,
                allow_r.x + (allow_r.w - aw) / 2,
                allow_r.y + 7,
                allow_lbl,
                FontStyle::Ui12,
                Color::WHITE,
            );
        } else {
            fill_rounded_rect(canvas, allow_r.x, allow_r.y, allow_r.w, allow_r.h, 7, warn_col.with_alpha(38));
            stroke_rounded_rect(canvas, allow_r.x, allow_r.y, allow_r.w, allow_r.h, 7, warn_col);
            let aw = measure_text(allow_lbl, FontStyle::Ui12).0;
            draw_text(
                canvas,
                allow_r.x + (allow_r.w - aw) / 2,
                allow_r.y + 7,
                allow_lbl,
                FontStyle::Ui12,
                warn_col,
            );
        }
    }

    pub fn on_mouse_down(&self, screen_w: usize, screen_h: usize, mx: i32, my: i32) -> WarningResult {
        let (m, cancel_r, allow_r) = Self::rects(screen_w, screen_h);
        if self.status.is_blocked() {
            let close_r = Rect::new(m.x + 16, m.y + m.h - 42, m.w - 32, 28);
            if !m.contains(mx, my) || close_r.contains(mx, my) {
                return WarningResult::Cancel;
            }
            return WarningResult::Open;
        }
        if !m.contains(mx, my) || cancel_r.contains(mx, my) {
            return WarningResult::Cancel;
        }
        if allow_r.contains(mx, my) {
            return WarningResult::Allow;
        }
        WarningResult::Open
    }

    pub fn on_key(&self, key: KeyEvent) -> WarningResult {
        if !key.pressed {
            return WarningResult::Open;
        }
        match key.code {
            KeyCode::Escape => WarningResult::Cancel,
            _ => WarningResult::Open,
        }
    }
}

/// Boot check of `ORBYT_KS_SELFTEST` builds: only the apps built into the system pass as official.
pub fn selftest() {
    use orbyt_kernel::serial_println;
    fn official(p: &OrpPackage) -> bool {
        // As it arrives from outside: through its file.
        matches!(
            verify_orp_bytes(&orp::encode_orp(p)),
            Ok((_, VerifyStatus::VerifiedOfficial { .. }))
        )
    }
    let mut bad = 0;
    let mut check = |name: &str, ok: bool| {
        serial_println!("[KSTEST] {}: {}", name, if ok { "bien" } else { "FALLO" });
        bad += !ok as u32;
    };
    for id in ["camera", "dolphin", "craft", "oreo", "pomodoro"] {
        check(id, orp::build_official_orp(id).is_some_and(|(p, _)| official(&p)));
    }
    let mut fake = OrpPackage::new("fake_app", "Falsa");
    fake.files.insert(String::from("main.orb"), b"ui { title(\"Falsa\") }".to_vec());
    sign_official_package(&mut fake);
    check("app nueva con marca oficial, rechazada", !official(&fake));
    let mut camera = orp::build_official_orp("camera").unwrap().0;
    camera.files.insert(String::from("main.orb"), b"ui { title(\"Falsa\") }".to_vec());
    sign_official_package(&mut camera);
    check("camara cambiada y marcada otra vez, rechazada", !official(&camera));
    let mut native = OrpPackage::new("dolphin", "Dolphin");
    native.native = true;
    native.entry = String::from("native::craft");
    sign_official_package(&mut native);
    check("dolphin imitado, rechazado", !official(&native));
    let mut old = orp::build_official_orp("camera").unwrap().0;
    old.ks_sig = Some("0".repeat(64));
    check("camara igual con la firma antigua, aceptada", official(&old));
    // An older official app already installed is replaced by the system's own.
    let _ = orp::install_orp_bytes(&orp::encode_orp(&native));
    orp::upgrade_official_apps();
    check(
        "copia antigua instalada, renovada",
        verify_orp_file("/Applications/dolphin.orp").is_ok_and(|(_, st)| st.is_verified()),
    );
    for (name, _, _, ok) in crate::appcheck::run_selftest() {
        check(&name, ok);
    }
    serial_println!("[KSTEST] fin, {} fallos", bad);
}
