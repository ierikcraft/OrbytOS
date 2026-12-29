//! CoreVault — full-disk encryption (AES-256-GCM + PBKDF2-HMAC-SHA256) for OrbytOS.
//!
//! Protects the entire persisted user filesystem (`OrbytFS`) and system preferences
//! (`PREF1`) with a 256-bit Master Volume Key (VMK) wrapped in two independent keyslots:
//! 1. Keyslot 1 (Password): derived from the user's OrbytOS password via PBKDF2-HMAC-SHA256.
//! 2. Keyslot 2 (Recovery Key `corevaultkey`): 160-bit random key formatted as
//!    `XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX`, also usable for encrypted cloud backup in
//!    OrbytAccount (`CVKEY-v1`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::memory::SpinLock;
use crate::net::aes_gcm::AesGcm;
use crate::net::tls::Sha256;
use crate::random;

pub const PASS_PBKDF2_ITERS: u32 = 60_000;
pub const REC_PBKDF2_ITERS: u32 = 10_000;
pub const ACCOUNT_PBKDF2_ITERS: u32 = 100_000;

const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

const PAYLOAD_AAD_PREFIX: &[u8] = b"ORBYT-CV1";
const PASS_KEYSLOT_AAD: &[u8] = b"CV1-PASS";
const REC_KEYSLOT_AAD: &[u8] = b"CV1-REC";

#[derive(Clone)]
pub struct VaultHeader {
    pub vault_id: [u8; 16],
    pub payload_nonce: [u8; 12],
    pub pass_iters: u32,
    pub pass_salt: [u8; 16],
    pub pass_nonce: [u8; 12],
    pub pass_wrapped_vmk: [u8; 48],
    pub rec_iters: u32,
    pub rec_salt: [u8; 16],
    pub rec_nonce: [u8; 12],
    pub rec_wrapped_vmk: [u8; 48],
    pub has_account_backup: bool,
    pub hint_user: String,
    pub hint_computer: String,
}

impl VaultHeader {
    pub fn vault_id_hex(&self) -> String {
        hex_encode(&self.vault_id)
    }

    pub fn encode_into(&self, rec: &mut [u8; 512]) {
        rec[22] = 1 | if self.has_account_backup { 2 } else { 0 };
        rec[40..56].copy_from_slice(&self.vault_id);
        rec[56..68].copy_from_slice(&self.payload_nonce);
        rec[68..72].copy_from_slice(&self.pass_iters.to_le_bytes());
        rec[72..88].copy_from_slice(&self.pass_salt);
        rec[88..100].copy_from_slice(&self.pass_nonce);
        rec[100..148].copy_from_slice(&self.pass_wrapped_vmk);
        rec[148..152].copy_from_slice(&self.rec_iters.to_le_bytes());
        rec[152..168].copy_from_slice(&self.rec_salt);
        rec[168..180].copy_from_slice(&self.rec_nonce);
        rec[180..228].copy_from_slice(&self.rec_wrapped_vmk);

        let u = truncate_utf8(&self.hint_user, 32);
        rec[228] = u.len() as u8;
        rec[229..229 + u.len()].copy_from_slice(u);

        let c = truncate_utf8(&self.hint_computer, 32);
        rec[261] = c.len() as u8;
        rec[262..262 + c.len()].copy_from_slice(c);
    }

    pub fn decode_from(rec: &[u8]) -> Option<Self> {
        if rec.len() < 512 || (rec[22] & 1) == 0 {
            return None;
        }
        let pass_iters = u32::from_le_bytes(rec[68..72].try_into().ok()?);
        let rec_iters = u32::from_le_bytes(rec[148..152].try_into().ok()?);
        if pass_iters == 0 || rec_iters == 0 {
            return None;
        }
        let u_len = (rec[228] as usize).min(32);
        let c_len = (rec[261] as usize).min(32);
        let hint_user = String::from(core::str::from_utf8(&rec[229..229 + u_len]).unwrap_or(""));
        let hint_computer = String::from(core::str::from_utf8(&rec[262..262 + c_len]).unwrap_or(""));

        Some(Self {
            vault_id: rec[40..56].try_into().ok()?,
            payload_nonce: rec[56..68].try_into().ok()?,
            pass_iters,
            pass_salt: rec[72..88].try_into().ok()?,
            pass_nonce: rec[88..100].try_into().ok()?,
            pass_wrapped_vmk: rec[100..148].try_into().ok()?,
            rec_iters,
            rec_salt: rec[152..168].try_into().ok()?,
            rec_nonce: rec[168..180].try_into().ok()?,
            rec_wrapped_vmk: rec[180..228].try_into().ok()?,
            has_account_backup: (rec[22] & 2) != 0,
            hint_user,
            hint_computer,
        })
    }
}

