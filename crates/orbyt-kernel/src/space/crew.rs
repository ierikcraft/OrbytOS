//! More cores for programs with private address spaces.
//!
//! The program's own CPU does everything as with one core: system calls, page faults, signals
//! and choosing threads, so none of that has to be ready for several CPUs. The helpers of
//! this module only run user code. The handler gives one a thread ([`order`]); the helper runs
//! it until it asks for something (a system call, an exception), keeps every register in its
//! slot and tells the program's CPU, which takes the thread back ([`take`]) and goes on with
//! it. Before page tables that a helper is using change, its thread is stopped
//! ([`recall`]), so no CPU ever works with permissions or pages that are gone.
//!
//! Each helper is a kernel thread tied to its core: the desktop's jobs and other threads of
//! that core get their turn as always.

use super::*;
use core::sync::atomic::{AtomicU32, AtomicUsize};

pub const MAX: usize = 8;
/// [`Taken::vector`]: the thread made a system call / was only stopped.
pub const SYSCALL: u64 = 256;
pub const STOPPED: u64 = 257;

/// Registers of a helper's thread. The assembly knows the offsets.
#[repr(C, align(64))]
struct Slot {
    /// rax rcx rdx rbx rsi rdi rbp r8 … r15
    regs: [u64; 15],
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
    vector: u64,
    error: u64,
    cr2: u64,
    kroot: u64,
    uroot: u64,
    krsp: u64,
    pad: [u64; 6],
    fx: [u8; FX_BYTES],
}
use crate::io::FX_BYTES;
const SLOT_BYTES: usize = 1152;
const _: () = assert!(core::mem::size_of::<Slot>() == SLOT_BYTES && MAX == 8);

#[no_mangle]
static mut ORBYT_HP_SLOTS: [Slot; MAX] = [const {
    Slot { regs: [0; 15], rip: 0, cs: 0, rflags: 0, rsp: 0, ss: 0, vector: 0, error: 0, cr2: 0, kroot: 0, uroot: 0, krsp: 0, pad: [0; 6], fx: [0; FX_BYTES] }
}; MAX];

