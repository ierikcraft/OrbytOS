//! ECDSA signature verification on NIST P-256 and P-384 (the curves web certificates use).
//! Points use Jacobian coordinates with field elements in Montgomery form.

use alloc::vec::Vec;
use core::cmp::Ordering;

use super::bignum::{self, Limbs, Mont};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Curve {
    P256,
    P384,
}

struct Params {
    p: &'static str,
    n: &'static str,
    b: &'static str,
    gx: &'static str,
    gy: &'static str,
    bytes: usize,
}

const P256: Params = Params {
    p: "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
    n: "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
    b: "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
    gx: "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
    gy: "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
    bytes: 32,
};

const P384: Params = Params {
    p: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
    n: "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
    b: "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
    gx: "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
    gy: "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
    bytes: 48,
};

fn hex(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let v = |c: u8| match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    };
    (0..b.len() / 2).map(|i| v(b[2 * i]) << 4 | v(b[2 * i + 1])).collect()
}

/// A point in Jacobian coordinates (Montgomery field elements); z = 0 is infinity.
#[derive(Clone)]
struct Jac {
    x: Limbs,
    y: Limbs,
    z: Limbs,
}

struct Field<'a> {
    m: &'a Mont,
}

impl<'a> Field<'a> {
    fn mul(&self, a: &[u32], b: &[u32]) -> Limbs {
        self.m.mul(a, b)
    }
    fn sq(&self, a: &[u32]) -> Limbs {
        self.m.mul(a, a)
    }
    fn add(&self, a: &[u32], b: &[u32]) -> Limbs {
        self.m.add(a, b)
    }
    fn sub(&self, a: &[u32], b: &[u32]) -> Limbs {
        self.m.sub(a, b)
    }
    fn dbl(&self, a: &[u32]) -> Limbs {
        self.m.add(a, a)
    }

    fn is_inf(p: &Jac) -> bool {
        bignum::is_zero(&p.z)
    }

    /// Point doubling for a = -3 (dbl-2001-b).
    fn double(&self, p: &Jac) -> Jac {
        if Self::is_inf(p) || bignum::is_zero(&p.y) {
            return Jac { x: p.x.clone(), y: p.y.clone(), z: alloc::vec![0; p.z.len()] };
        }
        let delta = self.sq(&p.z);
        let gamma = self.sq(&p.y);
        let beta = self.mul(&p.x, &gamma);
        let t1 = self.sub(&p.x, &delta);
        let t2 = self.add(&p.x, &delta);
        let t3 = self.mul(&t1, &t2);
        let alpha = self.add(&self.dbl(&t3), &t3);
        let beta4 = self.dbl(&self.dbl(&beta));
        let x3 = self.sub(&self.sq(&alpha), &self.dbl(&beta4));
        let yz = self.add(&p.y, &p.z);
        let z3 = self.sub(&self.sub(&self.sq(&yz), &gamma), &delta);
        let g2 = self.sq(&gamma);
        let g2_8 = self.dbl(&self.dbl(&self.dbl(&g2)));
        let y3 = self.sub(&self.mul(&alpha, &self.sub(&beta4, &x3)), &g2_8);
        Jac { x: x3, y: y3, z: z3 }
    }

    /// General point addition (add-2007-bl).
    fn add_pts(&self, p: &Jac, q: &Jac) -> Jac {
        if Self::is_inf(p) {
            return q.clone();
        }
        if Self::is_inf(q) {
            return p.clone();
        }
        let z1z1 = self.sq(&p.z);
        let z2z2 = self.sq(&q.z);
        let u1 = self.mul(&p.x, &z2z2);
        let u2 = self.mul(&q.x, &z1z1);
        let s1 = self.mul(&self.mul(&p.y, &q.z), &z2z2);
        let s2 = self.mul(&self.mul(&q.y, &p.z), &z1z1);
        let h = self.sub(&u2, &u1);
        let r0 = self.sub(&s2, &s1);
        if bignum::is_zero(&h) {
            if bignum::is_zero(&r0) {
                return self.double(p);
            }
            return Jac { x: p.x.clone(), y: p.y.clone(), z: alloc::vec![0; p.z.len()] };
        }
        let i = self.sq(&self.dbl(&h));
        let j = self.mul(&h, &i);
        let r = self.dbl(&r0);
        let v = self.mul(&u1, &i);
        let x3 = self.sub(&self.sub(&self.sq(&r), &j), &self.dbl(&v));
        let y3 = self.sub(&self.mul(&r, &self.sub(&v, &x3)), &self.dbl(&self.mul(&s1, &j)));
        let zz = self.add(&p.z, &q.z);
        let z3 = self.mul(&self.sub(&self.sub(&self.sq(&zz), &z1z1), &z2z2), &h);
        Jac { x: x3, y: y3, z: z3 }
    }
}

