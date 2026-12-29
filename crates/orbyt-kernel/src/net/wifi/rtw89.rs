//! Realtek Wi-Fi 6 chips on PCI Express: RTL8852AE and RTL8852BE, in many laptops with an AMD or
//! Intel processor since 2021 (Linux: rtw89). The card runs a program of its own, but the radio is set
//! up from here (rtw89cal.rs), with the numbers Realtek publishes for each chip
//! (firmware/realtek/rtw8852*.tab, tools/make_rtw89_tables.py).
//!
//! Plain 802.11a/g for now, up to 54 Mbit/s: it works with any access point. The encryption is
//! done here too, not in the card.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::base::{delay_us, low, u16_at, u32_at, wide_awake, Seals};
use super::mlme::{self, Bss, Key, Mac};
use super::{Done, Said};
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, thread, timer};

#[path = "rtw89cal.rs"]
mod radio;

const ALL: u32 = !0;
const TX_N: usize = 256;
const SLOT: usize = 2048;
/// What goes before a frame: about it, how to send it, and where it is.
const PAGE: usize = 128;
const RX_N: usize = 256;
const RX_SIZE: usize = 0x2CEA;
const RX_STEP: usize = 12288;
const REPORTS_N: usize = 256;
const REPORT: usize = 4096;
/// Largest piece of its program sent in one go.
const PIECE: usize = 2020;
const MUTE: &str = "la tarjeta Wi-Fi Realtek no contesta";
const BAD: &str = "el firmware del Wi-Fi está dañado";
/// What it lets through once in a network, and what more it does while looking for them.
const FILTER: u32 = 0x0300_44BE;
const OPEN: u32 = 0x86;

struct Model {
    name: &'static str,
    fw: &'static str,
    tab: &'static str,
    /// It is an 8852B.
    b: bool,
}

fn model(vendor: u16, device: u16) -> Option<Model> {
    match (vendor, device) {
        (0x10EC, 0x8852 | 0xA85A) => {
            Some(Model { name: "Realtek RTL8852AE", fw: "rtw8852a_fw.bin", tab: "rtw8852a.tab", b: false })
        }
        (0x10EC, 0xB852 | 0xB85B) => {
            Some(Model { name: "Realtek RTL8852BE", fw: "rtw8852b_fw.bin", tab: "rtw8852b.tab", b: true })
        }
        _ => None,
    }
}

pub fn known(vendor: u16, device: u16) -> bool {
    model(vendor, device).is_some()
}

/// The first of these cards there is, not started yet. `None` if there is none.
pub fn find() -> Option<Done<Chip>> {
    let (d, m) = pci::devices().into_iter().find_map(|d| model(d.vendor_id, d.device_id).map(|m| (d, m)))?;
    Some(Chip::new(&d, m))
}

// ---- the registers ----

#[derive(Clone, Copy)]
struct Regs(u64);

impl Regs {
    fn r8(&self, at: u32) -> u8 {
        unsafe { read_volatile((self.0 + at as u64) as *const u8) }
    }
    fn r16(&self, at: u32) -> u16 {
        unsafe { read_volatile((self.0 + at as u64) as *const u16) }
    }
    fn r32(&self, at: u32) -> u32 {
        unsafe { read_volatile((self.0 + at as u64) as *const u32) }
    }
    fn w8(&self, at: u32, v: u8) {
        unsafe { write_volatile((self.0 + at as u64) as *mut u8, v) }
    }
    fn w16(&self, at: u32, v: u16) {
        unsafe { write_volatile((self.0 + at as u64) as *mut u16, v) }
    }
    fn w32(&self, at: u32, v: u32) {
        unsafe { write_volatile((self.0 + at as u64) as *mut u32, v) }
    }
    /// Clears `off` and sets `on`.
    fn c8(&self, at: u32, off: u8, on: u8) {
        self.w8(at, self.r8(at) & !off | on);
    }
    fn c16(&self, at: u32, off: u16, on: u16) {
        self.w16(at, self.r16(at) & !off | on);
    }
    fn c32(&self, at: u32, off: u32, on: u32) {
        self.w32(at, self.r32(at) & !off | on);
    }
    fn get(&self, at: u32, mask: u32) -> u32 {
        (self.r32(at) & mask) >> mask.trailing_zeros()
    }
    fn put(&self, at: u32, mask: u32, v: u32) {
        let v = v << mask.trailing_zeros() & mask;
        self.w32(at, if mask == ALL { v } else { self.r32(at) & !mask | v });
    }
    /// Until those bits are like that. Short waits do not let others work meanwhile.
    fn wait(&self, at: u32, mask: u32, v: u32, us: u64) -> bool {
        let t0 = timer::now_ns();
        let mut n = 0;
        loop {
            if self.r32(at) & mask == v {
                return true;
            }
            if timer::now_ns() - t0 > us * 1000 && n > 10 {
                return false;
            }
            n += 1;
            if us > 10_000 && n > 100 {
                thread::sleep_ms(1);
            } else {
                delay_us(1);
            }
        }
    }
    /// Its analog part has registers behind these.
    fn deep(&self, at: u32, v: u32, mask: u32) -> bool {
        self.w32(0x270, at | v << 8 | mask << 16 | 1 << 31);
        self.wait(0x270, 1 << 31, 0, 50_000)
    }
    fn deep_read(&self, at: u32) -> u8 {
        self.w32(0x270, at | 1 << 24 | 1 << 31);
        self.wait(0x270, 1 << 31, 0, 50_000);
        (self.r32(0x270) >> 8) as u8
    }
}

// ---- the rings ----

/// Things to send. `index`, `count` and `base` are its registers.
struct Ring {
    regs: (u32, u32, u32),
    list: DmaBuf,
    pages: DmaBuf,
    bufs: DmaBuf,
    at: usize,
    /// Pages it has not given back yet, and since when.
    busy: Vec<u64>,
}

impl Ring {
    fn new(count: u32, index: u32, base: u32) -> Done<Self> {
        Ok(Self {
            regs: (count, index, base),
            list: low(4096)?,
            pages: low(TX_N * PAGE)?,
            bufs: low(TX_N * SLOT)?,
            at: 0,
            busy: alloc::vec![0; TX_N],
        })
    }
    fn reset(&mut self) {
        self.at = 0;
        self.busy.fill(0);
    }
    /// Those it has not taken.
    fn waiting(&self, r: &Regs) -> usize {
        let taken = (r.r32(self.regs.1) >> 16) as usize % TX_N;
        (self.at + TX_N - taken) % TX_N
    }
    fn room(&self, r: &Regs) -> bool {
        self.busy[self.at] == 0 && self.waiting(r) < TX_N - 2
    }
    fn push(&mut self, r: &Regs, at: u64, len: usize) {
        self.list.w32(self.at * 8 + 4, at as u32);
        self.list.w32(self.at * 8, len as u32 | 0x4000 << 16);
        self.at = (self.at + 1) % TX_N;
        fence(Ordering::SeqCst);
        r.w16(self.regs.1, self.at as u16);
    }
}

/// All the rings it has to send: count, index and base registers, and what of its memory each gets.
const RINGS: [(u32, u32, u32, u32); 13] = [
    (0x1024, 0x1058, 0x1110, 0x1200),
    (0x1026, 0x105C, 0x1118, 0x1204),
    (0x1028, 0x1060, 0x1120, 0x1208),
    (0x102A, 0x1064, 0x1128, 0x120C),
    (0x102C, 0x1068, 0x1130, 0x1210),
    (0x102E, 0x106C, 0x1138, 0x1214),
    (0x1030, 0x1070, 0x1140, 0x1218),
    (0x1032, 0x1074, 0x1148, 0x121C),
    (0x1034, 0x1078, 0x1150, 0x1220),
    (0x1036, 0x107C, 0x1158, 0x1224),
    (0x1338, 0x137C, 0x1358, 0x1320),
    (0x133A, 0x1380, 0x1360, 0x1324),
    (0x1038, 0x1080, 0x1160, 0x1228),
];
const DATA: usize = 0;
const TALK: usize = 8;
const ORDERS: usize = 12;

// ---- the orders ----

/// What an order is written with.
struct Text(Vec<u8>);

