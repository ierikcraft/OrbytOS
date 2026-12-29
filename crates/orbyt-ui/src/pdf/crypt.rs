//! Standard security handler (revisions 2–6): RC4, AES-128 and AES-256. Opens files that
//! need no password to read (empty user password), which covers PDFs that only restrict
//! printing or copying.

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;

use super::{Doc, Obj, Stream};
use crate::apps::shell::md5;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Method {
    None,
    Rc4,
    Aes,
}

pub struct Crypt {
    key: Vec<u8>,
    strm: Method,
    strf: Method,
    v5: bool,
    pub encrypt_obj: Option<u32>,
}

const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F,
    0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

impl Crypt {
    pub fn setup(doc: &Doc) -> Result<Option<Crypt>, &'static str> {
        let Some(eref) = doc.trailer.get("Encrypt") else {
            return Ok(None);
        };
        let encrypt_obj = match eref {
            Obj::Ref(n, _) => Some(*n),
            _ => None,
        };
        let e = doc.res(eref);
        let Some(ed) = e.as_dict() else {
            return Ok(None);
        };
        if ed.name("Filter").unwrap_or("Standard") != "Standard" {
            return Err("PDF protegido con un cifrado no compatible");
        }
        let v = doc.num(ed, "V").unwrap_or(0.0) as i32;
        let r = doc.num(ed, "R").unwrap_or(2.0) as i32;
        let o = doc.dget(ed, "O").as_str().map(|s| s.to_vec()).unwrap_or_default();
        let u = doc.dget(ed, "U").as_str().map(|s| s.to_vec()).unwrap_or_default();
        let p = doc.num(ed, "P").unwrap_or(-1.0) as i64 as i32;
        let enc_meta = doc.dget(ed, "EncryptMetadata").as_bool().unwrap_or(true);
        let id0 = match doc.dget(&doc.trailer, "ID") {
            Obj::Arr(a) => a.first().map(|x| doc.res(x)).and_then(|x| x.as_str().map(|s| s.to_vec())).unwrap_or_default(),
            _ => Vec::new(),
        };

        // Crypt filters (V4/V5).
        let cf_method = |name: &str| -> Method {
            if name == "Identity" {
                return Method::None;
            }
            let cf = doc.dget(ed, "CF");
            let m = cf.as_dict().map(|c| doc.dget(c, name)).and_then(|f| f.as_dict().and_then(|fd| fd.name("CFM").map(alloc::string::String::from)));
            match m.as_deref() {
                Some("AESV2") | Some("AESV3") => Method::Aes,
                Some("None") => Method::None,
                _ => Method::Rc4,
            }
        };
        let (strm, strf) = if v >= 4 {
            let sm = ed.name("StmF").unwrap_or("Identity");
            let sf = ed.name("StrF").unwrap_or("Identity");
            (cf_method(sm), cf_method(sf))
        } else {
            (Method::Rc4, Method::Rc4)
        };

        if r >= 5 {
            let oe = doc.dget(ed, "OE").as_str().map(|s| s.to_vec()).unwrap_or_default();
            let ue = doc.dget(ed, "UE").as_str().map(|s| s.to_vec()).unwrap_or_default();
            let key = key_v5(r, b"", &o, &u, &oe, &ue).ok_or("Este PDF necesita contraseña")?;
            return Ok(Some(Crypt { key, strm, strf, v5: true, encrypt_obj }));
        }

