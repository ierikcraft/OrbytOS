//! The light behind the screen of laptops with Intel graphics. The firmware has it running; only
//! the time it is lit in each pulse is changed, so no driver of the whole chip is needed.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::memory::SpinLock;
use crate::{pci, serial_println};

#[derive(Clone, Copy, PartialEq)]
enum Style {
    /// Up to 2012 (Ironlake to Ivy Bridge): the pulse in the processor, its length in the bridge.
    Old,
    /// 2013 to 2017: both in one register of the bridge.
    Middle,
    /// Since 2018: a register each.
    New,
}

#[derive(Clone, Copy)]
struct Light {
    base: u64,
    style: Style,
    /// The second of the two there may be is 0x100 further on.
    second: u64,
    full: u32,
}

static LIGHT: SpinLock<Option<Light>> = SpinLock::new(None);
/// The value the firmware left, for the log.
static FOUND: AtomicU64 = AtomicU64::new(0);

const CTL: u64 = 0xC8250;
const FREQ: u64 = 0xC8254;
const DUTY: u64 = 0xC8258;
const CPU_CTL: u64 = 0x48250;
const CPU_DUTY: u64 = 0x48254;

impl Light {
    fn r(&self, o: u64) -> u32 {
        unsafe { read_volatile((self.base + o) as *const u32) }
    }
    fn w(&self, o: u64, v: u32) {
        unsafe { write_volatile((self.base + o) as *mut u32, v) }
    }
    fn duty(&self) -> u32 {
        match self.style {
            Style::Old => self.r(CPU_DUTY) & 0xFFFF,
            Style::Middle => self.r(FREQ) & 0xFFFF,
            Style::New => self.r(DUTY + self.second),
        }
    }
    fn set(&self, duty: u32) {
        match self.style {
            Style::Old => self.w(CPU_DUTY, self.r(CPU_DUTY) & !0xFFFF | duty),
            Style::Middle => self.w(FREQ, self.full << 16 | duty),
            Style::New => self.w(DUTY + self.second, duty),
        }
    }
}

/// How the bridge that goes with the graphics does it, by its number.
fn style() -> Option<Style> {
    let isa = pci::devices().into_iter().find(|d| d.vendor_id == 0x8086 && d.bus == 0 && d.slot == 0x1F && d.func == 0)?;
    Some(match isa.device_id & 0xFF80 {
        0x3B00 | 0x1C00 | 0x1E00 => Style::Old,
        0x8C00 | 0x9C00 | 0x8C80 | 0x9C80 | 0xA100 | 0x9D00 | 0xA280 => Style::Middle,
        0xA300 | 0x9D80 | 0x0280 | 0x0680 | 0x3480 | 0x3880 | 0xA080 | 0x4380 | 0x4D80 | 0x4B00 | 0x7A00 | 0x7A80 | 0x5180 | 0x5480
        | 0x7E00 | 0x7E80 | 0xA880 | 0xAE00 | 0x7700 | 0x7F00 | 0x5A80 | 0x3180 | 0x3100 => Style::New,
        _ => return None,
    })
}

pub fn init() {
    let gpu = pci::devices().into_iter().find(|d| d.vendor_id == 0x8086 && d.bus == 0 && d.slot == 2 && d.class_code == 3);
    let (Some(gpu), Some(style)) = (gpu, style()) else { return };
    // The first 16 MB hold the registers. It is already on: this is the screen we are drawing on.
    let Some(base) = pci::mem_bar(&gpu, 0) else { return };
    if !crate::paging::map_mmio(base + CTL & !0xFFF, 0x1000) || !crate::paging::map_mmio(base + CPU_CTL & !0xFFF, 0x1000) {
        return;
    }
    let mut l = Light { base, style, second: 0, full: 0 };
    let bridge = l.r(CTL);
    let on = |l: &Light| match style {
        Style::Old => l.r(CPU_CTL) >> 31 != 0,
        _ => l.r(CTL + l.second) >> 31 != 0,
    };
    if style == Style::New && !on(&l) {
        l.second = 0x100;
    }
    let raw = (l.r(CTL + l.second), l.r(FREQ + l.second), l.r(DUTY + l.second));
    if raw.0 == u32::MAX || !on(&l) {
        serial_println!("[INFO] Brillo: la luz de la pantalla no la lleva la gráfica Intel ({:x?})", raw);
        return;
    }
    // On the first of these the pulse may still be in the processor.
    if style == Style::Middle && bridge & 1 << 30 == 0 && l.r(CPU_CTL) >> 31 != 0 {
        l.style = Style::Old;
    }
    l.full = if style == Style::New { raw.1 } else { raw.1 >> 16 };
    if l.full < 100 || l.duty() > l.full {
        serial_println!("[INFO] Brillo: valores raros ({:x?})", raw);
        return;
    }
    FOUND.store((l.full as u64) << 32 | l.duty() as u64, Ordering::Relaxed);
    serial_println!("[OK] Brillo: gráfica Intel [{:04x}], {} de {}", gpu.device_id, l.duty(), l.full);
    *LIGHT.lock() = Some(l);
}

pub fn present() -> bool {
    LIGHT.lock().is_some()
}

/// 0 to 100. 0 is dim, not dark.
pub fn set(percent: u8) {
    if let Some(l) = *LIGHT.lock() {
        // The eye sees much more difference between the low ones.
        let p = percent.min(100) as u64;
        let share = 4 * 10_000 / 100 + p * p * 96 / 100;
        l.set((l.full as u64 * share / 10_000) as u32);
    }
}

pub fn off() {
    if let Some(l) = *LIGHT.lock() {
        l.set(0);
    }
}