struct ActiveVault {
    vmk: [u8; 32],
    header: VaultHeader,
    recovery_key: String,
}

impl Drop for ActiveVault {
    fn drop(&mut self) {
        zero_bytes(&mut self.vmk);
    }
}

static ACTIVE_VAULT: SpinLock<Option<ActiveVault>> = SpinLock::new(None);

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &[u8] {
    let b = s.as_bytes();
    if b.len() <= max_bytes {
        return b;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &b[..end]
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let clean = s.trim();
    if clean.is_empty() || clean.len() % 2 != 0 {
        return None;
    }
    let bytes = clean.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// PBKDF2-HMAC-SHA256 (RFC 2898) for a 32-byte derived key.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let iters = iterations.max(1);
    let mut k_pad = [0u8; 64];
    if password.len() > 64 {
        let hk = Sha256::digest(password);
        k_pad[..32].copy_from_slice(&hk);
    } else {
        k_pad[..password.len()].copy_from_slice(password);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }

    let mut ipad_base = Sha256::new();
    ipad_base.update(&ipad);
    let mut opad_base = Sha256::new();
    opad_base.update(&opad);

    // U_1 = PRF(password, salt || INT_32_BE(1))
    let mut h1 = ipad_base.clone();
    h1.update(salt);
    h1.update(&1u32.to_be_bytes());
    let inner1 = h1.finalize();
    let mut o1 = opad_base.clone();
    o1.update(&inner1);
    let mut u = o1.finalize();
    let mut dk = u;

    for _ in 1..iters {
        let mut hi = ipad_base.clone();
        hi.update(&u);
        let inner = hi.finalize();
        let mut ho = opad_base.clone();
        ho.update(&inner);
        u = ho.finalize();
        for j in 0..32 {
            dk[j] ^= u[j];
        }
    }

    zero_bytes(&mut k_pad);
    zero_bytes(&mut ipad);
    zero_bytes(&mut opad);
    zero_bytes(&mut u);
    dk
}

/// Generates a 160-bit recovery key formatted as `XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX`.
pub fn generate_recovery_key() -> String {
    let mut raw = [0u8; 20];
    random::fill(&mut raw);
    let mut out = String::with_capacity(39);
    for idx in 0..32 {
        if idx > 0 && idx % 4 == 0 {
            out.push('-');
        }
        let bit_pos = idx * 5;
        let byte_idx = bit_pos / 8;
        let bit_off = bit_pos % 8;
        let val = if bit_off <= 3 {
            (raw[byte_idx] >> (3 - bit_off)) & 0x1F
        } else {
            let hi = (raw[byte_idx] << (bit_off - 3)) & 0x1F;
            let lo = raw[byte_idx + 1] >> (11 - bit_off);
            hi | lo
        };
        out.push(ALPHABET[val as usize] as char);
    }
    zero_bytes(&mut raw);
    out
}

/// Normalizes a user-typed recovery key into canonical `XXXX-XXXX-...` form, or `None` if invalid.
pub fn normalize_recovery_key(input: &str) -> Option<String> {
    let mut chars = [0u8; 32];
    let mut count = 0usize;
    for b in input.bytes() {
        if b == b'-' || b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
            continue;
        }
        let up = b.to_ascii_uppercase();
        if !ALPHABET.contains(&up) || count >= 32 {
            return None;
        }
        chars[count] = up;
        count += 1;
    }
    if count != 32 {
        return None;
    }
    let mut out = String::with_capacity(39);
    for i in 0..32 {
        if i > 0 && i % 4 == 0 {
            out.push('-');
        }
        out.push(chars[i] as char);
    }
    Some(out)
}

