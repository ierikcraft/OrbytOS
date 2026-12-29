//! Laptop touchpads (and other HID devices) on I2C: "HID over I2C" on the Intel LPSS
//! DesignWare I2C controllers found in Intel laptops (Skylake ... Meteor Lake).
//!
//! 1. ACPI: the AML lists every device on an I2C bus as an `I2cSerialBus` resource (slave
//!    address + controller path such as `\_SB.PC00.I2C0`). `acpi::i2c_resources` finds them.
//! 2. PCI: the LPSS I2C controllers (00:15.x, 00:19.x) are powered to D0, taken out of reset
//!    and recognised by their DesignWare component type register.
//! 3. HID over I2C: each candidate address is asked for its 30-byte HID descriptor. The one
//!    that answers is powered on and reset, and its report descriptor is parsed. Precision
//!    touchpads are switched to telling where the fingers are (`touchpad`); the rest are read
//!    as mice or touch screens.
//! 4. Input: without the GPIO interrupt line, the input register is polled on every tick of
//!    the clock with an asynchronous read (the controller FIFO does the transfer between one
//!    tick and the next). An empty read returns a zero length.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

use crate::memory::SpinLock;
use crate::touchpad::{self, Pad};
use crate::{pci, serial_println, timer};

// ---- DesignWare I2C registers ----
const IC_CON: usize = 0x00;
const IC_TAR: usize = 0x04;
const IC_DATA_CMD: usize = 0x10;
const IC_SS_SCL_HCNT: usize = 0x14;
const IC_SS_SCL_LCNT: usize = 0x18;
const IC_FS_SCL_HCNT: usize = 0x1C;
const IC_FS_SCL_LCNT: usize = 0x20;
const IC_INTR_MASK: usize = 0x30;
const IC_RAW_INTR_STAT: usize = 0x34;
const IC_RX_TL: usize = 0x38;
const IC_TX_TL: usize = 0x3C;
const IC_CLR_INTR: usize = 0x40;
const IC_ENABLE: usize = 0x6C;
const IC_STATUS: usize = 0x70;
const IC_SDA_HOLD: usize = 0x7C;
const IC_TX_ABRT_SOURCE: usize = 0x80;
const IC_ENABLE_STATUS: usize = 0x9C;
const IC_COMP_PARAM_1: usize = 0xF4;
const IC_COMP_TYPE: usize = 0xFC;
const DW_COMP_TYPE: u32 = 0x4457_0140;
/// LPSS private registers: reset control.
const LPSS_RESETS: usize = 0x204;

const CMD_READ: u32 = 1 << 8;
const CMD_STOP: u32 = 1 << 9;
const CMD_RESTART: u32 = 1 << 10;
const ST_TFNF: u32 = 1 << 1;
const ST_RFNE: u32 = 1 << 3;
const INTR_TX_ABRT: u32 = 1 << 6;
const INTR_STOP_DET: u32 = 1 << 9;

const NACK: &str = "sin respuesta (NACK)";

struct Dw {
    base: usize,
    tx_depth: usize,
    rx_depth: usize,
    name: String,
}

impl Dw {
    unsafe fn r(&self, o: usize) -> u32 {
        read_volatile((self.base + o) as *const u32)
    }
    unsafe fn w(&self, o: usize, v: u32) {
        write_volatile((self.base + o) as *mut u32, v)
    }

    unsafe fn enable(&self, on: bool) -> bool {
        self.w(IC_ENABLE, on as u32);
        for _ in 0..200 {
            if self.r(IC_ENABLE_STATUS) & 1 == on as u32 {
                return true;
            }
            spin_us(25);
        }
        false
    }

    /// Master, 7-bit, fast mode. The input clock is not known (100..216 MHz depending on
    /// the platform), so the SCL counts assume the fastest: real speed is 185..400 kHz.
    unsafe fn setup(&self) -> bool {
        if !self.enable(false) {
            return false;
        }
        self.w(IC_CON, 0x01 | (2 << 1) | (1 << 5) | (1 << 6));
        self.w(IC_SS_SCL_HCNT, 864);
        self.w(IC_SS_SCL_LCNT, 1015);
        self.w(IC_FS_SCL_HCNT, 238);
        self.w(IC_FS_SCL_LCNT, 302);
        self.w(IC_SDA_HOLD, 65);
        self.w(IC_INTR_MASK, 0);
        self.w(IC_RX_TL, 0);
        self.w(IC_TX_TL, 0);
        true
    }

    unsafe fn target(&self, addr: u16) -> bool {
        if !self.enable(false) {
            return false;
        }
        self.w(IC_TAR, (addr & 0x3FF) as u32 | if addr > 0x7F { 1 << 12 } else { 0 });
        let _ = self.r(IC_CLR_INTR);
        self.enable(true)
    }

