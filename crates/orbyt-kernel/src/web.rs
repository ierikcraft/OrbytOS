//! OrbytOS Web: the "hardware" of a cloud PC.
//!
//! The same kernel and desktop run as WebAssembly inside a browser Web Worker. The page
//! provides what the PC's chips would: a clock, a framebuffer it shows on a `<canvas>`,
//! keyboard and mouse input, a disk (synced to the user's OreoCloud account) and random
//! numbers. Everything the kernel does with that hardware goes through this module.
//!
//! Interrupts do not exist here. Instead, every time the kernel would halt the CPU waiting
//! for one (`io::hlt`), it calls [`idle`]: the worker sleeps until the next timer tick or
//! until input arrives, the page shows the latest frame, and on return the tick callbacks
//! run and pending input is fed to the PS/2 queues, exactly as the interrupt handlers do.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

mod host {
    #[link(wasm_import_module = "orbyt")]
    extern "C" {
        /// Milliseconds since the worker started (monotonic).
        pub fn now_ms() -> f64;
        /// Local wall-clock time in milliseconds since 1970 (already shifted to local time).
        pub fn local_ms() -> f64;
        /// Blocks the worker up to `ms` milliseconds or until input arrives; shows the frame.
        pub fn wait(ms: u32);
        /// Copies pending input events (4 × i32 each) into `buf`; returns how many.
        pub fn input(buf: *mut i32, max_events: u32) -> u32;
        /// Kernel log output (one line).
        pub fn log(ptr: *const u8, len: u32);
        /// Fills `ptr[..len]` with cryptographically secure random bytes.
        pub fn random(ptr: *mut u8, len: u32);
        /// Size of the page's disk in 512-byte sectors (0 = none).
        pub fn disk_sectors() -> f64;
        /// Reads/writes `count` sectors of the disk at `lba` (relative to the data area).
        pub fn disk_read(lba: f64, count: u32, ptr: *mut u8) -> i32;
        pub fn disk_write(lba: f64, count: u32, ptr: *const u8) -> i32;
        /// 0 = power off, 1 = restart. Does not return.
        pub fn power(kind: u32);
        /// Number of disk blocks (64 KB) the page loaded, and a copy of block `i` into `ptr`
        /// (returns its block index). Only used while booting.
        pub fn disk_chunks() -> u32;
        pub fn disk_chunk(i: u32, ptr: *mut u8) -> u32;
        /// Tells the page that `count` sectors at `lba` changed (it saves them to the cloud).
        pub fn disk_written(lba: f64, count: u32, ptr: *const u8);
        /// Id of the thread running this worker (0 = the kernel's main thread).
        pub fn thread_id() -> u32;
        /// Asks the page for a new worker that runs `job` on the stack ending at `stack_top`.
        pub fn thread_spawn(job: u32, stack_top: u32, id: u32) -> i32;
        /// Ends this thread's worker. Does not return.
        pub fn thread_exit();
        /// HTTP(S) through the cloud PC's network (the OreoCloud proxy): `target` is
        /// `https://host:port`, `req` a complete HTTP/1.1 request. Returns the length of the
        /// raw response (read it with `net_take`) or a negative error code.
        pub fn net_fetch(target: *const u8, target_len: u32, req: *const u8, req_len: u32, timeout_ms: u32) -> i32;
        pub fn net_take(ptr: *mut u8);
        /// IPv4 address of `host` into `out[..4]`; 0 = found.
        pub fn net_dns(host: *const u8, host_len: u32, out: *mut u8) -> i32;
        /// 1 if this cloud PC has network access.
        pub fn net_available() -> u32;
    }
}

/// First LBA of the data partition on a real OrbytOS disk; the page's disk starts there.
const DATA_FIRST_LBA: u64 = 114_688;

/// CPU model string reported by CPUID (48 bytes).
pub const CPU_BRAND: &[u8; 48] = b"OreoCloud vCPU (OrbytOS Cloud PC)               ";

static VCPUS: AtomicU8 = AtomicU8::new(2);
static READY: AtomicBool = AtomicBool::new(false);
static HOOK_TICK: AtomicU64 = AtomicU64::new(0);
static IN_PUMP: AtomicBool = AtomicBool::new(false);
/// Work the desktop does whenever the system is idle (OrbytOS Web runs the apps' loops here,
/// since it has no threads for them).
static IDLE_HOOK: AtomicUsize = AtomicUsize::new(0);

pub fn set_idle_hook(f: fn()) {
    IDLE_HOOK.store(f as usize, Ordering::Release);
}

pub fn vcpus() -> u8 {
    VCPUS.load(Ordering::Relaxed)
}

pub fn set_vcpus(n: u8) {
    VCPUS.store(n.clamp(1, 64), Ordering::Relaxed);
}

/// Monotonic "cycle counter" (1 GHz scale) for code that times itself with RDTSC.
pub fn cycles() -> u64 {
    (unsafe { host::now_ms() } * 1_000_000.0) as u64
}