/// Short non-secret display identifier for a recovery key (`XXXX-XXXX`).
pub fn key_fingerprint(recovery_key: &str) -> String {
    let canonical = normalize_recovery_key(recovery_key).unwrap_or_else(|| String::from(recovery_key));
    let mut h = Sha256::new();
    h.update(b"CVKEY-FP:");
    h.update(canonical.as_bytes());
    let d = h.finalize();
    format!("{:02X}{:02X}-{:02X}{:02X}", d[0], d[1], d[2], d[3])
}

fn wrap_vmk(vmk: &[u8; 32], secret: &[u8], iters: u32, aad: &[u8]) -> ([u8; 16], [u8; 12], [u8; 48]) {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    random::fill(&mut salt);
    random::fill(&mut nonce);

    let mut kek = pbkdf2_hmac_sha256(secret, &salt, iters);
    let wrapped_vec = AesGcm::new(&kek).seal(&nonce, aad, vmk);
    zero_bytes(&mut kek);

    let mut wrapped = [0u8; 48];
    wrapped.copy_from_slice(&wrapped_vec);
    (salt, nonce, wrapped)
}

fn unwrap_vmk(
    secret: &[u8],
    salt: &[u8; 16],
    iters: u32,
    nonce: &[u8; 12],
    aad: &[u8],
    wrapped: &[u8; 48],
) -> Option<[u8; 32]> {
    let mut kek = pbkdf2_hmac_sha256(secret, salt, iters);
    let pt = AesGcm::new(&kek).open(nonce, aad, wrapped)?;
    zero_bytes(&mut kek);
    if pt.len() != 32 {
        return None;
    }
    let mut vmk = [0u8; 32];
    vmk.copy_from_slice(&pt);
    Some(vmk)
}

fn build_payload_aad(seq: u64, slot: u8, setup_done: bool) -> [u8; 19] {
    let mut aad = [0u8; 19];
    aad[..9].copy_from_slice(PAYLOAD_AAD_PREFIX);
    aad[9..17].copy_from_slice(&seq.to_le_bytes());
    aad[17] = slot;
    aad[18] = setup_done as u8;
    aad
}

