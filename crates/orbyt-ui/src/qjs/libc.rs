//! Minimal libc for QuickJS — the Rust half.
//!
//! QuickJS is plain C, so it needs a C library. OrbytOS has none: this module
//! provides what the compiled objects link against (see `build.rs`). The C half
//! (`quickjs/orbyt_libc.c`) has the varargs `printf` family and the `math.h`
//! wrappers; the transcendental functions come back here (`orbyt_m1`/`orbyt_m2`)
//! with doubles passed as raw bits, since this crate is built soft-float.
//! `memcpy`/`memmove`/`memset`/`memcmp` come from Rust's `compiler_builtins`.

use alloc::alloc::{alloc, dealloc, realloc as rs_realloc, Layout};
use core::ptr::null_mut;

use crate::javakit_rt as rt;

// ───────────────────────────── memory ─────────────────────────────
// Each block carries a 16-byte header with its size so `free`/`realloc` can
// rebuild the layout the global allocator needs.

const HDR: usize = 16;

#[inline]
unsafe fn layout_for(size: usize) -> Option<Layout> {
    Layout::from_size_align(size.checked_add(HDR)?, 16).ok()
}

#[no_mangle]
pub unsafe extern "C" fn malloc(size: usize) -> *mut u8 {
    // Out of memory for engines: QuickJS turns NULL into a catchable "out of memory".
    if orbyt_kernel::memory::engine_low() {
        super::note_low_memory();
        return null_mut();
    }
    let Some(l) = layout_for(size) else { return null_mut() };
    let p = alloc(l);
    if p.is_null() {
        return null_mut();
    }
    *(p as *mut usize) = size;
    p.add(HDR)
}

#[no_mangle]
pub unsafe extern "C" fn calloc(n: usize, size: usize) -> *mut u8 {
    let Some(total) = n.checked_mul(size) else { return null_mut() };
    let p = malloc(total);
    if !p.is_null() {
        core::ptr::write_bytes(p, 0, total);
    }
    p
}

#[no_mangle]
pub unsafe extern "C" fn free(p: *mut u8) {
    if p.is_null() {
        return;
    }
    let base = p.sub(HDR);
    let size = *(base as *const usize);
    if let Some(l) = layout_for(size) {
        dealloc(base, l);
    }
}

#[no_mangle]
pub unsafe extern "C" fn realloc(p: *mut u8, size: usize) -> *mut u8 {
    if p.is_null() {
        return malloc(size);
    }
    if size == 0 {
        free(p);
        return null_mut();
    }
    let base = p.sub(HDR);
    let old = *(base as *const usize);
    if size > old && orbyt_kernel::memory::engine_low() {
        super::note_low_memory();
        return null_mut();
    }
    let (Some(ol), Some(_)) = (layout_for(old), layout_for(size)) else { return null_mut() };
    let np = rs_realloc(base, ol, size + HDR);
    if np.is_null() {
        return null_mut();
    }
    *(np as *mut usize) = size;
    np.add(HDR)
}

#[no_mangle]
pub unsafe extern "C" fn malloc_usable_size(p: *mut u8) -> usize {
    if p.is_null() {
        0
    } else {
        *(p.sub(HDR) as *const usize)
    }
}

