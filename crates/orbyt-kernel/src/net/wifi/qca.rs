//! Qualcomm Atheros Wi-Fi chips on PCI Express: QCA6174, QCA6164 and QCA9377, in a great many
//! laptops from 2015 to 2020 (Killer 1435 and 1535 too). Linux: ath10k.
//!
//! The card has a computer of its own. It is given a program piece by piece, and from then on it
//! gets orders and frames through a few queues. The program looks after the radio and also after
//! the encryption. Plain 802.11a/g for now, up to 54 Mbit/s.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::base::{delay_us, low, u16_at, u32_at, wide_awake};
use super::mlme::{self, Bss, Key, Mac};
use super::{Done, Said};
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, thread, timer};

const MUTE: &str = "la tarjeta Wi-Fi Qualcomm no contesta";
const BAD: &str = "el firmware del Wi-Fi está dañado";
const ALL: u32 = !0;

// Where things are in its memory window.
const AWAKE: u32 = 0x8_0000;
const RESET: u32 = 0x800;
const CORE: u32 = 0x3_A000;
const STATE: u32 = 0x3_A028;
/// Where its program looks for what we want of it.
const WISHES: u32 = 0x40_0800;
/// Where the programs it is given go.
const PROGRAM: u32 = 0x1234;

const SLOTS: usize = 256;
const SLOT: usize = 2048;
/// Places for what comes from the air, and those that have memory: never more than half.
const AIR_N: usize = 1024;
const AIR_FULL: usize = AIR_N / 2 - 1;
/// What the card writes before each frame, that is ordered by us.
const ABOUT: usize = 300;

// The services of the program, each with its own way in.
const RADIO: u16 = 0x0100;
const FRAMES: u16 = 0x0300;

struct Model {
    name: &'static str,
    files: &'static str,
}

fn model(vendor: u16, device: u16) -> Option<Model> {
    let m = |name, files| Some(Model { name, files });
    match (vendor, device) {
        (0x168C, 0x003E) => m("Qualcomm QCA6174", "qca6174"),
        (0x168C, 0x0041) => m("Qualcomm QCA6164", "qca6174"),
        (0x168C, 0x0042) => m("Qualcomm QCA9377", "qca9377"),
        _ => None,
    }
}

pub fn known(vendor: u16, device: u16) -> bool {
    model(vendor, device).is_some()
}

/// The first Qualcomm card there is, not started yet. `None` if there is none.
pub fn find() -> Option<Done<Chip>> {
    let (d, m) = pci::devices().into_iter().find_map(|d| model(d.vendor_id, d.device_id).map(|m| (d, m)))?;
    Some(Chip::new(&d, m))
}

#[derive(Clone, Copy)]
struct Regs(u64);

impl Regs {
    fn r(&self, at: u32) -> u32 {
        unsafe { read_volatile((self.0 + at as u64) as *const u32) }
    }
    fn w(&self, at: u32, v: u32) {
        unsafe { write_volatile((self.0 + at as u64) as *mut u32, v) }
    }
    fn c(&self, at: u32, off: u32, on: u32) {
        self.w(at, self.r(at) & !off | on);
    }
    /// It must not doze: its registers would not answer.
    fn wake(&self) -> Done {
        self.w(AWAKE + 4, 1);
        let t0 = timer::uptime_ms();
        while self.r(AWAKE) & 7 != 3 {
            if timer::uptime_ms() > t0 + 100 {
                return Err(MUTE);
            }
            delay_us(50);
        }
        Ok(())
    }
}

// ---- the queues ----

/// One direction of one of its copying machines: a list of places of memory.
struct Ring {
    regs: u32,
    list: DmaBuf,
    bufs: Option<DmaBuf>,
    n: usize,
    size: usize,
    arrival: bool,
    /// The next to fill.
    put: usize,
    /// In those of arrival, the next to look at.
    at: usize,
}

impl Ring {
    fn new(machine: u32, n: usize, size: usize, arrival: bool, own: bool) -> Done<Self> {
        let bufs = if own { Some(low(n * size)?) } else { None };
        Ok(Self { regs: 0x3_4400 + machine * 0x400, list: low(n * 8)?, bufs, n, size, arrival, put: 0, at: 0 })
    }

    fn reset(&mut self, r: &Regs) {
        self.list.zero();
        let (base, now, put, mark) = if self.arrival { (8, 0x48, 0x40, 0x50) } else { (0, 0x44, 0x3C, 0x4C) };
        self.at = r.r(self.regs + now) as usize % self.n;
        self.put = r.r(self.regs + put) as usize % self.n;
        r.w(self.regs + base, self.list.phys() as u32);
        r.w(self.regs + base + 4, self.n as u32);
        if self.arrival {
            r.c(self.regs + 0x10, 1 << 17, 0);
        } else {
            r.c(self.regs + 0x10, 0xFFFF | 1 << 16, self.size as u32);
        }
        r.w(self.regs + mark, self.n as u32);
        // Nobody waits for its interrupts: it is looked at.
        r.w(self.regs + 0x2C, 0);
    }

    fn phys(&self, i: usize) -> u32 {
        self.bufs.as_ref().map_or(0, |b| b.phys() as u32 + (i * self.size) as u32)
    }

    fn step(&mut self) {
        self.put = (self.put + 1) % self.n;
    }

    /// Gives it a place where to leave something.
    fn offer(&mut self, r: &Regs, at: u32) {
        self.list.w32(self.put * 8 + 4, 0);
        self.list.w32(self.put * 8, at);
        self.step();
        fence(Ordering::SeqCst);
        r.w(self.regs + 0x40, self.put as u32);
    }

    /// Every place but one with its memory.
    fn fill(&mut self, r: &Regs) {
        while (self.put + 1) % self.n != self.at {
            self.offer(r, self.phys(self.put));
        }
    }

    fn room(&self, r: &Regs) -> usize {
        let done = r.r(self.regs + 0x44) as usize % self.n;
        self.n - 1 - (self.put + self.n - done) % self.n
    }

    /// Something to send, of `len` bytes, already in memory. With `more`, what follows goes with it.
    fn push(&mut self, r: &Regs, at: u32, len: usize, more: bool) {
        self.list.w32(self.put * 8, at);
        self.list.w32(self.put * 8 + 4, len as u32 | (more as u32) << 16);
        self.step();
        if !more {
            fence(Ordering::SeqCst);
            r.w(self.regs + 0x3C, self.put as u32);
        }
    }

    /// The same, copying it to its own memory.
    fn copy(&mut self, r: &Regs, d: &[u8]) -> Done {
        let t0 = timer::uptime_ms();
        while self.room(r) == 0 {
            if timer::uptime_ms() > t0 + 1000 {
                return Err(MUTE);
            }
            thread::sleep_ms(1);
        }
        let (at, i, size) = (self.phys(self.put), self.put, self.size);
        if d.len() > size {
            return Err("orden demasiado larga para el Wi-Fi");
        }
        if let Some(b) = &mut self.bufs {
            b.slice_mut(i * size, d.len()).copy_from_slice(d);
        }
        self.push(r, at, d.len(), false);
        Ok(())
    }

    /// The length of what has arrived at the next place, if anything has.
    fn ready(&self) -> Option<usize> {
        let n = self.list.r32(self.at * 8 + 4) as usize & 0xFFFF;
        fence(Ordering::SeqCst);
        (n != 0).then_some(n)
    }

