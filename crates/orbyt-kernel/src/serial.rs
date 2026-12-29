use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::io::{inb, outb};

const COM1: u16 = 0x3F8;
const LOG_CAP: usize = 65536;

static SERIAL_LOCK: AtomicBool = AtomicBool::new(false);
static mut BOOT_LOG: [u8; LOG_CAP] = [0u8; LOG_CAP];
/// Bytes written in all. The first half keeps the start; after that the second one goes round and
/// round, so the end is always there too.
static mut BOOT_LOG_LEN: usize = 0;
const HALF: usize = LOG_CAP / 2;

/// Holds the log lock with interrupts off: a thread preempted while holding it would block
/// every other CPU that logs, and one that logs with interrupts off would never get its
/// CPU back to the holder (a whole-system hang with several threads logging at once).
struct SpinGuard(u64);

impl SpinGuard {
    fn acquire() -> Self {
        let rflags = crate::io::read_rflags();
        unsafe { crate::io::cli() };
        while SERIAL_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self(rflags)
    }
}

impl Drop for SpinGuard {
    fn drop(&mut self) {
        SERIAL_LOCK.store(false, Ordering::Release);
        if self.0 & (1 << 9) != 0 {
            unsafe { crate::io::sti() };
        }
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

/// Writes straight to COM1 without the log lock, for reports from code that may be
/// running while that lock (or any other) is held.
pub fn emergency_str(s: &str) {
    for b in s.bytes() {
        write_raw_byte(b);
    }
}

fn append_log_byte(byte: u8) {
    unsafe {
        let at = if BOOT_LOG_LEN < LOG_CAP { BOOT_LOG_LEN } else { HALF + BOOT_LOG_LEN % HALF };
        BOOT_LOG[at] = byte;
        BOOT_LOG_LEN += 1;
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

/// The log so far: all of it, or its start and its end.
pub fn boot_log() -> alloc::string::String {
    const CUT: &[u8] = "\n[…] (aquí falta una parte)\n".as_bytes();
    // Memory is asked for before taking the lock.
    let mut v: alloc::vec::Vec<u8> = alloc::vec::Vec::with_capacity(LOG_CAP + CUT.len());
    {
        let _g = SpinGuard::acquire();
        let (log, len) = unsafe { (&*core::ptr::addr_of!(BOOT_LOG), BOOT_LOG_LEN) };
        if len <= LOG_CAP {
            v.extend_from_slice(&log[..len]);
        } else {
            let next = HALF + len % HALF;
            v.extend_from_slice(&log[..HALF]);
            v.extend_from_slice(CUT);
            v.extend_from_slice(&log[next..]);
            v.extend_from_slice(&log[HALF..next]);
        }
    }
    alloc::string::String::from_utf8_lossy(&v).into_owned()
}

pub struct SerialWriter;

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_str(s);
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments<'_>) {
    // Whole lines at once: several threads log at the same time, and piece by piece their
    // messages came out mixed.
    struct Line {
        buf: [u8; 1024],
        n: usize,
    }
    impl Line {
        fn flush(&mut self) {
            // Only whole strings are copied in, so this is always valid UTF-8.
            write_str(unsafe { core::str::from_utf8_unchecked(&self.buf[..self.n]) });
            self.n = 0;
        }
    }
    impl Write for Line {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            if self.n + s.len() > self.buf.len() {
                self.flush();
            }
            if s.len() > self.buf.len() {
                write_str(s);
            } else {
                self.buf[self.n..self.n + s.len()].copy_from_slice(s.as_bytes());
                self.n += s.len();
            }
            Ok(())
        }
    }
    let mut line = Line { buf: [0; 1024], n: 0 };
    let _ = line.write_fmt(args);
    line.flush();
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
