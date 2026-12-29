use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::heap::Heap;
use crate::io::{cli, read_rflags, sti};

/// Interrupt-safe spinlock that disables interrupts while held and restores IF on drop.
pub struct SpinLock<T> {
    locked: AtomicBool,
    /// `&'static Location` of the code that took the lock last (for the deadlock report).
    holder: AtomicUsize,
    data: UnsafeCell<T>,
}

/// Spins after which a waiter reports a probable deadlock (a few seconds).
const SPIN_REPORT: u64 = 1 << 27;

fn report_spin(waiter: &core::panic::Location<'static>, holder: usize) {
    use core::fmt::Write;
    struct Raw;
    impl core::fmt::Write for Raw {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            crate::serial::emergency_str(s);
            Ok(())
        }
    }
    let _ = write!(Raw, "\n[SPIN] esperando cerrojo en {}:{}", waiter.file(), waiter.line());
    if holder != 0 {
        let h = unsafe { &*(holder as *const core::panic::Location<'static>) };
        let _ = write!(Raw, " (lo tiene {}:{})", h.file(), h.line());
    }
    let _ = write!(Raw, "\n");
}

unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            holder: AtomicUsize::new(0),
            data: UnsafeCell::new(data),
        }
    }

    #[track_caller]
    pub fn lock(&self) -> SpinGuard<'_, T> {
        let saved_rflags = read_rflags();
        unsafe { cli() };
        let here = core::panic::Location::caller();
        let mut spins = 0u64;
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spins += 1;
            if spins == SPIN_REPORT {
                report_spin(here, self.holder.load(Ordering::Relaxed));
            }
            core::hint::spin_loop();
        }
        self.holder.store(here as *const _ as usize, Ordering::Relaxed);
        SpinGuard {
            lock: self,
            saved_rflags,
        }
    }
}

pub struct SpinGuard<'a, T> {
    lock: &'a SpinLock<T>,
    saved_rflags: u64,
}

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for SpinGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if (self.saved_rflags & (1 << 9)) != 0 {
            unsafe { sti() };
        }
    }
}

/// Mutual-exclusion lock that keeps interrupts enabled and yields the current kernel thread
/// while waiting, so network timeouts, timer ticks, mouse/keyboard IRQs, and other threads
/// continue making progress.
///
/// The desktop (thread 0) goes first: a thread that takes the lock again and again, such as one
/// reading gigabytes from the disk, would otherwise keep it waiting for seconds.
pub struct YieldMutex<T> {
    locked: AtomicBool,
    desktop_waits: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for YieldMutex<T> {}
unsafe impl<T: Send> Send for YieldMutex<T> {}

impl<T> YieldMutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            desktop_waits: AtomicBool::new(false),
            data: UnsafeCell::new(data),
        }
    }

    pub fn lock(&self) -> YieldGuard<'_, T> {
        let desktop = crate::thread::current_id() == 0;
        while (!desktop && self.desktop_waits.load(Ordering::Relaxed))
            || self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
        {
            if desktop {
                self.desktop_waits.store(true, Ordering::Relaxed);
            }
            if crate::io::interrupts_enabled() {
                if !desktop {
                    crate::thread::yield_now();
                } else {
                    unsafe { crate::io::hlt() };
                }
            } else {
                core::hint::spin_loop();
            }
        }
        if desktop {
            self.desktop_waits.store(false, Ordering::Relaxed);
        }
        YieldGuard { lock: self }
    }
}

pub struct YieldGuard<'a, T> {
    lock: &'a YieldMutex<T>,
}

impl<T> Deref for YieldGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for YieldGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for YieldGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MemoryStats {
    pub total_ram_bytes: u64,
    pub heap_total_bytes: usize,
    pub heap_used_bytes: usize,
    pub heap_free_bytes: usize,
    pub alloc_count: u64,
}

pub struct OrbytAllocator(SpinLock<Heap>);

#[global_allocator]
static ALLOCATOR: OrbytAllocator = OrbytAllocator(SpinLock::new(Heap::empty()));

unsafe impl GlobalAlloc for OrbytAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut g = self.0.lock();
        let p = g.alloc(layout.size(), layout.align());
        HEAP_USED.store(g.used_bytes, Ordering::Relaxed);
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut g = self.0.lock();
        g.dealloc(ptr, layout.size(), layout.align());
        HEAP_USED.store(g.used_bytes, Ordering::Relaxed);
    }
}

/// Lock-free mirrors of the heap counters (read on hot paths by the engines).
static HEAP_TOTAL: AtomicUsize = AtomicUsize::new(0);
static HEAP_USED: AtomicUsize = AtomicUsize::new(0);
/// Memory held back from the allocator so a panic can still draw its crash screen
/// after the heap ran out.
static EMERGENCY_BASE: AtomicUsize = AtomicUsize::new(0);
const EMERGENCY_BYTES: usize = 2 * 1024 * 1024;

