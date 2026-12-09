//! Raw GPT Partition 2 ("ORBYTOS DATA") persistence store backed by AHCI SATA.
//!
//! Saves are transactional (copy-on-write with commit records), so losing power in the
//! middle of a save never loses the previous state:
//!
//! ```text
//! sector 0, 1   commit records (alternating): magic, sequence, slot, length, CRCs
//! slot A        a full saved state
//! slot B        a full saved state
//! ```
//!
//! A save writes the whole new state into the slot that is *not* current and flushes the
//! disk cache; only then it writes a commit record (one sector, written atomically) with
//! the next sequence number into the record sector that is not current. On boot the valid
//! record with the highest sequence wins; if its slot fails its checksum, the previous
//! record (and slot) is used instead. Disks written by the old single-copy format (v1) are
//! read as before and migrated on the next save without ever overwriting the old copy
//! before the new one is committed.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::{ahci, fs};

// ---------------------------------------------------------------------------------------
// Which disk holds the store. OrbytOS never writes to a disk unless its GPT has the
// "ORBYTOS DATA" partition (by its unique GUID) exactly where the store expects it. On a
// real PC the first SATA disk is usually Windows' disk: without this check a save would
// overwrite it. Booting from a USB stick, the store lives on the stick itself.
// ---------------------------------------------------------------------------------------

/// Unique GUID of the data partition written by tools/make_disk_image.py
/// (7A91E4D2-3C10-4D62-9A55-20260A1B0C0E, in GPT byte order).
const DATA_PART_GUID: [u8; 16] = [
    0xD2, 0xE4, 0x91, 0x7A, 0x10, 0x3C, 0x62, 0x4D, 0x9A, 0x55, 0x20, 0x26, 0x0A, 0x1B, 0x0C, 0x0E,
];

const DISK_UNKNOWN: u8 = 0;
const DISK_NONE: u8 = 1;
const DISK_SATA: u8 = 2;
const DISK_USB: u8 = 3;
static DISK: AtomicU8 = AtomicU8::new(DISK_UNKNOWN);

fn raw_read(kind: u8, lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    match kind {
        DISK_SATA => ahci::read_sectors(lba, count, buf),
        DISK_USB => crate::usb::storage::read_sectors(lba, count, buf),
        _ => Err("sin disco de OrbytOS"),
    }
}

/// True if this disk's GPT holds the OrbytOS data partition at DATA_FIRST_LBA.
fn has_orbyt_partition(kind: u8) -> bool {
    let mut hdr = vec![0u8; 512];
    if raw_read(kind, 1, 1, &mut hdr).is_err() || &hdr[0..8] != b"EFI PART" {
        return false;
    }
    let rd32 = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let rd64 = |b: &[u8], o: usize| rd32(b, o) as u64 | (rd32(b, o + 4) as u64) << 32;
    let entries_lba = rd64(&hdr, 72);
    let count = rd32(&hdr, 80).min(256) as usize;
    let esize = rd32(&hdr, 84) as usize;
    if !(128..=512).contains(&esize) || count == 0 {
        return false;
    }
    let sectors = (count * esize).div_ceil(512);
    let mut ents = vec![0u8; sectors * 512];
    if raw_read(kind, entries_lba, sectors as u32, &mut ents).is_err() {
        return false;
    }
    (0..count).any(|i| {
        let e = &ents[i * esize..i * esize + esize];
        e[16..32] == DATA_PART_GUID
            && rd64(e, 32) == DATA_FIRST_LBA
            && rd64(e, 40) + 1 >= DATA_FIRST_LBA + DATA_SECTORS as u64
    })
}

/// Finds (once) the disk that holds the OrbytOS store.
fn disk() -> u8 {
    let k = DISK.load(Ordering::Relaxed);
    if k != DISK_UNKNOWN {
        return k;
    }
    let found = if ahci::is_ready() && has_orbyt_partition(DISK_SATA) {
        crate::serial_println!("[OK] Almacén de OrbytOS en el disco SATA");
        DISK_SATA
    } else if crate::usb::storage::info().is_some_and(|(_, _, _, bs)| bs == 512)
        && has_orbyt_partition(DISK_USB)
    {
        crate::serial_println!("[OK] Almacén de OrbytOS en la memoria USB");
        DISK_USB
    } else {
        crate::serial_println!(
            "[INFO] Ningún disco tiene la partición ORBYTOS DATA: no se guardará nada (los demás discos no se tocan)"
        );
        DISK_NONE
    };
    DISK.store(found, Ordering::Relaxed);
    found
}

