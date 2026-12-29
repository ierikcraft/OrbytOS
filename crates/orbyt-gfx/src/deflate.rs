//! Compresor DEFLATE (RFC 1951) y CRC-32, sin dependencias del kernel.
//! La descompresión está en [`crate::png::inflate_raw_limited`].

use alloc::vec;
use alloc::vec::Vec;

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC_TABLE: [u32; 256] = crc_table();

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// What came out of [`deflate`].
pub enum Deflated {
    Data(Vec<u8>),
    /// The result would not be smaller than the input: store it as is.
    NotSmaller,
    /// The progress callback asked to stop.
    Cancelled,
}

const WINDOW: usize = 32 * 1024;
const HASH_BITS: u32 = 15;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_CHAIN: usize = 64;
/// A match this long is taken without looking for a better one at the next byte.
const GOOD_MATCH: usize = 64;
const BLOCK_TOKENS: usize = 1 << 15;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXT: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn len_code(len: usize) -> usize {
    LEN_BASE.partition_point(|&b| b as usize <= len) - 1
}

fn dist_code(dist: usize) -> usize {
    DIST_BASE.partition_point(|&b| b as usize <= dist) - 1
}

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    cnt: u32,
}

impl BitWriter {
    fn put(&mut self, v: u32, n: u32) {
        self.buf |= (v as u64) << self.cnt;
        self.cnt += n;
        while self.cnt >= 8 {
            self.out.push(self.buf as u8);
            self.buf >>= 8;
            self.cnt -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.cnt > 0 {
            self.out.push(self.buf as u8);
        }
        self.out
    }
}

/// Huffman code lengths for `freq`, none longer than `limit`. At least two symbols always
/// get a code, so the code is complete (strict decoders reject incomplete ones).
fn code_lengths(freq: &[u32], limit: usize) -> Vec<u8> {
    let mut lens = vec![0u8; freq.len()];
    let mut syms: Vec<(u64, usize)> =
        freq.iter().enumerate().filter(|(_, &f)| f > 0).map(|(i, &f)| (f as u64, i)).collect();
    let mut filler = 0;
    while syms.len() < 2 {
        if !syms.iter().any(|&(_, s)| s == filler) {
            syms.push((1, filler));
        }
        filler += 1;
    }
    syms.sort_unstable();
    let n = syms.len();
    // Two-queue Huffman: leaves 0..n (sorted) and internal nodes n.. (created in order).
    let mut weight: Vec<u64> = syms.iter().map(|s| s.0).collect();
    let mut parent = vec![0usize; 2 * n - 1];
    let (mut leaf, mut inner) = (0usize, n);
    for node in n..2 * n - 1 {
        let mut sum = 0;
        for _ in 0..2 {
            let take_leaf = leaf < n && (inner >= node || weight[leaf] <= weight[inner]);
            let i = if take_leaf { &mut leaf } else { &mut inner };
            sum += weight[*i];
            parent[*i] = node;
            *i += 1;
        }
        weight.push(sum);
    }
    let mut depth = vec![0usize; 2 * n - 1];
    let mut counts = vec![0u32; limit + 1];
    for i in (0..2 * n - 2).rev() {
        depth[i] = depth[parent[i]] + 1;
        if i < n {
            counts[depth[i].min(limit)] += 1;
        }
    }
    // Clamping long codes over-subscribes the code: lengthen shorter ones until it fits.
    let mut total: u32 = (1..=limit).map(|l| counts[l] << (limit - l)).sum();
    while total > 1 << limit {
        counts[limit] -= 1;
        for l in (1..limit).rev() {
            if counts[l] > 0 {
                counts[l] -= 1;
                counts[l + 1] += 2;
                break;
            }
        }
        total -= 1;
    }
    let mut next = 0;
    for l in (1..=limit).rev() {
        for _ in 0..counts[l] {
            lens[syms[next].1] = l as u8;
            next += 1;
        }
    }
    lens
}

/// Canonical codes for `lens`, bit-reversed so they can be written LSB first.
fn codes(lens: &[u8]) -> Vec<u16> {
    let mut counts = [0u32; 16];
    for &l in lens {
        counts[l as usize] += 1;
    }
    counts[0] = 0;
    let mut next = [0u32; 16];
    let mut code = 0;
    for l in 1..16 {
        code = (code + counts[l - 1]) << 1;
        next[l] = code;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            (c as u16).reverse_bits() >> (16 - l as u32)
        })
        .collect()
}

fn fixed_ll_lengths() -> Vec<u8> {
    (0..288).map(|i| if i < 144 { 8 } else if i < 256 { 9 } else if i < 280 { 7 } else { 8 }).collect()
}

