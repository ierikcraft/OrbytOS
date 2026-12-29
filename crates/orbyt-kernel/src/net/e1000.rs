//! Network card driver front: Intel e1000 family (classic 8254x/8257x and the PCH-integrated
//! 82577..I219 found on most Intel desktop and laptop boards). When no Intel card is there,
//! every public function forwards to the Realtek RTL8111/8168 driver (`rtl8169.rs`), so the
//! rest of the network stack keeps calling `e1000::*`.

use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU8, Ordering, fence};

use crate::memory::SpinLock;
use crate::pci;
use crate::timer;

const INTEL_VENDOR_ID: u16 = 0x8086;
/// Classic discrete/emulated e1000 and e1000e cards (82540EM, 82545EM, 82574L, 82571...).
const E1000_DEV_IDS: [u16; 50] = [
    0x1008, 0x100C, 0x1015, 0x1016, 0x1017, 0x101E, 0x1012, 0x1013, 0x1014, 0x1018, 0x1019,
    0x101D, 0x1027, 0x1028, 0x1077, 0x1078, 0x107A, 0x107B, 0x108A, 0x1099, 0x10B5,
    0x105F, 0x1060, 0x10A4, 0x10BC, 0x107D, 0x107E, 0x107F, 0x108B, 0x108C, 0x10F6, 0x150C, 0x1096, 0x10BA,
    0x100E, 0x100F, 0x1004, 0x1000, 0x1001, 0x1010, 0x1011, 0x1026, 0x1075, 0x1076, 0x1079,
    0x107C, 0x10D3, 0x105E, 0x10B9, 0x109A,
];
/// LAN controllers built into the Intel PCH (82577/8/9, I217, I218, I219-LM/V 1..25).
const PCH_DEV_IDS: [u16; 70] = [
    0x10EA, 0x10EB, 0x10EF, 0x10F0, 0x1502, 0x1503, 0x153A, 0x153B, 0x155A, 0x1559, 0x15A0,
    0x15A1, 0x15A2, 0x15A3, 0x156F, 0x1570, 0x15B7, 0x15B8, 0x15B9, 0x15BB, 0x15BC, 0x15BD,
    0x15BE, 0x15D6, 0x15D7, 0x15D8, 0x15DF, 0x15E0, 0x15E1, 0x15E2, 0x15E3, 0x15F4, 0x15F5,
    0x15F9, 0x15FA, 0x15FB, 0x15FC, 0x0D4C, 0x0D4D, 0x0D4E, 0x0D4F, 0x0D53, 0x0D55, 0x0DC5,
    0x0DC6, 0x0DC7, 0x0DC8, 0x1A1C, 0x1A1D, 0x1A1E, 0x1A1F, 0x550A, 0x550B, 0x550C, 0x550D,
    0x550E, 0x550F, 0x5510, 0x5511, 0x57A0, 0x57A1, 0x57B3, 0x57B4, 0x57B5, 0x57B6, 0x57B7,
    0x57B8, 0x57B9, 0x57BA, 0x57BB,
];

const DRV_NONE: u8 = 0;
const DRV_INTEL: u8 = 1;
const DRV_RTL: u8 = 2;
const DRV_USB: u8 = 3;
const DRV_OTHER: u8 = 4;
const DRV_WIFI: u8 = 5;
static DRIVER: AtomicU8 = AtomicU8::new(DRV_NONE);

#[inline]
fn rtl() -> bool {
    DRIVER.load(Ordering::Relaxed) == DRV_RTL
}

#[inline]
fn other() -> bool {
    DRIVER.load(Ordering::Relaxed) == DRV_OTHER
}

#[inline]
fn usb() -> bool {
    DRIVER.load(Ordering::Relaxed) == DRV_USB
}

#[inline]
fn wifi() -> bool {
    DRIVER.load(Ordering::Relaxed) == DRV_WIFI
}

/// Chooses the card to use: the current one while it has a cable, else any other that does.
/// Called when USB adapters come and go, and now and then. True if the card changed.
pub fn reselect() -> bool {
    let cur = DRIVER.load(Ordering::Relaxed);
    let link = |d: u8| match d {
        DRV_INTEL => intel_link(),
        DRV_RTL => super::rtl8169::link_up(),
        DRV_OTHER => super::other::link_up(),
        DRV_USB => crate::usb::net::link_up(),
        DRV_WIFI => super::wifi::link_up(),
        _ => false,
    };
    let ready = |d: u8| match d {
        DRV_INTEL => E1000.lock().ready,
        DRV_RTL => super::rtl8169::is_ready(),
        DRV_OTHER => super::other::is_ready(),
        DRV_USB => crate::usb::net::is_ready(),
        DRV_WIFI => super::wifi::is_ready(),
        _ => false,
    };
    // A cable is better than the Wi-Fi.
    if cur != DRV_WIFI && link(cur) {
        return false;
    }
    let all = [DRV_INTEL, DRV_RTL, DRV_OTHER, DRV_USB, DRV_WIFI];
    let new = all.into_iter().find(|&d| link(d)).unwrap_or_else(|| {
        if ready(cur) { cur } else { all.into_iter().find(|&d| ready(d)).unwrap_or(DRV_NONE) }
    });
    DRIVER.store(new, Ordering::Relaxed);
    new != cur
}

