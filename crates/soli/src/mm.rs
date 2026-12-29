//! Memory, exceptions and signals of programs whose processes have an address space each
//! (`RunRequest::own_memory`), as on Linux: demand paging, real page permissions, `fork`
//! without copying, mappings at any address (Windows programs need low, fixed ones),
//! exceptions delivered as signals with every register, and 32-bit segments.
//!
//! The rest of Soli's programs share one region instead (see `take_snapshot`); every
//! function here is only called when [`on`] says so.

use super::*;
use alloc::boxed::Box;
use orbyt_kernel::io::FX_BYTES;
use orbyt_kernel::space::{self, crew, Extra, Space, ADDR, NX, OWNED, P, PARKED, TOP, W};

/// Where programs go: the image, `mmap` (downwards) and the main stack.
pub(crate) const IMAGE_BASE: u64 = 0x5555_0000_0000;
const MMAP_TOP: u64 = 0x7E00_0000_0000;
pub(crate) const LOWEST: u64 = 0x1_0000;

#[inline]
pub(crate) fn on() -> bool {
    space::active()
}

/// A file's bytes in whole pages, shared by every private mapping of it. Those of a big file are
/// the file's own, where OrbytOS keeps it (`own`), but for the last page: what comes after its
/// end must read as zeros.
struct FileImg {
    path: String,
    /// The bytes it was made from, while they stay the same.
    from: core::cell::RefCell<alloc::sync::Weak<Vec<u8>>>,
    block: u64,
    /// Bytes of the file, and of the block (whole pages).
    len: u64,
    room: u64,
    /// The file's bytes, held so that they stay as they are (who changes them gets a copy), and
    /// the copy of the last page.
    own: Option<(alloc::sync::Arc<Vec<u8>>, u64)>,
}

impl FileImg {
    /// Address of the page at `at`, below `room`.
    fn page(&self, at: u64) -> u64 {
        match &self.own {
            Some((_, last)) if at + PAGE >= self.room => *last,
            _ => self.block + at,
        }
    }
}

impl Drop for FileImg {
    fn drop(&mut self) {
        let (p, size) = match &self.own {
            Some((_, last)) => (*last, PAGE),
            None => (self.block, self.room),
        };
        unsafe { alloc::alloc::dealloc(p as *mut u8, alloc::alloc::Layout::from_size_align_unchecked(size as usize, 4096)) };
    }
}

static mut IMGS: Vec<Rc<FileImg>> = Vec::new();
/// Unused file images kept for the next process that maps them.
const IMGS_KEEP: u64 = 192 << 20;

/// The image of a file (`hpath` empty: it has no name): an existing one with the same bytes, or
/// a new one.
fn file_img(hpath: &str, data: &Bytes) -> Option<Rc<FileImg>> {
    let imgs = (unsafe { &mut *core::ptr::addr_of_mut!(IMGS) });
    let bytes = |i: &FileImg| unsafe { core::slice::from_raw_parts(i.block as *const u8, i.len as usize) };
    if !hpath.is_empty() {
        if let Some(i) = imgs.iter().position(|i| i.path == hpath) {
            let same = {
                let w = imgs[i].from.borrow();
                w.strong_count() > 0 && core::ptr::eq(w.as_ptr(), alloc::sync::Arc::as_ptr(&data.0))
            };
            if same || bytes(&imgs[i]) == data.as_slice() {
                if !same {
                    *imgs[i].from.borrow_mut() = alloc::sync::Arc::downgrade(&data.0);
                }
                return Some(imgs[i].clone());
            }
            imgs.remove(i); // the file changed: mappings of the old bytes keep them
        }
    }
    let room = (data.len() as u64).div_ceil(PAGE).max(1) * PAGE;
    // Without a name it is not in OrbytOS's files, and may change at any moment.
    let own = !hpath.is_empty() && data.len() >= orbyt_kernel::heap::PAGED && data.as_ptr() as u64 % PAGE == 0;
    if !own && (orbyt_kernel::memory::free_bytes() as u64) < room + (room * 4).clamp(48 << 20, 256 << 20) {
        return None;
    }
    let size = if own { PAGE } else { room };
    let made = unsafe { alloc::alloc::alloc(alloc::alloc::Layout::from_size_align(size as usize, 4096).ok()?) } as u64;
    if made == 0 {
        return None;
    }
    let part = &data[(room - size) as usize..];
    unsafe {
        core::ptr::copy_nonoverlapping(part.as_ptr(), made as *mut u8, part.len());
        core::ptr::write_bytes((made as usize + part.len()) as *mut u8, 0, size as usize - part.len());
    }
    let (block, own) = if own { (data.as_ptr() as u64, Some((data.0.clone(), made))) } else { (made, None) };
    let img = Rc::new(FileImg { path: String::from(hpath), from: core::cell::RefCell::new(alloc::sync::Arc::downgrade(&data.0)), block, len: data.len() as u64, room, own });
    if !hpath.is_empty() {
        let mut idle: u64 = imgs.iter().filter(|i| Rc::strong_count(i) == 1).map(|i| i.room).sum();
        while idle > IMGS_KEEP {
            let Some(i) = imgs.iter().position(|i| Rc::strong_count(i) == 1) else { break };
            idle -= imgs.remove(i).room;
        }
        imgs.push(img.clone());
    }
    Some(img)
}

#[derive(Clone)]
enum Src {
    Anon,
    /// Private view of a file from this byte on.
    File(Rc<FileImg>, u64),
    /// Shared memory: segment and offset (see `Seg`).
    Shared(u64, u64),
    /// Private view of shared memory: shows what others write there, page by page until this
    /// process writes to the page itself (as Linux does; Wine reads its server this way).
    View(u64, u64),
}

#[derive(Clone)]
struct Vma {
    end: u64,
    prot: u8,
    src: Src,
}

impl Vma {
    /// The same mapping starting `by` bytes later.
    fn later(&self, by: u64) -> Vma {
        let src = match &self.src {
            Src::Anon => Src::Anon,
            Src::File(i, o) => Src::File(i.clone(), o + by),
            Src::Shared(s, o) => Src::Shared(*s, o + by),
            Src::View(s, o) => Src::View(*s, o + by),
        };
        Vma { end: self.end, prot: self.prot, src }
    }
}

fn seg_ref(id: u64) {
    if let Some(s) = segs().get_mut(&id) {
        s.refs += 1;
    }
}

/// One process's memory.
pub(crate) struct Mm {
    space: Space,
    vmas: BTreeMap<u64, Vma>,
    brk_start: u64,
    brk: u64,
    /// Where the search for free addresses starts (all taken above it).
    hint: u64,
}

fn mm() -> &'static mut Mm {
    proc().mm.as_mut().expect("proceso sin memoria")
}

/// Page entry bits for a protection.
fn bits(prot: u8, writable: bool) -> u64 {
    if prot & 7 == 0 {
        return PARKED;
    }
    P | if writable && prot & 2 != 0 { W } else { 0 } | if prot & 4 == 0 { NX } else { 0 }
}

impl Mm {
    fn new() -> Option<Mm> {
        Some(Mm { space: Space::new()?, vmas: BTreeMap::new(), brk_start: 0, brk: 0, hint: MMAP_TOP })
    }

    pub(crate) fn activate(&self) {
        self.space.activate();
    }

    fn find(&self, a: u64) -> Option<(u64, &Vma)> {
        self.vmas.range(..=a).next_back().filter(|(_, v)| v.end > a).map(|(&s, v)| (s, v))
    }

    fn split(&mut self, at: u64) {
        let Some((s, v)) = self.find(at) else { return };
        if s == at {
            return;
        }
        let right = v.later(at - s);
        if let Src::Shared(id, _) | Src::View(id, _) = right.src {
            seg_ref(id);
        }
        self.vmas.get_mut(&s).unwrap().end = at;
        self.vmas.insert(at, right);
    }

    fn busy(&self, a: u64, e: u64) -> bool {
        self.vmas.range(..e).next_back().map_or(false, |(_, v)| v.end > a)
    }

    fn drop_pages(&self, a: u64, e: u64) {
        self.space.walk(a, e, |_, p| {
            if *p & OWNED != 0 {
                space::frame_unref(*p & ADDR);
            }
            *p = 0;
        });
    }

    fn remove(&mut self, a: u64, e: u64) {
        self.split(a);
        self.split(e);
        let keys: Vec<u64> = self.vmas.range(a..e).map(|(&k, _)| k).collect();
        if keys.is_empty() {
            return;
        }
        self.drop_pages(a, e);
        for k in keys {
            let v = self.vmas.remove(&k).unwrap();
            if let Src::Shared(id, off) = v.src {
                if v.prot & 2 != 0 {
                    seg_copy(&Map { addr: k, len: v.end - k, seg: id, off, alias: true }, true);
                }
                seg_release(id);
            } else if let Src::View(id, _) = v.src {
                seg_release(id);
            }
        }
        if e > self.hint {
            self.hint = e.min(MMAP_TOP);
        }
    }

