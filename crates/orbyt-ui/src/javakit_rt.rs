//! Runtime helpers for JavaKit: f64 math without libm, dates, number formatting and a
//! backtracking regular-expression engine with JavaScript syntax.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

// ───────────────────────────── math ─────────────────────────────

pub const PI: f64 = core::f64::consts::PI;

pub fn floor(x: f64) -> f64 {
    if !x.is_finite() || x.abs() >= 4.5e15 {
        return x;
    }
    let t = x as i64 as f64;
    if t > x {
        t - 1.0
    } else {
        t
    }
}

fn sin_kernel(x: f64) -> f64 {
    // |x| <= pi/4
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    for k in 1..12 {
        term *= -x2 / ((2 * k) as f64 * (2 * k + 1) as f64);
        sum += term;
    }
    sum
}

fn cos_kernel(x: f64) -> f64 {
    let x2 = x * x;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..12 {
        term *= -x2 / ((2 * k - 1) as f64 * (2 * k) as f64);
        sum += term;
    }
    sum
}

/// Reduces x to r in [-pi/4, pi/4] and quadrant q.
fn reduce(x: f64) -> (f64, i64) {
    let q = floor(x / (PI / 2.0) + 0.5);
    let r = x - q * (PI / 2.0);
    (r, (q as i64).rem_euclid(4))
}

pub fn sin(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce(x);
    match q {
        0 => sin_kernel(r),
        1 => cos_kernel(r),
        2 => -sin_kernel(r),
        _ => -cos_kernel(r),
    }
}

pub fn cos(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (r, q) = reduce(x);
    match q {
        0 => cos_kernel(r),
        1 => -sin_kernel(r),
        2 => -cos_kernel(r),
        _ => sin_kernel(r),
    }
}

pub fn tan(x: f64) -> f64 {
    sin(x) / cos(x)
}

pub fn atan(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x < 0.0 {
        return -atan(-x);
    }
    if x > 1.0 {
        return PI / 2.0 - atan(1.0 / x);
    }
    // reduce further: atan(x) = 2 atan(x / (1 + sqrt(1 + x²)))
    let y = x / (1.0 + sqrt(1.0 + x * x));
    let y2 = y * y;
    let mut term = y;
    let mut sum = y;
    for k in 1..40 {
        term *= -y2;
        let add = term / (2 * k + 1) as f64;
        sum += add;
        if add.abs() < 1e-17 {
            break;
        }
    }
    2.0 * sum
}

pub fn atan2(y: f64, x: f64) -> f64 {
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 {
        if y >= 0.0 {
            atan(y / x) + PI
        } else {
            atan(y / x) - PI
        }
    } else if y > 0.0 {
        PI / 2.0
    } else if y < 0.0 {
        -PI / 2.0
    } else {
        0.0
    }
}

pub fn sqrt(x: f64) -> f64 {
    super::javakit::js_sqrt(x)
}

pub fn asin(x: f64) -> f64 {
    if !(-1.0..=1.0).contains(&x) {
        return f64::NAN;
    }
    atan2(x, sqrt(1.0 - x * x))
}

pub fn acos(x: f64) -> f64 {
    if !(-1.0..=1.0).contains(&x) {
        return f64::NAN;
    }
    atan2(sqrt(1.0 - x * x), x)
}

pub fn exp(x: f64) -> f64 {
    super::javakit::js_exp_pub(x)
}

pub fn ln(x: f64) -> f64 {
    super::javakit::js_ln_pub(x)
}

pub fn cbrt(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let neg = x < 0.0;
    let a = x.abs();
    let mut g = exp(ln(a) / 3.0);
    for _ in 0..4 {
        g = g - (g * g * g - a) / (3.0 * g * g);
    }
    if neg {
        -g
    } else {
        g
    }
}

// ───────────────────────────── dates ─────────────────────────────

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Broken-down time: (year, month 0-11, day, hours, minutes, seconds, ms, weekday 0=Sunday)
pub fn date_fields(t: f64) -> [i64; 8] {
    let t = t as i64;
    let days = t.div_euclid(86_400_000);
    let ms = t.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let wd = (days + 4).rem_euclid(7);
    [y, m - 1, d, ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000, wd]
}

