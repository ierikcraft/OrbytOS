//! Realtek Wi-Fi chips of 2016-2020 on PCI Express: RTL8723DE, RTL8821CE, RTL8822BE and RTL8822CE
//! (Linux: rtw88). The card runs a small program of its own, but the radio is set up from here, with the
//! numbers Realtek publishes for each chip (firmware/realtek/rtw*.tab, tools/make_rtw_tables.py).
//!
//! Plain 802.11a/g for now, up to 54 Mbit/s: it works with any access point. The encryption is
//! done here too, not in the card.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::base::{delay_us, low, u32_at, wide_awake, Seals};
use super::mlme::{self, Bss, Key, Mac};
use super::{Done, Said};
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, thread, timer};

#[path = "rtw23.rs"]
mod old;

const ALL: u32 = !0;
const RF: u32 = 0xF_FFFF;
/// Bytes that go before each thing sent, at most.
const TXD: usize = 48;
const TX_N: usize = 256;
const SLOT: usize = 2048;
const RX_N: usize = 256;
const RX_SIZE: usize = 0x2CD6;
const RX_STEP: usize = 12288;
/// Largest piece of its program sent in one go.
const PIECE: usize = 4096;
const MUTE: &str = "la tarjeta Wi-Fi Realtek no contesta";

#[derive(Clone, Copy, PartialEq)]
enum Id {
    D8723,
    C8821,
    B8822,
    C8822,
}
use Id::*;

struct Model {
    id: Id,
    name: &'static str,
    fw: &'static str,
    tab: &'static str,
    /// Pages of 128 bytes to send from, those kept for us, and those of the beam reports.
    pages: u16,
    ours: u16,
    beams: u16,
    /// Pages of the high, normal, low and extra queues.
    share: [u16; 4],
    power_bits: u8,
    /// Its fuses: how many bytes, how many at the end are not ours, and unfolded.
    fuses: (usize, usize, usize),
    mac_at: usize,
    /// Bytes that go before each thing sent.
    txd: usize,
    /// Where each radio is read and written.
    radio: ([u64; 2], [u64; 2]),
    quietest: u8,
    /// Steps of power in one of the fuses', and the most.
    step: i32,
    top: i32,
}

fn model(vendor: u16, device: u16) -> Option<Model> {
    let radio = ([0x2800, 0x2C00], [0xC90, 0xE90]);
    Some(match (vendor, device) {
        (0x10EC, 0xD723) => Model {
            id: D8723,
            name: "Realtek RTL8723DE",
            fw: "rtw8723d_fw.bin",
            tab: "rtw8723d.tab",
            pages: 256,
            ours: 8,
            beams: 0,
            share: [12, 2, 2, 0],
            power_bits: 0,
            fuses: (512, 97, 512),
            mac_at: 0xD0,
            txd: 40,
            radio: ([0; 2], [0x840, 0x844]),
            quietest: 0x20,
            step: 1,
            top: 0x3F,
        },
        (0x10EC, 0xB821 | 0xC821) => Model {
            id: C8821,
            name: "Realtek RTL8821CE",
            fw: "rtw8821c_fw.bin",
            tab: "rtw8821c.tab",
            pages: 512,
            ours: 8,
            beams: 0,
            share: [16, 16, 16, 14],
            power_bits: 0xD8,
            fuses: (512, 96, 512),
            mac_at: 0xD0,
            txd: TXD,
            radio,
            quietest: 0x1C,
            step: 1,
            top: 0x3F,
        },
        (0x10EC, 0xB822) => Model {
            id: B8822,
            name: "Realtek RTL8822BE",
            fw: "rtw8822b_fw.bin",
            tab: "rtw8822b.tab",
            pages: 2048,
            ours: 8,
            beams: 0,
            share: [64; 4],
            power_bits: 0xDC,
            fuses: (1024, 96, 768),
            mac_at: 0xD0,
            txd: TXD,
            radio,
            quietest: 0x1C,
            step: 1,
            top: 0x3F,
        },
        (0x10EC, 0xC822 | 0xC82F) => Model {
            id: C8822,
            name: "Realtek RTL8822CE",
            fw: "rtw8822c_fw.bin",
            tab: "rtw8822c.tab",
            pages: 2048,
            ours: 16,
            beams: 50,
            share: [64; 4],
            power_bits: 0xD8,
            fuses: (512, 124, 768),
            mac_at: 0x120,
            txd: TXD,
            radio: ([0x3C00, 0x4C00], [0x1808, 0x4108]),
            quietest: 0x20,
            step: 2,
            top: 0x7F,
        },
        _ => return None,
    })
}

pub fn known(vendor: u16, device: u16) -> bool {
    model(vendor, device).is_some()
}

// ---- the registers ----

#[derive(Clone, Copy)]
struct Regs(u64, u64);

impl Regs {
    fn r8(&self, at: u64) -> u8 {
        unsafe { read_volatile((self.0 + at) as *const u8) }
    }
    fn r16(&self, at: u64) -> u16 {
        unsafe { read_volatile((self.0 + at) as *const u16) }
    }
    fn r32(&self, at: u64) -> u32 {
        unsafe { read_volatile((self.0 + at) as *const u32) }
    }
    fn w8(&self, at: u64, v: u8) {
        unsafe { write_volatile((self.0 + at) as *mut u8, v) }
    }
    fn w16(&self, at: u64, v: u16) {
        unsafe { write_volatile((self.0 + at) as *mut u16, v) }
    }
    fn w32(&self, at: u64, v: u32) {
        unsafe { write_volatile((self.0 + at) as *mut u32, v) }
    }
    /// Clears `off` and sets `on`.
    fn c8(&self, at: u64, off: u8, on: u8) {
        self.w8(at, self.r8(at) & !off | on);
    }
    fn c32(&self, at: u64, off: u32, on: u32) {
        self.w32(at, self.r32(at) & !off | on);
    }
    /// The field `mask`, and changing only it.
    fn get(&self, at: u64, mask: u32) -> u32 {
        (self.r32(at) & mask) >> mask.trailing_zeros()
    }
    fn put(&self, at: u64, mask: u32, v: u32) {
        let v = v << mask.trailing_zeros() & mask;
        self.w32(at, if mask == ALL { v } else { self.r32(at) & !mask | v });
    }
    /// Waits up to 10 ms.
    fn wait(&self, at: u64, mask: u32, v: u32) -> bool {
        (0..1000).any(|_| self.get(at, mask) == v || { delay_us(10); false })
    }
    /// The unit that shares the air with Bluetooth has its own registers.
    fn shared(&self, at: u32) -> Option<u32> {
        self.wait(self.1, 1 << 29, 1).then(|| {
            self.w32(self.1, 0x800F_0000 | at);
            self.r32(self.1 + 8)
        })
    }
    fn set_shared(&self, at: u32, mask: u32, v: u32) -> bool {
        let old = if mask == ALL { Some(0) } else { self.shared(at) };
        let Some(old) = old.filter(|_| self.wait(self.1, 1 << 29, 1)) else { return false };
        self.w32(self.1 + 4, old & !mask | v << mask.trailing_zeros() & mask);
        self.w32(self.1, 0xC00F_0000 | at);
        true
    }
}

// ---- the rings ----

struct Ring {
    /// Register where it is told how far it is full (and says how far it is done).
    index: u64,
    list: DmaBuf,
    bufs: DmaBuf,
    at: usize,
}

impl Ring {
    fn new(index: u64) -> Done<Self> {
        Ok(Self { index, list: low(TX_N * 16)?, bufs: low(TX_N * SLOT)?, at: 0 })
    }
    fn waiting(&self, r: &Regs) -> usize {
        let done = (r.r32(self.index) >> 16) as usize & 0xFFF;
        (self.at + TX_N - done % TX_N) % TX_N
    }
}

/// Writes in a list where something to send is: what is said about it, and it.
fn place(list: &DmaBuf, i: usize, at: u64, head: usize, total: usize, beacon: bool) {
    let blocks = (total as u32 - 1) / 128 + 1 | (beacon as u32) << 15;
    list.w32(i * 16, head as u32 | blocks << 16);
    list.w32(i * 16 + 4, at as u32);
    list.w32(i * 16 + 8, (total - head) as u32);
    list.w32(i * 16 + 12, at as u32 + head as u32);
}

/// What the fuses of the card say about it.
#[derive(Default)]
struct Fuses {
    raw: Vec<u8>,
    map: Vec<u8>,
    crystal: u32,
    front: u8,
    package: u32,
    /// There is a Bluetooth beside it, and it uses the same antenna.
    blue: bool,
    one_antenna: bool,
    swing: [u8; 2],
}

struct Search {
    channels: Vec<u8>,
    next: usize,
    until: u64,
    name: Vec<u8>,
    /// Goes back to the network between one channel and the next.
    calm: bool,
    home: bool,
}

pub struct Chip {
    pub name: &'static str,
    pub mac: Mac,
    pub dead: bool,
    pub inbox: VecDeque<Said>,
    model: Model,
    r: Regs,
    tables: Vec<(u32, Vec<u8>)>,
    fw: Vec<u8>,
    fuses: Fuses,
    cut: u32,
    /// How many radios it has.
    radios: usize,
    data: Ring,
    talk: Ring,
    orders: Ring,
    beacon: DmaBuf,
    beacon_list: DmaBuf,
    unused: DmaBuf,
    rx_list: DmaBuf,
    rx: DmaBuf,
    rx_at: usize,
    tag: u32,
    boxes: u8,
    order_no: u16,
    seq: u16,
    channel: u8,
    /// Filter of the 802.11b transmitter as the tables leave it.
    filter: [u32; 3],
    /// Usual gains of the 802.11b receiver, to know the signal.
    gains: (i32, i32),
    joined: Option<Bss>,
    linked: bool,
    slowest: u8,
    seals: Seals,
    heard: u64,
    level: i32,
    next_care: u64,
    gain: u8,
    search: Option<Search>,
}

/// The first Realtek card there is, not started yet. `None` if there is none.
pub fn find() -> Option<Done<Chip>> {
    let (d, m) = pci::devices().into_iter().find_map(|d| model(d.vendor_id, d.device_id).map(|m| (d, m)))?;
    Some(Chip::new(&d, m))
}

const CHANNELS: [u8; 38] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132,
    136, 140, 144, 149, 153, 157, 161, 165,
];

/// Rates as the card numbers them.
fn rate_number(r: u8) -> Option<u8> {
    let r = r & 0x7F;
    let slow = mlme::SLOW.iter().position(|x| *x == r);
    slow.or(mlme::FAST.iter().position(|x| *x == r).map(|i| i + 4)).map(|i| i as u8)
}

impl Chip {
    fn new(d: &pci::PciDevice, model: Model) -> Done<Self> {
        let air = if model.id == D8723 { 0x7C0 } else { 0x1700 };
        let r = Regs(pci::open(d, 2, 0x10000).ok_or("no se ve la tarjeta Wi-Fi Realtek")?, air);
        wide_awake(d, model.id == C8821);
        let version = r.r32(0xF0);
        if version == ALL {
            return Err(MUTE);
        }
        let fw = crate::firmware::load(model.fw)?;
        let tab = crate::firmware::load(model.tab)?;
        let mut tables = Vec::new();
        let mut at = 8;
        while tab.starts_with(b"ORBYTRTW") && at + 8 <= tab.len() {
            let n = u32_at(&tab, at + 4) as usize;
            tables.push((u32_at(&tab, at), tab.get(at + 8..at + 8 + n).ok_or("datos del Wi-Fi estropeados")?.to_vec()));
            at += 8 + n;
        }
        if tables.is_empty() || fw.len() < 64 {
            return Err("datos del Wi-Fi estropeados");
        }
        let two = version & 1 << 27 != 0 && !matches!(model.id, C8821 | D8723);
        Ok(Self {
            name: model.name,
            mac: [0; 6],
            dead: true,
            inbox: VecDeque::new(),
            r,
            tables,
            fw,
            fuses: Fuses::default(),
            cut: version >> 12 & 15,
            radios: 1 + two as usize,
            data: Ring::new(0x3A8)?,
            talk: Ring::new(0x3B0)?,
            orders: Ring::new(0x132C)?,
            beacon: low(2 * PIECE)?,
            beacon_list: low(4096)?,
            unused: low(4096)?,
            rx_list: low(RX_N * 8)?,
            rx: low(RX_N * RX_STEP)?,
            rx_at: 0,
            tag: 0,
            boxes: 0,
            order_no: 0,
            seq: 0,
            channel: 0,
            filter: [0; 3],
            gains: (0, 0),
            joined: None,
            linked: false,
            slowest: 0,
            seals: Seals::new(),
            heard: 0,
            level: 0,
            next_care: 0,
            gain: 0x20,
            search: None,
            model,
        })
    }

