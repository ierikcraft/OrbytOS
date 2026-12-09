//! X.509 certificate verification for TLS.
//!
//! Checks what a browser checks before trusting an HTTPS server:
//! - the chain from the server's certificate up to one of the trusted roots
//!   (`roots.bin`, the Mozilla root list), each certificate signed by the next;
//! - every certificate within its validity period, intermediates marked as CAs;
//! - the server's certificate issued for the host name being visited (subjectAltName);
//! - the handshake signature (CertificateVerify) made with that certificate's key.
//!
//! Signatures: RSA PKCS#1 v1.5 and RSA-PSS (SHA-256/384/512), ECDSA P-256/P-384.

use alloc::string::String;
use alloc::vec::Vec;

use super::bignum;
use super::ecc::{self, Curve};
use super::sha512::{sha384, sha512};
use super::tls::Sha256;

static ROOTS_DER: &[u8] = include_bytes!("roots.bin");

// ───────────────────────────── DER ─────────────────────────────

#[derive(Clone, Copy)]
struct Tlv<'a> {
    tag: u8,
    /// Whole element (tag + length + content).
    raw: &'a [u8],
    content: &'a [u8],
}

fn read_tlv(b: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    if b.len() < 2 {
        return None;
    }
    let tag = b[0];
    let (len, hdr) = if b[1] & 0x80 == 0 {
        (b[1] as usize, 2)
    } else {
        let nlen = (b[1] & 0x7F) as usize;
        if nlen == 0 || nlen > 4 || b.len() < 2 + nlen {
            return None;
        }
        let mut l = 0usize;
        for i in 0..nlen {
            l = (l << 8) | b[2 + i] as usize;
        }
        (l, 2 + nlen)
    };
    if b.len() < hdr + len {
        return None;
    }
    Some((Tlv { tag, raw: &b[..hdr + len], content: &b[hdr..hdr + len] }, &b[hdr + len..]))
}

/// Iterates the elements inside a constructed value.
fn children(b: &[u8]) -> Vec<Tlv<'_>> {
    let mut out = Vec::new();
    let mut rest = b;
    while !rest.is_empty() {
        let Some((t, r)) = read_tlv(rest) else { break };
        out.push(t);
        rest = r;
    }
    out
}

/// BIT STRING content without the "unused bits" byte.
fn bit_string<'a>(t: &Tlv<'a>) -> Option<&'a [u8]> {
    if t.tag != 0x03 || t.content.is_empty() || t.content[0] != 0 {
        return None;
    }
    Some(&t.content[1..])
}

// OIDs (content bytes)
const OID_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
const OID_RSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B];
const OID_RSA_SHA384: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0C];
const OID_RSA_SHA512: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0D];
const OID_EC: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2B, 0x81, 0x04, 0x00, 0x22];
const OID_ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
const OID_ECDSA_SHA384: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x03];
const OID_ECDSA_SHA512: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x04];
const OID_SAN: &[u8] = &[0x55, 0x1D, 0x11];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13];

// ───────────────────────────── keys, hashes, signatures ─────────────────────────────