    fn insert(&mut self, a: u64, v: Vma) {
        // Anonymous neighbours with the same permissions become one mapping.
        if matches!(v.src, Src::Anon) {
            let (mut a, mut v) = (a, v);
            let same = |x: &Vma, p: u8| matches!(x.src, Src::Anon) && x.prot == p;
            if let Some((&s, x)) = self.vmas.range(..a).next_back() {
                if x.end == a && same(x, v.prot) {
                    self.vmas.remove(&s);
                    a = s;
                }
            }
            if let Some(x) = self.vmas.get(&v.end) {
                if same(x, v.prot) {
                    let old = v.end;
                    v.end = x.end;
                    self.vmas.remove(&old);
                }
            }
            self.vmas.insert(a, v);
        } else {
            self.vmas.insert(a, v);
        }
    }

    /// `len` free bytes ending at or below `top`, as high as possible.
    fn gap(&mut self, len: u64, top: u64) -> Option<u64> {
        let normal = top == MMAP_TOP;
        let mut end = if normal { self.hint } else { top };
        for (&s, v) in self.vmas.range(..end).rev() {
            if v.end < end && end - v.end >= len {
                break;
            }
            end = end.min(s);
        }
        let at = end.checked_sub(len)? & !(PAGE - 1);
        if at < LOWEST {
            return None;
        }
        if normal && len <= 1 << 20 {
            self.hint = at;
        }
        Some(at)
    }

    /// Gives the page of `a` what an access needs. Err: SEGV_MAPERR (1), SEGV_ACCERR (2),
    /// past the end of a file (3) or no memory (4).
    fn fault(&mut self, a: u64, write: bool, exec: bool) -> Result<(), i32> {
        let Some((start, v)) = self.find(a) else { return Err(1) };
        if v.prot & 7 == 0 || (write && v.prot & 2 == 0) || (exec && v.prot & 4 == 0) {
            return Err(2);
        }
        let page = a & !(PAGE - 1);
        let e = self.space.get(page);
        let phys = e & ADDR;
        let sp = &self.space;
        let put = |e: u64| if sp.set(page, e) { Ok(()) } else { Err(4) };
        if e & (P | PARKED) != 0 {
            let own = e & OWNED;
            let shared = matches!(v.src, Src::Shared(..));
            if !write || shared || (own != 0 && space::frame_refs(phys) == 1) {
                let w = shared || (own != 0 && space::frame_refs(phys) == 1);
                return put(phys | own | bits(v.prot, w));
            }
            let n = space::frame_alloc(false).ok_or(4)?;
            unsafe { core::ptr::copy_nonoverlapping(phys as *const u8, n as *mut u8, PAGE as usize) };
            if own != 0 {
                space::frame_unref(phys);
            }
            return put(n | OWNED | bits(v.prot, true));
        }
        match &v.src {
            Src::Anon => {
                let n = space::frame_alloc(true).ok_or(4)?;
                put(n | OWNED | bits(v.prot, true))
            }
            Src::File(img, off) => {
                let at = off + (page - start);
                if at >= img.room {
                    return Err(3);
                }
                if write {
                    let n = space::frame_alloc(false).ok_or(4)?;
                    unsafe { core::ptr::copy_nonoverlapping(img.page(at) as *const u8, n as *mut u8, PAGE as usize) };
                    return put(n | OWNED | bits(v.prot, true));
                }
                // Its neighbours too: programs run through their code page after page.
                let from = (page & !0xFFFF).max(start);
                let to = ((page & !0xFFFF) + 0x1_0000).min(v.end);
                for p in (from..to).step_by(PAGE as usize) {
                    let at = off + (p - start);
                    if at < img.room && (p == page || sp.get(p) == 0) && !sp.set(p, img.page(at) | bits(v.prot, false)) {
                        return Err(4);
                    }
                }
                Ok(())
            }
            Src::Shared(id, off) => {
                let at = off + (page - start);
                match segs().get(id) {
                    Some(s) if s.block != 0 && at < s.blen => put((s.block + at) | bits(v.prot, true)),
                    _ => Err(3),
                }
            }
            Src::View(id, off) => {
                let at = off + (page - start);
                let from = match segs().get(id) {
                    Some(s) if s.block != 0 && at < s.blen => s.block + at,
                    _ => return Err(3),
                };
                if !write {
                    return put(from | bits(v.prot, false));
                }
                let n = space::frame_alloc(false).ok_or(4)?;
                unsafe { core::ptr::copy_nonoverlapping(from as *const u8, n as *mut u8, PAGE as usize) };
                put(n | OWNED | bits(v.prot, true))
            }
        }
    }

    /// Whether every byte of `a..a + len` is mapped with the permission.
    fn covers(&self, a: u64, len: u64, write: bool) -> bool {
        let Some(e) = a.checked_add(len) else { return false };
        let mut at = a;
        while at < e {
            match self.find(at) {
                Some((_, v)) if v.prot & 7 != 0 && (!write || v.prot & 2 != 0) => at = v.end,
                _ => return false,
            }
        }
        true
    }

    fn protect(&mut self, a: u64, e: u64, prot: u8) -> i64 {
        // All of it must be mapped.
        let mut at = a;
        while at < e {
            match self.find(at) {
                Some((_, v)) => at = v.end,
                None => return -ENOMEM,
            }
        }
        self.split(a);
        self.split(e);
        let keys: Vec<u64> = self.vmas.range(a..e).map(|(&k, _)| k).collect();
        for k in keys {
            // Gone: it had this permission already and the one before it was joined to it.
            let Some(mut v) = self.vmas.remove(&k) else { continue };
            if v.prot != prot {
                v.prot = prot;
                let shared = matches!(v.src, Src::Shared(..));
                self.space.walk(k, v.end, |_, p| {
                    let (phys, own) = (*p & ADDR, *p & OWNED);
                    let w = shared || (own != 0 && space::frame_refs(phys) == 1);
                    *p = phys | own | bits(prot, w) | 4;
                });
            }
            self.insert(k, v);
        }
        0
    }

    fn fork(&mut self) -> Option<Mm> {
        let mut c = Mm::new()?;
        c.brk_start = self.brk_start;
        c.brk = self.brk;
        c.hint = self.hint;
        c.vmas = self.vmas.clone();
        for v in self.vmas.values() {
            if let Src::Shared(id, _) | Src::View(id, _) = v.src {
                seg_ref(id);
            }
        }
        let mut ok = true;
        for (&s, v) in &self.vmas {
            if matches!(v.src, Src::Shared(..)) {
                continue; // the child finds them when it touches them
            }
            self.space.walk(s, v.end, |a, p| {
                if *p & OWNED == 0 {
                    return; // pages of a file: found again
                }
                *p &= !W;
                if ok && c.space.set(a, *p) {
                    space::frame_ref(*p & ADDR);
                } else {
                    ok = false;
                }
            });
        }
        ok.then_some(c)
    }
}

impl Drop for Mm {
    fn drop(&mut self) {
        self.remove(0, TOP);
    }
}

// ───────────── Used by the rest of Soli ─────────────

/// Page fault of the kernel itself in the running process's memory.
pub(crate) fn kernel_fault(a: u64, write: bool) -> bool {
    if unsafe { CUR } == NONE {
        return false;
    }
    match proc().mm.as_mut() {
        Some(m) => m.fault(a, write, false).is_ok(),
        None => false,
    }
}

pub(crate) fn range_ok(a: u64, len: u64, write: bool) -> bool {
    (unsafe { CUR }) != NONE && proc().mm.as_ref().map_or(false, |m| m.covers(a, len, write))
}

/// How much of `len` bytes at `a` is mapped.
pub(crate) fn clamp(a: u64, len: u64) -> u64 {
    let end = a.saturating_add(len);
    let mut at = a;
    while at < end {
        match mm().find(at) {
            Some((_, v)) => at = v.end,
            None => break,
        }
    }
    if at == a {
        len
    } else {
        at.min(end) - a
    }
}

/// Where a shared address lives: (segment, offset).
pub(crate) fn shared_key(p: &Proc, a: u64) -> Option<(u64, u64)> {
    let (s, v) = p.mm.as_ref()?.find(a)?;
    match v.src {
        Src::Shared(id, off) => Some((id, off + (a - s))),
        _ => None,
    }
}

/// Segment `id`'s memory moved: every process finds it again.
pub(crate) fn segment_moved(id: u64) {
    for p in tasks().iter() {
        let Some(m) = &p.mm else { continue };
        for (&s, v) in &m.vmas {
            if matches!(v.src, Src::Shared(i, _) | Src::View(i, _) if i == id) {
                m.space.walk(s, v.end, |_, p| {
                    if *p & OWNED == 0 {
                        *p = 0;
                    }
                });
            }
        }
    }
}

