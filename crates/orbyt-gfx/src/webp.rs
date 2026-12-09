//! WebP decoder: RIFF container (simple, extended `VP8X` with `ALPH`, first frame of
//! animations) and the lossless `VP8L` codec, written here. Lossy `VP8` frames go to the
//! full decoder registered with [`set_full_decoder`] (libwebp, built into `orbyt-ui`).
//! Written from the WebP container and lossless bitstream specifications (RFC 9649).

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::png::DecodedPng;

const MAX_SIDE: u32 = 8192;

fn le32(d: &[u8], p: usize) -> usize {
    u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]) as usize
}

fn le24(d: &[u8], p: usize) -> u32 {
    d[p] as u32 | (d[p + 1] as u32) << 8 | (d[p + 2] as u32) << 16
}

/// Iterates the chunks of `d[start..end]`: (fourcc, payload).
fn chunks(d: &[u8], start: usize, end: usize) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut p = start;
    while p + 8 <= end {
        let tag = [d[p], d[p + 1], d[p + 2], d[p + 3]];
        let len = le32(d, p + 4);
        let s = p + 8;
        let e = s.saturating_add(len).min(end);
        out.push((tag, &d[s..e]));
        p = s.saturating_add(len).saturating_add(len & 1);
    }
    out
}

/// A complete WebP decoder (libwebp, compiled in by `orbyt-ui`) for whole files: takes
/// the file, returns RGBA. Registered at start-up with [`set_full_decoder`].
pub type FullDecoder = fn(&[u8]) -> Option<DecodedPng>;
static FULL: AtomicUsize = AtomicUsize::new(0);

pub fn set_full_decoder(f: FullDecoder) {
    FULL.store(f as usize, Ordering::Release);
}

fn full_decoder() -> Option<FullDecoder> {
    let p = FULL.load(Ordering::Acquire);
    // SAFETY: only ever stores a `FullDecoder` function pointer.
    if p == 0 { None } else { Some(unsafe { core::mem::transmute::<usize, FullDecoder>(p) }) }
}

pub fn decode_webp(d: &[u8]) -> Result<DecodedPng, &'static str> {
    if d.len() < 20 || &d[0..4] != b"RIFF" || &d[8..12] != b"WEBP" {
        return Err("WebP inválido");
    }
    let end = (le32(d, 4) + 8).min(d.len());
    let list = chunks(d, 12, end);
    // Still images: libwebp when available (lossy, lossless, alpha). Animations are
    // handled below (first frame), since libwebp's simple API refuses them.
    if !list.iter().any(|(t, _)| t == b"ANIM") {
        if let Some(f) = full_decoder() {
            if let Some(img) = f(d) {
                return Ok(img);
            }
        }
    }
    let mut alph: Option<&[u8]> = None;
    let mut canvas: Option<(u32, u32)> = None;
    for (tag, body) in &list {
        match tag {
            b"VP8X" if body.len() >= 10 => {
                canvas = Some((le24(body, 4) + 1, le24(body, 7) + 1));
            }
            b"ALPH" => alph = Some(body),
            b"VP8L" => return decode_vp8l(body),
            b"VP8 " => {
                let mut img = decode_vp8(body)?;
                if let Some(a) = alph {
                    apply_alpha(&mut img, a)?;
                }
                return Ok(img);
            }
            b"ANMF" if body.len() > 16 => {
                // Animation: show the first frame, placed on the canvas.
                let fx = le24(body, 0) * 2;
                let fy = le24(body, 3) * 2;
                let inner = chunks(body, 16, body.len());
                let mut falph: Option<&[u8]> = None;
                let mut frame: Option<DecodedPng> = None;
                for (t, b) in &inner {
                    match t {
                        b"ALPH" => falph = Some(b),
                        b"VP8L" => frame = Some(decode_vp8l(b)?),
                        b"VP8 " => {
                            let mut f = decode_vp8(b)?;
                            if let Some(a) = falph {
                                apply_alpha(&mut f, a)?;
                            }
                            frame = Some(f);
                        }
                        _ => {}
                    }
                    if frame.is_some() {
                        break;
                    }
                }
                let f = frame.ok_or("WebP animado sin fotogramas")?;
                let (cw, ch) = canvas.unwrap_or((f.width + fx, f.height + fy));
                if cw > MAX_SIDE || ch > MAX_SIDE {
                    return Err("WebP demasiado grande");
                }
                let mut rgba = vec![0u8; cw as usize * ch as usize * 4];
                for y in 0..f.height.min(ch.saturating_sub(fy)) {
                    for x in 0..f.width.min(cw.saturating_sub(fx)) {
                        let s = ((y * f.width + x) * 4) as usize;
                        let o = (((y + fy) * cw + x + fx) * 4) as usize;
                        rgba[o..o + 4].copy_from_slice(&f.rgba[s..s + 4]);
                    }
                }
                return Ok(DecodedPng { width: cw, height: ch, rgba });
            }
            _ => {}
        }
    }
    Err("WebP sin imagen")
}