pub fn make_time(y: f64, mo: f64, d: f64, h: f64, mi: f64, s: f64, ms: f64) -> f64 {
    if !(y.is_finite() && mo.is_finite() && d.is_finite() && h.is_finite() && mi.is_finite() && s.is_finite() && ms.is_finite()) {
        return f64::NAN;
    }
    let ym = y as i64 + floor(mo / 12.0) as i64;
    let mn = (mo as i64).rem_euclid(12) + 1;
    let days = days_from_civil(ym, mn, 1) + d as i64 - 1;
    days as f64 * 86_400_000.0 + h * 3_600_000.0 + mi * 60_000.0 + s * 1000.0 + ms
}

const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub const WD_ES: [&str; 7] = ["domingo", "lunes", "martes", "miércoles", "jueves", "viernes", "sábado"];
pub const MON_ES: [&str; 12] = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];

pub fn date_to_string(t: f64) -> String {
    if !t.is_finite() {
        return String::from("Invalid Date");
    }
    let f = date_fields(t);
    format!("{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000", WD[f[7] as usize], MON[f[1] as usize], f[2], f[0], f[3], f[4], f[5])
}

pub fn date_iso(t: f64) -> String {
    if !t.is_finite() {
        return String::from("Invalid Date");
    }
    let f = date_fields(t);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", f[0], f[1] + 1, f[2], f[3], f[4], f[5], f[6])
}

pub fn date_locale(t: f64, date: bool, time: bool) -> String {
    if !t.is_finite() {
        return String::from("Invalid Date");
    }
    let f = date_fields(t);
    let ds = format!("{}/{}/{}", f[2], f[1] + 1, f[0]);
    let ts = format!("{}:{:02}:{:02}", f[3], f[4], f[5]);
    match (date, time) {
        (true, true) => format!("{}, {}", ds, ts),
        (true, false) => ds,
        _ => ts,
    }
}

/// Parses ISO-8601 dates and the common "Month DD, YYYY [HH:MM[:SS]]" form.
pub fn parse_date(s: &str) -> f64 {
    let s = s.trim();
    let b = s.as_bytes();
    let num = |a: usize, n: usize| -> Option<i64> { s.get(a..a + n).and_then(|x| x.parse::<i64>().ok()) };
    if b.len() >= 4 && b[0].is_ascii_digit() {
        let y = match num(0, 4) {
            Some(y) => y,
            None => return f64::NAN,
        };
        let mo = if b.len() >= 7 && b[4] == b'-' { num(5, 2).unwrap_or(1) } else { 1 };
        let d = if b.len() >= 10 && b[7] == b'-' { num(8, 2).unwrap_or(1) } else { 1 };
        let (mut h, mut mi, mut sec, mut ms) = (0, 0, 0, 0);
        if b.len() >= 16 && (b[10] == b'T' || b[10] == b' ') {
            h = num(11, 2).unwrap_or(0);
            mi = num(14, 2).unwrap_or(0);
            if b.len() >= 19 && b[16] == b':' {
                sec = num(17, 2).unwrap_or(0);
                if b.len() >= 23 && b[19] == b'.' {
                    ms = num(20, 3).unwrap_or(0);
                }
            }
        }
        let mut t = make_time(y as f64, (mo - 1) as f64, d as f64, h as f64, mi as f64, sec as f64, ms as f64);
        // explicit offset +HH:MM
        if let Some(p) = s.rfind(['+', '-']).filter(|&p| p > 18) {
            let sign = if b[p] == b'-' { -1.0 } else { 1.0 };
            let oh = num(p + 1, 2).unwrap_or(0) as f64;
            let om = s.get(p + 3..).map(|x| x.trim_start_matches(':')).and_then(|x| x.get(..2)).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
            t -= sign * (oh * 3_600_000.0 + om * 60_000.0);
        }
        return t;
    }
    // "December 17, 1995 03:24:00" / "Dec 17 1995"
    let parts: Vec<&str> = s.split(|c: char| c == ' ' || c == ',').filter(|x| !x.is_empty()).collect();
    let mut month = None;
    let mut nums: Vec<i64> = Vec::new();
    let mut time = (0i64, 0i64, 0i64);
    for p in &parts {
        let pl = p.to_ascii_lowercase();
        if let Some(i) = MON.iter().position(|m| pl.starts_with(&m.to_ascii_lowercase())) {
            month = Some(i as i64);
        } else if p.contains(':') {
            let t: Vec<i64> = p.split(':').filter_map(|x| x.parse().ok()).collect();
            time = (*t.first().unwrap_or(&0), *t.get(1).unwrap_or(&0), *t.get(2).unwrap_or(&0));
        } else if let Ok(n) = p.parse::<i64>() {
            nums.push(n);
        }
    }
    match (month, nums.as_slice()) {
        (Some(m), [d, y, ..]) => make_time(*y as f64, m as f64, *d as f64, time.0 as f64, time.1 as f64, time.2 as f64, 0.0),
        _ => f64::NAN,
    }
}