/// Copies between a kernel buffer and another process's memory. Returns the bytes done.
pub(crate) fn other(pi: usize, a: u64, buf: &mut [u8], write: bool) -> usize {
    let mut n = 0;
    while n < buf.len() {
        let at = a + n as u64;
        let Some(m) = tasks()[pi].mm.as_mut() else { break };
        if m.fault(at, write, false).is_err() {
            break;
        }
        let k = (m.space.get(at & !(PAGE - 1)) & ADDR) + at % PAGE;
        let l = ((PAGE - at % PAGE) as usize).min(buf.len() - n);
        unsafe {
            if write {
                core::ptr::copy_nonoverlapping(buf[n..].as_ptr(), k as *mut u8, l);
            } else {
                core::ptr::copy_nonoverlapping(k as *const u8, buf[n..].as_mut_ptr(), l);
            }
        }
        n += l;
    }
    n
}

/// /proc/<pid>/maps
pub(crate) fn maps(p: &Proc) -> String {
    let mut s = String::new();
    let Some(m) = &p.mm else { return s };
    for (&a, v) in &m.vmas {
        let b = |f: u8, c: char| if v.prot & f != 0 { c } else { '-' };
        let (kind, off, name) = match &v.src {
            Src::Anon => ('p', 0, ""),
            Src::File(i, o) => ('p', *o, i.path.as_str()),
            Src::Shared(_, o) => ('s', *o, ""),
            Src::View(_, o) => ('p', *o, ""),
        };
        let name = name.strip_prefix(root().as_str()).unwrap_or(name);
        s.push_str(&format!("{:x}-{:x} {}{}{}{} {:08x} 00:00 0 {}\n", a, v.end, b(1, 'r'), b(2, 'w'), b(4, 'x'), kind, off, name));
    }
    s
}

/// A new, empty memory for the running process, active, with room for a program image.
/// Returns (base, size) of the region `install_image` fills.
pub(crate) fn fresh(brk_off: u64) -> Option<(u64, u64)> {
    let mut m = Mm::new()?;
    let size = brk_off + (1 << 30) + STACK_BYTES;
    let base = IMAGE_BASE;
    m.insert(base, Vma { end: base + brk_off, prot: 7, src: Src::Anon });
    m.insert(base + size - STACK_BYTES - PAGE, Vma { end: base + size, prot: 7, src: Src::Anon });
    m.brk_start = base + brk_off;
    m.brk = m.brk_start;
    m.activate();
    space::set_ldt(&[]);
    let p = proc();
    p.ldt = Vec::new();
    p.mm = Some(m);
    Some((base, size))
}

/// Room for a program with fixed addresses.
pub(crate) fn room(lo: u64, hi: u64) {
    if on() {
        mm().insert(lo & !(PAGE - 1), Vma { end: round(hi), prot: 7, src: Src::Anon });
    }
}

/// Maps `len` bytes from `off` of a program's file at `at`, in the running process's new memory:
/// every process of the same program shares them (only what one changes is copied). `bss`: what
/// is left of the last page reads as zeros. False: not possible, the bytes must be copied.
pub(crate) fn map_program(hpath: &str, data: &Bytes, at: u64, off: u64, len: u64, bss: bool) -> bool {
    if (at | off) & (PAGE - 1) != 0 || len == 0 || off + len > data.len() as u64 {
        return false;
    }
    let Some(img) = file_img(hpath, data) else { return false };
    let end = at + round(len);
    let m = mm();
    m.remove(at, end);
    m.insert(at, Vma { end, prot: 7, src: Src::File(img, off) });
    if bss && at + len < end {
        unsafe { core::ptr::write_bytes((at + len) as *mut u8, 0, (end - at - len) as usize) };
    }
    true
}

/// Files read in one go from this size on are shared by the processes that read the same.
const PIECE: u64 = 1 << 20;

/// `pread` of a big piece of a file to fresh memory. Windows' programs keep their parts in the
/// file at places that no page can show, so Wine reads them: each process of Chrome, VS Code or
/// Discord would have its own copy of hundreds of MB. Here the second one that reads a piece gets
/// the pages of the first (what one changes is copied). Returns how many bytes it has placed.
pub(crate) fn place(f: &OpenFile, buf: u64, len: u64, off: u64) -> u64 {
    let n = len.min((f.data.len() as u64).saturating_sub(off)) & !(PAGE - 1);
    if n < PIECE || buf & (PAGE - 1) != 0 || f.hpath.is_empty() {
        return 0;
    }
    let prot = match mm().find(buf) {
        Some((_, v)) if v.end >= buf + n && v.prot & 2 != 0 && matches!(v.src, Src::Anon) => v.prot,
        _ => return 0,
    };
    let part = &f.data[off as usize..(off + n) as usize];
    let imgs = unsafe { &mut *core::ptr::addr_of_mut!(IMGS) };
    let name = format!("{}\0{:x}+{:x}", f.hpath, off, n);
    let held = imgs.iter().position(|i| i.path == name).and_then(|i| {
        let img = &imgs[i];
        let same = {
            let w = img.from.borrow();
            w.strong_count() > 0 && core::ptr::eq(w.as_ptr(), alloc::sync::Arc::as_ptr(&f.data.0))
        };
        if same || unsafe { core::slice::from_raw_parts(img.block as *const u8, n as usize) } == part {
            *img.from.borrow_mut() = alloc::sync::Arc::downgrade(&f.data.0);
            return Some(img.clone());
        }
        imgs.remove(i);
        None
    });
    let img = match held {
        Some(i) => i,
        None => {
            if (orbyt_kernel::memory::free_bytes() as u64) < n + (48 << 20) {
                return 0;
            }
            let Ok(layout) = alloc::alloc::Layout::from_size_align(n as usize, 4096) else { return 0 };
            let block = unsafe { alloc::alloc::alloc(layout) } as u64;
            if block == 0 {
                return 0;
            }
            unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), block as *mut u8, n as usize) };
            let from = core::cell::RefCell::new(alloc::sync::Arc::downgrade(&f.data.0));
            let img = Rc::new(FileImg { path: name, from, block, len: n, room: n, own: None });
            let mut idle: u64 = imgs.iter().filter(|i| Rc::strong_count(i) == 1).map(|i| i.room).sum();
            while idle > IMGS_KEEP {
                let Some(i) = imgs.iter().position(|i| Rc::strong_count(i) == 1) else { break };
                idle -= imgs.remove(i).room;
            }
            imgs.push(img.clone());
            img
        }
    };
    let m = mm();
    m.remove(buf, buf + n);
    m.insert(buf, Vma { end: buf + n, prot, src: Src::File(img, 0) });
    n
}

/// A new first process inside the running session. The one that runs now stays as it is.
pub(crate) fn join(req: &RunRequest) -> Result<i64, String> {
    if tasks().len() >= MAX_PROCS {
        return Err(String::from("hay demasiados procesos abiertos"));
    }
    let links = tasks().iter().find(|p| p.links_dirty).or(tasks().first()).map(|p| p.links.clone()).unwrap_or_else(|| Rc::new(load_links()));
    let cwd = normalize("/", if req.cwd.is_empty() { "/" } else { &req.cwd });
    let path = which(&links, &cwd, &req.program).ok_or_else(|| format!("{}: orden no encontrada en el sistema Linux", req.program))?;
    let mut argv = vec![if req.program.contains('/') { path.clone() } else { req.program.clone() }];
    argv.extend(req.args.iter().cloned());
    let env = environment(req, &cwd);
    let img = prepare_image(&links, &cwd, &path, argv, true)?;
    let pid = new_id();
    let mut p = Proc::new(pid, 0, cwd, links);
    p.fds = (0..3).map(|i| Some(Rc::new(RefCell::new(if i == 0 { Handle::Null } else { Handle::Tty(i) })))).collect();
    let was = unsafe { CUR };
    tasks().push(p);
    moved();
    unsafe { CUR = tasks().len() - 1 };
    let made = fresh(img.brk_off).map(|(base, size)| install_image(&img, base as *mut u8, base, size, &env));
    if let Some((entry, rsp)) = made {
        let t = &mut proc().threads[0];
        t.regs.rcx = entry;
        t.regs.r11 = 0x202;
        t.rsp = rsp;
        t.fx[0..2].copy_from_slice(&0x037Fu16.to_le_bytes()); // FCW
        t.fx[24..28].copy_from_slice(&0x1F80u32.to_le_bytes()); // MXCSR
        t.state = ready();
    }
    unsafe { CUR = was };
    if was != NONE {
        let p = proc();
        if let Some(m) = &p.mm {
            m.activate();
        }
        space::set_ldt(&p.ldt);
    }
    if made.is_none() {
        tasks().pop();
        return Err(String::from("no hay memoria para el programa"));
    }
    Ok(pid)
}

pub(crate) fn fork_current(child: &mut Proc) -> bool {
    match mm().fork() {
        Some(m) => {
            child.mm = Some(m);
            child.ldt = proc().ldt.clone();
            // The parent's pages became read-only: forget what the CPU remembers of them.
            mm().activate();
            true
        }
        None => false,
    }
}