/// Run-length encodes the code lengths: (symbol, extra bits value, extra bits count).
fn encode_lengths(lens: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lens.len() {
        let v = lens[i];
        let mut run = lens[i..].iter().take_while(|&&x| x == v).count();
        i += run;
        if v == 0 {
            while run >= 11 {
                let k = run.min(138);
                out.push((18, (k - 11) as u8, 7));
                run -= k;
            }
            if run >= 3 {
                out.push((17, (run - 3) as u8, 3));
                run = 0;
            }
        } else {
            out.push((v, 0, 0));
            run -= 1;
            while run >= 3 {
                let k = run.min(6);
                out.push((16, (k - 3) as u8, 2));
                run -= k;
            }
        }
        for _ in 0..run {
            out.push((v, 0, 0));
        }
    }
    out
}

/// Tokens are `len << 16 | dist`; `dist == 0` means a literal byte in the high half.
fn write_block(w: &mut BitWriter, tokens: &[u32], raw: &[u8], last: bool) {
    let mut ll_freq = vec![0u32; 286];
    let mut d_freq = vec![0u32; 30];
    let mut extra_bits = 0u64;
    ll_freq[256] = 1;
    for &t in tokens {
        let (hi, dist) = ((t >> 16) as usize, (t & 0xFFFF) as usize);
        if dist == 0 {
            ll_freq[hi] += 1;
        } else {
            let (lc, dc) = (len_code(hi), dist_code(dist));
            ll_freq[257 + lc] += 1;
            d_freq[dc] += 1;
            extra_bits += LEN_EXT[lc] as u64 + DIST_EXT[dc] as u64;
        }
    }
    let ll_lens = code_lengths(&ll_freq, 15);
    let d_lens = code_lengths(&d_freq, 15);
    let hlit = ll_lens.iter().rposition(|&l| l > 0).map_or(257, |p| p + 1).max(257);
    let hdist = d_lens.iter().rposition(|&l| l > 0).map_or(1, |p| p + 1);
    let mut all = ll_lens[..hlit].to_vec();
    all.extend_from_slice(&d_lens[..hdist]);
    let rle = encode_lengths(&all);
    let mut cl_freq = [0u32; 19];
    for r in &rle {
        cl_freq[r.0 as usize] += 1;
    }
    let cl_lens = code_lengths(&cl_freq, 7);
    let hclen = CL_ORDER.iter().rposition(|&s| cl_lens[s] > 0).map_or(4, |p| p + 1).max(4);

    let cost = |freq: &[u32], lens: &[u8]| -> u64 { freq.iter().zip(lens).map(|(&f, &l)| f as u64 * l as u64).sum() };
    let head: u64 = 14 + 3 * hclen as u64 + rle.iter().map(|r| (cl_lens[r.0 as usize] + r.2) as u64).sum::<u64>();
    let dynamic = head + cost(&ll_freq, &ll_lens) + cost(&d_freq, &d_lens) + extra_bits;
    let fixed_ll = fixed_ll_lengths();
    let fixed_d = [5u8; 30];
    let fixed = cost(&ll_freq, &fixed_ll) + cost(&d_freq, &fixed_d) + extra_bits;
    let stored = (raw.len() as u64 + 5 * (raw.len() as u64 / 65535 + 1)) * 8;

    if stored < dynamic.min(fixed) {
        let mut chunks = raw.chunks(65535).peekable();
        while let Some(c) = chunks.next() {
            w.put((last && chunks.peek().is_none()) as u32, 3);
            if w.cnt > 0 {
                let pad = 8 - w.cnt;
                w.put(0, pad);
            }
            w.put(c.len() as u32, 16);
            w.put(!(c.len() as u32) & 0xFFFF, 16);
            w.out.extend_from_slice(c);
        }
        return;
    }
    w.put(last as u32, 1);
    let (ll_lens, d_lens) = if fixed <= dynamic {
        w.put(1, 2);
        (fixed_ll, fixed_d.to_vec())
    } else {
        w.put(2, 2);
        w.put(hlit as u32 - 257, 5);
        w.put(hdist as u32 - 1, 5);
        w.put(hclen as u32 - 4, 4);
        for &s in &CL_ORDER[..hclen] {
            w.put(cl_lens[s] as u32, 3);
        }
        let cl_codes = codes(&cl_lens);
        for &(s, v, n) in &rle {
            w.put(cl_codes[s as usize] as u32, cl_lens[s as usize] as u32);
            w.put(v as u32, n as u32);
        }
        (ll_lens, d_lens)
    };
    let (ll_codes, d_codes) = (codes(&ll_lens), codes(&d_lens));
    for &t in tokens {
        let (hi, dist) = ((t >> 16) as usize, (t & 0xFFFF) as usize);
        if dist == 0 {
            w.put(ll_codes[hi] as u32, ll_lens[hi] as u32);
        } else {
            let (lc, dc) = (len_code(hi), dist_code(dist));
            w.put(ll_codes[257 + lc] as u32, ll_lens[257 + lc] as u32);
            w.put((hi - LEN_BASE[lc] as usize) as u32, LEN_EXT[lc] as u32);
            w.put(d_codes[dc] as u32, d_lens[dc] as u32);
            w.put((dist - DIST_BASE[dc] as usize) as u32, DIST_EXT[dc] as u32);
        }
    }
    w.put(ll_codes[256] as u32, ll_lens[256] as u32);
}

