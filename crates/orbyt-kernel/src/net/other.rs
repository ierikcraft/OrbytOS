//! Two more network cards: the virtual one of QEMU/KVM and cloud servers (virtio, in its
//! original "legacy" form) and Realtek's RTL8139, common in PCs up to about 2008. And, from here,
//! all those in `cards`.

use alloc::boxed::Box;
use core::sync::atomic::{fence, Ordering};

use super::cards::{self, Card};
use crate::io::{inb, inl, inw, outb, outl, outw};
use crate::memory::SpinLock;
use crate::usb::xhci::DmaBuf;
use crate::{pci, serial_println, timer};

const FRAME: usize = 2048;
/// Header before each frame in virtio.
const HDR: usize = 10;
const RX_8139: usize = 8192;

struct Queue {
    mem: DmaBuf,
    bufs: DmaBuf,
    n: usize,
    used: usize,
    /// Answers seen so far.
    seen: u16,
    avail: u16,
}

enum Kind {
    Virtio { rx: Queue, tx: Queue },
    Rtl8139 { rx: DmaBuf, tx: DmaBuf, at: usize, slot: u16 },
    /// Any of those in `cards`; whether it had a cable, and when it was asked.
    Card { card: Box<dyn Card>, up: bool, asked: u64 },
}

struct Nic {
    io: u16,
    id: (u16, u16),
    mac: [u8; 6],
    kind: Kind,
    sent: u64,
    received: u64,
}

static NIC: SpinLock<Option<Nic>> = SpinLock::new(None);

impl Queue {
    fn new(io: u16, index: u16, limit: usize) -> Option<Queue> {
        unsafe {
            outw(io + 0x0E, index);
            let n = inw(io + 0x0C) as usize;
            if n == 0 {
                return None;
            }
            let used = (16 * n + 6 + 2 * n).next_multiple_of(4096);
            let mem = DmaBuf::new(used + 6 + 8 * n, 4096)?;
            let bufs = DmaBuf::new(n.min(limit) * FRAME, 4096)?;
            outl(io + 8, (mem.phys() >> 12) as u32);
            Some(Queue { mem, bufs, n, used, seen: 0, avail: 0 })
        }
    }

    /// Hands buffer `i` to the card.
    fn give(&mut self, i: usize, len: usize, card_writes: bool) {
        self.mem.w64(16 * i, self.bufs.phys() + (i * FRAME) as u64);
        self.mem.w32(16 * i + 8, len as u32);
        self.mem.w32(16 * i + 12, if card_writes { 2 } else { 0 });
        let ring = 16 * self.n;
        let at = ring + 4 + 2 * (self.avail as usize % self.n);
        self.mem.slice_mut(at, 2).copy_from_slice(&(i as u16).to_le_bytes());
        fence(Ordering::SeqCst);
        self.avail = self.avail.wrapping_add(1);
        // Flags (no interrupts) and index share a word.
        self.mem.w32(ring, 1 | (self.avail as u32) << 16);
        fence(Ordering::SeqCst);
    }

    /// Next buffer the card is done with: (number, bytes).
    fn take(&mut self) -> Option<(usize, usize)> {
        fence(Ordering::SeqCst);
        if (self.mem.r32(self.used) >> 16) as u16 == self.seen {
            return None;
        }
        fence(Ordering::SeqCst);
        let e = self.used + 4 + 8 * (self.seen as usize % self.n);
        self.seen = self.seen.wrapping_add(1);
        Some((self.mem.r32(e) as usize, self.mem.r32(e + 4) as usize))
    }
}

