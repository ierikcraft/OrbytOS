#![no_std]
#![no_main]

mod trial;
mod uefi;

use core::arch::asm;
use core::ffi::c_void;
use core::ptr;

use orbyt_gfx::PixelFormat;
use orbyt_kernel::boot_info::{BootInfo, FramebufferInfo, MemoryRegion, MAX_MEMORY_REGIONS, MAX_OTHER_SCREENS};
use orbyt_kernel::io::{cli, hlt};
use orbyt_kernel::{serial, serial_println};

use crate::uefi::{
    BootServices, ConfigurationTable, GopModeInfo, GraphicsOutputProtocol, Handle, MemoryDescriptor, Status,
    SystemTable, EFI_BOOT_SERVICES_SIGNATURE, EFI_CONVENTIONAL_MEMORY, EFI_SUCCESS,
    ACPI_10_TABLE_GUID, ACPI_20_TABLE_GUID, GRAPHICS_OUTPUT_PROTOCOL_GUID,
};

/// Upper bound for the kernel heap. Modern web pages (github.com…) need hundreds of MiB
/// for their DOM, styles and scripts; the old 64 MiB ran out and panicked. Saved files and
/// Linux programs (Soli) live in the heap too, so it takes all the RAM of its region.
const TARGET_HEAP_BYTES: usize = 3584 * 1024 * 1024;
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

/// Picks the screen mode. The firmware boots in the panel's native resolution, and any
/// other mode is scaled by the panel, which squashes or stretches the image when the aspect
/// ratio differs (1280x800 on a 1920x1080 laptop). So: keep the native mode, unless it is
/// so large (4K) that drawing gets slow; then the largest mode with the same aspect ratio
/// up to 1920 wide. `modes` holds (mode number, width, height, pixel format).
fn choose_mode(modes: &[(u32, u32, u32, u32)], current: u32) -> u32 {
    let ok = |m: &&(u32, u32, u32, u32)| m.3 <= 2 && m.1 >= 640 && m.2 >= 480;
    let cur = modes.iter().filter(ok).find(|m| m.0 == current).copied();
    let largest = modes.iter().filter(ok).max_by_key(|m| m.1 as u64 * m.2 as u64).copied();
    // Native: the firmware's mode, unless it left a small fallback mode (< 1024 wide).
    let native = match (cur, largest) {
        (Some(c), _) if c.1 >= 1024 => c,
        (_, Some(l)) => l,
        (Some(c), None) => c,
        (None, None) => return current,
    };
    if native.1 <= 2560 {
        return native.0;
    }
    let same_aspect = |m: &&(u32, u32, u32, u32)| m.1 as u64 * native.2 as u64 == m.2 as u64 * native.1 as u64;
    modes
        .iter()
        .filter(ok)
        .filter(same_aspect)
        .filter(|m| m.1 <= 1920)
        .max_by_key(|m| m.1)
        .or_else(|| modes.iter().filter(ok).filter(|m| m.1 <= 2560).max_by_key(|m| m.1 as u64 * m.2 as u64))
        .map(|m| m.0)
        .unwrap_or(native.0)
}

/// Whether a screen gives direct access to its pixels (some only offer copy operations).
unsafe fn drawable(gop: *mut c_void) -> bool {
    if gop.is_null() {
        return false;
    }
    let mode = (*(gop as *mut GraphicsOutputProtocol)).mode;
    !mode.is_null() && (*mode).frame_buffer_base != 0 && !(*mode).info.is_null() && (*(*mode).info).pixel_format <= 2
}

/// Handles found by the last `find_handles` (in .bss: the list may be long).
static mut HANDLES: [Handle; 512] = [ptr::null_mut(); 512];

unsafe fn find_handles(bs: &BootServices, guid: &uefi::Guid) -> &'static [Handle] {
    let all = &mut *(&raw mut HANDLES);
    let mut size = core::mem::size_of_val(all);
    match (bs.locate_handle)(2, guid, ptr::null(), &mut size, all.as_mut_ptr()) {
        EFI_SUCCESS => &all[..(size / core::mem::size_of::<Handle>()).min(all.len())],
        _ => &[],
    }
}

