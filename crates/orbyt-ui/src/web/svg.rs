//! SVG renderer: walks an `<svg>` DOM subtree (inline in a page, or a standalone `.svg` /
//! `data:image/svg+xml` document) and rasterizes it to RGBA with an anti-aliased scanline
//! rasterizer. Supports paths (all commands, arcs), basic shapes, transforms, nested `<svg>`,
//! `<use>`/`<symbol>`, fills (nonzero / evenodd), strokes (caps, joins, dashes), solid colors,
//! linear/radial gradients, group opacity, clip-paths, text, presentation attributes, CSS rules
//! and `style=""`.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use orbyt_gfx::webfont::{self, ceilf, floorf};
use orbyt_gfx::{Canvas, Color, PixelFormat};

use super::css::{self, MatchCtx, Rule, SibInfo};
use super::dom::{Dom, NodeId, NodeKind};

// ───────────────────────────── math ─────────────────────────────

const PI: f32 = core::f32::consts::PI;

pub(crate) fn absf(x: f32) -> f32 {
    if x < 0.0 {
        -x
    } else {
        x
    }
}

pub fn sqrtf(x: f32) -> f32 {
    if !(x > 0.0) {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fbd_1df5);
    for _ in 0..3 {
        y = 0.5 * (y + x / y);
    }
    y
}

pub(crate) fn sinf(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let tau = 2.0 * PI;
    let mut x = x - floorf(x / tau) * tau; // [0, 2π)
    if x > PI {
        x -= tau;
    }
    if x > PI / 2.0 {
        x = PI - x;
    } else if x < -PI / 2.0 {
        x = -PI - x;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

pub(crate) fn cosf(x: f32) -> f32 {
    sinf(x + PI / 2.0)
}

fn tanf(x: f32) -> f32 {
    let c = cosf(x);
    if absf(c) < 1e-6 {
        return 1e6;
    }
    sinf(x) / c
}

fn atanf(z: f32) -> f32 {
    // |z| <= 1
    let z2 = z * z;
    z * (0.999_866 + z2 * (-0.330_299_5 + z2 * (0.180_141 + z2 * (-0.085_133 + z2 * 0.020_835_1))))
}

fn atan2f(y: f32, x: f32) -> f32 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    if absf(x) >= absf(y) {
        let mut a = atanf(y / x);
        if x < 0.0 {
            a += if y >= 0.0 { PI } else { -PI };
        }
        a
    } else {
        let mut a = PI / 2.0 - atanf(x / y);
        if y < 0.0 {
            a -= PI;
        }
        a
    }
}

// ───────────────────────────── transforms ─────────────────────────────

#[derive(Clone, Copy, Debug)]
pub struct Tf {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Tf {
    pub const ID: Tf = Tf { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub(crate) fn translate(x: f32, y: f32) -> Tf {
        Tf { e: x, f: y, ..Tf::ID }
    }
    pub(crate) fn scale(sx: f32, sy: f32) -> Tf {
        Tf { a: sx, d: sy, ..Tf::ID }
    }
    fn rotate(deg: f32) -> Tf {
        let r = deg * PI / 180.0;
        let (s, c) = (sinf(r), cosf(r));
        Tf { a: c, b: s, c: -s, d: c, e: 0.0, f: 0.0 }
    }
    /// `self ∘ o`: applies `o` first, then `self`.
    pub(crate) fn mul(self, o: Tf) -> Tf {
        Tf {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }
    #[inline]
    pub(crate) fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }
    pub(crate) fn invert(&self) -> Option<Tf> {
        let det = self.a * self.d - self.b * self.c;
        if absf(det) < 1e-12 {
            return None;
        }
        let id = 1.0 / det;
        Some(Tf {
            a: self.d * id,
            b: -self.b * id,
            c: -self.c * id,
            d: self.a * id,
            e: (self.c * self.f - self.d * self.e) * id,
            f: (self.b * self.e - self.a * self.f) * id,
        })
    }
    pub(crate) fn scale_factor(&self) -> f32 {
        sqrtf(absf(self.a * self.d - self.b * self.c))
    }
}

// ───────────────────────────── number parsing ─────────────────────────────

fn skip_sep(b: &[u8], i: &mut usize) {
    while *i < b.len() && (b[*i].is_ascii_whitespace() || b[*i] == b',') {
        *i += 1;
    }
}

fn parse_num(b: &[u8], i: &mut usize) -> Option<f32> {
    skip_sep(b, i);
    let start = *i;
    let mut j = *i;
    if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
        j += 1;
    }
    let mut digits = 0;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
        digits += 1;
    }
    if j < b.len() && b[j] == b'.' {
        j += 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if j < b.len() && (b[j] == b'e' || b[j] == b'E') {
        let mut k = j + 1;
        if k < b.len() && (b[k] == b'+' || b[k] == b'-') {
            k += 1;
        }
        if k < b.len() && b[k].is_ascii_digit() {
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            j = k;
        }
    }
    *i = j;
    core::str::from_utf8(&b[start..j]).ok()?.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_flag(b: &[u8], i: &mut usize) -> Option<bool> {
    skip_sep(b, i);
    match b.get(*i) {
        Some(b'0') => {
            *i += 1;
            Some(false)
        }
        Some(b'1') => {
            *i += 1;
            Some(true)
        }
        _ => None,
    }
}

fn num_list(s: &str) -> Vec<f32> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while let Some(v) = parse_num(b, &mut i) {
        out.push(v);
    }
    out
}

fn parse_transform(s: &str) -> Tf {
    let mut tf = Tf::ID;
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim_matches(|c: char| c.is_whitespace() || c == ',').to_ascii_lowercase();
        let Some(close) = rest[open..].find(')') else { break };
        let args = num_list(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
        let a = |i: usize, d: f32| args.get(i).copied().unwrap_or(d);
        let t = match name.as_str() {
            "matrix" if args.len() >= 6 => Tf { a: args[0], b: args[1], c: args[2], d: args[3], e: args[4], f: args[5] },
            "translate" => Tf::translate(a(0, 0.0), a(1, 0.0)),
            "scale" => {
                let sx = a(0, 1.0);
                Tf::scale(sx, a(1, sx))
            }
            "rotate" => {
                let r = Tf::rotate(a(0, 0.0));
                if args.len() >= 3 {
                    Tf::translate(args[1], args[2]).mul(r).mul(Tf::translate(-args[1], -args[2]))
                } else {
                    r
                }
            }
            "skewx" => Tf { c: tanf(a(0, 0.0) * PI / 180.0), ..Tf::ID },
            "skewy" => Tf { b: tanf(a(0, 0.0) * PI / 180.0), ..Tf::ID },
            _ => Tf::ID,
        };
        tf = tf.mul(t);
    }
    tf
}

// ───────────────────────────── paths ─────────────────────────────

#[derive(Clone, Copy, Debug)]
pub enum Seg {
    M(f32, f32),
    L(f32, f32),
    C(f32, f32, f32, f32, f32, f32),
    Q(f32, f32, f32, f32),
    Z,
}

fn arc_to_cubics(out: &mut Vec<Seg>, x1: f32, y1: f32, rx: f32, ry: f32, rot: f32, fa: bool, fs: bool, x2: f32, y2: f32) {
    if (x1 == x2 && y1 == y2) || rx == 0.0 || ry == 0.0 {
        out.push(Seg::L(x2, y2));
        return;
    }
    let (mut rx, mut ry) = (absf(rx), absf(ry));
    let phi = rot * PI / 180.0;
    let (sp, cp) = (sinf(phi), cosf(phi));
    let dx2 = (x1 - x2) / 2.0;
    let dy2 = (y1 - y2) / 2.0;
    let x1p = cp * dx2 + sp * dy2;
    let y1p = -sp * dx2 + cp * dy2;
    let lambda = x1p * x1p / (rx * rx) + y1p * y1p / (ry * ry);
    if lambda > 1.0 {
        let s = sqrtf(lambda);
        rx *= s;
        ry *= s;
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut coef = if den > 0.0 { sqrtf((num / den).max(0.0)) } else { 0.0 };
    if fa == fs {
        coef = -coef;
    }
    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cp * cxp - sp * cyp + (x1 + x2) / 2.0;
    let cy = sp * cxp + cp * cyp + (y1 + y2) / 2.0;
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let t1 = atan2f(uy, ux);
    let mut dt = atan2f(ux * vy - uy * vx, ux * vx + uy * vy);
    if !fs && dt > 0.0 {
        dt -= 2.0 * PI;
    } else if fs && dt < 0.0 {
        dt += 2.0 * PI;
    }
    let n = (ceilf(absf(dt) / (PI / 2.0 + 0.001)) as usize).clamp(1, 8);
    let step = dt / n as f32;
    let k = 4.0 / 3.0 * tanf(step / 4.0);
    let pt = |t: f32| {
        let (st, ct) = (sinf(t), cosf(t));
        (cx + rx * ct * cp - ry * st * sp, cy + rx * ct * sp + ry * st * cp)
    };
    let der = |t: f32| {
        let (st, ct) = (sinf(t), cosf(t));
        (-rx * st * cp - ry * ct * sp, -rx * st * sp + ry * ct * cp)
    };
    for i in 0..n {
        let ta = t1 + step * i as f32;
        let tb = ta + step;
        let (ax, ay) = pt(ta);
        let (bx, by) = if i + 1 == n { (x2, y2) } else { pt(tb) };
        let (dax, day) = der(ta);
        let (dbx, dby) = der(tb);
        out.push(Seg::C(ax + k * dax, ay + k * day, bx - k * dbx, by - k * dby, bx, by));
    }
}

fn parse_path(d: &str) -> Vec<Seg> {
    let b = d.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    // last control point for S/T reflection
    let mut last_c: Option<(f32, f32)> = None;
    let mut last_q: Option<(f32, f32)> = None;
    let mut cmd = b' ';
    loop {
        skip_sep(b, &mut i);
        if i >= b.len() {
            break;
        }
        let ch = b[i];
        if ch.is_ascii_alphabetic() {
            cmd = ch;
            i += 1;
            if cmd == b'z' || cmd == b'Z' {
                out.push(Seg::Z);
                cx = sx;
                cy = sy;
                last_c = None;
                last_q = None;
                continue;
            }
        } else if cmd == b' ' {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        macro_rules! num {
            () => {
                match parse_num(b, &mut i) {
                    Some(v) => v,
                    None => break,
                }
            };
        }
        let before = i;
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let x = num!() + ox;
                let y = num!() + oy;
                out.push(Seg::M(x, y));
                cx = x;
                cy = y;
                sx = x;
                sy = y;
                // subsequent pairs are implicit lineto
                cmd = if rel { b'l' } else { b'L' };
                last_c = None;
                last_q = None;
            }
            b'L' => {
                let x = num!() + ox;
                let y = num!() + oy;
                out.push(Seg::L(x, y));
                cx = x;
                cy = y;
                last_c = None;
                last_q = None;
            }
            b'H' => {
                let x = num!() + ox;
                out.push(Seg::L(x, cy));
                cx = x;
                last_c = None;
                last_q = None;
            }
            b'V' => {
                let y = num!() + oy;
                out.push(Seg::L(cx, y));
                cy = y;
                last_c = None;
                last_q = None;
            }
            b'C' => {
                let x1 = num!() + ox;
                let y1 = num!() + oy;
                let x2 = num!() + ox;
                let y2 = num!() + oy;
                let x = num!() + ox;
                let y = num!() + oy;
                out.push(Seg::C(x1, y1, x2, y2, x, y));
                last_c = Some((x2, y2));
                last_q = None;
                cx = x;
                cy = y;
            }
            b'S' => {
                let x2 = num!() + ox;
                let y2 = num!() + oy;
                let x = num!() + ox;
                let y = num!() + oy;
                let (x1, y1) = match last_c {
                    Some((lx, ly)) => (2.0 * cx - lx, 2.0 * cy - ly),
                    None => (cx, cy),
                };
                out.push(Seg::C(x1, y1, x2, y2, x, y));
                last_c = Some((x2, y2));
                last_q = None;
                cx = x;
                cy = y;
            }
            b'Q' => {
                let x1 = num!() + ox;
                let y1 = num!() + oy;
                let x = num!() + ox;
                let y = num!() + oy;
                out.push(Seg::Q(x1, y1, x, y));
                last_q = Some((x1, y1));
                last_c = None;
                cx = x;
                cy = y;
            }
            b'T' => {
                let x = num!() + ox;
                let y = num!() + oy;
                let (x1, y1) = match last_q {
                    Some((lx, ly)) => (2.0 * cx - lx, 2.0 * cy - ly),
                    None => (cx, cy),
                };
                out.push(Seg::Q(x1, y1, x, y));
                last_q = Some((x1, y1));
                last_c = None;
                cx = x;
                cy = y;
            }
            b'A' => {
                let rx = num!();
                let ry = num!();
                let rot = num!();
                let Some(fa) = parse_flag(b, &mut i) else { break };
                let Some(fs) = parse_flag(b, &mut i) else { break };
                let x = num!() + ox;
                let y = num!() + oy;
                arc_to_cubics(&mut out, cx, cy, rx, ry, rot, fa, fs, x, y);
                cx = x;
                cy = y;
                last_c = None;
                last_q = None;
            }
            _ => break,
        }
        if i == before {
            break;
        }
    }
    out
}

const KAPPA: f32 = 0.552_284_8;

fn ellipse_segs(out: &mut Vec<Seg>, cx: f32, cy: f32, rx: f32, ry: f32) {
    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
    out.push(Seg::M(cx + rx, cy));
    out.push(Seg::C(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry));
    out.push(Seg::C(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy));
    out.push(Seg::C(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry));
    out.push(Seg::C(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy));
    out.push(Seg::Z);
}

pub(crate) type P = (f32, f32);

/// Flattens segments to device-space polylines `(points, closed)`.
pub(crate) fn flatten(segs: &[Seg], tf: &Tf) -> Vec<(Vec<P>, bool)> {
    let mut out: Vec<(Vec<P>, bool)> = Vec::new();
    let mut cur: Vec<P> = Vec::new();
    let (mut ux, mut uy) = (0.0f32, 0.0f32); // current point (user space)
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let tol = 0.2f32;
    let flush = |cur: &mut Vec<P>, out: &mut Vec<(Vec<P>, bool)>, closed: bool| {
        if cur.len() >= 2 || (cur.len() == 1 && !closed) {
            out.push((core::mem::take(cur), closed));
        } else {
            cur.clear();
        }
    };
    for s in segs {
        match *s {
            Seg::M(x, y) => {
                flush(&mut cur, &mut out, false);
                cur.push(tf.apply(x, y));
                ux = x;
                uy = y;
                sx = x;
                sy = y;
            }
            Seg::L(x, y) => {
                if cur.is_empty() {
                    cur.push(tf.apply(ux, uy));
                }
                cur.push(tf.apply(x, y));
                ux = x;
                uy = y;
            }
            Seg::C(x1, y1, x2, y2, x, y) => {
                if cur.is_empty() {
                    cur.push(tf.apply(ux, uy));
                }
                let p0 = tf.apply(ux, uy);
                let p1 = tf.apply(x1, y1);
                let p2 = tf.apply(x2, y2);
                let p3 = tf.apply(x, y);
                let ddx = absf(p0.0 - 2.0 * p1.0 + p2.0).max(absf(p1.0 - 2.0 * p2.0 + p3.0));
                let ddy = absf(p0.1 - 2.0 * p1.1 + p2.1).max(absf(p1.1 - 2.0 * p2.1 + p3.1));
                let dd = sqrtf(ddx * ddx + ddy * ddy);
                let n = (ceilf(sqrtf(dd * 0.75 / tol)) as usize).clamp(1, 96);
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    let mt = 1.0 - t;
                    let a = mt * mt * mt;
                    let b2 = 3.0 * mt * mt * t;
                    let c2 = 3.0 * mt * t * t;
                    let d2 = t * t * t;
                    cur.push((a * p0.0 + b2 * p1.0 + c2 * p2.0 + d2 * p3.0, a * p0.1 + b2 * p1.1 + c2 * p2.1 + d2 * p3.1));
                }
                ux = x;
                uy = y;
            }
            Seg::Q(x1, y1, x, y) => {
                if cur.is_empty() {
                    cur.push(tf.apply(ux, uy));
                }
                let p0 = tf.apply(ux, uy);
                let p1 = tf.apply(x1, y1);
                let p2 = tf.apply(x, y);
                let ddx = p0.0 - 2.0 * p1.0 + p2.0;
                let ddy = p0.1 - 2.0 * p1.1 + p2.1;
                let dd = sqrtf(ddx * ddx + ddy * ddy);
                let n = (ceilf(sqrtf(dd * 0.5 / tol)) as usize).clamp(1, 64);
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    let mt = 1.0 - t;
                    cur.push((mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0, mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1));
                }
                ux = x;
                uy = y;
            }
            Seg::Z => {
                flush(&mut cur, &mut out, true);
                ux = sx;
                uy = sy;
            }
        }
    }
    flush(&mut cur, &mut out, false);
    out
}