/// Something was just plugged in: the network goes through another card, or the cable of the
/// same one is back. Asked from the desktop loop every now and then.
pub fn plugged() -> bool {
    static LAST: AtomicU8 = AtomicU8::new(0xFF);
    reselect();
    let now = if link_up() { DRIVER.load(Ordering::Relaxed) } else { 0 };
    let last = LAST.swap(now, Ordering::Relaxed);
    now != 0 && last != 0xFF && last != now
}

/// Intel I210/I211/I350/82576... (Linux: igb) and I225/I226 (igc). They keep the e1000
/// registers and its descriptors; their queues have to be switched on one by one.
const SERVER_DEV_IDS: [u16; 47] = [
    0x10A7, 0x10A9, 0x10D6, 0x10C9, 0x10E6, 0x10E7, 0x10E8, 0x1526, 0x150A, 0x150D, 0x1518,
    0x150E, 0x150F, 0x1510, 0x1511, 0x1516, 0x1527, 0x1521, 0x1522, 0x1523, 0x1524, 0x1F40,
    0x1F41, 0x1F45, 0x1533, 0x1536, 0x1537, 0x1538, 0x157B, 0x157C, 0x1539, 0x15F2, 0x15F3,
    0x15F7, 0x15F8, 0x3100, 0x3101, 0x3102, 0x5502, 0x0D9F, 0x125B, 0x125C, 0x125D, 0x125E,
    0x125F, 0x5503, 0x1546,
];
const REG_RXDCTL0: usize = 0x2828;
const DCTL_ENABLE: u32 = 1 << 25;

/// LAN of the Intel PCH: by ID, or by its fixed place on bus 0 (00:19.0 up to I218,
/// 00:1F.6 from I219 on).
fn is_pch(d: &pci::PciDevice) -> bool {
    PCH_DEV_IDS.contains(&d.device_id)
        || (d.bus == 0 && ((d.slot == 0x1F && d.func == 6) || (d.slot == 0x19 && d.func == 0)))
}

/// I219 and newer (Sunrise Point+), which need a few extra settings to not hang.
fn is_spt(d: &pci::PciDevice) -> bool {
    (d.bus == 0 && d.slot == 0x1F && d.func == 6)
        || (PCH_DEV_IDS.contains(&d.device_id) && !matches!(d.device_id,
            0x10EA | 0x10EB | 0x10EF | 0x10F0 | 0x1502 | 0x1503 | 0x153A | 0x153B | 0x155A
            | 0x1559 | 0x15A0 | 0x15A1 | 0x15A2 | 0x15A3))
}

// e1000 MMIO Register Offsets
const REG_CTRL: usize = 0x0000;
const REG_STATUS: usize = 0x0008;
const REG_EERD: usize = 0x0014;
const REG_CTRL_EXT: usize = 0x0018;
const REG_FEXTNVM3: usize = 0x003C;
const REG_IOSFPC: usize = 0x0F28;
const REG_TXDCTL0: usize = 0x3828;
const REG_TARC0: usize = 0x3840;
const REG_H2ME: usize = 0x5B50;
const REG_FWSM: usize = 0x5B54;
const REG_ICR: usize = 0x00C0;
const REG_IMC: usize = 0x00D8;
const REG_RCTL: usize = 0x0100;
const REG_TCTL: usize = 0x0400;
const REG_TIPG: usize = 0x0410;
const REG_RDBAL: usize = 0x2800;
const REG_RDBAH: usize = 0x2804;
const REG_RDLEN: usize = 0x2808;
const REG_RDH: usize = 0x2810;
const REG_RDT: usize = 0x2818;
const REG_TDBAL: usize = 0x3800;
const REG_TDBAH: usize = 0x3804;
const REG_TDLEN: usize = 0x3808;
const REG_TDH: usize = 0x3810;
const REG_TDT: usize = 0x3818;
const REG_MTA: usize = 0x5200;
const REG_RAL0: usize = 0x5400;
const REG_RAH0: usize = 0x5404;

