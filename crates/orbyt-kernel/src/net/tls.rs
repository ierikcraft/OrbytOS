use alloc::vec::Vec;

use crate::net::tcp::TcpStream;
use crate::timer;

// ---------- SHA-256 (FIPS 180-4) ----------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone)]
pub(crate) struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    pub(crate) fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        self.total_len += data.len() as u64;
        let mut idx = 0usize;
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            idx += take;
            if self.buf_len == 64 {
                Self::compress(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }
        while idx + 64 <= data.len() {
            Self::compress(&mut self.state, &data[idx..idx + 64]);
            idx += 64;
        }
        if idx < data.len() {
            let rem = data.len() - idx;
            self.buf[..rem].copy_from_slice(&data[idx..]);
            self.buf_len = rem;
        }
    }

    pub(crate) fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len * 8;
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let pad = 64 - self.buf_len;
            let zeros = [0u8; 64];
            self.update(&zeros[..pad]);
        }
        while self.buf_len < 56 {
            self.buf[self.buf_len] = 0;
            self.buf_len += 1;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress(&mut self.state, &self.buf);

        let mut out = [0u8; 32];
        for i in 0..8 {
            out[i * 4..i * 4 + 4].copy_from_slice(&self.state[i].to_be_bytes());
        }
        out
    }

    pub(crate) fn digest(data: &[u8]) -> [u8; 32] {
        let mut s = Self::new();
        s.update(data);
        s.finalize()
    }
}

// ---------- HMAC-SHA256 & HKDF (RFC 5869 / RFC 8446) ----------

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_pad = [0u8; 64];
    if key.len() > 64 {
        let hk = Sha256::digest(key);
        k_pad[..32].copy_from_slice(&hk);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }

    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let i_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&i_hash);
    outer.finalize()
}

fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    hmac_sha256(salt, ikm)
}

fn hkdf_expand(prk: &[u8; 32], info: &[u8], out_len: usize) -> Vec<u8> {
    let mut okm = Vec::with_capacity(out_len);
    let mut prev: [u8; 32] = [0u8; 32];
    let mut prev_len = 0usize;
    let mut counter: u8 = 1;
    while okm.len() < out_len {
        let mut msg = Vec::with_capacity(prev_len + info.len() + 1);
        msg.extend_from_slice(&prev[..prev_len]);
        msg.extend_from_slice(info);
        msg.push(counter);
        prev = hmac_sha256(prk, &msg);
        prev_len = 32;
        let need = (out_len - okm.len()).min(32);
        okm.extend_from_slice(&prev[..need]);
        counter = counter.wrapping_add(1);
    }
    okm
}

