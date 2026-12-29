//! Private address spaces for user programs.
//!
//! `usermode` gives a program one 512 GiB slot next to the kernel's identity map. Some
//! programs need more: several processes, each with the whole lower half of the address
//! space to itself, low addresses included (where the kernel's own memory is mapped).
//!
//! A [`Space`] has two page-table roots that share their lower tables:
//!
//! * the **user root**, active while the program runs: the program's memory in the lower
//!   half, and the kernel's memory only at [`HI`] (supervisor only), for the entry code;
//! * the **kernel root**, active while the kernel works for it: the kernel's identity map as
//!   always, plus the program's memory. Its first 512 GiB, whose addresses the identity
//!   map takes, are seen at [`LOW`] (see [`kptr`]).
//!
//! Interrupts and system calls enter through stubs that run at their [`HI`] address, switch
//! to the kernel root and continue in the normal code. Exceptions raised by the program are
//! handed to the system call handler ([`FAULT`]) with all its registers, so an external
//! module can page memory in, deliver signals or switch threads. All this is set up on the
//! program's CPU when it starts and undone when it ends: nothing changes for the rest.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::usermode::{self, Outcome};

pub mod crew;

/// Where every space maps the kernel's memory (what the identity map has below 512 GiB).
pub const HI: u64 = 0xFFFF_C000_0000_0000;
/// Where the kernel sees the program's first 512 GiB.
pub const LOW: u64 = 0xFFFF_8000_0000_0000;
/// End of the addresses a program can use.
pub const TOP: u64 = 0x7FFF_FFFF_F000;
const SLOT: u64 = 1 << 39;

/// "System call numbers" the handler gets for exceptions and for the timer.
pub const FAULT: u64 = u64::MAX - 1;
/// Vector in [`Fault`] when the timer (not an exception) interrupted the program.
pub const TICK: u64 = 255;

pub const P: u64 = 1;
pub const W: u64 = 2;
const U: u64 = 4;
const HUGE: u64 = 1 << 7;
/// Software bit: the page belongs to the frame pool (counted references).
pub const OWNED: u64 = 1 << 9;
/// Software bit: the page has memory but no access now (present bit clear).
pub const PARKED: u64 = 1 << 10;
pub const NX: u64 = 1 << 63;
pub const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

