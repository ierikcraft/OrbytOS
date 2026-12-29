//! OrbytOS Web: entry points of the WebAssembly build that OreoCloud runs as a cloud PC.
//!
//! The page loads this module in a Web Worker and calls, in order:
//! 1. [`orbyt_web_prepare`] with the screen size, memory and vCPUs: it reserves the
//!    framebuffer and the heap and returns the framebuffer address (RGBX pixels);
//! 2. [`orbyt_web_run`], which starts the kernel and the desktop and never returns. The
//!    worker keeps running inside it; the page talks to it through the imports in
//!    `orbyt_kernel::web` (shared input queue, frame presentation, disk).
//!
//! Every background thread is another worker with its own instance of this module on the
//! same shared memory: the page sets its `__stack_pointer` and calls
//! [`orbyt_web_thread_main`].

#![no_std]

use core::arch::wasm32;

use orbyt_gfx::PixelFormat;
use orbyt_kernel::boot_info::BootInfo;

static mut BOOT_INFO: BootInfo = BootInfo::empty();

const PAGE: usize = 65536;

/// Grows linear memory by `bytes` and returns the start of the new block.
fn grow(bytes: usize) -> Option<usize> {
    let pages = bytes.div_ceil(PAGE);
    let old = wasm32::memory_grow(0, pages);
    if old == usize::MAX {
        None
    } else {
        Some(old * PAGE)
    }
}

/// Reserves the screen and the heap. Returns the framebuffer address, or 0 if the browser
/// could not give that much memory.
#[no_mangle]
pub extern "C" fn orbyt_web_prepare(width: u32, height: u32, heap_mb: u32, vcpus: u32) -> u32 {
    let (w, h) = (width.clamp(320, 3840) as usize, height.clamp(240, 2160) as usize);
    let fb_bytes = w * h * 4;
    let Some(fb) = grow(fb_bytes) else { return 0 };
    let heap_bytes = (heap_mb.clamp(48, 3072) as usize) * 1024 * 1024;
    let Some(heap) = grow(heap_bytes) else { return 0 };
    orbyt_kernel::web::set_vcpus(vcpus as u8);
    unsafe {
        let bi = &mut *core::ptr::addr_of_mut!(BOOT_INFO);
        bi.framebuffer.base = fb as u64;
        bi.framebuffer.size = fb_bytes;
        bi.framebuffer.width = w;
        bi.framebuffer.height = h;
        bi.framebuffer.stride = w;
        bi.framebuffer.pixel_format = PixelFormat::Rgbx;
        bi.heap_base = heap as u64;
        bi.heap_size = heap_bytes;
        bi.total_ram_bytes = heap_bytes as u64;
    }
    fb as u32
}

/// Starts OrbytOS. Never returns.
#[no_mangle]
pub extern "C" fn orbyt_web_run() {
    // The shadow stack sits below the data, growing down from here: register it so deep
    // recursion stops cleanly (see `stackguard`).
    let top = orbyt_kernel::stackguard::current_sp() + 4096;
    let size: u64 = 16 * 1024 * 1024 - 256 * 1024;
    if top > size {
        unsafe { orbyt_kernel::stackguard::init(top - size, top) };
    }
    let bi: &'static BootInfo = unsafe { &*core::ptr::addr_of!(BOOT_INFO) };
    orbyt_kernel::init_web(bi);
    orbyt_ui::run(bi)
}

/// Entry point of a background thread's worker (see `orbyt_kernel::thread`). Never returns.
#[no_mangle]
pub extern "C" fn orbyt_web_thread_main(job: u32) {
    unsafe { orbyt_kernel::thread::run_job(job) }
}
