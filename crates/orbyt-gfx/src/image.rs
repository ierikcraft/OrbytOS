//! Decoders for the common photo formats: PNG (see `png`), JPEG (baseline and
//! progressive), GIF (first frame), BMP and WebP (see `webp`). Everything decodes to straight RGBA8.

use alloc::vec;
use alloc::vec::Vec;

use crate::png::{decode_png, DecodedPng};

pub type DecodedImage = DecodedPng;

const MAX_DIM: u32 = 8192;

/// Decodes any supported image, picking the format from its magic bytes.
pub fn decode_image(data: &[u8]) -> Result<DecodedImage, &'static str> {
    if data.len() < 8 {
        return Err("Imagen vacía");
    }
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        return decode_png(data);
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        return decode_jpeg(data);
    }
    if data.starts_with(b"GIF8") {
        return decode_gif(data);
    }
    if data.starts_with(b"BM") {
        return decode_bmp(data);
    }
    if data.len() > 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return crate::webp::decode_webp(data);
    }
    Err("Formato de imagen no reconocido")
}

/// File extensions `decode_image` understands.
pub fn is_image_filename(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".jfif", ".gif", ".bmp", ".webp"].iter().any(|e| l.ends_with(e))
}

/// Bilinear resize of an RGBA buffer.
pub fn resize_rgba_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return out;
    }
    let (sw_i, sh_i) = (sw as i64, sh as i64);
    for y in 0..dh as i64 {
        let fy = ((y * 2 + 1) * sh_i * 128 / (dh as i64 * 2) - 64).max(0);
        let y0 = (fy >> 8).min(sh_i - 1);
        let y1 = (y0 + 1).min(sh_i - 1);
        let wy = fy & 255;
        for x in 0..dw as i64 {
            let fx = ((x * 2 + 1) * sw_i * 128 / (dw as i64 * 2) - 64).max(0);
            let x0 = (fx >> 8).min(sw_i - 1);
            let x1 = (x0 + 1).min(sw_i - 1);
            let wx = fx & 255;
            let o = ((y * dw as i64 + x) * 4) as usize;
            for c in 0..4 {
                let p = |xx: i64, yy: i64| src[((yy * sw_i + xx) * 4) as usize + c] as i64;
                let top = p(x0, y0) * (256 - wx) + p(x1, y0) * wx;
                let bot = p(x0, y1) * (256 - wx) + p(x1, y1) * wx;
                out[o + c] = ((top * (256 - wy) + bot * wy) >> 16) as u8;
            }
        }
    }
    out
}

/// Precompute 8-bit fixed-point source intervals `(start, end, fp0, fp1, total_weight)`
/// for box/area downscaling (`dst_dim < src_dim`).
fn area_spans(src_dim: u32, dst_dim: u32) -> Vec<(usize, usize, u64, u64, u64)> {
    let s = src_dim as u64;
    let d = dst_dim as u64;
    let mut spans = Vec::with_capacity(dst_dim as usize);
    for idx in 0..d {
        let fp0 = (idx * s * 256) / d;
        let fp1 = ((idx + 1) * s * 256) / d;
        let total_w = fp1.saturating_sub(fp0).max(1);
        let start = (fp0 >> 8) as usize;
        let end = (((fp1.saturating_sub(1)) >> 8) as usize).min(src_dim as usize - 1);
        spans.push((start, end, fp0, fp1, total_w));
    }
    spans
}

