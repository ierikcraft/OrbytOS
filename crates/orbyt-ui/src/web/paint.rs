//! Painting a laid-out fragment tree onto a canvas.

use alloc::vec::Vec;
use orbyt_gfx::shapes;
use orbyt_gfx::webfont::{self, floorf, roundf};
use orbyt_gfx::{Canvas, Color, Rect};

use super::layout::{AbsFrag, Control, Frag, FragKind, LayoutResult};
use super::style::*;

pub struct LoadedImage<'a> {
    pub w: u32,
    pub h: u32,
    pub rgba: &'a [u8],
}

pub struct VideoOverlay<'a> {
    pub frame: Option<LoadedImage<'a>>,
    pub poster: Option<LoadedImage<'a>>,
    pub playing: bool,
    pub muted: bool,
    pub pos_ms: u64,
    pub dur_ms: u64,
    pub status: Option<&'a str>,
}

pub trait ImageSource {
    fn get(&self, url: &str) -> Option<LoadedImage<'_>>;
    /// Draws a vector image (inline `<svg>` or an SVG URL) into the rect; false if unknown.
    #[allow(clippy::too_many_arguments)]
    fn draw_vector(&self, _canvas: &mut Canvas, _src: super::VectorRef, _x: f32, _y: f32, _w: f32, _h: f32, _color: Color, _alpha: u8) -> bool {
        false
    }
    fn video_info(&self, _node: usize) -> Option<VideoOverlay<'_>> {
        None
    }
}

pub struct PaintCtx<'a> {
    pub images: &'a dyn ImageSource,
    /// Page → screen offset (scroll applied).
    pub ox: f32,
    pub oy: f32,
    /// Viewport rect on the canvas.
    pub view: Rect,
    pub focused: Option<usize>,
    pub caret_on: bool,
    pub input_values: &'a dyn Fn(usize) -> Option<alloc::string::String>,
}

pub fn paint(canvas: &mut Canvas, lr: &LayoutResult, cx: &PaintCtx, scroll_y: f32) {
    canvas.push_clip(cx.view);
    let base_x = cx.ox;
    let base_y = cx.oy - scroll_y;
    let mut deferred: Vec<(f32, f32, &Frag, i64)> = Vec::new();
    paint_frag(canvas, &lr.root, base_x, base_y, cx, 255, &mut deferred);
    // positioned children with z-index (in-flow, relative) painted after normal content
    // Interleave them with absolutely positioned boxes by stacking key (in-flow first on ties).
    // Nested z-indexed boxes found while painting are queued too.
    let mut queue = deferred;
    let mut ai = 0;
    loop {
        let next_d = queue.iter().enumerate().min_by_key(|(i, d)| (d.3, *i)).map(|(i, d)| (i, d.3));
        let next_a = lr.abs.get(ai).map(|a| a.z);
        match (next_d, next_a) {
            (None, None) => break,
            (Some((i, dz)), az) if az.map_or(true, |az| dz <= az) => {
                let (x, y, f, _) = queue.remove(i);
                let mut more = Vec::new();
                paint_frag_inner(canvas, f, x, y, cx, 255, &mut more, true);
                queue.extend(more);
            }
            _ => {
                paint_abs(canvas, &lr.abs[ai], cx, base_x, base_y);
                ai += 1;
            }
        }
    }
    canvas.pop_clip();
}

