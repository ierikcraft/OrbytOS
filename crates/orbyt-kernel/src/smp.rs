//! Multiprocessor support: starts the other CPU cores (application processors, APs) and
//! gives them work.
//!
//! Start-up follows the standard INIT-SIPI-SIPI sequence through the local APIC. An AP
//! wakes up in 16-bit real mode at a page below 1 MiB, so a small trampoline is copied
//! there: it moves the core to 32-bit protected mode, turns on paging with the kernel's
//! page tables and long mode, picks a stack and calls `ap_entry`. Each AP then loads its
//! own GDT/TSS, the shared IDT, enables its local APIC and waits (halted) for jobs. Jobs
//! are queued with `submit` and the cores are woken with an inter-processor interrupt.
//!
//! Interrupts from devices still go to the boot CPU only; the APs run jobs to completion.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::memory::SpinLock;

const MAX_APS: usize = 15;
const AP_STACK_SHIFT: u32 = 18; // 256 KiB per AP

global_asm!(
    r#"
.balign 16
.global orbyt_ap_tramp_start
orbyt_ap_tramp_start:
.code16
    cli
    cld
    mov ax, cs
    mov ds, ax
.global orbyt_ap_lgdt
orbyt_ap_lgdt:
    .byte 0x0F, 0x01, 0x16
    .word 0
    mov eax, cr0
    or eax, 1
    mov cr0, eax
.global orbyt_ap_pm_jmp
orbyt_ap_pm_jmp:
    .byte 0x66, 0xEA
    .long 0
    .word 0x08
.code32
.global orbyt_ap_pm
orbyt_ap_pm:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
.global orbyt_ap_data_ptr
orbyt_ap_data_ptr:
    .byte 0xBE
    .long 0
    mov eax, cr4
    or eax, 0x620
    mov cr4, eax
    mov eax, [esi]
    mov cr3, eax
    mov ecx, 0xC0000080
    rdmsr
    or eax, [esi + 8]
    wrmsr
    mov eax, cr0
    or eax, 0x80000002
    and eax, 0xFFFFFFFB
    mov cr0, eax
.global orbyt_ap_lm_jmp
orbyt_ap_lm_jmp:
    .byte 0xEA
    .long 0
    .word 0x18
.code64
.global orbyt_ap_lm
orbyt_ap_lm:
    mov esi, esi
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, 1
    lock xadd dword ptr [rsi + 32], eax
    mov edi, eax
    cmp eax, dword ptr [rsi + 36]
    jae 3f
    mov rcx, rax
    inc rcx
    shl rcx, {stack_shift}
    mov rsp, qword ptr [rsi + 16]
    add rsp, rcx
    and rsp, -16
    mov rax, qword ptr [rsi + 24]
    call rax
3:
    cli
    hlt
    jmp 3b
.balign 8
.global orbyt_ap_gdt
orbyt_ap_gdt:
    .quad 0
    .quad 0x00CF9A000000FFFF
    .quad 0x00CF92000000FFFF
    .quad 0x00AF9A000000FFFF
.global orbyt_ap_gdtr
orbyt_ap_gdtr:
    .word 31
    .long 0
.balign 8
// Data block: +0 cr3, +8 efer bits, +16 stacks base, +24 entry, +32 counter, +36 max APs
.global orbyt_ap_data
orbyt_ap_data:
    .quad 0, 0, 0, 0
    .long 0, 0
.global orbyt_ap_tramp_end
orbyt_ap_tramp_end:
"#,
    stack_shift = const AP_STACK_SHIFT,
);

extern "C" {
    static orbyt_ap_tramp_start: u8;
    static orbyt_ap_tramp_end: u8;
    static orbyt_ap_lgdt: u8;
    static orbyt_ap_pm_jmp: u8;
    static orbyt_ap_pm: u8;
    static orbyt_ap_data_ptr: u8;
    static orbyt_ap_lm_jmp: u8;
    static orbyt_ap_lm: u8;
    static orbyt_ap_gdt: u8;
    static orbyt_ap_gdtr: u8;
    static orbyt_ap_data: u8;
}

