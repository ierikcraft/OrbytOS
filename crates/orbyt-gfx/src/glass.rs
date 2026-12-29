//! Liquid Glass: a translucent material that bends, blurs and lights what is behind it.
//!
//! For every pixel of a rounded rectangle:
//! * the background is sampled from a blurred, half-resolution copy of the screen;
//! * near the edge (the "bezel") the sample is pulled inwards along the edge normal, like
//!   light through the rim of a thick lens, with a hint of colour fringing;
//! * colours get a vibrancy boost (more saturation) and a light/dark tint;
//! * a specular rim lights the edges that face the light (top-left) and, more faintly,
//!   the opposite ones, plus a soft inner glow;
//! * edges are anti-aliased against whatever was there before.
//!
//! All integer maths (no floating point in the kernel), distances in 1/16 px.

use alloc::vec;
use alloc::vec::Vec;

use crate::shapes::isqrt_u64;
use crate::{Canvas, Color, Rect};

#[derive(Clone, Copy)]
pub struct Glass {
    pub radius: i32,
    /// Colour laid over the blurred background (its alpha is the strength).
    pub tint: Color,
    /// Bezel width in px: the band along the edge that refracts.
    pub bezel: i32,
    /// Maximum refraction displacement in px at the very edge.
    pub refract: i32,
    /// Saturation multiplier, 256 = unchanged.
    pub saturation: u16,
    /// Specular rim strength (0..255).
    pub rim: u8,
    /// Extra brightness added to the background (0..255), lifts dark wallpapers in light mode.
    pub lift: u8,
    /// Blur the background (off = clear glass, only refraction).
    pub blur: bool,
}

impl Glass {
    /// Light-mode glass (Dock, menus, popovers).
    pub const fn light(radius: i32) -> Self {
        Glass {
            radius,
            tint: Color::rgba(255, 255, 255, 70),
            bezel: 16,
            refract: 10,
            saturation: 360,
            rim: 230,
            lift: 10,
            blur: true,
        }
    }

    /// Dark-mode glass.
    pub const fn dark(radius: i32) -> Self {
        Glass {
            radius,
            tint: Color::rgba(18, 20, 28, 120),
            bezel: 16,
            refract: 10,
            saturation: 330,
            rim: 150,
            lift: 0,
            blur: true,
        }
    }

    /// Clear glass (like the Tahoe "clear" look): almost no tint, strong lensing.
    pub const fn clear(radius: i32) -> Self {
        Glass {
            radius,
            tint: Color::rgba(255, 255, 255, 18),
            bezel: 18,
            refract: 14,
            saturation: 300,
            rim: 240,
            lift: 4,
            blur: false,
        }
    }

    /// Frosted glass for menus, popovers and panels with text: more tint, so it stays legible.
    pub const fn menu(dark: bool, radius: i32) -> Self {
        Glass {
            radius,
            tint: if dark { Color::rgba(28, 30, 38, 175) } else { Color::rgba(250, 251, 253, 165) },
            bezel: 12,
            refract: 7,
            saturation: 380,
            rim: if dark { 120 } else { 220 },
            lift: if dark { 0 } else { 8 },
            blur: true,
        }
    }

    /// The Dock / floating bars: light glass in light mode, smoky glass in dark mode.
    pub const fn bar(dark: bool, radius: i32) -> Self {
        if dark {
            Self::dark(radius)
        } else {
            Self::light(radius)
        }
    }

    pub const fn with_tint(mut self, c: Color) -> Self {
        self.tint = c;
        self
    }

    pub const fn with_radius(mut self, r: i32) -> Self {
        self.radius = r;
        self
    }
}

/// Global switch (Accesibilidad → Reducir transparencia / máquinas lentas).
static mut GLASS_ENABLED: bool = true;

pub fn set_enabled(on: bool) {
    unsafe { GLASS_ENABLED = on };
}

pub fn enabled() -> bool {
    unsafe { GLASS_ENABLED }
}

/// Half-resolution blurred copy of a screen region, sampled with bilinear filtering.
struct Backdrop {
    /// Top-left of the region in screen px.
    ox: i32,
    oy: i32,
    w: usize,
    h: usize,
    px: Vec<[u16; 3]>,
}

