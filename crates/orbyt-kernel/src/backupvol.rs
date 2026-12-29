//! The backup volume: a GPT partition of its own ("ORBYTOS BACKUP"), separate from the
//! partition that holds the running system's state.
//!
//! Formatting OrbytOS (`persist::wipe_state`) never touches it, and the disk image builder
//! carries it over when the OS is rebuilt, so backups survive both. The kernel only stores
//! opaque blobs here: OrbytBackup (orbyt-ui) encrypts them with the user's password before
//! they reach this module.
//!
//! Layout (sectors relative to the start of the partition):
//! - 0..DIR_SECTORS: directory. `ORBYTBK1`, version, count, next id, then fixed-size entries.
//! - DIR_SECTORS..: data, one contiguous extent per backup (first-fit allocation).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::memory::YieldMutex;
use crate::persist;

/// Unique GUID of the backup partition (7A91E4D2-3C10-4D62-9A55-20260A1B0C0F, GPT order).
pub(crate) const BACKUP_PART_GUID: [u8; 16] = [
    0xD2, 0xE4, 0x91, 0x7A, 0x10, 0x3C, 0x62, 0x4D, 0x9A, 0x55, 0x20, 0x26, 0x0A, 0x1B, 0x0C, 0x0F,
];

const MAGIC: &[u8; 8] = b"ORBYTBK1";
const VERSION: u32 = 1;
pub(crate) const DIR_SECTORS: u64 = 16;
const HDR_BYTES: usize = 32;
const ENTRY_BYTES: usize = 96;
const LABEL_BYTES: usize = 56;
pub const MAX_BACKUPS: usize = (DIR_SECTORS as usize * 512 - HDR_BYTES) / ENTRY_BYTES;
/// Data is written in chunks of this many sectors (keeps each disk command small).
const IO_CHUNK: usize = 256;

/// 0 unknown, 1 absent, 2 present.
static STATE: AtomicU8 = AtomicU8::new(0);
static FIRST_LBA: AtomicU64 = AtomicU64::new(0);
static SECTORS: AtomicU64 = AtomicU64::new(0);
static LOCK: YieldMutex<()> = YieldMutex::new(());

#[derive(Clone, Debug)]
pub struct BackupEntry {
    pub id: u32,
    /// Creation time (Unix seconds).
    pub created: i64,
    /// Size of the stored blob in bytes.
    pub bytes: u64,
    pub label: String,
    start: u64,
    crc: u32,
}

fn probe() -> bool {
    match STATE.load(Ordering::Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let kind = persist::disk();
    let found = if kind == persist::DISK_NONE { None } else { find_partition(kind) };
    match found {
        Some((first, count)) if count > DIR_SECTORS + 64 => {
            FIRST_LBA.store(first, Ordering::Relaxed);
            SECTORS.store(count, Ordering::Relaxed);
            STATE.store(2, Ordering::Release);
            crate::serial_println!("[OK] Partición de copias de seguridad: {} MiB", count / 2048);
            true
        }
        _ => {
            STATE.store(1, Ordering::Release);
            false
        }
    }
}

fn find_partition(kind: u8) -> Option<(u64, u64)> {
    let p = persist::read_gpt(kind)?.into_iter().find(|p| p.1 == BACKUP_PART_GUID)?;
    (p.3 > p.2).then_some((p.2, p.3 - p.2 + 1))
}

/// True if this disk has the backup partition.
pub fn available() -> bool {
    probe()
}

/// Bytes available for backup data on the partition (directory excluded).
pub fn capacity_bytes() -> u64 {
    if !probe() {
        return 0;
    }
    (SECTORS.load(Ordering::Relaxed) - DIR_SECTORS) * 512
}

fn read_sectors(rel: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    let count = buf.len() / 512;
    let mut done = 0usize;
    while done < count {
        let n = (count - done).min(IO_CHUNK);
        persist::raw_read(
            persist::disk(),
            FIRST_LBA.load(Ordering::Relaxed) + rel + done as u64,
            n as u32,
            &mut buf[done * 512..(done + n) * 512],
        )?;
        done += n;
    }
    Ok(())
}

/// Writes inside the backup partition only.
fn write_sectors(rel: u64, data: &[u8]) -> Result<(), &'static str> {
    let count = data.len() / 512;
    if rel + count as u64 > SECTORS.load(Ordering::Relaxed) {
        return Err("escritura fuera de la partición de copias");
    }
    let mut done = 0usize;
    while done < count {
        let n = (count - done).min(IO_CHUNK);
        persist::raw_write(
            persist::disk(),
            FIRST_LBA.load(Ordering::Relaxed) + rel + done as u64,
            n as u32,
            &data[done * 512..(done + n) * 512],
        )?;
        done += n;
    }
    Ok(())
}

