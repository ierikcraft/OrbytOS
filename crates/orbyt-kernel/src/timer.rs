use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::io::{interrupts_enabled, outb};

pub const PIT_HZ: u64 = 250;
pub const MS_PER_TICK: u64 = 1000 / PIT_HZ; // 4 ms

static TICKS: AtomicU64 = AtomicU64::new(0);

pub unsafe fn init() {
    let divisor: u16 = (1_193_182 / PIT_HZ) as u16; // 4772 -> ~250.04 Hz
    outb(0x43, 0x36); // Channel 0, lobyte/hibyte, square wave
    outb(0x40, (divisor & 0xFF) as u8);
    outb(0x40, (divisor >> 8) as u8);
}

/// Callbacks run on every tick (inside the IRQ; they must not allocate or block). Several
/// drivers use it at once (HDA audio refill, the mouse cursor overlay), so it is a list.
const MAX_HOOKS: usize = 8;
static TICK_HOOKS: [AtomicUsize; MAX_HOOKS] =
    [const { AtomicUsize::new(0) }; MAX_HOOKS];

/// Adds `f` to the tick callbacks (once; a second call with the same function does nothing).
pub fn set_tick_hook(f: fn()) {
    let v = f as usize;
    if TICK_HOOKS.iter().any(|h| h.load(Ordering::Acquire) == v) {
        return;
    }
    for h in &TICK_HOOKS {
        if h.compare_exchange(0, v, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return;
        }
    }
}