global_asm!(
    r#"
.section .data
.balign 64
.global ORBYT_SP_ON
ORBYT_SP_ON: .quad 0
.global ORBYT_SP_TICK
ORBYT_SP_TICK: .quad 0
.global ORBYT_SP_K
ORBYT_SP_K: .quad 0
.global ORBYT_SP_U
ORBYT_SP_U: .quad 0
.global ORBYT_SP_RAX
ORBYT_SP_RAX: .quad 0
.global ORBYT_SP_RCX
ORBYT_SP_RCX: .quad 0
.global ORBYT_SP_R11
ORBYT_SP_R11: .quad 0
.global ORBYT_SP_FULL
ORBYT_SP_FULL: .quad 0
.global ORBYT_SP_CS
ORBYT_SP_CS: .quad 0x33
.global ORBYT_SP_SS
ORBYT_SP_SS: .quad 0x2b
.global ORBYT_SP_VEC
ORBYT_SP_VEC: .quad 0
.global ORBYT_SP_ERR
ORBYT_SP_ERR: .quad 0
.global ORBYT_SP_CR2
ORBYT_SP_CR2: .quad 0
.global ORBYT_SP_FAST
ORBYT_SP_FAST: .quad 0
orbyt_sp_hi: .quad {hi}
.balign 16
orbyt_sp_spare: .space 512
orbyt_sp_iret: .quad 0, 0, 0, 0, 0, 0
.text

// System call entry. Runs at its HI address with the user root.
.global orbyt_sp_syscall
orbyt_sp_syscall:
    mov [rip + ORBYT_USER_RSP], rsp
    mov [rip + ORBYT_SP_RAX], rax
    mov rax, [rip + ORBYT_SP_K]
    mov cr3, rax
    mov rsp, [rip + ORBYT_SYSCALL_STACK_TOP]
    lea rax, [rip + 2f]
    push rcx
    movabs rcx, {hi}
    sub rax, rcx
    mov rcx, [rsp]
    jmp rax
2:
    push r11
    mov qword ptr [rip + ORBYT_SP_FULL], 0
    mov qword ptr [rip + ORBYT_SP_CS], 0x33
    mov qword ptr [rip + ORBYT_SP_SS], 0x2b
    mov rax, [rip + ORBYT_SP_RAX]
orbyt_sp_pushed:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    push rdi
    push rsi
    push rdx
    push r8
    push r9
    push r10
    mov rdi, rax
    mov rsi, rsp
    mov rbp, rsp
    sub rsp, 896
    and rsp, -64
    cmp dword ptr [rip + ORBYT_XSAVE], 0
    je 2f
    xor eax, eax
    mov [rsp + 512], rax
    mov [rsp + 520], rax
    mov [rsp + 528], rax
    xor edx, edx
    mov eax, 7
    xsave [rsp]
    jmp 3f
2:
    fxsave [rsp]
3:
    cld
    call orbyt_syscall_dispatch
    mov rcx, rax
    cmp dword ptr [rip + ORBYT_XSAVE], 0
    je 2f
    xor edx, edx
    mov eax, 7
    xrstor [rsp]
    jmp 3f
2:
    fxrstor [rsp]
3:
    mov rax, rcx
    mov rsp, rbp
orbyt_sp_out:
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rsi
    pop rdi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    pop r11
    pop rcx
    // A plain system call goes back with `sysret`, a good deal cheaper than `iretq`.
    cmp qword ptr [rip + ORBYT_SP_FULL], 0
    jne 9f
    cmp qword ptr [rip + ORBYT_SP_FAST], 0
    je 9f
    cmp qword ptr [rip + ORBYT_SP_CS], 0x33
    jne 9f
    mov [rip + ORBYT_SP_RAX], rax
    mov rax, rcx
    shr rax, 47
    jnz 8f
    lea rax, [rip + 7f]
    add rax, [rip + orbyt_sp_hi]
    jmp rax
7:
    mov rax, [rip + ORBYT_SP_U]
    mov cr3, rax
    mov rsp, [rip + ORBYT_USER_RSP]
    mov rax, [rip + ORBYT_SP_RAX]
    sysretq
8:
    mov rax, [rip + ORBYT_SP_RAX]
9:
    mov [rip + orbyt_sp_iret], rcx
    mov [rip + orbyt_sp_iret + 16], r11
    cmp qword ptr [rip + ORBYT_SP_FULL], 0
    jne 1f
    mov [rip + ORBYT_SP_R11], r11
    jmp 2f
1:
    mov rcx, [rip + ORBYT_SP_RCX]
2:
    mov r11, [rip + ORBYT_SP_CS]
    mov [rip + orbyt_sp_iret + 8], r11
    mov r11, [rip + ORBYT_USER_RSP]
    mov [rip + orbyt_sp_iret + 24], r11
    mov r11, [rip + ORBYT_SP_SS]
    mov [rip + orbyt_sp_iret + 32], r11
    mov [rip + ORBYT_SP_RAX], rax
    movabs rax, {hi}
    lea rsp, [rip + orbyt_sp_iret]
    add rsp, rax
    lea r11, [rip + 3f]
    add r11, rax
    jmp r11
3:
    mov rax, [rip + ORBYT_SP_U]
    mov cr3, rax
    mov rax, [rip + ORBYT_SP_RAX]
    mov r11, [rip + ORBYT_SP_R11]
    iretq

// Interrupts and exceptions while a space is active (all vectors, at their HI address).
.global orbyt_sp_isr
orbyt_sp_isr:
    cld
    push rax
    push rcx
    test byte ptr [rsp + 40], 3
    jnz 5f
    // From the kernel: the kernel root is active; only an IST stack is at a HI address.
    movabs rcx, {hi}
    cmp rsp, rcx
    jb 4f
    sub rsp, rcx
4:
    lea rax, [rip + orbyt_isr_pushed2]
    sub rax, rcx
    jmp rax
5:
    mov rax, [rip + ORBYT_SP_K]
    mov cr3, rax
    movabs rcx, {hi}
    sub rsp, rcx
    lea rax, [rip + 6f]
    sub rax, rcx
    jmp rax
6:
    cmp qword ptr [rsp + 16], 32
    jae orbyt_isr_pushed2

// An exception (or timer tick) of the program becomes a call to the system call handler.
// Stack: rcx, rax, vector, error, rip, cs, rflags, rsp, ss.
orbyt_sp_fault:
    mov rax, [rsp + 16]
    mov [rip + ORBYT_SP_VEC], rax
    mov rax, [rsp + 24]
    mov [rip + ORBYT_SP_ERR], rax
    mov rax, cr2
    mov [rip + ORBYT_SP_CR2], rax
    mov rax, [rsp + 40]
    mov [rip + ORBYT_SP_CS], rax
    mov rax, [rsp + 64]
    mov [rip + ORBYT_SP_SS], rax
    mov rax, [rsp + 56]
    mov [rip + ORBYT_USER_RSP], rax
    mov rax, [rsp + 8]
    mov [rip + ORBYT_SP_RAX], rax
    mov rax, [rsp]
    mov [rip + ORBYT_SP_RCX], rax
    mov [rip + ORBYT_SP_R11], r11
    mov qword ptr [rip + ORBYT_SP_FULL], 1
    mov rcx, [rsp + 32]
    mov r11, [rsp + 48]
    mov rsp, [rip + ORBYT_SYSCALL_STACK_TOP]
    push rcx
    push r11
    mov rax, -2
    jmp orbyt_sp_pushed

// End of an interrupt that resumes the program: rsp = its frame (identity address), FPU
// state already restored (see isr_common).
.global orbyt_sp_leave
orbyt_sp_leave:
    cmp qword ptr [rip + ORBYT_SP_TICK], 0
    je 7f
    mov qword ptr [rip + ORBYT_SP_TICK], 0
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    push rax
    push rcx
    mov qword ptr [rsp + 16], 255
    jmp orbyt_sp_fault
7:
    movabs rax, {hi}
    add rsp, rax
    lea rcx, [rip + 8f]
    add rcx, rax
    jmp rcx
8:
    mov rax, [rip + ORBYT_SP_U]
    mov cr3, rax
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    add rsp, 16
    iretq

// orbyt_sp_enter(entry: rdi, user_rsp: rsi) -> exit code, via orbyt_user_return
.global orbyt_sp_enter
orbyt_sp_enter:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    cli
    mov [rip + ORBYT_KERNEL_RSP], rsp
    mov [rip + ORBYT_USER_RSP], rsi
    mov qword ptr [rip + ORBYT_SP_FULL], 0
    mov qword ptr [rip + ORBYT_SP_CS], 0x33
    mov qword ptr [rip + ORBYT_SP_SS], 0x2b
    mov rsp, [rip + ORBYT_SYSCALL_STACK_TOP]
    push rdi
    push 0x202
    xor eax, eax
    .rept 12
    push rax
    .endr
    jmp orbyt_sp_out

// orbyt_sp_try(f: rdi, arg: rsi): calls f(arg). A program ended meanwhile (orbyt_user_return)
// comes back here with its code, as no program was entered yet to come back from.
.global orbyt_sp_try
orbyt_sp_try:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rip + ORBYT_KERNEL_RSP], rsp
    mov rax, rdi
    mov rdi, rsi
    sub rsp, 8
    call rax
    add rsp, 8
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret

