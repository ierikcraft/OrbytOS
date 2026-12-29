//! Intel Wi-Fi chips of 2013-2019: 7260, 3160, 7265, 3165, 3168, 8260, 8265, 9260 and 9560 (Linux:
//! iwlwifi, families 7000, 8000 and 9000). Unlike the newer ones, here the program is put in the card
//! piece by piece, and twice: the first program reads the card's own notes and adjusts the radio; the
//! second one, given those adjustments, does the work.
//!
//! Plain 802.11a/g for now, up to 54 Mbit/s: it works with any access point. We do the encryption.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::base::{delay_us, u16_at, u32_at, Seals};
use super::iwl::{asleep, order, pieces, power_cycle, Order};
use super::mlme::{self, Bss, Key, Mac};
use super::{Done, Said};
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, thread, timer};

// Registers.
const HW_IF: u64 = 0x00;
const INT: u64 = 0x08;
const INT_MASK: u64 = 0x0C;
const FH_INT: u64 = 0x10;
const RESET: u64 = 0x20;
const GP: u64 = 0x24;
const LINK_PWR: u64 = 0x250;
const NIC_READY: u32 = 1 << 22;
const DEAD: u32 = 1 << 29 | 1 << 25;
/// A piece of the program has got there.
const PIECE: u32 = 1 << 27;

const RX_SIZE: usize = 4096;
const TX_N: usize = 256;
/// Numbers for one queue in the table of sizes: some are repeated at the end.
const SIZES: usize = 256 + 64;
const QUEUES: usize = 31;
/// The queue of our frames, and the one the card uses for its own.
const AIR: usize = 5;
const AUX: usize = 1;
const CHUNK: usize = 0x2_0000;
/// Marks between the parts of a program: what follows is for the second processor, or is read later.
const SECOND: u32 = 0xFFFF_CCCC;
const LATER: u32 = 0xAAAA_BBBB;
const MEMORY: &str = "falta memoria para el Wi-Fi";
const DAMAGED: &str = "el firmware del Wi-Fi está dañado";

#[derive(Clone, Copy)]
struct Model {
    /// 7, 8 or 9: the thousands of its name.
    family: u8,
    integrated: bool,
    latency: u32,
    /// It shares its clock with the processor's.
    shared: bool,
    /// The first ones count time differently.
    first: bool,
    fw: &'static str,
}

fn model(id: u16) -> Option<(&'static str, Model)> {
    let m = |family, fw| Model { family, integrated: false, latency: 0, shared: false, first: false, fw };
    let i = |latency, shared| Model { integrated: true, latency, shared, ..m(9, "9000-pu-b0-jf-b0-46") };
    Some(match id {
        0x08B1 | 0x08B2 => ("Intel 7260", Model { first: true, ..m(7, "7260-17") }),
        0x08B3 | 0x08B4 => ("Intel 3160", Model { first: true, ..m(7, "3160-17") }),
        0x095A | 0x095B => ("Intel 7265", m(7, "7265D-29")),
        0x3165 | 0x3166 => ("Intel 3165", m(7, "7265D-29")),
        0x24FB => ("Intel 3168", m(7, "3168-29")),
        0x24F3 | 0x24F4 => ("Intel 8260", m(8, "8000C-36")),
        0x24F5 | 0x24F6 => ("Intel 4165", m(8, "8000C-36")),
        0x24FD => ("Intel 8265", m(8, "8265-36")),
        0x2526 | 0x271B | 0x271C => ("Intel 9260", m(9, "9260-th-b0-jf-b0-46")),
        0x9DF0 | 0xA370 => ("Intel 9560", i(650, false)),
        0x30DC => ("Intel 9560", i(2820, false)),
        0x31DC => ("Intel 9560", i(670, true)),
        _ => return None,
    })
}

/// One of the two programs of the file.
#[derive(Default)]
struct Program {
    /// Where each piece goes, and where it is in the file. The marks between parts are pieces too.
    pieces: Vec<(u32, usize, usize)>,
    /// What to adjust by itself: in order, and when something happens.
    adjust: [u32; 2],
}

struct Ring {
    id: usize,
    tfd: DmaBuf,
    bufs: DmaBuf,
    slot: usize,
    slots: usize,
    at: usize,
    /// First one the card has not finished with.
    done: usize,
}

impl Ring {
    fn new(id: usize, slots: usize, slot: usize) -> Option<Self> {
        Some(Self { id, tfd: DmaBuf::new(TX_N * 128, 4096)?, bufs: DmaBuf::new(slots * slot, 4096)?, slot, slots, at: 0, done: 0 })
    }
    fn waiting(&self) -> usize {
        (self.at + TX_N - self.done) % TX_N
    }
    /// Where the next one will be, for the card.
    fn next(&self) -> u64 {
        self.bufs.phys() + (self.at % self.slots * self.slot) as u64
    }
    /// Puts `data` in the next place, cut where the card wants it cut: the first 20 bytes, up to
    /// `head`, and the rest.
    fn put(&mut self, data: &[u8], head: usize) {
        let base = self.next();
        self.bufs.slice_mut(self.at % self.slots * self.slot, data.len()).copy_from_slice(data);
        let mut d = [0u8; 128];
        let mut n = 0;
        let (first, head) = (data.len().min(20), head.min(data.len()));
        // No piece may reach 4 KB.
        let half = (head + 2048).min(data.len()).max(head);
        for (a, b) in [(0, first), (first, head), (head, half), (half, data.len())] {
            if b > a {
                let at = base + a as u64;
                d[4 + n * 6..8 + n * 6].copy_from_slice(&(at as u32).to_le_bytes());
                d[8 + n * 6..10 + n * 6].copy_from_slice(&(((b - a) as u16) << 4 | (at >> 32) as u16 & 0xF).to_le_bytes());
                n += 1;
            }
        }
        d[3] = n as u8;
        self.tfd.slice_mut(self.at * 128, 128).copy_from_slice(&d);
        self.at = (self.at + 1) % TX_N;
        fence(Ordering::SeqCst);
    }
}

pub struct Chip {
    base: u64,
    pub name: &'static str,
    model: Model,
    rev: u32,
    fw: Vec<u8>,
    /// The one that adjusts, and the one that works.
    programs: [Program; 2],
    /// How much the second one keeps in our memory, and where.
    later: usize,
    pages: Vec<DmaBuf>,
    phy: u32,
    piece: DmaBuf,
    idle: DmaBuf,
    warm: DmaBuf,
    sizes: DmaBuf,
    free: DmaBuf,
    used: DmaBuf,
    status: DmaBuf,
    rx: DmaBuf,
    rx_n: usize,
    rx_at: usize,
    orders: Ring,
    air: Ring,
    pub inbox: VecDeque<Said>,
    /// Order waiting for its answer: place and code.
    asked: Option<(u8, u8)>,
    answer: Option<(bool, Vec<u8>)>,
    /// What the first program found out about the radio: kind, group and numbers.
    found: Vec<(u16, u16, Vec<u8>)>,
    adjusted: bool,
    /// About the last frame, in the cards that tell it apart: when, channel and strength.
    heard: (u32, u8, i8),
    /// Where the card keeps its table of queues.
    table: u32,
    errors: [u32; 2],
    skip: Vec<(u8, u8)>,
    before: Option<(u8, u8)>,
    pub mac: Mac,
    channels: Vec<u8>,
    antennas: (u32, u32),
    pub busy: bool,
    pub dead: bool,
    seals: Seals,
    home: Mac,
    number: u16,
    rate: u32,
    place: (u8, u8, u8),
    fails: u8,
}

/// The first card this driver knows, with its program.
pub fn find() -> Option<Done<Chip>> {
    let dev = pci::devices().into_iter().find(|d| known(d.vendor_id, d.device_id))?;
    Some(open(dev))
}

