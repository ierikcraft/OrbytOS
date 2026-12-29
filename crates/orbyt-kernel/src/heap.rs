//! The heap's data structures, without locks or statistics (see `memory`), so they can be
//! tested on their own.
//!
//! - Big blocks (over [`SMALL_MAX`] bytes, or with a big alignment) come from one list of free
//!   blocks sorted by address, first fit: low memory is used first.
//! - Small blocks come from 64 KiB slabs of equal pieces. Taking and giving back one is
//!   constant time. Before, every `free` walked the list of free blocks: with the tens of
//!   thousands of small strings of a saved state, start-up spent seconds just freeing them.
//!   A slab with nothing in use goes back to the big list.

use core::ptr::{self, null_mut};

pub const SMALL_MAX: usize = 2048;
pub const PAGED: usize = 64 * 1024;
const SLAB: usize = 64 * 1024;
const SLAB_HDR: usize = 64;
const CLASSES: [u16; 20] = [
    16, 32, 48, 64, 80, 96, 112, 128, 192, 256, 320, 384, 512, 640, 768, 1024, 1280, 1536, 1792, 2048,
];
/// Class of each size, in steps of 16 bytes.
static CLASS_OF: [u8; SMALL_MAX / 16 + 1] = {
    let mut t = [0u8; SMALL_MAX / 16 + 1];
    let mut i = 0;
    let mut c = 0;
    while i < t.len() {
        while (CLASSES[c] as usize) < i * 16 {
            c += 1;
        }
        t[i] = c as u8;
        i += 1;
    }
    t
};

#[repr(C)]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

/// Header of a slab, at its start. Slabs with free pieces form a list per class.
#[repr(C)]
struct Slab {
    free: *mut *mut u8,
    prev: *mut Slab,
    next: *mut Slab,
    used: u32,
    /// Offset of the first piece never handed out.
    fresh: u32,
    class: u32,
}

pub struct Heap {
    head: *mut FreeBlock,
    /// Some block of the list (or null): where to start looking when giving back memory
    /// above it, instead of at the first one.
    hint: *mut FreeBlock,
    partial: [*mut Slab; CLASSES.len()],
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub alloc_count: u64,
    pub total_ram_bytes: u64,
}

unsafe impl Send for Heap {}

#[inline(always)]
pub const fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

#[inline(always)]
const fn align_down(val: usize, align: usize) -> usize {
    val & !(align - 1)
}

impl Heap {
    pub const fn empty() -> Self {
        Self {
            head: null_mut(),
            hint: null_mut(),
            partial: [null_mut(); CLASSES.len()],
            total_bytes: 0,
            used_bytes: 0,
            alloc_count: 0,
            total_ram_bytes: 0,
        }
    }

    pub unsafe fn init(&mut self, base: u64, size: usize, total_ram_bytes: u64) {
        let start = align_up(base as usize, 16);
        let size = align_down(size.saturating_sub(start - base as usize), 16);
        self.total_ram_bytes = total_ram_bytes;
        if size < 32 {
            return;
        }
        let block = start as *mut FreeBlock;
        ptr::write(block, FreeBlock { size, next: null_mut() });
        self.head = block;
        self.total_bytes = size;
        self.used_bytes = 0;
    }

    /// Blocks of [`PAGED`] bytes or more start on a page: the content of a file can be mapped
    /// into a program as it is, without a copy.
    #[inline]
    pub unsafe fn alloc(&mut self, size: usize, align: usize) -> *mut u8 {
        let align = if size >= PAGED { align.max(4096) } else { align };
        if size <= SMALL_MAX && align <= 16 {
            self.alloc_small(CLASS_OF[size.div_ceil(16)] as usize)
        } else {
            self.alloc_big(size, align)
        }
    }

    #[inline]
    pub unsafe fn dealloc(&mut self, p: *mut u8, size: usize, align: usize) {
        if p.is_null() {
            return;
        }
        if size <= SMALL_MAX && align <= 16 {
            self.dealloc_small(p);
        } else {
            self.dealloc_big(p, size);
        }
    }

