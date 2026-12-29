#[cfg(not(target_arch = "wasm32"))]
use core::arch::asm;

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn outb(port: u16, val: u8) {
    asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[cfg(not(target_arch = "wasm32"))]
/// Reads `buf` (an even number of bytes) from a 16-bit data port.
#[inline]
pub unsafe fn insw(port: u16, buf: &mut [u8]) {
    asm!("rep insw", in("dx") port, inout("rdi") buf.as_mut_ptr() => _, inout("rcx") buf.len() / 2 => _, options(nostack, preserves_flags));
}

#[cfg(not(target_arch = "wasm32"))]
/// Writes `buf` (an even number of bytes) to a 16-bit data port.
#[inline]
pub unsafe fn outsw(port: u16, buf: &[u8]) {
    asm!("rep outsw", in("dx") port, inout("rsi") buf.as_ptr() => _, inout("rcx") buf.len() / 2 => _, options(nostack, preserves_flags));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn outl(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn cli() {
    asm!("cli", options(nomem, nostack));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn sti() {
    asm!("sti", options(nomem, nostack));
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub unsafe fn hlt() {
    asm!("hlt", options(nomem, nostack));
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags));
    }
    ((hi as u64) << 32) | (lo as u64)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub fn read_cr2() -> u64 {
    let val: u64;
    unsafe {
        asm!("mov {}, cr2", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Ensures SSE / FXSAVE / FXRSTOR are enabled in CR0 and CR4.
#[cfg(not(target_arch = "wasm32"))]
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

    // AVX, for programs: its registers are saved with XSAVE (interrupts and system calls),
    // in an area of FX_BYTES that starts like FXSAVE's.
    const XSAVE_AVX: u32 = (1 << 26) | (1 << 28);
    if cpuid(1, 0).ecx & XSAVE_AVX == XSAVE_AVX {
        asm!("mov cr4, {}", in(reg) cr4 | (1 << 18), options(nomem, nostack));
        asm!("xsetbv", in("ecx") 0u32, in("eax") 7u32, in("edx") 0u32, options(nomem, nostack));
        ORBYT_XSAVE = 1;
    }
}

/// 1 when the extended state (AVX) is on and saved with XSAVE. Read by assembly.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub static mut ORBYT_XSAVE: u32 = 0;

/// Whether programs can use AVX.
#[cfg(not(target_arch = "wasm32"))]
pub fn avx_on() -> bool {
    unsafe { ORBYT_XSAVE != 0 }
}

/// Bytes of a saved FPU/SSE/AVX state; it goes at a multiple of 64.
pub const FX_BYTES: usize = 896;

/// Saves the current FPU/SSE/AVX state at `p` (FX_BYTES, multiple of 64).
#[cfg(not(target_arch = "wasm32"))]
pub unsafe fn save_fx(p: *mut u8) {
    if avx_on() {
        core::ptr::write_bytes(p.add(512), 0, 64);
        asm!("xsave [{}]", in(reg) p, in("eax") 7u32, in("edx") 0u32, options(nostack));
    } else {
        asm!("fxsave [{}]", in(reg) p, options(nostack));
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CpuIdResult {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

#[cfg(not(target_arch = "wasm32"))]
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

// ---------------------------------------------------------------------------------------
// OrbytOS Web: the same functions on top of the browser (see `crate::web`).
// ---------------------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
pub unsafe fn outb(port: u16, val: u8) {
    crate::web::port_out(port, val as u32)
}
#[cfg(target_arch = "wasm32")]
pub unsafe fn inb(_port: u16) -> u8 {
    0xFF
}
#[cfg(target_arch = "wasm32")]
pub unsafe fn outw(_port: u16, _val: u16) {}
#[cfg(target_arch = "wasm32")]
pub unsafe fn inw(_port: u16) -> u16 {
    0xFFFF
}
#[cfg(target_arch = "wasm32")]
pub unsafe fn insw(_port: u16, _buf: &mut [u8]) {}

#[cfg(target_arch = "wasm32")]
pub unsafe fn outsw(_port: u16, _buf: &[u8]) {}
#[cfg(target_arch = "wasm32")]
pub unsafe fn outl(_port: u16, _val: u32) {}
#[cfg(target_arch = "wasm32")]
pub unsafe fn inl(_port: u16) -> u32 {
    0xFFFF_FFFF
}
#[cfg(target_arch = "wasm32")]
pub unsafe fn cli() {}
#[cfg(target_arch = "wasm32")]
pub unsafe fn sti() {}
/// Waits for the next "interrupt": the browser's clock tick or user input.
#[cfg(target_arch = "wasm32")]
pub unsafe fn hlt() {
    crate::web::idle(crate::timer::MS_PER_TICK as u32)
}
#[cfg(target_arch = "wasm32")]
pub fn read_rflags() -> u64 {
    1 << 9
}
#[cfg(target_arch = "wasm32")]
pub fn rdtsc() -> u64 {
    crate::web::cycles()
}
#[cfg(target_arch = "wasm32")]
pub fn read_cr2() -> u64 {
    0
}
#[cfg(target_arch = "wasm32")]
pub unsafe fn enable_sse() {}
#[cfg(target_arch = "wasm32")]
pub fn cpuid(leaf: u32, _subleaf: u32) -> CpuIdResult {
    let w = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let brand = crate::web::CPU_BRAND;
    match leaf {
        0 => CpuIdResult { eax: 1, ebx: w(b"Orby"), edx: w(b"tClo"), ecx: w(b"udPC") },
        1 => CpuIdResult { eax: 0, ebx: (crate::web::vcpus() as u32) << 16, ecx: 0, edx: (1 << 25) | (1 << 26) },
        0x8000_0000 => CpuIdResult { eax: 0x8000_0004, ebx: 0, ecx: 0, edx: 0 },
        0x8000_0002..=0x8000_0004 => {
            let o = ((leaf - 0x8000_0002) * 16) as usize;
            CpuIdResult { eax: w(&brand[o..]), ebx: w(&brand[o + 4..]), ecx: w(&brand[o + 8..]), edx: w(&brand[o + 12..]) }
        }
        _ => CpuIdResult { eax: 0, ebx: 0, ecx: 0, edx: 0 },
    }
}