    fn take(&mut self, r: &Regs) -> Option<Vec<u8>> {
        let n = self.ready()?.min(self.size);
        let d = self.bufs.as_ref().map(|b| b.slice(self.at * self.size, n).to_vec()).unwrap_or_default();
        self.list.w32(self.at * 8 + 4, 0);
        // The place that was left without memory is the one before.
        self.offer(r, self.phys(self.put));
        self.at = (self.at + 1) % self.n;
        Some(d)
    }
}

// ---- how things are written ----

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
    fn ws(self, v: &[u32]) -> Self {
        v.iter().fold(self, |t, v| t.w(*v))
    }
    fn mac(self, m: &Mac) -> Self {
        self.b(m).b(&[0, 0])
    }
    fn zeros(mut self, n: usize) -> Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    /// Zeros up to a multiple of four.
    fn whole(self) -> Self {
        let n = self.0.len().wrapping_neg() & 3;
        self.zeros(n)
    }
    /// A part of it: length, kind and content.
    fn part(self, kind: u16, d: Text) -> Self {
        self.h(d.0.len() as u16).h(kind).b(&d.0)
    }
}
fn text() -> Text {
    Text(Vec::new())
}

// The kinds of part that do not belong to one order.
const WORDS: u16 = 0x10;
const BYTES: u16 = 0x11;
const PARTS: u16 = 0x12;
const FIXED: u16 = 0x13;

/// The parts of what the card says.
fn parts(mut d: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    while d.len() >= 4 {
        let n = u16_at(d, 0) as usize;
        let Some(p) = d.get(4..4 + n) else { break };
        out.push((u16_at(d, 2), p));
        d = &d[4 + n..];
    }
    out
}

/// The pieces of one of its files: number, length and content.
fn pieces<'a>(d: &'a [u8], title: &[u8]) -> Done<Vec<(u32, &'a [u8])>> {
    if !d.starts_with(title) {
        return Err(BAD);
    }
    let (mut at, mut out) = (title.len().next_multiple_of(4), Vec::new());
    while at + 8 <= d.len() {
        let n = u32_at(d, at + 4) as usize;
        let end = (at + 8).checked_add(n).ok_or(BAD)?;
        out.push((u32_at(d, at), d.get(at + 8..end).ok_or(BAD)?));
        at = end.next_multiple_of(4);
    }
    Ok(out)
}

/// The data of our board among those of all.
fn board(all: &[u8], name: &str) -> Option<Vec<u8>> {
    for (_, d) in pieces(all, b"QCA-ATH10K-BOARD\0").ok()?.into_iter().filter(|p| p.0 == 0) {
        let (mut at, mut ours) = (0, false);
        while at + 8 <= d.len() {
            let n = u32_at(d, at + 4) as usize;
            let Some(p) = d.get(at + 8..(at + 8).checked_add(n)?) else { break };
            match u32_at(d, at) {
                0 => ours |= p == name.as_bytes(),
                1 if ours => return Some(p.to_vec()),
                _ => {}
            }
            at = (at + 8 + n).next_multiple_of(4);
        }
    }
    None
}

struct Program {
    otp: Vec<u8>,
    main: Vec<u8>,
    can: Vec<u8>,
}

impl Program {
    fn read(d: &[u8]) -> Done<Self> {
        let mut p = Self { otp: Vec::new(), main: Vec::new(), can: Vec::new() };
        for (id, d) in pieces(d, b"QCA-ATH10K\0")? {
            match id {
                2 => p.can = d.to_vec(),
                3 => p.main = d.to_vec(),
                4 => p.otp = d.to_vec(),
                // The language it speaks.
                5 if u32_at(d, 0) != 4 => return Err("el firmware del Wi-Fi no es para este controlador"),
                _ => {}
            }
        }
        if p.main.is_empty() { Err(BAD) } else { Ok(p) }
    }
    fn can(&self, what: usize) -> bool {
        self.can.get(what / 8).is_some_and(|b| b & 1 << (what % 8) != 0)
    }
}

// ---- the card ----

struct Search {
    id: u32,
    since: u64,
}

/// What the program has said, for whoever is waiting for it.
#[derive(Default)]
struct Heard {
    credit: Option<(u16, u16)>,
    way: Option<(u16, u8, u8)>,
    services: Option<Vec<u8>>,
    needs: Vec<[u32; 4]>,
    ready: bool,
    echo: u32,
    version: Option<(u8, u8)>,
    started: Option<u32>,
    stopped: bool,
    peer: bool,
    key: bool,
}

pub struct Chip {
    pub name: &'static str,
    pub mac: Mac,
    pub dead: bool,
    pub inbox: VecDeque<Said>,
    r: Regs,
    ids: [u16; 4],
    program: Program,
    boards: Vec<u8>,
    /// For the boards that are not in the list.
    common: Vec<u8>,
    board: Vec<u8>,
    /// Its two ways of copying to and from its memory, and ours.
    probe_out: Ring,
    probe_in: Ring,
    probe: DmaBuf,
    control: Ring,
    orders: Ring,
    data: Ring,
    arrivals: [Ring; 3],
    /// Frames that go out: 64 bytes about each, and the frame.
    slots: DmaBuf,
    free: Vec<u16>,
    full: u64,
    /// Where it leaves what comes from the air.
    air: DmaBuf,
    air_list: DmaBuf,
    air_put: usize,
    /// Memory its program asks for.
    lent: Vec<(u32, DmaBuf)>,
    on: bool,
    said: Heard,
    radio: u8,
    frames: u8,
    seqs: [u8; 9],
    credits: usize,
    credit: usize,
    echoes: u32,
    radios: u8,
    far: bool,
    /// How it takes management frames: orders with the frame, or like the others.
    by_order: bool,
    rules: u32,
    joined: Option<Bss>,
    started: bool,
    linked: bool,
    heard: u64,
    next_care: u64,
    search: Option<Search>,
    searches: u32,
}

const NEAR: [u8; 13] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
const FAR: [u8; 25] =
    [36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144, 149, 153, 157, 161, 165];

fn mhz(ch: u8) -> u32 {
    match ch {
        14 => 2484,
        1..=13 => 2407 + 5 * ch as u32,
        _ => 5000 + 5 * ch as u32,
    }
}

/// A channel as it wants it. Where it may not speak first, it only listens.
fn place(ch: u8) -> Text {
    let quiet = if ch > 11 { 1 << 7 } else { 0 } | if (52..=144).contains(&ch) { 1 << 10 } else { 0 };
    let mode = (ch <= 14) as u32;
    // 20 dBm at most, in halves.
    text().ws(&[mhz(ch), mhz(ch), 0, mode | quiet]).b(&[0, 40, 40, 0, 0, 40, 0, 0])
}