        let len_bits = doc.num(ed, "Length").unwrap_or(40.0) as usize;
        let n = if r == 2 { 5 } else { (len_bits / 8).clamp(5, 16) };
        let compute = |pw: &[u8]| -> Vec<u8> {
            let mut buf = Vec::with_capacity(128);
            buf.extend_from_slice(&padded(pw));
            buf.extend_from_slice(&o[..o.len().min(32)]);
            buf.extend_from_slice(&p.to_le_bytes());
            buf.extend_from_slice(&id0);
            if r >= 4 && !enc_meta {
                buf.extend_from_slice(&[0xFF; 4]);
            }
            let mut h = md5(&buf).to_vec();
            if r >= 3 {
                for _ in 0..50 {
                    h = md5(&h[..n]).to_vec();
                }
            }
            h.truncate(n);
            h
        };
        let check = |key: &[u8]| -> bool {
            if u.len() < 16 {
                return true;
            }
            if r == 2 {
                rc4(key, &PAD) == u[..32.min(u.len())]
            } else {
                let mut b = Vec::new();
                b.extend_from_slice(&PAD);
                b.extend_from_slice(&id0);
                let mut x = rc4(key, &md5(&b));
                for i in 1..=19u8 {
                    let k: Vec<u8> = key.iter().map(|c| c ^ i).collect();
                    x = rc4(&k, &x);
                }
                x[..16] == u[..16]
            }
        };
        let key = compute(b"");
        if check(&key) {
            return Ok(Some(Crypt { key, strm, strf, v5: false, encrypt_obj }));
        }
        // Empty owner password: recover the user password from /O.
        let mut ok = md5(&PAD).to_vec();
        if r >= 3 {
            for _ in 0..50 {
                ok = md5(&ok).to_vec();
            }
        }
        ok.truncate(n);
        let user_pw = if r == 2 {
            rc4(&ok, &o[..o.len().min(32)])
        } else {
            let mut x = o[..o.len().min(32)].to_vec();
            for i in (0..=19u8).rev() {
                let k: Vec<u8> = ok.iter().map(|c| c ^ i).collect();
                x = rc4(&k, &x);
            }
            x
        };
        let key2 = compute(&user_pw);
        if check(&key2) {
            return Ok(Some(Crypt { key: key2, strm, strf, v5: false, encrypt_obj }));
        }
        Err("Este PDF está protegido con contraseña")
    }

    fn obj_key(&self, num: u32, gen: u16, aes: bool) -> Vec<u8> {
        if self.v5 {
            return self.key.clone();
        }
        let mut b = self.key.clone();
        b.extend_from_slice(&num.to_le_bytes()[..3]);
        b.extend_from_slice(&gen.to_le_bytes());
        if aes {
            b.extend_from_slice(b"sAlT");
        }
        let h = md5(&b);
        h[..(self.key.len() + 5).min(16)].to_vec()
    }

    fn apply(&self, m: Method, data: &[u8], num: u32, gen: u16) -> Vec<u8> {
        match m {
            Method::None => data.to_vec(),
            Method::Rc4 => rc4(&self.obj_key(num, gen, false), data),
            Method::Aes => aes_cbc_decrypt(&self.obj_key(num, gen, true), data),
        }
    }

    pub fn decrypt_obj(&self, o: Obj, num: u32, gen: u16) -> Obj {
        match o {
            Obj::Str(s) => Obj::Str(self.apply(self.strf, &s, num, gen)),
            Obj::Arr(a) => Obj::Arr(a.into_iter().map(|x| self.decrypt_obj(x, num, gen)).collect()),
            Obj::Dict(d) => Obj::Dict(super::Dict(d.0.into_iter().map(|(k, v)| (k, self.decrypt_obj(v, num, gen))).collect())),
            Obj::Stream(s) => {
                if s.dict.name("Type") == Some("XRef") {
                    return Obj::Stream(s);
                }
                // A stream-level /Crypt filter naming Identity is left as is.
                let identity = match s.dict.get("Filter") {
                    Some(Obj::Arr(a)) => a.first().and_then(|f| f.as_name()) == Some("Crypt"),
                    Some(Obj::Name(n)) => n == "Crypt",
                    _ => false,
                };
                let dict = match self.decrypt_obj(Obj::Dict(s.dict.clone()), num, gen) {
                    Obj::Dict(d) => d,
                    _ => s.dict.clone(),
                };
                let raw = if identity { s.raw.clone() } else { self.apply(self.strm, &s.raw, num, gen) };
                Obj::Stream(Rc::new(Stream { dict, raw }))
            }
            other => other,
        }
    }
}

fn padded(pw: &[u8]) -> [u8; 32] {
    let mut out = PAD;
    let n = pw.len().min(32);
    out[..n].copy_from_slice(&pw[..n]);
    out[n..].copy_from_slice(&PAD[..32 - n]);
    out
}

pub fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s: [u8; 256] = [0; 256];
    for (i, v) in s.iter_mut().enumerate() {
        *v = i as u8;
    }
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|&b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[(s[i as usize].wrapping_add(s[j as usize])) as usize]
        })
        .collect()
}