    fn part(&self, id: u32) -> &[u8] {
        self.tables.iter().find(|t| t.0 == id).map_or(&[], |t| &t.1)
    }

    // ---- on and off ----

    pub fn stop(&mut self) {
        if !self.dead {
            // Nobody listens, and what is on its way ends.
            self.r.w32(0x608, 0);
            thread::sleep_ms(10);
            self.r.c32(0x300, 0, 0xF700_0000);
            self.r.w8(0x100, 0);
        }
        if self.r.r8(0x100) != 0xEA {
            let _ = self.steps(9);
        }
        self.dead = true;
        self.inbox.clear();
        self.joined = None;
        (self.linked, self.seals) = (false, Seals::new());
        self.search = None;
    }

    /// From nothing to a card that listens.
    pub fn start(&mut self) -> Done {
        self.stop();
        if self.r.r32(0xF0) == ALL {
            return Err(MUTE);
        }
        if self.fuses.map.is_empty() {
            self.rings();
            self.power()?;
            self.r.w8(0x1A0, 0xFD);
            self.load()?;
            self.read_fuses()?;
            let _ = self.steps(9);
        }
        self.rings();
        self.power()?;
        self.load()?;
        self.prepare()?;
        self.radio()?;
        self.rings_on();
        if self.model.id != D8723 {
            self.introduce()?;
        }
        self.share_air();
        // What it lets through: all for us, for all and for groups, with their signal.
        self.r.w32(0x608, 0xF410_400E);
        for (i, b) in self.mac.iter().enumerate() {
            self.r.w8(0x610 + i as u64, *b);
        }
        self.r.put(0x100, 3 << 16, 0);
        self.r.w8(0x550, 8);
        self.tune_to(1)?;
        self.set_gain(self.model.quietest);
        self.dead = false;
        self.next_care = 0;
        serial_println!(
            "[OK] {}: revisión {}, {} radio(s), antena {}, {}",
            self.name,
            (b'A' + self.cut as u8) as char,
            self.radios,
            self.fuses.front,
            if self.fuses.one_antenna { "compartida con Bluetooth" } else { "propia" }
        );
        Ok(())
    }

    /// Follows a list of steps of the tables.
    fn steps(&self, list: u32) -> Done {
        let r = &self.r;
        for s in self.part(list).chunks_exact(8) {
            let (a, b) = (u32_at(s, 0), u32_at(s, 4));
            if a >> 24 & 1 << self.cut == 0 {
                continue;
            }
            let (at, mask, v) = (a as u64 & 0xFFFF, b as u8, (b >> 8) as u8);
            match a >> 16 & 3 {
                0 => {
                    r.c8(at, mask, v & mask);
                    continue;
                }
                2 => {
                    thread::sleep_ms(1);
                    continue;
                }
                _ => {}
            }
            let ready = || (0..4000).any(|_| r.r8(at) & mask == v & mask || { delay_us(50); false });
            if !ready() {
                // It may have been asleep: a push.
                if self.model.id == D8723 {
                    r.c8(4, 8, 0);
                }
                r.c8(4, 0, 8);
                r.c8(4, 8, 0);
                if self.model.id == D8723 {
                    r.c8(4, 0, 8);
                }
                if !ready() {
                    return Err("la tarjeta Wi-Fi Realtek no se enciende");
                }
            }
        }
        Ok(())
    }

    fn before_power(&self) {
        let r = &self.r;
        if self.model.id == D8723 {
            return self.before_power_23();
        }
        r.w8(0x1C, 0);
        r.c32(0x74, 0, 0x100);
        r.c32(0x64, 0, 0x3000_0000);
        r.c32(0x4C, 0x600_0000, 0);
        r.c32(0x40, 0, 4);
        r.c8(2, 3, 0);
        r.c8(0x1F, 7, 0);
        r.c32(0xEC, 0x700_0000, 0);
    }

    fn power(&mut self) -> Done {
        let r = self.r;
        self.before_power();
        if self.model.id != D8723 && r.r16(0x80) == 0xC078 {
            // Its program is still there, maybe asleep.
            r.w8(0x3D9, !r.r8(0x3D9) & 0x80);
        }
        if r.r8(0x100) != 0xEA {
            let _ = self.steps(9);
            self.before_power();
        }
        self.steps(8)?;
        if self.model.id == D8723 {
            self.after_power_23();
            return Ok(());
        }
        r.c32(0x1080, 0, 0x1_0100);
        r.c8(3, 0, self.model.power_bits);
        r.w8(0x1103, r.r8(0x1103) & 0xF0 | 0x0C);
        let c = r.r32(0x80);
        if c & 0x10_0000 != 0 {
            r.w32(0x80, c & !0x10_0000);
            r.c32(0x40, 0x8_0000, 0);
        }
        // It is looked at, it does not call.
        for at in [0xB0, 0xB8, 0x10B8] {
            r.w32(at, 0);
        }
        Ok(())
    }

    /// Where the rings are, all empty.
    fn rings(&mut self) {
        let r = self.r;
        r.c8(0x303, 0, 0xF7);
        r.w32(0x308, self.beacon_list.phys() as u32);
        self.orders.at = 0;
        if self.model.id != D8723 {
            r.w16(0x1328, TX_N as u16);
            r.w32(0x1320, self.orders.list.phys() as u32);
        }
        for (ring, len, base) in [(&mut self.data, 0x388, 0x328), (&mut self.talk, 0x380, 0x310)] {
            ring.at = 0;
            r.w16(len, TX_N as u16);
            r.w32(base, ring.list.phys() as u32);
        }
        for (len, base) in [(0x38A, 0x330), (0x384, 0x318), (0x386, 0x320), (0x38C, 0x340)] {
            r.w16(len, TX_N as u16);
            r.w32(base, self.unused.phys() as u32);
        }
        for i in 0..RX_N {
            self.rx_list.w32(i * 8, RX_SIZE as u32);
            self.rx_list.w32(i * 8 + 4, (self.rx.phys() + (i * RX_STEP) as u64) as u32);
        }
        fence(Ordering::SeqCst);
        r.w16(0x382, RX_N as u16);
        r.w32(0x338, self.rx_list.phys() as u32);
        r.w32(0x39C, ALL);
        if self.model.id != D8723 {
            r.c32(0x1330, 0, 0x1_0100);
        }
        (self.rx_at, self.tag) = (0, 0);
        r.c32(0x300, 0, 0x10_8000);
        (self.boxes, self.order_no) = (0, 0);
    }

    fn rings_on(&mut self) {
        self.rings();
        self.r.c8(0x303, 0xF7, 0);
    }

    // ---- its program ----

    /// Leaves `data` in the memory of the card from which it sends, at `page`.
    fn leave(&mut self, page: u16, data: &[u8]) -> Done {
        let r = self.r;
        let old = (r.r8(0x550), r.r8(0x101), r.r8(0x422));
        r.w16(0x204, page & 0xFFF | 0x8000);
        r.w8(0x101, old.1 | 1);
        r.w8(0x550, old.0 & !8 | 0x10);
        r.w8(0x422, old.2 & !0x40);
        let mut d = [0u32; 12];
        d[0] = data.len() as u32 | (TXD as u32) << 16 | 1 << 26 | 1 << 31;
        d[1] = 16 << 8;
        d[3] = 1 << 8;
        d[8] = 1 << 15;
        let head = self.sign(d);
        self.beacon.slice_mut(0, TXD).copy_from_slice(&head);
        self.beacon.slice_mut(TXD, data.len()).copy_from_slice(data);
        place(&self.beacon_list, 0, self.beacon.phys(), TXD, TXD + data.len(), true);
        fence(Ordering::SeqCst);
        r.c8(0x383, 0, 0x10);
        let ok = r.wait(0x204, 0x8000, 1);
        r.w16(0x204, self.first_kept() | 0x8000);
        r.w8(0x550, old.0);
        r.w8(0x422, old.2);
        r.w8(0x101, old.1);
        ok.then_some(()).ok_or("la tarjeta Wi-Fi Realtek no recoge su firmware")
    }

    /// First of the pages that are not for sending.
    fn first_kept(&self) -> u16 {
        let m = &self.model;
        m.pages - (m.ours + 0x18 + 8 + 8 + 4 + m.beams)
    }

    /// What goes before each thing sent, with its sum.
    fn sign(&self, mut d: [u32; 12]) -> [u8; TXD] {
        d[7] &= 0xFFFF_0000;
        let n = if self.model.id == C8822 { 12 } else { 8 };
        let x = d[..n].iter().fold(0, |x, w| x ^ w);
        let x = x ^ x >> 16;
        d[7] |= if self.model.id == D8723 { !x } else { x } & 0xFFFF;
        let mut out = [0; TXD];
        out.chunks_exact_mut(4).zip(d).for_each(|(o, w)| o.copy_from_slice(&w.to_le_bytes()));
        out
    }

    fn load(&mut self) -> Done {
        if self.model.id == D8723 {
            return self.load_23();
        }
        let r = self.r;
        let air = r.shared(0x38).ok_or(MUTE)?;
        // Its processor stops.
        r.c8(3, 4, 0);
        r.c8(0x1D, 1, 0);
        let old = (r.r8(0x10D), r.r8(0x100), r.r16(0x230), r.r32(0x22C) | 1 << 31, r.r8(0x550));
        r.w8(0x10D, 3 << 6);
        r.w8(0x100, 5);
        r.w32(0x1330, 1 << 31);
        r.w16(0x230, 0x200);
        r.w32(0x22C, old.3);
        r.w8(0x550, old.4 & !8 | 0x10);
        r.c8(0x1082, 1, 0);
        r.c8(9, 0x40, 0);
        r.c8(0x1082, 0, 1);
        r.c8(9, 0, 0x40);
        r.w16(0x80, r.r16(0x80) & 0x3800 | 1);
        let done = self.load_parts();
        if let Err(e) = done {
            r.c8(0x80, 1, 0);
            r.c8(3, 0, 4);
            return Err(e);
        }
        r.w8(0x10D, old.0);
        r.w8(0x100, old.1);
        r.w32(0x1330, 1 << 31);
        r.w16(0x230, old.2);
        r.w32(0x22C, old.3);
        r.w8(0x550, old.4);
        r.w32(0x210, 4);
        let c = r.r16(0x80);
        if c & 0x50 == 0x50 {
            r.w16(0x80, (c | 0x4000) & !1);
        }
        r.c8(0x1D, 0, 1);
        r.c8(3, 0, 4);
        r.set_shared(0x38, ALL, air);
        if !(0..100).any(|_| r.wait(0x80, 0xCFFF, 0xC078)) {
            serial_println!("[WIFI][ERR] el firmware no arranca: {:#x}, {:#x}", r.r32(0x80), r.r32(0x10FC));
            return Err("el firmware de la tarjeta Wi-Fi no arranca");
        }
        self.rings();
        if self.model.id == C8821 {
            // The Bluetooth beside it comes back if the start left it behind.
            self.ask(0xD1 | 1 << 8, 0);
        }
        Ok(())
    }

