#![no_std]
#![no_main]

mod uefi;

use core::arch::asm;
use core::ffi::c_void;
use core::ptr;

use orbyt_gfx::PixelFormat;
use orbyt_kernel::boot_info::{BootInfo, MemoryRegion, MAX_MEMORY_REGIONS};
use orbyt_kernel::io::{cli, hlt};
use orbyt_kernel::{serial, serial_println};

use crate::uefi::{
    BootServices, ConfigurationTable, GopModeInfo, GraphicsOutputProtocol, Handle, MemoryDescriptor, Status,
    SystemTable, EFI_BOOT_SERVICES_SIGNATURE, EFI_CONVENTIONAL_MEMORY, EFI_SUCCESS,
    ACPI_10_TABLE_GUID, ACPI_20_TABLE_GUID, GRAPHICS_OUTPUT_PROTOCOL_GUID,
};

/// Upper bound for the kernel heap. Modern web pages (github.com…) need hundreds of MiB
/// for their DOM, styles and scripts; the old 64 MiB ran out and panicked.
const TARGET_HEAP_BYTES: usize = 1536 * 1024 * 1024;
const ONE_MIB: u64 = 1024 * 1024;
const FOUR_GIB: u64 = 0x1_0000_0000;
/// Smallest heap worth keeping below 4 GiB instead of using a bigger region above it.
const MIN_LOW_HEAP_BYTES: u64 = 32 * 1024 * 1024;

// Stored in .bss (never on the stack) to avoid UEFI __chkstk probes
static mut MEM_MAP_BUF: [u8; 65536] = [0u8; 65536];
static mut BOOT_INFO: BootInfo = BootInfo::empty();

/// 8 MiB: complex web pages and scripts recurse deeply (the old 256 KiB overflowed on
/// sites like github.com and reset the machine). See `orbyt_kernel::stackguard`.
const KERNEL_STACK_BYTES: usize = 8 * 1024 * 1024;
#[repr(C, align(16))]
struct KernelStack([u8; KERNEL_STACK_BYTES]);
static mut KERNEL_STACK: KernelStack = KernelStack([0u8; KERNEL_STACK_BYTES]);

fn halt_forever() -> ! {
    loop {
        unsafe {
            cli();
            hlt();
        }
    }
}

fn score_mode(w: u32, h: u32, fmt: u32) -> i32 {
    if fmt != 0 && fmt != 1 {
        return -1;
    }
    if w == 1280 && h == 800 {
        return 1000;
    }
    if w == 1280 && h == 720 {
        return 900;
    }
    if w == 1024 && h == 768 {
        return 800;
    }
    if w >= 1024 && w <= 1920 && h >= 720 && h <= 1200 {
        return 500 + ((w as i32) / 16);
    }
    if w >= 800 && h >= 600 {
        return 100;
    }
    0
}

unsafe fn setup_gop(bs: &BootServices) {
    let mut gop_ptr: *mut c_void = ptr::null_mut();
    let status = (bs.locate_protocol)(
        &GRAPHICS_OUTPUT_PROTOCOL_GUID,
        ptr::null_mut(),
        &mut gop_ptr,
    );
    if status != EFI_SUCCESS || gop_ptr.is_null() {
        serial_println!("[BOOT][ERR] LocateProtocol(GOP) failed: {:#x}", status);
        halt_forever();
    }

    let gop = &mut *(gop_ptr as *mut GraphicsOutputProtocol);
    let mode = &*gop.mode;

    let mut best_mode = mode.mode;
    let mut best_score = -1i32;

    for m in 0..mode.max_mode {
        let mut info_size: usize = 0;
        let mut info_ptr: *mut GopModeInfo = ptr::null_mut();
        if (gop.query_mode)(gop, m, &mut info_size, &mut info_ptr) == EFI_SUCCESS && !info_ptr.is_null() {
            let info = &*info_ptr;
            let sc = score_mode(
                info.horizontal_resolution,
                info.vertical_resolution,
                info.pixel_format,
            );
            if sc > best_score {
                best_score = sc;
                best_mode = m;
            }
        }
    }

    if best_mode != mode.mode {
        let st = (gop.set_mode)(gop, best_mode);
        if st != EFI_SUCCESS {
            serial_println!("[BOOT][WARN] GOP SetMode({}) failed: {:#x}", best_mode, st);
        }
    }

    let cur_mode = &*gop.mode;
    let cur_info = &*cur_mode.info;
    let pixel_format = if cur_info.pixel_format == 0 {
        PixelFormat::Rgbx
    } else {
        PixelFormat::Bgrx
    };

    let boot_info = &mut *(&raw mut BOOT_INFO);
    boot_info.framebuffer.base = cur_mode.frame_buffer_base;
    boot_info.framebuffer.size = cur_mode.frame_buffer_size;
    boot_info.framebuffer.width = cur_info.horizontal_resolution as usize;
    boot_info.framebuffer.height = cur_info.vertical_resolution as usize;
    boot_info.framebuffer.stride = cur_info.pixels_per_scan_line as usize;
    boot_info.framebuffer.pixel_format = pixel_format;

    serial_println!(
        "[BOOT] GOP mode #{} selected: {}x{} (stride={}, fmt={:?}, fb={:#x})",
        cur_mode.mode,
        boot_info.framebuffer.width,
        boot_info.framebuffer.height,
        boot_info.framebuffer.stride,
        pixel_format,
        boot_info.framebuffer.base
    );
}

