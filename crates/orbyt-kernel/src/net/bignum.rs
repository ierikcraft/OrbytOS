//! Multi-precision arithmetic for public-key signature verification (RSA, ECDSA).
//!
//! Numbers are little-endian `u32` limbs. Modular multiplication uses Montgomery's method
//! (CIOS), so a fixed modulus (an RSA key, a curve prime, a group order) never needs a
//! long division. Only verification is done here: no secret data, so constant time is not
//! required.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

pub type Limbs = Vec<u32>;

/// Big-endian bytes -> limbs (`len` limbs, or just enough when `len` is 0).
pub fn from_be(bytes: &[u8], len: usize) -> Limbs {
    let mut b = bytes;
    while b.len() > 1 && b[0] == 0 {
        b = &b[1..];
    }
    let need = (b.len() + 3) / 4;
    let n = if len == 0 { need.max(1) } else { len.max(need) };
    let mut out = vec![0u32; n];
    for (i, byte) in b.iter().rev().enumerate() {
        out[i / 4] |= (*byte as u32) << (8 * (i % 4));
    }
    out
}

/// Limbs -> big-endian bytes, exactly `len` bytes (leading zeros / truncated high bytes).
pub fn to_be(a: &[u32], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for i in 0..len {
        let limb = i / 4;
        let v = if limb < a.len() { (a[limb] >> (8 * (i % 4))) as u8 } else { 0 };
        out[len - 1 - i] = v;
    }
    out
}

pub fn is_zero(a: &[u32]) -> bool {
    a.iter().all(|&x| x == 0)
}

pub fn cmp(a: &[u32], b: &[u32]) -> Ordering {
    let n = a.len().max(b.len());
    for i in (0..n).rev() {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x.cmp(&y);
        }
    }
    Ordering::Equal
}

/// a -= b (a >= b, same length or longer).
fn sub_in_place(a: &mut [u32], b: &[u32]) {
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let v = a[i] as i64 - b.get(i).copied().unwrap_or(0) as i64 - borrow;
        if v < 0 {
            a[i] = (v + (1i64 << 32)) as u32;
            borrow = 1;
        } else {
            a[i] = v as u32;
            borrow = 0;
        }
    }
}

/// Bit length of a number.
pub fn bits(a: &[u32]) -> usize {
    for i in (0..a.len()).rev() {
        if a[i] != 0 {
            return i * 32 + 32 - a[i].leading_zeros() as usize;
        }
    }
    0
}

pub fn bit(a: &[u32], i: usize) -> bool {
    a.get(i / 32).map(|l| (l >> (i % 32)) & 1 == 1).unwrap_or(false)
}

/// Arithmetic modulo a fixed odd modulus, in Montgomery form.
pub struct Mont {
    pub n: Limbs,
    n0inv: u32,
    r2: Limbs,
    one_m: Limbs,
    s: usize,
}

impl Mont {
    /// `n` must be odd and > 1.
    pub fn new(n: &[u32]) -> Option<Mont> {
        let mut n: Limbs = n.to_vec();
        while n.len() > 1 && *n.last().unwrap() == 0 {
            n.pop();
        }
        if n[0] & 1 == 0 || (n.len() == 1 && n[0] < 3) {
            return None;
        }
        let s = n.len();
        // -n^-1 mod 2^32 (Newton iteration)
        let n0 = n[0];
        let mut x: u32 = 1;
        for _ in 0..5 {
            x = x.wrapping_mul(2u32.wrapping_sub(n0.wrapping_mul(x)));
        }
        let n0inv = x.wrapping_neg();
        // R mod n and R^2 mod n by doubling (R = 2^(32 s))
        let mut r = vec![0u32; s + 1];
        r[0] = 1;
        let mut r_mod = vec![0u32; s];
        let mut r2 = vec![0u32; s];
        {
            // start from 1 and double 2*32*s times; record R mod n halfway
            let mut cur = vec![0u32; s + 1];
            cur[0] = 1;
            for step in 1..=(64 * s) {
                // cur = 2*cur mod n
                let mut carry = 0u32;
                for limb in cur.iter_mut() {
                    let nc = *limb >> 31;
                    *limb = (*limb << 1) | carry;
                    carry = nc;
                }
                if cmp(&cur, &n) != Ordering::Less {
                    sub_in_place(&mut cur, &n);
                }
                if step == 32 * s {
                    r_mod.copy_from_slice(&cur[..s]);
                }
            }
            r2.copy_from_slice(&cur[..s]);
        }
        let _ = r;
        Some(Mont { n, n0inv, r2, one_m: r_mod, s })
    }

    pub fn len(&self) -> usize {
        self.s
    }