/// `ALPH` chunk: alpha plane of a lossy image (raw or VP8L-compressed, with filtering).
fn apply_alpha(img: &mut DecodedPng, a: &[u8]) -> Result<(), &'static str> {
    if a.is_empty() {
        return Ok(());
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let compression = a[0] & 3;
    let filter = (a[0] >> 2) & 3;
    let mut plane: Vec<u8> = match compression {
        0 => {
            if a.len() < 1 + w * h {
                return Err("ALPH truncado");
            }
            a[1..1 + w * h].to_vec()
        }
        1 => {
            let mut br = BitReader::new(&a[1..]);
            let argb = decode_image_stream(&mut br, w, h, true)?;
            argb.iter().map(|p| (p >> 8) as u8).collect()
        }
        _ => return Err("ALPH con compresión desconocida"),
    };
    // Unfilter (horizontal, vertical, gradient), in place, top-left first.
    if filter != 0 {
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let pred: u8 = if y == 0 && x == 0 {
                    0
                } else if y == 0 {
                    plane[i - 1]
                } else if x == 0 {
                    plane[i - w]
                } else {
                    match filter {
                        1 => plane[i - 1],
                        2 => plane[i - w],
                        _ => {
                            let g = plane[i - 1] as i32 + plane[i - w] as i32 - plane[i - w - 1] as i32;
                            g.clamp(0, 255) as u8
                        }
                    }
                };
                plane[i] = plane[i].wrapping_add(pred);
            }
        }
    }
    for (i, &al) in plane.iter().enumerate().take(w * h) {
        img.rgba[i * 4 + 3] = al;
    }
    Ok(())
}

/// Lossy `VP8 ` payload: wrapped in a minimal RIFF file and handed to libwebp.
fn decode_vp8(d: &[u8]) -> Result<DecodedPng, &'static str> {
    let Some(f) = full_decoder() else { return Err("WebP con pérdida (VP8) no disponible") };
    let pad = d.len() & 1;
    let mut file = Vec::with_capacity(d.len() + 21);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&((4 + 8 + d.len() + pad) as u32).to_le_bytes());
    file.extend_from_slice(b"WEBPVP8 ");
    file.extend_from_slice(&(d.len() as u32).to_le_bytes());
    file.extend_from_slice(d);
    if pad == 1 {
        file.push(0);
    }
    f(&file).ok_or("WebP con pérdida: datos VP8 inválidos")
}

// ───────────────────────────── VP8L (lossless) ─────────────────────────────

struct BitReader<'a> {
    d: &'a [u8],
    pos: usize,
    bit: u32,
    acc: u64,
    eos: bool,
}