fn hkdf_expand_label(secret: &[u8; 32], label: &[u8], context: &[u8], out_len: usize) -> Vec<u8> {
    let mut info = Vec::with_capacity(4 + 6 + label.len() + context.len());
    info.push((out_len >> 8) as u8);
    info.push((out_len & 0xFF) as u8);
    info.push((6 + label.len()) as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    hkdf_expand(secret, &info, out_len)
}

fn derive_secret(secret: &[u8; 32], label: &[u8], transcript_hash: &[u8; 32]) -> [u8; 32] {
    let v = hkdf_expand_label(secret, label, transcript_hash, 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    out
}

/// The negotiated record cipher. Both suites use SHA-256 for the key schedule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Suite {
    /// TLS_CHACHA20_POLY1305_SHA256 (0x1303)
    ChaCha20,
    /// TLS_AES_128_GCM_SHA256 (0x1301)
    Aes128Gcm,
}

impl Suite {
    fn key_len(self) -> usize {
        match self {
            Suite::ChaCha20 => 32,
            Suite::Aes128Gcm => 16,
        }
    }

    fn seal(self, key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
        match self {
            Suite::ChaCha20 => chacha20_poly1305_seal(key, nonce, aad, pt),
            Suite::Aes128Gcm => super::aes_gcm::AesGcm::new(&key[..16]).seal(nonce, aad, pt),
        }
    }

    fn open(self, key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
        match self {
            Suite::ChaCha20 => chacha20_poly1305_open(key, nonce, aad, ct),
            Suite::Aes128Gcm => super::aes_gcm::AesGcm::new(&key[..16]).open(nonce, aad, ct),
        }
    }
}

/// Traffic key (zero-padded to 32 bytes for 16-byte AES keys) and IV.
fn derive_traffic_key_iv(secret: &[u8; 32], suite: Suite) -> ([u8; 32], [u8; 12]) {
    let kl = suite.key_len();
    let kv = hkdf_expand_label(secret, b"key", &[], kl);
    let ivv = hkdf_expand_label(secret, b"iv", &[], 12);
    let mut key = [0u8; 32];
    let mut iv = [0u8; 12];
    key[..kl].copy_from_slice(&kv);
    iv.copy_from_slice(&ivv);
    (key, iv)
}

// ---------- X25519 (RFC 7748, TweetNaCl 16-limb field arithmetic) ----------

type Fe = [i64; 16];

fn car25519(o: &mut Fe) {
    for i in 0..16 {
        o[i] += 1i64 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

fn sel25519(p: &mut Fe, q: &mut Fe, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn fe_add(a: &Fe, b: &Fe) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn fe_sub(a: &Fe, b: &Fe) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn fe_mul(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = [0i64; 16];
    o.copy_from_slice(&t[..16]);
    car25519(&mut o);
    car25519(&mut o);
    o
}

fn fe_sq(a: &Fe) -> Fe {
    fe_mul(a, a)
}

fn fe_inv(i: &Fe) -> Fe {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = fe_sq(&c);
        if a != 2 && a != 4 {
            c = fe_mul(&c, i);
        }
    }
    c
}

fn unpack25519(n: &[u8; 32]) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    o[15] &= 0x7FFF;
    o
}

fn pack25519(n: &Fe) -> [u8; 32] {
    let mut t = *n;
    car25519(&mut t);
    car25519(&mut t);
    car25519(&mut t);
    let mut m = [0i64; 16];
    for _ in 0..2 {
        m[0] = t[0] - 0xFFED;
        for i in 1..15 {
            m[i] = t[i] - 0xFFFF - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xFFFF;
        }
        m[15] = t[15] - 0x7FFF - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xFFFF;
        sel25519(&mut t, &mut m, 1 - b);
    }
    let mut o = [0u8; 32];
    for i in 0..16 {
        o[2 * i] = (t[i] & 0xFF) as u8;
        o[2 * i + 1] = ((t[i] >> 8) & 0xFF) as u8;
    }
    o
}

fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut z = *scalar;
    z[0] &= 248;
    z[31] = (z[31] & 127) | 64;

    let x = unpack25519(point);
    let mut a: Fe = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut b = x;
    let mut c: Fe = [0; 16];
    let mut d: Fe = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut a24: Fe = [0; 16];
    a24[0] = 0xDB41;
    a24[1] = 1; // 121665 = 0x1DB41

    for i in (0..=254).rev() {
        let r = ((z[i >> 3] >> (i & 7)) & 1) as i64;
        sel25519(&mut a, &mut b, r);
        sel25519(&mut c, &mut d, r);

        let e = fe_add(&a, &c);
        a = fe_sub(&a, &c);
        c = fe_add(&b, &d);
        b = fe_sub(&b, &d);

        d = fe_sq(&e);
        let f = fe_sq(&a);
        a = fe_mul(&c, &a);
        c = fe_mul(&b, &e);
        let e2 = fe_add(&a, &c);
        a = fe_sub(&a, &c);
        b = fe_sq(&a);
        c = fe_sub(&d, &f);
        a = fe_mul(&c, &a24);
        a = fe_add(&a, &d);
        c = fe_mul(&c, &a);
        a = fe_mul(&d, &f);
        d = fe_mul(&b, &x);
        b = fe_sq(&e2);

        sel25519(&mut a, &mut b, r);
        sel25519(&mut c, &mut d, r);
    }

    let c_inv = fe_inv(&c);
    let res = fe_mul(&a, &c_inv);
    pack25519(&res)
}

fn x25519_public(privkey: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(privkey, &base)
}

// ---------- ChaCha20-Poly1305 AEAD (RFC 8439) ----------

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes([
            key[i * 4],
            key[i * 4 + 1],
            key[i * 4 + 2],
            key[i * 4 + 3],
        ]);
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes([
            nonce[i * 4],
            nonce[i * 4 + 1],
            nonce[i * 4 + 2],
            nonce[i * 4 + 3],
        ]);
    }

    let mut work = state;
    for _ in 0..10 {
        quarter_round(&mut work, 0, 4, 8, 12);
        quarter_round(&mut work, 1, 5, 9, 13);
        quarter_round(&mut work, 2, 6, 10, 14);
        quarter_round(&mut work, 3, 7, 11, 15);
        quarter_round(&mut work, 0, 5, 10, 15);
        quarter_round(&mut work, 1, 6, 11, 12);
        quarter_round(&mut work, 2, 7, 8, 13);
        quarter_round(&mut work, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let w = work[i].wrapping_add(state[i]);
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], init_counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut ctr = init_counter;
    let mut off = 0usize;
    while off < data.len() {
        let ks = chacha20_block(key, ctr, nonce);
        let n = (data.len() - off).min(64);
        for i in 0..n {
            data[off + i] ^= ks[i];
        }
        off += n;
        ctr = ctr.wrapping_add(1);
    }
}

struct Poly1305 {
    r: [u64; 5],
    h: [u64; 5],
    pad: [u32; 4],
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let mut rb = [0u8; 16];
        rb.copy_from_slice(&key[..16]);
        rb[3] &= 15;
        rb[7] &= 15;
        rb[11] &= 15;
        rb[15] &= 15;
        rb[4] &= 252;
        rb[8] &= 252;
        rb[12] &= 252;

        let t0 = u32::from_le_bytes([rb[0], rb[1], rb[2], rb[3]]) as u64;
        let t1 = u32::from_le_bytes([rb[4], rb[5], rb[6], rb[7]]) as u64;
        let t2 = u32::from_le_bytes([rb[8], rb[9], rb[10], rb[11]]) as u64;
        let t3 = u32::from_le_bytes([rb[12], rb[13], rb[14], rb[15]]) as u64;

        let r = [
            t0 & 0x03FF_FFFF,
            ((t0 >> 26) | (t1 << 6)) & 0x03FF_FFFF,
            ((t1 >> 20) | (t2 << 12)) & 0x03FF_FFFF,
            ((t2 >> 14) | (t3 << 18)) & 0x03FF_FFFF,
            t3 >> 8,
        ];

        let mut pad = [0u32; 4];
        for i in 0..4 {
            pad[i] = u32::from_le_bytes([
                key[16 + i * 4],
                key[17 + i * 4],
                key[18 + i * 4],
                key[19 + i * 4],
            ]);
        }