pub fn known(vendor: u16, device: u16) -> bool {
    vendor == 0x8086 && model(device).is_some()
}

fn open(dev: pci::PciDevice) -> Done<Chip> {
    let (name, mut model) = model(dev.device_id).unwrap();
    let base = pci::open(&dev, 0, 0x2000).ok_or("la tarjeta Wi-Fi no responde")?;
    unsafe {
        // No wires: it is asked. And no giving up on slow answers.
        let c = pci::read_config(dev.bus, dev.slot, dev.func, 4);
        pci::write_config(dev.bus, dev.slot, dev.func, 4, c & 0xFFFF | 1 << 10);
        let v = pci::read_config(dev.bus, dev.slot, dev.func, 0x40);
        pci::write_config(dev.bus, dev.slot, dev.func, 0x40, v & !0xFF00);
    }
    let raw = unsafe { read_volatile((base + 0x28) as *const u32) };
    if raw == u32::MAX {
        return Err("la tarjeta Wi-Fi no responde");
    }
    let rev = if model.family == 7 { raw & 0xFFFF } else { raw & 0xFFF0 | (raw & 3) << 2 };
    let kind = rev >> 4 & 0xFFF;
    if matches!(dev.device_id, 0x095A | 0x095B) && kind != 0x21 {
        model.fw = "7265-17";
    }
    if dev.device_id == 0x2526 && kind != 0x32 {
        model.fw = "9000-pu-b0-jf-b0-46";
    }
    serial_println!("[WIFI] {} [8086:{:04x}] versión {:#x}: {}", name, dev.device_id, rev, model.fw);
    let fw = crate::firmware::load(&format!("iwlwifi-{}.ucode", model.fw)).map_err(|_| "falta el firmware de este Wi-Fi")?;
    let (programs, phy, later) = programs(&fw).ok_or(DAMAGED)?;
    let dma = |n, a| DmaBuf::new(n, a).filter(|d| d.phys() + (n as u64) < 1 << 36).ok_or(MEMORY);
    let rx_n = if model.family == 9 { 512 } else { 256 };
    Ok(Chip {
        base,
        name,
        model,
        rev,
        fw,
        programs,
        later,
        pages: Vec::new(),
        phy,
        piece: dma(CHUNK, 4096)?,
        idle: dma(TX_N * 128, 4096)?,
        warm: dma(4096, 4096)?,
        sizes: dma(QUEUES * SIZES * 2, 4096)?,
        free: dma(rx_n * 8, 4096)?,
        used: dma(rx_n * 4, 4096)?,
        status: dma(64, 64)?,
        rx: dma(rx_n * RX_SIZE, 4096)?,
        rx_n,
        rx_at: 0,
        orders: Ring::new(0, 32, 8192).ok_or(MEMORY)?,
        air: Ring::new(AIR, TX_N, 2048).ok_or(MEMORY)?,
        inbox: VecDeque::new(),
        asked: None,
        answer: None,
        found: Vec::new(),
        adjusted: false,
        heard: (0, 0, -100),
        table: 0,
        errors: [0; 2],
        skip: Vec::new(),
        before: None,
        mac: [0; 6],
        channels: Vec::new(),
        antennas: (1, 1),
        busy: false,
        dead: true,
        seals: Seals::new(),
        home: [0; 6],
        number: 0,
        rate: 0,
        place: (dev.bus, dev.slot, dev.func),
        fails: 0,
    })
}

/// The two programs of the file, what it says of the radio, and how much of the second is read later.
fn programs(fw: &[u8]) -> Option<([Program; 2], u32, usize)> {
    if fw.len() < 88 || u32_at(fw, 0) != 0 || u32_at(fw, 4) != 0x0A4C_5749 {
        return None;
    }
    let mut out = [Program::default(), Program::default()];
    let (mut phy, mut later) = (0, 0);
    for (kind, p) in pieces(fw, 88) {
        match kind {
            // 20: the first; 19: the second.
            19 | 20 if p.len() >= 4 => {
                let at = p.as_ptr() as usize - fw.as_ptr() as usize + 4;
                out[20 - kind as usize].pieces.push((u32_at(p, 0), at, p.len() - 4));
            }
            22 if u32_at(p, 0) < 2 => out[1 - u32_at(p, 0) as usize].adjust = [u32_at(p, 4), u32_at(p, 8)],
            23 => phy = u32_at(p, 0),
            32 => later = u32_at(p, 0) as usize,
            _ => {}
        }
    }
    let fine = |p: &Program| p.pieces.iter().filter(|p| !matches!(p.0, SECOND | LATER)).count() >= 2;
    (out.iter().all(fine) && phy != 0 && later <= 32 * 32768 && later % 4096 == 0).then_some((out, phy, later))
}

impl Chip {
    fn r(&self, o: u64) -> u32 {
        unsafe { read_volatile((self.base + o) as *const u32) }
    }
    fn w(&self, o: u64, v: u32) {
        unsafe { write_volatile((self.base + o) as *mut u32, v) }
    }
    fn set(&self, o: u64, v: u32) {
        self.w(o, self.r(o) | v);
    }
    fn clear(&self, o: u64, v: u32) {
        self.w(o, self.r(o) & !v);
    }
    fn until(&self, ms: u64, f: impl Fn(&Self) -> bool) -> bool {
        for _ in 0..ms * 100 {
            if f(self) {
                return true;
            }
            delay_us(10);
        }
        f(self)
    }
    /// Keeps the card awake while its inner registers are used.
    fn awake(&self) -> bool {
        self.set(GP, 8);
        delay_us(2);
        self.until(150, |s| s.r(GP) & 0x11 == 1)
    }
    fn rest(&self) {
        self.clear(GP, 8);
    }
    fn wake(&self) -> Done {
        if self.awake() { Ok(()) } else { Err("la tarjeta Wi-Fi no despierta") }
    }
    fn inner_read(&self, a: u32) -> u32 {
        self.w(0x448, 3 << 24 | a & 0xF_FFFF);
        self.r(0x450)
    }
    fn inner_write(&self, a: u32, v: u32) {
        self.w(0x444, 3 << 24 | a & 0xF_FFFF);
        self.w(0x44C, v);
    }
    fn inner_set(&self, a: u32, v: u32) {
        self.inner_write(a, self.inner_read(a) | v);
    }
    fn inner_clear(&self, a: u32, v: u32) {
        self.inner_write(a, self.inner_read(a) & !v);
    }
    fn memory(&self, a: u32) -> u32 {
        self.w(0x40C, a);
        self.r(0x41C)
    }
    fn memory_write(&self, a: u32, v: u32) {
        self.w(0x410, a);
        self.w(0x418, v);
    }

    fn ready(&self) -> bool {
        self.set(HW_IF, NIC_READY);
        let ok = self.until(1, |s| s.r(HW_IF) & NIC_READY != 0);
        if ok {
            self.set(0x88, 0x20);
        }
        ok
    }

    fn prepare(&self) -> Done {
        if self.ready() {
            return Ok(());
        }
        self.set(LINK_PWR, 1 << 31);
        thread::sleep_ms(1);
        for _ in 0..10 {
            self.set(HW_IF, 0x0800_0000);
            for _ in 0..30 {
                if self.ready() {
                    return Ok(());
                }
                thread::sleep_ms(1);
            }
            thread::sleep_ms(25);
        }
        Err("la tarjeta Wi-Fi está ocupada")
    }

    fn reset(&self) {
        self.set(RESET, 0x80);
        thread::sleep_ms(6);
    }

