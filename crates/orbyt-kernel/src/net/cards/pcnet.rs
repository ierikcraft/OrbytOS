//! AMD PCnet (Linux: pcnet32): PCs and servers of the nineties, and the card VirtualBox and VMware
//! give to an unknown system.

use super::Card;
use crate::io::{inb, inl, inw, outl};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

const N: usize = 64;
const BUF: usize = 2048;
const OWN: u32 = 1 << 31;

pub struct Pcnet {
    io: u16,
    mac: [u8; 6],
    /// How to start, and the rings: arriving and leaving.
    rings: DmaBuf,
    rx: DmaBuf,
    tx: DmaBuf,
    at: usize,
    sent: usize,
    /// It has a cable part that can be asked.
    asks: bool,
}

const RX: usize = 64;
const TX: usize = RX + 16 * N;

pub fn open(d: &PciDevice) -> Option<Pcnet> {
    pci::power_d0(d);
    let bar = unsafe { pci::read_config(d.bus, d.slot, d.func, 0x10) };
    if bar & 1 == 0 {
        return None;
    }
    unsafe { pci::write_config(d.bus, d.slot, d.func, 4, pci::read_config(d.bus, d.slot, d.func, 4) & 0xFFFF | 5) };
    let io = (bar & 0xFFFC) as u16;
    let mut c = Pcnet {
        io,
        mac: [0; 6],
        rings: super::dma(TX + 16 * N)?,
        rx: super::dma(N * BUF)?,
        tx: super::dma(N * BUF)?,
        at: 0,
        sent: 0,
        asks: false,
    };
    unsafe {
        // Reading here restarts it, whichever way it was being talked to.
        inl(io + 0x18);
        inw(io + 0x14);
        super::wait_ms(1);
        for (i, m) in c.mac.iter_mut().enumerate() {
            *m = inb(io + i as u16);
        }
        // By 32 bits from now on.
        outl(io + 0x10, 0);
    }
    if !super::good(&c.mac) {
        return None;
    }
    // 32-bit rings, and the connector it finds by itself.
    c.bcr_set(20, 0x102);
    c.bcr_set(2, c.bcr(2) | 2);
    let version = c.csr(88) | c.csr(89) << 16;
    c.asks = matches!(version >> 12 & 0xFFFF, 0x2623 | 0x2624 | 0x2625 | 0x2626 | 0x2627 | 0x2628);
    let mode = 0u32;
    let log = N.trailing_zeros();
    let r = &c.rings;
    r.w32(0, mode | log << 20 | log << 28);
    r.w32(4, u32::from_le_bytes([c.mac[0], c.mac[1], c.mac[2], c.mac[3]]));
    r.w32(8, u16::from_le_bytes([c.mac[4], c.mac[5]]) as u32);
    r.w32(12, !0);
    r.w32(16, !0);
    let at = r.phys() as u32;
    r.w32(20, at + RX as u32);
    r.w32(24, at + TX as u32);
    for i in 0..N {
        c.offer(i);
        c.rings.w32(TX + 16 * i + 4, 0);
    }
    super::fence();
    // Nobody waits for its calls; short frames, filled by it.
    c.csr_set(3, 0x5F00);
    c.csr_set(4, 0x0915);
    c.csr_set(1, at & 0xFFFF);
    c.csr_set(2, at >> 16);
    c.csr_set(0, 1);
    for _ in 0..100 {
        if c.csr(0) & 0x100 != 0 {
            c.csr_set(0, 0x102);
            return Some(c);
        }
        super::delay_us(100);
    }
    None
}

impl Pcnet {
    fn csr(&self, n: u32) -> u32 {
        unsafe {
            outl(self.io + 0x14, n);
            inl(self.io + 0x10) & 0xFFFF
        }
    }
    fn csr_set(&self, n: u32, v: u32) {
        unsafe {
            outl(self.io + 0x14, n);
            outl(self.io + 0x10, v);
        }
    }
    fn bcr(&self, n: u32) -> u32 {
        unsafe {
            outl(self.io + 0x14, n);
            inl(self.io + 0x1C) & 0xFFFF
        }
    }
    fn bcr_set(&self, n: u32, v: u32) {
        unsafe {
            outl(self.io + 0x14, n);
            outl(self.io + 0x1C, v);
        }
    }
    fn offer(&self, i: usize) {
        let d = RX + 16 * i;
        self.rings.w32(d, self.rx.phys() as u32 + (i * BUF) as u32);
        self.rings.w32(d + 8, 0);
        super::fence();
        self.rings.w32(d + 4, OWN | 0xF000 | (4096 - BUF as u32));
    }
}

impl Card for Pcnet {
    fn name(&self) -> &'static str {
        "AMD PCnet"
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&mut self) -> bool {
        if !self.asks {
            return true;
        }
        let phy = self.bcr(33) & 0x3E0;
        self.bcr_set(33, phy | 1);
        self.bcr(34);
        let s = self.bcr(34);
        matches!(s, 0 | 0xFFFF) || s & 4 != 0
    }

    fn send(&mut self, f: &[u8]) -> bool {
        let d = TX + 16 * self.sent;
        if self.rings.r32(d + 4) & OWN != 0 {
            return false;
        }
        let at = self.sent * BUF;
        self.tx.slice_mut(at, f.len()).copy_from_slice(f);
        self.rings.w32(d, self.tx.phys() as u32 + at as u32);
        self.rings.w32(d + 8, 0);
        super::fence();
        self.rings.w32(d + 4, OWN | 1 << 25 | 1 << 24 | 0xF000 | (4096 - f.len() as u32));
        super::fence();
        self.sent = (self.sent + 1) % N;
        self.csr_set(0, 8);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let d = RX + 16 * self.at;
            let s = self.rings.r32(d + 4);
            if s & OWN != 0 {
                return None;
            }
            super::fence();
            let n = (self.rings.r32(d + 8) as usize & 0xFFF).saturating_sub(4);
            // Whole, in one piece, and without errors.
            let good = s & 1 << 30 == 0 && s >> 24 & 3 == 3 && (14..=BUF).contains(&n);
            let k = n.min(out.len());
            if good {
                out[..k].copy_from_slice(self.rx.slice(self.at * BUF, k));
            }
            self.offer(self.at);
            self.at = (self.at + 1) % N;
            if good {
                return Some(k);
            }
        }
    }
}
