//! Real network hardware detection (PCI scan), so the UI only shows what the machine actually has.
//!
//! Wired Ethernet (Intel e1000, VirtualBox / QEMU) has a working driver. Wireless chips are
//! identified by their PCI ids; there is no Wi-Fi driver yet, so they are reported as
//! "detected, no driver". Bluetooth on PCs is almost always a USB device (e.g. Intel 8087:0026 on
//! the AX201), and OrbytOS has no USB stack yet, so Bluetooth can only be reported as unavailable.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_kernel::{net, pci};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AdapterKind {
    Ethernet,
    Wireless,
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub kind: AdapterKind,
    pub name: String,
    pub pci_id: (u16, u16),
    /// True when OrbytOS has a driver that is running this adapter.
    pub driver: bool,
    pub link_up: bool,
}

fn wireless_name(vendor: u16, device: u16) -> Option<&'static str> {
    Some(match (vendor, device) {
        (0x8086, 0x43F0) | (0x8086, 0xA0F0) | (0x8086, 0x02F0) | (0x8086, 0x06F0) | (0x8086, 0x34F0)
        | (0x8086, 0x4DF0) | (0x8086, 0x3DF0) => "Intel Wi-Fi 6 AX201",
        (0x8086, 0x2723) => "Intel Wi-Fi 6 AX200",
        (0x8086, 0x2725) => "Intel Wi-Fi 6E AX210",
        (0x8086, 0x51F0) | (0x8086, 0x51F1) | (0x8086, 0x54F0) | (0x8086, 0x7AF0) => "Intel Wi-Fi 6E AX211",
        (0x8086, 0x272B) => "Intel Wi-Fi 7 BE200",
        (0x8086, 0x2526) | (0x8086, 0x9DF0) | (0x8086, 0x31DC) | (0x8086, 0x30DC) => "Intel Wireless-AC 9560",
        (0x8086, 0x24FD) => "Intel Wireless-AC 8265",
        (0x8086, 0x24F3) => "Intel Wireless 8260",
        (0x10EC, 0xC822) => "Realtek RTL8822CE",
        (0x10EC, 0xB852) => "Realtek RTL8852BE",
        (0x10EC, 0x8852) => "Realtek RTL8852AE",
        (0x10EC, 0xC821) => "Realtek RTL8821CE",
        (0x14C3, 0x7961) => "MediaTek MT7921 (Wi-Fi 6)",
        (0x14C3, 0x0608) => "MediaTek MT7921K (Wi-Fi 6E)",
        (0x14C3, 0x0616) => "MediaTek MT7922 (Wi-Fi 6E)",
        (0x168C, 0x003E) => "Qualcomm Atheros QCA6174",
        (0x17CB, 0x1101) => "Qualcomm QCA6390",
        (0x17CB, 0x1103) => "Qualcomm WCN6855",
        _ => return None,
    })
}

fn ethernet_name(vendor: u16, device: u16) -> String {
    match (vendor, device) {
        (0x8086, 0x100E) => String::from("Intel PRO/1000 MT (e1000)"),
        (0x8086, 0x100F) | (0x8086, 0x1004) => String::from("Intel PRO/1000 (e1000)"),
        (0x10EC, 0x8168) => String::from("Realtek RTL8111/8168"),
        (0x10EC, 0x2600) => String::from("Killer E2600 Gigabit"),
        (0x10EC, 0x8139) => String::from("Realtek RTL8139"),
        (0x1AF4, 0x1000) | (0x1AF4, 0x1041) => String::from("VirtIO Network"),
        _ => format!("Ethernet {:04x}:{:04x}", vendor, device),
    }
}

/// Every network adapter on the PCI bus, with whether OrbytOS can drive it.
pub fn adapters() -> Vec<Adapter> {
    let e1000_ready = net::e1000::is_ready();
    let e1000_link = net::e1000::link_up();
    let mut out = Vec::new();
    for d in pci::devices() {
        if d.class_code != 0x02 {
            continue;
        }
        if let Some(name) = wireless_name(d.vendor_id, d.device_id) {
            out.push(Adapter {
                kind: AdapterKind::Wireless,
                name: String::from(name),
                pci_id: (d.vendor_id, d.device_id),
                driver: false,
                link_up: false,
            });
        } else if d.subclass == 0x80 {
            // "Other network controller": on PCs this is almost always Wi-Fi.
            out.push(Adapter {
                kind: AdapterKind::Wireless,
                name: format!("Wi-Fi {:04x}:{:04x}", d.vendor_id, d.device_id),
                pci_id: (d.vendor_id, d.device_id),
                driver: false,
                link_up: false,
            });
        } else {
            let is_e1000 = d.vendor_id == 0x8086 && matches!(d.device_id, 0x100E | 0x100F | 0x1004);
            out.push(Adapter {
                kind: AdapterKind::Ethernet,
                name: ethernet_name(d.vendor_id, d.device_id),
                pci_id: (d.vendor_id, d.device_id),
                driver: is_e1000 && e1000_ready,
                link_up: is_e1000 && e1000_link,
            });
        }
    }
    out
}

pub fn wireless_adapter() -> Option<Adapter> {
    adapters().into_iter().find(|a| a.kind == AdapterKind::Wireless)
}

pub fn wired_adapter() -> Option<Adapter> {
    adapters().into_iter().find(|a| a.kind == AdapterKind::Ethernet)
}

/// True when some adapter with a working driver has link.
pub fn online() -> bool {
    adapters().iter().any(|a| a.driver && a.link_up)
}

/// USB host controllers present (Bluetooth on PCs hangs off one of these).
pub fn usb_controllers() -> usize {
    pci::devices()
        .iter()
        .filter(|d| d.class_code == 0x0C && d.subclass == 0x03)
        .count()
}

pub fn ip_string() -> String {
    net::format_ip(net::guest_ip())
}