/// Bumped whenever the vault's keys, hints or flags change (so the next save rewrites the
/// header even if no file changed).
static GENERATION: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn generation() -> u64 {
    GENERATION.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn is_enabled() -> bool {
    ACTIVE_VAULT.lock().is_some()
}

pub fn vault_id_hex() -> Option<String> {
    ACTIVE_VAULT.lock().as_ref().map(|v| v.header.vault_id_hex())
}

pub fn has_account_backup() -> bool {
    ACTIVE_VAULT.lock().as_ref().is_some_and(|v| v.header.has_account_backup)
}

pub fn set_account_backup(backed_up: bool) {
    if let Some(v) = ACTIVE_VAULT.lock().as_mut() {
        if v.header.has_account_backup != backed_up {
            v.header.has_account_backup = backed_up;
            GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub fn set_hints(user: &str, computer: &str) {
    if let Some(v) = ACTIVE_VAULT.lock().as_mut() {
        if v.header.hint_user != user.trim() || v.header.hint_computer != computer.trim() {
            v.header.hint_user = String::from(user.trim());
            v.header.hint_computer = String::from(computer.trim());
            GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub fn recovery_key() -> Option<String> {
    ACTIVE_VAULT
        .lock()
        .as_ref()
        .map(|v| v.recovery_key.clone())
        .filter(|k| !k.is_empty())
}

pub fn set_recovery_key_cached(key: &str) {
    if let Some(v) = ACTIVE_VAULT.lock().as_mut() {
        if let Some(norm) = normalize_recovery_key(key) {
            v.recovery_key = norm;
        }
    }
}

/// Enables CoreVault for this system, generating a fresh 256-bit VMK and recovery key.
pub fn enable(password: &str, user_hint: &str, computer_hint: &str) -> Result<String, &'static str> {
    GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if password.len() < 3 {
        return Err("Configura una contraseña de al menos 3 caracteres para activar CoreVault");
    }

    let mut vmk = [0u8; 32];
    let mut vault_id = [0u8; 16];
    random::fill(&mut vmk);
    random::fill(&mut vault_id);

    let recovery = generate_recovery_key();
    let (pass_salt, pass_nonce, pass_wrapped_vmk) =
        wrap_vmk(&vmk, password.as_bytes(), PASS_PBKDF2_ITERS, PASS_KEYSLOT_AAD);
    let (rec_salt, rec_nonce, rec_wrapped_vmk) =
        wrap_vmk(&vmk, recovery.as_bytes(), REC_PBKDF2_ITERS, REC_KEYSLOT_AAD);

    let header = VaultHeader {
        vault_id,
        payload_nonce: [0u8; 12],
        pass_iters: PASS_PBKDF2_ITERS,
        pass_salt,
        pass_nonce,
        pass_wrapped_vmk,
        rec_iters: REC_PBKDF2_ITERS,
        rec_salt,
        rec_nonce,
        rec_wrapped_vmk,
        has_account_backup: false,
        hint_user: String::from(user_hint.trim()),
        hint_computer: String::from(computer_hint.trim()),
    };

    *ACTIVE_VAULT.lock() = Some(ActiveVault {
        vmk,
        header,
        recovery_key: recovery.clone(),
    });
    zero_bytes(&mut vmk);
    Ok(recovery)
}

/// Disables CoreVault and wipes the active VMK from memory.
pub fn disable() {
    GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    *ACTIVE_VAULT.lock() = None;
}

/// Re-wraps the active VMK under a new user password (when the OS password changes).
pub fn rewrap_password(new_password: &str) -> Result<(), &'static str> {
    GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if new_password.len() < 3 {
        return Err("Mínimo 3 caracteres");
    }
    let mut guard = ACTIVE_VAULT.lock();
    let Some(v) = guard.as_mut() else {
        return Ok(());
    };
    let (pass_salt, pass_nonce, pass_wrapped_vmk) =
        wrap_vmk(&v.vmk, new_password.as_bytes(), PASS_PBKDF2_ITERS, PASS_KEYSLOT_AAD);
    v.header.pass_iters = PASS_PBKDF2_ITERS;
    v.header.pass_salt = pass_salt;
    v.header.pass_nonce = pass_nonce;
    v.header.pass_wrapped_vmk = pass_wrapped_vmk;
    Ok(())
}

/// Rotates Keyslot 2 with a newly generated recovery key and clears the cloud backup flag.
pub fn regenerate_recovery_key() -> Result<String, &'static str> {
    GENERATION.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let mut guard = ACTIVE_VAULT.lock();
    let Some(v) = guard.as_mut() else {
        return Err("CoreVault no está activado");
    };
    let recovery = generate_recovery_key();
    let (rec_salt, rec_nonce, rec_wrapped_vmk) =
        wrap_vmk(&v.vmk, recovery.as_bytes(), REC_PBKDF2_ITERS, REC_KEYSLOT_AAD);
    v.header.rec_iters = REC_PBKDF2_ITERS;
    v.header.rec_salt = rec_salt;
    v.header.rec_nonce = rec_nonce;
    v.header.rec_wrapped_vmk = rec_wrapped_vmk;
    v.header.has_account_backup = false;
    v.recovery_key = recovery.clone();
    Ok(recovery)
}

/// Encrypts a persistence payload with the active VMK and a fresh random nonce.
pub fn seal_payload(seq: u64, slot: u8, setup_done: bool, plaintext: &[u8]) -> Option<(VaultHeader, Vec<u8>)> {
    let mut guard = ACTIVE_VAULT.lock();
    let v = guard.as_mut()?;
    let mut nonce = [0u8; 12];
    random::fill(&mut nonce);
    let aad = build_payload_aad(seq, slot, setup_done);
    let ct = AesGcm::new(&v.vmk).seal(&nonce, &aad, plaintext);
    v.header.payload_nonce = nonce;
    Some((v.header.clone(), ct))
}

/// [`seal_payload`] without a second copy: `payload` is encrypted where it is. Returns
/// `Err(payload)` untouched when no vault is active.
pub fn seal_payload_owned(seq: u64, slot: u8, setup_done: bool, mut payload: Vec<u8>) -> Result<(VaultHeader, Vec<u8>), Vec<u8>> {
    let mut guard = ACTIVE_VAULT.lock();
    let Some(v) = guard.as_mut() else { return Err(payload) };
    let mut nonce = [0u8; 12];
    random::fill(&mut nonce);
    let aad = build_payload_aad(seq, slot, setup_done);
    AesGcm::new(&v.vmk).seal_in_place(&nonce, &aad, &mut payload);
    v.header.payload_nonce = nonce;
    Ok((v.header.clone(), payload))
}

/// Encrypts a payload by parts, with the same result as [`seal_payload_owned`], for when
/// there is no memory for all of it at once.
pub struct PartSealer {
    gcm: AesGcm,
    nonce: [u8; 12],
    aad_len: usize,
    acc: u128,
    len: usize,
    header: VaultHeader,
}

/// `None` if CoreVault is off.
pub fn seal_by_parts(seq: u64, slot: u8, setup_done: bool) -> Option<PartSealer> {
    let mut guard = ACTIVE_VAULT.lock();
    let v = guard.as_mut()?;
    let mut nonce = [0u8; 12];
    random::fill(&mut nonce);
    let aad = build_payload_aad(seq, slot, setup_done);
    let gcm = AesGcm::new(&v.vmk);
    v.header.payload_nonce = nonce;
    let acc = gcm.part_start(&aad);
    Some(PartSealer { gcm, nonce, aad_len: aad.len(), acc, len: 0, header: v.header.clone() })
}

impl PartSealer {
    /// Encrypts the next part. All but the last must be a multiple of 16 bytes.
    pub fn part(&mut self, buf: &mut [u8]) {
        self.acc = self.gcm.seal_part(&self.nonce, self.acc, self.len, buf);
        self.len += buf.len();
    }

    /// The tag that goes after the last part, and the header to open it.
    pub fn finish(self) -> ([u8; 16], VaultHeader) {
        (self.gcm.part_tag(&self.nonce, self.acc, self.aad_len, self.len), self.header)
    }
}

fn decrypt_with_vmk(
    header: &VaultHeader,
    seq: u64,
    slot: u8,
    setup_done: bool,
    data: &mut Vec<u8>,
    vmk: [u8; 32],
    recovery_key: String,
) -> bool {
    let aad = build_payload_aad(seq, slot, setup_done);
    if !AesGcm::new(&vmk).open_in_place(&header.payload_nonce, &aad, data) {
        return false;
    }
    *ACTIVE_VAULT.lock() = Some(ActiveVault {
        vmk,
        header: header.clone(),
        recovery_key,
    });
    true
}

/// Opens another payload of the vault just unlocked (what changed since the first one); its
/// header, the newer one, takes the place of the first's.
pub fn open_more(header: &VaultHeader, seq: u64, slot: u8, setup_done: bool, data: &mut Vec<u8>) -> bool {
    let mut guard = ACTIVE_VAULT.lock();
    let Some(v) = guard.as_mut() else { return false };
    let aad = build_payload_aad(seq, slot, setup_done);
    if !AesGcm::new(&v.vmk).open_in_place(&header.payload_nonce, &aad, data) {
        return false;
    }
    v.header = header.clone();
    true
}

/// Unlocks an encrypted disk state using the user's OrbytOS password. `data` is decrypted
/// where it is (there may be no memory for a second copy) and stays as it was if this fails.
pub fn unlock_with_password(
    header: &VaultHeader,
    seq: u64,
    slot: u8,
    setup_done: bool,
    data: &mut Vec<u8>,
    password: &str,
) -> bool {
    let Some(mut vmk) = unwrap_vmk(
        password.as_bytes(),
        &header.pass_salt,
        header.pass_iters,
        &header.pass_nonce,
        PASS_KEYSLOT_AAD,
        &header.pass_wrapped_vmk,
    ) else {
        return false;
    };
    let out = decrypt_with_vmk(header, seq, slot, setup_done, data, vmk, String::new());
    zero_bytes(&mut vmk);
    out
}

/// Unlocks an encrypted disk state using the CoreVault recovery key (`corevaultkey`), like
/// [`unlock_with_password`].
pub fn unlock_with_recovery_key(
    header: &VaultHeader,
    seq: u64,
    slot: u8,
    setup_done: bool,
    data: &mut Vec<u8>,
    recovery_key: &str,
) -> bool {
    let Some(canonical) = normalize_recovery_key(recovery_key) else {
        return false;
    };
    let Some(mut vmk) = unwrap_vmk(
        canonical.as_bytes(),
        &header.rec_salt,
        header.rec_iters,
        &header.rec_nonce,
        REC_KEYSLOT_AAD,
        &header.rec_wrapped_vmk,
    ) else {
        return false;
    };
    let out = decrypt_with_vmk(header, seq, slot, setup_done, data, vmk, canonical);
    zero_bytes(&mut vmk);
    out
}

/// Encrypted `corevaultkey` payload compatible with OrbytAccount's `CVKEY-v1` Web Crypto format.
pub struct EncryptedAccountKey {
    pub version: u32,
    pub salt_hex: String,
    pub iv_hex: String,
    pub iterations: u32,
    pub ciphertext_hex: String,
    pub fingerprint: String,
}

fn account_aad(user_id: &str, vault_id_hex: &str) -> String {
    format!(
        "OrbytCoreVaultKey:v1:{}:{}",
        user_id.trim(),
        vault_id_hex.trim().to_ascii_lowercase()
    )
}

/// Encrypts `recovery_key` client-side with the user's OrbytAccount password (`CVKEY-v1`).
pub fn encrypt_key_for_account(
    recovery_key: &str,
    account_password: &str,
    user_id: &str,
    vault_id_hex: &str,
) -> EncryptedAccountKey {
    let canonical = normalize_recovery_key(recovery_key).unwrap_or_else(|| String::from(recovery_key.trim()));
    let mut salt = [0u8; 16];
    let mut iv = [0u8; 12];
    random::fill(&mut salt);
    random::fill(&mut iv);

    let aad = account_aad(user_id, vault_id_hex);
    let mut key = pbkdf2_hmac_sha256(account_password.as_bytes(), &salt, ACCOUNT_PBKDF2_ITERS);
    let ct = AesGcm::new(&key).seal(&iv, aad.as_bytes(), canonical.as_bytes());
    zero_bytes(&mut key);

    EncryptedAccountKey {
        version: 1,
        salt_hex: hex_encode(&salt),
        iv_hex: hex_encode(&iv),
        iterations: ACCOUNT_PBKDF2_ITERS,
        ciphertext_hex: hex_encode(&ct),
        fingerprint: key_fingerprint(&canonical),
    }
}

/// Decrypts an OrbytAccount `CVKEY-v1` backup back into a canonical `corevaultkey`.
pub fn decrypt_key_from_account(
    account_password: &str,
    user_id: &str,
    vault_id_hex: &str,
    salt_hex: &str,
    iv_hex: &str,
    iterations: u32,
    ciphertext_hex: &str,
) -> Option<String> {
    let salt = hex_decode(salt_hex)?;
    let iv_vec = hex_decode(iv_hex)?;
    let ct = hex_decode(ciphertext_hex)?;
    if iv_vec.len() != 12 || iterations < 10_000 || iterations > 1_000_000 {
        return None;
    }
    let iv: [u8; 12] = iv_vec.try_into().ok()?;
    let aad = account_aad(user_id, vault_id_hex);
    let mut key = pbkdf2_hmac_sha256(account_password.as_bytes(), &salt, iterations);
    let pt = AesGcm::new(&key).open(&iv, aad.as_bytes(), &ct)?;
    zero_bytes(&mut key);
    let s = core::str::from_utf8(&pt).ok()?;
    normalize_recovery_key(s)
}
