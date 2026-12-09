#![no_std]

extern crate alloc;

pub mod acpi;
pub mod ahci;
pub mod boot_info;
pub mod fs;
pub mod gdt;
pub mod hda;
pub mod hpet;
pub mod idt;
pub mod io;
pub mod memory;
pub mod net;
pub mod nvme;
pub mod paging;
pub mod pci;
pub mod persist;
pub mod pic;
pub mod power;
pub mod ps2;
pub mod random;
pub mod rtc;
pub mod serial;
pub mod smp;
pub mod stackguard;
pub mod task;
pub mod thread;
pub mod timer;
pub mod usermode;
pub mod usb;
pub mod vbox_mouse;

use alloc::format;
use alloc::string::String;
use core::fmt::Write;
use core::panic::PanicInfo;

use boot_info::BootInfo;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, PixelFormat};

static mut GLOBAL_FB_BASE: u64 = 0;
static mut GLOBAL_FB_W: usize = 0;
static mut GLOBAL_FB_H: usize = 0;
static mut GLOBAL_FB_STRIDE: usize = 0;
static mut GLOBAL_FB_FMT: PixelFormat = PixelFormat::Bgrx;

pub fn init(boot_info: &'static BootInfo) {
    unsafe {
        GLOBAL_FB_BASE = boot_info.framebuffer.base;
        GLOBAL_FB_W = boot_info.framebuffer.width;
        GLOBAL_FB_H = boot_info.framebuffer.height;
        GLOBAL_FB_STRIDE = boot_info.framebuffer.stride;
        GLOBAL_FB_FMT = boot_info.framebuffer.pixel_format;

        io::enable_sse();
        serial::init();
        serial_println!("[KERNEL] OrbytOS 1.0 (Aether) kernel booting...");

        gdt::init();
        serial_println!("[OK] GDT + TSS (IST1 double-fault stack) initialized");

        idt::init();
        serial_println!("[OK] IDT (256 vectors + SysV64 ISR stubs) initialized");

        memory::init(
            boot_info.heap_base,
            boot_info.heap_size,
            boot_info.total_ram_bytes,
        );
        serial_println!(
            "[OK] Heap allocator initialized ({} MiB heap, {} MiB RAM)",
            boot_info.heap_size / (1024 * 1024),
            boot_info.total_ram_bytes / (1024 * 1024)
        );

        paging::init();
        paging::protect_kernel(stackguard::kernel_bottom());
        usermode::init();

        acpi::init(boot_info.acpi_rsdp);
        hpet::init(acpi::info().hpet_base);

        pic::init();
        timer::init();
        serial_println!("[OK] 8259A PIC + 8254 PIT (250 Hz) initialized");

        io::init_cpu_info();
        let cpu = io::cpu_info();
        serial_println!("[OK] CPUID: {} ({} threads)", cpu.brand_str(), cpu.logical_cores);

        pci::scan();
        let devs = pci::devices();
        serial_println!("[OK] PCI bus scan complete ({} devices)", devs.len());

        if let Some((abar, port)) = ahci::init() {
            serial_println!("[OK] AHCI SATA disk ready (ABAR 0x{:x}, port {})", abar, port);
        } else {
            serial_println!("[WARN] No active AHCI SATA controller found");
        }

        if net::init() {
            let mac = net::e1000::mac_addr();
            let (_, _, dev_id, base) = net::e1000::stats();
            serial_println!(
                "[OK] Red: {} ([{:04x}:{:04x}] MAC {}, base 0x{:x})",
                net::e1000::driver_name(),
                net::e1000::vendor_id(),
                dev_id,
                net::format_mac(mac),
                base
            );
        } else {
            serial_println!("[WARN] Sin tarjeta de red compatible (Intel e1000/I21x, Realtek RTL8111/8168)");
        }

        // Some machines have no 8042 at all: its status port then floats at 0xFF.
        if io::inb(0x64) == 0xFF {
            serial_println!("[INFO] Sin controlador PS/2 (8042): teclado y ratón solo por USB");
        } else {
            ps2::init(boot_info.framebuffer.width, boot_info.framebuffer.height);
            serial_println!("[OK] 8042 PS/2 keyboard & mouse initialized");
        }
        if let Some(port) = vbox_mouse::init() {
            serial_println!(
                "[OK] VirtualBox VMMDev absolute mouse enabled (port 0x{:x})",
                port
            );
        }

        let dt = rtc::read_datetime();
        serial_println!(
            "[OK] CMOS RTC: {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year,
            dt.month,
            dt.day,
            dt.hour,
            dt.minute,
            dt.second
        );

        fs::init();
        task::init();
        seed_system_files(boot_info);
        serial_println!("[OK] OrbytFS mounted & kernel task table ready");

        io::sti();
        serial_println!("[OK] Hardware interrupts enabled (STI)");
        hpet::ensure_system_tick();

        smp::init(boot_info.ap_trampoline_page, io::cpu_info().logical_cores as u32);
        if !nvme::init() {
            serial_println!("[INFO] Sin disco NVMe");
        }

        if !hda::init() {
            serial_println!("[INFO] Sin audio HDA");
        }

        usb::init();
        if usb::controller_present() {
            serial_println!(
                "[OK] USB xHCI listo ({})",
                if usb::camera::present() { "webcam UVC conectada" } else { "sin webcam" }
            );
        }

        if net::is_ready() {
            if let Some(cfg) = net::dhcp_acquire(3500) {
                serial_println!(
                    "[OK] DHCP: IP {} / {} gw {} dns {}",
                    net::format_ip(cfg.ip),
                    net::format_ip(cfg.mask),
                    net::format_ip(cfg.gateway),
                    net::format_ip(cfg.dns),
                );
            } else {
                serial_println!(
                    "[WARN] DHCP: sin respuesta, usando fallback {}",
                    net::format_ip(net::guest_ip()),
                );
            }
            refresh_boot_log();
        }

        // Test builds only (ORBYT_TEST_POWER=off|reboot at compile time): checks ACPI
        // power-off and reset on a machine without clicking through the UI.
        match option_env!("ORBYT_TEST_POWER") {
            Some("off") => {
                serial_println!("[TEST] Apagado ACPI en 2 s");
                timer::sleep_ms(2000);
                power::shutdown();
            }
            Some("reboot") => {
                serial_println!("[TEST] Reinicio ACPI en 2 s");
                timer::sleep_ms(2000);
                power::reboot();
            }
            _ => {}
        }
    }
}

