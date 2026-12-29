//! VMware's own network card (vmxnet3), the usual one in VMware Workstation and ESXi.

use super::{Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

const N: usize = 128;
const BUF: usize = 2048;
/// In the shared memory: what is being asked, the two queues and their rings.
const QUEUES: usize = 1024;
const TX: usize = 4096;
const TX_DONE: usize = TX + 16 * N;
const RX: usize = 8192;
const RX_MORE: usize = RX + 16 * N;
const RX_DONE: usize = 12288;
const MORE: usize = 32;

const TX_AT: u64 = 0x600;
const RX_AT: u64 = 0x800;
const CMD: u64 = 0x20;
const DO: u32 = 0xCAFE_0000;
const TELL: u32 = 0xF00D_0000;

pub struct Vmxnet3 {
    bells: Regs,
    r: Regs,
    mac: [u8; 6],
    m: DmaBuf,
    rx: DmaBuf,
    tx: DmaBuf,
    /// Counted without end: the turn they are on tells what is new.
    sent: usize,
    done: usize,
    got: usize,
    given: usize,
}

pub fn open(d: &PciDevice) -> Option<Vmxnet3> {
    let bells = Regs(pci::open(d, 0, 0x1000)?);
    let r = Regs(pci::open(d, 1, 0x1000)?);
    if r.r32(0) & 1 == 0 || r.r32(8) & 1 == 0 {
        return None;
    }
    r.w32(0, 1);
    r.w32(8, 1);
    r.w32(CMD, DO + 2);
    let ask = |n| {
        r.w32(CMD, TELL + n);
        r.r32(CMD)
    };
    let (lo, hi) = (ask(3).to_le_bytes(), ask(4).to_le_bytes());
    let mac = [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1]];
    if !super::good(&mac) {
        return None;
    }
    let m = super::dma(16384)?;
    let mut c = Vmxnet3 { bells, r, mac, rx: super::dma(N * BUF)?, tx: super::dma(N * BUF)?, sent: 0, done: 0, got: 0, given: 0, m };
    let (m, at) = (&c.m, c.m.phys());
    m.w32(0, 3_133_079_265);
    m.w32(4, 720);
    m.w32(8, 0x0104_0000);
    // A 64-bit system.
    m.w32(12, 2 | 1 << 2);
    m.w32(16, 1);
    m.w32(20, 1);
    m.w64(40, at + QUEUES as u64);
    m.w32(52, 512);
    m.w32(56, 1500);
    m.w32(60, 1 | 1 << 16 | 1 << 24);
    // One kind of call, and it is switched off.
    m.w32(80, 1 << 8);
    m.w32(108, 1);
    // For this card, for all, and for groups.
    m.w32(120, 1 | 4 | 8);
    let q = QUEUES;
    m.w64(q + 16, at + TX as u64);
    m.w64(q + 32, at + TX_DONE as u64);
    m.w32(q + 56, N as u32);
    m.w32(q + 64, N as u32);
    let q = q + 256;
    m.w64(q + 16, at + RX as u64);
    m.w64(q + 24, at + RX_MORE as u64);
    m.w64(q + 32, at + RX_DONE as u64);
    m.w32(q + 56, N as u32);
    m.w32(q + 60, MORE as u32);
    m.w32(q + 64, (N + MORE) as u32);
    for _ in 1..N {
        c.offer();
    }
    super::fence();
    r.w32(0x10, at as u32);
    r.w32(0x18, (at >> 32) as u32);
    r.w32(CMD, DO);
    if r.r32(CMD) != 0 {
        return None;
    }
    r.w32(0x28, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
    r.w32(0x30, u16::from_le_bytes([mac[4], mac[5]]) as u32);
    bells.w32(0, 1);
    bells.w32(RX_AT, (N - 1) as u32);
    r.w32(CMD, DO + 3);
    Some(c)
}

/// Each turn of a ring is the other way round.
fn turn(i: usize, n: usize) -> u32 {
    (i / n + 1) as u32 & 1
}

impl Vmxnet3 {
    fn offer(&mut self) {
        let i = self.given % N;
        self.m.w64(RX + 16 * i, self.rx.phys() + (i * BUF) as u64);
        super::fence();
        self.m.w32(RX + 16 * i + 8, BUF as u32 | turn(self.given, N) << 31);
        self.given += 1;
    }
}

impl Card for Vmxnet3 {
    fn name(&self) -> &'static str {
        "VMware vmxnet3"
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn link(&mut self) -> bool {
        self.r.w32(CMD, TELL + 2);
        self.r.r32(CMD) & 1 != 0
    }

    fn send(&mut self, f: &[u8]) -> bool {
        while self.done < self.sent && self.m.r32(TX_DONE + 16 * (self.done % N) + 12) >> 31 == turn(self.done, N) {
            self.done += 1;
        }
        if self.sent - self.done >= N - 1 {
            return false;
        }
        let i = self.sent % N;
        self.tx.slice_mut(i * BUF, f.len()).copy_from_slice(f);
        let d = TX + 16 * i;
        self.m.w64(d, self.tx.phys() + (i * BUF) as u64);
        self.m.w32(d + 12, 3 << 12);
        super::fence();
        self.m.w32(d + 8, f.len() as u32 | turn(self.sent, N) << 14);
        super::fence();
        self.sent += 1;
        self.bells.w32(TX_AT, (self.sent % N) as u32);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let d = RX_DONE + 16 * (self.got % (N + MORE));
            if self.m.r32(d + 12) >> 31 != turn(self.got, N + MORE) {
                return None;
            }
            super::fence();
            let (what, len) = (self.m.r32(d), self.m.r32(d + 8));
            let (i, n) = (what as usize & 0xFFF, len as usize & 0x3FFF);
            self.got += 1;
            let good = i < N && what >> 14 & 3 == 3 && len & 1 << 14 == 0 && (14..=BUF).contains(&n);
            let k = n.min(out.len());
            if good {
                out[..k].copy_from_slice(self.rx.slice(i * BUF, k));
            }
            self.offer();
            self.bells.w32(RX_AT, (self.given % N) as u32);
            if good {
                return Some(k);
            }
        }
    }
}