    /// Montgomery product a*b*R^-1 mod n (a, b < n, `s` limbs).
    pub fn mul(&self, a: &[u32], b: &[u32]) -> Limbs {
        let s = self.s;
        let mut t = vec![0u32; s + 2];
        for i in 0..s {
            let bi = b.get(i).copied().unwrap_or(0) as u64;
            let mut c: u64 = 0;
            for j in 0..s {
                let v = t[j] as u64 + a.get(j).copied().unwrap_or(0) as u64 * bi + c;
                t[j] = v as u32;
                c = v >> 32;
            }
            let v = t[s] as u64 + c;
            t[s] = v as u32;
            t[s + 1] = (v >> 32) as u32;

            let m = t[0].wrapping_mul(self.n0inv) as u64;
            let v = t[0] as u64 + m * self.n[0] as u64;
            let mut c = v >> 32;
            for j in 1..s {
                let v = t[j] as u64 + m * self.n[j] as u64 + c;
                t[j - 1] = v as u32;
                c = v >> 32;
            }
            let v = t[s] as u64 + c;
            t[s - 1] = v as u32;
            t[s] = t[s + 1] + (v >> 32) as u32;
            t[s + 1] = 0;
        }
        let mut out: Limbs = t[..s + 1].to_vec();
        if cmp(&out, &self.n) != Ordering::Less {
            sub_in_place(&mut out, &self.n);
        }
        out.truncate(s);
        out
    }

    /// Reduces any number (up to 2s limbs) modulo n and converts it to Montgomery form.
    pub fn to_mont(&self, a: &[u32]) -> Limbs {
        let a = self.reduce(a);
        self.mul(&a, &self.r2)
    }

    pub fn from_mont(&self, a: &[u32]) -> Limbs {
        let mut one = vec![0u32; self.s];
        one[0] = 1;
        self.mul(a, &one)
    }

    /// The Montgomery form of 1.
    pub fn one(&self) -> Limbs {
        self.one_m.clone()
    }

    /// a mod n for a number of any length. Horner over s-limb chunks in Montgomery form:
    /// with X̄ = X·R, (X·R + c)·R = mont(X̄, R²) + mont(c, R²). Works for any chunk < R.
    pub fn reduce(&self, a: &[u32]) -> Limbs {
        let s = self.s;
        let mut acc = vec![0u32; s];
        let chunks: Vec<&[u32]> = a.chunks(s).collect();
        for chunk in chunks.iter().rev() {
            let mut c: Limbs = chunk.to_vec();
            c.resize(s, 0);
            let shifted = self.mul(&acc, &self.r2);
            let cm = self.mul(&c, &self.r2);
            acc = self.add(&shifted, &cm);
        }
        self.from_mont(&acc)
    }

    pub fn add(&self, a: &[u32], b: &[u32]) -> Limbs {
        let s = self.s;
        let mut out = vec![0u32; s + 1];
        let mut c = 0u64;
        for i in 0..s {
            let v = a.get(i).copied().unwrap_or(0) as u64 + b.get(i).copied().unwrap_or(0) as u64 + c;
            out[i] = v as u32;
            c = v >> 32;
        }
        out[s] = c as u32;
        if cmp(&out, &self.n) != Ordering::Less {
            sub_in_place(&mut out, &self.n);
        }
        out.truncate(s);
        out
    }

    pub fn sub(&self, a: &[u32], b: &[u32]) -> Limbs {
        let s = self.s;
        let mut out: Limbs = a.to_vec();
        out.resize(s, 0);
        if cmp(&out, b) == Ordering::Less {
            // out = out + n - b
            let mut tmp = out.clone();
            tmp.push(0);
            let mut c = 0u64;
            for i in 0..s {
                let v = tmp[i] as u64 + self.n[i] as u64 + c;
                tmp[i] = v as u32;
                c = v >> 32;
            }
            tmp[s] = c as u32;
            sub_in_place(&mut tmp, b);
            tmp.truncate(s);
            return tmp;
        }
        sub_in_place(&mut out, b);
        out
    }

    /// base^exp (base in Montgomery form; result in Montgomery form).
    pub fn pow(&self, base: &[u32], exp: &[u32]) -> Limbs {
        let mut acc = self.one();
        let nb = bits(exp);
        for i in (0..nb).rev() {
            acc = self.mul(&acc, &acc);
            if bit(exp, i) {
                acc = self.mul(&acc, base);
            }
        }
        acc
    }

    /// Modular inverse for a prime modulus (Fermat): a^(n-2). Input/output in Montgomery form.
    pub fn inv_prime(&self, a: &[u32]) -> Limbs {
        let mut e = self.n.clone();
        sub_in_place(&mut e, &[2]);
        self.pow(a, &e)
    }
}

/// RSA public operation: sig^e mod n, as `k` big-endian bytes (k = modulus length).
pub fn rsa_public(n_be: &[u8], e_be: &[u8], sig: &[u8]) -> Option<Vec<u8>> {
    let n = from_be(n_be, 0);
    let k = (bits(&n) + 7) / 8;
    if sig.len() != k || k < 128 {
        return None; // RSA keys below 1024 bits are not accepted
    }
    let s = from_be(sig, n.len());
    if cmp(&s, &n) != Ordering::Less {
        return None;
    }
    let m = Mont::new(&n)?;
    let e = from_be(e_be, 0);
    let sm = m.to_mont(&s);
    let r = m.from_mont(&m.pow(&sm, &e));
    Some(to_be(&r, k))
}