// ───────────────────────────── number formatting ─────────────────────────────

fn pow10(n: i32) -> f64 {
    let mut r = 1.0;
    for _ in 0..n.unsigned_abs() {
        r *= 10.0;
    }
    if n < 0 {
        1.0 / r
    } else {
        r
    }
}

pub fn to_fixed(x: f64, digits: usize) -> String {
    if !x.is_finite() {
        return super::javakit::format_num(x);
    }
    if x.abs() >= 1e21 {
        return super::javakit::format_num(x);
    }
    let d = digits.min(20);
    let neg = x < 0.0;
    let scaled = x.abs() * pow10(d as i32);
    let r = floor(scaled + 0.5);
    // integer digits from a u128 to avoid float formatting artefacts
    let n = r as u128;
    let mut s = format!("{}", n);
    if d > 0 {
        while s.len() <= d {
            s.insert(0, '0');
        }
        let dot = s.len() - d;
        s.insert(dot, '.');
    }
    if neg && s.chars().any(|c| c != '0' && c != '.') {
        s.insert(0, '-');
    }
    s
}

pub fn to_precision(x: f64, p: usize) -> String {
    if !x.is_finite() || x == 0.0 {
        return if x == 0.0 { to_fixed(0.0, p.saturating_sub(1)) } else { super::javakit::format_num(x) };
    }
    let p = p.clamp(1, 21);
    let e = floor(super::javakit::js_log10(x.abs())) as i32;
    if e < -6 || e >= p as i32 {
        let m = x / pow10(e);
        format!("{}e{}{}", to_fixed(m, p - 1), if e >= 0 { "+" } else { "-" }, e.abs())
    } else {
        to_fixed(x, (p as i32 - 1 - e).max(0) as usize)
    }
}

pub fn to_exponential(x: f64, digits: Option<usize>) -> String {
    if !x.is_finite() {
        return super::javakit::format_num(x);
    }
    if x == 0.0 {
        return format!("{}e+0", to_fixed(0.0, digits.unwrap_or(0)));
    }
    let e = floor(super::javakit::js_log10(x.abs())) as i32;
    let m = x / pow10(e);
    let ms = match digits {
        Some(d) => to_fixed(m, d),
        None => super::javakit::format_num(m),
    };
    format!("{}e{}{}", ms, if e >= 0 { "+" } else { "-" }, e.abs())
}

pub fn to_radix(x: f64, radix: u32) -> String {
    if radix == 10 || !x.is_finite() {
        return super::javakit::format_num(x);
    }
    let neg = x < 0.0;
    let a = x.abs();
    let mut ip = floor(a);
    let mut frac = a - ip;
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut s = Vec::new();
    if ip == 0.0 {
        s.push(b'0');
    }
    while ip >= 1.0 {
        let d = (ip % radix as f64) as usize;
        s.push(digits[d]);
        ip = floor(ip / radix as f64);
    }
    s.reverse();
    let mut out = String::from_utf8(s).unwrap_or_default();
    if frac > 0.0 {
        out.push('.');
        for _ in 0..20 {
            frac *= radix as f64;
            let d = floor(frac) as usize;
            out.push(digits[d.min(35)] as char);
            frac -= d as f64;
            if frac <= 1e-12 {
                break;
            }
        }
    }
    if neg {
        out.insert(0, '-');
    }
    out
}

