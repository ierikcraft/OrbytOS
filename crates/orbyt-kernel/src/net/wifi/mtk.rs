//! MediaTek Wi-Fi 6 chips on PCI Express: MT7921 (also sold as AMD RZ608) and MT7922 (RZ616), in
//! most laptops with an AMD processor since 2021 (Linux: mt76/mt7921).
//!
//! The card runs a program of its own that looks after the radio: from here it gets orders (what
//! network, what channel, who is on the other side) and frames. Plain 802.11a/g for now, up to 54
//! Mbit/s, and the encryption is done here.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::base::{low, u16_at, u32_at, wide_awake, Seals};
use super::mlme::{self, Bss, Key, Mac};
use super::{Done, Said};
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, thread, timer};

const MUTE: &str = "la tarjeta Wi-Fi MediaTek no contesta";
const BAD: &str = "el firmware del Wi-Fi está dañado";
const ALL: u32 = !0;

// Where things are in its memory window.
const OWNER: u32 = 0xE_0010;
const READY: u32 = 0xE_00F0;
const DMA: u32 = 0xD_4208;
const DONE: u32 = 1 << 31;
const LAST: u32 = 1 << 30;

const TX_N: usize = 256;
const SLOT: usize = 2048;
/// Largest piece of its program sent in one go.
const PIECE: usize = 4096;
/// The other side, and everybody, in the list of stations of the card.
const PEER: u8 = 1;
const EVERYBODY: u8 = 19;

struct Model {
    name: &'static str,
    patch: &'static str,
    program: &'static str,
}

fn model(vendor: u16, device: u16) -> Option<Model> {
    let m = |name, patch, program| Some(Model { name, patch, program });
    match (vendor, device) {
        (0x14C3, 0x7961 | 0x0608) => m("MediaTek MT7921", "WIFI_MT7961_patch_mcu_1_2_hdr.bin", "WIFI_RAM_CODE_MT7961_1.bin"),
        (0x14C3, 0x7922 | 0x0616) | (0x0B48, 0x7922) => {
            m("MediaTek MT7922", "WIFI_MT7922_patch_mcu_1_1_hdr.bin", "WIFI_RAM_CODE_MT7922_1.bin")
        }
        _ => None,
    }
}

pub fn known(vendor: u16, device: u16) -> bool {
    model(vendor, device).is_some()
}

/// The first MediaTek card there is, not started yet. `None` if there is none.
pub fn find() -> Option<Done<Chip>> {
    let (d, m) = pci::devices().into_iter().find_map(|d| model(d.vendor_id, d.device_id).map(|m| (d, m)))?;
    Some(Chip::new(&d, m))
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32_at(b, at).swap_bytes()
}

// ---- the registers ----

#[derive(Clone, Copy)]
struct Regs(u64);

impl Regs {
    fn r(&self, at: u32) -> u32 {
        unsafe { read_volatile((self.0 + at as u64) as *const u32) }
    }
    fn w(&self, at: u32, v: u32) {
        unsafe { write_volatile((self.0 + at as u64) as *mut u32, v) }
    }
    /// Clears `off` and sets `on`.
    fn c(&self, at: u32, off: u32, on: u32) {
        self.w(at, self.r(at) & !off | on);
    }
    /// Those out of the window are seen through a hole in it.
    fn far(&self, a: u32) -> u32 {
        self.c(0xF_E24C, 0xFFFF, a >> 16);
        self.r(0xF_E24C);
        0x4_0000 + (a & 0xFFFF)
    }
    fn wait(&self, at: u32, mask: u32, v: u32, ms: u64) -> bool {
        let t0 = timer::uptime_ms();
        loop {
            if self.r(at) & mask == v {
                return true;
            }
            if timer::uptime_ms() > t0 + ms {
                return false;
            }
            thread::sleep_ms(1);
        }
    }
}

// ---- the rings ----

/// A list of places of memory. In those of arrival, `at` is the next to look at.
struct Ring {
    regs: u32,
    list: DmaBuf,
    bufs: DmaBuf,
    n: usize,
    size: usize,
    at: usize,
    arrival: bool,
    /// In the middle of something that came in pieces.
    split: bool,
}

impl Ring {
    fn new(regs: u32, n: usize, size: usize, arrival: bool) -> Done<Self> {
        Ok(Self { regs, list: low(n * 16)?, bufs: low(n * size)?, n, size, at: 0, arrival, split: false })
    }

    fn reset(&mut self, r: &Regs) {
        (self.at, self.split) = (0, false);
        for i in 0..self.n {
            self.list.w32(i * 16 + 4, DONE);
            if self.arrival {
                self.offer(i);
            }
        }
        r.w(self.regs + 8, 0);
        r.w(self.regs + 12, 0);
        r.w(self.regs, self.list.phys() as u32);
        r.w(self.regs + 4, self.n as u32);
        fence(Ordering::SeqCst);
        if self.arrival {
            r.w(self.regs + 8, self.n as u32 - 1);
        }
    }

    fn offer(&self, i: usize) {
        self.list.w32(i * 16, (self.bufs.phys() + (i * self.size) as u64) as u32);
        self.list.w32(i * 16 + 8, 0);
        self.list.w32(i * 16 + 12, 0);
        fence(Ordering::SeqCst);
        self.list.w32(i * 16 + 4, (self.size as u32) << 16);
    }

    fn room(&self, r: &Regs) -> usize {
        let done = r.r(self.regs + 12) as usize % self.n;
        self.n - 1 - (self.at + self.n - done) % self.n
    }

