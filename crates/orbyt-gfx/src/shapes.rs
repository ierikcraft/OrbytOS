use crate::{Canvas, Color, Rect};

#[inline(always)]
pub fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x
}

#[inline(always)]
fn clamp_alpha_from_signed_dist_16(sd: i64) -> u8 {
    // sd > 0 means outside, sd < 0 means inside; transition band [-8, +8] (1px)
    if sd <= -8 {
        255
    } else if sd >= 8 {
        0
    } else {
        (((8 - sd) * 255) / 16) as u8
    }
}

/// Fills a rounded rectangle with anti-aliased corners.
pub fn fill_rounded_rect(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    color: Color,
) {
    if w <= 0 || h <= 0 || color.a == 0 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).max(0);
    if r == 0 {
        canvas.fill_rect(x, y, w, h, color);
        return;
    }

    // Fast opaque/blended interior rectangles
    canvas.fill_rect(x + r, y, w - 2 * r, r, color);
    canvas.fill_rect(x, y + r, w, h - 2 * r, color);
    canvas.fill_rect(x + r, y + h - r, w - 2 * r, r, color);

    // 4 corner quadrants with 16x sub-pixel SDF coverage
    let r16 = (r as i64) * 16;
    let corners = [
        (x, y, (x + r) * 16, (y + r) * 16),                 // top-left
        (x + w - r, y, (x + w - r) * 16, (y + r) * 16),     // top-right
        (x, y + h - r, (x + r) * 16, (y + h - r) * 16),     // bottom-left
        (x + w - r, y + h - r, (x + w - r) * 16, (y + h - r) * 16), // bottom-right
    ];

    let clip = canvas.clip();
    for &(qx, qy, cx16, cy16) in &corners {
        let qrect = clip.intersect(Rect::new(qx, qy, r, r));
        if qrect.is_empty() {
            continue;
        }
        for py in qrect.y..qrect.bottom() {
            let dy = (py * 16 + 8 - cy16) as i64;
            let dy2 = dy * dy;
            for px in qrect.x..qrect.right() {
                let dx = (px * 16 + 8 - cx16) as i64;
                let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
                let cov = clamp_alpha_from_signed_dist_16(dist - r16);
                if cov > 0 {
                    canvas.blend_pixel(px, py, color, cov);
                }
            }
        }
    }
}

/// Fills a vertical-gradient rounded rectangle with anti-aliased corners.
pub fn fill_rounded_rect_vgradient(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    top: Color,
    bottom: Color,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).max(0);
    if r == 0 {
        canvas.fill_rect_vgradient(x, y, w, h, top, bottom);
        return;
    }

    let denom = (h - 1).max(1);
    let r16 = (r as i64) * 16;
    let clip = canvas.clip().intersect(Rect::new(x, y, w, h));
    if clip.is_empty() {
        return;
    }

    let cx_left = (x + r) * 16;
    let cx_right = (x + w - r) * 16;
    let cy_top = (y + r) * 16;
    let cy_bot = (y + h - r) * 16;

    for py in clip.y..clip.bottom() {
        let t = (((py - y) * 255) / denom).clamp(0, 255) as u8;
        let row_color = top.lerp(bottom, t);
        if row_color.a == 0 {
            continue;
        }
        let in_top_band = py < y + r;
        let in_bot_band = py >= y + h - r;

        if !in_top_band && !in_bot_band {
            canvas.fill_rect(clip.x, py, clip.w, 1, row_color);
            continue;
        }

        let cy16 = if in_top_band { cy_top } else { cy_bot };
        let dy = (py * 16 + 8 - cy16) as i64;
        let dy2 = dy * dy;

        let mid_x0 = clip.x.max(x + r);
        let mid_x1 = clip.right().min(x + w - r);
        if mid_x1 > mid_x0 {
            canvas.fill_rect(mid_x0, py, mid_x1 - mid_x0, 1, row_color);
        }

        // Left corner pixels on this row
        let lx0 = clip.x;
        let lx1 = clip.right().min(x + r);
        for px in lx0..lx1 {
            let dx = (px * 16 + 8 - cx_left) as i64;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let cov = clamp_alpha_from_signed_dist_16(dist - r16);
            if cov > 0 {
                canvas.blend_pixel(px, py, row_color, cov);
            }
        }
        // Right corner pixels on this row
        let rx0 = clip.x.max(x + w - r);
        let rx1 = clip.right();
        for px in rx0..rx1 {
            let dx = (px * 16 + 8 - cx_right) as i64;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let cov = clamp_alpha_from_signed_dist_16(dist - r16);
            if cov > 0 {
                canvas.blend_pixel(px, py, row_color, cov);
            }
        }
    }
}