impl Text {
    fn w(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn zeros(mut self, words: usize) -> Self {
        self.0.resize(self.0.len() + words * 4, 0);
        self
    }
}
fn text() -> Text {
    Text(Vec::new())
}

/// The kind of an order: set, class and number.
type Kind = (u32, u32, u32);

struct Search {
    channels: Vec<u8>,
    next: usize,
    until: u64,
    name: Vec<u8>,
    calm: bool,
    home: bool,
}

#[derive(Default)]
struct Fuses {
    /// Empty until they are read.
    map: Vec<u8>,
    cal: Vec<u8>,
    good: bool,
}

/// What its fuses say of who can sign its program, if somebody must.
#[derive(Default, Clone, Copy)]
struct Lock {
    on: bool,
    /// In the files of before: which of the signatures.
    old: Option<usize>,
    new: Option<(u32, u32, u32)>,
}

/// A frame waiting to know how strong it was heard.
struct Early {
    data: Vec<u8>,
    secret: bool,
    clock: u32,
    channel: u8,
    ours: bool,
}

pub struct Chip {
    pub name: &'static str,
    pub mac: Mac,
    pub dead: bool,
    pub inbox: VecDeque<Said>,
    r: Regs,
    b: bool,
    tables: Vec<(String, Vec<u8>)>,
    fw: Vec<u8>,
    fuses: Fuses,
    lock: Lock,
    /// Which cut of the chip it is, and of its analog part.
    cut: u8,
    deep_cut: u8,
    data: Ring,
    talk: Ring,
    orders: Ring,
    /// The rings nobody uses.
    unused: DmaBuf,
    rx_list: DmaBuf,
    rx: DmaBuf,
    rx_at: usize,
    reports_list: DmaBuf,
    reports: DmaBuf,
    reports_at: usize,
    order_no: u8,
    seq: u16,
    channel: u8,
    /// Its power is measured by itself all the time.
    measures: bool,
    /// Gains of the radio by band and path, and what was in two registers before touching them.
    gains: radio::Gains,
    bases: (i32, i32),
    joined: Option<Bss>,
    linked: bool,
    slowest: u32,
    seals: Seals,
    early: Vec<Early>,
    early_no: u32,
    early_since: u64,
    heard: u64,
    /// x16.
    level: i32,
    next_care: u64,
    search: Option<Search>,
}

const CHANNELS: [u8; 38] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132,
    136, 140, 144, 149, 153, 157, 161, 165,
];

/// Rates as the card numbers them.
fn rate_number(r: u8) -> Option<u32> {
    let r = r & 0x7F;
    let slow = mlme::SLOW.iter().position(|x| x & 0x7F == r);
    slow.or(mlme::FAST.iter().position(|x| *x == r).map(|i| i + 4)).map(|i| i as u32)
}

impl Chip {
    fn new(d: &pci::PciDevice, m: Model) -> Done<Self> {
        let r = Regs(pci::open(d, 2, 0x8_0000).ok_or("no se ve la tarjeta Wi-Fi Realtek")?);
        wide_awake(d, false);
        let id = r.r32(0xF0);
        if id == ALL {
            return Err(MUTE);
        }
        let fw = crate::firmware::load(m.fw)?;
        let tab = crate::firmware::load(m.tab)?;
        let mut tables = Vec::new();
        let mut at = 8;
        while tab.starts_with(b"ORBYTR89") && at + 32 <= tab.len() {
            let n = u32_at(&tab, at + 28) as usize;
            let name = tab[at..at + 28].iter().take_while(|c| **c != 0).map(|c| *c as char).collect();
            tables.push((name, tab.get(at + 32..at + 32 + n).ok_or("datos del Wi-Fi estropeados")?.to_vec()));
            at += 32 + n;
        }
        if tables.is_empty() {
            return Err("datos del Wi-Fi estropeados");
        }
        let mut cut = (id >> 12 & 15) as u8;
        if !m.b && cut <= 1 {
            // The first two say the same.
            cut = if r.r32(0x2D0) == 0xDEAD_BEEF { 0 } else { 1 };
        }
        let ring = |i: usize| Ring::new(RINGS[i].0, RINGS[i].1, RINGS[i].2);
        Ok(Self {
            name: m.name,
            mac: [0; 6],
            dead: true,
            inbox: VecDeque::new(),
            r,
            b: m.b,
            tables,
            fw,
            fuses: Fuses::default(),
            lock: Lock::default(),
            cut,
            deep_cut: 0,
            data: ring(DATA)?,
            talk: ring(TALK)?,
            orders: ring(ORDERS)?,
            unused: low(4096)?,
            rx_list: low(4096)?,
            rx: low(RX_N * RX_STEP)?,
            rx_at: 0,
            reports_list: low(4096)?,
            reports: low(REPORTS_N * REPORT)?,
            reports_at: 0,
            order_no: 0,
            seq: 0,
            channel: 0,
            measures: false,
            gains: Default::default(),
            bases: (0, 0),
            joined: None,
            linked: false,
            slowest: 0,
            seals: Seals::new(),
            early: Vec::new(),
            early_no: 0,
            early_since: 0,
            heard: 0,
            level: 0,
            next_care: 0,
            search: None,
        })
    }

    fn part(&self, name: &str) -> &[u8] {
        self.tables.iter().find(|t| t.0 == name).map_or(&[], |t| &t.1)
    }

    // ---- on and off ----

    pub fn stop(&mut self) {
        if !self.dead && self.r.r32(0xF0) != ALL {
            self.hold(true);
            thread::sleep_ms(5);
            self.wires_off();
            let _ = self.power(false);
        }
        self.dead = true;
        self.inbox.clear();
        self.early.clear();
        self.measures = false;
        (self.joined, self.linked, self.seals, self.search) = (None, false, Seals::new(), None);
    }

    /// From nothing to a card that listens.
    pub fn start(&mut self) -> Done {
        self.stop();
        if self.r.r32(0xF0) == ALL {
            return Err(MUTE);
        }
        if self.fuses.map.is_empty() {
            // The first time, only to know who it is.
            self.power_on()?;
            if self.b {
                self.deep_cut = self.r.deep_read(0x41) & 15;
            }
            self.read_lock()?;
            let done = self.load().and_then(|_| self.read_fuses());
            self.wires_off();
            let _ = self.power(false);
            done?;
        }
        self.power_on()?;
        let done = self.wake();
        if done.is_err() {
            self.wires_off();
            let _ = self.power(false);
        }
        done?;
        self.dead = false;
        let now = timer::uptime_ms();
        (self.next_care, self.heard) = (now + 2000, now);
        serial_println!(
            "[OK] {}: corte {}.{}, módulo {}, {:02x?}{}",
            self.name,
            self.cut,
            self.deep_cut,
            self.front(),
            self.mac,
            if self.lock.on { ", firmada" } else { "" }
        );
        Ok(())
    }

    fn power_on(&mut self) -> Done {
        if self.r.get(0x3F0, 3 << 8) == 1 {
            // Somebody left it on.
            let _ = self.power(false);
        }
        if self.power(true).is_ok() {
            return Ok(());
        }
        let _ = self.power(false);
        self.power(true)
    }

    fn power(&mut self, on: bool) -> Done {
        match (self.b, on) {
            (false, _) => self.steps(if on { "on" } else { "off" }),
            (true, true) => self.power_on_b(),
            (true, false) => self.power_off_b(),
        }
    }

    /// The steps of the 8852A, from its table.
    fn steps(&self, list: &str) -> Done {
        let r = &self.r;
        for s in self.part(list).chunks_exact(8) {
            let (a, b) = (u32_at(s, 0), u32_at(s, 4));
            if a >> 24 >> self.cut & 1 == 0 {
                continue;
            }
            let (at, mask, v) = (a & 0xFFFF, b as u8, (b >> 8) as u8);
            match a >> 16 & 0xFF {
                0 => r.c8(at, mask, v & mask),
                1 => {
                    let t0 = timer::uptime_ms();
                    while r.r8(at) & mask != v & mask {
                        if timer::uptime_ms() > t0 + 2000 {
                            serial_println!("[WIFI][ERR] {}: {} se para en {:#x}", self.name, list, at);
                            return Err(MUTE);
                        }
                        delay_us(50);
                    }
                }
                _ => delay_us(at as u64),
            }
        }
        Ok(())
    }

