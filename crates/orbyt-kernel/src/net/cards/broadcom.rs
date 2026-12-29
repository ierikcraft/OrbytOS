//! Broadcom NetXtreme and NetLink with PCI Express (Linux: tg3): Dell, HP and Lenovo of the last
//! twenty years, and many small servers.

use super::{capability, delay_us, wait_ms, Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

/// The rings have a fixed size; only some of the places for arriving frames are used.
const RING: usize = 512;
const N: usize = 256;
const BUF: usize = 2048;
/// In the shared memory: its notes, frames to send, free buffers, and frames arrived.
const TX: usize = 4096;
const FREE: usize = TX + 16 * RING;
const GOT: usize = FREE + 32 * RING;

const MAC_MODE: u64 = 0x400;
const MI_COM: u64 = 0x44C;
const GRC_MODE: u64 = 0x6800;
const GRC_MISC: u64 = 0x6804;

pub struct Broadcom {
    r: Regs,
    id: u16,
    chip: u32,
    phy: u32,
    mac: [u8; 6],
    m: DmaBuf,
    rx: DmaBuf,
    tx: DmaBuf,
    /// Where this one takes the calls.
    bells: u64,
    sent: usize,
    given: usize,
    got: usize,
    speed: Option<(u16, bool)>,
}

pub fn name(id: u16) -> Option<&'static str> {
    Some(match id {
        0x1600 | 0x1601 => "Broadcom BCM5752",
        0x1659 | 0x165A | 0x165B => "Broadcom BCM5721/5722/5723",
        0x1676 | 0x1677 | 0x167D | 0x167E | 0x16DD | 0x169D => "Broadcom BCM5750/5751",
        0x16F7 | 0x16FD | 0x16FE => "Broadcom BCM5753",
        0x167A | 0x1672 | 0x167B | 0x1673 | 0x1674 => "Broadcom BCM5754/5755",
        0x169A | 0x169B | 0x1693 | 0x167F => "Broadcom BCM5786/5787",
        0x1698 | 0x1684 | 0x1680 | 0x1681 | 0x1688 | 0x1689 => "Broadcom BCM5761/5764/5784",
        0x1712 | 0x1713 => "Broadcom BCM5906",
        0x1690 | 0x1691 | 0x1692 | 0x1694 => "Broadcom BCM57780",
        0x1655 | 0x1656 | 0x1657 | 0x165F | 0x1665 => "Broadcom BCM5717/5720",
        0x16B0 | 0x16B1 | 0x16B2 | 0x16B3 | 0x16B4 | 0x16B5 | 0x16B6 | 0x16B7 | 0x1682 | 0x1686 => "Broadcom BCM57765/57785",
        0x1687 | 0x1643 | 0x16F3 | 0x1642 | 0x1683 | 0x1641 => "Broadcom BCM5762/57767",
        _ => return None,
    })
}