        Self { r, h: [0; 5], pad }
    }

    fn process_block(&mut self, block: &[u8; 16], hibit: u64) {
        let t0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]) as u64;
        let t1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]) as u64;
        let t2 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]) as u64;
        let t3 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]) as u64;

        let h0 = self.h[0] + (t0 & 0x03FF_FFFF);
        let h1 = self.h[1] + (((t0 >> 26) | (t1 << 6)) & 0x03FF_FFFF);
        let h2 = self.h[2] + (((t1 >> 20) | (t2 << 12)) & 0x03FF_FFFF);
        let h3 = self.h[3] + (((t2 >> 14) | (t3 << 18)) & 0x03FF_FFFF);
        let h4 = self.h[4] + (t3 >> 8) + hibit;

        let r0 = self.r[0] as u128;
        let r1 = self.r[1] as u128;
        let r2 = self.r[2] as u128;
        let r3 = self.r[3] as u128;
        let r4 = self.r[4] as u128;

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let d0 = (h0 as u128) * r0
            + (h1 as u128) * s4
            + (h2 as u128) * s3
            + (h3 as u128) * s2
            + (h4 as u128) * s1;
        let mut d1 = (h0 as u128) * r1
            + (h1 as u128) * r0
            + (h2 as u128) * s4
            + (h3 as u128) * s3
            + (h4 as u128) * s2;
        let mut d2 = (h0 as u128) * r2
            + (h1 as u128) * r1
            + (h2 as u128) * r0
            + (h3 as u128) * s4
            + (h4 as u128) * s3;
        let mut d3 = (h0 as u128) * r3
            + (h1 as u128) * r2
            + (h2 as u128) * r1
            + (h3 as u128) * r0
            + (h4 as u128) * s4;
        let mut d4 = (h0 as u128) * r4
            + (h1 as u128) * r3
            + (h2 as u128) * r2
            + (h3 as u128) * r1
            + (h4 as u128) * r0;

        let mut c = (d0 >> 26) as u64;
        let mut nh0 = (d0 as u64) & 0x03FF_FFFF;
        d1 += c as u128;
        c = (d1 >> 26) as u64;
        let mut nh1 = (d1 as u64) & 0x03FF_FFFF;
        d2 += c as u128;
        c = (d2 >> 26) as u64;
        let nh2 = (d2 as u64) & 0x03FF_FFFF;
        d3 += c as u128;
        c = (d3 >> 26) as u64;
        let nh3 = (d3 as u64) & 0x03FF_FFFF;
        d4 += c as u128;
        c = (d4 >> 26) as u64;
        let nh4 = (d4 as u64) & 0x03FF_FFFF;

        nh0 += c * 5;
        c = nh0 >> 26;
        nh0 &= 0x03FF_FFFF;
        nh1 += c;

        self.h = [nh0, nh1, nh2, nh3, nh4];
    }

    fn update_padded(&mut self, data: &[u8]) {
        let mut off = 0usize;
        while off + 16 <= data.len() {
            let mut blk = [0u8; 16];
            blk.copy_from_slice(&data[off..off + 16]);
            self.process_block(&blk, 1 << 24);
            off += 16;
        }
        if off < data.len() {
            let mut blk = [0u8; 16];
            let rem = data.len() - off;
            blk[..rem].copy_from_slice(&data[off..]);
            self.process_block(&blk, 1 << 24);
        }
    }

    fn finish(mut self, aad_len: u64, ct_len: u64) -> [u8; 16] {
        let mut len_blk = [0u8; 16];
        len_blk[0..8].copy_from_slice(&aad_len.to_le_bytes());
        len_blk[8..16].copy_from_slice(&ct_len.to_le_bytes());
        self.process_block(&len_blk, 1 << 24);

        let mut h = self.h;
        let mut c = h[1] >> 26;
        h[1] &= 0x03FF_FFFF;
        h[2] += c;
        c = h[2] >> 26;
        h[2] &= 0x03FF_FFFF;
        h[3] += c;
        c = h[3] >> 26;
        h[3] &= 0x03FF_FFFF;
        h[4] += c;
        c = h[4] >> 26;
        h[4] &= 0x03FF_FFFF;
        h[0] += c * 5;
        c = h[0] >> 26;
        h[0] &= 0x03FF_FFFF;
        h[1] += c;

        let mut g = [0u64; 5];
        g[0] = h[0] + 5;
        c = g[0] >> 26;
        g[0] &= 0x03FF_FFFF;
        g[1] = h[1] + c;
        c = g[1] >> 26;
        g[1] &= 0x03FF_FFFF;
        g[2] = h[2] + c;
        c = g[2] >> 26;
        g[2] &= 0x03FF_FFFF;
        g[3] = h[3] + c;
        c = g[3] >> 26;
        g[3] &= 0x03FF_FFFF;
        g[4] = h[4].wrapping_add(c).wrapping_sub(1 << 26);

        let mask = (g[4] >> 63).wrapping_sub(1); // all 1s if g[4] >= 0 (h >= p)
        for i in 0..5 {
            h[i] = (h[i] & !mask) | (g[i] & mask);
        }

        let f0 = (h[0] | (h[1] << 26)) as u32;
        let f1 = ((h[1] >> 6) | (h[2] << 20)) as u32;
        let f2 = ((h[2] >> 12) | (h[3] << 14)) as u32;
        let f3 = ((h[3] >> 18) | (h[4] << 8)) as u32;

        let mut w0 = f0 as u64 + self.pad[0] as u64;
        let mut w1 = f1 as u64 + self.pad[1] as u64 + (w0 >> 32);
        let mut w2 = f2 as u64 + self.pad[2] as u64 + (w1 >> 32);
        let w3 = f3 as u64 + self.pad[3] as u64 + (w2 >> 32);
        w0 &= 0xFFFF_FFFF;
        w1 &= 0xFFFF_FFFF;
        w2 &= 0xFFFF_FFFF;

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&(w0 as u32).to_le_bytes());
        tag[4..8].copy_from_slice(&(w1 as u32).to_le_bytes());
        tag[8..12].copy_from_slice(&(w2 as u32).to_le_bytes());
        tag[12..16].copy_from_slice(&(w3 as u32).to_le_bytes());
        tag
    }
}

