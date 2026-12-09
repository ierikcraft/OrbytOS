//! Realtek RTL8169 / RTL8111 / RTL8168 / RTL810x Ethernet driver (polled, no interrupts).
//!
//! These "r8169-family" chips are on most consumer motherboards and many laptops. They
//! share one programming model: a MMIO register window, and RX/TX rings of 16-byte
//! descriptors {opts1, opts2, buffer address} that the card owns while bit 31 (OWN) is set.
//! Reached through `e1000::*`, which forwards here when there is no Intel card.

use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use crate::memory::SpinLock;
use crate::{pci, timer};

const REALTEK: u16 = 0x10EC;
/// 8168/8111 (PCIe gigabit), 8161 (8111 variants), 8136 (810x fast ethernet), 8169/8167
/// (PCI gigabit), 8162 (8111KB).
const IDS: [u16; 6] = [0x8168, 0x8161, 0x8162, 0x8136, 0x8169, 0x8167];

const IDR0: usize = 0x00;
const MAR0: usize = 0x08;
const TNPDS_LO: usize = 0x20;
const TNPDS_HI: usize = 0x24;
const CHIPCMD: usize = 0x37;
const TXPOLL: usize = 0x38;
const IMR: usize = 0x3C;
const ISR: usize = 0x3E;
const TXCFG: usize = 0x40;
const RXCFG: usize = 0x44;
const CFG9346: usize = 0x50;
const PHYAR: usize = 0x60;
const PHYSTATUS: usize = 0x6C;
const GPHY_OCP: usize = 0xB8;
const RXMAXSIZE: usize = 0xDA;
const RDSAR_LO: usize = 0xE4;
const RDSAR_HI: usize = 0xE8;
const MTPS: usize = 0xEC;
const MISC: usize = 0xF0;

const CMD_RST: u8 = 0x10;
const CMD_RE: u8 = 0x08;
const CMD_TE: u8 = 0x04;
const TXPOLL_NPQ: u8 = 0x40;
const RXDV_GATED_EN: u32 = 1 << 19;

const OWN: u32 = 1 << 31;
const EOR: u32 = 1 << 30;
const FS: u32 = 1 << 29;
const LS: u32 = 1 << 28;
const RX_RES: u32 = 1 << 21;

const NUM_RX: usize = 64;
const NUM_TX: usize = 32;
const BUF: usize = 2048;

#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    opts1: u32,
    opts2: u32,
    addr: u64,
}

impl Desc {
    const fn zero() -> Self {
        Desc { opts1: 0, opts2: 0, addr: 0 }
    }
}

#[repr(C, align(256))]
struct Ring<const N: usize>([Desc; N]);
#[repr(C, align(256))]
struct Bufs<const N: usize>([[u8; BUF]; N]);

static mut RX_RING: Ring<NUM_RX> = Ring([Desc::zero(); NUM_RX]);
static mut TX_RING: Ring<NUM_TX> = Ring([Desc::zero(); NUM_TX]);
static mut RX_BUFS: Bufs<NUM_RX> = Bufs([[0; BUF]; NUM_RX]);
static mut TX_BUFS: Bufs<NUM_TX> = Bufs([[0; BUF]; NUM_TX]);

#[derive(Clone, Copy, PartialEq)]
enum PhyAccess {
    None,
    Phyar,
    Ocp,
}

struct State {
    ready: bool,
    base: usize,
    mac: [u8; 6],
    rx_cur: usize,
    tx_cur: usize,
    tx_packets: u64,
    rx_packets: u64,
    device_id: u16,
    phy: PhyAccess,
}

static NIC: SpinLock<State> = SpinLock::new(State {
    ready: false,
    base: 0,
    mac: [0; 6],
    rx_cur: 0,
    tx_cur: 0,
    tx_packets: 0,
    rx_packets: 0,
    device_id: 0,
    phy: PhyAccess::None,
});

impl State {
    unsafe fn r8(&self, o: usize) -> u8 {
        read_volatile((self.base + o) as *const u8)
    }
    unsafe fn r16(&self, o: usize) -> u16 {
        read_volatile((self.base + o) as *const u16)
    }
    unsafe fn r32(&self, o: usize) -> u32 {
        read_volatile((self.base + o) as *const u32)
    }
    unsafe fn w8(&self, o: usize, v: u8) {
        write_volatile((self.base + o) as *mut u8, v)
    }
    unsafe fn w16(&self, o: usize, v: u16) {
        write_volatile((self.base + o) as *mut u16, v)
    }
    unsafe fn w32(&self, o: usize, v: u32) {
        write_volatile((self.base + o) as *mut u32, v)
    }

