//! ATA disks on IDE controllers: old PCs, and SATA ports the BIOS keeps in "IDE" mode.
//!
//! Plain programmed I/O: slower than DMA, but it works on every controller there is. Used by
//! `ahci`, which is the front for all internal disks that are not NVMe.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::io::{inb, insw, outb, outsw};
use crate::memory::YieldMutex;
use crate::{pci, serial_println, timer};

#[derive(Clone, Copy)]
pub(crate) struct Drive {
    io: u16,
    ctl: u16,
    slave: u8,
    pub sectors: u64,
    lba48: bool,
    pub model: [u8; 40],
}

static DRIVE: YieldMutex<Option<Drive>> = YieldMutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);

const BSY: u8 = 0x80;
const DRQ: u8 = 0x08;
const ERR: u8 = 0x21; // error or drive fault

impl Drive {
    fn status(&self) -> u8 {
        unsafe { inb(self.io + 7) }
    }

    fn select(&self, bits: u8) {
        unsafe {
            outb(self.io + 6, bits | self.slave << 4);
            // The drive needs 400 ns to answer.
            for _ in 0..5 {
                inb(self.ctl);
            }
        }
    }

    fn wait(&self, data: bool, ms: u64) -> Result<(), &'static str> {
        let t0 = timer::uptime_ms();
        let mut spins = 0u64;
        loop {
            let s = self.status();
            if s & BSY == 0 {
                if s & ERR != 0 {
                    return Err("IDE: error del disco");
                }
                if !data || s & DRQ != 0 {
                    return Ok(());
                }
            }
            spins += 1;
            // The clock does not run yet when the first disk is looked for.
            if timer::uptime_ms() > t0 + ms || spins > ms * 2_000 {
                return Err("IDE: el disco no responde");
            }
        }
    }

    fn identify(mut self) -> Option<Drive> {
        self.select(0xA0);
        if matches!(self.status(), 0 | 0xFF) {
            return None;
        }
        unsafe {
            outb(self.ctl, 2); // no interrupts
            for r in 2..6 {
                outb(self.io + r, 0);
            }
            outb(self.io + 7, 0xEC);
            inb(self.ctl);
        }
        if self.status() == 0 {
            return None;
        }
        // CD drives refuse the command.
        self.wait(true, 1000).ok()?;
        let mut w = [0u8; 512];
        unsafe { insw(self.io, &mut w) };
        let word = |i: usize| u16::from_le_bytes([w[2 * i], w[2 * i + 1]]) as u64;
        self.lba48 = word(83) & 1 << 10 != 0;
        self.sectors = if self.lba48 { word(100) | word(101) << 16 | word(102) << 32 } else { word(60) | word(61) << 16 };
        self.model = core::array::from_fn(|i| w[54 + (i ^ 1)]);
        (self.sectors > 0).then_some(self)
    }

    /// Sends a read or write command for up to 256 sectors.
    fn command(&self, lba: u64, n: u32, write: bool) -> Result<(), &'static str> {
        let b = lba.to_le_bytes();
        self.wait(false, 10_000)?;
        if self.lba48 {
            self.select(0xE0);
            self.wait(false, 1000)?;
            unsafe {
                for (r, v) in [(2, (n >> 8) as u8), (3, b[3]), (4, b[4]), (5, b[5]), (2, n as u8), (3, b[0]), (4, b[1]), (5, b[2])] {
                    outb(self.io + r, v);
                }
                outb(self.io + 7, if write { 0x34 } else { 0x24 });
            }
        } else {
            self.select(0xE0 | b[3] & 0xF);
            self.wait(false, 1000)?;
            unsafe {
                for (r, v) in [(2, n as u8), (3, b[0]), (4, b[1]), (5, b[2])] {
                    outb(self.io + r, v);
                }
                outb(self.io + 7, if write { 0x30 } else { 0x20 });
            }
        }
        unsafe { inb(self.ctl) };
        Ok(())
    }
}

pub(crate) fn find() -> Vec<Drive> {
    let mut out = Vec::new();
    for d in pci::devices().iter().filter(|d| d.class_code == 1 && matches!(d.subclass, 1 | 5)) {
        let bar = |i: u8| (unsafe { pci::read_config(d.bus, d.slot, d.func, 0x10 + 4 * i) } & 0xFFFC) as u16;
        unsafe {
            let cmd = pci::read_config(d.bus, d.slot, d.func, 4);
            pci::write_config(d.bus, d.slot, d.func, 4, cmd & 0xFFFF | 1);
        }
        for (ch, legacy) in [(0u8, (0x1F0u16, 0x3F6u16)), (1, (0x170, 0x376))] {
            let native = d.prog_if & 1 << (2 * ch) != 0;
            let (io, ctl) = if native { (bar(2 * ch), bar(2 * ch + 1) + 2) } else { legacy };
            if io == 0 {
                continue;
            }
            for slave in 0..2 {
                out.extend(Drive { io, ctl, slave, sectors: 0, lba48: false, model: [0; 40] }.identify());
            }
        }
    }
    out
}

/// Sets up the disk that holds OrbytOS or, if none does and `any` is set, the first one.
pub fn init(any: bool, is_ours: fn() -> bool) -> bool {
    let all = find();
    for d in &all {
        *DRIVE.lock() = Some(*d);
        READY.store(true, Ordering::Release);
        if is_ours() {
            break;
        }
        READY.store(false, Ordering::Release);
    }
    if !is_ready() && any && !all.is_empty() {
        *DRIVE.lock() = Some(all[0]);
        READY.store(true, Ordering::Release);
    }
    if let Some(d) = (*DRIVE.lock()).filter(|_| is_ready()) {
        serial_println!("[OK] Disco IDE en {:#x} ({} MiB)", d.io, d.sectors / 2048);
    }
    is_ready()
}

/// Uses this disk from now on.
pub(crate) fn select(d: Drive) {
    *DRIVE.lock() = Some(d);
    READY.store(true, Ordering::Release);
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn read(mut lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    for part in buf.chunks_mut(128 * 512) {
        // One command at a time, so that other threads get their turn.
        let g = DRIVE.lock();
        let d = g.as_ref().ok_or("sin disco IDE")?;
        let n = part.len() as u64 / 512;
        if lba + n > d.sectors {
            return Err("IDE: lectura fuera de rango");
        }
        d.command(lba, n as u32, false)?;
        for s in part.chunks_mut(512) {
            d.wait(true, 10_000)?;
            unsafe { insw(d.io, s) };
        }
        lba += n;
    }
    Ok(())
}

pub fn write(mut lba: u64, data: &[u8]) -> Result<(), &'static str> {
    for part in data.chunks(128 * 512) {
        let g = DRIVE.lock();
        let d = g.as_ref().ok_or("sin disco IDE")?;
        let n = part.len() as u64 / 512;
        if lba + n > d.sectors {
            return Err("IDE: escritura fuera de rango");
        }
        d.command(lba, n as u32, true)?;
        for s in part.chunks(512) {
            d.wait(true, 10_000)?;
            unsafe { outsw(d.io, s) };
        }
        d.wait(false, 10_000)?;
        lba += n;
    }
    let g = DRIVE.lock();
    let d = g.as_ref().ok_or("sin disco IDE")?;
    d.select(0xE0);
    unsafe { outb(d.io + 7, if d.lba48 { 0xEA } else { 0xE7 }) };
    let _ = d.wait(false, 30_000);
    Ok(())
}