    fn power_on_b(&self) -> Done {
        let r = &self.r;
        let ok = |x: bool| if x { Ok(()) } else { Err(MUTE) };
        r.w16(0x228, 0x4F42);
        r.c32(4, 0x1800, 0);
        r.c32(4, 0, 1 << 18);
        r.c32(0x90, 0, 2);
        r.c32(4, 1 << 15, 0);
        r.c32(4, 1 << 10, 0);
        ok(r.wait(4, 1 << 17, 1 << 17, 20_000))?;
        r.c32(0x20, 0, 1 << 23);
        ok(r.wait(0x20, 1 << 23, 1 << 23, 20_000))?;
        if self.front() == 5 {
            r.c32(0x400, 0xFF, 1 | 1 << 2 | 2 << 4 | 1 << 6);
        } else {
            r.c32(0x400, 3 | 3 << 4, 1 | 3 << 4);
        }
        r.c32(4, 0, 1 << 16);
        r.c32(4, 0, 1 << 8);
        ok(r.wait(4, 1 << 8, 0, 20_000))?;
        for v in [1, 0, 1, 0, 1] {
            r.c8(0x88, 1, v);
        }
        r.c32(0x70, 1 << 12, 0);
        r.c32(0x18, 0, 1 << 6);
        ok(r.deep(0x90, 0x40, 0x40))?;
        r.c32(0x18, 0, 1 << 5);
        for (v, m) in [(0x20, 0x20), (4, 4), (8, 8), (0, 0x10), (1, 1), (2, 2), (0, 0x80)] {
            ok(r.deep(0x90, v, m))?;
        }
        ok(r.deep(0xA1, 0, 2) && r.deep(0x24, 0, 0x70) && r.deep(0x26, 0, 15))?;
        r.c32(0xCC, 0, 4);
        r.c32(0, 0, 1 << 8);
        r.c32(0, 1 << 15, 0);
        thread::sleep_ms(1);
        r.c32(0, 1 << 14, 0);
        r.c32(0xCC, 4, 0);
        let trimmed = self.fuses.cal.get(0x69) == Some(&0xAA);
        if self.fuses.good && !trimmed {
            r.put(0x200, 15, 9);
            r.put(0x200, 15 << 22, 10);
            if self.cut == 1 {
                r.c32(0xCC, 0, 4);
                r.c16(0x7A, 15, 10);
                r.c32(0xCC, 4, 0);
            }
        }
        r.c32(0x8400, 0, 0x7FFF_8000);
        r.c32(0xC000, 0, 0x7000_803F);
        r.put(0x2D8, 0xF0, 1);
        Ok(())
    }

    fn power_off_b(&self) -> Done {
        let r = &self.r;
        r.w16(0x228, 0x4F42);
        for (v, m) in [(0x10, 0x10), (0, 8), (0, 4)] {
            r.deep(0x90, v, m);
        }
        r.deep(0x80, 0, 1);
        r.deep(0x81, 0, 1);
        for (v, m) in [(0x80, 0x80), (0, 2), (0, 1)] {
            r.deep(0x90, v, m);
        }
        r.c32(4, 0, 1 << 16);
        r.c32(0x2F0, 1 << 17, 0);
        r.c8(2, 3, 0);
        r.c32(0x18, 1 << 5, 0);
        r.deep(0x90, 0, 0x20);
        r.c32(0x18, 1 << 6, 0);
        r.deep(0x90, 0, 0x40);
        r.c32(4, 0, 1 << 9);
        let ok = r.wait(4, 1 << 9, 0, 20_000);
        r.w32(0x90, 0x1_A0B2);
        r.c32(0x10, 0, 1 << 10);
        r.put(0x200, 3 << 17, 3);
        r.c32(4, 0, 1 << 10);
        if ok { Ok(()) } else { Err(MUTE) }
    }

    // ---- the way to its memory ----

    /// Registers of the link itself.
    fn link(&self, at: u32, fast: bool, write: Option<u16>) -> u16 {
        let r = &self.r;
        let page = if fast { 2 } else { 0 } + (at >= 0x20) as u16;
        r.w8(0x10A0, at as u8 & 0x1F);
        r.c16(0x10A0, 3 << 12, page << 12);
        let bit = if let Some(v) = write {
            r.w16(0x10A4, v);
            1u32 << 8
        } else {
            1 << 9
        };
        r.c16(0x10A0, 0, bit as u16);
        r.wait(0x10A0, bit, 0, 2000);
        if write.is_none() { r.r16(0x10A6) } else { 0 }
    }
    fn link_bits(&self, at: u32, fast: bool, off: u16, on: u16) {
        let v = self.link(at, fast, None);
        self.link(at, fast, Some(v & !off | on));
    }

    fn stops(&self) -> u32 {
        if self.b { 0x7_0F00 } else { 0x7_FF00 }
    }

    fn forget_places(&self) {
        let r = &self.r;
        r.c32(0x1014, 0, if self.b { 0x70F } else { 0x7FF });
        if !self.b {
            r.c32(0x1314, 0, 3);
        }
        r.c32(0x1018, 0, 3);
    }

    fn wires_off(&self) {
        let r = &self.r;
        r.c32(0x74, 1 << 5, 0);
        if !self.b {
            r.c32(0x8410, 0, 1 << 4);
        }
        r.c32(0x1010, 0, 1 << 20);
        r.c32(0x1000, 0x2800, 0);
        self.forget_places();
    }

    /// The rings, empty, and the wires ready to carry. Only those of the orders, until it runs.
    fn wires(&mut self) -> Done {
        let r = self.r;
        if !self.b {
            r.c32(0x1000, 0, 4);
        }
        r.c32(0x1008, 1 << 5, 0);
        if !self.b {
            for fast in [false, true] {
                self.link_bits(0x24, fast, 0xF00, 0);
                self.link_bits(0x26, fast, 0xC000, 0);
            }
        }
        r.c32(4, 1 << 14, 0);
        r.c32(0x70, 1 << 14, 1 << 15);
        if self.b {
            self.link_bits(0x1B, false, 0xF000, 1 << 12);
            self.link_bits(0x1D, false, 0xC, 0xC);
        }
        r.c32(0x74, 0, 1 << 5);
        r.c32(0x13F0, 1 << 4, 0);
        r.c32(0x11D8, 0xF0, 8 << 4 | 3);
        r.c32(0x11C0, 0, 3);
        r.c32(0x13F0, 3, 1);
        if !self.b {
            r.c32(0x13F0, 0, 1 << 20);
        }
        r.c32(0x1000, 0, 0xC0_0000);
        r.c32(0x1010, 0, 1 << 19);
        // Everything quiet, and from the first place.
        r.c32(0x1010, 0, 1 << 20);
        r.c32(0x1000, 0x2800, 0);
        let quiet = r.wait(0x101C, self.stops(), 0, 100_000) && (self.b || r.wait(0x131C, 3, 0, 100_000));
        if !quiet {
            serial_println!("[WIFI] {}: los cables siguen ocupados ({:#x})", self.name, r.r32(0x101C));
        }
        self.forget_places();
        r.c32(0x1000, 1 << 5 | 1 << 4 | 1 << 18, 0);
        r.put(0x1000, 7 << 8, 7);
        r.put(0x1000, 7 << 14, 3);
        r.c32(0x1000, 0, 1 << 12);
        r.put(0x13F0, 7 << 16, 7);
        r.put(0x1004, 15 << 24, 1);
        r.put(0x1004, 15 << 16, 1);
        r.c32(0x8810, 1, 0);
        r.c32(0x9A00, 0, 2);
        self.places();
        r.c32(0x1000, 0, 1 << 3);
        r.wait(0x1000, 1 << 3, 0, 1000);
        r.c32(0x1010, 0, self.stops());
        if !self.b {
            r.c32(0x1310, 0, 3);
        }
        r.c32(0x1010, 1 << 18, 0);
        r.c32(0x1010, 1 << 20, 0);
        r.c32(0x1000, 0, 0x2800);
        // Nobody waits for its interrupts: it is looked at.
        for at in [0x1A0, 0x10B0, 0x13B0] {
            r.w32(at, 0);
        }
        Ok(())
    }

