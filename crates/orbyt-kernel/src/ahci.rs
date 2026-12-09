//! Bare-metal AHCI SATA polling driver for raw disk persistence.

use alloc::alloc::{alloc_zeroed, Layout};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, fence};

use crate::memory::SpinLock;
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

const BOUNCE_SECTORS: usize = 128; // 64 KiB
const BOUNCE_BYTES: usize = BOUNCE_SECTORS * 512;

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
}

unsafe impl Send for AhciController {}

static AHCI: SpinLock<Option<AhciController>> = SpinLock::new(None);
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

pub fn init() -> Option<(usize, u8)> {
    let devs = pci::devices();
    let dev = devs
        .into_iter()
        .find(|d| d.class_code == 0x01 && d.subclass == 0x06)?;

    let abar = unsafe {
        let cmd = pci::read_config(dev.bus, dev.slot, dev.func, 0x04);
        pci::write_config(dev.bus, dev.slot, dev.func, 0x04, cmd | 0x06);
        let bar5 = pci::read_config(dev.bus, dev.slot, dev.func, 0x24);
        (bar5 & 0xFFFF_FFF0) as usize
    };
    if abar == 0 {
        return None;
    }

    unsafe {
        let ghc = mmio_read32(abar + AHCI_GHC);
        mmio_write32(abar + AHCI_GHC, ghc | (1 << 31));
        fence(Ordering::SeqCst);

        let pi = mmio_read32(abar + AHCI_PI);
        let mut active_port: Option<(usize, u8)> = None;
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
                    active_port = Some((port_base, p));
                    break;
                }
            }
        }

        let (port_base, port_num) = active_port?;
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
        });
        READY.store(true, Ordering::Release);
        Some((abar, port_num))
    }
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

unsafe fn exec_ata(
    ctrl: &AhciController,
    cmd: u8,
    lba: u64,
    sectors: u16,
    write: bool,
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
        prdt.dba = lo32(ctrl.bounce);
        prdt.dbau = hi32(ctrl.bounce);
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

    for _ in 0..4_000_000 {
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
    let guard = AHCI.lock();
    let ctrl = guard.as_ref().ok_or("AHCI no inicializado")?;

    let mut cur_lba = lba;
    let mut rem = count as usize;
    let mut off = 0usize;
    while rem > 0 {
        let chunk = rem.min(BOUNCE_SECTORS);
        unsafe {
            exec_ata(ctrl, ATA_CMD_READ_DMA_EXT, cur_lba, chunk as u16, false)?;
            core::ptr::copy_nonoverlapping(ctrl.bounce, buf.as_mut_ptr().add(off), chunk * 512);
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
    let guard = AHCI.lock();
    let ctrl = guard.as_ref().ok_or("AHCI no inicializado")?;

    let mut cur_lba = lba;
    let mut rem = count as usize;
    let mut off = 0usize;
    while rem > 0 {
        let chunk = rem.min(BOUNCE_SECTORS);
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr().add(off), ctrl.bounce, chunk * 512);
            exec_ata(ctrl, ATA_CMD_WRITE_DMA_EXT, cur_lba, chunk as u16, true)?;
        }
        cur_lba += chunk as u64;
        rem -= chunk;
        off += chunk * 512;
    }
    unsafe {
        let _ = exec_ata(ctrl, ATA_CMD_FLUSH_CACHE_EXT, 0, 0, false);
    }
    Ok(())
}
