use core::arch::asm;

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
pub const TSS_SEL: u16 = 0x18;

#[repr(C, packed)]
struct GdtDescriptor {
    limit: u16,
    base: u64,
}

#[repr(C, packed)]
struct Tss {
    reserved1: u32,
    rsp: [u64; 3],
    reserved2: u64,
    ist: [u64; 7],
    reserved3: u64,
    reserved4: u16,
    iomap_base: u16,
}

#[repr(C, align(16))]
struct IstStack([u8; 16384]);

static mut IST1_STACK: IstStack = IstStack([0; 16384]);

/// Page faults get their own stack, so a kernel stack overflow (which faults on the guard
/// page below the stack) can still be reported instead of escalating to a triple fault.
#[repr(C, align(16))]
struct PfStack([u8; 65536]);
static mut IST2_STACK: PfStack = PfStack([0; 65536]);

static mut TSS: Tss = Tss {
    reserved1: 0,
    rsp: [0; 3],
    reserved2: 0,
    ist: [0; 7],
    reserved3: 0,
    reserved4: 0,
    iomap_base: 104,
};

#[repr(C, align(16))]
struct GdtTable {
    entries: [u64; 8],
}

/// User-mode selectors (RPL 3). Their order (data, then code) is what SYSRET expects:
/// with STAR[63:48] = 0x20, SYSRET loads SS = 0x28|3 and CS = 0x30|3.
pub const USER_DS: u16 = 0x28 | 3;
pub const USER_CS: u16 = 0x30 | 3;
pub const SYSRET_BASE: u16 = 0x20;

static mut GDT: GdtTable = GdtTable {
    entries: [
        0x0000_0000_0000_0000, // 0x00: Null
        0x00AF_9A00_0000_FFFF, // 0x08: 64-bit Kernel Code
        0x00CF_9200_0000_FFFF, // 0x10: Kernel Data
        0x0000_0000_0000_0000, // 0x18: TSS low (filled at runtime)
        0x0000_0000_0000_0000, // 0x20: TSS high
        0x00CF_F200_0000_FFFF, // 0x28: User Data (DPL 3)
        0x00AF_FA00_0000_FFFF, // 0x30: 64-bit User Code (DPL 3)
        0x0040_9200_0000_0000, // 0x38: its limit is the CPU number (see cpu_number)
    ],
};

/// Stack the CPU switches to when an interrupt arrives while user code runs (TSS.RSP0).
#[repr(C, align(16))]
struct Rsp0Stack([u8; 65536]);
static mut RSP0_STACK: Rsp0Stack = Rsp0Stack([0; 65536]);

pub unsafe fn init() {
    let ist1_top = (&raw const IST1_STACK.0 as u64) + 16384;
    TSS.ist[0] = ist1_top;
    TSS.ist[1] = (&raw const IST2_STACK.0 as u64) + 65536;
    TSS.rsp[0] = (&raw const RSP0_STACK.0 as u64) + 65536;
    load(&raw mut GDT, &raw const TSS);
}

/// Gives a secondary CPU its own GDT and TSS (a TSS can be active on one CPU only) with
/// its own double-fault and page-fault stacks, and loads them.
/// `cpu`: its number (1.. for secondary CPUs), read back with [`cpu_number`].
pub unsafe fn init_ap(cpu: usize) {
    use alloc::boxed::Box;
    let stack = |bytes: usize| -> u64 {
        let v: alloc::vec::Vec<u8> = alloc::vec![0u8; bytes];
        let top = (v.as_ptr() as u64 + bytes as u64) & !0xF;
        core::mem::forget(v);
        top
    };
    let mut tss = Box::new(Tss {
        reserved1: 0,
        rsp: [0; 3],
        reserved2: 0,
        ist: [0; 7],
        reserved3: 0,
        reserved4: 0,
        iomap_base: 104,
    });
    tss.ist[0] = stack(16384);
    tss.ist[1] = stack(65536);
    tss.rsp[0] = stack(65536);
    let mut gdt = Box::new(GdtTable { entries: (*(&raw const GDT)).entries });
    gdt.entries[7] |= cpu as u64 & 0xFFFF;
    load(Box::into_raw(gdt), Box::into_raw(tss));
}

/// Number of the CPU running this code, from its own GDT. CPUID also tells, but in a virtual
/// machine every CPUID leaves the guest (tens of microseconds), and this is asked for on
/// each clock read and each thread switch.
#[inline]
pub fn cpu_number() -> usize {
    let n: u32;
    unsafe { asm!("lsl {n:e}, {s:e}", n = out(reg) n, s = in(reg) 0x38u32, options(nomem, nostack)) };
    n as usize
}

unsafe fn load(gdt: *mut GdtTable, tss: *const Tss) {
    let tss_base = tss as u64;
    let tss_limit = (core::mem::size_of::<Tss>() - 1) as u64;

    // 64-bit Available TSS descriptor (type = 0x9, present = 1)
    let low = (tss_limit & 0xFFFF)
        | ((tss_base & 0x00FF_FFFF) << 16)
        | (0x89u64 << 40)
        | (((tss_limit >> 16) & 0xF) << 48)
        | (((tss_base >> 24) & 0xFF) << 56);
    let high = tss_base >> 32;

    (*gdt).entries[3] = low;
    (*gdt).entries[4] = high;

    let gdtr = GdtDescriptor {
        limit: (core::mem::size_of::<GdtTable>() - 1) as u16,
        base: gdt as u64,
    };

    asm!(
        "lgdt [{gdtr}]",
        "mov ax, {ds}",
        "mov ds, ax",
        "mov es, ax",
        "mov fs, ax",
        "mov gs, ax",
        "mov ss, ax",
        // Far return to reload CS to 0x08
        "push {cs}",
        "lea rax, [rip + 2f]",
        "push rax",
        "retfq",
        "2:",
        "ltr {tss:x}",
        gdtr = in(reg) &gdtr,
        ds = const KERNEL_DS,
        cs = const KERNEL_CS as u64,
        tss = in(reg) TSS_SEL,
        out("rax") _,
        options(preserves_flags)
    );
}
