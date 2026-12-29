use alloc::vec;
use alloc::vec::Vec;

use crate::shapes::isqrt_u64;
use crate::{Color, PixelFormat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperKind {
    ObsidianOrbit,
    SequoiaDawn,
    SilverMist,
    DeepSpace,
    /// Layered waves of light, blue to warm (light mode default).
    Tide,
    /// The same waves at night (dark mode default).
    TideNight,
}

impl WallpaperKind {
    pub const ALL: [WallpaperKind; 6] = [
        WallpaperKind::ObsidianOrbit,
        WallpaperKind::SequoiaDawn,
        WallpaperKind::SilverMist,
        WallpaperKind::DeepSpace,
        WallpaperKind::Tide,
        WallpaperKind::TideNight,
    ];

    pub fn name(self) -> &'static str {
        match self {
            WallpaperKind::ObsidianOrbit => "Órbita Obsidiana",
            WallpaperKind::SequoiaDawn => "Crepúsculo Ártico",
            WallpaperKind::SilverMist => "Bruma Plateada",
            WallpaperKind::DeepSpace => "Espacio Profundo",
            WallpaperKind::Tide => "Marea",
            WallpaperKind::TideNight => "Marea Nocturna",
        }
    }
}

#[inline(always)]
fn hash_noise(x: usize, y: usize) -> i32 {
    let mut n = (x as u32).wrapping_mul(374761393) ^ (y as u32).wrapping_mul(668265263);
    n = (n ^ (n >> 13)).wrapping_mul(1274126177);
    ((n ^ (n >> 16)) & 3) as i32 - 1 // -1..=+2 subtle dither
}

#[inline(always)]
fn smooth_falloff(dist_sq: u64, radius_sq: u64) -> u32 {
    if dist_sq >= radius_sq || radius_sq == 0 {
        return 0;
    }
    let rem = ((radius_sq - dist_sq) * 255) / radius_sq;
    ((rem * rem) / 255) as u32
}

#[inline(always)]
fn add_glow(r: &mut i32, g: &mut i32, b: &mut i32, glow: Color, strength: u32) {
    if strength == 0 {
        return;
    }
    *r += (glow.r as i32 * strength as i32) >> 8;
    *g += (glow.g as i32 * strength as i32) >> 8;
    *b += (glow.b as i32 * strength as i32) >> 8;
}

