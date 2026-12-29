//! What the drivers of several makers share: memory the card can reach, and the encryption for
//! the cards that leave it to us.

use super::crypto::Ccmp;
use super::mlme::{self, Key};
use super::Done;
use crate::pci;
use crate::usb::xhci::DmaBuf;
use alloc::vec::Vec;

pub fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
pub fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

pub fn delay_us(us: u64) {
    let start = crate::io::rdtsc();
    while crate::io::rdtsc().wrapping_sub(start) < us * 6000 {
        core::hint::spin_loop();
    }
}

/// Memory for a card that only knows the first 4 GiB.
pub fn low(size: usize) -> Done<DmaBuf> {
    let b = DmaBuf::new(size, 4096).ok_or("falta memoria para el Wi-Fi")?;
    if b.phys() + size as u64 > 1 << 32 {
        return Err("falta memoria por debajo de 4 GiB para el Wi-Fi");
    }
    Ok(b)
}

/// Without naps of the link, that many cards take badly. `patient`: it does not mind late answers.
pub fn wide_awake(d: &pci::PciDevice, patient: bool) {
    let rd = |at| unsafe { pci::read_config(d.bus, d.slot, d.func, at) };
    let wr = |at, v| unsafe { pci::write_config(d.bus, d.slot, d.func, at, v) };
    let mut at = rd(0x34) as u8 & 0xFC;
    for _ in 0..48 {
        if at < 0x40 {
            return;
        }
        let head = rd(at);
        if head & 0xFF == 0x10 && at < 0xD0 {
            wr(at + 0x10, rd(at + 0x10) & 0xFFFF & !(3 | 1 << 8));
            if patient {
                wr(at + 0x28, rd(at + 0x28) & 0xFFFF | 1 << 4);
            }
            return;
        }
        at = (head >> 8) as u8 & 0xFC;
    }
}

/// The keys of the network, and how far each side has counted.
pub struct Seals {
    key: Option<Ccmp>,
    groups: [Option<Ccmp>; 4],
    seen: [u64; 5],
    sent: u64,
    last: Option<u16>,
}

impl Seals {
    pub const fn new() -> Self {
        Self { key: None, groups: [None, None, None, None], seen: [0; 5], sent: 0, last: None }
    }

    pub fn set(&mut self, k: &Key) {
        let c = Ccmp::new(&k.key, k.id);
        if k.group {
            let id = (k.id & 3) as usize;
            let mut n = [0; 8];
            n[..6].copy_from_slice(&k.seq);
            self.seen[1 + id] = u64::from_le_bytes(n);
            self.groups[id] = Some(c);
        } else {
            (self.key, self.sent, self.seen[0]) = (Some(c), 0, 0);
        }
    }

    pub fn seal(&mut self, f: &[u8]) -> Option<Vec<u8>> {
        let k = self.key.as_ref()?;
        self.sent += 1;
        Some(k.seal(f, mlme::header(f), self.sent))
    }

    /// Opens what has arrived, if it was closed (and says so). `ours`: from our network. `None` if
    /// it is false, repeated, or not for us.
    pub fn open(&mut self, mut f: Vec<u8>, ours: bool) -> Option<(Vec<u8>, bool)> {
        let everybody = f[4] & 1 != 0;
        let data = f[0] & 0x0C == 8;
        if f[1] & 0x40 == 0 {
            if ours && data && !everybody {
                let n = Some(u16::from_le_bytes([f[22], f[23]]));
                if f[1] & 8 != 0 && n == self.last {
                    return None;
                }
                self.last = n;
            }
            return Some((f, false));
        }
        if !ours || !data {
            return None;
        }
        let h = mlme::header(&f);
        let id = (f.get(h + 3)? >> 6) as usize;
        let (key, seen) = if everybody { (self.groups[id].as_ref()?, 1 + id) } else { (self.key.as_ref()?, 0) };
        if !key.open(&mut f, h) {
            return None;
        }
        let (plain, count, _) = mlme::strip(&f)?;
        // An old one, sent again by somebody.
        if count <= self.seen[seen] {
            return None;
        }
        self.seen[seen] = count;
        Some((plain, true))
    }
}