fn seed_system_files(boot_info: &BootInfo) {
    let cpu = io::cpu_info();
    let mem = memory::stats();
    let devs = pci::devices();

    let mut hw = String::new();
    let _ = writeln!(hw, "CPU Vendor: {}", cpu.vendor_str());
    let _ = writeln!(hw, "CPU Model:  {}", cpu.brand_str());
    let _ = writeln!(hw, "Hilos:      {}", cpu.logical_cores);
    let _ = writeln!(
        hw,
        "RAM Total:  {} MiB",
        mem.total_ram_bytes / (1024 * 1024)
    );
    let _ = writeln!(
        hw,
        "Pantalla:   {}x{} (stride {})",
        boot_info.framebuffer.width, boot_info.framebuffer.height, boot_info.framebuffer.stride
    );
    let _ = writeln!(hw, "\nDispositivos PCI ({}):", devs.len());
    for d in &devs {
        let _ = writeln!(
            hw,
            "  {:02x}:{:02x}.{}  [{:04x}:{:04x}]  {} - {}",
            d.bus,
            d.slot,
            d.func,
            d.vendor_id,
            d.device_id,
            d.vendor_name(),
            d.class_name()
        );
    }
    let _ = fs::write_system_file("/System/Kernel/hardware.txt", hw.as_bytes());
    refresh_boot_log();
}

pub fn refresh_boot_log() {
    let log = serial::boot_log_str();
    let _ = fs::write_system_file("/System/Kernel/boot.log", log.as_bytes());
}

/// What the crash screen shows. Every field is optional except the reason.
pub struct CrashReport<'a> {
    /// Kind of failure, e.g. "Kernel panic" or "Excepción de CPU #14 · Page Fault".
    pub kind: &'a str,
    /// Human readable reason (panic message or exception name).
    pub reason: &'a str,
    /// Source location for Rust panics ("crates/…/file.rs:12:5").
    pub location: Option<&'a str>,
    /// CPU registers captured by the exception handler.
    pub regs: &'a [(&'a str, u64)],
}

/// Back-compat wrapper used by older call sites.
pub fn render_kernel_panic_banner(name: &str, rip: u64, rsp: u64, err: u64, cr2: u64) {
    let regs = [("RIP", rip), ("RSP", rsp), ("ERR", err), ("CR2", cr2)];
    render_crash_screen(&CrashReport {
        kind: "Excepción de CPU",
        reason: name,
        location: None,
        regs: &regs,
    });
}