/// Takes `f` out of the tick callbacks.
pub fn clear_tick_hook(f: fn()) {
    for h in &TICK_HOOKS {
        let _ = h.compare_exchange(f as usize, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

#[inline]
pub fn on_irq0() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    #[cfg(not(target_arch = "wasm32"))]
    if tsc::on() {
        crate::smp::tick_at(tsc::now_ms());
    }
    run_hooks();
}

/// What every tick does besides counting: the stack check and the driver callbacks.
#[inline]
pub fn run_hooks() {
    crate::stackguard::check();
    for h in &TICK_HOOKS {
        let hook = h.load(Ordering::Acquire);
        if hook != 0 {
            let f: fn() = unsafe { core::mem::transmute(hook) };
            f();
        }
    }
}

#[inline]
pub fn ticks() -> u64 {
    #[cfg(target_arch = "wasm32")]
    crate::web::sync_clock();
    #[cfg(not(target_arch = "wasm32"))]
    if tsc::on() {
        return uptime_ms() / MS_PER_TICK;
    }
    TICKS.load(Ordering::Relaxed)
}

/// Timer interrupts counted since start. With the TSC as the clock this may fall behind the
/// time (a virtual machine can deliver them late).
pub fn interrupts() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Nanoseconds since start; with the TSC as the clock, exact at any moment.
#[inline]
pub fn now_ns() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    if tsc::on() {
        return tsc::now_ns();
    }
    ticks() * MS_PER_TICK * 1_000_000
}

/// A clock that needs neither interrupts nor to be told its rate: the HPET's counter or, without
/// it, ACPI's, that every PC has. For measuring the others at start.
#[cfg(not(target_arch = "wasm32"))]
pub mod reference {
    use crate::io::{inl, rdtsc};

    /// Counter now, its mask, and femtoseconds per count.
    fn read() -> Option<(u64, u64, u64)> {
        if let Some((c, fs)) = crate::hpet::raw() {
            return Some((c, u32::MAX as u64, fs));
        }
        let i = crate::acpi::info();
        if i.pm_timer == 0 {
            return None;
        }
        let mask = if i.pm_timer_32 { u32::MAX as u64 } else { 0xFF_FFFF };
        Some((unsafe { inl(i.pm_timer) } as u64 & mask, mask, 279_365_115))
    }

    /// The counter and the TSC at the same moment: the closest of a few tries.
    fn pair() -> Option<(u64, u64)> {
        (0..5)
            .filter_map(|_| {
                let a = rdtsc();
                let c = read()?.0;
                let b = rdtsc();
                Some((b.wrapping_sub(a), (c, a.wrapping_add(b.wrapping_sub(a) / 2))))
            })
            .min_by_key(|x| x.0)
            .map(|x| x.1)
    }

    /// Lets some `ms` go by (less than 1000) and tells how many TSC ticks and nanoseconds they
    /// were. `None` if there is no such clock, or it stands still.
    pub fn spin(ms: u64) -> Option<(u64, u64)> {
        let (_, mask, fs) = read()?;
        let (c0, t0) = pair()?;
        let want = ms * 1_000_000;
        let ns = |c: u64| (c.wrapping_sub(c0) & mask) as u128 * fs as u128 / 1_000_000;
        while ns(read()?.0) < want as u128 {
            // No PC goes over 10 GHz.
            if rdtsc().wrapping_sub(t0) > want * 10 + 50_000_000 {
                return None;
            }
            core::hint::spin_loop();
        }
        let (c1, t1) = pair()?;
        Some((t1.wrapping_sub(t0), ns(c1) as u64))
    }
}

/// Time from the TSC. Interrupts only wake things up: counting them says how late the
/// timer is, not what time it is (VirtualBox, short of time for a thousand timer
/// interrupts a second, held back its PIT, HPET and local APIC timers together, and the
/// whole system ran at half speed). The TSC keeps real time in virtual machines and in
/// every processor with an "invariant" one. Its rate is asked for and, on real machines whose
/// processor does not say it (all AMD and many Intel), measured.
#[cfg(not(target_arch = "wasm32"))]
pub mod tsc {
    use super::*;
    use crate::io::{cpuid, rdtsc};
    use core::sync::atomic::AtomicBool;

    static ON: AtomicBool = AtomicBool::new(false);
    /// Nanoseconds per TSC tick, 32.32 fixed point.
    static MULT: AtomicU64 = AtomicU64::new(0);
    static BASE: AtomicU64 = AtomicU64::new(0);
    static BASE_NS: AtomicU64 = AtomicU64::new(0);
    /// What each CPU adds to its own TSC to get the boot CPU's.
    static OFFSET: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
    /// The boot CPU's TSC, while the others are starting.
    static REFERENCE: AtomicU64 = AtomicU64::new(0);
    /// The last millisecond given: CPUs differ by a fraction of a microsecond, and time
    /// never goes back.
    static LAST_MS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub fn on() -> bool {
        ON.load(Ordering::Relaxed)
    }

    /// kvmclock's page (VirtualBox and KVM): its multiplier is the TSC's exact rate.
    #[repr(C, align(64))]
    struct PvClock([u32; 16]);
    static mut PV: PvClock = PvClock([0; 16]);

    fn rate_from_kvmclock() -> Option<u64> {
        let r = cpuid(0x4000_0000, 0);
        if r.ebx != 0x4B4D_564B || cpuid(0x4000_0001, 0).eax & (1 << 3) == 0 {
            return None; // not "KVMKVMKVM", or without the clock
        }
        unsafe {
            let p = &raw mut PV as *mut u32;
            let at = p as u64;
            core::arch::asm!("wrmsr", in("ecx") 0x4B56_4D01u32, in("eax") (at as u32) | 1, in("edx") (at >> 32) as u32);
            let t0 = rdtsc();
            // The host may fill it at the next exit.
            while p.add(6).read_volatile() == 0 && rdtsc().wrapping_sub(t0) < 50_000_000 {
                let _ = cpuid(0, 0);
            }
            let mul = p.add(6).read_volatile() as u64;
            let shift = p.add(7).read_volatile() as u8 as i8;
            core::arch::asm!("wrmsr", in("ecx") 0x4B56_4D01u32, in("eax") 0u32, in("edx") 0u32);
            if mul == 0 || !(-31..=31).contains(&shift) {
                return None;
            }
            // ns = (ticks << shift) * mul / 2^32
            Some(if shift >= 0 { mul << shift } else { mul >> -shift })
        }
    }

    fn rate_from_cpuid() -> Option<u64> {
        let hv = cpuid(1, 0).ecx & (1 << 31) != 0;
        let khz = if hv && cpuid(0x4000_0000, 0).eax >= 0x4000_0010 {
            cpuid(0x4000_0010, 0).eax as u64
        } else if !hv && cpuid(0x8000_0000, 0).eax >= 0x8000_0007 && cpuid(0x8000_0007, 0).edx & (1 << 8) != 0 && cpuid(0, 0).eax >= 0x15 {
            let r = cpuid(0x15, 0);
            if r.eax == 0 { 0 } else { r.ecx as u64 * r.ebx as u64 / r.eax as u64 / 1000 }
        } else {
            0
        };
        (200_000..10_000_000).contains(&khz).then(|| (1_000_000u64 << 32) / khz)
    }

    /// Real machines only: in a virtual one the measure itself may be interrupted for long.
    fn rate_measured() -> Option<u64> {
        let force = option_env!("ORBYT_FORCE_MEASURE").is_some();
        let invariant = cpuid(0x8000_0000, 0).eax >= 0x8000_0007 && cpuid(0x8000_0007, 0).edx & (1 << 8) != 0;
        if !force && (cpuid(1, 0).ecx & (1 << 31) != 0 || !invariant) {
            return None;
        }
        // The middle one of five: the firmware may steal some time from one or two.
        let mut m = [0u64; 5];
        for v in &mut m {
            let (ticks, ns) = super::reference::spin(20)?;
            *v = (((ns as u128) << 32) / ticks.max(1) as u128) as u64;
        }
        m.sort_unstable();
        let good = m[2] != 0 && m[3] - m[1] < m[2] / 200;
        crate::serial_println!("[INFO] Reloj: ritmo del TSC medido: {:?} ({})", m, if good { "vale" } else { "no coinciden" });
        good.then_some(m[2])
    }

    /// Makes the TSC the clock if its rate is known. Before the other CPUs start.
    pub fn init() {
        let force = option_env!("ORBYT_FORCE_MEASURE").is_some();
        let told = || rate_from_kvmclock().map(|m| (m, "kvmclock")).or_else(|| rate_from_cpuid().map(|m| (m, "CPUID")));
        let told = told();
        if force {
            // Test builds: how close the measure comes to what the machine says.
            crate::serial_println!("[INFO] Reloj: dicho {:?}, medido {:?}", told, rate_measured());
        }
        let (mult, from) = match told.or_else(|| rate_measured().map(|m| (m, "medida"))) {
            Some(x) => x,
            None => {
                crate::serial_println!("[INFO] Reloj: ritmo del TSC desconocido, se cuentan los ticks");
                return;
            }
        };
        let mhz = (1000u64 << 32) / mult;
        if !(200..10_000).contains(&mhz) {
            return;
        }
        MULT.store(mult, Ordering::Relaxed);
        BASE_NS.store(TICKS.load(Ordering::Relaxed) * MS_PER_TICK * 1_000_000, Ordering::Relaxed);
        BASE.store(rdtsc(), Ordering::Relaxed);
        ON.store(true, Ordering::Release);
        crate::serial_println!("[OK] Reloj: TSC a {} MHz (según {})", mhz, from);
    }

    /// The boot CPU, over and over while another starts: see [`align_cpu`].
    #[inline]
    pub fn publish() {
        REFERENCE.store(rdtsc(), Ordering::Release);
    }

    /// Finds out how far this CPU's TSC is from the boot CPU's.
    pub fn align_cpu(cpu: usize) {
        let (mut best, t0) = (i64::MIN, rdtsc());
        while rdtsc().wrapping_sub(t0) < 2_000_000 {
            // What is read was written a moment ago: the largest difference is the closest.
            let there = REFERENCE.load(Ordering::Acquire);
            if there != 0 {
                best = best.max(there.wrapping_sub(rdtsc()) as i64);
            }
            core::hint::spin_loop();
        }
        if let (Some(o), true) = (OFFSET.get(cpu), best != i64::MIN) {
            o.store(best as u64, Ordering::Release);
        }
    }

    /// How many ticks the TSCs of two CPUs differ (programs read them without asking).
    pub fn apart(a: usize, b: usize) -> u64 {
        let o = |c: usize| OFFSET[c & 15].load(Ordering::Relaxed);
        (o(a).wrapping_sub(o(b)) as i64).unsigned_abs()
    }

    /// This CPU's TSC now, the time then, and ns per tick (32.32).
    pub fn sample() -> (u64, u64, u64) {
        let off = OFFSET[crate::smp::cpu_index() & 15].load(Ordering::Relaxed);
        let (t, m) = (rdtsc(), MULT.load(Ordering::Relaxed));
        let d = t.wrapping_add(off).saturating_sub(BASE.load(Ordering::Relaxed));
        (t, BASE_NS.load(Ordering::Relaxed) + ((d as u128 * m as u128) >> 32) as u64, m)
    }

    #[inline]
    pub fn now_ns() -> u64 {
        sample().1
    }

    pub fn now_ms() -> u64 {
        let v = now_ns() / 1_000_000;
        let last = LAST_MS.load(Ordering::Relaxed);
        if v > last {
            LAST_MS.fetch_max(v, Ordering::Relaxed);
            v
        } else {
            last
        }
    }
}

#[inline]
/// OrbytOS Web: moves the tick counter forward to the browser's clock (never backwards).
#[cfg(target_arch = "wasm32")]
pub fn advance_to(target: u64) {
    TICKS.fetch_max(target, Ordering::Relaxed);
}

#[inline]
pub fn uptime_ms() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    if tsc::on() {
        return tsc::now_ms();
    }
    ticks() * MS_PER_TICK
}

pub fn sleep_ms(ms: u64) {
    // On a thread, let others use the core meanwhile.
    #[cfg(not(target_arch = "wasm32"))]
    if interrupts_enabled() && crate::thread::is_worker_thread() {
        return crate::thread::sleep_ms(ms);
    }
    let target = uptime_ms() + ms;
    if interrupts_enabled() {
        while uptime_ms() < target {
            crate::thread::idle_wait();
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

/// The web build has no TSC: its clock is the browser's.
#[cfg(target_arch = "wasm32")]
pub mod tsc {
    pub fn on() -> bool {
        false
    }
    pub fn sample() -> (u64, u64, u64) {
        (0, super::now_ns(), 0)
    }
}