/// The screens that can be drawn on, each once, and how many there are.
unsafe fn find_screens(bs: &BootServices) -> ([*mut GraphicsOutputProtocol; 16], usize) {
    let mut out = [ptr::null_mut(); 16];
    let mut n = 0;
    for &h in find_handles(bs, &GRAPHICS_OUTPUT_PROTOCOL_GUID) {
        let mut p: *mut c_void = ptr::null_mut();
        if (bs.handle_protocol)(h, &GRAPHICS_OUTPUT_PROTOCOL_GUID, &mut p) != EFI_SUCCESS || !drawable(p) {
            continue;
        }
        let gop = p as *mut GraphicsOutputProtocol;
        let base = |g: *mut GraphicsOutputProtocol| (*(*g).mode).frame_buffer_base;
        if n < out.len() && !out[..n].iter().any(|&g| base(g) == base(gop)) {
            out[n] = gop;
            n += 1;
        }
    }
    (out, n)
}

/// To start faster, some PCs only wake the graphics card of their own screen; the HDMI socket
/// may belong to the other one. If there are more cards than screens, wakes them all.
unsafe fn wake_graphics(bs: &BootServices) {
    let mut cards: [Handle; 8] = [ptr::null_mut(); 8];
    let mut n = 0;
    for &h in find_handles(bs, &uefi::PCI_IO_PROTOCOL_GUID) {
        let mut p: *mut c_void = ptr::null_mut();
        if (bs.handle_protocol)(h, &uefi::PCI_IO_PROTOCOL_GUID, &mut p) != EFI_SUCCESS || p.is_null() {
            continue;
        }
        let pci = p as *mut uefi::PciIoProtocol;
        let mut class = 0u32;
        if ((*pci).config_read)(pci, 2, 8, 1, (&raw mut class).cast()) == EFI_SUCCESS && class >> 24 == 3 && n < cards.len() {
            cards[n] = h;
            n += 1;
        }
    }
    let before = find_screens(bs).1;
    if n > before {
        for &h in &cards[..n] {
            let _ = (bs.connect_controller)(h, ptr::null(), ptr::null(), 1);
        }
        serial_println!("[BOOT] {} graficas y {} pantalla(s); tras despertarlas, {}", n, before, find_screens(bs).1);
    }
}

/// The main screen: the console's if it can be drawn on, else the first of the largest.
unsafe fn find_gop(st: &SystemTable, bs: &BootServices, first: *mut c_void) -> *mut c_void {
    let mut p: *mut c_void = ptr::null_mut();
    if !st.console_out_handle.is_null()
        && (bs.handle_protocol)(st.console_out_handle, &GRAPHICS_OUTPUT_PROTOCOL_GUID, &mut p) == EFI_SUCCESS
        && drawable(p)
    {
        return p;
    }
    let (mut best, mut area) = (first, 0u64);
    let (all, n) = find_screens(bs);
    for &g in &all[..n] {
        let i = &*(*(*g).mode).info;
        let a = i.horizontal_resolution as u64 * i.vertical_resolution as u64;
        if a > area {
            (best, area) = (g.cast(), a);
        }
    }
    best
}

/// Puts a screen in its best mode, or in the one of size `like` if it has it.
unsafe fn set_best_mode(gop: *mut GraphicsOutputProtocol, like: Option<(u32, u32)>) {
    let g = &mut *gop;
    let (max, current) = ((*g.mode).max_mode, (*g.mode).mode);
    // Up to 128 modes, in a stack array (no allocator before ExitBootServices).
    let mut modes = [(0u32, 0u32, 0u32, 0u32); 128];
    let mut n = 0usize;
    for m in 0..max.min(128) {
        let mut info_size: usize = 0;
        let mut info_ptr: *mut GopModeInfo = ptr::null_mut();
        if (g.query_mode)(gop, m, &mut info_size, &mut info_ptr) == EFI_SUCCESS && !info_ptr.is_null() {
            let info = &*info_ptr;
            modes[n] = (m, info.horizontal_resolution, info.vertical_resolution, info.pixel_format);
            n += 1;
        }
    }
    let modes = &modes[..n];
    let same = like.and_then(|(w, h)| modes.iter().find(|m| m.1 == w && m.2 == h && m.3 <= 2));
    let best = same.map_or_else(|| choose_mode(modes, current), |m| m.0);
    if let Some(c) = modes.iter().find(|m| m.0 == current) {
        serial_println!("[BOOT] GOP: {} modos, el firmware estaba en {}x{}", n, c.1, c.2);
    }
    if best != current {
        let st = (g.set_mode)(gop, best);
        if st != EFI_SUCCESS {
            serial_println!("[BOOT][WARN] GOP SetMode({}) failed: {:#x}", best, st);
        }
    }
}