impl<'a> BitReader<'a> {
    fn new(d: &'a [u8]) -> Self {
        BitReader { d, pos: 0, bit: 0, acc: 0, eos: false }
    }
    #[inline]
    fn fill(&mut self) {
        while self.bit <= 56 {
            let b = if self.pos < self.d.len() {
                self.d[self.pos]
            } else {
                if self.pos > self.d.len() + 8 {
                    self.eos = true;
                }
                0
            };
            self.pos += 1;
            self.acc |= (b as u64) << self.bit;
            self.bit += 8;
        }
    }
    #[inline]
    fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.bit < n {
            self.fill();
        }
        let v = (self.acc & ((1u64 << n) - 1)) as u32;
        self.acc >>= n;
        self.bit -= n;
        v
    }
    #[inline]
    fn bit(&mut self) -> u32 {
        self.read(1)
    }
}

/// Canonical prefix code, decoded with a 2-level lookup: a direct table for codes up to
/// `ROOT` bits and per-prefix sub-tables for longer ones. LSB-first bit order, like DEFLATE.
struct Huffman {
    /// Single symbol with no bits to read.
    single: Option<u16>,
    /// (symbol, length) indexed by the next ROOT bits (bit-reversed codes).
    table: Vec<(u16, u8)>,
    /// Long codes: (reversed code, length, symbol).
    long: Vec<(u32, u8, u16)>,
}

const ROOT: u32 = 10;

fn reverse(mut v: u32, n: u32) -> u32 {
    let mut r = 0;
    for _ in 0..n {
        r = (r << 1) | (v & 1);
        v >>= 1;
    }
    r
}

impl Huffman {
    fn from_lengths(lens: &[u8]) -> Result<Huffman, &'static str> {
        let nonzero: Vec<usize> = (0..lens.len()).filter(|&i| lens[i] != 0).collect();
        if nonzero.is_empty() {
            return Ok(Huffman { single: Some(0), table: Vec::new(), long: Vec::new() });
        }
        if nonzero.len() == 1 {
            return Ok(Huffman { single: Some(nonzero[0] as u16), table: Vec::new(), long: Vec::new() });
        }
        let mut count = [0u32; 16];
        for &l in lens {
            if l > 15 {
                return Err("VP8L: longitud de código inválida");
            }
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for b in 1..16 {
            code = (code + count[b - 1]) << 1;
            next[b] = code;
        }
        let mut table = vec![(0u16, 0u8); 1 << ROOT];
        let mut long = Vec::new();
        for (sym, &l) in lens.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            let r = reverse(c, l as u32);
            if (l as u32) <= ROOT {
                let step = 1u32 << l;
                let mut i = r;
                while i < (1 << ROOT) {
                    table[i as usize] = (sym as u16, l);
                    i += step;
                }
            } else {
                long.push((r, l, sym as u16));
            }
        }
        Ok(Huffman { single: None, table, long })
    }

    #[inline]
    fn read(&self, br: &mut BitReader) -> u32 {
        if let Some(s) = self.single {
            return s as u32;
        }
        if br.bit < 15 {
            br.fill();
        }
        let peek = (br.acc & ((1 << ROOT) - 1)) as usize;
        let (sym, len) = self.table[peek];
        if len != 0 {
            br.acc >>= len;
            br.bit -= len as u32;
            return sym as u32;
        }
        for &(r, l, s) in &self.long {
            if (br.acc & ((1u64 << l) - 1)) as u32 == r {
                br.acc >>= l;
                br.bit -= l as u32;
                return s as u32;
            }
        }
        // Invalid code: consume one bit so decoding can't spin.
        br.read(1);
        0
    }
}

const CODE_LENGTH_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