    /// Write `wr`, then (repeated start) read `rd.len()` bytes. Blocking, with a timeout.
    unsafe fn xfer(&self, addr: u16, wr: &[u8], rd: &mut [u8]) -> Result<(), &'static str> {
        if !self.target(addr) {
            return Err("el controlador I2C no se activa");
        }
        let total = wr.len() + rd.len();
        if total == 0 {
            return Ok(());
        }
        let limit = 60 + (rd.len() as u64) / 8;
        let (deadline, tsc0) = (timer::uptime_ms() + limit, crate::io::rdtsc());
        // With interrupts off the clock may stand still: the cycles do not.
        let late = || timer::uptime_ms() > deadline || crate::io::rdtsc().wrapping_sub(tsc0) > limit * 6_000_000;
        let mut sent = 0usize;
        let mut got = 0usize;
        while got < rd.len() || sent < total {
            let raw = self.r(IC_RAW_INTR_STAT);
            if raw & INTR_TX_ABRT != 0 {
                let src = self.r(IC_TX_ABRT_SOURCE);
                let _ = self.r(IC_CLR_INTR);
                return Err(if src & 0xF != 0 { NACK } else { "transferencia abortada" });
            }
            // Keep the TX FIFO fed, but never queue more reads than the RX FIFO can hold.
            while sent < total
                && self.r(IC_STATUS) & ST_TFNF != 0
                && (sent < wr.len() || sent - wr.len() < got + self.rx_depth)
            {
                let mut cmd = if sent < wr.len() { wr[sent] as u32 } else { CMD_READ };
                if sent == wr.len() && !wr.is_empty() && !rd.is_empty() {
                    cmd |= CMD_RESTART;
                }
                if sent == total - 1 {
                    cmd |= CMD_STOP;
                }
                self.w(IC_DATA_CMD, cmd);
                sent += 1;
            }
            while got < rd.len() && self.r(IC_STATUS) & ST_RFNE != 0 {
                rd[got] = self.r(IC_DATA_CMD) as u8;
                got += 1;
            }
            if late() {
                return Err("tiempo agotado");
            }
        }
        // Wait for the STOP condition.
        while self.r(IC_RAW_INTR_STAT) & INTR_STOP_DET == 0 {
            if late() {
                break;
            }
            core::hint::spin_loop();
        }
        let _ = self.r(IC_CLR_INTR);
        Ok(())
    }
}

fn spin_us(us: u64) {
    let start = crate::io::rdtsc();
    while crate::io::rdtsc().wrapping_sub(start) < us * 3000 {
        core::hint::spin_loop();
    }
}

/// The I2C controllers of AMD laptops: same DesignWare block, at fixed addresses that only the
/// ACPI tables tell.
unsafe fn amd_controllers(exact: &[crate::laptop::HidPlace]) -> Vec<Dw> {
    let mut out = Vec::new();
    if crate::io::cpu_info().vendor_str() != "AuthenticAMD" || !["AMDI0010", "AMDI0019", "AMD0010"].iter().any(|i| crate::acpi::aml_has(i)) {
        return out;
    }
    let mut bases = crate::acpi::fixed_memory(0xFEDC_0000, 0xFEDD_0000);
    for b in exact.iter().filter_map(|h| h.base).filter(|b| (0xFEDC_0000..0xFEDD_0000).contains(b)) {
        if !bases.contains(&b) {
            bases.push(b);
        }
    }
    for base in bases {
        if !crate::paging::map_mmio(base as u64, 4096) {
            continue;
        }
        let base = base as usize;
        let ty = || read_volatile((base + IC_COMP_TYPE) as *const u32);
        // Asleep: 0xFEDC2000 is I2C0, whose power switch (AOAC) is number 5, and so on.
        if ty() == u32::MAX && (0xFEDC_2000..0xFEDC_8000).contains(&base) && crate::paging::map_mmio(0xFED8_1000, 4096) {
            let sw = (0xFED8_1E40 + 2 * (5 + (base - 0xFEDC_2000) / 0x1000)) as *mut u8;
            write_volatile(sw, (read_volatile(sw) & !3) | 8);
            timer::sleep_ms(5);
        }
        if ty() != DW_COMP_TYPE {
            continue;
        }
        let p1 = read_volatile((base + IC_COMP_PARAM_1) as *const u32);
        let dw = Dw {
            base,
            tx_depth: (((p1 >> 16) & 0xFF) as usize + 1).max(2),
            rx_depth: (((p1 >> 8) & 0xFF) as usize + 1).max(2),
            name: alloc::format!("AMD I2C ({:#x})", base),
        };
        if dw.setup() {
            out.push(dw);
        }
    }
    out
}

/// The two of Haswell and Broadwell laptops (2013-2015), outside the PCI bus.
unsafe fn haswell_controllers() -> Vec<Dw> {
    let mut out = Vec::new();
    if !["INT33C2", "INT33C3", "INT3432", "INT3433"].iter().any(|i| crate::acpi::aml_has(i)) {
        return out;
    }
    for base in [0xFE10_3000usize, 0xFE10_5000] {
        if !crate::acpi::fixed_memory(base as u32, base as u32 + 1).is_empty() && crate::paging::map_mmio(base as u64, 4096) {
            write_volatile((base + 0x804) as *mut u32, 0);
            spin_us(10);
            write_volatile((base + 0x804) as *mut u32, 3);
            spin_us(10);
            if read_volatile((base + IC_COMP_TYPE) as *const u32) != DW_COMP_TYPE {
                continue;
            }
            let p1 = read_volatile((base + IC_COMP_PARAM_1) as *const u32);
            let dw = Dw {
                base,
                tx_depth: (((p1 >> 16) & 0xFF) as usize + 1).max(2),
                rx_depth: (((p1 >> 8) & 0xFF) as usize + 1).max(2),
                name: alloc::format!("I2C{} ({:#x})", (base == 0xFE10_5000) as u8, base),
            };
            if dw.setup() {
                out.push(dw);
            }
        }
    }
    out
}