/// True when there is an OrbytOS disk to save to.
pub fn available() -> bool {
    matches!(disk(), DISK_SATA | DISK_USB)
}

fn disk_read(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    raw_read(disk(), lba, count, buf)
}

/// Writes only inside the OrbytOS data partition of the OrbytOS disk.
fn disk_write(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
    if lba < DATA_FIRST_LBA || lba + count as u64 > DATA_FIRST_LBA + DATA_SECTORS as u64 {
        return Err("escritura fuera de la partición de OrbytOS");
    }
    match disk() {
        DISK_SATA => ahci::write_sectors(lba, count, data),
        DISK_USB => crate::usb::storage::write_sectors(lba, count, data),
        _ => Err("sin disco de OrbytOS"),
    }
}

const DATA_FIRST_LBA: u64 = 114_688;
const DATA_SECTORS: usize = 409_567; // ~200 MiB (see tools/make_disk_image.py)
const MAX_PAYLOAD_BYTES: usize = 96 * 1024 * 1024;

const MAGIC: [u8; 8] = *b"ORBYTDB1";
const VERSION: u32 = 1;
const HDR_SIZE: usize = 24;

const REC_MAGIC: [u8; 8] = *b"ORBYTJ02";
const REC_VERSION: u32 = 2;
/// Sectors used by the two commit records.
const RECORD_SECTORS: u64 = 2;
/// Sectors in each data slot.
const SLOT_SECTORS: usize = (DATA_SECTORS - RECORD_SECTORS as usize) / 2;

/// The committed state on disk: sequence number, its slot and its record sector.
#[derive(Clone, Copy, Debug)]
struct Journal {
    seq: u64,
    slot: u8,
    rec: u8,
}

/// Before anything is loaded: the first save goes to slot 0, record 0.
static JOURNAL: crate::memory::SpinLock<Journal> = crate::memory::SpinLock::new(Journal { seq: 0, slot: 1, rec: 1 });

static SETUP_DONE: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);

pub struct PersistedState {
    pub setup_done: bool,
    pub prefs_blob: Vec<u8>,
    pub entries: Vec<fs::SnapshotEntry>,
    pub trash_origins: Vec<(String, String)>,
}

pub fn is_setup_done() -> bool {
    SETUP_DONE.load(Ordering::Acquire)
}

pub fn mark_dirty() {
    DIRTY.store(true, Ordering::Release);
}

pub fn take_dirty() -> bool {
    DIRTY.swap(false, Ordering::AcqRel)
}

fn crc32_bytes(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn take_bytes<'a>(cur: &mut &'a [u8]) -> Option<&'a [u8]> {
    if cur.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
    *cur = &cur[4..];
    if cur.len() < len {
        return None;
    }
    let slice = &cur[..len];
    *cur = &cur[len..];
    Some(slice)
}

fn take_u32(cur: &mut &[u8]) -> Option<u32> {
    if cur.len() < 4 {
        return None;
    }
    let v = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]);
    *cur = &cur[4..];
    Some(v)
}

struct Record {
    seq: u64,
    slot: u8,
    setup_done: bool,
    len: usize,
    crc: u32,
}

