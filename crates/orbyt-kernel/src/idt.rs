use core::arch::{asm, global_asm};

use crate::gdt::KERNEL_CS;
use crate::io::{cli, hlt, read_cr2};
use crate::{pic, ps2, serial_println, timer};

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl IdtEntry {
    const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            zero: 0,
        }
    }

    fn set_handler(&mut self, addr: u64, ist: u8) {
        self.offset_low = addr as u16;
        self.selector = KERNEL_CS;
        self.ist = ist & 0x7;
        self.type_attr = 0x8E; // Present, DPL=0, Interrupt Gate (clears IF)
        self.offset_mid = (addr >> 16) as u16;
        self.offset_high = (addr >> 32) as u32;
        self.zero = 0;
    }
}

#[repr(C, packed)]
struct IdtDescriptor {
    limit: u16,
    base: u64,
}

#[repr(C, align(16))]
struct IdtTable([IdtEntry; 256]);

static mut IDT: IdtTable = IdtTable([IdtEntry::missing(); 256]);

#[repr(C)]
#[derive(Debug)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

extern "C" {
    static isr_stub_table: [u64; 52];
}

global_asm!(
    r#"
.macro ISR_NOERR vec
.global isr_stub_\vec
isr_stub_\vec:
    push 0
    push \vec
    jmp isr_common
.endm

.macro ISR_ERR vec
.global isr_stub_\vec
isr_stub_\vec:
    push \vec
    jmp isr_common
.endm

ISR_NOERR 0
ISR_NOERR 1
ISR_NOERR 2
ISR_NOERR 3
ISR_NOERR 4
ISR_NOERR 5
ISR_NOERR 6
ISR_NOERR 7
ISR_ERR   8
ISR_NOERR 9
ISR_ERR   10
ISR_ERR   11
ISR_ERR   12
ISR_ERR   13
ISR_ERR   14
ISR_NOERR 15
ISR_NOERR 16
ISR_ERR   17
ISR_NOERR 18
ISR_NOERR 19
ISR_NOERR 20
ISR_ERR   21
ISR_NOERR 22
ISR_NOERR 23
ISR_NOERR 24
ISR_NOERR 25
ISR_NOERR 26
ISR_NOERR 27
ISR_NOERR 28
ISR_ERR   29
ISR_ERR   30
ISR_NOERR 31

ISR_NOERR 32
ISR_NOERR 33
ISR_NOERR 34
ISR_NOERR 35
ISR_NOERR 36
ISR_NOERR 37
ISR_NOERR 38
ISR_NOERR 39
ISR_NOERR 40
ISR_NOERR 41
ISR_NOERR 42
ISR_NOERR 43
ISR_NOERR 44
ISR_NOERR 45
ISR_NOERR 46
ISR_NOERR 47
ISR_NOERR 48
ISR_NOERR 49
ISR_NOERR 50
ISR_NOERR 51

isr_common:
    push rax
    push rcx
.global orbyt_isr_pushed2
orbyt_isr_pushed2:
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    mov rdi, rsp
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
    call isr_dispatch
    // isr_dispatch returns the frame to resume: the same one, or another thread's
    // (context switch). Each frame has its FPU/SSE/AVX state saved right below it.
    mov rbp, rax
    lea rsp, [rbp - 896]
    and rsp, -64
    cmp dword ptr [rip + ORBYT_XSAVE], 0
    je 2f
    xor edx, edx
    mov eax, 7
    xrstor [rsp]
    jmp 3f
2:
    fxrstor [rsp]
3:
    mov rsp, rbp
    // Back to a program with its own address space (see space.rs).
    test byte ptr [rsp + 144], 3
    jz 4f
    cmp qword ptr [rip + ORBYT_SP_ON], 0
    jne orbyt_sp_leave
4:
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

.section .rdata,"dr"
.align 8
.global isr_stub_table
isr_stub_table:
    .quad isr_stub_0,  isr_stub_1,  isr_stub_2,  isr_stub_3
    .quad isr_stub_4,  isr_stub_5,  isr_stub_6,  isr_stub_7
    .quad isr_stub_8,  isr_stub_9,  isr_stub_10, isr_stub_11
    .quad isr_stub_12, isr_stub_13, isr_stub_14, isr_stub_15
    .quad isr_stub_16, isr_stub_17, isr_stub_18, isr_stub_19
    .quad isr_stub_20, isr_stub_21, isr_stub_22, isr_stub_23
    .quad isr_stub_24, isr_stub_25, isr_stub_26, isr_stub_27
    .quad isr_stub_28, isr_stub_29, isr_stub_30, isr_stub_31
    .quad isr_stub_32, isr_stub_33, isr_stub_34, isr_stub_35
    .quad isr_stub_36, isr_stub_37, isr_stub_38, isr_stub_39
    .quad isr_stub_40, isr_stub_41, isr_stub_42, isr_stub_43
    .quad isr_stub_44, isr_stub_45, isr_stub_46, isr_stub_47
    .quad isr_stub_48, isr_stub_49, isr_stub_50, isr_stub_51
"#
);

