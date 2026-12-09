//! The JavaScript engine of an Orbit tab: QuickJS or JavaKit behind one API.

use alloc::string::String;

use crate::javakit::{JsDomHost, JsEngine, JsVal};
use crate::orbit_engines::JsEngineKind;
use crate::qjs::QjsEngine;

pub enum ScriptEngine {
    QuickJs(QjsEngine),
    JavaKit(JsEngine),
}

macro_rules! each {
    ($s:expr, $e:ident => $body:expr) => {
        match $s {
            ScriptEngine::QuickJs($e) => $body,
            ScriptEngine::JavaKit($e) => $body,
        }
    };
}

impl ScriptEngine {
    pub fn new(kind: JsEngineKind) -> Self {
        match kind {
            JsEngineKind::QuickJs => ScriptEngine::QuickJs(QjsEngine::new()),
            JsEngineKind::JavaKit => ScriptEngine::JavaKit(JsEngine::new()),
        }
    }

    pub fn kind(&self) -> JsEngineKind {
        match self {
            ScriptEngine::QuickJs(_) => JsEngineKind::QuickJs,
            ScriptEngine::JavaKit(_) => JsEngineKind::JavaKit,
        }
    }

    pub fn name(&self) -> &'static str {
        self.kind().name()
    }

    pub fn reset(&mut self) {
        each!(self, e => e.reset())
    }

    pub fn set_step_limit(&mut self, n: usize) {
        each!(self, e => e.set_step_limit(n))
    }

    pub fn eval_with_dom(&mut self, code: &str, dom: &mut dyn JsDomHost) -> Result<JsVal, String> {
        each!(self, e => e.eval_with_dom(code, dom))
    }

    /// Runs a script of the page. `module`/`url` only matter to QuickJS
    /// (JavaKit never receives module scripts: `Page::new` skips them for it).
    pub fn eval_page_script(&mut self, code: &str, module: bool, url: &str, dom: &mut dyn JsDomHost) -> Result<JsVal, String> {
        match self {
            ScriptEngine::QuickJs(e) => e.eval_script(code, if url.is_empty() { "<script>" } else { url }, module, dom),
            ScriptEngine::JavaKit(e) => e.eval_with_dom(code, dom),
        }
    }

    pub fn fire_ready_events(&mut self, dom: &mut dyn JsDomHost) {
        each!(self, e => e.fire_ready_events(dom))
    }

    pub fn dispatch_event(&mut self, chain: &[String], ty: &str, extra: &[(&str, JsVal)], dom: &mut dyn JsDomHost) -> bool {
        each!(self, e => e.dispatch_event(chain, ty, extra, dom))
    }

    pub fn run_timers(&mut self, dom: &mut dyn JsDomHost) -> bool {
        each!(self, e => e.run_timers(dom))
    }

    pub fn has_timers(&self) -> bool {
        each!(self, e => e.has_timers())
    }

    pub fn take_alert(&mut self) -> Option<String> {
        each!(self, e => e.take_alert())
    }

    pub fn logs(&self) -> &[String] {
        each!(self, e => e.logs())
    }

    pub fn clear_logs(&mut self) {
        each!(self, e => e.clear_logs())
    }

    pub fn push_console(&mut self, msg: String) {
        each!(self, e => e.push_console(msg))
    }
}