    fn places(&mut self) {
        let r = self.r;
        for q in [&mut self.data, &mut self.talk, &mut self.orders] {
            q.reset();
        }
        for (i, (count, _, base, share)) in RINGS.into_iter().enumerate() {
            // The 8852B has only one of its two radios' worth of rings.
            if self.b && matches!(i, 4..=7 | 10 | 11) {
                continue;
            }
            let list = match i {
                DATA => &self.data.list,
                TALK => &self.talk.list,
                ORDERS => &self.orders.list,
                _ => &self.unused,
            };
            r.w16(count, TX_N as u16);
            let (start, most, least) = match (self.b, i) {
                (_, 0..=7) => (i as u32 * 5, 5, 2),
                (false, 12) => (60, 4, 1),
                (false, _) => (i as u32 * 5, 5, 1),
                (true, 12) => (28, 4, 1),
                (true, _) => (20 + (i as u32 - 8) * 4, 4, 1),
            };
            r.w32(share, start | most << 8 | least << 16);
            r.w32(base, list.phys() as u32);
            r.w32(base + 4, 0);
        }
        for i in 0..RX_N {
            self.rx_list.w32(i * 8, RX_SIZE as u32);
            self.rx_list.w32(i * 8 + 4, (self.rx.phys() + (i * RX_STEP) as u64) as u32);
        }
        for i in 0..REPORTS_N {
            self.reports_list.w32(i * 8, REPORT as u32);
            self.reports_list.w32(i * 8 + 4, (self.reports.phys() + (i * REPORT) as u64) as u32);
        }
        (self.rx_at, self.reports_at) = (0, 0);
        for (count, base, list, n) in [(0x1020, 0x1100, &self.rx_list, RX_N), (0x1022, 0x1108, &self.reports_list, REPORTS_N)] {
            r.w16(count, n as u16);
            r.w32(base, list.phys() as u32);
            r.w32(base + 4, 0);
        }
        fence(Ordering::SeqCst);
    }

    // ---- how its memory is shared out ----

    fn share(&self, loading: bool) -> Done {
        let r = &self.r;
        const FUNCTIONS: u32 = 0x480_0000;
        r.c32(0x8400, FUNCTIONS, 0);
        r.c32(0x8404, 0, FUNCTIONS);
        // Pages of notes and pages of data.
        let (notes, all_notes, data) = match (self.b, loading) {
            (false, false) => (4095, 4096, 1520),
            (false, true) => (0, 4096, 64),
            (true, false) => (510, 512, 496),
            (true, true) => (0, 1024, 64),
        };
        // Those of notes are of 64 bytes, and those of data of 128 and go behind.
        r.c32(0x8C08, 0x1FFF_3F03, notes << 16);
        r.c32(0x9008, 0x1FFF_3F03, data << 16 | (all_notes * 64 / 0x2000) << 8 | 1);
        type Shares = ([u32; 4], [u32; 11], [u32; 11]);
        let (n, least, most): Shares = if self.b {
            ([446, 48, 0, 16], [147, 0, 16, 20, 17, 13, 89, 0, 32, 14, 8], [147, 0, 16, 20, 157, 13, 229, 0, 172, 14, 24])
        } else {
            (
                [3792, 196, 0, 107],
                [264, 0, 16, 20, 26, 13, 356, 0, 32, 40, 8],
                [264, 0, 32, 20, 64, 13, 1101, 0, 64, 128, 120],
            )
        };
        let program = [0, 0, 16, 48, 0, 0, 0, 0, 0, 0, 0];
        let (n, least, most) = if loading { ([0, n[1], 0, 0], program, program) } else { (n, least, most) };
        for (v, at) in n.into_iter().zip([0x8C40, 0x8C44, 0x8C4C, 0x8C50]) {
            r.w32(at, v | if loading { 0 } else { v << 16 });
        }
        for i in 0..11 {
            r.w32(0x9040 + 4 * i as u32, least[i] | most[i] << 16);
        }
        r.c32(0x8400, 0, FUNCTIONS);
        if !r.wait(0x8D00, 3, 3, 2000) || !r.wait(0x9100, 3, 3, 2000) {
            serial_println!("[WIFI][ERR] {}: su memoria no se ordena ({:#x} {:#x})", self.name, r.r32(0x8D00), r.r32(0x9100));
            return Err(MUTE);
        }
        Ok(())
    }

    /// Who may have how many pages on the way to the air.
    fn quotas(&self) {
        let r = &self.r;
        r.c32(0x8A00, 9, 0);
        // Least, most, and whose.
        let of = |i: usize| -> (u32, u32, u32) {
            match (self.b, i) {
                (false, 0..=3 | 9) => (128, 1896, 0),
                (false, 4..=7 | 11) => (128, 1896, 1),
                (false, 8) => (32, 1896, 0),
                (false, _) => (32, 1896, 1),
                (true, 0 | 1) => (5, 341, 0),
                (true, 2 | 3 | 8 | 9) => (4, 342, 0),
                (true, _) => (0, 0, 0),
            }
        };
        for i in (0..12).filter(|i| !self.b || !matches!(i, 4..=7 | 10 | 11)) {
            let (least, most, whose) = of(i);
            r.w32(0x8A10 + 4 * i as u32, least | most << 16 | whose << 31);
        }
        let (one, two) = if self.b { (446, 0) } else { (1896, 1896) };
        r.w32(0x8A90, one | two << 16);
        r.w32(0x8AA4, 0);
        r.w32(0x8A04, 2 | 40 << 16);
        r.w32(0x8A94, one + two);
        r.w32(0x8AA0, 0);
        r.c32(0x8A00, 6 | 0xFF0, 1 << 4);
        r.c32(0x8A00, 0, 9);
        delay_us(10);
    }

    // ---- its program ----

    fn load(&mut self) -> Done {
        let r = self.r;
        r.c32(0x1000, 0, 0x2800);
        r.w32(0x8400, 0x6044_0000);
        r.w32(0x8404, 0x4_0000);
        self.share(true)?;
        r.c32(0x8A00, 9, 0);
        r.w32(0x8A04, 40 << 16);
        r.c32(0x8A00, 3 << 10, 0);
        r.c32(0x8A00, 0, 8);
        self.wires()?;
        let fw = core::mem::take(&mut self.fw);
        let done = (0..5).fold(Err(MUTE), |done, i| match done {
            Err(BAD) => Err(BAD),
            Err(_) => {
                if i > 0 {
                    serial_println!("[WIFI] {}: su programa no arranca ({:#x}); otra vez", self.name, r.r32(0x1E0));
                }
                self.load_once(&fw)
            }
            ok => ok,
        });
        self.fw = fw;
        if done.is_err() && self.lock.on {
            return Err("esta tarjeta Wi-Fi solo acepta un firmware firmado que aún no está en OrbytOS");
        }
        done
    }

    fn load_once(&mut self, all: &[u8]) -> Done {
        let r = self.r;
        // The one for this cut, of the normal kind.
        if all.first() != Some(&0xFF) {
            return Err(BAD);
        }
        let one = all[16..].chunks_exact(16).take(all[1] as usize);
        let one = one.filter(|e| matches!(e[1], 1 | 5) && e[2] == 0 && e[0] <= self.cut).max_by_key(|e| (e[1], e[0])).ok_or(BAD)?;
        let (at, len) = (u32_at(one, 4) as usize, u32_at(one, 8) as usize);
        let fw = all.get(at..at + len).ok_or(BAD)?;
        // Its processor off, and on again waiting for it.
        r.c32(0x88, 2, 0);
        r.c32(0x1E0, 7, 0);
        r.c32(8, 1 << 14, 0);
        if self.b {
            r.c32(0x88, 4, 0);
            r.c32(0x88, 0, 4);
        } else {
            r.w32(0xC04, 0x1800_3040);
            r.w32(0x4_0000, 0);
            r.w32(0xC04, 0x1800_3044);
            r.c32(0x4_0000, 1, 0x100);
        }
        r.c32(0x88, 1, 0);
        r.c32(0x88, 0, 1);
        for a in [0x1F4, 0x1F8, 0x160, 0x164, 0x168, 0x16C] {
            r.w32(a, 0);
        }
        r.c32(8, 0, 1 << 14);
        r.c32(0x1E0, 0xE7, 1);
        if self.b {
            r.put(0xC00, 3 << 16, 2);
        }
        r.c16(0x1E6, 7, 0);
        r.c32(0x88, 0, 2);

        let word = |i: usize| u32_at(fw, i * 4);
        let count = (word(6) >> 8 & 0xFF) as usize;
        let base = 32 + count * 16;
        if count == 0 || count > 10 || base > fw.len() {
            return Err(BAD);
        }
        let head_len = if word(7) & 1 << 16 != 0 { (word(3) >> 16 & 0xFF) as usize } else { base };
        let mut head = fw[..base].to_vec();
        head[28..30].copy_from_slice(&(PIECE as u16).to_le_bytes());
        let mut parts: Vec<(usize, usize, Option<(usize, usize)>)> = Vec::new();
        let mut at = head_len;
        let mut signed = false;
        for i in 0..count {
            let s = 32 + i * 16;
            let w = u32_at(fw, s + 4);
            let sum = if w & 1 << 28 != 0 { 8 } else { 0 };
            let len = (w & 0xFF_FFFF) as usize + sum;
            let (mut keys, mut key, mut skip, mut take) = (0, None, false, len);
            if w >> 24 & 15 == 9 {
                let kind = u32_at(fw, s + 8);
                if kind & 0xFF == 0xFF {
                    (keys, key, skip) = self.signature(fw, at, at + len, sum)?;
                    skip |= signed;
                    signed |= !skip;
                } else {
                    keys = kind as usize * (512 + sum);
                    signed = true;
                    if let Some(i) = self.lock.old.filter(|i| self.lock.on && *i < kind as usize) {
                        key = Some((at + len + i * 512, 512));
                    }
                }
                if self.lock.on && self.b {
                    take = 960.min(len);
                    head[s + 4..s + 7].copy_from_slice(&(take as u32).to_le_bytes()[..3]);
                }
            }
            if !skip {
                parts.push((at, take, key));
            }
            at += len + keys;
        }
        if at != fw.len() {
            return Err(BAD);
        }
        if !r.wait(0x1E0, 2, 2, 400_000) {
            serial_println!("[WIFI][ERR] {}: no espera su programa ({:#x})", self.name, r.r32(0x1E0));
            return Err(MUTE);
        }
        let mut order = Vec::new();
        order.extend_from_slice(&(1 | 3 << 2 | (self.order_no as u32) << 24).to_le_bytes());
        order.extend_from_slice(&(head.len() as u32 + 8).to_le_bytes());
        order.extend_from_slice(&head);
        self.hand(&order, false)?;
        if !r.wait(0x1E0, 4, 4, 400_000) {
            return Err(MUTE);
        }
        r.w32(0x160, 0);
        r.w32(0x164, 0);
        for (at, len, key) in parts {
            let mut d = fw.get(at..at + len).ok_or(BAD)?.to_vec();
            if let Some((k, n)) = key.filter(|k| k.1 <= len && len <= PIECE) {
                d[len - n..].copy_from_slice(fw.get(k..k + n).ok_or(BAD)?);
            }
            for p in d.chunks(PIECE) {
                self.hand(p, true)?;
            }
        }
        thread::sleep_ms(5);
        if !r.wait(0x1E0, 7 << 5, 7 << 5, 400_000) {
            return Err(MUTE);
        }
        self.order_no = 0;
        Ok(())
    }

