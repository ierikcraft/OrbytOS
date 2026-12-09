use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::io::{hlt, interrupts_enabled, outb};

pub const PIT_HZ: u64 = 250;
pub const MS_PER_TICK: u64 = 1000 / PIT_HZ; // 4 ms

static TICKS: AtomicU64 = AtomicU64::new(0);

pub unsafe fn init() {
    let divisor: u16 = (1_193_182 / PIT_HZ) as u16; // 4772 -> ~250.04 Hz
    outb(0x43, 0x36); // Channel 0, lobyte/hibyte, square wave
    outb(0x40, (divisor & 0xFF) as u8);
    outb(0x40, (divisor >> 8) as u8);
}

/// Optional callback run on every PIT tick (inside the IRQ; must not allocate or lock).
static TICK_HOOK: AtomicUsize = AtomicUsize::new(0);

pub fn set_tick_hook(f: fn()) {
    TICK_HOOK.store(f as usize, Ordering::Release);
}

#[inline]
pub fn on_irq0() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    crate::stackguard::check();
    let hook = TICK_HOOK.load(Ordering::Acquire);
    if hook != 0 {
        let f: fn() = unsafe { core::mem::transmute(hook) };
        f();
    }
}

#[inline]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

#[inline]
pub fn uptime_ms() -> u64 {
    ticks() * MS_PER_TICK
}

pub fn sleep_ms(ms: u64) {
    let target = uptime_ms() + ms;
    if interrupts_enabled() {
        while uptime_ms() < target {
            unsafe { hlt() };
        }
    } else {
        // Fallback busy spin if interrupts are disabled
        let start = crate::io::rdtsc();
        let approx_cycles = ms.saturating_mul(2_000_000);
        while crate::io::rdtsc().wrapping_sub(start) < approx_cycles {
            core::hint::spin_loop();
        }
    }
}