#[derive(Clone)]
pub enum PublicKey {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    Ec { curve: Curve, point: Vec<u8> },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hash {
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => Sha256::digest(data).to_vec(),
            Hash::Sha384 => sha384(data).to_vec(),
            Hash::Sha512 => sha512(data).to_vec(),
        }
    }
    fn len(self) -> usize {
        match self {
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
            Hash::Sha512 => 64,
        }
    }
    /// DER DigestInfo prefix for PKCS#1 v1.5.
    fn digest_info(self) -> &'static [u8] {
        match self {
            Hash::Sha256 => &[0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20],
            Hash::Sha384 => &[0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30],
            Hash::Sha512 => &[0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SigAlg {
    RsaPkcs1(Hash),
    RsaPss(Hash),
    Ecdsa(Hash),
}

fn rsa_pkcs1_verify(n: &[u8], e: &[u8], hash: Hash, msg: &[u8], sig: &[u8]) -> bool {
    let Some(em) = bignum::rsa_public(n, e, sig) else { return false };
    let h = hash.digest(msg);
    let di = hash.digest_info();
    let t_len = di.len() + h.len();
    let k = em.len();
    if k < t_len + 11 || em[0] != 0x00 || em[1] != 0x01 {
        return false;
    }
    let ps_end = k - t_len - 1;
    if em[2..ps_end].iter().any(|&b| b != 0xFF) || em[ps_end] != 0x00 {
        return false;
    }
    &em[ps_end + 1..ps_end + 1 + di.len()] == di && em[ps_end + 1 + di.len()..] == h[..]
}

fn mgf1(hash: Hash, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 64);
    let mut ctr: u32 = 0;
    while out.len() < len {
        let mut data = Vec::with_capacity(seed.len() + 4);
        data.extend_from_slice(seed);
        data.extend_from_slice(&ctr.to_be_bytes());
        out.extend_from_slice(&hash.digest(&data));
        ctr += 1;
    }
    out.truncate(len);
    out
}

/// RSASSA-PSS verification with MGF1 and salt length = hash length (what TLS uses).
fn rsa_pss_verify(n: &[u8], e: &[u8], hash: Hash, msg: &[u8], sig: &[u8]) -> bool {
    let Some(em_full) = bignum::rsa_public(n, e, sig) else { return false };
    let mod_bits = bignum::bits(&bignum::from_be(n, 0));
    let em_bits = mod_bits - 1;
    let em_len = (em_bits + 7) / 8;
    // the encoded message is the low em_len bytes
    if em_full.len() < em_len || em_full[..em_full.len() - em_len].iter().any(|&b| b != 0) {
        return false;
    }
    let em = &em_full[em_full.len() - em_len..];
    let h_len = hash.len();
    let s_len = h_len;
    if em_len < h_len + s_len + 2 || em[em_len - 1] != 0xBC {
        return false;
    }
    let db_len = em_len - h_len - 1;
    let masked_db = &em[..db_len];
    let h = &em[db_len..db_len + h_len];
    let unused = 8 * em_len - em_bits;
    if unused > 0 && masked_db[0] >> (8 - unused) != 0 {
        return false;
    }
    let mask = mgf1(hash, h, db_len);
    let mut db: Vec<u8> = masked_db.iter().zip(mask.iter()).map(|(a, b)| a ^ b).collect();
    if unused > 0 {
        db[0] &= 0xFF >> unused;
    }
    let ps_len = em_len - h_len - s_len - 2;
    if db[..ps_len].iter().any(|&b| b != 0) || db[ps_len] != 0x01 {
        return false;
    }
    let salt = &db[db_len - s_len..];
    let m_hash = hash.digest(msg);
    let mut m2 = Vec::with_capacity(8 + h_len + s_len);
    m2.extend_from_slice(&[0u8; 8]);
    m2.extend_from_slice(&m_hash);
    m2.extend_from_slice(salt);
    hash.digest(&m2) == h
}

fn ecdsa_verify_der(curve: Curve, point: &[u8], hash: Hash, msg: &[u8], sig_der: &[u8]) -> bool {
    let Some((seq, _)) = read_tlv(sig_der) else { return false };
    if seq.tag != 0x30 {
        return false;
    }
    let parts = children(seq.content);
    if parts.len() != 2 || parts[0].tag != 0x02 || parts[1].tag != 0x02 {
        return false;
    }
    let h = hash.digest(msg);
    ecc::verify(curve, point, &h, parts[0].content, parts[1].content)
}

fn verify_sig(key: &PublicKey, alg: SigAlg, msg: &[u8], sig: &[u8]) -> bool {
    match (key, alg) {
        (PublicKey::Rsa { n, e }, SigAlg::RsaPkcs1(h)) => rsa_pkcs1_verify(n, e, h, msg, sig),
        (PublicKey::Rsa { n, e }, SigAlg::RsaPss(h)) => rsa_pss_verify(n, e, h, msg, sig),
        (PublicKey::Ec { curve, point }, SigAlg::Ecdsa(h)) => ecdsa_verify_der(*curve, point, h, msg, sig),
        _ => false,
    }
}

// ───────────────────────────── certificates ─────────────────────────────

pub struct Cert<'a> {
    tbs: &'a [u8],
    sig_alg: Option<SigAlg>,
    signature: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    not_before: i64,
    not_after: i64,
    key: Option<PublicKey>,
    is_ca: bool,
    dns_names: Vec<String>,
    ip_addrs: Vec<Vec<u8>>,
}