    /// Something to send, of `len` bytes, already in the place `at` of memory.
    fn push(&mut self, r: &Regs, at: u32, len: usize) {
        let i = self.at * 16;
        self.list.w32(i, at);
        self.list.w32(i + 8, 0);
        self.list.w32(i + 12, 0);
        fence(Ordering::SeqCst);
        self.list.w32(i + 4, (len as u32) << 16 | LAST);
        self.at = (self.at + 1) % self.n;
        fence(Ordering::SeqCst);
        r.w(self.regs + 8, self.at as u32);
    }

    /// The same, copying it to its own memory. Waits for room.
    fn copy(&mut self, r: &Regs, d: &[u8]) -> Done {
        let t0 = timer::uptime_ms();
        while self.room(r) == 0 {
            if timer::uptime_ms() > t0 + 1000 {
                return Err(MUTE);
            }
            thread::sleep_ms(1);
        }
        let at = self.at * self.size;
        self.bufs.slice_mut(at, d.len()).copy_from_slice(d);
        self.push(r, (self.bufs.phys() + at as u64) as u32, d.len());
        Ok(())
    }

    /// The next thing that has arrived; empty if it came in pieces.
    fn take(&mut self, r: &Regs) -> Option<Vec<u8>> {
        let c = self.list.r32(self.at * 16 + 4);
        if c & DONE == 0 {
            return None;
        }
        fence(Ordering::SeqCst);
        let n = ((c >> 16 & 0x3FFF) as usize).min(self.size);
        let whole = c & LAST != 0 && !self.split;
        self.split = c & LAST == 0;
        let d = if whole { self.bufs.slice(self.at * self.size, n).to_vec() } else { Vec::new() };
        self.offer(self.at);
        fence(Ordering::SeqCst);
        r.w(self.regs + 8, self.at as u32);
        self.at = (self.at + 1) % self.n;
        Some(d)
    }
}

// ---- the orders ----

/// What an order is written with.
struct Text(Vec<u8>);

impl Text {
    fn b(mut self, b: &[u8]) -> Self {
        self.0.extend_from_slice(b);
        self
    }
    fn h(self, v: u16) -> Self {
        self.b(&v.to_le_bytes())
    }
    fn w(self, v: u32) -> Self {
        self.b(&v.to_le_bytes())
    }
    fn zeros(mut self, n: usize) -> Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    /// A part of it: kind, length and content.
    fn part(self, kind: u16, d: Text) -> Self {
        self.h(kind).h(d.0.len() as u16 + 4).b(&d.0)
    }
}
fn text() -> Text {
    Text(Vec::new())
}

#[derive(Clone, Copy)]
enum Order {
    /// Of its first loader.
    Boot(u8),
    Old(u8),
    /// The same, but asking.
    Ask(u8),
    Firm(u8),
    New(u8),
}
use Order::*;

struct Search {
    seq: u8,
    name: Vec<u8>,
    /// Second half: the channels of 5 GHz.
    far: bool,
    since: u64,
}

pub struct Chip {
    pub name: &'static str,
    pub mac: Mac,
    pub dead: bool,
    pub inbox: VecDeque<Said>,
    r: Regs,
    patch: Vec<u8>,
    program: Vec<u8>,
    data: Ring,
    orders: Ring,
    loader: Ring,
    arrivals: [Ring; 3],
    on: bool,
    seq: u8,
    /// Answers not looked at yet: the order they are of, and what they say.
    answers: Vec<(u8, Vec<u8>)>,
    free: Vec<u16>,
    /// Since when there is no room to send.
    full: u64,
    radios: u8,
    far: bool,
    channel: u8,
    slowest: u32,
    joined: Option<Bss>,
    linked: bool,
    seals: Seals,
    heard: u64,
    next_care: u64,
    search: Option<Search>,
    searches: u8,
}

const NEAR: [u8; 13] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
const FAR: [u8; 25] =
    [36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 149, 153, 157, 161, 165];

/// On the channels of the radars it only listens.
fn radars(ch: u8) -> bool {
    (52..=144).contains(&ch)
}

/// A rate as the card writes it.
fn rate_code(r: u8) -> u32 {
    let r = r & 0x7F;
    match mlme::SLOW.iter().position(|x| x & 0x7F == r) {
        Some(i) => i as u32,
        None => 1 << 6 | mlme::FAST.iter().position(|x| *x == r).map_or(11, |i| [11, 15, 10, 14, 9, 13, 8, 12][i]),
    }
}

/// The rates of a network, one bit each: four slow and eight fast (only these at 5 GHz).
fn rate_bits(b: &Bss, must: bool) -> u32 {
    let near = b.channel <= 14;
    let known = mlme::SLOW.iter().chain(&mlme::FAST).skip(if near { 0 } else { 4 });
    let has = |x: u8| b.rates.iter().any(|r| r & 0x7F == x & 0x7F && (!must || r & 0x80 != 0));
    known.enumerate().filter(|(_, x)| has(**x)).fold(0, |m, (i, _)| m | 1 << i)
}