pub fn open(d: &PciDevice) -> Option<Broadcom> {
    name(d.device_id)?;
    let r = Regs(pci::open(d, 0, 0x1_0000)?);
    let read = |o| unsafe { pci::read_config(d.bus, d.slot, d.func, o) };
    let write = |o, v| unsafe { pci::write_config(d.bus, d.slot, d.func, o, v) };
    // Its registers in the order of this processor, and its own memory within reach.
    let host = 0x9A;
    write(0x68, host);
    let mut id = read(0x68) >> 16;
    if id >> 12 == 0xF {
        id = read(match d.device_id {
            0x1655 | 0x1665 | 0x1656 | 0x1657 | 0x165F | 0x1683 | 0x1642 | 0x1687 | 0x1643 | 0x16F3 | 0x1641 => 0xF4,
            0x1682 | 0x1686 | 0x16B0..=0x16B7 => 0xFC,
            _ => 0xBC,
        });
        if id == 0x0571_7200 {
            id = 0x0572_0000;
        }
    }
    let chip = id >> 12;
    let new = matches!(chip, 0x5717 | 0x5719 | 0x5720);
    let mut c = Broadcom {
        r,
        id: d.device_id,
        chip,
        phy: if new { d.func as u32 + 1 } else { 1 },
        mac: [0; 6],
        m: super::dma(GOT + 32 * RING)?,
        rx: super::dma(N * BUF)?,
        tx: super::dma(RING * BUF)?,
        bells: if chip == 0xC { 0x5600 } else { 0 },
        sent: 0,
        given: 0,
        got: 0,
        speed: None,
    };

    // ---- from the beginning ----
    let command = read(4) & 0xFFFF | 6;
    c.bell(0x204, 1);
    // Alone with its notes.
    r.w32(0x7020, 2);
    r.until(20_000, |r| r.r32(0x7020) & 0x200 != 0);
    c.set(0xB50, 0x4B65_7654);
    if chip == 6 || c.recent() {
        r.w32(0x6894, 0);
    }
    if chip == 0x57780 {
        r.w32(0x7D54, r.r32(0x7D54) & !8 | 0x80);
    }
    if !c.newest() && r.r32(0x7E2C) == 0x60 {
        r.w32(0x7E2C, 0x20);
    }
    r.w32(GRC_MISC, 1 << 29);
    if chip == 0xC {
        r.set(0x5100, 0x0800_0000);
        r.clear(0x6890, 0x0040_0000);
    }
    let keep = if c.has_cpmu() { 0 } else { 0x0400_0000 };
    r.w32(GRC_MISC, 1 << 29 | keep | 1);
    delay_us(240);
    read(4);
    wait_ms(1);
    if let Some(e) = capability(d, 0x10) {
        // The order of the bus, kept, and small pieces for those that need it.
        let v = read(e + 8);
        let size = if c.has_cpmu() { 0 } else { 0xE0 };
        write(e + 8, v & 0xFFFF & !(1 << 4 | 1 << 11 | size) | 0xF << 16);
    }
    write(0x68, host);
    write(0x70, 0x60 | if c.shares() { 7 << 16 } else { 0 });
    write(4, command);
    r.w32(0x4000, 2);
    // Its own program is ready when it answers the word left there.
    if chip == 0xC {
        r.until(20_000, |r| r.r32(0x5100) & 0x0400_0000 != 0);
    } else {
        for _ in 0..500 {
            if c.get(0xB50) == !0x4B65_7654 {
                break;
            }
            wait_ms(1);
        }
    }
    let swap = 0x34 | if matches!(chip, 0x5720 | 0x5762) { r.r32(GRC_MODE) & 0x4_80C0 } else { 0 };
    r.w32(GRC_MODE, swap);
    r.w32(MAC_MODE, 0);
    r.r32(MAC_MODE);
    delay_us(40);
    r.w32(0x454, 0xC_0000);
    delay_us(80);
    if !c.newest() {
        r.set(0x7C00, 1 << 25);
    }
    c.mac = c.address(d.func)?;
    c.start(swap)?;

    // ---- the cable ----
    c.phy_set(0, 0x8000);
    for _ in 0..500 {
        delay_us(10);
        if c.phy_get(0) & 0x8000 == 0 {
            break;
        }
    }
    delay_us(40);
    let slow = chip == 0xC || matches!(d.device_id, 0x1694 | 0x16B2 | 0x16B6 | 0x167F | 0x16FE | 0x167E);
    c.phy_set(4, 0x0DE1);
    if !slow {
        c.phy_set(9, 0x0300);
    }
    c.phy_set(0, 0x1200);
    Some(c)
}

impl Broadcom {
    /// From 5755 on.
    fn recent(&self) -> bool {
        matches!(self.chip, 0xA | 0xB | 0x5784 | 0x5761 | 0x57780) || self.newest()
    }
    fn newest(&self) -> bool {
        matches!(self.chip, 0x5717 | 0x5719 | 0x5720 | 0x57785 | 0x57766 | 0x5762)
    }
    fn has_cpmu(&self) -> bool {
        self.chip > 0xF
    }
    /// It has a second program for the remote management of the PC.
    fn shares(&self) -> bool {
        matches!(self.chip, 0x5761 | 0x5717 | 0x5719 | 0x5720 | 0x5762)
    }

    /// Its own memory, through a window.
    fn get(&self, at: u32) -> u32 {
        self.r.w32(0x7C, at);
        let v = self.r.r32(0x84);
        self.r.w32(0x7C, 0);
        v
    }
    fn set(&self, at: u32, v: u32) {
        if self.chip == 0xC && (0x300..0x4000).contains(&at) {
            return;
        }
        self.r.w32(0x7C, at);
        self.r.w32(0x84, v);
        self.r.w32(0x7C, 0);
        self.r.r32(0x7C);
    }
    fn bell(&self, at: u64, v: u32) {
        self.r.w32(self.bells + at, v);
        self.r.r32(self.bells + at);
    }

