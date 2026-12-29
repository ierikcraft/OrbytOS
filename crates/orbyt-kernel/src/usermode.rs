//! User mode (ring 3): isolated programs that talk to the kernel only through system calls.
//!
//! A program gets its own memory in an otherwise unused 512 GiB slot of the address space,
//! mapped with the user bit; everything else (the kernel, its heap, device memory) stays
//! supervisor-only, so a program cannot read or damage the kernel. A fault in a program
//! (bad pointer, privileged instruction, ...) ends that program, not the system, and a
//! watchdog stops programs that run past their time budget.
//!
//! System calls use the `syscall` instruction: number in RAX, arguments in RDI, RSI, RDX;
//! result in RAX. RCX and R11 are clobbered (by the CPU), every other register is kept.
//!
//! | RAX | call                 | arguments                  | result                 |
//! |-----|----------------------|----------------------------|------------------------|
//! | 0   | exit                 | code                       | (does not return)      |
//! | 1   | write                | fd (1 = salida), ptr, len  | bytes written          |
//! | 2   | uptime_ms            |                            | milliseconds since boot|
//! | 3   | getpid               |                            | process id             |
//! | 4   | random               | ptr, len                   | bytes filled           |
//! | 5   | sleep_ms             | ms                         | 0                      |
//! | 6   | time                 |                            | Unix time (seconds)    |
//!
//! Errors are negative: -14 bad address (EFAULT), -22 invalid argument, -38 no such call.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::{gdt, paging, timer};

const SYSCALL_STACK_BYTES: usize = 65536;

#[repr(C, align(16))]
struct SyscallStack([u8; SYSCALL_STACK_BYTES]);
static mut SYSCALL_STACK: SyscallStack = SyscallStack([0; SYSCALL_STACK_BYTES]);

// Used by the assembly below.
#[no_mangle]
static mut ORBYT_USER_RSP: u64 = 0;
#[no_mangle]
static mut ORBYT_SYSCALL_STACK_TOP: u64 = 0;
#[no_mangle]
static mut ORBYT_KERNEL_RSP: u64 = 0;

global_asm!(
    r#"
.global orbyt_syscall_entry
orbyt_syscall_entry:
    mov [rip + ORBYT_USER_RSP], rsp
    mov rsp, [rip + ORBYT_SYSCALL_STACK_TOP]
    push rcx
    push r11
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
    cmp dword ptr [rip + ORBYT_XSAVE], 0
    je 2f
    mov rcx, rax
    xor edx, edx
    mov eax, 7
    xrstor [rsp]
    mov rax, rcx
    jmp 3f
2:
    fxrstor [rsp]
3:
    mov rsp, rbp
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
    mov rsp, [rip + ORBYT_USER_RSP]
    sysretq

// orbyt_enter_user(entry: rdi, user_rsp: rsi) -> exit code (rax), via orbyt_user_return
.global orbyt_enter_user
orbyt_enter_user:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov [rip + ORBYT_KERNEL_RSP], rsp
    push {user_ds}
    push rsi
    push 0x202
    push {user_cs}
    push rdi
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor edi, edi
    xor ebp, ebp
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq

// orbyt_user_return(code: rdi): abandons the current (syscall or interrupt) stack and
// returns from orbyt_enter_user with `code`.
.global orbyt_user_return
orbyt_user_return:
    mov rsp, [rip + ORBYT_KERNEL_RSP]
    mov rax, rdi
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
"#,
    user_ds = const gdt::USER_DS as u64,
    user_cs = const gdt::USER_CS as u64,
);

extern "sysv64" {
    fn orbyt_syscall_entry();
    fn orbyt_enter_user(entry: u64, user_rsp: u64) -> i64;
    fn orbyt_user_return(code: i64) -> !;
}

static READY: AtomicBool = AtomicBool::new(false);
/// The running program uses a foreign system call ABI, served by an external module
/// registered with [`set_foreign_abi`] (the kernel itself knows nothing about it).
static FOREIGN_MODE: AtomicBool = AtomicBool::new(false);
/// Handler of the foreign ABI (a `ForeignAbi` function pointer), 0 = none.
static FOREIGN_ABI: AtomicU64 = AtomicU64::new(0);

/// System call handler of an external module: number and the saved user registers, which
/// it may rewrite (the program resumes with them). Returns the value for RAX.
pub type ForeignAbi = fn(u64, &mut SysFrame) -> i64;

/// Registers (or with `None`, removes) the handler of foreign-ABI programs.
pub fn set_foreign_abi(h: Option<ForeignAbi>) {
    FOREIGN_ABI.store(h.map(|f| f as usize as u64).unwrap_or(0), Ordering::Release);
}

/// Whether an external module has registered a foreign ABI handler.
pub fn foreign_abi_registered() -> bool {
    FOREIGN_ABI.load(Ordering::Acquire) != 0
}
static RUNNING: AtomicBool = AtomicBool::new(false);
static NEXT_PID: AtomicU32 = AtomicU32::new(1000);
static PID: AtomicU32 = AtomicU32::new(0);
static DEADLINE_MS: AtomicU64 = AtomicU64::new(0);

/// State of the running program, touched only by the kernel side.
struct Current {
    base: u64,
    size: u64,
    output: String,
    fault: Option<String>,
    /// Memory added after start with [`map_more`]: user address → (length, kernel block).
    more: BTreeMap<u64, (u64, u64)>,
    /// Demand-zero ranges ([`map_lazy`]): start → end. Pages get memory when first touched.
    lazy: BTreeMap<u64, u64>,
    /// Memory the caller owns mapped with [`map_alias`]: user address → (length, kernel address).
    alias: BTreeMap<u64, (u64, u64)>,
}

