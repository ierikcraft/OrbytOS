//! Smooth mouse cursor drawn straight onto the framebuffer from the PIT interrupt (250 Hz).
//!
//! The desktop is composited into the backbuffer *without* the cursor. After every present,
//! the cursor is stamped on the framebuffer (saving the pixels underneath). From then on the
//! timer interrupt moves it on its own whenever the mouse moves, so the pointer stays fluid
//! even while the main loop is busy (webcam frames, page loads, big redraws…).
//!
//! Everything here is allocation-free and lock-free so it is safe to run inside the IRQ.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use orbyt_gfx::icons::draw_cursor;
use orbyt_gfx::{Canvas, Color, PixelFormat};
use orbyt_kernel::{io, ps2, timer};

const SW: usize = 21;
const SH: usize = 21;
/// Cursor shapes: 0 arrow, 1 resize ↔, 2 resize ↕, 3 resize ⤡ (nw-se), 4 resize ⤢ (ne-sw).
const KINDS: usize = 5;
/// Hotspot of the resize cursors (centre of the sprite).
const RESIZE_HOT: i32 = 10;

static KIND: AtomicU8 = AtomicU8::new(0);

/// Selects the cursor shape (see `KINDS`). Takes effect on the next timer tick.
pub fn set_kind(k: u8) {
    KIND.store(k.min(KINDS as u8 - 1), Ordering::Release);
}

fn hotspot(k: usize) -> (i32, i32) {
    if k == 0 {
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
    /// Framebuffer pixels under the cursor, as they were before it was stamped.
    saved: [u32; SW * SH],
    has_saved: bool,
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
    saved: [0; SW * SH],
    has_saved: false,
    x: 0,
    y: 0,
};

static READY: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Builds the cursor sprite (same look as `draw_cursor`, shadow included) and registers the IRQ hook.
pub fn init(fb: *mut u32, stride: usize, width: usize, height: usize, format: PixelFormat) {
    unsafe {
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        st.fb = fb;
        st.stride = stride;
        st.width = width as i32;
        st.height = height as i32;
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

unsafe fn restore(st: &mut State) {
    if !st.has_saved || st.fb.is_null() {
        return;
    }
    for dy in 0..SH as i32 {
        let py = st.y + dy;
        if py < 0 || py >= st.height {
            continue;
        }
        for dx in 0..SW as i32 {
            let px = st.x + dx;
            if px < 0 || px >= st.width {
                continue;
            }
            *st.fb.add(py as usize * st.stride + px as usize) = st.saved[dy as usize * SW + dx as usize];
        }
    }
    st.has_saved = false;
}

/// Stamps the current cursor shape with its hotspot at (mx, my).
unsafe fn stamp(st: &mut State, mx: i32, my: i32) {
    if st.fb.is_null() {
        return;
    }
    let k = (KIND.load(Ordering::Acquire) as usize).min(KINDS - 1);
    st.kind = k;
    let (hx, hy) = hotspot(k);
    let (x, y) = (mx - hx, my - hy);
    st.x = x;
    st.y = y;
    for dy in 0..SH as i32 {
        let py = y + dy;
        if py < 0 || py >= st.height {
            continue;
        }
        for dx in 0..SW as i32 {
            let px = x + dx;
            if px < 0 || px >= st.width {
                continue;
            }
            let i = dy as usize * SW + dx as usize;
            let p = st.fb.add(py as usize * st.stride + px as usize);
            st.saved[i] = *p;
            let a = st.alpha[k][i] as u32;
            if a > 0 {
                *p = blend(*p, st.color[k][i], a);
            }
        }
    }
    st.has_saved = true;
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
        let kind_changed = KIND.load(Ordering::Acquire) as usize != st.kind;
        if !st.has_saved || kind_changed || mx - hx != st.x || my - hy != st.y {
            restore(st);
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
        restore(st);
        ENABLED.store(false, Ordering::Release);
        if were_enabled {
            io::sti();
        }
    }
}

/// Copies the backbuffer (composited without cursor) to the screen and stamps the cursor
/// atomically, so the IRQ never sees a half-presented frame.
pub fn present(canvas: &Canvas, fb: *mut u32, stride: usize, show_cursor: bool) {
    if !READY.load(Ordering::Acquire) {
        unsafe { canvas.present_to_framebuffer(fb, stride) };
        return;
    }
    let were_enabled = io::interrupts_enabled();
    unsafe {
        io::cli();
        canvas.present_to_framebuffer(fb, stride);
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        st.has_saved = false; // the old cursor was overwritten by the new frame
        if show_cursor {
            let (mx, my) = ps2::current_mouse_pos();
            stamp(st, mx, my);
        }
        ENABLED.store(show_cursor, Ordering::Release);
        if were_enabled {
            io::sti();
        }
    }
}

/// Copies only `rect` from the backbuffer to the framebuffer, preserving or re-stamping the
/// 250 Hz hardware cursor overlay cleanly when it overlaps the updated region.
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
    let row_w = x1 - x0;

    if !READY.load(Ordering::Acquire) {
        unsafe {
            for row in y0..y1 {
                let src = canvas.pixels.as_ptr().add(row * canvas.width + x0);
                let dst = fb.add(row * stride + x0);
                core::ptr::copy_nonoverlapping(src, dst, row_w);
            }
        }
        return;
    }

    let were_enabled = io::interrupts_enabled();
    unsafe {
        io::cli();
        let st = &mut *core::ptr::addr_of_mut!(STATE);
        let overlaps = st.has_saved
            && st.x < x1 as i32
            && st.x + SW as i32 > x0 as i32
            && st.y < y1 as i32
            && st.y + SH as i32 > y0 as i32;
        if st.has_saved && (overlaps || !show_cursor) {
            restore(st);
        }
        for row in y0..y1 {
            let src = canvas.pixels.as_ptr().add(row * canvas.width + x0);
            let dst = fb.add(row * stride + x0);
            core::ptr::copy_nonoverlapping(src, dst, row_w);
        }
        if show_cursor && (overlaps || !st.has_saved) {
            let (mx, my) = ps2::current_mouse_pos();
            stamp(st, mx, my);
        }
        ENABLED.store(show_cursor, Ordering::Release);
        if were_enabled {
            io::sti();
        }
    }
}
