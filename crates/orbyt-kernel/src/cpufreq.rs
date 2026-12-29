//! Processor speed. Without anybody asking for more, a PC stays at whatever its firmware left:
//! often far from what it can do. In a virtual machine the host takes care of it.

use core::arch::asm;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::io::cpuid;

unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags));
    (hi as u64) << 32 | lo as u64
}

unsafe fn wrmsr(msr: u32, v: u64) {
    asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack, preserves_flags));
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    None,
    /// Intel Speed Shift: the processor chooses, between the limits it is given.
    Shift,
    /// Intel SpeedStep: a fixed speed is asked for (and turbo, if it has it).
    Step,
    /// AMD: the fastest of its table; the boost comes on its own.
    Amd,
}

fn way() -> Way {
    let one = cpuid(1, 0);
    let max = cpuid(0, 0);
    // Nor in the safe mode: there everything stays as the firmware left it.
    if one.ecx & 1 << 31 != 0 || crate::guard::level() > 0 {
        return Way::None;
    }
    match max.ebx {
        // GenuineIntel
        0x756E_6547 if max.eax >= 6 && cpuid(6, 0).eax & 1 << 7 != 0 => Way::Shift,
        // With AVX, all of them have these registers.
        0x756E_6547 if max.eax >= 6 && one.ecx & 1 << 7 != 0 && one.ecx & 1 << 28 != 0 => Way::Step,
        // AuthenticAMD
        0x6874_7541 if cpuid(0x8000_0000, 0).eax >= 0x8000_0007 && cpuid(0x8000_0007, 0).edx & 1 << 7 != 0 => Way::Amd,
        _ => Way::None,
    }
}

/// Asks for all the speed there is when there is work. For each CPU, on itself.
pub fn faster() {
    unsafe {
        match way() {
            Way::None => {}
            Way::Shift => {
                wrmsr(0x770, 1);
                let caps = rdmsr(0x771);
                let (top, low) = (caps & 0xFF, caps >> 24 & 0xFF);
                // From the lowest to the highest, leaning towards speed if it can lean.
                let lean = if cpuid(6, 0).eax & 1 << 10 != 0 { 0x40 << 24 } else { 0 };
                if top != 0 {
                    wrmsr(0x774, low.max(1) | top << 8 | lean);
                }
            }
            Way::Step => {
                let misc = rdmsr(0x1A0);
                if misc & 1 << 16 == 0 {
                    // Locked by the firmware: then it cannot be asked for.
                    if misc & 1 << 20 != 0 {
                        return;
                    }
                    wrmsr(0x1A0, misc | 1 << 16);
                }
                let turbo = cpuid(6, 0).eax & 1 << 1 != 0;
                let top = if turbo { rdmsr(0x1AD) & 0xFF } else { rdmsr(0xCE) >> 8 & 0xFF };
                if top != 0 {
                    wrmsr(0x199, top << 8);
                }
            }
            Way::Amd => {
                // The fastest the firmware allows now.
                let best = rdmsr(0xC001_0061) & 7;
                wrmsr(0xC001_0062, best);
            }
        }
    }
}

/// Real speed of this CPU while it works, in MHz, measured for some milliseconds.
pub fn measure(ms: u64) -> Option<u64> {
    let max = cpuid(0, 0).eax;
    if cpuid(1, 0).ecx & 1 << 31 != 0 || max < 6 || cpuid(6, 0).ecx & 1 == 0 {
        return None;
    }
    let read = || unsafe { (rdmsr(0xE8), rdmsr(0xE7), crate::io::rdtsc()) };
    let t0 = crate::timer::now_ns();
    let (a0, m0, c0) = read();
    while crate::timer::now_ns() < t0 + ms * 1_000_000 {
        core::hint::spin_loop();
    }
    let ((a, m, c), ns) = (read(), crate::timer::now_ns() - t0);
    let (a, m) = (a.wrapping_sub(a0), m.wrapping_sub(m0));
    // The second counter goes at the clock's own pace.
    (m != 0 && ns != 0).then(|| (c.wrapping_sub(c0) as u128 * a as u128 / m as u128 * 1000 / ns as u128) as u64)
}

/// For the boot CPU: asks for speed and says what came of it.
pub fn init() {
    static DONE: AtomicU8 = AtomicU8::new(0);
    if DONE.swap(1, Ordering::Relaxed) != 0 {
        return;
    }
    let how = match way() {
        Way::None => return crate::serial_println!("[INFO] Velocidad del procesador: la lleva otro (máquina virtual, modo seguro o modelo sin control)"),
        Way::Shift => "Speed Shift",
        Way::Step => "SpeedStep",
        Way::Amd => "tabla de AMD",
    };
    let before = measure(5);
    faster();
    let after = measure(10);
    crate::serial_println!("[OK] Velocidad del procesador ({}): de {:?} a {:?} MHz", how, before, after);
}
