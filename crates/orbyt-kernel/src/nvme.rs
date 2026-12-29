//! NVMe (NVM Express) SSD driver.
//!
//! One admin queue pair and one I/O queue pair, polled (no interrupts). Data moves through
//! a page-aligned bounce buffer described with PRP entries (a PRP list for transfers over
//! two pages). Namespace 1 is used. Physical addresses equal virtual ones (identity map).

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::{pci, timer};

const QUEUE_ENTRIES: u16 = 64;
/// Bounce buffer: the most data one command moves.
const MAX_XFER: usize = 128 * 1024;
const PAGE: usize = 4096;

#[derive(Clone, Debug)]
pub struct NvmeInfo {
    pub model: String,
    pub serial: String,
    pub firmware: String,
    /// Namespace size in logical blocks.
    pub sectors: u64,
    pub sector_size: u32,
    pub pci: (u8, u8, u8),
}

struct Queue {
    sq: *mut [u32; 16],
    cq: *mut [u32; 4],
    sq_tail: u16,
    cq_head: u16,
    phase: u32,
    sq_doorbell: u64,
    cq_doorbell: u64,
}

struct Ctrl {
    mmio: u64,
    admin: Queue,
    io: Queue,
    next_cid: u16,
    buf: *mut u8,
    prp_list: *mut u64,
    max_xfer: usize,
    info: NvmeInfo,
}

static mut CTRL: Option<Ctrl> = None;
static BUSY: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);

fn rd32(base: u64, off: u64) -> u32 {
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}
fn wr32(base: u64, off: u64, v: u32) {
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) }
}
fn rd64(base: u64, off: u64) -> u64 {
    rd32(base, off) as u64 | ((rd32(base, off + 4) as u64) << 32)
}
fn wr64(base: u64, off: u64, v: u64) {
    wr32(base, off, v as u32);
    wr32(base, off + 4, (v >> 32) as u32);
}

fn alloc_page_aligned(bytes: usize) -> Option<*mut u8> {
    let layout = Layout::from_size_align(bytes, PAGE).ok()?;
    let p = unsafe { alloc_zeroed(layout) };
    if p.is_null() { None } else { Some(p) }
}

fn new_queue(mmio: u64, qid: u64, stride: u64) -> Option<Queue> {
    let sq = alloc_page_aligned(QUEUE_ENTRIES as usize * 64)? as *mut [u32; 16];
    let cq = alloc_page_aligned(QUEUE_ENTRIES as usize * 16)? as *mut [u32; 4];
    Some(Queue {
        sq,
        cq,
        sq_tail: 0,
        cq_head: 0,
        phase: 1,
        sq_doorbell: mmio + 0x1000 + (2 * qid) * stride,
        cq_doorbell: mmio + 0x1000 + (2 * qid + 1) * stride,
    })
}

/// Submits a command and polls for its completion. Returns DW0 of the completion.
fn submit(q: &mut Queue, cid: &mut u16, mut cmd: [u32; 16], timeout_ms: u64) -> Result<u32, &'static str> {
    let id = *cid;
    *cid = cid.wrapping_add(1);
    cmd[0] = (cmd[0] & 0xFFFF) | ((id as u32) << 16);
    unsafe {
        core::ptr::write_volatile(q.sq.add(q.sq_tail as usize), cmd);
    }
    q.sq_tail = (q.sq_tail + 1) % QUEUE_ENTRIES;
    unsafe { core::ptr::write_volatile(q.sq_doorbell as *mut u32, q.sq_tail as u32) };

    let deadline = timer::uptime_ms() + timeout_ms;
    let mut spins = 0u64;
    loop {
        let e = unsafe { core::ptr::read_volatile(q.cq.add(q.cq_head as usize)) };
        if (e[3] >> 16) & 1 == q.phase {
            q.cq_head += 1;
            if q.cq_head == QUEUE_ENTRIES {
                q.cq_head = 0;
                q.phase ^= 1;
            }
            unsafe { core::ptr::write_volatile(q.cq_doorbell as *mut u32, q.cq_head as u32) };
            let status = (e[3] >> 17) & 0x7FFF;
            if (e[3] & 0xFFFF) as u16 != id {
                return Err("NVMe: respuesta de otro comando");
            }
            if status != 0 {
                crate::serial_println!("[NVMe] comando {:#x} falló: estado {:#x}", cmd[0] & 0xFF, status);
                return Err("NVMe: el disco rechazó el comando");
            }
            return Ok(e[0]);
        }
        spins += 1;
        // Interrupts may be off (no timer): fall back to a spin count.
        if timer::uptime_ms() > deadline || spins > 400_000_000 {
            return Err("NVMe: el disco no respondió");
        }
        core::hint::spin_loop();
    }
}