    fn load_parts(&mut self) -> Done {
        let fw = core::mem::take(&mut self.fw);
        let w = |at| u32_at(&fw, at);
        let extra = if w(0x18) & 1 << 4 != 0 { w(0x34) as usize + 8 } else { 0 };
        let mut at = 64;
        let mut out = Ok(());
        for (to, n) in [(w(0x20), w(0x24) as usize + 8), (w(0x3C), w(0x30) as usize + 8), (w(0x38), extra)] {
            if n > 0 {
                out = match fw.get(at..at + n) {
                    Some(d) => self.load_part(to & !(1 << 31), d),
                    None => Err("el firmware de la tarjeta Wi-Fi está estropeado"),
                };
                at += n;
            }
            if out.is_err() {
                break;
            }
        }
        self.fw = fw;
        out
    }

    fn load_part(&mut self, to: u32, d: &[u8]) -> Done {
        let r = self.r;
        r.c32(0x1208, 0, 0x200_0000);
        for (i, p) in d.chunks(PIECE).enumerate() {
            self.leave(0, p)?;
            let idle = || r.wait(0x1208, 1 << 31, 0);
            if !idle() {
                return Err(MUTE);
            }
            r.w32(0x1200, 0x1878_0000 + TXD as u32);
            r.w32(0x1204, to + (i * PIECE) as u32);
            r.w32(0x1208, 0xA000_0000 | p.len() as u32 | if i > 0 { 1 << 24 } else { 0 });
            if !idle() {
                return Err(MUTE);
            }
        }
        let (read, good) = if to < 0x20_0000 { (8, 0x10) } else { (0x20, 0x40) };
        let ok = r.r32(0x1208) & 0x800_0000 == 0;
        r.c8(0x80, good, read | if ok { good } else { 0 });
        ok.then_some(()).ok_or("el firmware de la tarjeta Wi-Fi ha llegado mal")
    }

    // ---- what it says about itself ----

    fn read_fuses(&mut self) -> Done {
        let r = self.r;
        let (size, kept, len) = self.model.fuses;
        let old = self.model.id == D8723;
        if old {
            // They are asked for.
            r.w8(0xCF, 0x69);
            r.w16(2, r.r16(2) | 0x1000);
            r.w16(8, r.r16(8) | 0x22);
        }
        r.put(0x34, 0x300, 0);
        if self.model.id == C8822 {
            r.c8(0x29, 1, 0);
        } else {
            r.c8(0x37, 0x80, 0);
        }
        let mut raw = Vec::with_capacity(size);
        let c = r.r32(0x30) & !(1 << 31 | 0x3_FFFF);
        for i in 0..size as u32 {
            r.w32(0x30, c | i << 8);
            if !r.wait(0x30, 1 << 31, 1) {
                return Err("no se leen los datos de la tarjeta Wi-Fi");
            }
            raw.push(r.r32(0x30) as u8);
        }
        if old {
            r.w8(0xCF, 0);
        }
        let mut map = alloc::vec![0xFF; len];
        let mut at = 0;
        while at + 1 < size - kept {
            let (a, b) = (raw[at], raw[at + 1]);
            let two = a & 0x1F == 0x0F;
            if a == 0xFF || two && b == 0xFF {
                break;
            }
            let (block, words) = if two { ((b & 0xF0) as usize >> 1 | a as usize >> 5, b) } else { (a as usize >> 4, a) };
            at += 1 + two as usize;
            for i in 0..4 {
                if words & 1 << i == 0 {
                    let to = block * 8 + i * 2;
                    if at + 2 > size - kept || to + 2 > len {
                        return Err("los datos de la tarjeta Wi-Fi están estropeados");
                    }
                    map[to..to + 2].copy_from_slice(&raw[at..at + 2]);
                    at += 2;
                }
            }
        }
        // What its program has found out: how many antennas it may use.
        if r.r8(0x1A0) == 0x19 && self.radios == 2 && r.r8(0x1A8) >> 5 == 1 {
            self.radios = 1;
        }
        r.w8(0x1A0, 0);
        let or0 = |v: u8| if v == 0xFF { 0 } else { v };
        let id = self.model.id;
        let front = if old {
            0
        } else if id == C8821 { or0(map[0xCA]) & 0x1F } else { map[0xCA] };
        let f = Fuses {
            crystal: if old && map[0xB9] == 0xFF { 0x20 } else { or0(map[0xB9]) } as u32 & if id == C8822 { 0x7F } else { 0x3F },
            front,
            package: if id == C8821 && map[0xCA] != 0xFF && map[0xCA] & 0x20 != 0 { 1 } else { 15 },
            blue: map[0xC1] & 0xE0 == 0x20 || old && map[0xC1] == 0xFF,
            one_antenna: map[0xC3] & 1 != 0,
            swing: [or0(map[0xC6]), or0(map[0xC7])],
            raw,
            map,
        };
        let m: Mac = f.map[self.model.mac_at..self.model.mac_at + 6].try_into().unwrap();
        self.mac = m;
        if m == [0xFF; 6] || m == [0; 6] || m[0] & 1 != 0 {
            // It has none: one of our own, the same until the next start.
            let mut x = [0; 6];
            crate::random::fill(&mut x);
            x[0] = x[0] & 0xFC | 2;
            self.mac = x;
        }
        self.fuses = f;
        Ok(())
    }

    /// Which list of powers goes with the parts around the chip.
    fn sets(&self) -> (u32, u32) {
        match (self.model.id, self.fuses.front) {
            (B8822, 3) => (3, 0),
            (B8822, 5) => (5, 5),
            (B8822, _) => (2, 2),
            (C8822, 5) => (0, 5),
            _ => (0, 0),
        }
    }

    // ---- getting ready ----

    fn prepare(&mut self) -> Done {
        if self.model.id == D8723 {
            return self.prepare_23();
        }
        let r = self.r;
        let m = &self.model;
        // Voice and video go by the normal way, the rest by the low one, and the talk by the extra.
        r.w16(0x10C, 2 << 4 | 2 << 6 | 1 << 8 | 1 << 10 | 3 << 14);
        r.w8(0x100, 0);
        r.w8(0x100, 0xFF);
        r.w32(0x1330, 1 << 31);
        let edge = self.first_kept();
        let [high, normal, small, extra] = m.share;
        for (at, v) in [(0x230, high), (0x234, small), (0x238, normal), (0x23C, extra), (0x240, edge - high - normal - small - extra - 1)] {
            r.w16(at, v);
        }
        r.c32(0x22C, 0, 1 << 31);
        r.w16(0x204, edge);
        r.c8(0x422, 0, 0x10);
        for at in [0x424, 0x206, 0x456] {
            r.w16(at, edge);
        }
        r.w32(0x11C, if m.id == C8821 { 16384 } else { 24576 } - 0x100 - 1);
        r.c8(0x208, 0, 1);
        if !r.wait(0x208, 1, 0) {
            return Err(MUTE);
        }
        r.w8(0x103, 0);
        // The queue of the long orders.
        let q = ((m.pages - m.beams - 4 - 8) as u32) << 7;
        r.put(0x244, 0x3_FFFF, q);
        r.put(0x24C, 0x3_FFFF, q);
        r.put(0x248, 0x3_FFFF, q + 0x400);
        r.w8(0x254, r.r8(0x254) & 0xFC | 1);
        r.w8(0x254, r.r8(0x254) & 0xFB | 4);
        r.c8(0x20D, 0, 0x80);

        self.mac_rules();
        r.w8(0x60F, 4);
        r.w8(0x115, r.r8(0x115) & 0xF0 | 0x0F);
        r.c32(0x608, 0, 1 << 28);
        r.c32(0x7D4, 0x300, 0);
        if m.id == C8822 {
            if self.cut >= 3 {
                r.c32(0x3FC, 0, 1 << 26);
            }
            if self.fuses.front == 5 {
                r.put(0x1010, 0x3000_0000, 1);
            }
        }
        if m.id == C8821 {
            self.link_wire(9, 0x6380, true);
        }
        Ok(())
    }

    /// Writes in the part of the card that drives the PCI Express wires.
    fn link_wire(&self, at: u8, v: u16, first: bool) {
        let r = &self.r;
        r.w16(0x3F4, v);
        r.w8(0x3F8, at & 0x1F);
        r.w8(0x3FB, (at >= 0x20) as u8 + if first { 0 } else { 2 });
        r.put(0x3F8, 0x20, 1);
        r.wait(0x3F8, 0x20, 0);
    }

    /// Times and limits of 802.11.
    fn mac_rules(&self) {
        let r = &self.r;
        let id = self.model.id;
        if id == C8822 {
            r.c8(0x420, 6, 0x80);
            r.w8(0x421, 0x1F);
            r.w16(0x428, 0x100A);
            r.w32(0x514, 0x1010_0E0A);
            r.w16(0x63C, 0x0A0A);
            r.w16(0x63E, 0x0E0E);
            for (at, v) in [
                (0x430, 0x100_0000), (0x434, 0x807_0504), (0x43C, 0x807_0504), (0x444, 0xFE01_F010), (0x448, 0x4000_0000),
                (0x44C, 0x3F_F010), (0x450, 0x4000_0000), (0x49C, 0x600_F010), (0x4A0, 0x4000_03E0), (0x4A4, 0x600_F015), (0x4A8, 0xE0),
            ] {
                r.w32(at, v);
            }
        }
        if id == B8822 {
            r.c8(0x4BC, 0x40, 0);
        }
        r.w8(0x455, 0x70);
        r.c8(0x45E, 0, 4);
        if id != B8822 {
            r.w8(0x4E5, 0xE4);
            r.w8(0x4E6, 9);
        }
        r.w32(0x4C8, 0x2020_08FF);
        r.w16(0x4CE, 0x0801);
        for at in [0x1448, 0x144A, 0x144C, 0x144E] {
            r.w8(at, 6);
        }
        match id {
            C8821 => r.c8(0x480, 0, 0x20),
            C8822 => {
                r.c8(0x426, 0x20, 0);
                r.c32(0x440, 0x60_0000, 0);
                for (at, v) in [(0x500, 0x2F_A226), (0x504, 0x5E_A328), (0x508, 0x5E_A42B), (0x50C, 0xA44F)] {
                    r.w32(at, v);
                }
                r.c8(0x525, 0, 7);
                r.c32(0x24, 0x30_0000, 0);
                r.w8(0x55C, 0x50);
                r.w8(0x638, 0x50);
                r.c8(0x577, 0, 0x0B);
            }
            _ => {}
        }
        r.w8(0x512, 0x19);
        r.c8(0x521, 0x10, 0);
        r.c8(0x5B4, 0x70, 0);
        r.w16(0x522, 0);
        r.w8(0x51B, 9);
        if id != C8822 {
            r.w32(0x514, 0x1010_0E0A);
            r.w16(0x502, 0x186);
            r.w16(0x506, 0x3BC);
            // Best effort, that is what is used here.
            r.w32(0x508, 0xA42B);
        }
        r.w32(0x544, 0x1B_0005);
        r.w16(0x55E, 0x3030);
        r.c8(0x550, 0, 8);
        r.w32(0x540, 0x6404);
        r.w8(0x558, 4);
        r.w8(0x559, 2);
        if id == C8822 {
            r.w8(0x551, 0x10);
            r.w8(0x55D, 0xFF);
            r.w32(0x620, ALL);
            r.w32(0x624, ALL);
            r.w8(0x6DE, 0x84);
            r.w8(0x640, 0x21);
            r.w8(0x639, 0x6A);
            r.w16(0x642, 0x40);
            r.w8(0x652, 0xC8);
            r.w8(0x66E, 5);
        }
        r.w16(0x6A0, 0xFFFF);
        // No control frames: the card answers them by itself.
        r.w16(0x6A2, 0);
        r.w16(0x6A4, 0xFFFF);
        r.w32(0x608, 0xE400_220E);
        r.w8(0x60C, 0x18);
        r.w8(0x606, 0x30);
        r.w8(0x605, 0x30);
        match id {
            C8821 => {
                r.w8(0x639, 0x40);
                r.c8(0x66C, 0, 2);
            }
            C8822 => r.c32(0x1664, 0, 0x200),
            _ => {}
        }
        r.c8(0x718, 0, 0x40);
        r.w32(0x7D8, 0xB081_0041);
        r.w8(0x7D4, 0x98);
        if id == C8822 {
            // Its clocks may stop between frames; all kinds of frames count.
            r.w16(0x1612, r.r16(0x1612) & 0xF00F | 0x0550);
            r.w16(0x1610, 1 << 13 | 0x1F80);
            r.w32(0x1614, ALL);
            r.w16(0x1610, r.r16(0x1610) & !0x77 | 7);
            r.w32(0x304, 0x3333_0000);
        }
    }

