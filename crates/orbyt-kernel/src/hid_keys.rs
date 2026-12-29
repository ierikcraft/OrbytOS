//! Keyboards by what their report descriptor says, for those without the fixed reports of
//! USB's boot protocol (Bluetooth, I2C, the second half of wireless receivers). Turns each report into
//! that fixed form: modifiers, 0, and up to six keys.
//!
//! No dependencies on the rest of the kernel, so it can be tested on its own.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug)]
struct Part {
    id: u8,
    bit: u32,
    size: u32,
    count: u32,
    /// First usage, and whether each field is a key (down or not) instead of a key's number.
    first: u32,
    each: bool,
}

#[derive(Clone, Debug, Default)]
pub struct KeyLayout {
    parts: Vec<Part>,
    /// Keys down in each report, as some keyboards split them among several.
    down: Vec<(u8, Vec<u8>)>,
}

impl KeyLayout {
    pub fn new(desc: &[u8]) -> Option<KeyLayout> {
        let mut parts: Vec<Part> = Vec::new();
        let mut at = 0;
        let (mut page, mut size, mut count, mut id) = (0u32, 0u32, 0u32, 0u8);
        let mut stack: Vec<(u32, u32, u32, u8)> = Vec::new();
        let (mut first, mut first_page) = (None, 0u32);
        // Bits used so far in each input report.
        let mut used: Vec<(u8, u32)> = Vec::new();
        while at < desc.len() {
            let b = desc[at];
            if b == 0xFE {
                at += 3 + *desc.get(at + 1)? as usize;
                continue;
            }
            let n = [0, 1, 2, 4][(b & 3) as usize];
            let v = desc.get(at + 1..at + 1 + n)?.iter().rev().fold(0u32, |a, &x| a << 8 | x as u32);
            at += 1 + n;
            match b & 0xFC {
                0x04 => page = v,
                0x74 => size = v.min(64),
                0x94 => count = v.min(4096),
                0x84 => id = v as u8,
                0xA4 if stack.len() < 16 => stack.push((page, size, count, id)),
                0xB4 => (page, size, count, id) = stack.pop()?,
                0x08 | 0x18 if first.is_none() => {
                    first = Some(v & 0xFFFF);
                    first_page = if n == 4 { v >> 16 } else { page };
                }
                0x80 => {
                    let i = used.iter().position(|u| u.0 == id).unwrap_or_else(|| {
                        used.push((id, 0));
                        used.len() - 1
                    });
                    let bit = used[i].1;
                    used[i].1 = (bit + size * count).min(1 << 16);
                    let (constant, each) = (v & 1 != 0, v & 2 != 0);
                    if first_page == 7 && !constant && size > 0 && size <= 16 && parts.len() < 32 {
                        parts.push(Part { id, bit, size, count, first: first.unwrap_or(0), each });
                    }
                }
                _ => {}
            }
            if b & 0x0C == 0 {
                (first, first_page) = (None, 0);
            }
        }
        (!parts.is_empty()).then_some(KeyLayout { parts, down: Vec::new() })
    }

    /// A report as it came, with its number if the device numbers them.
    pub fn report(&mut self, raw: &[u8]) -> Option<[u8; 8]> {
        let numbered = self.parts[0].id != 0;
        let (id, body) = if numbered { raw.split_first().map(|(a, b)| (*a, b))? } else { (0, raw) };
        let mut keys: Vec<u8> = Vec::new();
        let mut known = false;
        for p in self.parts.iter().filter(|p| p.id == id) {
            known = true;
            for i in 0..p.count {
                let mut v = 0u32;
                for k in 0..p.size {
                    let b = p.bit + i * p.size + k;
                    v |= (body.get(b as usize / 8).map_or(0, |x| x >> (b % 8) & 1) as u32) << k;
                }
                let usage = if p.each { p.first + i } else { v + p.first };
                if v != 0 && (1..=0xE7).contains(&usage) && !keys.contains(&(usage as u8)) {
                    keys.push(usage as u8);
                }
            }
        }
        // 1: more keys down than it can tell apart.
        if !known || keys.contains(&1) {
            return None;
        }
        self.down.retain(|d| d.0 != id);
        self.down.push((id, keys));
        let mut out = [0u8; 8];
        let mut n = 2;
        for &k in self.down.iter().flat_map(|d| &d.1) {
            if k >= 0xE0 {
                out[0] |= 1 << (k - 0xE0);
            } else if k > 3 && n < 8 && !out[2..].contains(&k) {
                out[n] = k;
                n += 1;
            }
        }
        Some(out)
    }
}

