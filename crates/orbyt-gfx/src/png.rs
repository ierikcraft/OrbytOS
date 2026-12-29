//! Pure `#![no_std]` PNG decoder, uncompressed-DEFLATE PNG encoder, and RGBA scaler.

use alloc::vec;
use alloc::vec::Vec;

pub struct DecodedPng {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

pub fn decode_png(data: &[u8]) -> Result<DecodedPng, &'static str> {
    if data.len() < 33 || data[..8] != PNG_SIG {
        return Err("Firma PNG invalida");
    }

    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut seen_ihdr = false;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut interlaced = false;

    while pos + 12 <= data.len() {
        let len = be_u32(&data[pos..pos + 4]) as usize;
        let tag = &data[pos + 4..pos + 8];
        pos += 8;
        if pos.saturating_add(len).saturating_add(4) > data.len() {
            return Err("Chunk PNG truncado");
        }
        let chunk = &data[pos..pos + len];
        pos += len + 4; // skip CRC

        match tag {
            b"IHDR" => {
                if len < 13 {
                    return Err("IHDR invalido");
                }
                width = be_u32(&chunk[0..4]);
                height = be_u32(&chunk[4..8]);
                bit_depth = chunk[8];
                color_type = chunk[9];
                let comp = chunk[10];
                let filt = chunk[11];
                let interlace = chunk[12];
                if width == 0 || height == 0 || width > 8192 || height > 8192 {
                    return Err("Dimensiones PNG fuera de rango");
                }
                if (width as u64) * (height as u64) * 4 > 64 * 1024 * 1024 {
                    return Err("Imagen PNG demasiado grande");
                }
                if comp != 0 || filt != 0 || interlace > 1 {
                    return Err("Metodo PNG no soportado");
                }
                interlaced = interlace == 1;
                if !matches!(bit_depth, 1 | 2 | 4 | 8 | 16) {
                    return Err("Profundidad de bits PNG no soportada");
                }
                if !matches!(color_type, 0 | 2 | 3 | 4 | 6) {
                    return Err("Tipo de color PNG no soportado");
                }
                seen_ihdr = true;
            }
            b"PLTE" => {
                let count = chunk.len() / 3;
                palette.clear();
                for i in 0..count {
                    palette.push([chunk[i * 3], chunk[i * 3 + 1], chunk[i * 3 + 2], 255]);
                }
            }
            b"tRNS" => {
                trns = chunk.to_vec();
            }
            b"IDAT" => {
                idat.extend_from_slice(chunk);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if !seen_ihdr || idat.is_empty() {
        return Err("Faltan chunks IHDR o IDAT");
    }

    for (i, a) in trns.iter().enumerate() {
        if i < palette.len() {
            palette[i][3] = *a;
        }
    }

    let raw = inflate_zlib(&idat)?;
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return Err("Tipo de color invalido"),
    };

    let w = width as usize;
    let h = height as usize;
    let bits_per_pixel = channels * (bit_depth as usize);
    let stride = (w * bits_per_pixel).div_ceil(8);
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    if interlaced {
        return decode_adam7(&raw, width, height, bit_depth, color_type, channels, &palette, &trns);
    }
    let expected_raw = h.saturating_mul(stride + 1);
    if raw.len() < expected_raw {
        return Err("Datos IDAT incompletos");
    }

    let mut rgba = vec![0u8; w * h * 4];
    let mut prev = vec![0u8; stride];
    let mut cur = vec![0u8; stride];

    for y in 0..h {
        let row_in = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        let filt = row_in[0];
        let src = &row_in[1..];
        unfilter_scanline(filt, bpp, &prev, src, &mut cur)?;
        convert_row_to_rgba(
            w,
            bit_depth,
            color_type,
            &cur,
            &palette,
            &trns,
            &mut rgba[y * w * 4..(y + 1) * w * 4],
        );
        core::mem::swap(&mut prev, &mut cur);
    }

    Ok(DecodedPng { width, height, rgba })
}

/// Interlaced (Adam7) PNG: seven reduced passes, each scattered into the full image.
#[allow(clippy::too_many_arguments)]
fn decode_adam7(
    raw: &[u8],
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    channels: usize,
    palette: &[[u8; 4]],
    trns: &[u8],
) -> Result<DecodedPng, &'static str> {
    const PASSES: [(usize, usize, usize, usize); 7] =
        [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];
    let (w, h) = (width as usize, height as usize);
    let bits_per_pixel = channels * (bit_depth as usize);
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    let mut rgba = vec![0u8; w * h * 4];
    let mut pos = 0usize;
    for &(x0, y0, dx, dy) in &PASSES {
        if x0 >= w || y0 >= h {
            continue;
        }
        let pw = (w - x0).div_ceil(dx);
        let ph = (h - y0).div_ceil(dy);
        let stride = (pw * bits_per_pixel).div_ceil(8);
        let mut prev = vec![0u8; stride];
        let mut cur = vec![0u8; stride];
        let mut row = vec![0u8; pw * 4];
        for py in 0..ph {
            if pos + stride + 1 > raw.len() {
                return Err("Datos IDAT incompletos");
            }
            let filt = raw[pos];
            unfilter_scanline(filt, bpp, &prev, &raw[pos + 1..pos + 1 + stride], &mut cur)?;
            pos += stride + 1;
            convert_row_to_rgba(pw, bit_depth, color_type, &cur, palette, trns, &mut row);
            let y = y0 + py * dy;
            for px in 0..pw {
                let x = x0 + px * dx;
                rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&row[px * 4..px * 4 + 4]);
            }
            core::mem::swap(&mut prev, &mut cur);
        }
    }
    Ok(DecodedPng { width, height, rgba })
}

