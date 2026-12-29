//! Wired cards of Atheros, later Qualcomm, also sold as "Killer": AR8131..AR8152 (Linux: atl1c) and
//! AR8161..AR8172, E2200, E2400 and E2500 (Linux: alx). Both generations take frames the same way:
//! a ring of free buffers, one of notes about what has arrived, and one of frames to send.

use super::{delay_us, wait_ms, Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

const N: usize = 256;
const BUF: usize = 2048;
const MASTER: u64 = 0x1400;
const PHY: u64 = 0x140C;
const BUSY: u64 = 0x1410;
const MDIO: u64 = 0x1414;
const MAC: u64 = 0x1480;
const PM: u64 = 0x12F8;
const TXQ: u64 = 0x1590;
const RXQ: u64 = 0x15A0;

pub struct Atheros {
    r: Regs,
    id: u16,
    rev: u8,
    /// The second generation.
    new: bool,
    /// A board whose cable is too close to the edge.
    weak: bool,
    mac: [u8; 6],
    /// The three rings, together: free buffers, notes and frames to send.
    rings: DmaBuf,
    rx: DmaBuf,
    tx: DmaBuf,
    at: usize,
    sent: usize,
    /// Megabits and whether both ways at once.
    speed: Option<(u16, bool)>,
}

const FREE: usize = 0;
const NOTES: usize = 8 * N;
const SEND: usize = NOTES + 16 * N;

pub fn name(id: u16) -> Option<&'static str> {
    Some(match id {
        0x1062 => "Atheros AR8132",
        0x1063 => "Atheros AR8131",
        0x2060 | 0x2062 => "Atheros AR8152",
        0x1073 | 0x1083 => "Atheros AR8151",
        0x1090 => "Atheros AR8162",
        0x1091 => "Atheros AR8161",
        0x10A0 => "Atheros AR8172",
        0x10A1 => "Atheros AR8171",
        0xE091 => "Killer E2200",
        0xE0A1 => "Killer E2400",
        0xE0B1 => "Killer E2500",
        _ => return None,
    })
}

pub fn open(d: &PciDevice) -> Option<Atheros> {
    let id = d.device_id;
    name(id)?;
    let r = Regs(pci::open(d, 0, 0x2000)?);
    let new = !matches!(id, 0x1062 | 0x1063 | 0x2060 | 0x2062 | 0x1073 | 0x1083);
    let (rev, board) = unsafe { (pci::read_config(d.bus, d.slot, d.func, 8) as u8, pci::read_config(d.bus, d.slot, d.func, 0x2C)) };
    super::read_requests(d, 2);
    let mut c = Atheros {
        r,
        id,
        rev,
        new,
        weak: id == 0x1091 && board == 0x0091_1969 && rev == 0,
        mac: [0; 6],
        rings: super::dma(SEND + 16 * N)?,
        rx: super::dma(N * BUF)?,
        tx: super::dma(N * BUF)?,
        at: 0,
        sent: 0,
        speed: None,
    };
    c.wake_up();
    c.reset()?;
    c.phy_reset();
    c.mac = c.address()?;
    c.configure();
    Some(c)
}

impl Atheros {
    fn age(&self) -> u8 {
        self.rev >> 3
    }
    /// The first ones of the second generation, with a reader of memory cards inside.
    fn reader(&self) -> bool {
        self.age() < 2 && self.rev & 1 != 0
    }
    fn fast(&self) -> bool {
        if self.new { self.id & 1 != 0 } else { matches!(self.id, 0x1063 | 0x1073 | 0x1083) }
    }

    // ---- the part that talks to the cable ----

