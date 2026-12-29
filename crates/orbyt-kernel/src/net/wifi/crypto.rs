//! What WPA2 needs besides AES encryption: SHA-1, its HMAC, the key derivations of IEEE 802.11
//! (12.7.1) and the AES key wrap (RFC 3394).

use alloc::vec::Vec;

use crate::net::aes_gcm::Aes;

fn compress(h: &mut [u32; 5], b: &[u8]) {
    let mut w = [0u32; 80];
    for (i, c) in b.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (i, w) in w.iter().enumerate() {
        let (f, k) = match i / 20 {
            0 => (b & c | !b & d, 0x5A82_7999),
            1 => (b ^ c ^ d, 0x6ED9_EBA1),
            2 => (b & c | b & d | c & d, 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6u32),
        };
        let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*w);
        (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
    }
    for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
        *h = h.wrapping_add(v);
    }
}

const START: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];

/// Goes on from `h`, which has already seen `before` bytes (whole blocks).
fn finish(mut h: [u32; 5], before: usize, data: &[u8]) -> [u8; 20] {
    let mut it = data.chunks_exact(64);
    for b in &mut it {
        compress(&mut h, b);
    }
    let rest = it.remainder();
    let mut last = [0u8; 128];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    last[n - 8..n].copy_from_slice(&((before + data.len()) as u64 * 8).to_be_bytes());
    last[..n].chunks_exact(64).for_each(|b| compress(&mut h, b));
    let mut out = [0; 20];
    out.chunks_exact_mut(4).zip(h).for_each(|(o, v)| o.copy_from_slice(&v.to_be_bytes()));
    out
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    finish(START, 0, data)
}

/// HMAC-SHA1 with the work of the key done once.
#[derive(Clone)]
pub struct Hmac {
    inner: [u32; 5],
    outer: [u32; 5],
}

impl Hmac {
    pub fn new(key: &[u8]) -> Self {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..20].copy_from_slice(&sha1(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let (mut inner, mut outer) = (START, START);
        compress(&mut inner, &k.map(|x| x ^ 0x36));
        compress(&mut outer, &k.map(|x| x ^ 0x5C));
        Self { inner, outer }
    }
    pub fn mac(&self, data: &[u8]) -> [u8; 20] {
        finish(self.outer, 64, &finish(self.inner, 64, data))
    }
}

/// The key of a network from its password (or from 64 hexadecimal digits).
pub fn pmk(password: &str, ssid: &[u8]) -> [u8; 32] {
    let p = password.as_bytes();
    if p.len() == 64 && p.iter().all(|c| c.is_ascii_hexdigit()) {
        let d = |c: u8| (c as char).to_digit(16).unwrap() as u8;
        return core::array::from_fn(|i| d(p[2 * i]) << 4 | d(p[2 * i + 1]));
    }
    let h = Hmac::new(p);
    let mut out = [0u8; 40];
    for (i, o) in out.chunks_exact_mut(20).enumerate() {
        let mut first = ssid.to_vec();
        first.extend_from_slice(&(i as u32 + 1).to_be_bytes());
        let mut u = h.mac(&first);
        let mut t = u;
        for _ in 1..4096 {
            u = h.mac(&u);
            t.iter_mut().zip(u).for_each(|(t, u)| *t ^= u);
        }
        o.copy_from_slice(&t);
    }
    out[..32].try_into().unwrap()
}

/// The keys of one connection: 16 bytes to sign, 16 to wrap keys, 16 for the data.
pub fn ptk(pmk: &[u8; 32], ap: &[u8; 6], me: &[u8; 6], an: &[u8; 32], sn: &[u8; 32]) -> [u8; 48] {
    let mut d = b"Pairwise key expansion\0".to_vec();
    d.extend_from_slice(ap.min(me));
    d.extend_from_slice(ap.max(me));
    d.extend_from_slice(an.min(sn));
    d.extend_from_slice(an.max(sn));
    d.push(0);
    let h = Hmac::new(pmk);
    let mut out = [0u8; 60];
    for (i, o) in out.chunks_exact_mut(20).enumerate() {
        *d.last_mut().unwrap() = i as u8;
        o.copy_from_slice(&h.mac(&d));
    }
    out[..48].try_into().unwrap()
}

fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = a << 1 ^ if a & 0x80 != 0 { 0x1B } else { 0 };
        b >>= 1;
    }
    r
}

/// AES-128 backwards. Slow and simple: it only opens a few blocks per connection.
struct Inverse {
    keys: [[u8; 16]; 11],
    inv: [u8; 256],
}

impl Inverse {
    fn new(key: &[u8; 16]) -> Self {
        let (mut sbox, mut inv) = ([0u8; 256], [0u8; 256]);
        for x in 0..=255u8 {
            // The inverse in the field is x^254.
            let (mut p, mut s) = (1u8, x);
            for _ in 0..7 {
                s = mul(s, s);
                p = mul(p, s);
            }
            let v = p ^ p.rotate_left(1) ^ p.rotate_left(2) ^ p.rotate_left(3) ^ p.rotate_left(4) ^ 0x63;
            sbox[x as usize] = v;
            inv[v as usize] = x;
        }
        let mut keys = [*key; 11];
        let mut rcon = 1u8;
        for r in 1..11 {
            let p = keys[r - 1];
            let t = [sbox[p[13] as usize] ^ rcon, sbox[p[14] as usize], sbox[p[15] as usize], sbox[p[12] as usize]];
            for i in 0..16 {
                keys[r][i] = p[i] ^ if i < 4 { t[i] } else { keys[r][i - 4] };
            }
            rcon = mul(rcon, 2);
        }
        Self { keys, inv }
    }
    fn open(&self, b: &mut [u8; 16]) {
        let add = |b: &mut [u8; 16], k: &[u8; 16]| b.iter_mut().zip(k).for_each(|(b, k)| *b ^= k);
        add(b, &self.keys[10]);
        for r in (0..10).rev() {
            let s = *b;
            for (i, o) in b.iter_mut().enumerate() {
                *o = self.inv[s[(i + 16 - 4 * (i % 4)) % 16] as usize];
            }
            add(b, &self.keys[r]);
            if r > 0 {
                for c in b.chunks_exact_mut(4) {
                    let v = [c[0], c[1], c[2], c[3]];
                    for i in 0..4 {
                        c[i] = mul(v[i], 14) ^ mul(v[(i + 1) % 4], 11) ^ mul(v[(i + 2) % 4], 13) ^ mul(v[(i + 3) % 4], 9);
                    }
                }
            }
        }
    }
}