struct Matcher<'a> {
    data: &'a [u8],
    /// Position + 1 of the last string with each hash (0 = none).
    head: Vec<u32>,
    prev: Vec<u32>,
}

impl Matcher<'_> {
    fn hash(&self, i: usize) -> usize {
        let v = self.data[i] as u32 | (self.data[i + 1] as u32) << 8 | (self.data[i + 2] as u32) << 16;
        (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
    }

    fn insert(&mut self, i: usize) {
        if i + MIN_MATCH <= self.data.len() {
            let h = self.hash(i);
            self.prev[i % WINDOW] = self.head[h];
            self.head[h] = i as u32 + 1;
        }
    }

    /// Longest earlier match for the string at `i` (which must not be inserted yet).
    fn find(&self, i: usize) -> (usize, usize) {
        let max = (self.data.len() - i).min(MAX_MATCH);
        if max < MIN_MATCH {
            return (0, 0);
        }
        let (mut best, mut best_dist) = (MIN_MATCH - 1, 0);
        let mut cand = self.head[self.hash(i)] as usize;
        for _ in 0..MAX_CHAIN {
            if cand == 0 || i - (cand - 1) > WINDOW {
                break;
            }
            let p = cand - 1;
            if self.data[p + best] == self.data[i + best] {
                let l = self.data[p..].iter().zip(&self.data[i..i + max]).take_while(|(a, b)| a == b).count();
                if l > best {
                    best = l;
                    best_dist = i - p;
                    if l == max {
                        break;
                    }
                }
            }
            let next = self.prev[p % WINDOW] as usize;
            // Older entries are overwritten once the window moves on.
            if next >= cand {
                break;
            }
            cand = next;
        }
        if best_dist == 0 || (best == MIN_MATCH && best_dist > 4096) {
            (0, 0)
        } else {
            (best, best_dist)
        }
    }
}

/// Compresses `data` as one raw DEFLATE stream. `progress` receives the bytes consumed so
/// far and returns `false` to cancel.
pub fn deflate(data: &[u8], progress: &mut dyn FnMut(usize) -> bool) -> Deflated {
    let mut w = BitWriter { out: Vec::new(), buf: 0, cnt: 0 };
    let mut m = Matcher { data, head: vec![0; 1 << HASH_BITS], prev: vec![0; WINDOW] };
    let mut tokens: Vec<u32> = Vec::with_capacity(BLOCK_TOKENS + 1);
    let mut block_start = 0;
    let mut i = 0;
    let mut pending = None;
    while i < data.len() {
        let (len, dist) = pending.take().unwrap_or_else(|| m.find(i));
        m.insert(i);
        let mut step = 1;
        if len >= MIN_MATCH {
            // Lazy matching: a longer match one byte later wins.
            let next = if len < GOOD_MATCH && i + 1 < data.len() { m.find(i + 1) } else { (0, 0) };
            if next.0 > len {
                tokens.push((data[i] as u32) << 16);
                pending = Some(next);
            } else {
                tokens.push((len as u32) << 16 | dist as u32);
                for k in i + 1..i + len {
                    m.insert(k);
                }
                step = len;
            }
        } else {
            tokens.push((data[i] as u32) << 16);
        }
        i += step;
        if tokens.len() >= BLOCK_TOKENS && i < data.len() {
            write_block(&mut w, &tokens, &data[block_start..i], false);
            tokens.clear();
            block_start = i;
            if w.out.len() >= data.len() {
                return Deflated::NotSmaller;
            }
            if !progress(i) {
                return Deflated::Cancelled;
            }
        }
    }
    write_block(&mut w, &tokens, &data[block_start..], true);
    let out = w.finish();
    if out.len() >= data.len() {
        Deflated::NotSmaller
    } else {
        Deflated::Data(out)
    }
}