impl Backdrop {
    fn capture(canvas: &Canvas, region: Rect, blur: bool) -> Option<Self> {
        let r = canvas.bounds().intersect(region);
        if r.w < 4 || r.h < 4 {
            return None;
        }
        let w = (r.w as usize + 1) / 2;
        let h = (r.h as usize + 1) / 2;
        let fmt = canvas.format;
        let mut px = vec![[0u16; 3]; w * h];
        let maxx = (r.x + r.w - 1) as usize;
        let maxy = (r.y + r.h - 1) as usize;
        for sy in 0..h {
            let y0 = r.y as usize + sy * 2;
            let y1 = (y0 + 1).min(maxy);
            for sx in 0..w {
                let x0 = r.x as usize + sx * 2;
                let x1 = (x0 + 1).min(maxx);
                let mut acc = [0u16; 3];
                for &(xx, yy) in &[(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                    let (cr, cg, cb) = Color::from_pixel(canvas.pixels[yy * canvas.width + xx], fmt);
                    acc[0] += cr as u16;
                    acc[1] += cg as u16;
                    acc[2] += cb as u16;
                }
                // Keep 2 extra bits of precision (0..1020).
                px[sy * w + sx] = acc;
            }
        }
        let mut b = Backdrop { ox: r.x, oy: r.y, w, h, px };
        if blur {
            // Three box passes ≈ gaussian, radius 3 on the half grid (≈ 12 px on screen).
            for _ in 0..3 {
                b.box_pass(3);
            }
        }
        Some(b)
    }

    /// Separable running-sum box blur of radius `rad`.
    fn box_pass(&mut self, rad: usize) {
        let (w, h) = (self.w, self.h);
        let n = (2 * rad + 1) as u32;
        let mut line: Vec<[u16; 3]> = vec![[0; 3]; w.max(h)];
        // Horizontal.
        for y in 0..h {
            let row = y * w;
            let mut s = [0u32; 3];
            for i in 0..=(2 * rad) {
                let x = i.saturating_sub(rad).min(w - 1);
                let p = self.px[row + x];
                for c in 0..3 {
                    s[c] += p[c] as u32;
                }
            }
            // The first window was centred at 0 with clamped left samples.
            for x in 0..w {
                for c in 0..3 {
                    line[x][c] = (s[c] / n) as u16;
                }
                let out_x = x.saturating_sub(rad);
                let in_x = (x + rad + 1).min(w - 1);
                let po = self.px[row + out_x];
                let pi = self.px[row + in_x];
                for c in 0..3 {
                    s[c] = s[c] + pi[c] as u32 - po[c] as u32;
                }
            }
            self.px[row..row + w].copy_from_slice(&line[..w]);
        }
        // Vertical.
        for x in 0..w {
            let mut s = [0u32; 3];
            for i in 0..=(2 * rad) {
                let y = i.saturating_sub(rad).min(h - 1);
                let p = self.px[y * w + x];
                for c in 0..3 {
                    s[c] += p[c] as u32;
                }
            }
            for y in 0..h {
                for c in 0..3 {
                    line[y][c] = (s[c] / n) as u16;
                }
                let out_y = y.saturating_sub(rad);
                let in_y = (y + rad + 1).min(h - 1);
                let po = self.px[out_y * w + x];
                let pi = self.px[in_y * w + x];
                for c in 0..3 {
                    s[c] = s[c] + pi[c] as u32 - po[c] as u32;
                }
            }
            for y in 0..h {
                self.px[y * w + x] = line[y];
            }
        }
    }

    /// Bilinear sample at screen position (x16, y16) in 1/16 px. Returns 0..255 RGB.
    #[inline]
    fn sample(&self, x16: i32, y16: i32) -> [u32; 3] {
        // Half-res grid: grid coordinate = (screen - origin) / 2, still in 1/16 units.
        let gx = ((x16 - self.ox * 16) / 2 - 8).clamp(0, (self.w as i32 - 1) * 16);
        let gy = ((y16 - self.oy * 16) / 2 - 8).clamp(0, (self.h as i32 - 1) * 16);
        let x0 = (gx >> 4) as usize;
        let y0 = (gy >> 4) as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = (gx & 15) as u32;
        let fy = (gy & 15) as u32;
        let p00 = self.px[y0 * self.w + x0];
        let p10 = self.px[y0 * self.w + x1];
        let p01 = self.px[y1 * self.w + x0];
        let p11 = self.px[y1 * self.w + x1];
        let mut out = [0u32; 3];
        for c in 0..3 {
            let top = p00[c] as u32 * (16 - fx) + p10[c] as u32 * fx;
            let bot = p01[c] as u32 * (16 - fx) + p11[c] as u32 * fx;
            // /256 for the weights, /4 for the 2x2 sum.
            out[c] = ((top * (16 - fy) + bot * fy) >> 10).min(255);
        }
        out
    }
}

/// Signed distance (1/16 px, positive inside) from a pixel centre to the edge of the rounded
/// rect, and the outward edge normal scaled to 256.
#[inline]
fn rrect_sdf(px16: i32, py16: i32, cx16: i32, cy16: i32, hw16: i32, hh16: i32, r16: i32) -> (i32, i32, i32) {
    let dx = px16 - cx16;
    let dy = py16 - cy16;
    let qx = dx.abs() - (hw16 - r16);
    let qy = dy.abs() - (hh16 - r16);
    let sx = if dx < 0 { -1 } else { 1 };
    let sy = if dy < 0 { -1 } else { 1 };
    if qx > 0 && qy > 0 {
        let len = isqrt_u64((qx as i64 * qx as i64 + qy as i64 * qy as i64) as u64) as i32;
        let len = len.max(1);
        (r16 - len, sx * qx * 256 / len, sy * qy * 256 / len)
    } else if qx >= qy {
        (r16 - qx, sx * 256, 0)
    } else {
        (r16 - qy, 0, sy * 256)
    }
}

/// Draws a Liquid Glass surface over `r`. Call it after everything that should show
/// through, and before the surface's own content (icons, text).
pub fn liquid_glass(canvas: &mut Canvas, r: Rect, g: &Glass) {
    if r.w < 4 || r.h < 4 {
        return;
    }
    let rad = g.radius.min(r.w / 2).min(r.h / 2).max(0);
    let clip = canvas.clip().intersect(r);
    if clip.is_empty() {
        return;
    }
    let fmt = canvas.format;

    if !enabled() {
        // Reduced transparency: a solid, lightly shaded surface.
        let solid = Color::rgb(g.tint.r, g.tint.g, g.tint.b);
        let base = if g.tint.r as u32 + g.tint.g as u32 + g.tint.b as u32 > 384 {
            Color::rgb(236, 238, 243)
        } else {
            Color::rgb(36, 38, 46)
        };
        crate::shapes::fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, rad, base.lerp(solid, 60));
        crate::shapes::stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, rad, Color::rgba(255, 255, 255, 60));
        return;
    }

    let margin = g.refract + 14;
    let region = Rect::new(r.x - margin, r.y - margin, r.w + 2 * margin, r.h + 2 * margin);
    let Some(bd) = Backdrop::capture(canvas, region, g.blur) else {
        return;
    };

    let cx16 = r.x * 16 + r.w * 8;
    let cy16 = r.y * 16 + r.h * 8;
    let hw16 = r.w * 8;
    let hh16 = r.h * 8;
    let r16 = rad * 16;
    let bezel16 = (g.bezel.max(1) * 16).min(hw16.min(hh16));
    let refract16 = g.refract * 16;
    let tint_a = g.tint.a as u32;
    let tint = [g.tint.r as u32, g.tint.g as u32, g.tint.b as u32];
    let sat = g.saturation as i32;
    let rim = g.rim as i32;
    let lift = g.lift as u32;
    // Light from the top-left: L = (-0.6, -0.8) * 256.
    let (lx, ly) = (-154i32, -205i32);

    let width = canvas.width;
    let pix = crate::SharedPixels(canvas.pixels.as_mut_ptr());
    let bd = &bd;
    crate::par_rows(clip.y, clip.bottom(), 24, &|ya, yb| {
    let pix = pix;
    for py in ya..yb {
        let row = py as usize * width;
        let py16 = py * 16 + 8;
        for px in clip.x..clip.right() {
            let px16 = px * 16 + 8;
            let (d16, nx, ny) = rrect_sdf(px16, py16, cx16, cy16, hw16, hh16, r16);
            // Coverage for anti-aliasing: d in [-8, +8] (1/16 px) maps to 0..255.
            let cov = ((d16 + 8) * 255 / 16).clamp(0, 255) as u32;
            if cov == 0 {
                continue;
            }

            // Refraction in the bezel: displacement grows towards the edge (t² curve).
            let (mut sx16, mut sy16) = (px16, py16);
            let mut t256 = 0i32;
            if d16 < bezel16 {
                t256 = 256 - (d16.max(0) * 256 / bezel16);
                let disp = refract16 * t256 / 256 * t256 / 256;
                sx16 -= nx * disp / 256;
                sy16 -= ny * disp / 256;
            }
            let mut c = bd.sample(sx16, sy16);
            if t256 > 96 && g.refract > 0 {
                // Chromatic fringe: red bends a little more, blue a little less.
                let extra = (refract16 * t256 / 256) / 10;
                let cr = bd.sample(sx16 - nx * extra / 256, sy16 - ny * extra / 256);
                let cb = bd.sample(sx16 + nx * extra / 256, sy16 + ny * extra / 256);
                c[0] = cr[0];
                c[2] = cb[2];
            }

            // Vibrancy (saturation around the luma).
            let luma = ((c[0] * 54 + c[1] * 183 + c[2] * 19) >> 8) as i32;
            let mut o = [0u32; 3];
            for k in 0..3 {
                let v = luma + (c[k] as i32 - luma) * sat / 256;
                o[k] = (v.clamp(0, 255) as u32 + lift).min(255);
            }
            // Tint.
            for k in 0..3 {
                o[k] = (o[k] * (255 - tint_a) + tint[k] * tint_a) / 255;
            }

            // Specular: thin bright rim facing the light, softer on the far side,
            // plus an inner glow that fades into the bezel.
            let facing = -(nx * lx + ny * ly) / 256; // +256 = facing the light
            let along = facing.abs();
            let mut spec = 0i32;
            if d16 < 28 {
                // ~1.75 px rim, strongest at the very edge.
                let edge = 256 - (d16.max(0) * 256 / 28);
                let dir = if facing > 0 { along } else { along * 3 / 5 };
                spec = rim * (90 + dir * 166 / 256) / 256 * edge / 256;
            }
            if t256 > 0 && facing > 0 {
                let glow = rim / 5 * facing / 256 * t256 / 256 * t256 / 256;
                spec = spec.max(0) + glow;
            }
            if spec > 0 {
                let s = spec.min(255) as u32;
                for k in 0..3 {
                    o[k] = (o[k] * (255 - s) + 255 * s) / 255;
                }
            }
            // A faint darker line just inside the shadow side gives the glass thickness.
            if d16 >= 16 && d16 < 40 && facing < -60 {
                for k in 0..3 {
                    o[k] = o[k] * 236 / 255;
                }
            }

            let idx = row + px as usize;
            let out = Color::rgb(o[0] as u8, o[1] as u8, o[2] as u8);
            // Each band writes only its own rows.
            unsafe {
                let p = pix.0.add(idx);
                *p = if cov >= 255 { out.to_pixel(fmt) } else { crate::blend_packed(*p, out, cov as u8, fmt) };
            }
        }
    }
    });
}