/// Strokes a crisp 1px anti-aliased rounded rectangle border.
pub fn stroke_rounded_rect(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    color: Color,
) {
    if w <= 1 || h <= 1 || color.a == 0 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).max(0);
    if r == 0 {
        canvas.stroke_rect(x, y, w, h, color);
        return;
    }

    // Straight edges between corner arcs
    canvas.fill_rect(x + r, y, w - 2 * r, 1, color);
    canvas.fill_rect(x + r, y + h - 1, w - 2 * r, 1, color);
    canvas.fill_rect(x, y + r, 1, h - 2 * r, color);
    canvas.fill_rect(x + w - 1, y + r, 1, h - 2 * r, color);

    let r16_center = (r as i64) * 16 - 8;
    let corners = [
        (x, y, (x + r) * 16, (y + r) * 16),
        (x + w - r, y, (x + w - r) * 16, (y + r) * 16),
        (x, y + h - r, (x + r) * 16, (y + h - r) * 16),
        (x + w - r, y + h - r, (x + w - r) * 16, (y + h - r) * 16),
    ];

    let clip = canvas.clip();
    for &(qx, qy, cx16, cy16) in &corners {
        let qrect = clip.intersect(Rect::new(qx, qy, r, r));
        if qrect.is_empty() {
            continue;
        }
        for py in qrect.y..qrect.bottom() {
            let dy = (py * 16 + 8 - cy16) as i64;
            let dy2 = dy * dy;
            for px in qrect.x..qrect.right() {
                let dx = (px * 16 + 8 - cx16) as i64;
                let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
                let diff = (dist - r16_center).abs();
                if diff < 14 {
                    let cov = (((14 - diff) * 255) / 14).min(255) as u8;
                    canvas.blend_pixel(px, py, color, cov);
                }
            }
        }
    }
}

/// Fills an anti-aliased circle using 16x sub-pixel coordinates (e.g. `r_16 = radius * 16`).
pub fn fill_circle_subpixel(
    canvas: &mut Canvas,
    cx_16: i32,
    cy_16: i32,
    r_16: i32,
    color: Color,
) {
    if r_16 <= 0 || color.a == 0 {
        return;
    }
    let min_x = (cx_16 - r_16 - 16) >> 4;
    let max_x = ((cx_16 + r_16 + 31) >> 4) + 1;
    let min_y = (cy_16 - r_16 - 16) >> 4;
    let max_y = ((cy_16 + r_16 + 31) >> 4) + 1;

    let clip = canvas.clip().intersect(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y));
    if clip.is_empty() {
        return;
    }
    let r16 = r_16 as i64;
    let cx = cx_16 as i64;
    let cy = cy_16 as i64;

    for py in clip.y..clip.bottom() {
        let dy = (py as i64) * 16 + 8 - cy;
        let dy2 = dy * dy;
        for px in clip.x..clip.right() {
            let dx = (px as i64) * 16 + 8 - cx;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let cov = clamp_alpha_from_signed_dist_16(dist - r16);
            if cov > 0 {
                canvas.blend_pixel(px, py, color, cov);
            }
        }
    }
}

/// Convenience wrapper for integer center + integer radius circle.
#[inline]
pub fn fill_circle_aa(canvas: &mut Canvas, cx: i32, cy: i32, radius: i32, color: Color) {
    fill_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, radius * 16, color);
}

/// Strokes an anti-aliased circle ring using 16x sub-pixel coordinates.
pub fn stroke_circle_subpixel(
    canvas: &mut Canvas,
    cx_16: i32,
    cy_16: i32,
    r_16: i32,
    half_thick_16: i32,
    color: Color,
) {
    if r_16 <= 0 || half_thick_16 <= 0 || color.a == 0 {
        return;
    }
    let outer = r_16 + half_thick_16 + 16;
    let min_x = (cx_16 - outer) >> 4;
    let max_x = ((cx_16 + outer + 15) >> 4) + 1;
    let min_y = (cy_16 - outer) >> 4;
    let max_y = ((cy_16 + outer + 15) >> 4) + 1;

    let clip = canvas.clip().intersect(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y));
    if clip.is_empty() {
        return;
    }
    let r16 = r_16 as i64;
    let ht = half_thick_16 as i64;
    let cx = cx_16 as i64;
    let cy = cy_16 as i64;

    for py in clip.y..clip.bottom() {
        let dy = (py as i64) * 16 + 8 - cy;
        let dy2 = dy * dy;
        for px in clip.x..clip.right() {
            let dx = (px as i64) * 16 + 8 - cx;
            let dist = isqrt_u64((dx * dx + dy2) as u64) as i64;
            let sd = (dist - r16).abs() - ht;
            let cov = clamp_alpha_from_signed_dist_16(sd);
            if cov > 0 {
                canvas.blend_pixel(px, py, color, cov);
            }
        }
    }
}