fn seg_bbox(segs: &[Seg]) -> (f32, f32, f32, f32) {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut add = |x: f32, y: f32| {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    };
    for s in segs {
        match *s {
            Seg::M(x, y) | Seg::L(x, y) => add(x, y),
            Seg::C(a, b, c, d, x, y) => {
                add(a, b);
                add(c, d);
                add(x, y);
            }
            Seg::Q(a, b, x, y) => {
                add(a, b);
                add(x, y);
            }
            Seg::Z => {}
        }
    }
    if x0 > x1 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    (x0, y0, x1 - x0, y1 - y0)
}

// ───────────────────────────── rasterizer ─────────────────────────────

#[derive(Clone, Copy)]
pub(crate) struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    dir: i8,
}

pub(crate) fn push_poly_edges(edges: &mut Vec<Edge>, pts: &[P]) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        if a.1 == b.1 || !a.0.is_finite() || !a.1.is_finite() || !b.0.is_finite() || !b.1.is_finite() {
            continue;
        }
        if a.1 < b.1 {
            edges.push(Edge { x0: a.0, y0: a.1, x1: b.0, y1: b.1, dir: 1 });
        } else {
            edges.push(Edge { x0: b.0, y0: b.1, x1: a.0, y1: a.1, dir: -1 });
        }
    }
}

fn signed_area(pts: &[P]) -> f32 {
    let n = pts.len();
    let mut a = 0.0;
    for i in 0..n {
        let p = pts[i];
        let q = pts[(i + 1) % n];
        a += p.0 * q.1 - q.0 * p.1;
    }
    a / 2.0
}

