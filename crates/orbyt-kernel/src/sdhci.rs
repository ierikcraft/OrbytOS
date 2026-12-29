//! eMMC memories (the "disk" of cheap laptops, tablets and mini PCs) and SD cards, on standard
//! SD host controllers (SDHCI). Used by `ahci`, like `ide`.
//!
//! At 25-52 MHz without the faster modes, which need tuning: some 20 to 45 MB/s.

use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU32, Ordering};

use crate::memory::YieldMutex;
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println};

/// Data goes through a buffer below 4 GiB.
const CHUNK: usize = 64 * 1024;

struct Card {
    base: u64,
    rca: u32,
    /// Addresses count sectors (over 2 GB), not bytes.
    by_sector: bool,
    emmc: bool,
    sectors: u64,
    dma: bool,
    buf: DmaBuf,
}

static CARD: YieldMutex<Option<Card>> = YieldMutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);
static CLOCK_MHZ: AtomicU32 = AtomicU32::new(0);

/// The clock does not run yet when disks are looked for: this waits by the TSC, never less.
fn delay_us(us: u64) {
    let start = crate::io::rdtsc();
    while crate::io::rdtsc().wrapping_sub(start) < us * 6000 {
        core::hint::spin_loop();
    }
}

// Answers a command may have (with its checks).
const NONE: u16 = 0;
const R1: u16 = 0x1A;
const R1B: u16 = 0x1B;
const R2: u16 = 0x09;
const R3: u16 = 0x02;
const DATA: u16 = 0x20;

impl Card {
    fn r32(&self, o: u64) -> u32 {
        unsafe { read_volatile((self.base + o) as *const u32) }
    }
    fn w32(&self, o: u64, v: u32) {
        unsafe { write_volatile((self.base + o) as *mut u32, v) }
    }
    fn r16(&self, o: u64) -> u16 {
        unsafe { read_volatile((self.base + o) as *const u16) }
    }
    fn w16(&self, o: u64, v: u16) {
        unsafe { write_volatile((self.base + o) as *mut u16, v) }
    }
    fn r8(&self, o: u64) -> u8 {
        unsafe { read_volatile((self.base + o) as *const u8) }
    }
    fn w8(&self, o: u64, v: u8) {
        unsafe { write_volatile((self.base + o) as *mut u8, v) }
    }

    /// Waits up to `ms` for something, looking every few microseconds.
    fn until(&self, ms: u64, f: impl Fn(&Self) -> bool) -> bool {
        for _ in 0..ms * 200 {
            if f(self) {
                return true;
            }
            delay_us(5);
        }
        f(self)
    }

    fn reset(&self, what: u8) -> bool {
        self.w8(0x2F, what);
        self.until(100, |c| c.r8(0x2F) & what == 0)
    }

    fn set_clock(&self, khz: u32) -> bool {
        self.w16(0x2C, 0);
        let v3 = self.r16(0xFE) as u8 >= 2;
        let mhz = match self.r32(0x40) >> 8 & if v3 { 0xFF } else { 0x3F } {
            0 => 200,
            m => m,
        };
        // The clock is divided by twice this; older ones only by powers of two.
        let mut n = (mhz * 1000).div_ceil(2 * khz);
        if mhz * 1000 <= khz {
            n = 0;
        } else if !v3 {
            n = n.next_power_of_two().min(0x80);
        }
        let n = n.min(0x3FF) as u16;
        self.w16(0x2C, (n & 0xFF) << 8 | (n >> 8) << 6 | 1);
        if !self.until(150, |c| c.r16(0x2C) & 2 != 0) {
            return false;
        }
        self.w16(0x2C, self.r16(0x2C) | 4);
        CLOCK_MHZ.store(if n == 0 { mhz } else { mhz / (2 * n as u32) }, Ordering::Relaxed);
        delay_us(1000);
        true
    }

