//! Pure `#![no_std]` ISO/IEC 18004 QR Code encoder (Versions 1–10, Byte mode, ECC Level M).

use alloc::vec;
use alloc::vec::Vec;

pub struct QrCode {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrCode {
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> bool {
        if x < self.size && y < self.size {
            self.modules[y * self.size + x]
        } else {
            false
        }
    }
}

struct VersionSpec {
    ver: usize,
    size: usize,
    data_cw: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    align: &'static [usize],
}

// ISO/IEC 18004 Table 9 — ECC Level M (Versions 1–10)
const SPECS: [VersionSpec; 10] = [
    VersionSpec { ver: 1, size: 21, data_cw: 16, ec_per_block: 10, g1_blocks: 1, g1_data: 16, g2_blocks: 0, g2_data: 0, align: &[] },
    VersionSpec { ver: 2, size: 25, data_cw: 28, ec_per_block: 16, g1_blocks: 1, g1_data: 28, g2_blocks: 0, g2_data: 0, align: &[6, 18] },
    VersionSpec { ver: 3, size: 29, data_cw: 44, ec_per_block: 26, g1_blocks: 1, g1_data: 44, g2_blocks: 0, g2_data: 0, align: &[6, 22] },
    VersionSpec { ver: 4, size: 33, data_cw: 64, ec_per_block: 18, g1_blocks: 2, g1_data: 32, g2_blocks: 0, g2_data: 0, align: &[6, 26] },
    VersionSpec { ver: 5, size: 37, data_cw: 86, ec_per_block: 24, g1_blocks: 2, g1_data: 43, g2_blocks: 0, g2_data: 0, align: &[6, 30] },
    VersionSpec { ver: 6, size: 41, data_cw: 108, ec_per_block: 16, g1_blocks: 4, g1_data: 27, g2_blocks: 0, g2_data: 0, align: &[6, 34] },
    VersionSpec { ver: 7, size: 45, data_cw: 124, ec_per_block: 18, g1_blocks: 4, g1_data: 31, g2_blocks: 0, g2_data: 0, align: &[6, 22, 38] },
    VersionSpec { ver: 8, size: 49, data_cw: 154, ec_per_block: 22, g1_blocks: 2, g1_data: 38, g2_blocks: 2, g2_data: 39, align: &[6, 24, 42] },
    VersionSpec { ver: 9, size: 53, data_cw: 182, ec_per_block: 22, g1_blocks: 3, g1_data: 36, g2_blocks: 2, g2_data: 37, align: &[6, 26, 46] },
    VersionSpec { ver: 10, size: 57, data_cw: 216, ec_per_block: 26, g1_blocks: 4, g1_data: 43, g2_blocks: 1, g2_data: 44, align: &[6, 28, 50] },
];

struct BitBuf {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitBuf {
    fn new() -> Self {
        Self { bytes: Vec::new(), bit_len: 0 }
    }

    fn push_bits(&mut self, val: u32, count: usize) {
        for i in (0..count).rev() {
            let bit = ((val >> i) & 1) as u8;
            let byte_idx = self.bit_len >> 3;
            if byte_idx >= self.bytes.len() {
                self.bytes.push(0);
            }
            if bit != 0 {
                self.bytes[byte_idx] |= 1 << (7 - (self.bit_len & 7));
            }
            self.bit_len += 1;
        }
    }
}

fn gf_tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    for i in 0..255usize {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= 0x11D;
        }
    }
    (exp, log)
}

#[inline]
fn gf_mul(a: u8, b: u8, exp: &[u8; 512], log: &[u8; 256]) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        exp[log[a as usize] as usize + log[b as usize] as usize]
    }
}

fn rs_generator(ec_len: usize, exp: &[u8; 512], log: &[u8; 256]) -> Vec<u8> {
    let mut gen = vec![1u8];
    for i in 0..ec_len {
        let root = exp[i];
        let mut next = vec![0u8; gen.len() + 1];
        for (j, &g) in gen.iter().enumerate() {
            next[j] ^= g;
            next[j + 1] ^= gf_mul(g, root, exp, log);
        }
        gen = next;
    }
    gen
}

