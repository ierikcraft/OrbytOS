//! CameraKit for Linux and Windows programs: OrbytOS's webcam as a V4L2 capture device
//! (`/dev/video0`), by mapped buffers (Chromium, OBS…) or by `read` (Wine).
//!
//! A kernel thread takes the images, changes their size and format, and leaves the newest
//! one ready: a program that asks for one never waits for that work. The desktop turns the
//! camera on and off (see [`wanted`]) together with OrbytOS's own apps, so both can use it.

use super::*;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use kits::Kit;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::usb::camera;

pub(crate) const DEVICE: &str = "/dev/video0";
const TEST: bool = option_env!("ORBYT_TK_FAKECAM").is_some();

const SIZES: [(u32, u32); 3] = [(640, 480), (1280, 720), (320, 240)];
const YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const YU12: u32 = u32::from_le_bytes(*b"YU12");
const BGR3: u32 = u32::from_le_bytes(*b"BGR3");
const FORMATS: [(u32, &str); 3] = [(YUYV, "YUYV 4:2:2"), (YU12, "Planar YUV 4:2:0"), (BGR3, "24-bit BGR 8-8-8")];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    w: u32,
    h: u32,
    fmt: u32,
}

impl Shape {
    fn line(&self) -> u32 {
        self.w * match self.fmt {
            YUYV => 2,
            YU12 => 1,
            _ => 3,
        }
    }
    fn bytes(&self) -> usize {
        (match self.fmt {
            YU12 => self.w * self.h * 3 / 2,
            _ => self.line() * self.h,
        }) as usize
    }
}

/// What the program that captures wants (none: nobody does).
static WANT: SpinLock<Option<Shape>> = SpinLock::new(None);
/// The newest image, and its number.
static NEWEST: SpinLock<Option<(Shape, Vec<u8>)>> = SpinLock::new(None);
static COUNT: AtomicU64 = AtomicU64::new(0);
static WORKING: AtomicBool = AtomicBool::new(false);
static OPENS: AtomicU32 = AtomicU32::new(0);

/// A program is capturing: the desktop turns the camera on.
pub fn wanted() -> bool {
    WANT.lock().is_some()
}

pub(crate) fn is_device(lp: &str) -> bool {
    lp == DEVICE && kits::allowed(Kit::Camera) && (TEST || camera::present())
}

struct Slot {
    queued: bool,
    done: bool,
    stamp: u64,
    seq: u32,
}

pub(crate) struct CamFd {
    pub(crate) nonblock: bool,
    shape: Shape,
    slots: Vec<Slot>,
    /// The buffers' bytes, one after another, as the unnamed file that `mmap` maps.
    mem: Option<Rc<RefCell<Handle>>>,
    order: alloc::collections::VecDeque<usize>,
    on: bool,
    /// The last image taken, and how many.
    last: u64,
    seq: u32,
}

/// Streams with buffers to fill.
static mut LIVE: Option<LiveCam> = None;
struct LiveCam {
    order: alloc::collections::VecDeque<usize>,
    filled: Vec<(usize, u64, u32)>,
    mem: Rc<RefCell<Handle>>,
    step: usize,
    last: u64,
    seq: u32,
}

pub(crate) fn reset() {
    *g!(LIVE) = None;
    *WANT.lock() = None;
}

pub(crate) fn open(nonblock: bool) -> Option<Handle> {
    OPENS.fetch_add(1, Ordering::AcqRel);
    Some(Handle::Cam(CamFd {
        nonblock,
        shape: Shape { w: 640, h: 480, fmt: YUYV },
        slots: Vec::new(),
        mem: None,
        order: Default::default(),
        on: false,
        last: 0,
        seq: 0,
    }))
}

