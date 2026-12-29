//! Small anti-aliased vector glyphs for toolbars and media controls (SF-Symbols style):
//! play, pause, stop, skip, repeat, shuffle-free speaker, heart, magnifier, chevrons…
//! Every glyph is centred on (cx, cy) and fits in a `size`×`size` box.

use crate::{Canvas, Color};

/// Fills the pixels of `[x0, x1) × [y0, y1)` whose 4×4 sub-samples satisfy `inside`.
fn fill_shape<F: Fn(f32, f32) -> bool>(canvas: &mut Canvas, x0: i32, y0: i32, x1: i32, y1: i32, color: Color, inside: F) {
    for py in y0..y1 {
        for px in x0..x1 {
            let mut hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(px as f32 + 0.125 + sx as f32 * 0.25, py as f32 + 0.125 + sy as f32 * 0.25) {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let a = ((hits * 255) / 16) as u8;
                canvas.blend_pixel(px, py, color, a);
            }
        }
    }
}

#[inline]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

fn in_tri(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let e0 = edge(a.0, a.1, b.0, b.1, p.0, p.1);
    let e1 = edge(b.0, b.1, c.0, c.1, p.0, p.1);
    let e2 = edge(c.0, c.1, a.0, a.1, p.0, p.1);
    (e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0) || (e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0)
}

fn in_rrect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if px < x || py < y || px > x + w || py > y + h {
        return false;
    }
    // `f32::clamp` panics when min > max, which float rounding causes whenever
    // r is (almost) half the width or height (pills, the ⟳ ring): cap r and use
    // max/min so the bounds can never cross.
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let cx = px.max(x + r).min((x + w - r).max(x + r));
    let cy = py.max(y + r).min((y + h - r).max(y + r));
    let (dx, dy) = (px - cx, py - cy);
    dx * dx + dy * dy <= r * r
}

/// Anti-aliased filled triangle.
pub fn fill_triangle(canvas: &mut Canvas, a: (f32, f32), b: (f32, f32), c: (f32, f32), color: Color) {
    let x0 = a.0.min(b.0).min(c.0) as i32 - 1;
    let y0 = a.1.min(b.1).min(c.1) as i32 - 1;
    let x1 = a.0.max(b.0).max(c.0) as i32 + 2;
    let y1 = a.1.max(b.1).max(c.1) as i32 + 2;
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| in_tri((x, y), a, b, c));
}

fn bbox(cx: i32, cy: i32, size: i32) -> (i32, i32, i32, i32) {
    (cx - size / 2 - 2, cy - size / 2 - 2, cx + size / 2 + 3, cy + size / 2 + 3)
}

/// ▶ with softly rounded corners.
pub fn draw_play(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32 + s * 0.08, cy as f32);
    let a = (fx - s * 0.36, fy - s * 0.42);
    let b = (fx - s * 0.36, fy + s * 0.42);
    let c = (fx + s * 0.42, fy);
    let r = s * 0.06;
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        if in_tri((x, y), a, b, c) {
            return true;
        }
        // rounding: points close to any edge of the triangle shrunk by r
        let near = |p: (f32, f32), q: (f32, f32)| {
            let (dx, dy) = (q.0 - p.0, q.1 - p.1);
            let t = (((x - p.0) * dx + (y - p.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            let (ex, ey) = (p.0 + dx * t - x, p.1 + dy * t - y);
            ex * ex + ey * ey <= r * r
        };
        near(a, b) || near(b, c) || near(c, a)
    });
}

/// ❚❚
pub fn draw_pause(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let bw = s * 0.26;
    let bh = s * 0.82;
    let gap = s * 0.16;
    let r = bw * 0.3;
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        in_rrect(x, y, fx - gap / 2.0 - bw, fy - bh / 2.0, bw, bh, r) || in_rrect(x, y, fx + gap / 2.0, fy - bh / 2.0, bw, bh, r)
    });
}

/// ■
pub fn draw_stop(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32 * 0.72;
    let (fx, fy) = (cx as f32, cy as f32);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| in_rrect(x, y, fx - s / 2.0, fy - s / 2.0, s, s, s * 0.18));
}