fn read_code(br: &mut BitReader, alphabet: usize) -> Result<Huffman, &'static str> {
    let mut lens = vec![0u8; alphabet];
    if br.bit() == 1 {
        // Simple code: one or two symbols.
        let n = br.bit() + 1;
        let first8 = br.bit();
        let s0 = br.read(1 + 7 * first8) as usize;
        if s0 >= alphabet {
            return Err("VP8L: símbolo fuera de rango");
        }
        lens[s0] = 1;
        if n == 2 {
            let s1 = br.read(8) as usize;
            if s1 >= alphabet {
                return Err("VP8L: símbolo fuera de rango");
            }
            lens[s1] = 1;
        }
        return Huffman::from_lengths(&lens);
    }
    let num = 4 + br.read(4) as usize;
    let mut cl = [0u8; 19];
    for &o in CODE_LENGTH_ORDER.iter().take(num) {
        cl[o] = br.read(3) as u8;
    }
    let clh = Huffman::from_lengths(&cl)?;
    let mut max_symbol = alphabet;
    if br.bit() == 1 {
        let nbits = 2 + 2 * br.read(3);
        max_symbol = 2 + br.read(nbits) as usize;
        if max_symbol > alphabet {
            return Err("VP8L: max_symbol inválido");
        }
    }
    let mut i = 0usize;
    let mut prev = 8u8;
    while i < alphabet {
        if max_symbol == 0 {
            break;
        }
        max_symbol -= 1;
        let c = clh.read(br);
        match c {
            0..=15 => {
                lens[i] = c as u8;
                i += 1;
                if c != 0 {
                    prev = c as u8;
                }
            }
            16 | 17 | 18 => {
                let (rep, val) = match c {
                    16 => (3 + br.read(2) as usize, prev),
                    17 => (3 + br.read(3) as usize, 0),
                    _ => (11 + br.read(7) as usize, 0),
                };
                if i + rep > alphabet {
                    return Err("VP8L: repetición fuera de rango");
                }
                for _ in 0..rep {
                    lens[i] = val;
                    i += 1;
                }
            }
            _ => return Err("VP8L: código de longitud inválido"),
        }
        if br.eos {
            return Err("VP8L truncado");
        }
    }
    Huffman::from_lengths(&lens)
}

struct Group {
    green: Huffman,
    red: Huffman,
    blue: Huffman,
    alpha: Huffman,
    dist: Huffman,
}

fn prefix_value(br: &mut BitReader, prefix: u32) -> usize {
    if prefix < 4 {
        return prefix as usize + 1;
    }
    let extra = (prefix - 2) >> 1;
    let offset = (2 + (prefix & 1)) << extra;
    (offset + br.read(extra)) as usize + 1
}

/// (dy << 4) | (8 - dx) for the 120 short distance codes.
const CODE_TO_PLANE: [u8; 120] = [
    0x18, 0x07, 0x17, 0x19, 0x28, 0x06, 0x27, 0x29, 0x16, 0x1a, 0x26, 0x2a, 0x38, 0x05, 0x37, 0x39, 0x15, 0x1b, 0x36, 0x3a,
    0x25, 0x2b, 0x48, 0x04, 0x47, 0x49, 0x14, 0x1c, 0x35, 0x3b, 0x46, 0x4a, 0x24, 0x2c, 0x58, 0x45, 0x4b, 0x34, 0x3c, 0x03,
    0x57, 0x59, 0x13, 0x1d, 0x56, 0x5a, 0x23, 0x2d, 0x44, 0x4c, 0x55, 0x5b, 0x33, 0x3d, 0x68, 0x02, 0x67, 0x69, 0x12, 0x1e,
    0x66, 0x6a, 0x22, 0x2e, 0x54, 0x5c, 0x43, 0x4d, 0x65, 0x6b, 0x32, 0x3e, 0x78, 0x01, 0x77, 0x79, 0x53, 0x5d, 0x11, 0x1f,
    0x64, 0x6c, 0x42, 0x4e, 0x76, 0x7a, 0x21, 0x2f, 0x75, 0x7b, 0x31, 0x3f, 0x63, 0x6d, 0x52, 0x5e, 0x00, 0x74, 0x7c, 0x41,
    0x4f, 0x10, 0x20, 0x62, 0x6e, 0x30, 0x73, 0x7d, 0x51, 0x5f, 0x40, 0x72, 0x7e, 0x61, 0x6f, 0x50, 0x71, 0x7f, 0x60, 0x70,
];

fn plane_to_distance(xsize: usize, code: usize) -> usize {
    if code > 120 {
        return code - 120;
    }
    let c = CODE_TO_PLANE[code - 1] as isize;
    let dy = c >> 4;
    let dx = 8 - (c & 0xf);
    let d = dy * xsize as isize + dx;
    if d >= 1 { d as usize } else { 1 }
}

