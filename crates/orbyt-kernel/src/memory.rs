use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::io::{cli, read_rflags, sti};

/// Interrupt-safe spinlock that disables interrupts while held and restores IF on drop.
pub struct SpinLock<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new(data),
        }
    }

    pub fn lock(&self) -> SpinGuard<'_, T> {
        let saved_rflags = read_rflags();
        unsafe { cli() };
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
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

#[derive(Clone, Copy, Debug)]
pub struct MemoryStats {
    pub total_ram_bytes: u64,
    pub heap_total_bytes: usize,
    pub heap_used_bytes: usize,
    pub heap_free_bytes: usize,
    pub alloc_count: u64,
}

#[repr(C)]
struct FreeBlock {
    size: usize,
    next: Option<NonNull<FreeBlock>>,
}

struct HeapInner {
    head: Option<NonNull<FreeBlock>>,
    total_bytes: usize,
    used_bytes: usize,
    alloc_count: u64,
    total_ram_bytes: u64,
}

unsafe impl Send for HeapInner {}

impl HeapInner {
    const fn empty() -> Self {
        Self {
            head: None,
            total_bytes: 0,
            used_bytes: 0,
            alloc_count: 0,
            total_ram_bytes: 0,
        }
    }

    unsafe fn init(&mut self, base: u64, size: usize, total_ram_bytes: u64) {
        let aligned_base = align_up(base as usize, 16);
        let diff = aligned_base.saturating_sub(base as usize);
        let aligned_size = align_down(size.saturating_sub(diff), 16);
        self.total_ram_bytes = total_ram_bytes;
        if aligned_size < 32 {
            return;
        }
        let block = aligned_base as *mut FreeBlock;
        ptr::write(
            block,
            FreeBlock {
                size: aligned_size,
                next: None,
            },
        );
        self.head = NonNull::new(block);
        self.total_bytes = aligned_size;
        self.used_bytes = 0;
    }

    unsafe fn alloc(&mut self, layout: Layout) -> *mut u8 {
        let size = align_up(layout.size().max(16), 16);
        let align = layout.align().max(16);

        let mut prev: Option<NonNull<FreeBlock>> = None;
        let mut cur = self.head;

        while let Some(mut node) = cur {
            let addr = node.as_ptr() as usize;
            let block_size = node.as_ref().size;
            let end = addr + block_size;

            let mut alloc_start = align_up(addr, align);
            if alloc_start > addr && alloc_start - addr < 16 {
                alloc_start = align_up(addr + 16, align);
            }

            if let Some(alloc_end) = alloc_start.checked_add(size) {
                if alloc_end <= end {
                    let front_size = alloc_start - addr;
                    let back_size = end - alloc_end;
                    let orig_next = node.as_ref().next;

                    let next_after = if back_size >= 16 {
                        let back_ptr = alloc_end as *mut FreeBlock;
                        ptr::write(
                            back_ptr,
                            FreeBlock {
                                size: back_size,
                                next: orig_next,
                            },
                        );
                        NonNull::new(back_ptr)
                    } else {
                        orig_next
                    };

                    if front_size >= 16 {
                        node.as_mut().size = front_size;
                        node.as_mut().next = next_after;
                    } else if let Some(mut p) = prev {
                        p.as_mut().next = next_after;
                    } else {
                        self.head = next_after;
                    }

                    self.used_bytes += size;
                    self.alloc_count += 1;
                    return alloc_start as *mut u8;
                }
            }

            prev = cur;
            cur = node.as_ref().next;
        }

        ptr::null_mut()
    }

    unsafe fn dealloc(&mut self, ptr_raw: *mut u8, layout: Layout) {
        if ptr_raw.is_null() {
            return;
        }
        let size = align_up(layout.size().max(16), 16);
        let addr = ptr_raw as usize;

        let new_ptr = addr as *mut FreeBlock;
        ptr::write(new_ptr, FreeBlock { size, next: None });
        let mut new_node = NonNull::new_unchecked(new_ptr);

        let mut prev: Option<NonNull<FreeBlock>> = None;
        let mut cur = self.head;

        while let Some(node) = cur {
            if (node.as_ptr() as usize) > addr {
                break;
            }
            prev = cur;
            cur = node.as_ref().next;
        }

        // Link `new_node` before `cur` (and coalesce with `cur` if adjacent)
        if let Some(next_node) = cur {
            if addr + size == next_node.as_ptr() as usize {
                new_node.as_mut().size += next_node.as_ref().size;
                new_node.as_mut().next = next_node.as_ref().next;
            } else {
                new_node.as_mut().next = Some(next_node);
            }
        }

        // Link after `prev` (and coalesce with `prev` if adjacent)
        if let Some(mut prev_node) = prev {
            let prev_end = (prev_node.as_ptr() as usize) + prev_node.as_ref().size;
            if prev_end == addr {
                prev_node.as_mut().size += new_node.as_ref().size;
                prev_node.as_mut().next = new_node.as_ref().next;
            } else {
                prev_node.as_mut().next = Some(new_node);
            }
        } else {
            self.head = Some(new_node);
        }

        self.used_bytes = self.used_bytes.saturating_sub(size);
    }
}

#[inline(always)]
const fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

#[inline(always)]
const fn align_down(val: usize, align: usize) -> usize {
    val & !(align - 1)
}

pub struct OrbytAllocator(SpinLock<HeapInner>);

#[global_allocator]
static ALLOCATOR: OrbytAllocator = OrbytAllocator(SpinLock::new(HeapInner::empty()));

unsafe impl GlobalAlloc for OrbytAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut g = self.0.lock();
        let p = g.alloc(layout);
        HEAP_USED.store(g.used_bytes, Ordering::Relaxed);
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut g = self.0.lock();
        g.dealloc(ptr, layout);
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

/// Hands the emergency reserve to the allocator (called once, by the panic handler).
pub fn release_emergency() {
    let eb = EMERGENCY_BASE.swap(0, Ordering::AcqRel);
    if eb != 0 {
        unsafe {
            let layout = Layout::from_size_align_unchecked(EMERGENCY_BYTES - 16, 16);
            let mut g = ALLOCATOR.0.lock();
            g.dealloc(eb as *mut u8, layout);
            g.used_bytes += EMERGENCY_BYTES - 16;
            g.total_bytes += EMERGENCY_BYTES - 16;
        }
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