/// ⏮ / ⏭ (double triangle). `forward` picks the direction.
pub fn draw_skip(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, forward: bool, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let d = if forward { 1.0 } else { -1.0 };
    let h = s * 0.36;
    let t1 = ((fx - d * s * 0.42, fy - h), (fx - d * s * 0.42, fy + h), (fx, fy));
    let t2 = ((fx, fy - h), (fx, fy + h), (fx + d * s * 0.42, fy));
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        in_tri((x, y), t1.0, t1.1, t1.2)
            || in_tri((x, y), t2.0, t2.1, t2.2)
            || {
                // end bar
                let bx = fx + d * s * 0.42;
                let bw = s * 0.1;
                in_rrect(x, y, if forward { bx } else { bx - bw }, fy - h, bw, h * 2.0, bw * 0.3)
            }
    });
}

/// ⟳ repeat: a rounded loop with two arrow heads.
pub fn draw_repeat(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let w = s * 0.8;
    let h = s * 0.5;
    let th = (s * 0.1).max(1.4);
    let r = h / 2.0;
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    let ox = fx - w / 2.0;
    let oy = fy - h / 2.0;
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let ring = in_rrect(x, y, ox, oy, w, h, r) && !in_rrect(x, y, ox + th, oy + th, w - th * 2.0, h - th * 2.0, (r - th).max(0.5));
        // gaps where the arrows sit
        let gap_top = y < fy && x > fx + s * 0.02 && x < fx + s * 0.2;
        let gap_bot = y > fy && x < fx - s * 0.02 && x > fx - s * 0.2;
        let ah = s * 0.17;
        let arrow_top = in_tri((x, y), (fx + s * 0.02, oy + th / 2.0 - ah), (fx + s * 0.02, oy + th / 2.0 + ah), (fx + s * 0.24, oy + th / 2.0));
        let arrow_bot = in_tri((x, y), (fx - s * 0.02, oy + h - th / 2.0 - ah), (fx - s * 0.02, oy + h - th / 2.0 + ah), (fx - s * 0.24, oy + h - th / 2.0));
        (ring && !gap_top && !gap_bot) || arrow_top || arrow_bot
    });
}

/// 🔈 speaker with `waves` (0..=2) sound arcs.
pub fn draw_speaker(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, waves: u8, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32 - s * 0.16, cy as f32);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    let th = (s * 0.09).max(1.3);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let body = in_rrect(x, y, fx - s * 0.3, fy - s * 0.13, s * 0.18, s * 0.26, s * 0.04);
        let cone = in_tri((x, y), (fx - s * 0.14, fy - s * 0.13), (fx - s * 0.14, fy + s * 0.13), (fx + s * 0.08, fy - s * 0.34))
            || in_tri((x, y), (fx - s * 0.14, fy + s * 0.13), (fx + s * 0.08, fy + s * 0.34), (fx + s * 0.08, fy - s * 0.34));
        let mut arc = false;
        if x > fx + s * 0.16 {
            let (dx, dy) = (x - (fx + s * 0.08), y - fy);
            let d = (dx * dx + dy * dy).sqrt_approx();
            for k in 0..waves.min(2) {
                let rr = s * (0.2 + 0.16 * k as f32);
                if (d - rr).abs() <= th / 2.0 && dy.abs() < rr * 0.8 {
                    arc = true;
                }
            }
        }
        body || cone || arc
    });
}

/// ♥ (filled or outlined).
pub fn draw_heart(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, filled: bool, color: Color) {
    let s = size as f32 * 0.5;
    let (fx, fy) = (cx as f32, cy as f32 + s * 0.08);
    let inside = |x: f32, y: f32, k: f32| {
        // implicit heart: (x²+y²-1)³ - x²y³ ≤ 0, y up
        let u = (x - fx) / (s * k);
        let v = -(y - fy) / (s * k);
        let a = u * u + v * v - 1.0;
        a * a * a - u * u * v * v * v <= 0.0
    };
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    if filled {
        fill_shape(canvas, x0, y0, x1, y1, color, |x, y| inside(x, y, 0.82));
    } else {
        fill_shape(canvas, x0, y0, x1, y1, color, |x, y| inside(x, y, 0.82) && !inside(x, y, 0.6));
    }
}