static mut CURRENT: Current = Current { base: 0, size: 0, output: String::new(), fault: None, more: BTreeMap::new(), lazy: BTreeMap::new(), alias: BTreeMap::new() };

fn in_lazy(cur: &Current, addr: u64) -> bool {
    matches!(cur.lazy.range(..=addr).next_back(), Some((_, &e)) if e > addr)
}

fn in_alias(cur: &Current, addr: u64) -> bool {
    matches!(cur.alias.range(..=addr).next_back(), Some((&a, &(l, _))) if a + l > addr)
}

fn in_more(cur: &Current, addr: u64) -> bool {
    matches!(cur.more.range(..=addr).next_back(), Some((&a, &(l, _))) if a + l > addr)
}

/// Marks `addr..addr + len` (page aligned, inside the slot, outside the region) as
/// demand-zero memory, as Linux gives anonymous mappings: each page gets zeroed memory the
/// first time the program (or a system call) touches it. Pages already there stay.
pub fn map_lazy(addr: u64, len: u64) -> bool {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let Some(end) = addr.checked_add(len) else { return false };
    if cur.size == 0 || addr & 0xFFF != 0 || len & 0xFFF != 0 || addr < cur.base + cur.size || end > cur.base + SLOT_BYTES {
        return false;
    }
    lazy_cut(cur, addr, end);
    cur.lazy.insert(addr, end);
    true
}

/// Ends demand-zero memory in `addr..addr + len` and gives back its pages.
pub fn unmap_lazy(addr: u64, len: u64) {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let end = addr.saturating_add(len);
    lazy_cut(cur, addr, end);
    unmap_more(addr, len);
}

fn lazy_cut(cur: &mut Current, a: u64, e: u64) {
    let hit: Vec<(u64, u64)> = cur
        .lazy
        .range(..e)
        .filter(|(_, &end)| end > a)
        .map(|(&s, &end)| (s, end))
        .collect();
    for (s, end) in hit {
        cur.lazy.remove(&s);
        if s < a {
            cur.lazy.insert(s, a);
        }
        if end > e {
            cur.lazy.insert(e, end);
        }
    }
}

/// Page fault at `addr` in a running program: gives the page memory if it is demand-zero
/// memory that has none yet. Returns false for a real fault.
pub fn demand_page(addr: u64) -> bool {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let page = addr & !0xFFF;
    if cur.size == 0 || !in_lazy(cur, page) || in_more(cur, page) || in_alias(cur, page) {
        return false;
    }
    let ok = map_more(page, 4096);
    if !ok {
        LAZY_OOM.store(true, Ordering::Relaxed);
    }
    ok
}

/// Set when demand-zero memory could not get a page because memory ran out, so the fault
/// says so instead of "access not allowed".
static LAZY_OOM: AtomicBool = AtomicBool::new(false);

/// Memory [`map_more`] always leaves free for the rest of the system.
const RESERVE_BYTES: u64 = 384 << 20;

/// Size of a program's address-space slot: its region plus everything [`map_more`] can add.
pub const SLOT_BYTES: u64 = 1 << 39;

/// Adds zeroed, writable, executable memory at `addr..addr + len` (page aligned, inside the
/// program's slot and outside its region). Parts already added stay as they are, so
/// callers can ask for a range again. Returns false if memory runs out.
pub fn map_more(addr: u64, len: u64) -> bool {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let end = match addr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    if cur.size == 0 || addr & 0xFFF != 0 || len & 0xFFF != 0 || addr < cur.base + cur.size || end > cur.base + SLOT_BYTES {
        return false;
    }
    // The gaps between pieces already there.
    let mut gaps: Vec<(u64, u64)> = Vec::new();
    let mut at = addr;
    if let Some((&a, &(l, _))) = cur.more.range(..addr).next_back() {
        at = at.max(a + l);
    }
    for (&a, &(l, _)) in cur.more.range(addr..end) {
        if a > at {
            gaps.push((at, a - at));
        }
        at = at.max(a + l);
    }
    if at < end {
        gaps.push((at, end - at));
    }
    for (a, l) in gaps {
        // The rest of OrbytOS keeps some memory: the program gets an error, not the system.
        if (crate::memory::free_bytes() as u64) < l + RESERVE_BYTES {
            return false;
        }
        let Ok(layout) = Layout::from_size_align(l as usize, 4096) else { return false };
        let mem = unsafe { alloc_zeroed(layout) };
        if mem.is_null() {
            return false;
        }
        if !paging::map_user_more(a, mem as u64, l) {
            unsafe { dealloc(mem, layout) };
            return false;
        }
        cur.more.insert(a, (l, mem as u64));
    }
    true
}

/// Gives back the pieces added with [`map_more`] that lie wholly inside `addr..addr + len`;
/// pieces that only overlap it are zeroed there instead.
pub fn unmap_more(addr: u64, len: u64) {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let end = addr.saturating_add(len);
    let mut hit: Vec<(u64, u64, u64)> = Vec::new();
    if let Some((&a, &(l, m))) = cur.more.range(..addr).next_back() {
        if a + l > addr {
            hit.push((a, l, m));
        }
    }
    for (&a, &(l, m)) in cur.more.range(addr..end) {
        hit.push((a, l, m));
    }
    for (a, l, m) in hit {
        if a >= addr && a + l <= end {
            paging::unmap_user_more(a, l);
            cur.more.remove(&a);
            unsafe { dealloc(m as *mut u8, Layout::from_size_align_unchecked(l as usize, 4096)) };
        } else {
            let s = a.max(addr);
            let e = (a + l).min(end);
            unsafe { core::ptr::write_bytes((m + (s - a)) as *mut u8, 0, (e - s) as usize) };
        }
    }
}