    /// Classic MII access through PHYAR (up to RTL8168f).
    unsafe fn phyar_read(&self, reg: u8) -> Option<u16> {
        self.w32(PHYAR, ((reg as u32) & 0x1F) << 16);
        for _ in 0..2000 {
            let v = self.r32(PHYAR);
            if v & (1 << 31) != 0 {
                return Some(v as u16);
            }
            spin_us(25);
        }
        None
    }
    unsafe fn phyar_write(&self, reg: u8, val: u16) {
        self.w32(PHYAR, (1 << 31) | (((reg as u32) & 0x1F) << 16) | val as u32);
        for _ in 0..2000 {
            if self.r32(PHYAR) & (1 << 31) == 0 {
                break;
            }
            spin_us(25);
        }
    }

    /// RTL8168g and newer: standard PHY registers through the OCP window at 0xA400.
    unsafe fn ocp_read(&self, reg: u8) -> Option<u16> {
        let addr = 0xA400u32 + reg as u32 * 2;
        self.w32(GPHY_OCP, addr << 15);
        for _ in 0..2000 {
            let v = self.r32(GPHY_OCP);
            if v & (1 << 31) != 0 {
                return Some(v as u16);
            }
            spin_us(25);
        }
        None
    }
    unsafe fn ocp_write(&self, reg: u8, val: u16) {
        let addr = 0xA400u32 + reg as u32 * 2;
        self.w32(GPHY_OCP, (1 << 31) | (addr << 15) | val as u32);
        for _ in 0..2000 {
            if self.r32(GPHY_OCP) & (1 << 31) == 0 {
                break;
            }
            spin_us(25);
        }
    }

    unsafe fn mdio_read(&self, reg: u8) -> Option<u16> {
        match self.phy {
            PhyAccess::Phyar => self.phyar_read(reg),
            PhyAccess::Ocp => self.ocp_read(reg),
            PhyAccess::None => None,
        }
    }
    unsafe fn mdio_write(&self, reg: u8, val: u16) {
        match self.phy {
            PhyAccess::Phyar => self.phyar_write(reg, val),
            PhyAccess::Ocp => self.ocp_write(reg, val),
            PhyAccess::None => {}
        }
    }

    /// Finds how this chip reaches its PHY: Realtek PHYs report PHYID1 = 0x001C.
    unsafe fn detect_phy(&mut self) {
        if self.phyar_read(2) == Some(0x001C) {
            self.phy = PhyAccess::Phyar;
        } else if self.ocp_read(2) == Some(0x001C) {
            self.phy = PhyAccess::Ocp;
        }
    }

    /// Powers the PHY up (firmware often leaves it down) and restarts autonegotiation.
    unsafe fn phy_up(&self) {
        let Some(bmcr) = self.mdio_read(0) else { return };
        const PDOWN: u16 = 1 << 11;
        const ANEN: u16 = 1 << 12;
        const RESTART: u16 = 1 << 9;
        self.mdio_write(0, (bmcr & !PDOWN) | ANEN | RESTART);
    }
}

fn spin_us(us: u64) {
    let start = crate::io::rdtsc();
    while crate::io::rdtsc().wrapping_sub(start) < us * 3000 {
        core::hint::spin_loop();
    }
}

/// First memory BAR of the device (r8169 chips also have an I/O BAR, often unassigned on
/// modern machines; MMIO always works).
fn mmio_bar(d: &pci::PciDevice) -> u64 {
    let mut i = 0u8;
    while i < 6 {
        let off = 0x10 + i * 4;
        let lo = unsafe { pci::read_config(d.bus, d.slot, d.func, off) };
        if lo & 1 == 0 && lo & !0xF != 0 {
            let mut base = (lo & !0xF) as u64;
            if lo & 0x6 == 0x4 && i < 5 {
                base |= (unsafe { pci::read_config(d.bus, d.slot, d.func, off + 4) } as u64) << 32;
            }
            return base;
        }
        i += if lo & 1 == 0 && lo & 0x6 == 0x4 { 2 } else { 1 };
    }
    0
}