    // ───────────────────────────── small blocks ─────────────────────────────

    unsafe fn alloc_small(&mut self, class: usize) -> *mut u8 {
        let size = CLASSES[class] as usize;
        let mut s = self.partial[class];
        if s.is_null() {
            s = self.alloc_big(SLAB, SLAB) as *mut Slab;
            if s.is_null() {
                return null_mut();
            }
            self.used_bytes -= SLAB; // its pieces count one by one
            ptr::write(
                s,
                Slab { free: null_mut(), prev: null_mut(), next: null_mut(), used: 0, fresh: SLAB_HDR as u32, class: class as u32 },
            );
            self.partial[class] = s;
        }
        let sl = &mut *s;
        let p = if !sl.free.is_null() {
            let p = sl.free;
            sl.free = *p as *mut *mut u8;
            p as *mut u8
        } else {
            let p = (s as *mut u8).add(sl.fresh as usize);
            sl.fresh += size as u32;
            p
        };
        sl.used += 1;
        if sl.free.is_null() && sl.fresh as usize + size > SLAB {
            self.unlink(s); // full
        }
        self.used_bytes += size;
        self.alloc_count += 1;
        p
    }

    unsafe fn dealloc_small(&mut self, p: *mut u8) {
        let s = align_down(p as usize, SLAB) as *mut Slab;
        let sl = &mut *s;
        let class = sl.class as usize;
        let size = CLASSES[class] as usize;
        let was_full = sl.free.is_null() && sl.fresh as usize + size > SLAB;
        let node = p as *mut *mut u8;
        *node = sl.free as *mut u8;
        sl.free = node;
        sl.used -= 1;
        self.used_bytes = self.used_bytes.saturating_sub(size);
        if was_full {
            sl.prev = null_mut();
            sl.next = self.partial[class];
            if !sl.next.is_null() {
                (*sl.next).prev = s;
            }
            self.partial[class] = s;
        }
        // Empty, and not the only one with room: back to the big list.
        if sl.used == 0 && !(sl.prev.is_null() && sl.next.is_null()) {
            self.unlink(s);
            self.used_bytes += SLAB;
            self.dealloc_big(s as *mut u8, SLAB);
        }
    }

    unsafe fn unlink(&mut self, s: *mut Slab) {
        let sl = &mut *s;
        if sl.prev.is_null() {
            self.partial[sl.class as usize] = sl.next;
        } else {
            (*sl.prev).next = sl.next;
        }
        if !sl.next.is_null() {
            (*sl.next).prev = sl.prev;
        }
        sl.prev = null_mut();
        sl.next = null_mut();
    }

    // ───────────────────────────── big blocks ─────────────────────────────

    /// Where a block of `size` bytes would start inside `node`, if it fits.
    unsafe fn fit(node: *mut FreeBlock, size: usize, align: usize) -> Option<usize> {
        let addr = node as usize;
        let mut start = align_up(addr, align);
        if start > addr && start - addr < 16 {
            start = align_up(addr + 16, align);
        }
        (start.checked_add(size)? <= addr + (*node).size).then_some(start)
    }

    /// Takes `size` bytes at `start` out of the free block `node`.
    unsafe fn carve(&mut self, prev: *mut FreeBlock, node: *mut FreeBlock, start: usize, size: usize) -> *mut u8 {
        let addr = node as usize;
        let end = addr + (*node).size;
        let back = end - (start + size);
        let mut next = (*node).next;
        if back >= 16 {
            let b = (start + size) as *mut FreeBlock;
            ptr::write(b, FreeBlock { size: back, next });
            next = b;
        }
        if start > addr {
            (*node).size = start - addr;
            (*node).next = next;
        } else {
            if prev.is_null() {
                self.head = next;
            } else {
                (*prev).next = next;
            }
            if self.hint == node {
                self.hint = prev;
            }
        }
        self.used_bytes += size;
        self.alloc_count += 1;
        start as *mut u8
    }

