//! QuickJS in Orbit — a full ES2023 JavaScript engine (Fabrice Bellard's QuickJS,
//! compiled freestanding by `build.rs`) running against OrbitEngine's DOM.
//!
//! The page is reached through the same [`JsDomHost`] trait JavaKit uses: the C
//! glue exposes one native function, `__host(op, ...args)`, and the DOM/BOM
//! (`document`, elements, events, timers, `fetch`, XHR, storage…) is written in
//! JavaScript on top of it (`prelude.js`).
//!
//! QuickJS always runs on the dedicated JS stack (`javakit::on_js_stack`, which
//! registers it with the kernel stack guard) and is interrupted when the system
//! runs low on memory or a script exceeds its time budget.

pub mod libc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr::null_mut;

use crate::javakit::{on_js_stack, JsDomHost, JsVal};
use crate::json;

const PRELUDE: &str = include_str!("prelude.js");
/// QuickJS's own stack limit; the JS stack is 4 MB and host calls need room above it.
const MAX_STACK: usize = 3 << 20;

#[repr(C)]
struct OqResult {
    kind: i32,
    num: u64,
    str: *mut u8,
    len: usize,
}

const K_UNDEF: i32 = 0;
const K_BOOL: i32 = 1;
const K_NUM: i32 = 2;
const K_STR: i32 = 3;
const K_OBJ: i32 = 4;
const K_NULL: i32 = 5;

extern "C" {
    fn oq_new(mem_limit: usize, max_stack: usize) -> *mut c_void;
    fn oq_free(ctx: *mut c_void);
    fn oq_enter(ctx: *mut c_void);
    fn oq_run_jobs(ctx: *mut c_void) -> i32;
    fn oq_eval(ctx: *mut c_void, code: *const u8, len: usize, fname: *const u8, is_module: i32, r: *mut OqResult) -> i32;
    fn oq_call(ctx: *mut c_void, name: *const u8, args: *const u8, args_len: usize, r: *mut OqResult) -> i32;
}

/// Console / alert / timer state the host callbacks write into.
#[derive(Default)]
struct QjsState {
    logs: Vec<String>,
    alerts: Vec<String>,
    timers: usize,
    low_mem_reported: bool,
}

impl QjsState {
    fn log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > 200 {
            self.logs.remove(0);
        }
    }
}

/// What the C callbacks need while QuickJS runs (set for the duration of one entry).
struct Call {
    host: Option<*mut (dyn JsDomHost + 'static)>,
    st: *mut QjsState,
    deadline: u64,
    stopped: bool,
    out: Vec<u8>,
}

static mut CALL: Call = Call { host: None, st: null_mut(), deadline: 0, stopped: false, out: Vec::new() };

#[allow(static_mut_refs)]
fn call() -> &'static mut Call {
    // SAFETY: the UI is single-threaded and QuickJS is only entered through `QjsEngine::enter`.
    unsafe { &mut *core::ptr::addr_of_mut!(CALL) }
}

fn state() -> Option<&'static mut QjsState> {
    let p = call().st;
    // SAFETY: `st` points at the engine being run, valid while it runs.
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

pub(crate) fn note_low_memory() {
    if let Some(st) = state() {
        if !st.low_mem_reported {
            st.low_mem_reported = true;
            st.log(String::from("[QuickJS] RangeError: memoria insuficiente: el script se ha detenido"));
        }
    }
    call().stopped = true;
}

pub struct QjsEngine {
    ctx: *mut c_void,
    st: QjsState,
    budget_ms: u64,
    broken: bool,
}

impl Default for QjsEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for QjsEngine {
    fn drop(&mut self) {
        self.free_ctx();
    }
}

impl QjsEngine {
    pub fn new() -> Self {
        Self { ctx: null_mut(), st: QjsState::default(), budget_ms: 4000, broken: false }
    }