impl Chip {
    fn new(d: &pci::PciDevice, model: Model) -> Done<Self> {
        let r = Regs(pci::open(d, 0, 0x10_0000).ok_or("no se ve la tarjeta Wi-Fi MediaTek")?);
        wide_awake(d, false);
        let patch = crate::firmware::load(model.patch)?;
        let program = crate::firmware::load(model.program)?;
        if patch.len() < 96 || program.len() < 36 {
            return Err(BAD);
        }
        Ok(Self {
            name: model.name,
            mac: [0; 6],
            dead: true,
            inbox: VecDeque::new(),
            r,
            patch,
            program,
            data: Ring::new(0xD_4300, TX_N, SLOT, false)?,
            orders: Ring::new(0xD_4410, 32, SLOT, false)?,
            loader: Ring::new(0xD_4400, 32, PIECE, false)?,
            arrivals: [
                Ring::new(0xD_4500, 8, SLOT, true)?,
                Ring::new(0xD_4540, 128, SLOT, true)?,
                Ring::new(0xD_4520, 512, SLOT, true)?,
            ],
            on: false,
            seq: 0,
            answers: Vec::new(),
            free: Vec::new(),
            full: 0,
            radios: 2,
            far: true,
            channel: 1,
            slowest: 0,
            joined: None,
            linked: false,
            seals: Seals::new(),
            heard: 0,
            next_care: 0,
            search: None,
            searches: 0,
        })
    }

    // ---- on and off ----

    pub fn stop(&mut self) {
        if core::mem::take(&mut self.on) && self.r.r(OWNER) != ALL {
            let _ = self.rings_off();
            let _ = self.shake();
            self.r.w(OWNER, 1);
        }
        self.dead = true;
        self.inbox.clear();
        self.answers.clear();
        (self.joined, self.linked, self.seals, self.search) = (None, false, Seals::new(), None);
    }

    /// From nothing to a card that listens.
    pub fn start(&mut self) -> Done {
        self.stop();
        let r = self.r;
        // It is the card's, and then ours: so it wakes up whatever it was doing.
        for (who, now) in [(1, 4), (2, 0)] {
            let ok = (0..10).any(|_| {
                r.w(OWNER, who);
                r.wait(OWNER, 4, now, 50)
            });
            if !ok || r.r(OWNER) == ALL {
                return Err(MUTE);
            }
        }
        self.on = true;
        let chip = r.r(r.far(0x7001_0200));
        let rev = r.r(r.far(0x7001_0204)) & 0xFF;
        if chip == 0x7961 && r.r(r.far(0x7001_0020)) & 1 << 7 != 0 {
            return Err("esta tarjeta Wi-Fi MediaTek (MT7920) aún no tiene controlador");
        }
        self.shake()?;
        // Nobody waits for its interrupts: it is looked at.
        r.w(0xD_4204, 0);
        r.w(0x1_0188, 0);
        self.rings_on()?;
        self.dead = false;
        self.seq = 0;
        let done = self.wake();
        if done.is_err() {
            self.dead = true;
        }
        done?;
        let now = timer::uptime_ms();
        (self.next_care, self.heard, self.full) = (now + 2000, now, 0);
        serial_println!(
            "[OK] {}: chip {:#x} revisión {:#x}, {:02x?}, {} antena(s), 5 GHz {}",
            self.name,
            chip,
            rev,
            self.mac,
            self.radios,
            if self.far { "sí" } else { "no" }
        );
        Ok(())
    }

    /// Everything in it from the beginning.
    fn shake(&self) -> Done {
        let r = &self.r;
        let at = r.far(0x1800_0140);
        r.c(at, 1, 0);
        thread::sleep_ms(50);
        r.c(at, 0, 1);
        r.wait(at, 1 << 4, 1 << 4, 500).then_some(()).ok_or(MUTE)
    }

    fn rings_off(&self) -> Done {
        let r = &self.r;
        r.c(DMA, 1 | 1 << 2 | 1 << 15 | 1 << 21 | 1 << 27 | 1 << 28, 0);
        let quiet = r.wait(DMA, 1 << 1 | 1 << 3, 0, 100);
        r.c(0xD_42B0, 1 << 6, 0);
        r.c(0xD_6004, 0, 1 << 28);
        r.c(0xD_4100, 3 << 4, 0);
        r.c(0xD_4100, 0, 3 << 4);
        quiet.then_some(()).ok_or(MUTE)
    }

    fn rings_on(&mut self) -> Done {
        self.rings_off()?;
        let r = self.r;
        for q in [&mut self.data, &mut self.orders, &mut self.loader].into_iter().chain(&mut self.arrivals) {
            q.reset(&r);
        }
        self.free = (0..TX_N as u16).collect();
        // How much each ring reads ahead, and where it keeps it.
        let ahead = [0x680, 0x688, 0x68C, 0x690, 0x694, 0x600, 0x604, 0x608, 0x60C, 0x610, 0x614, 0x618, 0, 0x640, 0x644];
        for (i, at) in ahead.into_iter().enumerate().filter(|a| a.1 != 0) {
            r.w(0xD_4000 + at, (i as u32 * 0x40) << 16 | 4);
        }
        r.w(0xD_420C, ALL);
        r.w(0xD_42F0, 0);
        r.c(DMA, 0, 3 << 4 | 1 << 6 | 1 << 11 | 1 << 12 | 1 << 13 | 1 << 15 | 1 << 21 | 1 << 28 | 1 << 30);
        r.c(DMA, 0, 1 | 1 << 2);
        r.c(0x2120, 0, 1 << 1);
        Ok(())
    }

    // ---- its program ----

