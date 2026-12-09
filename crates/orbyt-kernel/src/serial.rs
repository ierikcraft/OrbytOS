use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::io::{inb, outb};

const COM1: u16 = 0x3F8;
const LOG_CAP: usize = 8192;

static SERIAL_LOCK: AtomicBool = AtomicBool::new(false);
static mut BOOT_LOG: [u8; LOG_CAP] = [0u8; LOG_CAP];
static mut BOOT_LOG_LEN: usize = 0;

struct SpinGuard;

impl SpinGuard {
    fn acquire() -> Self {
        while SERIAL_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for SpinGuard {
    fn drop(&mut self) {
        SERIAL_LOCK.store(false, Ordering::Release);
    }
}

pub fn init() {
    unsafe {
        outb(COM1 + 1, 0x00); // Disable interrupts
        outb(COM1 + 3, 0x80); // Enable DLAB
        outb(COM1 + 0, 0x01); // 115200 baud (divisor 1)
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03); // 8N1
        outb(COM1 + 2, 0xC7); // Enable FIFO, clear, 14-byte threshold
        outb(COM1 + 4, 0x0B); // IRQs enabled, RTS/DSR set
    }
}

fn write_raw_byte(byte: u8) {
    unsafe {
        // Bounded TX wait so missing UART hardware never hangs the kernel
        for _ in 0..10_000 {
            if (inb(COM1 + 5) & 0x20) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        outb(COM1, byte);
    }
}

fn append_log_byte(byte: u8) {
    unsafe {
        if BOOT_LOG_LEN < LOG_CAP {
            BOOT_LOG[BOOT_LOG_LEN] = byte;
            BOOT_LOG_LEN += 1;
        }
    }
}

pub fn write_str(s: &str) {
    let _g = SpinGuard::acquire();
    for &b in s.as_bytes() {
        if b == b'\n' {
            write_raw_byte(b'\r');
        }
        write_raw_byte(b);
        append_log_byte(b);
    }
}

pub fn boot_log_str() -> &'static str {
    unsafe { core::str::from_utf8(&BOOT_LOG[..BOOT_LOG_LEN]).unwrap_or("") }
}

pub struct SerialWriter;

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_str(s);
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments<'_>) {
    let _ = SerialWriter.write_fmt(args);
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {
        $crate::serial::_print(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! serial_println {
    () => ($crate::serial_print!("\n"));
    ($($arg:tt)*) => ($crate::serial_print!("{}\n", format_args!($($arg)*)));
}