/// es-ES style grouping ("1.234.567,89").
pub fn to_locale(x: f64, min_frac: usize, max_frac: usize) -> String {
    if !x.is_finite() {
        return super::javakit::format_num(x);
    }
    let mut s = to_fixed(x, max_frac);
    if s.contains('.') {
        while s.ends_with('0') && s.len() - s.find('.').unwrap() - 1 > min_frac {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    let neg = s.starts_with('-');
    let body = s.trim_start_matches('-');
    let (ip, fp) = match body.find('.') {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let mut grouped = String::new();
    if ip.len() > 4 {
        for (i, c) in ip.chars().enumerate() {
            if i > 0 && (ip.len() - i) % 3 == 0 {
                grouped.push('.');
            }
            grouped.push(c);
        }
    } else {
        grouped.push_str(ip);
    }
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&grouped);
    if let Some(f) = fp {
        out.push(',');
        out.push_str(f);
    }
    out
}

// ───────────────────────────── regular expressions ─────────────────────────────

#[derive(Clone, Debug)]
enum ClassItem {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Any,
    Class(Vec<ClassItem>, bool),
    Start,
    End,
    WordB(bool),
    Group(Vec<Vec<Node>>, Option<usize>),
    Repeat(Box<Node>, usize, usize, bool),
    Backref(usize),
    Look(Vec<Vec<Node>>, bool, bool),
}

#[derive(Debug)]
pub struct JsRegex {
    alts: Vec<Vec<Node>>,
    pub ncap: usize,
    pub names: Vec<(String, usize)>,
    icase: bool,
    multiline: bool,
    dotall: bool,
}

pub type Caps = Vec<Option<(usize, usize)>>;

struct RxParser<'a> {
    c: &'a [char],
    i: usize,
    ncap: usize,
    names: Vec<(String, usize)>,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl<'a> RxParser<'a> {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn alts(&mut self) -> Result<Vec<Vec<Node>>, String> {
        let mut out = vec![self.seq()?];
        while self.peek() == Some('|') {
            self.i += 1;
            out.push(self.seq()?);
        }
        Ok(out)
    }

    fn seq(&mut self) -> Result<Vec<Node>, String> {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            let atom = self.quant(atom)?;
            out.push(atom);
        }
        Ok(out)
    }

    fn quant(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            Some('{') => {
                // {n}, {n,}, {n,m}; otherwise a literal '{'
                let save = self.i;
                self.i += 1;
                let mut a = String::new();
                while let Some(d) = self.peek().filter(|d| d.is_ascii_digit()) {
                    a.push(d);
                    self.i += 1;
                }
                let mut b = None;
                if self.peek() == Some(',') {
                    self.i += 1;
                    let mut bs = String::new();
                    while let Some(d) = self.peek().filter(|d| d.is_ascii_digit()) {
                        bs.push(d);
                        self.i += 1;
                    }
                    b = Some(bs);
                }
                if a.is_empty() || self.peek() != Some('}') {
                    self.i = save;
                    return Ok(atom);
                }
                let mn: usize = a.parse().unwrap_or(0);
                let mx = match b {
                    None => mn,
                    Some(bs) if bs.is_empty() => usize::MAX,
                    Some(bs) => bs.parse().unwrap_or(mn),
                };
                (mn, mx)
            }
            _ => return Ok(atom),
        };
        self.i += 1;
        let greedy = if self.peek() == Some('?') {
            self.i += 1;
            false
        } else {
            true
        };
        Ok(Node::Repeat(Box::new(atom), min, max, greedy))
    }

    fn escape_class(c: char) -> Option<ClassItem> {
        Some(match c {
            'd' => ClassItem::Digit(false),
            'D' => ClassItem::Digit(true),
            'w' => ClassItem::Word(false),
            'W' => ClassItem::Word(true),
            's' => ClassItem::Space(false),
            'S' => ClassItem::Space(true),
            _ => return None,
        })
    }

    fn escape_char(&mut self, c: char) -> char {
        match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            'f' => '\u{c}',
            '0' => '\0',
            'x' => {
                let h: String = self.c[self.i..(self.i + 2).min(self.c.len())].iter().collect();
                self.i = (self.i + 2).min(self.c.len());
                u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('x')
            }
            'u' => {
                if self.peek() == Some('{') {
                    let end = self.c[self.i..].iter().position(|&x| x == '}').map(|p| self.i + p).unwrap_or(self.c.len());
                    let h: String = self.c[self.i + 1..end].iter().collect();
                    self.i = (end + 1).min(self.c.len());
                    u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('u')
                } else {
                    let h: String = self.c[self.i..(self.i + 4).min(self.c.len())].iter().collect();
                    self.i = (self.i + 4).min(self.c.len());
                    u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('u')
                }
            }
            other => other,
        }
    }

    fn atom(&mut self) -> Result<Node, String> {
        let c = self.peek().ok_or_else(|| String::from("regex vacía"))?;
        self.i += 1;
        Ok(match c {
            '.' => Node::Any,
            '^' => Node::Start,
            '$' => Node::End,
            '(' => {
                let mut cap = None;
                let mut look = None;
                if self.peek() == Some('?') {
                    self.i += 1;
                    match self.peek() {
                        Some(':') => self.i += 1,
                        Some('=') => {
                            self.i += 1;
                            look = Some((true, false));
                        }
                        Some('!') => {
                            self.i += 1;
                            look = Some((true, true));
                        }
                        Some('<') if matches!(self.c.get(self.i + 1), Some('=') | Some('!')) => {
                            let neg = self.c[self.i + 1] == '!';
                            self.i += 2;
                            look = Some((false, neg));
                        }
                        Some('<') => {
                            self.i += 1;
                            let mut name = String::new();
                            while let Some(ch) = self.peek() {
                                self.i += 1;
                                if ch == '>' {
                                    break;
                                }
                                name.push(ch);
                            }
                            self.ncap += 1;
                            cap = Some(self.ncap);
                            self.names.push((name, self.ncap));
                        }
                        _ => {}
                    }
                } else {
                    self.ncap += 1;
                    cap = Some(self.ncap);
                }
                let inner = self.alts()?;
                if self.peek() != Some(')') {
                    return Err(String::from("regex: falta ')'"));
                }
                self.i += 1;
                match look {
                    Some((ahead, neg)) => Node::Look(inner, ahead, neg),
                    None => Node::Group(inner, cap),
                }
            }
            '[' => {
                let mut neg = false;
                if self.peek() == Some('^') {
                    neg = true;
                    self.i += 1;
                }
                let mut items = Vec::new();
                let mut first = true;
                while let Some(ch) = self.peek() {
                    if ch == ']' && !first {
                        break;
                    }
                    first = false;
                    self.i += 1;
                    let lo = if ch == '\\' {
                        let e = self.peek().unwrap_or('\\');
                        self.i += 1;
                        if let Some(ci) = Self::escape_class(e) {
                            items.push(ci);
                            continue;
                        }
                        if e == 'b' {
                            '\u{8}'
                        } else {
                            self.escape_char(e)
                        }
                    } else {
                        ch
                    };
                    if self.peek() == Some('-') && self.c.get(self.i + 1).map(|&x| x != ']').unwrap_or(false) {
                        self.i += 1;
                        let mut hi = self.peek().unwrap_or(lo);
                        self.i += 1;
                        if hi == '\\' {
                            let e = self.peek().unwrap_or('\\');
                            self.i += 1;
                            hi = self.escape_char(e);
                        }
                        items.push(ClassItem::Range(lo, hi));
                    } else {
                        items.push(ClassItem::Range(lo, lo));
                    }
                }
                self.i += 1; // ']'
                Node::Class(items, neg)
            }
            '\\' => {
                let e = self.peek().unwrap_or('\\');
                self.i += 1;
                if let Some(ci) = Self::escape_class(e) {
                    return Ok(Node::Class(vec![ci], false));
                }
                match e {
                    'b' => Node::WordB(true),
                    'B' => Node::WordB(false),
                    '1'..='9' => {
                        let mut n = e.to_digit(10).unwrap() as usize;
                        while let Some(d) = self.peek().and_then(|d| d.to_digit(10)) {
                            n = n * 10 + d as usize;
                            self.i += 1;
                        }
                        Node::Backref(n)
                    }
                    'k' if self.peek() == Some('<') => {
                        self.i += 1;
                        let mut name = String::new();
                        while let Some(ch) = self.peek() {
                            self.i += 1;
                            if ch == '>' {
                                break;
                            }
                            name.push(ch);
                        }
                        let idx = self.names.iter().find(|(n, _)| *n == name).map(|x| x.1).unwrap_or(0);
                        Node::Backref(idx)
                    }
                    other => Node::Char(self.escape_char(other)),
                }
            }
            other => Node::Char(other),
        })
    }
}

