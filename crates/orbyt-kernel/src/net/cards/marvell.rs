//! Marvell Yukon 2 (88E80xx): the network card of many laptops and boards of 2005 to 2012 (Sony,
//! Toshiba, Samsung, Lenovo, Asus and the Intel Macs).

use super::{delay_us, Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

/// The lists of the card, and how many packets are kept waiting.
const LIST: usize = 512;
const NEWS: usize = 1024;
const N: usize = 128;
const BUF: usize = 2048;
const SIZE: usize = 1536;

const CONTROL: u64 = 0x0004;
const POWER: u64 = 0x0007;
const TEST: u64 = 0x0158;
const CONFIG: u64 = 0x1C00;
const RX_Q: u64 = 0x0000;
const TX_Q: u64 = 0x0280;
const QUEUE: u64 = 0x0400;
const FETCH: u64 = 0x0450;
const RAM: u64 = 0x0800;
const RX_FIFO: u64 = 0x0C48;
const TX_FIFO: u64 = 0x0D48;
const STATUS: u64 = 0x0E80;
const MAC_CTRL: u64 = 0x0F00;
const PHY_CTRL: u64 = 0x0F04;
/// The registers of the MAC itself, of 16 bits.
const MAC: u64 = 0x2800;
const GP: u64 = MAC + 0x04;
const SERIAL: u64 = MAC + 0x18;

const OWN: u8 = 0x80;
const ADDR64: u8 = 0x21;
const PACKET: u8 = 0x41;
const TCP_START: u8 = 0x12;

const XL: u8 = 0xB3;
const EC_U: u8 = 0xB4;
const EX: u8 = 0xB5;
const EC: u8 = 0xB6;
const FE: u8 = 0xB7;
const FE_P: u8 = 0xB8;
const SUPR: u8 = 0xB9;
const UL_2: u8 = 0xBA;
const OPT: u8 = 0xBC;
const PRM: u8 = 0xBD;
const OP_2: u8 = 0xBE;

pub fn name(vendor: u16, id: u16) -> Option<&'static str> {
    Some(match (vendor, id) {
        (0x11AB, 0x4340..=0x4347 | 0x4360..=0x4363 | 0x4368 | 0x4370) => "Marvell Yukon 2 Gigabit",
        (0x11AB, 0x4350..=0x4357 | 0x435A) => "Marvell Yukon Fast Ethernet",
        (0x11AB, 0x4364..=0x4367 | 0x4369..=0x436D | 0x4373) => "Marvell Yukon Gigabit",
        (0x11AB, 0x4380..=0x4382) => "Marvell Yukon Optima Gigabit",
        (0x1148, 0x9000 | 0x9E00 | 0x9E01) => "SysKonnect Gigabit",
        (0x1186, 0x4B00 | 0x4001 | 0x4B02 | 0x4B03) => "D-Link Gigabit",
        _ => return None,
    })
}

pub struct Marvell {
    r: Regs,
    name: &'static str,
    mac: [u8; 6],
    chip: u8,
    rev: u8,
    /// The three lists: what to receive, what to send and what has happened.
    rl: DmaBuf,
    tl: DmaBuf,
    news: DmaBuf,
    rx: DmaBuf,
    tx: DmaBuf,
    rput: usize,
    tput: usize,
    tdone: usize,
    seen: usize,
    next: usize,
    up: bool,
}

