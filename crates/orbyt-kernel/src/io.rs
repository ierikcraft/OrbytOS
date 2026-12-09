use core::arch::asm;

#[inline(always)]
pub unsafe fn outb(port: u16, val: u8) {
    asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

#[inline(always)]
pub unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[inline(always)]
pub unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

#[inline(always)]
pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[inline(always)]
pub unsafe fn outl(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

#[inline(always)]
pub unsafe fn inl(port: u16) -> u32 {
    let val: u32;
    asm!("in eax, dx", out("eax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[inline(always)]
pub unsafe fn io_wait() {
    outb(0x80, 0);
}

#[inline(always)]
pub unsafe fn cli() {
    asm!("cli", options(nomem, nostack));
}

#[inline(always)]
pub unsafe fn sti() {
    asm!("sti", options(nomem, nostack));
}

#[inline(always)]
pub unsafe fn hlt() {
    asm!("hlt", options(nomem, nostack));
}

#[inline(always)]
pub fn read_rflags() -> u64 {
    let flags: u64;
    unsafe {
        asm!("pushfq; pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags
}

#[inline(always)]
pub fn interrupts_enabled() -> bool {
    (read_rflags() & (1 << 9)) != 0
}

#[inline(always)]
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags));
    }
    ((hi as u64) << 32) | (lo as u64)
}

#[inline(always)]
pub fn read_cr2() -> u64 {
    let val: u64;
    unsafe {
        asm!("mov {}, cr2", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Ensures SSE / FXSAVE / FXRSTOR are enabled in CR0 and CR4.
pub unsafe fn enable_sse() {
    let mut cr0: u64;
    asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack));
    cr0 &= !(1 << 2); // Clear EM
    cr0 |= 1 << 1; // Set MP
    asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack));

    let mut cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    cr4 |= (1 << 9) | (1 << 10); // Set OSFXSR and OSXMMEXCPT
    asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack));
}

#[derive(Clone, Copy, Debug)]
pub struct CpuIdResult {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

#[inline]
pub fn cpuid(leaf: u32, subleaf: u32) -> CpuIdResult {
    let mut eax = leaf;
    let mut ecx = subleaf;
    let ebx64: u64;
    let edx: u32;
    unsafe {
        asm!(
            "xchg {tmp}, rbx",
            "cpuid",
            "xchg {tmp}, rbx",
            tmp = out(reg) ebx64,
            inout("eax") eax,
            inout("ecx") ecx,
            out("edx") edx,
            options(nostack, preserves_flags)
        );
    }
    CpuIdResult {
        eax,
        ebx: ebx64 as u32,
        ecx,
        edx,
    }
}

#[derive(Clone, Copy)]
pub struct CpuInfo {
    pub vendor: [u8; 12],
    pub brand: [u8; 48],
    pub brand_len: usize,
    pub logical_cores: u8,
    pub sse: bool,
    pub sse2: bool,
    pub sse3: bool,
    pub ssse3: bool,
    pub sse4_1: bool,
    pub sse4_2: bool,
    pub avx: bool,
}

impl CpuInfo {
    pub fn vendor_str(&self) -> &str {
        core::str::from_utf8(&self.vendor).unwrap_or("Unknown")
    }

    pub fn brand_str(&self) -> &str {
        let s = core::str::from_utf8(&self.brand[..self.brand_len]).unwrap_or("x86_64 CPU");
        s.trim()
    }
}

static mut CPU_INFO: CpuInfo = CpuInfo {
    vendor: *b"UnknownCPU  ",
    brand: [0u8; 48],
    brand_len: 0,
    logical_cores: 1,
    sse: false,
    sse2: false,
    sse3: false,
    ssse3: false,
    sse4_1: false,
    sse4_2: false,
    avx: false,
};

pub fn init_cpu_info() {
    let r0 = cpuid(0, 0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&r0.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&r0.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&r0.ecx.to_le_bytes());

    let r1 = cpuid(1, 0);
    let logical_cores = (((r1.ebx >> 16) & 0xFF) as u8).max(1);
    let sse = (r1.edx & (1 << 25)) != 0;
    let sse2 = (r1.edx & (1 << 26)) != 0;
    let sse3 = (r1.ecx & (1 << 0)) != 0;
    let ssse3 = (r1.ecx & (1 << 9)) != 0;
    let sse4_1 = (r1.ecx & (1 << 19)) != 0;
    let sse4_2 = (r1.ecx & (1 << 20)) != 0;
    let avx = (r1.ecx & (1 << 28)) != 0;

    let mut brand = [0u8; 48];
    let brand_len: usize;
    let rext = cpuid(0x8000_0000, 0);
    if rext.eax >= 0x8000_0004 {
        for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].iter().enumerate() {
            let r = cpuid(*leaf, 0);
            let off = i * 16;
            brand[off..off + 4].copy_from_slice(&r.eax.to_le_bytes());
            brand[off + 4..off + 8].copy_from_slice(&r.ebx.to_le_bytes());
            brand[off + 8..off + 12].copy_from_slice(&r.ecx.to_le_bytes());
            brand[off + 12..off + 16].copy_from_slice(&r.edx.to_le_bytes());
        }
        brand_len = brand.iter().position(|&b| b == 0).unwrap_or(48);
    } else {
        brand[..12].copy_from_slice(&vendor);
        brand_len = 12;
    }

    unsafe {
        CPU_INFO = CpuInfo {
            vendor,
            brand,
            brand_len,
            logical_cores,
            sse,
            sse2,
            sse3,
            ssse3,
            sse4_1,
            sse4_2,
            avx,
        };
    }
}

/// vCPU count a VM (Oreo) is allowed to see; 0 = the real CPU.
static VCPUS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Exchanges the thread count that [`cpu_info`] reports (0 = real). Call again to restore.
pub fn swap_vcpus(vcpus: &mut u8) {
    *vcpus = VCPUS.swap(*vcpus, core::sync::atomic::Ordering::AcqRel);
}

pub fn cpu_info() -> CpuInfo {
    let mut info = unsafe { CPU_INFO };
    let v = VCPUS.load(core::sync::atomic::Ordering::Acquire);
    if v != 0 {
        info.logical_cores = v;
    }
    info
}

/// Emits an audible square-wave tone via Intel 8254 PIT Channel 2 and PC Speaker port `0x61`.
pub fn pc_speaker_beep(freq_hz: u32, duration_ms: u64) {
    let freq = freq_hz.clamp(60, 12_000);
    let divisor = (1_193_180u32 / freq).clamp(1, 0xFFFF) as u16;
    unsafe {
        // PIT Channel 2, lobyte/hibyte, mode 3 (square wave)
        outb(0x43, 0xB6);
        outb(0x42, (divisor & 0xFF) as u8);
        outb(0x42, ((divisor >> 8) & 0xFF) as u8);
        let tmp = inb(0x61);
        if (tmp & 0x03) != 0x03 {
            outb(0x61, tmp | 0x03);
        }
    }
    crate::timer::sleep_ms(duration_ms.clamp(20, 500));
    unsafe {
        let tmp = inb(0x61) & 0xFC;
        outb(0x61, tmp);
    }
}
