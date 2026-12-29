use alloc::vec::Vec;

use crate::io::{inl, outl};
use crate::memory::SpinLock;

const PCI_CONFIG_ADDR: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

#[derive(Clone, Copy, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub slot: u8,
    pub func: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
}

impl PciDevice {
    pub fn vendor_name(&self) -> &'static str {
        match self.vendor_id {
            0x8086 => "Intel Corp.",
            0x80EE => "Oracle VirtualBox",
            0x1234 => "QEMU / Bochs",
            0x1AF4 => "Red Hat (VirtIO)",
            0x1B36 => "QEMU PCIe",
            0x1022 => "AMD",
            0x10EC => "Realtek",
            0x10DE => "NVIDIA",
            0x1002 => "AMD / ATI",
            0x15AD => "VMware",
            _ => "Dispositivo PCI",
        }
    }

    pub fn class_name(&self) -> &'static str {
        match (self.class_code, self.subclass) {
            (0x00, _) => "Dispositivo heredado",
            (0x01, 0x01) => "Controlador IDE",
            (0x01, 0x06) => "Controlador SATA AHCI",
            (0x01, 0x08) => "Controlador NVMe",
            (0x01, _) => "Almacenamiento masivo",
            (0x02, 0x00) => "Adaptador Ethernet",
            (0x02, _) => "Controlador de red",
            (0x03, 0x00) => "Controlador VGA / GPU",
            (0x03, _) => "Adaptador gráfico",
            (0x04, 0x01) | (0x04, 0x03) => "Controlador de audio",
            (0x04, _) => "Multimedia",
            (0x06, 0x00) => "Puente Host / PCI",
            (0x06, 0x01) => "Puente ISA",
            (0x06, 0x04) => "Puente PCI-to-PCI",
            (0x06, 0x80) => "Puente de sistema / ACPI",
            (0x06, _) => "Puente de bus",
            (0x08, _) => "Periférico base del sistema",
            (0x0C, 0x03) => "Controlador USB",
            (0x0C, 0x05) => "Controlador SMBus",
            (0x0C, _) => "Bus serie",
            _ => "Controlador genérico",
        }
    }
}

static PCI_DEVICES: SpinLock<Vec<PciDevice>> = SpinLock::new(Vec::new());

/// The configuration space is one address port and one data port: whoever uses the pair must
/// not be interrupted by another core (several devices start at the same time at boot).
static CONFIG: SpinLock<()> = SpinLock::new(());

/// Read a 32-bit dword from PCI configuration space.
pub unsafe fn read_config(bus: u8, slot: u8, func: u8, offset: u8) -> u32 {
    let addr = (1u32 << 31)
        | ((bus as u32) << 16)
        | (((slot as u32) & 0x1F) << 11)
        | (((func as u32) & 0x07) << 8)
        | ((offset as u32) & 0xFC);
    let _one = CONFIG.lock();
    outl(PCI_CONFIG_ADDR, addr);
    inl(PCI_CONFIG_DATA)
}

/// Write a 32-bit dword to PCI configuration space.
pub unsafe fn write_config(bus: u8, slot: u8, func: u8, offset: u8, value: u32) {
    let addr = (1u32 << 31)
        | ((bus as u32) << 16)
        | (((slot as u32) & 0x1F) << 11)
        | (((func as u32) & 0x07) << 8)
        | ((offset as u32) & 0xFC);
    let _one = CONFIG.lock();
    outl(PCI_CONFIG_ADDR, addr);
    outl(PCI_CONFIG_DATA, value);
}

/// Enable Bus Mastering and Memory Space access in PCI Command register.
pub fn enable_bus_master_mmio(dev: &PciDevice) {
    unsafe {
        let cmd_status = read_config(dev.bus, dev.slot, dev.func, 0x04);
        let new_cmd = (cmd_status & 0x0000_FFFF) | 0x0006;
        write_config(dev.bus, dev.slot, dev.func, 0x04, new_cmd);
    }
}