pub fn open(d: &PciDevice) -> Option<Marvell> {
    let r = Regs(pci::open(d, 0, 0x4000)?);
    r.w32(CONFIG + 0x80, 0);
    r.w8(CONTROL, 2);
    let (chip, rev) = (r.r8(0x11B), r.r8(0x11A) >> 4);
    if !matches!(chip, XL..=UL_2 | OPT..=OP_2) || chip == EC && rev == 0 {
        crate::serial_println!("[LAN] Marvell: chip {:02x} rev {} desconocido", chip, rev);
        return None;
    }
    // Those for optical fibre are another story.
    if matches!(r.r8(0x119), b'L' | b'S' | b'P') {
        return None;
    }
    let mut mac = [0; 6];
    for (i, b) in mac.iter_mut().enumerate() {
        *b = r.r8(0x100 + i as u64);
    }
    if !super::good(&mac) {
        return None;
    }
    let mut c = Marvell {
        r,
        name: name(d.vendor_id, d.device_id)?,
        mac,
        chip,
        rev,
        rl: super::dma(LIST * 8)?,
        tl: super::dma(LIST * 8)?,
        news: super::dma(NEWS * 8)?,
        rx: super::dma(N * BUF)?,
        tx: super::dma(N * BUF)?,
        rput: 0,
        tput: 0,
        tdone: 0,
        seen: 0,
        next: 0,
        up: false,
    };
    c.reset(super::capability(d, 0x10).is_some());
    c.start_mac();
    c.start_queues();
    Some(c)
}

impl Marvell {
    fn gigabit(&self) -> bool {
        !matches!(self.chip, FE | FE_P)
    }
    fn newer_phy(&self) -> bool {
        matches!(self.chip, XL | EC_U | EX | FE_P | SUPR)
    }
    fn new_list(&self) -> bool {
        matches!(self.chip, EX | FE_P | SUPR | OPT | PRM | OP_2)
    }
    fn saves_power(&self) -> bool {
        !matches!(self.chip, XL | EC | FE)
    }
    fn is(&self, chip: u8, rev: u8) -> bool {
        self.chip == chip && self.rev == rev
    }

    fn reset(&mut self, express: bool) {
        let r = self.r;
        // The little processor that some have, for remote management: asleep.
        if matches!(self.chip, EX | SUPR) {
            r.w32(0x0E48, 0);
            r.w16(0x0E68, r.r16(0x0E68) & !(1 << 9 | 1 << 8 | 3 << 3 | 3));
            r.w32(0x0E48, 0);
        } else {
            r.w8(0x0E68, 1 << 3);
        }
        r.w16(CONTROL, 1 << 12);
        r.w8(CONTROL, 1);
        r.w8(CONTROL, 2);
        r.w8(TEST, 2);
        r.w16(CONFIG + 6, r.r16(CONFIG + 6) | 0xF900);
        r.w8(CONTROL, 1 << 3);
        if express {
            r.w32(0x1D04, !0);
        }
        self.power();
        r.w8(TEST, 1);

        r.w8(0x0F10, 1);
        r.w8(0x0F10, 2);
        if matches!(self.chip, EX | SUPR) {
            r.w16(MAC_CTRL, 1 << 13 | 1 << 11 | 1 << 9);
        }
        if self.chip == SUPR && self.rev > 1 {
            r.w8(TEST, 2);
            r.w32(CONFIG + 0x80, 1 << 17);
            r.w8(TEST, 1);
        }
        if matches!(self.chip, OPT | PRM | OP_2) {
            let wait = if self.is(OPT, 0) {
                r.w32(0x0170, 0x80 << 16 | 1 << 7);
                10
            } else {
                3
            };
            r.w32(0x0170, 1 << 30 | 8 << 16);
            r.w8(TEST, 2);
            r.w16(CONFIG + 0x168, wait << 4 | 1);
            if self.is(PRM, 2) {
                r.w16(PHY_CTRL, r.r16(PHY_CTRL) | 1 << 13);
                r.w16(CONFIG + 0xBC, r.r16(CONFIG + 0xBC) | 1 << 7);
            }
            r.w8(TEST, 1);
            r.w32(0x0170, 1 << 30 | 8 << 16);
        }
        // No calls, no timers.
        r.w32(0x000C, 0);
        r.w32(0x0014, 0);
        r.w32(0x0168, 1);
        r.w8(0x0138, 2);
        r.w8(0x0138, 1);
        r.w32(0x0E08, 1);
        r.w8(0x0E18, 2);
        r.w8(0x0E18, 1);
        r.w8(0x0210, 2);
        r.w8(0x01A0, 2);
        for i in 0..12 {
            r.w8(0x0190 + i, 36);
        }

        r.w8(0x0F0C, 0);
        for g in [0x34, 0x38, 0x3C, 0x40] {
            r.w16(MAC + g, 0);
        }
        r.w16(MAC + 0x0C, r.r16(MAC + 0x0C) | 0xC000);

        let at = self.news.phys();
        r.w32(STATUS, 1);
        r.w32(STATUS, 2);
        r.w32(0x0E88, at as u32);
        r.w32(0x0E8C, (at >> 32) as u32);
        r.w16(0x0E84, NEWS as u16 - 1);
        r.w16(0x0E98, 10);
        r.w8(0x0EAC, 16);
        r.w8(0x0EAD, if self.is(XL, 0) { 4 } else { 16 });
        let clock = match self.chip {
            FE => 100,
            FE_P => 50,
            XL => 156,
            _ => 125,
        };
        r.w32(0x0EC0, 1000 * clock);
        r.w32(0x0ED0, 20 * clock);
        r.w32(0x0EB0, 100 * clock);
        r.w32(STATUS, 1 << 3);
        for t in [0x0EC8, 0x0EB8, 0x0ED8] {
            r.w8(t, 1 << 2);
        }
    }