fn exception_name(vec: u64) -> &'static str {
    match vec {
        0 => "Divide Error (#DE)",
        1 => "Debug (#DB)",
        2 => "NMI Interrupt",
        3 => "Breakpoint (#BP)",
        4 => "Overflow (#OF)",
        5 => "BOUND Range Exceeded (#BR)",
        6 => "Invalid Opcode (#UD)",
        7 => "Device Not Available (#NM)",
        8 => "Double Fault (#DF)",
        10 => "Invalid TSS (#TS)",
        11 => "Segment Not Present (#NP)",
        12 => "Stack-Segment Fault (#SS)",
        13 => "General Protection Fault (#GP)",
        14 => "Page Fault (#PF)",
        16 => "x87 FPU Error (#MF)",
        17 => "Alignment Check (#AC)",
        18 => "Machine Check (#MC)",
        19 => "SIMD Floating-Point (#XM)",
        20 => "Virtualization (#VE)",
        21 => "Control Protection (#CP)",
        _ => "CPU Exception",
    }
}

/// Short Spanish explanation shown on the crash screen.
fn exception_hint(vec: u64) -> &'static str {
    match vec {
        0 => "El kernel intentó dividir un número entre cero.",
        6 => "La CPU encontró una instrucción inválida en el código del kernel.",
        8 => "Se produjo un error mientras se gestionaba otro error (doble fallo).",
        13 => "El kernel intentó una operación no permitida (violación de protección).",
        14 => "El kernel accedió a una dirección de memoria no válida (ver CR2).",
        12 => "Se desbordó o se corrompió la pila del kernel.",
        18 => "El hardware informó de un error interno de la máquina.",
        _ => "La CPU generó una excepción que el kernel no pudo recuperar.",
    }
}