/// Renders a high-craft procedural wallpaper buffer in the target `PixelFormat`.
pub fn render_wallpaper(
    width: usize,
    height: usize,
    kind: WallpaperKind,
    format: PixelFormat,
) -> Vec<u32> {
    if matches!(kind, WallpaperKind::Tide | WallpaperKind::TideNight) {
        return render_tide(width, height, kind == WallpaperKind::TideNight, format);
    }
    let mut buf = vec![0u32; width * height];
    if width == 0 || height == 0 {
        return buf;
    }

    let w_i = width as i64;
    let h_i = height as i64;
    let max_dim = width.max(height) as i64;

    // Glow & orbital arc geometry scaled to resolution
    let g1_x = (w_i * 72) / 100;
    let g1_y = (h_i * 28) / 100;
    let g1_r2 = ((max_dim * 55) / 100).pow(2) as u64;

    let g2_x = (w_i * 25) / 100;
    let g2_y = (h_i * 78) / 100;
    let g2_r2 = ((max_dim * 52) / 100).pow(2) as u64;

    // Subtle geometric orbital ring centered slightly right-of-center
    let orb_cx = (w_i * 58) / 100;
    let orb_cy = (h_i * 52) / 100;
    let orb_r1 = (max_dim * 34) / 100;
    let orb_r2 = (max_dim * 48) / 100;

    for y in 0..height {
        let ty = ((y * 255) / height.max(1)) as u8;
        let row_off = y * width;
        let dy1 = y as i64 - g1_y;
        let dy2 = y as i64 - g2_y;
        let dyo = y as i64 - orb_cy;

        for x in 0..width {
            let tx = ((x * 255) / width.max(1)) as u8;
            let dx1 = x as i64 - g1_x;
            let dx2 = x as i64 - g2_x;
            let dxo = x as i64 - orb_cx;

            let d1_sq = (dx1 * dx1 + dy1 * dy1) as u64;
            let d2_sq = (dx2 * dx2 + dy2 * dy2) as u64;
            let s1 = smooth_falloff(d1_sq, g1_r2);
            let s2 = smooth_falloff(d2_sq, g2_r2);

            let (mut r, mut g, mut b) = match kind {
                WallpaperKind::ObsidianOrbit => {
                    let top = Color::rgb(9, 13, 24);
                    let bot = Color::rgb(17, 25, 44);
                    let base = top.lerp(bot, ((ty as u16 * 3 + tx as u16) / 4) as u8);
                    let mut r = base.r as i32;
                    let mut g = base.g as i32;
                    let mut b = base.b as i32;
                    add_glow(&mut r, &mut g, &mut b, Color::rgb(34, 88, 178), (s1 * 55) / 100);
                    add_glow(&mut r, &mut g, &mut b, Color::rgb(78, 52, 150), (s2 * 45) / 100);
                    (r, g, b)
                }
                WallpaperKind::SequoiaDawn => {
                    let top = Color::rgb(16, 17, 36);
                    let bot = Color::rgb(46, 30, 56);
                    let base = top.lerp(bot, ty);
                    let mut r = base.r as i32;
                    let mut g = base.g as i32;
                    let mut b = base.b as i32;
                    add_glow(&mut r, &mut g, &mut b, Color::rgb(175, 86, 104), (s1 * 48) / 100);
                    add_glow(&mut r, &mut g, &mut b, Color::rgb(52, 92, 165), (s2 * 42) / 100);
                    (r, g, b)
                }
                WallpaperKind::SilverMist => {
                    let top = Color::rgb(234, 240, 248);
                    let bot = Color::rgb(203, 214, 232);
                    let base = top.lerp(bot, ((ty as u16 * 3 + tx as u16) / 4) as u8);
                    let mut r = base.r as i32;
                    let mut g = base.g as i32;
                    let mut b = base.b as i32;
                    // Soft sunlit sky tint
                    let tint1 = ((s1 * 32) / 100) as i32;
                    r += (tint1 * 18) >> 8;
                    g += (tint1 * 24) >> 8;
                    b += (tint1 * 30) >> 8;
                    let tint2 = ((s2 * 24) / 100) as i32;
                    r -= (tint2 * 14) >> 8;
                    g -= (tint2 * 6) >> 8;
                    (r, g, b)
                }
                WallpaperKind::DeepSpace | WallpaperKind::Tide | WallpaperKind::TideNight => {
                    let top = Color::rgb(10, 11, 16);
                    let bot = Color::rgb(20, 23, 31);
                    let base = top.lerp(bot, ty);
                    let mut r = base.r as i32;
                    let mut g = base.g as i32;
                    let mut b = base.b as i32;
                    add_glow(&mut r, &mut g, &mut b, Color::rgb(46, 64, 98), (s1 * 38) / 100);
                    add_glow(&mut r, &mut g, &mut b, Color::rgb(28, 48, 72), (s2 * 28) / 100);
                    (r, g, b)
                }
            };

            // Subtle luminous orbital rings (minimalist architectural curves)
            let dist_o = isqrt_u64((dxo * dxo + dyo * dyo) as u64) as i64;
            let ring_dist1 = (dist_o - orb_r1).abs();
            let ring_dist2 = (dist_o - orb_r2).abs();
            let halo = (3 - ring_dist1.min(3)) * 5 + (2 - ring_dist2.min(2)) * 3;
            if halo > 0 {
                match kind {
                    WallpaperKind::SilverMist => {
                        r += halo as i32;
                        g += halo as i32;
                        b += (halo + 2) as i32;
                    }
                    _ => {
                        r += (halo / 2) as i32;
                        g += (halo * 2 / 3) as i32;
                        b += halo as i32;
                    }
                }
            }

            let dither = hash_noise(x, y);
            let cr = (r + dither).clamp(0, 255) as u8;
            let cg = (g + dither).clamp(0, 255) as u8;
            let cb = (b + dither).clamp(0, 255) as u8;
            buf[row_off + x] = Color::rgb(cr, cg, cb).to_pixel(format);
        }
    }

    buf
}