    unsafe fn alloc_big(&mut self, size: usize, align: usize) -> *mut u8 {
        let size = align_up(size.max(16), 16);
        let align = align.max(16);
        let mut prev = null_mut();
        let mut cur = self.head;
        while !cur.is_null() {
            if let Some(start) = Self::fit(cur, size, align) {
                return self.carve(prev, cur, start, size);
            }
            prev = cur;
            cur = (*cur).next;
        }
        null_mut()
    }

    /// Like `alloc`, but from the highest memory there is: for something huge that stays for
    /// long, away from the low memory that devices need. Give it back with
    /// [`Heap::dealloc_top`].
    pub unsafe fn alloc_top(&mut self, size: usize, align: usize) -> *mut u8 {
        let size = align_up(size.max(16), 16);
        let align = align.max(16);
        let (mut best_prev, mut best) = (null_mut(), null_mut::<FreeBlock>());
        let mut prev = null_mut();
        let mut cur = self.head;
        while !cur.is_null() {
            if Self::fit(cur, size, align).is_some() {
                (best_prev, best) = (prev, cur);
            }
            prev = cur;
            cur = (*cur).next;
        }
        if best.is_null() {
            return null_mut();
        }
        let addr = best as usize;
        let mut start = align_down(addr + (*best).size - size, align);
        if start > addr && start - addr < 16 {
            start = addr;
            if start % align != 0 {
                let Some(s) = Self::fit(best, size, align) else { return null_mut() };
                start = s;
            }
        }
        self.carve(best_prev, best, start, size)
    }

    pub unsafe fn dealloc_top(&mut self, p: *mut u8, size: usize) {
        self.dealloc_big(p, size);
    }

    /// Adds memory to the heap that was not part of it.
    pub unsafe fn add(&mut self, base: usize, size: usize) {
        self.used_bytes += size;
        self.total_bytes += size;
        self.dealloc_big(base as *mut u8, size);
    }

    unsafe fn dealloc_big(&mut self, p: *mut u8, size: usize) {
        let size = align_up(size.max(16), 16);
        let addr = p as usize;
        let mut prev: *mut FreeBlock = null_mut();
        let mut cur = self.head;
        if !self.hint.is_null() && (self.hint as usize) < addr {
            prev = self.hint;
            cur = (*prev).next;
        }
        while !cur.is_null() && (cur as usize) < addr {
            prev = cur;
            cur = (*cur).next;
        }
        let mut node = FreeBlock { size, next: cur };
        if !cur.is_null() && addr + size == cur as usize {
            node.size += (*cur).size;
            node.next = (*cur).next;
        }
        if !prev.is_null() && prev as usize + (*prev).size == addr {
            (*prev).size += node.size;
            (*prev).next = node.next;
            self.hint = prev;
        } else {
            let block = addr as *mut FreeBlock;
            ptr::write(block, node);
            if prev.is_null() {
                self.head = block;
            } else {
                (*prev).next = block;
            }
            self.hint = block;
        }
        self.used_bytes = self.used_bytes.saturating_sub(size);
    }

    /// Checks the structures and returns the free bytes of the big list (for tests).
    #[allow(dead_code)]
    pub unsafe fn check(&self) -> Result<usize, &'static str> {
        let mut free = 0;
        let mut hint_seen = self.hint.is_null();
        let mut cur = self.head;
        while !cur.is_null() {
            free += (*cur).size;
            hint_seen |= cur == self.hint;
            let next = (*cur).next;
            if !next.is_null() && cur as usize + (*cur).size >= next as usize {
                return Err("bloques libres desordenados o sin unir");
            }
            cur = next;
        }
        if !hint_seen {
            return Err("la pista no está en la lista");
        }
        Ok(free)
    }
}
