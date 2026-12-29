//! What start-up does in parallel: each slow device on a thread of its own, so nobody waits
//! for a sound card that takes 400 ms to check or for a router that does not answer.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::{net, serial_println, thread, timer};

pub const NVME: u32 = 1;
pub const USB: u32 = 2;
pub const AUDIO: u32 = 4;
pub const NETWORK: u32 = 8;

/// Tasks still running.
static PENDING: AtomicU32 = AtomicU32::new(0);

/// When the boot screen appeared (uptime ms).
static STARTED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn run(bit: u32, name: &'static str, f: impl Fn() + Copy + Send + 'static) {
    PENDING.fetch_or(bit, Ordering::AcqRel);
    let started = thread::spawn(name, move || {
        f();
        PENDING.fetch_and(!bit, Ordering::AcqRel);
    });
    if started.is_err() {
        f();
        PENDING.fetch_and(!bit, Ordering::AcqRel);
    }
}

pub fn start() {
    STARTED.store(timer::uptime_ms(), Ordering::Relaxed);
    let safe = crate::guard::level();
    run(NVME, "boot:nvme", move || {
        if safe >= 2 && crate::persist::boot_on_usb() {
            return;
        }
        if !crate::nvme::init() {
            serial_println!("[INFO] Sin disco NVMe");
        }
    });
    run(USB, "boot:usb", move || {
        if option_env!("ORBYT_HW_SELFTEST").is_some() {
            serial_println!("[HWTEST] red USB {}, audio USB {}, camara {}", crate::usb::net::self_test(), crate::usb::audio::self_test(), crate::usb::uvc::self_test());
        }
        crate::usb::init();
        // Laptop touchpad on I2C (HID over I2C), read on every tick.
        if safe == 0 {
            let _ = crate::i2c_hid::init();
        }
        if crate::usb::controller_present() {
            serial_println!(
                "[OK] USB listo ({})",
                if crate::usb::camera::present() { "webcam UVC conectada" } else { "sin webcam" }
            );
        }
    });
    run(AUDIO, "boot:sonido", move || {
        if safe == 0 && !crate::hda::init() && !crate::ac97::init() {
            serial_println!("[INFO] Sin tarjeta de sonido");
        }
    });
    if safe == 0 {
        net::wifi::init();
    }
    if safe == 0 && crate::acpi::info().present {
        crate::laptop::init();
    }
    if net::is_ready() {
        run(NETWORK, "boot:red", network);
    }
}

fn network() {
    // The cable takes a second or two to be detected.
    let t0 = timer::uptime_ms();
    while !net::e1000::link_up() && timer::uptime_ms() < t0 + 6_000 {
        thread::sleep_ms(50);
    }
    if let Some(cfg) = net::dhcp_acquire(3500) {
        serial_println!(
            "[OK] DHCP: IP {} / {} gw {} dns {} ({} ms)",
            net::format_ip(cfg.ip),
            net::format_ip(cfg.mask),
            net::format_ip(cfg.gateway),
            net::format_ip(cfg.dns),
            timer::uptime_ms() - t0
        );
    } else {
        serial_println!("[WARN] DHCP: sin respuesta, usando fallback {}", net::format_ip(net::guest_ip()));
    }
    crate::refresh_boot_log();
}

pub fn running(mask: u32) -> bool {
    PENDING.load(Ordering::Acquire) & mask != 0
}

/// Waits until none of the tasks in `mask` is running.
pub fn wait(mask: u32) {
    while running(mask) {
        timer::sleep_ms(2);
    }
}

/// Milliseconds since the boot screen appeared.
pub fn elapsed_ms() -> u64 {
    timer::uptime_ms().saturating_sub(STARTED.load(Ordering::Relaxed))
}