struct Dir {
    next_id: u32,
    entries: Vec<BackupEntry>,
}

fn read_dir() -> Result<Dir, &'static str> {
    let mut buf = vec![0u8; DIR_SECTORS as usize * 512];
    read_sectors(0, &mut buf)?;
    if &buf[0..8] != MAGIC {
        // Fresh (all-zero) partition: an empty directory.
        return Ok(Dir { next_id: 1, entries: Vec::new() });
    }
    let u32_at = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
    let u64_at = |o: usize| u32_at(o) as u64 | (u32_at(o + 4) as u64) << 32;
    let stored_crc = u32_at(16);
    if persist::crc32_bytes(&buf[HDR_BYTES..]) != stored_crc {
        return Err("el índice de copias está dañado");
    }
    let count = (u32_at(12) as usize).min(MAX_BACKUPS);
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let o = HDR_BYTES + i * ENTRY_BYTES;
        let label_raw = &buf[o + 40..o + 40 + LABEL_BYTES];
        let end = label_raw.iter().position(|&b| b == 0).unwrap_or(LABEL_BYTES);
        entries.push(BackupEntry {
            id: u32_at(o),
            created: u64_at(o + 8) as i64,
            start: u64_at(o + 16),
            bytes: u64_at(o + 24),
            crc: u32_at(o + 32),
            label: String::from(core::str::from_utf8(&label_raw[..end]).unwrap_or("")),
        });
    }
    Ok(Dir { next_id: u32_at(20).max(1), entries })
}

fn write_dir(dir: &Dir) -> Result<(), &'static str> {
    let mut buf = vec![0u8; DIR_SECTORS as usize * 512];
    for (i, e) in dir.entries.iter().take(MAX_BACKUPS).enumerate() {
        let o = HDR_BYTES + i * ENTRY_BYTES;
        buf[o..o + 4].copy_from_slice(&e.id.to_le_bytes());
        buf[o + 8..o + 16].copy_from_slice(&(e.created as u64).to_le_bytes());
        buf[o + 16..o + 24].copy_from_slice(&e.start.to_le_bytes());
        buf[o + 24..o + 32].copy_from_slice(&e.bytes.to_le_bytes());
        buf[o + 32..o + 36].copy_from_slice(&e.crc.to_le_bytes());
        let lb = e.label.as_bytes();
        let n = lb.len().min(LABEL_BYTES - 1);
        buf[o + 40..o + 40 + n].copy_from_slice(&lb[..n]);
    }
    buf[0..8].copy_from_slice(MAGIC);
    buf[8..12].copy_from_slice(&VERSION.to_le_bytes());
    buf[12..16].copy_from_slice(&(dir.entries.len().min(MAX_BACKUPS) as u32).to_le_bytes());
    buf[20..24].copy_from_slice(&dir.next_id.to_le_bytes());
    let crc = persist::crc32_bytes(&buf[HDR_BYTES..]);
    buf[16..20].copy_from_slice(&crc.to_le_bytes());
    *SEEN.lock() = None;
    write_sectors(0, &buf)?;
    *SEEN.lock() = Some(dir.entries.clone());
    Ok(())
}

/// What the directory on the disk says, for whoever draws it.
static SEEN: crate::memory::SpinLock<Option<Vec<BackupEntry>>> = crate::memory::SpinLock::new(None);

