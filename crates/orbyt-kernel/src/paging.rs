//! Kernel page tables.
//!
//! The firmware leaves an identity mapping in CR3 whose tables live in memory that UEFI
//! no longer owns after ExitBootServices (and that some firmware marks read-only). At boot
//! the kernel copies that whole hierarchy into tables of its own, keeping every mapping
//! (RAM and device memory) exactly as it was, and switches to them. With its own tables
//! the kernel can:
//!
//! * unmap page 0, so a null-pointer access faults instead of silently reading memory;
//! * unmap a guard page at the bottom of each stack, so an overflow faults at once instead
//!   of corrupting whatever lies below the stack;
//! * enable no-execute support (EFER.NXE) for later use.

use alloc::alloc::{alloc_zeroed, Layout};
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::memory::SpinLock;

const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const HUGE: u64 = 1 << 7;
const NX: u64 = 1 << 63;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const PAGE: u64 = 4096;

static READY: AtomicBool = AtomicBool::new(false);
static TABLES: AtomicUsize = AtomicUsize::new(0);

/// Guard pages: (address, label) of each unmapped page, so faults can be explained.
const MAX_GUARDS: usize = 128;
static GUARDS: SpinLock<[(u64, &'static str); MAX_GUARDS]> = SpinLock::new([(0, ""); MAX_GUARDS]);

fn new_table() -> Option<*mut u64> {
    let layout = Layout::from_size_align(4096, 4096).ok()?;
    let p = unsafe { alloc_zeroed(layout) } as *mut u64;
    if p.is_null() {
        return None;
    }
    TABLES.fetch_add(1, Ordering::Relaxed);
    Some(p)
}

/// Deep-copies a table of the given level (4 = PML4 ... 1 = PT).
unsafe fn copy_table(src: *const u64, level: u8) -> Option<*mut u64> {
    let dst = new_table()?;
    for i in 0..512 {
        let e = *src.add(i);
        if e & PRESENT == 0 || level == 1 || e & HUGE != 0 {
            *dst.add(i) = e;
            continue;
        }
        let child = copy_table((e & ADDR_MASK) as *const u64, level - 1)?;
        *dst.add(i) = (e & !ADDR_MASK) | child as u64;
    }
    Some(dst)
}

fn read_cr3() -> u64 {
    let v: u64;
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn flush(addr: u64) {
    unsafe { asm!("invlpg [{}]", in(reg) addr, options(nostack, preserves_flags)) };
    crate::space::kernel_pages_changed();
}

fn has_nx() -> bool {
    crate::io::cpuid(0x8000_0000, 0).eax >= 0x8000_0001 && crate::io::cpuid(0x8000_0001, 0).edx & (1 << 20) != 0
}

/// Copies the firmware's page tables and switches to the copy. Needs the heap.
pub fn init() {
    unsafe {
        let old = read_cr3();
        let Some(pml4) = copy_table((old & ADDR_MASK) as *const u64, 4) else {
            crate::serial_println!("[PAGING] sin memoria para las tablas; se mantienen las de UEFI");
            return;
        };
        if has_nx() {
            // EFER.NXE (MSR 0xC0000080, bit 11): lets page entries mark memory non-executable.
            let (lo, hi): (u32, u32);
            asm!("rdmsr", in("ecx") 0xC000_0080u32, out("eax") lo, out("edx") hi, options(nomem, nostack));
            asm!("wrmsr", in("ecx") 0xC000_0080u32, in("eax") lo | (1 << 11), in("edx") hi, options(nomem, nostack));
        }
        let new_cr3 = (pml4 as u64) | (old & 0xFFF);
        asm!("mov cr3, {}", in(reg) new_cr3, options(nostack, preserves_flags));
        READY.store(true, Ordering::Release);
        crate::serial_println!(
            "[OK] Paginación propia ({} tablas, NX {})",
            TABLES.load(Ordering::Relaxed),
            if has_nx() { "activo" } else { "no disponible" }
        );
    }
}

/// Returns the level-1 entry for `addr`, splitting 1 GiB / 2 MiB pages on the way down.
unsafe fn entry_4k(addr: u64) -> Option<*mut u64> {
    let mut table = (read_cr3() & ADDR_MASK) as *mut u64;
    for level in (2..=4u8).rev() {
        let shift = 12 + 9 * (level as u64 - 1);
        let idx = ((addr >> shift) & 511) as usize;
        let e = table.add(idx);
        if *e & PRESENT == 0 {
            return None;
        }
        if *e & HUGE != 0 {
            // Split a large page into 512 smaller ones with the same flags.
            let child = new_table()?;
            let base = *e & ADDR_MASK & !((1u64 << shift) - 1);
            let flags = *e & !ADDR_MASK & !HUGE;
            let step = 1u64 << (shift - 9);
            // In a large-page entry the PAT bit is bit 12; in a 4 KiB entry it is bit 7.
            let pat = (*e >> 12) & 1 == 1;
            let child_flags = if level == 2 {
                // children are 4 KiB pages
                if pat { flags | (1 << 7) } else { flags }
            } else {
                // children are 2 MiB pages
                flags | HUGE | if pat { 1 << 12 } else { 0 }
            };
            for i in 0..512u64 {
                *child.add(i as usize) = (base + i * step) | child_flags;
            }
            *e = (child as u64) | (*e & (PRESENT | WRITABLE | (1 << 2) | NX));
            flush(addr);
        }
        table = (*e & ADDR_MASK) as *mut u64;
    }
    Some(table.add(((addr >> 12) & 511) as usize))
}

const PWT: u64 = 1 << 3;
const PCD: u64 = 1 << 4;
const PAT4K: u64 = 1 << 7;
static WC_READY: AtomicBool = AtomicBool::new(false);

fn has_pat() -> bool {
    crate::io::cpuid(1, 0).edx & (1 << 16) != 0
}

/// Reprograms PAT entry 1 (selected by PWT=1, PCD=0, PAT=0) from write-through to
/// write-combining. Every CPU must do this, with the same value. Returns false without PAT.
pub fn apply_pat() -> bool {
    if !has_pat() {
        return false;
    }
    unsafe {
        let (lo, hi): (u32, u32);
        asm!("rdmsr", in("ecx") 0x277u32, out("eax") lo, out("edx") hi, options(nomem, nostack));
        let new_lo = (lo & !0x0000_FF00) | (0x01 << 8); // entry 1 = WC
        if new_lo != lo {
            asm!("wbinvd", options(nostack));
            asm!("wrmsr", in("ecx") 0x277u32, in("eax") new_lo, in("edx") hi, options(nomem, nostack));
            asm!("wbinvd", options(nostack));
            flush_all();
        }
    }
    true
}

/// Maps `[base, base+size)` write-combining (graphics framebuffer). On real PCs the
/// firmware usually leaves the framebuffer uncached, which makes every full-screen copy
/// take hundreds of milliseconds; write-combining batches the writes into bursts.
pub fn set_write_combining(base: u64, size: u64) -> bool {
    if !READY.load(Ordering::Acquire) || base == 0 || size == 0 || !apply_pat() {
        return false;
    }
    WC_READY.store(true, Ordering::Release);
    let start = base & !(PAGE - 1);
    let end = (base + size + PAGE - 1) & !(PAGE - 1);
    let mut a = start;
    unsafe {
        while a < end {
            let Some(e) = entry_4k(a) else { return false };
            *e = (*e & !(PCD | PAT4K)) | PWT;
            a += PAGE;
        }
        asm!("wbinvd", options(nostack));
    }
    flush_all();
    true
}

/// For secondary CPUs: same PAT as the boot CPU, if the framebuffer was made WC.
pub fn apply_pat_ap() {
    if WC_READY.load(Ordering::Acquire) {
        apply_pat();
    }
}

/// Unmaps the 4 KiB page containing `addr` and remembers it as a guard page.
pub fn guard_page(addr: u64, label: &'static str) -> bool {
    if !READY.load(Ordering::Acquire) {
        return false;
    }
    let page = addr & !(PAGE - 1);
    let mut g = GUARDS.lock();
    unsafe {
        let Some(e) = entry_4k(page) else {
            return false;
        };
        *e &= !PRESENT;
        flush(page);
    }
    if let Some(slot) = g.iter_mut().find(|s| s.0 == 0) {
        *slot = (page, label);
    }
    true
}

/// Maps a guard page again (before its memory is freed).
pub fn unguard_page(addr: u64) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let page = addr & !(PAGE - 1);
    let mut g = GUARDS.lock();
    unsafe {
        if let Some(e) = entry_4k(page) {
            *e |= PRESENT;
            flush(page);
        }
    }
    if let Some(slot) = g.iter_mut().find(|s| s.0 == page) {
        *slot = (0, "");
    }
}

/// Whether `addr` is mapped (present at every level).
pub fn is_mapped(addr: u64) -> bool {
    unsafe {
        let mut table = (read_cr3() & ADDR_MASK) as *const u64;
        for level in (1..=4u8).rev() {
            let shift = 12 + 9 * (level as u64 - 1);
            let e = *table.add(((addr >> shift) & 511) as usize);
            if e & PRESENT == 0 {
                return false;
            }
            if level == 1 || e & HUGE != 0 {
                return true;
            }
            table = (e & ADDR_MASK) as *const u64;
        }
    }
    false
}

/// Makes sure the device registers in `[base, base+len)` can be reached. Firmware only maps
/// what it used itself: on recent PCs many 64-bit BARs lie far above RAM and are missing from
/// its tables. Pages that are missing are added, identity mapped and uncached; the ones that
/// are there stay as they are.
pub fn map_mmio(base: u64, len: u64) -> bool {
    if base == 0 || len == 0 || base >= 1 << 47 {
        return false;
    }
    if !READY.load(Ordering::Acquire) {
        return is_mapped(base) && is_mapped(base + len - 1);
    }
    let _g = GUARDS.lock();
    let nx = if has_nx() { NX } else { 0 };
    let mut a = base & !(PAGE - 1);
    while a < base + len {
        if !is_mapped(a) {
            unsafe {
                let mut table = (read_cr3() & ADDR_MASK) as *mut u64;
                for level in (2..=4u8).rev() {
                    let shift = 12 + 9 * (level as u64 - 1);
                    let e = table.add(((a >> shift) & 511) as usize);
                    if *e & PRESENT == 0 {
                        let Some(t) = new_table() else { return false };
                        *e = t as u64 | PRESENT | WRITABLE;
                    }
                    table = (*e & ADDR_MASK) as *mut u64;
                }
                *table.add(((a >> 12) & 511) as usize) = a | PRESENT | WRITABLE | PCD | PWT | nx;
                flush(a);
            }
        }
        a += PAGE;
    }
    true
}

/// Registers of a device: never through the cache, whatever the mapping said before.
pub fn set_uncached(base: u64, len: u64) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let _g = GUARDS.lock();
    let mut a = base & !(PAGE - 1);
    while a < base + len {
        unsafe {
            if let Some(e) = entry_4k(a).filter(|e| **e & (PCD | PWT | PAT4K) != PCD | PWT) {
                *e = (*e & !PAT4K) | PCD | PWT;
                flush(a);
            }
        }
        a += PAGE;
    }
}

/// Clears the no-execute bit of the page containing `addr` (and of the tables above it).
pub fn set_executable(addr: u64) {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let _g = GUARDS.lock();
    unsafe {
        let mut table = (read_cr3() & ADDR_MASK) as *mut u64;
        for level in (2..=4u8).rev() {
            let shift = 12 + 9 * (level as u64 - 1);
            let e = table.add(((addr >> shift) & 511) as usize);
            if *e & PRESENT == 0 || *e & HUGE != 0 {
                break;
            }
            *e &= !NX;
            table = (*e & ADDR_MASK) as *mut u64;
        }
        if let Some(e) = entry_4k(addr) {
            *e &= !NX;
        }
        flush(addr);
    }
}

/// Explains a page fault address: "null pointer" or the name of the guard page it hit.
pub fn describe_fault(cr2: u64) -> Option<&'static str> {
    if cr2 < PAGE {
        return Some("puntero nulo");
    }
    let page = cr2 & !(PAGE - 1);
    GUARDS.lock().iter().find(|s| s.0 == page && s.0 != 0).map(|s| s.1)
}