    /// Its clocks. Leaves it awake.
    fn power(&self) -> Done {
        let seven = self.model.family == 7;
        if seven {
            self.set(0x100, 1 << 29);
        }
        self.set(0x100, 0x0080_0000);
        self.set(0x240, 0xFFFF_0000);
        self.set(HW_IF, 0x0008_0000);
        self.set(0x3C, 2);
        self.set(GP, 4);
        if !self.until(25, |s| s.r(GP) & 1 != 0) {
            return Err("el reloj de la tarjeta Wi-Fi no arranca");
        }
        self.wake()?;
        if self.model.first {
            // Read twice before and after: they only take it that way.
            for v in [8, 0] {
                self.inner_read(0xA0_4068);
                self.inner_read(0xA0_4068);
                if v != 0 {
                    self.inner_set(0xA0_4068, v);
                }
            }
        }
        if seven {
            self.inner_write(0x3004, 0x200);
            delay_us(20);
            self.inner_set(0x3010, 0x800);
            self.inner_write(0x301C, 0x1000_0000);
        }
        Ok(())
    }

    /// Everything off.
    pub fn stop(&mut self) {
        self.w(INT_MASK, 0);
        self.w(INT, !0);
        self.w(FH_INT, !0);
        if !self.dead && self.awake() {
            // Nothing else comes or goes.
            self.inner_write(0xA0_2C10, 0);
            for c in 0..8 {
                self.w(0x1D00 + 0x20 * c, 0);
            }
            self.until(5, |s| s.r(0x1EB0) >> 16 & 0xFF == 0xFF);
            if self.model.family == 9 {
                self.inner_write(0xA0_9820, 0);
                self.until(1, |s| s.inner_read(0xA0_9808) & 1 << 31 != 0);
            } else {
                self.w(0x1C00, 0);
                self.until(1, |s| s.r(0x1C44) & 1 << 24 != 0);
            }
            if self.model.family == 7 {
                self.inner_write(0x3008, 0x200);
                delay_us(5);
            }
        }
        self.rest();
        self.set(RESET, 0x200);
        self.until(1, |s| s.r(RESET) & 0x100 != 0);
        self.reset();
        self.clear(GP, 4);
        (self.dead, self.busy) = (true, false);
        self.pages.clear();
        self.inbox.clear();
        (self.asked, self.answer) = (None, None);
    }

    /// From nothing to a card that takes orders.
    pub fn start(&mut self) -> Done {
        if self.fails >= 1 {
            // Whatever it found out before may be the one to blame.
            self.adjusted = false;
        }
        if self.fails >= 2 {
            power_cycle(self.place);
        }
        let t0 = timer::uptime_ms();
        let r = self.start_once();
        self.fails = if r.is_ok() { 0 } else { self.fails.saturating_add(1) };
        serial_println!("[WIFI] arranque de la tarjeta: {} ({} ms, fallos seguidos {})", r.err().unwrap_or("bien"), timer::uptime_ms() - t0, self.fails);
        r
    }

    fn start_once(&mut self) -> Done {
        if !self.adjusted {
            self.found.clear();
            self.load(0)?;
            self.adjust()?;
            self.adjusted = true;
        }
        self.load(1)?;
        self.settle()?;
        serial_println!(
            "[OK] Wi-Fi {}: {}, {} canales, antenas {}/{}",
            self.name,
            crate::net::format_mac(self.mac),
            self.channels.len(),
            self.antennas.0,
            self.antennas.1
        );
        Ok(())
    }

    /// Starts the card with one of its programs, until it says it is alive.
    fn load(&mut self, which: usize) -> Done {
        self.stop();
        self.prepare()?;
        if self.model.family == 9 {
            self.set(GP, 4);
            self.until(25, |s| s.r(GP) & 1 != 0);
            self.wake()?;
            let p = self.inner_read(0xA0_3440);
            if !asleep(p) && p & 1 << 12 != 0 {
                let lock = self.inner_read(0xA0_4CE0);
                if asleep(lock) || lock & 1 << 12 == 0 {
                    self.inner_write(0xA0_3440, p & !(1 << 12));
                }
            }
            self.rest();
        }
        self.reset();
        // A reset lets go of the card: it has to be asked for again.
        self.prepare()?;
        self.power()?;
        if self.r(GP) & 0x0800_0000 == 0 {
            return Err("El Wi-Fi está apagado con una tecla o un interruptor del portátil");
        }
        for (o, v) in [(INT, !0), (INT_MASK, 0), (FH_INT, !0), (0x5C, 2), (0x5C, 4), (INT, !0)] {
            self.w(o, v);
        }
        if self.model.family == 7 {
            // It takes its power from the main supply.
            self.inner_clear(0x300C, 0x0300_0000);
        }
        // What the radio is: type, step and dash.
        let p = self.phy;
        let cfg = self.rev & 0xF | (p & 3) << 10 | (p >> 2 & 3) << 14 | (p >> 4 & 3) << 12;
        self.w(HW_IF, self.r(HW_IF) & !0xFF0F | cfg | if self.model.family == 7 { 0x200 } else { 0 });
        if self.model.family == 7 {
            self.inner_set(0x300C, 0x0040_0000);
        }
        self.rx_ready();
        self.tx_ready();
        unsafe { write_volatile((self.base + 4) as *mut u8, 0x40) };
        if self.model.first {
            self.set(4, 1 << 31);
        }
        self.set(0xA8, 0x800F_FFFF);
        self.w(INT_MASK, 1 << 31 | PIECE | DEAD | 1);
        self.dead = false;
        self.errors = [0; 2];
        if let Err(e) = self.send_program(which) {
            self.dead = true;
            return Err(e);
        }
        let Some(a) = self.wait_note(1, 2000) else {
            serial_println!("[WIFI][ERR] sin señal del firmware {}: INT {:#x} GP {:#x} estado {:#x}", which, self.r(INT), self.r(GP), self.status.r32(0));
            return Err("el firmware del Wi-Fi no arranca");
        };
        if a.len() >= 64 {
            self.errors = [u32_at(&a, 20), u32_at(&a, 60)];
        }
        if u16_at(&a, 0) != 0xCAFE {
            serial_println!("[WIFI][ERR] el firmware contesta {:#x}", u16_at(&a, 0));
            return Err("el firmware del Wi-Fi no arranca");
        }
        self.wake()?;
        self.open_queues();
        self.rest();
        if which == 1 && self.later > 0 {
            self.lend_pages()?;
        }
        Ok(())
    }

    /// Where to leave what arrives.
    fn rx_ready(&mut self) {
        let nine = self.model.family == 9;
        for i in 0..self.rx_n {
            self.offer(i, i);
            self.rx.w32(i * RX_SIZE, 0x5555_0000);
        }
        self.used.zero();
        self.status.zero();
        self.rx_at = 0;
        let (free, used, status) = (self.free.phys(), self.used.phys(), self.status.phys());
        fence(Ordering::SeqCst);
        if nine {
            self.inner_write(0xA0_9820, 0);
            self.inner_write(0xA0_980C, 0);
            for (at, v) in [(0xA0_8000, free), (0xA0_8100, used), (0xA0_8200, status)] {
                self.inner_write(at, v as u32);
                self.inner_write(at + 4, (v >> 32) as u32);
            }
            for at in [0xA0_8080, 0xA0_80C0, 0xA0_8180] {
                self.inner_write(at, 0);
            }
            // Buffers of 4 KB, 512 of them.
            self.inner_write(0xA0_9820, 1 << 31 | 4 << 16 | 3 << 24 | 1 << 26 | 9 << 20);
            self.inner_write(0xA0_9800, 3 | if self.model.integrated { 0 } else { 1 << 4 });
            self.inner_write(0xA0_980C, 1 | 1 << 16);
        } else {
            for o in [0x1C00, 0x1C08, 0x1C10, 0x1BCC, 0x1BC8] {
                self.w(o, 0);
            }
            self.w(0x1BC4, (free >> 8) as u32);
            self.w(0x1BC0, (status >> 4) as u32);
            self.w(0x1C00, 1 << 31 | 4 | 0x1000 | 0x11 << 4 | 8 << 20);
        }
        self.emptied(self.rx_n - 8);
    }