global_asm!(
    r#"
.macro HPISR n vec
orbyt_hp_isr_\n\()_\vec:
.if (\vec == 8) || ((\vec >= 10) && (\vec <= 14)) || (\vec == 17) || (\vec == 21) || (\vec == 29) || (\vec == 30)
.else
    push 0
.endif
    push \vec
    jmp orbyt_hp_isr_\n
.endm

.macro HELPER n
// orbyt_hp_run_n(): runs the slot's thread until something interrupts it.
orbyt_hp_run_\n:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    lea rbx, [rip + ORBYT_HP_SLOTS + \n * {sz}]
    mov [rbx + 200], rsp
    cmp dword ptr [rip + ORBYT_XSAVE], 0
    je 2f
    xor edx, edx
    mov eax, 7
    xrstor [rbx + 256]
    jmp 3f
2:
    fxrstor [rbx + 256]
3:
    movabs rax, {hi}
    add rbx, rax
    lea rcx, [rip + 4f]
    add rcx, rax
    jmp rcx
4:
    lea rsp, [rbx + 120]
    mov rax, [rbx + 192]
    mov cr3, rax
    mov rax, [rbx]
    mov rcx, [rbx + 8]
    mov rdx, [rbx + 16]
    mov rsi, [rbx + 32]
    mov rdi, [rbx + 40]
    mov rbp, [rbx + 48]
    mov r8, [rbx + 56]
    mov r9, [rbx + 64]
    mov r10, [rbx + 72]
    mov r11, [rbx + 80]
    mov r12, [rbx + 88]
    mov r13, [rbx + 96]
    mov r14, [rbx + 104]
    mov r15, [rbx + 112]
    mov rbx, [rbx + 24]
    iretq

// Its system calls, at the HI address with the user root.
orbyt_hp_sys_\n:
    mov [rip + ORBYT_HP_SLOTS + \n * {sz} + 144], rsp
    lea rsp, [rip + ORBYT_HP_SLOTS + \n * {sz}]
    mov [rsp], rax
    mov [rsp + 8], rcx
    mov [rsp + 80], r11
    mov [rsp + 120], rcx
    mov qword ptr [rsp + 128], 0x33
    mov [rsp + 136], r11
    mov qword ptr [rsp + 152], 0x2b
    mov qword ptr [rsp + 160], 256
5:
    mov [rsp + 24], rbx
    mov rbx, rsp
    mov [rbx + 16], rdx
    mov [rbx + 32], rsi
    mov [rbx + 40], rdi
    mov [rbx + 48], rbp
    mov [rbx + 56], r8
    mov [rbx + 64], r9
    mov [rbx + 72], r10
    mov [rbx + 88], r12
    mov [rbx + 96], r13
    mov [rbx + 104], r14
    mov [rbx + 112], r15
    mov rax, [rbx + 184]
    mov cr3, rax
    movabs rcx, {hi}
    sub rbx, rcx
    lea rdx, [rip + 6f]
    sub rdx, rcx
    jmp rdx
6:
    mov rsp, [rbx + 200]
    cld
    cmp dword ptr [rip + ORBYT_XSAVE], 0
    je 2f
    xor eax, eax
    mov [rbx + 768], rax
    mov [rbx + 776], rax
    mov [rbx + 784], rax
    xor edx, edx
    mov eax, 7
    xsave [rbx + 256]
    jmp 3f
2:
    fxsave [rbx + 256]
3:
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret

// Interrupts and exceptions. Stack: vector, error, rip, cs, rflags, rsp, ss.
orbyt_hp_isr_\n:
    test byte ptr [rsp + 24], 3
    jz orbyt_sp_isr
    mov [rip + ORBYT_HP_SLOTS + \n * {sz}], rax
    mov [rip + ORBYT_HP_SLOTS + \n * {sz} + 8], rcx
    mov [rip + ORBYT_HP_SLOTS + \n * {sz} + 80], r11
    lea rcx, [rip + ORBYT_HP_SLOTS + \n * {sz}]
    mov rax, [rsp]
    mov [rcx + 160], rax
    mov rax, [rsp + 8]
    mov [rcx + 168], rax
    mov rax, cr2
    mov [rcx + 176], rax
    mov rax, [rsp + 16]
    mov [rcx + 120], rax
    mov rax, [rsp + 24]
    mov [rcx + 128], rax
    mov rax, [rsp + 32]
    mov [rcx + 136], rax
    mov rax, [rsp + 40]
    mov [rcx + 144], rax
    mov rax, [rsp + 48]
    mov [rcx + 152], rax
    mov rsp, rcx
    jmp 5b

.irp v, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25
HPISR \n \v
.endr
.irp v, 26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51
HPISR \n \v
.endr
.endm

.macro HPTABLE n
    .quad orbyt_hp_run_\n, orbyt_hp_sys_\n
.irp v, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25
    .quad orbyt_hp_isr_\n\()_\v
.endr
.irp v, 26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51
    .quad orbyt_hp_isr_\n\()_\v
.endr
.endm

.text
HELPER 0
HELPER 1
HELPER 2
HELPER 3
HELPER 4
HELPER 5
HELPER 6
HELPER 7
.section .rdata,"dr"
.balign 8
.global orbyt_hp_table
orbyt_hp_table:
HPTABLE 0
HPTABLE 1
HPTABLE 2
HPTABLE 3
HPTABLE 4
HPTABLE 5
HPTABLE 6
HPTABLE 7
.text
"#,
    sz = const SLOT_BYTES,
    hi = const HI,
);

#[repr(C)]
struct Code {
    run: unsafe extern "sysv64" fn(),
    syscall: u64,
    isr: [u64; 52],
}

extern "C" {
    static orbyt_hp_table: [Code; MAX];
}

// What a helper is doing.
const NONE: u32 = 0;
/// Nothing: the slot is the program's CPU's.
const IDLE: u32 = 1;
/// A thread waits in the slot to be run.
const ORDER: u32 = 2;
const RUNNING: u32 = 3;
/// Interrupted by the system: the slot has the whole thread and it may be taken away.
const PAUSED: u32 = 4;
/// The thread needs the program's CPU.
const DONE: u32 = 5;