// ── AES-256 key (R5 / R6) ──

fn hash_2b(r: i32, pw: &[u8], salt: &[u8], udata: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(pw);
    b.extend_from_slice(salt);
    b.extend_from_slice(udata);
    let mut k = orbyt_kernel::random::sha256(&b).to_vec();
    if r < 6 {
        return k;
    }
    let mut i = 0u32;
    loop {
        let mut k1 = Vec::with_capacity(64 * (pw.len() + k.len() + udata.len()));
        for _ in 0..64 {
            k1.extend_from_slice(pw);
            k1.extend_from_slice(&k);
            k1.extend_from_slice(udata);
        }
        let aes = Aes::new(&k[..16]);
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&k[16..32]);
        let e = aes.cbc_encrypt(&iv, &k1);
        let m: u32 = e[..16].iter().map(|&x| x as u32).sum::<u32>() % 3;
        k = match m {
            0 => orbyt_kernel::random::sha256(&e).to_vec(),
            1 => orbyt_kernel::net::sha512::sha384(&e).to_vec(),
            _ => orbyt_kernel::net::sha512::sha512(&e).to_vec(),
        };
        i += 1;
        let last = *e.last().unwrap_or(&0) as u32;
        if i >= 64 && last + 32 <= i {
            break;
        }
        if i > 2000 {
            break;
        }
    }
    k.truncate(32);
    k
}

fn key_v5(r: i32, pw: &[u8], o: &[u8], u: &[u8], oe: &[u8], ue: &[u8]) -> Option<Vec<u8>> {
    if u.len() < 48 || o.len() < 48 {
        return None;
    }
    let pw = &pw[..pw.len().min(127)];
    // User password.
    if hash_2b(r, pw, &u[32..40], &[])[..32] == u[..32] && ue.len() >= 32 {
        let ik = hash_2b(r, pw, &u[40..48], &[]);
        return Some(Aes::new(&ik[..32]).cbc_decrypt_nopad(&[0u8; 16], &ue[..32]));
    }
    // Owner password.
    if hash_2b(r, pw, &o[32..40], &u[..48])[..32] == o[..32] && oe.len() >= 32 {
        let ik = hash_2b(r, pw, &o[40..48], &u[..48]);
        return Some(Aes::new(&ik[..32]).cbc_decrypt_nopad(&[0u8; 16], &oe[..32]));
    }
    None
}

fn aes_cbc_decrypt(key: &[u8], data: &[u8]) -> Vec<u8> {
    if data.len() < 32 {
        return Vec::new();
    }
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&data[..16]);
    let body = &data[16..data.len() - (data.len() - 16) % 16];
    let mut out = Aes::new(key).cbc_decrypt_nopad(&iv, body);
    if let Some(&p) = out.last() {
        if (1..=16).contains(&p) && out.len() >= p as usize {
            let n = out.len() - p as usize;
            out.truncate(n);
        }
    }
    out
}

// ───────────────────────────── AES ─────────────────────────────

struct Aes {
    rk: Vec<[u8; 16]>,
    sbox: [u8; 256],
    inv: [u8; 256],
}

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1B } else { 0 }
}

fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn sboxes() -> ([u8; 256], [u8; 256]) {
    let mut sbox = [0u8; 256];
    let mut inv = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1B } else { 0 };
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        let s = x ^ 0x63;
        sbox[p as usize] = s;
        inv[s as usize] = p;
        if p == 1 {
            break;
        }
    }
    sbox[0] = 0x63;
    inv[0x63] = 0;
    (sbox, inv)
}