impl Drop for CamFd {
    fn drop(&mut self) {
        self.stop();
        OPENS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The file behind an `mmap` of a camera's buffers. None: it is not a camera.
pub(crate) fn mapped(h: &Rc<RefCell<Handle>>) -> Option<Rc<RefCell<Handle>>> {
    match &*h.borrow() {
        Handle::Cam(c) => c.mem.clone(),
        _ => None,
    }
}

// ───────────── Images ─────────────

fn start(s: Shape) {
    let was = WANT.lock().replace(s);
    if was.is_none() {
        kits::tell(&kits::who(), "Cámara en uso", "Un programa está usando la cámara. Puedes quitarle el permiso en TranslateKit › Kits.");
    }
    if WORKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let ok = orbyt_kernel::thread::spawn("soli-camara", || {
        let mut seq = 0;
        let mut t = 0u32;
        loop {
            let Some(s) = *WANT.lock() else { break };
            if !kits::allowed(Kit::Camera) {
                *WANT.lock() = None;
                break;
            }
            let img = if TEST {
                orbyt_kernel::thread::sleep_ms(33);
                t += 1;
                Some((640, 480, test_image(t)))
            } else {
                camera::frame_after(seq).map(|(n, w, h, px)| {
                    seq = n;
                    (w, h, px)
                })
            };
            if let Some((w, h, px)) = img {
                if let Some(b) = convert(&px, w, h, s) {
                    *NEWEST.lock() = Some((s, b));
                    COUNT.fetch_add(1, Ordering::AcqRel);
                }
            } else {
                orbyt_kernel::thread::sleep_ms(5);
                if !camera::is_streaming() {
                    seq = 0; // off for now, or on again counting from one
                }
            }
        }
        *NEWEST.lock() = None;
        WORKING.store(false, Ordering::Release);
    });
    if ok.is_err() {
        WORKING.store(false, Ordering::Release);
    }
}

/// Test builds: colored bars and a square that moves.
fn test_image(t: u32) -> Vec<u8> {
    let mut v = vec![255u8; 640 * 480 * 4];
    let x0 = (t * 8) % 560;
    for y in 0..480usize {
        for x in 0..640usize {
            let b = x / 80;
            let mut c = [if b & 1 != 0 { 255 } else { 40 }, if b & 2 != 0 { 255 } else { 40 }, if b & 4 != 0 { 255 } else { 40 }];
            if (200..280).contains(&y) && x as u32 >= x0 && (x as u32) < x0 + 80 {
                c = [255, 255, 255];
            }
            v[(y * 640 + x) * 4..][..3].copy_from_slice(&c);
        }
    }
    v
}

/// RGBA of `w`×`h` as `s`: the middle of the image, as large as it fits.
fn convert(px: &[u8], w: u32, h: u32, s: Shape) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
        return None;
    }
    let (cw, ch) = if w * s.h > h * s.w { (h * s.w / s.h, h) } else { (w, w * s.h / s.w) };
    let (ox, oy) = ((w - cw) / 2, (h - ch) / 2);
    let xs: Vec<usize> = (0..s.w).map(|x| ((ox + x * cw / s.w) * 4) as usize).collect();
    let mut out = vec![0u8; s.bytes()];
    let y_of = |p: &[u8]| ((66 * p[0] as i32 + 129 * p[1] as i32 + 25 * p[2] as i32 + 128) >> 8) as u8 + 16;
    let u_of = |p: &[u8]| (((-38 * p[0] as i32 - 74 * p[1] as i32 + 112 * p[2] as i32 + 128) >> 8) + 128) as u8;
    let v_of = |p: &[u8]| (((112 * p[0] as i32 - 94 * p[1] as i32 - 18 * p[2] as i32 + 128) >> 8) + 128) as u8;
    let (n, hw) = ((s.w * s.h) as usize, (s.w / 2) as usize);
    for y in 0..s.h as usize {
        let row = &px[((oy + y as u32 * ch / s.h) * w * 4) as usize..][..w as usize * 4];
        let at = y * s.line() as usize;
        match s.fmt {
            BGR3 => {
                for (d, &x) in out[at..at + s.line() as usize].chunks_exact_mut(3).zip(&xs) {
                    (d[0], d[1], d[2]) = (row[x + 2], row[x + 1], row[x]);
                }
            }
            YUYV => {
                for (d, x) in out[at..at + s.line() as usize].chunks_exact_mut(4).zip(xs.chunks_exact(2)) {
                    let (a, b) = (&row[x[0]..x[0] + 3], &row[x[1]..x[1] + 3]);
                    (d[0], d[1], d[2], d[3]) = (y_of(a), u_of(a), y_of(b), v_of(a));
                }
            }
            _ => {
                for (d, &x) in out[at..at + s.w as usize].iter_mut().zip(&xs) {
                    *d = y_of(&row[x..x + 3]);
                }
                if y % 2 == 0 {
                    for i in 0..hw {
                        let p = &row[xs[i * 2]..xs[i * 2] + 3];
                        out[n + y / 2 * hw + i] = u_of(p);
                        out[n + n / 4 + y / 2 * hw + i] = v_of(p);
                    }
                }
            }
        }
    }
    Some(out)
}