// ───────────────────────────── strings ─────────────────────────────

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const core::ffi::c_char) -> usize {
    let s = s as *const u8;
    let mut n = 0;
    while *s.add(n) != 0 {
        n += 1;
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strnlen(s: *const u8, max: usize) -> usize {
    let mut n = 0;
    while n < max && *s.add(n) != 0 {
        n += 1;
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn strcmp(a: *const u8, b: *const u8) -> i32 {
    let mut i = 0;
    loop {
        let (x, y) = (*a.add(i), *b.add(i));
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
        i += 1;
    }
}

#[no_mangle]
pub unsafe extern "C" fn strncmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (*a.add(i), *b.add(i));
        if x != y || x == 0 {
            return x as i32 - y as i32;
        }
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn strchr(s: *const u8, c: i32) -> *mut u8 {
    let c = c as u8;
    let mut p = s;
    loop {
        if *p == c {
            return p as *mut u8;
        }
        if *p == 0 {
            return null_mut();
        }
        p = p.add(1);
    }
}

#[no_mangle]
pub unsafe extern "C" fn strrchr(s: *const u8, c: i32) -> *mut u8 {
    let c = c as u8;
    let mut last = null_mut();
    let mut p = s;
    loop {
        if *p == c {
            last = p as *mut u8;
        }
        if *p == 0 {
            return last;
        }
        p = p.add(1);
    }
}

#[no_mangle]
pub unsafe extern "C" fn memchr(s: *const u8, c: i32, n: usize) -> *mut u8 {
    let c = c as u8;
    for i in 0..n {
        if *s.add(i) == c {
            return s.add(i) as *mut u8;
        }
    }
    null_mut()
}

// ───────────────────────────── process ─────────────────────────────

#[no_mangle]
pub extern "C" fn abort() -> ! {
    panic!("QuickJS: abort()");
}

#[no_mangle]
pub unsafe extern "C" fn orbyt_assert_fail(expr: *const u8, file: *const u8, line: i32) -> ! {
    let e = core::str::from_utf8(core::slice::from_raw_parts(expr, strlen(expr.cast()))).unwrap_or("?");
    let f = core::str::from_utf8(core::slice::from_raw_parts(file, strlen(file.cast()))).unwrap_or("?");
    panic!("QuickJS: assert({}) falló en {}:{}", e, f, line);
}

#[no_mangle]
pub static mut orbyt_errno: i32 = 0;

/// Text QuickJS prints with printf/fprintf (debug dumps) goes to the serial log.
#[no_mangle]
pub unsafe extern "C" fn orbyt_qjs_write(s: *const u8, len: usize) {
    let b = core::slice::from_raw_parts(s, len);
    orbyt_kernel::serial_print!("{}", alloc::string::String::from_utf8_lossy(b));
}

// ───────────────────────────── time ─────────────────────────────

#[repr(C)]
pub struct TimeVal {
    tv_sec: i64,
    tv_usec: i32, // `long` is 32-bit on the Win64 ABI
}

#[repr(C)]
pub struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i32,
    tm_zone: *const u8,
}

static mut EPOCH_BASE_MS: i64 = i64::MIN;

/// Milliseconds since 1970 (the RTC is read once, then the uptime clock advances it).
pub fn now_epoch_ms() -> i64 {
    // SAFETY: single-threaded UI; computed once.
    unsafe {
        if EPOCH_BASE_MS == i64::MIN {
            let dt = orbyt_kernel::rtc::read_datetime();
            let days = rt::days_from_civil(dt.year as i64, dt.month as i64, dt.day as i64);
            let ms = ((days * 24 + dt.hour as i64) * 60 + dt.minute as i64) * 60_000 + dt.second as i64 * 1000;
            EPOCH_BASE_MS = ms - orbyt_kernel::timer::uptime_ms() as i64;
        }
        EPOCH_BASE_MS + orbyt_kernel::timer::uptime_ms() as i64
    }
}

#[no_mangle]
pub unsafe extern "C" fn gettimeofday(tv: *mut TimeVal, _tz: *mut u8) -> i32 {
    if !tv.is_null() {
        let ms = now_epoch_ms();
        (*tv).tv_sec = ms.div_euclid(1000);
        (*tv).tv_usec = (ms.rem_euclid(1000) * 1000) as i32;
    }
    0
}

/// OrbytOS keeps the clock in UTC, so local time is UTC (offset 0).
#[no_mangle]
pub unsafe extern "C" fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm {
    let secs = *t;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = rt::civil_from_days(days);
    let o = &mut *out;
    o.tm_sec = (rem % 60) as i32;
    o.tm_min = ((rem / 60) % 60) as i32;
    o.tm_hour = (rem / 3600) as i32;
    o.tm_mday = d as i32;
    o.tm_mon = (m - 1) as i32;
    o.tm_year = (y - 1900) as i32;
    o.tm_wday = (days + 4).rem_euclid(7) as i32;
    o.tm_yday = (days - rt::days_from_civil(y, 1, 1)) as i32;
    o.tm_isdst = 0;
    o.tm_gmtoff = 0;
    o.tm_zone = b"UTC\0".as_ptr();
    out
}

// ───────────────────────────── setjmp / longjmp ─────────────────────────────
// Win64 layout: rbx rbp rdi rsi r12 r13 r14 r15 rsp rip, xmm6..xmm15, mxcsr.

#[cfg(not(target_arch = "wasm32"))]
core::arch::global_asm!(
    ".text",
    ".globl setjmp",
    "setjmp:",
    "mov [rcx], rbx",
    "mov [rcx+8], rbp",
    "mov [rcx+16], rdi",
    "mov [rcx+24], rsi",
    "mov [rcx+32], r12",
    "mov [rcx+40], r13",
    "mov [rcx+48], r14",
    "mov [rcx+56], r15",
    "lea rdx, [rsp+8]",
    "mov [rcx+64], rdx",
    "mov rdx, [rsp]",
    "mov [rcx+72], rdx",
    "movdqu [rcx+80], xmm6",
    "movdqu [rcx+96], xmm7",
    "movdqu [rcx+112], xmm8",
    "movdqu [rcx+128], xmm9",
    "movdqu [rcx+144], xmm10",
    "movdqu [rcx+160], xmm11",
    "movdqu [rcx+176], xmm12",
    "movdqu [rcx+192], xmm13",
    "movdqu [rcx+208], xmm14",
    "movdqu [rcx+224], xmm15",
    "stmxcsr [rcx+240]",
    "xor eax, eax",
    "ret",
    ".globl longjmp",
    "longjmp:",
    "mov eax, edx",
    "test eax, eax",
    "jnz 2f",
    "inc eax",
    "2:",
    "mov rbx, [rcx]",
    "mov rbp, [rcx+8]",
    "mov rdi, [rcx+16]",
    "mov rsi, [rcx+24]",
    "mov r12, [rcx+32]",
    "mov r13, [rcx+40]",
    "mov r14, [rcx+48]",
    "mov r15, [rcx+56]",
    "movdqu xmm6, [rcx+80]",
    "movdqu xmm7, [rcx+96]",
    "movdqu xmm8, [rcx+112]",
    "movdqu xmm9, [rcx+128]",
    "movdqu xmm10, [rcx+144]",
    "movdqu xmm11, [rcx+160]",
    "movdqu xmm12, [rcx+176]",
    "movdqu xmm13, [rcx+192]",
    "movdqu xmm14, [rcx+208]",
    "movdqu xmm15, [rcx+224]",
    "ldmxcsr [rcx+240]",
    "mov rsp, [rcx+64]",
    "jmp qword ptr [rcx+72]",
);

// ───────────────────────────── math ─────────────────────────────
// Op codes must match the enums in quickjs/orbyt_libc.c.

fn ln(x: f64) -> f64 {
    rt::ln(x)
}

fn expm1(x: f64) -> f64 {
    if rt::sqrt(x * x) < 1e-5 {
        x + x * x / 2.0 + x * x * x / 6.0
    } else {
        rt::exp(x) - 1.0
    }
}

fn log1p(x: f64) -> f64 {
    if rt::sqrt(x * x) < 1e-5 {
        x - x * x / 2.0 + x * x * x / 3.0
    } else {
        ln(1.0 + x)
    }
}

fn m1(op: i32, x: f64) -> f64 {
    match op {
        0 => rt::sin(x),
        1 => rt::cos(x),
        2 => rt::tan(x),
        3 => rt::asin(x),
        4 => rt::acos(x),
        5 => rt::atan(x),
        6 => rt::exp(x),
        7 => ln(x),
        8 => rt::cbrt(x),
        9 => {
            if x == 0.0 {
                x
            } else {
                (rt::exp(x) - rt::exp(-x)) / 2.0
            }
        }
        10 => (rt::exp(x) + rt::exp(-x)) / 2.0,
        11 => {
            if x > 20.0 {
                1.0
            } else if x < -20.0 {
                -1.0
            } else if x == 0.0 {
                x
            } else {
                let (p, q) = (rt::exp(x), rt::exp(-x));
                (p - q) / (p + q)
            }
        }
        12 => {
            // asinh
            if x == 0.0 || !x.is_finite() {
                x
            } else if x < 0.0 {
                -ln(-x + rt::sqrt(x * x + 1.0))
            } else {
                ln(x + rt::sqrt(x * x + 1.0))
            }
        }
        13 => {
            if x < 1.0 {
                f64::NAN
            } else {
                ln(x + rt::sqrt(x * x - 1.0))
            }
        }
        14 => {
            if x == 0.0 {
                x
            } else {
                0.5 * ln((1.0 + x) / (1.0 - x))
            }
        }
        15 => expm1(x),
        16 => log1p(x),
        17 => {
            // log2: exact for powers of two
            let r = ln(x) / core::f64::consts::LN_2;
            let k = crate::javakit::js_round(r);
            if (r - k) * (r - k) < 1e-24 {
                k
            } else {
                r
            }
        }
        18 => crate::javakit::js_log10(x),
        _ => f64::NAN,
    }
}

fn m2(op: i32, a: f64, b: f64) -> f64 {
    match op {
        0 => rt::atan2(a, b),
        1 => crate::javakit::js_pow(a, b),
        2 => {
            if a.is_infinite() || b.is_infinite() {
                f64::INFINITY
            } else {
                let (x, y) = (if a < 0.0 { -a } else { a }, if b < 0.0 { -b } else { b });
                let m = if x > y { x } else { y };
                if m == 0.0 {
                    0.0
                } else {
                    let (p, q) = (x / m, y / m);
                    m * rt::sqrt(p * p + q * q)
                }
            }
        }
        _ => f64::NAN,
    }
}

#[no_mangle]
pub extern "C" fn orbyt_m1(op: i32, x: u64) -> u64 {
    m1(op, f64::from_bits(x)).to_bits()
}

#[no_mangle]
pub extern "C" fn orbyt_m2(op: i32, a: u64, b: u64) -> u64 {
    m2(op, f64::from_bits(a), f64::from_bits(b)).to_bits()
}