/// Fills the screen with a photo ("cover": scaled to fill, centred, cropped), bilinear.
pub fn render_image_wallpaper(width: usize, height: usize, rgba: &[u8], iw: u32, ih: u32, format: PixelFormat) -> Vec<u32> {
    let mut buf = vec![0u32; width * height];
    if width == 0 || height == 0 || iw == 0 || ih == 0 || rgba.len() < (iw as usize) * (ih as usize) * 4 {
        return buf;
    }
    let (iw_i, ih_i) = (iw as i64, ih as i64);
    let (w_i, h_i) = (width as i64, height as i64);
    // scale (16.16) = max(w/iw, h/ih)
    let scale = ((w_i << 16) / iw_i).max((h_i << 16) / ih_i).max(1);
    let step = (1i64 << 32) / scale; // source px per screen px, 16.16
    let off_x = ((iw_i << 16) - w_i * step) / 2;
    let off_y = ((ih_i << 16) - h_i * step) / 2;
    for y in 0..height {
        let sy = (off_y + y as i64 * step + step / 2 - 32768).max(0);
        let y0 = (sy >> 16).min(ih_i - 1);
        let y1 = (y0 + 1).min(ih_i - 1);
        let wy = (sy >> 8) & 255;
        for x in 0..width {
            let sx = (off_x + x as i64 * step + step / 2 - 32768).max(0);
            let x0 = (sx >> 16).min(iw_i - 1);
            let x1 = (x0 + 1).min(iw_i - 1);
            let wx = (sx >> 8) & 255;
            let mut c = [0u8; 3];
            for (ch, out) in c.iter_mut().enumerate() {
                let p = |xx: i64, yy: i64| rgba[((yy * iw_i + xx) * 4) as usize + ch] as i64;
                let top = p(x0, y0) * (256 - wx) + p(x1, y0) * wx;
                let bot = p(x0, y1) * (256 - wx) + p(x1, y1) * wx;
                *out = ((top * (256 - wy) + bot * wy) >> 16) as u8;
            }
            buf[y * width + x] = Color::rgb(c[0], c[1], c[2]).to_pixel(format);
        }
    }
    buf
}

// ─────────────────────────────── Marea (layered light waves) ───────────────────────────────

/// sin(x) for any x (range reduction + 7th-order polynomial; plenty for gradients).
fn fsin(x: f32) -> f32 {
    const TAU: f32 = 6.283_185_5;
    const PI: f32 = 3.141_592_7;
    let mut x = x - TAU * ((x / TAU) as i32 as f32);
    if x > PI {
        x -= TAU;
    } else if x < -PI {
        x += TAU;
    }
    // Fold into [-pi/2, pi/2].
    if x > PI / 2.0 {
        x = PI - x;
    } else if x < -PI / 2.0 {
        x = -PI - x;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)))
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Smooth layered waves: each layer is a gradient sheet whose top edge is a sum of sines,
/// lit along its crest and shaded just below the layer above it.
fn render_tide(width: usize, height: usize, night: bool, format: PixelFormat) -> Vec<u32> {
    let mut buf = vec![0u32; width * height];
    if width == 0 || height == 0 {
        return buf;
    }
    let w = width as f32;
    let h = height as f32;
    // (base height 0..1, amplitude, freq, phase, second freq, second amp, top colour, bottom colour)
    let day = [
        Layer { base: 0.30, amp: 0.07, f1: 1.3, p1: 0.4, f2: 3.1, a2: 0.025, top: [96.0, 150.0, 245.0], bot: [52.0, 92.0, 214.0] },
        Layer { base: 0.44, amp: 0.08, f1: 1.1, p1: 2.1, f2: 2.7, a2: 0.03, top: [70.0, 110.0, 236.0], bot: [44.0, 60.0, 190.0] },
        Layer { base: 0.57, amp: 0.07, f1: 1.6, p1: 4.0, f2: 3.6, a2: 0.02, top: [122.0, 96.0, 232.0], bot: [76.0, 54.0, 178.0] },
        Layer { base: 0.70, amp: 0.06, f1: 1.2, p1: 1.0, f2: 2.9, a2: 0.025, top: [214.0, 112.0, 196.0], bot: [150.0, 70.0, 168.0] },
        Layer { base: 0.83, amp: 0.05, f1: 1.5, p1: 3.2, f2: 3.3, a2: 0.02, top: [255.0, 160.0, 140.0], bot: [236.0, 104.0, 110.0] },
    ];
    let nite = [
        Layer { base: 0.30, amp: 0.07, f1: 1.3, p1: 0.4, f2: 3.1, a2: 0.025, top: [30.0, 52.0, 120.0], bot: [16.0, 28.0, 82.0] },
        Layer { base: 0.44, amp: 0.08, f1: 1.1, p1: 2.1, f2: 2.7, a2: 0.03, top: [26.0, 40.0, 112.0], bot: [14.0, 20.0, 70.0] },
        Layer { base: 0.57, amp: 0.07, f1: 1.6, p1: 4.0, f2: 3.6, a2: 0.02, top: [52.0, 36.0, 118.0], bot: [26.0, 18.0, 70.0] },
        Layer { base: 0.70, amp: 0.06, f1: 1.2, p1: 1.0, f2: 2.9, a2: 0.025, top: [104.0, 40.0, 112.0], bot: [56.0, 20.0, 74.0] },
        Layer { base: 0.83, amp: 0.05, f1: 1.5, p1: 3.2, f2: 3.3, a2: 0.02, top: [170.0, 70.0, 84.0], bot: [100.0, 34.0, 56.0] },
    ];
    let layers = if night { &nite } else { &day };
    let (sky_top, sky_bot) = if night {
        ([8.0f32, 12.0, 30.0], [22.0f32, 36.0, 86.0])
    } else {
        ([150.0f32, 200.0, 255.0], [104.0f32, 160.0, 250.0])
    };
    let rim = if night { 70.0f32 } else { 120.0f32 };

    // Upright strips, one job each: every column needs its own crests.
    struct Out(*mut u32);
    unsafe impl Sync for Out {}
    let out = Out(buf.as_mut_ptr());
    let out = &out;
    const STRIP: usize = 32;
    crate::par_for(width.div_ceil(STRIP), &|strip: usize| {
    let mut edges = [0f32; 5];
    for x in strip * STRIP..((strip + 1) * STRIP).min(width) {
        let u = x as f32 / w * 6.283;
        for (i, l) in layers.iter().enumerate() {
            edges[i] = (l.base + l.amp * fsin(u * l.f1 + l.p1) + l.a2 * fsin(u * l.f2 + l.p1 * 1.7)) * h;
        }
        for y in 0..height {
            let yf = y as f32;
            // Near a crest, average 4 vertical sub-samples so the edges are anti-aliased.
            let near = edges.iter().any(|e| (yf + 0.5 - e).abs() < 1.5);
            let c = if near {
                let mut acc = [0f32; 3];
                for k in 0..4 {
                    let s = tide_color(layers, &edges, yf + 0.125 + k as f32 * 0.25, h, sky_top, sky_bot, rim, night);
                    acc[0] += s[0] * 0.25;
                    acc[1] += s[1] * 0.25;
                    acc[2] += s[2] * 0.25;
                }
                acc
            } else {
                tide_color(layers, &edges, yf + 0.5, h, sky_top, sky_bot, rim, night)
            };
            let dither = hash_noise(x, y) as f32;
            let r = (c[0] + dither).clamp(0.0, 255.0) as u8;
            let g = (c[1] + dither).clamp(0.0, 255.0) as u8;
            let b = (c[2] + dither).clamp(0.0, 255.0) as u8;
            // Inside the buffer, and no other strip writes this column.
            unsafe { *out.0.add(y * width + x) = Color::rgb(r, g, b).to_pixel(format) };
        }
    }
    });
    buf
}