/// Finds and powers the DesignWare I2C controllers, in LPSS order (I2C0 = 00:15.0 ...).
fn controllers(exact: &[crate::laptop::HidPlace]) -> Vec<Dw> {
    let mut devs: Vec<pci::PciDevice> = pci::devices()
        .into_iter()
        .filter(|d| d.vendor_id == 0x8086 && d.class_code == 0x0C && d.subclass == 0x80)
        .collect();
    // LPSS numbering: 00:15.0-3 are I2C0-3, 00:19.0-1 are I2C4-5 (00:19.2 is a UART).
    devs.sort_by_key(|d| (d.bus, d.slot, d.func));
    let mut out = Vec::new();
    for d in devs {
        let Some(base) = pci::open(&d, 0, 4096) else {
            serial_println!("[WARN] PCI {:02x}:{:02x}.{} ({:04x}): sin dirección de memoria", d.bus, d.slot, d.func, d.device_id);
            continue;
        };
        unsafe {
            // Take the LPSS function (and its DMA) out of reset.
            write_volatile((base as usize + LPSS_RESETS) as *mut u32, 0);
            spin_us(10);
            write_volatile((base as usize + LPSS_RESETS) as *mut u32, 0x7);
            spin_us(10);
            let ty = read_volatile((base as usize + IC_COMP_TYPE) as *const u32);
            if ty != DW_COMP_TYPE {
                serial_println!("[INFO] PCI {:02x}:{:02x}.{} en {:#x} no es un controlador I2C ({:#x})", d.bus, d.slot, d.func, base, ty);
                continue;
            }
            let p1 = read_volatile((base as usize + IC_COMP_PARAM_1) as *const u32);
            let idx = match (d.slot, d.func) {
                (0x15, f) => f as usize,
                (0x19, f) => 4 + f as usize,
                _ => 9,
            };
            let dw = Dw {
                base: base as usize,
                tx_depth: (((p1 >> 16) & 0xFF) as usize + 1).max(2),
                rx_depth: (((p1 >> 8) & 0xFF) as usize + 1).max(2),
                name: alloc::format!("I2C{} ({:02x}:{:02x}.{})", idx, d.bus, d.slot, d.func),
            };
            if dw.setup() {
                out.push(dw);
            }
        }
    }
    out.extend(unsafe { amd_controllers(exact) });
    out.extend(unsafe { haswell_controllers() });
    out
}