fn rs_compute_ec(data: &[u8], ec_len: usize, gen: &[u8], exp: &[u8; 512], log: &[u8; 256]) -> Vec<u8> {
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.copy_within(1..ec_len, 0);
        rem[ec_len - 1] = 0;
        if factor != 0 {
            for j in 0..ec_len {
                rem[j] ^= gf_mul(gen[j + 1], factor, exp, log);
            }
        }
    }
    rem
}

fn build_codewords(spec: &VersionSpec, data: &[u8]) -> Vec<u8> {
    let mut bits = BitBuf::new();
    let count_bits = if spec.ver <= 9 { 8 } else { 16 };
    bits.push_bits(0b0100, 4); // Byte mode
    bits.push_bits(data.len() as u32, count_bits);
    for &b in data {
        bits.push_bits(b as u32, 8);
    }

    let cap_bits = spec.data_cw * 8;
    let term = (cap_bits - bits.bit_len).min(4);
    if term > 0 {
        bits.push_bits(0, term);
    }
    let rem_bits = bits.bit_len & 7;
    if rem_bits != 0 {
        bits.push_bits(0, 8 - rem_bits);
    }

    let mut data_cw = bits.bytes;
    let mut pad_idx = 0usize;
    while data_cw.len() < spec.data_cw {
        data_cw.push(if (pad_idx & 1) == 0 { 0xEC } else { 0x11 });
        pad_idx += 1;
    }

    let (exp, log) = gf_tables();
    let gen = rs_generator(spec.ec_per_block, &exp, &log);

    let total_blocks = spec.g1_blocks + spec.g2_blocks;
    let mut blocks: Vec<&[u8]> = Vec::with_capacity(total_blocks);
    let mut ecs: Vec<Vec<u8>> = Vec::with_capacity(total_blocks);
    let mut off = 0usize;
    for _ in 0..spec.g1_blocks {
        let blk = &data_cw[off..off + spec.g1_data];
        blocks.push(blk);
        ecs.push(rs_compute_ec(blk, spec.ec_per_block, &gen, &exp, &log));
        off += spec.g1_data;
    }
    for _ in 0..spec.g2_blocks {
        let blk = &data_cw[off..off + spec.g2_data];
        blocks.push(blk);
        ecs.push(rs_compute_ec(blk, spec.ec_per_block, &gen, &exp, &log));
        off += spec.g2_data;
    }

    let max_data_len = spec.g1_data.max(spec.g2_data);
    let mut out = Vec::with_capacity(spec.data_cw + total_blocks * spec.ec_per_block);
    for i in 0..max_data_len {
        for blk in &blocks {
            if i < blk.len() {
                out.push(blk[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ecs {
            out.push(ec[i]);
        }
    }
    out
}

fn set_func(modules: &mut [bool], func: &mut [bool], size: usize, x: usize, y: usize, dark: bool) {
    let idx = y * size + x;
    modules[idx] = dark;
    func[idx] = true;
}

fn draw_finder(modules: &mut [bool], func: &mut [bool], size: usize, ox: isize, oy: isize) {
    for dy in -1..=7isize {
        for dx in -1..=7isize {
            let x = ox + dx;
            let y = oy + dy;
            if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
                continue;
            }
            let dist = dx.abs().max(dy.abs());
            let dark = if dx < 0 || dx > 6 || dy < 0 || dy > 6 {
                false
            } else {
                let cx = dx - 3;
                let cy = dy - 3;
                let d = cx.abs().max(cy.abs());
                d <= 1 || d == 3
            };
            let _ = dist;
            set_func(modules, func, size, x as usize, y as usize, dark);
        }
    }
}

fn draw_alignment(modules: &mut [bool], func: &mut [bool], size: usize, cx: usize, cy: usize) {
    for dy in -2..=2isize {
        for dx in -2..=2isize {
            let d = dx.abs().max(dy.abs());
            let dark = d == 0 || d == 2;
            set_func(
                modules,
                func,
                size,
                (cx as isize + dx) as usize,
                (cy as isize + dy) as usize,
                dark,
            );
        }
    }
}

fn format_bch(mask: u8) -> u16 {
    // ECC Level M = 00
    let data = (mask & 7) as u16;
    let mut rem = data << 10;
    for bit in (10..15).rev() {
        if (rem & (1 << bit)) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn version_bch(ver: usize) -> u32 {
    let mut rem = (ver as u32) << 12;
    for bit in (12..18).rev() {
        if (rem & (1 << bit)) != 0 {
            rem ^= 0x1F25 << (bit - 12);
        }
    }
    ((ver as u32) << 12) | rem
}

fn draw_format_bits(modules: &mut [bool], func: &mut [bool], size: usize, mask: u8, reserve_only: bool) {
    let bits = if reserve_only { 0 } else { format_bch(mask) };
    for i in 0..15usize {
        let dark = ((bits >> i) & 1) != 0;
        // Copy 1 (around top-left finder)
        let (x1, y1) = match i {
            0..=5 => (8, i),
            6 => (8, 7),
            7 => (8, 8),
            8 => (7, 8),
            _ => (14 - i, 8),
        };
        set_func(modules, func, size, x1, y1, dark);

        // Copy 2 (top-right and bottom-left)
        let (x2, y2) = if i < 8 {
            (size - 1 - i, 8)
        } else {
            (8, size - 15 + i)
        };
        set_func(modules, func, size, x2, y2, dark);
    }
}

fn draw_version_bits(modules: &mut [bool], func: &mut [bool], size: usize, ver: usize) {
    if ver < 7 {
        return;
    }
    let bits = version_bch(ver);
    for i in 0..18usize {
        let dark = ((bits >> i) & 1) != 0;
        let a = i / 3;
        let b = i % 3;
        set_func(modules, func, size, size - 11 + b, a, dark);
        set_func(modules, func, size, a, size - 11 + b, dark);
    }
}

#[inline]
fn mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => ((x + y) & 1) == 0,
        1 => (y & 1) == 0,
        2 => (x % 3) == 0,
        3 => ((x + y) % 3) == 0,
        4 => (((y / 2) + (x / 3)) & 1) == 0,
        5 => ((x * y) % 2 + (x * y) % 3) == 0,
        6 => ((((x * y) % 2) + ((x * y) % 3)) & 1) == 0,
        _ => ((((x + y) % 2) + ((x * y) % 3)) & 1) == 0,
    }
}

fn penalty_score(modules: &[bool], size: usize) -> u32 {
    let mut score = 0u32;

    // Rule 1: runs of >=5 same-color modules in rows and columns
    for r in 0..size {
        let mut run_col = modules[r * size];
        let mut run_len = 1u32;
        for c in 1..size {
            let cur = modules[r * size + c];
            if cur == run_col {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len - 5);
                }
                run_col = cur;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len - 5);
        }
    }
    for c in 0..size {
        let mut run_col = modules[c];
        let mut run_len = 1u32;
        for r in 1..size {
            let cur = modules[r * size + c];
            if cur == run_col {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len - 5);
                }
                run_col = cur;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len - 5);
        }
    }

    // Rule 2: 2x2 same-color blocks
    for r in 0..size - 1 {
        for c in 0..size - 1 {
            let a = modules[r * size + c];
            if a == modules[r * size + c + 1]
                && a == modules[(r + 1) * size + c]
                && a == modules[(r + 1) * size + c + 1]
            {
                score += 3;
            }
        }
    }

    // Rule 3: 1:1:3:1:1 finder-like patterns in rows & columns
    const P1: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
    const P2: [bool; 11] = [false, false, false, false, true, false, true, true, true, false, true];
    for r in 0..size {
        let row = &modules[r * size..(r + 1) * size];
        for c in 0..=size - 11 {
            if row[c..c + 11] == P1 || row[c..c + 11] == P2 {
                score += 40;
            }
        }
    }
    for c in 0..size {
        for r in 0..=size - 11 {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let v = modules[(r + k) * size + c];
                if v != P1[k] {
                    m1 = false;
                }
                if v != P2[k] {
                    m2 = false;
                }
                if !m1 && !m2 {
                    break;
                }
            }
            if m1 || m2 {
                score += 40;
            }
        }
    }

    // Rule 4: dark module ratio deviation from 50%
    let dark_cnt = modules.iter().filter(|&&m| m).count() as i32;
    let total = (size * size) as i32;
    let pct = (dark_cnt * 100) / total;
    let k = ((pct - 50).abs() / 5) as u32;
    score + k * 10
}

