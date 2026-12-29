//! Smooth mouse cursor drawn straight onto the framebuffer from the PIT interrupt (250 Hz).
//!
//! The desktop is composited into the backbuffer *without* the cursor. What is on the screen is
//! also kept in normal memory (reading a graphics card's takes a thousand times longer): only
//! what changed is sent, and the cursor is drawn over that copy. The timer interrupt moves it
//! on its own whenever the mouse moves, so the pointer stays fluid even while the main loop is
//! busy (webcam frames, page loads, big redraws…).
//!
//! Everything here is allocation-free and lock-free so it is safe to run inside the IRQ.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use orbyt_gfx::icons::draw_cursor;
use orbyt_gfx::{Canvas, Color, PixelFormat};
use orbyt_kernel::{io, ps2, timer};

const SW: usize = 42;
const SH: usize = 42;
/// Side of the base (normal size) sprites.
const BASE: usize = 21;
/// Cursor shapes: 0 arrow, 1 resize ↔, 2 resize ↕, 3 resize ⤡ (nw-se), 4 resize ⤢ (ne-sw),
/// 5 arrow ×1.5 and 6 arrow ×2 (Accesibilidad → Tamaño del puntero).
const KINDS: usize = 7;

/// 0 normal, 1 large, 2 extra large (only the arrow grows).
static ARROW_SIZE: AtomicU8 = AtomicU8::new(0);

/// Pointer size from Accessibility (0 normal, 1 large, 2 extra large).
pub fn set_pointer_size(size: u8) {
    ARROW_SIZE.store(size.min(2), Ordering::Release);
}

/// The sprite to draw for the requested shape, with the arrow size applied.
fn effective_kind() -> usize {
    let k = (KIND.load(Ordering::Acquire) as usize).min(4);
    if k == 0 {
        match ARROW_SIZE.load(Ordering::Acquire) {
            1 => 5,
            2 => 6,
            _ => 0,
        }
    } else {
        k
    }
}
/// Hotspot of the resize cursors (centre of the sprite).
const RESIZE_HOT: i32 = 10;

static KIND: AtomicU8 = AtomicU8::new(0);

/// Selects the cursor shape (see `KINDS`). Takes effect on the next timer tick.
pub fn set_kind(k: u8) {
    KIND.store(k.min(KINDS as u8 - 1), Ordering::Release);
}

fn hotspot(k: usize) -> (i32, i32) {
    if k == 0 || k >= 5 {
        (0, 0)
    } else {
        (RESIZE_HOT, RESIZE_HOT)
    }
}

/// Double-headed resize arrow: black body, white outline, soft shadow.
fn draw_resize_cursor(canvas: &mut Canvas, kind: usize) {
    // Unit axis of the arrow (×1000 fixed point).
    let (ax, ay): (i32, i32) = match kind {
        1 => (1000, 0),
        2 => (0, 1000),
        3 => (707, 707),
        _ => (707, -707),
    };
    let c = RESIZE_HOT;
    let inside = |px: i32, py: i32| -> bool {
        let (dx, dy) = ((px - c) * 1000, (py - c) * 1000);
        let u = ((dx as i64 * ax as i64 + dy as i64 * ay as i64) / 1000).abs() as i32; // along, ×1000
        let v = ((-(dx as i64) * ay as i64 + dy as i64 * ax as i64) / 1000).abs() as i32; // across
        let shaft = v <= 1000 && u <= 6500;
        let head = u >= 3500 && u <= 8500 && v <= (8500 - u);
        shaft || head
    };
    for py in 0..SH as i32 {
        for px in 0..SW as i32 {
            if inside(px, py) {
                canvas.put_pixel(px, py, Color::BLACK);
                continue;
            }
            let mut outline = false;
            for (ox, oy) in [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                if inside(px + ox, py + oy) {
                    outline = true;
                    break;
                }
            }
            if outline {
                canvas.put_pixel(px, py, Color::WHITE);
            } else if inside(px - 1, py - 2) || inside(px - 2, py - 1) {
                canvas.blend_pixel(px, py, Color::BLACK, 60);
            }
        }
    }
}

struct State {
    fb: *mut u32,
    stride: usize,
    width: i32,
    height: i32,
    /// Sprites: premultiplied colour (packed, framebuffer format) + alpha per pixel.
    color: [[u32; SW * SH]; KINDS],
    alpha: [[u8; SW * SH]; KINDS],
    /// Shape currently stamped on the framebuffer.
    kind: usize,
    /// What the screen shows, without the cursor.
    screen: Vec<u32>,
    /// The cursor is on the screen, at `x`, `y`.
    drawn: bool,
    x: i32,
    y: i32,
}