.macro SPN vec
orbyt_sp_isr_\vec:
    push 0
    push \vec
    jmp orbyt_sp_isr
.endm
.macro SPE vec
orbyt_sp_isr_\vec:
    push \vec
    jmp orbyt_sp_isr
.endm
.irp v, 0,1,2,3,4,5,6,7,9,15,16,18,19,20,22,23,24,25,26,27,28,31
SPN \v
.endr
.irp v, 8,10,11,12,13,14,17,21,29,30
SPE \v
.endr
.irp v, 32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51
SPN \v
.endr

.section .rdata,"dr"
.balign 8
.global orbyt_sp_isr_table
orbyt_sp_isr_table:
.irp v, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25
    .quad orbyt_sp_isr_\v
.endr
.irp v, 26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51
    .quad orbyt_sp_isr_\v
.endr
.text
"#,
    hi = const HI,
);

extern "sysv64" {
    fn orbyt_sp_syscall();
    fn orbyt_sp_enter(entry: u64, user_rsp: u64) -> i64;
    fn orbyt_sp_try(f: extern "sysv64" fn(*mut Setup) -> i64, arg: *mut Setup) -> i64;
}
extern "C" {
    static orbyt_sp_isr_table: [u64; 52];
    static mut ORBYT_SP_ON: u64;
    static mut ORBYT_SP_TICK: u64;
    static mut ORBYT_SP_K: u64;
    static mut ORBYT_SP_U: u64;
    static mut ORBYT_SP_RAX: u64;
    static mut ORBYT_SP_RCX: u64;
    static mut ORBYT_SP_R11: u64;
    static mut ORBYT_SP_FULL: u64;
    static mut ORBYT_SP_CS: u64;
    static mut ORBYT_SP_SS: u64;
    static mut ORBYT_SP_VEC: u64;
    static mut ORBYT_SP_ERR: u64;
    static mut ORBYT_SP_CR2: u64;
    static mut ORBYT_SP_FAST: u64;
}

unsafe fn wrmsr(msr: u32, v: u64) {
    asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack));
}

unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack));
    ((hi as u64) << 32) | lo as u64
}

fn cr3() -> u64 {
    let v: u64;
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

unsafe fn set_cr3(v: u64) {
    asm!("mov cr3, {}", in(reg) v, options(nostack, preserves_flags));
}

fn invlpg(a: u64) {
    unsafe { asm!("invlpg [{}]", in(reg) a, options(nostack, preserves_flags)) };
}

// ───────────── What the processor remembers of the page tables ─────────────
//
// Going into the kernel and back changes the page tables twice, and without more the processor
// forgets all the translations each time: with a hundred thousand system calls a second,
// programs spent as long finding their memory again as working. Where the processor can tell
// whose each translation is (PCID, and INVPCID to drop just some), every space has two
// numbers, one per root, and only what changes is dropped. The system's own tables are 0.

/// Bit 63 of CR3 (keep what is remembered under that number), or 0 without PCID.
static KEEP: AtomicU64 = AtomicU64::new(0);
/// Numbers not in use.
static mut IDS: Vec<u16> = Vec::new();
/// Goes up with every change that some core could remember wrongly.
static CHANGES: AtomicU64 = AtomicU64::new(1);

fn keep() -> u64 {
    KEEP.load(Ordering::Relaxed)
}

fn change() -> u64 {
    CHANGES.fetch_add(1, Ordering::Relaxed)
}

/// Drops from this CPU what it remembers under `id`: address `a` (`kind` 0) or all of it (1);
/// with 3, everything of everyone.
fn forget(kind: u64, id: u64, a: u64) {
    let what = [id, a];
    unsafe { asm!("invpcid {}, [{}]", in(reg) kind, in(reg) &what, options(nostack, preserves_flags)) };
}

/// This CPU starts telling whose each translation is, if it can (CR3 must have number 0).
unsafe fn numbers_on() -> bool {
    let can = crate::io::cpuid(1, 0).ecx & (1 << 17) != 0 && crate::io::cpuid(0, 0).eax >= 7 && crate::io::cpuid(7, 0).ebx & (1 << 10) != 0;
    if !can || cr3() & 0xFFF != 0 {
        return false;
    }
    let mut v: u64;
    asm!("mov {}, cr4", out(reg) v, options(nomem, nostack));
    v |= 1 << 17;
    asm!("mov cr4, {}", in(reg) v, options(nostack));
    true
}

/// As before (CR3 has number 0 again). Forgets everything.
unsafe fn numbers_off() {
    let mut v: u64;
    asm!("mov {}, cr4", out(reg) v, options(nomem, nostack));
    if v & 1 << 17 != 0 {
        v &= !(1 << 17);
        asm!("mov cr4, {}", in(reg) v, options(nostack));
    }
}

/// The kernel changed its own pages on this CPU: they are in every space.
pub(crate) fn kernel_pages_changed() {
    if active() && keep() != 0 && crate::smp::cpu_index() == PROGRAM_CPU.load(Ordering::Relaxed) {
        forget(3, 0, 0);
    }
}

/// Whether a program with private spaces is running.
#[inline]
pub fn active() -> bool {
    unsafe { core::ptr::read_volatile(&raw const ORBYT_SP_ON) != 0 }
}

/// The kernel's pointer to user address `a` of the active space.
#[inline]
pub fn kptr(a: u64) -> u64 {
    if a < SLOT && active() {
        a + LOW
    } else {
        a
    }
}

/// The same whether or not that space is the active one.
fn kptr_of(a: u64) -> u64 {
    if a < SLOT {
        a + LOW
    } else {
        a
    }
}

/// The user address behind a kernel pointer, if it is one.
fn user_of(k: u64) -> Option<u64> {
    if (LOW..LOW + SLOT).contains(&k) {
        Some(k - LOW)
    } else if (SLOT..TOP).contains(&k) {
        Some(k)
    } else {
        None
    }
}

// ───────────── Frames ─────────────

const CHUNK: u64 = 2 << 20;
struct Frames {
    /// Free frames, reused first.
    free: Vec<u64>,
    /// 2 MiB blocks taken from the heap, by address / 2 MiB: reference counts.
    chunks: Vec<Option<Box<[u16; 512]>>>,
    used: usize,
}
static mut FRAMES: Frames = Frames { free: Vec::new(), chunks: Vec::new(), used: 0 };
/// Memory a program always leaves for the rest of the system.
const RESERVE: usize = 256 << 20;

fn frames() -> &'static mut Frames {
    unsafe { &mut *core::ptr::addr_of_mut!(FRAMES) }
}