// Control / Status flags
const CTRL_FD: u32 = 1 << 0;
const CTRL_LRST: u32 = 1 << 3;
const CTRL_ASDE: u32 = 1 << 5;
const CTRL_SLU: u32 = 1 << 6;
const CTRL_ILOS: u32 = 1 << 7;
const CTRL_LANPHYPC_OVERRIDE: u32 = 1 << 16;
const CTRL_LANPHYPC_VALUE: u32 = 1 << 17;
const CTRL_RST: u32 = 1 << 26;
const CTRL_EXT_LPCD: u32 = 1 << 2;
const CTRL_EXT_FORCE_SMBUS: u32 = 1 << 11;
const STATUS_LAN_INIT_DONE: u32 = 1 << 9;
const FWSM_RSPCIPHY: u32 = 1 << 6;
const FWSM_ULP_CFG_DONE: u32 = 1 << 10;
const FWSM_FW_VALID: u32 = 1 << 15;
const H2ME_ULP: u32 = 1 << 11;
const H2ME_ENFORCE_SETTINGS: u32 = 1 << 12;
const CTRL_PHY_RST: u32 = 1 << 31;

const RCTL_EN: u32 = 1 << 1;
const RCTL_SBP: u32 = 1 << 2;
const RCTL_MPE: u32 = 1 << 4;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;

const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const TCTL_CT_VAL: u32 = 0x10 << 4;
const TCTL_COLD_VAL: u32 = 0x40 << 12;

const RX_STA_DD: u8 = 1 << 0;
const TX_CMD_EOP: u8 = 1 << 0;
const TX_CMD_IFCS: u8 = 1 << 1;
const TX_CMD_RS: u8 = 1 << 3;
const TX_STA_DD: u8 = 1 << 0;

/// Receive descriptors. Several downloads at once (a page's stylesheets, scripts and
/// images) each have up to a 64 KiB window in flight; 512 frames hold about 750 KB, so a
/// burst is not dropped while the threads that read it wait for their time slice.
const NUM_RX_DESC: usize = 512;
const NUM_TX_DESC: usize = 64;
const PKT_BUF_SIZE: usize = 2048;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct RxDesc {
    addr: u64,
    length: u16,
    checksum: u16,
    status: u8,
    errors: u8,
    special: u16,
}

impl RxDesc {
    const fn zero() -> Self {
        Self {
            addr: 0,
            length: 0,
            checksum: 0,
            status: 0,
            errors: 0,
            special: 0,
        }
    }
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct TxDesc {
    addr: u64,
    length: u16,
    cso: u8,
    cmd: u8,
    status: u8,
    css: u8,
    special: u16,
}

impl TxDesc {
    const fn zero() -> Self {
        Self {
            addr: 0,
            length: 0,
            cso: 0,
            cmd: 0,
            status: 0,
            css: 0,
            special: 0,
        }
    }
}

#[repr(C, align(16))]
struct RxRing([RxDesc; NUM_RX_DESC]);

#[repr(C, align(16))]
struct TxRing([TxDesc; NUM_TX_DESC]);

#[repr(C, align(16))]
struct PacketPool<const N: usize>([[u8; PKT_BUF_SIZE]; N]);

static mut RX_RING: RxRing = RxRing([RxDesc::zero(); NUM_RX_DESC]);
static mut TX_RING: TxRing = TxRing([TxDesc::zero(); NUM_TX_DESC]);
static mut RX_BUFS: PacketPool<NUM_RX_DESC> = PacketPool([[0u8; PKT_BUF_SIZE]; NUM_RX_DESC]);
static mut TX_BUFS: PacketPool<NUM_TX_DESC> = PacketPool([[0u8; PKT_BUF_SIZE]; NUM_TX_DESC]);

struct E1000State {
    ready: bool,
    mmio_base: usize,
    mac: [u8; 6],
    rx_cur: usize,
    /// Last place read and not yet given back to the card.
    rx_free: Option<u32>,
    tx_cur: usize,
    tx_packets: u64,
    rx_packets: u64,
    device_id: u16,
    pch: bool,
    /// Descriptors in the form of the server family ("advanced").
    server: bool,
}

impl E1000State {
    const fn uninit() -> Self {
        Self {
            ready: false,
            mmio_base: 0,
            mac: [0; 6],
            rx_cur: 0,
            rx_free: None,
            tx_cur: 0,
            tx_packets: 0,
            rx_packets: 0,
            device_id: 0,
            pch: false,
            server: false,
        }
    }

    /// What the card says of a place, in the old form.
    unsafe fn arrived(&self, d: *const RxDesc) -> RxDesc {
        let mut v = read_volatile(d);
        if self.server {
            let note = read_volatile((d as *const u64).add(1));
            v.length = (note >> 32) as u16;
            v.status = note as u8;
            v.errors = (note >> 24) as u8;
        }
        v
    }