    fn power(&self) {
        let r = self.r;
        r.w8(POWER, 0xA6);
        r.w32(0x0120, 1);
        r.w8(0x011D, if self.chip == XL && self.rev > 1 { 0x77 } else { 0 });
        if self.saves_power() {
            r.w32(CONFIG + 0x80, 0);
            r.w32(CONFIG + 0x84, r.r32(CONFIG + 0x84) & 0xF000);
            r.w32(CONFIG + 0x88, r.r32(CONFIG + 0x88) & 3 << 27);
            r.w32(CONFIG + 0x94, 0);
            r.w16(CONTROL, 1 << 15);
            r.set(0x015C, 1 << 13);
            r.r32(0x015C);
        }
        r.w16(CONTROL, 1 << 9);
    }

    fn phy(&self, n: u16) -> u16 {
        let r = self.r;
        r.w16(MAC + 0x80, n << 6 | 1 << 5);
        if r.until(10_000, |r| r.r16(MAC + 0x80) & 1 << 4 != 0) {
            r.r16(MAC + 0x84)
        } else {
            0
        }
    }
    fn phy_set(&self, n: u16, v: u16) {
        let r = self.r;
        r.w16(MAC + 0x84, v);
        r.w16(MAC + 0x80, n << 6);
        r.until(10_000, |r| r.r16(MAC + 0x80) & 1 << 3 == 0);
    }