    fn phy_do(&self, v: u32) -> u16 {
        self.r.w32(MI_COM, v | self.phy << 21 | 1 << 29);
        self.r.until(5000, |r| r.r32(MI_COM) & 1 << 29 == 0);
        delay_us(5);
        self.r.r32(MI_COM) as u16
    }
    fn phy_get(&self, reg: u32) -> u16 {
        self.phy_do(1 << 27 | reg << 16)
    }
    fn phy_set(&self, reg: u32, v: u16) {
        self.phy_do(1 << 26 | reg << 16 | v as u32);
    }

    fn address(&self, func: u8) -> Option<[u8; 6]> {
        let join = |hi: u32, lo: u32| {
            let (h, l) = (hi.to_be_bytes(), lo.to_be_bytes());
            let m = [h[2], h[3], l[0], l[1], l[2], l[3]];
            super::good(&m).then_some(m)
        };
        // Its program leaves it here, with a mark; else, in its notes.
        let hi = self.get(0xC14);
        if hi >> 16 == 0x484B {
            if let Some(m) = join(hi, self.get(0xC18)) {
                return Some(m);
            }
        }
        let at = match self.chip {
            0x5717 | 0x5719 | 0x5720 => (if func & 1 != 0 { 0xCC } else { 0x7C }) + (if func > 1 { 0x18C } else { 0 }),
            0xC => 0x10,
            _ => 0x7C,
        };
        if let (Some(hi), Some(lo)) = (self.note(at), self.note(at + 4)) {
            if let Some(m) = join(hi, lo) {
                return Some(m);
            }
        }
        join(self.r.r32(0x410), self.r.r32(0x414))
    }

    fn note(&self, at: u32) -> Option<u32> {
        let r = &self.r;
        r.w32(0x7020, 2);
        if !r.until(100_000, |r| r.r32(0x7020) & 0x200 != 0) {
            r.w32(0x7020, 0x20);
            return None;
        }
        let old = r.r32(0x7024);
        r.w32(0x7024, old | 1);
        r.w32(0x700C, at);
        r.w32(0x7000, 0x10 | 0x80 | 0x100 | 8);
        let ok = r.until(100_000, |r| r.r32(0x7000) & 8 != 0);
        let v = r.r32(0x7010);
        r.w32(0x7024, old);
        r.w32(0x7020, 0x20);
        ok.then_some(v)
    }

    /// A ring, described in its memory.
    fn ring(&self, at: u32, where_: u64, flags: u32) {
        self.set(at, (where_ >> 32) as u32);
        self.set(at + 4, where_ as u32);
        self.set(at + 8, flags);
    }