/// Maps memory the caller owns (`kaddr`, page aligned, kernel address) at user `addr..addr + len`
/// (inside the slot, outside the region). Several user ranges may show the same memory:
/// that is how shared mappings stay coherent. The caller frees `kaddr` after [`unmap_alias`].
pub fn map_alias(addr: u64, kaddr: u64, len: u64) -> bool {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let Some(end) = addr.checked_add(len) else { return false };
    if cur.size == 0 || addr & 0xFFF != 0 || kaddr & 0xFFF != 0 || len == 0 || len & 0xFFF != 0 {
        return false;
    }
    if addr < cur.base + cur.size || end > cur.base + SLOT_BYTES {
        return false;
    }
    unmap_more(addr, len);
    lazy_cut(cur, addr, end);
    if !paging::map_user_more(addr, kaddr, len) {
        return false;
    }
    cur.alias.insert(addr, (len, kaddr));
    true
}

/// Removes alias mappings inside `addr..addr + len` (pieces outside it stay).
pub fn unmap_alias(addr: u64, len: u64) {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    let end = addr.saturating_add(len);
    let hit: Vec<(u64, u64, u64)> = cur
        .alias
        .range(..end)
        .filter(|(&a, &(l, _))| a + l > addr)
        .map(|(&a, &(l, k))| (a, l, k))
        .collect();
    for (a, l, k) in hit {
        cur.alias.remove(&a);
        let s = a.max(addr);
        let e = (a + l).min(end);
        paging::unmap_user_more(s, e - s);
        if a < s {
            cur.alias.insert(a, (s - a, k));
        }
        if a + l > e {
            cur.alias.insert(e, (a + l - e, k + (e - a)));
        }
    }
}

/// Memory added with [`map_more`], in bytes.
pub fn more_bytes() -> u64 {
    let cur = unsafe { &*core::ptr::addr_of!(CURRENT) };
    cur.more.values().map(|&(l, _)| l).sum()
}

fn free_more() {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    cur.lazy.clear();
    cur.alias.clear();
    for (_, (l, m)) in core::mem::take(&mut cur.more) {
        unsafe { dealloc(m as *mut u8, Layout::from_size_align_unchecked(l as usize, 4096)) };
    }
}

/// Codes reported for a program the kernel stopped.
pub const KILLED_TIMEOUT: i64 = -1000;
pub const KILLED_FAULT: i64 = -1001;

unsafe fn wrmsr(msr: u32, v: u64) {
    asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nomem, nostack));
}

unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack));
    ((hi as u64) << 32) | lo as u64
}

/// Enables `syscall`/`sysret` and SMEP. Needs `paging::init` first.
pub fn init() {
    if !paging::is_ready() {
        crate::serial_println!("[USER] sin paginación propia: modo usuario desactivado");
        return;
    }
    unsafe {
        ORBYT_SYSCALL_STACK_TOP = (&raw const SYSCALL_STACK.0 as u64) + SYSCALL_STACK_BYTES as u64;
    }
    prepare_cpu();
    let smep = paging::enable_smep();
    READY.store(true, Ordering::Release);
    crate::serial_println!("[OK] Modo usuario (ring 3, syscall/sysret{})", if smep { ", SMEP" } else { "" });
}

/// Moves the calling thread to the core user programs run on and readies that core:
/// `syscall`/`sysret` and SMEP are per-CPU settings.
fn enter_user_cpu() {
    let cpu = crate::thread::pin_current_for_user();
    prepare_cpu();
    let _ = paging::enable_smep();
    if cpu != 0 && !USER_CPU_SAID.swap(true, Ordering::Relaxed) {
        crate::serial_println!("[USER] los programas corren en el núcleo {} (el escritorio sigue en el 0)", cpu);
    }
}

static USER_CPU_SAID: AtomicBool = AtomicBool::new(false);

/// Sets this CPU's `syscall` MSRs.
pub(crate) fn prepare_cpu() {
    unsafe {
        // EFER.SCE
        wrmsr(0xC000_0080, rdmsr(0xC000_0080) | 1);
        // STAR: kernel CS/SS base in 47:32, user base in 63:48
        wrmsr(0xC000_0081, ((gdt::SYSRET_BASE as u64) << 48) | (0x08u64 << 32));
        // LSTAR: entry point
        wrmsr(0xC000_0082, orbyt_syscall_entry as usize as u64);
        // SFMASK: clear IF, TF, DF and AC on entry
        wrmsr(0xC000_0084, 0x200 | 0x100 | 0x400 | 0x40000);
    }
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Whether a user program is running right now.
pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

pub fn user_range_ok(ptr: u64, len: u64) -> bool {
    let cur = unsafe { &*core::ptr::addr_of!(CURRENT) };
    let Some(end) = ptr.checked_add(len) else { return false };
    if ptr >= cur.base && end <= cur.base + cur.size {
        return true;
    }
    // Memory added later: the range must be covered piece after piece (demand-zero pages
    // get their memory here, as when the program touches them).
    let mut at = ptr;
    if at < cur.base + cur.size {
        if at < cur.base {
            return false;
        }
        at = cur.base + cur.size;
    }
    while at < end {
        let cur = unsafe { &*core::ptr::addr_of!(CURRENT) };
        if let Some((&a, &(l, _))) = cur.alias.range(..=at).next_back() {
            if a + l > at {
                at = a + l;
                continue;
            }
        }
        match cur.more.range(..=at).next_back() {
            Some((&a, &(l, _))) if a + l > at => at = a + l,
            _ => {
                if !demand_page(at) {
                    return false;
                }
            }
        }
    }
    true
}

/// User registers saved by `orbyt_syscall_entry`, lowest address first. `rcx` holds the
/// user RIP and `r11` the user RFLAGS (`syscall`/`sysret`); the user RSP is kept apart
/// ([`user_rsp`]). Whatever is here when the handler returns is what the program resumes with.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SysFrame {
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub r11: u64,
    pub rcx: u64,
}