static STATE: [AtomicU32; MAX] = [const { AtomicU32::new(NONE) }; MAX];
static STOP: [AtomicBool; MAX] = [const { AtomicBool::new(false) }; MAX];
/// Asleep, or about to be: an order must wake it.
static PARKED: [AtomicBool; MAX] = [const { AtomicBool::new(false) }; MAX];
static CORE: [AtomicUsize; MAX] = [const { AtomicUsize::new(0) }; MAX];
static THREAD: [AtomicU32; MAX] = [const { AtomicU32::new(0) }; MAX];
static CPUS: [AtomicU64; MAX] = [const { AtomicU64::new(0) }; MAX];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ALIVE: AtomicUsize = AtomicUsize::new(0);
static QUIT: AtomicBool = AtomicBool::new(false);
static MAIN: AtomicUsize = AtomicUsize::new(0);
/// The program's CPU is looking at the states: no need to interrupt it.
static LOOKING: AtomicBool = AtomicBool::new(false);

/// The rest of each slot, of whoever the slot belongs to at the moment.
struct More {
    x: Extra,
    key: (i64, i64),
    since: u64,
    ran: u64,
    tag: u64,
    /// The space (by number) as of which change it runs in.
    knows: (usize, u64),
}
static mut MORE: [More; MAX] = [const {
    More { x: Extra { fs_base: 0, gs_base: 0, fs: 0, gs: 0, ds: 0, es: 0, cs: 0x33, ss: 0x2b, full: false, rcx: 0, r11: 0 }, key: (0, 0), since: 0, ran: 0, tag: 0, knows: (0, 0) }
}; MAX];

/// Whether the helper's core tells whose each translation is, and the last change of each
/// space (by number) that it knows of.
static NUMBERS: [AtomicBool; MAX] = [const { AtomicBool::new(false) }; MAX];
static mut SEEN: [[u64; UID as usize]; MAX] = [[0; UID as usize]; MAX];

fn seen(i: usize, id: usize) -> &'static mut u64 {
    unsafe { &mut (*core::ptr::addr_of_mut!(SEEN))[i][id] }
}

fn slot(i: usize) -> &'static mut Slot {
    unsafe { &mut (*core::ptr::addr_of_mut!(ORBYT_HP_SLOTS))[i] }
}

fn more(i: usize) -> &'static mut More {
    unsafe { &mut (*core::ptr::addr_of_mut!(MORE))[i] }
}

/// A thread as it goes to a helper and as it comes back.
pub struct Work<'a> {
    pub key: (i64, i64),
    /// As in a system call: RCX is the instruction pointer and R11 the flags (its own ones
    /// are in `x`).
    pub regs: crate::usermode::SysFrame,
    pub rax: u64,
    pub rsp: u64,
    pub x: Extra,
    pub fx: &'a [u8; FX_BYTES],
}

pub struct Taken {
    pub work: Work<'static>,
    /// An exception's number, [`SYSCALL`] or [`STOPPED`].
    pub vector: u64,
    pub error: u64,
    pub addr: u64,
    /// TSC ticks it ran for.
    pub ran: u64,
    /// What [`order`] was given.
    pub tag: u64,
}

/// How many helpers there are.
#[inline]
pub fn count() -> usize {
    COUNT.load(Ordering::Relaxed)
}

/// Whether a helper has a thread that needs the program's CPU.
#[inline]
pub fn pending() -> bool {
    (0..count()).any(|i| STATE[i].load(Ordering::Acquire) == DONE)
}

/// The program's CPU has nothing to run: looks for `ns` whether a helper needs it.
pub fn look(ns: u64) -> bool {
    LOOKING.store(true, Ordering::SeqCst);
    let end = crate::timer::now_ns() + ns;
    while !pending() && crate::timer::now_ns() < end {
        core::hint::spin_loop();
    }
    LOOKING.store(false, Ordering::SeqCst);
    pending()
}

/// A helper with nothing to do.
pub fn idle() -> Option<usize> {
    (0..count()).find(|&i| STATE[i].load(Ordering::Acquire) == IDLE)
}

