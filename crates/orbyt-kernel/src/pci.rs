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

/// Read a 32-bit dword from PCI configuration space.
pub unsafe fn read_config(bus: u8, slot: u8, func: u8, offset: u8) -> u32 {
    let addr = (1u32 << 31)
        | ((bus as u32) << 16)
        | (((slot as u32) & 0x1F) << 11)
        | (((func as u32) & 0x07) << 8)
        | ((offset as u32) & 0xFC);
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
    for bus in 0..16u8 {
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
    *PCI_DEVICES.lock() = found;
}

pub fn devices() -> Vec<PciDevice> {
    PCI_DEVICES.lock().clone()
}
