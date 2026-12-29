#![no_std]

extern crate alloc;

pub mod deflate;
pub mod emoji;
pub mod emoji_data;
pub mod font;
pub mod font_data;
pub mod icon_data;
pub mod glyphs;
pub mod glass;

/// Runner that spreads `f(0..n)` over the CPU cores; the kernel installs one at boot.
/// Without it (web build, host tools) the work runs here, in order.
static PAR_RUNNER: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
pub type ParRunner = fn(usize, &(dyn Fn(usize) + Sync));

pub fn set_parallel_runner(r: ParRunner) {
    PAR_RUNNER.store(r as usize, core::sync::atomic::Ordering::Release);
}

/// Runs `f(i)` for each `i` in `0..n`, possibly at the same time on several cores.
pub fn par_for(n: usize, f: &(dyn Fn(usize) + Sync)) {
    let r = PAR_RUNNER.load(core::sync::atomic::Ordering::Acquire);
    if r == 0 || n < 2 {
        for i in 0..n {
            f(i);
        }
    } else {
        let run: ParRunner = unsafe { core::mem::transmute(r) };
        run(n, f);
    }
}

/// Splits rows `y0..y1` into bands and draws them in parallel. `f(ya, yb)` must only
/// touch pixels of its own rows.
pub fn par_rows(y0: i32, y1: i32, min_rows: i32, f: &(dyn Fn(i32, i32) + Sync)) {
    let rows = y1 - y0;
    if rows <= 0 {
        return;
    }
    let bands = ((rows / min_rows.max(1)).clamp(1, 16)) as usize;
    let per = (rows + bands as i32 - 1) / bands as i32;
    par_for(bands, &|i| {
        let a = y0 + i as i32 * per;
        let b = (a + per).min(y1);
        if a < b {
            f(a, b);
        }
    });
}

/// Raw pixel pointer that may be shared by the bands of [`par_rows`] (each writes
/// different rows).
#[derive(Clone, Copy)]
pub struct SharedPixels(pub *mut u32);
unsafe impl Send for SharedPixels {}
unsafe impl Sync for SharedPixels {}
pub mod clock_font;
pub mod icons;
pub mod image;
pub mod png;
pub mod shapes;
pub mod wallpaper;
pub mod webfont;
pub mod webp;
pub mod webfont_data;

use alloc::vec;
use alloc::vec::Vec;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgbx = 0,
    Bgrx = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);

    #[inline(always)]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    #[inline(always)]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[inline(always)]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a,
        }
    }

    #[inline(always)]
    pub fn mul_alpha(self, alpha: u8) -> Self {
        let a = ((self.a as u16 * alpha as u16 + 127) / 255) as u8;
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a,
        }
    }

    #[inline(always)]
    pub fn lerp(self, other: Self, t: u8) -> Self {
        let inv = 255u16 - t as u16;
        let t16 = t as u16;
        Self {
            r: ((self.r as u16 * inv + other.r as u16 * t16 + 127) / 255) as u8,
            g: ((self.g as u16 * inv + other.g as u16 * t16 + 127) / 255) as u8,
            b: ((self.b as u16 * inv + other.b as u16 * t16 + 127) / 255) as u8,
            a: ((self.a as u16 * inv + other.a as u16 * t16 + 127) / 255) as u8,
        }
    }

    #[inline(always)]
    pub const fn to_rgbx(self) -> u32 {
        (self.r as u32) | ((self.g as u32) << 8) | ((self.b as u32) << 16)
    }

    #[inline(always)]
    pub const fn to_bgrx(self) -> u32 {
        (self.b as u32) | ((self.g as u32) << 8) | ((self.r as u32) << 16)
    }

    #[inline(always)]
    pub const fn to_pixel(self, fmt: PixelFormat) -> u32 {
        match fmt {
            PixelFormat::Rgbx => self.to_rgbx(),
            PixelFormat::Bgrx => self.to_bgrx(),
        }
    }

    #[inline(always)]
    pub const fn from_pixel(px: u32, fmt: PixelFormat) -> (u8, u8, u8) {
        match fmt {
            PixelFormat::Rgbx => (
                (px & 0xFF) as u8,
                ((px >> 8) & 0xFF) as u8,
                ((px >> 16) & 0xFF) as u8,
            ),
            PixelFormat::Bgrx => (
                ((px >> 16) & 0xFF) as u8,
                ((px >> 8) & 0xFF) as u8,
                (px & 0xFF) as u8,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    #[inline(always)]
    pub const fn right(self) -> i32 {
        self.x + self.w
    }

    #[inline(always)]
    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }

    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    #[inline(always)]
    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    pub fn intersect(self, other: Self) -> Self {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 <= x1 || y2 <= y1 {
            Self::new(x1, y1, 0, 0)
        } else {
            Self::new(x1, y1, x2 - x1, y2 - y1)
        }
    }
}

#[inline(always)]
fn div_255(v: u32) -> u8 {
    ((v + 1 + (v >> 8)) >> 8) as u8
}

#[inline(always)]
pub fn blend_packed(dst: u32, color: Color, alpha: u8, fmt: PixelFormat) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return color.to_pixel(fmt);
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let (dr, dg, db) = Color::from_pixel(dst, fmt);
    let r = div_255(color.r as u32 * a + dr as u32 * inv);
    let g = div_255(color.g as u32 * a + dg as u32 * inv);
    let b = div_255(color.b as u32 * a + db as u32 * inv);
    Color::rgb(r, g, b).to_pixel(fmt)
}

pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub format: PixelFormat,
    pub pixels: Vec<u32>,
    clip_stack: Vec<Rect>,
    active_clip: Rect,
}

impl Canvas {
    pub fn new(width: usize, height: usize, format: PixelFormat) -> Self {
        let full = Rect::new(0, 0, width as i32, height as i32);
        Self {
            width,
            height,
            format,
            pixels: vec![0u32; width * height],
            clip_stack: Vec::with_capacity(8),
            active_clip: full,
        }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    pub fn clip(&self) -> Rect {
        self.active_clip
    }

    pub fn push_clip(&mut self, rect: Rect) {
        self.clip_stack.push(self.active_clip);
        self.active_clip = self.active_clip.intersect(rect);
    }

    pub fn pop_clip(&mut self) {
        if let Some(prev) = self.clip_stack.pop() {
            self.active_clip = prev;
        }
    }

    pub fn clear(&mut self, color: Color) {
        self.pixels.fill(color.to_pixel(self.format));
    }

    #[inline(always)]
    pub fn put_pixel(&mut self, x: i32, y: i32, color: Color) {
        if color.a == 0 || !self.active_clip.contains(x, y) {
            return;
        }
        let idx = y as usize * self.width + x as usize;
        if color.a == 255 {
            self.pixels[idx] = color.to_pixel(self.format);
        } else {
            self.pixels[idx] = blend_packed(self.pixels[idx], color, color.a, self.format);
        }
    }

    #[inline(always)]
    pub fn blend_pixel(&mut self, x: i32, y: i32, color: Color, cov_alpha: u8) {
        if cov_alpha == 0 || color.a == 0 || !self.active_clip.contains(x, y) {
            return;
        }
        let eff_a = if color.a == 255 {
            cov_alpha
        } else if cov_alpha == 255 {
            color.a
        } else {
            div_255(color.a as u32 * cov_alpha as u32)
        };
        if eff_a == 0 {
            return;
        }
        let idx = y as usize * self.width + x as usize;
        if eff_a == 255 {
            self.pixels[idx] = color.to_pixel(self.format);
        } else {
            self.pixels[idx] = blend_packed(self.pixels[idx], color, eff_a, self.format);
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        if color.a == 0 || w <= 0 || h <= 0 {
            return;
        }
        let r = self.active_clip.intersect(Rect::new(x, y, w, h));
        if r.is_empty() {
            return;
        }
        let x0 = r.x as usize;
        let x1 = r.right() as usize;
        let y0 = r.y as usize;
        let y1 = r.bottom() as usize;
        if color.a == 255 {
            let packed = color.to_pixel(self.format);
            for row in y0..y1 {
                let start = row * self.width + x0;
                self.pixels[start..start + (x1 - x0)].fill(packed);
            }
        } else {
            for row in y0..y1 {
                let start = row * self.width;
                for col in x0..x1 {
                    let idx = start + col;
                    self.pixels[idx] = blend_packed(self.pixels[idx], color, color.a, self.format);
                }
            }
        }
    }

    pub fn fill_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        self.fill_rect(x, y, w, h, color);
    }

    pub fn fill_rect_vgradient(&mut self, x: i32, y: i32, w: i32, h: i32, top: Color, bottom: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = self.active_clip.intersect(Rect::new(x, y, w, h));
        if r.is_empty() {
            return;
        }
        let denom = (h - 1).max(1);
        for row in r.y..r.bottom() {
            let t = (((row - y) * 255) / denom).clamp(0, 255) as u8;
            let c = top.lerp(bottom, t);
            if c.a == 0 {
                continue;
            }
            let start = row as usize * self.width + r.x as usize;
            let len = r.w as usize;
            if c.a == 255 {
                self.pixels[start..start + len].fill(c.to_pixel(self.format));
            } else {
                for i in 0..len {
                    let idx = start + i;
                    self.pixels[idx] = blend_packed(self.pixels[idx], c, c.a, self.format);
                }
            }
        }
    }

    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, color);
        if h > 1 {
            self.fill_rect(x, y + h - 1, w, 1, color);
        }
        if h > 2 {
            self.fill_rect(x, y + 1, 1, h - 2, color);
            if w > 1 {
                self.fill_rect(x + w - 1, y + 1, 1, h - 2, color);
            }
        }
    }

    pub fn blit_full(&mut self, src: &[u32]) {
        let len = self.pixels.len().min(src.len());
        self.pixels[..len].copy_from_slice(&src[..len]);
    }

    pub fn blit_sub_buffer(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        src: &[u32],
        src_w: usize,
        src_h: usize,
    ) {
        let r = self
            .active_clip
            .intersect(Rect::new(x, y, w, h))
            .intersect(Rect::new(0, 0, src_w as i32, src_h as i32));
        if r.is_empty() {
            return;
        }
        let len = r.w as usize;
        for row in r.y..r.bottom() {
            let src_off = row as usize * src_w + r.x as usize;
            let dst_off = row as usize * self.width + r.x as usize;
            if src_off + len <= src.len() && dst_off + len <= self.pixels.len() {
                self.pixels[dst_off..dst_off + len]
                    .copy_from_slice(&src[src_off..src_off + len]);
            }
        }
    }

    /// Alpha-blends a pre-rasterized RGBA8888 icon buffer onto the canvas, respecting `active_clip`.
    pub fn blit_rgba(&mut self, x: i32, y: i32, w: i32, h: i32, rgba: &[u8]) {
        if w <= 0 || h <= 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let r = self.active_clip.intersect(Rect::new(x, y, w, h));
        if r.is_empty() {
            return;
        }
        for py in r.y..r.bottom() {
            let sy = (py - y) as usize;
            let dst_row = py as usize * self.width;
            let src_row = sy * (w as usize);
            for px in r.x..r.right() {
                let sx = (px - x) as usize;
                let off = (src_row + sx) * 4;
                let a = rgba[off + 3];
                if a == 0 {
                    continue;
                }
                let c = Color::rgb(rgba[off], rgba[off + 1], rgba[off + 2]);
                let dst_idx = dst_row + px as usize;
                if a == 255 {
                    self.pixels[dst_idx] = c.to_pixel(self.format);
                } else {
                    self.pixels[dst_idx] = blend_packed(self.pixels[dst_idx], c, a, self.format);
                }
            }
        }
    }

    /// Draws an RGBA image scaled into the destination rect `(dx, dy, dw, dh)`, sampling the
    /// source sub-rect `(sx, sy, sw, sh)` (bilinear when downscaling is small, nearest otherwise),
    /// multiplied by `opacity` (0..=255). Respects `active_clip`.
    pub fn blit_rgba_scaled(
        &mut self,
        dx: i32,
        dy: i32,
        dw: i32,
        dh: i32,
        src_w: i32,
        src_h: i32,
        rgba: &[u8],
        src_rect: (i32, i32, i32, i32),
        opacity: u8,
    ) {
        if dw <= 0 || dh <= 0 || src_w <= 0 || src_h <= 0 || opacity == 0 {
            return;
        }
        if rgba.len() < (src_w as usize) * (src_h as usize) * 4 {
            return;
        }
        let (sx0, sy0, sw, sh) = src_rect;
        if sw <= 0 || sh <= 0 {
            return;
        }
        if dw == sw && dh == sh && sx0 == 0 && sy0 == 0 && sw == src_w && sh == src_h && opacity == 255 {
            self.blit_rgba(dx, dy, dw, dh, rgba);
            return;
        }
        let r = self.active_clip.intersect(Rect::new(dx, dy, dw, dh));
        if r.is_empty() {
            return;
        }
        // 16.16 fixed point steps.
        let step_x = ((sw as i64) << 16) / dw as i64;
        let step_y = ((sh as i64) << 16) / dh as i64;
        for py in r.y..r.bottom() {
            let fy = ((py - dy) as i64 * step_y + step_y / 2) >> 16;
            let sy = (sy0 as i64 + fy).clamp(0, src_h as i64 - 1) as usize;
            let dst_row = py as usize * self.width;
            let src_row = sy * src_w as usize;
            for px in r.x..r.right() {
                let fx = ((px - dx) as i64 * step_x + step_x / 2) >> 16;
                let sx = (sx0 as i64 + fx).clamp(0, src_w as i64 - 1) as usize;
                let off = (src_row + sx) * 4;
                let mut a = rgba[off + 3] as u32;
                if opacity != 255 {
                    a = a * opacity as u32 / 255;
                }
                if a == 0 {
                    continue;
                }
                let c = Color::rgb(rgba[off], rgba[off + 1], rgba[off + 2]);
                let idx = dst_row + px as usize;
                if a >= 255 {
                    self.pixels[idx] = c.to_pixel(self.format);
                } else {
                    self.pixels[idx] = blend_packed(self.pixels[idx], c, a as u8, self.format);
                }
            }
        }
    }

    /// Draws an RGBA image scaled to any size with bilinear filtering on premultiplied
    /// colour (no dark fringes), multiplied by `opacity`. Respects `active_clip`.
    pub fn blit_rgba_smooth(&mut self, dx: i32, dy: i32, dw: i32, dh: i32, src_w: i32, src_h: i32, rgba: &[u8], opacity: u8) {
        if dw <= 0 || dh <= 0 || src_w <= 1 || src_h <= 1 || opacity == 0 {
            return;
        }
        if rgba.len() < (src_w as usize) * (src_h as usize) * 4 {
            return;
        }
        let r = self.active_clip.intersect(Rect::new(dx, dy, dw, dh));
        if r.is_empty() {
            return;
        }
        let sw = src_w as usize;
        let px_at = |x: usize, y: usize| -> [u32; 4] {
            let o = (y * sw + x) * 4;
            let a = rgba[o + 3] as u32;
            [rgba[o] as u32 * a / 255, rgba[o + 1] as u32 * a / 255, rgba[o + 2] as u32 * a / 255, a]
        };
        // Source position of a destination pixel centre, in 1/256 px.
        let step_x = ((src_w as i64) << 8) * 256 / (dw as i64 * 256);
        let step_y = ((src_h as i64) << 8) * 256 / (dh as i64 * 256);
        for py in r.y..r.bottom() {
            let fy = (((py - dy) as i64 * 2 + 1) * step_y / 2 - 128).clamp(0, ((src_h - 1) as i64) << 8);
            let y0 = (fy >> 8) as usize;
            let y1 = (y0 + 1).min(src_h as usize - 1);
            let wy = (fy & 255) as u32;
            let row = py as usize * self.width;
            for px in r.x..r.right() {
                let fx = (((px - dx) as i64 * 2 + 1) * step_x / 2 - 128).clamp(0, ((src_w - 1) as i64) << 8);
                let x0 = (fx >> 8) as usize;
                let x1 = (x0 + 1).min(sw - 1);
                let wx = (fx & 255) as u32;
                let (a, b, c, d) = (px_at(x0, y0), px_at(x1, y0), px_at(x0, y1), px_at(x1, y1));
                let mut o = [0u32; 4];
                for k in 0..4 {
                    let top = a[k] * (256 - wx) + b[k] * wx;
                    let bot = c[k] * (256 - wx) + d[k] * wx;
                    o[k] = (top * (256 - wy) + bot * wy) >> 16;
                }
                let alpha = o[3] * opacity as u32 / 255;
                if alpha == 0 {
                    continue;
                }
                let idx = row + px as usize;
                let (br, bg, bb) = Color::from_pixel(self.pixels[idx], self.format);
                let op = opacity as u32;
                // Premultiplied "over": out = src*op + dst*(1-alpha).
                let inv = 255 - alpha;
                let rr = ((o[0] * op / 255) + br as u32 * inv / 255).min(255) as u8;
                let gg = ((o[1] * op / 255) + bg as u32 * inv / 255).min(255) as u8;
                let bbb = ((o[2] * op / 255) + bb as u32 * inv / 255).min(255) as u8;
                self.pixels[idx] = Color::rgb(rr, gg, bbb).to_pixel(self.format);
            }
        }
    }

    /// Alpha-blends a monochrome 8-bit alpha mask tinted with `color`, respecting `active_clip`.
    pub fn blit_alpha_mask(&mut self, x: i32, y: i32, w: i32, h: i32, mask: &[u8], color: Color) {
        if w <= 0 || h <= 0 || color.a == 0 || mask.len() < (w as usize) * (h as usize) {
            return;
        }
        let r = self.active_clip.intersect(Rect::new(x, y, w, h));
        if r.is_empty() {
            return;
        }
        for py in r.y..r.bottom() {
            let sy = (py - y) as usize;
            let dst_row = py as usize * self.width;
            let src_row = sy * (w as usize);
            for px in r.x..r.right() {
                let sx = (px - x) as usize;
                let ma = mask[src_row + sx];
                if ma == 0 {
                    continue;
                }
                let a = if color.a == 255 {
                    ma
                } else {
                    div_255(ma as u32 * color.a as u32)
                };
                if a == 0 {
                    continue;
                }
                let dst_idx = dst_row + px as usize;
                if a == 255 {
                    self.pixels[dst_idx] = color.to_pixel(self.format);
                } else {
                    self.pixels[dst_idx] = blend_packed(self.pixels[dst_idx], color, a, self.format);
                }
            }
        }
    }

    /// Fast downsampled frosted-glass blur over a screen-space rectangle.
    /// Ideal for macOS-style translucent Menu Bar, Dock, and Spotlight surfaces.
    pub fn blur_rect_fast(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let r = self.bounds().intersect(Rect::new(x, y, w, h));
        if r.w < 4 || r.h < 4 {
            return;
        }
        let x0 = r.x as usize;
        let y0 = r.y as usize;
        let bw = r.w as usize;
        let bh = r.h as usize;

        // Horizontal 5-tap pass into temporary strip buffer, then vertical 5-tap back
        let mut tmp = vec![0u32; bw * bh];
        for row in 0..bh {
            let sy = y0 + row;
            let src_row = sy * self.width;
            let dst_row = row * bw;
            for col in 0..bw {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                for dx in [-4i32, -2, 0, 2, 4] {
                    let sx = (x0 as i32 + col as i32 + dx).clamp(x0 as i32, (x0 + bw - 1) as i32) as usize;
                    let (pr, pg, pb) = Color::from_pixel(self.pixels[src_row + sx], self.format);
                    sr += pr as u32;
                    sg += pg as u32;
                    sb += pb as u32;
                }
                tmp[dst_row + col] =
                    Color::rgb((sr / 5) as u8, (sg / 5) as u8, (sb / 5) as u8).to_pixel(self.format);
            }
        }
        for row in 0..bh {
            let dst_row = (y0 + row) * self.width + x0;
            for col in 0..bw {
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                for dy in [-4i32, -2, 0, 2, 4] {
                    let sy = (row as i32 + dy).clamp(0, bh as i32 - 1) as usize;
                    let (pr, pg, pb) = Color::from_pixel(tmp[sy * bw + col], self.format);
                    sr += pr as u32;
                    sg += pg as u32;
                    sb += pb as u32;
                }
                self.pixels[dst_row + col] =
                    Color::rgb((sr / 5) as u8, (sg / 5) as u8, (sb / 5) as u8).to_pixel(self.format);
            }
        }
    }

    /// Two-stage 2x-downsampled multi-pass frosted-glass blur for macOS-grade translucent surfaces.
    pub fn blur_rect_glass(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let r = self.bounds().intersect(Rect::new(x, y, w, h));
        if r.w < 4 || r.h < 4 {
            return;
        }
        let x0 = r.x as usize;
        let y0 = r.y as usize;
        let bw = r.w as usize;
        let bh = r.h as usize;

        let dw = (bw / 2).max(1);
        let dh = (bh / 2).max(1);
        let mut small: Vec<(u8, u8, u8)> = vec![(0, 0, 0); dw * dh];

        // 2x2 box downsample
        for sy in 0..dh {
            let py0 = y0 + sy * 2;
            let py1 = (py0 + 1).min(y0 + bh - 1);
            let row0 = py0 * self.width;
            let row1 = py1 * self.width;
            for sx in 0..dw {
                let px0 = x0 + sx * 2;
                let px1 = (px0 + 1).min(x0 + bw - 1);
                let (r0, g0, b0) = Color::from_pixel(self.pixels[row0 + px0], self.format);
                let (r1, g1, b1) = Color::from_pixel(self.pixels[row0 + px1], self.format);
                let (r2, g2, b2) = Color::from_pixel(self.pixels[row1 + px0], self.format);
                let (r3, g3, b3) = Color::from_pixel(self.pixels[row1 + px1], self.format);
                small[sy * dw + sx] = (
                    ((r0 as u16 + r1 as u16 + r2 as u16 + r3 as u16) >> 2) as u8,
                    ((g0 as u16 + g1 as u16 + g2 as u16 + g3 as u16) >> 2) as u8,
                    ((b0 as u16 + b1 as u16 + b2 as u16 + b3 as u16) >> 2) as u8,
                );
            }
        }

        // Two separable 5-tap blur passes on the 2x-downsampled grid (~20px effective radius)
        let mut tmp: Vec<(u8, u8, u8)> = vec![(0, 0, 0); dw * dh];
        for _pass in 0..2 {
            for sy in 0..dh {
                let row = sy * dw;
                for sx in 0..dw {
                    let mut sr = 0u32;
                    let mut sg = 0u32;
                    let mut sb = 0u32;
                    for d in -2i32..=2 {
                        let cx = (sx as i32 + d).clamp(0, dw as i32 - 1) as usize;
                        let (pr, pg, pb) = small[row + cx];
                        sr += pr as u32;
                        sg += pg as u32;
                        sb += pb as u32;
                    }
                    tmp[row + sx] = ((sr / 5) as u8, (sg / 5) as u8, (sb / 5) as u8);
                }
            }
            for sy in 0..dh {
                let row = sy * dw;
                for sx in 0..dw {
                    let mut sr = 0u32;
                    let mut sg = 0u32;
                    let mut sb = 0u32;
                    for d in -2i32..=2 {
                        let cy = (sy as i32 + d).clamp(0, dh as i32 - 1) as usize;
                        let (pr, pg, pb) = tmp[cy * dw + sx];
                        sr += pr as u32;
                        sg += pg as u32;
                        sb += pb as u32;
                    }
                    small[row + sx] = ((sr / 5) as u8, (sg / 5) as u8, (sb / 5) as u8);
                }
            }
        }

        // Bilinear upsample back into destination rect
        let fmt = self.format;
        for row in 0..bh {
            let fy = ((row as u32) << 8) * (dh.saturating_sub(1).max(1) as u32) / (bh.saturating_sub(1).max(1) as u32);
            let sy0 = ((fy >> 8) as usize).min(dh - 1);
            let sy1 = (sy0 + 1).min(dh - 1);
            let wy = (fy & 0xFF) as u32;
            let inv_wy = 256 - wy;
            let dst_row = (y0 + row) * self.width + x0;
            for col in 0..bw {
                let fx = ((col as u32) << 8) * (dw.saturating_sub(1).max(1) as u32) / (bw.saturating_sub(1).max(1) as u32);
                let sx0 = ((fx >> 8) as usize).min(dw - 1);
                let sx1 = (sx0 + 1).min(dw - 1);
                let wx = (fx & 0xFF) as u32;
                let inv_wx = 256 - wx;

                let p00 = small[sy0 * dw + sx0];
                let p10 = small[sy0 * dw + sx1];
                let p01 = small[sy1 * dw + sx0];
                let p11 = small[sy1 * dw + sx1];

                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;

                let rr = ((p00.0 as u32 * w00 + p10.0 as u32 * w10 + p01.0 as u32 * w01 + p11.0 as u32 * w11) >> 16) as u8;
                let rg = ((p00.1 as u32 * w00 + p10.1 as u32 * w10 + p01.1 as u32 * w01 + p11.1 as u32 * w11) >> 16) as u8;
                let rb = ((p00.2 as u32 * w00 + p10.2 as u32 * w10 + p01.2 as u32 * w01 + p11.2 as u32 * w11) >> 16) as u8;

                self.pixels[dst_row + col] = Color::rgb(rr, rg, rb).to_pixel(fmt);
            }
        }
    }

    /// Copies pixels inside `r` into a tight row-major buffer `(w, h, pixels)`.
    pub fn copy_rect_pixels(&self, r: Rect) -> (i32, i32, Vec<u32>) {
        if r.w <= 0 || r.h <= 0 {
            return (0, 0, Vec::new());
        }
        let mut out = vec![0u32; (r.w as usize) * (r.h as usize)];
        for py in 0..r.h {
            let sy = r.y + py;
            if sy < 0 || sy >= self.height as i32 {
                continue;
            }
            let src_row = (sy as usize) * self.width;
            let dst_row = (py as usize) * (r.w as usize);
            for px in 0..r.w {
                let sx = r.x + px;
                if sx >= 0 && sx < self.width as i32 {
                    out[dst_row + px as usize] = self.pixels[src_row + sx as usize];
                }
            }
        }
        (r.w, r.h, out)
    }

    /// Copies a pre-rendered pixel buffer `(sw, sh, src)` to `(dx, dy)` clipped to `active_clip`.
    pub fn blit_pixels(&mut self, dx: i32, dy: i32, sw: i32, sh: i32, src: &[u32]) {
        if sw <= 0 || sh <= 0 || src.len() < (sw as usize) * (sh as usize) {
            return;
        }
        let dst_rect = Rect::new(dx, dy, sw, sh);
        let clip = self.active_clip.intersect(dst_rect);
        if clip.is_empty() {
            return;
        }
        let cols = (clip.right() - clip.x) as usize;
        let sx_off = (clip.x - dx) as usize;
        for py in clip.y..clip.bottom() {
            let sy = (py - dy) as usize;
            let src_start = sy * (sw as usize) + sx_off;
            let dst_start = (py as usize) * self.width + (clip.x as usize);
            self.pixels[dst_start..dst_start + cols]
                .copy_from_slice(&src[src_start..src_start + cols]);
        }
    }

    /// Alpha-blends a packed pixel buffer (with optional rounded-corner masking) scaled to `dst`.
    pub fn blit_pixels_scaled_alpha(
        &mut self,
        dst: Rect,
        src_w: i32,
        src_h: i32,
        src: &[u32],
        alpha: u8,
        corner_radius: i32,
    ) {
        if alpha == 0 || dst.w <= 0 || dst.h <= 0 || src_w <= 0 || src_h <= 0 {
            return;
        }
        if src.len() < (src_w as usize) * (src_h as usize) {
            return;
        }
        let clip = self.active_clip.intersect(dst);
        if clip.is_empty() {
            return;
        }
        let r = corner_radius.max(0);
        let r2 = r * r;
        for py in clip.y..clip.bottom() {
            let sy = (((py - dst.y) * src_h) / dst.h).clamp(0, src_h - 1);
            let dst_row = (py as usize) * self.width;
            let src_row = (sy as usize) * (src_w as usize);
            let corner_dy = if py - dst.y < r {
                r - (py - dst.y)
            } else if dst.bottom() - 1 - py < r {
                r - (dst.bottom() - 1 - py)
            } else {
                0
            };
            for px in clip.x..clip.right() {
                if r > 0 && corner_dy > 0 {
                    let corner_dx = if px - dst.x < r {
                        r - (px - dst.x)
                    } else if dst.right() - 1 - px < r {
                        r - (dst.right() - 1 - px)
                    } else {
                        0
                    };
                    if corner_dx > 0 && corner_dx * corner_dx + corner_dy * corner_dy > r2 {
                        continue;
                    }
                }
                let sx = (((px - dst.x) * src_w) / dst.w).clamp(0, src_w - 1);
                let spx = src[src_row + sx as usize];
                let d_idx = dst_row + px as usize;
                if alpha >= 255 {
                    self.pixels[d_idx] = spx;
                } else {
                    let (sr, sg, sb) = Color::from_pixel(spx, self.format);
                    self.pixels[d_idx] = blend_packed(self.pixels[d_idx], Color::rgb(sr, sg, sb), alpha, self.format);
                }
            }
        }
    }

    /// Blits a window buffer warped along a macOS-style Genie funnel curve toward `(dock_cx, dock_y)`.
    /// `t_256` goes from `0` (full window at `win_rect`) to `256` (fully collapsed into Dock icon).
    pub fn blit_pixels_genie(
        &mut self,
        win_rect: Rect,
        dock_cx: i32,
        dock_y: i32,
        src_w: i32,
        src_h: i32,
        src: &[u32],
        t_256: u32,
    ) {
        if src_w <= 0 || src_h <= 0 || win_rect.w <= 0 || win_rect.h <= 0 {
            return;
        }
        if src.len() < (src_w as usize) * (src_h as usize) {
            return;
        }
        let t = t_256.min(256);
        let inv_t = 256 - t;
        // Ease in-out cubic for vertical progress (0..256)
        let e_top = ((t * t * (768 - 2 * t)) >> 16).min(256);
        // Bottom edge reaches dock faster than top edge for authentic Genie funnel pull
        let e_bot = (256 - ((inv_t * inv_t) >> 8)).min(256);

        let top_y = win_rect.y + (((dock_y - 12 - win_rect.y) * e_top as i32) >> 8);
        let bot_y = win_rect.bottom() + (((dock_y - win_rect.bottom()) * e_bot as i32) >> 8);
        let out_h = (bot_y - top_y).max(1);

        let dock_half_w = 18i32;
        let win_l = win_rect.x;
        let win_r = win_rect.right();
        let tgt_l = dock_cx - dock_half_w;
        let tgt_r = dock_cx + dock_half_w;

        let alpha = if t > 210 {
            (((256 - t) * 255) / 46).min(255) as u8
        } else {
            255u8
        };
        if alpha == 0 {
            return;
        }

        let clip = self.active_clip;
        let y_start = top_y.max(clip.y);
        let y_end = bot_y.min(clip.bottom());
        for py in y_start..y_end {
            let u = (((py - top_y) as u32) << 8) / (out_h as u32);
            // Pinch progresses along S-curve down scanline: pinch = lerp(0, S(u), e_top/t blend)
            let s_u = (u * u * (768 - 2 * u)) >> 16; // 0..256
            let funnel = ((s_u * t) >> 8).min(256);
            let lx = win_l + (((tgt_l - win_l) * funnel as i32) >> 8);
            let rx = win_r + (((tgt_r - win_r) * funnel as i32) >> 8);
            let row_w = (rx - lx).max(1);

            let sy = ((u as i32 * src_h) >> 8).clamp(0, src_h - 1);
            let src_row = (sy as usize) * (src_w as usize);
            let dst_row = (py as usize) * self.width;
            let x_start = lx.max(clip.x);
            let x_end = rx.min(clip.right());
            for px in x_start..x_end {
                let sx = (((px - lx) * src_w) / row_w).clamp(0, src_w - 1);
                let spx = src[src_row + sx as usize];
                let d_idx = dst_row + px as usize;
                if alpha >= 255 {
                    self.pixels[d_idx] = spx;
                } else {
                    let (sr, sg, sb) = Color::from_pixel(spx, self.format);
                    self.pixels[d_idx] = blend_packed(self.pixels[d_idx], Color::rgb(sr, sg, sb), alpha, self.format);
                }
            }
        }
    }

    /// Copies the backbuffer to the linear GOP framebuffer respecting scanline stride.
    ///
    /// # Safety
    /// `fb_ptr` must point to a valid mapped linear framebuffer of at least `height * fb_stride` u32 pixels.
    pub unsafe fn present_to_framebuffer(&self, fb_ptr: *mut u32, fb_stride: usize) {
        if fb_ptr.is_null() {
            return;
        }
        if fb_stride == self.width {
            core::ptr::copy_nonoverlapping(self.pixels.as_ptr(), fb_ptr, self.width * self.height);
        } else {
            for row in 0..self.height {
                let src = self.pixels.as_ptr().add(row * self.width);
                let dst = fb_ptr.add(row * fb_stride);
                core::ptr::copy_nonoverlapping(src, dst, self.width);
            }
        }
    }
}