fn ascii(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim().into()
}

/// A controller: its registers and its place on the PCI bus.
pub(crate) type Place = (u64, (u8, u8, u8));

pub(crate) fn places() -> alloc::vec::Vec<Place> {
    let mut devs: alloc::vec::Vec<Place> = pci::devices()
        .iter()
        .filter(|d| d.class_code == 0x01 && d.subclass == 0x08 && d.prog_if == 0x02)
        .filter_map(|d| Some((pci::open(d, 0, 0x4000)?, (d.bus, d.slot, d.func))))
        .collect();
    devs.extend(crate::vmd::disks());
    devs
}

/// Sets up the NVMe disk: the one that holds OrbytOS if there are several, else the first.
pub fn init() -> bool {
    let devs = places();
    let mut good = None;
    for (i, d) in devs.iter().enumerate() {
        if start(d) {
            if devs.len() == 1 || crate::persist::on_nvme() {
                return true;
            }
            good = good.or(Some(i));
        }
    }
    match good {
        Some(i) if i + 1 == devs.len() => true,
        Some(i) => start(&devs[i]),
        None => false,
    }
}

/// Uses this disk from now on.
pub(crate) fn start(&(mmio, place): &Place) -> bool {
    READY.store(false, Ordering::Release);
    match setup(mmio, place) {
        Ok(c) => {
            crate::serial_println!(
                "[OK] NVMe: {} ({} MiB, sectores de {} bytes)",
                c.info.model,
                c.info.sectors * c.info.sector_size as u64 / (1024 * 1024),
                c.info.sector_size
            );
            unsafe { *core::ptr::addr_of_mut!(CTRL) = Some(c) };
            READY.store(true, Ordering::Release);
            true
        }
        Err(e) => {
            crate::serial_println!("[NVMe] {}", e);
            false
        }
    }
}