impl JsRegex {
    pub fn new(src: &str, flags: &str) -> Result<JsRegex, String> {
        let chars: Vec<char> = src.chars().collect();
        let mut p = RxParser { c: &chars, i: 0, ncap: 0, names: Vec::new() };
        let alts = p.alts()?;
        if p.i < chars.len() {
            return Err(String::from("regex: ')' inesperado"));
        }
        Ok(JsRegex {
            alts,
            ncap: p.ncap,
            names: p.names,
            icase: flags.contains('i'),
            multiline: flags.contains('m'),
            dotall: flags.contains('s'),
        })
    }

    fn ceq(&self, a: char, b: char) -> bool {
        a == b || (self.icase && lower(a) == lower(b))
    }

    fn class_match(&self, items: &[ClassItem], neg: bool, c: char) -> bool {
        let mut hit = false;
        for it in items {
            let m = match *it {
                ClassItem::Range(lo, hi) => {
                    (lo <= c && c <= hi) || (self.icase && { let l = lower(c); let u = upper(c); (lo <= l && l <= hi) || (lo <= u && u <= hi) })
                }
                ClassItem::Digit(n) => c.is_ascii_digit() != n,
                ClassItem::Word(n) => is_word(c) != n,
                ClassItem::Space(n) => c.is_whitespace() != n,
            };
            if m {
                hit = true;
                break;
            }
        }
        hit != neg
    }