/// The process with the most memory of its own (never Wine's server: every Windows program
/// needs it).
fn biggest() -> usize {
    let own = |p: &Proc| {
        let mut n = 0u64;
        let Some(m) = p.mm.as_ref().filter(|_| !p.exe.ends_with("/wineserver")) else { return 0 };
        for (&s, v) in &m.vmas {
            m.space.walk(s, v.end, |_, e| n += (*e & OWNED != 0 && space::frame_refs(*e & ADDR) == 1) as u64);
        }
        n + 1
    };
    (0..tasks().len()).max_by_key(|&i| own(&tasks()[i])).unwrap_or(0)
}

/// Writes in the log which processes have the memory, and in what.
fn who_uses() {
    for p in tasks().iter() {
        let Some(m) = &p.mm else { continue };
        let (mut own, mut kinds, mut big) = (0u64, [0u64; 4], Vec::new());
        for (&s, v) in &m.vmas {
            let mut n = 0;
            m.space.walk(s, v.end, |_, e| n += (*e & OWNED != 0 && space::frame_refs(*e & ADDR) == 1) as u64);
            own += n;
            kinds[match v.src {
                Src::Anon => 0,
                Src::File(..) => 1,
                Src::Shared(..) => 2,
                Src::View(..) => 3,
            }] += n;
            big.push((n, s, v.end, v.prot));
        }
        if own < 8 << 8 {
            continue;
        }
        big.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        let list: String = big.iter().take(9).map(|b| format!(" {:#x}+{:#x}/{}={}", b.1, b.2 - b.1, b.3, b.0 >> 8)).collect();
        orbyt_kernel::serial_println!("[SOLI] {} {}: {} MiB suyos (sueltos {}, de archivo {}) |{}", p.pid, p.exe, own >> 8, kinds[0] >> 8, kinds[1] >> 8, list);
    }
    let kept: u64 = unsafe { &*core::ptr::addr_of!(IMGS) }.iter().filter(|i| i.own.is_none()).map(|i| i.room).sum();
    orbyt_kernel::serial_println!("[SOLI] partes de archivos compartidas: {} MiB", kept >> 20);
}

/// Unused file images go when the program ends.
pub(crate) fn end() {
    *(unsafe { &mut *core::ptr::addr_of_mut!(IMGS) }) = Vec::new();
}

// ───────────── Memory calls ─────────────

fn round(v: u64) -> u64 {
    v.saturating_add(PAGE - 1) & !(PAGE - 1)
}

pub(crate) fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: i64, off: u64) -> i64 {
    let len = round(len);
    if len == 0 || off & (PAGE - 1) != 0 || flags & 3 == 0 {
        return -EINVAL;
    }
    let noreplace = flags & 0x10_0000 != 0;
    let fixed = flags & 0x10 != 0 || noreplace;
    let m = mm();
    let at = if fixed {
        if addr & (PAGE - 1) != 0 {
            return -EINVAL;
        }
        if addr.saturating_add(len) > TOP {
            return -ENOMEM;
        }
        if addr < 0x1000 {
            return -EPERM;
        }
        if noreplace && m.busy(addr, addr + len) {
            return -EEXIST;
        }
        addr
    } else {
        let hint = addr & !(PAGE - 1);
        if hint >= LOWEST && hint.saturating_add(len) <= TOP && !m.busy(hint, hint + len) && !space::taken(hint) {
            hint
        } else {
            let top = if flags & 0x40 != 0 { 1 << 31 } else { MMAP_TOP };
            match m.gap(len, top) {
                Some(a) => a,
                None => return -ENOMEM,
            }
        }
    };
    if space::taken(at) || space::taken(at + len - 1) {
        return -ENOMEM;
    }
    let shared = flags & 3 != 2;
    let src = if flags & 0x20 != 0 {
        if shared {
            let id = new_id() as u64;
            segs().insert(id, Seg { backing: Backing::Anon(Vec::new()), refs: 1, sysv: None, block: 0, blen: 0, ino: 0 });
            if !seg_block(id, len) {
                segs().remove(&id);
                return -ENOMEM;
            }
            Src::Shared(id, 0)
        } else {
            Src::Anon
        }
    } else {
        let h = match proc().handle(fd as u64) {
            Ok(h) => h,
            Err(e) => return e,
        };
        let h = match cam::mapped(&h).map(Ok).unwrap_or_else(|| snd::mapped(&h, off)) {
            Ok(h) => h,
            Err(e) => return e,
        };
        if shared {
            let ino = match &*h.borrow() {
                Handle::File(f) if prot & 2 != 0 && !f.write => {
                    let _ = f;
                    return -EACCES;
                }
                Handle::File(f) => f.ino,
                _ => return -ENODEV,
            };
            let old = segs()
                .iter()
                .find(|(_, s)| matches!(&s.backing, Backing::File(x) if Rc::ptr_eq(x, &h) || (ino != 0 && s.ino == ino)))
                .map(|(&k, _)| k);
            let id = old.unwrap_or_else(|| {
                let id = new_id() as u64;
                segs().insert(id, Seg { backing: Backing::File(h.clone()), refs: 0, sysv: None, block: 0, blen: 0, ino });
                id
            });
            if !seg_block(id, off + len) {
                if old.is_none() {
                    segs().remove(&id);
                }
                return -ENOMEM;
            }
            seg_ref(id);
            Src::Shared(id, off)
        } else {
            let mut hb = h.borrow_mut();
            match &mut *hb {
                Handle::File(f) if block_of(f.ino).is_some() => {
                    let id = block_of(f.ino).unwrap();
                    drop(hb);
                    if !seg_block(id, off + len) {
                        return -ENOMEM;
                    }
                    seg_ref(id);
                    Src::View(id, off)
                }
                Handle::File(f) => {
                    // Bytes written through a shared mapping of the file count too.
                    let n = f.data.len();
                    block_read(f, 0, n);
                    match file_img(&f.hpath, &f.data) {
                        Some(i) => Src::File(i, off),
                        None => return -ENOMEM,
                    }
                }
                Handle::Zero => Src::Anon,
                _ => return -ENODEV,
            }
        }
    };
    let m = mm();
    m.remove(at, at + len);
    m.insert(at, Vma { end: at + len, prot: prot as u8 & 7, src });
    at as i64
}

pub(crate) fn munmap(addr: u64, len: u64) -> i64 {
    if addr & (PAGE - 1) != 0 || len == 0 || addr.saturating_add(len) > TOP {
        return -EINVAL;
    }
    mm().remove(addr, addr + round(len));
    0
}

pub(crate) fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if addr & (PAGE - 1) != 0 {
        return -EINVAL;
    }
    if len == 0 {
        return 0;
    }
    mm().protect(addr, addr.saturating_add(round(len)).min(TOP), prot as u8 & 7)
}

pub(crate) fn madvise(addr: u64, len: u64, advice: u64) -> i64 {
    // MADV_DONTNEED / MADV_FREE / MADV_REMOVE: private pages go back to what they were.
    if matches!(advice, 4 | 8 | 9) {
        let e = addr.saturating_add(round(len));
        let m = mm();
        for (&s, v) in m.vmas.range(..e) {
            if v.end > addr && !matches!(v.src, Src::Shared(..)) {
                m.drop_pages(s.max(addr), v.end.min(e));
            }
        }
    }
    0
}

pub(crate) fn mremap(old: u64, old_len: u64, new_len: u64, flags: u64, to: u64) -> i64 {
    let (old_len, new_len) = (round(old_len), round(new_len));
    let m = mm();
    if old & (PAGE - 1) != 0 || new_len == 0 {
        return -EINVAL;
    }
    let Some((s, v)) = m.find(old) else { return -EFAULT };
    if v.end < old + old_len || old_len == 0 {
        return -EFAULT;
    }
    if flags & 2 == 0 {
        if new_len <= old_len {
            m.remove(old + new_len, old + old_len);
            return old as i64;
        }
        if v.end == old + old_len && !m.busy(old + old_len, old + new_len) && matches!(v.src, Src::Anon) {
            let prot = v.prot;
            m.insert(old + old_len, Vma { end: old + new_len, prot, src: Src::Anon });
            return old as i64;
        }
        if flags & 1 == 0 {
            return -ENOMEM;
        }
    }
    let mut nv = v.later(old - s);
    if let Src::View(id, _) = nv.src {
        seg_ref(id);
    }
    if let Src::Shared(id, off) = nv.src {
        if !seg_block(id, off + new_len) {
            return -ENOMEM;
        }
        seg_ref(id);
    }
    let at = if flags & 2 != 0 {
        mm().remove(to, to + new_len);
        to
    } else {
        match mm().gap(new_len, MMAP_TOP) {
            Some(a) => a,
            None => return -ENOMEM,
        }
    };
    let m = mm();
    // The pages move; nothing is copied.
    let mut moved: Vec<(u64, u64)> = Vec::new();
    let keep = old_len.min(new_len);
    m.space.walk(old, old + keep, |a, p| {
        moved.push((at + (a - old), *p));
        *p = 0;
    });
    m.remove(old, old + old_len);
    nv.end = at + new_len;
    m.insert(at, nv);
    for (a, e) in moved {
        m.space.set(a, e);
    }
    at as i64
}