impl Aes {
    fn new(key: &[u8]) -> Aes {
        let (sbox, inv) = sboxes();
        let nk = if key.len() >= 32 {
            8
        } else if key.len() >= 24 {
            6
        } else {
            4
        };
        let mut kk = vec![0u8; nk * 4];
        let n = key.len().min(nk * 4);
        kk[..n].copy_from_slice(&key[..n]);
        let nr = nk + 6;
        let total = 4 * (nr + 1);
        let mut w: Vec<[u8; 4]> = Vec::with_capacity(total);
        for i in 0..nk {
            w.push([kk[4 * i], kk[4 * i + 1], kk[4 * i + 2], kk[4 * i + 3]]);
        }
        let mut rcon: u8 = 1;
        for i in nk..total {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = [sbox[t[1] as usize] ^ rcon, sbox[t[2] as usize], sbox[t[3] as usize], sbox[t[0] as usize]];
                rcon = xtime(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = [sbox[t[0] as usize], sbox[t[1] as usize], sbox[t[2] as usize], sbox[t[3] as usize]];
            }
            let p = w[i - nk];
            w.push([p[0] ^ t[0], p[1] ^ t[1], p[2] ^ t[2], p[3] ^ t[3]]);
        }
        let rk = (0..=nr)
            .map(|r| {
                let mut b = [0u8; 16];
                for c in 0..4 {
                    b[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
                }
                b
            })
            .collect();
        Aes { rk, sbox, inv }
    }

    fn add(s: &mut [u8; 16], k: &[u8; 16]) {
        for i in 0..16 {
            s[i] ^= k[i];
        }
    }

    fn encrypt(&self, s: &mut [u8; 16]) {
        let nr = self.rk.len() - 1;
        Self::add(s, &self.rk[0]);
        for round in 1..=nr {
            for b in s.iter_mut() {
                *b = self.sbox[*b as usize];
            }
            let t = *s;
            for c in 0..4 {
                for r in 0..4 {
                    s[r + 4 * c] = t[r + 4 * ((c + r) % 4)];
                }
            }
            if round != nr {
                for c in 0..4 {
                    let a = [s[4 * c], s[4 * c + 1], s[4 * c + 2], s[4 * c + 3]];
                    s[4 * c] = gmul(a[0], 2) ^ gmul(a[1], 3) ^ a[2] ^ a[3];
                    s[4 * c + 1] = a[0] ^ gmul(a[1], 2) ^ gmul(a[2], 3) ^ a[3];
                    s[4 * c + 2] = a[0] ^ a[1] ^ gmul(a[2], 2) ^ gmul(a[3], 3);
                    s[4 * c + 3] = gmul(a[0], 3) ^ a[1] ^ a[2] ^ gmul(a[3], 2);
                }
            }
            Self::add(s, &self.rk[round]);
        }
    }

    fn decrypt(&self, s: &mut [u8; 16]) {
        let nr = self.rk.len() - 1;
        Self::add(s, &self.rk[nr]);
        for round in (0..nr).rev() {
            let t = *s;
            for c in 0..4 {
                for r in 0..4 {
                    s[r + 4 * ((c + r) % 4)] = t[r + 4 * c];
                }
            }
            for b in s.iter_mut() {
                *b = self.inv[*b as usize];
            }
            Self::add(s, &self.rk[round]);
            if round != 0 {
                for c in 0..4 {
                    let a = [s[4 * c], s[4 * c + 1], s[4 * c + 2], s[4 * c + 3]];
                    s[4 * c] = gmul(a[0], 14) ^ gmul(a[1], 11) ^ gmul(a[2], 13) ^ gmul(a[3], 9);
                    s[4 * c + 1] = gmul(a[0], 9) ^ gmul(a[1], 14) ^ gmul(a[2], 11) ^ gmul(a[3], 13);
                    s[4 * c + 2] = gmul(a[0], 13) ^ gmul(a[1], 9) ^ gmul(a[2], 14) ^ gmul(a[3], 11);
                    s[4 * c + 3] = gmul(a[0], 11) ^ gmul(a[1], 13) ^ gmul(a[2], 9) ^ gmul(a[3], 14);
                }
            }
        }
    }

    fn cbc_encrypt(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut prev = *iv;
        for ch in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..ch.len()].copy_from_slice(ch);
            for i in 0..16 {
                b[i] ^= prev[i];
            }
            self.encrypt(&mut b);
            out.extend_from_slice(&b);
            prev = b;
        }
        out
    }

    fn cbc_decrypt_nopad(&self, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut prev = *iv;
        for ch in data.chunks_exact(16) {
            let mut b = [0u8; 16];
            b.copy_from_slice(ch);
            let c = b;
            self.decrypt(&mut b);
            for i in 0..16 {
                b[i] ^= prev[i];
            }
            out.extend_from_slice(&b);
            prev = c;
        }
        out
    }
}