/// Word-wraps `text` to `max_w` pixels, keeping at most `max_lines` lines.
fn wrap_text(text: &str, style: FontStyle, max_w: i32, max_lines: usize) -> alloc::vec::Vec<String> {
    let mut lines: alloc::vec::Vec<String> = alloc::vec::Vec::new();
    for para in text.split('\n') {
        let mut cur = String::new();
        for word in para.split(' ') {
            let candidate = if cur.is_empty() {
                String::from(word)
            } else {
                format!("{} {}", cur, word)
            };
            if measure_text(&candidate, style).0 <= max_w || cur.is_empty() {
                cur = candidate;
                // Hard-break a single word that is still too long (paths, hex…).
                while measure_text(&cur, style).0 > max_w && cur.chars().count() > 1 {
                    let mut cut = String::new();
                    let mut rest = String::new();
                    for ch in cur.chars() {
                        if rest.is_empty() {
                            cut.push(ch);
                            if measure_text(&cut, style).0 > max_w {
                                cut.pop();
                                rest.push(ch);
                            }
                        } else {
                            rest.push(ch);
                        }
                    }
                    if cut.is_empty() {
                        break;
                    }
                    lines.push(cut);
                    cur = rest;
                }
            } else {
                lines.push(core::mem::take(&mut cur));
                cur = String::from(word);
            }
        }
        lines.push(cur);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            last.push('\u{2026}');
        }
    }
    lines
}

/// Draws the crash card content. With `draw == false` it only measures and returns the height.
fn layout_crash_card(canvas: &mut Canvas, ox: i32, oy: i32, card_w: i32, r: &CrashReport, draw: bool) -> i32 {
    const PAD: i32 = 40;
    let inner = card_w - PAD * 2;
    let white = Color::rgb(242, 244, 248);
    let soft = Color::rgb(160, 168, 184);
    let dim = Color::rgb(112, 120, 138);
    let accent = Color::rgb(255, 184, 76);
    let mut y = oy + PAD;

    // Icon: amber badge with an exclamation mark.
    let icon_r = 26;
    if draw {
        fill_circle_aa(canvas, ox + PAD + icon_r, y + icon_r, icon_r + 6, Color::rgb(58, 46, 30));
        fill_circle_aa(canvas, ox + PAD + icon_r, y + icon_r, icon_r, accent);
        let (ew, eh) = measure_text("!", FontStyle::Display32);
        draw_text(
            canvas,
            ox + PAD + icon_r - ew / 2,
            y + icon_r - eh / 2 - 1,
            "!",
            FontStyle::Display32,
            Color::rgb(40, 28, 10),
        );
    }
    y += icon_r * 2 + 22;

    // Title + subtitle.
    if draw {
        draw_text(canvas, ox + PAD, y, "OrbytOS couldnt load", FontStyle::Display32, white);
    }
    y += FontStyle::Display32.line_height() + 6;
    let sub = wrap_text(
        "Se ha producido un error grave y el sistema se ha detenido para proteger tus datos.",
        FontStyle::Ui14,
        inner,
        3,
    );
    for line in &sub {
        if draw {
            draw_text(canvas, ox + PAD, y, line, FontStyle::Ui14, soft);
        }
        y += FontStyle::Ui14.line_height() + 3;
    }
    y += 20;

    let divider = |canvas: &mut Canvas, y: i32| {
        if draw {
            canvas.fill_rect(ox + PAD, y, inner, 1, Color::rgb(46, 50, 62));
        }
    };
    divider(canvas, y);
    y += 22;

    // Generic labelled section.
    let section = |canvas: &mut Canvas, y: &mut i32, label: &str, text: &str, style: FontStyle, color: Color, max_lines: usize| {
        if draw {
            draw_text(canvas, ox + PAD, *y, label, FontStyle::Ui12, dim);
        }
        *y += FontStyle::Ui12.line_height() + 6;
        for line in wrap_text(text, style, inner, max_lines) {
            if draw {
                draw_text(canvas, ox + PAD, *y, &line, style, color);
            }
            *y += style.line_height() + 3;
        }
        *y += 14;
    };

    section(canvas, &mut y, "TIPO DE ERROR", r.kind, FontStyle::Ui14Bold, accent, 2);
    let reason = if r.reason.trim().is_empty() { "(sin mensaje)" } else { r.reason };
    section(canvas, &mut y, "MOTIVO", reason, FontStyle::Ui14, white, 5);
    if let Some(loc) = r.location {
        section(canvas, &mut y, "UBICACIÓN", loc, FontStyle::Mono14, soft, 2);
    }

    // Register dump in an inset panel.
    if !r.regs.is_empty() {
        if draw {
            draw_text(canvas, ox + PAD, y, "REGISTROS DE LA CPU", FontStyle::Ui12, dim);
        }
        y += FontStyle::Ui12.line_height() + 8;
        let cell_w = measure_text("RFLAGS 0x0000000000000000", FontStyle::Mono14).0 + 18;
        let cols = ((inner - 32) / cell_w).clamp(1, 3) as usize;
        let rows = (r.regs.len() + cols - 1) / cols;
        let row_h = FontStyle::Mono14.line_height() + 6;
        let box_h = rows as i32 * row_h + 28;
        if draw {
            fill_rounded_rect(canvas, ox + PAD, y, inner, box_h, 12, Color::rgb(17, 19, 26));
            stroke_rounded_rect(canvas, ox + PAD, y, inner, box_h, 12, Color::rgb(40, 44, 56));
            let label_w = measure_text("RFLAGS ", FontStyle::Mono14).0;
            for (i, (name, val)) in r.regs.iter().enumerate() {
                let col = (i / rows) as i32;
                let row = (i % rows) as i32;
                let cx = ox + PAD + 16 + col * cell_w;
                let cy = y + 14 + row * row_h;
                draw_text(canvas, cx, cy, name, FontStyle::Mono14, dim);
                let v = format!("{:#018x}", val);
                draw_text(canvas, cx + label_w, cy, &v, FontStyle::Mono14, Color::rgb(198, 206, 222));
            }
        }
        y += box_h + 20;
    }

    divider(canvas, y);
    y += 18;
    let footer = wrap_text(
        "Reinicia el equipo para volver a intentarlo. Los detalles completos se han enviado al registro serie.",
        FontStyle::Ui12,
        inner,
        3,
    );
    for line in &footer {
        if draw {
            draw_text(canvas, ox + PAD, y, line, FontStyle::Ui12, dim);
        }
        y += FontStyle::Ui12.line_height() + 3;
    }
    y += 4;
    if draw {
        draw_text(canvas, ox + PAD, y, "OrbytOS 1.0 (Aether)", FontStyle::Ui12, Color::rgb(78, 84, 100));
    }
    y += FontStyle::Ui12.line_height();

    y + PAD - oy
}

