//! HPET (High Precision Event Timer).
//!
//! The kernel ticks with the 8254 PIT on IRQ0. Many recent Intel platforms gate the PIT's
//! clock off ("8254 clock gating"), so IRQ0 never fires and the system clock stands still.
//! After interrupts are enabled the kernel checks that the PIT really ticks, timing it with
//! the HPET main counter; if it does not, HPET timer 0 takes over IRQ0 in "legacy
//! replacement" mode, which wires it to the same PIC line, so nothing else changes.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::serial_println;

const GCAP: u64 = 0x000;
const GCONF: u64 = 0x010;
const COUNTER: u64 = 0x0F0;
const T0_CONF: u64 = 0x100;
const T0_CMP: u64 = 0x108;

const CONF_ENABLE: u64 = 1 << 0;
const CONF_LEGACY: u64 = 1 << 1;
const LEG_RT_CAP: u64 = 1 << 15;

const TN_INT_ENB: u64 = 1 << 2;
const TN_PERIODIC: u64 = 1 << 3;
const TN_PER_CAP: u64 = 1 << 4;
const TN_VAL_SET: u64 = 1 << 6;

static BASE: AtomicU64 = AtomicU64::new(0);
/// Counter period in femtoseconds.
static PERIOD_FS: AtomicU64 = AtomicU64::new(0);
static DRIVES_IRQ0: AtomicBool = AtomicBool::new(false);

unsafe fn rd(off: u64) -> u64 {
    read_volatile((BASE.load(Ordering::Relaxed) + off) as *const u64)
}
unsafe fn wr(off: u64, v: u64) {
    write_volatile((BASE.load(Ordering::Relaxed) + off) as *mut u64, v)
}

/// Starts the HPET main counter (no interrupts yet). `base` comes from the ACPI HPET table.
pub fn init(base: u64) -> bool {
    if !crate::paging::map_mmio(base, 1024) {
        return false;
    }
    BASE.store(base, Ordering::Relaxed);
    unsafe {
        let cap = rd(GCAP);
        let period = cap >> 32;
        // The spec allows at most 100 ns per count; 0 or all-ones means no HPET there.
        if period == 0 || period > 100_000_000 || cap == u64::MAX {
            BASE.store(0, Ordering::Relaxed);
            return false;
        }
        PERIOD_FS.store(period, Ordering::Relaxed);
        let conf = rd(GCONF);
        wr(GCONF, conf | CONF_ENABLE);
        serial_println!(
            "[OK] HPET en {:#x}: {} MHz, {} temporizadores{}",
            base,
            1_000_000_000 / period,
            ((cap >> 8) & 0x1F) + 1,
            if cap & LEG_RT_CAP != 0 { ", modo legado" } else { "" }
        );
    }
    true
}

pub fn present() -> bool {
    PERIOD_FS.load(Ordering::Relaxed) != 0
}

/// The counter now and femtoseconds per count, if there is one.
pub fn raw() -> Option<(u64, u64)> {
    present().then(|| (unsafe { read_volatile((BASE.load(Ordering::Relaxed) + COUNTER) as *const u32) } as u64, PERIOD_FS.load(Ordering::Relaxed)))
}

pub fn drives_irq0() -> bool {
    DRIVES_IRQ0.load(Ordering::Relaxed)
}

/// Nanoseconds counted by the HPET since it started (0 without HPET).
pub fn now_ns() -> u64 {
    if !present() {
        return 0;
    }
    let c = unsafe { rd(COUNTER) } as u128;
    (c * PERIOD_FS.load(Ordering::Relaxed) as u128 / 1_000_000) as u64
}

/// Busy-waits `ms` milliseconds on the HPET counter.
pub fn spin_ms(ms: u64) {
    let end = now_ns() + ms * 1_000_000;
    while now_ns() < end {
        core::hint::spin_loop();
    }
}

/// Makes HPET timer 0 raise IRQ0 every `period_ms` milliseconds instead of the PIT.
pub fn take_over_irq0(period_ms: u64) -> bool {
    if !present() {
        return false;
    }
    unsafe {
        let cap = rd(GCAP);
        let t0 = rd(T0_CONF);
        if cap & LEG_RT_CAP == 0 || t0 & TN_PER_CAP == 0 {
            serial_println!("[WARN] HPET: sin modo legado o periódico");
            return false;
        }
        let ticks = period_ms * 1_000_000_000_000 / PERIOD_FS.load(Ordering::Relaxed);
        let conf = rd(GCONF);
        wr(GCONF, conf & !(CONF_ENABLE | CONF_LEGACY));
        wr(COUNTER, 0);
        wr(T0_CONF, (t0 & !0x7F00) | TN_INT_ENB | TN_PERIODIC | TN_VAL_SET);
        wr(T0_CMP, ticks);
        wr(T0_CMP, ticks);
        wr(GCONF, conf | CONF_ENABLE | CONF_LEGACY);
    }
    DRIVES_IRQ0.store(true, Ordering::Relaxed);
    true
}

/// Ticks that come in some 60 ms.
#[cfg(not(target_arch = "wasm32"))]
fn ticks_in_60ms() -> u64 {
    let t0 = crate::timer::interrupts();
    if crate::timer::reference::spin(60).is_none() {
        // Without any clock to compare with: 100 ms at 3 GHz.
        let start = crate::io::rdtsc();
        while crate::io::rdtsc().wrapping_sub(start) < 300_000_000 {
            core::hint::spin_loop();
        }
    }
    crate::timer::interrupts() - t0
}

#[cfg(target_arch = "wasm32")]
pub fn ensure_system_tick() {}

/// Checks (with interrupts on) that the system ticks, and if it does not finds something that
/// makes it: the PIT; the HPET in its place; the same two after wiring the old interrupt
/// controller to the processor, which some firmware leaves cut off; and at last the timer that
/// every processor has inside, with the keyboard asked on each tick because its interrupts do
/// not come either. 60 ms at 250 Hz are 15 ticks.
#[cfg(not(target_arch = "wasm32"))]
pub fn ensure_system_tick() {
    let (hpet, lapic) = (option_env!("ORBYT_FORCE_HPET").is_some(), option_env!("ORBYT_FORCE_LAPIC").is_some());
    if lapic {
        // Test builds: a machine without the old interrupts.
        unsafe { crate::io::outb(0x21, 0xFF) };
    }
    for wired in [false, true] {
        if wired {
            serial_println!("[INFO] Reloj: sin interrupciones; conecto el controlador antiguo al procesador");
            if !crate::smp::wire_old_interrupts() {
                break;
            }
        }
        let got = ticks_in_60ms();
        if got >= 5 && !hpet {
            serial_println!("[OK] Reloj: el {} funciona ({} ticks en 60 ms)", if drives_irq0() { "HPET" } else { "PIT" }, got);
            return;
        }
        serial_println!("[INFO] Reloj: {} ticks en 60 ms; pruebo el HPET", got);
        if !drives_irq0() && take_over_irq0(crate::timer::MS_PER_TICK) {
            let got = ticks_in_60ms();
            if got >= 5 {
                serial_println!("[OK] Reloj: HPET en IRQ0 ({} ticks en 60 ms)", got);
                return;
            }
        }
    }
    let on = crate::smp::tick_from_lapic();
    let got = ticks_in_60ms();
    serial_println!("[{}] Reloj: temporizador del procesador ({} ticks en 60 ms)", if on && got >= 5 { "OK" } else { "ERR" }, got);
}