pub fn init() -> bool {
    for d in pci::devices().iter().filter(|d| d.class_code == 2) {
        let id = (d.vendor_id, d.device_id);
        let bar = unsafe { pci::read_config(d.bus, d.slot, d.func, 0x10) };
        let found = match id {
            (0x1AF4, 0x1000) | (0x10EC, 0x8139) | (0x1186, 0x1300) | (0x1113, 0x1211) if bar & 1 != 0 => {
                pci::power_d0(d);
                unsafe {
                    let cmd = pci::read_config(d.bus, d.slot, d.func, 4) & 0xFFFF;
                    pci::write_config(d.bus, d.slot, d.func, 4, cmd | 5);
                }
                let io = (bar & 0xFFFC) as u16;
                if id.0 == 0x1AF4 { virtio(io, id) } else { rtl8139(io, id) }
            }
            _ if cards::known(d) => cards::open(d).map(|card| {
                let mac = card.mac();
                serial_println!("[OK] Red {} [{:04x}:{:04x}] {}", card.name(), id.0, id.1, super::format_mac(mac));
                Nic { io: 0, id, mac, kind: Kind::Card { card, up: false, asked: 0 }, sent: 0, received: 0 }
            }),
            _ => continue,
        };
        if found.is_some() {
            *NIC.lock() = found;
            return true;
        }
        serial_println!("[WARN] Red [{:04x}:{:04x}]: no arranca", id.0, id.1);
    }
    false
}

fn virtio(io: u16, id: (u16, u16)) -> Option<Nic> {
    unsafe {
        outb(io + 0x12, 0);
        outb(io + 0x12, 1);
        outb(io + 0x12, 3);
        let has = inl(io);
        outl(io + 4, has & 1 << 5); // its own MAC, nothing else
        let mut mac = [0x52, 0x54, 0, 0x4F, 0x52, 0x42];
        if has & 1 << 5 != 0 {
            for (i, m) in mac.iter_mut().enumerate() {
                *m = inb(io + 0x14 + i as u16);
            }
        }
        let mut rx = Queue::new(io, 0, 256)?;
        let tx = Queue::new(io, 1, 64)?;
        for i in 0..rx.n.min(256) {
            rx.give(i, FRAME, true);
        }
        outb(io + 0x12, 7);
        outw(io + 0x10, 0);
        Some(Nic { io, id, mac, kind: Kind::Virtio { rx, tx }, sent: 0, received: 0 })
    }
}

fn rtl8139(io: u16, id: (u16, u16)) -> Option<Nic> {
    unsafe {
        outb(io + 0x52, 0);
        outb(io + 0x37, 0x10);
        let t0 = timer::uptime_ms();
        let mut spins = 0;
        while inb(io + 0x37) & 0x10 != 0 {
            spins += 1;
            if timer::uptime_ms() > t0 + 100 || spins > 200_000 {
                return None;
            }
        }
        let mut mac = [0u8; 6];
        for (i, m) in mac.iter_mut().enumerate() {
            *m = inb(io + i as u16);
        }
        // Room after the ring for a frame that starts at its end.
        let rx = DmaBuf::new(RX_8139 + 16 + 2048, 4096)?;
        let tx = DmaBuf::new(4 * FRAME, 4096)?;
        if rx.phys().max(tx.phys()) + 16384 > 1 << 32 {
            return None;
        }
        outl(io + 0x30, rx.phys() as u32);
        outw(io + 0x3C, 0);
        outb(io + 0x37, 0x0C);
        outl(io + 0x44, 0x0000_E78F); // everything addressed here, 8 KiB ring without wrapping
        outl(io + 0x40, 0x0300_0600);
        Some(Nic { io, id, mac, kind: Kind::Rtl8139 { rx, tx, at: 0, slot: 0 }, sent: 0, received: 0 })
    }
}

pub fn is_ready() -> bool {
    NIC.lock().is_some()
}

pub fn link_up() -> bool {
    NIC.lock().as_mut().is_some_and(|n| match &mut n.kind {
        Kind::Virtio { .. } => true,
        Kind::Rtl8139 { .. } => unsafe { inb(n.io + 0x58) & 4 == 0 },
        Kind::Card { card, up, asked } => {
            // Asking takes a while: not every time.
            let now = timer::uptime_ms();
            if *asked == 0 || now > *asked + 400 {
                *up = card.link();
                *asked = now;
            }
            *up
        }
    })
}

pub fn mac_addr() -> [u8; 6] {
    NIC.lock().as_ref().map_or([0; 6], |n| n.mac)
}