    fn single(&self, n: &Node, t: &[char], pos: usize) -> Option<bool> {
        // Some(matches) for single-character nodes, None otherwise
        let c = t.get(pos).copied();
        Some(match n {
            Node::Char(x) => c.map(|c| self.ceq(c, *x)).unwrap_or(false),
            Node::Any => c.map(|c| self.dotall || (c != '\n' && c != '\r')).unwrap_or(false),
            Node::Class(items, neg) => c.map(|c| self.class_match(items, *neg, c)).unwrap_or(false),
            _ => return None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn mseq(&self, seq: &[Node], i: usize, t: &[char], pos: usize, caps: &mut Caps, steps: &mut usize, k: &mut dyn FnMut(usize, &mut Caps) -> bool) -> bool {
        *steps += 1;
        if *steps > 400_000 {
            return false;
        }
        if i == seq.len() {
            return k(pos, caps);
        }
        let node = &seq[i];
        if let Some(m) = self.single(node, t, pos) {
            return m && self.mseq(seq, i + 1, t, pos + 1, caps, steps, k);
        }
        match node {
            Node::Start => {
                (pos == 0 || (self.multiline && t[pos - 1] == '\n')) && self.mseq(seq, i + 1, t, pos, caps, steps, k)
            }
            Node::End => {
                (pos == t.len() || (self.multiline && t[pos] == '\n')) && self.mseq(seq, i + 1, t, pos, caps, steps, k)
            }
            Node::WordB(want) => {
                let a = pos > 0 && is_word(t[pos - 1]);
                let b = pos < t.len() && is_word(t[pos]);
                ((a != b) == *want) && self.mseq(seq, i + 1, t, pos, caps, steps, k)
            }
            Node::Backref(n) => {
                let Some(Some((s, e))) = caps.get(*n).copied() else {
                    return self.mseq(seq, i + 1, t, pos, caps, steps, k);
                };
                let len = e - s;
                if pos + len > t.len() {
                    return false;
                }
                for j in 0..len {
                    if !self.ceq(t[pos + j], t[s + j]) {
                        return false;
                    }
                }
                self.mseq(seq, i + 1, t, pos + len, caps, steps, k)
            }
            Node::Look(alts, ahead, neg) => {
                let mut tmp = caps.clone();
                let ok = if *ahead {
                    alts.iter().any(|alt| self.mseq(alt, 0, t, pos, &mut tmp, steps, &mut |_, _| true))
                } else {
                    (0..=pos).rev().any(|st| alts.iter().any(|alt| self.mseq(alt, 0, t, st, &mut tmp, steps, &mut |p, _| p == pos)))
                };
                if ok != *neg {
                    if ok && !*neg {
                        *caps = tmp;
                    }
                    self.mseq(seq, i + 1, t, pos, caps, steps, k)
                } else {
                    false
                }
            }
            Node::Group(alts, cap) => {
                for alt in alts {
                    let saved = cap.map(|c| caps[c]);
                    let hit = self.mseq(alt, 0, t, pos, caps, steps, &mut |p, caps: &mut Caps| {
                        let prev = cap.map(|c| caps[c]);
                        if let Some(c) = cap {
                            caps[*c] = Some((pos, p));
                        }
                        if self.mseq(seq, i + 1, t, p, caps, steps_dummy(), k) {
                            true
                        } else {
                            if let (Some(c), Some(pv)) = (cap, prev) {
                                caps[*c] = pv;
                            }
                            false
                        }
                    });
                    if hit {
                        return true;
                    }
                    if let (Some(c), Some(sv)) = (cap, saved) {
                        caps[*c] = sv;
                    }
                }
                false
            }
            Node::Repeat(inner, min, max, greedy) => {
                if let Some(_) = self.single(inner, t, pos).or(Some(false)).filter(|_| matches!(**inner, Node::Char(_) | Node::Any | Node::Class(..))) {
                    // fast path: count matching characters iteratively
                    let mut n = 0;
                    while n < *max && self.single(inner, t, pos + n) == Some(true) {
                        n += 1;
                    }
                    if n < *min {
                        return false;
                    }
                    if *greedy {
                        let mut c = n;
                        loop {
                            if self.mseq(seq, i + 1, t, pos + c, caps, steps, k) {
                                return true;
                            }
                            if c == *min {
                                return false;
                            }
                            c -= 1;
                        }
                    } else {
                        for c in *min..=n {
                            if self.mseq(seq, i + 1, t, pos + c, caps, steps, k) {
                                return true;
                            }
                        }
                        return false;
                    }
                }
                self.mrep(seq, i, inner, *min, *max, *greedy, 0, t, pos, caps, steps, k)
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mrep(&self, seq: &[Node], i: usize, inner: &Node, min: usize, max: usize, greedy: bool, count: usize, t: &[char], pos: usize, caps: &mut Caps, steps: &mut usize, k: &mut dyn FnMut(usize, &mut Caps) -> bool) -> bool {
        if count > 2000 {
            return false;
        }
        let one = core::slice::from_ref(inner);
        let mut try_more = |caps: &mut Caps, k: &mut dyn FnMut(usize, &mut Caps) -> bool, steps: &mut usize| -> bool {
            count < max
                && self.mseq(one, 0, t, pos, caps, steps, &mut |p, caps: &mut Caps| {
                    if p == pos && count >= min {
                        return false;
                    }
                    self.mrep(seq, i, inner, min, max, greedy, count + 1, t, p, caps, steps_dummy(), k)
                })
        };
        if greedy {
            if try_more(caps, k, steps) {
                return true;
            }
            count >= min && self.mseq(seq, i + 1, t, pos, caps, steps, k)
        } else {
            if count >= min && self.mseq(seq, i + 1, t, pos, caps, steps, k) {
                return true;
            }
            try_more(caps, k, steps)
        }
    }

    /// Tries to match at `start` (sticky) or scanning forward from `start`.
    pub fn exec(&self, t: &[char], start: usize, sticky: bool) -> Option<Caps> {
        let last = if sticky { start } else { t.len() };
        let mut st = start;
        while st <= last && st <= t.len() {
            let mut caps: Caps = vec![None; self.ncap + 1];
            let mut end = None;
            let mut steps = 0usize;
            reset_steps();
            for alt in &self.alts {
                let hit = self.mseq(alt, 0, t, st, &mut caps, &mut steps, &mut |p, _| {
                    end = Some(p);
                    true
                });
                if hit {
                    break;
                }
                caps = vec![None; self.ncap + 1];
            }
            if let Some(e) = end {
                caps[0] = Some((st, e));
                return Some(caps);
            }
            st += 1;
        }
        None
    }
}

/// Step counter for nested continuations (each top-level exec bounds the work).
fn steps_dummy() -> &'static mut usize {
    static mut DUMMY: usize = 0;
    // SAFETY: single-threaded UI; the value is only used as a loose recursion guard.
    unsafe { &mut *core::ptr::addr_of_mut!(DUMMY) }
}

fn reset_steps() {
    *steps_dummy() = 0;
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn upper(c: char) -> char {
    c.to_uppercase().next().unwrap_or(c)
}