    // ---- the radio ----

    fn rf(&self, path: usize, at: u32, mask: u32) -> u32 {
        if self.model.id == D8723 {
            return (self.rf_23(path, at) & mask) >> mask.trailing_zeros();
        }
        (self.r.r32(self.model.radio.0[path] + (at as u64) * 4) & RF & mask) >> mask.trailing_zeros()
    }

    fn set_rf(&self, path: usize, at: u32, mask: u32, v: u32) {
        if path >= self.radios && self.model.id != D8723 {
            return;
        }
        if self.model.id == C8822 && at != 0 {
            self.r.put(self.model.radio.0[path] + (at as u64 & 0xFF) * 4, mask, v);
            return delay_us(1);
        }
        let v = if mask == RF { v } else { self.rf(path, at, RF) & !mask | v << mask.trailing_zeros() & mask };
        self.r.w32(self.model.radio.1[path], (at << 20 | v & RF) & 0xFFF_FFFF);
        delay_us(13);
    }

    /// The pairs of a table that go with this chip: it has its own ifs.
    fn pairs(&self, id: u32, mut each: impl FnMut(u32, u32)) {
        let fits = |c: u32| {
            let same = |v: u32, ours: u32| v == 0 || v == ours;
            let cut = if self.cut == 0 { 15 } else { self.cut };
            same(c >> 24 & 15, cut) && same(c >> 12 & 15, self.fuses.package) && same(c >> 8 & 15, 1) && c & 0xFF == self.fuses.front as u32
        };
        let (mut on, mut had, mut cond) = (true, false, 0);
        for p in self.part(id).chunks_exact(8) {
            let (a, v) = (u32_at(p, 0), u32_at(p, 4));
            if a >> 31 != 0 {
                match a >> 28 & 3 {
                    3 => (on, had) = (true, false),
                    2 => on = !had,
                    _ => cond = a,
                }
            } else if a >> 30 != 0 {
                on = !had && fits(cond);
                had |= on;
            } else if on {
                each(a, v);
            }
        }
    }

    fn tables(&self) {
        let r = &self.r;
        self.pairs(1, |a, v| r.w8(a as u64, v as u8));
        let base = |a: u32, v: u32| match a {
            0xFE => thread::sleep_ms(50),
            0xFD => thread::sleep_ms(5),
            0xFC => thread::sleep_ms(1),
            0xFB => delay_us(50),
            0xFA => delay_us(5),
            0xF9 => delay_us(1),
            _ => r.w32(a as u64, v),
        };
        self.pairs(2, base);
        self.pairs(3, base);
        if self.model.id == C8821 && matches!(self.fuses.front, 2 | 4) {
            self.pairs(4, base);
        }
        if self.model.id == C8822 {
            r.put(0x1E24, 1 << 17, 1);
            r.put(0x1CD0, 0xF000_0000, 7);
            self.pairs(7, base);
        }
        for path in 0..self.radios {
            self.pairs(5 + path as u32, |a, v| match a {
                0xFFE => thread::sleep_ms(50),
                0xFE => delay_us(100),
                _ => {
                    self.set_rf(path, a, RF, v);
                    delay_us(1);
                }
            });
        }
    }

    fn radio(&mut self) -> Done {
        if self.model.id == D8723 {
            return self.radio_23();
        }
        let r = self.r;
        let id = self.model.id;
        if id == B8822 && !matches!(self.fuses.front, 2 | 3 | 5) || id == C8822 && self.fuses.front > 6
            || id == C8821 && !matches!(self.fuses.front, 0 | 2 | 4 | 6)
        {
            serial_println!("[WIFI][ERR] {}: montaje {} desconocido", self.name, self.fuses.front);
            return Err("esta tarjeta Wi-Fi Realtek está montada de una forma que OrbytOS no conoce");
        }
        if id == C8821 {
            r.c8(2, 0, 0x40);
            r.c8(2, 0, 3);
            r.c8(2, 3, 0);
        }
        r.c8(2, 0, 3);
        r.c8(0x1F, 0, 7);
        delay_us(10);
        r.c8(0xEF, 0, 7);
        delay_us(10);
        let x = self.fuses.crystal;
        if id == C8822 {
            r.put(0xA70, 0x3FF, 0x3FF);
            self.gates(true);
            self.tables();
            r.put(0x1040, 0xFF_FC00, x | x << 7);
            self.gates(false);
            self.antennas_c();
            let g = |at, mask| r.get(at, mask) as i32;
            self.gains = (g(0x1A98, 0xC0) << 4 | g(0x1A70, 0xF00_0000), g(0x1A98, 0xC000) << 4 | g(0x1AA8, 0xF_0000));
            self.converters();
            self.trims();
            // Without the correction of the amplifier, that is not measured here.
            r.put(0x1B00, 0xF, 0xC);
            r.put(0x1B08, 1 << 31, 0);
            r.put(0x1B60, 1 << 31, 0);
        } else {
            r.c32(0x808, 0x3000_0000, 0);
            self.tables();
            r.put(0x24, 0x7E00_0000, x);
            r.put(0x28, 0x7E, x);
            if id == C8821 {
                r.c32(0xA2C, 1 << 18 | 1 << 22, 0);
            }
            r.c32(0x808, 0, 0x3000_0000);
            if id == B8822 {
                self.antennas_b()?;
                r.put(0x64, 3 << 28, 3);
                r.put(0x4C, 3 << 25, 0);
                r.put(0x40, 4, 1);
                r.put(0x1990, 0x3F, 0x30);
                r.put(0x1990, 0xC00, 3);
                r.put(0x974, 0x3F, 0x3F);
                r.put(0x974, 0xC00, 3);
            } else {
                self.filter = [r.r32(0xA24), r.r32(0xA28), r.r32(0xAAC)];
            }
        }
        // Nothing sent to several at once, or aimed.
        r.w32(0x14C0, r.r32(0x14C0) & !(0xF000 | 0x80 | 0x3F) | 0x1_A000);
        r.w8(0x167C, 0x70);
        r.w16(0x1680, 0);
        r.c32(0x42C, 0, 0x4000_0000);
        r.w8(0x45F, 0x10);
        r.put(0x6DC, 0x3F00_0000, 4);
        if id != C8822 {
            r.w32(0x1C94, 0xAFFF_AFFF);
        }
        Ok(())
    }

    /// RTL8822B: which antennas are used.
    fn antennas_b(&self) -> Done {
        let r = &self.r;
        let two = self.radios == 2;
        let both = if two { 0x33 } else { 0x11 };
        r.put(0xC08, 0xFFFF, 0x3231);
        r.put(0xE08, 0xFFFF, if two { 0x3231 } else { 0x1111 });
        r.put(0x93C, 3 << 18, 3);
        r.put(0x80C, 3 << 28, 1);
        r.put(0x80C, 1 << 30, 1);
        r.put(0x93C, 0xFFF0_0000, 1);
        r.put(0xA04, 0xF000_0000, 8);
        r.put(0x940, 0xFFF0, if two { 0x43 } else { 1 });
        r.put(0x80C, 0xFF, both);
        r.put(0xA2C, 1 << 22, 0);
        r.put(0xA2C, 1 << 18, 0);
        r.put(0xA04, 0xF00_0000, 0);
        r.put(0x808, 0xFF, both);
        for (at, b) in [(0x1904, 16), (0x800, 28), (0x850, 23)] {
            r.put(at, 1 << b, two as u32);
        }
        let ok = (0..100).any(|_| {
            self.set_rf(0, 0xEF, RF, 0x80000);
            self.set_rf(0, 0x33, RF, 1);
            delay_us(2);
            self.rf(0, 0x33, RF) == 1
        });
        if !ok {
            return Err("la radio de la tarjeta Wi-Fi no contesta");
        }
        for (a, v) in [(0xEF, 0x80000), (0x33, 1), (0x3E, 0x34), (0x3F, 0x4080C), (0xEF, 0), (0xEF, 0)] {
            self.set_rf(0, a, RF, v);
        }
        Ok(())
    }

    /// RTL8822C: which antennas are used.
    fn antennas_c(&self) {
        let r = &self.r;
        let two = self.radios == 2;
        r.put(0x1800, RF, 0x33312);
        r.put(0x4100, RF, if two { 0x33312 } else { 0x11111 });
        for (at, mask) in [(0x1A2C, 0x60_0000), (0x1A2C, 0x6_0000), (0x1D30, 0x300), (0x1D30, 0x60_0000), (0xC44, 1 << 17), (0xC54, 1 << 20), (0xC38, 1 << 24)] {
            r.put(at, mask, two as u32);
        }
        r.put(0x1A04, 0xF00_0000, two as u32);
        let who = if two { 3 } else { 1 };
        r.put(0x824, 0xF00_0000, who);
        r.put(0x824, 0xF_0000, who);
        r.put(0x1A04, 0xF000_0000, 8);
        self.shake_c();
        r.put(0x820, 0xFF, if two { 0x31 } else { 0x11 });
        r.put(0x1E2C, if two { 0xFFFF } else { 0xFF }, if two { 0x400 } else { 0 });
        self.shake_c();
    }

    fn shake_c(&self) {
        for (off, on) in [(0, 1), (1, 0), (0, 1)] {
            self.r.w16(2, self.r.r16(2) & !off | on);
        }
    }

    fn gates(&self, before: bool) {
        let r = &self.r;
        r.c32(0x180C, 0, 0x1000_0003);
        r.c32(0x410C, 0, 0x1000_0003);
        r.c32(0x1C3C, if before { 3 } else { 0 }, if before { 0 } else { 3 });
    }

    /// RTL8822C: small corrections of each unit, burnt at the factory.
    fn trims(&self) {
        // The clock of the synthesizer may not double.
        thread::sleep_ms(1);
        if self.rf(0, 0xB8, 1 << 15) == 1 {
            self.set_rf(0, 0xB8, RF, 0xC4440);
            self.set_rf(0, 0xBA, RF, 0x6840D);
            self.set_rf(0, 0xB8, RF, 0x80440);
            thread::sleep_ms(1);
        }
        let raw = |at: usize| Some(self.fuses.raw[at]).filter(|v| *v != 0xFF);
        if let (Some(a), b) = (raw(0x1EF), raw(0x1B0)) {
            for (path, t) in [Some(a), b].into_iter().enumerate() {
                if let Some(t) = t {
                    self.set_rf(path, 0x43, 0xF_0000, (t >> 1 & 7 | (t & 1) << 3) as u32);
                }
            }
        }
        let mut gain = [[0u32; 8]; 2];
        let mut any = false;
        for (i, at) in [0x1D4, 0x1EE, 0x1D2].into_iter().enumerate() {
            if let Some(v) = raw(at) {
                (gain[0][i], gain[1][i], any) = (v as u32 & 15, v as u32 >> 4, true);
            }
        }
        for i in 0..5 {
            for path in 0..self.radios {
                if let Some(v) = raw(0x1EC - path - 4 * i) {
                    (gain[path][3 + i], any) = (v as u32 & 0x1F, true);
                }
            }
        }
        if any {
            for (path, g) in gain.iter().enumerate().take(self.radios) {
                self.set_rf(path, 0xEE, 1 << 19, 1);
                for (n, i) in [0, 1, 2, 2, 3, 4, 5, 6, 7, 3, 4, 5, 6, 7, 7].into_iter().enumerate() {
                    self.set_rf(path, 0x33, RF, n as u32);
                    self.set_rf(path, 0x3F, RF, g[i]);
                }
                self.set_rf(path, 0xEE, 1 << 19, 0);
            }
        }
        self.r.put(0xA70, 0x3FF, 0x3FF);
        for (mask, at) in [(0xF000, [0x1D6, 0x1D5]), (0xF_0000, [0x1D8, 0x1D7])] {
            for path in 0..self.radios {
                if let Some(v) = raw(at[path]) {
                    self.set_rf(path, 0x60, mask, v as u32 & 15);
                }
            }
        }
    }