/// The volume, brightness and other such keys (HID "consumer" page), which come apart from the
/// letters: by number, or one bit each.
#[derive(Clone, Debug, Default)]
pub struct MediaLayout {
    /// Report, first bit, size and count of the fields; their usages; whether each is a key.
    parts: Vec<(u8, u32, u32, u32, Vec<u32>, bool)>,
    down: Vec<(u8, Vec<u16>)>,
    numbered: bool,
}

impl MediaLayout {
    pub fn new(desc: &[u8]) -> Option<MediaLayout> {
        let mut out = MediaLayout::default();
        let mut at = 0;
        let (mut page, mut size, mut count, mut id, mut low) = (0u32, 0u32, 0u32, 0u8, 0u32);
        let mut stack: Vec<(u32, u32, u32, u8, u32)> = Vec::new();
        // Page and number of each usage, as they are named.
        let mut usages: Vec<u32> = Vec::new();
        let mut from = None;
        let mut used: Vec<(u8, u32)> = Vec::new();
        while at < desc.len() {
            let b = desc[at];
            if b == 0xFE {
                at += 3 + *desc.get(at + 1)? as usize;
                continue;
            }
            let n = [0, 1, 2, 4][(b & 3) as usize];
            let v = desc.get(at + 1..at + 1 + n)?.iter().rev().fold(0u32, |a, &x| a << 8 | x as u32);
            at += 1 + n;
            let full = if n == 4 { v } else { page << 16 | v };
            match b & 0xFC {
                0x04 => page = v & 0xFFFF,
                0x14 => low = v,
                0x74 => size = v.min(64),
                0x94 => count = v.min(4096),
                0x84 => {
                    id = v as u8;
                    out.numbered = true;
                }
                0xA4 if stack.len() < 16 => stack.push((page, size, count, id, low)),
                0xB4 => (page, size, count, id, low) = stack.pop()?,
                0x08 if usages.len() < 1024 => usages.push(full),
                0x18 => from = Some(full),
                0x28 => {
                    if let Some(a) = from.take() {
                        usages.extend((a..=full).take(1024usize.saturating_sub(usages.len())));
                    }
                }
                0x80 => {
                    let i = used.iter().position(|u| u.0 == id).unwrap_or_else(|| {
                        used.push((id, 0));
                        used.len() - 1
                    });
                    let bit = used[i].1;
                    used[i].1 = (bit + size * count).min(1 << 16);
                    let (constant, each) = (v & 1 != 0, v & 2 != 0);
                    let keys = usages.iter().any(|u| u >> 16 == 0x0C);
                    // One-bit fields are keys; larger ones of the same kind, wheels and such.
                    if keys && !constant && (each && size == 1 || !each && (1..=16).contains(&size)) && out.parts.len() < 32 {
                        // The number sent for the first usage is the lowest.
                        if !each {
                            usages.splice(0..0, (0..low.min(16)).map(|_| 0));
                        }
                        out.parts.push((id, bit, size, count, core::mem::take(&mut usages), each));
                    }
                }
                _ => {}
            }
            if b & 0x0C == 0 {
                usages.clear();
                from = None;
            }
        }
        (!out.parts.is_empty()).then_some(out)
    }

    /// The keys that this report says have just been pressed.
    pub fn report(&mut self, raw: &[u8]) -> Vec<u16> {
        let Some((id, body)) = (if self.numbered { raw.split_first().map(|(a, b)| (*a, b)) } else { Some((0, raw)) }) else {
            return Vec::new();
        };
        let mut now: Vec<u16> = Vec::new();
        let mut known = false;
        for (_, bit, size, count, usages, each) in self.parts.iter().filter(|p| p.0 == id) {
            known = true;
            for i in 0..*count {
                let mut v = 0u32;
                for k in 0..*size {
                    let b = bit + i * size + k;
                    v |= (body.get(b as usize / 8).map_or(0, |x| x >> (b % 8) & 1) as u32) << k;
                }
                let which = if *each { (v != 0).then_some(i) } else { Some(v) };
                if let Some(&u) = which.and_then(|w| usages.get(w as usize)) {
                    if u >> 16 == 0x0C && u & 0xFFFF != 0 {
                        now.push(u as u16);
                    }
                }
            }
        }
        if !known {
            return Vec::new();
        }
        let old = self.down.iter().position(|d| d.0 == id).map(|i| self.down.swap_remove(i).1).unwrap_or_default();
        let fresh = now.iter().copied().filter(|u| !old.contains(u)).collect();
        self.down.push((id, now));
        fresh
    }
}
