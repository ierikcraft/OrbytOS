//! Formato ZIP: leer y escribir archivos en memoria. No toca el disco (eso es `zipkit`), así
//! que se puede probar fuera de OrbytOS.
//! Admite "sin comprimir" y DEFLATE, nombres UTF-8 y CP437, y las cabeceras ZIP64 al leer.

use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::deflate::{crc32, deflate, Deflated};
use orbyt_gfx::png::inflate_raw_limited;

#[derive(Clone, Copy, Default)]
pub struct ZipTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl ZipTime {
    fn to_dos(self) -> (u16, u16) {
        let y = self.year.clamp(1980, 2107) - 1980;
        let (mo, d) = (self.month.clamp(1, 12) as u16, self.day.clamp(1, 31) as u16);
        (
            (self.hour as u16) << 11 | (self.minute as u16) << 5 | (self.second as u16 / 2),
            y << 9 | mo << 5 | d,
        )
    }

    fn from_dos(t: u16, d: u16) -> Self {
        ZipTime {
            year: (d >> 9) + 1980,
            month: (d >> 5 & 15) as u8,
            day: (d & 31) as u8,
            hour: (t >> 11) as u8,
            minute: (t >> 5 & 63) as u8,
            second: (t & 31) as u8 * 2,
        }
    }
}

#[derive(Clone)]
pub struct ZipEntry {
    /// Clean relative path with `/`, without a trailing slash.
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub packed: u64,
    pub time: ZipTime,
    pub encrypted: bool,
    method: u16,
    crc: u32,
    offset: u64,
}

pub struct ZipIndex {
    pub entries: Vec<ZipEntry>,
    /// Entries left out because their path tried to escape the folder (`../`) or was empty.
    pub unsafe_names: usize,
}

const TRUNCATED: &str = "El ZIP está dañado o incompleto";

fn u16_at(d: &[u8], p: usize) -> Result<u16, &'static str> {
    let b = d.get(p..).and_then(|s| s.get(..2)).ok_or(TRUNCATED)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], p: usize) -> Result<u32, &'static str> {
    Ok(u16_at(d, p)? as u32 | (u16_at(d, p + 2)? as u32) << 16)
}

fn u64_at(d: &[u8], p: usize) -> Result<u64, &'static str> {
    Ok(u32_at(d, p)? as u64 | (u32_at(d, p + 4)? as u64) << 32)
}

/// Upper half of code page 437, what ZIPs without the UTF-8 flag use.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

fn decode_name(raw: &[u8]) -> String {
    // Many tools write UTF-8 without setting the flag, so try it first.
    match core::str::from_utf8(raw) {
        Ok(s) => String::from(s),
        Err(_) => raw
            .iter()
            .map(|&b| if b < 128 { b as char } else { CP437.chars().nth(b as usize - 128).unwrap_or('_') })
            .collect(),
    }
}

/// Relative path safe to create inside a folder, or `None` if it points outside of it.
fn clean_name(name: &str) -> Option<String> {
    let mut out = String::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ => {}
        }
        if out.is_empty() && part.len() == 2 && part.ends_with(':') {
            continue; // "C:\"
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.extend(part.chars().map(|c| if c.is_control() { '_' } else { c }));
    }
    (!out.is_empty()).then_some(out)
}