    /// The signatures after a part of its program: how long they are, the one for this card, and
    /// whether that part is for others.
    fn signature(&self, fw: &[u8], part: usize, at: usize, sum: usize) -> Done<(usize, Option<(usize, usize)>, bool)> {
        let half = |o: usize| u16_at(fw, at + o) as usize;
        let table = at + 32;
        let (raw, special) = (u32_at(fw, at + 12) as usize, *fw.get(at + 16).ok_or(BAD)? != 0);
        let (devices, pairs, customers, keys) = (*fw.get(at + 21).ok_or(BAD)? as usize, half(22), half(24), half(26));
        let marks = keys * customers * devices / 8 + if special { 8 } else { 0 };
        if fw.get(at + 20) != Some(&0) || marks + 32 != raw {
            return Err(BAD);
        }
        let one = match u16_at(fw, part + 60) >> 2 {
            0 => 512,
            n => n as usize,
        } + sum;
        let len = 32 + marks + pairs * one;
        if !self.lock.on {
            return Ok((len, None, false));
        }
        let mine = || -> Option<(usize, usize)> {
            let (device, customer, key) = self.lock.new?;
            let (device, customer, key) = (device as usize, customer as usize, key as usize);
            let bit = if device == 15 {
                special.then_some(customer * keys + key)?
            } else {
                (if special { 64 } else { 0 }) + (device * customers + customer) * keys + key
            };
            let table = fw.get(table..table + marks)?;
            if table.get(bit / 8)? >> (bit % 8) & 1 == 0 {
                return None;
            }
            let before: u32 = table[..bit / 8].iter().map(|b| b.count_ones()).sum();
            let before = before + (table[bit / 8] & ((1 << (bit % 8)) - 1)).count_ones();
            Some((at + raw + one * before as usize, one))
        };
        let version = u32_at(fw, part + 58);
        let key = if version == 0 { mine() } else { None };
        Ok((len, key, key.is_none()))
    }

    // ---- its fuses ----

    /// Some of them, as they are in it.
    fn burnt(&self, from: u32, n: u32) -> Done<Vec<u8>> {
        let r = &self.r;
        if self.b {
            r.c8(0xCC, 0, 4);
            r.c16(0, 0, 1 << 14);
            thread::sleep_ms(1);
            r.c16(0, 0, 1 << 15);
            r.c16(0, 1 << 8, 0);
            if self.cut == 0 {
                r.c32(0x38, 0, 1 << 19);
            }
        } else if r.get(0x38, 3 << 8) != 0 {
            r.put(0x38, 3 << 8, 0);
        }
        let mut out = Vec::with_capacity(n as usize);
        for a in from..from + n {
            r.w32(0x30, a << 16);
            if !r.wait(0x30, 1 << 29, 1 << 29, 100_000) {
                break;
            }
            out.push(r.r32(0x30) as u8);
        }
        if self.b {
            if self.cut == 0 {
                r.c32(0x38, 1 << 19, 0);
            }
            r.c16(0, 0, 1 << 8);
            r.c16(0, 1 << 15, 0);
            thread::sleep_ms(1);
            r.c16(0, 1 << 14, 0);
            r.c8(0xCC, 4, 0);
        }
        if out.len() == n as usize { Ok(out) } else { Err("no se leen los fusibles de la tarjeta Wi-Fi") }
    }

    fn read_lock(&mut self) -> Done {
        let d = self.burnt(0x5EC, 2)?;
        let (x, y) = (d[0] as u32, d[1] as u32);
        self.lock = Lock::default();
        if (x, y) == (0xFF, 0xFF) {
            return Ok(());
        }
        let who = (0xFF - x, 15 - (y & 15), 7 - (y >> 4 & 7));
        self.lock.old = [(0, 0, 0), (0, 1, 1)].iter().position(|w| *w == who);
        let (device, customer, key) = if self.b && (x, y) == (0xFF, 0x6E) {
            (10, 0, 0)
        } else {
            (x & 15, 0x1F - (x >> 4 | (y >> 6 & 1) << 4), 15 - (y & 15))
        };
        let device = match device {
            12 => Some(0),
            10 => Some(1),
            9 => Some(2),
            6 => Some(3),
            15 => Some(15),
            _ => None,
        };
        self.lock.new = device.map(|d| (d, customer, key));
        self.lock.on = self.lock.old.is_some() || self.lock.new.is_some();
        Ok(())
    }

    fn read_fuses(&mut self) -> Done {
        self.fuses.good = self.r.r16(0xA) & 1 << 5 != 0;
        let raw = self.burnt(0, 1216)?;
        self.fuses.cal = self.burnt(0x580, 128)?;
        // Kept folded: a block of eight at a time, and of it only what is not empty.
        let mut map = alloc::vec![0xFFu8; 2048];
        let mut i = 4;
        while i + 1 < raw.len() - 4 {
            let (h, l) = (raw[i], raw[i + 1]);
            if (h, l) == (0xFF, 0xFF) {
                break;
            }
            i += 2;
            let block = ((h as usize & 15) << 4 | l as usize >> 4) * 8;
            for k in (0..4).filter(|k| l >> k & 1 == 0) {
                if let (Some(d), Some(s)) = (map.get_mut(block + k * 2..block + k * 2 + 2), raw.get(i..i + 2)) {
                    d.copy_from_slice(s);
                }
                i += 2;
            }
        }
        self.mac.copy_from_slice(&map[0x400..0x406]);
        if self.mac == [0xFF; 6] || self.mac == [0; 6] || self.mac[0] & 1 != 0 {
            return Err("la tarjeta Wi-Fi no dice su dirección");
        }
        self.fuses.map = map;
        Ok(())
    }

    /// The kind of module around the chip.
    fn front(&self) -> u8 {
        self.fuses.map.get(0x2CA).copied().unwrap_or(0)
    }

    /// Bluetooth uses one of its antennas.
    fn shared(&self) -> bool {
        self.front() == 0 || self.front() % 2 == 1
    }

    // ---- all the rest of the start ----