/// Draws a soft macOS-style drop shadow ONLY outside the target rounded box.
pub fn draw_soft_shadow(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    spread: i32,
    max_alpha: u8,
) {
    if w <= 0 || h <= 0 || spread <= 0 || max_alpha == 0 {
        return;
    }
    // Slight downward y-offset (+3px) gives realistic macOS elevation
    let sy = y + 3;
    let r = radius.min(w / 2).min(h / 2).max(0);
    let inner_r = r;

    let outer = Rect::new(x - spread, sy - spread, w + spread * 2, h + spread * 2);
    let clip = canvas.clip().intersect(outer);
    if clip.is_empty() {
        return;
    }

    let inner_left = x + inner_r;
    let inner_right = x + w - inner_r;
    let inner_top = sy + inner_r;
    let inner_bot = sy + h - inner_r;
    let sp = spread as i64;

    for py in clip.y..clip.bottom() {
        let dy = if py < inner_top {
            inner_top - py
        } else if py >= inner_bot {
            py - inner_bot + 1
        } else {
            0
        } as i64;

        for px in clip.x..clip.right() {
            // Skip inside the original rounded box (avoid darkening translucent glass).
            // Testing the rounded shape — not its bounding rect — keeps the shadow
            // continuous behind rounded corners and circles.
            if px >= x && px < x + w && py >= y && py < y + h {
                let cxp = (px as i64) * 16 + 8;
                let cyp = (py as i64) * 16 + 8;
                let r16 = (r as i64) * 16;
                let ex = ((x as i64) * 16 + r16 - cxp).max(cxp - ((x + w) as i64 * 16 - r16)).max(0);
                let ey = ((y as i64) * 16 + r16 - cyp).max(cyp - ((y + h) as i64 * 16 - r16)).max(0);
                if ex * ex + ey * ey <= r16 * r16 {
                    continue;
                }
            }
            let dx = if px < inner_left {
                inner_left - px
            } else if px >= inner_right {
                px - inner_right + 1
            } else {
                0
            } as i64;

            let dist = if dx == 0 {
                dy
            } else if dy == 0 {
                dx
            } else {
                isqrt_u64((dx * dx + dy * dy) as u64) as i64
            } - (inner_r as i64);

            if dist <= 0 {
                // Within y+3 offset edge under bottom of window
                let cov = max_alpha;
                canvas.blend_pixel(px, py, Color::BLACK, cov);
            } else if dist < sp {
                let rem = sp - dist;
                // Quadratic smooth falloff
                let a = ((rem * rem * max_alpha as i64) / (sp * sp)) as u8;
                if a > 0 {
                    canvas.blend_pixel(px, py, Color::BLACK, a);
                }
            }
        }
    }
}

/// Two-pass macOS elevation shadow (broad ambient penumbra + crisp contact shadow).
pub fn draw_window_shadow(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    focused: bool,
) {
    if focused {
        draw_soft_shadow(canvas, x, y + 2, w, h, radius, 22, 95);
        draw_soft_shadow(canvas, x, y, w, h, radius, 5, 70);
    } else {
        draw_soft_shadow(canvas, x, y + 1, w, h, radius, 12, 48);
    }
}

/// Draws a 1px inset specular rim and subtle top-edge sheen inside a rounded surface.
pub fn draw_inner_specular_rim(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    rim_color: Color,
    top_glint: Color,
) {
    if w <= 4 || h <= 4 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).max(0);
    stroke_rounded_rect(canvas, x + 1, y + 1, w - 2, h - 2, (r - 1).max(0), rim_color);
    let top_span = (w - 2 * r).max(0);
    if top_span > 0 && top_glint.a > 0 {
        canvas.fill_rect(x + r, y + 1, top_span, 1, top_glint);
    }
}

/// Draws an anti-aliased line segment with given thickness in 16x sub-pixel units (16 = 1px).
pub fn draw_line_aa(
    canvas: &mut Canvas,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness_16: i32,
    color: Color,
) {
    if color.a == 0 {
        return;
    }
    let half_t = (thickness_16 / 2).max(4) as i64;
    let pad = (half_t >> 4) + 2;
    let min_x = x0.min(x1) - pad as i32;
    let max_x = x0.max(x1) + pad as i32 + 1;
    let min_y = y0.min(y1) - pad as i32;
    let max_y = y0.max(y1) + pad as i32 + 1;

    let clip = canvas
        .clip()
        .intersect(Rect::new(min_x, min_y, max_x - min_x, max_y - min_y));
    if clip.is_empty() {
        return;
    }

    let ax = (x0 as i64) * 16 + 8;
    let ay = (y0 as i64) * 16 + 8;
    let bx = (x1 as i64) * 16 + 8;
    let by = (y1 as i64) * 16 + 8;
    let vx = bx - ax;
    let vy = by - ay;
    let len2 = vx * vx + vy * vy;

    for py in clip.y..clip.bottom() {
        let ppy = (py as i64) * 16 + 8;
        for px in clip.x..clip.right() {
            let ppx = (px as i64) * 16 + 8;
            let dist = if len2 == 0 {
                let dx = ppx - ax;
                let dy = ppy - ay;
                isqrt_u64((dx * dx + dy * dy) as u64) as i64
            } else {
                let wx = ppx - ax;
                let wy = ppy - ay;
                let proj = (wx * vx + wy * vy).clamp(0, (len2).max(0));
                // Avoid overflow: compute scaled projection in 64-bit
                let cx = ax + (vx * proj) / len2;
                let cy = ay + (vy * proj) / len2;
                let dx = ppx - cx;
                let dy = ppy - cy;
                isqrt_u64((dx * dx + dy * dy) as u64) as i64
            };
            let cov = clamp_alpha_from_signed_dist_16(dist - half_t);
            if cov > 0 {
                canvas.blend_pixel(px, py, color, cov);
            }
        }
    }
}