impl Chip {
    fn new(d: &pci::PciDevice, model: Model) -> Done<Self> {
        let r = Regs(pci::open(d, 0, 0x9_0000).ok_or("no se ve la tarjeta Wi-Fi Qualcomm")?);
        wide_awake(d, false);
        // It is looked at, and never calls.
        unsafe {
            let c = pci::read_config(d.bus, d.slot, d.func, 4) & 0xFFFF;
            pci::write_config(d.bus, d.slot, d.func, 4, c | 1 << 10);
        }
        let program = Program::read(&crate::firmware::load(&format!("{}-firmware-6.bin", model.files))?)?;
        let boards = crate::firmware::load(&format!("{}-board-2.bin", model.files))?;
        let sub = unsafe { pci::read_config(d.bus, d.slot, d.func, 0x2C) };
        Ok(Self {
            name: model.name,
            mac: [0; 6],
            dead: true,
            inbox: VecDeque::new(),
            r,
            ids: [d.vendor_id, d.device_id, sub as u16, (sub >> 16) as u16],
            program,
            boards,
            common: crate::firmware::load(&format!("{}-board.bin", model.files)).unwrap_or_default(),
            board: Vec::new(),
            probe_out: Ring::new(7, 2, SLOT, false, false)?,
            probe_in: Ring::new(7, 2, SLOT, true, false)?,
            probe: low(SLOT)?,
            control: Ring::new(0, 16, 256, false, true)?,
            orders: Ring::new(3, 32, SLOT, false, true)?,
            data: Ring::new(4, 1024, 256, false, true)?,
            arrivals: [
                Ring::new(1, 64, SLOT, true, true)?,
                Ring::new(2, 128, SLOT, true, true)?,
                Ring::new(5, 256, 512, true, true)?,
            ],
            slots: low(SLOTS * SLOT)?,
            free: Vec::new(),
            full: 0,
            air: low(AIR_FULL * SLOT)?,
            air_list: low(AIR_N * 4 + 4)?,
            air_put: 0,
            lent: Vec::new(),
            on: false,
            said: Heard::default(),
            radio: 0,
            frames: 0,
            seqs: [0; 9],
            credits: 0,
            credit: 1,
            echoes: 0,
            radios: 1,
            far: true,
            by_order: false,
            rules: 0x60,
            joined: None,
            started: false,
            linked: false,
            heard: 0,
            next_care: 0,
            search: None,
            searches: 0,
        })
    }

    // ---- on and off ----

    pub fn stop(&mut self) {
        if core::mem::take(&mut self.on) && self.r.r(STATE) != ALL {
            self.cold();
            self.r.w(AWAKE + 4, 0);
        }
        self.dead = true;
        self.inbox.clear();
        (self.joined, self.started, self.linked, self.search) = (None, false, false, None);
    }

    /// From nothing to a card that listens.
    pub fn start(&mut self) -> Done {
        self.stop();
        self.r.wake()?;
        self.on = true;
        self.dead = false;
        let done = self.boot();
        if done.is_err() {
            serial_println!("[WIFI][ERR] {}: estado {:#x}", self.name, self.r.r(STATE));
            self.dead = true;
        }
        done?;
        let now = timer::uptime_ms();
        (self.next_care, self.heard, self.full) = (now + 2000, now, 0);
        serial_println!(
            "[OK] {}: {:02x?}, {} antena(s), 5 GHz {}",
            self.name,
            self.mac,
            self.radios,
            if self.far { "sí" } else { "no" }
        );
        Ok(())
    }

    fn cold(&self) {
        let r = &self.r;
        r.c(AWAKE + 8, 0, 1);
        thread::sleep_ms(20);
        r.c(AWAKE + 8, 1, 0);
        thread::sleep_ms(20);
    }

    /// Waits for it to be born.
    fn born(&self) -> Done {
        let t0 = timer::uptime_ms();
        loop {
            let v = self.r.r(STATE);
            if v != ALL && v & 1 != 0 {
                return Err("el Wi-Fi Qualcomm falla al arrancar");
            }
            if v != ALL && v & 2 != 0 {
                return Ok(());
            }
            if timer::uptime_ms() > t0 + 3000 {
                return Err(MUTE);
            }
            // Its first program can be waiting for this to go on.
            self.r.w(CORE + 8, 0x7_FC00);
            thread::sleep_ms(5);
        }
    }

    fn rings(&mut self) {
        let r = self.r;
        for q in [&mut self.control, &mut self.orders, &mut self.data, &mut self.probe_out, &mut self.probe_in]
            .into_iter()
            .chain(&mut self.arrivals)
        {
            q.reset(&r);
        }
    }

    /// Everything in it from the beginning, and ready to be given a program.
    fn shake(&mut self) -> Done {
        let r = self.r;
        self.cold();
        r.wake()?;
        self.quiet();
        self.born()?;
        let cpu = |r: &Regs| {
            r.w(STATE, 0);
            r.c(RESET, 0, 1 << 6);
        };
        cpu(&r);
        self.rings();
        let _ = self.born();
        r.c(RESET + 0x50, 1 << 2, 0);
        r.c(RESET, 0, 1);
        thread::sleep_ms(10);
        r.c(RESET, 1, 0);
        cpu(&r);
        self.rings();
        self.born()?;
        self.quiet();
        self.rings();
        self.tell_queues()?;
        r.c(CORE, 0, 1 << 13);
        Ok(())
    }

    fn quiet(&self) {
        self.r.w(CORE + 8, 0);
        self.r.w(CORE + 0x14, 0x7_FC00);
        self.r.r(CORE + 8);
    }

    // ---- its memory, before it has a program ----

    /// Copies between its memory and ours, `n` bytes.
    fn copy(&mut self, there: u32, n: usize, write: bool) -> Done {
        let r = self.r;
        let far = (r.r(CORE) & 0x7FF) << 21 | if there >= 0x10_0000 { 0x10_0000 } else { 0 } | there & 0xF_FFFF;
        let here = self.probe.phys() as u32;
        let (from, to) = if write { (here, far) } else { (far, here) };
        self.probe_in.offer(&r, to);
        self.probe_out.push(&r, from, n, false);
        let t0 = timer::uptime_ms();
        let got = loop {
            if let Some(n) = self.probe_in.ready() {
                break n;
            }
            if timer::uptime_ms() > t0 + 50 {
                return Err(MUTE);
            }
            delay_us(20);
        };
        self.probe_in.at = (self.probe_in.at + 1) % 2;
        if got == n { Ok(()) } else { Err(MUTE) }
    }

    fn peek(&mut self, at: u32) -> Done<u32> {
        self.copy(at, 4, false)?;
        Ok(self.probe.r32(0))
    }

    fn poke(&mut self, at: u32, d: &[u8]) -> Done {
        self.probe.slice_mut(0, d.len()).copy_from_slice(d);
        fence(Ordering::SeqCst);
        self.copy(at, d.len(), true)
    }

