//! Where the local AI's models live on disk: the end of the "ORBYTOS DATA" partition.
//!
//! A saved state can take 3840 MiB at most (see `persist`), and each of its two slots is half
//! of the partition, so on a big enough disk the last gigabytes of the second slot are never
//! written. The model (over 2 GiB) stays there instead of among the user's files: files live
//! in memory and are saved whole every time. It is not personal data, so erasing the computer
//! keeps it, and the disk image builder carries it over.
//!
//! Layout: the last 4 KiB of the partition are the header (magic, size, SHA-256, which pieces
//! are already there); the data ends just before it, aligned to 1 MiB. The header is written
//! after each piece, so a download goes on where it was left. A second model goes right before
//! the first one, in the same way, on disks with room for both.

use alloc::vec;
use alloc::vec::Vec;

use crate::memory::YieldMutex;
use crate::persist;

const MAGIC: &[u8; 8] = b"ORBYTAI1";
const HEADER_SECTORS: u64 = 8;
/// Size of each piece of the download.
pub const PIECE: usize = 4 << 20;
const MAX_PIECES: usize = 8 * 3072;
/// Offsets in the header.
const H_SIZE: usize = 8;
const H_SHA: usize = 16;
const H_VERIFIED: usize = 48;
const H_PIECES: usize = 512;

/// One of the places for a model.
#[derive(Clone, Copy)]
pub struct Slot {
    /// 0: at the very end; 1: before it.
    pub index: usize,
    pub size: u64,
    /// Size of the model that goes after this one (0 if none).
    pub after: u64,
}

pub const SLOTS: usize = 2;

#[derive(Clone)]
pub struct Model {
    pub size: u64,
    pub sha256: [u8; 32],
    /// The whole file was checked against its SHA-256.
    pub verified: bool,
    have: Vec<bool>,
}

impl Model {
    pub fn missing(&self) -> Vec<usize> {
        (0..self.have.len()).filter(|&i| !self.have[i]).collect()
    }

    pub fn piece_len(&self, i: usize) -> usize {
        (self.size - (i * PIECE) as u64).min(PIECE as u64) as usize
    }

    pub fn bytes_done(&self) -> u64 {
        (0..self.have.len()).filter(|&i| self.have[i]).map(|i| self.piece_len(i) as u64).sum()
    }
}

static CURRENT: [YieldMutex<Option<Model>>; SLOTS] = [const { YieldMutex::new(None) }; SLOTS];

/// First sector of a model's data, and the sector of its header, if the disk has that much room
/// out of reach of the saved states.
fn place(slot: Slot) -> Result<(u64, u64), &'static str> {
    if !persist::available() {
        return Err("No hay un disco de OrbytOS donde guardarlo");
    }
    let (free_from, end) = persist::unused_tail();
    let below = |end: u64, size: u64| {
        let header = end.saturating_sub(HEADER_SECTORS);
        (header.saturating_sub(size.div_ceil(512)) & !2047, header)
    };
    let end = if slot.after == 0 { end } else { below(end, slot.after).0 };
    let (first, header) = below(end, slot.size);
    if first < free_from {
        return Err("El disco es demasiado pequeño para el modelo");
    }
    Ok((first, header))
}

/// Whether the model can be stored on this disk. Asked every time a window that shows it is
/// drawn, so the disk is looked at only once (writing looks again).
pub fn check_room(slot: Slot) -> Result<(), &'static str> {
    static KNOWN: crate::memory::SpinLock<[Option<Result<(), &'static str>>; SLOTS]> = crate::memory::SpinLock::new([None; SLOTS]);
    if let Some(r) = KNOWN.lock()[slot.index] {
        return r;
    }
    let r = place(slot).map(|_| ());
    if persist::available() {
        KNOWN.lock()[slot.index] = Some(r);
    }
    r
}

fn write_header(slot: Slot, m: &Model) -> Result<(), &'static str> {
    let (_, header) = place(slot)?;
    let mut h = vec![0u8; HEADER_SECTORS as usize * 512];
    h[..8].copy_from_slice(MAGIC);
    h[H_SIZE..H_SIZE + 8].copy_from_slice(&m.size.to_le_bytes());
    h[H_SHA..H_SHA + 32].copy_from_slice(&m.sha256);
    h[H_VERIFIED] = m.verified as u8;
    for (i, _) in m.have.iter().enumerate().filter(|(_, h)| **h) {
        h[H_PIECES + i / 8] |= 1 << (i % 8);
    }
    let n = h.len() - 4;
    let crc = persist::crc32_bytes(&h[..n]);
    h[n..].copy_from_slice(&crc.to_le_bytes());
    persist::raw_write(persist::disk(), header, HEADER_SECTORS as u32, &h)
}

