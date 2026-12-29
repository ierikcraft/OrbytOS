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
//!
//! A big state (a browser installed: a gigabyte) is not written again for each change. Its
//! full copy stays as it is, and only the files that changed since then go, all together, to
//! one of two areas at the end of the same slot, in turns, each with a commit record of its
//! own kind. The other slot stays free for the next full copy, so nothing that the valid
//! record needs is ever written over. The commit record of the full copy is kept twice in
//! the last two sectors of its slot.
//!
//! The store uses the whole partition, however large the GPT says it is: each slot is half
//! of it. Every commit record says how large its slots were (records without that field
//! come from the original ~200 MiB layout), so enlarging the disk keeps the saved state:
//! the next save simply goes to the other slot of the new, larger layout.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::memory::SpinLock;
use crate::{ahci, corevault, fs};

// ---------------------------------------------------------------------------------------
// Which disk holds the store. OrbytOS never writes to a disk unless its GPT has the
// "ORBYTOS DATA" partition (by its unique GUID) exactly where the store expects it. On a
// real PC the first SATA disk is usually Windows' disk: without this check a save would
// overwrite it. Booting from a USB stick, the store lives on the stick itself.
//
// Several disks may have OrbytOS (a stick, and the PC it is plugged into): the store is the one
// this system was started from, which the loader tells by the GUID of its boot partition. The
// others are left alone.
// ---------------------------------------------------------------------------------------

/// Unique GUID of the data partition written by tools/make_disk_image.py
/// (7A91E4D2-3C10-4D62-9A55-20260A1B0C0E, in GPT byte order).
pub(crate) const DATA_PART_GUID: [u8; 16] = [
    0xD2, 0xE4, 0x91, 0x7A, 0x10, 0x3C, 0x62, 0x4D, 0x9A, 0x55, 0x20, 0x26, 0x0A, 0x1B, 0x0C, 0x0E,
];

const DISK_UNKNOWN: u8 = 0;
pub(crate) const DISK_NONE: u8 = 1;
pub(crate) const DISK_SATA: u8 = 2;
pub(crate) const DISK_USB: u8 = 3;
pub(crate) const DISK_NVME: u8 = 4;
/// OrbytOS Web: the cloud PC's disk, kept by the page (see `crate::web`).
#[cfg(target_arch = "wasm32")]
const DISK_WEB: u8 = 5;
static DISK: AtomicU8 = AtomicU8::new(DISK_UNKNOWN);

/// What the loader said about the boot partition: its GUID (zeros: unknown) and if it is on USB.
static BOOT_PART: SpinLock<([u8; 16], bool)> = SpinLock::new(([0; 16], false));

/// Before any disk is looked for.
pub(crate) fn set_boot_disk(part: [u8; 16], usb: bool) {
    *BOOT_PART.lock() = (part, usb);
    crate::serial_println!("[BOOT] Partición de arranque {:02x?}{}", part, if usb { ", en USB" } else { "" });
}

pub(crate) fn boot_on_usb() -> bool {
    BOOT_PART.lock().1
}

pub(crate) fn raw_read(kind: u8, lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    match kind {
        DISK_SATA => ahci::read_sectors(lba, count, buf),
        DISK_USB => crate::usb::storage::system_read(lba, count, buf),
        DISK_NVME => crate::nvme::read_sectors(lba, count, buf),
        #[cfg(target_arch = "wasm32")]
        DISK_WEB => crate::web::disk_read(lba, count, buf),
        _ => Err("sin disco de OrbytOS"),
    }
}

/// Whether the SATA / NVMe disk being tried is the one with OrbytOS (see their `init`).
pub(crate) fn on_sata() -> bool {
    has_orbyt_partition(DISK_SATA)
}
pub(crate) fn on_nvme() -> bool {
    crate::nvme::info().is_some_and(|i| i.sector_size == 512) && has_orbyt_partition(DISK_NVME)
}

/// Looks for the OrbytOS stick among the USB disks. On real PCs a stick may take a couple of
/// seconds to show up after the controller starts.
fn find_usb() -> bool {
    crate::boot_tasks::wait(crate::boot_tasks::USB);
    if !crate::usb::controller_present() {
        return false;
    }
    let t0 = crate::timer::uptime_ms();
    let mut seen: Vec<u32> = Vec::new();
    loop {
        for (id, bs) in crate::usb::storage::list() {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            crate::usb::storage::set_system(id);
            if bs == 512 && has_orbyt_partition(DISK_USB) {
                return true;
            }
        }
        crate::usb::storage::set_system(0);
        // Virtual machines have everything connected from the start.
        let virt = crate::io::cpuid(1, 0).ecx & (1 << 31) != 0;
        if virt || crate::timer::uptime_ms() > t0 + 4_000 {
            return false;
        }
        crate::usb::poll();
        crate::timer::sleep_ms(20);
    }
}

/// Where the partitions of an OrbytOS disk are (first and last sectors), and the GUID of the
/// boot one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Layout {
    pub esp: (u64, u64),
    pub esp_guid: [u8; 16],
    pub data: (u64, u64),
}

/// A partition of a GPT: type GUID, own GUID, first and last sectors.
pub(crate) type Part = ([u8; 16], [u8; 16], u64, u64);

pub(crate) const ESP_TYPE: [u8; 16] =
    [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B];

/// The partitions of a disk with a GPT.
pub(crate) fn read_gpt(kind: u8) -> Option<Vec<Part>> {
    let mut hdr = vec![0u8; 512];
    raw_read(kind, 1, 1, &mut hdr).ok()?;
    if &hdr[0..8] != b"EFI PART" {
        return None;
    }
    let rd32 = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let rd64 = |b: &[u8], o: usize| rd32(b, o) as u64 | (rd32(b, o + 4) as u64) << 32;
    let entries_lba = rd64(&hdr, 72);
    let count = rd32(&hdr, 80).min(256) as usize;
    let esize = rd32(&hdr, 84) as usize;
    if !(128..=512).contains(&esize) || count == 0 {
        return None;
    }
    let sectors = (count * esize).div_ceil(512);
    let mut ents = vec![0u8; sectors * 512];
    raw_read(kind, entries_lba, sectors as u32, &mut ents).ok()?;
    let guid = |b: &[u8]| -> [u8; 16] { core::array::from_fn(|i| b[i]) };
    Some(
        ents.chunks_exact(esize)
            .take(count)
            .filter(|e| e[..16] != [0; 16])
            .map(|e| (guid(e), guid(&e[16..]), rd64(e, 32), rd64(e, 40)))
            .collect(),
    )
}

pub(crate) fn orbyt_layout(kind: u8) -> Option<Layout> {
    let parts = read_gpt(kind)?;
    let data = parts.iter().find(|p| p.1 == DATA_PART_GUID && p.3 + 1 >= p.2 + LEGACY_DATA_SECTORS as u64)?;
    let esp = parts.iter().find(|p| p.0 == ESP_TYPE && p.2 >= 34 && p.3 > p.2 && p.3 < data.2)?;
    Some(Layout { esp: (esp.2, esp.3), esp_guid: esp.1, data: (data.2, data.3) })
}

/// True if this disk holds OrbytOS and is the one this system was started from, as far as the
/// loader could tell. Notes where its partitions are.
fn has_orbyt_partition(kind: u8) -> bool {
    let (part, usb) = *BOOT_PART.lock();
    if usb && kind != DISK_USB {
        return false;
    }
    let Some(l) = orbyt_layout(kind).filter(|l| part == [0; 16] || part == l.esp_guid) else {
        return false;
    };
    ESP_FIRST.store(l.esp.0, Ordering::Relaxed);
    ESP_LAST.store(l.esp.1, Ordering::Relaxed);
    DATA_FIRST.store(l.data.0, Ordering::Relaxed);
    PART_SECTORS.store(l.data.1 + 1 - l.data.0, Ordering::Relaxed);
    true
}

/// Finds (once) the disk that holds the OrbytOS store.
pub(crate) fn disk() -> u8 {
    let k = DISK.load(Ordering::Relaxed);
    if k != DISK_UNKNOWN {
        return k;
    }
    #[cfg(target_arch = "wasm32")]
    if crate::web::disk_present() {
        // The page's disk is the data partition itself, sized by the page.
        PART_SECTORS.store(crate::web::disk_sectors().max(LEGACY_DATA_SECTORS as u64), Ordering::Relaxed);
        DISK.store(DISK_WEB, Ordering::Relaxed);
        return DISK_WEB;
    }
    let found = if ahci::is_ready() && has_orbyt_partition(DISK_SATA) {
        crate::serial_println!("[OK] Almacén de OrbytOS en el disco {}", ahci::kind());
        DISK_SATA
    } else if {
        // Only now are the other disks needed: they start on threads of their own.
        crate::boot_tasks::wait(crate::boot_tasks::NVME);
        crate::nvme::is_ready()
            && crate::nvme::info().is_some_and(|i| i.sector_size == 512)
            && has_orbyt_partition(DISK_NVME)
    } {
        crate::serial_println!("[OK] Almacén de OrbytOS en el disco NVMe");
        DISK_NVME
    } else if find_usb() {
        crate::serial_println!("[OK] Almacén de OrbytOS en la memoria USB");
        DISK_USB
    } else {
        crate::serial_println!(
            "[INFO] No se encuentra el disco desde el que arrancó OrbytOS: no se guardará nada (los demás discos no se tocan)"
        );
        DISK_NONE
    };
    DISK.store(found, Ordering::Relaxed);
    // From here on a PC that hangs leaves something to read.
    #[cfg(not(target_arch = "wasm32"))]
    if found != DISK_NONE {
        if let Err(e) = write_log_file(&crate::serial::boot_log()) {
            crate::serial_println!("[DIAG] BOOTLOG.TXT no escrito: {}", e);
        }
    }
    found
}