pub(crate) fn brk(addr: u64) -> i64 {
    let m = mm();
    if addr < m.brk_start || addr > m.brk_start + (1 << 30) - (16 << 20) {
        return m.brk as i64;
    }
    let (from, to) = (round(m.brk), round(addr));
    if to > from {
        m.insert(from, Vma { end: to, prot: 3, src: Src::Anon });
    } else if to < from {
        m.remove(to, from);
    }
    m.brk = addr;
    addr as i64
}

pub(crate) fn msync(addr: u64, len: u64) -> i64 {
    let e = addr.saturating_add(len);
    for (&s, v) in mm().vmas.range(..e) {
        if v.end > addr && v.prot & 2 != 0 {
            if let Src::Shared(id, off) = v.src {
                seg_copy(&Map { addr: s, len: v.end - s, seg: id, off, alias: true }, true);
            }
        }
    }
    0
}

pub(crate) fn mincore(addr: u64, len: u64, vec: u64) -> i64 {
    let n = round(len) / PAGE;
    let v: Vec<u8> = (0..n).map(|i| (mm().space.get(addr + i * PAGE) & P != 0) as u8).collect();
    if !mm().covers(addr, len, false) {
        return -ENOMEM;
    }
    if put(vec, &v) {
        0
    } else {
        -EFAULT
    }
}

/// process_vm_readv / process_vm_writev
pub(crate) fn vm_rw(a: [u64; 6], write: bool) -> i64 {
    let Some(pi) = tasks().iter().position(|p| p.pid == a[0] as i64) else { return -ESRCH };
    let (Some(local), Some(remote)) = (iovecs(a[1], a[2]), iovecs(a[3], a[4])) else { return -EFAULT };
    let total: u64 = local.iter().map(|x| x.1).sum::<u64>().min(remote.iter().map(|x| x.1).sum()).min(64 << 20);
    let mut buf = vec![0u8; total as usize];
    if write {
        let mut n = 0;
        for (p, l) in &local {
            let l = (*l as usize).min(buf.len() - n);
            let Some(s) = uslice(*p, l as u64) else { return -EFAULT };
            buf[n..n + l].copy_from_slice(s);
            n += l;
        }
    }
    let mut n = 0;
    for (p, l) in &remote {
        let l = (*l as usize).min(buf.len() - n);
        let d = other(pi, *p, &mut buf[n..n + l], write);
        n += d;
        if d < l {
            break;
        }
    }
    if n == 0 && total > 0 {
        return -EFAULT;
    }
    if !write {
        let mut k = 0;
        for (p, l) in &local {
            let l = (*l as usize).min(n - k);
            if !put(*p, &buf[k..k + l]) {
                return -EFAULT;
            }
            k += l;
        }
    }
    n as i64
}

// ───────────── Segments ─────────────

fn descriptor(d: &[u8]) -> (u32, u64) {
    let w = |i: usize| u32::from_le_bytes(d[i * 4..i * 4 + 4].try_into().unwrap()) as u64;
    let (n, base, limit, fl) = (w(0) as u32, w(1), w(2), w(3));
    let b = |i: u64| fl >> i & 1;
    if base == 0 && limit == 0 && b(5) == 1 && b(3) == 1 {
        return (n, 0);
    }
    let access = 1 | (1 - b(3)) << 1 | (fl >> 1 & 3) << 2 | 1 << 4 | 3 << 5 | (1 - b(5)) << 7;
    let v = (limit & 0xFFFF) | (base & 0xFF_FFFF) << 16 | access << 40 | (limit >> 16 & 0xF) << 48 | b(6) << 52 | b(0) << 54 | b(4) << 55 | (base >> 24) << 56;
    (n, v)
}

pub(crate) fn modify_ldt(func: u64, ptr: u64, bytes: u64) -> i64 {
    match func {
        0 => {
            let v: Vec<u8> = proc().ldt.iter().flat_map(|d| d.to_le_bytes()).take(bytes as usize).collect();
            if put(ptr, &v) {
                v.len() as i64
            } else {
                -EFAULT
            }
        }
        2 => 0,
        1 | 0x11 => {
            let Some(d) = uslice(ptr, 16) else { return -EFAULT };
            let (n, v) = descriptor(d);
            if n >= 8192 {
                return -EINVAL;
            }
            let p = proc();
            if p.ldt.len() <= n as usize {
                p.ldt.resize(n as usize + 1, 0);
            }
            p.ldt[n as usize] = v;
            if let Some(m) = &p.mm {
                crew::recall_space(&m.space); // they get the new table when they go on
            }
            space::set_ldt(&p.ldt);
            0
        }
        _ => -ENOSYS,
    }
}

pub(crate) fn set_thread_area(ptr: u64) -> i64 {
    let Some(d) = uslice(ptr, 16) else { return -EFAULT };
    let (n, v) = descriptor(d);
    let p = proc();
    let t = &mut p.threads[p.cur];
    let i = if n == u32::MAX {
        match t.tls.iter().position(|&x| x == 0) {
            Some(i) => {
                put(ptr, &(12 + i as u32).to_le_bytes());
                i
            }
            None => return -ESRCH,
        }
    } else if (12..15).contains(&n) {
        n as usize - 12
    } else {
        return -EINVAL;
    };
    t.tls[i] = v;
    space::set_tls(i, v);
    0
}