fn unfilter_scanline(
    filt: u8,
    bpp: usize,
    prev: &[u8],
    src: &[u8],
    cur: &mut [u8],
) -> Result<(), &'static str> {
    let n = src.len();
    match filt {
        0 => cur.copy_from_slice(src),
        1 => {
            for i in 0..n {
                let a = if i >= bpp { cur[i - bpp] } else { 0 };
                cur[i] = src[i].wrapping_add(a);
            }
        }
        2 => {
            for i in 0..n {
                cur[i] = src[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..n {
                let a = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                let b = prev[i] as u16;
                cur[i] = src[i].wrapping_add(((a + b) / 2) as u8);
            }
        }
        4 => {
            for i in 0..n {
                let a = if i >= bpp { cur[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                cur[i] = src[i].wrapping_add(paeth(a, b, c));
            }
        }
        _ => return Err("Filtro PNG desconocido"),
    }
    Ok(())
}

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn convert_row_to_rgba(
    w: usize,
    bit_depth: u8,
    color_type: u8,
    cur: &[u8],
    palette: &[[u8; 4]],
    trns: &[u8],
    out: &mut [u8],
) {
    match (color_type, bit_depth) {
        (6, 8) => out.copy_from_slice(&cur[..w * 4]),
        (2, 8) => {
            let tr = if trns.len() >= 6 {
                Some([trns[1], trns[3], trns[5]])
            } else {
                None
            };
            for x in 0..w {
                let r = cur[x * 3];
                let g = cur[x * 3 + 1];
                let b = cur[x * 3 + 2];
                let a = if tr == Some([r, g, b]) { 0 } else { 255 };
                out[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
            }
        }
        (4, 8) => {
            for x in 0..w {
                let v = cur[x * 2];
                let a = cur[x * 2 + 1];
                out[x * 4..x * 4 + 4].copy_from_slice(&[v, v, v, a]);
            }
        }
        (0, 8) => {
            let tg = if trns.len() >= 2 { Some(trns[1]) } else { None };
            for x in 0..w {
                let v = cur[x];
                let a = if tg == Some(v) { 0 } else { 255 };
                out[x * 4..x * 4 + 4].copy_from_slice(&[v, v, v, a]);
            }
        }
        (3, d) if matches!(d, 1 | 2 | 4 | 8) => {
            let mask = (1u8 << d) - 1;
            let per_byte = 8 / d as usize;
            for x in 0..w {
                let byte = cur[x / per_byte];
                let shift = 8 - d as usize * (1 + (x % per_byte));
                let idx = ((byte >> shift) & mask) as usize;
                let col = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                out[x * 4..x * 4 + 4].copy_from_slice(&col);
            }
        }
        (0, d) if matches!(d, 1 | 2 | 4) => {
            let mask = (1u8 << d) - 1;
            let per_byte = 8 / d as usize;
            let scale = 255 / (mask as u16);
            for x in 0..w {
                let byte = cur[x / per_byte];
                let shift = 8 - d as usize * (1 + (x % per_byte));
                let v = (((byte >> shift) & mask) as u16 * scale) as u8;
                out[x * 4..x * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        (ct, 16) => {
            let ch = match ct {
                0 => 1,
                2 => 3,
                4 => 2,
                6 => 4,
                _ => 4,
            };
            for x in 0..w {
                let base = x * ch * 2;
                let px = match ct {
                    0 => [cur[base], cur[base], cur[base], 255],
                    2 => [cur[base], cur[base + 2], cur[base + 4], 255],
                    4 => [cur[base], cur[base], cur[base], cur[base + 2]],
                    _ => [cur[base], cur[base + 2], cur[base + 4], cur[base + 6]],
                };
                out[x * 4..x * 4 + 4].copy_from_slice(&px);
            }
        }
        _ => {}
    }
}

// ───────────────────── Zlib / DEFLATE Inflate ─────────────────────

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> Result<(), &'static str> {
        while self.bit_cnt < n {
            if self.byte_pos >= self.data.len() {
                return Err("Fin inesperado de flujo DEFLATE");
            }
            self.bit_buf |= (self.data[self.byte_pos] as u32) << self.bit_cnt;
            self.byte_pos += 1;
            self.bit_cnt += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let val = self.bit_buf & ((1u32 << n) - 1);
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_cnt & 7;
        self.bit_buf >>= drop_bits;
        self.bit_cnt -= drop_bits;
    }

    fn read_u16_aligned(&mut self) -> Result<u16, &'static str> {
        self.align_byte();
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_bytes_aligned(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
        self.align_byte();
        while len > 0 && self.bit_cnt >= 8 && out.len() < usize::MAX {
            // Drain any buffered whole bytes cleanly before slice copy.
            let b = self.read_bits(8)? as u8;
            out.push(b);
            if len == 1 {
                return Ok(());
            }
            // Adjust via recursion-free remainder below.
            let rem = len - 1;
            return self.read_bytes_slice(rem, out);
        }
        self.read_bytes_slice(len, out)
    }

    fn read_bytes_slice(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
        let mut remaining = len;
        while remaining > 0 && self.bit_cnt >= 8 {
            out.push(self.read_bits(8)? as u8);
            remaining -= 1;
        }
        if self.byte_pos + remaining > self.data.len() {
            return Err("Bloque DEFLATE sin compresion truncado");
        }
        out.extend_from_slice(&self.data[self.byte_pos..self.byte_pos + remaining]);
        self.byte_pos += remaining;
        Ok(())
    }
}

struct HuffTree {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTree {
    fn from_lengths(lengths: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err("Longitud Huffman invalida");
            }
            if l > 0 {
                counts[l as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut sum = 0u16;
        for bits in 1..=15 {
            offsets[bits] = sum;
            sum = sum.saturating_add(counts[bits]);
        }
        let mut symbols = vec![0u16; sum as usize];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let idx = offsets[l as usize] as usize;
                symbols[idx] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, &'static str> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=15 {
            code |= br.read_bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("Codigo Huffman no encontrado")
    }
}

fn fixed_trees() -> Result<(HuffTree, HuffTree), &'static str> {
    let mut ll = [0u8; 288];
    for (i, v) in ll.iter_mut().enumerate() {
        *v = if i <= 143 {
            8
        } else if i <= 255 {
            9
        } else if i <= 279 {
            7
        } else {
            8
        };
    }
    let dist = [5u8; 32];
    Ok((HuffTree::from_lengths(&ll)?, HuffTree::from_lengths(&dist)?))
}

fn inflate_zlib(zlib: &[u8]) -> Result<Vec<u8>, &'static str> {
    if zlib.len() < 2 {
        return Err("Flujo zlib demasiado corto");
    }
    let cmf = zlib[0];
    let flg = zlib[1];
    if (cmf & 0x0F) != 8 || ((cmf as u16 * 256 + flg as u16) % 31) != 0 {
        return Err("Cabecera zlib invalida");
    }
    let mut start = 2usize;
    if (flg & 0x20) != 0 {
        start += 4;
    }
    if start > zlib.len() {
        return Err("Cabecera zlib truncada");
    }
    inflate_raw(&zlib[start..]).map(|(v, _)| v)
}

/// Inflates one raw DEFLATE stream. Returns the data and how many input bytes it used
/// (so concatenated streams, like multi-member gzip files, can be walked).
pub fn inflate_raw(input: &[u8]) -> Result<(Vec<u8>, usize), &'static str> {
    inflate_into(input, Vec::new(), usize::MAX)
}

/// Like [`inflate_raw`], for untrusted streams whose size is declared: the memory is
/// reserved up front (an error, not a panic, when there is none) and never exceeded.
pub fn inflate_raw_limited(input: &[u8], limit: usize) -> Result<(Vec<u8>, usize), &'static str> {
    let mut out = Vec::new();
    out.try_reserve_exact(limit).map_err(|_| "No hay memoria suficiente")?;
    inflate_into(input, out, limit)
}

fn inflate_into(input: &[u8], mut out: Vec<u8>, limit: usize) -> Result<(Vec<u8>, usize), &'static str> {
    const TOO_BIG: &str = "Los datos ocupan mas de lo declarado";
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXT: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXT: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut br = BitReader::new(input);

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        if btype == 0 {
            let len = br.read_u16_aligned()?;
            let nlen = br.read_u16_aligned()?;
            if len != !nlen {
                return Err("Longitud de bloque sin compresion invalida");
            }
            if len as usize > limit - out.len() {
                return Err(TOO_BIG);
            }
            br.read_bytes_aligned(len as usize, &mut out)?;
        } else if btype == 1 || btype == 2 {
            let (ll_tree, d_tree) = if btype == 1 {
                fixed_trees()?
            } else {
                let hlit = br.read_bits(5)? as usize + 257;
                let hdist = br.read_bits(5)? as usize + 1;
                let hclen = br.read_bits(4)? as usize + 4;
                let mut cl_lens = [0u8; 19];
                for i in 0..hclen {
                    cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                }
                let cl_tree = HuffTree::from_lengths(&cl_lens)?;
                let total = hlit + hdist;
                let mut lengths = Vec::with_capacity(total);
                while lengths.len() < total {
                    let sym = cl_tree.decode(&mut br)? as usize;
                    if sym < 16 {
                        lengths.push(sym as u8);
                    } else if sym == 16 {
                        let prev = *lengths.last().ok_or("Repeticion sin longitud previa")?;
                        let rep = br.read_bits(2)? as usize + 3;
                        for _ in 0..rep {
                            lengths.push(prev);
                        }
                    } else if sym == 17 {
                        let rep = br.read_bits(3)? as usize + 3;
                        for _ in 0..rep {
                            lengths.push(0);
                        }
                    } else {
                        let rep = br.read_bits(7)? as usize + 11;
                        for _ in 0..rep {
                            lengths.push(0);
                        }
                    }
                }
                if lengths.len() < total {
                    return Err("Tabla Huffman incompleta");
                }
                let ll_tree = HuffTree::from_lengths(&lengths[..hlit])?;
                let d_tree = HuffTree::from_lengths(&lengths[hlit..total])?;
                (ll_tree, d_tree)
            };

            loop {
                let sym = ll_tree.decode(&mut br)?;
                if sym < 256 {
                    if out.len() >= limit {
                        return Err(TOO_BIG);
                    }
                    out.push(sym as u8);
                } else if sym == 256 {
                    break;
                } else {
                    let idx = (sym - 257) as usize;
                    if idx >= LEN_BASE.len() {
                        return Err("Codigo de longitud DEFLATE invalido");
                    }
                    let length = LEN_BASE[idx] as usize + br.read_bits(LEN_EXT[idx])? as usize;
                    let d_sym = d_tree.decode(&mut br)? as usize;
                    if d_sym >= DIST_BASE.len() {
                        return Err("Codigo de distancia DEFLATE invalido");
                    }
                    let dist = DIST_BASE[d_sym] as usize + br.read_bits(DIST_EXT[d_sym])? as usize;
                    if dist == 0 || dist > out.len() {
                        return Err("Distancia LZ77 fuera de limites");
                    }
                    if length > limit - out.len() {
                        return Err(TOO_BIG);
                    }
                    for _ in 0..length {
                        let b = out[out.len() - dist];
                        out.push(b);
                    }
                }
            }
        } else {
            return Err("Tipo de bloque DEFLATE reservado");
        }

        if bfinal != 0 {
            break;
        }
    }

    let used = br.byte_pos - (br.bit_cnt / 8) as usize;
    Ok((out, used))
}

/// Decompresses a gzip file, including files made of several gzip members one after
/// another (Alpine `.apk` packages are three). Returns each member's data.
pub fn gunzip_members(data: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 18 <= data.len() && data[pos] == 0x1F && data[pos + 1] == 0x8B {
        if data[pos + 2] != 8 {
            return Err("gzip: metodo no soportado");
        }
        let flg = data[pos + 3];
        let mut p = pos + 10;
        if flg & 4 != 0 {
            let xlen = *data.get(p).ok_or("gzip truncado")? as usize | (*data.get(p + 1).ok_or("gzip truncado")? as usize) << 8;
            p += 2 + xlen;
        }
        for bit in [8u8, 16] {
            if flg & bit != 0 {
                while *data.get(p).ok_or("gzip truncado")? != 0 {
                    p += 1;
                }
                p += 1;
            }
        }
        if flg & 2 != 0 {
            p += 2;
        }
        let rest = data.get(p..).ok_or("gzip truncado")?;
        // The file ends with the size of its last member, in packages the big one: with its
        // memory ready it is not copied to a larger place time after time (which takes three
        // times its size). What the others do not use goes back.
        let n = data.len();
        let last = u32::from_le_bytes([data[n - 4], data[n - 3], data[n - 2], data[n - 1]]) as usize;
        let mut to = Vec::new();
        to.try_reserve_exact(last.min(rest.len().saturating_mul(16))).map_err(|_| "No hay memoria suficiente")?;
        let (mut bytes, used) = inflate_into(rest, to, usize::MAX)?;
        if bytes.capacity() - bytes.len() > 64 * 1024 {
            bytes.shrink_to_fit();
        }
        out.push(bytes);
        pos = p + used + 8;
    }
    if out.is_empty() {
        return Err("no es un archivo gzip");
    }
    Ok(out)
}

// ───────────────────── Uncompressed PNG Encoder ─────────────────────

fn crc32(tag: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in tag.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(tag, data).to_be_bytes());
}

/// Encodes an RGBA8 buffer (`w * h * 4` bytes) into a valid standard PNG file.
pub fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (w as usize) * 4;
    let mut raw = Vec::with_capacity((row_bytes + 1) * (h as usize));
    for y in 0..(h as usize) {
        raw.push(0); // filter 0 (None)
        let start = y * row_bytes;
        let end = (start + row_bytes).min(rgba.len());
        if start < end {
            raw.extend_from_slice(&rgba[start..end]);
        }
        while raw.len() < (y + 1) * (row_bytes + 1) {
            raw.push(0);
        }
    }

    // Wrap into zlib stored DEFLATE blocks (max 65535 bytes per block)
    let mut zlib = Vec::with_capacity(raw.len() + 32);
    zlib.push(0x78);
    zlib.push(0x01);
    let chunks = raw.chunks(65535);
    let total_chunks = chunks.len().max(1);
    if raw.is_empty() {
        zlib.push(0x01);
        zlib.extend_from_slice(&0u16.to_le_bytes());
        zlib.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        for (idx, block) in raw.chunks(65535).enumerate() {
            let last = if idx + 1 == total_chunks { 1u8 } else { 0u8 };
            let len = block.len() as u16;
            zlib.push(last);
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(block);
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&PNG_SIG);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

/// Resizes an RGBA8 buffer using crisp nearest-neighbor sampling (ideal for icons/pixel art).
pub fn resize_rgba_nearest(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    for y in 0..dh {
        let sy = (y * sh / dh).min(sh - 1) as usize;
        for x in 0..dw {
            let sx = (x * sw / dw).min(sw - 1) as usize;
            let si = (sy * sw as usize + sx) * 4;
            let di = (y as usize * dw as usize + x as usize) * 4;
            if si + 4 <= src.len() {
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }
    out
}