    /// Tells it what each queue is for.
    fn tell_queues(&mut self) -> Done {
        let state = self.peek(WISHES + 0xF8)?;
        if state == 0 {
            return Err(MUTE);
        }
        // Queue, direction (1 to us, 2 to it), places and the most that fits.
        let queues = [
            (0, 2, 32, 256),
            (1, 1, 32, 2048),
            (2, 1, 64, 2048),
            (3, 2, 32, 2048),
            (4, 2, 256, 256),
            (5, 1, 32, 512),
            (6, 3, 32, 4096),
        ];
        let t = queues.iter().fold(text(), |t, (q, way, n, size)| t.ws(&[*q, *way, *n, *size, 0, 0]));
        let at = self.peek(state)?;
        let ways = [(0x104, 3, 2), (0x102, 3, 2), (0x101, 3, 2), (0x103, 3, 2), (0x100, 3, 2), (1, 0, 1), (0xFE00, 0, 1), (0x300, 4, 5)];
        let w = ways.iter().fold(text(), |t, (service, to, from)| t.ws(&[*service, 2, *to, *service, 1, *from]));
        let ways = self.peek(state + 4)?;
        if at == 0 || ways == 0 {
            return Err(MUTE);
        }
        self.poke(at, &t.0)?;
        self.poke(ways, &w.zeros(12).0)?;
        let flags = self.peek(state + 32)?;
        self.poke(state + 32, &(flags & !1).to_le_bytes())?;
        let early = self.peek(WISHES + 0x100)?;
        self.poke(WISHES + 0x100, &(early | 0x6D8A << 16 | 9).to_le_bytes())?;
        let more = self.peek(WISHES + 0xCC)?;
        self.poke(WISHES + 0xCC, &(more | 1 << 4).to_le_bytes())
    }

    // ---- its first loader ----

    /// An order of the loader, and what it answers if it answers something.
    fn loader(&mut self, t: Text, answer: usize) -> Done<Vec<u8>> {
        let r = self.r;
        if answer != 0 {
            let (i, at) = (self.arrivals[0].put, self.arrivals[0].phys(self.arrivals[0].put));
            self.arrivals[0].offer(&r, at);
            debug_assert!(i == self.arrivals[0].at);
        }
        self.control.copy(&r, &t.0)?;
        let t0 = timer::uptime_ms();
        let mut turns = 0;
        loop {
            if answer == 0 {
                if self.control.room(&r) == self.control.n - 1 {
                    return Ok(Vec::new());
                }
            } else if let Some(n) = self.arrivals[0].ready() {
                let q = &mut self.arrivals[0];
                let d = q.bufs.as_ref().map(|b| b.slice(q.at * q.size, n.min(q.size)).to_vec()).unwrap_or_default();
                q.list.w32(q.at * 8 + 4, 0);
                q.at = (q.at + 1) % q.n;
                return if d.len() >= answer { Ok(d) } else { Err(MUTE) };
            }
            if timer::uptime_ms() > t0 + 3000 {
                return Err(MUTE);
            }
            turns += 1;
            if turns < 200 { delay_us(5) } else { thread::sleep_ms(1) }
        }
    }

    fn wish(&mut self, which: u32, v: u32) -> Done {
        self.loader(text().ws(&[3, WISHES + which, 4, v]), 0).map(|_| ())
    }
    fn asked(&mut self, which: u32) -> Done<u32> {
        Ok(u32_at(&self.loader(text().ws(&[2, WISHES + which, 4]), 4)?, 0))
    }
    fn run(&mut self, with: u32) -> Done<u32> {
        Ok(u32_at(&self.loader(text().ws(&[4, PROGRAM, with]), 4)?, 0))
    }

    /// Gives it a program.
    fn give(&mut self, d: &[u8]) -> Done {
        self.loader(text().ws(&[13, PROGRAM]), 0)?;
        for p in d.chunks(248) {
            self.loader(text().ws(&[14, p.len().next_multiple_of(4) as u32]).b(p).whole(), 0)?;
        }
        self.loader(text().ws(&[13, 0]), 0).map(|_| ())
    }

    /// Which board it is on: each one has its own adjustments of the radio.
    fn find_board(&mut self) -> Done {
        let [v, d, sv, sd] = self.ids;
        let mut names: Vec<String> = Vec::new();
        if !self.program.otp.is_empty() {
            let otp = core::mem::take(&mut self.program.otp);
            let given = self.give(&otp);
            self.program.otp = otp;
            given?;
            let a = self.run(0x10)?;
            let (chip, board) = (a >> 15 & 3, a >> 10 & 31);
            if a & 0xFF == 0 && board != 0 {
                names.push(format!("bus=pci,bmi-chip-id={chip},bmi-board-id={board}"));
            }
            self.shake()?;
        }
        names.push(format!("bus=pci,vendor={v:04x},device={d:04x},subsystem-vendor={sv:04x},subsystem-device={sd:04x}"));
        for n in &names {
            if let Some(b) = board(&self.boards, n) {
                serial_println!("[WIFI] {}: placa {}", self.name, n);
                self.board = b;
                return Ok(());
            }
        }
        if !self.common.is_empty() {
            serial_println!("[WIFI] {}: placa {:?} desconocida, con los datos comunes", self.name, names);
            self.board = self.common.clone();
            return Ok(());
        }
        serial_println!("[WIFI][ERR] {}: sin datos para la placa {:?}", self.name, names);
        Err("no hay datos de radio para esta tarjeta Wi-Fi Qualcomm")
    }

    fn boot(&mut self) -> Done {
        let r = self.r;
        self.shake()?;
        let kind = r.r(RESET + 0xF0);
        let what = self.loader(text().w(8), 12)?;
        serial_println!("[WIFI] {}: chip {:#x}, versión {:#x}", self.name, kind, u32_at(&what, 4));
        // The QCA6174 of the first two generations take another program.
        if self.ids[1] != 0x42 && !(8..=10).contains(&(kind >> 8 & 15)) {
            return Err("este modelo antiguo de Wi-Fi Qualcomm no tiene controlador");
        }
        if self.board.is_empty() {
            self.find_board()?;
        }
        // What we want of it.
        self.wish(0, 2)?;
        let how = self.asked(0x10)?;
        self.wish(0x10, how | 1 << 9 | 2 << 12 | 1 << 3)?;
        self.wish(0x44, 0)?;
        self.wish(0x104, 0)?;
        self.wish(0xBC, self.ids[1] as u32)?;
        let at = self.asked(0x54)?;
        let b = core::mem::take(&mut self.board);
        let written = b[..b.len().min(8192)].chunks(240).enumerate().try_for_each(|(i, p)| {
            let n = p.len().next_multiple_of(4) as u32;
            self.loader(text().ws(&[3, at + i as u32 * 240, n]).b(p).whole(), 0).map(|_| ())
        });
        self.board = b;
        written?;
        self.wish(0x58, 1)?;
        let otp = core::mem::take(&mut self.program.otp);
        let main = core::mem::take(&mut self.program.main);
        let done = (|| {
            if !otp.is_empty() {
                self.give(&otp)?;
                let a = self.run(0)?;
                if a != 0 && !self.program.can(7) {
                    serial_println!("[WIFI][ERR] {}: calibración {:#x}", self.name, a);
                    return Err("la tarjeta Wi-Fi no puede leer su calibración");
                }
            }
            if self.program.can(9) {
                self.wish(0x20, 1)?;
            }
            self.give(&main)
        })();
        (self.program.otp, self.program.main) = (otp, main);
        done?;
        self.wish(0x14, 0)?;
        (self.said, self.seqs, self.credits) = (Heard::default(), [0; 9], 0);
        (self.radio, self.frames) = (0xFF, 0xFF);
        self.free = (0..SLOTS as u16).collect();
        self.loader(text().w(1), 0)?;
        for q in &mut self.arrivals {
            q.fill(&r);
        }
        self.prepare()
    }

    // ---- talking with its program ----