    fn free_ctx(&mut self) {
        if !self.ctx.is_null() {
            let ctx = core::mem::replace(&mut self.ctx, null_mut());
            // Freeing runs finalizers and deep GC sweeps: do it on the JS stack too.
            on_js_stack(|| unsafe { oq_free(ctx) });
        }
    }

    pub fn reset(&mut self) {
        self.free_ctx();
        self.st = QjsState::default();
        self.broken = false;
    }

    /// JavaKit counts interpreter steps; QuickJS gets the equivalent as a time budget.
    pub fn set_step_limit(&mut self, n: usize) {
        self.budget_ms = (n as u64 / 150).clamp(1000, 10_000);
    }

    pub fn take_alert(&mut self) -> Option<String> {
        if self.st.alerts.is_empty() { None } else { Some(self.st.alerts.remove(0)) }
    }

    pub fn logs(&self) -> &[String] {
        &self.st.logs
    }

    pub fn clear_logs(&mut self) {
        self.st.logs.clear();
    }

    pub fn push_console(&mut self, msg: String) {
        self.st.log(msg);
    }

    pub fn has_timers(&self) -> bool {
        self.st.timers > 0
    }

    /// Runs `f` with QuickJS entered: on the JS stack, host and budget installed,
    /// the context created on first use. Pending promise jobs run afterwards.
    fn enter<R>(&mut self, dom: Option<&mut dyn JsDomHost>, f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
        if self.broken {
            return None;
        }
        let budget = self.budget_ms;
        let st: *mut QjsState = &mut self.st;
        let ctx_slot: *mut *mut c_void = &mut self.ctx;
        let broken: *mut bool = &mut self.broken;
        // SAFETY: the lifetime is erased only for the duration of this call; CALL.host is cleared before returning.
        let host = dom.map(|d| unsafe { core::mem::transmute::<*mut dyn JsDomHost, *mut (dyn JsDomHost + 'static)>(d as *mut dyn JsDomHost) });
        on_js_stack(move || unsafe {
            let saved_host = call().host;
            let saved_st = call().st;
            let saved_deadline = call().deadline;
            call().host = host;
            call().st = st;
            call().deadline = orbyt_kernel::timer::uptime_ms() + budget;
            call().stopped = false;
            if (*ctx_slot).is_null() {
                let limit = (orbyt_kernel::memory::free_bytes() / 2).clamp(32 << 20, 384 << 20);
                let ctx = oq_new(limit, MAX_STACK);
                if ctx.is_null() {
                    (*st).log(String::from("[QuickJS] no se pudo crear el motor (memoria insuficiente)"));
                    *broken = true;
                } else {
                    oq_enter(ctx);
                    let mut code = String::from(PRELUDE);
                    code.push('\0');
                    let mut r = OqResult { kind: 0, num: 0, str: null_mut(), len: 0 };
                    if oq_eval(ctx, code.as_ptr(), code.len() - 1, b"<orbyt>\0".as_ptr(), 0, &mut r) != 0 {
                        (*st).log(format!("[QuickJS] error en el preludio DOM: {}", take_str(&mut r)));
                    }
                    take_str(&mut r);
                    *ctx_slot = ctx;
                }
            }
            let ctx = *ctx_slot;
            let out = if ctx.is_null() {
                None
            } else {
                oq_enter(ctx);
                let r = f(ctx);
                oq_run_jobs(ctx);
                Some(r)
            };
            call().host = saved_host;
            call().st = saved_st;
            call().deadline = saved_deadline;
            out
        })
    }

    pub fn eval_with_dom(&mut self, code: &str, dom: &mut dyn JsDomHost) -> Result<JsVal, String> {
        self.eval_script(code, "<consola>", false, dom)
    }

    /// Runs a page script (`module` for `<script type="module">`). `fname` names it in
    /// stack traces and is the base URL for module imports.
    pub fn eval_script(&mut self, code: &str, fname: &str, module: bool, dom: &mut dyn JsDomHost) -> Result<JsVal, String> {
        let mut src = String::with_capacity(code.len() + 1);
        src.push_str(code);
        src.push('\0');
        let mut name = String::from(fname);
        name.push('\0');
        let r = self.enter(Some(dom), |ctx| unsafe {
            let mut r = OqResult { kind: 0, num: 0, str: null_mut(), len: 0 };
            let failed = oq_eval(ctx, src.as_ptr(), src.len() - 1, name.as_ptr(), module as i32, &mut r);
            (failed, r)
        });
        let Some((failed, mut r)) = r else { return Err(String::from("QuickJS no está disponible")) };
        if failed != 0 {
            Err(take_str(&mut r))
        } else {
            Ok(to_jsval(&mut r))
        }
    }

    fn call_prelude(&mut self, name: &str, args: &str, dom: &mut dyn JsDomHost) -> Option<JsVal> {
        let mut n = String::from(name);
        n.push('\0');
        let mut a = String::from(args);
        a.push('\0');
        let r = self.enter(Some(dom), |ctx| unsafe {
            let mut r = OqResult { kind: 0, num: 0, str: null_mut(), len: 0 };
            let failed = oq_call(ctx, n.as_ptr(), a.as_ptr(), a.len() - 1, &mut r);
            (failed, r)
        })?;
        let (failed, mut r) = r;
        if failed != 0 {
            let msg = take_str(&mut r);
            self.st.log(format!("[QuickJS] {}", msg));
            None
        } else {
            Some(to_jsval(&mut r))
        }
    }

    pub fn fire_ready_events(&mut self, dom: &mut dyn JsDomHost) {
        if self.ctx.is_null() {
            return;
        }
        self.call_prelude("ready", "[]", dom);
    }

    /// Dispatches `ty` along `chain` (target first, then its ancestors). Returns
    /// true when a listener called `preventDefault()`.
    pub fn dispatch_event(&mut self, chain: &[String], ty: &str, extra: &[(&str, JsVal)], dom: &mut dyn JsDomHost) -> bool {
        if self.ctx.is_null() || chain.is_empty() {
            return false;
        }
        let mut a = String::from("[[");
        for (i, id) in chain.iter().enumerate() {
            if i > 0 {
                a.push(',');
            }
            json::push_str(&mut a, id);
        }
        a.push_str("],");
        json::push_str(&mut a, ty);
        a.push_str(",{");
        for (i, (k, v)) in extra.iter().enumerate() {
            if i > 0 {
                a.push(',');
            }
            json::push_str(&mut a, k);
            a.push(':');
            push_jsval(&mut a, v);
        }
        a.push_str("}]");
        matches!(self.call_prelude("dispatch", &a, dom), Some(JsVal::Bool(true)))
    }

    /// Runs due timers and animation frames. Returns true if any ran.
    pub fn run_timers(&mut self, dom: &mut dyn JsDomHost) -> bool {
        if self.ctx.is_null() || self.st.timers == 0 {
            return false;
        }
        matches!(self.call_prelude("runTimers", "[]", dom), Some(JsVal::Bool(true)))
    }
}

fn take_str(r: &mut OqResult) -> String {
    if r.str.is_null() {
        return String::new();
    }
    // SAFETY: `str` was allocated by our malloc with `len` valid bytes.
    let s = unsafe {
        let b = core::slice::from_raw_parts(r.str, r.len);
        let s = String::from_utf8_lossy(b).into_owned();
        libc::free(r.str);
        s
    };
    r.str = null_mut();
    s
}

fn to_jsval(r: &mut OqResult) -> JsVal {
    match r.kind {
        K_BOOL => JsVal::Bool(r.num != 0),
        K_NUM => JsVal::Num(f64::from_bits(r.num)),
        K_STR | K_OBJ => JsVal::Str(take_str(r)),
        K_NULL => JsVal::Null,
        K_UNDEF | _ => {
            take_str(r);
            JsVal::Undefined
        }
    }
}

fn push_num(out: &mut String, n: f64) {
    if n.is_finite() {
        out.push_str(&crate::javakit::format_num(n));
    } else {
        out.push_str("null");
    }
}

fn push_jsval(out: &mut String, v: &JsVal) {
    match v {
        JsVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsVal::Num(n) => push_num(out, *n),
        JsVal::Str(s) => json::push_str(out, s),
        _ => out.push_str("null"),
    }
}

// ───────────────────────────── callbacks from C ─────────────────────────────

/// Result kinds for `__host`: 0 undefined, 1 JSON, 2 raw string, 3 TypeError.
fn ret(kind: i32, s: &str, out: *mut *const u8, out_len: *mut usize) -> i32 {
    let c = call();
    c.out.clear();
    c.out.extend_from_slice(s.as_bytes());
    c.out.push(0);
    // SAFETY: out pointers come from the C glue and are valid for writing.
    unsafe {
        *out = c.out.as_ptr();
        *out_len = s.len();
    }
    kind
}

fn json_opt_str(v: Option<String>) -> String {
    match v {
        Some(s) => {
            let mut o = String::new();
            json::push_str(&mut o, &s);
            o
        }
        None => String::from("null"),
    }
}

fn json_list(v: &[String]) -> String {
    let mut o = String::from("[");
    for (i, s) in v.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        json::push_str(&mut o, s);
    }
    o.push(']');
    o
}

fn json_pairs(v: &[(String, String)]) -> String {
    let mut o = String::from("[");
    for (i, (k, val)) in v.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        o.push('[');
        json::push_str(&mut o, k);
        o.push(',');
        json::push_str(&mut o, val);
        o.push(']');
    }
    o.push(']');
    o
}

fn parse_f64(s: &str) -> f64 {
    s.trim().parse::<f64>().unwrap_or(0.0)
}

#[no_mangle]
pub unsafe extern "C" fn orbyt_qjs_interrupt() -> i32 {
    let c = call();
    if c.stopped {
        return 1;
    }
    if orbyt_kernel::memory::engine_low() {
        note_low_memory();
        return 1;
    }
    if c.deadline != 0 && orbyt_kernel::timer::uptime_ms() > c.deadline {
        c.stopped = true;
        if let Some(st) = state() {
            st.log(String::from("[QuickJS] InternalError: el script tardó demasiado y se ha detenido"));
        }
        return 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn orbyt_qjs_report(msg: *const u8, len: usize) {
    let s = String::from_utf8_lossy(core::slice::from_raw_parts(msg, len)).into_owned();
    if let Some(st) = state() {
        st.log(s);
    } else {
        orbyt_kernel::serial_println!("[QuickJS] {}", s);
    }
}

/// `imports` of the current page's `<script type="importmap">`s: (specifier, absolute URL).
/// Keys ending in `/` map a whole prefix. `scopes` are not supported.
static IMPORT_MAP: orbyt_kernel::memory::SpinLock<Vec<(String, String)>> = orbyt_kernel::memory::SpinLock::new(Vec::new());

pub fn clear_import_map() {
    IMPORT_MAP.lock().clear();
}

/// Adds the `imports` of an import map's JSON text; URLs resolve against `base`.
pub fn add_import_map(text: &str, base: &str) {
    let b = text.as_bytes();
    let Some(k) = text.find("\"imports\"") else { return };
    let mut i = k + 9;
    while i < b.len() && b[i] != b'{' {
        i += 1;
    }
    i += 1;
    let mut found: Vec<(String, String)> = Vec::new();
    loop {
        while i < b.len() && matches!(b[i], b' ' | b'\n' | b'\r' | b'\t' | b',') {
            i += 1;
        }
        if i >= b.len() || b[i] != b'"' {
            break; // `}` or malformed
        }
        let Some((key, ni)) = json_string(b, i) else { break };
        i = ni;
        while i < b.len() && matches!(b[i], b' ' | b'\n' | b'\r' | b'\t' | b':') {
            i += 1;
        }
        let Some((val, ni)) = json_string(b, i) else { break };
        i = ni;
        found.push((key, crate::web::resolve_url(base, &val)));
    }
    orbyt_kernel::serial_println!("[QuickJS] import map: {} entradas", found.len());
    IMPORT_MAP.lock().extend(found);
}

/// Parses the JSON string starting at `b[i] == '"'`; returns it and the index after it.
fn json_string(b: &[u8], mut i: usize) -> Option<(String, usize)> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    let mut s: Vec<u8> = Vec::new();
    while i < b.len() {
        match b[i] {
            b'"' => return Some((String::from_utf8_lossy(&s).into_owned(), i + 1)),
            b'\\' if i + 1 < b.len() => {
                i += 1;
                s.push(match b[i] {
                    b'n' => b'\n',
                    b't' => b'\t',
                    c => c, // \" \\ \/ (\uXXXX does not occur in specifiers or URLs)
                });
            }
            c => s.push(c),
        }
        i += 1;
    }
    None
}

fn map_import(name: &str) -> Option<String> {
    let map = IMPORT_MAP.lock();
    if let Some((_, v)) = map.iter().find(|(k, _)| k == name) {
        return Some(v.clone());
    }
    // Longest matching prefix key ("lodash/" → ".../lodash/").
    map.iter()
        .filter(|(k, _)| k.ends_with('/') && name.starts_with(k.as_str()))
        .max_by_key(|(k, _)| k.len())
        .map(|(k, v)| format!("{}{}", v, &name[k.len()..]))
}

#[no_mangle]
pub unsafe extern "C" fn orbyt_qjs_resolve(base: *const u8, blen: usize, name: *const u8, nlen: usize, out: *mut *const u8, out_len: *mut usize) -> i32 {
    let base = String::from_utf8_lossy(core::slice::from_raw_parts(base, blen)).into_owned();
    let name = String::from_utf8_lossy(core::slice::from_raw_parts(name, nlen)).into_owned();
    // Bare specifiers ("react") resolve only through the page's import map.
    if !(name.starts_with("./") || name.starts_with("../") || name.starts_with('/') || name.contains("://")) {
        return match map_import(&name) {
            Some(abs) => ret(1, &abs, out, out_len),
            None => 0,
        };
    }
    let abs = crate::web::resolve_url(&base, &name);
    ret(1, &abs, out, out_len)
}

#[no_mangle]
pub unsafe extern "C" fn orbyt_qjs_load_module(url: *const u8, len: usize, out: *mut *const u8, out_len: *mut usize) -> i32 {
    let url = String::from_utf8_lossy(core::slice::from_raw_parts(url, len)).into_owned();
    let Some(h) = call().host else { return 0 };
    let host = &mut *h;
    match host.fetch_ex(&url, "GET", &[], None) {
        Some(r) if (200..300).contains(&r.status) => {
            orbyt_kernel::serial_println!("[QuickJS] módulo {} ({} bytes)", url, r.body.len());
            ret(1, &r.body, out, out_len)
        }
        _ => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn orbyt_qjs_host(op: *const u8, oplen: usize, argc: i32, argv: *const *const u8, lens: *const usize, out: *mut *const u8, out_len: *mut usize) -> i32 {
    let op = core::str::from_utf8(core::slice::from_raw_parts(op, oplen)).unwrap_or("");
    let mut args: Vec<Option<&str>> = Vec::with_capacity(argc as usize);
    for i in 0..argc.max(0) as usize {
        let p = *argv.add(i);
        if p.is_null() {
            args.push(None);
        } else {
            let b = core::slice::from_raw_parts(p, *lens.add(i));
            args.push(Some(core::str::from_utf8(b).unwrap_or("")));
        }
    }
    let a = |i: usize| args.get(i).copied().flatten().unwrap_or("");
    let ao = |i: usize| args.get(i).copied().flatten();
    // Ops that do not need the page.
    match op {
        "log" => {
            let lvl = a(0);
            let msg = a(1);
            let line = match lvl {
                "error" => format!("[Error] {}", msg),
                "warn" => format!("[warn] {}", msg),
                _ => String::from(msg),
            };
            if let Some(st) = state() {
                st.log(line);
            }
            return 0;
        }
        "alert" => {
            if let Some(st) = state() {
                st.log(format!("[alert] {}", a(0)));
                st.alerts.push(String::from(a(0)));
            }
            return 0;
        }
        "timers" => {
            if let Some(st) = state() {
                st.timers = a(0).parse().unwrap_or(0);
            }
            return 0;
        }
        "now" => {
            return ret(1, &format!("{}", libc::now_epoch_ms()), out, out_len);
        }
        "uptime" => {
            return ret(1, &format!("{}", orbyt_kernel::timer::uptime_ms()), out, out_len);
        }
        "rand" => {
            let t = orbyt_kernel::timer::ticks() ^ orbyt_kernel::timer::uptime_ms().rotate_left(17);
            return ret(1, &format!("{}", t & 0xFFFF_FFFF), out, out_len);
        }
        _ => {}
    }
    let Some(h) = call().host else { return 0 };
    let host = &mut *h;
    let b = |s: &str| s == "1" || s == "true";
    match op {
        "url" => ret(2, &host.url(), out, out_len),
        "title" => ret(2, &host.get_title(), out, out_len),
        "setTitle" => {
            host.set_title(String::from(a(0)));
            0
        }
        "canon" => ret(1, &json_opt_str(host.canon_id(a(0))), out, out_len),
        "text" => ret(1, &json_opt_str(host.get_element_text(a(0))), out, out_len),
        "setText" => {
            host.set_text(a(0), String::from(a(1)));
            0
        }
        "tag" => ret(1, &json_opt_str(host.get_element_tag(a(0))), out, out_len),
        "write" => {
            host.write_html(String::from(a(0)));
            0
        }
        "value" => ret(1, &json_opt_str(host.get_input_value(a(0))), out, out_len),
        "setValue" => {
            host.set_input_value(a(0), String::from(a(1)));
            0
        }
        "style" => ret(1, &json_opt_str(host.get_style_prop(a(0), a(1))), out, out_len),
        "setStyle" => {
            host.set_style_prop(a(0), a(1), String::from(a(2)));
            0
        }
        "qs" => ret(1, &json_opt_str(host.query_selector(a(0))), out, out_len),
        "qsa" => ret(1, &json_list(&host.query_selector_all(a(0))), out, out_len),
        "hasClass" => ret(1, if host.has_class(a(0), a(1)) { "true" } else { "false" }, out, out_len),
        "addClass" => {
            host.add_class(a(0), a(1));
            0
        }
        "removeClass" => {
            host.remove_class(a(0), a(1));
            0
        }
        "navigate" => {
            host.request_navigate(String::from(a(0)));
            0
        }
        "video" => {
            host.video_control(a(0), a(1));
            0
        }
        "attr" => ret(1, &json_opt_str(host.get_attr(a(0), a(1))), out, out_len),
        "setAttr" => {
            host.set_attr(a(0), a(1), String::from(a(2)));
            0
        }
        "removeAttr" => {
            host.remove_attr(a(0), a(1));
            0
        }
        "attrNames" => ret(1, &json_list(&host.attr_names(a(0))), out, out_len),
        "parent" => ret(1, &json_opt_str(host.parent_of(a(0))), out, out_len),
        "children" => ret(1, &json_list(&host.children_of(a(0), b(a(1)))), out, out_len),
        "sibling" => ret(1, &json_opt_str(host.sibling_of(a(0), b(a(1)), b(a(2)))), out, out_len),
        "same" => ret(1, if host.same_node(a(0), a(1)) { "true" } else { "false" }, out, out_len),
        "nodeType" => ret(1, &format!("{}", host.node_type(a(0))), out, out_len),
        "createElement" => ret(1, &json_opt_str(host.create_element(a(0))), out, out_len),
        "createText" => ret(1, &json_opt_str(host.create_text(a(0))), out, out_len),
        "insert" => ret(1, if host.insert_node(a(0), a(1), ao(2)) { "true" } else { "false" }, out, out_len),
        "detach" => {
            host.detach_node(a(0));
            0
        }
        "innerHTML" => ret(1, &json_opt_str(host.inner_html(a(0))), out, out_len),
        "setInnerHTML" => {
            host.set_inner_html(a(0), String::from(a(1)));
            0
        }
        "outerHTML" => ret(1, &json_opt_str(host.outer_html(a(0))), out, out_len),
        "insertAdjacent" => {
            host.insert_adjacent_html(a(0), a(1), String::from(a(2)));
            0
        }
        "queryIn" => ret(1, &json_list(&host.query_in(a(0), a(1), b(a(2)))), out, out_len),
        "matches" => ret(1, if host.matches_sel(a(0), a(1)) { "true" } else { "false" }, out, out_len),
        "clone" => ret(1, &json_opt_str(host.clone_node(a(0), b(a(1)))), out, out_len),
        "rect" => match host.rect_of(a(0)) {
            Some((x, y, w, h)) => {
                let mut o = String::from("[");
                push_num(&mut o, x);
                o.push(',');
                push_num(&mut o, y);
                o.push(',');
                push_num(&mut o, w);
                o.push(',');
                push_num(&mut o, h);
                o.push(']');
                ret(1, &o, out, out_len)
            }
            None => ret(1, "null", out, out_len),
        },
        "viewport" => {
            let (w, h) = host.viewport();
            let mut o = String::from("[");
            push_num(&mut o, w);
            o.push(',');
            push_num(&mut o, h);
            o.push(',');
            push_num(&mut o, host.scroll_pos());
            o.push(']');
            ret(1, &o, out, out_len)
        }
        "scrollTo" => {
            host.scroll_to(parse_f64(a(0)));
            0
        }
        "fetch" => {
            // headers arrive as "name\nvalue\nname\nvalue…"
            let mut hdrs: Vec<(String, String)> = Vec::new();
            let mut it = a(2).split('\n');
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                if !k.is_empty() {
                    hdrs.push((String::from(k), String::from(v)));
                }
            }
            let method = if a(1).is_empty() { "GET" } else { a(1) };
            match host.fetch_ex(a(0), method, &hdrs, ao(3).map(String::from)) {
                Some(r) => {
                    let mut o = String::from("{\"status\":");
                    o.push_str(&format!("{}", r.status));
                    o.push_str(",\"url\":");
                    json::push_str(&mut o, &r.url);
                    o.push_str(",\"redirected\":");
                    o.push_str(if r.redirected { "true" } else { "false" });
                    o.push_str(",\"headers\":");
                    o.push_str(&json_pairs(&r.headers));
                    o.push_str(",\"body\":");
                    json::push_str(&mut o, &r.body);
                    o.push('}');
                    ret(1, &o, out, out_len)
                }
                None => ret(1, "null", out, out_len),
            }
        }
        "focus" => {
            host.focus(ao(0));
            0
        }
        "focused" => ret(1, &json_opt_str(host.focused()), out, out_len),
        "checked" => ret(1, if host.checked(a(0)) { "true" } else { "false" }, out, out_len),
        "setChecked" => {
            host.set_checked(a(0), b(a(1)));
            0
        }
        "computed" => ret(1, &json_opt_str(host.computed_style(a(0), a(1))), out, out_len),
        "cookie" => ret(2, &host.cookie(), out, out_len),
        "setCookie" => {
            host.set_cookie(String::from(a(0)));
            0
        }
        "submit" => {
            host.submit_form(a(0));
            0
        }
        "formEntries" => ret(1, &json_pairs(&host.form_entries_of(a(0))), out, out_len),
        _ => ret(3, &format!("operación __host desconocida: {}", op), out, out_len),
    }
}