fn compute_aead_tag(poly_key: &[u8; 32], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let mut p = Poly1305::new(poly_key);
    p.update_padded(aad);
    p.update_padded(ciphertext);
    p.finish(aad.len() as u64, ciphertext.len() as u64)
}

fn chacha20_poly1305_seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
    let blk0 = chacha20_block(key, 0, nonce);
    let mut poly_key = [0u8; 32];
    poly_key.copy_from_slice(&blk0[..32]);

    let mut ct = pt.to_vec();
    chacha20_xor(key, 1, nonce, &mut ct);
    let tag = compute_aead_tag(&poly_key, aad, &ct);
    ct.extend_from_slice(&tag);
    ct
}

fn chacha20_poly1305_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ct_and_tag: &[u8],
) -> Option<Vec<u8>> {
    if ct_and_tag.len() < 16 {
        return None;
    }
    let ct_len = ct_and_tag.len() - 16;
    let ct = &ct_and_tag[..ct_len];
    let tag = &ct_and_tag[ct_len..];

    let blk0 = chacha20_block(key, 0, nonce);
    let mut poly_key = [0u8; 32];
    poly_key.copy_from_slice(&blk0[..32]);

    let expected_tag = compute_aead_tag(&poly_key, aad, ct);
    let mut diff = 0u8;
    for i in 0..16 {
        diff |= tag[i] ^ expected_tag[i];
    }
    if diff != 0 {
        return None;
    }

    let mut pt = ct.to_vec();
    chacha20_xor(key, 1, nonce, &mut pt);
    Some(pt)
}

// ---------- Entropy / PRNG ----------

fn fill_random(out: &mut [u8]) {
    crate::random::fill(out);
}

// ---------- TLS 1.3 Client (RFC 8446) ----------

fn record_nonce(iv: &[u8; 12], seq: u64) -> [u8; 12] {
    let mut n = *iv;
    let sb = seq.to_be_bytes();
    for i in 0..8 {
        n[4 + i] ^= sb[i];
    }
    n
}

fn build_client_hello(server_name: &str, random: &[u8; 32], session_id: &[u8; 32], x25519_pub: &[u8; 32]) -> Vec<u8> {
    let sni_bytes = server_name.as_bytes();
    let mut exts = Vec::with_capacity(128 + sni_bytes.len());

    // 1. SNI (0x0000)
    if !sni_bytes.is_empty() {
        let list_len = 3 + sni_bytes.len();
        let ext_len = 2 + list_len;
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&(ext_len as u16).to_be_bytes());
        exts.extend_from_slice(&(list_len as u16).to_be_bytes());
        exts.push(0x00); // host_name
        exts.extend_from_slice(&(sni_bytes.len() as u16).to_be_bytes());
        exts.extend_from_slice(sni_bytes);
    }

    // 2. supported_versions (0x002B): TLS 1.3 (0x0304)
    exts.extend_from_slice(&[0x00, 0x2B, 0x00, 0x03, 0x02, 0x03, 0x04]);

    // 3. supported_groups (0x000A): x25519 (0x001D)
    exts.extend_from_slice(&[0x00, 0x0A, 0x00, 0x04, 0x00, 0x02, 0x00, 0x1D]);

    // 4. signature_algorithms (0x000D)
    exts.extend_from_slice(&[
        0x00, 0x0D, 0x00, 0x0E, 0x00, 0x0C,
        0x04, 0x03, // ecdsa_secp256r1_sha256
        0x08, 0x04, // rsa_pss_rsae_sha256
        0x04, 0x01, // rsa_pkcs1_sha256
        0x05, 0x03, // ecdsa_secp384r1_sha384
        0x08, 0x05, // rsa_pss_rsae_sha384
        0x05, 0x01, // rsa_pkcs1_sha384
    ]);

    // 5. key_share (0x0033): X25519 public key
    exts.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24, 0x00, 0x1D, 0x00, 0x20]);
    exts.extend_from_slice(x25519_pub);

    let mut body = Vec::with_capacity(80 + exts.len());
    body.extend_from_slice(&0x0303u16.to_be_bytes()); // legacy_version TLS 1.2
    body.extend_from_slice(random);
    body.push(32); // legacy_session_id len
    body.extend_from_slice(session_id);
    // TLS_CHACHA20_POLY1305_SHA256, TLS_AES_128_GCM_SHA256
    body.extend_from_slice(&[0x00, 0x04, 0x13, 0x03, 0x13, 0x01]);
    body.extend_from_slice(&[0x01, 0x00]); // legacy_compression_methods = null
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    let blen = body.len();
    let mut hs = Vec::with_capacity(4 + blen);
    hs.push(0x01); // ClientHello
    hs.push(((blen >> 16) & 0xFF) as u8);
    hs.push(((blen >> 8) & 0xFF) as u8);
    hs.push((blen & 0xFF) as u8);
    hs.extend_from_slice(&body);
    hs
}

fn wrap_tls_record(rec_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut rec = Vec::with_capacity(5 + payload.len());
    rec.push(rec_type);
    rec.extend_from_slice(&0x0303u16.to_be_bytes());
    rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    rec.extend_from_slice(payload);
    rec
}

fn read_tls_record(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    timeout_ms: u64,
    max_total: usize,
) -> Result<(u8, Vec<u8>), &'static str> {
    if buf.len() < 5 {
        stream.recv_into(buf, 5, timeout_ms, None, max_total)?;
    }
    if buf.len() < 5 {
        return Err("TLS: fin prematuro leyendo cabecera");
    }
    let rec_type = buf[0];
    let rec_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
    if rec_len > 18_432 {
        return Err("TLS: registro demasiado grande");
    }
    if buf.len() < 5 + rec_len {
        stream.recv_into(buf, 5 + rec_len, timeout_ms, None, max_total)?;
    }
    if buf.len() < 5 + rec_len {
        return Err("TLS: registro incompleto");
    }
    let payload = buf[5..5 + rec_len].to_vec();
    buf.drain(..5 + rec_len);
    Ok((rec_type, payload))
}