fn paint_abs(canvas: &mut Canvas, a: &AbsFrag, cx: &PaintCtx, base_x: f32, base_y: f32) {
    let (bx, by) = if a.fixed { (cx.ox, cx.oy) } else { (base_x, base_y) };
    let mut pushed = false;
    if let Some((x, y, w, h)) = a.clip {
        canvas.push_clip(Rect::new((base_x + x) as i32, (base_y + y) as i32, w as i32 + 1, h as i32 + 1));
        pushed = true;
    }
    let alpha = (a.alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let mut deferred = Vec::new();
    paint_frag_inner(canvas, &a.frag, bx, by, cx, alpha, &mut deferred, true);
    while !deferred.is_empty() {
        let i = deferred.iter().enumerate().min_by_key(|(i, d)| (d.3, *i)).map(|(i, _)| i).unwrap_or(0);
        let (x, y, f, _) = deferred.remove(i);
        let mut more = Vec::new();
        paint_frag_inner(canvas, f, x, y, cx, alpha, &mut more, true);
        deferred.extend(more);
    }
    if pushed {
        canvas.pop_clip();
    }
}

/// Children in order, then the `position: sticky` ones (shifted to stay in view) on top.
fn paint_children<'a>(canvas: &mut Canvas, f: &'a Frag, x: f32, y: f32, cx: &PaintCtx, a: u8, deferred: &mut Vec<(f32, f32, &'a Frag, i64)>) {
    let mut any_sticky = false;
    for c in &f.children {
        if c.sticky_top.is_some() {
            any_sticky = true;
            continue;
        }
        paint_frag_inner(canvas, c, x, y, cx, a, deferred, false);
    }
    if any_sticky {
        // cx.oy is where the top of the viewport sits on the canvas.
        for c in f.children.iter().filter(|c| c.sticky_top.is_some()) {
            let shift = super::layout::sticky_shift(c, y, f.h, cx.oy);
            paint_frag_inner(canvas, c, x, y + shift, cx, a, deferred, false);
        }
    }
}

fn paint_frag<'a>(canvas: &mut Canvas, f: &'a Frag, px: f32, py: f32, cx: &PaintCtx, alpha: u8, deferred: &mut Vec<(f32, f32, &'a Frag, i64)>) {
    paint_frag_inner(canvas, f, px, py, cx, alpha, deferred, false)
}

#[allow(clippy::too_many_arguments)]
fn paint_frag_inner<'a>(canvas: &mut Canvas, f: &'a Frag, px: f32, py: f32, cx: &PaintCtx, alpha: u8, deferred: &mut Vec<(f32, f32, &'a Frag, i64)>, is_root: bool) {
    if orbyt_kernel::stackguard::engine_low() {
        return;
    }
    if !is_root {
        if let Some(z) = f.z {
            if z != 0 {
                deferred.push((px, py, f, z));
                return;
            }
        }
    }
    // filters / transforms / blend modes: paint into a layer and post-process it
    if let Some(fxv) = f.style.as_deref().and_then(|s| s.fx.as_deref()) {
        if matches!(f.kind, FragKind::Box | FragKind::Image { .. } | FragKind::Control { .. }) && f.w > 0.0 && f.h > 0.0 {
            let x = px + f.x + f.dx;
            let y = py + f.y + f.dy;
            if !fxv.backdrop.is_empty() {
                let r = f.style.as_deref().map(|s| radius_px(s, f.w, f.h)).unwrap_or(0);
                super::fx::backdrop(canvas, x, y, f.w, f.h, r, &fxv.backdrop);
            }
            if fxv.needs_layer() {
                // cheap culling: a layer far outside the clip paints nothing
                let clip = canvas.clip();
                let pad = fxv.pad(f.w, f.h);
                if y - pad as f32 > clip.bottom() as f32 || y + f.h + (pad as f32) < clip.y as f32 {
                    return;
                }
                if let Some(layer) = super::fx::begin(canvas, x, y, f.w, f.h, pad) {
                    paint_frag_core(canvas, f, px, py, cx, alpha, deferred);
                    super::fx::finish(canvas, layer, fxv, x, y, f.w, f.h);
                    return;
                }
            }
        }
    }
    paint_frag_core(canvas, f, px, py, cx, alpha, deferred)
}

#[allow(clippy::too_many_arguments)]
fn paint_frag_core<'a>(canvas: &mut Canvas, f: &'a Frag, px: f32, py: f32, cx: &PaintCtx, alpha: u8, deferred: &mut Vec<(f32, f32, &'a Frag, i64)>) {
    let x = px + f.x + f.dx;
    let y = py + f.y + f.dy;
    // cull: skip boxes completely outside the clip, unless they may have overflow content
    let clip = canvas.clip();
    if clip.is_empty() {
        return;
    }
    let style = f.style.as_deref();
    let mut a = alpha;
    if let Some(s) = style {
        if matches!(f.kind, FragKind::Box) && s.opacity < 0.999 {
            a = ((a as f32) * s.opacity.max(0.0)) as u8;
            if a == 0 {
                return;
            }
        }
        if !s.visible && matches!(f.kind, FragKind::Box | FragKind::InlineBox) {
            // visibility:hidden hides own painting, but children may be visible
            for c in &f.children {
                paint_frag_inner(canvas, c, x, y, cx, a, deferred, false);
            }
            return;
        }
    }
    match &f.kind {
        FragKind::Box | FragKind::InlineBox => {
            if let Some(s) = style {
                // far outside vertically and clipping: skip
                if f.clip && (y > clip.bottom() as f32 || y + f.h < clip.y as f32) {
                    return;
                }
                paint_box_decor(canvas, s, x, y, f.w, f.h, cx, a);
            }
            if f.clip {
                let s = style;
                let (bl, bt, br, bb) = s.map(|s| (s.border_w[3], s.border_w[0], s.border_w[1], s.border_w[2])).unwrap_or((0.0, 0.0, 0.0, 0.0));
                let (cxs, cys) = (s.map(|s| s.overflow_x.clips()).unwrap_or(true), s.map(|s| s.overflow_y.clips()).unwrap_or(true));
                let r = Rect::new(
                    if cxs { (x + bl) as i32 } else { -100000 },
                    if cys { (y + bt) as i32 } else { -100000 },
                    if cxs { (f.w - bl - br).max(0.0) as i32 + 1 } else { 300000 },
                    if cys { (f.h - bt - bb).max(0.0) as i32 + 1 } else { 300000 },
                );
                canvas.push_clip(r);
                paint_children(canvas, f, x, y, cx, a, deferred);
                canvas.pop_clip();
            } else {
                paint_children(canvas, f, x, y, cx, a, deferred);
            }
            // focus ring for focused element
            if let (Some(n), Some(fo)) = (f.node, cx.focused) {
                if n == fo && matches!(f.kind, FragKind::Box) {
                    shapes::stroke_rounded_rect(canvas, x as i32 - 1, y as i32 - 1, f.w as i32 + 2, f.h as i32 + 2, 3, Color::rgba(16, 108, 255, 200));
                }
            }
            if let Some(s) = style {
                if let Some(o) = s.outline {
                    paint_outline(canvas, s, &o, x, y, f.w, f.h, a);
                }
            }
        }
        FragKind::Text { text, font, color, deco, deco_color, ascent, spacing } => {
            if y > clip.bottom() as f32 || y + f.h < clip.y as f32 {
                return;
            }
            let col = color.mul_alpha(a);
            if col.a == 0 {
                return;
            }
            let baseline = roundf(y + ascent) as i32;
            // text-shadow not supported; draw text
            let mut text_ref: &str = text;
            let owned;
            if let Some(s) = style {
                if s.ellipsis && f.w > 0.0 {
                    // truncate to the clip width
                    let maxw = (clip.right() as f32 - x).max(0.0);
                    if font.measure_spaced(text, *spacing) > maxw + 0.5 && maxw > 8.0 {
                        let ell = font.advance('…');
                        let mut acc = 0.0;
                        let mut end = 0;
                        for (i, ch) in text.char_indices() {
                            let w = font.advance(ch) + spacing;
                            if acc + w + ell > maxw {
                                break;
                            }
                            acc += w;
                            end = i + ch.len_utf8();
                        }
                        let mut t = alloc::string::String::from(&text[..end]);
                        t.push('…');
                        owned = t;
                        text_ref = &owned;
                    }
                }
            }
            if let Some(sh) = style.and_then(|s| s.text_shadow) {
                let sc = sh.color.mul_alpha(a);
                if sc.a > 0 {
                    let (sx, sy) = (x + sh.dx, baseline + sh.dy as i32);
                    if sh.blur > 1.0 {
                        let fw = font.measure_spaced(text_ref, *spacing);
                        let (tf, sp) = (*font, *spacing);
                        super::fx::blurred(canvas, sx, y + sh.dy, fw, f.h, sh.blur / 2.0, &mut |cv: &mut Canvas| {
                            webfont::draw(cv, sx, sy, text_ref, tf, sc, sp);
                        });
                    } else {
                        webfont::draw(canvas, sx, sy, text_ref, *font, sc, *spacing);
                    }
                }
            }
            webfont::draw(canvas, x, baseline, text_ref, *font, col, *spacing);
            if *deco != 0 {
                let dc = deco_color.mul_alpha(a);
                let thick = ((font.size / 14.0) as i32).max(1);
                let dstyle = style.map(|s| s.deco_style).unwrap_or(0);
                if deco & 1 != 0 && dstyle != 0 {
                    let uy = baseline + ((font.descent() * 0.45) as i32).max(1);
                    let w = f.w.max(1.0) as i32;
                    match dstyle {
                        1 => {
                            // wavy
                            let amp = (thick + 1).max(2);
                            let mut xx = 0;
                            while xx < w {
                                let ph = (xx / (amp * 2)) % 2;
                                let off = if ph == 0 { (xx % (amp * 2)) / 2 } else { amp - (xx % (amp * 2)) / 2 };
                                canvas.fill_rect_alpha(x as i32 + xx, uy + off - amp / 2, 1, thick, dc);
                                xx += 1;
                            }
                        }
                        2 | 3 => {
                            let dash = if dstyle == 3 { thick } else { thick * 3 + 1 };
                            let mut xx = 0;
                            while xx < w {
                                canvas.fill_rect_alpha(x as i32 + xx, uy, dash.min(w - xx), thick, dc);
                                xx += dash * 2;
                            }
                        }
                        _ => {
                            canvas.fill_rect_alpha(x as i32, uy, w, thick, dc);
                            canvas.fill_rect_alpha(x as i32, uy + thick * 2, w, thick, dc);
                        }
                    }
                } else if deco & 1 != 0 {
                    let uy = baseline + ((font.descent() * 0.45) as i32).max(1);
                    canvas.fill_rect_alpha(x as i32, uy, f.w.max(1.0) as i32, thick, dc);
                }
                if deco & 2 != 0 {
                    let ly = baseline - (font.ascent() * 0.32) as i32;
                    canvas.fill_rect_alpha(x as i32, ly, f.w.max(1.0) as i32, thick, dc);
                }
                if deco & 4 != 0 {
                    let oy = baseline - font.ascent() as i32;
                    canvas.fill_rect_alpha(x as i32, oy, f.w.max(1.0) as i32, thick, dc);
                }
            }
        }
        FragKind::Image { url } => {
            if y > clip.bottom() as f32 || y + f.h < clip.y as f32 || f.w <= 0.0 || f.h <= 0.0 {
                return;
            }
            let fit = style.map(|s| s.object_fit).unwrap_or(ObjectFit::Fill);
            let col = style.map(|s| s.color).unwrap_or(Color::BLACK);
            if cx.images.draw_vector(canvas, super::VectorRef::Url(url), x, y, f.w, f.h, col, a) {
                return;
            }
            match cx.images.get(url) {
                Some(img) => draw_image(canvas, &img, x, y, f.w, f.h, fit, a),
                None => {
                    // placeholder while loading
                    if f.w >= 4.0 && f.h >= 4.0 {
                        canvas.fill_rect_alpha(x as i32, y as i32, f.w as i32, f.h as i32, Color::rgba(0, 0, 0, (12u16 * a as u16 / 255) as u8));
                    }
                }
            }
        }
        FragKind::Control { kind } => paint_control(canvas, kind, f, x, y, cx, a),
        FragKind::Bullet { style: ls, color, size } => {
            let c = color.mul_alpha(a);
            let s = *size;
            match ls {
                ListStyle::Disc => shapes::fill_circle_subpixel(canvas, ((x + s / 2.0) * 16.0) as i32, ((y + s / 2.0) * 16.0) as i32, (s / 2.0 * 16.0) as i32, c),
                ListStyle::Circle => shapes::stroke_circle_subpixel(canvas, ((x + s / 2.0) * 16.0) as i32, ((y + s / 2.0) * 16.0) as i32, (s / 2.0 * 16.0) as i32, 16, c),
                _ => canvas.fill_rect_alpha(x as i32, y as i32, s as i32, s as i32, c),
            }
        }
        FragKind::AbsHolder(_) => {}
    }
}

fn radius_px(s: &Style, w: f32, h: f32) -> i32 {
    let base = w.min(h);
    let r = s.radius.iter().map(|r| r.resolve(Some(base)).unwrap_or(0.0)).fold(0.0f32, f32::max);
    r.min(w / 2.0).min(h / 2.0).max(0.0) as i32
}

fn paint_box_decor(canvas: &mut Canvas, s: &Style, x: f32, y: f32, w: f32, h: f32, cx: &PaintCtx, a: u8) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let (ix, iy, iw, ih) = (floorf(x) as i32, floorf(y) as i32, roundf(w) as i32, roundf(h) as i32);
    let r = radius_px(s, w, h);
    // box-shadow
    if let Some(sh) = &s.shadow {
        if sh.color.a > 0 {
            let sx = ix + sh.dx as i32 - sh.spread as i32;
            let sy = iy + sh.dy as i32 - sh.spread as i32;
            let sw = iw + 2 * sh.spread as i32;
            let shh = ih + 2 * sh.spread as i32;
            let blur = sh.blur.max(0.0) as i32;
            let col = sh.color.mul_alpha(a);
            if blur <= 1 {
                shapes::fill_rounded_rect(canvas, sx, sy, sw, shh, r, col);
            } else {
                // layered approximation of a gaussian blur
                let steps = blur.min(12).max(2);
                for i in 0..steps {
                    let grow = blur * (steps - i) / steps / 2;
                    let alpha = (col.a as i32 * 2 / (steps + 1)).max(1) as u8;
                    shapes::fill_rounded_rect(canvas, sx - grow + blur / 4, sy - grow + blur / 4, sw + 2 * grow - blur / 2, shh + 2 * grow - blur / 2, r + grow, col.with_alpha(alpha / 2 + 1));
                }
            }
        }
    }
    // background color
    let bg = s.bg.mul_alpha(a);
    if bg.a > 0 {
        shapes::fill_rounded_rect(canvas, ix, iy, iw, ih, r, bg);
    }
    // background image
    if let Some(img) = &s.bg_image {
        match img {
            BgImage::Linear { angle, stops, repeating } => paint_linear(canvas, ix, iy, iw, ih, r, *angle, stops, *repeating, a),
            BgImage::Radial { stops, circle, at, size, repeating } => paint_radial(canvas, ix, iy, iw, ih, r, stops, *circle, *at, *size, *repeating, a),
            BgImage::Conic { from, at, stops, repeating } => {
                if !stops.is_empty() {
                    let st = stop_positions(stops);
                    super::fx::paint_conic(canvas, ix, iy, iw, ih, r, *from, *at, &st, *repeating, a);
                }
            }
            BgImage::Url(u) => {
                if let Some(im) = cx.images.get(u) {
                    let (imw, imh) = (im.w as f32, im.h as f32);
                    if imw > 0.0 && imh > 0.0 {
                        // tile size
                        let (tw, th) = match s.bg_size {
                            BgSize::Cover => {
                                let sc = (w / imw).max(h / imh);
                                (imw * sc, imh * sc)
                            }
                            BgSize::Contain => {
                                let sc = (w / imw).min(h / imh);
                                (imw * sc, imh * sc)
                            }
                            BgSize::Auto => (imw, imh),
                            BgSize::Len(lw, lh) => {
                                let a2 = lw.resolve(Some(w));
                                let b2 = lh.resolve(Some(h));
                                match (a2, b2) {
                                    (Some(a2), Some(b2)) => (a2, b2),
                                    (Some(a2), None) => (a2, a2 * imh / imw),
                                    (None, Some(b2)) => (b2 * imw / imh, b2),
                                    _ => (imw, imh),
                                }
                            }
                        };
                        let (tw, th) = (tw.max(1.0), th.max(1.0));
                        // position: percentages align the tile's point with the box's point
                        let pos = |l: Len, free: f32| -> f32 {
                            match l {
                                Len::Pct(p) => free * p / 100.0,
                                Len::Calc(px, pct) => px + free * pct / 100.0,
                                other => other.resolve(Some(free)).unwrap_or(0.0),
                            }
                        };
                        let ox = x + pos(s.bg_pos.0, w - tw);
                        let oy = y + pos(s.bg_pos.1, h - th);
                        canvas.push_clip(Rect::new(ix, iy, iw, ih));
                        let (rx, ry) = s.bg_repeat;
                        let start_x = if rx { ox - ((ox - x) / tw).ceil_f() * tw } else { ox };
                        let start_y = if ry { oy - ((oy - y) / th).ceil_f() * th } else { oy };
                        let mut ty = start_y;
                        let mut guard = 0;
                        while ty < y + h && guard < 600 {
                            let mut tx = start_x;
                            while tx < x + w && guard < 600 {
                                draw_image(canvas, &im, tx, ty, tw, th, ObjectFit::Fill, a);
                                guard += 1;
                                if !rx {
                                    break;
                                }
                                tx += tw;
                            }
                            if !ry {
                                break;
                            }
                            ty += th;
                        }
                        canvas.pop_clip();
                    }
                }
            }
        }
    }
    // borders
    let bw = s.border_w;
    if bw.iter().any(|&b| b > 0.0) {
        let same = bw[0] == bw[1] && bw[1] == bw[2] && bw[2] == bw[3] && s.border_c[0] == s.border_c[1] && s.border_c[1] == s.border_c[2] && s.border_c[2] == s.border_c[3];
        if same && r > 0 {
            let c = s.border_c[0].mul_alpha(a);
            let t = roundf(bw[0]).max(1.0) as i32;
            for i in 0..t.min(8) {
                shapes::stroke_rounded_rect(canvas, ix + i, iy + i, iw - 2 * i, ih - 2 * i, (r - i).max(0), c);
            }
        } else {
            for side in 0..4 {
                let t = bw[side];
                if t <= 0.0 || s.border_s[side] == BorderStyle::None {
                    continue;
                }
                let ti = roundf(t).max(1.0) as i32;
                let mut c = s.border_c[side].mul_alpha(a);
                if c.a == 0 {
                    continue;
                }
                if s.border_s[side] == BorderStyle::Other {
                    // inset/outset/groove/ridge: shade top-left vs bottom-right
                    if side == 0 || side == 3 {
                        c = shade(c, 0.6);
                    }
                }
                let (rx, ry, rw, rh) = match side {
                    0 => (ix, iy, iw, ti),
                    1 => (ix + iw - ti, iy, ti, ih),
                    2 => (ix, iy + ih - ti, iw, ti),
                    _ => (ix, iy, ti, ih),
                };
                match s.border_s[side] {
                    BorderStyle::Dashed | BorderStyle::Dotted => {
                        let dash = if s.border_s[side] == BorderStyle::Dotted { ti } else { (ti * 3).max(4) };
                        if rw >= rh {
                            let mut xx = rx;
                            while xx < rx + rw {
                                canvas.fill_rect_alpha(xx, ry, dash.min(rx + rw - xx), rh, c);
                                xx += dash * 2;
                            }
                        } else {
                            let mut yy = ry;
                            while yy < ry + rh {
                                canvas.fill_rect_alpha(rx, yy, rw, dash.min(ry + rh - yy), c);
                                yy += dash * 2;
                            }
                        }
                    }
                    BorderStyle::Double if ti >= 3 => {
                        let third = (ti / 3).max(1);
                        if rw >= rh {
                            canvas.fill_rect_alpha(rx, ry, rw, third, c);
                            canvas.fill_rect_alpha(rx, ry + rh - third, rw, third, c);
                        } else {
                            canvas.fill_rect_alpha(rx, ry, third, rh, c);
                            canvas.fill_rect_alpha(rx + rw - third, ry, third, rh, c);
                        }
                    }
                    _ => canvas.fill_rect_alpha(rx, ry, rw, rh, c),
                }
            }
        }
    }
}