/// Records the ACPI RSDP the firmware publishes (ACPI 2.0+ preferred), for power-off,
/// reset and the HPET timer on real machines.
unsafe fn find_acpi_rsdp(st: &SystemTable) {
    if st.configuration_table.is_null() {
        return;
    }
    let tables = st.configuration_table as *const ConfigurationTable;
    let mut v1 = 0u64;
    let mut v2 = 0u64;
    for i in 0..st.number_of_table_entries {
        let t = &*tables.add(i);
        if t.vendor_guid.same(&ACPI_20_TABLE_GUID) {
            v2 = t.vendor_table as u64;
        } else if t.vendor_guid.same(&ACPI_10_TABLE_GUID) {
            v1 = t.vendor_table as u64;
        }
    }
    let rsdp = if v2 != 0 { v2 } else { v1 };
    (*(&raw mut BOOT_INFO)).acpi_rsdp = rsdp;
    serial_println!("[BOOT] ACPI RSDP {:#x}", rsdp);
}

unsafe fn parse_memory_map(map_size: usize, desc_size: usize) {
    let mut total_ram: u64 = 0;
    let mut best_base: u64 = 0;
    let mut best_len: u64 = 0;
    // Largest piece of RAM that lies entirely below 4 GiB. Devices that only do 32-bit DMA
    // (AHCI persistence, the VirtualBox VMMDev mouse) need their buffers there, and those
    // buffers come from the heap. With >3-4 GiB of RAM the largest region usually sits above
    // 4 GiB, so picking it blindly broke disk persistence (Setup on every boot).
    let mut low_base: u64 = 0;
    let mut low_len: u64 = 0;
    let mut count: usize = 0;

    let buf_ptr = (&raw const MEM_MAP_BUF).cast::<u8>();
    let boot_info = &mut *(&raw mut BOOT_INFO);

    let mut off = 0usize;
    while off + desc_size <= map_size {
        let desc = &*(buf_ptr.add(off) as *const MemoryDescriptor);
        off += desc_size;

        let byte_len = desc.number_of_pages.saturating_mul(4096);
        if desc.ty == EFI_CONVENTIONAL_MEMORY && byte_len > 0 {
            total_ram = total_ram.saturating_add(byte_len);

            if desc.physical_start < ONE_MIB {
                // Low memory: keep one free page for the secondary-CPU start-up code.
                let start = (desc.physical_start.max(0x1000) + 0xFFF) & !0xFFF;
                let end = desc.physical_start.saturating_add(byte_len).min(ONE_MIB);
                if start + 4096 <= end {
                    boot_info.ap_trampoline_page = start;
                }
            }
            if desc.physical_start >= ONE_MIB {
                if count < MAX_MEMORY_REGIONS {
                    boot_info.regions[count] = MemoryRegion {
                        base: desc.physical_start,
                        length: byte_len,
                    };
                    count += 1;
                }
                if byte_len > best_len {
                    best_len = byte_len;
                    best_base = desc.physical_start;
                }
                if desc.physical_start < FOUR_GIB {
                    let end = desc.physical_start.saturating_add(byte_len).min(FOUR_GIB);
                    let len_below = end - desc.physical_start;
                    if len_below > low_len {
                        low_len = len_below;
                        low_base = desc.physical_start;
                    }
                }
            }
        }
    }

    boot_info.region_count = count;
    boot_info.total_ram_bytes = total_ram;

    // Prefer RAM below 4 GiB whenever it can hold a useful heap; fall back to high memory
    // only on machines with almost nothing below 4 GiB.
    if low_len >= MIN_LOW_HEAP_BYTES + 2 * ONE_MIB {
        best_base = low_base;
        best_len = low_len;
    }

    if best_len > 2 * ONE_MIB {
        let usable_base = best_base + ONE_MIB;
        let usable_len = (best_len - 2 * ONE_MIB).min(TARGET_HEAP_BYTES as u64) as usize;
        boot_info.heap_base = usable_base;
        boot_info.heap_size = usable_len;
    } else {
        boot_info.heap_base = best_base;
        boot_info.heap_size = best_len as usize;
    }
}