/// ‹ / › chevron.
pub fn draw_chevron(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, right: bool, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let d = if right { 1.0 } else { -1.0 };
    let th = (s * 0.12).max(1.4);
    let tip = (fx + d * s * 0.18, fy);
    let top = (fx - d * s * 0.18, fy - s * 0.36);
    let bot = (fx - d * s * 0.18, fy + s * 0.36);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let near = |p: (f32, f32), q: (f32, f32)| {
            let (dx, dy) = (q.0 - p.0, q.1 - p.1);
            let t = (((x - p.0) * dx + (y - p.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            let (ex, ey) = (p.0 + dx * t - x, p.1 + dy * t - y);
            ex * ex + ey * ey <= th * th / 4.0
        };
        near(top, tip) || near(tip, bot)
    });
}

/// 🔍 magnifier.
pub fn draw_magnifier(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32 - s * 0.08, cy as f32 - s * 0.08);
    let r = s * 0.28;
    let th = (s * 0.11).max(1.4);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let (dx, dy) = (x - fx, y - fy);
        let d = (dx * dx + dy * dy).sqrt_approx();
        let ring = (d - r).abs() <= th / 2.0;
        let hx0 = fx + r * 0.72;
        let hy0 = fy + r * 0.72;
        let (hx1, hy1) = (fx + s * 0.44, fy + s * 0.44);
        let (ddx, ddy) = (hx1 - hx0, hy1 - hy0);
        let t = (((x - hx0) * ddx + (y - hy0) * ddy) / (ddx * ddx + ddy * ddy)).clamp(0.0, 1.0);
        let (ex, ey) = (hx0 + ddx * t - x, hy0 + ddy * t - y);
        ring || ex * ex + ey * ey <= th * th * 0.4
    });
}

fn near_seg(x: f32, y: f32, p: (f32, f32), q: (f32, f32), half: f32) -> bool {
    let (dx, dy) = (q.0 - p.0, q.1 - p.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((x - p.0) * dx + (y - p.1) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let (ex, ey) = (p.0 + dx * t - x, p.1 + dy * t - y);
    ex * ex + ey * ey <= half * half
}

/// Diagonal "off" slash drawn over a glyph (with a gap in `gap` colour so it reads clearly).
pub fn draw_slash(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color, gap: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let a = (fx - s * 0.4, fy - s * 0.4);
    let b = (fx + s * 0.4, fy + s * 0.4);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    let th = (s * 0.09).max(1.3);
    fill_shape(canvas, x0, y0, x1, y1, gap, |x, y| near_seg(x, y, (a.0 + th, a.1 - th * 0.2), (b.0 + th, b.1 - th * 0.2), th * 0.8));
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| near_seg(x, y, a, b, th / 2.0 + 0.3));
}

/// 🎙 microphone.
pub fn draw_mic(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let th = (s * 0.08).max(1.3);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let capsule = in_rrect(x, y, fx - s * 0.16, fy - s * 0.44, s * 0.32, s * 0.56, s * 0.16);
        // U-shaped holder
        let (dx, dy) = (x - fx, y - (fy - s * 0.02));
        let d = (dx * dx + dy * dy).sqrt_approx();
        let holder = dy > 0.0 && (d - s * 0.27).abs() <= th / 2.0;
        let side = (x - (fx - s * 0.27)).abs() <= th / 2.0 && y > fy - s * 0.1 && y <= fy - s * 0.02
            || (x - (fx + s * 0.27)).abs() <= th / 2.0 && y > fy - s * 0.1 && y <= fy - s * 0.02;
        let stem = near_seg(x, y, (fx, fy + s * 0.25), (fx, fy + s * 0.42), th / 2.0);
        let base = near_seg(x, y, (fx - s * 0.14, fy + s * 0.43), (fx + s * 0.14, fy + s * 0.43), th / 2.0);
        capsule || holder || side || stem || base
    });
}

/// 📹 video camera.
pub fn draw_video(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32 - s * 0.08, cy as f32);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        in_rrect(x, y, fx - s * 0.38, fy - s * 0.26, s * 0.56, s * 0.52, s * 0.12)
            || in_tri((x, y), (fx + s * 0.22, fy), (fx + s * 0.48, fy - s * 0.22), (fx + s * 0.48, fy + s * 0.22))
    });
}