fn parse_server_hello(hs_msg: &[u8]) -> Result<([u8; 32], Suite), &'static str> {
    if hs_msg.len() < 42 || hs_msg[0] != 0x02 {
        return Err("TLS: ServerHello no válido");
    }
    let sid_len = hs_msg[38] as usize;
    let cipher_off = 39 + sid_len;
    if cipher_off + 5 > hs_msg.len() {
        return Err("TLS: ServerHello truncado");
    }
    let cipher = u16::from_be_bytes([hs_msg[cipher_off], hs_msg[cipher_off + 1]]);
    let suite = match cipher {
        0x1303 => Suite::ChaCha20,
        0x1301 => Suite::Aes128Gcm,
        _ => return Err("TLS: el servidor eligió un cifrado no ofrecido"),
    };
    let ext_len_off = cipher_off + 3;
    let ext_total = u16::from_be_bytes([hs_msg[ext_len_off], hs_msg[ext_len_off + 1]]) as usize;
    let mut pos = ext_len_off + 2;
    let end = (pos + ext_total).min(hs_msg.len());

    let mut peer_pub = None;
    let mut ver_ok = false;

    while pos + 4 <= end {
        let etype = u16::from_be_bytes([hs_msg[pos], hs_msg[pos + 1]]);
        let elen = u16::from_be_bytes([hs_msg[pos + 2], hs_msg[pos + 3]]) as usize;
        pos += 4;
        if pos + elen > end {
            break;
        }
        let edata = &hs_msg[pos..pos + elen];
        if etype == 0x002B && elen >= 2 {
            if u16::from_be_bytes([edata[0], edata[1]]) == 0x0304 {
                ver_ok = true;
            }
        } else if etype == 0x0033 && elen >= 36 {
            let grp = u16::from_be_bytes([edata[0], edata[1]]);
            let klen = u16::from_be_bytes([edata[2], edata[3]]) as usize;
            if grp == 0x001D && klen == 32 && 4 + 32 <= edata.len() {
                let mut k = [0u8; 32];
                k.copy_from_slice(&edata[4..36]);
                peer_pub = Some(k);
            }
        }
        pos += elen;
    }

    if !ver_ok {
        return Err("TLS: servidor no negoció TLS 1.3");
    }
    peer_pub.map(|k| (k, suite)).ok_or("TLS: sin clave X25519 del servidor")
}

/// TLS 1.3 Certificate message body -> the DER certificates, server's first.
fn parse_certificate_list(b: &[u8]) -> Option<Vec<Vec<u8>>> {
    let ctx_len = *b.first()? as usize;
    let mut p = 1 + ctx_len;
    if b.len() < p + 3 {
        return None;
    }
    let list_len = ((b[p] as usize) << 16) | ((b[p + 1] as usize) << 8) | b[p + 2] as usize;
    p += 3;
    let end = (p + list_len).min(b.len());
    let mut out = Vec::new();
    while p + 3 <= end {
        let len = ((b[p] as usize) << 16) | ((b[p + 1] as usize) << 8) | b[p + 2] as usize;
        p += 3;
        if p + len > end {
            return None;
        }
        out.push(b[p..p + len].to_vec());
        p += len;
        if p + 2 > end {
            break;
        }
        let ext_len = u16::from_be_bytes([b[p], b[p + 1]]) as usize;
        p += 2 + ext_len;
    }
    if out.is_empty() { None } else { Some(out) }
}

/// An established TLS 1.3 connection that can carry several HTTP/1.1 requests
/// (keep-alive), so a page with many resources on one host pays the TCP + TLS
/// handshake only once.
pub struct TlsConn {
    stream: TcpStream,
    raw_rx: Vec<u8>,
    c_ap_key: [u8; 32],
    c_ap_iv: [u8; 12],
    c_ap_seq: u64,
    s_ap_key: [u8; 32],
    s_ap_iv: [u8; 12],
    s_ap_seq: u64,
    suite: Suite,
    ip: [u8; 4],
    port: u16,
    host: alloc::string::String,
    last_used_ms: u64,
    /// False once the connection can no longer be reused (closed, error, unknown length).
    reusable: bool,
}

/// Idle connections kept for reuse (taken out while in use: the lock is never held during I/O,
/// since `SpinLock` disables interrupts and the network code waits with `hlt`).
static POOL: crate::memory::SpinLock<Vec<TlsConn>> = crate::memory::SpinLock::new(Vec::new());
const POOL_MAX: usize = 6;
/// Servers drop idle keep-alive connections after a few seconds; don't reuse older ones.
const POOL_IDLE_MS: u64 = 8_000;

impl TlsConn {
    /// TCP connect + full TLS 1.3 handshake.
    pub fn connect(dst_ip: [u8; 4], dst_port: u16, server_name: &str, timeout_ms: u64) -> Result<Self, &'static str> {
        let mut stream = TcpStream::connect(dst_ip, dst_port, timeout_ms)?;

        let mut random = [0u8; 32];
        let mut session_id = [0u8; 32];
        let mut privkey = [0u8; 32];
        fill_random(&mut random);
        fill_random(&mut session_id);
        fill_random(&mut privkey);
        let pubkey = x25519_public(&privkey);

        let ch_hs = build_client_hello(server_name, &random, &session_id, &pubkey);
        let mut transcript = Sha256::new();
        transcript.update(&ch_hs);