pub(crate) fn raw_write(kind: u8, lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
    match kind {
        DISK_SATA => ahci::write_sectors(lba, count, data),
        DISK_USB => crate::usb::storage::system_write(lba, count, data),
        DISK_NVME => {
            crate::nvme::write_sectors(lba, count, data)?;
            let _ = crate::nvme::flush();
            Ok(())
        }
        #[cfg(target_arch = "wasm32")]
        DISK_WEB => crate::web::disk_write(lba, count, data),
        _ => Err("sin disco de OrbytOS"),
    }
}

/// First and last LBA of the boot partition, from the GPT. Disks made before December 2026 have
/// a small one, up to 114 687; now it is of 512 MiB (tools/make_disk_image.py).
static ESP_FIRST: AtomicU64 = AtomicU64::new(2048);
static ESP_LAST: AtomicU64 = AtomicU64::new(114_687);

pub(crate) fn esp() -> (u64, u64) {
    (ESP_FIRST.load(Ordering::Relaxed), ESP_LAST.load(Ordering::Relaxed))
}
const BOOTLOG_MAGIC: &[u8] = b"ORBYTOS-BOOTLOG v1";

static BEFORE: SpinLock<Option<Vec<u8>>> = SpinLock::new(None);

/// The log the start before this one left, if it could be read.
pub fn previous_log() -> Option<String> {
    BEFORE.lock().as_ref().filter(|v| !v.is_empty()).map(|v| String::from_utf8_lossy(v).replace('\r', ""))
}

/// OrbytOS has stopped: leaves the log on its disk, so the next start can tell what happened.
/// Interrupts are off, so nothing else runs on this processor meanwhile; only the sectors of
/// BOOTLOG.TXT are written. If the disk was in use, this just waits for ever: all was over.
pub fn write_last_words() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static DONE: AtomicBool = AtomicBool::new(false);
        if !DONE.swap(true, Ordering::AcqRel) {
            let _ = write_log_file(&crate::serial::boot_log());
        }
    }
}

const BEFORE_MARK: &[u8] = b"\r\n===== Registro anterior a este arranque =====\r\n";

/// Writes `text` into BOOTLOG.TXT on the OrbytOS disk (the USB stick on a real PC), so the
/// log can be read from another computer. The file is pre-allocated, contiguous, by the
/// image builder; this overwrites its sectors only, after checking that the FAT32 root
/// directory names it, that it lies inside the ESP and that it starts with the marker.
pub fn write_log_file(text: &str) -> Result<usize, &'static str> {
    let (kind, lba, size) = boot_file(b"BOOTLOG TXT")?;
    let sectors = size / 512;
    if sectors == 0 || sectors > 1024 {
        return Err("BOOTLOG.TXT fuera de sitio");
    }
    let mut first = vec![0u8; 512];
    raw_read(kind, lba, 1, &mut first)?;
    if !first.starts_with(BOOTLOG_MAGIC) {
        return Err("BOOTLOG.TXT no tiene la marca de OrbytOS");
    }
    // What the start before this one left goes after it: what failed may be there. With the second
    // safe start in a row, the one that matters is still the first that hung.
    if BEFORE.lock().is_none() {
        let mut old = vec![0u8; sectors * 512];
        raw_read(kind, lba, sectors as u32, &mut old)?;
        let end = old.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
        let (from, end) = match old.windows(BEFORE_MARK.len()).position(|w| w == BEFORE_MARK) {
            Some(i) if crate::guard::level() > 1 => (i + BEFORE_MARK.len(), end),
            Some(i) => (BOOTLOG_MAGIC.len(), i),
            None => (BOOTLOG_MAGIC.len(), end),
        };
        *BEFORE.lock() = Some(old.get(from..end).unwrap_or(&[]).to_vec());
    }
    let before = BEFORE.lock().clone().unwrap_or_default();
    let before = &before[..before.len().min(size / 2)];
    let mut out: Vec<u8> = Vec::with_capacity(size);
    out.extend_from_slice(BOOTLOG_MAGIC);
    out.extend_from_slice(b"\r\n");
    for b in text.bytes() {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    if !before.is_empty() {
        out.truncate(size - before.len() - BEFORE_MARK.len());
        out.extend_from_slice(BEFORE_MARK);
        out.extend_from_slice(before);
    }
    out.truncate(size);
    out.resize(size, b' ');
    raw_write(kind, lba, sectors as u32, &out)?;
    Ok(text.len().min(size))
}

/// An empty file also gives this error.
const OUTSIDE: &str = "archivo fuera de la partición de arranque";

/// (disk, first sector, bytes) of a file the image builder left, in one piece, in the root of the
/// boot partition.
pub(crate) fn boot_file(name: &[u8; 11]) -> Result<(u8, u64, usize), &'static str> {
    let kind = disk();
    if !matches!(kind, DISK_SATA | DISK_USB | DISK_NVME) {
        return Err("sin disco de OrbytOS");
    }
    let (esp_first, esp_last) = esp();
    let mut bpb = vec![0u8; 512];
    raw_read(kind, esp_first, 1, &mut bpb)?;
    let le16 = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
    let le32 = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64;
    if &bpb[82..90] != b"FAT32   " || le16(&bpb, 11) != 512 {
        return Err("la partición de arranque no es la FAT32 de OrbytOS");
    }
    let spc = bpb[13].max(1) as u64;
    let reserved = le16(&bpb, 14);
    let fats = bpb[16] as u64;
    let fat_sz = le32(&bpb, 36);
    let root = le32(&bpb, 44);
    let data_start = esp_first + reserved + fats * fat_sz;
    let cl_lba = |c: u64| data_start + (c - 2) * spc;
    let mut dir = vec![0u8; (512 * spc) as usize];
    raw_read(kind, cl_lba(root), spc as u32, &mut dir)?;
    let entry = dir.chunks(32).find(|e| &e[0..11] == name).ok_or("no está en la partición de arranque")?;
    let cluster = (le16(entry, 20) << 16) | le16(entry, 26);
    let size = le32(entry, 28);
    if cluster < 3 {
        return Err(OUTSIDE);
    }
    let lba = cl_lba(cluster);
    if lba + size.div_ceil(512) > esp_last + 1 {
        return Err(OUTSIDE);
    }
    Ok((kind, lba, size as usize))
}

/// Whether the root of the boot partition has this file, even an empty one.
pub(crate) fn boot_file_exists(name: &[u8; 11]) -> bool {
    !matches!(boot_file(name), Err(e) if e != OUTSIDE)
}

/// True when there is an OrbytOS disk to save to.
pub fn available() -> bool {
    #[cfg(target_arch = "wasm32")]
    if disk() == DISK_WEB {
        return true;
    }
    matches!(disk(), DISK_SATA | DISK_USB | DISK_NVME)
}

/// Human-readable name of the active persistence backend.
pub fn backend_name() -> &'static str {
    match disk() {
        DISK_SATA => ahci::kind(),
        DISK_NVME => "NVMe SSD",
        DISK_USB => "USB",
        #[cfg(target_arch = "wasm32")]
        DISK_WEB => "Disco en la nube",
        _ => "RAM (sin disco)",
    }
}

fn disk_read(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    raw_read(disk(), lba, count, buf)
}

/// Writes only inside the OrbytOS data partition of the OrbytOS disk.
fn disk_write(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
    if lba < data_first() || lba + count as u64 > data_first() + data_sectors() as u64 {
        return Err("escritura fuera de la partición de OrbytOS");
    }
    raw_write(disk(), lba, count, data)
}

/// First sector of the data partition, from the GPT.
static DATA_FIRST: AtomicU64 = AtomicU64::new(114_688);

fn data_first() -> u64 {
    DATA_FIRST.load(Ordering::Relaxed)
}

/// Size of the data partition in the original 256 MiB image (~200 MiB).
const LEGACY_DATA_SECTORS: usize = 409_567;
/// Size of the data partition on this disk (from its GPT).
static PART_SECTORS: AtomicU64 = AtomicU64::new(LEGACY_DATA_SECTORS as u64);
/// The record stores the payload length in 32 bits.
const MAX_PAYLOAD_BYTES: usize = 0xF000_0000;

fn data_sectors() -> usize {
    PART_SECTORS.load(Ordering::Relaxed) as usize
}

/// Sectors of each slot in the layout this disk uses now.
fn slot_sectors_now() -> usize {
    (data_sectors() - RECORD_SECTORS as usize) / 2
}

/// Bytes one saved state can take on this disk (each save keeps the previous copy too).
pub fn capacity_bytes() -> u64 {
    if available() {
        (slot_sectors_now() as u64 * 512).min(MAX_PAYLOAD_BYTES as u64)
    } else {
        0
    }
}

/// The end of the partition that no saved state can reach: (first free sector, one past the
/// last), as disk sectors. Empty (first >= end) on small disks.
pub(crate) fn unused_tail() -> (u64, u64) {
    let end = data_first() + data_sectors() as u64;
    let mut from = slot_lba(1, slot_sectors_now()) + (MAX_PAYLOAD_BYTES / 512) as u64;
    // A copy saved with another layout may still be there until the next saves replace it.
    let mut recs = [0u8; 1024];
    if disk_read(data_first(), 2, &mut recs).is_err() {
        return (end, end);
    }
    for r in recs.chunks(512).filter_map(parse_record) {
        let end = if r.at > 0 { usable(r.geom) } else { r.len.div_ceil(512) };
        from = from.max(slot_lba(r.slot, r.geom) + end as u64);
    }
    (from, end)
}

const MAGIC: [u8; 8] = *b"ORBYTDB1";
const VERSION: u32 = 1;
const HDR_SIZE: usize = 24;

