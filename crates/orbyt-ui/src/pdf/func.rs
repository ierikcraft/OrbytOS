//! PDF functions (sampled, exponential, stitching, PostScript calculator) and the float
//! helpers they need in `no_std`.

use alloc::vec::Vec;

use super::{Doc, Obj, Tok, Lexer};
use crate::web::svg::{cosf, sinf, sqrtf};

pub fn floorf(x: f32) -> f32 {
    orbyt_gfx::webfont::floorf(x)
}

pub fn expf(x: f32) -> f32 {
    if x > 88.0 {
        return f32::MAX;
    }
    if x < -87.0 {
        return 0.0;
    }
    // e^x = 2^k · e^r with |r| ≤ ln2/2.
    let k = floorf(x / core::f32::consts::LN_2 + 0.5);
    let r = x - k * core::f32::consts::LN_2;
    let mut term = 1.0f32;
    let mut sum = 1.0f32;
    for i in 1..10 {
        term *= r / i as f32;
        sum += term;
    }
    let ki = k as i32;
    sum * f32::from_bits(((ki + 127).clamp(1, 254) as u32) << 23)
}

pub fn lnf(x: f32) -> f32 {
    if !(x > 0.0) {
        return f32::MIN;
    }
    let bits = x.to_bits();
    let e = ((bits >> 23) & 0xFF) as i32 - 127;
    let m = f32::from_bits((bits & 0x007F_FFFF) | 0x3F80_0000); // [1, 2)
    // ln(m) via atanh series: ln(m) = 2·atanh((m-1)/(m+1)).
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let mut s = 0.0f32;
    let mut p = t;
    let mut k = 1.0f32;
    for _ in 0..8 {
        s += p / k;
        p *= t2;
        k += 2.0;
    }
    2.0 * s + e as f32 * core::f32::consts::LN_2
}

pub fn powf(x: f32, y: f32) -> f32 {
    if y == 1.0 {
        return x;
    }
    if x <= 0.0 {
        if x == 0.0 {
            return if y > 0.0 { 0.0 } else { 1.0 };
        }
        // Negative base with integer exponent.
        if floorf(y) == y {
            let v = expf(y * lnf(-x));
            return if (y as i64) % 2 == 0 { v } else { -v };
        }
        return 0.0;
    }
    expf(y * lnf(x))
}

pub fn atan2_deg(y: f32, x: f32) -> f32 {
    // Polynomial atan, good to ~0.01°.
    let ax = if x < 0.0 { -x } else { x };
    let ay = if y < 0.0 { -y } else { y };
    if ax == 0.0 && ay == 0.0 {
        return 0.0;
    }
    let (a, swap) = if ay > ax { (ax / ay, true) } else { (ay / ax, false) };
    let s = a * a;
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if swap {
        r = core::f32::consts::FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = core::f32::consts::PI - r;
    }
    if y < 0.0 {
        r = -r;
    }
    let mut d = r * 180.0 / core::f32::consts::PI;
    if d < 0.0 {
        d += 360.0;
    }
    d
}

#[derive(Debug, Clone)]
pub enum Ps {
    Num(f32),
    Op(&'static str),
    If(Vec<Ps>),
    IfElse(Vec<Ps>, Vec<Ps>),
}

#[derive(Debug, Clone)]
pub enum Func {
    Sampled { domain: Vec<f32>, range: Vec<f32>, size: Vec<usize>, encode: Vec<f32>, decode: Vec<f32>, nout: usize, samples: Vec<f32> },
    Exp { domain: Vec<f32>, c0: Vec<f32>, c1: Vec<f32>, n: f32 },
    Stitch { domain: Vec<f32>, fns: Vec<Func>, bounds: Vec<f32>, encode: Vec<f32> },
    Calc { domain: Vec<f32>, range: Vec<f32>, code: Vec<Ps> },
    Multi(Vec<Func>),
}

fn interp(x: f32, xmin: f32, xmax: f32, ymin: f32, ymax: f32) -> f32 {
    if xmax == xmin {
        return ymin;
    }
    ymin + (x - xmin) * (ymax - ymin) / (xmax - xmin)
}

impl Func {
    pub fn parse(doc: &Doc, o: &Obj) -> Option<Func> {
        Self::parse_d(doc, o, 0)
    }

