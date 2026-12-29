//! The network card inside NVIDIA's nForce chipsets (2001 to 2010): boards for AMD, and the MacBooks
//! and laptops with GeForce 8200M/9400M/320M.

use super::{delay_us, Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

const N: usize = 128;
const BUF: usize = 2048;
const SIZE: u32 = 1600;

const MISC: u64 = 0x080;
const TX_CTRL: u64 = 0x084;
const FILTER: u64 = 0x08C;
const RX_CTRL: u64 = 0x094;
const SLOT: u64 = 0x09C;
const DEFER: u64 = 0x0A0;
const MAC: u64 = 0x0A8;
const PHY_KIND: u64 = 0x0C0;
const POLL: u64 = 0x10C;
const SPEED: u64 = 0x110;
const WATER: u64 = 0x13C;
const GO: u64 = 0x144;
const MII_STATUS: u64 = 0x180;
const MII_CTRL: u64 = 0x190;
const POWER: u64 = 0x26C;
const POWER_2: u64 = 0x600;

const REVERSED: u32 = 0x8000;
const BUSY: u32 = 0x8000;
const HALF: u32 = 2;

pub fn known(id: u16) -> bool {
    kind(id).is_some()
}

/// Which descriptors it uses, and how many packets it stands waiting to be sent.
fn kind(id: u16) -> Option<(u8, usize)> {
    Some(match id {
        0x01C3 | 0x0066 | 0x00D6 => (1, N - 1),
        0x0086 | 0x008C | 0x00E6 | 0x00DF => (2, N - 1),
        0x0056 | 0x0057 | 0x0037 | 0x0038 | 0x0372 | 0x0373 => (3, 15),
        0x0450..=0x0453 | 0x0760..=0x0763 | 0x0AB0..=0x0AB3 => (3, 15),
        0x0268 | 0x0269 | 0x03E5 | 0x03E6 | 0x03EE | 0x03EF => (3, N - 1),
        0x054C..=0x054F | 0x07DC..=0x07DF | 0x0D7D => (3, N - 1),
        _ => return None,
    })
}

pub struct Nforce {
    r: Regs,
    mac: [u8; 6],
    kind: u8,
    limit: usize,
    /// What always goes with an order: the descriptors it uses.
    go: u32,
    phy: u32,
    gigabit: bool,
    ring: DmaBuf,
    rx: DmaBuf,
    tx: DmaBuf,
    speed: u32,
    full: bool,
    sent: usize,
    done: usize,
    got: usize,
}

pub fn open(d: &PciDevice) -> Option<Nforce> {
    let (kind, limit) = kind(d.device_id)?;
    let r = Regs(pci::open(d, 0, 0x1000)?);
    let id = d.device_id;
    let (lo, hi) = (r.r32(MAC).to_le_bytes(), r.r32(MAC + 4).to_le_bytes());
    let straight = [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1]];
    // The older ones have it written backwards, until someone turns it.
    let early = kind < 3 || matches!(id, 0x0056 | 0x0057 | 0x0037 | 0x0038 | 0x0268 | 0x0269 | 0x0372 | 0x0373);
    let mac = if early && r.r32(POLL) & REVERSED == 0 {
        r.set(POLL, REVERSED);
        [hi[1], hi[0], lo[3], lo[2], lo[1], lo[0]]
    } else {
        straight
    };
    if !super::good(&mac) {
        return None;
    }
    r.w32(MAC, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
    r.w32(MAC + 4, u16::from_le_bytes([mac[4], mac[5]]) as u32);
    r.w32(0x200, 0);
    let power = kind == 3 && !matches!(id, 0x0056 | 0x0057 | 0x0037 | 0x0038);
    if power {
        let rev = unsafe { pci::read_config(d.bus, d.slot, d.func, 8) } as u8;
        let fix = matches!(id, 0x0268 | 0x0269) && rev >= 0xA3;
        r.w32(POWER_2, r.r32(POWER_2) & !0x0F15 | fix as u32);
    }
    let mut c = Nforce {
        r,
        mac,
        kind,
        limit,
        go: [0, 0, 0x2100, 0xC0_2200][kind as usize],
        phy: 0,
        gigabit: false,
        ring: super::dma(2 * N * 16)?,
        rx: super::dma(N * BUF)?,
        tx: super::dma(N * BUF)?,
        speed: 0x1_0000 | 1000,
        full: false,
        sent: 0,
        done: 0,
        got: 0,
    };
    r.w32(0x18C, 1 << 8 | 5);
    c.phy = (1..=32).map(|p| p & 31).find(|&p| c.mii(p, 2).is_some_and(|v| v != 0xFFFF && v != 0))?;
    c.start(power);
    Some(c)
}

impl Nforce {
    fn mii_do(&self, what: u32) -> bool {
        let r = self.r;
        r.w32(MII_STATUS, 7);
        if r.r32(MII_CTRL) & BUSY != 0 {
            r.w32(MII_CTRL, BUSY);
            delay_us(50);
        }
        r.w32(MII_CTRL, what);
        delay_us(10);
        r.until(10_000, |r| r.r32(MII_CTRL) & BUSY == 0)
    }
    fn mii(&self, phy: u32, n: u32) -> Option<u32> {
        (self.mii_do(phy << 5 | n) && self.r.r32(MII_STATUS) & 1 == 0).then(|| self.r.r32(0x194))
    }
    fn read(&self, n: u32) -> u32 {
        self.mii(self.phy, n).unwrap_or(0)
    }
    fn write(&self, n: u32, v: u32) {
        self.r.w32(0x194, v);
        self.mii_do(self.phy << 5 | n | 0x400);
    }

    fn start(&mut self, power: bool) {
        let r = self.r;
        // Offer every speed and agree again. The chip of the cable is not reset: what the
        // firmware corrected in it would be lost.
        let (a, b) = (self.read(2), self.read(3));
        if a == 0x0141 && b & 0x3F0 == 0x220 {
            self.write(0x1C, self.read(0x1C) & !0x300);
        }
        self.gigabit = self.read(1) & 0x100 != 0;
        self.write(4, self.read(4) & !0xC00 | 0x1E0 | 1);
        if self.gigabit {
            self.write(9, self.read(9) & !0x100 | 0x200);
        }
        self.write(0, self.read(0) & !(1 << 11 | 1 << 14 | 1 << 10) | 1 << 12 | 1 << 9);

        r.w32(4, 0);
        self.halt();
        if power {
            r.w32(GO, 4 | 0x10 | self.go);
            let keep = [MAC, MAC + 4, POLL].map(|o| (o, r.r32(o)));
            for v in [0xF3, 0] {
                r.w32(0x34, v);
                r.r32(0x34);
                delay_us(64);
            }
            for (o, v) in keep {
                r.w32(o, v);
            }
            r.w32(GO, 4 | self.go);
        }
        self.everyone();
        for o in [FILTER, TX_CTRL, RX_CTRL, 0x188, SPEED] {
            r.w32(o, 0);
        }
        r.w32(POLL, r.r32(POLL) & REVERSED);
        r.w32(GO, 4 | 0x10 | self.go);
        r.r32(GO);
        delay_us(4);
        r.w32(GO, 4 | self.go);
        r.w32(8, 0);
        for i in 0..N {
            self.offer(i);
        }
        let at = self.ring.phys();
        r.w32(0x104, at as u32);
        r.w32(0x100, at as u32 + (N * self.step()) as u32);
        if self.kind == 3 {
            r.w32(0x14C, 0);
            r.w32(0x148, 0);
        }
        r.w32(0x108, (N as u32 - 1) << 16 | (N as u32 - 1));
        r.w32(SPEED, self.speed);
        r.w32(WATER, self.water());
        r.w32(GO, self.go);
        r.w32(0x300, 0);
        r.r32(GO);
        r.w32(GO, 2 | self.go);
        r.until(50_000, |r| r.r32(0x130) >> 31 != 0);

        r.w32(0x184, 0);
        r.w32(0, 0x83FF);
        r.w32(MII_STATUS, 0xF);
        r.w32(MISC, 0x3B_0F3C | HALF);
        r.w32(0x088, r.r32(0x088));
        r.w32(FILTER, 0x7F_0000);
        r.w32(0x090, SIZE);
        r.w32(0x098, r.r32(0x098));
        let seed = self.mac[5] as u32;
        r.w32(SLOT, 0x7F00 | seed | if self.kind == 1 { 0 } else { 1 << 31 });
        r.w32(DEFER, 0x15_050F);
        r.w32(0x0A4, 0x16);
        r.w32(0x00C, 13);
        r.w32(8, 3);
        r.w32(0x188, self.phy << 24 | 0x4_0000 | 0x10_0000);
        r.w32(0x18C, 1 << 8 | 5);
        r.w32(0x184, 8);
        if r.r32(POWER) & 0x8000 == 0 {
            r.set(POWER, 0x8000);
        }
        r.r32(POWER);
        delay_us(10);
        r.set(POWER, 0x100);
        r.w32(MII_STATUS, 0xF);
        r.w32(0, 0x83FF);
        self.everyone();
        r.w32(FILTER, 0x7F_0000 | 0x20);
        self.run();
    }

    /// Every group: whoever listens will throw away the rest.
    fn everyone(&self) {
        for (o, v) in [(0xB0, 1), (0xB4, 0), (0xB8, 0), (0xBC, 0)] {
            self.r.w32(o, v);
        }
    }

    fn water(&self) -> u32 {
        match self.kind {
            1 => 0x020_0010,
            _ if self.speed & 0xFFF == 50 => 0xFE0_8000,
            _ => 0x1E0_8000,
        }
    }

    fn halt(&self) {
        let r = self.r;
        r.clear(TX_CTRL, 1);
        r.until(50_000, |r| r.r32(0x088) & 1 == 0);
        r.clear(RX_CTRL, 1);
        r.until(50_000, |r| r.r32(0x098) & 1 == 0);
        delay_us(100);
        r.w32(SPEED, 0);
        r.w32(POLL, r.r32(POLL) & REVERSED);
    }
    fn run(&self) {
        let r = self.r;
        r.w32(SPEED, self.speed);
        r.r32(SPEED);
        r.w32(RX_CTRL, r.r32(RX_CTRL) & !0x100_0000 | 1);
        r.w32(TX_CTRL, r.r32(TX_CTRL) & !0x100_0000 | 1);
        r.r32(TX_CTRL);
    }

    fn step(&self) -> usize {
        if self.kind == 3 { 16 } else { 8 }
    }
    /// Descriptor `i` of the ring that starts at `base`, for the memory at `at`.
    fn fill(&self, i: usize, at: u32, flags: u32) {
        let d = i * self.step();
        if self.kind == 3 {
            self.ring.w32(d, 0);
            self.ring.w32(d + 4, at);
            self.ring.w32(d + 8, 0);
        } else {
            self.ring.w32(d, at);
        }
        super::fence();
        self.ring.w32(d + self.step() - 4, flags);
    }
    fn flags(&self, i: usize) -> u32 {
        self.ring.r32((i + 1) * self.step() - 4)
    }
    fn offer(&self, i: usize) {
        self.fill(i, (self.rx.phys() + (i * BUF) as u64) as u32, 1 << 31 | SIZE);
    }
}

impl Card for Nforce {
    fn name(&self) -> &'static str {
        if self.gigabit { "NVIDIA nForce Gigabit" } else { "NVIDIA nForce" }
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&mut self) -> bool {
        self.read(1);
        let s = self.read(1);
        let up = s & 4 != 0 && s & 0x20 != 0;
        let (mut speed, mut full) = (1000, false);
        if up {
            let both = self.read(4) & self.read(5);
            if self.gigabit && self.read(9) & 0x200 != 0 && self.read(10) & 0x800 != 0 {
                (speed, full) = (50, true);
            } else if both & 0x180 != 0 {
                (speed, full) = (100, both & 0x100 != 0);
            } else {
                full = both & 0x40 != 0;
            }
        }
        let speed = 0x1_0000 | speed;
        if (speed, full) == (self.speed, self.full) {
            return up;
        }
        (self.speed, self.full) = (speed, full);
        let r = self.r;
        self.halt();
        let fast = speed & 0xFFF == 50;
        if self.gigabit {
            r.w32(SLOT, r.r32(SLOT) & !0x3_FF00 | if fast { 0x3_FF00 } else { 0x7F00 });
        }
        let kind = r.r32(PHY_KIND) & !0x103
            | if full { 0 } else { 0x100 }
            | match speed & 0xFFF {
                50 => 2,
                100 => 1,
                _ => 0,
            };
        r.w32(PHY_KIND, kind);
        r.w32(
            DEFER,
            match kind & 0x1000_0000 != 0 {
                true if fast => 0x14_050F,
                true => 0x16_070F,
                false => 0x15_050F,
            },
        );
        r.w32(WATER, self.water());
        r.w32(MISC, 0x3B_0F3C | if full { 0 } else { HALF });
        self.run();
        r.w32(GO, 1 | self.go);
        up
    }

    fn send(&mut self, f: &[u8]) -> bool {
        while self.done < self.sent && self.flags(N + self.done % N) >> 31 == 0 {
            self.done += 1;
        }
        if self.sent - self.done >= self.limit || f.is_empty() || f.len() > BUF {
            return false;
        }
        let i = self.sent % N;
        self.tx.slice_mut(i * BUF, f.len()).copy_from_slice(f);
        let last = if self.kind == 1 { 1 << 16 } else { 1 << 29 };
        self.fill(N + i, (self.tx.phys() + (i * BUF) as u64) as u32, 1 << 31 | last | (f.len() as u32 - 1));
        super::fence();
        self.sent += 1;
        self.r.w32(GO, 1 | self.go);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let i = self.got % N;
            let s = self.flags(i);
            if s >> 31 != 0 {
                return None;
            }
            super::fence();
            self.got += 1;
            let (valid, len) = if self.kind == 1 { (1 << 16, s & 0xFFFF) } else { (1 << 29, s & 0x3FFF) };
            let n = len as usize;
            let good = s & valid != 0 && s & 1 << 30 == 0 && (14..=BUF).contains(&n);
            let k = n.min(out.len());
            if good {
                out[..k].copy_from_slice(self.rx.slice(i * BUF, k));
            }
            self.offer(i);
            if good {
                return Some(k);
            }
        }
    }
}