    fn wake(&mut self) -> Done {
        self.load()?;
        self.radio_power(true);
        let r = self.r;
        r.w32(0x8400, 0xFB7D_0000);
        r.w32(0x8404, 0x0B1F_0000);
        r.c32(0xC004, 0, 0x4000_003F);
        r.c32(0xC000, 0, 0xF000_003F);
        r.c32(0x200, 0, 0xE000);
        self.share(false)?;
        self.quotas();
        self.rules()?;
        // Now the other rings too.
        if !self.b {
            r.c32(0x8410, 0, 1 << 5);
        }
        r.c32(0x8810, 0, 1);
        r.c32(0x9A00, 2, 0);
        r.c32(0x1010, self.stops(), 0);
        if !self.b {
            r.c32(0x1310, 3, 0);
        }
        r.c32(0x1010, 0x18_0000, 0);
        self.order((1, 9, 0x14), true, &[9, 0, 0, 0, 0x5E, 0, 0, 0])?;
        self.radio_power(false);
        self.radio_power(true);
        self.set_up_radio()?;
        self.notes(true);
        r.w16(0xC614, 0x58 >> 5 << 8 | 0xFF);
        self.introduce()?;
        self.tune_to(1);
        self.filter(true);
        Ok(())
    }

    fn radio_power(&self, on: bool) {
        let r = &self.r;
        match (self.b, on) {
            (true, true) => {
                r.c8(2, 0, 3);
                r.put(0x200, 3 << 17, 1);
                r.c32(0x2F0, 0, 1 << 17);
                r.c32(0x2F0, 1 << 17, 0);
                r.c32(0x2F0, 0, 1 << 17);
                r.deep(0x80, 0xC7, 0xFF);
                r.deep(0x81, 0xC7, 0xFF);
                r.w8(0x8040, 0xE);
            }
            (true, false) => {
                r.c32(0x2F0, 1 << 17, 0);
                r.c8(2, 3, 0);
                for a in [0x80, 0x81] {
                    let v = r.deep_read(a) & !7;
                    r.deep(a, v as u32, 0xFF);
                }
            }
            (false, true) => {
                r.c8(2, 0, 3);
                r.c32(0x2F0, 0, 0x8282);
                r.c8(0x8040, 0, 8);
            }
            (false, false) => {
                r.c8(0x8040, 8, 0);
                r.c32(0x2F0, 0x8282, 0);
                r.c8(2, 3, 0);
            }
        }
    }

    /// How it behaves on the air: times, answers and what it lets through.
    fn rules(&self) -> Done {
        let r = &self.r;
        let b = self.b;
        r.c8(0x9E10, 0, 1);
        if !r.wait(0x9E10, 1 << 31, 1 << 31, 2000) {
            return Err(MUTE);
        }
        r.c32(0x9E10, 1 << 28, 1 << 29);
        r.w32(0x9C04, 0x2A9_5A95);
        r.w32(0x9C14, 0xAA55);
        r.c32(0x9C00, 0, 3);
        r.w32(0x9C40, 0x10E_05F0);
        r.c32(0x9D00, 1 << 11, 0x70F);
        r.c32(0x9D04, 0, 3);

        r.put(0xC33C, 0x7F, 0x47);
        if b {
            r.c32(0xC3FC, 0, 2);
        }
        r.c32(0xC340, 1 << 5, 0);
        r.put(0xC338, 0x1F, 0x18);
        r.c32(0xCE34, 0, 0x7F_0101);
        r.wait(0xCE34, 1 << 8, 0, 2000);
        for a in [0xCE24, 0xCE28, 0xCE2C] {
            r.w32(a, 0x5555_5555);
        }
        r.w32(0xCE20, FILTER);
        r.w16(0xCE04, 0x7F);
        r.c32(0xC390, 0x8E1E_0100, 0x7121_00FF & !0x8E1E_0100);
        r.c32(0xCC00, 0x38_0000, 0);
        r.c32(0xCC04, 0x1F80_0000, 0);
        r.c32(0xCC80, 0xFF00, 0x403_0000 | 0xC4 << 8);
        r.c8(0xCE4A, 1, 0);
        r.c8(0xCE4B, 0, 1);
        r.c32(0xCC20, 1, 0);
        r.put(0xCA00, 0x7F << 16, 6);
        r.put(0xCA1C, 0xFF00, 0x77);
        r.put(0xCC04, 0xFFFF, if b { 0x110A } else { 0x150A });
        r.c32(0xCCB0, 0, 1 << 20);
        r.c32(0xCC08, 1 << 9 | 3 << 10, 2 << 10);
        r.put(0xCE3C, 3, 2);
        r.wait(0xCE3C, 3, 0, 1000);
        r.c8(0xCE3C, 0, 4);
        r.c16(0xCE02, 0xFFF0, 0x20F0);
        r.c8(0xCE00, 15, 1);
        // The longest it takes, in units of 512.
        r.put(0xCE20, 0x3F << 16, if b { 89 * 128 } else { 0x2EBE } / 512);
        if !b && self.cut == 1 {
            r.c16(0xCE02, 0xFF00, 0);
            r.c16(0xCE00, 0, 1 << 12);
        }
        r.c8(0xCE04, 1 << 4, 0);
        r.put(0xC088, 0xFFF, 0);
        r.put(0xC090, 0xF00, 3);
        r.c32(0xC624, 0xFFFC_0000, 4 << 24 | 1 << 18 | 1 << 16);
        r.c32(0xC6E8, 0x7F, 0x3F);
        r.c8(0xC600, 0x1C, 3);
        r.c8(0xC660, 0x30, 0x10);
        r.put(0xC618, 0xF_FFFF, 0x3_FF80);
        if b {
            r.c8(0xC804, 0x3F, 0);
        }
        r.put(0x9408, 3, 0);
        r.c32(0x9410, 0, 0xF00_0000);
        r.c32(0x9414, 0xFF_00FF, 255 << 16 | 30);
        Ok(())
    }

    /// Nothing more goes out, or it goes again.
    fn hold(&self, still: bool) {
        self.r.w16(0xC348, if still { 0 } else { 0xFFFF });
    }

    /// Whether it tells how strong each thing was heard.
    fn notes(&self, on: bool) {
        if on {
            self.r.w32(0xCE40, 0x2B);
            self.r.put(0x9C18, 3, 1);
        } else {
            self.r.c32(0xCE40, 1, 0);
        }
    }

    /// `open`: whatever is on the air, not only what is of our network.
    fn filter(&self, open: bool) {
        self.r.put(0xCE20, OPEN | 0x78, (if open { FILTER & !OPEN } else { FILTER } & 0xFE) >> 1);
    }

    // ---- orders ----

    /// Something for its program, as it is.
    fn hand(&mut self, d: &[u8], program: bool) -> Done {
        let r = self.r;
        if d.len() + 24 > SLOT {
            return Err(BAD);
        }
        let t0 = timer::uptime_ms();
        while self.orders.waiting(&r) >= TX_N - 2 {
            if timer::uptime_ms() > t0 + 500 {
                return Err(MUTE);
            }
            thread::sleep_ms(1);
        }
        let at = self.orders.at * SLOT;
        let b = self.orders.bufs.slice_mut(at, d.len() + 24);
        b[..24].fill(0);
        b[..4].copy_from_slice(&((ORDERS as u32) << 16 | (program as u32) << 20).to_le_bytes());
        b[8..12].copy_from_slice(&(d.len() as u32).to_le_bytes());
        b[24..].copy_from_slice(d);
        let at = self.orders.bufs.phys() + at as u64;
        self.orders.push(&r, at, d.len() + 24);
        Ok(())
    }

    /// An order. `done`: it says when it has done it.
    fn order(&mut self, (set, class, number): Kind, done: bool, d: &[u8]) -> Done {
        let n = self.order_no;
        self.order_no = n.wrapping_add(1);
        let head = set | class << 2 | number << 8 | (n as u32) << 24;
        let len = d.len() as u32 + 8 | ((n % 4 == 0) as u32) << 14 | (done as u32) << 15;
        let mut o = text().w(head).w(len).0;
        o.extend_from_slice(d);
        self.hand(&o, false)
    }

