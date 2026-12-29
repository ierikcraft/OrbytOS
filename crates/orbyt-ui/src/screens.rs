//! The other screens: a monitor or television on HDMI or DisplayPort shows the same picture as
//! the main one, scaled if its size is another.
//!
//! What goes to the main screen is also kept here, in normal memory (reading a graphics card's
//! is very slow), and a thread takes the rows that changed to the other screens.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use orbyt_gfx::Canvas;
use orbyt_kernel::boot_info::{BootInfo, FramebufferInfo};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::{paging, serial_println, thread};

use crate::cursor_overlay;

static ON: AtomicBool = AtomicBool::new(false);
static PICTURE: AtomicPtr<u32> = AtomicPtr::new(core::ptr::null_mut());
/// Rows that changed: from, to (not included).
static CHANGED: SpinLock<(usize, usize)> = SpinLock::new((usize::MAX, 0));
static CURSOR: AtomicBool = AtomicBool::new(false);

struct Screen {
    fb: *mut u32,
    stride: usize,
    /// Where the picture goes, centred with its own proportions.
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    /// Red and blue the other way round.
    swap: bool,
}
unsafe impl Send for Screen {}

pub fn init(info: &BootInfo) {
    let main = info.framebuffer;
    let (w, h) = (main.width, main.height);
    let mut screens = Vec::new();
    for s in &info.others[..info.other_count] {
        let bytes = (s.stride * s.height * 4) as u64;
        if !paging::map_mmio(s.base, bytes) {
            serial_println!("[WARN] Pantalla {}x{}: su memoria no es accesible", s.width, s.height);
            continue;
        }
        paging::set_write_combining(s.base, bytes);
        screens.push(place(s, &main));
    }
    if screens.is_empty() || w == 0 || h == 0 {
        return;
    }
    let picture: &'static mut [u32] = Vec::leak(alloc::vec![0u32; w * h]);
    PICTURE.store(picture.as_mut_ptr(), Ordering::Release);
    let n = screens.len();
    if thread::spawn("pantallas", move || run(screens, w, h)).is_ok() {
        ON.store(true, Ordering::Release);
        serial_println!("[OK] La imagen sale en {} pantallas", n + 1);
    }
}

fn place(s: &FramebufferInfo, main: &FramebufferInfo) -> Screen {
    // As large as fits.
    let (mut w, mut h) = (s.width, s.width * main.height / main.width.max(1));
    if h > s.height {
        (w, h) = (s.height * main.width / main.height.max(1), s.height);
    }
    let (w, h) = (w.clamp(1, s.width), h.clamp(1, s.height));
    Screen {
        fb: s.base as *mut u32,
        stride: s.stride,
        x: (s.width - w) / 2,
        y: (s.height - h) / 2,
        w,
        h,
        swap: s.pixel_format != main.pixel_format,
    }
}

/// Part of the main screen has just been drawn (columns do not matter: whole rows are copied).
pub fn show(canvas: &Canvas, from: usize, to: usize, cursor: bool) {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let (w, to) = (canvas.width, to.min(canvas.height));
    if from >= to {
        return;
    }
    unsafe {
        let p = PICTURE.load(Ordering::Acquire).add(from * w);
        core::ptr::copy_nonoverlapping(canvas.pixels.as_ptr().add(from * w), p, (to - from) * w);
    }
    CURSOR.store(cursor, Ordering::Relaxed);
    let mut c = CHANGED.lock();
    *c = (c.0.min(from), c.1.max(to));
}

/// Mixes two colours, `f`/256 of the second.
#[inline]
fn mix(a: u32, b: u32, f: u32) -> u32 {
    let part = |a: u32, b: u32| ((a & 0xFF_00FF) * (256 - f) + (b & 0xFF_00FF) * f) >> 8 & 0xFF_00FF;
    part(a, b) | part(a >> 8, b >> 8) << 8
}

fn run(screens: Vec<Screen>, w: usize, h: usize) {
    let picture = unsafe { core::slice::from_raw_parts(PICTURE.load(Ordering::Acquire), w * h) };
    let mut seen = None;
    let mut rows = [alloc::vec![0u32; w], alloc::vec![0u32; w]];
    let mut line: Vec<u32> = Vec::new();
    // Once, everything: the borders too.
    for s in &screens {
        for y in 0..s.y * 2 + s.h {
            for x in 0..s.x * 2 + s.w {
                unsafe { s.fb.add(y * s.stride + x).write_volatile(0) };
            }
        }
    }
    loop {
        thread::sleep_ms(16);
        let mut parts = [core::mem::replace(&mut *CHANGED.lock(), (usize::MAX, 0)), (usize::MAX, 0)];
        let now = CURSOR.load(Ordering::Relaxed).then(cursor_overlay::place);
        if now != seen {
            // Where the pointer was, and where it is.
            for (_, y, _) in [seen, now].into_iter().flatten() {
                let (a, b) = (y.max(0) as usize, (y + cursor_overlay::HEIGHT as i32).max(0) as usize);
                parts[1] = (parts[1].0.min(a), parts[1].1.max(b));
            }
            seen = now;
        }
        // One stretch if they touch, so that no row is done twice.
        if parts[0].0 < parts[1].1 && parts[1].0 < parts[0].1 {
            parts = [(parts[0].0.min(parts[1].0), parts[0].1.max(parts[1].1)), (usize::MAX, 0)];
        }
        for (from, to) in parts {
            let to = to.min(h);
            if from >= to {
                continue;
            }
            for s in &screens {
                // A row of the screen is a mix of two of the picture.
                let first = (from.saturating_sub(1)) * s.h / h;
                let last = (to * s.h).div_ceil(h).min(s.h);
                let mut have = [usize::MAX; 2];
                for y in first..last {
                    let at = y * h * 256 / s.h;
                    let (y0, fy) = (at / 256, at as u32 % 256);
                    let need = [y0, if fy == 0 { y0 } else { (y0 + 1).min(h - 1) }];
                    if have[1] == need[0] && have[0] != need[0] {
                        rows.swap(0, 1);
                        have.swap(0, 1);
                    }
                    for k in 0..2 {
                        if have[k] != need[k] {
                            rows[k].copy_from_slice(&picture[need[k] * w..(need[k] + 1) * w]);
                            if let Some(c) = seen {
                                cursor_overlay::draw_row(c, need[k] as i32, &mut rows[k]);
                            }
                            have[k] = need[k];
                        }
                    }
                    line.clear();
                    if s.w == w && fy == 0 {
                        line.extend_from_slice(&rows[0]);
                    } else {
                        line.extend((0..s.w).map(|x| {
                            let at = x * w * 256 / s.w;
                            let (x0, fx) = (at / 256, at as u32 % 256);
                            let x1 = (x0 + 1).min(w - 1);
                            mix(mix(rows[0][x0], rows[0][x1], fx), mix(rows[1][x0], rows[1][x1], fx), fy)
                        }));
                    }
                    if s.swap {
                        for p in line.iter_mut() {
                            *p = *p & 0xFF00_FF00 | (*p & 0xFF) << 16 | (*p >> 16 & 0xFF);
                        }
                    }
                    unsafe {
                        let to = s.fb.add((s.y + y) * s.stride + s.x);
                        core::ptr::copy_nonoverlapping(line.as_ptr(), to, line.len());
                    }
                }
            }
        }
    }
}
