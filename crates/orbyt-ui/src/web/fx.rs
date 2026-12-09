//! Visual effects for the web engine: CSS `filter`, `backdrop-filter`, 2D `transform`
//! (rotate / scale / skew / matrix), `mix-blend-mode`, blurred text shadows and conic gradients.
//!
//! Effects work on a *layer*: the region an element paints into is snapshotted before the
//! element is painted, the pixels the element changed become a premultiplied RGBA layer, the
//! canvas is restored and the processed layer is composited back.

use alloc::vec;
use alloc::vec::Vec;
use orbyt_gfx::{Canvas, Color, Rect};

// ───────────────────────────── math (no libm) ─────────────────────────────

pub const PI: f32 = core::f32::consts::PI;

pub fn sqrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    // bit-trick initial guess + Newton
    let mut g = f32::from_bits((x.to_bits() >> 1) + 0x1FBD_1DF5);
    for _ in 0..3 {
        g = 0.5 * (g + x / g);
    }
    g
}

pub fn sin(x: f32) -> f32 {
    let tau = 2.0 * PI;
    let mut x = x % tau;
    if x > PI {
        x -= tau;
    } else if x < -PI {
        x += tau;
    }
    let y = 4.0 / PI * x - 4.0 / (PI * PI) * x * x.abs();
    0.225 * (y * y.abs() - y) + y
}

pub fn cos(x: f32) -> f32 {
    sin(x + PI / 2.0)
}