    /// RTL8822C: takes the zero error out of its converters. It measures itself.
    fn converters(&self) {
        let r = &self.r;
        const KEPT: [u64; 16] = [
            0x180C, 0x1810, 0x410C, 0x4110, 0x1C3C, 0x1C24, 0x1D70, 0x9B4, 0x1A00, 0x1A14, 0x1D58, 0x1C38, 0x1E24, 0x1E28, 0x1860, 0x4160,
        ];
        let kept = KEPT.map(|a| r.r32(a));
        let radio = [self.rf(0, 0x8F, RF), self.rf(1, 0x8F, RF)];
        r.put(0x1D58, 0xFF8, 0x1FF);
        r.put(0x1A00, 3, 2);
        r.put(0x1A14, 0x300, 3);
        r.w32(0x1D70, 0x7E7E_7E7E);
        r.put(0x180C, 3, 0);
        r.put(0x410C, 3, 0);
        for page in [8, 10] {
            r.w32(0x1B00, page);
            r.w8(0x1BCC, 0x3F);
        }
        r.put(0x1E24, 1 << 31, 0);
        r.put(0x1E28, 0xF, 3);
        for path in 0..self.radios {
            self.converter(path);
        }
        r.w32(0x1B00, 8);
        r.put(0x4130, 1 << 30, 1);
        r.w8(0x1BCC, 0);
        r.w32(0x1B00, 10);
        r.w8(0x1BCC, 0);
        for (a, v) in KEPT.iter().zip(kept) {
            r.w32(*a, v);
        }
        for (path, v) in radio.into_iter().enumerate() {
            self.set_rf(path, 0x8F, RF, v);
        }
    }

    fn converter(&self, path: usize) {
        let r = &self.r;
        let (b, look) = [(0x1800, 0x2800), (0x4100, 0x4500)][path];
        let size = |v: i32| v.unsigned_abs();
        let ten = |v: i32| v as u32 & 0x3FF;
        // First the one that listens.
        r.put(b + 0x30, 1 << 30, 0);
        if path == 1 {
            r.w32(b + 0x30, 0x30DB_8041);
        }
        for (at, v) in [(0x60, 0xF004_0FF0), (0x0C, 0xDFF0_0220), (0x10, 0x02DD_08C4), (0x0C, 0x1000_0260)] {
            r.w32(b + at, v);
        }
        self.set_rf(0, 0, RF, 0x10000);
        self.set_rf(1, 0, RF, 0x10000);
        let sel = if path == 0 { 0xA_0000 } else { 0x8_0000 };
        let mut zero = (0, 0);
        for _ in 0..10 {
            r.w32(0x1C3C, sel + 0x8003);
            r.w32(0x1C24, 0x1_0002);
            let (i, q) = self.measure();
            zero = (-i, -q);
            r.w32(b + 0x68, ten(zero.0) | ten(zero.1) << 10);
            r.w32(0x1C3C, sel + 0x8103);
            let (i, q) = self.measure();
            if size(i) < 5 && size(q) < 5 {
                break;
            }
        }
        r.w32(0x1C3C, 3);
        r.w32(b + 0x0C, 0x1000_0260);
        r.w32(b + 0x10, 0x02D5_08C4);
        self.set_rf(path, 0x8F, 1 << 13, 1);
        // And then the one that talks, listening to it.
        let start = |i: u32, q: u32| {
            r.w32(b + 0xB0, 0x0A11_FB88);
            r.w32(b + 0xBC, 0x0008_FF81 | (i & 15) << 28);
            r.w32(b + 0xC0, 0x0003_D200 | i >> 4 & 15);
            r.w32(b + 0xCC, 0x0A11_FB88);
            r.w32(b + 0xD8, 0x0008_FF81 | (q & 15) << 28);
            r.w32(b + 0xDC, 0x0003_D200 | q >> 4 & 15);
            r.w32(b + 0xB8, 0x6000_0000);
            thread::sleep_ms(2);
        };
        let run = || {
            thread::sleep_ms(2);
            r.w32(b + 0xB0, 0x0A11_FB89);
            r.w32(b + 0xCC, 0x0A11_FB89);
            thread::sleep_ms(1);
            r.w32(b + 0xB8, 0x6200_0000);
            r.w32(b + 0xD4, 0x6200_0000);
            thread::sleep_ms(20);
        };
        for _ in 0..10 {
            r.w32(b + 0x68, ten(zero.0) | ten(zero.1) << 10);
            r.w32(b + 0x0C, 0xDFF0_0220);
            if path == 0 {
                r.w32(b + 0x60, 0xF004_0FF0);
                r.w32(0x1C38, ALL);
            }
            r.w32(b + 0x10, 0x02D5_08C5);
            r.w32(0x9B4, 0xDB66_DB00);
            start(0x80, 0x80);
            r.w32(b + 0xBC, 0x000A_FF8D);
            run();
            let _ = r.wait(look + 0x08, 0x7F_FF80, 0xFFFF) && r.wait(look + 0x34, 0x7F_FF80, 0xFFFF);
            r.w32(b + 0xB8, 0x0200_0000);
            thread::sleep_ms(1);
            r.w32(b + 0xBC, 0x0008_FF87);
            r.w32(0x9B4, 0xDB6D_B600);
            r.w32(b + 0x10, 0x02D5_08C5);
            r.w32(b + 0xBC, 0x0008_FF87);
            r.w32(b + 0x60, 0xF000_0000);
            // How far from zero it is, and what has to be added.
            for (at, top) in [(0xBC, true), (0xC0, false), (0xD8, true), (0xDC, false)] {
                r.put(b + at, if top { 0xF000_0000 } else { 0xF }, if top { 0 } else { 8 });
            }
            r.w32(0x1B00, 8);
            r.w8(0x1BCC, 0x3F);
            r.w32(b + 0x0C, 0xDFF0_0220);
            r.w32(b + 0x10, 0x02D5_08C5);
            r.w32(0x1C3C, 0x8_8103);
            let (i, q) = self.measure();
            let more = |v: i32| {
                let v = -v;
                (if v >= 0 { v * 12 / 5 + 0x80 } else { 0x7F - -v * 12 / 5 }) as u32
            };
            let (i, q) = (more(i), more(q));
            r.w32(b + 0x0C, 0xDFF0_0220);
            r.w32(b + 0x10, 0x02D5_08C5);
            r.w32(0x9B4, 0xDB66_DB00);
            start(i, q);
            r.put(b + 0xBC, 0xE, 6);
            run();
            let _ = r.wait(look + 0x24, 0x7F8_0000, i & 0xFF) && r.wait(look + 0x50, 0x7F8_0000, q & 0xFF);
            r.w32(b + 0xB8, 0x0200_0000);
            thread::sleep_ms(1);
            r.put(b + 0xBC, 0xE, 3);
            r.w32(0x9B4, 0xDB6D_B600);
            r.w32(b + 0x68, ten(zero.0 + 16) | ten(zero.1 + 16) << 10);
            r.w32(b + 0x10, 0x02D5_08C5);
            r.w32(b + 0x60, 0xF000_0000);
            let (i, q) = self.measure();
            if size(i - 16) < 5 && size(q - 16) < 5 {
                break;
            }
        }
        r.w32(b + 0x68, 0);
        r.w32(b + 0x10, 0x02D5_08C4);
        r.put(b + 0xBC, 1, 0);
        r.put(b + 0x30, 1 << 30, 1);
    }

    /// What its receiver sees now, apart from the odd ones: 100 looks, without the 10 at each end.
    fn measure(&self) -> (i32, i32) {
        let one = || {
            let v = self.r.r32(0x2DBC);
            let s = |v: u32| (v as i32) << 22 >> 22;
            (s(v >> 12), s(v))
        };
        let mut all = [[0i32; 100]; 2];
        let mut n = 0;
        for _ in 0..10_000 {
            let (i, q) = one();
            if n < 100 && i.abs() <= 100 && q.abs() <= 100 {
                (all[0][n], all[1][n]) = (i, q);
                n += 1;
            }
            if n == 100 {
                break;
            }
        }
        for _ in 0..100 {
            all.iter_mut().for_each(|a| a.sort_unstable());
            if all.iter().all(|a| a[99] - a[0] <= 5) {
                break;
            }
            for end in [0, 99] {
                (all[0][end], all[1][end]) = one();
            }
        }
        let mean = |a: &[i32; 100]| a[10..90].iter().sum::<i32>() / 80;
        (mean(&all[0]), mean(&all[1]))
    }

    // ---- channels ----

    fn tune_to(&mut self, ch: u8) -> Done {
        if ch == 0 || ch > if self.model.id == D8723 { 14 } else { 177 } || ch > 14 && ch < 36 {
            return Err("canal de Wi-Fi que no existe");
        }
        let r = self.r;
        let near = ch <= 14;
        match self.model.id {
            D8723 => self.channel_23(ch),
            C8821 => self.channel_21(ch),
            B8822 => self.channel_22b(ch),
            C8822 => self.channel_22c(ch),
        }
        // Clocks for 20 MHz.
        r.w8(0x483, 0);
        r.c32(0x668, 0x180, 0);
        if self.model.id != D8723 {
            r.c32(0x24, 0x30_0000, 0);
            r.w8(0x55C, 0x50);
            r.w8(0x638, 0x50);
            r.c8(0x454, 0x80, if near { 0 } else { 0x80 });
        }
        // How it answers: 802.11b too when it is near.
        r.put(0x440, 0xF_FFFF, if near { 0x15F } else { 0x150 });
        self.channel = ch;
        self.set_power(ch);
        self.way(ch);
        Ok(())
    }

    /// Frequency numbers of the receiver, the same in the three.
    fn clock(ch: u8) -> u32 {
        match ch {
            0..=14 => 0x96A,
            15..=48 => 0x494,
            49..=64 => 0x453,
            65..=116 => 0x452,
            _ => 0x412,
        }
    }
    /// 0: 2.4 GHz; 1: up to channel 64; 2: up to 144; 3: the rest.
    fn band(ch: u8) -> u32 {
        match ch {
            0..=14 => 0,
            15..=64 => 1,
            65..=144 => 2,
            _ => 3,
        }
    }

    fn synthesizer(&self, ch: u8, last: u8, wide: u32) -> u32 {
        let far = if ch > 14 { 0x1_0100 } else { 0 };
        let zone = if ch > last { 0x4_0000 } else if ch >= 80 { 0x2_0000 } else { 0 };
        self.rf(0, 0x18, RF) & !(0x1_0300 | 0xFF | 0x6_0000 | wide) | far | zone | wide | ch as u32
    }

    fn channel_21(&self, ch: u8) {
        let r = &self.r;
        let near = ch <= 14;
        r.put(0x808, 1 << 28, near as u32);
        r.put(0xA80, 1 << 18, !near as u32);
        r.put(0x814, 0xFC00, 15);
        r.put(0xC1C, 0xF00, Self::band(ch));
        r.put(0x860, 0x1FFE_0000, Self::clock(ch));
        if near {
            let [a, b, c] = if ch == 14 { [0xB81C, 0, 0x3667] } else { self.filter };
            r.w32(0xA24, a);
            r.put(0xA28, 0xFFFF, b);
            r.w32(0xAAC, c);
        }
        r.w32(0x8AC, r.r32(0x8AC) & 0xFFCF_FC00 | 0x1001_0000);
        r.put(0x8C4, 1 << 30, 1);
        let s = self.fuses.swing[!near as usize];
        r.put(0xC1C, 0xFFE0_0000, [0x200, 0x16A, 0x101, 0x0B6][if s > 9 { 0 } else { s as usize / 3 }]);

        let synth = self.synthesizer(ch, 140, 0xC00);
        r.c32(0x1080, 0, 0x1_0000);
        r.c32(0, 0, 0x400_0000);
        let v = r.r32(0xCB8);
        let v = if near && matches!(self.fuses.front, 2 | 4 | 7 | 10 | 12 | 15) {
            r.put(0xA84, 0xFF_0000, 0x0E);
            r.put(0xA80, 0xFFFF, 0xFC84);
            v & !0xF4_0000 | 0x1_0000
        } else if near {
            r.put(0xA84, 0xFF_0000, 0x12);
            r.put(0xA80, 0xFFFF, 0x7532);
            v & !0x85_0000 | 0x70_0000
        } else {
            v & !0x25_0000 | 0xD0_0000
        };
        r.w32(0xCB8, v);
        self.set_rf(0, 0xDF, 1 << 6, near as u32);
        if near {
            self.set_rf(0, 0x64, 0xF, 0xF);
        }
        self.set_rf(0, 0x18, RF, synth);
        self.set_rf(0, 0xB8, 1 << 19, 0);
        self.set_rf(0, 0xB8, 1 << 19, 1);
        r.put(0x948, 3 << 28, 2);
        r.put(0x94C, 3 << 28, 2);
        r.put(0xC20, 1 << 31, 1);
        r.put(0x8F0, 1 << 31, 0);
    }