/// Current time for animated controls; set by the page before painting.
pub static NOW_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn orbyt_kernel_time() -> u64 {
    NOW_MS.load(core::sync::atomic::Ordering::Relaxed)
}

fn shade(c: Color, f: f32) -> Color {
    Color::rgba((c.r as f32 * f) as u8, (c.g as f32 * f) as u8, (c.b as f32 * f) as u8, c.a)
}

fn stop_positions(stops: &[(Color, Option<f32>)]) -> Vec<(Color, f32)> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops.iter().map(|s| s.1).collect();
    if pos[0].is_none() {
        pos[0] = Some(0.0);
    }
    if pos[n - 1].is_none() {
        pos[n - 1] = Some(1.0);
    }
    // monotonic
    let mut last = 0.0f32;
    for p in pos.iter_mut().flatten() {
        if *p < last {
            *p = last;
        }
        last = *p;
    }
    // interpolate gaps
    let mut i = 0;
    while i < n {
        if pos[i].is_none() {
            let start = i - 1;
            let mut end = i;
            while pos[end].is_none() {
                end += 1;
            }
            let a = pos[start].unwrap();
            let b = pos[end].unwrap();
            for k in i..end {
                pos[k] = Some(a + (b - a) * (k - start) as f32 / (end - start) as f32);
            }
            i = end;
        }
        i += 1;
    }
    stops.iter().zip(pos).map(|(s, p)| (s.0, p.unwrap_or(0.0))).collect()
}

