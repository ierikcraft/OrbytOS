//! Page renderer: runs a page's content streams (and its annotation appearances) into a
//! white `Canvas`. Paths, clipping, strokes and glyph outlines share the anti-aliased
//! scanline rasterizer of the SVG engine.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use orbyt_gfx::{blend_packed, webfont, Canvas, Color, PixelFormat, Rect};

use super::font::Font;
use super::func::{powf, Func};
use super::{parse_obj, Dict, Doc, Lexer, Obj, Stream, Tok};
use crate::web::svg::{apply_dashes, flatten, push_poly_edges, rasterize, sqrtf, stroke_edges, Cap, Edge, Join, Seg, Tf, P};

// ───────────────────────────── colour ─────────────────────────────

#[derive(Clone)]
enum Cs {
    Gray,
    Rgb,
    Cmyk,
    Lab([f32; 3], [f32; 4]),
    Indexed(Rc<Cs>, usize, Rc<Vec<u8>>),
    Sep(usize, Rc<Cs>, Option<Rc<Func>>),
    Pattern(Option<Rc<Cs>>),
}

fn clamp01(v: f32) -> f32 {
    if v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

fn to8(v: f32) -> u8 {
    (clamp01(v) * 255.0 + 0.5) as u8
}

impl Cs {
    fn n(&self) -> usize {
        match self {
            Cs::Gray | Cs::Indexed(..) | Cs::Pattern(_) => 1,
            Cs::Rgb | Cs::Lab(..) => 3,
            Cs::Cmyk => 4,
            Cs::Sep(n, ..) => *n,
        }
    }

    fn initial(&self) -> Vec<f32> {
        match self {
            Cs::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
            Cs::Sep(n, ..) => vec![1.0; *n],
            Cs::Lab(..) => vec![0.0, 0.0, 0.0],
            other => vec![0.0; other.n()],
        }
    }

    fn rgb(&self, c: &[f32]) -> [u8; 3] {
        let g = |i: usize| c.get(i).copied().unwrap_or(0.0);
        match self {
            Cs::Gray => {
                let v = to8(g(0));
                [v, v, v]
            }
            Cs::Rgb => [to8(g(0)), to8(g(1)), to8(g(2))],
            Cs::Cmyk => {
                let k = clamp01(g(3));
                [to8((1.0 - clamp01(g(0))) * (1.0 - k)), to8((1.0 - clamp01(g(1))) * (1.0 - k)), to8((1.0 - clamp01(g(2))) * (1.0 - k))]
            }
            Cs::Lab(wp, _) => {
                let l = g(0);
                let fy = (l + 16.0) / 116.0;
                let fx = fy + g(1) / 500.0;
                let fz = fy - g(2) / 200.0;
                let inv = |t: f32| if t > 6.0 / 29.0 { t * t * t } else { 3.0 * (6.0 / 29.0) * (6.0 / 29.0) * (t - 4.0 / 29.0) };
                let x = wp[0] * inv(fx);
                let y = wp[1] * inv(fy);
                let z = wp[2] * inv(fz);
                let r = 3.2406 * x - 1.5372 * y - 0.4986 * z;
                let gg = -0.9689 * x + 1.8758 * y + 0.0415 * z;
                let b = 0.0557 * x - 0.2040 * y + 1.0570 * z;
                let gam = |v: f32| {
                    let v = clamp01(v);
                    if v <= 0.0031308 {
                        12.92 * v
                    } else {
                        1.055 * powf(v, 1.0 / 2.4) - 0.055
                    }
                };
                [to8(gam(r)), to8(gam(gg)), to8(gam(b))]
            }
            Cs::Indexed(base, hival, lut) => {
                let i = (g(0).max(0.0) as usize).min(*hival);
                let n = base.n();
                let comps: Vec<f32> = (0..n).map(|k| *lut.get(i * n + k).unwrap_or(&0) as f32 / 255.0).collect();
                let comps = match &**base {
                    Cs::Lab(_, range) => vec![comps[0] * 100.0, range[0] + comps[1] * (range[1] - range[0]), range[2] + comps[2] * (range[3] - range[2])],
                    _ => comps,
                };
                base.rgb(&comps)
            }
            Cs::Sep(_, alt, f) => match f {
                Some(f) => {
                    let mut out = Vec::with_capacity(4);
                    f.eval(c, &mut out);
                    alt.rgb(&out)
                }
                None => {
                    let v = to8(1.0 - g(0));
                    [v, v, v]
                }
            },
            Cs::Pattern(_) => [0, 0, 0],
        }
    }
}

fn parse_cs(doc: &Doc, o: &Obj, res: &Dict, depth: u32) -> Cs {
    if depth > 8 {
        return Cs::Gray;
    }
    let o = doc.res(o);
    match &o {
        Obj::Name(n) => match n.as_str() {
            "DeviceGray" | "G" | "CalGray" => Cs::Gray,
            "DeviceRGB" | "RGB" | "CalRGB" => Cs::Rgb,
            "DeviceCMYK" | "CMYK" => Cs::Cmyk,
            "Pattern" => Cs::Pattern(None),
            other => {
                let csd = doc.dget(res, "ColorSpace");
                match csd.as_dict().and_then(|d| d.get(other)) {
                    Some(v) => parse_cs(doc, v, res, depth + 1),
                    None => Cs::Gray,
                }
            }
        },
        Obj::Arr(a) => {
            let fam = a.first().and_then(|x| x.as_name()).unwrap_or("");
            match fam {
                "DeviceGray" | "CalGray" | "G" => Cs::Gray,
                "DeviceRGB" | "CalRGB" | "RGB" => Cs::Rgb,
                "DeviceCMYK" | "CMYK" => Cs::Cmyk,
                "Lab" => {
                    let d = a.get(1).map(|x| doc.res(x)).unwrap_or(Obj::Null);
                    let dd = d.as_dict().cloned().unwrap_or_default();
                    let wp = doc.nums(&dd, "WhitePoint").unwrap_or_else(|| vec![0.9505, 1.0, 1.089]);
                    let r = doc.nums(&dd, "Range").unwrap_or_else(|| vec![-100.0, 100.0, -100.0, 100.0]);
                    Cs::Lab([wp[0], *wp.get(1).unwrap_or(&1.0), *wp.get(2).unwrap_or(&1.0)], [r[0], r[1], r[2], r[3]])
                }
                "ICCBased" => {
                    let s = a.get(1).map(|x| doc.res(x)).unwrap_or(Obj::Null);
                    let d = s.as_dict().cloned().unwrap_or_default();
                    if let Some(alt) = d.get("Alternate") {
                        let c = parse_cs(doc, alt, res, depth + 1);
                        if !matches!(c, Cs::Pattern(_)) {
                            return c;
                        }
                    }
                    match doc.num(&d, "N").unwrap_or(3.0) as i32 {
                        1 => Cs::Gray,
                        4 => Cs::Cmyk,
                        _ => Cs::Rgb,
                    }
                }
                "Indexed" | "I" => {
                    let base = a.get(1).map(|b| parse_cs(doc, b, res, depth + 1)).unwrap_or(Cs::Rgb);
                    let hival = a.get(2).map(|x| doc.res(x)).and_then(|x| x.as_int()).unwrap_or(255).clamp(0, 4095) as usize;
                    let lut = match a.get(3).map(|x| doc.res(x)) {
                        Some(Obj::Str(s)) => s,
                        Some(Obj::Stream(st)) => doc.decode(&st),
                        _ => Vec::new(),
                    };
                    Cs::Indexed(Rc::new(base), hival, Rc::new(lut))
                }
                "Separation" | "DeviceN" => {
                    let n = if fam == "Separation" { 1 } else { a.get(1).map(|x| doc.res(x)).and_then(|x| x.as_arr().map(|v| v.len())).unwrap_or(1).max(1) };
                    let alt = a.get(2).map(|b| parse_cs(doc, b, res, depth + 1)).unwrap_or(Cs::Gray);
                    let f = a.get(3).and_then(|x| Func::parse(doc, x)).map(Rc::new);
                    Cs::Sep(n, Rc::new(alt), f)
                }
                "Pattern" => Cs::Pattern(a.get(1).map(|b| Rc::new(parse_cs(doc, b, res, depth + 1)))),
                _ => Cs::Gray,
            }
        }
        _ => Cs::Gray,
    }
}

// ───────────────────────────── shadings ─────────────────────────────

struct Shading {
    kind: i32,
    coords: [f32; 6],
    ext: [bool; 2],
    lut: Vec<[u8; 3]>,
    f1: Option<(Func, Cs, Tf, [f32; 4])>,
    bg: Option<[u8; 3]>,
}

impl Shading {
    fn parse(doc: &Doc, o: &Obj, res: &Dict) -> Option<Shading> {
        let o = doc.res(o);
        let d = o.as_dict()?;
        let kind = doc.num(d, "ShadingType")? as i32;
        let cs = parse_cs(doc, d.get("ColorSpace").unwrap_or(&Obj::Null), res, 0);
        let bg = doc.nums(d, "Background").map(|b| cs.rgb(&b));
        let f = d.get("Function").and_then(|f| Func::parse(doc, f));
        let mut sh = Shading { kind, coords: [0.0; 6], ext: [false, false], lut: Vec::new(), f1: None, bg };
        match kind {
            1 => {
                let dom = doc.nums(d, "Domain").unwrap_or_else(|| vec![0.0, 1.0, 0.0, 1.0]);
                let m = doc.nums(d, "Matrix").unwrap_or_else(|| vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                let tf = Tf { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] };
                let inv = tf.invert()?;
                sh.f1 = Some((f?, cs, inv, [dom[0], dom[1], dom[2], dom[3]]));
            }
            2 | 3 => {
                let c = doc.nums(d, "Coords")?;
                for (i, v) in c.iter().take(6).enumerate() {
                    sh.coords[i] = *v;
                }
                let dom = doc.nums(d, "Domain").unwrap_or_else(|| vec![0.0, 1.0]);
                if let Obj::Arr(e) = doc.dget(d, "Extend") {
                    sh.ext = [e.first().and_then(|x| x.as_bool()).unwrap_or(false), e.get(1).and_then(|x| x.as_bool()).unwrap_or(false)];
                }
                let f = f?;
                let mut out = Vec::with_capacity(4);
                for i in 0..256 {
                    let t = dom[0] + (dom[1] - dom[0]) * i as f32 / 255.0;
                    out.clear();
                    f.eval(&[t], &mut out);
                    sh.lut.push(cs.rgb(&out));
                }
            }
            _ => {
                // Mesh shadings: approximate with a flat colour.
                if sh.bg.is_none() {
                    if let Some(f) = f {
                        let mut out = Vec::new();
                        f.eval(&[0.5], &mut out);
                        sh.bg = Some(cs.rgb(&out));
                    } else {
                        return None;
                    }
                }
            }
        }
        Some(sh)
    }

    fn at(&self, x: f32, y: f32) -> Option<[u8; 3]> {
        match self.kind {
            2 => {
                let [x0, y0, x1, y1, ..] = self.coords;
                let dx = x1 - x0;
                let dy = y1 - y0;
                let den = dx * dx + dy * dy;
                let mut s = if den == 0.0 { 0.0 } else { ((x - x0) * dx + (y - y0) * dy) / den };
                if s < 0.0 {
                    if !self.ext[0] {
                        return None;
                    }
                    s = 0.0;
                }
                if s > 1.0 {
                    if !self.ext[1] {
                        return None;
                    }
                    s = 1.0;
                }
                Some(self.lut[(s * 255.0) as usize])
            }
            3 => {
                let [x0, y0, r0, x1, y1, r1] = self.coords;
                let cdx = x1 - x0;
                let cdy = y1 - y0;
                let dr = r1 - r0;
                let pdx = x - x0;
                let pdy = y - y0;
                let a = cdx * cdx + cdy * cdy - dr * dr;
                let b = pdx * cdx + pdy * cdy + r0 * dr;
                let c = pdx * pdx + pdy * pdy - r0 * r0;
                let mut s;
                if a.abs() < 1e-6 {
                    if b.abs() < 1e-9 {
                        return None;
                    }
                    s = c / (2.0 * b);
                    if r0 + s * dr < 0.0 {
                        return None;
                    }
                } else {
                    let disc = b * b - a * c;
                    if disc < 0.0 {
                        return None;
                    }
                    let sq = sqrtf(disc);
                    s = (b + sq) / a;
                    if r0 + s * dr < 0.0 || (s > 1.0 && !self.ext[1]) {
                        let s2 = (b - sq) / a;
                        if r0 + s2 * dr >= 0.0 && (s > 1.0 && !self.ext[1]) {
                            s = s2;
                        } else if r0 + s * dr < 0.0 {
                            s = s2;
                        }
                    }
                }
                if s < 0.0 {
                    if !self.ext[0] {
                        return None;
                    }
                    s = 0.0;
                }
                if s > 1.0 {
                    if !self.ext[1] {
                        return None;
                    }
                    s = 1.0;
                }
                Some(self.lut[(s * 255.0) as usize])
            }
            1 => {
                let (f, cs, inv, dom) = self.f1.as_ref()?;
                let (u, v) = inv.apply(x, y);
                if u < dom[0] || u > dom[1] || v < dom[2] || v > dom[3] {
                    return None;
                }
                let mut out = Vec::with_capacity(4);
                f.eval(&[u, v], &mut out);
                Some(cs.rgb(&out))
            }
            _ => self.bg,
        }
    }
}

#[derive(Clone)]
enum Paint {
    Solid([u8; 3]),
    /// Shading plus the device → shading-space matrix.
    Shade(Rc<Shading>, Tf),
    None,
}

impl Paint {
    #[inline]
    fn at(&self, x: usize, y: usize) -> Option<[u8; 3]> {
        match self {
            Paint::Solid(c) => Some(*c),
            Paint::Shade(s, inv) => {
                let (sx, sy) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
                s.at(sx, sy)
            }
            Paint::None => None,
        }
    }
}

// ───────────────────────────── state ─────────────────────────────

#[derive(Clone)]
struct Clip {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    mask: Option<Rc<Vec<u8>>>,
}

impl Clip {
    #[inline]
    fn cov(&self, x: usize, y: usize, w: usize) -> f32 {
        let (xi, yi) = (x as i32, y as i32);
        if xi < self.x0 || xi >= self.x1 || yi < self.y0 || yi >= self.y1 {
            return 0.0;
        }
        match &self.mask {
            Some(m) => m[y * w + x] as f32 * (1.0 / 255.0),
            None => 1.0,
        }
    }
    fn empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
}

#[derive(Clone)]
struct Gs {
    ctm: Tf,
    fill_cs: Cs,
    stroke_cs: Cs,
    fill: Paint,
    stroke: Paint,
    fill_a: f32,
    stroke_a: f32,
    lw: f32,
    cap: Cap,
    join: Join,
    miter: f32,
    dash: Vec<f32>,
    dash_off: f32,
    clip: Clip,
    font: Option<Rc<Font>>,
    fsize: f32,
    tc: f32,
    tw: f32,
    th: f32,
    tl: f32,
    rise: f32,
    tr: i32,
}

struct Img {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

struct R<'a> {
    doc: &'a Doc,
    cv: Canvas,
    w: usize,
    h: usize,
    gs: Gs,
    stack: Vec<Gs>,
    path: Vec<Seg>,
    cur: (f32, f32),
    start: (f32, f32),
    pending_clip: Option<bool>,
    tm: Tf,
    tlm: Tf,
    text_clip: Option<Vec<Vec<P>>>,
    base_ctm: Tf,
    depth: u32,
    ops: usize,
    hidden: u32,
    marked: Vec<bool>,
}

const OP_BUDGET: usize = 4_000_000;

/// Renders page `idx` at `scale` device pixels per point.
pub fn render_page(doc: &Doc, idx: usize, scale: f32, fmt: PixelFormat) -> Canvas {
    let page = &doc.pages[idx];
    let (x0, y0, x1, y1) = (page.bbox[0], page.bbox[1], page.bbox[2], page.bbox[3]);
    let pw = ((x1 - x0) * scale + 0.5).max(1.0) as usize;
    let ph = ((y1 - y0) * scale + 0.5).max(1.0) as usize;
    let (cw, ch) = if page.rotate % 180 != 0 { (ph, pw) } else { (pw, ph) };
    let (cw, ch) = (cw.min(8000), ch.min(8000));
    let mut cv = Canvas::new(cw, ch, fmt);
    cv.clear(Color::WHITE);
    let base = Tf { a: scale, b: 0.0, c: 0.0, d: -scale, e: -x0 * scale, f: y1 * scale };
    let (wf, hf) = (pw as f32, ph as f32);
    let rot = match page.rotate {
        90 => Tf { a: 0.0, b: 1.0, c: -1.0, d: 0.0, e: hf, f: 0.0 },
        180 => Tf { a: -1.0, b: 0.0, c: 0.0, d: -1.0, e: wf, f: hf },
        270 => Tf { a: 0.0, b: -1.0, c: 1.0, d: 0.0, e: 0.0, f: wf },
        _ => Tf::ID,
    };
    let ctm = rot.mul(base);
    let gs = Gs {
        ctm,
        fill_cs: Cs::Gray,
        stroke_cs: Cs::Gray,
        fill: Paint::Solid([0, 0, 0]),
        stroke: Paint::Solid([0, 0, 0]),
        fill_a: 1.0,
        stroke_a: 1.0,
        lw: 1.0,
        cap: Cap::Butt,
        join: Join::Miter,
        miter: 10.0,
        dash: Vec::new(),
        dash_off: 0.0,
        clip: Clip { x0: 0, y0: 0, x1: cw as i32, y1: ch as i32, mask: None },
        font: None,
        fsize: 12.0,
        tc: 0.0,
        tw: 0.0,
        th: 1.0,
        tl: 0.0,
        rise: 0.0,
        tr: 0,
    };
    let mut r = R {
        doc,
        cv,
        w: cw,
        h: ch,
        gs,
        stack: Vec::new(),
        path: Vec::new(),
        cur: (0.0, 0.0),
        start: (0.0, 0.0),
        pending_clip: None,
        tm: Tf::ID,
        tlm: Tf::ID,
        text_clip: None,
        base_ctm: ctm,
        depth: 0,
        ops: 0,
        hidden: 0,
        marked: Vec::new(),
    };
    // Content streams (one stream or an array that is concatenated).
    let mut content = Vec::new();
    match doc.dget(&page.dict, "Contents") {
        Obj::Stream(s) => content = doc.decode(&s),
        Obj::Arr(a) => {
            for c in a.iter() {
                if let Obj::Stream(s) = doc.res(c) {
                    content.extend_from_slice(&doc.decode(&s));
                    content.push(b'\n');
                }
            }
        }
        _ => {}
    }
    let res = page.resources.clone();
    r.run(&content, &res);
    r.annotations(idx, ctm);
    r.cv
}

impl<'a> R<'a> {
    fn run(&mut self, data: &[u8], res: &Dict) {
        let mut lx = Lexer::new(data, 0);
        lx.refs = false;
        let mut ops: Vec<Obj> = Vec::with_capacity(16);
        loop {
            self.ops += 1;
            if self.ops > OP_BUDGET {
                return;
            }
            let t = lx.next();
            match t {
                Tok::Eof => break,
                Tok::Kw(k) => {
                    if k == b"BI" {
                        self.inline_image(&mut lx, res);
                    } else {
                        self.op(k, &ops, res);
                    }
                    ops.clear();
                }
                other => {
                    let o = parse_obj(&mut lx, other, 0);
                    ops.push(o);
                    if ops.len() > 64 {
                        ops.remove(0);
                    }
                }
            }
        }
    }

    fn op(&mut self, k: &[u8], ops: &[Obj], res: &Dict) {
        let n = ops.len();
        let f = |i: usize| -> f32 {
            // i-th of the last operands
            ops.get(i).and_then(|o| o.as_f32()).unwrap_or(0.0)
        };
        let last = |cnt: usize| -> Vec<f32> {
            let s = n.saturating_sub(cnt);
            ops[s..].iter().map(|o| o.as_f32().unwrap_or(0.0)).collect()
        };
        match k {
            b"q" => {
                if self.stack.len() < 512 {
                    self.stack.push(self.gs.clone());
                }
            }
            b"Q" => {
                if let Some(g) = self.stack.pop() {
                    self.gs = g;
                }
            }
            b"cm" => {
                let m = last(6);
                if m.len() == 6 {
                    let t = Tf { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] };
                    self.gs.ctm = self.gs.ctm.mul(t);
                }
            }
            b"w" => self.gs.lw = f(n.saturating_sub(1)),
            b"J" => {
                self.gs.cap = match f(n.saturating_sub(1)) as i32 {
                    1 => Cap::Round,
                    2 => Cap::Square,
                    _ => Cap::Butt,
                }
            }
            b"j" => {
                self.gs.join = match f(n.saturating_sub(1)) as i32 {
                    1 => Join::Round,
                    2 => Join::Bevel,
                    _ => Join::Miter,
                }
            }
            b"M" => self.gs.miter = f(n.saturating_sub(1)).max(1.0),
            b"d" => {
                if n >= 2 {
                    if let Some(a) = ops[n - 2].as_arr() {
                        self.gs.dash = a.iter().map(|x| x.as_f32().unwrap_or(0.0)).collect();
                    }
                    self.gs.dash_off = f(n - 1);
                }
            }
            b"gs" => {
                if let Some(name) = ops.last().and_then(|o| o.as_name()) {
                    self.ext_gstate(res, name);
                }
            }
            // ── paths ──
            b"m" => {
                let (x, y) = (f(n.saturating_sub(2)), f(n.saturating_sub(1)));
                self.path.push(Seg::M(x, y));
                self.cur = (x, y);
                self.start = (x, y);
            }
            b"l" => {
                let (x, y) = (f(n.saturating_sub(2)), f(n.saturating_sub(1)));
                if self.path.is_empty() {
                    self.path.push(Seg::M(self.cur.0, self.cur.1));
                }
                self.path.push(Seg::L(x, y));
                self.cur = (x, y);
            }
            b"c" => {
                let v = last(6);
                if v.len() == 6 {
                    if self.path.is_empty() {
                        self.path.push(Seg::M(self.cur.0, self.cur.1));
                    }
                    self.path.push(Seg::C(v[0], v[1], v[2], v[3], v[4], v[5]));
                    self.cur = (v[4], v[5]);
                }
            }
            b"v" => {
                let v = last(4);
                if v.len() == 4 {
                    if self.path.is_empty() {
                        self.path.push(Seg::M(self.cur.0, self.cur.1));
                    }
                    self.path.push(Seg::C(self.cur.0, self.cur.1, v[0], v[1], v[2], v[3]));
                    self.cur = (v[2], v[3]);
                }
            }
            b"y" => {
                let v = last(4);
                if v.len() == 4 {
                    if self.path.is_empty() {
                        self.path.push(Seg::M(self.cur.0, self.cur.1));
                    }
                    self.path.push(Seg::C(v[0], v[1], v[2], v[3], v[2], v[3]));
                    self.cur = (v[2], v[3]);
                }
            }
            b"h" => {
                if !self.path.is_empty() {
                    self.path.push(Seg::Z);
                    self.cur = self.start;
                }
            }
            b"re" => {
                let v = last(4);
                if v.len() == 4 {
                    let (x, y, w, h) = (v[0], v[1], v[2], v[3]);
                    self.path.push(Seg::M(x, y));
                    self.path.push(Seg::L(x + w, y));
                    self.path.push(Seg::L(x + w, y + h));
                    self.path.push(Seg::L(x, y + h));
                    self.path.push(Seg::Z);
                    self.cur = (x, y);
                    self.start = (x, y);
                }
            }
            b"S" => self.paint(false, true, false, false),
            b"s" => self.paint(false, true, false, true),
            b"f" | b"F" => self.paint(true, false, false, false),
            b"f*" => self.paint(true, false, true, false),
            b"B" => self.paint(true, true, false, false),
            b"B*" => self.paint(true, true, true, false),
            b"b" => self.paint(true, true, false, true),
            b"b*" => self.paint(true, true, true, true),
            b"n" => self.paint(false, false, false, false),
            b"W" => self.pending_clip = Some(false),
            b"W*" => self.pending_clip = Some(true),
            // ── text ──
            b"BT" => {
                self.tm = Tf::ID;
                self.tlm = Tf::ID;
            }
            b"ET" => self.end_text_clip(),
            b"Tc" => self.gs.tc = f(n.saturating_sub(1)),
            b"Tw" => self.gs.tw = f(n.saturating_sub(1)),
            b"Tz" => self.gs.th = f(n.saturating_sub(1)) / 100.0,
            b"TL" => self.gs.tl = f(n.saturating_sub(1)),
            b"Ts" => self.gs.rise = f(n.saturating_sub(1)),
            b"Tr" => self.gs.tr = f(n.saturating_sub(1)) as i32,
            b"Tf" => {
                if n >= 2 {
                    self.gs.fsize = f(n - 1);
                    if let Some(name) = ops[n - 2].as_name() {
                        self.gs.font = self.load_font(res, name);
                    }
                }
            }
            b"Td" => {
                let (x, y) = (f(n.saturating_sub(2)), f(n.saturating_sub(1)));
                self.tlm = self.tlm.mul(Tf::translate(x, y));
                self.tm = self.tlm;
            }
            b"TD" => {
                let (x, y) = (f(n.saturating_sub(2)), f(n.saturating_sub(1)));
                self.gs.tl = -y;
                self.tlm = self.tlm.mul(Tf::translate(x, y));
                self.tm = self.tlm;
            }
            b"Tm" => {
                let v = last(6);
                if v.len() == 6 {
                    self.tlm = Tf { a: v[0], b: v[1], c: v[2], d: v[3], e: v[4], f: v[5] };
                    self.tm = self.tlm;
                }
            }
            b"T*" => {
                self.tlm = self.tlm.mul(Tf::translate(0.0, -self.gs.tl));
                self.tm = self.tlm;
            }
            b"Tj" => {
                if let Some(s) = ops.last().and_then(|o| o.as_str()) {
                    self.show(s, res);
                }
            }
            b"'" => {
                self.tlm = self.tlm.mul(Tf::translate(0.0, -self.gs.tl));
                self.tm = self.tlm;
                if let Some(s) = ops.last().and_then(|o| o.as_str()) {
                    self.show(s, res);
                }
            }
            b"\"" => {
                if n >= 3 {
                    self.gs.tw = f(n - 3);
                    self.gs.tc = f(n - 2);
                }
                self.tlm = self.tlm.mul(Tf::translate(0.0, -self.gs.tl));
                self.tm = self.tlm;
                if let Some(s) = ops.last().and_then(|o| o.as_str()) {
                    self.show(s, res);
                }
            }
            b"TJ" => {
                if let Some(a) = ops.last().and_then(|o| o.as_arr()) {
                    for e in a {
                        match e {
                            Obj::Str(s) => self.show(s, res),
                            o => {
                                if let Some(v) = o.as_f32() {
                                    let tx = -v / 1000.0 * self.gs.fsize * self.gs.th;
                                    self.tm = self.tm.mul(Tf::translate(tx, 0.0));
                                }
                            }
                        }
                    }
                }
            }
            // ── colour ──
            b"CS" | b"cs" => {
                if let Some(o) = ops.last() {
                    let cs = parse_cs(self.doc, o, res, 0);
                    let init = cs.initial();
                    let p = if matches!(cs, Cs::Pattern(_)) { Paint::Solid([0, 0, 0]) } else { Paint::Solid(cs.rgb(&init)) };
                    if k == b"CS" {
                        self.gs.stroke_cs = cs;
                        self.gs.stroke = p;
                    } else {
                        self.gs.fill_cs = cs;
                        self.gs.fill = p;
                    }
                }
            }
            b"SC" | b"SCN" | b"sc" | b"scn" => {
                let stroke = k[0] == b'S';
                let cs = if stroke { self.gs.stroke_cs.clone() } else { self.gs.fill_cs.clone() };
                let paint = if let (Cs::Pattern(under), Some(name)) = (&cs, ops.last().and_then(|o| o.as_name())) {
                    let comps: Vec<f32> = ops.iter().filter_map(|o| o.as_f32()).collect();
                    self.pattern_paint(res, name, under.as_deref(), &comps)
                } else {
                    let comps: Vec<f32> = ops.iter().filter_map(|o| o.as_f32()).collect();
                    Paint::Solid(cs.rgb(&comps))
                };
                if stroke {
                    self.gs.stroke = paint;
                } else {
                    self.gs.fill = paint;
                }
            }
            b"G" | b"g" => {
                let v = f(n.saturating_sub(1));
                let p = Paint::Solid(Cs::Gray.rgb(&[v]));
                if k == b"G" {
                    self.gs.stroke_cs = Cs::Gray;
                    self.gs.stroke = p;
                } else {
                    self.gs.fill_cs = Cs::Gray;
                    self.gs.fill = p;
                }
            }
            b"RG" | b"rg" => {
                let v = last(3);
                let p = Paint::Solid(Cs::Rgb.rgb(&v));
                if k == b"RG" {
                    self.gs.stroke_cs = Cs::Rgb;
                    self.gs.stroke = p;
                } else {
                    self.gs.fill_cs = Cs::Rgb;
                    self.gs.fill = p;
                }
            }
            b"K" | b"k" => {
                let v = last(4);
                let p = Paint::Solid(Cs::Cmyk.rgb(&v));
                if k == b"K" {
                    self.gs.stroke_cs = Cs::Cmyk;
                    self.gs.stroke = p;
                } else {
                    self.gs.fill_cs = Cs::Cmyk;
                    self.gs.fill = p;
                }
            }
            b"sh" => {
                if self.hidden == 0 {
                    if let Some(name) = ops.last().and_then(|o| o.as_name()) {
                        self.shade(res, name);
                    }
                }
            }
            b"Do" => {
                if self.hidden == 0 {
                    if let Some(name) = ops.last().and_then(|o| o.as_name()) {
                        self.do_xobject(res, name);
                    }
                }
            }
            b"BMC" => self.marked.push(false),
            b"BDC" => {
                let mut hide = false;
                if n >= 2 && ops[n - 2].as_name() == Some("OC") {
                    let props = self.doc.dget(res, "Properties");
                    let target = match &ops[n - 1] {
                        Obj::Name(nm) => props.as_dict().and_then(|p| p.get(nm).cloned()),
                        Obj::Dict(d) => Some(Obj::Dict(d.clone())),
                        _ => None,
                    };
                    if let Some(t) = target {
                        hide = self.oc_hidden(&t);
                    }
                }
                if hide {
                    self.hidden += 1;
                }
                self.marked.push(hide);
            }
            b"EMC" => {
                if self.marked.pop() == Some(true) {
                    self.hidden = self.hidden.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    fn oc_hidden(&self, o: &Obj) -> bool {
        if self.doc.oc_off.is_empty() {
            return false;
        }
        match o {
            Obj::Ref(n, _) => {
                if self.doc.oc_off.contains(n) {
                    return true;
                }
                let d = self.doc.get(*n);
                if let Some(dd) = d.as_dict() {
                    if dd.name("Type") == Some("OCMD") {
                        let ocgs: Vec<u32> = match dd.get("OCGs") {
                            Some(Obj::Ref(m, _)) => vec![*m],
                            Some(Obj::Arr(a)) => a.iter().filter_map(|x| if let Obj::Ref(m, _) = x { Some(*m) } else { None }).collect(),
                            _ => Vec::new(),
                        };
                        if ocgs.is_empty() {
                            return false;
                        }
                        let off = |m: &u32| self.doc.oc_off.contains(m);
                        return match dd.name("P").unwrap_or("AnyOn") {
                            "AllOn" => ocgs.iter().any(off),
                            "AnyOff" => !ocgs.iter().any(off),
                            "AllOff" => !ocgs.iter().all(off),
                            _ => ocgs.iter().all(off),
                        };
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn ext_gstate(&mut self, res: &Dict, name: &str) {
        let eg = self.doc.dget(res, "ExtGState");
        let Some(d) = eg.as_dict().map(|e| self.doc.dget(e, name)) else { return };
        let Some(d) = d.as_dict() else { return };
        for (key, _) in d.0.iter() {
            let v = self.doc.dget(d, key);
            match key.as_str() {
                "LW" => self.gs.lw = v.as_f32().unwrap_or(self.gs.lw),
                "LC" => {
                    self.gs.cap = match v.as_int().unwrap_or(0) {
                        1 => Cap::Round,
                        2 => Cap::Square,
                        _ => Cap::Butt,
                    }
                }
                "LJ" => {
                    self.gs.join = match v.as_int().unwrap_or(0) {
                        1 => Join::Round,
                        2 => Join::Bevel,
                        _ => Join::Miter,
                    }
                }
                "ML" => self.gs.miter = v.as_f32().unwrap_or(10.0).max(1.0),
                "D" => {
                    if let Some(a) = v.as_arr() {
                        if let Some(dash) = a.first().map(|x| self.doc.res(x)) {
                            self.gs.dash = dash.as_arr().map(|d| d.iter().map(|x| x.as_f32().unwrap_or(0.0)).collect()).unwrap_or_default();
                        }
                        self.gs.dash_off = a.get(1).and_then(|x| x.as_f32()).unwrap_or(0.0);
                    }
                }
                "CA" => self.gs.stroke_a = clamp01(v.as_f32().unwrap_or(1.0)),
                "ca" => self.gs.fill_a = clamp01(v.as_f32().unwrap_or(1.0)),
                "Font" => {
                    if let Some(a) = v.as_arr() {
                        if let (Some(fr), Some(sz)) = (a.first(), a.get(1).and_then(|x| x.as_f32())) {
                            if let Obj::Ref(num, _) = fr {
                                let font = self.font_by_ref(*num);
                                self.gs.font = font;
                                self.gs.fsize = sz;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn font_by_ref(&self, num: u32) -> Option<Rc<Font>> {
        if let Some(f) = self.doc.fonts.borrow().get(&num) {
            return Some(f.clone());
        }
        let o = self.doc.get(num);
        let d = o.as_dict()?;
        let f = Rc::new(Font::load(self.doc, d));
        self.doc.fonts.borrow_mut().insert(num, f.clone());
        Some(f)
    }

    fn load_font(&self, res: &Dict, name: &str) -> Option<Rc<Font>> {
        let fonts = self.doc.dget(res, "Font");
        let r = fonts.as_dict()?.get(name)?.clone();
        match r {
            Obj::Ref(n, _) => self.font_by_ref(n),
            Obj::Dict(d) => Some(Rc::new(Font::load(self.doc, &d))),
            _ => None,
        }
    }

    fn pattern_paint(&self, res: &Dict, name: &str, under: Option<&Cs>, comps: &[f32]) -> Paint {
        let pats = self.doc.dget(res, "Pattern");
        let Some(p) = pats.as_dict().map(|d| self.doc.dget(d, name)) else { return Paint::None };
        let Some(pd) = p.as_dict() else { return Paint::None };
        let m = self.doc.nums(pd, "Matrix").unwrap_or_else(|| vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let pm = Tf { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] };
        match self.doc.num(pd, "PatternType").unwrap_or(0.0) as i32 {
            2 => {
                let Some(sh) = pd.get("Shading").and_then(|s| Shading::parse(self.doc, s, res)) else { return Paint::None };
                match self.base_ctm.mul(pm).invert() {
                    Some(inv) => Paint::Shade(Rc::new(sh), inv),
                    None => Paint::None,
                }
            }
            1 => {
                if self.doc.num(pd, "PaintType").unwrap_or(1.0) as i32 == 2 {
                    if let Some(cs) = under {
                        return Paint::Solid(cs.rgb(comps));
                    }
                }
                Paint::None
            }
            _ => Paint::None,
        }
    }

    // ── painting ──

    fn paint(&mut self, fill: bool, stroke: bool, evenodd: bool, close: bool) {
        if close && !self.path.is_empty() {
            self.path.push(Seg::Z);
        }
        if self.hidden == 0 && !self.path.is_empty() {
            if fill {
                let polys = flatten(&self.path, &self.gs.ctm);
                let mut edges: Vec<Edge> = Vec::new();
                for (pts, _) in polys.iter() {
                    push_poly_edges(&mut edges, pts);
                }
                let paint = self.gs.fill.clone();
                let a = self.gs.fill_a;
                self.fill_edges(&mut edges, evenodd, &paint, a);
            }
            if stroke {
                self.stroke_path();
            }
        }
        if let Some(eo) = self.pending_clip.take() {
            self.clip_path(eo);
        }
        self.path.clear();
    }

    fn stroke_path(&mut self) {
        let sf = self.gs.ctm.scale_factor();
        let hw = (self.gs.lw * sf / 2.0).max(0.5);
        let mut polys = flatten(&self.path, &self.gs.ctm);
        if !self.gs.dash.is_empty() && self.gs.dash.iter().any(|d| *d > 0.0) {
            let dash: Vec<f32> = self.gs.dash.iter().map(|d| d * sf).collect();
            polys = apply_dashes(polys, &dash, self.gs.dash_off * sf);
        }
        let mut edges = stroke_edges(&polys, hw, self.gs.cap, self.gs.join, self.gs.miter);
        let paint = self.gs.stroke.clone();
        let a = self.gs.stroke_a;
        self.fill_edges(&mut edges, false, &paint, a);
    }

    fn fill_edges(&mut self, edges: &mut Vec<Edge>, evenodd: bool, paint: &Paint, alpha: f32) {
        if matches!(paint, Paint::None) || alpha <= 0.0 || self.gs.clip.empty() {
            return;
        }
        let w = self.w;
        let fmt = self.cv.format;
        let clip = &self.gs.clip;
        let px = &mut self.cv.pixels;
        rasterize(edges, self.w, self.h, evenodd, |row, x0, x1, cov| {
            if (row as i32) < clip.y0 || (row as i32) >= clip.y1 {
                return;
            }
            let xa = x0.max(clip.x0.max(0) as usize);
            let xb = x1.min((clip.x1 - 1).max(0) as usize);
            for x in xa..=xb {
                let c = cov[x];
                if c <= 0.002 {
                    continue;
                }
                let cc = if c > 1.0 { 1.0 } else { c };
                let a = cc * alpha * clip.cov(x, row, w);
                if a <= 0.002 {
                    continue;
                }
                let Some(col) = paint.at(x, row) else { continue };
                let idx = row * w + x;
                let a8 = (a * 255.0 + 0.5) as u32;
                px[idx] = blend_packed(px[idx], Color::rgb(col[0], col[1], col[2]), a8.min(255) as u8, fmt);
            }
        });
    }

    /// Intersects the clip with the current path.
    fn clip_path(&mut self, evenodd: bool) {
        if self.path.is_empty() {
            return;
        }
        let polys = flatten(&self.path, &self.gs.ctm);
        self.clip_polys(polys.into_iter().map(|(p, _)| p).collect(), evenodd);
    }

    fn clip_polys(&mut self, polys: Vec<Vec<P>>, evenodd: bool) {
        // Axis-aligned rectangle: no mask needed.
        if polys.len() == 1 {
            if let Some((x0, y0, x1, y1)) = axis_rect(&polys[0]) {
                let c = &mut self.gs.clip;
                c.x0 = c.x0.max((x0 + 0.5) as i32);
                c.y0 = c.y0.max((y0 + 0.5) as i32);
                c.x1 = c.x1.min((x1 + 0.5) as i32);
                c.y1 = c.y1.min((y1 + 0.5) as i32);
                return;
            }
        }
        let (w, h) = (self.w, self.h);
        let mut edges: Vec<Edge> = Vec::new();
        let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in polys.iter() {
            for &(x, y) in p {
                bx0 = bx0.min(x);
                by0 = by0.min(y);
                bx1 = bx1.max(x);
                by1 = by1.max(y);
            }
            push_poly_edges(&mut edges, p);
        }
        let mut mask = vec![0u8; w * h];
        rasterize(&mut edges, w, h, evenodd, |row, x0, x1, cov| {
            for x in x0..=x1 {
                let c = cov[x];
                if c > 0.0 {
                    mask[row * w + x] = (if c > 1.0 { 1.0 } else { c } * 255.0 + 0.5) as u8;
                }
            }
        });
        let c = &mut self.gs.clip;
        if let Some(old) = &c.mask {
            for (m, o) in mask.iter_mut().zip(old.iter()) {
                *m = ((*m as u32 * *o as u32 + 127) / 255) as u8;
            }
        }
        if bx0 <= bx1 {
            c.x0 = c.x0.max(bx0 as i32);
            c.y0 = c.y0.max(by0 as i32);
            c.x1 = c.x1.min(bx1 as i32 + 2);
            c.y1 = c.y1.min(by1 as i32 + 2);
        } else {
            c.x1 = c.x0;
        }
        c.mask = Some(Rc::new(mask));
    }

    fn end_text_clip(&mut self) {
        if let Some(polys) = self.text_clip.take() {
            if polys.is_empty() {
                self.gs.clip.x1 = self.gs.clip.x0;
            } else {
                self.clip_polys(polys, false);
            }
        }
    }

    // ── text ──

    fn show(&mut self, s: &[u8], res: &Dict) {
        let Some(font) = self.gs.font.clone() else { return };
        let fs = self.gs.fsize;
        let th = self.gs.th;
        let tr = self.gs.tr;
        if tr >= 4 && self.text_clip.is_none() {
            self.text_clip = Some(Vec::new());
        }
        let visible = self.hidden == 0 && tr != 3 && tr != 7;
        let tfs = Tf { a: fs * th, b: 0.0, c: 0.0, d: fs, e: 0.0, f: self.gs.rise };
        let fm = Tf { a: font.matrix[0], b: font.matrix[1], c: font.matrix[2], d: font.matrix[3], e: font.matrix[4], f: font.matrix[5] };
        for (code, nb) in font.codes(s) {
            let w0 = match font.width(code) {
                Some(w) => {
                    if font.type3.is_some() {
                        w * font.matrix[0]
                    } else {
                        w / 1000.0
                    }
                }
                None => self.fallback_advance(&font, code),
            };
            let text_m = self.gs.ctm.mul(self.tm).mul(tfs);
            if visible || tr >= 4 {
                if font.type3.is_some() {
                    if visible {
                        self.type3_glyph(&font, code, text_m.mul(fm), res);
                    }
                } else if let Some(segs) = font.outline(code) {
                    if !segs.is_empty() {
                        let gm = text_m.mul(fm);
                        let polys = flatten(&segs, &gm);
                        if visible && (tr == 0 || tr == 2 || tr == 4 || tr == 6) {
                            let mut edges: Vec<Edge> = Vec::new();
                            for (pts, _) in polys.iter() {
                                push_poly_edges(&mut edges, pts);
                            }
                            let paint = self.gs.fill.clone();
                            let a = self.gs.fill_a;
                            self.fill_edges(&mut edges, false, &paint, a);
                        }
                        if visible && (tr == 1 || tr == 2 || tr == 5 || tr == 6) {
                            let sf = self.gs.ctm.scale_factor();
                            let hw = (self.gs.lw * sf / 2.0).max(0.5);
                            let closed: Vec<(Vec<P>, bool)> = polys.iter().map(|(p, _)| (p.clone(), true)).collect();
                            let mut edges = stroke_edges(&closed, hw, self.gs.cap, self.gs.join, self.gs.miter);
                            let paint = self.gs.stroke.clone();
                            let a = self.gs.stroke_a;
                            self.fill_edges(&mut edges, false, &paint, a);
                        }
                        if tr >= 4 {
                            if let Some(tc) = self.text_clip.as_mut() {
                                tc.extend(polys.into_iter().map(|(p, _)| p));
                            }
                        }
                    }
                } else if visible {
                    self.fallback_glyph(&font, code, text_m);
                }
            }
            let mut tx = w0 * fs + self.gs.tc;
            if nb == 1 && code == 32 {
                tx += self.gs.tw;
            }
            self.tm = self.tm.mul(Tf::translate(tx * th, 0.0));
        }
    }

    fn fallback_advance(&self, font: &Font, code: u32) -> f32 {
        let u = font.unicode(code);
        let Some(ch) = u.chars().next() else { return 0.5 };
        let sel = webfont::select(font.family, 100.0, if font.bold { 700 } else { 400 }, font.italic);
        sel.advance(ch) / 100.0
    }

    fn fallback_glyph(&mut self, font: &Font, code: u32, m: Tf) {
        let u = font.unicode(code);
        if u.is_empty() || u.chars().all(|c| c.is_whitespace() || (c as u32) < 32) {
            return;
        }
        let size = sqrtf(m.c * m.c + m.d * m.d);
        if !(size > 1.0) || size > 2000.0 || self.gs.clip.empty() {
            return;
        }
        let Paint::Solid(col) = self.gs.fill else { return };
        let (x, y) = m.apply(0.0, 0.0);
        if x < -size * 4.0 || y < -size * 2.0 || x > self.w as f32 + size || y > self.h as f32 + size * 2.0 {
            return;
        }
        let sel = webfont::select(font.family, size, if font.bold { 700 } else { 400 }, font.italic);
        let c = &self.gs.clip;
        self.cv.push_clip(Rect::new(c.x0, c.y0, c.x1 - c.x0, c.y1 - c.y0));
        let color = Color::rgba(col[0], col[1], col[2], to8(self.gs.fill_a));
        webfont::draw(&mut self.cv, x, (y + 0.5) as i32, &u, sel, color, 0.0);
        self.cv.pop_clip();
    }

    fn type3_glyph(&mut self, font: &Rc<Font>, code: u32, m: Tf, res: &Dict) {
        if self.depth > 6 {
            return;
        }
        let Some(t3) = font.type3.as_ref() else { return };
        let Some(name) = font.glyph_name(code) else { return };
        let proc_obj = self.doc.dget(&t3.procs, name);
        let Some(st) = proc_obj.as_stream() else { return };
        let data = self.doc.decode(st);
        let gres = t3.resources.clone().unwrap_or_else(|| res.clone());
        let saved = (self.gs.clone(), core::mem::take(&mut self.path), self.tm, self.tlm, self.stack.len());
        self.gs.ctm = m;
        self.depth += 1;
        self.run(&data, &gres);
        self.depth -= 1;
        self.stack.truncate(saved.4);
        self.gs = saved.0;
        self.path = saved.1;
        self.tm = saved.2;
        self.tlm = saved.3;
    }

    // ── shadings, XObjects ──

    fn shade(&mut self, res: &Dict, name: &str) {
        let shs = self.doc.dget(res, "Shading");
        let Some(s) = shs.as_dict().and_then(|d| d.get(name).cloned()) else { return };
        let Some(sh) = Shading::parse(self.doc, &s, res) else { return };
        let Some(inv) = self.gs.ctm.invert() else { return };
        let c = self.gs.clip.clone();
        if c.empty() {
            return;
        }
        let w = self.w;
        let fmt = self.cv.format;
        let alpha = self.gs.fill_a;
        let y0 = c.y0.max(0) as usize;
        let y1 = (c.y1.min(self.h as i32)).max(0) as usize;
        let x0 = c.x0.max(0) as usize;
        let x1 = (c.x1.min(self.w as i32)).max(0) as usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let cov = c.cov(x, y, w) * alpha;
                if cov <= 0.002 {
                    continue;
                }
                let (sx, sy) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
                if let Some(col) = sh.at(sx, sy) {
                    let idx = y * w + x;
                    self.cv.pixels[idx] = blend_packed(self.cv.pixels[idx], Color::rgb(col[0], col[1], col[2]), to8(cov), fmt);
                }
            }
        }
    }

    fn do_xobject(&mut self, res: &Dict, name: &str) {
        let xs = self.doc.dget(res, "XObject");
        let Some(xo) = xs.as_dict().and_then(|d| d.get(name).cloned()) else { return };
        let o = self.doc.res(&xo);
        let Some(st) = o.as_stream() else { return };
        if let Some(oc) = st.dict.get("OC") {
            if self.oc_hidden(oc) {
                return;
            }
        }
        match st.dict.name("Subtype") {
            Some("Image") => {
                let (data, imgf) = self.doc.decode_full(st);
                let d = st.dict.clone();
                self.draw_image(&d, data, imgf, res);
            }
            Some("Form") => {
                let st = st.clone();
                self.run_form(&st, res);
            }
            _ => {}
        }
    }

    fn run_form(&mut self, st: &Rc<Stream>, parent_res: &Dict) {
        if self.depth > 24 {
            return;
        }
        let d = &st.dict;
        let saved = (self.gs.clone(), core::mem::take(&mut self.path), self.tm, self.tlm, self.base_ctm, self.stack.len(), self.text_clip.take());
        if let Some(m) = self.doc.nums(d, "Matrix") {
            if m.len() == 6 {
                self.gs.ctm = self.gs.ctm.mul(Tf { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] });
            }
        }
        if let Some(b) = self.doc.nums(d, "BBox") {
            if b.len() == 4 {
                self.path = vec![Seg::M(b[0], b[1]), Seg::L(b[2], b[1]), Seg::L(b[2], b[3]), Seg::L(b[0], b[3]), Seg::Z];
                self.clip_path(false);
                self.path.clear();
            }
        }
        let res = match self.doc.dget(d, "Resources") {
            Obj::Dict(r) => r,
            _ => parent_res.clone(),
        };
        let data = self.doc.decode(st);
        self.base_ctm = self.gs.ctm;
        self.depth += 1;
        let marked = self.marked.len();
        let hidden = self.hidden;
        self.run(&data, &res);
        self.marked.truncate(marked);
        self.hidden = hidden;
        self.depth -= 1;
        self.stack.truncate(saved.5);
        self.gs = saved.0;
        self.path = saved.1;
        self.tm = saved.2;
        self.tlm = saved.3;
        self.base_ctm = saved.4;
        self.text_clip = saved.6;
    }

    fn inline_image(&mut self, lx: &mut Lexer, res: &Dict) {
        let mut d = Dict::default();
        loop {
            match lx.next() {
                Tok::Name(k) => {
                    let t = lx.next();
                    let v = parse_obj(lx, t, 0);
                    let key = match k.as_str() {
                        "W" => "Width",
                        "H" => "Height",
                        "BPC" => "BitsPerComponent",
                        "CS" => "ColorSpace",
                        "D" => "Decode",
                        "DP" => "DecodeParms",
                        "F" => "Filter",
                        "IM" => "ImageMask",
                        "I" => "Interpolate",
                        other => other,
                    };
                    d.0.push((String::from(key), v));
                }
                Tok::Kw(b"ID") | Tok::Eof => break,
                _ => {}
            }
        }
        let data = lx.d;
        let mut s = lx.p;
        if s < data.len() && super::is_ws(data[s]) {
            s += 1;
        }
        // Find "EI" between whitespace.
        let mut e = s;
        let mut found = data.len();
        while e + 2 <= data.len() {
            if data[e] == b'E' && data[e + 1] == b'I' && (e == 0 || super::is_ws(data[e - 1])) && (e + 2 == data.len() || super::is_ws(data[e + 2]) || super::is_delim(data[e + 2])) {
                found = e;
                break;
            }
            e += 1;
        }
        let raw = &data[s..found.max(s)];
        let mut end = raw.len();
        if end > 0 && super::is_ws(raw[end - 1]) {
            end -= 1;
        }
        lx.p = (found + 2).min(data.len());
        if self.hidden > 0 {
            return;
        }
        let (dec, imgf) = super::decode_filters(&d, &raw[..end], Some(self.doc));
        self.draw_image(&d, dec, imgf, res);
    }

    fn decode_image(&self, d: &Dict, data: Vec<u8>, imgf: Option<(String, Dict)>, res: &Dict, mask_only: bool) -> Option<(Img, bool)> {
        let doc = self.doc;
        let w = doc.num(d, "Width").unwrap_or(0.0).max(0.0) as usize;
        let h = doc.num(d, "Height").unwrap_or(0.0).max(0.0) as usize;
        let stencil = doc.dget(d, "ImageMask").as_bool().unwrap_or(false);
        if let Some((name, params)) = &imgf {
            match name.as_str() {
                "DCTDecode" => {
                    let im = orbyt_gfx::image::decode_jpeg(&data).ok()?;
                    let (iw, ih) = (im.width as usize, im.height as usize);
                    let mut rgba = im.rgba;
                    let cs_obj = d.get("ColorSpace").cloned().unwrap_or(Obj::Null);
                    let cs = parse_cs(doc, &cs_obj, res, 0);
                    if matches!(cs, Cs::Cmyk) {
                        if let Some(dec) = doc.nums(d, "Decode") {
                            if dec.first() == Some(&1.0) {
                                for p in rgba.chunks_mut(4) {
                                    p[0] = 255 - p[0];
                                    p[1] = 255 - p[1];
                                    p[2] = 255 - p[2];
                                }
                            }
                        }
                    }
                    return Some((Img { w: iw, h: ih, rgba }, false));
                }
                "CCITTFaxDecode" => {
                    let bits = super::ccitt::decode(&data, params, w, h)?;
                    return self.samples_to_img(d, &bits, w, h, res, stencil, mask_only);
                }
                _ => {
                    if w == 0 || h == 0 || w * h > 40_000_000 {
                        return None;
                    }
                    let rgba = vec![0xEE; w * h * 4];
                    return Some((Img { w, h, rgba }, false));
                }
            }
        }
        self.samples_to_img(d, &data, w, h, res, stencil, mask_only)
    }

    #[allow(clippy::too_many_arguments)]
    fn samples_to_img(&self, d: &Dict, data: &[u8], w: usize, h: usize, res: &Dict, stencil: bool, mask_only: bool) -> Option<(Img, bool)> {
        let doc = self.doc;
        if w == 0 || h == 0 || w.saturating_mul(h) > 40_000_000 {
            return None;
        }
        let bpc = if stencil { 1 } else { doc.num(d, "BitsPerComponent").unwrap_or(8.0) as usize };
        if ![1, 2, 4, 8, 16].contains(&bpc) {
            return None;
        }
        let cs = if stencil || mask_only {
            Cs::Gray
        } else {
            parse_cs(doc, d.get("ColorSpace").unwrap_or(&Obj::Name(String::from("DeviceGray"))), res, 0)
        };
        let nc = cs.n();
        let row = (w * nc * bpc + 7) / 8;
        let maxv = ((1u32 << bpc) - 1) as f32;
        let decode = doc.nums(d, "Decode");
        let sample = |x: usize, y: usize, c: usize| -> u32 {
            let bit = (x * nc + c) * bpc;
            let p = y * row + bit / 8;
            match bpc {
                8 => *data.get(p).unwrap_or(&0) as u32,
                16 => ((*data.get(p).unwrap_or(&0) as u32) << 8) | *data.get(p + 1).unwrap_or(&0) as u32,
                _ => {
                    let byte = *data.get(p).unwrap_or(&0) as u32;
                    (byte >> (8 - bpc - bit % 8)) & ((1 << bpc) - 1)
                }
            }
        };
        let mut rgba = vec![0u8; w * h * 4];
        if stencil {
            let inv = decode.as_ref().map(|d| d.first() == Some(&1.0)).unwrap_or(false);
            for y in 0..h {
                for x in 0..w {
                    let s = sample(x, y, 0);
                    let painted = (s == 0) != inv;
                    rgba[(y * w + x) * 4 + 3] = if painted { 255 } else { 0 };
                }
            }
            return Some((Img { w, h, rgba }, true));
        }
        let is_indexed = matches!(cs, Cs::Indexed(..));
        let dec = |c: usize, v: u32| -> f32 {
            match &decode {
                Some(dd) if dd.len() >= 2 * (c + 1) => {
                    let (a, b) = (dd[2 * c], dd[2 * c + 1]);
                    a + v as f32 * (b - a) / maxv
                }
                _ => {
                    if is_indexed {
                        v as f32
                    } else {
                        v as f32 / maxv
                    }
                }
            }
        };
        // Colour-key masking.
        let key: Option<Vec<u32>> = match doc.dget(d, "Mask") {
            Obj::Arr(a) => Some(a.iter().map(|x| x.as_int().unwrap_or(0).max(0) as u32).collect()),
            _ => None,
        };
        // Fast paths and a per-sample LUT for single-component 8-bit images.
        let lut: Option<Vec<[u8; 3]>> = if nc == 1 && bpc <= 8 {
            Some((0..=(maxv as u32)).map(|v| cs.rgb(&[dec(0, v)])).collect())
        } else {
            None
        };
        let mut comps = vec![0f32; nc];
        let mut raw = vec![0u32; nc];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                let col = if let Some(l) = &lut {
                    raw[0] = sample(x, y, 0);
                    l[(raw[0] as usize).min(l.len() - 1)]
                } else if bpc == 8 && decode.is_none() && matches!(cs, Cs::Rgb) {
                    let p = y * row + x * 3;
                    raw[0] = data.get(p).copied().unwrap_or(0) as u32;
                    raw[1] = data.get(p + 1).copied().unwrap_or(0) as u32;
                    raw[2] = data.get(p + 2).copied().unwrap_or(0) as u32;
                    [raw[0] as u8, raw[1] as u8, raw[2] as u8]
                } else {
                    for c in 0..nc {
                        raw[c] = sample(x, y, c);
                        comps[c] = dec(c, raw[c]);
                    }
                    cs.rgb(&comps)
                };
                rgba[o] = col[0];
                rgba[o + 1] = col[1];
                rgba[o + 2] = col[2];
                let mut a = 255u8;
                if let Some(k) = &key {
                    if k.len() >= nc * 2 && (0..nc).all(|c| raw[c] >= k[2 * c] && raw[c] <= k[2 * c + 1]) {
                        a = 0;
                    }
                }
                rgba[o + 3] = a;
            }
        }
        Some((Img { w, h, rgba }, false))
    }

    fn draw_image(&mut self, d: &Dict, data: Vec<u8>, imgf: Option<(String, Dict)>, res: &Dict) {
        let Some((mut img, stencil)) = self.decode_image(d, data, imgf, res, false) else { return };
        // Soft mask or stencil mask as alpha.
        let mask_obj = match self.doc.dget(d, "SMask") {
            Obj::Stream(s) => Some((s, true)),
            _ => match self.doc.dget(d, "Mask") {
                Obj::Stream(s) => Some((s, false)),
                _ => None,
            },
        };
        if let Some((ms, _soft)) = mask_obj {
            let (md, mf) = self.doc.decode_full(&ms);
            if let Some((m, is_stencil)) = self.decode_image(&ms.dict, md, mf, res, true) {
                let (mw, mh) = (m.w, m.h);
                for y in 0..img.h {
                    let sy = (y * mh / img.h.max(1)).min(mh - 1);
                    for x in 0..img.w {
                        let sx = (x * mw / img.w.max(1)).min(mw - 1);
                        let mo = (sy * mw + sx) * 4;
                        let a = if is_stencil { m.rgba[mo + 3] } else { m.rgba[mo] };
                        let o = (y * img.w + x) * 4 + 3;
                        img.rgba[o] = ((img.rgba[o] as u32 * a as u32) / 255) as u8;
                    }
                }
            }
        }
        if stencil {
            let col = match self.gs.fill {
                Paint::Solid(c) => c,
                _ => [0, 0, 0],
            };
            for p in img.rgba.chunks_mut(4) {
                p[0] = col[0];
                p[1] = col[1];
                p[2] = col[2];
            }
        }
        self.blit_image(img);
    }

    fn blit_image(&mut self, mut img: Img) {
        let m = self.gs.ctm;
        let c = self.gs.clip.clone();
        if c.empty() {
            return;
        }
        let lx = sqrtf(m.a * m.a + m.b * m.b);
        let ly = sqrtf(m.c * m.c + m.d * m.d);
        if lx < 0.01 || ly < 0.01 {
            return;
        }
        // Downscale big images first (area average) so they do not alias.
        if img.w as f32 > lx * 1.5 && img.h as f32 > ly * 1.5 {
            let dw = (lx + 0.999) as u32;
            let dh = (ly + 0.999) as u32;
            if dw >= 1 && dh >= 1 {
                img.rgba = orbyt_gfx::image::resize_rgba_area(&img.rgba, img.w as u32, img.h as u32, dw, dh);
                img.w = dw as usize;
                img.h = dh as usize;
            }
        }
        let Some(inv) = m.invert() else { return };
        let corners = [m.apply(0.0, 0.0), m.apply(1.0, 0.0), m.apply(0.0, 1.0), m.apply(1.0, 1.0)];
        let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (x, y) in corners {
            bx0 = bx0.min(x);
            by0 = by0.min(y);
            bx1 = bx1.max(x);
            by1 = by1.max(y);
        }
        let x0 = (bx0 as i32).max(c.x0).max(0) as usize;
        let y0 = (by0 as i32).max(c.y0).max(0) as usize;
        let x1 = ((bx1 as i32 + 1).min(c.x1).min(self.w as i32)).max(0) as usize;
        let y1 = ((by1 as i32 + 1).min(c.y1).min(self.h as i32)).max(0) as usize;
        let (iw, ih) = (img.w, img.h);
        let upscale = lx > iw as f32 * 1.5 || ly > ih as f32 * 1.5;
        let w = self.w;
        let fmt = self.cv.format;
        let alpha = self.gs.fill_a;
        let rgba = &img.rgba;
        let px = &mut self.cv.pixels;
        for y in y0..y1 {
            for x in x0..x1 {
                let (u, v) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                    continue;
                }
                let fx = u * iw as f32;
                let fy = (1.0 - v) * ih as f32;
                let (r, g, b, a) = if upscale {
                    bilinear(rgba, iw, ih, fx - 0.5, fy - 0.5)
                } else {
                    let o = ((fy as usize).min(ih - 1) * iw + (fx as usize).min(iw - 1)) * 4;
                    (rgba[o] as f32, rgba[o + 1] as f32, rgba[o + 2] as f32, rgba[o + 3] as f32)
                };
                let cov = c.cov(x, y, w) * alpha * a / 255.0;
                if cov <= 0.002 {
                    continue;
                }
                let idx = y * w + x;
                px[idx] = blend_packed(px[idx], Color::rgb(r as u8, g as u8, b as u8), to8(cov), fmt);
            }
        }
    }

    // ── annotations ──

    fn annotations(&mut self, idx: usize, page_ctm: Tf) {
        let doc = self.doc;
        let annots = doc.dget(&doc.pages[idx].dict, "Annots");
        let Some(list) = annots.as_arr() else { return };
        let res = doc.pages[idx].resources.clone();
        for a in list.iter() {
            let ao = doc.res(a);
            let Some(ad) = ao.as_dict() else { continue };
            let flags = doc.num(ad, "F").unwrap_or(0.0) as u32;
            if flags & (2 | 32) != 0 || ad.name("Subtype") == Some("Popup") {
                continue;
            }
            let ap = doc.dget(ad, "AP");
            let Some(apd) = ap.as_dict() else { continue };
            let n = doc.dget(apd, "N");
            let st = match &n {
                Obj::Stream(s) => Some(s.clone()),
                Obj::Dict(states) => ad.name("AS").and_then(|s| doc.dget(states, s).as_stream().cloned()),
                _ => None,
            };
            let Some(st) = st else { continue };
            let Some(rect) = doc.nums(ad, "Rect") else { continue };
            if rect.len() < 4 {
                continue;
            }
            let (rx0, ry0, rx1, ry1) = (rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3]));
            let bbox = doc.nums(&st.dict, "BBox").unwrap_or_else(|| vec![0.0, 0.0, rx1 - rx0, ry1 - ry0]);
            if bbox.len() < 4 {
                continue;
            }
            let mm = doc.nums(&st.dict, "Matrix").unwrap_or_else(|| vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            let fm = Tf { a: mm[0], b: mm[1], c: mm[2], d: mm[3], e: mm[4], f: mm[5] };
            let pts = [fm.apply(bbox[0], bbox[1]), fm.apply(bbox[2], bbox[1]), fm.apply(bbox[0], bbox[3]), fm.apply(bbox[2], bbox[3])];
            let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for (x, y) in pts {
                bx0 = bx0.min(x);
                by0 = by0.min(y);
                bx1 = bx1.max(x);
                by1 = by1.max(y);
            }
            if bx1 - bx0 < 1e-3 || by1 - by0 < 1e-3 {
                continue;
            }
            let sx = (rx1 - rx0) / (bx1 - bx0);
            let sy = (ry1 - ry0) / (by1 - by0);
            let a_m = Tf { a: sx, b: 0.0, c: 0.0, d: sy, e: rx0 - bx0 * sx, f: ry0 - by0 * sy };
            let saved = self.gs.clone();
            self.gs.ctm = page_ctm.mul(a_m);
            self.base_ctm = self.gs.ctm;
            self.run_form(&st, &res);
            self.gs = saved;
        }
    }
}

fn bilinear(rgba: &[u8], w: usize, h: usize, fx: f32, fy: f32) -> (f32, f32, f32, f32) {
    let x0 = if fx < 0.0 { 0.0 } else { fx };
    let y0 = if fy < 0.0 { 0.0 } else { fy };
    let ix = (x0 as usize).min(w - 1);
    let iy = (y0 as usize).min(h - 1);
    let ix1 = (ix + 1).min(w - 1);
    let iy1 = (iy + 1).min(h - 1);
    let tx = (x0 - ix as f32).min(1.0);
    let ty = (y0 - iy as f32).min(1.0);
    let p = |x: usize, y: usize, c: usize| rgba[(y * w + x) * 4 + c] as f32;
    let mut out = [0f32; 4];
    for (c, o) in out.iter_mut().enumerate() {
        let a = p(ix, iy, c) * (1.0 - tx) + p(ix1, iy, c) * tx;
        let b = p(ix, iy1, c) * (1.0 - tx) + p(ix1, iy1, c) * tx;
        *o = a * (1.0 - ty) + b * ty;
    }
    (out[0], out[1], out[2], out[3])
}

/// The bounds of a polygon that is an axis-aligned rectangle.
fn axis_rect(p: &[P]) -> Option<(f32, f32, f32, f32)> {
    let mut pts: Vec<P> = p.to_vec();
    if pts.len() == 5 {
        let (a, b) = (pts[0], pts[4]);
        if (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01 {
            pts.pop();
        }
    }
    if pts.len() != 4 {
        return None;
    }
    let eq = |a: f32, b: f32| (a - b).abs() < 0.05;
    let h_first = eq(pts[0].1, pts[1].1) && eq(pts[1].0, pts[2].0) && eq(pts[2].1, pts[3].1) && eq(pts[3].0, pts[0].0);
    let v_first = eq(pts[0].0, pts[1].0) && eq(pts[1].1, pts[2].1) && eq(pts[2].0, pts[3].0) && eq(pts[3].1, pts[0].1);
    if !h_first && !v_first {
        return None;
    }
    let xs = pts.iter().map(|p| p.0);
    let ys = pts.iter().map(|p| p.1);
    let x0 = xs.clone().fold(f32::MAX, f32::min);
    let x1 = xs.fold(f32::MIN, f32::max);
    let y0 = ys.clone().fold(f32::MAX, f32::min);
    let y1 = ys.fold(f32::MIN, f32::max);
    Some((x0, y0, x1, y1))
}

/// Plain text of a page, in content order (used for search and copying).
pub fn page_text(doc: &Doc, idx: usize) -> String {
    let page = &doc.pages[idx];
    let mut content = Vec::new();
    match doc.dget(&page.dict, "Contents") {
        Obj::Stream(s) => content = doc.decode(&s),
        Obj::Arr(a) => {
            for c in a.iter() {
                if let Obj::Stream(s) = doc.res(c) {
                    content.extend_from_slice(&doc.decode(&s));
                    content.push(b'\n');
                }
            }
        }
        _ => {}
    }
    let mut out = String::new();
    let mut lx = Lexer::new(&content, 0);
    lx.refs = false;
    let mut ops: Vec<Obj> = Vec::new();
    let mut font: Option<Rc<Font>> = None;
    let res = &page.resources;
    let r = R {
        doc,
        cv: Canvas::new(1, 1, PixelFormat::Rgbx),
        w: 1,
        h: 1,
        gs: Gs {
            ctm: Tf::ID,
            fill_cs: Cs::Gray,
            stroke_cs: Cs::Gray,
            fill: Paint::None,
            stroke: Paint::None,
            fill_a: 1.0,
            stroke_a: 1.0,
            lw: 1.0,
            cap: Cap::Butt,
            join: Join::Miter,
            miter: 10.0,
            dash: Vec::new(),
            dash_off: 0.0,
            clip: Clip { x0: 0, y0: 0, x1: 0, y1: 0, mask: None },
            font: None,
            fsize: 12.0,
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
            tl: 0.0,
            rise: 0.0,
            tr: 0,
        },
        stack: Vec::new(),
        path: Vec::new(),
        cur: (0.0, 0.0),
        start: (0.0, 0.0),
        pending_clip: None,
        tm: Tf::ID,
        tlm: Tf::ID,
        text_clip: None,
        base_ctm: Tf::ID,
        depth: 0,
        ops: 0,
        hidden: 0,
        marked: Vec::new(),
    };
    let push = |f: &Option<Rc<Font>>, s: &[u8], out: &mut String| {
        if let Some(f) = f {
            for (c, _) in f.codes(s) {
                out.push_str(&f.unicode(c));
            }
        }
    };
    loop {
        let t = lx.next();
        match t {
            Tok::Eof => break,
            Tok::Kw(k) => {
                match k {
                    b"Tf" => {
                        if ops.len() >= 2 {
                            if let Some(n) = ops[ops.len() - 2].as_name() {
                                font = r.load_font(res, n);
                            }
                        }
                    }
                    b"Tj" | b"'" | b"\"" => {
                        if k != b"Tj" {
                            out.push('\n');
                        }
                        if let Some(s) = ops.last().and_then(|o| o.as_str()) {
                            push(&font, s, &mut out);
                        }
                    }
                    b"TJ" => {
                        if let Some(a) = ops.last().and_then(|o| o.as_arr()) {
                            for e in a {
                                match e {
                                    Obj::Str(s) => push(&font, s, &mut out),
                                    o => {
                                        if o.as_f32().unwrap_or(0.0) < -200.0 {
                                            out.push(' ');
                                        }
                                    }
                                }
                            }
                        }
                    }
                    b"Td" | b"TD" | b"T*" | b"Tm" => {
                        if !out.ends_with('\n') && !out.ends_with(' ') {
                            out.push(' ');
                        }
                    }
                    b"ET" => out.push('\n'),
                    _ => {}
                }
                ops.clear();
            }
            other => {
                let o = parse_obj(&mut lx, other, 0);
                ops.push(o);
                if ops.len() > 64 {
                    ops.remove(0);
                }
            }
        }
        if out.len() > 2_000_000 {
            break;
        }
    }
    out
}
