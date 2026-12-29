//! Wired network cards of the less common makers. Each one in its file; all of them, for the rest
//! of the system, a `Card`.

use alloc::boxed::Box;

use crate::pci::{self, PciDevice};
use crate::usb::xhci::DmaBuf;

mod atheros;
mod broadcom;
mod e100;
mod marvell;
mod nforce;
mod pcnet;
mod virtio;
mod vmxnet3;

pub trait Card: Send {
    fn name(&self) -> &'static str;
    fn mac(&self) -> [u8; 6];
    /// Whether it has a cable. It is also the moment to follow a change of speed.
    fn link(&mut self) -> bool;
    fn send(&mut self, frame: &[u8]) -> bool;
    fn recv(&mut self, out: &mut [u8]) -> Option<usize>;
}

/// The driver of this card, if it is one of these, running.
pub fn open(d: &PciDevice) -> Option<Box<dyn Card>> {
    if !known(d) {
        return None;
    }
    fn b<C: Card + 'static>(c: Option<C>) -> Option<Box<dyn Card>> {
        c.map(|c| Box::new(c) as Box<dyn Card>)
    }
    match d.vendor_id {
        0x1969 => b(atheros::open(d)),
        0x14E4 => b(broadcom::open(d)),
        0x1022 => b(pcnet::open(d)),
        0x1AF4 => b(virtio::open(d)),
        0x15AD => b(vmxnet3::open(d)),
        0x8086 => b(e100::open(d)),
        0x10DE => b(nforce::open(d)),
        0x11AB | 0x1148 | 0x1186 => b(marvell::open(d)),
        _ => None,
    }
}

/// Whether some driver here is for this card.
pub fn known(d: &PciDevice) -> bool {
    match d.vendor_id {
        0x1969 => atheros::name(d.device_id).is_some(),
        0x14E4 => broadcom::name(d.device_id).is_some(),
        0x1022 => matches!(d.device_id, 0x2000 | 0x2001),
        0x1AF4 => matches!(d.device_id, 0x1000 | 0x1041),
        0x15AD => d.device_id == 0x07B0,
        0x8086 => e100::known(d.device_id),
        0x10DE => nforce::known(d.device_id),
        0x11AB | 0x1148 | 0x1186 => marvell::name(d.vendor_id, d.device_id).is_some(),
        _ => false,
    }
}

/// The registers of a card.
#[derive(Clone, Copy)]
struct Regs(u64);

impl Regs {
    fn r32(&self, o: u64) -> u32 {
        unsafe { core::ptr::read_volatile((self.0 + o) as *const u32) }
    }
    fn w32(&self, o: u64, v: u32) {
        unsafe { core::ptr::write_volatile((self.0 + o) as *mut u32, v) }
    }
    fn r8(&self, o: u64) -> u8 {
        unsafe { core::ptr::read_volatile((self.0 + o) as *const u8) }
    }
    fn w8(&self, o: u64, v: u8) {
        unsafe { core::ptr::write_volatile((self.0 + o) as *mut u8, v) }
    }
    fn r16(&self, o: u64) -> u16 {
        unsafe { core::ptr::read_volatile((self.0 + o) as *const u16) }
    }
    fn w16(&self, o: u64, v: u16) {
        unsafe { core::ptr::write_volatile((self.0 + o) as *mut u16, v) }
    }
    fn set(&self, o: u64, v: u32) {
        self.w32(o, self.r32(o) | v);
    }
    fn clear(&self, o: u64, v: u32) {
        self.w32(o, self.r32(o) & !v);
    }
    fn until(&self, us: u64, f: impl Fn(&Self) -> bool) -> bool {
        for _ in 0..us.div_ceil(10) {
            if f(self) {
                return true;
            }
            delay_us(10);
        }
        f(self)
    }
}

fn fence() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}

fn delay_us(us: u64) {
    super::wifi::delay_us(us);
}

fn wait_ms(ms: u64) {
    crate::timer::sleep_ms(ms);
}

/// Memory for the card, empty, below 4 GB: some know no other.
fn dma(n: usize) -> Option<DmaBuf> {
    let mut b = DmaBuf::new(n, 4096).filter(|b| b.phys() + n as u64 <= 1 << 32)?;
    b.zero();
    Some(b)
}

fn good(m: &[u8; 6]) -> bool {
    *m != [0; 6] && m[0] & 1 == 0
}

/// How much the card may ask for at once: 128 bytes << `size`.
fn read_requests(d: &PciDevice, size: u32) {
    if let Some(c) = capability(d, 0x10) {
        unsafe {
            let v = pci::read_config(d.bus, d.slot, d.func, c + 8);
            pci::write_config(d.bus, d.slot, d.func, c + 8, v & 0xFFFF & !(7 << 12) | size << 12);
        }
    }
}

/// Where the card describes its ability `id`.
fn capability(d: &PciDevice, id: u8) -> Option<u8> {
    let read = |o| unsafe { pci::read_config(d.bus, d.slot, d.func, o) };
    let mut c = read(0x34) as u8 & 0xFC;
    for _ in 0..48 {
        if c < 0x40 {
            return None;
        }
        let v = read(c);
        if v as u8 == id {
            return Some(c);
        }
        c = (v >> 8) as u8 & 0xFC;
    }
    None
}