    fn wake(&mut self) -> Done {
        let r = self.r;
        // Its normal work, not a test one.
        r.w(0x9_F23C, 0);
        let at = r.far(0x1806_0010);
        r.w(at, 2);
        if !r.wait(at, 1, 0, 500) {
            return Err(MUTE);
        }
        r.c(0x1_0194, 0, 1 << 8);
        self.load()?;
        self.ask_what_it_is()?;
        self.rules([b'0', b'0'])?;
        // What its fuses say, as they say it.
        self.order(Firm(0x21), text().b(&[0, 1, 0, 0]), true)?;
        self.prepare()?;
        self.order(Firm(0x46), text().b(&[1, 0, 0, 0]), true)?;
        let mut t = text().b(b"00\0\0").b(&[0, 3, 3, 0, NEAR.len() as u8, if self.far { FAR.len() as u8 } else { 0 }, 0, 0]);
        for ch in NEAR.iter().chain(if self.far { &FAR[..] } else { &[] }) {
            let flags = if radars(*ch) { 1 << 1 | 1 << 3 } else { 0 };
            t = t.h(*ch as u16).h(0).w(flags);
        }
        self.order(Old(0x0F), t, false)?;
        self.go_to(1, true)?;
        // All that is for us and for everybody.
        self.order(Old(0x0A), text().zeros(4).b(&[1, 0, 0, 0]).w(1 << 31).w(0).zeros(52), false)?;
        let mut awake = text().zeros(8).b(b"KeepFullPwr 1");
        awake.0.resize(328, 0);
        self.order(Old(0xCA), awake, false)?;
        // Who we are.
        let me = self.mac;
        self.order(New(1), text().zeros(4).part(0, text().b(&[1, 0]).b(&me)), true)?;
        self.order(New(2), text().zeros(4).part(0, self.network(&[0; 6], 1, 0, 0, 0, 0)), true)?;
        r.w(0x3_4230, EVERYBODY as u32 | 1 << 12);
        r.wait(0x3_4230, 1 << 31, 0, 5);
        Ok(())
    }

    fn load(&mut self) -> Done {
        const SPOILED: Done = Err(BAD);
        // First the corrections to the program it is born with.
        match self.order(Boot(0x10), text().w(1), true)?.get(32) {
            Some(1) => {}
            Some(2) => {
                let p = core::mem::take(&mut self.patch);
                let done = (|| {
                    for i in 0..be32(&p, 44) as usize {
                        let s = p.get(96 + i * 64..160 + i * 64).ok_or(BAD)?;
                        if be32(s, 0) & 0xFFFF != 2 {
                            return SPOILED;
                        }
                        let (at, to, n, kind) = (be32(s, 4) as usize, be32(s, 12), be32(s, 16) as usize, be32(s, 20));
                        let mode = match kind >> 24 {
                            _ if kind == ALL => 0,
                            1 => 1 | 1 << 3 | (kind & 3) << 1,
                            2 => 1 | 1 << 3 | 1 << 6,
                            _ => 0,
                        };
                        self.give(to, p.get(at..at + n).ok_or(BAD)?, mode)?;
                    }
                    self.order(Boot(7), text().w(0), true).map(|_| ())
                })();
                self.patch = p;
                let left = self.order(Boot(0x10), text().w(0), true)?;
                done?;
                if left.get(32) != Some(&3) {
                    return Err(MUTE);
                }
            }
            _ => return Err("el Wi-Fi MediaTek no se deja preparar"),
        }
        // And its program. What there is in the file is written at its end.
        let p = core::mem::take(&mut self.program);
        let done = (|| {
            let tail = p.len() - 36;
            let n = p[tail + 2] as usize;
            let first = tail.checked_sub(n * 40).ok_or(BAD)?;
            let (mut at, mut start) = (0, 0);
            for i in 0..n {
                let s = &p[first + i * 40..first + i * 40 + 40];
                let (to, len, what) = (u32_at(s, 16), u32_at(s, 20) as usize, s[24]);
                let d = p.get(at..at + len).ok_or(BAD)?;
                at += len;
                if what & 1 << 6 != 0 {
                    continue;
                }
                if what & 1 << 5 != 0 {
                    start = to;
                }
                let secret = if what & 1 != 0 { 1 | 1 << 3 } else { 0 } | if what & 1 << 4 != 0 { 1 << 6 } else { 0 };
                self.give(to, d, secret | what as u32 & 6)?;
            }
            self.order(Boot(2), text().w((start != 0) as u32).w(start), true).map(|_| ())
        })();
        self.program = p;
        done?;
        if !self.r.wait(READY, 3, 3, 1500) {
            serial_println!("[WIFI][ERR] {}: el programa no arranca ({:#x})", self.name, self.r.r(READY));
            return Err("el firmware del Wi-Fi no arranca");
        }
        Ok(())
    }

    /// Leaves `d` in the memory `to` of the card.
    fn give(&mut self, to: u32, d: &[u8], mode: u32) -> Done {
        let first = if to == 0x90_0000 || to == 0x20_0000 { 5 } else { 1 };
        self.order(Boot(first), text().w(to).w(d.len() as u32).w(mode | 1 << 31), true)?;
        let r = self.r;
        d.chunks(PIECE).try_for_each(|p| self.loader.copy(&r, p))
    }

    fn ask_what_it_is(&mut self) -> Done {
        let a = self.order(Old(0x8A), text(), true)?;
        let a = a.get(36..).ok_or(MUTE)?;
        let mut at = 4;
        for _ in 0..u16_at(a, 0) {
            let (kind, n) = (u32_at(a, at), u32_at(a, at + 4) as usize);
            let Some(d) = a.get(at + 8..at + 8 + n) else { break };
            match kind {
                7 if n >= 6 => self.mac.copy_from_slice(&d[..6]),
                8 if n >= 11 => (self.radios, self.far) = (d[4].clamp(1, 2), d[10] & 2 != 0),
                _ => {}
            }
            at += 8 + n;
        }
        if self.mac == [0; 6] || self.mac[0] & 1 != 0 {
            return Err("la tarjeta Wi-Fi no tiene dirección propia");
        }
        Ok(())
    }