/// Runs `f` on the newest image if it is newer than `last` and has the right shape.
fn newer(last: &mut u64, s: Shape, f: impl FnOnce(&[u8])) -> bool {
    let n = COUNT.load(Ordering::Acquire);
    if n <= *last {
        return false;
    }
    match &*NEWEST.lock() {
        Some((k, b)) if *k == s => {
            f(b);
            *last = n;
            true
        }
        _ => false,
    }
}

/// Puts new images in the buffers that wait for one.
pub(crate) fn tick() {
    let Some(l) = g!(LIVE) else { return };
    let Some(&i) = l.order.front() else { return };
    let Some(s) = *WANT.lock() else { return };
    let mem = l.mem.clone();
    let at = i * l.step;
    let took = newer(&mut l.last, s, |b| {
        if let Some(m) = shared_block(&mem) {
            if at + b.len() <= m.len() {
                unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), m.as_ptr().add(at) as *mut u8, b.len()) };
            }
        } else if let Handle::File(f) = &mut *mem.borrow_mut() {
            f.data[at..at + b.len()].copy_from_slice(b);
        }
    });
    if took {
        l.order.pop_front();
        l.seq += 1;
        l.filled.push((i, timer::uptime_ms(), l.seq));
        push_wake(KEY_POLL);
    }
}

pub(crate) fn next_due() -> Option<u64> {
    wanted().then(|| timer::uptime_ms() + 5)
}

impl CamFd {
    fn stop(&mut self) {
        if self.on {
            self.on = false;
            *g!(LIVE) = None;
            *WANT.lock() = None;
        }
        self.order.clear();
        for s in self.slots.iter_mut() {
            (s.queued, s.done) = (false, false);
        }
    }

    /// Takes in what [`tick`] filled.
    fn collect(&mut self) {
        if !self.on || self.mem.is_none() {
            return;
        }
        tick();
        if let Some(l) = g!(LIVE) {
            for (i, stamp, seq) in l.filled.drain(..) {
                if let Some(s) = self.slots.get_mut(i) {
                    (s.queued, s.done, s.stamp, s.seq) = (false, true, stamp, seq);
                    self.order.push_back(i);
                }
            }
        }
    }

    pub(crate) fn ready(&mut self) -> u32 {
        self.collect();
        if !self.on {
            // `read` starts it.
            return if self.mem.is_none() { 1 } else { 8 };
        }
        if !wanted() {
            return 8;
        }
        if self.mem.is_none() {
            return (COUNT.load(Ordering::Acquire) > self.last) as u32;
        }
        !self.order.is_empty() as u32
    }

    pub(crate) fn read(&mut self, out: &mut [u8]) -> i64 {
        if self.mem.is_some() || (!self.on && wanted()) {
            return -EBUSY;
        }
        if !self.on {
            self.on = true;
            self.last = COUNT.load(Ordering::Acquire);
            start(self.shape);
        } else if !wanted() {
            return -EIO;
        }
        let mut n = 0;
        let shape = self.shape;
        if newer(&mut self.last, shape, |b| {
            n = b.len().min(out.len());
            out[..n].copy_from_slice(&b[..n]);
        }) {
            return n as i64;
        }
        if self.nonblock {
            -EAGAIN
        } else {
            would_block(KEY_POLL, Some(timer::uptime_ms() + 5))
        }
    }