enum Transform {
    Predictor { bits: u32, data: Vec<u32>, xsize: usize },
    Color { bits: u32, data: Vec<u32>, xsize: usize },
    SubtractGreen,
    Indexing { table: Vec<u32>, width_bits: u32, xsize: usize },
}

fn div_round_up(n: usize, bits: u32) -> usize {
    (n + (1 << bits) - 1) >> bits
}

/// Decodes an ARGB image stream. `level0` is the main image (transforms and meta codes);
/// sub-images (transform data, entropy image, palette) use the simple form.
fn decode_image_stream(br: &mut BitReader, xsize: usize, ysize: usize, level0: bool) -> Result<Vec<u32>, &'static str> {
    let mut transforms: Vec<Transform> = Vec::new();
    let mut xs = xsize;
    if level0 {
        let mut seen = 0u8;
        while br.bit() == 1 {
            let ty = br.read(2);
            if seen & (1 << ty) != 0 {
                return Err("VP8L: transformación repetida");
            }
            seen |= 1 << ty;
            match ty {
                0 | 1 => {
                    let bits = br.read(3) + 2;
                    let data = decode_image_stream(br, div_round_up(xs, bits), div_round_up(ysize, bits), false)?;
                    transforms.push(if ty == 0 {
                        Transform::Predictor { bits, data, xsize: xs }
                    } else {
                        Transform::Color { bits, data, xsize: xs }
                    });
                }
                2 => transforms.push(Transform::SubtractGreen),
                _ => {
                    let n = br.read(8) as usize + 1;
                    let mut table = decode_image_stream(br, n, 1, false)?;
                    for i in 1..table.len() {
                        table[i] = add_pixels(table[i], table[i - 1]);
                    }
                    let width_bits = if n <= 2 { 3 } else if n <= 4 { 2 } else if n <= 16 { 1 } else { 0 };
                    transforms.push(Transform::Indexing { table, width_bits, xsize: xs });
                    xs = div_round_up(xs, width_bits);
                }
            }
        }
    }
    // Color cache.
    let cache_bits = if br.bit() == 1 {
        let b = br.read(4);
        if !(1..=11).contains(&b) {
            return Err("VP8L: caché de color inválida");
        }
        b
    } else {
        0
    };
    let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
    // Meta prefix codes.
    let mut meta_bits = 0u32;
    let mut entropy: Vec<u32> = Vec::new();
    let mut groups_n = 1usize;
    if level0 && br.bit() == 1 {
        meta_bits = br.read(3) + 2;
        entropy = decode_image_stream(br, div_round_up(xs, meta_bits), div_round_up(ysize, meta_bits), false)?;
        for e in entropy.iter_mut() {
            *e = (*e >> 8) & 0xffff;
            groups_n = groups_n.max(*e as usize + 1);
        }
    }
    let mut groups = Vec::with_capacity(groups_n);
    for _ in 0..groups_n {
        groups.push(Group {
            green: read_code(br, 256 + 24 + cache_size)?,
            red: read_code(br, 256)?,
            blue: read_code(br, 256)?,
            alpha: read_code(br, 256)?,
            dist: read_code(br, 40)?,
        });
    }
    let total = xs.checked_mul(ysize).ok_or("VP8L demasiado grande")?;
    let mut px: Vec<u32> = vec![0; total];
    let mut cache: Vec<u32> = vec![0; cache_size];
    let cache_shift = 32 - cache_bits;
    let mut cached_upto = 0usize;
    let ew = if meta_bits > 0 { div_round_up(xs, meta_bits) } else { 0 };
    let mut i = 0usize;
    while i < total {
        let g = if meta_bits > 0 {
            let x = i % xs;
            let y = i / xs;
            &groups[entropy[(y >> meta_bits) * ew + (x >> meta_bits)] as usize]
        } else {
            &groups[0]
        };
        let s = g.green.read(br) as usize;
        if s < 256 {
            let r = g.red.read(br);
            let b = g.blue.read(br);
            let a = g.alpha.read(br);
            px[i] = (a << 24) | (r << 16) | ((s as u32) << 8) | b;
            i += 1;
        } else if s < 256 + 24 {
            let len = prefix_value(br, (s - 256) as u32);
            let dsym = g.dist.read(br);
            let dcode = prefix_value(br, dsym);
            let dist = plane_to_distance(xs, dcode);
            if dist > i || i + len > total {
                return Err("VP8L: referencia fuera de la imagen");
            }
            for k in 0..len {
                px[i + k] = px[i + k - dist];
            }
            i += len;
        } else {
            let ci = s - 280;
            if ci >= cache_size {
                return Err("VP8L: índice de caché inválido");
            }
            // Bring the cache up to date before reading from it.
            while cached_upto < i {
                let p = px[cached_upto];
                cache[(0x1e35a7bdu32.wrapping_mul(p) >> cache_shift) as usize] = p;
                cached_upto += 1;
            }
            px[i] = cache[ci];
            i += 1;
        }
        if cache_size > 0 {
            while cached_upto < i {
                let p = px[cached_upto];
                cache[(0x1e35a7bdu32.wrapping_mul(p) >> cache_shift) as usize] = p;
                cached_upto += 1;
            }
        }
        if br.eos {
            return Err("VP8L truncado");
        }
    }
    // Undo the transforms, last read first.
    for t in transforms.iter().rev() {
        match t {
            Transform::SubtractGreen => {
                for p in px.iter_mut() {
                    let g = (*p >> 8) & 0xff;
                    let r = (((*p >> 16) & 0xff) + g) & 0xff;
                    let b = ((*p & 0xff) + g) & 0xff;
                    *p = (*p & 0xff00ff00) | (r << 16) | b;
                }
            }
            Transform::Predictor { bits, data, xsize } => inverse_predictor(&mut px, *xsize, ysize, *bits, data),
            Transform::Color { bits, data, xsize } => inverse_color(&mut px, *xsize, ysize, *bits, data),
            Transform::Indexing { table, width_bits, xsize } => {
                px = inverse_indexing(&px, *xsize, ysize, *width_bits, table);
            }
        }
    }
    Ok(px)
}