        let mut ch_rec = wrap_tls_record(0x16, &ch_hs);
        ch_rec[1] = 0x03;
        ch_rec[2] = 0x01; // legacy_record_version = TLS 1.0 in ClientHello
        stream.send(&ch_rec, timeout_ms)?;

        let mut raw_rx = Vec::with_capacity(16384);

        // Wait for ServerHello
        let (sh_type, sh_payload) = loop {
            let (rt, rp) = read_tls_record(&mut stream, &mut raw_rx, timeout_ms, 512 * 1024)?;
            if rt == 0x14 {
                continue; // skip middlebox ChangeCipherSpec
            }
            if rt == 0x15 {
                return Err("TLS: alerta del servidor antes de ServerHello");
            }
            break (rt, rp);
        };
        if sh_type != 0x16 {
            return Err("TLS: respuesta inicial inesperada");
        }

        let (peer_pub, suite) = parse_server_hello(&sh_payload)?;
        crate::serial_println!("[TLS] {}: {}", server_name, if suite == Suite::Aes128Gcm { "AES-128-GCM" } else { "ChaCha20-Poly1305" });
        transcript.update(&sh_payload);
        let ch_sh_hash = transcript.clone().finalize();

        // Key Schedule (RFC 8446 Section 7.1)
        let shared = x25519(&privkey, &peer_pub);
        let zero32 = [0u8; 32];
        let empty_hash = Sha256::digest(&[]);

        let early_secret = hkdf_extract(&zero32, &zero32);
        let derived1 = derive_secret(&early_secret, b"derived", &empty_hash);
        let hs_secret = hkdf_extract(&derived1, &shared);

        let c_hs_traffic = derive_secret(&hs_secret, b"c hs traffic", &ch_sh_hash);
        let s_hs_traffic = derive_secret(&hs_secret, b"s hs traffic", &ch_sh_hash);

        let (c_hs_key, c_hs_iv) = derive_traffic_key_iv(&c_hs_traffic, suite);
        let (s_hs_key, s_hs_iv) = derive_traffic_key_iv(&s_hs_traffic, suite);

        let derived2 = derive_secret(&hs_secret, b"derived", &empty_hash);
        let master_secret = hkdf_extract(&derived2, &zero32);

        // Decrypt server handshake messages until Server Finished (0x14)
        let mut s_hs_seq = 0u64;
        let mut hs_buf = Vec::new();
        let mut got_server_finished = false;
        // Server authentication: the certificate chain and the handshake signature.
        let mut leaf_key: Option<super::x509::PublicKey> = None;
        let mut server_authenticated = false;

        while !got_server_finished {
            let (rt, rp) = read_tls_record(&mut stream, &mut raw_rx, timeout_ms, 512 * 1024)?;
            if rt == 0x14 {
                continue;
            }
            if rt == 0x15 {
                return Err("TLS: alerta durante handshake");
            }
            if rt != 0x17 {
                return Err("TLS: registro no cifrado durante handshake");
            }

            let aad = [0x17, 0x03, 0x03, (rp.len() >> 8) as u8, (rp.len() & 0xFF) as u8];
            let nonce = record_nonce(&s_hs_iv, s_hs_seq);
            s_hs_seq += 1;

            let mut pt = suite.open(&s_hs_key, &nonce, &aad, &rp)
                .ok_or("TLS: fallo verificando etiqueta AEAD en handshake")?;

            while matches!(pt.last(), Some(&0)) {
                pt.pop();
            }
            let Some(inner_type) = pt.pop() else {
                continue;
            };
            if inner_type == 0x15 {
                return Err("TLS: servidor cerró conexión en handshake");
            }
            if inner_type != 0x16 {
                continue;
            }
            hs_buf.extend_from_slice(&pt);

            while hs_buf.len() >= 4 {
                let msg_len = ((hs_buf[1] as usize) << 16) | ((hs_buf[2] as usize) << 8) | (hs_buf[3] as usize);
                if hs_buf.len() < 4 + msg_len {
                    break;
                }
                let msg = hs_buf[..4 + msg_len].to_vec();
                hs_buf.drain(..4 + msg_len);

                if msg[0] == 0x0B {
                    // Certificate: verify the chain up to a trusted root, for this host name.
                    let chain = parse_certificate_list(&msg[4..]).ok_or("TLS: mensaje Certificate no válido")?;
                    match super::x509::verify_chain(&chain, server_name, super::cookies::now()) {
                        Ok(k) => leaf_key = Some(k),
                        Err(e) => {
                            crate::serial_println!("[TLS] {}: certificado rechazado: {}", server_name, e);
                            return Err(e);
                        }
                    }
                    transcript.update(&msg);
                    continue;
                }
                if msg[0] == 0x0F {
                    // CertificateVerify: the server proves it holds the certificate's private key.
                    let key = leaf_key.as_ref().ok_or("TLS: firma sin certificado")?;
                    if msg.len() < 8 {
                        return Err("TLS: CertificateVerify no válido");
                    }
                    let scheme = u16::from_be_bytes([msg[4], msg[5]]);
                    let sig_len = u16::from_be_bytes([msg[6], msg[7]]) as usize;
                    if msg.len() < 8 + sig_len {
                        return Err("TLS: CertificateVerify truncado");
                    }
                    let th = transcript.clone().finalize();
                    if !super::x509::verify_handshake_signature(key, scheme, &th, &msg[8..8 + sig_len]) {
                        crate::serial_println!("[TLS] {}: firma del servidor inválida (esquema {:#06x})", server_name, scheme);
                        return Err("la firma del servidor no es válida");
                    }
                    server_authenticated = true;
                    transcript.update(&msg);
                    continue;
                }
                if msg[0] == 0x14 {
                    if !server_authenticated {
                        return Err("TLS: el servidor no se ha identificado con un certificado");
                    }
                    // Verify Server Finished (HMAC-SHA256)
                    let pre_fin_hash = transcript.clone().finalize();
                    let s_fin_key = hkdf_expand_label(&s_hs_traffic, b"finished", &[], 32);
                    let mut fk = [0u8; 32];
                    fk.copy_from_slice(&s_fin_key);
                    let expected = hmac_sha256(&fk, &pre_fin_hash);
                    if msg_len != 32 || msg[4..36] != expected {
                        return Err("TLS: firma Finished del servidor inválida");
                    }
                    transcript.update(&msg);
                    got_server_finished = true;
                    break;
                } else {
                    transcript.update(&msg);
                }
            }
        }