fn parse_record(sec: &[u8]) -> Option<Record> {
    if sec.len() < 40 || sec[0..8] != REC_MAGIC {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes([sec[o], sec[o + 1], sec[o + 2], sec[o + 3]]);
    if crc32_bytes(&sec[0..36]) != u32_at(36) || u32_at(8) != REC_VERSION {
        return None;
    }
    let slot = sec[20];
    let len = u32_at(24) as usize;
    if slot > 1 || len == 0 || len > MAX_PAYLOAD_BYTES || len.div_ceil(512) > SLOT_SECTORS {
        return None;
    }
    Some(Record {
        seq: u64::from_le_bytes(sec[12..20].try_into().ok()?),
        slot,
        setup_done: sec[21] != 0,
        len,
        crc: u32_at(28),
    })
}

fn build_record(seq: u64, slot: u8, setup_done: bool, len: usize, crc: u32) -> [u8; 512] {
    let mut r = [0u8; 512];
    r[0..8].copy_from_slice(&REC_MAGIC);
    r[8..12].copy_from_slice(&REC_VERSION.to_le_bytes());
    r[12..20].copy_from_slice(&seq.to_le_bytes());
    r[20] = slot;
    r[21] = setup_done as u8;
    r[24..28].copy_from_slice(&(len as u32).to_le_bytes());
    r[28..32].copy_from_slice(&crc.to_le_bytes());
    let rc = crc32_bytes(&r[0..36]);
    r[36..40].copy_from_slice(&rc.to_le_bytes());
    r
}

fn slot_lba(slot: u8) -> u64 {
    DATA_FIRST_LBA + RECORD_SECTORS + slot as u64 * SLOT_SECTORS as u64
}

/// Reads `len` bytes at `lba` and checks them against `crc`.
fn read_payload(lba: u64, len: usize, crc: u32) -> Option<Vec<u8>> {
    let sectors = len.div_ceil(512);
    let mut raw = vec![0u8; sectors * 512];
    disk_read(lba, sectors as u32, &mut raw).ok()?;
    raw.truncate(len);
    if crc32_bytes(&raw) != crc {
        return None;
    }
    Some(raw)
}

fn decode(payload: &[u8], setup_done: bool) -> Option<PersistedState> {
    let mut cur = payload;
    let prefs_blob = take_bytes(&mut cur)?.to_vec();

    let fs_count = take_u32(&mut cur)? as usize;
    if fs_count > 200_000 {
        return None;
    }
    let mut entries = Vec::with_capacity(fs_count);
    for _ in 0..fs_count {
        let path_b = take_bytes(&mut cur)?;
        let path = String::from(core::str::from_utf8(path_b).ok()?);
        if cur.is_empty() {
            return None;
        }
        let is_dir = cur[0] != 0;
        cur = &cur[1..];
        let data = take_bytes(&mut cur)?.to_vec();
        entries.push((path, is_dir, data));
    }

    let orig_count = take_u32(&mut cur)? as usize;
    if orig_count > 4096 {
        return None;
    }
    let mut trash_origins = Vec::with_capacity(orig_count);
    for _ in 0..orig_count {
        let k = String::from(core::str::from_utf8(take_bytes(&mut cur)?).ok()?);
        let v = String::from(core::str::from_utf8(take_bytes(&mut cur)?).ok()?);
        trash_origins.push((k, v));
    }
    Some(PersistedState { setup_done, prefs_blob, entries, trash_origins })
}

/// The old single-copy format: header in sector 0, payload right after it.
fn load_v1(hdr_sec: &[u8]) -> Option<PersistedState> {
    if hdr_sec[0..8] != MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes([hdr_sec[8], hdr_sec[9], hdr_sec[10], hdr_sec[11]]);
    if ver != VERSION {
        return None;
    }
    let setup_done = hdr_sec[12] != 0;
    let payload_len = u32::from_le_bytes([hdr_sec[16], hdr_sec[17], hdr_sec[18], hdr_sec[19]]) as usize;
    let stored_crc = u32::from_le_bytes([hdr_sec[20], hdr_sec[21], hdr_sec[22], hdr_sec[23]]);
    if payload_len == 0 || payload_len > MAX_PAYLOAD_BYTES {
        return None;
    }
    let total_sectors = (HDR_SIZE + payload_len).div_ceil(512);
    if total_sectors > DATA_SECTORS {
        return None;
    }
    let mut raw = vec![0u8; total_sectors * 512];
    disk_read(DATA_FIRST_LBA, total_sectors as u32, &mut raw).ok()?;
    let payload = &raw[HDR_SIZE..HDR_SIZE + payload_len];
    if crc32_bytes(payload) != stored_crc {
        return None;
    }
    decode(payload, setup_done)
}

pub fn load_state() -> Option<PersistedState> {
    if !available() {
        return None;
    }
    let mut recs_raw = [0u8; 1024];
    if disk_read(DATA_FIRST_LBA, 2, &mut recs_raw).is_err() {
        return None;
    }
    let mut recs: Vec<(u8, Record)> = (0..2u8).filter_map(|i| parse_record(&recs_raw[i as usize * 512..(i as usize + 1) * 512]).map(|r| (i, r))).collect();
    recs.sort_by(|a, b| b.1.seq.cmp(&a.1.seq));
    let max_seq = recs.first().map(|r| r.1.seq).unwrap_or(0);

    for (idx, rec) in &recs {
        let state = read_payload(slot_lba(rec.slot), rec.len, rec.crc).and_then(|p| decode(&p, rec.setup_done));
        match state {
            Some(st) => {
                *JOURNAL.lock() = Journal { seq: max_seq, slot: rec.slot, rec: *idx };
                if rec.seq != max_seq {
                    crate::serial_println!("[PERSIST] el último guardado estaba incompleto; recuperado el anterior (#{})", rec.seq);
                } else {
                    crate::serial_println!("[PERSIST] estado #{} cargado (copia {})", rec.seq, if rec.slot == 0 { 'A' } else { 'B' });
                }
                SETUP_DONE.store(st.setup_done, Ordering::Release);
                return Some(st);
            }
            None => crate::serial_println!("[PERSIST] guardado #{} dañado, probando el anterior", rec.seq),
        }
    }

    // Old format: its data starts at sector 0 (overlapping record 1 and slot A), so the
    // next save goes to slot B and commits through record 0 (replacing the old header in
    // one sector write).
    let st = load_v1(&recs_raw[..512])?;
    *JOURNAL.lock() = Journal { seq: 0, slot: 0, rec: 1 };
    crate::serial_println!("[PERSIST] estado en formato antiguo cargado; se migrará al guardar");
    SETUP_DONE.store(st.setup_done, Ordering::Release);
    Some(st)
}

pub fn save_state(setup_done: bool, prefs_blob: &[u8]) -> Result<(), &'static str> {
    if !available() {
        return Err("Disco AHCI no disponible");
    }
    let (entries, origins) = fs::snapshot_user_tree();

    let mut payload = Vec::with_capacity(4096);
    push_bytes(&mut payload, prefs_blob);
    payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (path, is_dir, data) in &entries {
        push_bytes(&mut payload, path.as_bytes());
        payload.push(if *is_dir { 1 } else { 0 });
        push_bytes(&mut payload, data);
    }
    payload.extend_from_slice(&(origins.len() as u32).to_le_bytes());
    for (k, v) in &origins {
        push_bytes(&mut payload, k.as_bytes());
        push_bytes(&mut payload, v.as_bytes());
    }

    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err("Estado demasiado grande para particion de datos");
    }
    let sectors = payload.len().div_ceil(512);
    if sectors > SLOT_SECTORS {
        return Err("Sin espacio en particion de persistencia");
    }

    let cur = *JOURNAL.lock();
    let slot = 1 - cur.slot;
    let rec = 1 - cur.rec;
    let seq = cur.seq + 1;
    let crc = crc32_bytes(&payload);
    let len = payload.len();

    // 1) the new state into the free slot (write_sectors flushes the disk cache)
    payload.resize(sectors * 512, 0);
    disk_write(slot_lba(slot), sectors as u32, &payload)?;
    // 2) commit: one sector, after the data is on disk
    let record = build_record(seq, slot, setup_done, len, crc);
    disk_write(DATA_FIRST_LBA + rec as u64, 1, &record)?;

    *JOURNAL.lock() = Journal { seq, slot, rec };
    SETUP_DONE.store(setup_done, Ordering::Release);
    DIRTY.store(false, Ordering::Release);
    Ok(())
}

/// Erases the persisted state header & metadata on AHCI disk so the next boot starts fresh.
pub fn wipe_state() -> Result<(), &'static str> {
    SETUP_DONE.store(false, Ordering::Release);
    DIRTY.store(false, Ordering::Release);
    if !available() {
        return Err("Disco AHCI no disponible");
    }
    // Both commit records (and an old-format header) go; the data slots become unreachable.
    let zeros = [0u8; 2048];
    disk_write(DATA_FIRST_LBA, 4, &zeros)?;
    *JOURNAL.lock() = Journal { seq: 0, slot: 1, rec: 1 };
    crate::serial_println!("[PERSIST] Wiped saved state (factory reset)");
    Ok(())
}