    fn wait(&mut self, ms: u64, f: impl Fn(&Self) -> bool) -> Done {
        let t0 = timer::uptime_ms();
        loop {
            self.look();
            if f(self) {
                return Ok(());
            }
            if self.dead || timer::uptime_ms() > t0 + ms {
                return Err(MUTE);
            }
            thread::sleep_ms(1);
        }
    }

    fn envelope(&mut self, to: u8, flags: u8, d: &[u8]) -> Text {
        let seq = &mut self.seqs[to as usize % 9];
        *seq = seq.wrapping_add(1);
        text().b(&[to, flags]).h(d.len() as u16).b(&[0, seq.wrapping_sub(1), 0, 0]).b(d)
    }

    fn connect(&mut self, service: u16, how: u16) -> Done<u8> {
        self.said.way = None;
        let m = self.envelope(0, 0, &text().h(2).h(service).h(how).h(0).0);
        let r = self.r;
        self.control.copy(&r, &m.0)?;
        self.wait(2000, |c| c.said.way.is_some_and(|w| w.0 == service))?;
        match self.said.way {
            Some((_, 0, to)) if (1..9).contains(&to) => Ok(to),
            _ => Err("el firmware del Wi-Fi rechaza la conexión"),
        }
    }

    /// An order about the radio.
    fn order(&mut self, id: u32, t: Text) -> Done {
        if self.dead {
            return Err(MUTE);
        }
        let d = text().w(id).b(&t.0);
        // It says how much it can take.
        let cost = (d.0.len() + 8).div_ceil(self.credit);
        if self.credits < cost {
            let _ = self.wait(3000, |c| c.credits >= cost);
            if self.credits < cost {
                serial_println!("[WIFI][ERR] {}: no acepta la orden {:#x}", self.name, id);
                self.dead = true;
                return Err(MUTE);
            }
        }
        self.credits -= cost;
        let m = self.envelope(self.radio, 1, &d.0);
        let r = self.r;
        self.orders.copy(&r, &m.0)
    }

    /// An order about the queue of frames.
    fn frame_order(&mut self, t: Text) -> Done {
        let m = self.envelope(self.frames, 0, &t.0);
        let r = self.r;
        self.data.copy(&r, &m.0)
    }

    fn prepare(&mut self) -> Done {
        self.wait(5000, |c| c.said.credit.is_some())?;
        let (n, size) = self.said.credit.unwrap_or((0, 0));
        if n == 0 || size == 0 {
            return Err(MUTE);
        }
        (self.credits, self.credit) = (n as usize, size as usize);
        // Frames are not counted; all that it can take is for the orders.
        self.frames = self.connect(FRAMES, 1 << 3)?;
        self.radio = self.connect(RADIO, n.min(255) << 8)?;
        let m = self.envelope(0, 0, &text().h(5).zeros(10).0);
        let r = self.r;
        self.control.copy(&r, &m.0)?;
        self.wait(5000, |c| c.said.services.is_some())?;
        if !self.serves(0x41) {
            return Err("este firmware del Wi-Fi es demasiado antiguo");
        }
        self.by_order = (self.serves(0x4C) || self.program.can(2)) && self.program.can(18);
        self.lend()?;
        self.order(1, self.settings())?;
        self.wait(5000, |c| c.said.ready)?;
        if self.mac == [0; 6] || self.mac[0] & 1 != 0 {
            return Err("la tarjeta Wi-Fi no tiene dirección propia");
        }
        // One station that comes and goes sets its filters right.
        self.station()?;
        self.order(0x5002, text().part(0x57, text().w(0)))?;
        self.settle()?;
        // The queue of what comes from the air.
        let base = self.air.phys() as u32;
        for i in 0..AIR_FULL {
            self.air_list.w32(i * 4, base + (i * SLOT) as u32);
        }
        self.air_put = AIR_FULL;
        self.air_list.w32(AIR_N * 4, AIR_FULL as u32);
        fence(Ordering::SeqCst);
        self.frame_order(text().w(0))?;
        self.wait(3000, |c| c.said.version.is_some())?;
        if !matches!(self.said.version, Some((2 | 3, _))) {
            return Err("el firmware del Wi-Fi no es para este controlador");
        }
        let list = self.air_list.phys() as u32;
        let t = text().b(&[2, 1, 0, 0]).ws(&[list + AIR_N as u32 * 4, list]);
        let t = t.h(AIR_N as u16).h(SLOT as u16).h(0xFFFF).h(AIR_FULL as u16);
        // Where to write each thing it knows about a frame, in words.
        let places = [236, ABOUT as u16, 84, 124, 12, 80, 24, 40, 4, 8];
        self.frame_order(places.iter().fold(t, |t, p| t.h(p / 4)))?;
        self.frame_order(text().b(&[5, 64, 3]))?;

        let chains = (1u32 << self.radios) - 1;
        for (id, v) in [(0x22, 1), (0x0A, 1), (1, chains), (2, chains), (0x23, 0), (0x25, 1), (3, 40), (4, 40)] {
            self.order(0x4003, text().part(0x52, text().ws(&[0, id, v])))?;
        }
        let list: Vec<u8> = NEAR.iter().chain(if self.far { &FAR[..] } else { &[] }).copied().collect();
        let all = list.iter().fold(text(), |t, ch| t.part(0x50, place(*ch)));
        self.order(0x3003, text().part(0x4F, text().w(list.len() as u32)).part(PARTS, all))?;
        let rules = self.rules;
        self.order(0x4001, text().part(0x51, text().ws(&[0, rules, rules, rules, 0xFF, 0xFF])))?;
        self.station()?;
        self.adjust(0x22, self.radios as u32)?;
        self.adjust(1, 2347)?;
        self.settle()
    }

    fn serves(&self, what: usize) -> bool {
        let Some(s) = &self.said.services else { return false };
        // Four in each word; and those that do not fit, from the beginning again.
        let (word, bit) = if what < s.len() { (what / 4, what % 4) } else { ((what - s.len()) / 32, (what - s.len()) % 32) };
        u32_at(s, word * 4) & 1 << bit != 0
    }

    /// The memory of ours that its program wants.
    fn lend(&mut self) -> Done {
        let needs = core::mem::take(&mut self.said.needs);
        let mut lent: Vec<(u32, DmaBuf)> = Vec::new();
        for [id, size, by, n] in needs {
            let n = match by {
                b if b & 6 != 0 => 34,
                b if b & 1 != 0 => 5,
                _ => n,
            };
            let size = n as usize * (size as usize).next_multiple_of(4);
            if size == 0 || size > 16 << 20 {
                return Err(BAD);
            }
            let old = self.lent.iter().position(|(i, b)| *i == id && b.len() >= size);
            let mut b = match old {
                Some(i) => self.lent.swap_remove(i).1,
                None => low(size)?,
            };
            b.zero();
            lent.push((id, b));
        }
        self.lent = lent;
        Ok(())
    }

    fn settings(&self) -> Text {
        let n = self.lent.len() as u32;
        let first = text().ws(&[1 << 24, 53, 0x5F41_4351, 0x4C4D, 0, 0, n]);
        let limits = [
            // Stations, others, of them the program orders their frames, keys and flows.
            4, 33, 4, 4, 2, 66, 0x10, 7, 7, 100, 100, 100, 40,
            // Frames as they are on the air, searches, networks to watch.
            1, 4, 4, 4, 8, 0, 0, 0, 0x400, 0x20, 0, 0, 0, 0, 2,
            // Frames on their way, pieces of each.
            1056, 2, 1, 0x20, 2, 5, 22, 6, 0, 1, 1, 0, 0, 0, 0,
            1 << 9,
        ];
        let memory = self.lent.iter().fold(text(), |t, (id, b)| {
            t.part(0x4C, text().ws(&[*id, b.phys() as u32, b.len() as u32, 0]))
        });
        text().part(0x4A, first).part(0x4B, text().ws(&limits)).part(PARTS, memory)
    }