/// TSC ticks since helper `i` got its thread (`None`: it has none).
pub fn busy_for(i: usize) -> Option<u64> {
    matches!(STATE[i].load(Ordering::Acquire), ORDER | RUNNING | PAUSED).then(|| crate::io::rdtsc().wrapping_sub(more(i).since))
}

/// Gives helper `i` (idle) a thread of `space`. False: its registers would not be accepted.
pub fn order(i: usize, space: &Space, ldt: &[u64], tls: &[u64; 3], tag: u64, w: &Work) -> bool {
    let c = unsafe { &mut *(CPUS[i].load(Ordering::Acquire) as *mut Cpu) };
    if w.regs.rcx >= TOP {
        return false;
    }
    let s = slot(i);
    let r = &w.regs;
    let (rcx, r11) = if w.x.full { (w.x.rcx, w.x.r11) } else { (r.rcx, r.r11) };
    s.regs = [w.rax, rcx, r.rdx, r.rbx, r.rsi, r.rdi, r.rbp, r.r8, r.r9, r.r10, r11, r.r12, r.r13, r.r14, r.r15];
    s.rip = r.rcx;
    s.cs = if w.x.cs == 0x23 { 0x23 } else { 0x33 };
    s.ss = 0x2b;
    // Interrupts on; nothing of the kernel's (IOPL, NT, VM…).
    s.rflags = (r.r11 & 0x24_0DD5) | 0x202;
    s.rsp = w.rsp;
    // The helper remembers the space as it was the last time: if nothing went away since, it
    // still holds.
    s.uroot = space.user_root();
    s.kroot = BOOT.load(Ordering::Relaxed);
    if NUMBERS[i].load(Ordering::Relaxed) && space.id != 0 {
        more(i).knows = (space.id as usize, space.changed.get());
        if *seen(i, space.id as usize) == space.changed.get() {
            s.uroot |= super::keep();
        }
        s.kroot |= super::keep();
    } else {
        s.uroot &= ADDR;
        more(i).knows = (0, 0);
    }
    s.fx.copy_from_slice(w.fx);
    set_ldt_of(c, ldt);
    c.gdt[12..15].copy_from_slice(tls);
    let m = more(i);
    m.x = w.x;
    m.key = w.key;
    m.tag = tag;
    m.since = crate::io::rdtsc();
    STOP[i].store(false, Ordering::Relaxed);
    STATE[i].store(ORDER, Ordering::SeqCst);
    if PARKED[i].load(Ordering::SeqCst) {
        crate::thread::unpark(THREAD[i].load(Ordering::Relaxed));
        crate::smp::wake_cpu(CORE[i].load(Ordering::Relaxed));
    }
    true
}

/// Stops the threads of the helpers in `which` (a bit each); they can be taken then.
pub fn stop(which: u32) {
    let mut left = which;
    let mut sent = 0u64;
    let mut waited = 0;
    while left != 0 {
        let now = crate::io::rdtsc();
        // An IPI that got lost is sent again.
        let send = sent == 0 || now.wrapping_sub(sent) > 5_000_000;
        for i in 0..MAX {
            if left & (1 << i) == 0 {
                continue;
            }
            STOP[i].store(true, Ordering::SeqCst);
            for from in [ORDER, PAUSED] {
                if STATE[i].compare_exchange(from, DONE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    slot(i).vector = STOPPED;
                }
            }
            if STATE[i].load(Ordering::Acquire) != RUNNING {
                left &= !(1 << i);
            } else if send {
                crate::smp::wake_cpu(CORE[i].load(Ordering::Relaxed));
            }
        }
        if send && left != 0 {
            sent = now;
            waited += 1;
            if waited == 400 {
                crate::serial_println!("[USER] un núcleo ayudante no responde ({:#b})", left);
            }
        }
        core::hint::spin_loop();
    }
}

/// Stops every helper's thread.
pub fn recall_all() {
    recall(0);
}

/// Stops the threads that run in `s`.
pub fn recall_space(s: &Space) {
    recall(s.u as u64);
}