fn sample(stops: &[(Color, f32)], t: f32) -> Color {
    if t <= stops[0].1 {
        return stops[0].0;
    }
    for w in stops.windows(2) {
        let (c0, p0) = w[0];
        let (c1, p1) = w[1];
        if t <= p1 {
            let span = (p1 - p0).max(1e-6);
            let k = ((t - p0) / span).clamp(0.0, 1.0);
            let l = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * k) as u8;
            return Color::rgba(l(c0.r, c1.r), l(c0.g, c1.g), l(c0.b, c1.b), l(c0.a, c1.a));
        }
    }
    stops[stops.len() - 1].0
}

fn sin_cos(deg: f32) -> (f32, f32) {
    // small polynomial sin/cos (no libm)
    let mut r = deg * core::f32::consts::PI / 180.0;
    let tau = 2.0 * core::f32::consts::PI;
    r %= tau;
    if r < 0.0 {
        r += tau;
    }
    let s = sin_approx(r);
    let c = sin_approx(r + core::f32::consts::FRAC_PI_2);
    (s, c)
}

fn sin_approx(x: f32) -> f32 {
    let pi = core::f32::consts::PI;
    let tau = 2.0 * pi;
    let mut x = x % tau;
    if x > pi {
        x -= tau;
    }
    // Bhaskara-like parabola with correction
    let y = 4.0 / pi * x - 4.0 / (pi * pi) * x * x.abs();
    0.225 * (y * y.abs() - y) + y
}