    /// Gives it the piece `piece` of memory in the place `i`, to leave there what arrives.
    fn offer(&self, i: usize, piece: usize) {
        let at = self.rx.phys() + (piece * RX_SIZE) as u64;
        if self.model.family == 9 {
            self.free.w64(i * 8, at | piece as u64 + 1);
        } else {
            self.free.w32(i * 4, (at >> 8) as u32);
        }
    }

    /// The places up to `i` are free again.
    fn emptied(&self, i: usize) {
        self.w(if self.model.family == 9 { 0x1C80 } else { 0x1BC8 }, i as u32);
    }

    /// Where our orders and frames will be.
    fn tx_ready(&mut self) {
        self.sizes.zero();
        for r in [&mut self.orders, &mut self.air] {
            (r.at, r.done) = (0, 0);
            r.tfd.zero();
        }
        self.inner_write(0xA0_2C10, 0);
        self.w(0x197C, (self.warm.phys() >> 4) as u32);
        for q in 0..QUEUES as u64 {
            let at = match q as usize {
                0 => self.orders.tfd.phys(),
                AIR => self.air.tfd.phys(),
                _ => self.idle.phys(),
            };
            let o = match q {
                0..=15 => 0x19D0 + 4 * q,
                16..=19 => 0x1BF0 + 4 * (q - 16),
                _ => 0x1B20 + 4 * (q - 20),
            };
            self.w(o, (at >> 8) as u32);
        }
        self.inner_set(0xA0_2DA8, 1 << 18 | 1);
    }

    /// Puts the pieces of a program where they go.
    fn send_program(&mut self, which: usize) -> Done {
        let list = self.programs[which].pieces.clone();
        let old = self.model.family == 7;
        if !old {
            self.inner_write(0xA0_30B4, 0x0101_0101);
            self.inner_write(0x300C, 1 << 24);
        }
        let mut parts = list.split(|p| matches!(p.0, SECOND | LATER));
        for second in [false, true] {
            let mut count = 1u32;
            for &(to, at, n) in parts.next().unwrap_or(&[]) {
                // The old ones only have something for the second processor by name.
                if old && second {
                    break;
                }
                for o in (0..n).step_by(CHUNK) {
                    let m = CHUNK.min(n - o);
                    self.piece.slice_mut(0, m).copy_from_slice(&self.fw[at + o..at + o + m]);
                    self.send_piece(to + o as u32, m)?;
                }
                if !old {
                    // It checks them one by one: it has to know which have arrived.
                    self.w(0x1AF0, self.r(0x1AF0) | count << if second { 16 } else { 0 });
                    count = count << 1 | 1;
                }
            }
            if !old {
                self.w(0x1AF0, if second { !0 } else { 0xFFFF });
            }
        }
        if old {
            self.w(RESET, 0);
        }
        Ok(())
    }

    fn send_piece(&self, to: u32, n: usize) -> Done {
        fence(Ordering::SeqCst);
        self.wake()?;
        let far = (0x4_0000..=0x5_7FFF).contains(&to);
        if far {
            self.inner_set(0xA0_1FF8, 1);
        }
        self.w(FH_INT, 3);
        self.w(INT, PIECE);
        let from = self.piece.phys();
        self.w(0x1E20, 0);
        self.w(0x19C8, to);
        self.w(0x1948, from as u32);
        self.w(0x194C, ((from >> 32) as u32 & 0xF) << 28 | n as u32);
        self.w(0x1E28, 1 << 20 | 1 << 12 | 3);
        self.w(0x1E20, 1 << 31 | 1 << 20);
        let t0 = timer::uptime_ms();
        let mut there = false;
        while !there && timer::uptime_ms() < t0 + 1000 {
            there = self.r(INT) & PIECE != 0 || self.r(FH_INT) & 3 != 0;
            delay_us(5);
        }
        self.w(FH_INT, 3);
        self.w(INT, PIECE);
        if far {
            self.inner_clear(0xA0_1FF8, 1);
        }
        if !there {
            serial_println!("[WIFI][ERR] un trozo del firmware no llega: {:#x}, {} B, INT {:#x} GP {:#x}", to, n, self.r(INT), self.r(GP));
            return Err("el firmware del Wi-Fi no arranca");
        }
        Ok(())
    }

    /// The table of queues, once the program runs.
    fn open_queues(&mut self) {
        self.table = self.inner_read(0xA0_2C00);
        let end = 0x7E0 + QUEUES as u32 * 2 & 0xFFFC;
        for a in (0x600..end).step_by(4) {
            self.memory_write(self.table + a, 0);
        }
        self.inner_write(0xA0_2C08, (self.sizes.phys() >> 10) as u32);
        self.inner_write(0xA0_2E44, 0);
        // The one for orders is opened by hand; the others, with an order.
        self.inner_write(0xA0_2E54, 0);
        self.inner_write(0xA0_2D0C, 1 << 19);
        self.inner_clear(0xA0_2E48, 1);
        self.w(0x460, 0);
        self.inner_write(0xA0_2C68, 0);
        self.memory_write(self.table + 0x600, 0);
        self.memory_write(self.table + 0x604, 64 | 64 << 16);
        self.inner_write(0xA0_2D0C, 1 << 3 | 7 | 1 << 4 | 0x017F_0000);
        self.inner_write(0xA0_2E54, 1);
        self.inner_write(0xA0_2C10, 0xFF);
        for c in 0..8 {
            self.w(0x1D00 + 0x20 * c, 1 << 31 | 8);
        }
        self.set(0x1E98, 2);
        if self.model.family == 7 {
            self.inner_clear(0x3010, 0x800);
        }
    }

    /// The part of the program that stays in our memory: the card brings and takes pages of it.
    fn lend_pages(&mut self) -> Done {
        let mut rest = self.programs[1].pieces.iter().skip_while(|p| p.0 != LATER).skip(1);
        let (Some(&(_, sign, sign_n)), Some(&(_, at, n))) = (rest.next(), rest.next()) else {
            return Err(DAMAGED);
        };
        if sign_n > 4096 || n < self.later {
            return Err(DAMAGED);
        }
        let blocks = self.later.div_ceil(32768);
        let last = (self.later - (blocks - 1) * 32768) / 4096;
        let mut o = order().w(&[1 << 9 | 1 << 8 | last as u32, 15, blocks as u32]);
        for i in 0..=blocks {
            let (from, m, size) = match i {
                0 => (sign, sign_n, 4096),
                _ => (at + (i - 1) * 32768, 32768.min(self.later - (i - 1) * 32768), 32768),
            };
            let mut d = DmaBuf::new(size, 4096).ok_or(MEMORY)?;
            d.slice_mut(0, m).copy_from_slice(&self.fw[from..from + m]);
            o = o.w(&[(d.phys() >> 12) as u32]);
            self.pages.push(d);
        }
        self.order(1, 0x4F, o.zeros((32 - blocks) * 4)).map(|_| ())
    }

    // ---- the first program ----

    /// Reads the notes of the card and has the radio adjusted.
    fn adjust(&mut self) -> Done {
        if self.model.family == 7 {
            self.order(0, 0x9B, order().w(&[1, 1 << 2 | 1 << 4]))?;
        }
        self.read_notes()?;
        self.order(0, 0x98, order().w(&[self.antennas.0]))?;
        self.radio(0)?;
        let t0 = timer::uptime_ms();
        loop {
            let Some(Said::Note { code, data, .. }) = self.wait_any(&[4, 0x6B], 3000) else {
                return Err("el Wi-Fi no termina de ajustarse");
            };
            if code == 4 {
                break;
            }
            let (kind, n) = (u16_at(&data, 0), u16_at(&data, 2) as usize);
            let Some(d) = data.get(4..4 + n) else { continue };
            // Kinds 4 and 5 come once for each group of channels.
            let group = if matches!(kind, 4 | 5) { u16_at(d, 0) } else { 0 };
            self.found.retain(|f| (f.0, f.1) != (kind, group));
            self.found.push((kind, group, d.to_vec()));
        }
        self.found.sort_by_key(|f| (f.0, f.1));
        serial_println!("[WIFI] radio ajustada en {} ms, {} tablas", timer::uptime_ms() - t0, self.found.len());
        if self.found.iter().any(|f| f.0 == 1) && self.found.iter().any(|f| f.0 == 2) {
            Ok(())
        } else {
            Err("el Wi-Fi no termina de ajustarse")
        }
    }