    /// Everything ordered so far is done.
    fn settle(&mut self) -> Done {
        self.echoes = self.echoes.wrapping_add(1).max(1);
        let n = 0x0B17_0000 + (self.echoes & 0xFFFF);
        self.order(0x1D001, text().part(0x95, text().w(n)))?;
        self.wait(3000, move |c| c.said.echo == n)
    }

    fn station(&mut self) -> Done {
        let me = self.mac;
        self.order(0x5001, text().part(0x56, text().ws(&[0, 2, 0]).mac(&me)))
    }

    fn adjust(&mut self, what: u32, v: u32) -> Done {
        self.order(0x5008, text().part(0x5F, text().ws(&[0, what, v])))
    }

    // ---- what it says ----

    /// Takes out all that the card has left. True if there was something.
    fn look(&mut self) -> bool {
        let r = self.r;
        let mut some = false;
        for q in 0..self.arrivals.len() {
            for _ in 0..self.arrivals[q].n {
                let Some(d) = self.arrivals[q].take(&r) else { break };
                some = true;
                self.told(&d);
            }
        }
        some
    }

    fn told(&mut self, d: &[u8]) {
        if d.len() < 8 {
            return;
        }
        let (from, flags, n, tail) = (d[0], d[1], u16_at(d, 2) as usize, d[4] as usize);
        let Some(mut m) = d.get(8..8 + n) else { return };
        if flags & 2 != 0 {
            let Some(cut) = n.checked_sub(tail) else { return };
            let mut t = &m[cut..];
            m = &m[..cut];
            while t.len() >= 4 {
                let Some(p) = t.get(4..4 + t[1] as usize) else { break };
                if t[0] == 1 {
                    for c in p.chunks_exact(4).filter(|c| c[0] == self.radio) {
                        self.credits += c[1] as usize;
                    }
                }
                t = &t[4 + p.len()..];
            }
        }
        if m.is_empty() {
            return;
        }
        match from {
            0 if m.len() >= 8 => match u16_at(m, 0) {
                1 => self.said.credit = Some((u16_at(m, 2), u16_at(m, 4))),
                3 => self.said.way = Some((u16_at(m, 2), m[4], m[5])),
                _ => {}
            },
            f if f == self.radio && m.len() >= 4 => self.news(u32_at(m, 0) & 0xFF_FFFF, &m[4..]),
            f if f == self.frames => self.frame_news(m),
            _ => {}
        }
    }

    fn news(&mut self, id: u32, d: &[u8]) {
        let p = parts(d);
        let get = |kind: u16| p.iter().find(|p| p.0 == kind).map(|p| p.1);
        match id {
            // What it can do, and what it needs.
            1 => {
                let Some(e) = get(0x20) else { return };
                self.radios = (u32_at(e, 36)).clamp(1, 2) as u8;
                if let Some(c) = get(0x21) {
                    self.far = u32_at(c, 32) >= 5180;
                    let rules = u32_at(c, 0) & 0xFFFF;
                    self.rules = if (0x60..0x70).contains(&rules) { rules } else { 0x60 };
                }
                self.said.needs = parts(get(PARTS).unwrap_or(&[]))
                    .iter()
                    .filter(|p| p.0 == 0x22)
                    .take(u32_at(e, 72) as usize)
                    .map(|p| core::array::from_fn(|i| u32_at(p.1, i * 4)))
                    .collect();
                self.said.services = get(WORDS).map(<[u8]>::to_vec);
            }
            2 => {
                if let Some(e) = get(0x23).filter(|e| e.len() >= 36) {
                    self.mac.copy_from_slice(&e[24..30]);
                    self.said.ready = u32_at(e, 32) == 0;
                }
            }
            // Of a search.
            0x3001 => {
                let Some(e) = get(0x24) else { return };
                let over = u32_at(e, 0) & (2 | 0x10 | 0x40) != 0;
                if over && self.search.as_ref().is_some_and(|s| s.id == u32_at(e, 16)) {
                    self.search = None;
                    self.heard = timer::uptime_ms();
                    self.inbox.push_back(Said::Note { group: 1, code: 0x0F, data: Vec::new() });
                }
            }
            0x5001 => self.said.started = get(0x28).map(|e| u32_at(e, 12)),
            0x5002 => self.said.stopped = true,
            0x5003 => self.said.key = true,
            0x1D001 => {
                // Whatever part it comes in: it has only one word.
                self.said.echo = p.first().map_or(0, |p| u32_at(p.1, 0));
            }
            // It does not hear the network, or it was thrown out.
            0xB001 | 0x6001 => {
                if self.linked && (id == 0x6001 || get(0x30).is_some_and(|e| u32_at(e, 4) == 2)) {
                    self.lost();
                }
            }
            0x7001 => {
                let (Some(e), Some(f)) = (get(0x2C), get(BYTES)) else { return };
                let Some(f) = f.get(..u32_at(e, 16) as usize).filter(|f| f.len() >= 24) else { return };
                // Broken, or that it could not open.
                if u32_at(e, 20) & (1 | 8 | 0x10 | 0x20) != 0 || f[0] & 0x0C != 0 {
                    return;
                }
                if self.joined.as_ref().is_some_and(|b| f[10..16] == b.bssid) {
                    self.heard = timer::uptime_ms();
                }
                let signal = (u32_at(e, 4) as i32 - 95).clamp(-110, -1) as i8;
                self.arrive(f.to_vec(), u32_at(e, 0) as u8, signal, false);
            }
            0x7006 => {
                if let Some(e) = p.first().map(|p| p.1).filter(|e| e.len() >= 8) {
                    self.sent(u32_at(e, 0), u32_at(e, 4) == 0);
                }
            }
            0x7007 => {
                let n = p.first().map_or(0, |p| u32_at(p.1, 0) as usize);
                let mut lists = p.iter().filter(|p| p.0 == WORDS).map(|p| p.1);
                if let (Some(ids), Some(how)) = (lists.next(), lists.next()) {
                    for i in 0..n.min(ids.len() / 4).min(how.len() / 4) {
                        self.sent(u32_at(ids, i * 4), u32_at(how, i * 4) == 0);
                    }
                }
            }
            _ => {}
        }
    }

    fn frame_news(&mut self, m: &[u8]) {
        match m[0] {
            0 if m.len() >= 3 => self.said.version = Some((m[2], m[1])),
            3 => self.said.peer = true,
            0x0B => self.said.key = true,
            7 if m.len() >= 4 => {
                for id in m[4..].chunks_exact(2).take(m[2] as usize) {
                    self.sent(u16_at(id, 0) as u32, m[1] & 7 == 0);
                }
            }
            0x0E if m.len() >= 12 => self.sent(u32_at(m, 4), u32_at(m, 8) == 0),
            0x12 if m.len() >= 8 => self.from_air(m),
            _ => {}
        }
    }