// ---- HID report descriptor: just what a mouse report needs ----

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Field {
    bit: u32,
    size: u32,
    signed: bool,
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct MouseLayout {
    /// Largest X and Y of a pointer that reports positions (tablet, touch screen); 0 = motion.
    x_max: i32,
    y_max: i32,
    /// Position reports only count while something touches the screen.
    touch: bool,
    report_id: u8,
    buttons: Option<Field>,
    nbuttons: u32,
    x: Option<Field>,
    y: Option<Field>,
    wheel: Option<Field>,
    hwheel: Option<Field>,
}

/// Finds the first Generic Desktop / Mouse application collection with relative X and Y. With
/// `absolute`, tablets and touch screens too.
pub(crate) fn parse_mouse(desc: &[u8], absolute: bool) -> Option<MouseLayout> {
    let mut logical_max = 0i32;
    let mut usage_page = 0u32;
    let mut logical_min = 0i32;
    let mut report_size = 0u32;
    let mut report_count = 0u32;
    let mut report_id = 0u8;
    let mut usages: Vec<u32> = Vec::new();
    let mut usage_min = 0u32;
    let mut usage_max = 0u32;
    let mut stack: Vec<(u32, i32, u32, u32, u8)> = Vec::new();
    // Bit offset of the next input field, per report id.
    let mut offsets = [0u32; 256];
    let mut depth = 0i32;
    let mut in_mouse = false;
    let mut mouse_depth = 0i32;
    let mut cur = MouseLayout::default();

    let mut i = 0usize;
    while i < desc.len() {
        let pfx = desc[i];
        if pfx == 0xFE {
            // Long item.
            let n = *desc.get(i + 1)? as usize;
            i += 3 + n;
            continue;
        }
        let n = match pfx & 3 {
            3 => 4,
            s => s as usize,
        };
        if i + 1 + n > desc.len() {
            break;
        }
        let mut uval = 0u32;
        for k in 0..n {
            uval |= (desc[i + 1 + k] as u32) << (8 * k);
        }
        let sval = match n {
            1 => uval as u8 as i8 as i32,
            2 => uval as u16 as i16 as i32,
            _ => uval as i32,
        };
        let tag = pfx & 0xFC;
        i += 1 + n;
        match tag {
            // Main items
            0x80 => {
                // Input
                let constant = uval & 1 != 0;
                let variable = uval & 2 != 0;
                let relative = uval & 4 != 0;
                let id = report_id as usize;
                let start = offsets[id];
                if in_mouse && !constant && (cur.report_id == report_id || cur.x.is_none()) {
                    let get = |k: u32| -> Option<u32> {
                        if !usages.is_empty() {
                            Some(*usages.get(k as usize).or(usages.last())?)
                        } else if usage_max >= usage_min && usage_max != 0 {
                            Some((usage_min + k).min(usage_max))
                        } else {
                            None
                        }
                    };
                    for k in 0..report_count {
                        let Some(u) = get(k) else { break };
                        let page = if u > 0xFFFF { u >> 16 } else { usage_page };
                        let usage = u & 0xFFFF;
                        let f = Field { bit: start + k * report_size, size: report_size, signed: logical_min < 0 };
                        if page == 0x09 && variable {
                            if cur.buttons.is_none() {
                                cur.buttons = Some(Field { size: 1, ..f });
                                cur.report_id = report_id;
                            }
                            cur.nbuttons += 1;
                        } else if page == 0x0D && usage == 0x42 && variable && cur.touch {
                            // Tip switch: the first finger is the button.
                            if cur.buttons.is_none() {
                                cur.buttons = Some(Field { size: 1, ..f });
                                cur.nbuttons = 1;
                                cur.report_id = report_id;
                            }
                        } else if page == 0x01 && variable && !relative && absolute && logical_max > 0 {
                            match usage {
                                0x30 if cur.x.is_none() => (cur.x, cur.x_max) = (Some(f), logical_max),
                                0x31 if cur.y.is_none() => (cur.y, cur.y_max) = (Some(f), logical_max),
                                _ => {}
                            }
                            cur.report_id = report_id;
                        } else if page == 0x01 && variable && relative {
                            match usage {
                                0x30 => cur.x = Some(f),
                                0x31 => cur.y = Some(f),
                                0x38 => cur.wheel = Some(f),
                                _ => {}
                            }
                            cur.report_id = report_id;
                        } else if page == 0x0C && usage == 0x238 && variable && relative {
                            cur.hwheel = Some(f);
                        }
                    }
                }
                offsets[id] = start + report_size * report_count;
                usages.clear();
                usage_min = 0;
                usage_max = 0;
            }
            0x90 | 0xB0 => {
                // Output / Feature: no input bits, but clears locals.
                usages.clear();
                usage_min = 0;
                usage_max = 0;
            }
            0xA0 => {
                // Collection
                depth += 1;
                let what = usages.first().map(|u| if *u > 0xFFFF { (*u >> 16, *u & 0xFFFF) } else { (usage_page, *u) });
                let touch = absolute && what == Some((0x0D, 0x04));
                if uval == 1 && !in_mouse && (what == Some((1, 2)) || touch || (absolute && what == Some((1, 1)))) {
                    in_mouse = true;
                    mouse_depth = depth;
                    cur = MouseLayout { touch, ..MouseLayout::default() };
                }
                usages.clear();
                usage_min = 0;
                usage_max = 0;
            }
            0xC0 => {
                if in_mouse && depth == mouse_depth {
                    in_mouse = false;
                    if cur.x.is_some() && cur.y.is_some() {
                        return Some(cur);
                    }
                }
                depth -= 1;
            }
            // Global items
            0x04 => usage_page = uval,
            0x14 => logical_min = sval,
            0x24 => logical_max = if sval < 0 && logical_min >= 0 { uval as i32 } else { sval },
            0x74 => report_size = uval,
            0x84 => report_id = uval as u8,
            0x94 => report_count = uval,
            0xA4 => stack.push((usage_page, logical_min, report_size, report_count, report_id)),
            0xB4 => {
                if let Some(s) = stack.pop() {
                    (usage_page, logical_min, report_size, report_count, report_id) = s;
                }
            }
            // Local items
            0x08 => usages.push(if n == 4 { uval } else { uval }),
            0x18 => usage_min = uval,
            0x28 => usage_max = uval,
            _ => {}
        }
    }
    None
}

fn get_bits(data: &[u8], f: Field) -> i32 {
    let mut v: u32 = 0;
    for k in 0..f.size.min(32) {
        let b = f.bit + k;
        let byte = (b / 8) as usize;
        if byte < data.len() && data[byte] >> (b % 8) & 1 != 0 {
            v |= 1 << k;
        }
    }
    if f.signed && f.size > 0 && f.size < 32 && v & (1 << (f.size - 1)) != 0 {
        (v | !((1u32 << f.size) - 1)) as i32
    } else {
        v as i32
    }
}

// ---- mice, touchpads and touch screens, by what their descriptor says ----

/// Anything that moves the pointer, over I2C or USB.
pub(crate) struct Pointer {
    pad: Option<Pad>,
    mouse: Option<MouseLayout>,
}

fn move_pointer(o: touchpad::Out) {
    crate::ps2::inject_pointer(o.dx, o.dy, o.buttons, o.scroll, o.scroll_x);
}

impl Pointer {
    pub(crate) fn new(desc: &[u8]) -> Option<Pointer> {
        let p = Pointer { pad: touchpad::parse(desc).map(Pad::new), mouse: parse_mouse(desc, true) };
        (p.pad.is_some() || p.mouse.is_some()).then_some(p)
    }

    /// Settings a precision touchpad needs to say where the fingers are: (report, data).
    pub(crate) fn settings(&self) -> Vec<(u8, Vec<u8>)> {
        self.pad.as_ref().map_or(Vec::new(), |p| p.layout.settings.clone())
    }

    /// Bytes of its longest known report; 0 if unknown.
    pub(crate) fn bytes(&self) -> usize {
        self.pad.as_ref().map_or(0, |p| p.layout.bytes)
    }

    pub(crate) fn what(&self) -> &'static str {
        match (&self.pad, &self.mouse) {
            (Some(_), _) => "touchpad de precisión",
            (_, Some(m)) if m.touch => "pantalla táctil",
            _ => "ratón",
        }
    }

    /// A report as it came, with its number if the device numbers them.
    pub(crate) fn report(&mut self, raw: &[u8]) -> bool {
        let body = |id: u8| match id {
            0 => Some(raw),
            _ => raw.split_first().filter(|(first, _)| **first == id).map(|(_, b)| b),
        };
        // A touchpad that did not take its settings goes on as a mouse.
        if let Some(p) = self.pad.as_mut() {
            if let Some(b) = body(p.layout.id) {
                p.report(timer::uptime_ms(), b, &mut move_pointer);
                return true;
            }
        }
        if let Some((m, b)) = self.mouse.and_then(|m| body(m.report_id).map(|b| (m, b))) {
            if !b.is_empty() {
                m.apply(b);
                return true;
            }
        }
        false
    }

    pub(crate) fn tick(&mut self) {
        if let Some(p) = self.pad.as_mut() {
            p.tick(timer::uptime_ms(), &mut move_pointer);
        }
    }
}

