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

// What CCM (the encryption of Wi-Fi) needs.
impl Aes {
    /// Goes on signing (CBC-MAC) with `data`; a last piece shorter than a block is filled with zeros.
    pub fn chain(&self, acc: &mut [u8; 16], data: &[u8]) {
        let whole = data.len() & !15;
        if hw::available() {
            unsafe { hw::chain(&self.rk, self.rounds, acc, &data[..whole]) };
        } else {
            for b in data[..whole].chunks_exact(16) {
                acc.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
                self.encrypt_block(acc);
            }
        }
        if whole < data.len() {
            acc.iter_mut().zip(&data[whole..]).for_each(|(a, b)| *a ^= b);
            self.encrypt_block(acc);
        }
    }

    /// Encrypts or decrypts `data` with the blocks that start at `from` (the last 4 bytes count).
    pub fn ctr(&self, from: &[u8; 16], data: &mut [u8]) {
        let nonce: &[u8; 12] = from[..12].try_into().unwrap();
        let mut n = u32::from_be_bytes([from[12], from[13], from[14], from[15]]);
        if hw::available() {
            return unsafe { hw::ctr_xor(&self.rk, self.rounds, nonce, n, data) };
        }
        for c in data.chunks_mut(16) {
            let mut k = *from;
            k[12..].copy_from_slice(&n.to_be_bytes());
            self.encrypt_block(&mut k);
            c.iter_mut().zip(k).for_each(|(c, k)| *c ^= k);
            n = n.wrapping_add(1);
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

// ─── Hardware acceleration (AES-NI + PCLMULQDQ) ─────────────────────────────────────────

#[cfg(target_arch = "x86_64")]
mod hw {
    use core::arch::x86_64::__cpuid;

    /// Whether the CPU has AES-NI and carry-less multiply (checked once).
    pub fn available() -> bool {
        use core::sync::atomic::{AtomicU8, Ordering};
        static HW: AtomicU8 = AtomicU8::new(0); // 0 unknown, 1 no, 2 yes
        match HW.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => {
                let ecx = unsafe { __cpuid(1) }.ecx;
                let yes = ecx & (1 << 25) != 0 && ecx & (1 << 1) != 0;
                HW.store(if yes { 2 } else { 1 }, Ordering::Relaxed);
                yes
            }
        }
    }

    // Written in assembly: the UEFI target is built without SSE, and LLVM cannot lower
    // SSE intrinsics there; inline assembly never goes through that step. On that target
    // the XMM registers cannot be named as clobbers either, which is fine: the kernel's
    // own code never uses them (soft-float), and interrupts and thread switches save and
    // restore them (fxsave/fxrstor). Hosted builds (tests) do declare them.
    macro_rules! sse_asm {
        ($($body:tt)*) => {
            #[cfg(not(target_feature = "sse2"))]
            core::arch::asm!($($body)* options(nostack));
            #[cfg(target_feature = "sse2")]
            core::arch::asm!(
                $($body)*
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _,
                out("xmm5") _, out("xmm6") _, out("xmm7") _, out("xmm8") _, out("xmm9") _,
                options(nostack)
            );
        };
    }

    /// GF(2^128) product in GCM's convention, for values held as `u128::from_be_bytes`
    /// (Intel's carry-less multiplication white paper: 4 PCLMULQDQ, shift, reduction).
    #[target_feature(enable = "pclmulqdq,sse2")]
    pub unsafe fn gf_mul(x: u128, y: u128) -> u128 {
        let a: [u64; 2] = [x as u64, (x >> 64) as u64];
        let b: [u64; 2] = [y as u64, (y >> 64) as u64];
        let mut o = [0u64; 2];
        sse_asm!(
            "movdqu xmm0, [{pa}]",
            "movdqu xmm1, [{pb}]",
            "movdqa xmm3, xmm0",
            "pclmulqdq xmm3, xmm1, 0x00",
            "movdqa xmm4, xmm0",
            "pclmulqdq xmm4, xmm1, 0x10",
            "movdqa xmm5, xmm0",
            "pclmulqdq xmm5, xmm1, 0x01",
            "movdqa xmm6, xmm0",
            "pclmulqdq xmm6, xmm1, 0x11",
            "pxor xmm4, xmm5",
            "movdqa xmm5, xmm4",
            "pslldq xmm5, 8",
            "psrldq xmm4, 8",
            "pxor xmm3, xmm5",
            "pxor xmm6, xmm4",
            "movdqa xmm7, xmm3",
            "psrld xmm7, 31",
            "movdqa xmm8, xmm6",
            "psrld xmm8, 31",
            "pslld xmm3, 1",
            "pslld xmm6, 1",
            "movdqa xmm9, xmm7",
            "psrldq xmm9, 12",
            "pslldq xmm8, 4",
            "pslldq xmm7, 4",
            "por xmm3, xmm7",
            "por xmm6, xmm8",
            "por xmm6, xmm9",
            "movdqa xmm7, xmm3",
            "pslld xmm7, 31",
            "movdqa xmm8, xmm3",
            "pslld xmm8, 30",
            "movdqa xmm9, xmm3",
            "pslld xmm9, 25",
            "pxor xmm7, xmm8",
            "pxor xmm7, xmm9",
            "movdqa xmm8, xmm7",
            "psrldq xmm8, 4",
            "pslldq xmm7, 12",
            "pxor xmm3, xmm7",
            "movdqa xmm2, xmm3",
            "psrld xmm2, 1",
            "movdqa xmm4, xmm3",
            "psrld xmm4, 2",
            "movdqa xmm5, xmm3",
            "psrld xmm5, 7",
            "pxor xmm2, xmm4",
            "pxor xmm2, xmm5",
            "pxor xmm2, xmm8",
            "pxor xmm3, xmm2",
            "pxor xmm6, xmm3",
            "movdqu [{po}], xmm6",
            pa = in(reg) a.as_ptr(),
            pb = in(reg) b.as_ptr(),
            po = in(reg) o.as_mut_ptr(),
        );
        ((o[1] as u128) << 64) | o[0] as u128
    }

    /// GHASH of whole 16-byte blocks (the last one zero-padded), starting from `acc`.
    #[target_feature(enable = "pclmulqdq,sse2")]
    pub unsafe fn ghash(mut acc: u128, h: u128, data: &[u8]) -> u128 {
        for chunk in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            acc = gf_mul(acc ^ u128::from_be_bytes(b), h);
        }
        acc
    }

    /// Encrypts four 16-byte counter blocks in place with the round keys `rk`.
    #[target_feature(enable = "aes,sse2")]
    unsafe fn aes4(rk: *const u8, rounds: usize, blocks: *mut u8) {
        sse_asm!(
            "movdqu xmm4, [{rk}]",
            "movdqu xmm0, [{b}]",
            "movdqu xmm1, [{b} + 16]",
            "movdqu xmm2, [{b} + 32]",
            "movdqu xmm3, [{b} + 48]",
            "pxor xmm0, xmm4",
            "pxor xmm1, xmm4",
            "pxor xmm2, xmm4",
            "pxor xmm3, xmm4",
            "mov {i}, 1",
            "2:",
            "cmp {i}, {n}",
            "jae 3f",
            "mov {off}, {i}",
            "shl {off}, 4",
            "movdqu xmm4, [{rk} + {off}]",
            "aesenc xmm0, xmm4",
            "aesenc xmm1, xmm4",
            "aesenc xmm2, xmm4",
            "aesenc xmm3, xmm4",
            "inc {i}",
            "jmp 2b",
            "3:",
            "mov {off}, {n}",
            "shl {off}, 4",
            "movdqu xmm4, [{rk} + {off}]",
            "aesenclast xmm0, xmm4",
            "aesenclast xmm1, xmm4",
            "aesenclast xmm2, xmm4",
            "aesenclast xmm3, xmm4",
            "movdqu [{b}], xmm0",
            "movdqu [{b} + 16], xmm1",
            "movdqu [{b} + 32], xmm2",
            "movdqu [{b} + 48], xmm3",
            rk = in(reg) rk,
            b = in(reg) blocks,
            n = in(reg) rounds,
            i = out(reg) _,
            off = out(reg) _,
        );
    }

    /// CBC-MAC over whole blocks.
    #[target_feature(enable = "aes,sse2")]
    pub unsafe fn chain(rk: &[[u8; 16]; 15], rounds: usize, acc: &mut [u8; 16], data: &[u8]) {
        if data.len() < 16 {
            return;
        }
        sse_asm!(
            "movdqu xmm0, [{a}]",
            "2:",
            "movdqu xmm1, [{d}]",
            "pxor xmm0, xmm1",
            "movdqu xmm1, [{rk}]",
            "pxor xmm0, xmm1",
            "mov {o}, 16",
            "3:",
            "movdqu xmm1, [{rk} + {o}]",
            "aesenc xmm0, xmm1",
            "add {o}, 16",
            "cmp {o}, {last}",
            "jb 3b",
            "movdqu xmm1, [{rk} + {o}]",
            "aesenclast xmm0, xmm1",
            "add {d}, 16",
            "dec {n}",
            "jnz 2b",
            "movdqu [{a}], xmm0",
            a = in(reg) acc.as_mut_ptr(),
            d = inout(reg) data.as_ptr() => _,
            n = inout(reg) data.len() / 16 => _,
            rk = in(reg) rk.as_ptr(),
            last = in(reg) rounds * 16,
            o = out(reg) _,
        );
    }

    /// XORs `data` with the AES-CTR keystream starting at counter `ctr0` (big-endian, in the
    /// last 4 bytes of the block after the 12-byte nonce). Four blocks at a time.
    #[target_feature(enable = "aes,sse2")]
    pub unsafe fn ctr_xor(rk: &[[u8; 16]; 15], rounds: usize, nonce: &[u8; 12], ctr0: u32, data: &mut [u8]) {
        let rkp = rk.as_ptr() as *const u8;
        let mut ctr = ctr0;
        let mut ks = [0u8; 64];
        for chunk in data.chunks_mut(64) {
            for k in 0..4 {
                ks[k * 16..k * 16 + 12].copy_from_slice(nonce);
                ks[k * 16 + 12..k * 16 + 16].copy_from_slice(&ctr.wrapping_add(k as u32).to_be_bytes());
            }
            aes4(rkp, rounds, ks.as_mut_ptr());
            if chunk.len() == 64 {
                // Word-wise XOR for whole groups.
                for w in 0..8 {
                    let d = u64::from_ne_bytes(chunk[w * 8..w * 8 + 8].try_into().unwrap());
                    let k = u64::from_ne_bytes(ks[w * 8..w * 8 + 8].try_into().unwrap());
                    chunk[w * 8..w * 8 + 8].copy_from_slice(&(d ^ k).to_ne_bytes());
                }
            } else {
                for (d, k) in chunk.iter_mut().zip(ks.iter()) {
                    *d ^= *k;
                }
            }
            ctr = ctr.wrapping_add(4);
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
mod hw {
    pub fn available() -> bool {
        false
    }
    pub unsafe fn gf_mul(_: u128, _: u128) -> u128 {
        0
    }
    pub unsafe fn ghash(_: u128, _: u128, _: &[u8]) -> u128 {
        0
    }
    pub unsafe fn ctr_xor(_: &[[u8; 16]; 15], _: usize, _: &[u8; 12], _: u32, _: &mut [u8]) {}
    pub unsafe fn chain(_: &[[u8; 16]; 15], _: usize, _: &mut [u8; 16], _: &[u8]) {}
}

// ─── Parallel runner and progress ──────────────────────────────────────────────────────

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Spreads `f(0..n)` over the CPU cores; the kernel installs one at boot.
pub type ParRunner = fn(usize, &(dyn Fn(usize) + Sync));
static PAR_RUNNER: AtomicUsize = AtomicUsize::new(0);

pub fn set_parallel_runner(r: ParRunner) {
    PAR_RUNNER.store(r as usize, Ordering::Release);
}

fn par_for(n: usize, f: &(dyn Fn(usize) + Sync)) {
    let r = PAR_RUNNER.load(Ordering::Acquire);
    if r == 0 || n < 2 {
        for i in 0..n {
            f(i);
        }
    } else {
        let run: ParRunner = unsafe { core::mem::transmute(r) };
        run(n, f);
    }
}

/// Bytes processed / to process by the big seal/open running now (for progress bars).
static PROGRESS_DONE: AtomicU64 = AtomicU64::new(0);
static PROGRESS_TOTAL: AtomicU64 = AtomicU64::new(0);

/// (done, total) bytes of the large encryption or decryption in progress (0, 0 if none).
pub fn progress() -> (u64, u64) {
    (PROGRESS_DONE.load(Ordering::Relaxed), PROGRESS_TOTAL.load(Ordering::Relaxed))
}

/// Payloads from this size up are split into pieces processed on all cores.
const PAR_MIN: usize = 1 << 20;
/// Piece size (a multiple of 16 bytes).
const PIECE: usize = 1 << 20;

pub struct AesGcm {
    aes: Aes,
    h: u128,
    hw: bool,
}

impl AesGcm {
    pub fn new(key: &[u8]) -> AesGcm {
        let aes = Aes::new(key);
        let mut zero = [0u8; 16];
        aes.encrypt_block(&mut zero);
        AesGcm { aes, h: u128::from_be_bytes(zero), hw: hw::available() }
    }

    /// The portable implementation only (tests compare it with the hardware path).
    pub fn new_software(key: &[u8]) -> AesGcm {
        let mut g = AesGcm::new(key);
        g.hw = false;
        g
    }

    /// Whether this machine runs AES-GCM with the CPU's AES instructions.
    pub fn hardware() -> bool {
        hw::available()
    }

    fn mul(&self, x: u128, y: u128) -> u128 {
        if self.hw {
            unsafe { hw::gf_mul(x, y) }
        } else {
            gf_mul(x, y)
        }
    }

    /// H^n.
    fn h_pow(&self, mut n: u64) -> u128 {
        // The multiplicative identity in GCM's bit order is the block 0x80 00 .. 00.
        let mut result: u128 = 1u128 << 127;
        let mut base = self.h;
        while n > 0 {
            if n & 1 == 1 {
                result = self.mul(result, base);
            }
            base = self.mul(base, base);
            n >>= 1;
        }
        result
    }

    /// GHASH of `data` from 0 (whole blocks, last one zero-padded).
    fn ghash_from_zero(&self, data: &[u8]) -> u128 {
        if self.hw {
            unsafe { hw::ghash(0, self.h, data) }
        } else {
            let mut g = Ghash::new(self.h);
            g.update(data);
            g.acc
        }
    }

    /// CTR keystream XOR starting at block counter `ctr0`.
    fn ctr_xor_at(&self, nonce: &[u8; 12], ctr0: u32, data: &mut [u8]) {
        if self.hw {
            unsafe { hw::ctr_xor(&self.aes.rk, self.aes.rounds, nonce, ctr0, data) };
            return;
        }
        let mut ctr = ctr0;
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

    /// Runs `ctr` (encrypt or decrypt) over `buf` and returns GHASH(aad, ct, lengths)
    /// before the final mask. `ghash_after` says whether the ciphertext is `buf` after the
    /// XOR (sealing) or before it (opening). Big buffers go piece by piece on all cores.
    fn crypt_and_hash(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8], ghash_after: bool) -> u128 {
        let len = buf.len();
        let mut acc = self.ghash_from_zero(aad);
        let big = len >= PAR_MIN;
        if big {
            PROGRESS_DONE.store(0, Ordering::Relaxed);
            PROGRESS_TOTAL.store(len as u64, Ordering::Relaxed);
        }
        let pieces = len.div_ceil(PIECE).max(1);
        let mut partial = alloc::vec![0u128; pieces];
        {
            struct Shared(*mut u8, *mut u128);
            unsafe impl Sync for Shared {}
            let sh = Shared(buf.as_mut_ptr(), partial.as_mut_ptr());
            let sh = &sh;
            let work = |i: usize| {
                let start = i * PIECE;
                let end = (start + PIECE).min(len);
                if start >= end {
                    return;
                }
                // Each piece touches only its own bytes and its own slot.
                let piece = unsafe { core::slice::from_raw_parts_mut(sh.0.add(start), end - start) };
                let ctr0 = 2u32.wrapping_add((start / 16) as u32);
                let y = if ghash_after {
                    self.ctr_xor_at(nonce, ctr0, piece);
                    self.ghash_from_zero(piece)
                } else {
                    let y = self.ghash_from_zero(piece);
                    self.ctr_xor_at(nonce, ctr0, piece);
                    y
                };
                unsafe { *sh.1.add(i) = y };
                if big {
                    PROGRESS_DONE.fetch_add((end - start) as u64, Ordering::Relaxed);
                }
            };
            if big {
                par_for(pieces, &work);
            } else {
                for i in 0..pieces {
                    work(i);
                }
            }
        }
        // Horner across pieces: acc = acc·H^blocks(piece) + Y(piece).
        if len > 0 {
            let full_pow = self.h_pow((PIECE / 16) as u64);
            for (i, y) in partial.iter().enumerate() {
                let start = i * PIECE;
                let blocks = ((len - start).min(PIECE)).div_ceil(16) as u64;
                let p = if blocks == (PIECE / 16) as u64 { full_pow } else { self.h_pow(blocks) };
                acc = self.mul(acc, p) ^ y;
            }
        }
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lens[8..].copy_from_slice(&((len as u64) * 8).to_be_bytes());
        acc = self.mul(acc ^ u128::from_be_bytes(lens), self.h);
        if big {
            PROGRESS_TOTAL.store(0, Ordering::Relaxed);
            PROGRESS_DONE.store(0, Ordering::Relaxed);
        }
        acc
    }

    fn mask(&self, nonce: &[u8; 12], s: u128) -> [u8; 16] {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        self.aes.encrypt_block(&mut j0);
        (s ^ u128::from_be_bytes(j0)).to_be_bytes()
    }

    /// Encrypts `pt`; returns ciphertext || 16-byte tag.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(pt.len() + 16);
        out.extend_from_slice(pt);
        let s = self.crypt_and_hash(nonce, aad, &mut out, true);
        let t = self.mask(nonce, s);
        out.extend_from_slice(&t);
        out
    }

    /// Like [`seal`], but encrypts `buf` where it is (no second copy of a large payload) and
    /// appends the tag to it. Leave room for 16 more bytes to avoid a reallocation.
    pub fn seal_in_place(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut Vec<u8>) {
        let s = self.crypt_and_hash(nonce, aad, buf, true);
        let t = self.mask(nonce, s);
        buf.extend_from_slice(&t);
    }

    /// Like [`open`], but where the data is: `buf` (ciphertext || tag) becomes the plaintext.
    /// If the tag does not match, `buf` is left as it was.
    pub fn open_in_place(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut Vec<u8>) -> bool {
        if buf.len() < 16 {
            return false;
        }
        let n = buf.len() - 16;
        let s = self.crypt_and_hash(nonce, aad, &mut buf[..n], false);
        let expect = self.mask(nonce, s);
        let diff = expect.iter().zip(&buf[n..]).fold(0u8, |d, (a, b)| d | (a ^ b));
        if diff != 0 {
            // The same key stream again gives the ciphertext back.
            self.crypt_and_hash(nonce, aad, &mut buf[..n], true);
            return false;
        }
        buf.truncate(n);
        true
    }

    /// One part of a message too big to have in memory: encrypts `buf`, which goes at byte
    /// `at` of it (a multiple of 16; only the last part may not be one), and returns the hash
    /// so far. Start with `part_start` and finish with `part_tag`.
    pub fn seal_part(&self, nonce: &[u8; 12], acc: u128, at: usize, buf: &mut [u8]) -> u128 {
        if buf.is_empty() {
            return acc;
        }
        self.ctr_xor_at(nonce, 2u32.wrapping_add((at / 16) as u32), buf);
        self.mul(acc, self.h_pow(buf.len().div_ceil(16) as u64)) ^ self.ghash_from_zero(buf)
    }

    pub fn part_start(&self, aad: &[u8]) -> u128 {
        self.ghash_from_zero(aad)
    }

    /// The tag of a message of `len` bytes sealed by parts.
    pub fn part_tag(&self, nonce: &[u8; 12], acc: u128, aad_len: usize, len: usize) -> [u8; 16] {
        let lens = ((aad_len as u128 * 8) << 64) | (len as u128 * 8);
        self.mask(nonce, self.mul(acc ^ lens, self.h))
    }

    /// Verifies and decrypts ciphertext || tag.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], ct_tag: &[u8]) -> Option<Vec<u8>> {
        if ct_tag.len() < 16 {
            return None;
        }
        let (ct, tag) = ct_tag.split_at(ct_tag.len() - 16);
        // Decrypt and hash in one pass; the plaintext is wiped if the tag does not match.
        let mut pt = ct.to_vec();
        let s = self.crypt_and_hash(nonce, aad, &mut pt, false);
        let expect = self.mask(nonce, s);
        let mut diff = 0u8;
        for i in 0..16 {
            diff |= expect[i] ^ tag[i];
        }
        if diff != 0 {
            for b in pt.iter_mut() {
                *b = 0;
            }
            return None;
        }
        Some(pt)
    }
}