/// The thread helper `i` is running.
pub fn runs(i: usize) -> Option<(i64, i64)> {
    busy_for(i).map(|_| more(i).key)
}

/// Stops the threads that run in the space with user root `u` (0: all): its pages change.
pub(super) fn recall(u: u64) {
    // Only the program's CPU gives threads, and it is the one that changes pages.
    let n = count();
    if n == 0 {
        return;
    }
    let mut which = 0;
    for i in 0..n {
        if matches!(STATE[i].load(Ordering::Acquire), ORDER | RUNNING | PAUSED) && (u == 0 || slot(i).uroot & ADDR == u) {
            which |= 1 << i;
        }
    }
    if which != 0 {
        stop(which);
    }
}

/// The thread that helper `i` gives back, if it does. The helper is idle then; what the
/// result points at is valid until the next [`order`] for it.
pub fn take(i: usize) -> Option<Taken> {
    if STATE[i].load(Ordering::Acquire) != DONE {
        return None;
    }
    let (s, m) = (slot(i), more(i));
    let [rax, rcx, rdx, rbx, rsi, rdi, rbp, r8, r9, r10, r11, r12, r13, r14, r15] = s.regs;
    let regs = crate::usermode::SysFrame { r10, r9, r8, rdx, rsi, rdi, r15, r14, r13, r12, rbx, rbp, r11: s.rflags, rcx: s.rip };
    let x = Extra { cs: s.cs as u16, ss: s.ss as u16, full: s.vector != SYSCALL, rcx, r11, ..m.x };
    let t = Taken { work: Work { key: m.key, regs, rax, rsp: s.rsp, x, fx: &s.fx }, vector: s.vector, error: s.error, addr: s.cr2, ran: m.ran, tag: m.tag };
    STATE[i].store(IDLE, Ordering::Release);
    Some(t)
}

// ───────────── The helpers themselves ─────────────

/// The kernel's own handling of an interrupt that a program's code received.
fn service(vector: u64) {
    unsafe {
        match vector {
            48 => asm!("int 48"),
            49 => asm!("int 49"),
            51 => asm!("int 51"),
            // Legacy lines only reach the boot CPU; 50 is the spurious one.
            _ => {}
        }
    }
}

/// Runs the thread just ordered. Interrupts are off, before and after.
fn run_one(i: usize, c: &Cpu) {
    let (s, m) = (slot(i), more(i));
    let t0 = crate::io::rdtsc();
    load_segments(&m.x, c);
    loop {
        if STOP[i].load(Ordering::SeqCst) {
            s.vector = STOPPED;
            break;
        }
        unsafe { (orbyt_hp_table[i].run)() };
        if s.uroot & 0xFFF != 0 {
            // Only the first time has something to forget.
            s.uroot |= super::keep();
            *seen(i, m.knows.0) = m.knows.1;
        }
        let v = s.vector;
        m.x = segments();
        if !(32..256).contains(&v) {
            break;
        }
        m.ran = crate::io::rdtsc().wrapping_sub(t0);
        if STOP[i].load(Ordering::SeqCst) {
            // The program's CPU is waiting: the interrupt comes after.
            s.vector = STOPPED;
            STATE[i].store(DONE, Ordering::SeqCst);
            return service(v);
        }
        STATE[i].store(PAUSED, Ordering::SeqCst);
        // Other threads of this core may run here.
        service(v);
        if STATE[i].compare_exchange(PAUSED, RUNNING, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return; // taken away meanwhile
        }
        load_segments(&m.x, c);
    }
    m.ran = crate::io::rdtsc().wrapping_sub(t0);
    let asked = STOP[i].load(Ordering::SeqCst);
    STATE[i].store(DONE, Ordering::SeqCst);
    if !asked && !LOOKING.load(Ordering::SeqCst) {
        crate::smp::wake_cpu(MAIN.load(Ordering::Relaxed));
    }
}