    fn mdio(&self, v: u32) -> u16 {
        // With the slow clock: it answers even half asleep.
        self.r.w32(MDIO, v | 7 << 24 | 1 << 23 | 1 << 22);
        self.r.until(3000, |r| r.r32(MDIO) & 1 << 27 == 0);
        self.r.r32(MDIO) as u16
    }
    fn phy(&self, reg: u32) -> u16 {
        self.mdio(1 << 21 | reg << 16)
    }
    fn phy_set(&self, reg: u32, v: u16) {
        self.mdio(reg << 16 | v as u32);
    }
    fn dbg(&self, reg: u16) -> u16 {
        self.phy_set(0x1D, reg);
        self.phy(0x1E)
    }
    fn dbg_set(&self, reg: u16, v: u16) {
        self.phy_set(0x1D, reg);
        self.phy_set(0x1E, v);
    }
    fn ext(&self, dev: u32, reg: u32) -> u16 {
        self.r.w32(0x1448, dev << 16 | reg);
        self.mdio(1 << 30 | 1 << 21)
    }
    fn ext_set(&self, dev: u32, reg: u32, v: u16) {
        self.r.w32(0x1448, dev << 16 | reg);
        self.mdio(1 << 30 | v as u32);
    }

    fn phy_reset(&self) {
        let old = self.r.r32(PHY) & !(1 | 1 << 7 | 1 << 5 | 1 << 14 | 1 << 2 | 1 << 17 | 1 << 13);
        let v = old | 1 << 12 | 1 << 11 | 1 << 10;
        self.r.w32(PHY, v);
        delay_us(10);
        self.r.w32(PHY, v | 1);
        delay_us(800);
        if self.new {
            self.dbg_set(0x29, 0x129D);
            self.dbg_set(0x04, 0xBB8B);
            self.ext_set(3, 0x8062, 3);
        } else {
            let l2cb = matches!(self.id, 0x2060 | 0x2062);
            if self.id == 0x2060 {
                self.dbg_set(0x0A, self.dbg(0x0A) & !0x2000);
            }
            if l2cb {
                self.dbg_set(0x3E, self.dbg(0x3E) | 0x8000);
                self.dbg_set(0x3B, self.dbg(0x3B) & !8);
            }
            self.dbg_set(0x29, if matches!(self.id, 0x1073 | 0x1083) { 0x129D } else { 0x36DD });
            self.dbg_set(0x04, 0x88BB);
        }
        // No naps between frames: more than one switch does not wake up from them.
        if self.new || matches!(self.id, 0x1073 | 0x1083 | 0x2062) {
            self.r.clear(0x1440, 1);
            self.ext_set(7, 0x3C, 0);
        }
        if !self.new && matches!(self.id, 0x1073 | 0x1083 | 0x2062) {
            self.ext_set(3, 0x8003, 0x4D19);
        }
        self.dbg_set(0x12, 0x4C04);
        self.dbg_set(0x05, 0x2C46);
        self.dbg_set(0x36, if self.new { 0xE12C } else { 0xE12C | 0x80 });
        self.dbg_set(0x00, 0x02EF);
        if self.new {
            self.dbg_set(0x3D, self.dbg(0x3D) & !0x80);
            self.ext_set(7, 0x8027, 0x8A05);
            self.ext_set(7, 0x8023, 0);
        }
        if self.weak {
            self.ext_set(3, 0x8003, self.ext(3, 0x8003) | 0x8000);
            self.dbg_set(0x3D, self.dbg(0x3D) | 0x8000);
            self.ext_set(3, 0x8005, self.ext(3, 0x8005) | 0x4000);
        }
        // Agree with the other end on the best both can do.
        self.phy_set(0x1D, 0);
        self.phy_set(4, 0x0DE1);
        self.phy_set(9, if self.fast() { 0x0200 } else { 0 });
        self.phy_set(0, 0x9200);
    }

    fn cable(&self) -> Option<(u16, bool)> {
        self.phy(1);
        if self.phy(1) & 4 == 0 {
            return None;
        }
        let s = self.phy(0x11);
        let speed = [10, 100, 1000, 0][(s >> 14) as usize];
        (s & 0x800 != 0 && speed != 0).then_some((speed, s & 0x2000 != 0))
    }