    fn start(&mut self, swap: u32) -> Option<()> {
        let r = self.r;
        let chip = self.chip;
        let on = |o: u64, v: u32| {
            r.w32(o, v);
            r.r32(o);
            delay_us(40);
        };
        if chip == 0x57780 {
            r.w32(0x7D28, r.r32(0x7D28) & !0xFF00 | 0x0100_0000 | 0xFF00);
            r.w32(0x7E70, r.r32(0x7E70) & !0x1F | 0xC);
            r.w32(0x110, !0);
            r.w32(0x7D54, r.r32(0x7D54) & !8 | 0x80);
        }
        if self.newest() {
            let v = r.r32(0x6C) & !1;
            r.w32(0x6C, v | 1 | if matches!(chip, 0x5719 | 0x5720) { 0x80 } else { 0 });
        } else if !matches!(chip, 0x5784 | 0x5761) {
            r.w32(0x6C, 0x7600_0000 | 0x0018_0000);
        }
        r.w32(GRC_MODE, swap | 0x2_0000 | 0x10_0000 | 0x0400_0000 | 0x1_0000);
        r.w32(GRC_MISC, r.r32(GRC_MISC) & !0xFF | 65 << 1);
        // Its memory: from what room left it stops taking frames in.
        let (low, high) = if self.newest() { (0x2A, 0xA0) } else if chip == 0xC { (4, 0x10) } else { (0x10, 0x60) };
        r.w32(0x4410, 0);
        r.w32(0x4414, low);
        r.w32(0x4418, high);
        r.w32(0x4434, 5);
        r.w32(0x4438, 10);
        r.w32(0x4400, 6 | if chip == 0x5719 { 1 << 31 } else { 0 } | if matches!(chip, 0x5717 | 0x5762) { 0x10 } else { 0 });
        if !r.until(20_000, |r| r.r32(0x4400) & 2 != 0) {
            return None;
        }
        // Where the free buffers are.
        let at = self.m.phys();
        r.w32(0x2C18, 16);
        if self.newest() {
            r.w32(0x2D00, 128);
        }
        r.w32(0x2450, ((at + FREE as u64) >> 32) as u32);
        r.w32(0x2454, (at + FREE as u64) as u32);
        if !matches!(chip, 0x5717 | 0x5719 | 0x5720) {
            r.w32(0x245C, 0x6000);
        }
        r.w32(0x2458, if self.newest() { (RING as u32) << 16 | 1536 << 2 } else { 1536 << 16 });
        for i in 0..N {
            self.offer(i);
        }
        self.bell(0x26C, self.given as u32);

        // One ring to send, and one of what has arrived.
        let (sends, gots) = match chip {
            0x5717 | 0x5719 | 0x5720 => (4, 17),
            0x57785 | 0x57766 | 0x5762 => (2, 4),
            0xA => (1, 4),
            _ => (1, 1),
        };
        for i in 1..sends {
            self.set(0x100 + 16 * i + 8, 2);
        }
        for i in 1..gots {
            self.set(0x200 + 16 * i + 8, 2);
        }
        self.bell(0x204, 1);
        self.bell(0x304, 0);
        self.bell(0x284, 0);
        r.w32(0x3C38, (at >> 32) as u32);
        r.w32(0x3C3C, at as u32);
        self.ring(0x100, at + TX as u64, (RING as u32) << 16);
        self.ring(0x200, at + GOT as u64, (RING as u32) << 16);

        let m = self.mac;
        for i in 0..4 {
            r.w32(0x410 + 8 * i, u32::from_be_bytes([0, 0, m[0], m[1]]));
            r.w32(0x414 + 8 * i, u32::from_be_bytes([m[2], m[3], m[4], m[5]]));
        }
        r.w32(0x438, m.iter().map(|&b| b as u32).sum::<u32>() & 0x3FF);
        r.w32(0x43C, 1522);
        let kept = if matches!(chip, 0x5720 | 0x5762) { r.r32(0x464) & 0xFFFF_0000 } else { 0 };
        r.w32(0x464, kept | 2 << 12 | 6 << 8 | 32);
        r.w32(0x500, 8);
        r.w32(0x2010, 0x181);

        let mut read = 0x3FE | 0x3_0000;
        if chip == 0x5717 {
            read |= 1 << 24;
        }
        if matches!(chip, 0x5784 | 0x57780) {
            read |= 0x3800;
        }
        if matches!(chip, 0x5720 | 0x5762) {
            read |= r.r32(0x4800) & 1 << 29;
        }
        if matches!(chip, 0x5761 | 0x5784 | 0x57780) || self.newest() {
            let o = if chip == 0x5762 { 0x4890 } else { 0x4900 };
            let mut v = r.r32(o);
            if chip == 0x5762 {
                v = v & !(0xFFE0_0000 | 0xFF0 | 0xF_F000) | 0x2800_0000 | 0xC00 | 0xC_0000;
            }
            r.w32(o, v | 4);
        }
        if matches!(chip, 0x5719 | 0x5720 | 0x5762) {
            r.set(if chip == 0x5762 { 0x48A0 } else { 0x4910 }, 0x3_0000 | 0xC_0000);
        }
        r.clear(0x2018, 0x4_0000);
        r.w32(0x2014, 1);
        r.w32(0xC0C, 0xFF_FFFF);
        r.w32(0xC08, 3);

        // It writes its notes at once: nobody waits for its calls.
        r.w32(0x3C00, 0);
        r.until(20_000, |r| r.r32(0x3C00) & 2 == 0);
        for (o, v) in [(0x3C08, 20), (0x3C0C, 72), (0x3C10, 1), (0x3C14, 1), (0x3C20, 1), (0x3C24, 1)] {
            r.w32(o, v);
        }
        r.w32(0x3C00, 2);
        r.w32(0x3000, 6);
        r.w32(0x2000, 2);
        let shared = if self.shares() { 0x1800_0000 } else { 0 };
        on(MAC_MODE, 0x00E0_4800 | 0x9000 | shared | 8);
        r.set(0x6808, 0x0100_0008);
        delay_us(100);
        on(0x4C00, 0x3FE | if self.recent() { 1 << 29 } else { 0 });
        on(0x4800, read);
        r.w32(0x2800, 6);
        r.w32(0x1000, if chip == 0x5761 { 0x12 } else { 2 });
        r.w32(0x1C00, 6);
        r.w32(0x2C00, 6);
        r.w32(0x2400, 0x12);
        r.w32(0xC00, 2);
        r.w32(0x1800, 6);
        r.w32(0x1400, 6);
        let mut tx = 2 | if self.recent() || chip == 0xC { 0x100 } else { 0 };
        if matches!(chip, 0x5720 | 0x5762) {
            tx |= r.r32(0x45C) & 0x00C0_0000;
        }
        on(0x45C, tx);
        // Every group comes in.
        for o in [0x470, 0x474, 0x478, 0x47C] {
            r.w32(o, !0);
        }
        on(0x468, 2 | if chip == 0x5762 { 1 << 25 } else { 0 });
        r.w32(0x450, 1);
        r.w32(0x504, if matches!(chip, 0x57785 | 0x57766) { 1 } else { 2 });
        r.w32(0x480, 0x4200_0000);
        r.w32(0x484, 0x7FFF_FFFF);
        r.w32(0x488, 0x0600_0004);
        r.w32(0x48C, 0x7FFF_FFFF);
        for i in 4..8 {
            r.w32(0x480 + 8 * i, 0);
            r.w32(0x484 + 8 * i, 0);
        }
        Some(())
    }

