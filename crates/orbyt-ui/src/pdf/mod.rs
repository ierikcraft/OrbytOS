//! PDF engine for PDFer: object parser, cross-reference tables and streams, filters,
//! standard security handler, and a page renderer (`render`) with embedded TrueType /
//! CFF / Type 1 glyph outlines (`font`). Everything is `no_std` + `alloc`.

pub mod ccitt;
pub mod crypt;
pub mod font;
pub mod func;
pub mod render;

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

// ───────────────────────────── objects ─────────────────────────────

#[derive(Clone, Debug)]
pub enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f32),
    Name(String),
    Str(Vec<u8>),
    Arr(Vec<Obj>),
    Dict(Dict),
    Stream(Rc<Stream>),
    Ref(u32, u16),
}

#[derive(Clone, Debug, Default)]
pub struct Dict(pub Vec<(String, Obj)>);

impl Dict {
    pub fn get(&self, k: &str) -> Option<&Obj> {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }
    pub fn has(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    pub fn name(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|o| o.as_name())
    }
}

#[derive(Debug)]
pub struct Stream {
    pub dict: Dict,
    pub raw: Vec<u8>,
}

impl Obj {
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Obj::Int(i) => Some(*i as f32),
            Obj::Real(r) => Some(*r),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Obj::Int(i) => Some(*i),
            Obj::Real(r) => Some(*r as i64),
            _ => None,
        }
    }
    pub fn as_name(&self) -> Option<&str> {
        match self {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&[u8]> {
        match self {
            Obj::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_arr(&self) -> Option<&[Obj]> {
        match self {
            Obj::Arr(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Obj::Dict(d) => Some(d),
            Obj::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }
    pub fn as_stream(&self) -> Option<&Rc<Stream>> {
        match self {
            Obj::Stream(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Obj::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Obj::Null)
    }
}

// ───────────────────────────── lexer ─────────────────────────────

#[derive(Debug)]
pub enum Tok<'a> {
    Int(i64),
    Real(f32),
    Name(String),
    Str(Vec<u8>),
    AOpen,
    AClose,
    DOpen,
    DClose,
    Kw(&'a [u8]),
    Eof,
}

#[inline]
pub fn is_ws(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}

#[inline]
pub fn is_delim(c: u8) -> bool {
    matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

pub fn hexval(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub struct Lexer<'a> {
    pub d: &'a [u8],
    pub p: usize,
    /// Parse `n g R` as references (off inside content streams).
    pub refs: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(d: &'a [u8], p: usize) -> Self {
        Self { d, p, refs: true }
    }

    pub fn skip_ws(&mut self) {
        let d = self.d;
        loop {
            while self.p < d.len() && is_ws(d[self.p]) {
                self.p += 1;
            }
            if self.p < d.len() && d[self.p] == b'%' {
                while self.p < d.len() && d[self.p] != b'\n' && d[self.p] != b'\r' {
                    self.p += 1;
                }
            } else {
                break;
            }
        }
    }

    pub fn next(&mut self) -> Tok<'a> {
        let d = self.d;
        loop {
            self.skip_ws();
            if self.p >= d.len() {
                return Tok::Eof;
            }
            let c = d[self.p];
            match c {
                b'[' => {
                    self.p += 1;
                    return Tok::AOpen;
                }
                b']' => {
                    self.p += 1;
                    return Tok::AClose;
                }
                b'<' => {
                    if self.p + 1 < d.len() && d[self.p + 1] == b'<' {
                        self.p += 2;
                        return Tok::DOpen;
                    }
                    self.p += 1;
                    return Tok::Str(self.hex_string());
                }
                b'>' => {
                    if self.p + 1 < d.len() && d[self.p + 1] == b'>' {
                        self.p += 2;
                        return Tok::DClose;
                    }
                    self.p += 1;
                    return Tok::Kw(&d[self.p - 1..self.p]);
                }
                b'(' => {
                    self.p += 1;
                    return Tok::Str(self.lit_string());
                }
                b')' => {
                    self.p += 1;
                    continue;
                }
                b'/' => {
                    self.p += 1;
                    return Tok::Name(self.name());
                }
                b'{' | b'}' => {
                    self.p += 1;
                    return Tok::Kw(&d[self.p - 1..self.p]);
                }
                b'+' | b'-' | b'.' | b'0'..=b'9' => return self.number(),
                _ => {
                    let s = self.p;
                    while self.p < d.len() && !is_ws(d[self.p]) && !is_delim(d[self.p]) {
                        self.p += 1;
                    }
                    if self.p == s {
                        self.p += 1;
                    }
                    return Tok::Kw(&d[s..self.p]);
                }
            }
        }
    }

    fn number(&mut self) -> Tok<'a> {
        let d = self.d;
        let mut neg = false;
        while self.p < d.len() && (d[self.p] == b'+' || d[self.p] == b'-') {
            if d[self.p] == b'-' {
                neg = !neg;
            }
            self.p += 1;
        }
        let mut ip: i64 = 0;
        let mut any = false;
        while self.p < d.len() && d[self.p].is_ascii_digit() {
            ip = ip.saturating_mul(10).saturating_add((d[self.p] - b'0') as i64);
            self.p += 1;
            any = true;
        }
        if self.p < d.len() && d[self.p] == b'.' {
            self.p += 1;
            let mut frac = 0.0f64;
            let mut scale = 0.1f64;
            while self.p < d.len() && d[self.p].is_ascii_digit() {
                frac += (d[self.p] - b'0') as f64 * scale;
                scale *= 0.1;
                self.p += 1;
            }
            // Stray signs inside a number ("4.-2") are skipped like other readers do.
            while self.p < d.len() && (d[self.p] == b'-' || d[self.p] == b'+') && self.p + 1 < d.len() && d[self.p + 1].is_ascii_digit() {
                self.p += 1;
                while self.p < d.len() && d[self.p].is_ascii_digit() {
                    self.p += 1;
                }
            }
            let v = ip as f64 + frac;
            return Tok::Real(if neg { -v as f32 } else { v as f32 });
        }
        if !any {
            return Tok::Real(0.0);
        }
        Tok::Int(if neg { -ip } else { ip })
    }

    fn name(&mut self) -> String {
        let d = self.d;
        let mut s = String::new();
        while self.p < d.len() && !is_ws(d[self.p]) && !is_delim(d[self.p]) {
            let c = d[self.p];
            if c == b'#' && self.p + 2 < d.len() {
                if let (Some(h), Some(l)) = (hexval(d[self.p + 1]), hexval(d[self.p + 2])) {
                    s.push((h * 16 + l) as char);
                    self.p += 3;
                    continue;
                }
            }
            s.push(c as char);
            self.p += 1;
        }
        s
    }

    fn hex_string(&mut self) -> Vec<u8> {
        let d = self.d;
        let mut out = Vec::new();
        let mut hi: Option<u8> = None;
        while self.p < d.len() {
            let c = d[self.p];
            self.p += 1;
            if c == b'>' {
                break;
            }
            if let Some(v) = hexval(c) {
                match hi {
                    None => hi = Some(v),
                    Some(h) => {
                        out.push(h * 16 + v);
                        hi = None;
                    }
                }
            }
        }
        if let Some(h) = hi {
            out.push(h * 16);
        }
        out
    }

    fn lit_string(&mut self) -> Vec<u8> {
        let d = self.d;
        let mut out = Vec::new();
        let mut depth = 1;
        while self.p < d.len() {
            let c = d[self.p];
            self.p += 1;
            match c {
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(c);
                }
                b'\\' => {
                    if self.p >= d.len() {
                        break;
                    }
                    let e = d[self.p];
                    self.p += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => {
                            if self.p < d.len() && d[self.p] == b'\n' {
                                self.p += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                if self.p < d.len() && (b'0'..=b'7').contains(&d[self.p]) {
                                    v = v * 8 + (d[self.p] - b'0') as u32;
                                    self.p += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push(v as u8);
                        }
                        _ => out.push(e),
                    }
                }
                b'\r' => {
                    if self.p < d.len() && d[self.p] == b'\n' {
                        self.p += 1;
                    }
                    out.push(b'\n');
                }
                _ => out.push(c),
            }
        }
        out
    }
}

/// Builds an object from its first token (arrays and dictionaries read the rest).
pub fn parse_obj(lx: &mut Lexer, tok: Tok, depth: u32) -> Obj {
    if depth > 96 {
        return Obj::Null;
    }
    match tok {
        Tok::Int(i) => {
            if lx.refs && i >= 0 {
                let save = lx.p;
                if let Tok::Int(g) = lx.next() {
                    if g >= 0 {
                        if let Tok::Kw(b"R") = lx.next() {
                            return Obj::Ref(i as u32, g as u16);
                        }
                    }
                }
                lx.p = save;
            }
            Obj::Int(i)
        }
        Tok::Real(r) => Obj::Real(r),
        Tok::Name(n) => Obj::Name(n),
        Tok::Str(s) => Obj::Str(s),
        Tok::AOpen => {
            let mut v = Vec::new();
            loop {
                let t = lx.next();
                match t {
                    Tok::AClose | Tok::Eof => break,
                    Tok::DClose => break,
                    Tok::Kw(b"endobj") | Tok::Kw(b"stream") => break,
                    _ => v.push(parse_obj(lx, t, depth + 1)),
                }
            }
            Obj::Arr(v)
        }
        Tok::DOpen => {
            let mut d = Dict::default();
            loop {
                match lx.next() {
                    Tok::DClose | Tok::Eof => break,
                    Tok::Kw(b"endobj") | Tok::Kw(b"stream") => break,
                    Tok::Name(k) => {
                        let t = lx.next();
                        match t {
                            Tok::DClose => {
                                d.0.push((k, Obj::Null));
                                break;
                            }
                            Tok::Kw(b"endobj") => break,
                            _ => {
                                let v = parse_obj(lx, t, depth + 1);
                                d.0.push((k, v));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Obj::Dict(d)
        }
        Tok::Kw(b"true") => Obj::Bool(true),
        Tok::Kw(b"false") => Obj::Bool(false),
        _ => Obj::Null,
    }
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    let last = hay.len() - needle.len();
    let mut i = from;
    while i <= last {
        if hay[i] == needle[0] && &hay[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if hay.len() < needle.len() {
        return None;
    }
    let mut i = hay.len() - needle.len();
    loop {
        if &hay[i..i + needle.len()] == needle {
            return Some(i);
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

// ───────────────────────────── document ─────────────────────────────

#[derive(Clone, Copy, Debug)]
enum XEnt {
    Off(usize),
    Stm(u32),
    Free,
}

pub struct Page {
    pub dict: Dict,
    pub resources: Dict,
    /// Visible box (CropBox ∩ MediaBox), normalized `[x0, y0, x1, y1]`.
    pub bbox: [f32; 4],
    pub rotate: i32,
}

impl Page {
    pub fn width(&self) -> f32 {
        self.bbox[2] - self.bbox[0]
    }
    pub fn height(&self) -> f32 {
        self.bbox[3] - self.bbox[1]
    }
    /// Size in points once `/Rotate` is applied.
    pub fn display_size(&self) -> (f32, f32) {
        if self.rotate % 180 != 0 {
            (self.height(), self.width())
        } else {
            (self.width(), self.height())
        }
    }
}

pub struct Doc {
    pub data: Vec<u8>,
    xref: BTreeMap<u32, XEnt>,
    pub trailer: Dict,
    cache: RefCell<BTreeMap<u32, Obj>>,
    objstm: RefCell<BTreeMap<u32, Rc<(Vec<u8>, Vec<(u32, usize)>)>>>,
    scan: RefCell<Option<BTreeMap<u32, usize>>>,
    loading: RefCell<Vec<u32>>,
    crypt: Option<crypt::Crypt>,
    pub pages: Vec<Page>,
    pub title: Option<String>,
    /// Fonts already loaded, by object number (shared by every page).
    pub(crate) fonts: RefCell<BTreeMap<u32, Rc<font::Font>>>,
    /// Optional-content groups that are off by default.
    pub(crate) oc_off: Vec<u32>,
}

impl Doc {
    pub fn open(mut data: Vec<u8>) -> Result<Doc, &'static str> {
        if data.len() < 16 {
            return Err("El archivo está vacío");
        }
        match find(&data[..data.len().min(1024)], b"%PDF", 0) {
            Some(0) => {}
            Some(p) => {
                data.drain(..p);
            }
            None => {
                if find(&data, b"obj", 0).is_none() {
                    return Err("No es un archivo PDF");
                }
            }
        }
        let mut doc = Doc {
            data,
            xref: BTreeMap::new(),
            trailer: Dict::default(),
            cache: RefCell::new(BTreeMap::new()),
            objstm: RefCell::new(BTreeMap::new()),
            scan: RefCell::new(None),
            loading: RefCell::new(Vec::new()),
            crypt: None,
            pages: Vec::new(),
            title: None,
            fonts: RefCell::new(BTreeMap::new()),
            oc_off: Vec::new(),
        };
        let ok = doc.load_xref_chain();
        let mut rebuilt = false;
        if !ok || !doc.trailer.has("Root") {
            doc.reconstruct();
            rebuilt = true;
        }
        doc.crypt = crypt::Crypt::setup(&doc)?;
        if doc.crypt.is_some() {
            doc.cache.borrow_mut().clear();
            doc.objstm.borrow_mut().clear();
        }
        doc.load_pages();
        if doc.pages.is_empty() && !rebuilt {
            doc.xref.clear();
            doc.cache.borrow_mut().clear();
            doc.reconstruct();
            doc.load_pages();
        }
        if doc.pages.is_empty() {
            return Err("No se encontraron páginas en el PDF");
        }
        doc.title = doc.read_title();
        doc.oc_off = doc.read_oc_off();
        Ok(doc)
    }

    fn read_oc_off(&self) -> Vec<u32> {
        let root = self.dget(&self.trailer, "Root");
        let Some(cat) = root.as_dict() else { return Vec::new() };
        let ocp = self.dget(cat, "OCProperties");
        let Some(d) = ocp.as_dict().map(|o| self.dget(o, "D")) else { return Vec::new() };
        let Some(dd) = d.as_dict() else { return Vec::new() };
        match dd.get("OFF").map(|o| self.res(o)) {
            Some(Obj::Arr(a)) => a.iter().filter_map(|o| if let Obj::Ref(n, _) = o { Some(*n) } else { None }).collect(),
            _ => Vec::new(),
        }
    }

    fn read_title(&self) -> Option<String> {
        let info = self.dget(&self.trailer, "Info");
        let t = info.as_dict().map(|d| self.dget(d, "Title"))?;
        let s = text_string(t.as_str()?);
        let s = String::from(s.trim());
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    // ── cross-reference ──

    fn load_xref_chain(&mut self) -> bool {
        let len = self.data.len();
        let tail = len.saturating_sub(4096);
        let Some(sx) = rfind(&self.data[tail..], b"startxref").map(|p| p + tail) else {
            return false;
        };
        let mut lx = Lexer::new(&self.data, sx + 9);
        let Tok::Int(start) = lx.next() else {
            return false;
        };
        let mut off = start as usize;
        let mut visited: Vec<usize> = Vec::new();
        let mut first = true;
        while off < len && !visited.contains(&off) && visited.len() < 128 {
            visited.push(off);
            let Some(tr) = self.read_xref_section(off) else {
                if first {
                    return false;
                }
                break;
            };
            if let Some(xs) = tr.get("XRefStm").and_then(|o| o.as_int()) {
                let _ = self.read_xref_section(xs as usize);
            }
            if first {
                self.trailer = tr.clone();
                first = false;
            } else {
                for (k, v) in tr.0.iter() {
                    if !self.trailer.has(k) && (k == "Root" || k == "Info" || k == "Encrypt" || k == "ID") {
                        self.trailer.0.push((k.clone(), v.clone()));
                    }
                }
            }
            match tr.get("Prev").and_then(|o| o.as_int()) {
                Some(p) if p >= 0 => off = p as usize,
                _ => break,
            }
        }
        !first
    }

    fn read_xref_section(&mut self, off: usize) -> Option<Dict> {
        // Tolerate offsets that point a few bytes early or late.
        let off = self.fix_xref_offset(off)?;
        let data = core::mem::take(&mut self.data);
        let r = self.read_xref_inner(&data, off);
        self.data = data;
        r
    }

    fn fix_xref_offset(&self, off: usize) -> Option<usize> {
        let d = &self.data;
        let check = |p: usize| -> bool {
            if p >= d.len() {
                return false;
            }
            let mut lx = Lexer::new(d, p);
            match lx.next() {
                Tok::Kw(b"xref") => true,
                Tok::Int(_) => matches!(lx.next(), Tok::Int(_)) && matches!(lx.next(), Tok::Kw(b"obj")),
                _ => false,
            }
        };
        if check(off) {
            return Some(off);
        }
        let lo = off.saturating_sub(64);
        let hi = (off + 64).min(d.len());
        for p in lo..hi {
            if (p == 0 || is_ws(d[p - 1])) && check(p) {
                return Some(p);
            }
        }
        None
    }

    fn read_xref_inner(&mut self, data: &[u8], off: usize) -> Option<Dict> {
        let mut lx = Lexer::new(data, off);
        match lx.next() {
            Tok::Kw(b"xref") => loop {
                match lx.next() {
                    Tok::Int(start) => {
                        let Tok::Int(count) = lx.next() else {
                            return None;
                        };
                        for i in 0..count.max(0) {
                            let a = lx.next();
                            let b = lx.next();
                            let c = lx.next();
                            match (a, b, c) {
                                (Tok::Int(o), Tok::Int(_g), Tok::Kw(k)) => {
                                    let num = (start + i) as u32;
                                    self.xref.entry(num).or_insert(if k == b"n" { XEnt::Off(o as usize) } else { XEnt::Free });
                                }
                                _ => break,
                            }
                        }
                    }
                    Tok::Kw(b"trailer") => {
                        let t = lx.next();
                        let tr = parse_obj(&mut lx, t, 0);
                        return match tr {
                            Obj::Dict(d) => Some(d),
                            _ => None,
                        };
                    }
                    _ => return None,
                }
            },
            Tok::Int(_) => {
                let (obj, _) = parse_indirect(data, off, None, &|_| None)?;
                let st = obj.as_stream()?.clone();
                let d = &st.dict;
                if d.name("Type") != Some("XRef") {
                    return None;
                }
                let w: Vec<usize> = d.get("W")?.as_arr()?.iter().map(|o| o.as_int().unwrap_or(0).max(0) as usize).collect();
                if w.len() < 3 || w.iter().any(|&x| x > 8) {
                    return None;
                }
                let size = d.get("Size").and_then(|o| o.as_int()).unwrap_or(0).max(0);
                let index: Vec<i64> = match d.get("Index").and_then(|o| o.as_arr()) {
                    Some(a) => a.iter().map(|o| o.as_int().unwrap_or(0)).collect(),
                    None => vec![0, size],
                };
                let bytes = decode_filters(&st.dict, &st.raw, None).0;
                let rec = w[0] + w[1] + w[2];
                if rec == 0 {
                    return None;
                }
                let field = |p: usize, n: usize| -> u64 {
                    let mut v = 0u64;
                    for k in 0..n {
                        v = (v << 8) | *bytes.get(p + k).unwrap_or(&0) as u64;
                    }
                    v
                };
                let mut pos = 0usize;
                for pair in index.chunks(2) {
                    if pair.len() < 2 {
                        break;
                    }
                    for i in 0..pair[1].max(0) {
                        if pos + rec > bytes.len() {
                            break;
                        }
                        let t = if w[0] == 0 { 1 } else { field(pos, w[0]) };
                        let f2 = field(pos + w[0], w[1]);
                        let num = (pair[0] + i) as u32;
                        let e = match t {
                            0 => XEnt::Free,
                            1 => XEnt::Off(f2 as usize),
                            2 => XEnt::Stm(f2 as u32),
                            _ => {
                                pos += rec;
                                continue;
                            }
                        };
                        self.xref.entry(num).or_insert(e);
                        pos += rec;
                    }
                }
                Some(d.clone())
            }
            _ => None,
        }
    }

    /// Rebuilds the object index by scanning the whole file (damaged or missing xref).
    fn reconstruct(&mut self) {
        let idx = scan_objects(&self.data);
        let mut stms = Vec::new();
        for (&num, &off) in idx.iter() {
            self.xref.insert(num, XEnt::Off(off));
            // Peek for object streams and catalogs.
            let d = &self.data;
            let end = (off + 512).min(d.len());
            if find(&d[off..end], b"/ObjStm", 0).is_some() {
                stms.push(num);
            }
        }
        *self.scan.borrow_mut() = Some(idx);
        for sn in stms {
            if let Some(e) = self.objstm_entries(sn) {
                for &(n, _) in e.1.iter() {
                    self.xref.entry(n).or_insert(XEnt::Stm(sn));
                }
            }
        }
        // Trailer: the last `trailer` dictionary, else find the catalog.
        let mut tr = Dict::default();
        let mut p = 0;
        while let Some(t) = find(&self.data, b"trailer", p) {
            let mut lx = Lexer::new(&self.data, t + 7);
            let tok = lx.next();
            if let Obj::Dict(d) = parse_obj(&mut lx, tok, 0) {
                for (k, v) in d.0 {
                    if let Some(slot) = tr.0.iter_mut().find(|(n, _)| *n == k) {
                        slot.1 = v;
                    } else {
                        tr.0.push((k, v));
                    }
                }
            }
            p = t + 7;
        }
        let root_ok = tr.get("Root").map(|r| self.res(r).as_dict().map(|d| d.name("Type") == Some("Catalog")).unwrap_or(false)).unwrap_or(false);
        if !root_ok {
            let nums: Vec<u32> = self.xref.keys().copied().collect();
            for n in nums.into_iter().rev() {
                let o = self.get(n);
                if let Some(d) = o.as_dict() {
                    if d.name("Type") == Some("Catalog") && d.has("Pages") {
                        tr.0.retain(|(k, _)| k != "Root");
                        tr.0.push((String::from("Root"), Obj::Ref(n, 0)));
                        break;
                    }
                }
            }
        }
        self.trailer = tr;
    }

    // ── objects ──

    pub fn get(&self, num: u32) -> Obj {
        if let Some(o) = self.cache.borrow().get(&num) {
            return o.clone();
        }
        {
            let l = self.loading.borrow();
            if l.contains(&num) || l.len() > 48 {
                return Obj::Null;
            }
        }
        self.loading.borrow_mut().push(num);
        let o = self.load(num).unwrap_or(Obj::Null);
        self.loading.borrow_mut().pop();
        if !matches!(o, Obj::Stream(_)) || self.cache.borrow().len() < 4096 {
            self.cache.borrow_mut().insert(num, o.clone());
        }
        o
    }

    fn load(&self, num: u32) -> Option<Obj> {
        match self.xref.get(&num).copied() {
            Some(XEnt::Off(off)) => {
                if let Some((o, g)) = self.parse_at(off, Some(num)) {
                    return Some(self.decrypt(o, num, g));
                }
            }
            Some(XEnt::Stm(sn)) => {
                if let Some(o) = self.load_from_objstm(sn, num) {
                    return Some(o);
                }
            }
            Some(XEnt::Free) => return None,
            None => {}
        }
        let off = *self.scan_index().get(&num)?;
        let (o, g) = self.parse_at(off, Some(num))?;
        Some(self.decrypt(o, num, g))
    }

    fn scan_index(&self) -> core::cell::Ref<'_, BTreeMap<u32, usize>> {
        if self.scan.borrow().is_none() {
            *self.scan.borrow_mut() = Some(scan_objects(&self.data));
        }
        core::cell::Ref::map(self.scan.borrow(), |s| s.as_ref().unwrap())
    }

    fn parse_at(&self, off: usize, expect: Option<u32>) -> Option<(Obj, u16)> {
        let len_of = |o: &Obj| -> Option<usize> {
            match o {
                Obj::Int(i) => Some(*i as usize),
                Obj::Ref(n, _) => self.get(*n).as_int().map(|v| v as usize),
                _ => None,
            }
        };
        parse_indirect(&self.data, off, expect, &len_of)
    }

    fn decrypt(&self, o: Obj, num: u32, gen: u16) -> Obj {
        match &self.crypt {
            Some(c) if c.encrypt_obj != Some(num) => c.decrypt_obj(o, num, gen),
            _ => o,
        }
    }

    fn objstm_entries(&self, sn: u32) -> Option<Rc<(Vec<u8>, Vec<(u32, usize)>)>> {
        if let Some(e) = self.objstm.borrow().get(&sn) {
            return Some(e.clone());
        }
        let o = self.get(sn);
        let st = o.as_stream()?;
        let n = self.dget(&st.dict, "N").as_int()?.max(0) as usize;
        let first = self.dget(&st.dict, "First").as_int()?.max(0) as usize;
        let data = self.decode(st);
        let mut lx = Lexer::new(&data, 0);
        lx.refs = false;
        let mut list = Vec::with_capacity(n);
        for _ in 0..n {
            match (lx.next(), lx.next()) {
                (Tok::Int(a), Tok::Int(b)) => list.push((a as u32, first + b as usize)),
                _ => break,
            }
        }
        let e = Rc::new((data, list));
        self.objstm.borrow_mut().insert(sn, e.clone());
        Some(e)
    }

    fn load_from_objstm(&self, sn: u32, num: u32) -> Option<Obj> {
        let e = self.objstm_entries(sn)?;
        let &(_, off) = e.1.iter().find(|(n, _)| *n == num)?;
        if off >= e.0.len() {
            return None;
        }
        let mut lx = Lexer::new(&e.0, off);
        let t = lx.next();
        Some(parse_obj(&mut lx, t, 0))
    }

    /// Resolves references (following chains).
    pub fn res(&self, o: &Obj) -> Obj {
        let mut cur = match o {
            Obj::Ref(n, _) => self.get(*n),
            _ => return o.clone(),
        };
        let mut k = 0;
        while let Obj::Ref(n, _) = cur {
            k += 1;
            if k > 16 {
                return Obj::Null;
            }
            cur = self.get(n);
        }
        cur
    }

    pub fn dget(&self, d: &Dict, k: &str) -> Obj {
        match d.get(k) {
            Some(o) => self.res(o),
            None => Obj::Null,
        }
    }

    pub fn num(&self, d: &Dict, k: &str) -> Option<f32> {
        self.dget(d, k).as_f32()
    }

    /// Number array of the dictionary entry (resolving each element).
    pub fn nums(&self, d: &Dict, k: &str) -> Option<Vec<f32>> {
        let o = self.dget(d, k);
        let a = o.as_arr()?;
        Some(a.iter().map(|x| self.res(x).as_f32().unwrap_or(0.0)).collect())
    }

    /// Decoded stream data (image filters such as DCT are left encoded).
    pub fn decode(&self, st: &Stream) -> Vec<u8> {
        self.decode_full(st).0
    }

    pub fn decode_full(&self, st: &Stream) -> (Vec<u8>, Option<(String, Dict)>) {
        // Resolve indirect filter parameters first.
        let mut d = st.dict.clone();
        for key in ["Filter", "DecodeParms", "F", "DP"] {
            if let Some(v) = d.get(key).cloned() {
                let r = self.res(&v);
                let r = match r {
                    Obj::Arr(a) => Obj::Arr(a.iter().map(|x| self.res(x)).collect()),
                    other => other,
                };
                if let Some(slot) = d.0.iter_mut().find(|(n, _)| n == key) {
                    slot.1 = r;
                }
            }
        }
        decode_filters(&d, &st.raw, Some(self))
    }

    // ── pages ──

    fn load_pages(&mut self) {
        let root = self.dget(&self.trailer, "Root");
        let Some(cat) = root.as_dict() else {
            return;
        };
        let pages_ref = cat.get("Pages").cloned().unwrap_or(Obj::Null);
        let mut out = Vec::new();
        let mut seen = Vec::new();
        self.walk_pages(&pages_ref, None, None, None, 0, 0, &mut out, &mut seen);
        if out.is_empty() {
            // Fall back to every /Type /Page object in file order.
            let nums: Vec<u32> = self.xref.keys().copied().collect();
            for n in nums {
                let o = self.get(n);
                if let Some(d) = o.as_dict() {
                    if d.name("Type") == Some("Page") {
                        self.walk_pages(&Obj::Ref(n, 0), None, None, None, 0, 0, &mut out, &mut seen);
                    }
                }
            }
        }
        self.pages = out;
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_pages(
        &self,
        node: &Obj,
        res: Option<Dict>,
        mbox: Option<[f32; 4]>,
        cbox: Option<[f32; 4]>,
        rot: i32,
        depth: u32,
        out: &mut Vec<Page>,
        seen: &mut Vec<u32>,
    ) {
        if depth > 64 || out.len() > 20000 {
            return;
        }
        if let Obj::Ref(n, _) = node {
            if seen.contains(n) {
                return;
            }
            seen.push(*n);
        }
        let o = self.res(node);
        let Some(d) = o.as_dict() else {
            return;
        };
        let res = match self.dget(d, "Resources") {
            Obj::Dict(r) => Some(r),
            _ => res,
        };
        let rect = |k: &str| -> Option<[f32; 4]> {
            let v = self.nums(d, k)?;
            if v.len() < 4 {
                return None;
            }
            Some([v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
        };
        let mbox = rect("MediaBox").or(mbox);
        let cbox = rect("CropBox").or(cbox);
        let rot = self.dget(d, "Rotate").as_int().map(|r| r as i32).unwrap_or(rot);
        let is_tree = d.name("Type") == Some("Pages") || (d.name("Type") != Some("Page") && d.has("Kids"));
        if is_tree {
            if let Obj::Arr(kids) = self.dget(d, "Kids") {
                for k in kids.iter() {
                    self.walk_pages(k, res.clone(), mbox, cbox, rot, depth + 1, out, seen);
                }
            }
            return;
        }
        let mut b = mbox.unwrap_or([0.0, 0.0, 612.0, 792.0]);
        if let Some(c) = cbox {
            let i = [b[0].max(c[0]), b[1].max(c[1]), b[2].min(c[2]), b[3].min(c[3])];
            if i[2] - i[0] > 1.0 && i[3] - i[1] > 1.0 {
                b = i;
            }
        }
        if b[2] - b[0] < 1.0 || b[3] - b[1] < 1.0 {
            b = [0.0, 0.0, 612.0, 792.0];
        }
        let rot = ((rot % 360) + 360) % 360 / 90 * 90;
        out.push(Page { dict: d.clone(), resources: res.unwrap_or_default(), bbox: b, rotate: rot });
    }
}

/// Parses `num gen obj … endobj` at `off`, reading a following stream if present.
fn parse_indirect(data: &[u8], off: usize, expect: Option<u32>, len_of: &dyn Fn(&Obj) -> Option<usize>) -> Option<(Obj, u16)> {
    if off >= data.len() {
        return None;
    }
    let mut lx = Lexer::new(data, off);
    let Tok::Int(n) = lx.next() else {
        return None;
    };
    let Tok::Int(g) = lx.next() else {
        return None;
    };
    let Tok::Kw(b"obj") = lx.next() else {
        return None;
    };
    if let Some(e) = expect {
        if n as u32 != e {
            return None;
        }
    }
    let t = lx.next();
    let obj = parse_obj(&mut lx, t, 0);
    if let Obj::Dict(d) = &obj {
        let save = lx.p;
        if let Tok::Kw(b"stream") = lx.next() {
            let mut s = lx.p;
            if s < data.len() && data[s] == b'\r' {
                s += 1;
            }
            if s < data.len() && data[s] == b'\n' {
                s += 1;
            }
            let declared = d.get("Length").and_then(len_of);
            let ends_ok = |e: usize| -> bool {
                if e > data.len() {
                    return false;
                }
                let mut q = e;
                while q < data.len() && is_ws(data[q]) {
                    q += 1;
                }
                data[q..].starts_with(b"endstream")
            };
            let end = match declared {
                Some(l) if s.checked_add(l).map(ends_ok).unwrap_or(false) => s + l,
                _ => {
                    let mut e = find(data, b"endstream", s).unwrap_or(data.len());
                    if e > s && data[e - 1] == b'\n' {
                        e -= 1;
                    }
                    if e > s && data[e - 1] == b'\r' {
                        e -= 1;
                    }
                    e
                }
            };
            let end = end.max(s).min(data.len());
            return Some((Obj::Stream(Rc::new(Stream { dict: d.clone(), raw: data[s..end].to_vec() })), g as u16));
        }
        let _ = save;
    }
    Some((obj, g as u16))
}

/// Finds every `N G obj` in the file (later definitions win).
fn scan_objects(d: &[u8]) -> BTreeMap<u32, usize> {
    let mut map = BTreeMap::new();
    let mut p = 0;
    while let Some(i) = find(d, b"obj", p) {
        p = i + 3;
        if p < d.len() && !is_ws(d[p]) && !is_delim(d[p]) {
            continue;
        }
        // Walk back over "gen" and "num".
        let mut j = i;
        while j > 0 && is_ws(d[j - 1]) {
            j -= 1;
        }
        let ge = j;
        while j > 0 && d[j - 1].is_ascii_digit() {
            j -= 1;
        }
        if j == ge {
            continue;
        }
        while j > 0 && is_ws(d[j - 1]) {
            j -= 1;
        }
        let ne = j;
        while j > 0 && d[j - 1].is_ascii_digit() {
            j -= 1;
        }
        if j == ne || ne - j > 10 {
            continue;
        }
        if j > 0 && !is_ws(d[j - 1]) && !is_delim(d[j - 1]) {
            continue;
        }
        let mut num: u64 = 0;
        for &c in &d[j..ne] {
            num = num * 10 + (c - b'0') as u64;
        }
        if num < u32::MAX as u64 {
            map.insert(num as u32, j);
        }
    }
    map
}

/// PDF text string (UTF-16BE with BOM, UTF-8 with BOM, or PDFDocEncoding ≈ Latin-1).
pub fn text_string(b: &[u8]) -> String {
    if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
        let units: Vec<u16> = b[2..].chunks(2).filter(|c| c.len() == 2).map(|c| ((c[0] as u16) << 8) | c[1] as u16).collect();
        return char::decode_utf16(units.into_iter()).map(|r| r.unwrap_or('\u{FFFD}')).collect();
    }
    if b.len() >= 3 && b[0] == 0xEF && b[1] == 0xBB && b[2] == 0xBF {
        return String::from_utf8_lossy(&b[3..]).into_owned();
    }
    b.iter().map(|&c| font::winansi_char(c)).collect()
}

// ───────────────────────────── filters ─────────────────────────────

fn filter_list(d: &Dict) -> (Vec<String>, Vec<Option<Dict>>) {
    let f = d.get("Filter").or_else(|| d.get("F"));
    let p = d.get("DecodeParms").or_else(|| d.get("DP"));
    let names: Vec<String> = match f {
        Some(Obj::Name(n)) => vec![n.clone()],
        Some(Obj::Arr(a)) => a.iter().filter_map(|o| o.as_name().map(String::from)).collect(),
        _ => Vec::new(),
    };
    let parms: Vec<Option<Dict>> = match p {
        Some(Obj::Dict(dd)) => vec![Some(dd.clone())],
        Some(Obj::Arr(a)) => a.iter().map(|o| o.as_dict().cloned()).collect(),
        _ => Vec::new(),
    };
    (names, parms)
}

/// Applies the stream's filters. Image codecs (DCT, JPX, CCITT, JBIG2) stop the chain and
/// are returned with their parameters for the image decoder.
pub fn decode_filters(d: &Dict, raw: &[u8], _doc: Option<&Doc>) -> (Vec<u8>, Option<(String, Dict)>) {
    let (names, parms) = filter_list(d);
    let mut data: Vec<u8> = raw.to_vec();
    for (i, f) in names.iter().enumerate() {
        let p = parms.get(i).cloned().flatten().unwrap_or_default();
        data = match f.as_str() {
            "FlateDecode" | "Fl" => predict(flate(&data), &p),
            "LZWDecode" | "LZW" => {
                let early = p.get("EarlyChange").and_then(|o| o.as_int()).unwrap_or(1) != 0;
                predict(lzw(&data, early), &p)
            }
            "ASCIIHexDecode" | "AHx" => ahx(&data),
            "ASCII85Decode" | "A85" => a85(&data),
            "RunLengthDecode" | "RL" => rle(&data),
            "Crypt" => data,
            "DCTDecode" | "DCT" | "JPXDecode" | "CCITTFaxDecode" | "CCF" | "JBIG2Decode" => {
                let canon = match f.as_str() {
                    "DCT" => "DCTDecode",
                    "CCF" => "CCITTFaxDecode",
                    other => other,
                };
                return (data, Some((String::from(canon), p)));
            }
            _ => data,
        };
    }
    (data, None)
}

pub fn flate(data: &[u8]) -> Vec<u8> {
    let zhdr = data.len() >= 2 && (data[0] & 0x0F) == 8 && (((data[0] as u16) << 8) | data[1] as u16) % 31 == 0;
    if zhdr {
        if let Ok((v, _)) = orbyt_gfx::png::inflate_raw(&data[2..]) {
            return v;
        }
    }
    if let Ok((v, _)) = orbyt_gfx::png::inflate_raw(data) {
        return v;
    }
    // Damaged stream: inflate as much as possible by trimming the tail.
    let body = if zhdr { &data[2..] } else { data };
    let mut cut = body.len();
    while cut > 64 {
        cut = cut * 7 / 8;
        if let Ok((v, _)) = orbyt_gfx::png::inflate_raw(&body[..cut]) {
            return v;
        }
    }
    Vec::new()
}

fn predict(data: Vec<u8>, p: &Dict) -> Vec<u8> {
    let pred = p.get("Predictor").and_then(|o| o.as_int()).unwrap_or(1);
    if pred < 2 {
        return data;
    }
    let colors = p.get("Colors").and_then(|o| o.as_int()).unwrap_or(1).clamp(1, 32) as usize;
    let bpc = p.get("BitsPerComponent").and_then(|o| o.as_int()).unwrap_or(8).clamp(1, 16) as usize;
    let cols = p.get("Columns").and_then(|o| o.as_int()).unwrap_or(1).max(1) as usize;
    let bpp = ((colors * bpc + 7) / 8).max(1);
    let row = (colors * bpc * cols + 7) / 8;
    if pred == 2 {
        let mut out = data;
        if bpc == 8 {
            for r in out.chunks_mut(row) {
                for i in bpp..r.len() {
                    r[i] = r[i].wrapping_add(r[i - bpp]);
                }
            }
        }
        return out;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row];
    let mut cur = vec![0u8; row];
    let mut i = 0;
    while i < data.len() {
        let ft = data[i];
        i += 1;
        let n = row.min(data.len() - i);
        cur[..n].copy_from_slice(&data[i..i + n]);
        for b in cur[n..].iter_mut() {
            *b = 0;
        }
        i += n;
        for x in 0..row {
            let a = if x >= bpp { cur[x - bpp] as i32 } else { 0 };
            let b = prev[x] as i32;
            let c = if x >= bpp { prev[x - bpp] as i32 } else { 0 };
            let v = cur[x] as i32;
            cur[x] = match ft {
                1 => v + a,
                2 => v + b,
                3 => v + (a + b) / 2,
                4 => {
                    let pp = a + b - c;
                    let pa = (pp - a).abs();
                    let pb = (pp - b).abs();
                    let pc = (pp - c).abs();
                    v + if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                _ => v,
            } as u8;
        }
        out.extend_from_slice(&cur[..n]);
        core::mem::swap(&mut prev, &mut cur);
    }
    out
}

fn lzw(data: &[u8], early: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut dict: Vec<Vec<u8>> = (0..256).map(|i| vec![i as u8]).collect();
    dict.push(Vec::new());
    dict.push(Vec::new());
    let mut bits = 9u32;
    let mut buf = 0u32;
    let mut nbits = 0u32;
    let mut prev: Option<usize> = None;
    let e = if early { 1 } else { 0 };
    for &byte in data {
        buf = (buf << 8) | byte as u32;
        nbits += 8;
        while nbits >= bits {
            let code = ((buf >> (nbits - bits)) & ((1 << bits) - 1)) as usize;
            nbits -= bits;
            if code == 256 {
                dict.truncate(258);
                bits = 9;
                prev = None;
                continue;
            }
            if code == 257 {
                return out;
            }
            let entry = if code < dict.len() {
                dict[code].clone()
            } else if let Some(p) = prev {
                let mut v = dict[p].clone();
                v.push(dict[p][0]);
                v
            } else {
                return out;
            };
            out.extend_from_slice(&entry);
            if let Some(p) = prev {
                if dict.len() < 4096 {
                    let mut v = dict[p].clone();
                    v.push(entry[0]);
                    dict.push(v);
                }
            }
            prev = Some(code);
            let n = dict.len() + e;
            bits = if n >= 2048 {
                12
            } else if n >= 1024 {
                11
            } else if n >= 512 {
                10
            } else {
                9
            };
        }
    }
    out
}

fn ahx(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut hi: Option<u8> = None;
    for &c in data {
        if c == b'>' {
            break;
        }
        if let Some(v) = hexval(c) {
            match hi {
                None => hi = Some(v),
                Some(h) => {
                    out.push(h * 16 + v);
                    hi = None;
                }
            }
        }
    }
    if let Some(h) = hi {
        out.push(h * 16);
    }
    out
}

fn a85(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut grp = [0u32; 5];
    let mut n = 0;
    let mut i = 0;
    if data.starts_with(b"<~") {
        i = 2;
    }
    while i < data.len() {
        let c = data[i];
        i += 1;
        if c == b'~' {
            break;
        }
        if is_ws(c) {
            continue;
        }
        if c == b'z' && n == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&c) {
            continue;
        }
        grp[n] = (c - b'!') as u32;
        n += 1;
        if n == 5 {
            let v = grp.iter().fold(0u64, |a, &d| a * 85 + d as u64) as u32;
            out.extend_from_slice(&v.to_be_bytes());
            n = 0;
        }
    }
    if n > 1 {
        for k in n..5 {
            grp[k] = 84;
        }
        let v = grp.iter().fold(0u64, |a, &d| a * 85 + d as u64) as u32;
        out.extend_from_slice(&v.to_be_bytes()[..n - 1]);
    }
    out
}

fn rle(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let l = data[i] as usize;
        i += 1;
        if l == 128 {
            break;
        }
        if l < 128 {
            let end = (i + l + 1).min(data.len());
            out.extend_from_slice(&data[i..end]);
            i = end;
        } else if i < data.len() {
            for _ in 0..(257 - l) {
                out.push(data[i]);
            }
            i += 1;
        }
    }
    out
}
