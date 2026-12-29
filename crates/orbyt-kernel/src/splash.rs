//! The boot screen: the Orbyt logo and a progress bar that follows what is really loading.
//!
//! The kernel starts it as soon as there is a screen and a clock; whoever loads something
//! says how far it is with [`stage`] and [`progress`]. The bar glides towards that point (and
//! creeps a little inside the current stage, so a slow disk does not look like a hang), but
//! it never fills up until [`finish`] is called, when everything is ready: then it completes
//! and the desktop appears right away.
//!
//! It is drawn from the timer interrupt of the boot CPU, so it moves smoothly whatever the
//! cores are doing. Every frame only writes the few pixels that change.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use orbyt_gfx::icons::draw_orbyt_logo;
use orbyt_gfx::{Canvas, Color, PixelFormat};

use crate::boot_info::FramebufferInfo;
use crate::timer;

const LOGO: usize = 144;
const BAR_W: usize = 240;
const BAR_H: usize = 6;
const FADE_MS: u64 = 260;
const FRAME_MS: u64 = 16;
/// Fixed point of the bar: 1.0 = everything loaded.
const ONE: u32 = 1 << 16;

/// What boot goes through, and how far the bar is when each stage begins (per mille).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Stage {
    Hardware = 0,
    /// Reading the saved state from the disk (most of the time, with many files).
    Reading = 1,
    /// Turning it into files.
    Unpacking = 2,
    /// Apps, preferences, wallpaper.
    Desktop = 3,
}
const STARTS: [u32; 5] = [0, 120, 760, 880, 985];

struct Screen {
    fb: *mut u32,
    stride: usize,
    w: usize,
    h: usize,
    fmt: PixelFormat,
    /// White logo on black, one brightness value per pixel.
    logo: Vec<u8>,
    start_ms: u64,
    last_ms: u64,
    /// What the bar shows now.
    shown: u32,
    logo_done: bool,
    drawn_fill: usize,
}

static SCREEN: crate::memory::SpinLock<Option<Screen>> = crate::memory::SpinLock::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static TARGET: AtomicU32 = AtomicU32::new(0);
/// The bar may creep up to here by itself.
static CEILING: AtomicU32 = AtomicU32::new(0);
static STAGE: AtomicU32 = AtomicU32::new(0);
static FULL_AT: AtomicU64 = AtomicU64::new(0);

fn mille(v: u32) -> u32 {
    (v as u64 * ONE as u64 / 1000) as u32
}

/// Shows the logo (fading in) and the empty bar.
pub fn start(fb: &FramebufferInfo) {
    let (w, h) = (fb.width, fb.height);
    if fb.base == 0 || w < 320 || h < 240 {
        return;
    }
    let mut c = Canvas::new(LOGO, LOGO, fb.pixel_format);
    c.clear(Color::BLACK);
    draw_orbyt_logo(&mut c, LOGO as i32 / 2, LOGO as i32 / 2, LOGO as i32, Color::WHITE);
    // White on black: any channel is the brightness.
    let logo = c.pixels.iter().map(|p| (p >> 8) as u8).collect();
    let now = timer::uptime_ms();
    *SCREEN.lock() = Some(Screen {
        fb: fb.base as *mut u32,
        stride: fb.stride,
        w,
        h,
        fmt: fb.pixel_format,
        logo,
        start_ms: now,
        last_ms: now,
        shown: 0,
        logo_done: false,
        drawn_fill: usize::MAX,
    });
    stage(Stage::Hardware);
    ACTIVE.store(true, Ordering::Release);
    timer::set_tick_hook(tick);
}

unsafe impl Send for Screen {}

/// A new stage begins.
pub fn stage(s: Stage) {
    STAGE.store(s as u32, Ordering::Relaxed);
    TARGET.fetch_max(mille(STARTS[s as usize]), Ordering::Relaxed);
    // By itself, up to a third of the stage.
    let (a, b) = (STARTS[s as usize], STARTS[s as usize + 1]);
    CEILING.fetch_max(mille(a + (b - a) / 3), Ordering::Relaxed);
    pump();
}

/// `done` of `total` of the current stage.
pub fn progress(done: u64, total: u64) {
    let i = (STAGE.load(Ordering::Relaxed) as usize).min(3);
    let (a, b) = (STARTS[i] as u64, STARTS[i + 1] as u64);
    let v = a * 64 + (b - a) * 64 * done.min(total) / total.max(1);
    TARGET.fetch_max((v * ONE as u64 / 64_000) as u32, Ordering::Relaxed);
    pump();
}

