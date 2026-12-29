//! Read-only FAT32 driver backed by USB Mass Storage (`usb::storage`).
//!
//! Automatically locates the FAT32 partition inside GPT, MBR, or superfloppy images,
//! supports 8.3 short names and VFAT Long File Names (LFN), and never caches stale
//! volume state after a USB device is unplugged.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::fs::DirEntry;
use crate::usb::storage;

const MAX_CHAIN_CLUSTERS: usize = 65_536;

#[derive(Clone, Copy)]
struct Fat32Vol {
    part_lba: u64,
    spc: u64,
    fat_lba: u64,
    data_lba: u64,
    root_cluster: u32,
    total_clusters: u32,
}

impl Fat32Vol {
    fn cluster_lba(&self, cluster: u32) -> u64 {
        self.data_lba + (cluster.saturating_sub(2) as u64) * self.spc
    }

    fn read_cluster(&self, cluster: u32) -> Result<Vec<u8>, &'static str> {
        if cluster < 2 || cluster >= self.total_clusters + 2 {
            return Err("FAT32: clúster fuera de rango");
        }
        let mut buf = vec![0u8; (self.spc * 512) as usize];
        storage::read_sectors(self.cluster_lba(cluster), self.spc as u32, &mut buf)?;
        Ok(buf)
    }

    fn next_cluster(&self, cluster: u32) -> Option<u32> {
        let fat_offset = (cluster as u64) * 4;
        let sector = self.fat_lba + (fat_offset / 512);
        let off = (fat_offset % 512) as usize;
        let mut sec = [0u8; 512];
        storage::read_sectors(sector, 1, &mut sec).ok()?;
        let val = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]]) & 0x0FFF_FFFF;
        if val >= 2 && val < 0x0FFF_FFF0 && val < self.total_clusters + 2 {
            Some(val)
        } else {
            None
        }
    }

    fn read_chain(&self, start_cluster: u32, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
        let mut out = Vec::new();
        if start_cluster < 2 {
            return Ok(out);
        }
        let mut cur = Some(start_cluster);
        let mut steps = 0usize;
        while let Some(c) = cur {
            if steps >= MAX_CHAIN_CLUSTERS || out.len() >= max_bytes {
                break;
            }
            let data = self.read_cluster(c)?;
            let take = (max_bytes - out.len()).min(data.len());
            out.extend_from_slice(&data[..take]);
            cur = self.next_cluster(c);
            steps += 1;
        }
        Ok(out)
    }
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]])
}

fn parse_bpb(part_lba: u64, bpb: &[u8]) -> Option<Fat32Vol> {
    if bpb.len() < 512 || &bpb[82..90] != b"FAT32   " {
        return None;
    }
    let bps = le16(bpb, 11);
    let spc = bpb[13] as u64;
    let reserved = le16(bpb, 14) as u64;
    let fats = bpb[16] as u64;
    let total_sec_16 = le16(bpb, 19) as u64;
    let total_sec_32 = le32(bpb, 32) as u64;
    let total_sec = if total_sec_16 != 0 { total_sec_16 } else { total_sec_32 };
    let fat_sz = le32(bpb, 36) as u64;
    let root_cluster = le32(bpb, 44);

    if bps != 512 || spc == 0 || !spc.is_power_of_two() || fats == 0 || fat_sz == 0 || root_cluster < 2 {
        return None;
    }
    let fat_lba = part_lba + reserved;
    let data_lba = fat_lba + fats * fat_sz;
    if total_sec <= reserved + fats * fat_sz {
        return None;
    }
    let data_secs = total_sec - (reserved + fats * fat_sz);
    let total_clusters = (data_secs / spc) as u32;
    if total_clusters == 0 {
        return None;
    }
    Some(Fat32Vol {
        part_lba,
        spc,
        fat_lba,
        data_lba,
        root_cluster,
        total_clusters,
    })
}