    fn parse_d(doc: &Doc, o: &Obj, depth: u32) -> Option<Func> {
        if depth > 8 {
            return None;
        }
        let o = doc.res(o);
        if let Obj::Arr(a) = &o {
            let fs: Vec<Func> = a.iter().filter_map(|f| Self::parse_d(doc, f, depth + 1)).collect();
            return if fs.is_empty() { None } else { Some(Func::Multi(fs)) };
        }
        let d = o.as_dict()?;
        let ft = doc.num(d, "FunctionType")? as i32;
        let domain = doc.nums(d, "Domain").unwrap_or_else(|| alloc::vec![0.0, 1.0]);
        let range = doc.nums(d, "Range").unwrap_or_default();
        match ft {
            0 => {
                let st = o.as_stream()?;
                let size: Vec<usize> = doc.nums(d, "Size")?.iter().map(|v| (*v as usize).max(1)).collect();
                let bps = doc.num(d, "BitsPerSample").unwrap_or(8.0) as u32;
                let nout = range.len() / 2;
                if nout == 0 || size.is_empty() || size.len() * 2 > domain.len() {
                    return None;
                }
                let encode = doc.nums(d, "Encode").unwrap_or_else(|| size.iter().flat_map(|&s| [0.0, (s - 1) as f32]).collect());
                let decode = doc.nums(d, "Decode").unwrap_or_else(|| range.clone());
                let data = doc.decode(st);
                let total: usize = size.iter().product::<usize>().saturating_mul(nout);
                if total > 4_000_000 {
                    return None;
                }
                let maxv = if bps >= 32 { u32::MAX as f32 } else { ((1u64 << bps) - 1) as f32 };
                let mut samples = Vec::with_capacity(total);
                let mut bitpos = 0usize;
                for _ in 0..total {
                    let mut v: u32 = 0;
                    for _ in 0..bps {
                        let byte = *data.get(bitpos / 8).unwrap_or(&0);
                        let bit = (byte >> (7 - bitpos % 8)) & 1;
                        v = (v << 1) | bit as u32;
                        bitpos += 1;
                    }
                    samples.push(v as f32 / maxv);
                }
                Some(Func::Sampled { domain, range, size, encode, decode, nout, samples })
            }
            2 => {
                let c0 = doc.nums(d, "C0").unwrap_or_else(|| alloc::vec![0.0]);
                let c1 = doc.nums(d, "C1").unwrap_or_else(|| alloc::vec![1.0]);
                let n = doc.num(d, "N").unwrap_or(1.0);
                Some(Func::Exp { domain, c0, c1, n })
            }
            3 => {
                let fs = doc.dget(d, "Functions");
                let fns: Vec<Func> = fs.as_arr()?.iter().filter_map(|f| Self::parse_d(doc, f, depth + 1)).collect();
                if fns.is_empty() {
                    return None;
                }
                let bounds = doc.nums(d, "Bounds").unwrap_or_default();
                let encode = doc.nums(d, "Encode").unwrap_or_default();
                Some(Func::Stitch { domain, fns, bounds, encode })
            }
            4 => {
                let st = o.as_stream()?;
                let data = doc.decode(st);
                let mut lx = Lexer::new(&data, 0);
                lx.refs = false;
                // Skip to the outer '{'.
                loop {
                    match lx.next() {
                        Tok::Kw(b"{") => break,
                        Tok::Eof => return None,
                        _ => {}
                    }
                }
                let code = parse_ps(&mut lx, 0);
                Some(Func::Calc { domain, range, code })
            }
            _ => None,
        }
    }

