//! Intel PRO/100 (Linux: e100): PCs, laptops and servers of 1997-2008, many times inside the
//! chipset itself.

use super::{delay_us, Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

const N: usize = 64;
const BUF: usize = 2048;
/// Before the frame, what is said about it.
const HEAD: usize = 16;
const NONE: u32 = !0;
const SUSPEND: u32 = 1 << 30;

pub struct E100 {
    r: Regs,
    mac: [u8; 6],
    rx: DmaBuf,
    tx: DmaBuf,
    at: usize,
    sent: usize,
    started: bool,
}

pub fn known(id: u16) -> bool {
    matches!(id, 0x1229 | 0x1209 | 0x1029..=0x103E | 0x1050..=0x1057 | 0x1059 | 0x1064..=0x106B | 0x1091..=0x1095 | 0x10FE | 0x2449 | 0x2459 | 0x245D | 0x27DC)
}

pub fn open(d: &PciDevice) -> Option<E100> {
    let r = Regs(pci::open(d, 0, 0x1000)?);
    let mut c = E100 { r, mac: [0; 6], rx: super::dma(N * BUF)?, tx: super::dma(N * BUF)?, at: 0, sent: 0, started: false };
    // Quiet first, and then from the beginning.
    r.w32(8, 2);
    delay_us(50);
    r.w32(8, 0);
    delay_us(50);
    r.w16(2, 0x100);
    let bits = c.note_size();
    for i in 0..3 {
        let w = c.note(i, bits).to_le_bytes();
        c.mac[2 * i as usize..][..2].copy_from_slice(&w);
    }
    if !super::good(&c.mac) {
        return None;
    }
    for i in 0..N {
        c.offer(i, i == N - 1);
    }
    c.order(0x60, 0).then_some(())?;
    c.order(0x06, 0).then_some(())?;
    // Its address, and how it is to work. Everything for groups comes in.
    let m = c.mac;
    c.setup(1, &m)?;
    c.setup(2, &[22, 8, 0, 0, 0, 0, 0x32, 3, 1, 0, 0x2E, 0, 0x60, 0, 0xF2, 0x48, 0, 0x40, 0xF2, 0x80, 0x3F, 0x0D])?;
    c.order(0x01, c.rx.phys() as u32).then_some(())?;
    Some(c)
}

impl E100 {
    /// It takes orders one at a time.
    fn order(&self, what: u16, at: u32) -> bool {
        if !self.r.until(20_000, |r| r.r16(2) & 0xFF == 0) {
            return false;
        }
        self.r.w32(4, at);
        self.r.w16(2, 0x100 | what);
        self.r.until(20_000, |r| r.r16(2) & 0xFF == 0)
    }

    fn setup(&mut self, what: u32, data: &[u8]) -> Option<()> {
        let b = self.tx.phys() as u32;
        self.tx.w32(4, NONE);
        self.tx.slice_mut(8, data.len()).copy_from_slice(data);
        self.tx.w32(0, 1 << 31 | what << 16);
        super::fence();
        self.order(0x10, b).then_some(())?;
        for _ in 0..200 {
            if self.tx.r32(0) & 0x8000 != 0 {
                return Some(());
            }
            delay_us(100);
        }
        None
    }

    fn wire(&self, v: u16) -> bool {
        self.r.w16(0x0E, v);
        delay_us(4);
        self.r.r16(0x0E) & 8 != 0
    }
    /// How many bits it takes to name a place in its notes: at the last one it answers.
    fn note_size(&self) -> u16 {
        self.wire(2);
        for b in [1, 1, 0] {
            self.bit(b);
        }
        let n = (1..=8).find(|_| !self.bit(0)).unwrap_or(6);
        for _ in 0..16 {
            self.bit(0);
        }
        self.wire(0);
        n
    }
    fn bit(&self, b: u16) -> bool {
        self.wire(2 | b << 2);
        self.wire(3 | b << 2);
        self.wire(2 | b << 2)
    }
    fn note(&self, at: u16, bits: u16) -> u16 {
        self.wire(2);
        for b in [1, 1, 0].into_iter().chain((0..bits).rev().map(|i| at >> i & 1)) {
            self.bit(b);
        }
        let v = (0..16).fold(0, |v, _| {
            self.wire(3);
            let b = self.wire(3);
            self.wire(2);
            v << 1 | b as u16
        });
        self.wire(0);
        delay_us(4);
        v
    }

    fn phy(&self, reg: u32) -> u16 {
        self.r.w32(0x10, 2 << 26 | 1 << 21 | reg << 16);
        self.r.until(1000, |r| r.r32(0x10) & 1 << 28 != 0);
        self.r.r32(0x10) as u16
    }

    fn offer(&self, i: usize, last: bool) {
        let d = i * BUF;
        self.rx.w32(d + 4, self.rx.phys() as u32 + ((i + 1) % N * BUF) as u32);
        self.rx.w32(d + 8, NONE);
        self.rx.w32(d + 12, ((BUF - HEAD) as u32) << 16);
        super::fence();
        self.rx.w32(d, if last { 1 << 31 } else { 0 });
    }
}

impl Card for E100 {
    fn name(&self) -> &'static str {
        "Intel PRO/100"
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn link(&mut self) -> bool {
        self.phy(1);
        let s = self.phy(1);
        // Without a part of its own to ask, it is taken for connected.
        matches!(s, 0 | 0xFFFF) || s & 4 != 0
    }

    fn send(&mut self, f: &[u8]) -> bool {
        let i = self.sent;
        let d = i * BUF;
        // Free: never used, or finished.
        if self.started && self.tx.r32(d) != 0 && self.tx.r32(d) & 0x8000 == 0 || self.r.r16(2) & 0xFF != 0 {
            return false;
        }
        if !self.started {
            for i in 0..N {
                self.tx.w32(i * BUF, 0);
            }
        }
        let n = f.len().max(60);
        let at = self.tx.phys() as u32 + d as u32;
        self.tx.slice_mut(d + 2 * HEAD, n).fill(0);
        self.tx.slice_mut(d + 2 * HEAD, f.len()).copy_from_slice(f);
        self.tx.w32(d + 4, self.tx.phys() as u32 + ((i + 1) % N * BUF) as u32);
        // A list of one piece, which is this.
        self.tx.w32(d + 8, at + HEAD as u32);
        self.tx.w32(d + 12, 1 << 24 | 0xE0 << 16);
        self.tx.w32(d + 16, at + 2 * HEAD as u32);
        self.tx.w32(d + 20, 1 << 16 | n as u32);
        super::fence();
        self.tx.w32(d, SUSPEND | 0xC << 16);
        super::fence();
        if self.started {
            // The one before does not stop there any more.
            let p = (i + N - 1) % N * BUF;
            let hi = self.tx.slice_mut(p + 2, 2);
            hi[1] &= !0x40;
            super::fence();
            self.r.w16(2, 0x120);
        } else {
            self.r.w32(4, self.tx.phys() as u32);
            self.r.w16(2, 0x110);
            self.started = true;
        }
        self.sent = (i + 1) % N;
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let d = self.at * BUF;
            let s = self.rx.r32(d);
            if s & 0x8000 == 0 {
                // It stops when it runs out of places: there are again.
                if self.r.r16(0) >> 2 & 0xF != 4 && self.r.r16(2) & 0xFF == 0 {
                    self.r.w32(4, self.rx.phys() as u32 + d as u32);
                    self.r.w16(2, 0x101);
                }
                return None;
            }
            super::fence();
            let n = self.rx.r32(d + 12) as usize & 0x3FFF;
            let good = s & 0x2000 != 0 && (14..=BUF - HEAD).contains(&n);
            let k = n.min(out.len());
            if good {
                out[..k].copy_from_slice(self.rx.slice(d + HEAD, k));
            }
            // This one is the last now; the one that was, no more.
            self.offer(self.at, true);
            let p = (self.at + N - 1) % N * BUF;
            self.rx.slice_mut(p + 3, 1)[0] &= !0x80;
            self.at = (self.at + 1) % N;
            if good {
                return Some(k);
            }
        }
    }
}