    /// Who we are: a station, with nobody yet.
    fn introduce(&mut self) -> Done {
        let r = self.r;
        self.port(0, 100, 1);
        if !self.lock.on {
            // What it keeps of each station, empty.
            for i in 0..4 {
                r.w32(0xC04, 0x1880_0000 + i * 4);
                r.w32(0x4_0000, 0);
            }
            r.w32(0xC04, 0x1884_0000);
            for (i, v) in [4, 0x400A_0004, 0, 0, 0, 0xE43_000B, 0, 0xB_8109].into_iter().enumerate() {
                r.w32(0x4_0000 + i as u32 * 4, v);
            }
        }
        self.order((1, 9, 8), false, &text().zeros(4).w(1).zeros(3).0)?;
        self.order((1, 8, 4), true, &text().w(1 << 13).0)?;
        self.order((1, 8, 0), true, &text().w(1 << 8 | 1 << 26).0)?;
        self.addresses([0; 6], 0)?;
        // How it sends to it: with both antennas, at the usual power.
        let mut t = [0u32; 17];
        t[0] = 1 << 7;
        t[1 + 6] = 3 << 16 | 1 << 22;
        t[9 + 5] = 7 << 9;
        t[9 + 6] = 0xFFFF_0000;
        t[9 + 7] = 0xF0C_0000;
        self.table(t)?;
        // How long each kind of traffic waits for its turn: background, video, voice and ours.
        for (kind, aifs, least, most, long) in [(0, 3, 4, 10, 0), (1, 7, 4, 10, 0), (2, 2, 3, 4, 94), (3, 2, 2, 3, 47)] {
            let us = 10 + aifs * 9;
            self.order((1, 9, 15), true, &text().w(kind << 5).w(us | least << 8 | most << 12 | long << 16).zeros(1).0)?;
        }
        Ok(())
    }

    fn table(&mut self, t: [u32; 17]) -> Done {
        let d: Vec<u8> = t.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.order((1, 5, 2), true, &d)
    }

    /// Our address and that of the network, for it to know what is for us.
    fn addresses(&mut self, them: Mac, id: u32) -> Done {
        let me = self.mac;
        let mix = |m: Mac| m.iter().fold(0, |a, b| a ^ *b) as u32;
        let kind = if self.linked { 2 } else { 0 };
        let four = |b: [u8; 4]| u32::from_le_bytes(b);
        let t = text()
            .w(0)
            .w(0x40 << 16)
            .w(1 | kind << 1 | mix(me) << 16 | mix(them) << 24)
            .w(0)
            .w(four([me[0], me[1], me[2], me[3]]))
            .w(four([me[4], me[5], them[0], them[1]]))
            .w(four([them[2], them[3], them[4], them[5]]))
            .w(0)
            .w(0)
            .w(if self.linked { id } else { 0 } | 2 << 16)
            .w(0)
            .w(0)
            .w(8 << 16)
            .w(1 | 0x3F << 2 | (them[0] as u32) << 16 | (them[1] as u32) << 24)
            .w(four([them[2], them[3], them[4], them[5]]));
        self.order((1, 6, 0), true, &t.0)
    }

    /// The clock of the network. `kind`: 0 nobody, 2 a network with an access point.
    fn port(&self, kind: u32, interval: u32, every: u32) {
        let r = &self.r;
        const CFG: u32 = 0xC400;
        if r.r32(CFG) & 4 != 0 {
            if !self.b {
                r.put(0xC404, 0xFF, 0);
                r.put(0xC404, 0xFFF << 16, 1);
                r.c16(0xC40E, 0xFFF, 0);
                r.c16(0xC40C, 0xFFF, 0);
            }
            thread::sleep_ms(2);
            r.c32(CFG, 1 << 16 | 1 << 2, 1 << 5);
            thread::sleep_ms(1);
        }
        let on = |bit: u32, x: bool| r.c32(CFG, bit, if x { bit } else { 0 });
        on(2, false);
        on(1, false);
        r.put(CFG, 3 << 10, kind);
        on(0x1_2000, kind != 0);
        on(1 << 4, kind == 2);
        on(1 << 3, kind == 2);
        on(1 << 12, false);
        r.c16(0xC414, 0xFFFF, interval as u16);
        r.c8(0xCA08, 0, 3);
        r.c16(0xC426, 0xFF00, (every as u16) << 8);
        r.c32(0xC63C, 0x1_0001, 0);
        r.c32(0xC404, 0xFFF_00FF, 0xC8 << 16 | 2);
        r.put(0xC408, 0xFFF << 16, 0);
        r.c16(0xC40E, 0xFFF, 5);
        r.put(0xC6A0, 0x3F, 0);
        r.c32(0xC568, 0xFF_FFFE, 0);
        on(1 << 2, true);
        delay_us(20);
        r.c16(0xC40C, 0xFFF, 0xA0);
        r.put(0xCE84, 0x7FF, 0);
    }

    // ---- what arrives ----

    /// Takes out what the card has left, and goes on with a search. True if there was something.
    pub fn listen(&mut self) -> bool {
        if self.dead {
            return false;
        }
        let r = self.r;
        let v = r.r32(0x1050);
        if v == ALL {
            self.dead = true;
            return false;
        }
        self.look_at_reports();
        let end = (v >> 16) as usize % RX_N;
        let some = end != self.rx_at;
        while self.rx_at != end {
            self.arrived(self.rx_at * RX_STEP);
            self.rx.w32(self.rx_at * RX_STEP, 0);
            self.rx_at = (self.rx_at + 1) % RX_N;
        }
        let now = timer::uptime_ms();
        if some {
            fence(Ordering::SeqCst);
            r.w16(0x1050, self.rx_at as u16);
        } else if !self.early.is_empty() && now > self.early_since + 5 {
            self.deliver(None);
        }
        self.go_on(now);
        if now >= self.next_care {
            self.next_care = now + 2000;
            self.care(now);
        }
        some
    }

    /// What it has finished sending: its places are free again.
    fn look_at_reports(&mut self) {
        let end = (self.r.r32(0x1054) >> 16) as usize % REPORTS_N;
        let some = end != self.reports_at;
        while self.reports_at != end {
            let at = self.reports_at * REPORT;
            let len = Self::whole(&self.reports, at).unwrap_or(0).min(REPORT);
            let a = self.reports.r32(at + 4);
            let mut o = 4 + Self::before(a);
            while o + 4 <= len {
                let w = self.reports.r32(at + o);
                let ring = if w >> 8 & 31 == 0x12 { &mut self.talk } else { &mut self.data };
                if let Some(b) = ring.busy.get_mut((w >> 16 & 0x7FFF) as usize) {
                    *b = 0;
                }
                o += 4;
            }
            self.reports.w32(at, 0);
            self.reports_at = (self.reports_at + 1) % REPORTS_N;
        }
        if some {
            fence(Ordering::SeqCst);
            self.r.w16(0x1054, self.reports_at as u16);
        }
    }

    /// How long is what has come to that place, if it is all there.
    fn whole(b: &DmaBuf, at: usize) -> Option<usize> {
        // Its first word is the last to arrive.
        for _ in 0..200 {
            if b.r32(at) & 0x3FFF != 0 {
                break;
            }
            delay_us(1);
        }
        fence(Ordering::SeqCst);
        let v = b.r32(at);
        (v >> 14 & 3 == 3).then_some((v & 0x3FFF) as usize)
    }

    /// Bytes between the first word about it and what it is.
    fn before(a: u32) -> usize {
        (a >> 14 & 3) as usize * 2 + (a >> 28 & 7) as usize * 8 + if a >> 31 != 0 { 32 } else { 16 }
    }

    fn arrived(&mut self, at: usize) {
        let Some(len) = Self::whole(&self.rx, at).filter(|n| *n <= RX_SIZE) else { return };
        let w = |i: usize| self.rx.r32(at + 4 + i * 4);
        let (a, b) = (w(0), w(1));
        let from = 4 + Self::before(a);
        let size = (a & 0x3FFF) as usize;
        if from + size > len {
            return;
        }
        let no = b >> 4 & 7;
        match a >> 24 & 15 {
            0 => {
                // Its four last bytes are the sum of the air.
                if w(3) & 1 << 9 != 0 || size < 28 {
                    return;
                }
                let clock = w(2);
                let f = self.rx.slice(at + from, size - 4).to_vec();
                if f[0] & 0x0C == 4 {
                    return;
                }
                if no != self.early_no {
                    self.deliver(None);
                }
                (self.early_no, self.early_since) = (no, timer::uptime_ms());
                let ours = self.joined.as_ref().is_some_and(|b| f[10..16] == b.bssid);
                if let Some((data, secret)) = self.seals.open(f, ours) {
                    self.early.push(Early { data, secret, clock, channel: self.channel, ours });
                }
            }
            1 => {
                let p = self.rx.slice(at + from, size);
                let level = Self::strength(p, a & 1 << 23 != 0);
                if no == self.early_no {
                    self.deliver(level);
                }
            }
            _ => {}
        }
    }