/// Adds a polygon normalized to positive orientation (for nonzero unions of stroke pieces).
fn push_pos_poly(edges: &mut Vec<Edge>, mut pts: Vec<P>) {
    if signed_area(&pts) < 0.0 {
        pts.reverse();
    }
    push_poly_edges(edges, &pts);
}

/// Scanline coverage: calls `emit(row, x0, x1, cov)` for each row with coverage in
/// `cov[x0..=x1]` (0..1). Horizontal coverage is exact, vertical uses `sub` sub-scanlines.
pub(crate) fn rasterize(edges: &mut Vec<Edge>, w: usize, h: usize, evenodd: bool, mut emit: impl FnMut(usize, usize, usize, &[f32])) {
    if edges.is_empty() || w == 0 || h == 0 {
        return;
    }
    edges.sort_unstable_by(|a, b| a.y0.partial_cmp(&b.y0).unwrap_or(core::cmp::Ordering::Equal));
    let mut ymin = f32::MAX;
    let mut ymax = f32::MIN;
    for e in edges.iter() {
        ymin = ymin.min(e.y0);
        ymax = ymax.max(e.y1);
    }
    let r0 = (floorf(ymin).max(0.0)) as usize;
    let r1 = (ceilf(ymax).min(h as f32)).max(0.0) as usize;
    if r0 >= r1 {
        return;
    }
    let sub: usize = if w * h <= 96 * 96 {
        16
    } else if w * h <= 400 * 400 {
        8
    } else {
        5
    };
    let inv_sub = 1.0 / sub as f32;
    let mut cov = vec![0f32; w + 2];
    let mut active: Vec<usize> = Vec::new();
    let mut xs: Vec<(f32, i8)> = Vec::new();
    let mut next = 0usize;
    let wf = w as f32;
    for row in r0..r1 {
        let mut minx = usize::MAX;
        let mut maxx = 0usize;
        for k in 0..sub {
            let sy = row as f32 + (k as f32 + 0.5) * inv_sub;
            while next < edges.len() && edges[next].y0 <= sy {
                active.push(next);
                next += 1;
            }
            active.retain(|&e| edges[e].y1 > sy);
            if active.is_empty() {
                continue;
            }
            xs.clear();
            for &e in &active {
                let ed = &edges[e];
                let x = ed.x0 + (sy - ed.y0) * (ed.x1 - ed.x0) / (ed.y1 - ed.y0);
                xs.push((x, ed.dir));
            }
            xs.sort_unstable_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
            let mut wnd = 0i32;
            let mut start = 0.0f32;
            for &(x, d) in xs.iter() {
                let was = if evenodd { wnd & 1 != 0 } else { wnd != 0 };
                wnd += d as i32;
                let now = if evenodd { wnd & 1 != 0 } else { wnd != 0 };
                if !was && now {
                    start = x;
                } else if was && !now {
                    let xa = start.max(0.0);
                    let xb = x.min(wf);
                    if xb > xa {
                        let ia = xa as usize;
                        let ib = xb as usize;
                        if ia == ib {
                            cov[ia] += (xb - xa) * inv_sub;
                        } else {
                            cov[ia] += (ia as f32 + 1.0 - xa) * inv_sub;
                            for c in &mut cov[ia + 1..ib] {
                                *c += inv_sub;
                            }
                            cov[ib] += (xb - ib as f32) * inv_sub;
                        }
                        minx = minx.min(ia);
                        maxx = maxx.max(ib);
                    }
                }
            }
        }
        if minx <= maxx && minx < w {
            let mx = maxx.min(w - 1);
            emit(row, minx, mx, &cov);
            for c in &mut cov[minx..=maxx.min(w + 1)] {
                *c = 0.0;
            }
        }
    }
}

// ───────────────────────────── strokes ─────────────────────────────

