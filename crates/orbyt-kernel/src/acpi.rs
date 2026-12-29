//! ACPI tables: what a real PC needs from them without an AML interpreter.
//!
//! * FADT: the PM1 control registers (power off through the S5 sleep state), the reset
//!   register (reboot), the SMI command port that switches the chipset into ACPI mode, and
//!   the hardware-reduced sleep control register of newer machines.
//! * DSDT/SSDT: the `\_S5` package (SLP_TYPa/b values), found by scanning the AML bytes
//!   for its name and decoding the small package that follows. This is what most hobby
//!   kernels do and it works on nearly all firmware.
//! * HPET: base address of the high precision event timer (see `hpet.rs`).
//!
//! The firmware identity-maps physical memory and the tables live in ACPI memory that the
//! kernel heap never uses, so they are read in place.

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_unaligned, read_volatile, write_volatile};

use crate::io::{inw, outb, outl, outw};
use crate::memory::SpinLock;
use crate::serial_println;

/// Generic Address Structure (ACPI 5.2.3.2), as the parts the kernel uses.
#[derive(Clone, Copy, Default, Debug)]
pub struct Gas {
    pub space: u8,
    pub width: u8,
    pub addr: u64,
}

impl Gas {
    fn parse(p: u64) -> Gas {
        unsafe {
            Gas {
                space: rd8(p),
                width: rd8(p + 1),
                addr: read_unaligned((p + 4) as *const u64),
            }
        }
    }

    fn valid(&self) -> bool {
        self.addr != 0 && (self.space == 0 || self.space == 1)
    }

    /// Writes `v` to the register (I/O port or memory) with the given access size.
    unsafe fn write(&self, v: u32, bytes: u8) {
        match (self.space, bytes) {
            (1, 1) => outb(self.addr as u16, v as u8),
            (1, 2) => outw(self.addr as u16, v as u16),
            (1, _) => outl(self.addr as u16, v),
            (_, 1) => write_volatile(self.addr as *mut u8, v as u8),
            (_, 2) => write_volatile(self.addr as *mut u16, v as u16),
            _ => write_volatile(self.addr as *mut u32, v),
        }
    }