/// Truly soft shadow: alpha follows a smooth curve of the signed distance to the
/// (offset) rounded rect, so there is no hard band anywhere. Pixels covered by the casting
/// surface itself are skipped (translucent glass must not darken itself).
pub fn soft_shadow(canvas: &mut Canvas, r: Rect, radius: i32, dy: i32, blur: i32, max_alpha: u8) {
    if r.w <= 0 || r.h <= 0 || blur <= 0 || max_alpha == 0 {
        return;
    }
    let sr = Rect::new(r.x, r.y + dy, r.w, r.h);
    let outer = Rect::new(sr.x - blur, sr.y - blur, sr.w + 2 * blur, sr.h + 2 * blur);
    let clip = canvas.clip().intersect(outer);
    if clip.is_empty() {
        return;
    }
    let rad = radius.min(r.w / 2).min(r.h / 2).max(0);
    let (cx16, cy16, hw16, hh16, r16) = (sr.x * 16 + sr.w * 8, sr.y * 16 + sr.h * 8, sr.w * 8, sr.h * 8, rad * 16);
    let (ox16, oy16, ow16, oh16) = (r.x * 16 + r.w * 8, r.y * 16 + r.h * 8, r.w * 8, r.h * 8);
    let b16 = blur * 16;
    let width = canvas.width;
    let fmt = canvas.format;
    let pix = crate::SharedPixels(canvas.pixels.as_mut_ptr());
    let black = Color::BLACK;
    crate::par_rows(clip.y, clip.bottom(), 32, &|ya, yb| {
    let pix = pix;
    for py in ya..yb {
        let py16 = py * 16 + 8;
        // Rows across the caster's straight sides: its whole inner span is skipped.
        let (skip_a, skip_b) = if py >= r.y + rad && py < r.y + r.h - rad { (r.x, r.x + r.w) } else { (0, 0) };
        let mut px = clip.x;
        while px < clip.right() {
            if px >= skip_a && px < skip_b {
                px = skip_b;
                continue;
            }
            let cur = px;
            px += 1;
            let px = cur;
            let px16 = px * 16 + 8;
            // Inside the caster: skip.
            if rrect_sdf(px16, py16, ox16, oy16, ow16, oh16, r16).0 > 0 {
                continue;
            }
            let d = rrect_sdf(px16, py16, cx16, cy16, hw16, hh16, r16).0; // >0 inside
            // t: 1 deep inside (d >= blur/2), 0 at d = -blur.
            let t = ((d + b16) * 256 / (b16 + b16 / 2)).clamp(0, 256) as u32;
            if t == 0 {
                continue;
            }
            // Smoothstep for a gaussian-ish falloff.
            let s = t * t * (768 - 2 * t) / 65536; // 0..256
            let a = (max_alpha as u32 * s / 256) as u8;
            if a > 0 {
                unsafe {
                    let p = pix.0.add(py as usize * width + px as usize);
                    *p = crate::blend_packed(*p, black, a, fmt);
                }
            }
        }
    }
    });
}