    /// What each country allows, that comes with its program.
    fn rules(&mut self, country: [u8; 2]) -> Done {
        let a = self.order(Ask(1), text().w(0x550).zeros(20), true)?;
        let case = a.get(36 + 8 + 11).map_or(0, |b| b & 1);
        let p = &self.program;
        let tail = p.len() - 36;
        let n = p[tail + 2] as usize;
        let Some(first) = tail.checked_sub(n * 40) else { return Err(BAD) };
        let mut at = 0;
        let mut lists: [Option<&[u8]>; 2] = [None; 2];
        for i in 0..n {
            let s = &p[first + i * 40..first + i * 40 + 40];
            let len = u32_at(s, 20) as usize;
            if s[24] & 1 << 6 != 0 && s[25] == 2 {
                let mut l = p.get(at..at + len).unwrap_or(&[]);
                while l.len() > 16 {
                    let n = u32_at(l, 0) as usize;
                    let Some(one) = l.get(..n).filter(|_| n >= 16) else { break };
                    let which = one[4] as usize;
                    if which < 2 && lists[which].is_none() && (which != 0 || one[7] & 1 == case) {
                        lists[which] = Some(&one[16..]);
                    }
                    l = &l[n..];
                }
                break;
            }
            at += len;
        }
        let mut say = Vec::new();
        for (i, l) in lists.into_iter().enumerate() {
            for who in [country, [b'0', b'0']] {
                let mut l = l.unwrap_or(&[]);
                let mut some = false;
                while l.len() > 16 {
                    let n = u16_at(l, 4) as usize;
                    let Some(d) = l.get(6..6 + n) else { break };
                    if l[..2] == who {
                        some = true;
                        let head = text().b(&[1, 0]).h((76 + n) as u16).b(&[i as u8, 0, 0, 0]).b(&l[..4]).zeros(64);
                        say.push(head.b(d));
                    }
                    l = &l[6 + n..];
                }
                if some {
                    break;
                }
            }
        }
        say.into_iter().try_for_each(|t| self.order(Old(0x5C), t, false).map(|_| ()))
    }

    /// The rules of its radio that are not in its program.
    fn prepare(&mut self) -> Done {
        let r = self.r;
        // The frames as they come: neither cut nor turned into those of a cable.
        r.c(0xF004, 0x1FFF << 3, 1536 << 3);
        r.c(0xF000, 1 << 15 | 1 << 19, 0);
        for i in 0..20 {
            r.w(0x3_4230, i | 1 << 12);
            r.wait(0x3_4230, 1 << 31, 0, 5);
        }
        for b in [0, 0x8_0000] {
            r.c(0x2_10F4 + b, 0x3F, 0x3F | 1 << 17 | 1 << 18);
            r.c(0x2_17C4 + b, 0, 1 << 30);
            r.c(0x2_1780 + b, 0, 1 << 30);
            r.c(0x2_4804 + b, 0, 3 << 8);
            r.c(0x2_1E00 + b, 0x1FFF << 3 | 1 << 23, 1536 << 3);
            r.c(0x2_3408 + b, 3 << 30 | 3 << 24, 3 << 24);
        }
        self.order(Firm(0x3E), text().b(&[1, 0, 0, 0]).w(0x92B).w(2), true).map(|_| ())
    }

    // ---- orders and answers ----

    /// Sends an order. With `wait`, what it answers, from its head.
    fn order(&mut self, what: Order, t: Text, wait: bool) -> Done<Vec<u8>> {
        self.seq = self.seq % 15 + 1;
        let seq = self.seq;
        let head = |n: usize| text().w((n + t.0.len()) as u32 | 2 << 23 | 0x20 << 25).w(1 << 31 | 1 << 16).zeros(24);
        let n = t.0.len();
        let old = |id: u8, ask: u8, ext: u8| {
            let h = head(64).h((n + 32) as u16).h(1 << 15 | 0x20 << 10);
            h.b(&[id, 0xA0, ask, seq, 0, ext, 0, (ext != 0) as u8]).zeros(20)
        };
        let m = match what {
            Boot(id) => old(id, 3, 0),
            Old(id) => old(id, 1, 0),
            Ask(id) => old(0xED, 0, id),
            Firm(id) => old(0xED, 1, id),
            New(id) => head(48).h((n + 16) as u16).h(id as u16).b(&[0, 0xA0, 0, seq, 0, 0, 0, 7]).zeros(4),
        };
        let m = m.b(&t.0);
        if m.0.len() > SLOT {
            return Err("orden demasiado larga para el Wi-Fi");
        }
        let r = self.r;
        self.answers.retain(|a| a.0 != seq);
        self.orders.copy(&r, &m.0)?;
        if !wait {
            return Ok(Vec::new());
        }
        let t0 = timer::uptime_ms();
        loop {
            self.look();
            if let Some(i) = self.answers.iter().position(|a| a.0 == seq) {
                let a = self.answers.swap_remove(i).1;
                if let New(id) = what {
                    if a.get(36) != Some(&id) {
                        continue;
                    }
                    if u32_at(&a, 40) != 0 {
                        serial_println!("[WIFI][ERR] {}: rechaza la orden {} ({:#x})", self.name, id, u32_at(&a, 40));
                        return Err("la tarjeta Wi-Fi rechaza una orden");
                    }
                }
                return Ok(a);
            }
            if self.dead || timer::uptime_ms() > t0 + 3000 {
                let id = match what {
                    Boot(i) | Old(i) | Ask(i) | Firm(i) | New(i) => i,
                };
                serial_println!("[WIFI][ERR] {}: sin respuesta a la orden {:#x}", self.name, id);
                self.dead = true;
                return Err(MUTE);
            }
            thread::sleep_ms(1);
        }
    }