/// Looks for a model of this size and SHA-256 on the disk, whole or half downloaded.
pub fn find(slot: Slot, sha256: &[u8; 32]) -> Option<Model> {
    let size = slot.size;
    let (_, header) = place(slot).ok()?;
    let mut h = vec![0u8; HEADER_SECTORS as usize * 512];
    persist::raw_read(persist::disk(), header, HEADER_SECTORS as u32, &mut h).ok()?;
    let n = h.len() - 4;
    if &h[..8] != MAGIC
        || h[n..] != persist::crc32_bytes(&h[..n]).to_le_bytes()
        || h[H_SIZE..H_SIZE + 8] != size.to_le_bytes()
        || &h[H_SHA..H_SHA + 32] != sha256
    {
        return None;
    }
    let pieces = size.div_ceil(PIECE as u64) as usize;
    let have = (0..pieces.min(MAX_PIECES)).map(|i| h[H_PIECES + i / 8] & (1 << (i % 8)) != 0).collect();
    let m = Model { size, sha256: *sha256, verified: h[H_VERIFIED] != 0, have };
    *CURRENT[slot.index].lock() = Some(m.clone());
    Some(m)
}

/// Gets ready to store a model: goes on with the one there is if it is the same.
pub fn begin(slot: Slot, sha256: &[u8; 32]) -> Result<Model, &'static str> {
    let size = slot.size;
    place(slot)?;
    if size == 0 || size.div_ceil(PIECE as u64) as usize > MAX_PIECES {
        return Err("Tamaño de modelo no válido");
    }
    if let Some(m) = find(slot, sha256) {
        return Ok(m);
    }
    let m = Model { size, sha256: *sha256, verified: false, have: vec![false; size.div_ceil(PIECE as u64) as usize] };
    write_header(slot, &m)?;
    *CURRENT[slot.index].lock() = Some(m.clone());
    Ok(m)
}

/// Stores piece `i` and then notes that it is there.
pub fn write_piece(slot: Slot, i: usize, data: &[u8]) -> Result<(), &'static str> {
    {
        let g = CURRENT[slot.index].lock();
        let m = g.as_ref().ok_or("No hay ninguna descarga en marcha")?;
        if i >= m.have.len() || data.len() != m.piece_len(i) {
            return Err("Trozo de modelo no válido");
        }
    }
    let (first, _) = place(slot)?;
    let lba = first + (i * PIECE / 512) as u64;
    let whole = data.len() / 512;
    persist::raw_write(persist::disk(), lba, whole as u32, &data[..whole * 512])?;
    if data.len() % 512 != 0 {
        let mut last = [0u8; 512];
        last[..data.len() % 512].copy_from_slice(&data[whole * 512..]);
        persist::raw_write(persist::disk(), lba + whole as u64, 1, &last)?;
    }
    let mut g = CURRENT[slot.index].lock();
    let m = g.as_mut().ok_or("La descarga se ha borrado")?;
    m.have[i] = true;
    write_header(slot, m)
}

/// Reads `buf.len()` bytes (a multiple of 512, or up to the end) at `off` (a multiple of 512).
pub fn read(slot: Slot, off: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    let (first, _) = place(slot)?;
    if off % 512 != 0 || off + buf.len() as u64 > slot.size {
        return Err("Lectura del modelo fuera de sitio");
    }
    let whole = buf.len() / 512;
    let lba = first + off / 512;
    if whole > 0 {
        persist::raw_read(persist::disk(), lba, whole as u32, &mut buf[..whole * 512])?;
    }
    let rest = buf.len() % 512;
    if rest != 0 {
        let mut last = [0u8; 512];
        persist::raw_read(persist::disk(), lba + whole as u64, 1, &mut last)?;
        buf[whole * 512..].copy_from_slice(&last[..rest]);
    }
    Ok(())
}

/// The whole model matches its SHA-256.
pub fn set_verified(slot: Slot) -> Result<(), &'static str> {
    let mut g = CURRENT[slot.index].lock();
    let m = g.as_mut().ok_or("No hay modelo")?;
    m.verified = true;
    write_header(slot, m)
}

/// Forgets the model; its room is free again.
pub fn erase(slot: Slot) -> Result<(), &'static str> {
    let (_, header) = place(slot)?;
    *CURRENT[slot.index].lock() = None;
    persist::raw_write(persist::disk(), header, HEADER_SECTORS as u32, &[0u8; HEADER_SECTORS as usize * 512])
}