/// Full-screen "OrbytOS couldnt load" crash screen, drawn straight onto the framebuffer.
pub fn render_crash_screen(report: &CrashReport) {
    let (fb_base, w, h, stride, fmt) = unsafe {
        (
            GLOBAL_FB_BASE,
            GLOBAL_FB_W,
            GLOBAL_FB_H,
            GLOBAL_FB_STRIDE,
            GLOBAL_FB_FMT,
        )
    };
    if fb_base == 0 || w < 320 || h < 200 {
        return;
    }
    let fb = fb_base as *mut u32;

    // 1. Calm dark gradient over the whole screen (no allocation needed).
    let (top, bottom) = ((22i32, 25i32, 36i32), (8i32, 9i32, 14i32));
    unsafe {
        for row in 0..h {
            let t = row as i32 * 256 / h as i32;
            let c = Color::rgb(
                (top.0 + (bottom.0 - top.0) * t / 256) as u8,
                (top.1 + (bottom.1 - top.1) * t / 256) as u8,
                (top.2 + (bottom.2 - top.2) * t / 256) as u8,
            )
            .to_pixel(fmt);
            let row_ptr = fb.add(row * stride);
            for col in 0..w {
                *row_ptr.add(col) = c;
            }
        }
    }

    // Without a heap we can only show the background.
    if memory::stats().heap_total_bytes == 0 {
        return;
    }

    // 2. Card (measured first, then drawn over a copy of the background so corners blend).
    let card_w = 780i32.min(w as i32 - 48);
    let mut probe = Canvas::new(1, 1, fmt);
    let card_h = layout_crash_card(&mut probe, 0, 0, card_w, report, false).min(h as i32 - 24);
    const M: i32 = 24; // room for the soft shadow
    let cw = (card_w + M * 2).min(w as i32);
    let ch = (card_h + M * 2).min(h as i32);
    let x0 = ((w as i32 - cw) / 2).max(0);
    let y0 = ((h as i32 - ch) / 2).max(0);

    let mut canvas = Canvas::new(cw as usize, ch as usize, fmt);
    unsafe {
        for row in 0..ch as usize {
            core::ptr::copy_nonoverlapping(
                fb.add((y0 as usize + row) * stride + x0 as usize),
                canvas.pixels.as_mut_ptr().add(row * cw as usize),
                cw as usize,
            );
        }
    }
    for i in (1..=6).rev() {
        let s = i * 3;
        fill_rounded_rect(
            &mut canvas,
            M - s,
            M - s + 8,
            card_w + s * 2,
            card_h + s * 2,
            20 + s,
            Color::rgba(0, 0, 0, 14),
        );
    }
    fill_rounded_rect(&mut canvas, M, M, card_w, card_h, 20, Color::rgb(28, 31, 41));
    stroke_rounded_rect(&mut canvas, M, M, card_w, card_h, 20, Color::rgb(52, 57, 72));
    layout_crash_card(&mut canvas, M, M, card_w, report, true);

    unsafe {
        for row in 0..ch as usize {
            core::ptr::copy_nonoverlapping(
                canvas.pixels.as_ptr().add(row * cw as usize),
                fb.add((y0 as usize + row) * stride + x0 as usize),
                cw as usize,
            );
        }
    }
}