static LAPIC: AtomicU64 = AtomicU64::new(0);
static BSP_APIC_ID: AtomicU32 = AtomicU32::new(0);
static ONLINE: AtomicUsize = AtomicUsize::new(0);
/// APIC id of each AP, by AP number.
static AP_IDS: [AtomicU32; MAX_APS] = [const { AtomicU32::new(u32::MAX) }; MAX_APS];
/// APIC id of each AP in order of arrival, and how the APs are numbered: 0 not decided yet,
/// 1 by APIC id, 2 by arrival (one of them never came).
static ARRIVED: [AtomicU32; MAX_APS] = [const { AtomicU32::new(u32::MAX) }; MAX_APS];
static ORDER: AtomicU32 = AtomicU32::new(0);
static BUSY: AtomicUsize = AtomicUsize::new(0);
static JOBS_DONE: AtomicU64 = AtomicU64::new(0);

/// Local APIC timer counts (divide by 16) for one 4 ms time slice.
static LAPIC_SLICE: AtomicU32 = AtomicU32::new(0);
/// Whether each CPU is in the middle of an `smp` job.
static IN_JOB: [AtomicBool; MAX_APS + 1] = [const { AtomicBool::new(false) }; MAX_APS + 1];

type Job = Box<dyn FnOnce() + Send>;
static JOBS: SpinLock<VecDeque<Job>> = SpinLock::new(VecDeque::new());

/// The firmware left the local APICs in x2APIC mode (usual on machines with many threads or
/// with interrupt remapping): their registers are MSRs and the memory window is dead.
static X2APIC: AtomicBool = AtomicBool::new(false);

unsafe fn wrmsr(msr: u32, v: u64) {
    asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack, preserves_flags));
}

unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags));
    ((hi as u64) << 32) | lo as u64
}

/// Sends an interrupt command: `low` to the CPU with APIC id `dest` (or to a shorthand).
fn lapic_command(dest: u32, low: u32) {
    if X2APIC.load(Ordering::Relaxed) {
        // Unlike the memory register, this one does not wait for earlier writes to memory.
        core::sync::atomic::fence(Ordering::SeqCst);
        unsafe {
            asm!("lfence", options(nostack, preserves_flags));
            wrmsr(0x830, (dest as u64) << 32 | low as u64);
        }
    } else {
        lapic_write(0x310, dest << 24);
        lapic_write(0x300, low);
    }
}

fn lapic_read(reg: u64) -> u32 {
    if X2APIC.load(Ordering::Relaxed) {
        return unsafe { rdmsr(0x800 + (reg >> 4) as u32) } as u32;
    }
    unsafe { core::ptr::read_volatile((LAPIC.load(Ordering::Relaxed) + reg) as *const u32) }
}

fn lapic_write(reg: u64, v: u32) {
    if X2APIC.load(Ordering::Relaxed) {
        return unsafe { wrmsr(0x800 + (reg >> 4) as u32, v as u64) };
    }
    unsafe { core::ptr::write_volatile((LAPIC.load(Ordering::Relaxed) + reg) as *mut u32, v) }
}

pub fn lapic_eoi() {
    if LAPIC.load(Ordering::Relaxed) != 0 {
        lapic_write(0xB0, 0);
    }
}

/// The boot CPU's local APIC, ready to be used: finds out how it is spoken to and turns it on.
fn open_lapic() -> bool {
    if LAPIC.load(Ordering::Relaxed) != 0 {
        return true;
    }
    let msr = unsafe { rdmsr(0x1B) };
    let base = msr & 0x000F_FFFF_FFFF_F000;
    let x2 = msr & (3 << 10) == 3 << 10;
    if msr & (1 << 11) == 0 || !(x2 || crate::paging::map_mmio(base, 4096)) {
        return false;
    }
    X2APIC.store(x2, Ordering::Relaxed);
    LAPIC.store(base, Ordering::Relaxed);
    lapic_write(0xF0, 0x100 | 50);
    lapic_write(0x80, 0);
    true
}

/// Lets the old interrupt controller (8259) reach this processor through its LINT0 pin.
pub fn wire_old_interrupts() -> bool {
    if !open_lapic() {
        return false;
    }
    lapic_write(0x350, 0x700);
    lapic_write(0x360, 0x400);
    true
}

