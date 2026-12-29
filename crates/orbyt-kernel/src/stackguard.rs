//! Kernel stack protection.
//!
//! The kernel runs on one big static stack set up by the bootloader. There is no guard
//! page (paging is the firmware's identity map), so an overflow would silently overwrite
//! other kernel memory and end in a triple fault (VirtualBox "critical error", no crash
//! screen). Two defences:
//!
//! 1. `remaining()` / `low()`: deep recursive code (web engine, JavaKit, OrbytScript)
//!    checks how much stack is left and stops descending before it runs out.
//! 2. A canary zone at the bottom of the stack, checked on every timer tick. If it has
//!    been touched we panic while there is still room, so the user sees the
//!    "OrbytOS couldnt load" screen instead of the machine resetting.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static BOTTOM: AtomicU64 = AtomicU64::new(0);
static TOP: AtomicU64 = AtomicU64::new(0);
static TRIPPED: AtomicBool = AtomicBool::new(false);

/// Lowest address of the kernel stack (0 before `init`).
pub fn kernel_bottom() -> u64 {
    BOTTOM.load(Ordering::Relaxed)
}

const CANARY: u64 = 0x5AFE_57AC_C0DE_F00D;
/// Bytes at the bottom of the stack filled with the canary pattern.
const CANARY_BYTES: u64 = 64 * 1024;
/// Only the top part of the zone (closest to the live stack) is checked each tick.
const CHECK_WORDS: u64 = 64;

/// Registers the stack bounds and paints the canary zone. Called once, first thing,
/// while running near the top of that stack.
///
/// # Safety
/// `bottom..top` must be the stack the kernel is currently running on.
pub unsafe fn init(bottom: u64, top: u64) {
    if top <= bottom + CANARY_BYTES * 2 {
        return;
    }
    let words = (CANARY_BYTES / 8) as usize;
    let p = bottom as *mut u64;
    for i in 0..words {
        core::ptr::write_volatile(p.add(i), CANARY);
    }
    BOTTOM.store(bottom, Ordering::Release);
    TOP.store(top, Ordering::Release);
}

/// WebAssembly: Rust keeps its addressable locals on a "shadow stack" in linear memory;
/// the address of a local is where that stack is now.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
fn rsp() -> u64 {
    let marker = 0u8;
    core::hint::black_box(&marker) as *const u8 as u64
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
fn rsp() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mov {}, rsp", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

static ALT_BOTTOM: AtomicU64 = AtomicU64::new(0);
static ALT_TOP: AtomicU64 = AtomicU64::new(0);
/// Bytes kept free at the bottom of an alternate stack (it has no canary zone).
const ALT_RESERVE: u64 = 32 * 1024;

/// Registers a secondary stack (e.g. the JavaKit interpreter's own stack) so that
/// `remaining()` also works while running on it. Pass `(0, 0)` to clear it.
pub fn set_alt_stack(bottom: u64, top: u64) {
    ALT_BOTTOM.store(bottom, Ordering::Release);
    ALT_TOP.store(top, Ordering::Release);
}

/// Usable stack bytes left on the current stack (`usize::MAX` if unknown).
#[inline]
pub fn remaining() -> usize {
    let sp = rsp();
    let ab = ALT_BOTTOM.load(Ordering::Relaxed);
    if ab != 0 && sp >= ab && sp <= ALT_TOP.load(Ordering::Relaxed) {
        let floor = ab + ALT_RESERVE;
        return if sp <= floor { 0 } else { (sp - floor) as usize };
    }
    let b = BOTTOM.load(Ordering::Relaxed);
    #[cfg(target_arch = "wasm32")]
    if let Some((lo, hi)) = crate::thread::current_stack() {
        // OrbytOS Web: a background thread's stack (nothing traps if it overflows).
        if sp >= lo && sp <= hi {
            let floor = lo + ALT_RESERVE;
            return if sp <= floor { 0 } else { (sp - floor) as usize };
        }
    }
    if b == 0 || sp < b || sp > TOP.load(Ordering::Relaxed) {
        // Unknown stack (e.g. the double-fault IST stack): don't block.
        return usize::MAX;
    }
    let floor = b + CANARY_BYTES;
    if sp <= floor {
        0
    } else {
        (sp - floor) as usize
    }
}

/// True when fewer than `min` bytes of stack remain: recursive code should stop going deeper.
#[inline]
pub fn low(min: usize) -> bool {
    remaining() < min
}

/// Standard margin for recursive engines (web layout/paint, JS interpreter…).
pub const ENGINE_MARGIN: usize = 512 * 1024;

/// Convenience: `true` if a recursive engine must stop descending now.
#[inline]
pub fn engine_low() -> bool {
    low(ENGINE_MARGIN)
}

/// Total stack size and the deepest point reached so far (for diagnostics).
pub fn stats() -> (usize, usize) {
    let b = BOTTOM.load(Ordering::Relaxed);
    let t = TOP.load(Ordering::Relaxed);
    if b == 0 {
        return (0, 0);
    }
    let p = b as *const u64;
    let words = ((t - b) / 8) as usize;
    let mut untouched = 0usize;
    for i in 0..words {
        if unsafe { core::ptr::read_volatile(p.add(i)) } == CANARY || unsafe { core::ptr::read_volatile(p.add(i)) } == 0 {
            untouched += 1;
        } else {
            break;
        }
    }
    let total = (t - b) as usize;
    (total, total - untouched * 8)
}

/// Called from the timer interrupt: panics if the live stack reached the canary zone.
#[inline]
pub fn check() {
    let b = BOTTOM.load(Ordering::Relaxed);
    if b == 0 || TRIPPED.load(Ordering::Relaxed) {
        return;
    }
    let top_of_zone = (b + CANARY_BYTES) as *const u64;
    for i in 1..=CHECK_WORDS as usize {
        if unsafe { core::ptr::read_volatile(top_of_zone.sub(i)) } != CANARY {
            TRIPPED.store(true, Ordering::Relaxed);
            panic!("Desbordamiento de pila del kernel: una página o programa era demasiado complejo (recursión demasiado profunda).");
        }
    }
}

/// Current stack position (OrbytOS Web uses it to register the shadow stack).
pub fn current_sp() -> u64 {
    rsp()
}