pub fn render_poweroff_banner() {
    let (fb_base, w, h, stride, fmt) = unsafe {
        (
            GLOBAL_FB_BASE,
            GLOBAL_FB_W,
            GLOBAL_FB_H,
            GLOBAL_FB_STRIDE,
            GLOBAL_FB_FMT,
        )
    };
    if fb_base == 0 || w < 320 || h < 200 {
        return;
    }

    if memory::stats().heap_total_bytes == 0 {
        let fb = fb_base as *mut u32;
        let red = Color::rgb(220, 50, 50).to_pixel(fmt);
        unsafe {
            for row in 0..8 {
                let row_ptr = fb.add(row * stride);
                for col in 0..w {
                    *row_ptr.add(col) = red;
                }
            }
        }
        return;
    }
    let fb = fb_base as *mut u32;
    let black = Color::BLACK.to_pixel(fmt);
    unsafe {
        for row in 0..h {
            let row_ptr = fb.add(row * stride);
            for col in 0..w {
                *row_ptr.add(col) = black;
            }
        }
    }
    let msg_w = 420i32;
    let msg_h = 90i32;
    let mut canvas = orbyt_gfx::Canvas::new(msg_w as usize, msg_h as usize, fmt);
    canvas.clear(Color::BLACK);
    draw_text(
        &mut canvas,
        36,
        22,
        "OrbytOS se ha apagado.",
        FontStyle::Ui14Bold,
        Color::WHITE,
    );
    draw_text(
        &mut canvas,
        36,
        50,
        "Ahora es seguro apagar el equipo.",
        FontStyle::Ui14,
        Color::rgb(160, 168, 180),
    );
    let cx = (w as i32 - msg_w) / 2;
    let cy = (h as i32 - msg_h) / 2;
    unsafe {
        for row in 0..msg_h as usize {
            core::ptr::copy_nonoverlapping(
                canvas.pixels.as_ptr().add(row * msg_w as usize),
                fb.add((cy as usize + row) * stride + cx as usize),
                msg_w as usize,
            );
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    use core::sync::atomic::{AtomicU32, Ordering};
    static DEPTH: AtomicU32 = AtomicU32::new(0);
    unsafe { io::cli() };
    let depth = DEPTH.fetch_add(1, Ordering::SeqCst);
    if depth > 0 {
        // A panic while handling a panic (e.g. drawing the crash screen ran out of memory):
        // log it without allocating and stop here instead of recursing forever.
        if depth < 3 {
            serial_println!("\n[KERNEL PANIC] (anidado) {}", info);
        }
        loop {
            unsafe {
                io::cli();
                io::hlt();
            }
        }
    }
    // If the heap is exhausted, give the crash screen some memory to work with.
    memory::release_emergency();
    serial_println!("\n[KERNEL PANIC] {}", info);
    let msg = format!("{}", info.message());
    let loc = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
    render_crash_screen(&CrashReport {
        kind: "Kernel panic",
        reason: &msg,
        location: loc.as_deref(),
        regs: &[],
    });
    loop {
        unsafe {
            io::cli();
            io::hlt();
        }
    }
}
