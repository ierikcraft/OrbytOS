use alloc::string::String;
use orbyt_kernel::memory::SpinLock;

pub struct ClipboardState {
    text: String,
    file_path: Option<String>,
    file_cut: bool,
}

impl ClipboardState {
    pub const fn new() -> Self {
        Self {
            text: String::new(),
            file_path: None,
            file_cut: false,
        }
    }
}

static CLIPBOARD: SpinLock<ClipboardState> = SpinLock::new(ClipboardState::new());

/// Exchanges the clipboard with `other` (each Oreo VM has its own). Call again to restore.
pub fn swap(other: &mut ClipboardState) {
    core::mem::swap(&mut *CLIPBOARD.lock(), other);
}

pub fn set_text(s: &str) {
    let mut g = CLIPBOARD.lock();
    g.text.clear();
    g.text.push_str(s);
}

pub fn get_text() -> String {
    CLIPBOARD.lock().text.clone()
}

pub fn has_text() -> bool {
    !CLIPBOARD.lock().text.is_empty()
}

pub fn set_file(path: &str, cut: bool) {
    let mut g = CLIPBOARD.lock();
    g.file_path = Some(String::from(path));
    g.file_cut = cut;
    if g.text.is_empty() {
        g.text = String::from(path);
    }
}

pub fn get_file() -> Option<(String, bool)> {
    let g = CLIPBOARD.lock();
    g.file_path.clone().map(|p| (p, g.file_cut))
}

pub fn has_file() -> bool {
    CLIPBOARD.lock().file_path.is_some()
}

pub fn clear_file() {
    let mut g = CLIPBOARD.lock();
    g.file_path = None;
    g.file_cut = false;
}