/// Reads the table of contents.
pub fn read_index(d: &[u8]) -> Result<ZipIndex, &'static str> {
    let lowest = d.len().saturating_sub(22 + 65535);
    let end = (lowest..(d.len() + 1).saturating_sub(22))
        .rev()
        .find(|&p| d[p..].starts_with(b"PK\x05\x06"))
        .ok_or("No es un archivo ZIP")?;
    let mut count = u16_at(d, end + 10)? as u64;
    let mut size = u32_at(d, end + 12)? as u64;
    let mut start = u32_at(d, end + 16)? as u64;
    let mut dir_end = end as u64;
    if end >= 20 && d[end - 20..].starts_with(b"PK\x06\x07") {
        let p = u64_at(d, end - 12)?;
        let p = usize::try_from(p).map_err(|_| TRUNCATED)?;
        if d.get(p..).is_some_and(|s| s.starts_with(b"PK\x06\x06")) {
            count = u64_at(d, p + 32)?;
            size = u64_at(d, p + 40)?;
            start = u64_at(d, p + 48)?;
            dir_end = p as u64;
        }
    }
    // Data glued before the ZIP (self-extracting files) shifts every offset.
    let real_start = dir_end.checked_sub(size).ok_or(TRUNCATED)?;
    let shift = real_start.checked_sub(start).ok_or(TRUNCATED)?;

    let mut entries = Vec::new();
    let mut unsafe_names = 0;
    let mut p = real_start as usize;
    for _ in 0..count {
        if !d.get(p..).is_some_and(|s| s.starts_with(b"PK\x01\x02")) {
            return Err(TRUNCATED);
        }
        let flags = u16_at(d, p + 8)?;
        let (nlen, xlen, clen) =
            (u16_at(d, p + 28)? as usize, u16_at(d, p + 30)? as usize, u16_at(d, p + 32)? as usize);
        let raw = d.get(p + 46..p + 46 + nlen).ok_or(TRUNCATED)?;
        let extra = d.get(p + 46 + nlen..p + 46 + nlen + xlen).ok_or(TRUNCATED)?;
        let mut packed = u32_at(d, p + 20)? as u64;
        let mut full = u32_at(d, p + 24)? as u64;
        let mut offset = u32_at(d, p + 42)? as u64;
        let mut x = 0;
        while x + 4 <= extra.len() {
            let (id, len) = (u16_at(extra, x)?, u16_at(extra, x + 2)? as usize);
            if id == 1 {
                let mut q = x + 4;
                for v in [&mut full, &mut packed, &mut offset] {
                    if *v == 0xFFFF_FFFF {
                        *v = u64_at(extra, q)?;
                        q += 8;
                    }
                }
            }
            x += 4 + len;
        }
        let name = decode_name(raw);
        match clean_name(&name) {
            Some(clean) => entries.push(ZipEntry {
                is_dir: name.ends_with(['/', '\\']),
                name: clean,
                size: full,
                packed,
                time: ZipTime::from_dos(u16_at(d, p + 12)?, u16_at(d, p + 14)?),
                encrypted: flags & 1 != 0,
                method: u16_at(d, p + 10)?,
                crc: u32_at(d, p + 16)?,
                offset: offset.checked_add(shift).ok_or(TRUNCATED)?,
            }),
            None => unsafe_names += 1,
        }
        p += 46 + nlen + xlen + clen;
    }
    Ok(ZipIndex { entries, unsafe_names })
}

/// Unpacks one file and checks its CRC.
pub fn read_entry(d: &[u8], e: &ZipEntry) -> Result<Vec<u8>, &'static str> {
    if e.encrypted {
        return Err("Tiene contraseña: OrbytOS todavía no abre ZIP cifrados");
    }
    let p = usize::try_from(e.offset).map_err(|_| TRUNCATED)?;
    if !d.get(p..).is_some_and(|s| s.starts_with(b"PK\x03\x04")) {
        return Err(TRUNCATED);
    }
    let start = p + 30 + u16_at(d, p + 26)? as usize + u16_at(d, p + 28)? as usize;
    let end = usize::try_from(e.packed).ok().and_then(|n| start.checked_add(n)).ok_or(TRUNCATED)?;
    let body = d.get(start..end).ok_or(TRUNCATED)?;
    let size = usize::try_from(e.size).map_err(|_| TRUNCATED)?;
    let out = match e.method {
        0 => {
            let mut v = Vec::new();
            v.try_reserve_exact(body.len()).map_err(|_| "No hay memoria suficiente")?;
            v.extend_from_slice(body);
            v
        }
        8 => inflate_raw_limited(body, size)?.0,
        _ => return Err("Usa un método de compresión que OrbytOS no conoce"),
    };
    if out.len() != size || crc32(&out) != e.crc {
        return Err("Está dañado: la suma de comprobación no coincide");
    }
    Ok(out)
}