pub unsafe fn init(heap_base: u64, heap_size: usize, total_ram_bytes: u64) {
    let mut size = heap_size;
    if size > EMERGENCY_BYTES * 8 {
        size -= EMERGENCY_BYTES;
        let eb = (heap_base as usize + size + 15) & !15;
        EMERGENCY_BASE.store(eb, Ordering::Release);
        size = eb - heap_base as usize;
    }
    let mut g = ALLOCATOR.0.lock();
    g.init(heap_base, size, total_ram_bytes);
    HEAP_TOTAL.store(g.total_bytes, Ordering::Relaxed);
}

/// Adds a block of free RAM to the heap (memory above 4 GiB the boot loader left out).
/// The allocator hands out lower addresses first, so it is used once the rest fills up.
pub unsafe fn add_region(base: u64, len: u64) -> usize {
    let start = (base as usize + 4095) & !4095;
    let end = (base + len) as usize & !4095;
    if end <= start + (1 << 20) {
        return 0;
    }
    let size = end - start;
    let mut g = ALLOCATOR.0.lock();
    g.add(start, size);
    HEAP_TOTAL.store(g.total_bytes, Ordering::Relaxed);
    HEAP_USED.store(g.used_bytes, Ordering::Relaxed);
    size
}

/// Hands the emergency reserve to the allocator (called once, by the panic handler).
pub fn release_emergency() {
    let eb = EMERGENCY_BASE.swap(0, Ordering::AcqRel);
    if eb != 0 {
        unsafe {
            ALLOCATOR.0.lock().add(eb, EMERGENCY_BYTES - 16);
        }
    }
}

/// A huge, long-lived block from the highest free memory (see [`Heap::alloc_top`]). Null when
/// there is no hole that big. Its content is whatever was there.
pub fn alloc_high(size: usize, align: usize) -> *mut u8 {
    unsafe {
        let mut g = ALLOCATOR.0.lock();
        let p = g.alloc_top(size, align);
        HEAP_USED.store(g.used_bytes, Ordering::Relaxed);
        p
    }
}

/// Gives back a block of [`alloc_high`].
///
/// # Safety
/// `p` and `size` must be those of one call to `alloc_high`, and nobody may use it any more.
pub unsafe fn free_high(p: *mut u8, size: usize) {
    if !p.is_null() {
        let mut g = ALLOCATOR.0.lock();
        g.dealloc_top(p, size);
        HEAP_USED.store(g.used_bytes, Ordering::Relaxed);
    }
}

/// Free heap bytes (approximate, lock-free).
#[inline]
pub fn free_bytes() -> usize {
    HEAP_TOTAL.load(Ordering::Relaxed).saturating_sub(HEAP_USED.load(Ordering::Relaxed))
}

/// Memory every engine (web, JavaKit…) must leave for the rest of the system.
pub const ENGINE_RESERVE: usize = 24 * 1024 * 1024;

/// True when a page/script must stop growing because the system is nearly out of memory.
#[inline]
pub fn engine_low() -> bool {
    HEAP_TOTAL.load(Ordering::Relaxed) != 0 && free_bytes() < ENGINE_RESERVE
}

/// What a virtual machine (Oreo) is allowed to see of the memory: its own RAM size and
/// how much of it it uses, instead of the real heap.
#[derive(Clone, Copy, Debug)]
pub struct MemView {
    pub ram_bytes: u64,
    pub used_bytes: usize,
}

static VIEW: SpinLock<Option<MemView>> = SpinLock::new(None);

/// Exchanges the memory view that [`stats`] reports (`None` = the real machine). Call again
/// to restore. [`raw_stats`] always reports the real heap.
pub fn swap_view(view: &mut Option<MemView>) {
    core::mem::swap(&mut *VIEW.lock(), view);
}

/// Memory as seen by the running system: the real heap, or a VM's own RAM while a VM runs.
pub fn stats() -> MemoryStats {
    let view = *VIEW.lock();
    let real = raw_stats();
    match view {
        None => real,
        Some(v) => {
            let total = v.ram_bytes as usize;
            let used = v.used_bytes.min(total);
            MemoryStats {
                total_ram_bytes: v.ram_bytes,
                heap_total_bytes: total,
                heap_used_bytes: used,
                heap_free_bytes: total - used,
                alloc_count: real.alloc_count,
            }
        }
    }
}

/// The real kernel heap, regardless of any VM view.
pub fn raw_stats() -> MemoryStats {
    let g = ALLOCATOR.0.lock();
    MemoryStats {
        total_ram_bytes: g.total_ram_bytes,
        heap_total_bytes: g.total_bytes,
        heap_used_bytes: g.used_bytes,
        heap_free_bytes: g.total_bytes.saturating_sub(g.used_bytes),
        alloc_count: g.alloc_count,
    }
}