        let hs_full_hash = transcript.finalize();
        let c_ap_traffic = derive_secret(&master_secret, b"c ap traffic", &hs_full_hash);
        let s_ap_traffic = derive_secret(&master_secret, b"s ap traffic", &hs_full_hash);
        let (c_ap_key, c_ap_iv) = derive_traffic_key_iv(&c_ap_traffic, suite);
        let (s_ap_key, s_ap_iv) = derive_traffic_key_iv(&s_ap_traffic, suite);

        // Dummy ChangeCipherSpec + encrypted client Finished
        let c_fin_key_v = hkdf_expand_label(&c_hs_traffic, b"finished", &[], 32);
        let mut c_fin_key = [0u8; 32];
        c_fin_key.copy_from_slice(&c_fin_key_v);
        let c_verify = hmac_sha256(&c_fin_key, &hs_full_hash);

        let mut c_fin_inner = Vec::with_capacity(37);
        c_fin_inner.extend_from_slice(&[0x14, 0x00, 0x00, 0x20]);
        c_fin_inner.extend_from_slice(&c_verify);
        c_fin_inner.push(0x16); // inner content type = Handshake

        let fin_ct_len = c_fin_inner.len() + 16;
        let fin_aad = [0x17, 0x03, 0x03, (fin_ct_len >> 8) as u8, (fin_ct_len & 0xFF) as u8];
        let fin_ct = suite.seal(&c_hs_key, &record_nonce(&c_hs_iv, 0), &fin_aad, &c_fin_inner);

        let mut flight = Vec::with_capacity(6 + 5 + fin_ct.len());
        flight.extend_from_slice(&[0x14, 0x03, 0x03, 0x00, 0x01, 0x01]);
        flight.extend_from_slice(&wrap_tls_record(0x17, &fin_ct));
        stream.send(&flight, timeout_ms)?;

        Ok(Self {
            stream,
            raw_rx,
            c_ap_key,
            c_ap_iv,
            c_ap_seq: 0,
            s_ap_key,
            s_ap_iv,
            s_ap_seq: 0,
            suite,
            ip: dst_ip,
            port: dst_port,
            host: alloc::string::String::from(server_name),
            last_used_ms: timer::uptime_ms(),
            reusable: true,
        })
    }

    /// Sends one HTTP request and reads its response. After it, `reusable` says whether the
    /// connection may carry another request.
    pub fn request(&mut self, req_bytes: &[u8], timeout_ms: u64, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
        // Fragment the request across <=16 KiB TLS ApplicationData records
        let mut flight = Vec::with_capacity(req_bytes.len() + 64);
        let mut req_off = 0usize;
        while req_off < req_bytes.len() {
            let take = (req_bytes.len() - req_off).min(14000);
            let mut inner = Vec::with_capacity(take + 1);
            inner.extend_from_slice(&req_bytes[req_off..req_off + take]);
            inner.push(0x17); // inner type = ApplicationData

            let ct_len = inner.len() + 16;
            let aad = [0x17, 0x03, 0x03, (ct_len >> 8) as u8, (ct_len & 0xFF) as u8];
            let nonce = record_nonce(&self.c_ap_iv, self.c_ap_seq);
            self.c_ap_seq += 1;
            let ct = self.suite.seal(&self.c_ap_key, &nonce, &aad, &inner);
            flight.extend_from_slice(&wrap_tls_record(0x17, &ct));
            req_off += take;
        }
        if let Err(e) = self.stream.send(&flight, timeout_ms) {
            self.reusable = false;
            return Err(e);
        }

        // Receive and decrypt the HTTPS response
        let mut out = Vec::new();
        let deadline = timer::uptime_ms() + timeout_ms;
        let mut last_data_ms = timer::uptime_ms();
        let mut complete = false;
        let raw_rx = &mut self.raw_rx;
        let stream = &mut self.stream;

        while out.len() < max_bytes && timer::uptime_ms() < deadline {
            if raw_rx.len() < 5 {
                if stream.is_closed() {
                    break;
                }
                let rem = deadline.saturating_sub(timer::uptime_ms());
                // After the first data, 1.2 s of silence ends a response without a known length.
                let wait = if out.is_empty() { rem } else { rem.min(1200) };
                let _ = stream.recv_into(raw_rx, 5, wait, None, max_bytes + 32768);
                if raw_rx.len() < 5 {
                    if !out.is_empty() || stream.is_closed() {
                        break;
                    }
                    if timer::uptime_ms().saturating_sub(last_data_ms) >= timeout_ms {
                        break;
                    }
                    continue;
                }
            }

            let rec_type = raw_rx[0];
            let rec_len = u16::from_be_bytes([raw_rx[3], raw_rx[4]]) as usize;
            if rec_len > 18_432 {
                break;
            }
            if raw_rx.len() < 5 + rec_len {
                let rem = deadline.saturating_sub(timer::uptime_ms());
                let _ = stream.recv_into(raw_rx, 5 + rec_len, rem, None, max_bytes + 65536);
                if raw_rx.len() < 5 + rec_len {
                    break;
                }
            }

            let rp = raw_rx[5..5 + rec_len].to_vec();
            raw_rx.drain(..5 + rec_len);

            if rec_type == 0x15 {
                break;
            }
            if rec_type == 0x14 {
                continue;
            }
            if rec_type != 0x17 {
                continue;
            }

            let aad = [0x17, 0x03, 0x03, (rp.len() >> 8) as u8, (rp.len() & 0xFF) as u8];
            let nonce = record_nonce(&self.s_ap_iv, self.s_ap_seq);
            self.s_ap_seq += 1;

            let Some(mut pt) = self.suite.open(&self.s_ap_key, &nonce, &aad, &rp) else {
                self.reusable = false;
                return if out.is_empty() { Err("TLS: error descifrando datos de aplicación") } else { Ok(out) };
            };

            while matches!(pt.last(), Some(&0)) {
                pt.pop();
            }
            let Some(inner_type) = pt.pop() else {
                continue;
            };

            match inner_type {
                0x17 => {
                    let space = max_bytes.saturating_sub(out.len());
                    let take = pt.len().min(space);
                    out.extend_from_slice(&pt[..take]);
                    last_data_ms = timer::uptime_ms();
                    // Whole response received: don't wait for the server to close.
                    if super::http::response_complete(&out) {
                        complete = true;
                        break;
                    }
                }
                0x15 => break, // close_notify alert
                _ => {}        // post-handshake NewSessionTicket (0x16), etc.
            }
        }

        self.last_used_ms = timer::uptime_ms();
        // Reuse only after a cleanly delimited response with the connection still open.
        if !complete || self.stream.is_closed() || out.len() >= max_bytes || response_wants_close(&out) {
            self.reusable = false;
        }
        if out.is_empty() {
            self.reusable = false;
            Err("TLS: sin respuesta HTTPS")
        } else {
            Ok(out)
        }
    }
}

