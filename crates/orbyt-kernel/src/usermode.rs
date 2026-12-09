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
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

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
    mov rcx, rdx
    mov rdx, rsi
    mov rsi, rdi
    mov rdi, rax
    mov rbp, rsp
    sub rsp, 512
    and rsp, -16
    fxsave [rsp]
    cld
    call orbyt_syscall_dispatch
    fxrstor [rsp]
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
}

static mut CURRENT: Current = Current { base: 0, size: 0, output: String::new(), fault: None };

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
        // EFER.SCE
        wrmsr(0xC000_0080, rdmsr(0xC000_0080) | 1);
        // STAR: kernel CS/SS base in 47:32, user base in 63:48
        wrmsr(0xC000_0081, ((gdt::SYSRET_BASE as u64) << 48) | (0x08u64 << 32));
        // LSTAR: entry point
        wrmsr(0xC000_0082, orbyt_syscall_entry as usize as u64);
        // SFMASK: clear IF, TF, DF and AC on entry
        wrmsr(0xC000_0084, 0x200 | 0x100 | 0x400 | 0x40000);
    }
    let smep = paging::enable_smep();
    READY.store(true, Ordering::Release);
    crate::serial_println!("[OK] Modo usuario (ring 3, syscall/sysret{})", if smep { ", SMEP" } else { "" });
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Whether a user program is running right now.
pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

fn user_range_ok(ptr: u64, len: u64) -> bool {
    let cur = unsafe { &*core::ptr::addr_of!(CURRENT) };
    len <= cur.size && ptr >= cur.base && ptr.checked_add(len).is_some_and(|end| end <= cur.base + cur.size)
}

#[no_mangle]
extern "sysv64" fn orbyt_syscall_dispatch(nr: u64, a1: u64, a2: u64, a3: u64) -> i64 {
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
            // Sleep with interrupts on (the timer must keep ticking), within the time budget.
            let until = (timer::uptime_ms() + a1).min(DEADLINE_MS.load(Ordering::Relaxed));
            unsafe { asm!("sti") };
            while timer::uptime_ms() < until {
                unsafe { asm!("hlt") };
            }
            unsafe { asm!("cli") };
            if timer::uptime_ms() >= DEADLINE_MS.load(Ordering::Relaxed) {
                unsafe { orbyt_user_return(KILLED_TIMEOUT) };
            }
            0
        }
        6 => crate::net::cookies::now(),
        _ => ENOSYS,
    }
}

/// Called from the timer interrupt when it interrupted user code: stops a program that
/// ran out of time. `user_mode` is whether the interrupted code was ring 3.
pub fn on_timer(user_mode: bool) {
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
    let msg = if vector == 14 {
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
    result
}

fn run_inner(image: &Image, budget_ms: u64) -> Result<Outcome, &'static str> {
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