    #[inline]
    unsafe fn read_reg(&self, offset: usize) -> u32 {
        read_volatile((self.mmio_base + offset) as *const u32)
    }

    #[inline]
    unsafe fn write_reg(&self, offset: usize, val: u32) {
        write_volatile((self.mmio_base + offset) as *mut u32, val);
    }

    unsafe fn read_eeprom(&self, addr: u8) -> Option<u16> {
        self.write_reg(REG_EERD, ((addr as u32) << 8) | 1);
        for _ in 0..2000 {
            let val = self.read_reg(REG_EERD);
            if (val & (1 << 4)) != 0 {
                return Some((val >> 16) as u16);
            }
            core::hint::spin_loop();
        }
        None
    }

    /// RAL0/RAH0 as a MAC, if the address-valid bit is set and it looks real.
    unsafe fn rar_mac(&self) -> Option<[u8; 6]> {
        let ral = self.read_reg(REG_RAL0);
        let rah = self.read_reg(REG_RAH0);
        let mac = [
            ral as u8,
            (ral >> 8) as u8,
            (ral >> 16) as u8,
            (ral >> 24) as u8,
            rah as u8,
            (rah >> 8) as u8,
        ];
        (rah & 0x8000_0000 != 0 && mac != [0; 6] && mac != [0xFF; 6]).then_some(mac)
    }

    /// PCH LAN: brings the PHY out of SMBus / ultra-low-power mode, where firmware often
    /// leaves it (Linux: e1000_disable_ulp_lpt_lp + e1000_toggle_lanphypc_pch_lpt).
    unsafe fn pch_wake_phy(&self) {
        let fwsm = self.read_reg(REG_FWSM);
        if fwsm & FWSM_FW_VALID != 0 {
            // The management engine owns the PHY: ask it to undo ULP.
            let h2me = self.read_reg(REG_H2ME);
            self.write_reg(REG_H2ME, (h2me & !H2ME_ULP) | H2ME_ENFORCE_SETTINGS);
            for _ in 0..30 {
                if self.read_reg(REG_FWSM) & FWSM_ULP_CFG_DONE == 0 {
                    break;
                }
                timer::sleep_ms(10);
            }
            let h2me = self.read_reg(REG_H2ME);
            self.write_reg(REG_H2ME, h2me & !H2ME_ENFORCE_SETTINGS);
        }
        if fwsm & FWSM_RSPCIPHY == 0 {
            // PHY reset is blocked by firmware: leave the PHY as it is.
            return;
        }
        // Toggle LANPHYPC: power-cycles the PHY into PCIe (not SMBus) mode.
        let f3 = self.read_reg(REG_FEXTNVM3);
        self.write_reg(REG_FEXTNVM3, (f3 & !0x0C00_0000) | 0x0400_0000);
        let ctrl = self.read_reg(REG_CTRL);
        self.write_reg(REG_CTRL, (ctrl | CTRL_LANPHYPC_OVERRIDE) & !CTRL_LANPHYPC_VALUE);
        let _ = self.read_reg(REG_STATUS);
        timer::sleep_ms(1);
        self.write_reg(REG_CTRL, ctrl & !(CTRL_LANPHYPC_OVERRIDE | CTRL_LANPHYPC_VALUE));
        let _ = self.read_reg(REG_STATUS);
        for _ in 0..20 {
            if self.read_reg(REG_CTRL_EXT) & CTRL_EXT_LPCD != 0 {
                break;
            }
            timer::sleep_ms(5);
        }
        timer::sleep_ms(30);
        let ext = self.read_reg(REG_CTRL_EXT);
        self.write_reg(REG_CTRL_EXT, ext & !CTRL_EXT_FORCE_SMBUS);
    }