/// The system tick comes from the boot CPU's own timer.
static TICKS_HERE: AtomicBool = AtomicBool::new(false);

/// Makes the boot CPU's own timer give the system tick (vector 32, that of the PIT).
pub fn tick_from_lapic() -> bool {
    if !open_lapic() {
        return false;
    }
    // Divided by 16. Its rate, against a clock that is known, or taken from the usual ones.
    lapic_write(0x320, 1 << 16);
    lapic_write(0x3E0, 0x3);
    lapic_write(0x380, u32::MAX);
    let per = match crate::timer::reference::spin(40) {
        Some((_, ns)) => (u32::MAX - lapic_read(0x390)) as u64 * crate::timer::MS_PER_TICK * 1_000_000 / ns.max(1),
        None => 0,
    };
    let per = if per > 1000 { per } else { 25_000_000 / 16 * crate::timer::MS_PER_TICK / 1000 };
    TICKS_HERE.store(true, Ordering::Release);
    lapic_write(0x320, 1 << 17 | 32);
    lapic_write(0x380, per.min(u32::MAX as u64) as u32);
    true
}

/// End of a system tick, for whoever sent it. The interrupts of the keyboard do not come either
/// when the old controller is cut off: it is asked.
pub fn end_tick() {
    if TICKS_HERE.load(Ordering::Acquire) {
        lapic_eoi();
        crate::ps2::poll();
    } else {
        unsafe { crate::pic::send_eoi(0) };
    }
}

fn apic_id() -> u32 {
    crate::io::cpuid(1, 0).ebx >> 24
}

/// Index of the CPU running this code: 0 for the boot CPU, 1.. for the others.
pub fn cpu_index() -> usize {
    if ONLINE.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    crate::gdt::cpu_number()
}

/// Number of CPU cores running (boot CPU included).
pub fn cpus_online() -> usize {
    1 + ONLINE.load(Ordering::Relaxed)
}

/// Number of jobs the other cores have finished since boot.
pub fn jobs_done() -> u64 {
    JOBS_DONE.load(Ordering::Relaxed)
}

/// Number of cores busy with a job right now.
pub fn busy() -> usize {
    BUSY.load(Ordering::Relaxed)
}