    /// Long cables need another ear.
    fn listen_better(&self) {
        if !self.new || self.age() > 2 {
            return;
        }
        let afe = self.ext(7, 0x801A);
        let speed = self.speed.map_or(0, |s| s.0);
        let (len, gain) = (self.ext(3, 0x8006) & 0xFF, self.dbg(0x23) >> 8 & 0x3F);
        let long = match speed {
            1000 => len > 116 || len == 0 && gain > 40,
            100 => len > 152 || len == 0 && gain > 44,
            _ => false,
        };
        if speed != 0 {
            self.dbg_set(0x15, if long { 0x3210 } else { 0x3220 });
        }
        self.ext_set(7, 0x801A, if long { afe | 0x40 } else { afe & !0x40 });
        if self.age() == 2 && self.weak {
            match speed {
                100 => self.dbg_set(0x18, 0x05EA),
                1000 => self.dbg_set(0x1C, self.dbg(0x1C) & !(0x7F << 2) | 0x54 << 2),
                0 => {
                    self.dbg_set(0x18, 0x02EA);
                    self.dbg_set(0x1C, self.dbg(0x1C) & !(0x7F << 2) | 0x2E << 2);
                }
                _ => {}
            }
        }
    }

    // ---- the rest ----

    fn wake_up(&self) {
        let r = &self.r;
        r.w32(0x14A0, 0);
        if self.new {
            r.clear(0x1104, 1 << 11);
            r.clear(0x010C, 1 << 13 | 1 << 4);
            let m = r.r32(MASTER) & !(1 << 12) | 1 << 5;
            r.w32(MASTER, if self.reader() { m | 1 << 12 } else { m });
        } else {
            r.clear(0x12FC, 0x1000);
            r.clear(MASTER, 1 << 12);
            if matches!(self.id, 0x1062 | 0x1063) {
                r.set(0x1000, 4);
            } else {
                r.set(MASTER, 1 << 5);
            }
            if self.id == 0x2060 && self.rev == 0xC0 {
                r.set(0x1004, 3 << 18 | 3 << 16);
                r.set(0x68, 0x80);
            }
            if matches!(self.id, 0x2060 | 0x1073) {
                r.set(PM, 1 << 28);
                r.clear(0x1114, 1);
            }
        }
        self.stay_awake();
    }

    /// Without the naps of the bus: they save little, and many boards do them wrong.
    fn stay_awake(&self) {
        let mut v = self.r.r32(PM);
        if self.new {
            v = v & !(0xF << 24 | 0xF << 20 | 7 << 16) | 0xC << 24 | 0xF << 20 | 4 << 16 | 1 << 15 | 1 << 13 | 1 << 6;
            v &= !(1 << 31 | 1 << 30 | 1 << 29 | 1 << 19 | 1 << 12 | 1 << 11 | 1 << 7 | 1 << 5 | 1 << 4 | 1 << 3);
            if self.reader() {
                v |= 1 << 4 | 1 << 5;
            }
        } else {
            v &= !(1 << 3 | 1 << 12 | 1 << 30);
            if matches!(self.id, 0x1062 | 0x1063) {
                v = v & !(0xF << 16 | 1 << 13 | 1 << 6) | 1 << 4 | 1 << 5 | 1 << 7;
            } else {
                v = v & !(1 << 4 | 1 << 5 | 1 << 7 | 1 << 29 | 1 << 31) | 0xF << 20 | 1 << 15 | 1 << 6 | 1 << 13;
            }
        }
        self.r.w32(PM, v);
        delay_us(10);
    }

    fn reset(&mut self) -> Option<()> {
        let r = &self.r;
        r.w32(0x1604, 0);
        r.w32(0x1600, 1 << 31);
        r.clear(RXQ, 1 << 31);
        r.clear(TXQ, 1 << 5);
        delay_us(40);
        r.clear(MAC, 3);
        r.until(1000, |r| r.r32(BUSY) & 0xF == 0);
        if self.new {
            // It has gone back to nothing when this one has.
            r.w32(0x15E0, 1);
        }
        r.set(MASTER, 1 | 1 << 6);
        delay_us(10);
        let ok = r.until(20_000, |r| r.r32(MASTER) & 1 == 0 && r.r32(BUSY) & 0xF == 0 && (!self.new || r.r32(0x15E0) == 0));
        if !ok {
            return None;
        }
        delay_us(10);
        if self.new {
            if self.reader() {
                r.set(MASTER, 1 << 12);
            }
            // Its own clock.
            r.w32(0x19CC, r.r32(0x19CC) & !2 | 1);
            let mut v = r.r32(0x19C0) & !(1 << 3);
            if self.age() >= 2 {
                v |= 7 << 21;
                r.w32(0x19C0, v);
                r.w32(0x19C0, v | 1 << 3);
                r.clear(0x19C8, 1);
                r.set(0x19C8, 1);
            } else {
                v &= !(1 << 12);
                r.w32(0x19C0, v | 1 << 3);
            }
            delay_us(20);
            r.w32(0x19C0, v);
            delay_us(20);
            r.set(0x1424, 1 << 18 | 1 << 17);
        } else {
            match self.id {
                0x2060 => r.clear(0x1424, 1 << 18 | 1 << 17),
                0x2062 | 0x1083 => r.set(0x1424, 1 << 18 | 1 << 17),
                _ => {}
            }
        }
        r.w32(MAC, 1 << 30);
        self.speed = None;
        Some(())
    }

