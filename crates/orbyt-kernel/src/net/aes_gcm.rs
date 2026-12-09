//! AES (FIPS 197) and the GCM authenticated mode (NIST SP 800-38D), for the TLS 1.3
//! TLS_AES_128_GCM_SHA256 suite that every TLS 1.3 server must support.

use alloc::vec::Vec;

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

#[inline(always)]
fn xtime(b: u8) -> u8 {
    (b << 1) ^ (((b >> 7) & 1) * 0x1b)
}

/// An expanded AES-128 or AES-256 key.
#[derive(Clone)]
pub struct Aes {
    rk: [[u8; 16]; 15],
    rounds: usize,
}

impl Aes {
    pub fn new(key: &[u8]) -> Aes {
        let nk = key.len() / 4; // 4 or 8 words
        let rounds = nk + 6;
        let total = 4 * (rounds + 1);
        let mut w = [[0u8; 4]; 60];
        for i in 0..nk {
            w[i].copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        let mut rcon = 1u8;
        for i in nk..total {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = [SBOX[t[1] as usize] ^ rcon, SBOX[t[2] as usize], SBOX[t[3] as usize], SBOX[t[0] as usize]];
                rcon = xtime(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = [SBOX[t[0] as usize], SBOX[t[1] as usize], SBOX[t[2] as usize], SBOX[t[3] as usize]];
            }
            for j in 0..4 {
                w[i][j] = w[i - nk][j] ^ t[j];
            }
        }
        let mut rk = [[0u8; 16]; 15];
        for r in 0..=rounds {
            for c in 0..4 {
                rk[r][4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
            }
        }
        Aes { rk, rounds }
    }

    pub fn encrypt_block(&self, block: &mut [u8; 16]) {
        let s = block;
        for i in 0..16 {
            s[i] ^= self.rk[0][i];
        }
        for round in 1..=self.rounds {
            // SubBytes + ShiftRows (state is column-major: byte index = 4*col + row)
            let mut t = [0u8; 16];
            for c in 0..4 {
                for r in 0..4 {
                    t[4 * c + r] = SBOX[s[4 * ((c + r) % 4) + r] as usize];
                }
            }
            if round != self.rounds {
                // MixColumns
                for c in 0..4 {
                    let a0 = t[4 * c];
                    let a1 = t[4 * c + 1];
                    let a2 = t[4 * c + 2];
                    let a3 = t[4 * c + 3];
                    let all = a0 ^ a1 ^ a2 ^ a3;
                    t[4 * c] = a0 ^ all ^ xtime(a0 ^ a1);
                    t[4 * c + 1] = a1 ^ all ^ xtime(a1 ^ a2);
                    t[4 * c + 2] = a2 ^ all ^ xtime(a2 ^ a3);
                    t[4 * c + 3] = a3 ^ all ^ xtime(a3 ^ a0);
                }
            }
            for i in 0..16 {
                s[i] = t[i] ^ self.rk[round][i];
            }
        }
    }
}

/// GF(2^128) multiplication in GCM's bit order.
fn gf_mul(x: u128, y: u128) -> u128 {
    const R: u128 = 0xE1 << 120;
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        v = if v & 1 == 1 { (v >> 1) ^ R } else { v >> 1 };
    }
    z
}

/// GHASH with a 4-bit multiplication table for H (Shoup's method): 32 table lookups per block.
struct Ghash {
    table: [u128; 16],
    acc: u128,
}

impl Ghash {
    fn new(h: u128) -> Ghash {
        // table[i] = (i as a 4-bit polynomial, MSB first) · H
        let mut table = [0u128; 16];
        for i in 0..16usize {
            table[i] = gf_mul((i as u128) << 124, h);
        }
        Ghash { table, acc: 0 }
    }

    fn mul_h(&self, x: u128) -> u128 {
        // Process 4 bits at a time from the least significant nibble, Horner style:
        // z = z·x^4 + nibble·H, reducing with the precomputed REM table.
        const REM: [u128; 16] = {
            let mut t = [0u128; 16];
            let mut i = 0;
            while i < 16 {
                // multiplying by x^4 shifts 4 bits off the right; each lost bit j (value 1<<j)
                // feeds back R >> (3 - j).
                let mut r = 0u128;
                let mut j = 0;
                while j < 4 {
                    if (i >> j) & 1 == 1 {
                        r ^= (0xE1u128 << 120) >> (3 - j);
                    }
                    j += 1;
                }
                t[i] = r;
                i += 1;
            }
            t
        };
        let mut z = 0u128;
        for k in 0..32 {
            let nib = ((x >> (4 * k)) & 0xF) as usize;
            if k > 0 {
                let low = (z & 0xF) as usize;
                z = (z >> 4) ^ REM[low];
            }
            z ^= self.table[nib];
        }
        z
    }

    fn update(&mut self, data: &[u8]) {
        for chunk in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            self.acc = self.mul_h(self.acc ^ u128::from_be_bytes(b));
        }
    }
}

pub struct AesGcm {
    aes: Aes,
    h: u128,
}

impl AesGcm {
    pub fn new(key: &[u8]) -> AesGcm {
        let aes = Aes::new(key);
        let mut zero = [0u8; 16];
        aes.encrypt_block(&mut zero);
        AesGcm { aes, h: u128::from_be_bytes(zero) }
    }

    fn ctr_xor(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let mut ctr = 2u32;
        for chunk in data.chunks_mut(16) {
            let mut block = [0u8; 16];
            block[..12].copy_from_slice(nonce);
            block[12..].copy_from_slice(&ctr.to_be_bytes());
            self.aes.encrypt_block(&mut block);
            for (d, k) in chunk.iter_mut().zip(block.iter()) {
                *d ^= *k;
            }
            ctr = ctr.wrapping_add(1);
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut g = Ghash::new(self.h);
        g.update(aad);
        g.update(ct);
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lens[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
        g.update(&lens);
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        self.aes.encrypt_block(&mut j0);
        (g.acc ^ u128::from_be_bytes(j0)).to_be_bytes()
    }

    /// Encrypts `pt`; returns ciphertext || 16-byte tag.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
        let mut out = pt.to_vec();
        self.ctr_xor(nonce, &mut out);
        let t = self.tag(nonce, aad, &out);
        out.extend_from_slice(&t);
        out
    }

    /// Verifies and decrypts ciphertext || tag.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], ct_tag: &[u8]) -> Option<Vec<u8>> {
        if ct_tag.len() < 16 {
            return None;
        }
        let (ct, tag) = ct_tag.split_at(ct_tag.len() - 16);
        let expect = self.tag(nonce, aad, ct);
        let mut diff = 0u8;
        for i in 0..16 {
            diff |= expect[i] ^ tag[i];
        }
        if diff != 0 {
            return None;
        }
        let mut pt = ct.to_vec();
        self.ctr_xor(nonce, &mut pt);
        Some(pt)
    }
}