fn send_ipi(icr_low: u32) {
    // Wait until the previous IPI was delivered.
    for _ in 0..1_000_000 {
        if X2APIC.load(Ordering::Relaxed) || lapic_read(0x300) & (1 << 12) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    lapic_command(0, icr_low);
}

fn delay_us(us: u64) {
    // TSC-based; the exact rate does not matter much here (generous waits).
    let start = crate::io::rdtsc();
    let cycles = us.saturating_mul(3_000);
    while crate::io::rdtsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}

/// The number of the AP that arrived in place `arrival`. They start all at once and any of
/// them may win; numbered by APIC id, the last one is the machine's last CPU, which matters in
/// VirtualBox (see [`timer_core`]).
fn ap_number(arrival: usize) -> usize {
    let me = apic_id();
    let Some(slot) = ARRIVED.get(arrival) else { return arrival };
    slot.store(me, Ordering::Release);
    loop {
        match ORDER.load(Ordering::Acquire) {
            0 => core::hint::spin_loop(),
            1 => return ARRIVED.iter().filter(|a| a.load(Ordering::Relaxed) < me).count(),
            _ => return arrival,
        }
    }
}

extern "sysv64" fn ap_entry(arrival: u64) -> ! {
    let index;
    unsafe {
        crate::io::enable_sse();
        asm!("fninit");
        index = ap_number(arrival as usize) as u64;
        crate::gdt::init_ap(index as usize + 1);
        crate::idt::load();
    }
    crate::paging::apply_pat_ap();
    if X2APIC.load(Ordering::Relaxed) {
        unsafe {
            let v = rdmsr(0x1B);
            if v & (1 << 10) == 0 {
                wrmsr(0x1B, v | 3 << 10);
            }
        }
    }
    // Local APIC on, spurious vector 50; accept all priorities.
    lapic_write(0xF0, 0x100 | 50);
    lapic_write(0x80, 0);
    if let Some(slot) = AP_IDS.get(index as usize) {
        slot.store(apic_id(), Ordering::Relaxed);
    }
    crate::timer::tsc::align_cpu(index as usize + 1);
    #[cfg(not(target_arch = "wasm32"))]
    crate::cpufreq::faster();
    start_slice_timer();
    ONLINE.fetch_add(1, Ordering::AcqRel);
    let me = index as usize + 1;
    loop {
        // Check the queue with interrupts off, then `sti; hlt` atomically, so a wake-up
        // IPI sent between the check and the halt is not lost.
        unsafe { asm!("cli") };
        if PROBE.load(Ordering::Acquire) == me {
            unsafe { asm!("sti") };
            let t = crate::timer::now_ns();
            while crate::timer::now_ns() < t + 80_000_000 {
                core::hint::spin_loop();
            }
            PROBE.store(0, Ordering::Release);
            continue;
        }
        let job = JOBS.lock().pop_front();
        match job {
            Some(job) => {
                // Before interrupts come back: a tick in between would see an idle core and
                // give it to a thread, with the job taken but never finished (and whoever
                // waits for it in `parallel_for` stuck).
                if let Some(f) = IN_JOB.get(me) {
                    f.store(true, Ordering::Release);
                }
                unsafe { asm!("sti") };
                BUSY.fetch_add(1, Ordering::Relaxed);
                job();
                if let Some(f) = IN_JOB.get(me) {
                    f.store(false, Ordering::Release);
                }
                BUSY.fetch_sub(1, Ordering::Relaxed);
                JOBS_DONE.fetch_add(1, Ordering::Relaxed);
            }
            None => rest(me),
        }
    }
}

unsafe fn addr(sym: &u8) -> usize {
    sym as *const u8 as usize
}

/// Starts the other cores. `tramp_page` is a free page below 1 MiB (from the boot loader).
pub fn init(tramp_page: u64, logical_cpus: u32) {
    if logical_cpus <= 1 {
        crate::serial_println!("[SMP] un solo núcleo");
        return;
    }
    if tramp_page == 0 || tramp_page >= 0x100000 {
        crate::serial_println!("[SMP] sin página baja para el arranque de los núcleos");
        return;
    }
    if !crate::paging::is_ready() {
        crate::serial_println!("[SMP] necesita la paginación propia");
        return;
    }
    if !open_lapic() {
        crate::serial_println!("[SMP] APIC local no disponible");
        return;
    }
    if X2APIC.load(Ordering::Relaxed) {
        crate::serial_println!("[SMP] APIC local en modo x2APIC");
    }
    let cr3: u64;
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack)) };
    if cr3 >= 0x1_0000_0000 {
        crate::serial_println!("[SMP] tablas de páginas por encima de 4 GiB: no se pueden usar desde 32 bits");
        return;
    }
    BSP_APIC_ID.store(apic_id(), Ordering::Relaxed);

    let aps = ((logical_cpus - 1) as usize).min(MAX_APS);
    // Stacks: AP i uses [base + i*S, base + (i+1)*S).
    let stacks: alloc::vec::Vec<u8> = alloc::vec![0u8; aps << AP_STACK_SHIFT];
    let stacks_base = stacks.as_ptr() as u64;
    core::mem::forget(stacks);

    unsafe {
        let start = addr(&orbyt_ap_tramp_start);
        let len = addr(&orbyt_ap_tramp_end) - start;
        if len > 4096 {
            crate::serial_println!("[SMP] trampolín demasiado grande ({} bytes)", len);
            return;
        }
        let page = tramp_page as *mut u8;
        crate::paging::set_executable(tramp_page);
        core::ptr::copy_nonoverlapping(start as *const u8, page, len);
        let off = |sym: &u8| addr(sym) - start;
        let put32 = |o: usize, v: u32| core::ptr::write_unaligned(page.add(o) as *mut u32, v);
        let put64 = |o: usize, v: u64| core::ptr::write_unaligned(page.add(o) as *mut u64, v);
        let p = tramp_page as u32;
        let data = off(&orbyt_ap_data);
        // 16-bit: lgdt [disp16] (ds = page segment)
        core::ptr::write_unaligned(page.add(off(&orbyt_ap_lgdt) + 3) as *mut u16, off(&orbyt_ap_gdtr) as u16);
        put32(off(&orbyt_ap_gdtr) + 2, p + off(&orbyt_ap_gdt) as u32);
        put32(off(&orbyt_ap_pm_jmp) + 2, p + off(&orbyt_ap_pm) as u32);
        put32(off(&orbyt_ap_data_ptr) + 1, p + data as u32);
        put32(off(&orbyt_ap_lm_jmp) + 1, p + off(&orbyt_ap_lm) as u32);
        put64(data, cr3 & !0xFFF);
        let efer = {
            let (lo, hi): (u32, u32);
            asm!("rdmsr", in("ecx") 0xC000_0080u32, out("eax") lo, out("edx") hi, options(nomem, nostack));
            ((hi as u64) << 32) | lo as u64
        };
        put64(data + 8, efer & ((1 << 0) | (1 << 8) | (1 << 11)));
        put64(data + 16, stacks_base);
        put64(data + 24, ap_entry as usize as u64);
        put32(data + 32, 0);
        put32(data + 36, aps as u32);
    }

    // INIT to all other cores, then two STARTUP IPIs pointing at the trampoline page.
    let vector = (tramp_page >> 12) as u32;
    send_ipi(0x000C_4500);
    delay_us(10_000);
    send_ipi(0x000C_4600 | vector);
    delay_us(300);
    send_ipi(0x000C_4600 | vector);

    let t0 = crate::timer::uptime_ms();
    let all_here = || ARRIVED[..aps].iter().all(|a| a.load(Ordering::Acquire) != u32::MAX);
    while !all_here() && crate::timer::uptime_ms() < t0 + 500 {
        core::hint::spin_loop();
    }
    ORDER.store(if all_here() { 1 } else { 2 }, Ordering::Release);
    while ONLINE.load(Ordering::Acquire) < aps && crate::timer::uptime_ms() < t0 + 2_000 {
        // They set their clocks by this one.
        crate::timer::tsc::publish();
        core::hint::spin_loop();
    }
    crate::serial_println!("[OK] SMP: {} de {} núcleos en marcha ({} ms, tick propio {})", cpus_online(), aps + 1, crate::timer::uptime_ms() - t0, LAPIC_SLICE.load(Ordering::Relaxed));
}