static mut STATE: State = State {
    fb: core::ptr::null_mut(),
    stride: 0,
    width: 0,
    height: 0,
    color: [[0; SW * SH]; KINDS],
    alpha: [[0; SW * SH]; KINDS],
    kind: 0,
    screen: Vec::new(),
    drawn: false,
    x: 0,
    y: 0,
};

static READY: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
/// `screen` is what the framebuffer has. Not so after somebody else draws on it.
static KNOWN: AtomicBool = AtomicBool::new(false);

/// Frames shown, microseconds taken to compose and to send them, and the longest ones.
static FRAMES: AtomicU32 = AtomicU32::new(0);
static COMPOSED: AtomicU32 = AtomicU32::new(0);
static COMPOSE_US: AtomicU64 = AtomicU64::new(0);
static SEND_US: AtomicU64 = AtomicU64::new(0);
static LONGEST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static ROWS: AtomicU64 = AtomicU64::new(0);

/// A frame took this long to compose (without sending it).
pub fn composed(us: u64) {
    COMPOSED.fetch_add(1, Ordering::Relaxed);
    COMPOSE_US.fetch_add(us, Ordering::Relaxed);
    LONGEST[0].fetch_max(us, Ordering::Relaxed);
}

/// How long drawing takes, since the last time this was asked.
pub fn timings() -> alloc::string::String {
    let n = FRAMES.swap(0, Ordering::Relaxed).max(1) as u64;
    alloc::format!(
        "{} fotogramas; componer {} us (máx {}), enviar {} us (máx {}), {} filas de media",
        n,
        COMPOSE_US.swap(0, Ordering::Relaxed) / COMPOSED.swap(0, Ordering::Relaxed).max(1) as u64,
        LONGEST[0].swap(0, Ordering::Relaxed),
        SEND_US.swap(0, Ordering::Relaxed) / n,
        LONGEST[1].swap(0, Ordering::Relaxed),
        ROWS.swap(0, Ordering::Relaxed) / n
    )
}

/// Builds the cursor sprite (same look as `draw_cursor`, shadow included) and registers the IRQ hook.
pub fn init(fb: *mut u32, stride: usize, width: usize, height: usize, format: PixelFormat) {
    unsafe {
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        st.fb = fb;
        st.stride = stride;
        ENABLED.store(false, Ordering::Release);
        KNOWN.store(false, Ordering::Release);
        st.drawn = false;
        st.width = width as i32;
        st.height = height as i32;
        if st.screen.len() != width * height {
            st.screen = alloc::vec![0; width * height];
        }
    }
    for k in 0..KINDS {
    // Render on black and on white: the difference gives exact per-pixel alpha.
    let mut on_black = Canvas::new(SW, SH, format);
    on_black.clear(Color::BLACK);
    let mut on_white = Canvas::new(SW, SH, format);
    on_white.clear(Color::WHITE);
    if k == 0 {
        draw_cursor(&mut on_black, 0, 0);
        draw_cursor(&mut on_white, 0, 0);
    } else if k >= 5 {
        // Bigger arrow: the normal one, enlarged (×1.5 or ×2) with nearest-neighbour sampling.
        let mut base_b = Canvas::new(BASE, BASE, format);
        base_b.clear(Color::BLACK);
        let mut base_w = Canvas::new(BASE, BASE, format);
        base_w.clear(Color::WHITE);
        draw_cursor(&mut base_b, 0, 0);
        draw_cursor(&mut base_w, 0, 0);
        let (num, den) = if k == 5 { (2, 3) } else { (1, 2) };
        for y in 0..SH {
            for x in 0..SW {
                let (bx, by) = (x * num / den, y * num / den);
                if bx < BASE && by < BASE {
                    on_black.pixels[y * SW + x] = base_b.pixels[by * BASE + bx];
                    on_white.pixels[y * SW + x] = base_w.pixels[by * BASE + bx];
                }
            }
        }
    } else {
        draw_resize_cursor(&mut on_black, k);
        draw_resize_cursor(&mut on_white, k);
    }

    unsafe {
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        for i in 0..SW * SH {
            let b = on_black.pixels[i];
            let w = on_white.pixels[i];
            // Use the channel with the largest spread; all channels share the same alpha.
            let mut a = 0u32;
            for sh in [0u32, 8, 16] {
                let cb = (b >> sh) & 0xFF;
                let cw = (w >> sh) & 0xFF;
                a = a.max(255 - cw.saturating_sub(cb));
            }
            st.alpha[k][i] = a.min(255) as u8;
            // Premultiplied colour == the pixel rendered over black.
            st.color[k][i] = b & 0x00FF_FFFF;
        }
    }
    }
    READY.store(true, Ordering::Release);
    timer::set_tick_hook(on_tick);
}