/// Puts a PCI function in D0 (full power) through its power-management capability.
/// Firmware leaves devices it did not need asleep, with registers that read as ones.
pub fn power_d0(d: &PciDevice) {
    unsafe {
        if (read_config(d.bus, d.slot, d.func, 0x04) >> 16) & 0x10 == 0 {
            return;
        }
        let mut cap = (read_config(d.bus, d.slot, d.func, 0x34) & 0xFC) as u8;
        for _ in 0..48 {
            if cap < 0x40 {
                return;
            }
            let hdr = read_config(d.bus, d.slot, d.func, cap);
            if hdr & 0xFF == 0x01 {
                let pmcsr = read_config(d.bus, d.slot, d.func, cap + 4);
                if pmcsr & 3 != 0 {
                    // Waking up, some forget their addresses.
                    let plain = read_config(d.bus, d.slot, d.func, 0x0C) >> 16 & 0x7F == 0;
                    let mut bars = [0u32; 6];
                    for (i, b) in bars.iter_mut().enumerate() {
                        *b = read_config(d.bus, d.slot, d.func, 0x10 + 4 * i as u8);
                    }
                    write_config(d.bus, d.slot, d.func, cap + 4, pmcsr & 0xFFFF & !(3 | 1 << 15));
                    crate::timer::sleep_ms(10);
                    for (i, &b) in bars.iter().enumerate().filter(|_| plain) {
                        let at = 0x10 + 4 * i as u8;
                        if read_config(d.bus, d.slot, d.func, at) != b {
                            write_config(d.bus, d.slot, d.func, at, b);
                        }
                    }
                }
                return;
            }
            cap = ((hdr >> 8) & 0xFC) as u8;
        }
    }
}

/// Address of memory BAR `index` (0..=5), 32 or 64 bits; `None` for I/O or empty BARs.
pub fn mem_bar(d: &PciDevice, index: u8) -> Option<u64> {
    let off = 0x10 + index * 4;
    let lo = unsafe { read_config(d.bus, d.slot, d.func, off) };
    if lo & 1 != 0 {
        return None;
    }
    let mut base = (lo & !0xF) as u64;
    if lo & 6 == 4 && index < 5 {
        base |= (unsafe { read_config(d.bus, d.slot, d.func, off + 4) } as u64) << 32;
    }
    (base != 0).then_some(base)
}

/// Gets a device ready for its driver: awake, memory access and DMA on, and the first `len`
/// bytes of memory BAR `index` mapped. Returns their address.
pub fn open(d: &PciDevice, index: u8, len: u64) -> Option<u64> {
    power_d0(d);
    let base = mem_bar(d, index)?;
    enable_bus_master_mmio(d);
    if !crate::paging::map_mmio(base, len) {
        crate::serial_println!("[PCI] {:04x}:{:04x}: no se pudo mapear {:#x}", d.vendor_id, d.device_id, base);
        return None;
    }
    // Up there the firmware may have mapped everything as if it were ordinary memory.
    if base >= 1 << 32 {
        crate::paging::set_uncached(base, len);
    }
    Some(base)
}

/// Firmware gives no address to the devices it does not use itself: on many Intel laptops the
/// I2C controllers of the touchpad and the sound chip. Gives them one at the top of the address
/// space of the processor, which these machines send to the chipset (Windows does the same).
fn place_forgotten(devs: &[PciDevice]) {
    let id = crate::io::cpuid(0x8000_0000, 0).eax;
    let intel = crate::io::cpuid(0, 0).ebx == 0x756E_6547;
    let virt = crate::io::cpuid(1, 0).ecx & (1 << 31) != 0;
    if !intel || virt || id < 0x8000_0008 || crate::io::cpuid(0x8000_0008, 0).eax & 0xFF < 39 {
        return;
    }
    // What is taken. How long each one is cannot be asked without stopping it: at most, what
    // its address is a multiple of.
    let mut taken: Vec<(u64, u64)> = Vec::new();
    for d in devs {
        for i in 0..if d.class_code == 6 { 2 } else { 6 } {
            if let Some(b) = mem_bar(d, i).filter(|&b| b >= 1 << 32) {
                taken.push((b, b + (1u64 << b.trailing_zeros()).min(32 << 30)));
            }
        }
        // What a bridge lets through.
        if d.class_code == 6 && d.subclass == 4 {
            let (r, hi, top) = unsafe {
                (read_config(d.bus, d.slot, d.func, 0x24), read_config(d.bus, d.slot, d.func, 0x28), read_config(d.bus, d.slot, d.func, 0x2C))
            };
            let from = (hi as u64) << 32 | ((r & 0xFFF0) as u64) << 16;
            let to = (top as u64) << 32 | (r & 0xFFF0_0000) as u64 | 0xF_FFFF;
            if from < to && to >= 1 << 32 {
                taken.push((from, to + 1));
            }
        }
    }
    let mut next = 1u64 << 39;
    for d in devs.iter().filter(|d| d.bus == 0 && matches!(d.class_code, 0x01 | 0x02 | 0x04 | 0x08 | 0x0C)) {
        let mut i = 0;
        while i < 5 {
            let off = 0x10 + i * 4;
            let read = |o: u8| unsafe { read_config(d.bus, d.slot, d.func, o) };
            let write = |o: u8, v: u32| unsafe { write_config(d.bus, d.slot, d.func, o, v) };
            let lo = read(off);
            if lo & 7 != 4 {
                i += 1;
                continue;
            }
            i += 2;
            if lo & !0xF != 0 || read(off + 4) != 0 {
                continue;
            }
            power_d0(d);
            // Awake it may show the address it had.
            if read(off) & !0xF != 0 || read(off + 4) != 0 {
                continue;
            }
            let cmd = read(4) & 0xFFFF;
            write(4, cmd & !2);
            write(off, u32::MAX);
            write(off + 4, u32::MAX);
            let mask = (read(off + 4) as u64) << 32 | (read(off) & !0xF) as u64;
            let size = (!mask).wrapping_add(1);
            if mask == 0 || !size.is_power_of_two() || size > 64 << 20 {
                write(off, 0);
                write(off + 4, 0);
                write(4, cmd);
                continue;
            }
            let size = size.max(4096);
            let mut at = (next - size) & !(size - 1);
            while let Some(t) = taken.iter().find(|t| at < t.1 && t.0 < at + size) {
                at = (t.0.saturating_sub(size)) & !(size - 1);
            }
            let ok = at >= 1 << 36;
            write(off, if ok { at as u32 } else { 0 });
            write(off + 4, if ok { (at >> 32) as u32 } else { 0 });
            write(4, cmd);
            if ok {
                next = at;
                crate::serial_println!(
                    "[OK] PCI {:02x}:{:02x}.{} ({:04x}:{:04x}) estaba sin dirección: {:#x}, {} KiB",
                    d.bus, d.slot, d.func, d.vendor_id, d.device_id, at, size >> 10
                );
            }
        }
    }
}

