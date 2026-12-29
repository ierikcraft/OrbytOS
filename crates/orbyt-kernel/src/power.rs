#[cfg(not(target_arch = "wasm32"))]
use core::arch::asm;

use crate::io::{cli, hlt, inb, outb, outw};
use crate::serial_println;

#[cfg(target_arch = "wasm32")]
pub fn shutdown() -> ! {
    serial_println!("[POWER] Apagando el equipo en la nube...");
    crate::render_poweroff_banner();
    crate::web::power(0)
}

#[cfg(target_arch = "wasm32")]
pub fn reboot() -> ! {
    serial_println!("[POWER] Reiniciando el equipo en la nube...");
    crate::web::power(1)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn shutdown() -> ! {
    serial_println!("[POWER] Initiating ACPI power off...");
    // Switched off on purpose: it did not hang.
    if crate::io::interrupts_enabled() {
        crate::guard::passed();
        let _ = crate::save_diagnostics();
    }
    unsafe { cli() };
    // Real machines (and VMs): S5 through the FADT PM1 control registers.
    crate::acpi::power_off();
    unsafe {
        // Last resort, emulator-specific ports (only reached when ACPI failed).
        outw(0x4004, 0x3400); // VirtualBox
        outw(0x604, 0x2000); // QEMU PIIX4
        outw(0xB004, 0x2000); // Bochs / old QEMU
    }

    crate::render_poweroff_banner();
    loop {
        unsafe {
            cli();
            hlt();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spin(n: u32) {
    for _ in 0..n {
        core::hint::spin_loop();
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn reboot() -> ! {
    serial_println!("[POWER] Initiating system reboot...");
    if crate::io::interrupts_enabled() {
        crate::guard::passed();
        let _ = crate::save_diagnostics();
    }
    unsafe { cli() };
    // 1. ACPI reset register (what modern firmware expects).
    crate::acpi::reset();
    unsafe {
        // 2. PCI reset control register 0xCF9 (Intel/AMD chipsets): soft, then full reset.
        outb(0xCF9, 0x02);
        spin(100_000);
        outb(0xCF9, 0x06);
        spin(20_000_000);
        outb(0xCF9, 0x0E);
        spin(20_000_000);

        // 3. 8042 keyboard controller CPU reset pulse (only if it exists).
        if crate::acpi::info().has_8042 && inb(0x64) != 0xFF {
            for _ in 0..10_000 {
                if (inb(0x64) & 0x02) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            outb(0x64, 0xFE);
            spin(20_000_000);
        }

        // 4. Load a null IDT and trigger a triple fault.
        #[repr(C, packed)]
        struct NullIdtr(u16, u64);
        let null_idtr = NullIdtr(0, 0);
        asm!("lidt [{}]; int3", in(reg) &null_idtr, options(noreturn));
    }
}
