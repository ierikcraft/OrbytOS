//! Bare-metal AHCI SATA polling driver for raw disk persistence.

use alloc::alloc::{alloc_zeroed, Layout};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, fence};

use crate::memory::YieldMutex;
use crate::pci;

const AHCI_CAP: usize = 0x00;
/// CAP.S64A: the HBA can DMA to/from physical addresses above 4 GiB.
const CAP_S64A: u32 = 1 << 31;
const AHCI_GHC: usize = 0x04;
const AHCI_PI: usize = 0x0C;

const PORT_CLB: usize = 0x00;
const PORT_CLBU: usize = 0x04;
const PORT_FB: usize = 0x08;
const PORT_FBU: usize = 0x0C;
const PORT_IS: usize = 0x10;
const PORT_CMD: usize = 0x18;
const PORT_TFD: usize = 0x20;
const PORT_SIG: usize = 0x24;
const PORT_SSTS: usize = 0x28;
const PORT_SERR: usize = 0x30;
const PORT_CI: usize = 0x38;

const PORT_CMD_ST: u32 = 1 << 0;
const PORT_CMD_FRE: u32 = 1 << 4;
const PORT_CMD_FR: u32 = 1 << 14;
const PORT_CMD_CR: u32 = 1 << 15;

const SATA_SIG_ATA: u32 = 0x0000_0101;
const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;
const ATA_CMD_IDENTIFY: u8 = 0xEC;

const BOUNCE_SECTORS: usize = 128; // 64 KiB
const BOUNCE_BYTES: usize = BOUNCE_SECTORS * 512;
/// Transfers bigger than the bounce buffer go straight to or from the caller's memory (it is
/// physically contiguous: memory is identity mapped), this many sectors per command.
const DIRECT_SECTORS: usize = 2048; // 1 MiB

#[repr(C)]
struct HbaCmdHeader {
    flags: u16,
    prdtl: u16,
    prdbc: u32,
    ctba: u32,
    ctbau: u32,
    rsv: [u32; 4],
}

#[repr(C)]
struct HbaPrdtEntry {
    dba: u32,
    dbau: u32,
    rsv: u32,
    dbc: u32,
}

struct AhciController {
    port_base: usize,
    _port_num: u8,
    cmd_list: *mut HbaCmdHeader,
    cmd_table: *mut u8,
    bounce: *mut u8,
    dma64: bool,
}

impl AhciController {
    /// Whether the controller can reach this memory by itself.
    fn reaches(&self, p: *const u8, bytes: usize) -> bool {
        p as usize % 2 == 0 && (self.dma64 || p as u64 + bytes as u64 <= 0x1_0000_0000)
    }
}

unsafe impl Send for AhciController {}

/// Interrupts stay on while a command runs: writing hundreds of MiB, or emptying the disk's
/// cache, takes seconds.
static AHCI: YieldMutex<Option<AhciController>> = YieldMutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);

#[inline(always)]
unsafe fn mmio_read32(addr: usize) -> u32 {
    read_volatile(addr as *const u32)
}

#[inline(always)]
unsafe fn mmio_write32(addr: usize, val: u32) {
    write_volatile(addr as *mut u32, val);
}

unsafe fn alloc_dma_zeroed(size: usize, align: usize, dma64: bool) -> Option<*mut u8> {
    let layout = Layout::from_size_align(size, align).ok()?;
    let ptr = alloc_zeroed(layout);
    if ptr.is_null() {
        crate::serial_println!("[AHCI][ERR] sin memoria para buffers DMA ({} B)", size);
        return None;
    }
    let end = (ptr as u64) + size as u64;
    if !dma64 && end > 0x1_0000_0000 {
        crate::serial_println!(
            "[AHCI][ERR] buffer DMA en {:#x} por encima de 4 GiB y el controlador solo admite 32 bits",
            ptr as u64
        );
        return None;
    }
    Some(ptr)
}

#[inline]
fn lo32(p: *const u8) -> u32 {
    (p as u64) as u32
}

