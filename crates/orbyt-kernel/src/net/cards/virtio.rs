//! The network card of QEMU, KVM, Proxmox and many cloud servers, in its present form (virtio 1.0).
//! The old one is in `other.rs`.

use super::{capability, Card, Regs};
use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

const N: usize = 128;
const BUF: usize = 2048;
const HEAD: usize = 12;
/// Where things are in the memory of a queue.
const AVAIL: usize = 16 * N;
const USED: usize = 4096;

struct Queue {
    mem: DmaBuf,
    bufs: DmaBuf,
    given: u16,
    seen: u16,
    bell: u64,
}

pub struct Virtio {
    status: Option<Regs>,
    mac: [u8; 6],
    rx: Queue,
    tx: Queue,
}

/// The piece of the card that does `kind`: where, and how far apart its bells are.
fn part(d: &PciDevice, kind: u8) -> Option<(Regs, u32)> {
    let read = |o| unsafe { pci::read_config(d.bus, d.slot, d.func, o) };
    let mut c = capability(d, 9)?;
    for _ in 0..32 {
        let v = read(c);
        if v as u8 == 9 && (v >> 24) as u8 == kind {
            let (bar, at, n) = (read(c + 4) as u8, read(c + 8), read(c + 12));
            let base = pci::open(d, bar, (at + n) as u64)?;
            return Some((Regs(base + at as u64), if kind == 2 { read(c + 16) } else { 0 }));
        }
        c = (v >> 8) as u8 & 0xFC;
        if c < 0x40 {
            break;
        }
    }
    None
}

pub fn open(d: &PciDevice) -> Option<Virtio> {
    let (r, _) = part(d, 1)?;
    let (bells, step) = part(d, 2)?;
    let config = part(d, 4).map(|p| p.0);
    let state = |v: u8| unsafe { core::ptr::write_volatile((r.0 + 0x14) as *mut u8, v) };
    let now = || unsafe { core::ptr::read_volatile((r.0 + 0x14) as *const u8) };
    state(0);
    for _ in 0..1000 {
        if now() == 0 {
            break;
        }
        super::delay_us(10);
    }
    state(1);
    state(3);
    r.w32(0, 0);
    let has = r.r32(4);
    r.w32(0, 1);
    if r.r32(4) & 1 == 0 {
        return None;
    }
    // Its own address and whether there is a cable; and the present form.
    let want = has & (1 << 5 | 1 << 16);
    r.w32(8, 0);
    r.w32(12, want);
    r.w32(8, 1);
    r.w32(12, 1);
    state(0xB);
    if now() & 8 == 0 {
        return None;
    }
    let mut mac = [0x52, 0x54, 0, 0x4F, 0x52, 0x42];
    if let Some(c) = config.filter(|_| want & 1 << 5 != 0) {
        for (i, m) in mac.iter_mut().enumerate() {
            *m = unsafe { core::ptr::read_volatile((c.0 + i as u64) as *const u8) };
        }
    }
    let queue = |i: u16| {
        r.w16(0x16, i);
        if (r.r16(0x18) as usize) < N {
            return None;
        }
        r.w16(0x18, N as u16);
        r.w16(0x1A, 0xFFFF);
        let q = Queue { mem: super::dma(8192)?, bufs: super::dma(N * BUF)?, given: 0, seen: 0, bell: bells.0 + r.r16(0x1E) as u64 * step as u64 };
        for (o, at) in [(0x20, 0), (0x28, AVAIL), (0x30, USED)] {
            let p = q.mem.phys() + at as u64;
            r.w32(o, p as u32);
            r.w32(o + 4, (p >> 32) as u32);
        }
        r.w16(0x1C, 1);
        Some(q)
    };
    let (rx, tx) = (queue(0)?, queue(1)?);
    let mut c = Virtio { status: config.filter(|_| want & 1 << 16 != 0), mac, rx, tx };
    for i in 0..N {
        c.rx.give(i, i, BUF, true);
    }
    state(0xF);
    c.rx.ring(0);
    Some(c)
}

impl Queue {
    fn give(&mut self, slot: usize, i: usize, len: usize, card_writes: bool) {
        self.mem.w64(16 * i, self.bufs.phys() + (i * BUF) as u64);
        self.mem.w32(16 * i + 8, len as u32);
        self.mem.w32(16 * i + 12, if card_writes { 2 } else { 0 });
        self.mem.slice_mut(AVAIL + 4 + 2 * (slot % N), 2).copy_from_slice(&(i as u16).to_le_bytes());
        super::fence();
        self.given = self.given.wrapping_add(1);
        // It does not have to call.
        self.mem.w32(AVAIL, 1 | (self.given as u32) << 16);
        super::fence();
    }
    fn take(&mut self) -> Option<(usize, usize)> {
        if (self.mem.r32(USED) >> 16) as u16 == self.seen {
            return None;
        }
        super::fence();
        let e = USED + 4 + 8 * (self.seen as usize % N);
        self.seen = self.seen.wrapping_add(1);
        Some((self.mem.r32(e) as usize, self.mem.r32(e + 4) as usize))
    }
    fn ring(&self, q: u16) {
        unsafe { core::ptr::write_volatile(self.bell as *mut u16, q) }
    }
}

impl Card for Virtio {
    fn name(&self) -> &'static str {
        "VirtIO"
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn link(&mut self) -> bool {
        self.status.is_none_or(|c| c.r16(6) & 1 != 0)
    }

    fn send(&mut self, f: &[u8]) -> bool {
        while self.tx.take().is_some() {}
        if self.tx.given.wrapping_sub(self.tx.seen) as usize >= N {
            return false;
        }
        let i = self.tx.given as usize % N;
        let b = self.tx.bufs.slice_mut(i * BUF, HEAD + f.len());
        b[..HEAD].fill(0);
        b[HEAD..].copy_from_slice(f);
        self.tx.give(i, i, HEAD + f.len(), false);
        self.tx.ring(1);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        let (i, n) = self.rx.take()?;
        if i >= N {
            return None;
        }
        let k = n.clamp(HEAD, BUF).saturating_sub(HEAD).min(out.len());
        out[..k].copy_from_slice(self.rx.bufs.slice(i * BUF + HEAD, k));
        self.rx.give(self.rx.given as usize, i, BUF, true);
        self.rx.ring(0);
        Some(k)
    }
}