    fn start_phy(&self) {
        let r = self.r;
        r.w8(TEST, 2);
        let mut v = r.r32(CONFIG + 0x40) & !(1 << 26);
        if self.chip == XL && self.rev > 1 {
            v |= 1 << 28;
        }
        r.w32(CONFIG + 0x40, v);
        r.w8(TEST, 1);
        r.r32(CONFIG + 0x40);
        if self.chip == FE {
            self.phy_set(0, 1 << 12);
        } else if self.saves_power() {
            r.w8(PHY_CTRL, 2);
        }
        delay_us(1000);

        // If a gigabit cannot be had with this cable, fall to 100.
        if !self.newer_phy() {
            let v = self.phy(0x14) & !(3 << 10 | 3 << 8 | 7 << 4) | 7 << 4;
            self.phy_set(0x14, v | if self.chip == EC { 2 << 9 | 1 << 8 } else { 1 << 8 });
        }
        let mut v = self.phy(0x10);
        if !self.gigabit() {
            v |= 3 << 4;
            if self.is(FE_P, 0) {
                self.phy_set(0x1C, self.phy(0x1C) | 1);
            }
        } else {
            v = v & !(3 << 8) | 3 << 5;
            if self.newer_phy() {
                v = v & !(7 << 12) | 2 << 12 | 1 << 11;
            }
        }
        self.phy_set(0x10, v);

        // It follows the speed and the duplex of the cable by itself; no pauses.
        r.w8(MAC_CTRL, 1 << 2);
        r.w16(GP, 1 << 1 | 1 << 13 | 1 << 4);
        if self.gigabit() {
            self.phy_set(9, 1 << 9 | 1 << 8);
        }
        self.phy_set(4, 1 | 0xF << 5);
        self.phy_set(0, 1 << 15 | 1 << 12 | 1 << 9);

        if self.chip == FE_P {
            self.phy_set(0x10, (self.phy(0x10) | 1 << 12) & !(1 << 14 | 1 << 9));
            self.phy_set(0x16, 0x0B << 8 | 5 << 4 | 4);
        }
        // What Marvell corrects in each one.
        if matches!(self.chip, EC_U | UL_2) {
            self.phy_set(0x16, 255);
            self.phy_set(0x18, 0xAA99);
            self.phy_set(0x17, 0x2011);
            if self.chip == EC_U {
                self.phy_set(0x18, 0xA204);
                self.phy_set(0x17, 0x2002);
            }
            self.phy_set(0x16, 0);
        } else if self.is(FE_P, 0) {
            self.phy_set(0x1D, 17);
            self.phy_set(0x1E, 0x3F60);
        } else if self.is(OPT, 0) {
            self.phy_set(0x16, 0xFF);
            self.phy_set(24, 0x2800);
            self.phy_set(23, 0x2001);
            self.phy_set(0x16, 0);
        } else if self.chip == PRM && r.r8(0x11A) & 0xF == 7 {
            self.phy_set(0x16, 0xFB);
            for (n, v) in [(1, 0x4099), (3, 0x1120), (11, 0x113C), (14, 0x8100), (15, 0x112A), (17, 0x1008)] {
                self.phy_set(n, v);
            }
            self.phy_set(0x16, 0xFC);
            self.phy_set(1, 0x20B0);
            self.phy_set(0x16, 0xFF);
            for (n, v) in [
                (0x156, 0x58CE),
                (0x153, 0x99EB),
                (0x141, 0x8064),
                (0x000, 0x0000),
                (0x151, 0x8433),
                (0x14B, 0x8C44),
                (0x14C, 0x0F90),
                (0x14F, 0x39AA),
                (0x14D, 0xBA33),
                (0x144, 0x0048),
                (0x152, 0x2010),
                (0x140, 0x4444),
                (0x154, 0x2F3B),
                (0x158, 0xB203),
                (0x157, 0x2029),
            ] {
                self.phy_set(17, v);
                self.phy_set(16, n | 1 << 13);
            }
            self.phy_set(0x16, 0);
        }
        if self.chip >= PRM {
            self.phy_set(0x14, self.phy(0x14) | 1 << 7);
        }
    }

    fn start_mac(&mut self) {
        let r = self.r;
        r.w8(PHY_CTRL, 1);
        r.w8(PHY_CTRL, 2);
        r.w8(MAC_CTRL, 2);
        r.r16(0x0F08);
        self.start_phy();

        let v = r.r16(MAC + 0x88);
        r.w16(MAC + 0x88, v | 1 << 5);
        for i in (0x100..=0x25C).step_by(4) {
            r.r16(MAC + i);
        }
        r.w16(MAC + 0x88, v);
        r.w16(MAC + 0x08, 4 << 10);
        r.w16(MAC + 0x0C, 1 << 15 | 1 << 14 | 1 << 13);
        r.w16(MAC + 0x10, 0xFFFF);
        r.w16(MAC + 0x14, 3 << 14 | 0x0B << 9 | 0x1C << 4 | 4);
        r.w16(SERIAL, 4 << 11 | 1 << 9 | 0x1E | if self.is(EC_U, 5) { 1 << 6 } else { 0 });
        for a in [0x28, 0x1C] {
            for i in 0..3 {
                r.w16(MAC + a + 4 * i as u64, u16::from_le_bytes([self.mac[2 * i], self.mac[2 * i + 1]]));
            }
        }
        for m in [0x50, 0x54, 0x58] {
            r.w16(MAC + m, 0);
        }

        let odd = self.is(FE_P, 0);
        r.w8(RX_FIFO, 2);
        r.w32(RX_FIFO, 1 << 3 | 1 << 7 | if matches!(self.chip, EX | FE_P) { 1 << 19 } else { 0 });
        r.w16(0x0C4C, if self.chip == XL { 0 } else { 0x187B });
        r.w16(0x0C50, if odd { 0x178 } else { 0x0B });
        r.w8(TX_FIFO, 2);
        r.w16(TX_FIFO, 1 << 3);
        if r.r8(0x11C) == 0 {
            r.w16(0x0C58, if odd { 1568 / 8 } else { 1024 / 8 });
            r.w16(0x0C5A, 768 / 8);
            r.w32(TX_FIFO, 1 << 30);
        }
        if odd {
            r.w16(0x0D40, r.r16(0x0D40) & !3);
        }
    }