pub fn chip_name() -> &'static str {
    match NIC.lock().device_id {
        0x8136 => "Realtek RTL810x",
        0x8169 | 0x8167 => "Realtek RTL8169",
        _ => "Realtek RTL8111/8168",
    }
}

pub fn init() -> bool {
    let devs = pci::devices();
    let Some(d) = devs.iter().find(|d| d.vendor_id == REALTEK && IDS.contains(&d.device_id)) else {
        return false;
    };
    let base = mmio_bar(d);
    if base == 0 || (crate::paging::is_ready() && !crate::paging::is_mapped(base)) {
        crate::serial_println!("[WARN] Realtek {:04x}: BAR MMIO {:#x} no usable", d.device_id, base);
        return false;
    }
    pci::enable_bus_master_mmio(d);

    let mut n = NIC.lock();
    n.base = base as usize;
    n.device_id = d.device_id;
    let gigabit_pcie = matches!(d.device_id, 0x8168 | 0x8161 | 0x8162);
    unsafe {
        n.w16(IMR, 0);
        n.w8(CHIPCMD, CMD_RST);
        let mut ok = false;
        for _ in 0..1000 {
            if n.r8(CHIPCMD) & CMD_RST == 0 {
                ok = true;
                break;
            }
            spin_us(100);
        }
        if !ok {
            crate::serial_println!("[WARN] Realtek: el reset no terminó");
            return false;
        }

        for i in 0..6 {
            n.mac[i] = n.r8(IDR0 + i);
        }

        n.w8(CFG9346, 0xC0); // unlock config registers
        if gigabit_pcie {
            // RTL8168g+: the firmware may leave RX gated; it drops every frame until cleared.
            let misc = n.r32(MISC);
            n.w32(MISC, misc & !RXDV_GATED_EN);
        }
        n.w16(RXMAXSIZE, BUF as u16);
        n.w8(MTPS, 0x3F);

        let rx = (*addr_of_mut!(RX_RING)).0.as_mut_ptr();
        let rxb = (*addr_of_mut!(RX_BUFS)).0.as_mut_ptr();
        for i in 0..NUM_RX {
            let eor = if i == NUM_RX - 1 { EOR } else { 0 };
            write_volatile(rx.add(i), Desc { opts1: OWN | eor | BUF as u32, opts2: 0, addr: rxb.add(i) as u64 });
        }
        let tx = (*addr_of_mut!(TX_RING)).0.as_mut_ptr();
        let txb = (*addr_of_mut!(TX_BUFS)).0.as_mut_ptr();
        for i in 0..NUM_TX {
            let eor = if i == NUM_TX - 1 { EOR } else { 0 };
            write_volatile(tx.add(i), Desc { opts1: eor, opts2: 0, addr: txb.add(i) as u64 });
        }
        fence(Ordering::SeqCst);
        n.w32(TNPDS_HI, ((tx as u64) >> 32) as u32);
        n.w32(TNPDS_LO, tx as u64 as u32);
        n.w32(RDSAR_HI, ((rx as u64) >> 32) as u32);
        n.w32(RDSAR_LO, rx as u64 as u32);
        n.rx_cur = 0;
        n.tx_cur = 0;

        // TE must be on before TxConfig on the older chips.
        n.w8(CHIPCMD, CMD_TE | CMD_RE);
        n.w32(TXCFG, (3 << 24) | (7 << 8)); // normal inter-frame gap, unlimited DMA burst
        let accept = (1 << 3) | (1 << 2) | (1 << 1); // broadcast, multicast, own MAC
        let rxcfg = if gigabit_pcie || d.device_id == 0x8136 {
            (1 << 15) | (1 << 14) | (7 << 8) // RX128_INT_EN | RX_MULTI_EN | DMA burst
        } else {
            (7 << 13) | (7 << 8) // no FIFO threshold, DMA burst
        };
        n.w32(RXCFG, rxcfg | accept);
        n.w32(MAR0, 0xFFFF_FFFF);
        n.w32(MAR0 + 4, 0xFFFF_FFFF);
        n.w16(ISR, 0xFFFF);
        n.w8(CFG9346, 0x00);

        n.detect_phy();
        if n.r8(PHYSTATUS) & 0x02 == 0 {
            n.phy_up();
        }
        n.ready = true;
    }
    let phy = match n.phy {
        PhyAccess::Phyar => "MII",
        PhyAccess::Ocp => "OCP",
        PhyAccess::None => "sin acceso",
    };
    crate::serial_println!(
        "[OK] Realtek {:04x} (XID {:03x}) PHY {}",
        n.device_id,
        unsafe { (n.r32(TXCFG) >> 20) & 0xFCF },
        phy
    );
    drop(n);
    timer::sleep_ms(1);
    true
}

