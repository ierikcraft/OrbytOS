//! Real network hardware detection (PCI scan), so the UI only shows what the machine actually has.
//!
//! Wired Ethernet (Intel, Realtek, and USB adapters or phones) has working kernel drivers.
//! Most Intel, Realtek, MediaTek and Qualcomm Wi-Fi cards have a driver too; the other wireless
//! chips are identified by their PCI IDs and reported as "detected, no driver".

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
        (0x10EC, 0xD723) => "Realtek RTL8723DE",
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
        (0x8086, _) => format!("Intel Ethernet ({:04x})", device),
        (0x10EC, 0x8168) | (0x10EC, 0x8161) | (0x10EC, 0x8162) => String::from("Realtek RTL8111/8168"),
        (0x10EC, 0x8169) | (0x10EC, 0x8167) => String::from("Realtek RTL8169 Gigabit"),
        (0x10EC, 0x8136) => String::from("Realtek RTL810xE Fast Ethernet"),
        (0x10EC, 0x2502) | (0x10EC, 0x2600) => String::from("Killer E2500/E2600 Gigabit"),
        (0x10EC, 0x8125) | (0x10EC, 0x3000) => String::from("Realtek RTL8125 2.5GbE"),
        (0x10EC, 0x8139) => String::from("Realtek RTL8139"),
        (0x1AF4, 0x1000) | (0x1AF4, 0x1041) => String::from("VirtIO Network"),
        _ => format!("Ethernet {:04x}:{:04x}", vendor, device),
    }
}

/// Every network adapter on the PCI bus, with whether OrbytOS can drive it.
pub fn adapters() -> Vec<Adapter> {
    // OrbytOS Web: the cloud PC's only adapter is its connection through OreoCloud.
    #[cfg(target_arch = "wasm32")]
    if net::is_ready() {
        return alloc::vec![Adapter {
            kind: AdapterKind::Ethernet,
            name: String::from("Red de OreoCloud"),
            pci_id: (0, 0),
            driver: true,
            link_up: true,
        }];
    }
    let mut out = Vec::new();
    for d in pci::devices() {
        if d.class_code != 0x02 {
            continue;
        }
        if let Some(name) = wireless_name(d.vendor_id, d.device_id) {
            let driver = net::wifi::known(d.vendor_id, d.device_id);
            out.push(Adapter {
                kind: AdapterKind::Wireless,
                name: String::from(name),
                pci_id: (d.vendor_id, d.device_id),
                driver,
                link_up: driver && net::wifi::link_up(),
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
            let link = net::e1000::wired(d.vendor_id, d.device_id);
            out.push(Adapter {
                kind: AdapterKind::Ethernet,
                name: ethernet_name(d.vendor_id, d.device_id),
                pci_id: (d.vendor_id, d.device_id),
                driver: link.is_some(),
                link_up: link == Some(true),
            });
        }
    }
    if net::other::is_ready() {
        let id = net::other::ids();
        if let Some(a) = out.iter_mut().find(|a| a.pci_id == id) {
            a.name = String::from(net::other::chip_name());
            a.driver = true;
            a.link_up = net::other::link_up();
        }
    }
    if orbyt_kernel::usb::net::is_ready() {
        let id = orbyt_kernel::usb::net::ids();
        out.insert(0, Adapter {
            kind: AdapterKind::Ethernet,
            name: String::from(orbyt_kernel::usb::net::kind_name()),
            pci_id: id,
            driver: true,
            link_up: orbyt_kernel::usb::net::link_up(),
        });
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