    /// Takes out all that the card has left. True if there was something.
    fn look(&mut self) -> bool {
        let r = self.r;
        let mut some = false;
        for q in 0..self.arrivals.len() {
            for _ in 0..self.arrivals[q].n {
                let Some(d) = self.arrivals[q].take(&r) else { break };
                some = true;
                if d.len() < 24 {
                    continue;
                }
                let head = u32_at(&d, 0);
                let kind = match (head >> 27, head >> 16 & 15) {
                    (7, 1) => 8,
                    (k, _) => k,
                };
                match kind {
                    2 | 8 => {
                        if let Some(f) = self.arrived(&d) {
                            if self.inbox.len() < 1000 {
                                self.inbox.push_back(f);
                            }
                        }
                    }
                    6 => self.sent(&d),
                    7 if d.len() >= 36 => self.told(d),
                    _ => {}
                }
            }
        }
        some
    }

    fn told(&mut self, d: Vec<u8>) {
        let (id, seq, how) = (d[28], d[29], d[30]);
        if how & 4 != 0 {
            return;
        }
        match id {
            0x0D => {
                let ours = |s: &Search| d.get(36).is_some_and(|n| n & 0x7F == s.seq);
                if self.search.as_ref().is_some_and(ours) {
                    self.half_done();
                }
            }
            0xF0 => {
                serial_println!("[WIFI][ERR] {}: su programa se ha parado", self.name);
                self.dead = true;
            }
            // News it gives by itself, that are not needed.
            0x07 | 0x0F | 0x10 | 0x11 | 0x13 | 0x18 | 0x23 | 0x27 | 0x96 => {}
            _ if seq != 0 && self.answers.len() < 32 => self.answers.push((seq, d)),
            _ => {}
        }
    }

    /// Frames that have gone out (or not): their memory is free again.
    fn sent(&mut self, d: &[u8]) {
        for w in d[8..].chunks_exact(4).map(|w| u32_at(w, 0)).scan(u16_at(d, 2) & 0x3FF, |left, w| {
            if w >> 31 != 0 {
                return Some(ALL);
            }
            *left = left.checked_sub(1)?;
            Some(w)
        }) {
            let token = (w >> 16 & 0x7FFF) as u16;
            if w >> 31 != 0 || token as usize >= TX_N || self.free.contains(&token) {
                continue;
            }
            self.free.push(token);
            if w >> 13 & 3 == 0 {
                self.heard = timer::uptime_ms();
            } else if self.linked {
                self.inbox.push_back(Said::Note { group: 0xFF, code: 0, data: Vec::new() });
            }
        }
    }

    /// A frame from the air: at least 24 bytes about it, and it.
    fn arrived(&mut self, d: &[u8]) -> Option<Said> {
        let w = |i: usize| u32_at(d, i * 4);
        let (a, b) = (w(1), w(2));
        // Of the other radio, broken, too long, or not as it came.
        if a & (1 << 27 | 1 << 28) != 0 || b & (1 << 13 | 1 << 23 | 1 << 24) != 0 || w(4) & 3 != 0 {
            return None;
        }
        let channel = (w(3) >> 8) as u8;
        let mut at = 6;
        at += if a & 1 << 14 != 0 { 4 } else { 0 };
        at += if a & 1 << 11 != 0 { 4 } else { 0 };
        let mut clock = 0;
        if a & 1 << 12 != 0 {
            clock = w(at);
            at += 2;
        }
        let mut level = -100i32;
        if a & 1 << 13 != 0 {
            let mut v = w(at + 1);
            at += 2;
            if a & 1 << 15 != 0 {
                v = w(at + 6);
                at += 18;
            }
            level = (0..self.radios).map(|i| ((v >> (8 * i) & 0xFF) as i32 - 220) / 2).filter(|l| *l < 0).max().unwrap_or(-100);
        }
        let end = (w(0) as usize & 0xFFFF).min(d.len());
        let f = d.get(at * 4 + 2 * (b >> 14 & 3) as usize..end).filter(|f| f.len() >= 24)?;
        if f[0] & 0x0C == 4 {
            return None;
        }
        let ours = self.joined.as_ref().is_some_and(|b| f[10..16] == b.bssid);
        if ours {
            self.heard = timer::uptime_ms();
        }
        let (data, secret) = self.seals.open(f.to_vec(), ours)?;
        Some(Said::Frame { data, channel, signal: level.clamp(-110, -1) as i8, clock, secret })
    }

    pub fn listen(&mut self) -> bool {
        if self.dead {
            return false;
        }
        let some = self.look();
        let now = timer::uptime_ms();
        if now >= self.next_care {
            self.next_care = now + 1000;
            self.care(now);
        }
        some
    }

    fn care(&mut self, now: u64) {
        let lost = self.search.as_ref().is_some_and(|s| now > s.since + 12_000);
        self.full = if self.free.is_empty() { if self.full == 0 { now } else { self.full } } else { 0 };
        // Gone, or back from nothing and asleep.
        let gone = self.r.r(OWNER) & 4 != 0;
        if gone || lost || self.full != 0 && now > self.full + 5000 {
            serial_println!("[WIFI][ERR] {}: ha dejado de contestar", self.name);
            self.dead = true;
            return;
        }
        if !self.linked || self.search.is_some() {
            return;
        }
        if now > self.heard + 2000 {
            // Are you there?
            if let Some(b) = &self.joined {
                let mut f = Vec::from([0x48, 1, 0, 0]);
                for m in [b.bssid, self.mac, b.bssid] {
                    f.extend_from_slice(&m);
                }
                f.extend_from_slice(&[0, 0]);
                self.put(&f, true);
            }
        }
        if now > self.heard + 8000 {
            let mut data = alloc::vec![0; 12];
            data[8] = 200;
            self.heard = now;
            self.inbox.push_back(Said::Note { group: 3, code: 0xF6, data });
        }
    }

