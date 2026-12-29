//! Installs OrbytOS on the PC's own disk, from the installer stick (tools/make_usb_image.py
//! --installer). The window is in `orbyt-ui/src/installer.rs`.
//!
//! The stick has a file (INSTALARORB) in its boot partition that asks for this instead of the
//! normal start. The boot partition is copied as it is, without that file; the partition table is
//! new, with GUIDs of its own, so that the disk and the stick can be told apart (see `persist`).
//! It is written last: until then the disk has no partitions, and nothing half installed starts.
//!
//! The only disks that can be written are the internal ones, after the user has chosen one.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::memory::SpinLock;
use crate::persist::{self, DISK_NVME, DISK_SATA, DISK_USB};
use crate::{ahci, ide, nvme, sdhci, serial_println};

const MARK: &[u8; 11] = b"INSTALARORB";
/// Disks from "8 GB" on.
const MIN_SECTORS: u64 = 14_000_000;
const BACKUP_SECTORS: u64 = 2_097_152;
/// The store counts the sectors of each of its two halves in 32 bits.
const MAX_DATA_SECTORS: u64 = 2 * 0xFFFF_0000;
/// Sectors moved each time.
const STEP: u64 = 2048;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Content {
    Empty,
    OrbytOs,
    Windows,
    Linux,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Problem {
    TooSmall,
    /// Its sectors are not of 512 bytes.
    Sectors,
}

#[derive(Clone, Copy)]
enum Place {
    Sata((usize, u8)),
    Ide(ide::Drive),
    Emmc(u64),
    Nvme(nvme::Place),
}

#[derive(Clone)]
pub struct Disk {
    pub name: String,
    pub bus: &'static str,
    pub sectors: u64,
    pub content: Content,
    pub problem: Option<Problem>,
    place: Place,
}

/// Whether this system was started from the installer stick.
pub fn requested() -> bool {
    !cfg!(target_arch = "wasm32") && persist::boot_file_exists(MARK)
}

/// Why it cannot install, if it cannot.
pub fn ready() -> Result<(), &'static str> {
    if persist::disk() == DISK_USB { Ok(()) } else { Err("El instalador solo funciona desde una memoria USB") }
}

fn content(kind: u8) -> Content {
    // Type GUIDs: Windows' reserved and recovery partitions, and Linux's file systems.
    const WINDOWS: [[u8; 4]; 2] = [[0x16, 0xE3, 0xC9, 0xE3], [0xA4, 0xBB, 0x94, 0xDE]];
    const LINUX: [u8; 4] = [0xAF, 0x3D, 0xC6, 0x0F];
    if let Some(parts) = persist::read_gpt(kind) {
        return if parts.iter().any(|p| p.1 == persist::DATA_PART_GUID) {
            Content::OrbytOs
        } else if parts.iter().any(|p| WINDOWS.iter().any(|w| p.0[..4] == *w)) {
            Content::Windows
        } else if parts.iter().any(|p| p.0[..4] == LINUX) {
            Content::Linux
        } else if parts.is_empty() {
            Content::Empty
        } else {
            Content::Other
        };
    }
    let mut b = [0u8; 512];
    if persist::raw_read(kind, 0, 1, &mut b).is_err() || b[510..] != [0x55, 0xAA] {
        return Content::Empty;
    }
    let types: Vec<u8> = (0..4).map(|i| b[446 + 16 * i + 4]).filter(|&t| t != 0).collect();
    if types.contains(&7) {
        Content::Windows
    } else if types.contains(&0x83) {
        Content::Linux
    } else if types.is_empty() {
        Content::Empty
    } else {
        Content::Other
    }
}