    /// In both halves of the base band, that are alike.
    fn both(&self, at: u64, mask: u32, v: u32) {
        self.r.put(at, mask, v);
        self.r.put(at + 0x200, mask, v);
    }

    fn channel_22b(&self, ch: u8) {
        let r = &self.r;
        let near = ch <= 14;
        let two = self.radios == 2;
        r.put(0x808, 1 << 28, near as u32);
        r.put(0xA80, 1 << 18, !near as u32);
        r.put(0x814, 0xFC00, if near { 15 } else { 34 });
        r.put(0x958, 0x1F, Self::band(ch));
        r.put(0x860, 0x1FFE_0000, Self::clock(ch));
        if near {
            r.w32(0xA24, if ch == 14 { 0x6577 } else { 0x384F_6577 });
            r.put(0xA28, 0xFFFF, if ch == 14 { 0 } else { 0x1525 });
        }
        r.put(0xCBC, 0x300, if near { 2 } else { 1 });
        r.c32(0x8AC, 0x30_03FF, 0);
        r.put(0x8C4, 1 << 30, 1);

        const LOW: [u8; 15] = [7, 6, 6, 5, 0, 0, 7, 0xFF, 6, 5, 0, 0, 7, 6, 6];
        const MIDDLE: [u8; 23] = [6, 5, 0, 0, 7, 6, 6, 0xFF, 0, 0, 7, 6, 6, 5, 0, 0xFF, 7, 6, 6, 5, 0, 0, 7];
        const HIGH: [u8; 15] = [5, 5, 0, 7, 7, 6, 5, 0xFF, 0, 7, 7, 6, 5, 5, 0];
        let coil = match ch {
            0..=14 => Some(&0),
            15..=64 => LOW.get((ch as usize - 36) / 2),
            100..=144 => MIDDLE.get((ch as usize - 100) / 2),
            _ => HIGH.get((ch as usize).saturating_sub(149) / 2),
        };
        let synth = self.synthesizer(ch, 144, 0xC00);
        self.set_rf(0, 0xBE, 0x3_8000, coil.map_or(0, |v| *v as u32));
        self.set_rf(0, 0xDF, 1 << 18, (ch == 144) as u32);
        self.set_rf(0, 0x18, RF, synth);
        self.set_rf(1, 0x18, RF, synth);
        self.set_rf(0, 0xB8, 1 << 19, 0);
        self.set_rf(0, 0xB8, 1 << 19, 1);

        r.put(0x948, 3 << 28, 2);
        r.put(0x94C, 3 << 28, 2);
        self.both(0xC20, 1 << 31, 1);
        // A small push to the gain, and the receivers off and on.
        for (at, v) in [(0xC50, r.get(0xC50, 0x7F)), (0xE50, r.get(0xC50, 0x7F))] {
            r.put(at, 0x7F, v.wrapping_sub(2));
            r.put(at, 0x7F, v);
        }
        r.put(0x808, 0xFF, 0);
        r.put(0x808, 0xFF, if two { 0x33 } else { 0x11 });
        // When the air counts as busy; the parts outside the chip change it.
        let front = self.fuses.front;
        let outside = front == 2 && !near;
        let (a, mut b, mut c) = match (outside, front, two) {
            (true, _, false) => (0x75B8_6010, 0x79A0_EAA8, 0x8776_6451),
            (true, _, true) => (0x75B7_6010, 0x79A0_EAAA, 0x8776_6431),
            (_, 2, false) => (0x75C9_7010, 0x79A0_EAAA, 0x8776_5541),
            (_, 2, true) => (0x75C9_7010, if near { 0x79A0_EAAC } else { 0x79A0_EAAA }, 0x8774_6341),
            (_, _, false) => (0x75DA_8010, 0x79A0_EAAA, if near { 0x8776_5541 } else { 0x8776_5561 }),
            (_, _, true) => (0x75DA_8010, if near { 0x97A0_EAAC } else { 0x79A0_EAAA }, if near { 0x8666_6341 } else { 0x8666_6361 }),
        };
        if front == 5 && two && !near {
            b = 0x79A0_EA28;
        }
        if (52..=64).contains(&ch) || (100..=144).contains(&ch) {
            c = c & !0xF0 | 0x40;
        }
        r.w32(0x82C, a);
        r.w32(0x830, b);
        r.w32(0x838, c);
        if outside && self.cut != 1 {
            r.w32(0x83C, 0x9194_B2B9);
        }
        // Switches between the antennas and the amplifiers.
        let (x, y) = match (front, near) {
            (2, true) => (0x70_5770, 0x57),
            (2, false) => (0x17_7517, 0x75),
            (_, true) => (0x74_5774, 0x57),
            (_, false) => (0x47_7547, 0x75),
        };
        self.both(0xCB0, 0xFF_FFFF, x);
        self.both(0xCB4, 0xFF00, y);
        if front == 2 {
            self.both(0xCB8, if near { 1 << 4 } else { 1 << 5 }, 0);
        }
        self.both(0xCBC, 0xC3F, 0);
        self.both(0xCA0, 0xFFFF, if front != 2 && !near { 0xA5A5 } else if two { 0xA501 } else { 0xA500 });
    }

    fn channel_22c(&self, ch: u8) {
        let r = &self.r;
        let near = ch <= 14;
        let halves = |mask, v| {
            r.put(0x18AC, mask, v);
            r.put(0x41AC, mask, v);
        };
        r.put(0x1A14, 0x300, if near { 0 } else { 3 });
        r.put(0x1A9C, 1 << 20, near as u32);
        r.put(0x1A80, 1 << 18, !near as u32);
        r.put(0x1C80, 0x3F00_0000, if near { 0x0F } else { 0x22 });
        if near {
            halves(0xF000, 5);
        }
        halves(0x1F0, if near { 6 } else { Self::band(ch) });
        r.put(0xC30, 0xFFF, match ch {
            0..=10 => 0x9AA,
            11 | 12 => 0x96A,
            13 | 14 => 0x969,
            15..=51 => 0x494,
            52..=55 => 0x493,
            56..=111 => 0x453,
            112..=119 => 0x452,
            120..=172 => 0x412,
            _ => 0x411,
        });
        r.put(0x808, 0x70, if near && ch != 13 { 1 } else { 3 });
        if near {
            let v: [u32; 8] = if ch == 14 {
                [0x3DA0, 0x4962_C931, 0x6AA3, 0xAA7B, 0xF3D7, 0, 0xFF01_2455, 0xFFFF]
            } else {
                [0x5284, 0x3E18_FEC8, 0x0A88, 0xACC4, 0xC8B2, 0x00FA_F0DE, 0x0012_2344, 0x0FFF_FFFF]
            };
            let to = [(0x1A20, !0xFFFF), (0x1A24, ALL), (0x1A28, 0xFFFF), (0x1A98, !0xFFFF), (0x1A9C, 0xFFFF), (0x1AA0, ALL), (0x1AAC, ALL), (0x1AB0, ALL)];
            for ((at, mask), v) in to.into_iter().zip(v) {
                r.put(at, mask, v);
            }
        }
        for (at, mask, v) in [
            (0x810, 0x3FF0, 0x19B), (0x9B0, 0xF, 0), (0x9B0, 0xFFC0, 0), (0x9B4, 0x700, 7), (0x9B4, 0x70_0000, 6),
            (0x1ABC, 1 << 30, 0), (0x88C, 0xF000, 1), (0xCBC, 1 << 21, 0),
        ] {
            r.put(at, mask, v);
        }
        let synth = self.synthesizer(ch, 144, 0x3000);
        r.put(0x1C90, 0x100, 0);
        for path in 0..2 {
            self.set_rf(path, 0xEE, 4, 1);
            self.set_rf(path, 0x33, 0x1F, 0x12);
            self.set_rf(path, 0x3F, RF, 0x18);
            self.set_rf(path, 0xEE, 4, 0);
        }
        self.set_rf(0, 0x18, RF, synth);
        self.set_rf(1, 0x18, RF, synth);
        r.put(0x1C90, 0x100, 1);
        r.put(0x1830, 1 << 29, 1);
        r.put(0x4130, 1 << 29, 1);
        let g = r.get(0x1D70, 0x7F);
        for v in [g.wrapping_sub(2), g] {
            r.put(0x1D70, 0x7F, v);
            r.put(0x1D70, 0x7F00, v);
        }
    }

    /// How strongly each rate is sent: what the factory measured, without going over the limits of
    /// any country.
    fn powers(&self, path: usize, ch: u8) -> [u8; 12] {
        let (rates, limits) = self.sets();
        let (rates, limits) = (self.part(16 + rates), self.part(32 + limits));
        let near = ch <= 14;
        let group = match ch {
            0..=2 | 36..=42 => 0,
            3..=5 | 44..=50 => 1,
            6..=8 | 52..=58 => 2,
            9..=11 | 60..=64 => 3,
            12..=14 | 100..=106 => 4,
            43 => 0,
            108..=114 => 5,
            116..=122 => 6,
            124..=130 => 7,
            132..=138 => 8,
            140..=144 => 9,
            149..=155 => 10,
            157..=161 => 11,
            165..=171 => 12,
            _ => 13,
        };
        // On two of the mounts the 2.4 GHz numbers are those of the other radio.
        let other = self.model.id == C8821 && near && matches!(self.fuses.front, 2 | 4);
        let t = 0x10 + 42 * if other { 1 } else { path };
        let f = &self.fuses.map;
        let known = |v: u8, usual: u8| if v == 0xFF { usual } else { v } as i32;
        let usual = match self.model.id {
            C8822 => 0x50,
            D8723 => 0x2D,
            _ => 0x28,
        };
        let slow = known(f[t + if ch == 14 { 5 } else { group.min(5) }], usual);
        let fast = known(f[t + if near { 6 + group } else { 18 + group }], usual);
        let more = f[t + if near { 11 } else { 32 }];
        let more = if more == 0xFF { if self.model.id == D8723 { 2 } else { 0 } } else { (more << 4) as i8 as i32 >> 4 } * self.model.step;
        core::array::from_fn(|i| {
            let kind = (i >= 4) as usize;
            let end = [3, 11][kind];
            let rate = |p: usize, i: usize| rates.get(!near as usize * 24 + p * 12 + i).map_or(0, |v| *v as i32);
            let limit = limits.get(ch as usize * 2 + kind).map_or(0, |v| *v as i8 as i32);
            let mut v = [slow, fast + more][kind] + (rate(path, i) - rate(path, end)).min(limit - rate(0, end));
            if self.model.id == C8822 && matches!(i, 4 | 5) {
                v -= 6 * self.model.step;
            }
            v.clamp(0, self.model.top) as u8
        })
    }