/// Starts this secondary CPU's local APIC timer (vector 51) at one tick per 4 ms, so it
/// can share its time between threads. Its rate is measured once against the PIT.
fn start_slice_timer() {
    lapic_write(0x3E0, 0x3); // divide by 16
    let mut per = LAPIC_SLICE.load(Ordering::Acquire);
    if per == 0 && crate::timer::tsc::on() {
        // Against the TSC, never waiting for ticks (they may not come while this core is
        // busy). Reading the counter leaves the guest, which keeps its timer going.
        lapic_write(0x320, 1 << 16); // masked while measuring
        let mut seen = [0u64; 3];
        for v in &mut seen {
            lapic_write(0x380, u32::MAX);
            let (t0, c0) = (crate::timer::now_ns(), lapic_read(0x390));
            let (mut t, mut c) = (t0, c0);
            while t < t0 + 6_000_000 {
                for _ in 0..200 {
                    core::hint::spin_loop();
                }
                c = lapic_read(0x390);
                t = crate::timer::now_ns();
            }
            *v = (c0.wrapping_sub(c)) as u64 * 4_000_000 / (t - t0);
        }
        seen.sort_unstable();
        per = seen[1].clamp(0, u32::MAX as u64) as u32;
        if per > 1000 {
            LAPIC_SLICE.store(per, Ordering::Release);
        } else {
            per = 0;
        }
    }
    if per == 0 {
        lapic_write(0x320, 1 << 16); // masked while measuring
        let tsc0 = crate::io::rdtsc();
        let timeout = |t: u64| crate::io::rdtsc().wrapping_sub(t) > 6_000_000_000;
        let t0 = crate::timer::interrupts();
        while crate::timer::interrupts() == t0 && !timeout(tsc0) {
            core::hint::spin_loop();
        }
        lapic_write(0x380, u32::MAX);
        let t1 = crate::timer::interrupts();
        while crate::timer::interrupts() < t1 + 5 && !timeout(tsc0) {
            core::hint::spin_loop();
        }
        let elapsed = u32::MAX - lapic_read(0x390);
        per = if timeout(tsc0) { 250_000 } else { (elapsed / 5).max(1_000) };
        LAPIC_SLICE.store(per, Ordering::Release);
    }
    // One shot: an idle core asks for no ticks (see `arm_tick`). In a virtual machine each
    // one costs the host dearly, and with too many of them it falls behind.
    lapic_write(0x320, 51);
}