/// User stack pointer of the program inside the current system call.
pub fn user_rsp() -> u64 {
    unsafe { ORBYT_USER_RSP }
}

/// Changes the user stack pointer the current system call returns to.
pub fn set_user_rsp(v: u64) {
    unsafe { ORBYT_USER_RSP = v }
}

/// The saved FPU/SSE/AVX state (XSAVE image, or FXSAVE's in its first 512 bytes) of the current system call, restored
/// when it returns. Only valid for the `frame` passed to a [`ForeignAbi`] handler.
pub fn fx_area(frame: &mut SysFrame) -> &mut [u8; crate::io::FX_BYTES] {
    let p = ((frame as *mut SysFrame as u64 - crate::io::FX_BYTES as u64) & !63) as *mut [u8; crate::io::FX_BYTES];
    unsafe { &mut *p }
}

/// The user memory of the running program: (base, size).
pub fn user_region() -> (u64, u64) {
    let cur = unsafe { &*core::ptr::addr_of!(CURRENT) };
    (cur.base, cur.size)
}

/// Appends program output (stdout/stderr).
pub fn push_output(bytes: &[u8]) {
    let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
    if cur.output.len() < 512 * 1024 {
        cur.output.push_str(&String::from_utf8_lossy(bytes));
    }
}

/// Ends the running program with `code` (from inside a system call).
pub fn exit_program(code: i64) -> ! {
    unsafe { orbyt_user_return(code) }
}

/// Ends the running program with a message shown to the user.
pub fn kill_program(code: i64, why: String) -> ! {
    unsafe {
        (*core::ptr::addr_of_mut!(CURRENT)).fault = Some(why);
        orbyt_user_return(code)
    }
}

/// Sleeps inside a system call with the timer running, within the time budget.
pub fn sleep_ms(ms: u64) {
    let until = (timer::uptime_ms().saturating_add(ms)).min(DEADLINE_MS.load(Ordering::Relaxed));
    if crate::thread::current_id() != 0 {
        // A program running on a kernel thread lets the others (the desktop) use the CPU.
        // System calls run with interrupts off: turn them on first, or sleep_ms only spins
        // (it thinks a SpinLock is held), and on the CPU that counts the time the clock
        // stops and everything waits forever.
        let now = timer::uptime_ms();
        let c = crate::smp::cpu_index();
        if c != 0 && crate::smp::cpus_online() > 3 {
            // The core is the program's alone: it halts until the very moment.
            let end = until.saturating_mul(1_000_000);
            loop {
                let t = timer::now_ns();
                if t >= end || timer::uptime_ms() >= DEADLINE_MS.load(Ordering::Relaxed) {
                    break;
                }
                crate::smp::nap(c, (end - t).min(50_000_000));
                unsafe { asm!("cli") };
            }
        } else if until > now {
            unsafe { asm!("sti") };
            crate::thread::sleep_ms(until - now);
        }
    } else {
        unsafe { asm!("sti") };
        while timer::uptime_ms() < until {
            unsafe { asm!("hlt") };
        }
    }
    unsafe { asm!("cli") };
    if timer::uptime_ms() >= DEADLINE_MS.load(Ordering::Relaxed) {
        unsafe { orbyt_user_return(KILLED_TIMEOUT) };
    }
}

/// The program has no thread to run here: waits up to `ms`, or until one that runs on
/// another core needs this one.
pub fn wait_ms(ms: u64) {
    use crate::space::crew;
    if crew::count() == 0 {
        return sleep_ms(ms);
    }
    let end = timer::uptime_ms().saturating_add(ms).min(DEADLINE_MS.load(Ordering::Relaxed)).saturating_mul(1_000_000);
    let c = crate::smp::cpu_index();
    // The answer often comes at once.
    if (0..crew::count()).any(|i| crew::busy_for(i).is_some()) && crew::look(1_000_000) {
        return;
    }
    loop {
        let t = timer::now_ns();
        if t >= end || crew::pending() {
            break;
        }
        // Interrupts are off: a call for this core that comes now ends the nap.
        crate::smp::nap(c, (end - t).min(50_000_000));
        unsafe { asm!("cli") };
    }
    if timer::uptime_ms() >= DEADLINE_MS.load(Ordering::Relaxed) {
        unsafe { orbyt_user_return(KILLED_TIMEOUT) };
    }
}

/// Like [`wait_ms`], for who waits for the network while data is coming: `true` as soon as
/// there is a frame. With cards that cannot tell, half a millisecond is the wait.
pub fn wait_frame(ms: u64) -> bool {
    use crate::{net::e1000::frame_waiting, space::crew};
    let c = crate::smp::cpu_index();
    let mine = crew::count() > 0 || (crate::thread::current_id() != 0 && c != 0 && crate::smp::cpus_online() > 3);
    if !mine {
        wait_ms(ms);
        return false;
    }
    let start = timer::now_ns();
    let end = start + ms.min(5) * 1_000_000;
    loop {
        let t = timer::now_ns();
        match frame_waiting() {
            Some(true) => return true,
            None if t - start >= 500_000 => return true,
            _ => {}
        }
        if t >= end || (crew::count() > 0 && crew::pending()) {
            return false;
        }
        crate::smp::nap(c, (end - t).min(100_000));
        unsafe { asm!("cli") };
    }
}