    // ---- searching ----

    pub fn search(&mut self, name: Option<&[u8]>, _: bool) -> Done {
        self.give_up_search()?;
        self.search = Some(Search { seq: 0, name: name.unwrap_or(&[]).to_vec(), far: false, since: 0 });
        self.half()
    }

    fn give_up_search(&mut self) -> Done {
        match self.search.take() {
            Some(s) => self.order(Old(0x1B), text().b(&[s.seq, 0, 0, 0]), false).map(|_| ()),
            None => Ok(()),
        }
    }

    /// Half of a search: the channels of one of its two bands. The card goes round them by itself,
    /// and comes back to the network now and then.
    fn half(&mut self) -> Done {
        self.searches = self.searches % 0x7F + 1;
        let me = self.mac;
        let Some(s) = &mut self.search else { return Ok(()) };
        (s.seq, s.since) = (self.searches, timer::uptime_ms());
        let list: &[u8] = if s.far { &FAR } else { &NEAR };
        let n = s.name.len().min(32);
        let given = n != 0;
        // The question it asks, without its head and without the name.
        let ask = mlme::probe(&me, &[], if s.far { 36 } else { 1 });
        let ask = &ask[26..ask.len() - if s.far { 0 } else { 3 }];
        let mut t = text().b(&[s.seq, 0, 1, if given { 4 } else { 1 }, given as u8, 2, 1 << 5, 1]);
        t = t.w(n as u32).b(&s.name[..n]).zeros(32 - n + 3 * 36);
        t = t.zeros(6).b(&[4, list.len() as u8]);
        for ch in list {
            t = t.b(&[1 + s.far as u8, *ch]);
        }
        t = t.zeros(64 - list.len() * 2).h(ask.len() as u16).b(ask).zeros(600 - ask.len());
        t = t.zeros(4 + 64 + 6 * 36).b(&[0xFF; 6]).zeros(6 + 63).b(&[given as u8]);
        debug_assert!(t.0.len() == 1186);
        self.order(Old(3), t, false).map(|_| ())
    }

    fn half_done(&mut self) {
        let far = self.far;
        let Some(s) = &mut self.search else { return };
        if far && !s.far {
            s.far = true;
            if self.half().is_ok() {
                return;
            }
            self.dead = true;
        }
        self.search = None;
        self.heard = timer::uptime_ms();
        self.inbox.push_back(Said::Note { group: 1, code: 0x0F, data: Vec::new() });
    }

    // ---- a network ----

    /// Goes to a channel; with `first`, tells it the antennas it has.
    fn go_to(&mut self, ch: u8, first: bool) -> Done {
        let n = self.radios;
        let far = ch > 14;
        let why = if !first && radars(ch) { 5 } else { 0 };
        let t = text().b(&[ch, ch, 0, n, if first { (1 << n) - 1 } else { n }, why, 0, 0, 0, 0, far as u8]).zeros(65);
        self.order(Firm(if first { 0x4E } else { 8 }), t, true)?;
        self.channel = ch;
        Ok(())
    }

    /// The times between frames.
    fn times(&self, short: bool) {
        let r = &self.r;
        let far = self.channel > 14;
        r.c(0x2_0C80, 0, 3 << 8);
        super::base::delay_us(1);
        r.w(0x2_1090, 231 | 48 << 16);
        r.w(0x2_1094, 60 | 28 << 16);
        let (sifs, slot) = (if far { 16 } else { 10 }, if short || far { 9 } else { 20 });
        r.w(0x2_10A4, 360 | 2 << 10 | sifs << 16 | slot << 24);
        r.c(0x2_0884, 0x3FFF, if slot == 9 { 0x49 } else { 3 });
        r.c(0x2_0C80, 3 << 8, 0);
    }

    /// What it is told about a network.
    fn network(&self, id: &Mac, away: u8, interval: u16, dtim: u8, modes: u8, kinds: u16) -> Text {
        let t = text().b(&[1, 0, 0, 0]).w(1 | 1 << 16).b(&[away, 0]).b(id).h(EVERYBODY as u16);
        t.h(interval).b(&[dtim, modes]).h(EVERYBODY as u16).h(kinds).b(&[0, 0])
    }

    /// Who is on the other side, and what it understands. `state`: 0 just met, 2 joined.
    fn peer(&mut self, b: &Bss, id: u16, state: u8) -> Done {
        let near = b.channel <= 14;
        let bits = rate_bits(b, false);
        let bits = if bits != 0 { bits } else if near { 0xF } else { 0xFF };
        let must = rate_bits(b, true) as u16;
        let fast = if near { (bits >> 4) << 6 | bits & 0xF } else { bits << 6 };
        let known = text().b(&b.bssid).b(&[0, 0, 0, 0, 0, 0]).h(id).b(&[0, 0]);
        let card = text()
            .b(&[PEER, 1]).h(4).zeros(4)
            .part(0, known)
            .part(1, text().b(&[0, 1, 1, 1, 0, 0, 0, 0]))
            .part(6, text().b(&[1, 0, 1, 0]))
            .part(13, text().zeros(4));
        let t = text()
            .b(&[0, PEER]).h(5).b(&[1, 0, 0, 0])
            .part(0, text().w(1 << 1 | 1 << 16).b(&[2, 0]).h(id).b(&b.bssid).h(if state == 0 { 3 } else { 1 }))
            .part(0x15, text().h(must).b(&[if near { 3 } else { 8 }, 0, 0, (2 * b.signal as i32 + 220).clamp(0, 255) as u8, 0, 0]))
            .part(1, text().h(fast as u16).zeros(10))
            .part(7, text().w(0).b(&[state, 0, 0, 0]))
            .part(13, card);
        self.order(New(3), t, true).map(|_| ())
    }