/// ☎ phone handset lying down (hang up).
pub fn draw_hangup(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32 + s * 0.06);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        // top arc of the handset
        let (dx, dy) = (x - fx, y - (fy + s * 0.32));
        let d = (dx * dx + dy * dy).sqrt_approx();
        let arc = dy < -s * 0.18 && (d - s * 0.5).abs() <= s * 0.09;
        let left = in_rrect(x, y, fx - s * 0.5, fy - s * 0.1, s * 0.22, s * 0.2, s * 0.07);
        let right = in_rrect(x, y, fx + s * 0.28, fy - s * 0.1, s * 0.22, s * 0.2, s * 0.07);
        arc || left || right
    });
}

/// 💬 speech bubble.
pub fn draw_bubble(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32 - s * 0.05);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let (u, v) = ((x - fx) / (s * 0.44), (y - fy) / (s * 0.34));
        u * u + v * v <= 1.0 || in_tri((x, y), (fx - s * 0.26, fy + s * 0.18), (fx - s * 0.06, fy + s * 0.3), (fx - s * 0.34, fy + s * 0.44))
    });
}

/// ☺ smiley (reactions).
pub fn draw_smile(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let th = (s * 0.08).max(1.3);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let (dx, dy) = (x - fx, y - fy);
        let d = (dx * dx + dy * dy).sqrt_approx();
        let ring = (d - s * 0.42).abs() <= th / 2.0;
        let eye = |ex: f32| {
            let (a, b) = (x - ex, y - (fy - s * 0.1));
            a * a + b * b <= (s * 0.06) * (s * 0.06)
        };
        let mouth = dy > s * 0.04 && (d - s * 0.22).abs() <= th / 2.0;
        ring || eye(fx - s * 0.14) || eye(fx + s * 0.14) || mouth
    });
}

/// ⧉ copy (two stacked rounded squares).
pub fn draw_copy(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, color: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let th = (s * 0.08).max(1.2);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, color, |x, y| {
        let back = in_rrect(x, y, fx - s * 0.36, fy - s * 0.36, s * 0.5, s * 0.5, s * 0.1)
            && !in_rrect(x, y, fx - s * 0.36 + th, fy - s * 0.36 + th, s * 0.5 - th * 2.0, s * 0.5 - th * 2.0, s * 0.06);
        let front_outer = in_rrect(x, y, fx - s * 0.14, fy - s * 0.14, s * 0.5, s * 0.5, s * 0.1);
        let front = front_outer && !in_rrect(x, y, fx - s * 0.14 + th, fy - s * 0.14 + th, s * 0.5 - th * 2.0, s * 0.5 - th * 2.0, s * 0.06);
        front || (back && !front_outer)
    });
}

/// ↑ arrow in a circle (send).
pub fn draw_send(canvas: &mut Canvas, cx: i32, cy: i32, size: i32, bg: Color, fg: Color) {
    let s = size as f32;
    let (fx, fy) = (cx as f32, cy as f32);
    let (x0, y0, x1, y1) = bbox(cx, cy, size);
    fill_shape(canvas, x0, y0, x1, y1, bg, |x, y| {
        let (dx, dy) = (x - fx, y - fy);
        dx * dx + dy * dy <= (s * 0.48) * (s * 0.48)
    });
    let th = (s * 0.1).max(1.4);
    fill_shape(canvas, x0, y0, x1, y1, fg, |x, y| {
        near_seg(x, y, (fx, fy + s * 0.24), (fx, fy - s * 0.22), th / 2.0)
            || near_seg(x, y, (fx, fy - s * 0.24), (fx - s * 0.18, fy - s * 0.05), th / 2.0)
            || near_seg(x, y, (fx, fy - s * 0.24), (fx + s * 0.18, fy - s * 0.05), th / 2.0)
    });
}

trait SqrtApprox {
    fn sqrt_approx(self) -> f32;
}

impl SqrtApprox for f32 {
    /// Newton-refined square root (no libm in `no_std`).
    fn sqrt_approx(self) -> f32 {
        if self <= 0.0 {
            return 0.0;
        }
        let mut g = f32::from_bits((self.to_bits() >> 1) + 0x1FBD_1DF5);
        g = 0.5 * (g + self / g);
        g = 0.5 * (g + self / g);
        g
    }
}