    /// The card's own memory, for the queue `q`: from `start`, `space` KB.
    fn give_ram(&self, q: u64, start: u32, space: u32) {
        let (r, b) = (self.r, RAM + q);
        let (start, space) = (start * 128, space * 128);
        r.w8(b + 0x28, 2);
        r.w32(b, start);
        r.w32(b + 4, start + space - 1);
        r.w32(b + 8, start);
        r.w32(b + 0x0C, start);
        if q == RX_Q {
            r.w32(b + 0x18, space - space / 4);
            r.w32(b + 0x1C, space / 2);
            r.w32(b + 0x10, space.saturating_sub(1024));
            r.w32(b + 0x14, space / 4);
        } else {
            r.w8(b + 0x28, 1 << 5);
        }
        r.w8(b + 0x28, 1 << 3);
        r.r8(b + 0x28);
    }

    fn start_queue(&self, q: u64) {
        let (r, b) = (self.r, QUEUE + q + 0x34);
        r.w32(b, 1 << 4 | 1 << 2 | 1 << 1);
        r.w32(b, 1 << 11 | 1 << 10 | 1 << 8 | 1 << 5 | 1 << 3);
        r.w32(b, 1 << 7);
        r.w32(QUEUE + q + 0x40, 0x600);
    }

    fn start_list(&self, q: u64, at: u64) {
        let (r, b) = (self.r, FETCH + q);
        r.w32(b, 1);
        r.w32(b, 2);
        r.w32(b + 0x0C, (at >> 32) as u32);
        r.w32(b + 0x08, at as u32);
        r.w16(b + 0x04, LIST as u16 - 1);
        r.w32(b, 1 << 3);
        r.r32(b);
    }

    fn start_queues(&mut self) {
        let r = self.r;
        let ram = r.r8(0x11C) as u32 * 4;
        if ram > 0 {
            let rx = if ram < 16 { ram / 2 } else { 8 + 2 * (ram - 16) / 3 };
            self.give_ram(RX_Q, 0, rx);
            self.give_ram(TX_Q, rx, ram - rx);
            r.w8(RAM + 0x200 + 0x28, 1);
        }
        self.start_queue(TX_Q);
        if self.is(EX, 2) {
            r.w32(QUEUE + TX_Q + 0x38, 1 << 31);
        }
        if self.is(EC_U, 1) {
            r.w16(QUEUE + TX_Q + 0x42, 0x01A0);
        }
        self.start_list(TX_Q, self.tl.phys());
        put(&self.tl, &mut self.tput, 0, 0, 0, ADDR64);

        self.start_queue(RX_Q);
        r.w32(QUEUE + RX_Q + 0x40, 0x80);
        if self.chip == EC_U && self.rev > 1 {
            r.w32(QUEUE + RX_Q + 0x38, 1 << 24);
        }
        self.start_list(RX_Q, self.rl.phys());
        if !self.new_list() {
            put(&self.rl, &mut self.rput, 14 << 16 | 14, 0, 0, TCP_START);
        }
        r.w32(QUEUE + RX_Q + 0x34, 1 << 12);
        r.w32(QUEUE + RX_Q + 0x34, 1 << 14);
        put(&self.rl, &mut self.rput, 0, 0, 0, ADDR64);
        for i in 0..N {
            self.offer(i);
        }
        r.w16(0x0C54, (1520 - 8) / 4);
        r.w32(RX_FIFO, 1 << 27);
        self.bell();
        if matches!(self.chip, EX | SUPR) {
            r.w32(RX_FIFO, 1 << 22);
        }
        if self.chip >= SUPR {
            r.w16(0x0C52, 1 << 9 | 1 << 7);
            r.w32(QUEUE + TX_Q + 0x38, 1 << 25 | 1 << 27);
        }
    }