pub fn atan2(y: f32, x: f32) -> f32 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let ax = x.abs();
    let ay = y.abs();
    let (mn, mx) = if ax < ay { (ax, ay) } else { (ay, ax) };
    let a = mn / mx;
    let s = a * a;
    let mut r = ((-0.046_496_47 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if ay > ax {
        r = PI / 2.0 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

pub fn deg(d: f32) -> f32 {
    d * PI / 180.0
}

// ───────────────────────────── types ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DropShadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Filter {
    Gray(f32),
    Sepia(f32),
    Invert(f32),
    Bright(f32),
    Contrast(f32),
    Saturate(f32),
    Hue(f32),
    Opacity(f32),
    Blur(f32),
    Drop(DropShadow),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Blend {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    Exclusion,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
}

impl Blend {
    pub fn parse(v: &str) -> Blend {
        match v.trim() {
            "multiply" => Blend::Multiply,
            "screen" => Blend::Screen,
            "overlay" => Blend::Overlay,
            "darken" => Blend::Darken,
            "lighten" => Blend::Lighten,
            "difference" => Blend::Difference,
            "exclusion" => Blend::Exclusion,
            "color-dodge" => Blend::ColorDodge,
            "color-burn" => Blend::ColorBurn,
            "hard-light" => Blend::HardLight,
            "soft-light" => Blend::SoftLight,
            _ => Blend::Normal,
        }
    }
}

/// A transform-origin component.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Org {
    Pct(f32),
    Px(f32),
}

/// 2D affine matrix in CSS order: x' = a x + c y + e, y' = b x + d y + f.
pub type Mat = [f32; 6];
pub const IDENT: Mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub fn mul(m: &Mat, n: &Mat) -> Mat {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

pub fn is_ident(m: &Mat) -> bool {
    (m[0] - 1.0).abs() < 1e-4 && m[1].abs() < 1e-4 && m[2].abs() < 1e-4 && (m[3] - 1.0).abs() < 1e-4 && m[4].abs() < 0.01 && m[5].abs() < 0.01
}

pub fn rotate(rad: f32) -> Mat {
    let (s, c) = (sin(rad), cos(rad));
    [c, s, -s, c, 0.0, 0.0]
}

pub fn scale(sx: f32, sy: f32) -> Mat {
    [sx, 0.0, 0.0, sy, 0.0, 0.0]
}

pub fn skew(ax: f32, ay: f32) -> Mat {
    let t = |a: f32| {
        let c = cos(a);
        if c.abs() < 1e-4 {
            0.0
        } else {
            sin(a) / c
        }
    };
    [1.0, t(ay), t(ax), 1.0, 0.0, 0.0]
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fx {
    pub filter: Vec<Filter>,
    pub backdrop: Vec<Filter>,
    /// `transform` matrix (translation parts are handled by layout, except inside matrices).
    pub transform: Mat,
    /// Individual `rotate` / `scale` properties.
    pub rotate: f32,
    pub scale: (f32, f32),
    pub origin: (Org, Org),
    pub blend: Blend,
}

impl Default for Fx {
    fn default() -> Self {
        Fx {
            filter: Vec::new(),
            backdrop: Vec::new(),
            transform: IDENT,
            rotate: 0.0,
            scale: (1.0, 1.0),
            origin: (Org::Pct(0.5), Org::Pct(0.5)),
            blend: Blend::Normal,
        }
    }
}

impl Fx {
    pub fn matrix(&self) -> Mat {
        let mut m = IDENT;
        if self.rotate != 0.0 {
            m = mul(&m, &rotate(self.rotate));
        }
        if self.scale != (1.0, 1.0) {
            m = mul(&m, &scale(self.scale.0, self.scale.1));
        }
        mul(&m, &self.transform)
    }

    /// Whether painting needs a layer (anything beyond backdrop work).
    pub fn needs_layer(&self) -> bool {
        !self.filter.is_empty() || self.blend != Blend::Normal || !is_ident(&self.matrix())
    }

    pub fn is_noop(&self) -> bool {
        self.backdrop.is_empty() && !self.needs_layer()
    }

    /// Extra pixels around the box the effect can reach.
    pub fn pad(&self, w: f32, h: f32) -> i32 {
        let mut p = 2.0f32;
        for f in &self.filter {
            match f {
                Filter::Blur(r) => p += r * 3.0,
                Filter::Drop(d) => p += d.blur * 3.0 + d.dx.abs().max(d.dy.abs()),
                _ => {}
            }
        }
        let m = self.matrix();
        if !is_ident(&m) {
            p += w.max(h) * (m[0].abs() + m[1].abs() + m[2].abs() + m[3].abs()).max(1.0);
        }
        p.min(1600.0) as i32
    }
}

// ───────────────────────────── color filters ─────────────────────────────

fn clamp8(v: f32) -> f32 {
    v.clamp(0.0, 255.0)
}

/// Applies the colour part of a filter chain to an un-premultiplied colour.
pub fn filter_color(c: [f32; 4], filters: &[Filter]) -> [f32; 4] {
    let [mut r, mut g, mut b, mut a] = c;
    for f in filters {
        match *f {
            Filter::Gray(k) => {
                let k = k.clamp(0.0, 1.0);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r += (l - r) * k;
                g += (l - g) * k;
                b += (l - b) * k;
            }
            Filter::Sepia(k) => {
                let k = k.clamp(0.0, 1.0);
                let nr = 0.393 * r + 0.769 * g + 0.189 * b;
                let ng = 0.349 * r + 0.686 * g + 0.168 * b;
                let nb = 0.272 * r + 0.534 * g + 0.131 * b;
                r += (clamp8(nr) - r) * k;
                g += (clamp8(ng) - g) * k;
                b += (clamp8(nb) - b) * k;
            }
            Filter::Invert(k) => {
                let k = k.clamp(0.0, 1.0);
                r += (255.0 - 2.0 * r) * k;
                g += (255.0 - 2.0 * g) * k;
                b += (255.0 - 2.0 * b) * k;
            }
            Filter::Bright(k) => {
                r = clamp8(r * k);
                g = clamp8(g * k);
                b = clamp8(b * k);
            }
            Filter::Contrast(k) => {
                r = clamp8((r - 127.5) * k + 127.5);
                g = clamp8((g - 127.5) * k + 127.5);
                b = clamp8((b - 127.5) * k + 127.5);
            }
            Filter::Saturate(k) => {
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = clamp8(l + (r - l) * k);
                g = clamp8(l + (g - l) * k);
                b = clamp8(l + (b - l) * k);
            }
            Filter::Hue(rad) => {
                let (s, cs) = (sin(rad), cos(rad));
                let m = [
                    0.213 + cs * 0.787 - s * 0.213,
                    0.715 - cs * 0.715 - s * 0.715,
                    0.072 - cs * 0.072 + s * 0.928,
                    0.213 - cs * 0.213 + s * 0.143,
                    0.715 + cs * 0.285 + s * 0.140,
                    0.072 - cs * 0.072 - s * 0.283,
                    0.213 - cs * 0.213 - s * 0.787,
                    0.715 - cs * 0.715 + s * 0.715,
                    0.072 + cs * 0.928 + s * 0.072,
                ];
                let (or, og, ob) = (r, g, b);
                r = clamp8(m[0] * or + m[1] * og + m[2] * ob);
                g = clamp8(m[3] * or + m[4] * og + m[5] * ob);
                b = clamp8(m[6] * or + m[7] * og + m[8] * ob);
            }
            Filter::Opacity(k) => a *= k.clamp(0.0, 1.0),
            Filter::Blur(_) | Filter::Drop(_) => {}
        }
    }
    [r, g, b, a]
}

/// Filters a CSS colour (used for cheap cases such as solid colours).
pub fn filter_css_color(c: Color, filters: &[Filter]) -> Color {
    let o = filter_color([c.r as f32, c.g as f32, c.b as f32, c.a as f32], filters);
    Color::rgba(o[0] as u8, o[1] as u8, o[2] as u8, o[3] as u8)
}

// ───────────────────────────── layer buffers ─────────────────────────────

/// Premultiplied RGBA float layer.
struct Buf {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Buf {
    fn new(w: usize, h: usize) -> Buf {
        Buf { w, h, px: vec![[0.0; 4]; w * h] }
    }

    fn sample(&self, x: f32, y: f32) -> [f32; 4] {
        // bilinear, premultiplied; outside = transparent
        let fx = x - 0.5;
        let fy = y - 0.5;
        let x0 = floor(fx);
        let y0 = floor(fy);
        let tx = fx - x0;
        let ty = fy - y0;
        let (x0, y0) = (x0 as i32, y0 as i32);
        let get = |xx: i32, yy: i32| -> [f32; 4] {
            if xx < 0 || yy < 0 || xx >= self.w as i32 || yy >= self.h as i32 {
                [0.0; 4]
            } else {
                self.px[yy as usize * self.w + xx as usize]
            }
        };
        let p00 = get(x0, y0);
        let p10 = get(x0 + 1, y0);
        let p01 = get(x0, y0 + 1);
        let p11 = get(x0 + 1, y0 + 1);
        let mut o = [0.0f32; 4];
        for k in 0..4 {
            let top = p00[k] + (p10[k] - p00[k]) * tx;
            let bot = p01[k] + (p11[k] - p01[k]) * tx;
            o[k] = top + (bot - top) * ty;
        }
        o
    }

    /// Three box-blur passes approximate a gaussian of std-dev `sigma`.
    fn blur(&mut self, sigma: f32) {
        if sigma < 0.5 || self.w == 0 || self.h == 0 {
            return;
        }
        let r = ((sigma * 1.73) as usize).max(1).min(80);
        for _ in 0..3 {
            self.box_h(r);
            self.box_v(r);
        }
    }

    fn box_h(&mut self, r: usize) {
        let (w, h) = (self.w, self.h);
        let mut line = vec![[0.0f32; 4]; w];
        let norm = 1.0 / (2 * r + 1) as f32;
        for y in 0..h {
            let row = &self.px[y * w..(y + 1) * w];
            let mut acc = [0.0f32; 4];
            for i in 0..=r.min(w - 1) {
                for k in 0..4 {
                    acc[k] += row[i][k];
                }
            }
            for x in 0..w {
                for k in 0..4 {
                    line[x][k] = acc[k] * norm;
                }
                let add = x + r + 1;
                if add < w {
                    for k in 0..4 {
                        acc[k] += row[add][k];
                    }
                }
                if x >= r {
                    let sub = x - r;
                    for k in 0..4 {
                        acc[k] -= row[sub][k];
                    }
                }
            }
            self.px[y * w..(y + 1) * w].copy_from_slice(&line);
        }
    }

    fn box_v(&mut self, r: usize) {
        let (w, h) = (self.w, self.h);
        let mut col = vec![[0.0f32; 4]; h];
        let norm = 1.0 / (2 * r + 1) as f32;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for i in 0..=r.min(h - 1) {
                for k in 0..4 {
                    acc[k] += self.px[i * w + x][k];
                }
            }
            for y in 0..h {
                for k in 0..4 {
                    col[y][k] = acc[k] * norm;
                }
                let add = y + r + 1;
                if add < h {
                    for k in 0..4 {
                        acc[k] += self.px[add * w + x][k];
                    }
                }
                if y >= r {
                    let sub = y - r;
                    for k in 0..4 {
                        acc[k] -= self.px[sub * w + x][k];
                    }
                }
            }
            for y in 0..h {
                self.px[y * w + x] = col[y];
            }
        }
    }
}

fn floor(v: f32) -> f32 {
    let t = v as i32 as f32;
    if t > v {
        t - 1.0
    } else {
        t
    }
}

fn read_px(canvas: &Canvas, x: usize, y: usize) -> [f32; 3] {
    let (r, g, b) = Color::from_pixel(canvas.pixels[y * canvas.width + x], canvas.format);
    [r as f32, g as f32, b as f32]
}

fn blend_ch(mode: Blend, cb: f32, cs: f32) -> f32 {
    // channels in 0..1
    match mode {
        Blend::Normal => cs,
        Blend::Multiply => cb * cs,
        Blend::Screen => cb + cs - cb * cs,
        Blend::Overlay => blend_ch(Blend::HardLight, cs, cb),
        Blend::Darken => cb.min(cs),
        Blend::Lighten => cb.max(cs),
        Blend::Difference => (cb - cs).abs(),
        Blend::Exclusion => cb + cs - 2.0 * cb * cs,
        Blend::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        Blend::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        Blend::HardLight => {
            if cs <= 0.5 {
                cb * 2.0 * cs
            } else {
                let s = 2.0 * cs - 1.0;
                cb + s - cb * s
            }
        }
        Blend::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 { ((16.0 * cb - 12.0) * cb + 4.0) * cb } else { sqrt(cb) };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
    }
}

/// Composites a premultiplied pixel over the canvas pixel at (x, y).
fn composite(canvas: &mut Canvas, x: usize, y: usize, src: [f32; 4], mode: Blend) {
    let sa = src[3] / 255.0;
    if sa <= 0.002 {
        return;
    }
    let sa = sa.min(1.0);
    let idx = y * canvas.width + x;
    let d = read_px(canvas, x, y);
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        let cs_pm = src[k];
        if mode == Blend::Normal {
            out[k] = cs_pm + d[k] * (1.0 - sa);
        } else {
            let cs = (cs_pm / 255.0 / sa).clamp(0.0, 1.0);
            let cb = d[k] / 255.0;
            let mixed = blend_ch(mode, cb, cs);
            out[k] = ((1.0 - sa) * cb + sa * mixed) * 255.0;
        }
    }
    canvas.pixels[idx] = Color::rgb(clamp8(out[0]) as u8, clamp8(out[1]) as u8, clamp8(out[2]) as u8).to_pixel(canvas.format);
}

// ───────────────────────────── layers ─────────────────────────────

pub struct Layer {
    r: Rect,
    before: Vec<u32>,
}

/// Starts a layer covering the border box `(x, y, w, h)` grown by `pad`.
pub fn begin(canvas: &Canvas, x: f32, y: f32, w: f32, h: f32, pad: i32) -> Option<Layer> {
    let r = Rect::new(x as i32 - pad, y as i32 - pad, w as i32 + 2 * pad + 1, h as i32 + 2 * pad + 1).intersect(canvas.clip()).intersect(canvas.bounds());
    if r.w <= 0 || r.h <= 0 {
        return None;
    }
    let mut before = Vec::with_capacity((r.w * r.h) as usize);
    for yy in r.y..r.bottom() {
        let row = yy as usize * canvas.width;
        before.extend_from_slice(&canvas.pixels[row + r.x as usize..row + r.right() as usize]);
    }
    Some(Layer { r, before })
}

/// Turns what was painted since `begin` into a layer, applies `fx` and composites it back.
/// `(bx, by, bw, bh)` is the element's border box (for transform-origin).
#[allow(clippy::too_many_arguments)]
pub fn finish(canvas: &mut Canvas, layer: Layer, fx: &Fx, bx: f32, by: f32, bw: f32, bh: f32) {
    let r = layer.r;
    let (lw, lh) = (r.w as usize, r.h as usize);
    let mut buf = Buf::new(lw, lh);
    let mut any = false;
    for yy in 0..lh {
        let row = (r.y as usize + yy) * canvas.width + r.x as usize;
        for xx in 0..lw {
            let now = canvas.pixels[row + xx];
            let was = layer.before[yy * lw + xx];
            if now != was {
                let (cr, cg, cb) = Color::from_pixel(now, canvas.format);
                buf.px[yy * lw + xx] = [cr as f32, cg as f32, cb as f32, 255.0];
                any = true;
            }
            // restore backdrop
            canvas.pixels[row + xx] = was;
        }
    }
    if !any {
        return;
    }
    // colour filters, in order; blur / drop-shadow act on the whole layer at their position
    let mut shadows: Vec<Buf> = Vec::new();
    let mut shadow_offsets: Vec<(f32, f32)> = Vec::new();
    let mut pending: Vec<Filter> = Vec::new();
    let flush = |buf: &mut Buf, pending: &mut Vec<Filter>| {
        if pending.is_empty() {
            return;
        }
        for p in buf.px.iter_mut() {
            if p[3] <= 0.0 {
                continue;
            }
            let a = p[3] / 255.0;
            let un = [p[0] / a, p[1] / a, p[2] / a, p[3]];
            let o = filter_color(un, pending);
            let na = o[3] / 255.0;
            *p = [o[0] * na, o[1] * na, o[2] * na, o[3]];
        }
        pending.clear();
    };
    for f in &fx.filter {
        match *f {
            Filter::Blur(s) => {
                flush(&mut buf, &mut pending);
                buf.blur(s);
            }
            Filter::Drop(d) => {
                flush(&mut buf, &mut pending);
                let mut sh = Buf::new(lw, lh);
                let (cr, cg, cb, ca) = (d.color.r as f32, d.color.g as f32, d.color.b as f32, d.color.a as f32 / 255.0);
                for (i, p) in buf.px.iter().enumerate() {
                    let a = p[3] / 255.0 * ca;
                    if a > 0.0 {
                        sh.px[i] = [cr * a, cg * a, cb * a, a * 255.0];
                    }
                }
                sh.blur(d.blur / 2.0);
                shadows.push(sh);
                shadow_offsets.push((d.dx, d.dy));
            }
            other => pending.push(other),
        }
    }
    flush(&mut buf, &mut pending);

    let m = fx.matrix();
    let ox = bx + match fx.origin.0 {
        Org::Pct(p) => bw * p,
        Org::Px(v) => v,
    };
    let oy = by + match fx.origin.1 {
        Org::Pct(p) => bh * p,
        Org::Px(v) => v,
    };
    let clip = canvas.clip().intersect(canvas.bounds());
    // composite drop shadows (untransformed offsets, then the matrix like the layer)
    for (sh, (dx, dy)) in shadows.iter().zip(shadow_offsets.iter()) {
        draw_buf(canvas, sh, r, &m, ox, oy, *dx, *dy, clip, Blend::Normal);
    }
    draw_buf(canvas, &buf, r, &m, ox, oy, 0.0, 0.0, clip, fx.blend);
}

#[allow(clippy::too_many_arguments)]
fn draw_buf(canvas: &mut Canvas, buf: &Buf, r: Rect, m: &Mat, ox: f32, oy: f32, dx: f32, dy: f32, clip: Rect, mode: Blend) {
    if is_ident(m) {
        let (ix, iy) = (dx as i32, dy as i32);
        for yy in 0..buf.h {
            let cy = r.y + yy as i32 + iy;
            if cy < clip.y || cy >= clip.bottom() {
                continue;
            }
            for xx in 0..buf.w {
                let cxp = r.x + xx as i32 + ix;
                if cxp < clip.x || cxp >= clip.right() {
                    continue;
                }
                let p = buf.px[yy * buf.w + xx];
                if p[3] > 0.0 {
                    composite(canvas, cxp as usize, cy as usize, p, mode);
                }
            }
        }
        return;
    }
    // forward-map the layer corners to find the destination box
    let fwd = |x: f32, y: f32| -> (f32, f32) {
        let (px, py) = (x - ox, y - oy);
        (ox + m[0] * px + m[2] * py + m[4] + dx, oy + m[1] * px + m[3] * py + m[5] + dy)
    };
    let corners = [
        fwd(r.x as f32, r.y as f32),
        fwd(r.right() as f32, r.y as f32),
        fwd(r.x as f32, r.bottom() as f32),
        fwd(r.right() as f32, r.bottom() as f32),
    ];
    let minx = corners.iter().map(|c| c.0).fold(f32::MAX, f32::min);
    let maxx = corners.iter().map(|c| c.0).fold(f32::MIN, f32::max);
    let miny = corners.iter().map(|c| c.1).fold(f32::MAX, f32::min);
    let maxy = corners.iter().map(|c| c.1).fold(f32::MIN, f32::max);
    let dst = Rect::new(minx as i32 - 1, miny as i32 - 1, (maxx - minx) as i32 + 3, (maxy - miny) as i32 + 3).intersect(clip);
    if dst.w <= 0 || dst.h <= 0 {
        return;
    }
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-6 {
        return;
    }
    let inv = [m[3] / det, -m[1] / det, -m[2] / det, m[0] / det];
    for py in dst.y..dst.bottom() {
        for px in dst.x..dst.right() {
            // inverse map the pixel centre
            let qx = px as f32 + 0.5 - ox - m[4] - dx;
            let qy = py as f32 + 0.5 - oy - m[5] - dy;
            let sx = ox + inv[0] * qx + inv[2] * qy - r.x as f32;
            let sy = oy + inv[1] * qx + inv[3] * qy - r.y as f32;
            if sx < -1.0 || sy < -1.0 || sx > buf.w as f32 + 1.0 || sy > buf.h as f32 + 1.0 {
                continue;
            }
            let p = buf.sample(sx, sy);
            if p[3] > 0.5 {
                composite(canvas, px as usize, py as usize, p, mode);
            }
        }
    }
}

/// `backdrop-filter`: filters what is already painted behind the box.
pub fn backdrop(canvas: &mut Canvas, x: f32, y: f32, w: f32, h: f32, radius: i32, filters: &[Filter]) {
    let dst = Rect::new(x as i32, y as i32, w as i32, h as i32).intersect(canvas.clip()).intersect(canvas.bounds());
    if dst.w <= 0 || dst.h <= 0 {
        return;
    }
    // read a padded source region so the blur sees what is around the box
    let blur_pad = filters.iter().map(|f| if let Filter::Blur(s) = f { (*s * 3.0) as i32 + 1 } else { 0 }).max().unwrap_or(0);
    let r = Rect::new(dst.x - blur_pad, dst.y - blur_pad, dst.w + 2 * blur_pad, dst.h + 2 * blur_pad).intersect(canvas.bounds());
    let (lw, lh) = (r.w as usize, r.h as usize);
    let mut buf = Buf::new(lw, lh);
    for yy in 0..lh {
        for xx in 0..lw {
            let p = read_px(canvas, r.x as usize + xx, r.y as usize + yy);
            buf.px[yy * lw + xx] = [p[0], p[1], p[2], 255.0];
        }
    }
    let mut colour: Vec<Filter> = Vec::new();
    for f in filters {
        match *f {
            Filter::Blur(s) => buf.blur(s),
            Filter::Drop(_) | Filter::Opacity(_) => {}
            other => colour.push(other),
        }
    }
    let (bx, by) = (x as i32, y as i32);
    for py in dst.y..dst.bottom() {
        for px in dst.x..dst.right() {
            let (xx, yy) = ((px - r.x) as usize, (py - r.y) as usize);
            if radius > 0 && !inside_round(bx, by, w as i32, h as i32, radius, px, py) {
                continue;
            }
            let mut p = buf.px[yy * lw + xx];
            if p[3] > 0.0 && p[3] < 254.5 {
                let k = 255.0 / p[3];
                p = [p[0] * k, p[1] * k, p[2] * k, 255.0];
            }
            let o = if colour.is_empty() { p } else { filter_color(p, &colour) };
            let idx = py as usize * canvas.width + px as usize;
            canvas.pixels[idx] = Color::rgb(clamp8(o[0]) as u8, clamp8(o[1]) as u8, clamp8(o[2]) as u8).to_pixel(canvas.format);
        }
    }
}

fn inside_round(x: i32, y: i32, w: i32, h: i32, r: i32, px: i32, py: i32) -> bool {
    let lx = px - x;
    let ly = py - y;
    let cx = if lx < r { r } else if lx >= w - r { w - r - 1 } else { return true };
    let cy = if ly < r { r } else if ly >= h - r { h - r - 1 } else { return true };
    let dx = lx - cx;
    let dy = ly - cy;
    dx * dx + dy * dy <= r * r
}

/// Paints with `draw` into a temporary layer and blurs the result (text-shadow blur).
pub fn blurred(canvas: &mut Canvas, x: f32, y: f32, w: f32, h: f32, sigma: f32, draw: &mut dyn FnMut(&mut Canvas)) {
    let pad = (sigma * 3.0) as i32 + 2;
    let Some(layer) = begin(canvas, x, y, w, h, pad) else {
        draw(canvas);
        return;
    };
    draw(canvas);
    let fx = Fx { filter: vec![Filter::Blur(sigma)], ..Fx::default() };
    finish(canvas, layer, &fx, x, y, w, h);
}

// ───────────────────────────── conic gradients ─────────────────────────────

/// Paints a conic gradient. `stops` positions are fractions of a turn.
#[allow(clippy::too_many_arguments)]
pub fn paint_conic(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, from_deg: f32, at: (f32, f32), stops: &[(Color, f32)], repeating: bool, a: u8) {
    if stops.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let clip = canvas.clip().intersect(canvas.bounds());
    let r = Rect::new(x, y, w, h).intersect(clip);
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let cxm = x as f32 + w as f32 * at.0;
    let cym = y as f32 + h as f32 * at.1;
    let from = deg(from_deg);
    let first = stops[0].1;
    let last = stops[stops.len() - 1].1.max(first + 1e-3);
    for py in r.y..r.bottom() {
        for px in r.x..r.right() {
            if radius > 0 && !inside_round(x, y, w, h, radius, px, py) {
                continue;
            }
            let dx = px as f32 + 0.5 - cxm;
            let dy = py as f32 + 0.5 - cym;
            // angle clockwise from the top
            let mut ang = atan2(dx, -dy) - from;
            let tau = 2.0 * PI;
            while ang < 0.0 {
                ang += tau;
            }
            while ang >= tau {
                ang -= tau;
            }
            let mut t = ang / tau;
            if repeating {
                let period = last - first;
                t = first + ((t - first) % period + period) % period;
            }
            let c = sample(stops, t).mul_alpha(a);
            canvas.blend_pixel(px, py, c, 255);
        }
    }
}

pub fn sample(stops: &[(Color, f32)], t: f32) -> Color {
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
