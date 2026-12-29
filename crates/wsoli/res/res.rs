//! `res_init()` for programs built against musl, where it does nothing: it fills in the name servers of
//! /etc/resolv.conf. Wine asks for them there and, finding none, says that there are no network cards.
//!
//! It is loaded before Wine (LD_PRELOAD). Built by hand, only when this file changes:
//! rustc --edition 2021 --target x86_64-linux-android -O -C panic=abort -C strip=symbols --crate-type cdylib -C linker-flavor=ld.lld -C linker=rust-lld -C default-linker-libraries=no -C link-arg=-soname=libwsoli-res.so -C link-arg=--hash-style=both -C link-arg=--allow-shlib-undefined -C link-arg=--no-rosegment -C link-arg=--pack-dyn-relocs=none -o libwsoli-res.so res.rs
#![no_std]
#![no_main]
use core::arch::asm;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

extern "C" {
    fn __res_state() -> *mut u8;
}

unsafe fn call(n: usize, a: usize, b: usize, c: usize) -> isize {
    let r: isize;
    asm!("syscall", inlateout("rax") n as isize => r, in("rdi") a, in("rsi") b, in("rdx") c, out("rcx") _, out("r11") _);
    r
}

/// "a.b.c.d" at the start of the text.
fn address(t: &[u8]) -> Option<[u8; 4]> {
    let (mut a, mut part, mut n, mut digits) = ([0u8; 4], 0usize, 0u32, 0);
    for i in 0..=t.len() {
        match t.get(i) {
            Some(c @ b'0'..=b'9') => {
                n = n * 10 + (*c - b'0') as u32;
                digits += 1;
                if n > 255 {
                    return None;
                }
            }
            c => {
                if digits == 0 {
                    return None;
                }
                *a.get_mut(part)? = n as u8;
                part += 1;
                n = 0;
                digits = 0;
                if c != Some(&b'.') {
                    return if part == 4 { Some(a) } else { None };
                }
            }
        }
    }
    None
}

#[no_mangle]
pub unsafe extern "C" fn res_init() -> i32 {
    // struct __res_state: options at 8, nscount at 16, nsaddr_list (three sockaddr_in) at 20
    let state = __res_state();
    let mut found = 0usize;
    let fd = call(2, b"/etc/resolv.conf\0".as_ptr() as usize, 0o2000000, 0);
    if fd >= 0 {
        let mut buf = core::mem::MaybeUninit::<[u8; 2048]>::uninit();
        let n = call(0, fd as usize, buf.as_mut_ptr() as usize, 2048);
        call(3, fd as usize, 0, 0);
        let text = core::slice::from_raw_parts(buf.as_ptr() as *const u8, if n > 0 { n as usize } else { 0 });
        for line in text.split(|&c| c == b'\n') {
            let Some(rest) = line.strip_prefix(b"nameserver") else { continue };
            let Some(at) = rest.iter().position(|c| *c != b' ' && *c != b'\t') else { continue };
            let Some(a) = rest.get(at..).and_then(address) else { continue };
            if found < 3 {
                let e = state.add(20 + found * 16);
                (e as *mut u16).write_unaligned(2); // AF_INET
                (e.add(2) as *mut u16).write_unaligned(53u16.to_be());
                (e.add(4) as *mut [u8; 4]).write_unaligned(a);
                found += 1;
            }
        }
    }
    (state.add(16) as *mut i32).write_unaligned(found as i32);
    let options = state.add(8) as *mut u64;
    options.write_unaligned(options.read_unaligned() | 1); // RES_INIT
    0
}