    /// A frame that has gone out (or not): its memory is free again.
    fn sent(&mut self, id: u32, well: bool) {
        if id as usize >= SLOTS || self.free.contains(&(id as u16)) {
            return;
        }
        self.free.push(id as u16);
        if well {
            self.heard = timer::uptime_ms();
        } else if self.linked {
            self.inbox.push_back(Said::Note { group: 0xFF, code: 0, data: Vec::new() });
        }
    }

    fn lost(&mut self) {
        let mut data = alloc::vec![0; 12];
        data[8] = 200;
        self.heard = timer::uptime_ms();
        self.inbox.push_back(Said::Note { group: 3, code: 0xF6, data });
    }

    fn arrive(&mut self, data: Vec<u8>, channel: u8, signal: i8, secret: bool) {
        if self.inbox.len() < 1000 {
            self.inbox.push_back(Said::Frame { data, channel, signal, clock: 0, secret });
        }
    }

    /// Frames of the network, already in order and open. Several can have come in the same one.
    fn from_air(&mut self, m: &[u8]) {
        // Those it has kept for later, and pieces of frames, are not understood.
        let skip = m[1] & (1 << 5 | 1 << 6) != 0;
        let base = self.air.phys() as u32;
        let mut together: Vec<(usize, usize)> = Vec::new();
        for d in m[8..].chunks_exact(8).take(u16_at(m, 6) as usize) {
            let Some(off) = u32_at(d, 0).checked_sub(base).map(|o| o as usize) else { continue };
            if off % SLOT != 0 || off / SLOT >= AIR_FULL {
                continue;
            }
            together.push((off / SLOT, u16_at(d, 4) as usize));
            let end = u32_at(self.air.slice(off, ABOUT), 56);
            if end & 1 << 15 != 0 {
                if !skip {
                    self.open(&together);
                }
                self.give_back(&together);
                together.clear();
            }
        }
        self.give_back(&together);
    }

    fn give_back(&mut self, list: &[(usize, usize)]) {
        for (i, _) in list {
            self.air_list.w32(self.air_put * 4, (self.air.phys() + (i * SLOT) as u64) as u32);
            self.air_put = (self.air_put + 1) % AIR_N;
        }
        fence(Ordering::SeqCst);
        self.air_list.w32(AIR_N * 4, self.air_put as u32);
    }