/// Whether each CPU has a tick on its way.
static ARMED: [AtomicBool; MAX_APS + 1] = [const { AtomicBool::new(false) }; MAX_APS + 1];

/// The tick of secondary CPU `c` (this one) came.
pub fn tick_came(c: usize) {
    if let Some(a) = ARMED.get(c) {
        a.store(false, Ordering::Relaxed);
    }
}

/// Asks for this secondary CPU's next tick in 4 ms, unless one is coming already.
pub fn arm_tick(c: usize) {
    if c != 0 && ARMED.get(c).is_some_and(|a| !a.swap(true, Ordering::Relaxed)) {
        lapic_write(0x380, LAPIC_SLICE.load(Ordering::Relaxed));
    }
}

/// Halts this secondary CPU for `ns` at most (any interrupt ends it). Interrupts must be off;
/// they are on when it returns.
pub fn nap(c: usize, ns: u64) {
    let n = (LAPIC_SLICE.load(Ordering::Relaxed) as u64).saturating_mul(ns.min(1_000_000_000)) / 4_000_000;
    if let Some(a) = ARMED.get(c) {
        a.store(true, Ordering::Relaxed);
    }
    lapic_write(0x380, n.clamp(1, u32::MAX as u64) as u32);
    halt(c);
}

// --- Keeping a virtual machine's timers alive -----------------------------------------
//
// VirtualBox on top of Hyper-V (every Windows with WSL, or with memory integrity on) serves
// all of the machine's timers from its last CPU, and only when that one leaves the guest. A
// CPU that computes does not leave: no timer came for whole seconds, and everything that
// sleeps (the desktop first) froze. So there the last core gets no threads, only short jobs,
// and while another core works it stays on watch: it leaves the guest every so often.
// Elsewhere timers are on time and this never starts.

/// CPUs in `hlt` with nothing to do (a bit each).
static HALTED: AtomicUsize = AtomicUsize::new(0);
/// The timers of this machine come late when a core is busy.
static LATE: AtomicBool = AtomicBool::new(false);
/// The CPU on watch (`usize::MAX`: none).
static WATCHER: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The core that must compute for a moment (0: none), see [`probe_timers`].
static PROBE: AtomicUsize = AtomicUsize::new(0);

/// In a virtual machine, at start: do the ticks keep coming while the last core computes?
pub fn probe_timers() {
    let last = ONLINE.load(Ordering::Relaxed);
    if last < 2 || !crate::timer::tsc::on() || crate::io::cpuid(1, 0).ecx & (1 << 31) == 0 {
        return;
    }
    // Leaving the guest costs some 60,000 cycles there, and one or two thousand elsewhere.
    let cost = (0..8)
        .map(|_| {
            let t = crate::io::rdtsc();
            let _ = crate::io::cpuid(0, 0);
            crate::io::rdtsc().wrapping_sub(t)
        })
        .min()
        .unwrap_or(0);
    crate::serial_println!("[OK] Máquina virtual: salir de ella cuesta {} ciclos", cost);
    if cost > 15_000 {
        return found_late(alloc::format!("salir de ella cuesta {} ciclos", cost).as_str());
    }
    let (t0, n0) = (crate::timer::uptime_ms(), crate::timer::interrupts());
    PROBE.store(last, Ordering::Release);
    wake_cpu(last);
    while PROBE.load(Ordering::Acquire) != 0 && crate::timer::uptime_ms() < t0 + 1000 {
        unsafe { asm!("sti; hlt") };
    }
    let (ms, n) = (crate::timer::uptime_ms() - t0, crate::timer::interrupts() - n0);
    // One every 4 ms is due.
    if n * 8 < ms {
        found_late(alloc::format!("{} ticks en {} ms", n, ms).as_str());
    }
}