const REC_MAGIC: [u8; 8] = *b"ORBYTJ02";
const REC_VERSION: u32 = 2;
const REC_VERSION_CV: u32 = 3;
/// Only what changed since the full copy of the same slot: plain, and encrypted.
const REC_VERSION_DELTA: u32 = 4;
const REC_VERSION_DELTA_CV: u32 = 5;
/// Sectors used by the two commit records.
const RECORD_SECTORS: u64 = 2;
/// Sectors in each data slot of the original layout (records without a slot size).
const LEGACY_SLOT_SECTORS: usize = (LEGACY_DATA_SECTORS - RECORD_SECTORS as usize) / 2;

/// The committed state on disk: sequence number, its slot and its record sector.
#[derive(Clone, Copy, Debug)]
struct Journal {
    seq: u64,
    slot: u8,
    rec: u8,
    was_plaintext: bool,
    slot_sectors: usize,
    /// Slot size of the layout the committed state was written with.
    geom: usize,
}

/// Before anything is loaded: the first save goes to slot 0, record 0.
static JOURNAL: crate::memory::SpinLock<Journal> = crate::memory::SpinLock::new(Journal {
    seq: 0,
    slot: 1,
    rec: 1,
    was_plaintext: false,
    slot_sectors: 0,
    geom: 0,
});

static SETUP_DONE: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static SAVE_NOW: AtomicBool = AtomicBool::new(false);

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

/// When a save that failed is tried again (uptime ms, 0 = none pending).
static RETRY_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn take_dirty() -> bool {
    let r = RETRY_AT.load(Ordering::Acquire);
    if r != 0 && crate::timer::uptime_ms() >= r {
        RETRY_AT.store(0, Ordering::Release);
        DIRTY.store(false, Ordering::Release);
        return true;
    }
    DIRTY.swap(false, Ordering::AcqRel)
}

pub fn request_save_now() {
    SAVE_NOW.store(true, Ordering::Release);
    DIRTY.store(true, Ordering::Release);
}

pub fn take_save_now() -> bool {
    SAVE_NOW.swap(false, Ordering::AcqRel)
}

/// CRC-32 tables for eight bytes at a time: a whole state (hundreds of MiB) goes through here.
static CRC: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 {
        let mut k = 1;
        while k < 8 {
            t[k][i] = (t[k - 1][i] >> 8) ^ t[0][(t[k - 1][i] & 0xFF) as usize];
            k += 1;
        }
        i += 1;
    }
    t
};

pub(crate) fn crc32_bytes(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut eights = data.chunks_exact(8);
    for b in &mut eights {
        let v = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) ^ crc as u64;
        crc = 0;
        for k in 0..8 {
            crc ^= CRC[7 - k][(v >> (k * 8)) as usize & 0xFF];
        }
    }
    for &b in eights.remainder() {
        crc = (crc >> 8) ^ CRC[0][((crc ^ b as u32) & 0xFF) as usize];
    }
    !crc
}

/// `crc32(A ++ B)` from the CRCs of A and B and the length of B (as zlib's crc32_combine).
fn crc32_combine(a: u32, b: u32, len_b: usize) -> u32 {
    fn times(m: &[u32; 32], mut v: u32) -> u32 {
        let mut r = 0;
        let mut i = 0;
        while v != 0 {
            if v & 1 != 0 {
                r ^= m[i];
            }
            v >>= 1;
            i += 1;
        }
        r
    }
    // Operator that adds one zero bit, squared again and again: 8 bits, 16, 32…
    let mut m = [0u32; 32];
    m[0] = 0xEDB8_8320;
    for i in 1..32 {
        m[i] = 1 << (i - 1);
    }
    let square = |m: &[u32; 32]| core::array::from_fn::<u32, 32, _>(|i| times(m, m[i]));
    for _ in 0..3 {
        m = square(&m);
    }
    let (mut crc, mut n) = (a, len_b);
    while n != 0 {
        if n & 1 != 0 {
            crc = times(&m, crc);
        }
        n >>= 1;
        if n != 0 {
            m = square(&m);
        }
    }
    crc ^ b
}

/// CRC of something big, split over all the cores.
fn crc32_parallel(data: &[u8]) -> u32 {
    const PIECE: usize = 4 << 20;
    let n = data.len().div_ceil(PIECE);
    if n < 2 {
        return crc32_bytes(data);
    }
    let crcs: Vec<AtomicU32> = (0..n).map(|_| AtomicU32::new(0)).collect();
    let piece = |i: usize| &data[i * PIECE..((i + 1) * PIECE).min(data.len())];
    crate::smp::parallel_for(n, |i| crcs[i].store(crc32_bytes(piece(i)), Ordering::Release));
    (1..n).fold(crcs[0].load(Ordering::Acquire), |acc, i| {
        crc32_combine(acc, crcs[i].load(Ordering::Acquire), piece(i).len())
    })
}

/// A buffer of `n` bytes that is about to be overwritten: clearing hundreds of MiB first
/// takes as long as reading them.
fn buffer_for_reading(n: usize) -> Option<Vec<u8>> {
    let mut v: Vec<u8> = Vec::new();
    v.try_reserve_exact(n).ok()?;
    // Any byte is a valid u8, and the callers read all of it from the disk or drop it.
    unsafe { v.set_len(n) };
    Some(v)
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
    vault: Option<corevault::VaultHeader>,
    /// Sectors per slot in the layout it was written with.
    geom: usize,
    /// Where in the slot (sectors) the changes are; 0: it is a full copy.
    at: usize,
}