/// Best-quality resize for real images (icons, photos, app images):
/// - small pixel-art sprites (≤ 32 px) enlarged by an exact integer factor stay crisp (nearest);
/// - everything else is filtered (area when shrinking, bilinear when enlarging) in
///   premultiplied alpha, so transparent edges don't get dark/coloured fringes.
pub fn resize_rgba_smart(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let dst_bytes = (dw as usize).saturating_mul(dh as usize).saturating_mul(4);
    let src_bytes = (sw as usize).saturating_mul(sh as usize).saturating_mul(4);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < src_bytes {
        return vec![0u8; dst_bytes];
    }
    if sw == dw && sh == dh {
        return src[..src_bytes].to_vec();
    }
    if sw <= 32 && sh <= 32 && dw % sw == 0 && dh % sh == 0 && dw / sw == dh / sh {
        return crate::png::resize_rgba_nearest(src, sw, sh, dw, dh);
    }
    let mut pre = src[..src_bytes].to_vec();
    let mut has_alpha = false;
    for p in pre.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 255 {
            has_alpha = true;
            for c in 0..3 {
                p[c] = ((p[c] as u32 * a + 127) / 255) as u8;
            }
        }
    }
    let mut out = resize_rgba_area(&pre, sw, sh, dw, dh);
    if has_alpha {
        for p in out.chunks_exact_mut(4) {
            let a = p[3] as u32;
            if a == 0 {
                p[0] = 0;
                p[1] = 0;
                p[2] = 0;
            } else if a < 255 {
                for c in 0..3 {
                    p[c] = ((p[c] as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
    out
}

/// Two-pass separable area/box filter for crisp anti-aliased downscaling of RGBA buffers;
/// falls back to `resize_rgba_bilinear` when upscaling.
pub fn resize_rgba_area(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let dst_bytes = (dw as usize).saturating_mul(dh as usize).saturating_mul(4);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return vec![0u8; dst_bytes];
    }
    let src_bytes = (sw as usize).saturating_mul(sh as usize).saturating_mul(4);
    if src.len() < src_bytes {
        return vec![0u8; dst_bytes];
    }
    if sw == dw && sh == dh {
        return src[..src_bytes].to_vec();
    }
    if dw >= sw && dh >= sh {
        return resize_rgba_bilinear(src, sw, sh, dw, dh);
    }

    // Pass 1: Horizontal resample (`sw x sh` -> `dw x sh`)
    let dw_u = dw as usize;
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let mut tmp = vec![0u8; dw_u * sh_u * 4];

    if dw == sw {
        tmp.copy_from_slice(&src[..src_bytes]);
    } else if dw < sw {
        let h_spans = area_spans(sw, dw);
        for y in 0..sh_u {
            let s_row = &src[y * sw_u * 4..(y + 1) * sw_u * 4];
            let d_row = &mut tmp[y * dw_u * 4..(y + 1) * dw_u * 4];
            for (dx, &(sx_start, sx_end, x0_fp, x1_fp, total_w)) in h_spans.iter().enumerate() {
                let mut acc = [0u64; 4];
                for sx in sx_start..=sx_end {
                    let seg_l = x0_fp.max((sx as u64) << 8);
                    let seg_r = x1_fp.min(((sx as u64) + 1) << 8);
                    let w = seg_r.saturating_sub(seg_l);
                    let so = sx * 4;
                    acc[0] += s_row[so] as u64 * w;
                    acc[1] += s_row[so + 1] as u64 * w;
                    acc[2] += s_row[so + 2] as u64 * w;
                    acc[3] += s_row[so + 3] as u64 * w;
                }
                let doff = dx * 4;
                let half = total_w / 2;
                for c in 0..4 {
                    d_row[doff + c] = ((acc[c] + half) / total_w).min(255) as u8;
                }
            }
        }
    } else {
        // Horizontal upscale (1D linear), paired with vertical downscale below
        let (sw_i, dw_i) = (sw as i64, dw as i64);
        for y in 0..sh_u {
            let s_row = &src[y * sw_u * 4..(y + 1) * sw_u * 4];
            let d_row = &mut tmp[y * dw_u * 4..(y + 1) * dw_u * 4];
            for dx in 0..dw_i {
                let fx = ((dx * 2 + 1) * sw_i * 128 / (dw_i * 2) - 64).max(0);
                let x0 = (fx >> 8).min(sw_i - 1) as usize;
                let x1 = (x0 + 1).min(sw_u - 1);
                let wx = (fx & 255) as i64;
                let doff = (dx as usize) * 4;
                for c in 0..4 {
                    let v0 = s_row[x0 * 4 + c] as i64;
                    let v1 = s_row[x1 * 4 + c] as i64;
                    d_row[doff + c] = ((v0 * (256 - wx) + v1 * wx + 128) >> 8) as u8;
                }
            }
        }
    }

    if dh == sh {
        return tmp;
    }

    // Pass 2: Vertical resample (`dw x sh` -> `dw x dh`)
    let mut out = vec![0u8; dst_bytes];
    let row_bytes = dw_u * 4;
    if dh < sh {
        let v_spans = area_spans(sh, dh);
        let mut row_acc = vec![[0u64; 4]; dw_u];
        for (dy, &(sy_start, sy_end, y0_fp, y1_fp, total_w)) in v_spans.iter().enumerate() {
            for cell in row_acc.iter_mut() {
                *cell = [0u64; 4];
            }
            for sy in sy_start..=sy_end {
                let seg_t = y0_fp.max((sy as u64) << 8);
                let seg_b = y1_fp.min(((sy as u64) + 1) << 8);
                let w = seg_b.saturating_sub(seg_t);
                let t_row = &tmp[sy * row_bytes..(sy + 1) * row_bytes];
                for dx in 0..dw_u {
                    let to = dx * 4;
                    row_acc[dx][0] += t_row[to] as u64 * w;
                    row_acc[dx][1] += t_row[to + 1] as u64 * w;
                    row_acc[dx][2] += t_row[to + 2] as u64 * w;
                    row_acc[dx][3] += t_row[to + 3] as u64 * w;
                }
            }
            let o_row = &mut out[dy * row_bytes..(dy + 1) * row_bytes];
            let half = total_w / 2;
            for dx in 0..dw_u {
                let oo = dx * 4;
                for c in 0..4 {
                    o_row[oo + c] = ((row_acc[dx][c] + half) / total_w).min(255) as u8;
                }
            }
        }
    } else {
        // Vertical upscale (1D linear)
        let (sh_i, dh_i) = (sh as i64, dh as i64);
        for dy in 0..dh_i {
            let fy = ((dy * 2 + 1) * sh_i * 128 / (dh_i * 2) - 64).max(0);
            let y0 = (fy >> 8).min(sh_i - 1) as usize;
            let y1 = (y0 + 1).min(sh_u - 1);
            let wy = (fy & 255) as i64;
            let r0 = &tmp[y0 * row_bytes..(y0 + 1) * row_bytes];
            let r1 = &tmp[y1 * row_bytes..(y1 + 1) * row_bytes];
            let o_row = &mut out[(dy as usize) * row_bytes..((dy as usize) + 1) * row_bytes];
            for i in 0..row_bytes {
                o_row[i] = ((r0[i] as i64 * (256 - wy) + r1[i] as i64 * wy + 128) >> 8) as u8;
            }
        }
    }

    out
}

// ───────────────────────────── JPEG ─────────────────────────────

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61,
    54, 47, 55, 62, 63,
];

// COS[x][u] = a(u) * cos((2x+1)uπ/16) / 2
const COS: [[f32; 8]; 8] = [
    [0.353553391, 0.490392640, 0.461939766, 0.415734806, 0.353553391, 0.277785117, 0.191341716, 0.097545161],
    [0.353553391, 0.415734806, 0.191341716, -0.097545161, -0.353553391, -0.490392640, -0.461939766, -0.277785117],
    [0.353553391, 0.277785117, -0.191341716, -0.490392640, -0.353553391, 0.097545161, 0.461939766, 0.415734806],
    [0.353553391, 0.097545161, -0.461939766, -0.277785117, 0.353553391, 0.415734806, -0.191341716, -0.490392640],
    [0.353553391, -0.097545161, -0.461939766, 0.277785117, 0.353553391, -0.415734806, -0.191341716, 0.490392640],
    [0.353553391, -0.277785117, -0.191341716, 0.490392640, -0.353553391, -0.097545161, 0.461939766, -0.415734806],
    [0.353553391, -0.415734806, 0.191341716, 0.097545161, -0.353553391, 0.490392640, -0.461939766, 0.277785117],
    [0.353553391, -0.490392640, 0.461939766, -0.415734806, 0.353553391, -0.277785117, 0.191341716, -0.097545161],
];

#[derive(Clone)]
struct Huffman {
    maxcode: [i32; 18],
    valptr: [i32; 17],
    mincode: [i32; 17],
    vals: Vec<u8>,
    fast: [(u8, u8); 256],
    present: bool,
}

impl Default for Huffman {
    fn default() -> Self {
        Self {
            maxcode: [0; 18],
            valptr: [0; 17],
            mincode: [0; 17],
            vals: Vec::new(),
            fast: [(0, 0); 256],
            present: false,
        }
    }
}

impl Huffman {
    fn build(counts: &[u8; 16], vals: &[u8]) -> Self {
        let mut h = Huffman { vals: vals.to_vec(), present: true, ..Default::default() };
        let mut code = 0i32;
        let mut k = 0i32;
        for l in 1..=16usize {
            let n = counts[l - 1] as i32;
            if n == 0 {
                h.maxcode[l] = -1;
            } else {
                h.valptr[l] = k;
                h.mincode[l] = code;
                code += n;
                k += n;
                h.maxcode[l] = code - 1;
            }
            code <<= 1;
        }
        h.maxcode[17] = i32::MAX;
        for l in 1..=8usize {
            if h.maxcode[l] >= 0 {
                let shift = 8 - l;
                let span = 1usize << shift;
                for c in h.mincode[l]..=h.maxcode[l] {
                    if c < 0 || (c as usize) >= (1usize << l) {
                        continue;
                    }
                    let idx = (h.valptr[l] + c - h.mincode[l]) as usize;
                    if let Some(&sym) = h.vals.get(idx) {
                        let base = (c as usize) << shift;
                        for i in 0..span {
                            h.fast[base + i] = (sym, l as u8);
                        }
                    }
                }
            }
        }
        h
    }
}

struct Component {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    bpl: usize, // blocks per line (padded to whole MCUs)
    bpc: usize, // blocks per column
    coefs: Vec<i16>,
    dc_pred: i32,
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u32,
    n: u32,
}

impl<'a> Bits<'a> {
    #[inline]
    fn fill(&mut self) {
        while self.n <= 24 {
            let mut b = 0u32;
            if self.pos < self.d.len() {
                let c = self.d[self.pos];
                if c == 0xFF {
                    let nx = self.d.get(self.pos + 1).copied().unwrap_or(0);
                    if nx == 0 {
                        b = 0xFF;
                        self.pos += 2;
                    } // a marker: feed zeros without consuming it
                } else {
                    b = c as u32;
                    self.pos += 1;
                }
            }
            self.buf |= b << (24 - self.n);
            self.n += 8;
        }
    }
    #[inline]
    fn bit(&mut self) -> u32 {
        if self.n == 0 {
            self.fill();
        }
        let b = self.buf >> 31;
        self.buf <<= 1;
        self.n -= 1;
        b
    }
    #[inline]
    fn bits(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        if self.n < k {
            self.fill();
        }
        let v = self.buf >> (32 - k);
        self.buf <<= k;
        self.n -= k;
        v
    }
    #[inline]
    fn decode(&mut self, h: &Huffman) -> Result<u8, &'static str> {
        if self.n < 16 {
            self.fill();
        }
        let (sym, len) = h.fast[(self.buf >> 24) as usize];
        if len != 0 {
            self.buf <<= len as u32;
            self.n -= len as u32;
            return Ok(sym);
        }
        let mut code = 0i32;
        for l in 1..=16usize {
            code = (code << 1) | self.bit() as i32;
            if h.maxcode[l] >= 0 && code <= h.maxcode[l] {
                let idx = h.valptr[l] + code - h.mincode[l];
                return h.vals.get(idx as usize).copied().ok_or("JPEG: Huffman");
            }
        }
        Err("JPEG: código Huffman inválido")
    }
    fn reset(&mut self) {
        self.buf = 0;
        self.n = 0;
        if self.pos + 1 < self.d.len() && self.d[self.pos] == 0xFF && (0xD0..=0xD7).contains(&self.d[self.pos + 1]) {
            self.pos += 2;
        }
    }
}

#[inline]
fn extend(v: u32, s: u32) -> i32 {
    if s == 0 {
        return 0;
    }
    let v = v as i32;
    if v < (1 << (s - 1)) {
        v - (1 << s) + 1
    } else {
        v
    }
}

fn be16(d: &[u8], p: usize) -> usize {
    ((d[p] as usize) << 8) | d[p + 1] as usize
}

pub fn decode_jpeg(d: &[u8]) -> Result<DecodedImage, &'static str> {
    let mut qt = [[1u16; 64]; 4];
    let mut dc_tabs: [Huffman; 4] = Default::default();
    let mut ac_tabs: [Huffman; 4] = Default::default();
    let mut comps: Vec<Component> = Vec::new();
    let (mut width, mut height) = (0usize, 0usize);
    let (mut hmax, mut vmax) = (1usize, 1usize);
    let (mut mcux, mut mcuy) = (0usize, 0usize);
    let mut progressive = false;
    let mut restart = 0usize;
    let mut adobe_transform: Option<u8> = None;
    let mut eobrun: u32 = 0;
    let mut p = 2usize;

    loop {
        while p < d.len() && d[p] != 0xFF {
            p += 1;
        }
        while p < d.len() && d[p] == 0xFF {
            p += 1;
        }
        if p >= d.len() {
            break;
        }
        let m = d[p];
        p += 1;
        if m == 0xD9 {
            break;
        }
        if (0xD0..=0xD7).contains(&m) || m == 0x01 {
            continue;
        }
        if p + 2 > d.len() {
            break;
        }
        let len = be16(d, p);
        if len < 2 || p + len > d.len() {
            return Err("JPEG: segmento truncado");
        }
        let seg = &d[p + 2..p + len];
        match m {
            0xC0 | 0xC1 | 0xC2 => {
                progressive = m == 0xC2;
                if seg.len() < 6 || seg[0] != 8 {
                    return Err("JPEG: precisión no soportada");
                }
                height = be16(seg, 1);
                width = be16(seg, 3);
                let nc = seg[5] as usize;
                if width == 0 || height == 0 || width as u32 > MAX_DIM || height as u32 > MAX_DIM {
                    return Err("JPEG: tamaño no soportado");
                }
                if nc == 0 || nc > 4 || seg.len() < 6 + nc * 3 {
                    return Err("JPEG: componentes");
                }
                comps.clear();
                for i in 0..nc {
                    let b = 6 + i * 3;
                    let (h, v) = ((seg[b + 1] >> 4) as usize, (seg[b + 1] & 15) as usize);
                    if h == 0 || v == 0 || h > 4 || v > 4 {
                        return Err("JPEG: muestreo");
                    }
                    comps.push(Component { id: seg[b], h, v, tq: (seg[b + 2] & 3) as usize, td: 0, ta: 0, bpl: 0, bpc: 0, coefs: Vec::new(), dc_pred: 0 });
                }
                hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
                vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
                mcux = width.div_ceil(8 * hmax);
                mcuy = height.div_ceil(8 * vmax);
                for c in comps.iter_mut() {
                    c.bpl = mcux * c.h;
                    c.bpc = mcuy * c.v;
                    c.coefs = vec![0i16; c.bpl * c.bpc * 64];
                }
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return Err("JPEG: codificación no soportada"),
            0xC4 => {
                let mut q = 0usize;
                while q + 17 <= seg.len() {
                    let (tc, th) = (seg[q] >> 4, (seg[q] & 3) as usize);
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[q + 1..q + 17]);
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    if q + 17 + total > seg.len() {
                        return Err("JPEG: DHT");
                    }
                    let t = Huffman::build(&counts, &seg[q + 17..q + 17 + total]);
                    if tc == 0 {
                        dc_tabs[th] = t;
                    } else {
                        ac_tabs[th] = t;
                    }
                    q += 17 + total;
                }
            }
            0xDB => {
                let mut q = 0usize;
                while q < seg.len() {
                    let (pq, tq) = (seg[q] >> 4, (seg[q] & 3) as usize);
                    q += 1;
                    for k in 0..64 {
                        let v = if pq == 0 {
                            let v = *seg.get(q).ok_or("JPEG: DQT")? as u16;
                            q += 1;
                            v
                        } else {
                            if q + 1 >= seg.len() {
                                return Err("JPEG: DQT");
                            }
                            let v = be16(seg, q) as u16;
                            q += 2;
                            v
                        };
                        qt[tq][ZIGZAG[k]] = v;
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart = be16(seg, 0);
                }
            }
            0xEE => {
                if seg.len() >= 12 && &seg[0..5] == b"Adobe" {
                    adobe_transform = Some(seg[11]);
                }
            }
            0xDA => {
                if comps.is_empty() {
                    return Err("JPEG: SOS antes de SOF");
                }
                let ns = seg[0] as usize;
                if ns == 0 || seg.len() < 1 + ns * 2 + 3 {
                    return Err("JPEG: SOS");
                }
                let mut sc: Vec<usize> = Vec::new();
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let tbl = seg[2 + i * 2];
                    let ci = comps.iter().position(|c| c.id == cid).ok_or("JPEG: componente de SOS")?;
                    comps[ci].td = (tbl >> 4) as usize & 3;
                    comps[ci].ta = (tbl & 15) as usize & 3;
                    sc.push(ci);
                }
                let b = 1 + ns * 2;
                let (ss, se, ah, al) = (seg[b] as usize, (seg[b + 1] as usize).min(63), (seg[b + 2] >> 4) as u32, (seg[b + 2] & 15) as u32);
                let mut bits = Bits { d, pos: p + len, buf: 0, n: 0 };
                for &ci in &sc {
                    comps[ci].dc_pred = 0;
                }
                eobrun = 0;
                let single = sc.len() == 1;
                let (ux, uy) = if single {
                    let c = &comps[sc[0]];
                    ((width * c.h).div_ceil(8 * hmax), (height * c.v).div_ceil(8 * vmax))
                } else {
                    (mcux, mcuy)
                };
                let total_units = ux * uy;
                for unit in 0..total_units {
                    if restart > 0 && unit > 0 && unit % restart == 0 {
                        bits.reset();
                        for &ci in &sc {
                            comps[ci].dc_pred = 0;
                        }
                        eobrun = 0;
                    }
                    let (mx, my) = (unit % ux, unit / ux);
                    for &ci in &sc {
                        let (ch, cv) = if single { (1, 1) } else { (comps[ci].h, comps[ci].v) };
                        for by in 0..cv {
                            for bx in 0..ch {
                                let (row, col) = if single { (my, mx) } else { (my * comps[ci].v + by, mx * comps[ci].h + bx) };
                                let c = &mut comps[ci];
                                let off = (row * c.bpl + col) * 64;
                                let blk = &mut c.coefs[off..off + 64];
                                if !progressive {
                                    let dct = &dc_tabs[c.td];
                                    let act = &ac_tabs[c.ta];
                                    let s = bits.decode(dct)? as u32;
                                    let diff = extend(bits.bits(s), s);
                                    c.dc_pred += diff;
                                    blk[0] = c.dc_pred as i16;
                                    let mut k = 1usize;
                                    while k < 64 {
                                        let rs = bits.decode(act)?;
                                        let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
                                        if s == 0 {
                                            if r == 15 {
                                                k += 16;
                                                continue;
                                            }
                                            break;
                                        }
                                        k += r;
                                        if k > 63 {
                                            break;
                                        }
                                        blk[ZIGZAG[k]] = extend(bits.bits(s), s) as i16;
                                        k += 1;
                                    }
                                } else if ss == 0 {
                                    // DC scans (first / refine)
                                    if ah == 0 {
                                        let s = bits.decode(&dc_tabs[c.td])? as u32;
                                        c.dc_pred += extend(bits.bits(s), s);
                                        blk[0] = (c.dc_pred << al) as i16;
                                    } else if bits.bit() != 0 {
                                        blk[0] |= (1 << al) as i16;
                                    }
                                } else if ah == 0 {
                                    // AC first
                                    if eobrun > 0 {
                                        eobrun -= 1;
                                        continue;
                                    }
                                    let act = &ac_tabs[c.ta];
                                    let mut k = ss;
                                    while k <= se {
                                        let rs = bits.decode(act)?;
                                        let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
                                        if s == 0 {
                                            if r < 15 {
                                                eobrun = (1 << r) - 1;
                                                if r > 0 {
                                                    eobrun += bits.bits(r);
                                                }
                                                break;
                                            }
                                            k += 16;
                                            continue;
                                        }
                                        k += r as usize;
                                        if k > 63 {
                                            break;
                                        }
                                        blk[ZIGZAG[k]] = (extend(bits.bits(s), s) * (1 << al)) as i16;
                                        k += 1;
                                    }
                                } else {
                                    // AC refine
                                    let p1 = 1i16 << al;
                                    let m1 = -1i16 << al;
                                    let mut k = ss;
                                    if eobrun == 0 {
                                        let act = &ac_tabs[c.ta];
                                        while k <= se {
                                            let rs = bits.decode(act)?;
                                            let mut r = (rs >> 4) as i32;
                                            let s = rs & 15;
                                            let mut val = 0i16;
                                            if s != 0 {
                                                val = if bits.bit() != 0 { p1 } else { m1 };
                                            } else if r != 15 {
                                                eobrun = 1 << r;
                                                if r > 0 {
                                                    eobrun += bits.bits(r as u32);
                                                }
                                                break;
                                            }
                                            while k <= se {
                                                let z = ZIGZAG[k];
                                                if blk[z] != 0 {
                                                    if bits.bit() != 0 && (blk[z] & p1) == 0 {
                                                        blk[z] += if blk[z] >= 0 { p1 } else { m1 };
                                                    }
                                                } else {
                                                    r -= 1;
                                                    if r < 0 {
                                                        break;
                                                    }
                                                }
                                                k += 1;
                                            }
                                            if val != 0 && k <= se {
                                                blk[ZIGZAG[k]] = val;
                                            }
                                            k += 1;
                                        }
                                    }
                                    if eobrun > 0 {
                                        while k <= se {
                                            let z = ZIGZAG[k];
                                            if blk[z] != 0 && bits.bit() != 0 && (blk[z] & p1) == 0 {
                                                blk[z] += if blk[z] >= 0 { p1 } else { m1 };
                                            }
                                            k += 1;
                                        }
                                        eobrun -= 1;
                                    }
                                }
                            }
                        }
                    }
                }
                // Skip to the next real marker.
                let mut q = bits.pos;
                while q + 1 < d.len() && !(d[q] == 0xFF && d[q + 1] != 0 && !(0xD0..=0xD7).contains(&d[q + 1])) {
                    q += 1;
                }
                p = q;
                continue;
            }
            _ => {}
        }
        p += len;
    }

    if comps.is_empty() || width == 0 {
        return Err("JPEG: sin imagen");
    }

    // Dequantise + IDCT every block into per-component planes.
    let mut planes: Vec<Vec<u8>> = Vec::new();
    for c in &comps {
        let pw = c.bpl * 8;
        let mut plane = vec![0u8; pw * c.bpc * 8];
        let q = &qt[c.tq];
        let mut tmp = [0f32; 64];
        let mut blkf = [0f32; 64];
        for by in 0..c.bpc {
            for bx in 0..c.bpl {
                let off = (by * c.bpl + bx) * 64;
                let blk = &c.coefs[off..off + 64];
                if blk[1..64].iter().all(|&v| v == 0) {
                    let s = 0.353553391f32 * (0.353553391f32 * (blk[0] as f32 * q[0] as f32));
                    let val = s + 128.0;
                    let px = if val <= 0.0 { 0 } else if val >= 255.0 { 255 } else { (val + 0.5) as u8 };
                    for y in 0..8 {
                        let row_start = (by * 8 + y) * pw + bx * 8;
                        plane[row_start..row_start + 8].fill(px);
                    }
                    continue;
                }
                let mut max_row = 0usize;
                // rows: tmp[y][x] = sum_u COS[x][u] * F[y][u]
                for y in 0..8 {
                    let rb = y * 8;
                    if blk[rb..rb + 8].iter().all(|&v| v == 0) {
                        tmp[rb..rb + 8].fill(0.0);
                        continue;
                    }
                    max_row = y;
                    if blk[rb + 1..rb + 8].iter().all(|&v| v == 0) {
                        let dc = 0.353553391f32 * (blk[rb] as f32 * q[rb] as f32);
                        tmp[rb..rb + 8].fill(dc);
                        continue;
                    }
                    for u in 0..8 {
                        blkf[rb + u] = blk[rb + u] as f32 * q[rb + u] as f32;
                    }
                    let row = &blkf[rb..rb + 8];
                    for x in 0..8 {
                        let cs = &COS[x];
                        let mut s = 0f32;
                        for u in 0..8 {
                            s += cs[u] * row[u];
                        }
                        tmp[rb + x] = s;
                    }
                }
                for x in 0..8 {
                    for y in 0..8 {
                        let cs = &COS[y];
                        let mut s = 0f32;
                        for v in 0..=max_row {
                            s += cs[v] * tmp[v * 8 + x];
                        }
                        let val = s + 128.0;
                        let px = if val <= 0.0 { 0 } else if val >= 255.0 { 255 } else { (val + 0.5) as u8 };
                        plane[(by * 8 + y) * pw + bx * 8 + x] = px;
                    }
                }
            }
        }
        planes.push(plane);
    }

    let mut rgba = vec![255u8; width * height * 4];
    let nc = comps.len();
    let transform = adobe_transform.unwrap_or(if nc == 3 { 1 } else { 0 });
    if nc == 3
        && transform != 0
        && hmax == 2
        && vmax == 2
        && comps[0].h == 2
        && comps[0].v == 2
        && comps[1].h == 1
        && comps[1].v == 1
        && comps[2].h == 1
        && comps[2].v == 1
    {
        let py_plane = &planes[0];
        let cb_plane = &planes[1];
        let cr_plane = &planes[2];
        let y_stride = comps[0].bpl * 8;
        let cb_stride = comps[1].bpl * 8;
        let cr_stride = comps[2].bpl * 8;
        for y in 0..height {
            let y_row = &py_plane[y * y_stride..y * y_stride + width];
            let cy = y >> 1;
            let cb_row = &cb_plane[cy * cb_stride..];
            let cr_row = &cr_plane[cy * cr_stride..];
            let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
            for x in 0..width {
                let yy = (y_row[x] as i32) << 16;
                let cx = x >> 1;
                let cb = cb_row[cx] as i32 - 128;
                let cr = cr_row[cx] as i32 - 128;
                let r = (yy + 91881 * cr + 32768) >> 16;
                let g = (yy - 22554 * cb - 46802 * cr + 32768) >> 16;
                let b = (yy + 116130 * cb + 32768) >> 16;
                let o = x * 4;
                dst_row[o] = r.clamp(0, 255) as u8;
                dst_row[o + 1] = g.clamp(0, 255) as u8;
                dst_row[o + 2] = b.clamp(0, 255) as u8;
            }
        }
    } else if nc == 3 && transform != 0 && hmax == 1 && vmax == 1 {
        let py_plane = &planes[0];
        let cb_plane = &planes[1];
        let cr_plane = &planes[2];
        let y_stride = comps[0].bpl * 8;
        let cb_stride = comps[1].bpl * 8;
        let cr_stride = comps[2].bpl * 8;
        for y in 0..height {
            let y_row = &py_plane[y * y_stride..y * y_stride + width];
            let cb_row = &cb_plane[y * cb_stride..y * cb_stride + width];
            let cr_row = &cr_plane[y * cr_stride..y * cr_stride + width];
            let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
            for x in 0..width {
                let yy = (y_row[x] as i32) << 16;
                let cb = cb_row[x] as i32 - 128;
                let cr = cr_row[x] as i32 - 128;
                let r = (yy + 91881 * cr + 32768) >> 16;
                let g = (yy - 22554 * cb - 46802 * cr + 32768) >> 16;
                let b = (yy + 116130 * cb + 32768) >> 16;
                let o = x * 4;
                dst_row[o] = r.clamp(0, 255) as u8;
                dst_row[o + 1] = g.clamp(0, 255) as u8;
                dst_row[o + 2] = b.clamp(0, 255) as u8;
            }
        }
    } else {
        let sample = |ci: usize, x: usize, y: usize| -> i32 {
            let c = &comps[ci];
            let sx = x * c.h / hmax;
            let sy = y * c.v / vmax;
            planes[ci][sy * c.bpl * 8 + sx] as i32
        };
        for y in 0..height {
            for x in 0..width {
                let o = (y * width + x) * 4;
                let (r, g, b) = match nc {
                    1 | 2 => {
                        let v = sample(0, x, y);
                        (v, v, v)
                    }
                    3 if transform == 0 => (sample(0, x, y), sample(1, x, y), sample(2, x, y)),
                    _ => {
                        let yy = sample(0, x, y) << 16;
                        let cb = sample(1, x, y) - 128;
                        let cr = sample(2, x, y) - 128;
                        let mut r = (yy + 91881 * cr + 32768) >> 16;
                        let mut g = (yy - 22554 * cb - 46802 * cr + 32768) >> 16;
                        let mut b = (yy + 116130 * cb + 32768) >> 16;
                        if nc == 4 {
                            // Adobe (Y)CCK / CMYK, stored inverted.
                            let k = sample(3, x, y);
                            if transform == 0 {
                                r = sample(0, x, y);
                                g = sample(1, x, y);
                                b = sample(2, x, y);
                            }
                            r = r.clamp(0, 255) * k / 255;
                            g = g.clamp(0, 255) * k / 255;
                            b = b.clamp(0, 255) * k / 255;
                        }
                        (r, g, b)
                    }
                };
                rgba[o] = r.clamp(0, 255) as u8;
                rgba[o + 1] = g.clamp(0, 255) as u8;
                rgba[o + 2] = b.clamp(0, 255) as u8;
            }
        }
    }
    Ok(DecodedImage { width: width as u32, height: height as u32, rgba })
}

// ───────────────────────────── GIF ─────────────────────────────

pub fn decode_gif(d: &[u8]) -> Result<DecodedImage, &'static str> {
    if d.len() < 13 {
        return Err("GIF truncado");
    }
    let sw = (d[6] as usize) | ((d[7] as usize) << 8);
    let sh = (d[8] as usize) | ((d[9] as usize) << 8);
    if sw == 0 || sh == 0 || sw as u32 > MAX_DIM || sh as u32 > MAX_DIM {
        return Err("GIF: tamaño");
    }
    let flags = d[10];
    let bg_index = d[11] as usize;
    let mut p = 13usize;
    let mut gpal: Vec<[u8; 3]> = Vec::new();
    if flags & 0x80 != 0 {
        let n = 2usize << (flags & 7);
        if p + n * 3 > d.len() {
            return Err("GIF: paleta");
        }
        for i in 0..n {
            gpal.push([d[p + i * 3], d[p + i * 3 + 1], d[p + i * 3 + 2]]);
        }
        p += n * 3;
    }
    let _ = bg_index;
    let mut rgba = vec![0u8; sw * sh * 4];
    let mut transparent: Option<usize> = None;
    while p < d.len() {
        match d[p] {
            0x21 => {
                let label = *d.get(p + 1).ok_or("GIF")?;
                p += 2;
                if label == 0xF9 && p + 5 < d.len() && d[p] >= 4 {
                    if d[p + 1] & 1 != 0 {
                        transparent = Some(d[p + 4] as usize);
                    }
                }
                while p < d.len() && d[p] != 0 {
                    p += d[p] as usize + 1;
                }
                p += 1;
            }
            0x2C => {
                if p + 10 > d.len() {
                    return Err("GIF: descriptor");
                }
                let ix = (d[p + 1] as usize) | ((d[p + 2] as usize) << 8);
                let iy = (d[p + 3] as usize) | ((d[p + 4] as usize) << 8);
                let iw = (d[p + 5] as usize) | ((d[p + 6] as usize) << 8);
                let ih = (d[p + 7] as usize) | ((d[p + 8] as usize) << 8);
                let lf = d[p + 9];
                p += 10;
                let mut pal = gpal.clone();
                if lf & 0x80 != 0 {
                    let n = 2usize << (lf & 7);
                    if p + n * 3 > d.len() {
                        return Err("GIF: paleta local");
                    }
                    pal.clear();
                    for i in 0..n {
                        pal.push([d[p + i * 3], d[p + i * 3 + 1], d[p + i * 3 + 2]]);
                    }
                    p += n * 3;
                }
                let interlaced = lf & 0x40 != 0;
                let min_code = *d.get(p).ok_or("GIF")? as u32;
                p += 1;
                let mut data = Vec::new();
                while p < d.len() && d[p] != 0 {
                    let n = d[p] as usize;
                    data.extend_from_slice(&d[(p + 1).min(d.len())..(p + 1 + n).min(d.len())]);
                    p += n + 1;
                }
                let idx = lzw_decode(&data, min_code, iw * ih)?;
                let rows: Vec<usize> = if interlaced {
                    let mut r = Vec::new();
                    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < ih {
                            r.push(y);
                            y += step;
                        }
                    }
                    r
                } else {
                    (0..ih).collect()
                };
                for (ri, &y) in rows.iter().enumerate() {
                    for x in 0..iw {
                        let Some(&ci) = idx.get(ri * iw + x) else { continue };
                        let ci = ci as usize;
                        if Some(ci) == transparent {
                            continue;
                        }
                        let (px, py) = (ix + x, iy + y);
                        if px >= sw || py >= sh {
                            continue;
                        }
                        let c = pal.get(ci).copied().unwrap_or([0, 0, 0]);
                        let o = (py * sw + px) * 4;
                        rgba[o..o + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                }
                return Ok(DecodedImage { width: sw as u32, height: sh as u32, rgba });
            }
            _ => break,
        }
    }
    Err("GIF sin imágenes")
}

fn lzw_decode(data: &[u8], min_code: u32, max_out: usize) -> Result<Vec<u8>, &'static str> {
    if !(2..=11).contains(&min_code) {
        return Err("GIF: LZW");
    }
    let clear = 1u32 << min_code;
    let eoi = clear + 1;
    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut first = vec![0u8; 4096];
    for i in 0..clear as usize {
        suffix[i] = i as u8;
        first[i] = i as u8;
    }
    let mut out: Vec<u8> = Vec::with_capacity(max_out);
    let mut size = min_code + 1;
    let mut next = eoi + 1;
    let mut prev: Option<u32> = None;
    let (mut acc, mut nbits, mut pos) = (0u32, 0u32, 0usize);
    let mut stack: Vec<u8> = Vec::with_capacity(4096);
    loop {
        while nbits < size {
            if pos >= data.len() {
                return Ok(out);
            }
            acc |= (data[pos] as u32) << nbits;
            pos += 1;
            nbits += 8;
        }
        let code = acc & ((1 << size) - 1);
        acc >>= size;
        nbits -= size;
        if code == clear {
            size = min_code + 1;
            next = eoi + 1;
            prev = None;
            continue;
        }
        if code == eoi {
            return Ok(out);
        }
        let Some(pv) = prev else {
            if code >= clear {
                return Err("GIF: código");
            }
            out.push(code as u8);
            prev = Some(code);
            continue;
        };
        let cur = if code < next { code } else if code == next { pv } else { return Err("GIF: código") };
        stack.clear();
        let mut c = cur;
        while c >= clear {
            stack.push(suffix[c as usize]);
            c = prefix[c as usize] as u32;
        }
        stack.push(c as u8);
        let first_byte = c as u8;
        out.extend(stack.iter().rev());
        if code == next {
            out.push(first_byte);
        }
        if next < 4096 {
            prefix[next as usize] = pv as u16;
            suffix[next as usize] = first_byte;
            first[next as usize] = first[pv as usize];
            next += 1;
            if next == (1 << size) && size < 12 {
                size += 1;
            }
        }
        prev = Some(code);
        if out.len() >= max_out {
            out.truncate(max_out);
            return Ok(out);
        }
    }
}