    fn offer(&mut self, i: usize) {
        let at = self.rx.phys() + (i * BUF) as u64;
        put(&self.rl, &mut self.rput, at as u32, SIZE as u16, 0, PACKET);
    }

    fn bell(&self) {
        super::fence();
        self.r.w16(FETCH + RX_Q + 0x14, self.rput as u16);
    }

    /// The next thing that happened: a packet received, if it was that.
    fn news(&mut self) -> Option<Option<(usize, u32)>> {
        let at = self.seen * 8;
        let v = self.news.r32(at + 4);
        if v >> 31 == 0 {
            return None;
        }
        super::fence();
        let s = self.news.r32(at);
        self.news.w32(at + 4, 0);
        self.seen = (self.seen + 1) % NEWS;
        Some(match v >> 24 & 0x7F {
            0x60 => Some((v as usize & 0xFFFF, s)),
            0x68 => {
                self.tdone = s as usize & 0xFFF;
                None
            }
            _ => None,
        })
    }
}

/// Another entry in a list. The owner goes last.
fn put(l: &DmaBuf, n: &mut usize, addr: u32, len: u16, ctrl: u8, op: u8) {
    l.w32(*n * 8, addr);
    super::fence();
    l.w32(*n * 8 + 4, u32::from_le_bytes([len as u8, (len >> 8) as u8, ctrl, op | OWN]));
    *n = (*n + 1) % LIST;
}

impl Card for Marvell {
    fn name(&self) -> &'static str {
        self.name
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&mut self) -> bool {
        let (r, s) = (self.r, self.phy(0x11));
        let up = s & 1 << 10 != 0 && s & 1 << 11 != 0;
        if up && !self.up {
            let slow = !self.gigabit() || s >> 14 != 2;
            r.w16(SERIAL, r.r16(SERIAL) & !0x1F | if slow { 0x18 } else { 0x1E });
            r.w16(GP, r.r16(GP) | 1 << 12 | 1 << 11);
            r.w8(0x0C3C, 2 | 4 | 0x10);
        } else if !up && self.up {
            r.w16(GP, r.r16(GP) & !(1 << 12 | 1 << 11));
            r.w8(0x0C3C, 1);
        }
        self.up = up;
        up
    }

    fn send(&mut self, f: &[u8]) -> bool {
        if (self.tput + LIST - self.tdone) % LIST >= N - 1 || f.len() > BUF {
            return false;
        }
        let i = self.tput % N;
        self.tx.slice_mut(i * BUF, f.len()).copy_from_slice(f);
        let at = self.tx.phys() + (i * BUF) as u64;
        put(&self.tl, &mut self.tput, at as u32, f.len() as u16, 1 << 7, PACKET);
        super::fence();
        self.r.w16(FETCH + TX_Q + 0x14, self.tput as u16);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        let mut any = false;
        while let Some(n) = self.news() {
            any = true;
            let Some((len, s)) = n else { continue };
            let i = self.next;
            self.next = (i + 1) % N;
            let said = (s >> 16 & 0x7FFF) as usize;
            let good = self.is(FE_P, 0) && len != said || s & 0x187B == 0 && s & 1 << 8 != 0 && len == said;
            let k = len.min(out.len());
            let good = good && (14..=SIZE).contains(&len);
            if good {
                out[..k].copy_from_slice(self.rx.slice(i * BUF, k));
            }
            self.offer(i);
            self.bell();
            if good {
                return Some(k);
            }
        }
        if any {
            self.r.w32(STATUS, 1 << 4);
        }
        None
    }
}
