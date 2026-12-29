//! Intel Wi-Fi 6 chips of 2019-2024: AX200, AX201, AX210, AX211, AX411 and the 9560 that go with
//! them (Linux: iwlwifi, families 22000 and AX210). The card runs its own program, which it reads from memory by itself;
//! from then on everything is orders and answers through two rings.
//!
//! Plain 802.11a/g for now, up to 54 Mbit/s: it works with any access point.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::{Done, Said};
use super::mlme::{self, Bss, Key, Mac};
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, thread, timer};


// Registers.
const HW_IF: u64 = 0x00;
const INT: u64 = 0x08;
const INT_MASK: u64 = 0x0C;
const RESET: u64 = 0x20;
const GP: u64 = 0x24;
const NIC_READY: u32 = 1 << 22;
const LINK_PWR: u64 = 0x250;
const DEAD: u32 = 1 << 29 | 1 << 25;

const RX_N: usize = 512;
const RX_SIZE: usize = 4096;
const TX_N: usize = 256;
const SLOT: usize = 2048;
/// Where the pieces of its memory are, for the order that starts it.
const CONTEXT: usize = 24 + 24 + 16 + 16 + 48 + 64 + 3 * 64 * 8 + 64;

fn delay_us(us: u64) {
    let start = crate::io::rdtsc();
    while crate::io::rdtsc().wrapping_sub(start) < us * 6000 {
        core::hint::spin_loop();
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

/// Builds an order, field by field.
#[derive(Default)]
pub(super) struct Order(pub Vec<u8>);
impl Order {
    pub fn b(mut self, v: &[u8]) -> Self {
        self.0.extend_from_slice(v);
        self
    }
    pub fn h(self, v: &[u16]) -> Self {
        v.iter().fold(self, |s, v| s.b(&v.to_le_bytes()))
    }
    pub fn w(self, v: &[u32]) -> Self {
        v.iter().fold(self, |s, v| s.b(&v.to_le_bytes()))
    }
    pub fn q(self, v: u64) -> Self {
        self.b(&v.to_le_bytes())
    }
    pub fn zeros(mut self, n: usize) -> Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
}
pub(super) fn order() -> Order {
    Order::default()
}

struct Model {
    /// Of the AX210 family: another way to start, and other rings.
    new: bool,
    integrated: bool,
    /// How the processor it lives with wakes up.
    delay: u32,
    latency: u32,
    slow_crystal: bool,
}

fn model(id: u16) -> Option<(&'static str, Model)> {
    let m = |integrated, delay, latency, slow_crystal| Model { new: false, integrated, delay, latency, slow_crystal };
    let n = |integrated, delay, latency, slow_crystal| Model { new: true, integrated, delay, latency, slow_crystal };
    Some(match id {
        0x2725 => ("Intel AX210", n(true, 1, 500, false)),
        0x7AF0 | 0x7F70 => ("Intel AX211", n(true, 1, 500, false)),
        0x51F0 | 0x51F1 | 0x54F0 | 0x7A70 => ("Intel AX211", n(true, 2, 12000, true)),
        0x2723 => ("Intel AX200", m(false, 0, 0, false)),
        0x02F0 | 0x06F0 | 0x34F0 | 0x3DF0 | 0x4DF0 => ("Intel AX201", m(true, 1, 500, false)),
        0xA0F0 => ("Intel AX201", m(true, 3, 1820, false)),
        0x43F0 => ("Intel AX201", m(true, 2, 12000, true)),
        _ => return None,
    })
}

struct Ring {
    id: u32,
    tfd: DmaBuf,
    sizes: DmaBuf,
    bufs: DmaBuf,
    at: usize,
    /// First one the card has not finished with.
    done: usize,
}

impl Ring {
    fn new(id: u32) -> Option<Self> {
        Some(Self {
            id,
            tfd: DmaBuf::new(TX_N * 256, 4096)?,
            sizes: DmaBuf::new(2048, 2048)?,
            bufs: DmaBuf::new(TX_N * SLOT, 4096)?,
            at: 0,
            done: 0,
        })
    }
    fn waiting(&self) -> usize {
        (self.at + TX_N - self.done) % TX_N
    }
    /// Puts `parts` one after another in the next place, cut where the card wants them cut:
    /// the first 20 bytes, up to `head`, and the rest.
    fn put(&mut self, data: &[u8], head: usize) {
        let i = self.at;
        self.bufs.slice_mut(i * SLOT, data.len()).copy_from_slice(data);
        let base = self.bufs.phys() + (i * SLOT) as u64;
        let mut cuts = [(0, data.len().min(20)), (20, head), (head, data.len())];
        cuts[1].1 = head.min(data.len());
        let mut d = [0u8; 256];
        let mut n = 0;
        for (a, b) in cuts {
            if b > a {
                d[2 + n * 10..4 + n * 10].copy_from_slice(&((b - a) as u16).to_le_bytes());
                d[4 + n * 10..12 + n * 10].copy_from_slice(&(base + a as u64).to_le_bytes());
                n += 1;
            }
        }
        d[0] = n as u8;
        self.tfd.slice_mut(i * 256, 256).copy_from_slice(&d);
        self.at = (i + 1) % TX_N;
        fence(Ordering::SeqCst);
    }
}

pub struct Chip {
    base: u64,
    pub name: &'static str,
    model: Model,
    rev: u32,
    ltr: bool,
    fw: Vec<u8>,
    /// Pieces of the program: of the lower part, the upper part, and what it reads later.
    parts: [Vec<(usize, usize)>; 3],
    loaded: Vec<DmaBuf>,
    phy: u32,
    context: DmaBuf,
    /// The first loader and the data of the radio (AX210).
    first: DmaBuf,
    radio: Option<Vec<u8>>,
    more: Vec<DmaBuf>,
    free: DmaBuf,
    used: DmaBuf,
    status: DmaBuf,
    rx: DmaBuf,
    rx_at: usize,
    orders: Ring,
    air: Ring,
    pub inbox: VecDeque<Said>,
    /// Order waiting for its answer: place and code.
    asked: Option<(u8, u8)>,
    answer: Option<(bool, Vec<u8>)>,
    errors: [u32; 2],
    /// Orders it can live without that made it stop, and the last of those it took.
    skip: Vec<(u8, u8)>,
    before: Option<(u8, u8)>,
    pub mac: Mac,
    channels: Vec<u8>,
    antennas: (u32, u32),
    /// It already has a network inside: another one needs a fresh start.
    pub busy: bool,
    pub dead: bool,
    /// Counters of the last good frame: ours, and those for everybody.
    seen: [u64; 5],
    last: u16,
    rate: u32,
    /// Where it is in the PCI bus, and starts that failed in a row.
    place: (u8, u8, u8),
    fails: u8,
}

/// What an inner register says while its part of the card sleeps: not a value.
pub(super) fn asleep(v: u32) -> bool {
    v & !0xF == 0xA5A5_A5A0 || v & !0xF == 0x5A5A_5A50 || v == u32::MAX
}

/// The first card this driver knows, with its program.
pub fn find() -> Option<Done<Chip>> {
    let dev = pci::devices().into_iter().find(|d| d.vendor_id == 0x8086 && model(d.device_id).is_some())?;
    Some(open(dev))
}

pub fn known(vendor: u16, device: u16) -> bool {
    vendor == 0x8086 && model(device).is_some()
}

fn open(dev: pci::PciDevice) -> Done<Chip> {
    const MEMORY: &str = "falta memoria para el Wi-Fi";
    let (name, model) = model(dev.device_id).unwrap();
    let base = pci::open(&dev, 0, 0x4000).ok_or("la tarjeta Wi-Fi no responde")?;
    let mut ltr = false;
    unsafe {
        // No wires: it is asked. And no giving up on slow answers.
        let c = pci::read_config(dev.bus, dev.slot, dev.func, 4);
        pci::write_config(dev.bus, dev.slot, dev.func, 4, c & 0xFFFF | 1 << 10);
        let v = pci::read_config(dev.bus, dev.slot, dev.func, 0x40);
        pci::write_config(dev.bus, dev.slot, dev.func, 0x40, v & !0xFF00);
        let mut cap = (pci::read_config(dev.bus, dev.slot, dev.func, 0x34) & 0xFC) as u8;
        for _ in 0..48 {
            if cap < 0x40 {
                break;
            }
            let h = pci::read_config(dev.bus, dev.slot, dev.func, cap);
            if h & 0xFF == 0x10 {
                ltr = pci::read_config(dev.bus, dev.slot, dev.func, cap + 0x28) & 1 << 10 != 0;
                break;
            }
            cap = (h >> 8 & 0xFC) as u8;
        }
    }
    let read = |o: u64| unsafe { read_volatile((base + o) as *const u32) };
    let raw = read(0x28);
    if raw == u32::MAX {
        return Err("la tarjeta Wi-Fi no responde");
    }
    let rev = raw & 0xFFF0 | (raw & 3) << 2;
    let radio = read(0x9C) >> 12 & 0x1_FFFF;
    let kind = if model.new {
        let r = match radio & 0xFFF {
            0x10D if radio >> 16 & 1 != 0 => "gf4-a0",
            0x10D => "gf-a0",
            0x105 | 0x108 => "jf-b0",
            _ => "hr-b0",
        };
        format!("{}-{}", if rev >> 4 & 0xFFF == 0x42 { "ty-a0" } else { "so-a0" }, r)
    } else if model.integrated {
        // Which of the two radios is on the other side, and which version of the chip.
        let r = if matches!(radio & 0xFFF, 0x105 | 0x108) { "jf" } else { "hr" };
        let c = match rev {
            r if r >> 4 & 0xFFF == 0x35 => "QuZ-a0",
            0x338 => "Qu-c0",
            _ => "Qu-b0",
        };
        format!("{}-{}-b0", c, r)
    } else {
        String::from("cc-a0")
    };
    serial_println!("[WIFI] {} [8086:{:04x}] versión {:#x}, radio {:#x}: {}", name, dev.device_id, rev, radio, kind);
    let version = if model.new && !kind.contains("jf") { 72 } else { 77 };
    let fw = crate::firmware::load(&format!("iwlwifi-{}-{}.ucode", kind, version)).map_err(|_| "falta el firmware de este Wi-Fi")?;
    let extra = model.new.then(|| crate::firmware::load(&format!("iwlwifi-{}.pnvm", kind)).ok()).flatten();
    let new = model.new;
    let (parts, phy) = sections(&fw).ok_or("el firmware del Wi-Fi está dañado")?;
    let dma = |n, a| DmaBuf::new(n, a).ok_or(MEMORY);
    Ok(Chip {
        base,
        name,
        model,
        rev,
        ltr,
        fw,
        parts,
        loaded: Vec::new(),
        phy,
        context: dma(3 * 4096, 4096)?,
        first: dma(if new { 65536 } else { 16 }, 4096)?,
        radio: extra,
        more: Vec::new(),
        free: dma(RX_N * 16, 4096)?,
        used: dma(RX_N * 32, 4096)?,
        status: dma(64, 64)?,
        rx: dma(RX_N * RX_SIZE, 4096)?,
        rx_at: 0,
        orders: Ring::new(0).ok_or(MEMORY)?,
        air: Ring::new(1).ok_or(MEMORY)?,
        inbox: VecDeque::new(),
        asked: None,
        answer: None,
        errors: [0; 2],
        skip: Vec::new(),
        before: None,
        mac: [0; 6],
        channels: Vec::new(),
        antennas: (1, 1),
        busy: false,
        dead: true,
        seen: [0; 5],
        last: 0xFFFF,
        rate: 0,
        place: (dev.bus, dev.slot, dev.func),
        fails: 0,
    })
}

/// The pieces of the program that go to the card, and what it says of its radio.
fn sections(fw: &[u8]) -> Option<([Vec<(usize, usize)>; 3], u32)> {
    if fw.len() < 88 || u32_at(fw, 0) != 0 || u32_at(fw, 4) != 0x0A4C_5749 {
        return None;
    }
    let mut parts = [Vec::new(), Vec::new(), Vec::new()];
    let (mut at, mut which, mut phy) = (88, 0, 0);
    while at + 8 <= fw.len() {
        let (kind, n) = (u32_at(fw, at), u32_at(fw, at + 4) as usize);
        let b = fw.get(at + 8..at + 8 + n)?;
        match kind {
            19 if matches!(u32_at(b, 0), 0xFFFF_CCCC | 0xAAAA_BBBB) => which += 1,
            19 if n > 4 => parts.get_mut(which)?.push((at + 12, n - 4)),
            23 => phy = u32_at(b, 0),
            _ => {}
        }
        at += 8 + n.next_multiple_of(4);
    }
    (parts.iter().all(|p| !p.is_empty() && p.len() <= 64) && phy != 0).then_some((parts, phy))
}

/// The pieces of a file of the maker: kind and content.
pub(super) fn pieces(b: &[u8], mut at: usize) -> impl Iterator<Item = (u32, &[u8])> {
    core::iter::from_fn(move || {
        let (kind, n) = (u32_at(b, at), u32_at(b, at + 4) as usize);
        let p = b.get(at + 8..at + 8 + n).filter(|_| at + 8 <= b.len())?;
        at += 8 + n.next_multiple_of(4);
        Some((kind, p))
    })
}

/// Off and on again from the PCI side, for a card that does not start any other way.
pub(super) fn power_cycle((b, s, f): (u8, u8, u8)) {
    unsafe {
        let mut cap = (pci::read_config(b, s, f, 0x34) & 0xFC) as u8;
        for _ in 0..48 {
            if cap < 0x40 {
                return;
            }
            let h = pci::read_config(b, s, f, cap);
            if h & 0xFF == 1 {
                break;
            }
            cap = (h >> 8 & 0xFC) as u8;
        }
        if cap < 0x40 {
            return;
        }
        serial_println!("[WIFI] se apaga y enciende la tarjeta desde el bus");
        let keep = [0x04u8, 0x10, 0x14, 0x3C, 0x40].map(|o| (o, pci::read_config(b, s, f, o)));
        let pm = pci::read_config(b, s, f, cap + 4) & 0xFFFF & !0x8003;
        pci::write_config(b, s, f, cap + 4, pm | 3);
        thread::sleep_ms(20);
        pci::write_config(b, s, f, cap + 4, pm);
        thread::sleep_ms(20);
        // The addresses first, and then the permission to use them.
        for (o, v) in keep.into_iter().rev() {
            pci::write_config(b, s, f, o, if o == 4 { v & 0xFFFF } else { v });
        }
    }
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
    /// Where a register of its upper part is: they moved in the AX210.
    fn inner(&self, a: u32) -> u32 {
        3 << 24 | if self.model.new { a + 0x30_0000 & 0xFF_FFFF } else { a & 0xF_FFFF }
    }
    fn inner_read(&self, a: u32) -> u32 {
        self.w(0x448, self.inner(a));
        self.r(0x450)
    }
    fn inner_write(&self, a: u32, v: u32) {
        self.w(0x444, self.inner(a));
        self.w(0x44C, v);
    }
    fn memory(&self, a: u32) -> u32 {
        self.w(0x40C, a);
        self.r(0x41C)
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

    fn power(&self) -> Done {
        self.set(0x100, 0x0080_0000);
        self.set(0x240, 0xFFFF_0000);
        self.set(HW_IF, 0x0008_0000);
        self.set(0x3C, 2);
        self.set(GP, 4);
        if self.until(25, |s| s.r(GP) & 1 != 0) { Ok(()) } else { Err("el reloj de la tarjeta Wi-Fi no arranca") }
    }

    /// Everything off.
    pub fn stop(&mut self) {
        self.w(INT_MASK, 0);
        self.w(INT, !0);
        self.set(LINK_PWR, 1 << 31);
        self.set(HW_IF, 0x1800_0000);
        thread::sleep_ms(1);
        self.clear(LINK_PWR, 1 << 31);
        thread::sleep_ms(5);
        self.set(RESET, 0x200);
        self.until(1, |s| s.r(RESET) & 0x100 != 0);
        self.reset();
        self.clear(GP, 4);
        (self.dead, self.busy) = (true, false);
        self.loaded.clear();
        self.more.clear();
        self.inbox.clear();
        (self.asked, self.answer) = (None, None);
    }

    /// From nothing to a card that takes orders.
    pub fn start(&mut self) -> Done {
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
        self.stop();
        self.prepare()?;
        let p = self.inner_read(0xA0_3440);
        // Asleep it answers with a filler that also has that bit.
        if !self.model.new && !asleep(p) && p & 1 << 12 != 0 {
            let lock = self.inner_read(0xA0_4D00);
            if !asleep(lock) && lock & 1 << 12 != 0 {
                serial_println!("[WIFI] registro protegido: {:#x} {:#x}", p, lock);
            } else {
                self.inner_write(0xA0_3440, p & !(1 << 12));
            }
        }
        self.reset();
        // A reset lets go of the card: it has to be asked for again.
        self.prepare()?;
        if self.model.integrated && !self.model.new {
            self.set(GP, 4);
            delay_us(20);
            if !self.until(25, |s| s.r(GP) & 1 != 0) || !self.awake() {
                return Err("el reloj de la tarjeta Wi-Fi no arranca");
            }
            for (off, on) in [(0, 1 << 10), (0, 3), (1 << 10, 0)] {
                let v = self.inner_read(0xA0_3458);
                self.inner_write(0xA0_3458, v & !off | on);
                delay_us(20);
            }
            self.rest();
            self.reset();
            self.prepare()?;
        }
        self.power()?;
        if !self.awake() {
            return Err("la tarjeta Wi-Fi no despierta");
        }
        // It tells through its plain register, not through separate interrupts.
        self.inner_write(0xA0_5C00, 1 << 24);
        self.rest();
        if self.r(GP) & 0x0800_0000 == 0 {
            return Err("El Wi-Fi está apagado con una tecla o un interruptor del portátil");
        }
        for (o, v) in [(INT, !0), (INT_MASK, 0), (0x10, !0), (0x5C, 2), (0x5C, 4), (INT, !0)] {
            self.w(o, v);
        }
        self.power()?;
        // What the radio is: type, step and dash.
        let p = self.phy;
        let cfg = (self.rev >> 2 & 3) << 2 | self.rev & 3 | (p & 3) << 10 | (p >> 2 & 3) << 14 | (p >> 4 & 3) << 12;
        self.w(HW_IF, self.r(HW_IF) & !0xFF0F | cfg);
        unsafe { write_volatile((self.base + 4) as *mut u8, 0x40) };
        self.set(0xA8, 0x800F_FFFF);
        self.w(INT_MASK, 1 << 31 | DEAD | 1);
        self.load()?;
        self.talk()
    }

    fn load(&mut self) -> Done {
        for i in 0..RX_N {
            self.offer(i, i);
            self.rx.w32(i * RX_SIZE, 0x5555_0000);
        }
        self.used.zero();
        self.status.zero();
        self.rx_at = 0;
        for r in [&mut self.orders, &mut self.air] {
            (r.at, r.done) = (0, 0);
            r.tfd.zero();
            r.sizes.zero();
        }
        let mut places = [[0u64; 64]; 3];
        for (part, places) in self.parts.iter().zip(&mut places) {
            for (&(at, n), place) in part.iter().zip(places) {
                let mut d = DmaBuf::new(n, 4096).ok_or("falta memoria para el Wi-Fi")?;
                d.slice_mut(0, n).copy_from_slice(&self.fw[at..at + n]);
                *place = d.phys();
                self.loaded.push(d);
            }
        }
        if self.model.new {
            self.load_new(&places)?;
        } else {
            self.load_old(&places)?;
        }
        self.dead = false;
        self.errors = [0; 2];
        let t0 = timer::uptime_ms();
        while !self.alive() && timer::uptime_ms() < t0 + 1500 {
            thread::sleep_ms(1);
        }
        self.w(INT, 1);
        // Now it knows where to leave what arrives.
        self.emptied(8);
        let Some(a) = self.wait_note(0, 1, 2000) else {
            serial_println!("[WIFI][ERR] sin señal del firmware: INT {:#x} GP {:#x} estado {:#x}", self.r(INT), self.r(GP), self.status.r32(0));
            return Err("el firmware del Wi-Fi no arranca");
        };
        if a.len() >= 112 {
            self.errors = [u32_at(&a, 20), u32_at(&a, 108)];
        }
        if u16_at(&a, 0) != 0xCAFE {
            serial_println!("[WIFI][ERR] el firmware contesta {:#x}", u16_at(&a, 0));
            return Err("el firmware del Wi-Fi no arranca");
        }
        let kind = [u32_at(&a, 116), u32_at(&a, 120), u32_at(&a, 124)];
        if self.model.new && kind != [0; 3] {
            self.radio_data(kind)?;
        }
        Ok(())
    }

    fn alive(&self) -> bool {
        self.r(INT) & 1 != 0 || self.model.new && self.r(0x2808) & 1 != 0
    }

    /// Gives it the piece `piece` of memory in the place `i`, to leave there what arrives.
    fn offer(&self, i: usize, piece: usize) {
        let at = self.rx.phys() + (piece * RX_SIZE) as u64;
        if self.model.new {
            self.free.w32(i * 16, piece as u32 + 1);
            self.free.w32(i * 16 + 4, 0);
            self.free.w64(i * 16 + 8, at);
        } else {
            self.free.w64(i * 8, at | piece as u64 + 1);
        }
    }

    /// The places up to `i` are free again.
    fn emptied(&self, i: usize) {
        if self.model.new {
            self.w(0x460, 512 << 16 | i as u32);
        } else {
            self.w(0x1C80, i as u32);
        }
    }

    /// AX210: a small loader goes first, that reads the rest.
    fn load_new(&mut self, places: &[[u64; 64]; 3]) -> Done {
        // The second page: what the program reads while it starts.
        let mut s = order()
            .h(&[self.r(0x28) as u16, 0, (1660 / 4) as u16, 0])
            // Buffers of 4 KB; long descriptors.
            .w(&[1 << 16 | 1 << 17 | 3 << 18, 0])
            .zeros(32)
            .q(self.free.phys())
            .zeros(4 + 16 + 8 + 8 + 32);
        for i in [1, 0, 2] {
            s = places[i].iter().fold(s, |s, &p| s.q(p));
        }
        debug_assert!(s.0.len() == 1660);
        let at = self.context.phys();
        let c = order()
            .w(&[0, 0])
            .q(at + 8192)
            .q(self.status.phys())
            .q(at + 8192 + 2048)
            .q(at + 8192 + 3072)
            .zeros(8 + 4)
            .q(self.orders.tfd.phys())
            .q(self.used.phys())
            .h(&[5, 9])
            .zeros(16)
            .q(at + 4096)
            .w(&[1660, 0]);
        debug_assert!(c.0.len() == 104);
        self.context.zero();
        self.context.slice_mut(0, 104).copy_from_slice(&c.0);
        self.context.slice_mut(4096, 1660).copy_from_slice(&s.0);
        let first = pieces(&self.fw, 88).find(|p| p.0 == 52).map(|p| p.1).ok_or("el firmware del Wi-Fi está dañado")?;
        let n = first.len();
        if n > self.first.len() {
            return Err("el firmware del Wi-Fi está dañado");
        }
        self.first.slice_mut(0, n).copy_from_slice(first);
        fence(Ordering::SeqCst);
        for (to, v) in [(0x118, at), (0x120, self.first.phys())] {
            self.w(to, v as u32);
            self.w(to + 4, (v >> 32) as u32);
        }
        self.w(0x128, n as u32);
        self.set(HW_IF, 2);
        if !self.awake() {
            return Err("la tarjeta Wi-Fi no despierta");
        }
        self.w(0x2808, 2);
        self.inner_write(0xA0_5C44, 1);
        // It falls asleep halfway if nobody asks it anything.
        let t0 = timer::uptime_ms();
        while self.r(0x2808) & 2 == 0 && timer::uptime_ms() < t0 + 100 {
            self.r(0xDC);
        }
        self.rest();
        Ok(())
    }

    /// The numbers of the radio, that come apart: those for the card called `card`.
    fn radio_data(&mut self, card: [u32; 3]) -> Done {
        let mut found: Vec<&[u8]> = Vec::new();
        if let Some(f) = &self.radio {
            let ours = [(self.rev >> 4 & 0xFFF) as u16, (self.r(0x9C) >> 12 & 0xFFF) as u16];
            let (mut inside, mut fits) = (false, false);
            for (kind, p) in pieces(f, 0) {
                match kind {
                    64 => {
                        if inside && fits && !found.is_empty() {
                            break;
                        }
                        inside = [u32_at(p, 0), u32_at(p, 4), u32_at(p, 8)] == card;
                        fits = false;
                        found.clear();
                    }
                    58 if inside => fits |= [u16_at(p, 0), u16_at(p, 2)] == ours,
                    19 if inside && p.len() > 4 && u32_at(p, 0) != 0xDDDD_EEEE && found.len() < 64 => found.push(&p[4..]),
                    _ => {}
                }
            }
            if !(inside && fits) {
                found.clear();
            }
        }
        if found.is_empty() {
            serial_println!("[WIFI] sin datos de radio para {:x?}", card);
        } else {
            let total: usize = found.iter().map(|f| f.len()).sum();
            let memory = |n| DmaBuf::new(n, 4096).ok_or("falta memoria para el Wi-Fi");
            // In pieces with a list, or all together: the program says which.
            let apart = pieces(&self.fw, 88).any(|(k, p)| k == 30 && u32_at(p, 0) == 1 && u32_at(p, 4) & 1 != 0);
            let mut list = memory(if apart { 4096 } else { total })?;
            let mut at = 0;
            for (i, f) in found.iter().enumerate() {
                if apart {
                    let mut d = memory(f.len())?;
                    d.slice_mut(0, f.len()).copy_from_slice(f);
                    list.w64(i * 8, d.phys());
                    self.more.push(d);
                } else {
                    list.slice_mut(at, f.len()).copy_from_slice(f);
                    at += f.len();
                }
            }
            self.context.w64(4096 + 16, list.phys());
            self.context.w32(4096 + 24, total as u32);
            self.more.push(list);
            fence(Ordering::SeqCst);
        }
        if !self.awake() {
            return Err("la tarjeta Wi-Fi no despierta");
        }
        self.inner_write(0xA0_5C04, 1 << 20);
        self.rest();
        self.wait_note(0xC, 0xFE, 1000).map(|_| ()).ok_or("el Wi-Fi no acepta los datos de su radio")
    }

    fn load_old(&mut self, places: &[[u64; 64]; 3]) -> Done {
        // Long descriptors, 512 places for what arrives, of 4 KB.
        let mut c = order()
            .h(&[self.r(0x28) as u16, 0, (CONTEXT / 4) as u16, 0])
            .w(&[1 << 8 | 9 << 4 | 4 << 9, 0, 0, 0])
            .q(self.free.phys())
            .q(self.used.phys())
            .q(self.status.phys())
            .q(self.orders.tfd.phys())
            .b(&[5, 0, 0, 0, 0, 0, 0, 0])
            .zeros(16 + 48 + 64);
        // The upper part goes first here.
        for i in [1, 0, 2] {
            c = places[i].iter().fold(c, |c, &p| c.q(p));
        }
        let c = c.zeros(64).0;
        debug_assert!(c.len() == CONTEXT);
        self.context.slice_mut(0, c.len()).copy_from_slice(&c);
        fence(Ordering::SeqCst);
        let at = self.context.phys();
        self.w(0x40, at as u32);
        self.w(0x44, (at >> 32) as u32);
        if !self.awake() {
            return Err("la tarjeta Wi-Fi no despierta");
        }
        let ltr = 0x8000_8000 | 2 << 26 | 250 << 16 | 2 << 10 | 250;
        if self.model.integrated {
            self.inner_write(0xA0_348C, 0xF);
            self.inner_write(0xA0_3480, ltr);
        } else {
            self.w(0xD4, ltr);
        }
        self.inner_write(0xA0_5C44, 1);
        self.rest();
        Ok(())
    }

    /// The first orders.
    fn talk(&mut self) -> Done {
        self.order(2, 3, 0, order().w(&[2]))?;
        self.order(0xC, 0, 0, order().w(&[0]))?;
        if self.wait_note(0, 4, 3000).is_none() {
            return Err("el Wi-Fi no termina de ajustarse");
        }
        let nvm = self.order(0xC, 2, 0, order().w(&[0]))?;
        if nvm.len() < 28 + 51 * 4 {
            return Err("el Wi-Fi no dice qué canales tiene");
        }
        let fives = (36..=144).step_by(4).chain((149..=181).step_by(4));
        self.channels =
            (1..=14u8).chain(fives).enumerate().filter(|(i, _)| u32_at(&nvm, 28 + 4 * i) & 1 != 0).map(|(_, c)| c).collect();
        let some = |v: u32| if v & 3 == 0 { 1 } else { v & 3 };
        self.antennas = (some(u32_at(&nvm, 12) & self.phy >> 16), some(u32_at(&nvm, 16) & self.phy >> 20));
        self.read_mac()?;
        if !self.awake() {
            return Err("la tarjeta Wi-Fi no despierta");
        }
        let r = self.settle();
        self.rest();
        r?;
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

    fn read_mac(&mut self) -> Done {
        self.awake();
        for at in [0x388, 0x380] {
            let (a, b) = (self.r(at).to_be_bytes(), self.r(at + 4).to_be_bytes());
            let m = [a[0], a[1], a[2], a[3], b[2], b[3]];
            if m != [0; 6] && m[0] & 1 == 0 && m[..4] != [0x02, 0xCC, 0xAA, 0xFF] {
                self.mac = m;
                self.rest();
                return Ok(());
            }
        }
        self.rest();
        Err("la tarjeta Wi-Fi no tiene dirección")
    }

    fn settle(&mut self) -> Done {
        let (tx, rx) = self.antennas;
        self.before = None;
        self.extra(1, 0x98, order().w(&[tx]))?;
        // Shares the air with Bluetooth: the card decides at each moment who goes first.
        self.extra(1, 0x9B, order().w(&[1, 1 << 2 | 1 << 4]))?;
        let m = &self.model;
        let flags = if m.integrated { m.delay << 2 | (m.slow_crystal as u32) << 1 } else { 1 };
        let soc = order().w(&[flags, m.latency]);
        if self.can(37) {
            self.extra(2, 1, soc)?;
        }
        // A program that does not know this order stops: none of 2022 knows it any more.
        if self.can(12) {
            self.order(5, 0, 0, order().w(&[0]))?;
        }
        // Those that can do it by themselves must not be told.
        if self.ltr && !self.can(50) {
            self.extra(1, 0xEE, order().w(&[1]).zeros(28))?;
        }
        // The card looks after its own temperature.
        if self.can(75) {
            self.extra(4, 4, order().zeros(20))?;
        }
        self.extra(1, 0x77, order().zeros(4))?;
        self.country(*b"ZZ", 0x10)?;
        self.order(1, 0x0C, 0, order().w(&[0, tx, rx]))?;
        self.extra(1, 0xD2, order().zeros(60))
    }

    /// An order it can live without. If the program stops there, the next start goes without it, and
    /// without the one before, that may be the one to blame.
    fn extra(&mut self, group: u8, code: u8, o: Order) -> Done {
        let this = (group, code);
        if self.skip.contains(&this) {
            return Ok(());
        }
        let r = self.order(group, code, 0, o);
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

    /// Whether the program says it has the ability number `n`.
    fn can(&self, n: u32) -> bool {
        pieces(&self.fw, 88).any(|(k, p)| k == 30 && u32_at(p, 0) == n / 32 && u32_at(p, 4) >> (n % 32) & 1 != 0)
    }

    /// The rules of a country; "ZZ": those good everywhere.
    pub fn country(&mut self, c: [u8; 2], from: u8) -> Done {
        self.order(1, 0xC8, 0, order().h(&[u16::from_be_bytes(c)]).b(&[from, 0]).zeros(24)).map(|_| ())
    }

    // ---- orders ----

    /// Whether the program has that order: it carries the list of its own.
    fn knows(&self, group: u8, code: u8) -> bool {
        pieces(&self.fw, 88).any(|(k, p)| k == 48 && p.chunks_exact(4).any(|e| (e[1], e[0]) == (group, code)))
    }

    fn order(&mut self, group: u8, code: u8, version: u8, o: Order) -> Done<Vec<u8>> {
        if self.dead {
            return Err("el Wi-Fi se ha parado");
        }
        let i = self.orders.at;
        let n = o.0.len();
        let all = order().b(&[code, group, i as u8, 0]).h(&[n as u16]).b(&[0, version]).b(&o.0).0;
        if all.len() > SLOT {
            return Err("orden demasiado larga");
        }
        (self.asked, self.answer) = (Some((i as u8, code)), None);
        self.orders.put(&all, all.len());
        self.w(0x460, self.orders.at as u32);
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
        let a = self.order(group, code, 0, o)?;
        if a.len() >= 4 && u32_at(&a, 0) & 0xFF != good {
            serial_println!("[WIFI][ERR] orden {:x}/{:02x}: estado {:#x}", group, code, u32_at(&a, 0));
            return Err("el Wi-Fi rechaza una orden");
        }
        Ok(())
    }

    fn wait_note(&mut self, group: u8, code: u8, ms: u64) -> Option<Vec<u8>> {
        let t0 = timer::uptime_ms();
        while timer::uptime_ms() < t0 + ms && !self.dead {
            self.listen();
            let at = self.inbox.iter().position(|s| matches!(s, Said::Note { group: g, code: c, .. } if (*g, *c) == (group, code)));
            if let Some(Said::Note { data, .. }) = at.and_then(|i| self.inbox.remove(i)) {
                return Some(data);
            }
            thread::sleep_ms(1);
        }
        None
    }

    // ---- what arrives ----

    /// Takes out what the card has left. True if there was something.
    pub fn listen(&mut self) -> bool {
        if self.dead {
            return false;
        }
        let int = self.r(INT);
        if int == u32::MAX || int & DEAD != 0 || self.model.new && self.r(0x2808) & DEAD != 0 {
            self.dead = true;
            self.epitaph(int);
            return false;
        }
        if int != 0 {
            self.w(INT, int);
            self.w(0x10, self.r(0x10));
        }
        fence(Ordering::SeqCst);
        let end = self.status.r32(0) as usize & (RX_N - 1);
        if end == self.rx_at {
            return false;
        }
        while self.rx_at != end {
            // Which piece it has used.
            let piece = if self.model.new { self.used.r32(self.rx_at * 32 + 4) & 0xFFFF } else { self.used.r32(self.rx_at * 4) & 0xFFF };
            let piece = piece as usize;
            if piece == 0 || piece > RX_N {
                serial_println!("[WIFI][ERR] pieza de memoria {} desconocida", piece);
                self.dead = true;
                return false;
            }
            let piece = piece - 1;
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
                if self.model.new {
                    break;
                }
                o += (n + 4).next_multiple_of(64);
            }
            self.rx.w32(at, 0x5555_0000);
            self.offer(self.rx_at, piece);
            self.rx_at = (self.rx_at + 1) % RX_N;
        }
        fence(Ordering::SeqCst);
        // The places already emptied go back to it, in eights.
        self.emptied((end + RX_N - 1) % RX_N & !7);
        true
    }

    fn packet(&mut self, code: u8, group: u8, index: u8, queue: u8, data: Vec<u8>) {
        if queue == 0 {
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
            if code == 0x1C {
                self.air.done = (index as usize + 1) % TX_N;
                let st = u16_at(&data, 40) as u8;
                if !matches!(st, 1 | 2) {
                    self.inbox.push_back(Said::Note { group: 0xFF, code, data: alloc::vec![st] });
                }
            }
            return;
        }
        match (group, code) {
            (0 | 1, 0xC1) => {
                if let Some(f) = self.arrived(&data) {
                    self.inbox.push_back(f);
                }
            }
            (0 | 1, 2) => serial_println!("[WIFI][ERR] el firmware se queja: {:02x?}", &data[..data.len().min(12)]),
            (group, code) if self.inbox.len() < 1000 => self.inbox.push_back(Said::Note { group, code, data }),
            _ => {}
        }
    }

    /// A frame from the air: 48 bytes about it (64 in the AX210), and it.
    fn arrived(&mut self, d: &[u8]) -> Option<Said> {
        let status = u32_at(d, 12);
        // Whole and without errors.
        let (size, more) = if self.model.new { (64, 8) } else { (48, 0) };
        if d.len() < size + 24 || status & 3 != 3 {
            return None;
        }
        let mut f = d.get(size..size + u16_at(d, 0) as usize)?.to_vec();
        if f.len() < 24 {
            return None;
        }
        let closed = f[1] & 0x40 != 0;
        let sealed = status & 7 << 8 == 2 << 8;
        if d[3] & 0x20 != 0 {
            let h = mlme::header(&f) + if sealed { 8 } else { 0 };
            if f.len() < h + 2 {
                return None;
            }
            f.drain(h..h + 2);
        }
        let everybody = f[4] & 1 != 0;
        if closed {
            // The card has opened it and its signature is right.
            if !sealed || status & (1 << 11 | 1 << 6) != 1 << 11 | 1 << 6 {
                return None;
            }
            let (plain, count, key) = mlme::strip(&f)?;
            // An old one, sent again by somebody.
            let last = &mut self.seen[if everybody { 1 + key as usize } else { 0 }];
            if count <= *last {
                return None;
            }
            *last = count;
            f = plain;
        } else if !everybody && f[0] & 0x0C == 8 {
            let n = u16_at(&f, 22);
            if f[1] & 8 != 0 && n == self.last {
                return None;
            }
            self.last = n;
        }
        let level = d[32 + more..34 + more].iter().filter(|&&e| e != 0).min().map_or(-100, |&e| -(e.min(127) as i8));
        Some(Said::Frame { data: f, channel: d[34 + more], signal: level, clock: u32_at(d, 36 + more), secret: closed })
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
        let mut o = order().w(&[0, 6]);
        let flags = 1 << 1 | 1 << 2 | 1 << 7 | if name.is_none() { 1 << 11 } else { 0 };
        // With a connection going on, back to it every little while.
        let (out, budget) = if calmly { (120, 100) } else { (0, 300) };
        o = o.h(&[flags]).b(&[0, 0, 10, 10, 2, 8, 10, 0]).h(&[budget]).w(&[out, out, out, out, 6]).b(&[110, 110, 0, 0]);
        let ch = &self.channels[..self.channels.len().min(67)];
        o = o.b(&[1 << 5, ch.len() as u8, 10, 2]);
        for &c in ch {
            o = o.w(&[name.is_some() as u32]).b(&[c, (c <= 14) as u8, 1, 0]);
        }
        o = o.zeros((67 - ch.len()) * 8).b(&[0, 0, 1, 0]).zeros(8);
        o = o.h(&[0, head as u16, head as u16, (two - head) as u16, two as u16, (five - two) as u16, 0, 0, five as u16, 0]);
        o = o.b(&buf.0).zeros(512 - five).zeros(4);
        let n = name.unwrap_or(&[]);
        if !n.is_empty() {
            o = o.b(&[0, n.len() as u8]).b(n).zeros(32 - n.len());
        } else {
            o = o.zeros(34);
        }
        o = o.zeros(19 * 34 + 32 + 96);
        debug_assert!(o.0.len() == 1940);
        self.order(1, 0x0D, 0, o).map(|_| ())
    }

    /// Tells the card about the network it is going to join, and holds its channel for a while.
    pub fn tune(&mut self, b: &Bss) -> Done {
        self.busy = true;
        self.seen = [0; 5];
        self.last = 0xFFFF;
        // The slowest rate everybody there must understand.
        let slowest = |must: u8| b.rates.iter().filter(|r| **r & must == must).map(|r| r & 0x7F).min();
        let r = slowest(0x80).or(slowest(0)).unwrap_or(0);
        let place = |l: &[u8]| l.iter().position(|x| *x == r).map(|i| i as u32);
        self.rate = 1 << 14
            | match place(&mlme::SLOW).filter(|_| b.channel <= 14) {
                Some(i) => i,
                None => 1 << 8 | place(&mlme::FAST).unwrap_or(0),
            };
        let chains = self.antennas.1 << 1 | 1 << 10 | 1 << 12;
        self.order(1, 8, 0, order().w(&[0, 1, b.channel as u32]).b(&[(b.channel <= 14) as u8, 0, 0, 0]).zeros(16))?;
        self.order(5, 8, 2, order().w(&[0, chains]).zeros(24))?;
        self.mac_context(b, 1, None)?;
        self.check(1, 0x2B, order().w(&[0, 1, 0, !0, !0, 0, 0]), 0)?;
        self.check(1, 0x18, Self::station(Some(b.bssid)), 1)?;
        self.queue()?;
        let time = b.interval as u32 * 9;
        self.order(3, 5, 0, order().w(&[0, 1, 0, time, 0, 0])).map(|_| ())
    }

    fn station(new: Option<Mac>) -> Order {
        order()
            .b(&[new.is_none() as u8, 0, 0, 0])
            .w(&[0])
            .b(&new.unwrap_or([0; 6]))
            .zeros(2 + 4)
            .w(&[0, 3 << 26 | 3 << 28])
            .zeros(20)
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
            o = o.h(&[min, max]).b(&[wait, 2 << i]).h(&[txop * 32]);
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
        self.order(1, 0x28, 0, o).map(|_| ())
    }

    /// The ring for what goes to the air.
    fn queue(&mut self) -> Done {
        let (sizes, tfd) = (self.air.sizes.phys(), self.air.tfd.phys());
        let a = if self.knows(5, 0x17) {
            self.order(5, 0x17, 0, order().w(&[0, 1]).b(&[15, 0, 0, 0]).w(&[0, 5]).q(sizes).q(tfd))?
        } else {
            // The programs of the AX210 only have the order from before.
            self.order(1, 0x1D, 0, order().b(&[0, 15, 1, 0]).w(&[5]).q(sizes).q(tfd))?
        };
        if a.len() < 6 {
            return Err("el Wi-Fi rechaza una orden");
        }
        self.air.id = u16_at(&a, 0) as u32;
        let at = u16_at(&a, 4) as usize % TX_N;
        (self.air.at, self.air.done) = (at, at);
        Ok(())
    }

    /// The network has accepted us with number `id`.
    pub fn accepted(&mut self, b: &Bss, id: u16) -> Done {
        self.check(1, 0x18, Self::station(None), 1)?;
        self.mac_context(b, 2, Some(id))?;
        self.order(1, 0xD0, 0, order().b(&[1, 0, 0, 1]).b(&b.bssid).zeros(2))?;
        // Always listening: no naps between beacons.
        self.order(1, 0x77, 0, order().zeros(4))?;
        self.order(1, 0xA9, 0, order().w(&[0]).h(&[0, 25]).zeros(32))?;
        let all = mlme::SLOW.iter().chain(&mlme::FAST).enumerate();
        let rates = all.filter(|(_, r)| b.rates.iter().any(|x| x & 0x7F == **r)).fold(0u16, |m, (i, _)| m | 1 << i);
        self.order(5, 0xF, 0, order().zeros(6).b(&[1, 0]).h(&[0, rates]).zeros(12).h(&[2304, 0])).map(|_| ())
    }

    pub fn key(&mut self, k: &Key) -> Done {
        let flags = 2 | 8 | if k.group { (k.id as u16) << 8 | 1 << 14 } else { 0 };
        if k.group {
            let mut n = [0; 8];
            n[..6].copy_from_slice(&k.seq);
            self.seen[1 + k.id as usize] = u64::from_le_bytes(n);
        }
        let slot = if k.group { 1 + (k.id & 1) } else { 0 };
        let o = order().b(&[0, slot]).h(&[flags]).b(&k.key).zeros(16).b(&k.seq).zeros(10 + 24);
        self.check(1, 0x17, o, 1)
    }

    pub fn room(&self) -> bool {
        self.air.waiting() < TX_N - 16
    }

    /// A frame to the air. `plain`: as it is and at the slowest rate; if not, the card encrypts it
    /// and chooses the rate.
    pub fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool {
        let h = mlme::header(f);
        if self.dead || !self.room() || f.len() < h || f.len() > SLOT - 64 {
            return false;
        }
        let pad = h.next_multiple_of(4) - h;
        let flags = plain as u32 | if seal { 0 } else { 2 };
        let help = (h as u16 / 2) << 8 | if pad > 0 { 1 << 13 } else { 0 };
        let i = self.air.at;
        let o = order()
            .b(&[0x1C, 0, i as u8, self.air.id as u8 & 0x1F])
            .h(&[f.len() as u16]);
        let o = if self.model.new { o.h(&[flags as u16]).w(&[help as u32]) } else { o.h(&[help]).w(&[flags]) };
        let o = o
            .w(&[0, 0, if plain { self.rate } else { 0 }])
            .zeros(if self.model.new { 8 } else { 0 })
            .b(&f[..h])
            .zeros(pad);
        let head = o.0.len();
        let o = o.b(&f[h..]).0;
        let len = if self.model.new { f.len() } else { f.len().div_ceil(4) };
        // Its length (in words until the AX210), for the one who shares out the air. Three pieces: one block to read.
        self.air.sizes.slice_mut(i * 2, 2).copy_from_slice(&(len as u16).to_le_bytes());
        self.air.put(&o, head);
        self.w(0x460, self.air.id << 16 | self.air.at as u32);
        true
    }
}