#[allow(clippy::too_many_arguments)]
fn paint_linear(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, angle: f32, stops: &[(Color, Option<f32>)], repeating: bool, a: u8) {
    if stops.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let st = stop_positions(stops);
    let (s, c) = sin_cos(angle);
    // gradient line length per CSS spec
    let len = (w as f32 * s).abs() + (h as f32 * c).abs();
    let len = len.max(1.0);
    let cxm = w as f32 / 2.0;
    let cym = h as f32 / 2.0;
    let clip = canvas.clip();
    let y0 = y.max(clip.y);
    let y1 = (y + h).min(clip.bottom());
    let x0 = x.max(clip.x);
    let x1 = (x + w).min(clip.right());
    if y0 >= y1 || x0 >= x1 {
        return;
    }
    let vertical = s.abs() < 0.001;
    let horizontal = c.abs() < 0.001;
    let span_last = st.last().map(|p| p.1).unwrap_or(1.0).max(1e-3);
    let tfix = |t: f32| -> f32 {
        if repeating {
            let first = st[0].1;
            let period = (span_last - first).max(1e-3);
            let mut u = (t - first) % period;
            if u < 0.0 {
                u += period;
            }
            first + u
        } else {
            t
        }
    };
    for py in y0..y1 {
        let dy = (py - y) as f32 + 0.5 - cym;
        if vertical {
            // dy along direction: angle 180 → top to bottom, 0 → bottom to top
            let t = tfix((-dy * c) / len + 0.5);
            let col = sample(&st, t).mul_alpha(a);
            row_fill(canvas, x, y, w, h, radius, py, x0, x1, col);
            continue;
        }
        let mut px = x0;
        while px < x1 {
            let dx = (px - x) as f32 + 0.5 - cxm;
            let t = tfix((dx * s - dy * c) / len + 0.5);
            let col = sample(&st, t).mul_alpha(a);
            if horizontal {
                // constant per column: draw a column chunk for this row only
                if inside_round(x, y, w, h, radius, px, py) {
                    canvas.blend_pixel(px, py, col, 255);
                }
            } else if inside_round(x, y, w, h, radius, px, py) {
                canvas.blend_pixel(px, py, col, 255);
            }
            px += 1;
        }
    }
}

fn row_fill(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, py: i32, x0: i32, x1: i32, col: Color) {
    if radius <= 0 {
        canvas.fill_rect_alpha(x0, py, x1 - x0, 1, col);
        return;
    }
    let mut inset = 0;
    let ry = py - y;
    let from_bottom = y + h - 1 - py;
    let d = if ry < radius { radius - ry } else if from_bottom < radius { radius - from_bottom } else { 0 };
    if d > 0 {
        let r = radius as f32;
        let dd = d as f32 - 0.5;
        let k = r - (r * r - dd * dd).max(0.0).sqrt_approx();
        inset = k as i32;
    }
    let a = x0.max(x + inset);
    let b = x1.min(x + w - inset);
    if b > a {
        canvas.fill_rect_alpha(a, py, b - a, 1, col);
    }
}

trait SqrtApprox {
    fn sqrt_approx(self) -> f32;
}

impl SqrtApprox for f32 {
    fn sqrt_approx(self) -> f32 {
        if self <= 0.0 {
            return 0.0;
        }
        let mut g = self.max(1.0);
        for _ in 0..8 {
            g = 0.5 * (g + self / g);
        }
        g
    }
}

fn inside_round(x: i32, y: i32, w: i32, h: i32, r: i32, px: i32, py: i32) -> bool {
    if r <= 0 {
        return true;
    }
    let lx = px - x;
    let ly = py - y;
    let cx = if lx < r { r } else if lx >= w - r { w - r - 1 } else { return true };
    let cy = if ly < r { r } else if ly >= h - r { h - r - 1 } else { return true };
    let dx = lx - cx;
    let dy = ly - cy;
    dx * dx + dy * dy <= r * r
}

#[allow(clippy::too_many_arguments)]
fn paint_radial(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, stops: &[(Color, Option<f32>)], circle: bool, at: (f32, f32), size: RadSize, repeating: bool, a: u8) {
    if stops.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let st = stop_positions(stops);
    let clip = canvas.clip();
    let y0 = y.max(clip.y);
    let y1 = (y + h).min(clip.bottom());
    let x0 = x.max(clip.x);
    let x1 = (x + w).min(clip.right());
    let cxm = w as f32 * at.0;
    let cym = h as f32 * at.1;
    let (l, r, t, b) = (cxm.abs(), (w as f32 - cxm).abs(), cym.abs(), (h as f32 - cym).abs());
    let (side_x_c, side_y_c) = (l.min(r), t.min(b));
    let (side_x_f, side_y_f) = (l.max(r), t.max(b));
    let (rx, ry) = match size {
        RadSize::Px(a2, b2) => (a2, if circle { a2 } else { b2 }),
        RadSize::ClosestSide => {
            if circle {
                let m = side_x_c.min(side_y_c);
                (m, m)
            } else {
                (side_x_c, side_y_c)
            }
        }
        RadSize::FarthestSide => {
            if circle {
                let m = side_x_f.max(side_y_f);
                (m, m)
            } else {
                (side_x_f, side_y_f)
            }
        }
        RadSize::ClosestCorner => {
            let d = super::fx::sqrt(side_x_c * side_x_c + side_y_c * side_y_c);
            if circle {
                (d, d)
            } else {
                (side_x_c * 1.414, side_y_c * 1.414)
            }
        }
        RadSize::FarthestCorner => {
            let d = super::fx::sqrt(side_x_f * side_x_f + side_y_f * side_y_f);
            if circle {
                (d, d)
            } else {
                (side_x_f * 1.414, side_y_f * 1.414)
            }
        }
    };
    let (rx, ry) = (rx.max(0.5), ry.max(0.5));
    let first = st[0].1;
    let last = st[st.len() - 1].1.max(first + 1e-3);
    let mut py = y0;
    while py < y1 {
        let mut px = x0;
        while px < x1 {
            let dx = ((px - x) as f32 + 0.5 - cxm) / rx;
            let dy = ((py - y) as f32 + 0.5 - cym) / ry;
            let mut tt = (dx * dx + dy * dy).sqrt_approx();
            if repeating {
                let period = last - first;
                tt = first + ((tt - first) % period + period) % period;
            }
            let col = sample(&st, tt).mul_alpha(a);
            if radius > 0 && !inside_round(x, y, w, h, radius, px, py) {
                px += 1;
                continue;
            }
            canvas.blend_pixel(px, py, col, 255);
            px += 1;
        }
        py += 1;
    }
}