fn sig_alg_of(alg_id: &Tlv) -> Option<SigAlg> {
    let parts = children(alg_id.content);
    let oid = parts.first().filter(|t| t.tag == 0x06)?.content;
    Some(match oid {
        x if x == OID_RSA_SHA256 => SigAlg::RsaPkcs1(Hash::Sha256),
        x if x == OID_RSA_SHA384 => SigAlg::RsaPkcs1(Hash::Sha384),
        x if x == OID_RSA_SHA512 => SigAlg::RsaPkcs1(Hash::Sha512),
        x if x == OID_ECDSA_SHA256 => SigAlg::Ecdsa(Hash::Sha256),
        x if x == OID_ECDSA_SHA384 => SigAlg::Ecdsa(Hash::Sha384),
        x if x == OID_ECDSA_SHA512 => SigAlg::Ecdsa(Hash::Sha512),
        _ => return None,
    })
}

fn parse_spki(spki: &Tlv) -> Option<PublicKey> {
    let parts = children(spki.content);
    if parts.len() < 2 {
        return None;
    }
    let alg = children(parts[0].content);
    let oid = alg.first()?.content;
    let key_bits = bit_string(&parts[1])?;
    if oid == OID_RSA {
        let (seq, _) = read_tlv(key_bits)?;
        let nums = children(seq.content);
        if nums.len() < 2 {
            return None;
        }
        Some(PublicKey::Rsa { n: nums[0].content.to_vec(), e: nums[1].content.to_vec() })
    } else if oid == OID_EC {
        let curve_oid = alg.get(1)?.content;
        let curve = if curve_oid == OID_P256 {
            Curve::P256
        } else if curve_oid == OID_P384 {
            Curve::P384
        } else {
            return None;
        };
        Some(PublicKey::Ec { curve, point: key_bits.to_vec() })
    } else {
        None
    }
}

fn digits(b: &[u8]) -> Option<i64> {
    let mut v = 0i64;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as i64;
    }
    Some(v)
}

/// UTCTime / GeneralizedTime -> Unix seconds.
fn parse_time(t: &Tlv) -> Option<i64> {
    let s = t.content;
    let (year, rest) = match t.tag {
        0x17 if s.len() >= 12 => {
            let y = digits(&s[0..2])?;
            (if y >= 50 { 1900 + y } else { 2000 + y }, &s[2..])
        }
        0x18 if s.len() >= 14 => (digits(&s[0..4])?, &s[4..]),
        _ => return None,
    };
    let mon = digits(&rest[0..2])?;
    let day = digits(&rest[2..4])?;
    let h = digits(&rest[4..6])?;
    let mi = digits(&rest[6..8])?;
    let se = digits(&rest[8..10])?;
    // days from civil (Howard Hinnant)
    let y = if mon <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mon + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + se)
}