fn setup(mmio: u64, pci_addr: (u8, u8, u8)) -> Result<Ctrl, &'static str> {
    let cap = rd64(mmio, 0x00);
    let stride = 4u64 << ((cap >> 32) & 0xF);
    let timeout_ms = (((cap >> 24) & 0xFF) * 500).clamp(500, 30_000);
    let mqes = (cap & 0xFFFF) as u32 + 1;
    if mqes < QUEUE_ENTRIES as u32 {
        return Err("las colas del controlador son demasiado pequeñas");
    }
    if (cap >> 37) & 1 == 0 {
        return Err("el controlador no admite el juego de comandos NVM");
    }

    // Disable, then wait for not-ready.
    wr32(mmio, 0x14, rd32(mmio, 0x14) & !1);
    let t = timer::uptime_ms() + timeout_ms;
    while rd32(mmio, 0x1C) & 1 != 0 {
        if timer::uptime_ms() > t {
            return Err("el controlador no se detuvo");
        }
        core::hint::spin_loop();
    }

    let mut admin = new_queue(mmio, 0, stride).ok_or("sin memoria para las colas")?;
    let n = (QUEUE_ENTRIES - 1) as u32;
    wr32(mmio, 0x24, (n << 16) | n);
    wr64(mmio, 0x28, admin.sq as u64);
    wr64(mmio, 0x30, admin.cq as u64);
    // Enable: 4 KiB pages, NVM command set, round robin, SQ entry 64 B (6), CQ entry 16 B (4).
    wr32(mmio, 0x14, 1 | (6 << 16) | (4 << 20));
    let t = timer::uptime_ms() + timeout_ms;
    loop {
        let csts = rd32(mmio, 0x1C);
        if csts & 2 != 0 {
            return Err("error fatal del controlador al arrancar");
        }
        if csts & 1 != 0 {
            break;
        }
        if timer::uptime_ms() > t {
            return Err("el controlador no arrancó");
        }
        core::hint::spin_loop();
    }

    let buf = alloc_page_aligned(MAX_XFER).ok_or("sin memoria")?;
    let prp_list = alloc_page_aligned(PAGE).ok_or("sin memoria")? as *mut u64;
    let mut cid = 1u16;

    // Identify controller (CNS 1)
    let mut c = [0u32; 16];
    c[0] = 0x06;
    c[6] = buf as u32;
    c[7] = (buf as u64 >> 32) as u32;
    c[10] = 1;
    submit(&mut admin, &mut cid, c, 2000)?;
    let id = unsafe { core::slice::from_raw_parts(buf, 4096) };
    let serial = ascii(&id[4..24]);
    let model = ascii(&id[24..64]);
    let firmware = ascii(&id[64..72]);
    let mdts = id[77];
    let mps_min = 4096usize << ((cap >> 48) & 0xF);
    let max_xfer = if mdts == 0 { MAX_XFER } else { (mps_min << mdts).min(MAX_XFER) };

    // Identify namespace 1 (CNS 0)
    let mut c = [0u32; 16];
    c[0] = 0x06;
    c[1] = 1;
    c[6] = buf as u32;
    c[7] = (buf as u64 >> 32) as u32;
    submit(&mut admin, &mut cid, c, 2000)?;
    let ns = unsafe { core::slice::from_raw_parts(buf, 4096) };
    let sectors = u64::from_le_bytes(ns[0..8].try_into().unwrap());
    let flbas = (ns[26] & 0xF) as usize;
    let lbaf = u32::from_le_bytes(ns[128 + 4 * flbas..132 + 4 * flbas].try_into().unwrap());
    let lbads = (lbaf >> 16) & 0xFF;
    if sectors == 0 || !(9..=12).contains(&lbads) {
        return Err("el espacio de nombres 1 no es utilizable");
    }

    // I/O queue pair 1: completion queue first.
    let io = new_queue(mmio, 1, stride).ok_or("sin memoria para las colas")?;
    let mut c = [0u32; 16];
    c[0] = 0x05;
    c[6] = io.cq as u32;
    c[7] = (io.cq as u64 >> 32) as u32;
    c[10] = (n << 16) | 1;
    c[11] = 1; // physically contiguous, no interrupts
    submit(&mut admin, &mut cid, c, 2000)?;
    let mut c = [0u32; 16];
    c[0] = 0x01;
    c[6] = io.sq as u32;
    c[7] = (io.sq as u64 >> 32) as u32;
    c[10] = (n << 16) | 1;
    c[11] = (1 << 16) | 1; // completion queue 1, physically contiguous
    submit(&mut admin, &mut cid, c, 2000)?;

    Ok(Ctrl {
        mmio,
        admin,
        io,
        next_cid: cid,
        buf,
        prp_list,
        max_xfer,
        info: NvmeInfo { model, serial, firmware, sectors, sector_size: 1 << lbads, pci: pci_addr },
    })
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn info() -> Option<NvmeInfo> {
    with_ctrl(|c| Ok(c.info.clone())).ok()
}