fn count(p: u64) -> &'static mut u16 {
    let c = frames().chunks[(p / CHUNK) as usize].as_mut().expect("marco ajeno");
    &mut c[((p % CHUNK) / 4096) as usize]
}

/// A page of memory with one reference; `zero`: filled with zeros.
pub fn frame_alloc(zero: bool) -> Option<u64> {
    let f = frames();
    if f.free.is_empty() {
        if crate::memory::free_bytes() < RESERVE + CHUNK as usize {
            return None;
        }
        let m = unsafe { alloc::alloc::alloc(Layout::from_size_align(CHUNK as usize, CHUNK as usize).ok()?) } as u64;
        if m == 0 {
            return None;
        }
        let i = (m / CHUNK) as usize;
        while f.chunks.len() <= i {
            f.chunks.push(None);
        }
        f.chunks[i] = Some(Box::new([0; 512]));
        f.free.reserve(512);
        for k in (0..512).rev() {
            f.free.push(m + k * 4096);
        }
    }
    let p = f.free.pop()?;
    f.used += 1;
    *count(p) = 1;
    if zero {
        unsafe { core::ptr::write_bytes(p as *mut u8, 0, 4096) };
    }
    Some(p)
}

pub fn frame_ref(p: u64) {
    *count(p) += 1;
}

pub fn frame_refs(p: u64) -> u16 {
    *count(p)
}

pub fn frame_unref(p: u64) {
    let c = count(p);
    *c -= 1;
    if *c == 0 {
        let f = frames();
        f.used -= 1;
        f.free.push(p);
    }
}

/// Bytes of memory programs use now.
pub fn frames_used() -> usize {
    frames().used * 4096
}

/// Gives every block back to the system (no space may be left).
fn frames_reset() {
    let f = frames();
    f.free = Vec::new();
    for (i, c) in core::mem::take(&mut f.chunks).into_iter().enumerate() {
        if c.is_some() {
            unsafe { dealloc((i as u64 * CHUNK) as *mut u8, Layout::from_size_align_unchecked(CHUNK as usize, CHUNK as usize)) };
        }
    }
    f.used = 0;
}

// ───────────── Page tables ─────────────

fn table() -> Option<*mut u64> {
    let p = unsafe { alloc_zeroed(Layout::from_size_align_unchecked(4096, 4096)) } as *mut u64;
    (!p.is_null()).then_some(p)
}

unsafe fn free_table(p: u64) {
    dealloc(p as *mut u8, Layout::from_size_align_unchecked(4096, 4096));
}

pub struct Space {
    k: *mut u64,
    u: *mut u64,
    /// Its number (0: none); the kernel root's is this one, the user root's [`UID`] more.
    id: u64,
    /// [`CHANGES`] when something of it last changed or went away.
    changed: core::cell::Cell<u64>,
}

const UID: u64 = 2048;

/// The page tables of the rest of the system, while a program with spaces runs.
static BOOT: AtomicU64 = AtomicU64::new(0);

/// Whether the kernel itself uses the 512 GiB around `a` (devices mapped very high), so
/// programs cannot.
pub fn taken(a: u64) -> bool {
    let boot = (BOOT.load(Ordering::Relaxed) & ADDR) as *const u64;
    a >= SLOT && !boot.is_null() && unsafe { *boot.add(((a >> 39) & 511) as usize) } & P != 0
}

impl Space {
    pub fn new() -> Option<Space> {
        let boot = (BOOT.load(Ordering::Relaxed) & ADDR) as *const u64;
        if boot.is_null() {
            return None;
        }
        let (k, u) = (table()?, table()?);
        unsafe {
            for i in 0..512 {
                *k.add(i) = *boot.add(i);
            }
            *u.add(((HI >> 39) & 511) as usize) = *boot;
        }
        let id = if keep() != 0 { unsafe { (*core::ptr::addr_of_mut!(IDS)).pop() }.unwrap_or(0) as u64 } else { 0 };
        let s = Space { k, u, id, changed: core::cell::Cell::new(change()) };
        s.forget_all(); // of whoever had the number before
        Some(s)
    }

    /// Runs the program in this space from now on.
    pub fn activate(&self) {
        let keep = if self.id != 0 { keep() } else { 0 };
        unsafe {
            ORBYT_SP_K = self.k as u64 | self.id | keep;
            ORBYT_SP_U = self.user_root() | keep;
            set_cr3(ORBYT_SP_K);
        }
    }