fn parse_record(sec: &[u8]) -> Option<Record> {
    if sec.len() < 512 || sec[0..8] != REC_MAGIC {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes([sec[o], sec[o + 1], sec[o + 2], sec[o + 3]]);
    let ver = u32_at(8);
    let vault = match ver {
        REC_VERSION => {
            if crc32_bytes(&sec[0..36]) != u32_at(36) {
                return None;
            }
            None
        }
        REC_VERSION_CV => {
            if crc32_bytes(&sec[0..508]) != u32_at(508) {
                return None;
            }
            Some(corevault::VaultHeader::decode_from(sec)?)
        }
        REC_VERSION_DELTA | REC_VERSION_DELTA_CV => {
            if crc32_bytes(&sec[0..508]) != u32_at(508) {
                return None;
            }
            if ver == REC_VERSION_DELTA { None } else { Some(corevault::VaultHeader::decode_from(sec)?) }
        }
        _ => return None,
    };
    let slot = sec[20];
    let len = u32_at(24) as usize;
    let geom = if sec[23] == 1 { u32_at(32) as usize } else { LEGACY_SLOT_SECTORS };
    let at = if ver >= REC_VERSION_DELTA { u32_at(36) as usize } else { 0 };
    if ver >= REC_VERSION_DELTA && (at == 0 || at.saturating_add(len.div_ceil(512)) > usable(geom)) {
        return None;
    }
    if slot > 1
        || len == 0
        || len > MAX_PAYLOAD_BYTES
        || len.div_ceil(512) > geom
        // Only this record's own copy has to fit: after the partition shrinks (e.g. to make
        // room for the backup partition) a copy saved with the older, larger slots is still
        // readable, and the next save moves to the new layout.
        || RECORD_SECTORS as usize + slot as usize * geom + len.div_ceil(512) > data_sectors()
    {
        return None;
    }
    Some(Record {
        seq: u64::from_le_bytes(sec[12..20].try_into().ok()?),
        slot,
        setup_done: sec[21] != 0,
        len,
        crc: u32_at(28),
        vault,
        geom,
        at,
    })
}

fn build_record(
    seq: u64,
    slot: u8,
    setup_done: bool,
    len: usize,
    crc: u32,
    vault: Option<&corevault::VaultHeader>,
    at: usize,
) -> [u8; 512] {
    let mut r = [0u8; 512];
    r[0..8].copy_from_slice(&REC_MAGIC);
    let ver = match (at > 0, vault.is_some()) {
        (false, false) => REC_VERSION,
        (false, true) => REC_VERSION_CV,
        (true, false) => REC_VERSION_DELTA,
        (true, true) => REC_VERSION_DELTA_CV,
    };
    r[8..12].copy_from_slice(&ver.to_le_bytes());
    r[12..20].copy_from_slice(&seq.to_le_bytes());
    r[20] = slot;
    r[21] = setup_done as u8;
    r[24..28].copy_from_slice(&(len as u32).to_le_bytes());
    r[28..32].copy_from_slice(&crc.to_le_bytes());
    // Slot size of this layout (byte 23 marks the field; older records lack it).
    r[23] = 1;
    r[32..36].copy_from_slice(&(slot_sectors_now() as u32).to_le_bytes());
    if at > 0 {
        r[36..40].copy_from_slice(&(at as u32).to_le_bytes());
    }
    if let Some(vh) = vault {
        vh.encode_into(&mut r);
    }
    if at > 0 || vault.is_some() {
        let rc = crc32_bytes(&r[0..508]);
        r[508..512].copy_from_slice(&rc.to_le_bytes());
    } else {
        let rc = crc32_bytes(&r[0..36]);
        r[36..40].copy_from_slice(&rc.to_le_bytes());
    }
    r
}

// ---- Only what changed ----

/// Sectors of a slot that can be used (what is after them belongs to `modelvol`).
fn usable(geom: usize) -> usize {
    geom.min(MAX_PAYLOAD_BYTES / 512)
}

/// The full copy that the changes are counted from.
struct Base {
    seq: u64,
    crc: u32,
    /// Its commit record, and whether it is already at the end of its slot too.
    record: [u8; 512],
    kept: bool,
    sectors: usize,
    vault_gen: u64,
    /// The area to use next.
    area: usize,
    /// What it holds. `Weak`: the contents that are no longer in use are not kept in memory,
    /// and an address cannot be given to another file meanwhile.
    files: alloc::collections::BTreeMap<String, (bool, alloc::sync::Weak<Vec<u8>>)>,
}

static BASE: SpinLock<Option<Base>> = SpinLock::new(None);

fn files_of(entries: &[fs::SnapshotEntry]) -> alloc::collections::BTreeMap<String, (bool, alloc::sync::Weak<Vec<u8>>)> {
    entries.iter().map(|e| (e.0.clone(), (e.1, alloc::sync::Arc::downgrade(&e.2)))).collect()
}

/// Under this a full copy is cheap, and every version of OrbytOS can read it.
const BIG: usize = 64 << 20;
const AREA_MAX: usize = (256 << 20) / 512;

/// The two areas of a slot whose full copy takes `base` sectors: (start of the first, size).
fn areas(geom: usize, base: usize) -> Option<(usize, usize)> {
    let end = usable(geom).checked_sub(2)?;
    let size = (end.checked_sub(base)? / 2).min(AREA_MAX);
    (size > 0).then(|| (end - 2 * size, size))
}

const ADDED: u8 = 0;
const FOLDER: u8 = 1;
const GONE: u8 = 2;

/// Saves only what changed since the full copy. `None`: a full copy is needed.
fn save_changes(setup_done: bool, prefs: &[u8], entries: &[fs::SnapshotEntry], origins: &[(String, String)]) -> Option<Result<(), &'static str>> {
    let cur = *JOURNAL.lock();
    // The version from before an update cannot read this: not until the new one is settled.
    if crate::bootvol::on_trial() || crate::guard::waiting() || cur.geom != slot_sectors_now() {
        return None;
    }
    // One save at a time: nobody else touches it meanwhile.
    let mut base = BASE.lock().take()?;
    let (first, size) = areas(cur.geom, base.sectors)?;
    if base.sectors * 512 < BIG || base.vault_gen != corevault::generation() || base.seq > cur.seq {
        return None;
    }
    // What changed.
    let mut left: alloc::collections::BTreeSet<&str> = base.files.keys().map(|k| k.as_str()).collect();
    let mut news: Vec<&fs::SnapshotEntry> = Vec::new();
    let mut total = 12 + 16 + 4 + prefs.len() + 4 + 4 + origins.iter().map(|(k, v)| k.len() + v.len() + 8).sum::<usize>();
    for e in entries {
        left.remove(e.0.as_str());
        // A folder has no contents: being there is all.
        let same = base.files.get(&e.0).is_some_and(|b| b.0 == e.1 && (e.1 || core::ptr::eq(b.1.as_ptr(), alloc::sync::Arc::as_ptr(&e.2))));
        if !same {
            total += e.0.len() + e.2.len() + 9;
            news.push(e);
        }
    }
    total += left.iter().map(|p| p.len() + 9).sum::<usize>();
    let most = (size * 512).min((base.sectors * 512 / 3).max(32 << 20));
    let mut out: Vec<u8> = Vec::new();
    if total > most || out.try_reserve_exact(total + 1024).is_err() {
        return None;
    }
    let mut lp = |out: &mut Vec<u8>, b: &[u8]| {
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    };
    out.extend_from_slice(&base.seq.to_le_bytes());
    out.extend_from_slice(&base.crc.to_le_bytes());
    lp(&mut out, prefs);
    out.extend_from_slice(&((news.len() + left.len()) as u32).to_le_bytes());
    for p in &left {
        lp(&mut out, p.as_bytes());
        out.push(GONE);
        lp(&mut out, &[]);
    }
    for e in &news {
        lp(&mut out, e.0.as_bytes());
        out.push(if e.1 { FOLDER } else { ADDED });
        lp(&mut out, &e.2);
    }
    out.extend_from_slice(&(origins.len() as u32).to_le_bytes());
    for (k, v) in origins {
        lp(&mut out, k.as_bytes());
        lp(&mut out, v.as_bytes());
    }
    drop(left);

    let r = (|| {
        let (slot, geom, seq, rec) = (cur.slot, cur.geom, cur.seq + 1, 1 - cur.rec);
        if !base.kept {
            // The next record goes over the one of the full copy: two more of it, and seen
            // to be there, before anything depends on them.
            let mut two = [0u8; 1024];
            two[..512].copy_from_slice(&base.record);
            two[512..].copy_from_slice(&base.record);
            let at = slot_lba(slot, geom) + usable(geom) as u64 - 2;
            disk_write(at, 2, &two)?;
            let mut back = [0u8; 1024];
            disk_read(at, 2, &mut back)?;
            if back != two {
                return Err("El disco no guarda lo que se le escribe");
            }
            base.kept = true;
        }
        let at = first + base.area * size;
        let (vault, mut bytes) = match corevault::seal_payload_owned(seq, slot, setup_done, out) {
            Ok((h, b)) => (Some(h), b),
            Err(b) => (None, b),
        };
        let (len, crc) = (bytes.len(), crc32_parallel(&bytes));
        bytes.resize(len.div_ceil(512) * 512, 0);
        disk_write(slot_lba(slot, geom) + at as u64, (bytes.len() / 512) as u32, &bytes)?;
        let record = build_record(seq, slot, setup_done, len, crc, vault.as_ref(), at);
        disk_write(data_first() + rec as u64, 1, &record)?;
        base.area = 1 - base.area;
        *JOURNAL.lock() = Journal { seq, rec, ..cur };
        LAST_SAVE_BYTES.store(len as u64, Ordering::Relaxed);
        Ok(())
    })();
    *BASE.lock() = Some(base);
    Some(r)
}

/// The full copy that `r`, a record of changes, counts from.
fn base_of(r: &Record) -> Option<(Record, [u8; 512])> {
    let mut two = [0u8; 1024];
    disk_read(slot_lba(r.slot, r.geom) + usable(r.geom) as u64 - 2, 2, &mut two).ok()?;
    two.chunks(512).find_map(|s| {
        let b = parse_record(s)?;
        (b.at == 0 && b.slot == r.slot && b.geom == r.geom && b.seq < r.seq).then(|| (b, s.try_into().unwrap()))
    })
}

/// Puts the changes in `p` on top of the full copy (`seq`, `crc`).
fn apply_changes(st: PersistedState, p: &[u8], seq: u64, crc: u32, setup_done: bool) -> Option<PersistedState> {
    if p.len() < 12 || p[..8] != seq.to_le_bytes() || p[8..12] != crc.to_le_bytes() {
        return None;
    }
    let text = |b: &[u8]| core::str::from_utf8(b).ok().map(String::from);
    let mut cur = &p[12..];
    let prefs_blob = take_bytes(&mut cur)?.to_vec();
    let mut all: alloc::collections::BTreeMap<String, (bool, alloc::sync::Arc<Vec<u8>>)> =
        st.entries.into_iter().map(|e| (e.0, (e.1, e.2))).collect();
    for _ in 0..take_u32(&mut cur)? {
        let path = text(take_bytes(&mut cur)?)?;
        let kind = *cur.first()?;
        cur = &cur[1..];
        let data = take_bytes(&mut cur)?;
        match kind {
            GONE => {
                all.remove(&path);
            }
            _ => {
                all.insert(path, (kind == FOLDER, alloc::sync::Arc::new(data.to_vec())));
            }
        }
    }
    let mut trash_origins = Vec::new();
    for _ in 0..take_u32(&mut cur)? {
        trash_origins.push((text(take_bytes(&mut cur)?)?, text(take_bytes(&mut cur)?)?));
    }
    let mut entries: Vec<fs::SnapshotEntry> = all.into_iter().map(|(p, (d, c))| (p, d, c)).collect();
    // As the tree gives them: a folder, what is in it, and then the next one.
    entries.sort_by(|a, b| a.0.split('/').cmp(b.0.split('/')));
    Some(PersistedState { setup_done, prefs_blob, entries, trash_origins })
}

/// Remembers the full copy just loaded, for the next saves to add to it. `at`: the changes
/// loaded with it (0: none).
fn remember_base(record: [u8; 512], entries: &[fs::SnapshotEntry], at: usize) {
    let Some(r) = parse_record(&record) else { return };
    let sectors = r.len.div_ceil(512);
    let area = match areas(r.geom, sectors) {
        // The one that is not in use.
        Some((first, size)) if at > 0 => (at < first + size) as usize,
        _ => 0,
    };
    *BASE.lock() = Some(Base {
        seq: r.seq,
        crc: r.crc,
        record,
        kept: at > 0,
        sectors,
        vault_gen: corevault::generation(),
        area,
        files: files_of(entries),
    });
}

/// Files that programs make again by themselves and only slow the saves down.
fn worth_saving(e: &fs::SnapshotEntry) -> bool {
    e.1 || !e.0.split_once("/.soli/").is_some_and(|(_, p)| p.starts_with("tmp/") || p.starts_with("var/tmp/") || p.starts_with("root/.cache/"))
}

fn slot_lba(slot: u8, geom: usize) -> u64 {
    data_first() + RECORD_SECTORS + slot as u64 * geom as u64
}