/// Current process id.
pub fn pid() -> u32 {
    PID.load(Ordering::Relaxed)
}

#[no_mangle]
extern "sysv64" fn orbyt_syscall_dispatch(nr: u64, f: *mut SysFrame) -> i64 {
    let f = unsafe { &mut *f };
    if FOREIGN_MODE.load(Ordering::Relaxed) {
        let h = FOREIGN_ABI.load(Ordering::Acquire);
        if h == 0 {
            kill_program(KILLED_FAULT, String::from("el módulo de su ABI se desactivó"));
        }
        let h: ForeignAbi = unsafe { core::mem::transmute(h as usize) };
        return h(nr, f);
    }
    let (a1, a2, a3) = (f.rdi, f.rsi, f.rdx);
    const EFAULT: i64 = -14;
    const EINVAL: i64 = -22;
    const ENOSYS: i64 = -38;
    match nr {
        0 => unsafe { orbyt_user_return(a1 as i64) },
        1 => {
            if a1 != 1 && a1 != 2 {
                return EINVAL;
            }
            let len = a3.min(64 * 1024);
            if !user_range_ok(a2, len) {
                return EFAULT;
            }
            let bytes = unsafe { core::slice::from_raw_parts(a2 as *const u8, len as usize) };
            let cur = unsafe { &mut *core::ptr::addr_of_mut!(CURRENT) };
            if cur.output.len() < 256 * 1024 {
                cur.output.push_str(&String::from_utf8_lossy(bytes));
            }
            len as i64
        }
        2 => timer::uptime_ms() as i64,
        3 => PID.load(Ordering::Relaxed) as i64,
        4 => {
            let len = a2.min(64 * 1024);
            if !user_range_ok(a1, len) {
                return EFAULT;
            }
            let buf = unsafe { core::slice::from_raw_parts_mut(a1 as *mut u8, len as usize) };
            crate::random::fill(buf);
            len as i64
        }
        5 => {
            sleep_ms(a1);
            0
        }
        6 => crate::net::cookies::now(),
        _ => ENOSYS,
    }
}

/// Asks the running program to stop: it ends at its next timer tick or wait, as if its
/// time had run out.
pub fn stop_program() {
    if RUNNING.load(Ordering::Relaxed) {
        DEADLINE_MS.store(0, Ordering::Relaxed);
    }
}

/// Called from the timer interrupt when it interrupted user code: stops a program that
/// ran out of time. `user_mode` is whether the interrupted code was ring 3.
/// Profiling: when on, every timer tick of every CPU records where that CPU was
/// (bit 63 = CPU 1, bit 62 = in user mode) for a profiler to read with [`take_samples`].
pub static SAMPLING: AtomicBool = AtomicBool::new(false);
static SAMPLE_BUF: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];
static SAMPLE_N: AtomicUsize = AtomicUsize::new(0);

/// Records one tick's instruction pointer (called by the timer interrupts).
pub fn sample(rip: u64, user: bool, cpu: usize) {
    if !SAMPLING.load(Ordering::Relaxed) {
        return;
    }
    let i = SAMPLE_N.fetch_add(1, Ordering::Relaxed);
    if i < SAMPLE_BUF.len() {
        let tag = if cpu != 0 { 1 << 63 } else { 0 } | if user { 1 << 62 } else { 0 };
        SAMPLE_BUF[i].store((rip & ((1 << 62) - 1)) | tag, Ordering::Relaxed);
    }
}

/// The samples recorded since the last call.
pub fn take_samples() -> alloc::vec::Vec<u64> {
    let n = SAMPLE_N.load(Ordering::Relaxed).min(SAMPLE_BUF.len());
    let v = (0..n).map(|i| SAMPLE_BUF[i].load(Ordering::Relaxed)).collect();
    SAMPLE_N.store(0, Ordering::Relaxed);
    v
}

static USER_TICK: AtomicU64 = AtomicU64::new(0);

/// `f` runs (inside the interrupt) at each timer tick that finds a program of the foreign
/// ABI in its own code. It must not allocate or block.
pub fn set_user_tick(f: fn()) {
    USER_TICK.store(f as usize as u64, Ordering::Release);
}

pub fn on_timer(user_mode: bool) {
    if user_mode {
        crate::space::tick();
    }
    if user_mode && FOREIGN_MODE.load(Ordering::Relaxed) {
        let h = USER_TICK.load(Ordering::Acquire);
        if h != 0 {
            let f: fn() = unsafe { core::mem::transmute(h as usize) };
            f();
        }
    }
    if user_mode && RUNNING.load(Ordering::Relaxed) && timer::uptime_ms() >= DEADLINE_MS.load(Ordering::Relaxed) {
        unsafe { orbyt_user_return(KILLED_TIMEOUT) };
    }
}

/// Called for a CPU exception raised by user code: ends the program instead of the system.
pub fn on_user_fault(vector: u64, rip: u64, addr: u64) -> ! {
    let what = match vector {
        0 => "división entre cero",
        6 => "instrucción inválida",
        13 => "instrucción privilegiada o acceso no permitido",
        14 => "acceso a memoria no permitida",
        _ => "excepción de la CPU",
    };
    let oom = LAZY_OOM.swap(false, Ordering::Relaxed);
    let msg = if vector == 14 && oom {
        alloc::format!(
            "sin memoria: no quedan páginas para {:#x} (libres {} MiB, el sistema guarda {} MiB) en {:#x}",
            addr,
            crate::memory::free_bytes() >> 20,
            RESERVE_BYTES >> 20,
            rip
        )
    } else if vector == 14 {
        alloc::format!("{} (#{}) en {:#x}, dirección {:#x}", what, vector, rip, addr)
    } else {
        alloc::format!("{} (#{}) en {:#x}", what, vector, rip)
    };
    crate::serial_println!("[USER] programa terminado: {}", msg);
    unsafe {
        (*core::ptr::addr_of_mut!(CURRENT)).fault = Some(msg);
        orbyt_user_return(KILLED_FAULT)
    }
}

