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
    pub tables: u32,
}

static INFO: SpinLock<Info> = SpinLock::new(Info {
    present: false,
    revision: 0,
    oem: [0; 6],
    pm1a_cnt: Gas { space: 0, width: 0, addr: 0 },
    pm1b_cnt: Gas { space: 0, width: 0, addr: 0 },
    sleep_ctl: Gas { space: 0, width: 0, addr: 0 },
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
    tables: 0,
});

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

        if dsdt != 0 && table_ok(dsdt) {
            info.s5 = find_s5(dsdt);
        }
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