/// What a window can show at once.
pub enum Look {
    /// The disk is being read; ask again in a moment.
    Reading,
    /// This disk has no such partition.
    Absent,
    Ready(Vec<BackupEntry>),
    Failed(&'static str),
}

/// What is known of the partition, without ever waiting for the disk: the first time (and a
/// while after an error) a thread goes and reads it. A stick that is busy saving can take
/// seconds to answer, and the window that asked would look hung.
pub fn look() -> Look {
    /// 0 nobody reads, 1 reading.
    static READING: AtomicU8 = AtomicU8::new(0);
    static ERROR: crate::memory::SpinLock<Option<(&'static str, u64)>> = crate::memory::SpinLock::new(None);
    if STATE.load(Ordering::Acquire) == 1 {
        return Look::Absent;
    }
    if let Some(mut v) = SEEN.lock().clone() {
        v.sort_by(|a, b| b.created.cmp(&a.created).then(b.id.cmp(&a.id)));
        return Look::Ready(v);
    }
    let now = crate::timer::uptime_ms();
    if let Some((e, at)) = *ERROR.lock() {
        if now < at + 15_000 {
            return Look::Failed(e);
        }
    }
    if READING.swap(1, Ordering::AcqRel) == 0 {
        let started = crate::thread::spawn("sys:copias", || {
            *ERROR.lock() = None;
            if let Err(e) = list() {
                if STATE.load(Ordering::Acquire) != 1 {
                    crate::serial_println!("[AVISO] Partición de copias: {}", e);
                    *ERROR.lock() = Some((e, crate::timer::uptime_ms()));
                }
            }
            READING.store(0, Ordering::Release);
        });
        if started.is_err() {
            READING.store(0, Ordering::Release);
        }
    }
    Look::Reading
}

/// Backups on the partition, newest first.
pub fn list() -> Result<Vec<BackupEntry>, &'static str> {
    if !probe() {
        return Err("Este disco no tiene partición de copias de seguridad");
    }
    let seen = SEEN.lock().clone();
    let mut v = match seen {
        Some(v) => v,
        None => {
            let _g = LOCK.lock();
            let v = read_dir()?.entries;
            *SEEN.lock() = Some(v.clone());
            v
        }
    };
    v.sort_by(|a, b| b.created.cmp(&a.created).then(b.id.cmp(&a.id)));
    Ok(v)
}

/// Bytes used by stored backups.
pub fn used_bytes() -> u64 {
    list().map(|v| v.iter().map(|e| e.bytes).sum()).unwrap_or(0)
}

/// First free extent of `sectors` sectors in the data area.
fn find_gap(entries: &[BackupEntry], sectors: u64) -> Option<u64> {
    let end = SECTORS.load(Ordering::Relaxed);
    let mut used: Vec<(u64, u64)> = entries
        .iter()
        .map(|e| (e.start, e.start + e.bytes.div_ceil(512)))
        .collect();
    used.sort();
    let mut cur = DIR_SECTORS;
    for (s, e) in used {
        if s >= cur + sectors {
            return Some(cur);
        }
        cur = cur.max(e);
    }
    (cur + sectors <= end).then_some(cur)
}

/// Stores a new backup blob. Fails with "sin espacio" when it does not fit: the caller decides
/// whether to delete old backups first.
pub fn write(label: &str, created_unix: i64, data: &[u8]) -> Result<u32, &'static str> {
    if !probe() {
        return Err("Este disco no tiene partición de copias de seguridad");
    }
    if data.is_empty() {
        return Err("La copia está vacía");
    }
    let _g = LOCK.lock();
    let mut dir = read_dir()?;
    if dir.entries.len() >= MAX_BACKUPS {
        return Err("Se ha alcanzado el máximo de copias: borra alguna");
    }
    let sectors = (data.len() as u64).div_ceil(512);
    let start = find_gap(&dir.entries, sectors).ok_or("sin espacio en la partición de copias")?;

    // 1) data, 2) directory: an interrupted write leaves the old index intact.
    let mut padded = Vec::with_capacity(sectors as usize * 512);
    padded.extend_from_slice(data);
    padded.resize(sectors as usize * 512, 0);
    write_sectors(start, &padded)?;
    drop(padded);

    let id = dir.next_id;
    dir.next_id = dir.next_id.wrapping_add(1).max(1);
    dir.entries.push(BackupEntry {
        id,
        created: created_unix,
        bytes: data.len() as u64,
        label: String::from(label),
        start,
        crc: persist::crc32_bytes(data),
    });
    write_dir(&dir)?;
    Ok(id)
}

/// Reads a backup blob back (CRC-checked).
pub fn read(id: u32) -> Result<Vec<u8>, &'static str> {
    if !probe() {
        return Err("Este disco no tiene partición de copias de seguridad");
    }
    let _g = LOCK.lock();
    let dir = read_dir()?;
    let e = dir.entries.iter().find(|e| e.id == id).ok_or("La copia no existe")?;
    let sectors = e.bytes.div_ceil(512) as usize;
    if (e.bytes as usize).saturating_mul(2) > crate::memory::free_bytes() {
        return Err("No hay memoria suficiente para leer la copia");
    }
    let mut buf = vec![0u8; sectors * 512];
    read_sectors(e.start, &mut buf)?;
    buf.truncate(e.bytes as usize);
    if persist::crc32_bytes(&buf) != e.crc {
        return Err("La copia está dañada (CRC incorrecto)");
    }
    Ok(buf)
}

/// Removes a backup from the index (its sectors become free).
pub fn delete(id: u32) -> Result<(), &'static str> {
    if !probe() {
        return Err("Este disco no tiene partición de copias de seguridad");
    }
    let _g = LOCK.lock();
    let mut dir = read_dir()?;
    let before = dir.entries.len();
    dir.entries.retain(|e| e.id != id);
    if dir.entries.len() == before {
        return Err("La copia no existe");
    }
    write_dir(&dir)
}