impl MouseLayout {
    /// Moves the pointer as a report body (without its id) says.
    pub(crate) fn apply(&self, body: &[u8]) {
        let m = self;
    let dx = m.x.map(|f| get_bits(body, f)).unwrap_or(0);
    let dy = m.y.map(|f| get_bits(body, f)).unwrap_or(0);
    let wheel = m.wheel.map(|f| get_bits(body, f)).unwrap_or(0);
    let mut buttons = 0u8;
    if let Some(b) = m.buttons {
        for k in 0..m.nbuttons.min(3) {
            if get_bits(body, Field { bit: b.bit + k, size: 1, signed: false }) != 0 {
                buttons |= 1 << k;
            }
        }
    }
    if m.x_max > 0 && m.y_max > 0 {
        let (mut px, mut py) = crate::ps2::current_mouse_pos();
        if !m.touch || buttons & 1 != 0 {
            let (w, h) = crate::ps2::screen_size();
            px = (dx as i64 * (w - 1) as i64 / m.x_max as i64) as i32;
            py = (dy as i64 * (h - 1) as i64 / m.y_max as i64) as i32;
        }
        crate::ps2::inject_mouse_abs(px, py, buttons, -wheel, 0);
        return;
    }
    let side = m.hwheel.map(|f| get_bits(body, f)).unwrap_or(0);
    let (dx, dy) = crate::ps2::faster(dx, dy);
    crate::ps2::inject_pointer(dx, dy, buttons, -wheel, side);
    }
}

// ---- devices ----

struct Dev {
    addr: u16,
    /// Bytes to read each time, and the longest message it says it sends.
    size: usize,
    max: usize,
    pointer: Pointer,
    /// Its registers for orders and for data.
    cmd: u16,
    data: u16,
    reports: u64,
    /// Reads, and those that failed; the last ones in a row, and when to try again.
    reads: u64,
    errors: u32,
    fails: u32,
    retry_ms: u64,
    woken_ms: u64,
    /// The last report brought something: there may be more.
    busy: bool,
    last: [u8; 16],
    /// Messages that were not understood, and the last one.
    odd: u64,
    odd_last: [u8; 16],
}

/// A controller with the devices found on it, read in turns.
struct Bus {
    ctrl: Dw,
    devs: Vec<Dev>,
    turn: usize,
    /// An asynchronous input read is in flight (`want` bytes queued).
    reading: bool,
    want: usize,
    /// How many reports were asked for in a row.
    parts: usize,
    buf: Vec<u8>,
    got: usize,
    started_ms: u64,
}

static BUSES: SpinLock<Vec<Bus>> = SpinLock::new(Vec::new());
static SUMMARY: SpinLock<Option<String>> = SpinLock::new(None);

/// Asks `addr` for its HID descriptor at register `reg`. `Err` if nobody is there.
unsafe fn hid_descriptor(c: &Dw, addr: u16, reg: u16) -> Result<Option<[u8; 30]>, ()> {
    let mut d = [0u8; 30];
    if let Err(e) = c.xfer(addr, &reg.to_le_bytes(), &mut d) {
        return if e == NACK { Err(()) } else { Ok(None) };
    }
    let len = u16::from_le_bytes([d[0], d[1]]);
    let ver = u16::from_le_bytes([d[2], d[3]]);
    let rlen = u16::from_le_bytes([d[4], d[5]]);
    Ok((len == 30 && ver == 0x0100 && rlen > 0 && rlen < 8192).then_some(d))
}