    fn address(&self) -> Option<[u8; 6]> {
        let r = &self.r;
        let read = || {
            let (a, b) = (r.r32(0x1488).to_be_bytes(), r.r32(0x148C).to_be_bytes());
            let m = [b[2], b[3], a[0], a[1], a[2], a[3]];
            super::good(&m).then_some(m)
        };
        if let Some(m) = read() {
            return Some(m);
        }
        // From its own notes.
        let old = matches!(self.id, 0x1062 | 0x1063);
        if old {
            r.set(0x12F0, 2);
            wait_ms(1);
        }
        r.set(0x218, 1 << 11);
        r.until(200_000, |r| r.r32(0x218) & 1 << 11 == 0);
        if old {
            r.clear(0x12F0, 2);
        }
        if let Some(m) = read() {
            return Some(m);
        }
        if self.new && r.r32(0x204) & (1 << 10 | 1 << 9) != 0 {
            r.set(0x204, 1);
            r.until(200_000, |r| r.r32(0x204) & 1 == 0);
        }
        read()
    }

    fn configure(&mut self) {
        let r = &self.r;
        for i in 0..N {
            self.rings.w64(FREE + 8 * i, self.rx.phys() + (i * BUF) as u64);
            self.rings.w32(NOTES + 16 * i + 12, 0);
        }
        self.rings.slice_mut(SEND, 16 * N).fill(0);
        (self.at, self.sent) = (0, 0);
        let at = self.rings.phys();
        let (m, lo) = (self.mac, |o: usize| (at + o as u64) as u32);
        r.w32(0x1488, u32::from_be_bytes([m[2], m[3], m[4], m[5]]));
        r.w32(0x148C, u32::from_be_bytes([0, 0, m[0], m[1]]));
        r.w32(0x1814, if self.new { 0x3F } else { 0 });
        if self.new && self.age() >= 2 {
            r.w32(0x1474, 0x400);
        }
        // The rings. Their high half is shared.
        r.w32(0x1580, lo(SEND));
        r.w32(0x157C, lo(SEND));
        r.w32(0x1544, (at >> 32) as u32);
        r.w32(0x1584, N as u32);
        r.w32(0x1550, lo(FREE));
        r.w32(0x1568, lo(NOTES));
        r.w32(0x1540, (at >> 32) as u32);
        r.w32(0x1578, N as u32);
        r.w32(0x1560, N as u32);
        r.w32(0x1564, 1544);
        if self.id == 0x2060 {
            for (o, v) in [(0x1524, 0x02A0), (0x152C, 0x0100), (0x1520, 0x029F_0000), (0x1500, 0x02BF_02A0), (0x1528, 0x03BF_02C0), (0x1518, 0x03DF_03C0), (0x1598, 0), (0x15AC, 0)] {
                r.w32(o, v);
            }
        }
        r.w32(0x1534, 1);
        r.set(MASTER, 1 << 7);
        r.w32(0x15C4, 200_000);
        r.w32(0x149C, 1522);
        r.w32(0x1490, 0);
        r.w32(0x1494, 0);
        if self.new {
            r.w32(0x1594, 1522u32.div_ceil(8) | 1 << 11);
            r.w32(TXQ, 5 | 1 << 6 | 1 << 7 | 1 << 4 | 0x200 << 16);
            r.w32(0x193C, 5 | 5 << 4 | 5 << 8 | 1 << 31);
            let room = (r.r32(0x1524) & 0xFFF) << 3;
            let low = room.saturating_sub(if room > 8192 { 3212 } else { 1536 }) >> 3;
            r.w32(0x15A8, (1536 >> 3) << 16 | low);
            r.w32(RXQ, 8 << 20 | 0x100 << 8 | 0x3C | 1 << 7 | if self.fast() { 3 } else { 0 });
            let ways = if self.age() >= 2 { 4 } else { 2 };
            r.w32(0x15C0, 4 | 1 << 10 | 2 << 4 | 4 << 16 | 15 << 11 | (ways - 1) << 26);
            r.w32(0x1938, 3 << 29 | 4 | 4 << 8 | 4 << 16 | 4 << 24);
        } else {
            r.w32(0x1594, 7 * 1024 >> 3);
            let burst = if matches!(self.id, 0x2060 | 0x2062) { 0x40 } else { 0x200 };
            r.w32(TXQ, 5 | 1 << 6 | 1 << 7 | 1 << 4 | burst << 16);
            r.w32(RXQ, 8 << 20 | if self.id != 0x1083 && self.id & 1 != 0 { 3 } else { 0 });
            r.w32(0x15C0, 4 | 1 << 10 | 2 << 4 | 4 << 16 | 15 << 11);
        }
        self.give(N - 1);
    }