    /// What the radio is made of, and what to adjust with this program.
    fn radio(&mut self, which: usize) -> Done {
        let shared = if self.model.shared { 1 << 31 } else { 0 };
        let p = self.phy & !(0xF << 16 | 0xF << 20) | self.antennas.0 << 16 | self.antennas.1 << 20 | shared;
        let a = self.programs[which].adjust;
        self.order(0, 0x6A, order().w(&[p, a[0], a[1]])).map(|_| ())
    }

    /// One of the sections of its notes.
    fn notes(&mut self, section: u16) -> Done<Vec<u8>> {
        let mut out = Vec::new();
        while out.len() < 0x8000 {
            let a = self.order(0, 0x88, order().b(&[0, 0]).h(&[section, out.len() as u16, 2048]))?;
            let n = u16_at(&a, 2) as usize;
            if u16_at(&a, 6) != 0 || u16_at(&a, 0) as usize != out.len() || a.len() < 8 + n {
                break;
            }
            out.extend_from_slice(&a[8..8 + n]);
            if n < 2048 {
                break;
            }
        }
        Ok(out)
    }

    fn read_notes(&mut self) -> Done {
        const FIVES: [u8; 37] = {
            let mut l = [0; 37];
            let mut i = 0;
            while i < 37 {
                l[i] = if i < 28 { 36 + 4 * i as u8 } else { 149 + 4 * (i as u8 - 28) };
                i += 1;
            }
            l
        };
        let good = |m: &Mac| *m != [0; 6] && *m != [0xFF; 6] && m[0] & 1 == 0 && *m != [0x02, 0xCC, 0xAA, 0xFF, 0xEE, 0];
        let mut mac = [0; 6];
        let (list, first): (Vec<u8>, usize);
        if self.model.family == 7 {
            let hw = self.notes(0)?;
            if let Some(b) = hw.get(0x2A..0x30) {
                mac = [b[1], b[0], b[3], b[2], b[5], b[4]];
            }
            // One of them keeps its channels apart.
            (list, first) = if self.model.fw.starts_with("3168") { (self.notes(8)?, 0) } else { (self.notes(1)?, 0x40) };
            let fives = FIVES.iter().filter(|c| **c <= 64 || (100..=165).contains(*c));
            self.channels = (1..=14).chain(fives.copied()).enumerate().filter(|(i, _)| u16_at(&list, first + 2 * i) & 1 != 0).map(|(_, c)| c).collect();
        } else {
            if self.model.family == 9 {
                self.wake()?;
                for at in [0x388, 0x380] {
                    let (a, b) = (self.r(at).to_be_bytes(), self.r(at + 4).to_be_bytes());
                    let m = [a[0], a[1], a[2], a[3], b[2], b[3]];
                    if !good(&mac) {
                        mac = m;
                    }
                }
                self.rest();
            }
            if !good(&mac) {
                if let Some(b) = self.notes(11)?.get(2..8) {
                    mac.copy_from_slice(b);
                }
            }
            if !good(&mac) {
                self.wake()?;
                let (a, b) = (self.inner_read(0xA0_3080).to_be_bytes(), self.inner_read(0xA0_3084).to_be_bytes());
                self.rest();
                mac = [a[0], a[1], a[2], a[3], b[2], b[3]];
            }
            list = self.notes(3)?;
            self.channels = (1..=14).chain(FIVES).enumerate().filter(|(i, _)| u16_at(&list, 2 * i) & 1 != 0).map(|(_, c)| c).collect();
        }
        let mut have = (self.phy >> 16 & 0xF, self.phy >> 20 & 0xF);
        if self.model.family > 7 {
            let r = u32_at(&self.notes(12)?, 0);
            let both = |a: u32, b: u32| if a & b != 0 { a & b } else { a };
            have = (both(have.0, r >> 24 & 0xF), both(have.1, r >> 28));
        }
        self.antennas = (have.0.max(1), have.1.max(1));
        if !good(&mac) {
            return Err("la tarjeta Wi-Fi no tiene dirección");
        }
        if self.channels.is_empty() {
            return Err("el Wi-Fi no dice qué canales tiene");
        }
        self.mac = mac;
        Ok(())
    }

    // ---- the second program ----

    fn settle(&mut self) -> Done {
        let (tx, rx) = self.antennas;
        self.before = None;
        self.order(0, 0x98, order().w(&[tx]))?;
        // What the other one found out, in its order.
        let found = core::mem::take(&mut self.found);
        let mut r = Ok(());
        for (kind, _, d) in &found {
            r = r.and_then(|_| self.order(0, 0x6C, order().h(&[*kind, d.len() as u16]).b(d)).map(|_| ()));
        }
        self.found = found;
        r?;
        self.radio(1)?;
        // Shares the air with Bluetooth: the card decides at each moment who goes first.
        self.extra(0, 0x9B, order().w(&[1, 1 << 2 | 1 << 4]))?;
        if self.can(37) {
            self.extra(2, 1, order().w(&[!self.model.integrated as u32, self.model.latency]))?;
        }
        if self.can(12) {
            self.order(5, 0, order().w(&[0]))?;
        }
        // Somebody of the house, for looking around.
        self.open_queue(AUX, 1, 5)?;
        self.check(0, 0x18, self.station(1, false, [0; 6], 4, 1 << AUX, 0), 1)?;
        // The card looks after its own temperature.
        if self.can(75) {
            self.extra(4, 4, order().zeros(20))?;
        } else {
            self.extra(0, 0x7E, order().w(&[0]))?;
        }
        self.extra(0, 0x77, order().zeros(4))?;
        if self.can(1) {
            self.country(*b"ZZ", 0x10)?;
        }
        if self.can(2) {
            let n = self.channels.len().min(52);
            let flags = 1 | 1 << 3 | 0x7F << 8 & !(1 << 12) | 1 << 15 | 1 << 17 | (n as u32) << 26;
            let rates = 0xFFF | 0xFFF << 16;
            let o = order().w(&[flags, tx, rx, rates, 0, 0]).b(&[10, 110, 44, 90]).b(&self.mac).b(&[1, 0xF]);
            self.order(1, 0x0C, o.b(&self.channels[..n]).zeros(52 - n))?;
        }
        Ok(())
    }

    /// Whether the program says it has the ability number `n`.
    fn can(&self, n: u32) -> bool {
        pieces(&self.fw, 88).any(|(k, p)| k == 30 && u32_at(p, 0) == n / 32 && u32_at(p, 4) >> (n % 32) & 1 != 0)
    }
    /// Whether it uses the form number `n` of the orders.
    fn uses(&self, n: u32) -> bool {
        pieces(&self.fw, 88).any(|(k, p)| k == 29 && u32_at(p, 0) == n / 32 && u32_at(p, 4) >> (n % 32) & 1 != 0)
    }

    /// The rules of a country; "ZZ": those good everywhere.
    pub fn country(&mut self, c: [u8; 2], from: u8) -> Done {
        if !self.can(1) {
            return Ok(());
        }
        self.extra(0, 0xC8, order().h(&[u16::from_be_bytes(c)]).b(&[from, 0]).zeros(24))
    }

    // ---- orders ----