#[allow(clippy::too_many_arguments)]
fn tide_color(layers: &[Layer; 5], edges: &[f32; 5], yf: f32, h: f32, sky_top: [f32; 3], sky_bot: [f32; 3], rim: f32, night: bool) -> [f32; 3] {
    // Topmost layer whose crest is above this pixel.
    let mut idx: i32 = -1;
    for i in 0..5 {
        if yf >= edges[i] {
            idx = i as i32;
        }
    }
    let mut c;
    if idx < 0 {
        c = mix3(sky_top, sky_bot, (yf / edges[0].max(1.0)).clamp(0.0, 1.0));
        // A soft glow low in the sky.
        let glow = smoothstep(edges[0] - h * 0.25, edges[0], yf) * 0.35;
        c = mix3(c, [255.0, 255.0, 255.0], if night { glow * 0.2 } else { glow });
    } else {
        let i = idx as usize;
        let l = &layers[i];
        let next = if i + 1 < 5 { edges[i + 1] } else { h * 1.05 };
        let span = (next - edges[i]).max(1.0);
        let t = ((yf - edges[i]) / span).clamp(0.0, 1.0);
        c = mix3(l.top, l.bot, t);
        // Crest light: a bright line fading downward.
        let d = yf - edges[i];
        let crest = (1.0 - smoothstep(0.0, 26.0, d)) * rim / 255.0;
        c = mix3(c, [255.0, 255.0, 255.0], crest * 0.55);
        let line = (1.0 - smoothstep(0.0, 2.2, d)) * 0.5;
        c = mix3(c, [255.0, 255.0, 255.0], line * rim / 255.0);
        // Shade just above the next crest (that layer casts onto this one).
        if i + 1 < 5 {
            let shade = smoothstep(next - 60.0, next, yf) * 0.28;
            c = mix3(c, [0.0, 0.0, 30.0], shade);
        }
    }
    c
}

struct Layer {
    base: f32,
    amp: f32,
    f1: f32,
    p1: f32,
    f2: f32,
    a2: f32,
    top: [f32; 3],
    bot: [f32; 3],
}