fn found_late(how: &str) {
    if !LATE.swap(true, Ordering::Relaxed) {
        crate::serial_println!("[INFO] Esta máquina virtual retrasa los temporizadores ({}): el último núcleo queda para vigilarlos", how);
    }
}

/// A system tick came at `now` (CPU 0): notices timers that come late, in virtual machines.
pub fn tick_at(now: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static GAPS: AtomicUsize = AtomicUsize::new(0);
    let last = LAST.swap(now, Ordering::Relaxed);
    if last == 0 || now < last + 40 || LATE.load(Ordering::Relaxed) || ONLINE.load(Ordering::Relaxed) == 0 {
        return;
    }
    if GAPS.fetch_add(1, Ordering::Relaxed) == 3 && crate::io::cpuid(1, 0).ecx & (1 << 31) != 0 {
        found_late("en marcha");
    }
}

/// The core that must be left free for the machine's timers, if this is such a machine.
#[inline]
pub fn timer_core() -> Option<usize> {
    let last = ONLINE.load(Ordering::Relaxed);
    (last >= 2 && LATE.load(Ordering::Relaxed)).then_some(last)
}

/// `sti; hlt`, noting that this CPU has nothing to do meanwhile.
pub fn halt(c: usize) {
    HALTED.fetch_or(1 << c, Ordering::SeqCst);
    unsafe { asm!("sti; hlt") };
    working(c);
}

/// This CPU has something to do again.
pub fn working(c: usize) {
    // A thread was given to the CPU on watch: another takes over.
    let watched = WATCHER.load(Ordering::Relaxed) == c && WATCHER.compare_exchange(c, usize::MAX, Ordering::AcqRel, Ordering::Relaxed).is_ok();
    if !watched && HALTED.load(Ordering::Relaxed) & (1 << c) == 0 {
        return;
    }
    let halted = HALTED.fetch_and(!(1 << c), Ordering::SeqCst) & !(1 << c);
    // CPU 0 is not worth a watch: it leaves the guest all the time (the mouse, the disk).
    if c == 0 || !LATE.load(Ordering::Relaxed) || WATCHER.load(Ordering::Relaxed) != usize::MAX || halted == 0 {
        return;
    }
    let watch = timer_core().unwrap_or(0);
    if halted & (1 << watch) != 0 {
        wake_cpu(watch);
    }
}

/// Whether a secondary CPU other than `me` is working.
fn others_work(me: usize) -> bool {
    let all = ((1usize << (ONLINE.load(Ordering::Relaxed) + 1)) - 1) & !1;
    all & !HALTED.load(Ordering::Relaxed) & !(1 << me) != 0
}

/// Waits for an interrupt (interrupts off on entry, on when it returns), on watch if the
/// machine needs it. It may return early.
pub fn rest(me: usize) {
    // With two cores, only the desktop's can do it.
    if !LATE.load(Ordering::Relaxed)
        || me != timer_core().unwrap_or(0)
        || !others_work(me)
        || WATCHER.compare_exchange(usize::MAX, me, Ordering::AcqRel, Ordering::Relaxed).is_err()
    {
        return halt(me);
    }
    let start = crate::timer::now_ns();
    let mut busy_at = start;
    loop {
        // About 100 us with interrupts on, then out of the guest and back.
        unsafe { asm!("sti") };
        let t = crate::timer::now_ns();
        while crate::timer::now_ns() < t + 100_000 {
            core::hint::spin_loop();
        }
        let _ = crate::io::cpuid(0, 0);
        unsafe { asm!("cli") };
        let now = crate::timer::now_ns();
        if others_work(me) {
            busy_at = now;
        }
        // A core that naps for a moment will be back: do not go to sleep at once.
        if now > busy_at + 1_000_000 || now > start + 4_000_000 || has_jobs() || WATCHER.load(Ordering::Relaxed) != me {
            break;
        }
    }
    let _ = WATCHER.compare_exchange(me, usize::MAX, Ordering::AcqRel, Ordering::Relaxed);
    unsafe { asm!("sti") };
}