pub fn parse_cert(der: &[u8]) -> Option<Cert<'_>> {
    let (cert, _) = read_tlv(der)?;
    let top = children(cert.content);
    if top.len() < 3 {
        return None;
    }
    let tbs = top[0];
    let sig_alg = sig_alg_of(&top[1]);
    let signature = bit_string(&top[2])?;
    let mut f = children(tbs.content).into_iter();
    let mut first = f.next()?;
    if first.tag == 0xA0 {
        first = f.next()?; // explicit version
    }
    let _serial = first;
    let _sig = f.next()?;
    let issuer = f.next()?;
    let validity = f.next()?;
    let subject = f.next()?;
    let spki = f.next()?;
    let times = children(validity.content);
    let not_before = parse_time(times.first()?)?;
    let not_after = parse_time(times.get(1)?)?;
    let key = parse_spki(&spki);

    let mut is_ca = false;
    let mut dns_names = Vec::new();
    let mut ip_addrs = Vec::new();
    for t in f {
        if t.tag != 0xA3 {
            continue;
        }
        let Some((exts, _)) = read_tlv(t.content) else { continue };
        for ext in children(exts.content) {
            let parts = children(ext.content);
            let Some(oid) = parts.first() else { continue };
            let Some(val) = parts.iter().rev().find(|p| p.tag == 0x04) else { continue };
            if oid.content == OID_SAN {
                if let Some((names, _)) = read_tlv(val.content) {
                    for n in children(names.content) {
                        match n.tag {
                            0x82 => dns_names.push(String::from_utf8_lossy(n.content).to_ascii_lowercase()),
                            0x87 => ip_addrs.push(n.content.to_vec()),
                            _ => {}
                        }
                    }
                }
            } else if oid.content == OID_BASIC_CONSTRAINTS {
                if let Some((bc, _)) = read_tlv(val.content) {
                    is_ca = children(bc.content).first().map(|b| b.tag == 0x01 && b.content.first() == Some(&0xFF)).unwrap_or(false);
                }
            }
        }
    }
    Some(Cert {
        tbs: tbs.raw,
        sig_alg,
        signature,
        issuer: issuer.raw,
        subject: subject.raw,
        not_before,
        not_after,
        key,
        is_ca,
        dns_names,
        ip_addrs,
    })
}

/// True when `child` carries a valid signature by `issuer`'s key.
fn signed_by(child: &Cert, issuer_key: &PublicKey) -> bool {
    match child.sig_alg {
        Some(alg) => verify_sig(issuer_key, alg, child.tbs, child.signature),
        None => false,
    }
}

/// Host name matching (RFC 6125): exact, or a `*.` wildcard covering one left-most label.
fn name_matches(pattern: &str, host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let pattern = pattern.trim_end_matches('.');
    if let Some(rest) = pattern.strip_prefix("*.") {
        // wildcard must cover exactly one label and not a public suffix-like "*.com"
        if !rest.contains('.') {
            return false;
        }
        match host.split_once('.') {
            Some((first, tail)) => !first.is_empty() && tail == rest,
            None => false,
        }
    } else {
        pattern == host
    }
}

fn host_matches(cert: &Cert, host: &str) -> bool {
    if let Some(ip) = crate::net::proto::parse_ipv4(host) {
        return cert.ip_addrs.iter().any(|a| a.as_slice() == ip.as_slice());
    }
    cert.dns_names.iter().any(|p| name_matches(p, host))
}

/// The trusted roots, parsed once.
struct Root {
    subject: Vec<u8>,
    key: PublicKey,
}

static ROOTS: crate::memory::SpinLock<Option<Vec<Root>>> = crate::memory::SpinLock::new(None);

fn with_roots<R>(f: impl FnOnce(&[Root]) -> R) -> R {
    let mut g = ROOTS.lock();
    if g.is_none() {
        let mut list = Vec::new();
        let mut b = ROOTS_DER;
        while b.len() >= 2 {
            let len = u16::from_be_bytes([b[0], b[1]]) as usize;
            if b.len() < 2 + len {
                break;
            }
            if let Some(c) = parse_cert(&b[2..2 + len]) {
                if let Some(k) = c.key.clone() {
                    list.push(Root { subject: c.subject.to_vec(), key: k });
                }
            }
            b = &b[2 + len..];
        }
        *g = Some(list);
    }
    f(g.as_ref().unwrap())
}