    /// How strong it was, from the note that follows each thing.
    fn strength(p: &[u8], long: bool) -> Option<i32> {
        let mut at = 0;
        if long {
            let (a, b) = (u32_at(p, 0), u32_at(p, 4));
            let people = (a & 15) as usize;
            at = 8 + (people + people % 2) * 4 + if a & 1 << 29 != 0 { 0x60 } else { 0 } + (b >> 16 & 0xFF) as usize * 8;
        }
        let h = p.get(at..at + 8)?;
        if h[0] & 1 << 7 == 0 {
            return None;
        }
        Some((h[4].max(h[5]) / 2) as i32 - 110)
    }

    fn deliver(&mut self, level: Option<i32>) {
        for e in core::mem::take(&mut self.early) {
            if e.ours {
                if let Some(l) = level {
                    self.level = if self.level == 0 { l * 16 } else { (self.level * 15 + l * 16) / 16 };
                }
                self.heard = timer::uptime_ms();
            }
            let signal = level.unwrap_or(if e.ours && self.level != 0 { self.level / 16 } else { -85 });
            if self.inbox.len() < 1000 {
                let signal = signal.clamp(-110, -1) as i8;
                self.inbox.push_back(Said::Frame { data: e.data, channel: e.channel, signal, clock: e.clock, secret: e.secret });
            }
        }
    }

    /// Every two seconds: whether the network is still there, and the card too.
    fn care(&mut self, now: u64) {
        let r = self.r;
        if self.linked && self.search.is_none() {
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
        // What it does not give back is lost.
        let stuck = |q: &Ring| q.busy.iter().any(|t| *t != 0 && now > *t + 5000);
        let program = r.r32(0x1E0) >> 5 & 7;
        if r.r32(0xF0) == ALL || program != 7 || stuck(&self.data) || stuck(&self.talk) {
            serial_println!("[WIFI] {}: se ha quedado parada ({:#x})", self.name, r.r32(0x1E0));
            self.dead = true;
        }
    }

    // ---- networks ----

    /// Looks for networks (or for one that hides). Those found arrive as frames; at the end, note 1/0F.
    pub fn search(&mut self, name: Option<&[u8]>, calmly: bool) -> Done {
        let name = name.unwrap_or(&[]).to_vec();
        self.search =
            Some(Search { channels: CHANNELS.to_vec(), next: 0, until: 0, name, calm: calmly && self.joined.is_some(), home: true });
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
            if let Some(c) = home {
                self.come_home(c);
            }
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
            self.filter(true);
            self.tune_to(ch);
            // On the channels of the radars it only listens.
            let quiet = (52..=144).contains(&ch);
            if !quiet {
                let f = mlme::probe(&self.mac, &s.name, ch);
                self.slowest = if ch <= 14 { 0 } else { 4 };
                self.put(&f, true);
                self.put(&f, true);
            }
            s.until = timer::uptime_ms() + if quiet { 110 } else { 50 };
        }
        self.search = Some(s);
        self.slow_again();
    }

    fn come_home(&mut self, c: u8) {
        if c != self.channel {
            self.tune_to(c);
        }
        self.filter(false);
        self.nap(false);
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
        self.early.clear();
        self.joined = Some(b.clone());
        self.tune_to(b.channel);
        self.adjust();
        self.port(0, 100, 1);
        self.order((1, 8, 0), true, &text().w(1 << 8 | 1 << 26).0)?;
        self.addresses(b.bssid, 0)?;
        self.filter(false);
        self.slow_again();
        self.rates()
    }

    /// What the other side understands, for the card to choose each time.
    fn rates(&mut self) -> Done {
        let Some(b) = &self.joined else { return Ok(()) };
        let near = b.channel <= 14;
        let all = b.rates.iter().filter_map(|r| rate_number(*r)).filter(|n| near || *n >= 4).fold(0u32, |m, n| m | 1 << n);
        let all = if all == 0 { if near { 0xF } else { 0xFF0 } } else { all };
        let modes = (all & 0xF != 0) as u32 | ((all & 0xFF0 != 0) as u32) << 1;
        // Where to begin.
        let start = match self.level / 16 {
            -55..=0 => 1,
            -70..=-56 => 2,
            _ => 3,
        };
        self.order((2, 1, 0), false, &text().w(modes << 1 | start << 18 | 1 << 20).w(all).w(0).w(0).0)
    }

    /// The network has accepted us with number `id`.
    pub fn accepted(&mut self, b: &Bss, id: u16) -> Done {
        self.linked = true;
        self.heard = timer::uptime_ms();
        let near = b.channel <= 14;
        let mut t = [0u32; 17];
        t[0] = 1 << 7;
        t[1 + 1] = 3 << 25;
        t[9 + 1] = 3 << 25;
        t[1 + 2] = if near { 0 } else { 4 << 28 };
        t[9 + 2] = 15 << 28 | 1 << 11;
        t[9 + 3] = 1 << 6;
        t[9 + 5] = 7;
        t[1 + 7] = 1 << 17;
        t[9 + 7] = 1 << 17;
        self.table(t)?;
        self.order((1, 8, 0), true, &text().w(2 << 24 | 1 << 26).0)?;
        self.addresses(b.bssid, id as u32 & 0xFFF)?;
        self.rates()?;
        self.order((1, 0, 1), true, &[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])?;
        self.port(2, b.interval.max(10) as u32, b.dtim_period.max(1) as u32);
        Ok(())
    }

    pub fn key(&mut self, k: &Key) -> Done {
        self.seals.set(k);
        Ok(())
    }

    /// The powers used are already good in every country.
    pub fn country(&mut self, _: [u8; 2], _: u8) -> Done {
        Ok(())
    }

    pub fn room(&self) -> bool {
        self.search.as_ref().is_none_or(|s| s.home) && self.data.room(&self.r)
    }

    /// A frame to the air. `plain`: at the slowest rate; if not, the card chooses. `seal`: encrypted.
    pub fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool {
        let h = mlme::header(f);
        if self.dead || f.len() < h || f.len() > SLOT - 32 {
            return false;
        }
        if self.search.as_ref().is_some_and(|s| !s.home) {
            // Back to our channel: this does not wait.
            let mut s = self.search.take();
            if let (Some(s), Some(c)) = (&mut s, self.joined.as_ref().map(|b| b.channel)) {
                self.come_home(c);
                (s.home, s.until) = (true, timer::uptime_ms() + 200);
            }
            self.search = s;
        }
        if seal && f[0] & 0x0C == 8 {
            return self.seals.seal(f).is_some_and(|f| self.put(&f, plain));
        }
        self.put(f, plain)
    }

    fn put(&mut self, f: &[u8], plain: bool) -> bool {
        let r = self.r;
        let (ring, channel, queue) = if plain { (&mut self.talk, TALK as u32, 0x12) } else { (&mut self.data, DATA as u32, 0) };
        if !ring.room(&r) || f.len() > SLOT {
            return false;
        }
        self.seq = (self.seq + 1) & 0xFFF;
        let i = ring.at;
        let b = ring.bufs.slice_mut(i * SLOT, f.len());
        b.copy_from_slice(f);
        // Pieces are not made: only the number.
        b[22..24].copy_from_slice(&(self.seq << 4).to_le_bytes());
        let everybody = f[4] & 1 != 0;
        let slowest = if plain { self.slowest } else if self.channel <= 14 { 0 } else { 4 };
        let about = [
            1 << 22 | channel << 16 | 1 << 7 | if plain { 1 << 2 | 1 } else { 0 },
            0,
            queue << 17 | f.len() as u32,
            self.seq as u32,
            0,
            0,
            if plain { 1 << 30 | slowest << 16 | 1 << 10 } else { 0 },
            if plain { 0 } else { slowest << 16 },
            0,
            0,
            1 << 31 | if everybody { 0 } else { 1 << 27 },
            0,
            // Which page this is, and where the frame.
            i as u32 | 0x8000,
            0,
            f.len() as u32 | 0x8001 << 16,
            (ring.bufs.phys() + (i * SLOT) as u64) as u32,
        ];
        for (k, w) in about.into_iter().enumerate() {
            ring.pages.w32(i * PAGE + k * 4, w);
        }
        ring.busy[i] = timer::uptime_ms().max(1);
        let at = ring.pages.phys() + (i * PAGE) as u64;
        ring.push(&r, at, 64);
        true
    }
}
