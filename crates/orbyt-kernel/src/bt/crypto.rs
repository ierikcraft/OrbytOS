//! The functions of Bluetooth LE pairing (Core specification, volume 3, part H, 2.2).
//! Everything here is big-endian, as the specification writes it; the air is little-endian.

pub type Aes = fn(key: &[u8; 16], block: &mut [u8; 16]);

pub struct Crypto {
    pub aes: Aes,
}

fn xor(a: &[u8; 16], b: &[u8; 16]) -> [u8; 16] {
    core::array::from_fn(|i| a[i] ^ b[i])
}

fn join<const N: usize>(parts: &[&[u8]]) -> [u8; N] {
    let mut out = [0; N];
    let mut at = 0;
    for p in parts {
        out[at..at + p.len()].copy_from_slice(p);
        at += p.len();
    }
    debug_assert!(at == N);
    out
}

impl Crypto {
    fn e(&self, key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
        let mut b = *block;
        (self.aes)(key, &mut b);
        b
    }

    /// AES-CMAC (RFC 4493).
    pub fn cmac(&self, key: &[u8; 16], m: &[u8]) -> [u8; 16] {
        let twice = |b: [u8; 16]| {
            let v = u128::from_be_bytes(b);
            (v << 1 ^ if v >> 127 != 0 { 0x87 } else { 0 }).to_be_bytes()
        };
        let k1 = twice(self.e(key, &[0; 16]));
        let whole = !m.is_empty() && m.len() % 16 == 0;
        let head = if whole { m.len() - 16 } else { m.len() / 16 * 16 };
        let mut last = [0u8; 16];
        let rest = &m[head..];
        last[..rest.len()].copy_from_slice(rest);
        let last = if whole {
            xor(&last, &k1)
        } else {
            last[rest.len()] = 0x80;
            xor(&last, &twice(k1))
        };
        let mut x = [0u8; 16];
        for b in m[..head].chunks_exact(16) {
            x = self.e(key, &xor(&x, b.try_into().unwrap()));
        }
        self.e(key, &xor(&x, &last))
    }

    /// Commitment to a random number.
    pub fn f4(&self, u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], z: u8) -> [u8; 16] {
        self.cmac(x, &join::<65>(&[u, v, &[z]]))
    }

    /// (MacKey, LTK). `a1`, `a2`: address type and address.
    pub fn f5(&self, w: &[u8; 32], n1: &[u8; 16], n2: &[u8; 16], a1: &[u8; 7], a2: &[u8; 7]) -> ([u8; 16], [u8; 16]) {
        const SALT: [u8; 16] = [0x6C, 0x88, 0x83, 0x91, 0xAA, 0xF5, 0xA5, 0x38, 0x60, 0x37, 0x0B, 0xDB, 0x5A, 0x60, 0x83, 0xBE];
        let t = self.cmac(&SALT, w);
        let part = |i: u8| self.cmac(&t, &join::<53>(&[&[i], b"btle", n1, n2, a1, a2, &[1, 0]]));
        (part(0), part(1))
    }

    pub fn f6(&self, w: &[u8; 16], n1: &[u8; 16], n2: &[u8; 16], r: &[u8; 16], io: &[u8; 3], a1: &[u8; 7], a2: &[u8; 7]) -> [u8; 16] {
        self.cmac(w, &join::<65>(&[n1, n2, r, io, a1, a2]))
    }

    /// Whether a private address that changes was made with this device's identity key.
    pub fn resolves(&self, irk: &[u8; 16], addr: &[u8; 6]) -> bool {
        let hash = self.e(irk, &join::<16>(&[&[0; 13], &addr[..3]]));
        addr[0] >> 6 == 1 && hash[13..] == addr[3..]
    }

    /// Confirmation of the older pairing. `preq` and `pres` as sent, first byte last.
    pub fn c1(&self, k: &[u8; 16], r: &[u8; 16], preq: &[u8; 7], pres: &[u8; 7], a1: &[u8; 7], a2: &[u8; 7]) -> [u8; 16] {
        let p1 = join::<16>(&[pres, preq, &[a2[0], a1[0]]]);
        let p2 = join::<16>(&[&[0; 4], &a1[1..], &a2[1..]]);
        self.e(k, &xor(&self.e(k, &xor(r, &p1)), &p2))
    }

    pub fn s1(&self, k: &[u8; 16], r1: &[u8; 16], r2: &[u8; 16]) -> [u8; 16] {
        self.e(k, &join::<16>(&[&r1[8..], &r2[8..]]))
    }
}