/// Verifies the server's certificate chain for `host` at time `now` (Unix seconds).
/// Returns the leaf's public key, for checking the handshake signature.
pub fn verify_chain(chain: &[Vec<u8>], host: &str, now: i64) -> Result<PublicKey, &'static str> {
    let certs: Vec<Cert> = chain.iter().filter_map(|d| parse_cert(d)).collect();
    if certs.is_empty() || certs.len() != chain.len() {
        return Err("certificado del servidor no válido");
    }
    let leaf = &certs[0];
    if !host_matches(leaf, host) {
        return Err("el certificado no corresponde a este sitio");
    }
    // A clock that was never set (year < 2024) must not reject every site.
    let check_time = now > 1_704_067_200;
    let mut cur = 0usize;
    for _depth in 0..8 {
        let c = &certs[cur];
        if check_time && (now < c.not_before || now > c.not_after) {
            return Err(if cur == 0 { "el certificado ha caducado o aún no es válido" } else { "un certificado intermedio ha caducado" });
        }
        // Signed directly by a trusted root?
        // (keys are copied out first: the root list's lock keeps interrupts off)
        let candidates: Vec<PublicKey> = with_roots(|roots| roots.iter().filter(|r| r.subject.as_slice() == c.issuer).map(|r| r.key.clone()).collect());
        let by_root = candidates.iter().any(|k| signed_by(c, k));
        if by_root {
            return leaf.key.clone().ok_or("clave pública no soportada");
        }
        // The certificate itself is a trusted root (a server sending its root)
        let is_root = with_roots(|roots| roots.iter().any(|r| r.subject.as_slice() == c.subject && c.issuer == c.subject));
        if is_root && cur > 0 {
            return leaf.key.clone().ok_or("clave pública no soportada");
        }
        // Next: an intermediate sent by the server that issued this one
        let next = certs.iter().enumerate().skip(1).find(|(i, p)| *i != cur && p.subject == c.issuer && p.is_ca && p.key.as_ref().map(|k| signed_by(c, k)).unwrap_or(false));
        match next {
            Some((i, _)) => cur = i,
            None => return Err("el certificado no lo emite ninguna autoridad de confianza"),
        }
    }
    Err("cadena de certificados demasiado larga")
}

/// Verifies a signature over `msg` with a TLS SignatureScheme (0x0403, 0x0804…).
pub fn verify_signature(key: &PublicKey, scheme: u16, msg: &[u8], sig: &[u8]) -> bool {
    let alg = match scheme {
        0x0401 => SigAlg::RsaPkcs1(Hash::Sha256),
        0x0501 => SigAlg::RsaPkcs1(Hash::Sha384),
        0x0601 => SigAlg::RsaPkcs1(Hash::Sha512),
        0x0403 => SigAlg::Ecdsa(Hash::Sha256),
        0x0503 => SigAlg::Ecdsa(Hash::Sha384),
        0x0603 => SigAlg::Ecdsa(Hash::Sha512),
        0x0804 => SigAlg::RsaPss(Hash::Sha256),
        0x0805 => SigAlg::RsaPss(Hash::Sha384),
        0x0806 => SigAlg::RsaPss(Hash::Sha512),
        _ => return false,
    };
    verify_sig(key, alg, msg, sig)
}

/// The public key of a DER certificate.
pub fn cert_public_key(der: &[u8]) -> Option<PublicKey> {
    parse_cert(der)?.key
}

/// Verifies the TLS 1.3 CertificateVerify signature over the handshake transcript hash.
pub fn verify_handshake_signature(key: &PublicKey, scheme: u16, transcript_hash: &[u8], sig: &[u8]) -> bool {
    // PKCS#1 v1.5 is not allowed for the handshake signature in TLS 1.3.
    if matches!(scheme, 0x0401 | 0x0501 | 0x0601) {
        return false;
    }
    // ECDSA schemes in TLS 1.3 bind the curve too
    if let PublicKey::Ec { curve, .. } = key {
        let ok_curve = matches!((curve, scheme), (Curve::P256, 0x0403) | (Curve::P384, 0x0503));
        if !ok_curve {
            return false;
        }
    }
    let mut msg = Vec::with_capacity(64 + 34 + transcript_hash.len());
    msg.extend_from_slice(&[0x20u8; 64]);
    msg.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    msg.push(0);
    msg.extend_from_slice(transcript_hash);
    verify_signature(key, scheme, &msg, sig)
}

/// Number of trusted roots available (for diagnostics / Settings).
pub fn root_count() -> usize {
    with_roots(|r| r.len())
}