/// Extensions already compressed: trying again only wastes time.
fn already_packed(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "zip" | "gz" | "xz" | "zst" | "7z" | "rar" | "jpg" | "jpeg" | "png" | "webp" | "gif" | "mp3" | "ogg" | "m4a"
            | "flac" | "mp4" | "mkv" | "webm" | "docx" | "xlsx" | "pptx" | "deb"
    )
}

pub const CANCELLED: &str = "Cancelado";

pub struct ZipWriter {
    out: Vec<u8>,
    central: Vec<u8>,
    count: usize,
    time: (u16, u16),
}

impl ZipWriter {
    pub fn new(time: ZipTime) -> Self {
        ZipWriter { out: Vec::new(), central: Vec::new(), count: 0, time: time.to_dos() }
    }

    pub fn add_dir(&mut self, name: &str) -> Result<(), &'static str> {
        let mut n = String::from(name);
        n.push('/');
        self.add(&n, &[], 0, 0, 0)
    }

    /// `progress` receives the bytes of this file done so far; returning `false` cancels.
    pub fn add_file(
        &mut self,
        name: &str,
        data: &[u8],
        progress: &mut dyn FnMut(usize) -> bool,
    ) -> Result<(), &'static str> {
        let crc = crc32(data);
        if !already_packed(name) {
            match deflate(data, progress) {
                Deflated::Data(z) => return self.add(name, &z, data.len(), crc, 8),
                Deflated::Cancelled => return Err(CANCELLED),
                Deflated::NotSmaller => {}
            }
        }
        self.add(name, data, data.len(), crc, 0)
    }

    fn add(&mut self, name: &str, body: &[u8], size: usize, crc: u32, method: u16) -> Result<(), &'static str> {
        const LIMIT: usize = 0xFFFF_FFFE;
        if name.len() > 0xFFFF {
            return Err("Hay un nombre demasiado largo");
        }
        if self.count >= 0xFFFE || size > LIMIT || self.out.len() + self.central.len() + body.len() + 65536 * 2 > LIMIT {
            return Err("Es demasiado grande para un ZIP (máximo 65.534 archivos o 4 GB)");
        }
        self.out.try_reserve(body.len() + name.len() + 30).map_err(|_| "No hay memoria suficiente")?;
        let offset = self.out.len() as u32;
        let is_dir = name.ends_with('/');
        let mut common = Vec::with_capacity(26);
        for v in [20u16, 0x0800, method, self.time.0, self.time.1] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, body.len() as u32, size as u32] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        common.extend_from_slice(&(name.len() as u16).to_le_bytes());
        common.extend_from_slice(&[0, 0]);

        self.out.extend_from_slice(b"PK\x03\x04");
        self.out.extend_from_slice(&common);
        self.out.extend_from_slice(name.as_bytes());
        self.out.extend_from_slice(body);

        // Made by Unix, with normal permissions (0755 folders, 0644 files).
        let mode: u32 = if is_dir { 0o040755 << 16 | 0x10 } else { 0o100644 << 16 };
        self.central.extend_from_slice(b"PK\x01\x02\x14\x03");
        self.central.extend_from_slice(&common);
        self.central.extend_from_slice(&[0; 6]);
        self.central.extend_from_slice(&mode.to_le_bytes());
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name.as_bytes());
        self.count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Vec<u8> {
        let start = self.out.len() as u32;
        self.out.extend_from_slice(&self.central);
        self.out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        for _ in 0..2 {
            self.out.extend_from_slice(&(self.count as u16).to_le_bytes());
        }
        self.out.extend_from_slice(&(self.central.len() as u32).to_le_bytes());
        self.out.extend_from_slice(&start.to_le_bytes());
        self.out.extend_from_slice(&[0, 0]);
        self.out
    }
}
