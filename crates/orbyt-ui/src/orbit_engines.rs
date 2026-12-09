//! Orbit's engine choice: which JavaScript engine runs pages (QuickJS or JavaKit)
//! and which browser engine renders them (always OrbitEngine, OrbytOS's own).
//!
//! Chosen on Orbit's first launch (and later from its settings) and kept in
//! `/Users/orbyt`, which persists across reboots.

use alloc::string::String;
use core::sync::atomic::{AtomicU8, Ordering};
use orbyt_kernel::{fs, persist};

const PATH: &str = "/Users/orbyt/.orbit_engines";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsEngineKind {
    QuickJs,
    JavaKit,
}

impl JsEngineKind {
    pub fn name(self) -> &'static str {
        match self {
            JsEngineKind::QuickJs => "QuickJS",
            JsEngineKind::JavaKit => "JavaKit",
        }
    }
    fn key(self) -> &'static str {
        match self {
            JsEngineKind::QuickJs => "quickjs",
            JsEngineKind::JavaKit => "javakit",
        }
    }
}

/// 0 = not loaded yet, 1 = never chosen, 2 = QuickJS, 3 = JavaKit.
static STATE: AtomicU8 = AtomicU8::new(0);

fn load() -> u8 {
    let s = STATE.load(Ordering::Acquire);
    if s != 0 {
        return s;
    }
    let v = match fs::read_to_string(PATH) {
        Ok(txt) => {
            let js = txt.lines().find_map(|l| l.trim().strip_prefix("js=")).unwrap_or("").trim().to_ascii_lowercase();
            match js.as_str() {
                "javakit" => 3,
                "quickjs" => 2,
                _ => 1,
            }
        }
        Err(_) => 1,
    };
    STATE.store(v, Ordering::Release);
    v
}

/// True once the user has picked the engines (the first-launch screen is then skipped).
pub fn chosen() -> bool {
    load() >= 2
}

/// The JavaScript engine pages run with (QuickJS until the user decides otherwise).
pub fn js_engine() -> JsEngineKind {
    if load() == 3 { JsEngineKind::JavaKit } else { JsEngineKind::QuickJs }
}

pub fn set_js_engine(kind: JsEngineKind) {
    let mut out = String::from("# Motores de Orbit\njs=");
    out.push_str(kind.key());
    out.push_str("\nbrowser=orbitengine\n");
    let _ = fs::write_file(PATH, out.as_bytes());
    persist::mark_dirty();
    STATE.store(if kind == JsEngineKind::JavaKit { 3 } else { 2 }, Ordering::Release);
}