#[inline]
fn blend(dst: u32, src_premul: u32, a: u32) -> u32 {
    let inv = 255 - a;
    let mut out = 0u32;
    for sh in [0u32, 8, 16] {
        let d = (dst >> sh) & 0xFF;
        let s = (src_premul >> sh) & 0xFF;
        let v = (s + (d * inv + 127) / 255).min(255);
        out |= v << sh;
    }
    out | (dst & 0xFF00_0000)
}

/// The cursor's rectangle at (x, y), cut to the screen: rows, columns.
fn area(st: &State, x: i32, y: i32) -> (core::ops::Range<i32>, core::ops::Range<i32>) {
    (y.max(0)..(y + SH as i32).min(st.height), x.max(0)..(x + SW as i32).min(st.width))
}

/// Takes the cursor off the screen, except where it is going to be drawn next (`then`).
unsafe fn restore(st: &mut State, then: Option<(i32, i32)>) {
    if !st.drawn || st.fb.is_null() {
        return;
    }
    let (rows, cols) = area(st, st.x, st.y);
    for py in rows {
        for px in cols.clone() {
            if then.is_some_and(|(x, y)| (x..x + SW as i32).contains(&px) && (y..y + SH as i32).contains(&py)) {
                continue;
            }
            st.fb.add(py as usize * st.stride + px as usize).write_volatile(st.screen[(py * st.width + px) as usize]);
        }
    }
    st.drawn = false;
}

/// Draws the current cursor shape with its hotspot at (mx, my).
unsafe fn stamp(st: &mut State, mx: i32, my: i32) {
    if st.fb.is_null() {
        return;
    }
    let k = effective_kind();
    st.kind = k;
    let (hx, hy) = hotspot(k);
    let (x, y) = (mx - hx, my - hy);
    st.x = x;
    st.y = y;
    let (rows, cols) = area(st, x, y);
    for py in rows {
        for px in cols.clone() {
            let i = (py - y) as usize * SW + (px - x) as usize;
            let under = st.screen[(py * st.width + px) as usize];
            let a = st.alpha[k][i] as u32;
            let v = if a > 0 { blend(under, st.color[k][i], a) } else { under };
            st.fb.add(py as usize * st.stride + px as usize).write_volatile(v);
        }
    }
    st.drawn = true;
}

pub const HEIGHT: usize = SH;

/// Corner of the pointer's picture now, and its shape.
pub fn place() -> (i32, i32, usize) {
    let k = effective_kind();
    let ((mx, my), (hx, hy)) = (ps2::current_mouse_pos(), hotspot(k));
    (mx - hx, my - hy, k)
}

/// Draws the pointer's part of row `y` of the screen.
pub fn draw_row((cx, cy, k): (i32, i32, usize), y: i32, row: &mut [u32]) {
    if !(0..SH as i32).contains(&(y - cy)) || !READY.load(Ordering::Acquire) {
        return;
    }
    let st = unsafe { &*core::ptr::addr_of!(STATE) };
    for dx in 0..SW {
        let i = (y - cy) as usize * SW + dx;
        let a = st.alpha[k][i] as u32;
        if let (true, Ok(x)) = (a > 0, usize::try_from(cx + dx as i32)) {
            if let Some(p) = row.get_mut(x) {
                *p = blend(*p, st.color[k][i], a);
            }
        }
    }
}

/// PIT hook: follow the mouse on the framebuffer. Runs with interrupts disabled.
fn on_tick() {
    if !ENABLED.load(Ordering::Acquire) || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    ps2::tick_poll_absolute();
    let (mx, my) = ps2::current_mouse_pos();
    unsafe {
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        let (hx, hy) = hotspot(st.kind);
        let kind_changed = effective_kind() != st.kind;
        if !st.drawn || kind_changed || mx - hx != st.x || my - hy != st.y {
            let (hx, hy) = hotspot(effective_kind());
            restore(st, Some((mx - hx, my - hy)));
            stamp(st, mx, my);
        }
    }
    BUSY.store(false, Ordering::Release);
}

/// Hides the overlay cursor and stops the IRQ from drawing it, for code that writes the
/// framebuffer directly (fade transitions). The next `present` turns it back on.
pub fn suspend() {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let were_enabled = io::interrupts_enabled();
    unsafe {
        io::cli();
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        restore(st, None);
        ENABLED.store(false, Ordering::Release);
        KNOWN.store(false, Ordering::Release);
        if were_enabled {
            io::sti();
        }
    }
}

/// First and last changed pixels of a row, in steps of 16.
fn changed(new: &[u32], old: &[u32]) -> Option<(usize, usize)> {
    let differ = |(a, b): (&[u32], &[u32])| a.iter().zip(b).fold(0, |d, (a, b)| d | (a ^ b)) != 0;
    let first = new.chunks(16).zip(old.chunks(16)).position(differ)?;
    let n = new.len().div_ceil(16);
    let last = (first..n).rev().find(|&k| {
        let r = k * 16..(k * 16 + 16).min(new.len());
        differ((&new[r.clone()], &old[r]))
    })?;
    Some((first * 16, (last * 16 + 16).min(new.len())))
}