/// Reads `len` bytes at `lba` and checks them against `crc`. While one piece comes from the
/// disk, the other cores check the ones before it.
fn read_payload(lba: u64, len: usize, crc: u32) -> Option<Vec<u8>> {
    const PIECE: usize = 4 << 20;
    struct Checks {
        base: usize,
        len: usize,
        crcs: Vec<AtomicU32>,
        done: AtomicUsize,
    }
    impl Checks {
        fn check(&self, i: usize) {
            let from = i * PIECE;
            let n = (self.len - from).min(PIECE);
            // The buffer outlives every check (see the wait below), and this piece is read.
            let data = unsafe { core::slice::from_raw_parts((self.base + from) as *const u8, n) };
            self.crcs[i].store(crc32_bytes(data), Ordering::Release);
            self.done.fetch_add(1, Ordering::AcqRel);
        }
    }
    let t0 = crate::timer::uptime_ms();
    let sectors = len.div_ceil(512);
    let mut raw = buffer_for_reading(sectors * 512)?;
    let n = len.div_ceil(PIECE);
    let checks = alloc::sync::Arc::new(Checks {
        base: raw.as_mut_ptr() as usize,
        len,
        crcs: (0..n).map(|_| AtomicU32::new(0)).collect(),
        done: AtomicUsize::new(0),
    });
    let mut ok = true;
    let mut started = 0;
    for (i, piece) in raw.chunks_mut(PIECE).enumerate() {
        if disk_read(lba + (i * PIECE / 512) as u64, (piece.len() / 512) as u32, piece).is_err() {
            ok = false;
            break;
        }
        started += 1;
        let c = checks.clone();
        if crate::smp::cpus_online() < 2 || !crate::smp::submit(alloc::boxed::Box::new(move || c.check(i))) {
            checks.check(i);
        }
        crate::splash::progress((i + 1) as u64, n as u64);
    }
    let t1 = crate::timer::uptime_ms();
    // Nobody may be looking at the buffer when it is returned or freed.
    while checks.done.load(Ordering::Acquire) < started {
        core::hint::spin_loop();
    }
    if !ok {
        return None;
    }
    let total = (1..n).fold(checks.crcs[0].load(Ordering::Acquire), |acc, i| {
        crc32_combine(acc, checks.crcs[i].load(Ordering::Acquire), (len - i * PIECE).min(PIECE))
    });
    if total != crc {
        return None;
    }
    crate::serial_println!(
        "[PERSIST] {} MiB leídos en {} ms (+{} ms de comprobación)",
        len >> 20,
        t1 - t0,
        crate::timer::uptime_ms() - t1
    );
    raw.truncate(len);
    Some(raw)
}

/// Stops with a reason the person can act on. Going on would look like an empty disk: the
/// Setup Assistant would open and the next save would replace their files.
fn need_more_memory(files: usize) -> ! {
    panic!(
        "Falta memoria RAM para abrir tus archivos: ocupan {} MiB y quedan {} MiB libres. Siguen a salvo en el disco: da más RAM al equipo y reinicia.",
        files >> 20,
        crate::memory::free_bytes() >> 20
    );
}

/// Free memory to keep on top of what the saved files need.
const LOAD_MARGIN: usize = 64 << 20;

/// Gives the end of `v` (from `keep` on) back to the heap, without moving the rest.
fn release_tail(v: Vec<u8>, keep: usize) -> Vec<u8> {
    let keep = keep.min(v.len());
    // Whole pages, and never so little that it would be one of the heap's small blocks.
    let new_cap = keep.max(1 << 20).div_ceil(4096) * 4096;
    let mut v = core::mem::ManuallyDrop::new(v);
    let (p, cap) = (v.as_mut_ptr(), v.capacity());
    if cap < new_cap + (1 << 20) {
        return unsafe { Vec::from_raw_parts(p, keep, cap) };
    }
    // Big blocks have no header: any 16-byte aligned part of one can be freed by its size
    // (see `heap::Heap::dealloc_big`), and both parts are big ones.
    unsafe {
        let tail = core::alloc::Layout::from_size_align_unchecked(cap - new_cap, 1);
        alloc::alloc::dealloc(p.add(new_cap), tail);
        Vec::from_raw_parts(p, keep, new_cap)
    }
}

/// The content of every file in `index`, out of `payload`. When both do not fit in memory at
/// once, it goes from the last file to the first, freeing the payload as it advances.
fn unpack(mut payload: Vec<u8>, index: &[(String, bool, core::ops::Range<usize>)]) -> Vec<alloc::sync::Arc<Vec<u8>>> {
    const BATCH: usize = 32 << 20;
    let slices = |p: &[u8], part: &[(String, bool, core::ops::Range<usize>)]| -> Vec<alloc::sync::Arc<Vec<u8>>> {
        let v: Vec<&[u8]> = part.iter().map(|e| unsafe { core::slice::from_raw_parts(p.as_ptr().add(e.2.start), e.2.len()) }).collect();
        copy_all(&v)
    };
    if payload.len() + payload.len() / 8 + LOAD_MARGIN < crate::memory::free_bytes() {
        return slices(&payload, index);
    }
    crate::serial_println!("[PERSIST] poca memoria libre ({} MiB): los archivos se preparan por partes", crate::memory::free_bytes() >> 20);
    let mut parts: Vec<Vec<alloc::sync::Arc<Vec<u8>>>> = Vec::new();
    let mut end = index.len();
    while end > 0 {
        let (mut from, mut bytes) = (end, 0);
        while from > 0 && (bytes == 0 || bytes + index[from - 1].2.len() <= BATCH) {
            from -= 1;
            bytes += index[from].2.len() + 256;
        }
        if bytes + LOAD_MARGIN / 2 > crate::memory::free_bytes() {
            need_more_memory(payload.len());
        }
        parts.push(slices(&payload, &index[from..end]));
        payload = release_tail(payload, index[from].2.start);
        end = from;
    }
    parts.reverse();
    parts.into_iter().flatten().collect()
}

/// A copy of every file's content, made by all the cores in groups of about 1 MiB.
fn copy_all(index: &[&[u8]]) -> Vec<alloc::sync::Arc<Vec<u8>>> {
    let mut groups: Vec<core::ops::Range<usize>> = Vec::new();
    let (mut from, mut bytes) = (0, 0);
    for (i, e) in index.iter().enumerate() {
        bytes += e.len() + 256;
        if bytes >= 1 << 20 {
            groups.push(from..i + 1);
            (from, bytes) = (i + 1, 0);
        }
    }
    if from < index.len() {
        groups.push(from..index.len());
    }
    let done: Vec<crate::memory::SpinLock<Vec<alloc::sync::Arc<Vec<u8>>>>> =
        groups.iter().map(|_| crate::memory::SpinLock::new(Vec::new())).collect();
    let count = AtomicUsize::new(0);
    crate::smp::parallel_for(groups.len(), |g| {
        let v: Vec<_> = index[groups[g].clone()].iter().map(|e| alloc::sync::Arc::new(e.to_vec())).collect();
        *done[g].lock() = v;
        crate::splash::progress(count.fetch_add(1, Ordering::Relaxed) as u64 + 1, groups.len() as u64);
    });
    let mut out = Vec::with_capacity(index.len());
    for d in &done {
        out.append(&mut *d.lock());
    }
    out
}