unsafe fn describe_screen(gop: *mut GraphicsOutputProtocol) -> FramebufferInfo {
    let mode = &*(*gop).mode;
    let info = &*mode.info;
    // Format 2 describes itself with masks: red in the low byte is RGB.
    let rgb = info.pixel_format == 0 || (info.pixel_format == 2 && info.pixel_information[0] == 0xFF);
    FramebufferInfo {
        base: mode.frame_buffer_base,
        size: mode.frame_buffer_size,
        width: info.horizontal_resolution as usize,
        height: info.vertical_resolution as usize,
        stride: info.pixels_per_scan_line as usize,
        pixel_format: if rgb { PixelFormat::Rgbx } else { PixelFormat::Bgrx },
    }
}

/// No graphics to draw on: says so with the firmware's own letters instead of a black screen.
unsafe fn no_screen(st: &SystemTable) -> ! {
    const TEXT: &str = "\r\nOrbytOS no puede usar la pantalla de este PC.\r\nEn la BIOS, desactiva \"CSM\" o \"Legacy\" y conecta la pantalla a la otra salida de video.\r\n";
    if !st.con_out.is_null() {
        // Its second function writes a UTF-16 text.
        let write = *(st.con_out as *const usize).add(1);
        let write: extern "efiapi" fn(*mut c_void, *const u16) -> Status = core::mem::transmute(write);
        for b in TEXT.bytes() {
            let c = [b as u16, 0];
            write(st.con_out, c.as_ptr());
        }
    }
    halt_forever()
}