#[no_mangle]
pub extern "sysv64" fn isr_dispatch(frame: *mut InterruptFrame) -> u64 {
    let f = unsafe { &*frame };
    match f.vector {
        32 => {
            timer::on_irq0();
            crate::smp::end_tick();
            crate::usermode::on_timer(f.cs & 3 == 3);
            crate::usermode::sample(f.rip, f.cs & 3 == 3, 0);
            crate::thread::wake_due();
            return crate::thread::schedule(frame as u64, true);
        }
        // `int 48`: a thread gives up the CPU (yield, sleep, exit).
        48 => return crate::thread::schedule(frame as u64, false),
        // Wake-up IPI for an idle secondary CPU: it may have a thread to run now.
        49 => {
            crate::smp::lapic_eoi();
            // A thread of the program on another core needs this one (see space/crew.rs).
            if f.cs & 3 == 3 && crate::space::crew::pending() {
                crate::space::tick();
            }
            return crate::thread::schedule(frame as u64, false);
        }
        // Local APIC timer of a secondary CPU: time slice for its threads.
        51 => {
            crate::smp::lapic_eoi();
            crate::smp::tick_came(crate::smp::cpu_index());
            crate::usermode::sample(f.rip, f.cs & 3 == 3, 1);
            crate::usermode::on_timer(f.cs & 3 == 3);
            return crate::thread::schedule(frame as u64, true);
        }
        // Spurious local APIC interrupt: no EOI.
        50 => {}
        33 => {
            ps2::on_irq1_keyboard();
            unsafe { pic::send_eoi(1) };
        }
        44 => {
            ps2::on_irq12_mouse();
            unsafe { pic::send_eoi(12) };
        }
        34..=47 => {
            let irq = (f.vector - 32) as u8;
            unsafe { pic::send_eoi(irq) };
        }
        vec @ 0..=31 => {
            let cr2 = read_cr2();
            // The kernel touched program memory that has no page yet.
            if vec == 14 && f.cs & 3 == 0 && crate::space::kernel_fault(cr2, f.error_code) {
                return frame as u64;
            }
            if f.cs & 3 == 3 {
                // A page of demand-zero memory touched for the first time: give it memory.
                if vec == 14 && f.error_code & 1 == 0 && crate::usermode::demand_page(cr2) {
                    return frame as u64;
                }
                // A user program faulted: end it, the system keeps running.
                crate::serial_println!(
                    "[USER] registros: rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rbp {:#x} rsp {:#x}",
                    f.rax, f.rbx, f.rcx, f.rdx, f.rsi, f.rdi, f.rbp, f.rsp
                );
                // The instruction that faulted, and the error code: enough to tell a
                // non-canonical address from a privileged or protected instruction.
                if crate::paging::is_mapped(f.rip) && crate::paging::is_mapped(f.rip + 15) {
                    let code = unsafe { core::slice::from_raw_parts(f.rip as *const u8, 16) };
                    crate::serial_println!("[USER] código {:02x?} error {:#x}", code, f.error_code);
                }
                // Return addresses along the frame-pointer chain.
                let mut bp = f.rbp;
                let mut chain = alloc::string::String::new();
                for _ in 0..12 {
                    if bp & 7 != 0 || !crate::paging::is_mapped(bp) || !crate::paging::is_mapped(bp + 15) {
                        break;
                    }
                    let (next, ret) = unsafe { (*(bp as *const u64), *((bp + 8) as *const u64)) };
                    chain.push_str(&alloc::format!(" {:#x}", ret));
                    if next <= bp {
                        break;
                    }
                    bp = next;
                }
                crate::serial_println!("[USER] pila:{}", chain);
                // Texts the code around the fault and its callers points at (file names,
                // messages): they say which check stopped the program.
                user_strings_near(f.rip);
                for w in chain.split_whitespace().take(4) {
                    if let Ok(r) = u64::from_str_radix(w.trim_start_matches("0x"), 16) {
                        user_strings_near(r);
                    }
                }
                crate::usermode::on_user_fault(vec, f.rip, cr2);
            }
            let name = exception_name(vec);
            if vec != 8 && crate::thread::is_worker_thread() {
                let reason = match crate::paging::describe_fault(cr2) {
                    Some(what) if vec == 14 => {
                        alloc::format!("Excepción #{} ({}): {} ({:#x})", vec, name, what, cr2)
                    }
                    _ => alloc::format!("Excepción #{} ({}) en RIP={:#x}", vec, name, f.rip),
                };
                serial_println!("[APP-FAULT] {}", reason);
                if let Some(next_frame) = crate::thread::kill_current_on_fault(reason) {
                    return next_frame;
                }
            }
            serial_println!("\n[PANIC] CPU EXCEPTION {} ({})", vec, name);
            serial_println!(
                "  RIP={:#018x} RSP={:#018x} CS={:#06x} RFLAGS={:#018x}",
                f.rip,
                f.rsp,
                f.cs,
                f.rflags
            );
            serial_println!(
                "  ERR={:#018x} CR2={:#018x} RAX={:#018x} RBX={:#018x}",
                f.error_code,
                cr2,
                f.rax,
                f.rbx
            );
            let regs = [
                ("RIP", f.rip),
                ("RSP", f.rsp),
                ("RBP", f.rbp),
                ("CR2", cr2),
                ("ERR", f.error_code),
                ("RFLAGS", f.rflags),
                ("CS", f.cs),
                ("SS", f.ss),
                ("RAX", f.rax),
                ("RBX", f.rbx),
                ("RCX", f.rcx),
                ("RDX", f.rdx),
                ("RSI", f.rsi),
                ("RDI", f.rdi),
                ("R8", f.r8),
                ("R9", f.r9),
                ("R10", f.r10),
                ("R11", f.r11),
                ("R12", f.r12),
                ("R13", f.r13),
                ("R14", f.r14),
                ("R15", f.r15),
            ];
            let kind = alloc::format!("Excepción de CPU #{} · {}", vec, name);
            let reason = match crate::paging::describe_fault(cr2) {
                Some(what) if vec == 14 || vec == 8 => {
                    serial_println!("  -> {}", what);
                    alloc::format!("Acceso a una página protegida: {} (dirección {:#x}).", what, cr2)
                }
                _ => alloc::string::String::from(exception_hint(vec)),
            };
            crate::render_crash_screen(&crate::CrashReport {
                kind: &kind,
                reason: &reason,
                location: None,
                regs: &regs,
            });
            crate::persist::write_last_words();
            loop {
                unsafe {
                    cli();
                    hlt();
                }
            }
        }
        _ => {}
    }
    frame as u64
}