#[repr(C, align(16))]
struct FxArea([u8; 512]);

/// Result of running a user program.
pub struct Outcome {
    pub pid: u32,
    pub code: i64,
    pub output: String,
    /// Why the kernel stopped the program, if it did.
    pub fault: Option<String>,
    pub ms: u64,
}

/// A loadable program: memory image (copied to the start of the user region) and entry offset.
pub struct Image {
    pub segments: Vec<(u64, Vec<u8>, u64)>, // (offset, bytes, memory size)
    pub entry: u64,
    pub exec_end: u64,
}

/// Where programs are linked: the base of the user region is chosen at run time, so images
/// are position independent (flat binaries) or linked at this address (ELF).
pub const ELF_BASE: u64 = 0x80_0000_0000;
const STACK_BYTES: u64 = 256 * 1024;
const MAX_IMAGE: u64 = 64 * 1024 * 1024;

impl Image {
    /// A flat binary: code and data from offset 0, entry at 0.
    pub fn flat(code: &[u8]) -> Image {
        let len = code.len() as u64;
        Image { segments: alloc::vec![(0, code.to_vec(), len)], entry: 0, exec_end: (len + 4095) & !4095 }
    }

    /// A static x86-64 ELF executable linked at `ELF_BASE`.
    pub fn elf(b: &[u8]) -> Result<Image, &'static str> {
        let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
        let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
        let u64_at = |o: usize| b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
        if b.len() < 64 || &b[..4] != b"\x7fELF" || b[4] != 2 || b[5] != 1 {
            return Err("no es un ejecutable ELF de 64 bits");
        }
        if u16_at(18) != Some(0x3E) {
            return Err("el ELF no es para x86-64");
        }
        if !matches!(u16_at(16), Some(2) | Some(3)) {
            return Err("el ELF no es ejecutable");
        }
        let entry = u64_at(24).ok_or("ELF truncado")?;
        let phoff = u64_at(32).ok_or("ELF truncado")? as usize;
        let phentsize = u16_at(54).ok_or("ELF truncado")? as usize;
        let phnum = u16_at(56).ok_or("ELF truncado")? as usize;
        let mut segments = Vec::new();
        let mut exec_end = 0u64;
        let pie = u16_at(16) == Some(3);
        let base = if pie { 0 } else { ELF_BASE };
        for i in 0..phnum {
            let o = phoff + i * phentsize;
            if u32_at(o) != Some(1) {
                continue; // only PT_LOAD
            }
            let flags = u32_at(o + 4).ok_or("ELF truncado")?;
            let off = u64_at(o + 8).ok_or("ELF truncado")? as usize;
            let vaddr = u64_at(o + 16).ok_or("ELF truncado")?;
            let filesz = u64_at(o + 32).ok_or("ELF truncado")? as usize;
            let memsz = u64_at(o + 40).ok_or("ELF truncado")?;
            if vaddr < base || vaddr - base + memsz > MAX_IMAGE || memsz < filesz as u64 {
                return Err("segmento del ELF fuera de la zona de usuario (enlaza en 0x8000000000)");
            }
            let data = b.get(off..off + filesz).ok_or("ELF truncado")?.to_vec();
            let rel = vaddr - base;
            if flags & 1 != 0 {
                exec_end = exec_end.max((rel + memsz + 4095) & !4095);
            }
            segments.push((rel, data, memsz));
        }
        if segments.is_empty() {
            return Err("el ELF no tiene segmentos cargables");
        }
        if entry < base || entry - base >= MAX_IMAGE {
            return Err("punto de entrada fuera de la zona de usuario");
        }
        Ok(Image { segments, entry: entry - base, exec_end })
    }
}

/// Loads and runs a program in ring 3 until it exits, faults or exceeds `budget_ms`.
pub fn run(image: &Image, budget_ms: u64) -> Result<Outcome, &'static str> {
    if !is_ready() {
        return Err("el modo usuario no está disponible");
    }
    if RUNNING.swap(true, Ordering::AcqRel) {
        return Err("ya hay un programa de usuario en marcha");
    }
    let result = run_inner(image, budget_ms);
    RUNNING.store(false, Ordering::Release);
    crate::thread::release_user_cpu();
    result
}