    fn set_power(&self, ch: u8) {
        let r = &self.r;
        let all: Vec<[u8; 12]> = (0..self.radios).map(|p| self.powers(p, ch)).collect();
        if self.model.id == D8723 {
            return self.set_power_23(all[0]);
        }
        if self.model.id != C8822 {
            for (p, v) in all.iter().enumerate() {
                for (i, w) in v.chunks_exact(4).enumerate() {
                    r.w32([0x1D00, 0x1D80][p] + i as u64 * 4, u32_at(w, 0));
                }
            }
            return;
        }
        r.put(0x1C90, 1 << 15, 0);
        for (p, v) in all.iter().enumerate() {
            r.put([0x18A0, 0x41A0][p], 0x7F_0000, v[3] as u32);
            r.put([0x18E8, 0x41E8][p], 0x1_FC00, v[11] as u32);
        }
        for i in 0..3 {
            let v: [u8; 4] = core::array::from_fn(|k| {
                let n = i * 4 + k;
                let d = all.iter().map(|v| v[n] as i32 - v[if n < 4 { 3 } else { 11 }] as i32).min().unwrap_or(0);
                d as u8 & 0x7F
            });
            r.w32(0x3A00 + i as u64 * 4, u32::from_le_bytes(v));
        }
    }

    fn set_gain(&mut self, g: u8) {
        self.gain = g;
        let r = &self.r;
        if self.model.id == C8822 {
            r.put(0x1D70, 0x7F, g as u32);
            r.put(0x1D70, 0x7F00, g as u32);
        } else {
            r.put(0xC50, 0x7F, g as u32);
            if self.model.id == D8723 {
                r.put(0xA0C, 0x3F00, g as u32 >> 1);
            }
            if self.radios == 2 {
                r.put(0xE50, 0x7F, g as u32);
            }
        }
    }

    /// The card measures and corrects its own radio on this channel.
    fn calibrate(&mut self) {
        let r = self.r;
        if self.model.id == C8822 {
            for p in 0..self.radios as u32 {
                r.put(0x1B00, 6, p);
                r.put(0x1B08, 0x80, 1);
            }
            self.long_order(0x0E, 9, [1, 0]);
            let ok = (0..60).any(|_| r.r8(0x2D9C) == 0xAA || { thread::sleep_ms(5); false });
            r.w8(0x1B10, 0);
            for p in 0..self.radios as u32 {
                r.put(0x1B00, 6, p);
                r.put(0x1B08, 0x80, 0);
            }
            if !ok {
                serial_println!("[WIFI] {}: el ajuste de la radio no termina", self.name);
            }
            return;
        }
        if self.model.id == D8723 {
            return self.calibrate_23();
        }
        self.long_order(0x0E, 9, [0, 0]);
        let ok = (0..600).any(|_| self.rf(0, 8, RF) == 0xABCDE || { thread::sleep_ms(5); false });
        self.set_rf(0, 8, RF, 0);
        serial_println!("[WIFI] ajuste de la radio en el canal {}: {} ({:#x})", self.channel, if ok { "hecho" } else { "sin terminar" }, r.r32(0x1BF0));
    }

    // ---- the Bluetooth beside it ----

    fn share_air(&self) {
        if self.model.id == D8723 {
            return self.share_air_23();
        }
        let r = &self.r;
        let id = self.model.id;
        for (at, bit) in [(0x64, 20), (0x64, 24), (0x40, 19), (0x64, 15), (0x70, 27)] {
            r.c32(at, 1 << bit, 0);
        }
        if id == C8821 {
            r.c32(0x70, 1 << 18, 0);
        }
        r.c8(0x790, 0x3F, 5);
        r.w8(0x778, 1);
        r.c32(0x40, 0, 0x220);
        r.c8(0x4C6, 0x20, 0x10);
        r.w16(0x762, r.r16(0x762) | 0x1000);
        // Answers and beacons go first.
        r.c8(0x6CF, 0, 8);
        if id == B8822 {
            r.w8(0x974, 0xFF);
            r.c8(0x1991, 3, 0);
            r.c8(0xCBE, 8, 0);
        }
        if id != C8821 {
            r.set_shared(0x38, 0x80, 0);
            r.set_shared(0xA0, 0xFFFF, 0xFFFF);
            r.set_shared(0xA4, 0xFFFF, 0xFFFF);
        }
        if id == C8822 {
            r.c8(0x4FC, 3, 0);
            self.set_rf(1, 1, RF, 0x4_0000 | if self.fuses.one_antenna { 1 << 13 } else { 0 });
        }
        // The Wi-Fi says it is here, and that it is on.
        r.w16(0xAA, 0x8003);
    }

    /// Who gets the antenna on this channel.
    fn way(&self, ch: u8) {
        let r = &self.r;
        let near = ch <= 14;
        let one = self.fuses.one_antenna;
        // At 2.4 GHz they take turns; at 5 GHz they do not bother each other.
        let (blue, wifi) = match (near, self.fuses.blue) {
            (true, true) => (0, 0),
            (true, false) => (1, 3),
            (false, _) => (0, 3),
        };
        for m in [0x3000, 0x300] {
            r.set_shared(0x38, m, wifi);
        }
        for m in [0xC000, 0xC00] {
            r.set_shared(0x38, m, blue);
        }
        r.c8(0x73, 0, 4);
        let turns = if !one { ALL } else if near { 0x6655_5555 } else if self.model.id == C8821 { 0x5555_5555 } else { ALL };
        r.w32(0x6C0, turns);
        r.w32(0x6C4, turns);
        r.w32(0x6C8, 0xF0FF_FFFF);
        let front = self.fuses.front;
        match self.model.id {
            D8723 => r.c8(0x67, 0, 0x80),
            C8821 if !matches!(front, 5 | 6 | 13 | 14) => {
                let btg = matches!(front, 2 | 4 | 7 | 10 | 12 | 15);
                let crossed = matches!(front, 3 | 4 | 11 | 12);
                r.c32(0x4C, 0x80_0000, 0x100_0000);
                let turn = near && !btg && self.fuses.blue;
                r.w8(0xCB4, if turn { 0x66 } else { 0x77 });
                let v = match (btg, crossed) {
                    (true, true) => 2,
                    (true, false) if matches!(front, 2 | 4) => 2,
                    (true, false) => 3,
                    (false, x) => if near != x { 2 } else { 1 },
                };
                r.put(0xCB4, 0xF000_0000, v);
                r.c8(0x67, 0, 0x30);
            }
            B8822 => {
                r.c32(0x4C, 0x80_0000, 0x100_0000);
                r.w8(0xCB4, if near && self.fuses.blue { 0x66 } else { 0x77 });
                r.c8(0xCBD, 3, if near { 2 } else { 1 });
            }
            C8822 => {
                let v = |at, bit: u8, on: bool| r.c8(at, bit, if on { bit } else { 0 });
                v(0x1C32, 0x40, true);
                v(0x1C39, 0x10, false);
                v(0x1C3B, 0x10, true);
                v(0x4160, 8, true);
                let new = r.r8(0xF1) >> 4 >= 3;
                let alone = !near || !one;
                v(0x1860, 8, alone && !new);
                if new {
                    v(0x1CA7, 8, alone);
                }
            }
            _ => {}
        }
    }

    // ---- orders ----

    /// A short order, through one of its four boxes.
    fn ask(&mut self, a: u32, b: u32) {
        let r = &self.r;
        let n = self.boxes as u64;
        if !(0..60).any(|_| r.r8(0x1CC) >> n & 1 == 0 || { delay_us(100); false }) {
            serial_println!("[WIFI][ERR] {}: orden {:#x} sin sitio", self.name, a & 0xFF);
            return;
        }
        r.w32(0x1F0 + 4 * n, b);
        r.w32(0x1D0 + 4 * n, a);
        self.boxes = (self.boxes + 1) % 4;
    }

    /// A long one, through its ring.
    fn long_order(&mut self, what: u32, len: u32, w: [u32; 2]) {
        let words = [1 | 0xFF << 8 | what << 16, len | (self.order_no as u32) << 16, w[0], w[1], 0, 0, 0, 0];
        self.order_no = self.order_no.wrapping_add(1);
        let mut d = [0u32; 12];
        d[0] = 32;
        d[1] = 19 << 8;
        let data: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let head = self.sign(d);
        Self::add(&self.r, &mut self.orders, &head, &data);
    }

    fn add(r: &Regs, ring: &mut Ring, head: &[u8], data: &[u8]) {
        let i = ring.at;
        ring.bufs.slice_mut(i * SLOT, head.len()).copy_from_slice(head);
        ring.bufs.slice_mut(i * SLOT + head.len(), data.len()).copy_from_slice(data);
        place(&ring.list, i, ring.bufs.phys() + (i * SLOT) as u64, head.len(), head.len() + data.len(), false);
        ring.at = (i + 1) % TX_N;
        fence(Ordering::SeqCst);
        r.w16(ring.index, ring.at as u16);
    }

    fn introduce(&mut self) -> Done {
        let m = &self.model;
        let texts = (m.pages - m.beams - 4 - self.first_kept()) as u32;
        self.long_order(0x0D, 12, [texts << 16, 0]);
        let two = self.radios == 2;
        let ant = if two { 0x33 } else { 0x11 };
        self.long_order(0x11, 16, [self.fuses.front as u32 | if two { 2 } else { 4 } << 8 | self.cut << 16 | ant << 24, 0]);
        // It has to have taken them.
        let r = self.r;
        if !(0..200).any(|_| self.orders.waiting(&r) == 0 || { thread::sleep_ms(1); false }) {
            serial_println!("[WIFI][ERR] {}: no recoge las órdenes ({:#x})", self.name, r.r32(0x132C));
            return Err(MUTE);
        }
        Ok(())
    }

    // ---- what arrives ----

    /// Takes out what the card has left, and goes on with a search. True if there was something.
    pub fn listen(&mut self) -> bool {
        if self.dead {
            return false;
        }
        let v = self.r.r32(0x3B4);
        if v == ALL {
            self.dead = true;
            return false;
        }
        let end = (v >> 16) as usize & 0xFFF;
        let some = end != self.rx_at;
        while self.rx_at != end && self.rx_at < RX_N {
            let at = self.rx_at * 8;
            // It is all there when its number is.
            for _ in 0..100 {
                if self.rx_list.r32(at) >> 16 == self.tag {
                    break;
                }
                delay_us(1);
            }
            self.tag = ((self.rx_list.r32(at) >> 16) + 1) % 0x2000;
            fence(Ordering::SeqCst);
            if let Some(f) = self.arrived(self.rx_at * RX_STEP) {
                if self.inbox.len() < 1000 {
                    self.inbox.push_back(f);
                }
            }
            self.rx_list.w32(at, RX_SIZE as u32);
            self.rx_at = (self.rx_at + 1) % RX_N;
        }
        if some {
            fence(Ordering::SeqCst);
            self.r.w16(0x3B4, self.rx_at as u16);
        }
        let now = timer::uptime_ms();
        self.go_on(now);
        if now >= self.next_care {
            self.next_care = now + 2000;
            self.care(now);
        }
        some
    }

    /// A frame from the air: 24 bytes about it, how it was heard, and it.
    fn arrived(&mut self, at: usize) -> Option<Said> {
        let w = |i: usize| self.rx.r32(at + i * 4);
        let a = w(0);
        let (len, info, shift) = ((a & 0x3FFF) as usize, (a >> 16 & 15) as usize * 8, (a >> 24 & 3) as usize);
        // Whole and not a note from its program.
        if a & 3 << 14 != 0 || w(2) & 1 << 28 != 0 || len < 28 || 24 + info + shift + len > RX_SIZE {
            return None;
        }
        let clock = w(5);
        let level = if a & 1 << 26 != 0 && info >= 28 { self.signal(self.rx.slice(at + 24 + shift, info)) } else { -100 };
        // Its four last bytes are the sum of the air.
        let f = self.rx.slice(at + 24 + info + shift, len - 4).to_vec();
        if f[0] & 0x0C == 4 {
            return None;
        }
        let ours = self.joined.as_ref().is_some_and(|b| f[10..16] == b.bssid);
        if ours && (level as i32) > -100 {
            self.level = if self.level == 0 { level as i32 * 16 } else { (self.level * 15 + level as i32 * 16) / 16 };
            self.heard = timer::uptime_ms();
        }
        let (data, secret) = self.seals.open(f, ours)?;
        Some(Said::Frame { data, channel: self.channel, signal: level, clock, secret })
    }