/// Loads the (already built) IDT on a secondary CPU.
pub unsafe fn load() {
    let idtr = IdtDescriptor {
        limit: (core::mem::size_of::<IdtTable>() - 1) as u16,
        base: &raw const IDT as u64,
    };
    asm!("lidt [{}]", in(reg) &idtr, options(nostack, preserves_flags));
}

pub unsafe fn init() {
    for i in 0..52 {
        let ist = match i {
            8 => 1,
            14 => 2,
            _ => 0,
        };
        IDT.0[i].set_handler(isr_stub_table[i], ist);
    }

    let idtr = IdtDescriptor {
        limit: (core::mem::size_of::<IdtTable>() - 1) as u16,
        base: &raw const IDT as u64,
    };
    asm!("lidt [{}]", in(reg) &idtr, options(nostack, preserves_flags));
}

/// Prints the printable C strings that `lea reg, [rip+disp]` instructions up to 384 bytes
/// before `at` (and 64 after) refer to, for crash reports of user programs.
fn user_strings_near(at: u64) {
    use crate::paging::is_mapped;
    let start = at.saturating_sub(384);
    let end = at + 64;
    if !is_mapped(start) || !is_mapped(end) {
        return;
    }
    let code = unsafe { core::slice::from_raw_parts(start as *const u8, (end - start) as usize) };
    let mut out = alloc::string::String::new();
    let mut seen = 0;
    for i in 0..code.len().saturating_sub(7) {
        let (rex, op, modrm) = (code[i], code[i + 1], code[i + 2]);
        if !(rex == 0x48 || rex == 0x4c) || op != 0x8d || modrm & 0xc7 != 0x05 {
            continue;
        }
        let disp = i32::from_le_bytes([code[i + 3], code[i + 4], code[i + 5], code[i + 6]]) as i64;
        let target = (start + i as u64 + 7).wrapping_add(disp as u64);
        if !is_mapped(target) || !is_mapped(target + 95) {
            continue;
        }
        let bytes = unsafe { core::slice::from_raw_parts(target as *const u8, 96) };
        let n = bytes.iter().position(|&c| c == 0).unwrap_or(96);
        if n < 4 || !bytes[..n].iter().all(|&c| (0x20..0x7f).contains(&c)) {
            continue;
        }
        out.push_str(" | ");
        out.push_str(core::str::from_utf8(&bytes[..n]).unwrap_or(""));
        seen += 1;
        if seen >= 8 {
            break;
        }
    }
    crate::serial_println!("[USER] textos cerca de {:#x}:{}", at, out);
}