/// Sets up the null guard and the kernel stack guard.
pub fn protect_kernel(stack_bottom: u64) {
    if guard_page(0, "puntero nulo") {
        crate::serial_println!("[OK] Página 0 sin mapear (punteros nulos)");
    }
    // The first whole page inside the stack becomes the guard.
    let g = (stack_bottom + PAGE - 1) & !(PAGE - 1);
    if guard_page(g, "desbordamiento de la pila del kernel") {
        crate::serial_println!("[OK] Página de guarda en la pila del kernel ({:#x})", g);
    }
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

// ---------- User address space ----------

const USER: u64 = 1 << 2;

/// Picks an unused top-level slot (512 GiB each) for user memory, away from the identity
/// map. Returns the slot's base virtual address.
pub fn free_user_slot() -> Option<u64> {
    if !is_ready() {
        return None;
    }
    let pml4 = (read_cr3() & ADDR_MASK) as *const u64;
    (1..256u64).find(|&i| unsafe { *pml4.add(i as usize) } & PRESENT == 0).map(|i| i << 39)
}

/// Maps `size` bytes of physical memory at `phys` to `virt` with user access (every
/// table on the way is new and private to this mapping). Pages from offset `exec_end`
/// on are mapped no-execute.
pub fn map_user(virt: u64, phys: u64, size: u64, exec_end: u64) -> bool {
    if !is_ready() || virt & 0x7F_FFFF_FFFF != 0 {
        return false;
    }
    let nx = if has_nx() { NX } else { 0 };
    unsafe {
        let pml4 = (read_cr3() & ADDR_MASK) as *mut u64;
        let slot = ((virt >> 39) & 511) as usize;
        if *pml4.add(slot) & PRESENT != 0 {
            return false;
        }
        let Some(pdpt) = new_table() else { return false };
        // Linked in before filling, so `unmap_user` can free a partial mapping.
        *pml4.add(slot) = pdpt as u64 | PRESENT | WRITABLE | USER;
        let mut off = 0u64;
        let mut ok = true;
        while off < size {
            let va = virt + off;
            let pdi = ((va >> 30) & 511) as usize;
            if *pdpt.add(pdi) & PRESENT == 0 {
                let Some(pd) = new_table() else { ok = false; break };
                *pdpt.add(pdi) = pd as u64 | PRESENT | WRITABLE | USER;
            }
            let pd = (*pdpt.add(pdi) & ADDR_MASK) as *mut u64;
            let pti = ((va >> 21) & 511) as usize;
            if *pd.add(pti) & PRESENT == 0 {
                let Some(pt) = new_table() else { ok = false; break };
                *pd.add(pti) = pt as u64 | PRESENT | WRITABLE | USER;
            }
            let pt = (*pd.add(pti) & ADDR_MASK) as *mut u64;
            let flags = PRESENT | WRITABLE | USER | if off >= exec_end { nx } else { 0 };
            *pt.add(((va >> 12) & 511) as usize) = (phys + off) | flags;
            off += PAGE;
        }
        flush_all();
        if !ok {
            unmap_user(virt);
        }
        ok
    }
}

/// Maps more pages (`size` bytes of physical memory at `phys`) into the user slot that
/// `map_user` already set up for `virt`, executable. Tables made here are freed by
/// `unmap_user` along with the rest of the slot.
pub fn map_user_more(virt: u64, phys: u64, size: u64) -> bool {
    if !is_ready() || virt & (PAGE - 1) != 0 || phys & (PAGE - 1) != 0 {
        return false;
    }
    unsafe {
        let pml4 = (read_cr3() & ADDR_MASK) as *mut u64;
        let slot = ((virt >> 39) & 511) as usize;
        let e = *pml4.add(slot);
        if e & PRESENT == 0 || e & USER == 0 || ((virt + size - 1) >> 39) & 511 != slot as u64 {
            return false;
        }
        let pdpt = (e & ADDR_MASK) as *mut u64;
        let mut off = 0u64;
        while off < size {
            let va = virt + off;
            let pdi = ((va >> 30) & 511) as usize;
            if *pdpt.add(pdi) & PRESENT == 0 {
                let Some(pd) = new_table() else { return false };
                *pdpt.add(pdi) = pd as u64 | PRESENT | WRITABLE | USER;
            }
            let pd = (*pdpt.add(pdi) & ADDR_MASK) as *mut u64;
            let pti = ((va >> 21) & 511) as usize;
            if *pd.add(pti) & PRESENT == 0 {
                let Some(pt) = new_table() else { return false };
                *pd.add(pti) = pt as u64 | PRESENT | WRITABLE | USER;
            }
            let pt = (*pd.add(pti) & ADDR_MASK) as *mut u64;
            *pt.add(((va >> 12) & 511) as usize) = (phys + off) | PRESENT | WRITABLE | USER;
            off += PAGE;
        }
        flush_all();
        true
    }
}

/// Unmaps pages mapped with `map_user_more` (the tables stay until `unmap_user`).
pub fn unmap_user_more(virt: u64, size: u64) {
    if !is_ready() {
        return;
    }
    unsafe {
        let pml4 = (read_cr3() & ADDR_MASK) as *mut u64;
        let mut off = 0u64;
        while off < size {
            let va = virt + off;
            off += PAGE;
            let e = *pml4.add(((va >> 39) & 511) as usize);
            if e & PRESENT == 0 || e & USER == 0 {
                continue;
            }
            let pe = *((e & ADDR_MASK) as *const u64).add(((va >> 30) & 511) as usize);
            if pe & PRESENT == 0 {
                continue;
            }
            let de = *((pe & ADDR_MASK) as *const u64).add(((va >> 21) & 511) as usize);
            if de & PRESENT == 0 {
                continue;
            }
            *((de & ADDR_MASK) as *mut u64).add(((va >> 12) & 511) as usize) = 0;
        }
        flush_all();
    }
}

/// Removes a user mapping made by `map_user` and frees its tables.
pub fn unmap_user(virt: u64) {
    if !is_ready() {
        return;
    }
    let layout = Layout::from_size_align(4096, 4096).unwrap();
    unsafe {
        let pml4 = (read_cr3() & ADDR_MASK) as *mut u64;
        let slot = ((virt >> 39) & 511) as usize;
        let e = *pml4.add(slot);
        if e & PRESENT == 0 || e & USER == 0 {
            return;
        }
        *pml4.add(slot) = 0;
        flush_all();
        let pdpt = (e & ADDR_MASK) as *mut u64;
        for i in 0..512 {
            let pe = *pdpt.add(i);
            if pe & PRESENT == 0 {
                continue;
            }
            let pd = (pe & ADDR_MASK) as *mut u64;
            for j in 0..512 {
                let de = *pd.add(j);
                if de & PRESENT != 0 {
                    alloc::alloc::dealloc((de & ADDR_MASK) as *mut u8, layout);
                    TABLES.fetch_sub(1, Ordering::Relaxed);
                }
            }
            alloc::alloc::dealloc(pd as *mut u8, layout);
            TABLES.fetch_sub(1, Ordering::Relaxed);
        }
        alloc::alloc::dealloc(pdpt as *mut u8, layout);
        TABLES.fetch_sub(1, Ordering::Relaxed);
    }
}

fn flush_all() {
    unsafe {
        let v = read_cr3();
        asm!("mov cr3, {}", in(reg) v, options(nostack, preserves_flags));
    }
    crate::space::kernel_pages_changed();
}

/// Enables SMEP (the kernel can never execute user pages) when the CPU supports it.
pub fn enable_smep() -> bool {
    if !is_ready() || crate::io::cpuid(0, 0).eax < 7 || crate::io::cpuid(7, 0).ebx & (1 << 7) == 0 {
        return false;
    }
    unsafe {
        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
        cr4 |= 1 << 20;
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack));
    }
    true
}