/// Big, very soft window shadow (Tahoe windows float: wide penumbra, no hard contact line).
pub fn window_shadow(canvas: &mut Canvas, r: Rect, radius: i32, focused: bool) {
    if focused {
        soft_shadow(canvas, r, radius, 16, 44, 70);
        soft_shadow(canvas, r, radius, 1, 6, 40);
    } else {
        soft_shadow(canvas, r, radius, 8, 26, 42);
        soft_shadow(canvas, r, radius, 1, 4, 26);
    }
}

/// Soft, wide, low-contrast shadow used under floating glass (Dock, popovers).
pub fn glass_shadow(canvas: &mut Canvas, r: Rect, radius: i32, strength: u8) {
    soft_shadow(canvas, r, radius, 8, 26, strength / 2);
    soft_shadow(canvas, r, radius, 1, 4, strength / 4);
}

/// Renders something drawn with the opaque canvas API into an RGBA image with real alpha:
/// it is drawn once over black and once over white, and alpha is recovered from the
/// difference. Used to cache icons so they can be scaled smoothly (Dock magnification).
pub fn render_to_rgba(w: i32, h: i32, draw: impl Fn(&mut Canvas)) -> Vec<u8> {
    let fmt = crate::PixelFormat::Bgrx;
    let mut black = Canvas::new(w as usize, h as usize, fmt);
    black.clear(Color::BLACK);
    draw(&mut black);
    let mut white = Canvas::new(w as usize, h as usize, fmt);
    white.clear(Color::WHITE);
    draw(&mut white);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for i in 0..(w * h) as usize {
        let (br, bg, bb) = Color::from_pixel(black.pixels[i], fmt);
        let (wr, wg, wb) = Color::from_pixel(white.pixels[i], fmt);
        let diff = ((wr as i32 - br as i32) + (wg as i32 - bg as i32) + (wb as i32 - bb as i32)) / 3;
        let a = (255 - diff).clamp(0, 255) as u32;
        let o = i * 4;
        if a > 0 {
            // Colour over black = c * a  →  c = black / a.
            out[o] = (br as u32 * 255 / a).min(255) as u8;
            out[o + 1] = (bg as u32 * 255 / a).min(255) as u8;
            out[o + 2] = (bb as u32 * 255 / a).min(255) as u8;
        }
        out[o + 3] = a as u8;
    }
    out
}