#[inline]
fn hi32(p: *const u8) -> u32 {
    ((p as u64) >> 32) as u32
}

unsafe fn stop_port(port_base: usize) {
    let mut cmd = mmio_read32(port_base + PORT_CMD);
    cmd &= !PORT_CMD_ST;
    mmio_write32(port_base + PORT_CMD, cmd);
    for _ in 0..500_000 {
        if (mmio_read32(port_base + PORT_CMD) & PORT_CMD_CR) == 0 {
            break;
        }
        core::hint::spin_loop();
    }

    let mut cmd = mmio_read32(port_base + PORT_CMD);
    cmd &= !PORT_CMD_FRE;
    mmio_write32(port_base + PORT_CMD, cmd);
    for _ in 0..500_000 {
        if (mmio_read32(port_base + PORT_CMD) & PORT_CMD_FR) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

unsafe fn start_port(port_base: usize) {
    for _ in 0..500_000 {
        if (mmio_read32(port_base + PORT_CMD) & PORT_CMD_CR) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let cmd = mmio_read32(port_base + PORT_CMD);
    mmio_write32(port_base + PORT_CMD, cmd | PORT_CMD_FRE | PORT_CMD_ST);
}

/// Internal disks that are not NVMe: SATA (AHCI), else IDE. The one with OrbytOS if any has it.
pub fn init() -> bool {
    let sata = find_sata();
    if let Some((abar, port)) = sata {
        crate::serial_println!("[OK] AHCI SATA disk ready (ABAR 0x{:x}, port {})", abar, port);
        if crate::persist::on_sata() {
            return true;
        }
    }
    IDE.store(true, Ordering::Release);
    let ide = crate::ide::init(sata.is_none(), crate::persist::on_sata);
    IDE.store(ide, Ordering::Release);
    if ide && crate::persist::on_sata() {
        return true;
    }
    // Last, the memories soldered to the board of small laptops and tablets.
    IDE.store(false, Ordering::Release);
    EMMC.store(true, Ordering::Release);
    let emmc = crate::sdhci::init(sata.is_none() && !ide, crate::persist::on_sata);
    EMMC.store(emmc, Ordering::Release);
    IDE.store(ide && !emmc, Ordering::Release);
    ide || emmc || sata.is_some()
}

/// The disk in use is an IDE one.
static IDE: AtomicBool = AtomicBool::new(false);
/// The disk in use is an eMMC memory.
static EMMC: AtomicBool = AtomicBool::new(false);

/// Every SATA disk: (registers of its controller, port).
pub(crate) fn sata_ports() -> alloc::vec::Vec<(usize, u8)> {
    let mut disks: alloc::vec::Vec<(usize, u8)> = alloc::vec::Vec::new();
    for dev in pci::devices().iter().filter(|d| {
        // Intel and AMD boards in RAID mode keep the same registers.
        let raid = d.subclass == 0x04
            && ((d.vendor_id == 0x8086 && !crate::vmd::is_vmd(d))
                || (d.vendor_id == 0x1022 && matches!(d.device_id, 0x43BD | 0x7905 | 0x7916 | 0x7917))
                || (d.vendor_id == 0x1002 && matches!(d.device_id, 0x4392 | 0x4393)));
        d.class_code == 0x01 && (d.subclass == 0x06 || raid)
    }) {
        if let Some(abar) = pci::open(dev, 5, 0x1100) {
            disks.extend(ports(abar as usize).into_iter().map(|p| (abar as usize, p)));
        }
    }
    disks
}

/// Reads who the disk in use is: (model, sectors, bytes per sector).
fn identify() -> Option<(alloc::string::String, u64, u32)> {
    let guard = AHCI.lock();
    let ctrl = guard.as_ref()?;
    let w = unsafe {
        exec_ata(ctrl, ATA_CMD_IDENTIFY, 0, 1, false, ctrl.bounce).ok()?;
        core::slice::from_raw_parts(ctrl.bounce as *const u16, 256)
    };
    let model: alloc::vec::Vec<u8> = w[27..47].iter().flat_map(|x| x.to_be_bytes()).collect();
    let lba48 = w[83] & 1 << 10 != 0;
    let sectors = if lba48 { w[100] as u64 | (w[101] as u64) << 16 | (w[102] as u64) << 32 } else { 0 };
    // Bit 14 set and 15 clear: the word is valid.
    let size = if w[106] & 0xD000 == 0x5000 { (w[117] as u32 | (w[118] as u32) << 16) * 2 } else { 512 };
    Some((alloc::string::String::from_utf8_lossy(&model).trim().into(), sectors, size))
}

/// Uses this disk from now on, and says who it is.
pub(crate) fn select_sata((abar, port): (usize, u8)) -> Option<(alloc::string::String, u64, u32)> {
    IDE.store(false, Ordering::Release);
    EMMC.store(false, Ordering::Release);
    open_port(abar, port)?;
    identify()
}

pub(crate) fn release_sata((abar, port): (usize, u8)) {
    close_port(abar, port);
}

pub(crate) fn select_ide(d: crate::ide::Drive) {
    crate::ide::select(d);
    EMMC.store(false, Ordering::Release);
    IDE.store(true, Ordering::Release);
}

pub(crate) fn select_emmc(base: u64) -> Result<(), &'static str> {
    crate::sdhci::select(base)?;
    IDE.store(false, Ordering::Release);
    EMMC.store(true, Ordering::Release);
    Ok(())
}

/// The disk that holds OrbytOS, else the first.
fn find_sata() -> Option<(usize, u8)> {
    let disks = sata_ports();
    let first = *disks.first()?;
    if disks.len() > 1 {
        for &(abar, p) in &disks {
            if open_port(abar, p).is_some() && crate::persist::on_sata() {
                return Some((abar, p));
            }
            close_port(abar, p);
        }
    }
    open_port(first.0, first.1)
}

/// Stops a port's DMA, so that its buffers are no longer in use.
fn close_port(abar: usize, p: u8) {
    READY.store(false, Ordering::Release);
    *AHCI.lock() = None;
    unsafe { stop_port(abar + 0x100 + p as usize * 0x80) };
}

/// Ports of a controller with a disk on them.
fn ports(abar: usize) -> alloc::vec::Vec<u8> {
    unsafe {
        let ghc = mmio_read32(abar + AHCI_GHC);
        mmio_write32(abar + AHCI_GHC, ghc | (1 << 31));
        fence(Ordering::SeqCst);

        let pi = mmio_read32(abar + AHCI_PI);
        let mut found = alloc::vec::Vec::new();
        for p in 0..32u8 {
            if (pi & (1 << p)) == 0 {
                continue;
            }
            let port_base = abar + 0x100 + (p as usize) * 0x80;
            let ssts = mmio_read32(port_base + PORT_SSTS);
            let det = ssts & 0x0F;
            let ipm = (ssts >> 8) & 0x0F;
            if det == 3 && ipm == 1 {
                let sig = mmio_read32(port_base + PORT_SIG);
                if sig == SATA_SIG_ATA {
                    found.push(p);
                }
            }
        }
        found
    }
}

fn open_port(abar: usize, port_num: u8) -> Option<(usize, u8)> {
    unsafe {
        let port_base = abar + 0x100 + port_num as usize * 0x80;
        stop_port(port_base);

        let dma64 = (mmio_read32(abar + AHCI_CAP) & CAP_S64A) != 0;
        let cmd_list = alloc_dma_zeroed(1024, 1024, dma64)? as *mut HbaCmdHeader;
        let fis_buf = alloc_dma_zeroed(256, 256, dma64)?;
        let cmd_table = alloc_dma_zeroed(256, 128, dma64)?;
        let bounce = alloc_dma_zeroed(BOUNCE_BYTES, 4096, dma64)?;

        mmio_write32(port_base + PORT_CLB, lo32(cmd_list as *const u8));
        mmio_write32(port_base + PORT_CLBU, hi32(cmd_list as *const u8));
        mmio_write32(port_base + PORT_FB, lo32(fis_buf));
        mmio_write32(port_base + PORT_FBU, hi32(fis_buf));

        core::ptr::write_bytes(cmd_list, 0, 1);
        (*cmd_list).ctba = lo32(cmd_table);
        (*cmd_list).ctbau = hi32(cmd_table);

        mmio_write32(port_base + PORT_SERR, 0xFFFF_FFFF);
        mmio_write32(port_base + PORT_IS, 0xFFFF_FFFF);
        start_port(port_base);

        *AHCI.lock() = Some(AhciController {
            port_base,
            _port_num: port_num,
            cmd_list,
            cmd_table,
            bounce,
            dma64,
        });
        READY.store(true, Ordering::Release);
        Some((abar, port_num))
    }
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire) || is_ide() || is_emmc()
}

pub fn is_emmc() -> bool {
    EMMC.load(Ordering::Acquire)
}

/// What the disk in use is connected by.
pub fn kind() -> &'static str {
    if is_emmc() { "eMMC" } else if is_ide() { "IDE" } else { "SATA" }
}