/// Opens keys wrapped with `kek`; `None` if they were not wrapped with it.
pub fn unwrap(kek: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 || data.len() % 8 != 0 {
        return None;
    }
    let aes = Inverse::new(kek);
    let n = data.len() / 8 - 1;
    let mut a: [u8; 8] = data[..8].try_into().unwrap();
    let mut r = data[8..].to_vec();
    for j in (0..6).rev() {
        for i in (0..n).rev() {
            let t = (n * j + i + 1) as u64;
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&(u64::from_be_bytes(a) ^ t).to_be_bytes());
            b[8..].copy_from_slice(&r[8 * i..8 * i + 8]);
            aes.open(&mut b);
            a.copy_from_slice(&b[..8]);
            r[8 * i..8 * i + 8].copy_from_slice(&b[8..]);
        }
    }
    (a == [0xA6; 8]).then_some(r)
}

/// The encryption of the data of WPA2 (CCMP, IEEE 802.11 12.5.3), for the cards that do not do it.
pub struct Ccmp {
    aes: Aes,
    id: u8,
}

impl Ccmp {
    pub fn new(key: &[u8; 16], id: u8) -> Self {
        Self { aes: Aes::new(key), id: id & 3 }
    }

    /// The signature of a frame and the block its key stream starts from. `h`: length of its header.
    fn start(&self, f: &[u8], h: usize, count: &[u8; 6], len: usize) -> ([u8; 16], [u8; 16]) {
        let qos = f[0] & 0x8C == 0x88;
        let mut nonce = [0u8; 13];
        nonce[0] = if qos { f[h - 2] & 15 } else { 0 };
        nonce[1..7].copy_from_slice(&f[10..16]);
        nonce[7..].copy_from_slice(count);
        // What is signed without being encrypted: the header, but not what changes on the way.
        let mut head = [0u8; 32];
        head[2] = if f[0] & 0x0C == 8 { f[0] & !0x70 } else { f[0] };
        head[3] = f[1] & !(0x38 | if qos { 0x80 } else { 0 }) | 0x40;
        head[4..22].copy_from_slice(&f[4..22]);
        head[22] = f[22] & 15;
        let mut n = 24;
        if f[1] & 3 == 3 {
            head[n..n + 6].copy_from_slice(&f[24..30]);
            n += 6;
        }
        if qos {
            head[n] = nonce[0];
            n += 2;
        }
        head[1] = n as u8 - 2;
        let block = |first: u8, last: usize| {
            let mut b = [first; 16];
            b[1..14].copy_from_slice(&nonce);
            b[14..].copy_from_slice(&(last as u16).to_be_bytes());
            b
        };
        let mut mac = [0; 16];
        self.aes.chain(&mut mac, &block(0x59, len));
        self.aes.chain(&mut mac, &head[..n]);
        (mac, block(1, 0))
    }

    /// `f` encrypted, with its counter in front and its signature behind.
    pub fn seal(&self, f: &[u8], h: usize, count: u64) -> Vec<u8> {
        let c = count.to_be_bytes();
        let c: [u8; 6] = [c[2], c[3], c[4], c[5], c[6], c[7]];
        let (mut mac, mut first) = self.start(f, h, &c, f.len() - h);
        self.aes.chain(&mut mac, &f[h..]);
        self.aes.ctr(&first, &mut mac);
        first[15] = 1;
        let mut out = Vec::with_capacity(f.len() + 16);
        out.extend_from_slice(&f[..h]);
        out[1] |= 0x40;
        out.extend_from_slice(&[c[5], c[4], 0, 0x20 | self.id << 6, c[3], c[2], c[1], c[0]]);
        out.extend_from_slice(&f[h..]);
        self.aes.ctr(&first, &mut out[h + 8..]);
        out.extend_from_slice(&mac[..8]);
        out
    }

    /// Decrypts `f` where it is and takes its signature off; its counter stays. False if it is not good.
    pub fn open(&self, f: &mut Vec<u8>, h: usize) -> bool {
        if f.len() < h + 16 || f[h + 3] & 0x20 == 0 {
            return false;
        }
        let c = [f[h + 7], f[h + 6], f[h + 5], f[h + 4], f[h + 1], f[h]];
        let end = f.len() - 8;
        let (mut mac, mut first) = self.start(f, h, &c, end - h - 8);
        let mut sign = [0u8; 16];
        sign[..8].copy_from_slice(&f[end..]);
        self.aes.ctr(&first, &mut sign);
        first[15] = 1;
        f.truncate(end);
        self.aes.ctr(&first, &mut f[h + 8..]);
        self.aes.chain(&mut mac, &f[h + 8..]);
        mac[..8].iter().zip(&sign[..8]).fold(0, |d, (a, b)| d | (a ^ b)) == 0
    }
}