    fn is_active(&self) -> bool {
        unsafe { ORBYT_SP_K & ADDR == self.k as u64 }
    }

    /// CR3 for the user root, but for the bit that keeps what is remembered.
    fn user_root(&self) -> u64 {
        self.u as u64 | if self.id != 0 { self.id + UID } else { 0 }
    }

    /// The entry of `va` lost something this CPU may remember.
    fn forget(&self, va: u64) {
        self.changed.set(change());
        if self.id != 0 {
            forget(0, self.id, kptr_of(va));
            forget(0, self.id + UID, va);
        } else if self.is_active() {
            invlpg(kptr(va));
        }
    }

    fn forget_all(&self) {
        self.changed.set(change());
        if self.id != 0 {
            forget(1, self.id, 0);
            forget(1, self.id + UID, 0);
        } else if self.is_active() {
            unsafe { set_cr3(self.k as u64) };
        }
    }

    /// Entry of the last-level table for `va`; makes the tables on the way if asked.
    fn pte(&self, va: u64, make: bool) -> Option<*mut u64> {
        if va >= TOP {
            return None;
        }
        unsafe {
            let i = ((va >> 39) & 511) as usize;
            let e = self.u.add(i);
            if *e & P == 0 {
                if !make || taken(va) {
                    return None;
                }
                let t = table()?;
                *e = t as u64 | P | W | U;
                *self.k.add(if i == 0 { ((LOW >> 39) & 511) as usize } else { i }) = *e;
            }
            let mut t = (*e & ADDR) as *mut u64;
            for shift in [30, 21] {
                let e = t.add(((va >> shift) & 511) as usize);
                if *e & P == 0 {
                    if !make {
                        return None;
                    }
                    *e = table()? as u64 | P | W | U;
                }
                t = (*e & ADDR) as *mut u64;
            }
            Some(t.add(((va >> 12) & 511) as usize))
        }
    }

    /// The entry of `va` (0 if it has none).
    pub fn get(&self, va: u64) -> u64 {
        self.pte(va, false).map(|p| unsafe { *p }).unwrap_or(0)
    }

    /// Sets the entry of `va`: physical page and `P`/`W`/`NX`/`OWNED`/`PARKED` bits.
    pub fn set(&self, va: u64, e: u64) -> bool {
        let Some(p) = self.pte(va, true) else { return false };
        // A page another core may be using goes, or loses a permission: its thread stops.
        let old = unsafe { *p };
        if old & P != 0 && (e & P == 0 || (old ^ e) & ADDR != 0 || old & W & !e != 0 || e & NX & !old != 0) {
            crew::recall(self.u as u64);
        }
        let new = if e == 0 { 0 } else { e | U };
        unsafe { *p = new };
        // What was not there is not remembered.
        if old & P != 0 && old != new {
            self.forget(va);
        }
        true
    }

    /// Calls `f(address, entry)` for each page of `from..to` that has an entry; skips empty
    /// tables. `f` may change the entry.
    pub fn walk(&self, from: u64, to: u64, mut f: impl FnMut(u64, &mut u64)) {
        let to = to.min(TOP);
        let mut va = from & !0xFFF;
        let mut touched = 0;
        let mut stopped = false;
        while va < to {
            let mut t = self.u as *const u64;
            let mut skip = 0;
            for shift in [39u64, 30, 21] {
                let e = unsafe { *t.add(((va >> shift) & 511) as usize) };
                if e & P == 0 {
                    skip = shift;
                    break;
                }
                t = (e & ADDR) as *const u64;
            }
            if skip != 0 {
                va = ((va >> skip) + 1) << skip;
                continue;
            }
            let end = (((va >> 21) + 1) << 21).min(to);
            while va < end {
                let p = unsafe { &mut *(t as *mut u64).add(((va >> 12) & 511) as usize) };
                if *p != 0 {
                    if *p & P != 0 && !stopped {
                        stopped = true;
                        crew::recall(self.u as u64);
                    }
                    let old = *p;
                    f(va, p);
                    if old & P != 0 && *p != old {
                        touched += 1;
                        if touched <= 32 {
                            self.forget(va);
                        }
                    }
                }
                va += 4096;
            }
        }
        if touched > 32 {
            self.forget_all();
        }
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        crew::recall(self.u as u64);
        if self.is_active() {
            let b = BOOT.load(Ordering::Relaxed);
            unsafe {
                ORBYT_SP_K = b;
                set_cr3(b);
            }
        }
        if self.id != 0 {
            unsafe { (*core::ptr::addr_of_mut!(IDS)).push(self.id as u16) };
        }
        unsafe {
            for i in 0..256 {
                let e = *self.u.add(i);
                if e & P == 0 {
                    continue;
                }
                for j in 0..512 {
                    let e = *((e & ADDR) as *const u64).add(j);
                    if e & P == 0 || e & HUGE != 0 {
                        continue;
                    }
                    for k in 0..512 {
                        let e = *((e & ADDR) as *const u64).add(k);
                        if e & P != 0 {
                            free_table(e & ADDR);
                        }
                    }
                    free_table(e & ADDR);
                }
                free_table(e & ADDR);
            }
            free_table(self.u as u64);
            free_table(self.k as u64);
        }
    }
}

// ───────────── Registers beyond the system call frame ─────────────

/// Segments and the registers a system call loses, of the interrupted program.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extra {
    pub fs_base: u64,
    pub gs_base: u64,
    pub fs: u16,
    pub gs: u16,
    pub ds: u16,
    pub es: u16,
    pub cs: u16,
    pub ss: u16,
    /// The program was interrupted anywhere (not in `syscall`): RCX and R11 are its own.
    pub full: bool,
    pub rcx: u64,
    pub r11: u64,
}