    /// An order it can live without. If the program stops there, the next start goes without it, and
    /// without the one before, that may be the one to blame.
    fn extra(&mut self, group: u8, code: u8, o: Order) -> Done {
        let this = (group, code);
        if self.skip.contains(&this) {
            return Ok(());
        }
        let r = self.order(group, code, o);
        let before = self.before.replace(this);
        if !self.dead {
            return Ok(());
        }
        for x in before.into_iter().chain([this]) {
            serial_println!("[WIFI] la próxima vez, sin la orden {:x}/{:02x}", x.0, x.1);
            self.skip.push(x);
        }
        r.map(|_| ())
    }

    fn order(&mut self, group: u8, code: u8, o: Order) -> Done<Vec<u8>> {
        if self.dead {
            return Err("el Wi-Fi se ha parado");
        }
        let i = self.orders.at as u8;
        let n = o.0.len();
        // Those of the first group, with a short heading.
        let h = order().b(&[code, group, i, 0]);
        let h = if group == 0 { h } else { h.h(&[n as u16]).b(&[0, 0]) };
        let all = h.b(&o.0).0;
        if all.len() > 4096 {
            return Err("orden demasiado larga");
        }
        (self.asked, self.answer) = (Some((i, code)), None);
        // The oldest may be sleeping, and not see it.
        let hold = self.model.family == 7;
        if hold {
            self.wake()?;
        }
        self.orders.put(&all, 20);
        self.w(0x460, self.orders.at as u32);
        let r = self.answered(group, code, n);
        if hold {
            self.rest();
        }
        r
    }

    fn answered(&mut self, group: u8, code: u8, n: usize) -> Done<Vec<u8>> {
        let t0 = timer::uptime_ms();
        let mut spins = 0;
        loop {
            self.listen();
            if let Some((good, data)) = self.answer.take() {
                if !good {
                    serial_println!("[WIFI][ERR] orden {:x}/{:02x} rechazada: {:02x?}", group, code, &data[..data.len().min(20)]);
                    return Err("el Wi-Fi rechaza una orden");
                }
                return Ok(data);
            }
            if self.dead || timer::uptime_ms() > t0 + 2000 {
                serial_println!("[WIFI][ERR] orden {:x}/{:02x} ({} B) sin respuesta", group, code, n);
                self.dead = true;
                return Err("el Wi-Fi no contesta");
            }
            spins += 1;
            if spins > 200 {
                thread::sleep_ms(1);
            } else {
                delay_us(2);
            }
        }
    }

    /// Order whose answer is a status that has to be `good`.
    fn check(&mut self, group: u8, code: u8, o: Order, good: u32) -> Done {
        let a = self.order(group, code, o)?;
        if a.len() >= 4 && u32_at(&a, 0) & 0xFF != good {
            serial_println!("[WIFI][ERR] orden {:x}/{:02x}: estado {:#x}", group, code, u32_at(&a, 0));
            return Err("el Wi-Fi rechaza una orden");
        }
        Ok(())
    }

    fn wait_any(&mut self, codes: &[u8], ms: u64) -> Option<Said> {
        let t0 = timer::uptime_ms();
        while timer::uptime_ms() < t0 + ms && !self.dead {
            self.listen();
            let at = self.inbox.iter().position(|s| matches!(s, Said::Note { group: 0, code, .. } if codes.contains(code)));
            if let Some(i) = at {
                return self.inbox.remove(i);
            }
            thread::sleep_ms(1);
        }
        None
    }
    fn wait_note(&mut self, code: u8, ms: u64) -> Option<Vec<u8>> {
        match self.wait_any(&[code], ms) {
            Some(Said::Note { data, .. }) => Some(data),
            _ => None,
        }
    }

    // ---- what arrives ----

    /// Takes out what the card has left. True if there was something.
    pub fn listen(&mut self) -> bool {
        if self.dead {
            return false;
        }
        let int = self.r(INT);
        if int == u32::MAX || int & DEAD != 0 {
            self.dead = true;
            self.epitaph(int);
            return false;
        }
        if int != 0 {
            self.w(INT, int);
            self.w(FH_INT, self.r(FH_INT));
        }
        fence(Ordering::SeqCst);
        let end = self.status.r32(0) as usize & 0xFFF & (self.rx_n - 1);
        if end == self.rx_at {
            return false;
        }
        while self.rx_at != end {
            // Which piece it has used: in the older ones, always the next.
            let mut piece = self.rx_at;
            if self.model.family == 9 {
                piece = (self.used.r32(self.rx_at * 4) & 0xFFF) as usize;
                if piece == 0 || piece > self.rx_n {
                    serial_println!("[WIFI][ERR] pieza de memoria {} desconocida", piece);
                    self.dead = true;
                    return false;
                }
                piece -= 1;
            }
            let at = piece * RX_SIZE;
            let mut o = 0;
            while o + 8 <= RX_SIZE {
                let len = self.rx.r32(at + o);
                let n = len as usize & 0x3FFF;
                if len == 0x5555_0000 || n < 4 || o + 4 + n > RX_SIZE {
                    break;
                }
                let p = self.rx.slice(at + o + 4, n);
                let (code, group, index, queue) = (p[0], p[1], p[2], p[3]);
                if (code, index, queue) == (0, 0, 0) {
                    break;
                }
                let data = p[4..].to_vec();
                self.packet(code, group, index, queue, data);
                o += (n + 4).next_multiple_of(64);
            }
            self.rx.w32(at, 0x5555_0000);
            self.offer(self.rx_at, piece);
            self.rx_at = (self.rx_at + 1) % self.rx_n;
        }
        fence(Ordering::SeqCst);
        // The places already emptied go back to it, in eights.
        self.emptied((end + self.rx_n - 1) % self.rx_n & !7);
        true
    }

    fn packet(&mut self, code: u8, group: u8, index: u8, queue: u8, data: Vec<u8>) {
        if queue & 0x80 == 0 && queue & 0x1F == 0 {
            // What answers an order carries its place; what the card says on its own may not be marked.
            if self.asked == Some((index, code)) {
                self.asked = None;
                self.answer = Some((group & 0x40 == 0, data));
                return;
            }
            if code == 2 && self.asked.is_some_and(|(_, c)| data.get(4) == Some(&c)) {
                self.asked = None;
                self.answer = Some((false, data));
                return;
            }
        } else if queue & 0x80 == 0 {
            if code == 0x1C && queue as usize & 0x1F == AIR {
                self.air.done = (index as usize + 1) % TX_N;
                let st = u16_at(&data, 36) as u8;
                if !matches!(st, 1 | 2) {
                    self.inbox.push_back(Said::Note { group: 0xFF, code, data: alloc::vec![st] });
                }
            }
            return;
        }
        match (group, code) {
            // Apart, in the older ones: about the frames that follow.
            (0 | 1, 0xC0) if data.len() >= 64 => {
                let level = data[28..30].iter().filter(|&&e| e != 0).min().map_or(-100, |&e| -(e.min(127) as i8));
                self.heard = (u32_at(&data, 4), u16_at(&data, 22) as u8, level);
            }
            (0 | 1, 0xC1) => {
                if let Some(f) = self.arrived(&data) {
                    self.inbox.push_back(f);
                }
            }
            (0 | 1, 2) => serial_println!("[WIFI][ERR] el firmware se queja: {:02x?}", &data[..data.len().min(12)]),
            // The end of a search has a name in each generation; out there, only one.
            (0 | 1, 0x6D | 0x0F) => self.inbox.push_back(Said::Note { group: 1, code: 0x0F, data }),
            (0 | 1, code) if self.inbox.len() < 1000 => self.inbox.push_back(Said::Note { group: 0, code, data }),
            (group, code) if self.inbox.len() < 1000 => self.inbox.push_back(Said::Note { group, code, data }),
            _ => {}
        }
    }

