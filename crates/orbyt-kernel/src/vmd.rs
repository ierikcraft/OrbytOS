//! Intel VMD: on many Intel laptops since 2020 the NVMe disk does not show up on the PCI bus,
//! but behind this device, which hides a PCI bus of its own (the BIOS calls it "VMD", "RST" or
//! "RAID mode"). Its registers are three windows: the configuration space of that bus and two
//! areas of memory for the devices on it.
//!
//! Nothing set up here outlives a restart, and the disks are only handed to the NVMe driver.

use alloc::vec::Vec;

use crate::pci::{self, PciDevice};
use crate::{paging, serial_println, timer};

const IDS: [u16; 10] = [0x201D, 0x28C0, 0x467F, 0x4C3D, 0xA77F, 0x7D0B, 0xAD0B, 0x9A0B, 0xB60B, 0xB06F];
/// Memory given to each port.
const WINDOW: u64 = 2 << 20;

pub fn is_vmd(d: &PciDevice) -> bool {
    d.vendor_id == 0x8086 && IDS.contains(&d.device_id)
}

/// Size of a memory BAR (its device must be idle).
fn bar_size(d: &PciDevice, index: u8) -> u64 {
    let off = 0x10 + 4 * index;
    unsafe {
        let rd = |o| pci::read_config(d.bus, d.slot, d.func, o);
        let wr = |o, v| pci::write_config(d.bus, d.slot, d.func, o, v);
        let cmd = rd(4) & 0xFFFF;
        wr(4, cmd & !2);
        let (lo, hi) = (rd(off), rd(off + 4));
        let wide = lo & 6 == 4;
        wr(off, u32::MAX);
        let mut mask = (rd(off) & !0xF) as u64 | 0xFFFF_FFFF << 32;
        wr(off, lo);
        if wide {
            wr(off + 4, u32::MAX);
            mask = mask & 0xFFFF_FFFF | (rd(off + 4) as u64) << 32;
            wr(off + 4, hi);
        }
        wr(4, cmd);
        (!mask).wrapping_add(1)
    }
}

struct Bus(u64);

impl Bus {
    fn at(&self, bus: u64, dev: u64, func: u64, reg: u64) -> *mut u32 {
        (self.0 + (bus << 20 | dev << 15 | func << 12 | reg)) as *mut u32
    }
    fn rd(&self, bus: u64, dev: u64, func: u64, reg: u64) -> u32 {
        unsafe { self.at(bus, dev, func, reg).read_volatile() }
    }
    fn wr(&self, bus: u64, dev: u64, func: u64, reg: u64, v: u32) {
        let p = self.at(bus, dev, func, reg);
        unsafe {
            p.write_volatile(v);
            // The write has arrived once it can be read back.
            p.read_volatile();
        }
    }
    /// Full power (see `pci::power_d0`).
    fn wake(&self, bus: u64, dev: u64, func: u64) {
        let mut cap = self.rd(bus, dev, func, 0x34) as u64 & 0xFC;
        for _ in 0..48 {
            if cap < 0x40 {
                return;
            }
            let h = self.rd(bus, dev, func, cap);
            if h & 0xFF == 1 {
                let v = self.rd(bus, dev, func, cap + 4);
                if v & 3 != 0 {
                    self.wr(bus, dev, func, cap + 4, v & 0xFFFF & !(3 | 1 << 15));
                    timer::sleep_ms(10);
                }
                return;
            }
            cap = (h >> 8) as u64 & 0xFC;
        }
    }
}

/// NVMe disks behind VMD: address of their registers (mapped and ready) and of the VMD device.
pub fn disks() -> Vec<(u64, (u8, u8, u8))> {
    let mut out = Vec::new();
    for d in pci::devices().iter().filter(|d| is_vmd(d)) {
        let before = out.len();
        if let Err(e) = scan(d, &mut out) {
            serial_println!("[VMD] {:04x}: {}", d.device_id, e);
        }
        serial_println!("[OK] Intel VMD [8086:{:04x}]: {} disco(s) NVMe detrás", d.device_id, out.len() - before);
    }
    out
}

fn scan(d: &PciDevice, out: &mut Vec<(u64, (u8, u8, u8))>) -> Result<(), &'static str> {
    pci::power_d0(d);
    let cfg = pci::mem_bar(d, 0).ok_or("sin ventana de configuración")?;
    let mem = pci::mem_bar(d, 2).ok_or("sin ventana de memoria")?;
    let buses = (bar_size(d, 0) >> 20).min(32);
    let mem_end = mem + bar_size(d, 2);
    pci::enable_bus_master_mmio(d);
    if buses < 2 || !paging::map_mmio(cfg, buses << 20) {
        return Err("ventana de configuración no utilizable");
    }
    // Number of its first bus, which the bridges must be told.
    let mut first = 0u32;
    if d.device_id != 0x201D {
        unsafe {
            if pci::read_config(d.bus, d.slot, d.func, 0x40) & 1 != 0 {
                first = match pci::read_config(d.bus, d.slot, d.func, 0x44) >> 8 & 3 {
                    1 => 128,
                    2 => 224,
                    _ => 0,
                };
            }
        }
    }
    let bus = Bus(cfg);
    let mut next = 1u64;
    let mut at = (mem + WINDOW - 1) & !(WINDOW - 1);
    for (dev, func) in (0..32u64).flat_map(|d| (0..8u64).map(move |f| (d, f))) {
        if matches!(bus.rd(0, dev, func, 0), 0 | u32::MAX) || bus.rd(0, dev, func, 8) >> 16 != 0x0604 {
            continue;
        }
        if next >= buses || at + WINDOW > mem_end {
            break;
        }
        bus.wake(0, dev, func);
        let (n, end) = (first + next as u32, at + WINDOW - 1);
        bus.wr(0, dev, func, 0x18, bus.rd(0, dev, func, 0x18) & 0xFF00_0000 | n << 16 | n << 8 | first);
        let low = (at >> 16) as u32 & 0xFFF0 | end as u32 & 0xFFF0_0000;
        // Bridges have a window below 4 GiB, and another ("prefetchable") for any address.
        let below = end < 1 << 32;
        bus.wr(0, dev, func, 0x20, if below { low } else { 0xFFF0 });
        bus.wr(0, dev, func, 0x24, if below { 0xFFF0 } else { low });
        bus.wr(0, dev, func, 0x28, if below { 0 } else { (at >> 32) as u32 });
        bus.wr(0, dev, func, 0x2C, if below { 0 } else { (end >> 32) as u32 });
        bus.wr(0, dev, func, 4, 6);
        let mut id = u32::MAX;
        for _ in 0..10 {
            id = bus.rd(next, 0, 0, 0);
            // 0001: "still waking up".
            if id != u32::MAX && id & 0xFFFF != 1 {
                break;
            }
            timer::sleep_ms(4);
        }
        if id != u32::MAX && bus.rd(next, 0, 0, 8) >> 8 == 0x01_0802 {
            bus.wake(next, 0, 0);
            bus.wr(next, 0, 0, 4, 0);
            bus.wr(next, 0, 0, 0x10, at as u32);
            bus.wr(next, 0, 0, 0x14, (at >> 32) as u32);
            bus.wr(next, 0, 0, 4, 6);
            if paging::map_mmio(at, 0x4000) {
                out.push((at, (d.bus, d.slot, d.func)));
            }
            at += WINDOW;
        }
        next += 1;
    }
    Ok(())
}