pub fn local_unix_secs() -> i64 {
    (unsafe { host::local_ms() } / 1000.0) as i64
}

pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    unsafe { host::random(b.as_mut_ptr(), 8) };
    u64::from_le_bytes(b)
}

/// Moves the timer forward to the browser's clock (cheap; runs no callbacks).
pub fn sync_clock() {
    let t = (unsafe { host::now_ms() } as u64) / crate::timer::MS_PER_TICK;
    crate::timer::advance_to(t);
}

/// Sleeps like `hlt` does, then delivers the "interrupts" that came in meanwhile.
pub fn idle(ms: u32) {
    unsafe { host::wait(ms) };
    // Timer callbacks, input and the apps belong to the main thread; a background thread
    // only sleeps.
    if is_main_thread() {
        pump();
    }
}

/// True on the kernel's main thread (the worker that runs the desktop).
pub fn is_main_thread() -> bool {
    thread_id() == 0
}

pub fn thread_id() -> u32 {
    unsafe { host::thread_id() }
}

pub fn thread_spawn(job: u32, stack_top: u32, id: u32) -> bool {
    unsafe { host::thread_spawn(job, stack_top, id) == 0 }
}

pub fn thread_exit() -> ! {
    unsafe { host::thread_exit() };
    loop {
        unsafe { host::wait(1000) };
    }
}

/// Runs the timer callbacks for the ticks that passed and feeds pending input.
pub fn pump() {
    if !READY.load(Ordering::Relaxed) || IN_PUMP.swap(true, Ordering::Acquire) {
        return;
    }
    let now = crate::timer::ticks();
    let last = HOOK_TICK.swap(now, Ordering::Relaxed);
    // Like a real PIT: one callback per tick, but never a long burst after the tab slept.
    for _ in 0..now.saturating_sub(last).min(4) {
        crate::timer::run_hooks();
    }
    let mut buf = [0i32; 4 * 64];
    loop {
        let n = unsafe { host::input(buf.as_mut_ptr(), 64) } as usize;
        for ev in buf[..n * 4].chunks_exact(4) {
            match ev[0] {
                // Keyboard: one PS/2 set-1 scancode byte.
                1 => crate::ps2::inject_set1(&[ev[1] as u8]),
                // Pointer moved or a button changed: absolute position + button mask.
                2 => crate::ps2::inject_mouse_abs(ev[1], ev[2], ev[3] as u8, 0, 0),
                // Wheel: vertical (positive = down) and horizontal notches.
                3 => {
                    let (x, y) = crate::ps2::current_mouse_pos();
                    let b = crate::ps2::mouse_buttons();
                    crate::ps2::inject_mouse_abs(x, y, b, ev[1], ev[2]);
                }
                _ => {}
            }
        }
        if n < 64 {
            break;
        }
    }
    IN_PUMP.store(false, Ordering::Release);
    let hook = IDLE_HOOK.load(Ordering::Acquire);
    if hook != 0 {
        let f: fn() = unsafe { core::mem::transmute(hook) };
        f();
    }
}

/// Called once the kernel is set up: from now on `idle` delivers input and ticks.
pub fn set_ready() {
    HOOK_TICK.store(crate::timer::ticks(), Ordering::Relaxed);
    READY.store(true, Ordering::Release);
}

// ---- serial port: COM1 output goes to the browser console, a line at a time ----------

static LINE: crate::memory::SpinLock<([u8; 512], usize)> = crate::memory::SpinLock::new(([0; 512], 0));

pub fn port_out(port: u16, val: u32) {
    if port != 0x3F8 {
        return;
    }
    let b = val as u8;
    let mut l = LINE.lock();
    if b == b'\n' || l.1 == l.0.len() {
        let len = l.1;
        unsafe { host::log(l.0.as_ptr(), len as u32) };
        l.1 = 0;
        if b == b'\n' {
            return;
        }
    }
    if b != b'\r' {
        let i = l.1;
        l.0[i] = b;
        l.1 += 1;
    }
}

// ---- disk -------------------------------------------------------------------------------
//
// The page hands the disk over at boot; from then on it lives here, in memory that every
// thread's worker shares, in 64 KB blocks (blocks never written are zeros and take no
// space). Each write is also reported to the page, which saves the changed blocks to the
// user's account.

const CHUNK: usize = 64 * 1024;
const SECTORS_PER_CHUNK: u64 = (CHUNK / 512) as u64;

static DISK: crate::memory::SpinLock<alloc::collections::BTreeMap<u32, alloc::boxed::Box<[u8]>>> =
    crate::memory::SpinLock::new(alloc::collections::BTreeMap::new());