fn helper(i: usize, core: usize) {
    crate::thread::pin_current_to(core);
    let layout = Layout::new::<Cpu>();
    let p = unsafe { alloc_zeroed(layout) } as *mut Cpu;
    if !p.is_null() && !QUIT.load(Ordering::Acquire) {
        unsafe {
            asm!("cli");
            crate::usermode::prepare_cpu();
            let _ = crate::paging::enable_smep();
            let mut saved = Saved::now();
            if (saved.cr3 ^ BOOT.load(Ordering::Relaxed)) & ADDR != 0 {
                crate::serial_println!("[USER] ayudante {}: otras tablas de páginas", i);
                asm!("sti");
                dealloc(p as *mut u8, layout);
                ALIVE.fetch_sub(1, Ordering::Release);
                return;
            }
            saved.no_global_pages();
            set_cr3(saved.cr3);
            (*core::ptr::addr_of_mut!(SEEN))[i].fill(0);
            NUMBERS[i].store(super::keep() != 0 && numbers_on(), Ordering::Relaxed);
            let t = &orbyt_hp_table[i];
            load_tables(&mut *p, &saved, &t.isr, t.syscall);
            CPUS[i].store(p as u64, Ordering::Release);
            STATE[i].store(IDLE, Ordering::Release);
            while !QUIT.load(Ordering::Acquire) {
                if STATE[i].compare_exchange(ORDER, RUNNING, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                    run_one(i, &*p);
                    continue;
                }
                // The next one often comes at once; then it sleeps.
                asm!("sti");
                let ready = || STATE[i].load(Ordering::SeqCst) == ORDER || QUIT.load(Ordering::SeqCst);
                let t = crate::timer::now_ns();
                while !ready() && crate::timer::now_ns() < t + 400_000 {
                    core::hint::spin_loop();
                }
                if !ready() {
                    PARKED[i].store(true, Ordering::SeqCst);
                    crate::thread::park(&ready);
                    PARKED[i].store(false, Ordering::SeqCst);
                }
                asm!("cli");
            }
            STATE[i].store(NONE, Ordering::Release);
            restore_tables(&saved);
            numbers_off();
            saved.global_pages_back();
            asm!("sti");
        }
    }
    if !p.is_null() {
        unsafe { dealloc(p as *mut u8, layout) };
    }
    ALIVE.fetch_sub(1, Ordering::Release);
}

/// Starts the helpers for the program about to run on this CPU: one per core that is not the
/// desktop's, this one, or the one a virtual machine's timers need.
pub(super) fn start() {
    let (me, n) = (crate::smp::cpu_index(), crate::smp::cpus_online());
    if me == 0 || n < 4 {
        return;
    }
    MAIN.store(me, Ordering::Relaxed);
    QUIT.store(false, Ordering::Release);
    let mut k = 0;
    for core in (1..n).filter(|&c| c != me && crate::smp::timer_core() != Some(c) && crate::timer::tsc::apart(me, c) < 5_000).take(MAX) {
        CORE[k].store(core, Ordering::Relaxed);
        STATE[k].store(NONE, Ordering::Relaxed);
        PARKED[k].store(false, Ordering::Relaxed);
        ALIVE.fetch_add(1, Ordering::AcqRel);
        match crate::thread::spawn("ayudante", move || helper(k, core)) {
            Ok(id) => THREAD[k].store(id, Ordering::Relaxed),
            Err(_) => {
                ALIVE.fetch_sub(1, Ordering::AcqRel);
                break;
            }
        }
        k += 1;
    }
    COUNT.store(k, Ordering::Release);
}

/// Ends the helpers (their threads are lost: the program is over).
pub(super) fn end() {
    if ALIVE.load(Ordering::Acquire) == 0 {
        COUNT.store(0, Ordering::Release);
        return;
    }
    recall(0);
    QUIT.store(true, Ordering::SeqCst);
    let mut t = 0;
    while ALIVE.load(Ordering::Acquire) != 0 {
        if crate::timer::now_ns() > t + 2_000_000 {
            t = crate::timer::now_ns();
            for i in 0..count() {
                crate::thread::unpark(THREAD[i].load(Ordering::Relaxed));
                crate::smp::wake_cpu(CORE[i].load(Ordering::Relaxed));
            }
        }
        core::hint::spin_loop();
    }
    COUNT.store(0, Ordering::Release);
}