fn decode(payload: Vec<u8>, setup_done: bool) -> Option<PersistedState> {
    let base = payload.as_ptr() as usize;
    let mut cur = &payload[..];
    let prefs_blob = take_bytes(&mut cur)?.to_vec();

    let fs_count = take_u32(&mut cur)? as usize;
    if fs_count > 4_000_000 {
        return None;
    }
    // First where each file is; then the copies, on all the cores.
    let mut index: Vec<(String, bool, core::ops::Range<usize>)> = Vec::with_capacity(fs_count.min(payload.len() / 9));
    for _ in 0..fs_count {
        let path_b = take_bytes(&mut cur)?;
        let path = String::from(core::str::from_utf8(path_b).ok()?);
        if cur.is_empty() {
            return None;
        }
        let is_dir = cur[0] != 0;
        cur = &cur[1..];
        let data = take_bytes(&mut cur)?;
        let at = data.as_ptr() as usize - base;
        index.push((path, is_dir, at..at + data.len()));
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

    crate::splash::stage(crate::splash::Stage::Unpacking);
    let t0 = crate::timer::uptime_ms();
    let copies = unpack(payload, &index);
    crate::serial_println!("[PERSIST] {} archivos preparados en {} ms", index.len(), crate::timer::uptime_ms() - t0);
    let entries: Vec<fs::SnapshotEntry> =
        index.into_iter().zip(copies).map(|((path, is_dir, _), data)| (path, is_dir, data)).collect();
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
    if total_sectors > LEGACY_DATA_SECTORS {
        return None;
    }
    let mut raw = vec![0u8; total_sectors * 512];
    disk_read(data_first(), total_sectors as u32, &mut raw).ok()?;
    let payload = &raw[HDR_SIZE..HDR_SIZE + payload_len];
    if crc32_bytes(payload) != stored_crc {
        return None;
    }
    decode(payload.to_vec(), setup_done)
}

/// Encrypted persisted state waiting to be unlocked with the user's password or recovery key.
pub struct LockedVault {
    pub header: corevault::VaultHeader,
    seq: u64,
    slot: u8,
    rec_idx: u8,
    setup_done: bool,
    /// Decrypted where it is, and taken, once it has been opened.
    ciphertext: crate::memory::YieldMutex<Vec<u8>>,
    geom: usize,
    /// The commit record of the full copy, and the changes since then.
    record: [u8; 512],
    changes: Option<(Record, crate::memory::YieldMutex<Vec<u8>>)>,
    /// The newest on the disk is not this one, but one that could not be read.
    old: bool,
    /// Sequence number the full copy was encrypted with.
    base_seq: u64,
}

impl LockedVault {
    pub fn vault_id_hex(&self) -> String {
        self.header.vault_id_hex()
    }

    fn finish_unlock(&self, pt: Vec<u8>, sectors: usize) -> Option<PersistedState> {
        let mut st = decode(pt, self.setup_done)?;
        let mut old = self.old;
        if !old {
            remember_base(self.record, &st.entries, self.changes.as_ref().map_or(0, |c| c.0.at));
        }
        if let Some((r, data)) = &self.changes {
            let mut p = core::mem::take(&mut *data.lock());
            let b = parse_record(&self.record)?;
            let open = r.vault.as_ref().is_some_and(|h| corevault::open_more(h, r.seq, r.slot, r.setup_done, &mut p));
            let whole = PersistedState { setup_done: st.setup_done, prefs_blob: st.prefs_blob.clone(), entries: st.entries.clone(), trash_origins: st.trash_origins.clone() };
            match if open { apply_changes(whole, &p, b.seq, b.crc, r.setup_done) } else { None } {
                Some(s) => st = s,
                None => {
                    crate::serial_println!("[PERSIST] los cambios #{} no se pueden abrir: queda la copia completa", r.seq);
                    old = true;
                    *BASE.lock() = None;
                }
            }
        }
        *JOURNAL.lock() = Journal {
            seq: self.seq,
            slot: self.slot,
            rec: self.rec_idx,
            was_plaintext: false,
            slot_sectors: sectors,
            geom: self.geom,
        };
        SETUP_DONE.store(st.setup_done, Ordering::Release);
        if !old {
            remember_loaded(&st);
        }
        Some(st)
    }

    pub fn unlock_with_password(&self, password: &str) -> Option<PersistedState> {
        let mut data = self.ciphertext.lock();
        let sectors = data.len().div_ceil(512);
        if !corevault::unlock_with_password(
            &self.header,
            self.base_seq,
            self.slot,
            self.setup_done,
            &mut data,
            password,
        ) {
            return None;
        }
        let pt = core::mem::take(&mut *data);
        drop(data);
        self.finish_unlock(pt, sectors)
    }

    pub fn unlock_with_recovery_key(&self, recovery_key: &str) -> Option<PersistedState> {
        let mut data = self.ciphertext.lock();
        let sectors = data.len().div_ceil(512);
        if !corevault::unlock_with_recovery_key(
            &self.header,
            self.base_seq,
            self.slot,
            self.setup_done,
            &mut data,
            recovery_key,
        ) {
            return None;
        }
        let pt = core::mem::take(&mut *data);
        drop(data);
        self.finish_unlock(pt, sectors)
    }
}

pub enum LoadOutcome {
    None,
    Plaintext(PersistedState),
    Locked(LockedVault),
}

pub fn probe_state() -> LoadOutcome {
    if !available() {
        return LoadOutcome::None;
    }
    crate::splash::stage(crate::splash::Stage::Reading);
    let mut recs_raw = [0u8; 1024];
    if disk_read(data_first(), 2, &mut recs_raw).is_err() {
        return LoadOutcome::None;
    }
    let mut recs: Vec<(u8, Record)> = (0..2u8)
        .filter_map(|i| parse_record(&recs_raw[i as usize * 512..(i as usize + 1) * 512]).map(|r| (i, r)))
        .collect();
    recs.sort_by(|a, b| b.1.seq.cmp(&a.1.seq));
    let max_seq = recs.first().map(|r| r.1.seq).unwrap_or(0);

    for (idx, top) in recs {
        // Changes: they come with the full copy they are counted from.
        let (rec, record, changes) = if top.at > 0 {
            let Some((b, raw)) = base_of(&top) else {
                crate::serial_println!("[PERSIST] cambios #{} sin su copia completa, probando el anterior", top.seq);
                continue;
            };
            let Some(data) = read_payload(slot_lba(top.slot, top.geom) + top.at as u64, top.len, top.crc) else {
                crate::serial_println!("[PERSIST] cambios #{} dañados, probando el anterior", top.seq);
                continue;
            };
            (b, raw, Some((top, data)))
        } else {
            let mut raw = [0u8; 512];
            raw.copy_from_slice(&recs_raw[idx as usize * 512..(idx as usize + 1) * 512]);
            (top, raw, None)
        };
        let newest = changes.as_ref().map_or(rec.seq, |c| c.0.seq);
        if rec.len + LOAD_MARGIN > crate::memory::free_bytes() {
            need_more_memory(rec.len);
        }
        let Some(raw) = read_payload(slot_lba(rec.slot, rec.geom), rec.len, rec.crc) else {
            crate::serial_println!("[PERSIST] guardado #{} dañado, probando el anterior", rec.seq);
            continue;
        };
        let sectors = rec.len.div_ceil(512);
        if rec.vault.is_some() != changes.as_ref().map_or(rec.vault.is_some(), |c| c.0.vault.is_some()) {
            continue;
        }
        if let Some(vault_hdr) = rec.vault {
            crate::serial_println!(
                "[COREVAULT] Volumen cifrado #{} detectado (copia {})",
                rec.seq,
                if rec.slot == 0 { 'A' } else { 'B' }
            );
            return LoadOutcome::Locked(LockedVault {
                header: vault_hdr,
                seq: newest.max(max_seq),
                base_seq: rec.seq,
                record,
                old: newest != max_seq,
                changes: changes.map(|(r, d)| (r, crate::memory::YieldMutex::new(d))),
                slot: rec.slot,
                rec_idx: idx,
                setup_done: rec.setup_done,
                ciphertext: crate::memory::YieldMutex::new(raw),
                geom: rec.geom,
            });
        }
        let at = changes.as_ref().map_or(0, |c| c.0.at);
        let loaded = decode(raw, rec.setup_done).and_then(|st| {
            if newest == max_seq {
                remember_base(record, &st.entries, at);
            }
            match &changes {
                Some((r, p)) => apply_changes(st, p, rec.seq, rec.crc, r.setup_done),
                None => Some(st),
            }
        });
        if loaded.is_none() {
            *BASE.lock() = None;
        }
        if let Some(st) = loaded {
            *JOURNAL.lock() = Journal {
                seq: max_seq,
                slot: rec.slot,
                rec: idx,
                was_plaintext: true,
                slot_sectors: sectors,
                geom: rec.geom,
            };
            if rec.geom != slot_sectors_now() {
                crate::serial_println!(
                    "[PERSIST] partición de {} MiB: el próximo guardado pasa a copias de {} MiB",
                    data_sectors() / 2048,
                    slot_sectors_now() / 2048
                );
            }
            if newest != max_seq {
                crate::serial_println!("[PERSIST] el último guardado estaba incompleto; recuperado el anterior (#{})", newest);
            } else {
                crate::serial_println!("[PERSIST] estado #{} cargado ({}copia {})", newest, if at > 0 { "completa y cambios, " } else { "" }, if rec.slot == 0 { 'A' } else { 'B' });
            }
            SETUP_DONE.store(st.setup_done, Ordering::Release);
            if newest == max_seq {
                remember_loaded(&st);
            }
            return LoadOutcome::Plaintext(st);
        }
        crate::serial_println!("[PERSIST] guardado #{} dañado, probando el anterior", rec.seq);
    }

    // Old format: its data starts at sector 0 (overlapping record 1 and slot A), so the
    // next save goes to slot B and commits through record 0 (replacing the old header in
    // one sector write).
    let Some(st) = load_v1(&recs_raw[..512]) else {
        return LoadOutcome::None;
    };
    *JOURNAL.lock() = Journal {
        seq: 0,
        slot: 0,
        rec: 1,
        was_plaintext: true,
        slot_sectors: 0,
        geom: LEGACY_SLOT_SECTORS,
    };
    crate::serial_println!("[PERSIST] estado en formato antiguo cargado; se migrará al guardar");
    SETUP_DONE.store(st.setup_done, Ordering::Release);
    LoadOutcome::Plaintext(st)
}

pub fn load_state() -> Option<PersistedState> {
    match probe_state() {
        LoadOutcome::Plaintext(st) => Some(st),
        _ => None,
    }
}

fn zero_sectors(lba: u64, count: usize) {
    if count == 0 {
        return;
    }
    const CHUNK: usize = 128;
    let zeros = vec![0u8; CHUNK * 512];
    let mut off = 0usize;
    while off < count {
        let take = (count - off).min(CHUNK);
        let _ = disk_write(lba + off as u64, take as u32, &zeros[..take * 512]);
        off += take;
    }
}

/// One save at a time (the desktop may save in the background while it shuts down).
static SAVING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether a background save is running.
pub fn is_saving() -> bool {
    SAVING.load(core::sync::atomic::Ordering::Acquire)
}

/// Saves on a thread of its own, so the desktop keeps drawing while the files are
/// encrypted and written. Returns false (nothing started) while another save runs.
pub fn save_state_background(setup_done: bool, prefs_blob: alloc::vec::Vec<u8>) -> bool {
    if is_saving() {
        return false;
    }
    // Each save encrypts and writes everything again: a big state (a Linux system with a
    // browser writing its profile all the time) is saved at most every so often, not on
    // every change. 40 ms per MiB of the last save, up to a minute.
    let gap = ((LAST_SAVE_BYTES.load(Ordering::Relaxed) >> 20) * 40).min(60_000);
    // And a slow disk (a USB stick) is left alone nine tenths of the time: whatever else is on
    // USB waits while it is written.
    let slow = LAST_SAVE_MS.load(Ordering::Relaxed) * 9;
    let gap = gap.max(slow.min(if crate::usermode::is_running() { 240_000 } else { 60_000 }));
    if crate::timer::uptime_ms().saturating_sub(LAST_SAVE_END.load(Ordering::Relaxed)) < gap {
        return false;
    }
    // A save holds about twice the state in memory for a few seconds. While a program
    // runs (a browser can take gigabytes quickly) it waits until there is plenty to spare.
    if crate::usermode::is_running() {
        let need = 2 * LAST_SAVE_BYTES.load(Ordering::Relaxed) + (1536 << 20);
        if (crate::memory::free_bytes() as u64) < need {
            return false;
        }
    }
    crate::thread::spawn("sys:guardar", move || {
        let _ = save_state(setup_done, &prefs_blob);
    })
    .is_ok()
}

/// When the last save ended (uptime ms) and how big it was, to space out the next ones.
static LAST_SAVE_END: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static LAST_SAVE_BYTES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static LAST_SAVE_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// `save_state_inner`'s answer when there was nothing new to write.
const UNCHANGED: &str = "sin cambios";

/// Why the last save failed, until somebody takes it to tell the person.
static SAVE_ERROR: crate::memory::SpinLock<Option<&'static str>> = crate::memory::SpinLock::new(None);

pub fn take_save_error() -> Option<&'static str> {
    SAVE_ERROR.lock().take()
}

