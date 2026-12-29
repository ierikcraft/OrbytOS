//! JavaKit — `#![no_std]` JavaScript runtime for Craft / OrbytScript and Orbit Browser.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use orbyt_kernel::timer;
use crate::javakit_rt::{date_fields, date_iso, date_locale, date_to_string, make_time, parse_date, to_exponential, to_fixed, to_locale, to_precision, to_radix, JsRegex};

const MAX_STEPS: usize = 3_000_000;
/// Real sites (React, bundlers…) recurse deeply; the kernel stack guard is the real limit.
const MAX_CALL_DEPTH: usize = 1000;

// ───────────────────────────── dedicated JS stack ─────────────────────────────
// The kernel stack is only 256 KB and every JS call level costs ~10–15 KB of Rust
// frames, so scripts run on their own large heap-allocated stack.

const JS_STACK_SIZE: usize = 4 << 20;

#[cfg(target_os = "uefi")]
static mut JS_STACK: Option<Vec<u8>> = None;
#[cfg(target_os = "uefi")]
static mut ON_JS_STACK: bool = false;

#[cfg(target_os = "uefi")]
unsafe fn switch_stack(top: usize, f: &mut &mut dyn FnMut()) {
    extern "sysv64" fn tramp(f: *mut &mut dyn FnMut()) {
        // SAFETY: `f` points at a live closure owned by `on_js_stack` for the whole call.
        unsafe { (*f)() }
    }
    // SAFETY: `top` is the 16-byte aligned end of a live heap buffer; the original
    // stack pointer is kept in callee-saved r12 and restored after the call.
    core::arch::asm!(
        "mov r12, rsp",
        "mov rsp, {top}",
        "call {tramp}",
        "mov rsp, r12",
        top = in(reg) top,
        tramp = sym tramp,
        in("rdi") f as *mut &mut dyn FnMut(),
        out("r12") _,
        clobber_abi("sysv64"),
    );
}

/// Runs `f` on the dedicated JS stack (directly when already on it).
/// Shared with QuickJS (`crate::qjs`).
pub(crate) fn on_js_stack<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "uefi")]
    // SAFETY: single-threaded UI; the stack buffer is allocated once and never freed.
    unsafe {
        if !*core::ptr::addr_of!(ON_JS_STACK) {
            let st = &mut *core::ptr::addr_of_mut!(JS_STACK);
            if st.is_none() {
                *st = Some(vec![0u8; JS_STACK_SIZE]);
                // Unmapped guard page at the bottom: an overflow faults instead of corrupting the heap.
                if let Some(v) = st.as_ref() {
                    let g = (v.as_ptr() as u64 + 4095) & !4095;
                    orbyt_kernel::paging::guard_page(g, "desbordamiento de la pila de JavaScript");
                }
            }
            let base = st.as_mut().map(|v| v.as_mut_ptr() as usize).unwrap_or(0);
            let top = (base + JS_STACK_SIZE) & !0xF;
            let mut f = Some(f);
            let mut out: Option<R> = None;
            let mut call = || {
                if let Some(g) = f.take() {
                    out = Some(g());
                }
            };
            let mut dynf: &mut dyn FnMut() = &mut call;
            *core::ptr::addr_of_mut!(ON_JS_STACK) = true;
            orbyt_kernel::stackguard::set_alt_stack(base as u64, top as u64);
            switch_stack(top, &mut dynf);
            orbyt_kernel::stackguard::set_alt_stack(0, 0);
            *core::ptr::addr_of_mut!(ON_JS_STACK) = false;
            if let Some(r) = out {
                return r;
            }
            unreachable!("JS stack call did not run");
        }
    }
    f()
}

// ───────────────────────────── Pure no_std Math ─────────────────────────────

#[inline]
pub fn js_abs(x: f64) -> f64 {
    if x < 0.0 {
        -x
    } else if x == 0.0 {
        0.0
    } else {
        x
    }
}

#[inline]
pub fn js_trunc(x: f64) -> f64 {
    if !x.is_finite() || js_abs(x) >= 4_503_599_627_370_496.0 {
        x
    } else {
        (x as i64) as f64
    }
}

#[inline]
pub fn js_floor(x: f64) -> f64 {
    let t = js_trunc(x);
    if !x.is_finite() {
        x
    } else if x < 0.0 && x != t {
        t - 1.0
    } else {
        t
    }
}

#[inline]
pub fn js_ceil(x: f64) -> f64 {
    let t = js_trunc(x);
    if !x.is_finite() {
        x
    } else if x > 0.0 && x != t {
        t + 1.0
    } else {
        t
    }
}

#[inline]
pub fn js_round(x: f64) -> f64 {
    if !x.is_finite() {
        x
    } else {
        js_floor(x + 0.5)
    }
}

pub fn js_sqrt(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    let mut g = if x > 1.0 { x * 0.5 } else { 1.0 };
    for _ in 0..48 {
        let next = 0.5 * (g + x / g);
        if js_abs(next - g) <= 1e-15 * next.max(1.0) {
            return next;
        }
        g = next;
    }
    g
}

fn js_exp(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x > 709.0 {
        return f64::INFINITY;
    }
    if x < -709.0 {
        return 0.0;
    }
    // Range reduction: exp(x) = exp(r) * 2^k via k = floor(x / ln(2))
    let ln2 = core::f64::consts::LN_2;
    let k = js_round(x / ln2) as i32;
    let r = x - (k as f64) * ln2;
    let mut term = 1.0;
    let mut sum = 1.0;
    for i in 1..28 {
        term *= r / (i as f64);
        sum += term;
        if js_abs(term) < 1e-16 {
            break;
        }
    }
    if k >= 0 {
        for _ in 0..k {
            sum *= 2.0;
        }
    } else {
        for _ in 0..(-k) {
            sum *= 0.5;
        }
    }
    sum
}

fn js_ln(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    let mut v = x;
    let mut k = 0i32;
    while v >= core::f64::consts::SQRT_2 {
        v *= 0.5;
        k += 1;
    }
    while v < core::f64::consts::FRAC_1_SQRT_2 {
        v *= 2.0;
        k -= 1;
    }
    let y = (v - 1.0) / (v + 1.0);
    let y2 = y * y;
    let mut term = y;
    let mut sum = 0.0;
    for n in 0..24 {
        sum += term / ((2 * n + 1) as f64);
        term *= y2;
        if js_abs(term) < 1e-16 {
            break;
        }
    }
    2.0 * sum + (k as f64) * core::f64::consts::LN_2
}

pub fn js_pow(base: f64, exp: f64) -> f64 {
    if exp == 0.0 {
        return 1.0;
    }
    if base.is_nan() || exp.is_nan() {
        return f64::NAN;
    }
    if exp == 0.5 {
        return js_sqrt(base);
    }
    if exp == -0.5 {
        return 1.0 / js_sqrt(base);
    }
    let trunc_e = js_trunc(exp);
    if exp == trunc_e && js_abs(exp) <= 1_000_000.0 {
        let mut n = exp as i64;
        let neg = n < 0;
        if neg {
            n = -n;
        }
        let mut res = 1.0;
        let mut b = base;
        while n > 0 {
            if n & 1 == 1 {
                res *= b;
            }
            b *= b;
            n >>= 1;
        }
        return if neg { 1.0 / res } else { res };
    }
    if base == 0.0 {
        return if exp > 0.0 { 0.0 } else { f64::INFINITY };
    }
    if base < 0.0 {
        return f64::NAN;
    }
    js_exp(exp * js_ln(base))
}

pub fn js_exp_pub(x: f64) -> f64 {
    js_exp(x)
}

pub fn js_ln_pub(x: f64) -> f64 {
    js_ln(x)
}

pub fn js_log10(x: f64) -> f64 {
    let v = js_ln(x) / core::f64::consts::LN_10;
    let r = js_round(v);
    if js_abs(v - r) < 1e-12 {
        r
    } else {
        v
    }
}

/// Number → string like JavaScript (shortest round-trip digits).
pub fn format_num(n: f64) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    if n.is_infinite() {
        return String::from(if n > 0.0 { "Infinity" } else { "-Infinity" });
    }
    if n == 0.0 {
        return String::from("0");
    }
    let a = js_abs(n);
    if a >= 1e21 || a < 1e-6 {
        let s = format!("{:e}", n);
        // Rust: 1.5e21 / 1.5e-7  →  JS: 1.5e+21 / 1.5e-7
        return match s.find('e') {
            Some(p) if !s[p + 1..].starts_with('-') => format!("{}e+{}", &s[..p], &s[p + 1..]),
            _ => s,
        };
    }
    format!("{}", n)
}

fn parse_js_float(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return match u64::from_str_radix(hex, 16) {
            Ok(v) => v as f64,
            Err(_) => f64::NAN,
        };
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_js_int(s: &str, radix: Option<i64>) -> f64 {
    let mut t = s.trim_start();
    let mut neg = false;
    if let Some(rest) = t.strip_prefix('-') {
        neg = true;
        t = rest;
    } else if let Some(rest) = t.strip_prefix('+') {
        t = rest;
    }
    let base: u32 = match radix {
        Some(0) | None => {
            if let Some(rest) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                t = rest;
                16
            } else {
                10
            }
        }
        Some(r) if (2..=36).contains(&r) => {
            if r == 16 {
                t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
            }
            r as u32
        }
        Some(_) => return f64::NAN,
    };
    let mut acc: f64 = 0.0;
    let mut any = false;
    for ch in t.chars() {
        if let Some(d) = ch.to_digit(base) {
            acc = acc * (base as f64) + (d as f64);
            any = true;
        } else {
            break;
        }
    }
    if !any {
        f64::NAN
    } else if neg {
        -acc
    } else {
        acc
    }
}

// ───────────────────────────── DOM Host Trait ─────────────────────────────

pub trait JsDomHost {
    fn url(&self) -> String;
    fn get_title(&self) -> String;
    fn set_title(&mut self, t: String);
    fn has_element(&self, id: &str) -> bool;
    fn get_element_text(&self, id: &str) -> Option<String>;
    fn set_element_text(&mut self, id: &str, text: String);
    fn get_element_tag(&self, id: &str) -> Option<String>;
    fn write_html(&mut self, html: String);
    fn get_input_value(&self, _id: &str) -> Option<String> { None }
    fn set_input_value(&mut self, _id: &str, _val: String) {}
    fn get_style_prop(&self, _id: &str, _prop: &str) -> Option<String> { None }
    fn set_style_prop(&mut self, _id: &str, _prop: &str, _val: String) {}
    fn query_selector(&mut self, _sel: &str) -> Option<String> { None }
    fn query_selector_all(&mut self, _sel: &str) -> Vec<String> { Vec::new() }
    fn has_class(&self, _id: &str, _cls: &str) -> bool { false }
    fn add_class(&mut self, _id: &str, _cls: &str) {}
    fn remove_class(&mut self, _id: &str, _cls: &str) {}
    fn append_child_html(&mut self, _parent_id: &str, _tag: &str, _text: String) -> Option<String> { None }
    fn remove_element(&mut self, _id: &str) {}
    fn request_navigate(&mut self, _url: String) {}
    fn video_control(&mut self, _id: &str, _cmd: &str) {}
    // ── extended DOM API (defaults keep simple hosts working) ──
    fn set_text(&mut self, id: &str, text: String) {
        self.set_element_text(id, text)
    }
    fn get_attr(&self, _id: &str, _name: &str) -> Option<String> { None }
    fn set_attr(&mut self, _id: &str, _name: &str, _val: String) {}
    fn remove_attr(&mut self, _id: &str, _name: &str) {}
    fn attr_names(&self, _id: &str) -> Vec<String> { Vec::new() }
    fn parent_of(&self, _id: &str) -> Option<String> { None }
    fn children_of(&self, _id: &str, _with_text: bool) -> Vec<String> { Vec::new() }
    fn sibling_of(&self, _id: &str, _next: bool, _elems_only: bool) -> Option<String> { None }
    fn same_node(&self, a: &str, b: &str) -> bool { a == b }
    /// Stable id for a node reference (so listeners survive id changes).
    fn canon_id(&self, _id: &str) -> Option<String> { None }
    fn node_type(&self, _id: &str) -> u8 { 1 }
    fn create_element(&mut self, _tag: &str) -> Option<String> { None }
    fn create_text(&mut self, _text: &str) -> Option<String> { None }
    fn insert_node(&mut self, _parent: &str, _child: &str, _before: Option<&str>) -> bool { false }
    fn detach_node(&mut self, id: &str) { self.remove_element(id) }
    fn inner_html(&self, id: &str) -> Option<String> { self.get_element_text(id) }
    fn set_inner_html(&mut self, id: &str, html: String) { self.set_element_text(id, html) }
    fn outer_html(&self, _id: &str) -> Option<String> { None }
    fn insert_adjacent_html(&mut self, _id: &str, _pos: &str, _html: String) {}
    fn query_in(&mut self, _root: &str, sel: &str, first: bool) -> Vec<String> {
        if first { self.query_selector(sel).into_iter().collect() } else { self.query_selector_all(sel) }
    }
    fn matches_sel(&mut self, _id: &str, _sel: &str) -> bool { false }
    fn clone_node(&mut self, _id: &str, _deep: bool) -> Option<String> { None }
    fn rect_of(&mut self, _id: &str) -> Option<(f64, f64, f64, f64)> { None }
    fn viewport(&self) -> (f64, f64) { (1024.0, 700.0) }
    fn scroll_pos(&self) -> f64 { 0.0 }
    fn scroll_to(&mut self, _y: f64) {}
    fn fetch(&mut self, _url: &str, _method: &str, _body: Option<String>) -> Option<(u16, String)> { None }
    fn focus(&mut self, _id: Option<&str>) {}
    fn focused(&self) -> Option<String> { None }
    fn checked(&self, _id: &str) -> bool { false }
    fn set_checked(&mut self, _id: &str, _on: bool) {}
    fn computed_style(&mut self, _id: &str, _prop: &str) -> Option<String> { None }
    fn cookie(&self) -> String { String::new() }
    fn set_cookie(&mut self, _c: String) {}
    fn submit_form(&mut self, _id: &str) {}
    /// Full request: custom headers, real response headers, final URL after redirects.
    fn fetch_ex(&mut self, url: &str, method: &str, _headers: &[(String, String)], body: Option<String>) -> Option<FetchResult> {
        self.fetch(url, method, body).map(|(status, body)| FetchResult { status, url: String::from(url), headers: Vec::new(), body, redirected: false })
    }
    /// The name/value pairs a form would submit (for `new FormData(form)`).
    fn form_entries_of(&self, _id: &str) -> Vec<(String, String)> { Vec::new() }
}

/// Result of a network request made by a script.
#[derive(Clone, Debug, Default)]
pub struct FetchResult {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub redirected: bool,
}

/// Public base64 decoder (used for `data:` URLs).
pub fn base64_decode(s: &str) -> Vec<u8> {
    b64_decode(s)
}

struct DomSlot<'a>(Option<&'a mut dyn JsDomHost>);

impl<'a> DomSlot<'a> {
    fn borrow(&mut self) -> Option<&mut dyn JsDomHost> {
        match self.0 {
            Some(ref mut h) => Some(&mut **h),
            None => None,
        }
    }
}

// ───────────────────────────── JS Values ─────────────────────────────

type ScopeFrame = Rc<RefCell<BTreeMap<String, JsVal>>>;

#[derive(Clone)]
pub struct JsFunc {
    name: Option<String>,
    params: Vec<String>,
    body: Rc<Vec<Stmt>>,
    captured: Vec<ScopeFrame>,
    is_arrow: bool,
    is_async: bool,
    /// Own properties (prototype, static members, internal markers).
    props: Rc<RefCell<BTreeMap<String, JsVal>>>,
}

impl core::fmt::Debug for JsFunc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "JsFunc({:?})", self.name)
    }
}

/// A built-in function value (`Math.max`, a promise resolver, a bound method...).
#[derive(Clone)]
pub struct NativeFn {
    name: String,
    data: JsVal,
}

impl core::fmt::Debug for NativeFn {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "NativeFn({})", self.name)
    }
}

type ObjMap = Rc<RefCell<BTreeMap<String, JsVal>>>;

fn new_obj(m: BTreeMap<String, JsVal>) -> JsVal {
    JsVal::Object(Rc::new(RefCell::new(m)))
}

fn new_arr(v: Vec<JsVal>) -> JsVal {
    JsVal::Array(Rc::new(RefCell::new(v)))
}

fn native(name: &str, data: JsVal) -> JsVal {
    JsVal::Native(Rc::new(NativeFn { name: String::from(name), data }))
}

/// Property lookup following the `__proto__` chain.
fn proto_get(map: &ObjMap, key: &str) -> Option<JsVal> {
    let mut cur = map.clone();
    for _ in 0..64 {
        let next = {
            let m = cur.borrow();
            if let Some(v) = m.get(key) {
                return Some(v.clone());
            }
            match m.get("__proto__") {
                Some(JsVal::Object(p)) => p.clone(),
                _ => return None,
            }
        };
        cur = next;
    }
    None
}

fn obj_kind(map: &ObjMap) -> String {
    match map.borrow().get("__kind") {
        Some(JsVal::Str(k)) => k.clone(),
        _ => String::new(),
    }
}

/// Keys visible to scripts (internal `__x` keys hidden).
fn visible_keys(m: &BTreeMap<String, JsVal>) -> Vec<String> {
    let mut nums: Vec<(u64, String)> = Vec::new();
    let mut rest: Vec<(usize, String)> = Vec::new();
    let order = m.get("__order").and_then(|o| if let JsVal::Array(a) = o { Some(a.borrow().clone()) } else { None });
    for k in m.keys() {
        if k.starts_with("__") {
            continue;
        }
        if let Ok(n) = k.parse::<u64>() {
            if format!("{}", n) == *k {
                nums.push((n, k.clone()));
                continue;
            }
        }
        let pos = order
            .as_ref()
            .and_then(|o| o.iter().position(|x| matches!(x, JsVal::Str(s) if s == k)))
            .unwrap_or(usize::MAX);
        rest.push((pos, k.clone()));
    }
    nums.sort();
    rest.sort_by(|a, b| a.0.cmp(&b.0));
    nums.into_iter().map(|x| x.1).chain(rest.into_iter().map(|x| x.1)).collect()
}

/// Records insertion order of a new key (objects are BTreeMaps internally).
fn obj_insert(m: &mut BTreeMap<String, JsVal>, k: String, v: JsVal) {
    if !m.contains_key(&k) && !k.starts_with("__") {
        let need = !matches!(m.get("__order"), Some(JsVal::Array(_)));
        if need {
            m.insert(String::from("__order"), new_arr(Vec::new()));
        }
        if let Some(JsVal::Array(a)) = m.get("__order") {
            if a.borrow().len() < 4096 {
                a.borrow_mut().push(JsVal::Str(k.clone()));
            }
        }
    }
    m.insert(k, v);
}

#[derive(Clone, Debug)]
pub enum JsVal {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Array(Rc<RefCell<Vec<JsVal>>>),
    Object(Rc<RefCell<BTreeMap<String, JsVal>>>),
    Func(JsFunc),
    Native(Rc<NativeFn>),
    DomElem(String),
    DomStyle(String),
    DomClassList(String),
}

impl JsVal {
    pub fn is_truthy(&self) -> bool {
        match self {
            JsVal::Undefined | JsVal::Null => false,
            JsVal::Bool(b) => *b,
            JsVal::Num(n) => *n != 0.0 && !n.is_nan(),
            JsVal::Str(s) => !s.is_empty(),
            JsVal::Array(_)
            | JsVal::Object(_)
            | JsVal::Func(_)
            | JsVal::Native(_)
            | JsVal::DomElem(_)
            | JsVal::DomStyle(_)
            | JsVal::DomClassList(_) => true,
        }
    }

    pub fn to_num(&self) -> f64 {
        match self {
            JsVal::Undefined => f64::NAN,
            JsVal::Null => 0.0,
            JsVal::Bool(b) => if *b { 1.0 } else { 0.0 },
            JsVal::Num(n) => *n,
            JsVal::Str(s) => parse_js_float(s),
            JsVal::Array(a) => {
                let v = a.borrow();
                if v.is_empty() {
                    0.0
                } else if v.len() == 1 {
                    v[0].to_num()
                } else {
                    f64::NAN
                }
            }
            JsVal::Object(o) => {
                let m = o.borrow();
                match m.get("__kind") {
                    Some(JsVal::Str(k)) if k == "Date" => m.get("__t").map(|t| t.to_num()).unwrap_or(f64::NAN),
                    _ => f64::NAN,
                }
            }
            JsVal::Func(_) | JsVal::Native(_) | JsVal::DomElem(_) | JsVal::DomStyle(_) | JsVal::DomClassList(_) => f64::NAN,
        }
    }

    pub fn to_js_string(&self) -> String {
        match self {
            JsVal::Undefined => String::from("undefined"),
            JsVal::Null => String::from("null"),
            JsVal::Bool(b) => String::from(if *b { "true" } else { "false" }),
            JsVal::Num(n) => format_num(*n),
            JsVal::Str(s) => s.clone(),
            JsVal::Array(a) => {
                let parts: Vec<String> = a
                    .borrow()
                    .iter()
                    .map(|x| match x {
                        JsVal::Undefined | JsVal::Null => String::new(),
                        other => other.to_js_string(),
                    })
                    .collect();
                parts.join(",")
            }
            JsVal::Object(o) => {
                let m = o.borrow();
                let kind = match m.get("__kind") {
                    Some(JsVal::Str(k)) => k.clone(),
                    _ => String::new(),
                };
                match kind.as_str() {
                    "Date" => date_to_string(m.get("__t").map(|t| t.to_num()).unwrap_or(f64::NAN)),
                    "RegExp" => format!(
                        "/{}/{}",
                        m.get("source").map(|v| v.to_js_string()).unwrap_or_default(),
                        m.get("flags").map(|v| v.to_js_string()).unwrap_or_default()
                    ),
                    "Error" => {
                        let n = m.get("name").map(|v| v.to_js_string()).unwrap_or_else(|| String::from("Error"));
                        let msg = m.get("message").map(|v| v.to_js_string()).unwrap_or_default();
                        if msg.is_empty() { n } else { format!("{}: {}", n, msg) }
                    }
                    "URL" | "URLSearchParams" => m.get("href").map(|v| v.to_js_string()).unwrap_or_default(),
                    "Map" => String::from("[object Map]"),
                    "Set" => String::from("[object Set]"),
                    "Promise" => String::from("[object Promise]"),
                    _ => {
                        if let Some(JsVal::Str(n)) = m.get("message").filter(|_| m.contains_key("name") && m.contains_key("stack")) {
                            format!("{}: {}", m.get("name").map(|v| v.to_js_string()).unwrap_or_default(), n)
                        } else {
                            String::from("[object Object]")
                        }
                    }
                }
            }
            JsVal::DomStyle(_) => String::from("[object CSSStyleDeclaration]"),
            JsVal::DomClassList(_) => String::from("[object DOMTokenList]"),
            JsVal::Native(n) => format!("function {}() {{ [native code] }}", n.name.rsplit(['.', ':']).next().unwrap_or("")),
            JsVal::DomElem(id) => format!("[HTMLElement #{}]", id),
            JsVal::Func(f) => match &f.name {
                Some(n) => format!("function {}() {{ ... }}", n),
                None => String::from("function() { ... }"),
            },
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            JsVal::Undefined => "undefined",
            JsVal::Null => "object",
            JsVal::Bool(_) => "boolean",
            JsVal::Num(_) => "number",
            JsVal::Str(_) => "string",
            JsVal::Array(_)
            | JsVal::Object(_)
            | JsVal::DomElem(_)
            | JsVal::DomStyle(_)
            | JsVal::DomClassList(_) => "object",
            JsVal::Func(_) | JsVal::Native(_) => "function",
        }
    }

    fn strict_eq(&self, other: &JsVal) -> bool {
        match (self, other) {
            (JsVal::Undefined, JsVal::Undefined) | (JsVal::Null, JsVal::Null) => true,
            (JsVal::Bool(a), JsVal::Bool(b)) => a == b,
            (JsVal::Num(a), JsVal::Num(b)) => a == b,
            (JsVal::Str(a), JsVal::Str(b)) => a == b,
            (JsVal::Array(a), JsVal::Array(b)) => Rc::ptr_eq(a, b),
            (JsVal::Object(a), JsVal::Object(b)) => Rc::ptr_eq(a, b),
            (JsVal::DomElem(a), JsVal::DomElem(b)) => a == b,
            (JsVal::DomStyle(a), JsVal::DomStyle(b)) => a == b,
            (JsVal::DomClassList(a), JsVal::DomClassList(b)) => a == b,
            (JsVal::Func(a), JsVal::Func(b)) => Rc::ptr_eq(&a.props, &b.props),
            (JsVal::Native(a), JsVal::Native(b)) => Rc::ptr_eq(a, b) || (a.name == b.name && a.data.strict_eq(&b.data) && !a.name.starts_with("bound")),
            _ => false,
        }
    }

    fn loose_eq(&self, other: &JsVal) -> bool {
        match (self, other) {
            (JsVal::Undefined, JsVal::Null) | (JsVal::Null, JsVal::Undefined) => true,
            (JsVal::Num(_), JsVal::Str(_)) | (JsVal::Str(_), JsVal::Num(_)) => {
                self.to_num() == other.to_num()
            }
            (JsVal::Bool(_), _) | (_, JsVal::Bool(_)) => self.to_num() == other.to_num(),
            (JsVal::Object(_) | JsVal::Array(_), JsVal::Str(_) | JsVal::Num(_)) => {
                if matches!(other, JsVal::Num(_)) { self.to_num() == other.to_num() } else { self.to_js_string() == other.to_js_string() }
            }
            (JsVal::Str(_) | JsVal::Num(_), JsVal::Object(_) | JsVal::Array(_)) => other.loose_eq(self),
            _ => self.strict_eq(other),
        }
    }
}

fn json_stringify(val: &JsVal, depth: usize) -> String {
    if depth > 12 {
        return String::from("null");
    }
    match val {
        JsVal::Undefined | JsVal::Func(_) | JsVal::Native(_) => String::from("null"),
        JsVal::Null => String::from("null"),
        JsVal::Bool(b) => String::from(if *b { "true" } else { "false" }),
        JsVal::Num(n) => {
            if n.is_finite() {
                format_num(*n)
            } else {
                String::from("null")
            }
        }
        JsVal::Str(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        JsVal::Array(a) => {
            let items: Vec<String> = a.borrow().iter().map(|v| json_stringify(v, depth + 1)).collect();
            format!("[{}]", items.join(","))
        }
        JsVal::Object(o) => {
            let kind = obj_kind(o);
            if kind == "Date" {
                return json_stringify(&JsVal::Str(date_iso(val.to_num())), depth);
            }
            if kind == "Map" || kind == "Set" || kind == "RegExp" {
                return String::from("{}");
            }
            let m = o.borrow();
            if let Some(JsVal::Func(_)) = m.get("toJSON") {
                // custom toJSON functions are not invoked here
            }
            let items: Vec<String> = visible_keys(&m)
                .into_iter()
                .filter_map(|k| {
                    let v = m.get(&k)?;
                    if matches!(v, JsVal::Undefined | JsVal::Func(_) | JsVal::Native(_)) {
                        return None;
                    }
                    Some(format!("{}:{}", json_stringify(&JsVal::Str(k.clone()), depth + 1), json_stringify(v, depth + 1)))
                })
                .collect();
            format!("{{{}}}", items.join(","))
        }
        JsVal::DomElem(id) => format!("{{\"id\":{}}}", json_stringify(&JsVal::Str(id.clone()), depth + 1)),
        JsVal::DomStyle(_) | JsVal::DomClassList(_) => String::from("{}"),
    }
}

fn json_parse(raw: &str) -> Result<JsVal, String> {
    fn skip_ws(s: &[u8], i: &mut usize) {
        while *i < s.len() && s[*i].is_ascii_whitespace() {
            *i += 1;
        }
    }
    fn parse_str(src: &str, s: &[u8], i: &mut usize) -> Result<String, String> {
        if *i >= s.len() || s[*i] != b'"' {
            return Err(String::from("JSON.parse: cadena esperada"));
        }
        *i += 1;
        let mut out = String::new();
        while *i < s.len() && s[*i] != b'"' {
            if s[*i] == b'\\' {
                *i += 1;
                if *i >= s.len() {
                    return Err(String::from("JSON.parse: escape incompleto"));
                }
                match s[*i] {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    c => out.push(c as char),
                }
                *i += 1;
            } else {
                let ch = src[*i..].chars().next().unwrap_or(' ');
                out.push(ch);
                *i += ch.len_utf8();
            }
        }
        if *i >= s.len() {
            return Err(String::from("JSON.parse: cadena sin cerrar"));
        }
        *i += 1;
        Ok(out)
    }
    fn parse_val(src: &str, s: &[u8], i: &mut usize, depth: usize) -> Result<JsVal, String> {
        if depth > 24 {
            return Err(String::from("JSON.parse: profundidad máxima"));
        }
        skip_ws(s, i);
        if *i >= s.len() {
            return Err(String::from("JSON.parse: entrada inesperada"));
        }
        if s[*i] == b'"' {
            return Ok(JsVal::Str(parse_str(src, s, i)?));
        }
        if s[*i] == b'[' {
            *i += 1;
            let mut items = Vec::new();
            skip_ws(s, i);
            if *i < s.len() && s[*i] == b']' {
                *i += 1;
                return Ok(JsVal::Array(Rc::new(RefCell::new(items))));
            }
            loop {
                items.push(parse_val(src, s, i, depth + 1)?);
                skip_ws(s, i);
                if *i < s.len() && s[*i] == b',' {
                    *i += 1;
                } else {
                    break;
                }
            }
            if *i >= s.len() || s[*i] != b']' {
                return Err(String::from("JSON.parse: se esperaba ']'"));
            }
            *i += 1;
            return Ok(JsVal::Array(Rc::new(RefCell::new(items))));
        }
        if s[*i] == b'{' {
            *i += 1;
            let mut map = BTreeMap::new();
            skip_ws(s, i);
            if *i < s.len() && s[*i] == b'}' {
                *i += 1;
                return Ok(JsVal::Object(Rc::new(RefCell::new(map))));
            }
            loop {
                skip_ws(s, i);
                let k = parse_str(src, s, i)?;
                skip_ws(s, i);
                if *i >= s.len() || s[*i] != b':' {
                    return Err(String::from("JSON.parse: se esperaba ':'"));
                }
                *i += 1;
                let v = parse_val(src, s, i, depth + 1)?;
                obj_insert(&mut map, k, v);
                skip_ws(s, i);
                if *i < s.len() && s[*i] == b',' {
                    *i += 1;
                } else {
                    break;
                }
            }
            if *i >= s.len() || s[*i] != b'}' {
                return Err(String::from("JSON.parse: se esperaba '}'"));
            }
            *i += 1;
            return Ok(JsVal::Object(Rc::new(RefCell::new(map))));
        }
        if src[*i..].starts_with("true") {
            *i += 4;
            return Ok(JsVal::Bool(true));
        }
        if src[*i..].starts_with("false") {
            *i += 5;
            return Ok(JsVal::Bool(false));
        }
        if src[*i..].starts_with("null") {
            *i += 4;
            return Ok(JsVal::Null);
        }
        let start = *i;
        while *i < s.len() && matches!(s[*i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
            *i += 1;
        }
        let num_s = &src[start..*i];
        num_s
            .parse::<f64>()
            .map(JsVal::Num)
            .map_err(|_| String::from("JSON.parse: token inválido"))
    }
    let mut i = 0usize;
    parse_val(raw, raw.as_bytes(), &mut i, 0)
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0xF) as usize] as char);
        }
    }
    out
}

fn decode_uri_component(s: &str) -> String {
    let b = s.as_bytes();
    let mut bytes = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(val) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                bytes.push(val);
                i += 3;
                continue;
            }
        } else if b[i] == b'+' {
            bytes.push(b' ');
            i += 1;
            continue;
        }
        bytes.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

// ───────────────────────────── Lexer ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Template(Vec<(bool, String)>),
    Ident(String),
    KwLet,
    KwConst,
    KwVar,
    KwFunction,
    KwReturn,
    KwIf,
    KwElse,
    KwWhile,
    KwFor,
    KwOf,
    KwBreak,
    KwContinue,
    KwTrue,
    KwFalse,
    KwNull,
    KwUndefined,
    KwTypeof,
    KwTry,
    KwCatch,
    KwFinally,
    KwThrow,
    KwSwitch,
    KwCase,
    KwDefault,
    KwDo,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Colon,
    Dot,
    QuestionDot,
    Question,
    Arrow,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    ModAssign,
    PlusPlus,
    MinusMinus,
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    EqEq,
    EqEqEq,
    BangEq,
    BangEqEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Nullish,
    Bang,
    Ellipsis,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    UShr,
    AndAssign,
    OrAssign,
    NullishAssign,
    PowAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    Regex(String, String),
    Eof,
}

/// Whether a `/` after this token starts a regular expression literal.
fn regex_allowed(prev: Option<&Tok>) -> bool {
    match prev {
        None => true,
        Some(t) => !matches!(
            t,
            Tok::Num(_)
                | Tok::Str(_)
                | Tok::Template(_)
                | Tok::RParen
                | Tok::RBracket
                | Tok::RBrace
                | Tok::KwTrue
                | Tok::KwFalse
                | Tok::KwNull
                | Tok::KwUndefined
                | Tok::PlusPlus
                | Tok::MinusMinus
                | Tok::Regex(..)
        ) && !matches!(t, Tok::Ident(n) if !matches!(n.as_str(), "return" | "typeof" | "in" | "of" | "new" | "delete" | "void" | "instanceof" | "case" | "do" | "else" | "yield" | "await"))
    }
}

fn read_escaped_char(bytes: &[u8], i: &mut usize) -> char {
    if *i >= bytes.len() {
        return '\\';
    }
    let c = bytes[*i];
    *i += 1;
    match c {
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'\\' => '\\',
        b'\'' => '\'',
        b'"' => '"',
        b'`' => '`',
        b'$' => '$',
        b'0' => '\0',
        other => other as char,
    }
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let b = src.as_bytes();
    let n = b.len();
    let mut i = 0usize;

    while i < n {
        let ch = b[i];
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if i + 1 < n && ch == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if i + 1 < n && ch == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        // String literal
        if ch == b'"' || ch == b'\'' {
            let quote = ch;
            i += 1;
            let mut s = String::new();
            while i < n && b[i] != quote {
                if b[i] == b'\\' {
                    i += 1;
                    s.push(read_escaped_char(b, &mut i));
                } else {
                    let c = src[i..].chars().next().unwrap_or(' ');
                    s.push(c);
                    i += c.len_utf8();
                }
            }
            if i >= n {
                return Err(String::from("SyntaxError: cadena sin cerrar"));
            }
            i += 1;
            toks.push(Tok::Str(s));
            continue;
        }
        // Template literal `...${expr}...`
        if ch == b'`' {
            i += 1;
            let mut parts = Vec::new();
            let mut lit = String::new();
            while i < n && b[i] != b'`' {
                if b[i] == b'\\' {
                    i += 1;
                    lit.push(read_escaped_char(b, &mut i));
                } else if i + 1 < n && b[i] == b'$' && b[i + 1] == b'{' {
                    if !lit.is_empty() {
                        parts.push((false, core::mem::take(&mut lit)));
                    }
                    i += 2;
                    let mut depth = 1usize;
                    let mut expr_s = String::new();
                    while i < n && depth > 0 {
                        if b[i] == b'"' || b[i] == b'\'' {
                            let q = b[i];
                            expr_s.push(q as char);
                            i += 1;
                            while i < n && b[i] != q {
                                if b[i] == b'\\' && i + 1 < n {
                                    expr_s.push('\\');
                                    expr_s.push(b[i + 1] as char);
                                    i += 2;
                                } else {
                                    let c = src[i..].chars().next().unwrap_or(' ');
                                    expr_s.push(c);
                                    i += c.len_utf8();
                                }
                            }
                            if i < n {
                                expr_s.push(q as char);
                                i += 1;
                            }
                        } else if b[i] == b'{' {
                            depth += 1;
                            expr_s.push('{');
                            i += 1;
                        } else if b[i] == b'}' {
                            depth -= 1;
                            if depth > 0 {
                                expr_s.push('}');
                            }
                            i += 1;
                        } else {
                            let c = src[i..].chars().next().unwrap_or(' ');
                            expr_s.push(c);
                            i += c.len_utf8();
                        }
                    }
                    parts.push((true, expr_s));
                } else {
                    let c = src[i..].chars().next().unwrap_or(' ');
                    lit.push(c);
                    i += c.len_utf8();
                }
            }
            if i >= n {
                return Err(String::from("SyntaxError: template literal sin cerrar"));
            }
            i += 1;
            if !lit.is_empty() || parts.is_empty() {
                parts.push((false, lit));
            }
            toks.push(Tok::Template(parts));
            continue;
        }
        // Regular expression literal
        if ch == b'/' && regex_allowed(toks.last()) && !(i + 1 < n && (b[i + 1] == b'/' || b[i + 1] == b'*')) {
            let mut j = i + 1;
            let mut in_class = false;
            let mut ok = false;
            while j < n {
                match b[j] {
                    b'\\' => j += 1,
                    b'[' => in_class = true,
                    b']' => in_class = false,
                    b'/' if !in_class => {
                        ok = true;
                        break;
                    }
                    b'\n' => break,
                    _ => {}
                }
                j += 1;
            }
            if ok {
                let pat = String::from(&src[i + 1..j]);
                j += 1;
                let fs = j;
                while j < n && b[j].is_ascii_alphabetic() {
                    j += 1;
                }
                toks.push(Tok::Regex(pat, String::from(&src[fs..j])));
                i = j;
                continue;
            }
        }
        // Number literal
        if ch == b'0' && i + 2 < n && matches!(b[i + 1], b'b' | b'B' | b'o' | b'O') {
            let radix = if matches!(b[i + 1], b'b' | b'B') { 2 } else { 8 };
            let start = i + 2;
            i += 2;
            while i < n && (b[i].is_ascii_digit() || b[i] == b'_') {
                i += 1;
            }
            let raw: String = src[start..i].chars().filter(|&c| c != '_').collect();
            toks.push(Tok::Num(u64::from_str_radix(&raw, radix).unwrap_or(0) as f64));
            if i < n && b[i] == b'n' {
                i += 1;
            }
            continue;
        }
        if ch.is_ascii_digit() || (ch == b'.' && i + 1 < n && b[i + 1].is_ascii_digit()) {
            let start = i;
            if ch == b'0' && i + 1 < n && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                i += 2;
                while i < n && (b[i].is_ascii_hexdigit() || b[i] == b'_') {
                    i += 1;
                }
                let raw: String = src[start + 2..i].chars().filter(|&c| c != '_').collect();
                let val = u64::from_str_radix(&raw, 16).unwrap_or(0) as f64;
                toks.push(Tok::Num(val));
                continue;
            }
            while i < n && (b[i].is_ascii_digit() || b[i] == b'_') {
                i += 1;
            }
            if i < n && b[i] == b'.' && (i + 1 >= n || b[i + 1] != b'.') {
                i += 1;
                while i < n && (b[i].is_ascii_digit() || b[i] == b'_') {
                    i += 1;
                }
            }
            if i < n && (b[i] == b'e' || b[i] == b'E') {
                i += 1;
                if i < n && (b[i] == b'+' || b[i] == b'-') {
                    i += 1;
                }
                while i < n && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let raw: String = src[start..i].chars().filter(|&c| c != '_').collect();
            let val = raw.parse::<f64>().unwrap_or(f64::NAN);
            toks.push(Tok::Num(val));
            if i < n && b[i] == b'n' {
                i += 1; // BigInt suffix: treated as a number
            }
            continue;
        }
        // Identifier / keyword
        if ch.is_ascii_alphabetic() || ch == b'_' || ch == b'$' || ch == b'#' || ch >= 0x80 {
            let start = i;
            i += 1;
            while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            // non-breaking / unicode spaces are whitespace, not identifiers
            let w0 = &src[start..i];
            if w0.chars().all(|c| c.is_whitespace() || c == '\u{feff}') {
                continue;
            }
            let w = &src[start..i];
            let tok = match w {
                "let" => Tok::KwLet,
                "const" => Tok::KwConst,
                "var" => Tok::KwVar,
                "function" => Tok::KwFunction,
                "return" => Tok::KwReturn,
                "if" => Tok::KwIf,
                "else" => Tok::KwElse,
                "while" => Tok::KwWhile,
                "for" => Tok::KwFor,
                "of" => Tok::KwOf,
                "break" => Tok::KwBreak,
                "continue" => Tok::KwContinue,
                "true" => Tok::KwTrue,
                "false" => Tok::KwFalse,
                "null" => Tok::KwNull,
                "undefined" => Tok::KwUndefined,
                "typeof" => Tok::KwTypeof,
                "try" => Tok::KwTry,
                "catch" => Tok::KwCatch,
                "finally" => Tok::KwFinally,
                "throw" => Tok::KwThrow,
                "switch" => Tok::KwSwitch,
                "case" => Tok::KwCase,
                "default" => Tok::KwDefault,
                "do" => Tok::KwDo,
                other => Tok::Ident(String::from(other)),
            };
            toks.push(tok);
            continue;
        }

        // 4/3-char operators
        // `get` instead of slicing: the lookahead may end inside a multi-byte char (é, ñ…).
        if i + 3 < n && src.get(i..i + 4) == Some(">>>=") {
            toks.push(Tok::UShrAssign);
            i += 4;
            continue;
        }
        if i + 2 < n {
            let s3 = src.get(i..i + 3).unwrap_or("");
            let m3 = match s3 {
                "..." => Some(Tok::Ellipsis),
                ">>>" => Some(Tok::UShr),
                "&&=" => Some(Tok::AndAssign),
                "||=" => Some(Tok::OrAssign),
                "??=" => Some(Tok::NullishAssign),
                "**=" => Some(Tok::PowAssign),
                "<<=" => Some(Tok::ShlAssign),
                ">>=" => Some(Tok::ShrAssign),
                _ => None,
            };
            if let Some(t) = m3 {
                toks.push(t);
                i += 3;
                continue;
            }
            if s3 == "===" {
                toks.push(Tok::EqEqEq);
                i += 3;
                continue;
            }
            if s3 == "!==" {
                toks.push(Tok::BangEqEq);
                i += 3;
                continue;
            }
        }
        // 2-char operators
        if i + 1 < n {
            let s2 = src.get(i..i + 2).unwrap_or("");
            let matched = match s2 {
                "=>" => Some(Tok::Arrow),
                "==" => Some(Tok::EqEq),
                "!=" => Some(Tok::BangEq),
                "<=" => Some(Tok::Le),
                ">=" => Some(Tok::Ge),
                "&&" => Some(Tok::AndAnd),
                "||" => Some(Tok::OrOr),
                "??" => Some(Tok::Nullish),
                "?." if !(i + 2 < n && b[i + 2].is_ascii_digit()) => Some(Tok::QuestionDot),
                "++" => Some(Tok::PlusPlus),
                "--" => Some(Tok::MinusMinus),
                "**" => Some(Tok::StarStar),
                "+=" => Some(Tok::PlusAssign),
                "-=" => Some(Tok::MinusAssign),
                "*=" => Some(Tok::StarAssign),
                "/=" => Some(Tok::SlashAssign),
                "%=" => Some(Tok::ModAssign),
                "&=" => Some(Tok::BitAndAssign),
                "|=" => Some(Tok::BitOrAssign),
                "^=" => Some(Tok::BitXorAssign),
                "<<" => Some(Tok::Shl),
                ">>" => Some(Tok::Shr),
                _ => None,
            };
            if let Some(t) = matched {
                toks.push(t);
                i += 2;
                continue;
            }
        }

        // 1-char punctuation
        let single = match ch {
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => Tok::LBrace,
            b'}' => Tok::RBrace,
            b'[' => Tok::LBracket,
            b']' => Tok::RBracket,
            b',' => Tok::Comma,
            b';' => Tok::Semi,
            b':' => Tok::Colon,
            b'.' => Tok::Dot,
            b'?' => Tok::Question,
            b'=' => Tok::Assign,
            b'+' => Tok::Plus,
            b'-' => Tok::Minus,
            b'*' => Tok::Star,
            b'/' => Tok::Slash,
            b'%' => Tok::Percent,
            b'<' => Tok::Lt,
            b'>' => Tok::Gt,
            b'!' => Tok::Bang,
            b'&' => Tok::Amp,
            b'|' => Tok::Pipe,
            b'^' => Tok::Caret,
            b'~' => Tok::Tilde,
            b'@' => {
                i += 1;
                continue;
            }
            other => {
                return Err(format!("SyntaxError: carácter inesperado '{}'", other as char));
            }
        };
        toks.push(single);
        i += 1;
    }

    toks.push(Tok::Eof);
    Ok(toks)
}

// ───────────────────────────── AST ─────────────────────────────

#[derive(Clone, Copy, Debug)]
enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    And,
    Or,
    Nullish,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
}

#[derive(Clone, Copy, Debug)]
enum UnOp {
    Neg,
    Pos,
    Not,
    Typeof,
    BitNot,
    Void,
}

#[derive(Clone, Copy, Debug)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    StrictEq,
    Ne,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Nullish,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    In,
    InstanceOf,
}

#[derive(Clone, Debug)]
enum ObjField {
    Kv(String, Expr),
    Computed(Expr, Expr),
    Spread(Expr),
    Getter(String, Expr),
    Setter(String, Expr),
}

#[derive(Clone, Debug)]
struct ClassMember {
    name: String,
    computed: Option<Expr>,
    is_static: bool,
    /// 0 method, 1 getter, 2 setter, 3 field
    kind: u8,
    value: Option<Expr>,
}

#[derive(Clone, Debug)]
enum Expr {
    Val(JsVal),
    Ident(String),
    Template(Vec<(bool, Option<Expr>, String)>),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    ObjectEx(Vec<ObjField>),
    FnExpr { name: Option<String>, params: Vec<String>, body: Vec<Stmt>, arrow: bool, is_async: bool },
    Spread(Box<Expr>),
    Seq(Vec<Expr>),
    New(Box<Expr>, Vec<Expr>),
    Regex(String, String),
    Await(Box<Expr>),
    Delete(Box<Expr>),
    Class { name: Option<String>, parent: Option<Box<Expr>>, members: Vec<ClassMember> },
    SuperCall(Vec<Expr>),
    SuperMember(String),
    Unary(UnOp, Box<Expr>),
    Update { target: Box<Expr>, inc: bool, prefix: bool },
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, AssignOp, Box<Expr>),
    Member(Box<Expr>, String),
    OptMember(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    OptIndex(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    OptCall(Box<Expr>, Vec<Expr>),
}

#[derive(Clone, Debug)]
enum Stmt {
    Empty,
    Block(Vec<Stmt>),
    VarDecl { name: String, init: Option<Expr> },
    MultiVar(Vec<(String, Option<Expr>)>),
    FnDecl { name: String, params: Vec<String>, body: Vec<Stmt>, is_async: bool },
    If { cond: Expr, then_b: Box<Stmt>, else_b: Option<Box<Stmt>> },
    While { cond: Expr, body: Box<Stmt> },
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, post: Option<Expr>, body: Box<Stmt> },
    ForOf { name: String, iter: Expr, body: Box<Stmt> },
    Return(Option<Expr>),
    Break,
    Continue,
    Try { body: Vec<Stmt>, catch_var: Option<String>, catch_body: Vec<Stmt>, finally_body: Option<Vec<Stmt>> },
    Throw(Expr),
    Switch { disc: Expr, cases: Vec<(Option<Expr>, Vec<Stmt>)> },
    DoWhile { body: Box<Stmt>, cond: Expr },
    Expr(Expr),
}

// ───────────────────────────── Parser ─────────────────────────────

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    tmp: usize,
}

/// Binding pattern (destructuring).
#[derive(Clone, Debug)]
enum Pat {
    Name(String),
    Target(Expr),
    /// (static key, computed key, sub pattern, default), rest name
    Obj(Vec<(String, Option<Expr>, Pat, Option<Expr>)>, Option<String>),
    Arr(Vec<Option<(Pat, Option<Expr>)>>, Option<Box<Pat>>),
}

fn with_default(v: Expr, d: Option<Expr>) -> Expr {
    match d {
        None => v,
        Some(d) => Expr::Ternary(
            Box::new(Expr::Bin(BinOp::StrictEq, Box::new(v.clone()), Box::new(Expr::Val(JsVal::Undefined)))),
            Box::new(d),
            Box::new(v),
        ),
    }
}

impl Parser {
    fn new(toks: Vec<Tok>) -> Self {
        Self { toks, pos: 0, tmp: 0 }
    }

    fn fresh(&mut self) -> String {
        self.tmp += 1;
        format!("__d{}_{}", self.pos, self.tmp)
    }

    fn parse_pattern(&mut self) -> Result<Pat, String> {
        match self.next() {
            Tok::Ident(n) => Ok(Pat::Name(n)),
            Tok::LBrace => {
                let mut props = Vec::new();
                let mut rest = None;
                while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                    if self.eat(&Tok::Ellipsis) {
                        if let Tok::Ident(r) = self.next() {
                            rest = Some(r);
                        }
                    } else {
                        let (key, computed) = if self.eat(&Tok::LBracket) {
                            let e = self.parse_assign()?;
                            self.eat(&Tok::RBracket);
                            (String::new(), Some(e))
                        } else {
                            let t = self.next();
                            let k = match t {
                                Tok::Str(k) => k,
                                Tok::Num(n) => format_num(n),
                                other => Self::tok_prop_name(other).ok_or_else(|| String::from("SyntaxError: clave esperada en desestructuración"))?,
                            };
                            (k, None)
                        };
                        let sub = if self.eat(&Tok::Colon) { self.parse_pattern()? } else { Pat::Name(key.clone()) };
                        let def = if self.eat(&Tok::Assign) { Some(self.parse_assign()?) } else { None };
                        props.push((key, computed, sub, def));
                    }
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                if !self.eat(&Tok::RBrace) {
                    return Err(String::from("SyntaxError: se esperaba '}' en desestructuración"));
                }
                Ok(Pat::Obj(props, rest))
            }
            Tok::LBracket => {
                let mut items = Vec::new();
                let mut rest = None;
                while !matches!(self.peek(), Tok::RBracket | Tok::Eof) {
                    if self.eat(&Tok::Comma) {
                        items.push(None);
                        continue;
                    }
                    if self.eat(&Tok::Ellipsis) {
                        rest = Some(Box::new(self.parse_pattern()?));
                    } else {
                        let sub = self.parse_pattern()?;
                        let def = if self.eat(&Tok::Assign) { Some(self.parse_assign()?) } else { None };
                        items.push(Some((sub, def)));
                    }
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                if !self.eat(&Tok::RBracket) {
                    return Err(String::from("SyntaxError: se esperaba ']' en desestructuración"));
                }
                Ok(Pat::Arr(items, rest))
            }
            other => Err(format!("SyntaxError: patrón inválido {:?}", other)),
        }
    }

    /// Expands a pattern bound to `src` into (target, value) pairs evaluated in order.
    fn bind_pattern(&mut self, pat: Pat, src: Expr, out: &mut Vec<(Expr, Expr)>) {
        match pat {
            Pat::Name(n) => out.push((Expr::Ident(n), src)),
            Pat::Target(t) => out.push((t, src)),
            Pat::Obj(props, rest) => {
                let tmp = self.fresh();
                out.push((Expr::Ident(tmp.clone()), src));
                let mut keys = Vec::new();
                for (key, computed, sub, def) in props {
                    let v = match computed {
                        Some(c) => Expr::Index(Box::new(Expr::Ident(tmp.clone())), Box::new(c)),
                        None => {
                            keys.push(Expr::Val(JsVal::Str(key.clone())));
                            Expr::Member(Box::new(Expr::Ident(tmp.clone())), key)
                        }
                    };
                    self.bind_pattern(sub, with_default(v, def), out);
                }
                if let Some(r) = rest {
                    out.push((Expr::Ident(r), Expr::Call(Box::new(Expr::Ident(String::from("__objRest"))), vec![Expr::Ident(tmp), Expr::Array(keys)])));
                }
            }
            Pat::Arr(items, rest) => {
                let tmp = self.fresh();
                out.push((Expr::Ident(tmp.clone()), Expr::Call(Box::new(Expr::Ident(String::from("__toArray"))), vec![src])));
                let n = items.len();
                for (i, it) in items.into_iter().enumerate() {
                    if let Some((sub, def)) = it {
                        let v = Expr::Index(Box::new(Expr::Ident(tmp.clone())), Box::new(Expr::Val(JsVal::Num(i as f64))));
                        self.bind_pattern(sub, with_default(v, def), out);
                    }
                }
                if let Some(r) = rest {
                    let v = Expr::Call(Box::new(Expr::Member(Box::new(Expr::Ident(tmp)), String::from("slice"))), vec![Expr::Val(JsVal::Num(n as f64))]);
                    self.bind_pattern(*r, v, out);
                }
            }
        }
    }

    fn pattern_decls(&mut self, pat: Pat, src: Expr) -> Vec<(String, Option<Expr>)> {
        let mut pairs = Vec::new();
        self.bind_pattern(pat, src, &mut pairs);
        pairs
            .into_iter()
            .filter_map(|(t, v)| match t {
                Expr::Ident(n) => Some((n, Some(v))),
                _ => None,
            })
            .collect()
    }

    /// Converts an already-parsed array/object literal into an assignment pattern.
    fn expr_to_pat(e: Expr) -> Option<Pat> {
        Some(match e {
            Expr::Ident(n) => Pat::Name(n),
            Expr::Member(..) | Expr::Index(..) => Pat::Target(e),
            Expr::Assign(t, AssignOp::Set, d) => {
                // default inside a pattern: handled by caller via Arr/Obj; plain here
                let _ = d;
                Self::expr_to_pat(*t)?
            }
            Expr::Array(items) => {
                let mut out = Vec::new();
                let mut rest = None;
                for it in items {
                    match it {
                        Expr::Spread(inner) => rest = Some(Box::new(Self::expr_to_pat(*inner)?)),
                        Expr::Val(JsVal::Undefined) => out.push(None),
                        Expr::Assign(t, AssignOp::Set, d) => out.push(Some((Self::expr_to_pat(*t)?, Some(*d)))),
                        other => out.push(Some((Self::expr_to_pat(other)?, None))),
                    }
                }
                Pat::Arr(out, rest)
            }
            Expr::ObjectEx(fields) => {
                let mut props = Vec::new();
                let mut rest = None;
                for f in fields {
                    match f {
                        ObjField::Kv(k, Expr::Assign(t, AssignOp::Set, d)) => props.push((k, None, Self::expr_to_pat(*t)?, Some(*d))),
                        ObjField::Kv(k, v) => props.push((k, None, Self::expr_to_pat(v)?, None)),
                        ObjField::Computed(c, v) => props.push((String::new(), Some(c), Self::expr_to_pat(v)?, None)),
                        ObjField::Spread(Expr::Ident(r)) => rest = Some(r),
                        _ => return None,
                    }
                }
                Pat::Obj(props, rest)
            }
            _ => return None,
        })
    }

    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn peek_at(&self, off: usize) -> &Tok {
        self.toks.get(self.pos + off).unwrap_or(&Tok::Eof)
    }

    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, want: &Tok) -> bool {
        if self.peek() == want {
            self.next();
            true
        } else {
            false
        }
    }

    fn eat_semi(&mut self) {
        while matches!(self.peek(), Tok::Semi) {
            self.next();
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while *self.peek() != Tok::Eof {
            self.eat_semi();
            if *self.peek() == Tok::Eof {
                break;
            }
            out.push(self.parse_stmt()?);
        }
        Ok(out)
    }

    fn parse_block_stmts(&mut self) -> Result<Vec<Stmt>, String> {
        if !self.eat(&Tok::LBrace) {
            return Err(String::from("SyntaxError: se esperaba '{'"));
        }
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            self.eat_semi();
            if matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                break;
            }
            out.push(self.parse_stmt()?);
        }
        if !self.eat(&Tok::RBrace) {
            return Err(String::from("SyntaxError: se esperaba '}'"));
        }
        Ok(out)
    }

    /// Parameter list; complex parameters (defaults, patterns) become a prologue.
    fn parse_fn_params(&mut self) -> Result<(Vec<String>, Vec<Stmt>), String> {
        if !self.eat(&Tok::LParen) {
            return Err(String::from("SyntaxError: se esperaba '('"));
        }
        let mut params = Vec::new();
        let mut prologue = Vec::new();
        while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
            let rest = self.eat(&Tok::Ellipsis);
            let pat = self.parse_pattern()?;
            let def = if self.eat(&Tok::Assign) { Some(self.parse_assign()?) } else { None };
            let name = match &pat {
                Pat::Name(n) => n.clone(),
                _ => self.fresh(),
            };
            if let Some(d) = def {
                prologue.push(Stmt::If {
                    cond: Expr::Bin(BinOp::StrictEq, Box::new(Expr::Ident(name.clone())), Box::new(Expr::Val(JsVal::Undefined))),
                    then_b: Box::new(Stmt::Expr(Expr::Assign(Box::new(Expr::Ident(name.clone())), AssignOp::Set, Box::new(d)))),
                    else_b: None,
                });
            }
            if !matches!(pat, Pat::Name(_)) {
                let decls = self.pattern_decls(pat, Expr::Ident(name.clone()));
                prologue.push(Stmt::MultiVar(decls));
            }
            params.push(if rest { format!("...{}", name) } else { name });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        if !self.eat(&Tok::RParen) {
            return Err(String::from("SyntaxError: se esperaba ')'"));
        }
        Ok((params, prologue))
    }

    fn parse_fn_rest(&mut self) -> Result<(Vec<String>, Vec<Stmt>), String> {
        let (params, mut pro) = self.parse_fn_params()?;
        let body = self.parse_block_stmts()?;
        pro.extend(body);
        Ok((params, pro))
    }

    fn parse_var_decl(&mut self) -> Result<Stmt, String> {
        self.next(); // let / const / var
        let mut decls = Vec::new();
        loop {
            let pat = self.parse_pattern()?;
            let init = if self.eat(&Tok::Assign) { Some(self.parse_assign()?) } else { None };
            match pat {
                Pat::Name(n) => decls.push((n, init)),
                other => {
                    let d = self.pattern_decls(other, init.unwrap_or(Expr::Val(JsVal::Undefined)));
                    decls.extend(d);
                }
            }
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.eat_semi();
        if decls.len() == 1 {
            let (name, init) = decls.into_iter().next().unwrap();
            Ok(Stmt::VarDecl { name, init })
        } else {
            Ok(Stmt::MultiVar(decls))
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        if orbyt_kernel::stackguard::engine_low() {
            return Err(String::from("SyntaxError: código demasiado anidado"));
        }
        match self.peek().clone() {
            Tok::Semi => {
                self.next();
                Ok(Stmt::Empty)
            }
            Tok::LBrace => Ok(Stmt::Block(self.parse_block_stmts()?)),
            Tok::KwLet | Tok::KwConst | Tok::KwVar => self.parse_var_decl(),
            Tok::Ident(ref s) if s == "async" && *self.peek_at(1) == Tok::KwFunction => {
                self.next();
                self.next();
                self.eat(&Tok::Star);
                let name = match self.next() {
                    Tok::Ident(n) => n,
                    _ => return Err(String::from("SyntaxError: nombre de función esperado")),
                };
                let (params, body) = self.parse_fn_rest()?;
                Ok(Stmt::FnDecl { name, params, body, is_async: true })
            }
            Tok::KwFunction if matches!(self.peek_at(1), Tok::Ident(_) | Tok::Star) => {
                self.next();
                self.eat(&Tok::Star);
                let name = match self.next() {
                    Tok::Ident(s) => s,
                    _ => return Err(String::from("SyntaxError: nombre de función esperado")),
                };
                let (params, body) = self.parse_fn_rest()?;
                Ok(Stmt::FnDecl { name, params, body, is_async: false })
            }
            Tok::Ident(ref s) if s == "class" && matches!(self.peek_at(1), Tok::Ident(_)) => {
                self.next();
                let name = match self.peek().clone() {
                    Tok::Ident(n) => n,
                    _ => String::new(),
                };
                let e = self.parse_class()?;
                Ok(Stmt::VarDecl { name, init: Some(e) })
            }
            Tok::Ident(ref s) if s == "export" => {
                self.next();
                self.eat(&Tok::KwDefault);
                self.parse_stmt()
            }
            Tok::Ident(ref s) if s == "import" && !matches!(self.peek_at(1), Tok::LParen | Tok::Dot) => {
                while !matches!(self.peek(), Tok::Semi | Tok::Eof) {
                    if matches!(self.peek(), Tok::Str(_)) {
                        self.next();
                        break;
                    }
                    self.next();
                }
                self.eat_semi();
                Ok(Stmt::Empty)
            }
            Tok::Ident(_) if *self.peek_at(1) == Tok::Colon => {
                // labelled statement: the label is ignored
                self.next();
                self.next();
                self.parse_stmt()
            }
            Tok::KwIf => {
                self.next();
                if !self.eat(&Tok::LParen) {
                    return Err(String::from("SyntaxError: se esperaba '(' tras if"));
                }
                let cond = self.parse_expr()?;
                if !self.eat(&Tok::RParen) {
                    return Err(String::from("SyntaxError: se esperaba ')'"));
                }
                let then_b = Box::new(self.parse_stmt()?);
                let else_b = if self.eat(&Tok::KwElse) {
                    Some(Box::new(self.parse_stmt()?))
                } else {
                    None
                };
                Ok(Stmt::If { cond, then_b, else_b })
            }
            Tok::KwWhile => {
                self.next();
                if !self.eat(&Tok::LParen) {
                    return Err(String::from("SyntaxError: se esperaba '(' tras while"));
                }
                let cond = self.parse_expr()?;
                if !self.eat(&Tok::RParen) {
                    return Err(String::from("SyntaxError: se esperaba ')'"));
                }
                let body = Box::new(self.parse_stmt()?);
                Ok(Stmt::While { cond, body })
            }
            Tok::KwFor => {
                self.next();
                if !self.eat(&Tok::LParen) {
                    return Err(String::from("SyntaxError: se esperaba '(' tras for"));
                }
                // `for (let|const|var <pattern> of|in iter)` and `for (x of iter)`
                {
                    let save = self.pos;
                    let save_tmp = self.tmp;
                    let has_decl = matches!(self.peek(), Tok::KwLet | Tok::KwConst | Tok::KwVar);
                    if has_decl {
                        self.next();
                    }
                    if let Ok(pat) = self.parse_pattern() {
                        let is_of = *self.peek() == Tok::KwOf;
                        let is_in = matches!(self.peek(), Tok::Ident(ref s) if s == "in");
                        if is_of || is_in {
                            self.next();
                            let iter = self.parse_seq()?;
                            if !self.eat(&Tok::RParen) {
                                return Err(String::from("SyntaxError: se esperaba ')'"));
                            }
                            let mut body = self.parse_stmt()?;
                            let iter_expr = if is_in {
                                Expr::Call(Box::new(Expr::Ident(String::from("__forInKeys"))), vec![iter])
                            } else {
                                iter
                            };
                            let var_name = match pat {
                                Pat::Name(n) => n,
                                other => {
                                    let v = self.fresh();
                                    let decls = self.pattern_decls(other, Expr::Ident(v.clone()));
                                    body = Stmt::Block(vec![Stmt::MultiVar(decls), body]);
                                    v
                                }
                            };
                            return Ok(Stmt::ForOf { name: var_name, iter: iter_expr, body: Box::new(body) });
                        }
                    }
                    self.pos = save;
                    self.tmp = save_tmp;
                }
                let init = if self.eat(&Tok::Semi) {
                    None
                } else if matches!(self.peek(), Tok::KwLet | Tok::KwConst | Tok::KwVar) {
                    Some(Box::new(self.parse_var_decl()?))
                } else {
                    let e = self.parse_seq()?;
                    if !self.eat(&Tok::Semi) {
                        return Err(String::from("SyntaxError: se esperaba ';' en for"));
                    }
                    Some(Box::new(Stmt::Expr(e)))
                };
                let cond = if matches!(self.peek(), Tok::Semi) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                if !self.eat(&Tok::Semi) {
                    return Err(String::from("SyntaxError: se esperaba ';' en for"));
                }
                let post = if matches!(self.peek(), Tok::RParen) {
                    None
                } else {
                    Some(self.parse_seq()?)
                };
                if !self.eat(&Tok::RParen) {
                    return Err(String::from("SyntaxError: se esperaba ')' tras for"));
                }
                let body = Box::new(self.parse_stmt()?);
                Ok(Stmt::For { init, cond, post, body })
            }
            Tok::KwReturn => {
                self.next();
                let val = if matches!(self.peek(), Tok::Semi | Tok::RBrace | Tok::Eof) {
                    None
                } else {
                    Some(self.parse_seq()?)
                };
                self.eat_semi();
                Ok(Stmt::Return(val))
            }
            Tok::KwBreak => {
                self.next();
                if matches!(self.peek(), Tok::Ident(_)) {
                    self.next();
                }
                self.eat_semi();
                Ok(Stmt::Break)
            }
            Tok::KwContinue => {
                self.next();
                if matches!(self.peek(), Tok::Ident(_)) {
                    self.next();
                }
                self.eat_semi();
                Ok(Stmt::Continue)
            }
            Tok::KwTry => {
                self.next();
                let body = self.parse_block_stmts()?;
                let (catch_var, catch_body) = if self.eat(&Tok::KwCatch) {
                    let mut pro = Vec::new();
                    let cv = if self.eat(&Tok::LParen) {
                        let pat = self.parse_pattern()?;
                        if !self.eat(&Tok::RParen) {
                            return Err(String::from("SyntaxError: se esperaba ')' tras catch"));
                        }
                        match pat {
                            Pat::Name(n) => Some(n),
                            other => {
                                let v = self.fresh();
                                let d = self.pattern_decls(other, Expr::Ident(v.clone()));
                                pro.push(Stmt::MultiVar(d));
                                Some(v)
                            }
                        }
                    } else {
                        None
                    };
                    let mut cb = pro;
                    cb.extend(self.parse_block_stmts()?);
                    if cb.is_empty() {
                        cb.push(Stmt::Empty);
                    }
                    (cv, cb)
                } else {
                    (None, Vec::new())
                };
                let finally_body = if self.eat(&Tok::KwFinally) {
                    Some(self.parse_block_stmts()?)
                } else {
                    None
                };
                if catch_body.is_empty() && finally_body.is_none() {
                    return Err(String::from("SyntaxError: se esperaba 'catch' o 'finally'"));
                }
                Ok(Stmt::Try { body, catch_var, catch_body, finally_body })
            }
            Tok::KwThrow => {
                self.next();
                let e = self.parse_expr()?;
                self.eat_semi();
                Ok(Stmt::Throw(e))
            }
            Tok::KwDo => {
                self.next();
                let body = Box::new(self.parse_stmt()?);
                if !self.eat(&Tok::KwWhile) || !self.eat(&Tok::LParen) {
                    return Err(String::from("SyntaxError: se esperaba 'while (' tras do"));
                }
                let cond = self.parse_expr()?;
                if !self.eat(&Tok::RParen) {
                    return Err(String::from("SyntaxError: se esperaba ')'"));
                }
                self.eat_semi();
                Ok(Stmt::DoWhile { body, cond })
            }
            Tok::KwSwitch => {
                self.next();
                if !self.eat(&Tok::LParen) {
                    return Err(String::from("SyntaxError: se esperaba '(' tras switch"));
                }
                let disc = self.parse_expr()?;
                if !self.eat(&Tok::RParen) || !self.eat(&Tok::LBrace) {
                    return Err(String::from("SyntaxError: se esperaba ') {' en switch"));
                }
                let mut cases = Vec::new();
                while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                    let test = if self.eat(&Tok::KwCase) {
                        let ce = self.parse_expr()?;
                        if !self.eat(&Tok::Colon) {
                            return Err(String::from("SyntaxError: se esperaba ':' en case"));
                        }
                        Some(ce)
                    } else if self.eat(&Tok::KwDefault) {
                        if !self.eat(&Tok::Colon) {
                            return Err(String::from("SyntaxError: se esperaba ':' en default"));
                        }
                        None
                    } else {
                        return Err(String::from("SyntaxError: se esperaba 'case' o 'default'"));
                    };
                    let mut c_stmts = Vec::new();
                    while !matches!(self.peek(), Tok::KwCase | Tok::KwDefault | Tok::RBrace | Tok::Eof) {
                        self.eat_semi();
                        if matches!(self.peek(), Tok::KwCase | Tok::KwDefault | Tok::RBrace | Tok::Eof) {
                            break;
                        }
                        c_stmts.push(self.parse_stmt()?);
                    }
                    cases.push((test, c_stmts));
                }
                if !self.eat(&Tok::RBrace) {
                    return Err(String::from("SyntaxError: se esperaba '}' en switch"));
                }
                Ok(Stmt::Switch { disc, cases })
            }
            _ => {
                let e = self.parse_seq()?;
                self.eat_semi();
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_assign()
    }

    /// Comma-separated expression sequence.
    fn parse_seq(&mut self) -> Result<Expr, String> {
        let first = self.parse_assign()?;
        if *self.peek() != Tok::Comma {
            return Ok(first);
        }
        let mut items = vec![first];
        while self.eat(&Tok::Comma) {
            items.push(self.parse_assign()?);
        }
        Ok(Expr::Seq(items))
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_ternary()?;
        let op = match self.peek() {
            Tok::Assign => AssignOp::Set,
            Tok::PlusAssign => AssignOp::Add,
            Tok::MinusAssign => AssignOp::Sub,
            Tok::StarAssign => AssignOp::Mul,
            Tok::SlashAssign => AssignOp::Div,
            Tok::ModAssign => AssignOp::Mod,
            Tok::PowAssign => AssignOp::Pow,
            Tok::AndAssign => AssignOp::And,
            Tok::OrAssign => AssignOp::Or,
            Tok::NullishAssign => AssignOp::Nullish,
            Tok::BitAndAssign => AssignOp::BitAnd,
            Tok::BitOrAssign => AssignOp::BitOr,
            Tok::BitXorAssign => AssignOp::BitXor,
            Tok::ShlAssign => AssignOp::Shl,
            Tok::ShrAssign => AssignOp::Shr,
            Tok::UShrAssign => AssignOp::UShr,
            _ => return Ok(lhs),
        };
        self.next();
        let rhs = self.parse_assign()?;
        if matches!(op, AssignOp::Set) && matches!(lhs, Expr::Array(_) | Expr::ObjectEx(_)) {
            if let Some(pat) = Self::expr_to_pat(lhs.clone()) {
                let tmp = self.fresh();
                let mut pairs = Vec::new();
                self.bind_pattern(pat, Expr::Ident(tmp.clone()), &mut pairs);
                let mut seq = vec![Expr::Assign(Box::new(Expr::Ident(tmp.clone())), AssignOp::Set, Box::new(rhs))];
                for (t, v) in pairs {
                    seq.push(Expr::Assign(Box::new(t), AssignOp::Set, Box::new(v)));
                }
                seq.push(Expr::Ident(tmp));
                return Ok(Expr::Seq(seq));
            }
        }
        Ok(Expr::Assign(Box::new(lhs), op, Box::new(rhs)))
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_nullish()?;
        if !self.eat(&Tok::Question) {
            return Ok(cond);
        }
        let t = self.parse_assign()?;
        if !self.eat(&Tok::Colon) {
            return Err(String::from("SyntaxError: se esperaba ':' en operador ternario"));
        }
        let f = self.parse_assign()?;
        Ok(Expr::Ternary(Box::new(cond), Box::new(t), Box::new(f)))
    }

    fn parse_nullish(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_or()?;
        while self.eat(&Tok::Nullish) {
            let rhs = self.parse_or()?;
            lhs = Expr::Bin(BinOp::Nullish, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while self.eat(&Tok::OrOr) {
            let rhs = self.parse_and()?;
            lhs = Expr::Bin(BinOp::Or, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_bitor()?;
        while self.eat(&Tok::AndAnd) {
            let rhs = self.parse_bitor()?;
            lhs = Expr::Bin(BinOp::And, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_bitor(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_bitxor()?;
        while self.eat(&Tok::Pipe) {
            let rhs = self.parse_bitxor()?;
            lhs = Expr::Bin(BinOp::BitOr, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_bitxor(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_bitand()?;
        while self.eat(&Tok::Caret) {
            let rhs = self.parse_bitand()?;
            lhs = Expr::Bin(BinOp::BitXor, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_bitand(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_eq()?;
        while self.eat(&Tok::Amp) {
            let rhs = self.parse_eq()?;
            lhs = Expr::Bin(BinOp::BitAnd, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_cmp()?;
        loop {
            let op = match self.peek() {
                Tok::EqEq => BinOp::Eq,
                Tok::EqEqEq => BinOp::StrictEq,
                Tok::BangEq => BinOp::Ne,
                Tok::BangEqEq => BinOp::StrictNe,
                _ => break,
            };
            self.next();
            let rhs = self.parse_cmp()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_shift()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                Tok::Ident(s) if s == "in" => BinOp::In,
                Tok::Ident(s) if s == "instanceof" => BinOp::InstanceOf,
                _ => break,
            };
            self.next();
            let rhs = self.parse_shift()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Tok::Shl => BinOp::Shl,
                Tok::Shr => BinOp::Shr,
                Tok::UShr => BinOp::UShr,
                _ => break,
            };
            self.next();
            let rhs = self.parse_add()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_pow()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_pow()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_pow(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_unary()?;
        if self.eat(&Tok::StarStar) {
            let rhs = self.parse_pow()?;
            Ok(Expr::Bin(BinOp::Pow, Box::new(lhs), Box::new(rhs)))
        } else {
            Ok(lhs)
        }
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if orbyt_kernel::stackguard::engine_low() {
            return Err(String::from("SyntaxError: expresión demasiado anidada"));
        }
        match self.peek() {
            Tok::Bang => {
                self.next();
                Ok(Expr::Unary(UnOp::Not, Box::new(self.parse_unary()?)))
            }
            Tok::Minus => {
                self.next();
                Ok(Expr::Unary(UnOp::Neg, Box::new(self.parse_unary()?)))
            }
            Tok::Plus => {
                self.next();
                Ok(Expr::Unary(UnOp::Pos, Box::new(self.parse_unary()?)))
            }
            Tok::Tilde => {
                self.next();
                Ok(Expr::Unary(UnOp::BitNot, Box::new(self.parse_unary()?)))
            }
            Tok::KwTypeof => {
                self.next();
                Ok(Expr::Unary(UnOp::Typeof, Box::new(self.parse_unary()?)))
            }
            Tok::Ident(ref s) if s == "void" => {
                self.next();
                Ok(Expr::Unary(UnOp::Void, Box::new(self.parse_unary()?)))
            }
            Tok::Ident(ref s) if s == "delete" => {
                self.next();
                Ok(Expr::Delete(Box::new(self.parse_unary()?)))
            }
            Tok::Ident(ref s) if s == "await" && !matches!(self.peek_at(1), Tok::Assign | Tok::Semi | Tok::RParen | Tok::Comma | Tok::Dot) => {
                self.next();
                Ok(Expr::Await(Box::new(self.parse_unary()?)))
            }
            Tok::Ident(ref s) if s == "yield" => {
                self.next();
                self.eat(&Tok::Star);
                if matches!(self.peek(), Tok::Semi | Tok::RParen | Tok::RBrace | Tok::RBracket | Tok::Comma) {
                    return Ok(Expr::Val(JsVal::Undefined));
                }
                self.parse_assign()
            }
            Tok::PlusPlus => {
                self.next();
                Ok(Expr::Update { target: Box::new(self.parse_postfix()?), inc: true, prefix: true })
            }
            Tok::MinusMinus => {
                self.next();
                Ok(Expr::Update { target: Box::new(self.parse_postfix()?), inc: false, prefix: true })
            }
            _ => self.parse_postfix(),
        }
    }

    fn tok_prop_name(tok: Tok) -> Option<String> {
        match tok {
            Tok::Ident(s) => Some(s),
            Tok::KwLet => Some(String::from("let")),
            Tok::KwConst => Some(String::from("const")),
            Tok::KwVar => Some(String::from("var")),
            Tok::KwFunction => Some(String::from("function")),
            Tok::KwReturn => Some(String::from("return")),
            Tok::KwIf => Some(String::from("if")),
            Tok::KwElse => Some(String::from("else")),
            Tok::KwWhile => Some(String::from("while")),
            Tok::KwFor => Some(String::from("for")),
            Tok::KwOf => Some(String::from("of")),
            Tok::KwBreak => Some(String::from("break")),
            Tok::KwContinue => Some(String::from("continue")),
            Tok::KwTrue => Some(String::from("true")),
            Tok::KwFalse => Some(String::from("false")),
            Tok::KwNull => Some(String::from("null")),
            Tok::KwUndefined => Some(String::from("undefined")),
            Tok::KwTypeof => Some(String::from("typeof")),
            Tok::KwTry => Some(String::from("try")),
            Tok::KwCatch => Some(String::from("catch")),
            Tok::KwFinally => Some(String::from("finally")),
            Tok::KwThrow => Some(String::from("throw")),
            Tok::KwSwitch => Some(String::from("switch")),
            Tok::KwCase => Some(String::from("case")),
            Tok::KwDefault => Some(String::from("default")),
            Tok::KwDo => Some(String::from("do")),
            _ => None,
        }
    }

    /// Arguments after '(' (consumed) up to and including ')'.
    fn parse_args(&mut self) -> Result<Vec<Expr>, String> {
        let mut args = Vec::new();
        while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
            if self.eat(&Tok::Ellipsis) {
                args.push(Expr::Spread(Box::new(self.parse_assign()?)));
            } else {
                args.push(self.parse_assign()?);
            }
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        if !self.eat(&Tok::RParen) {
            return Err(String::from("SyntaxError: se esperaba ')' en llamada"));
        }
        Ok(args)
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.next();
                    let prop = Self::tok_prop_name(self.next())
                        .ok_or_else(|| String::from("SyntaxError: identificador esperado tras '.'"))?;
                    expr = Expr::Member(Box::new(expr), prop);
                }
                Tok::QuestionDot => {
                    self.next();
                    if self.eat(&Tok::LBracket) {
                        let idx = self.parse_seq()?;
                        if !self.eat(&Tok::RBracket) {
                            return Err(String::from("SyntaxError: se esperaba ']'"));
                        }
                        expr = Expr::OptIndex(Box::new(expr), Box::new(idx));
                    } else if self.eat(&Tok::LParen) {
                        let args = self.parse_args()?;
                        expr = Expr::OptCall(Box::new(expr), args);
                    } else {
                        let prop = Self::tok_prop_name(self.next())
                            .ok_or_else(|| String::from("SyntaxError: identificador esperado tras '?.'"))?;
                        expr = Expr::OptMember(Box::new(expr), prop);
                    }
                }
                Tok::LBracket => {
                    self.next();
                    let idx = self.parse_seq()?;
                    if !self.eat(&Tok::RBracket) {
                        return Err(String::from("SyntaxError: se esperaba ']'"));
                    }
                    expr = Expr::Index(Box::new(expr), Box::new(idx));
                }
                Tok::LParen => {
                    self.next();
                    let args = self.parse_args()?;
                    expr = Expr::Call(Box::new(expr), args);
                }
                Tok::Template(_) => {
                    // tagged template: tag(strings, ...values)
                    let Tok::Template(parts) = self.next() else { break };
                    let mut strs = Vec::new();
                    let mut vals = Vec::new();
                    let mut last_lit = false;
                    for (is_expr, raw) in parts {
                        if is_expr {
                            if !last_lit {
                                strs.push(Expr::Val(JsVal::Str(String::new())));
                            }
                            let mut p = Parser::new(lex(&raw)?);
                            vals.push(p.parse_seq()?);
                            last_lit = false;
                        } else {
                            strs.push(Expr::Val(JsVal::Str(raw)));
                            last_lit = true;
                        }
                    }
                    if !last_lit {
                        strs.push(Expr::Val(JsVal::Str(String::new())));
                    }
                    let mut args = vec![Expr::Array(strs)];
                    args.extend(vals);
                    expr = Expr::Call(Box::new(expr), args);
                }
                Tok::PlusPlus => {
                    self.next();
                    expr = Expr::Update { target: Box::new(expr), inc: true, prefix: false };
                }
                Tok::MinusMinus => {
                    self.next();
                    expr = Expr::Update { target: Box::new(expr), inc: false, prefix: false };
                }
                Tok::Bang if matches!(self.peek_at(1), Tok::Dot | Tok::Semi | Tok::RParen | Tok::Comma | Tok::RBracket) => {
                    // TypeScript non-null assertion (in inline scripts compiled loosely)
                    self.next();
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_arrow_body(&mut self) -> Result<Vec<Stmt>, String> {
        if *self.peek() == Tok::LBrace {
            self.parse_block_stmts()
        } else {
            let e = self.parse_assign()?;
            Ok(vec![Stmt::Return(Some(e))])
        }
    }

    /// Tries to parse `(params) =>` at the current '(' ; restores the position on failure.
    fn try_arrow(&mut self, is_async: bool) -> Result<Option<Expr>, String> {
        let save = self.pos;
        let save_tmp = self.tmp;
        if let Ok((params, pro)) = self.parse_fn_params() {
            if *self.peek() == Tok::Arrow {
                self.next();
                let mut body = pro;
                body.extend(self.parse_arrow_body()?);
                return Ok(Some(Expr::FnExpr { name: None, params, body, arrow: true, is_async }));
            }
        }
        self.pos = save;
        self.tmp = save_tmp;
        Ok(None)
    }

    fn parse_class(&mut self) -> Result<Expr, String> {
        // `class` already consumed
        let name = match self.peek().clone() {
            Tok::Ident(n) if n != "extends" => {
                self.next();
                Some(n)
            }
            _ => None,
        };
        let parent = if matches!(self.peek(), Tok::Ident(ref s) if s == "extends") {
            self.next();
            Some(Box::new(self.parse_postfix()?))
        } else {
            None
        };
        if !self.eat(&Tok::LBrace) {
            return Err(String::from("SyntaxError: se esperaba '{' en class"));
        }
        let mut members = Vec::new();
        loop {
            self.eat_semi();
            if matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                break;
            }
            let name_like = |t: &Tok| !matches!(t, Tok::LParen | Tok::Assign | Tok::Semi | Tok::RBrace);
            let mut is_static = false;
            if matches!(self.peek(), Tok::Ident(ref s) if s == "static") && name_like(self.peek_at(1)) {
                self.next();
                is_static = true;
                if *self.peek() == Tok::LBrace {
                    let body = self.parse_block_stmts()?;
                    members.push(ClassMember {
                        name: String::from("__static_block"),
                        computed: None,
                        is_static: true,
                        kind: 4,
                        value: Some(Expr::FnExpr { name: None, params: Vec::new(), body, arrow: false, is_async: false }),
                    });
                    continue;
                }
            }
            let mut kind = 0u8;
            let mut is_async = false;
            if matches!(self.peek(), Tok::Ident(ref s) if s == "get" || s == "set") && name_like(self.peek_at(1)) {
                kind = if matches!(self.peek(), Tok::Ident(ref s) if s == "get") { 1 } else { 2 };
                self.next();
            } else if matches!(self.peek(), Tok::Ident(ref s) if s == "async") && name_like(self.peek_at(1)) {
                self.next();
                is_async = true;
            }
            self.eat(&Tok::Star);
            let (mname, computed) = if self.eat(&Tok::LBracket) {
                let e = self.parse_assign()?;
                self.eat(&Tok::RBracket);
                (String::new(), Some(e))
            } else {
                match self.next() {
                    Tok::Str(s) => (s, None),
                    Tok::Num(n) => (format_num(n), None),
                    other => (Self::tok_prop_name(other).ok_or_else(|| String::from("SyntaxError: miembro de clase inválido"))?, None),
                }
            };
            if *self.peek() == Tok::LParen {
                let (params, body) = self.parse_fn_rest()?;
                members.push(ClassMember {
                    name: mname,
                    computed,
                    is_static,
                    kind,
                    value: Some(Expr::FnExpr { name: None, params, body, arrow: false, is_async }),
                });
            } else {
                let value = if self.eat(&Tok::Assign) { Some(self.parse_assign()?) } else { None };
                self.eat_semi();
                members.push(ClassMember { name: mname, computed, is_static, kind: 3, value });
            }
        }
        if !self.eat(&Tok::RBrace) {
            return Err(String::from("SyntaxError: se esperaba '}' al cerrar class"));
        }
        Ok(Expr::Class { name, parent, members })
    }

    fn parse_object_literal(&mut self) -> Result<Expr, String> {
        // '{' consumed
        let mut fields = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            if self.eat(&Tok::Ellipsis) {
                fields.push(ObjField::Spread(self.parse_assign()?));
            } else {
                let mut kind = 0u8;
                let mut is_async = false;
                let next_is_key = |t: &Tok| !matches!(t, Tok::Colon | Tok::LParen | Tok::Comma | Tok::RBrace | Tok::Assign);
                if matches!(self.peek(), Tok::Ident(ref s) if s == "get" || s == "set") && next_is_key(self.peek_at(1)) {
                    kind = if matches!(self.peek(), Tok::Ident(ref s) if s == "get") { 1 } else { 2 };
                    self.next();
                } else if matches!(self.peek(), Tok::Ident(ref s) if s == "async") && next_is_key(self.peek_at(1)) {
                    self.next();
                    is_async = true;
                }
                self.eat(&Tok::Star);
                let (key, computed) = if self.eat(&Tok::LBracket) {
                    let e = self.parse_assign()?;
                    self.eat(&Tok::RBracket);
                    (String::new(), Some(e))
                } else {
                    match self.next() {
                        Tok::Str(k) => (k, None),
                        Tok::Num(n) => (format_num(n), None),
                        other => (Self::tok_prop_name(other).ok_or_else(|| String::from("SyntaxError: clave de objeto esperada"))?, None),
                    }
                };
                if *self.peek() == Tok::LParen {
                    let (params, body) = self.parse_fn_rest()?;
                    let f = Expr::FnExpr { name: Some(key.clone()), params, body, arrow: false, is_async };
                    fields.push(match (kind, computed) {
                        (1, _) => ObjField::Getter(key, f),
                        (2, _) => ObjField::Setter(key, f),
                        (_, Some(c)) => ObjField::Computed(c, f),
                        (_, None) => ObjField::Kv(key, f),
                    });
                } else if self.eat(&Tok::Colon) {
                    let v = self.parse_assign()?;
                    fields.push(match computed {
                        Some(c) => ObjField::Computed(c, v),
                        None => ObjField::Kv(key, v),
                    });
                } else if self.eat(&Tok::Assign) {
                    // shorthand with default (only meaningful as a pattern)
                    let d = self.parse_assign()?;
                    fields.push(ObjField::Kv(key.clone(), Expr::Assign(Box::new(Expr::Ident(key)), AssignOp::Set, Box::new(d))));
                } else {
                    fields.push(ObjField::Kv(key.clone(), Expr::Ident(key)));
                }
            }
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        if !self.eat(&Tok::RBrace) {
            return Err(String::from("SyntaxError: se esperaba '}'"));
        }
        Ok(Expr::ObjectEx(fields))
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Tok::Num(n) => Ok(Expr::Val(JsVal::Num(n))),
            Tok::Str(s) => Ok(Expr::Val(JsVal::Str(s))),
            Tok::KwTrue => Ok(Expr::Val(JsVal::Bool(true))),
            Tok::KwFalse => Ok(Expr::Val(JsVal::Bool(false))),
            Tok::KwNull => Ok(Expr::Val(JsVal::Null)),
            Tok::KwUndefined => Ok(Expr::Val(JsVal::Undefined)),
            Tok::Regex(p, f) => Ok(Expr::Regex(p, f)),
            Tok::Template(parts) => {
                let mut compiled = Vec::with_capacity(parts.len());
                for (is_expr, raw) in parts {
                    if is_expr {
                        let sub_toks = lex(&raw)?;
                        let mut p = Parser::new(sub_toks);
                        let e = p.parse_seq()?;
                        compiled.push((true, Some(e), String::new()));
                    } else {
                        compiled.push((false, None, raw));
                    }
                }
                Ok(Expr::Template(compiled))
            }
            Tok::Ident(s) => {
                if s == "async" {
                    match self.peek().clone() {
                        Tok::KwFunction => {
                            self.next();
                            self.eat(&Tok::Star);
                            let name = if let Tok::Ident(n) = self.peek().clone() {
                                self.next();
                                Some(n)
                            } else {
                                None
                            };
                            let (params, body) = self.parse_fn_rest()?;
                            return Ok(Expr::FnExpr { name, params, body, arrow: false, is_async: true });
                        }
                        Tok::LParen => {
                            if let Some(e) = self.try_arrow(true)? {
                                return Ok(e);
                            }
                        }
                        Tok::Ident(p) if *self.peek_at(1) == Tok::Arrow => {
                            self.next();
                            self.next();
                            let body = self.parse_arrow_body()?;
                            return Ok(Expr::FnExpr { name: None, params: vec![p], body, arrow: true, is_async: true });
                        }
                        _ => {}
                    }
                }
                if s == "new" {
                    if self.eat(&Tok::Dot) {
                        self.next(); // new.target
                        return Ok(Expr::Val(JsVal::Undefined));
                    }
                    let mut ctor = self.parse_primary()?;
                    loop {
                        match self.peek() {
                            Tok::Dot => {
                                self.next();
                                let prop = Self::tok_prop_name(self.next()).unwrap_or_default();
                                ctor = Expr::Member(Box::new(ctor), prop);
                            }
                            Tok::LBracket => {
                                self.next();
                                let idx = self.parse_seq()?;
                                self.eat(&Tok::RBracket);
                                ctor = Expr::Index(Box::new(ctor), Box::new(idx));
                            }
                            _ => break,
                        }
                    }
                    let args = if self.eat(&Tok::LParen) { self.parse_args()? } else { Vec::new() };
                    return Ok(Expr::New(Box::new(ctor), args));
                }
                if s == "class" {
                    return self.parse_class();
                }
                if s == "super" {
                    if self.eat(&Tok::LParen) {
                        let args = self.parse_args()?;
                        return Ok(Expr::SuperCall(args));
                    }
                    if self.eat(&Tok::Dot) {
                        let prop = Self::tok_prop_name(self.next()).unwrap_or_default();
                        return Ok(Expr::SuperMember(prop));
                    }
                    return Ok(Expr::Val(JsVal::Undefined));
                }
                if *self.peek() == Tok::Arrow {
                    self.next();
                    let body = self.parse_arrow_body()?;
                    Ok(Expr::FnExpr { name: None, params: vec![s], body, arrow: true, is_async: false })
                } else {
                    Ok(Expr::Ident(s))
                }
            }
            Tok::KwFunction => {
                self.eat(&Tok::Star);
                let name = if let Tok::Ident(n) = self.peek().clone() {
                    self.next();
                    Some(n)
                } else {
                    None
                };
                let (params, body) = self.parse_fn_rest()?;
                Ok(Expr::FnExpr { name, params, body, arrow: false, is_async: false })
            }
            Tok::LParen => {
                self.pos -= 1;
                if let Some(e) = self.try_arrow(false)? {
                    return Ok(e);
                }
                self.next(); // consume LParen
                let e = self.parse_seq()?;
                if !self.eat(&Tok::RParen) {
                    return Err(String::from("SyntaxError: se esperaba ')'"));
                }
                Ok(e)
            }
            Tok::LBracket => {
                let mut items = Vec::new();
                while !matches!(self.peek(), Tok::RBracket | Tok::Eof) {
                    if *self.peek() == Tok::Comma {
                        self.next();
                        items.push(Expr::Val(JsVal::Undefined));
                        continue;
                    }
                    if self.eat(&Tok::Ellipsis) {
                        items.push(Expr::Spread(Box::new(self.parse_assign()?)));
                    } else {
                        items.push(self.parse_assign()?);
                    }
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                if !self.eat(&Tok::RBracket) {
                    return Err(String::from("SyntaxError: se esperaba ']'"));
                }
                Ok(Expr::Array(items))
            }
            Tok::LBrace => self.parse_object_literal(),
            other => Err(format!("SyntaxError: token inesperado {:?}", other)),
        }
    }
}

// ───────────────────────────── Interpreter ─────────────────────────────

#[derive(Clone, Debug)]
enum Flow {
    Next(JsVal),
    Return(JsVal),
    Break,
    Continue,
}

#[derive(Debug)]
enum JsErr {
    Throw(JsVal),
    Fatal(String),
}

impl JsErr {
    fn into_string(self) -> String {
        match self {
            JsErr::Throw(v) => format!("Uncaught {}", v.to_js_string()),
            JsErr::Fatal(s) => s,
        }
    }
}

pub struct JsEngine {
    globals: BTreeMap<String, JsVal>,
    listeners: BTreeMap<String, Vec<JsVal>>,
    listener_types: BTreeSet<String>,
    ready_listeners: Vec<JsVal>,
    storage: BTreeMap<String, String>,
    logs: Vec<String>,
    alerts: Vec<String>,
    rng: u64,
    steps: usize,
    call_depth: usize,
    epoch_base: f64,
    timers: Vec<Timer>,
    next_timer: u32,
    raf_ids: Vec<u32>,
    prevented: bool,
    regex_cache: BTreeMap<String, Rc<JsRegex>>,
    expandos: BTreeMap<String, ObjMap>,
    max_steps: usize,
    await_depth: usize,
}

impl JsEngine {
    pub fn new() -> Self {
        Self {
            globals: BTreeMap::new(),
            listeners: BTreeMap::new(),
            listener_types: BTreeSet::new(),
            ready_listeners: Vec::new(),
            storage: BTreeMap::new(),
            logs: Vec::new(),
            alerts: Vec::new(),
            rng: 0x517C_C1B7_2722_0A95 ^ timer::uptime_ms().max(1),
            steps: 0,
            call_depth: 0,
            epoch_base: Self::rtc_epoch_ms(),
            timers: Vec::new(),
            next_timer: 0,
            raf_ids: Vec::new(),
            prevented: false,
            regex_cache: BTreeMap::new(),
            expandos: BTreeMap::new(),
            max_steps: MAX_STEPS,
            await_depth: 0,
        }
    }

    /// Execution budget (evaluation steps) per script run / callback.
    pub fn set_step_limit(&mut self, n: usize) {
        self.max_steps = n.max(1000);
    }

    /// Wall-clock epoch (ms) at uptime 0, from the RTC.
    fn rtc_epoch_ms() -> f64 {
        let dt = orbyt_kernel::rtc::read_datetime();
        let t = make_time(dt.year as f64, dt.month as f64 - 1.0, dt.day as f64, dt.hour as f64, dt.minute as f64, dt.second as f64, 0.0);
        t - timer::uptime_ms() as f64
    }

    pub fn reset(&mut self) {
        self.globals.clear();
        self.listeners.clear();
        self.listener_types.clear();
        self.ready_listeners.clear();
        self.logs.clear();
        self.alerts.clear();
        self.steps = 0;
        self.call_depth = 0;
        self.timers.clear();
        self.raf_ids.clear();
        self.expandos.clear();
        self.prevented = false;
    }

    pub fn fire_ready_events(&mut self, dom: &mut dyn JsDomHost) {
        on_js_stack(|| self.fire_ready_events_impl(dom))
    }

    fn fire_ready_events_impl(&mut self, dom: &mut dyn JsDomHost) {
        if self.ready_listeners.is_empty() {
            return;
        }
        let cbs = core::mem::take(&mut self.ready_listeners);
        self.steps = 0;
        self.call_depth = 0;
        let mut dom_slot = DomSlot(Some(dom));
        let mut scopes: Vec<ScopeFrame> = Vec::new();
        let mut evt = BTreeMap::new();
        evt.insert(String::from("type"), JsVal::Str(String::from("DOMContentLoaded")));
        let evt_val = JsVal::Object(Rc::new(RefCell::new(evt)));
        for cb in cbs {
            if let Err(e) = self.invoke_val(&cb, vec![evt_val.clone()], &mut scopes, &mut dom_slot) {
                self.push_log(format!("[Error] {}", e.into_string()));
            }
        }
    }

    pub fn fire_click(&mut self, id: &str, dom: &mut dyn JsDomHost) {
        self.dispatch_event(&[String::from(id)], "click", &[], dom);
    }

    pub fn get_global(&self, name: &str) -> JsVal {
        self.globals.get(name).cloned().unwrap_or(JsVal::Undefined)
    }

    pub fn has_global(&self, name: &str) -> bool {
        self.globals.contains_key(name)
    }

    pub fn set_global(&mut self, name: &str, val: JsVal) {
        self.globals.insert(String::from(name), val);
    }

    pub fn take_alert(&mut self) -> Option<String> {
        if self.alerts.is_empty() {
            None
        } else {
            Some(self.alerts.remove(0))
        }
    }

    pub fn logs(&self) -> &[String] {
        &self.logs
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }

    pub fn push_console(&mut self, msg: String) {
        self.push_log(msg);
    }

    fn next_rand(&mut self) -> f64 {
        let mut x = self.rng ^ timer::ticks();
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        ((x >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > 200 {
            self.logs.remove(0);
        }
    }

    fn tick_step(&mut self) -> Result<(), JsErr> {
        self.steps += 1;
        if self.steps > self.max_steps {
            Err(JsErr::Fatal(String::from("RangeError: límite de ejecución JavaKit excedido")))
        } else if self.steps & 63 == 0 && orbyt_kernel::memory::engine_low() {
            // Stop the script before it exhausts the system's memory.
            Err(JsErr::Fatal(String::from("RangeError: memoria insuficiente (el script usa demasiada memoria)")))
        } else {
            Ok(())
        }
    }

    pub fn eval(&mut self, code: &str) -> Result<JsVal, String> {
        self.eval_internal(code, None)
    }

    pub fn eval_with_dom(&mut self, code: &str, dom: &mut dyn JsDomHost) -> Result<JsVal, String> {
        self.eval_internal(code, Some(dom))
    }

    fn eval_internal(&mut self, code: &str, dom: Option<&mut dyn JsDomHost>) -> Result<JsVal, String> {
        on_js_stack(|| self.eval_internal_impl(code, dom))
    }

    fn eval_internal_impl(&mut self, code: &str, dom: Option<&mut dyn JsDomHost>) -> Result<JsVal, String> {
        let toks = lex(code)?;
        let stmts = Parser::new(toks).parse_program()?;
        self.steps = 0;
        self.call_depth = 0;
        let mut dom_slot = DomSlot(dom);
        let mut scopes: Vec<ScopeFrame> = Vec::new();
        self.hoist_fns(&stmts, &mut scopes);
        let mut last = JsVal::Undefined;
        for s in &stmts {
            match self.exec_stmt(s, &mut scopes, &mut dom_slot) {
                Ok(Flow::Next(v)) => last = v,
                Ok(Flow::Return(v)) => return Ok(v),
                Ok(Flow::Break | Flow::Continue) => {}
                Err(e) => return Err(e.into_string()),
            }
        }
        Ok(last)
    }

    pub fn call_fn(&mut self, name: &str, args: Vec<JsVal>) -> Result<JsVal, String> {
        on_js_stack(|| self.call_fn_impl(name, args))
    }

    fn call_fn_impl(&mut self, name: &str, args: Vec<JsVal>) -> Result<JsVal, String> {
        self.steps = 0;
        self.call_depth = 0;
        let fn_val = self.get_global(name);
        let mut dom_slot = DomSlot(None);
        let mut scopes: Vec<ScopeFrame> = Vec::new();
        self.invoke_val(&fn_val, args, &mut scopes, &mut dom_slot)
            .map_err(|e| e.into_string())
    }

    fn hoist_fns(&mut self, stmts: &[Stmt], scopes: &mut [ScopeFrame]) {
        for s in stmts {
            if let Stmt::FnDecl { name, params, body, is_async } = s {
                let f = self.mk_func(Some(name.clone()), params, body, scopes, false, *is_async);
                self.define_var(scopes, name, f);
            }
        }
    }

    fn define_var(&mut self, scopes: &mut [ScopeFrame], name: &str, val: JsVal) {
        if let Some(top) = scopes.last() {
            top.borrow_mut().insert(String::from(name), val);
        } else {
            self.globals.insert(String::from(name), val);
        }
    }

    fn read_var(&self, scopes: &[ScopeFrame], name: &str) -> JsVal {
        self.read_ident(scopes, name)
    }

    fn write_var(&mut self, scopes: &mut [ScopeFrame], name: &str, val: JsVal) {
        for frame in scopes.iter().rev() {
            let mut m = frame.borrow_mut();
            if m.contains_key(name) {
                m.insert(String::from(name), val);
                return;
            }
        }
        self.globals.insert(String::from(name), val);
    }

    fn exec_block_stmts(
        &mut self,
        stmts: &[Stmt],
        scopes: &mut Vec<ScopeFrame>,
        dom: &mut DomSlot<'_>,
    ) -> Result<Flow, JsErr> {
        scopes.push(Rc::new(RefCell::new(BTreeMap::new())));
        self.hoist_fns(stmts, scopes);
        let mut last = JsVal::Undefined;
        for s in stmts {
            match self.exec_stmt(s, scopes, dom) {
                Ok(Flow::Next(v)) => last = v,
                Ok(flow @ (Flow::Return(_) | Flow::Break | Flow::Continue)) => {
                    scopes.pop();
                    return Ok(flow);
                }
                Err(e) => {
                    scopes.pop();
                    return Err(e);
                }
            }
        }
        scopes.pop();
        Ok(Flow::Next(last))
    }

    fn exec_stmt(
        &mut self,
        stmt: &Stmt,
        scopes: &mut Vec<ScopeFrame>,
        dom: &mut DomSlot<'_>,
    ) -> Result<Flow, JsErr> {
        self.tick_step()?;
        if orbyt_kernel::stackguard::engine_low() {
            return Err(JsErr::Throw(self.make_error("RangeError", "Maximum call stack size exceeded")));
        }
        match stmt {
            Stmt::Empty => Ok(Flow::Next(JsVal::Undefined)),
            Stmt::Block(stmts) => self.exec_block_stmts(stmts, scopes, dom),
            Stmt::VarDecl { name, init } => {
                let v = match init {
                    Some(e) => self.eval_expr(e, scopes, dom)?,
                    None => JsVal::Undefined,
                };
                self.define_var(scopes, name, v);
                Ok(Flow::Next(JsVal::Undefined))
            }
            Stmt::MultiVar(decls) => {
                for (name, init) in decls {
                    let v = match init {
                        Some(e) => self.eval_expr(e, scopes, dom)?,
                        None => JsVal::Undefined,
                    };
                    self.define_var(scopes, name, v);
                }
                Ok(Flow::Next(JsVal::Undefined))
            }
            Stmt::FnDecl { .. } => Ok(Flow::Next(JsVal::Undefined)),
            Stmt::If { cond, then_b, else_b } => {
                let c = self.eval_expr(cond, scopes, dom)?;
                if c.is_truthy() {
                    self.exec_stmt(then_b, scopes, dom)
                } else if let Some(eb) = else_b {
                    self.exec_stmt(eb, scopes, dom)
                } else {
                    Ok(Flow::Next(JsVal::Undefined))
                }
            }
            Stmt::While { cond, body } => {
                let mut last = JsVal::Undefined;
                while self.eval_expr(cond, scopes, dom)?.is_truthy() {
                    self.tick_step()?;
                    match self.exec_stmt(body, scopes, dom)? {
                        Flow::Next(v) => last = v,
                        Flow::Break => break,
                        Flow::Continue => continue,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::Next(last))
            }
            Stmt::For { init, cond, post, body } => {
                scopes.push(Rc::new(RefCell::new(BTreeMap::new())));
                if let Some(i_stmt) = init {
                    if let Err(e) = self.exec_stmt(i_stmt, scopes, dom) {
                        scopes.pop();
                        return Err(e);
                    }
                }
                let mut last = JsVal::Undefined;
                loop {
                    if let Err(e) = self.tick_step() {
                        scopes.pop();
                        return Err(e);
                    }
                    if let Some(c_expr) = cond {
                        match self.eval_expr(c_expr, scopes, dom) {
                            Ok(v) if !v.is_truthy() => break,
                            Ok(_) => {}
                            Err(e) => {
                                scopes.pop();
                                return Err(e);
                            }
                        }
                    }
                    match self.exec_stmt(body, scopes, dom) {
                        Ok(Flow::Next(v)) => last = v,
                        Ok(Flow::Break) => break,
                        Ok(Flow::Continue) => {}
                        Ok(Flow::Return(v)) => {
                            scopes.pop();
                            return Ok(Flow::Return(v));
                        }
                        Err(e) => {
                            scopes.pop();
                            return Err(e);
                        }
                    }
                    // fresh binding per iteration (closures capture each `let i`)
                    if let Some(top) = scopes.last_mut() {
                        let copy = top.borrow().clone();
                        *top = Rc::new(RefCell::new(copy));
                    }
                    if let Some(p_expr) = post {
                        if let Err(e) = self.eval_expr(p_expr, scopes, dom) {
                            scopes.pop();
                            return Err(e);
                        }
                    }
                }
                scopes.pop();
                Ok(Flow::Next(last))
            }
            Stmt::ForOf { name, iter, body } => {
                let iv = self.eval_expr(iter, scopes, dom)?;
                let items: Vec<JsVal> = self.iter_values(&iv);
                scopes.push(Rc::new(RefCell::new(BTreeMap::new())));
                let mut last = JsVal::Undefined;
                for item in items {
                    if let Err(e) = self.tick_step() {
                        scopes.pop();
                        return Err(e);
                    }
                    self.define_var(scopes, name, item);
                    match self.exec_stmt(body, scopes, dom) {
                        Ok(Flow::Next(v)) => last = v,
                        Ok(Flow::Break) => break,
                        Ok(Flow::Continue) => continue,
                        Ok(Flow::Return(v)) => {
                            scopes.pop();
                            return Ok(Flow::Return(v));
                        }
                        Err(e) => {
                            scopes.pop();
                            return Err(e);
                        }
                    }
                }
                scopes.pop();
                Ok(Flow::Next(last))
            }
            Stmt::Return(opt_e) => {
                let v = match opt_e {
                    Some(e) => self.eval_expr(e, scopes, dom)?,
                    None => JsVal::Undefined,
                };
                Ok(Flow::Return(v))
            }
            Stmt::Break => Ok(Flow::Break),
            Stmt::Continue => Ok(Flow::Continue),
            Stmt::Try { body, catch_var, catch_body, finally_body } => {
                let mut res = match self.exec_block_stmts(body, scopes, dom) {
                    Ok(flow) => Ok(flow),
                    Err(JsErr::Throw(val)) => {
                        if catch_body.is_empty() && finally_body.is_some() {
                            Err(JsErr::Throw(val))
                        } else {
                            scopes.push(Rc::new(RefCell::new(BTreeMap::new())));
                            if let Some(cv) = catch_var {
                                self.define_var(scopes, cv, val);
                            }
                            let cr = self.exec_block_stmts(catch_body, scopes, dom);
                            scopes.pop();
                            cr
                        }
                    }
                    Err(fatal @ JsErr::Fatal(_)) => Err(fatal),
                };
                if let Some(fb) = finally_body {
                    if let Err(fe) = self.exec_block_stmts(fb, scopes, dom) {
                        res = Err(fe);
                    }
                }
                res
            }
            Stmt::Throw(e) => {
                let v = self.eval_expr(e, scopes, dom)?;
                Err(JsErr::Throw(v))
            }
            Stmt::DoWhile { body, cond } => {
                let mut last = JsVal::Undefined;
                loop {
                    self.tick_step()?;
                    match self.exec_stmt(body, scopes, dom)? {
                        Flow::Next(v) => last = v,
                        Flow::Break => break,
                        Flow::Continue => {}
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                    if !self.eval_expr(cond, scopes, dom)?.is_truthy() {
                        break;
                    }
                }
                Ok(Flow::Next(last))
            }
            Stmt::Switch { disc, cases } => {
                let d_val = self.eval_expr(disc, scopes, dom)?;
                let mut match_idx: Option<usize> = None;
                let mut default_idx: Option<usize> = None;
                for (i, (test_opt, _)) in cases.iter().enumerate() {
                    if let Some(te) = test_opt {
                        let tv = self.eval_expr(te, scopes, dom)?;
                        if tv.strict_eq(&d_val) {
                            match_idx = Some(i);
                            break;
                        }
                    } else if default_idx.is_none() {
                        default_idx = Some(i);
                    }
                }
                let start = match_idx.or(default_idx);
                let mut last = JsVal::Undefined;
                if let Some(si) = start {
                    'sw: for (_, c_stmts) in &cases[si..] {
                        for cs in c_stmts {
                            match self.exec_stmt(cs, scopes, dom)? {
                                Flow::Next(v) => last = v,
                                Flow::Break => break 'sw,
                                Flow::Continue => return Ok(Flow::Continue),
                                Flow::Return(v) => return Ok(Flow::Return(v)),
                            }
                        }
                    }
                }
                Ok(Flow::Next(last))
            }
            Stmt::Expr(e) => {
                let v = self.eval_expr(e, scopes, dom)?;
                Ok(Flow::Next(v))
            }
        }
    }

    fn try_builtin_fn(&mut self, name: &str, args: &[JsVal]) -> Result<Option<JsVal>, JsErr> {
        let first = args.first().cloned().unwrap_or(JsVal::Undefined);
        match name {
            "alert" => {
                let msg = if args.is_empty() {
                    String::from("")
                } else {
                    first.to_js_string()
                };
                self.push_log(format!("[alert] {}", msg));
                self.alerts.push(msg);
                Ok(Some(JsVal::Undefined))
            }
            "parseInt" => {
                let radix = args.get(1).map(|v| v.to_num() as i64);
                Ok(Some(JsVal::Num(parse_js_int(&first.to_js_string(), radix))))
            }
            "parseFloat" => Ok(Some(JsVal::Num(parse_js_float(&first.to_js_string())))),
            "Number" => Ok(Some(JsVal::Num(if args.is_empty() { 0.0 } else { first.to_num() }))),
            "String" => Ok(Some(JsVal::Str(if args.is_empty() {
                String::new()
            } else {
                first.to_js_string()
            }))),
            "Boolean" => Ok(Some(JsVal::Bool(first.is_truthy()))),
            "isNaN" => Ok(Some(JsVal::Bool(first.to_num().is_nan()))),
            "encodeURIComponent" => Ok(Some(JsVal::Str(encode_uri_component(&first.to_js_string())))),
            "decodeURIComponent" => Ok(Some(JsVal::Str(decode_uri_component(&first.to_js_string())))),
            _ => Ok(None),
        }
    }

    fn try_namespace_call(
        &mut self,
        ns: &str,
        method: &str,
        args: &[JsVal],
        dom: &mut DomSlot<'_>,
    ) -> Result<Option<JsVal>, JsErr> {
        match ns {
            "console" => match method {
                "log" | "info" | "warn" | "error" => {
                    let msg = args
                        .iter()
                        .map(|a| a.to_js_string())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let prefixed = match method {
                        "warn" => format!("[warn] {}", msg),
                        "error" => format!("[error] {}", msg),
                        _ => msg,
                    };
                    self.push_log(prefixed);
                    Ok(Some(JsVal::Undefined))
                }
                "clear" => {
                    self.logs.clear();
                    Ok(Some(JsVal::Undefined))
                }
                _ => Ok(Some(JsVal::Undefined)),
            },
            "Math" => {
                let a = args.first().map(|v| v.to_num()).unwrap_or(f64::NAN);
                let b = args.get(1).map(|v| v.to_num()).unwrap_or(f64::NAN);
                let v = match method {
                    "abs" => js_abs(a),
                    "floor" => js_floor(a),
                    "ceil" => js_ceil(a),
                    "round" => js_round(a),
                    "trunc" => js_trunc(a),
                    "sqrt" => js_sqrt(a),
                    "pow" => js_pow(a, b),
                    "sign" => {
                        if a.is_nan() || a == 0.0 {
                            a
                        } else if a > 0.0 {
                            1.0
                        } else {
                            -1.0
                        }
                    }
                    "min" => {
                        if args.is_empty() {
                            f64::INFINITY
                        } else {
                            args.iter().fold(f64::INFINITY, |m, x| {
                                let n = x.to_num();
                                if m.is_nan() || n.is_nan() {
                                    f64::NAN
                                } else if n < m {
                                    n
                                } else {
                                    m
                                }
                            })
                        }
                    }
                    "max" => {
                        if args.is_empty() {
                            f64::NEG_INFINITY
                        } else {
                            args.iter().fold(f64::NEG_INFINITY, |m, x| {
                                let n = x.to_num();
                                if m.is_nan() || n.is_nan() {
                                    f64::NAN
                                } else if n > m {
                                    n
                                } else {
                                    m
                                }
                            })
                        }
                    }
                    "random" => self.next_rand(),
                    _ => return Ok(None),
                };
                Ok(Some(JsVal::Num(v)))
            }
            "Number" => match method {
                "isFinite" => Ok(Some(JsVal::Bool(matches!(args.first(), Some(JsVal::Num(n)) if n.is_finite())))),
                "isInteger" => Ok(Some(JsVal::Bool(matches!(args.first(), Some(JsVal::Num(n)) if n.is_finite() && js_floor(*n) == *n)))),
                "isNaN" => Ok(Some(JsVal::Bool(matches!(args.first(), Some(JsVal::Num(n)) if n.is_nan())))),
                _ => Ok(None),
            },
            "String" if method == "fromCharCode" => {
                let mut out = String::new();
                for a in args {
                    if let Some(ch) = char::from_u32(a.to_num().max(0.0) as u32) {
                        out.push(ch);
                    }
                }
                Ok(Some(JsVal::Str(out)))
            }
            "Date" if method == "now" => Ok(Some(JsVal::Num(timer::uptime_ms() as f64))),
            "crypto" if method == "randomUUID" => {
                let r1 = (self.next_rand() * 4294967296.0) as u32;
                let r2 = (self.next_rand() * 65536.0) as u16;
                let r3 = ((self.next_rand() * 4096.0) as u16) | 0x4000;
                let r4 = ((self.next_rand() * 16384.0) as u16) | 0x8000;
                let r5 = (self.next_rand() * 281474976710656.0) as u64;
                Ok(Some(JsVal::Str(format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", r1, r2, r3, r4, r5))))
            }
            "Promise" => match method {
                "resolve" => Ok(Some(args.first().cloned().unwrap_or(JsVal::Undefined))),
                "reject" => {
                    let mut p = BTreeMap::new();
                    p.insert(String::from("__promise_rejected"), JsVal::Bool(true));
                    Ok(Some(JsVal::Object(Rc::new(RefCell::new(p)))))
                }
                "all" => Ok(Some(args.first().cloned().unwrap_or_else(|| JsVal::Array(Rc::new(RefCell::new(Vec::new())))))),
                _ => Ok(None),
            },
            "JSON" if method == "stringify" => {
                let v = args.first().cloned().unwrap_or(JsVal::Undefined);
                Ok(Some(JsVal::Str(json_stringify(&v, 0))))
            }
            "JSON" if method == "parse" => {
                let s = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                match json_parse(&s) {
                    Ok(v) => Ok(Some(v)),
                    Err(e) => Err(JsErr::Throw(JsVal::Str(e))),
                }
            }
            "Object" => match method {
                "keys" => {
                    let out = match args.first() {
                        Some(JsVal::Object(map)) => map.borrow().keys().cloned().map(JsVal::Str).collect(),
                        Some(JsVal::Array(arr)) => (0..arr.borrow().len()).map(|i| JsVal::Str(format!("{}", i))).collect(),
                        _ => Vec::new(),
                    };
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(out)))))
                }
                "values" => {
                    let out = match args.first() {
                        Some(JsVal::Object(map)) => map.borrow().values().cloned().collect(),
                        Some(JsVal::Array(arr)) => arr.borrow().clone(),
                        _ => Vec::new(),
                    };
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(out)))))
                }
                "entries" => {
                    let out = match args.first() {
                        Some(JsVal::Object(map)) => map
                            .borrow()
                            .iter()
                            .map(|(k, v)| JsVal::Array(Rc::new(RefCell::new(vec![JsVal::Str(k.clone()), v.clone()]))))
                            .collect(),
                        _ => Vec::new(),
                    };
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(out)))))
                }
                "assign" => {
                    let target = args.first().cloned().unwrap_or_else(|| JsVal::Object(Rc::new(RefCell::new(BTreeMap::new()))));
                    if let JsVal::Object(tmap) = &target {
                        let mut tm = tmap.borrow_mut();
                        for src in args.iter().skip(1) {
                            if let JsVal::Object(smap) = src {
                                for (k, v) in smap.borrow().iter() {
                                    tm.insert(k.clone(), v.clone());
                                }
                            }
                        }
                    }
                    Ok(Some(target))
                }
                "freeze" => Ok(Some(args.first().cloned().unwrap_or(JsVal::Undefined))),
                _ => Ok(None),
            },
            "Array" => match method {
                "isArray" => Ok(Some(JsVal::Bool(matches!(args.first(), Some(JsVal::Array(_)))))),
                "from" => {
                    let out = match args.first() {
                        Some(JsVal::Array(arr)) => arr.borrow().clone(),
                        Some(JsVal::Str(s)) => s.chars().map(|c| JsVal::Str(c.to_string())).collect(),
                        _ => Vec::new(),
                    };
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(out)))))
                }
                _ => Ok(None),
            },
            "location" => match method {
                "assign" | "replace" => {
                    let u = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    if let Some(d) = dom.borrow() {
                        d.request_navigate(u);
                    }
                    Ok(Some(JsVal::Undefined))
                }
                _ => Ok(None),
            },
            "localStorage" | "sessionStorage" => match method {
                "getItem" => {
                    let k = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    Ok(Some(
                        self.storage
                            .get(&k)
                            .cloned()
                            .map(JsVal::Str)
                            .unwrap_or(JsVal::Null),
                    ))
                }
                "setItem" => {
                    let k = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let v = args.get(1).map(|v| v.to_js_string()).unwrap_or_default();
                    self.storage.insert(k, v);
                    Ok(Some(JsVal::Undefined))
                }
                "removeItem" => {
                    let k = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    self.storage.remove(&k);
                    Ok(Some(JsVal::Undefined))
                }
                "clear" => {
                    self.storage.clear();
                    Ok(Some(JsVal::Undefined))
                }
                _ => Ok(Some(JsVal::Null)),
            },
            "window" => match method {
                "addEventListener" => {
                    let ev = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    if ev == "load" || ev == "DOMContentLoaded" {
                        if let Some(cb) = args.get(1).cloned() {
                            self.ready_listeners.push(cb);
                        }
                    }
                    Ok(Some(JsVal::Undefined))
                }
                "matchMedia" => {
                    let mut m = BTreeMap::new();
                    m.insert(String::from("matches"), JsVal::Bool(true));
                    Ok(Some(JsVal::Object(Rc::new(RefCell::new(m)))))
                }
                "scrollTo" | "scrollBy" => Ok(Some(JsVal::Undefined)),
                _ => Ok(None),
            },
            "document" => match method {
                "addEventListener" => {
                    let ev = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    if ev == "DOMContentLoaded" || ev == "load" {
                        if let Some(cb) = args.get(1).cloned() {
                            self.ready_listeners.push(cb);
                        }
                    }
                    Ok(Some(JsVal::Undefined))
                }
                "getElementById" => {
                    let id = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let found = dom.borrow().map(|d| d.has_element(&id)).unwrap_or(false);
                    Ok(Some(if found { JsVal::DomElem(id) } else { JsVal::Null }))
                }
                "querySelector" => {
                    let sel = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let hit = dom.borrow().and_then(|d| d.query_selector(&sel));
                    Ok(Some(hit.map(JsVal::DomElem).unwrap_or(JsVal::Null)))
                }
                "querySelectorAll" => {
                    let sel = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let hits = dom
                        .borrow()
                        .map(|d| d.query_selector_all(&sel))
                        .unwrap_or_default();
                    let elems = hits.into_iter().map(JsVal::DomElem).collect();
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(elems)))))
                }
                "getElementsByClassName" => {
                    let cls = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let sel = format!(".{}", cls.trim().trim_start_matches('.'));
                    let hits = dom
                        .borrow()
                        .map(|d| d.query_selector_all(&sel))
                        .unwrap_or_default();
                    let elems = hits.into_iter().map(JsVal::DomElem).collect();
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(elems)))))
                }
                "getElementsByTagName" => {
                    let tag = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let hits = dom
                        .borrow()
                        .map(|d| d.query_selector_all(&tag))
                        .unwrap_or_default();
                    let elems = hits.into_iter().map(JsVal::DomElem).collect();
                    Ok(Some(JsVal::Array(Rc::new(RefCell::new(elems)))))
                }
                "createTextNode" => {
                    let txt = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let mut map = BTreeMap::new();
                    map.insert(String::from("tagName"), JsVal::Str(String::from("span")));
                    map.insert(String::from("textContent"), JsVal::Str(txt));
                    Ok(Some(JsVal::Object(Rc::new(RefCell::new(map)))))
                }
                "createElement" => {
                    let tag = args.first().map(|v| v.to_js_string()).unwrap_or_else(|| String::from("div"));
                    let mut map = BTreeMap::new();
                    map.insert(String::from("tagName"), JsVal::Str(tag));
                    map.insert(String::from("textContent"), JsVal::Str(String::new()));
                    map.insert(String::from("innerHTML"), JsVal::Str(String::new()));
                    Ok(Some(JsVal::Object(Rc::new(RefCell::new(map)))))
                }
                "write" => {
                    let html = args.iter().map(|a| a.to_js_string()).collect::<Vec<_>>().join("");
                    if let Some(d) = dom.borrow() {
                        d.write_html(html);
                    }
                    Ok(Some(JsVal::Undefined))
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    fn call_method_old(
        &mut self,
        recv: JsVal,
        method: &str,
        args: Vec<JsVal>,
        scopes: &mut Vec<ScopeFrame>,
        dom: &mut DomSlot<'_>,
    ) -> Result<JsVal, JsErr> {
        match recv {
            JsVal::Str(s) => Ok(match method {
                "toUpperCase" => JsVal::Str(s.to_uppercase()),
                "toLowerCase" => JsVal::Str(s.to_lowercase()),
                "trim" => JsVal::Str(String::from(s.trim())),
                "trimStart" => JsVal::Str(String::from(s.trim_start())),
                "trimEnd" => JsVal::Str(String::from(s.trim_end())),
                "replaceAll" => {
                    let from = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let to = args.get(1).map(|v| v.to_js_string()).unwrap_or_default();
                    JsVal::Str(if from.is_empty() { s } else { s.replace(&from, &to) })
                }
                "charCodeAt" => {
                    let idx = args.first().map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                    JsVal::Num(s.chars().nth(idx).map(|c| c as u32 as f64).unwrap_or(f64::NAN))
                }
                "padStart" => {
                    let target = args.first().map(|v| v.to_num().max(0.0).min(512.0) as usize).unwrap_or(0);
                    let fill = args.get(1).map(|v| v.to_js_string()).filter(|f| !f.is_empty()).unwrap_or_else(|| String::from(" "));
                    let cur = s.chars().count();
                    if cur >= target {
                        JsVal::Str(s)
                    } else {
                        let mut pad = String::new();
                        let fc: Vec<char> = fill.chars().collect();
                        for idx in 0..(target - cur) {
                            pad.push(fc[idx % fc.len()]);
                        }
                        pad.push_str(&s);
                        JsVal::Str(pad)
                    }
                }
                "padEnd" => {
                    let target = args.first().map(|v| v.to_num().max(0.0).min(512.0) as usize).unwrap_or(0);
                    let fill = args.get(1).map(|v| v.to_js_string()).filter(|f| !f.is_empty()).unwrap_or_else(|| String::from(" "));
                    let mut out = s;
                    let fc: Vec<char> = fill.chars().collect();
                    let mut idx = 0usize;
                    while out.chars().count() < target {
                        out.push(fc[idx % fc.len()]);
                        idx += 1;
                    }
                    JsVal::Str(out)
                }
                "includes" => {
                    let sub = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    JsVal::Bool(s.contains(&sub))
                }
                "indexOf" => {
                    let sub = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let pos = s.find(&sub).map(|b| s[..b].chars().count() as f64).unwrap_or(-1.0);
                    JsVal::Num(pos)
                }
                "startsWith" => {
                    let p = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    JsVal::Bool(s.starts_with(&p))
                }
                "endsWith" => {
                    let p = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    JsVal::Bool(s.ends_with(&p))
                }
                "charAt" => {
                    let i = args.first().map(|v| v.to_num() as usize).unwrap_or(0);
                    JsVal::Str(s.chars().nth(i).map(|c| c.to_string()).unwrap_or_default())
                }
                "repeat" => {
                    let n = args.first().map(|v| v.to_num().max(0.0).min(1000.0) as usize).unwrap_or(0);
                    JsVal::Str(s.repeat(n))
                }
                "replace" => {
                    let from = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let to = args.get(1).map(|v| v.to_js_string()).unwrap_or_default();
                    JsVal::Str(s.replacen(&from, &to, 1))
                }
                "split" => {
                    let sep = args.first().map(|v| v.to_js_string());
                    let items = match sep {
                        None => vec![JsVal::Str(s)],
                        Some(ref sp) if sp.is_empty() => s.chars().map(|c| JsVal::Str(c.to_string())).collect(),
                        Some(ref sp) => s.split(sp.as_str()).map(|p| JsVal::Str(String::from(p))).collect(),
                    };
                    JsVal::Array(Rc::new(RefCell::new(items)))
                }
                "slice" | "substring" => {
                    let chars: Vec<char> = s.chars().collect();
                    let len = chars.len() as isize;
                    let norm_idx = |n: f64, def: isize| -> isize {
                        if n.is_nan() {
                            def
                        } else {
                            let i = n as isize;
                            let res = if i < 0 { len + i } else { i };
                            res.clamp(0, (len).max(0))
                        }
                    };
                    let start = args.first().map(|v| norm_idx(v.to_num(), 0)).unwrap_or(0) as usize;
                    let end = args.get(1).map(|v| norm_idx(v.to_num(), len)).unwrap_or(len) as usize;
                    let res: String = if start < end { chars[start..end].iter().collect() } else { String::new() };
                    JsVal::Str(res)
                }
                _ => {
                    return Err(JsErr::Throw(JsVal::Str(format!(
                        "TypeError: String.{} no es una función",
                        method
                    ))));
                }
            }),
            JsVal::Array(arr) => match method {
                "push" => {
                    let mut v = arr.borrow_mut();
                    for a in args {
                        v.push(a);
                    }
                    Ok(JsVal::Num(v.len() as f64))
                }
                "pop" => Ok(arr.borrow_mut().pop().unwrap_or(JsVal::Undefined)),
                "shift" => {
                    let mut v = arr.borrow_mut();
                    Ok(if v.is_empty() { JsVal::Undefined } else { v.remove(0) })
                }
                "unshift" => {
                    let mut v = arr.borrow_mut();
                    for (idx, a) in args.into_iter().enumerate() {
                        v.insert(idx, a);
                    }
                    Ok(JsVal::Num(v.len() as f64))
                }
                "sort" => {
                    if let Some(cmp) = args.first().cloned().filter(|v| matches!(v, JsVal::Func(_))) {
                        let mut items = arr.borrow().clone();
                        let n = items.len();
                        for i in 0..n {
                            for j in 0..n.saturating_sub(1 + i) {
                                let ord = self
                                    .invoke_val(&cmp, vec![items[j].clone(), items[j + 1].clone()], scopes, dom)?
                                    .to_num();
                                if ord > 0.0 {
                                    items.swap(j, j + 1);
                                }
                            }
                        }
                        *arr.borrow_mut() = items;
                    } else {
                        arr.borrow_mut().sort_by(|a, b| a.to_js_string().cmp(&b.to_js_string()));
                    }
                    Ok(JsVal::Array(arr))
                }
                "join" => {
                    let sep = args.first().map(|v| v.to_js_string()).unwrap_or_else(|| String::from(","));
                    let parts: Vec<String> = arr
                        .borrow()
                        .iter()
                        .map(|x| match x {
                            JsVal::Undefined | JsVal::Null => String::new(),
                            other => other.to_js_string(),
                        })
                        .collect();
                    Ok(JsVal::Str(parts.join(&sep)))
                }
                "includes" => {
                    let want = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let hit = arr.borrow().iter().any(|x| x.strict_eq(&want));
                    Ok(JsVal::Bool(hit))
                }
                "indexOf" => {
                    let want = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let pos = arr
                        .borrow()
                        .iter()
                        .position(|x| x.strict_eq(&want))
                        .map(|i| i as f64)
                        .unwrap_or(-1.0);
                    Ok(JsVal::Num(pos))
                }
                "reverse" => {
                    arr.borrow_mut().reverse();
                    Ok(JsVal::Array(arr))
                }
                "at" => {
                    let snap = arr.borrow();
                    let len = snap.len() as isize;
                    let idx = args.first().map(|v| v.to_num() as isize).unwrap_or(0);
                    let pos = if idx < 0 { len + idx } else { idx };
                    if pos >= 0 && (pos as usize) < snap.len() {
                        Ok(snap[pos as usize].clone())
                    } else {
                        Ok(JsVal::Undefined)
                    }
                }
                "flat" => {
                    let mut out = Vec::new();
                    for item in arr.borrow().iter() {
                        if let JsVal::Array(inner) = item {
                            out.extend(inner.borrow().iter().cloned());
                        } else {
                            out.push(item.clone());
                        }
                    }
                    Ok(JsVal::Array(Rc::new(RefCell::new(out))))
                }
                "slice" => {
                    let snap = arr.borrow().clone();
                    let len = snap.len() as isize;
                    let norm_idx = |n: f64, def: isize| -> isize {
                        if n.is_nan() {
                            def
                        } else {
                            let i = n as isize;
                            let r = if i < 0 { len + i } else { i };
                            r.clamp(0, (len).max(0))
                        }
                    };
                    let start = args.first().map(|v| norm_idx(v.to_num(), 0)).unwrap_or(0) as usize;
                    let end = args.get(1).map(|v| norm_idx(v.to_num(), len)).unwrap_or(len) as usize;
                    let out = if start < end { snap[start..end].to_vec() } else { Vec::new() };
                    Ok(JsVal::Array(Rc::new(RefCell::new(out))))
                }
                "concat" => {
                    let mut out = arr.borrow().clone();
                    for a in args {
                        match a {
                            JsVal::Array(other) => out.extend(other.borrow().iter().cloned()),
                            other => out.push(other),
                        }
                    }
                    Ok(JsVal::Array(Rc::new(RefCell::new(out))))
                }
                "map" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    let mut out = Vec::with_capacity(snap.len());
                    for (i, item) in snap.into_iter().enumerate() {
                        let r = self.invoke_val(&cb, vec![item, JsVal::Num(i as f64), JsVal::Array(arr.clone())], scopes, dom)?;
                        out.push(r);
                    }
                    Ok(JsVal::Array(Rc::new(RefCell::new(out))))
                }
                "filter" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    let mut out = Vec::new();
                    for (i, item) in snap.into_iter().enumerate() {
                        let r = self.invoke_val(&cb, vec![item.clone(), JsVal::Num(i as f64), JsVal::Array(arr.clone())], scopes, dom)?;
                        if r.is_truthy() {
                            out.push(item);
                        }
                    }
                    Ok(JsVal::Array(Rc::new(RefCell::new(out))))
                }
                "find" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    for (i, item) in snap.into_iter().enumerate() {
                        let r = self.invoke_val(&cb, vec![item.clone(), JsVal::Num(i as f64), JsVal::Array(arr.clone())], scopes, dom)?;
                        if r.is_truthy() {
                            return Ok(item);
                        }
                    }
                    Ok(JsVal::Undefined)
                }
                "some" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    for (i, item) in snap.into_iter().enumerate() {
                        if self.invoke_val(&cb, vec![item, JsVal::Num(i as f64), JsVal::Array(arr.clone())], scopes, dom)?.is_truthy() {
                            return Ok(JsVal::Bool(true));
                        }
                    }
                    Ok(JsVal::Bool(false))
                }
                "every" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    for (i, item) in snap.into_iter().enumerate() {
                        if !self.invoke_val(&cb, vec![item, JsVal::Num(i as f64), JsVal::Array(arr.clone())], scopes, dom)?.is_truthy() {
                            return Ok(JsVal::Bool(false));
                        }
                    }
                    Ok(JsVal::Bool(true))
                }
                "forEach" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    for (i, item) in snap.into_iter().enumerate() {
                        self.invoke_val(&cb, vec![item, JsVal::Num(i as f64), JsVal::Array(arr.clone())], scopes, dom)?;
                    }
                    Ok(JsVal::Undefined)
                }
                "reduce" => {
                    let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
                    let snap = arr.borrow().clone();
                    let (mut acc, start_idx) = if let Some(init) = args.get(1) {
                        (init.clone(), 0usize)
                    } else if let Some(first) = snap.first() {
                        (first.clone(), 1usize)
                    } else {
                        return Err(JsErr::Throw(JsVal::Str(String::from(
                            "TypeError: reduce en array vacío sin valor inicial",
                        ))));
                    };
                    for i in start_idx..snap.len() {
                        acc = self.invoke_val(
                            &cb,
                            vec![acc, snap[i].clone(), JsVal::Num(i as f64), JsVal::Array(arr.clone())],
                            scopes,
                            dom,
                        )?;
                    }
                    Ok(acc)
                }
                _ => Err(JsErr::Throw(JsVal::Str(format!(
                    "TypeError: Array.{} no es una función",
                    method
                )))),
            },
            JsVal::DomElem(id) => match method {
                "addEventListener" => {
                    let ev = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    if ev == "click" {
                        if let Some(cb) = args.get(1).cloned() {
                            self.listeners.entry(id).or_default().push(cb);
                        }
                    }
                    Ok(JsVal::Undefined)
                }
                "appendChild" => {
                    let child = args.first().cloned().unwrap_or(JsVal::Undefined);
                    if let JsVal::Object(map) = &child {
                        let m = map.borrow();
                        let tag = m
                            .get("tagName")
                            .map(|v| v.to_js_string())
                            .unwrap_or_else(|| String::from("p"));
                        let text = m
                            .get("textContent")
                            .or_else(|| m.get("innerText"))
                            .or_else(|| m.get("innerHTML"))
                            .map(|v| v.to_js_string())
                            .unwrap_or_default();
                        if let Some(d) = dom.borrow() {
                            if let Some(new_id) = d.append_child_html(&id, &tag, text) {
                                return Ok(JsVal::DomElem(new_id));
                            }
                        }
                    }
                    Ok(child)
                }
                "remove" => {
                    if let Some(d) = dom.borrow() {
                        d.remove_element(&id);
                    }
                    Ok(JsVal::Undefined)
                }
                "focus" | "blur" | "scrollIntoView" | "load" => Ok(JsVal::Undefined),
                "play" | "pause" => {
                    if let Some(d) = dom.borrow() {
                        d.video_control(&id, method);
                    }
                    Ok(JsVal::Undefined)
                }
                "getAttribute" => {
                    let attr = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    if attr == "id" {
                        Ok(JsVal::Str(id))
                    } else if attr == "value" {
                        Ok(JsVal::Str(
                            dom.borrow().and_then(|d| d.get_input_value(&id)).unwrap_or_default(),
                        ))
                    } else {
                        Ok(JsVal::Null)
                    }
                }
                "setAttribute" => {
                    let attr = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    let val = args.get(1).map(|v| v.to_js_string()).unwrap_or_default();
                    if let Some(d) = dom.borrow() {
                        match attr.as_str() {
                            "value" => d.set_input_value(&id, val),
                            "hidden" => d.set_style_prop(&id, "display", String::from("none")),
                            "class" => {
                                for c in val.split_whitespace() {
                                    d.add_class(&id, c);
                                }
                            }
                            "style" => {
                                for decl in val.split(';') {
                                    if let Some((p, v)) = decl.split_once(':') {
                                        d.set_style_prop(&id, p.trim(), String::from(v.trim()));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Ok(JsVal::Undefined)
                }
                "removeAttribute" => {
                    let attr = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    if attr == "hidden" {
                        if let Some(d) = dom.borrow() {
                            d.set_style_prop(&id, "display", String::from("block"));
                        }
                    }
                    Ok(JsVal::Undefined)
                }
                "hasAttribute" => {
                    let attr = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                    Ok(JsVal::Bool(attr == "id"))
                }
                "closest" => Ok(JsVal::Null),
                "contains" => Ok(JsVal::Bool(false)),
                _ => Err(JsErr::Throw(JsVal::Str(format!(
                    "TypeError: HTMLElement.{} no es una función",
                    method
                )))),
            },
            JsVal::DomClassList(id) => {
                let cls = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                match method {
                    "contains" => Ok(JsVal::Bool(
                        dom.borrow().map(|d| d.has_class(&id, &cls)).unwrap_or(false),
                    )),
                    "add" => {
                        if let Some(d) = dom.borrow() {
                            d.add_class(&id, &cls);
                        }
                        Ok(JsVal::Undefined)
                    }
                    "remove" => {
                        if let Some(d) = dom.borrow() {
                            d.remove_class(&id, &cls);
                        }
                        Ok(JsVal::Undefined)
                    }
                    "toggle" => {
                        let had = dom.borrow().map(|d| d.has_class(&id, &cls)).unwrap_or(false);
                        if let Some(d) = dom.borrow() {
                            if had {
                                d.remove_class(&id, &cls);
                            } else {
                                d.add_class(&id, &cls);
                            }
                        }
                        Ok(JsVal::Bool(!had))
                    }
                    _ => Err(JsErr::Throw(JsVal::Str(format!(
                        "TypeError: classList.{} no es una función",
                        method
                    )))),
                }
            }
            JsVal::Object(map) => {
                if map.borrow().contains_key("__promise_rejected") {
                    match method {
                        "then" => return Ok(JsVal::Object(map.clone())),
                        "catch" => {
                            if let Some(cb) = args.first().cloned() {
                                let _ = self.invoke_val(&cb, vec![JsVal::Str(String::from("Network offline"))], scopes, dom);
                            }
                            return Ok(JsVal::Object(map.clone()));
                        }
                        "finally" => {
                            if let Some(cb) = args.first().cloned() {
                                let _ = self.invoke_val(&cb, Vec::new(), scopes, dom);
                            }
                            return Ok(JsVal::Object(map.clone()));
                        }
                        "json" => return Ok(JsVal::Object(Rc::new(RefCell::new(BTreeMap::new())))),
                        "text" => return Ok(JsVal::Str(String::new())),
                        _ => {}
                    }
                }
                if method == "addEventListener" && !map.borrow().contains_key("addEventListener") {
                    return Ok(JsVal::Undefined);
                }
                let fval = map.borrow().get(method).cloned().unwrap_or(JsVal::Undefined);
                self.invoke_val(&fval, args, scopes, dom)
            }
            _ => Err(JsErr::Throw(JsVal::Str(format!(
                "TypeError: método '{}' no encontrado",
                method
            )))),
        }
    }
}


// ───────────────────────────── extended runtime ─────────────────────────────

struct Timer {
    id: u32,
    due: u64,
    interval: Option<u64>,
    cb: JsVal,
    args: Vec<JsVal>,
}

const GLOBAL_FNS: &[&str] = &[
    "parseInt", "parseFloat", "isNaN", "isFinite", "Number", "String", "Boolean", "Array", "Object", "alert", "confirm",
    "prompt", "setTimeout", "setInterval", "clearTimeout", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame",
    "requestIdleCallback", "cancelIdleCallback", "queueMicrotask", "encodeURIComponent", "decodeURIComponent", "encodeURI",
    "decodeURI", "escape", "unescape", "btoa", "atob", "structuredClone", "fetch", "Symbol", "Date", "Map", "Set", "WeakMap",
    "WeakSet", "WeakRef", "Promise", "RegExp", "Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError", "EvalError",
    "URIError", "AggregateError", "URL", "URLSearchParams", "getComputedStyle", "matchMedia", "Image", "Audio", "Option",
    "Event", "CustomEvent", "KeyboardEvent", "MouseEvent", "PointerEvent", "InputEvent", "FocusEvent", "IntersectionObserver",
    "MutationObserver", "ResizeObserver", "PerformanceObserver", "AbortController", "TextEncoder", "TextDecoder", "FormData",
    "Headers", "XMLHttpRequest", "Function", "HTMLElement", "Element", "Node", "BigInt",
];

const NAMESPACES: &[&str] = &[
    "Math", "JSON", "console", "Object", "Array", "Number", "String", "Promise", "Date", "document", "window", "globalThis",
    "self", "location", "localStorage", "sessionStorage", "navigator", "performance", "crypto", "history", "Reflect", "Intl",
    "screen", "Symbol", "CSS", "customElements",
];

const ARRAY_METHODS: &[&str] = &[
    "push", "pop", "shift", "unshift", "slice", "splice", "concat", "join", "reverse", "sort", "indexOf", "lastIndexOf",
    "includes", "find", "findIndex", "findLast", "findLastIndex", "filter", "map", "forEach", "reduce", "reduceRight", "some",
    "every", "flat", "flatMap", "fill", "keys", "values", "entries", "at", "toSorted", "toReversed", "toSpliced", "with",
    "toString", "copyWithin",
];

const STRING_METHODS: &[&str] = &[
    "charAt", "charCodeAt", "codePointAt", "at", "indexOf", "lastIndexOf", "includes", "startsWith", "endsWith", "slice",
    "substring", "substr", "toUpperCase", "toLowerCase", "toLocaleUpperCase", "toLocaleLowerCase", "trim", "trimStart",
    "trimEnd", "trimLeft", "trimRight", "padStart", "padEnd", "repeat", "split", "replace", "replaceAll", "match", "matchAll",
    "search", "concat", "localeCompare", "normalize", "toString", "valueOf",
];

const ELEM_METHODS: &[&str] = &[
    "addEventListener", "removeEventListener", "dispatchEvent", "click", "focus", "blur", "getAttribute", "setAttribute",
    "removeAttribute", "hasAttribute", "toggleAttribute", "getAttributeNames", "appendChild", "append", "prepend",
    "insertBefore", "removeChild", "replaceChild", "remove", "before", "after", "replaceWith", "replaceChildren",
    "insertAdjacentHTML", "insertAdjacentElement", "insertAdjacentText", "cloneNode", "querySelector", "querySelectorAll",
    "getElementsByClassName", "getElementsByTagName", "matches", "closest", "contains", "getBoundingClientRect",
    "getClientRects", "scrollIntoView", "scrollTo", "scroll", "scrollBy", "play", "pause", "load", "animate", "hasChildNodes",
    "showModal", "show", "close", "select", "checkValidity", "reportValidity", "requestFullscreen", "attachShadow",
    "setPointerCapture", "releasePointerCapture", "getAnimations", "submit", "reset",
];

fn is_callable(v: &JsVal) -> bool {
    matches!(v, JsVal::Func(_) | JsVal::Native(_))
}

fn is_promise(v: &JsVal) -> bool {
    matches!(v, JsVal::Object(o) if obj_kind(o) == "Promise")
}

fn to_i32(v: &JsVal) -> i32 {
    let n = v.to_num();
    if !n.is_finite() {
        return 0;
    }
    let m = js_trunc(n) % 4_294_967_296.0;
    (m as i64) as u32 as i32
}

fn camel_to_kebab(p: &str) -> String {
    if p.starts_with("--") {
        return String::from(p);
    }
    let mut out = String::new();
    for c in p.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    if out.starts_with("webkit-") || out.starts_with("moz-") || out.starts_with("ms-") {
        out.insert(0, '-');
    }
    out
}

fn kebab_to_camel(p: &str) -> String {
    let mut out = String::new();
    let mut up = false;
    for c in p.chars() {
        if c == '-' {
            up = true;
        } else if up {
            out.push(c.to_ascii_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn same_value_zero(a: &JsVal, b: &JsVal) -> bool {
    match (a, b) {
        (JsVal::Num(x), JsVal::Num(y)) if x.is_nan() && y.is_nan() => true,
        _ => a.strict_eq(b),
    }
}

fn type_error(msg: String) -> JsErr {
    JsErr::Throw(JsVal::Str(format!("TypeError: {}", msg)))
}

fn arg(args: &[JsVal], i: usize) -> JsVal {
    args.get(i).cloned().unwrap_or(JsVal::Undefined)
}

fn arg_s(args: &[JsVal], i: usize) -> String {
    args.get(i).map(|v| v.to_js_string()).unwrap_or_default()
}

impl JsEngine {
    fn now_ms(&self) -> f64 {
        self.epoch_base + timer::uptime_ms() as f64
    }

    fn lookup_var(&self, scopes: &[ScopeFrame], name: &str) -> Option<JsVal> {
        for frame in scopes.iter().rev() {
            if let Some(v) = frame.borrow().get(name) {
                return Some(v.clone());
            }
        }
        self.globals.get(name).cloned()
    }

    /// Identifier read including built-in globals as first-class values.
    fn read_ident(&self, scopes: &[ScopeFrame], name: &str) -> JsVal {
        if let Some(v) = self.lookup_var(scopes, name) {
            return v;
        }
        match name {
            "NaN" => JsVal::Num(f64::NAN),
            "Infinity" => JsVal::Num(f64::INFINITY),
            "undefined" => JsVal::Undefined,
            "this" => native("ns:window", JsVal::Undefined),
            _ if NAMESPACES.contains(&name) => native(&format!("ns:{}", name), JsVal::Undefined),
            _ if GLOBAL_FNS.contains(&name) => native(&format!("fn:{}", name), JsVal::Undefined),
            "__objRest" | "__toArray" | "__forInKeys" => native(&format!("fn:{}", name), JsVal::Undefined),
            _ => JsVal::Undefined,
        }
    }

    fn mk_func(&self, name: Option<String>, params: &[String], body: &[Stmt], scopes: &[ScopeFrame], arrow: bool, is_async: bool) -> JsVal {
        JsVal::Func(JsFunc {
            name,
            params: params.to_vec(),
            body: Rc::new(body.to_vec()),
            captured: scopes.to_vec(),
            is_arrow: arrow,
            is_async,
            props: Rc::new(RefCell::new(BTreeMap::new())),
        })
    }

    fn ensure_prototype(&self, f: &JsFunc) -> ObjMap {
        if let Some(JsVal::Object(p)) = f.props.borrow().get("prototype") {
            return p.clone();
        }
        let mut m = BTreeMap::new();
        m.insert(String::from("constructor"), JsVal::Func(f.clone()));
        let p = Rc::new(RefCell::new(m));
        f.props.borrow_mut().insert(String::from("prototype"), JsVal::Object(p.clone()));
        p
    }

    fn eval_args(&mut self, exprs: &[Expr], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<Vec<JsVal>, JsErr> {
        let mut out = Vec::with_capacity(exprs.len());
        for e in exprs {
            if let Expr::Spread(inner) = e {
                let v = self.eval_expr(inner, scopes, dom)?;
                out.extend(self.iter_values(&v));
            } else {
                out.push(self.eval_expr(e, scopes, dom)?);
            }
        }
        Ok(out)
    }

    /// Values produced by iterating `v` (for…of, spread, Array.from).
    fn iter_values(&mut self, v: &JsVal) -> Vec<JsVal> {
        match v {
            JsVal::Array(a) => a.borrow().clone(),
            JsVal::Str(s) => s.chars().map(|c| JsVal::Str(c.to_string())).collect(),
            JsVal::Object(o) => {
                let kind = obj_kind(o);
                let m = o.borrow();
                match kind.as_str() {
                    "Map" | "URLSearchParams" => {
                        let ks = match m.get("__k") { Some(JsVal::Array(a)) => a.borrow().clone(), _ => Vec::new() };
                        let vs = match m.get("__v") { Some(JsVal::Array(a)) => a.borrow().clone(), _ => Vec::new() };
                        ks.into_iter().zip(vs).map(|(k, v)| new_arr(vec![k, v])).collect()
                    }
                    "Set" => match m.get("__v") { Some(JsVal::Array(a)) => a.borrow().clone(), _ => Vec::new() },
                    _ => {
                        // array-like {length: n, 0: ..}
                        if let Some(len) = m.get("length").map(|l| l.to_num()).filter(|l| l.is_finite() && *l >= 0.0) {
                            (0..(len as usize).min(100_000)).map(|i| m.get(&format!("{}", i)).cloned().unwrap_or(JsVal::Undefined)).collect()
                        } else {
                            Vec::new()
                        }
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    fn invoke_this(&mut self, callee: &JsVal, this: JsVal, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        match callee {
            JsVal::Func(f) => self.call_js_func(f, this, args, dom),
            JsVal::Native(n) => {
                let n = n.clone();
                self.call_native(&n, this, args, scopes, dom)
            }
            JsVal::Str(code) if !code.is_empty() => {
                // setTimeout("code")
                let code = code.clone();
                let toks = lex(&code).map_err(JsErr::Fatal)?;
                let stmts = Parser::new(toks).parse_program().map_err(JsErr::Fatal)?;
                let mut sc: Vec<ScopeFrame> = Vec::new();
                self.hoist_fns(&stmts, &mut sc);
                let mut last = JsVal::Undefined;
                for s in &stmts {
                    if let Flow::Next(v) = self.exec_stmt(s, &mut sc, dom)? {
                        last = v;
                    }
                }
                Ok(last)
            }
            _ => Err(type_error(format!("{} no es una función", callee.to_js_string()))),
        }
    }

    fn call_js_func(&mut self, f: &JsFunc, this: JsVal, args: Vec<JsVal>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(JsErr::Fatal(String::from("RangeError: recursión máxima excedida en JavaKit")));
        }
        self.call_depth += 1;
        let mut fn_scopes = f.captured.clone();
        let frame = Rc::new(RefCell::new(BTreeMap::new()));
        let this_val = f.props.borrow().get("__bound_this").cloned().unwrap_or(this);
        {
            let mut m = frame.borrow_mut();
            for (idx, p) in f.params.iter().enumerate() {
                if let Some(rest) = p.strip_prefix("...") {
                    m.insert(String::from(rest), new_arr(args.get(idx..).map(|s| s.to_vec()).unwrap_or_default()));
                    break;
                }
                m.insert(p.clone(), args.get(idx).cloned().unwrap_or(JsVal::Undefined));
            }
            if !f.is_arrow {
                m.insert(String::from("this"), this_val.clone());
                if !f.params.iter().any(|p| p == "arguments") {
                    m.insert(String::from("arguments"), new_arr(args.clone()));
                }
                let props = f.props.borrow();
                if let Some(h) = props.get("__home") {
                    m.insert(String::from("__home"), h.clone());
                }
                if props.contains_key("__classctor") {
                    m.insert(String::from("__callee"), JsVal::Func(f.clone()));
                }
            }
        }
        fn_scopes.push(frame);
        self.hoist_fns(&f.body, &mut fn_scopes);
        let fields = {
            let p = f.props.borrow();
            if p.contains_key("__classctor") && !p.contains_key("__parent") {
                p.get("__fields").cloned()
            } else {
                None
            }
        };
        if let Some(JsVal::Func(ff)) = fields {
            if let Err(e) = self.call_js_func(&ff, this_val.clone(), Vec::new(), dom) {
                self.call_depth -= 1;
                return Err(e);
            }
        }
        let mut result = Ok(JsVal::Undefined);
        let body = f.body.clone();
        for s in body.iter() {
            match self.exec_stmt(s, &mut fn_scopes, dom) {
                Ok(Flow::Return(v)) => {
                    result = Ok(v);
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        self.call_depth -= 1;
        if f.is_async {
            return match result {
                Ok(v) => Ok(self.promise_resolved(v)),
                Err(JsErr::Throw(e)) => Ok(self.promise_rejected(e)),
                Err(e) => Err(e),
            };
        }
        result
    }

    fn call_native(&mut self, n: &NativeFn, this: JsVal, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let name = n.name.as_str();
        if let Some(f) = name.strip_prefix("fn:") {
            return self.call_global(f, args, scopes, dom);
        }
        if let Some(rest) = name.strip_prefix("ns:") {
            if let Some((ns, m)) = rest.split_once('.') {
                if let Some(r) = self.ns_call(ns, m, &args, scopes, dom)? {
                    return Ok(r);
                }
                return Err(type_error(format!("{}.{} no es una función", ns, m)));
            }
            return self.call_global(rest, args, scopes, dom);
        }
        if let Some(m) = name.strip_prefix("proto:") {
            return self.call_method(this, m, args, scopes, dom);
        }
        if let Some(m) = name.strip_prefix("method:") {
            return self.call_method(n.data.clone(), m, args, scopes, dom);
        }
        match name {
            "promise:resolve" | "promise:reject" => {
                if let JsVal::Object(p) = &n.data {
                    let p = p.clone();
                    self.settle(&p, name == "promise:resolve", arg(&args, 0), scopes, dom)?;
                }
                Ok(JsVal::Undefined)
            }
            "promise:all_ok" | "promise:settled_ok" | "promise:settled_err" | "promise:any_err" => {
                // data = [result promise, results array, index, counter object]
                let JsVal::Array(d) = &n.data else { return Ok(JsVal::Undefined) };
                let d = d.borrow().clone();
                let (JsVal::Object(p), JsVal::Array(res), idx, JsVal::Object(cnt)) = (d[0].clone(), d[1].clone(), d[2].to_num() as usize, d[3].clone()) else {
                    return Ok(JsVal::Undefined);
                };
                let v = arg(&args, 0);
                let item = match name {
                    "promise:settled_ok" => {
                        let mut m = BTreeMap::new();
                        m.insert(String::from("status"), JsVal::Str(String::from("fulfilled")));
                        m.insert(String::from("value"), v);
                        new_obj(m)
                    }
                    "promise:settled_err" => {
                        let mut m = BTreeMap::new();
                        m.insert(String::from("status"), JsVal::Str(String::from("rejected")));
                        m.insert(String::from("reason"), v);
                        new_obj(m)
                    }
                    _ => v,
                };
                if idx < res.borrow().len() {
                    res.borrow_mut()[idx] = item;
                }
                let left = cnt.borrow().get("n").map(|x| x.to_num()).unwrap_or(1.0) - 1.0;
                cnt.borrow_mut().insert(String::from("n"), JsVal::Num(left));
                if left <= 0.0 {
                    if name == "promise:any_err" {
                        let e = self.make_error("AggregateError", "All promises were rejected");
                        self.settle(&p, false, e, scopes, dom)?;
                    } else {
                        self.settle(&p, true, JsVal::Array(res), scopes, dom)?;
                    }
                }
                Ok(JsVal::Undefined)
            }
            "bound" => {
                let JsVal::Array(d) = &n.data else { return Ok(JsVal::Undefined) };
                let d = d.borrow().clone();
                let target = d.first().cloned().unwrap_or(JsVal::Undefined);
                let this_v = d.get(1).cloned().unwrap_or(JsVal::Undefined);
                let mut all: Vec<JsVal> = d.get(2..).map(|s| s.to_vec()).unwrap_or_default();
                all.extend(args);
                self.invoke_this(&target, this_v, all, scopes, dom)
            }
            "promise:finally_ok" | "promise:finally_err" => {
                if is_callable(&n.data) {
                    self.invoke_this(&n.data, JsVal::Undefined, Vec::new(), scopes, dom)?;
                }
                let v = arg(&args, 0);
                if name == "promise:finally_ok" { Ok(v) } else { Err(JsErr::Throw(v)) }
            }
            "noop" => Ok(JsVal::Undefined),
            "const" => Ok(n.data.clone()),
            _ => {
                let _ = this;
                Err(type_error(format!("{} no es una función", name)))
            }
        }
    }

    fn make_error(&self, name: &str, msg: &str) -> JsVal {
        let mut m = BTreeMap::new();
        m.insert(String::from("__kind"), JsVal::Str(String::from("Error")));
        m.insert(String::from("name"), JsVal::Str(String::from(name)));
        m.insert(String::from("message"), JsVal::Str(String::from(msg)));
        m.insert(String::from("stack"), JsVal::Str(format!("{}: {}\n    at <anonymous>", name, msg)));
        new_obj(m)
    }

    // ───────────── promises ─────────────

    fn new_promise(&self) -> ObjMap {
        let mut m = BTreeMap::new();
        m.insert(String::from("__kind"), JsVal::Str(String::from("Promise")));
        m.insert(String::from("__state"), JsVal::Str(String::from("pending")));
        m.insert(String::from("__value"), JsVal::Undefined);
        m.insert(String::from("__cbs"), new_arr(Vec::new()));
        Rc::new(RefCell::new(m))
    }

    fn promise_state(p: &ObjMap) -> (String, JsVal) {
        let m = p.borrow();
        (
            m.get("__state").map(|s| s.to_js_string()).unwrap_or_default(),
            m.get("__value").cloned().unwrap_or(JsVal::Undefined),
        )
    }

    fn promise_resolved(&self, v: JsVal) -> JsVal {
        if is_promise(&v) {
            return v;
        }
        let p = self.new_promise();
        {
            let mut m = p.borrow_mut();
            m.insert(String::from("__state"), JsVal::Str(String::from("fulfilled")));
            m.insert(String::from("__value"), v);
        }
        JsVal::Object(p)
    }

    fn promise_rejected(&self, v: JsVal) -> JsVal {
        let p = self.new_promise();
        {
            let mut m = p.borrow_mut();
            m.insert(String::from("__state"), JsVal::Str(String::from("rejected")));
            m.insert(String::from("__value"), v);
        }
        JsVal::Object(p)
    }

    fn settle(&mut self, p: &ObjMap, ok: bool, v: JsVal, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<(), JsErr> {
        if Self::promise_state(p).0 != "pending" {
            return Ok(());
        }
        if ok {
            if let JsVal::Object(inner) = &v {
                if Rc::ptr_eq(inner, p) {
                    return Ok(());
                }
                if obj_kind(inner) == "Promise" {
                    let (st, val) = Self::promise_state(inner);
                    if st == "pending" {
                        if let Some(JsVal::Array(cbs)) = inner.borrow().get("__cbs") {
                            cbs.borrow_mut().push(new_arr(vec![
                                native("promise:resolve", JsVal::Object(p.clone())),
                                native("promise:reject", JsVal::Object(p.clone())),
                                JsVal::Undefined,
                            ]));
                        }
                        return Ok(());
                    }
                    return self.settle(p, st == "fulfilled", val, scopes, dom);
                }
                // thenable
                if let Some(t) = proto_get(inner, "then").filter(is_callable) {
                    let res = native("promise:resolve", JsVal::Object(p.clone()));
                    let rej = native("promise:reject", JsVal::Object(p.clone()));
                    if let Err(JsErr::Throw(e)) = self.invoke_this(&t, v.clone(), vec![res, rej], scopes, dom) {
                        return self.settle(p, false, e, scopes, dom);
                    }
                    return Ok(());
                }
            }
        }
        let cbs = {
            let mut m = p.borrow_mut();
            m.insert(String::from("__state"), JsVal::Str(String::from(if ok { "fulfilled" } else { "rejected" })));
            m.insert(String::from("__value"), v.clone());
            match m.get("__cbs") {
                Some(JsVal::Array(a)) => core::mem::take(&mut *a.borrow_mut()),
                _ => Vec::new(),
            }
        };
        for r in cbs {
            if let JsVal::Array(r) = r {
                let r = r.borrow().clone();
                self.run_reaction(ok, v.clone(), arg(&r, 0), arg(&r, 1), arg(&r, 2), scopes, dom)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_reaction(&mut self, ok: bool, v: JsVal, on_ok: JsVal, on_err: JsVal, child: JsVal, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<(), JsErr> {
        let h = if ok { on_ok } else { on_err };
        let child = if let JsVal::Object(c) = child { Some(c) } else { None };
        if is_callable(&h) {
            match self.invoke_this(&h, JsVal::Undefined, vec![v], scopes, dom) {
                Ok(r) => {
                    if let Some(c) = child {
                        self.settle(&c, true, r, scopes, dom)?;
                    }
                }
                Err(JsErr::Throw(e)) => {
                    if let Some(c) = child {
                        self.settle(&c, false, e, scopes, dom)?;
                    } else {
                        self.push_log(format!("[error] Uncaught (in promise) {}", e.to_js_string()));
                    }
                }
                Err(f) => return Err(f),
            }
        } else if let Some(c) = child {
            self.settle(&c, ok, v, scopes, dom)?;
        } else if !ok {
            self.push_log(format!("[error] Uncaught (in promise) {}", v.to_js_string()));
        }
        Ok(())
    }

    fn promise_then(&mut self, p: &ObjMap, on_ok: JsVal, on_err: JsVal, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let child = self.new_promise();
        let (st, val) = Self::promise_state(p);
        if st == "pending" {
            if let Some(JsVal::Array(cbs)) = p.borrow().get("__cbs") {
                cbs.borrow_mut().push(new_arr(vec![on_ok, on_err, JsVal::Object(child.clone())]));
            }
        } else {
            self.run_reaction(st == "fulfilled", val, on_ok, on_err, JsVal::Object(child.clone()), scopes, dom)?;
        }
        Ok(JsVal::Object(child))
    }

    /// `await`: settled promises unwrap at once; pending ones keep the timer loop
    /// running (bounded) until they settle, so `await sleep(ms)` / chained timers work.
    fn await_val(&mut self, v: JsVal, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let JsVal::Object(p) = &v else { return Ok(v) };
        if obj_kind(p) != "Promise" {
            return Ok(v);
        }
        let deadline = timer::uptime_ms() + 3_000;
        loop {
            let (st, val) = Self::promise_state(p);
            match st.as_str() {
                "fulfilled" => return Ok(val),
                "rejected" => return Err(JsErr::Throw(val)),
                _ => {}
            }
            if self.timers.is_empty() || timer::uptime_ms() > deadline || self.await_depth > 8 {
                return Ok(JsVal::Undefined);
            }
            self.await_depth += 1;
            let r = self.pump_timers(dom, false);
            self.await_depth -= 1;
            r?;
            core::hint::spin_loop();
        }
    }

    fn promise_combinator(&mut self, kind: &str, items: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let result = self.new_promise();
        let n = items.len();
        if n == 0 {
            match kind {
                "any" => {
                    let e = self.make_error("AggregateError", "All promises were rejected");
                    self.settle(&result, false, e, scopes, dom)?;
                }
                "race" => {}
                _ => self.settle(&result, true, new_arr(Vec::new()), scopes, dom)?,
            }
            return Ok(JsVal::Object(result));
        }
        let res = new_arr(vec![JsVal::Undefined; n]);
        let mut cm = BTreeMap::new();
        cm.insert(String::from("n"), JsVal::Num(n as f64));
        let cnt = new_obj(cm);
        for (i, it) in items.into_iter().enumerate() {
            let p = match self.promise_resolved(it) {
                JsVal::Object(p) => p,
                _ => continue,
            };
            let data = new_arr(vec![JsVal::Object(result.clone()), res.clone(), JsVal::Num(i as f64), cnt.clone()]);
            let resolve = native("promise:resolve", JsVal::Object(result.clone()));
            let reject = native("promise:reject", JsVal::Object(result.clone()));
            let (ok, err) = match kind {
                "all" => (native("promise:all_ok", data), reject),
                "allSettled" => (native("promise:settled_ok", data.clone()), native("promise:settled_err", data)),
                "any" => (resolve, native("promise:any_err", data)),
                _ => (resolve, reject),
            };
            self.promise_then(&p, ok, err, scopes, dom)?;
        }
        Ok(JsVal::Object(result))
    }

    // ───────────── timers ─────────────

    fn add_timer(&mut self, cb: JsVal, delay: f64, repeat: bool, args: Vec<JsVal>) -> JsVal {
        let d = if delay.is_finite() && delay > 0.0 { delay as u64 } else { 0 };
        self.next_timer += 1;
        let id = self.next_timer;
        if self.timers.len() < 512 {
            self.timers.push(Timer {
                id,
                due: timer::uptime_ms() + d,
                interval: if repeat { Some(d.max(4)) } else { None },
                cb,
                args,
            });
        }
        JsVal::Num(id as f64)
    }

    /// Runs due timers (setTimeout / setInterval / requestAnimationFrame). True if any ran.
    pub fn run_timers(&mut self, dom: &mut dyn JsDomHost) -> bool {
        if self.timers.is_empty() {
            return false;
        }
        on_js_stack(|| self.run_timers_impl(dom))
    }

    fn run_timers_impl(&mut self, dom: &mut dyn JsDomHost) -> bool {
        let mut dom_slot = DomSlot(Some(dom));
        match self.pump_timers(&mut dom_slot, true) {
            Ok(ran) => ran,
            Err(e) => {
                self.push_log(format!("[Error] {}", e.into_string()));
                true
            }
        }
    }

    /// Runs the timers that are due. `top_level` resets the per-callback budgets.
    fn pump_timers(&mut self, dom_slot: &mut DomSlot<'_>, top_level: bool) -> Result<bool, JsErr> {
        if self.timers.is_empty() {
            return Ok(false);
        }
        let now = timer::uptime_ms();
        let due: Vec<u32> = self.timers.iter().filter(|t| t.due <= now).map(|t| t.id).take(64).collect();
        if due.is_empty() {
            return Ok(false);
        }
        let mut scopes: Vec<ScopeFrame> = Vec::new();
        for id in due {
            let Some(pos) = self.timers.iter().position(|t| t.id == id) else { continue };
            let (cb, mut args) = (self.timers[pos].cb.clone(), self.timers[pos].args.clone());
            if let Some(iv) = self.timers[pos].interval {
                self.timers[pos].due = now + iv;
            } else {
                self.timers.remove(pos);
            }
            if self.raf_ids.contains(&id) {
                self.raf_ids.retain(|&x| x != id);
                args = vec![JsVal::Num(now as f64)];
            }
            if top_level {
                self.steps = 0;
                self.call_depth = 0;
            }
            match self.invoke_this(&cb, JsVal::Undefined, args, &mut scopes, dom_slot) {
                Ok(_) => {}
                Err(JsErr::Throw(e)) => self.push_log(format!("[Error] Uncaught {}", inspect(&e, 0, true))),
                Err(f) => {
                    if top_level {
                        self.push_log(format!("[Error] {}", f.into_string()));
                    } else {
                        return Err(f);
                    }
                }
            }
        }
        Ok(true)
    }

    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    pub fn take_prevented(&mut self) -> bool {
        core::mem::take(&mut self.prevented)
    }

    // ───────────── globals ─────────────

    fn call_global(&mut self, name: &str, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let first = arg(&args, 0);
        match name {
            "setTimeout" | "setInterval" => {
                let delay = args.get(1).map(|v| v.to_num()).unwrap_or(0.0);
                let extra = args.get(2..).map(|s| s.to_vec()).unwrap_or_default();
                return Ok(self.add_timer(first, delay, name == "setInterval", extra));
            }
            "requestAnimationFrame" | "requestIdleCallback" => {
                let id = self.add_timer(first, 16.0, false, Vec::new());
                if name == "requestAnimationFrame" {
                    self.raf_ids.push(id.to_num() as u32);
                }
                return Ok(id);
            }
            "clearTimeout" | "clearInterval" | "cancelAnimationFrame" | "cancelIdleCallback" => {
                let id = first.to_num() as u32;
                self.timers.retain(|t| t.id != id);
                return Ok(JsVal::Undefined);
            }
            "queueMicrotask" => {
                self.invoke_this(&first, JsVal::Undefined, Vec::new(), scopes, dom)?;
                return Ok(JsVal::Undefined);
            }
            "fetch" => return Ok(self.do_fetch(&args, dom)),
            "isFinite" => return Ok(JsVal::Bool(first.to_num().is_finite())),
            "parseFloat" => return Ok(JsVal::Num(parse_float_prefix(&first.to_js_string()))),
            "confirm" => {
                self.push_log(format!("[confirm] {}", first.to_js_string()));
                return Ok(JsVal::Bool(true));
            }
            "prompt" => {
                self.push_log(format!("[prompt] {}", first.to_js_string()));
                return Ok(args.get(1).cloned().unwrap_or(JsVal::Null));
            }
            "encodeURI" => return Ok(JsVal::Str(encode_uri(&first.to_js_string()))),
            "decodeURI" | "unescape" => return Ok(JsVal::Str(decode_uri_component(&first.to_js_string()))),
            "escape" => return Ok(JsVal::Str(encode_uri_component(&first.to_js_string()))),
            "btoa" => return Ok(JsVal::Str(b64_encode(first.to_js_string().chars().map(|c| c as u32 as u8).collect::<Vec<u8>>().as_slice()))),
            "atob" => return Ok(JsVal::Str(b64_decode(&first.to_js_string()).into_iter().map(|b| b as char).collect())),
            "structuredClone" => return Ok(json_parse(&json_stringify(&first, 0)).unwrap_or(JsVal::Undefined)),
            "Symbol" => return Ok(JsVal::Str(format!("@@{}", first.to_js_string()))),
            "BigInt" => return Ok(JsVal::Num(js_trunc(first.to_num()))),
            "getComputedStyle" => {
                return Ok(match first {
                    JsVal::DomElem(id) => JsVal::DomStyle(format!("{}\u{1}computed", id)),
                    _ => new_obj(BTreeMap::new()),
                })
            }
            "matchMedia" => return Ok(self.match_media(&first.to_js_string(), dom)),
            "__objRest" => {
                let excl: Vec<String> = match arg(&args, 1) {
                    JsVal::Array(a) => a.borrow().iter().map(|v| v.to_js_string()).collect(),
                    _ => Vec::new(),
                };
                let mut out = BTreeMap::new();
                if let JsVal::Object(o) = &first {
                    let m = o.borrow();
                    for k in visible_keys(&m) {
                        if !excl.contains(&k) {
                            obj_insert(&mut out, k.clone(), m.get(&k).cloned().unwrap_or(JsVal::Undefined));
                        }
                    }
                }
                return Ok(new_obj(out));
            }
            "__toArray" => {
                return Ok(match &first {
                    JsVal::Array(_) => first.clone(),
                    other => new_arr(self.iter_values(other)),
                })
            }
            "__forInKeys" => {
                return Ok(new_arr(match &first {
                    JsVal::Object(o) => {
                        let mut keys = visible_keys(&o.borrow());
                        // inherited enumerable keys (class instances excluded: methods live on prototypes)
                        if let Some(JsVal::Object(p)) = o.borrow().get("__proto__") {
                            if !p.borrow().contains_key("constructor") {
                                for k in visible_keys(&p.borrow()) {
                                    if !keys.contains(&k) {
                                        keys.push(k);
                                    }
                                }
                            }
                        }
                        keys.into_iter().map(JsVal::Str).collect()
                    }
                    JsVal::Array(a) => (0..a.borrow().len()).map(|i| JsVal::Str(format!("{}", i))).collect(),
                    JsVal::Str(s) => (0..s.chars().count()).map(|i| JsVal::Str(format!("{}", i))).collect(),
                    _ => Vec::new(),
                }))
            }
            "Date" => return Ok(JsVal::Str(date_to_string(self.now_ms()))),
            "String" if !args.is_empty() => {
                let v = self.to_primitive(first, true, scopes, dom)?;
                return Ok(JsVal::Str(v.to_js_string()));
            }
            "Error" | "TypeError" | "RangeError" | "SyntaxError" | "ReferenceError" | "EvalError" | "URIError" | "Array" | "Object"
            | "RegExp" | "Promise" | "Map" | "Set" => {
                return self.construct_builtin(name, args, scopes, dom);
            }
            _ => {}
        }
        if let Some(r) = self.try_builtin_fn(name, &args)? {
            return Ok(r);
        }
        Err(JsErr::Throw(JsVal::Str(format!("ReferenceError: {} no está definido", name))))
    }

    fn match_media(&mut self, q: &str, dom: &mut DomSlot<'_>) -> JsVal {
        let (vw, vh) = dom.borrow().map(|d| d.viewport()).unwrap_or((1024.0, 700.0));
        let ql = q.to_ascii_lowercase();
        let mut ok = true;
        for part in ql.split("and") {
            let p = part.trim().trim_start_matches("only").trim().trim_start_matches("screen").trim();
            let inner = p.trim_start_matches('(').trim_end_matches(')');
            if let Some((k, v)) = inner.split_once(':') {
                let v = v.trim();
                let px = v.trim_end_matches("px").trim().parse::<f64>().ok().or_else(|| v.trim_end_matches("em").trim().parse::<f64>().ok().map(|x| x * 16.0));
                let hit = match k.trim() {
                    "min-width" => px.map(|x| vw >= x).unwrap_or(false),
                    "max-width" => px.map(|x| vw <= x).unwrap_or(false),
                    "min-height" => px.map(|x| vh >= x).unwrap_or(false),
                    "max-height" => px.map(|x| vh <= x).unwrap_or(false),
                    "prefers-color-scheme" => v == "light",
                    "prefers-reduced-motion" => v == "no-preference",
                    "hover" | "any-hover" => v == "hover",
                    "pointer" | "any-pointer" => v == "fine",
                    "orientation" => (v == "landscape") == (vw >= vh),
                    _ => false,
                };
                ok &= hit;
            } else if p == "print" {
                ok = false;
            }
        }
        let mut m = BTreeMap::new();
        m.insert(String::from("matches"), JsVal::Bool(ok));
        m.insert(String::from("media"), JsVal::Str(String::from(q)));
        m.insert(String::from("addListener"), native("noop", JsVal::Undefined));
        m.insert(String::from("removeListener"), native("noop", JsVal::Undefined));
        m.insert(String::from("addEventListener"), native("noop", JsVal::Undefined));
        m.insert(String::from("removeEventListener"), native("noop", JsVal::Undefined));
        new_obj(m)
    }

    fn do_fetch(&mut self, args: &[JsVal], dom: &mut DomSlot<'_>) -> JsVal {
        let first = arg(args, 0);
        let url = match &first {
            JsVal::Object(o) => o.borrow().get("href").or(o.borrow().get("url")).map(|v| v.to_js_string()).unwrap_or_default(),
            other => other.to_js_string(),
        };
        // A Request object passed as the first argument carries its own init.
        let mut method = String::from("GET");
        let mut headers: Vec<(String, String)> = Vec::new();
        let mut body: Option<String> = None;
        if let JsVal::Object(o) = &first {
            if o.borrow().contains_key("method") {
                self.read_request_init(&first, &mut method, &mut headers, &mut body);
            }
        }
        let init = arg(args, 1);
        self.read_request_init(&init, &mut method, &mut headers, &mut body);
        let base = dom.borrow().map(|d| d.url()).unwrap_or_default();
        let full = if base.is_empty() { url.clone() } else { crate::web::resolve_url(&base, &url) };
        let res = dom.borrow().and_then(|d| d.fetch_ex(&full, &method, &headers, body));
        match res {
            Some(r) => {
                let status = r.status;
                let mut m = BTreeMap::new();
                m.insert(String::from("__kind"), JsVal::Str(String::from("Response")));
                m.insert(String::from("ok"), JsVal::Bool((200..300).contains(&status)));
                m.insert(String::from("status"), JsVal::Num(status as f64));
                m.insert(String::from("statusText"), JsVal::Str(String::from(reason_phrase(status))));
                m.insert(String::from("url"), JsVal::Str(if r.url.is_empty() { full } else { r.url }));
                m.insert(String::from("redirected"), JsVal::Bool(r.redirected));
                m.insert(String::from("type"), JsVal::Str(String::from("basic")));
                m.insert(String::from("bodyUsed"), JsVal::Bool(false));
                m.insert(String::from("__body"), JsVal::Str(r.body));
                m.insert(String::from("headers"), headers_map(&r.headers));
                self.promise_resolved(new_obj(m))
            }
            None => {
                let e = self.make_error("TypeError", "Failed to fetch");
                self.promise_rejected(e)
            }
        }
    }

    /// Reads `{method, headers, body}` from a fetch init / Request object.
    fn read_request_init(&mut self, init: &JsVal, method: &mut String, headers: &mut Vec<(String, String)>, body: &mut Option<String>) {
        let o = match init {
            JsVal::Object(o) => o.clone(),
            _ => return,
        };
        let (m, h, b) = {
            let mm = o.borrow();
            (mm.get("method").cloned(), mm.get("headers").cloned(), mm.get("body").cloned())
        };
        if let Some(m) = m.filter(|v| !matches!(v, JsVal::Undefined | JsVal::Null)) {
            *method = m.to_js_string().to_ascii_uppercase();
        }
        if let Some(h) = h {
            for (k, v) in self.header_pairs(&h) {
                set_header(headers, &k, v);
            }
        }
        if let Some(b) = b.filter(|v| !matches!(v, JsVal::Undefined | JsVal::Null)) {
            let (text, ctype) = self.body_to_string(&b);
            if let Some(ct) = ctype {
                if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                    headers.push((String::from("Content-Type"), ct));
                }
            }
            *body = Some(text);
        }
    }

    /// Name/value pairs from a Headers object, plain object or array of pairs.
    fn header_pairs(&mut self, h: &JsVal) -> Vec<(String, String)> {
        let mut out = Vec::new();
        match h {
            JsVal::Object(o) if obj_kind(o).is_empty() => {
                let mm = o.borrow();
                for k in visible_keys(&mm) {
                    out.push((k.clone(), mm.get(&k).map(|v| v.to_js_string()).unwrap_or_default()));
                }
            }
            JsVal::Object(_) | JsVal::Array(_) => {
                for e in self.iter_values(h) {
                    if let JsVal::Array(p) = e {
                        let p = p.borrow();
                        out.push((arg(&p, 0).to_js_string(), arg(&p, 1).to_js_string()));
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// Serialises a request body; returns the implied Content-Type, if any.
    fn body_to_string(&mut self, b: &JsVal) -> (String, Option<String>) {
        if let JsVal::Object(o) = b {
            let kind = obj_kind(o);
            if kind == "Map" && o.borrow().contains_key("__form") {
                let boundary = format!("----OrbitFormBoundary{:016x}", (self.now_ms() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
                let mut out = String::new();
                for e in self.iter_values(b) {
                    if let JsVal::Array(p) = e {
                        let p = p.borrow();
                        let name = arg(&p, 0).to_js_string().replace('"', "%22");
                        out.push_str(&format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", boundary, name, arg(&p, 1).to_js_string()));
                    }
                }
                out.push_str(&format!("--{}--\r\n", boundary));
                return (out, Some(format!("multipart/form-data; boundary={}", boundary)));
            }
            if kind == "URLSearchParams" {
                let pairs: Vec<String> = self
                    .iter_values(b)
                    .into_iter()
                    .filter_map(|e| match e {
                        JsVal::Array(p) => {
                            let p = p.borrow();
                            Some(format!("{}={}", form_encode(&arg(&p, 0).to_js_string()), form_encode(&arg(&p, 1).to_js_string())))
                        }
                        _ => None,
                    })
                    .collect();
                return (pairs.join("&"), Some(String::from("application/x-www-form-urlencoded;charset=UTF-8")));
            }
            if kind == "Blob" || kind == "File" {
                return (o.borrow().get("__body").map(|v| v.to_js_string()).unwrap_or_default(), None);
            }
        }
        if let JsVal::Array(_) = b {
            // Uint8Array-like byte arrays
            let bytes: Vec<u8> = self.iter_values(b).iter().map(|v| v.to_num() as u8).collect();
            return (String::from_utf8_lossy(&bytes).into_owned(), None);
        }
        (b.to_js_string(), Some(String::from("text/plain;charset=UTF-8")))
    }

    // ───────────── construction ─────────────

    fn construct(&mut self, ctor: JsVal, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        match &ctor {
            JsVal::Func(f) => {
                if f.is_arrow {
                    return Err(type_error(String::from("una función flecha no es un constructor")));
                }
                let proto = self.ensure_prototype(f);
                let mut m = BTreeMap::new();
                m.insert(String::from("__proto__"), JsVal::Object(proto));
                // instances of classes extending Error behave like errors
                if self.extends_builtin(f) == Some(String::from("Error")) {
                    m.insert(String::from("__kind"), JsVal::Str(String::from("Error")));
                }
                let obj = new_obj(m);
                let r = self.call_js_func(f, obj.clone(), args, dom)?;
                Ok(if matches!(r, JsVal::Object(_) | JsVal::Array(_) | JsVal::DomElem(_)) { r } else { obj })
            }
            JsVal::Native(n) => {
                let name = n.name.clone();
                if let Some(b) = name.strip_prefix("fn:").or_else(|| name.strip_prefix("ns:")) {
                    let b = b.strip_prefix("window.").unwrap_or(b);
                    return self.construct_builtin(b, args, scopes, dom);
                }
                Err(type_error(format!("{} no es un constructor", name)))
            }
            other => Err(type_error(format!("{} no es un constructor", other.to_js_string()))),
        }
    }

    fn extends_builtin(&self, f: &JsFunc) -> Option<String> {
        let mut cur = f.props.borrow().get("__parent").cloned();
        for _ in 0..16 {
            match cur {
                Some(JsVal::Func(p)) => cur = p.props.borrow().get("__parent").cloned(),
                Some(JsVal::Native(n)) => {
                    let b = n.name.trim_start_matches("fn:");
                    return Some(String::from(if b.ends_with("Error") { "Error" } else { b }));
                }
                _ => return None,
            }
        }
        None
    }

    fn construct_builtin(&mut self, name: &str, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let first = arg(&args, 0);
        let kind_obj = |k: &str| -> BTreeMap<String, JsVal> {
            let mut m = BTreeMap::new();
            m.insert(String::from("__kind"), JsVal::Str(String::from(k)));
            m
        };
        Ok(match name {
            "Date" => {
                let t = match args.len() {
                    0 => self.now_ms(),
                    1 => match &first {
                        JsVal::Str(s) => parse_date(s),
                        other => other.to_num(),
                    },
                    _ => {
                        let g = |i: usize, d: f64| args.get(i).map(|v| v.to_num()).unwrap_or(d);
                        make_time(g(0, 1970.0), g(1, 0.0), g(2, 1.0), g(3, 0.0), g(4, 0.0), g(5, 0.0), g(6, 0.0))
                    }
                };
                let mut m = kind_obj("Date");
                m.insert(String::from("__t"), JsVal::Num(t));
                new_obj(m)
            }
            "Map" | "WeakMap" | "Headers" | "FormData" => {
                let mut m = kind_obj("Map");
                let (mut ks, mut vs) = (Vec::new(), Vec::new());
                let items: Vec<JsVal> = match &first {
                    JsVal::Object(o) if obj_kind(o).is_empty() && name == "Headers" => {
                        let mm = o.borrow();
                        visible_keys(&mm).into_iter().map(|k| new_arr(vec![JsVal::Str(k.clone()), mm.get(&k).cloned().unwrap_or(JsVal::Undefined)])).collect()
                    }
                    // new FormData(formElement): the fields the form would submit
                    JsVal::DomElem(id) if name == "FormData" => dom
                        .borrow()
                        .map(|d| d.form_entries_of(id))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(k, v)| new_arr(vec![JsVal::Str(k), JsVal::Str(v)]))
                        .collect(),
                    JsVal::Undefined | JsVal::Null => Vec::new(),
                    other => self.iter_values(other),
                };
                if name == "Headers" {
                    m.insert(String::from("__headers"), JsVal::Bool(true));
                }
                if name == "FormData" {
                    m.insert(String::from("__form"), JsVal::Bool(true));
                }
                let multi = name == "FormData";
                for e in items {
                    if let JsVal::Array(p) = e {
                        let p = p.borrow();
                        let k = if name == "Headers" { JsVal::Str(arg(&p, 0).to_js_string().to_ascii_lowercase()) } else { arg(&p, 0) };
                        if multi {
                            ks.push(k);
                            vs.push(arg(&p, 1));
                        } else if let Some(i) = ks.iter().position(|x| same_value_zero(x, &k)) {
                            vs[i] = arg(&p, 1);
                        } else {
                            ks.push(k);
                            vs.push(arg(&p, 1));
                        }
                    }
                }
                m.insert(String::from("__k"), new_arr(ks));
                m.insert(String::from("__v"), new_arr(vs));
                new_obj(m)
            }
            "Set" | "WeakSet" => {
                let mut m = kind_obj("Set");
                let mut vs: Vec<JsVal> = Vec::new();
                for v in self.iter_values(&first) {
                    if !vs.iter().any(|x| same_value_zero(x, &v)) {
                        vs.push(v);
                    }
                }
                m.insert(String::from("__v"), new_arr(vs));
                new_obj(m)
            }
            "WeakRef" => {
                let mut m = BTreeMap::new();
                m.insert(String::from("deref"), native("const", first));
                new_obj(m)
            }
            "Error" | "TypeError" | "RangeError" | "SyntaxError" | "ReferenceError" | "EvalError" | "URIError" | "AggregateError" => {
                let msg = if matches!(first, JsVal::Undefined) { String::new() } else { first.to_js_string() };
                let e = self.make_error(name, &msg);
                if let (JsVal::Object(o), JsVal::Object(opts)) = (&e, arg(&args, 1)) {
                    if let Some(c) = opts.borrow().get("cause") {
                        o.borrow_mut().insert(String::from("cause"), c.clone());
                    }
                }
                e
            }
            "RegExp" => {
                let (src, mut flags) = match &first {
                    JsVal::Object(o) if obj_kind(o) == "RegExp" => {
                        let m = o.borrow();
                        (m.get("source").map(|v| v.to_js_string()).unwrap_or_default(), m.get("flags").map(|v| v.to_js_string()).unwrap_or_default())
                    }
                    other => (other.to_js_string(), String::new()),
                };
                if let Some(f) = args.get(1).filter(|v| !matches!(v, JsVal::Undefined)) {
                    flags = f.to_js_string();
                }
                self.make_regex(&src, &flags)?
            }
            "Array" => {
                if args.len() == 1 {
                    if let JsVal::Num(n) = first {
                        return Ok(new_arr(vec![JsVal::Undefined; (n.max(0.0) as usize).min(1_000_000)]));
                    }
                }
                new_arr(args)
            }
            "Object" => match first {
                JsVal::Object(_) | JsVal::Array(_) => first,
                _ => new_obj(BTreeMap::new()),
            },
            "Number" => JsVal::Num(if args.is_empty() { 0.0 } else { first.to_num() }),
            "String" => JsVal::Str(if args.is_empty() { String::new() } else { first.to_js_string() }),
            "Boolean" => JsVal::Bool(first.is_truthy()),
            "Promise" => {
                let p = self.new_promise();
                let res = native("promise:resolve", JsVal::Object(p.clone()));
                let rej = native("promise:reject", JsVal::Object(p.clone()));
                match self.invoke_this(&first, JsVal::Undefined, vec![res, rej], scopes, dom) {
                    Ok(_) => {}
                    Err(JsErr::Throw(e)) => self.settle(&p, false, e, scopes, dom)?,
                    Err(f) => return Err(f),
                }
                JsVal::Object(p)
            }
            "URL" => {
                let base = arg(&args, 1);
                let raw = first.to_js_string();
                let href = if matches!(base, JsVal::Undefined) && raw.contains("://") {
                    raw
                } else {
                    let b = if matches!(base, JsVal::Undefined) { dom.borrow().map(|d| d.url()).unwrap_or_default() } else { base.to_js_string() };
                    crate::web::resolve_url(&b, &raw)
                };
                self.make_url(&href)
            }
            "URLSearchParams" => {
                let mut m = kind_obj("URLSearchParams");
                let (mut ks, mut vs) = (Vec::new(), Vec::new());
                match &first {
                    JsVal::Object(o) if obj_kind(o).is_empty() => {
                        let mm = o.borrow();
                        for k in visible_keys(&mm) {
                            ks.push(JsVal::Str(k.clone()));
                            vs.push(JsVal::Str(mm.get(&k).map(|v| v.to_js_string()).unwrap_or_default()));
                        }
                    }
                    JsVal::Undefined => {}
                    other => {
                        let s = other.to_js_string();
                        for pair in s.trim_start_matches('?').split('&').filter(|p| !p.is_empty()) {
                            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                            ks.push(JsVal::Str(decode_uri_component(k)));
                            vs.push(JsVal::Str(decode_uri_component(v)));
                        }
                    }
                }
                m.insert(String::from("__k"), new_arr(ks));
                m.insert(String::from("__v"), new_arr(vs));
                new_obj(m)
            }
            "Image" | "Audio" | "Option" => {
                let tag = match name {
                    "Image" => "img",
                    "Audio" => "audio",
                    _ => "option",
                };
                let id = dom.borrow().and_then(|d| d.create_element(tag));
                match id {
                    Some(id) => {
                        if name == "Option" {
                            if let Some(d) = dom.borrow() {
                                d.set_text(&id, first.to_js_string());
                                d.set_attr(&id, "value", arg_s(&args, 1));
                            }
                        }
                        JsVal::DomElem(id)
                    }
                    None => new_obj(BTreeMap::new()),
                }
            }
            "Event" | "CustomEvent" | "KeyboardEvent" | "MouseEvent" | "PointerEvent" | "InputEvent" | "FocusEvent" => {
                let mut m = kind_obj("Event");
                m.insert(String::from("type"), JsVal::Str(first.to_js_string()));
                m.insert(String::from("defaultPrevented"), JsVal::Bool(false));
                m.insert(String::from("bubbles"), JsVal::Bool(false));
                m.insert(String::from("timeStamp"), JsVal::Num(timer::uptime_ms() as f64));
                if let JsVal::Object(init) = arg(&args, 1) {
                    let im = init.borrow();
                    for k in visible_keys(&im) {
                        m.insert(k.clone(), im.get(&k).cloned().unwrap_or(JsVal::Undefined));
                    }
                }
                new_obj(m)
            }
            "IntersectionObserver" | "MutationObserver" | "ResizeObserver" | "PerformanceObserver" => {
                let mut m = kind_obj("Observer");
                m.insert(String::from("__type"), JsVal::Str(String::from(name)));
                m.insert(String::from("__cb"), first);
                new_obj(m)
            }
            "AbortController" => {
                let mut m = kind_obj("AbortController");
                let mut sig = kind_obj("AbortSignal");
                sig.insert(String::from("aborted"), JsVal::Bool(false));
                m.insert(String::from("signal"), new_obj(sig));
                new_obj(m)
            }
            "TextEncoder" | "TextDecoder" | "XMLHttpRequest" => {
                let mut m = kind_obj(name);
                if name == "XMLHttpRequest" {
                    m.insert(String::from("readyState"), JsVal::Num(0.0));
                    m.insert(String::from("status"), JsVal::Num(0.0));
                    m.insert(String::from("responseText"), JsVal::Str(String::new()));
                    m.insert(String::from("response"), JsVal::Str(String::new()));
                }
                m.insert(String::from("encoding"), JsVal::Str(String::from("utf-8")));
                new_obj(m)
            }
            "Intl.NumberFormat" | "Intl.DateTimeFormat" | "Intl.RelativeTimeFormat" | "Intl.PluralRules" | "Intl.Collator" => {
                let mut m = kind_obj(name);
                m.insert(String::from("__opts"), arg(&args, 1));
                new_obj(m)
            }
            "Function" => return Err(type_error(String::from("Function() no está soportado"))),
            "HTMLElement" | "Element" | "Node" => new_obj(BTreeMap::new()),
            _ => return Err(type_error(format!("{} no es un constructor", name))),
        })
    }

    fn make_url(&self, href: &str) -> JsVal {
        let mut m = BTreeMap::new();
        m.insert(String::from("__kind"), JsVal::Str(String::from("URL")));
        let (proto, rest) = href.split_once("://").unwrap_or(("", href));
        let (hostpart, path_q) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (path_q, hash) = match path_q.find('#') {
            Some(i) => (&path_q[..i], &path_q[i..]),
            None => (path_q, ""),
        };
        let (path, search) = match path_q.find('?') {
            Some(i) => (&path_q[..i], &path_q[i..]),
            None => (path_q, ""),
        };
        let (hostname, port) = hostpart.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).unwrap_or((hostpart, ""));
        let s = |x: &str| JsVal::Str(String::from(x));
        m.insert(String::from("href"), s(href));
        m.insert(String::from("protocol"), JsVal::Str(format!("{}:", proto)));
        m.insert(String::from("host"), s(hostpart));
        m.insert(String::from("hostname"), s(hostname));
        m.insert(String::from("port"), s(port));
        m.insert(String::from("pathname"), s(if path.is_empty() { "/" } else { path }));
        m.insert(String::from("search"), s(search));
        m.insert(String::from("hash"), s(hash));
        m.insert(String::from("origin"), JsVal::Str(format!("{}://{}", proto, hostpart)));
        let mut sp = BTreeMap::new();
        sp.insert(String::from("__kind"), JsVal::Str(String::from("URLSearchParams")));
        let (mut ks, mut vs) = (Vec::new(), Vec::new());
        for pair in search.trim_start_matches('?').split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            ks.push(JsVal::Str(decode_uri_component(k)));
            vs.push(JsVal::Str(decode_uri_component(v)));
        }
        sp.insert(String::from("__k"), new_arr(ks));
        sp.insert(String::from("__v"), new_arr(vs));
        m.insert(String::from("searchParams"), new_obj(sp));
        new_obj(m)
    }

    fn make_regex(&mut self, src: &str, flags: &str) -> Result<JsVal, JsErr> {
        // validate now so syntax errors surface at creation
        if let Err(e) = self.regex_cached(src, flags) {
            return Err(JsErr::Throw(JsVal::Str(format!("SyntaxError: expresión regular inválida /{}/: {}", src, e))));
        }
        let mut m = BTreeMap::new();
        m.insert(String::from("__kind"), JsVal::Str(String::from("RegExp")));
        m.insert(String::from("source"), JsVal::Str(String::from(src)));
        m.insert(String::from("flags"), JsVal::Str(String::from(flags)));
        m.insert(String::from("global"), JsVal::Bool(flags.contains('g')));
        m.insert(String::from("ignoreCase"), JsVal::Bool(flags.contains('i')));
        m.insert(String::from("multiline"), JsVal::Bool(flags.contains('m')));
        m.insert(String::from("sticky"), JsVal::Bool(flags.contains('y')));
        m.insert(String::from("lastIndex"), JsVal::Num(0.0));
        Ok(new_obj(m))
    }

    fn regex_cached(&mut self, src: &str, flags: &str) -> Result<Rc<JsRegex>, String> {
        let key = format!("{}\u{0}{}", src, flags);
        if let Some(r) = self.regex_cache.get(&key) {
            return Ok(r.clone());
        }
        let r = Rc::new(JsRegex::new(src, flags)?);
        if self.regex_cache.len() > 256 {
            self.regex_cache.clear();
        }
        self.regex_cache.insert(key, r.clone());
        Ok(r)
    }

    // ───────────── classes ─────────────

    fn eval_class(&mut self, name: &Option<String>, parent: &Option<Box<Expr>>, members: &[ClassMember], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let parent_val = match parent {
            Some(p) => Some(self.eval_expr(p, scopes, dom)?),
            None => None,
        };
        let ctor_m = members.iter().find(|m| m.kind == 0 && !m.is_static && m.name == "constructor" && m.computed.is_none());
        let ctor = match ctor_m.and_then(|m| m.value.as_ref()) {
            Some(Expr::FnExpr { params, body, .. }) => self.mk_func(name.clone(), params, body, scopes, false, false),
            _ => {
                if parent_val.is_some() {
                    let body = vec![Stmt::Expr(Expr::SuperCall(vec![Expr::Spread(Box::new(Expr::Ident(String::from("args"))))]))];
                    self.mk_func(name.clone(), &[String::from("...args")], &body, scopes, false, false)
                } else {
                    self.mk_func(name.clone(), &[], &[], scopes, false, false)
                }
            }
        };
        let JsVal::Func(cf) = &ctor else { unreachable!() };
        let proto = self.ensure_prototype(cf);
        cf.props.borrow_mut().insert(String::from("__classctor"), JsVal::Bool(true));
        let parent_proto = match &parent_val {
            Some(JsVal::Func(pf)) => Some(JsVal::Object(self.ensure_prototype(pf))),
            _ => None,
        };
        if let Some(pv) = &parent_val {
            if !matches!(pv, JsVal::Null | JsVal::Undefined) {
                cf.props.borrow_mut().insert(String::from("__parent"), pv.clone());
            }
            if let Some(pp) = &parent_proto {
                proto.borrow_mut().insert(String::from("__proto__"), pp.clone());
            }
        }
        if let Some(pp) = &parent_proto {
            cf.props.borrow_mut().insert(String::from("__home"), pp.clone());
        }
        // methods / accessors
        let mut field_stmts: Vec<Stmt> = Vec::new();
        let mut statics: Vec<&ClassMember> = Vec::new();
        for m in members {
            if m.kind == 0 && !m.is_static && m.name == "constructor" && m.computed.is_none() {
                continue;
            }
            let key = match &m.computed {
                Some(c) => self.eval_expr(c, scopes, dom)?.to_js_string(),
                None => m.name.clone(),
            };
            if m.kind == 3 && !m.is_static {
                let target = if m.computed.is_some() {
                    Expr::Index(Box::new(Expr::Ident(String::from("this"))), Box::new(Expr::Val(JsVal::Str(key))))
                } else {
                    Expr::Member(Box::new(Expr::Ident(String::from("this"))), key)
                };
                field_stmts.push(Stmt::Expr(Expr::Assign(Box::new(target), AssignOp::Set, Box::new(m.value.clone().unwrap_or(Expr::Val(JsVal::Undefined))))));
                continue;
            }
            if m.is_static && (m.kind == 3 || m.kind == 4) {
                statics.push(m);
                continue;
            }
            let fval = match &m.value {
                Some(Expr::FnExpr { params, body, is_async, .. }) => self.mk_func(Some(key.clone()), params, body, scopes, false, *is_async),
                _ => continue,
            };
            if let JsVal::Func(mf) = &fval {
                let home = if m.is_static { parent_val.clone() } else { parent_proto.clone() };
                if let Some(h) = home {
                    mf.props.borrow_mut().insert(String::from("__home"), h);
                }
            }
            let k = match m.kind {
                1 => format!("__get_{}", key),
                2 => format!("__set_{}", key),
                _ => key,
            };
            if m.is_static {
                cf.props.borrow_mut().insert(k, fval);
            } else {
                proto.borrow_mut().insert(k, fval);
            }
        }
        if !field_stmts.is_empty() {
            let ff = self.mk_func(None, &[], &field_stmts, scopes, false, false);
            if let JsVal::Func(ffn) = &ff {
                if let Some(pp) = &parent_proto {
                    ffn.props.borrow_mut().insert(String::from("__home"), pp.clone());
                }
            }
            cf.props.borrow_mut().insert(String::from("__fields"), ff);
        }
        // static fields and blocks run with this = class
        for m in statics {
            if m.kind == 4 {
                if let Some(Expr::FnExpr { params, body, .. }) = &m.value {
                    let f = self.mk_func(None, params, body, scopes, false, false);
                    self.invoke_this(&f, ctor.clone(), Vec::new(), scopes, dom)?;
                }
                continue;
            }
            let v = match &m.value {
                Some(e) => {
                    let f = self.mk_func(None, &[], &[Stmt::Return(Some(e.clone()))], scopes, false, false);
                    self.invoke_this(&f, ctor.clone(), Vec::new(), scopes, dom)?
                }
                None => JsVal::Undefined,
            };
            cf.props.borrow_mut().insert(m.name.clone(), v);
        }
        Ok(ctor)
    }

    fn super_call(&mut self, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let callee = self.lookup_var(scopes, "__callee");
        let this = self.read_ident(scopes, "this");
        let Some(JsVal::Func(cf)) = callee else { return Ok(JsVal::Undefined) };
        let parent = cf.props.borrow().get("__parent").cloned();
        match parent {
            Some(JsVal::Func(pf)) => {
                self.call_js_func(&pf, this.clone(), args, dom)?;
            }
            Some(JsVal::Native(n)) => {
                let b = n.name.trim_start_matches("fn:").to_string();
                if let JsVal::Object(o) = &this {
                    if b.ends_with("Error") {
                        let msg = args.first().map(|v| v.to_js_string()).unwrap_or_default();
                        let cls = cf.name.clone().unwrap_or(b.clone());
                        let mut m = o.borrow_mut();
                        m.insert(String::from("__kind"), JsVal::Str(String::from("Error")));
                        m.insert(String::from("message"), JsVal::Str(msg.clone()));
                        m.insert(String::from("name"), JsVal::Str(cls.clone()));
                        m.insert(String::from("stack"), JsVal::Str(format!("{}: {}\n    at <anonymous>", cls, msg)));
                    } else if matches!(b.as_str(), "Map" | "Set" | "Array" | "Promise") {
                        if let JsVal::Object(base) = self.construct_builtin(&b, args, scopes, dom)? {
                            let bm = base.borrow().clone();
                            let mut m = o.borrow_mut();
                            for (k, v) in bm {
                                m.insert(k, v);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let fields = cf.props.borrow().get("__fields").cloned();
        if let Some(JsVal::Func(ff)) = fields {
            self.call_js_func(&ff, this, Vec::new(), dom)?;
        }
        Ok(JsVal::Undefined)
    }

    fn super_member(&mut self, prop: &str, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        match self.lookup_var(scopes, "__home") {
            Some(JsVal::Object(h)) => {
                if let Some(v) = proto_get(&h, prop) {
                    return Ok(v);
                }
                if let Some(g) = proto_get(&h, &format!("__get_{}", prop)) {
                    let this = self.read_ident(scopes, "this");
                    return self.invoke_this(&g, this, Vec::new(), scopes, dom);
                }
                Ok(JsVal::Undefined)
            }
            Some(f @ JsVal::Func(_)) => self.get_prop(&f, prop, scopes, dom),
            _ => Ok(JsVal::Undefined),
        }
    }

    fn instance_of(&mut self, l: &JsVal, r_expr: &Expr, r: &JsVal) -> bool {
        let bname = match (r, r_expr) {
            (JsVal::Native(n), _) => Some(n.name.trim_start_matches("fn:").trim_start_matches("ns:").to_string()),
            (JsVal::Undefined, Expr::Ident(n)) => Some(n.clone()),
            _ => None,
        };
        if let Some(b) = bname {
            return match (b.as_str(), l) {
                ("Array", JsVal::Array(_)) => true,
                ("Object", JsVal::Object(_) | JsVal::Array(_) | JsVal::Func(_)) => true,
                ("Function", JsVal::Func(_) | JsVal::Native(_)) => true,
                ("HTMLElement" | "Element" | "Node" | "EventTarget", JsVal::DomElem(_)) => true,
                (k, JsVal::DomElem(_)) if k.starts_with("HTML") => true,
                (k, JsVal::Object(o)) => {
                    let ok = obj_kind(o);
                    ok == k || (ok == "Error" && (k == "Error" || o.borrow().get("name").map(|n| n.to_js_string() == k).unwrap_or(false)))
                        || (k == "Event" && ok == "Event")
                }
                _ => false,
            };
        }
        if let (JsVal::Func(f), JsVal::Object(o)) = (r, l) {
            let target = self.ensure_prototype(f);
            let mut cur = o.borrow().get("__proto__").cloned();
            for _ in 0..64 {
                match cur {
                    Some(JsVal::Object(p)) => {
                        if Rc::ptr_eq(&p, &target) {
                            return true;
                        }
                        cur = p.borrow().get("__proto__").cloned();
                    }
                    _ => return false,
                }
            }
        }
        false
    }

    fn eval_object_ex(&mut self, fields: &[ObjField], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let mut map = BTreeMap::new();
        for f in fields {
            match f {
                ObjField::Kv(k, e) => {
                    let v = self.eval_expr(e, scopes, dom)?;
                    if k == "__proto__" {
                        map.insert(k.clone(), v);
                    } else {
                        obj_insert(&mut map, k.clone(), v);
                    }
                }
                ObjField::Computed(ke, e) => {
                    let k = self.eval_expr(ke, scopes, dom)?.to_js_string();
                    let v = self.eval_expr(e, scopes, dom)?;
                    obj_insert(&mut map, k, v);
                }
                ObjField::Spread(e) => {
                    let v = self.eval_expr(e, scopes, dom)?;
                    match &v {
                        JsVal::Object(o) => {
                            let m = o.borrow();
                            for k in visible_keys(&m) {
                                obj_insert(&mut map, k.clone(), m.get(&k).cloned().unwrap_or(JsVal::Undefined));
                            }
                        }
                        JsVal::Array(a) => {
                            for (i, x) in a.borrow().iter().enumerate() {
                                obj_insert(&mut map, format!("{}", i), x.clone());
                            }
                        }
                        JsVal::Str(s) => {
                            for (i, c) in s.chars().enumerate() {
                                obj_insert(&mut map, format!("{}", i), JsVal::Str(c.to_string()));
                            }
                        }
                        _ => {}
                    }
                }
                ObjField::Getter(k, e) => {
                    let v = self.eval_expr(e, scopes, dom)?;
                    map.insert(format!("__get_{}", k), v);
                    if let Some(JsVal::Array(o)) = map.get("__order") {
                        o.borrow_mut().push(JsVal::Str(k.clone()));
                    }
                }
                ObjField::Setter(k, e) => {
                    let v = self.eval_expr(e, scopes, dom)?;
                    map.insert(format!("__set_{}", k), v);
                }
            }
        }
        Ok(new_obj(map))
    }
}

fn parse_float_prefix(s: &str) -> f64 {
    let t = s.trim_start();
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    if t[i..].starts_with("Infinity") {
        return if b.first() == Some(&b'-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let save = i;
        i += 1;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        if i < b.len() && b[i].is_ascii_digit() {
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        } else {
            i = save;
        }
    }
    t[..i].parse::<f64>().unwrap_or(f64::NAN)
}

fn encode_uri(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b";,/?:@&=+$-_.!~*'()#".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Sets (replaces) a request header, case-insensitively.
fn set_header(h: &mut Vec<(String, String)>, k: &str, v: String) {
    if let Some(e) = h.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(k)) {
        e.1 = v;
    } else {
        h.push((String::from(k), v));
    }
}

/// `application/x-www-form-urlencoded` encoding of one name or value.
fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// A Headers object (Map kind, lowercase names) for a response.
fn headers_map(hs: &[(String, String)]) -> JsVal {
    let (mut ks, mut vs): (Vec<JsVal>, Vec<JsVal>) = (Vec::new(), Vec::new());
    for (k, v) in hs {
        let k = k.to_ascii_lowercase();
        if k == "set-cookie" || k == "set-cookie2" {
            continue;
        }
        if let Some(i) = ks.iter().position(|x| matches!(x, JsVal::Str(s) if *s == k)) {
            let prev = vs[i].to_js_string();
            vs[i] = JsVal::Str(format!("{}, {}", prev, v));
        } else {
            ks.push(JsVal::Str(k));
            vs.push(JsVal::Str(v.clone()));
        }
    }
    let mut h = BTreeMap::new();
    h.insert(String::from("__kind"), JsVal::Str(String::from("Map")));
    h.insert(String::from("__headers"), JsVal::Bool(true));
    h.insert(String::from("__k"), new_arr(ks));
    h.insert(String::from("__v"), new_arr(vs));
    new_obj(h)
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

fn b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match B64.iter().position(|&x| x == c) {
            Some(v) => v as u32,
            None => continue,
        };
        buf = buf << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    out
}

// ───────────────────────────── properties, calls, builtins ─────────────────────────────

const OBJECT_NS: &[&str] = &[
    "Math", "JSON", "console", "document", "window", "globalThis", "self", "location", "localStorage", "sessionStorage",
    "navigator", "performance", "crypto", "history", "Reflect", "Intl", "screen", "CSS", "customElements",
];

fn kind_method(kind: &str, p: &str) -> bool {
    let list: &[&str] = match kind {
        "Map" => &["get", "set", "has", "delete", "clear", "forEach", "keys", "values", "entries"],
        "Set" => &["add", "has", "delete", "clear", "forEach", "keys", "values", "entries", "union", "intersection", "difference", "isSubsetOf"],
        "Date" => return p.starts_with("get") || p.starts_with("set") || p.starts_with("to") || p == "valueOf",
        "RegExp" => &["test", "exec", "toString"],
        "Promise" => &["then", "catch", "finally"],
        "Response" => &["json", "text", "blob", "arrayBuffer", "clone", "formData"],
        "Observer" => &["observe", "unobserve", "disconnect", "takeRecords"],
        "Event" => &["preventDefault", "stopPropagation", "stopImmediatePropagation", "composedPath", "initEvent"],
        "AbortController" => &["abort"],
        "TextEncoder" => &["encode"],
        "TextDecoder" => &["decode"],
        "XMLHttpRequest" => &[
            "open", "send", "setRequestHeader", "getResponseHeader", "getAllResponseHeaders", "abort", "addEventListener",
            "removeEventListener", "overrideMimeType",
        ],
        "URLSearchParams" => &["get", "getAll", "set", "has", "append", "delete", "toString", "forEach", "keys", "values", "entries", "sort"],
        "URL" => &["toString", "toJSON"],
        "MatchArray" => ARRAY_METHODS,
        "Animation" => &["play", "pause", "cancel", "finish", "reverse", "addEventListener"],
        k if k.starts_with("Intl.") => &["format", "formatToParts", "select", "compare", "resolvedOptions", "formatRange"],
        _ => &[],
    };
    list.contains(&p) || matches!(p, "hasOwnProperty" | "toString" | "valueOf" | "isPrototypeOf" | "propertyIsEnumerable" | "toLocaleString")
}

fn prop_index(prop: &str) -> Option<usize> {
    if prop.is_empty() || prop.len() > 9 || !prop.bytes().all(|b| b.is_ascii_digit()) || (prop.len() > 1 && prop.starts_with('0')) {
        return None;
    }
    prop.parse().ok()
}

fn key_of(v: &JsVal) -> String {
    v.to_js_string()
}

fn rect_obj(x: f64, y: f64, w: f64, h: f64) -> JsVal {
    let mut m = BTreeMap::new();
    for (k, v) in [("x", x), ("y", y), ("left", x), ("top", y), ("width", w), ("height", h), ("right", x + w), ("bottom", y + h)] {
        m.insert(String::from(k), JsVal::Num(v));
    }
    new_obj(m)
}

/// console-style rendering of values.
fn inspect(v: &JsVal, depth: usize, top: bool) -> String {
    match v {
        JsVal::Str(s) => {
            if top {
                s.clone()
            } else {
                format!("'{}'", s)
            }
        }
        JsVal::Array(a) => {
            if depth > 3 {
                return String::from("[Array]");
            }
            let a = a.borrow();
            let parts: Vec<String> = a.iter().take(100).map(|x| inspect(x, depth + 1, false)).collect();
            format!("[{}{}]", parts.join(", "), if a.len() > 100 { ", …" } else { "" })
        }
        JsVal::Object(o) => {
            let kind = obj_kind(o);
            match kind.as_str() {
                "Date" | "RegExp" | "Error" | "URL" => return v.to_js_string(),
                "Promise" => {
                    let m = o.borrow();
                    let st = m.get("__state").map(|s| s.to_js_string()).unwrap_or_default();
                    return format!("Promise {{ <{}> }}", st);
                }
                "Map" | "Set" | "URLSearchParams" => {
                    let m = o.borrow();
                    let n = match m.get("__v") {
                        Some(JsVal::Array(a)) => a.borrow().len(),
                        _ => 0,
                    };
                    return format!("{}({})", kind, n);
                }
                _ => {}
            }
            if depth > 3 {
                return String::from("[Object]");
            }
            let m = o.borrow();
            let keys = visible_keys(&m);
            let parts: Vec<String> = keys
                .iter()
                .take(60)
                .map(|k| format!("{}: {}", k, inspect(m.get(k).unwrap_or(&JsVal::Undefined), depth + 1, false)))
                .collect();
            if parts.is_empty() {
                String::from("{}")
            } else {
                format!("{{ {} }}", parts.join(", "))
            }
        }
        JsVal::Func(f) => format!("ƒ {}()", f.name.clone().unwrap_or_default()),
        JsVal::Native(n) => format!("ƒ {}()", n.name.rsplit(['.', ':']).next().unwrap_or("")),
        JsVal::DomElem(id) => format!("<{}>", id),
        other => other.to_js_string(),
    }
}

fn json_pretty(v: &JsVal, ind: &str, level: usize) -> String {
    if level > 12 {
        return String::from("null");
    }
    let pad = ind.repeat(level + 1);
    let end = ind.repeat(level);
    match v {
        JsVal::Array(a) => {
            let a = a.borrow();
            if a.is_empty() {
                return String::from("[]");
            }
            let parts: Vec<String> = a.iter().map(|x| format!("{}{}", pad, json_pretty(x, ind, level + 1))).collect();
            format!("[\n{}\n{}]", parts.join(",\n"), end)
        }
        JsVal::Object(o) if obj_kind(o).is_empty() => {
            let m = o.borrow();
            let keys: Vec<String> = visible_keys(&m)
                .into_iter()
                .filter(|k| !matches!(m.get(k), Some(JsVal::Undefined | JsVal::Func(_) | JsVal::Native(_))))
                .collect();
            if keys.is_empty() {
                return String::from("{}");
            }
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{}{}: {}", pad, json_stringify(&JsVal::Str(k.clone()), 0), json_pretty(m.get(k).unwrap_or(&JsVal::Null), ind, level + 1)))
                .collect();
            format!("{{\n{}\n{}}}", parts.join(",\n"), end)
        }
        other => json_stringify(other, 0),
    }
}

fn sort_vals(items: &mut Vec<JsVal>, cmp: &mut dyn FnMut(&JsVal, &JsVal) -> Result<f64, JsErr>) -> Result<(), JsErr> {
    // stable merge sort with a fallible comparator
    let n = items.len();
    if n < 2 {
        return Ok(());
    }
    let mut src = core::mem::take(items);
    let mut buf: Vec<JsVal> = Vec::with_capacity(n);
    let mut width = 1;
    while width < n {
        buf.clear();
        let mut i = 0;
        while i < n {
            let mid = (i + width).min(n);
            let hi = (i + 2 * width).min(n);
            let (mut a, mut b) = (i, mid);
            while a < mid && b < hi {
                if cmp(&src[b], &src[a])? < 0.0 {
                    buf.push(src[b].clone());
                    b += 1;
                } else {
                    buf.push(src[a].clone());
                    a += 1;
                }
            }
            buf.extend_from_slice(&src[a..mid]);
            buf.extend_from_slice(&src[b..hi]);
            i = hi;
        }
        core::mem::swap(&mut src, &mut buf);
        width *= 2;
    }
    *items = src;
    Ok(())
}

fn default_cmp(a: &JsVal, b: &JsVal) -> f64 {
    match (a, b) {
        (JsVal::Undefined, JsVal::Undefined) => 0.0,
        (JsVal::Undefined, _) => 1.0,
        (_, JsVal::Undefined) => -1.0,
        _ => match a.to_js_string().cmp(&b.to_js_string()) {
            core::cmp::Ordering::Less => -1.0,
            core::cmp::Ordering::Equal => 0.0,
            core::cmp::Ordering::Greater => 1.0,
        },
    }
}

fn norm_index(v: Option<&JsVal>, len: usize, def: usize) -> usize {
    match v {
        None | Some(JsVal::Undefined) => def,
        Some(x) => {
            let n = x.to_num();
            if n.is_nan() {
                0
            } else if n < 0.0 {
                let r = len as f64 + js_trunc(n);
                if r < 0.0 { 0 } else { r as usize }
            } else {
                (js_trunc(n).min(len as f64)) as usize
            }
        }
    }
}

fn flatten_into(out: &mut Vec<JsVal>, items: &[JsVal], depth: f64) {
    for it in items {
        match it {
            JsVal::Array(inner) if depth >= 1.0 => flatten_into(out, &inner.borrow().clone(), depth - 1.0),
            other => out.push(other.clone()),
        }
    }
}

fn expand_replacement(tpl: &str, m: &[char], caps: &[Option<(usize, usize)>], t: &[char], names: &[(String, usize)]) -> String {
    let cap_str = |i: usize| -> String { caps.get(i).copied().flatten().map(|(a, b)| t[a..b].iter().collect()).unwrap_or_default() };
    let (ms, me) = caps[0].unwrap_or((0, 0));
    let c: Vec<char> = tpl.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '$' && i + 1 < c.len() {
            let n = c[i + 1];
            match n {
                '$' => {
                    out.push('$');
                    i += 2;
                    continue;
                }
                '&' => {
                    out.extend(m.iter());
                    i += 2;
                    continue;
                }
                '`' => {
                    out.extend(t[..ms].iter());
                    i += 2;
                    continue;
                }
                '\'' => {
                    out.extend(t[me..].iter());
                    i += 2;
                    continue;
                }
                '<' => {
                    if let Some(close) = c[i + 2..].iter().position(|&x| x == '>') {
                        let name: String = c[i + 2..i + 2 + close].iter().collect();
                        if let Some((_, gi)) = names.iter().find(|(n, _)| *n == name) {
                            out.push_str(&cap_str(*gi));
                        }
                        i += 3 + close;
                        continue;
                    }
                }
                d if d.is_ascii_digit() => {
                    let mut num = d as usize - '0' as usize;
                    let mut used = 2;
                    if i + 2 < c.len() && c[i + 2].is_ascii_digit() {
                        let two = num * 10 + (c[i + 2] as usize - '0' as usize);
                        if two < caps.len() {
                            num = two;
                            used = 3;
                        }
                    }
                    if num > 0 && num < caps.len() {
                        out.push_str(&cap_str(num));
                        i += used;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

impl JsEngine {
    fn regex_of(&mut self, v: &JsVal) -> Result<Option<(Rc<JsRegex>, ObjMap)>, JsErr> {
        if let JsVal::Object(o) = v {
            if obj_kind(o) == "RegExp" {
                let (src, flags) = {
                    let m = o.borrow();
                    (m.get("source").map(|v| v.to_js_string()).unwrap_or_default(), m.get("flags").map(|v| v.to_js_string()).unwrap_or_default())
                };
                let r = self.regex_cached(&src, &flags).map_err(|e| JsErr::Throw(JsVal::Str(format!("SyntaxError: {}", e))))?;
                return Ok(Some((r, o.clone())));
            }
        }
        Ok(None)
    }

    fn match_obj(&self, caps: &[Option<(usize, usize)>], t: &[char], re: &JsRegex) -> JsVal {
        let mut m = BTreeMap::new();
        m.insert(String::from("__kind"), JsVal::Str(String::from("MatchArray")));
        for (i, c) in caps.iter().enumerate() {
            let v = match c {
                Some((a, b)) => JsVal::Str(t[*a..*b].iter().collect()),
                None => JsVal::Undefined,
            };
            m.insert(format!("{}", i), v);
        }
        m.insert(String::from("length"), JsVal::Num(caps.len() as f64));
        m.insert(String::from("index"), JsVal::Num(caps[0].map(|c| c.0).unwrap_or(0) as f64));
        m.insert(String::from("input"), JsVal::Str(t.iter().collect()));
        if re.names.is_empty() {
            m.insert(String::from("groups"), JsVal::Undefined);
        } else {
            let mut g = BTreeMap::new();
            for (n, i) in &re.names {
                let v = match caps.get(*i).copied().flatten() {
                    Some((a, b)) => JsVal::Str(t[a..b].iter().collect()),
                    None => JsVal::Undefined,
                };
                obj_insert(&mut g, n.clone(), v);
            }
            m.insert(String::from("groups"), new_obj(g));
        }
        new_obj(m)
    }

    /// RegExp.prototype.exec semantics (honours lastIndex for g/y).
    fn regex_exec(&mut self, re: &JsRegex, ro: &ObjMap, s: &str) -> JsVal {
        let t: Vec<char> = s.chars().collect();
        let (global, sticky) = {
            let m = ro.borrow();
            let f = m.get("flags").map(|v| v.to_js_string()).unwrap_or_default();
            (f.contains('g'), f.contains('y'))
        };
        let start = if global || sticky { ro.borrow().get("lastIndex").map(|v| v.to_num()).unwrap_or(0.0).max(0.0) as usize } else { 0 };
        if start > t.len() {
            ro.borrow_mut().insert(String::from("lastIndex"), JsVal::Num(0.0));
            return JsVal::Null;
        }
        match re.exec(&t, start, sticky) {
            Some(caps) => {
                if global || sticky {
                    let (a, b) = caps[0].unwrap_or((0, 0));
                    let next = if b == a { b + 1 } else { b };
                    ro.borrow_mut().insert(String::from("lastIndex"), JsVal::Num(next as f64));
                }
                self.match_obj(&caps, &t, re)
            }
            None => {
                if global || sticky {
                    ro.borrow_mut().insert(String::from("lastIndex"), JsVal::Num(0.0));
                }
                JsVal::Null
            }
        }
    }

    /// All matches (for g-flag operations): (caps) in order.
    fn regex_all(re: &JsRegex, t: &[char]) -> Vec<Vec<Option<(usize, usize)>>> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos <= t.len() && out.len() < 10_000 {
            match re.exec(t, pos, false) {
                Some(c) => {
                    let (a, b) = c[0].unwrap_or((pos, pos));
                    pos = if b == a { b + 1 } else { b };
                    out.push(c);
                }
                None => break,
            }
        }
        out
    }

    // ───────────── property read ─────────────

    fn get_prop(&mut self, obj: &JsVal, prop: &str, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        Ok(match obj {
            JsVal::Array(a) => {
                if prop == "length" {
                    return Ok(JsVal::Num(a.borrow().len() as f64));
                }
                if let Some(i) = prop_index(prop) {
                    return Ok(a.borrow().get(i).cloned().unwrap_or(JsVal::Undefined));
                }
                if ARRAY_METHODS.contains(&prop) {
                    return Ok(native(&format!("method:{}", prop), obj.clone()));
                }
                JsVal::Undefined
            }
            JsVal::Str(s) => {
                if prop == "length" {
                    return Ok(JsVal::Num(s.chars().count() as f64));
                }
                if let Some(i) = prop_index(prop) {
                    return Ok(s.chars().nth(i).map(|c| JsVal::Str(c.to_string())).unwrap_or(JsVal::Undefined));
                }
                if STRING_METHODS.contains(&prop) {
                    return Ok(native(&format!("method:{}", prop), obj.clone()));
                }
                JsVal::Undefined
            }
            JsVal::Num(_) | JsVal::Bool(_) => {
                if matches!(prop, "toFixed" | "toString" | "toPrecision" | "toExponential" | "toLocaleString" | "valueOf") {
                    native(&format!("method:{}", prop), obj.clone())
                } else {
                    JsVal::Undefined
                }
            }
            JsVal::Undefined | JsVal::Null => {
                return Err(type_error(format!("no se puede leer '{}' de {}", prop, obj.to_js_string())));
            }
            JsVal::Object(map) => {
                if let Some(v) = proto_get(map, prop) {
                    return Ok(v);
                }
                if let Some(g) = proto_get(map, &format!("__get_{}", prop)) {
                    return self.invoke_this(&g, obj.clone(), Vec::new(), scopes, dom);
                }
                let kind = obj_kind(map);
                if kind == "ProtoOf" {
                    return Ok(native(&format!("proto:{}", prop), JsVal::Undefined));
                }
                if prop == "size" && matches!(kind.as_str(), "Map" | "Set" | "URLSearchParams") {
                    let n = match map.borrow().get("__v") {
                        Some(JsVal::Array(a)) => a.borrow().len(),
                        _ => 0,
                    };
                    return Ok(JsVal::Num(n as f64));
                }
                if kind == "URLSearchParams" && prop == "href" {
                    return self.call_method(obj.clone(), "toString", Vec::new(), scopes, dom);
                }
                if kind_method(&kind, prop) {
                    return Ok(native(&format!("method:{}", prop), obj.clone()));
                }
                JsVal::Undefined
            }
            JsVal::Func(f) => {
                if let Some(v) = f.props.borrow().get(prop) {
                    return Ok(v.clone());
                }
                match prop {
                    "prototype" => return Ok(JsVal::Object(self.ensure_prototype(f))),
                    "name" => return Ok(JsVal::Str(f.name.clone().unwrap_or_default())),
                    "length" => return Ok(JsVal::Num(f.params.iter().filter(|p| !p.starts_with("...")).count() as f64)),
                    "call" | "apply" | "bind" | "toString" => return Ok(native(&format!("method:{}", prop), obj.clone())),
                    _ => {}
                }
                if let Some(g) = f.props.borrow().get(&format!("__get_{}", prop)).cloned() {
                    return self.invoke_this(&g, obj.clone(), Vec::new(), scopes, dom);
                }
                // static inheritance
                let parent = f.props.borrow().get("__parent").cloned();
                match parent {
                    Some(p @ (JsVal::Func(_) | JsVal::Native(_))) => return self.get_prop(&p, prop, scopes, dom),
                    _ => JsVal::Undefined,
                }
            }
            JsVal::Native(n) => {
                if matches!(prop, "call" | "apply" | "bind") {
                    return Ok(native(&format!("method:{}", prop), obj.clone()));
                }
                if let Some(rest) = n.name.strip_prefix("ns:").or_else(|| n.name.strip_prefix("fn:")) {
                    if !rest.contains('.') {
                        return self.ns_prop(rest, prop, scopes, dom);
                    }
                }
                match prop {
                    "name" => JsVal::Str(String::from(n.name.rsplit(['.', ':']).next().unwrap_or(""))),
                    "length" => JsVal::Num(0.0),
                    "toString" => native("method:toString", obj.clone()),
                    _ => JsVal::Undefined,
                }
            }
            JsVal::DomElem(id) => {
                let id = self.canon(id, dom);
                return self.elem_get(&id, prop, scopes, dom);
            }
            JsVal::DomStyle(id) => {
                if matches!(prop, "getPropertyValue" | "setProperty" | "removeProperty") {
                    return Ok(native(&format!("method:{}", prop), obj.clone()));
                }
                if let Some(real) = id.strip_suffix("\u{1}computed") {
                    let p = camel_to_kebab(prop);
                    return Ok(JsVal::Str(dom.borrow().and_then(|d| d.computed_style(real, &p)).unwrap_or_default()));
                }
                if prop == "cssText" {
                    return Ok(JsVal::Str(dom.borrow().and_then(|d| d.get_attr(id, "style")).unwrap_or_default()));
                }
                let p = camel_to_kebab(prop);
                JsVal::Str(dom.borrow().and_then(|d| d.get_style_prop(id, &p)).unwrap_or_default())
            }
            JsVal::DomClassList(id) => {
                let cls = dom.borrow().and_then(|d| d.get_attr(id, "class")).unwrap_or_default();
                match prop {
                    "length" => JsVal::Num(cls.split_whitespace().count() as f64),
                    "value" => JsVal::Str(cls),
                    _ => {
                        if let Some(i) = prop_index(prop) {
                            return Ok(cls.split_whitespace().nth(i).map(|c| JsVal::Str(String::from(c))).unwrap_or(JsVal::Undefined));
                        }
                        native(&format!("method:{}", prop), obj.clone())
                    }
                }
            }
        })
    }

    fn ns_prop(&mut self, ns: &str, prop: &str, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let s = |x: &str| JsVal::Str(String::from(x));
        let n = JsVal::Num;
        let (vw, vh) = dom.borrow().map(|d| d.viewport()).unwrap_or((1024.0, 700.0));
        let url = dom.borrow().map(|d| d.url()).unwrap_or_default();
        if prop == "prototype" {
            let mut m = BTreeMap::new();
            m.insert(String::from("__kind"), s("ProtoOf"));
            m.insert(String::from("__of"), s(ns));
            return Ok(new_obj(m));
        }
        let v = match (ns, prop) {
            ("Math", "PI") => n(core::f64::consts::PI),
            ("Math", "E") => n(core::f64::consts::E),
            ("Math", "LN2") => n(core::f64::consts::LN_2),
            ("Math", "LN10") => n(core::f64::consts::LN_10),
            ("Math", "LOG2E") => n(core::f64::consts::LOG2_E),
            ("Math", "LOG10E") => n(core::f64::consts::LOG10_E),
            ("Math", "SQRT2") => n(core::f64::consts::SQRT_2),
            ("Math", "SQRT1_2") => n(core::f64::consts::FRAC_1_SQRT_2),
            ("Number", "MAX_SAFE_INTEGER") => n(9007199254740991.0),
            ("Number", "MIN_SAFE_INTEGER") => n(-9007199254740991.0),
            ("Number", "EPSILON") => n(f64::EPSILON),
            ("Number", "MAX_VALUE") => n(f64::MAX),
            ("Number", "MIN_VALUE") => n(5e-324),
            ("Number", "POSITIVE_INFINITY") => n(f64::INFINITY),
            ("Number", "NEGATIVE_INFINITY") => n(f64::NEG_INFINITY),
            ("Number", "NaN") => n(f64::NAN),
            ("Symbol", p) if p != "for" && p != "keyFor" => JsVal::Str(format!("@@{}", p)),
            ("document", "title") => JsVal::Str(dom.borrow().map(|d| d.get_title()).unwrap_or_default()),
            ("document", "URL") | ("document", "documentURI") | ("location", "href") => JsVal::Str(url),
            ("document", "body") => JsVal::DomElem(self.canon("body", dom)),
            ("document", "head") => JsVal::DomElem(self.canon("head", dom)),
            ("document", "documentElement") | ("document", "scrollingElement") => JsVal::DomElem(self.canon("html", dom)),
            ("document", "cookie") => JsVal::Str(dom.borrow().map(|d| d.cookie()).unwrap_or_default()),
            ("document", "readyState") => s("complete"),
            ("document", "visibilityState") => s("visible"),
            ("document", "hidden") => JsVal::Bool(false),
            ("document", "referrer") => s(""),
            ("document", "characterSet") | ("document", "charset") => s("UTF-8"),
            ("document", "contentType") => s("text/html"),
            ("document", "compatMode") => s("CSS1Compat"),
            ("document", "dir") => s("ltr"),
            ("document", "nodeType") => n(9.0),
            ("document", "domain") | ("location", "hostname") => {
                let u = self.make_url(&url);
                return self.get_prop(&u, "hostname", scopes, dom);
            }
            ("document", "activeElement") => dom.borrow().and_then(|d| d.focused()).map(JsVal::DomElem).unwrap_or(JsVal::DomElem(String::from("body"))),
            ("document", "defaultView") => native("ns:window", JsVal::Undefined),
            ("document", "location") | ("window", "location") => native("ns:location", JsVal::Undefined),
            ("document", "forms") => new_arr(self.dom_query("form", dom)),
            ("document", "images") => new_arr(self.dom_query("img", dom)),
            ("document", "links") => new_arr(self.dom_query("a[href]", dom)),
            ("document", "scripts") => new_arr(self.dom_query("script", dom)),
            ("document", "fonts") => {
                let mut m = BTreeMap::new();
                m.insert(String::from("ready"), self.promise_resolved(JsVal::Undefined));
                m.insert(String::from("status"), s("loaded"));
                new_obj(m)
            }
            ("location", p) if matches!(p, "protocol" | "host" | "pathname" | "search" | "hash" | "origin" | "port") => {
                let u = self.make_url(&url);
                return self.get_prop(&u, p, scopes, dom);
            }
            ("window" | "globalThis" | "self", p) => match p {
                "innerWidth" | "outerWidth" => n(vw),
                "innerHeight" | "outerHeight" => n(vh),
                "devicePixelRatio" => n(1.0),
                "scrollY" | "pageYOffset" => n(dom.borrow().map(|d| d.scroll_pos()).unwrap_or(0.0)),
                "scrollX" | "pageXOffset" | "screenX" | "screenY" => n(0.0),
                "isSecureContext" => JsVal::Bool(url.starts_with("https:")),
                "origin" => {
                    let u = self.make_url(&url);
                    return self.get_prop(&u, "origin", scopes, dom);
                }
                "name" | "status" => s(""),
                "closed" => JsVal::Bool(false),
                "length" => n(0.0),
                "top" | "parent" | "frames" | "window" | "self" | "globalThis" => native("ns:window", JsVal::Undefined),
                "opener" | "frameElement" | "onload" => JsVal::Null,
                _ => {
                    if let Some(v) = self.globals.get(p) {
                        return Ok(v.clone());
                    }
                    let v = self.read_ident(&[], p);
                    if !matches!(v, JsVal::Undefined) {
                        return Ok(v);
                    }
                    JsVal::Undefined
                }
            },
            ("navigator", p) => match p {
                "userAgent" | "appVersion" => s("Mozilla/5.0 (OrbytOS; x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Orbit/1.0 Chrome/126.0 Safari/537.36"),
                "language" => s("es-ES"),
                "languages" => new_arr(vec![s("es-ES"), s("es"), s("en")]),
                "platform" => s("OrbytOS x86_64"),
                "vendor" => s("Orbyt"),
                "appName" => s("Netscape"),
                "product" => s("Gecko"),
                "onLine" | "cookieEnabled" | "pdfViewerEnabled" => JsVal::Bool(true),
                "webdriver" => JsVal::Bool(false),
                "hardwareConcurrency" => n(4.0),
                "deviceMemory" => n(4.0),
                "maxTouchPoints" => n(0.0),
                "doNotTrack" => s("1"),
                "clipboard" | "mediaDevices" | "permissions" | "storage" | "locks" => {
                    let mut m = BTreeMap::new();
                    m.insert(String::from("__kind"), s("Stub"));
                    new_obj(m)
                }
                "serviceWorker" | "geolocation" | "bluetooth" | "usb" | "userAgentData" | "connection" => JsVal::Undefined,
                _ => native(&format!("ns:navigator.{}", p), JsVal::Undefined),
            },
            ("screen", p) => match p {
                "width" | "availWidth" => n(vw),
                "height" | "availHeight" => n(vh),
                "colorDepth" | "pixelDepth" => n(32.0),
                _ => JsVal::Undefined,
            },
            ("history", "length") => n(1.0),
            ("history", "state") => self.globals.get("__history_state").cloned().unwrap_or(JsVal::Null),
            ("history", "scrollRestoration") => s("auto"),
            ("performance", "timeOrigin") => n(self.epoch_base),
            ("localStorage" | "sessionStorage", "length") => n(self.storage.len() as f64),
            ("localStorage" | "sessionStorage", p) if !matches!(p, "getItem" | "setItem" | "removeItem" | "clear" | "key") => {
                self.storage.get(p).cloned().map(JsVal::Str).unwrap_or(JsVal::Undefined)
            }
            ("crypto", "subtle") => new_obj(BTreeMap::new()),
            ("Intl", p) => native(&format!("ns:Intl.{}", p), JsVal::Undefined),
            _ => {
                let f = native(&format!("ns:{}.{}", ns, prop), JsVal::Undefined);
                return Ok(f);
            }
        };
        Ok(v)
    }

    fn dom_query(&mut self, sel: &str, dom: &mut DomSlot<'_>) -> Vec<JsVal> {
        dom.borrow().map(|d| d.query_selector_all(sel)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect()
    }

    fn canon(&self, id: &str, dom: &mut DomSlot<'_>) -> String {
        dom.borrow().and_then(|d| d.canon_id(id)).unwrap_or_else(|| String::from(id))
    }

    fn expando(&mut self, id: &str) -> ObjMap {
        self.expandos.entry(String::from(id)).or_insert_with(|| Rc::new(RefCell::new(BTreeMap::new()))).clone()
    }

    fn elem_get(&mut self, id: &str, prop: &str, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        if let Some(v) = self.expandos.get(id).and_then(|m| m.borrow().get(prop).cloned()) {
            return Ok(v);
        }
        let el = |v: Option<String>| v.map(JsVal::DomElem).unwrap_or(JsVal::Null);
        let attr = |dom: &mut DomSlot<'_>, n: &str| dom.borrow().and_then(|d| d.get_attr(id, n));
        let tag = dom.borrow().and_then(|d| d.get_element_tag(id)).unwrap_or_default();
        let rect = |dom: &mut DomSlot<'_>| dom.borrow().and_then(|d| d.rect_of(id)).unwrap_or((0.0, 0.0, 0.0, 0.0));
        let v = match prop {
            "id" => JsVal::Str(attr(dom, "id").unwrap_or_default()),
            "tagName" | "nodeName" => {
                if tag.is_empty() {
                    JsVal::Str(String::from("#text"))
                } else {
                    JsVal::Str(tag)
                }
            }
            "localName" => JsVal::Str(tag.to_ascii_lowercase()),
            "nodeType" => JsVal::Num(dom.borrow().map(|d| d.node_type(id)).unwrap_or(1) as f64),
            "className" => JsVal::Str(attr(dom, "class").unwrap_or_default()),
            "textContent" | "innerText" | "outerText" | "nodeValue" | "data" | "wholeText" => {
                JsVal::Str(dom.borrow().and_then(|d| d.get_element_text(id)).unwrap_or_default())
            }
            "innerHTML" => JsVal::Str(dom.borrow().and_then(|d| d.inner_html(id)).unwrap_or_default()),
            "outerHTML" => JsVal::Str(dom.borrow().and_then(|d| d.outer_html(id)).unwrap_or_default()),
            "value" => JsVal::Str(dom.borrow().and_then(|d| d.get_input_value(id)).unwrap_or_default()),
            "valueAsNumber" => JsVal::Num(parse_js_float(&dom.borrow().and_then(|d| d.get_input_value(id)).unwrap_or_default())),
            "defaultValue" => JsVal::Str(attr(dom, "value").unwrap_or_default()),
            "checked" => JsVal::Bool(dom.borrow().map(|d| d.checked(id)).unwrap_or(false)),
            "defaultChecked" => JsVal::Bool(attr(dom, "checked").is_some()),
            "disabled" | "required" | "readOnly" | "multiple" | "autofocus" | "open" | "selected" | "async" | "defer" | "noValidate"
            | "isContentEditable" | "controls" | "loop" | "muted" | "autoplay" | "inert" => {
                let a = match prop {
                    "readOnly" => "readonly",
                    "noValidate" => "novalidate",
                    "isContentEditable" => "contenteditable",
                    p => p,
                };
                JsVal::Bool(attr(dom, a).is_some())
            }
            "hidden" => JsVal::Bool(attr(dom, "hidden").is_some() || dom.borrow().and_then(|d| d.get_style_prop(id, "display")).map(|v| v == "none").unwrap_or(false)),
            "style" => JsVal::DomStyle(String::from(id)),
            "classList" | "relList" => JsVal::DomClassList(String::from(id)),
            "dataset" => {
                let mut m = BTreeMap::new();
                m.insert(String::from("__kind"), JsVal::Str(String::from("Dataset")));
                m.insert(String::from("__el"), JsVal::Str(String::from(id)));
                let names = dom.borrow().map(|d| d.attr_names(id)).unwrap_or_default();
                for n in names {
                    if let Some(k) = n.strip_prefix("data-") {
                        let v = attr(dom, &n).unwrap_or_default();
                        obj_insert(&mut m, kebab_to_camel(k), JsVal::Str(v));
                    }
                }
                new_obj(m)
            }
            "attributes" => {
                let names = dom.borrow().map(|d| d.attr_names(id)).unwrap_or_default();
                let mut out = Vec::new();
                for n in names {
                    let mut m = BTreeMap::new();
                    m.insert(String::from("value"), JsVal::Str(attr(dom, &n).unwrap_or_default()));
                    m.insert(String::from("name"), JsVal::Str(n));
                    out.push(new_obj(m));
                }
                new_arr(out)
            }
            "children" => new_arr(dom.borrow().map(|d| d.children_of(id, false)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect()),
            "childNodes" => new_arr(dom.borrow().map(|d| d.children_of(id, true)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect()),
            "childElementCount" => JsVal::Num(dom.borrow().map(|d| d.children_of(id, false).len()).unwrap_or(0) as f64),
            "firstElementChild" => el(dom.borrow().and_then(|d| d.children_of(id, false).into_iter().next())),
            "lastElementChild" => el(dom.borrow().and_then(|d| d.children_of(id, false).pop())),
            "firstChild" => el(dom.borrow().and_then(|d| d.children_of(id, true).into_iter().next())),
            "lastChild" => el(dom.borrow().and_then(|d| d.children_of(id, true).pop())),
            "parentElement" | "parentNode" | "offsetParent" => el(dom.borrow().and_then(|d| d.parent_of(id))),
            "nextElementSibling" => el(dom.borrow().and_then(|d| d.sibling_of(id, true, true))),
            "previousElementSibling" => el(dom.borrow().and_then(|d| d.sibling_of(id, false, true))),
            "nextSibling" => el(dom.borrow().and_then(|d| d.sibling_of(id, true, false))),
            "previousSibling" => el(dom.borrow().and_then(|d| d.sibling_of(id, false, false))),
            "isConnected" => JsVal::Bool(dom.borrow().map(|d| d.has_element(id)).unwrap_or(false)),
            "ownerDocument" => native("ns:document", JsVal::Undefined),
            "href" | "src" | "action" | "poster" | "currentSrc" => {
                let a = if prop == "currentSrc" { "src" } else { prop };
                match attr(dom, a) {
                    Some(v) if !v.is_empty() => {
                        let base = dom.borrow().map(|d| d.url()).unwrap_or_default();
                        JsVal::Str(crate::web::resolve_url(&base, &v))
                    }
                    _ => JsVal::Str(String::new()),
                }
            }
            "htmlFor" => JsVal::Str(attr(dom, "for").unwrap_or_default()),
            "tabIndex" => JsVal::Num(attr(dom, "tabindex").map(|v| parse_js_float(&v)).unwrap_or(-1.0)),
            "type" => JsVal::Str(attr(dom, "type").unwrap_or_else(|| String::from(match tag.as_str() { "BUTTON" => "submit", "INPUT" => "text", _ => "" }))),
            "title" | "alt" | "name" | "placeholder" | "method" | "rel" | "target" | "lang" | "role" | "download" | "accept"
            | "pattern" | "min" | "max" | "step" | "autocomplete" | "enctype" | "label" | "srcset" | "sizes" | "loading"
            | "media" | "content" | "charset" | "dir" | "slot" | "crossOrigin" | "referrerPolicy" | "integrity" => {
                JsVal::Str(attr(dom, &prop.to_ascii_lowercase()).unwrap_or_default())
            }
            "maxLength" | "minLength" | "rows" | "cols" | "colSpan" | "rowSpan" | "size" | "start" => {
                JsVal::Num(attr(dom, &prop.to_ascii_lowercase()).map(|v| parse_js_float(&v)).unwrap_or(-1.0))
            }
            "width" | "height" if matches!(tag.as_str(), "IMG" | "CANVAS" | "VIDEO" | "IFRAME" | "SVG") => {
                match attr(dom, prop).map(|v| parse_js_float(&v)).filter(|v| v.is_finite()) {
                    Some(v) => JsVal::Num(v),
                    None => {
                        let r = rect(dom);
                        JsVal::Num(if prop == "width" { r.2 } else { r.3 })
                    }
                }
            }
            "naturalWidth" | "naturalHeight" => {
                let r = rect(dom);
                JsVal::Num(if prop == "naturalWidth" { r.2 } else { r.3 })
            }
            "complete" => JsVal::Bool(true),
            "offsetWidth" | "clientWidth" | "scrollWidth" => JsVal::Num(rect(dom).2),
            "offsetHeight" | "clientHeight" | "scrollHeight" => JsVal::Num(rect(dom).3),
            "offsetTop" => JsVal::Num(rect(dom).1),
            "offsetLeft" => JsVal::Num(rect(dom).0),
            "scrollTop" | "scrollLeft" | "clientTop" | "clientLeft" => JsVal::Num(0.0),
            "options" => new_arr(dom.borrow().map(|d| d.query_in(id, "option", false)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect()),
            "selectedIndex" => {
                let opts = dom.borrow().map(|d| d.query_in(id, "option", false)).unwrap_or_default();
                let val = dom.borrow().and_then(|d| d.get_input_value(id)).unwrap_or_default();
                let mut idx = if opts.is_empty() { -1.0 } else { 0.0 };
                for (i, o) in opts.iter().enumerate() {
                    let ov = dom.borrow().and_then(|d| d.get_attr(o, "value").or_else(|| d.get_element_text(o))).unwrap_or_default();
                    if ov == val {
                        idx = i as f64;
                        break;
                    }
                }
                JsVal::Num(idx)
            }
            "form" => {
                let mut cur = dom.borrow().and_then(|d| d.parent_of(id));
                let mut found = JsVal::Null;
                for _ in 0..64 {
                    let Some(c) = cur else { break };
                    if dom.borrow().and_then(|d| d.get_element_tag(&c)).as_deref() == Some("FORM") {
                        found = JsVal::DomElem(c);
                        break;
                    }
                    cur = dom.borrow().and_then(|d| d.parent_of(&c));
                }
                found
            }
            "elements" => new_arr(dom.borrow().map(|d| d.query_in(id, "input,select,textarea,button", false)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect()),
            "files" => new_arr(Vec::new()),
            "validity" => {
                let mut m = BTreeMap::new();
                m.insert(String::from("valid"), JsVal::Bool(true));
                new_obj(m)
            }
            "validationMessage" => JsVal::Str(String::new()),
            "paused" => JsVal::Bool(true),
            "currentTime" | "duration" => JsVal::Num(0.0),
            "volume" | "playbackRate" => JsVal::Num(1.0),
            "readyState" => JsVal::Num(4.0),
            "shadowRoot" => JsVal::DomElem(String::from(id)),
            "namespaceURI" => JsVal::Str(String::from("http://www.w3.org/1999/xhtml")),
            "baseURI" => JsVal::Str(dom.borrow().map(|d| d.url()).unwrap_or_default()),
            "contentWindow" | "contentDocument" => JsVal::Null,
            "sheet" => JsVal::Null,
            "getContext" => native("method:getContext", JsVal::DomElem(String::from(id))),
            _ => {
                if ELEM_METHODS.contains(&prop) {
                    return Ok(native(&format!("method:{}", prop), JsVal::DomElem(String::from(id))));
                }
                if prop.starts_with("on") {
                    return Ok(JsVal::Null);
                }
                JsVal::Undefined
            }
        };
        let _ = scopes;
        Ok(v)
    }

    // ───────────── property write ─────────────

    fn set_prop(&mut self, obj: &JsVal, prop: &str, val: JsVal, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<(), JsErr> {
        match obj {
            JsVal::Object(map) => {
                if let Some(s) = proto_get(map, &format!("__set_{}", prop)) {
                    self.invoke_this(&s, obj.clone(), vec![val], scopes, dom)?;
                    return Ok(());
                }
                let kind = obj_kind(map);
                if kind == "Dataset" {
                    let el = map.borrow().get("__el").map(|v| v.to_js_string()).unwrap_or_default();
                    if let Some(d) = dom.borrow() {
                        d.set_attr(&el, &format!("data-{}", camel_to_kebab(prop)), val.to_js_string());
                    }
                }
                if kind == "Stub" && prop == "__noop" {
                    return Ok(());
                }
                obj_insert(&mut map.borrow_mut(), String::from(prop), val);
                Ok(())
            }
            JsVal::Array(a) => {
                if prop == "length" {
                    let n = val.to_num();
                    if n.is_finite() && n >= 0.0 {
                        a.borrow_mut().resize((n as usize).min(1_000_000), JsVal::Undefined);
                    }
                    return Ok(());
                }
                if let Some(i) = prop_index(prop) {
                    if i > 1_000_000 {
                        return Err(JsErr::Fatal(String::from("RangeError: índice de array fuera de rango")));
                    }
                    let mut v = a.borrow_mut();
                    if v.len() <= i {
                        v.resize(i + 1, JsVal::Undefined);
                    }
                    v[i] = val;
                }
                Ok(())
            }
            JsVal::Func(f) => {
                f.props.borrow_mut().insert(String::from(prop), val);
                Ok(())
            }
            JsVal::Native(n) => {
                let ns = n.name.strip_prefix("ns:").unwrap_or("");
                match (ns, prop) {
                    ("window" | "globalThis" | "self", p) => {
                        if p == "location" {
                            if let Some(d) = dom.borrow() {
                                d.request_navigate(val.to_js_string());
                            }
                        } else {
                            self.globals.insert(String::from(p), val);
                        }
                    }
                    ("document", "title") => {
                        if let Some(d) = dom.borrow() {
                            d.set_title(val.to_js_string());
                        }
                    }
                    ("document", "cookie") => {
                        if let Some(d) = dom.borrow() {
                            d.set_cookie(val.to_js_string());
                        }
                    }
                    ("document", "location") | ("location", "href") => {
                        if let Some(d) = dom.borrow() {
                            d.request_navigate(val.to_js_string());
                        }
                    }
                    ("location", "hash") => {
                        let u = dom.borrow().map(|d| d.url()).unwrap_or_default();
                        let base = u.split('#').next().unwrap_or("").to_string();
                        let h = val.to_js_string();
                        let h = h.trim_start_matches('#');
                        if let Some(d) = dom.borrow() {
                            d.request_navigate(format!("{}#{}", base, h));
                        }
                    }
                    ("localStorage" | "sessionStorage", p) => {
                        self.storage.insert(String::from(p), val.to_js_string());
                    }
                    _ => {}
                }
                Ok(())
            }
            JsVal::DomElem(id) => {
                let id = self.canon(id, dom);
                self.elem_set(&id, prop, val, dom);
                Ok(())
            }
            JsVal::DomStyle(id) => {
                if let Some(d) = dom.borrow() {
                    if prop == "cssText" {
                        d.set_attr(id, "style", val.to_js_string());
                    } else {
                        let v = match &val {
                            JsVal::Null | JsVal::Undefined => String::new(),
                            other => other.to_js_string(),
                        };
                        d.set_style_prop(id, &camel_to_kebab(prop), v);
                    }
                }
                Ok(())
            }
            JsVal::DomClassList(id) => {
                if prop == "value" {
                    if let Some(d) = dom.borrow() {
                        d.set_attr(id, "class", val.to_js_string());
                    }
                }
                Ok(())
            }
            JsVal::Undefined | JsVal::Null => Err(type_error(format!("no se puede asignar '{}' en {}", prop, obj.to_js_string()))),
            _ => Ok(()),
        }
    }

    fn elem_set(&mut self, id: &str, prop: &str, val: JsVal, dom: &mut DomSlot<'_>) {
        let sv = val.to_js_string();
        let Some(d) = dom.borrow() else { return };
        match prop {
            "textContent" | "innerText" | "nodeValue" | "data" => d.set_text(id, sv),
            "innerHTML" => d.set_inner_html(id, sv),
            "outerHTML" => d.insert_adjacent_html(id, "replace", sv),
            "value" => d.set_input_value(id, sv),
            "checked" => d.set_checked(id, val.is_truthy()),
            "className" => d.set_attr(id, "class", sv),
            "id" => d.set_attr(id, "id", sv),
            "htmlFor" => d.set_attr(id, "for", sv),
            "tabIndex" => d.set_attr(id, "tabindex", sv),
            "style" => d.set_attr(id, "style", sv),
            "disabled" | "required" | "readOnly" | "multiple" | "hidden" | "open" | "selected" | "autofocus" | "controls" | "loop"
            | "muted" | "autoplay" | "noValidate" | "inert" => {
                let a = match prop {
                    "readOnly" => String::from("readonly"),
                    "noValidate" => String::from("novalidate"),
                    p => String::from(p),
                };
                if val.is_truthy() {
                    d.set_attr(id, &a, String::new());
                } else {
                    d.remove_attr(id, &a);
                }
            }
            "href" | "src" | "title" | "alt" | "name" | "type" | "placeholder" | "action" | "method" | "rel" | "target" | "lang"
            | "role" | "download" | "width" | "height" | "min" | "max" | "step" | "pattern" | "poster" | "srcset" | "label"
            | "maxLength" | "rows" | "cols" | "colSpan" | "rowSpan" | "dir" | "slot" | "loading" | "autocomplete" => {
                d.set_attr(id, &prop.to_ascii_lowercase(), sv)
            }
            "selectedIndex" => {
                let opts = d.query_in(id, "option", false);
                if let Some(o) = opts.get(val.to_num().max(0.0) as usize) {
                    let ov = d.get_attr(o, "value").or_else(|| d.get_element_text(o)).unwrap_or_default();
                    d.set_input_value(id, ov);
                }
            }
            "scrollTop" => {
                if id == "html" || id == "body" {
                    d.scroll_to(val.to_num());
                }
            }
            "currentTime" | "volume" | "playbackRate" | "scrollLeft" => {}
            _ => {
                self.expando(id).borrow_mut().insert(String::from(prop), val);
            }
        }
    }

    // ───────────── expressions ─────────────

    fn eval_assign(&mut self, target: &Expr, op: AssignOp, rhs_expr: &Expr, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let logical = matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish);
        let short = |cur: &JsVal| match op {
            AssignOp::And => !cur.is_truthy(),
            AssignOp::Or => cur.is_truthy(),
            AssignOp::Nullish => !matches!(cur, JsVal::Null | JsVal::Undefined),
            _ => false,
        };
        match target {
            Expr::Ident(name) => {
                let val = if matches!(op, AssignOp::Set) {
                    let v = self.eval_expr(rhs_expr, scopes, dom)?;
                    if let (JsVal::Func(f), Expr::FnExpr { name: None, .. } | Expr::Class { name: None, .. }) = (&v, rhs_expr) {
                        if f.name.is_none() {
                            let mut nf = f.clone();
                            nf.name = Some(name.clone());
                            JsVal::Func(nf)
                        } else {
                            v
                        }
                    } else {
                        v
                    }
                } else {
                    let cur = self.read_ident(scopes, name);
                    if logical {
                        if short(&cur) {
                            return Ok(cur);
                        }
                        self.eval_expr(rhs_expr, scopes, dom)?
                    } else {
                        let rhs = self.eval_expr(rhs_expr, scopes, dom)?;
                        Self::apply_compound(op, cur, rhs)
                    }
                };
                self.write_var(scopes, name, val.clone());
                Ok(val)
            }
            Expr::Member(obj_e, _) | Expr::Index(obj_e, _) | Expr::OptMember(obj_e, _) | Expr::OptIndex(obj_e, _) => {
                let obj = self.eval_expr(obj_e, scopes, dom)?;
                let key = match target {
                    Expr::Member(_, p) | Expr::OptMember(_, p) => p.clone(),
                    Expr::Index(_, i) | Expr::OptIndex(_, i) => {
                        let k = self.eval_expr(i, scopes, dom)?;
                        key_of(&k)
                    }
                    _ => unreachable!(),
                };
                let val = if matches!(op, AssignOp::Set) {
                    self.eval_expr(rhs_expr, scopes, dom)?
                } else {
                    let cur = self.get_prop(&obj, &key, scopes, dom)?;
                    if logical {
                        if short(&cur) {
                            return Ok(cur);
                        }
                        self.eval_expr(rhs_expr, scopes, dom)?
                    } else {
                        let rhs = self.eval_expr(rhs_expr, scopes, dom)?;
                        Self::apply_compound(op, cur, rhs)
                    }
                };
                self.set_prop(&obj, &key, val.clone(), scopes, dom)?;
                Ok(val)
            }
            Expr::SuperMember(p) => {
                let this = self.read_ident(scopes, "this");
                let val = self.eval_expr(rhs_expr, scopes, dom)?;
                self.set_prop(&this, p, val.clone(), scopes, dom)?;
                Ok(val)
            }
            _ => Err(JsErr::Throw(JsVal::Str(String::from("SyntaxError: destino de asignación inválido")))),
        }
    }

    fn apply_compound(op: AssignOp, cur: JsVal, rhs: JsVal) -> JsVal {
        let bin = match op {
            AssignOp::Set | AssignOp::And | AssignOp::Or | AssignOp::Nullish => return rhs,
            AssignOp::Add => BinOp::Add,
            AssignOp::Sub => BinOp::Sub,
            AssignOp::Mul => BinOp::Mul,
            AssignOp::Div => BinOp::Div,
            AssignOp::Mod => BinOp::Mod,
            AssignOp::Pow => BinOp::Pow,
            AssignOp::BitAnd => BinOp::BitAnd,
            AssignOp::BitOr => BinOp::BitOr,
            AssignOp::BitXor => BinOp::BitXor,
            AssignOp::Shl => BinOp::Shl,
            AssignOp::Shr => BinOp::Shr,
            AssignOp::UShr => BinOp::UShr,
        };
        Self::arith(bin, &cur, &rhs)
    }

    fn arith(op: BinOp, l: &JsVal, r: &JsVal) -> JsVal {
        let is_prim_obj = |v: &JsVal| matches!(v, JsVal::Array(_)) || matches!(v, JsVal::Object(o) if obj_kind(o) != "Date") || matches!(v, JsVal::Func(_) | JsVal::Native(_) | JsVal::DomElem(_));
        match op {
            BinOp::Add => match (l, r) {
                (JsVal::Str(a), _) => JsVal::Str(format!("{}{}", a, r.to_js_string())),
                (_, JsVal::Str(b)) => JsVal::Str(format!("{}{}", l.to_js_string(), b)),
                _ if is_prim_obj(l) || is_prim_obj(r) => JsVal::Str(format!("{}{}", l.to_js_string(), r.to_js_string())),
                (JsVal::Object(_), _) | (_, JsVal::Object(_)) if matches!(l, JsVal::Object(_)) && matches!(r, JsVal::Str(_)) => {
                    JsVal::Str(format!("{}{}", l.to_js_string(), r.to_js_string()))
                }
                _ => JsVal::Num(l.to_num() + r.to_num()),
            },
            BinOp::Sub => JsVal::Num(l.to_num() - r.to_num()),
            BinOp::Mul => JsVal::Num(l.to_num() * r.to_num()),
            BinOp::Div => JsVal::Num(l.to_num() / r.to_num()),
            BinOp::Mod => JsVal::Num(l.to_num() % r.to_num()),
            BinOp::Pow => JsVal::Num(js_pow(l.to_num(), r.to_num())),
            BinOp::BitAnd => JsVal::Num((to_i32(l) & to_i32(r)) as f64),
            BinOp::BitOr => JsVal::Num((to_i32(l) | to_i32(r)) as f64),
            BinOp::BitXor => JsVal::Num((to_i32(l) ^ to_i32(r)) as f64),
            BinOp::Shl => JsVal::Num(to_i32(l).wrapping_shl(to_i32(r) as u32 & 31) as f64),
            BinOp::Shr => JsVal::Num((to_i32(l) >> (to_i32(r) as u32 & 31)) as f64),
            BinOp::UShr => JsVal::Num(((to_i32(l) as u32) >> (to_i32(r) as u32 & 31)) as f64),
            BinOp::StrictEq => JsVal::Bool(l.strict_eq(r)),
            BinOp::StrictNe => JsVal::Bool(!l.strict_eq(r)),
            BinOp::Eq => JsVal::Bool(l.loose_eq(r)),
            BinOp::Ne => JsVal::Bool(!l.loose_eq(r)),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let ord = match (l, r) {
                    (JsVal::Str(a), JsVal::Str(b)) => Some(a.cmp(b)),
                    _ => {
                        let (a, b) = (l.to_num(), r.to_num());
                        a.partial_cmp(&b)
                    }
                };
                use core::cmp::Ordering::*;
                JsVal::Bool(match (op, ord) {
                    (_, None) => false,
                    (BinOp::Lt, Some(o)) => o == Less,
                    (BinOp::Le, Some(o)) => o != Greater,
                    (BinOp::Gt, Some(o)) => o == Greater,
                    (_, Some(o)) => o != Less,
                })
            }
            _ => JsVal::Undefined,
        }
    }

    fn has_property(&mut self, obj: &JsVal, key: &str, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<bool, JsErr> {
        Ok(match obj {
            JsVal::Object(m) => {
                proto_get(m, key).is_some() || proto_get(m, &format!("__get_{}", key)).is_some() || kind_method(&obj_kind(m), key) && key != "toString"
            }
            JsVal::Array(a) => key == "length" || prop_index(key).map(|i| i < a.borrow().len()).unwrap_or(false) || ARRAY_METHODS.contains(&key),
            JsVal::Func(f) => f.props.borrow().contains_key(key) || matches!(key, "prototype" | "name" | "length" | "call" | "apply" | "bind"),
            JsVal::Native(_) | JsVal::DomElem(_) | JsVal::DomStyle(_) => {
                let v = self.get_prop(obj, key, scopes, dom)?;
                !matches!(v, JsVal::Undefined) || (matches!(obj, JsVal::DomElem(_)) && key.starts_with("on"))
            }
            _ => return Err(type_error(format!("no se puede usar 'in' para buscar '{}' en {}", key, obj.to_js_string()))),
        })
    }

    /// ToPrimitive: objects with their own toString/valueOf are converted through them.
    fn to_primitive(&mut self, v: JsVal, prefer_string: bool, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let JsVal::Object(o) = &v else { return Ok(v) };
        let order: [&str; 2] = if prefer_string { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for m in order {
            if let Some(f @ JsVal::Func(_)) = proto_get(o, m) {
                let r = self.invoke_this(&f, v.clone(), Vec::new(), scopes, dom)?;
                if !matches!(r, JsVal::Object(_) | JsVal::Array(_)) {
                    return Ok(r);
                }
            }
        }
        Ok(v)
    }

    fn eval_expr(&mut self, expr: &Expr, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        self.tick_step()?;
        if orbyt_kernel::stackguard::engine_low() {
            return Err(JsErr::Throw(self.make_error("RangeError", "Maximum call stack size exceeded")));
        }
        match expr {
            Expr::Val(v) => Ok(v.clone()),
            Expr::Ident(name) => Ok(self.read_ident(scopes, name)),
            Expr::Template(parts) => {
                let mut out = String::new();
                for (is_expr, opt_e, lit) in parts {
                    if *is_expr {
                        if let Some(e) = opt_e {
                            let v = self.eval_expr(e, scopes, dom)?;
                            let v = self.to_primitive(v, true, scopes, dom)?;
                            out.push_str(&v.to_js_string());
                        }
                    } else {
                        out.push_str(lit);
                    }
                }
                Ok(JsVal::Str(out))
            }
            Expr::Array(items) => Ok(new_arr(self.eval_args(items, scopes, dom)?)),
            Expr::Object(fields) => {
                let mut map = BTreeMap::new();
                for (k, ve) in fields {
                    let v = self.eval_expr(ve, scopes, dom)?;
                    obj_insert(&mut map, k.clone(), v);
                }
                Ok(new_obj(map))
            }
            Expr::ObjectEx(fields) => self.eval_object_ex(fields, scopes, dom),
            Expr::FnExpr { name, params, body, arrow, is_async } => {
                if let (Some(n), false) = (name, *arrow) {
                    // named function expression: the name is visible inside the body
                    let frame: ScopeFrame = Rc::new(RefCell::new(BTreeMap::new()));
                    let mut sc = scopes.clone();
                    sc.push(frame.clone());
                    let f = self.mk_func(Some(n.clone()), params, body, &sc, false, *is_async);
                    frame.borrow_mut().insert(n.clone(), f.clone());
                    return Ok(f);
                }
                Ok(self.mk_func(name.clone(), params, body, scopes, *arrow, *is_async))
            }
            Expr::Spread(inner) => self.eval_expr(inner, scopes, dom),
            Expr::Seq(items) => {
                let mut last = JsVal::Undefined;
                for e in items {
                    last = self.eval_expr(e, scopes, dom)?;
                }
                Ok(last)
            }
            Expr::New(callee, args) => {
                let c = self.eval_expr(callee, scopes, dom)?;
                let a = self.eval_args(args, scopes, dom)?;
                if matches!(c, JsVal::Undefined) {
                    if let Expr::Ident(n) = &**callee {
                        return Err(JsErr::Throw(JsVal::Str(format!("ReferenceError: {} no está definido", n))));
                    }
                }
                self.construct(c, a, scopes, dom)
            }
            Expr::Regex(src, flags) => self.make_regex(src, flags),
            Expr::Await(inner) => {
                let v = self.eval_expr(inner, scopes, dom)?;
                self.await_val(v, dom)
            }
            Expr::Delete(inner) => {
                match &**inner {
                    Expr::Member(o, _) | Expr::Index(o, _) => {
                        let obj = self.eval_expr(o, scopes, dom)?;
                        let key = match &**inner {
                            Expr::Member(_, p) => p.clone(),
                            Expr::Index(_, i) => {
                                let k = self.eval_expr(i, scopes, dom)?;
                                key_of(&k)
                            }
                            _ => unreachable!(),
                        };
                        match &obj {
                            JsVal::Object(m) => {
                                let mut mm = m.borrow_mut();
                                mm.remove(&key);
                                if let Some(JsVal::Array(o)) = mm.get("__order") {
                                    o.borrow_mut().retain(|x| !matches!(x, JsVal::Str(s) if *s == key));
                                }
                            }
                            JsVal::Array(a) => {
                                if let Some(i) = prop_index(&key) {
                                    if let Some(slot) = a.borrow_mut().get_mut(i) {
                                        *slot = JsVal::Undefined;
                                    }
                                }
                            }
                            JsVal::Func(f) => {
                                f.props.borrow_mut().remove(&key);
                            }
                            JsVal::DomElem(id) => {
                                let id = self.canon(id, dom);
                                if let Some(e) = self.expandos.get(&id) {
                                    e.borrow_mut().remove(&key);
                                }
                            }
                            _ => {}
                        }
                        Ok(JsVal::Bool(true))
                    }
                    other => {
                        self.eval_expr(other, scopes, dom)?;
                        Ok(JsVal::Bool(true))
                    }
                }
            }
            Expr::Class { name, parent, members } => self.eval_class(name, parent, members, scopes, dom),
            Expr::SuperCall(args) => {
                let a = self.eval_args(args, scopes, dom)?;
                self.super_call(a, scopes, dom)
            }
            Expr::SuperMember(p) => self.super_member(p, scopes, dom),
            Expr::Unary(op, inner) => {
                if matches!(op, UnOp::Typeof) {
                    let v = self.eval_expr(inner, scopes, dom)?;
                    let t = match &v {
                        JsVal::Native(n) => {
                            let b = n.name.strip_prefix("ns:").unwrap_or("");
                            if OBJECT_NS.contains(&b) || (n.name.starts_with("ns:navigator.") && !n.name.ends_with("sendBeacon")) {
                                "object"
                            } else {
                                "function"
                            }
                        }
                        JsVal::Str(s) if s.starts_with("@@") => "symbol",
                        other => other.type_name(),
                    };
                    return Ok(JsVal::Str(String::from(t)));
                }
                let v = self.eval_expr(inner, scopes, dom)?;
                Ok(match op {
                    UnOp::Neg => JsVal::Num(-v.to_num()),
                    UnOp::Pos => JsVal::Num(v.to_num()),
                    UnOp::Not => JsVal::Bool(!v.is_truthy()),
                    UnOp::BitNot => JsVal::Num(!to_i32(&v) as f64),
                    UnOp::Void => JsVal::Undefined,
                    UnOp::Typeof => unreachable!(),
                })
            }
            Expr::Update { target, inc, prefix } => {
                let cur = self.eval_expr(target, scopes, dom)?.to_num();
                let next = if *inc { cur + 1.0 } else { cur - 1.0 };
                let op_expr = Expr::Val(JsVal::Num(next));
                self.eval_assign(target, AssignOp::Set, &op_expr, scopes, dom)?;
                Ok(JsVal::Num(if *prefix { next } else { cur }))
            }
            Expr::Bin(op, l_e, r_e) => match op {
                BinOp::And => {
                    let l = self.eval_expr(l_e, scopes, dom)?;
                    if !l.is_truthy() { Ok(l) } else { self.eval_expr(r_e, scopes, dom) }
                }
                BinOp::Or => {
                    let l = self.eval_expr(l_e, scopes, dom)?;
                    if l.is_truthy() { Ok(l) } else { self.eval_expr(r_e, scopes, dom) }
                }
                BinOp::Nullish => {
                    let l = self.eval_expr(l_e, scopes, dom)?;
                    if matches!(l, JsVal::Null | JsVal::Undefined) { self.eval_expr(r_e, scopes, dom) } else { Ok(l) }
                }
                BinOp::In => {
                    let l = self.eval_expr(l_e, scopes, dom)?;
                    let r = self.eval_expr(r_e, scopes, dom)?;
                    Ok(JsVal::Bool(self.has_property(&r, &key_of(&l), scopes, dom)?))
                }
                BinOp::InstanceOf => {
                    let l = self.eval_expr(l_e, scopes, dom)?;
                    let r = self.eval_expr(r_e, scopes, dom)?;
                    Ok(JsVal::Bool(self.instance_of(&l, r_e, &r)))
                }
                _ => {
                    let mut l = self.eval_expr(l_e, scopes, dom)?;
                    let mut r = self.eval_expr(r_e, scopes, dom)?;
                    if !matches!(op, BinOp::StrictEq | BinOp::StrictNe) {
                        l = self.to_primitive(l, false, scopes, dom)?;
                        r = self.to_primitive(r, false, scopes, dom)?;
                    }
                    Ok(Self::arith(*op, &l, &r))
                }
            },
            Expr::Ternary(cond, t, f) => {
                if self.eval_expr(cond, scopes, dom)?.is_truthy() {
                    self.eval_expr(t, scopes, dom)
                } else {
                    self.eval_expr(f, scopes, dom)
                }
            }
            Expr::Assign(t, op, r) => self.eval_assign(t, *op, r, scopes, dom),
            Expr::Member(obj_e, prop) => {
                let obj = self.eval_expr(obj_e, scopes, dom)?;
                if matches!(obj, JsVal::Undefined | JsVal::Null) {
                    return Err(type_error(format!("no se puede leer '{}' de {} ({})", prop, obj.to_js_string(), expr_label(obj_e))));
                }
                self.get_prop(&obj, prop, scopes, dom)
            }
            Expr::OptMember(obj_e, prop) => {
                let obj = self.eval_expr(obj_e, scopes, dom)?;
                if matches!(obj, JsVal::Null | JsVal::Undefined) {
                    return Ok(JsVal::Undefined);
                }
                self.get_prop(&obj, prop, scopes, dom)
            }
            Expr::Index(obj_e, idx_e) | Expr::OptIndex(obj_e, idx_e) => {
                let obj = self.eval_expr(obj_e, scopes, dom)?;
                if matches!(obj, JsVal::Null | JsVal::Undefined) {
                    if matches!(expr, Expr::OptIndex(..)) {
                        return Ok(JsVal::Undefined);
                    }
                    return Err(type_error(format!("no se puede indexar {} ({})", obj.to_js_string(), expr_label(obj_e))));
                }
                let k = self.eval_expr(idx_e, scopes, dom)?;
                if let (JsVal::Array(a), JsVal::Num(n)) = (&obj, &k) {
                    if *n >= 0.0 && js_trunc(*n) == *n {
                        return Ok(a.borrow().get(*n as usize).cloned().unwrap_or(JsVal::Undefined));
                    }
                }
                self.get_prop(&obj, &key_of(&k), scopes, dom)
            }
            Expr::Call(callee_e, arg_exprs) | Expr::OptCall(callee_e, arg_exprs) => {
                let optional = matches!(expr, Expr::OptCall(..));
                let (fval, this) = match &**callee_e {
                    Expr::Member(obj_e, m) | Expr::OptMember(obj_e, m) => {
                        let recv = self.eval_expr(obj_e, scopes, dom)?;
                        if matches!(recv, JsVal::Null | JsVal::Undefined) {
                            if matches!(&**callee_e, Expr::OptMember(..)) {
                                return Ok(JsVal::Undefined);
                            }
                            return Err(type_error(format!("no se puede leer '{}' de {} ({})", m, recv.to_js_string(), expr_label(obj_e))));
                        }
                        let f = self.get_prop(&recv, m, scopes, dom)?;
                        if !is_callable(&f) {
                            if optional && matches!(f, JsVal::Null | JsVal::Undefined) {
                                return Ok(JsVal::Undefined);
                            }
                            // legacy dispatch (covers methods not exposed as values)
                            let args = self.eval_args(arg_exprs, scopes, dom)?;
                            return self.call_method(recv, m, args, scopes, dom);
                        }
                        (f, recv)
                    }
                    Expr::Index(obj_e, i_e) | Expr::OptIndex(obj_e, i_e) => {
                        let recv = self.eval_expr(obj_e, scopes, dom)?;
                        if matches!(recv, JsVal::Null | JsVal::Undefined) {
                            return Err(type_error(format!("no se puede indexar {}", recv.to_js_string())));
                        }
                        let k = self.eval_expr(i_e, scopes, dom)?;
                        let key = key_of(&k);
                        let f = self.get_prop(&recv, &key, scopes, dom)?;
                        (f, recv)
                    }
                    Expr::SuperMember(p) => {
                        let f = self.super_member(p, scopes, dom)?;
                        (f, self.read_ident(scopes, "this"))
                    }
                    other => (self.eval_expr(other, scopes, dom)?, JsVal::Undefined),
                };
                if optional && matches!(fval, JsVal::Null | JsVal::Undefined) {
                    return Ok(JsVal::Undefined);
                }
                let args = self.eval_args(arg_exprs, scopes, dom)?;
                if !is_callable(&fval) && !matches!(fval, JsVal::Str(_)) {
                    return Err(type_error(format!("{} no es una función", expr_label(callee_e))));
                }
                self.invoke_this(&fval, this, args, scopes, dom)
            }
        }
    }

    fn invoke_val(&mut self, callee: &JsVal, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        self.invoke_this(callee, JsVal::Undefined, args, scopes, dom)
    }

    // ───────────── namespace calls ─────────────

    fn ns_call(&mut self, ns: &str, m: &str, args: &[JsVal], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<Option<JsVal>, JsErr> {
        let a0 = arg(args, 0);
        let a1 = arg(args, 1);
        let num = |i: usize| args.get(i).map(|v| v.to_num()).unwrap_or(f64::NAN);
        let ns = if matches!(ns, "globalThis" | "self") { "window" } else { ns };
        let r: JsVal = match (ns, m) {
            ("Math", _) => {
                let (a, b) = (num(0), num(1));
                let v = match m {
                    "sin" => crate::javakit_rt::sin(a),
                    "cos" => crate::javakit_rt::cos(a),
                    "tan" => crate::javakit_rt::tan(a),
                    "asin" => crate::javakit_rt::asin(a),
                    "acos" => crate::javakit_rt::acos(a),
                    "atan" => crate::javakit_rt::atan(a),
                    "atan2" => crate::javakit_rt::atan2(a, b),
                    "exp" => crate::javakit_rt::exp(a),
                    "expm1" => crate::javakit_rt::exp(a) - 1.0,
                    "log" => crate::javakit_rt::ln(a),
                    "log1p" => crate::javakit_rt::ln(1.0 + a),
                    "log2" => crate::javakit_rt::ln(a) / core::f64::consts::LN_2,
                    "log10" => js_log10(a),
                    "cbrt" => crate::javakit_rt::cbrt(a),
                    "sinh" => (crate::javakit_rt::exp(a) - crate::javakit_rt::exp(-a)) / 2.0,
                    "cosh" => (crate::javakit_rt::exp(a) + crate::javakit_rt::exp(-a)) / 2.0,
                    "tanh" => {
                        let (p, q) = (crate::javakit_rt::exp(a), crate::javakit_rt::exp(-a));
                        (p - q) / (p + q)
                    }
                    "hypot" => js_sqrt(args.iter().map(|x| x.to_num() * x.to_num()).sum()),
                    "fround" => a as f32 as f64,
                    "clz32" => (to_i32(&a0) as u32).leading_zeros() as f64,
                    "imul" => to_i32(&a0).wrapping_mul(to_i32(&a1)) as f64,
                    _ => return self.try_namespace_call(ns, m, args, dom),
                };
                JsVal::Num(v)
            }
            ("console", _) => {
                let msg = args.iter().map(|a| inspect(a, 0, true)).collect::<Vec<_>>().join(" ");
                match m {
                    "warn" => self.push_log(format!("[warn] {}", msg)),
                    "error" => self.push_log(format!("[error] {}", msg)),
                    "assert" => {
                        if !a0.is_truthy() {
                            let rest = args.iter().skip(1).map(|a| inspect(a, 0, true)).collect::<Vec<_>>().join(" ");
                            self.push_log(format!("[error] Assertion failed: {}", rest));
                        }
                    }
                    "table" | "dir" | "dirxml" => self.push_log(inspect(&a0, 0, false)),
                    "time" | "timeEnd" | "timeLog" => {
                        let label = if args.is_empty() { String::from("default") } else { a0.to_js_string() };
                        let key = format!("__time_{}", label);
                        let now = timer::uptime_ms() as f64;
                        if m == "time" {
                            self.storage.insert(key, format!("{}", now));
                        } else {
                            let t0 = self.storage.get(&key).map(|s| parse_js_float(s)).unwrap_or(now);
                            self.push_log(format!("{}: {} ms", label, format_num(now - t0)));
                            if m == "timeEnd" {
                                self.storage.remove(&key);
                            }
                        }
                    }
                    "count" => {
                        let label = if args.is_empty() { String::from("default") } else { a0.to_js_string() };
                        let key = format!("__count_{}", label);
                        let n = self.storage.get(&key).map(|s| parse_js_float(s)).unwrap_or(0.0) + 1.0;
                        self.storage.insert(key, format_num(n));
                        self.push_log(format!("{}: {}", label, format_num(n)));
                    }
                    "clear" => self.logs.clear(),
                    "group" | "groupCollapsed" => {
                        if !msg.is_empty() {
                            self.push_log(format!("▸ {}", msg));
                        }
                    }
                    "groupEnd" | "profile" | "profileEnd" | "timeStamp" => {}
                    "trace" => self.push_log(format!("Trace: {}", msg)),
                    _ => self.push_log(msg),
                }
                JsVal::Undefined
            }
            ("JSON", "stringify") => {
                if matches!(a0, JsVal::Undefined | JsVal::Func(_) | JsVal::Native(_)) {
                    JsVal::Undefined
                } else {
                    let ind = match args.get(2) {
                        Some(JsVal::Num(n)) if *n > 0.0 => " ".repeat((*n as usize).min(10)),
                        Some(JsVal::Str(s)) => s.chars().take(10).collect(),
                        _ => String::new(),
                    };
                    let mut v = a0.clone();
                    // array replacer: keep listed keys
                    if let (JsVal::Array(keep), JsVal::Object(o)) = (&a1, &a0) {
                        let keep: Vec<String> = keep.borrow().iter().map(|k| k.to_js_string()).collect();
                        let mut nm = BTreeMap::new();
                        for k in keep {
                            if let Some(x) = o.borrow().get(&k) {
                                obj_insert(&mut nm, k.clone(), x.clone());
                            }
                        }
                        v = new_obj(nm);
                    }
                    if is_callable(&a1) {
                        v = self.json_replace(&a1, JsVal::Str(String::new()), v, scopes, dom, 0)?;
                    }
                    if ind.is_empty() {
                        JsVal::Str(json_stringify(&v, 0))
                    } else {
                        JsVal::Str(json_pretty(&v, &ind, 0))
                    }
                }
            }
            ("JSON", "parse") => {
                let s = a0.to_js_string();
                match json_parse(&s) {
                    Ok(v) => v,
                    Err(e) => return Err(JsErr::Throw(self.make_error("SyntaxError", &e))),
                }
            }
            ("Object", _) => match m {
                "keys" | "getOwnPropertyNames" => new_arr(self.own_keys(&a0).into_iter().map(JsVal::Str).collect()),
                "values" => {
                    let keys = self.own_keys(&a0);
                    let mut out = Vec::new();
                    for k in keys {
                        out.push(self.get_prop(&a0, &k, scopes, dom)?);
                    }
                    new_arr(out)
                }
                "entries" => {
                    let keys = self.own_keys(&a0);
                    let mut out = Vec::new();
                    for k in keys {
                        let v = self.get_prop(&a0, &k, scopes, dom)?;
                        out.push(new_arr(vec![JsVal::Str(k), v]));
                    }
                    new_arr(out)
                }
                "assign" => {
                    for src in args.iter().skip(1) {
                        let keys = self.own_keys(src);
                        for k in keys {
                            let v = self.get_prop(src, &k, scopes, dom)?;
                            self.set_prop(&a0, &k, v, scopes, dom)?;
                        }
                    }
                    a0
                }
                "fromEntries" => {
                    let mut out = BTreeMap::new();
                    for e in self.iter_values(&a0) {
                        if let JsVal::Array(p) = e {
                            let p = p.borrow();
                            obj_insert(&mut out, arg(&p, 0).to_js_string(), arg(&p, 1));
                        }
                    }
                    new_obj(out)
                }
                "create" => {
                    let mut out = BTreeMap::new();
                    if let JsVal::Object(_) = &a0 {
                        out.insert(String::from("__proto__"), a0.clone());
                    }
                    let o = new_obj(out);
                    if let JsVal::Object(props) = &a1 {
                        let keys = visible_keys(&props.borrow());
                        for k in keys {
                            let desc = props.borrow().get(&k).cloned().unwrap_or(JsVal::Undefined);
                            self.define_prop(&o, &k, &desc);
                        }
                    }
                    o
                }
                "getPrototypeOf" => match &a0 {
                    JsVal::Object(o) => o.borrow().get("__proto__").cloned().unwrap_or(JsVal::Null),
                    JsVal::Func(f) => f.props.borrow().get("__parent").cloned().unwrap_or(JsVal::Null),
                    _ => JsVal::Null,
                },
                "setPrototypeOf" => {
                    if let JsVal::Object(o) = &a0 {
                        o.borrow_mut().insert(String::from("__proto__"), a1.clone());
                    }
                    a0
                }
                "defineProperty" => {
                    self.define_prop(&a0, &a1.to_js_string(), &arg(args, 2));
                    a0
                }
                "defineProperties" => {
                    if let JsVal::Object(props) = &a1 {
                        let keys = visible_keys(&props.borrow());
                        for k in keys {
                            let desc = props.borrow().get(&k).cloned().unwrap_or(JsVal::Undefined);
                            self.define_prop(&a0, &k, &desc);
                        }
                    }
                    a0
                }
                "getOwnPropertyDescriptor" => {
                    let k = a1.to_js_string();
                    if !self.has_property(&a0, &k, scopes, dom).unwrap_or(false) {
                        JsVal::Undefined
                    } else {
                        let v = self.get_prop(&a0, &k, scopes, dom)?;
                        let mut d = BTreeMap::new();
                        obj_insert(&mut d, String::from("value"), v);
                        obj_insert(&mut d, String::from("writable"), JsVal::Bool(true));
                        obj_insert(&mut d, String::from("enumerable"), JsVal::Bool(true));
                        obj_insert(&mut d, String::from("configurable"), JsVal::Bool(true));
                        new_obj(d)
                    }
                }
                "getOwnPropertySymbols" => new_arr(Vec::new()),
                "hasOwn" => JsVal::Bool(self.own_keys(&a0).contains(&a1.to_js_string())),
                "is" => JsVal::Bool(match (&a0, &a1) {
                    (JsVal::Num(x), JsVal::Num(y)) => (x.is_nan() && y.is_nan()) || (x == y && x.is_sign_negative() == y.is_sign_negative()),
                    _ => a0.strict_eq(&a1),
                }),
                "freeze" | "seal" | "preventExtensions" => a0,
                "isFrozen" | "isSealed" => JsVal::Bool(false),
                "isExtensible" => JsVal::Bool(true),
                "groupBy" => {
                    let mut out = BTreeMap::new();
                    for (i, it) in self.iter_values(&a0).into_iter().enumerate() {
                        let k = self.invoke_this(&a1, JsVal::Undefined, vec![it.clone(), JsVal::Num(i as f64)], scopes, dom)?.to_js_string();
                        if !out.contains_key(&k) {
                            obj_insert(&mut out, k.clone(), new_arr(Vec::new()));
                        }
                        if let Some(JsVal::Array(a)) = out.get(&k) {
                            a.borrow_mut().push(it);
                        }
                    }
                    new_obj(out)
                }
                _ => return self.try_namespace_call(ns, m, args, dom),
            },
            ("Array", _) => match m {
                "isArray" => JsVal::Bool(matches!(a0, JsVal::Array(_))),
                "of" => new_arr(args.to_vec()),
                "from" => {
                    let mut items = match &a0 {
                        JsVal::Object(o) if obj_kind(o).is_empty() && !o.borrow().contains_key("length") => Vec::new(),
                        other => self.iter_values(other),
                    };
                    if let JsVal::Object(o) = &a0 {
                        if obj_kind(o).is_empty() && items.is_empty() {
                            let len = o.borrow().get("length").map(|v| v.to_num()).unwrap_or(0.0);
                            items = vec![JsVal::Undefined; (len.max(0.0) as usize).min(100_000)];
                        }
                    }
                    if is_callable(&a1) {
                        let mut out = Vec::with_capacity(items.len());
                        for (i, it) in items.into_iter().enumerate() {
                            out.push(self.invoke_this(&a1, JsVal::Undefined, vec![it, JsVal::Num(i as f64)], scopes, dom)?);
                        }
                        items = out;
                    }
                    new_arr(items)
                }
                _ => return self.try_namespace_call(ns, m, args, dom),
            },
            ("Number", _) => match m {
                "isSafeInteger" => JsVal::Bool(matches!(a0, JsVal::Num(n) if n.is_finite() && js_trunc(n) == n && js_abs(n) <= 9007199254740991.0)),
                "parseFloat" => JsVal::Num(parse_float_prefix(&a0.to_js_string())),
                "parseInt" => JsVal::Num(parse_js_int(&a0.to_js_string(), args.get(1).map(|v| v.to_num() as i64))),
                _ => return self.try_namespace_call(ns, m, args, dom),
            },
            ("String", _) => match m {
                "fromCodePoint" | "fromCharCode" => JsVal::Str(args.iter().filter_map(|a| char::from_u32(a.to_num().max(0.0) as u32)).collect()),
                "raw" => {
                    // String.raw({raw: [...]}, ...subs) – parser passes cooked strings; good enough
                    let parts = match &a0 {
                        JsVal::Object(o) => o.borrow().get("raw").cloned().unwrap_or(JsVal::Undefined),
                        other => other.clone(),
                    };
                    let parts = self.iter_values(&parts);
                    let mut out = String::new();
                    for (i, p) in parts.iter().enumerate() {
                        out.push_str(&p.to_js_string());
                        if i + 1 < parts.len() {
                            out.push_str(&arg(args, i + 1).to_js_string());
                        }
                    }
                    JsVal::Str(out)
                }
                _ => return self.try_namespace_call(ns, m, args, dom),
            },
            ("Date", "now") => JsVal::Num(js_floor(self.now_ms())),
            ("Date", "parse") => JsVal::Num(parse_date(&a0.to_js_string())),
            ("Date", "UTC") => {
                let g = |i: usize, d: f64| args.get(i).map(|v| v.to_num()).unwrap_or(d);
                JsVal::Num(make_time(g(0, 1970.0), g(1, 0.0), g(2, 1.0), g(3, 0.0), g(4, 0.0), g(5, 0.0), g(6, 0.0)))
            }
            ("Promise", _) => match m {
                "resolve" => self.promise_resolved(a0),
                "reject" => self.promise_rejected(a0),
                "all" | "allSettled" | "race" | "any" => {
                    let items = self.iter_values(&a0);
                    self.promise_combinator(m, items, scopes, dom)?
                }
                "withResolvers" => {
                    let p = self.new_promise();
                    let mut o = BTreeMap::new();
                    o.insert(String::from("resolve"), native("promise:resolve", JsVal::Object(p.clone())));
                    o.insert(String::from("reject"), native("promise:reject", JsVal::Object(p.clone())));
                    o.insert(String::from("promise"), JsVal::Object(p));
                    new_obj(o)
                }
                _ => return Ok(None),
            },
            ("Symbol", "for") => JsVal::Str(format!("@@{}", a0.to_js_string())),
            ("Symbol", "keyFor") => JsVal::Str(a0.to_js_string().trim_start_matches("@@").to_string()),
            ("performance", _) => match m {
                "now" => {
                    let us = timer::uptime_ms() as f64;
                    JsVal::Num(us)
                }
                "getEntriesByType" | "getEntriesByName" | "getEntries" => new_arr(Vec::new()),
                _ => JsVal::Undefined,
            },
            ("crypto", "getRandomValues") => {
                if let JsVal::Array(a) = &a0 {
                    let n = a.borrow().len();
                    for i in 0..n {
                        let r = js_floor(self.next_rand() * 256.0);
                        a.borrow_mut()[i] = JsVal::Num(r);
                    }
                }
                a0
            }
            ("history", _) => match m {
                "pushState" | "replaceState" => {
                    self.globals.insert(String::from("__history_state"), a0.clone());
                    JsVal::Undefined
                }
                "back" | "forward" | "go" => JsVal::Undefined,
                _ => JsVal::Undefined,
            },
            ("location", "reload") => {
                let u = dom.borrow().map(|d| d.url()).unwrap_or_default();
                if let Some(d) = dom.borrow() {
                    d.request_navigate(u);
                }
                JsVal::Undefined
            }
            ("location", "toString") => JsVal::Str(dom.borrow().map(|d| d.url()).unwrap_or_default()),
            ("localStorage" | "sessionStorage", "key") => {
                let i = num(0).max(0.0) as usize;
                self.storage.keys().filter(|k| !k.starts_with("__")).nth(i).cloned().map(JsVal::Str).unwrap_or(JsVal::Null)
            }
            ("Reflect", _) => match m {
                "has" => JsVal::Bool(self.has_property(&a0, &a1.to_js_string(), scopes, dom)?),
                "get" => self.get_prop(&a0, &a1.to_js_string(), scopes, dom)?,
                "set" => {
                    self.set_prop(&a0, &a1.to_js_string(), arg(args, 2), scopes, dom)?;
                    JsVal::Bool(true)
                }
                "ownKeys" => new_arr(self.own_keys(&a0).into_iter().map(JsVal::Str).collect()),
                "apply" => {
                    let list = self.iter_values(&arg(args, 2));
                    self.invoke_this(&a0, a1, list, scopes, dom)?
                }
                "construct" => {
                    let list = self.iter_values(&a1);
                    self.construct(a0, list, scopes, dom)?
                }
                "getPrototypeOf" => return self.ns_call("Object", "getPrototypeOf", args, scopes, dom),
                "setPrototypeOf" => return self.ns_call("Object", "setPrototypeOf", args, scopes, dom),
                "defineProperty" => {
                    self.define_prop(&a0, &a1.to_js_string(), &arg(args, 2));
                    JsVal::Bool(true)
                }
                "deleteProperty" => {
                    if let JsVal::Object(o) = &a0 {
                        o.borrow_mut().remove(&a1.to_js_string());
                    }
                    JsVal::Bool(true)
                }
                _ => JsVal::Undefined,
            },
            ("CSS", "supports") => JsVal::Bool(true),
            ("CSS", "escape") => JsVal::Str(a0.to_js_string().chars().flat_map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { vec![c] } else { vec!['\\', c] }).collect()),
            ("customElements", "get") => JsVal::Undefined,
            ("customElements", "whenDefined") => self.promise_resolved(JsVal::Undefined),
            ("customElements", _) => JsVal::Undefined,
            ("navigator", "sendBeacon" | "vibrate" | "javaEnabled") => JsVal::Bool(m == "sendBeacon"),
            ("navigator", "share" | "requestMediaKeySystemAccess" | "getBattery") => self.promise_rejected(JsVal::Str(String::from("NotSupportedError"))),
            ("window", _) => match m {
                "addEventListener" | "removeEventListener" => {
                    self.add_listener("window", m == "addEventListener", &a0.to_js_string(), a1);
                    JsVal::Undefined
                }
                "dispatchEvent" => {
                    let t = match &a0 {
                        JsVal::Object(o) => o.borrow().get("type").map(|v| v.to_js_string()).unwrap_or_default(),
                        _ => String::new(),
                    };
                    self.run_listeners("window", &t, a0.clone(), scopes, dom)?;
                    JsVal::Bool(true)
                }
                "scrollTo" | "scroll" | "scrollBy" => {
                    let y = match &a0 {
                        JsVal::Object(o) => o.borrow().get("top").map(|v| v.to_num()).unwrap_or(0.0),
                        _ => num(1),
                    };
                    if y.is_finite() {
                        let cur = dom.borrow().map(|d| d.scroll_pos()).unwrap_or(0.0);
                        let ny = if m == "scrollBy" { cur + y } else { y };
                        if let Some(d) = dom.borrow() {
                            d.scroll_to(ny.max(0.0));
                        }
                    }
                    JsVal::Undefined
                }
                "open" => {
                    let u = a0.to_js_string();
                    if !u.is_empty() {
                        if let Some(d) = dom.borrow() {
                            d.request_navigate(u);
                        }
                    }
                    JsVal::Null
                }
                "close" | "focus" | "blur" | "print" | "stop" | "postMessage" | "moveTo" | "resizeTo" => JsVal::Undefined,
                "getSelection" => {
                    let mut s = BTreeMap::new();
                    s.insert(String::from("rangeCount"), JsVal::Num(0.0));
                    s.insert(String::from("isCollapsed"), JsVal::Bool(true));
                    s.insert(String::from("toString"), native("const", JsVal::Str(String::new())));
                    s.insert(String::from("removeAllRanges"), native("noop", JsVal::Undefined));
                    s.insert(String::from("addRange"), native("noop", JsVal::Undefined));
                    new_obj(s)
                }
                _ => {
                    if let Some(f) = self.globals.get(m).cloned() {
                        return Ok(Some(self.invoke_this(&f, JsVal::Undefined, args.to_vec(), scopes, dom)?));
                    }
                    return self.call_global(m, args.to_vec(), scopes, dom).map(Some);
                }
            },
            ("document", _) => match m {
                "addEventListener" | "removeEventListener" => {
                    let ev = a0.to_js_string();
                    if m == "addEventListener" && (ev == "DOMContentLoaded" || ev == "load" || ev == "readystatechange") {
                        self.ready_listeners.push(a1);
                    } else {
                        self.add_listener("document", m == "addEventListener", &ev, a1);
                    }
                    JsVal::Undefined
                }
                "dispatchEvent" => {
                    let t = match &a0 {
                        JsVal::Object(o) => o.borrow().get("type").map(|v| v.to_js_string()).unwrap_or_default(),
                        _ => String::new(),
                    };
                    self.run_listeners("document", &t, a0.clone(), scopes, dom)?;
                    JsVal::Bool(true)
                }
                "createElement" | "createElementNS" => {
                    let tag = if m == "createElementNS" { a1.to_js_string() } else { a0.to_js_string() };
                    let tag = tag.rsplit(':').next().unwrap_or("div").to_ascii_lowercase();
                    match dom.borrow().and_then(|d| d.create_element(&tag)) {
                        Some(id) => JsVal::DomElem(id),
                        None => return self.try_namespace_call(ns, m, args, dom),
                    }
                }
                "createTextNode" | "createComment" => {
                    let txt = if m == "createComment" { String::new() } else { a0.to_js_string() };
                    match dom.borrow().and_then(|d| d.create_text(&txt)) {
                        Some(id) => JsVal::DomElem(id),
                        None => return self.try_namespace_call("document", "createTextNode", args, dom),
                    }
                }
                "createDocumentFragment" => dom.borrow().and_then(|d| d.create_element("#fragment")).map(JsVal::DomElem).unwrap_or(JsVal::Null),
                "importNode" | "adoptNode" => match &a0 {
                    JsVal::DomElem(id) => {
                        let deep = a1.is_truthy() || m == "adoptNode";
                        dom.borrow().and_then(|d| d.clone_node(id, deep)).map(JsVal::DomElem).unwrap_or(JsVal::Null)
                    }
                    _ => a0,
                },
                "getElementById" => {
                    let id = a0.to_js_string();
                    let found = dom.borrow().map(|d| d.has_element(&id)).unwrap_or(false);
                    if found { JsVal::DomElem(self.canon(&id, dom)) } else { JsVal::Null }
                }
                "getElementsByName" => new_arr(self.dom_query(&format!("[name=\"{}\"]", a0.to_js_string()), dom)),
                "querySelector" => {
                    let sel = a0.to_js_string();
                    dom.borrow().and_then(|d| d.query_selector(&sel)).map(JsVal::DomElem).unwrap_or(JsVal::Null)
                }
                "querySelectorAll" => new_arr(self.dom_query(&a0.to_js_string(), dom)),
                "getElementsByTagName" => new_arr(self.dom_query(&a0.to_js_string(), dom)),
                "getElementsByClassName" => {
                    let sel: String = a0.to_js_string().split_whitespace().map(|c| format!(".{}", c)).collect();
                    new_arr(self.dom_query(&sel, dom))
                }
                "writeln" => {
                    let html = args.iter().map(|a| a.to_js_string()).collect::<Vec<_>>().join("") + "\n";
                    if let Some(d) = dom.borrow() {
                        d.write_html(html);
                    }
                    JsVal::Undefined
                }
                "createEvent" => self.construct_builtin("Event", vec![JsVal::Str(String::new())], scopes, dom)?,
                "hasFocus" => JsVal::Bool(true),
                "execCommand" | "queryCommandSupported" => JsVal::Bool(false),
                "elementFromPoint" => JsVal::Null,
                "elementsFromPoint" => new_arr(Vec::new()),
                "getSelection" => return self.ns_call("window", "getSelection", args, scopes, dom),
                "open" | "close" => JsVal::Undefined,
                "createRange" => {
                    let mut r = BTreeMap::new();
                    r.insert(String::from("setStart"), native("noop", JsVal::Undefined));
                    r.insert(String::from("setEnd"), native("noop", JsVal::Undefined));
                    r.insert(String::from("selectNodeContents"), native("noop", JsVal::Undefined));
                    r.insert(String::from("collapse"), native("noop", JsVal::Undefined));
                    new_obj(r)
                }
                _ => return self.try_namespace_call(ns, m, args, dom),
            },
            _ => {
                if let Some(r) = self.try_namespace_call(ns, m, args, dom)? {
                    return Ok(Some(r));
                }
                // Intl.X(), navigator.x() …
                return Ok(None);
            }
        };
        Ok(Some(r))
    }

    fn json_replace(&mut self, f: &JsVal, key: JsVal, v: JsVal, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>, depth: usize) -> Result<JsVal, JsErr> {
        let v = self.invoke_this(f, JsVal::Undefined, vec![key, v], scopes, dom)?;
        if depth > 10 {
            return Ok(v);
        }
        Ok(match &v {
            JsVal::Object(o) if obj_kind(o).is_empty() => {
                let keys = visible_keys(&o.borrow());
                let mut out = BTreeMap::new();
                for k in keys {
                    let x = o.borrow().get(&k).cloned().unwrap_or(JsVal::Undefined);
                    let r = self.json_replace(f, JsVal::Str(k.clone()), x, scopes, dom, depth + 1)?;
                    if !matches!(r, JsVal::Undefined) {
                        obj_insert(&mut out, k, r);
                    }
                }
                new_obj(out)
            }
            JsVal::Array(a) => {
                let items = a.borrow().clone();
                let mut out = Vec::new();
                for (i, x) in items.into_iter().enumerate() {
                    out.push(self.json_replace(f, JsVal::Str(format!("{}", i)), x, scopes, dom, depth + 1)?);
                }
                new_arr(out)
            }
            _ => v,
        })
    }

    fn own_keys(&self, v: &JsVal) -> Vec<String> {
        match v {
            JsVal::Object(o) => {
                let m = o.borrow();
                let mut keys = visible_keys(&m);
                if obj_kind(o) == "MatchArray" {
                    keys.retain(|k| prop_index(k).is_some());
                }
                keys
            }
            JsVal::Array(a) => (0..a.borrow().len()).map(|i| format!("{}", i)).collect(),
            JsVal::Str(s) => (0..s.chars().count()).map(|i| format!("{}", i)).collect(),
            JsVal::Func(f) => f.props.borrow().keys().filter(|k| !k.starts_with("__") && *k != "prototype").cloned().collect(),
            _ => Vec::new(),
        }
    }

    fn define_prop(&mut self, target: &JsVal, key: &str, desc: &JsVal) {
        let JsVal::Object(d) = desc else { return };
        let d = d.borrow();
        let ins = |k: String, v: JsVal| match target {
            JsVal::Object(o) => {
                if k.starts_with("__") {
                    o.borrow_mut().insert(k, v);
                } else {
                    obj_insert(&mut o.borrow_mut(), k, v);
                }
            }
            JsVal::Func(f) => {
                f.props.borrow_mut().insert(k, v);
            }
            _ => {}
        };
        if let Some(g) = d.get("get") {
            ins(format!("__get_{}", key), g.clone());
        }
        if let Some(s) = d.get("set") {
            ins(format!("__set_{}", key), s.clone());
        }
        if let Some(v) = d.get("value") {
            ins(String::from(key), v.clone());
        }
    }

    // ───────────── events ─────────────

    fn add_listener(&mut self, target: &str, add: bool, ty: &str, cb: JsVal) {
        if !is_callable(&cb) && !matches!(cb, JsVal::Object(_)) {
            return;
        }
        let key = format!("{}|{}", target, ty);
        if add {
            // Event dispatch is on the keyboard hot path. Keep a compact index
            // so checking whether an event is used does not scan every listener.
            self.listener_types.insert(String::from(ty));
        }
        let list = self.listeners.entry(key).or_default();
        if add {
            if !list.iter().any(|x| x.strict_eq(&cb)) && list.len() < 64 {
                list.push(cb);
            }
        } else {
            list.retain(|x| !x.strict_eq(&cb));
        }
    }

    fn run_listeners(&mut self, target: &str, ty: &str, evt: JsVal, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<(), JsErr> {
        let mut cbs = self.listeners.get(&format!("{}|{}", target, ty)).cloned().unwrap_or_default();
        if let Some(h) = self.expandos.get(target).and_then(|m| m.borrow().get(&format!("on{}", ty)).cloned()) {
            if is_callable(&h) {
                cbs.push(h);
            }
        }
        let this = match target {
            "window" => native("ns:window", JsVal::Undefined),
            "document" => native("ns:document", JsVal::Undefined),
            id => JsVal::DomElem(String::from(id)),
        };
        if let JsVal::Object(o) = &evt {
            o.borrow_mut().insert(String::from("currentTarget"), this.clone());
        }
        for cb in cbs {
            let r = if let JsVal::Object(h) = &cb {
                // listener object with handleEvent
                match proto_get(h, "handleEvent") {
                    Some(f) => self.invoke_this(&f, cb.clone(), vec![evt.clone()], scopes, dom),
                    None => Ok(JsVal::Undefined),
                }
            } else {
                self.invoke_this(&cb, this.clone(), vec![evt.clone()], scopes, dom)
            };
            match r {
                Ok(JsVal::Bool(false)) => self.prevented = true,
                Ok(_) => {}
                Err(JsErr::Throw(e)) => self.push_log(format!("[Error] Uncaught {}", inspect(&e, 0, true))),
                Err(f) => return Err(f),
            }
            if let JsVal::Object(o) = &evt {
                if o.borrow().contains_key("__stop_now") {
                    break;
                }
            }
        }
        Ok(())
    }

    fn make_event(&self, ty: &str, target: JsVal) -> JsVal {
        let mut m = BTreeMap::new();
        m.insert(String::from("__kind"), JsVal::Str(String::from("Event")));
        m.insert(String::from("type"), JsVal::Str(String::from(ty)));
        m.insert(String::from("target"), target.clone());
        m.insert(String::from("srcElement"), target);
        m.insert(String::from("bubbles"), JsVal::Bool(true));
        m.insert(String::from("cancelable"), JsVal::Bool(true));
        m.insert(String::from("defaultPrevented"), JsVal::Bool(false));
        m.insert(String::from("isTrusted"), JsVal::Bool(true));
        m.insert(String::from("timeStamp"), JsVal::Num(timer::uptime_ms() as f64));
        m.insert(String::from("button"), JsVal::Num(0.0));
        m.insert(String::from("detail"), JsVal::Num(1.0));
        for k in ["clientX", "clientY", "pageX", "pageY", "offsetX", "offsetY", "screenX", "screenY"] {
            m.insert(String::from(k), JsVal::Num(0.0));
        }
        for k in ["ctrlKey", "shiftKey", "altKey", "metaKey", "repeat", "isComposing"] {
            m.insert(String::from(k), JsVal::Bool(false));
        }
        new_obj(m)
    }

    /// Dispatches a DOM event along `chain` (target first, then ancestors), then document and window.
    /// Returns true when a listener called preventDefault().
    pub fn dispatch_event(&mut self, chain: &[String], ty: &str, extra: &[(&str, JsVal)], dom: &mut dyn JsDomHost) -> bool {
        on_js_stack(|| self.dispatch_event_impl(chain, ty, extra, dom))
    }

    fn dispatch_event_impl(&mut self, chain: &[String], ty: &str, extra: &[(&str, JsVal)], dom: &mut dyn JsDomHost) -> bool {
        let Some(target) = chain.first() else { return false };
        let has_any = self.listener_types.contains(ty)
            || chain.iter().any(|id| self.expandos.get(id).map(|m| m.borrow().contains_key(&format!("on{}", ty))).unwrap_or(false));
        if !has_any {
            return false;
        }
        self.steps = 0;
        self.call_depth = 0;
        self.prevented = false;
        let mut dom_slot = DomSlot(Some(dom));
        let mut scopes: Vec<ScopeFrame> = Vec::new();
        let evt = self.make_event(ty, JsVal::DomElem(target.clone()));
        if let JsVal::Object(o) = &evt {
            for (k, v) in extra {
                o.borrow_mut().insert(String::from(*k), v.clone());
            }
        }
        let mut path: Vec<String> = chain.to_vec();
        path.push(String::from("document"));
        path.push(String::from("window"));
        for id in &path {
            if let Err(e) = self.run_listeners(id, ty, evt.clone(), &mut scopes, &mut dom_slot) {
                self.push_log(format!("[Error] {}", e.into_string()));
                break;
            }
            if let JsVal::Object(o) = &evt {
                if o.borrow().contains_key("__stop") {
                    break;
                }
            }
        }
        core::mem::take(&mut self.prevented)
    }
}

fn expr_label(e: &Expr) -> String {
    match e {
        Expr::Ident(n) => n.clone(),
        Expr::Member(o, p) | Expr::OptMember(o, p) => format!("{}.{}", expr_label(o), p),
        Expr::Call(c, _) | Expr::OptCall(c, _) => format!("{}(...)", expr_label(c)),
        Expr::Index(o, _) | Expr::OptIndex(o, _) => format!("{}[...]", expr_label(o)),
        Expr::Val(v) => v.to_js_string(),
        _ => String::from("expresión"),
    }
}

// ───────────────────────────── methods ─────────────────────────────

impl JsEngine {
    fn call_method(&mut self, recv: JsVal, method: &str, args: Vec<JsVal>, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<JsVal, JsErr> {
        let a0 = arg(&args, 0);
        let a1 = arg(&args, 1);
        match &recv {
            JsVal::Str(s) => {
                if let Some(r) = self.string_method(s, method, &args, scopes, dom)? {
                    return Ok(r);
                }
            }
            JsVal::Array(a) => {
                if let Some(r) = self.array_method(a, method, &args, scopes, dom)? {
                    return Ok(r);
                }
            }
            JsVal::Num(x) => {
                let x = *x;
                return Ok(match method {
                    "toFixed" => JsVal::Str(to_fixed(x, (a0.to_num().max(0.0) as usize).min(100))),
                    "toPrecision" if !matches!(a0, JsVal::Undefined) => JsVal::Str(to_precision(x, (a0.to_num().max(1.0) as usize).min(100))),
                    "toExponential" => JsVal::Str(to_exponential(x, if matches!(a0, JsVal::Undefined) { None } else { Some(a0.to_num().max(0.0) as usize) })),
                    "toString" if !matches!(a0, JsVal::Undefined) => {
                        let r = a0.to_num() as u32;
                        JsVal::Str(if (2..=36).contains(&r) && r != 10 { to_radix(x, r) } else { format_num(x) })
                    }
                    "toLocaleString" => {
                        let (mut mn, mut mx) = (0usize, 3usize);
                        let mut style = String::new();
                        let mut cur = String::from("EUR");
                        if let JsVal::Object(o) = &a1 {
                            let o = o.borrow();
                            if let Some(v) = o.get("minimumFractionDigits") {
                                mn = v.to_num() as usize;
                                mx = mx.max(mn);
                            }
                            if let Some(v) = o.get("maximumFractionDigits") {
                                mx = v.to_num() as usize;
                            }
                            if let Some(v) = o.get("style") {
                                style = v.to_js_string();
                            }
                            if let Some(v) = o.get("currency") {
                                cur = v.to_js_string();
                            }
                        }
                        format_intl_number(x, mn, mx, &style, &cur)
                    }
                    _ => JsVal::Str(format_num(x)),
                });
            }
            JsVal::Bool(b) => return Ok(if method == "valueOf" { JsVal::Bool(*b) } else { JsVal::Str(recv.to_js_string()) }),
            JsVal::Func(_) | JsVal::Native(_) => match method {
                "call" => {
                    let rest = args.get(1..).map(|s| s.to_vec()).unwrap_or_default();
                    return self.invoke_this(&recv, a0, rest, scopes, dom);
                }
                "apply" => {
                    let list = self.iter_values(&a1);
                    return self.invoke_this(&recv, a0, list, scopes, dom);
                }
                "bind" => {
                    let mut d = vec![recv.clone(), a0];
                    d.extend(args.get(1..).map(|s| s.to_vec()).unwrap_or_default());
                    return Ok(native("bound", new_arr(d)));
                }
                "toString" => return Ok(JsVal::Str(recv.to_js_string())),
                _ => {
                    let f = self.get_prop(&recv, method, scopes, dom)?;
                    if is_callable(&f) {
                        return self.invoke_this(&f, recv.clone(), args, scopes, dom);
                    }
                    if let JsVal::Native(n) = &recv {
                        if let Some(ns) = n.name.strip_prefix("ns:").or_else(|| n.name.strip_prefix("fn:")) {
                            if let Some(r) = self.ns_call(ns, method, &args, scopes, dom)? {
                                return Ok(r);
                            }
                        }
                    }
                    return Err(type_error(format!("{}.{} no es una función", recv.to_js_string(), method)));
                }
            },
            JsVal::Object(map) => {
                if let Some(f) = proto_get(map, method).filter(is_callable) {
                    return self.invoke_this(&f, recv.clone(), args, scopes, dom);
                }
                if let Some(r) = self.object_method(map, &recv, method, &args, scopes, dom)? {
                    return Ok(r);
                }
                match method {
                    "hasOwnProperty" | "propertyIsEnumerable" => {
                        let k = a0.to_js_string();
                        return Ok(JsVal::Bool(!k.starts_with("__") && map.borrow().contains_key(&k)));
                    }
                    "isPrototypeOf" => {
                        if let JsVal::Object(o) = &a0 {
                            let mut cur = o.borrow().get("__proto__").cloned();
                            for _ in 0..64 {
                                match cur {
                                    Some(JsVal::Object(p)) => {
                                        if Rc::ptr_eq(&p, map) {
                                            return Ok(JsVal::Bool(true));
                                        }
                                        cur = p.borrow().get("__proto__").cloned();
                                    }
                                    _ => break,
                                }
                            }
                        }
                        return Ok(JsVal::Bool(false));
                    }
                    "toString" | "toLocaleString" => return Ok(JsVal::Str(recv.to_js_string())),
                    "valueOf" => return Ok(recv.clone()),
                    "addEventListener" | "removeEventListener" | "dispatchEvent" => return Ok(JsVal::Undefined),
                    _ => {}
                }
                return Err(type_error(format!("{}.{} no es una función", inspect(&recv, 2, false), method)));
            }
            JsVal::DomElem(id) => {
                let id = self.canon(id, dom);
                if let Some(f) = self.expandos.get(&id).and_then(|m| m.borrow().get(method).cloned()).filter(is_callable) {
                    return self.invoke_this(&f, recv.clone(), args, scopes, dom);
                }
                if let Some(r) = self.elem_method(&id, method, &args, scopes, dom)? {
                    return Ok(r);
                }
            }
            JsVal::DomClassList(id) => {
                let id = id.clone();
                let cur = dom.borrow().and_then(|d| d.get_attr(&id, "class")).unwrap_or_default();
                let mut list: Vec<String> = cur.split_whitespace().map(String::from).collect();
                let names: Vec<String> = args.iter().map(|a| a.to_js_string()).collect();
                let mut changed = false;
                let r = match method {
                    "add" => {
                        for n in &names {
                            if !list.contains(n) {
                                list.push(n.clone());
                                changed = true;
                            }
                        }
                        JsVal::Undefined
                    }
                    "remove" => {
                        let before = list.len();
                        list.retain(|c| !names.contains(c));
                        changed = before != list.len();
                        JsVal::Undefined
                    }
                    "toggle" => {
                        let n = a0.to_js_string();
                        let has = list.contains(&n);
                        let want = if args.len() > 1 { a1.is_truthy() } else { !has };
                        if want && !has {
                            list.push(n);
                            changed = true;
                        } else if !want && has {
                            list.retain(|c| *c != n);
                            changed = true;
                        }
                        JsVal::Bool(want)
                    }
                    "contains" => JsVal::Bool(list.contains(&a0.to_js_string())),
                    "replace" => {
                        let (o, n) = (a0.to_js_string(), a1.to_js_string());
                        match list.iter().position(|c| *c == o) {
                            Some(i) => {
                                list[i] = n;
                                changed = true;
                                JsVal::Bool(true)
                            }
                            None => JsVal::Bool(false),
                        }
                    }
                    "item" => list.get(a0.to_num().max(0.0) as usize).cloned().map(JsVal::Str).unwrap_or(JsVal::Null),
                    "forEach" => {
                        for (i, c) in list.clone().into_iter().enumerate() {
                            self.invoke_val(&a0, vec![JsVal::Str(c), JsVal::Num(i as f64)], scopes, dom)?;
                        }
                        JsVal::Undefined
                    }
                    "toString" => JsVal::Str(cur.clone()),
                    "values" | "entries" | "keys" => new_arr(list.iter().cloned().map(JsVal::Str).collect()),
                    _ => return Err(type_error(format!("classList.{} no es una función", method))),
                };
                if changed {
                    if let Some(d) = dom.borrow() {
                        // add_class keeps tailwind generation working
                        for n in &list {
                            if !cur.split_whitespace().any(|c| c == n) {
                                d.add_class(&id, n);
                            }
                        }
                        d.set_attr(&id, "class", list.join(" "));
                    }
                }
                return Ok(r);
            }
            JsVal::DomStyle(id) => {
                let real = id.trim_end_matches("\u{1}computed").to_string();
                let p = a0.to_js_string();
                return Ok(match method {
                    "getPropertyValue" => {
                        if id.ends_with("\u{1}computed") {
                            JsVal::Str(dom.borrow().and_then(|d| d.computed_style(&real, &p)).unwrap_or_default())
                        } else {
                            JsVal::Str(dom.borrow().and_then(|d| d.get_style_prop(&real, &p)).unwrap_or_default())
                        }
                    }
                    "setProperty" => {
                        if let Some(d) = dom.borrow() {
                            d.set_style_prop(&real, &p, a1.to_js_string());
                        }
                        JsVal::Undefined
                    }
                    "removeProperty" => {
                        if let Some(d) = dom.borrow() {
                            d.set_style_prop(&real, &p, String::new());
                        }
                        JsVal::Str(String::new())
                    }
                    _ => JsVal::Undefined,
                });
            }
            _ => {}
        }
        self.call_method_old(recv, method, args, scopes, dom)
    }

    fn string_method(&mut self, s: &str, method: &str, args: &[JsVal], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<Option<JsVal>, JsErr> {
        let a0 = arg(args, 0);
        let a1 = arg(args, 1);
        let chars: Vec<char> = s.chars().collect();
        let len = chars.len();
        let sub = |a: usize, b: usize| -> JsVal { JsVal::Str(if a < b { chars[a..b].iter().collect() } else { String::new() }) };
        let find_from = |needle: &str, from: usize| -> Option<usize> {
            let n: Vec<char> = needle.chars().collect();
            if n.is_empty() {
                return Some(from.min(len));
            }
            (from..len.saturating_sub(n.len() - 1)).find(|&i| chars[i..].starts_with(&n))
        };
        Ok(Some(match method {
            "at" => {
                let i = a0.to_num();
                let i = if i.is_nan() { 0 } else { js_trunc(i) as isize };
                let p = if i < 0 { len as isize + i } else { i };
                if p >= 0 && (p as usize) < len { JsVal::Str(chars[p as usize].to_string()) } else { JsVal::Undefined }
            }
            "charAt" => {
                let i = a0.to_num();
                let i = if i.is_nan() { 0.0 } else { i };
                if i >= 0.0 && (i as usize) < len { JsVal::Str(chars[i as usize].to_string()) } else { JsVal::Str(String::new()) }
            }
            "charCodeAt" | "codePointAt" => {
                let i = a0.to_num();
                let i = if i.is_nan() { 0.0 } else { i };
                if i >= 0.0 && (i as usize) < len {
                    JsVal::Num(chars[i as usize] as u32 as f64)
                } else if method == "codePointAt" {
                    JsVal::Undefined
                } else {
                    JsVal::Num(f64::NAN)
                }
            }
            "indexOf" => {
                let from = norm_index(args.get(1), len, 0);
                JsVal::Num(find_from(&a0.to_js_string(), from).map(|i| i as f64).unwrap_or(-1.0))
            }
            "lastIndexOf" => {
                let n: Vec<char> = a0.to_js_string().chars().collect();
                let mut res = -1.0;
                if n.len() <= len {
                    for i in (0..=len - n.len()).rev() {
                        if chars[i..].starts_with(&n) {
                            res = i as f64;
                            break;
                        }
                    }
                }
                JsVal::Num(res)
            }
            "includes" => JsVal::Bool(find_from(&a0.to_js_string(), norm_index(args.get(1), len, 0)).is_some()),
            "startsWith" => {
                let p = norm_index(args.get(1), len, 0);
                let n: Vec<char> = a0.to_js_string().chars().collect();
                JsVal::Bool(chars[p..].starts_with(&n))
            }
            "endsWith" => {
                let e = norm_index(args.get(1), len, len);
                let n: Vec<char> = a0.to_js_string().chars().collect();
                JsVal::Bool(chars[..e].ends_with(&n))
            }
            "slice" => {
                let a = norm_index(args.first(), len, 0);
                let b = norm_index(args.get(1), len, len);
                sub(a, b)
            }
            "substring" => {
                let clamp = |v: Option<&JsVal>, d: usize| match v {
                    None | Some(JsVal::Undefined) => d,
                    Some(x) => {
                        let n = x.to_num();
                        if n.is_nan() || n < 0.0 { 0 } else { (n as usize).min(len) }
                    }
                };
                let (a, b) = (clamp(args.first(), 0), clamp(args.get(1), len));
                sub(a.min(b), a.max(b))
            }
            "substr" => {
                let a = norm_index(args.first(), len, 0);
                let n = match args.get(1) {
                    None | Some(JsVal::Undefined) => len,
                    Some(x) => x.to_num().max(0.0) as usize,
                };
                sub(a, (a + n).min(len))
            }
            "toUpperCase" | "toLocaleUpperCase" => JsVal::Str(s.to_uppercase()),
            "toLowerCase" | "toLocaleLowerCase" => JsVal::Str(s.to_lowercase()),
            "trimLeft" => JsVal::Str(String::from(s.trim_start())),
            "trimRight" => JsVal::Str(String::from(s.trim_end())),
            "concat" => JsVal::Str(format!("{}{}", s, args.iter().map(|a| a.to_js_string()).collect::<String>())),
            "localeCompare" => {
                let o = a0.to_js_string();
                let fold = |x: &str| -> String {
                    x.chars()
                        .map(|c| match c {
                            'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' => 'a',
                            'é' | 'è' | 'ë' | 'ê' | 'É' => 'e',
                            'í' | 'ì' | 'ï' | 'Í' => 'i',
                            'ó' | 'ò' | 'ö' | 'ô' | 'Ó' => 'o',
                            'ú' | 'ù' | 'ü' | 'Ú' | 'Ü' => 'u',
                            'ñ' | 'Ñ' => 'n',
                            c => c.to_ascii_lowercase(),
                        })
                        .collect()
                };
                let (x, y) = (fold(s), fold(&o));
                JsVal::Num(match x.cmp(&y).then(s.cmp(&o)) {
                    core::cmp::Ordering::Less => -1.0,
                    core::cmp::Ordering::Equal => 0.0,
                    core::cmp::Ordering::Greater => 1.0,
                })
            }
            "normalize" | "toString" | "valueOf" | "toWellFormed" => JsVal::Str(String::from(s)),
            "isWellFormed" => JsVal::Bool(true),
            "split" => {
                let limit = match &a1 {
                    JsVal::Undefined => usize::MAX,
                    v => v.to_num().max(0.0) as usize,
                };
                if let Some((re, _)) = self.regex_of(&a0)? {
                    let mut out = Vec::new();
                    if len == 0 {
                        if re.exec(&chars, 0, true).is_none() {
                            out.push(JsVal::Str(String::new()));
                        }
                        return Ok(Some(new_arr(out)));
                    }
                    let mut last = 0;
                    let mut p = 0;
                    while p < len && out.len() < limit {
                        match re.exec(&chars, p, true) {
                            Some(c) => {
                                let (a, b) = c[0].unwrap_or((p, p));
                                if b == a || b == last && a == last && false {
                                    p += 1;
                                    continue;
                                }
                                out.push(sub(last, a));
                                for g in c.iter().skip(1) {
                                    out.push(match g {
                                        Some((x, y)) => sub(*x, *y),
                                        None => JsVal::Undefined,
                                    });
                                }
                                last = b;
                                p = b;
                            }
                            None => p += 1,
                        }
                    }
                    if out.len() < limit {
                        out.push(sub(last, len));
                    }
                    out.truncate(limit);
                    new_arr(out)
                } else {
                    let items: Vec<JsVal> = match &a0 {
                        JsVal::Undefined => vec![JsVal::Str(String::from(s))],
                        sep => {
                            let sp = sep.to_js_string();
                            if sp.is_empty() {
                                chars.iter().map(|c| JsVal::Str(c.to_string())).collect()
                            } else {
                                s.split(sp.as_str()).map(|p| JsVal::Str(String::from(p))).collect()
                            }
                        }
                    };
                    new_arr(items.into_iter().take(limit).collect())
                }
            }
            "match" => {
                let (re, ro) = match self.regex_of(&a0)? {
                    Some(x) => x,
                    None => {
                        let src = if matches!(a0, JsVal::Undefined) { String::new() } else { regex_escape(&a0.to_js_string()) };
                        let r = self.make_regex(&src, "")?;
                        match self.regex_of(&r)? {
                            Some(x) => x,
                            None => return Ok(Some(JsVal::Null)),
                        }
                    }
                };
                let global = ro.borrow().get("global").map(|v| v.is_truthy()).unwrap_or(false);
                if global {
                    let all = Self::regex_all(&re, &chars);
                    ro.borrow_mut().insert(String::from("lastIndex"), JsVal::Num(0.0));
                    if all.is_empty() {
                        JsVal::Null
                    } else {
                        new_arr(all.iter().map(|c| { let (a, b) = c[0].unwrap_or((0, 0)); sub(a, b) }).collect())
                    }
                } else {
                    match re.exec(&chars, 0, false) {
                        Some(c) => self.match_obj(&c, &chars, &re),
                        None => JsVal::Null,
                    }
                }
            }
            "matchAll" => {
                let (re, _) = match self.regex_of(&a0)? {
                    Some(x) => x,
                    None => {
                        let r = self.make_regex(&regex_escape(&a0.to_js_string()), "g")?;
                        match self.regex_of(&r)? {
                            Some(x) => x,
                            None => return Ok(Some(new_arr(Vec::new()))),
                        }
                    }
                };
                let all = Self::regex_all(&re, &chars);
                new_arr(all.iter().map(|c| self.match_obj(c, &chars, &re)).collect())
            }
            "search" => {
                let re = match self.regex_of(&a0)? {
                    Some((r, _)) => r,
                    None => {
                        let r = self.make_regex(&regex_escape(&a0.to_js_string()), "")?;
                        match self.regex_of(&r)? {
                            Some((r, _)) => r,
                            None => return Ok(Some(JsVal::Num(-1.0))),
                        }
                    }
                };
                JsVal::Num(re.exec(&chars, 0, false).and_then(|c| c[0]).map(|c| c.0 as f64).unwrap_or(-1.0))
            }
            "replace" | "replaceAll" => {
                let rx = self.regex_of(&a0)?;
                let matches: Vec<Vec<Option<(usize, usize)>>> = match &rx {
                    Some((re, ro)) => {
                        let global = ro.borrow().get("global").map(|v| v.is_truthy()).unwrap_or(false);
                        if global {
                            Self::regex_all(re, &chars)
                        } else {
                            re.exec(&chars, 0, false).into_iter().collect()
                        }
                    }
                    None => {
                        let needle: Vec<char> = a0.to_js_string().chars().collect();
                        let mut out = Vec::new();
                        let mut p = 0;
                        while p <= len {
                            let hit = if needle.is_empty() { Some(p) } else { (p..len.saturating_sub(needle.len() - 1)).find(|&i| chars[i..].starts_with(&needle)) };
                            match hit {
                                Some(i) => {
                                    out.push(vec![Some((i, i + needle.len()))]);
                                    if method == "replace" {
                                        break;
                                    }
                                    p = i + needle.len().max(1);
                                }
                                None => break,
                            }
                        }
                        out
                    }
                };
                let names: Vec<(String, usize)> = rx.as_ref().map(|(r, _)| r.names.clone()).unwrap_or_default();
                let mut out = String::new();
                let mut last = 0;
                for c in matches {
                    let (a, b) = c[0].unwrap_or((0, 0));
                    if a < last {
                        continue;
                    }
                    out.extend(chars[last..a].iter());
                    let m = &chars[a..b];
                    if is_callable(&a1) {
                        let mut cargs = vec![JsVal::Str(m.iter().collect())];
                        for g in c.iter().skip(1) {
                            cargs.push(match g {
                                Some((x, y)) => JsVal::Str(chars[*x..*y].iter().collect()),
                                None => JsVal::Undefined,
                            });
                        }
                        cargs.push(JsVal::Num(a as f64));
                        cargs.push(JsVal::Str(String::from(s)));
                        let r = self.invoke_val(&a1, cargs, scopes, dom)?;
                        out.push_str(&r.to_js_string());
                    } else {
                        out.push_str(&expand_replacement(&a1.to_js_string(), m, &c, &chars, &names));
                    }
                    last = b;
                }
                out.extend(chars[last..].iter());
                JsVal::Str(out)
            }
            "padStart" | "padEnd" | "trim" | "trimStart" | "trimEnd" | "repeat" => return Ok(None),
            "anchor" | "link" | "big" | "bold" => JsVal::Str(String::from(s)),
            _ => return Ok(None),
        }))
    }

    fn array_method(&mut self, a: &Rc<RefCell<Vec<JsVal>>>, method: &str, args: &[JsVal], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<Option<JsVal>, JsErr> {
        let a0 = arg(args, 0);
        let a1 = arg(args, 1);
        let me = JsVal::Array(a.clone());
        let snap = || a.borrow().clone();
        let len = a.borrow().len();
        let cb3 = |this: &mut Self, f: &JsVal, x: JsVal, i: usize, scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>| -> Result<JsVal, JsErr> {
            this.invoke_this(f, a1.clone(), vec![x, JsVal::Num(i as f64), JsVal::Array(a.clone())], scopes, dom)
        };
        Ok(Some(match method {
            "splice" => {
                let start = norm_index(args.first(), len, 0);
                let del = match args.get(1) {
                    None => len - start,
                    Some(v) => (v.to_num().max(0.0) as usize).min(len - start),
                };
                let ins: Vec<JsVal> = args.get(2..).map(|s| s.to_vec()).unwrap_or_default();
                let removed: Vec<JsVal> = a.borrow_mut().splice(start..start + del, ins).collect();
                new_arr(removed)
            }
            "toSpliced" => {
                let copy = new_arr(snap());
                if let JsVal::Array(c) = &copy {
                    self.array_method(c, "splice", args, scopes, dom)?;
                }
                copy
            }
            "findIndex" | "findLastIndex" | "findLast" | "find" => {
                let items = snap();
                let order: Vec<usize> = if method.starts_with("findLast") { (0..items.len()).rev().collect() } else { (0..items.len()).collect() };
                for i in order {
                    if cb3(self, &a0, items[i].clone(), i, scopes, dom)?.is_truthy() {
                        return Ok(Some(if method.ends_with("Index") { JsVal::Num(i as f64) } else { items[i].clone() }));
                    }
                }
                if method.ends_with("Index") { JsVal::Num(-1.0) } else { JsVal::Undefined }
            }
            "indexOf" => {
                let from = norm_index(args.get(1), len, 0);
                JsVal::Num(a.borrow().iter().enumerate().skip(from).find(|(_, x)| x.strict_eq(&a0)).map(|(i, _)| i as f64).unwrap_or(-1.0))
            }
            "lastIndexOf" => JsVal::Num(a.borrow().iter().rposition(|x| x.strict_eq(&a0)).map(|i| i as f64).unwrap_or(-1.0)),
            "includes" => JsVal::Bool(a.borrow().iter().skip(norm_index(args.get(1), len, 0)).any(|x| same_value_zero(x, &a0))),
            "fill" => {
                let s = norm_index(args.get(1), len, 0);
                let e = norm_index(args.get(2), len, len);
                for i in s..e {
                    a.borrow_mut()[i] = a0.clone();
                }
                me
            }
            "copyWithin" => {
                let t = norm_index(args.first(), len, 0);
                let s = norm_index(args.get(1), len, 0);
                let e = norm_index(args.get(2), len, len);
                let part: Vec<JsVal> = snap().get(s..e.max(s)).map(|x| x.to_vec()).unwrap_or_default();
                for (k, v) in part.into_iter().enumerate() {
                    if t + k < len {
                        a.borrow_mut()[t + k] = v;
                    }
                }
                me
            }
            "flat" => {
                let d = if matches!(a0, JsVal::Undefined) { 1.0 } else { a0.to_num() };
                let mut out = Vec::new();
                flatten_into(&mut out, &snap(), d);
                new_arr(out)
            }
            "flatMap" => {
                let items = snap();
                let mut out = Vec::new();
                for (i, x) in items.into_iter().enumerate() {
                    match cb3(self, &a0, x, i, scopes, dom)? {
                        JsVal::Array(inner) => out.extend(inner.borrow().iter().cloned()),
                        v => out.push(v),
                    }
                }
                new_arr(out)
            }
            "map" | "filter" | "forEach" | "some" | "every" => {
                let items = snap();
                let mut out = Vec::new();
                for (i, x) in items.into_iter().enumerate() {
                    let r = cb3(self, &a0, x.clone(), i, scopes, dom)?;
                    match method {
                        "map" => out.push(r),
                        "filter" => {
                            if r.is_truthy() {
                                out.push(x)
                            }
                        }
                        "some" => {
                            if r.is_truthy() {
                                return Ok(Some(JsVal::Bool(true)));
                            }
                        }
                        "every" => {
                            if !r.is_truthy() {
                                return Ok(Some(JsVal::Bool(false)));
                            }
                        }
                        _ => {}
                    }
                }
                match method {
                    "map" | "filter" => new_arr(out),
                    "some" => JsVal::Bool(false),
                    "every" => JsVal::Bool(true),
                    _ => JsVal::Undefined,
                }
            }
            "reduce" | "reduceRight" => {
                let items = snap();
                let order: Vec<usize> = if method == "reduceRight" { (0..items.len()).rev().collect() } else { (0..items.len()).collect() };
                let mut it = order.into_iter();
                let mut acc = if args.len() > 1 {
                    a1.clone()
                } else {
                    match it.next() {
                        Some(i) => items[i].clone(),
                        None => return Err(type_error(String::from("reduce de un array vacío sin valor inicial"))),
                    }
                };
                for i in it {
                    acc = self.invoke_val(&a0, vec![acc, items[i].clone(), JsVal::Num(i as f64), me.clone()], scopes, dom)?;
                }
                acc
            }
            "sort" | "toSorted" => {
                let mut items = snap();
                if is_callable(&a0) {
                    let f = a0.clone();
                    let mut cmp = |x: &JsVal, y: &JsVal| -> Result<f64, JsErr> {
                        if matches!(x, JsVal::Undefined) {
                            return Ok(if matches!(y, JsVal::Undefined) { 0.0 } else { 1.0 });
                        }
                        if matches!(y, JsVal::Undefined) {
                            return Ok(-1.0);
                        }
                        let r = self.invoke_val(&f, vec![x.clone(), y.clone()], scopes, dom)?.to_num();
                        Ok(if r.is_nan() { 0.0 } else { r })
                    };
                    sort_vals(&mut items, &mut cmp)?;
                } else {
                    let mut cmp = |x: &JsVal, y: &JsVal| -> Result<f64, JsErr> { Ok(default_cmp(x, y)) };
                    sort_vals(&mut items, &mut cmp)?;
                }
                if method == "sort" {
                    *a.borrow_mut() = items;
                    me
                } else {
                    new_arr(items)
                }
            }
            "toReversed" => {
                let mut v = snap();
                v.reverse();
                new_arr(v)
            }
            "with" => {
                let mut v = snap();
                let i = a0.to_num() as isize;
                let p = if i < 0 { len as isize + i } else { i };
                if p < 0 || p as usize >= len {
                    return Err(JsErr::Throw(self.make_error("RangeError", "Invalid index")));
                }
                v[p as usize] = a1.clone();
                new_arr(v)
            }
            "keys" => new_arr((0..len).map(|i| JsVal::Num(i as f64)).collect()),
            "values" => new_arr(snap()),
            "entries" => new_arr(snap().into_iter().enumerate().map(|(i, x)| new_arr(vec![JsVal::Num(i as f64), x])).collect()),
            "join" => {
                let sep = if matches!(a0, JsVal::Undefined) { String::from(",") } else { a0.to_js_string() };
                JsVal::Str(snap().iter().map(|x| match x {
                    JsVal::Undefined | JsVal::Null => String::new(),
                    o => o.to_js_string(),
                }).collect::<Vec<_>>().join(&sep))
            }
            "toString" | "toLocaleString" => JsVal::Str(me.to_js_string()),
            "unshift" => {
                let mut v = a.borrow_mut();
                for (i, x) in args.iter().enumerate() {
                    v.insert(i, x.clone());
                }
                JsVal::Num(v.len() as f64)
            }
            _ => return Ok(None),
        }))
    }

    fn object_method(&mut self, map: &ObjMap, recv: &JsVal, method: &str, args: &[JsVal], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<Option<JsVal>, JsErr> {
        let a0 = arg(args, 0);
        let a1 = arg(args, 1);
        let kind = obj_kind(map);
        let get_arr = |k: &str| match map.borrow().get(k) {
            Some(JsVal::Array(a)) => a.clone(),
            _ => Rc::new(RefCell::new(Vec::new())),
        };
        Ok(Some(match (kind.as_str(), method) {
            ("Map" | "URLSearchParams", _) => {
                let ks = get_arr("__k");
                let vs = get_arr("__v");
                let (is_hdr, is_form) = {
                    let m = map.borrow();
                    (m.contains_key("__headers"), m.contains_key("__form"))
                };
                // Headers and FormData behave like URLSearchParams: string keys/values, get() → null.
                let multi = kind == "URLSearchParams" || is_hdr || is_form;
                let key = if is_hdr {
                    JsVal::Str(a0.to_js_string().to_ascii_lowercase())
                } else if multi {
                    JsVal::Str(a0.to_js_string())
                } else {
                    a0.clone()
                };
                let pos = ks.borrow().iter().position(|x| same_value_zero(x, &key));
                match method {
                    "get" => match pos {
                        Some(i) => vs.borrow()[i].clone(),
                        None => if multi { JsVal::Null } else { JsVal::Undefined },
                    },
                    "getAll" => new_arr(ks.borrow().iter().zip(vs.borrow().iter()).filter(|(k, _)| same_value_zero(k, &key)).map(|(_, v)| v.clone()).collect()),
                    "has" => JsVal::Bool(pos.is_some()),
                    "set" | "append" => {
                        let val = if multi { JsVal::Str(a1.to_js_string()) } else { a1.clone() };
                        match pos {
                            Some(i) if method == "set" => {
                                vs.borrow_mut()[i] = val;
                                if multi {
                                    // drop later duplicates
                                    let mut j = ks.borrow().len();
                                    while j > i + 1 {
                                        j -= 1;
                                        if same_value_zero(&ks.borrow()[j], &key) {
                                            ks.borrow_mut().remove(j);
                                            vs.borrow_mut().remove(j);
                                        }
                                    }
                                }
                            }
                            _ => {
                                ks.borrow_mut().push(key);
                                vs.borrow_mut().push(val);
                            }
                        }
                        if multi { JsVal::Undefined } else { recv.clone() }
                    }
                    "delete" => {
                        let mut hit = false;
                        let mut i = 0;
                        while i < ks.borrow().len() {
                            if same_value_zero(&ks.borrow()[i], &key) {
                                ks.borrow_mut().remove(i);
                                vs.borrow_mut().remove(i);
                                hit = true;
                                if !multi {
                                    break;
                                }
                            } else {
                                i += 1;
                            }
                        }
                        JsVal::Bool(hit)
                    }
                    "clear" => {
                        ks.borrow_mut().clear();
                        vs.borrow_mut().clear();
                        JsVal::Undefined
                    }
                    "forEach" => {
                        let pairs: Vec<(JsVal, JsVal)> = ks.borrow().iter().cloned().zip(vs.borrow().iter().cloned()).collect();
                        for (k, v) in pairs {
                            self.invoke_val(&a0, vec![v, k, recv.clone()], scopes, dom)?;
                        }
                        JsVal::Undefined
                    }
                    "keys" => new_arr(ks.borrow().clone()),
                    "values" => new_arr(vs.borrow().clone()),
                    "entries" => new_arr(ks.borrow().iter().cloned().zip(vs.borrow().iter().cloned()).map(|(k, v)| new_arr(vec![k, v])).collect()),
                    "sort" => {
                        let mut pairs: Vec<(JsVal, JsVal)> = ks.borrow().iter().cloned().zip(vs.borrow().iter().cloned()).collect();
                        pairs.sort_by(|x, y| x.0.to_js_string().cmp(&y.0.to_js_string()));
                        *ks.borrow_mut() = pairs.iter().map(|p| p.0.clone()).collect();
                        *vs.borrow_mut() = pairs.into_iter().map(|p| p.1).collect();
                        JsVal::Undefined
                    }
                    "toString" if multi => JsVal::Str(
                        ks.borrow()
                            .iter()
                            .zip(vs.borrow().iter())
                            .map(|(k, v)| format!("{}={}", encode_uri_component(&k.to_js_string()), encode_uri_component(&v.to_js_string())))
                            .collect::<Vec<_>>()
                            .join("&"),
                    ),
                    _ => return Ok(None),
                }
            }
            ("Set", _) => {
                let vs = get_arr("__v");
                let pos = vs.borrow().iter().position(|x| same_value_zero(x, &a0));
                match method {
                    "add" => {
                        if pos.is_none() {
                            vs.borrow_mut().push(a0.clone());
                        }
                        recv.clone()
                    }
                    "has" => JsVal::Bool(pos.is_some()),
                    "delete" => {
                        if let Some(i) = pos {
                            vs.borrow_mut().remove(i);
                        }
                        JsVal::Bool(pos.is_some())
                    }
                    "clear" => {
                        vs.borrow_mut().clear();
                        JsVal::Undefined
                    }
                    "forEach" => {
                        for v in vs.borrow().clone() {
                            self.invoke_val(&a0, vec![v.clone(), v, recv.clone()], scopes, dom)?;
                        }
                        JsVal::Undefined
                    }
                    "values" | "keys" => new_arr(vs.borrow().clone()),
                    "entries" => new_arr(vs.borrow().iter().map(|v| new_arr(vec![v.clone(), v.clone()])).collect()),
                    "union" | "intersection" | "difference" | "isSubsetOf" => {
                        let other = self.iter_values(&a0);
                        let mine = vs.borrow().clone();
                        let inb = |x: &JsVal| other.iter().any(|y| same_value_zero(x, y));
                        let out: Vec<JsVal> = match method {
                            "union" => {
                                let mut o = mine.clone();
                                for y in &other {
                                    if !o.iter().any(|x| same_value_zero(x, y)) {
                                        o.push(y.clone());
                                    }
                                }
                                o
                            }
                            "intersection" => mine.iter().filter(|x| inb(x)).cloned().collect(),
                            "difference" => mine.iter().filter(|x| !inb(x)).cloned().collect(),
                            _ => return Ok(Some(JsVal::Bool(mine.iter().all(|x| inb(x))))),
                        };
                        self.construct_builtin("Set", vec![new_arr(out)], scopes, dom)?
                    }
                    _ => return Ok(None),
                }
            }
            ("Date", _) => {
                let t = map.borrow().get("__t").map(|v| v.to_num()).unwrap_or(f64::NAN);
                let f = date_fields(t);
                let set = |this: &Self, nt: f64| {
                    let _ = this;
                    map.borrow_mut().insert(String::from("__t"), JsVal::Num(nt));
                    JsVal::Num(nt)
                };
                let g = |i: usize, d: i64| args.get(i).map(|v| v.to_num()).unwrap_or(d as f64);
                let m = method.replace("UTC", "");
                match m.as_str() {
                    "getTime" | "valueOf" => JsVal::Num(t),
                    "getFullYear" => JsVal::Num(f[0] as f64),
                    "getYear" => JsVal::Num(f[0] as f64 - 1900.0),
                    "getMonth" => JsVal::Num(f[1] as f64),
                    "getDate" => JsVal::Num(f[2] as f64),
                    "getHours" => JsVal::Num(f[3] as f64),
                    "getMinutes" => JsVal::Num(f[4] as f64),
                    "getSeconds" => JsVal::Num(f[5] as f64),
                    "getMilliseconds" => JsVal::Num(f[6] as f64),
                    "getDay" => JsVal::Num(f[7] as f64),
                    "getTimezoneOffset" => JsVal::Num(0.0),
                    "setTime" => set(self, a0.to_num()),
                    "setFullYear" => set(self, make_time(g(0, f[0]), g(1, f[1]), g(2, f[2]), f[3] as f64, f[4] as f64, f[5] as f64, f[6] as f64)),
                    "setMonth" => set(self, make_time(f[0] as f64, g(0, f[1]), g(1, f[2]), f[3] as f64, f[4] as f64, f[5] as f64, f[6] as f64)),
                    "setDate" => set(self, make_time(f[0] as f64, f[1] as f64, g(0, f[2]), f[3] as f64, f[4] as f64, f[5] as f64, f[6] as f64)),
                    "setHours" => set(self, make_time(f[0] as f64, f[1] as f64, f[2] as f64, g(0, f[3]), g(1, f[4]), g(2, f[5]), g(3, f[6]))),
                    "setMinutes" => set(self, make_time(f[0] as f64, f[1] as f64, f[2] as f64, f[3] as f64, g(0, f[4]), g(1, f[5]), g(2, f[6]))),
                    "setSeconds" => set(self, make_time(f[0] as f64, f[1] as f64, f[2] as f64, f[3] as f64, f[4] as f64, g(0, f[5]), g(1, f[6]))),
                    "setMilliseconds" => set(self, make_time(f[0] as f64, f[1] as f64, f[2] as f64, f[3] as f64, f[4] as f64, f[5] as f64, g(0, f[6]))),
                    "toISOString" | "toJSON" => JsVal::Str(date_iso(t)),
                    "toString" | "toUTCString" | "toGMTString" => JsVal::Str(date_to_string(t)),
                    "toDateString" => JsVal::Str(date_to_string(t).split(' ').take(4).collect::<Vec<_>>().join(" ")),
                    "toTimeString" => JsVal::Str(date_to_string(t).split(' ').skip(4).collect::<Vec<_>>().join(" ")),
                    "toLocaleDateString" => JsVal::Str(date_locale_opts(t, &a1, true, false)),
                    "toLocaleTimeString" => JsVal::Str(date_locale_opts(t, &a1, false, true)),
                    "toLocaleString" => JsVal::Str(date_locale_opts(t, &a1, true, true)),
                    _ => return Ok(None),
                }
            }
            ("RegExp", "test") | ("RegExp", "exec") => {
                let Some((re, ro)) = self.regex_of(recv)? else { return Ok(None) };
                let r = self.regex_exec(&re, &ro, &a0.to_js_string());
                if method == "test" { JsVal::Bool(!matches!(r, JsVal::Null)) } else { r }
            }
            ("Promise", "then") => self.promise_then(map, a0, a1, scopes, dom)?,
            ("Promise", "catch") => self.promise_then(map, JsVal::Undefined, a0, scopes, dom)?,
            ("Promise", "finally") => {
                let ok = native("promise:finally_ok", a0.clone());
                let err = native("promise:finally_err", a0);
                self.promise_then(map, ok, err, scopes, dom)?
            }
            ("Response", _) => {
                let body = map.borrow().get("__body").map(|v| v.to_js_string()).unwrap_or_default();
                match method {
                    "json" => match json_parse(&body) {
                        Ok(v) => self.promise_resolved(v),
                        Err(e) => {
                            let err = self.make_error("SyntaxError", &e);
                            self.promise_rejected(err)
                        }
                    },
                    "text" | "blob" | "arrayBuffer" | "formData" => self.promise_resolved(JsVal::Str(body)),
                    "clone" => recv.clone(),
                    _ => return Ok(None),
                }
            }
            ("Observer", _) => {
                let ty = map.borrow().get("__type").map(|v| v.to_js_string()).unwrap_or_default();
                let cb = map.borrow().get("__cb").cloned().unwrap_or(JsVal::Undefined);
                match method {
                    "observe" if ty == "IntersectionObserver" || ty == "ResizeObserver" => {
                        let rect = match &a0 {
                            JsVal::DomElem(id) => dom.borrow().and_then(|d| d.rect_of(id)).unwrap_or((0.0, 0.0, 0.0, 0.0)),
                            _ => (0.0, 0.0, 0.0, 0.0),
                        };
                        let mut e = BTreeMap::new();
                        e.insert(String::from("target"), a0.clone());
                        let r = rect_obj(rect.0, rect.1, rect.2, rect.3);
                        if ty == "IntersectionObserver" {
                            e.insert(String::from("isIntersecting"), JsVal::Bool(true));
                            e.insert(String::from("intersectionRatio"), JsVal::Num(1.0));
                            e.insert(String::from("boundingClientRect"), r.clone());
                            e.insert(String::from("intersectionRect"), r);
                            e.insert(String::from("time"), JsVal::Num(timer::uptime_ms() as f64));
                        } else {
                            e.insert(String::from("contentRect"), r);
                        }
                        // delivered asynchronously like browsers do
                        self.add_timer(native("bound", new_arr(vec![cb, JsVal::Undefined, new_arr(vec![new_obj(e)]), recv.clone()])), 0.0, false, Vec::new());
                        JsVal::Undefined
                    }
                    "takeRecords" => new_arr(Vec::new()),
                    _ => JsVal::Undefined,
                }
            }
            ("Event", _) => {
                match method {
                    "preventDefault" => {
                        map.borrow_mut().insert(String::from("defaultPrevented"), JsVal::Bool(true));
                        self.prevented = true;
                    }
                    "stopPropagation" => {
                        map.borrow_mut().insert(String::from("__stop"), JsVal::Bool(true));
                    }
                    "stopImmediatePropagation" => {
                        let mut m = map.borrow_mut();
                        m.insert(String::from("__stop"), JsVal::Bool(true));
                        m.insert(String::from("__stop_now"), JsVal::Bool(true));
                    }
                    "composedPath" => return Ok(Some(new_arr(Vec::new()))),
                    "initEvent" => {
                        map.borrow_mut().insert(String::from("type"), a0);
                    }
                    _ => return Ok(None),
                }
                JsVal::Undefined
            }
            ("AbortController", "abort") => {
                if let Some(JsVal::Object(sig)) = map.borrow().get("signal") {
                    sig.borrow_mut().insert(String::from("aborted"), JsVal::Bool(true));
                }
                JsVal::Undefined
            }
            ("TextEncoder", "encode") => new_arr(a0.to_js_string().bytes().map(|b| JsVal::Num(b as f64)).collect()),
            ("TextDecoder", "decode") => {
                let bytes: Vec<u8> = self.iter_values(&a0).iter().map(|v| v.to_num() as u8).collect();
                JsVal::Str(String::from_utf8_lossy(&bytes).into_owned())
            }
            ("XMLHttpRequest", _) => {
                match method {
                    "open" => {
                        let mut m = map.borrow_mut();
                        m.insert(String::from("__method"), JsVal::Str(a0.to_js_string()));
                        m.insert(String::from("__url"), JsVal::Str(a1.to_js_string()));
                        m.insert(String::from("readyState"), JsVal::Num(1.0));
                    }
                    "send" => {
                        let (url, meth) = {
                            let m = map.borrow();
                            (m.get("__url").map(|v| v.to_js_string()).unwrap_or_default(), m.get("__method").map(|v| v.to_js_string()).unwrap_or_default())
                        };
                        let base = dom.borrow().map(|d| d.url()).unwrap_or_default();
                        let full = crate::web::resolve_url(&base, &url);
                        let mut headers: Vec<(String, String)> = Vec::new();
                        if let Some(JsVal::Array(hs)) = map.borrow().get("__reqh") {
                            for p in hs.borrow().iter() {
                                if let JsVal::Array(p) = p {
                                    let p = p.borrow();
                                    set_header(&mut headers, &arg(&p, 0).to_js_string(), arg(&p, 1).to_js_string());
                                }
                            }
                        }
                        let body = if matches!(a0, JsVal::Undefined | JsVal::Null) || meth.eq_ignore_ascii_case("GET") || meth.eq_ignore_ascii_case("HEAD") {
                            None
                        } else {
                            let (text, ctype) = self.body_to_string(&a0);
                            if let Some(ct) = ctype {
                                if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                                    headers.push((String::from("Content-Type"), ct));
                                }
                            }
                            Some(text)
                        };
                        let meth_up = if meth.is_empty() { String::from("GET") } else { meth.to_ascii_uppercase() };
                        let res = dom.borrow().and_then(|d| d.fetch_ex(&full, &meth_up, &headers, body));
                        let ok = res.is_some();
                        {
                            let mut m = map.borrow_mut();
                            let r = res.unwrap_or_default();
                            let txt = r.body;
                            m.insert(String::from("readyState"), JsVal::Num(4.0));
                            m.insert(String::from("status"), JsVal::Num(r.status as f64));
                            m.insert(String::from("statusText"), JsVal::Str(String::from(reason_phrase(r.status))));
                            m.insert(String::from("responseText"), JsVal::Str(txt.clone()));
                            let rt = m.get("responseType").map(|v| v.to_js_string()).unwrap_or_default();
                            let resp = if rt == "json" { json_parse(&txt).unwrap_or(JsVal::Null) } else { JsVal::Str(txt) };
                            m.insert(String::from("response"), resp);
                            m.insert(String::from("responseURL"), JsVal::Str(if r.url.is_empty() { full } else { r.url }));
                            m.insert(String::from("__resh"), headers_map(&r.headers));
                        }
                        let names: &[&str] = if ok { &["onreadystatechange", "onload", "onloadend"] } else { &["onreadystatechange", "onerror", "onloadend"] };
                        for n in names {
                            let h = map.borrow().get(*n).cloned();
                            if let Some(h) = h.filter(is_callable) {
                                let evt = self.make_event(n.trim_start_matches("on"), recv.clone());
                                self.invoke_this(&h, recv.clone(), vec![evt], scopes, dom)?;
                            }
                        }
                    }
                    "addEventListener" => {
                        let k = format!("on{}", a0.to_js_string());
                        if !map.borrow().contains_key(&k) {
                            map.borrow_mut().insert(k, a1);
                        }
                    }
                    "setRequestHeader" => {
                        let pair = new_arr(vec![JsVal::Str(a0.to_js_string()), JsVal::Str(a1.to_js_string())]);
                        let existing = map.borrow().get("__reqh").cloned();
                        match existing {
                            Some(JsVal::Array(a)) => a.borrow_mut().push(pair),
                            _ => {
                                map.borrow_mut().insert(String::from("__reqh"), new_arr(vec![pair]));
                            }
                        }
                    }
                    "overrideMimeType" | "abort" => {}
                    "getResponseHeader" | "getAllResponseHeaders" => {
                        let (ks, vs) = match map.borrow().get("__resh") {
                            Some(JsVal::Object(h)) => {
                                let h = h.borrow();
                                let g = |k: &str| match h.get(k) {
                                    Some(JsVal::Array(a)) => a.borrow().clone(),
                                    _ => Vec::new(),
                                };
                                (g("__k"), g("__v"))
                            }
                            _ => (Vec::new(), Vec::new()),
                        };
                        if method == "getAllResponseHeaders" {
                            let mut s = String::new();
                            for (k, v) in ks.iter().zip(vs.iter()) {
                                s.push_str(&format!("{}: {}\r\n", k.to_js_string(), v.to_js_string()));
                            }
                            return Ok(Some(JsVal::Str(s)));
                        }
                        let want = a0.to_js_string().to_ascii_lowercase();
                        let found = ks.iter().position(|k| k.to_js_string() == want).map(|i| vs[i].clone());
                        return Ok(Some(found.unwrap_or(JsVal::Null)));
                    }
                    _ => {}
                }
                JsVal::Undefined
            }
            ("URL", "toString" | "toJSON") => map.borrow().get("href").cloned().unwrap_or(JsVal::Undefined),
            ("MatchArray", m) => {
                let arr = new_arr(self.iter_values(recv));
                return self.call_method(arr, m, args.to_vec(), scopes, dom).map(Some);
            }
            ("Animation", _) => JsVal::Undefined,
            (k, _) if k.starts_with("Intl.") => {
                let opts = map.borrow().get("__opts").cloned().unwrap_or(JsVal::Undefined);
                match method {
                    "format" => match k {
                        "Intl.DateTimeFormat" => {
                            let t = if matches!(a0, JsVal::Undefined) { self.now_ms() } else { a0.to_num() };
                            JsVal::Str(date_locale_opts(t, &opts, true, false))
                        }
                        "Intl.RelativeTimeFormat" => {
                            let n = a0.to_num();
                            let unit = a1.to_js_string().trim_end_matches('s').to_string();
                            let es = match unit.as_str() {
                                "second" => ("segundo", "segundos"),
                                "minute" => ("minuto", "minutos"),
                                "hour" => ("hora", "horas"),
                                "day" => ("día", "días"),
                                "week" => ("semana", "semanas"),
                                "month" => ("mes", "meses"),
                                "year" => ("año", "años"),
                                _ => ("", ""),
                            };
                            let a = js_abs(n);
                            let w = if a == 1.0 { es.0 } else { es.1 };
                            JsVal::Str(if n < 0.0 { format!("hace {} {}", format_num(a), w) } else { format!("dentro de {} {}", format_num(a), w) })
                        }
                        _ => {
                            let (mut mn, mut mx, mut style, mut cur) = (0usize, 3usize, String::new(), String::from("EUR"));
                            if let JsVal::Object(o) = &opts {
                                let o = o.borrow();
                                if let Some(v) = o.get("minimumFractionDigits") {
                                    mn = v.to_num() as usize;
                                    mx = mx.max(mn);
                                }
                                if let Some(v) = o.get("maximumFractionDigits") {
                                    mx = v.to_num() as usize;
                                }
                                if let Some(v) = o.get("style") {
                                    style = v.to_js_string();
                                }
                                if let Some(v) = o.get("currency") {
                                    cur = v.to_js_string();
                                }
                            }
                            format_intl_number(a0.to_num(), mn, mx, &style, &cur)
                        }
                    },
                    "select" => JsVal::Str(String::from(if a0.to_num() == 1.0 { "one" } else { "other" })),
                    "compare" => return self.string_method(&a0.to_js_string(), "localeCompare", &[a1], scopes, dom),
                    "resolvedOptions" => {
                        let mut m = BTreeMap::new();
                        m.insert(String::from("locale"), JsVal::Str(String::from("es-ES")));
                        m.insert(String::from("timeZone"), JsVal::Str(String::from("Europe/Madrid")));
                        new_obj(m)
                    }
                    "formatToParts" => new_arr(Vec::new()),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        }))
    }

    fn elem_method(&mut self, id: &str, method: &str, args: &[JsVal], scopes: &mut Vec<ScopeFrame>, dom: &mut DomSlot<'_>) -> Result<Option<JsVal>, JsErr> {
        let a0 = arg(args, 0);
        let a1 = arg(args, 1);
        let me = JsVal::DomElem(String::from(id));
        // nodes to insert (strings become text nodes)
        let mut to_nodes = |this: &mut Self, list: &[JsVal], dom: &mut DomSlot<'_>| -> Vec<String> {
            let _ = this;
            let mut out = Vec::new();
            for v in list {
                match v {
                    JsVal::DomElem(c) => out.push(c.clone()),
                    JsVal::Null | JsVal::Undefined => {}
                    other => {
                        if let Some(t) = dom.borrow().and_then(|d| d.create_text(&other.to_js_string())) {
                            out.push(t);
                        }
                    }
                }
            }
            out
        };
        Ok(Some(match method {
            "addEventListener" | "removeEventListener" => {
                self.add_listener(id, method == "addEventListener", &a0.to_js_string(), a1);
                JsVal::Undefined
            }
            "dispatchEvent" => {
                let ty = match &a0 {
                    JsVal::Object(o) => {
                        o.borrow_mut().insert(String::from("target"), me.clone());
                        o.borrow().get("type").map(|v| v.to_js_string()).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let bubbles = matches!(&a0, JsVal::Object(o) if o.borrow().get("bubbles").map(|b| b.is_truthy()).unwrap_or(false));
                let saved = self.prevented;
                self.prevented = false;
                let mut cur = Some(String::from(id));
                let mut n = 0;
                while let Some(c) = cur {
                    self.run_listeners(&c, &ty, a0.clone(), scopes, dom)?;
                    let stop = matches!(&a0, JsVal::Object(o) if o.borrow().contains_key("__stop"));
                    if !bubbles || stop || n > 64 {
                        break;
                    }
                    cur = dom.borrow().and_then(|d| d.parent_of(&c));
                    n += 1;
                }
                let prevented = core::mem::replace(&mut self.prevented, saved);
                JsVal::Bool(!prevented)
            }
            "click" => {
                let mut chain = vec![String::from(id)];
                let mut cur = dom.borrow().and_then(|d| d.parent_of(id));
                while let Some(c) = cur {
                    if chain.len() > 64 {
                        break;
                    }
                    cur = dom.borrow().and_then(|d| d.parent_of(&c));
                    chain.push(c);
                }
                let evt = self.make_event("click", me.clone());
                for c in &chain {
                    self.run_listeners(c, "click", evt.clone(), scopes, dom)?;
                    if matches!(&evt, JsVal::Object(o) if o.borrow().contains_key("__stop")) {
                        break;
                    }
                }
                // checkbox default action
                if dom.borrow().and_then(|d| d.get_element_tag(id)).as_deref() == Some("INPUT") {
                    let ty = dom.borrow().and_then(|d| d.get_attr(id, "type")).unwrap_or_default();
                    if ty == "checkbox" || ty == "radio" {
                        let on = dom.borrow().map(|d| d.checked(id)).unwrap_or(false);
                        if let Some(d) = dom.borrow() {
                            d.set_checked(id, ty == "radio" || !on);
                        }
                    }
                }
                JsVal::Undefined
            }
            "getAttribute" => dom.borrow().and_then(|d| d.get_attr(id, &a0.to_js_string().to_ascii_lowercase())).map(JsVal::Str).unwrap_or(JsVal::Null),
            "setAttribute" => {
                let n = a0.to_js_string().to_ascii_lowercase();
                let v = a1.to_js_string();
                if let Some(d) = dom.borrow() {
                    if n == "value" {
                        d.set_input_value(id, v.clone());
                    }
                    if n == "class" {
                        for c in v.split_whitespace() {
                            d.add_class(id, c);
                        }
                    }
                    d.set_attr(id, &n, v);
                }
                JsVal::Undefined
            }
            "removeAttribute" => {
                if let Some(d) = dom.borrow() {
                    d.remove_attr(id, &a0.to_js_string().to_ascii_lowercase());
                }
                JsVal::Undefined
            }
            "hasAttribute" => JsVal::Bool(dom.borrow().and_then(|d| d.get_attr(id, &a0.to_js_string().to_ascii_lowercase())).is_some()),
            "hasAttributes" => JsVal::Bool(!dom.borrow().map(|d| d.attr_names(id)).unwrap_or_default().is_empty()),
            "toggleAttribute" => {
                let n = a0.to_js_string().to_ascii_lowercase();
                let has = dom.borrow().and_then(|d| d.get_attr(id, &n)).is_some();
                let want = if args.len() > 1 { a1.is_truthy() } else { !has };
                if let Some(d) = dom.borrow() {
                    if want && !has {
                        d.set_attr(id, &n, String::new());
                    } else if !want && has {
                        d.remove_attr(id, &n);
                    }
                }
                JsVal::Bool(want)
            }
            "getAttributeNames" => new_arr(dom.borrow().map(|d| d.attr_names(id)).unwrap_or_default().into_iter().map(JsVal::Str).collect()),
            "appendChild" => {
                if let JsVal::DomElem(c) = &a0 {
                    if dom.borrow().map(|d| d.insert_node(id, c, None)).unwrap_or(false) {
                        return Ok(Some(a0));
                    }
                }
                return Ok(None);
            }
            "append" | "prepend" | "replaceChildren" => {
                let nodes = to_nodes(self, args, dom);
                if let Some(d) = dom.borrow() {
                    if method == "replaceChildren" {
                        d.set_inner_html(id, String::new());
                    }
                    let first = if method == "prepend" { d.children_of(id, true).into_iter().next() } else { None };
                    for c in nodes {
                        d.insert_node(id, &c, first.as_deref());
                    }
                }
                JsVal::Undefined
            }
            "insertBefore" => {
                if let JsVal::DomElem(c) = &a0 {
                    let before = match &a1 {
                        JsVal::DomElem(b) => Some(b.clone()),
                        _ => None,
                    };
                    if let Some(d) = dom.borrow() {
                        d.insert_node(id, c, before.as_deref());
                    }
                }
                a0
            }
            "removeChild" => {
                if let (JsVal::DomElem(c), Some(d)) = (&a0, dom.borrow()) {
                    d.detach_node(c);
                }
                a0
            }
            "replaceChild" => {
                if let (JsVal::DomElem(new), JsVal::DomElem(old)) = (&a0, &a1) {
                    if let Some(d) = dom.borrow() {
                        d.insert_node(id, new, Some(old));
                        d.detach_node(old);
                    }
                }
                a1
            }
            "remove" => {
                if let Some(d) = dom.borrow() {
                    d.detach_node(id);
                }
                JsVal::Undefined
            }
            "before" | "after" | "replaceWith" => {
                let nodes = to_nodes(self, args, dom);
                if let Some(d) = dom.borrow() {
                    if let Some(p) = d.parent_of(id) {
                        let anchor = if method == "after" { d.sibling_of(id, true, false) } else { Some(String::from(id)) };
                        for c in &nodes {
                            d.insert_node(&p, c, anchor.as_deref());
                        }
                        if method == "replaceWith" && !nodes.iter().any(|c| c == id) {
                            d.detach_node(id);
                        }
                    }
                }
                JsVal::Undefined
            }
            "insertAdjacentHTML" => {
                if let Some(d) = dom.borrow() {
                    d.insert_adjacent_html(id, &a0.to_js_string().to_ascii_lowercase(), a1.to_js_string());
                }
                JsVal::Undefined
            }
            "insertAdjacentElement" | "insertAdjacentText" => {
                let node = if method == "insertAdjacentText" {
                    dom.borrow().and_then(|d| d.create_text(&a1.to_js_string()))
                } else if let JsVal::DomElem(c) = &a1 {
                    Some(c.clone())
                } else {
                    None
                };
                if let (Some(c), Some(d)) = (node, dom.borrow()) {
                    match a0.to_js_string().to_ascii_lowercase().as_str() {
                        "beforebegin" => {
                            if let Some(p) = d.parent_of(id) {
                                d.insert_node(&p, &c, Some(id));
                            }
                        }
                        "afterend" => {
                            if let Some(p) = d.parent_of(id) {
                                let nx = d.sibling_of(id, true, false);
                                d.insert_node(&p, &c, nx.as_deref());
                            }
                        }
                        "afterbegin" => {
                            let first = d.children_of(id, true).into_iter().next();
                            d.insert_node(id, &c, first.as_deref());
                        }
                        _ => {
                            d.insert_node(id, &c, None);
                        }
                    }
                }
                a1
            }
            "cloneNode" => dom.borrow().and_then(|d| d.clone_node(id, a0.is_truthy())).map(JsVal::DomElem).unwrap_or(JsVal::Null),
            "querySelector" => dom.borrow().and_then(|d| d.query_in(id, &a0.to_js_string(), true).into_iter().next()).map(JsVal::DomElem).unwrap_or(JsVal::Null),
            "querySelectorAll" | "getElementsByTagName" => new_arr(dom.borrow().map(|d| d.query_in(id, &a0.to_js_string(), false)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect()),
            "getElementsByClassName" => {
                let sel: String = a0.to_js_string().split_whitespace().map(|c| format!(".{}", c)).collect();
                new_arr(dom.borrow().map(|d| d.query_in(id, &sel, false)).unwrap_or_default().into_iter().map(JsVal::DomElem).collect())
            }
            "matches" | "webkitMatchesSelector" => JsVal::Bool(dom.borrow().map(|d| d.matches_sel(id, &a0.to_js_string())).unwrap_or(false)),
            "closest" => {
                let sel = a0.to_js_string();
                let mut cur = Some(String::from(id));
                let mut found = JsVal::Null;
                let mut n = 0;
                while let Some(c) = cur {
                    if dom.borrow().map(|d| d.matches_sel(&c, &sel)).unwrap_or(false) {
                        found = JsVal::DomElem(c);
                        break;
                    }
                    cur = dom.borrow().and_then(|d| d.parent_of(&c));
                    n += 1;
                    if n > 128 {
                        break;
                    }
                }
                found
            }
            "contains" => {
                let JsVal::DomElem(other) = &a0 else { return Ok(Some(JsVal::Bool(false))) };
                let mut cur = Some(other.clone());
                let mut hit = false;
                let mut n = 0;
                while let Some(c) = cur {
                    if c == id || dom.borrow().map(|d| d.same_node(&c, id)).unwrap_or(false) {
                        hit = true;
                        break;
                    }
                    cur = dom.borrow().and_then(|d| d.parent_of(&c));
                    n += 1;
                    if n > 128 {
                        break;
                    }
                }
                JsVal::Bool(hit)
            }
            "hasChildNodes" => JsVal::Bool(!dom.borrow().map(|d| d.children_of(id, true)).unwrap_or_default().is_empty()),
            "getBoundingClientRect" | "getClientRects" => {
                let r = dom.borrow().and_then(|d| d.rect_of(id)).unwrap_or((0.0, 0.0, 0.0, 0.0));
                let sy = dom.borrow().map(|d| d.scroll_pos()).unwrap_or(0.0);
                let o = rect_obj(r.0, r.1 - sy, r.2, r.3);
                if method == "getClientRects" { new_arr(vec![o]) } else { o }
            }
            "scrollIntoView" => {
                if let Some(r) = dom.borrow().and_then(|d| d.rect_of(id)) {
                    if let Some(d) = dom.borrow() {
                        d.scroll_to((r.1 - 8.0).max(0.0));
                    }
                }
                JsVal::Undefined
            }
            "focus" => {
                if let Some(d) = dom.borrow() {
                    d.focus(Some(id));
                }
                JsVal::Undefined
            }
            "blur" => {
                if let Some(d) = dom.borrow() {
                    d.focus(None);
                }
                JsVal::Undefined
            }
            "scrollTo" | "scroll" | "scrollBy" | "select" | "setSelectionRange" | "setPointerCapture" | "releasePointerCapture" | "normalize"
            | "setCustomValidity" | "submit" | "reset" | "requestPointerLock" => {
                if method == "submit" {
                    if let Some(d) = dom.borrow() {
                        d.submit_form(id);
                    }
                }
                JsVal::Undefined
            }
            "play" | "pause" | "load" => {
                if let Some(d) = dom.borrow() {
                    d.video_control(id, method);
                }
                if method == "play" { self.promise_resolved(JsVal::Undefined) } else { JsVal::Undefined }
            }
            "showModal" | "show" => {
                if let Some(d) = dom.borrow() {
                    d.set_attr(id, "open", String::new());
                }
                JsVal::Undefined
            }
            "close" => {
                if let Some(d) = dom.borrow() {
                    d.remove_attr(id, "open");
                }
                JsVal::Undefined
            }
            "checkValidity" | "reportValidity" => JsVal::Bool(true),
            "requestFullscreen" => self.promise_resolved(JsVal::Undefined),
            "attachShadow" => me,
            "getAnimations" => new_arr(Vec::new()),
            "animate" => {
                // jump to the final keyframe immediately
                let frames = self.iter_values(&a0);
                let last = match (frames.last(), &a0) {
                    (Some(l), _) => Some(l.clone()),
                    (None, JsVal::Object(o)) => {
                        let mut m = BTreeMap::new();
                        for k in visible_keys(&o.borrow()) {
                            let v = o.borrow().get(&k).cloned().unwrap_or(JsVal::Undefined);
                            let v = match v {
                                JsVal::Array(a) => a.borrow().last().cloned().unwrap_or(JsVal::Undefined),
                                x => x,
                            };
                            m.insert(k, v);
                        }
                        Some(new_obj(m))
                    }
                    _ => None,
                };
                let fill_fwd = matches!(&a1, JsVal::Object(o) if o.borrow().get("fill").map(|f| f.to_js_string() == "forwards" || f.to_js_string() == "both").unwrap_or(false));
                if let (Some(JsVal::Object(kf)), true) = (last, fill_fwd) {
                    let kf = kf.borrow();
                    if let Some(d) = dom.borrow() {
                        for k in visible_keys(&kf) {
                            if k != "offset" && k != "easing" && k != "composite" {
                                d.set_style_prop(id, &camel_to_kebab(&k), kf.get(&k).map(|v| v.to_js_string()).unwrap_or_default());
                            }
                        }
                    }
                }
                let mut m = BTreeMap::new();
                m.insert(String::from("__kind"), JsVal::Str(String::from("Animation")));
                m.insert(String::from("playState"), JsVal::Str(String::from("finished")));
                m.insert(String::from("finished"), self.promise_resolved(JsVal::Undefined));
                m.insert(String::from("ready"), self.promise_resolved(JsVal::Undefined));
                new_obj(m)
            }
            "getContext" => JsVal::Null,
            _ => return Ok(None),
        }))
    }
}

/// Spanish `toLocale*String` honouring the common Intl options.
fn date_locale_opts(t: f64, opts: &JsVal, date_def: bool, time_def: bool) -> String {
    let JsVal::Object(o) = opts else { return date_locale(t, date_def, time_def) };
    let o = o.borrow();
    let get = |k: &str| o.get(k).map(|v| v.to_js_string());
    let (wd, mo, dy, yr) = (get("weekday"), get("month"), get("day"), get("year"));
    let (hr, mi, se) = (get("hour"), get("minute"), get("second"));
    let ds = get("dateStyle");
    let ts = get("timeStyle");
    if wd.is_none() && mo.is_none() && dy.is_none() && yr.is_none() && hr.is_none() && mi.is_none() && ds.is_none() && ts.is_none() {
        return date_locale(t, date_def, time_def);
    }
    let f = date_fields(t);
    let mut date = String::new();
    let full = matches!(ds.as_deref(), Some("full" | "long"));
    let (wd, mo, dy, yr) = if full {
        (if ds.as_deref() == Some("full") { Some(String::from("long")) } else { None }, Some(String::from("long")), Some(String::from("numeric")), Some(String::from("numeric")))
    } else if ds.is_some() {
        (None, Some(String::from("numeric")), Some(String::from("numeric")), Some(String::from("numeric")))
    } else {
        (wd, mo, dy, yr)
    };
    let wname = crate::javakit_rt::WD_ES[(f[7].rem_euclid(7)) as usize];
    let mname = crate::javakit_rt::MON_ES[(f[1].rem_euclid(12)) as usize];
    let textual_month = matches!(mo.as_deref(), Some("long" | "short"));
    if let Some(w) = &wd {
        date.push_str(if w == "short" { &wname[..wname.char_indices().nth(3).map(|x| x.0).unwrap_or(wname.len())] } else { wname });
    }
    if textual_month {
        let m = if mo.as_deref() == Some("short") { String::from(&mname[..mname.char_indices().nth(3).map(|x| x.0).unwrap_or(mname.len())]) } else { String::from(mname) };
        let mut part = String::new();
        if dy.is_some() {
            part.push_str(&format!("{} de ", f[2]));
        }
        part.push_str(&m);
        if yr.is_some() {
            part.push_str(&format!(" de {}", f[0]));
        }
        if !date.is_empty() {
            date.push_str(", ");
        }
        date.push_str(&part);
    } else if dy.is_some() || mo.is_some() || yr.is_some() {
        let two = |v: &Option<String>, n: i64| if v.as_deref() == Some("2-digit") { format!("{:02}", n) } else { format!("{}", n) };
        let mut bits = Vec::new();
        if dy.is_some() {
            bits.push(two(&dy, f[2]));
        }
        if mo.is_some() {
            bits.push(two(&mo, f[1] + 1));
        }
        if yr.is_some() {
            bits.push(if yr.as_deref() == Some("2-digit") { format!("{:02}", f[0] % 100) } else { format!("{}", f[0]) });
        }
        if !date.is_empty() {
            date.push_str(", ");
        }
        date.push_str(&bits.join("/"));
    }
    let mut time = String::new();
    if hr.is_some() || mi.is_some() || ts.is_some() {
        time = format!("{:02}:{:02}", f[3], f[4]);
        if se.is_some() || matches!(ts.as_deref(), Some("medium" | "long" | "full")) {
            time.push_str(&format!(":{:02}", f[5]));
        }
    }
    match (date.is_empty(), time.is_empty()) {
        (false, false) => format!("{}, {}", date, time),
        (true, false) => time,
        _ => date,
    }
}

fn regex_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\^$.*+?()[]{}|/".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn format_intl_number(x: f64, mn: usize, mx: usize, style: &str, cur: &str) -> JsVal {
    let (v, mn, mx) = match style {
        "percent" => (x * 100.0, mn, if mx == 3 { 0 } else { mx }),
        "currency" => (x, if mn == 0 { 2 } else { mn }, if mx == 3 { 2 } else { mx.max(2) }),
        _ => (x, mn, mx),
    };
    let s = to_locale(v, mn, mx.max(mn));
    JsVal::Str(match style {
        "percent" => format!("{} %", s),
        "currency" => {
            let sym = match cur {
                "EUR" => "€",
                "USD" => "US$",
                "GBP" => "£",
                "JPY" => "JPY",
                other => other,
            };
            format!("{} {}", s, sym)
        }
        _ => s,
    })
}

trait IntoDomStr {
    fn into_dom_str(self) -> JsVal;
}

impl IntoDomStr for String {
    fn into_dom_str(self) -> JsVal {
        JsVal::Str(self)
    }
}