fn run_inner(image: &Image, budget_ms: u64) -> Result<Outcome, &'static str> {
    enter_user_cpu();
    let img_end = image.segments.iter().map(|(o, _, m)| o + m).max().unwrap_or(0);
    let img_size = (img_end + 4095) & !4095;
    if img_size > MAX_IMAGE {
        return Err("programa demasiado grande");
    }
    let size = img_size + STACK_BYTES;
    let layout = Layout::from_size_align(size as usize, 4096).map_err(|_| "tamaño no válido")?;
    let mem = unsafe { alloc_zeroed(layout) };
    if mem.is_null() {
        return Err("sin memoria para el programa");
    }
    for (off, data, _) in &image.segments {
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), mem.add(*off as usize), data.len()) };
    }
    let Some(base) = paging::free_user_slot() else {
        unsafe { dealloc(mem, layout) };
        return Err("no hay espacio de direcciones libre");
    };
    if !paging::map_user(base, mem as u64, size, image.exec_end.min(img_size)) {
        unsafe { dealloc(mem, layout) };
        return Err("no se pudo mapear la memoria del programa");
    }

    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    PID.store(pid, Ordering::Relaxed);
    unsafe {
        let cur = &mut *core::ptr::addr_of_mut!(CURRENT);
        cur.base = base;
        cur.size = size;
        cur.output = String::new();
        cur.fault = None;
    }
    let start = timer::uptime_ms();
    DEADLINE_MS.store(start + budget_ms, Ordering::Relaxed);
    crate::serial_println!("[USER] pid {} en {:#x} ({} KiB)", pid, base, size / 1024);

    let ints = crate::io::interrupts_enabled();
    // The program may change the FPU/SSE control state; keep the kernel's.
    let mut fx = FxArea([0; 512]);
    unsafe { asm!("fxsave [{}]", in(reg) fx.0.as_mut_ptr(), options(nostack)) };
    let code = unsafe { orbyt_enter_user(base + image.entry, base + size - 16) };
    unsafe { asm!("fxrstor [{}]", in(reg) fx.0.as_ptr(), options(nostack)) };
    // Back in the kernel (from exit, a fault or the watchdog), possibly with interrupts off.
    if ints {
        unsafe { asm!("sti") };
    }

    paging::unmap_user(base);
    free_more();
    unsafe { dealloc(mem, layout) };
    let (output, mut fault) = unsafe {
        let cur = &mut *core::ptr::addr_of_mut!(CURRENT);
        cur.size = 0;
        (core::mem::take(&mut cur.output), cur.fault.take())
    };
    if code == KILLED_TIMEOUT && fault.is_none() {
        fault = Some(alloc::format!("superó su tiempo máximo ({} ms)", budget_ms));
    }
    let ms = timer::uptime_ms() - start;
    crate::serial_println!("[USER] pid {} terminó con código {} en {} ms", pid, code, ms);
    Ok(Outcome { pid, code, output, fault, ms })
}

/// Runs a program whose memory the caller lays out itself (used by external loaders).
/// With `foreign` the program's system calls go to the registered [`ForeignAbi`] handler.
/// `setup(base, mem, size)` fills the zeroed memory (`mem` is the kernel's view of the
/// user addresses `base..base + size`) and returns the entry point and initial stack
/// pointer as user addresses. The whole region is mapped executable.
pub fn run_prepared(
    size: u64,
    budget_ms: u64,
    foreign: bool,
    setup: &mut dyn FnMut(u64, *mut u8, u64) -> Result<(u64, u64), String>,
) -> Result<Outcome, String> {
    if foreign && !foreign_abi_registered() {
        return Err(String::from("no hay ningún módulo registrado para esa ABI"));
    }
    if !is_ready() {
        return Err(String::from("el modo usuario no está disponible"));
    }
    if RUNNING.swap(true, Ordering::AcqRel) {
        return Err(String::from("ya hay un programa de usuario en marcha"));
    }
    let r = run_prepared_inner(size, budget_ms, foreign, setup);
    FOREIGN_MODE.store(false, Ordering::Release);
    RUNNING.store(false, Ordering::Release);
    crate::thread::release_user_cpu();
    r
}

fn run_prepared_inner(
    size: u64,
    budget_ms: u64,
    foreign: bool,
    setup: &mut dyn FnMut(u64, *mut u8, u64) -> Result<(u64, u64), String>,
) -> Result<Outcome, String> {
    enter_user_cpu();
    let size = (size + 0x1F_FFFF) & !0x1F_FFFF;
    let layout = Layout::from_size_align(size as usize, 4096).map_err(|_| String::from("tamaño no válido"))?;
    let mem = unsafe { alloc_zeroed(layout) };
    if mem.is_null() {
        return Err(alloc::format!("sin memoria para el programa ({} MiB)", size >> 20));
    }
    let Some(base) = paging::free_user_slot() else {
        unsafe { dealloc(mem, layout) };
        return Err(String::from("no hay espacio de direcciones libre"));
    };
    let (entry, rsp) = match setup(base, mem, size) {
        Ok(v) => v,
        Err(e) => {
            unsafe { dealloc(mem, layout) };
            return Err(e);
        }
    };
    if !paging::map_user(base, mem as u64, size, size) {
        unsafe { dealloc(mem, layout) };
        return Err(String::from("no se pudo mapear la memoria del programa"));
    }
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    PID.store(pid, Ordering::Relaxed);
    unsafe {
        let cur = &mut *core::ptr::addr_of_mut!(CURRENT);
        cur.base = base;
        cur.size = size;
        cur.output = String::new();
        cur.fault = None;
    }
    let start = timer::uptime_ms();
    DEADLINE_MS.store(start + budget_ms, Ordering::Relaxed);
    FOREIGN_MODE.store(foreign, Ordering::Release);
    crate::serial_println!("[USER] pid {} en {:#x} ({} MiB){}", pid, base, size >> 20, if foreign { " [ABI externa]" } else { "" });

    let ints = crate::io::interrupts_enabled();
    let mut fx = FxArea([0; 512]);
    unsafe { asm!("fxsave [{}]", in(reg) fx.0.as_mut_ptr(), options(nostack)) };
    let code = unsafe { orbyt_enter_user(entry, rsp) };
    unsafe { asm!("fxrstor [{}]", in(reg) fx.0.as_ptr(), options(nostack)) };
    FOREIGN_MODE.store(false, Ordering::Release);
    // The program may have set its TLS base: the kernel runs with FS base 0.
    unsafe { wrmsr(0xC000_0100, 0) };
    if ints {
        unsafe { asm!("sti") };
    }

    paging::unmap_user(base);
    free_more();
    unsafe { dealloc(mem, layout) };
    let (output, mut fault) = unsafe {
        let cur = &mut *core::ptr::addr_of_mut!(CURRENT);
        cur.size = 0;
        (core::mem::take(&mut cur.output), cur.fault.take())
    };
    if code == KILLED_TIMEOUT && fault.is_none() {
        fault = Some(alloc::format!("superó su tiempo máximo ({} ms)", budget_ms));
    }
    let ms = timer::uptime_ms() - start;
    crate::serial_println!("[USER] pid {} terminó con código {} en {} ms", pid, code, ms);
    Ok(Outcome { pid, code, output, fault, ms })
}