pub fn ids() -> (u16, u16) {
    NIC.lock().as_ref().map_or((0, 0), |n| n.id)
}

pub fn chip_name() -> &'static str {
    NIC.lock().as_ref().map_or("ninguna", |n| match &n.kind {
        Kind::Virtio { .. } => "VirtIO",
        Kind::Rtl8139 { .. } => "Realtek RTL8139",
        Kind::Card { card, .. } => card.name(),
    })
}

pub fn stats() -> (u64, u64, u16, usize) {
    NIC.lock().as_ref().map_or((0, 0, 0, 0), |n| (n.sent, n.received, n.id.1, n.io as usize))
}

pub fn send_frame(data: &[u8]) -> bool {
    let mut g = NIC.lock();
    let Some(n) = g.as_mut() else { return false };
    let io = n.io;
    match &mut n.kind {
        Kind::Virtio { tx, .. } => {
            while tx.take().is_some() {}
            let i = tx.avail as usize % tx.n.min(64);
            // The buffers are used in turns: this one is free unless all are on their way.
            if tx.avail.wrapping_sub(tx.seen) as usize >= tx.n.min(64) {
                return false;
            }
            let b = tx.bufs.slice_mut(i * FRAME, FRAME);
            b[..HDR].fill(0);
            b[HDR..HDR + data.len()].copy_from_slice(data);
            tx.give(i, HDR + data.len(), false);
            unsafe { outw(io + 0x10, 1) };
        }
        Kind::Rtl8139 { tx, slot, .. } => unsafe {
            let s = *slot;
            let mut spins = 0;
            while inl(io + 0x10 + 4 * s) & 1 << 13 == 0 {
                spins += 1;
                if spins > 100_000 {
                    return false;
                }
            }
            let at = s as usize * FRAME;
            let len = data.len().max(60);
            let b = tx.slice_mut(at, FRAME);
            b[..60].fill(0);
            b[..data.len()].copy_from_slice(data);
            fence(Ordering::SeqCst);
            outl(io + 0x20 + 4 * s, tx.phys() as u32 + at as u32);
            outl(io + 0x10 + 4 * s, len as u32);
            *slot = (s + 1) % 4;
        },
        Kind::Card { card, .. } => {
            if data.len() > 1536 || !card.send(data) {
                return false;
            }
        }
    }
    n.sent += 1;
    true
}

pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut g = NIC.lock();
    let n = g.as_mut()?;
    let io = n.io;
    let got = match &mut n.kind {
        Kind::Virtio { rx, .. } => {
            let (i, len) = rx.take()?;
            let len = len.clamp(HDR, FRAME) - HDR;
            let k = len.min(out.len());
            let ok = i < rx.n.min(256);
            if ok {
                out[..k].copy_from_slice(rx.bufs.slice(i * FRAME + HDR, k));
                rx.give(i, FRAME, true);
                unsafe { outw(io + 0x10, 0) };
            }
            ok.then_some(k)
        }
        Kind::Rtl8139 { rx, at, .. } => unsafe {
            if inb(io + 0x37) & 1 != 0 {
                return None;
            }
            let h = rx.r32(*at);
            let len = (h >> 16) as usize;
            if h & 1 == 0 || !(18..=1522).contains(&len) {
                // Lost its place (overflow): start over.
                outb(io + 0x37, 0x04);
                outb(io + 0x37, 0x0C);
                outl(io + 0x44, 0x0000_E78F);
                *at = 0;
                outw(io + 0x38, 0xFFF0);
                outw(io + 0x3E, 0xFFFF);
                return None;
            }
            let k = (len - 4).min(out.len());
            out[..k].copy_from_slice(rx.slice(*at + 4, k));
            *at = (*at + len + 4 + 3 & !3) % RX_8139;
            outw(io + 0x38, (*at as u16).wrapping_sub(16));
            outw(io + 0x3E, 1);
            Some(k)
        },
        Kind::Card { card, .. } => card.recv(out),
    }?;
    n.received += 1;
    Some(got)
}