    pub fn eval(&self, input: &[f32], out: &mut Vec<f32>) {
        match self {
            Func::Multi(fs) => {
                for f in fs {
                    let mut o = Vec::new();
                    f.eval(input, &mut o);
                    out.push(*o.first().unwrap_or(&0.0));
                }
            }
            Func::Exp { domain, c0, c1, n } => {
                let x = input.first().copied().unwrap_or(0.0).clamp(domain[0], (*domain.get(1).unwrap_or(&1.0)).max(domain[0]));
                let xn = if *n == 1.0 { x } else { powf(x, *n) };
                let m = c0.len().max(c1.len());
                for i in 0..m {
                    let a = c0.get(i).copied().unwrap_or(0.0);
                    let b = c1.get(i).copied().unwrap_or(1.0);
                    out.push(a + xn * (b - a));
                }
            }
            Func::Stitch { domain, fns, bounds, encode } => {
                let d0 = domain[0];
                let d1 = *domain.get(1).unwrap_or(&1.0);
                let x = input.first().copied().unwrap_or(0.0).clamp(d0, (d1).max(d0));
                let mut k = 0;
                while k < bounds.len() && x >= bounds[k] {
                    k += 1;
                }
                let k = k.min(fns.len() - 1);
                let lo = if k == 0 { d0 } else { bounds[k - 1] };
                let hi = if k < bounds.len() { bounds[k] } else { d1 };
                let e0 = encode.get(2 * k).copied().unwrap_or(0.0);
                let e1 = encode.get(2 * k + 1).copied().unwrap_or(1.0);
                let xe = interp(x, lo, hi, e0, e1);
                fns[k].eval(&[xe], out);
            }
            Func::Sampled { domain, range, size, encode, decode, nout, samples } => {
                let m = size.len();
                // Linear interpolation along the first input, nearest for the others.
                let mut idx = [0f32; 8];
                for i in 0..m.min(8) {
                    let x = input.get(i).copied().unwrap_or(0.0).clamp(domain[2 * i], (domain[2 * i + 1]).max(domain[2 * i]));
                    let e = interp(x, domain[2 * i], domain[2 * i + 1], encode[2 * i], encode[2 * i + 1]);
                    idx[i] = e.clamp(0.0, ((size[i] - 1) as f32).max(0.0));
                }
                let mut base = 0usize;
                let mut stride = 1usize;
                for i in 1..m.min(8) {
                    stride *= size[i - 1];
                    base += (idx[i] + 0.5) as usize * stride;
                }
                let i0 = idx[0] as usize;
                let i1 = (i0 + 1).min(size[0] - 1);
                let t = idx[0] - i0 as f32;
                for j in 0..*nout {
                    let a = samples.get((base + i0) * nout + j).copied().unwrap_or(0.0);
                    let b = samples.get((base + i1) * nout + j).copied().unwrap_or(0.0);
                    let s = a + (b - a) * t;
                    let v = decode.get(2 * j).copied().unwrap_or(0.0) + s * (decode.get(2 * j + 1).copied().unwrap_or(1.0) - decode.get(2 * j).copied().unwrap_or(0.0));
                    out.push(v.clamp(range[2 * j], (range[2 * j + 1]).max(range[2 * j])));
                }
            }
            Func::Calc { domain, range, code } => {
                let mut st: Vec<f32> = Vec::with_capacity(32);
                for (i, v) in input.iter().enumerate() {
                    let lo = domain.get(2 * i).copied().unwrap_or(f32::MIN);
                    let hi = domain.get(2 * i + 1).copied().unwrap_or(f32::MAX);
                    st.push(v.clamp(lo, (hi).max(lo)));
                }
                run_ps(code, &mut st, 0);
                let n = range.len() / 2;
                let start = st.len().saturating_sub(n);
                for (j, v) in st[start..].iter().enumerate() {
                    out.push(v.clamp(range[2 * j], (range[2 * j + 1]).max(range[2 * j])));
                }
                while out.len() < n {
                    out.push(0.0);
                }
            }
        }
    }
}

const PS_OPS: &[&str] = &[
    "abs", "add", "atan", "ceiling", "cos", "cvi", "cvr", "div", "exp", "floor", "idiv", "ln", "log", "mod", "mul", "neg", "round", "sin", "sqrt", "sub", "truncate", "and",
    "bitshift", "eq", "false", "ge", "gt", "le", "lt", "ne", "not", "or", "true", "xor", "copy", "dup", "exch", "index", "pop", "roll",
];

fn parse_ps(lx: &mut Lexer, depth: u32) -> Vec<Ps> {
    let mut out = Vec::new();
    if depth > 16 {
        return out;
    }
    loop {
        match lx.next() {
            Tok::Eof => break,
            Tok::Int(i) => out.push(Ps::Num(i as f32)),
            Tok::Real(r) => out.push(Ps::Num(r)),
            Tok::Kw(b"}") => break,
            Tok::Kw(b"{") => {
                let a = parse_ps(lx, depth + 1);
                // Look ahead for a second block (ifelse) or `if`.
                let save = lx.p;
                match lx.next() {
                    Tok::Kw(b"{") => {
                        let b = parse_ps(lx, depth + 1);
                        let _ = lx.next(); // ifelse
                        out.push(Ps::IfElse(a, b));
                    }
                    Tok::Kw(b"if") => out.push(Ps::If(a)),
                    _ => {
                        lx.p = save;
                    }
                }
            }
            Tok::Kw(k) => {
                if let Some(op) = PS_OPS.iter().find(|o| o.as_bytes() == k) {
                    out.push(Ps::Op(op));
                }
            }
            _ => {}
        }
    }
    out
}

fn run_ps(code: &[Ps], st: &mut Vec<f32>, depth: u32) {
    if depth > 32 {
        return;
    }
    macro_rules! pop {
        () => {
            st.pop().unwrap_or(0.0)
        };
    }
    for op in code {
        if st.len() > 1000 {
            return;
        }
        match op {
            Ps::Num(v) => st.push(*v),
            Ps::If(a) => {
                if pop!() != 0.0 {
                    run_ps(a, st, depth + 1);
                }
            }
            Ps::IfElse(a, b) => {
                if pop!() != 0.0 {
                    run_ps(a, st, depth + 1);
                } else {
                    run_ps(b, st, depth + 1);
                }
            }
            Ps::Op(o) => {
                let b2 = |v: bool| if v { 1.0 } else { 0.0 };
                match *o {
                    "abs" => {
                        let a = pop!();
                        st.push(if a < 0.0 { -a } else { a });
                    }
                    "add" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(a + b);
                    }
                    "sub" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(a - b);
                    }
                    "mul" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(a * b);
                    }
                    "div" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(if b == 0.0 { 0.0 } else { a / b });
                    }
                    "idiv" => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        st.push(if b == 0 { 0.0 } else { (a / b) as f32 });
                    }
                    "mod" => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        st.push(if b == 0 { 0.0 } else { (a % b) as f32 });
                    }
                    "neg" => {
                        let a = pop!();
                        st.push(-a);
                    }
                    "atan" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(atan2_deg(a, b));
                    }
                    "ceiling" => {
                        let a = pop!();
                        st.push(-floorf(-a));
                    }
                    "floor" => {
                        let a = pop!();
                        st.push(floorf(a));
                    }
                    "round" => {
                        let a = pop!();
                        st.push(floorf(a + 0.5));
                    }
                    "truncate" | "cvi" => {
                        let a = pop!();
                        st.push(a as i64 as f32);
                    }
                    "cvr" => {}
                    "cos" => {
                        let a = pop!();
                        st.push(cosf(a * core::f32::consts::PI / 180.0));
                    }
                    "sin" => {
                        let a = pop!();
                        st.push(sinf(a * core::f32::consts::PI / 180.0));
                    }
                    "sqrt" => {
                        let a = pop!();
                        st.push(sqrtf(a));
                    }
                    "exp" => {
                        let e = pop!();
                        let b = pop!();
                        st.push(powf(b, e));
                    }
                    "ln" => {
                        let a = pop!();
                        st.push(lnf(a));
                    }
                    "log" => {
                        let a = pop!();
                        st.push(lnf(a) / core::f32::consts::LN_10);
                    }
                    "eq" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(b2(a == b));
                    }
                    "ne" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(b2(a != b));
                    }
                    "gt" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(b2(a > b));
                    }
                    "ge" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(b2(a >= b));
                    }
                    "lt" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(b2(a < b));
                    }
                    "le" => {
                        let b = pop!();
                        let a = pop!();
                        st.push(b2(a <= b));
                    }
                    "true" => st.push(1.0),
                    "false" => st.push(0.0),
                    "not" => {
                        let a = pop!();
                        st.push(b2(a == 0.0));
                    }
                    "and" => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        st.push((a & b) as f32);
                    }
                    "or" => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        st.push((a | b) as f32);
                    }
                    "xor" => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        st.push((a ^ b) as f32);
                    }
                    "bitshift" => {
                        let s = pop!() as i64;
                        let a = pop!() as i64;
                        st.push(if s >= 0 { (a << s.min(62)) as f32 } else { (a >> (-s).min(62)) as f32 });
                    }
                    "dup" => {
                        let a = *st.last().unwrap_or(&0.0);
                        st.push(a);
                    }
                    "pop" => {
                        st.pop();
                    }
                    "exch" => {
                        let n = st.len();
                        if n >= 2 {
                            st.swap(n - 1, n - 2);
                        }
                    }
                    "copy" => {
                        let n = pop!().max(0.0) as usize;
                        let l = st.len();
                        if n <= l {
                            for i in l - n..l {
                                let v = st[i];
                                st.push(v);
                            }
                        }
                    }
                    "index" => {
                        let n = pop!().max(0.0) as usize;
                        let l = st.len();
                        let v = if n < l { st[l - 1 - n] } else { 0.0 };
                        st.push(v);
                    }
                    "roll" => {
                        let j = pop!() as i64;
                        let n = pop!().max(0.0) as usize;
                        let l = st.len();
                        if n > 0 && n <= l {
                            let s = &mut st[l - n..];
                            let k = (((j % n as i64) + n as i64) % n as i64) as usize;
                            s.rotate_right(k);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