/// Copies the disk blocks the page loaded into the kernel's memory (needs the heap).
pub fn load_disk() {
    let n = unsafe { host::disk_chunks() };
    let mut disk = DISK.lock();
    for i in 0..n {
        let mut block = alloc::vec![0u8; CHUNK].into_boxed_slice();
        let index = unsafe { host::disk_chunk(i, block.as_mut_ptr()) };
        disk.insert(index, block);
    }
}

pub fn disk_present() -> bool {
    disk_sectors() > 0
}

pub fn disk_sectors() -> u64 {
    unsafe { host::disk_sectors() as u64 }
}

pub fn disk_read(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
    let need = count as usize * 512;
    if buf.len() < need || lba < DATA_FIRST_LBA || lba - DATA_FIRST_LBA + count as u64 > disk_sectors() {
        return Err("lectura fuera del disco");
    }
    let disk = DISK.lock();
    let mut sector = lba - DATA_FIRST_LBA;
    let mut done = 0usize;
    while done < need {
        let ci = (sector / SECTORS_PER_CHUNK) as u32;
        let off = ((sector % SECTORS_PER_CHUNK) * 512) as usize;
        let n = (CHUNK - off).min(need - done);
        match disk.get(&ci) {
            Some(b) => buf[done..done + n].copy_from_slice(&b[off..off + n]),
            None => buf[done..done + n].fill(0),
        }
        done += n;
        sector += (n / 512) as u64;
    }
    Ok(())
}

pub fn disk_write(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
    let need = count as usize * 512;
    if data.len() < need || lba < DATA_FIRST_LBA || lba - DATA_FIRST_LBA + count as u64 > disk_sectors() {
        return Err("escritura fuera del disco");
    }
    let rel = lba - DATA_FIRST_LBA;
    {
        let mut disk = DISK.lock();
        let mut sector = rel;
        let mut done = 0usize;
        while done < need {
            let ci = (sector / SECTORS_PER_CHUNK) as u32;
            let off = ((sector % SECTORS_PER_CHUNK) * 512) as usize;
            let n = (CHUNK - off).min(need - done);
            let block = disk.entry(ci).or_insert_with(|| alloc::vec![0u8; CHUNK].into_boxed_slice());
            block[off..off + n].copy_from_slice(&data[done..done + n]);
            done += n;
            sector += (n / 512) as u64;
        }
    }
    unsafe { host::disk_written(rel as f64, count, data.as_ptr()) };
    Ok(())
}

// ---- network ----------------------------------------------------------------------------
//
// A cloud PC has no network card the browser could drive: its HTTP(S) requests go, already
// written, to the OreoCloud proxy (`/api/net`), which sends them to the Internet and returns
// the raw answer. TLS is done by the proxy, so `https://` works the same as `http://`.

pub fn net_available() -> bool {
    unsafe { host::net_available() != 0 }
}

/// Sends a complete HTTP/1.1 request to `host:port` and returns the raw response.
pub fn http_raw(
    is_https: bool,
    host: &str,
    port: u16,
    request: &[u8],
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<alloc::vec::Vec<u8>, &'static str> {
    let target = alloc::format!("{}://{}:{}", if is_https { "https" } else { "http" }, host, port);
    let n = unsafe {
        host::net_fetch(
            target.as_ptr(),
            target.len() as u32,
            request.as_ptr(),
            request.len() as u32,
            timeout_ms.clamp(1000, 60_000) as u32,
        )
    };
    if n < 0 {
        return Err(match n {
            -2 => "Tiempo de espera agotado",
            -3 => "La respuesta es demasiado grande para el equipo en la nube",
            -4 => "Tu sesión de OreoCloud ha caducado: vuelve a entrar para tener red",
            -5 => "Esa dirección no está permitida desde el equipo en la nube",
            _ => "No se pudo conectar con el servidor",
        });
    }
    let mut out = alloc::vec![0u8; n as usize];
    unsafe { host::net_take(out.as_mut_ptr()) };
    if out.len() > max_bytes.saturating_add(64 * 1024) {
        out.truncate(max_bytes.saturating_add(64 * 1024));
    }
    Ok(out)
}

pub fn dns_resolve(host: &str) -> Result<[u8; 4], &'static str> {
    let mut ip = [0u8; 4];
    match unsafe { host::net_dns(host.as_ptr(), host.len() as u32, ip.as_mut_ptr()) } {
        0 => Ok(ip),
        _ => Err("DNS: no se encontró el dominio"),
    }
}

/// The network settings a cloud PC shows (its own address inside OreoCloud's network).
pub fn net_config() -> crate::net::NetConfig {
    crate::net::NetConfig {
        ip: [10, 77, 0, 2],
        mask: [255, 255, 255, 0],
        gateway: [10, 77, 0, 1],
        dns: [10, 77, 0, 1],
        dhcp_server: [10, 77, 0, 1],
        lease_secs: 86_400,
        via_dhcp: true,
    }
}

pub fn power(kind: u32) -> ! {
    unsafe { host::power(kind) };
    loop {
        unsafe { host::wait(1000) };
    }
}