    /// A frame from the air: 48 bytes about it (4 in the older ones, and other 4 behind), and it.
    fn arrived(&mut self, d: &[u8]) -> Option<Said> {
        let nine = self.model.family == 9;
        let (size, n) = (if nine { 48 } else { 4 }, u16_at(d, 0) as usize);
        let mut f = d.get(size..size + n)?.to_vec();
        let status = u32_at(d, if nine { 12 } else { 4 + n });
        // Whole and without errors.
        if n < 24 || status & 3 != 3 {
            return None;
        }
        if nine && d[3] & 0x20 != 0 {
            let h = mlme::header(&f);
            if f.len() < h + 2 {
                return None;
            }
            f.drain(h..h + 2);
        }
        let (clock, channel, signal) = if nine {
            let level = d[32..34].iter().filter(|&&e| e != 0).min().map_or(-100, |&e| -(e.min(127) as i8));
            (u32_at(d, 36), d[34], level)
        } else {
            self.heard
        };
        let ours = f[10..16] == self.home && self.busy;
        let (data, secret) = self.seals.open(f, ours)?;
        Some(Said::Frame { data, channel, signal, clock, secret })
    }

    fn epitaph(&self, int: u32) {
        serial_println!("[WIFI][ERR] el firmware se ha parado (INT {:#x})", int);
        if int != u32::MAX && self.awake() {
            for (who, at) in ["inferior", "superior"].iter().zip(self.errors) {
                if at != 0 {
                    let v: Vec<u32> = (0..if at == self.errors[1] { 15 } else { 30 }).map(|i| self.memory(at + 4 * i)).collect();
                    serial_println!("[WIFI][ERR] parte {}: {:x?}", who, v);
                }
            }
            self.rest();
        }
    }

    // ---- networks ----

    /// Looks for networks (or for one that hides). Those found arrive as frames; at the end, note 1/0F.
    pub fn search(&mut self, name: Option<&[u8]>, calmly: bool) -> Done {
        let mut buf = order().b(&[0x40, 0, 0, 0]).b(&[0xFF; 6]).b(&self.mac).b(&[0xFF; 6]).b(&[0, 0, 0, 0]);
        let head = buf.0.len();
        buf = buf.b(&[1, 8]).b(&mlme::SLOW).b(&mlme::FAST[..4]).b(&[50, 4]).b(&mlme::FAST[4..]).b(&[3, 1, 0]);
        let two = buf.0.len();
        buf = buf.b(&[1, 8]).b(&mlme::FAST);
        let five = buf.0.len();
        let question = order()
            .h(&[0, head as u16, head as u16, (two - head) as u16, two as u16, (five - two) as u16, five as u16, 0])
            .b(&buf.0)
            .zeros(512 - five)
            .0;
        let n = name.unwrap_or(&[]);
        let n = &n[..n.len().min(32)];
        let names = if n.is_empty() { order().zeros(680) } else { order().b(&[0, n.len() as u8]).b(n).zeros(680 - 2 - n.len()) }.0;
        // With a connection going on, back to it every little while.
        let (out, home) = if calmly { (120, 30) } else { (0, 0) };
        let some = name.is_some();
        if self.can(2) {
            let ch = &self.channels[..self.channels.len().min(52)];
            let smart = self.uses(32);
            let flags = 1 << 2 | if some { 1 << 4 } else { 1 << 3 } | if smart { 1 << 13 } else { 1 << 10 };
            let mut o = order().w(&[0, 0, 6]).h(&[flags]).b(&[0, 0]);
            let budget = if some { 100 } else { 300 };
            o = if self.uses(42) {
                o.b(&[10, 0, 0, 2, 10, 2]).h(&[budget]).w(&[out, 0, home, 0, 6]).b(&[110, 0, 0, 0])
            } else if smart {
                o.b(&[10, 110, 44, 2, 10, 0]).h(&[budget]).w(&[out, 0, home, 0, 6])
            } else {
                o.b(&[90, 10, 110, 44]).w(&[out, home, 6])
            };
            o = o.b(&[0, ch.len() as u8, 0, 0]);
            for &c in ch {
                o = o.w(&[some as u32]).b(&[c, 1, 0, 0]);
            }
            o = o.zeros((52 - ch.len()) * 8).b(&[0, 0, 1, 0]).zeros(8).b(&question).b(&names);
            return self.order(1, 0x0D, o).map(|_| ());
        }
        let ch = &self.channels[..self.channels.len().min(40)];
        let (tx, rx) = self.antennas;
        let one = 1 << 14 << tx.trailing_zeros();
        let mut o = order().w(&[0]).b(&[ch.len() as u8, 10, 110, 44, 90, 0]).h(&[(rx << 1 | rx << 4 | rx << 7 | 1) as u16]);
        o = o.w(&[1 | if some { 1 << 2 } else { 1 << 1 } | 1 << 7, out, home]);
        o = o.w(&[(ch[0] <= 14) as u32, 1 << 2 | 1 << 6]);
        for rate in [10 | 1 << 9 | one, 13 | one] {
            o = o.w(&[1 << 13 | 1 << 12, rate]).b(&[1, 0, 0, 0]);
        }
        o = o.b(&names).w(&[6, 1, 0]).b(&[0, 0, 1, 1]).zeros(4).zeros(8);
        for &c in ch {
            o = o.w(&[1 << 28 | (some as u32) << 1]).h(&[c as u16, 1]).w(&[0]);
        }
        o = o.zeros((40 - ch.len()) * 12).b(&question);
        self.order(0, 0x51, o).map(|_| ())
    }

    /// Tells the card about the network it is going to join, and holds its channel for a while.
    pub fn tune(&mut self, b: &Bss) -> Done {
        self.busy = true;
        self.seals = Seals::new();
        self.home = b.bssid;
        self.number = 0;
        // The slowest rate everybody there must understand.
        let slowest = |must: u8| b.rates.iter().filter(|r| **r & must == must).map(|r| r & 0x7F).min();
        let r = slowest(0x80).or(slowest(0)).unwrap_or(0);
        self.rate = self.air_rate(if b.channel <= 14 || r > 11 { r } else { 12 });
        let (tx, rx) = self.antennas;
        let o = order().w(&[0, 1, 0, 0]).b(&[(b.channel <= 14) as u8, b.channel, 0, 0]);
        self.order(0, 8, o.w(&[tx, rx << 1 | 1 << 10 | 1 << 12, 0, 0]))?;
        self.mac_context(b, 1, None)?;
        self.check(0, 0x2B, order().w(&[0, 1, 0, !0, !0, 0]), 0)?;
        self.check(0, 0x18, self.station(0, false, b.bssid, 0, 0, 0), 1)?;
        self.open_queue(AIR, 0, 1)?;
        self.check(0, 0x18, self.station(0, true, b.bssid, 0, 1 << AIR, 0), 1)?;
        self.table_of_rates(b)?;
        let time = b.interval as u32 * 9;
        self.order(0, 0x29, order().w(&[0, 1, 0, 0, 500, 0, 1, time]).b(&[1, 0]).h(&[1 | 2 | 1 << 11]))?;
        // It says when it is there.
        self.wait_note(0x2A, 600);
        Ok(())
    }

    /// How the card writes a rate given in the units of the air.
    fn air_rate(&self, r: u8) -> u32 {
        let code = match r {
            2 => 10 | 1 << 9,
            4 => 20 | 1 << 9,
            11 => 55 | 1 << 9,
            22 => 110 | 1 << 9,
            12 => 13,
            18 => 15,
            24 => 5,
            36 => 7,
            48 => 9,
            72 => 11,
            96 => 1,
            108 => 3,
            _ => 13,
        };
        code | 1 << 14 << self.antennas.0.trailing_zeros()
    }