    unsafe fn read_mac(&self) -> [u8; 6] {
        if self.pch {
            // No EERD on the PCH (its NVM is SPI flash); the hardware loads RAR0 from it.
            if let Some(m) = self.rar_mac() {
                return m;
            }
        }
        if let (Some(w0), Some(w1), Some(w2)) = (
            self.read_eeprom(0),
            self.read_eeprom(1),
            self.read_eeprom(2),
        ) {
            let mac = [
                (w0 & 0xFF) as u8,
                (w0 >> 8) as u8,
                (w1 & 0xFF) as u8,
                (w1 >> 8) as u8,
                (w2 & 0xFF) as u8,
                (w2 >> 8) as u8,
            ];
            if mac != [0; 6] && mac != [0xFF; 6] {
                return mac;
            }
        }
        let ral = self.read_reg(REG_RAL0);
        let rah = self.read_reg(REG_RAH0);
        [
            (ral & 0xFF) as u8,
            ((ral >> 8) & 0xFF) as u8,
            ((ral >> 16) & 0xFF) as u8,
            ((ral >> 24) & 0xFF) as u8,
            (rah & 0xFF) as u8,
            ((rah >> 8) & 0xFF) as u8,
        ]
    }
}

static E1000: SpinLock<E1000State> = SpinLock::new(E1000State::uninit());

/// Probe PCI bus for an Intel e1000 compatible NIC and initialize DMA rings.
pub fn init() -> bool {
    // A board may have both; `reselect` moves to the one with a cable.
    let intel = init_intel();
    let rtl = super::rtl8169::init();
    let other = super::other::init();
    let first = if intel { DRV_INTEL } else if rtl { DRV_RTL } else if other { DRV_OTHER } else { DRV_NONE };
    DRIVER.store(first, Ordering::Relaxed);
    first != DRV_NONE
}

/// "Intel e1000", "Intel PCH (I219…)" or "Realtek RTL8111/8168".
pub fn driver_name() -> &'static str {
    match DRIVER.load(Ordering::Relaxed) {
        DRV_INTEL if E1000.lock().pch => "Intel PCH (82577..I219)",
        DRV_INTEL if SERVER_DEV_IDS.contains(&E1000.lock().device_id) => "Intel I210/I225 (igb/igc)",
        DRV_INTEL => "Intel e1000",
        DRV_USB => crate::usb::net::kind_name(),
        DRV_WIFI => super::wifi::chip_name(),
        DRV_RTL => super::rtl8169::chip_name(),
        DRV_OTHER => super::other::chip_name(),
        _ => "ninguna",
    }
}

pub fn vendor_id() -> u16 {
    if wifi() { super::wifi::ids().0 } else if usb() { crate::usb::net::ids().0 } else if other() { super::other::ids().0 } else if rtl() { 0x10EC } else { INTEL_VENDOR_ID }
}