/// True if the response headers say `Connection: close`.
fn response_wants_close(raw: &[u8]) -> bool {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(raw.len().min(8192));
    let hdr = core::str::from_utf8(&raw[..end]).unwrap_or("");
    hdr.lines().any(|l| {
        l.split_once(':')
            .map(|(k, v)| k.trim().eq_ignore_ascii_case("connection") && v.to_ascii_lowercase().contains("close"))
            .unwrap_or(false)
    })
}

/// Takes an idle pooled connection for this server, if one is fresh enough.
fn pool_take(ip: [u8; 4], port: u16, host: &str) -> Option<TlsConn> {
    let now = timer::uptime_ms();
    let mut pool = POOL.lock();
    // Forget connections the server has most likely closed by now.
    let mut stale: Vec<TlsConn> = Vec::new();
    let mut i = 0;
    while i < pool.len() {
        if now.saturating_sub(pool[i].last_used_ms) > POOL_IDLE_MS {
            stale.push(pool.remove(i));
        } else {
            i += 1;
        }
    }
    let found = pool
        .iter()
        .position(|c| c.ip == ip && c.port == port && c.host.eq_ignore_ascii_case(host))
        .map(|i| pool.remove(i));
    drop(pool);
    // Dropping sends FIN; do it without the lock held.
    drop(stale);
    found
}

fn pool_put(conn: TlsConn) {
    if !conn.reusable {
        return;
    }
    let mut pool = POOL.lock();
    let evicted = if pool.len() >= POOL_MAX { Some(pool.remove(0)) } else { None };
    pool.push(conn);
    drop(pool);
    drop(evicted);
}

/// Performs an HTTPS request over TLS 1.3. With `keep_alive`, reuses a pooled connection to
/// the same server when possible (retrying once on a fresh connection if the pooled one had
/// been closed by the server) and returns the connection to the pool afterwards.
pub fn tls_request_ka(
    dst_ip: [u8; 4],
    dst_port: u16,
    server_name: &str,
    req_bytes: &[u8],
    timeout_ms: u64,
    max_bytes: usize,
    keep_alive: bool,
) -> Result<Vec<u8>, &'static str> {
    if keep_alive {
        if let Some(mut conn) = pool_take(dst_ip, dst_port, server_name) {
            // A short wait for the first byte: a dead pooled connection should fail fast.
            match conn.request(req_bytes, timeout_ms.min(4_000), max_bytes) {
                Ok(out) => {
                    pool_put(conn);
                    return Ok(out);
                }
                Err(_) => {
                    // Server had closed it: fall through to a new connection.
                }
            }
        }
    }
    let mut conn = TlsConn::connect(dst_ip, dst_port, server_name, timeout_ms)?;
    match conn.request(req_bytes, timeout_ms, max_bytes) {
        Ok(out) => {
            if keep_alive {
                pool_put(conn);
            }
            Ok(out)
        }
        Err(first_error)
            if keep_alive
                && matches!(first_error, "TLS: registro incompleto" | "TLS: sin respuesta HTTPS") =>
        {
            // Some servers or virtual network paths truncate an otherwise valid TLS stream.
            // Retry an idempotent request once on a clean connection; never weaken certificate
            // checks or reuse the damaged TLS state.
            drop(conn);
            let retry_timeout = timeout_ms.min(8_000);
            let mut retry = TlsConn::connect(dst_ip, dst_port, server_name, retry_timeout)
                .map_err(|_| first_error)?;
            match retry.request(req_bytes, retry_timeout, max_bytes) {
                Ok(out) => {
                    pool_put(retry);
                    Ok(out)
                }
                Err(_) => Err(first_error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Performs a native bare-metal TLS 1.3 request-response over a new connection.
pub fn tls_request(
    dst_ip: [u8; 4],
    dst_port: u16,
    server_name: &str,
    req_bytes: &[u8],
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    tls_request_ka(dst_ip, dst_port, server_name, req_bytes, timeout_ms, max_bytes, false)
}