fn describe(name: String, bus: &'static str, sectors: u64, sector_size: u32, place: Place) -> Disk {
    let problem = if sector_size != 512 {
        Some(Problem::Sectors)
    } else if sectors < MIN_SECTORS {
        Some(Problem::TooSmall)
    } else {
        None
    };
    let kind = if matches!(place, Place::Nvme(_)) { DISK_NVME } else { DISK_SATA };
    let content = if sector_size == 512 { content(kind) } else { Content::Other };
    let sectors = sectors * (sector_size / 512) as u64;
    serial_println!("[INSTALL] {} «{}», {} MiB: {:?} {:?}", bus, name, sectors / 2048, content, problem);
    Disk { name: if name.is_empty() { String::from(bus) } else { name }, bus, sectors, content, problem, place }
}

/// The internal disks. Only reads them.
pub fn disks() -> Vec<Disk> {
    let mut out = Vec::new();
    if ready().is_err() {
        return out;
    }
    crate::boot_tasks::wait(crate::boot_tasks::NVME);
    for p in nvme::places() {
        if nvme::start(&p) {
            if let Some(i) = nvme::info() {
                out.push(describe(i.model, "NVMe", i.sectors, i.sector_size, Place::Nvme(p)));
            }
        }
    }
    for p in ahci::sata_ports() {
        if let Some((name, sectors, size)) = ahci::select_sata(p) {
            out.push(describe(name, "SATA", sectors, size, Place::Sata(p)));
        }
        ahci::release_sata(p);
    }
    for d in ide::find() {
        ahci::select_ide(d);
        let name = String::from(String::from_utf8_lossy(&d.model).trim());
        out.push(describe(name, "IDE", d.sectors, 512, Place::Ide(d)));
    }
    for (base, sectors) in sdhci::soldered() {
        if ahci::select_emmc(base).is_ok() {
            out.push(describe(String::from("eMMC"), "eMMC", sectors, 512, Place::Emmc(base)));
        }
    }
    out
}

/// Thousandths of the installation done.
static PROGRESS: AtomicU32 = AtomicU32::new(0);
static RESULT: SpinLock<Option<Result<(), String>>> = SpinLock::new(None);
/// Where the boot partition of the installed system is, for the firmware's list.
static INSTALLED: SpinLock<Option<([u8; 16], u64, u64)>> = SpinLock::new(None);

pub fn progress() -> u32 {
    PROGRESS.load(Ordering::Relaxed)
}

pub fn result() -> Option<Result<(), String>> {
    RESULT.lock().clone()
}

/// Erases `disk` and installs OrbytOS on it, on a thread of its own.
pub fn start(disk: &Disk) {
    *RESULT.lock() = None;
    PROGRESS.store(0, Ordering::Relaxed);
    let disk = disk.clone();
    let started = crate::thread::spawn("instalador", move || {
        let r = run(&disk).map_err(String::from);
        match &r {
            Ok(()) => serial_println!("[INSTALL] OrbytOS instalado en {} «{}»", disk.bus, disk.name),
            Err(e) => serial_println!("[INSTALL] Ha fallado: {}", e),
        }
        *RESULT.lock() = Some(r);
    });
    if let Err(e) = started {
        *RESULT.lock() = Some(Err(String::from(e)));
    }
}

/// Makes sure the chosen disk is the one in use, and that it still is the same one.
fn select(d: &Disk) -> Result<u8, &'static str> {
    let changed = "el disco ha cambiado: vuelve a empezar";
    match d.place {
        Place::Sata(p) => {
            let (_, sectors, size) = ahci::select_sata(p).ok_or("el disco no responde")?;
            if sectors != d.sectors || size != 512 {
                return Err(changed);
            }
        }
        Place::Ide(i) => ahci::select_ide(i),
        Place::Emmc(b) => ahci::select_emmc(b)?,
        Place::Nvme(p) => {
            if !nvme::start(&p) {
                return Err("el disco no responde");
            }
            if !nvme::info().is_some_and(|i| i.sectors == d.sectors && i.sector_size == 512) {
                return Err(changed);
            }
        }
    }
    Ok(if matches!(d.place, Place::Nvme(_)) { DISK_NVME } else { DISK_SATA })
}