fn probe_volume() -> Result<Fat32Vol, &'static str> {
    let Some((_, _, blocks, block_size)) = storage::info() else {
        return Err("No hay memoria USB conectada");
    };
    if block_size != 512 || blocks == 0 {
        return Err("USB: tamaño de sector distinto de 512 B");
    }

    let mut lba0 = [0u8; 512];
    storage::read_sectors(0, 1, &mut lba0)?;

    // 1. Superfloppy (no partition table, BPB at LBA 0)
    if let Some(v) = parse_bpb(0, &lba0) {
        return Ok(v);
    }

    // 2. Check GPT at LBA 1
    let mut gpt = [0u8; 512];
    if blocks > 2 && storage::read_sectors(1, 1, &mut gpt).is_ok() && &gpt[0..8] == b"EFI PART" {
        let entries_lba = le64(&gpt, 72);
        let count = le32(&gpt, 80).min(128) as usize;
        let esize = le32(&gpt, 84) as usize;
        if (128..=512).contains(&esize) && count > 0 {
            let secs = (count * esize).div_ceil(512);
            let mut ents = vec![0u8; secs * 512];
            if storage::read_sectors(entries_lba, secs as u32, &mut ents).is_ok() {
                for i in 0..count {
                    let e = &ents[i * esize..i * esize + esize];
                    if e[0..16].iter().all(|&b| b == 0) {
                        continue;
                    }
                    let first_lba = le64(e, 32);
                    if first_lba == 0 || first_lba >= blocks {
                        continue;
                    }
                    let mut bpb = [0u8; 512];
                    if storage::read_sectors(first_lba, 1, &mut bpb).is_ok() {
                        if let Some(v) = parse_bpb(first_lba, &bpb) {
                            return Ok(v);
                        }
                    }
                }
            }
        }
    }

    // 3. Check MBR primary partition table (4 entries starting at byte 446)
    for i in 0..4 {
        let off = 446 + i * 16;
        let ptype = lba0[off + 4];
        let start_lba = le32(&lba0, off + 8) as u64;
        if ptype == 0 || start_lba == 0 || start_lba >= blocks {
            continue;
        }
        let mut bpb = [0u8; 512];
        if storage::read_sectors(start_lba, 1, &mut bpb).is_ok() {
            if let Some(v) = parse_bpb(start_lba, &bpb) {
                return Ok(v);
            }
        }
    }

    Err("USB: no se encontró ninguna partición FAT32")
}

/// True when a USB Mass Storage device with a readable FAT32 filesystem is attached.
pub fn is_mounted() -> bool {
    look().is_some()
}

/// The volume and its name, for whoever draws them: the stick is read once each time one is
/// plugged in, not at every frame. One that could not be read is tried again now and then.
fn look() -> Option<Option<String>> {
    type Seen = (u32, u64, Option<Option<String>>);
    static SEEN: crate::memory::SpinLock<Option<Seen>> = crate::memory::SpinLock::new(None);
    let (changes, now) = (storage::changes(), crate::timer::uptime_ms());
    if let Some((c, at, r)) = SEEN.lock().clone() {
        if c == changes && (r.is_some() || now < at + 5000) {
            return r;
        }
    }
    let r = probe_volume().ok().map(|vol| read_dir_items(&vol, vol.root_cluster).ok().and_then(|(_, name)| name));
    *SEEN.lock() = Some((changes, now, r.clone()));
    r
}

struct FatItem {
    name: String,
    is_dir: bool,
    size: usize,
    cluster: u32,
}

fn short_name(raw: &[u8]) -> String {
    let name = core::str::from_utf8(&raw[0..8]).unwrap_or("").trim_end_matches(' ');
    let ext = core::str::from_utf8(&raw[8..11]).unwrap_or("").trim_end_matches(' ');
    if ext.is_empty() {
        String::from(name)
    } else {
        alloc::format!("{}.{}", name, ext)
    }
}

fn lfn_fragment(ent: &[u8]) -> String {
    let mut code_units = [0u16; 13];
    let offsets = [
        1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30,
    ];
    for (idx, &o) in offsets.iter().enumerate() {
        code_units[idx] = u16::from_le_bytes([ent[o], ent[o + 1]]);
    }
    let mut s = String::new();
    for u in code_units {
        if u == 0 || u == 0xFFFF {
            break;
        }
        if let Some(ch) = char::from_u32(u as u32) {
            s.push(ch);
        }
    }
    s
}