    /// `struct v4l2_buffer` of buffer `i`.
    fn describe(&self, i: usize, b: &mut [u8]) {
        let step = self.step();
        let s = &self.slots[i];
        let mut w = |o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        w(0, i as u32);
        w(4, 1);
        w(8, if s.done { self.shape.bytes() as u32 } else { 0 });
        w(12, 1 | (s.queued as u32) << 1 | (s.done as u32) << 2 | 0x2000); // mapped, queued, done, monotonic
        w(16, 1);
        w(24, (s.stamp / 1000) as u32);
        w(28, 0);
        w(32, (s.stamp % 1000 * 1000) as u32);
        w(36, 0);
        w(56, s.seq);
        w(60, 1);
        w(64, (i * step) as u32);
        w(68, 0);
        w(72, step as u32);
    }

    fn step(&self) -> usize {
        self.shape.bytes().div_ceil(4096) * 4096
    }
}

pub(crate) fn name_shown() -> String {
    camera::name().unwrap_or_else(|| String::from("Cámara de OrbytOS"))
}

fn name(b: &mut [u8], at: usize, room: usize, s: &str) {
    let n = s.len().min(room - 1);
    b[at..at + n].copy_from_slice(&s.as_bytes()[..n]);
}

/// ioctl on `/dev/video0`.
pub(crate) fn request(c: &mut CamFd, req: u64, arg: u64) -> i64 {
    if (req >> 8) & 0xFF != 0x56 {
        return -ENOTTY;
    }
    let size = (req >> 16 & 0x3FFF) as usize;
    if size > 1024 {
        return -EINVAL;
    }
    let mut b = if req >> 30 & 1 != 0 {
        match uslice(arg, size as u64) {
            Some(s) => s.to_vec(),
            None => return -EFAULT,
        }
    } else {
        vec![0; size]
    };
    // Whatever the size, every offset below exists.
    b.resize(size.max(208), 0);
    let g = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let put32 = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let r = match req & 0xFF {
        0 => {
            b.fill(0);
            name(&mut b, 0, 16, "orbyt_camerakit");
            let n = name_shown();
            name(&mut b, 16, 32, &n);
            name(&mut b, 48, 32, "usb-orbyt-1");
            put32(&mut b, 80, 6 << 16 | 6 << 8);
            let caps = 0x1 | 0x0100_0000 | 0x0400_0000; // capture, read, streaming
            put32(&mut b, 84, caps | 0x8000_0000);
            put32(&mut b, 88, caps);
            0
        }
        2 => {
            let (i, t) = (g(&b, 0) as usize, g(&b, 4));
            match FORMATS.get(i) {
                Some(&(f, n)) if t == 1 => {
                    b.fill(0);
                    put32(&mut b, 0, i as u32);
                    put32(&mut b, 4, 1);
                    name(&mut b, 12, 32, n);
                    put32(&mut b, 44, f);
                    0
                }
                _ => -EINVAL,
            }
        }
        k @ (4 | 5 | 64) => {
            if g(&b, 0) != 1 {
                return -EINVAL;
            }
            let mut s = c.shape;
            if k != 4 {
                let (w, h, f) = (g(&b, 8), g(&b, 12), g(&b, 16));
                // The closest size it has.
                let near = |z: &(u32, u32)| (z.0 as i64 - w as i64).abs() + (z.1 as i64 - h as i64).abs();
                let z = SIZES.into_iter().min_by_key(near).unwrap_or(SIZES[0]);
                s = Shape { w: z.0, h: z.1, fmt: if FORMATS.iter().any(|x| x.0 == f) { f } else { YUYV } };
                if k == 5 {
                    if c.on || !c.slots.is_empty() {
                        return -EBUSY;
                    }
                    c.shape = s;
                }
            }
            b.fill(0);
            for (o, v) in [(0, 1), (8, s.w), (12, s.h), (16, s.fmt), (20, 1), (24, s.line()), (28, s.bytes() as u32), (32, 8)] {
                put32(&mut b, o, v);
            }
            0
        }
        8 => {
            let (n, t, m) = (g(&b, 0).min(16), g(&b, 4), g(&b, 8));
            if t != 1 || m != 1 {
                return -EINVAL; // only mapped memory
            }
            c.stop();
            c.slots = (0..n).map(|_| Slot { queued: false, done: false, stamp: 0, seq: 0 }).collect();
            c.mem = (n > 0).then(|| Rc::new(RefCell::new(unnamed_file(DEVICE, vec![0; n as usize * c.step()]))));
            put32(&mut b, 0, n);
            put32(&mut b, 12, 1);
            0
        }
        9 => {
            c.collect();
            let i = g(&b, 0) as usize;
            if i >= c.slots.len() {
                return -EINVAL;
            }
            c.describe(i, &mut b);
            0
        }
        15 => {
            let i = g(&b, 0) as usize;
            c.collect();
            if i >= c.slots.len() || c.slots[i].queued || g(&b, 60) != 1 {
                return -EINVAL;
            }
            c.order.retain(|&x| x != i);
            c.slots[i].queued = true;
            c.slots[i].done = false;
            if let Some(l) = g!(LIVE).as_mut().filter(|_| c.on) {
                l.order.push_back(i);
            }
            c.describe(i, &mut b);
            0
        }
        17 => {
            c.collect();
            if !c.on || c.slots.is_empty() {
                return -EINVAL;
            }
            match c.order.pop_front() {
                Some(i) => {
                    c.describe(i, &mut b);
                    let f = g(&b, 12) & !4;
                    put32(&mut b, 12, f);
                    c.slots[i].done = false;
                    0
                }
                None if !wanted() => -EIO,
                None if c.nonblock => -EAGAIN,
                None => return would_block(KEY_POLL, Some(timer::uptime_ms() + 5)),
            }
        }
        18 => {
            let Some(mem) = c.mem.clone() else { return -EINVAL };
            if c.on {
                return 0;
            }
            if wanted() {
                return -EBUSY; // another program has it
            }
            let order = c.slots.iter().enumerate().filter(|s| s.1.queued).map(|s| s.0).collect();
            c.on = true;
            *g!(LIVE) = Some(LiveCam { order, filled: Vec::new(), mem, step: c.step(), last: COUNT.load(Ordering::Acquire), seq: 0 });
            start(c.shape);
            return 0;
        }
        19 => {
            c.stop();
            return 0;
        }
        21 | 22 => {
            if g(&b, 0) != 1 {
                return -EINVAL;
            }
            b.fill(0);
            for (o, v) in [(0, 1), (4, 0x1000), (12, 1), (16, 30), (24, 2)] {
                put32(&mut b, o, v);
            }
            0
        }
        26 => {
            if g(&b, 0) != 0 {
                return -EINVAL;
            }
            b.fill(0);
            name(&mut b, 4, 32, "Camera 1");
            put32(&mut b, 36, 2);
            0
        }
        38 => {
            put32(&mut b, 0, 0);
            0
        }
        39 => return if g(&b, 0) == 0 { 0 } else { -EINVAL },
        67 => {
            put32(&mut b, 0, 2);
            0
        }
        68 => return 0,
        74 => {
            let (i, f) = (g(&b, 0) as usize, g(&b, 4));
            match SIZES.get(i) {
                Some(z) if FORMATS.iter().any(|x| x.0 == f) => {
                    put32(&mut b, 8, 1);
                    put32(&mut b, 12, z.0);
                    put32(&mut b, 16, z.1);
                    0
                }
                _ => -EINVAL,
            }
        }
        75 => {
            let (i, f, w, h) = (g(&b, 0), g(&b, 4), g(&b, 8), g(&b, 12));
            if i != 0 || !SIZES.contains(&(w, h)) || !FORMATS.iter().any(|x| x.0 == f) {
                return -EINVAL;
            }
            put32(&mut b, 16, 1);
            put32(&mut b, 20, 1);
            put32(&mut b, 24, 30);
            0
        }
        // No controls (brightness…), cropping or events.
        27 | 28 | 36 | 37 | 58 | 59 | 71 | 72 | 90 | 103 => -EINVAL,
        _ => -ENOTTY,
    };
    if r == 0 && !put(arg, &b[..size]) {
        return -EFAULT;
    }
    r
}