/// Looks for a HID device at `addr` and starts it. `sure`: the ACPI says there is one, so any
/// register may hold its descriptor.
unsafe fn start_device(c: &Dw, addr: u16, sure: bool, known: Option<u16>) -> Option<Dev> {
    // ELAN uses 0x0001, Synaptics 0x0020; others vary.
    const USUAL: [u16; 5] = [0x0001, 0x0020, 0x0000, 0x0030, 0x0010];
    let mut found = None;
    let mut silent = 0;
    for reg in known.into_iter().chain(USUAL).chain((2..=0xFF).filter(|r| sure && !USUAL.contains(r))) {
        match hid_descriptor(c, addr, reg) {
            Ok(Some(d)) => {
                found = Some(d);
                break;
            }
            Ok(None) => {}
            // Asleep, it may miss the first call.
            Err(()) => {
                silent += 1;
                if silent == 3 {
                    return None;
                }
                timer::sleep_ms(1);
            }
        }
    }
    let d = found?;
    let le = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
    let (rlen, rreg, max_input, cmd, data) = (le(4) as usize, le(6), (le(10) as usize).clamp(4, 512), le(16), le(18));
    let (vid, pid) = (le(20), le(22));
    // SET_POWER(ON), then RESET; the device answers the reset with an empty report.
    let [cl, ch] = cmd.to_le_bytes();
    let _ = c.xfer(addr, &[cl, ch, 0x00, 0x08], &mut []);
    timer::sleep_ms(2);
    let _ = c.xfer(addr, &[cl, ch, 0x00, 0x01], &mut []);
    timer::sleep_ms(100);
    let mut tmp = vec![0u8; max_input];
    let _ = c.xfer(addr, &[], &mut tmp);
    // Some go back to sleep after a reset.
    let _ = c.xfer(addr, &[cl, ch, 0x00, 0x08], &mut []);
    timer::sleep_ms(2);

    let mut rdesc = vec![0u8; rlen];
    if let Err(e) = c.xfer(addr, &rreg.to_le_bytes(), &mut rdesc) {
        serial_println!("[WARN] HID-I2C {:04x}:{:04x}: no se pudo leer el descriptor de informes: {}", vid, pid, e);
        return None;
    }
    let Some(pointer) = Pointer::new(&rdesc) else {
        serial_println!("[INFO] HID-I2C {:04x}:{:04x}: no mueve el puntero ({} bytes de descriptor)", vid, pid, rlen);
        return None;
    };
    settle(c, addr, cmd, data, &pointer);
    let size = match pointer.bytes() {
        0 => max_input,
        // What the device asks for, unless it is a lot for so short a report.
        n if max_input <= 32 => max_input.max(n + 2),
        n => (n + 2).max(4),
    };
    serial_println!("[OK] I2C: {} {:04x}:{:04x} en {} {:#04x}, informes de {} bytes (máximo {}, cola de {})", pointer.what(), vid, pid, c.name, addr, size, max_input, c.rx_depth);
    let mut s = SUMMARY.lock();
    let text = alloc::format!("{} I2C {:04x}:{:04x} en {} {:#04x}", pointer.what(), vid, pid, c.name, addr);
    *s = Some(match s.take() {
        Some(old) => old + "; " + &text,
        None => text,
    });
    Some(Dev { addr, size, max: max_input, pointer, cmd, data, reports: 0, reads: 0, errors: 0, fails: 0, retry_ms: 0, woken_ms: 0, busy: false, last: [0; 16], odd: 0, odd_last: [0; 16] })
}

/// Switches a precision touchpad to telling where the fingers are.
unsafe fn settle(c: &Dw, addr: u16, cmd: u16, data: u16, pointer: &Pointer) {
    let [cl, ch] = cmd.to_le_bytes();
    for (id, v) in pointer.settings() {
        // SET_REPORT(feature): command, then length + number + data at the data register.
        let mut msg = vec![cl, ch, 0x30 | id.min(15), 0x03];
        if id >= 15 {
            msg.push(id);
        }
        msg.extend_from_slice(&data.to_le_bytes());
        msg.extend_from_slice(&(v.len() as u16 + 2 + (id != 0) as u16).to_le_bytes());
        if id != 0 {
            msg.push(id);
        }
        msg.extend_from_slice(&v);
        if let Err(e) = c.xfer(addr, &msg, &mut []) {
            serial_println!("[WARN] Touchpad: ajuste {} no aceptado: {}", id, e);
        }
        spin_us(2000);
    }
}

