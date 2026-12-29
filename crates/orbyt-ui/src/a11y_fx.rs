//! Accessibility effects applied to the finished frame, right before it is presented:
//! the magnifier (Lupa), colour filters (greyscale, invert, colour-blindness correction)
//! and the screen flash used instead of / together with alert sounds.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use orbyt_gfx::shapes::stroke_rounded_rect;
use orbyt_gfx::{Canvas, Color, PixelFormat};
use orbyt_kernel::timer;

use crate::prefs::{self, ColorFilter};

const FLASH_MS: u64 = 260;
static FLASH_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

const LENS_W: i32 = 360;
const LENS_H: i32 = 230;

/// Flashes the screen (Accesibilidad → "Destello de pantalla con alertas").
pub fn trigger_flash() {
    if prefs::a11y().flash_alerts {
        FLASH_UNTIL_MS.store(timer::uptime_ms() + FLASH_MS, Ordering::Release);
    }
}

/// True while an effect needs new frames even without input (the flash fading out).
pub fn wants_frame() -> bool {
    timer::uptime_ms() < FLASH_UNTIL_MS.load(Ordering::Acquire) + 40
}

/// True if any effect changes the picture (so fast partial presents must be skipped).
pub fn active() -> bool {
    let a = prefs::a11y();
    a.zoom_on || a.color_filter != ColorFilter::None || wants_frame()
}

/// Applies the enabled effects to the composed frame. `mx, my` is the pointer.
pub fn apply(canvas: &mut Canvas, mx: i32, my: i32) {
    let a = prefs::a11y();
    if a.zoom_on {
        magnifier(canvas, mx, my, a.zoom_level.clamp(2, 4) as i32);
    }
    if a.color_filter != ColorFilter::None {
        color_filter(canvas, a.color_filter, a.filter_intensity.clamp(10, 100) as i32);
    }
    let until = FLASH_UNTIL_MS.load(Ordering::Acquire);
    let now = timer::uptime_ms();
    if now < until {
        let left = (until - now) as i32;
        let alpha = (left * 150 / FLASH_MS as i32).clamp(0, 150) as u8;
        canvas.fill_rect_alpha(0, 0, canvas.width as i32, canvas.height as i32, Color::rgba(255, 255, 255, alpha));
    }
}

/// A floating lens that follows the pointer and shows the area under it enlarged.
fn magnifier(canvas: &mut Canvas, mx: i32, my: i32, zoom: i32) {
    let (sw, sh) = (canvas.width as i32, canvas.height as i32);
    let lw = LENS_W.min(sw);
    let lh = LENS_H.min(sh);
    // The lens sits centred on the pointer, kept on screen.
    let lx = (mx - lw / 2).clamp(0, (sw - lw).max(0));
    let ly = (my - lh / 2).clamp(0, (sh - lh).max(0));
    // Source area (1/zoom of the lens) centred on the pointer.
    let srcw = lw / zoom;
    let srch = lh / zoom;
    let sx = (mx - srcw / 2).clamp(0, (sw - srcw).max(0));
    let sy = (my - srch / 2).clamp(0, (sh - srch).max(0));
    let w = canvas.width;
    let mut src: Vec<u32> = Vec::with_capacity((srcw * srch) as usize);
    for y in 0..srch {
        let row = (sy + y) as usize * w;
        src.extend_from_slice(&canvas.pixels[row + sx as usize..row + (sx + srcw) as usize]);
    }
    for y in 0..lh {
        let srow = ((y / zoom).min(srch - 1) * srcw) as usize;
        let drow = (ly + y) as usize * w;
        for x in 0..lw {
            canvas.pixels[drow + (lx + x) as usize] = src[srow + (x / zoom).min(srcw - 1) as usize];
        }
    }
    let theme_accent = Color::rgb(10, 132, 255);
    stroke_rounded_rect(canvas, lx, ly, lw, lh, 10, theme_accent);
    stroke_rounded_rect(canvas, lx + 1, ly + 1, lw - 2, lh - 2, 9, Color::rgba(255, 255, 255, 160));
}

/// Shifts of the red and blue channels inside a packed pixel.
fn channel_shifts(fmt: PixelFormat) -> (u32, u32) {
    match fmt {
        PixelFormat::Rgbx => (0, 16),
        PixelFormat::Bgrx => (16, 0),
    }
}

/// 3×3 colour matrices in 1/1024 fixed point.
type Mat = [[i32; 3]; 3];

// Simulation of each colour-vision deficiency (Viénot et al.).
const SIM_PROTAN: Mat = [[581, 443, 0], [571, 453, 0], [0, 248, 776]];
const SIM_DEUTAN: Mat = [[640, 384, 0], [717, 307, 0], [0, 307, 717]];
const SIM_TRITAN: Mat = [[973, 51, 0], [0, 443, 581], [0, 486, 538]];
// Where the lost information is moved so it becomes visible again (daltonisation).
const SHIFT_RG: Mat = [[0, 0, 0], [717, 1024, 0], [717, 0, 1024]];
const SHIFT_BY: Mat = [[1024, 0, 717], [0, 1024, 717], [0, 0, 0]];

#[inline]
fn mul(m: &Mat, r: i32, g: i32, b: i32) -> (i32, i32, i32) {
    (
        (m[0][0] * r + m[0][1] * g + m[0][2] * b) >> 10,
        (m[1][0] * r + m[1][1] * g + m[1][2] * b) >> 10,
        (m[2][0] * r + m[2][1] * g + m[2][2] * b) >> 10,
    )
}

fn color_filter(canvas: &mut Canvas, f: ColorFilter, pct: i32) {
    let (rs, bs) = channel_shifts(canvas.format);
    let (sim, shift) = match f {
        ColorFilter::Protanopia => (SIM_PROTAN, SHIFT_RG),
        ColorFilter::Deuteranopia => (SIM_DEUTAN, SHIFT_RG),
        ColorFilter::Tritanopia => (SIM_TRITAN, SHIFT_BY),
        _ => (SIM_PROTAN, SHIFT_RG),
    };
    for px in canvas.pixels.iter_mut() {
        let p = *px;
        let r = ((p >> rs) & 0xFF) as i32;
        let g = ((p >> 8) & 0xFF) as i32;
        let b = ((p >> bs) & 0xFF) as i32;
        let (nr, ng, nb) = match f {
            ColorFilter::Grayscale => {
                let l = (r * 306 + g * 601 + b * 117) >> 10;
                (l, l, l)
            }
            ColorFilter::Invert => (255 - r, 255 - g, 255 - b),
            ColorFilter::None => (r, g, b),
            _ => {
                let (sr, sg, sb) = mul(&sim, r, g, b);
                let (er, eg, eb) = (r - sr, g - sg, b - sb);
                let (cr, cg, cb) = mul(&shift, er, eg, eb);
                // SHIFT matrices include the identity on the kept channels: add only the correction.
                match f {
                    ColorFilter::Tritanopia => (r + cr - er, g + cg - eg, b),
                    _ => (r, g + cg - eg, b + cb - eb),
                }
            }
        };
        let mix = |o: i32, n: i32| -> u32 { ((o * (100 - pct) + n.clamp(0, 255) * pct) / 100) as u32 };
        *px = (p & 0xFF00_0000) | (mix(r, nr) << rs) | (mix(g, ng) << 8) | (mix(b, nb) << bs);
    }
}