impl Default for Extra {
    fn default() -> Extra {
        Extra { fs_base: 0, gs_base: 0, fs: 0, gs: 0, ds: 0, es: 0, cs: 0x33, ss: 0x2b, full: false, rcx: 0, r11: 0 }
    }
}

static FSGSBASE: AtomicBool = AtomicBool::new(false);

/// Whether programs may use `rdfsbase` and friends.
pub fn has_fsgsbase() -> bool {
    FSGSBASE.load(Ordering::Relaxed)
}

/// The segments and bases this CPU has now.
fn segments() -> Extra {
    let (mut fs, mut gs, mut ds, mut es) = (0u16, 0u16, 0u16, 0u16);
    unsafe {
        asm!("mov {0:x}, fs", "mov {1:x}, gs", "mov {2:x}, ds", "mov {3:x}, es",
            inout(reg) fs, inout(reg) gs, inout(reg) ds, inout(reg) es, options(nomem, nostack));
        let (fs_base, gs_base);
        if has_fsgsbase() {
            asm!("rdfsbase {}", "rdgsbase {}", out(reg) fs_base, out(reg) gs_base, options(nomem, nostack));
        } else {
            fs_base = rdmsr(0xC000_0100);
            gs_base = rdmsr(0xC000_0101);
        }
        Extra { fs_base, gs_base, fs, gs, ds, es, ..Extra::default() }
    }
}

pub fn save_extra() -> Extra {
    unsafe {
        Extra {
            cs: ORBYT_SP_CS as u16,
            ss: ORBYT_SP_SS as u16,
            full: ORBYT_SP_FULL != 0,
            rcx: ORBYT_SP_RCX,
            r11: ORBYT_SP_R11,
            ..segments()
        }
    }
}

/// A selector the program may have loaded: null, or a present user segment.
fn sel_ok(s: u16, c: &Cpu) -> u16 {
    if s & 0xFFFC == 0 {
        return s;
    }
    let i = (s >> 3) as usize;
    let d = if s & 4 != 0 { c.ldt[i] } else { c.gdt.get(i).copied().unwrap_or(0) };
    // Present, DPL 3, code or data; data, or readable code.
    if d >> 47 & 1 == 1 && d >> 45 & 3 == 3 && d >> 44 & 1 == 1 && (d >> 43 & 1 == 0 || d >> 41 & 1 == 1) && s & 3 == 3 {
        s
    } else {
        0
    }
}

/// Puts the segments and bases of `x` in this CPU, whose tables are `c`.
fn load_segments(x: &Extra, c: &Cpu) {
    let (fs, gs, ds, es) = (sel_ok(x.fs, c), sel_ok(x.gs, c), sel_ok(x.ds, c), sel_ok(x.es, c));
    unsafe {
        asm!("mov fs, {0:x}", "mov gs, {1:x}", "mov ds, {2:x}", "mov es, {3:x}",
            in(reg) fs, in(reg) gs, in(reg) ds, in(reg) es, options(nostack));
    }
    set_bases(x.fs_base, x.gs_base);
}

/// Makes `x` what the program resumes with.
pub fn load_extra(x: &Extra) {
    load_segments(x, cpu());
    unsafe {
        // Only the segments made for programs; anything else would stop the return.
        ORBYT_SP_CS = if x.cs == 0x23 { 0x23 } else { 0x33 };
        ORBYT_SP_SS = 0x2b;
        ORBYT_SP_FULL = x.full as u64;
        ORBYT_SP_RCX = x.rcx;
        ORBYT_SP_R11 = x.r11;
    }
}

/// Sets the FS and GS base addresses.
pub fn set_bases(fs: u64, gs: u64) {
    // Both must be canonical, or the CPU faults.
    let ok = |v: u64| if v < 1 << 47 || v >= !0 << 47 { v } else { 0 };
    let (fs, gs) = (ok(fs), ok(gs));
    unsafe {
        if has_fsgsbase() {
            asm!("wrfsbase {}", "wrgsbase {}", in(reg) fs, in(reg) gs, options(nostack));
        } else {
            wrmsr(0xC000_0100, fs);
            wrmsr(0xC000_0101, gs);
        }
    }
}

/// What interrupted the program (in a [`FAULT`] call).
#[derive(Clone, Copy, Debug)]
pub struct Fault {
    pub vector: u64,
    pub error: u64,
    pub addr: u64,
    /// The program's RAX; what the handler returns is what it resumes with.
    pub rax: u64,
}

pub fn fault() -> Fault {
    unsafe { Fault { vector: ORBYT_SP_VEC, error: ORBYT_SP_ERR, addr: ORBYT_SP_CR2, rax: ORBYT_SP_RAX } }
}

/// Makes [`fault`] say this: what a thread that ran on another core needs.
pub fn set_fault(f: &Fault) {
    unsafe { (ORBYT_SP_VEC, ORBYT_SP_ERR, ORBYT_SP_CR2, ORBYT_SP_RAX) = (f.vector, f.error, f.addr, f.rax) };
}

/// The timer found the program in its own code: it goes through the handler ([`TICK`]).
pub(crate) fn tick() {
    if active() {
        unsafe { ORBYT_SP_TICK = 1 };
    }
}

// ───────────── The program's CPU ─────────────

const LDT_LEN: usize = 8192;

#[repr(C, align(4096))]
struct Cpu {
    ldt: [u64; LDT_LEN],
    gdt: [u64; 16],
    idt: [[u64; 2]; 256],
    /// 104 bytes (its fields are not aligned to 8).
    tss: [u8; 112],
    ldt_used: usize,
    stacks: [[u8; 65536]; 3],
}