/// Wakes CPU `c` so it looks for something to do.
pub fn wake_cpu(c: usize) {
    let id = match c {
        0 => BSP_APIC_ID.load(Ordering::Relaxed),
        _ => AP_IDS.get(c - 1).map(|a| a.load(Ordering::Relaxed)).unwrap_or(u32::MAX),
    };
    if id != u32::MAX {
        lapic_command(id, 0x4000 | 49);
    }
}

/// Whether there are queued jobs for the secondary CPUs.
pub fn has_jobs() -> bool {
    !JOBS.lock().is_empty()
}

/// Whether CPU `c` is running an `smp` job right now.
pub fn in_job(c: usize) -> bool {
    IN_JOB.get(c).map(|f| f.load(Ordering::Acquire)).unwrap_or(false)
}

/// Wakes halted secondary CPUs (a new thread is ready to run).
pub fn wake_idle() {
    if ONLINE.load(Ordering::Acquire) > 0 {
        send_ipi(0x000C_4000 | 49);
    }
}

/// Runs `f(i)` for every `i` in `0..n`, spread over all cores (this one included), and
/// returns when all are done. For short, independent pieces of work such as bands of
/// an image.
pub fn parallel_for<F: Fn(usize) + Sync>(n: usize, f: F) {
    let helpers = ONLINE.load(Ordering::Acquire).min(n.saturating_sub(1));
    if helpers == 0 || crate::memory::free_bytes() < (1 << 20) {
        for i in 0..n {
            f(i);
        }
        return;
    }
    struct Shared {
        next: AtomicUsize,
        done: AtomicUsize,
        n: usize,
        f: *const (dyn Fn(usize) + Sync),
    }
    unsafe impl Send for Shared {}
    unsafe impl Sync for Shared {}
    let fref: &(dyn Fn(usize) + Sync) = &f;
    // The pointer only lives until every piece is done, which this function waits for.
    let fptr: *const (dyn Fn(usize) + Sync) = unsafe { core::mem::transmute(fref) };
    let sh = alloc::sync::Arc::new(Shared { next: AtomicUsize::new(0), done: AtomicUsize::new(0), n, f: fptr });
    let work = |sh: &Shared, stop_at: u64| loop {
        if stop_at != 0 && crate::timer::now_ns() > stop_at {
            break;
        }
        let i = sh.next.fetch_add(1, Ordering::AcqRel);
        if i >= sh.n {
            break;
        }
        unsafe { (*sh.f)(i) };
        sh.done.fetch_add(1, Ordering::AcqRel);
    };
    {
        let mut q = JOBS.lock();
        for _ in 0..helpers {
            let sh2 = sh.clone();
            q.push_back(Box::new(move || {
                // The core that watches the timers only helps for a moment (a big encryption
                // takes seconds): the others do the rest.
                let watches = timer_core() == Some(cpu_index());
                work(&sh2, if watches { crate::timer::now_ns() + 2_000_000 } else { 0 })
            }));
        }
    }
    send_ipi(0x000C_4000 | 49);
    work(&sh, 0);
    while sh.done.load(Ordering::Acquire) < n {
        core::hint::spin_loop();
    }
}

/// Queues a job for the other cores. Returns false (and drops the job) without APs.
pub fn submit(job: Job) -> bool {
    if ONLINE.load(Ordering::Acquire) == 0 {
        return false;
    }
    JOBS.lock().push_back(job);
    // Fixed IPI, vector 49, to all cores but this one.
    send_ipi(0x000C_4000 | 49);
    true
}

/// Runs `f` on another core if there is one, else on this one.
pub fn run_anywhere<F: FnOnce() + Send + 'static>(f: F) {
    if ONLINE.load(Ordering::Acquire) == 0 {
        f();
    } else {
        submit(Box::new(f));
    }
}