pub fn save_state(setup_done: bool, prefs_blob: &[u8]) -> Result<(), &'static str> {
    use core::sync::atomic::Ordering;
    let t0 = crate::timer::uptime_ms();
    while SAVING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        // Another save that never ends must not freeze whoever waits (shutting down).
        if crate::timer::uptime_ms().saturating_sub(t0) > 120_000 {
            crate::serial_println!("[PERSIST] otro guardado no terminó en 2 minutos: no se guarda");
            return Err("Otro guardado no terminó");
        }
        if crate::thread::current_id() == 0 {
            crate::timer::sleep_ms(4);
        } else {
            crate::thread::sleep_ms(4);
        }
    }
    let t1 = crate::timer::uptime_ms();
    let r = save_state_inner(setup_done, prefs_blob);
    let took = crate::timer::uptime_ms() - t1;
    SAVING.store(false, Ordering::Release);
    match r {
        Ok(()) => {
            let j = *JOURNAL.lock();
            LAST_SAVE_END.store(crate::timer::uptime_ms(), Ordering::Relaxed);
            LAST_SAVE_MS.store(took, Ordering::Relaxed);
            crate::serial_println!(
                "[PERSIST] guardado #{}: {} KiB en {} ms, en la copia {} (caben {} MiB)",
                j.seq,
                LAST_SAVE_BYTES.load(Ordering::Relaxed) >> 10,
                took,
                if j.slot == 0 { 'A' } else { 'B' },
                capacity_bytes() >> 20
            );
        }
        Err(UNCHANGED) => {
            DIRTY.store(false, Ordering::Release);
            SAVE_NOW.store(false, Ordering::Release);
            crate::serial_println!("[PERSIST] sin cambios desde el último guardado: no se reescribe");
            return Ok(());
        }
        Err(e) => {
            // Try again in a while (not at once: short of memory, it would fail again).
            RETRY_AT.store(crate::timer::uptime_ms() + 30_000, Ordering::Release);
            *SAVE_ERROR.lock() = Some(e);
            crate::serial_println!("[PERSIST] no se pudo guardar: {}", e)
        }
    }
    r
}

/// What the last successful save wrote. File contents are shared (`Arc`) and every write
/// makes a new one, so comparing pointers tells, for free, whether anything changed.
struct SaveMemo {
    vault_gen: u64,
    setup_done: bool,
    prefs: Vec<u8>,
    entries: Vec<fs::SnapshotEntry>,
    origins: Vec<(String, String)>,
}

static LAST_SAVED: crate::memory::SpinLock<Option<SaveMemo>> = crate::memory::SpinLock::new(None);

/// Remembers a state just loaded from disk as "already saved", so a save with nothing
/// new in it does not rewrite the whole volume.
fn remember_loaded(st: &PersistedState) {
    *LAST_SAVED.lock() = Some(SaveMemo {
        vault_gen: corevault::generation(),
        setup_done: st.setup_done,
        prefs: st.prefs_blob.clone(),
        entries: st.entries.clone(),
        origins: st.trash_origins.clone(),
    });
}

fn same_as_last(setup_done: bool, prefs: &[u8], entries: &[fs::SnapshotEntry], origins: &[(String, String)]) -> bool {
    let memo = LAST_SAVED.lock();
    let Some(m) = memo.as_ref() else { return false };
    m.vault_gen == corevault::generation()
        && m.setup_done == setup_done
        && m.prefs.as_slice() == prefs
        && m.origins.as_slice() == origins
        && m.entries.len() == entries.len()
        && m.entries.iter().zip(entries.iter()).all(|(a, b)| {
            a.0 == b.0 && a.1 == b.1 && (alloc::sync::Arc::ptr_eq(&a.2, &b.2) || a.2 == b.2)
        })
}

/// The saved state as bytes (what [`decode`] reads), handed to `out` piece by piece.
fn write_payload(
    prefs_blob: &[u8],
    entries: &[fs::SnapshotEntry],
    origins: &[(String, String)],
    out: &mut dyn FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    out(&(prefs_blob.len() as u32).to_le_bytes())?;
    out(prefs_blob)?;
    out(&(entries.len() as u32).to_le_bytes())?;
    for (path, is_dir, data) in entries {
        out(&(path.len() as u32).to_le_bytes())?;
        out(path.as_bytes())?;
        out(&[*is_dir as u8])?;
        out(&(data.len() as u32).to_le_bytes())?;
        out(data)?;
    }
    out(&(origins.len() as u32).to_le_bytes())?;
    for (k, v) in origins {
        for t in [k, v] {
            out(&(t.len() as u32).to_le_bytes())?;
            out(t.as_bytes())?;
        }
    }
    Ok(())
}

/// Writes a payload to consecutive sectors with only a few MiB in memory.
struct PartWriter {
    buf: Vec<u8>,
    lba: u64,
    len: usize,
    crc: u32,
    seal: Option<corevault::PartSealer>,
}

impl PartWriter {
    const PART: usize = 4 << 20;

    fn new(lba: u64, seal: Option<corevault::PartSealer>) -> Result<Self, &'static str> {
        let mut buf = Vec::new();
        // Room for the tag and the padding of the last sector.
        if buf.try_reserve_exact(Self::PART + 1024).is_err() {
            return Err("No hay memoria suficiente para guardar tus archivos");
        }
        Ok(Self { buf, lba, len: 0, crc: 0, seal })
    }

    fn put(&mut self, mut b: &[u8]) -> Result<(), &'static str> {
        while !b.is_empty() {
            let n = b.len().min(Self::PART - self.buf.len());
            self.buf.extend_from_slice(&b[..n]);
            b = &b[n..];
            if self.buf.len() == Self::PART {
                if let Some(s) = self.seal.as_mut() {
                    s.part(&mut self.buf);
                }
                self.flush()?;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), &'static str> {
        let n = self.buf.len();
        if n == 0 {
            return Ok(());
        }
        let c = crc32_bytes(&self.buf);
        self.crc = if self.len == 0 { c } else { crc32_combine(self.crc, c, n) };
        self.len += n;
        let sectors = n.div_ceil(512);
        self.buf.resize(sectors * 512, 0);
        disk_write(self.lba, sectors as u32, &self.buf)?;
        self.lba += sectors as u64;
        self.buf.clear();
        Ok(())
    }

    /// Header (if encrypted), CRC and length of all that was written.
    fn finish(mut self) -> Result<(Option<corevault::VaultHeader>, u32, usize), &'static str> {
        let mut header = None;
        if let Some(mut s) = self.seal.take() {
            s.part(&mut self.buf);
            let (tag, h) = s.finish();
            self.buf.extend_from_slice(&tag);
            header = Some(h);
        }
        self.flush()?;
        Ok((header, self.crc, self.len))
    }
}