// ───────────────────────────── BMP ─────────────────────────────

pub fn decode_bmp(d: &[u8]) -> Result<DecodedImage, &'static str> {
    if d.len() < 54 {
        return Err("BMP truncado");
    }
    let u32le = |p: usize| u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]);
    let off = u32le(10) as usize;
    let hdr = u32le(14) as usize;
    let w = u32le(18) as i32;
    let h_raw = u32le(22) as i32;
    let bpp = u16::from_le_bytes([d[28], d[29]]);
    let comp = u32le(30);
    if w <= 0 || h_raw == 0 || w as u32 > MAX_DIM || h_raw.unsigned_abs() > MAX_DIM {
        return Err("BMP: tamaño");
    }
    if !(comp == 0 || (comp == 3 && bpp == 32)) {
        return Err("BMP comprimido no soportado");
    }
    let (w, h) = (w as usize, h_raw.unsigned_abs() as usize);
    let top_down = h_raw < 0;
    let mut pal: Vec<[u8; 3]> = Vec::new();
    if bpp <= 8 {
        let n = match u32le(46) { 0 => 1usize << bpp, n => n as usize };
        let pp = 14 + hdr;
        for i in 0..n.min(256) {
            let q = pp + i * 4;
            if q + 3 > d.len() {
                break;
            }
            pal.push([d[q + 2], d[q + 1], d[q]]);
        }
    }
    let stride = (w * bpp as usize).div_ceil(32) * 4;
    if off + stride * h > d.len() {
        return Err("BMP truncado");
    }
    let mut rgba = vec![255u8; w * h * 4];
    for y in 0..h {
        let sy = if top_down { y } else { h - 1 - y };
        let row = &d[off + sy * stride..off + sy * stride + stride];
        for x in 0..w {
            let o = (y * w + x) * 4;
            let c = match bpp {
                32 => [row[x * 4 + 2], row[x * 4 + 1], row[x * 4], 255],
                24 => [row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255],
                8 | 4 | 1 => {
                    let bits = bpp as usize;
                    let bit_off = x * bits;
                    let byte = row[bit_off / 8];
                    let shift = 8 - bits - (bit_off % 8);
                    let i = ((byte >> shift) as usize) & ((1 << bits) - 1);
                    let p = pal.get(i).copied().unwrap_or([0, 0, 0]);
                    [p[0], p[1], p[2], 255]
                }
                _ => return Err("BMP: profundidad no soportada"),
            };
            rgba[o..o + 4].copy_from_slice(&c);
        }
    }
    Ok(DecodedImage { width: w as u32, height: h as u32, rgba })
}