/// Sends to the screen what changed in the rows and columns given, a few rows at a time, so
/// that the clock (and with it the cursor) never waits for long.
unsafe fn send(canvas: &Canvas, x0: usize, x1: usize, y0: usize, y1: usize, show_cursor: bool) {
    const BAND: usize = 16;
    let t0 = timer::now_ns();
    let w = canvas.width;
    let known = KNOWN.load(Ordering::Acquire);
    let st = core::ptr::addr_of_mut!(STATE);
    let mut sent = 0;
    let mut y = y0;
    while y < y1 {
        let end = (y + BAND).min(y1);
        let mut parts = [None; BAND];
        for row in y..end {
            let (a, b) = (row * w + x0, row * w + x1);
            // The interrupt only reads it.
            let old = core::slice::from_raw_parts((*st).screen.as_ptr().add(a), b - a);
            parts[row - y] = if known { changed(&canvas.pixels[a..b], old) } else { Some((0, b - a)) };
        }
        if parts.iter().any(|p| p.is_some()) {
            let were_enabled = io::interrupts_enabled();
            io::cli();
            let st = &mut *st;
            let mut under = false;
            for (row, p) in (y..end).zip(parts) {
                let Some((a, b)) = p else { continue };
                let src = &canvas.pixels[row * w + x0 + a..row * w + x0 + b];
                st.screen[row * w + x0 + a..row * w + x0 + b].copy_from_slice(src);
                core::ptr::copy_nonoverlapping(src.as_ptr(), st.fb.add(row * st.stride + x0 + a), b - a);
                sent += 1;
                let (r, l) = (row as i32, (x0 + a) as i32);
                under |= (st.y..st.y + SH as i32).contains(&r) && l < st.x + SW as i32 && (x0 + b) as i32 > st.x;
            }
            if under && st.drawn {
                let (mx, my) = ps2::current_mouse_pos();
                if show_cursor {
                    let (hx, hy) = hotspot(effective_kind());
                    restore(st, Some((mx - hx, my - hy)));
                    stamp(st, mx, my);
                }
            }
            if were_enabled {
                io::sti();
            }
        }
        y = end;
    }
    let were_enabled = io::interrupts_enabled();
    io::cli();
    let st = &mut *st;
    if show_cursor && !st.drawn {
        let (mx, my) = ps2::current_mouse_pos();
        stamp(st, mx, my);
    } else if !show_cursor {
        restore(st, None);
    }
    ENABLED.store(show_cursor, Ordering::Release);
    if were_enabled {
        io::sti();
    }
    let us = timer::now_ns().saturating_sub(t0) / 1000;
    FRAMES.fetch_add(1, Ordering::Relaxed);
    SEND_US.fetch_add(us, Ordering::Relaxed);
    LONGEST[1].fetch_max(us, Ordering::Relaxed);
    ROWS.fetch_add(sent, Ordering::Relaxed);
}

fn ready(canvas: &Canvas) -> bool {
    READY.load(Ordering::Acquire) && unsafe { (*core::ptr::addr_of!(STATE)).screen.len() == canvas.width * canvas.height }
}

/// Shows the backbuffer (composited without cursor), and the cursor over it.
pub fn present(canvas: &Canvas, fb: *mut u32, stride: usize, show_cursor: bool) {
    crate::screens::show(canvas, 0, canvas.height, show_cursor);
    if !ready(canvas) || fb.is_null() {
        unsafe { canvas.present_to_framebuffer(fb, stride) };
        return;
    }
    unsafe { send(canvas, 0, canvas.width, 0, canvas.height, show_cursor) };
    KNOWN.store(true, Ordering::Release);
}

/// The same with only `rect` of the backbuffer.
pub fn present_rect(
    canvas: &Canvas,
    fb: *mut u32,
    stride: usize,
    rect: orbyt_gfx::Rect,
    show_cursor: bool,
) {
    if fb.is_null() {
        return;
    }
    let x0 = rect.x.max(0).min(canvas.width as i32) as usize;
    let y0 = rect.y.max(0).min(canvas.height as i32) as usize;
    let x1 = rect.right().max(0).min(canvas.width as i32) as usize;
    let y1 = rect.bottom().max(0).min(canvas.height as i32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    if !ready(canvas) || !KNOWN.load(Ordering::Acquire) {
        return present(canvas, fb, stride, show_cursor);
    }
    crate::screens::show(canvas, y0, y1, show_cursor);
    unsafe { send(canvas, x0, x1, y0, y1, show_cursor) };
}