    fn command(&self, index: u16, arg: u32, answer: u16, mode: u16) -> Result<u32, &'static str> {
        let busy = answer & DATA != 0 || answer & 3 == 3;
        if !self.until(1000, |c| c.r32(0x24) & if busy { 3 } else { 1 } == 0) {
            return Err("eMMC: ocupada");
        }
        self.w32(0x30, u32::MAX);
        self.w32(0x08, arg);
        self.w16(0x0C, mode);
        self.w16(0x0E, index << 8 | answer);
        if !self.until(500, |c| c.r32(0x30) & (1 << 15 | 1) != 0) || self.r32(0x30) & 1 << 15 != 0 {
            self.reset(2);
            self.reset(4);
            return Err("eMMC: no responde");
        }
        self.w32(0x30, 1);
        if answer == R1B {
            self.finish()?;
        }
        Ok(self.r32(0x10))
    }

    fn finish(&self) -> Result<(), &'static str> {
        let ok = self.until(5000, |c| c.r32(0x30) & (1 << 15 | 2) != 0);
        if !ok || self.r32(0x30) & 1 << 15 != 0 {
            self.reset(2);
            self.reset(4);
            return Err("eMMC: error de datos");
        }
        self.w32(0x30, 2);
        Ok(())
    }

    /// Moves whole blocks between the card and the buffer.
    fn transfer(&mut self, index: u16, arg: u32, bytes: usize, write: bool) -> Result<(), &'static str> {
        let blocks = bytes / 512;
        // Largest boundary, so the controller never stops in the middle.
        self.w16(0x04, 7 << 12 | 512);
        self.w16(0x06, blocks as u16);
        self.w32(0x00, self.buf.phys() as u32);
        self.w8(0x28, self.r8(0x28) & !0x18);
        fence(Ordering::SeqCst);
        let several = blocks > 1;
        // DMA, block count, stop by itself at the end, reading, several blocks.
        let mode = self.dma as u16 | 2 | (several as u16) << 2 | (!write as u16) << 4 | (several as u16) << 5;
        self.command(index, arg, R1 | DATA, mode)?;
        if !self.dma {
            for b in 0..blocks {
                let bit = if write { 1 << 10 } else { 1 << 11 };
                if !self.until(1000, |c| c.r32(0x24) & bit != 0 || c.r32(0x30) & 1 << 15 != 0) {
                    return self.finish();
                }
                for w in 0..128 {
                    let at = b * 512 + w * 4;
                    if write {
                        self.w32(0x20, self.buf.r32(at));
                    } else {
                        let v = self.r32(0x20);
                        self.buf.w32(at, v);
                    }
                }
            }
        }
        self.finish()?;
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Whether the card is done with the last order, and took it.
    fn settled(&self) -> Result<(), &'static str> {
        for _ in 0..2000 {
            let s = self.command(13, self.rca << 16, R1, 0)?;
            if s & 0xFDF9_8080 != 0 {
                return Err("eMMC: la memoria rechaza la orden");
            }
            if s & 1 << 8 != 0 && s >> 9 & 0xF == 4 {
                return Ok(());
            }
            delay_us(500);
        }
        Err("eMMC: la memoria no termina")
    }

    fn app(&self, index: u16, arg: u32, answer: u16) -> Result<u32, &'static str> {
        self.command(55, self.rca << 16, R1, 0)?;
        self.command(index, arg, answer, 0)
    }

    fn start(base: u64) -> Result<Card, &'static str> {
        let buf = DmaBuf::new(CHUNK, CHUNK).ok_or("sin memoria")?;
        let low = buf.phys() + CHUNK as u64 <= 1 << 32;
        let mut c = Card { base, rca: 0, by_sector: false, emmc: true, sectors: 0, dma: false, buf };
        if c.r32(0x24) == u32::MAX || !c.reset(1) {
            return Err("el controlador no responde");
        }
        let caps = c.r32(0x40);
        c.dma = caps & 1 << 22 != 0 && low;
        // The highest voltage it has: 3.3, 3.0 or 1.8.
        let volts = if caps & 1 << 24 != 0 { 7 } else if caps & 1 << 25 != 0 { 6 } else { 5 };
        c.w8(0x29, volts << 1);
        c.w8(0x29, volts << 1 | 1);
        delay_us(10_000);
        if !c.set_clock(400) {
            return Err("sin reloj");
        }
        c.w8(0x2E, 0xE);
        c.w32(0x34, u32::MAX);
        c.w32(0x38, 0); // no interrupts
        delay_us(2000);
        let _ = c.command(0, 0, NONE, 0);
        delay_us(2000);

        // An SD card answers command 8; an eMMC, command 1.
        let sd2 = c.command(8, 0x1AA, R1, 0).is_ok_and(|v| v & 0xFF == 0xAA);
        let mut ocr = 0;
        if !sd2 {
            let _ = c.command(0, 0, NONE, 0);
            delay_us(2000);
        }
        for i in 0..1000 {
            let r = if sd2 { c.app(41, 0x40FF_8000, R3) } else { c.command(1, 0x40FF_8080, R3, 0) };
            match r {
                Ok(v) if v >> 31 != 0 => {
                    ocr = v;
                    break;
                }
                Ok(_) => {}
                Err(_) if i < 3 => {}
                Err(_) => return Err("no hay memoria"),
            }
            delay_us(1000);
        }
        if ocr == 0 {
            return Err("la memoria no arranca");
        }
        (c.emmc, c.by_sector) = (!sd2, ocr & 1 << 30 != 0);
        c.command(2, 0, R2, 0)?;
        if c.emmc {
            c.rca = 1;
            c.command(3, 1 << 16, R1, 0)?;
        } else {
            c.rca = c.command(3, 0, R1, 0)? >> 16;
        }
        c.command(9, c.rca << 16, R2, 0)?;
        // The answer comes without its last 8 bits.
        let csd = |bit: u32, n: u32| {
            let at = bit - 8;
            let w = |i: u32| if i < 4 { c.r32(0x10 + 4 * i as u64) as u64 } else { 0 };
            ((w(at / 32) | w(at / 32 + 1) << 32) >> (at % 32)) as u32 & ((1 << n) - 1)
        };
        c.sectors = if !c.emmc && csd(126, 2) == 1 {
            (csd(48, 22) as u64 + 1) * 1024
        } else {
            (csd(62, 12) as u64 + 1) << (csd(47, 3) + 2 + csd(80, 4)) >> 9
        };
        c.command(7, c.rca << 16, R1B, 0).or_else(|_| c.command(13, c.rca << 16, R1, 0))?;
        c.settled()?;
        if c.emmc {
            c.set_clock(25_000);
            if c.by_sector {
                c.transfer(8, 0, 512, false)?;
                c.sectors = c.buf.r32(212) as u64;
            }
            let set = |c: &Card, index: u32, v: u32| {
                c.command(6, 3 << 24 | index << 16 | v << 8, R1B, 0).and_then(|_| c.settled())
            };
            // 8 lines if the controller has them, else 4; and 52 MHz.
            let eight = caps & 1 << 18 != 0;
            if set(&c, 183, if eight { 2 } else { 1 }).is_ok() {
                c.w8(0x28, c.r8(0x28) & !0x22 | if eight { 0x20 } else { 2 });
            }
            if set(&c, 185, 1).is_ok() {
                c.w8(0x28, c.r8(0x28) | 4);
                c.set_clock(50_000);
            }
        } else {
            if !c.by_sector {
                c.command(16, 512, R1, 0)?;
            }
            if c.app(6, 2, R1).is_ok() {
                c.w8(0x28, c.r8(0x28) | 2);
            }
            c.set_clock(25_000);
        }
        // Does it really read?
        c.transfer(17, 0, 512, false)?;
        Ok(c)
    }

    fn address(&self, lba: u64) -> Result<u32, &'static str> {
        u32::try_from(if self.by_sector { lba } else { lba * 512 }).map_err(|_| "eMMC: fuera de la memoria")
    }
}