fn save_state_inner(setup_done: bool, prefs_blob: &[u8]) -> Result<(), &'static str> {
    if !available() {
        return Err("Disco de persistencia no disponible");
    }
    let (mut entries, origins) = fs::snapshot_user_tree();
    entries.retain(worth_saving);
    if same_as_last(setup_done, prefs_blob, &entries, &origins) {
        // Nothing changed since the last save: skip re-encrypting and rewriting it all.
        return Err(UNCHANGED);
    }
    let memo_entries = entries.clone();
    let memo_origins = origins.clone();
    let memo_gen = corevault::generation();
    if let Some(r) = save_changes(setup_done, prefs_blob, &entries, &origins) {
        r?;
        SETUP_DONE.store(setup_done, Ordering::Release);
        DIRTY.store(false, Ordering::Release);
        SAVE_NOW.store(false, Ordering::Release);
        *LAST_SAVED.lock() = Some(SaveMemo { vault_gen: memo_gen, setup_done, prefs: prefs_blob.to_vec(), entries, origins });
        return Ok(());
    }
    // The payload is built in memory and encrypted where it is: keep room for it, plus
    // the tag and the padding to whole sectors, so it is never reallocated.
    let total: usize = entries.iter().map(|e| e.0.len() + e.2.len() + 9).sum::<usize>()
        + origins.iter().map(|(k, v)| k.len() + v.len() + 8).sum::<usize>()
        + prefs_blob.len()
        + 16;
    if total > MAX_PAYLOAD_BYTES {
        return Err("Estado demasiado grande para particion de datos");
    }
    // All of it in memory is the fastest; without room for that (or with a program running
    // that may need it), it goes to the disk by parts.
    let spare = if crate::usermode::is_running() { 1536 << 20 } else { 64 << 20 };
    let mut payload: Vec<u8> = Vec::new();
    // A failed allocation must not end the thread: it would keep the save lock for good.
    let whole = total.saturating_add(spare) <= crate::memory::free_bytes() && payload.try_reserve_exact(total + 1024).is_ok();

    let cur = *JOURNAL.lock();
    let geom = slot_sectors_now();
    let slot = 1 - cur.slot;
    let rec = 1 - cur.rec;
    let seq = cur.seq + 1;
    let check_room = |sectors: usize| {
        if sectors > geom {
            return Err("Sin espacio en particion de persistencia");
        }
        // The new layout may overlap the committed copy of an older one: never write over it.
        if cur.geom != 0 && cur.geom != geom && cur.slot_sectors > 0 {
            let (a0, a1) = (slot_lba(slot, geom), slot_lba(slot, geom) + sectors as u64);
            let (b0, b1) = (slot_lba(cur.slot, cur.geom), slot_lba(cur.slot, cur.geom) + cur.slot_sectors as u64);
            if a0 < b1 && b0 < a1 {
                return Err("La copia nueva pisaría la guardada");
            }
        }
        Ok(())
    };

    // 1) the new state into the free slot (write_sectors flushes the disk cache)
    let (vault_hdr, crc, len) = if whole {
        let _ = write_payload(prefs_blob, &entries, &origins, &mut |b| {
            payload.extend_from_slice(b);
            Ok(())
        });
        let (vault_hdr, mut disk_bytes) = match corevault::seal_payload_owned(seq, slot, setup_done, payload) {
            Ok((hdr, ct)) => (Some(hdr), ct),
            Err(plain) => (None, plain),
        };
        if disk_bytes.len() > MAX_PAYLOAD_BYTES {
            return Err("Estado demasiado grande para particion de datos");
        }
        let sectors = disk_bytes.len().div_ceil(512);
        check_room(sectors)?;
        let crc = crc32_parallel(&disk_bytes);
        let len = disk_bytes.len();
        if disk_bytes.try_reserve_exact((sectors * 512).saturating_sub(disk_bytes.len())).is_err() {
            return Err("No hay memoria suficiente para guardar tus archivos");
        }
        disk_bytes.resize(sectors * 512, 0);
        disk_write(slot_lba(slot, geom), sectors as u32, &disk_bytes)?;
        (vault_hdr, crc, len)
    } else {
        // `total` is a few bytes more than the payload; with room for the tag.
        check_room((total + 16).div_ceil(512))?;
        crate::serial_println!("[PERSIST] poca memoria libre ({} MiB): se guarda por partes", crate::memory::free_bytes() >> 20);
        let mut w = PartWriter::new(slot_lba(slot, geom), corevault::seal_by_parts(seq, slot, setup_done))?;
        write_payload(prefs_blob, &entries, &origins, &mut |b| w.put(b))?;
        w.finish()?
    };
    let sectors = len.div_ceil(512);
    // 2) commit: one sector, after the data is on disk
    let record = build_record(seq, slot, setup_done, len, crc, vault_hdr.as_ref(), 0);
    disk_write(data_first() + rec as u64, 1, &record)?;

    let encrypted_now = vault_hdr.is_some();
    if encrypted_now && cur.was_plaintext {
        // Scrub the previous unencrypted commit record and plaintext slot so no unencrypted copy remains.
        let zero_rec = [0u8; 512];
        let _ = disk_write(data_first() + cur.rec as u64, 1, &zero_rec);
        zero_sectors(slot_lba(cur.slot, cur.geom.max(1)), cur.slot_sectors.max(1));
        // And the changes that were at its end.
        if let Some((first, size)) = areas(cur.geom, cur.slot_sectors).filter(|_| cur.slot_sectors * 512 >= BIG) {
            zero_sectors(slot_lba(cur.slot, cur.geom) + first as u64, 2 * size + 2);
        }
    } else if !encrypted_now && !cur.was_plaintext && cur.seq > 0 {
        let zero_rec = [0u8; 512];
        let _ = disk_write(data_first() + cur.rec as u64, 1, &zero_rec);
    }

    *JOURNAL.lock() = Journal {
        seq,
        slot,
        rec,
        was_plaintext: !encrypted_now,
        slot_sectors: sectors,
        geom,
    };
    LAST_SAVE_BYTES.store(len as u64, Ordering::Relaxed);
    remember_base(record, &memo_entries, 0);
    // The keys may have changed while it was written.
    if let Some(b) = BASE.lock().as_mut() {
        b.vault_gen = memo_gen;
    }
    SETUP_DONE.store(setup_done, Ordering::Release);
    DIRTY.store(false, Ordering::Release);
    SAVE_NOW.store(false, Ordering::Release);
    *LAST_SAVED.lock() = Some(SaveMemo {
        vault_gen: memo_gen,
        setup_done,
        prefs: prefs_blob.to_vec(),
        entries: memo_entries,
        origins: memo_origins,
    });
    Ok(())
}

/// Test builds (ORBYT_SAVE_TEST=1, 2: encrypted): saves again and again across restarts, some of
/// them cut halfway, and checks every file. `st`: what was loaded.
pub fn selftest(st: Option<&PersistedState>) {
    const DIR: &str = "/Users/orbyt/Documents/prueba";
    const FILES: u64 = 90;
    let Some(mode) = option_env!("ORBYT_SAVE_TEST") else { return };
    crate::guard::passed();
    let fill = |i: u64, k: u64| -> Vec<u8> {
        let n = (1 << 20) + (i * 977 + k * 131) as usize % 5000;
        (0..n).map(|b| (b as u64 * 31 + i * 7 + k * 13 + (b as u64 >> 9) * k) as u8).collect()
    };
    // After save k: file i has the content of the last round that touched it, and every round
    // leaves a file that the next one takes away.
    let touched = |k: u64| [k * 7 % FILES, (k * 13 + 1) % FILES, (k * 29 + 2) % FILES];
    let last = |i: u64, k: u64| (1..=k).rev().find(|r| touched(*r).contains(&i)).unwrap_or(0);
    let number = |p: &str| fs::read_file(p).ok().and_then(|b| Some(u64::from_le_bytes(b.try_into().ok()?)));
    let path = |i: u64| alloc::format!("{DIR}/f{i}");
    let mut k = number("/Users/orbyt/Documents/prueba/k").unwrap_or(0);
    let boot = number("/Users/orbyt/Documents/prueba/boot").unwrap_or(0);
    let check = |k: u64| -> usize {
        (0..FILES).filter(|&i| fs::read_file(&path(i)).ok() != Some(fill(i, last(i, k)))).count()
            + (0..=k + 1).filter(|&r| fs::exists(&alloc::format!("{DIR}/ronda{r}/a")) != (r == k && k > 0)).count()
    };
    if st.is_none() {
        if mode == "2" {
            let _ = corevault::enable("prueba", "a", "b");
        }
        let _ = fs::mkdir(DIR);
        for i in 0..FILES {
            let _ = fs::write_file(&path(i), &fill(i, 0));
        }
        let _ = fs::write_file("/Users/orbyt/Documents/prueba/k", &0u64.to_le_bytes());
    } else {
        // The start before told what had to be here.
        let want = RECORD_TEST_AT;
        let mut b = [0u8; 512];
        let _ = disk_read(want, 1, &mut b);
        let want = u64::from_le_bytes(b[..8].try_into().unwrap());
        crate::serial_println!("[GUARDATEST] arranque {}: ronda {} (se espera {}), {} archivos mal{}", boot, k, want, check(k), if k == want && check(k) == 0 { " BIEN" } else { " MAL" });
    }
    if boot >= 7 {
        crate::serial_println!("[GUARDATEST] fin");
        return;
    }
    let _ = fs::write_file("/Users/orbyt/Documents/prueba/boot", &(boot + 1).to_le_bytes());
    let mut before = k;
    for _ in 0..(if boot == 4 { 12 } else { 3 }) {
        before = k;
        k += 1;
        for i in touched(k) {
            let _ = fs::write_file(&path(i), &fill(i, k));
        }
        let _ = fs::remove(&alloc::format!("{DIR}/ronda{}", k - 1));
        let _ = fs::mkdir(&alloc::format!("{DIR}/ronda{k}"));
        let _ = fs::write_file(&alloc::format!("{DIR}/ronda{k}/a"), &k.to_le_bytes());
        let _ = fs::write_file("/Users/orbyt/Documents/prueba/k", &k.to_le_bytes());
        let r = save_state(true, b"");
        if r.is_err() {
            crate::serial_println!("[GUARDATEST] MAL: {:?}", r);
        }
    }
    let mut want = k;
    if boot % 2 == 1 {
        // As if the power had gone while the newest was being written.
        let mut b = [0u8; 512];
        let j = *JOURNAL.lock();
        let _ = disk_read(data_first() + j.rec as u64, 1, &mut b);
        if let Some(r) = parse_record(&b) {
            let _ = disk_write(slot_lba(r.slot, r.geom) + r.at as u64 + r.len as u64 / 1024, 1, &[0x5A; 512]);
            want = before;
            crate::serial_println!("[GUARDATEST] corte simulado en #{} ({})", r.seq, if r.at > 0 { "cambios" } else { "completa" });
        }
    }
    let mut b = [0u8; 512];
    b[..8].copy_from_slice(&want.to_le_bytes());
    let _ = disk_write(RECORD_TEST_AT, 1, &b);
    crate::power::reboot();
}

/// A free sector before the first partition.
const RECORD_TEST_AT: u64 = 1500;

/// Erases the persisted state header & metadata on disk so the next boot starts fresh.
pub fn wipe_state() -> Result<(), &'static str> {
    corevault::disable();
    *BASE.lock() = None;
    SETUP_DONE.store(false, Ordering::Release);
    DIRTY.store(false, Ordering::Release);
    if !available() {
        return Err("Disco de persistencia no disponible");
    }
    // Both commit records (and an old-format header) go; the data slots become unreachable.
    let zeros = [0u8; 2048];
    disk_write(data_first(), 4, &zeros)?;
    *JOURNAL.lock() = Journal {
        seq: 0,
        slot: 1,
        rec: 1,
        was_plaintext: false,
        slot_sectors: 0,
        geom: 0,
    };
    crate::serial_println!("[PERSIST] Wiped saved state (factory reset)");
    Ok(())
}