static CPU: AtomicU64 = AtomicU64::new(0);

fn cpu() -> &'static mut Cpu {
    unsafe { &mut *(CPU.load(Ordering::Relaxed) as *mut Cpu) }
}

/// The program's local descriptor table (up to its last used entry).
pub fn set_ldt(entries: &[u64]) {
    set_ldt_of(cpu(), entries);
}

fn set_ldt_of(c: &mut Cpu, entries: &[u64]) {
    let n = entries.len().min(LDT_LEN);
    if n == 0 && c.ldt_used == 0 {
        return;
    }
    c.ldt[..n].copy_from_slice(&entries[..n]);
    if c.ldt_used > n {
        c.ldt[n..c.ldt_used].fill(0);
    }
    c.ldt_used = n;
}

/// One of the three thread-local segments (GDT entries 12 to 14).
pub fn set_tls(i: usize, d: u64) {
    cpu().gdt[12 + i.min(2)] = d;
}

#[repr(C, packed)]
struct TablePtr {
    limit: u16,
    base: u64,
}

struct Saved {
    gdt: TablePtr,
    idt: TablePtr,
    lstar: u64,
    cr3: u64,
    /// CR4.PGE was on: off meanwhile, or the kernel's low pages would stay in the TLB when
    /// the program's root is active.
    global: bool,
}

impl Saved {
    /// This CPU's tables as they are.
    unsafe fn now() -> Saved {
        let mut s = Saved { gdt: TablePtr { limit: 0, base: 0 }, idt: TablePtr { limit: 0, base: 0 }, lstar: rdmsr(0xC000_0082), cr3: cr3(), global: false };
        asm!("sgdt [{}]", in(reg) &mut s.gdt, options(nostack));
        asm!("sidt [{}]", in(reg) &mut s.idt, options(nostack));
        s
    }

    unsafe fn no_global_pages(&mut self) {
        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
        self.global = cr4 & (1 << 7) != 0;
        cr4 &= !(1 << 7);
        asm!("mov cr4, {}", in(reg) cr4, options(nostack));
    }

    unsafe fn global_pages_back(&self) {
        if self.global {
            let mut cr4: u64;
            asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
            cr4 |= 1 << 7;
            asm!("mov cr4, {}", in(reg) cr4, options(nostack));
        }
    }
}

unsafe fn enter_cpu() -> Option<Saved> {
    if CPU.load(Ordering::Relaxed) == 0 {
        let p = alloc_zeroed(Layout::new::<Cpu>());
        if p.is_null() {
            return None;
        }
        CPU.store(p as u64, Ordering::Relaxed);
    }
    let mut s = Saved::now();
    s.no_global_pages();
    // The kernel's memory at HI, in the system's own tables too.
    let boot = (s.cr3 & ADDR) as *mut u64;
    *boot.add(((HI >> 39) & 511) as usize) = *boot;
    set_cr3(s.cr3);
    let numbers = numbers_on();
    KEEP.store((numbers as u64) << 63, Ordering::Relaxed);
    if numbers {
        *core::ptr::addr_of_mut!(IDS) = (1..UID as u16).rev().collect();
    }
    // AMD's `sysret` leaves the stack segment half set, which 32-bit code notices.
    ORBYT_SP_FAST = (crate::io::cpuid(0, 0).ebx == u32::from_le_bytes(*b"Genu")) as u64;
    BOOT.store(s.cr3, Ordering::Relaxed);
    ORBYT_SP_K = s.cr3;
    ORBYT_SP_U = s.cr3;
    load_tables(cpu(), &s, &orbyt_sp_isr_table, orbyt_sp_syscall as usize as u64);
    ORBYT_SP_TICK = 0;
    core::ptr::write_volatile(&raw mut ORBYT_SP_ON, 1);
    Some(s)
}

/// Fills `c` (all of it seen at HI) and makes it this CPU's: the entries of interrupts and
/// exceptions in `isr` and of system calls in `syscall`.
unsafe fn load_tables(c: &mut Cpu, s: &Saved, isr: &[u64; 52], syscall: u64) {
    let old = { s.gdt.base } as *const u64;
    let seg = |base: u64, limit: u64, kind: u64| -> (u64, u64) {
        ((limit & 0xFFFF) | (base & 0xFF_FFFF) << 16 | kind << 40 | (limit >> 16 & 0xF) << 48 | (base >> 24 & 0xFF) << 56, base >> 32)
    };
    let hi = |p: u64| p + HI;
    c.gdt = [0; 16];
    c.gdt[1] = *old.add(1);
    c.gdt[2] = *old.add(2);
    c.gdt[4] = 0x00CF_FA00_0000_FFFF; // 0x23: 32-bit user code
    c.gdt[5] = *old.add(5);
    c.gdt[6] = *old.add(6);
    c.gdt[7] = *old.add(7); // the CPU's number
    (c.gdt[8], c.gdt[9]) = seg(hi(c.tss.as_ptr() as u64), 103, 0x89);
    (c.gdt[10], c.gdt[11]) = seg(hi(c.ldt.as_ptr() as u64), (LDT_LEN * 8 - 1) as u64, 0x82);
    c.ldt.fill(0);
    c.ldt_used = 0;
    c.tss = [0; 112];
    let top = |i: usize| hi(c.stacks[i].as_ptr() as u64 + 65536);
    c.tss[4..12].copy_from_slice(&top(0).to_le_bytes()); // RSP0
    c.tss[36..44].copy_from_slice(&top(1).to_le_bytes()); // IST1
    c.tss[44..52].copy_from_slice(&top(2).to_le_bytes()); // IST2
    c.tss[102..104].copy_from_slice(&104u16.to_le_bytes());
    c.idt = [[0; 2]; 256];
    for i in 0..52 {
        let a = hi(isr[i]);
        let ist = match i {
            8 => 1u64,
            14 => 2,
            _ => 0,
        };
        // `int3` and `into` may be used by programs.
        let ty = if i == 3 || i == 4 { 0xEEu64 } else { 0x8E };
        c.idt[i] = [(a & 0xFFFF) | 0x08 << 16 | ist << 32 | ty << 40 | (a >> 16 & 0xFFFF) << 48, a >> 32];
    }
    // XMM state and user access to FS/GS bases.
    if crate::io::cpuid(0, 0).eax >= 7 && crate::io::cpuid(7, 0).ebx & 1 != 0 {
        let mut v: u64;
        asm!("mov {}, cr4", out(reg) v, options(nomem, nostack));
        v |= 1 << 16;
        asm!("mov cr4, {}", in(reg) v, options(nostack));
        FSGSBASE.store(true, Ordering::Relaxed);
    }
    let g = TablePtr { limit: 127, base: hi(c.gdt.as_ptr() as u64) };
    let i = TablePtr { limit: 4095, base: hi(c.idt.as_ptr() as u64) };
    asm!("lgdt [{}]", "ltr {:x}", "lldt {:x}", "lidt [{}]", in(reg) &g, in(reg) 0x40u32, in(reg) 0x50u32, in(reg) &i, options(nostack));
    wrmsr(0xC000_0082, hi(syscall));
}