fn init_intel() -> bool {
    let devs = pci::devices();
    let ethernet = |d: &&pci::PciDevice| d.class_code == 0x02 && d.subclass == 0x00;
    let Some(nic) = devs.iter().filter(ethernet).find(|d| {
        d.vendor_id == INTEL_VENDOR_ID && (E1000_DEV_IDS.contains(&d.device_id) || SERVER_DEV_IDS.contains(&d.device_id) || is_pch(d))
    }) else {
        for d in devs.iter().filter(ethernet).filter(|d| d.vendor_id == INTEL_VENDOR_ID && !super::cards::known(d)) {
            crate::serial_println!(
                "[INFO] Red Intel [8086:{:04x}] no soportada",
                d.device_id
            );
        }
        return false;
    };
    let pch = is_pch(nic);
    let spt = is_spt(nic);

    let server = SERVER_DEV_IDS.contains(&nic.device_id);
    let Some(bar0) = pci::open(nic, 0, 0x2_0000) else { return false };

    let mut nic_state = E1000.lock();
    nic_state.mmio_base = bar0 as usize;
    nic_state.device_id = nic.device_id;
    nic_state.pch = pch;
    nic_state.server = server;

    unsafe {
        // The address the firmware loaded, before the reset can lose it.
        let fw_mac = if pch || server { nic_state.rar_mac() } else { None };
        if pch {
            nic_state.pch_wake_phy();
        }

        // Disable interrupts and reset NIC
        nic_state.write_reg(REG_IMC, 0xFFFF_FFFF);
        let ctrl = nic_state.read_reg(REG_CTRL);
        nic_state.write_reg(REG_CTRL, ctrl | CTRL_RST);
        timer::sleep_ms(if pch { 20 } else { 12 });
        if pch {
            for _ in 0..30 {
                if nic_state.read_reg(REG_STATUS) & STATUS_LAN_INIT_DONE != 0 {
                    break;
                }
                timer::sleep_ms(5);
            }
            let st = nic_state.read_reg(REG_STATUS);
            nic_state.write_reg(REG_STATUS, st & !STATUS_LAN_INIT_DONE);
            let ext = nic_state.read_reg(REG_CTRL_EXT);
            nic_state.write_reg(REG_CTRL_EXT, ext & !CTRL_EXT_FORCE_SMBUS);
        }

        nic_state.write_reg(REG_IMC, 0xFFFF_FFFF);
        let _ = nic_state.read_reg(REG_ICR);

        // Configure Full Duplex + Auto-Speed + Set Link Up cleanly
        let ctrl_after = nic_state.read_reg(REG_CTRL);
        let cleaned = ctrl_after & !(CTRL_LRST | CTRL_ILOS | CTRL_PHY_RST);
        // On the server family bits 11 and 12 force speed and duplex, and ASDE is reserved.
        let up = if server { (cleaned & !(3 << 11 | CTRL_ASDE)) | CTRL_FD | CTRL_SLU } else { cleaned | CTRL_FD | CTRL_ASDE | CTRL_SLU };
        nic_state.write_reg(REG_CTRL, up);
        timer::sleep_ms(4);

        // Read and program MAC into RAL0/RAH0
        let mac = match fw_mac {
            Some(m) => m,
            None => nic_state.read_mac(),
        };
        nic_state.mac = mac;

        let ral = (mac[0] as u32)
            | ((mac[1] as u32) << 8)
            | ((mac[2] as u32) << 16)
            | ((mac[3] as u32) << 24);
        let rah = (mac[4] as u32) | ((mac[5] as u32) << 8) | 0x8000_0000;
        nic_state.write_reg(REG_RAL0, ral);
        nic_state.write_reg(REG_RAH0, rah);

        // Clear multicast table array
        for i in 0..128 {
            nic_state.write_reg(REG_MTA + i * 4, 0);
        }

        // Initialize RX descriptor ring
        let rx_descs_ptr = (*addr_of_mut!(RX_RING)).0.as_mut_ptr();
        let rx_bufs_ptr = (*addr_of_mut!(RX_BUFS)).0.as_mut_ptr();
        for i in 0..NUM_RX_DESC {
            let buf_addr = rx_bufs_ptr.add(i) as u64;
            write_volatile(
                rx_descs_ptr.add(i),
                RxDesc {
                    addr: buf_addr,
                    length: 0,
                    checksum: 0,
                    status: 0,
                    errors: 0,
                    special: 0,
                },
            );
        }
        let rx_ring_addr = rx_descs_ptr as u64;
        nic_state.write_reg(REG_RDBAL, rx_ring_addr as u32);
        nic_state.write_reg(REG_RDBAH, (rx_ring_addr >> 32) as u32);
        nic_state.write_reg(REG_RDLEN, (NUM_RX_DESC * core::mem::size_of::<RxDesc>()) as u32);
        nic_state.write_reg(REG_RDH, 0);
        nic_state.write_reg(REG_RDT, (NUM_RX_DESC - 1) as u32);
        nic_state.rx_cur = 0;
        nic_state.rx_free = None;

        // Initialize TX descriptor ring
        let tx_descs_ptr = (*addr_of_mut!(TX_RING)).0.as_mut_ptr();
        let tx_bufs_ptr = (*addr_of_mut!(TX_BUFS)).0.as_mut_ptr();
        for i in 0..NUM_TX_DESC {
            let buf_addr = tx_bufs_ptr.add(i) as u64;
            write_volatile(
                tx_descs_ptr.add(i),
                TxDesc {
                    addr: buf_addr,
                    length: 0,
                    cso: 0,
                    cmd: 0,
                    status: TX_STA_DD,
                    css: 0,
                    special: 0,
                },
            );
        }
        let tx_ring_addr = tx_descs_ptr as u64;
        nic_state.write_reg(REG_TDBAL, tx_ring_addr as u32);
        nic_state.write_reg(REG_TDBAH, (tx_ring_addr >> 32) as u32);
        nic_state.write_reg(REG_TDLEN, (NUM_TX_DESC * core::mem::size_of::<TxDesc>()) as u32);
        nic_state.write_reg(REG_TDH, 0);
        nic_state.write_reg(REG_TDT, 0);
        nic_state.tx_cur = 0;

        if pch {
            // Settings the PCH LAN needs (Linux e1000_initialize_hw_bits_ich8lan and
            // e1000_init_hw_ich8lan): descriptor write-back/prefetch and TARC bits.
            let txdctl = nic_state.read_reg(REG_TXDCTL0);
            nic_state.write_reg(
                REG_TXDCTL0,
                (txdctl & !0x003F_003F) | (1 << 22) | 0x0101_001F,
            );
            let tarc = nic_state.read_reg(REG_TARC0);
            let mut tarc = tarc | (1 << 23) | (1 << 24) | (1 << 26) | (1 << 27);
            if spt {
                // I219 errata: avoid transmit hangs (Linux e1000_configure_tx for SPT).
                tarc |= 3 << 28;
                let iosfpc = nic_state.read_reg(REG_IOSFPC);
                nic_state.write_reg(REG_IOSFPC, iosfpc | 0x0001_0000);
            }
            nic_state.write_reg(REG_TARC0, tarc);
        }

        fence(Ordering::SeqCst);

        // Enable Receiver & Transmitter
        nic_state.write_reg(
            REG_RCTL,
            RCTL_EN | RCTL_SBP | RCTL_MPE | RCTL_BAM | RCTL_SECRC,
        );
        nic_state.write_reg(REG_TIPG, 0x0060_200A);
        nic_state.write_reg(
            REG_TCTL,
            TCTL_EN | TCTL_PSP | TCTL_CT_VAL | TCTL_COLD_VAL,
        );

        if server {
            // Buffers of 2 KB, one per frame.
            nic_state.write_reg(0x280C, 1 << 25 | 2);
            for reg in [REG_RXDCTL0, REG_TXDCTL0] {
                let v = nic_state.read_reg(reg);
                nic_state.write_reg(reg, v | DCTL_ENABLE);
                for _ in 0..1_000_000 {
                    if nic_state.read_reg(reg) & DCTL_ENABLE != 0 {
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
            // The tail only counts once the queue runs.
            nic_state.write_reg(REG_RDT, (NUM_RX_DESC - 1) as u32);
            // Without a word from the cable part, it may be asleep: up, and agree on a speed.
            if nic_state.read_reg(REG_STATUS) & 2 == 0 {
                const MDIC: usize = 0x20;
                nic_state.write_reg(MDIC, 1 << 26 | 1 << 21 | 0x1200);
                for _ in 0..200 {
                    if nic_state.read_reg(MDIC) & (3 << 28) != 0 {
                        break;
                    }
                    super::wifi::delay_us(50);
                }
            }
        }
        nic_state.ready = true;
    }

    true
}

/// Whether a wired card of these has a driver running, and then whether it has a cable: also
/// when the network goes through another one.
pub fn wired(vendor: u16, device: u16) -> Option<bool> {
    let intel = {
        let nic = E1000.lock();
        nic.ready && (vendor, device) == (INTEL_VENDOR_ID, nic.device_id)
    };
    if intel {
        return Some(intel_link());
    }
    if super::other::is_ready() && super::other::ids() == (vendor, device) {
        return Some(super::other::link_up());
    }
    (super::rtl8169::is_ready() && device == super::rtl8169::stats().2).then(super::rtl8169::link_up)
}

/// Returns true if the e1000 NIC is initialized and ready.
pub fn is_ready() -> bool {
    if wifi() {
        return super::wifi::is_ready();
    }
    if usb() {
        return crate::usb::net::is_ready();
    }
    if other() {
        return super::other::is_ready();
    }
    if rtl() {
        return super::rtl8169::is_ready();
    }
    E1000.lock().ready
}

/// Returns true if the physical link bit in STATUS is active.
pub fn link_up() -> bool {
    match DRIVER.load(Ordering::Relaxed) {
        DRV_USB => crate::usb::net::link_up(),
        DRV_WIFI => super::wifi::link_up(),
        DRV_RTL => super::rtl8169::link_up(),
        DRV_OTHER => super::other::link_up(),
        _ => intel_link(),
    }
}

fn intel_link() -> bool {
    let nic = E1000.lock();
    if !nic.ready {
        return false;
    }
    unsafe { (nic.read_reg(REG_STATUS) & (1 << 1)) != 0 }
}

/// Returns the NIC MAC address.
pub fn mac_addr() -> [u8; 6] {
    if wifi() {
        return super::wifi::mac_addr();
    }
    if usb() {
        return crate::usb::net::mac_addr();
    }
    if other() {
        return super::other::mac_addr();
    }
    if rtl() {
        return super::rtl8169::mac_addr();
    }
    E1000.lock().mac
}

/// Returns (tx_packets, rx_packets, device_id, mmio_base).
pub fn stats() -> (u64, u64, u16, usize) {
    if wifi() {
        return super::wifi::stats();
    }
    if usb() {
        return crate::usb::net::stats();
    }
    if other() {
        return super::other::stats();
    }
    if rtl() {
        return super::rtl8169::stats();
    }
    let nic = E1000.lock();
    (nic.tx_packets, nic.rx_packets, nic.device_id, nic.mmio_base)
}

/// Frames the card dropped for lack of a free buffer since the last call.
pub fn missed() -> u32 {
    if rtl() || usb() || other() || wifi() {
        return 0;
    }
    let nic = E1000.lock();
    // MPC: cleared by reading it.
    if nic.ready { unsafe { nic.read_reg(0x4010) } } else { 0 }
}

/// Transmit a raw Ethernet frame (excluding Ethernet FCS).
pub fn send_frame(data: &[u8]) -> bool {
    if data.is_empty() || data.len() > 1518 {
        return false;
    }
    if wifi() {
        return super::wifi::send_frame(data);
    }
    if usb() {
        return crate::usb::net::send_frame(data);
    }
    if other() {
        return super::other::send_frame(data);
    }
    if rtl() {
        return super::rtl8169::send_frame(data);
    }
    let mut nic = E1000.lock();
    if !nic.ready {
        return false;
    }
    let cur = nic.tx_cur;

    unsafe {
        let tx_descs_ptr = (*addr_of_mut!(TX_RING)).0.as_mut_ptr();
        let desc_ptr = tx_descs_ptr.add(cur);

        // Wait if descriptor is still in flight
        let mut spins = 0u32;
        while (read_volatile(desc_ptr).status & TX_STA_DD) == 0 {
            spins += 1;
            if spins > 200_000 {
                return false;
            }
            core::hint::spin_loop();
        }

        let buf_ptr = (*addr_of_mut!(TX_BUFS)).0.as_mut_ptr().add(cur) as *mut u8;
        core::ptr::copy_nonoverlapping(data.as_ptr(), buf_ptr, data.len());

        write_volatile(
            desc_ptr,
            TxDesc {
                addr: buf_ptr as u64,
                length: data.len() as u16,
                cso: 0,
                cmd: TX_CMD_EOP | TX_CMD_IFCS | TX_CMD_RS,
                status: 0,
                css: 0,
                special: 0,
            },
        );
        if nic.server {
            let n = data.len() as u64;
            write_volatile((desc_ptr as *mut u64).add(1), n << 46 | 1 << 29 | 1 << 27 | 1 << 25 | 1 << 24 | 3 << 20 | n);
        }
        fence(Ordering::SeqCst);

        nic.tx_cur = (cur + 1) % NUM_TX_DESC;
        nic.tx_packets = nic.tx_packets.wrapping_add(1);
        nic.write_reg(REG_TDT, nic.tx_cur as u32);

        // Briefly wait until NIC marks descriptor done
        let mut tx_wait = 0u32;
        while (read_volatile(desc_ptr).status & TX_STA_DD) == 0 {
            tx_wait += 1;
            if tx_wait > 200_000 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    true
}

/// Poll the RX ring for one received Ethernet frame; writes into `out` and returns frame length.
/// Whether a frame has arrived and waits to be read, without touching the card (`None`: this
/// kind of card cannot tell).
pub fn frame_waiting() -> Option<bool> {
    if wifi() || usb() || other() || rtl() {
        return None;
    }
    let nic = E1000.lock();
    if !nic.ready {
        return Some(false);
    }
    fence(Ordering::SeqCst);
    let desc = unsafe { nic.arrived((*addr_of_mut!(RX_RING)).0.as_ptr().add(nic.rx_cur)) };
    Some(desc.status & RX_STA_DD != 0)
}

pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    if wifi() {
        return super::wifi::recv_frame(out);
    }
    if usb() {
        return crate::usb::net::recv_frame(out);
    }
    if other() {
        return super::other::recv_frame(out);
    }
    if rtl() {
        return super::rtl8169::recv_frame(out);
    }
    let mut nic = E1000.lock();
    if !nic.ready {
        return None;
    }
    let cur = nic.rx_cur;

    unsafe {
        let rx_descs_ptr = (*addr_of_mut!(RX_RING)).0.as_mut_ptr();
        let desc_ptr = rx_descs_ptr.add(cur);
        fence(Ordering::SeqCst);
        let desc = nic.arrived(desc_ptr);
        if (desc.status & RX_STA_DD) == 0 {
            if let Some(last) = nic.rx_free.take() {
                nic.write_reg(REG_RDT, last);
            }
            return None;
        }

        let pkt_len = desc.length as usize;
        let copied = if desc.errors == 0 && pkt_len > 0 && pkt_len <= PKT_BUF_SIZE {
            let copy_len = pkt_len.min(out.len());
            let buf_ptr = (*addr_of_mut!(RX_BUFS)).0.as_ptr().add(cur) as *const u8;
            core::ptr::copy_nonoverlapping(buf_ptr, out.as_mut_ptr(), copy_len);
            Some(copy_len)
        } else {
            None
        };

        // Recycle descriptor for hardware
        let reset_desc = RxDesc {
            // The server family writes over it.
            addr: (*addr_of_mut!(RX_BUFS)).0.as_ptr().add(cur) as u64,
            length: 0,
            checksum: 0,
            status: 0,
            errors: 0,
            special: 0,
        };
        write_volatile(desc_ptr, reset_desc);
        fence(Ordering::SeqCst);

        nic.rx_cur = (cur + 1) % NUM_RX_DESC;
        if copied.is_some() {
            nic.rx_packets = nic.rx_packets.wrapping_add(1);
        }
        // The card is told of the free places a few at a time: each word to it is slow.
        if cur % 16 == 15 {
            nic.rx_free = None;
            nic.write_reg(REG_RDT, cur as u32);
        } else {
            nic.rx_free = Some(cur as u32);
        }

        copied
    }
}