/// Sets up the memory that holds OrbytOS or, if none does and `any` is set, the first one.
pub fn init(any: bool, is_ours: fn() -> bool) -> bool {
    let mut first = None;
    let slots: Vec<(pci::PciDevice, u64)> = pci::devices()
        .into_iter()
        .filter(|d| d.class_code == 0x08 && d.subclass == 0x05)
        .filter_map(|d| pci::open(&d, 0, 0x100).map(|b| (d, b)))
        .collect();
    for (d, base) in slots {
        match Card::start(base) {
            Ok(c) => {
                serial_println!(
                    "[OK] {} [{:04x}:{:04x}]: {} MiB a {} MHz{}",
                    if c.emmc { "eMMC" } else { "Tarjeta SD" },
                    d.vendor_id,
                    d.device_id,
                    c.sectors / 2048,
                    CLOCK_MHZ.load(Ordering::Relaxed),
                    if c.dma { "" } else { ", sin DMA" }
                );
                *CARD.lock() = Some(c);
                READY.store(true, Ordering::Release);
                if is_ours() {
                    return true;
                }
                READY.store(false, Ordering::Release);
                let c = CARD.lock().take();
                if first.is_none() {
                    first = c;
                }
            }
            Err(e) => serial_println!("[INFO] SD/eMMC [{:04x}:{:04x}]: {}", d.vendor_id, d.device_id, e),
        }
    }
    if any && first.is_some() {
        *CARD.lock() = first;
        READY.store(true, Ordering::Release);
    }
    is_ready()
}

/// Memories soldered to the board: (their controller, sectors). None stays in use.
pub(crate) fn soldered() -> Vec<(u64, u64)> {
    READY.store(false, Ordering::Release);
    *CARD.lock() = None;
    pci::devices()
        .into_iter()
        .filter(|d| d.class_code == 0x08 && d.subclass == 0x05)
        .filter_map(|d| pci::open(&d, 0, 0x100))
        .filter_map(|b| Card::start(b).ok().filter(|c| c.emmc).map(|c| (b, c.sectors)))
        .collect()
}

/// Uses this memory from now on.
pub(crate) fn select(base: u64) -> Result<(), &'static str> {
    let c = Card::start(base)?;
    *CARD.lock() = Some(c);
    READY.store(true, Ordering::Release);
    Ok(())
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn read(mut lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    for part in buf.chunks_mut(CHUNK) {
        // One command at a time: other threads get their turn in between.
        let mut g = CARD.lock();
        let c = g.as_mut().ok_or("eMMC no iniciada")?;
        let at = c.address(lba)?;
        let n = part.len();
        let index = if n > 512 { 18 } else { 17 };
        c.transfer(index, at, n, false).or_else(|_| c.transfer(index, at, n, false))?;
        part.copy_from_slice(c.buf.slice(0, n));
        lba += n as u64 / 512;
    }
    Ok(())
}

pub fn write(mut lba: u64, data: &[u8]) -> Result<(), &'static str> {
    for part in data.chunks(CHUNK) {
        let mut g = CARD.lock();
        let c = g.as_mut().ok_or("eMMC no iniciada")?;
        let at = c.address(lba)?;
        let n = part.len();
        c.buf.slice_mut(0, n).copy_from_slice(part);
        let index = if n > 512 { 25 } else { 24 };
        c.transfer(index, at, n, true).or_else(|_| c.transfer(index, at, n, true))?;
        c.settled()?;
        lba += n as u64 / 512;
    }
    Ok(())
}