    /// The buffer `i` can be used again.
    fn offer(&mut self, i: usize) {
        let d = FREE + 32 * self.given;
        let at = self.rx.phys() + (i * BUF) as u64;
        self.m.w32(d, (at >> 32) as u32);
        self.m.w32(d + 4, at as u32);
        self.m.w32(d + 8, (self.given as u32) << 16 | 1536);
        self.m.w32(d + 12, 4);
        self.m.w32(d + 28, 1 << 16 | i as u32);
        super::fence();
        self.given = (self.given + 1) % RING;
    }

    /// What it has sent and received up to now.
    fn notes(&self) -> (usize, usize) {
        let v = self.m.r32(16);
        super::fence();
        (v as usize >> 16, v as usize & 0xFFFF)
    }
}

impl Card for Broadcom {
    fn name(&self) -> &'static str {
        name(self.id).unwrap()
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&mut self) -> bool {
        self.phy_get(1);
        let now = if self.phy_get(1) & 4 == 0 {
            None
        } else {
            let s = self.phy_get(0x19);
            Some(match s >> 8 & 7 {
                1 => (10, false),
                2 => (10, true),
                3 => (100, false),
                5 => (100, true),
                6 => (1000, false),
                7 => (1000, true),
                // The ones up to 100 say it another way.
                _ => (if s & 8 != 0 { 100 } else { 10 }, s & 1 != 0),
            })
        };
        if now != self.speed {
            self.speed = now;
            if let Some((speed, both)) = now {
                let v = self.r.r32(MAC_MODE) & !0xE;
                self.r.w32(MAC_MODE, v | if speed == 1000 { 8 } else { 4 } | if both { 0 } else { 2 });
                self.r.r32(MAC_MODE);
                delay_us(40);
                self.r.w32(0x450, if speed == 10 { 3 } else { 1 });
                let slot = if speed == 1000 && !both { 0xFF } else { 32 };
                self.r.w32(0x464, self.r.r32(0x464) & !0xFF | slot);
            }
        }
        self.speed.is_some()
    }

    fn send(&mut self, f: &[u8]) -> bool {
        let next = (self.sent + 1) % RING;
        if self.speed.is_none() || self.notes().0 == next {
            return false;
        }
        let i = self.sent;
        // Some do not cope with less than a whole frame.
        let n = f.len().max(60);
        let b = self.tx.slice_mut(i * BUF, n);
        b.fill(0);
        b[..f.len()].copy_from_slice(f);
        let at = self.tx.phys() + (i * BUF) as u64;
        let d = TX + 16 * i;
        self.m.w32(d, (at >> 32) as u32);
        self.m.w32(d + 4, at as u32);
        self.m.w32(d + 8, (n as u32) << 16 | 4);
        self.m.w32(d + 12, 0);
        super::fence();
        self.sent = next;
        self.bell(0x304, next as u32);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            if self.notes().1 % RING == self.got {
                return None;
            }
            let d = GOT + 32 * self.got;
            let n = (self.m.r32(d + 8) as usize & 0xFFFF).saturating_sub(4);
            let good = self.m.r32(d + 12) & 0x400 == 0 && (14..=1532).contains(&n);
            let i = self.m.r32(d + 28) as usize & 0xFFFF;
            let k = n.min(out.len());
            let good = good && i < N;
            if good {
                out[..k].copy_from_slice(self.rx.slice(i * BUF, k));
            }
            self.got = (self.got + 1) % RING;
            self.bell(0x284, self.got as u32);
            if i < N {
                self.offer(i);
                self.bell(0x26C, self.given as u32);
            }
            if good {
                return Some(k);
            }
        }
    }
}