/// Runs a program of the foreign ABI that has private address spaces: `body` sets the CPU
/// up, runs it and returns its exit code (see [`crate::space::run`]).
pub(crate) fn run_spaces(budget_ms: u64, body: &mut dyn FnMut() -> Result<i64, String>) -> Result<Outcome, String> {
    if !foreign_abi_registered() {
        return Err(String::from("no hay ningún módulo registrado para esa ABI"));
    }
    if !is_ready() {
        return Err(String::from("el modo usuario no está disponible"));
    }
    if RUNNING.swap(true, Ordering::AcqRel) {
        return Err(String::from("ya hay un programa de usuario en marcha"));
    }
    enter_user_cpu();
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    PID.store(pid, Ordering::Relaxed);
    unsafe {
        let cur = &mut *core::ptr::addr_of_mut!(CURRENT);
        cur.base = 0;
        cur.size = 0;
        cur.output = String::new();
        cur.fault = None;
    }
    let start = timer::uptime_ms();
    DEADLINE_MS.store(start.saturating_add(budget_ms), Ordering::Relaxed);
    FOREIGN_MODE.store(true, Ordering::Release);
    crate::serial_println!("[USER] pid {} con espacios propios", pid);
    let ints = crate::io::interrupts_enabled();
    unsafe { asm!("cli") };
    let mut fx = FxArea([0; 512]);
    unsafe { asm!("fxsave [{}]", in(reg) fx.0.as_mut_ptr(), options(nostack)) };
    let code = body();
    unsafe { asm!("fxrstor [{}]", in(reg) fx.0.as_ptr(), options(nostack)) };
    FOREIGN_MODE.store(false, Ordering::Release);
    if ints {
        unsafe { asm!("sti") };
    }
    let (output, mut fault) = unsafe {
        let cur = &mut *core::ptr::addr_of_mut!(CURRENT);
        (core::mem::take(&mut cur.output), cur.fault.take())
    };
    RUNNING.store(false, Ordering::Release);
    crate::thread::release_user_cpu();
    let code = code?;
    if code == KILLED_TIMEOUT && fault.is_none() {
        fault = Some(alloc::format!("superó su tiempo máximo ({} ms)", budget_ms));
    }
    let ms = timer::uptime_ms() - start;
    crate::serial_println!("[USER] pid {} terminó con código {} en {} ms", pid, code, ms);
    Ok(Outcome { pid, code, output, fault, ms })
}

/// Sets the FS segment base (thread-local storage of Linux programs).
pub fn set_fs_base(v: u64) {
    unsafe { wrmsr(0xC000_0100, v) };
}

/// Built-in demo programs (hand-assembled x86-64, position independent).
pub mod demos {
    /// Writes a greeting, its pid and 8 random bytes through system calls, then exits with 0.
    pub fn hello() -> alloc::vec::Vec<u8> {
        let msg = "Hola desde el modo usuario (ring 3) de OrbytOS.\n".as_bytes();
        let mut c: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
        // lea rsi, [rip + msg]
        c.extend_from_slice(&[0x48, 0x8D, 0x35, 0, 0, 0, 0]);
        let fix = c.len();
        // mov edi, 1 ; mov edx, len ; mov eax, 1 ; syscall
        c.extend_from_slice(&[0xBF, 1, 0, 0, 0]);
        c.push(0xBA);
        c.extend_from_slice(&(msg.len() as u32).to_le_bytes());
        c.extend_from_slice(&[0xB8, 1, 0, 0, 0, 0x0F, 0x05]);
        // xor edi, edi ; mov eax, 0 ; syscall (exit 0)
        c.extend_from_slice(&[0x31, 0xFF, 0xB8, 0, 0, 0, 0, 0x0F, 0x05]);
        // jmp $
        c.extend_from_slice(&[0xEB, 0xFE]);
        let disp = (c.len() - fix) as i32;
        c[fix - 4..fix].copy_from_slice(&disp.to_le_bytes());
        c.extend_from_slice(msg);
        c
    }

    /// Tries to read kernel memory: the CPU blocks it and the kernel ends the program.
    pub fn read_kernel() -> alloc::vec::Vec<u8> {
        // mov rax, [0x100000] ; exit(0)
        alloc::vec![0x48, 0x8B, 0x04, 0x25, 0x00, 0x00, 0x10, 0x00, 0x31, 0xFF, 0xB8, 0, 0, 0, 0, 0x0F, 0x05]
    }

    /// Tries a privileged instruction (cli): general protection fault, program ended.
    pub fn privileged() -> alloc::vec::Vec<u8> {
        alloc::vec![0xFA, 0x31, 0xFF, 0xB8, 0, 0, 0, 0, 0x0F, 0x05]
    }

    /// Loops forever: the watchdog stops it when its time is up.
    pub fn spin() -> alloc::vec::Vec<u8> {
        alloc::vec![0xEB, 0xFE]
    }
}