    fn open(&mut self, list: &[(usize, usize)]) {
        let about = |i: usize| self.air.slice(i * SLOT, ABOUT);
        let (Some(first), Some(last)) = (list.first(), list.last()) else { return };
        let (first, last) = (about(first.0), about(last.0));
        let state = u32_at(last, 4);
        let closed = first[237] & 0x40 != 0;
        // Broken, or whose lock was not right.
        let bad = 1 << 30 | 1 << 27 | 1 << 17 | if closed { 1 << 29 | 1 << 28 | 1 << 3 } else { 0 };
        if state & 1 << 31 == 0 || state & bad != 0 || state & (1 << 8 | 1 << 9) != 0 {
            return;
        }
        let Some(b) = &self.joined else { return };
        let (bssid, channel) = (b.bssid, b.channel);
        let signal = (first[100] as i32 - 95).clamp(-110, -1) as i8;
        let mut good = Vec::new();
        for (i, n) in list {
            let kind = u32_at(about(*i), 32) >> 8 & 3;
            let Some(f) = (*n <= SLOT - ABOUT).then(|| self.air.slice(i * SLOT + ABOUT, *n)) else { return };
            if kind != 1 || f.len() < 24 || f[0] & 0x4C != 8 || f[1] & 3 != 2 || f[10..16] != bssid {
                continue;
            }
            // Somebody passes a plain frame off as several.
            if list.len() > 1 && f[4..10] == [0xAA, 0xAA, 3, 0, 0, 0] {
                return;
            }
            let Some(rest) = f.get(mlme::header(f).next_multiple_of(4)..) else { continue };
            let mut out = f[..24].to_vec();
            // It has put the pieces together and thrown out the repeated ones.
            (out[0], out[1], out[22]) = (8, 2, out[22] & 0xF0);
            out.extend_from_slice(rest);
            good.push(out);
        }
        if !good.is_empty() {
            self.heard = timer::uptime_ms();
        }
        for f in good {
            self.arrive(f, channel, signal, closed);
        }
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
        let endless = self.search.as_ref().is_some_and(|s| now > s.since + 30_000);
        self.full = if self.free.is_empty() { if self.full == 0 { now } else { self.full } } else { 0 };
        let state = self.r.r(STATE);
        // Gone, its program has fallen, or it was born again.
        if state == ALL || state & 1 != 0 || self.r.r(self.orders.regs) != self.orders.list.phys() as u32 || endless || self.full != 0 && now > self.full + 5000 {
            serial_println!("[WIFI][ERR] {}: ha dejado de funcionar ({:#x})", self.name, state);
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
                self.put(&f, false);
            }
        }
        if now > self.heard + 8000 {
            self.lost();
        }
    }

    // ---- searching ----

    pub fn search(&mut self, name: Option<&[u8]>, _: bool) -> Done {
        self.give_up_search()?;
        self.searches = self.searches % 0xFFF + 1;
        let id = 0xA000 | self.searches;
        let list: Vec<u32> = NEAR.iter().chain(if self.far { &FAR[..] } else { &[] }).map(|c| mhz(*c)).collect();
        let name = name.unwrap_or(&[]);
        let name = &name[..name.len().min(32)];
        // What it asks with, without its head, the name and the channel.
        let ask = mlme::probe(&self.mac, &[], 1);
        let ask = &ask[26..ask.len() - 3];
        let tell = 1 | 2 | 4 | 8 | 0x10 | 0x40 | 0x100;
        let t = text().ws(&[id, 0xA001, 0, 1, tell, 50, 130, 50, 200, 0, 0, 0, 20_000, 5, 0x10 | 0x20]);
        let t = t.ws(&[0, list.len() as u32, 1, 1, ask.len() as u32, 3]).zeros(16);
        let t = text()
            .part(0x4D, t)
            .part(WORDS, text().ws(&list))
            .part(FIXED, text().w(name.len() as u32).b(name).zeros(32 - name.len()))
            .part(FIXED, text().mac(&[0xFF; 6]))
            .part(BYTES, text().b(ask).whole());
        self.search = Some(Search { id, since: timer::uptime_ms() });
        self.order(0x3001, t)
    }

    fn give_up_search(&mut self) -> Done {
        let Some(s) = &self.search else { return Ok(()) };
        let id = s.id;
        self.order(0x3002, text().part(0x4E, text().ws(&[0xA001, id, 0, 0])))?;
        let _ = self.wait(1500, |c| c.search.is_none());
        if self.search.take().is_none() {
            // Nobody has to know that this one is over.
            if let Some(i) = self.inbox.iter().rposition(|n| matches!(n, Said::Note { group: 1, code: 0x0F, .. })) {
                self.inbox.remove(i);
            }
        }
        if self.dead { Err(MUTE) } else { Ok(()) }
    }

    // ---- a network ----

    fn leave(&mut self) -> Done {
        if core::mem::take(&mut self.linked) {
            self.order(0x5007, text().part(0x5E, text().w(0)))?;
        }
        if let Some(b) = self.joined.take() {
            self.order(0x6002, text().part(0x62, text().w(0).mac(&b.bssid)))?;
        }
        if core::mem::take(&mut self.started) {
            self.said.stopped = false;
            self.order(0x5006, text().part(0x5D, text().w(0)))?;
            self.wait(3000, |c| c.said.stopped)?;
        }
        Ok(())
    }

    /// Goes to the channel of the network it is going to join.
    pub fn tune(&mut self, b: &Bss) -> Done {
        self.give_up_search()?;
        self.leave()?;
        self.said.started = None;
        let t = text().ws(&[0, 0, b.interval as u32, b.dtim_period.max(1) as u32]).zeros(72 - 16);
        // Here it speaks because the network is there: it does not have to listen first.
        let mut ch = place(b.channel);
        ch.0[12] &= 0x3F;
        self.order(0x5003, text().part(0x58, t).part(0x50, ch).part(PARTS, text()))?;
        self.wait(5000, |c| c.said.started.is_some())?;
        if self.said.started != Some(0) {
            serial_println!("[WIFI][ERR] {}: no va al canal {} ({:?})", self.name, b.channel, self.said.started);
            return Err("la tarjeta Wi-Fi no puede usar ese canal");
        }
        self.started = true;
        // It does not doze.
        self.order(0x9001, text().part(0x6C, text().ws(&[0, 0])))?;
        self.adjust(7, if b.short_slot || b.channel > 14 { 2 } else { 1 })?;
        self.adjust(3, b.interval as u32)?;
        self.said.peer = false;
        self.joined = Some(b.clone());
        self.heard = timer::uptime_ms();
        self.order(0x6001, text().part(0x61, text().w(0).mac(&b.bssid).w(0)))?;
        self.wait(3000, |c| c.said.peer)
    }

    /// The network has accepted us with number `id`.
    pub fn accepted(&mut self, b: &Bss, id: u16) -> Done {
        let near = b.channel <= 14;
        let id = id as u32 & 0x3FFF;
        let slow = |r: u8| mlme::SLOW.iter().any(|s| s & 0x7F == r);
        let known = |r: &u8| near && slow(*r) || mlme::FAST.contains(r);
        let mut rates: Vec<u8> = b.rates.iter().map(|r| r & 0x7F).filter(known).collect();
        if rates.is_empty() {
            rates = if near { [2, 4, 11, 22].to_vec() } else { mlme::FAST.to_vec() };
        }
        let mode = match rates.iter().all(|r| slow(*r)) {
            true => 2,
            false => near as u32,
        };
        for r in rates.iter_mut().filter(|r| slow(**r)) {
            *r |= 0x80;
        }
        let safe = !b.rsn.is_empty();
        let caps = 1 | if safe { 1 << 4 } else { 0 } | if b.short_slot { 1 << 10 } else { 0 };
        let flags = 1 | if safe { 1 << 2 } else { 0 };
        let t = text().mac(&b.bssid).ws(&[0, 1, id, flags, caps, 5, 0, 0, 0, 0, 1, 0, mode, 0, 0, rates.len() as u32, 0]);
        let t = text().part(0x65, t).part(BYTES, text().b(&rates).whole()).part(BYTES, text()).part(0x66, text().zeros(16));
        self.order(0x6005, t)?;
        self.order(0x5005, text().part(0x5C, text().ws(&[0, id]).mac(&b.bssid)))?;
        // Some of its programs only wake up for the network when they are poked.
        self.peer_set(b, 0xFF, 1)?;
        self.settle()?;
        self.linked = true;
        self.heard = timer::uptime_ms();
        Ok(())
    }

    fn peer_set(&mut self, b: &Bss, what: u32, v: u32) -> Done {
        self.order(0x6004, text().part(0x64, text().w(0).mac(&b.bssid).ws(&[what, v])))
    }

    pub fn key(&mut self, k: &Key) -> Done {
        let Some(b) = self.joined.clone() else { return Ok(()) };
        self.said.key = false;
        let t = text().w(0).mac(&b.bssid).ws(&[k.id as u32, k.group as u32, 4]).zeros(56).ws(&[16, 0, 0]);
        self.order(0x5009, text().part(0x60, t).part(BYTES, text().b(&k.key)))?;
        self.wait(3000, |c| c.said.key)?;
        if k.group { Ok(()) } else { self.peer_set(&b, 3, 1) }
    }

    pub fn country(&mut self, _: [u8; 2], _: u8) -> Done {
        Ok(())
    }

    pub fn room(&self) -> bool {
        !self.dead && self.free.len() > 16
    }

    /// A frame to the air, at the rate the card chooses. `seal`: encrypted, by the card.
    pub fn send(&mut self, f: &[u8], _: bool, seal: bool) -> bool {
        if self.dead || f.len() < mlme::header(f) || f.len() > SLOT - 64 - 16 {
            return false;
        }
        self.put(f, seal && f[0] & 0x0C == 8)
    }

    fn put(&mut self, f: &[u8], seal: bool) -> bool {
        let r = self.r;
        let version = self.said.version.unwrap_or((3, 0)).0;
        let manage = f[0] & 0x0C == 0;
        // The old programs do not say if this one arrived, unless it goes like those.
        let manage_like = manage || version < 3 && f[0] & 0x4C == 0x48;
        if self.data.room(&r) < 2 {
            return false;
        }
        let Some(id) = self.free.pop() else { return false };
        let slot = id as usize * SLOT;
        let here = (self.slots.phys() + slot as u64) as u32;
        let frame = self.slots.slice_mut(slot + 64, f.len().next_multiple_of(4).max(52));
        frame.fill(0);
        frame[..f.len()].copy_from_slice(f);
        if seal {
            frame[1] |= 0x40;
        }
        fence(Ordering::SeqCst);
        if manage && self.by_order {
            let first = &f[..f.len().min(64)];
            let first = text().b(first).whole();
            let t = text().ws(&[0, id as u32, 0, here + 64, 0, f.len() as u32, first.0.len() as u32]);
            return self.order(0x7008, text().part(0x1A6, t).part(BYTES, first)).is_ok();
        }
        if manage_like && version < 3 {
            let mut t = text().w(7).ws(&[here + 64, id as u32, f.len() as u32, 0]).b(&f[..f.len().min(32)]);
            t.0.resize(20 + 32, 0);
            return self.frame_order(t).is_ok();
        }
        let ask = f.len().min(50).next_multiple_of(4);
        let kind = if manage { 3 } else { 1 };
        let tid = if manage { 0x11 } else { 0x10 };
        let head = text()
            // Where the frame is.
            .ws(&if manage { [0; 4] } else { [here + 64, f.len() as u32, 0, 0] })
            .b(&[self.frames, 0])
            .h((16 + ask) as u16)
            .zeros(4)
            .b(&[1, 1 | if seal { 0 } else { 1 << 2 } | kind << 5])
            .h(tid << 6 | 1 << 11)
            .h(f.len() as u16)
            .h(id)
            .w(if manage { here + 64 } else { here })
            .w(0xFFFF);
        self.slots.slice_mut(slot, 40).copy_from_slice(&head.0);
        self.data.push(&r, here + 16, 24, true);
        self.data.push(&r, here + 64, ask, false);
        true
    }
}