unsafe fn setup_gop(st: &SystemTable, bs: &BootServices) {
    wake_graphics(bs);
    let mut gop_ptr: *mut c_void = ptr::null_mut();
    let status = (bs.locate_protocol)(
        &GRAPHICS_OUTPUT_PROTOCOL_GUID,
        ptr::null_mut(),
        &mut gop_ptr,
    );
    if status != EFI_SUCCESS || gop_ptr.is_null() {
        serial_println!("[BOOT][ERR] LocateProtocol(GOP) failed: {:#x}", status);
        no_screen(st);
    }

    let gop = find_gop(st, bs, gop_ptr) as *mut GraphicsOutputProtocol;
    set_best_mode(gop, None);
    if !drawable(gop.cast()) {
        serial_println!("[BOOT][ERR] Ninguna pantalla deja escribir en su memoria");
        no_screen(st);
    }
    let main = describe_screen(gop);

    let boot_info = &mut *(&raw mut BOOT_INFO);
    let (all, n) = find_screens(bs);
    for &g in &all[..n] {
        if (*(*g).mode).frame_buffer_base == main.base || boot_info.other_count == MAX_OTHER_SCREENS {
            continue;
        }
        set_best_mode(g, Some((main.width as u32, main.height as u32)));
        let s = describe_screen(g);
        if s.base == 0 || s.base == main.base || s.width < 320 || s.height < 200 {
            continue;
        }
        serial_println!("[BOOT] Otra pantalla: {}x{} (stride={}, fb={:#x})", s.width, s.height, s.stride, s.base);
        boot_info.others[boot_info.other_count] = s;
        boot_info.other_count += 1;
    }
    // Again: changing another screen of the same card may have moved it.
    boot_info.framebuffer = describe_screen(gop);
    if option_env!("ORBYT_SCREEN_TEST").is_some() {
        // Test builds: a corner of the screen plays the second one.
        let f = boot_info.framebuffer;
        boot_info.others[0] = FramebufferInfo {
            base: f.base + ((f.height / 2 * f.stride + f.width / 2) * 4) as u64,
            width: f.width / 2,
            height: f.height / 2,
            ..f
        };
        boot_info.other_count = 1;
    }
    let f = &boot_info.framebuffer;
    serial_println!(
        "[BOOT] Pantalla principal: {}x{} (stride={}, fmt={:?}, fb={:#x})",
        f.width, f.height, f.stride, f.pixel_format, f.base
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

/// The partition this image was loaded from: its GUID (zeros if unknown), and if it is on USB.
unsafe fn boot_partition(image: Handle, bs: &BootServices) -> ([u8; 16], bool) {
    let mut out = ([0u8; 16], false);
    // A previous system started by an update (`trial`) comes from memory: its parent knows.
    let mut image = image;
    let mut device = ptr::null_mut();
    for _ in 0..4 {
        let mut p: *mut c_void = ptr::null_mut();
        if image.is_null() || (bs.handle_protocol)(image, &uefi::LOADED_IMAGE_PROTOCOL_GUID, &mut p) != EFI_SUCCESS || p.is_null() {
            return out;
        }
        let li = &*(p as *const uefi::LoadedImageProtocol);
        device = li.device_handle;
        if !device.is_null() {
            break;
        }
        image = li.parent_handle;
    }
    let mut p: *mut c_void = ptr::null_mut();
    if device.is_null() || (bs.handle_protocol)(device, &uefi::DEVICE_PATH_PROTOCOL_GUID, &mut p) != EFI_SUCCESS {
        return out;
    }
    let mut node = p as *const u8;
    for _ in 0..64 {
        if node.is_null() {
            break;
        }
        let len = u16::from_le_bytes([*node.add(2), *node.add(3)]) as usize;
        match (*node, *node.add(1)) {
            (0x7F, _) => break,
            // USB port, class or name.
            (3, 5 | 15 | 16) => out.1 = true,
            // Hard disk partition signed by a GUID.
            (4, 1) if len >= 42 && *node.add(41) == 2 => ptr::copy_nonoverlapping(node.add(24), out.0.as_mut_ptr(), 16),
            _ => {}
        }
        if len < 4 {
            break;
        }
        node = node.add(len);
    }
    out
}

/// What the loader for PCs without UEFI (tools/bios/loader.c) found out.
#[repr(C)]
struct BiosInfo {
    fb: u64,
    width: u32,
    height: u32,
    stride: u32,
    rgb: u32,
    rsdp: u64,
    /// Free memory, as UEFI's memory map.
    map: u64,
    map_bytes: u32,
    region_bytes: u32,
    /// GUID of the boot partition (only with BIOS_MAGIC_2).
    part: [u8; 16],
}

/// The loader passes this instead of an image handle.
const BIOS_MAGIC: usize = 0x4F52_4253;
/// The loader from December 2026 on: it also gives the boot partition.
const BIOS_MAGIC_2: usize = 0x4F52_4254;

unsafe fn bios_start(b: *const BiosInfo, has_part: bool) -> ! {
    let bi = &mut *(&raw mut BOOT_INFO);
    if has_part {
        bi.boot_part = (*b).part;
    }
    let b = &*b;
    bi.framebuffer.base = b.fb;
    bi.framebuffer.width = b.width as usize;
    bi.framebuffer.height = b.height as usize;
    bi.framebuffer.stride = b.stride as usize;
    bi.framebuffer.size = b.stride as usize * b.height as usize * 4;
    bi.framebuffer.pixel_format = if b.rgb != 0 { PixelFormat::Rgbx } else { PixelFormat::Bgrx };
    bi.acpi_rsdp = b.rsdp;
    let bytes = (b.map_bytes as usize).min(core::mem::size_of::<[u8; 65536]>());
    ptr::copy_nonoverlapping(b.map as *const u8, (&raw mut MEM_MAP_BUF).cast::<u8>(), bytes);
    parse_memory_map(bytes, b.region_bytes as usize);
    serial_println!("[BOOT] Arranque por BIOS o UEFI de 32 bits: pantalla {}x{} en {:#x}, ACPI {:#x}", b.width, b.height, b.fb, b.rsdp);
    run_kernel()
}

/// Leaves the loader's stack behind and starts the system.
unsafe fn run_kernel() -> ! {
    let bi = &*(&raw const BOOT_INFO);
    serial_println!(
        "[BOOT] Memoria: heap={:#x}..{:#x}, RAM={} MiB",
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
        in("rdi") &raw const BOOT_INFO,
        entry = sym kernel_entry,
        options(noreturn)
    );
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
    if matches!(image_handle as usize, BIOS_MAGIC | BIOS_MAGIC_2) {
        unsafe { bios_start(system_table as *const BiosInfo, image_handle as usize == BIOS_MAGIC_2) }
    }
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

        // An update that keeps failing gives way to the previous system here.
        let starts = trial::check(image_handle, bs);

        let bi = &mut *(&raw mut BOOT_INFO);
        bi.starts = starts;
        (bi.boot_part, bi.boot_usb) = boot_partition(image_handle, bs);
        bi.efi_runtime = st.runtime_services as u64;

        setup_gop(st, bs);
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

        serial_println!("[BOOT] ExitBootServices OK");
        run_kernel()
    }
}