/// Where to look for HID devices, as (controller, address): the places the ACPI gives, and the
/// ones to guess if nobody is there.
///
/// Other chips on these buses (memories of the camera, chargers, amplifiers) could take a
/// question as an order to write: an address that belongs to one is never tried.
fn candidates(res: &[crate::acpi::I2cRes], names: &[&str], hid_present: bool) -> (Vec<(usize, u16)>, Vec<(usize, u16)>) {
    // ELAN 0x15, Synaptics 0x2C, and others.
    const USUAL: [u16; 8] = [0x15, 0x2C, 0x2A, 0x24, 0x20, 0x38, 0x10, 0x4C];
    // "...I2C0" -> I2C0; any, if it is not there.
    let places = |r: &crate::acpi::I2cRes| -> Vec<usize> {
        let n = r.controller.rsplit('.').next().unwrap_or("");
        let named = names.iter().position(|c| c.strip_prefix(n).is_some_and(|rest| rest.starts_with(' ')));
        named.map_or_else(|| (0..names.len()).collect(), |i| vec![i])
    };
    let (mut listed, mut usual) = (Vec::new(), Vec::new());
    for r in res.iter().filter(|r| r.hid && r.address != 0) {
        for i in places(r) {
            if !listed.contains(&(i, r.address)) {
                listed.push((i, r.address));
            }
        }
    }
    let mut guess = |at: Vec<usize>| {
        for i in at {
            for a in USUAL {
                let taken = res.iter().any(|r| !r.hid && r.address == a && places(r).contains(&i));
                if !taken && !usual.contains(&(i, a)) {
                    usual.push((i, a));
                }
            }
        }
    };
    let mut unknown: Vec<Vec<usize>> = res.iter().filter(|r| r.hid && r.address == 0).map(places).collect();
    // The ones with a known controller first.
    unknown.sort_by_key(|p| p.len());
    unknown.into_iter().for_each(&mut guess);
    if hid_present || res.is_empty() {
        guess((0..names.len()).collect());
    }
    (listed, usual)
}

/// Finds touchpads and touch screens and starts them. Call after interrupts are on.
pub fn init() -> bool {
    let res = crate::acpi::i2c_resources();
    let hid_present = crate::acpi::has_pnp_id("PNP0C50") || crate::acpi::has_pnp_id("ACPI0C50");
    // What the programs of the ACPI say, which is exact; the rest is only for when they fail.
    let exact = if hid_present || !res.is_empty() { crate::laptop::hid_places() } else { Vec::new() };
    let ctrls = controllers(&exact);
    if ctrls.is_empty() {
        if !res.is_empty() {
            serial_println!("[INFO] I2C: el ACPI lista {} dispositivos pero no hay controlador DesignWare", res.len());
        }
        return false;
    }
    serial_println!(
        "[OK] I2C: {} controlador(es) [{}], {} dispositivo(s) en ACPI{}",
        ctrls.len(),
        ctrls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", "),
        res.len(),
        if hid_present { ", hay HID sobre I2C (PNP0C50)" } else { "" }
    );
    for r in &res {
        serial_println!(
            "[I2C]   {} dirección {:#04x} a {} kHz{}",
            r.controller, r.address, r.speed / 1000, if r.hid { " (HID)" } else { "" }
        );
    }

    let mut buses: Vec<Bus> = ctrls
        .into_iter()
        .map(|ctrl| Bus { ctrl, devs: Vec::new(), turn: 0, reading: false, want: 0, parts: 1, buf: Vec::new(), got: 0, started_ms: 0 })
        .collect();
    let names: Vec<&str> = buses.iter().map(|b| b.ctrl.name.as_str()).collect();
    let (listed, usual) = candidates(&res, &names, hid_present);
    for h in &exact {
        let place = |c: &Dw| {
            h.pci.is_some_and(|(s, f)| c.name.ends_with(&alloc::format!("(00:{:02x}.{})", s, f))) || h.base == Some(c.base as u32)
        };
        let Some(b) = buses.iter_mut().find(|b| place(&b.ctrl)) else { continue };
        let dev = unsafe { start_device(&b.ctrl, h.address, true, h.register) };
        b.devs.extend(dev);
    }
    let found = buses.iter().any(|b| !b.devs.is_empty());
    for (i, addr) in listed.into_iter().filter(|_| !found) {
        let dev = unsafe { start_device(&buses[i].ctrl, addr, true, None) };
        buses[i].devs.extend(dev);
    }
    if buses.iter().all(|b| b.devs.is_empty()) {
        for (i, addr) in usual {
            if let Some(d) = unsafe { start_device(&buses[i].ctrl, addr, false, None) } {
                buses[i].devs.push(d);
                break;
            }
        }
    }
    buses.retain(|b| !b.devs.is_empty());
    if buses.is_empty() {
        serial_println!("[INFO] I2C: ningún dispositivo respondió como touchpad HID");
        return false;
    }
    *BUSES.lock() = buses;
    timer::set_tick_hook(tick);
    true
}

pub fn present() -> bool {
    !BUSES.lock().is_empty()
}

/// (reports received, I2C errors) of the touchpads, if there are any.
pub fn stats() -> Option<(u64, u32)> {
    let b = BUSES.lock();
    (!b.is_empty()).then(|| b.iter().flat_map(|b| &b.devs).fold((0, 0), |s, d| (s.0 + d.reports, s.1 + d.errors)))
}

