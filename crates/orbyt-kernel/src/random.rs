//! Kernel random number generator.
//!
//! Entropy comes from the CPU's hardware generator (RDSEED, then RDRAND) when present,
//! plus timing jitter (TSC), the timer, the clock and the network MAC. Everything is mixed
//! into a 256-bit pool with SHA-256. Output is derived from the pool and a counter, and the
//! pool is ratcheted after each request, so an attacker who later learns the state cannot
//! reconstruct earlier output (forward secrecy).

use core::sync::atomic::{AtomicU8, Ordering};

use crate::io;
use crate::memory::SpinLock;
use crate::net::tls::Sha256;

struct Pool {
    state: [u8; 32],
    counter: u64,
    seeded: bool,
}

static POOL: SpinLock<Pool> = SpinLock::new(Pool { state: [0; 32], counter: 0, seeded: false });

/// 0 = not checked yet, bit 1 = RDRAND, bit 2 = RDSEED, bit 7 = checked.
static HW: AtomicU8 = AtomicU8::new(0);

#[cfg(target_arch = "wasm32")]
fn hw_caps() -> u8 {
    3
}

#[cfg(not(target_arch = "wasm32"))]
fn hw_caps() -> u8 {
    let c = HW.load(Ordering::Relaxed);
    if c & 0x80 != 0 {
        return c;
    }
    let mut caps = 0x80u8;
    let max = io::cpuid(0, 0).eax;
    if max >= 1 && io::cpuid(1, 0).ecx & (1 << 30) != 0 {
        caps |= 1;
    }
    if max >= 7 && io::cpuid(7, 0).ebx & (1 << 18) != 0 {
        caps |= 2;
    }
    HW.store(caps, Ordering::Relaxed);
    caps
}

/// Whether the CPU has a hardware random generator.
pub fn hardware_available() -> bool {
    hw_caps() & 3 != 0
}

#[cfg(target_arch = "wasm32")]
fn rdrand64() -> Option<u64> {
    Some(crate::web::random_u64())
}

#[cfg(not(target_arch = "wasm32"))]
fn rdrand64() -> Option<u64> {
    for _ in 0..10 {
        let v: u64;
        let ok: u8;
        unsafe {
            core::arch::asm!("rdrand {v}", "setc {ok}", v = out(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(v);
        }
    }
    None
}

#[cfg(target_arch = "wasm32")]
fn rdseed64() -> Option<u64> {
    Some(crate::web::random_u64())
}

#[cfg(not(target_arch = "wasm32"))]
fn rdseed64() -> Option<u64> {
    for _ in 0..64 {
        let v: u64;
        let ok: u8;
        unsafe {
            core::arch::asm!("rdseed {v}", "setc {ok}", v = out(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(v);
        }
        core::hint::spin_loop();
    }
    None
}

/// Mixes fresh entropy into the hasher: hardware words when available, always TSC jitter.
fn gather(h: &mut Sha256) {
    let caps = hw_caps();
    for _ in 0..4 {
        let w = if caps & 2 != 0 { rdseed64() } else { None }.or_else(|| if caps & 1 != 0 { rdrand64() } else { None });
        if let Some(w) = w {
            h.update(&w.to_le_bytes());
        }
    }
    // Timing jitter: the low bits of the TSC between short busy loops vary from run to run.
    let mut acc = 0u64;
    for i in 0..32u64 {
        let t0 = io::rdtsc();
        let mut x = t0 ^ i;
        for _ in 0..(16 + (t0 & 15)) {
            x = x.rotate_left(7) ^ x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        let d = io::rdtsc().wrapping_sub(t0);
        acc = acc.rotate_left(5) ^ d ^ x;
    }
    h.update(&acc.to_le_bytes());
    h.update(&io::rdtsc().to_le_bytes());
    h.update(&crate::timer::ticks().to_le_bytes());
}

fn seed_once(p: &mut Pool) {
    if p.seeded {
        return;
    }
    let mut h = Sha256::new();
    h.update(b"OrbytOS random seed");
    h.update(&p.state);
    gather(&mut h);
    let dt = crate::rtc::read_datetime();
    h.update(&[dt.second, dt.minute, dt.hour, dt.day, dt.month]);
    h.update(&dt.year.to_le_bytes());
    h.update(&crate::net::e1000::mac_addr());
    p.state = h.finalize();
    p.seeded = true;
}

/// Mixes caller-provided data (for example packet timings) into the pool.
pub fn add_entropy(data: &[u8]) {
    let mut p = POOL.lock();
    let mut h = Sha256::new();
    h.update(&p.state);
    h.update(data);
    h.update(&io::rdtsc().to_le_bytes());
    p.state = h.finalize();
}

/// Fills `out` with cryptographically strong random bytes.
pub fn fill(out: &mut [u8]) {
    let mut p = POOL.lock();
    seed_once(&mut p);
    // Reseed with fresh entropy, at most every 12 ms: gathering it (RDSEED and TSC jitter)
    // is slow in a virtual machine, and programs ask for random bytes thousands of times a
    // second. The state is still ratcheted after every request.
    static LAST_GATHER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);
    let now = crate::timer::ticks() as u64;
    let last = LAST_GATHER.load(core::sync::atomic::Ordering::Relaxed);
    if last == u64::MAX || now.wrapping_sub(last) >= 3 {
        LAST_GATHER.store(now, core::sync::atomic::Ordering::Relaxed);
        let mut h = Sha256::new();
        h.update(&p.state);
        h.update(b"reseed");
        gather(&mut h);
        p.state = h.finalize();
    }

    let mut off = 0;
    while off < out.len() {
        p.counter = p.counter.wrapping_add(1);
        let mut h = Sha256::new();
        h.update(&p.state);
        h.update(b"out");
        h.update(&p.counter.to_le_bytes());
        let block = h.finalize();
        let take = (out.len() - off).min(32);
        out[off..off + take].copy_from_slice(&block[..take]);
        off += take;
    }
    // Ratchet: the state that produced this output is gone.
    let mut h = Sha256::new();
    h.update(&p.state);
    h.update(b"next");
    p.state = h.finalize();
}

pub fn u64() -> u64 {
    let mut b = [0u8; 8];
    fill(&mut b);
    u64::from_le_bytes(b)
}

pub fn u32() -> u32 {
    u64() as u32
}

pub fn u16() -> u16 {
    u64() as u16
}

/// Computes SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data)
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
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
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize()
}

/// Derives a 256-bit key from `password` and `salt` using PBKDF2-HMAC-SHA256 (RFC 2898).
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let iters = iterations.max(1);
    let mut first_input = alloc::vec::Vec::with_capacity(salt.len() + 4);
    first_input.extend_from_slice(salt);
    first_input.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first_input);
    let mut dk = u;
    for _ in 1..iters {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            dk[i] ^= u[i];
        }
    }
    dk
}