/// The system's own tables again.
unsafe fn restore_tables(s: &Saved) {
    set_cr3(s.cr3);
    // The task register's descriptor is marked busy: free it to load it again.
    let tss = ({ s.gdt.base } + 0x18) as *mut u64;
    *tss &= !(0x2 << 40);
    asm!("lldt {:x}", in(reg) 0u32, options(nostack));
    asm!("lgdt [{}]", "ltr {:x}", "lidt [{}]", in(reg) &s.gdt, in(reg) 0x18u32, in(reg) &s.idt, options(nostack));
    asm!("mov ds, {0:x}", "mov es, {0:x}", "mov fs, {0:x}", "mov gs, {0:x}", in(reg) 0x10u32, options(nostack));
    wrmsr(0xC000_0100, 0);
    wrmsr(0xC000_0101, 0);
    wrmsr(0xC000_0082, s.lstar);
}

unsafe fn leave_cpu(s: Saved) {
    core::ptr::write_volatile(&raw mut ORBYT_SP_ON, 0);
    ORBYT_SP_TICK = 0;
    restore_tables(&s);
    let boot = (s.cr3 & ADDR) as *mut u64;
    *boot.add(((HI >> 39) & 511) as usize) = 0;
    set_cr3(s.cr3);
    numbers_off();
    KEEP.store(0, Ordering::Relaxed);
    BOOT.store(0, Ordering::Relaxed);
    s.global_pages_back();
}

/// Handler of the kernel's own accesses to program memory that is not there (yet) or is
/// write protected: (user address, is it a write). False: nothing to be done.
static KFAULT: AtomicU64 = AtomicU64::new(0);
/// The CPU that does the kernel's part of the program.
static PROGRAM_CPU: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Page fault in kernel code while a program runs. True: try again.
pub(crate) fn kernel_fault(addr: u64, error: u64) -> bool {
    if !active() || crate::smp::cpu_index() != PROGRAM_CPU.load(Ordering::Relaxed) {
        return false;
    }
    let (Some(u), h) = (user_of(addr), KFAULT.load(Ordering::Relaxed)) else { return false };
    if h == 0 {
        return false;
    }
    let f: fn(u64, bool) -> bool = unsafe { core::mem::transmute(h as usize) };
    if f(u, error & 2 != 0) {
        return true;
    }
    usermode::kill_program(usermode::KILLED_FAULT, alloc::format!("sin memoria (o acceso no válido) en {:#x}", u));
}

/// The preparation of a program and its outcome (none: it was ended before it finished).
struct Setup<'a> {
    f: &'a mut dyn FnMut() -> Result<(u64, u64), String>,
    done: Option<Result<(u64, u64), String>>,
}

extern "sysv64" fn call_setup(s: *mut Setup) -> i64 {
    let s = unsafe { &mut *s };
    s.done = Some((s.f)());
    0
}

/// Runs a program made of private spaces. `setup` makes the first space, activates it,
/// fills it and returns the entry point and stack pointer; `teardown` must drop every space.
/// `kfault`: see [`KFAULT`]. System calls and exceptions go to the foreign ABI handler.
pub fn run(
    budget_ms: u64,
    kfault: fn(u64, bool) -> bool,
    setup: &mut dyn FnMut() -> Result<(u64, u64), String>,
    teardown: &mut dyn FnMut(),
) -> Result<Outcome, String> {
    usermode::run_spaces(budget_ms, &mut || unsafe {
        let Some(saved) = enter_cpu() else { return Err(String::from("sin memoria para el programa")) };
        KFAULT.store(kfault as usize as u64, Ordering::Relaxed);
        PROGRAM_CPU.store(crate::smp::cpu_index(), Ordering::Relaxed);
        crew::start();
        // Loading it already touches its memory, which may run out.
        let mut s = Setup { f: setup, done: None };
        let code = orbyt_sp_try(call_setup, &mut s);
        let r = match s.done {
            Some(Ok((entry, rsp))) => Ok(orbyt_sp_enter(entry, rsp)),
            Some(Err(e)) => Err(e),
            None => Ok(code),
        };
        crew::end();
        teardown();
        leave_cpu(saved);
        frames_reset();
        r
    })
}