pub fn is_ide() -> bool {
    IDE.load(Ordering::Acquire)
}

unsafe fn exec_ata(
    ctrl: &AhciController,
    cmd: u8,
    lba: u64,
    sectors: u16,
    write: bool,
    buf: *const u8,
) -> Result<(), &'static str> {
    for _ in 0..1_000_000 {
        let tfd = mmio_read32(ctrl.port_base + PORT_TFD);
        if (tfd & (0x80 | 0x08)) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    if (mmio_read32(ctrl.port_base + PORT_TFD) & (0x80 | 0x08)) != 0 {
        return Err("AHCI controlador ocupado");
    }

    mmio_write32(ctrl.port_base + PORT_IS, 0xFFFF_FFFF);
    core::ptr::write_bytes(ctrl.cmd_table, 0, 256);

    let has_data = sectors > 0;
    let bytes = (sectors as usize) * 512;

    let hdr = &mut *ctrl.cmd_list;
    hdr.flags = 5 | if write { 1 << 6 } else { 0 }; // 5 DWORD H2D FIS
    hdr.prdtl = if has_data { 1 } else { 0 };
    hdr.prdbc = 0;
    hdr.ctba = lo32(ctrl.cmd_table);
    hdr.ctbau = hi32(ctrl.cmd_table);

    if has_data {
        let prdt = &mut *(ctrl.cmd_table.add(0x80) as *mut HbaPrdtEntry);
        prdt.dba = lo32(buf);
        prdt.dbau = hi32(buf);
        prdt.rsv = 0;
        prdt.dbc = (bytes - 1) as u32;
    }

    let fis = core::slice::from_raw_parts_mut(ctrl.cmd_table, 20);
    fis[0] = 0x27; // Host-to-Device Register FIS
    fis[1] = 0x80; // Command bit
    fis[2] = cmd;
    fis[3] = 0;
    fis[4] = (lba & 0xFF) as u8;
    fis[5] = ((lba >> 8) & 0xFF) as u8;
    fis[6] = ((lba >> 16) & 0xFF) as u8;
    fis[7] = 1 << 6; // LBA addressing mode
    fis[8] = ((lba >> 24) & 0xFF) as u8;
    fis[9] = ((lba >> 32) & 0xFF) as u8;
    fis[10] = ((lba >> 40) & 0xFF) as u8;
    fis[11] = 0;
    fis[12] = (sectors & 0xFF) as u8;
    fis[13] = ((sectors >> 8) & 0xFF) as u8;

    fence(Ordering::SeqCst);
    mmio_write32(ctrl.port_base + PORT_CI, 1);

    // A slow command (a flush) must not keep a core busy: after a while, let others use it.
    let may_yield = crate::io::interrupts_enabled() && crate::thread::is_worker_thread();
    for i in 0..4_000_000u32 {
        if may_yield && i > 300 {
            crate::thread::sleep_ms(1);
            if i > 60_000 {
                break;
            }
        }
        let ci = mmio_read32(ctrl.port_base + PORT_CI);
        let is = mmio_read32(ctrl.port_base + PORT_IS);
        if (is & (1 << 30)) != 0 {
            mmio_write32(ctrl.port_base + PORT_IS, 0xFFFF_FFFF);
            return Err("Error de tarea AHCI SATA");
        }
        if (ci & 1) == 0 {
            fence(Ordering::SeqCst);
            let tfd = mmio_read32(ctrl.port_base + PORT_TFD);
            if (tfd & 0x01) != 0 {
                return Err("Error ATA en disco SATA");
            }
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("Timeout AHCI SATA")
}

pub fn read_sectors(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    let expected = (count as usize).checked_mul(512).ok_or("Tamano invalido")?;
    if buf.len() < expected {
        return Err("Buffer de lectura insuficiente");
    }
    if is_ide() {
        return crate::ide::read(lba, &mut buf[..expected]);
    }
    if is_emmc() {
        return crate::sdhci::read(lba, &mut buf[..expected]);
    }
    let mut cur_lba = lba;
    let mut rem = count as usize;
    let mut off = 0usize;
    while rem > 0 {
        // One command at a time, so other threads get their turn at the disk in between.
        let guard = AHCI.lock();
        let ctrl = guard.as_ref().ok_or("AHCI no inicializado")?;
        let chunk;
        unsafe {
            let dst = buf.as_mut_ptr().add(off);
            if rem > BOUNCE_SECTORS && ctrl.reaches(dst, rem.min(DIRECT_SECTORS) * 512) {
                chunk = rem.min(DIRECT_SECTORS);
                exec_ata(ctrl, ATA_CMD_READ_DMA_EXT, cur_lba, chunk as u16, false, dst)?;
            } else {
                chunk = rem.min(BOUNCE_SECTORS);
                exec_ata(ctrl, ATA_CMD_READ_DMA_EXT, cur_lba, chunk as u16, false, ctrl.bounce)?;
                core::ptr::copy_nonoverlapping(ctrl.bounce, dst, chunk * 512);
            }
        }
        cur_lba += chunk as u64;
        rem -= chunk;
        off += chunk * 512;
    }
    Ok(())
}

pub fn write_sectors(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
    let expected = (count as usize).checked_mul(512).ok_or("Tamano invalido")?;
    if data.len() < expected {
        return Err("Datos insuficientes para escribir");
    }
    if is_ide() {
        return crate::ide::write(lba, &data[..expected]);
    }
    if is_emmc() {
        return crate::sdhci::write(lba, &data[..expected]);
    }
    let mut cur_lba = lba;
    let mut rem = count as usize;
    let mut off = 0usize;
    while rem > 0 {
        // One command at a time, so other threads get their turn at the disk in between.
        let guard = AHCI.lock();
        let ctrl = guard.as_ref().ok_or("AHCI no inicializado")?;
        let chunk;
        unsafe {
            let src = data.as_ptr().add(off);
            if rem > BOUNCE_SECTORS && ctrl.reaches(src, rem.min(DIRECT_SECTORS) * 512) {
                chunk = rem.min(DIRECT_SECTORS);
                exec_ata(ctrl, ATA_CMD_WRITE_DMA_EXT, cur_lba, chunk as u16, true, src)?;
            } else {
                chunk = rem.min(BOUNCE_SECTORS);
                core::ptr::copy_nonoverlapping(src, ctrl.bounce, chunk * 512);
                exec_ata(ctrl, ATA_CMD_WRITE_DMA_EXT, cur_lba, chunk as u16, true, ctrl.bounce)?;
            }
        }
        cur_lba += chunk as u64;
        rem -= chunk;
        off += chunk * 512;
    }
    let guard = AHCI.lock();
    let ctrl = guard.as_ref().ok_or("AHCI no inicializado")?;
    unsafe {
        let _ = exec_ata(ctrl, ATA_CMD_FLUSH_CACHE_EXT, 0, 0, false, ctrl.bounce);
    }
    Ok(())
}