    unsafe fn read16(&self) -> u16 {
        if self.space == 1 {
            inw(self.addr as u16)
        } else {
            read_volatile(self.addr as *const u16)
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Info {
    pub present: bool,
    pub revision: u8,
    pub oem: [u8; 6],
    pub pm1a_cnt: Gas,
    pub pm1b_cnt: Gas,
    pub sleep_ctl: Gas,
    /// Port with what happened: the power button, among others.
    pub pm1a_evt: u16,
    pub smi_cmd: u32,
    pub acpi_enable: u8,
    pub reset_reg: Gas,
    pub reset_value: u8,
    pub reset_supported: bool,
    pub hw_reduced: bool,
    /// IAPC_BOOT_ARCH bit 1: the machine has an 8042 (PS/2) controller.
    pub has_8042: bool,
    /// The FADT says whether the 8042 exists (field valid from revision 2 on).
    pub boot_arch_valid: bool,
    pub s5: Option<(u8, u8)>,
    pub hpet_base: u64,
    /// Port of the 3.579545 MHz counter every PC has (0: none), and whether it has 32 bits.
    pub pm_timer: u16,
    pub pm_timer_32: bool,
    pub tables: u32,
}

static INFO: SpinLock<Info> = SpinLock::new(Info {
    present: false,
    revision: 0,
    oem: [0; 6],
    pm1a_cnt: Gas { space: 0, width: 0, addr: 0 },
    pm1b_cnt: Gas { space: 0, width: 0, addr: 0 },
    sleep_ctl: Gas { space: 0, width: 0, addr: 0 },
    pm1a_evt: 0,
    smi_cmd: 0,
    acpi_enable: 0,
    reset_reg: Gas { space: 0, width: 0, addr: 0 },
    reset_value: 0,
    reset_supported: false,
    hw_reduced: false,
    has_8042: true,
    boot_arch_valid: false,
    s5: None,
    hpet_base: 0,
    pm_timer: 0,
    pm_timer_32: false,
    tables: 0,
});

/// AML tables (DSDT + SSDTs) as (address, length), for resource scans.
static AML: SpinLock<Vec<(u64, u64)>> = SpinLock::new(Vec::new());

#[inline]
unsafe fn rd8(p: u64) -> u8 {
    read_volatile(p as *const u8)
}
#[inline]
unsafe fn rd16(p: u64) -> u16 {
    read_unaligned(p as *const u16)
}
#[inline]
unsafe fn rd32(p: u64) -> u32 {
    read_unaligned(p as *const u32)
}
#[inline]
unsafe fn rd64(p: u64) -> u64 {
    read_unaligned(p as *const u64)
}

fn mapped(p: u64) -> bool {
    p != 0 && (!crate::paging::is_ready() || crate::paging::is_mapped(p))
}

/// Checks a table header: mapped, sane length, bytes summing to zero.
unsafe fn table_ok(p: u64) -> bool {
    if !mapped(p) {
        return false;
    }
    let len = rd32(p + 4) as u64;
    if !(36..=16 * 1024 * 1024).contains(&len) || !mapped(p + len - 1) {
        return false;
    }
    let mut sum = 0u8;
    for i in 0..len {
        sum = sum.wrapping_add(rd8(p + i));
    }
    sum == 0
}

unsafe fn sig(p: u64) -> [u8; 4] {
    [rd8(p), rd8(p + 1), rd8(p + 2), rd8(p + 3)]
}

/// Turns Intel VT-d translation off. Firmware with "kernel DMA protection" can hand over with
/// it on, and then every disk, network or USB transfer of the kernel is silently blocked.
unsafe fn dma_remapping_off(dmar: u64) {
    let end = dmar + rd32(dmar + 4) as u64;
    let mut p = dmar + 48;
    while p + 16 <= end {
        let (ty, len) = (rd16(p), rd16(p + 2) as u64);
        if len < 4 {
            break;
        }
        if ty == 0 {
            let base = rd64(p + 8);
            if crate::paging::map_mmio(base, 4096) {
                let gsts = read_volatile((base + 0x1C) as *const u32);
                if gsts != u32::MAX && gsts & (1 << 31) != 0 {
                    // Bits 24, 26, 27, 29 and 30 are one-shot commands: never written back.
                    write_volatile((base + 0x18) as *mut u32, gsts & 0x96FF_FFFF & !(1 << 31));
                    let mut n = 0;
                    while read_volatile((base + 0x1C) as *const u32) & (1 << 31) != 0 && n < 10_000_000 {
                        n += 1;
                        core::hint::spin_loop();
                    }
                    serial_println!("[ACPI] VT-d en {:#x}: protección DMA del firmware desactivada", base);
                }
            }
        }
        p += len;
    }
}

/// Looks for the RSDP in the BIOS area (old firmware / CSM), when UEFI gave none.
unsafe fn scan_bios_rsdp() -> u64 {
    let mut a = 0xE0000u64;
    while a < 0x100000 {
        if mapped(a) && rd64(a) == u64::from_le_bytes(*b"RSD PTR ") {
            let mut sum = 0u8;
            for i in 0..20 {
                sum = sum.wrapping_add(rd8(a + i));
            }
            if sum == 0 {
                return a;
            }
        }
        a += 16;
    }
    0
}

/// Reads the ACPI tables. Safe to call once, early (before interrupts).
pub fn init(rsdp: u64) {
    let mut info = Info { has_8042: true, ..Info::default() };
    unsafe {
        let rsdp = if rsdp != 0 && mapped(rsdp) { rsdp } else { scan_bios_rsdp() };
        if rsdp == 0 || rd64(rsdp) != u64::from_le_bytes(*b"RSD PTR ") {
            serial_println!("[WARN] ACPI: sin RSDP");
            *INFO.lock() = info;
            return;
        }
        info.revision = rd8(rsdp + 15);
        for i in 0..6 {
            info.oem[i] = rd8(rsdp + 9 + i as u64);
        }
        let xsdt = if info.revision >= 2 { rd64(rsdp + 24) } else { 0 };
        let rsdt = rd32(rsdp + 16) as u64;
        let (root, entry) = if xsdt != 0 && table_ok(xsdt) { (xsdt, 8u64) } else { (rsdt, 4u64) };
        if !table_ok(root) {
            serial_println!("[WARN] ACPI: RSDT/XSDT no válida");
            *INFO.lock() = info;
            return;
        }
        info.present = true;
        let n = (rd32(root + 4) as u64 - 36) / entry;
        let mut fadt = 0u64;
        let mut ssdts: [u64; 32] = [0; 32];
        let mut nssdt = 0usize;
        for i in 0..n {
            let t = if entry == 8 { rd64(root + 36 + i * 8) } else { rd32(root + 36 + i * 4) as u64 };
            if !table_ok(t) {
                continue;
            }
            info.tables += 1;
            match &sig(t) {
                b"FACP" => fadt = t,
                b"SSDT" if nssdt < ssdts.len() => {
                    ssdts[nssdt] = t;
                    nssdt += 1;
                }
                b"DMAR" => dma_remapping_off(t),
                b"HPET" => {
                    let g = Gas::parse(t + 40);
                    if g.space == 0 && g.addr != 0 {
                        info.hpet_base = g.addr;
                    }
                }
                _ => {}
            }
        }

        let mut dsdt = 0u64;
        if fadt != 0 {
            let len = rd32(fadt + 4) as u64;
            let rev = rd8(fadt + 8);
            dsdt = rd32(fadt + 40) as u64;
            info.smi_cmd = rd32(fadt + 48);
            info.acpi_enable = rd8(fadt + 52);
            info.pm1a_evt = rd32(fadt + 56) as u16;
            let pm1a = rd32(fadt + 64) as u64;
            let pm1b = rd32(fadt + 68) as u64;
            info.pm1a_cnt = Gas { space: 1, width: 16, addr: pm1a };
            info.pm1b_cnt = Gas { space: 1, width: 16, addr: pm1b };
            if len >= 111 && rev >= 2 {
                let boot_arch = rd16(fadt + 109);
                info.boot_arch_valid = true;
                info.has_8042 = boot_arch & 0x2 != 0;
            }
            let flags = if len >= 116 { rd32(fadt + 112) } else { 0 };
            info.hw_reduced = flags & (1 << 20) != 0;
            if !info.hw_reduced && len >= 92 && rd8(fadt + 91) >= 4 {
                info.pm_timer = rd32(fadt + 76) as u16;
                info.pm_timer_32 = flags & (1 << 8) != 0;
            }
            if len >= 129 {
                info.reset_reg = Gas::parse(fadt + 116);
                info.reset_value = rd8(fadt + 128);
                info.reset_supported = flags & (1 << 10) != 0;
            }
            if len >= 148 {
                let x = rd64(fadt + 140);
                if x != 0 {
                    dsdt = x;
                }
            }
            if len >= 196 {
                let xa = Gas::parse(fadt + 172);
                let xb = Gas::parse(fadt + 184);
                if xa.valid() {
                    info.pm1a_cnt = xa;
                }
                if xb.valid() {
                    info.pm1b_cnt = xb;
                }
            }
            if len >= 256 {
                let sc = Gas::parse(fadt + 244);
                if sc.valid() {
                    info.sleep_ctl = sc;
                }
            }
        }

        let mut aml = Vec::new();
        if dsdt != 0 && table_ok(dsdt) {
            info.s5 = find_s5(dsdt);
            aml.push((dsdt, rd32(dsdt + 4) as u64));
        }
        for &t in &ssdts[..nssdt] {
            aml.push((t, rd32(t + 4) as u64));
        }
        *AML.lock() = aml;
        for &s in &ssdts[..nssdt] {
            if info.s5.is_none() {
                info.s5 = find_s5(s);
            }
        }
    }

    let oem = core::str::from_utf8(&info.oem).unwrap_or("?");
    serial_println!(
        "[OK] ACPI rev {} ({}): {} tablas, S5 {:?}, reset {} {:#x}, HPET {:#x}, 8042 {}{}",
        info.revision,
        oem.trim(),
        info.tables,
        info.s5,
        if info.reset_supported { "sí" } else { "no" },
        info.reset_reg.addr,
        info.hpet_base,
        if info.has_8042 { "sí" } else { "no" },
        if info.hw_reduced { ", hardware reducido" } else { "" }
    );
    *INFO.lock() = info;
}

pub fn info() -> Info {
    *INFO.lock()
}

/// Reads one AML integer constant at `p`; returns (value, bytes used).
unsafe fn aml_int(p: u64) -> Option<(u64, u64)> {
    match rd8(p) {
        0x00 => Some((0, 1)),
        0x01 => Some((1, 1)),
        0xFF => Some((0xFF, 1)),
        0x0A => Some((rd8(p + 1) as u64, 2)),
        0x0B => Some((rd16(p + 1) as u64, 3)),
        0x0C => Some((rd32(p + 1) as u64, 5)),
        0x0E => Some((rd64(p + 1), 9)),
        _ => None,
    }
}

/// Finds `Name (_S5, Package () { a, b, ... })` in an AML table and returns (a, b).
unsafe fn find_s5(table: u64) -> Option<(u8, u8)> {
    let len = rd32(table + 4) as u64;
    let end = table + len;
    let mut p = table + 36;
    while p + 4 < end {
        if rd8(p) == b'_' && rd8(p + 1) == b'S' && rd8(p + 2) == b'5' && rd8(p + 3) == b'_' {
            // NameOp (0x08) right before the name, or before a root prefix '\'.
            let named = rd8(p - 1) == 0x08 || (rd8(p - 1) == b'\\' && rd8(p - 2) == 0x08);
            if named && rd8(p + 4) == 0x12 {
                let mut q = p + 5;
                let lead = rd8(q);
                q += 1 + (lead >> 6) as u64; // PkgLength
                q += 1; // NumElements
                let (a, n) = aml_int(q)?;
                q += n;
                let b = aml_int(q).map(|(b, _)| b).unwrap_or(a);
                return Some(((a & 7) as u8, (b & 7) as u8));
            }
        }
        p += 1;
    }
    None
}

/// Switches the chipset into ACPI mode (SCI_EN) if the firmware left it in legacy mode.
unsafe fn enable_acpi_mode(info: &Info) {
    if info.hw_reduced || !info.pm1a_cnt.valid() {
        return;
    }
    if info.pm1a_cnt.read16() & 1 != 0 || info.smi_cmd == 0 || info.acpi_enable == 0 {
        return;
    }
    outb(info.smi_cmd as u16, info.acpi_enable);
    for _ in 0..3_000_000u32 {
        if info.pm1a_cnt.read16() & 1 != 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// The power button and the special keys are for the system from now on, not for the firmware.
/// True if the button can be asked about with `power_pressed`.
pub fn take_over() -> bool {
    let info = info();
    if !info.present || info.hw_reduced || info.pm1a_evt == 0 {
        return false;
    }
    unsafe {
        enable_acpi_mode(&info);
        // The press that switched the computer on does not count.
        outw(info.pm1a_evt, 1 << 8);
        info.pm1a_cnt.valid() && info.pm1a_cnt.read16() & 1 != 0
    }
}

pub fn power_pressed() -> bool {
    let port = info().pm1a_evt;
    unsafe {
        let v = inw(port);
        if v == 0xFFFF || v & 1 << 8 == 0 {
            return false;
        }
        outw(port, 1 << 8);
    }
    true
}

/// The tables with programs: the DSDT and then the SSDTs.
pub fn aml_tables() -> Vec<Vec<u8>> {
    let t = AML.lock().clone();
    t.into_iter().map(|(p, n)| (0..n).map(|i| unsafe { rd8(p + i) }).collect()).collect()
}

/// Powers the machine off through ACPI S5. Returns only if that did not work.
pub fn power_off() {
    let info = info();
    if !info.present {
        return;
    }
    let (a, b) = info.s5.unwrap_or((5, 5));
    serial_println!("[POWER] ACPI S5 (SLP_TYP {}/{})", a, b);
    unsafe {
        if info.hw_reduced && info.sleep_ctl.valid() {
            info.sleep_ctl.write(((a as u32) << 2) | (1 << 5), 1);
        } else if info.pm1a_cnt.valid() {
            enable_acpi_mode(&info);
            const TYP: u16 = 7 << 10;
            const EN: u16 = 1 << 13;
            let va = (info.pm1a_cnt.read16() & !(TYP | EN)) | ((a as u16) << 10);
            let vb = if info.pm1b_cnt.valid() {
                (info.pm1b_cnt.read16() & !(TYP | EN)) | ((b as u16) << 10)
            } else {
                0
            };
            info.pm1a_cnt.write(va as u32, 2);
            if info.pm1b_cnt.valid() {
                info.pm1b_cnt.write(vb as u32, 2);
            }
            info.pm1a_cnt.write((va | EN) as u32, 2);
            if info.pm1b_cnt.valid() {
                info.pm1b_cnt.write((vb | EN) as u32, 2);
            }
        }
        // The machine should be off within a moment.
        for _ in 0..50_000_000u32 {
            core::hint::spin_loop();
        }
    }
    serial_println!("[POWER] ACPI S5 no apagó el equipo");
}

/// Resets through the FADT reset register. Returns only if that did not work.
pub fn reset() {
    let info = info();
    if !info.present || !info.reset_supported || info.reset_reg.addr == 0 {
        return;
    }
    let r = info.reset_reg;
    serial_println!("[POWER] ACPI reset (espacio {}, {:#x} <- {:#x})", r.space, r.addr, info.reset_value);
    unsafe {
        match r.space {
            0 => write_volatile(r.addr as *mut u8, info.reset_value),
            1 => outb(r.addr as u16, info.reset_value),
            2 => {
                // PCI config space of bus 0: device, function and offset packed in the address.
                let dev = ((r.addr >> 32) & 0x1F) as u8;
                let func = ((r.addr >> 16) & 0x7) as u8;
                let off = (r.addr & 0xFF) as u8;
                let old = crate::pci::read_config(0, dev, func, off & 0xFC);
                let shift = (off & 3) * 8;
                let v = (old & !(0xFF << shift)) | ((info.reset_value as u32) << shift);
                crate::pci::write_config(0, dev, func, off & 0xFC, v);
            }
            _ => return,
        }
        for _ in 0..50_000_000u32 {
            core::hint::spin_loop();
        }
    }
}

/// An `I2cSerialBusV2` resource found in the AML: a device on an I2C bus.
#[derive(Clone, Debug)]
pub struct I2cRes {
    /// 0 (only in HID devices): the firmware fills it in while starting, with code not run here.
    pub address: u16,
    pub speed: u32,
    /// ACPI path of the I2C controller, e.g. `\_SB.PC00.I2C0`.
    pub controller: String,
    /// It belongs to a "HID over I2C" device (touchpad, touch screen).
    pub hid: bool,
}

/// Every I2C serial-bus resource descriptor in the DSDT/SSDTs (found by scanning the raw
/// AML for the descriptor, ACPI 6.4.3.8.2: tag 0x8E, serial bus type 1). Without an AML
/// interpreter this cannot tell which device each belongs to, so it lists them all.
pub fn i2c_resources() -> Vec<I2cRes> {
    let mut out: Vec<I2cRes> = Vec::new();
    let hids = devices_with(&["PNP0C50", "ACPI0C50"]);
    let tables = AML.lock().clone();
    for (base, len) in tables {
        let end = base + len;
        let mut p = base + 36;
        unsafe {
            while p + 20 < end {
                if rd8(p) != 0x8E || rd8(p + 5) != 1 {
                    p += 1;
                    continue;
                }
                let dlen = rd16(p + 1) as u64;
                let tlen = rd16(p + 10) as u64;
                let speed = rd32(p + 12);
                let addr = rd16(p + 16);
                if !(12..=256).contains(&dlen) || tlen < 6 || 12 + tlen > dlen + 3 || p + 3 + dlen > end
                    || !(10_000..=3_400_000).contains(&speed) || addr > 0x3FF
                {
                    p += 1;
                    continue;
                }
                let mut name = String::new();
                let mut q = p + 12 + tlen;
                while q < p + 3 + dlen && rd8(q) != 0 && name.len() < 64 {
                    let c = rd8(q);
                    if !(c == b'\\' || c == b'^' || c == b'.' || c == b'_' || c.is_ascii_alphanumeric()) {
                        break;
                    }
                    name.push(c as char);
                    q += 1;
                }
                if !name.is_empty() && !out.iter().any(|r| r.address == addr && r.controller == name) {
                    let hid = hids.iter().any(|&(a, b)| a <= p && p < b);
                    if hid || addr != 0 {
                        out.push(I2cRes { address: addr, speed, controller: name, hid });
                    }
                }
                p += 3 + dlen;
            }
        }
    }
    out
}

/// Whether `text` (an ACPI id such as "AMDI0010") appears in the AML.
pub fn aml_has(text: &str) -> bool {
    let b = text.as_bytes();
    let tables = AML.lock().clone();
    tables.into_iter().any(|(base, len)| {
        (base + 36..(base + len).saturating_sub(b.len() as u64))
            .any(|p| unsafe { (0..b.len()).all(|i| rd8(p + i as u64) == b[i]) })
    })
}

/// Bases of the `Memory32Fixed` resources in the AML that lie in `[from, to)`: where devices
/// that are not on the PCI bus (AMD's I2C controllers) have their registers.
pub fn fixed_memory(from: u32, to: u32) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let tables = AML.lock().clone();
    for (base, len) in tables {
        let mut p = base + 36;
        while p + 12 < base + len {
            unsafe {
                if rd8(p) == 0x86 && rd16(p + 1) == 9 {
                    let a = rd32(p + 4);
                    if (from..to).contains(&a) && !out.contains(&a) {
                        out.push(a);
                    }
                }
            }
            p += 1;
        }
    }
    out.sort_unstable();
    out
}

/// Where the AML describes each device that has one of these ids: (start, end).
fn devices_with(ids: &[&str]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let tables = AML.lock().clone();
    for (base, len) in tables {
        let end = base + len;
        for p in base + 36..end.saturating_sub(8) {
            unsafe {
                // DeviceOp, length (1 to 4 bytes), name...
                if rd8(p) != 0x5B || rd8(p + 1) != 0x82 {
                    continue;
                }
                let lead = rd8(p + 2);
                let more = (lead >> 6) as u64;
                let mut size = if more == 0 { lead as u64 } else { (lead & 0xF) as u64 };
                for k in 0..more {
                    size |= (rd8(p + 3 + k) as u64) << (4 + 8 * k);
                }
                let stop = p + 2 + size;
                // A device that holds others would claim theirs: the ones wanted are small.
                if !(16..16384).contains(&size) || stop > end {
                    continue;
                }
                if ids.iter().any(|id| (p..stop - 8).any(|q| is_id(q, id))) {
                    out.push((p, stop));
                }
            }
        }
    }
    out
}

/// Whether the AML at `p` is this id, as a string or compressed.
unsafe fn is_id(p: u64, id: &str) -> bool {
    let b = id.as_bytes();
    if rd8(p) == 0x0D {
        return (0..b.len()).all(|i| rd8(p + 1 + i as u64) == b[i]);
    }
    if rd8(p) != 0x0C || b.len() != 7 {
        return false;
    }
    let c = |x: u8| ((x - b'@') & 0x1F) as u16;
    let hex = |x: u8| (x as char).to_digit(16).unwrap_or(0) as u8;
    let w = (c(b[0]) << 10) | (c(b[1]) << 5) | c(b[2]);
    let eisa = [(w >> 8) as u8, w as u8, (hex(b[3]) << 4) | hex(b[4]), (hex(b[5]) << 4) | hex(b[6])];
    (0..4).all(|i| rd8(p + 1 + i) == eisa[i as usize])
}

/// True if a device with this EISA/PNP id (e.g. "PNP0C50", HID over I2C) is in the AML,
/// either as a string or as a compressed EisaId.
pub fn has_pnp_id(id: &str) -> bool {
    let tables = AML.lock().clone();
    tables.into_iter().any(|(base, len)| (base + 36..(base + len).saturating_sub(16)).any(|p| unsafe { is_id(p, id) }))
}