/// Writes and reads back.
fn put(kind: u8, lba: u64, data: &[u8]) -> Result<(), &'static str> {
    let n = (data.len() / 512) as u32;
    let mut back = vec![0u8; data.len()];
    for _ in 0..2 {
        if persist::raw_write(kind, lba, n, data).is_ok() && persist::raw_read(kind, lba, n, &mut back).is_ok() && back == data {
            return Ok(());
        }
    }
    Err("el disco no guarda bien los datos: puede estar estropeado")
}

fn wipe(kind: u8, first: u64, sectors: u64) -> Result<(), &'static str> {
    let zeros = vec![0u8; (STEP * 512) as usize];
    let mut at = first;
    while at < first + sectors {
        let n = (first + sectors - at).min(STEP);
        put(kind, at, &zeros[..n as usize * 512])?;
        at += n;
    }
    Ok(())
}

fn new_guid() -> [u8; 16] {
    let mut g = [0u8; 16];
    crate::random::fill(&mut g);
    g[7] = g[7] & 0x0F | 0x40;
    g[8] = g[8] & 0x3F | 0x80;
    g
}

fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as u64
}

fn run(disk: &Disk) -> Result<(), &'static str> {
    ready()?;
    if disk.problem.is_some() {
        return Err("este disco no sirve");
    }
    let total = disk.sectors;
    let (esp_first, esp_last) = persist::esp();

    // What the stick's boot partition uses, up to its last cluster in use.
    let mut bpb = vec![0u8; 512];
    persist::raw_read(DISK_USB, esp_first, 1, &mut bpb)?;
    let le16 = |o: usize| u16::from_le_bytes([bpb[o], bpb[o + 1]]) as u64;
    let (spc, reserved, fats, fat_len, root) = (bpb[13] as u64, le16(14), bpb[16] as u64, le32(&bpb, 36), le32(&bpb, 44));
    if &bpb[82..90] != b"FAT32   " || spc == 0 || root < 2 || fat_len == 0 || fat_len > 32 * 1024 {
        return Err("la memoria USB está dañada: vuelve a grabarla");
    }
    let mut fat = vec![0u8; fat_len as usize * 512];
    persist::raw_read(DISK_USB, esp_first + reserved, fat_len as u32, &mut fat)?;
    let data = reserved + fats * fat_len;
    let last = (2..fat_len * 128).rev().find(|&c| le32(&fat, c as usize * 4) != 0).unwrap_or(root);
    let used = data + (last - 1) * spc;
    let root = data + (root - 2) * spc;
    if used > esp_last + 1 - esp_first {
        return Err("la memoria USB está dañada: vuelve a grabarla");
    }

    // The partitions: boot, data, and the backups at the end.
    let backup = (total - 33 - BACKUP_SECTORS) & !2047;
    let data_first = esp_last + 1;
    let data_last = (backup - 1).min(data_first + MAX_DATA_SECTORS - 1);
    let backup_last = backup + BACKUP_SECTORS - 1;

    let kind = select(disk)?;
    serial_println!("[INSTALL] Instalando en {} «{}», {} MiB", disk.bus, disk.name, total / 2048);
    // From here on, what the disk had is lost.
    wipe(kind, 0, esp_first)?;
    wipe(kind, total - 33, 33)?;

    let mut at = 0;
    while at < used {
        let n = (used - at).min(STEP);
        let mut b = vec![0u8; n as usize * 512];
        persist::raw_read(DISK_USB, esp_first + at, n as u32, &mut b)?;
        for s in at.max(root)..(at + n).min(root + spc) {
            let o = (s - at) as usize * 512;
            // Empty file: it has no clusters to free.
            if let Some(e) = b[o..o + 512].chunks_mut(32).find(|e| &e[..11] == MARK) {
                e[0] = 0xE5;
            }
        }
        put(kind, esp_first + at, &b)?;
        at += n;
        PROGRESS.store((at * 950 / used) as u32, Ordering::Relaxed);
    }

    // Nothing left of an OrbytOS that was here before: saved state, AI models (the end of the data
    // partition, and before the first model) and backups.
    wipe(kind, data_first, STEP)?;
    wipe(kind, data_last + 1 - STEP, STEP)?;
    wipe(kind, backup, crate::backupvol::DIR_SECTORS)?;
    PROGRESS.store(970, Ordering::Relaxed);

    // Start-up code for PCs without UEFI, and the partition table.
    let mut boot = vec![0u8; (esp_first - 34) as usize * 512];
    persist::raw_read(DISK_USB, 34, (esp_first - 34) as u32, &mut boot)?;
    put(kind, 34, &boot)?;
    let esp_guid = new_guid();
    let basic = [0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7];
    let mut entries = vec![0u8; 32 * 512];
    for (e, (ty, guid, first, last, name)) in entries.chunks_mut(128).zip([
        (persist::ESP_TYPE, esp_guid, esp_first, esp_last, "ORBYTOS ESP"),
        (basic, persist::DATA_PART_GUID, data_first, data_last, "ORBYTOS DATA"),
        (basic, crate::backupvol::BACKUP_PART_GUID, backup, backup_last, "ORBYTOS BACKUP"),
    ]) {
        e[..16].copy_from_slice(&ty);
        e[16..32].copy_from_slice(&guid);
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&last.to_le_bytes());
        for (i, c) in name.bytes().enumerate() {
            e[56 + 2 * i] = c;
        }
    }
    let disk_guid = new_guid();
    let header = |here: u64, other: u64, entries_at: u64| {
        let mut h = vec![0u8; 512];
        h[..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&here.to_le_bytes());
        h[32..40].copy_from_slice(&other.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(total - 34).to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&entries_at.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&persist::crc32_bytes(&entries).to_le_bytes());
        let c = persist::crc32_bytes(&h[..92]);
        h[16..20].copy_from_slice(&c.to_le_bytes());
        h
    };
    put(kind, total - 33, &entries)?;
    put(kind, total - 1, &header(total - 1, 1, total - 33))?;
    put(kind, 2, &entries)?;
    put(kind, 1, &header(1, total - 1, 2))?;
    let mut mbr = vec![0u8; 512];
    persist::raw_read(DISK_USB, 0, 1, &mut mbr)?;
    mbr[440..510].fill(0);
    // Some BIOSes only start disks with an "active" partition, and some UEFI ones turn down the
    // whole disk if the mark is on the GPT entry: an empty entry carries it.
    mbr[446..458].copy_from_slice(&[0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0]);
    mbr[458..462].copy_from_slice(&((total - 1).min(u32::MAX as u64) as u32).to_le_bytes());
    mbr[462..478].copy_from_slice(&[0x80, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
    put(kind, 0, &mbr)?;

    if !persist::orbyt_layout(kind).is_some_and(|l| l.esp_guid == esp_guid && l.data == (data_first, data_last)) {
        return Err("la tabla de particiones no se ha guardado bien");
    }
    *INSTALLED.lock() = Some((esp_guid, esp_first, esp_last + 1 - esp_first));
    PROGRESS.store(1000, Ordering::Relaxed);
    Ok(())
}

/// Restarts. After an installation, first puts OrbytOS in the firmware's list of systems: most
/// PCs find it by themselves, but some only start what is on that list.
pub fn restart() -> ! {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((guid, first, sectors)) = *INSTALLED.lock() {
        match crate::efi_vars::add_boot_entry(guid, first, sectors) {
            Ok(n) => serial_println!("[INSTALL] Arranque del PC: Boot{:04X} = OrbytOS", n),
            Err(e) => serial_println!("[INSTALL] Sin entrada en el arranque del PC: {}", e),
        }
    }
    crate::power::reboot()
}

/// "512 GB", as disks are sold.
pub fn size_text(sectors: u64) -> String {
    let gb = (sectors * 512 + 500_000_000) / 1_000_000_000;
    if gb >= 1000 { format!("{}.{} TB", gb / 1000, gb % 1000 / 100) } else { format!("{} GB", gb) }
}