trait CeilF {
    fn ceil_f(self) -> f32;
}

impl CeilF for f32 {
    fn ceil_f(self) -> f32 {
        let t = self as i32 as f32;
        if t < self {
            t + 1.0
        } else {
            t
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_outline(canvas: &mut Canvas, s: &Style, o: &Outline, x: f32, y: f32, w: f32, h: f32, a: u8) {
    let c = o.color.mul_alpha(a);
    if c.a == 0 || o.width <= 0.0 {
        return;
    }
    let t = roundf(o.width).max(1.0) as i32;
    let off = roundf(o.offset) as i32;
    let ox = x as i32 - off - t;
    let oy = y as i32 - off - t;
    let ow = w as i32 + 2 * (off + t);
    let oh = h as i32 + 2 * (off + t);
    let r = radius_px(s, w, h);
    if r > 0 {
        for i in 0..t.min(8) {
            shapes::stroke_rounded_rect(canvas, ox + i, oy + i, ow - 2 * i, oh - 2 * i, (r + off + t - i).max(0), c);
        }
        return;
    }
    let dash = match o.style {
        BorderStyle::Dotted => t,
        BorderStyle::Dashed => (t * 3).max(4),
        _ => 0,
    };
    let sides = [(ox, oy, ow, t), (ox, oy + oh - t, ow, t), (ox, oy, t, oh), (ox + ow - t, oy, t, oh)];
    for (sx, sy, sw, sh) in sides {
        if dash == 0 {
            canvas.fill_rect_alpha(sx, sy, sw, sh, c);
        } else if sw >= sh {
            let mut xx = sx;
            while xx < sx + sw {
                canvas.fill_rect_alpha(xx, sy, dash.min(sx + sw - xx), sh, c);
                xx += dash * 2;
            }
        } else {
            let mut yy = sy;
            while yy < sy + sh {
                canvas.fill_rect_alpha(sx, yy, sw, dash.min(sy + sh - yy), c);
                yy += dash * 2;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_image(canvas: &mut Canvas, img: &LoadedImage, x: f32, y: f32, w: f32, h: f32, fit: ObjectFit, a: u8) {
    let iw = img.w as f32;
    let ih = img.h as f32;
    if iw <= 0.0 || ih <= 0.0 {
        return;
    }
    let (dx, dy, dw, dh, src) = match fit {
        ObjectFit::Fill => (x, y, w, h, (0, 0, img.w as i32, img.h as i32)),
        ObjectFit::Contain | ObjectFit::ScaleDown => {
            let mut sc = (w / iw).min(h / ih);
            if fit == ObjectFit::ScaleDown {
                sc = sc.min(1.0);
            }
            let dw = iw * sc;
            let dh = ih * sc;
            (x + (w - dw) / 2.0, y + (h - dh) / 2.0, dw, dh, (0, 0, img.w as i32, img.h as i32))
        }
        ObjectFit::Cover => {
            let sc = (w / iw).max(h / ih);
            let sw = w / sc;
            let sh = h / sc;
            let sx = (iw - sw) / 2.0;
            let sy = (ih - sh) / 2.0;
            (x, y, w, h, (sx as i32, sy as i32, sw.max(1.0) as i32, sh.max(1.0) as i32))
        }
        ObjectFit::None => {
            let sw = w.min(iw);
            let sh = h.min(ih);
            (x + (w - sw) / 2.0, y + (h - sh) / 2.0, sw, sh, (((iw - sw) / 2.0) as i32, ((ih - sh) / 2.0) as i32, sw as i32, sh as i32))
        }
    };
    canvas.blit_rgba_scaled(dx as i32, dy as i32, roundf(dw).max(1.0) as i32, roundf(dh).max(1.0) as i32, img.w as i32, img.h as i32, img.rgba, src, a);
}

fn paint_control(canvas: &mut Canvas, kind: &Control, f: &Frag, x: f32, y: f32, cx: &PaintCtx, a: u8) {
    let s = match f.style.as_deref() {
        Some(s) => s,
        None => return,
    };
    let font = webfont::select(s.font_family, s.font_size, s.font_weight, s.italic);
    let (ix, iy, iw, ih) = (x as i32, y as i32, f.w as i32, f.h as i32);
    let color = s.color.mul_alpha(a);
    let base = (y + (f.h - (font.ascent() + font.descent())) / 2.0 + font.ascent()) as i32;
    let focused = f.node.is_some() && f.node == cx.focused;
    match kind {
        Control::Text { value, placeholder, password } => {
            let live = f.node.and_then(|n| (cx.input_values)(n));
            let v = live.as_deref().unwrap_or(value);
            canvas.push_clip(Rect::new(ix, iy, iw.max(0), ih.max(0)));
            let shown: alloc::string::String = if *password { v.chars().map(|_| '•').collect() } else { alloc::string::String::from(v) };
            let mut tx = x;
            let tw = font.measure(&shown);
            if tw > f.w - 4.0 {
                tx = x + f.w - 4.0 - tw;
            }
            if shown.is_empty() {
                if !placeholder.is_empty() {
                    webfont::draw(canvas, x, base, placeholder, font, Color::rgba(117, 117, 117, a), 0.0);
                }
            } else {
                webfont::draw(canvas, tx, base, &shown, font, color, 0.0);
            }
            if focused && cx.caret_on {
                let cxp = (tx + if shown.is_empty() { 0.0 } else { tw }) as i32;
                canvas.fill_rect(cxp + 1, base - font.ascent() as i32, 1, (font.ascent() + font.descent()) as i32, color);
            }
            canvas.pop_clip();
        }
        Control::TextArea { value, placeholder } => {
            let live = f.node.and_then(|n| (cx.input_values)(n));
            let v = live.as_deref().unwrap_or(value);
            canvas.push_clip(Rect::new(ix, iy, iw.max(0), ih.max(0)));
            let lh = font.normal_line_height();
            let mut ly = y + font.ascent();
            if v.is_empty() {
                webfont::draw(canvas, x, ly as i32, placeholder, font, Color::rgba(117, 117, 117, a), 0.0);
            }
            let mut last_end = x;
            for line in v.split('\n') {
                last_end = webfont::draw(canvas, x, ly as i32, line, font, color, 0.0);
                ly += lh;
            }
            if focused && cx.caret_on {
                canvas.fill_rect(last_end as i32 + 1, (ly - lh - font.ascent()) as i32, 1, (font.ascent() + font.descent()) as i32, color);
            }
            canvas.pop_clip();
        }
        Control::Check { checked, radio } => {
            let sz = iw.min(ih).max(8);
            if *radio {
                let c = Color::rgba(118, 118, 118, a);
                shapes::stroke_circle_subpixel(canvas, (ix * 16) + sz * 8, (iy * 16) + sz * 8, sz * 8 - 8, 16, c);
                if *checked {
                    shapes::fill_circle_subpixel(canvas, (ix * 16) + sz * 8, (iy * 16) + sz * 8, sz * 4, s.accent.unwrap_or(Color::rgb(16, 108, 255)).mul_alpha(a));
                }
            } else if *checked {
                shapes::fill_rounded_rect(canvas, ix, iy, sz, sz, 2, s.accent.unwrap_or(Color::rgb(16, 108, 255)).mul_alpha(a));
                let w = Color::rgba(255, 255, 255, a);
                shapes::draw_line_aa(canvas, ix + sz / 5, iy + sz / 2, ix + sz * 2 / 5, iy + sz * 3 / 4, 28, w);
                shapes::draw_line_aa(canvas, ix + sz * 2 / 5, iy + sz * 3 / 4, ix + sz * 4 / 5, iy + sz / 4, 28, w);
            } else {
                shapes::fill_rounded_rect(canvas, ix, iy, sz, sz, 2, Color::rgba(255, 255, 255, a));
                shapes::stroke_rounded_rect(canvas, ix, iy, sz, sz, 2, Color::rgba(118, 118, 118, a));
            }
        }
        Control::Select { label } => {
            canvas.push_clip(Rect::new(ix, iy, iw.max(0), ih.max(0)));
            webfont::draw(canvas, x + 2.0, base, label, font, color, 0.0);
            canvas.pop_clip();
            // chevron
            let ax = ix + iw - 12;
            let ay = iy + ih / 2 - 2;
            let c = color;
            shapes::draw_line_aa(canvas, ax, ay, ax + 4, ay + 4, 20, c);
            shapes::draw_line_aa(canvas, ax + 4, ay + 4, ax + 8, ay, 20, c);
        }
        Control::Button { label } => {
            let tw = font.measure(label);
            webfont::draw(canvas, x + (f.w - tw) / 2.0, base, label, font, color, 0.0);
        }
        Control::Range { min, max, value } => {
            let live = f.node.and_then(|n| (cx.input_values)(n)).and_then(|v| v.trim().parse::<f32>().ok());
            let v = live.unwrap_or(*value);
            let frac = if max > min { ((v - min) / (max - min)).clamp(0.0, 1.0) } else { 0.5 };
            let acc = s.accent.unwrap_or(Color::rgb(16, 108, 255)).mul_alpha(a);
            let cy = iy + ih / 2;
            let knob = 8.min(ih / 2 + 1).max(5);
            let track_x = ix + knob;
            let track_w = (iw - 2 * knob).max(1);
            let kx = track_x + (track_w as f32 * frac) as i32;
            shapes::fill_rounded_rect(canvas, track_x, cy - 2, track_w, 4, 2, Color::rgba(200, 200, 205, a));
            shapes::fill_rounded_rect(canvas, track_x, cy - 2, (kx - track_x).max(0), 4, 2, acc);
            shapes::fill_circle_aa(canvas, kx, cy, knob, acc);
            shapes::fill_circle_aa(canvas, kx, cy, (knob - 3).max(1), Color::rgba(255, 255, 255, a));
        }
        Control::Progress { frac } => {
            let acc = s.accent.unwrap_or(Color::rgb(16, 108, 255)).mul_alpha(a);
            let r = (ih / 2).min(6);
            if s.bg.a == 0 {
                shapes::fill_rounded_rect(canvas, ix, iy, iw, ih, r, Color::rgba(226, 226, 230, a));
            }
            match frac {
                Some(fr) => {
                    let fw = (iw as f32 * fr) as i32;
                    if fw > 0 {
                        shapes::fill_rounded_rect(canvas, ix, iy, fw.max(r * 2).min(iw), ih, r, acc);
                    }
                }
                None => {
                    // indeterminate: a moving segment
                    let t = (orbyt_kernel_time() / 12 % (iw.max(1) as u64 * 2)) as i32;
                    let seg = (iw / 3).max(8);
                    let sx = ix + t - seg;
                    canvas.push_clip(Rect::new(ix, iy, iw, ih));
                    shapes::fill_rounded_rect(canvas, sx, iy, seg, ih, r, acc);
                    canvas.pop_clip();
                }
            }
        }
        Control::Meter { frac, level } => {
            let col = match level {
                0 => Color::rgba(16, 163, 74, a),
                1 => Color::rgba(234, 179, 8, a),
                _ => Color::rgba(220, 38, 38, a),
            };
            let r = (ih / 2).min(6);
            shapes::fill_rounded_rect(canvas, ix, iy, iw, ih, r, Color::rgba(226, 226, 230, a));
            let fw = (iw as f32 * frac.clamp(0.0, 1.0)) as i32;
            if fw > 0 {
                shapes::fill_rounded_rect(canvas, ix, iy, fw.max(r * 2).min(iw), ih, r, col);
            }
        }
        Control::ColorWell { color } => {
            let live = f.node.and_then(|n| (cx.input_values)(n)).and_then(|v| super::css::parse_color(v.trim()));
            let c = live.unwrap_or(*color).with_alpha(a);
            shapes::fill_rounded_rect(canvas, ix + 3, iy + 3, (iw - 6).max(1), (ih - 6).max(1), 2, c);
            shapes::stroke_rounded_rect(canvas, ix + 3, iy + 3, (iw - 6).max(1), (ih - 6).max(1), 2, Color::rgba(118, 118, 118, a));
        }
        Control::Audio => {
            let r = (ih / 2).min(27);
            shapes::fill_rounded_rect(canvas, ix, iy, iw, ih, r, Color::rgba(241, 243, 244, a));
            let cy = iy + ih / 2;
            let fg = Color::rgba(32, 33, 36, a);
            // play triangle
            for k in 0..10 {
                canvas.fill_rect_alpha(ix + 20 + k, cy - (10 - k) / 2 - 1, 1, (10 - k) + 2, fg);
            }
            webfont::draw(canvas, (ix + 42) as f32, cy + 5, "0:00 / 0:00", font, fg, 0.0);
            let tx = ix + 130;
            let tw = (iw - 170).max(10);
            shapes::fill_rounded_rect(canvas, tx, cy - 2, tw, 4, 2, Color::rgba(160, 160, 165, a));
            shapes::fill_circle_aa(canvas, tx, cy, 5, fg);
        }
        Control::File { label } => {
            let bw = font.measure("Seleccionar archivo") + 14.0;
            shapes::fill_rounded_rect(canvas, ix, iy, bw as i32, ih, 3, Color::rgba(239, 239, 239, a));
            shapes::stroke_rounded_rect(canvas, ix, iy, bw as i32, ih, 3, Color::rgba(118, 118, 118, a));
            webfont::draw(canvas, x + 7.0, base, "Seleccionar archivo", font, color, 0.0);
            canvas.push_clip(Rect::new(ix, iy, iw.max(0), ih.max(0)));
            webfont::draw(canvas, x + bw + 6.0, base, label, font, color, 0.0);
            canvas.pop_clip();
        }
        Control::Video | Control::Frame | Control::Canvas => {
            if matches!(kind, Control::Video) {
                canvas.fill_rect_alpha(ix, iy, iw, ih, Color::rgba(10, 12, 18, a));
                let vo = f.node.and_then(|n| cx.images.video_info(n));
                let playing = vo.as_ref().map(|v| v.playing).unwrap_or(false);
                let muted = vo.as_ref().map(|v| v.muted).unwrap_or(false);
                let pos_ms = vo.as_ref().map(|v| v.pos_ms).unwrap_or(0);
                let dur_ms = vo.as_ref().map(|v| v.dur_ms.max(1)).unwrap_or(60_000);

                if let Some(ref info) = vo {
                    if let Some(ref img) = info.frame.as_ref().or(info.poster.as_ref()) {
                        let sw = img.w.max(1) as i32;
                        let sh = img.h.max(1) as i32;
                        canvas.blit_rgba_scaled(ix, iy, iw, ih, sw, sh, img.rgba, (0, 0, sw, sh), a);
                    }
                }

                if let Some(msg) = vo.as_ref().and_then(|v| v.status) {
                    let (tw, _) = orbyt_gfx::font::measure_text(msg, orbyt_gfx::font::FontStyle::Ui12);
                    let bx = ix + (iw - tw) / 2 - 10;
                    let byy = iy + 14;
                    shapes::fill_rounded_rect(canvas, bx, byy, tw + 20, 24, 12, Color::rgba(0, 0, 0, ((170u16 * a as u16) / 255) as u8));
                    orbyt_gfx::font::draw_text(canvas, bx + 10, byy + 6, msg, orbyt_gfx::font::FontStyle::Ui12, Color::rgba(240, 242, 248, a));
                }
                if !playing {
                    canvas.fill_rect_alpha(ix, iy, iw, ih, Color::rgba(0, 0, 0, ((80u16 * a as u16) / 255) as u8));
                    let cxp = ix + iw / 2;
                    let cyp = iy + ih / 2 - 8;
                    shapes::fill_circle_aa(canvas, cxp, cyp, 24, Color::rgba(255, 255, 255, ((75u16 * a as u16) / 255) as u8));
                    shapes::stroke_circle_subpixel(canvas, cxp * 16 + 8, cyp * 16 + 8, 24 * 16, 12, Color::rgba(255, 255, 255, ((190u16 * a as u16) / 255) as u8));
                    for i in 0..16 {
                        canvas.fill_rect_alpha(cxp - 5 + i / 2, cyp - 8 + i / 2, 1, 16 - i, Color::rgba(255, 255, 255, a));
                    }
                }

                if iw >= 120 && ih >= 72 {
                    let bar_h = 34;
                    let by = iy + ih - bar_h;
                    canvas.fill_rect_alpha(ix, by, iw, bar_h, Color::rgba(14, 16, 24, ((215u16 * a as u16) / 255) as u8));
                    // Play / Pause glyph
                    let px = ix + 14;
                    let py = by + bar_h / 2;
                    if playing {
                        canvas.fill_rect_alpha(px, py - 6, 4, 12, Color::rgba(255, 255, 255, a));
                        canvas.fill_rect_alpha(px + 7, py - 6, 4, 12, Color::rgba(255, 255, 255, a));
                    } else {
                        for i in 0..12 {
                            canvas.fill_rect_alpha(px + i / 2, py - 6 + i / 2, 1, 12 - i, Color::rgba(255, 255, 255, a));
                        }
                    }

                    // Seekbar
                    let track_x = ix + 40;
                    let right_pad = if iw >= 240 { 132 } else { 52 };
                    let track_w = (iw - 40 - right_pad).max(30);
                    let ty = by + bar_h / 2 - 2;
                    shapes::fill_rounded_rect(canvas, track_x, ty, track_w, 4, 2, Color::rgba(255, 255, 255, ((72u16 * a as u16) / 255) as u8));
                    let prog_w = (((pos_ms.min(dur_ms) as i64) * track_w as i64) / dur_ms.max(1) as i64).clamp(0, (track_w as i64).max(0)) as i32;
                    if prog_w > 0 {
                        shapes::fill_rounded_rect(canvas, track_x, ty, prog_w, 4, 2, Color::rgba(239, 68, 68, a));
                    }
                    shapes::fill_circle_aa(canvas, (track_x + prog_w).clamp(track_x + 4, (track_x + track_w).max(track_x + 4)), ty + 2, 5, Color::rgba(255, 255, 255, a));

                    if iw >= 240 {
                        let ps = pos_ms / 1000;
                        let ds = dur_ms / 1000;
                        let tstr = alloc::format!("{:02}:{:02}/{:02}:{:02}", ps / 60, ps % 60, ds / 60, ds % 60);
                        orbyt_gfx::font::draw_text(canvas, track_x + track_w + 10, by + 10, &tstr, orbyt_gfx::font::FontStyle::Ui12, Color::rgba(232, 236, 245, a));
                    }

                    let mut_r = Rect::new(ix + iw - 44, by + 6, 36, 22);
                    shapes::fill_rounded_rect(
                        canvas,
                        mut_r.x,
                        mut_r.y,
                        mut_r.w,
                        mut_r.h,
                        5,
                        if muted { Color::rgba(239, 68, 68, 175) } else { Color::rgba(255, 255, 255, 36) },
                    );
                    orbyt_gfx::font::draw_text(
                        canvas,
                        mut_r.x + 6,
                        mut_r.y + 4,
                        if muted { "Mute" } else { "Vol" },
                        orbyt_gfx::font::FontStyle::Ui12,
                        Color::rgba(255, 255, 255, a),
                    );
                }
            } else if matches!(kind, Control::Frame) {
                canvas.fill_rect_alpha(ix, iy, iw, ih, Color::rgba(245, 245, 245, a));
            }
        }
        Control::Svg => {
            if let Some(n) = f.node {
                cx.images.draw_vector(canvas, super::VectorRef::Node(n), x, y, f.w, f.h, s.color, a);
            }
        }
    }
}
