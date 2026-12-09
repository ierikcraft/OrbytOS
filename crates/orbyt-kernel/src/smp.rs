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
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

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
static BUSY: AtomicUsize = AtomicUsize::new(0);
static JOBS_DONE: AtomicU64 = AtomicU64::new(0);

type Job = Box<dyn FnOnce() + Send>;
static JOBS: SpinLock<VecDeque<Job>> = SpinLock::new(VecDeque::new());

fn lapic_read(reg: u64) -> u32 {
    unsafe { core::ptr::read_volatile((LAPIC.load(Ordering::Relaxed) + reg) as *const u32) }
}

fn lapic_write(reg: u64, v: u32) {
    unsafe { core::ptr::write_volatile((LAPIC.load(Ordering::Relaxed) + reg) as *mut u32, v) }
}

pub fn lapic_eoi() {
    if LAPIC.load(Ordering::Relaxed) != 0 {
        lapic_write(0xB0, 0);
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
    let id = apic_id();
    if id == BSP_APIC_ID.load(Ordering::Relaxed) {
        return 0;
    }
    AP_IDS.iter().position(|a| a.load(Ordering::Relaxed) == id).map(|i| i + 1).unwrap_or(0)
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
        if lapic_read(0x300) & (1 << 12) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    lapic_write(0x310, 0);
    lapic_write(0x300, icr_low);
}

fn delay_us(us: u64) {
    // TSC-based; the exact rate does not matter much here (generous waits).
    let start = crate::io::rdtsc();
    let cycles = us.saturating_mul(3_000);
    while crate::io::rdtsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}

extern "sysv64" fn ap_entry(index: u64) -> ! {
    unsafe {
        crate::io::enable_sse();
        asm!("fninit");
        crate::gdt::init_ap();
        crate::idt::load();
    }
    // Local APIC on, spurious vector 50; accept all priorities.
    lapic_write(0xF0, 0x100 | 50);
    lapic_write(0x80, 0);
    if let Some(slot) = AP_IDS.get(index as usize) {
        slot.store(apic_id(), Ordering::Relaxed);
    }
    ONLINE.fetch_add(1, Ordering::AcqRel);
    loop {
        // Check the queue with interrupts off, then `sti; hlt` atomically, so a wake-up
        // IPI sent between the check and the halt is not lost.
        unsafe { asm!("cli") };
        let job = JOBS.lock().pop_front();
        match job {
            Some(job) => {
                unsafe { asm!("sti") };
                BUSY.fetch_add(1, Ordering::Relaxed);
                job();
                BUSY.fetch_sub(1, Ordering::Relaxed);
                JOBS_DONE.fetch_add(1, Ordering::Relaxed);
            }
            None => unsafe { asm!("sti; hlt") },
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
    let apic_msr: u64 = unsafe {
        let (lo, hi): (u32, u32);
        asm!("rdmsr", in("ecx") 0x1Bu32, out("eax") lo, out("edx") hi, options(nomem, nostack));
        ((hi as u64) << 32) | lo as u64
    };
    let base = apic_msr & 0x000F_FFFF_FFFF_F000;
    if apic_msr & (1 << 11) == 0 || !crate::paging::is_mapped(base) {
        crate::serial_println!("[SMP] APIC local no disponible");
        return;
    }
    let cr3: u64;
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack)) };
    if cr3 >= 0x1_0000_0000 {
        crate::serial_println!("[SMP] tablas de páginas por encima de 4 GiB: no se pueden usar desde 32 bits");
        return;
    }
    LAPIC.store(base, Ordering::Relaxed);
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
    while ONLINE.load(Ordering::Acquire) < aps && crate::timer::uptime_ms() < t0 + 500 {
        delay_us(1_000);
    }
    crate::serial_println!("[OK] SMP: {} de {} núcleos en marcha", cpus_online(), aps + 1);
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