    /// Which rates to try, one after another, for each frame.
    fn table_of_rates(&mut self, b: &Bss) -> Done {
        let top = match b.signal {
            -62.. => 108,
            -70..=-63 => 72,
            -78..=-71 => 48,
            _ => 24,
        };
        let has = |r: u8| b.rates.iter().any(|x| x & 0x7F == r);
        let mut l: Vec<u8> = mlme::FAST.iter().chain(&mlme::SLOW).copied().filter(|r| has(*r) && *r <= top).collect();
        if b.channel > 14 {
            l.retain(|r| mlme::FAST.contains(r));
        }
        l.sort_by_key(|r| core::cmp::Reverse(*r));
        if l.is_empty() {
            l.push(if b.channel <= 14 { 2 } else { 12 });
        }
        // The first ones, twice; the last one, to the end.
        let steps: Vec<u32> = (0..16).map(|i| self.air_rate(l[(i / 2).min(l.len() - 1)])).collect();
        let one = 1 << self.antennas.0.trailing_zeros();
        let o = order().b(&[0, 0, 0, 0]).b(&[0, 0, one, self.antennas.0 as u8]).zeros(4).h(&[4000]).b(&[3, 1]).w(&[0]);
        self.order(0, 0x4E, o.w(&steps).w(&[0])).map(|_| ())
    }

    fn station(&self, id: u8, change: bool, addr: Mac, network: u32, queues: u32, number: u16) -> Order {
        let kinds = self.uses(30);
        let o = order()
            .b(&[change as u8, 0, 0xFF, 0xFF])
            .w(&[network])
            .b(&addr)
            .zeros(2)
            .b(&[id, if change && number == 0 { 1 << 7 } else { 0 }, 0, 0])
            .w(&[0, if id == 0 { 3 << 26 | 3 << 28 | 1 << 17 } else { 0 }])
            .zeros(4 + 2)
            // Four: one of the house.
            .b(&[0, if kinds && id == 1 { 4 } else { 0 }])
            .h(&[number, 0])
            .w(&[queues]);
        if kinds { o.zeros(4) } else { o }
    }

    fn open_queue(&mut self, queue: usize, station: u8, way: u8) -> Done {
        self.wake()?;
        self.w(0x460, (queue as u32) << 8);
        self.rest();
        self.order(0, 0x1D, order().b(&[0, station, 8, queue as u8, 1, 0, way, 64]).h(&[0, 0])).map(|_| ())
    }

    fn mac_context(&mut self, b: &Bss, action: u32, id: Option<u16>) -> Done {
        let at24 = b.channel <= 14;
        let must = |l: &[u8], floor: u32| {
            l.iter().enumerate().filter(|(_, r)| b.rates.contains(&(**r | 0x80))).fold(floor, |m, (i, _)| m | 1 << i)
        };
        // Those used to acknowledge: the ones everybody must have, and 6, 12 and 24 Mbit/s.
        let slow = if at24 { must(&mlme::SLOW, 1) } else { 0 };
        let fast = must(&mlme::FAST, 0b1_0101);
        let mut o = order()
            .w(&[0, action, 5, 0])
            .b(&self.mac)
            .zeros(2)
            .b(&b.bssid)
            .zeros(2)
            .w(&[slow, fast, if b.protect { 8 } else { 0 }, 0, if b.short_slot || !at24 { 16 } else { 0 }])
            // Groups come in; beacons too, until it is one of them.
            .w(&[1 << 2 | if id.is_none() { 1 << 6 } else { 0 }, 0]);
        // Background, normal, video and voice: 802.11's usual waits. The fifth place is not used.
        for (i, (min, max, wait, txop)) in [(15, 1023, 7, 0), (15, 1023, 3, 0), (7, 15, 2, 94), (3, 7, 2, 47)].into_iter().enumerate() {
            o = o.h(&[min, max]).b(&[wait, 1 << i]).h(&[txop * 32]);
        }
        o = o.zeros(8);
        let wait = b.dtim_count as u32 * b.interval as u32 * 1024;
        let (time, tsf) = if id.is_some() { (b.heard.wrapping_add(wait), b.tsf + wait as u64) } else { (0, 0) };
        o = o
            .w(&[id.is_some() as u32, time])
            .q(tsf)
            .w(&[b.interval as u32, 0, b.interval as u32 * b.dtim_period as u32, 0, 10, id.unwrap_or(0) as u32])
            .w(&[if id.is_some() { b.heard } else { 0 }])
            .zeros(4);
        debug_assert!(o.0.len() == 148);
        self.order(0, 0x28, o).map(|_| ())
    }

    /// The network has accepted us with number `id`.
    pub fn accepted(&mut self, b: &Bss, id: u16) -> Done {
        self.check(0, 0x18, self.station(0, true, b.bssid, 0, 1 << AIR, id), 1)?;
        self.mac_context(b, 2, Some(id))?;
        // All the time of the radio, for this network.
        let more = self.uses(38);
        let mut o = order();
        for i in 0..4 {
            o = o.w(&[if i == 0 { 0 } else { !0 }, if i == 0 { 128 } else { 0 }, 0]).zeros(if more { 4 } else { 0 });
        }
        self.order(0, 0x2C, o)?;
        self.extra(0, 0xD0, order().b(&[1, 0, 0, 1]).b(&b.bssid).zeros(2))?;
        // Always listening: no naps between beacons.
        self.extra(0, 0xA9, order().w(&[0]).h(&[0, 25]).zeros(32))
    }

    /// The keys do not go to the card: we close and open the frames.
    pub fn key(&mut self, k: &Key) -> Done {
        self.seals.set(k);
        Ok(())
    }

    pub fn room(&self) -> bool {
        self.air.waiting() < TX_N - 16
    }

    /// A frame to the air. `plain`: at the slowest rate, and before anything else; if not, the card
    /// chooses the rate. `seal`: closed with the key of the network.
    pub fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool {
        let h = mlme::header(f);
        if self.dead || !self.room() || f.len() < h || f.len() > 1800 {
            return false;
        }
        let counted = f[0] & 0x8C == 0x88;
        let mut f = f.to_vec();
        if counted {
            // The card only counts the others.
            f[22..24].copy_from_slice(&(self.number << 4).to_le_bytes());
            self.number = self.number.wrapping_add(1);
        }
        if seal {
            let Some(s) = self.seals.seal(&f) else { return false };
            f = s;
        }
        let pad = h.next_multiple_of(4) - h;
        let flags = if f[4] & 1 == 0 { 1 << 3 } else { 0 }
            | if counted { 0 } else { 1 << 13 }
            | if plain { 3 << 11 } else { 1 << 4 }
            | if pad > 0 { 1 << 20 } else { 0 };
        let help = (h as u16 / 2) << 8 | if pad > 0 { 1 << 13 } else { 0 };
        let i = self.air.at;
        // Where it leaves how many times it has tried: in this same order.
        let tries = self.air.next() + 12;
        let wait = match f[0] {
            0x00 | 0x20 => 3,
            _ if plain => 2,
            _ => 0,
        };
        let o = order()
            .b(&[0x1C, 0, i as u8, AIR as u8])
            .h(&[f.len() as u16, help])
            .w(&[flags, 0, if plain { self.rate } else { 0 }])
            .zeros(4 + 16 + 4)
            .w(&[!0, tries as u32])
            .b(&[(tries >> 32) as u8 & 0xF, 60, 15, if f[0] & 0x0C == 8 { 0 } else { 8 }])
            .h(&[wait, 0])
            .b(&f[..h])
            .zeros(pad);
        let head = o.0.len();
        let o = o.b(&f[h..]).0;
        // Its length in words, with what the card adds, for the one who shares out the air.
        let len = ((f.len() + 8).div_ceil(4) as u16).to_le_bytes();
        for i in [Some(i), (i < 64).then_some(i + TX_N)].into_iter().flatten() {
            self.sizes.slice_mut((AIR * SIZES + i) * 2, 2).copy_from_slice(&len);
        }
        self.air.put(&o, head);
        self.w(0x460, (AIR as u32) << 8 | self.air.at as u32);
        true
    }
}