    /// The strength, from what the radio notes beside each frame.
    fn signal(&self, p: &[u8]) -> i8 {
        let dbm = |b: u8| (b as i32 - 110).max(-120);
        let v = if p[0] & 15 != 0 {
            let a = dbm(p[1]);
            if self.radios == 2 { a.max(dbm(p[2])) } else { a }
        } else {
            match self.model.id {
                D8723 => p[1] as i32 - 97,
                C8821 => {
                    let w = u32_at(p, 12);
                    let (fine, gain) = ((w >> 8 & 0x1F) as i32, ((w >> 13 & 7) | (w >> 23 & 1) << 3) as usize);
                    const A: [i8; 8] = [22, 8, -6, -22, -31, -40, -46, -52];
                    const B: [i8; 16] = [10, 6, 2, -2, -6, -10, -14, -17, -20, -24, -28, -31, -34, -37, -40, -44];
                    let g = if self.fuses.front == 0 { A.get(gain).copied().unwrap_or(-120) } else { B[gain] };
                    g as i32 - 2 * fine
                }
                B8822 => dbm(p[1]),
                C8822 => {
                    let gain = (p[2] & 0x3F) as i32;
                    let (lo, hi) = self.gains;
                    dbm(p[1]) + if gain < lo { (lo - gain) * 2 } else if gain > hi { (hi - gain) * 2 } else { 0 }
                }
            }
        };
        v.clamp(-110, -1) as i8
    }

    /// Every two seconds: how well it hears, and whether the network is still there.
    fn care(&mut self, now: u64) {
        let r = self.r;
        if self.search.is_none() {
            let false_ones = self.false_alarms();
            let level = self.level / 16;
            let rssi = (level + 100).clamp(0, 100) as u8;
            let floor = self.model.quietest;
            let (lo, hi) = if self.linked { (rssi.clamp(floor, 0x40), rssi.clamp(floor, 0x4B) + 15) } else { (floor, 0x2A) };
            let up = match false_ones {
                0..=250 => 0,
                251..=500 => 2,
                501..=750 => 3,
                _ => 4,
            };
            let g = (self.gain + up).saturating_sub(2).clamp(lo.min(hi), hi);
            if g != self.gain {
                self.set_gain(g);
            }
            if self.linked {
                self.ask(0x42 | (rssi as u32) << 24, 0);
                if now > self.heard + 2000 {
                    // Are you there?
                    self.nap(false);
                }
                if now > self.heard + 8000 {
                    let mut data = alloc::vec![0; 12];
                    data[8] = 200;
                    self.heard = now;
                    self.inbox.push_back(Said::Note { group: 3, code: 0xF6, data });
                }
            }
        }
        if r.r32(0xF0) == ALL || r.r8(0x100) == 0 {
            self.dead = true;
        }
    }

    /// Times it thought it heard something and it was nothing, since the last look.
    fn false_alarms(&self) -> u32 {
        if self.model.id == D8723 {
            return self.false_alarms_23();
        }
        let r = &self.r;
        if self.model.id == C8822 {
            let slow = if r.r32(0x1C3C) & 2 != 0 { r.r16(0x1A5C) as u32 } else { 0 };
            let half = |at| (r.r32(at) & 0xFFFF) + (r.r32(at) >> 16);
            let n = (r.r32(0x2D04) >> 16) + half(0x2D08) + (r.r32(0x2D0C) & 0xFFFF) + half(0x2D10) + half(0x2D20);
            for m in [0xC000, 0x3000] {
                r.put(0x1A2C, m, 0);
                r.put(0x1A2C, m, 2);
            }
            r.c32(0x1D2C, 1 << 31, 0);
            r.c32(0x1EB4, 0, 1 << 25);
            r.c32(0x1EB4, 1 << 25, 0);
            r.c32(0x1D2C, 0, 1 << 31);
            return n + slow;
        }
        let slow = if r.r32(0x808) & 1 << 28 != 0 { r.r16(0xA5C) as u32 } else { 0 };
        let n = r.r16(0xF48) as u32 + slow;
        r.c32(0x9A4, 0, 1 << 17);
        r.c32(0x9A4, 1 << 17, 0);
        r.c32(0xA2C, 1 << 15, 0);
        r.c32(0xA2C, 0, 1 << 15);
        r.c32(0xB58, 0, 1);
        r.c32(0xB58, 1, 0);
        n
    }

    // ---- networks ----

    /// Looks for networks (or for one that hides). Those found arrive as frames; at the end, note 1/0F.
    pub fn search(&mut self, name: Option<&[u8]>, calmly: bool) -> Done {
        let name = name.unwrap_or(&[]).to_vec();
        let last = if self.model.id == D8723 { 14 } else { 255 };
        let channels = CHANNELS.into_iter().filter(|c| *c <= last).collect();
        self.search = Some(Search { channels, next: 0, until: 0, name, calm: calmly && self.joined.is_some(), home: true });
        Ok(())
    }

    fn go_on(&mut self, now: u64) {
        let Some(mut s) = self.search.take() else { return };
        if now < s.until {
            self.search = Some(s);
            return;
        }
        let home = self.joined.as_ref().map(|b| b.channel);
        if s.calm && !s.home || s.next >= s.channels.len() {
            if let Some(c) = home.filter(|c| *c != self.channel) {
                let _ = self.tune_to(c);
                self.nap(false);
            }
            self.set_gain(self.gain);
            (s.home, s.until) = (true, now + 120);
            if s.next >= s.channels.len() {
                self.heard = now;
                self.inbox.push_back(Said::Note { group: 1, code: 0x0F, data: Vec::new() });
                return;
            }
        } else {
            if s.calm {
                // The network keeps what is for us meanwhile.
                self.nap(true);
                thread::sleep_ms(3);
            }
            let ch = s.channels[s.next];
            s.next += 1;
            s.home = false;
            // As sensitive as it can be.
            let g = self.gain;
            self.set_gain(if self.model.id == D8723 { 0x20 } else { 0x1C });
            self.gain = g;
            let _ = self.tune_to(ch);
            // On the channels of the radars it only listens.
            let quiet = (52..=144).contains(&ch);
            if !quiet {
                let f = mlme::probe(&self.mac, &s.name, ch);
                self.slowest = if ch <= 14 { 0 } else { 4 };
                self.put(&f, true);
                self.put(&f, true);
            }
            s.until = now + if quiet { 110 } else { 50 };
        }
        self.search = Some(s);
        self.slow_again();
    }

    fn slow_again(&mut self) {
        let Some(b) = &self.joined else { return };
        let slowest = |must: u8| b.rates.iter().filter(|r| **r & must == must).filter_map(|r| rate_number(*r)).min();
        self.slowest = slowest(0x80).or(slowest(0)).unwrap_or(0).max(if b.channel <= 14 { 0 } else { 4 });
    }

    /// Tells the network whether we are listening.
    fn nap(&mut self, asleep: bool) {
        let Some(b) = &self.joined else { return };
        let mut f = alloc::vec![0x48, if asleep { 0x11 } else { 1 }, 0, 0];
        for m in [b.bssid, self.mac, b.bssid] {
            f.extend_from_slice(&m);
        }
        f.extend_from_slice(&[0, 0]);
        self.slow_again();
        self.put(&f, true);
    }

    /// Goes to the channel of the network it is going to join.
    pub fn tune(&mut self, b: &Bss) -> Done {
        self.search = None;
        (self.linked, self.seals) = (false, Seals::new());
        self.level = b.signal as i32 * 16;
        self.tune_to(b.channel)?;
        self.set_gain((b.signal as i32 + 100).clamp(self.model.quietest as i32, 0x30) as u8);
        let r = self.r;
        for (i, x) in b.bssid.iter().enumerate() {
            r.w8(0x618 + i as u64, *x);
        }
        let slot = if b.short_slot || b.channel > 14 { 9 } else { 20 };
        r.w8(0x51B, slot);
        let sifs = if b.channel > 14 { 16 } else { 10 };
        r.w32(0x508, 0xA400 | 3 * slot as u32 + sifs);
        self.calibrate();
        self.joined = Some(b.clone());
        self.slow_again();
        // The other side is number 0. What it understands, for the card to choose each time.
        self.ask(1 | 1 << 8, 0);
        self.rates();
        Ok(())
    }

    fn rates(&mut self) {
        let Some(b) = &self.joined else { return };
        let near = b.channel <= 14;
        let all = b.rates.iter().filter_map(|r| rate_number(*r)).filter(|n| near || *n >= 4).fold(0u32, |m, n| m | 1 << n);
        let all = if all == 0 { if near { 0xF } else { 0xFF0 } } else { all };
        let set = if all & 0xF != 0 { 6 } else { 7 };
        self.ask(0x40 | set << 16 | 1 << 21 | 1 << 30, all);
    }

    /// The network has accepted us with number `id`.
    pub fn accepted(&mut self, _: &Bss, id: u16) -> Done {
        let r = self.r;
        r.put(0x100, 3 << 16, 2);
        r.put(0x6A8, 0x7FF, id as u32);
        self.linked = true;
        self.heard = timer::uptime_ms();
        self.ask(0x2C, 0);
        self.rates();
        let rssi = (self.level / 16 + 100).clamp(0, 100) as u32;
        self.ask(0x42 | rssi << 24, 0);
        Ok(())
    }

    pub fn key(&mut self, k: &Key) -> Done {
        self.seals.set(k);
        Ok(())
    }

    /// The rules used are already good in every country.
    pub fn country(&mut self, _: [u8; 2], _: u8) -> Done {
        Ok(())
    }

    pub fn room(&self) -> bool {
        self.search.as_ref().is_none_or(|s| s.home) && self.data.waiting(&self.r) < TX_N - 16
    }

    /// A frame to the air. `plain`: at the slowest rate; if not, the card chooses. `seal`: encrypted.
    pub fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool {
        let h = mlme::header(f);
        if self.dead || f.len() < h || f.len() > SLOT - TXD - 32 {
            return false;
        }
        if self.search.as_ref().is_some_and(|s| !s.home) {
            // Back to our channel: this does not wait.
            let mut s = self.search.take();
            if let (Some(s), Some(b)) = (&mut s, &self.joined) {
                let c = b.channel;
                let _ = self.tune_to(c);
                (s.home, s.until) = (true, timer::uptime_ms() + 200);
                self.slow_again();
            }
            self.search = s;
        }
        if seal && f[0] & 0x0C == 8 {
            return self.seals.seal(f).is_some_and(|f| self.put(&f, plain));
        }
        self.put(f, plain)
    }

    fn put(&mut self, f: &[u8], plain: bool) -> bool {
        let ring = if plain { &mut self.talk } else { &mut self.data };
        if ring.waiting(&self.r) >= TX_N - 2 {
            return false;
        }
        self.seq = (self.seq + 1) & 0xFFF;
        let mut f = f.to_vec();
        // Pieces are not made: only the number.
        f[22..24].copy_from_slice(&(self.seq << 4).to_le_bytes());
        let near = self.channel <= 14;
        let txd = self.model.txd;
        let mut d = [0u32; 12];
        d[0] = f.len() as u32 | (txd as u32) << 16 | 1 << 26;
        if f[4] & 1 != 0 {
            d[0] |= 1 << 24;
        }
        d[1] = if plain { 18 << 8 } else { 0 } | if near { 6 } else { 7 } << 16;
        if plain {
            d[3] = 1 << 8 | 1 << 10;
            d[4] = self.slowest as u32;
        } else {
            d[4] = 11;
        }
        if self.model.id == D8723 {
            // It may go down to the slowest rate.
            d[4] |= 0x1F << 8;
        }
        d[9] = (self.seq as u32) << 12;
        let head = self.sign(d);
        let ring = if plain { &mut self.talk } else { &mut self.data };
        Self::add(&self.r, ring, &head[..txd], &f);
        true
    }
}