/// Everything is ready: completes the bar and stops drawing. Returns once it has been seen
/// full for an instant, so the next screen can come right after.
pub fn finish() {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    TARGET.store(ONE, Ordering::Release);
    let t0 = timer::uptime_ms();
    loop {
        pump();
        let full = FULL_AT.load(Ordering::Acquire);
        let now = timer::uptime_ms();
        if (full != 0 && now >= full + 60) || now > t0 + 700 {
            break;
        }
        timer::sleep_ms(4);
    }
    ACTIVE.store(false, Ordering::Release);
    timer::clear_tick_hook(tick);
    *SCREEN.lock() = None;
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// OrbytOS Web has no timer interrupt: it draws whenever there is news.
fn pump() {
    #[cfg(target_arch = "wasm32")]
    tick();
}

fn tick() {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let now = timer::uptime_ms();
    // The interrupt may come while this CPU is inside `start` or `finish`, but those hold the
    // lock with interrupts off, so it is never waited for here.
    let mut g = SCREEN.lock();
    if let Some(s) = g.as_mut() {
        if now >= s.last_ms + FRAME_MS {
            let dt = (now - s.last_ms).min(100);
            s.last_ms = now;
            unsafe { s.frame(now, dt) };
        }
    }
}

impl Screen {
    unsafe fn frame(&mut self, now: u64, dt: u64) {
        let (cx, cy) = (self.w / 2, self.h / 2);
        if !self.logo_done {
            let a = ((now - self.start_ms) * 256 / FADE_MS).min(256) as u32;
            let (x0, y0) = (cx - LOGO / 2, (cy - 42).saturating_sub(LOGO / 2));
            for y in 0..LOGO {
                let row = self.fb.add((y0 + y) * self.stride + x0);
                for x in 0..LOGO {
                    let v = (self.logo[y * LOGO + x] as u32 * a) >> 8;
                    core::ptr::write_volatile(row.add(x), v | v << 8 | v << 16);
                }
            }
            self.logo_done = a == 256;
        }

        let target = TARGET.load(Ordering::Acquire);
        let done = target >= ONE;
        // Towards the target, faster the further it is; full speed when everything is ready.
        let gap = target.saturating_sub(self.shown) as u64;
        let tau = if done { 45 } else { 110 };
        let mut step = gap * dt / tau;
        if gap > 0 {
            step = step.max(dt * ONE as u64 / if done { 1_500 } else { 12_000 }).min(gap);
        }
        // Nothing new: a slow creep that never leaves the first part of the stage.
        let ceiling = CEILING.load(Ordering::Relaxed);
        if step == 0 && self.shown < ceiling {
            step = ((ceiling - self.shown) as u64 * dt / 3_000).max(1);
        }
        self.shown += step as u32;
        if done && self.shown >= ONE {
            self.shown = ONE;
            let _ = FULL_AT.compare_exchange(0, now, Ordering::AcqRel, Ordering::Relaxed);
        }
        self.bar();
    }

    /// The pill: antialiased ends, and a fractional last column so it glides.
    unsafe fn bar(&mut self) {
        // Fill in 1/16 of a pixel.
        let fill = (BAR_H * 16) + (((BAR_W - BAR_H) * 16) as u64 * self.shown as u64 / ONE as u64) as usize;
        if fill == self.drawn_fill {
            return;
        }
        self.drawn_fill = fill;
        let (x0, y0) = (self.w / 2 - BAR_W / 2, self.h / 2 + 72);
        let px = |v: u32| Color::rgb(v as u8, v as u8, (v + v / 64).min(255) as u8).to_pixel(self.fmt);
        for y in 0..BAR_H {
            let row = self.fb.add((y0 + y) * self.stride + x0);
            for x in 0..BAR_W {
                let track = cover(x, y, BAR_W * 16);
                let lit = cover(x, y, fill);
                let v = (44 * track / 256) * (256 - lit) / 256 + 246 * lit / 256;
                core::ptr::write_volatile(row.add(x), px(v));
            }
        }
    }
}

/// How much of pixel (x, y) a pill `len16`/16 pixels long covers, 0..=256.
fn cover(x: usize, y: usize, len16: usize) -> u32 {
    let r = (BAR_H * 8) as i32; // radius, in 1/16 px
    let mut n = 0;
    for (sx, sy) in [(4, 4), (12, 4), (4, 12), (12, 12)] {
        let (px, py) = ((x * 16 + sx) as i32, (y * 16 + sy) as i32);
        let nx = px.clamp(r, (len16 as i32 - r).max(r));
        let (dx, dy) = (px - nx, py - r);
        if dx * dx + dy * dy <= r * r {
            n += 64;
        }
    }
    n
}