pub fn is_ready() -> bool {
    NIC.lock().ready
}

pub fn link_up() -> bool {
    let n = NIC.lock();
    n.ready && unsafe { n.r8(PHYSTATUS) & 0x02 != 0 }
}

pub fn mac_addr() -> [u8; 6] {
    NIC.lock().mac
}

pub fn stats() -> (u64, u64, u16, usize) {
    let n = NIC.lock();
    (n.tx_packets, n.rx_packets, n.device_id, n.base)
}

pub fn send_frame(data: &[u8]) -> bool {
    if data.is_empty() || data.len() > 1518 {
        return false;
    }
    let mut n = NIC.lock();
    if !n.ready {
        return false;
    }
    let cur = n.tx_cur;
    unsafe {
        let d = (*addr_of_mut!(TX_RING)).0.as_mut_ptr().add(cur);
        let mut spins = 0u32;
        while read_volatile(d).opts1 & OWN != 0 {
            spins += 1;
            if spins > 200_000 {
                return false;
            }
            core::hint::spin_loop();
        }
        let buf = (*addr_of_mut!(TX_BUFS)).0.as_mut_ptr().add(cur) as *mut u8;
        core::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
        // Some chips do not pad short frames themselves.
        let len = data.len().max(60);
        if len > data.len() {
            core::ptr::write_bytes(buf.add(data.len()), 0, len - data.len());
        }
        let eor = if cur == NUM_TX - 1 { EOR } else { 0 };
        let addr = buf as u64;
        write_volatile(d, Desc { opts1: eor | FS | LS | len as u32, opts2: 0, addr });
        fence(Ordering::SeqCst);
        // OWN last, so the card never sees a half-written descriptor.
        write_volatile(d, Desc { opts1: OWN | eor | FS | LS | len as u32, opts2: 0, addr });
        fence(Ordering::SeqCst);
        n.w8(TXPOLL, TXPOLL_NPQ);
        n.tx_cur = (cur + 1) % NUM_TX;
        n.tx_packets = n.tx_packets.wrapping_add(1);
        let mut w = 0u32;
        while read_volatile(d).opts1 & OWN != 0 && w < 200_000 {
            w += 1;
            core::hint::spin_loop();
        }
    }
    true
}

pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut n = NIC.lock();
    if !n.ready {
        return None;
    }
    let cur = n.rx_cur;
    unsafe {
        let d = (*addr_of_mut!(RX_RING)).0.as_mut_ptr().add(cur);
        fence(Ordering::SeqCst);
        let desc = read_volatile(d);
        if desc.opts1 & OWN != 0 {
            return None;
        }
        let whole = desc.opts1 & (FS | LS) == (FS | LS);
        let len = (desc.opts1 & 0x3FFF) as usize;
        let got = if whole && desc.opts1 & RX_RES == 0 && len > 4 && len <= BUF {
            let len = (len - 4).min(out.len()); // drop the CRC
            let buf = (*addr_of_mut!(RX_BUFS)).0.as_ptr().add(cur) as *const u8;
            core::ptr::copy_nonoverlapping(buf, out.as_mut_ptr(), len);
            Some(len)
        } else {
            None
        };
        let eor = if cur == NUM_RX - 1 { EOR } else { 0 };
        write_volatile(d, Desc { opts1: OWN | eor | BUF as u32, opts2: 0, addr: desc.addr });
        fence(Ordering::SeqCst);
        n.rx_cur = (cur + 1) % NUM_RX;
        if got.is_some() {
            n.rx_packets = n.rx_packets.wrapping_add(1);
        }
        // Clear RX status bits (no interrupts are used, but some chips stall on RX overflow
        // until RxOverflow / RxFIFOOver are acknowledged).
        let isr = n.r16(ISR);
        if isr != 0 {
            n.w16(ISR, isr);
        }
        got
    }
}
