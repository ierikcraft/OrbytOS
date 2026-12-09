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
}

impl WallpaperKind {
    pub const ALL: [WallpaperKind; 4] = [
        WallpaperKind::ObsidianOrbit,
        WallpaperKind::SequoiaDawn,
        WallpaperKind::SilverMist,
        WallpaperKind::DeepSpace,
    ];

    pub fn name(self) -> &'static str {
        match self {
            WallpaperKind::ObsidianOrbit => "Órbita Obsidiana",
            WallpaperKind::SequoiaDawn => "Crepúsculo Ártico",
            WallpaperKind::SilverMist => "Bruma Plateada",
            WallpaperKind::DeepSpace => "Espacio Profundo",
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
                WallpaperKind::DeepSpace => {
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