#[no_mangle]
pub extern "sysv64" fn kernel_entry(boot_info: &'static BootInfo) -> ! {
    unsafe {
        let bottom = (&raw const KERNEL_STACK.0) as u64;
        orbyt_kernel::stackguard::init(bottom, bottom + KERNEL_STACK_BYTES as u64);
    }
    orbyt_kernel::init(boot_info);
    orbyt_ui::run(boot_info);
}

#[no_mangle]
pub extern "efiapi" fn efi_main(image_handle: Handle, system_table: *mut SystemTable) -> Status {
    serial::init();
    serial_println!("[BOOT] OrbytOS UEFI entry");

    if system_table.is_null() {
        serial_println!("[BOOT][ERR] Null SystemTable");
        halt_forever();
    }

    unsafe {
        let st = &*system_table;
        if st.boot_services.is_null() {
            serial_println!("[BOOT][ERR] Null BootServices");
            halt_forever();
        }
        let bs = &*st.boot_services;
        if bs.hdr.signature != EFI_BOOT_SERVICES_SIGNATURE {
            serial_println!(
                "[BOOT][ERR] Bad BootServices signature: {:#x}",
                bs.hdr.signature
            );
            halt_forever();
        }

        // Disable UEFI 5-minute watchdog timer
        let _ = (bs.set_watchdog_timer)(0, 0, 0, ptr::null());

        setup_gop(bs);
        find_acpi_rsdp(st);

        let map_buf_ptr = (&raw mut MEM_MAP_BUF).cast::<u8>();
        let map_buf_len = core::mem::size_of::<[u8; 65536]>();

        // ExitBootServices retry loop (no allocations or firmware prints between get_memory_map and exit)
        let mut exited = false;
        for _ in 0..5 {
            let mut map_size = map_buf_len;
            let mut map_key: usize = 0;
            let mut desc_size: usize = 0;
            let mut desc_ver: u32 = 0;

            let mm_status = (bs.get_memory_map)(
                &mut map_size,
                map_buf_ptr,
                &mut map_key,
                &mut desc_size,
                &mut desc_ver,
            );
            if mm_status != EFI_SUCCESS {
                serial_println!("[BOOT][ERR] GetMemoryMap failed: {:#x}", mm_status);
                halt_forever();
            }

            parse_memory_map(map_size, desc_size);

            if (bs.exit_boot_services)(image_handle, map_key) == EFI_SUCCESS {
                exited = true;
                break;
            }
        }

        if !exited {
            serial_println!("[BOOT][ERR] ExitBootServices failed after retries");
            halt_forever();
        }

        let boot_info_ptr = &raw const BOOT_INFO;
        let bi = &*boot_info_ptr;
        serial_println!(
            "[BOOT] ExitBootServices OK (heap={:#x}..{:#x}, RAM={} MiB)",
            bi.heap_base,
            bi.heap_base + bi.heap_size as u64,
            bi.total_ram_bytes / ONE_MIB
        );

        let stack_top = (&raw const KERNEL_STACK.0 as u64) + KERNEL_STACK_BYTES as u64;
        asm!(
            "cli",
            "mov rsp, {stack_top}",
            "call {entry}",
            stack_top = in(reg) stack_top,
            in("rdi") boot_info_ptr,
            entry = sym kernel_entry,
            options(noreturn)
        );
    }
}