/// Reads and the last report of each one, for the boot log.
pub fn details() -> String {
    let mut s = String::new();
    for d in BUSES.lock().iter().flat_map(|b| &b.devs) {
        s += &alloc::format!("  I2C {:#04x}: {} lecturas, {} informes, {} fallos ({} seguidos), último {:02x?}; {} sin entender {:02x?}\n", d.addr, d.reads, d.reports, d.errors, d.fails, d.last, d.odd, d.odd_last);
    }
    s
}

pub fn summary() -> Option<String> {
    SUMMARY.lock().clone()
}

/// On every tick of the clock: finishes the reads in flight and starts the next ones. Never
/// waits: the controllers move the bytes between one tick and the next.
fn tick() {
    for b in BUSES.lock().iter_mut() {
        unsafe { b.poll() };
    }
}

/// Called from the UI loop: wakes up devices that stopped answering.
pub fn poll() {
    let now = timer::uptime_ms();
    for b in BUSES.lock().iter_mut() {
        let Bus { ctrl, devs, reading, .. } = b;
        for d in devs.iter_mut().filter(|d| d.fails >= 40 && now > d.woken_ms + 3000) {
            d.woken_ms = now;
            *reading = false;
            let [cl, ch] = d.cmd.to_le_bytes();
            unsafe {
                let _ = ctrl.setup();
                if ctrl.xfer(d.addr, &[cl, ch, 0x00, 0x08], &mut []).is_ok() {
                    settle(ctrl, d.addr, d.cmd, d.data, &d.pointer);
                }
            }
        }
    }
}

impl Bus {
    unsafe fn poll(&mut self) {
        let now = timer::uptime_ms();
        for d in self.devs.iter_mut() {
            d.pointer.tick();
        }
        let c = &self.ctrl;
        if self.reading {
            let d = &mut self.devs[self.turn];
            while self.got < self.want && c.r(IC_STATUS) & ST_RFNE != 0 {
                self.buf[self.got] = c.r(IC_DATA_CMD) as u8;
                self.got += 1;
            }
            if c.r(IC_RAW_INTR_STAT) & INTR_TX_ABRT != 0 {
                let _ = c.r(IC_CLR_INTR);
                d.failed(now);
            } else if self.got >= self.want {
                d.fails = 0;
                d.busy = false;
                for part in self.buf[..self.got].chunks(self.want / self.parts) {
                    d.input(part);
                }
            } else if now > self.started_ms + 50 {
                // Stuck: reset the controller state and try again later.
                d.failed(now);
                let _ = c.setup();
            } else {
                return;
            }
            self.reading = false;
        }
        // Whose turn is it? One that failed waits a little: it may be asleep.
        let n = self.devs.len();
        let Some(next) = (1..=n).map(|k| (self.turn + k) % n).find(|&k| now >= self.devs[k].retry_ms) else { return };
        self.turn = next;
        let d = &mut self.devs[next];
        // The whole input report in one go, if the FIFOs hold it; else blocking.
        if d.size <= c.tx_depth && d.size <= c.rx_depth {
            if !c.target(d.addr) {
                d.failed(now);
                return;
            }
            // Many touchpads send a report for each finger: while they talk, two at a time.
            let parts = if d.busy && 2 * d.size <= c.tx_depth.min(c.rx_depth) { 2 } else { 1 };
            for k in 1..=parts * d.size {
                c.w(IC_DATA_CMD, CMD_READ | if k % d.size == 0 { CMD_STOP } else { 0 });
            }
            d.reads += parts as u64;
            self.buf.resize((parts * d.size).max(self.buf.len()), 0);
            (self.reading, self.want, self.parts, self.got, self.started_ms) = (true, parts * d.size, parts, 0, now);
        } else if now >= self.started_ms + 8 {
            self.started_ms = now;
            self.buf.resize(d.size.max(self.buf.len()), 0);
            match c.xfer(d.addr, &[], &mut self.buf[..d.size]) {
                Ok(()) => {
                    d.fails = 0;
                    d.input(&self.buf[..d.size])
                }
                Err(_) => d.failed(now),
            }
        }
    }
}

impl Dev {
    fn failed(&mut self, now: u64) {
        self.errors = self.errors.saturating_add(1);
        self.fails = self.fails.saturating_add(1);
        self.busy = false;
        self.retry_ms = now + if self.fails > 5 { 24 } else { 0 };
    }

    /// One input report, with its 2-byte length first.
    fn input(&mut self, raw: &[u8]) {
        let n = raw.len().min(self.last.len());
        let understood = match touchpad::unwrap_i2c(raw, self.max) {
            Ok(None) => return,
            Ok(Some(report)) => {
                self.last = [0; 16];
                self.last[..n].copy_from_slice(&raw[..n]);
                let good = self.pointer.report(report);
                if good && self.pointer.pad.is_some() {
                    crate::ps2::pad_replaced();
                }
                good
            }
            Err(()) => false,
        };
        if understood {
            self.reports += 1;
            self.busy = true;
        } else {
            self.odd += 1;
            self.odd_last = [0; 16];
            self.odd_last[..n].copy_from_slice(&raw[..n]);
        }
    }
}