#[inline]
fn add_pixels(a: u32, b: u32) -> u32 {
    let ag = (a & 0xff00ff00).wrapping_add(b & 0xff00ff00) & 0xff00ff00;
    let rb = (a & 0x00ff00ff).wrapping_add(b & 0x00ff00ff) & 0x00ff00ff;
    ag | rb
}

#[inline]
fn avg2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefefefe) >> 1).wrapping_add(a & b)
}

#[inline]
fn ch(p: u32, s: u32) -> i32 {
    ((p >> s) & 0xff) as i32
}

fn select(l: u32, t: u32, tl: u32) -> u32 {
    let mut pl = 0;
    let mut pt = 0;
    for s in [24, 16, 8, 0] {
        let p = ch(l, s) + ch(t, s) - ch(tl, s);
        pl += (p - ch(l, s)).abs();
        pt += (p - ch(t, s)).abs();
    }
    if pl < pt { l } else { t }
}

fn clamp_add_sub_full(a: u32, b: u32, c: u32) -> u32 {
    let mut o = 0u32;
    for s in [24, 16, 8, 0] {
        o |= ((ch(a, s) + ch(b, s) - ch(c, s)).clamp(0, 255) as u32) << s;
    }
    o
}

fn clamp_add_sub_half(a: u32, b: u32) -> u32 {
    let mut o = 0u32;
    for s in [24, 16, 8, 0] {
        let x = ch(a, s);
        o |= ((x + (x - ch(b, s)) / 2).clamp(0, 255) as u32) << s;
    }
    o
}