pub(crate) fn arch_prctl(code: u64, addr: u64) -> i64 {
    let mut x = space::save_extra();
    match code {
        0x1001 | 0x1002 => {
            if addr >= TOP {
                return -EPERM;
            }
            if code == 0x1001 {
                (x.gs, x.gs_base) = (0, addr);
            } else {
                (x.fs, x.fs_base) = (0, addr);
            }
            space::load_extra(&x);
            0
        }
        0x1003 | 0x1004 => {
            let v = if code == 0x1003 { x.fs_base } else { x.gs_base };
            if put(addr, &v.to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        _ => -EINVAL,
    }
}

// ───────────── Exceptions and signals ─────────────

const SIGILL: u64 = 4;
const SIGTRAP: u64 = 5;
const SIGBUS: u64 = 7;
const SIGFPE: u64 = 8;
const SI_KERNEL: i32 = 0x80;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;

/// Exceptions the program raised, for the test log.
static mut LOGGED: u32 = 0;

/// The program is clearing memory that it has not used yet, which is zero already: goes past it
/// instead of giving it pages. Wine clears a table of 1 MB for every 4 GB of addresses that a
/// program sets aside, and each process of Chrome or VS Code sets aside a terabyte.
fn skip_zeros(f: &mut SysFrame, x: &space::Fault) -> bool {
    /// `rep stosq`: how musl's `memset` and `calloc` clear.
    const STOSQ: [u8; 3] = [0xF3, 0x48, 0xAB];
    if x.error & 3 != 2 || x.rax != 0 || x.addr != f.rdi || x.addr & (PAGE - 1) != 0 || f.r11 & 0x400 != 0 {
        return false;
    }
    let mut e = space::save_extra();
    if !e.full || e.cs != 0x33 || e.rcx < 16 * PAGE / 8 || e.rcx > TOP / 8 {
        return false;
    }
    let m = mm();
    if !m.covers(f.rcx, 3, false) || unsafe { core::ptr::read_unaligned(f.rcx as *const [u8; 3]) } != STOSQ {
        return false;
    }
    let end = match m.find(x.addr) {
        Some((_, v)) if v.prot & 2 != 0 && matches!(v.src, Src::Anon) => v.end.min((f.rdi + e.rcx * 8) & !(PAGE - 1)),
        _ => return false,
    };
    let mut at = f.rdi;
    while at < end && m.space.get(at) == 0 {
        at += PAGE;
    }
    if at - f.rdi < 16 * PAGE {
        return false;
    }
    e.rcx -= (at - f.rdi) / 8;
    f.rdi = at;
    space::load_extra(&e);
    true
}

/// The program's code was interrupted: by an exception, or by the timer.
pub(crate) fn on_fault(f: &mut SysFrame) -> i64 {
    let x = space::fault();
    if x.vector == 14 {
        if skip_zeros(f, &x) {
            return x.rax as i64;
        }
        let r = mm().fault(x.addr, x.error & 2 != 0, x.error & 16 != 0);
        match r {
            Ok(()) => return x.rax as i64,
            Err(4) => {
                who_uses();
                let i = biggest();
                if tasks().len() == 1 {
                    usermode::kill_program(usermode::KILLED_FAULT, format!("sin memoria para {:#x} (usa {} MiB)", x.addr, space::frames_used() >> 20))
                }
                // Only the one that has the most ends; the rest go on with what it leaves.
                let cur = unsafe { CUR };
                unsafe { CUR = i };
                let name = crate::kits::who();
                unsafe { CUR = cur };
                orbyt_kernel::serial_println!("[SOLI] sin memoria para {:#x}: se cierra {} ({})", x.addr, tasks()[i].pid, name);
                crate::kits::notify("Soli", "No queda memoria", &format!("{} era lo que más ocupaba y se ha cerrado.", name));
                if i == cur {
                    return exit_process(f, SIGKILL as i32);
                }
                signal_task(i, SIGKILL);
                return x.rax as i64;
            }
            Err(3) => return raise(f, SIGBUS, 2, x.addr, x),
            Err(c) => return raise(f, SIGSEGV, c, x.addr, x),
        }
    }
    match x.vector {
        space::TICK => {
            vdso::sync();
            extra::fire_timers();
            service_windows();
            apply_wakes();
            wake_due(false);
            let p = proc();
            if timer::uptime_ms().saturating_sub(p.slice_start) >= SLICE_MS && others_runnable() {
                let r = switch_thread(f, TState::Runnable, x.rax as i64);
                return deliver_signals(f, r);
            }
            deliver_signals(f, x.rax as i64)
        }
        // `int 0x80` from 64-bit code: the 32-bit call that adds a segment for this thread is
        // the only one with no 64-bit twin (Wine makes it for 32-bit programs).
        13 if x.error == 0x402 && uslice(f.rcx, 2).map_or(false, |b| b == [0xCD, 0x80]) => {
            f.rcx += 2;
            if x.rax as u32 == 243 {
                set_thread_area(f.rbx & 0xFFFF_FFFF)
            } else {
                orbyt_kernel::serial_println!("[SOLI] int 0x80 con llamada {}", x.rax as u32);
                -ENOSYS
            }
        }
        0 => raise(f, SIGFPE, 1, f.rcx, x),
        1 => raise(f, SIGTRAP, 2, f.rcx, x),
        3 => raise(f, SIGTRAP, SI_KERNEL, 0, x),
        6 => raise(f, SIGILL, 2, f.rcx, x),
        16 | 19 => raise(f, SIGFPE, 7, f.rcx, x),
        12 | 17 => raise(f, SIGBUS, 1, 0, x),
        _ => raise(f, SIGSEGV, SI_KERNEL, 0, x),
    }
}

fn raise(f: &mut SysFrame, sig: u64, code: i32, addr: u64, x: space::Fault) -> i64 {
    let p = proc();
    let act = p.sigact[sig as usize];
    let blocked = p.threads[p.cur].mask & bit(sig) != 0;
    let quiet = act.handler > SIG_IGN && !blocked;
    unsafe { LOGGED += 1 };
    if !quiet || (option_env!("ORBYT_TK_GUI_WATCH").is_some() && unsafe { LOGGED } < 60) {
        let e = space::save_extra();
        orbyt_kernel::serial_println!(
            "[SOLI] pid {} ({}) excepción {} err {:#x} en {:x}:{:#x}, dirección {:#x} rsp {:#x} rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} fs {:#x} gs {:#x}{}",
            p.pid,
            p.argv.first().map(|s| s.as_str()).unwrap_or(""),
            x.vector,
            x.error,
            e.cs,
            f.rcx,
            x.addr,
            usermode::user_rsp(),
            x.rax,
            f.rbx,
            e.rcx,
            f.rdx,
            f.rsi,
            f.rdi,
            e.fs_base,
            e.gs_base,
            if quiet { "" } else { ": sin manejador" }
        );
        if option_env!("ORBYT_TK_GUI_WATCH").is_some() {
            let b = uslice(f.rcx.wrapping_sub(48), 72).map(|b| b.to_vec()).unwrap_or_default();
            let hex: String = b.iter().map(|x| format!("{:02x}", x)).collect();
            let st = uslice(usermode::user_rsp(), 128).map(|b| b.to_vec()).unwrap_or_default();
            let st: Vec<String> = st.chunks(8).map(|c| format!("{:x}", u64::from_le_bytes(c.try_into().unwrap()))).collect();
            orbyt_kernel::serial_println!("[SOLI]   código (-48) {} pila {}", hex, st.join(" "));
            if let Some((s, v)) = mm().find(f.rcx) {
                let n = match &v.src {
                    Src::File(i, o) => format!("{} +{:#x}", i.path, o + (f.rcx - s)),
                    _ => String::from("anónima"),
                };
                orbyt_kernel::serial_println!("[SOLI]   zona {:x}-{:x} prot {} {}", s, v.end, v.prot, n);
            }
        }
    }
    if !quiet {
        return exit_process(f, sig as i32);
    }
    let mut si = [0u8; 128];
    si[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
    si[8..12].copy_from_slice(&code.to_le_bytes());
    si[16..24].copy_from_slice(&addr.to_le_bytes());
    deliver(f, sig, &si, x.rax as i64, [x.error, x.vector, x.addr])
}

/// Starts the handler of `sig` with a Linux signal frame: siginfo, ucontext with every
/// register, and the FPU state. Returns the value for RAX.
pub(crate) fn deliver(f: &mut SysFrame, sig: u64, si: &[u8; 128], rax: i64, trap: [u64; 3]) -> i64 {
    let p = proc();
    let c = p.cur;
    let act = p.sigact[sig as usize];
    let x = space::save_extra();
    let rsp = usermode::user_rsp();
    let t = &mut p.threads[c];
    let old = t.restore_mask.take().unwrap_or(t.mask);
    let (ss_sp, ss_size) = t.altstack;
    let on_alt = ss_size != 0 && rsp > ss_sp && rsp <= ss_sp + ss_size;
    let mut sp = if act.flags & SA_ONSTACK != 0 && ss_size != 0 && !on_alt { ss_sp + ss_size } else { rsp.wrapping_sub(128) };
    // FPU state, in XSAVE's format with Linux's marks.
    const XS: usize = 832;
    let mut fp = [0u8; XS + 4];
    fp[..XS].copy_from_slice(&usermode::fx_area(f)[..XS]);
    fp[464..512].fill(0);
    if space::has_fsgsbase() || orbyt_kernel::io::cpuid(1, 0).ecx & (1 << 27) != 0 {
        fp[464..468].copy_from_slice(&0x4650_5853u32.to_le_bytes());
        fp[468..472].copy_from_slice(&(XS as u32 + 4).to_le_bytes());
        fp[472..480].copy_from_slice(&7u64.to_le_bytes());
        fp[480..484].copy_from_slice(&(XS as u32).to_le_bytes());
        fp[XS..].copy_from_slice(&0x4650_5845u32.to_le_bytes());
    }
    sp = sp.wrapping_sub(fp.len() as u64) & !63;
    let fp_at = sp;
    // pretcode, ucontext (304 bytes), siginfo
    sp = (sp - (8 + 304 + 128)) & !15;
    sp -= 8;
    let uc = sp + 8;
    let info = uc + 304;
    let mut b = [0u8; 8 + 304 + 128];
    let mut w = |o: usize, v: u64| b[8 + o..16 + o].copy_from_slice(&v.to_le_bytes());
    w(0, 7); // UC_FP_XSTATE | UC_SIGCONTEXT_SS | UC_STRICT_RESTORE_SS
    w(16, ss_sp);
    w(24, if ss_size == 0 { 2 } else if on_alt { 1 } else { 0 });
    w(32, ss_size);
    let (rcx, r11) = if x.full { (x.rcx, x.r11) } else { (f.rcx, f.r11) };
    let regs = [
        f.r8, f.r9, f.r10, r11, f.r12, f.r13, f.r14, f.r15, f.rdi, f.rsi, f.rbp, f.rbx, f.rdx, rax as u64, rcx, rsp, f.rcx, f.r11,
        x.cs as u64 | (x.gs as u64) << 16 | (x.fs as u64) << 32 | (x.ss as u64) << 48,
        trap[0], trap[1], old, trap[2], fp_at,
    ];
    for (i, v) in regs.iter().enumerate() {
        w(40 + i * 8, *v);
    }
    w(40 + 256, old);
    b[..8].copy_from_slice(&act.restorer.to_le_bytes());
    b[8 + 304..].copy_from_slice(si);
    if !(put(fp_at, &fp) && put(sp, &b)) {
        orbyt_kernel::serial_println!("[SOLI] pid {}: no cabe la señal {} en la pila {:#x}", p.pid, sig, sp);
        return exit_process(f, SIGSEGV as i32);
    }
    let t = &mut p.threads[c];
    t.mask |= act.mask;
    if act.flags & SA_NODEFER == 0 {
        t.mask |= bit(sig);
    }
    t.mask &= !(bit(SIGKILL) | bit(SIGSTOP));
    if act.flags & SA_RESETHAND != 0 {
        p.sigact[sig as usize] = SigAct::default();
    }
    space::load_extra(&Extra { full: false, cs: 0x33, ss: 0x2b, ..x });
    usermode::set_user_rsp(sp);
    f.rcx = act.handler;
    f.r11 = (f.r11 & !(0x400 | 0x100 | 0x1_0000)) | 0x202; // DF, TF and RF clear
    f.rdi = sig;
    f.rsi = info;
    f.rdx = uc;
    0
}

pub(crate) fn sigreturn(f: &mut SysFrame) -> i64 {
    let uc = usermode::user_rsp();
    let Some(b) = uslice(uc, 304).map(|s| s.to_vec()) else { return exit_process(f, SIGSEGV as i32) };
    let r = |i: usize| u64::from_le_bytes(b[40 + i * 8..48 + i * 8].try_into().unwrap());
    let rip = r(16);
    if rip >= TOP {
        return exit_process(f, SIGSEGV as i32);
    }
    let fp = r(23);
    if fp != 0 {
        let fx = usermode::fx_area(f);
        let xs = uslice(fp + 464, 4).map_or(false, |s| s == 0x4650_5853u32.to_le_bytes());
        let n = if xs { 832 } else { 512 };
        match uslice(fp, n as u64) {
            Some(s) => fx[..n].copy_from_slice(s),
            None => return exit_process(f, SIGSEGV as i32),
        }
        fx[464..512].fill(0);
        // Bits the CPU would refuse.
        let mx = u32::from_le_bytes(fx[24..28].try_into().unwrap()) & 0xFFFF;
        fx[24..28].copy_from_slice(&mx.to_le_bytes());
        if xs {
            let bv = u64::from_le_bytes(fx[512..520].try_into().unwrap()) & 7;
            fx[512..520].copy_from_slice(&bv.to_le_bytes());
        } else {
            fx[512..520].copy_from_slice(&3u64.to_le_bytes());
        }
        fx[520..576].fill(0);
    }
    (f.r8, f.r9, f.r10, f.r12, f.r13, f.r14, f.r15) = (r(0), r(1), r(2), r(4), r(5), r(6), r(7));
    (f.rdi, f.rsi, f.rbp, f.rbx, f.rdx) = (r(8), r(9), r(10), r(11), r(12));
    f.rcx = rip;
    f.r11 = (r(17) & 0x24_0DD5) | 0x202;
    usermode::set_user_rsp(r(15));
    let x = space::save_extra();
    let cs = r(18) as u16;
    space::load_extra(&Extra { full: true, rcx: r(14), r11: r(3), cs: if cs == 0x23 { 0x23 } else { 0x33 }, ..x });
    let mask = u64::from_le_bytes(b[296..304].try_into().unwrap());
    let p = proc();
    p.threads[p.cur].mask = mask & !(bit(SIGKILL) | bit(SIGSTOP));
    r(13) as i64
}

pub(crate) fn sigaltstack(new: u64, old: u64) -> i64 {
    let rsp = usermode::user_rsp();
    let p = proc();
    let t = &mut p.threads[p.cur];
    let (sp, size) = t.altstack;
    let inside = size != 0 && rsp > sp && rsp <= sp + size;
    if old != 0 {
        let mut b = [0u8; 24];
        b[..8].copy_from_slice(&sp.to_le_bytes());
        b[8..12].copy_from_slice(&(if size == 0 { 2u32 } else { inside as u32 }).to_le_bytes());
        b[16..].copy_from_slice(&size.to_le_bytes());
        if !put(old, &b) {
            return -EFAULT;
        }
    }
    if new != 0 {
        if inside {
            return -EPERM;
        }
        let Some(b) = uslice(new, 24) else { return -EFAULT };
        let w = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        t.altstack = if w(8) as u32 & 2 != 0 { (0, 0) } else { (w(0), w(16)) };
    }
    0
}

/// A signal for one thread wakes it if it is waiting: its call ends with EINTR, or runs
/// again after the handler.
pub(crate) fn interrupt(t: &mut Thread, act: &SigAct) {
    match t.state {
        TState::Futex(..) | TState::Sleep(_) => {
            t.state = ready();
            t.ret = -EINTR;
        }
        TState::Blocked(..) => {
            t.state = ready();
            // The waits that never restart, or a handler that does not ask for it.
            let nr = t.ret as u64;
            if nr != 130 && (act.flags & SA_RESTART == 0 || matches!(nr, 7 | 271 | 232 | 281 | 441 | 34 | 128)) {
                t.fix_rcx = true;
                t.wait_until = None;
                t.ret = -EINTR;
            }
        }
        _ => {}
    }
}

/// tkill/tgkill: a signal for that thread. False: its default action applies.
pub(crate) fn thread_signal(pi: usize, ti: usize, sig: u64) -> bool {
    let p = &mut tasks()[pi];
    let act = p.sigact[sig as usize];
    if act.handler <= SIG_IGN || sig == SIGKILL || sig == SIGSTOP {
        return false;
    }
    let t = &mut p.threads[ti];
    t.pending |= bit(sig);
    moved();
    if t.mask & bit(sig) == 0 {
        interrupt(t, &act);
    }
    true
}

/// Where the threads that could run at the last look are: (process, thread). Made once for
/// every change instead of going through all of them at each step; those that no longer can
/// are still in it.
fn ready_list() -> &'static [(u32, u32)] {
    static mut LIST: Vec<(u32, u32)> = Vec::new();
    let list = unsafe { &mut *core::ptr::addr_of_mut!(LIST) };
    if unsafe { FRESH } {
        unsafe { FRESH = false };
        list.clear();
        for (i, p) in tasks().iter().enumerate() {
            for (j, t) in p.threads.iter().enumerate() {
                if t.state == TState::Runnable {
                    list.push((i as u32, j as u32));
                }
            }
        }
    }
    list
}

/// The threads that can run now.
fn runnable() -> impl Iterator<Item = (usize, usize, &'static Proc, &'static Thread)> {
    let ts: &'static Vec<Proc> = tasks();
    ready_list().iter().filter_map(move |&(i, j)| {
        let (i, j) = (i as usize, j as usize);
        let p = &ts[i];
        let t = &p.threads[j];
        (t.state == TState::Runnable).then_some((i, j, p, t))
    })
}

pub(crate) fn others_runnable() -> bool {
    runnable().next().is_some()
}

/// The next thread that can run after the current one: every process takes its turn. The
/// ones that need something done go first, and those that compute for long go last if there
/// are other cores for them.
pub(crate) fn pick() -> Option<(usize, usize)> {
    if crew::count() != 0 {
        // Of each kind, the one that has waited the longest.
        return runnable()
            .min_by_key(|(_, _, p, t)| (if t.cr.ask.is_some() { 0 } else if stays(p, t) { 1 } else { 2 }, t.cr.turn))
            .map(|(i, j, _, _)| (i, j));
    }
    let ts = tasks();
    let n = ts.len();
    let cp = unsafe { CUR };
    let (sp, st) = if cp == NONE || cp >= n { (0, usize::MAX) } else { (cp, ts[cp].cur) };
    let run = |p: usize, from: usize, to: usize| (from..to.min(ts[p].threads.len())).find(|&j| ts[p].threads[j].state == TState::Runnable).map(|j| (p, j));
    if n == 0 {
        return None;
    }
    if st != usize::MAX {
        if let Some(r) = run(sp, st + 1, usize::MAX) {
            return Some(r);
        }
    }
    let first = if st == usize::MAX { 0 } else { 1 };
    for k in first..n {
        if let Some(r) = run((sp + k) % n, 0, usize::MAX) {
            return Some(r);
        }
    }
    if st != usize::MAX {
        return run(sp, 0, st + 1);
    }
    None
}

/// Puts thread `j` of process `i` on the CPU. Returns its RAX.
pub(crate) fn switch_to(f: &mut SysFrame, i: usize, j: usize) -> i64 {
    let ts = tasks();
    let cp = unsafe { CUR };
    let apart = core::mem::take(unsafe { &mut *core::ptr::addr_of_mut!(APART) });
    if cp != NONE && !apart && (cp, ts[cp].cur) != (i, j) {
        let c = ts[cp].cur;
        save_ctx(&mut ts[cp].threads[c], f);
    }
    let same = cp != NONE && !apart && (cp, ts[cp].cur) == (i, j);
    if cp != i {
        if let Some(m) = &ts[i].mm {
            m.activate();
        }
        space::set_ldt(&ts[i].ldt);
        unsafe { CUR = i };
    }
    let p = &mut ts[i];
    if same {
        if p.threads[j].fix_rcx {
            p.threads[j].fix_rcx = false;
            f.rcx += 2;
        }
    } else {
        load_ctx(&mut p.threads[j], f);
    }
    p.cur = j;
    p.slice_start = timer::uptime_ms();
    p.threads[j].state = TState::Running;
    p.threads[j].cr.again = false;
    p.threads[j].cr.turn = turn();
    p.threads[j].ret
}

// ───────────── Several cores ─────────────
//
// Soli runs on one core and does everything there, one thing at a time. Threads that compute
// for long go to the other cores (`space::crew`) and come back when they need something. A
// thread that makes many calls stays here: going back and forth costs more than its calls.

/// What Soli knows of a thread to choose its core.
#[derive(Clone, Copy, Default)]
pub(crate) struct Crew {
    /// It came back from another core with this to be done (exception or system call).
    ask: Option<(u64, u64, u64)>,
    /// It will repeat its system call as soon as it runs.
    pub(crate) again: bool,
    /// How long it usually runs between two calls, and since the last one (TSC ticks).
    usual: u64,
    now: u64,
    /// When it last got a core (a counter).
    turn: u64,
}

/// Runs longer than this between calls (TSC ticks): it is worth another core.
const LONG: u64 = 800_000;
/// The same when it would have to wait for this core.
const SHORT: u64 = 250_000;
/// TSC ticks a thread keeps another core for while others wait (about 10 ms).
const TURN: u64 = 25_000_000;

impl Crew {
    fn long(&self) -> bool {
        self.usual.max(self.now) > LONG
    }

    fn ran(&mut self, ticks: u64, called: bool) {
        self.now = self.now.saturating_add(ticks);
        if called {
            self.usual = (self.usual * 3 + self.now) / 4;
            self.now = 0;
        }
    }
}

fn turn() -> u64 {
    static N: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
    N.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// TSC when the running thread went back to its code.
static mut LEFT_AT: u64 = 0;

/// The running thread came into Soli.
pub(crate) fn entered(nr: u64) {
    if crew::count() != 0 {
        let ran = orbyt_kernel::io::rdtsc().wrapping_sub(unsafe { LEFT_AT });
        let p = proc();
        let c = p.cur;
        p.threads[c].cr.ran(ran, nr != space::FAULT || space::fault().vector != space::TICK);
    }
}

pub(crate) fn crew_busy() -> bool {
    // In this order: one that finishes between both questions still counts in the second.
    (0..crew::count()).any(|i| crew::busy_for(i).is_some()) || crew::pending()
}

/// Takes back the threads that other cores have finished with.
pub(crate) fn collect() {
    for i in 0..crew::count() {
        let Some(t) = crew::take(i) else { continue };
        let w = t.work;
        // Its process, or itself, may be gone.
        let Some(p) = tasks().iter_mut().find(|p| p.pid == w.key.0) else { continue };
        let Some(th) = p.threads.iter_mut().find(|x| x.tid == w.key.1 && x.cr.turn == t.tag) else { continue };
        if th.state != TState::Running {
            continue;
        }
        (th.regs, th.rsp, th.ret, th.x) = (w.regs, w.rsp, w.rax as i64, w.x);
        th.fx.copy_from_slice(w.fx);
        th.state = ready();
        let stopped = t.vector == crew::STOPPED;
        th.cr.ran(t.ran, !stopped);
        th.cr.ask = (!stopped).then_some((t.vector, t.error, t.addr));
    }
}

fn signalled(p: &Proc, t: &Thread) -> bool {
    (p.pending | t.pending) & !(t.mask & !(bit(SIGKILL) | bit(SIGSTOP))) != 0
}

/// Whether a thread is for this core: it makes many calls, or something has to be done first.
fn stays(p: &Proc, t: &Thread) -> bool {
    !t.cr.long() || t.cr.again || t.fix_rcx || signalled(p, t)
}

/// Threads on other cores with a signal: it is delivered here.
pub(crate) fn call_signalled() {
    let stop = with_signals();
    if stop != 0 {
        crew::stop(stop);
    }
}

fn with_signals() -> u32 {
    let ts = tasks();
    let mut stop = 0;
    for i in 0..crew::count() {
        if let Some(k) = crew::runs(i) {
            if let Some(p) = ts.iter().find(|p| p.pid == k.0) {
                if p.threads.iter().any(|t| t.tid == k.1 && signalled(p, t)) {
                    stop |= 1 << i;
                }
            }
        }
    }
    stop
}

/// Gives threads that compute to the cores with nothing to do.
///
/// `busy`: this core goes on with a thread, so whoever stays waits for it. One that computes
/// for a while, if not for long, is better off elsewhere then.
fn hand_out(busy: bool) {
    unsafe { UNSHARED = false };
    let ts = tasks();
    let mut stop = with_signals();
    let ready = |p: &Proc, t: &Thread| {
        t.cr.ask.is_none() && p.mm.is_some() && (!stays(p, t) || busy && t.cr.usual > SHORT && !(t.cr.again || t.fix_rcx || signalled(p, t)))
    };
    let mut kept = 0;
    loop {
        let next = runnable().filter(|(_, _, p, t)| ready(p, t)).map(|(i, j, _, t)| (t.cr.turn, i, j)).min();
        let Some((_, i, j)) = next else { break };
        let Some(h) = crew::idle() else {
            // Everyone gets a turn.
            if let Some(h) = (0..crew::count()).find(|&h| crew::busy_for(h).map_or(false, |t| t > TURN)) {
                stop |= 1 << h;
            }
            break;
        };
        let p = &mut ts[i];
        let pid = p.pid;
        let t = &mut p.threads[j];
        t.cr.turn = turn();
        let w = crew::Work { key: (pid, t.tid), regs: t.regs, rax: t.ret as u64, rsp: t.rsp, x: t.x, fx: &t.fx };
        if !crew::order(h, &p.mm.as_ref().unwrap().space, &p.ldt, &t.tls, t.cr.turn, &w) {
            break;
        }
        t.state = TState::Running;
        kept += 1;
        if kept > 16 {
            break;
        }
    }
    if stop != 0 {
        crew::stop(stop);
    }
}

/// With cores to spare, this one computes nothing when all that can run is computation: it
/// gives it to the others and stays ready for what they ask, which they get much sooner.
/// True: something came meanwhile.
pub(crate) fn spread(f: &mut SysFrame) -> bool {
    if crew::count() < 3 || crew::idle().is_none() {
        return false;
    }
    if runnable().any(|(_, _, p, t)| t.cr.ask.is_some() || stays(p, t)) {
        return false;
    }
    // The thread that was running here may go too, and its registers are still in the frame:
    // the other core must get those, not the ones it had when it last left.
    let cp = unsafe { CUR };
    if cp != NONE && !unsafe { APART } {
        let p = &mut tasks()[cp];
        let c = p.cur;
        if p.threads[c].state == TState::Runnable {
            save_ctx(&mut p.threads[c], f);
            unsafe { APART = true };
        }
    }
    hand_out(false);
    crew::pending()
}

/// The current thread's registers are already in its `Thread`, not in the frame (see [`spread`]).
static mut APART: bool = false;

/// A new program starts: nothing is left of the one before.
pub(crate) fn reset_current() {
    unsafe { APART = false };
}

/// Before the running thread goes back to its code: does what threads of other cores ask for,
/// and shares out the ones that can run. Returns the RAX of the thread that goes on.
pub(crate) fn settle(f: &mut SysFrame, mut r: i64) -> i64 {
    if crew::count() == 0 {
        return r;
    }
    // Most calls change nothing for the other threads.
    static mut LOOKED: u64 = 0;
    let now = orbyt_kernel::io::rdtsc();
    {
        let p = proc();
        let t = &p.threads[p.cur];
        if unsafe { !UNSHARED && now.wrapping_sub(LOOKED) < 2_000_000 } && t.cr.ask.is_none() && stays(p, t) && !signalled(p, t) && !crew::pending() {
            unsafe { LEFT_AT = now };
            return r;
        }
    }
    unsafe { LOOKED = now };
    loop {
        collect();
        let p = proc();
        let c = p.cur;
        if let Some((vector, error, addr)) = p.threads[c].cr.ask.take() {
            r = if vector == crew::SYSCALL {
                one_syscall(r as u64, f)
            } else {
                space::set_fault(&space::Fault { vector, error, addr, rax: r as u64 });
                on_fault(f)
            };
            continue;
        }
        if signalled(p, &p.threads[c]) {
            r = deliver_signals(f, r);
            // Blocked ones are no longer in the way; one that cannot be delivered neither.
            if signalled(proc(), &proc().threads[proc().cur]) {
                break;
            }
            continue;
        }
        if !runnable().any(|(_, _, _, t)| t.cr.ask.is_some()) {
            hand_out(true);
            if crew::pending() {
                continue;
            }
            // This one computes: another core can have it, and this one the others.
            let p = proc();
            if stays(p, &p.threads[p.cur]) || !(crew::idle().is_some() && others_runnable()) {
                break;
            }
        }
        r = switch_thread(f, TState::Runnable, r);
    }
    unsafe { LEFT_AT = orbyt_kernel::io::rdtsc() };
    r
}

/// Every thread of the process sees memory as this one does: the others are stopped, which
/// is more than enough.
pub(crate) fn membarrier(cmd: u64) -> i64 {
    match cmd {
        0 => 8 | 16,
        8 => {
            crew::recall_space(&mm().space);
            0
        }
        16 => 0,
        _ => -EINVAL,
    }
}

/// Registers `load_ctx` puts back beyond the frame.
pub(crate) fn load_thread(t: &Thread) {
    for (i, d) in t.tls.iter().enumerate() {
        space::set_tls(i, *d);
    }
    space::load_extra(&t.x);
}

pub(crate) type FxBox = Box<[u8; FX_BYTES]>;