/// Read BAR0 physical base address (supports 32-bit and 64-bit MMIO BARs).
pub fn read_bar0(dev: &PciDevice) -> u64 {
    unsafe {
        let low = read_config(dev.bus, dev.slot, dev.func, 0x10);
        if (low & 0x1) != 0 {
            return (low & 0xFFFF_FFFC) as u64;
        }
        let is_64 = (low & 0x6) == 0x4;
        let base_low = (low & 0xFFFF_FFF0) as u64;
        if is_64 {
            let high = read_config(dev.bus, dev.slot, dev.func, 0x14) as u64;
            base_low | (high << 32)
        } else {
            base_low
        }
    }
}

pub fn scan() {
    let mut found = Vec::new();
    // A real machine may have several root buses that no bridge leads to, so every bus is
    // looked at. In a virtual machine each access is slow and bridges tell all there is.
    let virt = crate::io::cpuid(1, 0).ecx & (1 << 31) != 0;
    let mut wanted = [!virt; 256];
    wanted[..16].fill(true);
    for bus in 0..=255u8 {
        if !wanted[bus as usize] {
            continue;
        }
        for slot in 0..32u8 {
            let reg0 = unsafe { read_config(bus, slot, 0, 0x00) };
            let vendor = (reg0 & 0xFFFF) as u16;
            if vendor == 0xFFFF {
                continue;
            }
            let header = unsafe { read_config(bus, slot, 0, 0x0C) };
            let multi_func = ((header >> 16) & 0x80) != 0;
            let max_func = if multi_func { 8 } else { 1 };

            for func in 0..max_func {
                let id_reg = if func == 0 {
                    reg0
                } else {
                    unsafe { read_config(bus, slot, func, 0x00) }
                };
                let vid = (id_reg & 0xFFFF) as u16;
                if vid == 0xFFFF {
                    continue;
                }
                let did = (id_reg >> 16) as u16;
                let class_reg = unsafe { read_config(bus, slot, func, 0x08) };
                let class_code = ((class_reg >> 24) & 0xFF) as u8;
                let subclass = ((class_reg >> 16) & 0xFF) as u8;
                let prog_if = ((class_reg >> 8) & 0xFF) as u8;
                if class_code == 0x06 && subclass == 0x04 {
                    let secondary = unsafe { read_config(bus, slot, func, 0x18) } >> 8 & 0xFF;
                    if secondary > bus as u32 {
                        wanted[secondary as usize] = true;
                    }
                }

                found.push(PciDevice {
                    bus,
                    slot,
                    func,
                    vendor_id: vid,
                    device_id: did,
                    class_code,
                    subclass,
                    prog_if,
                });
            }
        }
    }
    if crate::guard::level() == 0 {
        place_forgotten(&found);
    }
    *PCI_DEVICES.lock() = found;
}

pub fn devices() -> Vec<PciDevice> {
    PCI_DEVICES.lock().clone()
}