fn inverse_predictor(px: &mut [u32], w: usize, h: usize, bits: u32, data: &[u32]) {
    if w == 0 || h == 0 {
        return;
    }
    let bw = div_round_up(w, bits);
    px[0] = add_pixels(px[0], 0xff000000);
    for x in 1..w {
        px[x] = add_pixels(px[x], px[x - 1]);
    }
    for y in 1..h {
        let row = y * w;
        px[row] = add_pixels(px[row], px[row - w]);
        for x in 1..w {
            let i = row + x;
            let mode = (data[(y >> bits) * bw + (x >> bits)] >> 8) & 0xf;
            let l = px[i - 1];
            let t = px[i - w];
            let tl = px[i - w - 1];
            let tr = px[i - w + 1];
            let pred = match mode {
                0 => 0xff000000,
                1 => l,
                2 => t,
                3 => tr,
                4 => tl,
                5 => avg2(avg2(l, tr), t),
                6 => avg2(l, tl),
                7 => avg2(l, t),
                8 => avg2(tl, t),
                9 => avg2(t, tr),
                10 => avg2(avg2(l, tl), avg2(t, tr)),
                11 => select(l, t, tl),
                12 => clamp_add_sub_full(l, t, tl),
                13 => clamp_add_sub_half(avg2(l, t), tl),
                _ => 0xff000000,
            };
            px[i] = add_pixels(px[i], pred);
        }
    }
}

#[inline]
fn delta(t: u32, c: u32) -> i32 {
    ((t as u8 as i8 as i32) * (c as u8 as i8 as i32)) >> 5
}

fn inverse_color(px: &mut [u32], w: usize, h: usize, bits: u32, data: &[u32]) {
    let bw = div_round_up(w, bits);
    for y in 0..h {
        for x in 0..w {
            let e = data[(y >> bits) * bw + (x >> bits)];
            let g2r = e & 0xff;
            let g2b = (e >> 8) & 0xff;
            let r2b = (e >> 16) & 0xff;
            let i = y * w + x;
            let p = px[i];
            let g = (p >> 8) & 0xff;
            let r = ((((p >> 16) & 0xff) as i32 + delta(g2r, g)) & 0xff) as u32;
            let b = (((p & 0xff) as i32 + delta(g2b, g) + delta(r2b, r)) & 0xff) as u32;
            px[i] = (p & 0xff00ff00) | (r << 16) | b;
        }
    }
}

fn inverse_indexing(px: &[u32], w: usize, h: usize, width_bits: u32, table: &[u32]) -> Vec<u32> {
    let packed_w = div_round_up(w, width_bits);
    let bpp = 8 >> width_bits;
    let mask = (1u32 << bpp) - 1;
    let per = 1usize << width_bits;
    let mut out = vec![0u32; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = px[y * packed_w + (x >> width_bits)];
            let g = (p >> 8) & 0xff;
            let idx = (g >> ((x % per) as u32 * bpp)) & mask;
            out[y * w + x] = table.get(idx as usize).copied().unwrap_or(0);
        }
    }
    out
}

fn decode_vp8l(d: &[u8]) -> Result<DecodedPng, &'static str> {
    if d.len() < 5 || d[0] != 0x2f {
        return Err("VP8L: firma inválida");
    }
    let mut br = BitReader::new(&d[1..]);
    let w = br.read(14) + 1;
    let h = br.read(14) + 1;
    let _alpha = br.bit();
    if br.read(3) != 0 {
        return Err("VP8L: versión desconocida");
    }
    if w > MAX_SIDE || h > MAX_SIDE || (w as u64) * (h as u64) > 40_000_000 {
        return Err("WebP demasiado grande");
    }
    let argb = decode_image_stream(&mut br, w as usize, h as usize, true)?;
    let mut rgba = vec![0u8; argb.len() * 4];
    for (i, p) in argb.iter().enumerate() {
        rgba[i * 4] = (p >> 16) as u8;
        rgba[i * 4 + 1] = (p >> 8) as u8;
        rgba[i * 4 + 2] = *p as u8;
        rgba[i * 4 + 3] = (p >> 24) as u8;
    }
    Ok(DecodedPng { width: w, height: h, rgba })
}