pub fn encode(data: &[u8]) -> Option<QrCode> {
    let spec = SPECS.iter().find(|s| {
        let hdr_bits = if s.ver <= 9 { 12 } else { 20 };
        hdr_bits + data.len() * 8 <= s.data_cw * 8
    })?;

    let size = spec.size;
    let mut base = vec![false; size * size];
    let mut func = vec![false; size * size];

    // 1. Finder patterns & separators
    draw_finder(&mut base, &mut func, size, 0, 0);
    draw_finder(&mut base, &mut func, size, (size - 7) as isize, 0);
    draw_finder(&mut base, &mut func, size, 0, (size - 7) as isize);

    // 2. Alignment patterns (avoiding finder boxes)
    for &cy in spec.align {
        for &cx in spec.align {
            let overlaps_tl = cx - 2 <= 8 && cy - 2 <= 8;
            let overlaps_tr = cx + 2 >= size - 8 && cy - 2 <= 8;
            let overlaps_bl = cx - 2 <= 8 && cy + 2 >= size - 8;
            if !overlaps_tl && !overlaps_tr && !overlaps_bl {
                draw_alignment(&mut base, &mut func, size, cx, cy);
            }
        }
    }

    // 3. Timing patterns
    for i in 8..size - 8 {
        let dark = (i & 1) == 0;
        if !func[6 * size + i] {
            set_func(&mut base, &mut func, size, i, 6, dark);
        }
        if !func[i * size + 6] {
            set_func(&mut base, &mut func, size, 6, i, dark);
        }
    }

    // 4. Dark module + format/version reservations
    set_func(&mut base, &mut func, size, 8, 4 * spec.ver + 9, true);
    draw_format_bits(&mut base, &mut func, size, 0, true);
    draw_version_bits(&mut base, &mut func, size, spec.ver);

    // 5. Place interleaved data + EC codewords in zigzag order
    let codewords = build_codewords(spec, data);
    let total_bits = codewords.len() * 8;
    let mut bit_idx = 0usize;
    let mut x = size as isize - 1;
    let mut upward = true;

    while x >= 0 {
        if x == 6 {
            x -= 1;
            continue;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in [0isize, -1] {
                let cx = (x + dx) as usize;
                let idx = y * size + cx;
                if !func[idx] {
                    let dark = if bit_idx < total_bits {
                        let cw = codewords[bit_idx >> 3];
                        ((cw >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    base[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        x -= 2;
        upward = !upward;
    }

    // 6. Pick mask 0..8 with lowest penalty score
    let mut best_mask = 0u8;
    let mut best_score = u32::MAX;
    let mut best_modules = Vec::new();

    for mask in 0..8u8 {
        let mut cand = base.clone();
        let mut cand_func = func.clone();
        for y in 0..size {
            for x in 0..size {
                let idx = y * size + x;
                if !cand_func[idx] && mask_bit(mask, x, y) {
                    cand[idx] = !cand[idx];
                }
            }
        }
        draw_format_bits(&mut cand, &mut cand_func, size, mask, false);
        let sc = penalty_score(&cand, size);
        if sc < best_score {
            best_score = sc;
            best_mask = mask;
            best_modules = cand;
        }
    }
    let _ = best_mask;

    Some(QrCode { size, modules: best_modules })
}