fn read_dir_items(vol: &Fat32Vol, dir_cluster: u32) -> Result<(Vec<FatItem>, Option<String>), &'static str> {
    let raw = vol.read_chain(dir_cluster, 4 * 1024 * 1024)?;
    let mut items = Vec::new();
    let mut vol_label: Option<String> = None;
    let mut lfn_parts: Vec<(u8, String)> = Vec::new();

    for ent in raw.chunks_exact(32) {
        let first = ent[0];
        if first == 0x00 {
            break;
        }
        if first == 0xE5 {
            lfn_parts.clear();
            continue;
        }
        let attr = ent[11];
        if attr == 0x0F {
            let seq = first & 0x1F;
            lfn_parts.push((seq, lfn_fragment(ent)));
            continue;
        }
        // Volume label entry
        if attr & 0x08 != 0 {
            if vol_label.is_none() {
                let lbl = String::from(String::from_utf8_lossy(&ent[0..11]).trim());
                if !lbl.is_empty() {
                    vol_label = Some(lbl);
                }
            }
            lfn_parts.clear();
            continue;
        }

        let name = if !lfn_parts.is_empty() {
            lfn_parts.sort_by_key(|(seq, _)| *seq);
            let mut full = String::new();
            for (_, part) in lfn_parts.drain(..) {
                full.push_str(&part);
            }
            if full.is_empty() {
                short_name(&ent[0..11])
            } else {
                full
            }
        } else {
            let mut sn = short_name(&ent[0..11]);
            // Respect Windows/NT lower-case flags if present
            if ent[12] & 0x08 != 0 {
                sn = sn.to_lowercase();
            }
            sn
        };

        if name == "." || name == ".." {
            continue;
        }

        let hi = le16(ent, 20) as u32;
        let lo = le16(ent, 26) as u32;
        let cluster = (hi << 16) | lo;
        let size = le32(ent, 28) as usize;
        let is_dir = (attr & 0x10) != 0;

        items.push(FatItem {
            name,
            is_dir,
            size,
            cluster,
        });
    }

    Ok((items, vol_label))
}

fn resolve_path(vol: &Fat32Vol, rel_path: &str) -> Result<(Option<FatItem>, u32), &'static str> {
    let trimmed = rel_path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok((None, vol.root_cluster));
    }
    let mut cur_cluster = vol.root_cluster;
    let mut parts = trimmed.split('/').filter(|s| !s.is_empty()).peekable();
    while let Some(seg) = parts.next() {
        let (items, _) = read_dir_items(vol, cur_cluster)?;
        let Some(found) = items.into_iter().find(|it| it.name.eq_ignore_ascii_case(seg)) else {
            return Err("USB: ruta no encontrada");
        };
        if parts.peek().is_none() {
            let cl = found.cluster;
            return Ok((Some(found), cl));
        }
        if !found.is_dir {
            return Err("USB: no es una carpeta");
        }
        cur_cluster = if found.cluster < 2 { vol.root_cluster } else { found.cluster };
    }
    Ok((None, vol.root_cluster))
}

/// Returns the FAT32 root volume label if present.
pub fn volume_label() -> Option<String> {
    look()?
}

/// Lists entries inside `rel_path` (`""` or `"/"` for root) on the connected FAT32 USB drive.
pub fn list_dir(rel_path: &str) -> Result<Vec<DirEntry>, &'static str> {
    let vol = probe_volume()?;
    let (item, cluster) = resolve_path(&vol, rel_path)?;
    if let Some(it) = item {
        if !it.is_dir {
            return Err("USB: la ruta no es una carpeta");
        }
    }
    let target_cluster = if cluster < 2 { vol.root_cluster } else { cluster };
    let (items, _) = read_dir_items(&vol, target_cluster)?;
    Ok(items
        .into_iter()
        .map(|it| DirEntry {
            name: it.name,
            is_dir: it.is_dir,
            size: it.size,
        })
        .collect())
}

/// Reads up to `max_bytes` from `rel_path` on the connected FAT32 USB drive.
pub fn read_file(rel_path: &str, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
    let vol = probe_volume()?;
    let (Some(item), _) = resolve_path(&vol, rel_path)? else {
        return Err("USB: ruta inválida");
    };
    if item.is_dir {
        return Err("USB: es una carpeta");
    }
    if item.size == 0 || item.cluster < 2 {
        return Ok(Vec::new());
    }
    let cap = item.size.min(max_bytes);
    let mut data = vol.read_chain(item.cluster, cap)?;
    data.truncate(cap);
    Ok(data)
}

/// True if `rel_path` points to a directory on the mounted FAT32 USB drive.
pub fn is_dir(rel_path: &str) -> bool {
    let trimmed = rel_path.trim_matches('/');
    if trimmed.is_empty() {
        return is_mounted();
    }
    let Ok(vol) = probe_volume() else {
        return false;
    };
    matches!(resolve_path(&vol, rel_path), Ok((Some(it), _)) if it.is_dir)
}

/// Unused helper signature check (`fat_lba`/`part_lba` diagnostics).
pub fn info_summary() -> Option<(u64, u32)> {
    let v = probe_volume().ok()?;
    Some((v.part_lba, v.total_clusters))
}