    /// Goes to the channel of the network it is going to join.
    pub fn tune(&mut self, b: &Bss) -> Done {
        self.give_up_search()?;
        (self.linked, self.seals) = (false, Seals::new());
        self.go_to(b.channel, false)?;
        self.times(b.short_slot);
        let slowest = |must: u8| b.rates.iter().filter(|r| **r & must == must).map(|r| r & 0x7F).min();
        let least = if b.channel <= 14 { 2 } else { 12 };
        self.slowest = rate_code(slowest(0x80).or(slowest(0)).unwrap_or(least).max(least));
        self.joined = Some(b.clone());
        self.heard = timer::uptime_ms();
        self.r.w(0x3_4230, PEER as u32 | 1 << 12);
        self.peer(b, 0, 0)
    }

    /// The network has accepted us with number `id`.
    pub fn accepted(&mut self, b: &Bss, id: u16) -> Done {
        let near = b.channel <= 14;
        let id = id & 0x3FFF;
        let (modes, kinds) = if near { (6, 3) } else { (1, 8) };
        let t = text().zeros(4).part(0, self.network(&b.bssid, 0, b.interval, b.dtim_period.max(1), modes, kinds));
        self.order(New(2), t.part(15, text().zeros(4)), true)?;
        let n = self.radios;
        let place = text().b(&[b.channel, b.channel, 0, 0, n, (1 << n) - 1, 1, 0, 0, !near as u8, 0, 0]);
        self.order(New(2), text().zeros(4).part(2, place), true)?;
        self.r.w(0x3_4230, PEER as u32 | 1 << 12);
        self.peer(b, id, 2)?;
        // And everybody in it.
        let all = text().b(&[EVERYBODY, 1]).h(3).zeros(4)
            .part(0, text().b(&b.bssid).b(&[0xE, 0, 0, 0, 0, 0]).h(0).b(&[0, 0]))
            .part(1, text().b(&[0, 1, 1, 1, 0, 0, 0, 0]))
            .part(6, text().b(&[1, 0, 1, 0]));
        self.order(New(3), text().b(&[0, EVERYBODY]).h(1).b(&[1, 0xE, 0, 0]).part(13, all), true)?;
        // How it takes its turn, and that it does not sleep.
        let turn = |t: Text| t.h(15).h(1023).h(0).h(2).h(0);
        self.order(Old(0x1D), (0..4).fold(text(), |t, _| turn(t)).zeros(4), false)?;
        self.order(New(2), text().zeros(4).part(21, text().zeros(4)), true)?;
        self.linked = true;
        self.heard = timer::uptime_ms();
        Ok(())
    }

    pub fn key(&mut self, k: &Key) -> Done {
        self.seals.set(k);
        Ok(())
    }

    pub fn country(&mut self, code: [u8; 2], _: u8) -> Done {
        self.rules(code)
    }

    pub fn room(&self) -> bool {
        !self.dead && self.free.len() > 16 && self.data.room(&self.r) > 16
    }

    /// A frame to the air. `plain`: at the slowest rate; if not, the card chooses. `seal`: encrypted.
    pub fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool {
        if self.dead || f.len() < mlme::header(f) || f.len() > SLOT - 64 - 16 {
            return false;
        }
        if seal && f[0] & 0x0C == 8 {
            return self.seals.seal(f).is_some_and(|f| self.put(&f, plain));
        }
        self.put(f, plain)
    }

    fn put(&mut self, f: &[u8], plain: bool) -> bool {
        let r = self.r;
        if self.data.room(&r) == 0 {
            return false;
        }
        let Some(token) = self.free.pop() else { return false };
        let (kind, sub) = ((f[0] >> 2 & 3) as u32, (f[0] >> 4) as u32);
        let everybody = f[4] & 1 != 0;
        let fixed = plain || kind != 2 || everybody;
        let queue = if kind == 2 { 1 } else { 0x10 };
        let slot = token as usize * SLOT;
        let at = (self.data.bufs.phys() + slot as u64) as u32;
        let head = text()
            .w((f.len() + 32) as u32 | queue << 25)
            .w(1 << 31 | 2 << 16 | (mlme::header(f) as u32 / 2) << 11 | PEER as u32)
            .w(kind << 4 | sub | (everybody as u32) << 10 | if fixed { 1 << 31 | 1 << 13 } else { 0 })
            .w(15 << 11 | if fixed { 1 << 28 } else { 0 })
            .w(0)
            .w(1)
            .w(if fixed { 1 << 2 | self.slowest << 16 } else { 0 })
            .w(kind << 20 | sub << 16)
            // And where the frame is.
            .h(token | 1 << 15).h(0).w(0)
            .w(at + 64).h(f.len() as u16 | 1 << 15).h(0).w(0)
            .zeros(12);
        self.data.bufs.slice_mut(slot, 64).copy_from_slice(&head.0);
        self.data.bufs.slice_mut(slot + 64, f.len()).copy_from_slice(f);
        self.data.push(&r, at, 64);
        true
    }
}