fn with_ctrl<R>(f: impl FnOnce(&mut Ctrl) -> Result<R, &'static str>) -> Result<R, &'static str> {
    if !is_ready() {
        return Err("NVMe: no hay disco");
    }
    while BUSY.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::thread::yield_now();
        core::hint::spin_loop();
    }
    let r = match unsafe { (*core::ptr::addr_of_mut!(CTRL)).as_mut() } {
        Some(c) => f(c),
        None => Err("NVMe: no hay disco"),
    };
    BUSY.store(false, Ordering::Release);
    r
}

/// One read (0x02) or write (0x01) of `count` blocks through the bounce buffer.
fn rw_chunk(c: &mut Ctrl, opcode: u32, lba: u64, count: u32) -> Result<(), &'static str> {
    let bytes = count as usize * c.info.sector_size as usize;
    let pages = bytes.div_ceil(PAGE);
    let buf = c.buf as u64;
    let prp2 = match pages {
        0 | 1 => 0,
        2 => buf + PAGE as u64,
        _ => {
            for i in 1..pages {
                unsafe { *c.prp_list.add(i - 1) = buf + (i * PAGE) as u64 };
            }
            c.prp_list as u64
        }
    };
    let mut cmd = [0u32; 16];
    cmd[0] = opcode;
    cmd[1] = 1; // namespace 1
    cmd[6] = buf as u32;
    cmd[7] = (buf >> 32) as u32;
    cmd[8] = prp2 as u32;
    cmd[9] = (prp2 >> 32) as u32;
    cmd[10] = lba as u32;
    cmd[11] = (lba >> 32) as u32;
    cmd[12] = count - 1;
    submit(&mut c.io, &mut c.next_cid, cmd, 10_000).map(|_| ())
}

/// Reads `count` blocks from `lba` into `buf` (at least count × sector size bytes).
pub fn read_sectors(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    with_ctrl(|c| {
        let ss = c.info.sector_size as usize;
        if buf.len() < count as usize * ss || lba + count as u64 > c.info.sectors {
            return Err("NVMe: lectura fuera de rango");
        }
        let per = (c.max_xfer / ss) as u32;
        let mut done = 0u32;
        while done < count {
            let n = (count - done).min(per);
            rw_chunk(c, 0x02, lba + done as u64, n)?;
            let bytes = n as usize * ss;
            let off = done as usize * ss;
            unsafe { core::ptr::copy_nonoverlapping(c.buf, buf[off..].as_mut_ptr(), bytes) };
            done += n;
        }
        Ok(())
    })
}

/// Writes `count` blocks from `data` at `lba`.
pub fn write_sectors(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
    with_ctrl(|c| {
        let ss = c.info.sector_size as usize;
        if data.len() < count as usize * ss || lba + count as u64 > c.info.sectors {
            return Err("NVMe: escritura fuera de rango");
        }
        let per = (c.max_xfer / ss) as u32;
        let mut done = 0u32;
        while done < count {
            let n = (count - done).min(per);
            let bytes = n as usize * ss;
            let off = done as usize * ss;
            unsafe { core::ptr::copy_nonoverlapping(data[off..].as_ptr(), c.buf, bytes) };
            rw_chunk(c, 0x01, lba + done as u64, n)?;
            done += n;
        }
        Ok(())
    })
}

/// Makes written data durable (Flush command).
pub fn flush() -> Result<(), &'static str> {
    with_ctrl(|c| {
        let mut cmd = [0u32; 16];
        cmd[0] = 0x00;
        cmd[1] = 1;
        submit(&mut c.io, &mut c.next_cid, cmd, 10_000).map(|_| ())
    })
}

/// Registers of the controller, for diagnostics: (version major, minor).
pub fn version() -> Option<(u16, u8)> {
    with_ctrl(|c| {
        let vs = rd32(c.mmio, 0x08);
        let _ = &c.admin;
        Ok(((vs >> 16) as u16, (vs >> 8) as u8))
    })
    .ok()
}