fn circle_poly(cx: f32, cy: f32, r: f32) -> Vec<P> {
    let n = ((r * 2.0) as usize + 8).clamp(8, 64);
    (0..n)
        .map(|i| {
            let t = i as f32 / n as f32 * 2.0 * PI;
            (cx + r * cosf(t), cy + r * sinf(t))
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Cap {
    Butt,
    Round,
    Square,
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Join {
    Miter,
    Round,
    Bevel,
}

pub(crate) fn apply_dashes(polys: Vec<(Vec<P>, bool)>, dash: &[f32], offset: f32) -> Vec<(Vec<P>, bool)> {
    let total: f32 = dash.iter().sum();
    if total <= 0.01 || dash.iter().any(|d| *d < 0.0) {
        return polys;
    }
    let mut out = Vec::new();
    for (mut pts, closed) in polys {
        if closed && !pts.is_empty() {
            pts.push(pts[0]);
        }
        // dash state
        let mut idx = 0usize;
        let mut off = offset - floorf(offset / total) * total;
        while off > dash[idx] {
            off -= dash[idx];
            idx = (idx + 1) % dash.len();
        }
        let mut left = dash[idx] - off;
        let mut on = idx % 2 == 0;
        let mut cur: Vec<P> = Vec::new();
        if on && !pts.is_empty() {
            cur.push(pts[0]);
        }
        let mut guard = 0;
        for i in 0..pts.len().saturating_sub(1) {
            let (mut ax, mut ay) = pts[i];
            let (bx, by) = pts[i + 1];
            let mut seg = sqrtf((bx - ax) * (bx - ax) + (by - ay) * (by - ay));
            while seg > left && guard < 100_000 {
                guard += 1;
                let t = left / seg;
                let px = ax + (bx - ax) * t;
                let py = ay + (by - ay) * t;
                if on {
                    cur.push((px, py));
                    out.push((core::mem::take(&mut cur), false));
                } else {
                    cur.clear();
                    cur.push((px, py));
                }
                on = !on;
                seg -= left;
                ax = px;
                ay = py;
                idx = (idx + 1) % dash.len();
                left = dash[idx];
            }
            left -= seg;
            if on {
                cur.push((bx, by));
            }
        }
        if on && cur.len() >= 2 {
            out.push((cur, false));
        }
    }
    out
}

pub(crate) fn stroke_edges(polys: &[(Vec<P>, bool)], hw: f32, cap: Cap, join: Join, miter: f32) -> Vec<Edge> {
    let mut edges = Vec::new();
    for (raw, closed) in polys {
        // dedupe
        let mut pts: Vec<P> = Vec::with_capacity(raw.len());
        for &p in raw {
            if let Some(&l) = pts.last() {
                let (lx, ly): P = l;
                if absf(lx - p.0) < 1e-3 && absf(ly - p.1) < 1e-3 {
                    continue;
                }
            }
            pts.push(p);
        }
        let closed = *closed && pts.len() >= 3;
        if closed {
            let (f, l) = (pts[0], *pts.last().unwrap());
            if absf(f.0 - l.0) < 1e-3 && absf(f.1 - l.1) < 1e-3 {
                pts.pop();
            }
        }
        if pts.len() == 1 {
            let (x, y) = pts[0];
            match cap {
                Cap::Round => push_pos_poly(&mut edges, circle_poly(x, y, hw)),
                Cap::Square => push_pos_poly(&mut edges, vec![(x - hw, y - hw), (x + hw, y - hw), (x + hw, y + hw), (x - hw, y + hw)]),
                Cap::Butt => {}
            }
            continue;
        }
        if pts.len() < 2 {
            continue;
        }
        let n = pts.len();
        let nseg = if closed { n } else { n - 1 };
        let dir = |i: usize| -> P {
            let a = pts[i % n];
            let b = pts[(i + 1) % n];
            let dx = b.0 - a.0;
            let dy = b.1 - a.1;
            let l = sqrtf(dx * dx + dy * dy).max(1e-6);
            (dx / l, dy / l)
        };
        for i in 0..nseg {
            let a = pts[i % n];
            let b = pts[(i + 1) % n];
            let u = dir(i);
            let nx = -u.1 * hw;
            let ny = u.0 * hw;
            push_pos_poly(&mut edges, vec![(a.0 + nx, a.1 + ny), (b.0 + nx, b.1 + ny), (b.0 - nx, b.1 - ny), (a.0 - nx, a.1 - ny)]);
        }
        // joins
        let jstart = if closed { 0 } else { 1 };
        let jend = if closed { n } else { n - 1 };
        for v in jstart..jend {
            let p = pts[v];
            let u1 = dir((v + n - 1) % n);
            let u2 = dir(v);
            let cross = u1.0 * u2.1 - u1.1 * u2.0;
            let dot = u1.0 * u2.0 + u1.1 * u2.1;
            if absf(cross) < 1e-4 && dot > 0.0 {
                continue;
            }
            match join {
                Join::Round => push_pos_poly(&mut edges, circle_poly(p.0, p.1, hw)),
                _ => {
                    let o = if cross > 0.0 { -1.0 } else { 1.0 };
                    let n1 = (-u1.1 * hw * o, u1.0 * hw * o);
                    let n2 = (-u2.1 * hw * o, u2.0 * hw * o);
                    let a = (p.0 + n1.0, p.1 + n1.1);
                    let b = (p.0 + n2.0, p.1 + n2.1);
                    let cos_half = sqrtf(((1.0 + dot) / 2.0).max(0.0));
                    if join == Join::Miter && cos_half > 1e-3 && 1.0 / cos_half <= miter {
                        let bx = n1.0 + n2.0;
                        let by = n1.1 + n2.1;
                        let bl = sqrtf(bx * bx + by * by).max(1e-6);
                        let ml = hw / cos_half;
                        let m = (p.0 + bx / bl * ml, p.1 + by / bl * ml);
                        push_pos_poly(&mut edges, vec![p, a, m, b]);
                    } else {
                        push_pos_poly(&mut edges, vec![p, a, b]);
                    }
                }
            }
        }
        if !closed {
            for (pi, ui, sign) in [(0usize, 0usize, -1.0f32), (n - 1, n - 2, 1.0)] {
                let p = pts[pi];
                let u = dir(ui);
                match cap {
                    Cap::Round => push_pos_poly(&mut edges, circle_poly(p.0, p.1, hw)),
                    Cap::Square => {
                        let nx = -u.1 * hw;
                        let ny = u.0 * hw;
                        let ex = p.0 + u.0 * hw * sign;
                        let ey = p.1 + u.1 * hw * sign;
                        push_pos_poly(&mut edges, vec![(p.0 + nx, p.1 + ny), (ex + nx, ey + ny), (ex - nx, ey - ny), (p.0 - nx, p.1 - ny)]);
                    }
                    Cap::Butt => {}
                }
            }
        }
    }
    edges
}

// ───────────────────────────── paint ─────────────────────────────

#[derive(Clone, Debug)]
enum Pnt {
    None,
    Color(Color),
    Current,
    Url(String, Option<Color>),
}

enum Src {
    Solid([f32; 4]),
    Grad { inv: Tf, radial: bool, g: [f32; 5], spread: u8, lut: Vec<[f32; 4]> },
}

impl Src {
    #[inline]
    fn at(&self, x: f32, y: f32) -> [f32; 4] {
        match self {
            Src::Solid(c) => *c,
            Src::Grad { inv, radial, g, spread, lut } => {
                let (px, py) = inv.apply(x, y);
                let mut t = if !*radial {
                    let dx = g[2] - g[0];
                    let dy = g[3] - g[1];
                    let l2 = dx * dx + dy * dy;
                    if l2 <= 1e-12 {
                        1.0
                    } else {
                        ((px - g[0]) * dx + (py - g[1]) * dy) / l2
                    }
                } else {
                    // g = [cx, cy, r, fx, fy]
                    let (cx, cy, r, fx, fy) = (g[0], g[1], g[2], g[3], g[4]);
                    let dx = px - fx;
                    let dy = py - fy;
                    let dl = sqrtf(dx * dx + dy * dy);
                    if dl < 1e-6 {
                        0.0
                    } else {
                        let ux = dx / dl;
                        let uy = dy / dl;
                        let ox = fx - cx;
                        let oy = fy - cy;
                        let b = ux * ox + uy * oy;
                        let c = ox * ox + oy * oy - r * r;
                        let disc = b * b - c;
                        let s = -b + sqrtf(disc.max(0.0));
                        if s <= 1e-6 {
                            1.0
                        } else {
                            dl / s
                        }
                    }
                };
                t = match spread {
                    1 => {
                        // reflect
                        let m = t - floorf(t / 2.0) * 2.0;
                        if m > 1.0 {
                            2.0 - m
                        } else {
                            m
                        }
                    }
                    2 => t - floorf(t),
                    _ => t.clamp(0.0, 1.0),
                };
                let i = ((t * 255.0) as usize).min(255);
                lut[i]
            }
        }
    }
}

/// Premultiplied RGBA surface (0..1 floats would be heavy; u8 is enough).
struct Surface {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Surface {
    fn new(w: usize, h: usize) -> Surface {
        Surface { w, h, px: vec![0u8; w * h * 4] }
    }

    fn fill_edges(&mut self, edges: &mut Vec<Edge>, evenodd: bool, src: &Src, alpha: f32, mask: Option<&[u8]>) {
        let w = self.w;
        let h = self.h;
        let px = &mut self.px;
        rasterize(edges, w, h, evenodd, |row, x0, x1, cov| {
            for x in x0..=x1 {
                let mut c = cov[x].min(1.0) * alpha;
                if let Some(m) = mask {
                    c *= m[row * w + x] as f32 / 255.0;
                }
                if c <= 0.002 {
                    continue;
                }
                let s = src.at(x as f32 + 0.5, row as f32 + 0.5);
                let sa = s[3] * c;
                if sa <= 0.0 {
                    continue;
                }
                let o = (row * w + x) * 4;
                let inv = 1.0 - sa;
                for k in 0..3 {
                    let v = s[k] * c * 255.0 + px[o + k] as f32 * inv;
                    px[o + k] = v.clamp(0.0, 255.0) as u8;
                }
                let v = sa * 255.0 + px[o + 3] as f32 * inv;
                px[o + 3] = v.clamp(0.0, 255.0) as u8;
            }
        });
    }

    fn composite(&mut self, layer: &Surface, opacity: f32) {
        let a = opacity.clamp(0.0, 1.0);
        for i in (0..self.px.len()).step_by(4) {
            let la = layer.px[i + 3] as f32 * a;
            if la <= 0.0 {
                continue;
            }
            let inv = 1.0 - la / 255.0;
            for k in 0..4 {
                let v = layer.px[i + k] as f32 * a + self.px[i + k] as f32 * inv;
                self.px[i + k] = v.clamp(0.0, 255.0) as u8;
            }
        }
    }

    /// Straight-alpha RGBA.
    fn into_rgba(mut self) -> Vec<u8> {
        for i in (0..self.px.len()).step_by(4) {
            let a = self.px[i + 3] as u32;
            if a > 0 && a < 255 {
                for k in 0..3 {
                    self.px[i + k] = ((self.px[i + k] as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        self.px
    }
}

// ───────────────────────────── styles ─────────────────────────────

#[derive(Clone)]
struct St {
    fill: Pnt,
    fill_op: f32,
    evenodd: bool,
    stroke: Pnt,
    stroke_op: f32,
    sw: f32,
    cap: Cap,
    join: Join,
    miter: f32,
    dash: Rc<Vec<f32>>,
    dash_off: f32,
    color: Color,
    font_size: f32,
    font_family: u8,
    font_weight: u16,
    anchor: u8,
    visible: bool,
    // not inherited
    opacity: f32,
    display_none: bool,
    clip: Option<String>,
    // clip-rule is inherited as fill-rule within clip paths
    clip_evenodd: bool,
}

impl St {
    fn root(color: Color) -> St {
        St {
            fill: Pnt::Color(Color::BLACK),
            fill_op: 1.0,
            evenodd: false,
            stroke: Pnt::None,
            stroke_op: 1.0,
            sw: 1.0,
            cap: Cap::Butt,
            join: Join::Miter,
            miter: 4.0,
            dash: Rc::new(Vec::new()),
            dash_off: 0.0,
            color,
            font_size: 16.0,
            font_family: 0,
            font_weight: 400,
            anchor: 0,
            visible: true,
            opacity: 1.0,
            display_none: false,
            clip: None,
            clip_evenodd: false,
        }
    }
}

const SVG_PROPS: &[&str] = &[
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-width",
    "stroke-opacity",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "opacity",
    "display",
    "visibility",
    "color",
    "font-size",
    "font-family",
    "font-weight",
    "text-anchor",
    "clip-path",
    "clip-rule",
    "stop-color",
    "stop-opacity",
];

pub fn is_svg_prop(name: &str) -> bool {
    SVG_PROPS.contains(&name)
}

fn parse_opacity(v: &str) -> Option<f32> {
    let v = v.trim();
    if let Some(p) = v.strip_suffix('%') {
        return p.trim().parse::<f32>().ok().map(|x| (x / 100.0).clamp(0.0, 1.0));
    }
    v.parse::<f32>().ok().map(|x| x.clamp(0.0, 1.0))
}

fn strip_var(v: &str) -> Option<&str> {
    // `var(--x, fallback)` → fallback (custom properties are not tracked here)
    let v = v.trim();
    if let Some(inner) = v.strip_prefix("var(") {
        let inner = inner.strip_suffix(')')?;
        let comma = inner.find(',')?;
        return Some(inner[comma + 1..].trim());
    }
    Some(v)
}

fn parse_paint(v: &str) -> Option<Pnt> {
    let v = strip_var(v)?;
    let lv = v.to_ascii_lowercase();
    if lv == "none" || lv == "transparent" {
        return Some(Pnt::None);
    }
    if lv == "currentcolor" {
        return Some(Pnt::Current);
    }
    if lv.starts_with("url(") {
        let close = v.find(')')?;
        let inner = v[4..close].trim().trim_matches(|c| c == '"' || c == '\'');
        let id = inner.rsplit('#').next().unwrap_or("");
        let fb = v[close + 1..].trim();
        let fbc = if fb.is_empty() {
            None
        } else if fb.eq_ignore_ascii_case("none") {
            None
        } else {
            css::parse_color(fb)
        };
        return Some(Pnt::Url(String::from(id), fbc));
    }
    css::parse_color(v).map(Pnt::Color)
}

fn parse_len(v: &str, font: f32, pct_ref: f32) -> Option<f32> {
    let v = v.trim();
    let b = v.as_bytes();
    let mut i = 0;
    let n = parse_num(b, &mut i)?;
    let unit = v[i..].trim().to_ascii_lowercase();
    Some(match unit.as_str() {
        "" | "px" => n,
        "%" => n / 100.0 * pct_ref,
        "pt" => n * 4.0 / 3.0,
        "pc" => n * 16.0,
        "mm" => n * 3.779_528,
        "cm" => n * 37.795_28,
        "in" => n * 96.0,
        "em" | "rem" => n * font,
        "ex" => n * font / 2.0,
        _ => n,
    })
}

fn apply_prop(st: &mut St, name: &str, v: &str, parent: &St) {
    let v = v.trim();
    if v.eq_ignore_ascii_case("inherit") {
        match name {
            "fill" => st.fill = parent.fill.clone(),
            "stroke" => st.stroke = parent.stroke.clone(),
            "color" => st.color = parent.color,
            _ => {}
        }
        return;
    }
    match name {
        "fill" => {
            if let Some(p) = parse_paint(v) {
                st.fill = p;
            }
        }
        "stroke" => {
            if let Some(p) = parse_paint(v) {
                st.stroke = p;
            }
        }
        "fill-opacity" => {
            if let Some(o) = parse_opacity(v) {
                st.fill_op = o;
            }
        }
        "stroke-opacity" => {
            if let Some(o) = parse_opacity(v) {
                st.stroke_op = o;
            }
        }
        "opacity" => {
            if let Some(o) = parse_opacity(v) {
                st.opacity = o;
            }
        }
        "fill-rule" => st.evenodd = v.eq_ignore_ascii_case("evenodd"),
        "clip-rule" => st.clip_evenodd = v.eq_ignore_ascii_case("evenodd"),
        "stroke-width" => {
            if let Some(w) = strip_var(v).and_then(|v| parse_len(v, st.font_size, 1.0)) {
                st.sw = w.max(0.0);
            }
        }
        "stroke-linecap" => {
            st.cap = match v {
                "round" => Cap::Round,
                "square" => Cap::Square,
                _ => Cap::Butt,
            }
        }
        "stroke-linejoin" => {
            st.join = match v {
                "round" => Join::Round,
                "bevel" => Join::Bevel,
                _ => Join::Miter,
            }
        }
        "stroke-miterlimit" => {
            if let Ok(m) = v.parse::<f32>() {
                st.miter = m.max(1.0);
            }
        }
        "stroke-dasharray" => {
            if v == "none" {
                st.dash = Rc::new(Vec::new());
            } else {
                let mut d = num_list(v);
                if d.len() % 2 == 1 {
                    let c = d.clone();
                    d.extend(c);
                }
                st.dash = Rc::new(d);
            }
        }
        "stroke-dashoffset" => {
            if let Some(o) = parse_len(v, st.font_size, 1.0) {
                st.dash_off = o;
            }
        }
        "display" => st.display_none = v.eq_ignore_ascii_case("none"),
        "visibility" => st.visible = !(v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")),
        "color" => {
            if let Some(c) = strip_var(v).and_then(css::parse_color) {
                st.color = c;
            }
        }
        "font-size" => {
            if let Some(s) = parse_len(v, parent.font_size, parent.font_size) {
                if s > 0.0 {
                    st.font_size = s;
                }
            }
        }
        "font-family" => st.font_family = super::style::parse_font_family(v),
        "font-weight" => {
            st.font_weight = match v {
                "bold" | "bolder" => 700,
                "normal" | "lighter" => 400,
                _ => v.parse::<u16>().unwrap_or(400),
            }
        }
        "text-anchor" => {
            st.anchor = match v {
                "middle" => 1,
                "end" => 2,
                _ => 0,
            }
        }
        "clip-path" => {
            if v.starts_with("url(") {
                if let Some(Pnt::Url(id, _)) = parse_paint(v) {
                    st.clip = Some(id);
                }
            } else {
                st.clip = None;
            }
        }
        _ => {}
    }
}

fn parse_style_attr(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for d in s.split(';') {
        if let Some(c) = d.find(':') {
            let k = d[..c].trim().to_ascii_lowercase();
            let mut v = d[c + 1..].trim();
            if let Some(p) = v.find("!important") {
                v = v[..p].trim();
            }
            if !k.is_empty() {
                out.push((k, String::from(v)));
            }
        }
    }
    out
}

// ───────────────────────────── renderer ─────────────────────────────

struct Ctx<'a> {
    dom: &'a Dom,
    rules: &'a [&'a Rule],
    sib: &'a [SibInfo],
    depth: u32,
    w: usize,
    h: usize,
}

impl<'a> Ctx<'a> {
    fn style_for(&self, n: NodeId, parent: &St) -> St {
        let mut st = parent.clone();
        st.opacity = 1.0;
        st.display_none = false;
        st.clip = None;
        let NodeKind::Element(e) = &self.dom.nodes[n].kind else {
            return st;
        };
        // font-size first (em units)
        if let Some(fs) = e.attr("font-size") {
            apply_prop(&mut st, "font-size", fs, parent);
        }
        for (k, v) in &e.attrs {
            if k != "font-size" && is_svg_prop(k) {
                apply_prop(&mut st, k, v, parent);
            }
        }
        if !self.rules.is_empty() {
            let cx = MatchCtx { dom: self.dom, sib: self.sib, focused: None, ui: Default::default() };
            let mut matched: Vec<(u32, usize)> = Vec::new();
            for (ri, r) in self.rules.iter().enumerate() {
                let mut best: Option<u32> = None;
                for sel in &r.selectors {
                    if sel.pseudo_elem.is_none() && css::matches_selector(&cx, n, sel) {
                        best = Some(best.map_or(sel.specificity, |b| b.max(sel.specificity)));
                    }
                }
                if let Some(s) = best {
                    matched.push((s, ri));
                }
            }
            matched.sort();
            for imp in [false, true] {
                for &(_, ri) in &matched {
                    for d in &self.rules[ri].decls {
                        if d.important == imp && is_svg_prop(&d.name) {
                            apply_prop(&mut st, &d.name, &d.value, parent);
                        }
                    }
                }
            }
        }
        if let Some(s) = e.attr("style") {
            for (k, v) in parse_style_attr(s) {
                if is_svg_prop(&k) {
                    apply_prop(&mut st, &k, &v, parent);
                }
            }
        }
        st
    }

    fn attr(&self, n: NodeId, name: &str) -> Option<&'a str> {
        self.dom.attr(n, name)
    }

    fn len_attr(&self, n: NodeId, name: &str, st: &St, pct_ref: f32) -> Option<f32> {
        self.attr(n, name).and_then(|v| parse_len(v, st.font_size, pct_ref))
    }

    fn href_target(&self, n: NodeId) -> Option<NodeId> {
        let h = self.attr(n, "href").or_else(|| self.attr(n, "xlink:href"))?;
        let id = h.trim().strip_prefix('#')?;
        self.dom.find_by_id(id)
    }

    fn render_children(&mut self, surf: &mut Surface, n: NodeId, ctm: Tf, st: &St, vp: (f32, f32), mask: Option<&[u8]>) {
        let kids = self.dom.nodes[n].children.clone();
        for c in kids {
            self.render_node(surf, c, ctm, st, vp, mask);
        }
    }

    fn render_node(&mut self, surf: &mut Surface, n: NodeId, ctm: Tf, parent: &St, vp: (f32, f32), mask: Option<&[u8]>) {
        if self.depth > 48 {
            return;
        }
        let NodeKind::Element(e) = &self.dom.nodes[n].kind else {
            return;
        };
        let tag = e.tag.as_str();
        match tag {
            "defs" | "symbol" | "clippath" | "mask" | "lineargradient" | "radialgradient" | "pattern" | "marker" | "style" | "title" | "desc"
            | "metadata" | "script" | "filter" | "foreignobject" | "image" | "stop" | "font" | "animate" | "animatetransform" | "set" => return,
            _ => {}
        }
        let st = self.style_for(n, parent);
        if st.display_none {
            return;
        }
        let mut ctm = ctm;
        if let Some(t) = e.attr("transform") {
            ctm = ctm.mul(parse_transform(t));
        }
        // clip path → mask
        let clip_mask: Option<Vec<u8>> = st.clip.as_ref().and_then(|id| self.clip_mask(id, ctm, &st, vp, mask));
        let mask: Option<&[u8]> = match &clip_mask {
            Some(m) => Some(m.as_slice()),
            None => mask,
        };
        let is_group = matches!(tag, "g" | "a" | "svg" | "switch" | "use");
        let layer = is_group && st.opacity < 0.999;
        if layer {
            if st.opacity <= 0.001 {
                return;
            }
            let mut sub = Surface::new(surf.w, surf.h);
            self.depth += 1;
            self.render_inner(&mut sub, n, tag, ctm, &st, vp, mask);
            self.depth -= 1;
            surf.composite(&sub, st.opacity);
        } else {
            self.depth += 1;
            self.render_inner(surf, n, tag, ctm, &st, vp, mask);
            self.depth -= 1;
        }
    }

    fn render_inner(&mut self, surf: &mut Surface, n: NodeId, tag: &str, ctm: Tf, st: &St, vp: (f32, f32), mask: Option<&[u8]>) {
        match tag {
            "g" | "a" | "switch" => self.render_children(surf, n, ctm, st, vp, mask),
            "svg" => {
                let x = self.len_attr(n, "x", st, vp.0).unwrap_or(0.0);
                let y = self.len_attr(n, "y", st, vp.1).unwrap_or(0.0);
                let w = self.len_attr(n, "width", st, vp.0).unwrap_or(vp.0);
                let h = self.len_attr(n, "height", st, vp.1).unwrap_or(vp.1);
                let (tf, nvp) = viewport_tf(self.dom, n, w, h);
                self.render_children(surf, n, ctm.mul(Tf::translate(x, y)).mul(tf), st, nvp, mask);
            }
            "use" => {
                let Some(t) = self.href_target(n) else { return };
                if self.dom.ancestors_inclusive(n).contains(&t) {
                    return;
                }
                let x = self.len_attr(n, "x", st, vp.0).unwrap_or(0.0);
                let y = self.len_attr(n, "y", st, vp.1).unwrap_or(0.0);
                let ctm = ctm.mul(Tf::translate(x, y));
                let ttag = self.dom.tag(t);
                if ttag == "symbol" || ttag == "svg" {
                    let w = self.len_attr(n, "width", st, vp.0).or_else(|| self.len_attr(t, "width", st, vp.0)).unwrap_or(vp.0);
                    let h = self.len_attr(n, "height", st, vp.1).or_else(|| self.len_attr(t, "height", st, vp.1)).unwrap_or(vp.1);
                    let sst = self.style_for(t, st);
                    if sst.display_none && ttag == "svg" {
                        return;
                    }
                    let mut ctm2 = ctm;
                    if let Some(tr) = self.attr(t, "transform") {
                        ctm2 = ctm2.mul(parse_transform(tr));
                    }
                    let (tf, nvp) = viewport_tf(self.dom, t, w, h);
                    self.depth += 1;
                    self.render_children(surf, t, ctm2.mul(tf), &sst, nvp, mask);
                    self.depth -= 1;
                } else {
                    self.depth += 1;
                    self.render_node(surf, t, ctm, st, vp, mask);
                    self.depth -= 1;
                }
            }
            "text" => self.render_text(surf, n, ctm, st, vp, mask),
            _ => {
                if let Some(segs) = self.shape_segs(n, tag, st, vp) {
                    self.draw_shape(surf, &segs, ctm, st, vp, mask);
                }
            }
        }
    }

    fn shape_segs(&self, n: NodeId, tag: &str, st: &St, vp: (f32, f32)) -> Option<Vec<Seg>> {
        let diag = sqrtf((vp.0 * vp.0 + vp.1 * vp.1) / 2.0);
        let mut s = Vec::new();
        match tag {
            "path" => {
                let d = self.attr(n, "d")?;
                s = parse_path(d);
            }
            "rect" => {
                let x = self.len_attr(n, "x", st, vp.0).unwrap_or(0.0);
                let y = self.len_attr(n, "y", st, vp.1).unwrap_or(0.0);
                let w = self.len_attr(n, "width", st, vp.0)?;
                let h = self.len_attr(n, "height", st, vp.1)?;
                if w <= 0.0 || h <= 0.0 {
                    return None;
                }
                let rxa = self.len_attr(n, "rx", st, vp.0);
                let rya = self.len_attr(n, "ry", st, vp.1);
                let mut rx = rxa.or(rya).unwrap_or(0.0).max(0.0);
                let mut ry = rya.or(rxa).unwrap_or(0.0).max(0.0);
                rx = rx.min(w / 2.0);
                ry = ry.min(h / 2.0);
                if rx > 0.0 && ry > 0.0 {
                    let (kx, ky) = (rx * KAPPA, ry * KAPPA);
                    s.push(Seg::M(x + rx, y));
                    s.push(Seg::L(x + w - rx, y));
                    s.push(Seg::C(x + w - rx + kx, y, x + w, y + ry - ky, x + w, y + ry));
                    s.push(Seg::L(x + w, y + h - ry));
                    s.push(Seg::C(x + w, y + h - ry + ky, x + w - rx + kx, y + h, x + w - rx, y + h));
                    s.push(Seg::L(x + rx, y + h));
                    s.push(Seg::C(x + rx - kx, y + h, x, y + h - ry + ky, x, y + h - ry));
                    s.push(Seg::L(x, y + ry));
                    s.push(Seg::C(x, y + ry - ky, x + rx - kx, y, x + rx, y));
                    s.push(Seg::Z);
                } else {
                    s.push(Seg::M(x, y));
                    s.push(Seg::L(x + w, y));
                    s.push(Seg::L(x + w, y + h));
                    s.push(Seg::L(x, y + h));
                    s.push(Seg::Z);
                }
            }
            "circle" => {
                let cx = self.len_attr(n, "cx", st, vp.0).unwrap_or(0.0);
                let cy = self.len_attr(n, "cy", st, vp.1).unwrap_or(0.0);
                let r = self.len_attr(n, "r", st, diag)?;
                if r <= 0.0 {
                    return None;
                }
                ellipse_segs(&mut s, cx, cy, r, r);
            }
            "ellipse" => {
                let cx = self.len_attr(n, "cx", st, vp.0).unwrap_or(0.0);
                let cy = self.len_attr(n, "cy", st, vp.1).unwrap_or(0.0);
                let rxa = self.len_attr(n, "rx", st, vp.0);
                let rya = self.len_attr(n, "ry", st, vp.1);
                let rx = rxa.or(rya)?;
                let ry = rya.or(rxa)?;
                if rx <= 0.0 || ry <= 0.0 {
                    return None;
                }
                ellipse_segs(&mut s, cx, cy, rx, ry);
            }
            "line" => {
                let x1 = self.len_attr(n, "x1", st, vp.0).unwrap_or(0.0);
                let y1 = self.len_attr(n, "y1", st, vp.1).unwrap_or(0.0);
                let x2 = self.len_attr(n, "x2", st, vp.0).unwrap_or(0.0);
                let y2 = self.len_attr(n, "y2", st, vp.1).unwrap_or(0.0);
                s.push(Seg::M(x1, y1));
                s.push(Seg::L(x2, y2));
            }
            "polyline" | "polygon" => {
                let pts = num_list(self.attr(n, "points")?);
                if pts.len() < 4 {
                    return None;
                }
                s.push(Seg::M(pts[0], pts[1]));
                for c in pts[2..].chunks_exact(2) {
                    s.push(Seg::L(c[0], c[1]));
                }
                if tag == "polygon" {
                    s.push(Seg::Z);
                }
            }
            _ => return None,
        }
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    fn resolve_paint(&self, p: &Pnt, st: &St, op: f32, bbox: (f32, f32, f32, f32), ctm: Tf, vp: (f32, f32)) -> Option<Src> {
        let solid = |c: Color| {
            let a = c.a as f32 / 255.0 * op;
            if a <= 0.0 {
                return None;
            }
            Some(Src::Solid([c.r as f32 / 255.0 * a, c.g as f32 / 255.0 * a, c.b as f32 / 255.0 * a, a]))
        };
        match p {
            Pnt::None => None,
            Pnt::Color(c) => solid(*c),
            Pnt::Current => solid(st.color),
            Pnt::Url(id, fb) => match self.dom.find_by_id(id).and_then(|g| self.gradient(g, st, op, bbox, ctm, vp)) {
                Some(s) => Some(s),
                None => fb.and_then(solid),
            },
        }
    }

    fn gradient(&self, g: NodeId, st: &St, op: f32, bbox: (f32, f32, f32, f32), ctm: Tf, vp: (f32, f32)) -> Option<Src> {
        let tag = self.dom.tag(g);
        let radial = match tag {
            "lineargradient" => false,
            "radialgradient" => true,
            _ => return None,
        };
        // href chain
        let mut chain = vec![g];
        let mut cur = g;
        for _ in 0..8 {
            match self.href_target(cur) {
                Some(t) if !chain.contains(&t) => {
                    chain.push(t);
                    cur = t;
                }
                _ => break,
            }
        }
        let attr = |name: &str| chain.iter().find_map(|&c| self.dom.attr(c, name));
        let user = attr("gradientunits").or_else(|| attr("gradientUnits")).map(|v| v == "userSpaceOnUse").unwrap_or(false);
        // stops
        let stop_node = chain.iter().copied().find(|&c| self.dom.element_children(c).any(|k| self.dom.tag(k) == "stop"))?;
        let mut stops: Vec<(f32, [f32; 4])> = Vec::new();
        for k in self.dom.element_children(stop_node) {
            if self.dom.tag(k) != "stop" {
                continue;
            }
            let mut off = self.dom.attr(k, "offset").and_then(parse_opacity).unwrap_or(0.0);
            if let Some(&(p, _)) = stops.last() {
                off = off.max(p);
            }
            let mut color = Color::BLACK;
            let mut sop = 1.0f32;
            let mut props: Vec<(String, String)> = Vec::new();
            if let Some(c) = self.dom.attr(k, "stop-color") {
                props.push((String::from("stop-color"), String::from(c)));
            }
            if let Some(c) = self.dom.attr(k, "stop-opacity") {
                props.push((String::from("stop-opacity"), String::from(c)));
            }
            // CSS rules for stops (class-based gradients)
            if !self.rules.is_empty() {
                let cx = MatchCtx { dom: self.dom, sib: self.sib, focused: None, ui: Default::default() };
                for r in self.rules.iter() {
                    if r.selectors.iter().any(|s| s.pseudo_elem.is_none() && css::matches_selector(&cx, k, s)) {
                        for d in &r.decls {
                            if d.name == "stop-color" || d.name == "stop-opacity" {
                                props.push((d.name.clone(), d.value.clone()));
                            }
                        }
                    }
                }
            }
            if let Some(s) = self.dom.attr(k, "style") {
                props.extend(parse_style_attr(s));
            }
            for (pk, pv) in &props {
                match pk.as_str() {
                    "stop-color" => {
                        let pv = strip_var(pv).unwrap_or("");
                        if pv.eq_ignore_ascii_case("currentcolor") {
                            color = st.color;
                        } else if let Some(c) = css::parse_color(pv) {
                            color = c;
                        }
                    }
                    "stop-opacity" => {
                        if let Some(o) = parse_opacity(pv) {
                            sop = o;
                        }
                    }
                    _ => {}
                }
            }
            let a = color.a as f32 / 255.0 * sop * op;
            stops.push((off, [color.r as f32 / 255.0, color.g as f32 / 255.0, color.b as f32 / 255.0, a]));
        }
        if stops.is_empty() {
            return None;
        }
        let premul = |c: [f32; 4]| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        if stops.len() == 1 {
            return Some(Src::Solid(premul(stops[0].1)));
        }
        let mut lut = Vec::with_capacity(256);
        for i in 0..256 {
            let t = i as f32 / 255.0;
            let c = if t <= stops[0].0 {
                stops[0].1
            } else if t >= stops[stops.len() - 1].0 {
                stops[stops.len() - 1].1
            } else {
                let mut c = stops[stops.len() - 1].1;
                for w in stops.windows(2) {
                    if t >= w[0].0 && t <= w[1].0 {
                        let span = (w[1].0 - w[0].0).max(1e-6);
                        let f = (t - w[0].0) / span;
                        let mut m = [0f32; 4];
                        for k in 0..4 {
                            m[k] = w[0].1[k] + (w[1].1[k] - w[0].1[k]) * f;
                        }
                        c = m;
                        break;
                    }
                }
                c
            };
            lut.push(premul(c));
        }
        // geometry
        let (bx, by, bw, bh) = bbox;
        if !user && (bw <= 0.0 || bh <= 0.0) {
            return None;
        }
        let coord = |name: &str, def: f32, pref: f32| -> f32 {
            match attr(name) {
                Some(v) => {
                    let v = v.trim();
                    if user {
                        parse_len(v, st.font_size, pref).unwrap_or(def)
                    } else if let Some(p) = v.strip_suffix('%') {
                        p.trim().parse::<f32>().map(|x| x / 100.0).unwrap_or(def)
                    } else {
                        v.parse::<f32>().unwrap_or(def)
                    }
                }
                None => def,
            }
        };
        let (rw, rh) = if user { (vp.0, vp.1) } else { (1.0, 1.0) };
        let rd = if user { sqrtf((vp.0 * vp.0 + vp.1 * vp.1) / 2.0) } else { 1.0 };
        let gv: [f32; 5] = if radial {
            let cx = coord("cx", 0.5 * rw, rw);
            let cy = coord("cy", 0.5 * rh, rh);
            let r = coord("r", 0.5 * rd, rd);
            let mut fx = coord("fx", cx, rw);
            let mut fy = coord("fy", cy, rh);
            // keep the focal point inside the circle
            let dx = fx - cx;
            let dy = fy - cy;
            let dl = sqrtf(dx * dx + dy * dy);
            if dl > r * 0.99 && dl > 0.0 {
                fx = cx + dx / dl * r * 0.99;
                fy = cy + dy / dl * r * 0.99;
            }
            if r <= 0.0 {
                return Some(Src::Solid(lut[255]));
            }
            [cx, cy, r, fx, fy]
        } else {
            [coord("x1", 0.0, rw), coord("y1", 0.0, rh), coord("x2", rw, rw), coord("y2", 0.0, rh), 0.0]
        };
        let mut m = ctm;
        if !user {
            m = m.mul(Tf::translate(bx, by)).mul(Tf::scale(bw, bh));
        }
        if let Some(t) = attr("gradienttransform").or_else(|| attr("gradientTransform")) {
            m = m.mul(parse_transform(t));
        }
        let inv = m.invert()?;
        let spread = match attr("spreadmethod").or_else(|| attr("spreadMethod")) {
            Some("reflect") => 1,
            Some("repeat") => 2,
            _ => 0,
        };
        Some(Src::Grad { inv, radial, g: gv, spread, lut })
    }

    fn draw_shape(&mut self, surf: &mut Surface, segs: &[Seg], ctm: Tf, st: &St, vp: (f32, f32), mask: Option<&[u8]>) {
        if !st.visible {
            return;
        }
        let bbox = seg_bbox(segs);
        let polys = flatten(segs, &ctm);
        if polys.is_empty() {
            return;
        }
        let op = st.opacity;
        if let Some(src) = self.resolve_paint(&st.fill, st, st.fill_op * op, bbox, ctm, vp) {
            let mut edges = Vec::new();
            for (pts, _) in &polys {
                push_poly_edges(&mut edges, pts);
            }
            surf.fill_edges(&mut edges, st.evenodd, &src, 1.0, mask);
        }
        if st.sw > 0.0 {
            // stroke gradients use the fill bbox too
            if let Some(src) = self.resolve_paint(&st.stroke, st, st.stroke_op * op, bbox, ctm, vp) {
                let scale = ctm.scale_factor();
                let mut dw = st.sw * scale;
                let mut alpha = 1.0;
                if dw < 1.0 {
                    alpha = dw.max(0.05);
                    dw = 1.0;
                }
                let mut sp = polys.clone();
                if !st.dash.is_empty() {
                    let d: Vec<f32> = st.dash.iter().map(|v| v * scale).collect();
                    sp = apply_dashes(sp, &d, st.dash_off * scale);
                }
                let mut edges = stroke_edges(&sp, dw / 2.0, st.cap, st.join, st.miter);
                surf.fill_edges(&mut edges, false, &src, alpha, mask);
            }
        }
    }

    fn clip_mask(&mut self, id: &str, ctm: Tf, st: &St, vp: (f32, f32), outer: Option<&[u8]>) -> Option<Vec<u8>> {
        let cp = self.dom.find_by_id(id)?;
        if self.dom.tag(cp) != "clippath" || self.depth > 32 {
            return None;
        }
        if self.dom.attr(cp, "clippathunits").or_else(|| self.dom.attr(cp, "clipPathUnits")) == Some("objectBoundingBox") {
            return None; // unsupported: render unclipped
        }
        let mut ctm = ctm;
        if let Some(t) = self.dom.attr(cp, "transform") {
            ctm = ctm.mul(parse_transform(t));
        }
        let mut surf = Surface::new(self.w, self.h);
        let white = Src::Solid([1.0, 1.0, 1.0, 1.0]);
        let kids: Vec<NodeId> = self.dom.element_children(cp).collect();
        let base = St::root(st.color);
        for k in kids {
            let tag = String::from(self.dom.tag(k));
            let mut kst = self.style_for(k, &base);
            if kst.display_none {
                continue;
            }
            let mut kctm = ctm;
            if let Some(t) = self.dom.attr(k, "transform") {
                kctm = kctm.mul(parse_transform(t));
            }
            let (node, ntag) = if tag == "use" {
                match self.href_target(k) {
                    Some(t) => {
                        let x = self.len_attr(k, "x", &kst, vp.0).unwrap_or(0.0);
                        let y = self.len_attr(k, "y", &kst, vp.1).unwrap_or(0.0);
                        kctm = kctm.mul(Tf::translate(x, y));
                        if let Some(tt) = self.dom.attr(t, "transform") {
                            kctm = kctm.mul(parse_transform(tt));
                        }
                        kst = self.style_for(t, &kst);
                        (t, String::from(self.dom.tag(t)))
                    }
                    None => continue,
                }
            } else {
                (k, tag)
            };
            if let Some(segs) = self.shape_segs(node, &ntag, &kst, vp) {
                let polys = flatten(&segs, &kctm);
                let mut edges = Vec::new();
                for (pts, _) in &polys {
                    push_poly_edges(&mut edges, pts);
                }
                surf.fill_edges(&mut edges, kst.clip_evenodd, &white, 1.0, None);
            }
        }
        let mut m: Vec<u8> = (0..self.w * self.h).map(|i| surf.px[i * 4 + 3]).collect();
        if let Some(o) = outer {
            for (a, b) in m.iter_mut().zip(o.iter()) {
                *a = ((*a as u16 * *b as u16) / 255) as u8;
            }
        }
        Some(m)
    }

    fn render_text(&mut self, surf: &mut Surface, n: NodeId, ctm: Tf, st: &St, vp: (f32, f32), mask: Option<&[u8]>) {
        let mut cur = (0.0f32, 0.0f32);
        self.text_node(surf, n, ctm, st, vp, mask, &mut cur, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn text_node(&mut self, surf: &mut Surface, n: NodeId, ctm: Tf, st: &St, vp: (f32, f32), mask: Option<&[u8]>, cur: &mut (f32, f32), is_root: bool) {
        // positioning attributes
        let first = |v: Option<&str>| v.and_then(|s| num_list(s).first().copied());
        if let Some(x) = first(self.attr(n, "x")) {
            cur.0 = x;
        }
        if let Some(y) = first(self.attr(n, "y")) {
            cur.1 = y;
        }
        if let Some(dx) = first(self.attr(n, "dx")) {
            cur.0 += dx;
        }
        if let Some(dy) = first(self.attr(n, "dy")) {
            cur.1 += dy;
        }
        let _ = is_root;
        let kids = self.dom.nodes[n].children.clone();
        for c in kids {
            match &self.dom.nodes[c].kind {
                NodeKind::Text(t) => {
                    let txt = super::dom::collapse_ws(t);
                    if txt.trim().is_empty() {
                        continue;
                    }
                    let txt = String::from(txt.trim_matches('\n'));
                    self.draw_text_run(surf, &txt, ctm, st, vp, mask, cur);
                }
                NodeKind::Element(e) if e.tag == "tspan" || e.tag == "a" || e.tag == "textpath" => {
                    let cst = self.style_for(c, st);
                    if cst.display_none {
                        continue;
                    }
                    self.text_node(surf, c, ctm, &cst, vp, mask, cur, false);
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_run(&mut self, surf: &mut Surface, text: &str, ctm: Tf, st: &St, vp: (f32, f32), mask: Option<&[u8]>, cur: &mut (f32, f32)) {
        let scale = ctm.scale_factor().max(0.01);
        let dev_size = st.font_size * scale;
        let sel = webfont::select(st.font_family, dev_size, st.font_weight, false);
        let tw = sel.measure(text);
        let uw = tw / scale;
        let mut ux = cur.0;
        match st.anchor {
            1 => ux -= uw / 2.0,
            2 => ux -= uw,
            _ => {}
        }
        cur.0 = ux + uw;
        if !st.visible || dev_size < 1.0 {
            return;
        }
        let (dx, dy) = ctm.apply(ux, cur.1);
        let asc = sel.ascent();
        let desc = sel.descent();
        let cw = (ceilf(tw) as i32 + 6).clamp(1, 4096);
        let ch = (ceilf(asc + desc) as i32 + 6).clamp(1, 2048);
        let fx = floorf(dx);
        let fy = floorf(dy - asc) - 3.0;
        let mut canvas = Canvas::new(cw as usize, ch as usize, PixelFormat::Rgbx);
        webfont::draw(&mut canvas, 3.0 + (dx - fx), (dy - fy) as i32, text, sel, Color::WHITE, 0.0);
        let bbox = (ux, cur.1 - st.font_size, uw, st.font_size * 1.2);
        // fill as polygon-free coverage blit
        let Some(src) = self.resolve_paint(&st.fill, st, st.fill_op * st.opacity, bbox, ctm, vp) else { return };
        let (w, h) = (surf.w as i32, surf.h as i32);
        for yy in 0..ch {
            let ty = fy as i32 + yy;
            if ty < 0 || ty >= h {
                continue;
            }
            for xx in 0..cw {
                let tx = fx as i32 + xx - 3;
                if tx < 0 || tx >= w {
                    continue;
                }
                let cov = (canvas.pixels[(yy * cw + xx) as usize] & 0xff) as f32 / 255.0;
                if cov <= 0.002 {
                    continue;
                }
                let mut c = cov;
                let idx = ty as usize * surf.w + tx as usize;
                if let Some(m) = mask {
                    c *= m[idx] as f32 / 255.0;
                }
                let s = src.at(tx as f32 + 0.5, ty as f32 + 0.5);
                let sa = s[3] * c;
                let o = idx * 4;
                let inv = 1.0 - sa;
                for k in 0..3 {
                    surf.px[o + k] = (s[k] * c * 255.0 + surf.px[o + k] as f32 * inv).clamp(0.0, 255.0) as u8;
                }
                surf.px[o + 3] = (sa * 255.0 + surf.px[o + 3] as f32 * inv).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn parse_viewbox(dom: &Dom, n: NodeId) -> Option<(f32, f32, f32, f32)> {
    let v = dom.attr(n, "viewbox").or_else(|| dom.attr(n, "viewBox"))?;
    let nums = num_list(v);
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

/// Transform mapping the element's viewBox into a `w × h` viewport, and the new viewport size
/// in user units (for percentages).
fn viewport_tf(dom: &Dom, n: NodeId, w: f32, h: f32) -> (Tf, (f32, f32)) {
    let Some((mx, my, vw, vh)) = parse_viewbox(dom, n) else {
        return (Tf::ID, (w, h));
    };
    let par = dom.attr(n, "preserveaspectratio").or_else(|| dom.attr(n, "preserveAspectRatio")).unwrap_or("xMidYMid meet");
    let par = par.trim();
    let sx = w / vw;
    let sy = h / vh;
    if par.starts_with("none") {
        return (Tf::scale(sx, sy).mul(Tf::translate(-mx, -my)), (vw, vh));
    }
    let slice = par.contains("slice");
    let s = if slice { sx.max(sy) } else { sx.min(sy) };
    let al = par.split_whitespace().next().unwrap_or("xMidYMid");
    let ax = if al.contains("xMin") {
        0.0
    } else if al.contains("xMax") {
        1.0
    } else {
        0.5
    };
    let ay = if al.contains("YMin") {
        0.0
    } else if al.contains("YMax") {
        1.0
    } else {
        0.5
    };
    let tx = (w - vw * s) * ax;
    let ty = (h - vh * s) * ay;
    (Tf::translate(tx, ty).mul(Tf::scale(s, s)).mul(Tf::translate(-mx, -my)), (vw, vh))
}

pub const MAX_DIM: u32 = 2048;

/// Renders the `<svg>` element `root` of `dom` into a `w × h` straight-alpha RGBA buffer.
/// `color` is the inherited CSS color (for `currentColor`); `rules` are CSS rules that may
/// style SVG properties; `natural` (standalone images) makes a viewBox-less SVG scale from its
/// natural size.
pub fn render(dom: &Dom, root: NodeId, w: u32, h: u32, color: Color, rules: &[&Rule], sib: &[SibInfo], natural: Option<(f32, f32)>) -> Vec<u8> {
    let w = w.clamp(1, MAX_DIM) as usize;
    let h = h.clamp(1, MAX_DIM) as usize;
    let mut surf = Surface::new(w, h);
    let mut cx = Ctx { dom, rules, sib, depth: 0, w, h };
    let st0 = St::root(color);
    let st = cx.style_for(root, &st0);
    if st.display_none {
        return surf.into_rgba();
    }
    let (mut tf, vp) = viewport_tf(dom, root, w as f32, h as f32);
    if parse_viewbox(dom, root).is_none() {
        if let Some((nw, nh)) = natural {
            if nw > 0.0 && nh > 0.0 {
                tf = Tf::scale(w as f32 / nw, h as f32 / nh);
            }
        }
    }
    if let Some(t) = dom.attr(root, "transform") {
        tf = parse_transform(t).mul(tf);
    }
    let clip_mask = st.clip.as_ref().and_then(|id| cx.clip_mask(id, tf, &st, vp, None));
    if st.opacity < 0.999 {
        let mut sub = Surface::new(w, h);
        cx.render_children(&mut sub, root, tf, &st, vp, clip_mask.as_deref());
        surf.composite(&sub, st.opacity);
    } else {
        cx.render_children(&mut surf, root, tf, &st, vp, clip_mask.as_deref());
    }
    surf.into_rgba()
}

/// Natural size of an `<svg>` element: width/height attributes, else the viewBox (scaled to
/// the given width/height if only one is set), else 300×150.
pub fn natural_size(dom: &Dom, root: NodeId) -> (f32, f32) {
    let len = |name: &str| dom.attr(root, name).filter(|v| !v.trim().ends_with('%')).and_then(|v| parse_len(v, 16.0, 0.0)).filter(|v| *v > 0.0);
    let w = len("width");
    let h = len("height");
    let vb = parse_viewbox(dom, root);
    match (w, h, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((_, _, vw, vh))) => (w, w * vh / vw),
        (None, Some(h), Some((_, _, vw, vh))) => (h * vw / vh, h),
        (None, None, Some((_, _, vw, vh))) => (vw, vh),
        (Some(w), None, None) => (w, 150.0),
        (None, Some(h), None) => (300.0, h),
        _ => (300.0, 150.0),
    }
}

/// A parsed standalone SVG document (from `<img src=*.svg>`, CSS `url()` or a `data:` URI).
pub struct SvgDoc {
    pub dom: Dom,
    pub root: NodeId,
    pub rules: Vec<Rule>,
    pub sib: Vec<SibInfo>,
    pub w: f32,
    pub h: f32,
}

impl SvgDoc {
    pub fn parse(src: &str) -> Option<SvgDoc> {
        let lower_head: String = src.chars().take(2048).collect::<String>().to_ascii_lowercase();
        if !lower_head.contains("<svg") {
            return None;
        }
        let cleaned = src.replace("<![CDATA[", "").replace("]]>", "");
        let dom = super::dom::parse_document(&cleaned);
        let root = dom.find(0, &|d: &Dom, n| d.tag(n) == "svg")?;
        let mut rules = Vec::new();
        for s in dom.find_all(root, &|d: &Dom, n| d.tag(n) == "style") {
            let sheet = css::parse_stylesheet(&dom.text_content(s));
            for r in sheet.rules {
                if r.media.is_empty() && r.decls.iter().any(|d| is_svg_prop(&d.name)) {
                    rules.push(r);
                }
            }
        }
        let sib = if rules.is_empty() { Vec::new() } else { css::compute_sib_info(&dom) };
        let (w, h) = natural_size(&dom, root);
        Some(SvgDoc { dom, root, rules, sib, w, h })
    }

    pub fn render(&self, w: u32, h: u32, color: Color) -> Vec<u8> {
        let rules: Vec<&Rule> = self.rules.iter().collect();
        render(&self.dom, self.root, w, h, color, &rules, &self.sib, Some((self.w, self.h)))
    }
}

/// Decodes a `data:` URI into (mime, bytes).
pub fn decode_data_uri(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    let meta = &rest[..comma];
    let data = &rest[comma + 1..];
    let base64 = meta.ends_with(";base64");
    let mime = meta.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let bytes = if base64 { b64_decode(data) } else { percent_decode(data) };
    Some((mime, bytes))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hex = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}
