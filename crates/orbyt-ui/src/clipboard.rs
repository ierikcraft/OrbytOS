use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::rtc;

const MAX_HISTORY: usize = 16;

#[derive(Clone)]
pub struct ClipEntry {
    pub text: String,
    pub time: String,
}

pub struct ClipboardState {
    text: String,
    file_path: Option<String>,
    file_cut: bool,
    history: Vec<ClipEntry>,
}

impl ClipboardState {
    pub const fn new() -> Self {
        Self {
            text: String::new(),
            file_path: None,
            file_cut: false,
            history: Vec::new(),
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
    if !s.trim().is_empty() {
        g.history.retain(|e| e.text != s);
        let dt = rtc::read_datetime();
        let p = crate::prefs::snapshot();
        let adj = crate::i18n::adjust_datetime(dt, p.tz_offset_hours);
        let time = format!("{:02}:{:02}", adj.hour % 24, adj.minute % 60);
        g.history.insert(
            0,
            ClipEntry {
                text: String::from(s),
                time,
            },
        );
        if g.history.len() > MAX_HISTORY {
            g.history.truncate(MAX_HISTORY);
        }
    }
}

pub fn history() -> Vec<ClipEntry> {
    CLIPBOARD.lock().history.clone()
}

pub fn clear_history() {
    CLIPBOARD.lock().history.clear();
}

pub fn select_history(idx: usize) -> Option<String> {
    let mut g = CLIPBOARD.lock();
    let item = g.history.get(idx)?.clone();
    g.text = item.text.clone();
    Some(item.text)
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