    /// The buffers before `i` are free.
    fn give(&self, i: usize) {
        super::fence();
        if self.new { self.r.w16(0x15E0, i as u16) } else { self.r.w32(0x15E0, i as u32) }
    }
}

impl Card for Atheros {
    fn name(&self) -> &'static str {
        name(self.id).unwrap()
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&mut self) -> bool {
        let now = self.cable();
        if now != self.speed {
            if self.speed.is_some() && self.reset().is_some() {
                self.configure();
            }
            self.speed = now;
            self.listen_better();
            self.stay_awake();
            if let Some((speed, both)) = now {
                let r = &self.r;
                r.set(RXQ, 1 << 31);
                r.set(TXQ, 1 << 5);
                // Broadcast and groups in; it fills and signs what goes out.
                let v = 1 << 30 | 1 << 29 | 1 << 26 | 1 << 25 | 7 << 10 | 1 << 7 | 1 << 6 | 3 << 2 | 3;
                let fast = if speed == 1000 { 2 } else { 1 };
                r.w32(MAC, v | fast << 20 | if both { 1 << 5 } else { 0 } | if self.new { 0 } else { 1 << 28 });
            }
        }
        self.speed.is_some()
    }

    fn send(&mut self, f: &[u8]) -> bool {
        let next = (self.sent + 1) % N;
        if self.speed.is_none() || self.r.r16(0x15F6) as usize == next {
            return false;
        }
        let at = self.sent * BUF;
        self.tx.slice_mut(at, f.len()).copy_from_slice(f);
        let d = SEND + 16 * self.sent;
        self.rings.w32(d, f.len() as u32);
        self.rings.w64(d + 8, self.tx.phys() + at as u64);
        self.rings.w32(d + 4, 1 << 31);
        super::fence();
        self.sent = next;
        self.r.w16(0x15F2, next as u16);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let d = NOTES + 16 * self.at;
            let note = self.rings.r32(d + 12);
            if note & 1 << 31 == 0 {
                return None;
            }
            super::fence();
            let i = (self.rings.r32(d) >> 20) as usize & 0xFFF;
            let n = (note as usize & 0x3FFF).saturating_sub(4);
            let good = i < N && note & (1 << 20 | 1 << 30) == 0 && (14..=1540).contains(&n);
            let k = n.min(out.len());
            if good {
                out[..k].copy_from_slice(self.rx.slice(i * BUF, k));
            }
            self.rings.w32(d + 12, 0);
            self.give(self.at);
            self.at = (self.at + 1) % N;
            if good {
                return Some(k);
            }
        }
    }
}