/// `k` times a point of P-256 (X || Y), or times its generator. `None` for a point off the curve.
/// Not constant-time: only for keys used once, as Bluetooth pairing does.
pub fn p256_mul(k: &[u8; 32], point: Option<&[u8; 64]>) -> Option<[u8; 64]> {
    let n = 8;
    let m = Mont::new(&bignum::from_be(&hex(P256.p), n))?;
    let f = Field { m: &m };
    let prime = bignum::from_be(&hex(P256.p), n);
    let (x, y) = match point {
        Some(q) => (bignum::from_be(&q[..32], n), bignum::from_be(&q[32..], n)),
        None => (bignum::from_be(&hex(P256.gx), n), bignum::from_be(&hex(P256.gy), n)),
    };
    if bignum::cmp(&x, &prime) != Ordering::Less || bignum::cmp(&y, &prime) != Ordering::Less {
        return None;
    }
    let (x, y) = (m.to_mont(&x), m.to_mont(&y));
    // y² = x³ - 3x + b
    let b = m.to_mont(&bignum::from_be(&hex(P256.b), n));
    let three = f.add(&f.dbl(&x), &x);
    if f.sq(&y) != f.add(&f.sub(&f.mul(&f.sq(&x), &x), &three), &b) {
        return None;
    }
    let q = Jac { x, y, z: m.one() };
    let mut r = [Jac { x: m.one(), y: m.one(), z: alloc::vec![0; n] }, q];
    let k = bignum::from_be(k, n);
    for i in (0..256).rev() {
        let bit = bignum::bit(&k, i) as usize;
        r[1 - bit] = f.add_pts(&r[0], &r[1]);
        r[bit] = f.double(&r[bit]);
    }
    if Field::is_inf(&r[0]) {
        return None;
    }
    let zi = m.inv_prime(&r[0].z);
    let zi2 = f.sq(&zi);
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&bignum::to_be(&m.from_mont(&f.mul(&r[0].x, &zi2)), 32));
    out[32..].copy_from_slice(&bignum::to_be(&m.from_mont(&f.mul(&r[0].y, &f.mul(&zi2, &zi))), 32));
    Some(out)
}

/// Verifies an ECDSA signature. `hash` is the message digest, `pubkey` the uncompressed
/// point (0x04 || X || Y), `r`/`s` the big-endian signature integers.
pub fn verify(curve: Curve, pubkey: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
    let prm = match curve {
        Curve::P256 => &P256,
        Curve::P384 => &P384,
    };
    let nb = prm.bytes;
    if pubkey.len() != 1 + 2 * nb || pubkey[0] != 0x04 {
        return false;
    }
    let limbs = nb / 4;
    let p = bignum::from_be(&hex(prm.p), limbs);
    let n = bignum::from_be(&hex(prm.n), limbs);
    let (Some(fp), Some(fnn)) = (Mont::new(&p), Mont::new(&n)) else {
        return false;
    };
    let r = bignum::from_be(r, limbs);
    let s = bignum::from_be(s, limbs);
    if r.len() > limbs || s.len() > limbs {
        return false;
    }
    if bignum::is_zero(&r) || bignum::is_zero(&s) || bignum::cmp(&r, &n) != Ordering::Less || bignum::cmp(&s, &n) != Ordering::Less {
        return false;
    }
    // e = leftmost bits of the hash (as many as the order has)
    let h = if hash.len() > nb { &hash[..nb] } else { hash };
    let e = bignum::from_be(h, limbs);

    // Public key point; check it lies on the curve (y² = x³ - 3x + b)
    let qx = bignum::from_be(&pubkey[1..1 + nb], limbs);
    let qy = bignum::from_be(&pubkey[1 + nb..], limbs);
    if bignum::cmp(&qx, &p) != Ordering::Less || bignum::cmp(&qy, &p) != Ordering::Less {
        return false;
    }
    let f = Field { m: &fp };
    let xm = fp.to_mont(&qx);
    let ym = fp.to_mont(&qy);
    let bm = fp.to_mont(&bignum::from_be(&hex(prm.b), limbs));
    let lhs = f.sq(&ym);
    let x3 = f.mul(&f.sq(&xm), &xm);
    let three_x = f.add(&f.dbl(&xm), &xm);
    let rhs = f.add(&f.sub(&x3, &three_x), &bm);
    if bignum::cmp(&lhs, &rhs) != Ordering::Equal {
        return false;
    }

    // w = s^-1, u1 = e·w, u2 = r·w (mod n)
    let sm = fnn.to_mont(&s);
    let w = fnn.inv_prime(&sm);
    let u1 = fnn.from_mont(&fnn.mul(&fnn.to_mont(&e), &w));
    let u2 = fnn.from_mont(&fnn.mul(&fnn.to_mont(&r), &w));

    // X = u1·G + u2·Q (Shamir's trick)
    let one = fp.one();
    let g = Jac {
        x: fp.to_mont(&bignum::from_be(&hex(prm.gx), limbs)),
        y: fp.to_mont(&bignum::from_be(&hex(prm.gy), limbs)),
        z: one.clone(),
    };
    let q = Jac { x: xm, y: ym, z: one };
    let gq = f.add_pts(&g, &q);
    let mut acc = Jac { x: g.x.clone(), y: g.y.clone(), z: alloc::vec![0; limbs] };
    let top = bignum::bits(&u1).max(bignum::bits(&u2));
    for i in (0..top).rev() {
        acc = f.double(&acc);
        match (bignum::bit(&u1, i), bignum::bit(&u2, i)) {
            (true, true) => acc = f.add_pts(&acc, &gq),
            (true, false) => acc = f.add_pts(&acc, &g),
            (false, true) => acc = f.add_pts(&acc, &q),
            _ => {}
        }
    }
    if Field::is_inf(&acc) {
        return false;
    }
    // affine x = X / Z²
    let zinv = fp.inv_prime(&acc.z);
    let x_aff = fp.from_mont(&f.mul(&acc.x, &f.sq(&zinv)));
    // compare x mod n with r
    let xr = fnn.reduce(&x_aff);
    bignum::cmp(&xr, &r) == Ordering::Equal
}
